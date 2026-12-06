//! Playback through an audio device.
//!
//! Three parts:
//!
//! - **The device callback** ([`Callback`]) runs on the driver's thread. It never allocates,
//!   locks or blocks: it pops ready-made blocks from a lock-free ring (`rtrb`), maps the
//!   program's channels to the device's ([`DeviceMap`]), counts underruns, updates the meters
//!   and publishes the clock.
//! - **The feeder** (a normal thread) owns the [`Mixer`]: it renders blocks ahead of the device
//!   (decoding, effects, stretching: anything that may allocate or wait) according to the
//!   transport (play, pause, seek, shuttle rate, scrub) and pushes them into the ring.
//! - **The device layer** ([`Device`]): `cpal` ([`CpalDevice`]: WASAPI/ASIO on Windows,
//!   ALSA/PipeWire/JACK on Linux) or [`NullDevice`] (a paced clock with no hardware, for tests
//!   and machines without sound). The engine sees only the trait.
//!
//! **Clock.** Every block carries the timeline position of its first frame and the timeline
//! step per frame (the shuttle rate). At each callback the device's output latency (cpal's
//! playback minus callback instant) is added, so [`Engine::clock`] answers "which timeline
//! sample is the listener hearing now", the picture's clock.
//!
//! **Seeks** bump a generation: the callback drops blocks of older generations at once, so a
//! seek is heard within one block of the feeder's render (about 5 ms) rather than after the
//! ring drains.

use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::Error;
use crate::layout::{DeviceMap, Layout};
use crate::mixer::{Mixer, MixerOptions};
use crate::plan::Plan;
use crate::source::SourceProvider;

/// Frames per ring block.
pub const BLOCK_FRAMES: usize = 256;
/// Most program channels a block carries.
pub const MAX_CHANNELS: usize = 8;
/// Most device channels the meters report.
pub const METER_CHANNELS: usize = 16;

/// One block of program audio in the ring.
#[derive(Clone, Copy)]
pub struct Block {
    generation: u64,
    /// Timeline position (output-rate samples) of frame 0, and the timeline step per frame.
    position: f64,
    step: f64,
    frames: usize,
    /// Playback stops once this block has played (the end of a scrub grain).
    end: bool,
    data: [f32; BLOCK_FRAMES * MAX_CHANNELS],
}

impl Default for Block {
    fn default() -> Block {
        Block {
            generation: 0,
            position: 0.0,
            step: 1.0,
            frames: 0,
            end: false,
            data: [0.0; BLOCK_FRAMES * MAX_CHANNELS],
        }
    }
}

/// What the callback publishes and the transport sets: atomics only.
pub struct Shared {
    /// Blocks of this generation are played; others are dropped.
    accept: AtomicU64,
    playing: AtomicBool,
    underruns: AtomicU64,
    /// Callbacks that ran (diagnostics).
    callbacks: AtomicU64,
    /// Clock: a seqlock over (position bits, wall nanoseconds, step bits).
    clock_seq: AtomicU64,
    clock_pos: AtomicU64,
    clock_wall: AtomicI64,
    clock_step: AtomicU64,
    /// Peak (f32 bits, ≥ 0) since the last read, and a 300 ms RMS, per device channel.
    peak: [AtomicU32; METER_CHANNELS],
    rms: [AtomicU32; METER_CHANNELS],
    /// Output latency the device reports, nanoseconds.
    latency_ns: AtomicU64,
    epoch: Instant,
}

impl Shared {
    fn new() -> Shared {
        Shared {
            accept: AtomicU64::new(0),
            playing: AtomicBool::new(false),
            underruns: AtomicU64::new(0),
            callbacks: AtomicU64::new(0),
            clock_seq: AtomicU64::new(0),
            clock_pos: AtomicU64::new(0f64.to_bits()),
            clock_wall: AtomicI64::new(0),
            clock_step: AtomicU64::new(0f64.to_bits()),
            peak: std::array::from_fn(|_| AtomicU32::new(0)),
            rms: std::array::from_fn(|_| AtomicU32::new(0)),
            latency_ns: AtomicU64::new(0),
            epoch: Instant::now(),
        }
    }

