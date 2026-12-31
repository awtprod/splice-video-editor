//! Playback through an audio device.
//!
//! Three parts:
//!
//! - **The device callback** ([`Callback`]) runs on the driver's thread. It never allocates,
//!   locks, waits or makes a system call: it pops ready-made blocks from a lock-free ring
//!   (`rtrb`), maps the program's channels to the device's ([`DeviceMap`]), converts to the
//!   device's sample format through a fixed buffer, counts underruns, updates the meters and
//!   publishes the clock. It is the clock's only writer.
//! - **The feeder** (a normal thread) owns the [`Mixer`]: it renders blocks ahead of the device
//!   (decoding, effects, stretching: anything that may allocate or wait) according to the
//!   transport (play, pause, seek, shuttle rate, scrub) and pushes them into the ring. It tells
//!   the callback about a stationary position (a seek while paused) through two atomics.
//! - **The device layer** ([`Device`]): `cpal` ([`CpalDevice`]: WASAPI on Windows, ALSA on
//!   Linux) or [`NullDevice`] (a paced clock with no hardware, for tests and machines without
//!   sound). The engine sees only the trait. Device errors and stalls reach [`Engine::health`];
//!   a feeder failure reaches [`Engine::error`].
//!
//! **Clock.** Every block carries the timeline position of its first frame and the timeline
//! step per frame (the shuttle rate). At each callback the device's output latency (cpal's
//! playback minus callback instant) is added, so [`Engine::clock`] answers "which timeline
//! sample is the listener hearing now", the picture's clock. It never runs past the last frame
//! handed to the device, so when callbacks stop (a stalled or lost device) the clock stops too.
//! On pause it holds the position being heard at that moment.
//!
//! **Seeks** bump a generation: the callback drops blocks of older generations at once, so a
//! seek is heard within one block of the feeder's render (about 5 ms) rather than after the
//! ring drains.

use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::Error;
use crate::clock::Clock;
use crate::layout::{DeviceMap, Layout};
use crate::mixer::{Mixer, MixerOptions};
use crate::plan::{Plan, TrackKey};
use crate::source::SourceProvider;

/// Frames per ring block.
pub const BLOCK_FRAMES: usize = 256;
/// Most program channels a block carries.
pub const MAX_CHANNELS: usize = 8;
/// Most device channels the meters report.
pub const METER_CHANNELS: usize = 16;
/// Tracks metered (the first this many of the mixer's `Mixer::track_order`).
pub const METER_TRACKS: usize = 32;
/// Samples (all channels) converted per pass for devices that do not take `f32`.
pub const CONVERT_SAMPLES: usize = 4096;
/// Most device channels the engine drives (the conversion buffer holds 64 frames of them).
pub const MAX_DEVICE_CHANNELS: usize = 64;
/// A device that has not asked for audio for this long while playing is reported stalled.
pub const STALL: Duration = Duration::from_millis(250);
/// A timed wait for a command, as the system grants it: `grain_us` (a test hook) emulates a
/// system that wakes such waits only on its scheduler tick (Windows: about 15.6 ms).
fn wait_for<T>(
    clock: &Clock,
    rx: &mpsc::Receiver<T>,
    wait: Duration,
    grain_us: u64,
) -> Result<T, mpsc::RecvTimeoutError> {
    let wait = if grain_us == 0 || wait.is_zero() {
        wait
    } else {
        Duration::from_micros((wait.as_micros() as u64).div_ceil(grain_us) * grain_us)
    };
    clock.recv(rx, Some(wait))
}

/// Generations whose start and epoch are kept for the callback ([`Shared::accepted`]).
const GEN_SLOTS: usize = 8;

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
    /// Each track's peak over the audio rendered for this block (in the mixer's track order),
    /// published when the block is played so the meters show what is heard.
    tracks: [f32; METER_TRACKS],
    /// The plan (mix) this block was rendered from: [`Engine::set_plan`] calls so far.
    plan: u64,
    /// The transport epoch it belongs to (seeks, play, pause, shuttle and scrub start a new one;
    /// a mix change does not): within one epoch at normal speed the timeline is continuous, so
    /// blocks of different generations join where the audio handed out got to.
    epoch: u64,
    /// When the feeder handed it to the ring (the engine's clock, ns).
    handed_ns: i64,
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
            tracks: [0.0; METER_TRACKS],
            plan: 0,
            epoch: 0,
            handed_ns: 0,
            data: [0.0; BLOCK_FRAMES * MAX_CHANNELS],
        }
    }
}

/// One clock publication: timeline position `pos` is heard at wall time `wall` (ns since the
/// engine started; later than the publication by the output latency), advancing `step`
/// timeline samples per output sample. The clock reads between `from` (what was being heard
/// when this was published: it never jumps back) and `end` (the position after the last frame
/// handed to the device: it never runs past what the device was given).
#[derive(Debug, Clone, Copy, PartialEq)]
struct ClockPoint {
    pos: f64,
    wall: i64,
    step: f64,
    from: f64,
    end: f64,
}

impl ClockPoint {
    /// The position heard at wall time `now`.
    fn at(&self, now: i64, rate: f64) -> f64 {
        let p = self.pos + (now - self.wall) as f64 * 1e-9 * rate * self.step;
        let (lo, hi) = if self.step >= 0.0 { (self.from, self.end) } else { (self.end, self.from) };
        if lo <= hi { p.clamp(lo, hi) } else { self.from }
    }

    fn still(pos: f64, wall: i64) -> ClockPoint {
        ClockPoint { pos, wall, step: 0.0, from: pos, end: pos }
    }
}

/// A realtime trim on one track: its gains (left, right) and the plans asked for when it was
/// set (it applies to the mixes of plans asked for up to then).
#[derive(Clone, Copy, Debug)]
struct Trim {
    left: f32,
    right: f32,
    plan: u64,
}

/// Most tracks with a trim at once (a guard on the table's size; a project has far fewer).
const MAX_TRIMS: usize = 4096;

/// What the device reports through [`Engine::health`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Health {
    Ok,
    /// Playing, but the device has not asked for audio for [`STALL`] or longer.
    Stalled,
    /// The device went away (unplugged, disabled, taken by another program).
    DeviceLost,
    /// The device's stream reported another error.
    StreamError,
}

/// What the callback publishes and the transport sets: atomics only.
pub struct Shared {
    /// Blocks of this generation are played; others are dropped.
    accept: AtomicU64,
    playing: AtomicBool,
    /// A stationary position for the clock (a seek while paused) and the generation it was set
    /// at: the callback publishes it once it sees a generation here it has not seen.
    seek_pos: AtomicU64,
    seek_gen: AtomicU64,
    underruns: AtomicU64,
    /// Frames played that found the loudness tap full.
    tap_dropped: AtomicU64,
    /// Mix changes heard (the first block of a new plan played), and underruns while a new
    /// plan was asked for and none of its blocks had been heard yet: the gaps a mix change
    /// caused, apart from any the device has for other reasons.
    switches: AtomicU64,
    switch_underruns: AtomicU64,
    /// When the last plan was asked for (ns since `epoch`) and the underruns until then; when
    /// the first block of a new plan was taken and the underruns until then (callback).
    asked_ns: AtomicI64,
    underruns_at_ask: AtomicU64,
    switched_ns: AtomicI64,
    underruns_at_switch: AtomicU64,
    switched_plan: AtomicU64,
    /// The newest plan whose first blocks were rendered (by the builder, or the feeder when
    /// paused), and when: the mix switch on the engine's own side, before any device scheduling.
    rendered_plan: AtomicU64,
    rendered_ns: AtomicI64,
    /// Tests: the feeder stalls this long (µs) once, when it next takes a new plan, or when it
    /// next picks up a mix the builder finished.
    stall_next_plan_us: AtomicU64,
    stall_next_pickup_us: AtomicU64,
    /// The block the last mix change was heard from: when the feeder handed it to the ring,
    /// and how late the callback that took it ran against its schedule (ns).
    switch_handed_ns: AtomicI64,
    switch_late_ns: AtomicI64,
    /// The last mix the builder made: how long it took (µs), the lead it was asked for (µs),
    /// the blocks still queued when it was swapped in, and the switches built too late to play
    /// from their first block (feeder).
    build_us: AtomicU64,
    /// Mixes made off the feeder.
    builds: AtomicU64,
    lead_us: AtomicU64,
    queued_at_switch: AtomicU64,
    late_switches: AtomicU64,
    /// Blocks the feeder itself rendered to bring a late mix up to its queue (the fallback when
    /// the builder could not catch up).
    feeder_catch_up: AtomicU64,
    /// Each generation's first timeline sample (f64 bits) and transport epoch, in slot
    /// `generation % GEN_SLOTS`, written before `accept` names it ([`Shared::accepted`]). For a
    /// mix swap the start is its seam: the callback plays older generations of the same epoch up
    /// to it and enters the new one where the audio handed out got to.
    gen_start: [AtomicU64; GEN_SLOTS],
    gen_epoch: [AtomicU64; GEN_SLOTS],
    /// Mixes that joined after the queued old mix (same generation, nothing dropped).
    joins: AtomicU64,
    /// Test hook ([`Engine::hold_pickups`], feature `test-hooks`): built mixes the feeder leaves
    /// waiting, and for how long (µs) each.
    #[cfg(feature = "test-hooks")]
    hold_pickups: AtomicU64,
    #[cfg(feature = "test-hooks")]
    hold_pickup_us: AtomicU64,
    /// Test hook ([`Engine::set_wait_grain`]): the feeder's timed waits for commands rounded up
    /// to this many microseconds.
    #[cfg(feature = "test-hooks")]
    wait_grain_us: AtomicU64,
    /// Test hook ([`Engine::flip_period_on_read`]): two periods (high and low 32 bits); each
    /// time the feeder reads the device's period it is changed to the other, as if a callback
    /// with that period landed right after the read.
    #[cfg(feature = "test-hooks")]
    flip_period: AtomicU64,
    /// Frames the device asked for in its last callback (its period).
    period_frames: AtomicU64,
    /// The transport epoch of the block the clock was last published from (callback): a clock
    /// from another epoch says nothing about where the device is in this one.
    clock_epoch: AtomicU64,
    /// Blocks taken that started past the audio handed out within one epoch (a gap; always 0).
    continuity_gaps: AtomicU64,
    /// Callbacks that stopped at the loop bound (0: every fill makes progress).
    fill_bound_hits: AtomicU64,
    /// Blocks of an old generation the callback dropped, and callbacks that hit the per-call
    /// pop bound (a feeder refilling faster than a seek settles).
    stale_dropped: AtomicU64,
    pop_bound_hits: AtomicU64,
    /// Callbacks that ran (diagnostics), and when the last one started.
    callbacks: AtomicU64,
    last_callback: AtomicI64,
    /// Clock: a seqlock written by the device callback only.
    clock_seq: AtomicU64,
    clock_pos: AtomicU64,
    clock_wall: AtomicI64,
    clock_step: AtomicU64,
    clock_from: AtomicU64,
    clock_end: AtomicU64,
    /// Peak (f32 bits, ≥ 0) since the last read, and a 300 ms RMS, per device channel.
    peak: [AtomicU32; METER_CHANNELS],
    rms: [AtomicU32; METER_CHANNELS],
    /// Peak (f32 bits) of each track since the last read, from the blocks played.
    track_peak: [AtomicU32; METER_TRACKS],
    /// Plans handed to the engine, and the plan of the block being heard.
    plan_asked: AtomicU64,
    plan_heard: AtomicU64,
    /// Realtime trims by track key ([`Engine::set_track_trim`]), each with its gains and the
    /// plans asked for when it was set, changed whole under the lock (the control thread and the
    /// feeder take it, never the device callback), and a counter bumped after each change.
    trims: Mutex<std::collections::HashMap<TrackKey, Trim>>,
    trim_gen: AtomicU64,
    /// Test hook ([`Engine::pause_trim_publication`]): the next trim waits this long (µs) between
    /// being stamped and being published.
    #[cfg(feature = "test-hooks")]
    trim_pause_us: AtomicU64,
    /// Test hook ([`Engine::spoil_next_block`]): 1 loses the next block, more holds it up that
    /// long (µs).
    #[cfg(feature = "test-hooks")]
    spoil_block: AtomicU64,
    /// Output latency the device reports, nanoseconds.
    latency_ns: AtomicU64,
    /// 0 none, 1 device lost, 2 another stream error.
    device_error: AtomicU32,
    /// The last complete clock snapshot a reader got (readers only; never the callback).
    last_read: Mutex<Option<ClockPoint>>,
    pub(crate) time: Clock,
    rate: f64,
}

