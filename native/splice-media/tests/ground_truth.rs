//! The ground truth for frame numbering: FFmpeg's own sequential decode.
//!
//! For each source, the frames the command-line `ffmpeg` decodes in order (raw 4:2:0 bytes,
//! passthrough timing) are frame 0, 1, 2, ... For every one of them, Splice must give the same
//! bytes: decoding in order, by seeking to it (every frame, both directions), and through the
//! decoder pool and read-ahead playing forward, playing in reverse and scrubbing. Sources:
//! MPEG-2 in a program stream with B-pictures (review: 263 of 324 seeks were the wrong
//! picture), H.264 in a program stream, a transport stream cut in the middle of a GOP, open-GOP
//! H.264, variable frame rate, a MOV cut by stream copy (edit lists), program streams joined end to
//! end, MXF cut short, and transport streams with times missing or a tick back.

use std::path::{Path, PathBuf};
use std::time::Duration;

use splice_media::{DecoderPool, Direction, FrameCache, PoolConfig, ReadAhead, VideoDecoder, VideoFrame, VideoOptions};
use splice_testmedia as tm;

const W: usize = 96;
const H: usize = 64;

fn s(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// FFmpeg's sequential decode as raw frames: yuv420p, or ProRes's yuv422p10le.
fn reference(path: &Path) -> Vec<Vec<u8>> {
    let prores = tm::ffprobe_json(&["-show_streams", &s(path)]).contains("\"prores\"");
    let (format, frame) = if prores { ("yuv422p10le", W * H * 4) } else { ("yuv420p", W * H * 3 / 2) };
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
        format,
        "-",
    ]);
    assert_eq!(raw.len() % frame, 0);
    raw.chunks(frame).map(|c| c.to_vec()).collect()
}

/// A decoded frame's planes, packed as `rawvideo` would.
fn bytes(f: &VideoFrame) -> Vec<u8> {
    assert_eq!((f.width as usize, f.height as usize), (W, H), "frame {}", f.frame_number);
    let cpu = f.cpu().expect("system memory");
    (0..3).flat_map(|i| cpu.plane(i).unwrap().to_vec()).collect()
}

fn check(name: &str, path: &Path) {
    check_but(name, path, 0);
}

