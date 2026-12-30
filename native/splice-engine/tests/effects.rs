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

/// A monitor that draws less moves a stabilised clip as far across the picture as a whole one.
#[test]
fn a_stabilised_clip_is_moved_as_far_at_a_reduced_resolution() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("fx-stabilize-reduced");
    let big = dir.join("big.mov");
    tm::ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=s=480x288:r=25:d=1",
        "-vf",
        "trim=start_frame=20:end_frame=21,loop=loop=25:size=1:start=0,setpts=N/25/TB,crop=320:192:x='80+36*(random(1)-0.5)':y='48+24*(random(2)-0.5)',scale=1920:1152,format=yuv422p10le",
        "-c:v",
        "prores_ks",
        "-frames:v",
        "20",
        &s(&big),
    ]);
    let store = dir.join("store");
    let stabilizer = Stabilizer::new(Store::new(&store));
    let id = stabilizer.start(&big, 0.0, 0.6).expect("starts");
    assert!(matches!(stabilizer.wait(&id), Status::Done { .. }));
    let clip = |effects: Value| {
        project(json!({"name": "s", "width": 1920, "height": 1152, "fps": 25,
            "media": [{"id": "m", "name": "m", "src": s(&big), "type": "video", "duration": 1}],
            "clips": [{"id": "c", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 0.6, "in": 0,
                       "effects": effects}]}))
    };
    let (still, shaken) = (clip(json!({"stabilize": {"analysis": id, "tripod": true}})), clip(json!({})));
    let mut e = Engine::new(&gpu, EngineOptions { stabilize_store: Some(store), ..Default::default() });
    let mut draw = |reduce: u8, p: &Project, f: i64| {
        e.set_reduce(reduce);
        render(&mut e, &gpu, p, f)
    };
    let apart = |a: &[f32], b: &[f32]| a.iter().zip(b).map(|(a, b)| (a - b).abs()).sum::<f32>() / a.len() as f32;
    for f in [3, 7, 11] {
        let whole = draw(0, &still, f);
        let moved = apart(&whole, &draw(0, &shaken, f));
        for reduce in [1, 2] {
            let less = apart(&whole, &draw(reduce, &still, f));
            assert!(less * 4.0 < moved, "frame {f} at 1/{}: {less} apart; stabilising moves it {moved}", 1 << reduce);
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A frozen test pattern (`shake`: cropped at random places each frame, else at one place), FFV1.
fn pattern(dir: &Path, name: &str, shake: bool, seconds: u32) -> PathBuf {
    let path = dir.join(name);
    let crop =
        if shake { "crop=320:192:x='80+36*(random(1)-0.5)':y='48+24*(random(2)-0.5)'" } else { "crop=320:192:80:48" };
    tm::ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        &format!("testsrc2=s=480x288:r=25:d={seconds}"),
        "-vf",
        &format!(
            "trim=start_frame=30:end_frame=31,loop=loop={}:size=1:start=0,setpts=N/25/TB,{crop},format=yuv420p",
            seconds * 25
        ),
        "-c:v",
        "ffv1",
        "-colorspace",
        "bt709",
        "-color_primaries",
        "bt709",
        "-color_trc",
        "bt709",
        &s(&path),
    ]);
    path
}

fn one_clip(path: &Path, effects: Value) -> Project {
    project(json!({"name": "s", "width": 320, "height": 192, "fps": 25,
        "media": [{"id": "m", "name": "m", "src": s(path), "type": "video", "duration": 3}],
        "clips": [{"id": "c", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 0.9, "in": 0.6,
                   "effects": effects}]}))
}