impl Shared {
    fn new(rate: u32, time: Clock) -> Shared {
        Shared {
            accept: AtomicU64::new(0),
            playing: AtomicBool::new(false),
            seek_pos: AtomicU64::new(0f64.to_bits()),
            seek_gen: AtomicU64::new(0),
            underruns: AtomicU64::new(0),
            tap_dropped: AtomicU64::new(0),
            switches: AtomicU64::new(0),
            switch_underruns: AtomicU64::new(0),
            asked_ns: AtomicI64::new(0),
            underruns_at_ask: AtomicU64::new(0),
            switched_ns: AtomicI64::new(0),
            underruns_at_switch: AtomicU64::new(0),
            switched_plan: AtomicU64::new(0),
            rendered_plan: AtomicU64::new(0),
            rendered_ns: AtomicI64::new(0),
            stall_next_plan_us: AtomicU64::new(0),
            stall_next_pickup_us: AtomicU64::new(0),
            switch_handed_ns: AtomicI64::new(0),
            switch_late_ns: AtomicI64::new(0),
            build_us: AtomicU64::new(0),
            builds: AtomicU64::new(0),
            lead_us: AtomicU64::new(0),
            queued_at_switch: AtomicU64::new(0),
            late_switches: AtomicU64::new(0),
            feeder_catch_up: AtomicU64::new(0),
            gen_start: std::array::from_fn(|_| AtomicU64::new(0f64.to_bits())),
            gen_epoch: std::array::from_fn(|_| AtomicU64::new(0)),
            joins: AtomicU64::new(0),
            #[cfg(feature = "test-hooks")]
            hold_pickups: AtomicU64::new(0),
            #[cfg(feature = "test-hooks")]
            hold_pickup_us: AtomicU64::new(0),
            #[cfg(feature = "test-hooks")]
            wait_grain_us: AtomicU64::new(0),
            #[cfg(feature = "test-hooks")]
            flip_period: AtomicU64::new(0),
            period_frames: AtomicU64::new(0),
            clock_epoch: AtomicU64::new(u64::MAX),
            continuity_gaps: AtomicU64::new(0),
            fill_bound_hits: AtomicU64::new(0),
            stale_dropped: AtomicU64::new(0),
            pop_bound_hits: AtomicU64::new(0),
            callbacks: AtomicU64::new(0),
            last_callback: AtomicI64::new(0),
            clock_seq: AtomicU64::new(0),
            clock_pos: AtomicU64::new(0f64.to_bits()),
            clock_wall: AtomicI64::new(0),
            clock_step: AtomicU64::new(0f64.to_bits()),
            clock_from: AtomicU64::new(0f64.to_bits()),
            clock_end: AtomicU64::new(0f64.to_bits()),
            peak: std::array::from_fn(|_| AtomicU32::new(0)),
            rms: std::array::from_fn(|_| AtomicU32::new(0)),
            track_peak: std::array::from_fn(|_| AtomicU32::new(0)),
            plan_asked: AtomicU64::new(0),
            plan_heard: AtomicU64::new(0),
            trims: Mutex::new(std::collections::HashMap::new()),
            trim_gen: AtomicU64::new(0),
            #[cfg(feature = "test-hooks")]
            trim_pause_us: AtomicU64::new(0),
            #[cfg(feature = "test-hooks")]
            spoil_block: AtomicU64::new(0),
            latency_ns: AtomicU64::new(0),
            device_error: AtomicU32::new(0),
            last_read: Mutex::new(None),
            time,
            rate: rate as f64,
        }
    }

    /// Only the device callback calls this: one writer.
    fn publish(&self, c: ClockPoint) {
        self.clock_seq.fetch_add(1, Ordering::AcqRel);
        self.clock_pos.store(c.pos.to_bits(), Ordering::Release);
        self.clock_wall.store(c.wall, Ordering::Release);
        self.clock_step.store(c.step.to_bits(), Ordering::Release);
        self.clock_from.store(c.from.to_bits(), Ordering::Release);
        self.clock_end.store(c.end.to_bits(), Ordering::Release);
        self.clock_seq.fetch_add(1, Ordering::AcqRel);
    }

    /// The last publication. Readers are other threads; while the callback is writing they
    /// retry a bounded number of times, then take the last complete snapshot they had.
    fn read(&self) -> ClockPoint {
        for _ in 0..1000 {
            let s0 = self.clock_seq.load(Ordering::Acquire);
            let c = ClockPoint {
                pos: f64::from_bits(self.clock_pos.load(Ordering::Acquire)),
                wall: self.clock_wall.load(Ordering::Acquire),
                step: f64::from_bits(self.clock_step.load(Ordering::Acquire)),
                from: f64::from_bits(self.clock_from.load(Ordering::Acquire)),
                end: f64::from_bits(self.clock_end.load(Ordering::Acquire)),
            };
            if s0.is_multiple_of(2) && self.clock_seq.load(Ordering::Acquire) == s0 {
                if let Ok(mut last) = self.last_read.lock() {
                    *last = Some(c);
                }
                return c;
            }
            std::hint::spin_loop();
        }
        self.last_read.lock().ok().and_then(|l| *l).unwrap_or(ClockPoint::still(0.0, 0))
    }

    /// The position heard now.
    fn heard_now(&self) -> f64 {
        self.read().at(self.now_ns(), self.rate)
    }

    fn now_ns(&self) -> i64 {
        self.time.now().as_nanos() as i64
    }

    /// The timeline sample after the last frame handed to the device (playing forward at normal
    /// speed): the earliest a block pushed now can still be played from. What is heard lags it by
    /// the output latency and a period. Before the device has played this generation, its start.
    fn handed_end(&self) -> f64 {
        let (_, start, epoch) = self.accepted();
        if self.clock_epoch.load(Ordering::Acquire) == epoch { self.read().end } else { start }
    }

    /// Names generation `g`, whose blocks start at timeline sample `start` in transport epoch
    /// `epoch` (feeder only).
    fn announce(&self, g: u64, start: f64, epoch: u64) {
        let k = (g % GEN_SLOTS as u64) as usize;
        self.gen_start[k].store(start.to_bits(), Ordering::Release);
        self.gen_epoch[k].store(epoch, Ordering::Release);
        self.accept.store(g, Ordering::Release);
    }

    /// The accepted generation, its first timeline sample and its epoch, read together (lock-free:
    /// read again if `accept` moved meanwhile, a bounded number of times).
    fn accepted(&self) -> (u64, f64, u64) {
        let mut g = self.accept.load(Ordering::Acquire);
        let mut out = (g, 0.0, 0);
        for _ in 0..4 {
            let k = (g % GEN_SLOTS as u64) as usize;
            out = (
                g,
                f64::from_bits(self.gen_start[k].load(Ordering::Acquire)),
                self.gen_epoch[k].load(Ordering::Acquire),
            );
            let again = self.accept.load(Ordering::Acquire);
            if again == g {
                break;
            }
            g = again;
        }
        out
    }
}

/// Reports device errors from a driver's error callback (atomics only, so it may run on the
/// audio thread).
#[derive(Clone)]
pub struct ErrorReporter(Arc<Shared>);

impl ErrorReporter {
    /// The device went away.
    pub fn device_lost(&self) {
        self.0.device_error.store(1, Ordering::Release);
    }
    /// Any other stream error (a lost device is not overwritten).
    pub fn stream_error(&self) {
        let _ = self.0.device_error.compare_exchange(0, 2, Ordering::AcqRel, Ordering::Acquire);
    }
}

/// A device sample format the callback converts to.
pub trait DeviceSample: Copy + Send + 'static {
    fn from_f32(x: f32) -> Self;
}

impl DeviceSample for f32 {
    #[inline]
    fn from_f32(x: f32) -> f32 {
        x
    }
}
impl DeviceSample for i16 {
    #[inline]
    fn from_f32(x: f32) -> i16 {
        (x.clamp(-1.0, 1.0) * 32767.0).round() as i16
    }
}
impl DeviceSample for u16 {
    #[inline]
    fn from_f32(x: f32) -> u16 {
        ((x.clamp(-1.0, 1.0) * 32767.0).round() + 32768.0) as u16
    }
}
impl DeviceSample for i32 {
    #[inline]
    fn from_f32(x: f32) -> i32 {
        (x.clamp(-1.0, 1.0) as f64 * 2147483647.0).round() as i32
    }
}

/// The device-thread side: owns the ring's consumer and the block being played.
pub struct Callback {
    rx: rtrb::Consumer<Block>,
    /// The program as it is played (interleaved, before the device's channel mapping), for the
    /// loudness meter; what does not fit is dropped and counted.
    tap: rtrb::Producer<f32>,
    /// Where in the tap's samples a stretch starts that does not follow the one before.
    tap_starts: rtrb::Producer<(u64, f64)>,
    /// Frames put in the tap, and the timeline sample after the last of them (NaN: none yet).
    tap_frames: u64,
    tap_to: f64,
    shared: Arc<Shared>,
    map: DeviceMap,
    program_channels: usize,
    current: Block,
    /// Frames of `current` already played.
    used: usize,
    have: bool,
    rms_state: [f32; METER_CHANNELS],
    rms_coeff: f32,
    /// The last clock publication (the callback never reads the shared one back).
    clock: ClockPoint,
    was_playing: bool,
    seek_seen: u64,
    /// The transport epoch the clock was last published in.
    clock_epoch: u64,
    /// The transport epoch of `heard_to`.
    heard_epoch: u64,
    /// The plan of the last block taken.
    heard_plan: u64,
    /// The timeline sample after the last frame handed to the device (NaN: none yet).
    heard_to: f64,
    /// Conversion buffer for devices that do not take `f32`, allocated with the callback.
    scratch: Option<Box<[f32; CONVERT_SAMPLES]>>,
    /// Most blocks one callback may pop: the ring's capacity and two more. Stale blocks past
    /// that wait for the next callback, so a seek racing the feeder cannot stretch one call.
    max_pops: usize,
    /// When this device buffer's callback began and the previous one did, and the buffer's
    /// length (ns): the schedule a callback's lateness is measured against.
    cb_now: i64,
    cb_prev: i64,
    cb_period_ns: i64,
}

impl Callback {
    /// Reports device errors to this engine.
    pub fn error_reporter(&self) -> ErrorReporter {
        ErrorReporter(self.shared.clone())
    }

    /// Fills an interleaved device buffer of any [`DeviceSample`] type: `f32` directly, others
    /// through the fixed conversion buffer a chunk of whole frames at a time. `latency` is the
    /// time from now until the buffer's first frame is heard. Allocation-free, lock-free and
    /// wait-free whatever the buffer's size or format.
    pub fn fill_as<T: DeviceSample>(&mut self, out: &mut [T], latency: Duration) {
        let dch = self.map.device_channels.max(1);
        if dch > CONVERT_SAMPLES {
            // Wider than a whole frame of the buffer (the engine refuses such devices at start).
            out.fill(T::from_f32(0.0));
            return;
        }
        let chunk_frames = CONVERT_SAMPLES / dch;
        // The device's period is the whole buffer in frames, not the chunks it is converted in.
        let frames = out.len() / dch;
        self.begin_buffer(frames);
        let frame_ns = 1e9 / self.shared.rate;
        let Some(mut scratch) = self.scratch.take() else { return };
        for (k, chunk) in out.chunks_mut(chunk_frames * dch).enumerate() {
            let n = chunk.len();
            let offset = Duration::from_nanos(((k * chunk_frames) as f64 * frame_ns) as u64);
            self.fill_frames(&mut scratch[..n], latency + offset, frames);
            for (o, x) in chunk.iter_mut().zip(scratch[..n].iter()) {
                *o = T::from_f32(*x);
            }
        }
        self.scratch = Some(scratch);
    }

    /// Fills an interleaved `f32` device buffer. `latency` is the time from now until its
    /// first frame is heard.
    pub fn fill(&mut self, out: &mut [f32], latency: Duration) {
        let frames = out.len() / self.map.device_channels.max(1);
        self.begin_buffer(frames);
        self.fill_frames(out, latency, frames);
    }

    /// A device buffer of `frames` begins now: the schedule's next point.
    fn begin_buffer(&mut self, frames: usize) {
        self.cb_prev = self.cb_now;
        self.cb_now = self.shared.now_ns();
        self.cb_period_ns = (frames as f64 * 1e9 / self.shared.rate) as i64;
    }

    /// How late this buffer's callback ran (ns): against the first point of the schedule (the
    /// previous callback, then every period) at or after `ready`, when the block it takes was
    /// handed over. Zero for the first callback.
    fn lateness(&self, ready: i64) -> i64 {
        if self.cb_prev == 0 || self.cb_period_ns <= 0 {
            return 0;
        }
        let from = ready.max(self.cb_prev);
        let k = ((from - self.cb_prev) as f64 / self.cb_period_ns as f64).ceil().max(1.0) as i64;
        (self.cb_now - (self.cb_prev + k * self.cb_period_ns)).max(0)
    }