/// [`check`], but for the last pictures of a file cut short, of which there is only a piece.
fn check_but(name: &str, path: &Path, broken: usize) {
    let mut truth = reference(path);
    assert!(truth.len() > 20, "{name}: {} reference frames", truth.len());
    let mut dec = VideoDecoder::open(path, &VideoOptions { threads: Some(2), ..Default::default() }).unwrap();
    let whole = dec.info().frame_count - broken;
    assert!(truth.len() >= whole, "{name}: {} of {whole} frames in FFmpeg's decode", truth.len());
    if broken > 0 {
        truth.truncate(whole);
    }
    assert_eq!(whole, truth.len(), "{name}: indexed frames vs FFmpeg's decode");
    // In order.
    let mut n = 0;
    while n < truth.len() as u64
        && let Some(f) = dec.next_frame().unwrap()
    {
        assert_eq!(f.frame_number, n, "{name}: frame number in order");
        assert!(bytes(&f) == truth[n as usize], "{name}: frame {n} in order differs from FFmpeg's");
        n += 1;
    }
    assert_eq!(n as usize, truth.len(), "{name}: frames decoded in order");
    assert!(broken > 0 || dec.next_frame().unwrap().is_none(), "{name}: more frames than FFmpeg's");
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
    assert_eq!(second.index().packet_marks, first.index().packet_marks);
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

/// Discs' files put together, or two takes with `cat`: every time and every decoding time is there
/// twice, and several pictures lie at one place in the file.
#[test]
fn program_streams_joined_end_to_end() {
    if !require("mpeg2video") {
        return;
    }
    let dir = tm::scratch("gt-joined");
    for (name, group) in [("open groups", &["-g", "15"][..]), ("closed groups", &["-g", "12", "-flags", "+cgop"])] {
        let film = |file: &str, look: &str| {
            let codec = ["-vf", look, "-c:v", "mpeg2video", "-q:v", "3", "-bf", "2", "-sc_threshold", "1000000000"];
            std::fs::read(make(&dir, file, &[&codec, group, &["-f", "vob"]].concat())).unwrap()
        };
        let (one, other) = (film("a.vob", "null"), film("b.vob", "negate"));
        let joined = dir.join("joined.vob");
        for (what, parts) in [("two films", [&one, &other]), ("one film twice", [&one, &one])] {
            std::fs::write(&joined, parts.map(|p| &p[..]).concat()).unwrap();
            check(&format!("{what}, {name}"), &joined);
        }
    }
    // Seeks go to the group before the picture's, and do not begin with the film to count: also where
    // the same is there four times, and black, where whole groups of like pictures lie at one place.
    for (look, most) in [("noise=alls=60:allf=t", 36), ("drawbox=t=fill:c=black", 90)] {
        let codec = ["-vf", look, "-c:v", "mpeg2video", "-q:v", "3", "-bf", "2", "-g", "12", "-f", "vob"];
        let joined = dir.join("joined.vob");
        std::fs::write(&joined, std::fs::read(make(&dir, "a.vob", &codec)).unwrap().repeat(4)).unwrap();
        let mut dec = VideoDecoder::open(&joined, &VideoOptions { threads: Some(2), ..Default::default() }).unwrap();
        assert_eq!(dec.info().frame_count, 280);
        for n in 0..280 {
            dec.seek_frame(n).unwrap();
            assert!(dec.last_seek.frames_decoded <= most, "{look}, seek to {n}: {:?}", dec.last_seek);
        }
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A card pulled out before the recorder was done: no index table, and FFmpeg finds a place in the
/// file by guessing from the time.
#[test]
fn mxf_cut_short() {
    let dir = tm::scratch("gt-mxf-cut");
    for (name, codec) in [
        ("ProRes", &["-c:v", "prores_ks", "-pix_fmt", "yuv422p10le"][..]),
        ("MPEG-2, open groups", &["-c:v", "mpeg2video", "-q:v", "2", "-bf", "2", "-g", "15", "-pix_fmt", "yuv420p"]),
        ("MPEG-2, all key", &["-c:v", "mpeg2video", "-q:v", "2", "-g", "1", "-pix_fmt", "yuv420p"]),
    ] {
        if !require(codec[1]) {
            continue;
        }
        // (The pictures grow, as they do in films.)
        let look = ["-vf", "noise=alls=60:allf=t:enable='gte(n,30)'"];
        let whole = make(&dir, "whole.mxf", &[&look, codec].concat());
        check(&format!("{name} in MXF"), &whole);
        let bytes = std::fs::read(&whole).unwrap();
        for share in [6, 9] {
            let cut = dir.join("cut.mxf");
            std::fs::write(&cut, &bytes[..bytes.len() * share / 10]).unwrap();
            check_but(&format!("{name} in MXF, {share} tenths of it"), &cut, 1);
            // (To the place, not up to it from the beginning.)
            let mut dec = VideoDecoder::open(&cut, &VideoOptions { threads: Some(2), ..Default::default() }).unwrap();
            let far = dec.info().frame_count as u64 - 3;
            dec.seek_frame(far).unwrap();
            let decoded = dec.last_seek.frames_decoded;
            assert!(decoded <= 36, "{name}, {share} tenths: {decoded} pictures decoded to reach {far}");
        }
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Rewrites the pictures' times in a transport stream: `new(k, t)` for the picture shown as the
/// `k`-th at `t` (90 kHz, from the first), `None` for no time at all.
fn retime(from: &Path, to: &Path, new: impl Fn(u64, u64) -> Option<u64>) {
    let mut b = std::fs::read(from).unwrap();
    let read = |b: &[u8]| {
        u64::from(b[0] >> 1 & 7) << 30
            | u64::from(b[1]) << 22
            | u64::from(b[2] >> 1) << 15
            | u64::from(b[3]) << 7
            | u64::from(b[4] >> 1)
    };
    let write = |b: &mut [u8], t: u64| {
        b[0] = b[0] & 0xf0 | (t >> 30 << 1) as u8 & 0xe | 1;
        (b[1], b[2]) = ((t >> 22) as u8, (t >> 15 << 1) as u8 | 1);
        (b[3], b[4]) = ((t >> 7) as u8, (t << 1) as u8 | 1);
    };
    // The headers of the video's packets that have a time.
    let heads: Vec<usize> = (0..b.len())
        .step_by(188)
        .filter(|&p| b[p + 1] & 0x40 != 0)
        .map(|p| p + 4 + if b[p + 3] & 0x20 != 0 { b[p + 4] as usize + 1 } else { 0 })
        .filter(|&q| b[q..].starts_with(&[0, 0, 1]) && b[q + 3] & 0xf0 == 0xe0 && b[q + 7] & 0x80 != 0)
        .collect();
    let first = heads.iter().map(|&q| read(&b[q + 9..])).min().unwrap();
    for q in heads {
        let t = read(&b[q + 9..]) - first;
        match new((t + 1800) / 3600, t) {
            Some(t) => write(&mut b[q + 9..], first + t),
            None => {
                b[q + 7] &= 0x3f;
                let end = q + 9 + b[q + 8] as usize;
                b[q + 9..end].fill(0xff);
            }
        }
    }
    std::fs::write(to, b).unwrap();
}

/// What a recorder or a cutter can leave behind: the first pictures without a time, and one whose
/// time is a tick before that of the picture before it.
#[test]
fn transport_stream_with_times_missing_or_a_tick_back() {
    let dir = tm::scratch("gt-ts-times");
    for (name, codec) in [
        ("MPEG-2", &["-c:v", "mpeg2video", "-q:v", "3", "-bf", "2", "-g", "15"][..]),
        ("H.264", &["-c:v", "libx264", "-bf", "2", "-g", "15", "-x264-params", "log-level=error:scenecut=0"]),
    ] {
        if !require(codec[1]) {
            continue;
        }
        let plain = make(&dir, "plain.ts", codec);
        let odd = dir.join("odd.ts");
        retime(&plain, &odd, |k, t| (k >= 6).then_some(t));
        check(&format!("{name}, the first six without a time"), &odd);
        retime(&plain, &odd, |k, t| Some(if k == 40 { t - 3601 } else { t }));
        check(&format!("{name}, one a tick before the one before it"), &odd);
        // (Its times say the order: the file is not decoded from end to end to learn it.)
        retime(&plain, &odd, |k, t| Some(if k == 40 { t + 3300 } else { t }));
        check(&format!("{name}, one late"), &odd);
        let late = VideoDecoder::open(&odd, &VideoOptions::default()).unwrap();
        assert_eq!(late.index().source, splice_media::IndexSource::PacketScan, "{name}, one late");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}
