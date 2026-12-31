//! The on-disk index cache and MXF index tables.
//!
//! * A file seen before opens from the cache with the same index a scan gives, and seeks
//!   exactly with it.
//! * A file replaced in place (same path, same size, its old modification time restored) is
//!   never served the old file's index.
//! * Intra-only MXF opens from the file's index tables, identical to a packet scan.

use std::io::{Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::Arc;

use splice_media::{FrameIndex, IndexCache, IndexSource, VideoDecoder, VideoOptions};
use splice_testmedia as tm;

fn frame_number(f: &splice_media::VideoFrame) -> u64 {
    let scale = (1u32 << (f.layout.components[0].depth - 8)) as f64;
    tm::read_index(|x, y| f.sample(0, x, y) as f64 / scale)
}

fn options(cache: &Arc<IndexCache>) -> VideoOptions {
    VideoOptions { index_cache: Some(cache.clone()), ..Default::default() }
}

fn h264(path: &Path, seconds: f64, gop: &str) {
    tm::numbered(
        path,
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
                gop,
                "-x264-params",
                "log-level=error",
            ],
            ..Default::default()
        },
    );
}

fn require(encoder: &str) -> bool {
    if tm::has_encoder(encoder) {
        return true;
    }
    eprintln!("SKIP: no {encoder}");
    assert!(std::env::var_os("SPLICE_TEST_REQUIRE_ALL").is_none(), "{encoder} is required");
    false
}

/// The same frames and keyframes. Byte positions are compared when both indexes have them
/// (MXF index tables do not give packet positions; seeking there is by timestamp).
fn same_index(a: &FrameIndex, b: &FrameIndex) {
    assert_eq!(a.pts, b.pts, "pts");
    assert_eq!(a.keyframes.len(), b.keyframes.len(), "keyframe count");
    for (x, y) in a.keyframes.iter().zip(&b.keyframes) {
        assert_eq!((x.pts, x.dts, x.decode_index), (y.pts, y.dts, y.decode_index));
        if x.pos >= 0 && y.pos >= 0 {
            assert_eq!(x.pos, y.pos);
        }
    }
    assert_eq!(a.time_base, b.time_base);
    assert_eq!(a.numbering, b.numbering);
    assert_eq!(a.leading_dropped, b.leading_dropped);
}