/// Review item 1: a clip relinked to another file keeps its analysis id; the analysis is of the
/// first file, so it is never applied to the second, in a warm engine or a fresh one. A file
/// replaced at the same path is not drawn with the old motion either.
#[test]
fn a_relinked_or_replaced_clip_never_uses_another_files_stabilisation() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("fx-stabilize-relink");
    let shaky = pattern(&dir, "a.mkv", true, 3);
    let still = pattern(&dir, "b.mkv", false, 3);
    let store_dir = dir.join("store");
    let stabilizer = Stabilizer::new(Store::new(&store_dir));
    let id = stabilizer.start(&shaky, 0.4, 1.6).expect("starts");
    assert!(matches!(stabilizer.wait(&id), Status::Done { .. }));
    let options = EngineOptions { stabilize_store: Some(store_dir.clone()), ..Default::default() };
    let fx = json!({"stabilize": {"analysis": id, "tripod": true}});
    let mut warm = Engine::new(&gpu, options.clone());
    // Drawn from its own file: stabilised.
    warm.render_frame(&gpu, &one_clip(&shaky, fx.clone()), 3, 320, 192, Strictness::Export).expect("its own file");
    for engine in [&mut warm, &mut Engine::new(&gpu, options.clone())] {
        let relinked = one_clip(&still, fx.clone());
        let err = engine.render_frame(&gpu, &relinked, 3, 320, 192, Strictness::Export).expect_err("refused");
        assert_eq!(err.to_string(), splice_engine::stabilize::OTHER_FILE);
        // The monitor shows the relinked file as shot, and says why.
        let (tex, _, report) = engine.render_frame(&gpu, &relinked, 3, 320, 192, Strictness::Monitor).unwrap();
        let px = splice_render::read_texture(&gpu, &tex).unwrap().2;
        let plain = render(engine, &gpu, &one_clip(&still, json!({})), 3);
        assert_eq!(px, plain, "the relinked clip is drawn unstabilised");
        assert!(report.notices.iter().any(|n| n.to_string().contains("another file")), "{:?}", report.notices);
    }
    // The analysed file replaced at its path (same name, other pictures): the analysis is not
    // used, in the engine that drew it before.
    std::fs::copy(&still, &shaky).unwrap();
    let err = warm.render_frame(&gpu, &one_clip(&shaky, fx), 3, 320, 192, Strictness::Export).expect_err("refused");
    assert_eq!(err.to_string(), splice_engine::stabilize::MISSING);
}

/// Review item 4: the nest cache never hands the export what only the monitor draws (the matte
/// view, a stabilised clip drawn as shot because its analysis is missing), and switching the
/// matte off on the same frame draws the picture again.
#[test]
fn cached_nest_frames_keep_monitor_only_drawing_out_of_the_export() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("fx-nest-matte");
    let red = flat(&dir, "r.mkv", "0xff2020", 64, 32);
    let nest = |effects: Value| {
        let child = json!({"name": "child", "width": 64, "height": 32, "fps": 24, "media": [media("r", &red)],
            "clips": [{"id": "k", "mediaId": "r", "type": "video", "track": 1, "start": 0, "duration": 1, "in": 0, "effects": effects}]});
        project(json!({"name": "top", "width": 64, "height": 32, "fps": 24,
            "media": [{"id": "n", "name": "n", "src": "", "type": "video", "duration": 1, "nestedSequence": "s-n", "nestedProject": child}],
            "clips": [{"id": "c", "mediaId": "n", "type": "video", "track": 1, "start": 0, "duration": 1, "in": 0}]}))
    };
    let masked = nest(json!({"masks": [{"shape": "rectangle", "x": 25, "y": 50, "width": 50, "height": 100}]}));
    let export = |e: &mut Engine, p: &Project| {
        let (tex, _, _) = e.render_frame(&gpu, p, 0, 64, 32, Strictness::Export).expect("export");
        splice_render::read_texture(&gpu, &tex).unwrap().2
    };
    let truth = export(&mut Engine::new(&gpu, EngineOptions::default()), &masked);
    let mut e = Engine::new(&gpu, EngineOptions::default());
    e.set_matte_view(Some("k".into()));
    let matte = render(&mut e, &gpu, &masked, 0);
    assert!(at(&matte, 64, 54, 16)[3] > 0.999 && at(&matte, 64, 54, 16)[0] < 0.01, "the monitor shows the matte");
    assert_eq!(export(&mut e, &masked), truth, "the export draws the picture, not the cached matte");
    e.set_matte_view(None);
    let picture = render(&mut e, &gpu, &masked, 0);
    assert!(at(&picture, 64, 10, 16)[0] > 0.9 && at(&picture, 64, 10, 16)[1] < 0.3, "matte off: the picture again");
    // A stabilised clip inside a nest whose analysis is missing: the monitor draws it as shot
    // (and caches that); the export still refuses.
    let store = dir.join("store");
    let unknown = nest(json!({"stabilize": {"analysis": "0123456789abcdef0123456789abcdef"}}));
    let mut e = Engine::new(&gpu, EngineOptions { stabilize_store: Some(store), ..Default::default() });
    render(&mut e, &gpu, &unknown, 0);
    let err = e.render_frame(&gpu, &unknown, 0, 64, 32, Strictness::Export).expect_err("refused");
    assert_eq!(err.to_string(), splice_engine::stabilize::MISSING);
}

