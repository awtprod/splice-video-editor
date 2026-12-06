//! Masks (keyframed), adjustment windows, keys inside nests, the matte view and stabilisation
//! through the engine (lavapipe/WARP).

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use splice_engine::stabilize::{Stabilizer, Status, Store};
use splice_engine::{Engine, EngineOptions, NoticeKind, Strictness};
use splice_model::Project;
use splice_render::{Encoding, Gpu};
use splice_testmedia as tm;

mod common;

fn project(value: Value) -> Project {
    splice_model::migrate::open_any(&value.to_string()).expect("project opens").project
}

fn s(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// A flat R'G'B' picture (FFV1, BT.709 signal).
fn flat(dir: &Path, name: &str, color: &str, w: u32, h: u32) -> PathBuf {
    let path = dir.join(name);
    tm::ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        &format!("color=c={color}:s={w}x{h}:r=24:d=2,format=gbrp"),
        "-c:v",
        "ffv1",
        "-color_primaries",
        "bt709",
        "-color_trc",
        "bt709",
        "-colorspace",
        "rgb",
        &s(&path),
    ]);
    path
}

/// The composite's signal, premultiplied (the background is opaque black).
fn render(engine: &mut Engine, gpu: &Gpu, p: &Project, frame: i64) -> Vec<f32> {
    let (tex, enc, _) = engine.render_frame(gpu, p, frame, p.width, p.height, Strictness::Monitor).expect("render");
    assert_eq!(enc, Encoding::Signal);
    splice_render::read_texture(gpu, &tex).expect("read back").2
}

fn at(px: &[f32], w: u32, x: u32, y: u32) -> [f32; 4] {
    let i = ((y * w + x) * 4) as usize;
    [px[i], px[i + 1], px[i + 2], px[i + 3]]
}

fn media(id: &str, path: &Path) -> Value {
    json!({"id": id, "name": id, "src": s(path), "type": "video", "duration": 2,
           "colorTransfer": "bt709", "colorPrimaries": "bt709"})
}

/// A rectangle mask whose centre is keyframed across the picture: each frame shows the picture
/// where the CPU formula says.
#[test]
fn keyframed_masks_follow_their_curves() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("fx-keyframed-mask");
    let red = flat(&dir, "red.mkv", "0xff0000", 64, 32);
    let p = project(json!({
        "name": "masks", "width": 64, "height": 32, "fps": 24, "media": [media("r", &red)],
        "clips": [{"id": "c", "mediaId": "r", "type": "video", "track": 1, "start": 0, "duration": 1, "in": 0,
                   "effects": {"masks": [{"shape": "ellipse", "enabled": false},
                                         {"shape": "rectangle", "y": 50, "width": 25, "height": 100, "feather": 4}]},
                   "keyframes": {"mask.1.x": [{"time": 0, "value": 20}, {"time": 0.5, "value": 80}]}}]
    }));
    let mut e = Engine::new(&gpu, EngineOptions::default());
    for frame in [0i64, 6, 12, 20] {
        let px = render(&mut e, &gpu, &p, frame);
        let x = 20.0 + 60.0 * (frame as f64 / 24.0 / 0.5).min(1.0);
        let m = splice_render::Mask {
            shape: splice_render::MaskShape::Rectangle,
            x: x / 100.0,
            y: 0.5,
            w: 0.25,
            h: 1.0,
            angle: 0.0,
            feather: 0.04,
            expansion: 0.0,
            opacity: 1.0,
            invert: false,
        };
        for col in (0..64).step_by(3) {
            let want = m.coverage((col as f64 + 0.5) / 64.0, 16.5 / 32.0, 2.0);
            let got = at(&px, 64, col, 16)[0] as f64;
            assert!((got - want).abs() < 2e-3, "frame {frame} column {col}: {got} vs {want}");
        }
    }
}

/// A masked adjustment clip grades inside its window only (the reference's power window).
#[test]
fn an_adjustment_windows_its_grade_with_its_masks_and_crop() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("fx-adjust-window");
    let src = flat(&dir, "c.mkv", "0x3060c0", 64, 32);
    let clips = |effects: Value| {
        json!([{"id": "c", "mediaId": "c", "type": "video", "track": 1, "start": 0, "duration": 1, "in": 0},
               {"id": "a", "mediaId": "adj", "type": "video", "track": 2, "start": 0, "duration": 1, "in": 0,
                "color": {"saturation": 0}, "effects": effects}])
    };
    let make = |effects: Value| {
        project(json!({
            "name": "window", "width": 64, "height": 32, "fps": 24,
            "media": [media("c", &src), {"id": "adj", "name": "Adjustment", "src": "", "type": "video", "duration": 3600,
                                          "nativeGenerator": 1414680150, "adjustment": true}],
            "clips": clips(effects)
        }))
    };
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let masked = render(
        &mut e,
        &gpu,
        &make(json!({"masks": [{"shape": "rectangle", "x": 25, "y": 50, "width": 50, "height": 100}]})),
        0,
    );
    let grey = |c: [f32; 4]| (c[0] - c[2]).abs() < 2e-3;
    assert!(grey(at(&masked, 64, 10, 16)), "inside the window: graded {:?}", at(&masked, 64, 10, 16));
    assert!(at(&masked, 64, 54, 16)[2] - at(&masked, 64, 54, 16)[0] > 0.3, "outside: untouched");
    let cropped = render(&mut e, &gpu, &make(json!({"crop": {"left": 50}})), 0);
    assert!(!grey(at(&cropped, 64, 10, 16)), "cropped away: untouched");
    assert!(grey(at(&cropped, 64, 54, 16)), "kept: graded");
}

