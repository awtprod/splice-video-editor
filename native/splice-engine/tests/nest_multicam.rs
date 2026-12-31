//! Nested sequences and multicam clips on a software GPU: which child frame a nest shows (its
//! own rate, speed, reverse), how a nest of another size is fitted, a nest drawn exactly as its
//! clips drawn flat, transitions into a nest, refusals (depth, cycles), notices from inside a
//! nest, the nest cache, multicam angle cuts and late angles, and the multi-angle viewer.

mod common;

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use splice_engine::plan::{Content, Strictness, plan_frame};
use splice_engine::{Engine, EngineOptions, NoticeKind, SequenceId};
use splice_model::Project;
use splice_render::{Encoding, Gpu};
use splice_testmedia::{self as tm, Numbered};

fn project(value: Value) -> Project {
    splice_model::migrate::open_any(&value.to_string()).expect("project opens").project
}

fn s(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

fn numbered(dir: &Path, name: &str, rate: &str, seconds: f64) -> PathBuf {
    tm::numbered(
        &dir.join(name),
        &Numbered { rate, seconds, codec: &["-c:v", "ffv1", "-pix_fmt", "yuv444p"], ..Default::default() },
    )
}

fn flat(dir: &Path, name: &str, color: &str, w: u32, h: u32) -> PathBuf {
    let path = dir.join(name);
    tm::ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        &format!("color=c={color}:s={w}x{h}:r=25:d=8"),
        "-c:v",
        "ffv1",
        "-pix_fmt",
        "yuv444p",
        &s(&path),
    ]);
    path
}

/// Frame `frame` at sequence size as straight-alpha R'G'B'A signal values.
fn render(engine: &mut Engine, gpu: &Gpu, p: &Project, frame: i64) -> (u32, u32, Vec<f32>, splice_engine::FrameReport) {
    let (tex, enc, report) =
        engine.render_frame(gpu, p, frame, p.width, p.height, Strictness::Monitor).expect("render");
    assert_eq!(enc, Encoding::Signal);
    let (w, h, mut px) = splice_render::read_texture(gpu, &tex).expect("read back");
    for q in px.as_chunks_mut::<4>().0.iter_mut() {
        let a = q[3];
        if a > 0.0 {
            for c in &mut q[..3] {
                *c /= a;
            }
        }
    }
    (w, h, px, report)
}

fn index(px: &[f32], w: u32) -> u64 {
    tm::read_index(|x, y| px[((y * w + x) * 4) as usize] as f64 * 219.0 + 16.0)
}

fn pixel(px: &[f32], w: u32, x: u32, y: u32) -> [f32; 3] {
    let i = ((y * w + x) * 4) as usize;
    [px[i], px[i + 1], px[i + 2]]
}

fn on_screen(t: f64, rate: f64, reverse: bool, frames: u64) -> u64 {
    let at = if reverse { t - 1e-6 } else { t + 1e-6 };
    ((at * rate + 1e-9).floor().max(0.0) as u64).min(frames - 1)
}

fn media(id: &str, p: &Path, d: f64) -> Value {
    json!({"id": id, "name": id, "src": s(p), "type": "video", "duration": d})
}

fn nest(id: &str, seq: &str, child: Value, d: f64) -> Value {
    json!({"id": id, "name": id, "src": "", "type": "video", "duration": d, "nestedSequence": seq, "nestedProject": child})
}