/// Review item 6: in the matte view, what a hard crop removes is opaque black within the
/// picture (`gl-preview.js`), never the track below.
#[test]
fn the_matte_view_of_a_cropped_clip_is_black_where_the_crop_removes_it() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("fx-matte-crop");
    let blue = flat(&dir, "b.mkv", "0x2020ff", 64, 32);
    let red = flat(&dir, "r.mkv", "0xff2020", 64, 32);
    let p = project(
        json!({"name": "crop", "width": 64, "height": 32, "fps": 24, "media": [media("b", &blue), media("r", &red)],
        "clips": [{"id": "below", "mediaId": "b", "type": "video", "track": 1, "start": 0, "duration": 1, "in": 0},
                  {"id": "c", "mediaId": "r", "type": "video", "track": 2, "start": 0, "duration": 1, "in": 0,
                   "effects": {"crop": {"left": 50}}}]}),
    );
    let mut e = Engine::new(&gpu, EngineOptions::default());
    e.set_matte_view(Some("c".into()));
    let px = render(&mut e, &gpu, &p, 0);
    let cut = at(&px, 64, 10, 16);
    let kept = at(&px, 64, 54, 16);
    assert!(cut[..3].iter().all(|v| v.abs() < 0.01) && cut[3] > 0.999, "cropped away: black, not blue {cut:?}");
    assert!(kept[..3].iter().all(|v| (v - 1.0).abs() < 0.01), "kept: white {kept:?}");
}

/// Review item 5: a cancel while another caller waits ends both with the same outcome
/// (the waiter held the only join handle, and the cancel came back `Running`).
#[test]
fn cancelling_while_another_caller_waits_ends_both_alike() {
    let dir = tm::scratch("fx-stabilize-cancel");
    let long = pattern(&dir, "long.mkv", true, 12);
    let stabilizer = Stabilizer::new(Store::new(dir.join("store")));
    let id = stabilizer.start(&long, 0.0, 11.9).expect("starts");
    let waiter = {
        let (s, id) = (stabilizer.clone(), id.clone());
        std::thread::spawn(move || s.wait(&id))
    };
    // Once the analysis is under way (and the waiter waiting).
    let started = std::time::Instant::now();
    while !matches!(stabilizer.status(&id), Status::Running { progress } if progress > 0.0) {
        assert!(started.elapsed().as_secs() < 120, "the analysis never started");
        std::thread::yield_now();
    }
    std::thread::sleep(std::time::Duration::from_millis(50));
    assert_eq!(stabilizer.cancel(&id), Status::Cancelled);
    assert_eq!(waiter.join().unwrap(), Status::Cancelled);
    assert_eq!(stabilizer.wait(&id), Status::Cancelled);
}

#[test]
fn an_analysis_that_cannot_publish_its_record_fails_and_leaves_no_partial_file() {
    // The record's name is taken (a folder that is not empty): the rename fails. The job ends
    // as a failed analysis, with nothing half-written in the store.
    let dir = tm::scratch("fx-stabilize-publish-fails");
    let clip = pattern(&dir, "short.mkv", true, 2);
    let root = dir.join("store");
    let _ = std::fs::remove_dir_all(&root);
    let file = splice_engine::stabilize::FileIdentity::of(&clip).unwrap();
    let id = splice_engine::stabilize::analysis_id(&file, 0.0, 1.0);
    let blocked = root.join(&id).join("native-motion.json");
    std::fs::create_dir_all(blocked.join("taken")).unwrap();
    let stabilizer = Stabilizer::new(Store::new(&root));
    assert_eq!(stabilizer.start(&clip, 0.0, 1.0).expect("starts"), id);
    let st = stabilizer.wait(&id);
    println!("{st:?}");
    assert!(matches!(st, Status::Failed(_)), "a failed analysis: {st:?}");
    let parts: Vec<_> = std::fs::read_dir(root.join(&id))
        .unwrap()
        .flatten()
        .filter(|f| f.path().extension().is_some_and(|e| e == "part"))
        .map(|f| f.file_name())
        .collect();
    assert!(parts.is_empty(), "partial files left: {parts:?}");
}

/// The largest move of the picture's corners and centre under a clip's transforms (default
/// settings, then tripod), for a still clip.
fn largest_move(m: &splice_engine::stabilize::Motion) -> [f64; 2] {
    let (w, h) = (m.width as f64, m.height as f64);
    [false, true].map(|tripod| {
        let settings = splice_engine::stabilize::Settings { tripod, ..Default::default() };
        splice_engine::stabilize::transforms(m, &settings, m.width, m.height)
            .iter()
            .flat_map(|t| {
                [(0.5, 0.5), (w / 2.0, h / 2.0), (w - 0.5, h - 0.5), (w - 0.5, 0.5), (0.5, h - 0.5)].map(|(x, y)| {
                    let (u, v) = t.apply(x, y);
                    (u - x).hypot(v - y)
                })
            })
            .fold(0.0, f64::max)
    })
}

