//! Regression tests for the PR #32 validation findings: leaks, streams that start mid-GOP,
//! corrupt frames, hostile inputs, mid-stream format changes, frame metadata, untagged colour
//! and the hardware seek fallback.

use std::path::Path;
use std::time::{Duration, Instant};

use splice_media::{
    AudioDecoder, ColorOverride, Error, FieldOrder, InputOptions, Matrix, Rational, ScanType, VideoDecoder, VideoFrame,
    VideoOptions,
};
use splice_testmedia as tm;

fn shown_number(frame: &VideoFrame) -> u64 {
    let depth = frame.layout.components[0].depth as u32;
    let scale = (1u32 << (depth - 8)) as f64;
    tm::read_index(|x, y| frame.sample(0, x, y) as f64 / scale)
}

fn require(encoder: &str) -> bool {
    if tm::has_encoder(encoder) {
        return true;
    }
    assert!(std::env::var_os("SPLICE_TEST_REQUIRE_ALL").is_none(), "test ffmpeg lacks {encoder}");
    eprintln!("SKIP: the test ffmpeg has no {encoder} encoder");
    false
}

fn s(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

#[cfg(target_os = "linux")]
fn rss_bytes() -> u64 {
    let statm = std::fs::read_to_string("/proc/self/statm").unwrap();
    let pages: u64 = statm.split_whitespace().nth(1).unwrap().parse().unwrap();
    pages * 4096
}

#[cfg(target_os = "linux")]
fn open_fds() -> usize {
    std::fs::read_dir("/proc/self/fd").unwrap().count()
}

/// F-LEAK-1: a decoder skipping another stream's packets must not keep them. The source is
/// noisy 640×360 ProRes (about 3 MB of picture packets in 2 s) with 24-bit stereo PCM: each pass
/// of the audio decoder skips every picture packet and each pass of the video decoder skips
/// every PCM packet, so with the leak 40 passes grow by over 100 MB.
#[cfg(target_os = "linux")]
#[test]
fn long_loops_keep_memory_and_descriptors_flat() {
    if !require("prores_ks") {
        return;
    }
    let dir = tm::scratch("leak");
    let path = dir.join("noisy.mov");
    tm::ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=s=640x360:r=24:d=2,noise=alls=40:allf=t",
        "-f",
        "lavfi",
        "-i",
        "sine=r=48000:d=2",
        "-c:v",
        "prores_ks",
        "-profile:v",
        "3",
        "-c:a",
        "pcm_s24le",
        "-ac",
        "2",
        &s(&path),
    ]);
    let mut audio = AudioDecoder::open(&path, None).unwrap();
    let mut video = VideoDecoder::open(&path, &VideoOptions::default()).unwrap();
    let frames = video.info().frame_count as u64;
    let mut baseline = None;
    for pass in 0..40 {
        if pass == 5 {
            baseline = Some((rss_bytes(), open_fds()));
        }
        audio.seek_sample(0).unwrap();
        while audio.next_block().unwrap().is_some() {}
        video.seek_frame(0).unwrap();
        let mut n = 1;
        while let Some(f) = video.next_frame().unwrap() {
            n += 1;
            if f.frame_number % 7 == 3 {
                // A seek now and then, as a player does.
                video.seek_frame((f.frame_number + 5).min(frames - 1)).unwrap();
            }
        }
        assert!(n > 10);
    }
    // Opening and dropping decoders must not leak descriptors either.
    for _ in 0..50 {
        let mut d = VideoDecoder::open(&path, &VideoOptions::default()).unwrap();
        d.seek_frame(frames / 2).unwrap();
        let mut a = AudioDecoder::open(&path, None).unwrap();
        a.next_block().unwrap();
    }
    let (rss0, fds0) = baseline.unwrap();
    let (rss1, fds1) = (rss_bytes(), open_fds());
    eprintln!("RSS {} -> {} MiB, fds {fds0} -> {fds1}", rss0 >> 20, rss1 >> 20);
    // Under AddressSanitizer freed memory sits in quarantine, so RSS is not meaningful there;
    // LeakSanitizer checks the same loop for leaks instead.
    if std::env::var_os("SPLICE_SANITIZER").is_none() {
        assert!(rss1 < rss0 + (64 << 20), "RSS grew from {} to {} MiB", rss0 >> 20, rss1 >> 20);
    }
    assert!(fds1 <= fds0 + 2, "descriptors grew from {fds0} to {fds1}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The first frame ffmpeg itself decodes: its frame number (from the picture) and timestamp.
fn cli_first_frame(path: &Path) -> (u64, i64) {
    let raw = tm::ffmpeg_output(&[
        "-i",
        &s(path),
        "-map",
        "0:v:0",
        "-frames:v",
        "1",
        "-f",
        "rawvideo",
        "-pix_fmt",
        "gray",
        "-",
    ]);
    let number = tm::read_index(|x, y| raw[(y * tm::W + x) as usize] as f64);
    // (-read_intervals counts packets, so decode the whole stream and take the first frame.)
    let out = std::process::Command::new(tm::ffprobe_program())
        .args([
            "-v",
            "quiet",
            "-select_streams",
            "v:0",
            "-show_entries",
            "frame=best_effort_timestamp",
            "-of",
            "csv=p=0",
        ])
        .arg(path)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    // The first line, without the trailing comma some streams' side data adds.
    let pts = text.lines().next().unwrap().split(',').next().unwrap();
    (number, pts.trim().parse().unwrap())
}

fn first_packet_pts(path: &Path, stream: &str) -> i64 {
    let json = tm::ffprobe_json(&[
        "-select_streams",
        stream,
        "-read_intervals",
        "%+#1",
        "-show_entries",
        "packet=pts",
        &s(path),
    ]);
    json.split("\"pts\": ").nth(1).unwrap().split([',', '\n', '}']).next().unwrap().trim().parse().unwrap()
}

/// F-SEEK-1: a transport stream cut at a 188-byte boundary a third of the way in starts in the
/// middle of a GOP. Frame 0 must be the first picture that decodes, every frame must be
/// reachable by seeking, and the audio origin must be that picture (not an undecodable one 2 s
/// earlier). Two cases: closed-GOP H.264 (packets before the first IDR cannot be decoded: the
/// index drops them) and open-GOP MPEG-2 (the B-frames right after the first I, shown before
/// it, reference a picture that is not there and the decoder drops them: only the decode probe
/// at open finds them).
#[test]
fn transport_stream_cut_mid_gop() {
    let x264: &[&str] = &["-c:v", "libx264", "-preset", "veryfast", "-g", "100", "-bf", "2", "-pix_fmt", "yuv420p"];
    let mpeg2: &[&str] = &["-c:v", "mpeg2video", "-g", "25", "-bf", "2", "-q:v", "3", "-pix_fmt", "yuv420p"];
    for (name, encoder, codec) in [("h264", "libx264", x264), ("mpeg2-open-gop", "mpeg2video", mpeg2)] {
        if require(encoder) {
            check_cut_stream(name, codec);
        }
    }
}

fn check_cut_stream(name: &str, codec: &[&str]) {
    let dir = tm::scratch(&format!("midgop-{name}"));
    let video =
        tm::numbered(&dir.join("v.ts"), &tm::Numbered { rate: "25", seconds: 12.0, codec, ..Default::default() });
    let full = dir.join("full.ts");
    tm::ffmpeg(&[
        "-i",
        &s(&video),
        "-f",
        "lavfi",
        "-i",
        "sine=r=48000:d=12",
        "-map",
        "0:v",
        "-map",
        "1:a",
        "-c:v",
        "copy",
        "-c:a",
        "aac",
        "-f",
        "mpegts",
        &s(&full),
    ]);
    let bytes = std::fs::read(&full).unwrap();
    let skip = (bytes.len() / 3) / 188 * 188;
    let cut = dir.join("cut.ts");
    std::fs::write(&cut, &bytes[skip..]).unwrap();

    let mut dec = VideoDecoder::open(&cut, &VideoOptions::default()).unwrap();
    let info = dec.info().clone();
    let (first_number, first_pts) = cli_first_frame(&cut);
    let cli_frames = tm::ffprobe_frame_times(&cut).len();
    eprintln!(
        "{name}: cut at byte {skip}: index {} frames ({} leading packets dropped), CLI decodes {cli_frames} from picture {first_number}",
        info.frame_count,
        dec.index().leading_dropped
    );
    assert!(dec.index().leading_dropped > 0, "{name}: the cut must start mid-GOP for this test to mean anything");
    assert_eq!(info.frame_count, cli_frames, "{name}: index counts only decodable frames");
    assert_eq!(info.start.pts, first_pts, "{name}: origin is the first decodable picture");

    for i in 0..info.frame_count as u64 {
        let f = dec.next_frame().unwrap().unwrap_or_else(|| panic!("{name}: ended at {i}"));
        assert_eq!(f.frame_number, i);
        assert_eq!(shown_number(&f), first_number + i, "{name}: picture of frame {i}");
    }
    let mut rng = tm::Rng::new(7);
    let mut targets: Vec<u64> = (0..60).collect();
    targets.extend((0..60).map(|_| rng.below(info.frame_count as u64)));
    for t in targets {
        let f = dec.seek_frame(t).unwrap_or_else(|e| panic!("{name}: seek {t}: {e}"));
        assert_eq!((f.frame_number, shown_number(&f)), (t, first_number + t), "{name}: seek {t}");
    }

    // A/V: the audio is placed against the first decodable picture.
    let audio = AudioDecoder::open(&cut, Some(info.start)).unwrap();
    let audio_start = first_packet_pts(&cut, "a:0");
    let expected = (audio_start - first_pts) as f64 / 90000.0;
    let got = audio.info().start_offset as f64 / 48000.0;
    eprintln!("{name}: audio starts {got:.4} s after the picture (packets say {expected:.4} s)");
    assert!((got - expected).abs() < 0.03, "{name}: audio offset {got} s, expected {expected} s");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The error model: one corrupt frame is a per-frame error, and decoding continues with the
/// next frame, correctly numbered.
#[test]
fn a_corrupt_frame_is_a_per_frame_error() {
    if !require("prores_ks") {
        return;
    }
    let dir = tm::scratch("corrupt");
    let path = tm::numbered(
        &dir.join("p.mov"),
        &tm::Numbered { seconds: 1.0, codec: &["-c:v", "prores_ks", "-profile:v", "3"], ..Default::default() },
    );
    let probe = std::process::Command::new(tm::ffprobe_program())
        .args(["-v", "error", "-select_streams", "v:0", "-show_entries", "packet=pos", "-of", "csv=p=0", &s(&path)])
        .output()
        .unwrap();
    let positions: Vec<usize> =
        String::from_utf8_lossy(&probe.stdout).lines().filter_map(|l| l.trim().parse().ok()).collect();
    let mut bytes = std::fs::read(&path).unwrap();
    // Frame 5's header after the size and 'icpf': garbage dimensions and header size.
    let at = positions[5] + 8;
    bytes[at..at + 20].fill(0xff);
    std::fs::write(&path, &bytes).unwrap();

    let mut dec = VideoDecoder::open(&path, &VideoOptions::default()).unwrap();
    let mut got = Vec::new();
    let mut errors = 0;
    loop {
        match dec.next_frame() {
            Ok(Some(f)) => {
                assert_eq!(shown_number(&f), f.frame_number);
                got.push(f.frame_number);
            }
            Ok(None) => break,
            Err(e) => {
                assert!(!e.is_fatal(), "a corrupt frame must not be fatal: {e}");
                errors += 1;
                assert!(errors < 5, "too many errors");
            }
        }
    }
    eprintln!("decoded {} frames, {errors} per-frame error(s)", got.len());
    assert_eq!(errors, 1);
    assert_eq!(got, (0..24).filter(|&n| n != 5).collect::<Vec<_>>());
    // Seeking to a good frame still works, and seeking to the bad one fails without breaking
    // the decoder.
    assert_eq!(shown_number(&dec.seek_frame(9).unwrap()), 9);
    assert!(dec.seek_frame(5).is_err());
    assert_eq!(shown_number(&dec.seek_frame(6).unwrap()), 6);
    let _ = std::fs::remove_dir_all(&dir);
}

/// F-ROBUST-1: FIFOs, directories and network references are refused quickly, and the I/O
/// deadline aborts FFmpeg calls.
#[test]
fn hostile_inputs_are_refused() {
    let dir = tm::scratch("hostile");
    let options = VideoOptions::default();
    // A directory.
    let started = Instant::now();
    assert!(matches!(VideoDecoder::open(&dir, &options), Err(Error::NotAFile(_))));
    // A FIFO with no writer: opening it would block forever in open(2).
    #[cfg(unix)]
    {
        let fifo = dir.join("pipe.mov");
        let status = std::process::Command::new("mkfifo").arg(&fifo).status().unwrap();
        assert!(status.success());
        assert!(matches!(VideoDecoder::open(&fifo, &options), Err(Error::NotAFile(_))));
        assert!(matches!(AudioDecoder::open(&fifo, None), Err(Error::NotAFile(_))));
    }
    // Missing file.
    assert!(matches!(VideoDecoder::open(dir.join("missing.mov"), &options), Err(Error::Io(..))));
    // A playlist and a concat script that point at the network: the protocol whitelist
    // refuses the nested opens, so nothing connects to the listener (an ephemeral local port).
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let short = VideoOptions {
        input: InputOptions { io_timeout: Duration::from_secs(3), ..Default::default() },
        ..Default::default()
    };
    let hls = dir.join("list.m3u8");
    std::fs::write(
        &hls,
        format!("#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXTINF:2.0,\nhttp://127.0.0.1:{port}/seg0.ts\n#EXT-X-ENDLIST\n"),
    )
    .unwrap();
    assert!(VideoDecoder::open(&hls, &short).is_err());
    let concat = dir.join("list.ffconcat");
    std::fs::write(&concat, format!("ffconcat version 1.0\nfile 'http://127.0.0.1:{port}/a.mov'\n")).unwrap();
    assert!(VideoDecoder::open(&concat, &short).is_err());
    let tcp = dir.join("tcp.ffconcat");
    std::fs::write(&tcp, format!("ffconcat version 1.0\nfile 'tcp://127.0.0.1:{port}'\n")).unwrap();
    assert!(VideoDecoder::open(&tcp, &short).is_err());
    assert!(
        matches!(listener.accept(), Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock),
        "a media file made Splice open a network connection"
    );
    if tm::has_encoder("prores_ks") {
        // A file whose name looks like a protocol is still read as a file (":" is not allowed
        // in Windows file names).
        let name = if cfg!(windows) { "plain.mov" } else { "http:odd.mov" };
        let odd = dir.join(name);
        tm::numbered(&odd, &tm::Numbered { seconds: 0.5, codec: &["-c:v", "prores_ks"], ..Default::default() });
        let mut d = VideoDecoder::open(&odd, &options).unwrap();
        assert_eq!(shown_number(&d.seek_frame(3).unwrap()), 3);
        // The deadline: with no time at all, the open is interrupted.
        let none = VideoOptions { input: InputOptions { io_timeout: Duration::ZERO, ..Default::default() }, ..options };
        assert!(matches!(VideoDecoder::open(&odd, &none), Err(Error::TimedOut)), "zero deadline");
    }
    assert!(started.elapsed() < Duration::from_secs(20), "refusals must be quick");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A transport stream that changes size and pixel format mid-way: frames carry their own
/// format and `info()` follows it.
#[test]
fn mid_stream_format_change_is_reported() {
    if !require("libx264") {
        return;
    }
    let dir = tm::scratch("fmtchange");
    let mut joined = Vec::new();
    for (i, (size, pix, profile)) in
        [("256x128", "yuv420p", "high"), ("512x256", "yuv422p10le", "high422"), ("256x128", "yuv420p", "high")]
            .iter()
            .enumerate()
    {
        let seg = dir.join(format!("s{i}.ts"));
        tm::ffmpeg(&[
            "-f",
            "lavfi",
            "-i",
            &format!("testsrc2=s={size}:r=25:d=1"),
            "-c:v",
            "libx264",
            "-profile:v",
            profile,
            "-pix_fmt",
            pix,
            "-g",
            "25",
            "-output_ts_offset",
            &format!("{}", i),
            "-f",
            "mpegts",
            &s(&seg),
        ]);
        joined.extend(std::fs::read(&seg).unwrap());
    }
    let path = dir.join("joined.ts");
    std::fs::write(&path, &joined).unwrap();
    let mut dec = VideoDecoder::open(&path, &VideoOptions::default()).unwrap();
    assert_eq!((dec.info().width, dec.info().height), (256, 128));
    let mut sizes = Vec::new();
    while let Some(f) = dec.next_frame().unwrap() {
        assert_eq!((dec.info().width, dec.info().height), (f.width, f.height), "info follows the frame");
        if sizes.last() != Some(&(f.width, f.height, f.decoded_format.clone())) {
            sizes.push((f.width, f.height, f.decoded_format.clone()));
        }
    }
    eprintln!("formats: {sizes:?}, changes {}", dec.info().format_changes);
    assert_eq!(sizes.len(), 3, "{sizes:?}");
    assert_eq!((sizes[1].0, sizes[1].1, sizes[1].2.as_str()), (512, 256, "yuv422p10le"));
    assert_eq!(dec.info().format_changes, 2);
    let f = dec.seek_frame(30).unwrap();
    assert_eq!((f.width, f.height, dec.info().pix_fmt.as_str()), (512, 256, "yuv422p10le"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// F-API-FIELD: MBAFF H.264 is reported as interlaced frames with their field order;
/// field-coded HEVC as single fields, and the stream says so.
#[test]
fn interlaced_and_field_coded_sources_say_so() {
    let dir = tm::scratch("fields");
    if require("libx264") {
        let path = dir.join("mbaff.ts");
        tm::ffmpeg(&[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=s=720x576:r=25:d=1",
            "-vf",
            "setfield=tff",
            "-flags",
            "+ildct+ilme",
            "-c:v",
            "libx264",
            "-x264-params",
            "tff=1",
            "-pix_fmt",
            "yuv420p",
            &s(&path),
        ]);
        let mut dec = VideoDecoder::open(&path, &VideoOptions::default()).unwrap();
        assert!(!dec.info().field_coded);
        assert_eq!(dec.info().field_order, Some(FieldOrder::TopFirst));
        let f = dec.next_frame().unwrap().unwrap();
        assert_eq!((f.scan, f.height), (ScanType::Interlaced(FieldOrder::TopFirst), 576));
    }
    if require("libx265") {
        let path = dir.join("fields.ts");
        tm::ffmpeg(&[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=s=720x576:r=25:d=1",
            "-vf",
            "setfield=tff,separatefields",
            "-c:v",
            "libx265",
            "-x265-params",
            "interlace=tff:log-level=error",
            &s(&path),
        ]);
        let mut dec = VideoDecoder::open(&path, &VideoOptions::default()).unwrap();
        let info = dec.info().clone();
        assert!(info.field_coded, "field-coded HEVC must be reported");
        assert_eq!(info.frame_count, 50, "one index entry per field");
        let a = dec.next_frame().unwrap().unwrap();
        let b = dec.next_frame().unwrap().unwrap();
        assert_eq!(a.height, 288);
        assert_eq!((a.scan, b.scan), (ScanType::Field { top: true }, ScanType::Field { top: false }));
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Sample aspect ratio, rotation, timecode and frame duration from the container; HDR static
/// metadata from the bitstream.
#[test]
fn frame_metadata_is_reported() {
    let dir = tm::scratch("meta");
    if require("prores_ks") {
        let plain = tm::numbered(
            &dir.join("p.mov"),
            &tm::Numbered {
                seconds: 1.0,
                codec: &["-c:v", "prores_ks", "-aspect", "8:3"],
                extra: &["-timecode", "01:00:00:12"],
                ..Default::default()
            },
        );
        let rotated = dir.join("r.mov");
        tm::ffmpeg(&["-display_rotation", "90", "-i", &s(&plain), "-c", "copy", &s(&rotated)]);
        let mut dec = VideoDecoder::open(&rotated, &VideoOptions::default()).unwrap();
        let info = dec.info().clone();
        // (Of the picture as it is shown, which is what the decoder gives.)
        assert_eq!((info.width, info.height, info.sample_aspect_ratio), (128, 256, Rational::new(3, 4)));
        assert_eq!((info.stored.rotation_ccw, info.orientation), (90.0, Default::default()));
        let tc = info.timecode.clone().expect("timecode");
        assert_eq!((tc.hours, tc.minutes, tc.seconds, tc.frames, tc.drop_frame), (1, 0, 0, 12, false));
        assert_eq!(info.frame_rate, Rational::new(24, 1));
        let f = dec.next_frame().unwrap().unwrap();
        assert_eq!((f.width, f.height, f.sample_aspect_ratio), (128, 256, Rational::new(3, 4)));
        assert_eq!(f.orientation, Default::default());
        assert_eq!(f.duration_time(), Rational::new(1, 24).unwrap());
        assert_eq!(f.scan, ScanType::Progressive);
        let last = dec.seek_frame(info.frame_count as u64 - 1).unwrap();
        assert_eq!(last.duration_time(), Rational::new(1, 24).unwrap(), "the last frame too");
        assert_eq!(last.time, Rational::new(23, 24).unwrap());
    }
    if require("libx265") {
        let hdr = dir.join("hdr.mp4");
        tm::ffmpeg(&[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=s=256x128:r=24:d=0.5",
            "-c:v",
            "libx265",
            "-pix_fmt",
            "yuv420p10le",
            "-x265-params",
            "log-level=error:hdr10=1:colorprim=bt2020:transfer=smpte2084:colormatrix=bt2020nc:\
             master-display=G(13250,34500)B(7500,3000)R(34000,16000)WP(15635,16450)L(10000000,1):max-cll=1000,400",
            &s(&hdr),
        ]);
        let mut dec = VideoDecoder::open(&hdr, &VideoOptions::default()).unwrap();
        let f = dec.next_frame().unwrap().unwrap();
        let m = f.mastering_display.expect("mastering display metadata");
        assert_eq!(m.max_luminance, Rational::new(1000, 1));
        assert_eq!(m.min_luminance, Rational::new(1, 10000));
        let p = m.primaries.unwrap();
        assert_eq!(p[0][0], Rational::new(34000, 50000).unwrap(), "red x");
        let c = f.content_light.expect("content light level");
        assert_eq!((c.max_cll, c.max_fall), (1000, 400));
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Untagged sources follow the industry rule (BT.709 from 720 lines, BT.601 below), marked as
/// guesses; the per-source override replaces both tags and guesses.
#[test]
fn untagged_colour_follows_the_height_rule_and_the_override() {
    let dir = tm::scratch("untagged");
    for (size, expected) in [("720x576", Matrix::Bt601), ("1280x536", Matrix::Bt601), ("1280x720", Matrix::Bt709)] {
        let path = dir.join(format!("u{size}.mkv"));
        tm::ffmpeg(&[
            "-f",
            "lavfi",
            "-i",
            &format!("color=gray:s={size}:r=25:d=0.2"),
            "-c:v",
            "ffv1",
            "-pix_fmt",
            "yuv420p",
            &s(&path),
        ]);
        let mut dec = VideoDecoder::open(&path, &VideoOptions::default()).unwrap();
        let f = dec.next_frame().unwrap().unwrap();
        assert_eq!(f.color.matrix, expected, "{size}");
        assert!(f.color.guessed.matrix, "{size}: untagged must be marked as a guess");
        let reference = VideoOptions {
            color: ColorOverride { matrix: Some(Matrix::Bt601), ..Default::default() },
            ..Default::default()
        };
        let mut dec = VideoDecoder::open(&path, &reference).unwrap();
        let f = dec.next_frame().unwrap().unwrap();
        assert_eq!(f.color.matrix, Matrix::Bt601, "{size} with the reference-app override");
        assert!(f.color.overridden.matrix && !f.color.guessed.matrix);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// F-HW-1: a hardware decode error during a seek never fails the seek: it is retried from an
/// earlier keyframe, then completed in software. Runs where VAAPI works (`sudo -g render` on
/// the Intel host); `SPLICE_TEST_HW=vaapi` makes a missing VAAPI a failure instead of a skip.
#[cfg(target_os = "linux")]
#[test]
fn hardware_seek_errors_fall_back() {
    use splice_media::{DecoderKind, HwApi, HwPreference};
    if !require("libx265") {
        return;
    }
    let dir = tm::scratch("hwseek");
    let path = tm::numbered(
        &dir.join("hevc.mp4"),
        &tm::Numbered {
            rate: "24000/1001",
            seconds: 25.0,
            codec: &[
                "-c:v",
                "libx265",
                "-pix_fmt",
                "yuv420p10le",
                "-x265-params",
                "keyint=240:min-keyint=24:bframes=4:open-gop=1:log-level=error",
            ],
            ..Default::default()
        },
    );
    let options = VideoOptions {
        hw: HwPreference::Api(HwApi::Vaapi, std::env::var("SPLICE_VAAPI_DEVICE").ok()),
        ..Default::default()
    };
    let mut dec = VideoDecoder::open(&path, &options).unwrap();
    if dec.hw_status().active.is_none() {
        assert!(std::env::var("SPLICE_TEST_HW").as_deref() != Ok("vaapi"), "VAAPI required: {:?}", dec.hw_status());
        eprintln!("SKIP: no VAAPI ({:?})", dec.hw_status());
        return;
    }
    let n = dec.info().frame_count as u64;
    let mut rng = tm::Rng::new(4242);
    let mut targets: Vec<u64> = vec![0, n - 1, 350, 505];
    targets.extend((0..120).map(|_| rng.below(n)));
    for &t in &targets {
        let f = dec.seek_frame(t).unwrap_or_else(|e| panic!("seek {t}: {e}"));
        assert_eq!((f.frame_number, shown_number(&f)), (t, t), "seek {t}");
    }
    eprintln!("{} seeks exact, {} completed in software", targets.len(), dec.hw_status().software_seeks);
    // Force the driver failure: the first attempt and the retry fail, software completes it,
    // and the frames after the seek keep coming.
    dec.inject_hardware_errors(1000);
    let f = dec.seek_frame(400).unwrap();
    assert_eq!((f.frame_number, shown_number(&f), f.decoder), (400, 400, DecoderKind::Software));
    assert!(dec.last_seek.software_fallback);
    let g = dec.next_frame().unwrap().unwrap();
    assert_eq!(shown_number(&g), 401);
    // The next seek goes back to the hardware decoder.
    dec.inject_hardware_errors(0);
    let h = dec.seek_frame(100).unwrap();
    assert_eq!((shown_number(&h), h.decoder), (100, DecoderKind::Hardware(HwApi::Vaapi)));
    // One injected failure: the retry from an earlier keyframe succeeds in hardware.
    dec.inject_hardware_errors(1);
    let k = dec.seek_frame(300).unwrap();
    assert_eq!((shown_number(&k), k.decoder), (300, DecoderKind::Hardware(HwApi::Vaapi)));
    assert!(!dec.last_seek.software_fallback);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A long-GOP MOV cut by stream copy at 2.3 s: the edit list starts after a keyframe whose
/// packets are flagged discard. Those discarded packets make the frames after them decodable,
/// so nothing shown may be dropped (the index must keep every frame ffmpeg shows).
#[test]
fn stream_copy_trim_keeps_every_shown_frame() {
    if !require("libx264") {
        return;
    }
    let dir = tm::scratch("trim");
    let src = tm::numbered(
        &dir.join("src.mov"),
        &tm::Numbered {
            rate: "24000/1001",
            seconds: 12.0,
            codec: &["-c:v", "libx264", "-preset", "veryfast", "-g", "96", "-bf", "3", "-pix_fmt", "yuv420p"],
            ..Default::default()
        },
    );
    let trimmed = dir.join("trimmed.mov");
    tm::ffmpeg(&["-ss", "2.3", "-i", &s(&src), "-c", "copy", &s(&trimmed)]);
    let mut dec = VideoDecoder::open(&trimmed, &VideoOptions::default()).unwrap();
    let cli_frames = tm::ffprobe_frame_times(&trimmed).len();
    let (first_number, _) = cli_first_frame(&trimmed);
    assert_eq!(dec.info().frame_count, cli_frames);
    for i in 0..cli_frames as u64 {
        let f = dec.next_frame().unwrap().unwrap();
        assert_eq!(shown_number(&f), first_number + i, "frame {i}");
    }
    for t in [0u64, 1, 50, cli_frames as u64 - 1] {
        assert_eq!(shown_number(&dec.seek_frame(t).unwrap()), first_number + t, "seek {t}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// An H.264 MPEG program stream whose packets after the first carry no timestamp (what
/// FFmpeg's PS muxer writes for tiny pictures that share a pack): every picture FFmpeg decodes
/// is indexed and reachable, in order and by seeking. (Found while testing the LGPL FFmpeg
/// build: the index used to report one frame of three.)
#[test]
fn program_stream_with_timestamps_on_the_first_packet_only() {
    if !tm::has_encoder("libx264") {
        assert!(std::env::var_os("SPLICE_TEST_REQUIRE_ALL").is_none(), "libx264 is required");
        return;
    }
    let dir = tm::scratch("ps-untimed");
    // The fixture of native/ffmpeg/tests/generate.py: three 64×64 pictures.
    let tiny = dir.join("h264.mpg");
    tm::ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "color=s=64x64:r=25",
        "-frames:v",
        "3",
        "-c:v",
        "libx264",
        "-threads",
        "1",
        "-f",
        "mpeg",
        "-fflags",
        "+bitexact",
        &tiny.to_string_lossy(),
    ]);
    let mut dec = VideoDecoder::open(&tiny, &VideoOptions::default()).unwrap();
    assert!(dec.index().missing_timestamps > 0, "the fixture has untimed packets");
    assert_eq!(dec.info().frame_count, 3, "every picture FFmpeg decodes is indexed");
    let mut n = 0;
    while let Some(f) = dec.next_frame().unwrap() {
        assert_eq!(f.frame_number, n);
        assert_eq!(f.duration, 3600, "one 25 fps frame in the 90 kHz time base");
        n += 1;
    }
    assert_eq!(n, 3);
    for k in [2u64, 0, 1] {
        assert_eq!(dec.seek_frame(k).unwrap().frame_number, k);
    }
    // A longer one, numbered by its pictures: whatever timestamps the muxer writes, every
    // frame is the one it claims to be, in order and after seeks.
    let long = dir.join("numbered.mpg");
    tm::numbered(
        &long,
        &tm::Numbered {
            rate: "25",
            seconds: 4.0,
            codec: &["-c:v", "libx264", "-g", "25", "-bf", "2", "-x264-params", "log-level=error"],
            extra: &["-f", "mpeg"],
            ..Default::default()
        },
    );
    let mut dec = VideoDecoder::open(&long, &VideoOptions::default()).unwrap();
    assert_eq!(dec.info().frame_count, 100);
    let mut n = 0;
    while let Some(f) = dec.next_frame().unwrap() {
        assert_eq!((f.frame_number, shown_number(&f)), (n, n), "in order");
        n += 1;
    }
    assert_eq!(n, 100);
    let mut rng = tm::Rng::new(5);
    for _ in 0..20 {
        let k = rng.below(100);
        let f = dec.seek_frame(k).unwrap();
        assert_eq!((f.frame_number, shown_number(&f)), (k, k), "seek to {k}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A hardware frame whose surface is larger than the picture (1080p H.264 decodes into
/// 1920×1088 surfaces) downloads into a buffer of the surface's size, as
/// `av_hwframe_transfer_data` requires (review: it allocated the displayed 1080 rows), and the
/// downloaded picture equals the software decode. Runs where VAAPI is available
/// (`SPLICE_TEST_HW=vaapi` requires it).
#[test]
fn a_cropped_hardware_frame_downloads_from_a_surface_sized_buffer() {
    if !cfg!(target_os = "linux") || !require("libx264") {
        return;
    }
    let dir = tm::scratch("hw-crop");
    let file = dir.join("crop.mp4");
    tm::ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=s=1920x1080:r=25:d=0.4",
        "-c:v",
        "libx264",
        "-preset",
        "ultrafast",
        "-pix_fmt",
        "yuv420p",
        &s(&file),
    ]);
    let hw = VideoOptions {
        hw: splice_media::HwPreference::Api(splice_media::HwApi::Vaapi, std::env::var("SPLICE_VAAPI_DEVICE").ok()),
        hardware_frames: true,
        ..Default::default()
    };
    let mut dec = VideoDecoder::open(&file, &hw).unwrap();
    if dec.hw_status().active.is_none() {
        assert!(std::env::var("SPLICE_TEST_HW").as_deref() != Ok("vaapi"), "VAAPI required: {:?}", dec.hw_status());
        eprintln!("SKIP: no VAAPI");
        std::fs::remove_dir_all(&dir).unwrap();
        return;
    }
    let mut sw = VideoDecoder::open(&file, &VideoOptions::default()).unwrap();
    for n in 0..5u64 {
        let f = dec.next_frame().unwrap().unwrap();
        let surface = f.hardware().expect("kept as a surface");
        assert_eq!(surface.allocated_size(), Some((1920, 1088)));
        let down = f.to_cpu().unwrap();
        assert_eq!((down.width, down.height), (1920, 1080));
        let reference = sw.next_frame().unwrap().unwrap();
        assert_eq!(reference.frame_number, n);
        for y in [0u32, 539, 1079] {
            for x in [0u32, 960, 1919] {
                assert_eq!(down.sample(0, x, y), reference.sample(0, x, y), "frame {n} luma ({x},{y})");
            }
        }
        // The download is NV12, the software decode planar 4:2:0: compare by component.
        for y in [0u32, 540, 1078] {
            for x in [0u32, 960, 1918] {
                for c in [1usize, 2] {
                    assert_eq!(down.sample(c, x, y), reference.sample(c, x, y), "frame {n} chroma {c} ({x},{y})");
                }
            }
        }
    }
    std::fs::remove_dir_all(&dir).unwrap();
}
