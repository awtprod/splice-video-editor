//! Sequential decode and random seeks return exactly the requested frame, for every codec and
//! container the player must handle. Each source carries its frame number in luma blocks, so
//! the check does not trust any timestamp.

use std::path::{Path, PathBuf};

use splice_media::{
    DecoderKind, FrameIndex, HwApi, HwPreference, IndexSource, Numbering, VideoDecoder, VideoFrame, VideoOptions,
};
use splice_testmedia as tm;

fn shown_number(frame: &VideoFrame) -> u64 {
    let depth = frame.layout.components[0].depth as u32;
    let scale = (1u32 << (depth - 8)) as f64;
    tm::read_index(|x, y| frame.sample(0, x, y) as f64 / scale)
}

/// What a check found, for the evidence log.
#[derive(Debug)]
#[allow(dead_code, reason = "printed with Debug for the evidence log")]
struct Report {
    frames: usize,
    keyframes: usize,
    seeks: usize,
    worst_seek_attempts: u32,
    decoder: DecoderKind,
    numbering: Numbering,
    index: IndexSource,
}

fn check(path: &Path, options: &VideoOptions, seeks: usize) -> Report {
    let mut dec = VideoDecoder::open(path, options).unwrap_or_else(|e| panic!("open {}: {e}", path.display()));
    let info = dec.info().clone();
    // An index read from the container must be the one a packet scan finds.
    if dec.index().source == IndexSource::Container {
        let scanned = FrameIndex::scan(path, info.stream_index, info.intra_only).unwrap();
        assert_eq!(dec.index().pts, scanned.pts, "{}: container index pts", path.display());
        let k = |i: &FrameIndex| i.keyframes.iter().map(|k| (k.pts, k.decode_index)).collect::<Vec<_>>();
        assert_eq!(k(dec.index()), k(&scanned), "{}: container index keyframes", path.display());
    }
    let probe_times = tm::ffprobe_frame_times(path);
    assert_eq!(info.frame_count, probe_times.len(), "{}: frame count vs ffprobe", path.display());

    // Sequential decode from the start: every frame, in order, each the one it claims to be.
    let mut decoder = DecoderKind::Software;
    for (i, probe_time) in probe_times.iter().enumerate() {
        let f = dec
            .next_frame()
            .unwrap_or_else(|e| panic!("{}: frame {i}: {e}", path.display()))
            .unwrap_or_else(|| panic!("{}: ended at {i} of {}", path.display(), info.frame_count));
        assert_eq!(f.frame_number, i as u64, "{}: frame number", path.display());
        assert_eq!(shown_number(&f), i as u64, "{}: picture of frame {i}", path.display());
        // ffprobe guesses display times for streams whose timestamps carry no reordering.
        assert!(
            dec.index().numbering == Numbering::OutputOrder || (f.time.to_f64() - probe_time).abs() < 2e-6,
            "{}: frame {i} time {} vs ffprobe {}",
            path.display(),
            f.time,
            probe_time
        );
        decoder = f.decoder;
    }
    assert!(dec.next_frame().unwrap().is_none(), "{}: frames after the last", path.display());

    // Random seeks, plus the frames either side of every keyframe and both ends.
    let n = info.frame_count as u64;
    let mut targets: Vec<u64> = vec![0, n - 1, n / 2, 1];
    for k in dec.index().keyframes.iter().take(12) {
        let at = match dec.index().numbering {
            Numbering::Timestamps | Numbering::Packets => dec.index().number_of(k.pts).unwrap() as u64,
            Numbering::OutputOrder => k.decode_index as u64,
        };
        targets.extend([at.saturating_sub(1), at, (at + 1).min(n - 1)]);
    }
    let mut rng = tm::Rng::new(n ^ 0x5eed);
    targets.extend((0..seeks).map(|_| rng.below(n)));
    let mut worst = 0;
    for &t in &targets {
        let f = dec.seek_frame(t).unwrap_or_else(|e| panic!("{}: seek {t}: {e}", path.display()));
        assert_eq!(f.frame_number, t, "{}: seek {t} frame number", path.display());
        assert_eq!(shown_number(&f), t, "{}: seek {t} picture", path.display());
        worst = worst.max(dec.last_seek.attempts);
        if t + 1 < n {
            let g = dec.next_frame().unwrap().unwrap();
            assert_eq!(shown_number(&g), t + 1, "{}: frame after seek {t}", path.display());
        }
    }
    Report {
        frames: info.frame_count,
        keyframes: info.keyframe_count,
        seeks: targets.len(),
        worst_seek_attempts: worst,
        decoder,
        numbering: dec.index().numbering,
        index: dec.index().source,
    }
}