    /// [`Callback::fill`] for part of a device buffer of `period` frames (the device's period,
    /// whatever part of it this is).
    fn fill_frames(&mut self, out: &mut [f32], latency: Duration, period: usize) {
        let shared = &*self.shared;
        let now = shared.now_ns();
        shared.callbacks.fetch_add(1, Ordering::Relaxed);
        shared.last_callback.store(now, Ordering::Release);
        let dch = self.map.device_channels.max(1);
        let frames = out.len() / dch;
        let heard_at = now + latency.as_nanos() as i64;
        shared.latency_ns.store(latency.as_nanos() as u64, Ordering::Relaxed);
        shared.period_frames.store(period as u64, Ordering::Relaxed);
        // The accepted generation, where it starts (a mix swap's seam) and its transport epoch,
        // read once together: one fill sees one swap.
        let (accept, seam, epoch) = shared.accepted();
        let mut playing = shared.playing.load(Ordering::Acquire);
        if self.was_playing && !playing {
            // Paused: hold the position being heard now.
            let here = self.clock.at(now, shared.rate);
            self.clock = ClockPoint::still(here, now);
            shared.publish(self.clock);
        }
        let seek_gen = shared.seek_gen.load(Ordering::Acquire);
        if seek_gen != self.seek_seen {
            self.seek_seen = seek_gen;
            if !playing {
                let pos = f64::from_bits(shared.seek_pos.load(Ordering::Acquire));
                self.clock = ClockPoint::still(pos, now);
                shared.publish(self.clock);
            }
        }
        let mut first: Option<(f64, f64, u64)> = None;
        let mut pops = 0usize;
        let mut heard_end = self.clock.end;
        let mut ended = false;
        let mut i = 0;
        // An older generation of the accepted one's epoch at normal speed: the same timeline, so
        // it plays on up to the newer mix's seam (also an intermediate mix of a burst of changes).
        let before_seam = |b: &Block, used: usize| {
            b.generation < accept && b.step == 1.0 && b.epoch == epoch && b.position + (used as f64) < seam
        };
        // Every pass takes a frame or pops a block (at most `max_pops`); the bound is a backstop.
        let mut passes = frames + self.max_pops + 2;
        while playing && i < frames {
            if passes == 0 {
                shared.fill_bound_hits.fetch_add(1, Ordering::Relaxed);
                break;
            }
            passes -= 1;
            if self.have && self.used >= self.current.frames && self.current.end && self.current.generation >= accept {
                // The last block of a scrub grain has played: stop until the next command.
                self.have = false;
                shared.playing.store(false, Ordering::Release);
                playing = false;
                ended = true;
                break;
            }
            if !self.have
                || self.used >= self.current.frames
                || (self.current.generation < accept && !before_seam(&self.current, self.used))
            {
                // The next block to play: entered where the audio handed out got to when it
                // continues it (same epoch, normal speed), else from its start; stale ones (another
                // epoch, past a newer mix's seam, or already handed out) are dropped.
                let mut found = false;
                while pops < self.max_pops {
                    let Ok(b) = self.rx.pop() else { break };
                    pops += 1;
                    let continues = b.step == 1.0 && b.epoch == self.heard_epoch && !self.heard_to.is_nan();
                    // Where it meets what was handed out: Some(frames to skip), None if all of it was
                    // handed out already; Err if it starts past that (a gap).
                    let meet = || -> Result<Option<usize>, ()> {
                        if b.position + b.frames as f64 <= self.heard_to + 0.5 {
                            Ok(None)
                        } else if b.position <= self.heard_to + 0.5 {
                            Ok(Some((self.heard_to - b.position).round().max(0.0) as usize))
                        } else {
                            Err(())
                        }
                    };
                    let entry = if b.generation < accept {
                        if !before_seam(&b, 0) {
                            None
                        } else if !continues {
                            Some(0)
                        } else {
                            // Never one that starts past what was handed out: a newer generation
                            // behind it may continue from there.
                            meet().ok().flatten().filter(|u| before_seam(&b, *u))
                        }
                    } else if continues && b.epoch == epoch {
                        // A newer generation than announced is a new mix pushed just before it is
                        // announced (generations only grow): taken, not dropped.
                        match meet() {
                            Ok(u) => u,
                            Err(()) => {
                                // Nothing older is left to bridge to it (it was dropped or never
                                // queued): it plays from its start rather than not at all.
                                shared.continuity_gaps.fetch_add(1, Ordering::Relaxed);
                                Some(0)
                            }
                        }
                    } else {
                        Some(0)
                    };
                    let Some(used) = entry else {
                        shared.stale_dropped.fetch_add(1, Ordering::Relaxed);
                        continue;
                    };
                    self.current = b;
                    self.used = used;
                    self.have = true;
                    found = true;
                    shared.plan_heard.store(b.plan, Ordering::Relaxed);
                    if b.plan > self.heard_plan {
                        shared.switches.fetch_add(1, Ordering::Relaxed);
                        shared.underruns_at_switch.store(shared.underruns.load(Ordering::Relaxed), Ordering::Relaxed);
                        shared.switched_ns.store(now, Ordering::Relaxed);
                        shared.switch_handed_ns.store(b.handed_ns, Ordering::Relaxed);
                        shared.switch_late_ns.store(self.lateness(b.handed_ns), Ordering::Relaxed);
                        shared.switched_plan.store(b.plan, Ordering::Release);
                    }
                    self.heard_plan = self.heard_plan.max(b.plan);
                    for (meter, peak) in shared.track_peak.iter().zip(b.tracks) {
                        if peak > 0.0 {
                            meter.fetch_max(peak.to_bits(), Ordering::Relaxed);
                        }
                    }
                    break;
                }
                if !found && pops >= self.max_pops {
                    shared.pop_bound_hits.fetch_add(1, Ordering::Relaxed);
                }
                if !found {
                    self.have = false;
                    shared.underruns.fetch_add(1, Ordering::Relaxed);
                    // Between a mix change being asked for and its first block: the change's.
                    if shared.plan_asked.load(Ordering::Acquire) > self.heard_plan {
                        shared.switch_underruns.fetch_add(1, Ordering::Relaxed);
                    }
                    break;
                }
            }
            let b = &self.current;
            if first.is_none() {
                first = Some((b.position + self.used as f64 * b.step, b.step, b.epoch));
            }
            let pc = self.program_channels;
            let mut take = (b.frames - self.used).min(frames - i);
            if before_seam(b, self.used) {
                // Up to the seam: at least a frame while short of it (a position between samples,
                // after a shuttle, may lie less than half a sample short).
                let left = (seam - (b.position + self.used as f64)).ceil().max(1.0) as usize;
                take = take.min(left);
            }
            for k in 0..take {
                let src = &b.data[(self.used + k) * pc..(self.used + k + 1) * pc];
                let dst = &mut out[(i + k) * dch..(i + k + 1) * dch];
                self.map.map(src, dst);
            }
            // At normal speed only: a shuttle's sound is not the program's.
            if b.step == 1.0 {
                let src = &b.data[self.used * pc..(self.used + take) * pc];
                let at = b.position + self.used as f64;
                if let Ok(mut chunk) = self.tap.write_chunk(src.len()) {
                    let (head, tail) = chunk.as_mut_slices();
                    let (h, t) = src.split_at(head.len());
                    head.copy_from_slice(h);
                    tail.copy_from_slice(t);
                    // Told first, so a reader that has the samples has it too. (With no room left
                    // it is not told: more jumps than a listener makes between two frames.)
                    if self.tap_to.is_nan() || (at - self.tap_to).abs() > 0.5 {
                        let _ = self.tap_starts.push((self.tap_frames, at));
                    }
                    self.tap_frames += take as u64;
                    self.tap_to = at + take as f64;
                    chunk.commit_all();
                } else {
                    shared.tap_dropped.fetch_add(take as u64, Ordering::Relaxed);
                }
            }
            self.used += take;
            i += take;
            heard_end = b.position + self.used as f64 * b.step;
            self.heard_to = heard_end;
            self.heard_epoch = b.epoch;
        }
        for x in &mut out[i * dch..] {
            *x = 0.0;
        }
        if let Some((pos, step, block_epoch)) = first {
            // Heard from `heard_at`, up to the last frame handed over (a grain that ended
            // stops the clock there). Within one transport epoch the clock continues from what is
            // being heard (a mix change keeps the timeline, and what the device holds still
            // plays); a new epoch (a seek, play, scrub or rate change) starts at its block.
            let from = if block_epoch == self.clock_epoch { self.clock.at(now, shared.rate) } else { pos };
            self.clock_epoch = block_epoch;
            self.clock = ClockPoint { pos, wall: heard_at, step, from, end: heard_end };
            shared.publish(self.clock);
            shared.clock_epoch.store(block_epoch, Ordering::Release);
        }
        // A grain that ended has its clock run out at its end: no pause freeze next time.
        self.was_playing = playing && !ended;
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
    /// The time the engine runs on with this device: the system's, unless the device brings a
    /// stepped one (see [`crate::clock`]).
    fn clock(&self) -> Clock {
        Clock::system()
    }
}

/// The sample format a [`NullDevice`] asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NullFormat {
    F32,
    I16,
    U16,
}

/// Controls a running [`NullDevice`] from a test: stall it (no callbacks) or report a lost
/// device, as a driver would.
#[derive(Clone)]
pub struct NullControl {
    stalled: Arc<AtomicBool>,
    lost: Arc<AtomicBool>,
}

impl NullControl {
    pub fn stall(&self, on: bool) {
        self.stalled.store(on, Ordering::Release);
    }
    pub fn lose(&self) {
        self.lost.store(true, Ordering::Release);
    }
}

/// A paced device with no hardware: a thread that asks for `period` frames every period, the
/// way a driver does. Its device buffer is allocated once, before the first call.
pub struct NullDevice {
    rate: u32,
    channels: usize,
    period: usize,
    /// The output latency reported to the callback.
    pub latency: Duration,
    pub format: NullFormat,
    stop: Arc<AtomicBool>,
    control: NullControl,
    thread: Option<std::thread::JoinHandle<Callback>>,
    /// Calls this on the device thread before its first callback (tests mark the thread).
    pub on_thread: Option<Box<dyn Fn() + Send>>,
    /// What it is paced by, and the engine with it.
    pub clock: Clock,
}

impl NullDevice {
    pub fn new(rate: u32, channels: usize, period: usize) -> NullDevice {
        NullDevice {
            rate,
            channels,
            period,
            latency: Duration::from_millis(10),
            format: NullFormat::F32,
            stop: Arc::new(AtomicBool::new(false)),
            control: NullControl { stalled: Arc::new(AtomicBool::new(false)), lost: Arc::new(AtomicBool::new(false)) },
            thread: None,
            on_thread: None,
            clock: Clock::system(),
        }
    }

    pub fn control(&self) -> NullControl {
        self.control.clone()
    }
}

enum NullBuf {
    F32(Vec<f32>),
    I16(Vec<i16>),
    U16(Vec<u16>),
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
        let control = self.control.clone();
        let hook = self.on_thread.take();
        let reporter = callback.error_reporter();
        let mut buf = match self.format {
            NullFormat::F32 => NullBuf::F32(vec![0.0; period * channels]),
            NullFormat::I16 => NullBuf::I16(vec![0; period * channels]),
            NullFormat::U16 => NullBuf::U16(vec![0; period * channels]),
        };
        let (clock, working) = (self.clock.clone(), self.clock.thread());
        self.thread = Some(std::thread::spawn(move || {
            let _working = working.begin();
            let start = clock.now();
            let mut n: u64 = 0;
            if let Some(h) = &hook {
                h();
            }
            while !stop.load(Ordering::Acquire) {
                if control.lost.swap(false, Ordering::AcqRel) {
                    reporter.device_lost();
                }
                if !control.stalled.load(Ordering::Acquire) {
                    match &mut buf {
                        NullBuf::F32(b) => callback.fill_as(b.as_mut_slice(), latency),
                        NullBuf::I16(b) => callback.fill_as(b.as_mut_slice(), latency),
                        NullBuf::U16(b) => callback.fill_as(b.as_mut_slice(), latency),
                    }
                }
                n += 1;
                let due = start + Duration::from_secs_f64(n as f64 * period as f64 / rate as f64);
                if let Some(wait) = due.checked_sub(clock.now()) {
                    clock.sleep(wait);
                }
            }
            callback
        }));
        Ok(())
    }
    fn stop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _away = self.clock.away();
            let _ = t.join();
        }
    }
    fn clock(&self) -> Clock {
        self.clock.clone()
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
    /// A plan to go on with in place where that can be done ([`Engine::set_live`]).
    Live(Arc<Plan>),
    Stop,
}

