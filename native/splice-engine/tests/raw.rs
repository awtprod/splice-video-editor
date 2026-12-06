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
fn render(e: &mut Engine, gpu: &Gpu, p: &Project, frame: i64, strict: Strictness) -> (u32, Vec<f32>, Vec<splice_engine::Notice>) {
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
    let plane = Plane { width: meta.width, height: meta.height, data: splice_raw::dng::bayer_plane(&bytes, &meta).unwrap() };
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
                assert!((got[c] - expect).abs() < 1.5 / 1023.0, "frame {frame} ({x},{y}) channel {c}: {} vs {expect}", got[c]);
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
    assert!(notices.iter().any(|n| matches!(&n.kind, NoticeKind::Warning(w) if w.contains("missing frames 4 (previous picture held)"))), "{notices:?}");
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
        "-f", "lavfi", "-i", "color=c=0xd0d0d0:s=96x64:r=24:d=1", "-c:v", "ffv1", "-pix_fmt", "yuv444p", &proxy.to_string_lossy(),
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
    let err = e.render_frame(&gpu, &p, 3, 96, 64, Strictness::Export).err().expect("refused").to_string();
    assert!(err.contains("REDCODE RAW") && err.contains("RAW Decoders"), "{err}");
    let (w, px, notices) = render(&mut e, &gpu, &p, 3, Strictness::Monitor);
    assert!(notices.iter().any(|n| matches!(&n.kind, NoticeKind::Warning(m) if m.contains("RAW Decoders"))));
    let slate = at(&px, w, 48, 32);
    assert!((slate[1] - 0x22 as f32 / 255.0).abs() < 0.01, "{slate:?}");
    let p = make(media(json!({"rawAttachedProxy": proxy.to_string_lossy()})));
    let (w, px, _) = render(&mut e, &gpu, &p, 3, Strictness::Export);
    assert!(at(&px, w, 48, 32)[0] > 0.75);
    let _ = std::fs::remove_dir_all(&d);
}