#[test]
fn a_nest_shows_the_child_frame_its_source_time_picks_at_the_childs_rate() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("nest-identity");
    let src = numbered(&dir, "n25.mov", "25", 10.0);
    // The child (25 fps) plays the numbered source from 1 s; the parent (24 fps) cuts the nest
    // plainly, at double speed, reversed, and slowed.
    let child = json!({"name": "child", "width": 256, "height": 128, "fps": 25, "media": [media("a", &src, 10.0)],
        "clips": [{"id": "inner", "mediaId": "a", "type": "video", "track": 1, "start": 0, "duration": 8, "in": 1}]});
    let p = project(json!({"name": "parent", "width": 256, "height": 128, "fps": 24,
    "media": [nest("n", "seq-1", child, 8.0)],
    "clips": [
        {"id": "plain", "mediaId": "n", "type": "video", "track": 1, "start": 0, "duration": 1, "in": 0.5},
        {"id": "fast", "mediaId": "n", "type": "video", "track": 1, "start": 1, "duration": 1, "in": 0, "speed": 2},
        {"id": "rev", "mediaId": "n", "type": "video", "track": 1, "start": 2, "duration": 1, "in": 3, "reverse": true},
        {"id": "slow", "mediaId": "n", "type": "video", "track": 1, "start": 3, "duration": 1, "in": 1, "speed": 0.37}
    ]}));
    let mut e = Engine::new(&gpu, EngineOptions::default());
    for frame in 0..96 {
        let t = frame as f64 / 24.0;
        // The nest's own frame (on its 25 fps grid) at the parent clip's source time, then the
        // child's source frame at that child frame's start.
        let (nest_t, reverse) = if t < 1.0 {
            (0.5 + t, false)
        } else if t < 2.0 {
            ((t - 1.0) * 2.0, false)
        } else if t < 3.0 {
            (3.0 + (1.0 - (t - 2.0)), true)
        } else {
            (1.0 + (t - 3.0) * 0.37, false)
        };
        let child_frame = on_screen(nest_t, 25.0, reverse, 200);
        let expected = on_screen(1.0 + child_frame as f64 / 25.0, 25.0, false, 250);
        let (w, _, px, report) = render(&mut e, &gpu, &p, frame);
        assert_eq!(index(&px, w), expected, "timeline frame {frame}");
        assert!(report.notices.is_empty(), "{:?}", report.notices);
        assert!(report.sources.iter().all(|(c, _, _)| c.ends_with("/inner")), "{:?}", report.sources);
    }
}

#[test]
fn a_nest_of_another_size_is_fitted_and_transforms_and_opacity_apply_to_it_whole() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("nest-fit");
    let red = flat(&dir, "red.mov", "0xff0000", 128, 128);
    let blue = flat(&dir, "blue.mov", "0x0000ff", 64, 36);
    // A square child holding a red frame with a blue picture-in-picture over it.
    let child = json!({"name": "square", "width": 128, "height": 128, "fps": 25,
    "media": [media("r", &red, 8.0), media("b", &blue, 8.0)],
    "clips": [
        {"id": "base", "mediaId": "r", "type": "video", "track": 1, "start": 0, "duration": 4, "in": 0},
        {"id": "pip", "mediaId": "b", "type": "video", "track": 2, "start": 0, "duration": 4, "in": 0, "transform": {"scale": 25}}
    ]});
    let p = project(json!({"name": "wide", "width": 256, "height": 128, "fps": 25,
    "media": [nest("n", "sq", child, 4.0)],
    "clips": [
        {"id": "whole", "mediaId": "n", "type": "video", "track": 1, "start": 0, "duration": 1, "in": 0},
        {"id": "faded", "mediaId": "n", "type": "video", "track": 1, "start": 1, "duration": 1, "in": 0, "opacity": 50},
        {"id": "moved", "mediaId": "n", "type": "video", "track": 1, "start": 2, "duration": 1, "in": 0, "transform": {"x": 25}}
    ]}));
    let mut e = Engine::new(&gpu, EngineOptions::default());
    // Pillarboxed: 128 wide in the middle of 256.
    let (w, _, px, _) = render(&mut e, &gpu, &p, 0);
    let red_px = pixel(&px, w, 70, 10);
    assert!(red_px[0] > 0.98 && red_px[1] < 0.02 && red_px[2] < 0.02, "{red_px:?}");
    assert!(pixel(&px, w, 20, 64).iter().all(|c| *c < 0.01), "pillarbox is black");
    let centre = pixel(&px, w, 128, 64);
    assert!(centre[2] > 0.98 && centre[0] < 0.02, "the picture-in-picture inside the nest: {centre:?}");
    // 50 % opacity over black: half the red code, the whole nest at once.
    let (_, _, px, _) = render(&mut e, &gpu, &p, 25);
    let half = pixel(&px, w, 70, 10);
    assert!((half[0] - 0.5).abs() < 0.01, "{half:?}");
    // 25 % of the frame width to the right: the nest's left edge from 64 to 128.
    let (_, _, px, _) = render(&mut e, &gpu, &p, 50);
    assert!(pixel(&px, w, 100, 10).iter().all(|c| *c < 0.01));
    assert!(pixel(&px, w, 140, 10)[0] > 0.98);
}

