//! The encoder: every software preset writes a file FFmpeg reads back with the right codec,
//! pixel format, size, rate, frame count, colour tags, timecode and sound; FFV1 round-trips
//! exactly and the lossy intra codecs closely. Hardware H.264/HEVC run where a device opens
//! (`SPLICE_TEST_HW_ENCODE=1` requires one).

use splice_media::encode::{AudioCodec, Container, EncodeSettings, Encoder, Silence, VideoCodec};
use splice_media::{FrameRate, VideoDecoder, VideoOptions};
use splice_testmedia as tm;

const W: u32 = 320;
const H: u32 = 180;

/// A test pattern in codes at `depth` bits: a luma ramp with a moving bar; chroma ramps.
fn code(plane: usize, x: u32, y: u32, frame: u64, depth: u8) -> u16 {
    let k = 1u32 << (depth - 8);
    let v = match plane {
        0 => {
            let bar = (x as u64 + frame * 7) % 64 < 8;
            if bar { 235 * k } else { 16 * k + (x * 219 * k) / W }
        }
        1 => 16 * k + (y * 224 * k) / H,
        2 => 240 * k - (x * 224 * k) / W,
        _ => ((1u32 << depth) - 1) * (x + y) / (W + H),
    };
    v as u16
}

fn fill(frame: &mut splice_media::encode::EncoderFrame, n: u64) {
    let planar = frame.planar();
    let planes = if planar.alpha { 4 } else { 3 };
    for p in 0..planes {
        let (pw, ph) = frame.plane_size(p);
        let (sx, sy) =
            if p == 1 || p == 2 { (1u32 << planar.log2_chroma_w, 1u32 << planar.log2_chroma_h) } else { (1, 1) };
        let (bytes, stride) = frame.plane_mut(p);
        for y in 0..ph {
            for x in 0..pw {
                let v = code(p, x * sx, y * sy, n, planar.depth);
                let at = y as usize * stride + x as usize * planar.bytes();
                if planar.bytes() == 2 {
                    bytes[at..at + 2].copy_from_slice(&v.to_le_bytes());
                } else {
                    bytes[at] = v as u8;
                }
            }
        }
    }
}

fn write(path: &std::path::Path, codec: VideoCodec, container: Container, frames: u64) -> splice_media::Result<String> {
    let mut s = EncodeSettings::new(codec, container, W, H, FrameRate::FPS_29_97);
    s.timecode = Some("01:00:00;00".into());
    let mut enc = Encoder::create(path, s, Some(Box::new(Silence::default())))?;
    for n in 0..frames {
        let mut f = enc.frame()?;
        fill(&mut f, n);
        enc.write(f)?;
    }
    let name = enc.encoder_name().to_owned();
    let report = enc.finish()?;
    assert_eq!(report.frames, frames);
    // 48 kHz sound up to the end of the last frame: ceil(frames × 1001/30000 × 48000).
    assert_eq!(report.audio_samples, (frames as i64 * 1001 * 48000 + 29999) / 30000, "{codec:?}");
    Ok(name)
}

fn probe(path: &std::path::Path) -> serde_json::Value {
    serde_json::from_str(&tm::ffprobe_json(&["-show_streams", "-show_format", &path.to_string_lossy()]))
        .expect("ffprobe json")
}

