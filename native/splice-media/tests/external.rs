//! H.264 and HEVC through an `ffmpeg` program in a separate process: the file is the one the
//! other encoders write (tags, timecode, frames, sound), and a program that fails, hangs or is
//! cancelled leaves an error, no process and no file.

use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::sync::Arc;
#[cfg(unix)]
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
#[cfg(unix)]
use std::time::Instant;

use splice_media::encode::{AudioSource, Container, EncodeSettings, Encoder, EncoderFrame, OutputColor, VideoCodec};
use splice_media::external::ExternalFfmpeg;
use splice_media::{FrameRate, VideoDecoder, VideoOptions};
use splice_testmedia as tm;

const W: u32 = 320;
const H: u32 = 180;

/// The program the tests encode with (the one that makes the test media).
fn program() -> Option<ExternalFfmpeg> {
    let named = PathBuf::from(tm::ffmpeg_program());
    let path = if named.is_absolute() { named } else { splice_media::external::find_on_path()? };
    let e = ExternalFfmpeg::probe(&path, Duration::from_secs(20)).expect("the test ffmpeg answers");
    if !e.h264 || !e.hevc {
        eprintln!("SKIP: {} has no libx264 or libx265", path.display());
        return None;
    }
    Some(e)
}

/// Luma of picture `n`: a grey that says which picture it is; flat chroma.
fn grey(n: u64) -> u16 {
    40 + (n % 16) as u16 * 10
}

fn fill(frame: &mut EncoderFrame, n: u64) {
    let shift = frame.planar().depth - 8;
    let bytes = frame.planar().bytes();
    for (plane, code) in [(0, grey(n)), (1, 100), (2, 150)] {
        let (w, h) = frame.plane_size(plane);
        let (data, stride) = frame.plane_mut(plane);
        for row in data.chunks_mut(stride).take(h as usize) {
            for px in row[..w as usize * bytes].chunks_mut(bytes) {
                px.copy_from_slice(&(code << shift).to_le_bytes()[..bytes]);
            }
        }
    }
}

/// Silence with a full second of a level from sample 48,000 on.
struct Step;

impl AudioSource for Step {
    fn rate(&self) -> u32 {
        48_000
    }
    fn channels(&self) -> u16 {
        2
    }
    fn read(&mut self, start: i64, out: &mut [f32]) -> splice_media::Result<()> {
        for (i, s) in out.chunks_mut(2).enumerate() {
            s.fill(if start + i as i64 >= 48_000 { 0.5 } else { 0.0 });
        }
        Ok(())
    }
}

fn settings(preset: &str, container: Container, program: &ExternalFfmpeg) -> EncodeSettings {
    let mut s = EncodeSettings::new(VideoCodec::parse(preset).unwrap(), container, W, H, FrameRate::FPS_29_97);
    s.timecode = Some("01:00:00;00".into());
    s.external = Some(program.clone());
    s
}

fn encode(path: &Path, s: EncodeSettings, frames: u64) -> splice_media::Result<splice_media::encode::EncodeReport> {
    let mut e = Encoder::create(path, s, Some(Box::new(Step)))?;
    for n in 0..frames {
        let mut f = e.frame()?;
        fill(&mut f, n);
        e.write(f)?;
    }
    e.finish()
}

#[cfg(unix)]
fn left_over(dir: &Path) -> usize {
    std::fs::read_dir(dir).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().contains("partial")).count()
}