#[test]
fn a_file_seen_before_opens_from_the_cache_and_seeks_exactly() {
    if !require("libx264") {
        return;
    }
    let dir = tm::scratch("index-cache-hit");
    let file = dir.join("long-gop.mp4");
    h264(&file, 20.0, "250");
    let cache = Arc::new(IndexCache::new(dir.join("cache")));
    let first = VideoDecoder::open(&file, &options(&cache)).unwrap();
    assert!(!first.index().cached);
    assert_eq!(first.index().source, IndexSource::Container);
    assert_eq!((cache.stats().misses, cache.stats().stores), (1, 1));
    let started = std::time::Instant::now();
    let mut second = VideoDecoder::open(&file, &options(&cache)).unwrap();
    let hit_ms = started.elapsed().as_secs_f64() * 1e3;
    assert!(second.index().cached, "the second open uses the cache");
    assert_eq!(cache.stats().hits, 1);
    same_index(first.index(), second.index());
    assert_eq!(second.info().frame_count, 500);
    let mut rng = tm::Rng::new(9);
    for _ in 0..25 {
        let n = rng.below(500);
        let f = second.seek_frame(n).unwrap();
        assert_eq!((f.frame_number, frame_number(&f)), (n, n), "seek to {n} from a cached index");
    }
    eprintln!(
        "20 s long-GOP H.264: scan {:.1} ms, cached open {hit_ms:.1} ms (index load {:.2} ms)",
        first.index().build_time.as_secs_f64() * 1e3,
        second.index().build_time.as_secs_f64() * 1e3
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Overwrites `path` in place (same inode) with `content` and puts its modification time back.
fn replace_in_place(path: &Path, content: &[u8], mtime: std::time::SystemTime) {
    let mut f = std::fs::OpenOptions::new().write(true).open(path).unwrap();
    f.seek(SeekFrom::Start(0)).unwrap();
    f.write_all(content).unwrap();
    f.set_len(content.len() as u64).unwrap();
    f.sync_all().unwrap();
    f.set_modified(mtime).unwrap();
}

#[test]
fn a_file_replaced_in_place_is_never_served_a_stale_index() {
    if !require("libx264") {
        return;
    }
    let dir = tm::scratch("index-cache-replace");
    let a = dir.join("clip.mp4");
    let b = dir.join("other.mp4");
    h264(&a, 8.0, "50");
    // A different, shorter video, padded to exactly the same size (MP4 readers ignore what
    // follows the last box), with the index at the front.
    tm::numbered(
        &b,
        &tm::Numbered {
            rate: "25",
            seconds: 3.0,
            codec: &["-c:v", "libx264", "-preset", "veryfast", "-g", "10", "-x264-params", "log-level=error"],
            extra: &["-movflags", "+faststart"],
            ..Default::default()
        },
    );
    let a_bytes = std::fs::read(&a).unwrap();
    let mut b_bytes = std::fs::read(&b).unwrap();
    assert!(b_bytes.len() <= a_bytes.len(), "the replacement must fit");
    b_bytes.resize(a_bytes.len(), 0);
    let mtime = std::fs::metadata(&a).unwrap().modified().unwrap();
    let cache = Arc::new(IndexCache::new(dir.join("cache")));
    let dec = VideoDecoder::open(&a, &options(&cache)).unwrap();
    assert_eq!(dec.info().frame_count, 200);
    drop(dec);
    assert!(VideoDecoder::open(&a, &options(&cache)).unwrap().index().cached);

    // Same path, same inode, same size, same modification time, different video.
    replace_in_place(&a, &b_bytes, mtime);
    assert_eq!(std::fs::metadata(&a).unwrap().len(), a_bytes.len() as u64);
    assert_eq!(std::fs::metadata(&a).unwrap().modified().unwrap(), mtime);
    let mut dec = VideoDecoder::open(&a, &options(&cache)).unwrap();
    assert!(!dec.index().cached, "a replaced file is scanned again");
    assert_eq!(dec.info().frame_count, 75, "the new file's index");
    for n in [0u64, 37, 74] {
        assert_eq!(frame_number(&dec.seek_frame(n).unwrap()), n);
    }
    // And the new version is cached in its turn.
    assert!(VideoDecoder::open(&a, &options(&cache)).unwrap().index().cached);

    // Unix: a change in the middle only (head and tail blocks, size and modification time all
    // as before) still changes the identity, through the change time no program can set back.
    #[cfg(unix)]
    {
        replace_in_place(&a, &a_bytes, mtime);
        let dec = VideoDecoder::open(&a, &options(&cache)).unwrap();
        assert!(!dec.index().cached);
        assert_eq!(dec.info().frame_count, 200);
        let mut middle = a_bytes.clone();
        let at = middle.len() / 2;
        middle[at] ^= 0xff;
        std::thread::sleep(std::time::Duration::from_millis(20));
        replace_in_place(&a, &middle, mtime);
        assert!(!VideoDecoder::open(&a, &options(&cache)).unwrap().index().cached, "a middle-only change");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_damaged_cache_entry_is_rebuilt() {
    if !require("libx264") {
        return;
    }
    let dir = tm::scratch("index-cache-damage");
    let file = dir.join("clip.mp4");
    h264(&file, 2.0, "25");
    let cache = Arc::new(IndexCache::new(dir.join("cache")));
    VideoDecoder::open(&file, &options(&cache)).unwrap();
    for e in std::fs::read_dir(cache.dir()).unwrap() {
        let p = e.unwrap().path();
        let mut bytes = std::fs::read(&p).unwrap();
        let n = bytes.len();
        bytes[n / 2] ^= 0x55;
        std::fs::write(&p, &bytes).unwrap();
    }
    let dec = VideoDecoder::open(&file, &options(&cache)).unwrap();
    assert!(!dec.index().cached);
    assert_eq!(dec.info().frame_count, 50);
    assert_eq!(cache.stats().rejected, 1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn intra_only_mxf_opens_from_its_index_tables() {
    let dir = tm::scratch("mxf-index");
    let cases: [(&str, &[&str]); 2] = [
        ("dnxhr.mxf", &["-c:v", "dnxhd", "-profile:v", "dnxhr_hq", "-pix_fmt", "yuv422p"]),
        ("prores.mxf", &["-c:v", "prores_ks", "-profile:v", "3"]),
    ];
    for (name, codec) in cases {
        let file = dir.join(name);
        tm::numbered(&file, &tm::Numbered { rate: "25", seconds: 6.0, codec, ..Default::default() });
        let mut dec = VideoDecoder::open(&file, &VideoOptions::default()).unwrap();
        assert_eq!(
            dec.index().source,
            IndexSource::MxfIndexTable,
            "{name}: index from {:?}, {} frames",
            dec.index().source,
            dec.info().frame_count
        );
        let stream = dec.info().stream_index;
        let scanned = FrameIndex::scan(&file, stream, true).unwrap();
        same_index(dec.index(), &scanned);
        assert_eq!(dec.info().frame_count, 150, "{name}");
        let mut rng = tm::Rng::new(4);
        for _ in 0..20 {
            let n = rng.below(150);
            let f = dec.seek_frame(n).unwrap();
            assert_eq!((f.frame_number, frame_number(&f)), (n, n), "{name}: seek to {n}");
        }
        // In order, every frame is the one it claims to be.
        dec.seek_frame(0).unwrap();
        let mut n = 1;
        while let Some(f) = dec.next_frame().unwrap() {
            assert_eq!((f.frame_number, frame_number(&f)), (n, n), "{name}: frame {n} in order");
            n += 1;
        }
        assert_eq!(n, 150);
        eprintln!(
            "{name}: index tables {:.2} ms, packet scan {:.2} ms",
            dec.index().build_time.as_secs_f64() * 1e3,
            scanned.build_time.as_secs_f64() * 1e3
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Every picture of these is a key frame, and the sample table is taken as it is: not that of a
/// file that was cut off (a copy that broke off), which lists pictures that are not there.
#[test]
fn a_cut_off_intra_only_film_has_the_pictures_it_holds() {
    let dir = tm::scratch("cut-off-intra");
    let (whole, cut) = (dir.join("whole.mov"), dir.join("cut.mov"));
    let codec = ["-c:v", "prores_ks", "-profile:v", "0", "-movflags", "faststart"];
    tm::numbered(&whole, &tm::Numbered { rate: "24", seconds: 2.0, codec: &codec, ..Default::default() });
    let dec = VideoDecoder::open(&whole, &VideoOptions::default()).unwrap();
    assert_eq!((dec.index().source, dec.info().frame_count), (IndexSource::Container, 48));
    let bytes = std::fs::read(&whole).unwrap();
    std::fs::write(&cut, &bytes[..bytes.len() / 2]).unwrap();
    let mut dec = VideoDecoder::open(&cut, &VideoOptions::default()).unwrap();
    let n = dec.info().frame_count;
    assert!((15..35).contains(&n), "{n} pictures in half the file");
    assert_eq!(dec.index().source, IndexSource::PacketScan);
    // (The last one may be cut through.)
    let last = n as u64 - 2;
    assert_eq!(frame_number(&dec.seek_frame(last).unwrap()), last);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Lengths in an MXF file that no file can have are no index, not an overflow.
#[test]
fn an_mxf_length_beyond_all_bounds_is_no_index() {
    let dir = tm::scratch("mxf-length");
    let file = dir.join("a.mxf");
    let codec = ["-c:v", "prores_ks", "-profile:v", "0"];
    tm::numbered(&file, &tm::Numbered { rate: "25", seconds: 1.0, codec: &codec, ..Default::default() });
    let mut bytes = std::fs::read(&file).unwrap();
    let n = bytes.len();
    let rip = n - u32::from_be_bytes(bytes[n - 4..].try_into().unwrap()) as usize;
    bytes[rip + 16] = 0x88;
    bytes[rip + 17..rip + 25].fill(0xff);
    std::fs::write(&file, bytes).unwrap();
    let dec = VideoDecoder::open(&file, &VideoOptions::default()).unwrap();
    assert_eq!((dec.index().source, dec.info().frame_count), (IndexSource::PacketScan, 25));
    let _ = std::fs::remove_dir_all(&dir);
}