/// A frozen plaster wall, `w`×`h`: a lamp's fall-off with a few codes of fine texture (as the
/// review's clips), held.
fn plaster(w: u32, h: u32, seed: u32) -> String {
    format!(
        "nullsrc=s={w}x{h}:r=24,format=yuv444p,geq=lum='150-70*(pow((X-0.4*W)/W\\,2)+pow((Y-0.4*H)/H\\,2))':cb=128:cr=128,noise=alls=24:allf=u:all_seed={seed},gblur=sigma=1,trim=end_frame=1,loop=loop=-1:size=1,setpts=N/24/TB"
    )
}

/// Value noise (smoothly interpolated random values on a grid of `cell` pixels), −0.5..0.5.
fn value_noise(w: usize, h: usize, cell: usize, seed: u64) -> impl Fn(usize, usize) -> f64 {
    let (gw, gh) = (w / cell + 3, h / cell + 3);
    let mut state = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
    let g: Vec<f64> = (0..gw * gh)
        .map(|_| {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (state >> 11) as f64 / (1u64 << 53) as f64 - 0.5
        })
        .collect();
    move |x, y| {
        let (fx, fy) = (x as f64 / cell as f64, y as f64 / cell as f64);
        let (i, j) = (fx as usize, fy as usize);
        let (a, b) = (fx - i as f64, fy - j as f64);
        let (a, b) = (a * a * (3.0 - 2.0 * a), b * b * (3.0 - 2.0 * b));
        let at = |i: usize, j: usize| g[j * gw + i];
        (at(i, j) * (1.0 - a) + at(i + 1, j) * a) * (1.0 - b) + (at(i, j + 1) * (1.0 - a) + at(i + 1, j + 1) * a) * b
    }
}

/// Writes a grey PGM picture.
fn pgm(path: &Path, w: usize, h: usize, f: impl Fn(usize, usize) -> f64) {
    let mut bytes = format!("P5 {w} {h} 255\n").into_bytes();
    bytes
        .extend((0..h).flat_map(|y| (0..w).map(move |x| (y, x))).map(|(y, x)| f(x, y).round().clamp(0.0, 255.0) as u8));
    std::fs::write(path, bytes).unwrap();
}

/// A person walks past a locked-off camera in front of a plaster wall (the review's clip: a wall
/// lit by a lamp with a few codes of texture; the person as tall as the picture, 220 pixels wide,
/// in cloth with strong texture, crossing at 10 pixels a frame; light grain). The camera did not
/// move, so tripod mode leaves the picture where it is (the whole-picture fit took the person for
/// the camera and moved the picture hundreds of pixels, into black).
#[test]
fn a_person_walking_past_a_locked_off_camera_is_not_motion() {
    let dir = tm::scratch("fx-walk-past");
    let (fine, coarse) = (value_noise(960, 640, 3, 3), value_noise(960, 640, 11, 11));
    let wall = dir.join("plaster.pgm");
    pgm(&wall, 960, 640, |x, y| {
        let lamp = 160.0 - 70.0 * (((x as f64 - 380.0) / 960.0).powi(2) + ((y as f64 - 220.0) / 640.0).powi(2));
        lamp + 7.0 * fine(x, y) + 5.0 * coarse(x, y)
    });
    let cloth = value_noise(240, 380, 9, 3);
    let person = dir.join("person.pgm");
    pgm(&person, 220, 360, |x, y| 70.0 + 90.0 * cloth(x, y) + 15.0 * (y as f64 / 5.0).sin());
    let path = dir.join("walk.mkv");
    tm::ffmpeg(&[
        "-loop",
        "1",
        "-r",
        "24",
        "-i",
        &s(&wall),
        "-loop",
        "1",
        "-r",
        "24",
        "-i",
        &s(&person),
        "-filter_complex",
        "[0:v]format=yuv444p,crop=640:360:160:140[bg];[1:v]format=yuv444p[o];[bg][o]overlay=x='-220+10*n':y='H-h':eval=frame:format=yuv444,format=yuv444p,noise=alls=3:allf=t[out]",
        "-map",
        "[out]",
        "-frames:v",
        "72",
        "-c:v",
        "ffv1",
        &s(&path),
    ]);
    let m = splice_engine::stabilize::analyze(&path, 0.0, 3.0, &mut |_, _| true).expect("analyses");
    let far = m.tripod.iter().map(|p| p[0].hypot(p[1])).fold(0.0, f64::max);
    assert!(far < 1.0, "the tripod pass moved {far:.2} px: {:?}", m.tripod);
    let [_, tripod] = largest_move(&m);
    assert!(tripod < 1.0, "tripod mode moved a pixel {tripod:.2} px");
}