    fn publish_clock(&self, position: f64, wall_ns: i64, step: f64) {
        self.clock_seq.fetch_add(1, Ordering::AcqRel);
        self.clock_pos.store(position.to_bits(), Ordering::Release);
        self.clock_wall.store(wall_ns, Ordering::Release);
        self.clock_step.store(step.to_bits(), Ordering::Release);
        self.clock_seq.fetch_add(1, Ordering::AcqRel);
    }

    /// (position, wall nanoseconds, step) as last published.
    fn read_clock(&self) -> (f64, i64, f64) {
        loop {
            let s0 = self.clock_seq.load(Ordering::Acquire);
            if s0 % 2 == 1 {
                std::hint::spin_loop();
                continue;
            }
            let p = f64::from_bits(self.clock_pos.load(Ordering::Acquire));
            let w = self.clock_wall.load(Ordering::Acquire);
            let st = f64::from_bits(self.clock_step.load(Ordering::Acquire));
            if self.clock_seq.load(Ordering::Acquire) == s0 {
                return (p, w, st);
            }
        }
    }

    fn now_ns(&self) -> i64 {
        self.epoch.elapsed().as_nanos() as i64
    }
}

/// The device-thread side: owns the ring's consumer and the block being played.
pub struct Callback {
    rx: rtrb::Consumer<Block>,
    shared: Arc<Shared>,
    map: DeviceMap,
    program_channels: usize,
    current: Block,
    /// Frames of `current` already played.
    used: usize,
    have: bool,
    rms_state: [f32; METER_CHANNELS],
    rms_coeff: f32,
    /// Timeline position just after the last frame played.
    heard_end: f64,
}

impl Callback {
    /// Fills an interleaved device buffer. `latency` is the time from now until its first
    /// frame is heard. Allocation-free and lock-free.
    pub fn fill(&mut self, out: &mut [f32], latency: Duration) {
        let shared = &*self.shared;
        shared.callbacks.fetch_add(1, Ordering::Relaxed);
        let dch = self.map.device_channels.max(1);
        let frames = out.len() / dch;
        let now = shared.now_ns();
        let heard_at = now + latency.as_nanos() as i64;
        shared.latency_ns.store(latency.as_nanos() as u64, Ordering::Relaxed);
        let accept = shared.accept.load(Ordering::Acquire);
        let playing = shared.playing.load(Ordering::Acquire);
        let mut first_pos: Option<(f64, f64)> = None;
        let mut playing = playing;
        let mut i = 0;
        while i < frames {
            if !playing {
                break;
            }
            if self.have && self.used >= self.current.frames && self.current.end && self.current.generation == accept {
                // The last block of a scrub grain has played: stop until the next command.
                self.have = false;
                shared.playing.store(false, Ordering::Release);
                playing = false;
                break;
            }
            if !self.have || self.used >= self.current.frames || self.current.generation != accept {
                // Next block of the accepted generation (stale ones are dropped).
                let mut found = false;
                while let Ok(b) = self.rx.pop() {
                    if b.generation == accept {
                        self.current = b;
                        self.used = 0;
                        self.have = true;
                        found = true;
                        break;
                    }
                }
                if !found {
                    self.have = false;
                    shared.underruns.fetch_add(1, Ordering::Relaxed);
                    break;
                }
            }
            let b = &self.current;
            if first_pos.is_none() {
                first_pos = Some((b.position + self.used as f64 * b.step, b.step));
            }
            let pc = self.program_channels;
            let take = (b.frames - self.used).min(frames - i);
            for k in 0..take {
                let src = &b.data[(self.used + k) * pc..(self.used + k + 1) * pc];
                let dst = &mut out[(i + k) * dch..(i + k + 1) * dch];
                self.map.map(src, dst);
            }
            self.used += take;
            i += take;
            self.heard_end = b.position + self.used as f64 * b.step;
        }
        for x in &mut out[i * dch..] {
            *x = 0.0;
        }
        match (first_pos, playing) {
            (Some((pos, step)), true) => shared.publish_clock(pos, heard_at, step),
            // Stopped (paused, or a scrub grain ended): the clock holds after the last frame played.
            (Some(_), false) => shared.publish_clock(self.heard_end, heard_at, 0.0),
            (None, false) => {
                let (p, _, _) = shared.read_clock();
                shared.publish_clock(p, heard_at, 0.0);
            }
            (None, true) => {}
        }
        // Meters: what the device plays.
        for c in 0..dch.min(METER_CHANNELS) {
            let mut peak = 0f32;
            let mut ms = self.rms_state[c];
            for f in 0..frames {
                let x = out[f * dch + c];
                peak = peak.max(x.abs());
                ms += self.rms_coeff * (x * x - ms);
            }
            self.rms_state[c] = ms;
            shared.peak[c].fetch_max(peak.to_bits(), Ordering::Relaxed);
            shared.rms[c].store(ms.max(0.0).sqrt().to_bits(), Ordering::Relaxed);
        }
    }
}

