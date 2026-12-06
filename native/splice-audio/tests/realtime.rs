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
use splice_audio::realtime::{Engine, EngineOptions, NullDevice};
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
    let mut device = NullDevice::new(RATE, device_channels, period);
    let calls = Arc::new(AtomicU64::new(0));
    let c = calls.clone();
    device.on_thread = Some(Box::new(move || {
        DEVICE_THREAD.with(|d| d.set(true));
        c.fetch_add(1, Ordering::Relaxed);
    }));
    let engine =
        Engine::start(plan, Arc::new(mem), Box::new(device), EngineOptions { layout, ring_blocks: 16 }).unwrap();
    (engine, calls)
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