#[test]
fn an_external_encode_has_the_same_tags_timecode_frames_and_sound() {
    let Some(program) = program() else { return };
    let dir = tm::scratch("external-encode");
    let ten = VideoCodec::Hevc { hw: splice_media::encode::HwEncoder::External, ten_bit: true };
    let av1 = VideoCodec::Av1 { hw: splice_media::encode::HwEncoder::External, ten_bit: true };
    for (name, codec, ext, pix_fmt, tag) in [
        ("h264", VideoCodec::parse("h264_ffmpeg").unwrap(), "mp4", "yuv420p", "avc1"),
        ("h264-mov", VideoCodec::parse("h264_ffmpeg").unwrap(), "mov", "yuv420p", "avc1"),
        ("hevc", VideoCodec::parse("hevc_ffmpeg").unwrap(), "mp4", "yuv420p", "hvc1"),
        ("hevc10", ten, "mp4", "yuv420p10le", "hvc1"),
        ("av1", VideoCodec::parse("av1_ffmpeg").unwrap(), "mp4", "yuv420p", "av01"),
        ("av1-10", av1, "mp4", "yuv420p10le", "av01"),
    ] {
        if program.encoder(codec).is_none() {
            eprintln!("SKIP {name}: no encoder");
            continue;
        }
        let path = dir.join(format!("{name}.{ext}"));
        let container = Container::of_path(&path).unwrap();
        let mut s = settings("h264_ffmpeg", container, &program);
        s.codec = codec;
        let frames = 75;
        let report = encode(&path, s, frames).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert!(["libx26", "libsvtav1", "libaom"].iter().any(|l| report.encoder.starts_with(l)), "{}", report.encoder);
        assert_eq!((report.frames, report.audio_samples), (frames, (75i64 * 1001 * 48000 + 29999) / 30000), "{name}");
        let p: serde_json::Value = serde_json::from_str(&tm::ffprobe_json(&[
            "-count_frames",
            "-show_streams",
            "-show_format",
            &path.to_string_lossy(),
        ]))
        .unwrap();
        let of = |kind: &str| p["streams"].as_array().unwrap().iter().find(|s| s["codec_type"] == kind).unwrap();
        let v = of("video");
        assert_eq!(v["index"], 0, "{name}: the picture is the first stream");
        for (key, want) in [
            ("pix_fmt", pix_fmt),
            ("codec_tag_string", tag),
            ("r_frame_rate", "30000/1001"),
            ("avg_frame_rate", "30000/1001"),
            ("nb_read_frames", "75"),
            ("color_range", "tv"),
            ("color_space", "bt709"),
            ("color_primaries", "bt709"),
            ("color_transfer", "bt709"),
        ] {
            assert_eq!(v[key], want, "{name}: {key}: {v}");
        }
        assert_eq!(v["start_time"].as_str().map(|t| t.parse::<f64>().unwrap()), Some(0.0), "{name}: {v}");
        assert_eq!(of("data")["tags"]["timecode"], "01:00:00;00", "{name}");
        // Every picture, in order, in the codes it was given (B-frames put back in order).
        let mut d = VideoDecoder::open(&path, &VideoOptions::default()).unwrap();
        for n in 0..frames {
            let f = d.next_frame().unwrap().unwrap();
            let scale = f64::from(1u32 << (f.layout.components[0].depth - 8));
            let got = [0, 1, 2].map(|c| f64::from(f.sample(c, 50, 40)) / scale);
            for (got, want) in got.iter().zip([f64::from(grey(n)), 100.0, 150.0]) {
                assert!((got - want).abs() <= 2.0, "{name}: picture {n}: {got:?}, wanted {want}");
            }
        }
        // The step in the sound is one second after the first picture.
        let raw = tm::ffmpeg_output(&["-i", &path.to_string_lossy(), "-map", "0:a", "-ac", "2", "-f", "f32le", "-"]);
        let left: Vec<f32> =
            raw.as_chunks::<8>().0.iter().map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect();
        let step = left.iter().position(|v| *v > 0.25).expect("the step") as i64;
        assert!((step - 48_000).abs() <= 48, "{name}: the step is at sample {step}");
    }
}

#[test]
fn colour_labels_reach_the_file_without_changing_the_picture() {
    let Some(program) = program() else { return };
    use splice_media::{Matrix, Primaries, Range, Transfer};
    let dir = tm::scratch("external-colour");
    let sdr = OutputColor::default();
    let cases = [
        ("full", OutputColor { range: Range::Full, ..sdr }, ["pc", "bt709", "bt709", "bt709"]),
        (
            "601",
            OutputColor { matrix: Matrix::Bt601, primaries: Primaries::Smpte170m, ..sdr },
            ["tv", "bt470bg", "smpte170m", "bt709"],
        ),
        (
            "pq",
            OutputColor { matrix: Matrix::Bt2020Ncl, primaries: Primaries::Bt2020, transfer: Transfer::Pq, ..sdr },
            ["tv", "bt2020nc", "bt2020", "smpte2084"],
        ),
    ];
    for (name, color, want) in cases {
        let path = dir.join(format!("{name}.mp4"));
        let mut s = settings("h264_ffmpeg", Container::Mp4, &program);
        s.color = color;
        encode(&path, s, 5).unwrap_or_else(|e| panic!("{name}: {e}"));
        let probe = tm::ffprobe_json(&["-show_streams", "-select_streams", "v", &path.to_string_lossy()]);
        let p: serde_json::Value = serde_json::from_str(&probe).unwrap();
        let v = &p["streams"][0];
        for (key, want) in ["color_range", "color_space", "color_primaries", "color_transfer"].iter().zip(want) {
            assert_eq!(v[key], want, "{name}: {key}: {v}");
        }
        let f = VideoDecoder::open(&path, &VideoOptions::default()).unwrap().next_frame().unwrap().unwrap();
        let got = [0, 1, 2].map(|c| i32::from(f.sample(c, 50, 40) as u16));
        assert!((got[0] - 40).abs() <= 2 && (got[1] - 100).abs() <= 2 && (got[2] - 150).abs() <= 2, "{name}: {got:?}");
    }
}