/// Feeder statistics.
#[derive(Debug, Clone, Copy, Default, serde::Serialize)]
pub struct Stats {
    pub underruns: u64,
    /// Mix changes heard ([`Engine::set_plan`] while playing or paused).
    pub switches: u64,
    /// Underruns between a mix change being asked for and the first block of the new mix being
    /// played: what the change itself cost (0 for a gapless switch).
    pub switch_underruns: u64,
    /// The last mix built off the feeder: how long the builder took and the lead it was given
    /// (µs), and the blocks still queued for the device when it was swapped in; times a mix was
    /// taken too late to play from its first block (sent back to render on, or continued after
    /// the queued blocks).
    pub last_build_us: u64,
    pub switch_lead_us: u64,
    pub queued_at_switch: u64,
    pub late_switches: u64,
    /// Mixes built off the feeder; a change taken up in place ([`Engine::set_live`]) needs none.
    pub builds: u64,
    /// Blocks the feeder rendered to bring a late mix up to its queue (0 unless the builder
    /// could not catch up after several tries).
    pub feeder_catch_up: u64,
    /// Mixes that started at or after the end of the queued old mix and joined after it in the
    /// same generation (the others enter at a seam inside the queue).
    pub joins: u64,
    /// Old-generation blocks the callback dropped after seeks.
    pub stale_dropped: u64,
    /// Callbacks that stopped popping at the per-call bound.
    pub pop_bound_hits: u64,
    /// Callbacks that stopped at the loop bound (always 0: a backstop).
    pub fill_bound_hits: u64,
    /// Blocks taken that started past the audio handed out within one transport epoch, with
    /// nothing older left to bridge to them (a gap; always 0).
    pub continuity_gaps: u64,
    pub callbacks: u64,
    pub blocks_rendered: u64,
    /// Longest render of one block, microseconds.
    pub worst_block_us: u64,
    pub output_latency_ms: f64,
    /// Blocks of the ring in use (grown to the device's period, see [`ring_for_period`]), and the
    /// device's period in frames (0 before its first callback).
    pub ring_blocks: u64,
    pub period_frames: u64,
}

/// A mix change as the device callback saw it ([`Engine::last_switch`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SwitchReport {
    /// The plan heard (1 is the first [`Engine::set_plan`]).
    pub plan: u64,
    /// From [`Engine::set_plan`] to the callback taking the new mix's first block.
    pub heard_after: Duration,
    /// Underruns in between: what the change cost the device.
    pub underruns: u64,
    /// From [`Engine::set_plan`] to the new mix's first blocks being rendered (by the engine's
    /// builder, ready to be handed to the device): the switch on the engine's own timeline,
    /// which device scheduling does not change.
    pub rendered_after: Option<Duration>,
    /// The engine's side of the change: from [`Engine::set_plan`] to the feeder handing the
    /// first block of the new mix to the ring, read from the block the callback took. Every
    /// stall of the engine (building, rendering, the feeder picking the mix up) is in it; the
    /// device's own scheduling is not.
    pub handed_after: Duration,
    /// The device's side: how late the callback that took that block ran against its schedule
    /// (the previous callback and one period later). The runner's lateness, not the engine's;
    /// it is reported, never subtracted.
    pub device_late: Duration,
}

/// Seconds of audio a scrub plays at each position.
pub const SCRUB_SECONDS: f64 = 0.06;

/// Realtime playback of a plan.
pub struct Engine {
    shared: Arc<Shared>,
    tx: mpsc::Sender<Command>,
    /// Transport commands sent: the epoch the feeder is in once it has taken them all.
    asked: AtomicU64,
    feeder: Option<std::thread::JoinHandle<()>>,
    device: Box<dyn Device>,
    stats: Arc<Mutex<Stats>>,
    error: Arc<Mutex<Option<String>>>,
    rate: u32,
    layout: Layout,
    device_channels: usize,
    /// The reading end of the callback's tap ([`Engine::take_played`]); the callback never
    /// touches this lock.
    tap: Mutex<Tap>,
    /// The tracks [`Engine::track_meters`] reports, in the order the feeder sends them.
    track_order: Mutex<Vec<TrackKey>>,
    /// The ring asked for (blocks, grown to the period) and allocated.
    ring_ask: (usize, bool),
    ring_physical: usize,
}

/// How the engine plays.
#[derive(Debug, Clone)]
pub struct EngineOptions {
    /// The program layout (stereo, or 5.1 to monitor surround on a 6+ channel device).
    pub layout: Layout,
    /// Ring depth in blocks (the feeder's lead). With `fit_period` the least it is; without it,
    /// it must hold at least two device periods (one period runs dry when the device takes two
    /// callbacks back to back, as a device thread that woke late does).
    pub ring_blocks: usize,
    /// Grow the ring to the device's period once its first callback says what that is
    /// ([`ring_for_period`]), so a mix change always takes the seam path. Off only to test a
    /// ring of exactly `ring_blocks`.
    pub fit_period: bool,
}

impl Default for EngineOptions {
    fn default() -> EngineOptions {
        EngineOptions { layout: Layout::Stereo, ring_blocks: MIN_RING_BLOCKS, fit_period: true }
    }
}

/// The reading end of what was played.
struct Tap {
    samples: rtrb::Consumer<f32>,
    /// (Frames into all the samples, timeline sample) where each stretch starts.
    starts: rtrb::Consumer<(u64, f64)>,
    /// Frames taken so far.
    taken: u64,
}

/// Jumps kept for [`Engine::take_heard`].
const TAP_STARTS: usize = 1024;

/// Where a stretch of played sound starts ([`Engine::take_heard`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Start {
    /// The frame it starts at, in the samples handed over.
    pub frame: usize,
    /// It is the sequence's own start: silence, not unheard sound, lies before it.
    pub sequence_start: bool,
}

/// How long the played program is kept for [`Engine::take_played`].
pub const TAP_SECONDS: f64 = 5.0;

/// The least ring the engine sizes ([`ring_for_period`]): 32 blocks, 170 ms at 48 kHz.
pub const MIN_RING_BLOCKS: usize = 32;
/// The most blocks a ring sized from the device's period holds (fits periods up to 10,240
/// frames on the seam path; a device asking for more still plays, joining mixes at the queue's
/// end).
pub const MAX_RING_BLOCKS: usize = 128;

