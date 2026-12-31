//! Wipes in four directions with a soft edge, pushes, slides and dips through a colour, as the
//! engine draws them, by numbers.

mod common;

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use splice_engine::plan::Strictness;
use splice_engine::{Engine, EngineOptions};
use splice_model::Project;
use splice_render::Gpu;
use splice_testmedia as tm;

const W: u32 = 320;
const H: u32 = 180;
/// The cut, and the length of the transition centred on it (frames).
const CUT: i64 = 24;
const LONG: i64 = 20;

fn with(mut a: Value, b: Value) -> Value {
    a.as_object_mut().unwrap().extend(b.as_object().unwrap().clone());
    a
}

fn project(value: &Value) -> Project {
    splice_model::migrate::open_any(&value.to_string()).expect("project opens").project
}

/// Every pixel says where it is: its green rises to the right, its blue downwards; the red is
/// `red`.
fn map(dir: &Path, red: u8) -> PathBuf {
    let path = dir.join(format!("map{red}.mkv"));
    let graph = format!(
        "nullsrc=s={W}x{H}:r=24:d=3,format=gbrp,geq=r={red}:g='40+X/2':b='40+Y',setparams=color_primaries=bt709:color_trc=bt709"
    );
    tm::ffmpeg(&["-f", "lavfi", "-i", &graph, "-c:v", "ffv1", path.to_str().unwrap()]);
    path
}

fn media(id: &str, path: &Path) -> Value {
    json!({"id": id, "name": id, "src": path, "type": "video", "duration": 3})
}

/// `a` for a second, then `b`, with a transition into it.
fn pair(a: &Path, b: &Path, more: Value) -> Value {
    let half = LONG as f64 / 48.0;
    let first = json!({"id": "a", "mediaId": "a", "type": "video", "track": 1, "start": 0, "duration": 1, "in": 0.5});
    let next = json!({"id": "b", "mediaId": "b", "type": "video", "track": 1, "start": 1, "duration": 1, "in": 0.5,
                      "transition": "wipe", "transitionDuration": 2.0 * half, "transitionBefore": half});
    json!({"name": "s", "width": W, "height": H, "fps": 24, "media": [media("a", a), media("b", b)],
           "clips": [first, with(next, more)]})
}

struct Pic {
    w: u32,
    h: u32,
    px: Vec<[f32; 4]>,
}

impl Pic {
    fn at(&self, x: u32, y: u32) -> [f32; 3] {
        let p = self.px[(y * self.w + x) as usize];
        [p[0], p[1], p[2]].map(|v| v * 255.0)
    }
}

fn sized(e: &mut Engine, gpu: &Gpu, p: &Project, frame: i64, (w, h): (u32, u32)) -> Pic {
    let (tex, ..) = e.render_frame(gpu, p, frame, w, h, Strictness::Monitor).expect("renders");
    let (w, h, px) = splice_render::read_texture(gpu, &tex).expect("reads");
    Pic { w, h, px: px.as_chunks::<4>().0.to_vec() }
}

fn draw(e: &mut Engine, gpu: &Gpu, p: &Project, frame: i64) -> Pic {
    sized(e, gpu, p, frame, (W, H))
}

fn apart(a: &Pic, b: &Pic) -> f32 {
    assert_eq!((a.w, a.h), (b.w, b.h));
    a.px.iter().zip(&b.px).flat_map(|(a, b)| (0..4).map(move |c| (a[c] - b[c]).abs())).fold(0.0, f32::max) * 255.0
}

const WAYS: [&str; 4] = ["right", "left", "down", "up"];

/// Where a pixel is, for an edge going `way`: how far along it, of how many.
fn along(way: &str, x: u32, y: u32) -> (u32, u32) {
    match way {
        "right" => (x, W),
        "left" => (W - 1 - x, W),
        "down" => (y, H),
        _ => (H - 1 - y, H),
    }
}

