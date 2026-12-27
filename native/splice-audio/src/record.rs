//! Recording an input device to a WAV file (48 kHz, 24 bits), and when each sample was taken.
//!
//! The device's callback ([`Capture::push`]) picks the wanted channels into fixed blocks and hands
//! them to a writer thread through a lock-free ring: it neither allocates, locks nor waits. The
//! writer resamples to 48 kHz where the device has another rate (a windowed sinc at the exact
//! positions, no delay), writes, and brings the file's header up to date every second: whatever
//! happens then, the file is a whole WAV of all but the last second. What the ring could not take
//! is silence of the same length, so what follows stays in its place.
//!
//! **Time.** The device says how long ago the first sample of a buffer was taken; from that and
//! the count of samples follows the moment sample 0 was taken ([`Recorder::taken`]). The caller
//! compares it with the playback clock, which says what was being heard at that moment
//! ([`crate::realtime::Engine::clock_seconds`], the output's own delay included): the two delays
//! are both accounted for, and speech lies where the person heard the picture's sound.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::Error;
use crate::wav::{SampleFormat, WavWriter};

/// The rate recordings are written at.
pub const RATE: u32 = 48_000;
/// Frames in a block of the ring, and blocks in it (over 5 s at 96 kHz).
const FRAMES: usize = 256;
const BLOCKS: usize = 2048;
/// An input that sends nothing for this long has gone away.
const STALLED: Duration = Duration::from_secs(2);

/// Which of the device's channels are recorded (0 is the first).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Channels {
    Mono(u16),
    /// This one and the next.
    Stereo(u16),
}

impl Channels {
    pub fn count(self) -> usize {
        if matches!(self, Channels::Mono(_)) { 1 } else { 2 }
    }

    fn last(self) -> usize {
        match self {
            Channels::Mono(c) => usize::from(c),
            Channels::Stereo(c) => usize::from(c) + 1,
        }
    }
}

#[derive(Clone, Copy)]
struct Block {
    /// The first frame's number since the device started.
    at: u64,
    frames: usize,
    data: [[f32; 2]; FRAMES],
}

struct Shared {
    epoch: Instant,
    rate: u32,
    /// Frames taken by the device.
    taken: AtomicU64,
    /// When frame 0 was taken and when the device last called, ns since `epoch`.
    origin: AtomicI64,
    called: AtomicI64,
    /// The highest sample since it was last asked for (an `f32`'s bits).
    peak: AtomicU32,
    lost: AtomicU64,
    gone: AtomicBool,
    failed: AtomicBool,
    stop: AtomicBool,
}

impl Shared {
    fn new(rate: u32) -> Shared {
        Shared {
            epoch: Instant::now(),
            rate,
            taken: AtomicU64::new(0),
            origin: AtomicI64::new(0),
            called: AtomicI64::new(0),
            peak: AtomicU32::new(0),
            lost: AtomicU64::new(0),
            gone: AtomicBool::new(false),
            failed: AtomicBool::new(false),
            stop: AtomicBool::new(false),
        }
    }

    fn now(&self) -> i64 {
        self.epoch.elapsed().as_nanos() as i64
    }
}

/// The device's end: call [`Capture::push`] with every buffer.
pub struct Capture {
    tx: rtrb::Producer<Block>,
    shared: Arc<Shared>,
    device_channels: usize,
    channels: Channels,
}

