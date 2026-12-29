//! Decode-ahead, the frame cache and the decoder pool, checked by the frame numbers burned
//! into every picture.
//!
//! The invariant everywhere: a frame handed out is exactly the frame asked for (by number and
//! by picture), within one generation frames come strictly in play direction, and after a new
//! request no frame of an older request is ever handed out.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use splice_media::readahead::Owned;
use splice_media::{
    ColorOverride, DecoderPool, Direction, FrameCache, Matrix, PoolConfig, ReadAhead, SourceId, VideoDecoder,
    VideoFrame, VideoOptions,
};
use splice_testmedia as tm;

fn picture_number(f: &VideoFrame) -> u64 {
    let scale = (1u32 << (f.layout.components[0].depth - 8)) as f64;
    tm::read_index(|x, y| f.sample(0, x, y) as f64 / scale)
}

fn exact(f: &VideoFrame, n: u64, what: &str) {
    assert_eq!(f.frame_number, n, "{what}: number");
    assert_eq!(picture_number(f), n, "{what}: picture");
}

fn long_gop(dir: &Path, name: &str, frames: u32) -> Option<PathBuf> {
    grouped(dir, name, frames, "25")
}

/// H.264 with a keyframe every `group` pictures.
fn grouped(dir: &Path, name: &str, frames: u32, group: &str) -> Option<PathBuf> {
    if !tm::has_encoder("libx264") {
        eprintln!("SKIP: no libx264");
        assert!(std::env::var_os("SPLICE_TEST_REQUIRE_ALL").is_none());
        return None;
    }
    let path = dir.join(name);
    let seconds = frames as f64 / 25.0;
    tm::numbered(
        &path,
        &tm::Numbered {
            rate: "25",
            seconds,
            codec: &[
                "-c:v",
                "libx264",
                "-preset",
                "veryfast",
                "-bf",
                "3",
                "-g",
                group,
                "-x264-params",
                "log-level=error:scenecut=0",
            ],
            ..Default::default()
        },
    );
    Some(path)
}

fn readahead(path: &Path, cache: &Arc<FrameCache>, depth: usize) -> ReadAhead {
    let dec = VideoDecoder::open(path, &VideoOptions { threads: Some(2), ..Default::default() }).unwrap();
    ReadAhead::new(Owned(dec), SourceId::for_path(path).unwrap(), cache.clone(), depth).unwrap()
}

const WAIT: Duration = Duration::from_secs(20);