/// A push, a slide and a hard wipe at every quarter: each pixel is that of the clip it should
/// show, from the place it has moved from.
#[test]
fn every_pixel_is_the_right_clips_from_where_it_moved() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("sweeps-places");
    let (a, b) = (map(&dir, 30), map(&dir, 220));
    let mut e = Engine::new(&gpu, EngineOptions::default());
    for motion in ["wipe", "push", "slide"] {
        for way in WAYS {
            let p = project(&pair(&a, &b, json!({"transitionStyle": {"motion": motion, "direction": way}})));
            for quarter in 1..4 {
                let pic = draw(&mut e, &gpu, &p, CUT - LONG / 2 + LONG * quarter / 4);
                for (x, y) in [(3, 5), (81, 47), (160, 90), (158, 88), (238, 133), (316, 175)] {
                    let (d, of) = along(way, x, y);
                    let edge = (f64::from(of) * quarter as f64 / 4.0).round() as u32;
                    let incoming = d < edge;
                    // How far along the way what is shown here was.
                    let from = match (motion, incoming) {
                        ("wipe", _) | ("slide", false) => d,
                        (_, true) => d + of - edge,
                        (_, false) => d - edge,
                    };
                    let (sx, sy) = match way {
                        "right" => (from, y),
                        "left" => (W - 1 - from, y),
                        "down" => (x, from),
                        _ => (x, H - 1 - from),
                    };
                    let want = [if incoming { 220.0 } else { 30.0 }, 40.0 + f64::from(sx / 2), 40.0 + f64::from(sy)];
                    let got = pic.at(x, y);
                    let off = (0..3).map(|i| (f64::from(got[i]) - want[i]).abs()).fold(0.0, f64::max);
                    assert!(off < 1.0, "{motion} {way} {quarter}/4 at {x},{y}: {got:?}, not {want:?}");
                }
            }
        }
    }
}

/// The plain wipe is the one there always was, and a styled one that says the same draws the same.
#[test]
fn a_look_that_says_nothing_new_changes_no_pixel_and_both_ends_are_the_clips() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("sweeps-ends");
    let (a, b) = (map(&dir, 30), map(&dir, 220));
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let plain = project(&pair(&a, &b, json!({})));
    let said = json!({"motion": "wipe", "direction": "right", "softness": 0});
    let said = project(&pair(&a, &b, json!({"transitionStyle": said})));
    for f in [CUT - 10, CUT - 5, CUT, CUT + 9] {
        assert_eq!(apart(&draw(&mut e, &gpu, &plain, f), &draw(&mut e, &gpu, &said, f)), 0.0, "{f}");
    }
    let cut = project(&pair(&a, &b, json!({"transition": "none"})));
    for motion in ["wipe", "push", "slide"] {
        for way in WAYS {
            let look = json!({"motion": motion, "direction": way, "softness": 20});
            let p = project(&pair(&a, &b, json!({"transitionStyle": look})));
            for f in [CUT - LONG / 2 - 1, CUT + LONG / 2] {
                assert_eq!(apart(&draw(&mut e, &gpu, &p, f), &draw(&mut e, &gpu, &cut, f)), 0.0, "{motion} {way} {f}");
            }
            // (The first frame of the transition is all outgoing.)
            let first = draw(&mut e, &gpu, &p, CUT - LONG / 2);
            assert!((0..W).step_by(9).all(|x| (first.at(x, 60)[0] - 30.0).abs() < 1.0), "{motion} {way}");
        }
    }
}