impl Capture {
    /// `samples` interleaved samples, read by `at`; the first was taken `ago`. Allocation-free,
    /// lock-free and bounded.
    pub fn push(&mut self, samples: usize, at: impl Fn(usize) -> f32, ago: Duration) {
        let s = &*self.shared;
        let now = s.now();
        let frames = samples / self.device_channels;
        let before = s.taken.load(Ordering::Relaxed);
        let (first, second) = match self.channels {
            Channels::Mono(c) => (usize::from(c), usize::from(c)),
            Channels::Stereo(c) => (usize::from(c), usize::from(c) + 1),
        };
        let mut peak = f32::from_bits(s.peak.load(Ordering::Relaxed));
        let mut done = 0;
        while done < frames {
            let n = (frames - done).min(FRAMES);
            let mut b = Block { at: before + done as u64, frames: n, data: [[0.0; 2]; FRAMES] };
            for (i, to) in b.data[..n].iter_mut().enumerate() {
                let f = (done + i) * self.device_channels;
                for (to, c) in to.iter_mut().zip([first, second]) {
                    let x = at(f + c);
                    *to = if x.is_finite() { x } else { 0.0 };
                    peak = peak.max(to.abs());
                }
            }
            if self.tx.push(b).is_err() {
                s.lost.fetch_add(n as u64, Ordering::Relaxed);
            }
            done += n;
        }
        s.peak.store(peak.to_bits(), Ordering::Relaxed);
        let long = before as i128 * 1_000_000_000 / i128::from(s.rate);
        s.origin.store(now - ago.as_nanos() as i64 - long as i64, Ordering::Relaxed);
        s.called.store(now, Ordering::Relaxed);
        s.taken.store(before + frames as u64, Ordering::Release);
    }

    /// For the device's error callback.
    pub fn reporter(&self) -> Gone {
        Gone(self.shared.clone())
    }
}

/// Says that the device has gone away (one atomic: from any thread).
#[derive(Clone)]
pub struct Gone(Arc<Shared>);

impl Gone {
    pub fn gone(&self) {
        self.0.gone.store(true, Ordering::Release);
    }
}

/// An input device.
pub trait Input {
    fn name(&self) -> String;
    fn rate(&self) -> u32;
    fn channels(&self) -> usize;
    /// Starts handing `capture` what it takes.
    fn start(&mut self, capture: Capture) -> Result<(), Error>;
    /// No call of `capture` comes after this.
    fn stop(&mut self);
}

/// A finished recording.
#[derive(Debug, Clone, PartialEq)]
pub struct Recorded {
    pub path: PathBuf,
    /// Its length at 48 kHz.
    pub frames: u64,
    /// Seconds that did not get to the file in time and are silence.
    pub lost: f64,
    /// Why it ended before it was stopped.
    pub note: Option<String>,
}

/// A recording under way.
pub struct Recorder {
    input: Box<dyn Input>,
    shared: Arc<Shared>,
    writer: Option<std::thread::JoinHandle<(u64, Option<String>)>>,
    path: PathBuf,
}

/// A new file in `folder` for a recording: `name 1.wav`, or the first number that is free.
pub fn new_file(folder: &Path, name: &str, channels: Channels) -> Result<(PathBuf, WavWriter), Error> {
    for n in 1..10_000 {
        let path = folder.join(format!("{name} {n}.wav"));
        match WavWriter::create_new(&path, RATE, channels.count(), SampleFormat::Pcm24) {
            Err(Error::Io(e)) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            r => return r.map(|w| (path, w)),
        }
    }
    Err(Error::Invalid(format!("The folder has recordings {name} 1 to 9999 already.")))
}

impl Recorder {
    /// Records `input` into the file [`new_file`] made.
    pub fn start(input: Box<dyn Input>, channels: Channels, file: (PathBuf, WavWriter)) -> Result<Recorder, Error> {
        let (rate, has) = (input.rate(), input.channels());
        if !(4_000..=768_000).contains(&rate) || channels.last() >= has {
            return Err(Error::Device(format!("{} has {has} channels at {rate} Hz", input.name())));
        }
        let (tx, rx) = rtrb::RingBuffer::new(BLOCKS);
        let shared = Arc::new(Shared::new(rate));
        let (path, wav) = file;
        let s = shared.clone();
        let writer = std::thread::Builder::new()
            .name("splice-record".into())
            .spawn(move || write(rx, wav, channels.count(), &s))
            .map_err(Error::Io)?;
        let capture = Capture { tx, shared: shared.clone(), device_channels: has, channels };
        let mut me = Recorder { input, shared, writer: Some(writer), path };
        // (Not started: dropping it ends the writer.)
        me.input.start(capture)?;
        Ok(me)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// How far into the recording the sample taken at this moment lies, in seconds; `None` until
    /// the device has sent its first.
    pub fn taken(&self, now: Instant) -> Option<f64> {
        if self.shared.taken.load(Ordering::Acquire) == 0 {
            return None;
        }
        let at = now.saturating_duration_since(self.shared.epoch).as_nanos() as i64;
        Some((at - self.shared.origin.load(Ordering::Relaxed)) as f64 * 1e-9)
    }

    /// The highest sample since this was last asked, 1 being full scale.
    pub fn peak(&self) -> f32 {
        f32::from_bits(self.shared.peak.swap(0, Ordering::Relaxed))
    }

    /// Why it can go on no longer.
    pub fn trouble(&self) -> Option<&'static str> {
        let s = &self.shared;
        let quiet = s.now() - s.called.load(Ordering::Relaxed) > STALLED.as_nanos() as i64;
        if s.failed.load(Ordering::Acquire) {
            Some("the file could not be written")
        } else if s.gone.load(Ordering::Acquire) {
            Some("the input device went away")
        } else if quiet && s.taken.load(Ordering::Relaxed) > 0 {
            Some("the input device stopped sending sound")
        } else {
            None
        }
    }

