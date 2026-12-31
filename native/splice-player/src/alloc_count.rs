//! Counts heap allocations made through Rust's allocator, for the benchmark's "allocations per
//! frame". FFmpeg allocates through libc directly and is not counted here; its picture buffers
//! are observed instead through buffer identities (`CpuPicture::buffer_id`) and
//! `splice_media::picture_allocations`.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicU64, Ordering};

pub struct Counting;

static COUNT: AtomicU64 = AtomicU64::new(0);
static BYTES: AtomicU64 = AtomicU64::new(0);
/// Allocations of 1 MiB or more: picture-sized.
static LARGE: AtomicU64 = AtomicU64::new(0);

const LARGE_BYTES: usize = 1 << 20;

// SAFETY: every method forwards to the system allocator with the caller's arguments unchanged,
// so it upholds GlobalAlloc's contract exactly as `System` does; the counters are atomics
// updated without allocating.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        COUNT.fetch_add(1, Ordering::Relaxed);
        BYTES.fetch_add(layout.size() as u64, Ordering::Relaxed);
        if layout.size() >= LARGE_BYTES {
            LARGE.fetch_add(1, Ordering::Relaxed);
        }
        // SAFETY: forwarded unchanged; the caller upholds `alloc`'s requirements.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: `ptr` was returned by `alloc`/`realloc` above, i.e. by `System`, with `layout`.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        COUNT.fetch_add(1, Ordering::Relaxed);
        BYTES.fetch_add(layout.size() as u64, Ordering::Relaxed);
        if layout.size() >= LARGE_BYTES {
            LARGE.fetch_add(1, Ordering::Relaxed);
        }
        // SAFETY: forwarded unchanged.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        COUNT.fetch_add(1, Ordering::Relaxed);
        BYTES.fetch_add(new_size as u64, Ordering::Relaxed);
        if new_size >= LARGE_BYTES {
            LARGE.fetch_add(1, Ordering::Relaxed);
        }
        // SAFETY: `ptr` came from this allocator (i.e. `System`) with `layout`; forwarded.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

/// (allocations, bytes, allocations of 1 MiB or more) so far.
#[derive(Clone, Copy, Debug, Default, serde::Serialize)]
pub struct Allocs {
    pub count: u64,
    pub bytes: u64,
    pub large: u64,
}

pub fn snapshot() -> Allocs {
    Allocs {
        count: COUNT.load(Ordering::Relaxed),
        bytes: BYTES.load(Ordering::Relaxed),
        large: LARGE.load(Ordering::Relaxed),
    }
}

impl std::ops::Sub for Allocs {
    type Output = Allocs;
    fn sub(self, o: Allocs) -> Allocs {
        Allocs { count: self.count - o.count, bytes: self.bytes - o.bytes, large: self.large - o.large }
    }
}