struct Case {
    name: &'static str,
    file: &'static str,
    needs: &'static [&'static str],
    spec: tm::Numbered<'static>,
}

fn cases() -> Vec<Case> {
    vec![
        Case {
            name: "ProRes 422 HQ in MOV",
            file: "prores422hq.mov",
            needs: &["prores_ks"],
            spec: tm::Numbered {
                codec: &["-c:v", "prores_ks", "-profile:v", "3", "-pix_fmt", "yuv422p10le"],
                ..Default::default()
            },
        },
        Case {
            name: "ProRes 4444 with alpha in MOV",
            file: "prores4444.mov",
            needs: &["prores_ks"],
            spec: tm::Numbered {
                codec: &["-c:v", "prores_ks", "-profile:v", "4", "-pix_fmt", "yuva444p10le", "-alpha_bits", "16"],
                alpha: Some("X"),
                ..Default::default()
            },
        },
        Case {
            name: "ProRes 422 HQ in MXF",
            file: "prores422hq.mxf",
            needs: &["prores_ks"],
            spec: tm::Numbered {
                rate: "25",
                codec: &["-c:v", "prores_ks", "-profile:v", "3", "-pix_fmt", "yuv422p10le"],
                ..Default::default()
            },
        },
        Case {
            name: "DNxHR HQ in MXF",
            file: "dnxhr_hq.mxf",
            needs: &["dnxhd"],
            spec: tm::Numbered {
                rate: "25",
                codec: &["-c:v", "dnxhd", "-profile:v", "dnxhr_hq", "-pix_fmt", "yuv422p"],
                ..Default::default()
            },
        },
        Case {
            name: "DNxHR HQX 10-bit in MOV",
            file: "dnxhr_hqx.mov",
            needs: &["dnxhd"],
            spec: tm::Numbered {
                rate: "30000/1001",
                codec: &["-c:v", "dnxhd", "-profile:v", "dnxhr_hqx", "-pix_fmt", "yuv422p10le"],
                ..Default::default()
            },
        },
        Case {
            name: "H.264 8-bit long GOP with B-frames in MP4",
            file: "h264_longgop.mp4",
            needs: &["libx264"],
            spec: tm::Numbered {
                rate: "30000/1001",
                seconds: 8.0,
                codec: &["-c:v", "libx264", "-pix_fmt", "yuv420p", "-bf", "3", "-g", "60", "-preset", "veryfast"],
                ..Default::default()
            },
        },
        Case {
            name: "H.264 High 4:2:2 10-bit in MOV",
            file: "h264_422_10.mov",
            needs: &["libx264"],
            spec: tm::Numbered {
                codec: &["-c:v", "libx264", "-profile:v", "high422", "-pix_fmt", "yuv422p10le", "-bf", "3", "-g", "24"],
                ..Default::default()
            },
        },
        Case {
            name: "H.264 High 4:2:2 10-bit in MXF",
            file: "h264_422_10.mxf",
            needs: &["libx264"],
            spec: tm::Numbered {
                rate: "25",
                codec: &["-c:v", "libx264", "-profile:v", "high422", "-pix_fmt", "yuv422p10le", "-bf", "3", "-g", "25"],
                ..Default::default()
            },
        },
        Case {
            name: "HEVC Main10 open GOP in MP4",
            file: "hevc_main10.mp4",
            needs: &["libx265"],
            spec: tm::Numbered {
                seconds: 6.0,
                codec: &[
                    "-c:v",
                    "libx265",
                    "-pix_fmt",
                    "yuv420p10le",
                    "-x265-params",
                    "log-level=error:keyint=48:min-keyint=48:open-gop=1:bframes=4",
                ],
                ..Default::default()
            },
        },
        Case {
            name: "H.264 in MPEG-TS, short GOP (reference case)",
            file: "cam.ts",
            needs: &["libx264"],
            spec: tm::Numbered {
                rate: "25",
                seconds: 8.0,
                codec: &["-c:v", "libx264", "-g", "5", "-bf", "3", "-pix_fmt", "yuv420p"],
                ..Default::default()
            },
        },
        Case {
            name: "H.264 in MPEG-TS, long open GOP, non-zero start",
            file: "longgop.ts",
            needs: &["libx264"],
            spec: tm::Numbered {
                rate: "30000/1001",
                seconds: 10.0,
                codec: &["-c:v", "libx264", "-pix_fmt", "yuv420p", "-x264-params", "keyint=90:open-gop=1:bframes=3"],
                extra: &["-output_ts_offset", "3600.5"],
                ..Default::default()
            },
        },
        Case {
            name: "H.264 VFR with a 600-tick time base (reference case)",
            file: "vfr600.mp4",
            needs: &["libx264"],
            spec: tm::Numbered {
                rate: "120",
                seconds: 6.0,
                // 1/15, 1/30 and 1/24 s frames, as test_variable_frame_rate_with_a_600_tick_time_base.
                pts: Some(
                    "(floor(N/10)*51+if(eq(mod(N,10),9),47,if(eq(mod(N,10),8),43,if(eq(mod(N,10),7),38,if(eq(mod(N,10),6),33,if(eq(mod(N,10),5),25,if(eq(mod(N,10),4),21,if(eq(mod(N,10),3),17,if(eq(mod(N,10),2),12,if(eq(mod(N,10),1),8,0))))))))))/120",
                ),
                codec: &["-c:v", "libx264", "-pix_fmt", "yuv420p", "-bf", "3"],
                extra: &["-video_track_timescale", "600"],
                ..Default::default()
            },
        },
    ]
}

