//! Recording an input device: what is in the file, when it was taken, and what is left when the
//! device goes away.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use splice_audio::Error;
use splice_audio::record::{Capture, Channels, Input, Recorder, new_file};
use splice_audio::wav;

struct Counting;
thread_local!(static WATCHED: Cell<bool> = const { Cell::new(false) });
static ALLOCATED: AtomicU64 = AtomicU64::new(0);

// SAFETY: every call goes to the system's allocator unchanged.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        if WATCHED.try_with(Cell::get).unwrap_or(false) {
            ALLOCATED.fetch_add(1, Ordering::Relaxed);
        }
        // SAFETY: as the caller promised.
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        if WATCHED.try_with(Cell::get).unwrap_or(false) {
            ALLOCATED.fetch_add(1, Ordering::Relaxed);
        }
        // SAFETY: as the caller promised.
        unsafe { System.dealloc(p, l) }
    }
}
#[global_allocator]
static A: Counting = Counting;

/// A microphone: 480 frames at a time, each channel its own tone, given 30 ms after they were
/// taken (`late`), until `gone`.
struct Mic {
    rate: u32,
    channels: usize,
    late: Duration,
    /// Goes away after this many buffers, saying so.
    gone_after: Option<usize>,
    /// When its frame 0 was taken.
    began: Arc<std::sync::Mutex<Option<Instant>>>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

fn mic(rate: u32, channels: usize) -> Mic {
    Mic {
        rate,
        channels,
        late: Duration::from_millis(30),
        gone_after: None,
        began: Default::default(),
        stop: Default::default(),
        thread: None,
    }
}

fn voice(channel: usize, t: f64) -> f64 {
    0.5 * (std::f64::consts::TAU * (300.0 + 200.0 * channel as f64) * t).sin()
}

impl Input for Mic {
    fn name(&self) -> String {
        "Test microphone".into()
    }
    fn rate(&self) -> u32 {
        self.rate
    }
    fn channels(&self) -> usize {
        self.channels
    }
    fn start(&mut self, mut capture: Capture) -> Result<(), Error> {
        let (rate, ch, late, last) = (self.rate, self.channels, self.late, self.gone_after);
        let (stop, began, gone) = (self.stop.clone(), self.began.clone(), capture.reporter());
        self.thread = Some(std::thread::spawn(move || {
            let start = Instant::now();
            *began.lock().unwrap() = Some(start);
            let long = |k: usize| Duration::from_secs_f64((k * 480) as f64 / f64::from(rate));
            for k in 0.. {
                if stop.load(Ordering::Relaxed) || last.is_some_and(|n| k >= n) {
                    break;
                }
                // The buffer is full, and then it takes `late` to get here.
                let taken = start + long(k);
                std::thread::sleep((taken + long(1) + late).saturating_duration_since(Instant::now()));
                let at = |i: usize| voice(i % ch, (k * 480 + i / ch) as f64 / f64::from(rate)) as f32;
                let ago = taken.elapsed();
                WATCHED.set(true);
                capture.push(480 * ch, at, ago);
                WATCHED.set(false);
            }
            if last.is_some() {
                gone.gone();
            }
        }));
        Ok(())
    }
    fn stop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            t.join().unwrap();
        }
    }
}

fn folder(name: &str) -> PathBuf {
    let d = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("record-{name}"));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// How far the file is from channel `ch`'s tone in its worst sample between two times.
fn off(file: &[f32], ch: usize, from: f64, to: f64) -> f64 {
    let worst = |n: usize| (f64::from(file[n]) - voice(ch, n as f64 / 48e3)).abs();
    ((from * 48e3) as usize..(to * 48e3) as usize).map(worst).fold(0.0, f64::max)
}

#[test]
fn a_channel_is_recorded_at_48_khz_in_24_bits_with_the_time_it_was_taken() {
    let d = folder("channel");
    std::fs::write(d.join("Voice-over 1.wav"), b"somebody's").unwrap();
    let m = mic(44_100, 4);
    let began = m.began.clone();
    let chosen = Channels::Mono(2);
    let r = Recorder::start(Box::new(m), chosen, new_file(&d, "Voice-over", chosen).unwrap()).unwrap();
    assert!(r.taken(Instant::now()).is_none() || began.lock().unwrap().is_some());
    std::thread::sleep(Duration::from_millis(1500));
    // The sample taken now: as long ago as the device began, whatever its delay.
    let now = Instant::now();
    let (says, is) = (r.taken(now).unwrap(), (now - began.lock().unwrap().unwrap()).as_secs_f64());
    println!("taken now: {says:.4} s, really {is:.4} s; peak {}", r.peak());
    assert!((says - is).abs() < 0.002, "{says} {is}");
    assert_eq!(r.trouble(), None);
    // Whole already while it goes on (all but the last second).
    let so_far = wav::read(&d.join("Voice-over 2.wav")).unwrap();
    assert!(so_far.data[0].len() >= 48_000 && off(&so_far.data[0], 2, 0.01, 0.9) < 1e-3);
    let done = r.finish();
    assert_eq!((done.path.file_name().unwrap().to_str(), done.lost, done.note), (Some("Voice-over 2.wav"), 0.0, None));
    let bytes = std::fs::read(&done.path).unwrap();
    assert_eq!((bytes[22], bytes[34]), (1, 24), "mono, 24 bits");
    let w = wav::read(&done.path).unwrap();
    assert_eq!((w.rate, w.data.len(), w.data[0].len() as u64), (48_000, 1, done.frames));
    let end = done.frames as f64 / 48e3 - 0.01;
    assert!(end > 1.4 && off(&w.data[0], 2, 0.01, end) < 1e-3, "{}", off(&w.data[0], 2, 0.01, end));
    assert_eq!(std::fs::read(d.join("Voice-over 1.wav")).unwrap(), b"somebody's", "not written over");
    assert_eq!(ALLOCATED.load(Ordering::Relaxed), 0, "nothing allocated on the device's thread");
}

#[test]
fn a_device_that_goes_away_leaves_what_it_took() {
    let d = folder("gone");
    let mut m = mic(48_000, 2);
    m.gone_after = Some(60);
    let both = Channels::Stereo(0);
    let r = Recorder::start(Box::new(m), both, new_file(&d, "Voice-over", both).unwrap()).unwrap();
    let t = Instant::now();
    while r.trouble().is_none() && t.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(10));
    }
    let done = r.finish();
    assert_eq!(done.note.as_deref(), Some("the input device went away"));
    assert_eq!(done.frames, 60 * 480);
    let w = wav::read(&done.path).unwrap();
    assert!(off(&w.data[0], 0, 0.0, 0.6) < 1e-6 && off(&w.data[1], 1, 0.0, 0.6) < 1e-6);
    // One that says nothing and sends nothing more.
    let mut m = mic(48_000, 1);
    m.gone_after = Some(1);
    let one = Channels::Mono(0);
    m.late = Duration::ZERO;
    assert!(Recorder::start(Box::new(mic(48_000, 1)), both, new_file(&d, "x", both).unwrap()).is_err(), "no 2nd");
    drop(Recorder::start(Box::new(m), one, new_file(&d, "Voice-over", one).unwrap()).unwrap());
    assert!(wav::read(&d.join("Voice-over 2.wav")).is_ok(), "dropped, it is a whole file as well");
}