/// A device's description.
#[derive(Debug, Clone, serde::Serialize)]
pub struct DeviceInfo {
    pub host: String,
    pub name: String,
    pub id: String,
    pub default: bool,
    /// Largest channel count it offers.
    pub max_channels: usize,
    pub default_rate: Option<u32>,
    pub default_channels: Option<usize>,
}

/// An output device the engine can drive.
pub trait Device {
    fn name(&self) -> String;
    fn rate(&self) -> u32;
    fn channels(&self) -> usize;
    /// Starts calling `callback` on the device's thread.
    fn start(&mut self, callback: Callback) -> Result<(), Error>;
    fn stop(&mut self);
}

/// A paced device with no hardware: a thread that asks for `period` frames every period, the
/// way a driver does. Its callback buffer is allocated once, before the first call.
pub struct NullDevice {
    rate: u32,
    channels: usize,
    period: usize,
    latency: Duration,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<Callback>>,
    /// Calls this before each callback on the device thread (tests mark the thread).
    pub on_thread: Option<Box<dyn Fn() + Send>>,
}

impl NullDevice {
    pub fn new(rate: u32, channels: usize, period: usize) -> NullDevice {
        NullDevice {
            rate,
            channels,
            period,
            latency: Duration::from_millis(10),
            stop: Arc::new(AtomicBool::new(false)),
            thread: None,
            on_thread: None,
        }
    }
}

impl Device for NullDevice {
    fn name(&self) -> String {
        "null (no hardware)".into()
    }
    fn rate(&self) -> u32 {
        self.rate
    }
    fn channels(&self) -> usize {
        self.channels
    }
    fn start(&mut self, mut callback: Callback) -> Result<(), Error> {
        let (rate, channels, period, latency) = (self.rate, self.channels, self.period, self.latency);
        let stop = self.stop.clone();
        let hook = self.on_thread.take();
        self.thread = Some(std::thread::spawn(move || {
            let mut buf = vec![0f32; period * channels];
            let start = Instant::now();
            let mut n: u64 = 0;
            if let Some(h) = &hook {
                h();
            }
            while !stop.load(Ordering::Acquire) {
                callback.fill(&mut buf, latency);
                n += 1;
                let due = start + Duration::from_secs_f64(n as f64 * period as f64 / rate as f64);
                if let Some(wait) = due.checked_duration_since(Instant::now()) {
                    std::thread::sleep(wait);
                }
            }
            callback
        }));
        Ok(())
    }
    fn stop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Transport commands to the feeder.
enum Command {
    Play,
    Pause,
    Seek(i64),
    Rate(f64),
    Scrub(i64),
    Plan(Arc<Plan>),
    Stop,
}

/// Feeder statistics.
#[derive(Debug, Clone, Copy, Default, serde::Serialize)]
pub struct Stats {
    pub underruns: u64,
    pub callbacks: u64,
    pub blocks_rendered: u64,
    /// Longest render of one block, microseconds.
    pub worst_block_us: u64,
    pub output_latency_ms: f64,
}

/// Seconds of audio a scrub plays at each position.
pub const SCRUB_SECONDS: f64 = 0.06;

/// Realtime playback of a plan.
pub struct Engine {
    shared: Arc<Shared>,
    tx: mpsc::Sender<Command>,
    feeder: Option<std::thread::JoinHandle<()>>,
    device: Box<dyn Device>,
    stats: Arc<Mutex<Stats>>,
    rate: u32,
    layout: Layout,
    device_channels: usize,
}

/// How the engine plays.
#[derive(Debug, Clone)]
pub struct EngineOptions {
    /// The program layout (stereo, or 5.1 to monitor surround on a 6+ channel device).
    pub layout: Layout,
    /// Ring depth in blocks (latency of the feeder's lead).
    pub ring_blocks: usize,
}

impl Default for EngineOptions {
    fn default() -> EngineOptions {
        EngineOptions { layout: Layout::Stereo, ring_blocks: 16 }
    }
}

impl Engine {
    /// Starts playback of `plan` on `device` (paused, at sample 0).
    pub fn start(
        plan: Arc<Plan>,
        provider: Arc<dyn SourceProvider>,
        mut device: Box<dyn Device>,
        options: EngineOptions,
    ) -> Result<Engine, Error> {
        let rate = device.rate();
        let layout = options.layout;
        if layout.channels() > MAX_CHANNELS {
            return Err(Error::Device("too many program channels".into()));
        }
        let shared = Arc::new(Shared::new());
        let (prod, cons) = rtrb::RingBuffer::<Block>::new(options.ring_blocks.max(2));
        let device_channels = device.channels();
        let callback = Callback {
            rx: cons,
            shared: shared.clone(),
            map: DeviceMap { program: layout, device_channels },
            program_channels: layout.channels(),
            current: Block::default(),
            used: 0,
            have: false,
            rms_state: [0.0; METER_CHANNELS],
            rms_coeff: 1.0 - (-1.0 / (0.3 * rate as f32)).exp(),
            heard_end: 0.0,
        };
        let (tx, rx) = mpsc::channel();
        let stats = Arc::new(Mutex::new(Stats::default()));
        let opts = MixerOptions { rate, layout, preroll: rate as usize / 4, ..Default::default() };
        let mixer = Mixer::new(plan, provider.clone(), opts);
        let feeder = {
            let shared = shared.clone();
            let stats = stats.clone();
            std::thread::Builder::new()
                .name("splice-audio-feeder".into())
                .spawn(move || feed(mixer, provider, prod, rx, shared, stats))
                .map_err(Error::Io)?
        };
        device.start(callback)?;
        Ok(Engine { shared, tx, feeder: Some(feeder), device, stats, rate, layout, device_channels })
    }