/// A keyed and masked clip draws the same inside a nest as flat, and editing its mask inside the
/// nest draws the nest again (the cache key holds the effects).
#[test]
fn keys_and_masks_inside_a_nest_draw_as_flat_and_edits_redraw() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("fx-nest");
    let green = flat(&dir, "g.mkv", "0x20c040", 64, 32);
    let blue = flat(&dir, "b.mkv", "0x2040c0", 64, 32);
    let inner = |x: f64| {
        json!([{"id": "bg", "mediaId": "b", "type": "video", "track": 1, "start": 0, "duration": 1, "in": 0},
               {"id": "k", "mediaId": "g", "type": "video", "track": 2, "start": 0, "duration": 1, "in": 0,
                "effects": {"key": {"color": "#60c060", "similarity": 2, "smoothness": 30, "spill": 60},
                            "masks": [{"shape": "ellipse", "x": x, "y": 50, "width": 60, "height": 80, "feather": 10, "invert": true}]}}])
    };
    let flat_p = |x: f64| {
        project(json!({"name": "flat", "width": 64, "height": 32, "fps": 24,
                       "media": [media("g", &green), media("b", &blue)], "clips": inner(x)}))
    };
    let nested = |x: f64| {
        let child = json!({"name": "child", "width": 64, "height": 32, "fps": 24,
                           "media": [media("g", &green), media("b", &blue)], "clips": inner(x)});
        project(json!({"name": "top", "width": 64, "height": 32, "fps": 24,
            "media": [{"id": "n", "name": "n", "src": "", "type": "video", "duration": 1, "nestedSequence": "s-n", "nestedProject": child}],
            "clips": [{"id": "c", "mediaId": "n", "type": "video", "track": 1, "start": 0, "duration": 1, "in": 0}]}))
    };
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let a = render(&mut e, &gpu, &flat_p(50.0), 0);
    let b = render(&mut e, &gpu, &nested(50.0), 0);
    let worst = a.iter().zip(&b).map(|(x, y)| (x - y).abs()).fold(0.0f32, f32::max);
    assert!(worst < 2.0 / 1023.0, "nested differs from flat by {worst}");
    let moved = render(&mut e, &gpu, &nested(30.0), 0);
    let flat_moved = render(&mut e, &gpu, &flat_p(30.0), 0);
    let worst = moved.iter().zip(&flat_moved).map(|(x, y)| (x - y).abs()).fold(0.0f32, f32::max);
    assert!(worst < 2.0 / 1023.0, "an edited mask inside the nest is drawn again ({worst})");
    assert!(moved.iter().zip(&b).any(|(x, y)| (x - y).abs() > 0.1), "the edit changed the picture");
}

/// The matte view shows a clip's alpha (crop, masks, key, opacity) as grey, on the monitor only.
#[test]
fn the_matte_view_shows_the_alpha_on_the_monitor_only() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("fx-matte");
    let red = flat(&dir, "r.mkv", "0xff2020", 64, 32);
    let p = project(json!({"name": "matte", "width": 64, "height": 32, "fps": 24, "media": [media("r", &red)],
        "clips": [{"id": "c", "mediaId": "r", "type": "video", "track": 1, "start": 0, "duration": 1, "in": 0, "opacity": 50,
                   "effects": {"masks": [{"shape": "rectangle", "x": 25, "y": 50, "width": 50, "height": 100}]}}]}));
    let mut e = Engine::new(&gpu, EngineOptions::default());
    e.set_matte_view(Some("c".into()));
    let px = render(&mut e, &gpu, &p, 0);
    let inside = at(&px, 64, 10, 16);
    let outside = at(&px, 64, 54, 16);
    assert!((inside[0] - 0.5).abs() < 2e-3 && (inside[1] - 0.5).abs() < 2e-3, "{inside:?}");
    assert!(outside[0].abs() < 2e-3 && outside[3] > 0.999, "{outside:?}");
    let (tex, _, _) = e.render_frame(&gpu, &p, 0, 64, 32, Strictness::Export).unwrap();
    let px = splice_render::read_texture(&gpu, &tex).unwrap().2;
    assert!(at(&px, 64, 10, 16)[1] < 0.2, "the export draws the picture, not the matte");
}