#[test]
fn a_nest_draws_exactly_what_its_clips_draw_flat_and_dissolves_like_a_clip() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("nest-flat");
    let src = numbered(&dir, "n25.mov", "25", 10.0);
    let green = flat(&dir, "green.mov", "0x20c040", 256, 128);
    let inner = |offset: f64| {
        json!([
            {"id": "a", "mediaId": "a", "type": "video", "track": 1, "start": offset, "duration": 1, "in": 2},
            {"id": "b", "mediaId": "a", "type": "video", "track": 1, "start": offset + 1.0, "duration": 1, "in": 5,
             "transition": "fade", "transitionDuration": 0.4, "transitionBefore": 0.2},
            {"id": "t", "mediaId": "g", "type": "video", "track": 2, "start": offset + 0.5, "duration": 1, "in": 0,
             "opacity": 40, "transform": {"scale": 50, "rotation": 10}}
        ])
    };
    let pool = json!([media("a", &src, 10.0), media("g", &green, 8.0)]);
    let child = json!({"name": "c", "width": 256, "height": 128, "fps": 25, "media": pool, "clips": inner(0.0)});
    let nested =
        project(json!({"name": "p", "width": 256, "height": 128, "fps": 25, "media": [nest("n", "c", child, 2.0)],
        "clips": [{"id": "n1", "mediaId": "n", "type": "video", "track": 1, "start": 0, "duration": 2, "in": 0}]}));
    let flat_p =
        project(json!({"name": "f", "width": 256, "height": 128, "fps": 25, "media": pool, "clips": inner(0.0)}));
    let mut e = Engine::new(&gpu, EngineOptions::default());
    for frame in 0..50 {
        let (_, _, a, _) = render(&mut e, &gpu, &nested, frame);
        let (_, _, b, _) = render(&mut e, &gpu, &flat_p, frame);
        let (mut worst, mut at) = (0.0f32, 0);
        for (i, (x, y)) in a.iter().zip(&b).enumerate() {
            if (x - y).abs() > worst {
                worst = (x - y).abs();
                at = i;
            }
        }
        let differing = a.iter().zip(&b).filter(|(x, y)| x != y).count();
        assert_eq!(differing, 0, "frame {frame}: worst {worst} at {at} ({} vs {})", a[at], b[at]);
    }
    // A dissolve from a plain clip into the nest: A·(1 − p) + B·p.
    let child = json!({"name": "c", "width": 256, "height": 128, "fps": 25, "media": [media("g", &green, 8.0)],
        "clips": [{"id": "g", "mediaId": "g", "type": "video", "track": 1, "start": 0, "duration": 4, "in": 0}]});
    let red = flat(&dir, "red.mov", "0xff0000", 256, 128);
    let p = project(json!({"name": "d", "width": 256, "height": 128, "fps": 25,
    "media": [media("r", &red, 8.0), nest("n", "c", child, 4.0)],
    "clips": [
        {"id": "r", "mediaId": "r", "type": "video", "track": 1, "start": 0, "duration": 2, "in": 0},
        {"id": "n1", "mediaId": "n", "type": "video", "track": 1, "start": 2, "duration": 2, "in": 1,
         "transition": "dissolve", "transitionDuration": 1, "transitionBefore": 0.5}
    ]}));
    let (w, _, px, _) = render(&mut e, &gpu, &p, 30);
    let a = pixel(&px, w, 128, 64);
    let (_, _, px, _) = render(&mut e, &gpu, &p, 80);
    let b = pixel(&px, w, 128, 64);
    for frame in [40, 45, 50, 55] {
        let p_ = (frame as f64 / 25.0 - 1.5) / 1.0;
        let (w, _, px, report) = render(&mut e, &gpu, &p, frame);
        let got = pixel(&px, w, 128, 64);
        let want: Vec<f64> = (0..3).map(|c| a[c] as f64 * (1.0 - p_) + b[c] as f64 * p_).collect();
        for c in 0..3 {
            assert!((got[c] as f64 - want[c]).abs() < 3e-3, "frame {frame}: {got:?} vs {want:?}");
        }
        assert_eq!(report.dissolves, 1);
    }
}