    pub fn rate(&self) -> u32 {
        self.rate
    }
    pub fn layout(&self) -> Layout {
        self.layout
    }
    pub fn device_name(&self) -> String {
        self.device.name()
    }
    pub fn device_channels(&self) -> usize {
        self.device_channels
    }

    pub fn play(&self) {
        let _ = self.tx.send(Command::Play);
    }
    pub fn pause(&self) {
        let _ = self.tx.send(Command::Pause);
    }
    /// Moves the playhead to output-rate timeline sample `sample`.
    pub fn seek(&self, sample: i64) {
        let _ = self.tx.send(Command::Seek(sample));
    }
    /// Shuttle rate (J/K/L): 1 normal, 2/4/8 faster, negative backwards, 0 stops.
    pub fn set_rate(&self, rate: f64) {
        let _ = self.tx.send(Command::Rate(rate));
    }
    /// Plays a short grain at `sample` (dragging the playhead).
    pub fn scrub(&self, sample: i64) {
        let _ = self.tx.send(Command::Scrub(sample));
    }
    /// Swaps in an edited plan at the current position.
    pub fn set_plan(&self, plan: Arc<Plan>) {
        let _ = self.tx.send(Command::Plan(plan));
    }

    /// The timeline position being heard now, in output-rate samples (the picture follows it):
    /// the last block position the device took, advanced by the time since it was heard.
    pub fn clock(&self) -> f64 {
        let (pos, heard_at, step) = self.shared.read_clock();
        let now = self.shared.now_ns();
        pos + (now - heard_at) as f64 * 1e-9 * self.rate as f64 * step
    }

    /// Clock in seconds.
    pub fn clock_seconds(&self) -> f64 {
        self.clock() / self.rate as f64
    }

    /// Peak (since the last call) and RMS (300 ms) per device channel, linear.
    pub fn meters(&self) -> Vec<(f32, f32)> {
        (0..self.device_channels.min(METER_CHANNELS))
            .map(|c| {
                (
                    f32::from_bits(self.shared.peak[c].swap(0, Ordering::Relaxed)),
                    f32::from_bits(self.shared.rms[c].load(Ordering::Relaxed)),
                )
            })
            .collect()
    }