    /// Stops the device and closes the file.
    pub fn finish(mut self) -> Recorded {
        let early = self.trouble().map(str::to_string);
        let (frames, failed) = self.end().unwrap_or((0, Some("the writer stopped".into())));
        let lost = self.shared.lost.load(Ordering::Relaxed) as f64 / f64::from(self.shared.rate);
        Recorded { path: self.path.clone(), frames, lost, note: failed.or(early) }
    }

    fn end(&mut self) -> Option<(u64, Option<String>)> {
        let writer = self.writer.take()?;
        self.input.stop();
        self.shared.stop.store(true, Ordering::Release);
        writer.join().ok()
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.end();
    }
}

/// The writer thread: the frames written, and why it failed.
fn write(mut rx: rtrb::Consumer<Block>, mut wav: WavWriter, channels: usize, s: &Shared) -> (u64, Option<String>) {
    let mut to = Resampler::new(s.rate, channels);
    let (mut next, mut kept) = (0u64, 0u64);
    let mut out = vec![Vec::new(); channels];
    let mut one = |frames: &[[f32; 2]], last: bool, wav: &mut WavWriter| {
        out.iter_mut().for_each(Vec::clear);
        to.push(frames, last, &mut out);
        wav.write_planar(&out, out[0].len())?;
        if last || wav.frames() - kept >= u64::from(RATE) {
            kept = wav.frames();
            wav.keep()?;
        }
        Ok::<(), Error>(())
    };
    let silence = [[0f32; 2]; FRAMES];
    let result = loop {
        // (Asked before the ring is: what came before the stop is still taken.)
        let stop = s.stop.load(Ordering::Acquire);
        match rx.pop() {
            Ok(b) => {
                let r = (|| {
                    while next < b.at {
                        let n = (b.at - next).min(FRAMES as u64) as usize;
                        one(&silence[..n], false, &mut wav)?;
                        next += n as u64;
                    }
                    next = b.at + b.frames as u64;
                    one(&b.data[..b.frames], false, &mut wav)
                })();
                if r.is_err() {
                    break r;
                }
            }
            Err(_) if stop => break one(&[], true, &mut wav),
            Err(_) => std::thread::sleep(Duration::from_millis(5)),
        }
    };
    let frames = wav.frames();
    let failed = result.err().map(|e| e.to_string());
    if failed.is_some() {
        s.failed.store(true, Ordering::Release);
    }
    let closed = wav.finish().err().map(|e| e.to_string());
    (frames, failed.or(closed))
}

/// To 48 kHz, as the sound comes: output sample `n` is the input at `n / 48000` s, by a Blackman
/// windowed sinc (32 zero crossings a side, its cut-off at 0.95 of the lower rate's half).
struct Resampler {
    /// Input samples per output sample, as `step / of` in lowest terms.
    step: u64,
    of: u64,
    half: i64,
    cutoff: f64,
    /// The taps for each of the `of` positions between two samples, made when first needed.
    taps: Vec<Option<Vec<f32>>>,
    /// The input from sample `from` on, by channel.
    input: Vec<std::collections::VecDeque<f32>>,
    from: i64,
    /// Input samples there have been, and output samples made.
    came: i64,
    made: u64,
}