#[test]
fn nests_refuse_a_fifth_level_and_themselves_and_report_what_inside_cannot_draw() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("nest-limits");
    let red = flat(&dir, "red.mov", "0xff0000", 64, 32);
    let leaf = json!({"name": "leaf", "width": 64, "height": 32, "fps": 25, "media": [media("r", &red, 8.0)],
        "clips": [{"id": "x", "mediaId": "r", "type": "video", "track": 1, "start": 0, "duration": 1, "in": 0,
                   "color": {"brightness": 120}, "nativeTimeRemap": {"keys": []},
                   "effects": {"masks": [{"shape": "ellipse", "x": 50, "y": 50, "width": 400, "height": 400}]}}]});
    // Four levels are drawn; the leaf's Premiere time remapping (not drawn yet) is reported on
    // the top clip, naming where it is. Its colour controls and mask are drawn, so they are not
    // reported.
    let mut seq = leaf;
    for level in 0..4 {
        seq = json!({"name": format!("L{level}"), "width": 64, "height": 32, "fps": 25,
            "media": [nest(&format!("m{level}"), &format!("s{level}"), seq, 1.0)],
            "clips": [{"id": format!("c{level}"), "mediaId": format!("m{level}"), "type": "video", "track": 1, "start": 0, "duration": 1, "in": 0}]});
    }
    let four = project(seq.clone());
    let plan = plan_frame(&four, 0, Strictness::Export).expect("four levels plan");
    assert!(matches!(plan.layers().next().unwrap().content, Content::Nested { .. }));
    let lut = plan
        .notices
        .iter()
        .find(|n| matches!(&n.kind, NoticeKind::NotRenderedYet(w) if w.starts_with("Premiere time remapping")))
        .expect("notice");
    assert!(
        !plan.notices.iter().any(|n| n.to_string().contains("colour") || n.to_string().contains("mask")),
        "{:?}",
        plan.notices
    );
    assert_eq!(lut.clip.as_deref(), Some("c3"));
    assert!(lut.to_string().contains("in nested sequence \"m3\""), "{lut}");
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let (w, _, px, report) = render(&mut e, &gpu, &four, 0);
    assert!(pixel(&px, w, 32, 16)[0] > 0.98);
    assert!(report.notices.iter().any(|n| n.to_string().contains("Premiere time remapping")));
    // A fifth level, made in code (the model refuses it when a project is opened).
    let mut five = four.clone();
    let wrapper = splice_model::migrate::open_any(&json!({"name": "top", "width": 64, "height": 32, "fps": 25,
        "media": [nest("top", "s-top", json!({"name": "e", "width": 64, "height": 32, "fps": 25, "media": [], "clips": []}), 1.0)],
        "clips": [{"id": "top", "mediaId": "top", "type": "video", "track": 1, "start": 0, "duration": 1, "in": 0}]}).to_string())
    .unwrap()
    .project;
    let mut top = wrapper.clone();
    let mut item = (*top.media[0]).clone();
    item.nested_project = Some(Box::new(five.clone()));
    top.media[0] = std::sync::Arc::new(item);
    five = top;
    let err = plan_frame(&five, 0, Strictness::Monitor).unwrap_err().to_string();
    assert!(err.contains("four levels"), "{err}");
    // A sequence inside itself (by its nestedSequence id).
    let mut cyc = four.clone();
    let mut item = (*cyc.media[0]).clone();
    item.nested_sequence = Some(json!("s1"));
    cyc.media[0] = std::sync::Arc::new(item);
    let err = plan_frame(&cyc, 0, Strictness::Monitor).unwrap_err().to_string();
    assert!(err.contains("Circular nested sequence"), "{err}");
}

