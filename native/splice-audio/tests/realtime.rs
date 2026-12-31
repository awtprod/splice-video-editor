//! The realtime engine on a paced null device, both on a stepped clock (`splice_audio::clock`), so
//! that a busy machine makes nothing late and what is late is the engine's doing: the device callback never allocates, the clock
//! follows what is heard (output latency included), seeks, shuttle and scrub, meters.
//!
//! A counting global allocator counts allocations made on the device thread only (the thread
//! marks itself through `NullDevice::on_thread`).

use std::alloc::{GlobalAlloc, Layout as AllocLayout, System};
use std::cell::{Cell, RefCell};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use splice_audio::Layout;
use splice_audio::clock::Clock;
use splice_audio::plan::{Plan, PlanOptions};
use splice_audio::realtime::{BLOCK_FRAMES, Engine, EngineOptions, Health, NullDevice, NullFormat};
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
    start_on(layout, null_device(device_channels, period))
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
    let engine =
        Engine::start(plan, provider(mem), Box::new(device), EngineOptions { layout, ring_blocks, fit_period: true })
            .unwrap();
    system_timing(&engine);
    (engine, calls)
}

/// Opens sources as `inner` does, `delay` milliseconds late (a decoder that is slow to open).
struct Slow {
    clock: Clock,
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
        self.clock.sleep(Duration::from_millis(self.delay.load(Ordering::Relaxed)));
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

/// The scheduler granularity of the feeder's timed waits, as on Windows (about 15.6 ms), when
/// `SPLICE_TEST_WAIT_GRAIN_US` asks for it: every test can then be run under Windows timing.
fn system_timing(engine: &Engine) {
    if let Some(us) = std::env::var("SPLICE_TEST_WAIT_GRAIN_US").ok().and_then(|v| v.parse().ok()) {
        engine.set_wait_grain(Duration::from_micros(us));
    }
}

thread_local! {
    /// The clock of the test on this thread and of every engine it starts.
    static CLOCK: RefCell<Clock> = RefCell::new(Clock::stepped());
}

fn clock() -> Clock {
    CLOCK.with_borrow(|c| c.clone())
}

fn now() -> Duration {
    clock().now()
}

fn wait(ms: u64) {
    clock().sleep(Duration::from_millis(ms));
}

/// A paced null device on the test's clock.
fn null_device(channels: usize, period: usize) -> NullDevice {
    let mut d = NullDevice::new(RATE, channels, period);
    d.clock = clock();
    d
}

#[test]
fn plays_without_allocating_on_the_device_thread_or_underrunning() {
    let (engine, started) = start(Layout::Stereo, 2, 256);
    engine.play();
    let t0 = now();
    wait(1500);
    let stats = engine.stats();
    let clock = engine.clock_seconds();
    let elapsed = (now() - t0).as_secs_f64();
    let allocs = DEVICE_ALLOCS.load(Ordering::Relaxed);
    let meters = engine.meters();
    println!(
        "stats {stats:?} clock {clock:.3}s after {elapsed:.3}s, device-thread allocations {allocs}, meters {meters:?}"
    );
    assert_eq!(started.load(Ordering::Relaxed), 1, "the device thread ran");
    assert!(stats.callbacks > 200, "{stats:?}");
    assert_eq!(allocs, 0, "the device callback allocated");
    assert_eq!(stats.underruns, 0, "{stats:?}");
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
fn what_was_played_is_handed_out_once_for_the_loudness_meter() {
    let (engine, _) = start(Layout::Stereo, 2, 256);
    let mut heard = Vec::new();
    engine.play();
    for _ in 0..5 {
        wait(100);
        assert_eq!(engine.take_played(&mut heard), 0, "nothing lost");
    }
    engine.pause();
    wait(100);
    engine.take_played(&mut heard);
    // The tone of the clip, from its first sample, on both sides at the centre's level.
    let frames = heard.len() / 2;
    assert!((14_400..38_400).contains(&frames), "{frames} frames of about 24000");
    for (i, f) in heard.as_chunks::<2>().0.iter().enumerate().take(12_000) {
        let want = 0.5 * std::f64::consts::FRAC_1_SQRT_2 * (std::f64::consts::TAU * 1000.0 * i as f64 / 48000.0).sin();
        assert!((f64::from(f[0]) - want).abs() < 1e-3 && f[0] == f[1], "frame {i}: {f:?}, not {want}");
    }
    // Paused: nothing more. A shuttle's sound is not the program's.
    let before = heard.len();
    wait(100);
    engine.take_played(&mut heard);
    assert_eq!(heard.len(), before);
    engine.set_rate(4.0);
    wait(300);
    engine.take_played(&mut heard);
    assert_eq!(heard.len(), before, "a shuttle is not measured");
    assert_eq!(DEVICE_ALLOCS.load(Ordering::Relaxed), 0, "the device callback allocated");
}

#[test]
fn what_was_played_says_where_it_does_not_follow_on() {
    use splice_audio::realtime::Start;
    let (engine, _) = start(Layout::Stereo, 2, 256);
    let mut heard = Vec::new();
    engine.play();
    wait(200);
    // From the sequence's start, and then on without a jump.
    assert_eq!(engine.take_heard(&mut heard), (0, vec![Start { frame: 0, sequence_start: true }]));
    wait(200);
    assert_eq!(engine.take_heard(&mut heard), (0, vec![]));
    // Moved while it plays: the jump is where the samples say it is.
    let mut around = Vec::new();
    wait(100);
    engine.seek(RATE as i64 * 10 + 12);
    wait(300);
    let (_, starts) = engine.take_heard(&mut around);
    let [Start { frame, sequence_start: false }] = starts[..] else { panic!("one jump: {starts:?}") };
    // (12 samples of a 1 kHz tone at 48 kHz: a quarter of a wave, so it starts at the crest.)
    let crest = 0.5 * std::f32::consts::FRAC_1_SQRT_2;
    assert!(frame > 0 && (around[frame * 2] - crest).abs() < 1e-2, "{} at frame {frame}", around[frame * 2]);
    // Stopped and started in the same place it follows on; from elsewhere it does not.
    engine.pause();
    wait(100);
    engine.take_heard(&mut heard);
    engine.seek(RATE as i64 * 5);
    engine.play();
    wait(200);
    heard.clear();
    assert_eq!(engine.take_heard(&mut heard), (0, vec![Start { frame: 0, sequence_start: false }]));
    // Unread for longer than the ring holds: what is lost is a jump too.
    wait(5600);
    heard.clear();
    let (lost, starts) = engine.take_heard(&mut heard);
    assert!(lost > 0 && starts.is_empty(), "{lost} {starts:?}");
    wait(100);
    let (_, starts) = engine.take_heard(&mut heard);
    assert_eq!(starts, [Start { frame: 0, sequence_start: false }]);
    assert_eq!(DEVICE_ALLOCS.load(Ordering::Relaxed), 0, "the device callback allocated");
}

#[test]
fn what_was_played_is_whole_across_the_end_of_the_taps_ring() {
    let (engine, _) = start(Layout::Stereo, 2, 256);
    let mut heard = Vec::new();
    engine.play();
    // The ring holds 5 s: the second reading runs over its end and on from its start.
    for ms in [3500, 2200] {
        wait(ms);
        assert_eq!(engine.take_played(&mut heard), 0, "nothing lost");
    }
    engine.pause();
    wait(100);
    engine.take_played(&mut heard);
    let frames = heard.len() / 2;
    assert!(frames as f64 > splice_audio::realtime::TAP_SECONDS * 48000.0 + 12_000.0, "{frames} frames");
    let played = engine.clock_seconds();
    assert!((frames as f64 / 48000.0 - played).abs() < 0.1, "{frames} frames in {played} s");
    for (i, f) in heard.as_chunks::<2>().0.iter().enumerate() {
        let want = 0.5 * std::f64::consts::FRAC_1_SQRT_2 * (std::f64::consts::TAU * 1000.0 * i as f64 / 48000.0).sin();
        assert!((f64::from(f[0]) - want).abs() < 1e-3 && f[0] == f[1], "frame {i}: {f:?}, not {want}");
    }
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
    let mut device = null_device(6, 4096);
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
    let mut device = null_device(2, 3000);
    device.format = NullFormat::U16;
    let (engine, _) = start_on(Layout::Stereo, device);
    engine.play();
    wait(500);
    assert_eq!(DEVICE_ALLOCS.load(Ordering::Relaxed), 0, "the device callback allocated (u16)");
}

#[test]
fn pause_holds_the_position_heard_at_that_moment() {
    // 120 ms of output latency: the block being handed over is 120 ms ahead of what is heard.
    let mut device = null_device(2, 256);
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
    let device = null_device(2, 256);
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
    let mut device = null_device(4097, 1);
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
    let mut device = null_device(64, 512);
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
    let (engine, _) = start_with_ring(Layout::Stereo, null_device(2, 512), 32, move |m| {
        Arc::new(Slow { clock: clock(), inner: m, delay: d })
    });
    engine.play();
    wait(600);
    delay.store(20, Ordering::Relaxed);
    let before = engine.stats();
    let clock_before = engine.clock_seconds();
    // A1 at half level: a new plan whose clip opens its source again.
    let half = plan_with_mix(serde_json::json!({"route": "center", "gain": 50}));
    let asked = now();
    engine.set_plan(half);
    // Measured where it happens: from the handover (`set_plan`) to the device callback taking
    // the first block of the new mix, with the underruns in between (any elsewhere in the run
    // are the host's, not the switch's; a test thread polling under load would see late).
    let mut clock_min = f64::MAX;
    let mut switch = None;
    while (now() - asked) < Duration::from_millis(400) && switch.is_none() {
        clock_min = clock_min.min(engine.clock_seconds());
        switch = engine.last_switch();
        wait(1);
    }
    let t = now();
    while (now() - t) < Duration::from_millis(100) {
        clock_min = clock_min.min(engine.clock_seconds());
        wait(1);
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
        start_with(Layout::Stereo, null_device(2, 256), move |m| Arc::new(Slow { clock: clock(), inner: m, delay: d }));
    engine.play();
    wait(600);
    delay.store(90, Ordering::Relaxed);
    let before = engine.stats().underruns;
    let clock_before = engine.clock_seconds();
    engine.set_plan(plan_with_mix(serde_json::json!({"route": "center", "mute": true})));
    wait(20);
    engine.set_plan(plan_with_mix(serde_json::json!({"route": "center", "gain": 50})));
    let t0 = now();
    let mut last = clock_before;
    let mut back = 0.0f64;
    while (now() - t0) < Duration::from_millis(700) {
        let c = engine.clock_seconds();
        back = back.max(last - c);
        last = last.max(c);
        wait(1);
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
    hold_new: Arc<AtomicBool>,
    held: Arc<AtomicBool>,
    clock: Clock,
}

struct HeldReader {
    inner: Box<dyn splice_audio::source::SourceReader>,
    held: Option<Arc<AtomicBool>>,
    clock: Clock,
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
            while h.load(Ordering::Acquire) {
                self.clock.sleep(Duration::from_millis(1));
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
            self.clock.sleep(Duration::from_millis(60));
        }
        let (held, clock) = (hold.then(|| self.held.clone()), self.clock.clone());
        Ok(self
            .inner
            .open(media, stream, rate)?
            .map(|inner| Box::new(HeldReader { inner, held, clock }) as Box<dyn splice_audio::source::SourceReader>))
    }
}

#[test]
fn a_mix_built_late_catches_up_off_the_feeder_without_a_gap() {
    // The feeder is held inside the old mix for 90 ms just after a new mix is asked for (a loaded
    // host's scheduler does this), so when it takes the new mix its first blocks lie in the
    // past. It goes back to the builder to render on; the feeder only ever plays the old mix
    // meanwhile. (When the feeder rendered the late mix on itself, a loaded host's device ran
    // dry: splice-app's fader drag test.)
    let hold_new = Arc::new(AtomicBool::new(true));
    let held = Arc::new(AtomicBool::new(false));
    let (h1, h2) = (hold_new.clone(), held.clone());
    let (engine, _) = start_with_ring(Layout::Stereo, null_device(2, 512), 32, move |m| {
        Arc::new(Held { inner: m, hold_new: h1, held: h2, clock: clock() })
    });
    engine.play();
    wait(600);
    let before = engine.stats();
    // The new mix's readers do not wait; the old mix's are held for 70 ms.
    hold_new.store(false, Ordering::Release);
    engine.set_plan(plan_with_mix(serde_json::json!({"route": "center", "gain": 50})));
    // Once the feeder has handed the new mix to the builder, it is held at its next render.
    wait(5);
    held.store(true, Ordering::Release);
    wait(90);
    held.store(false, Ordering::Release);
    let t = now();
    let mut switch = None;
    while (now() - t) < Duration::from_secs(2) && switch.is_none() {
        switch = engine.last_switch();
        wait(2);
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
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
    period: usize,
    latency: Duration,
    clock: Clock,
    /// Wake-ups only on this scheduler tick (µs): callbacks late, then back to back.
    grain: Option<u64>,
}

impl Capture {
    fn new(period: usize, latency_ms: u64) -> (Capture, Arc<std::sync::Mutex<Vec<f32>>>) {
        let out = Arc::new(std::sync::Mutex::new(Vec::with_capacity(RATE as usize * 4)));
        let device = Capture {
            out: out.clone(),
            stop: Arc::new(AtomicBool::new(false)),
            thread: None,
            period,
            latency: Duration::from_millis(latency_ms),
            clock: clock(),
            grain: std::env::var("SPLICE_TEST_DEVICE_GRAIN_US").ok().and_then(|v| v.parse::<u64>().ok()),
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
        // A device thread woken only on a coarse scheduler tick (`grain`, or
        // `SPLICE_TEST_DEVICE_GRAIN_US`): its callbacks come late, then back to back as it
        // catches up (a loaded Windows host).
        let grain = self.grain;
        let (clock, working) = (self.clock.clone(), self.clock.thread());
        self.thread = Some(std::thread::spawn(move || {
            let _working = working.begin();
            let mut buf = vec![0f32; period * 2];
            let start = clock.now();
            let mut n = 0u64;
            while !stop.load(Ordering::Acquire) {
                cb.fill(&mut buf, latency);
                out.lock().unwrap().extend(buf.chunks(2).map(|f| f[0]));
                n += 1;
                let due = start + Duration::from_secs_f64(n as f64 * period as f64 / RATE as f64);
                if let Some(w) = due.checked_sub(clock.now()) {
                    let w = match grain {
                        Some(g) if g > 0 => Duration::from_micros((w.as_micros() as u64).div_ceil(g) * g),
                        _ => w,
                    };
                    clock.sleep(w);
                }
            }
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
    let half = vec![plan_with_mix(serde_json::json!({"route": "center", "gain": 50}))];
    changes_on_capture(ring, period, latency_ms, provider, before_change, half, 0, settle_ms)
}

/// Mix changes to `plans`, `gap_ms` apart, while noise plays on a capture device (see
/// [`switch_on_capture`]).
#[allow(clippy::too_many_arguments)]
fn changes_on_capture(
    ring: usize,
    period: usize,
    latency_ms: u64,
    provider: Arc<dyn splice_audio::source::SourceProvider>,
    before_change: impl FnOnce(&Engine),
    plans: Vec<Arc<Plan>>,
    gap_ms: u64,
    settle_ms: u64,
) -> Switched {
    let (device, out) = Capture::new(period, latency_ms);
    let engine = Engine::start(
        plan_with_mix(serde_json::json!({"route": "center"})),
        provider,
        Box::new(device),
        EngineOptions { layout: Layout::Stereo, ring_blocks: ring, fit_period: false },
    )
    .unwrap();
    system_timing(&engine);
    engine.play();
    wait(500);
    before_change(&engine);
    let before = engine.stats();
    // Anchored before the first request: everything from here is checked.
    let from = out.lock().unwrap().len();
    for (k, p) in plans.into_iter().enumerate() {
        if k > 0 {
            wait(gap_ms);
        }
        engine.set_plan(p);
    }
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
/// sample, and the index the new mix starts at (see [`continuity_through`]).
fn continuity(out: &[f32], old: &[f32], new: &[f32]) -> (i64, usize) {
    let (d, edges) = continuity_through(out, &[old.to_vec(), new.to_vec()]);
    (d, edges[0].1)
}

/// Where a capture sits against `mixes` (changed to in that order; any but the last may be
/// passed over, as a newer change replaces one not yet heard): the timeline offset of its first
/// sample and, for each mix entered, its index and the capture sample it starts at. Panics unless
/// every sample from the first is one of the mixes at that one offset, never an earlier one than
/// the sample before (no skip, no repeat, no silence, no step back at any edge), until 100 ms
/// into the last mix.
fn continuity_through(out: &[f32], mixes: &[Vec<f32>]) -> (i64, Vec<(usize, usize)>) {
    let first = out.iter().position(|&x| x != 0.0).expect("sound");
    let out = &out[first..];
    let same = |a: f32, b: f32| (a - b).abs() < 2e-7;
    let old = &mixes[0];
    let last = mixes.len() - 1;
    // The offset: the first mix's sample matching the capture's first 64.
    let d = (0..old.len() - 64)
        .find(|&p| (0..64).all(|k| same(out[k], old[p + k])))
        .expect("the capture starts in the old mix") as i64;
    let mut cur = 0;
    let mut edges = Vec::new();
    let end = out.len().min(old.len() - d as usize) - 1;
    for (i, &x) in out[..end].iter().enumerate() {
        let p = (i as i64 + d) as usize;
        if same(x, mixes[cur][p]) {
            if cur == last && edges.last().is_some_and(|&(_, at)| i > at + RATE as usize / 10) {
                break;
            }
            continue;
        }
        match (cur + 1..mixes.len()).find(|&k| same(x, mixes[k][p])) {
            Some(k) => {
                cur = k;
                edges.push((k, i));
            }
            None => panic!(
                "sample {i} (timeline {p}) is not mix {cur} there nor a later one: a skip, a repeat, a gap or a step back (edges so far {edges:?})"
            ),
        }
    }
    assert_eq!(cur, last, "the last mix was heard (edges {edges:?})");
    (d, edges)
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

/// What is heard while playing is what an export delivers (its ceiling off: playback has no
/// limiter), with every sound tool in use.
#[test]
fn an_export_delivers_what_playback_sounds_like() {
    let dir = splice_testmedia::scratch("audio-played");
    let json = serde_json::from_str(&splice_testmedia::sound_tools(&dir)).unwrap();
    exported_as_played(json);
    let _ = std::fs::remove_dir_all(dir);
}

/// The same with every native effect on every clip and track, and a limiter on the master: what
/// looks ahead, what rings on past its clip, and what holds a ceiling.
#[test]
fn an_export_delivers_what_playback_sounds_like_through_the_native_effects() {
    let dir = splice_testmedia::scratch("audio-played-native");
    let mut json: serde_json::Value = serde_json::from_str(&splice_testmedia::sound_tools(&dir)).unwrap();
    let native = serde_json::json!({
        "hum": {"strength": 30}, "pitch": {"semitones": 3}, "deess": {"amount": 9, "threshold": -40},
        "echo": {"time": 180, "amount": 40}, "reverb": {"amount": 30, "size": 60}, "limiter": {"ceiling": -6}
    });
    let with = |fx: &mut serde_json::Value| {
        if !fx.is_object() {
            *fx = serde_json::json!({});
        }
        fx.as_object_mut().unwrap().extend(native.as_object().unwrap().clone());
    };
    json["clips"].as_array_mut().unwrap().iter_mut().for_each(|c| with(&mut c["audioFx"]));
    json["trackMix"].as_object_mut().unwrap().values_mut().for_each(|t| with(&mut t["fx"]));
    json["masterFx"]["limiter"] = serde_json::json!({"ceiling": -3});
    exported_as_played(json);
    let _ = std::fs::remove_dir_all(dir);
}

fn exported_as_played(json: serde_json::Value) {
    let options = splice_model::migrate::ImportOptions { validate: false, rate: None };
    let p = splice_model::migrate::import_reference(&json, options).unwrap().project;
    let files = || Arc::new(splice_audio::source::MediaProvider::new(|m| Some(std::path::PathBuf::from(&m.src))));
    let frames = splice_testmedia::SOUND_TOOLS_FRAMES;
    let finishing = splice_audio::deliver::Finishing { ceiling: None, ..Default::default() };
    let never = AtomicBool::new(false);
    let mut export = splice_audio::deliver::program(&p, (0, frames), finishing, files(), &never, || ()).unwrap();
    let mut both = vec![0f32; frames as usize * RATE as usize / 25 * 2];
    export.source.read(0, &mut both).unwrap();
    let want: Vec<f32> = both.chunks(2).map(|f| f[0]).collect();
    let (device, out) = Capture::new(512, 10);
    let plan = Arc::new(Plan::new(&p, &PlanOptions::default()).unwrap());
    let engine = Engine::start(plan, files(), Box::new(device), EngineOptions::default()).unwrap();
    engine.play();
    // Sample by sample from the first sound on.
    let deadline = now() + Duration::from_secs(60);
    let (mut seen, mut at) = (0, 0);
    while at < want.len() {
        assert!(now() < deadline, "played {at} of {} samples", want.len());
        wait(20);
        let new = out.lock().unwrap()[seen..].to_vec();
        seen += new.len();
        for x in new {
            if at < want.len() && (x - want[at]).abs() < 1e-6 {
                at += 1;
            } else {
                let before_the_sound = x == 0.0 && want[..at].iter().all(|&w| w == 0.0);
                assert!(before_the_sound || at == want.len(), "sample {at}: played {x}, exported {}", want[at]);
            }
        }
    }
}

/// The checks above on a clock that no busy machine moves still hear what the engine does wrong:
/// a block handed over after the device needed it, one that never comes, and a feeder that stalls.
#[test]
fn a_late_a_lost_and_a_stalled_block_are_heard() {
    let want = offline(plan_with_mix(serde_json::json!({"route": "center"})), 6);
    // The ring holds 32 blocks, 171 ms: a block that is 150 ms late is still in time.
    let ms = Duration::from_millis;
    type Spoil = Option<Option<Duration>>;
    let cases: [(&str, Spoil, bool); 5] = [
        ("nothing", None, true),
        ("a block late but in time", Some(Some(ms(150))), true),
        ("a block 10 ms too late", Some(Some(ms(181))), false),
        ("a lost block", Some(None), false),
        ("a feeder stalled for half a second", Some(Some(ms(500))), false),
    ];
    for (what, spoil, whole) in cases {
        let (device, out) = Capture::new(512, 10);
        let options = EngineOptions { layout: Layout::Stereo, ring_blocks: 32, fit_period: false };
        let plan = plan_with_mix(serde_json::json!({"route": "center"}));
        let engine = Engine::start(plan, Arc::new(noise()), Box::new(device), options).unwrap();
        engine.play();
        wait(500);
        let before = engine.stats();
        if let Some(late) = spoil {
            engine.spoil_next_block(late);
        }
        wait(1000);
        let after = engine.stats();
        drop(engine);
        let out = out.lock().unwrap();
        assert_eq!(out.len(), 141 * 512, "{what}: a callback every 512 frames of 1.5 s, none after");
        let first = out.iter().position(|&x| x != 0.0).expect("sound");
        let follows = out[first..].iter().zip(&want).take_while(|(a, b)| a == b).count();
        let counted = after.underruns + after.continuity_gaps - before.underruns - before.continuity_gaps;
        println!("{what}: {follows} of {} samples follow, {counted} faults counted", out.len() - first);
        assert_eq!(follows == out.len() - first, whole, "{what}: as heard");
        assert_eq!(counted == 0, whole, "{what}: as the engine counts it");
    }
}

/// On the system's clock, where a busy machine may leave the device without sound: what plays is
/// the sound in its order, and every silence is one the engine counted.
#[test]
fn on_the_systems_clock_no_sound_is_missing_unsaid() {
    let want = offline(plan_with_mix(serde_json::json!({"route": "center"})), 6);
    let (mut device, out) = Capture::new(512, 10);
    device.clock = Clock::system();
    let time = device.clock.clone();
    let plan = plan_with_mix(serde_json::json!({"route": "center"}));
    let engine = Engine::start(plan, Arc::new(noise()), Box::new(device), EngineOptions::default()).unwrap();
    engine.play();
    while out.lock().unwrap().iter().filter(|x| **x != 0.0).count() < RATE as usize / 2 {
        assert!(time.now() < Duration::from_secs(60), "no half second of sound in a minute");
        time.sleep(Duration::from_millis(5));
    }
    let out = out.lock().unwrap().clone();
    let dry = engine.stats().underruns;
    drop(engine);
    let (mut at, mut silences, mut silent) = (0, 0, true);
    for x in out {
        if x == want[at] {
            (at, silent) = (at + 1, false);
        } else {
            assert_eq!(x, 0.0, "sample {at}: neither the next of the sound nor silence");
            silences += u64::from(!std::mem::replace(&mut silent, true));
        }
    }
    println!("{at} samples in order, {silences} silences after the first, {dry} underruns counted");
    assert!(silences <= dry, "{silences} silences, {dry} counted");
}

/// Mix changes on the system's clock, where the threads run beside each other as they do for a user.
/// A busy machine may leave the device without sound (the engine counts it); what is heard is the
/// next sample of the mix there or of a later one all the same, and a wait takes its time.
#[test]
fn on_the_systems_clock_a_mix_change_is_never_the_wrong_sound() {
    CLOCK.set(Clock::system());
    let gains = [100, 90, 80, 70, 60, 50];
    let plan = |g: &i32| plan_with_mix(serde_json::json!({"route": "center", "gain": g}));
    let mixes: Vec<Vec<f32>> = gains.iter().map(|g| offline(plan(g), 6)).collect();
    // Short periods: a callback at every moment of a change.
    for (ring, period) in [(12, 128), (32, 128), (32, 512)] {
        let noise = Arc::new(noise());
        let t = std::time::Instant::now();
        let run = changes_on_capture(ring, period, 10, noise, |_| {}, gains[1..].iter().map(plan).collect(), 60, 400);
        let took = t.elapsed();
        assert!(took < Duration::from_millis(4 * (500 + 4 * 60 + 400)), "waits of 1.14 s took {took:?}");
        let dry = run.after.underruns - run.before.underruns;
        // From the first 64 samples without silence.
        let from = run.out.windows(64).position(|w| w.iter().all(|x| *x != 0.0)).expect("sound");
        let same = |a: f32, b: f32| (a - b).abs() < 2e-7;
        let start = (0..mixes[0].len() - 64).find(|&p| (0..64).all(|k| same(run.out[from + k], mixes[0][p + k])));
        let (mut at, mut mix, mut silences, mut silent) = (start.expect("the first mix"), 0, 0, false);
        for x in &run.out[from..] {
            if *x == 0.0 && mixes[mix][at] != 0.0 {
                silences += u64::from(!std::mem::replace(&mut silent, true));
                continue;
            }
            let heard = (mix..mixes.len()).find(|&k| same(*x, mixes[k][at]));
            mix =
                heard.unwrap_or_else(|| panic!("ring {ring}, period {period}: {x} at {at} is of no mix from {mix} on"));
            (at, silent) = (at + 1, false);
        }
        println!("ring {ring}, period {period}: took {took:?}, {silences} silences, {dry} underruns counted");
        assert_eq!(mix, mixes.len() - 1, "the last mix is heard");
        assert!(silences <= dry, "{silences} silences, {dry} counted");
    }
}

/// Noise whose sources take `delay` ms to open once set.
fn slow_noise(delay: &Arc<AtomicU64>) -> Arc<dyn splice_audio::source::SourceProvider> {
    Arc::new(Slow { clock: clock(), inner: noise(), delay: delay.clone() })
}

#[test]
fn a_small_ring_changes_the_mix_without_a_gap() {
    small_ring_changes(None);
}

#[test]
fn a_small_ring_changes_the_mix_without_a_gap_on_windows_timing() {
    // The feeder's timed waits end only on a 15.6 ms tick (Windows), longer than a ring of 2 or
    // 3 blocks holds: it must not wait that way while the ring is full (rings 2 and 3 once ran dry
    // on Windows here).
    small_ring_changes(Some(15_625));
}

fn small_ring_changes(wait_grain_us: Option<u64>) {
    // Rings down to two device periods, the least a fixed ring may be (`EngineOptions::ring_blocks`;
    // the engine's own ring is at least 32 blocks), at each period from 256 to 2,048 frames, also
    // when the new mix's source takes 30 ms to open: every sample from before the change is the
    // old mix or the new one in place (a short block at a join once left 96 silent frames at
    // ring 2 / period 512 and ring 4 / period 1024). A ring of one period is not supported: a
    // device thread that wakes late takes two periods back to back and the second finds the ring
    // empty (ring 2 / period 512 ran dry so on a Windows CI host, the switch report counting the
    // underrun).
    let old = offline(plan_with_mix(serde_json::json!({"route": "center"})), 6);
    let new = offline(plan_with_mix(serde_json::json!({"route": "center", "gain": 50})), 6);
    let mut failures = Vec::new();
    for (ring, period) in
        [(2, 256), (4, 512), (5, 512), (6, 256), (6, 512), (8, 512), (8, 1024), (12, 1024), (16, 2048)]
    {
        assert!(ring * BLOCK_FRAMES >= 2 * period, "ring {ring} at period {period}: below the supported two periods");
        for delay_ms in [0, 30] {
            let delay = Arc::new(AtomicU64::new(0));
            let d = delay.clone();
            let run = switch_on_capture(
                ring,
                period,
                10,
                slow_noise(&delay),
                move |e: &Engine| {
                    if let Some(us) = wait_grain_us {
                        e.set_wait_grain(Duration::from_micros(us));
                    }
                    d.store(delay_ms, Ordering::Relaxed)
                },
                600,
            );
            let joined = std::panic::catch_unwind(|| continuity(&run.out, &old, &new));
            println!(
                "ring {ring}, period {period}, open {delay_ms} ms: {:?}; underruns {}; {}",
                run.switch,
                run.after.underruns - run.before.underruns,
                if joined.is_ok() { "continuous" } else { "NOT continuous" }
            );
            if joined.is_err() || run.switch.is_none() {
                failures.push((ring, period, delay_ms));
            }
        }
    }
    assert!(failures.is_empty(), "a gap, a skip or no switch at (ring, period, open ms): {failures:?}");
}

#[test]
fn a_burst_of_mix_changes_is_continuous_at_every_edge() {
    // Gains 90, 80, 70 ... asked for 12 ms apart (a fader released and grabbed again): seams
    // overlap, so the callback must play each intermediate mix on until the next one's seam
    // (three changes at ring 6 / period 128 once skipped 1,024 frames with no underrun).
    let gains = [100, 90, 80, 70, 60, 50];
    let mixes: Vec<Vec<f32>> =
        gains.iter().map(|g| offline(plan_with_mix(serde_json::json!({"route": "center", "gain": g})), 6)).collect();
    let mut failures = Vec::new();
    for (ring, period, changes, latency) in [
        (6, 128, 3, 10),
        (8, 128, 2, 10),
        (12, 256, 4, 10),
        (16, 512, 5, 40),
        (32, 128, 5, 0),
        (32, 512, 5, 80),
        (32, 2048, 3, 20),
    ] {
        let plans = gains[1..=changes]
            .iter()
            .map(|g| plan_with_mix(serde_json::json!({"route": "center", "gain": g})))
            .collect();
        let run = changes_on_capture(ring, period, latency, Arc::new(noise()), |_| {}, plans, 12, 500);
        let joined = std::panic::catch_unwind(|| continuity_through(&run.out, &mixes[..=changes]));
        let gaps = run.after.continuity_gaps - run.before.continuity_gaps;
        println!(
            "ring {ring}, period {period}, {changes} changes, latency {latency} ms: {:?}; continuity gaps {gaps}; {}",
            run.switch,
            match &joined {
                Ok((_, edges)) => format!("continuous, edges {edges:?}"),
                Err(_) => "NOT continuous".into(),
            }
        );
        if joined.is_err() || gaps > 0 {
            failures.push((ring, period, changes, latency));
        }
    }
    assert!(failures.is_empty(), "a skip, a repeat or a gap at (ring, period, changes, latency): {failures:?}");
}

#[test]
fn a_seek_while_a_new_mix_is_building_plays_from_the_seek() {
    seek_while_a_mix_builds(None, None);
}

#[test]
fn a_seek_while_a_new_mix_is_building_plays_from_the_seek_on_windows_timing() {
    // The feeder's timed waits end on a 15.6 ms tick and the device wakes on a 20 ms one, so a
    // callback can come straight after the seek (on Windows the sound after it once started a
    // period late: the room kept for the stale build starved the new position).
    seek_while_a_mix_builds(Some(15_625), Some(20_000));
}

fn seek_while_a_mix_builds(wait_grain_us: Option<u64>, device_grain_us: Option<u64>) {
    // The new mix's sources are held while it builds; a seek comes meanwhile (the app's pause,
    // seek, play after a device stall does the same). When the build lands, the transport has
    // moved: the new mix goes on from the seek, not from the clock published before it (it once
    // resumed near sample 19,950 instead of 2,400).
    let old = offline(plan_with_mix(serde_json::json!({"route": "center"})), 6);
    let new = offline(plan_with_mix(serde_json::json!({"route": "center", "gain": 50})), 6);
    for to in [2400usize, 192_000] {
        let hold_new = Arc::new(AtomicBool::new(false));
        let held = Arc::new(AtomicBool::new(false));
        let (mut device, out) = Capture::new(2048, 20);
        device.grain = device_grain_us.or(device.grain);
        let provider = Held { inner: noise(), hold_new: hold_new.clone(), held: held.clone(), clock: clock() };
        let engine = Engine::start(
            plan_with_mix(serde_json::json!({"route": "center"})),
            Arc::new(provider),
            Box::new(device),
            EngineOptions { layout: Layout::Stereo, ring_blocks: 32, fit_period: true },
        )
        .unwrap();
        system_timing(&engine);
        if let Some(us) = wait_grain_us {
            engine.set_wait_grain(Duration::from_micros(us));
        }
        engine.play();
        wait(400);
        hold_new.store(true, Ordering::Release);
        held.store(true, Ordering::Release);
        engine.set_plan(plan_with_mix(serde_json::json!({"route": "center", "gain": 50})));
        wait(60);
        // Just after a callback, so the seek lands before the device asks again.
        let n = out.lock().unwrap().len();
        let t = now();
        while out.lock().unwrap().len() == n && (now() - t) < Duration::from_millis(80) {
            wait(1);
        }
        let mark = out.lock().unwrap().len();
        engine.seek(to as i64);
        wait(5);
        held.store(false, Ordering::Release);
        wait(220);
        drop(engine);
        let out = out.lock().unwrap()[mark..].to_vec();
        // Where the first sound after the seek is in the timeline (either mix).
        let first = out.iter().position(|&x| x != 0.0).expect("sound after the seek");
        let w = &out[first..first + 32];
        let at = |mix: &[f32]| mix.windows(32).position(|q| q == w);
        let found = at(&old).map(|p| ("old", p)).or_else(|| at(&new).map(|p| ("new", p)));
        println!("seek to {to}: the first sound after it (capture sample {first}) is {found:?}");
        let (_, p) = found.expect("the sound after the seek is one of the mixes");
        assert_eq!(p - first, to, "the sound after the seek starts at the seek");
    }
}

#[test]
fn a_mix_change_does_not_move_the_clock_ahead() {
    // The clock (which the picture follows) reads what is being heard; a mix change keeps the
    // timeline, and what the device holds still plays, so it moves with the wall clock through
    // the change (it once jumped ahead by the output latency: 79 ms at 80 ms).
    for latency in [20, 80] {
        let (device, _out) = Capture::new(512, latency);
        let engine = Engine::start(
            plan_with_mix(serde_json::json!({"route": "center"})),
            Arc::new(noise()),
            Box::new(device),
            EngineOptions { layout: Layout::Stereo, ring_blocks: 32, fit_period: true },
        )
        .unwrap();
        system_timing(&engine);
        engine.play();
        wait(500);
        let mut worst = 0f64;
        let sample = |worst: &mut f64, ms: u64| {
            let t = now();
            let (mut c0, mut t0) = (engine.clock_seconds(), now());
            while (now() - t) < Duration::from_millis(ms) {
                clock().sleep(Duration::from_micros(500));
                let (c, at) = (engine.clock_seconds(), now());
                *worst = worst.max((c - c0) - (at - t0).as_secs_f64());
                (c0, t0) = (c, at);
            }
        };
        let mut steady = 0f64;
        sample(&mut steady, 150);
        engine.set_plan(plan_with_mix(serde_json::json!({"route": "center", "gain": 50})));
        sample(&mut worst, 300);
        let heard = engine.plan_generations();
        println!(
            "latency {latency} ms: clock ahead of the wall clock at most {worst:.4} s (steady {steady:.4} s); plans {heard:?}"
        );
        assert_eq!(heard.0, heard.1, "the change was heard");
        assert!(worst < 0.008, "latency {latency} ms: the clock jumped {worst:.4} s ahead at the mix change");
    }
}

#[test]
fn a_mix_change_after_shuttling_at_any_rate_keeps_the_device_running() {
    // A seek, a shuttle at a rate that leaves the position between samples, play, then a mix
    // change: the device keeps being fed and the change is heard. (The callback once spun
    // forever when the seam lay less than half a sample ahead.)
    for rate in [0.7, 0.3, 1.3, 2.5, -0.7] {
        for change_while_shuttling in [false, true] {
            let (engine, _) = start_with_ring(Layout::Stereo, null_device(2, 512), 32, |m| Arc::new(m));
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
            let t = now();
            let mut heard = false;
            let mut progress = true;
            while (now() - t) < Duration::from_secs(1) {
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

#[test]
fn a_track_trim_is_heard_without_a_new_mix_and_the_next_plan_resets_it() {
    let (engine, _) = start(Layout::Stereo, 2, 256);
    engine.play();
    wait(400);
    let level = |e: &Engine| {
        let _ = e.meters();
        wait(120);
        e.meters()[0].0
    };
    assert!((level(&engine) - 0.3536).abs() < 0.01);
    // A1 at half level as a trim: heard within the ring's length (32 blocks: 170 ms), no plan
    // asked for.
    engine.set_track_trim(-1, 0.5, 0.5);
    wait(250);
    let trimmed = level(&engine);
    assert!((trimmed - 0.1768).abs() < 0.01, "trimmed peak {trimmed}");
    assert_eq!(engine.plan_generations(), (0, 0), "a trim builds no new mix");
    assert_eq!(engine.stats().switches, 0);
    // An unknown track is ignored.
    engine.set_track_trim(-7, 0.0, 0.0);
    // The next plan (the drag made an edit) has the committed values: trims go.
    engine.set_plan(plan_with_mix(serde_json::json!({"route": "center"})));
    wait(200);
    let after = level(&engine);
    assert!((after - 0.3536).abs() < 0.01, "after the plan, peak {after}");
}

#[test]
fn a_trim_set_while_a_new_mix_builds_carries_over_its_seam_and_moves_nothing_else() {
    // A fader released (a new plan, slow to open) and grabbed again before that mix is heard:
    // the trim applies to the old mix now and to the new one after its seam. A trim is mix-only:
    // nothing queued is dropped (no new transport epoch) and the clock goes on.
    let delay = Arc::new(AtomicU64::new(0));
    let d = delay.clone();
    let (engine, _) =
        start_with(Layout::Stereo, null_device(2, 256), move |m| Arc::new(Slow { clock: clock(), inner: m, delay: d }));
    engine.play();
    wait(500);
    let level = |e: &Engine| {
        let _ = e.meters();
        wait(120);
        e.meters()[0].0
    };
    // A trim alone: heard, nothing dropped, the clock steady.
    let before = engine.stats();
    let c0 = engine.clock_seconds();
    engine.set_track_trim(-1, 0.5, 0.5);
    // Heard once the queue (32 blocks: 170 ms) has played.
    wait(250);
    let trimmed = level(&engine);
    let after = engine.stats();
    assert!((trimmed - 0.1768).abs() < 0.01, "trimmed peak {trimmed}");
    assert_eq!(after.stale_dropped, before.stale_dropped, "a trim dropped queued blocks (a new transport epoch)");
    assert_eq!(after.switches, before.switches);
    assert!(engine.clock_seconds() > c0, "the clock went on");
    // A new plan (the committed values: unity) whose source opens in 80 ms; the fader is grabbed
    // again at once.
    delay.store(80, Ordering::Relaxed);
    engine.set_plan(plan_with_mix(serde_json::json!({"route": "center"})));
    wait(5);
    engine.set_track_trim(-1, 0.25, 0.25);
    let t = now();
    while engine.plan_generations().1 < 1 && (now() - t) < Duration::from_secs(2) {
        wait(5);
    }
    assert_eq!(engine.plan_generations(), (1, 1), "the new mix was heard");
    // Its first blocks were built ahead with the plan's values; the trim is on the ones after.
    wait(250);
    let carried = level(&engine);
    assert!((carried - 0.0884).abs() < 0.01, "the trim set while the mix built applies after its seam: peak {carried}");
}

#[test]
fn a_device_with_long_periods_gets_a_ring_that_keeps_mix_changes_on_the_seam_path() {
    // A 2,048-frame period on the 16-block ring the application once asked for: below the swap's
    // room (two periods queued and a period and a block for the new mix), so every change joined at
    // the queue's end, a period later (42.7 ms). The engine sizes the ring from the device's period:
    // the change enters at a seam, and its first sample is no later than the old engine's (the
    // callback after the request).
    let old = offline(plan_with_mix(serde_json::json!({"route": "center"})), 6);
    let new = offline(plan_with_mix(serde_json::json!({"route": "center", "gain": 50})), 6);
    for _ in 0..3 {
        let (device, out) = Capture::new(2048, 10);
        let engine = Engine::start(
            plan_with_mix(serde_json::json!({"route": "center"})),
            Arc::new(noise()),
            Box::new(device),
            EngineOptions { layout: Layout::Stereo, ring_blocks: 16, fit_period: true },
        )
        .unwrap();
        engine.play();
        // Twenty periods, then a request just after a callback.
        wait(900);
        let n = out.lock().unwrap().len();
        let t = now();
        while out.lock().unwrap().len() == n && (now() - t) < Duration::from_millis(80) {
            wait(1);
        }
        let mark = out.lock().unwrap().len();
        let before = engine.stats();
        engine.set_plan(plan_with_mix(serde_json::json!({"route": "center", "gain": 50})));
        wait(300);
        let after = engine.stats();
        drop(engine);
        let out = out.lock().unwrap()[mark..].to_vec();
        let (_, at) = continuity(&out, &old, &new);
        println!(
            "ring in use {} blocks for a {}-frame period; joins {}; the new mix from capture sample {at} after the request's callback",
            after.ring_blocks,
            after.period_frames,
            after.joins - before.joins
        );
        assert!(after.ring_blocks >= 32, "the ring grew to the period: {}", after.ring_blocks);
        assert_eq!(after.joins, before.joins, "the change entered at a seam, not at the queue's end");
        assert!(
            at <= 2048,
            "the new mix was first heard {at} frames after the request's callback (the old engine: 2,048)"
        );
    }
}

#[test]
fn the_period_is_the_device_buffer_in_frames_whatever_its_sample_format() {
    // A device that takes 16-bit samples gets them converted a chunk at a time: the period (and
    // so the ring) is still the whole buffer in frames (it once read a 4,096-frame stereo i16
    // callback as 2,048 and gave the ring 32 blocks instead of 56).
    for format in [NullFormat::F32, NullFormat::I16, NullFormat::U16] {
        for channels in [1, 2] {
            for period in [4096usize, 6144] {
                let mut device = null_device(channels, period);
                device.format = format;
                let (engine, _) = start_on(Layout::Stereo, device);
                engine.play();
                wait(400);
                let s = engine.stats();
                let want = splice_audio::realtime::ring_for_period(period) as u64;
                println!(
                    "{format:?}, {channels} channel(s), {period}-frame buffer: period {} ring {}",
                    s.period_frames, s.ring_blocks
                );
                assert_eq!(s.period_frames, period as u64, "{format:?} x{channels}: the period read");
                assert_eq!(s.ring_blocks, want, "{format:?} x{channels}: the ring for a {period}-frame period");
            }
        }
    }
}

#[test]
fn a_trim_set_right_after_a_new_plan_applies_to_that_plan() {
    // The plan's request is asynchronous: a trim set the moment after it (a fader grabbed again at
    // once) must not be cleared when the feeder takes the plan (it once was, for good).
    for _ in 0..3 {
        let (engine, _) = start(Layout::Stereo, 2, 256);
        engine.play();
        wait(400);
        engine.set_plan(plan_with_mix(serde_json::json!({"route": "center", "gain": 50})));
        engine.set_track_trim(-1, 0.5, 0.5);
        let t = now();
        while engine.plan_generations().1 < 1 && (now() - t) < Duration::from_secs(2) {
            wait(5);
        }
        // Past the queue and the blocks built ahead.
        wait(300);
        let _ = engine.meters();
        wait(120);
        let (peak, _) = engine.meters()[0];
        println!("plans {:?}; peak {peak}", engine.plan_generations());
        assert_eq!(engine.plan_generations(), (1, 1));
        assert!((peak - 0.0884).abs() < 0.01, "the trim set after the plan was lost: peak {peak} (plan alone 0.1768)");
    }
}

/// A device whose period changes every callback (as some drivers do on a route change), asking
/// far more often than it plays: what it publishes as its period changes all the time.
struct Restless {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
    clock: Clock,
}

impl splice_audio::realtime::Device for Restless {
    fn name(&self) -> String {
        "restless".into()
    }
    fn rate(&self) -> u32 {
        RATE
    }
    fn channels(&self) -> usize {
        2
    }
    fn start(&mut self, mut cb: splice_audio::realtime::Callback) -> Result<(), splice_audio::Error> {
        let stop = self.stop.clone();
        let (clock, working) = (self.clock.clone(), self.clock.thread());
        self.thread = Some(std::thread::spawn(move || {
            let _working = working.begin();
            let mut small = vec![0f32; 512 * 2];
            let mut large = vec![0f32; 8192 * 2];
            while !stop.load(Ordering::Acquire) {
                cb.fill(&mut small, Duration::ZERO);
                cb.fill(&mut large, Duration::ZERO);
                clock.sleep(Duration::from_micros(501));
            }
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

#[test]
fn mix_swaps_survive_the_device_period_changing_at_any_moment() {
    // The ring's size follows the period; a swap read it more than once and, when the period
    // changed in between, counted fewer free blocks than queued ones: the queued count underflowed
    // (a panic on the feeder with overflow checks, a wrapped count without). Every plan must still
    // be heard, with the feeder alive and the counts sane.
    let device = Restless { stop: Arc::new(AtomicBool::new(false)), thread: None, clock: clock() };
    let engine = Engine::start(
        plan_with_mix(serde_json::json!({"route": "center"})),
        Arc::new(noise()),
        Box::new(device),
        EngineOptions::default(),
    )
    .unwrap();
    // And deterministically: the period changes right after every read the feeder makes of it
    // (between any two reads of one decision).
    engine.flip_period_on_read(512, 8192);
    engine.play();
    wait(100);
    let mut worst_queued = 0;
    for k in 0..300 {
        let gain = if k % 2 == 0 { 50 } else { 100 };
        engine.set_plan(plan_with_mix(serde_json::json!({"route": "center", "gain": gain})));
        wait(3);
        worst_queued = worst_queued.max(engine.stats().queued_at_switch);
    }
    let t = now();
    while engine.plan_generations().0 != engine.plan_generations().1 && (now() - t) < Duration::from_secs(3) {
        wait(5);
    }
    let (asked, heard) = engine.plan_generations();
    let rendered = engine.stats().blocks_rendered;
    wait(200);
    let alive = engine.stats().blocks_rendered > rendered || engine.stats().callbacks > 0;
    println!("plans asked {asked} heard {heard}; most blocks queued at a swap {worst_queued}");
    assert_eq!(asked, heard, "the feeder stopped taking plans (it panicked?)");
    assert!(alive);
    assert!(
        worst_queued <= splice_audio::realtime::MAX_RING_BLOCKS as u64,
        "queued at a swap {worst_queued}: an underflow"
    );
}

/// Noise from `seed` (a different sound per track: every sample tells which track it is).
fn noise_seeded(seed: u64) -> Vec<f32> {
    let mut x = seed;
    (0..RATE as usize * 30)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            ((x >> 40) as f32 / (1u64 << 24) as f32) - 0.5
        })
        .collect()
}

/// One noise per audio track key (-1, -2, -3), as media "n1", "n2", "n3".
fn track_noises() -> MemoryProvider {
    let mut m = MemoryProvider::new();
    for (k, seed) in [(1, 0x2545_f491_4f6c_dd1du64), (2, 0x9e37_79b9_7f4a_7c15), (3, 0xbf58_476d_1ce4_e5b9)] {
        m.insert(&format!("n{k}"), RATE, 1, noise_seeded(seed));
    }
    m
}

/// A plan with a clip of its own noise on each of `tracks` (audio keys), all centred.
fn plan_tracks(tracks: &[i32]) -> Arc<Plan> {
    let media: Vec<_> = (1..=3)
        .map(|k| serde_json::json!({"id": format!("n{k}"), "name": format!("n{k}"), "type": "audio", "duration": 30, "src": ""}))
        .collect();
    let clips: Vec<_> = tracks
        .iter()
        .map(|t| serde_json::json!({"id": format!("c{}", -t), "type": "audio", "mediaId": format!("n{}", -t), "track": t, "start": 0, "duration": 20, "in": 0}))
        .collect();
    let mix: serde_json::Map<String, serde_json::Value> =
        tracks.iter().map(|t| (t.to_string(), serde_json::json!({"route": "center"}))).collect();
    let project = serde_json::json!({
        "name": "rt", "width": 32, "height": 18, "fps": 25, "media": media, "clips": clips, "trackMix": mix
    });
    let options = splice_model::migrate::ImportOptions { validate: false, rate: None };
    let project = splice_model::migrate::import_reference(&project, options).unwrap().project;
    Arc::new(Plan::new(&project, &PlanOptions::default()).unwrap())
}

/// A plan's first seconds rendered offline (channel 0) from `provider`.
fn offline_from(plan: Arc<Plan>, provider: MemoryProvider, seconds: usize) -> Vec<f32> {
    let mut m = splice_audio::mixer::Mixer::new(plan, Arc::new(provider), splice_audio::mixer::MixerOptions::default());
    let n = RATE as usize * seconds;
    let mut d = vec![vec![0f32; n]; 2];
    m.render(0, &mut d, n).unwrap();
    d.swap_remove(0)
}

/// Where in `states` (each a gain per track, applied to that track's offline render) every
/// captured sample is, at the offset the capture's first sound sits at in `states[0]`; panics
/// on a sample none of them gives (a gain no valid state has). Returns how many samples matched
/// each state first (identical states count under the first), and the state of the last 2,048
/// samples (each of them matching it).
fn trim_states(out: &[f32], tracks: &[(i32, Vec<f32>)], states: &[Vec<f32>]) -> (Vec<usize>, Option<usize>) {
    let at = |s: &[f32], p: usize| tracks.iter().zip(s).map(|((_, r), g)| r[p] * g).sum::<f32>();
    let first = out.iter().position(|&x| x != 0.0).expect("sound");
    let out = &out[first..];
    let d = (0..RATE as usize * 3)
        .find(|&p| (0..64).all(|k| (out[k] - at(&states[0], p + k)).abs() < 1e-5))
        .expect("the capture starts in the first state");
    // A trim changed while playing ramps across one block (on the timeline's block grid) from
    // one valid state to another: such a sample is that ramp at its place in the block.
    let ramp = |a: &[f32], b: &[f32], p: usize| {
        let block = splice_audio::realtime::BLOCK_FRAMES;
        let f = ((p % block) + 1) as f32 / block as f32;
        tracks.iter().zip(a.iter().zip(b)).map(|((_, r), (ga, gb))| r[p] * (ga + (gb - ga) * f)).sum::<f32>()
    };
    let mut seen = vec![0usize; states.len()];
    let n = out.len().min(RATE as usize * 5 - d);
    for (i, &x) in out.iter().enumerate().take(n) {
        let p = d + i;
        match states.iter().position(|s| (x - at(s, p)).abs() < 1e-5) {
            Some(k) => seen[k] += 1,
            None => {
                let on_ramp = states.iter().any(|a| states.iter().any(|b| a != b && (x - ramp(a, b, p)).abs() < 1e-5));
                assert!(
                    on_ramp,
                    "sample {i} (timeline {p}) is no valid state nor a ramp between two: {x} (states {states:?})"
                );
            }
        }
    }
    let last = (0..states.len()).rev().find(|&k| (n - 2048..n).all(|i| (out[i] - at(&states[k], d + i)).abs() < 1e-5));
    (seen, last)
}

#[test]
fn a_trim_is_published_whole_never_a_new_stamp_with_old_gains() {
    // A trim is set (0.375), a new plan asked for (A1 at half level), then the trim set again
    // (0.75), with the trim's publication held up half-way (a control thread descheduled). The
    // new mix may play before the new trim or with it, never with a gain of neither (half level
    // x 0.375: the new plan with the old trim, once heard for 21,504 frames).
    let provider = || {
        let mut m = MemoryProvider::new();
        m.insert("t", RATE, 1, noise_seeded(0x2545_f491_4f6c_dd1d));
        m
    };
    let full = offline_from(plan_with_mix(serde_json::json!({"route": "center"})), provider(), 6);
    let half = offline_from(plan_with_mix(serde_json::json!({"route": "center", "gain": 50})), provider(), 6);
    let (device, out) = Capture::new(512, 10);
    let engine = Engine::start(
        plan_with_mix(serde_json::json!({"route": "center"})),
        Arc::new(provider()),
        Box::new(device),
        EngineOptions::default(),
    )
    .unwrap();
    engine.play();
    wait(300);
    engine.set_track_trim(-1, 0.3, 0.3);
    wait(400);
    let mark = out.lock().unwrap().len();
    engine.set_plan(plan_with_mix(serde_json::json!({"route": "center", "gain": 50})));
    engine.pause_trim_publication(Duration::from_millis(350));
    engine.set_track_trim(-1, 0.8, 0.8);
    // The pause, then the queue (170 ms) with the trim's blocks behind it.
    wait(900);
    drop(engine);
    let out = out.lock().unwrap()[mark..].to_vec();
    let tracks = [(-1, full.clone()), (-2, half.clone())];
    // (full plan, half plan) gains: the old mix at 0.3 or 0.8; the new one at 1 or 0.8 (all
    // different overall: 0.3, 0.8, 0.5, 0.4; the torn state, the new plan at the old trim, 0.15).
    let states = [vec![0.3, 0.0], vec![0.8, 0.0], vec![0.0, 1.0], vec![0.0, 0.8]];
    let (seen, last) = trim_states(&out, &tracks, &states.map(|s| s.to_vec()));
    println!("samples per state (old x0.3, old x0.8, new x1, new x0.8): {seen:?}; last {last:?}");
    assert_eq!(last, Some(3), "the new mix with the new trim is what plays at the end");
}

#[test]
fn a_trim_applies_to_its_track_by_key_while_a_mix_with_other_tracks_builds() {
    // The new plan adds, removes or shifts tracks, and builds slowly; meanwhile a track is
    // trimmed. The mix playing applies it to that track if it has it (never to the track at the
    // same position in the new plan's order: muting a new A2 once silenced the playing A1), and
    // the new mix picks it up if it has the track.
    let renders: Vec<(i32, Vec<f32>)> =
        [-1, -2, -3].iter().map(|&t| (t, offline_from(plan_tracks(&[t]), track_noises(), 6))).collect();
    // (playing tracks, new tracks, the track trimmed, its gain)
    let cases: [(&[i32], &[i32], i32, f32); 3] =
        [(&[-1], &[-2, -1], -2, 0.0), (&[-2, -1], &[-1], -1, 0.5), (&[-2, -1], &[-3, -2, -1], -2, 0.5)];
    for (playing, new, key, gain) in cases {
        let hold_new = Arc::new(AtomicBool::new(false));
        let held = Arc::new(AtomicBool::new(false));
        let (device, out) = Capture::new(512, 10);
        let provider = Held { inner: track_noises(), hold_new: hold_new.clone(), held: held.clone(), clock: clock() };
        let engine =
            Engine::start(plan_tracks(playing), Arc::new(provider), Box::new(device), EngineOptions::default())
                .unwrap();
        engine.play();
        wait(400);
        let mark = out.lock().unwrap().len();
        hold_new.store(true, Ordering::Release);
        held.store(true, Ordering::Release);
        engine.set_plan(plan_tracks(new));
        wait(20);
        engine.set_track_trim(key, gain, gain);
        wait(400);
        held.store(false, Ordering::Release);
        wait(400);
        let heard = engine.plan_generations();
        drop(engine);
        let out = out.lock().unwrap()[mark..].to_vec();
        let gains = |tracks: &[i32], trimmed: bool| -> Vec<f32> {
            renders
                .iter()
                .map(|(t, _)| {
                    if !tracks.contains(t) {
                        0.0
                    } else if trimmed && *t == key {
                        gain
                    } else {
                        1.0
                    }
                })
                .collect()
        };
        // The new mix's first few blocks, built ahead, may still carry its plan's values.
        let states = [gains(playing, false), gains(playing, true), gains(new, true), gains(new, false)];
        let (seen, last) = trim_states(&out, &renders, &states);
        println!(
            "playing {playing:?} -> {new:?}, trim {key} to {gain}: samples untrimmed / trimmed / new mix trimmed / its first blocks {seen:?}; last {last:?}; plans {heard:?}"
        );
        assert_eq!(heard, (1, 1), "the new mix was heard");
        if playing.contains(&key) {
            assert!(seen[1] > 0, "the playing mix trimmed its own track {key}");
        }
        let end = last.map(|k| &states[k]);
        assert_eq!(end, Some(&states[2]), "the new mix plays with the trim on {key} at the end");
    }
}

#[test]
fn a_fader_drag_ramps_each_trim_change_and_never_steps_the_signal() {
    // Trims (a fader or pan being dragged) once stepped the gain at a block's edge: a click per
    // move (zipper noise). On a constant signal any step is the click itself: each change now
    // ramps across one block, so no two neighbouring samples differ by more than a ramp's step.
    let mut dc = MemoryProvider::new();
    dc.insert("t", RATE, 1, vec![0.5; RATE as usize * 30]);
    let (device, out) = Capture::new(512, 10);
    let engine = Engine::start(
        plan_with_mix(serde_json::json!({"route": "center"})),
        Arc::new(dc),
        Box::new(device),
        EngineOptions { layout: Layout::Stereo, ring_blocks: 32, fit_period: false },
    )
    .unwrap();
    system_timing(&engine);
    engine.play();
    wait(300);
    // A drag: down to silence and back, a move every 8 ms, then two jumps of the whole range.
    for i in 0..40 {
        let g = (1.0 - (i as f32 / 20.0 - 1.0).abs()).max(0.0);
        engine.set_track_trim(-1, g, g);
        wait(8);
    }
    for g in [0.0, 1.0] {
        engine.set_track_trim(-1, g, g);
        wait(120);
    }
    wait(200);
    drop(engine);
    let out = out.lock().unwrap().clone();
    let first = out.iter().position(|&x| x != 0.0).expect("sound");
    let out = &out[first..];
    let (worst, at) = out
        .windows(2)
        .enumerate()
        .map(|(i, w)| ((w[1] - w[0]).abs(), i))
        .fold((0f32, 0usize), |a, b| if b.0 > a.0 { b } else { a });
    let level = out[..256].iter().fold(0f32, |m, x| m.max(x.abs()));
    println!("level {level}, largest step between samples {worst} at {at} of {}", out.len());
    // A full-range ramp moves at most level / 256 a sample; a step would be up to the level.
    assert!(level > 0.3, "the signal plays: {level}");
    assert!(worst <= 0.01, "a step of {worst} at sample {at} (level {level}): a click");
}

/// [`plan_with_mix`]'s clip with its own settings, and the master's.
fn plan_of(clip: serde_json::Value, mix: serde_json::Value, master: serde_json::Value) -> Arc<Plan> {
    let mut c = serde_json::json!({"id": "c", "type": "audio", "mediaId": "t", "track": -1, "start": 0, "duration": 20, "in": 0});
    for (k, v) in clip.as_object().unwrap() {
        c[k] = v.clone();
    }
    let project = serde_json::json!({
        "name": "rt", "width": 32, "height": 18, "fps": 25,
        "media": [{"id": "t", "name": "t", "type": "audio", "duration": 30, "src": ""}],
        "clips": [c], "trackMix": {"-1": mix}, "masterFx": master
    });
    let options = splice_model::migrate::ImportOptions { validate: true, rate: None };
    let project = splice_model::migrate::import_reference(&project, options).unwrap().project;
    Arc::new(Plan::new(&project, &PlanOptions::default()).unwrap())
}

/// Every control of the sound dragged while it plays, a move every 16 ms: heard within the ring's
/// lead, with no gap, no second mix built and no step in the sound; and it ends as loud as a mix made with the settings it was let go at.
#[test]
fn controls_dragged_while_playing_are_heard_at_once_without_a_click_or_a_gap() {
    let json = |s: String| serde_json::from_str::<serde_json::Value>(&s).unwrap();
    type Control = (&'static str, Box<dyn Fn(f64) -> Arc<Plan>>);
    let nothing = || serde_json::json!({});
    let fx = move |name: &'static str, on: &'static str, f: Box<dyn Fn(f64) -> String>| -> Control {
        let plan = move |k: f64| {
            let fx = json(f(k));
            match on {
                "clip" => plan_of(serde_json::json!({"audioFx": fx}), nothing(), nothing()),
                "track" => plan_of(nothing(), serde_json::json!({"fx": fx}), nothing()),
                _ => plan_of(nothing(), nothing(), fx),
            }
        };
        (name, Box::new(plan))
    };
    let controls: Vec<Control> = vec![
        (
            "clip volume",
            Box::new(move |k| plan_of(serde_json::json!({"volume": 10.0 + 90.0 * k}), nothing(), nothing())),
        ),
        ("clip pan", Box::new(move |k| plan_of(serde_json::json!({"pan": -100.0 * (1.0 - k)}), nothing(), nothing()))),
        fx(
            "EQ band",
            "clip",
            Box::new(|k| {
                format!(r#"{{"eq": {{"bands": [{{"type": "peak", "freq": 100, "gain": {}}}]}}}}"#, -18.0 + 24.0 * k)
            }),
        ),
        fx(
            "compressor",
            "track",
            Box::new(|k| format!(r#"{{"comp": {{"threshold": {}, "ratio": 10}}}}"#, -50.0 + 40.0 * k)),
        ),
        fx("reverb", "track", Box::new(|k| format!(r#"{{"reverb": {{"amount": {}}}}}"#, 100.0 * (1.0 - k)))),
        fx("limiter", "master", Box::new(|k| format!(r#"{{"limiter": {{"ceiling": {}}}}}"#, -24.0 + 20.0 * k))),
    ];
    let tone: Vec<f32> = (0..RATE as usize * 30)
        .map(|i| 0.4 * (std::f64::consts::TAU * 100.0 * i as f64 / RATE as f64).sin() as f32)
        .collect();
    let provider = || {
        let mut m = MemoryProvider::new();
        m.insert("t", RATE, 1, tone.clone());
        Arc::new(m)
    };
    for (what, plan) in controls {
        let (device, out) = Capture::new(512, 10);
        let options = EngineOptions { layout: Layout::Stereo, ring_blocks: 32, fit_period: false };
        let engine = Engine::start(plan(0.0), provider(), Box::new(device), options).unwrap();
        engine.play();
        wait(600);
        let before = engine.stats();
        for i in 0..=30 {
            engine.set_live(plan(i as f64 / 30.0));
            wait(16);
        }
        let (asked, _) = engine.plan_generations();
        // The ring's 171 ms, a device period and the output latency.
        wait(200);
        assert_eq!(engine.plan_generations(), (asked, asked), "{what}: the last move is heard");
        wait(400);
        let after = engine.stats();
        drop(engine);
        assert_eq!(after.builds, 0, "{what}: no other mix was built");
        assert_eq!(after.underruns, before.underruns, "{what}: no gap");
        let out = out.lock().unwrap().clone();
        let first = out.iter().position(|&x| x != 0.0).expect("sound");
        let bend = |x: &[f32]| x.windows(3).map(|w| (w[2] - 2.0 * w[1] + w[0]).abs()).fold(0f32, f32::max);
        // The tone itself bends 0.4·(2π·100/48000)² = 7e-5; its loudest setting is twice that.
        let worst = bend(&out[first + 4800..]);
        let power = |x: &[f32]| (x.iter().map(|x| x * x).sum::<f32>() / x.len() as f32).sqrt();
        let (start, end) =
            (power(&out[first + 19_200..first + 24_000]), power(&out[out.len() - 9600..out.len() - 4800]));
        let mut want = vec![vec![0f32; RATE as usize * 2]; 2];
        let opts = splice_audio::mixer::MixerOptions { rate: RATE, ..Default::default() };
        let mut mixer = splice_audio::mixer::Mixer::new(plan(1.0), provider(), opts);
        mixer.render(0, &mut want, RATE as usize * 2).unwrap();
        let want = power(&want[0][RATE as usize + 38_400..RATE as usize + 43_200]);
        println!("{what}: {start:.4} -> {end:.4} (a mix made so: {want:.4}), roughest {worst:.6}");
        assert!((start / end - 1.0).abs() > 0.1, "{what}: the drag is heard");
        assert!((end / want - 1.0).abs() < 0.02, "{what}: it arrives");
        assert!(worst < 4e-4, "{what}: a step of {worst}");
    }
}

/// A clip cut elsewhere, handed over as a live change, is built as a new mix like any other edit;
/// and a fader let go of (its trim's place taken by the plan's gain) does not move the level.
#[test]
fn a_live_change_that_is_another_mix_is_built_and_a_released_fader_does_not_jump() {
    let mut dc = MemoryProvider::new();
    dc.insert("t", RATE, 1, vec![0.25; RATE as usize * 30]);
    let gain = |g: f64| plan_of(serde_json::json!({}), serde_json::json!({"gain": g}), serde_json::json!({}));
    let (device, out) = Capture::new(512, 10);
    let options = EngineOptions { layout: Layout::Stereo, ring_blocks: 32, fit_period: false };
    let engine = Engine::start(gain(100.0), Arc::new(dc), Box::new(device), options).unwrap();
    engine.play();
    wait(300);
    for g in [1.2f32, 1.5, 1.8] {
        engine.set_track_trim(-1, g, g);
        wait(16);
    }
    wait(100);
    engine.set_live(gain(180.0));
    wait(300);
    assert_eq!(engine.stats().builds, 0, "no other mix was built");
    engine.set_live(plan_of(serde_json::json!({"in": 3}), serde_json::json!({"gain": 180}), serde_json::json!({})));
    wait(500);
    assert_eq!(engine.plan_generations(), (2, 2));
    assert_eq!(engine.stats().builds, 1);
    drop(engine);
    let out = out.lock().unwrap().clone();
    let first = out.iter().position(|&x| x != 0.0).expect("sound");
    let level = 0.25 * std::f32::consts::FRAC_1_SQRT_2;
    let up = out[first..].iter().position(|x| *x >= level * 1.799).expect("the drag is heard") + first;
    let off = out[up..].iter().map(|x| (x / level - 1.8).abs()).fold(0f32, f32::max);
    assert!(off < 0.001, "the level moves by {off} when the fader is let go of");
}

/// The device's thread allocates nothing while settings change under it.
#[test]
fn live_changes_allocate_nothing_on_the_device_thread() {
    let (engine, calls) = start(Layout::Stereo, 2, 480);
    engine.play();
    wait(200);
    let before = DEVICE_ALLOCS.load(Ordering::Relaxed);
    for i in 0..30 {
        let fx = serde_json::json!({"reverb": {"amount": i}, "comp": {"threshold": -i}});
        engine.set_live(plan_of(serde_json::json!({}), serde_json::json!({"fx": fx}), serde_json::json!({})));
        wait(16);
    }
    wait(200);
    assert!(calls.load(Ordering::Relaxed) > 0, "the device's thread is counted");
    assert_eq!(DEVICE_ALLOCS.load(Ordering::Relaxed), before);
}

/// A device whose callback the test calls itself (stalls, any period).
struct Manual(Arc<std::sync::Mutex<Option<splice_audio::realtime::Callback>>>, Clock);

impl splice_audio::realtime::Device for Manual {
    fn name(&self) -> String {
        "manual".into()
    }
    fn rate(&self) -> u32 {
        RATE
    }
    fn channels(&self) -> usize {
        2
    }
    fn start(&mut self, cb: splice_audio::realtime::Callback) -> Result<(), splice_audio::Error> {
        *self.0.lock().unwrap() = Some(cb);
        Ok(())
    }
    fn stop(&mut self) {}
    fn clock(&self) -> Clock {
        self.1.clone()
    }
}

type Manually = Arc<std::sync::Mutex<Option<splice_audio::realtime::Callback>>>;

/// Noise played on a [`Manual`] device with the application's ring (32 blocks, grown to the
/// period).
fn manual() -> (Engine, Manually) {
    let c: Manually = Arc::new(std::sync::Mutex::new(None));
    let e = Engine::start(
        plan_with_mix(serde_json::json!({"route": "center"})),
        Arc::new(noise()),
        Box::new(Manual(c.clone(), clock())),
        EngineOptions { layout: Layout::Stereo, ring_blocks: 32, ..Default::default() },
    )
    .unwrap();
    (e, c)
}

/// One callback of `n` frames (channel 0).
fn take(c: &Manually, n: usize) -> Vec<f32> {
    let mut data = vec![0.0; 2 * n];
    c.lock().unwrap().as_mut().unwrap().fill(&mut data, Duration::ZERO);
    data.as_chunks::<2>().0.iter().map(|v| v[0]).collect()
}

#[test]
fn a_device_that_stalls_and_comes_back_with_a_much_longer_period_hears_no_silence() {
    // 512 frames at a time, a stall (300 ms without a callback), then 10,240 frames: the ring was
    // filled only to the 512-frame period's part (8,192 frames), so the first callback after the
    // stall ended in 2,048 frames of silence.
    let old = offline(plan_with_mix(serde_json::json!({"route": "center"})), 2);
    let (e, c) = manual();
    e.play();
    wait(110);
    assert_eq!(take(&c, 512), old[..512], "plays from the start");
    wait(300);
    assert_eq!(e.health(), Health::Stalled);
    let before = e.stats();
    let out = take(&c, 10_240);
    let good = out.iter().zip(&old[512..]).take_while(|(a, b)| a == b).count();
    println!("after the stall: {good} of 10240 frames continuous, ring {} blocks", e.stats().ring_blocks);
    assert_eq!(good, 10_240, "the first callback after the stall is continuous");
    assert_eq!(e.stats().underruns, before.underruns, "no underrun");
    // It plays on continuously at the new period, and at the old one again.
    let mut pos = 512 + 10_240;
    for n in [10_240, 512, 512, 512] {
        wait(n as u64 * 1000 / RATE as u64 + 1);
        let o = take(&c, n);
        assert_eq!(o, old[pos..pos + n], "continuous at {pos}");
        pos += n;
    }
    assert_eq!(e.stats().fill_bound_hits, 0);
}

/// A mix that was built while playing and still waits for its turn is not the mix after the user has
/// paused and changed it again.
#[test]
fn a_mix_still_waiting_when_playing_stops_does_not_replace_a_newer_one() {
    let (device, out) = Capture::new(512, 10);
    let engine = Engine::start(
        plan_with_mix(serde_json::json!({"route": "center"})),
        Arc::new(noise()),
        Box::new(device),
        EngineOptions { layout: Layout::Stereo, ring_blocks: 32, fit_period: false },
    )
    .unwrap();
    system_timing(&engine);
    engine.play();
    wait(300);
    engine.hold_pickups(1, Duration::from_millis(400));
    engine.set_plan(plan_with_mix(serde_json::json!({"route": "center", "gain": 200})));
    wait(150);
    engine.pause();
    engine.set_plan(plan_with_mix(serde_json::json!({"route": "center", "gain": 10})));
    wait(600);
    let from = out.lock().unwrap().len();
    engine.play();
    wait(400);
    drop(engine);
    let loudest = out.lock().unwrap()[from..].iter().fold(0.0f32, |a, v| a.max(v.abs()));
    let plain = offline(plan_with_mix(serde_json::json!({"route": "center", "gain": 10})), 2);
    let most = plain.iter().fold(0.0f32, |a, v| a.max(v.abs()));
    assert!(loudest > most * 0.5 && loudest < most * 1.5, "peaks at {loudest}, the newest mix at {most}");
}