#[test]
fn software_presets_write_files_ffmpeg_reads_back() {
    let dir = tm::scratch("encode-software");
    // Worst error allowed, in 8-bit codes at 10 bits, at the moving bar's hard edges: about
    // 1.5 × what this build measured (Proxy 3, LB 2, SQ/HQ 1, LT/422 0.25, the rest ≤ 0.12).
    let cases = [
        ("prores_proxy", "mov", "yuv422p10le", 4.5),
        ("prores_lt", "mov", "yuv422p10le", 1.0),
        ("prores", "mov", "yuv422p10le", 1.0),
        ("prores_hq", "mov", "yuv422p10le", 0.5),
        ("prores_4444", "mov", "yuva444p12le", 0.5),
        ("prores_4444xq", "mov", "yuva444p12le", 0.5),
        ("prores_hq", "mxf", "yuv422p10le", 0.5),
        ("dnxhr_lb", "mov", "yuv422p", 3.0),
        ("dnxhr_sq", "mov", "yuv422p", 1.5),
        ("dnxhr_hq", "mxf", "yuv422p", 1.5),
        ("dnxhr_hqx", "mxf", "yuv422p10le", 0.5),
        ("dnxhr_444", "mov", "yuv444p10le", 0.5),
        ("ffv1", "mov", "yuv422p10le", 0.0),
        ("ffv1_444", "mkv", "yuv444p10le", 0.0),
        ("ffv1_alpha", "mkv", "yuva444p10le", 0.0),
    ];
    for (preset, ext, pix_fmt, tolerance) in cases {
        let codec = VideoCodec::parse(preset).unwrap();
        let container = Container::of_path(std::path::Path::new(&format!("x.{ext}"))).unwrap();
        let path = dir.join(format!("{preset}.{ext}"));
        let name = write(&path, codec, container, 12).unwrap_or_else(|e| panic!("{preset} in {ext}: {e}"));
        let p = probe(&path);
        let v = p["streams"].as_array().unwrap().iter().find(|s| s["codec_type"] == "video").expect("video stream");
        assert_eq!(v["pix_fmt"], pix_fmt, "{preset}/{ext} ({name})");
        assert_eq!((v["width"].as_u64(), v["height"].as_u64()), (Some(W as u64), Some(H as u64)), "{preset}");
        assert_eq!(v["r_frame_rate"], "30000/1001", "{preset}");
        assert_eq!(v["color_space"], "bt709", "{preset}/{ext}");
        assert_eq!(v["color_primaries"], "bt709", "{preset}/{ext}");
        assert_eq!(v["color_transfer"], "bt709", "{preset}/{ext}");
        let a = p["streams"].as_array().unwrap().iter().find(|s| s["codec_type"] == "audio").expect("audio stream");
        assert_eq!(a["codec_name"], "pcm_s24le", "{preset}");
        let tc = p["format"]["tags"]["timecode"]
            .as_str()
            .or_else(|| p["streams"].as_array().unwrap().iter().find_map(|s| s["tags"]["timecode"].as_str()))
            .or_else(|| p["format"]["tags"]["TIMECODE"].as_str());
        assert_eq!(tc, Some("01:00:00;00"), "{preset}/{ext} timecode");
        // The pictures come back as written (exactly for FFV1).
        let mut d = VideoDecoder::open(&path, &VideoOptions::default()).expect("decode");
        assert_eq!(d.info().frame_count, 12, "{preset}/{ext}");
        let planar = codec.planar();
        let mut worst = 0f64;
        for n in 0..12u64 {
            let f = d.next_frame().unwrap().unwrap();
            assert_eq!(f.frame_number, n);
            // Compare luma and chroma in 10-bit units at a grid of points.
            for (comp, plane) in [(0usize, 0usize), (1, 1), (2, 2)] {
                for y in (0..H).step_by(9) {
                    for x in (0..W).step_by(7) {
                        let depth = f.layout.components[comp].depth;
                        let got = f.sample(comp, x, y) as f64 / (1u32 << (depth - 8)) as f64;
                        let want = code(plane, x, y, n, planar.depth) as f64 / (1u32 << (planar.depth - 8)) as f64;
                        // Chroma is compared at its own sites.
                        if plane > 0 && (x % (1 << planar.log2_chroma_w) != 0 || y % (1 << planar.log2_chroma_h) != 0) {
                            continue;
                        }
                        worst = worst.max((got - want).abs());
                    }
                }
            }
        }
        eprintln!("{preset:14} {ext}: {name}, worst {worst:.2} (8-bit codes)");
        if std::env::var_os("SPLICE_TEST_MEASURE").is_none() {
            assert!(worst <= tolerance + 1e-9, "{preset}/{ext}: worst {worst} > {tolerance}");
        }
    }
}