/// The soft edge: as wide as it says, in parts of the height, whichever way it goes; a mix of the
/// two, and neither darker nor lighter where both are one colour.
#[test]
fn a_soft_edge_is_as_wide_as_it_says_at_every_size() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("sweeps-soft");
    let (a, b) = (map(&dir, 30), map(&dir, 220));
    let mut e = Engine::new(&gpu, EngineOptions::default());
    for way in WAYS {
        let p = project(&pair(&a, &b, json!({"transitionStyle": {"direction": way, "softness": 40}})));
        for k in [1, 2] {
            let pic = sized(&mut e, &gpu, &p, CUT, (W / k, H / k));
            let line: Vec<f32> = match way {
                "right" => (0..pic.w).map(|x| pic.at(x, 30 / k)[0]).collect(),
                "left" => (0..pic.w).rev().map(|x| pic.at(x, 30 / k)[0]).collect(),
                "down" => (0..pic.h).map(|y| pic.at(30 / k, y)[0]).collect(),
                _ => (0..pic.h).rev().map(|y| pic.at(30 / k, y)[0]).collect(),
            };
            let between = line.iter().filter(|v| (32.0..218.0).contains(*v)).count() as f64;
            let want = 0.4 * f64::from(H / k);
            assert!((between - want).abs() <= 2.0, "{way} /{k}: {between} pixels, not {want}");
            assert!((line[line.len() / 2] - 125.0).abs() < 4.0, "{way}: {}", line[line.len() / 2]);
            assert!(line.windows(2).all(|w| w[1] <= w[0] + 0.6), "{way}: one slope");
            // The green and the blue are the same in both clips: the edge does not show in them.
            for (x, y) in [(40, 30), (150, 30), (160, 100), (300, 170)] {
                let got = pic.at(x / k, y / k);
                let want = [40.0 + (x / k * k) as f32 / 2.0, 40.0 + (y / k * k) as f32];
                assert!((got[1] - want[0]).abs() < 2.0 && (got[2] - want[1]).abs() < 2.0, "{way} {got:?} {want:?}");
            }
        }
    }
}

/// With nothing on one side (a clip switched off, or no clip before it) the track below is seen,
/// and a push moves what there is.
#[test]
fn a_missing_side_shows_what_is_below() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("sweeps-below");
    let (a, b, below) = (map(&dir, 30), map(&dir, 220), map(&dir, 120));
    let mut e = Engine::new(&gpu, EngineOptions::default());
    for (motion, soft) in [("push", 0), ("slide", 0), ("wipe", 10)] {
        for off in [0, 1] {
            let look = json!({"motion": motion, "direction": "left", "softness": soft});
            let mut v = pair(&a, &b, json!({"track": 2, "transitionStyle": look}));
            v["clips"][0]["track"] = json!(2);
            v["clips"][off]["enabled"] = json!(false);
            v["media"].as_array_mut().unwrap().push(media("low", &below));
            v["clips"].as_array_mut().unwrap().push(
                json!({"id": "low", "mediaId": "low", "type": "video", "track": 1, "start": 0, "duration": 2, "in": 0}),
            );
            let pic = draw(&mut e, &gpu, &project(&v), CUT);
            let (outgoing, incoming) = (pic.at(20, 90)[0], pic.at(300, 90)[0]);
            let want = if off == 0 { (120.0, 220.0) } else { (30.0, 120.0) };
            assert!(
                (outgoing - want.0).abs() < 1.0 && (incoming - want.1).abs() < 1.0,
                "{motion} {off}: {outgoing} {incoming}"
            );
        }
    }
}

/// A dip through white and through a colour: the colour itself at the cut, straight mixes on the
/// way, the same in a nest and at half size; black is what it always was.
#[test]
fn a_dip_goes_through_its_colour() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("sweeps-dips");
    let (a, b) = (map(&dir, 30), map(&dir, 220));
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let dip = |look: Value| pair(&a, &b, json!({"transition": "fade", "transitionStyle": look}));
    let bare = project(&pair(&a, &b, json!({"transition": "none"})));
    for (hex, colour) in [("#ffffff", [255.0; 3]), ("#c86414", [200.0, 100.0, 20.0]), ("#000000", [0.0; 3])] {
        let flat = dip(json!({"color": hex}));
        let nest = json!({"id": "n", "name": "n", "src": "", "type": "video", "duration": 2, "nestedProject": flat});
        let nest = json!({"name": "s", "width": W, "height": H, "fps": 24, "media": [nest], "clips": [
            {"id": "c", "mediaId": "n", "type": "video", "track": 1, "start": 0, "duration": 2, "in": 0}]});
        let (flat, nest) = (project(&flat), project(&nest));
        // Out over the half before the cut, in over the half after it.
        for (frame, left) in
            [(CUT - 10, 1.0), (CUT - 5, 0.5), (CUT - 1, 0.1), (CUT, 0.0), (CUT + 5, 0.5), (CUT + 10, 1.0)]
        {
            let (pic, was) = (draw(&mut e, &gpu, &flat, frame), draw(&mut e, &gpu, &bare, frame));
            for (x, y) in [(10, 10), (160, 90), (300, 170)] {
                let (got, own) = (pic.at(x, y), was.at(x, y));
                for i in 0..3 {
                    let want = own[i] * left + colour[i] * (1.0 - left);
                    assert!((got[i] - want).abs() < 0.6, "{hex} {frame}: {got:?} from {own:?}");
                }
            }
            assert!(apart(&draw(&mut e, &gpu, &nest, frame), &pic) < 0.6, "{hex} {frame}: a nest");
            let half = sized(&mut e, &gpu, &flat, frame, (W / 2, H / 2)).at(80, 45);
            assert!((half[0] - pic.at(160, 90)[0]).abs() < 1.0, "{hex} {frame}: half size");
        }
    }
    let plain = project(&pair(&a, &b, json!({"transition": "fade"})));
    let black = project(&dip(json!({"color": "#000000"})));
    for f in [CUT - 4, CUT, CUT + 3] {
        assert_eq!(apart(&draw(&mut e, &gpu, &plain, f), &draw(&mut e, &gpu, &black, f)), 0.0);
    }
}