/// The ring (in blocks) for a device that asks for `period_frames` at a time: two periods of the
/// old mix queued, room for a period and a block of a new one (the swap's room), and a period
/// more, so a mix change always enters at a seam inside the queue (never the queue-end join,
/// which adds a period); at least [`MIN_RING_BLOCKS`], at most [`MAX_RING_BLOCKS`].
pub fn ring_for_period(period_frames: usize) -> usize {
    let pb = period_frames.div_ceil(BLOCK_FRAMES).max(1);
    let room = (pb + 1).min(BUILT_BLOCKS);
    (room + 3 * pb).clamp(MIN_RING_BLOCKS, MAX_RING_BLOCKS)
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
        if rate == 0 || device.channels() == 0 {
            return Err(Error::Device(format!("{} reports no channels or no rate", device.name())));
        }
        if device.channels() > MAX_DEVICE_CHANNELS {
            return Err(Error::Device(format!(
                "{} has {} channels; Splice drives devices of up to {MAX_DEVICE_CHANNELS}",
                device.name(),
                device.channels()
            )));
        }
        let shared = Arc::new(Shared::new(rate, device.clock()));
        // Sized from the device's period, the ring is allocated at its largest and the feeder
        // fills as much of it as the period needs (known from the first callback).
        let ring =
            if options.fit_period { MAX_RING_BLOCKS.max(options.ring_blocks) } else { options.ring_blocks.max(2) };
        let (prod, cons) = rtrb::RingBuffer::<Block>::new(ring);
        let tap = (TAP_SECONDS * rate as f64) as usize * layout.channels();
        let (tap_in, samples) = rtrb::RingBuffer::<f32>::new(tap);
        let (tap_starts, starts) = rtrb::RingBuffer::new(TAP_STARTS);
        let tap_out = Tap { samples, starts, taken: 0 };
        let device_channels = device.channels();
        let callback = Callback {
            rx: cons,
            tap: tap_in,
            tap_starts,
            tap_frames: 0,
            tap_to: f64::NAN,
            shared: shared.clone(),
            map: DeviceMap { program: layout, device_channels },
            program_channels: layout.channels(),
            current: Block::default(),
            used: 0,
            have: false,
            rms_state: [0.0; METER_CHANNELS],
            rms_coeff: 1.0 - (-1.0 / (0.3 * rate as f32)).exp(),
            clock: ClockPoint::still(0.0, 0),
            was_playing: false,
            seek_seen: 0,
            cb_now: 0,
            cb_prev: 0,
            cb_period_ns: 0,
            heard_plan: 0,
            heard_to: f64::NAN,
            clock_epoch: u64::MAX,
            heard_epoch: u64::MAX,
            scratch: Some(Box::new([0.0; CONVERT_SAMPLES])),
            max_pops: ring + 2,
        };
        let ring_ask = (options.ring_blocks.max(2), options.fit_period);
        let (tx, rx) = mpsc::channel();
        let stats = Arc::new(Mutex::new(Stats::default()));
        let error = Arc::new(Mutex::new(None));
        let opts = MixerOptions { rate, layout, preroll: rate as usize / 4, ..Default::default() };
        let mixer = Mixer::new(plan, provider.clone(), opts);
        let track_order = Mutex::new(mixer.track_order());
        let feeder = {
            let shared = shared.clone();
            let stats = stats.clone();
            let error = error.clone();
            let working = shared.time.thread();
            std::thread::Builder::new()
                .name("splice-audio-feeder".into())
                .spawn(move || {
                    let _working = working;
                    feed(mixer, provider, prod, (rx, ring_ask), shared, stats, error)
                })
                .map_err(Error::Io)?
        };
        device.start(callback)?;
        Ok(Engine {
            shared,
            tx,
            asked: AtomicU64::new(0),
            feeder: Some(feeder),
            device,
            stats,
            error,
            rate,
            layout,
            device_channels,
            tap: Mutex::new(tap_out),
            track_order,
            ring_ask,
            ring_physical: ring,
        })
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

    fn send(&self, c: Command) {
        let _ = self.tx.send(c);
        self.shared.time.sent();
    }

    /// Sends what starts a transport epoch of its own in the feeder, and counts it as the feeder
    /// does.
    fn transport(&self, c: Command) {
        self.asked.fetch_add(1, Ordering::AcqRel);
        self.send(c);
    }

    /// Whether the device has been given sound of what was asked for last (play, a seek, a rate, a
    /// scrub): the clock says where that is. Before, it says where the sound was, however far from
    /// what was asked for that is.
    pub fn heard_since_asked(&self) -> bool {
        self.shared.clock_epoch.load(Ordering::Acquire) == self.asked.load(Ordering::Acquire)
    }

    pub fn play(&self) {
        self.transport(Command::Play);
    }
    pub fn pause(&self) {
        self.transport(Command::Pause);
    }
    /// Moves the playhead to output-rate timeline sample `sample`.
    pub fn seek(&self, sample: i64) {
        self.transport(Command::Seek(sample));
    }
    /// Shuttle rate (J/K/L): 1 normal, 2/4/8 faster, negative backwards, 0 stops. Values that
    /// are not finite are ignored; others are held to ±16.
    pub fn set_rate(&self, rate: f64) {
        if rate.is_finite() {
            self.transport(Command::Rate(rate));
        }
    }
    /// Plays a short grain at `sample` (dragging the playhead).
    pub fn scrub(&self, sample: i64) {
        self.transport(Command::Scrub(sample));
    }
    /// Test hook (feature `test-hooks`, off by default): the next `count` mixes built off the
    /// feeder wait `each` before the feeder takes them (the old mix plays on meanwhile), as if the
    /// feeder were held up on a loaded host.
    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    pub fn hold_pickups(&self, count: u64, each: Duration) {
        self.shared.hold_pickup_us.store(each.as_micros() as u64, Ordering::Relaxed);
        self.shared.hold_pickups.store(count, Ordering::Release);
    }

    /// Test hook (feature `test-hooks`, off by default): the feeder's timed waits for commands
    /// wake only every `grain` (Windows wakes them on its scheduler tick, about 15.6 ms; Linux
    /// at once), to reproduce that timing anywhere.
    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    pub fn set_wait_grain(&self, grain: Duration) {
        self.shared.wait_grain_us.store(grain.as_micros() as u64, Ordering::Relaxed);
    }

    /// Tests: the feeder stalls for `d` once, when it next takes a new plan (a slow feeder, as a
    /// debugger pause there would make it). Always compiled: one atomic read per mix change.
    #[doc(hidden)]
    pub fn stall_feeder_once(&self, d: Duration) {
        self.shared.stall_next_plan_us.store(d.as_micros() as u64, Ordering::Relaxed);
    }

    /// Tests: the feeder stalls for `d` once, when it next picks up a mix the builder finished
    /// (after the build, before its blocks go to the ring).
    #[doc(hidden)]
    pub fn stall_pickup_once(&self, d: Duration) {
        self.shared.stall_next_pickup_us.store(d.as_micros() as u64, Ordering::Relaxed);
    }

    /// Test hook (feature `test-hooks`, off by default): the next block the feeder renders is
    /// handed over `late`, or never (`None`), to show that a test hears it.
    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    pub fn spoil_next_block(&self, late: Option<Duration>) {
        self.shared.spoil_block.store(late.map_or(1, |d| d.as_micros().max(2) as u64), Ordering::Relaxed);
    }

    /// Test hook (feature `test-hooks`, off by default): every time the feeder reads the
    /// device's period, it becomes the other of `a` and `b` (frames), as if a callback with that
    /// period landed right after the read: a period change at any point of the feeder's work.
    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    pub fn flip_period_on_read(&self, a: u32, b: u32) {
        self.shared.flip_period.store((a as u64) << 32 | b as u64, Ordering::Relaxed);
    }

    /// The last mix change, once its first block was played: how long after
    /// [`Engine::set_plan`] that was (as the device callback took it) and the underruns in
    /// between. `None` until the last plan asked for is heard.
    pub fn last_switch(&self) -> Option<SwitchReport> {
        let s = &self.shared;
        let plan = s.switched_plan.load(Ordering::Acquire);
        if plan == 0 || plan < s.plan_asked.load(Ordering::Acquire) {
            return None;
        }
        let asked = s.asked_ns.load(Ordering::Relaxed);
        let heard = s.switched_ns.load(Ordering::Relaxed) - asked;
        let rendered = (s.rendered_plan.load(Ordering::Acquire) >= plan)
            .then(|| Duration::from_nanos((s.rendered_ns.load(Ordering::Relaxed) - asked).max(0) as u64));
        Some(SwitchReport {
            plan,
            heard_after: Duration::from_nanos(heard.max(0) as u64),
            rendered_after: rendered,
            handed_after: Duration::from_nanos((s.switch_handed_ns.load(Ordering::Relaxed) - asked).max(0) as u64),
            device_late: Duration::from_nanos(s.switch_late_ns.load(Ordering::Relaxed).max(0) as u64),
            underruns: s
                .underruns_at_switch
                .load(Ordering::Relaxed)
                .saturating_sub(s.underruns_at_ask.load(Ordering::Relaxed)),
        })
    }

    /// Plans handed over with [`Engine::set_plan`], and the plan the block being heard was
    /// rendered from (the same once a change is heard).
    pub fn plan_generations(&self) -> (u64, u64) {
        (self.shared.plan_asked.load(Ordering::Relaxed), self.shared.plan_heard.load(Ordering::Relaxed))
    }

    /// Swaps in an edited plan at the current position.
    pub fn set_plan(&self, plan: Arc<Plan>) {
        self.ask_plan(plan, false);
    }

    /// As [`Engine::set_plan`] for a plan that may differ only in levels, pans, automation and
    /// effect settings (a control being dragged, or let go of): the running mix takes it in place
    /// from the next block it renders, every effect keeping its state, the old sound fading into
    /// the new over 10 ms ([`Mixer::retune`]). Any other plan takes the way of `set_plan`.
    pub fn set_live(&self, plan: Arc<Plan>) {
        self.ask_plan(plan, true);
    }

    fn ask_plan(&self, plan: Arc<Plan>, live: bool) {
        self.shared.underruns_at_ask.store(self.shared.underruns.load(Ordering::Relaxed), Ordering::Relaxed);
        self.shared.asked_ns.store(self.shared.now_ns(), Ordering::Relaxed);
        self.shared.plan_asked.fetch_add(1, Ordering::Release);
        let mut order: Vec<TrackKey> = plan.tracks.keys().copied().collect();
        order.sort_unstable();
        if let Ok(mut o) = self.track_order.lock() {
            *o = order;
        }
        self.send(if live { Command::Live(plan) } else { Command::Plan(plan) });
    }

    /// A realtime trim on track `key`'s sum (linear gain left and right, before its effects),
    /// applied to the next blocks rendered without changing the plan: what a fader or pan being
    /// dragged sets. The next [`Engine::set_plan`] (the change made an edit) clears every trim; a
    /// trim set after it applies to the new mix too. By track key: each mix applies it to that
    /// track if it has it (a mix without the track ignores it; the plan that has it picks it up).
    /// A mix-only change: the transport epoch and the clock are untouched.
    pub fn set_track_trim(&self, key: TrackKey, left: f32, right: f32) {
        let clean = |v: f32| if v.is_finite() { v.clamp(0.0, 8.0) } else { 1.0 };
        // Stamped with the plans asked for so far: `set_plan` counts its request before sending
        // it, so a trim set after it applies to its mix, whenever the feeder takes the plan.
        let plan = self.shared.plan_asked.load(Ordering::Acquire);
        #[cfg(feature = "test-hooks")]
        {
            let pause = self.shared.trim_pause_us.swap(0, Ordering::Relaxed);
            if pause > 0 {
                self.shared.time.sleep(Duration::from_micros(pause));
            }
        }
        // The stamp and both gains change together: the feeder reads them under the same lock.
        let Ok(mut trims) = self.shared.trims.lock() else { return };
        if trims.len() >= MAX_TRIMS && !trims.contains_key(&key) {
            return;
        }
        trims.insert(key, Trim { left: clean(left), right: clean(right), plan });
        self.shared.trim_gen.fetch_add(1, Ordering::Release);
    }

    /// Test hook (feature `test-hooks`, off by default): the next [`Engine::set_track_trim`]
    /// waits `pause` between being stamped and being published, as if its thread were descheduled
    /// there.
    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    pub fn pause_trim_publication(&self, pause: Duration) {
        self.shared.trim_pause_us.store(pause.as_micros() as u64, Ordering::Relaxed);
    }

    /// Each track's peak (linear) in what was heard since the last call, by track key; at most
    /// [`METER_TRACKS`] tracks (the lowest keys). Just after a plan change the first blocks may
    /// still be the old plan's.
    pub fn track_meters(&self) -> Vec<(TrackKey, f32)> {
        let order = self.track_order.lock().map(|o| o.clone()).unwrap_or_default();
        order
            .into_iter()
            .zip(self.shared.track_peak.iter())
            .map(|(k, m)| (k, f32::from_bits(m.swap(0, Ordering::Relaxed))))
            .collect()
    }

    /// The timeline position being heard now, in output-rate samples (the picture follows it).
    pub fn clock(&self) -> f64 {
        self.shared.heard_now()
    }

    /// Clock in seconds.
    pub fn clock_seconds(&self) -> f64 {
        self.clock() / self.rate as f64
    }

    /// Whether the device is delivering what the engine gives it.
    pub fn health(&self) -> Health {
        match self.shared.device_error.load(Ordering::Acquire) {
            1 => return Health::DeviceLost,
            2 => return Health::StreamError,
            _ => {}
        }
        let since = self.shared.now_ns() - self.shared.last_callback.load(Ordering::Acquire);
        if self.shared.playing.load(Ordering::Acquire) && since > STALL.as_nanos() as i64 {
            Health::Stalled
        } else {
            Health::Ok
        }
    }

    /// Why the feeder stopped rendering (a source that failed, a position out of range), if it
    /// did. Playback stops when this is set.
    pub fn error(&self) -> Option<String> {
        self.error.lock().ok().and_then(|e| e.clone())
    }

    /// The program as it was played at normal speed since the last call (interleaved, in the
    /// engine's layout), appended to `out`; returns the frames lost because nobody read for
    /// longer than [`TAP_SECONDS`]. What a loudness meter measures.
    pub fn take_played(&self, out: &mut Vec<f32>) -> u64 {
        self.take_heard(out).0
    }

    /// [`Engine::take_played`], with where in what it appended the playback did not follow on
    /// from what was played before (it started, it was moved, or sound was lost there).
    pub fn take_heard(&self, out: &mut Vec<f32>) -> (u64, Vec<Start>) {
        let mut starts = Vec::new();
        if let Ok(mut tap) = self.tap.lock() {
            let Tap { samples, starts: jumps, taken } = &mut *tap;
            let n = samples.slots();
            if let Ok(chunk) = samples.read_chunk(n) {
                let (a, b) = chunk.as_slices();
                out.extend_from_slice(a);
                out.extend_from_slice(b);
                chunk.commit_all();
            }
            let frames = (n / self.layout.channels()) as u64;
            while let Ok(&(at, position)) = jumps.peek()
                && at < *taken + frames
            {
                starts.push(Start { frame: at.saturating_sub(*taken) as usize, sequence_start: position < 0.5 });
                let _ = jumps.pop();
            }
            *taken += frames;
        }
        (self.shared.tap_dropped.swap(0, Ordering::Relaxed), starts)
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
        s.switches = self.shared.switches.load(Ordering::Relaxed);
        s.switch_underruns = self.shared.switch_underruns.load(Ordering::Relaxed);
        s.builds = self.shared.builds.load(Ordering::Relaxed);
        s.last_build_us = self.shared.build_us.load(Ordering::Relaxed);
        s.switch_lead_us = self.shared.lead_us.load(Ordering::Relaxed);
        s.queued_at_switch = self.shared.queued_at_switch.load(Ordering::Relaxed);
        s.late_switches = self.shared.late_switches.load(Ordering::Relaxed);
        s.feeder_catch_up = self.shared.feeder_catch_up.load(Ordering::Relaxed);
        s.joins = self.shared.joins.load(Ordering::Relaxed);
        s.stale_dropped = self.shared.stale_dropped.load(Ordering::Relaxed);
        s.pop_bound_hits = self.shared.pop_bound_hits.load(Ordering::Relaxed);
        s.fill_bound_hits = self.shared.fill_bound_hits.load(Ordering::Relaxed);
        s.continuity_gaps = self.shared.continuity_gaps.load(Ordering::Relaxed);
        s.callbacks = self.shared.callbacks.load(Ordering::Relaxed);
        s.output_latency_ms = self.shared.latency_ns.load(Ordering::Relaxed) as f64 / 1e6;
        s.period_frames = self.shared.period_frames.load(Ordering::Relaxed);
        let (blocks, fit) = self.ring_ask;
        s.ring_blocks = if fit {
            ring_for_period(s.period_frames as usize).max(blocks).min(self.ring_physical)
        } else {
            self.ring_physical
        } as u64;
        s
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.send(Command::Stop);
        self.device.stop();
        let time = self.shared.time.clone();
        let _away = time.away();
        if let Some(t) = self.feeder.take() {
            let _ = t.join();
        }
    }
}

/// The feeder: renders blocks for the transport and keeps the ring full.
/// A new mix to build off the feeder thread: its plan, the mixer options, its number, the
/// timeline sample its first block starts at, and the transport changes at the time of asking.
struct BuildAsk {
    plan: Arc<Plan>,
    opts: MixerOptions,
    number: u64,
    start: i64,
    transport: u64,
    /// The play rate when asked (a late build catches up only at normal speed).
    rate: f64,
    /// A mix built too late to play from its first blocks, to render on from where it is (off
    /// the feeder) until it is `margin` blocks ahead of what is heard.
    resume: Option<Box<Built>>,
    margin: usize,
}

/// Blocks of a new mix the builder renders before it is swapped in: after the swap the device
/// starts on these (about 43 ms), not on one block the feeder must follow within a period.
const BUILT_BLOCKS: usize = 8;

/// A mix the builder made: the mixer (pre-rolled), its first blocks (planar) from `start`, how
/// long it took (seconds), and whether rendering it failed.
struct Built {
    mixer: Mixer,
    number: u64,
    start: i64,
    data: Vec<Vec<f32>>,
    took: f64,
    transport: u64,
    ok: Result<(), Error>,
    /// Times it was sent back to render on (built too late).
    catch_ups: u32,
}

/// Plan `plan`'s first blocks are rendered now (the newest such plan is kept).
fn mark_rendered(shared: &Shared, plan: u64) {
    if plan > shared.rendered_plan.load(Ordering::Relaxed) {
        shared.rendered_ns.store(shared.now_ns(), Ordering::Relaxed);
        shared.rendered_plan.store(plan, Ordering::Release);
    }
}

