//! The ground truth for frame numbering: FFmpeg's own sequential decode.
//!
//! For each source, the frames the command-line `ffmpeg` decodes in order (raw 4:2:0 bytes,
//! passthrough timing) are frame 0, 1, 2, ... For every one of them, Splice must give the same
//! bytes: decoding in order, by seeking to it (every frame, both directions), and through the
//! decoder pool and read-ahead playing forward, playing in reverse and scrubbing. Sources:
//! MPEG-2 in a program stream with B-pictures (review: 263 of 324 seeks were the wrong
//! picture), H.264 in a program stream, a transport stream cut in the middle of a GOP, open-GOP
//! H.264, variable frame rate, and a MOV cut by stream copy (edit lists).

use std::path::{Path, PathBuf};
use std::time::Duration;

use splice_media::{DecoderPool, Direction, FrameCache, PoolConfig, ReadAhead, VideoDecoder, VideoFrame, VideoOptions};
use splice_testmedia as tm;

const W: usize = 96;
const H: usize = 64;
const FRAME: usize = W * H * 3 / 2;

fn s(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// FFmpeg's sequential decode as raw yuv420p frames.
fn reference(path: &Path) -> Vec<Vec<u8>> {
    let raw = tm::ffmpeg_output(&[
        "-i",
        &s(path),
        "-map",
        "0:v:0",
        "-fps_mode",
        "passthrough",
        "-f",
        "rawvideo",
        "-pix_fmt",
        "yuv420p",
        "-",
    ]);
    assert_eq!(raw.len() % FRAME, 0);
    raw.chunks(FRAME).map(|c| c.to_vec()).collect()
}

/// A decoded yuv420p frame's planes, packed as `rawvideo` would.
fn bytes(f: &VideoFrame) -> Vec<u8> {
    assert_eq!((f.width as usize, f.height as usize), (W, H), "frame {}", f.frame_number);
    let cpu = f.cpu().expect("system memory");
    (0..3).flat_map(|i| cpu.plane(i).unwrap().to_vec()).collect()
}

fn check(name: &str, path: &Path) {
    let truth = reference(path);
    assert!(truth.len() > 20, "{name}: {} reference frames", truth.len());
    let mut dec = VideoDecoder::open(path, &VideoOptions { threads: Some(2), ..Default::default() }).unwrap();
    assert_eq!(dec.info().frame_count, truth.len(), "{name}: indexed frames vs FFmpeg's decode");
    // In order.
    let mut n = 0;
    while let Some(f) = dec.next_frame().unwrap() {
        assert_eq!(f.frame_number, n, "{name}: frame number in order");
        assert!(bytes(&f) == truth[n as usize], "{name}: frame {n} in order differs from FFmpeg's");
        n += 1;
    }
    assert_eq!(n as usize, truth.len(), "{name}: frames decoded in order");
    // Every frame by seeking, forwards and backwards through the file.
    let count = truth.len() as u64;
    let order: Vec<u64> = (0..count).chain((0..count).rev()).collect();
    for &k in &order {
        let f = dec.seek_frame(k).unwrap_or_else(|e| panic!("{name}: seek to {k}: {e}"));
        assert_eq!(f.frame_number, k, "{name}: seek number");
        if bytes(&f) != truth[k as usize] {
            let matches: Vec<usize> = (0..truth.len()).filter(|&i| truth[i] == bytes(&f)).collect();
            panic!("{name}: seek to {k} gave another picture (it is reference frame {matches:?}); {:?}", dec.last_seek);
        }
    }
    // Through the pool and read-ahead: forward from a third in, reverse from the end, scrub.
    let pool = DecoderPool::new(PoolConfig::default());
    let cache = FrameCache::new(64 << 20);
    let ra = ReadAhead::for_decoder(pool.checkout(path).unwrap(), cache.clone(), 6).unwrap();
    let wait = Duration::from_secs(20);
    let g = ra.play(count / 3, Direction::Forward, 1);
    for k in count / 3..count {
        let f = ra.wait(g, k, wait).unwrap_or_else(|| panic!("{name}: forward {k}: {:?}", ra.last_error()));
        assert!(bytes(&f) == truth[k as usize], "{name}: read-ahead forward {k}");
    }
    let g = ra.play(count - 1, Direction::Reverse, 1);
    for k in (0..count).rev() {
        let f = ra.wait(g, k, wait).unwrap_or_else(|| panic!("{name}: reverse {k}: {:?}", ra.last_error()));
        assert!(bytes(&f) == truth[k as usize], "{name}: read-ahead reverse {k}");
    }
    cache.clear();
    let mut rng = tm::Rng::new(count);
    for _ in 0..30 {
        let k = rng.below(count);
        let g = ra.seek(k);
        let f = ra.wait(g, k, wait).unwrap_or_else(|| panic!("{name}: scrub {k}: {:?}", ra.last_error()));
        assert!(bytes(&f) == truth[k as usize], "{name}: scrub {k}");
    }
    eprintln!("{name}: {count} frames exact in order, by {} seeks, forward, reverse and scrubbing", order.len());
}

fn require(encoder: &str) -> bool {
    if tm::has_encoder(encoder) {
        return true;
    }
    eprintln!("SKIP: no {encoder}");
    assert!(std::env::var_os("SPLICE_TEST_REQUIRE_ALL").is_none(), "{encoder} is required");
    false
}

fn make(dir: &Path, name: &str, args: &[&str]) -> PathBuf {
    let out = dir.join(name);
    let mut a = vec!["-f", "lavfi", "-i", "testsrc2=s=96x64:r=25:d=2.8"];
    a.extend_from_slice(args);
    let o = s(&out);
    a.push(&o);
    tm::ffmpeg(&a);
    out
}

#[test]
fn mpeg2_program_stream_with_b_pictures() {
    if !require("mpeg2video") {
        return;
    }
    let dir = tm::scratch("gt-mpeg2-ps");
    let f = make(&dir, "ps.mpg", &["-c:v", "mpeg2video", "-bf", "2", "-f", "mpeg"]);
    check("MPEG-2 PS, B-pictures", &f);
    // Indexed from the decoder's output once, then from the disk cache, identically.
    let cache = std::sync::Arc::new(splice_media::IndexCache::new(dir.join("cache")));
    let options = VideoOptions { index_cache: Some(cache), ..Default::default() };
    let first = VideoDecoder::open(&f, &options).unwrap();
    assert_eq!(first.index().numbering, splice_media::Numbering::Packets);
    assert_eq!(first.index().source, splice_media::IndexSource::DecodePass);
    let mut second = VideoDecoder::open(&f, &options).unwrap();
    assert!(second.index().cached);
    assert_eq!(second.index().packet_pictures, first.index().packet_pictures);
    assert_eq!(second.index().packet_dts, first.index().packet_dts);
    assert_eq!(second.index().pts, first.index().pts);
    let truth = reference(&f);
    for k in [69u64, 14, 24, 0, 37] {
        assert!(bytes(&second.seek_frame(k).unwrap()) == truth[k as usize], "cached index: seek {k}");
    }
    // Closed before the files are removed (Windows cannot delete an open file).
    drop((first, second));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn h264_program_stream() {
    if !require("libx264") {
        return;
    }
    let dir = tm::scratch("gt-h264-ps");
    let f = make(
        &dir,
        "h264.mpg",
        &["-c:v", "libx264", "-bf", "3", "-g", "25", "-x264-params", "log-level=error", "-f", "mpeg"],
    );
    check("H.264 PS", &f);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn transport_stream_started_mid_gop() {
    if !require("libx264") {
        return;
    }
    let dir = tm::scratch("gt-ts-cut");
    // Repeated headers, so a cut stream can still be decoded from its next keyframe.
    let full = make(
        &dir,
        "full.ts",
        &["-c:v", "libx264", "-bf", "2", "-g", "20", "-x264-params", "log-level=error:repeat-headers=1"],
    );
    let data = std::fs::read(&full).unwrap();
    let cut = dir.join("cut.ts");
    let at = (data.len() / 3) / 188 * 188;
    std::fs::write(&cut, &data[at..]).unwrap();
    check("TS cut mid-GOP", &cut);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn open_gop_h264() {
    if !require("libx264") {
        return;
    }
    let dir = tm::scratch("gt-open-gop");
    let f = make(
        &dir,
        "open.mp4",
        &["-c:v", "libx264", "-x264-params", "log-level=error:keyint=24:min-keyint=24:bframes=3:open-gop=1:scenecut=0"],
    );
    check("open GOP", &f);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn variable_frame_rate_and_edit_lists() {
    if !require("libx264") {
        return;
    }
    let dir = tm::scratch("gt-vfr-edit");
    let base =
        make(&dir, "b.mp4", &["-c:v", "libx264", "-g", "16", "-bf", "3", "-x264-params", "log-level=error:scenecut=0"]);
    let vfr = dir.join("vfr.mkv");
    tm::ffmpeg(&[
        "-i",
        &s(&base),
        "-vf",
        "select='mod(n,5)'",
        "-fps_mode",
        "vfr",
        "-c:v",
        "libx264",
        "-x264-params",
        "log-level=error",
        &s(&vfr),
    ]);
    check("VFR", &vfr);
    let edit = dir.join("edit.mov");
    tm::ffmpeg(&["-ss", "0.44", "-i", &s(&base), "-c", "copy", &s(&edit)]);
    check("MOV edit list", &edit);
    std::fs::remove_dir_all(&dir).unwrap();
}