/// Where the incoming clip is transparent the edge uncovers the track below, not the outgoing clip:
/// that is what is there after the transition, so nothing jumps at its end.
#[test]
fn what_the_incoming_clip_leaves_open_is_what_is_below_as_after_the_transition() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("sweeps-open");
    let (a, b, below) = (map(&dir, 30), map(&dir, 220), map(&dir, 120));
    let mut e = Engine::new(&gpu, EngineOptions::default());
    for (motion, soft) in [("push", 0), ("slide", 0), ("wipe", 10)] {
        let look = json!({"motion": motion, "direction": "right", "softness": soft});
        let small = json!({"track": 2, "transitionStyle": look,
            "transform": {"x": 0, "y": 0, "scale": 50, "rotation": 0}});
        let mut v = pair(&a, &b, small);
        v["clips"][0]["track"] = json!(2);
        v["media"].as_array_mut().unwrap().push(media("low", &below));
        v["clips"].as_array_mut().unwrap().push(
            json!({"id": "low", "mediaId": "low", "type": "video", "track": 1, "start": 0, "duration": 2, "in": 0}),
        );
        let p = project(&v);
        let (mid, last, after) = (
            draw(&mut e, &gpu, &p, CUT),
            draw(&mut e, &gpu, &p, CUT + LONG / 2 - 1),
            draw(&mut e, &gpu, &p, CUT + LONG / 2),
        );
        for (x, y) in [(20, 10), (100, 20), (20, 170)] {
            assert!((mid.at(x, y)[0] - 120.0).abs() < 1.0, "{motion}: {:?}", mid.at(x, y));
            assert!((last.at(x, y)[0] - after.at(x, y)[0]).abs() < 1.0, "{motion}: a jump at the end");
        }
        assert!((mid.at(300, 10)[0] - 30.0).abs() < 1.0, "{motion}: ahead of the edge {:?}", mid.at(300, 10));
    }
}

/// A clip and its shadow are one picture: they dip together, through any colour.
#[test]
fn a_shadow_dips_with_its_clip() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("sweeps-dip-shadow");
    let (a, b) = (map(&dir, 30), map(&dir, 220));
    let mut e = Engine::new(&gpu, EngineOptions::default());
    // The clip is x 80..240; its shadow a tenth of the height further right.
    let mut at = |look: Value, frame: i64| {
        let more = json!({"transition": "fade", "transitionStyle": look,
            "finish": {"shadow": {"opacity": 100, "distance": 10, "angle": 90, "blur": 0, "color": "#ff0000"}},
            "transform": {"x": 0, "y": 0, "scale": 50, "rotation": 0}});
        draw(&mut e, &gpu, &project(&pair(&a, &b, more)), frame).at(249, 90)
    };
    for (hex, colour) in [("#ffffff", [255.0; 3]), ("#000000", [0.0; 3]), ("#0000ff", [0.0, 0.0, 255.0])] {
        for (frame, left) in [(CUT, 0.0), (CUT + 5, 0.5), (CUT + 10, 1.0)] {
            let got = at(json!({"color": hex}), frame);
            for i in 0..3 {
                let want = [255.0, 0.0, 0.0][i] * left + colour[i] * (1.0 - left);
                assert!((got[i] - want).abs() < 1.0, "{hex} {frame}: {got:?}");
            }
        }
    }
}