/// A slow pan (a quarter pixel a frame) over plaster with light grain is measured: the grain set a
/// floor under the residual and the motion was stored as zero.
#[test]
fn a_slow_pan_over_grainy_plaster_is_measured() {
    let dir = tm::scratch("fx-slow-plaster");
    let path = dir.join("pan.mkv");
    // Made at 4× and shrunk, so a pixel at 4× is a quarter pixel.
    let graph = format!(
        "{},crop=w=2560:h=1440:x='n':y=0,scale=640:360:flags=area,noise=alls=3:allf=t,format=yuv444p",
        plaster(2660, 1440, 11)
    );
    tm::ffmpeg(&[
        "-filter_complex",
        &format!("{graph}[out]"),
        "-map",
        "[out]",
        "-frames:v",
        "72",
        "-c:v",
        "ffv1",
        &s(&path),
    ]);
    let m = splice_engine::stabilize::analyze(&path, 0.0, 3.0, &mut |_, _| true).expect("analyses");
    for (i, pose) in m.tripod.iter().enumerate() {
        let want = -0.25 * i as f64;
        assert!((pose[0] - want).abs() < 1.0 && pose[1].abs() < 1.0, "tripod {i}: {pose:?}, not ({want}, 0)");
    }
}

/// A pan over smooth shading with a dark square crossing it the other way: the background is
/// the camera (the tripod pass followed the square, 146 px off); both directions, 1 px a frame.
#[test]
fn a_pan_with_an_object_crossing_follows_the_background() {
    let dir = tm::scratch("fx-pan-object");
    let hold = "trim=end_frame=1,loop=loop=-1:size=1,setpts=N/24/TB";
    let hills = "nullsrc=s=1476x776:r=24,format=yuv444p,geq=lum='110+10*sin(X/268)+8*cos((X+Y)/224)+5*sin(Y/104)':cb=128:cr=128";
    for (way, crop, object, per_frame) in [("left", "4*n", "240-4*n", -1.0), ("right", "188-4*n", "24+4*n", 1.0)] {
        let path = dir.join(format!("{way}.mkv"));
        let graph = format!(
            "{hills},{hold},crop=w=1280:h=768:x='{crop}':y=0,scale=320:192:flags=area,format=yuv444p[bg];color=c=0x202020:s=56x56:r=24[o];[bg][o]overlay=x='{object}':y='80+n':shortest=1,format=yuv444p"
        );
        tm::ffmpeg(&[
            "-filter_complex",
            &format!("{graph}[out]"),
            "-map",
            "[out]",
            "-frames:v",
            "48",
            "-c:v",
            "ffv1",
            &s(&path),
        ]);
        let m = splice_engine::stabilize::analyze(&path, 0.0, 2.0, &mut |_, _| true).expect("analyses");
        for (i, (st, pose)) in m.steps.iter().zip(&m.tripod).enumerate().skip(1) {
            assert!((st[0] - per_frame).abs() < 0.3 && st[1].abs() < 0.3, "{way}, step {i}: {st:?}");
            let want = per_frame * i as f64;
            assert!(
                (pose[0] - want).abs() < 1.0 && pose[1].abs() < 1.0,
                "{way}, tripod {i}: {pose:?}, not ({want}, 0)"
            );
        }
    }
}

/// The export never reuses a cached stabilised nest: exported twice, then the nested clip
/// lengthened past its analysis, the export refuses (served from the nest cache, the frame
/// already drawn came back and the export went ahead).
#[test]
fn a_stabilised_nest_is_checked_again_on_every_export() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("fx-stabilize-nest-export");
    let shaky = pattern(&dir, "a.mkv", true, 3);
    let store = dir.join("store");
    let stabilizer = Stabilizer::new(Store::new(&store));
    let id = stabilizer.start(&shaky, 0.4, 1.6).expect("starts");
    assert!(matches!(stabilizer.wait(&id), Status::Done { .. }));
    // The nested clip, `duration` seconds from 0.6 s into the file.
    let make = |duration: f64| {
        let child = json!({"name": "child", "width": 320, "height": 192, "fps": 25,
            "media": [{"id": "m", "name": "m", "src": s(&shaky), "type": "video", "duration": 3}],
            "clips": [{"id": "k", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": duration, "in": 0.6,
                       "effects": {"stabilize": {"analysis": id}}}]});
        project(json!({"name": "top", "width": 320, "height": 192, "fps": 25,
            "media": [{"id": "n", "name": "n", "src": "", "type": "video", "duration": 0.9, "nestedSequence": "s-n", "nestedProject": child}],
            "clips": [{"id": "c", "mediaId": "n", "type": "video", "track": 1, "start": 0, "duration": 0.9, "in": 0}]}))
    };
    let mut e = Engine::new(&gpu, EngineOptions { stabilize_store: Some(store), ..Default::default() });
    let p = make(0.9);
    e.render_frame(&gpu, &p, 3, 320, 192, Strictness::Export).expect("first export");
    e.render_frame(&gpu, &p, 3, 320, 192, Strictness::Export).expect("second export");
    // The nested clip now runs to 1.8 s, past the analysed 0.4–1.6 s.
    let p = make(1.2);
    let err = e
        .render_frame(&gpu, &p, 3, 320, 192, Strictness::Export)
        .expect_err("refused once the clip outruns its analysis");
    assert_eq!(err.to_string(), splice_engine::stabilize::TRIMMED);
}