#[test]
fn a_nest_frame_is_drawn_once_while_its_plan_is_unchanged() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("nest-cache");
    let red = flat(&dir, "red.mov", "0xff0000", 64, 32);
    let blue = flat(&dir, "blue.mov", "0x0000ff", 64, 32);
    let child = |id: &str| {
        json!({"name": "c", "width": 64, "height": 32, "fps": 25,
        "media": [media("r", &red, 8.0), media("b", &blue, 8.0)],
        "clips": [{"id": "x", "mediaId": id, "type": "video", "track": 1, "start": 0, "duration": 4, "in": 0}]})
    };
    // A freeze (a 0 % ramp) holds one nest frame for a second; the same nest twice, stacked.
    let p = |id: &str| {
        project(json!({"name": "p", "width": 64, "height": 32, "fps": 25, "media": [nest("n", "c", child(id), 4.0)],
        "clips": [
            {"id": "held", "mediaId": "n", "type": "video", "track": 1, "start": 0, "duration": 1, "in": 1,
             "keyframes": {"speed": [{"time": 0, "value": 0}, {"time": 1, "value": 0}]}},
            {"id": "again", "mediaId": "n", "type": "video", "track": 2, "start": 0, "duration": 1, "in": 1,
             "keyframes": {"speed": [{"time": 0, "value": 0}, {"time": 1, "value": 0}]}, "opacity": 50}
        ]}))
    };
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let red_p = p("r");
    for frame in 0..25 {
        render(&mut e, &gpu, &red_p, frame);
    }
    let (hits, misses) = e.nest_cache_stats();
    assert_eq!((hits, misses), (49, 1), "one draw for 50 uses");
    // An edit inside the nest draws it again.
    let (w, _, px, _) = render(&mut e, &gpu, &p("b"), 0);
    assert_eq!(e.nest_cache_stats().1, 2);
    assert!(pixel(&px, w, 32, 16)[2] > 0.98);
}

fn cameras(dir: &Path) -> Vec<Value> {
    [("red", "0xff0000"), ("green", "0x00ff00"), ("blue", "0x0000ff"), ("white", "0xffffff")]
        .iter()
        .map(|(id, c)| media(id, &flat(dir, &format!("{id}.mov"), c, 64, 36), 8.0))
        .collect()
}

fn dominant(p: [f32; 3]) -> &'static str {
    match p {
        [r, g, b] if r > 0.9 && g > 0.9 && b > 0.9 => "white",
        [r, g, b] if r > 0.9 && g < 0.1 && b < 0.1 => "red",
        [r, g, b] if g > 0.9 && r < 0.1 && b < 0.1 => "green",
        [r, g, b] if b > 0.9 && r < 0.1 && g < 0.1 => "blue",
        [r, g, b] if r < 0.02 && g < 0.02 && b < 0.02 => "black",
        _ => "other",
    }
}

#[test]
fn multicam_clips_show_their_angles_synced_and_black_where_an_angle_is_missing() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("multicam-picture");
    let mut pool = cameras(&dir);
    pool.push(json!({"id": "mc", "name": "MC", "src": "", "type": "video", "duration": 8,
        "multicam": {"angles": [{"mediaId": "red"}, {"mediaId": "green", "offset": 1.0, "duration": 2},
                                {"mediaId": "blue", "offset": 0.5, "in": 1}], "audioMode": "follow"}}));
    let p = project(json!({"name": "mc", "width": 64, "height": 36, "fps": 25, "media": pool,
    "clips": [
        {"id": "a", "mediaId": "mc", "type": "video", "track": 1, "start": 0, "duration": 1, "in": 0, "multicamAngle": 0},
        // Angle 2 covers multicam 1-3 s: black for the first 0.6 s of this cut (multicam
        // 0.4-1 s), then green to timeline 3.6 s, black after.
        {"id": "b", "mediaId": "mc", "type": "video", "track": 1, "start": 1, "duration": 3, "in": 0.4, "multicamAngle": 1}
    ]}));
    let mut e = Engine::new(&gpu, EngineOptions::default());
    for (frame, want) in [
        (0, "red"),
        (24, "red"),
        (25, "black"),
        (39, "black"),
        (40, "green"),
        (89, "green"),
        (90, "black"),
        (99, "black"),
    ] {
        let (w, _, px, report) = render(&mut e, &gpu, &p, frame);
        assert_eq!(dominant(pixel(&px, w, 32, 18)), want, "frame {frame}");
        assert!(report.notices.is_empty(), "{:?}", report.notices);
    }
    assert_eq!(splice_engine::plan::timeline_frames(&p), 100, "the timeline keeps the multicam clip's length");
    // A bad angle index is refused with the reference's words.
    let mut bad = p.clone();
    let mut c = (*bad.clips.get(0).unwrap().clone()).clone();
    c.multicam_angle = Some(5);
    bad.clips.set(0, std::sync::Arc::new(c));
    let err = plan_frame(&bad, 0, Strictness::Monitor).unwrap_err().to_string();
    assert!(err.contains("Invalid multicam angle index: 5"), "{err}");
}