/// The builder thread: newest ask first (older ones queued behind it are skipped).
fn spawn_builder(
    provider: Arc<dyn SourceProvider>,
    ch: usize,
    shared: Arc<Shared>,
) -> (mpsc::Sender<BuildAsk>, mpsc::Receiver<Built>) {
    let (ask_tx, ask_rx) = mpsc::channel::<BuildAsk>();
    let (built_tx, built_rx) = mpsc::channel::<Built>();
    let working = shared.time.thread();
    let spawned = std::thread::Builder::new().name("splice-audio-builder".into()).spawn(move || {
        let _working = working;
        while let Ok(mut ask) = shared.time.recv(&ask_rx, None) {
            while let Ok(newer) = ask_rx.try_recv() {
                ask = newer;
            }
            let t0 = shared.time.now();
            let (mut mixer, mut data, mut start, mut ok, catch_ups, before) = match ask.resume.take() {
                // Built for a transport that has moved since (a seek while it built): the same
                // mixer renders afresh from the new start (nothing is opened again).
                Some(b) if b.start != ask.start => {
                    let (mut mixer, mut data) = (b.mixer, b.data);
                    let ok = b.ok.and_then(|()| mixer.render(ask.start, &mut data, BLOCK_FRAMES * BUILT_BLOCKS));
                    (mixer, data, ask.start, ok, b.catch_ups, b.took)
                }
                // Built too late: it renders on from where it is (nothing is opened again).
                Some(b) => (b.mixer, b.data, b.start, b.ok, b.catch_ups + 1, b.took),
                None => {
                    let mut mixer = Mixer::new(ask.plan.clone(), provider.clone(), ask.opts.clone());
                    let mut data = vec![vec![0f32; BLOCK_FRAMES * BUILT_BLOCKS]; ch];
                    let ok = mixer.render(ask.start, &mut data, BLOCK_FRAMES * BUILT_BLOCKS);
                    (mixer, data, ask.start, ok, 0, 0.0)
                }
            };
            // Built later than planned (another change was building first, or its sources were
            // slow to open): render on until its blocks lie ahead of what is heard. Rendering on
            // is sequential, so nothing is opened again; the change is heard a little later
            // instead of from a time already heard.
            // A block at a time: the blocks kept are always the last ones rendered, so the
            // change is heard at most a block later than it could be.
            let margin = (BLOCK_FRAMES * ask.margin) as f64;
            let mut one = vec![vec![0f32; BLOCK_FRAMES]; ch];
            for _ in 0..(BUILT_BLOCKS * 2000) {
                if ok.is_err() || ask.rate != 1.0 || start as f64 >= shared.handed_end() + margin {
                    break;
                }
                let next = start + (BLOCK_FRAMES * BUILT_BLOCKS) as i64;
                ok = mixer.render(next, &mut one, BLOCK_FRAMES);
                for (d, o) in data.iter_mut().zip(&one) {
                    d.copy_within(BLOCK_FRAMES.., 0);
                    d[BLOCK_FRAMES * (BUILT_BLOCKS - 1)..].copy_from_slice(o);
                }
                start += BLOCK_FRAMES as i64;
            }
            if ok.is_ok() {
                mark_rendered(&shared, ask.number);
            }
            shared.builds.fetch_add(1, Ordering::Relaxed);
            let built = Built {
                mixer,
                number: ask.number,
                start,
                data,
                took: before + (shared.time.now() - t0).as_secs_f64(),
                transport: ask.transport,
                ok,
                catch_ups,
            };
            if built_tx.send(built).is_err() {
                return;
            }
        }
    });
    if let Err(e) = spawned {
        log::error!("could not start the audio mix builder: {e}");
    }
    (ask_tx, built_rx)
}

/// Queues a built mix's first blocks (planar `data`), from block `first` on, at `pos` as blocks
/// of `generation` in transport epoch `epoch`, advancing `pos` past them.
#[allow(clippy::too_many_arguments)]
fn stage(
    prepared: &mut std::collections::VecDeque<Block>,
    block: &mut Block,
    mixer: &mut Mixer,
    (data, first): (&[Vec<f32>], usize),
    plan: u64,
    (generation, epoch): (u64, u64),
    pos: &mut f64,
    ch: usize,
) {
    mixer.take_track_peaks(&mut block.tracks);
    prepared.clear();
    for k in first..BUILT_BLOCKS {
        block.generation = generation;
        block.epoch = epoch;
        block.plan = plan;
        block.frames = BLOCK_FRAMES;
        block.position = *pos;
        block.step = 1.0;
        block.end = false;
        for i in 0..BLOCK_FRAMES {
            for c in 0..ch {
                block.data[i * ch + c] = data[c][k * BLOCK_FRAMES + i];
            }
        }
        prepared.push_back(*block);
        *pos += BLOCK_FRAMES as f64;
        block.tracks = [0.0; METER_TRACKS];
    }
}

/// The device's period as the feeder reads it: once per pass, so every decision in a pass (the
/// ring's size, the room a swap needs, what is queued) agrees, whenever the device changes it.
fn feeder_period(shared: &Shared) -> usize {
    let period = shared.period_frames.load(Ordering::Relaxed);
    #[cfg(feature = "test-hooks")]
    {
        let flip = shared.flip_period.load(Ordering::Relaxed);
        if flip != 0 {
            let (a, b) = (flip >> 32, flip & 0xffff_ffff);
            shared.period_frames.store(if period == a { b } else { a }, Ordering::Relaxed);
        }
    }
    period as usize
}

/// The realtime trims as set now, given to `mixer`, the mix of plan `plan` (also a mixer just
/// swapped in), by track key: those set since that plan was asked for, on its own tracks; older
/// ones belong to the mixes before its committed values (the next plan clears every trim), so it
/// plays at unity there. Read whole under the lock (never in the device callback).
fn apply_trims(shared: &Shared, (mixer, plan): (&mut Mixer, u64), seen: &mut u64) {
    trims_to(shared, (mixer, plan), seen, false);
}

/// [`Mixer::retune`] with the trims set since plan number `plan` was asked for; whether the mixer
/// took it.
fn retune_live(shared: &Shared, mixer: &mut Mixer, plan: &Arc<Plan>, number: u64, seen: &mut u64) -> bool {
    let Ok(trims) = shared.trims.lock() else { return false };
    let took = mixer.retune(plan.clone(), |key| match trims.get(&key) {
        Some(t) if t.plan >= number => (t.left, t.right),
        _ => (1.0, 1.0),
    });
    if took {
        *seen = shared.trim_gen.load(Ordering::Acquire);
    }
    took
}

/// As [`apply_trims`] for a trim changed while playing: the next block ramps to it.
fn ramp_trims(shared: &Shared, (mixer, plan): (&mut Mixer, u64), seen: &mut u64) {
    trims_to(shared, (mixer, plan), seen, true);
}

fn trims_to(shared: &Shared, (mixer, plan): (&mut Mixer, u64), seen: &mut u64, ramp: bool) {
    let Ok(trims) = shared.trims.lock() else { return };
    *seen = shared.trim_gen.load(Ordering::Acquire);
    let of = |key| match trims.get(&key) {
        Some(t) if t.plan >= plan => (t.left, t.right),
        _ => (1.0, 1.0),
    };
    if ramp { mixer.set_trims_by(of) } else { mixer.prime_trims_by(of) }
}

