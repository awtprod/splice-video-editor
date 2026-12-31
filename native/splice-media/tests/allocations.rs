//! Reading a decoded frame's rows makes no allocation (a per-row bounds check that copied the
//! pixel format's name made 6,480 allocations per UHD 4:2:2 frame during playback).
//!
//! Its own test binary, with a counting allocator that only counts on the thread that asks.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use splice_media::{VideoDecoder, VideoOptions};
use splice_testmedia as tm;

struct Counting;

thread_local! {
    static COUNTING: Cell<bool> = const { Cell::new(false) };
    static COUNT: Cell<u64> = const { Cell::new(0) };
}

// SAFETY: every call is forwarded unchanged to the system allocator; the counters are
// const-initialised thread locals, which never allocate.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if COUNTING.with(|c| c.get()) {
            COUNT.with(|c| c.set(c.get() + 1));
        }
        // SAFETY: the caller's layout contract is passed through.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: `ptr` came from `System.alloc` with this layout.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOC: Counting = Counting;

fn allocations<T>(f: impl FnOnce() -> T) -> (T, u64) {
    COUNT.with(|c| c.set(0));
    COUNTING.with(|c| c.set(true));
    let out = f();
    COUNTING.with(|c| c.set(false));
    (out, COUNT.with(|c| c.get()))
}

#[test]
fn reading_rows_does_not_allocate() {
    let dir = tm::scratch("alloc-rows");
    let path = dir.join("p.mov");
    let p = path.to_string_lossy().into_owned();
    tm::ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=s=128x72:r=25:d=0.2",
        "-c:v",
        "prores_ks",
        "-profile:v",
        "3",
        "-pix_fmt",
        "yuv422p10le",
        &p,
    ]);
    let mut dec = VideoDecoder::open(&path, &VideoOptions::default()).unwrap();
    let frame = dec.next_frame().unwrap().unwrap();
    let (sum, n) = allocations(|| {
        let mut sum = 0u64;
        for i in 0..frame.plane_count() {
            let plane = frame.plane(i).unwrap();
            for y in 0..plane.height() {
                sum += plane.row(y).iter().map(|&b| b as u64).sum::<u64>();
            }
        }
        sum
    });
    assert!(sum > 0);
    assert_eq!(n, 0, "allocations while reading {} planes", frame.plane_count());
    drop(dec);
    std::fs::remove_dir_all(&dir).unwrap();
}