/// A shaky source (a still test pattern cropped at random places, the camera's motion alone:
/// testsrc2's own moving band can capture the estimate, see the architecture document):
/// stabilised, frame-to-frame motion drops by the reference test's margins; the analysis is kept and reused; the export refuses an unknown analysis and a clip
/// trimmed past the analysed range; the monitor reports a missing analysis and draws the clip.
#[test]
fn stabilisation_steadies_a_shaky_clip_and_refuses_what_the_reference_refuses() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("fx-stabilize");
    let shaky = dir.join("shaky.mkv");
    tm::ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=s=480x288:r=25:d=3",
        "-vf",
        "trim=start_frame=30:end_frame=31,loop=loop=75:size=1:start=0,setpts=N/25/TB,crop=320:192:x='80+36*(random(1)-0.5)':y='48+24*(random(2)-0.5)',format=yuv420p",
        "-c:v",
        "ffv1",
        "-colorspace",
        "bt709",
        "-color_primaries",
        "bt709",
        "-color_trc",
        "bt709",
        &s(&shaky),
    ]);
    let store_dir = dir.join("store");
    let stabilizer = Stabilizer::new(Store::new(&store_dir));
    let id = stabilizer.start(&shaky, 0.4, 1.6).expect("starts");
    let status = stabilizer.wait(&id);
    let Status::Done { frames, offset, .. } = status else { panic!("{status:?}") };
    assert_eq!(frames, 30);
    assert!((offset - 0.4).abs() < 1e-6, "{offset}");
    let clip = |effects: Value, source_in: f64| {
        project(json!({"name": "s", "width": 320, "height": 192, "fps": 25,
            "media": [{"id": "m", "name": "m", "src": s(&shaky), "type": "video", "duration": 3}],
            "clips": [{"id": "c", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 0.9, "in": source_in,
                       "effects": effects}]}))
    };
    let options = EngineOptions { stabilize_store: Some(store_dir.clone()), ..Default::default() };
    let mut e = Engine::new(&gpu, options.clone());
    // The reference's measure (`effects_engine.mean_motion`): the best whole-pixel shift between
    // consecutive frames, here on the 320×192 picture (±24 by ±16 pixels).
    let shake = |e: &mut Engine, p: &Project| {
        let grey = |px: &[f32]| px.chunks(4).map(|c| c[0] * 0.25 + c[1] * 0.5 + c[2] * 0.25).collect::<Vec<f32>>();
        let frames: Vec<Vec<f32>> = (0..20).map(|f| grey(&render(e, &gpu, p, f))).collect();
        let mut total = 0.0;
        for pair in frames.windows(2) {
            let mut best = (f32::MAX, 0, 0);
            for dy in -16i32..=16 {
                for dx in -24i32..=24 {
                    let mut c = 0.0;
                    for y in (28..164).step_by(4) {
                        for x in (36..284).step_by(4) {
                            let a = pair[0][(y * 320 + x) as usize];
                            let b = pair[1][((y + dy) * 320 + x + dx) as usize];
                            c += (a - b).abs();
                        }
                    }
                    if c < best.0 {
                        best = (c, dx, dy);
                    }
                }
            }
            total += (best.1.abs() + best.2.abs()) as f64;
        }
        total / 19.0
    };
    let plain = shake(&mut e, &clip(json!({}), 0.6));
    let steady = shake(&mut e, &clip(json!({"stabilize": {"analysis": id, "smoothing": 30}}), 0.6));
    let tripod = shake(&mut e, &clip(json!({"stabilize": {"analysis": id, "tripod": true}}), 0.6));
    eprintln!("shake: plain {plain:.2}, smoothed {steady:.2}, tripod {tripod:.2} px/frame");
    // The reference test's limits (`test_stabilization_reduces_shake_and_honours_the_trim`).
    assert!(steady < plain * 0.65 && tripod < plain * 0.8, "plain {plain}, smoothed {steady}, tripod {tripod}");
    // The export refuses an analysis it does not have, and a clip that reads past the range.
    let unknown = clip(json!({"stabilize": {"analysis": "0123456789abcdef0123456789abcdef"}}), 0.6);
    let err = e.render_frame(&gpu, &unknown, 0, 320, 192, Strictness::Export).expect_err("refused");
    assert_eq!(err.to_string(), splice_engine::stabilize::MISSING);
    let trimmed = clip(json!({"stabilize": {"analysis": id}}), 0.1);
    let err = e.render_frame(&gpu, &trimmed, 0, 320, 192, Strictness::Export).expect_err("refused");
    assert_eq!(err.to_string(), splice_engine::stabilize::TRIMMED);
    // The monitor draws the clip as shot and says why.
    let (_, _, report) = e.render_frame(&gpu, &unknown, 0, 320, 192, Strictness::Monitor).unwrap();
    assert!(
        report.notices.iter().any(|n| matches!(&n.kind, NoticeKind::Warning(w) if w.contains("analysis is missing"))),
        "{:?}",
        report.notices
    );
    // The analysis is on disk: a new engine (or a new run) reads it without analysing again.
    let mut fresh = Engine::new(&gpu, options);
    let again = shake(&mut fresh, &clip(json!({"stabilize": {"analysis": id, "smoothing": 30}}), 0.6));
    assert!((again - steady).abs() < 1e-9);
}
