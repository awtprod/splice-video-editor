//! Audio output through `cpal`, and the audio clock that video follows.
//!
//! An audio thread decodes ahead into a queue at the device's rate and channel count; the
//! device callback drains it. The clock is the timeline sample of the next sample the device
//! will play, so the picture is timed by what is heard. With no device (or a failure to open
//! one) the player runs on the wall clock instead and says so.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use splice_media::{AudioDecoder, Timestamp};

struct Shared {
    queue: Mutex<VecDeque<f32>>,
    /// Timeline sample (device rate) of the first sample in `queue`.
    head: AtomicI64,
    playing: AtomicBool,
    /// Bumped by every seek so the decode thread restarts.
    generation: AtomicU64,
    seek_to: AtomicI64,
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
        let probe = AudioDecoder::open(&file, Some(origin)).map_err(|e| format!("no audio: {e}"))?;
        let src_rate = probe.info().rate;
        drop(probe);
        let host = cpal::default_host();
        let device = host.default_output_device().ok_or("no audio output device")?;
        let name = device.description().map(|d| format!("{d:?}")).unwrap_or_else(|_| "default".into());
        let supported = device.default_output_config().map_err(|e| format!("audio device: {e}"))?;
        let rate = supported.sample_rate();
        let channels = supported.channels();
        let config = cpal::StreamConfig { channels, sample_rate: rate, buffer_size: cpal::BufferSize::Default };
        let shared = Arc::new(Shared {
            queue: Mutex::new(VecDeque::new()),
            head: AtomicI64::new(0),
            playing: AtomicBool::new(false),
            generation: AtomicU64::new(0),
            seek_to: AtomicI64::new(0),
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
        let thread = std::thread::spawn(move || feed(file, origin, src_rate, rate, channels, feeder));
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
            self.shared.generation.fetch_add(1, Ordering::AcqRel);
            self.shared.seek_to.store(sample, Ordering::Release);
            self.shared.head.store(sample, Ordering::Release);
            q.clear();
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
    let available = q.len() / channels.max(1);
    let take = frames.min(available);
    for (o, s) in out.iter_mut().zip(q.drain(..take * channels)) {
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

/// Decodes ahead of the device, resampling linearly to the device rate and mapping channels
/// (a proof-of-concept resampler; the plan's `rubato` replaces it).
fn feed(file: PathBuf, origin: Timestamp, src_rate: u32, rate: u32, channels: u16, shared: Arc<Shared>) {
    let Ok(mut dec) = AudioDecoder::open(&file, Some(origin)) else { return };
    let ratio = src_rate as f64 / rate as f64;
    let ch = channels as usize;
    let mut generation = u64::MAX;
    let mut src: Vec<f32> = Vec::new(); // interleaved at the source rate, source channels
    let mut src_channels;
    let mut src_first = 0i64; // source sample index of src[0]
    let mut next_out = 0i64; // device-rate timeline sample to produce next
    let ahead = rate as usize * ch / 2;
    while !shared.stop.load(Ordering::Acquire) {
        let g = shared.generation.load(Ordering::Acquire);
        if g != generation {
            generation = g;
            next_out = shared.seek_to.load(Ordering::Acquire);
            let src_at = (next_out as f64 * ratio).floor() as i64;
            let _ = dec.seek_sample(src_at.max(0));
            src.clear();
            src_first = src_at.max(0);
        }
        let queued = shared.queue.lock().map(|q| q.len()).unwrap_or(0);
        if queued > ahead {
            std::thread::sleep(Duration::from_millis(10));
            continue;
        }
        let block = match dec.next_block() {
            Ok(Some(b)) => b,
            // One bad packet: skip it.
            Err(e) if !e.is_fatal() => continue,
            _ => {
                std::thread::sleep(Duration::from_millis(20));
                continue;
            }
        };
        if src.is_empty() {
            src_first = block.first_sample;
        }
        src_channels = block.channels.max(1) as usize;
        src.extend_from_slice(&block.samples);
        let src_frames = (src.len() / src_channels) as i64;
        let mut out = Vec::with_capacity(4096 * ch);
        let mut pre_roll = 0i64;
        loop {
            let pos = next_out as f64 * ratio - src_first as f64;
            let i = pos.floor() as i64;
            if i + 1 >= src_frames {
                break;
            }
            if i < 0 {
                // Before the first decoded sample (audio starts after this point): silence.
                out.extend(std::iter::repeat_n(0.0, ch));
                next_out += 1;
                pre_roll += 1;
                if pre_roll > rate as i64 {
                    break;
                }
                continue;
            }
            let t = (pos - i as f64) as f32;
            for c in 0..ch {
                let sc = c.min(src_channels - 1);
                let a = src[i as usize * src_channels + sc];
                let b = src[(i as usize + 1) * src_channels + sc];
                out.push(a + (b - a) * t);
            }
            next_out += 1;
        }
        // Drop consumed source samples, keeping one for interpolation.
        let consumed = ((next_out as f64 * ratio).floor() as i64 - src_first - 1).clamp(0, src_frames);
        src.drain(..consumed as usize * src_channels);
        src_first += consumed;
        if let Ok(mut q) = shared.queue.lock()
            && shared.generation.load(Ordering::Acquire) == generation
        {
            q.extend(out);
        }
    }
}
