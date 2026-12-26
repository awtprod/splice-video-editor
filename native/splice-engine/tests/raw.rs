//! Camera RAW through the engine, on a software GPU: a CinemaDNG sequence's frames at their
//! times, developed as the reference's developer does (the CPU developer, itself held to
//! `raw_bayer.py`), settings applied per clip and changed live, missing frame numbers holding
//! the previous picture, a repaired frame showing at once, the monitor's preview debayer, and
//! vendor formats without a decoder refused (export) or slated (monitor), or replaced by an
//! attached proxy.

mod common;

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use splice_engine::plan::Strictness;
use splice_engine::{Engine, EngineOptions, NoticeKind};
use splice_model::Project;
use splice_raw::develop::{Develop, Plane, Sensor};
use splice_raw::fixtures::{DngSpec, write_sequence};
use splice_raw::settings::{RawFormat, RawSettings, RawSettingsInput};
use splice_render::{Encoding, Gpu};

fn project(value: Value) -> Project {
    splice_model::migrate::open_any(&value.to_string()).expect("project opens").project
}

fn dir(name: &str) -> PathBuf {
    let base = std::env::var_os("SPLICE_TEST_TMP").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    let d = base.join(format!("engine-raw-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn engine(gpu: &Gpu) -> Engine {
    Engine::new(gpu, EngineOptions::default())
}

/// Straight R'G'B'A signal of a rendered frame.
fn render(
    e: &mut Engine,
    gpu: &Gpu,
    p: &Project,
    frame: i64,
    strict: Strictness,
) -> (u32, Vec<f32>, Vec<splice_engine::Notice>) {
    let (tex, enc, report) = e.render_frame(gpu, p, frame, p.width, p.height, strict).expect("render");
    assert_eq!(enc, Encoding::Signal);
    let (w, _h, px) = splice_render::read_texture(gpu, &tex).expect("read back");
    (w, px, report.notices)
}

fn at(px: &[f32], w: u32, x: u32, y: u32) -> [f32; 3] {
    let i = ((y * w + x) * 4) as usize;
    [px[i], px[i + 1], px[i + 2]]
}

/// The marker's left edge (the 4×4 near-white block on rows 0-3), from row 1.
fn marker(px: &[f32], w: u32) -> u32 {
    (0..w).find(|&x| at(px, w, x, 1)[1] > 0.9).expect("marker")
}

fn sequence_project(first: &Path, settings: Value) -> Project {
    project(json!({
        "name": "raw", "width": 96, "height": 64, "fps": 24,
        "media": [{"id": "r", "name": "A001_000001.dng", "src": first.to_string_lossy(), "type": "video",
                   "duration": 0.5, "raw": true, "fps": 24}],
        "clips": [{"id": "c", "mediaId": "r", "type": "video", "track": 1, "start": 0, "duration": 0.5, "in": 0,
                   "rawSettings": settings}]
    }))
}

fn developed(path: &Path, settings: &str, step: u32) -> (u32, Vec<u16>) {
    let (bytes, meta) = splice_raw::dng::read(path).unwrap();
    let plane =
        Plane { width: meta.width, height: meta.height, data: splice_raw::dng::bayer_plane(&bytes, &meta).unwrap() };
    let input: RawSettingsInput = serde_json::from_str(settings).unwrap();
    let s = RawSettings::normalize(Some(&input), RawFormat::Cinemadng, None).unwrap();
    let d = Develop::new(&Sensor::from(&meta), &s, step, "f").unwrap();
    (d.out_width, d.develop_cpu(&plane).unwrap())
}

#[test]
fn dng_sequences_develop_each_frame_at_its_time_with_live_settings() {
    let Some(gpu) = common::gpu() else { return };
    let d = dir("seq");
    let files = write_sequence(&d, "A001_", 12, &DngSpec::default()).unwrap();
    let clip = r#"{"decodeUsing":"clip","exposure":1.0,"kelvin":7200,"tint":10,"highlightRecovery":true}"#;
    let p = sequence_project(&files[0], serde_json::from_str(clip).unwrap());
    let mut e = engine(&gpu);
    for frame in [0i64, 5, 11] {
        let (w, px, notices) = render(&mut e, &gpu, &p, frame, Strictness::Export);
        assert!(notices.is_empty(), "{notices:?}");
        // Frame N's marker is at 4N.
        assert_eq!(marker(&px, w), 4 * frame as u32, "frame {frame}");
        let (dw, want) = developed(&files[frame as usize], clip, 1);
        for (x, y) in [(16, 16), (48, 16), (80, 16), (16, 48), (48, 48), (80, 48)] {
            let got = at(&px, w, x, y);
            for c in 0..3 {
                let expect = want[((y * dw + x) * 3) as usize + c] as f32 / 65535.0;
                assert!(
                    (got[c] - expect).abs() < 1.5 / 1023.0,
                    "frame {frame} ({x},{y}) channel {c}: {} vs {expect}",
                    got[c]
                );
            }
        }
    }
    // A settings change shows at once (no stale developed frame): camera metadata is darker.
    let (w, bright, _) = render(&mut e, &gpu, &p, 5, Strictness::Export);
    let camera = sequence_project(&files[0], json!({"decodeUsing": "camera"}));
    let (_, plain, _) = render(&mut e, &gpu, &camera, 5, Strictness::Export);
    assert!(at(&bright, w, 16, 16)[1] > at(&plain, w, 16, 16)[1] + 0.1);
    // The monitor develops at the clip's preview debayer (half by default), within the
    // reference's preview/export parity of 2 8-bit codes on the patches.
    let (_, half, _) = render(&mut e, &gpu, &p, 5, Strictness::Monitor);
    for (x, y) in [(16, 16), (48, 48), (80, 16)] {
        let (a, b) = (at(&half, w, x, y), at(&bright, w, x, y));
        for c in 0..3 {
            assert!((a[c] - b[c]).abs() * 255.0 <= 2.0, "({x},{y}) {c}: half {} full {}", a[c], b[c]);
        }
    }
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn missing_frame_numbers_hold_and_repaired_frames_show() {
    let Some(gpu) = common::gpu() else { return };
    let d = dir("gaps");
    let files = write_sequence(&d, "A001_", 8, &DngSpec::default()).unwrap();
    std::fs::remove_file(&files[3]).unwrap();
    let p = sequence_project(&files[0], json!({}));
    let mut e = engine(&gpu);
    let shown: Vec<u32> = (0..8).map(|f| marker(&render(&mut e, &gpu, &p, f, Strictness::Export).1, 96) / 4).collect();
    assert_eq!(shown, [0, 1, 2, 2, 4, 5, 6, 7]);
    let (_, _, notices) = render(&mut e, &gpu, &p, 3, Strictness::Monitor);
    assert!(
        notices.iter().any(
            |n| matches!(&n.kind, NoticeKind::Warning(w) if w.contains("missing frames 4 (previous picture held)"))
        ),
        "{notices:?}"
    );
    // Repair frame 3 (file 000003) with frame 9's picture: the same engine shows it.
    std::thread::sleep(std::time::Duration::from_millis(20));
    splice_raw::fixtures::write_dng(&files[2], &DngSpec { frame_index: 9, ..Default::default() }).unwrap();
    assert_eq!(marker(&render(&mut e, &gpu, &p, 2, Strictness::Export).1, 96), 36);
    // ... and the held frame after it too.
    assert_eq!(marker(&render(&mut e, &gpu, &p, 3, Strictness::Export).1, 96), 36);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn vendor_raw_without_a_decoder_is_refused_or_slated_or_proxied() {
    let Some(gpu) = common::gpu() else { return };
    let d = dir("vendor");
    let r3d = d.join("A001_C002.R3D");
    std::fs::write(&r3d, vec![0u8; 4096]).unwrap();
    let proxy = d.join("proxy.mov");
    splice_testmedia::ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "color=c=0xd0d0d0:s=96x64:r=24:d=1",
        "-c:v",
        "ffv1",
        "-pix_fmt",
        "yuv444p",
        &proxy.to_string_lossy(),
    ]);
    let media = |extra: Value| {
        let mut m = json!({"id": "r", "name": "A001_C002.R3D", "src": r3d.to_string_lossy(), "type": "video",
                           "duration": 1, "raw": true, "fps": 24, "width": 96, "height": 64, "rawFormat": "r3d"});
        m.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        m
    };
    let make = |m: Value| {
        project(json!({"name": "v", "width": 96, "height": 64, "fps": 24, "media": [m],
            "clips": [{"id": "c", "mediaId": "r", "type": "video", "track": 1, "start": 0, "duration": 1, "in": 0}]}))
    };
    let have_redline = splice_raw::vendor::resolve("r3d").available;
    if have_redline {
        eprintln!("skipped: REDline is installed here");
        return;
    }
    let p = make(media(json!({})));
    let mut e = engine(&gpu);
    let err = e.render_frame(&gpu, &p, 3, 96, 64, Strictness::Export).expect_err("refused").to_string();
    assert!(err.contains("REDCODE RAW") && err.contains("RAW Decoders"), "{err}");
    let (w, px, notices) = render(&mut e, &gpu, &p, 3, Strictness::Monitor);
    assert!(notices.iter().any(|n| matches!(&n.kind, NoticeKind::NoPicture(m) if m.contains("RAW Decoders"))));
    let slate = at(&px, w, 48, 32);
    assert!((slate[1] - 0x22 as f32 / 255.0).abs() < 0.01, "{slate:?}");
    let p = make(media(json!({"rawAttachedProxy": proxy.to_string_lossy()})));
    let (w, px, _) = render(&mut e, &gpu, &p, 3, Strictness::Export);
    assert!(at(&px, w, 48, 32)[0] > 0.75);
    // A whole export: the programme decision reads the proxy that plays, never the RAW file
    // FFmpeg cannot open.
    let out = d.join("proxied.mov");
    let options = splice_engine::ExportOptions::picture(splice_engine::encode::VideoCodec::parse("prores_hq").unwrap());
    splice_engine::export(&mut engine(&gpu), &gpu, &p, &out, options).expect("exports through its attached proxy");
    let _ = std::fs::remove_dir_all(&d);
}

/// Apple ProRes RAW goes through FFmpeg's `prores_raw` decoder to a Bayer plane, developed as
/// the reference develops it (gains relative to 5600 K, no camera matrix, the chosen curve).
/// No ProRes RAW encoder exists, so a Bayer `rawvideo` stand-in in NUT takes its place (as the
/// reference's own test uses a Bayer stand-in); it needs an FFmpeg with the NUT demuxer (not
/// Splice's minimal release build, so CI skips it and says so).
#[test]
fn prores_raw_develops_the_bayer_pictures_ffmpeg_decodes() {
    let Some(gpu) = common::gpu() else { return };
    let d = dir("prores-raw");
    let (w, h) = (64u32, 48u32);
    let mut raw = Vec::new();
    for f in 0..6u32 {
        for y in 0..h {
            for x in 0..w {
                let v: u16 = match ((y & 1) << 1) | (x & 1) {
                    0 => 8000 + f as u16 * 1000,
                    3 => 4000,
                    _ => 16000,
                };
                raw.extend_from_slice(&v.to_le_bytes());
            }
        }
    }
    let plane_path = d.join("plane.raw");
    std::fs::write(&plane_path, &raw).unwrap();
    let stand_in = d.join("A001.nut");
    splice_testmedia::ffmpeg(&[
        "-f",
        "rawvideo",
        "-pix_fmt",
        "bayer_rggb16le",
        "-s",
        "64x48",
        "-r",
        "24",
        "-i",
        &plane_path.to_string_lossy(),
        "-c:v",
        "copy",
        &stand_in.to_string_lossy(),
    ]);
    if splice_media::bayer::info(&stand_in).is_err() {
        eprintln!("skipped: this FFmpeg cannot read the NUT stand-in");
        return;
    }
    let make = |settings: Value| {
        project(json!({"name": "pr", "width": 64, "height": 48, "fps": 24,
            "media": [{"id": "r", "name": "A001.mov", "src": stand_in.to_string_lossy(), "type": "video", "duration": 0.25,
                       "raw": true, "rawFormat": "prores_raw", "fps": 24}],
            "clips": [{"id": "c", "mediaId": "r", "type": "video", "track": 1, "start": 0, "duration": 0.25, "in": 0,
                       "rawSettings": settings}]}))
    };
    let mut e = engine(&gpu);
    let expect = |frame: u32, settings: &str| {
        let data: Vec<u16> = raw[(frame * w * h * 2) as usize..((frame + 1) * w * h * 2) as usize]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        let input: RawSettingsInput = serde_json::from_str(settings).unwrap();
        let s = RawSettings::normalize(Some(&input), RawFormat::ProresRaw, None).unwrap();
        let dev = Develop::prores_raw(w, h, [0, 1, 1, 2], &s, 1).unwrap();
        dev.develop_cpu(&Plane { width: w, height: h, data }).unwrap()
    };
    for (settings, frame) in [(r#"{}"#, 3u32), (r#"{"decodeUsing":"clip","exposure":1.0,"kelvin":9000}"#, 4)] {
        let p = make(serde_json::from_str(settings).unwrap());
        let (pw, px, notices) = render(&mut e, &gpu, &p, frame as i64, Strictness::Export);
        assert!(notices.is_empty(), "{notices:?}");
        let want = expect(frame, settings);
        let got = at(&px, pw, 32, 24);
        for c in 0..3 {
            let wv = want[((24 * w + 32) * 3) as usize + c] as f32 / 65535.0;
            assert!((got[c] - wv).abs() < 1.5 / 1023.0, "{settings} frame {frame} channel {c}: {} vs {wv}", got[c]);
        }
    }
    // +1 EV doubles linear light (the reference's own check on its stand-in).
    let mut lin = |settings: &str| {
        let p = make(serde_json::from_str(settings).unwrap());
        let (pw, px, _) = render(&mut e, &gpu, &p, 2, Strictness::Export);
        at(&px, pw, 32, 24)[1]
    };
    let ratio = lin(r#"{"decodeUsing":"clip","exposure":1.0,"gamma":"linear"}"#)
        / lin(r#"{"decodeUsing":"clip","gamma":"linear"}"#);
    assert!((ratio - 2.0).abs() < 0.02, "{ratio}");
    let _ = std::fs::remove_dir_all(&d);
}

/// RAW inside a nested sequence and as a multicam angle draws what it draws flat, with the
/// clip's own settings; the nest cache sees the RAW settings, the sequence's files and the
/// monitor's preview debayer (a nest drawn for the monitor is never reused by the export, a
/// changed setting or a repaired frame is never served stale).
#[test]
fn raw_renders_inside_nests_and_multicam_angles_and_the_nest_cache_follows_it() {
    let Some(gpu) = common::gpu() else { return };
    let d = dir("nest");
    let files = write_sequence(&d, "A001_", 8, &DngSpec::default()).unwrap();
    let raw_media = json!({"id": "r", "name": "A001_000001.dng", "src": files[0].to_string_lossy(), "type": "video",
                           "duration": 8.0 / 24.0, "raw": true, "fps": 24});
    let bright = json!({"decodeUsing": "clip", "exposure": 1.0, "kelvin": 7200});
    let flat = |settings: &Value| {
        project(json!({"name": "flat", "width": 96, "height": 64, "fps": 24, "media": [raw_media.clone()],
            "clips": [{"id": "c", "mediaId": "r", "type": "video", "track": 1, "start": 0, "duration": 0.25, "in": 0,
                       "rawSettings": settings}]}))
    };
    let nested = |settings: &Value| {
        let child = json!({"name": "child", "width": 96, "height": 64, "fps": 24, "media": [raw_media.clone()],
            "clips": [{"id": "inner", "mediaId": "r", "type": "video", "track": 1, "start": 0, "duration": 0.25, "in": 0,
                       "rawSettings": settings}]});
        project(json!({"name": "parent", "width": 96, "height": 64, "fps": 24,
            "media": [{"id": "n", "name": "child", "src": "", "type": "video", "duration": 0.25, "nestedSequence": "child",
                       "nestedProject": child}],
            "clips": [{"id": "outer", "mediaId": "n", "type": "video", "track": 1, "start": 0, "duration": 0.25, "in": 0}]}))
    };
    let same = |a: &[f32], b: &[f32], what: &str| {
        let worst = a.iter().zip(b).map(|(x, y)| (x - y).abs()).fold(0f32, f32::max);
        assert!(worst < 1.0 / 1023.0, "{what}: differs by {worst}");
    };
    let mut e = engine(&gpu);
    let (w, want, _) = render(&mut e, &gpu, &flat(&bright), 3, Strictness::Export);
    // The monitor first (half debayer): the export must not reuse that nest frame.
    let _ = render(&mut e, &gpu, &nested(&bright), 3, Strictness::Monitor);
    let (_, got, notices) = render(&mut e, &gpu, &nested(&bright), 3, Strictness::Export);
    assert!(notices.is_empty(), "{notices:?}");
    same(&got, &want, "nested RAW against flat");
    assert_eq!(marker(&got, w), 12);
    // A changed setting inside the nest shows at once.
    let camera = json!({"decodeUsing": "camera"});
    let (_, plain_flat, _) = render(&mut e, &gpu, &flat(&camera), 3, Strictness::Export);
    let (_, plain_nest, _) = render(&mut e, &gpu, &nested(&camera), 3, Strictness::Export);
    same(&plain_nest, &plain_flat, "nested RAW after a settings change");
    assert!(at(&got, w, 16, 16)[1] > at(&plain_nest, w, 16, 16)[1] + 0.1);
    // A repaired frame in the sequence shows through the nest at once.
    std::thread::sleep(std::time::Duration::from_millis(20));
    splice_raw::fixtures::write_dng(&files[3], &DngSpec { frame_index: 7, ..Default::default() }).unwrap();
    let (_, repaired, _) = render(&mut e, &gpu, &nested(&camera), 3, Strictness::Export);
    assert_eq!(marker(&repaired, w), 28);

    // A multicam clip whose angle is the RAW clip, with its RAW settings.
    let mc = project(json!({"name": "mc", "width": 96, "height": 64, "fps": 24,
        "media": [raw_media.clone(),
                  {"id": "mc", "name": "MC", "src": "", "type": "video", "duration": 8.0 / 24.0,
                   "multicam": {"angles": [{"mediaId": "r"}], "audioMode": "camera1"}}],
        "clips": [{"id": "a", "mediaId": "mc", "type": "video", "track": 1, "start": 0, "duration": 0.25, "in": 0,
                   "multicamAngle": 0, "rawSettings": bright}]}));
    let (_, angle, notices) = render(&mut e, &gpu, &mc, 5, Strictness::Export);
    assert!(notices.is_empty(), "{notices:?}");
    let (_, flat5, _) = render(&mut e, &gpu, &flat(&bright), 5, Strictness::Export);
    same(&angle, &flat5, "RAW multicam angle against flat");
    let _ = std::fs::remove_dir_all(&d);
}

/// Two cards, each with a `shot.dng` of the same size and modification time but a different
/// picture: a two-shot export shows each card's own frame (the reviewer's case; the source
/// identity is the resolved folder and the file's own identity, not its name, size and time).
#[test]
fn same_named_dngs_on_two_cards_are_two_sources() {
    let Some(gpu) = common::gpu() else { return };
    let d = dir("two-cards");
    let (a, b) = (d.join("CARD_A").join("shot.dng"), d.join("CARD_B").join("shot.dng"));
    splice_raw::fixtures::write_dng(&a, &DngSpec::default()).unwrap();
    let brighter = DngSpec { patches: vec![[0.8, 0.8, 0.8]; 6], ..Default::default() };
    splice_raw::fixtures::write_dng(&b, &brighter).unwrap();
    assert_eq!(std::fs::metadata(&a).unwrap().len(), std::fs::metadata(&b).unwrap().len());
    let t = std::fs::metadata(&a).unwrap().modified().unwrap();
    std::fs::File::options().write(true).open(&b).unwrap().set_modified(t).unwrap();
    let m = |id: &str, p: &Path| {
        json!({"id": id, "name": "shot.dng", "src": p.to_string_lossy(), "type": "video", "duration": 5, "raw": true,
               "still": true})
    };
    let p = project(json!({"name": "cards", "width": 96, "height": 64, "fps": 24,
        "media": [m("a", &a), m("b", &b)],
        "clips": [{"id": "c1", "mediaId": "a", "type": "video", "track": 1, "start": 0, "duration": 1.0 / 24.0, "in": 0},
                  {"id": "c2", "mediaId": "b", "type": "video", "track": 1, "start": 1.0 / 24.0, "duration": 1.0 / 24.0, "in": 0}]}));
    let mut e = engine(&gpu);
    let (w, first, _) = render(&mut e, &gpu, &p, 0, Strictness::Export);
    let (_, second, _) = render(&mut e, &gpu, &p, 1, Strictness::Export);
    let (g1, g2) = (at(&first, w, 16, 40)[1], at(&second, w, 16, 40)[1]);
    assert!(g2 > g1 + 0.3, "card B's picture, not card A's again: {g1} then {g2}");
    // The same through a real export file.
    let out = d.join("cards.mov");
    let options = splice_engine::ExportOptions::picture(splice_engine::encode::VideoCodec::parse("prores_hq").unwrap());
    splice_engine::export(&mut engine(&gpu), &gpu, &p, &out, options).unwrap();
    let decoded = std::process::Command::new(splice_testmedia::ffmpeg_program())
        .args(["-v", "error", "-i", &out.to_string_lossy(), "-f", "rawvideo", "-pix_fmt", "rgb24", "-"])
        .output()
        .unwrap()
        .stdout;
    let frame = 96 * 64 * 3;
    assert_eq!(decoded.len(), 2 * frame);
    let px = |f: usize| decoded[f * frame + (40 * 96 + 16) * 3 + 1];
    assert!(px(1) > px(0) + 60, "exported frames {} then {}", px(0), px(1));
    let _ = std::fs::remove_dir_all(&d);
}

/// RAW develops before the colour chain: the developed frame is the clip's source, and a
/// grade (here saturation 0) applies after it, flat, on a RAW clip inside a nest, on the nest
/// clip over RAW, and on a RAW multicam angle. The export's programme decision counts a
/// developed RAW source as tagged BT.709 SDR, as the reference counts its intermediate: a
/// `source` export stays Rec. 709, a PQ master takes it as SDR, an HLG master (HLG sources
/// only) refuses it.
#[test]
fn colour_applies_after_the_raw_develop_everywhere_and_raw_counts_as_sdr_bt709() {
    let Some(gpu) = common::gpu() else { return };
    let d = dir("colour");
    let files = write_sequence(&d, "A001_", 6, &DngSpec::default()).unwrap();
    let raw_media = json!({"id": "r", "name": "A001_000001.dng", "src": files[0].to_string_lossy(), "type": "video",
                           "duration": 0.25, "raw": true, "fps": 24});
    let grey = json!({"saturation": 0});
    let clip = |id: &str, media: &str, colour: Option<&Value>| {
        let mut c = json!({"id": id, "mediaId": media, "type": "video", "track": 1, "start": 0, "duration": 0.25, "in": 0,
                           "rawSettings": {"decodeUsing": "clip", "exposure": 0.5}});
        if let Some(col) = colour {
            c["color"] = col.clone();
        }
        c
    };
    let flat = |colour: Option<&Value>| {
        project(json!({"name": "f", "width": 96, "height": 64, "fps": 24, "media": [raw_media.clone()],
            "clips": [clip("c", "r", colour)]}))
    };
    let nested = |inner: Option<&Value>, outer: Option<&Value>| {
        let child = json!({"name": "child", "width": 96, "height": 64, "fps": 24, "media": [raw_media.clone()],
            "clips": [clip("inner", "r", inner)]});
        let mut o =
            json!({"id": "outer", "mediaId": "n", "type": "video", "track": 1, "start": 0, "duration": 0.25, "in": 0});
        if let Some(col) = outer {
            o["color"] = col.clone();
        }
        project(json!({"name": "p", "width": 96, "height": 64, "fps": 24,
            "media": [{"id": "n", "name": "child", "src": "", "type": "video", "duration": 0.25, "nestedSequence": "child",
                       "nestedProject": child}], "clips": [o]}))
    };
    let mc = |colour: Option<&Value>| {
        let mut c = clip("a", "mc", colour);
        c["multicamAngle"] = json!(0);
        project(json!({"name": "mc", "width": 96, "height": 64, "fps": 24,
            "media": [raw_media.clone(), {"id": "mc", "name": "MC", "src": "", "type": "video", "duration": 0.25,
                       "multicam": {"angles": [{"mediaId": "r"}], "audioMode": "camera1"}}],
            "clips": [c]}))
    };
    let mut e = engine(&gpu);
    // The red patch (top middle).
    let red = |e: &mut Engine, p: &Project| {
        let (w, px, notices) = render(e, &gpu, p, 2, Strictness::Export);
        assert!(notices.iter().all(|n| !matches!(n.kind, NoticeKind::NotRenderedYet(_))), "{notices:?}");
        at(&px, w, 48, 16)
    };
    let plain = red(&mut e, &flat(None));
    assert!(plain[0] > plain[1] + 0.2, "the red patch is red: {plain:?}");
    for (what, p) in [
        ("flat", flat(Some(&grey))),
        ("inside a nest", nested(Some(&grey), None)),
        ("on the nest clip", nested(None, Some(&grey))),
        ("multicam angle", mc(Some(&grey))),
    ] {
        let c = red(&mut e, &p);
        assert!((c[0] - c[1]).abs() < 0.01 && (c[1] - c[2]).abs() < 0.01, "{what}: graded after the develop: {c:?}");
    }
    // The programme decision with RAW sources (ungraded: an HDR master refuses grades on
    // SDR clips, which is the colour slice's rule, not RAW's).
    use splice_engine::export::ColorSpace;
    let export = |space: ColorSpace, codec: &str| {
        let mut o = splice_engine::ExportOptions::picture(splice_engine::encode::VideoCodec::parse(codec).unwrap());
        o.color_space = space;
        splice_engine::export(&mut engine(&gpu), &gpu, &nested(None, None), &d.join(format!("{space:?}.mov")), o)
    };
    let tags = |space: ColorSpace| {
        let out = std::process::Command::new(splice_testmedia::ffprobe_program())
            .args(["-v", "error", "-select_streams", "v:0", "-show_entries", "stream=color_transfer", "-of", "csv=p=0"])
            .arg(d.join(format!("{space:?}.mov")))
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    };
    export(ColorSpace::Source, "prores_hq").expect("a RAW source exports as Rec. 709");
    assert_eq!(tags(ColorSpace::Source), "bt709");
    export(ColorSpace::Pq, "prores_4444").expect("a PQ master conforms SDR RAW");
    assert_eq!(tags(ColorSpace::Pq), "smpte2084");
    let hlg = export(ColorSpace::Hlg, "prores_4444").expect_err("an HLG master takes HLG sources only");
    assert!(hlg.to_string().contains("HLG"), "{hlg}");
    let _ = std::fs::remove_dir_all(&d);
}

/// A missing frame copied back into its folder shows in the same engine, and so does a frame
/// appended past the end (the folder's stamp; an unreadable stamp counts as changed). From the
/// review's probe (val-50-r3).
#[test]
fn a_filled_gap_and_an_appended_frame_show_in_the_same_engine() {
    let Some(gpu) = common::gpu() else { return };
    let d = dir("gap-fill");
    let files = write_sequence(&d, "A001_", 8, &DngSpec::default()).unwrap();
    std::fs::remove_file(&files[3]).unwrap();
    let p = sequence_project(&files[0], json!({}));
    let mut e = engine(&gpu);
    let at_frame = |e: &mut Engine, f: i64| marker(&render(e, &gpu, &p, f, Strictness::Export).1, 96) / 4;
    assert_eq!(at_frame(&mut e, 3), 2, "the gap holds the previous picture");
    assert_eq!(at_frame(&mut e, 8), 7, "past the end holds the last frame");
    std::thread::sleep(std::time::Duration::from_millis(30));
    splice_raw::fixtures::write_dng(&files[3], &DngSpec { frame_index: 3, ..Default::default() }).unwrap();
    assert_eq!(at_frame(&mut e, 3), 3, "the filled gap shows");
    std::thread::sleep(std::time::Duration::from_millis(30));
    splice_raw::fixtures::write_dng(&d.join("A001_000009.dng"), &DngSpec { frame_index: 8, ..Default::default() })
        .unwrap();
    assert_eq!(at_frame(&mut e, 8), 8, "the appended frame shows");
    let _ = std::fs::remove_dir_all(&d);
}

/// Stabilisation of a camera RAW clip is refused, as in the reference (the model refuses it when
/// a project opens; a project made in code is refused when drawn, never drawn unstabilised
/// without a word), and the analyser refuses a RAW file.
#[test]
fn stabilising_a_raw_clip_is_refused_clearly() {
    let Some(gpu) = common::gpu() else { return };
    let d = dir("stabilize");
    let files = write_sequence(&d, "A001_", 4, &DngSpec::default()).unwrap();
    let mut p = sequence_project(&files[0], json!(null));
    // The model refuses this on opening; made in code here.
    let mut clip = (**p.clips.get(0).unwrap()).clone();
    let mut effects = clip.effects.clone().unwrap_or_default();
    effects.stabilize = Some(splice_model::schema::Stabilize {
        analysis: Some("0123456789abcdef0123456789abcdef".into()),
        ..Default::default()
    });
    clip.effects = Some(effects);
    p.clips.set(0, std::sync::Arc::new(clip));
    let mut e = engine(&gpu);
    let err = e.render_frame(&gpu, &p, 1, p.width, p.height, Strictness::Export).expect_err("refused");
    assert_eq!(err.to_string(), splice_model::validate::features::STABILIZE_RAW);
    let (_, _, notices) = render(&mut e, &gpu, &p, 1, Strictness::Monitor);
    assert!(
        notices.iter().any(|n| n.to_string().contains(splice_model::validate::features::STABILIZE_RAW)),
        "{notices:?}"
    );
    let refused = splice_engine::stabilize::analyze(&files[0], 0.0, 0.1, &mut |_, _| true).expect_err("refused");
    assert_eq!(refused, splice_model::validate::features::STABILIZE_RAW);
}
