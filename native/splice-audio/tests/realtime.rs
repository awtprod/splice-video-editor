//! The realtime engine on a paced null device: the device callback never allocates, the clock
//! follows what is heard (output latency included), seeks, shuttle and scrub, meters.
//!
//! A counting global allocator counts allocations made on the device thread only (the thread
//! marks itself through `NullDevice::on_thread`).

use std::alloc::{GlobalAlloc, Layout as AllocLayout, System};
use std::cell::Cell;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use splice_audio::Layout;
use splice_audio::plan::{Plan, PlanOptions};
use splice_audio::realtime::{Engine, EngineOptions, Health, NullDevice, NullFormat};
use splice_audio::source::MemoryProvider;

struct Counting;

thread_local! {
    static DEVICE_THREAD: Cell<bool> = const { Cell::new(false) };
}
static DEVICE_ALLOCS: AtomicU64 = AtomicU64::new(0);

fn note() {
    // `try_with`: the thread-local may already be gone while a thread exits.
    if DEVICE_THREAD.try_with(|d| d.get()).unwrap_or(false) {
        DEVICE_ALLOCS.fetch_add(1, Ordering::Relaxed);
    }
}

// SAFETY: forwards every call to `System` unchanged; the counter is an atomic and the flag a
// const-initialized thread-local `Cell`, neither of which allocates.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: AllocLayout) -> *mut u8 {
        note();
        // SAFETY: forwarded unchanged.
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: AllocLayout) {
        // SAFETY: `ptr` came from `System` with `layout`.
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn alloc_zeroed(&self, layout: AllocLayout) -> *mut u8 {
        note();
        // SAFETY: forwarded unchanged.
        unsafe { System.alloc_zeroed(layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: AllocLayout, new_size: usize) -> *mut u8 {
        note();
        // SAFETY: `ptr` came from `System` with `layout`.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static ALLOC: Counting = Counting;

const RATE: u32 = 48000;

/// A project with one 20 s clip of a 1 kHz tone at 0.5 on A1 (and a 5.1 variant's centre).
fn start(layout: Layout, device_channels: usize, period: usize) -> (Engine, Arc<AtomicU64>) {
    start_on(layout, NullDevice::new(RATE, device_channels, period))
}

fn start_on(layout: Layout, device: NullDevice) -> (Engine, Arc<AtomicU64>) {
    start_with(layout, device, |m| Arc::new(m))
}

fn start_with(
    layout: Layout,
    device: NullDevice,
    provider: impl FnOnce(MemoryProvider) -> Arc<dyn splice_audio::source::SourceProvider>,
) -> (Engine, Arc<AtomicU64>) {
    start_with_ring(layout, device, 16, provider)
}

fn start_with_ring(
    layout: Layout,
    mut device: NullDevice,
    ring_blocks: usize,
    provider: impl FnOnce(MemoryProvider) -> Arc<dyn splice_audio::source::SourceProvider>,
) -> (Engine, Arc<AtomicU64>) {
    let project = serde_json::json!({
        "name": "rt", "width": 32, "height": 18, "fps": 25,
        "media": [{"id": "t", "name": "t", "type": "audio", "duration": 30, "src": ""}],
        "clips": [{"id": "c", "type": "audio", "mediaId": "t", "track": -1, "start": 0, "duration": 20, "in": 0}],
        "trackMix": {"-1": {"route": "center"}}
    });
    let options = splice_model::migrate::ImportOptions { validate: false, rate: None };
    let project = splice_model::migrate::import_reference(&project, options).unwrap().project;
    let plan = Arc::new(Plan::new(&project, &PlanOptions::default()).unwrap());
    let mut mem = MemoryProvider::new();
    let n = RATE as usize * 30;
    let tone: Vec<f32> =
        (0..n).map(|i| 0.5 * (2.0 * std::f64::consts::PI * 1000.0 * i as f64 / RATE as f64).sin() as f32).collect();
    mem.insert("t", RATE, 1, tone);
    let calls = Arc::new(AtomicU64::new(0));
    let c = calls.clone();
    device.on_thread = Some(Box::new(move || {
        DEVICE_THREAD.with(|d| d.set(true));
        c.fetch_add(1, Ordering::Relaxed);
    }));
    let engine = Engine::start(plan, provider(mem), Box::new(device), EngineOptions { layout, ring_blocks }).unwrap();
    (engine, calls)
}

/// Opens sources as `inner` does, `delay` milliseconds late (a decoder that is slow to open).
struct Slow {
    inner: MemoryProvider,
    delay: Arc<AtomicU64>,
}

impl splice_audio::source::SourceProvider for Slow {
    fn open(
        &self,
        media: &splice_model::schema::Media,
        stream: Option<usize>,
        rate: u32,
    ) -> Result<Option<Box<dyn splice_audio::source::SourceReader>>, splice_audio::Error> {
        std::thread::sleep(Duration::from_millis(self.delay.load(Ordering::Relaxed)));
        self.inner.open(media, stream, rate)
    }
}

fn plan_with_mix(mix: serde_json::Value) -> Arc<Plan> {
    let project = serde_json::json!({
        "name": "rt", "width": 32, "height": 18, "fps": 25,
        "media": [{"id": "t", "name": "t", "type": "audio", "duration": 30, "src": ""}],
        "clips": [{"id": "c", "type": "audio", "mediaId": "t", "track": -1, "start": 0, "duration": 20, "in": 0}],
        "trackMix": {"-1": mix}
    });
    let options = splice_model::migrate::ImportOptions { validate: false, rate: None };
    let project = splice_model::migrate::import_reference(&project, options).unwrap().project;
    Arc::new(Plan::new(&project, &PlanOptions::default()).unwrap())
}

fn wait(ms: u64) {
    std::thread::sleep(Duration::from_millis(ms));
}

#[test]
fn plays_without_allocating_on_the_device_thread_or_underrunning() {
    let (engine, started) = start(Layout::Stereo, 2, 256);
    engine.play();
    let t0 = Instant::now();
    wait(1500);
    let stats = engine.stats();
    let clock = engine.clock_seconds();
    let elapsed = t0.elapsed().as_secs_f64();
    let allocs = DEVICE_ALLOCS.load(Ordering::Relaxed);
    let meters = engine.meters();
    println!(
        "stats {stats:?} clock {clock:.3}s after {elapsed:.3}s, device-thread allocations {allocs}, meters {meters:?}"
    );
    assert_eq!(started.load(Ordering::Relaxed), 1, "the device thread ran");
    assert!(stats.callbacks > 200, "{stats:?}");
    assert_eq!(allocs, 0, "the device callback allocated");
    // The first callbacks may run before the feeder has its first block; none after.
    assert!(stats.underruns <= 5, "underruns: {stats:?}");
    // The clock follows the wall clock (it starts when the first block is heard).
    assert!((clock - elapsed).abs() < 0.1, "clock {clock} vs {elapsed}");
    // A centred mono tone at 0.5 is 0.354 a side; RMS of that sine 0.25.
    let (peak, rms) = meters[0];
    assert!((peak - 0.3536).abs() < 0.01 && (rms - 0.25).abs() < 0.01, "{meters:?}");
    // The track meter (A1, key -1) carries the same level, from the blocks played (published
    // by the callback, which still did not allocate).
    let tracks = engine.track_meters();
    assert_eq!(tracks.len(), 1, "{tracks:?}");
    assert_eq!(tracks[0].0, -1);
    assert!((tracks[0].1 - 0.3536).abs() < 0.01, "{tracks:?}");
    // Read once: a pause leaves nothing new to show.
    engine.pause();
    wait(100);
    let _ = engine.track_meters();
    wait(100);
    assert!(engine.track_meters()[0].1 == 0.0, "no blocks played while paused");
    assert_eq!(DEVICE_ALLOCS.load(Ordering::Relaxed), 0, "the device callback allocated");
}

#[test]
fn seek_pause_shuttle_and_scrub_move_the_clock() {
    let (engine, _) = start(Layout::Stereo, 2, 256);
    engine.seek(RATE as i64 * 10);
    engine.play();
    wait(500);
    let c = engine.clock_seconds();
    assert!((c - 10.5).abs() < 0.15, "after seek to 10 s and 0.5 s of play: {c}");
    engine.pause();
    wait(200);
    let paused = engine.clock_seconds();
    wait(300);
    assert!((engine.clock_seconds() - paused).abs() < 0.005, "the clock holds while paused");
    engine.set_rate(-2.0);
    wait(500);
    let back = engine.clock_seconds();
    assert!((back - (paused - 1.0)).abs() < 0.15, "2× reverse for 0.5 s from {paused}: {back}");
    engine.set_rate(4.0);
    wait(500);
    let fwd = engine.clock_seconds();
    assert!((fwd - (back + 2.0)).abs() < 0.2, "4× forward for 0.5 s from {back}: {fwd}");
    engine.scrub(RATE as i64 * 5);
    wait(200);
    let s = engine.clock_seconds();
    assert!((5.0..5.1).contains(&s), "a scrub plays a short grain at 5 s and stops: {s}");
    assert_eq!(DEVICE_ALLOCS.load(Ordering::Relaxed), 0, "the device callback allocated");
    println!("{:?}", engine.stats());
}

#[test]
fn surround_program_on_a_six_channel_device_and_folded_on_a_stereo_one() {
    let (engine, _) = start(Layout::Surround51, 6, 512);
    engine.play();
    wait(600);
    let m = engine.meters();
    // Routed to the centre: 0.7071 × (0.354 + 0.354) = 0.5 in C, nothing elsewhere.
    assert!((m[2].0 - 0.5).abs() < 0.01 && m[0].0 < 1e-4 && m[4].0 < 1e-4, "{m:?}");
    drop(engine);
    let (engine, _) = start(Layout::Surround51, 2, 512);
    engine.play();
    wait(600);
    let m = engine.meters();
    // Folded: L = 0.7071 × C.
    assert!((m[0].0 - 0.3536).abs() < 0.01 && (m[1].0 - 0.3536).abs() < 0.01, "{m:?}");
}

#[test]
fn a_sixteen_bit_six_channel_device_with_large_requests_does_not_allocate() {
    let mut device = NullDevice::new(RATE, 6, 4096);
    device.format = NullFormat::I16;
    let (engine, started) = start_on(Layout::Surround51, device);
    engine.play();
    wait(1200);
    let stats = engine.stats();
    assert_eq!(started.load(Ordering::Relaxed), 1);
    assert!(stats.callbacks > 10, "{stats:?}");
    assert_eq!(DEVICE_ALLOCS.load(Ordering::Relaxed), 0, "the device callback allocated: {stats:?}");
    let m = engine.meters();
    // The centre-routed tone, through 16-bit conversion.
    assert!((m[2].0 - 0.5).abs() < 0.01, "{m:?}");
    let mut device = NullDevice::new(RATE, 2, 3000);
    device.format = NullFormat::U16;
    let (engine, _) = start_on(Layout::Stereo, device);
    engine.play();
    wait(500);
    assert_eq!(DEVICE_ALLOCS.load(Ordering::Relaxed), 0, "the device callback allocated (u16)");
}

#[test]
fn pause_holds_the_position_heard_at_that_moment() {
    // 120 ms of output latency: the block being handed over is 120 ms ahead of what is heard.
    let mut device = NullDevice::new(RATE, 2, 256);
    device.latency = Duration::from_millis(120);
    let (engine, _) = start_on(Layout::Stereo, device);
    engine.seek(RATE as i64 * 10);
    engine.play();
    wait(600);
    let before = engine.clock_seconds();
    engine.pause();
    wait(100);
    let held = engine.clock_seconds();
    wait(200);
    let later = engine.clock_seconds();
    assert!((held - before).abs() < 0.03, "paused at {before:.3}, clock shows {held:.3}");
    assert_eq!(held, later, "the clock holds while paused");
    // Playing again continues from there.
    engine.play();
    wait(400);
    let resumed = engine.clock_seconds();
    assert!((resumed - (held + 0.4 - 0.12)).abs() < 0.08, "resumed from {held:.3}: {resumed:.3}");
}

#[test]
fn a_stalled_or_lost_device_stops_the_clock_and_is_reported() {
    let device = NullDevice::new(RATE, 2, 256);
    let control = device.control();
    let (engine, _) = start_on(Layout::Stereo, device);
    engine.play();
    wait(400);
    assert_eq!(engine.health(), Health::Ok);
    control.stall(true);
    wait(50);
    let at_stall = engine.clock_seconds();
    wait(500);
    let after = engine.clock_seconds();
    // At most the audio already handed over (one period plus the 10 ms latency) is heard.
    assert!(after - at_stall < 0.03, "the clock ran on {:.3} s with no callbacks", after - at_stall);
    assert_eq!(engine.health(), Health::Stalled);
    control.stall(false);
    wait(100);
    assert_eq!(engine.health(), Health::Ok);
    control.lose();
    wait(100);
    assert_eq!(engine.health(), Health::DeviceLost);
}

#[test]
fn a_feeder_failure_is_reported_not_swallowed() {
    let (engine, _) = start(Layout::Stereo, 2, 256);
    engine.seek(i64::MAX - 100);
    engine.play();
    wait(300);
    let e = engine.error().expect("the feeder reports why it stopped");
    assert!(e.contains("out of range"), "{e}");
    assert!(engine.clock_seconds().is_finite());
}

#[test]
fn a_device_wider_than_the_engine_drives_is_refused_at_start() {
    let mut device = NullDevice::new(RATE, 4097, 1);
    device.format = NullFormat::I16;
    let project = serde_json::json!({"name": "rt", "width": 32, "height": 18, "fps": 25, "media": [], "clips": []});
    let options = splice_model::migrate::ImportOptions { validate: false, rate: None };
    let project = splice_model::migrate::import_reference(&project, options).unwrap().project;
    let plan = Arc::new(Plan::new(&project, &PlanOptions::default()).unwrap());
    let err = Engine::start(plan, Arc::new(MemoryProvider::new()), Box::new(device), EngineOptions::default())
        .err()
        .expect("refused");
    assert!(err.to_string().contains("4097 channels"), "{err}");
    // The widest it drives plays, converted to 16 bits, without allocating.
    let mut device = NullDevice::new(RATE, 64, 512);
    device.format = NullFormat::I16;
    let (engine, _) = start_on(Layout::Stereo, device);
    engine.play();
    wait(300);
    assert!(engine.stats().callbacks > 5);
    assert_eq!(DEVICE_ALLOCS.load(Ordering::Relaxed), 0);
    assert!((engine.meters()[0].0 - 0.3536).abs() < 0.01);
}

#[test]
fn a_mix_change_while_playing_is_heard_within_a_few_periods_without_a_gap() {
    // The application's ring (32 blocks) on a device asking every 512 frames (10.7 ms, what a
    // shared CI runner's audio thread manages), and sources that take 20 ms to open: a switch
    // that opened them on the feeder after the handover (not gapless) leaves the device without
    // sound; the builder opens them while the old mix plays on.
    let delay = Arc::new(AtomicU64::new(0));
    let d = delay.clone();
    let (engine, _) = start_with_ring(Layout::Stereo, NullDevice::new(RATE, 2, 512), 32, move |m| {
        Arc::new(Slow { inner: m, delay: d })
    });
    engine.play();
    wait(600);
    delay.store(20, Ordering::Relaxed);
    let before = engine.stats();
    let clock_before = engine.clock_seconds();
    // A1 at half level: a new plan whose clip opens its source again.
    let half = plan_with_mix(serde_json::json!({"route": "center", "gain": 50}));
    let asked = Instant::now();
    engine.set_plan(half);
    // Measured where it happens: from the handover (`set_plan`) to the device callback taking
    // the first block of the new mix, with the underruns in between (any elsewhere in the run
    // are the host's, not the switch's; a test thread polling under load would see late).
    let mut clock_min = f64::MAX;
    let mut switch = None;
    while asked.elapsed() < Duration::from_millis(400) && switch.is_none() {
        clock_min = clock_min.min(engine.clock_seconds());
        switch = engine.last_switch();
        std::thread::sleep(Duration::from_millis(1));
    }
    let t = Instant::now();
    while t.elapsed() < Duration::from_millis(100) {
        clock_min = clock_min.min(engine.clock_seconds());
        std::thread::sleep(Duration::from_millis(1));
    }
    let after = engine.stats();
    let switch = switch.expect("the change was heard");
    println!(
        "heard after {:?}; underruns in the switch window {}; switch underruns {} -> {}; switches {} -> {}; \
         underruns in the run {} -> {}; clock {clock_before:.3} min after {clock_min:.3}; \
         build {} us, lead {} us, late {}, queued at the swap {}",
        switch.heard_after,
        switch.underruns,
        before.switch_underruns,
        after.switch_underruns,
        before.switches,
        after.switches,
        before.underruns,
        after.underruns,
        after.last_build_us,
        after.switch_lead_us,
        after.late_switches - before.late_switches,
        after.queued_at_switch
    );
    assert_eq!(switch.plan, 1);
    assert!(switch.heard_after < Duration::from_millis(50), "the mix change took {:?} to be heard", switch.heard_after);
    assert_eq!(switch.underruns, 0, "the switch left the device without sound (between the handover and the new mix)");
    // The engine's own account: one switch, and the device fed across it.
    assert_eq!(after.switches - before.switches, 1, "one mix change heard");
    assert_eq!(after.switch_underruns, before.switch_underruns, "the device ran dry while the mix changed");
    assert!(clock_min >= clock_before - 0.005, "the clock went back at the switch: {clock_before} -> {clock_min}");
    // And it is the new mix: A1 at half level (0.354 / 2 a side).
    wait(100);
    let _ = engine.meters();
    wait(100);
    let (peak, _) = engine.meters()[0];
    assert!((peak - 0.1768).abs() < 0.01, "A1 at half level: peak {peak}");
}

#[test]
fn mix_changes_in_quick_succession_with_slow_sources_never_starve_the_device_or_go_back() {
    // Mute, then unmute a moment later (a click on M, then on S): the second mix is built after
    // the first, each opening its sources slowly, so it is ready later than planned.
    let delay = Arc::new(AtomicU64::new(0));
    let d = delay.clone();
    let (engine, _) =
        start_with(Layout::Stereo, NullDevice::new(RATE, 2, 256), move |m| Arc::new(Slow { inner: m, delay: d }));
    engine.play();
    wait(600);
    delay.store(90, Ordering::Relaxed);
    let before = engine.stats().underruns;
    let clock_before = engine.clock_seconds();
    engine.set_plan(plan_with_mix(serde_json::json!({"route": "center", "mute": true})));
    wait(20);
    engine.set_plan(plan_with_mix(serde_json::json!({"route": "center", "gain": 50})));
    let t0 = Instant::now();
    let mut last = clock_before;
    let mut back = 0.0f64;
    while t0.elapsed() < Duration::from_millis(700) {
        let c = engine.clock_seconds();
        back = back.max(last - c);
        last = last.max(c);
        std::thread::sleep(Duration::from_millis(1));
    }
    let after = engine.stats().underruns;
    let (asked, heard) = engine.plan_generations();
    println!("underruns {before} -> {after}; clock went back {back:.4}s; plans asked {asked} heard {heard}");
    assert_eq!(asked, heard, "the last mix is heard");
    assert!(after <= before, "the changes left the device without sound ({before} -> {after} underruns)");
    assert!(back < 0.005, "the clock went back {back:.4} s at a switch");
    // The last mix: A1 at half level (0.354 / 2 a side).
    let _ = engine.meters();
    wait(100);
    let (peak, _) = engine.meters()[0];
    assert!((peak - 0.1768).abs() < 0.01, "peak {peak}");
}

/// Readers opened while `hold_new` is set wait in `read` while `held` is set: the old mix's
/// sources can hold the feeder (as a loaded host's scheduler does) while the builder makes the
/// new mix from readers that do not wait (and take 60 ms to open).
struct Held {
    inner: MemoryProvider,
    hold_new: Arc<std::sync::atomic::AtomicBool>,
    held: Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
}

struct HeldReader {
    inner: Box<dyn splice_audio::source::SourceReader>,
    held: Option<Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>>,
}

impl splice_audio::source::SourceReader for HeldReader {
    fn channels(&self) -> usize {
        self.inner.channels()
    }
    fn seek(&mut self, sample: i64) -> Result<(), splice_audio::Error> {
        self.inner.seek(sample)
    }
    fn position(&self) -> i64 {
        self.inner.position()
    }
    fn read(&mut self, out: &mut [f32]) -> Result<(), splice_audio::Error> {
        if let Some(h) = &self.held {
            let (m, c) = &**h;
            let mut g = m.lock().unwrap();
            while *g {
                g = c.wait(g).unwrap();
            }
        }
        self.inner.read(out)
    }
    fn layout(&self) -> splice_audio::layout::SourceLayout {
        self.inner.layout()
    }
}

impl splice_audio::source::SourceProvider for Held {
    fn open(
        &self,
        media: &splice_model::schema::Media,
        stream: Option<usize>,
        rate: u32,
    ) -> Result<Option<Box<dyn splice_audio::source::SourceReader>>, splice_audio::Error> {
        let hold = self.hold_new.load(Ordering::Acquire);
        if !hold {
            // The new mix's sources open in 60 ms: the build is still running when the feeder,
            // which renders again once the queue is below 24 blocks (43 ms), is held.
            std::thread::sleep(Duration::from_millis(60));
        }
        let held = hold.then(|| self.held.clone());
        Ok(self
            .inner
            .open(media, stream, rate)?
            .map(|inner| Box::new(HeldReader { inner, held }) as Box<dyn splice_audio::source::SourceReader>))
    }
}

#[test]
fn a_mix_built_late_catches_up_off_the_feeder_without_a_gap() {
    // The feeder is held inside the old mix for 90 ms just after a new mix is asked for (a loaded
    // host's scheduler does this), so when it takes the new mix its first blocks lie in the
    // past. It goes back to the builder to render on; the feeder only ever plays the old mix
    // meanwhile. (When the feeder rendered the late mix on itself, a loaded host's device ran
    // dry: splice-app's fader drag test.)
    let hold_new = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let held = Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
    let (h1, h2) = (hold_new.clone(), held.clone());
    let (engine, _) = start_with_ring(Layout::Stereo, NullDevice::new(RATE, 2, 512), 32, move |m| {
        Arc::new(Held { inner: m, hold_new: h1, held: h2 })
    });
    engine.play();
    wait(600);
    let before = engine.stats();
    // The new mix's readers do not wait; the old mix's are held for 70 ms.
    hold_new.store(false, Ordering::Release);
    engine.set_plan(plan_with_mix(serde_json::json!({"route": "center", "gain": 50})));
    // Once the feeder has handed the new mix to the builder, it is held at its next render.
    wait(5);
    *held.0.lock().unwrap() = true;
    wait(90);
    *held.0.lock().unwrap() = false;
    held.1.notify_all();
    let t = Instant::now();
    let mut switch = None;
    while t.elapsed() < Duration::from_secs(2) && switch.is_none() {
        switch = engine.last_switch();
        std::thread::sleep(Duration::from_millis(2));
    }
    wait(100);
    let after = engine.stats();
    let switch = switch.expect("the late mix was heard");
    println!(
        "{switch:?}; late switches {}; feeder catch-up blocks {}; switch underruns {}",
        after.late_switches - before.late_switches,
        after.feeder_catch_up - before.feeder_catch_up,
        after.switch_underruns - before.switch_underruns
    );
    assert!(after.late_switches > before.late_switches, "the mix was taken late (the case under test)");
    assert_eq!(after.feeder_catch_up, before.feeder_catch_up, "the feeder did the late mix's catching up");
    assert_eq!(switch.underruns, 0, "the late switch left the device without sound");
    assert_eq!(after.switch_underruns, before.switch_underruns);
    // And it is the new mix: A1 at half level.
    let _ = engine.meters();
    wait(100);
    let (peak, _) = engine.meters()[0];
    assert!((peak - 0.1768).abs() < 0.01, "A1 at half level: peak {peak}");
}

/// A device that records channel 0 of everything the callback hands out, paced like a device
/// asking for `period` frames at a time and reporting `latency` until they are heard.
struct Capture {
    out: Arc<std::sync::Mutex<Vec<f32>>>,
    stop: Arc<std::sync::atomic::AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
    period: usize,
    latency: Duration,
}

impl Capture {
    fn new(period: usize, latency_ms: u64) -> (Capture, Arc<std::sync::Mutex<Vec<f32>>>) {
        let out = Arc::new(std::sync::Mutex::new(Vec::with_capacity(RATE as usize * 4)));
        let device = Capture {
            out: out.clone(),
            stop: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            thread: None,
            period,
            latency: Duration::from_millis(latency_ms),
        };
        (device, out)
    }
}

impl splice_audio::realtime::Device for Capture {
    fn name(&self) -> String {
        "capture".into()
    }
    fn rate(&self) -> u32 {
        RATE
    }
    fn channels(&self) -> usize {
        2
    }
    fn start(&mut self, mut cb: splice_audio::realtime::Callback) -> Result<(), splice_audio::Error> {
        let (out, stop, period, latency) = (self.out.clone(), self.stop.clone(), self.period, self.latency);
        self.thread = Some(std::thread::spawn(move || {
            let mut buf = vec![0f32; period * 2];
            let start = Instant::now();
            let mut n = 0u64;
            while !stop.load(Ordering::Acquire) {
                cb.fill(&mut buf, latency);
                out.lock().unwrap().extend(buf.chunks(2).map(|f| f[0]));
                n += 1;
                let due = start + Duration::from_secs_f64(n as f64 * period as f64 / RATE as f64);
                if let Some(w) = due.checked_duration_since(Instant::now()) {
                    std::thread::sleep(w);
                }
            }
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

/// One mix change (A1 to half level) while noise plays on a capture device: what was handed
/// out from the moment of the change, and the engine's account before and after.
struct Switched {
    out: Vec<f32>,
    before: splice_audio::realtime::Stats,
    after: splice_audio::realtime::Stats,
    switch: Option<splice_audio::realtime::SwitchReport>,
}

fn switch_on_capture(
    ring: usize,
    period: usize,
    latency_ms: u64,
    provider: Arc<dyn splice_audio::source::SourceProvider>,
    before_change: impl FnOnce(&Engine),
    settle_ms: u64,
) -> Switched {
    let (device, out) = Capture::new(period, latency_ms);
    let engine = Engine::start(
        plan_with_mix(serde_json::json!({"route": "center"})),
        provider,
        Box::new(device),
        EngineOptions { layout: Layout::Stereo, ring_blocks: ring },
    )
    .unwrap();
    engine.play();
    wait(500);
    before_change(&engine);
    let before = engine.stats();
    let from = out.lock().unwrap().len();
    engine.set_plan(plan_with_mix(serde_json::json!({"route": "center", "gain": 50})));
    wait(settle_ms);
    let after = engine.stats();
    let switch = engine.last_switch();
    drop(engine);
    let out = out.lock().unwrap()[from..].to_vec();
    Switched { out, before, after, switch }
}

/// White noise (every sample tells where it is in the timeline).
fn noise() -> MemoryProvider {
    let mut x = 0x2545_f491_4f6c_dd1du64;
    let data: Vec<f32> = (0..RATE as usize * 30)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            ((x >> 40) as f32 / (1u64 << 24) as f32) - 0.5
        })
        .collect();
    let mut m = MemoryProvider::new();
    m.insert("t", RATE, 1, data);
    m
}

/// A plan's first seconds rendered offline (channel 0).
fn offline(plan: Arc<Plan>, seconds: usize) -> Vec<f32> {
    let mut m = splice_audio::mixer::Mixer::new(plan, Arc::new(noise()), splice_audio::mixer::MixerOptions::default());
    let n = RATE as usize * seconds;
    let mut d = vec![vec![0f32; n]; 2];
    m.render(0, &mut d, n).unwrap();
    d.swap_remove(0)
}

/// Where the capture sits against the old and new mixes: the timeline offset of its first
/// sample, and the index the new mix starts at. Panics unless every sample is the old mix then
/// the new one at that one offset (no skip, no repeat, no silence), up to 100 ms after the switch
/// (gaps later, like any before the capture starts, are a loaded host's, not the switch's).
fn continuity(out: &[f32], old: &[f32], new: &[f32]) -> (i64, usize) {
    let first = out.iter().position(|&x| x != 0.0).expect("sound");
    let out = &out[first..];
    let same = |a: f32, b: f32| (a - b).abs() < 2e-7;
    // The offset: the old mix's sample matching the capture's first 64.
    let d = (0..old.len() - 64)
        .find(|&p| (0..64).all(|k| same(out[k], old[p + k])))
        .expect("the capture starts in the old mix") as i64;
    let mut switched = None;
    let end = out.len().min(new.len() - d as usize) - 1;
    for (i, &x) in out[..end].iter().enumerate() {
        let p = (i as i64 + d) as usize;
        if switched.is_some_and(|s| i > s + RATE as usize / 10) {
            break;
        }
        match switched {
            None if same(x, old[p]) => {}
            None if same(x, new[p]) => switched = Some(i),
            None => panic!("sample {i} (timeline {p}) is neither mix there: a skip, a repeat or a gap"),
            Some(_) if same(x, new[p]) => {}
            Some(s) => panic!("sample {i} (timeline {p}, {} after the switch at {s}) is not the new mix there", i - s),
        }
    }
    (d, switched.expect("the new mix was heard"))
}

#[test]
fn mix_changes_are_sample_continuous_on_time_and_after_late_builds() {
    // The new mix joins the old exactly: on time (entered at the seam inside the queue) and
    // after 1 to 4 late builds (each sent back to render on, then joined after the queued old
    // mix or at a seam inside it).
    let old = offline(plan_with_mix(serde_json::json!({"route": "center"})), 6);
    let new = offline(plan_with_mix(serde_json::json!({"route": "center", "gain": 50})), 6);
    // The application's 32-block ring and the command's 12 (late mixes enter at a seam inside
    // the queue), and a 6-block one (the queue is shallow, so a late mix starts after it and joins
    // at its end).
    let cases = [(32, 0), (32, 1), (32, 2), (32, 3), (32, 4), (12, 1), (12, 3), (6, 1), (6, 2), (6, 3)];
    for (ring, late) in cases {
        // Each hold outlasts the margin the late mix was given (4, 8, 16, 24 blocks).
        let run = switch_on_capture(
            ring,
            512,
            10,
            Arc::new(noise()),
            |e| e.hold_pickups(late, Duration::from_millis(160)),
            400 + 200 * late,
        );
        let (before, after) = (run.before, run.after);
        let (offset, at) = continuity(&run.out, &old, &new);
        println!(
            "ring {ring}, late {late}: {:?}; offset {offset}; switched at capture sample {at}; late switches {}; joins {}; feeder catch-up {}; underruns {} -> {}",
            run.switch,
            after.late_switches - before.late_switches,
            after.joins - before.joins,
            after.feeder_catch_up - before.feeder_catch_up,
            before.underruns,
            after.underruns
        );
        assert_eq!(after.late_switches - before.late_switches, late, "late builds");
        assert_eq!(after.feeder_catch_up, before.feeder_catch_up);
        assert_eq!(after.switch_underruns, before.switch_underruns, "late {late}: the device ran dry at the switch");
        assert!(run.switch.is_some(), "late {late}: the new mix was heard");
        if ring == 6 {
            assert_eq!(after.joins - before.joins, 1, "ring 6, late {late}: joined after the queue");
        }
    }
}

#[test]
fn mix_changes_are_sample_continuous_at_every_output_latency_and_period() {
    // What a device reports and asks for varies (a USB interface at 1024 frames, Bluetooth at
    // 80 ms): the new mix's first blocks must be in the ring before the device reaches its seam,
    // whatever was already handed to the device but not yet heard.
    let old = offline(plan_with_mix(serde_json::json!({"route": "center"})), 6);
    let new = offline(plan_with_mix(serde_json::json!({"route": "center", "gain": 50})), 6);
    let mut failures = Vec::new();
    for period in [256, 512, 1024] {
        for latency in [0, 10, 20, 40, 80] {
            let run = switch_on_capture(32, period, latency, Arc::new(noise()), |_| {}, 400);
            let ran_dry = run.after.switch_underruns - run.before.switch_underruns;
            let joined = std::panic::catch_unwind(|| continuity(&run.out, &old, &new));
            println!(
                "period {period}, latency {latency} ms: {:?}; switch underruns {ran_dry}; {}",
                run.switch,
                match &joined {
                    Ok((offset, at)) => format!("continuous (offset {offset}, switched at {at})"),
                    Err(_) => "NOT continuous".into(),
                }
            );
            if joined.is_err() || ran_dry > 0 || run.switch.is_none() {
                failures.push((period, latency));
            }
        }
    }
    assert!(failures.is_empty(), "mix changes with a skip, a gap or never heard at (period, latency ms): {failures:?}");
}

/// Noise whose sources take `delay` ms to open once set.
fn slow_noise(delay: &Arc<AtomicU64>) -> Arc<dyn splice_audio::source::SourceProvider> {
    Arc::new(Slow { inner: noise(), delay: delay.clone() })
}

#[test]
fn a_small_ring_keeps_playing_through_a_mix_change() {
    // Rings of 2 to 8 blocks (`EngineOptions` takes any size): the new mix is heard and the
    // device keeps sounding, also when its source takes 30 ms to open.
    let mut failures = Vec::new();
    for ring in [2, 3, 4, 6, 8] {
        for period in [256, 512] {
            if period / 256 > ring {
                continue;
            }
            let delay = Arc::new(AtomicU64::new(0));
            let d = delay.clone();
            let run =
                switch_on_capture(ring, period, 10, slow_noise(&delay), move |_| d.store(30, Ordering::Relaxed), 1500);
            // The last 300 ms handed out: noise is never exactly 0, silence is.
            let tail = &run.out[run.out.len().saturating_sub(RATE as usize * 3 / 10)..];
            let sounding = tail.iter().filter(|x| **x != 0.0).count() as f64 / tail.len().max(1) as f64;
            println!("ring {ring}, period {period}: {:?}; sounding at the end {:.0}%", run.switch, sounding * 100.0);
            if run.switch.is_none() || sounding < 0.5 {
                failures.push((ring, period));
            }
        }
    }
    assert!(failures.is_empty(), "silent or never switched at (ring, period): {failures:?}");
}

#[test]
fn a_mix_change_after_shuttling_at_any_rate_keeps_the_device_running() {
    // A seek, a shuttle at a rate that leaves the position between samples, play, then a mix
    // change: the device keeps being fed and the change is heard. (The callback once spun
    // forever when the seam lay less than half a sample ahead.)
    for rate in [0.7, 0.3, 1.3, 2.5, -0.7] {
        for change_while_shuttling in [false, true] {
            let (engine, _) = start_with_ring(Layout::Stereo, NullDevice::new(RATE, 2, 512), 32, |m| Arc::new(m));
            engine.seek(RATE as i64);
            engine.set_rate(rate);
            wait(210);
            if change_while_shuttling {
                engine.set_plan(plan_with_mix(serde_json::json!({"route": "center", "gain": 50})));
                wait(20);
            }
            engine.play();
            wait(30);
            engine.set_plan(plan_with_mix(serde_json::json!({"route": "center", "gain": 40})));
            let t = Instant::now();
            let mut heard = false;
            let mut progress = true;
            while t.elapsed() < Duration::from_secs(1) {
                let n0 = engine.stats().callbacks;
                wait(100);
                if engine.stats().callbacks == n0 {
                    progress = false;
                    break;
                }
                let (asked, now) = engine.plan_generations();
                heard |= asked == now;
            }
            if !progress {
                // The device thread is stuck inside a callback: dropping the engine would wait
                // for it forever.
                std::mem::forget(engine);
                panic!(
                    "rate {rate} (changed while shuttling: {change_while_shuttling}): the device callback stopped returning"
                );
            }
            assert!(heard, "rate {rate}: the mix change was heard");
            assert_eq!(engine.stats().fill_bound_hits, 0, "rate {rate}: a callback stopped at its loop bound");
        }
    }
}