#[test]
fn codecs_refuse_containers_that_cannot_hold_them_and_odd_sizes() {
    let dir = tm::scratch("encode-refuse");
    let c = VideoCodec::parse("prores_hq").unwrap();
    assert!(
        Encoder::create(dir.join("x.mp4"), EncodeSettings::new(c, Container::Mp4, W, H, FrameRate::FPS_29_97), None)
            .is_err()
    );
    assert!(
        Encoder::create(dir.join("x.mov"), EncodeSettings::new(c, Container::Mov, 321, H, FrameRate::FPS_29_97), None)
            .is_err()
    );
}

#[test]
fn hardware_h264_hevc_and_av1_where_a_device_opens() {
    let dir = tm::scratch("encode-hardware");
    let require = std::env::var_os("SPLICE_TEST_HW_ENCODE").is_some();
    if cfg!(windows) {
        // Windows has a software H.264 encoder: one always opens, graphics hardware or not.
        let s = EncodeSettings::new(VideoCodec::parse("h264").unwrap(), Container::Mp4, W, H, FrameRate::FPS_29_97);
        assert!(Encoder::create(dir.join("always.mp4"), s, None).is_ok(), "no H.264 encoder on Windows");
    }
    for (preset, profile, pix_fmt) in [
        ("h264", "High", "yuv420p"),
        ("hevc", "Main", "yuv420p"),
        ("hevc_10bit", "Main 10", "yuv420p10le"),
        ("av1", "Main", "yuv420p"),
        ("av1_10bit", "Main", "yuv420p10le"),
    ] {
        // (Graphics hardware that encodes AV1 is newer than most: it is never required.)
        let require = require && !preset.starts_with("av1");
        let codec = VideoCodec::parse(preset).unwrap();
        let path = dir.join(format!("{preset}.mp4"));
        let mut s = EncodeSettings::new(codec, Container::Mp4, W, H, FrameRate::FPS_29_97);
        s.audio = Some(AudioCodec::Aac(192_000));
        let mut enc = match Encoder::create(&path, s, Some(Box::new(Silence::default()))) {
            Ok(e) => e,
            Err(e) => {
                assert!(!require, "{preset}: {e}");
                eprintln!("SKIP {preset}: {e}");
                continue;
            }
        };
        let name = enc.encoder_name().to_owned();
        let written = (|| {
            for n in 0..30 {
                let mut f = enc.frame()?;
                fill(&mut f, n);
                enc.write(f)?;
            }
            enc.finish()
        })();
        let report = match written {
            Ok(r) => r,
            // An encoder that opens but cannot encode here (a driver without the profile) is
            // reported; VAAPI, which was verified, must work.
            Err(e) if !require && !name.ends_with("_vaapi") => {
                eprintln!("SKIP {preset}: {name} opened but failed: {e}");
                continue;
            }
            Err(e) => panic!("{preset}: {name}: {e}"),
        };
        let p = probe(&path);
        let v = p["streams"].as_array().unwrap().iter().find(|s| s["codec_type"] == "video").unwrap();
        eprintln!("{preset}: {name}, {} bytes, {}", report.bytes, v["profile"]);
        assert_eq!(v["codec_name"], preset.split('_').next().unwrap(), "{preset}");
        // Profiles, formats, tags and exact frame counts are checked where they were verified
        // (VAAPI); Media Foundation, AMF and NVENC choose their own and are only read back.
        let d = VideoDecoder::open(&path, &VideoOptions::default()).unwrap();
        if name == "h264_mf" {
            // Microsoft's software encoder, the one Windows machines without NVENC or AMF get:
            // High profile (it writes Baseline unless told), every frame.
            assert_eq!((&v["profile"], d.info().frame_count), (&"High".into(), 30), "{preset}: {name}");
        }
        if !name.ends_with("_vaapi") {
            assert!(d.info().frame_count > 0, "{preset}: {name} wrote no frames");
            continue;
        }
        assert_eq!(v["profile"], profile, "{preset}");
        assert_eq!(v["pix_fmt"], pix_fmt, "{preset}");
        assert_eq!(v["color_space"], "bt709", "{preset}");
        if preset.starts_with("hevc") {
            assert_eq!(v["codec_tag_string"], "hvc1", "{preset}");
        }
        assert_eq!(d.info().frame_count, 30, "{preset}");
    }
}