#[test]
fn quality_and_bit_rate_change_what_is_written() {
    let Some(program) = program() else { return };
    let dir = tm::scratch("external-rate");
    // Noise, so that the encoder needs the bits it is given.
    let size = |name: &str, quality: Option<u32>, bitrate: Option<u64>| {
        let path = dir.join(format!("{name}.mp4"));
        let mut s = settings("h264_ffmpeg", Container::Mp4, &program);
        (s.quality, s.bitrate, s.audio) = (quality, bitrate, None);
        let mut e = Encoder::create(&path, s, None).unwrap();
        let mut rng = tm::Rng::new(7);
        for n in 0..90 {
            let mut f = e.frame().unwrap();
            fill(&mut f, n);
            let (data, _) = f.plane_mut(0);
            data.iter_mut().for_each(|v| *v = 60 + (rng.next_u64() % 100) as u8);
            e.write(f).unwrap();
        }
        e.finish().unwrap().bytes as f64
    };
    let (high, small) = (size("high", Some(18), None), size("small", Some(28), None));
    assert!(high > small * 1.3, "high quality {high} bytes, small {small}");
    let seconds = 90.0 * 1001.0 / 30000.0;
    let rate = size("rate", None, Some(3_000_000)) * 8.0 / seconds;
    assert!((2_000_000.0..4_000_000.0).contains(&rate), "asked for 3 Mb/s, got {rate:.0}");
}

/// A shell script that stands in for ffmpeg.
#[cfg(unix)]
fn stand_in(dir: &Path, body: &str) -> ExternalFfmpeg {
    let path = dir.join("ffmpeg");
    tm::script(&path, body);
    ExternalFfmpeg { program: path, h264: true, hevc: true, hevc_10bit: true, av1: Some("libsvtav1") }
}

#[cfg(unix)]
#[test]
fn a_program_that_fails_is_quoted_and_leaves_no_file() {
    let dir = tm::scratch("external-fails");
    let out = dir.join("out.mp4");
    std::fs::write(&out, b"an earlier delivery").unwrap();
    for (body, said) in [
        ("echo 'Unknown encoder libx264' >&2; exit 1", "Unknown encoder libx264"),
        ("cat > /dev/null; echo 'disk quota' >&2; exit 3", "disk quota"),
        ("cat > /dev/null; exit 0", "no encoded picture came back"),
        ("cat > /dev/null; echo not a movie", "no encoded picture came back"),
    ] {
        let program = stand_in(&dir, body);
        let e = encode(&out, settings("h264_ffmpeg", Container::Mp4, &program), 40).expect_err(body).to_string();
        assert!(e.contains(said) && e.contains("ffmpeg"), "{body}: {e}");
        assert_eq!(std::fs::read(&out).unwrap(), b"an earlier delivery");
        assert_eq!(left_over(&dir), 0, "{body}");
    }
    let gone = ExternalFfmpeg { program: dir.join("gone"), h264: true, hevc: false, hevc_10bit: false, av1: None };
    let e = encode(&out, settings("h264_ffmpeg", Container::Mp4, &gone), 1).expect_err("missing").to_string();
    assert!(e.contains("could not be started"), "{e}");
    let e = encode(&out, settings("hevc_ffmpeg", Container::Mp4, &gone), 1).expect_err("no libx265").to_string();
    assert!(e.contains("has no libx265"), "{e}");
    assert_eq!(left_over(&dir), 0);
}