    pub fn stats(&self) -> Stats {
        let mut s = self.stats.lock().map(|s| *s).unwrap_or_default();
        s.underruns = self.shared.underruns.load(Ordering::Relaxed);
        s.callbacks = self.shared.callbacks.load(Ordering::Relaxed);
        s.output_latency_ms = self.shared.latency_ns.load(Ordering::Relaxed) as f64 / 1e6;
        s
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        let _ = self.tx.send(Command::Stop);
        self.device.stop();
        if let Some(t) = self.feeder.take() {
            let _ = t.join();
        }
    }
}

/// The feeder: renders blocks for the transport and keeps the ring full.
fn feed(
    mut mixer: Mixer,
    provider: Arc<dyn SourceProvider>,
    mut tx: rtrb::Producer<Block>,
    rx: mpsc::Receiver<Command>,
    shared: Arc<Shared>,
    stats: Arc<Mutex<Stats>>,
) {
    let ch = mixer.output_layout().channels();
    let mut generation = 0u64;
    let mut playing = false;
    let mut rate = 1.0f64;
    let mut pos = 0f64; // timeline sample of the next block's first frame
    let mut scrub: Option<(i64, usize)> = None; // (position, frames left)
    let mut planar = vec![vec![0f32; BLOCK_FRAMES * 9]; ch];
    // A chunk of timeline rendered forward, played from (for reverse and fast shuttle).
    let mut chunk: Vec<Vec<f32>> = vec![Vec::new(); ch];
    let mut chunk_start = i64::MIN;
    let mut block = Block::default();
    let mut rendered = 0u64;
    let mut worst = 0u64;
    let bump = |g: &mut u64, shared: &Shared| {
        *g += 1;
        shared.accept.store(*g, Ordering::Release);
    };
    loop {
        // Commands first (never wait while there is room and something to play).
        let wait =
            if (playing || scrub.is_some()) && tx.slots() > 0 { Duration::ZERO } else { Duration::from_millis(2) };
        match rx.recv_timeout(wait) {
            Ok(cmd) => {
                match cmd {
                    Command::Play => {
                        playing = true;
                        scrub = None;
                        bump(&mut generation, &shared);
                        shared.playing.store(true, Ordering::Release);
                    }
                    Command::Pause => {
                        playing = false;
                        shared.playing.store(false, Ordering::Release);
                        bump(&mut generation, &shared);
                        pos = shared.read_clock().0.round();
                    }
                    Command::Seek(s) => {
                        pos = s as f64;
                        bump(&mut generation, &shared);
                        shared.publish_clock(pos, shared.now_ns(), 0.0);
                    }
                    Command::Rate(r) => {
                        if r == 0.0 {
                            playing = false;
                            shared.playing.store(false, Ordering::Release);
                        } else {
                            rate = r.clamp(-16.0, 16.0);
                            playing = true;
                            shared.playing.store(true, Ordering::Release);
                        }
                        // Continue from what is heard, not from what was queued.
                        pos = shared.read_clock().0.round();
                        bump(&mut generation, &shared);
                    }
                    Command::Scrub(s) => {
                        playing = false;
                        rate = 1.0;
                        pos = s as f64;
                        scrub = Some((s, (SCRUB_SECONDS * mixer.rate() as f64) as usize));
                        bump(&mut generation, &shared);
                        shared.playing.store(true, Ordering::Release);
                    }
                    Command::Plan(p) => {
                        let opts = mixer.options().clone();
                        mixer = Mixer::new(p, provider.clone(), opts);
                        chunk_start = i64::MIN;
                        pos = shared.read_clock().0.round();
                        bump(&mut generation, &shared);
                    }
                    Command::Stop => return,
                }
                continue;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        }
        if tx.slots() == 0 || !(playing || scrub.is_some()) {
            if scrub.is_none() && !playing {
                continue;
            }
            std::thread::sleep(Duration::from_micros(500));
            continue;
        }
        let t0 = Instant::now();
        let n = BLOCK_FRAMES;
        block.generation = generation;
        block.frames = n;
        block.position = pos;
        block.end = false;
        if let Some((at, left)) = scrub {
            // A scrub grain: normal speed, faded in and out over 2 ms.
            let take = n.min(left);
            if mixer.render(pos as i64, &mut planar, take).is_err() {
                scrub = None;
                continue;
            }
            let total = (SCRUB_SECONDS * mixer.rate() as f64) as usize;
            let ramp = (0.002 * mixer.rate() as f64) as usize;
            for i in 0..n {
                let done = total - left + i;
                let g = if i >= take { 0.0 } else { (done.min(total - done) as f32 / ramp as f32).min(1.0) };
                for c in 0..ch {
                    block.data[i * ch + c] = if i < take { planar[c][i] * g } else { 0.0 };
                }
            }
            block.step = 1.0;
            pos += take as f64;
            scrub = if left > take { Some((at, left - take)) } else { None };
            // The device stops when it has played this one.
            block.end = scrub.is_none();
        } else if rate == 1.0 {
            if mixer.render(pos as i64, &mut planar, n).is_err() {
                playing = false;
                continue;
            }
            for i in 0..n {
                for c in 0..ch {
                    block.data[i * ch + c] = planar[c][i];
                }
            }
            block.step = 1.0;
            pos += n as f64;
        } else {
            // Shuttle: read the timeline at `rate` per output frame (pitch follows, as a tape
            // shuttle does), from forward-rendered chunks of a quarter second.
            let chunk_len = (mixer.rate() as i64 / 4).max(4 * BLOCK_FRAMES as i64 * rate.abs().ceil() as i64);
            for i in 0..n {
                let p = pos + i as f64 * rate;
                let base = p.floor() as i64;
                if base < chunk_start || base + 1 >= chunk_start + chunk[0].len() as i64 {
                    let start = if rate > 0.0 { base } else { base - chunk_len + 2 };
                    for c in chunk.iter_mut() {
                        c.resize(chunk_len as usize, 0.0);
                    }
                    if mixer.render(start, &mut chunk, chunk_len as usize).is_err() {
                        playing = false;
                        break;
                    }
                    chunk_start = start;
                }
                let f = (p - base as f64) as f32;
                let at = (base - chunk_start) as usize;
                for c in 0..ch {
                    let a = chunk[c][at];
                    let b = chunk[c].get(at + 1).copied().unwrap_or(a);
                    block.data[i * ch + c] = a + (b - a) * f;
                }
            }
            block.step = rate;
            pos += n as f64 * rate;
        }
        let us = t0.elapsed().as_micros() as u64;
        worst = worst.max(us);
        rendered += 1;
        if tx.push(block).is_err() {
            // The ring filled meanwhile; the block is dropped and re-rendered next time.
            pos = block.position;
        }
        if rendered.is_multiple_of(64)
            && let Ok(mut s) = stats.lock()
        {
            s.blocks_rendered = rendered;
            s.worst_block_us = worst;
        }
    }
}

/// Every output device of every host `cpal` offers.
#[cfg(feature = "device")]
pub fn devices() -> Vec<DeviceInfo> {
    use cpal::traits::{DeviceTrait, HostTrait};
    let mut out = Vec::new();
    for id in cpal::available_hosts() {
        let Ok(host) = cpal::host_from_id(id) else { continue };
        let default_name =
            host.default_output_device().and_then(|d| d.description().ok()).map(|d| d.name().to_string());
        let Ok(list) = host.output_devices() else { continue };
        for d in list {
            let name = d.description().map(|x| x.name().to_string()).unwrap_or_else(|_| "?".into());
            let max_channels =
                d.supported_output_configs().map(|c| c.map(|r| r.channels() as usize).max().unwrap_or(0)).unwrap_or(0);
            let def = d.default_output_config().ok();
            out.push(DeviceInfo {
                host: id.name().to_string(),
                id: d.id().map(|i| i.to_string()).unwrap_or_else(|_| name.clone()),
                default: Some(&name) == default_name.as_ref(),
                name,
                max_channels,
                default_rate: def.as_ref().map(|c| c.sample_rate()),
                default_channels: def.as_ref().map(|c| c.channels() as usize),
            });
        }
    }
    out
}

/// A `cpal` output device.
#[cfg(feature = "device")]
pub struct CpalDevice {
    device: cpal::Device,
    name: String,
    config: cpal::StreamConfig,
    format: cpal::SampleFormat,
    stream: Option<cpal::Stream>,
}

#[cfg(feature = "device")]
impl CpalDevice {
    /// The device whose name or id contains `name` (any host), or the default output.
    /// `channels`: the channel count to ask for (the device's default when `None`).
    pub fn open(name: Option<&str>, rate: Option<u32>, channels: Option<usize>) -> Result<CpalDevice, Error> {
        use cpal::traits::{DeviceTrait, HostTrait};
        let device = match name {
            None => {
                cpal::default_host().default_output_device().ok_or(Error::Device("no audio output device".into()))?
            }
            Some(want) => {
                let mut found = None;
                'hosts: for id in cpal::available_hosts() {
                    let Ok(host) = cpal::host_from_id(id) else { continue };
                    let Ok(list) = host.output_devices() else { continue };
                    for d in list {
                        let n = d.description().map(|x| x.name().to_string()).unwrap_or_default();
                        let i = d.id().map(|i| i.to_string()).unwrap_or_default();
                        // Ids are `host:name` (`alsa:null`); the bare name matches too.
                        let bare = i.split_once(':').map_or(i.as_str(), |(_, b)| b);
                        if n == want || i == want || bare == want || n.contains(want) {
                            found = Some(d);
                            break 'hosts;
                        }
                    }
                }
                found.ok_or_else(|| Error::Device(format!("no output device named {want}")))?
            }
        };
        let name = device.description().map(|d| d.name().to_string()).unwrap_or_else(|_| "default".into());
        let def = device.default_output_config().map_err(|e| Error::Device(format!("{name}: {e}")))?;
        let mut config: cpal::StreamConfig = def.config();
        let mut format = def.sample_format();
        if rate.is_some() || channels.is_some() {
            let want_rate = rate.unwrap_or(config.sample_rate);
            let want_ch = channels.map(|c| c as u16).unwrap_or(config.channels);
            let ranges = device.supported_output_configs().map_err(|e| Error::Device(format!("{name}: {e}")))?;
            let pick = ranges
                .filter(|r| r.channels() == want_ch)
                .find_map(|r| r.try_with_sample_rate(want_rate))
                .ok_or_else(|| Error::Device(format!("{name} cannot play {want_ch} channels at {want_rate} Hz")))?;
            format = pick.sample_format();
            config = pick.config();
        }
        Ok(CpalDevice { device, name, config, format, stream: None })
    }
}

#[cfg(feature = "device")]
impl Device for CpalDevice {
    fn name(&self) -> String {
        self.name.clone()
    }
    fn rate(&self) -> u32 {
        self.config.sample_rate
    }
    fn channels(&self) -> usize {
        self.config.channels as usize
    }
    fn start(&mut self, mut callback: Callback) -> Result<(), Error> {
        use cpal::traits::{DeviceTrait, StreamTrait};
        let err = |e| log::warn!("audio stream error: {e}");
        let latency = |info: &cpal::OutputCallbackInfo| {
            let ts = info.timestamp();
            ts.playback.duration_since(ts.callback)
        };
        let stream = match self.format {
            cpal::SampleFormat::F32 => self.device.build_output_stream(
                self.config,
                move |out: &mut [f32], info: &cpal::OutputCallbackInfo| callback.fill(out, latency(info)),
                err,
                None,
            ),
            cpal::SampleFormat::I16 => {
                // Converted through a buffer sized at the first call (cpal's period is fixed for
                // a stream; `reserve` keeps steady-state calls allocation-free).
                let mut scratch: Vec<f32> = Vec::with_capacity(16384);
                self.device.build_output_stream(
                    self.config,
                    move |out: &mut [i16], info: &cpal::OutputCallbackInfo| {
                        if scratch.len() < out.len() {
                            scratch.resize(out.len(), 0.0);
                        }
                        callback.fill(&mut scratch[..out.len()], latency(info));
                        for (o, s) in out.iter_mut().zip(&scratch) {
                            *o = (s.clamp(-1.0, 1.0) * 32767.0) as i16;
                        }
                    },
                    err,
                    None,
                )
            }
            other => return Err(Error::Device(format!("unsupported device sample format {other:?}"))),
        }
        .map_err(|e| Error::Device(format!("{}: {e}", self.name)))?;
        stream.play().map_err(|e| Error::Device(format!("{}: {e}", self.name)))?;
        self.stream = Some(stream);
        Ok(())
    }
    fn stop(&mut self) {
        self.stream = None;
    }
}