#[test]
fn two_exports_to_one_destination_never_share_a_file() {
    let dir = tm::scratch("encode-same-destination");
    let dest = dir.join("same.mkv");
    let codec = VideoCodec::parse("ffv1").unwrap();
    // Two encoders open at once, in one process, writing different pictures to one destination.
    let mut a =
        Encoder::create(&dest, EncodeSettings::new(codec, Container::Mkv, W, H, FrameRate::FPS_29_97), None).unwrap();
    let mut b =
        Encoder::create(&dest, EncodeSettings::new(codec, Container::Mkv, W, H, FrameRate::FPS_29_97), None).unwrap();
    for n in 0..10 {
        for (e, shift) in [(&mut a, 0u64), (&mut b, 100)] {
            let mut f = e.frame().unwrap();
            fill(&mut f, n + shift);
            e.write(f).unwrap();
        }
    }
    let partials = || {
        std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains("splice-partial"))
            .count()
    };
    assert_eq!(partials(), 2, "each export has its own temporary file");
    // A finishes and is published; B then writes more and finishes: the last one moved in wins,
    // and A's file was never written through B.
    a.finish().unwrap();
    let after_a = std::fs::read(&dest).unwrap();
    let mut f = b.frame().unwrap();
    fill(&mut f, 110);
    b.write(f).unwrap();
    assert_eq!(std::fs::read(&dest).unwrap(), after_a, "B wrote into A's published file");
    b.finish().unwrap();
    assert_eq!(partials(), 0);
    let mut d = VideoDecoder::open(&dest, &VideoOptions::default()).unwrap();
    assert_eq!(d.info().frame_count, 11, "B's file (11 frames) is the one at the destination");
    let f = d.next_frame().unwrap().unwrap();
    assert_eq!(f.sample(0, 0, 0) as u16, code(0, 0, 0, 100, 10), "B's first picture");
    // A cancelled export (dropped unfinished) removes only its own file.
    let c =
        Encoder::create(&dest, EncodeSettings::new(codec, Container::Mkv, W, H, FrameRate::FPS_29_97), None).unwrap();
    drop(c);
    assert_eq!(partials(), 0);
    assert_eq!(VideoDecoder::open(&dest, &VideoOptions::default()).unwrap().info().frame_count, 11);
}

/// While an export over a private file runs, nobody else can read what it writes.
#[cfg(unix)]
#[test]
fn an_export_over_a_private_file_is_private_while_it_runs() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    tm::usual_umask();
    let dir = tm::scratch("encode-private");
    let out = dir.join("cut.mov");
    std::fs::write(&out, b"old").unwrap();
    std::fs::set_permissions(&out, std::fs::Permissions::from_mode(0o600)).unwrap();
    let s = EncodeSettings::new(VideoCodec::parse("prores_proxy").unwrap(), Container::Mov, W, H, FrameRate::FPS_29_97);
    let mut enc = Encoder::create(&out, s, None).unwrap();
    let mut f = enc.frame().unwrap();
    fill(&mut f, 0);
    enc.write(f).unwrap();
    let modes: Vec<u32> =
        std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().metadata().unwrap().mode() & 0o777).collect();
    assert_eq!(modes, [0o600, 0o600], "the file there and the one being written");
    enc.finish().unwrap();
    assert_eq!(out.metadata().unwrap().mode() & 0o777, 0o600);
    assert!(out.metadata().unwrap().len() > 1000);
}