#[test]
fn the_multicam_viewer_shows_every_angle_at_the_multicam_time() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("multicam-grid");
    let mut pool = cameras(&dir);
    pool.push(json!({"id": "mc", "name": "MC", "src": "", "type": "video", "duration": 8,
        "multicam": {"angles": [{"mediaId": "red", "name": "Wide"}, {"mediaId": "green", "offset": 3},
                                {"mediaId": "blue"}, {"mediaId": "white"}]}}));
    let p = project(json!({"name": "mc", "width": 64, "height": 36, "fps": 25, "media": pool,
        "clips": [{"id": "a", "mediaId": "mc", "type": "video", "track": 1, "start": 1, "duration": 4, "in": 0.5, "multicamAngle": 2}]}));
    let at = splice_engine::multicam_at(&p, None, splice_model::Time::from_secs(2)).expect("on the multicam clip");
    assert_eq!((at.active, at.angles), (2, 4));
    assert_eq!(at.time, splice_model::Time::from_secs_f64(1.5).unwrap());
    assert!(splice_engine::multicam_at(&p, None, splice_model::Time::from_secs(6)).is_none());
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let target = splice_render::Compositor::target(&gpu, 640, 360).unwrap();
    let report = e.render_multicam(&gpu, &p, &SequenceId::Main, &at, false, &target).expect("grid");
    assert_eq!((report.columns, report.rows, report.tiles.len()), (2, 2, 4));
    assert_eq!(report.tiles[0].name, "Wide");
    assert!(!report.tiles[1].in_range && report.tiles[0].in_range && report.tiles[2].active);
    let (w, _, px) = splice_render::read_texture(&gpu, &target).unwrap();
    // Linear light: the grid's colours, the out-of-range angle dimmed to 15 %.
    let centre = |t: &splice_engine::GridTile| {
        let [x, y, rw, rh] = t.rect;
        pixel(&px, w, (x + rw / 2.0) as u32, (y + rh / 2.0) as u32)
    };
    assert_eq!(dominant(centre(&report.tiles[0])), "red");
    assert_eq!(dominant(centre(&report.tiles[2])), "blue");
    assert_eq!(dominant(centre(&report.tiles[3])), "white");
    let dim = centre(&report.tiles[1]);
    assert!(dim[1] > 0.005 && dim[1] < 0.05 && dim[0] < 0.01, "dimmed green: {dim:?}");
    // The active tile's border is the reference's yellow; red while playing.
    let border = |px: &[f32], t: &splice_engine::GridTile| {
        pixel(px, w, (t.rect[0] + 1.0) as u32, (t.rect[1] + t.rect[3] / 2.0) as u32)
    };
    let yellow = border(&px, &report.tiles[2]);
    assert!(yellow[0] > 0.8 && yellow[1] > 0.5 && yellow[2] < 0.1, "{yellow:?}");
    let report = e.render_multicam(&gpu, &p, &SequenceId::Main, &at, true, &target).expect("grid");
    let (_, _, px) = splice_render::read_texture(&gpu, &target).unwrap();
    let red = border(&px, &report.tiles[2]);
    assert!(red[0] > 0.7 && red[1] < 0.1, "{red:?}");
}