/// What a dip mixes in lies over a blur and grain, and a scaled clip's surroundings stay black.
#[test]
fn a_dip_covers_the_clips_own_effects_and_nothing_beside_the_clip() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("sweeps-dip-effects");
    let (a, b) = (map(&dir, 30), map(&dir, 220));
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let more = json!({"transition": "fade", "transitionStyle": {"color": "#ffffff"},
        "finish": {"blur": {"amount": 2}, "grain": {"amount": 60}},
        "transform": {"x": 0, "y": 0, "scale": 50, "rotation": 0}});
    let pic = draw(&mut e, &gpu, &project(&pair(&a, &b, more)), CUT);
    for (x, y) in [(100, 60), (160, 90), (200, 120)] {
        assert_eq!(pic.at(x, y), [255.0; 3]);
    }
    assert_eq!(pic.at(20, 20), [0.0; 3]);
}

/// Grey with black and white stripes in the middle, which a correction hides.
fn writing(dir: &Path) -> PathBuf {
    let path = dir.join("writing.mkv");
    let graph = format!(
        "nullsrc=s={W}x{H}:r=24:d=3,format=gray,geq=lum='if(between(X,110,209)*between(Y,60,119),255*mod(floor(X/4)+floor(Y/4),2),110)',format=yuv444p"
    );
    tm::ffmpeg(&["-f", "lavfi", "-i", &graph, "-c:v", "ffv1", path.to_str().unwrap()]);
    path
}

/// The most turns from light to dark and back in one row: over 5, something can be read there.
fn turns(p: &Pic) -> usize {
    let row = |y: u32| {
        let (mut turns, mut last, mut up) = (0, p.at(0, y)[1], None);
        for x in 1..p.w {
            let v = p.at(x, y)[1];
            if (v - last).abs() > 40.0 {
                let now = v > last;
                turns += usize::from(up != Some(now));
                (up, last) = (Some(now), v);
            } else if up == Some(v > last) {
                last = v;
            }
        }
        turns
    };
    (0..p.h).map(row).max().unwrap()
}

#[test]
fn what_is_hidden_stays_hidden_on_the_way_out_and_on_the_way_in() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("sweeps-hidden");
    let path = writing(&dir);
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let window = json!({"shape": "rectangle", "x": 50, "y": 50, "width": 42, "height": 45, "feather": 4});
    let hides = json!({"secondaries": [{"id": 1, "window": window, "correction": {"mosaic": 20, "blur": 6}}]});
    let bare = project(&pair(&path, &path, json!({"transition": "none"})));
    assert!(turns(&draw(&mut e, &gpu, &bare, CUT)) > 15);
    let fade = [json!({"transition": "fade", "transitionStyle": {"color": "#ffffff"}})];
    let sweeps = ["wipe", "push", "slide"].into_iter().flat_map(|m| {
        WAYS.map(
            |w| json!({"transitionStyle": {"motion": m, "direction": w, "softness": if m == "wipe" { 10 } else { 0 }}}),
        )
    });
    for look in fade.into_iter().chain(sweeps) {
        let mut v = pair(&path, &path, look.clone());
        for i in 0..2 {
            v["clips"][i]["color"] = hides.clone();
        }
        let p = project(&v);
        for frame in (CUT - LONG / 2..=CUT + LONG / 2).step_by(3) {
            for size in [(W, H), (W / 2, H / 2)] {
                let n = turns(&sized(&mut e, &gpu, &p, frame, size));
                assert!(n <= 5, "{look} at {frame}: {n} turns");
            }
        }
    }
}