#[test]
fn readahead_keeps_color_overrides_out_of_other_decoder_caches() {
    let dir = tm::scratch("ra-color-options");
    let Some(file) = long_gop(&dir, "color.mp4", 25) else { return };
    let cache = FrameCache::new(8 << 20);
    let source = SourceId::for_path(&file).unwrap();
    let plain = VideoDecoder::open(&file, &VideoOptions::default()).unwrap();
    assert_eq!(plain.source_id(), Some(source));
    let plain_ra = ReadAhead::for_decoder(Owned(plain), cache.clone(), 2).unwrap();
    let generation = plain_ra.seek(0);
    let plain_frame = plain_ra.wait(generation, 0, WAIT).unwrap();
    assert!(!plain_frame.color.overridden.matrix);
    drop(plain_ra);

    let options = VideoOptions {
        color: ColorOverride { matrix: Some(Matrix::Bt601), ..Default::default() },
        ..Default::default()
    };
    let changed = VideoDecoder::open(&file, &options).unwrap();
    let changed_source = changed.source_id().unwrap();
    assert_ne!(changed_source, source);
    let explicit_ra = ReadAhead::new(Owned(changed), source, cache.clone(), 2).unwrap();
    let generation = explicit_ra.seek(1);
    assert!(explicit_ra.wait(generation, 1, WAIT).unwrap().color.overridden.matrix);
    assert!(cache.contains(changed_source, 1));
    drop(explicit_ra);
    let changed = VideoDecoder::open(&file, &options).unwrap();
    let changed_ra = ReadAhead::for_decoder(Owned(changed), cache.clone(), 2).unwrap();
    let generation = changed_ra.seek(0);
    let changed_frame = changed_ra.wait(generation, 0, WAIT).unwrap();
    assert_eq!(changed_frame.color.matrix, Matrix::Bt601);
    assert!(changed_frame.color.overridden.matrix);
    assert!(cache.contains(source, 0));
    assert!(cache.contains(changed_source, 0));

    let pool = DecoderPool::new(PoolConfig { options: options.clone(), ..Default::default() });
    let pooled = pool.checkout(&file).unwrap();
    assert_eq!(pooled.source_id(), Some(changed_source));
    let pooled_ra = ReadAhead::for_decoder(pooled, cache.clone(), 2).unwrap();
    let generation = pooled_ra.seek(0);
    assert_eq!(pooled_ra.wait(generation, 0, WAIT).unwrap().color.matrix, Matrix::Bt601);

    let custom = SourceId(source.0 ^ 1);
    let plain = VideoDecoder::open(&file, &VideoOptions::default()).unwrap();
    let custom_ra = ReadAhead::new(Owned(plain), custom, cache.clone(), 2).unwrap();
    let generation = custom_ra.seek(2);
    assert!(!custom_ra.wait(generation, 2, WAIT).unwrap().color.overridden.matrix);
    assert!(cache.contains(custom, 2));
    drop(custom_ra);

    let changed = VideoDecoder::open(&file, &options).unwrap();
    let custom_ra = ReadAhead::new(Owned(changed), custom, cache.clone(), 2).unwrap();
    let generation = custom_ra.seek(2);
    assert!(custom_ra.wait(generation, 2, WAIT).unwrap().color.overridden.matrix);
    assert!(cache.contains(SourceId::with_color(custom, &options.color), 2));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn forward_play_hands_out_every_frame_in_order() {
    let dir = tm::scratch("ra-forward");
    let Some(file) = long_gop(&dir, "f.mp4", 150) else { return };
    let cache = FrameCache::new(64 << 20);
    let ra = readahead(&file, &cache, 6);
    let g = ra.play(0, Direction::Forward, 1);
    for n in 0..150 {
        let f = ra.wait(g, n, WAIT).unwrap_or_else(|| panic!("frame {n}: {:?}", ra.last_error()));
        exact(&f, n, "forward");
    }
    let s = ra.stats();
    assert_eq!(s.seeks, 1, "one seek to start, then in order: {s:?}");
    assert!(s.decoded <= 151, "{s:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn reverse_play_decodes_each_gop_once() {
    let dir = tm::scratch("ra-reverse");
    let Some(file) = long_gop(&dir, "r.mp4", 150) else { return };
    // Room for a couple of GOPs of 256×128 4:2:0 (49 KiB each).
    let cache = FrameCache::new(8 << 20);
    let ra = readahead(&file, &cache, 6);
    let g = ra.play(149, Direction::Reverse, 1);
    for n in (0..150).rev() {
        let f = ra.wait(g, n, WAIT).unwrap_or_else(|| {
            panic!(
                "frame {n}: {:?} stats {:?} cached {} queued {}",
                ra.last_error(),
                ra.stats(),
                cache.contains(SourceId::for_path(&file).unwrap(), n),
                ra.queued()
            )
        });
        exact(&f, n, "reverse");
    }
    let s = ra.stats();
    eprintln!("reverse 150 frames: {s:?}, cache {:?}", cache.stats());
    // Six GOPs of 25: each decoded once (plus the frames a seek decodes to land).
    assert!(s.decoded <= 150 + 6 * 4, "each GOP decoded once: {s:?}");
    assert!(s.seeks <= 7, "{s:?}");
    assert!(cache.stats().bytes <= cache.budget());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn shuttle_seek_and_pause_never_hand_out_stale_or_out_of_order_frames() {
    let dir = tm::scratch("ra-jkl");
    let Some(file) = long_gop(&dir, "s.mp4", 250) else { return };
    let cache = FrameCache::new(16 << 20);
    let ra = readahead(&file, &cache, 8);
    // (start, direction, step, frames to take)
    let script: [(u64, Direction, u64, u64); 9] = [
        (10, Direction::Forward, 1, 30),
        (40, Direction::Forward, 2, 20),
        (80, Direction::Forward, 4, 15),
        (140, Direction::Reverse, 1, 30),
        (110, Direction::Reverse, 2, 20),
        (70, Direction::Reverse, 8, 8),
        (200, Direction::Forward, 8, 6),
        (249, Direction::Reverse, 4, 20),
        (0, Direction::Forward, 1, 10),
    ];
    let mut old_generations = Vec::new();
    for (start, dir_, step, count) in script {
        let g = ra.play(start, dir_, step);
        // A stale generation never yields anything.
        for &old in &old_generations {
            assert!(ra.take(old, start).is_none());
            assert!(ra.take_due(old, start, dir_).0.is_none());
        }
        let mut last: Option<u64> = None;
        for k in 0..count {
            let n = match dir_ {
                Direction::Forward => start + k * step,
                Direction::Reverse => start - k * step,
            };
            let f = ra.wait(g, n, WAIT).unwrap_or_else(|| {
                panic!("{dir_:?}×{step} frame {n}: {:?} {:?} queued {}", ra.last_error(), ra.stats(), ra.queued())
            });
            exact(&f, n, &format!("{dir_:?}×{step}"));
            if let Some(l) = last {
                assert!(if dir_ == Direction::Forward { n > l } else { n < l }, "in play direction");
            }
            // Asking again for a frame already handed out gives nothing.
            assert!(ra.take(g, n).is_none(), "frame {n} handed out twice");
            last = Some(n);
        }
        old_generations.push(g);
        // A pause in between (K).
        let p = ra.pause();
        assert!(ra.take_due(p, 0, Direction::Forward).0.is_none());
        old_generations.push(p);
    }
    // Seek: exactly the frame asked for, decoded from the nearest keyframe.
    for n in [3u64, 177, 24, 25, 26, 249, 0] {
        let g = ra.seek(n);
        exact(&ra.wait(g, n, WAIT).unwrap(), n, "seek");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_newest_due_frame_is_handed_out_and_late_ones_are_skipped() {
    let dir = tm::scratch("ra-due");
    let Some(file) = long_gop(&dir, "d.mp4", 100) else { return };
    let cache = FrameCache::new(16 << 20);
    let ra = readahead(&file, &cache, 10);
    let g = ra.play(0, Direction::Forward, 1);
    // Let the queue fill, then ask for frame 6 as if the clock were there already.
    std::thread::sleep(Duration::from_millis(500));
    let (f, skipped) = ra.take_due(g, 6, Direction::Forward);
    let f = f.expect("a due frame");
    exact(&f, 6, "due");
    assert_eq!(skipped, 6, "frames 0..5 were late");
    // Not due yet: nothing.
    assert!(ra.take_due(g, 6, Direction::Forward).0.is_none());
    // Never behind: asking for frame 3 now yields nothing.
    assert!(ra.take(g, 3).is_none());
    let (f, _) = ra.take_due(g, 7, Direction::Forward);
    exact(&f.unwrap(), 7, "next due");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_cache_keeps_to_its_budget_and_serves_repeats() {
    let dir = tm::scratch("cache-budget");
    let Some(file) = long_gop(&dir, "c.mp4", 100) else { return };
    let mut dec = VideoDecoder::open(&file, &VideoOptions::default()).unwrap();
    let src = SourceId::for_path(&file).unwrap();
    let first = dec.seek_frame(0).unwrap();
    let size = first.byte_size();
    let cache = FrameCache::new(size * 10);
    cache.insert(src, &first);
    while let Some(f) = dec.next_frame().unwrap() {
        cache.insert(src, &f);
        assert!(cache.stats().bytes <= size * 10);
    }
    let s = cache.stats();
    assert_eq!(s.frames, 10, "{s:?}");
    // The ten most recent frames are there, exactly.
    for n in 90..100 {
        exact(&cache.get(src, n).unwrap(), n, "cached");
    }
    assert!(cache.get(src, 0).is_none());
    assert_eq!(cache.stats().hits, 10);
    // Another source's frame numbers do not collide.
    assert!(cache.get(SourceId(src.0 ^ 1), 95).is_none());
    // A frame held by the cache keeps the decoder's buffer: no copy was made.
    let a = cache.get(src, 95).unwrap();
    let b = cache.get(src, 95).unwrap();
    assert_eq!(a.cpu().unwrap().buffer_id(), b.cpu().unwrap().buffer_id());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_pool_shares_a_thread_budget_and_reuses_decoders() {
    if !tm::has_encoder("libx264") {
        return;
    }
    let dir = tm::scratch("pool");
    let files: Vec<PathBuf> = (0..12).map(|i| long_gop(&dir, &format!("p{i}.mp4"), 25).unwrap()).collect();
    let pool =
        DecoderPool::new(PoolConfig { max_open: 6, thread_budget: 8, streams: 4, options: VideoOptions::default() });
    // Four at once: two threads each, the budget exactly.
    let held: Vec<_> = files[..4].iter().map(|f| pool.checkout(f).unwrap()).collect();
    assert!(held.iter().all(|d| d.threads() == 2), "{:?}", held.iter().map(|d| d.threads()).collect::<Vec<_>>());
    assert_eq!(pool.stats().threads, 8);
    // A fifth gets one thread: the budget is spent and nothing is idle.
    let fifth = pool.checkout(&files[4]).unwrap();
    assert_eq!(fifth.threads(), 1);
    drop(fifth);
    drop(held);
    // All idle now; opening others closes idle ones to stay within budget and max_open.
    for f in &files {
        let mut d = pool.checkout(f).unwrap();
        exact(&d.seek_frame(12).unwrap(), 12, "pooled");
        let s = pool.stats();
        assert!(s.threads <= 8, "{s:?}");
        assert!(s.open <= 6, "{s:?}");
    }
    let before = pool.stats();
    // The most recent file is still open: handed out again without opening.
    let again = pool.checkout(&files[11]).unwrap();
    assert_eq!(pool.stats().reuses, before.reuses + 1);
    assert_eq!(pool.stats().opens, before.opens);
    drop(again);
    let s = pool.stats();
    eprintln!("pool: {s:?}");
    assert!(s.peak_threads <= 9, "{s:?}");
    assert!(s.evictions >= 6, "{s:?}");
    // A decoder from the pool can drive a read-ahead.
    let cache = FrameCache::new(4 << 20);
    let ra =
        ReadAhead::new(pool.checkout(&files[0]).unwrap(), SourceId::for_path(&files[0]).unwrap(), cache, 4).unwrap();
    let g = ra.play(20, Direction::Reverse, 1);
    for n in (15..=20).rev() {
        exact(&ra.wait(g, n, WAIT).unwrap(), n, "pooled read-ahead");
    }
    drop(ra);
    assert_eq!(pool.stats().checked_out, 0, "the read-ahead returned its decoder");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A decoder that blocks its first use until released, to hold the worker inside a decode.
struct Gated {
    d: VideoDecoder,
    gate: std::sync::Mutex<Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>>,
    /// Uses of the decoder before the one it stops at.
    after: u32,
}

impl std::ops::Deref for Gated {
    type Target = VideoDecoder;
    fn deref(&self) -> &VideoDecoder {
        &self.d
    }
}

impl std::ops::DerefMut for Gated {
    fn deref_mut(&mut self) -> &mut VideoDecoder {
        if self.after > 0 {
            self.after -= 1;
            return &mut self.d;
        }
        if let Some((tx, rx)) = self.gate.get_mut().unwrap().take() {
            tx.send(()).unwrap();
            let _ = rx.recv_timeout(Duration::from_secs(5));
        }
        &mut self.d
    }
}

/// A consumer waiting for a request that is replaced returns at once, not at its timeout
/// (review: cancellation woke the worker's condition variable, not the consumer's).
#[test]
fn a_replaced_request_wakes_its_waiting_consumer() {
    let dir = tm::scratch("ra-cancel");
    let Some(file) = long_gop(&dir, "c.mp4", 50) else { return };
    let d = VideoDecoder::open(&file, &VideoOptions::default()).unwrap();
    let (entered_tx, entered) = std::sync::mpsc::channel();
    let (release, release_rx) = std::sync::mpsc::channel();
    let gated = Gated { d, gate: std::sync::Mutex::new(Some((entered_tx, release_rx))), after: 0 };
    let ra = Arc::new(ReadAhead::new(gated, SourceId::for_path(&file).unwrap(), FrameCache::new(1 << 20), 2).unwrap());
    let g = ra.seek(3);
    entered.recv_timeout(Duration::from_secs(5)).unwrap(); // the worker is inside the decode
    let waited = std::thread::scope(|s| {
        let ra2 = ra.clone();
        let waiter = s.spawn(move || {
            let t = std::time::Instant::now();
            assert!(ra2.wait(g, 3, Duration::from_secs(3)).is_none(), "an obsolete request yields nothing");
            t.elapsed()
        });
        std::thread::sleep(Duration::from_millis(40));
        ra.pause();
        let waited = waiter.join().unwrap();
        release.send(()).unwrap();
        waited
    });
    assert!(waited < Duration::from_millis(1000), "the waiter slept {waited:?} after its request was replaced");
    drop(ra);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// An aborted decoder's blocking calls fail at once, and a pool does not hand it out again.
#[test]
fn an_interrupted_decoder_fails_fast_and_is_not_reused() {
    let dir = tm::scratch("ra-abort");
    let Some(file) = long_gop(&dir, "a.mp4", 50) else { return };
    let pool = DecoderPool::new(PoolConfig::default());
    let mut d = pool.checkout(&file).unwrap();
    d.interrupter().abort();
    let t = std::time::Instant::now();
    let e = d.seek_frame(40).unwrap_err();
    assert!(e.is_fatal(), "{e}");
    assert!(t.elapsed() < Duration::from_secs(2));
    drop(d);
    let fresh = pool.checkout(&file).unwrap();
    assert!(!fresh.interrupter().is_aborted(), "a fresh decoder, not the aborted one");
    assert_eq!(pool.stats().reuses, 0);
    // Closed before the files are removed (Windows cannot delete an open file).
    drop(fresh);
    drop(pool);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A read-ahead that is closed gives its decoder back to the pool, and is slow to end after that (a
/// busy machine). The decoder is somebody else's by then: it is not told to stop.
#[test]
fn a_decoder_that_was_given_back_is_not_interrupted() {
    struct SlowToEnd(Option<splice_media::PooledDecoder>);
    impl std::ops::Deref for SlowToEnd {
        type Target = VideoDecoder;
        fn deref(&self) -> &VideoDecoder {
            self.0.as_ref().unwrap()
        }
    }
    impl std::ops::DerefMut for SlowToEnd {
        fn deref_mut(&mut self) -> &mut VideoDecoder {
            self.0.as_mut().unwrap()
        }
    }
    impl Drop for SlowToEnd {
        fn drop(&mut self) {
            drop(self.0.take());
            std::thread::sleep(Duration::from_millis(400));
        }
    }
    let dir = tm::scratch("given-back");
    let codec = ["-c:v", "prores_ks", "-pix_fmt", "yuv422p10le"];
    let file = tm::numbered(
        &dir.join("g.mov"),
        &tm::Numbered { rate: "25", seconds: 1.0, codec: &codec, ..Default::default() },
    );
    let pool = DecoderPool::new(PoolConfig::default());
    let decoder = SlowToEnd(Some(pool.checkout(&file).unwrap()));
    let ra = ReadAhead::new(decoder, SourceId::for_path(&file).unwrap(), FrameCache::new(1 << 20), 2).unwrap();
    let g = ra.seek(3);
    exact(&ra.wait(g, 3, WAIT).expect("a picture"), 3, "before");
    drop(ra);
    let mut next = pool.checkout(&file).unwrap();
    // (The same decoder, unless the machine was so busy that the worker was interrupted in time.)
    exact(&next.seek_frame(7).expect("the next to use it gets pictures"), 7, "after");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A clip replaced at the same path is never served from the old version's decoder or index:
/// not by reuse of an idle decoder, not by the pool's shared index, not after `clear_idle`
/// (review: the pool kept answering 70 frames for a 59-frame replacement).
#[test]
fn the_pool_notices_a_replaced_file() {
    let dir = tm::scratch("pool-replace");
    let (Some(a), Some(b)) = (long_gop(&dir, "a.mp4", 70), long_gop(&dir, "b.mp4", 59)) else { return };
    let clip = dir.join("clip.mp4");
    std::fs::copy(&a, &clip).unwrap();
    let pool = DecoderPool::new(PoolConfig::default());
    let first = pool.checkout(&clip).unwrap();
    assert_eq!(first.info().frame_count, 70);
    let old_source = first.source_id().unwrap();
    drop(first); // idle now, with the 70-frame index kept for reuse
    // Replaced by rename (a new inode) … (Windows cannot rename over a file a decoder holds
    // open: it is rewritten in place there, a different size and modification time.)
    if cfg!(windows) {
        std::fs::write(&clip, std::fs::read(&b).unwrap()).unwrap();
    } else {
        let tmp = dir.join("tmp.mp4");
        std::fs::copy(&b, &tmp).unwrap();
        std::fs::rename(&tmp, &clip).unwrap();
    }
    let mut second = pool.checkout(&clip).unwrap();
    assert_eq!(second.info().frame_count, 59, "a fresh open of the new version");
    assert_ne!(second.source_id().unwrap(), old_source, "a different frame-cache key");
    exact(&second.seek_frame(58).unwrap(), 58, "new version");
    drop(second);
    // … and in place, over the same inode.
    std::fs::write(&clip, std::fs::read(&a).unwrap()).unwrap();
    assert_eq!(pool.checkout(&clip).unwrap().info().frame_count, 70);
    pool.clear_idle();
    assert_eq!(pool.indexes(), 0, "clear_idle forgets indexes too");
    std::fs::write(&clip, std::fs::read(&b).unwrap()).unwrap();
    assert_eq!(pool.checkout(&clip).unwrap().info().frame_count, 59);
    // Closed before the files are removed (Windows cannot delete an open file).
    drop(pool);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A player that shows a late picture rather than none: the frame due when it comes in time,
/// the newest one before it when it does not, never one that is not due.
#[test]
fn a_late_frame_is_stood_in_for_by_the_newest_one_before_it() {
    let dir = tm::scratch("ra-late");
    let Some(file) = long_gop(&dir, "d.mp4", 50) else { return };
    let ra = readahead(&file, &FrameCache::new(1 << 20), 4);
    let g = ra.play(3, Direction::Forward, 1);
    let due = |n: u64, wait: Duration| ra.wait_due(g, n, Direction::Forward, wait).map(|f| f.number());
    assert_eq!(due(3, WAIT), Some(3));
    // Further than the queue holds: it moves on and the frame itself comes.
    assert_eq!(due(20, WAIT), Some(20));
    while ra.queued() < 4 {
        std::thread::sleep(Duration::from_millis(1));
    }
    // 21..=24 are waiting: 40 is not there, 24 is the newest before it.
    assert_eq!(due(40, Duration::ZERO), Some(24));
    // Asked for a frame behind what was handed out: nothing, at once.
    while ra.queued() < 4 {
        std::thread::sleep(Duration::from_millis(1));
    }
    let t = std::time::Instant::now();
    assert_eq!(due(22, WAIT), None);
    assert!(t.elapsed() < WAIT / 2, "waited for a frame that never comes");
    // Past the end the last one stands, and nothing waits for more.
    assert_eq!(due(49, WAIT), Some(49));
    assert_eq!(due(60, WAIT), None);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A decoder asked for smaller pictures gives the mean of the samples each covers, says what it
/// shows, and never shares a cache entry or a pooled decoder with whole pictures.
#[test]
fn reduced_pictures_are_means_kept_apart_from_whole_ones() {
    let dir = tm::scratch("reduced");
    let file = dir.join("r.mov");
    let args = ["-f", "lavfi", "-i", "testsrc2=s=1922x1082:r=24:d=0.25", "-c:v", "prores_ks", "-profile:v", "0"];
    tm::ffmpeg(&[&args[..], &["-pix_fmt", "yuv422p10le", file.to_str().unwrap()]].concat());
    let open = |reduce| VideoDecoder::open(&file, &VideoOptions { reduce, ..Default::default() }).unwrap();
    let whole = open(0).seek_frame(2).unwrap();
    assert_eq!((whole.halvings, whole.full), (0, (1922, 1082)));
    let mut ids = vec![open(0).source_id().unwrap()];
    for halvings in [1u8, 2] {
        let mut d = open(halvings);
        let f = d.seek_frame(2).unwrap();
        let by = 1u32 << halvings;
        assert_eq!((f.width, f.height), (1922u32.div_ceil(by), 1082u32.div_ceil(by)));
        assert_eq!((f.halvings, f.full, f.color), (halvings, (1922, 1082), whole.color));
        assert_eq!((d.info().width, d.info().height), (1922, 1082), "the file is what it is");
        for plane in 0..3 {
            let (a, b) = (whole.cpu().unwrap().plane(plane).unwrap(), f.cpu().unwrap().plane(plane).unwrap());
            let v = |r: &[u8], x: u32| u32::from(u16::from_le_bytes([r[x as usize * 2], r[x as usize * 2 + 1]]));
            for (x, y) in [(0, 0), (17, 33), (b.width() - 2, b.height() - 2)] {
                let mut sum = 0;
                for (i, j) in (0..by).flat_map(|i| (0..by).map(move |j| (i, j))) {
                    sum += v(a.row((y * by + j).min(a.height() - 1)), (x * by + i).min(a.width() - 1));
                }
                assert_eq!(v(b.row(y), x), (sum + by * by / 2) / (by * by), "plane {plane} at {x},{y}");
            }
        }
        ids.push(d.source_id().unwrap());
    }
    ids.sort_by_key(|i| i.0);
    ids.dedup();
    assert_eq!(ids.len(), 3, "each size has its own cache entries");
    let pool = DecoderPool::new(PoolConfig { thread_budget: 8, streams: 4, ..Default::default() });
    drop(pool.checkout(&file).unwrap());
    assert_eq!(pool.checkout_at(&file, 1).unwrap().seek_frame(0).unwrap().halvings, 1);
    assert_eq!(pool.checkout(&file).unwrap().seek_frame(0).unwrap().halvings, 0);
    // One that plays gets its share of the threads, not a decoder opened with few.
    assert_eq!(pool.checkout_playing(&file, 0, 1).unwrap().threads(), 8);
    // One with alpha stays whole: what is transparent would bleed into what is not.
    let clear = dir.join("alpha.mov");
    let args = ["-f", "lavfi", "-i", "testsrc2=s=1922x1082:r=24:d=0.25,format=yuva444p", "-c:v", "ffv1"];
    tm::ffmpeg(&[&args[..], &["-pix_fmt", "yuva444p", clear.to_str().unwrap()]].concat());
    let f =
        VideoDecoder::open(&clear, &VideoOptions { reduce: 1, ..Default::default() }).unwrap().seek_frame(2).unwrap();
    assert_eq!((f.halvings, (f.width, f.height)), (0, f.full));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Pictures waiting in the queues and those cached keep to one budget together, however many a
/// queue may hold, and a queue told to give back does so and goes on where it was.
#[test]
fn queued_and_cached_pictures_keep_to_one_budget() {
    let dir = tm::scratch("one-budget");
    let Some(file) = long_gop(&dir, "b.mp4", 96) else { return };
    let one = VideoDecoder::open(&file, &VideoOptions::default()).unwrap().seek_frame(0).unwrap().byte_size();
    let cache = FrameCache::new(10 * one);
    let (a, b) = (readahead(&file, &cache, 12), readahead(&file, &cache, 12));
    a.set_limit(6 * one, false);
    b.set_limit(3 * one, false);
    let (ga, gb) = (a.play(0, Direction::Forward, 1), b.play(40, Direction::Forward, 1));
    let full = |r: &ReadAhead| {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while !r.is_ahead() {
            assert!(std::time::Instant::now() < deadline, "the queue fills");
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    };
    full(&a);
    full(&b);
    assert_eq!((a.queued(), b.queued()), (6, 3));
    let held = cache.stats();
    assert_eq!(held.held, 9 * one);
    assert!(held.bytes <= one, "{held:?}");
    // Given back from the end: the next ones are the right ones all the same.
    a.set_limit(2 * one, true);
    assert_eq!((a.queued(), cache.stats().held), (2, 5 * one));
    for n in 0..20 {
        exact(&a.wait(ga, n, std::time::Duration::from_secs(20)).unwrap(), n, "the one given back");
        exact(&b.wait(gb, 40 + n, std::time::Duration::from_secs(20)).unwrap(), 40 + n, "the other");
        let s = cache.stats();
        assert!(s.bytes + s.held <= 10 * one, "{s:?}");
    }
    drop((a, b));
    assert_eq!(cache.stats().held, 0);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Told to give back while its decoder is at work on the next picture: that one is not put
/// after the gap.
#[test]
fn a_queue_cut_short_while_a_picture_is_decoded_has_no_gap() {
    let dir = tm::scratch("ra-trim");
    let Some(file) = long_gop(&dir, "t.mp4", 50) else { return };
    let d = VideoDecoder::open(&file, &VideoOptions::default()).unwrap();
    let (entered_tx, entered) = std::sync::mpsc::channel();
    let (release, release_rx) = std::sync::mpsc::channel();
    let gated = Gated { d, gate: std::sync::Mutex::new(Some((entered_tx, release_rx))), after: 12 };
    let ra = ReadAhead::new(gated, SourceId::for_path(&file).unwrap(), FrameCache::new(64 << 20), 40).unwrap();
    let g = ra.play(0, Direction::Forward, 1);
    entered.recv_timeout(WAIT).unwrap(); // some are queued, and the worker is inside a decode
    assert!(ra.queued() > 2, "{}", ra.queued());
    ra.set_limit(1, true);
    assert_eq!(ra.queued(), 1);
    ra.set_limit(usize::MAX, false);
    release.send(()).unwrap();
    for n in 0..30 {
        exact(&ra.wait(g, n, WAIT).expect("every frame comes"), n, "after the cut");
    }
    drop(ra);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Told to give back what is queued after the last picture was decoded: it does, and makes them
/// again when there is room.
#[test]
fn a_queue_cut_short_at_the_end_of_the_file_gives_back_and_goes_on() {
    let dir = tm::scratch("ra-end");
    let Some(file) = long_gop(&dir, "e.mp4", 50) else { return };
    let one = VideoDecoder::open(&file, &VideoOptions::default()).unwrap().seek_frame(0).unwrap().byte_size();
    for (direction, from) in [(Direction::Forward, 38u64), (Direction::Reverse, 11)] {
        let cache = FrameCache::new(16 * one);
        let ra = readahead(&file, &cache, 40);
        let g = ra.play(from, direction, 1);
        let deadline = std::time::Instant::now() + WAIT;
        while ra.queued() < 12 {
            assert!(std::time::Instant::now() < deadline, "up to the end: {}", ra.queued());
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(cache.stats().held, 12 * one);
        ra.set_limit(0, true);
        assert_eq!((ra.queued(), cache.stats().held), (1, one), "{direction:?}");
        ra.set_limit(usize::MAX, false);
        for k in 0..12 {
            let n = if direction == Direction::Forward { from + k } else { from - k };
            exact(&ra.wait(g, n, WAIT).expect("every frame comes"), n, "after the cut");
        }
        assert!(ra.wait(g, 0, Duration::from_millis(50)).is_none(), "and no more than that");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Backwards with room for fewer pictures than a group has: each time the group is decoded as
/// many are kept as fit, and shown before it is decoded again.
#[test]
fn reverse_play_with_little_room_keeps_what_comes_next() {
    let dir = tm::scratch("ra-tight");
    let Some(file) = long_gop(&dir, "r.mp4", 100) else { return };
    let one = VideoDecoder::open(&file, &VideoOptions::default()).unwrap().seek_frame(0).unwrap().byte_size();
    for room in [5usize, 10] {
        let cache = FrameCache::new(room * one);
        let ra = readahead(&file, &cache, 40);
        ra.set_limit(room * one / 2, false);
        let g = ra.play(99, Direction::Reverse, 1);
        for n in (0..100).rev() {
            exact(&ra.wait(g, n, WAIT).expect("every frame comes"), n, "backwards");
            // Time for its decoder to work ahead, as it has between two pictures.
            std::thread::sleep(Duration::from_millis(4));
            let s = cache.stats();
            assert!(s.bytes + s.held <= room * one, "{s:?}");
        }
        println!("room for {room}: {:?}", ra.stats());
        // A pass is 13 pictures long on average and leaves what the queue does not take.
        let passes = 100 / (room / 2) as u64 + 8;
        let decoded = ra.stats().decoded;
        assert!(decoded < passes * 13, "room for {room}: {decoded} decoded in more than {passes} passes");
    }
    // Two layers share the room: neither pushes out what the other shows next.
    let cache = FrameCache::new(20 * one);
    let layers = [readahead(&file, &cache, 40), readahead(&file, &cache, 40)];
    layers.iter().for_each(|ra| ra.set_limit(5 * one, false));
    let from = [99, 62];
    let g: Vec<u64> = layers.iter().zip(from).map(|(ra, n)| ra.play(n, Direction::Reverse, 1)).collect();
    for k in 0..60 {
        for (i, ra) in layers.iter().enumerate() {
            exact(&ra.wait(g[i], from[i] - k, WAIT).expect("every frame comes"), from[i] - k, "one of two");
        }
        std::thread::sleep(Duration::from_millis(4));
    }
    let decoded: u64 = layers.iter().map(|ra| ra.stats().decoded).sum();
    assert!(decoded < 600, "two layers: {decoded} decoded");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The limit was lowered since the queue filled, and the frame due is none of those in it: they
/// make room for it all the same, and it comes at once.
#[test]
fn a_frame_waited_for_comes_past_a_queue_that_is_over_its_limit() {
    let dir = tm::scratch("ra-over");
    let Some(file) = long_gop(&dir, "o.mp4", 75) else { return };
    let one = VideoDecoder::open(&file, &VideoOptions::default()).unwrap().seek_frame(0).unwrap().byte_size();
    let ra = readahead(&file, &FrameCache::new(64 * one), 40);
    let waits = WAIT;
    for (limit, direction, from, due) in
        [(2, Direction::Forward, 0, 9), (0, Direction::Forward, 0, 9), (2, Direction::Reverse, 70, 61)]
    {
        ra.set_limit(6 * one, false);
        let g = ra.play(from, direction, 1);
        let deadline = std::time::Instant::now() + WAIT;
        while ra.queued() < 6 {
            assert!(std::time::Instant::now() < deadline, "it fills");
            std::thread::sleep(Duration::from_millis(2));
        }
        ra.set_limit(limit * one, false);
        let got = ra.wait_due(g, due, direction, waits).and_then(splice_media::Decoded::picture);
        exact(&got.expect("it comes"), due, "the one due");
        // One that will not come in time: the newest of those passed over, not nothing.
        let far = if direction == Direction::Forward { 74 } else { 0 };
        let late = ra.wait_due(g, far, direction, Duration::from_millis(1)).map(|f| f.number());
        let after = |n: u64| if direction == Direction::Forward { n > due } else { n < due };
        assert!(late.is_none_or(after), "{late:?} after {due}");
    }
    drop(ra);
    let _ = std::fs::remove_dir_all(&dir);
}

/// H.264 of 200 frames with the index at the front and the bytes of frames `from..to` zeroed.
fn damaged(dir: &Path, name: &str, from: usize, to: usize) -> Option<PathBuf> {
    let plain = long_gop(dir, &format!("plain-{name}"), 200)?;
    let file = dir.join(name);
    let s = |p: &Path| p.to_string_lossy().into_owned();
    tm::ffmpeg(&["-i", &s(&plain), "-c", "copy", "-movflags", "+faststart", &s(&file)]);
    tm::zero_packets(&file, &file, from..to);
    Some(file)
}

/// A picture that cannot be decoded is said to be lost at its place, whichever way it plays, and
/// the worker waits there for whoever comes instead of trying all the rest of a damaged stretch.
#[test]
fn a_picture_that_cannot_be_decoded_is_told_at_its_place() {
    let dir = tm::scratch("ra-lost");
    let Some(file) = damaged(&dir, "d.mp4", 50, 175) else { return };
    let mut alone = VideoDecoder::open(&file, &VideoOptions::default()).unwrap();
    let there: Vec<bool> = (0..200).map(|n| alone.seek_frame(n).is_ok()).collect();
    let lost = there.iter().filter(|t| !**t).count();
    assert!((120..=130).contains(&lost), "{lost}");
    for (from, direction, step) in [
        (45, Direction::Forward, 1),
        (100, Direction::Forward, 1),
        (44, Direction::Forward, 3),
        (185, Direction::Reverse, 1),
    ] {
        let ra = readahead(&file, &FrameCache::new(64 << 20), 4);
        let g = ra.play(from, direction, step);
        let mut n = from;
        while n < 200 {
            let got = ra.wait_due(g, n, direction, WAIT).unwrap_or_else(|| panic!("nothing for {n}"));
            assert_eq!((got.number(), got.picture().is_some()), (n, there[n as usize]), "{direction:?} by {step}");
            let tried = ra.stats();
            // (It is at most its queue ahead.)
            let come = n.abs_diff(from) / step + 1;
            assert!(tried.seeks <= 2 * (come + 5), "{n}: {tried:?}");
            let next = if direction == Direction::Forward { Some(n + step) } else { n.checked_sub(step) };
            match next {
                Some(next) if n.abs_diff(from) < 150 => n = next,
                _ => break,
            }
        }
        // Who asks for pictures only is not kept waiting, and gets the good ones.
        let first = (0..200).find(|&n| !there[n]).unwrap() as u64;
        let g = ra.play(first - 1, Direction::Forward, 1);
        exact(&ra.wait(g, first - 1, WAIT).unwrap(), first - 1, "before it");
        let t = std::time::Instant::now();
        assert!(ra.wait(g, first, WAIT).is_none());
        assert!(t.elapsed() < WAIT / 2, "waited for a picture that never comes");
        let g = ra.play(first - 1, Direction::Forward, 1);
        while ra.queued() < 4 {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(ra.take_due(g, first + 1, Direction::Forward).0.map(|f| f.frame_number), Some(first - 1));
        assert_eq!(ra.reached(), Some(first + 1), "what is lost is behind it");
        assert!(ra.failing().is_none(), "damage is no failure to read");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// That the file could not be read for a request that was replaced meanwhile is still known: on a
/// disk that takes long to fail nobody waits for the answer.
#[test]
fn a_failure_is_known_though_nobody_waits_for_it_any_more() {
    let dir = tm::scratch("ra-obsolete");
    let Some(file) = long_gop(&dir, "d.mp4", 200) else { return };
    let d = VideoDecoder::open(&file, &VideoOptions::default()).unwrap();
    d.interrupter().abort();
    let (entered_tx, entered) = std::sync::mpsc::channel();
    let (release, release_rx) = std::sync::mpsc::channel();
    let gated = Gated { d, gate: std::sync::Mutex::new(Some((entered_tx, release_rx))), after: 0 };
    let ra = ReadAhead::new(gated, SourceId::for_path(&file).unwrap(), FrameCache::new(1 << 20), 2).unwrap();
    ra.play(100, Direction::Forward, 1);
    entered.recv_timeout(WAIT).unwrap();
    ra.pause();
    release.send(()).unwrap();
    let t = std::time::Instant::now();
    while ra.failing().is_none() {
        assert!(t.elapsed() < WAIT, "nobody is told");
        std::thread::sleep(Duration::from_millis(1));
    }
    drop(ra);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Among good pictures one that failed is known from the decoder's own word: the group of pictures
/// is not decoded once more to make sure.
#[test]
fn one_damaged_picture_costs_no_second_look() {
    let dir = tm::scratch("ra-one");
    let Some(file) = damaged(&dir, "o.mp4", 60, 61) else { return };
    let ra = readahead(&file, &FrameCache::new(64 << 20), 4);
    let g = ra.play(30, Direction::Forward, 1);
    let mut lost = Vec::new();
    for n in 30..75 {
        match ra.wait_due(g, n, Direction::Forward, WAIT).expect("one or the other") {
            splice_media::Decoded::Picture(f) => exact(&f, n, "a good one"),
            splice_media::Decoded::Lost(n, _) => lost.push(n),
        }
    }
    assert_eq!(lost.len(), 1, "{lost:?}");
    assert_eq!(ra.stats().seeks, 1, "{:?}", ra.stats());
    let _ = std::fs::remove_dir_all(&dir);
}

/// A long group of pictures with a hole in it, or with nothing but its keyframe damaged, is decoded
/// once however many are lost in it: forwards, and backwards from before and after it. What is shown
/// is what there is at rest.
#[test]
fn a_damaged_group_is_decoded_once() {
    let dir = tm::scratch("ra-group");
    let Some(plain) = grouped(&dir, "plain.mp4", 300, "100") else { return };
    let file = dir.join("front.mp4");
    let s = |p: &Path| p.to_string_lossy().into_owned();
    tm::ffmpeg(&["-i", &s(&plain), "-c", "copy", "-movflags", "+faststart", &s(&file)]);
    for (name, damage) in
        [("a keyframe", 100..101), ("a hole", 120..150), ("over a keyframe", 90..130), ("a long hole", 90..170)]
    {
        let bad = dir.join("bad.mp4");
        tm::zero_packets(&file, &bad, damage);
        let mut alone = VideoDecoder::open(&bad, &VideoOptions::default()).unwrap();
        let there: Vec<bool> = (0..300).map(|n| !(85..205).contains(&n) || alone.seek_frame(n).is_ok()).collect();
        let lost = there.iter().filter(|t| !**t).count();
        assert!(lost > 0, "{name}");
        for direction in [Direction::Forward, Direction::Reverse] {
            let ra = readahead(&bad, &FrameCache::new(64 << 20), 4);
            let at = |i: u64| if direction == Direction::Forward { i } else { 299 - i };
            let g = ra.play(at(0), direction, 1);
            for n in (0..300).map(at) {
                let got = ra.wait_due(g, n, direction, WAIT).unwrap_or_else(|| panic!("{name}: nothing for {n}"));
                // (Around a damaged keyframe one can come out after later ones: a seek has passed it
                // then, and backwards, with the whole group there, it is found.)
                let (number, picture) = (got.number(), got.picture());
                let right = |f: &VideoFrame| tm::read_index(|x, y| f.sample(0, x, y) as f64) == n;
                let found = direction == Direction::Reverse && picture.as_ref().is_some_and(right);
                let shown = (number, picture.is_some());
                assert_eq!(shown, (n, there[n as usize] || found), "{name}, {direction:?}");
            }
            let stats = ra.stats();
            assert!(stats.decoded <= 300 && stats.seeks <= 3, "{name}, {direction:?}, {lost} lost: {stats:?}");
        }
        // Also for who begins in the middle of it.
        let first = there.iter().position(|t| !t).unwrap();
        let from = first + there[first..].iter().take_while(|t| !**t).count() / 2;
        let ra = readahead(&bad, &FrameCache::new(64 << 20), 4);
        let g = ra.play(from as u64, Direction::Forward, 1);
        for (n, there) in there.iter().enumerate().skip(from) {
            let got = ra.wait_due(g, n as u64, Direction::Forward, WAIT).unwrap();
            assert_eq!((got.number(), got.picture().is_some()), (n as u64, *there), "{name}, from {from}");
        }
        let stats = ra.stats();
        assert!(stats.decoded <= 300 && stats.seeks <= 2, "{name}, from {from}: {stats:?}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// What is there at rest is there while it plays, both ways, though what is before it is damaged:
/// AV1, whose decoder is late with an error and drops the pictures it is at by then, the more the
/// more threads it has; and open groups, some of whose pictures lean on the damaged group.
#[test]
fn intact_pictures_beside_damage_are_not_told_as_lost() {
    let dir = tm::scratch("ra-beside");
    const AV1: &[&str] = &["-c:v", "libsvtav1", "-preset", "10", "-g", "24", "-crf", "30", "-pix_fmt", "yuv420p"];
    const OPEN: &[&str] = &[
        "-c:v",
        "libx264",
        "-preset",
        "ultrafast",
        "-g",
        "24",
        "-x264-params",
        "log-level=error:open-gop=1:bframes=3:b-pyramid=normal:scenecut=0",
    ];
    for (name, codec, threads, holes) in
        [("AV1", AV1, 20, &[40..46, 66..73, 90..95][..]), ("open groups", OPEN, 2, &[69..95, 71..95, 60..71])]
    {
        if !tm::has_encoder(codec[1]) {
            assert!(std::env::var_os("SPLICE_TEST_REQUIRE_ALL").is_none());
            continue;
        }
        let good = dir.join("good.mp4");
        let extra = ["-movflags", "+faststart"];
        tm::numbered(&good, &tm::Numbered { rate: "24", seconds: 7.0, codec, extra: &extra, ..Default::default() });
        for hole in holes {
            let bad = dir.join("bad.mp4");
            let mut bytes = std::fs::read(&good).unwrap();
            for p in tm::packets(&good).drain(hole.clone()) {
                // (AV1's begin as they should: else its decoder sees at once that they are damaged.)
                let left = if codec == AV1 { p.len() / 2 } else { 0 };
                bytes[p.start + left..p.end].fill(0xaa);
            }
            std::fs::write(&bad, bytes).unwrap();
            let open =
                |threads| VideoDecoder::open(&bad, &VideoOptions { threads: Some(threads), ..Default::default() });
            let mut alone = open(2).unwrap();
            let intact = |f: VideoFrame| picture_number(&f) == f.frame_number;
            let there: Vec<bool> = (0..168).map(|n| alone.seek_frame(n).is_ok_and(intact)).collect();
            assert!(there[..36].iter().chain(&there[120..]).all(|t| *t) && there.contains(&false), "{name}, {hole:?}");
            for direction in [Direction::Forward, Direction::Reverse] {
                let dec = open(threads).unwrap();
                let source = SourceId::for_path(&bad).unwrap();
                let ra = ReadAhead::new(Owned(dec), source, FrameCache::new(64 << 20), 4).unwrap();
                let at = |i: u64| if direction == Direction::Forward { i } else { 167 - i };
                let g = ra.play(at(0), direction, 1);
                let told: Vec<u64> = (0..168)
                    .map(at)
                    .filter(|&n| {
                        let got = ra.wait_due(g, n, direction, WAIT).unwrap_or_else(|| panic!("nothing for {n}"));
                        there[n as usize] && got.picture().is_none()
                    })
                    .collect();
                assert!(told.is_empty(), "{name}, {hole:?} damaged, {direction:?}: {told:?}");
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// One that did not come, and no word from the decoder, is looked for: that something was damaged
/// long before says nothing of it.
#[test]
fn a_gap_far_from_the_damage_is_looked_into() {
    /// Leaves out a picture at its 60th use.
    struct Leaves(VideoDecoder, u32);
    impl std::ops::Deref for Leaves {
        type Target = VideoDecoder;
        fn deref(&self) -> &VideoDecoder {
            &self.0
        }
    }
    impl std::ops::DerefMut for Leaves {
        fn deref_mut(&mut self) -> &mut VideoDecoder {
            self.1 += 1;
            if self.1 == 60 {
                self.0.next_frame().unwrap();
            }
            &mut self.0
        }
    }
    let dir = tm::scratch("ra-gap");
    // (One group of pictures: an error in another says nothing in any case.)
    let (file, Some(plain)) = (dir.join("g.mp4"), grouped(&dir, "plain.mp4", 200, "200")) else { return };
    let s = |p: &Path| p.to_string_lossy().into_owned();
    tm::ffmpeg(&["-i", &s(&plain), "-c", "copy", "-movflags", "+faststart", &s(&file)]);
    tm::zero_packets(&file, &file, 60..61);
    let dec = Leaves(VideoDecoder::open(&file, &VideoOptions::default()).unwrap(), 0);
    let ra = ReadAhead::new(dec, SourceId::for_path(&file).unwrap(), FrameCache::new(64 << 20), 4).unwrap();
    let g = ra.play(50, Direction::Forward, 1);
    let mut lost = Vec::new();
    for n in 50..150 {
        match ra.wait_due(g, n, Direction::Forward, WAIT).expect("one or the other") {
            // (Made from the damaged one, it may look like it.)
            splice_media::Decoded::Picture(f) => assert_eq!(f.frame_number, n),
            splice_media::Decoded::Lost(n, _) => lost.push(n),
        }
    }
    assert!(lost.len() == 1 && (55..65).contains(&lost[0]), "{lost:?}");
    assert_eq!(ra.stats().seeks, 2, "the gap was looked into: {:?}", ra.stats());
    let _ = std::fs::remove_dir_all(&dir);
}

/// That a picture is lost is said of that one only, and of those left out after it when only every
/// fourth is played: who comes later gets the last picture there was before it, if any, and can see
/// how far the decoder is.
#[test]
fn who_comes_after_a_lost_picture_is_not_told_of_it() {
    let dir = tm::scratch("ra-after");
    let Some(file) = damaged(&dir, "a.mp4", 60, 61) else { return };
    let ra = readahead(&file, &FrameCache::new(64 << 20), 4);
    let g = ra.play(50, Direction::Forward, 1);
    let is_lost = |n: &u64| ra.wait_due(g, *n, Direction::Forward, WAIT).unwrap().picture().is_none();
    let lost = (50..75).find(is_lost).unwrap();
    // (From where the lost one is the last of the four queued: the decoder rests there.)
    for (due, shown) in [(0, None), (1, None), (3, None), (4, Some(lost - 4))] {
        let g = ra.play(lost - 12, Direction::Forward, 4);
        while ra.is_coming(g, lost) {
            std::thread::sleep(Duration::from_millis(1));
        }
        let got = ra.wait_due(g, lost + due, Direction::Forward, Duration::ZERO).unwrap();
        assert_eq!((got.number(), got.picture().is_some()), (shown.unwrap_or(lost), shown.is_some()), "{due} after it");
        assert_eq!(ra.reached(), Some(lost));
    }
    drop(ra);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Nobody waits for a decoder whose thread has ended (here: a fault in it).
#[test]
fn a_thread_that_has_ended_is_not_waited_for() {
    struct Broken(VideoDecoder);
    impl std::ops::Deref for Broken {
        type Target = VideoDecoder;
        fn deref(&self) -> &VideoDecoder {
            &self.0
        }
    }
    impl std::ops::DerefMut for Broken {
        fn deref_mut(&mut self) -> &mut VideoDecoder {
            panic!("a fault in the decoder (the test's)")
        }
    }
    let dir = tm::scratch("ra-ended");
    let Some(file) = long_gop(&dir, "e.mp4", 50) else { return };
    let d = Broken(VideoDecoder::open(&file, &VideoOptions::default()).unwrap());
    let ra = ReadAhead::new(d, SourceId::for_path(&file).unwrap(), FrameCache::new(1 << 20), 2).unwrap();
    let g = ra.play(3, Direction::Forward, 1);
    let t = std::time::Instant::now();
    assert!(ra.wait_due(g, 3, Direction::Forward, WAIT).is_none());
    assert!(t.elapsed() < WAIT / 2 && !ra.is_coming(g, 3));
    drop(ra);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A seek to a damaged picture gives up where going further back cannot help: it does not decode
/// the whole film before it.
#[test]
fn a_seek_to_a_damaged_picture_does_not_go_back_to_the_beginning() {
    let dir = tm::scratch("seek-lost");
    // One within a group of pictures, and a keyframe.
    for (i, at) in [160, 175].into_iter().enumerate() {
        let Some(file) = damaged(&dir, &format!("{i}.mp4"), at, at + 1) else { return };
        let mut d = VideoDecoder::open(&file, &VideoOptions::default()).unwrap();
        let mut lost = 0;
        for n in 150..200 {
            match d.seek_frame(n) {
                // (Those after it in its group are made from it and may look like it.)
                Ok(f) => assert_eq!(f.frame_number, n),
                Err(e) => {
                    assert!(matches!(e, splice_media::Error::SeekFailed(_)), "{e}");
                    assert!(d.last_seek.frames_decoded <= 2 * 25, "{n}: {:?}", d.last_seek);
                    let next = d.next_frame().unwrap().unwrap().frame_number;
                    assert_eq!(next, n + 1, "decoding goes on after it");
                    lost += 1;
                }
            }
        }
        assert_eq!(lost, 1);
        // The picture it came to instead is not given to whoever seeks elsewhere next.
        assert!((150..200).any(|n| d.seek_frame(n).is_err()));
        exact(&d.seek_frame(30).unwrap(), 30, "after a seek that failed");
        assert_eq!(d.last_seek.attempts, 1, "{:?}", d.last_seek);
        exact(&d.next_frame().unwrap().unwrap(), 31, "after a seek that failed");
        // One that is not there because the file ends before it.
        let bytes = std::fs::read(&file).unwrap();
        std::fs::write(&file, &bytes[..tm::packets(&file)[170].start]).unwrap();
        let (mut d, mut lost) = (VideoDecoder::open(&file, &VideoOptions::default()).unwrap(), 0);
        for n in 150..200 {
            if d.seek_frame(n).is_err() {
                assert!(d.last_seek.frames_decoded <= 2 * 25, "{n}: {:?}", d.last_seek);
                lost += 1;
            }
        }
        assert!((28..=32).contains(&lost), "{lost}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Pictures in an AVI file have no times: they are counted within their group. One that is lost
/// leaves the group a picture short, and the seek for its last number comes to the next group, whose
/// pictures keep theirs.
#[test]
fn who_comes_after_a_group_one_picture_short_has_its_own_number() {
    let dir = tm::scratch("seek-short");
    let file = dir.join("d.avi");
    let Some(plain) = grouped(&dir, "plain.mp4", 200, "25") else { return };
    tm::ffmpeg(&["-i", &plain.to_string_lossy(), "-c", "copy", &file.to_string_lossy()]);
    tm::zero_packets(&file, &file, 160..161);
    let mut d = VideoDecoder::open(&file, &VideoOptions::default()).unwrap();
    assert_eq!(d.index().numbering, splice_media::Numbering::OutputOrder);
    assert!(matches!(d.seek_frame(174), Err(splice_media::Error::SeekFailed(174))));
    for n in 175..200 {
        let f = d.next_frame().unwrap().unwrap();
        assert_eq!((f.frame_number, tm::read_index(|x, y| f.sample(0, x, y) as f64)), (n, n));
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// FFmpeg has several lines to say about each damaged picture. They are not written, or a damaged
/// clip fills the journal (and on Windows ends a program whose stderr is a pipe); they can be
/// asked for. Looked at from outside, in another process of this program.
#[test]
fn a_damaged_clip_writes_nothing_to_stderr() {
    const NAME: &str = "a_damaged_clip_writes_nothing_to_stderr";
    if let Some(file) = std::env::var_os("SPLICE_TEST_PLAY") {
        let mut d = VideoDecoder::open(file, &VideoOptions::default()).unwrap();
        let mut lost = 0;
        loop {
            match d.next_frame() {
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(_) => lost += 1,
            }
        }
        assert!(lost > 0);
        return;
    }
    let dir = tm::scratch("quiet");
    let Some(file) = damaged(&dir, "q.mp4", 100, 120) else { return };
    let said = |level: Option<&str>| {
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child.args([NAME, "--exact", "--nocapture"]).env("SPLICE_TEST_PLAY", &file).env_remove("SPLICE_FFMPEG_LOG");
        let out = child.envs(level.map(|l| ("SPLICE_FFMPEG_LOG", l))).output().unwrap();
        let said = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(out.status.success(), "{said}");
        said
    };
    assert_eq!(said(None), "");
    assert!(said(Some("error")).contains("h264"));
    let _ = std::fs::remove_dir_all(&dir);
}