/// Two nests whose children have the same clip and media ids, size, timing and colour but read
/// different files (the review's case): the second must not be served the first's frames.
#[test]
fn nests_with_the_same_ids_for_different_files_show_their_own_files() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("nest-same-ids");
    let red = flat(&dir, "red.mov", "0xff0000", 64, 32);
    let blue = flat(&dir, "blue.mov", "0x0000ff", 64, 32);
    let child = |file: &Path| {
        json!({"name": "c", "width": 64, "height": 32, "fps": 25, "media": [media("m", file, 8.0)],
        "clips": [{"id": "x", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 0.2, "in": 0}]})
    };
    let p = project(json!({"name": "p", "width": 64, "height": 32, "fps": 25,
    "media": [nest("na", "s", child(&red), 0.2), nest("nb", "s2", child(&blue), 0.2)],
    "clips": [
        {"id": "a", "mediaId": "na", "type": "video", "track": 1, "start": 0, "duration": 0.2, "in": 0},
        {"id": "b", "mediaId": "nb", "type": "video", "track": 1, "start": 0.2, "duration": 0.2, "in": 0}
    ]}));
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let shown: Vec<&str> = (0..10).map(|f| dominant(pixel(&render(&mut e, &gpu, &p, f).2, 64, 32, 16))).collect();
    assert_eq!(shown, ["red", "red", "red", "red", "red", "blue", "blue", "blue", "blue", "blue"]);
    // The export (the same engine and cache) writes the same.
    let out = dir.join("cut.mkv");
    let o = splice_engine::ExportOptions::picture(splice_media::encode::VideoCodec::parse("ffv1_444").unwrap());
    splice_engine::export(&mut e, &gpu, &p, &out, o).expect("export");
    let mut d = splice_media::VideoDecoder::open(&out, &Default::default()).expect("open");
    let mut colours = Vec::new();
    while let Some(f) = d.next_frame().expect("decode") {
        // Y' of red (BT.709, limited) is about 63, of blue about 32.
        let y = f.sample(0, 32, 16) as f64 / (1u32 << (f.layout.components[0].depth - 8)) as f64;
        colours.push(if y > 48.0 { "red" } else { "blue" });
    }
    assert_eq!(colours, ["red", "red", "red", "red", "red", "blue", "blue", "blue", "blue", "blue"]);
}

/// A relink inside a nest that keeps every id (only the file changes) draws the new file with
/// the same engine; a draw-time notice from inside the nest is reported on every frame that
/// reuses the cached nest frame, not only the first.
#[test]
fn a_relink_inside_a_nest_draws_again_and_cached_frames_keep_their_notices() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("nest-relink");
    let red = flat(&dir, "red.mov", "0xff0000", 64, 32);
    let blue = flat(&dir, "blue.mov", "0x0000ff", 64, 32);
    let p = |file: &Path| {
        let child = json!({"name": "c", "width": 64, "height": 32, "fps": 25, "media": [media("m", file, 8.0)],
            "clips": [{"id": "x", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 2, "in": 0}]});
        project(json!({"name": "p", "width": 64, "height": 32, "fps": 25, "media": [nest("n", "s", child, 2.0)],
            "clips": [{"id": "c", "mediaId": "n", "type": "video", "track": 1, "start": 0, "duration": 2, "in": 0}]}))
    };
    let mut e = Engine::new(&gpu, EngineOptions::default());
    assert_eq!(dominant(pixel(&render(&mut e, &gpu, &p(&red), 3).2, 64, 32, 16)), "red");
    assert_eq!(dominant(pixel(&render(&mut e, &gpu, &p(&blue), 3).2, 64, 32, 16)), "blue", "relinked file");
    // An offline file inside the nest: a warning on the parent clip, each time the frame shows.
    let missing = dir.join("gone.mov");
    let offline = p(&missing);
    for pass in 0..3 {
        let (_, _, _, report) = render(&mut e, &gpu, &offline, 5);
        assert!(
            report.notices.iter().any(|n| n.clip.as_deref() == Some("c") && n.to_string().contains("offline")),
            "pass {pass}: {:?}",
            report.notices
        );
    }
    assert!(e.nest_cache_stats().0 >= 2, "the offline frame was reused from the cache");
}

/// The viewer's active angle shows the frame the program shows, at other rates and speeds and
/// reversed (a 50 fps camera at half speed in a 25 fps sequence needs camera frame 49 at the
/// sequence's frame 49; the viewer used to clamp it to 48).
#[test]
fn the_viewer_shows_the_programs_frame_at_other_rates_speeds_and_reversed() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("multicam-grid-frames");
    let n50 = numbered(&dir, "n50.mov", "50", 1.0);
    let n24 = numbered(&dir, "n24.mov", "24000/1001", 4.0);
    for (case, speed, reverse, angle, length) in [
        ("half", 0.5, false, 0, 2.0),
        ("fast", 1.5, false, 1, 2.0),
        ("back", 0.5, true, 0, 2.0),
        ("back-ntsc", 1.0, true, 1, 3.0),
    ] {
        let p = project(json!({"name": "mc", "width": 256, "height": 128, "fps": 25,
            "media": [media("a", &n50, 1.0), media("b", &n24, 4.0),
                {"id": "mc", "name": "MC", "src": "", "type": "video", "duration": 4,
                 "multicam": {"angles": [{"mediaId": "a"}, {"mediaId": "b", "offset": 0.0}]}}],
            "clips": [{"id": "c", "mediaId": "mc", "type": "video", "track": 1, "start": 0, "duration": length, "in": 0,
                       "speed": speed, "reverse": reverse, "multicamAngle": angle}]}));
        let mut e = Engine::new(&gpu, EngineOptions::default());
        let target = splice_render::Compositor::target(&gpu, 320, 180).unwrap();
        let frames = (length * 25.0) as i64;
        for f in 0..frames {
            let t = p.frame_rate.frames(f);
            let (_, _, _, program) = render(&mut e, &gpu, &p, f);
            let at = splice_engine::multicam_at(&p, None, t).expect("on the clip");
            let grid = e.render_multicam(&gpu, &p, &SequenceId::Main, &at, false, &target).expect("grid");
            let shown = program.sources.first().map(|s| s.2);
            let tile = grid.tiles[angle].source.as_ref().map(|s| s.1);
            assert!(shown.is_some(), "{case}: frame {f} shows nothing");
            assert_eq!(tile, shown, "{case}: timeline frame {f}: the viewer's active tile and the program differ");
        }
    }
}

