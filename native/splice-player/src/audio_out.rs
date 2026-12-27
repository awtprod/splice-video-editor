//! Audio output through `cpal`, and the audio clock that video follows.
//!
//! An audio thread reads ahead into a queue at the device's rate and channel count
//! ([`AudioReader`]: sample-exact at the source rate, `rubato` otherwise, every stream placed
//! by its own start time); the device callback drains it. The clock is the timeline sample of the next sample the device
//! will play, so the picture is timed by what is heard. With no device (or a failure to open
//! one) the player runs on the wall clock instead and says so.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use splice_media::{AudioReader, Timestamp};

/// What is read ahead, and where from: a seek changes all of it in one go, so the feeder never
/// sees that there was one without seeing where to.
#[derive(Default)]
struct Queue {
    samples: VecDeque<f32>,
    /// Bumped by every seek so the decode thread restarts.
    generation: u64,
    seek_to: i64,
}

struct Shared {
    queue: Mutex<Queue>,
    /// Timeline sample (device rate) of the first sample in `queue`.
    head: AtomicI64,
    playing: AtomicBool,
    stop: AtomicBool,
    underruns: AtomicU64,
}

pub struct AudioOut {
    _stream: cpal::Stream,
    shared: Arc<Shared>,
    pub rate: u32,
    pub channels: u16,
    pub device: String,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl AudioOut {
    /// Opens the default output device and an audio decoder for `file`. `origin` is the
    /// timeline origin (the first video frame).
    pub fn open(file: PathBuf, origin: Timestamp) -> Result<AudioOut, String> {
        let probe = AudioReader::open(&file, Some(origin), 48000).map_err(|e| format!("no audio: {e}"))?;
        drop(probe);
        let host = cpal::default_host();
        let device = host.default_output_device().ok_or("no audio output device")?;
        let name = device.description().map(|d| format!("{d:?}")).unwrap_or_else(|_| "default".into());
        let supported = device.default_output_config().map_err(|e| format!("audio device: {e}"))?;
        let rate = supported.sample_rate();
        let channels = supported.channels();
        let config = cpal::StreamConfig { channels, sample_rate: rate, buffer_size: cpal::BufferSize::Default };
        let shared = Arc::new(Shared {
            queue: Mutex::default(),
            head: AtomicI64::new(0),
            playing: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            underruns: AtomicU64::new(0),
        });
        let cb = shared.clone();
        let ch = channels as usize;
        let err = |e| log::warn!("audio stream error: {e}");
        let stream = match supported.sample_format() {
            cpal::SampleFormat::F32 => {
                device.build_output_stream(config, move |out: &mut [f32], _| fill(&cb, out, ch, |v| v), err, None)
            }
            cpal::SampleFormat::I16 => device.build_output_stream(
                config,
                move |out: &mut [i16], _| fill(&cb, out, ch, |v| (v.clamp(-1.0, 1.0) * 32767.0) as i16),
                err,
                None,
            ),
            other => return Err(format!("unsupported device sample format {other:?}")),
        }
        .map_err(|e| format!("audio stream: {e}"))?;
        stream.play().map_err(|e| format!("audio play: {e}"))?;
        let feeder = shared.clone();
        let thread = std::thread::spawn(move || feed(file, origin, rate, channels, feeder));
        Ok(AudioOut { _stream: stream, shared, rate, channels, device: name, thread: Some(thread) })
    }

    /// The timeline position (seconds) of what the device is about to play.
    pub fn clock(&self) -> f64 {
        self.shared.head.load(Ordering::Acquire) as f64 / self.rate as f64
    }

    pub fn set_playing(&self, playing: bool) {
        self.shared.playing.store(playing, Ordering::Release);
    }

    pub fn seek(&self, seconds: f64) {
        let sample = (seconds * self.rate as f64).round() as i64;
        // Under the queue lock, so the feeder (which checks the generation under the same lock
        // before pushing) can never add samples from before the seek.
        if let Ok(mut q) = self.shared.queue.lock() {
            q.generation += 1;
            q.seek_to = sample;
            q.samples.clear();
            self.shared.head.store(sample, Ordering::Release);
        }
    }

    pub fn underruns(&self) -> u64 {
        self.shared.underruns.load(Ordering::Relaxed)
    }
}

impl Drop for AudioOut {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn fill<T: Copy + Default>(shared: &Shared, out: &mut [T], channels: usize, convert: impl Fn(f32) -> T) {
    if !shared.playing.load(Ordering::Acquire) {
        out.fill(T::default());
        return;
    }
    let Ok(mut q) = shared.queue.try_lock() else {
        out.fill(T::default());
        return;
    };
    let frames = out.len() / channels.max(1);
    let available = q.samples.len() / channels.max(1);
    let take = frames.min(available);
    for (o, s) in out.iter_mut().zip(q.samples.drain(..take * channels)) {
        *o = convert(s);
    }
    for o in &mut out[take * channels..] {
        *o = T::default();
    }
    if take < frames {
        shared.underruns.fetch_add(1, Ordering::Relaxed);
    }
    shared.head.fetch_add(take as i64, Ordering::AcqRel);
}

/// Decodes ahead of the device at its rate ([`AudioReader`]: exact at the source rate,
/// `rubato` otherwise, each stream placed by its own start time) and maps channels by index
/// (mono is copied to every device channel; extra source channels are dropped).
fn feed(file: PathBuf, origin: Timestamp, rate: u32, channels: u16, shared: Arc<Shared>) {
    let Ok(mut reader) = AudioReader::open(&file, Some(origin), rate) else { return };
    let src_ch = reader.channels().max(1) as usize;
    let ch = channels as usize;
    let mut generation = None;
    let block = 1024;
    let mut src = vec![0f32; block * src_ch];
    let mut out = Vec::with_capacity(block * ch);
    let ahead = rate as usize * ch / 2;
    while !shared.stop.load(Ordering::Acquire) {
        let Ok((g, to, queued)) = shared.queue.lock().map(|q| (q.generation, q.seek_to, q.samples.len())) else {
            return;
        };
        if Some(g) != generation {
            // (Tried again until it is there: from any other place the sound would be out of step.)
            if reader.seek(to).is_err() {
                std::thread::sleep(Duration::from_millis(20));
                continue;
            }
            generation = Some(g);
        }
        if queued > ahead {
            std::thread::sleep(Duration::from_millis(10));
            continue;
        }
        if reader.read(&mut src).is_err() {
            std::thread::sleep(Duration::from_millis(20));
            continue;
        }
        out.clear();
        for frame in src.chunks_exact(src_ch) {
            for c in 0..ch {
                out.push(if src_ch == 1 { frame[0] } else { frame.get(c).copied().unwrap_or(0.0) });
            }
        }
        if let Ok(mut q) = shared.queue.lock()
            && Some(q.generation) == generation
        {
            q.samples.extend(out.iter().copied());
        }
    }
}