fn feed(
    mut mixer: Mixer,
    provider: Arc<dyn SourceProvider>,
    mut tx: rtrb::Producer<Block>,
    (rx, (ring_blocks, fit_period)): (mpsc::Receiver<Command>, (usize, bool)),
    shared: Arc<Shared>,
    stats: Arc<Mutex<Stats>>,
    error: Arc<Mutex<Option<String>>>,
) {
    let ch = mixer.output_layout().channels();
    // The ring allocated, and the part of it the feeder fills (grown to the device's period).
    let physical = tx.buffer().capacity();
    // Both from the period read for the pass (`pf`, see `feeder_period`). While the device is
    // stalled (playing, no callback for `STALL`) the whole ring is filled: a device that comes
    // back asking for a much longer period (512 frames, then 10,240) finds that much queued in
    // its first callback, not silence after the part sized for the old period. Played on, the
    // queue drains back to the period's part (nothing is pushed while it is over).
    let stalled = std::cell::Cell::new(false);
    let cap = |pf: usize| {
        if !fit_period || stalled.get() { physical } else { ring_for_period(pf).max(ring_blocks).min(physical) }
    };
    // Free slots in that part.
    let free = |tx: &rtrb::Producer<Block>, pf: usize| tx.slots().saturating_sub(physical - cap(pf));
    let mut generation = 0u64;
    let mut plan_gen = 0u64;
    // A mix change waiting for its first block, and how far ahead (seconds) such a block is
    // rendered (learned from previous switches).
    // The plan the mixer in use was built from (stamped on its blocks), the transport changes
    // so far, and the builder of new mixes (see `BuildAsk`).
    let mut mixer_plan = 0u64;
    let mut building = false;
    // The transport the mix being built is for: room is kept for it only while that holds.
    let mut build_transport = 0u64;
    let mut ready: Option<Built> = None;
    // A new mix that starts at or after the end of the queued old mix: the old mix renders on
    // up to its start, and its blocks follow in the same generation (nothing dropped).
    let mut join: Option<Built> = None;
    // The test hook's hold on the built mix waiting (see `Engine::hold_pickups`).
    #[cfg(feature = "test-hooks")]
    let mut held_since: Option<Duration> = None;
    let mut prepared: std::collections::VecDeque<Block> = std::collections::VecDeque::with_capacity(BUILT_BLOCKS);
    let mut transport_gen = 0u64;
    let (build_tx, built_rx) = spawn_builder(provider.clone(), ch, shared.clone());
    let mut switch_lead = 0.03f64;
    // A command taken while coalescing plans, handled next; the trims last applied (see
    // `Engine::set_track_trim`).
    let mut trims_seen = u64::MAX;
    let mut deferred: Option<Command> = None;
    let mut playing = false;
    let mut rate = 1.0f64;
    let mut pos = 0f64; // timeline sample of the next block's first frame
    // A seek since the last pause: `pos` is where to start, not what the clock says.
    let mut sought = true;
    let mut scrub: Option<(i64, usize)> = None; // (position, frames left)
    let mut planar = vec![vec![0f32; BLOCK_FRAMES]; ch];
    // A chunk of timeline rendered forward, played from (for reverse and fast shuttle).
    let mut chunk: Vec<Vec<f32>> = vec![Vec::new(); ch];
    let mut chunk_start = i64::MIN;
    let mut block = Block::default();
    let mut rendered = 0u64;
    let mut worst = 0u64;
    // A new generation, whose blocks start at timeline sample `start` in transport epoch `epoch`.
    let bump = |g: &mut u64, shared: &Shared, start: f64, epoch: u64| {
        *g += 1;
        shared.announce(*g, start, epoch);
    };
    // Blocks the device takes per callback (at least one), and the room a new mix's first blocks
    // need in the ring before it is swapped in: enough for the callback that reaches its seam to
    // find a whole period of it past a seam inside a block, never the whole ring.
    let period_blocks = |pf: usize| pf.div_ceil(BLOCK_FRAMES).max(1);
    let need = |pf: usize| (period_blocks(pf) + 1).min(BUILT_BLOCKS).min(cap(pf) - 1).max(1);
    // Where a new mix starts: past what the device was handed, by the build's lead (`lead`
    // frames), or by the time the device takes to make room for its first blocks if that is
    // longer (the ring is kept from filling meanwhile); on the queue's block grid, so the old mix
    // reaches it with whole blocks (a short one at a join would leave a small ring less than a
    // period) and a seam falls between two blocks.
    let seam_start = |shared: &Shared, pf: usize, pos: f64, slots: usize, lead: f64| {
        let pb = period_blocks(pf);
        let wait_blocks = need(pf).saturating_sub(slots);
        let room_frames = (wait_blocks.div_ceil(pb) * pb * BLOCK_FRAMES) as f64;
        let from = shared.handed_end() + lead.max(room_frames);
        let grid = BLOCK_FRAMES as f64;
        (pos + ((from - pos) / grid).ceil() * grid).round() as i64
    };
    // The room kept free while a mix is building: that much, but never so much that less than two
    // periods of the old mix are queued (a small ring would run dry while it waits on a loaded
    // host). Room for the swap then comes as the device takes its next period.
    let reserve = |pf: usize| need(pf).min(cap(pf).saturating_sub(2 * period_blocks(pf)));
    let fail = |e: Error, shared: &Shared| {
        log::error!("audio playback stopped: {e}");
        if let Ok(mut slot) = error.lock() {
            *slot = Some(e.to_string());
        }
        shared.playing.store(false, Ordering::Release);
    };
    loop {
        // The device's period for this pass (see `feeder_period`).
        let pf = feeder_period(&shared);
        let since = shared.now_ns() - shared.last_callback.load(Ordering::Acquire);
        stalled.set(shared.playing.load(Ordering::Acquire) && since > STALL.as_nanos() as i64);
        // Commands first (never wait while there is room and something to play).
        let active = playing || scrub.is_some();
        let next = match deferred.take() {
            Some(cmd) => Ok(cmd),
            // Room and something to play: never wait.
            None if active && free(&tx, pf) > 0 => wait_for(&shared.time, &rx, Duration::ZERO, 0),
            // A full ring while playing: look for a command, then sleep a fraction of the device's
            // period. Not a timed wait for the command: Windows ends those only on its scheduler
            // tick (about 15.6 ms, longer than a small ring holds), while its sleeps are precise.
            None if active => match rx.try_recv() {
                Ok(cmd) => Ok(cmd),
                Err(mpsc::TryRecvError::Disconnected) => Err(mpsc::RecvTimeoutError::Disconnected),
                Err(mpsc::TryRecvError::Empty) => {
                    let period = pf as f64 / mixer.rate() as f64;
                    shared.time.sleep(
                        Duration::from_secs_f64(period / 4.0)
                            .clamp(Duration::from_micros(250), Duration::from_millis(2)),
                    );
                    Err(mpsc::RecvTimeoutError::Timeout)
                }
            },
            None => {
                #[cfg(feature = "test-hooks")]
                let grain = shared.wait_grain_us.load(Ordering::Relaxed);
                #[cfg(not(feature = "test-hooks"))]
                let grain = 0;
                wait_for(&shared.time, &rx, Duration::from_millis(2), grain)
            }
        };
        match next {
            Ok(cmd) => {
                let mut live = matches!(cmd, Command::Live(_));
                match cmd {
                    Command::Play => {
                        // A transport change starts a generation of its own (a mix being built
                        // for the old position no longer brings its first block).
                        transport_gen += 1;
                        if !sought {
                            pos = shared.heard_now().round();
                        }
                        // Normal speed plays whole samples (a shuttle may have left `pos` between two).
                        pos = pos.round();
                        playing = true;
                        scrub = None;
                        rate = 1.0;
                        bump(&mut generation, &shared, pos, transport_gen);
                        shared.playing.store(true, Ordering::Release);
                    }
                    Command::Pause => {
                        // A transport change starts a generation of its own (a mix being built
                        // for the old position no longer brings its first block).
                        transport_gen += 1;
                        playing = false;
                        scrub = None;
                        sought = false;
                        shared.playing.store(false, Ordering::Release);
                        bump(&mut generation, &shared, pos, transport_gen);
                    }
                    Command::Seek(s) => {
                        // A transport change starts a generation of its own (a mix being built
                        // for the old position no longer brings its first block).
                        transport_gen += 1;
                        pos = s as f64;
                        sought = true;
                        bump(&mut generation, &shared, pos, transport_gen);
                        shared.seek_pos.store(pos.to_bits(), Ordering::Release);
                        shared.seek_gen.store(generation, Ordering::Release);
                    }
                    Command::Rate(r) => {
                        // A transport change starts a generation of its own (a mix being built
                        // for the old position no longer brings its first block).
                        transport_gen += 1;
                        if playing || !sought {
                            // Continue from what is heard, not from what was queued.
                            pos = shared.heard_now().round();
                        }
                        if r == 0.0 {
                            playing = false;
                            sought = false;
                            shared.playing.store(false, Ordering::Release);
                        } else {
                            rate = r.clamp(-16.0, 16.0);
                            playing = true;
                            // Playing from here: a later play or rate change goes on from what is heard.
                            sought = false;
                            shared.playing.store(true, Ordering::Release);
                        }
                        bump(&mut generation, &shared, pos, transport_gen);
                    }
                    Command::Scrub(s) => {
                        // A transport change starts a generation of its own (a mix being built
                        // for the old position no longer brings its first block).
                        transport_gen += 1;
                        playing = false;
                        rate = 1.0;
                        pos = s as f64;
                        sought = true;
                        scrub = Some((s, (SCRUB_SECONDS * mixer.rate() as f64) as usize));
                        bump(&mut generation, &shared, pos, transport_gen);
                        shared.playing.store(true, Ordering::Release);
                    }
                    Command::Plan(mut p) | Command::Live(mut p) => {
                        // Latest wins: plans queued behind this one replace it (a fader drag
                        // released several times), and only the newest mixer is built.
                        while let Ok(next) = rx.try_recv() {
                            match next {
                                Command::Plan(q) => {
                                    plan_gen += 1;
                                    p = q;
                                    live = false;
                                }
                                Command::Live(q) => {
                                    plan_gen += 1;
                                    p = q;
                                }
                                other => {
                                    deferred = Some(other);
                                    break;
                                }
                            }
                        }
                        plan_gen += 1;
                        let stall = shared.stall_next_plan_us.swap(0, Ordering::Relaxed);
                        if stall > 0 {
                            shared.time.sleep(Duration::from_micros(stall));
                        }
                        let opts = mixer.options().clone();
                        // Only levels and settings changed, and no other mix is on its way: the
                        // running one goes on with it. (With one on its way, what is running is
                        // already the past: the newest plan is built as a whole.)
                        let alone = !building && ready.is_none() && join.is_none();
                        if live && alone && retune_live(&shared, &mut mixer, &p, plan_gen, &mut trims_seen) {
                            mixer_plan = plan_gen;
                            mark_rendered(&shared, plan_gen);
                            chunk_start = i64::MIN;
                            if !playing && scrub.is_none() {
                                bump(&mut generation, &shared, pos, transport_gen);
                            }
                        } else if playing {
                            // Gapless and off this thread: the builder makes the new mixer and
                            // renders its first block at what will be heard by then, while this
                            // thread keeps the device fed with the old mix.
                            // Past what the device was handed (and its next period), by the build's
                            // lead, or by the time the device takes to make room for the first
                            // blocks if that is longer (the ring is kept from filling meanwhile).
                            let start = seam_start(&shared, pf, pos, free(&tx, pf), switch_lead * mixer.rate() as f64);
                            let ask = BuildAsk {
                                plan: p,
                                opts,
                                number: plan_gen,
                                start,
                                transport: transport_gen,
                                rate,
                                resume: None,
                                // Its start is past what the device was handed: a block of margin
                                // if the build runs long.
                                margin: 1,
                            };
                            if build_tx.send(ask).is_err() {
                                return;
                            }
                            shared.time.sent();
                            building = true;
                            build_transport = transport_gen;
                            ready = None;
                        } else {
                            // Paused: nothing is playing, so the new mix simply replaces the old, and
                            // one built before it that was still waiting for room.
                            ready = None;
                            building = false;
                            mixer = Mixer::new(p, provider.clone(), opts);
                            mixer_plan = plan_gen;
                            mark_rendered(&shared, plan_gen);
                            apply_trims(&shared, (&mut mixer, mixer_plan), &mut trims_seen);
                            chunk_start = i64::MIN;
                            bump(&mut generation, &shared, pos, transport_gen);
                        }
                    }
                    Command::Stop => return,
                }
                continue;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        }
        // A new mix the builder finished: it replaces the old one as soon as there is room in
        // the ring for its first blocks (so the device finds them the moment it is switched).
        while let Ok(b) = built_rx.try_recv() {
            let stall = shared.stall_next_pickup_us.swap(0, Ordering::Relaxed);
            if stall > 0 {
                shared.time.sleep(Duration::from_micros(stall));
            }
            if b.number == plan_gen {
                ready = Some(b);
            }
        }
        // A join waiting for a mix that is no longer the newest, or for a transport that moved:
        // dropped (a newer one is building), or taken now (the transport renders afresh).
        if join.as_ref().is_some_and(|j| j.number != plan_gen) {
            join = None;
        }
        if let Some(j) = join.take_if(|j| !(playing && rate == 1.0 && scrub.is_none() && j.transport == transport_gen))
        {
            building = false;
            mixer = j.mixer;
            mixer_plan = j.number;
            apply_trims(&shared, (&mut mixer, mixer_plan), &mut trims_seen);
            chunk_start = i64::MIN;
        }
        // The test hook: a built mix waits (the old mix plays on) as if this thread were held up.
        #[cfg(feature = "test-hooks")]
        let held = {
            if ready.is_some() && shared.hold_pickups.load(Ordering::Acquire) > 0 {
                let since = *held_since.get_or_insert_with(|| shared.time.now());
                if shared.time.now() - since >= Duration::from_micros(shared.hold_pickup_us.load(Ordering::Relaxed)) {
                    shared.hold_pickups.fetch_sub(1, Ordering::AcqRel);
                    held_since = None;
                }
            }
            held_since.is_some()
        };
        #[cfg(not(feature = "test-hooks"))]
        let held = false;
        // Room for the first blocks the device will need past the seam (see `need`).
        let room = free(&tx, pf) >= need(pf);
        // Not while the last new mix's first blocks are still going in: `pos` is already past
        // them, and staging another would drop them.
        if !held
            && prepared.is_empty()
            && let Some(mut b) = ready.take()
        {
            let usable = playing && rate == 1.0 && scrub.is_none() && b.transport == transport_gen && b.ok.is_ok();
            // Built later than planned (another change was building first, its sources were slow
            // to open, or this thread was held up): its first blocks would sound from a time
            // already heard. Decided once, here.
            // Judged from what the device was handed, not what is heard (that lags by the output
            // latency and a period).
            let late = usable && (b.start as f64) < shared.handed_end();
            // A ring too small to hold two periods of the old mix and room for the new one's
            // first blocks (a period and a block): waiting for room would drain it. A new mix
            // that starts inside the queue joins from the queue's end instead, with its blocks
            // from there (no room needed); if they do not reach that far it renders on first.
            // Built for a transport that has moved since (a seek or play while it built), and
            // playing at normal speed now: it goes back to the builder to render from the new
            // position, while the queue (already the new position's) plays on with the old mix;
            // nothing queued is dropped.
            let moved = playing && rate == 1.0 && scrub.is_none() && b.transport != transport_gen && b.ok.is_ok();
            let small = cap(pf) < need(pf) + 2 * period_blocks(pf);
            let built_end = (b.start + (BLOCK_FRAMES * BUILT_BLOCKS) as i64) as f64;
            let inside = usable && !late && (b.start as f64) < pos;
            let tail_join = inside && small && pos < built_end;
            if moved {
                let ask = BuildAsk {
                    plan: b.mixer.plan().clone(),
                    opts: b.mixer.options().clone(),
                    number: b.number,
                    start: seam_start(&shared, pf, pos, free(&tx, pf), switch_lead * mixer.rate() as f64),
                    transport: transport_gen,
                    rate,
                    resume: Some(Box::new(b)),
                    margin: 1,
                };
                if build_tx.send(ask).is_err() {
                    return;
                }
                shared.time.sent();
                building = true;
                build_transport = transport_gen;
            } else if inside && small && !tail_join {
                // Back to the builder to render on until it starts past the queue.
                let ask = BuildAsk {
                    plan: b.mixer.plan().clone(),
                    opts: b.mixer.options().clone(),
                    number: b.number,
                    start: b.start,
                    transport: b.transport,
                    rate,
                    resume: Some(Box::new(b)),
                    margin: cap(pf),
                };
                if build_tx.send(ask).is_err() {
                    return;
                }
                shared.time.sent();
            } else if late && b.catch_ups < 4 {
                // Back to the builder to render on (with a wider margin each time), while this
                // thread keeps the device fed with the old mix: it never does a build's work.
                shared.late_switches.fetch_add(1, Ordering::Relaxed);
                let margin = (4usize << (b.catch_ups + 1)).min(BUILT_BLOCKS * 3);
                let ask = BuildAsk {
                    plan: b.mixer.plan().clone(),
                    opts: b.mixer.options().clone(),
                    number: b.number,
                    start: b.start,
                    transport: b.transport,
                    rate,
                    resume: Some(Box::new(b)),
                    margin,
                };
                if build_tx.send(ask).is_err() {
                    return;
                }
                shared.time.sent();
            } else if inside && !small && !room {
                // Waiting for room for its first blocks: the device drains what is queued.
                ready = Some(b);
                shared.time.sleep(Duration::from_micros(500));
                continue;
            } else {
                shared.build_us.store((b.took * 1e6) as u64, Ordering::Relaxed);
                shared.lead_us.store((switch_lead * 1e6) as u64, Ordering::Relaxed);
                // What the ring really holds (not the part in use less its free slots: that part
                // follows the period, which the device may change at any time).
                shared.queued_at_switch.store((physical - tx.slots()) as u64, Ordering::Relaxed);
                switch_lead = (0.5 * switch_lead + 0.5 * b.took * 1.5).clamp(0.005, 0.5);
                if let Err(e) = std::mem::replace(&mut b.ok, Ok(())) {
                    playing = false;
                    fail(e, &shared);
                }
                if usable && !late && (b.start as f64) >= pos {
                    // It starts at or after the end of what is queued: the old mix renders on up
                    // to its start (a short block at the seam), then its blocks follow in the
                    // same generation. Room stays kept for them meanwhile.
                    building = true;
                    build_transport = b.transport;
                    join = Some(b);
                } else {
                    building = false;
                    mixer = b.mixer;
                    mixer_plan = b.number;
                    apply_trims(&shared, (&mut mixer, mixer_plan), &mut trims_seen);
                    chunk_start = i64::MIN;
                    if late || tail_join {
                        if late {
                            shared.late_switches.fetch_add(1, Ordering::Relaxed);
                        } else {
                            shared.joins.fetch_add(1, Ordering::Relaxed);
                        }
                        // Still late after rendering on several times (a host too loaded to keep
                        // up), or in a small ring: the new mix goes on from where the queued
                        // blocks end: nothing is dropped, so there is no gap and no step back; it
                        // is heard once those have played. Its mixer renders on to there if its
                        // blocks do not reach it (sequentially: nothing is opened again).
                        prepared.clear();
                        let mut at = b.start + (BLOCK_FRAMES * BUILT_BLOCKS) as i64;
                        let target = pos.round() as i64;
                        if at > target {
                            // Its blocks reach past the queued end (a shallow queue): the ones
                            // from there join after it (on the grid, so whole blocks), not a jump
                            // to their end.
                            let skip = (target - b.start).max(0) as usize;
                            let first = skip.div_ceil(BLOCK_FRAMES);
                            pos = (b.start + (first * BLOCK_FRAMES) as i64) as f64;
                            let ids = (generation, transport_gen);
                            stage(&mut prepared, &mut block, &mut mixer, (&b.data, first), b.number, ids, &mut pos, ch);
                            at = pos as i64;
                        }
                        while at < target {
                            let n = ((target - at) as usize).min(BLOCK_FRAMES);
                            if let Err(e) = mixer.render(at, &mut planar, n) {
                                playing = false;
                                fail(e, &shared);
                                break;
                            }
                            shared.feeder_catch_up.fetch_add(1, Ordering::Relaxed);
                            at += n as i64;
                        }
                        pos = at as f64;
                    } else if usable {
                        // It starts inside what is queued: its blocks are the next generation,
                        // with the seam at its start. The callback plays the old mix up to the
                        // seam and enters the new one where the old left off. Pushed first,
                        // announced after: a callback in between finds them (it takes a newer
                        // generation than announced) instead of an empty ring.
                        pos = b.start as f64;
                        let ids = (generation + 1, transport_gen);
                        stage(&mut prepared, &mut block, &mut mixer, (&b.data, 0), b.number, ids, &mut pos, ch);
                        while free(&tx, pf) > 0 {
                            let Some(mut first) = prepared.pop_front() else { break };
                            first.handed_ns = shared.now_ns();
                            let _ = tx.push(first);
                        }
                        bump(&mut generation, &shared, b.start as f64, transport_gen);
                    } else if playing {
                        // The transport moved meanwhile (a seek, play or shuttle the queue already
                        // follows): the new mix goes on from what the device has not been handed
                        // in the new position, never from the clock published before the move.
                        pos = shared.handed_end();
                        if rate == 1.0 {
                            pos = pos.round();
                        }
                        bump(&mut generation, &shared, pos, transport_gen);
                    }
                }
            }
        }
        if !(playing || scrub.is_some()) {
            prepared.clear();
            continue;
        }
        // The rest of a new mix's first blocks go in before anything is rendered.
        if !prepared.is_empty() {
            while free(&tx, pf) > 0 {
                let Some(mut first) = prepared.pop_front() else { break };
                if first.generation != generation {
                    prepared.clear();
                    break;
                }
                first.handed_ns = shared.now_ns();
                let _ = tx.push(first);
            }
            if !prepared.is_empty() {
                shared.time.sleep(Duration::from_micros(500));
            }
            continue;
        }
        // The old mix has reached the joining mix's start: its blocks follow, same generation.
        if let Some(j) = join.take_if(|j| pos >= j.start as f64) {
            shared.joins.fetch_add(1, Ordering::Relaxed);
            building = false;
            mixer = j.mixer;
            mixer_plan = j.number;
            apply_trims(&shared, (&mut mixer, mixer_plan), &mut trims_seen);
            chunk_start = i64::MIN;
            stage(
                &mut prepared,
                &mut block,
                &mut mixer,
                (&j.data, 0),
                j.number,
                (generation, transport_gen),
                &mut pos,
                ch,
            );
            continue;
        }
        // While a new mix is being built, room is kept in the ring for its first blocks (the
        // producer cannot take queued blocks back out).
        // (Not for a mix built for a transport that has moved: the room would starve the new
        // position, and that mix is built again for it.)
        if free(&tx, pf) == 0 || (building && build_transport == transport_gen && free(&tx, pf) <= reserve(pf)) {
            shared.time.sleep(Duration::from_micros(500));
            continue;
        }
        // Realtime trims (a fader or pan being dragged), read when they change: ramped across
        // the next block, so a drag does not click.
        if shared.trim_gen.load(Ordering::Acquire) != trims_seen {
            ramp_trims(&shared, (&mut mixer, mixer_plan), &mut trims_seen);
        }
        let t0 = Instant::now();
        // Up to a joining mix's start (a short block at the seam).
        let n = match &join {
            Some(j) if rate == 1.0 && scrub.is_none() => {
                ((j.start as f64 - pos).round() as usize).clamp(1, BLOCK_FRAMES)
            }
            _ => BLOCK_FRAMES,
        };
        // A mix switch's first block belongs to the next generation; the callback is told to
        // take it (dropping the old mix's queued blocks) only once it is ready.
        block.generation = generation;
        block.epoch = transport_gen;
        block.plan = mixer_plan;
        block.frames = n;
        block.position = pos;
        block.end = false;
        if let Some((at, left)) = scrub {
            // A scrub grain: normal speed, faded in and out over 2 ms.
            let take = n.min(left);
            if let Err(e) = mixer.render(pos as i64, &mut planar, take) {
                scrub = None;
                fail(e, &shared);
                continue;
            }
            let total = (SCRUB_SECONDS * mixer.rate() as f64) as usize;
            let ramp = ((0.002 * mixer.rate() as f64) as usize).max(1);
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
            if let Err(e) = mixer.render(pos as i64, &mut planar, n) {
                playing = false;
                fail(e, &shared);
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
            let mut failed = None;
            for i in 0..n {
                let p = pos + i as f64 * rate;
                let base = p.floor() as i64;
                if base < chunk_start || base.saturating_add(1) >= chunk_start.saturating_add(chunk[0].len() as i64) {
                    let start = if rate > 0.0 { base } else { base.saturating_sub(chunk_len - 2) };
                    for c in chunk.iter_mut() {
                        c.resize(chunk_len as usize, 0.0);
                    }
                    if let Err(e) = mixer.render(start, &mut chunk, chunk_len as usize) {
                        failed = Some(e);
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
            if let Some(e) = failed {
                playing = false;
                fail(e, &shared);
                continue;
            }
            block.step = rate;
            pos += n as f64 * rate;
        }
        mixer.take_track_peaks(&mut block.tracks);
        let us = t0.elapsed().as_micros() as u64;
        worst = worst.max(us);
        rendered += 1;
        #[cfg(feature = "test-hooks")]
        match shared.spoil_block.swap(0, Ordering::Relaxed) {
            0 => {}
            1 => continue,
            late => shared.time.sleep(Duration::from_micros(late)),
        }
        block.handed_ns = shared.now_ns();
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
        // How well a sample format of the device serves (`start` plays these and no others).
        let serves = |f: cpal::SampleFormat| {
            use cpal::SampleFormat::{F32, I16, I32, U16};
            [F32, I32, I16, U16].iter().position(|x| *x == f)
        };
        if rate.is_some() || channels.is_some() || serves(format).is_none() {
            let want_rate = rate.unwrap_or(config.sample_rate);
            let want_ch = channels.map(|c| c as u16).unwrap_or(config.channels);
            let ranges = device.supported_output_configs().map_err(|e| Error::Device(format!("{name}: {e}")))?;
            let pick = ranges
                .filter(|r| r.channels() == want_ch && serves(r.sample_format()).is_some())
                .filter_map(|r| r.try_with_sample_rate(want_rate))
                .min_by_key(|c| serves(c.sample_format()))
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
        let reporter = callback.error_reporter();
        let err = move |e: cpal::Error| {
            // Atomics only: this may run on the audio thread.
            match e.kind() {
                cpal::ErrorKind::DeviceNotAvailable => reporter.device_lost(),
                _ => reporter.stream_error(),
            }
        };
        let latency = |info: &cpal::OutputCallbackInfo| {
            let ts = info.timestamp();
            ts.playback.duration_since(ts.callback)
        };
        let config = self.config;
        let stream = match self.format {
            cpal::SampleFormat::F32 => self.device.build_output_stream(
                config,
                move |out: &mut [f32], info: &cpal::OutputCallbackInfo| callback.fill(out, latency(info)),
                err,
                None,
            ),
            cpal::SampleFormat::I16 => self.device.build_output_stream(
                config,
                move |out: &mut [i16], info: &cpal::OutputCallbackInfo| callback.fill_as(out, latency(info)),
                err,
                None,
            ),
            cpal::SampleFormat::U16 => self.device.build_output_stream(
                config,
                move |out: &mut [u16], info: &cpal::OutputCallbackInfo| callback.fill_as(out, latency(info)),
                err,
                None,
            ),
            cpal::SampleFormat::I32 => self.device.build_output_stream(
                config,
                move |out: &mut [i32], info: &cpal::OutputCallbackInfo| callback.fill_as(out, latency(info)),
                err,
                None,
            ),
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

#[cfg(test)]
mod tests {
    use super::*;

    fn callback(ring: usize, device_channels: usize) -> (Callback, rtrb::Producer<Block>, Arc<Shared>) {
        let shared = Arc::new(Shared::new(48000, Clock::system()));
        let (prod, cons) = rtrb::RingBuffer::<Block>::new(ring);
        let cb = Callback {
            rx: cons,
            tap: rtrb::RingBuffer::new(1024).0,
            tap_starts: rtrb::RingBuffer::new(8).0,
            tap_frames: 0,
            tap_to: f64::NAN,
            shared: shared.clone(),
            map: DeviceMap { program: Layout::Stereo, device_channels },
            program_channels: 2,
            current: Block::default(),
            used: 0,
            have: false,
            rms_state: [0.0; METER_CHANNELS],
            rms_coeff: 0.001,
            clock: ClockPoint::still(0.0, 0),
            was_playing: false,
            seek_seen: 0,
            cb_now: 0,
            cb_prev: 0,
            cb_period_ns: 0,
            heard_plan: 0,
            heard_to: f64::NAN,
            clock_epoch: u64::MAX,
            heard_epoch: u64::MAX,
            scratch: Some(Box::new([0.0; CONVERT_SAMPLES])),
            max_pops: ring + 2,
        };
        (cb, prod, shared)
    }

    #[test]
    fn one_callback_pops_a_bounded_number_of_stale_blocks_however_fast_they_come() {
        // A feeder that keeps refilling the ring with blocks of an old generation (as after a
        // seek it has not seen yet) while the callback runs.
        let (mut cb, mut prod, shared) = callback(2, 2);
        shared.accept.store(7, Ordering::Release);
        shared.playing.store(true, Ordering::Release);
        let stop = Arc::new(AtomicBool::new(false));
        let s = stop.clone();
        let pusher = std::thread::spawn(move || {
            let stale = Block { generation: 6, frames: BLOCK_FRAMES, ..Block::default() };
            while !s.load(Ordering::Acquire) {
                let _ = prod.push(stale);
            }
        });
        let mut out = vec![0f32; 512];
        let mut most = 0;
        for _ in 0..2000 {
            let before = shared.stale_dropped.load(Ordering::Relaxed);
            cb.fill(&mut out, Duration::ZERO);
            most = most.max(shared.stale_dropped.load(Ordering::Relaxed) - before);
        }
        stop.store(true, Ordering::Release);
        pusher.join().unwrap();
        assert!(most <= 4, "one callback dropped {most} stale blocks (bound: ring 2 + 2)");
        assert!(out.iter().all(|x| *x == 0.0), "stale audio is never played");
    }

    #[test]
    fn a_seam_less_than_half_a_sample_ahead_still_moves_the_callback_on() {
        // The old mix at a position between samples (after a shuttle at 0.7x), and a new mix
        // whose seam lies 0.3 samples past what was handed out: the callback finishes the fill.
        let (mut cb, mut prod, shared) = callback(8, 2);
        shared.announce(1, 1000.7, 0);
        shared.playing.store(true, Ordering::Release);
        let old = Block { generation: 1, frames: BLOCK_FRAMES, position: 1000.7, ..Block::default() };
        let _ = prod.push(old);
        let mut out = vec![0f32; 200];
        cb.fill(&mut out, Duration::ZERO);
        assert_eq!(cb.heard_to, 1100.7);
        let new = Block { generation: 2, frames: BLOCK_FRAMES, position: 1101.0, ..Block::default() };
        let _ = prod.push(new);
        shared.announce(2, 1101.0, 0);
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut out = vec![0f32; 1024];
            cb.fill(&mut out, Duration::ZERO);
            let _ = done_tx.send(cb.heard_to);
        });
        let heard_to = done_rx.recv_timeout(Duration::from_secs(5)).expect("the callback returned");
        assert!(heard_to > 1101.0, "the new mix played on: {heard_to}");
    }

    #[test]
    fn a_frame_wider_than_the_conversion_buffer_is_silence_not_a_panic() {
        let (mut cb, _prod, _shared) = callback(4, CONVERT_SAMPLES + 1);
        let mut out = vec![1i16; CONVERT_SAMPLES + 1];
        cb.fill_as(&mut out, Duration::ZERO);
        assert!(out.iter().all(|x| *x == 0));
    }
}