/// A real stream back is not enough: the program must also end well, and return every picture.
#[cfg(unix)]
#[test]
fn a_complete_stream_from_a_failed_program_and_a_short_one_are_refused() {
    let Some(real) = program() else { return };
    let real = real.program.display().to_string();
    let dir = tm::scratch("external-bad-end");
    let out = dir.join("out.mp4");
    let ten = W * H * 3 / 2 * 10;
    for (body, said) in [
        (format!("'{real}' \"$@\"; exit 3"), "it ended with an error"),
        // Reads everything, encodes ten pictures.
        (format!("head -c {ten} | '{real}' \"$@\"; cat > /dev/null"), "10 of 40 pictures came back"),
    ] {
        let program = stand_in(&dir, &body);
        let e = encode(&out, settings("h264_ffmpeg", Container::Mp4, &program), 40).expect_err(&body).to_string();
        assert!(e.contains(said), "{body}: {e}");
        assert!(!out.exists() && left_over(&dir) == 0, "{body}");
    }
    // The same way round, and nothing wrong.
    let program = stand_in(&dir, &format!("'{real}' \"$@\""));
    encode(&out, settings("h264_ffmpeg", Container::Mp4, &program), 40).unwrap();
}

#[cfg(unix)]
#[test]
fn cancelling_kills_a_program_that_has_stopped_reading() {
    let dir = tm::scratch("external-cancel");
    let out = dir.join("out.mp4");
    let pid = dir.join("pid");
    // A wrapper that starts another program and waits for it: both must go.
    let program = stand_in(&dir, &format!("sleep 300 & echo $! > '{}'; wait", pid.display()));
    let cancel = Arc::new(AtomicBool::new(false));
    let mut s = settings("h264_ffmpeg", Container::Mp4, &program);
    s.cancel = Some(cancel.clone());
    let started = Instant::now();
    let watch = std::thread::spawn({
        let pid = pid.clone();
        move || {
            while std::fs::read_to_string(&pid).map_or(true, |t| t.trim().is_empty()) {
                assert!(started.elapsed() < Duration::from_secs(20), "the stand-in never started");
                std::thread::sleep(Duration::from_millis(10));
            }
            cancel.store(true, Ordering::Release);
        }
    });
    // More than a pipe holds: a write blocks until the program is killed.
    assert!(encode(&out, s, 100).is_err());
    watch.join().unwrap();
    assert!(started.elapsed() < Duration::from_secs(20), "{:?}", started.elapsed());
    assert!(!out.exists());
    assert_eq!(left_over(&dir), 0);
    let sleeper = std::fs::read_to_string(&pid).unwrap().trim().to_string();
    let gone = || !Path::new("/proc").join(&sleeper).join("cwd").exists();
    let deadline = Instant::now() + Duration::from_secs(5);
    while cfg!(target_os = "linux") && !gone() {
        assert!(Instant::now() < deadline, "process {sleeper} was left running");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(unix)]
#[test]
fn asking_a_program_about_its_encoders_is_bounded() {
    let dir = tm::scratch("external-probe");
    let slow = stand_in(&dir, "sleep 60").program;
    let started = Instant::now();
    let e = ExternalFfmpeg::probe(&slow, Duration::from_millis(500)).expect_err("a hung program");
    assert!(e.contains("did not answer in time") && started.elapsed() < Duration::from_secs(10), "{e}");
    // Endless output is cut off.
    let endless = stand_in(&dir, "yes 'Encoder libx264 '").program;
    let e = ExternalFfmpeg::probe(&endless, Duration::from_secs(20)).expect("cut off, not waited for");
    assert!(!e.h264, "no pixel formats named");
    let none = stand_in(&dir, "echo \"Codec 'libx264' is not recognized by FFmpeg.\"").program;
    let e = ExternalFfmpeg::probe(&none, Duration::from_secs(20)).unwrap();
    assert!(!e.h264 && !e.hevc && !e.hevc_10bit && e.av1.is_none());
    let eight =
        stand_in(&dir, "echo \"Encoder ${3#encoder=} [x]:\"; echo '    Supported pixel formats: yuv420p nv12'").program;
    let e = ExternalFfmpeg::probe(&eight, Duration::from_secs(20)).unwrap();
    assert!(e.h264 && e.hevc && !e.hevc_10bit && e.av1.is_none(), "{e:?}");
}