/// A transform that moves a frame mostly out of the picture is never drawn silently: the frame
/// reports it, on the monitor and in the export.
#[test]
fn a_frame_moved_mostly_out_of_the_picture_is_reported() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("fx-stabilize-out");
    let clip = pattern(&dir, "a.mkv", false, 2);
    let store = Store::new(dir.join("store"));
    let id = "fedcba9876543210fedcba9876543210";
    // A record that says the camera swung 250 pixels right over the clip.
    let n = 30;
    let motion = splice_engine::stabilize::Motion {
        version: splice_engine::stabilize::VERSION,
        file: splice_engine::stabilize::FileIdentity::of(&clip).unwrap(),
        width: 320,
        height: 192,
        turned: false,
        first: 10,
        source: [0.4, 1.6],
        offset: 0.4,
        steps: (0..n).map(|i| if i == 0 { [0.0; 3] } else { [250.0 / n as f64, 0.0, 0.0] }).collect(),
        tripod: (0..n).map(|i| [250.0 * i as f64 / n as f64, 0.0, 0.0]).collect(),
        shake: 0.0,
    };
    store.save(id, &motion).unwrap();
    let mut e = Engine::new(&gpu, EngineOptions { stabilize_store: Some(dir.join("store")), ..Default::default() });
    let p = one_clip(&clip, json!({"stabilize": {"analysis": id, "tripod": true, "autoZoom": 0}}));
    for strict in [Strictness::Monitor, Strictness::Export] {
        let (_, _, report) = e.render_frame(&gpu, &p, 20, 320, 192, strict).unwrap();
        assert!(
            report.notices.iter().any(|n| n.to_string().contains("mostly out of the frame")),
            "{strict:?}: {:?}",
            report.notices
        );
    }
    let (_, _, early) = e.render_frame(&gpu, &p, 0, 320, 192, Strictness::Monitor).unwrap();
    assert!(!early.notices.iter().any(|n| n.to_string().contains("mostly out")), "{:?}", early.notices);
    // Just under half shown (159 of 320 columns, 49.69 %) is reported too (it was not).
    let id = "0123456789abcdef0123456789abcdef";
    let motion = splice_engine::stabilize::Motion {
        steps: (0..n).map(|i| if i == 1 { [161.0, 0.0, 0.0] } else { [0.0; 3] }).collect(),
        tripod: (0..n).map(|i| if i == 0 { [0.0; 3] } else { [161.0, 0.0, 0.0] }).collect(),
        ..motion
    };
    store.save(id, &motion).unwrap();
    let p = one_clip(&clip, json!({"stabilize": {"analysis": id, "tripod": true, "autoZoom": 0}}));
    let (_, _, report) = e.render_frame(&gpu, &p, 20, 320, 192, Strictness::Monitor).unwrap();
    assert!(report.notices.iter().any(|n| n.to_string().contains("mostly out of the frame")), "{:?}", report.notices);
}

/// A pan over smooth, low-texture shading (no corner or edge any block is sure of): the whole
/// picture's shift is the evidence, so the pan is measured (it was taken as no motion, and the
/// tripod export left the pan in); the review's fixture, 4 pixels a frame.
#[test]
fn a_low_texture_pan_is_measured() {
    let dir = tm::scratch("fx-hills-pan");
    let path = dir.join("hills.mkv");
    tm::ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "nullsrc=s=420x192:r=24:d=1,geq=lum='110+10*sin(X/67)+8*cos((X+Y)/56)+5*sin(Y/26)':cb=128:cr=128,crop=320:192:4*n:0,format=yuv444p",
        "-c:v",
        "ffv1",
        &s(&path),
    ]);
    let m = splice_engine::stabilize::analyze(&path, 0.0, 0.5, &mut |_, _| true).expect("analyses");
    for (i, (st, pose)) in m.steps.iter().zip(&m.tripod).enumerate().skip(1) {
        assert!((st[0] + 4.0).abs() < 0.3 && st[1].abs() < 0.3, "step {i}: {st:?}");
        assert!((pose[0] + 4.0 * i as f64).abs() < 0.6 && pose[1].abs() < 0.6, "tripod {i}: {pose:?}");
    }
}