/// The viewer shows an angle in the light the program shows it in, whatever the monitor is given,
/// and by a monitor's rules also after an export used the engine.
#[test]
fn the_multicam_viewer_shows_an_angle_as_the_program_does() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("multicam-light");
    let file = flat(&dir, "mid.mov", "0x506070", 64, 36);
    let item = |id: &str| json!({"id": id, "name": id, "src": s(&file), "type": "video", "duration": 8});
    // (A nest whose clip was never analysed: a notice on the monitor, a refusal in an export.)
    let child = json!({"name": "child", "width": 64, "height": 36, "fps": 25, "media": [item("k")],
        "clips": [{"id": "k", "mediaId": "k", "type": "video", "track": 1, "start": 0, "duration": 8, "in": 0,
            "effects": {"stabilize": {"analysis": "0123456789abcdef0123456789abcdef", "tripod": true}}}]});
    let p = project(json!({"name": "mc", "width": 64, "height": 36, "fps": 25,
        "media": [item("m"), {"id": "n", "name": "n", "src": "", "type": "video", "duration": 8, "nestedSequence": "s-n",
                      "nestedProject": child},
                  {"id": "mc", "name": "MC", "src": "", "type": "video", "duration": 8,
                      "multicam": {"angles": [{"mediaId": "m"}, {"mediaId": "n"}]}}],
        "clips": [{"id": "a", "mediaId": "mc", "type": "video", "track": 1, "start": 0, "duration": 4, "in": 0,
            "multicamAngle": 0}]}));
    let time = splice_model::Time::from_secs(1);
    let at = splice_engine::multicam_at(&p, None, time).expect("on the multicam clip");
    let mut seen = Vec::new();
    for monitor in [splice_engine::MonitorLight::Scene, splice_engine::MonitorLight::Display] {
        let options = EngineOptions { monitor, stabilize_store: Some(dir.join("store")), ..Default::default() };
        let mut e = Engine::new(&gpu, options);
        let program = splice_render::Compositor::target(&gpu, 64, 36).unwrap();
        e.render(&gpu, &p, &SequenceId::Main, time, &program).unwrap();
        let (w, _, px) = splice_render::read_texture(&gpu, &program).unwrap();
        let want = pixel(&px, w, 32, 18);
        e.render_frame(&gpu, &p, 25, 64, 36, Strictness::Export).expect("the first angle exports");
        let grid = splice_render::Compositor::target(&gpu, 640, 360).unwrap();
        let report = e.render_multicam(&gpu, &p, &SequenceId::Main, &at, false, &grid).expect("a monitor's rules");
        let (w, _, px) = splice_render::read_texture(&gpu, &grid).unwrap();
        for tile in &report.tiles {
            let [x, y, rw, rh] = tile.rect;
            let is = pixel(&px, w, (x + rw / 2.0) as u32, (y + rh / 2.0) as u32);
            for c in 0..3 {
                assert!((is[c] - want[c]).abs() < 2e-3, "{monitor:?}, angle {}: {is:?} for {want:?}", tile.angle);
            }
        }
        seen.push(want);
    }
    assert!((seen[0][0] - seen[1][0]).abs() > 0.01, "the two lights differ: {seen:?}");
}