impl Resampler {
    fn new(rate: u32, channels: usize) -> Resampler {
        let gcd = |mut a: u64, mut b: u64| {
            while b != 0 {
                (a, b) = (b, a % b);
            }
            a
        };
        let g = gcd(rate.into(), RATE.into());
        let (step, of) = (u64::from(rate) / g, u64::from(RATE) / g);
        let cutoff = 0.95 * (of as f64 / step as f64).min(1.0);
        let half = (32.0 / cutoff).ceil() as i64;
        Resampler {
            step,
            of,
            half,
            cutoff,
            taps: vec![None; of as usize],
            input: vec![Default::default(); channels],
            from: 0,
            came: 0,
            made: 0,
        }
    }

    /// Takes `frames`; appends to `out` what can be made, and with `last` all that is left.
    fn push(&mut self, frames: &[[f32; 2]], last: bool, out: &mut [Vec<f32>]) {
        for (c, q) in self.input.iter_mut().enumerate() {
            q.extend(frames.iter().map(|f| f[c]));
        }
        self.came += frames.len() as i64;
        if self.step == self.of {
            for (q, o) in self.input.iter_mut().zip(out) {
                o.extend(q.drain(..));
            }
            return;
        }
        loop {
            let at = self.made * self.step;
            let (whole, phase) = ((at / self.of) as i64, (at % self.of) as usize);
            if if last { whole >= self.came } else { whole + self.half >= self.came } {
                break;
            }
            let (half, cutoff, of) = (self.half, self.cutoff, self.of);
            let taps = self.taps[phase].get_or_insert_with(|| kernel(phase as f64 / of as f64, half, cutoff));
            let first = whole - half + 1;
            for (q, o) in self.input.iter().zip(out.iter_mut()) {
                let sum = |(j, t): (usize, &f32)| {
                    let i = first + j as i64 - self.from;
                    if i < 0 { 0.0 } else { f64::from(*t) * f64::from(q.get(i as usize).copied().unwrap_or(0.0)) }
                };
                o.push(taps.iter().enumerate().map(sum).sum::<f64>() as f32);
            }
            self.made += 1;
        }
        // What no later sample reaches back to.
        let next = (self.made * self.step / self.of) as i64 - self.half + 1;
        let gone = (next - self.from).clamp(0, self.input[0].len() as i64);
        self.input.iter_mut().for_each(|q| drop(q.drain(..gone as usize)));
        self.from += gone;
    }
}

fn kernel(phase: f64, half: i64, cutoff: f64) -> Vec<f32> {
    use std::f64::consts::PI;
    let tap = |j: i64| {
        let x = j as f64 - phase;
        let w = x / half as f64;
        let window = if w.abs() < 1.0 { 0.42 + 0.5 * (PI * w).cos() + 0.08 * (2.0 * PI * w).cos() } else { 0.0 };
        let y = PI * cutoff * x;
        window * if y == 0.0 { 1.0 } else { y.sin() / y }
    };
    let taps: Vec<f64> = (-half + 1..=half).map(tap).collect();
    let total: f64 = taps.iter().sum();
    taps.iter().map(|t| (t / total) as f32).collect()
}

/// Every input device of every host.
#[cfg(feature = "device")]
pub fn inputs() -> Vec<crate::realtime::DeviceInfo> {
    use cpal::traits::{DeviceTrait, HostTrait};
    let mut out = Vec::new();
    for id in cpal::available_hosts() {
        let Ok(host) = cpal::host_from_id(id) else { continue };
        let name = |d: &cpal::Device| d.description().map(|x| x.name().to_string()).unwrap_or_else(|_| "?".into());
        let default = host.default_input_device().map(|d| name(&d));
        for d in host.input_devices().into_iter().flatten() {
            let def = d.default_input_config().ok();
            let most = |c: cpal::SupportedInputConfigs| c.map(|r| usize::from(r.channels())).max().unwrap_or(0);
            out.push(crate::realtime::DeviceInfo {
                host: id.name().to_string(),
                id: d.id().map(|i| i.to_string()).unwrap_or_else(|_| name(&d)),
                default: Some(name(&d)) == default,
                name: name(&d),
                max_channels: d.supported_input_configs().map(most).unwrap_or(0),
                default_rate: def.as_ref().map(|c| c.sample_rate()),
                default_channels: def.as_ref().map(|c| usize::from(c.channels())),
            });
        }
    }
    out
}