/// A long-lived engine draws a file overwritten in place (same path, same media item) with its
/// new pictures, flat and inside a nested sequence: open sources are re-stamped on every use and
/// the nest cache key holds each source's stamp (the engine kept drawing the old file's cached
/// frames).
#[test]
fn a_file_overwritten_in_place_is_drawn_anew() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("fx-overwrite");
    let shown = dir.join("shown.mkv");
    let red = flat(&dir, "red.mkv", "0xff2020", 64, 32);
    let blue = flat(&dir, "blue.mkv", "0x2020ff", 64, 32);
    std::fs::copy(&red, &shown).unwrap();
    let flat_p = project(json!({"name": "flat", "width": 64, "height": 32, "fps": 24, "media": [media("m", &shown)],
        "clips": [{"id": "c", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 1, "in": 0}]}));
    let child = json!({"name": "child", "width": 64, "height": 32, "fps": 24, "media": [media("m", &shown)],
        "clips": [{"id": "k", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 1, "in": 0}]});
    let nested = project(json!({"name": "top", "width": 64, "height": 32, "fps": 24,
        "media": [{"id": "n", "name": "n", "src": "", "type": "video", "duration": 1, "nestedSequence": "s-n", "nestedProject": child}],
        "clips": [{"id": "c", "mediaId": "n", "type": "video", "track": 1, "start": 0, "duration": 1, "in": 0}]}));
    let mut e = Engine::new(&gpu, EngineOptions::default());
    for p in [&flat_p, &nested] {
        let px = render(&mut e, &gpu, p, 3);
        assert!(at(&px, 64, 32, 16)[0] > 0.9 && at(&px, 64, 32, 16)[2] < 0.3, "red first");
    }
    // Overwritten in place, its modification time put back.
    let t = std::fs::metadata(&shown).unwrap().modified().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(30));
    std::fs::write(&shown, std::fs::read(&blue).unwrap()).unwrap();
    std::fs::File::options().write(true).open(&shown).unwrap().set_modified(t).unwrap();
    for (name, p) in [("flat", &flat_p), ("nested", &nested)] {
        let px = render(&mut e, &gpu, p, 3);
        let c = at(&px, 64, 32, 16);
        assert!(c[2] > 0.9 && c[0] < 0.3, "{name}: the new (blue) picture, not the cached red: {c:?}");
    }
}

/// A playback frame that fails to plan (a clip naming missing media) does not leave the engine
/// in a playback session: the paused monitor then still follows a file overwritten in place
/// (it kept the old red picture until another playback frame succeeded).
#[test]
fn a_failed_playback_frame_leaves_the_paused_monitor_following_the_file() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("fx-overwrite-paused");
    let red = flat(&dir, "red.mkv", "0xff2020", 64, 32);
    let blue = flat(&dir, "blue.mkv", "0x2020ff", 64, 32);
    let (mut r, mut b) = (std::fs::read(&red).unwrap(), std::fs::read(&blue).unwrap());
    let len = r.len().max(b.len());
    r.resize(len, 0);
    b.resize(len, 0);
    let shown = dir.join("shown.mkv");
    std::fs::write(&shown, &r).unwrap();
    let mut p = project(json!({"name": "p", "width": 64, "height": 32, "fps": 24, "media": [media("m", &shown)],
        "clips": [{"id": "k", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 1, "in": 0}]}));
    // A clip after the first second that names media the project lacks (as an edit in progress
    // can leave it; the file format refuses it).
    let mut broken = (*p.clips[0]).clone();
    broken.id = "broken".into();
    broken.media_id = Some("gone".into());
    broken.start = p.frame_rate.frames(24);
    p.clips.push(std::sync::Arc::new(broken));
    let target = splice_render::Compositor::target(&gpu, 64, 32).unwrap();
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let mut session = splice_engine::PlaybackSession::new(splice_engine::SequenceId::Main, 1.0);
    // Playback from the start: its look-ahead reaches the broken clip, and the frame fails.
    assert!(
        session.render(&mut e, &gpu, &p, p.frame_rate.frames(0), &target).is_err(),
        "the broken clip fails to plan"
    );
    let paused = |e: &mut Engine| {
        e.render(&gpu, &p, &splice_engine::SequenceId::Main, p.frame_rate.frames(2), &target).unwrap();
        at(&splice_render::read_texture(&gpu, &target).unwrap().2, 64, 32, 16)
    };
    let c = paused(&mut e);
    assert!(c[0] > 0.9 && c[2] < 0.3, "red before the overwrite {c:?}");
    let t = std::fs::metadata(&shown).unwrap().modified().unwrap();
    std::fs::write(&shown, &b).unwrap();
    std::fs::File::options().write(true).open(&shown).unwrap().set_modified(t).unwrap();
    let c = paused(&mut e);
    assert!(c[2] > 0.9 && c[0] < 0.3, "the paused monitor shows the new (blue) picture {c:?}");
}