fn make(case: &Case, dir: &Path) -> Option<PathBuf> {
    if let Some(missing) = case.needs.iter().find(|e| !tm::has_encoder(e)) {
        // Only acceptable where the test ffmpeg is an LGPL build without x264/x265; CI sets
        // SPLICE_TEST_REQUIRE_ALL=1 wherever the encoders are available.
        assert!(std::env::var_os("SPLICE_TEST_REQUIRE_ALL").is_none(), "test ffmpeg lacks {missing}");
        eprintln!("SKIP {}: the test ffmpeg has no {missing} encoder", case.name);
        return None;
    }
    Some(tm::numbered(&dir.join(case.file), &case.spec))
}

#[test]
fn every_codec_and_container_decodes_and_seeks_exactly() {
    let dir = tm::scratch("exact");
    let mut failures = Vec::new();
    for case in cases() {
        let Some(path) = make(&case, &dir) else { continue };
        let result = std::panic::catch_unwind(|| check(&path, &VideoOptions::default(), 40));
        match result {
            Ok(r) => eprintln!("PASS {}: {r:?}", case.name),
            Err(e) => {
                let msg = e
                    .downcast_ref::<String>()
                    .cloned()
                    .or_else(|| e.downcast_ref::<&str>().map(|s| s.to_string()))
                    .unwrap_or_default();
                failures.push(format!("{}: {msg}", case.name));
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
    assert!(failures.is_empty(), "failures:\n{}", failures.join("\n"));
}

/// Pictures without times of their own are counted from a keyframe, where a decoder that drops the
/// leading pictures of an open group comes up short: each is found from further back, whatever was
/// sought before, and none of an intact file is given up as damaged.
#[test]
fn every_picture_of_an_intact_file_without_times_is_found() {
    let dir = tm::scratch("no-times");
    const OPEN: &[&str] =
        &["-c:v", "libx264", "-pix_fmt", "yuv420p", "-x264-params", "keyint=24:open-gop=1:bframes=3:scenecut=0"];
    const MPEG4: &[&str] = &["-c:v", "mpeg4", "-vtag", "XVID", "-q:v", "3", "-g", "12", "-bf", "2"];
    const MPEG2: &[&str] = &["-c:v", "mpeg2video", "-q:v", "3", "-g", "15", "-bf", "2"];
    for (file, codec, needs) in [
        ("mpeg4.avi", MPEG4, &["mpeg4"]),
        ("mpeg2.avi", MPEG2, &["mpeg2video"]),
        ("raw.m2v", MPEG2, &["mpeg2video"]),
        ("open.avi", OPEN, &["libx264"]),
    ] {
        let spec = tm::Numbered { rate: "24", seconds: 5.0, codec, ..Default::default() };
        let case = Case { name: file, file, needs, spec };
        let Some(path) = make(&case, &dir) else { continue };
        let mut dec = VideoDecoder::open(&path, &VideoOptions::default()).unwrap();
        assert_ne!(dec.index().numbering, Numbering::Timestamps, "{file}");
        let n = dec.info().frame_count as u64;
        assert_eq!(n, 120, "{file}");
        // 47 has no factor in common with 120: each once, far from the last.
        let bad: Vec<_> = (0..n)
            .map(|i| (i * 47 + n - 1) % n)
            .filter_map(|t| match dec.seek_frame(t) {
                Ok(f) if f.frame_number == t && shown_number(&f) == t => None,
                Ok(f) => Some((t, format!("frame {} showing {}", f.frame_number, shown_number(&f)))),
                Err(e) => Some((t, e.to_string())),
            })
            .collect();
        assert!(bad.is_empty(), "{file}: {} of {n}: {bad:?}", bad.len());
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The container starts at the audio's first sample and the picture later on a 1/600 time
/// base (the reference app's "container start that is not on the picture time base" case).
#[test]
fn container_start_not_on_the_picture_time_base() {
    if !tm::has_encoder("libx264") {
        assert!(std::env::var_os("SPLICE_TEST_REQUIRE_ALL").is_none());
        return;
    }
    let dir = tm::scratch("offstart");
    let plain = tm::numbered(
        &dir.join("plain.mp4"),
        &tm::Numbered {
            rate: "30000/1001",
            seconds: 6.0,
            codec: &["-c:v", "libx264", "-g", "12", "-bf", "2", "-pix_fmt", "yuv420p"],
            ..Default::default()
        },
    );
    let source = dir.join("off-start.mov");
    tm::ffmpeg(&[
        "-itsoffset",
        "0.25",
        "-i",
        &plain.to_string_lossy(),
        "-itsoffset",
        "0.011995",
        "-f",
        "lavfi",
        "-i",
        "sine=r=44100:d=5",
        "-map",
        "0:v",
        "-map",
        "1:a",
        "-c:v",
        "copy",
        "-c:a",
        "pcm_s16le",
        "-video_track_timescale",
        "600",
        &source.to_string_lossy(),
    ]);
    let r = check(&source, &VideoOptions::default(), 60);
    eprintln!("PASS off-start: {r:?}");
    let dec = VideoDecoder::open(&source, &VideoOptions::default()).unwrap();
    // The picture starts about 0.238 s after the container (which starts with the audio).
    let offset = dec.info().start_offset.to_f64();
    assert!((offset - 0.238).abs() < 0.002, "start offset {offset}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Hardware decode returns the same exact frames as software, or falls back to software.
/// With `SPLICE_TEST_HW=vaapi` (or d3d11va) the hardware decoder must actually be used.
#[test]
fn hardware_decode_is_exact_or_falls_back() {
    let required = std::env::var("SPLICE_TEST_HW").ok();
    let api = match required.as_deref() {
        Some("vaapi") => Some(HwApi::Vaapi),
        Some("d3d11va") => Some(HwApi::D3d11va),
        Some("d3d12va") => Some(HwApi::D3d12va),
        _ => None,
    };
    let dir = tm::scratch("hw");
    for case in cases() {
        if !matches!(case.file, "h264_longgop.mp4" | "hevc_main10.mp4" | "longgop.ts") {
            continue;
        }
        let Some(path) = make(&case, &dir) else { continue };
        let pref = match api {
            Some(a) => HwPreference::Api(a, std::env::var("SPLICE_VAAPI_DEVICE").ok()),
            None => HwPreference::Auto,
        };
        let options = VideoOptions { hw: pref, ..Default::default() };
        let r = check(&path, &options, 20);
        eprintln!("PASS {} with {:?}: {r:?}", case.name, r.decoder);
        if let Some(a) = api {
            assert_eq!(r.decoder, DecoderKind::Hardware(a), "{}: hardware decoder not used", case.name);
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Asking for a hardware API the system does not have decodes in software.
#[test]
fn missing_hardware_falls_back_to_software() {
    if !tm::has_encoder("prores_ks") {
        return;
    }
    let dir = tm::scratch("fallback");
    let path = tm::numbered(
        &dir.join("p.mov"),
        &tm::Numbered { seconds: 1.0, codec: &["-c:v", "prores_ks", "-profile:v", "3"], ..Default::default() },
    );
    // ProRes has no hardware decoder on these systems, so every API must fall back.
    for api in [HwApi::Vaapi, HwApi::D3d11va, HwApi::D3d12va] {
        let options = VideoOptions { hw: HwPreference::Api(api, None), ..Default::default() };
        let mut dec = VideoDecoder::open(&path, &options).unwrap();
        assert!(dec.hw_status().active.is_none(), "{api:?}: {:?}", dec.hw_status());
        let f = dec.seek_frame(7).unwrap();
        assert_eq!(f.decoder, DecoderKind::Software);
        assert_eq!(shown_number(&f), 7);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// An intra-only MOV whose picture track starts late (an empty edit) and whose container
/// starts with the audio: the container index must agree with the packets, and seeks stay exact.
#[test]
fn intra_only_mov_with_an_edit_list() {
    if !tm::has_encoder("prores_ks") {
        return;
    }
    let dir = tm::scratch("edit-list");
    let plain = tm::numbered(
        &dir.join("p.mov"),
        &tm::Numbered {
            rate: "25",
            seconds: 4.0,
            codec: &["-c:v", "prores_ks", "-profile:v", "1"],
            ..Default::default()
        },
    );
    for (video, audio) in [("0.25", "0.011995"), ("1.5", "0")] {
        let source = dir.join(format!("edit-{video}.mov"));
        tm::ffmpeg(&[
            "-itsoffset",
            video,
            "-i",
            &plain.to_string_lossy(),
            "-itsoffset",
            audio,
            "-f",
            "lavfi",
            "-i",
            "sine=r=48000:d=5",
            "-map",
            "0:v",
            "-map",
            "1:a",
            "-c:v",
            "copy",
            "-c:a",
            "pcm_s16le",
            "-video_track_timescale",
            "600",
            &source.to_string_lossy(),
        ]);
        let r = check(&source, &VideoOptions::default(), 40);
        eprintln!("PASS edit list +{video}s: {r:?}");
        assert_eq!(r.index, IndexSource::Container);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A cut out of a Matroska file kept as it was, its first pictures before zero: FFmpeg gives those
/// no timestamp at all, so a keyframe's place on the clock is not where it is in the file.
#[test]
fn matroska_with_pictures_before_zero() {
    if !tm::has_encoder("libx264") {
        assert!(std::env::var_os("SPLICE_TEST_REQUIRE_ALL").is_none());
        return;
    }
    let dir = tm::scratch("before-zero");
    // Groups longer than what is before zero, and several of them in it.
    let steady = [("25", "0.4"), ("25", "1.5"), ("5", "0.4"), ("5", "1.7")].map(|(g, b)| (g, b, None));
    // The last before zero stays on until half a second after it.
    let paused = ("5", "0.4", Some("(N+15*gte(N,10)+0.1)/25"));
    for (gop, before, pts) in steady.into_iter().chain([paused]) {
        let codec = ["-c:v", "libx264", "-g", gop, "-bf", "2", "-pix_fmt", "yuv420p"];
        let spec = tm::Numbered { rate: "25", seconds: 5.0, codec: &codec, pts, ..Default::default() };
        let plain = tm::numbered(&dir.join("plain.mkv"), &spec);
        let file = dir.join(format!("{gop}-{before}.mkv"));
        let (from, to, early) = (plain.to_string_lossy(), file.to_string_lossy(), format!("-{before}"));
        tm::ffmpeg(&["-itsoffset", &early, "-i", &from, "-c", "copy", "-avoid_negative_ts", "disabled", &to]);
        let what = format!("groups of {gop}, {before} s before zero, {pts:?}");
        // (ffprobe counts only the pictures that have a time.)
        let mut dec = VideoDecoder::open(&file, &VideoOptions::default()).unwrap();
        assert_eq!((dec.info().frame_count, dec.index().numbering), (125, Numbering::Timestamps), "{what}");
        // (There is nothing else in the file that could begin it.)
        assert_eq!(dec.info().start_offset.to_f64(), 0.0, "{what}");
        for n in 0..125 {
            assert_eq!(shown_number(&dec.next_frame().unwrap().unwrap()), n, "{what}: played");
        }
        let mut rng = tm::Rng::new(125);
        for t in (0..125).chain((0..60).map(|_| rng.below(124))) {
            assert_eq!(shown_number(&dec.seek_frame(t).unwrap()), t, "{what}: seek {t}");
            assert_eq!(dec.last_seek.attempts, 1, "{what}: seek {t}");
            // (From its own group, or the one before.)
            assert!(dec.last_seek.frames_decoded <= 2 * gop.parse::<u32>().unwrap(), "{what}: {:?}", dec.last_seek);
            if t < 124 {
                assert_eq!(shown_number(&dec.next_frame().unwrap().unwrap()), t + 1, "{what}: after seek {t}");
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Further before zero than FFmpeg finds a keyframe there, and codecs whose pictures are in the file as
/// they are shown, some made of others that are not shown.
#[test]
fn matroska_far_before_zero() {
    const VP8: &[&str] = &["-c:v", "libvpx", "-deadline", "realtime", "-b:v", "2M", "-g", "25", "-pix_fmt", "yuv420p"];
    const VP9: &[&str] = &["-c:v", "libvpx-vp9", "-cpu-used", "5", "-b:v", "400k", "-auto-alt-ref", "6"];
    let dir = tm::scratch("far-before-zero");
    let log = dir.join("log").to_string_lossy().into_owned();
    for (name, codec, two) in [("VP8", VP8, false), ("VP9 with layers", VP9, true)] {
        if !tm::has_encoder(codec[1]) {
            assert!(std::env::var_os("SPLICE_TEST_REQUIRE_ALL").is_none());
            continue;
        }
        let plain = dir.join("plain.mkv");
        for pass in if two { &["1", "2"][..] } else { &[""] } {
            let layers =
                ["-lag-in-frames", "25", "-g", "60", "-pix_fmt", "yuv420p", "-pass", *pass, "-passlogfile", &log];
            let codec = [codec, if two { &layers } else { &[] }].concat();
            tm::numbered(&plain, &tm::Numbered { rate: "25", seconds: 5.0, codec: &codec, ..Default::default() });
        }
        for before in ["1", "2.9", "3.64"] {
            let file = dir.join("early.mkv");
            let (from, to, early) = (plain.to_string_lossy(), file.to_string_lossy(), format!("-{before}"));
            tm::ffmpeg(&["-itsoffset", &early, "-i", &from, "-c", "copy", "-avoid_negative_ts", "disabled", &to]);
            let mut dec = VideoDecoder::open(&file, &VideoOptions::default()).unwrap();
            let what = format!("{name}, {before} s before zero");
            assert_eq!((dec.info().frame_count, dec.index().numbering), (125, Numbering::Timestamps), "{what}");
            for n in 0..125 {
                assert_eq!(shown_number(&dec.next_frame().unwrap().unwrap()), n, "{what}: played");
            }
            for n in (0..125).map(|i| (i * 47 + 124) % 125) {
                let f = dec.seek_frame(n).unwrap_or_else(|e| panic!("{what}: seek {n}: {e}"));
                assert_eq!((f.frame_number, shown_number(&f)), (n, n), "{what}: seek");
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Several pictures at one time (a recorder that stuttered, a cut out of a variable-rate file):
/// the last of them is the frame, and all others keep their own.
#[test]
fn of_pictures_at_one_time_the_last_is_the_frame() {
    let dir = tm::scratch("one-time");
    // Pictures 10 and 11 at one time, and 23, 24 and 25.
    let pts = "(N-gte(N,11)-gte(N,24)-gte(N,25)+0.1)/25";
    let expected: Vec<u64> = (0..50).filter(|n| ![10, 23, 24].contains(n)).collect();
    let x264 = |bf, gop| ["-c:v", "libx264", "-g", gop, "-bf", bf, "-sc_threshold", "0", "-pix_fmt", "yuv420p"];
    let cases: [(&str, &str, &[&str]); 5] = [
        ("intra.mkv", "ffv1", &["-c:v", "ffv1"]),
        ("forward.mkv", "libx264", &x264("0", "10")),
        ("reordered.mkv", "libx264", &x264("2", "10")),
        // The second of the two is a keyframe.
        ("key.mkv", "libx264", &x264("0", "11")),
        ("reordered-key.mkv", "libx264", &x264("2", "11")),
    ];
    for (name, encoder, codec) in cases {
        if !tm::has_encoder(encoder) {
            assert!(std::env::var_os("SPLICE_TEST_REQUIRE_ALL").is_none());
            continue;
        }
        let spec = tm::Numbered { rate: "25", seconds: 2.0, codec, pts: Some(pts), ..Default::default() };
        let file = tm::numbered(&dir.join(name), &spec);
        let mut dec = VideoDecoder::open(&file, &VideoOptions::default()).unwrap();
        let what = format!("{name} {:?}", dec.index().numbering);
        let mut played = Vec::new();
        while let Some(f) = dec.next_frame().unwrap() {
            assert_eq!(f.frame_number, played.len() as u64, "{what}");
            played.push(shown_number(&f));
        }
        assert_eq!(played, expected, "{what}: played");
        assert_eq!(dec.info().frame_count, 47, "{what}");
        for (n, &shown) in expected.iter().enumerate().rev() {
            assert_eq!(shown_number(&dec.seek_frame(n as u64).unwrap()), shown, "{what}: seek {n}");
            assert_eq!(dec.last_seek.attempts, 1, "{what}: seek {n}");
            if let Some(&next) = expected.get(n + 1) {
                assert_eq!(shown_number(&dec.next_frame().unwrap().unwrap()), next, "{what}: after seek {n}");
            }
        }
        // Another seek right after one to such a frame.
        dec.seek_frame(10).unwrap();
        assert_eq!((shown_number(&dec.seek_frame(3).unwrap()), dec.last_seek.attempts), (3, 1), "{what}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}