/// The channels of the input [`CpalInput::open`] opens without a name.
#[cfg(feature = "device")]
pub fn default_channels() -> Option<usize> {
    use cpal::traits::{DeviceTrait, HostTrait};
    let device = cpal::default_host().default_input_device()?;
    device.supported_input_configs().ok()?.map(|r| usize::from(r.channels())).max()
}

/// A `cpal` input device.
#[cfg(feature = "device")]
pub struct CpalInput {
    device: cpal::Device,
    name: String,
    config: cpal::StreamConfig,
    format: cpal::SampleFormat,
    stream: Option<cpal::Stream>,
}

#[cfg(feature = "device")]
impl CpalInput {
    /// The device of this name or id (any host), or the default input; at 48 kHz where it can.
    pub fn open(name: Option<&str>) -> Result<CpalInput, Error> {
        use cpal::traits::{DeviceTrait, HostTrait};
        let named = |d: &cpal::Device| d.description().map(|x| x.name().to_string()).unwrap_or_default();
        let device = match name {
            None => cpal::default_host()
                .default_input_device()
                .ok_or_else(|| Error::Device("There is no sound input device.".into()))?,
            Some(want) => cpal::available_hosts()
                .into_iter()
                .filter_map(|id| cpal::host_from_id(id).ok())
                .flat_map(|h| h.input_devices().into_iter().flatten().collect::<Vec<_>>())
                .find(|d| named(d) == want || d.id().is_ok_and(|i| i.to_string() == want))
                .ok_or_else(|| Error::Device(format!("The input device {want} is not there.")))?,
        };
        let name = named(&device);
        let say = |e: cpal::Error| Error::Device(format!("{name}: {e}"));
        let mut chosen = device.default_input_config().map_err(say)?;
        if chosen.sample_rate() != RATE
            && let Ok(all) = device.supported_input_configs()
            && let Some(c) = all
                .filter(|r| r.channels() == chosen.channels() && readable(r.sample_format()))
                .find_map(|r| r.try_with_sample_rate(RATE))
        {
            chosen = c;
        }
        let (config, format) = (chosen.config(), chosen.sample_format());
        Ok(CpalInput { device, name, config, format, stream: None })
    }

    fn build<T: cpal::SizedSample>(&self, mut capture: Capture) -> Result<cpal::Stream, cpal::Error>
    where
        f32: cpal::FromSample<T>,
    {
        use cpal::traits::DeviceTrait;
        let gone = capture.reporter();
        let error = move |e: cpal::Error| {
            // (Atomics only: this may run on the audio thread. The rest it gets over by itself, or
            // sends nothing more, which is noticed.)
            if e.kind() == cpal::ErrorKind::DeviceNotAvailable {
                gone.gone();
            }
        };
        let data = move |d: &[T], info: &cpal::InputCallbackInfo| {
            let t = info.timestamp();
            let ago = t.callback.duration_since(t.capture);
            capture.push(d.len(), |i| cpal::Sample::from_sample(d[i]), ago);
        };
        self.device.build_input_stream(self.config, data, error, None)
    }
}

#[cfg(feature = "device")]
fn readable(f: cpal::SampleFormat) -> bool {
    use cpal::SampleFormat::{F32, I16, I24, I32, U8, U16};
    matches!(f, F32 | I16 | I24 | I32 | U8 | U16)
}