/// Review of #55, item 1: playback (one `PlaybackSession`, decode-ahead workers) of a file
/// overwritten in place with one of the same size, its modification time put back: from the
/// frame it changes on, every frame shows the new picture, flat and nested (frame 4 turned blue,
/// frame 5 showed the old red again from the worker's queue).
#[test]
fn playback_follows_a_file_overwritten_in_place() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("fx-overwrite-play");
    let red = flat(&dir, "red.mkv", "0xff2020", 64, 32);
    let blue = flat(&dir, "blue.mkv", "0x2020ff", 64, 32);
    // The same size: the smaller one padded at its end (the container ignores it).
    let (mut r, mut b) = (std::fs::read(&red).unwrap(), std::fs::read(&blue).unwrap());
    let len = r.len().max(b.len());
    r.resize(len, 0);
    b.resize(len, 0);
    for (nested, name) in [(false, "flat"), (true, "nested")] {
        let shown = dir.join(format!("shown-{name}.mkv"));
        std::fs::write(&shown, &r).unwrap();
        let clip = json!({"id": "k", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 2, "in": 0});
        let p = if nested {
            let child = json!({"name": "child", "width": 64, "height": 32, "fps": 24, "media": [media("m", &shown)], "clips": [clip]});
            project(json!({"name": "top", "width": 64, "height": 32, "fps": 24,
                "media": [{"id": "n", "name": "n", "src": "", "type": "video", "duration": 2, "nestedSequence": "s-n", "nestedProject": child}],
                "clips": [{"id": "c", "mediaId": "n", "type": "video", "track": 1, "start": 0, "duration": 2, "in": 0}]}))
        } else {
            project(
                json!({"name": "flat", "width": 64, "height": 32, "fps": 24, "media": [media("m", &shown)], "clips": [clip]}),
            )
        };
        let target = splice_render::Compositor::target(&gpu, 64, 32).unwrap();
        let mut e = Engine::new(&gpu, EngineOptions::default());
        let mut session = splice_engine::PlaybackSession::new(splice_engine::SequenceId::Main, 1.0);
        for n in 0..14 {
            if n == 4 {
                let t = std::fs::metadata(&shown).unwrap().modified().unwrap();
                std::fs::write(&shown, &b).unwrap();
                std::fs::File::options().write(true).open(&shown).unwrap().set_modified(t).unwrap();
            }
            session.render(&mut e, &gpu, &p, p.frame_rate.frames(n), &target).unwrap();
            let px = splice_render::read_texture(&gpu, &target).unwrap().2;
            let c = at(&px, 64, 32, 16);
            if n < 4 {
                assert!(c[0] > 0.9 && c[2] < 0.3, "{name} frame {n}: red before the overwrite {c:?}");
            } else {
                assert!(c[2] > 0.9 && c[0] < 0.3, "{name} frame {n}: the new (blue) picture {c:?}");
            }
        }
    }
}

/// Two pieces of one file: `first` and `second` pictures of different sizes, one after the other.
fn size_changes(dir: &Path, name: &str, sizes: [&str; 2]) -> PathBuf {
    let piece = |i: usize| {
        let path = dir.join(format!("{name}-{i}.ts"));
        tm::ffmpeg(&[
            "-f",
            "lavfi",
            "-i",
            &format!("testsrc2=size={}:rate=24:duration=0.5", sizes[i]),
            "-c:v",
            "mpeg2video",
            "-q:v",
            "4",
            "-f",
            "mpegts",
            &s(&path),
        ]);
        std::fs::read(path).unwrap()
    };
    let both = dir.join(format!("{name}.ts"));
    std::fs::write(&both, [piece(0), piece(1)].concat()).unwrap();
    both
}

#[test]
fn a_picture_that_changes_size_in_the_file_is_refused_not_a_crash() {
    let dir = tm::scratch("stab-size");
    for (name, sizes) in [("shrinks", ["1280x720", "320x180"]), ("grows", ["320x180", "1280x720"])] {
        let path = size_changes(&dir, name, sizes);
        let said = splice_engine::stabilize::analyze(&path, 0.0, 0.9, &mut |_, _| true).unwrap_err();
        assert!(said.contains("changes size"), "{name}: {said}");
    }
}