#[cfg(feature = "device")]
impl Input for CpalInput {
    fn name(&self) -> String {
        self.name.clone()
    }
    fn rate(&self) -> u32 {
        self.config.sample_rate
    }
    fn channels(&self) -> usize {
        self.config.channels.into()
    }
    fn start(&mut self, capture: Capture) -> Result<(), Error> {
        use cpal::traits::StreamTrait;
        let stream = match self.format {
            cpal::SampleFormat::F32 => self.build::<f32>(capture),
            cpal::SampleFormat::I16 => self.build::<i16>(capture),
            cpal::SampleFormat::I24 => self.build::<cpal::I24>(capture),
            cpal::SampleFormat::I32 => self.build::<i32>(capture),
            cpal::SampleFormat::U8 => self.build::<u8>(capture),
            cpal::SampleFormat::U16 => self.build::<u16>(capture),
            other => return Err(Error::Device(format!("{}: samples of {other:?} are not read", self.name))),
        };
        let stream = stream.map_err(|e| Error::Device(format!("{}: {e}", self.name)))?;
        stream.play().map_err(|e| Error::Device(format!("{}: {e}", self.name)))?;
        self.stream = Some(stream);
        Ok(())
    }
    fn stop(&mut self) {
        self.stream = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_the_ring_could_not_take_is_silence_of_its_length() {
        let dir = std::env::temp_dir().join(format!("splice-record-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (path, wav) = new_file(&dir, "Full", Channels::Mono(0)).unwrap();
        let shared = Arc::new(Shared::new(RATE));
        let (tx, mut rx) = rtrb::RingBuffer::new(4);
        let mut c = Capture { tx, shared: shared.clone(), device_channels: 1, channels: Channels::Mono(0) };
        let code = |n: usize| (n + 1) as f32 / 8192.0;
        // Eight blocks for four places, and then one more, once there is room again.
        c.push(8 * FRAMES, code, Duration::ZERO);
        let (big, mut to) = rtrb::RingBuffer::new(16);
        let mut tx = big;
        while let Ok(b) = rx.pop() {
            tx.push(b).unwrap();
        }
        c.push(FRAMES, |i| if i == 0 { f32::NAN } else { code(8 * FRAMES + i) }, Duration::ZERO);
        tx.push(rx.pop().unwrap()).unwrap();
        std::mem::swap(&mut rx, &mut to);
        shared.stop.store(true, Ordering::Release);
        assert_eq!(write(rx, wav, 1, &shared), (9 * FRAMES as u64, None));
        assert_eq!(shared.lost.load(Ordering::Relaxed), 4 * FRAMES as u64);
        let w = crate::wav::read(&path).unwrap().data.swap_remove(0);
        let right = |(n, x): (usize, &f32)| {
            let lost = (4 * FRAMES..8 * FRAMES).contains(&n) || n == 8 * FRAMES;
            (x - if lost { 0.0 } else { code(n) }).abs() < 1e-6
        };
        assert!(w.len() == 9 * FRAMES && w.iter().enumerate().all(right));
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn a_tone_at_another_rate_is_the_same_tone_at_48_khz_with_no_delay() {
        for rate in [44_100u32, 96_000, 16_000, 47_999] {
            let tone = |t: f64| (std::f64::consts::TAU * 997.0 * t).sin();
            let input: Vec<[f32; 2]> = (0..rate as usize)
                .map(|n| {
                    let x = tone(n as f64 / f64::from(rate)) as f32;
                    [x, -x]
                })
                .collect();
            let mut r = Resampler::new(rate, 2);
            let mut out = vec![Vec::new(); 2];
            // In odd pieces, as devices send them.
            for piece in input.chunks(337) {
                r.push(piece, false, &mut out);
            }
            r.push(&[], true, &mut out);
            assert!((out[0].len() as i64 - 48_000).abs() <= 1, "{rate}: {}", out[0].len());
            let worst = (200..47_800).map(|n| (f64::from(out[0][n]) - tone(n as f64 / 48e3)).abs()).fold(0.0, f64::max);
            assert!(worst < 2e-4, "{rate} Hz: {worst}");
            assert!(out[0].iter().zip(&out[1]).all(|(a, b)| *a == -*b));
        }
    }
}
