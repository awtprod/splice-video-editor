//! Irises, a clock, a wipe by a picture, a film dissolve, a light leak, a blur, a zoom and a whip
//! pan, as the engine draws them, by numbers.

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

const HALF: i64 = LONG / 2;

/// The two clips and a transition of `kind` with a look (what is null of it is not said).
fn look(a: &Path, b: &Path, kind: &str, mut style: Value) -> Value {
    style.as_object_mut().unwrap().retain(|_, v| !v.is_null());
    pair(a, b, json!({"transition": kind, "transitionStyle": style}))
}

fn picture(dir: &Path, name: &str, graph: &str) -> PathBuf {
    let path = dir.join(name);
    tm::ffmpeg(&["-f", "lavfi", "-i", graph, "-frames:v", "1", path.to_str().unwrap()]);
    path
}

/// The same with a still for a wipe to go by: its brightness rises from left to right.
fn by_ramp(dir: &Path, a: &Path, b: &Path, style: Value) -> Value {
    let ramp = picture(dir, "ramp.png", "color=black:s=256x144,format=rgb24,geq=r=X:g=X:b=X");
    let mut v = look(a, b, "wipe", with(json!({"motion": "luma", "picture": "ramp"}), style));
    v["media"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id": "ramp", "name": "ramp", "src": ramp, "type": "video", "duration": 1, "still": true}));
    v
}

const ALL: [(&str, &str); 9] = [
    ("wipe", "iris"),
    ("wipe", "box"),
    ("wipe", "clock"),
    ("wipe", "luma"),
    ("dissolve", "film"),
    ("dissolve", "blur"),
    ("dissolve", "zoom"),
    ("dissolve", "whip"),
    ("dissolve", "leak"),
];

/// Every one begins with the outgoing clip to the pixel, ends with the incoming, and is something
/// between that is neither, the same in a nested sequence and nearly the same at half size.
#[test]
fn every_one_starts_and_ends_on_the_exact_frame() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("passages-ends");
    let (a, b) = (map(&dir, 30), map(&dir, 220));
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let cut = project(&pair(&a, &b, json!({"transition": "none"})));
    // The outgoing clip alone, longer: what it shows at the cut and after it.
    let mut alone = pair(&a, &b, json!({"enabled": false, "transition": "none", "track": 2}));
    alone["clips"][0]["duration"] = json!(2);
    let alone = project(&alone);
    for (kind, motion) in ALL {
        for ease in [None, Some("in"), Some("out"), Some("inOut")] {
            let ease = if motion == "whip" { None } else { ease };
            let style = json!({"motion": motion, "ease": ease});
            let flat = if motion == "luma" { by_ramp(&dir, &a, &b, style) } else { look(&a, &b, kind, style) };
            let nest =
                json!({"id": "n", "name": "n", "src": "", "type": "video", "duration": 2, "nestedProject": flat});
            let nest = json!({"name": "s", "width": W, "height": H, "fps": 24, "media": [nest], "clips": [
                {"id": "c", "mediaId": "n", "type": "video", "track": 1, "start": 0, "duration": 2, "in": 0}]});
            let (p, nest) = (project(&flat), project(&nest));
            for f in [CUT - HALF - 1, CUT - HALF] {
                assert_eq!(apart(&draw(&mut e, &gpu, &p, f), &draw(&mut e, &gpu, &alone, f)), 0.0, "{motion} {f}");
            }
            for f in [CUT + HALF, CUT + HALF + 1] {
                assert_eq!(apart(&draw(&mut e, &gpu, &p, f), &draw(&mut e, &gpu, &cut, f)), 0.0, "{motion} {f}");
            }
            let middle = draw(&mut e, &gpu, &p, CUT);
            for other in [&alone, &cut] {
                let far = apart(&middle, &draw(&mut e, &gpu, other, CUT));
                assert!(far > 3.0, "{motion} {ease:?}: {far}");
            }
            assert!(apart(&middle, &draw(&mut e, &gpu, &nest, CUT)) < 0.6, "{motion}: in a nest");
            let half = sized(&mut e, &gpu, &p, CUT, (W / 2, H / 2));
            let off = (0..H / 2).flat_map(|y| (0..W / 2).map(move |x| (x, y))).filter(|&(x, y)| {
                let (s, l) = (half.at(x, y), middle.at(2 * x, 2 * y));
                (0..3).any(|i| (s[i] - l[i]).abs() > 6.0)
            });
            // (Along a hard edge a pixel of the half size is two of the whole.)
            let off = off.count() as f64 / f64::from(W * H / 4);
            assert!(off < 0.03, "{motion} {ease:?}: {off} of the half size picture is another");
        }
    }
}

/// Where the incoming clip shows, by the geometry said: a circle, a box, a pie, a brightness.
#[test]
fn an_edge_opens_the_shape_it_says() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("passages-shapes");
    let (a, b) = (map(&dir, 30), map(&dir, 220));
    let mut e = Engine::new(&gpu, EngineOptions::default());
    // How early a pixel changes over, 0..1.
    let first = |motion: &str, x: f64, y: f64| {
        let (dx, dy) = (x - 160.0, y - 90.0);
        match motion {
            "iris" => dx.hypot(dy) / 160f64.hypot(90.0),
            "box" => (dx.abs() / 160.0).max(dy.abs() / 90.0),
            "clock" => (dx.atan2(-dy) / std::f64::consts::TAU).rem_euclid(1.0),
            _ => x / 320.0,
        }
    };
    for (motion, back) in [("iris", "in"), ("box", "in"), ("clock", "anticlockwise"), ("luma", "light")] {
        for (way, reversed) in [(None, false), (Some(back), true)] {
            let style = json!({"motion": motion, "direction": way});
            let v = if motion == "luma" { by_ramp(&dir, &a, &b, style) } else { look(&a, &b, "wipe", style) };
            let p = project(&v);
            for quarter in 1..4 {
                let pic = draw(&mut e, &gpu, &p, CUT - HALF + LONG * quarter / 4);
                let mut seen = [0, 0];
                for (x, y) in (0..H).step_by(7).flat_map(|y| (0..W).step_by(7).map(move |x| (x, y))) {
                    let f = first(motion, f64::from(x) + 0.5, f64::from(y) + 0.5);
                    let f = if reversed { 1.0 - f } else { f };
                    let left = quarter as f64 / 4.0 - f;
                    if left.abs() < 0.02 {
                        continue;
                    }
                    let want = [if left > 0.0 { 220.0 } else { 30.0 }, 40.0 + (x / 2) as f32, 40.0 + y as f32];
                    let got = pic.at(x, y);
                    assert!(
                        (0..3).all(|i| (got[i] - want[i]).abs() < 1.0),
                        "{motion} {way:?} {quarter}/4 {x},{y}: {got:?}, not {want:?}"
                    );
                    seen[usize::from(left > 0.0)] += 1;
                }
                assert!(seen[0] > 20 && seen[1] > 20, "{motion} {way:?} {quarter}: {seen:?}");
            }
        }
    }
}

/// Mixing as light changes what is seen of the two sides, not where the edge is: the picture a wipe
/// goes by steers with its brightness as it is stored.
#[test]
fn a_picture_wipes_edge_is_in_the_same_place_when_light_is_mixed() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("passages-linear");
    let (a, b) = (map(&dir, 30), map(&dir, 220));
    let mut signal = Engine::new(&gpu, EngineOptions::default());
    let mut linear =
        Engine::new(&gpu, EngineOptions { blend: splice_engine::BlendSpace::Linear, ..EngineOptions::default() });
    for way in [None, Some("light")] {
        let p = project(&by_ramp(&dir, &a, &b, json!({"motion": "luma", "direction": way})));
        for frame in [4, 8, 10, 16] {
            // (Pixels of the row that are the incoming clip's; its red is the brighter in both.)
            let count = |e: &mut Engine| {
                let pic = draw(e, &gpu, &p, CUT - HALF + frame);
                let row: Vec<f32> = (0..W).map(|x| pic.at(x, 90)[0]).collect();
                let (low, high) = row.iter().fold((f32::MAX, f32::MIN), |(l, h), v| (l.min(*v), h.max(*v)));
                row.iter().filter(|v| **v > (low + high) / 2.0).count() as i64
            };
            let (codes, light) = (count(&mut signal), count(&mut linear));
            assert!((codes - i64::from(W) * frame / LONG).abs() <= 2, "{way:?} {frame}: {codes}");
            assert!((codes - light).abs() <= 2, "{way:?} {frame}: {light} pixels, not {codes}");
        }
    }
}

/// A border is as wide as it says, in its colour, along every edge; a soft one goes over into both.
#[test]
fn a_border_runs_along_the_edge() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("passages-border");
    let (a, b) = (map(&dir, 30), map(&dir, 220));
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let green = |p: [f32; 3]| (p[1] - 255.0).abs() < 1.0 && p[0] < 1.0 && p[2] < 1.0;
    for (motion, way, down) in [
        ("wipe", "right", false),
        ("wipe", "up", true),
        ("iris", "out", false),
        ("box", "in", true),
        ("clock", "clockwise", true),
    ] {
        let style = json!({"motion": motion, "direction": way, "border": 10, "color": "#00ff00"});
        let p = project(&look(&a, &b, "wipe", style));
        for k in [1, 2] {
            let pic = sized(&mut e, &gpu, &p, CUT + 2, (W / k, H / k));
            // Along a line through the middle (a clock's hand is past the bottom: beside it).
            let line: Vec<_> = match (motion, down) {
                ("clock", _) => (0..pic.w / 2).map(|x| pic.at(x, 150 / k)).collect(),
                (_, true) => (0..pic.h).map(|y| pic.at(pic.w / 2, y)).collect(),
                _ => (0..pic.w).map(|x| pic.at(x, pic.h / 2)).collect(),
            };
            let edges = if matches!(motion, "iris" | "box") { 2 } else { 1 };
            let runs = line.iter().filter(|p| green(**p)).count() as f64 / f64::from(edges);
            let mut want = 0.1 * f64::from(H / k);
            if motion == "clock" {
                // (Cut level, not across.)
                want /= (std::f64::consts::TAU * 0.6).cos().abs();
            }
            assert!((runs - want).abs() <= 2.0, "{motion} {way} /{k}: {runs} pixels of border, not {want}");
        }
        for f in [CUT - HALF, CUT + HALF] {
            let pic = draw(&mut e, &gpu, &p, f);
            assert!(!pic.px.iter().any(|p| p[1] > 0.99), "{motion}: no border at the ends");
        }
    }
    let soft = json!({"border": 10, "color": "#00ff00", "softness": 20});
    let pic = draw(&mut e, &gpu, &project(&look(&a, &b, "wipe", soft)), CUT);
    let steps = (1..W).map(|x| (pic.at(x, 9)[1] - pic.at(x - 1, 9)[1]).abs()).fold(0.0, f32::max);
    assert!(steps < 12.0, "soft on both sides: {steps}");
}

/// Two clips mix as light in a film dissolve, in an HDR programme too; a light leak is that and
/// more light, in its colour, most in the middle.
#[test]
fn a_film_dissolve_mixes_light() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("passages-film");
    let (a, b) = (map(&dir, 30), map(&dir, 220));
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let film = project(&look(&a, &b, "dissolve", json!({"motion": "film"})));
    let cut = project(&pair(&a, &b, json!({"transition": "none"})));
    let mut alone = pair(&a, &b, json!({"enabled": false, "transition": "none", "track": 2}));
    alone["clips"][0]["duration"] = json!(2);
    let alone = project(&alone);
    let pq = |v: f64| {
        let ep = v.powf(1.0 / 78.84375);
        ((ep - 0.8359375).max(0.0) / (18.8515625 - 18.6875 * ep)).powf(1.0 / 0.1593017578125)
    };
    for hdr in [false, true] {
        let signal = splice_render::SignalCurve::Pq;
        e.set_program(hdr.then_some(splice_engine::colour::Program { signal })).unwrap();
        let light = |v: f32| if hdr { pq(f64::from(v) / 255.0) } else { (f64::from(v) / 255.0).powf(2.4) };
        for (f, w) in [(CUT - 5, 0.25), (CUT, 0.5), (CUT + 5, 0.75)] {
            let pic = draw(&mut e, &gpu, &film, f);
            // (Neither clip moves: any frame of one is any other.)
            let sides = [draw(&mut e, &gpu, &alone, CUT - 12), draw(&mut e, &gpu, &cut, CUT + 12)];
            for (x, y) in [(10, 10), (160, 90), (300, 170)] {
                let [one, two] = [&sides[0], &sides[1]].map(|s| s.at(x, y).map(light));
                let got = pic.at(x, y).map(light);
                for i in 0..3 {
                    let want = one[i] * (1.0 - w) + two[i] * w;
                    assert!((got[i] - want).abs() < 0.006 * want.max(0.002), "hdr {hdr} {f}: {got:?} not {want}");
                }
            }
        }
        // Black light on a leak adds nothing; its own does, and all of it stays within what a
        // programme holds.
        let mut sum = |amount: f64, f: i64| {
            let p = project(&look(&a, &b, "dissolve", json!({"motion": "leak", "amount": amount, "color": "#2040ff"})));
            let pic = draw(&mut e, &gpu, &p, f);
            let all = pic.px.iter().fold([0.0; 3], |s, p| [0, 1, 2].map(|i| s[i] + f64::from(p[i])));
            all.map(|v| v / f64::from(W * H))
        };
        let (none, some, much) = (sum(0.0, CUT), sum(50.0, CUT), sum(100.0, CUT));
        let plain = draw(&mut e, &gpu, &film, CUT);
        let of_plain = plain.px.iter().map(|p| f64::from(p[2])).sum::<f64>() / f64::from(W * H);
        assert!((none[2] - of_plain).abs() < 1e-3, "{none:?} {of_plain}");
        assert!(some[2] > none[2] + 0.02 && much[2] > some[2] + 0.01, "{none:?} {some:?} {much:?}");
        assert!(some[2] - none[2] > some[0] - none[0], "blue light: {none:?} {some:?}");
    }
}

/// A flat picture with one upright line in it, `at` pixels from the left.
fn lined(dir: &Path, name: &str, at: u32, back: &str) -> PathBuf {
    let path = dir.join(name);
    let graph = format!("color={back}:s={W}x{H}:r=24:d=3,format=gbrp,drawbox=x={at}:y=0:w=4:h={H}:color=white:t=fill");
    let tagged = format!("{graph},setparams=color_primaries=bt709:color_trc=bt709");
    tm::ffmpeg(&["-f", "lavfi", "-i", &tagged, "-c:v", "ffv1", path.to_str().unwrap()]);
    path
}

/// A whip pan: both side by side, half of each in the middle, and a line is smeared as far as it
/// goes while the shutter is open, across the pan not at all; without a smear it is where it is.
#[test]
fn a_whip_pan_moves_and_smears() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("passages-whip");
    let (a, b) = (lined(&dir, "a.mkv", 100, "black"), lined(&dir, "b.mkv", 100, "black"));
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let lit = |pic: &Pic| (0..W).filter(|x| pic.at(*x, 90)[0] > 20.0).collect::<Vec<_>>();
    let mut at = |amount: f64, way: &str, f: i64| {
        let style = json!({"motion": "whip", "amount": amount, "direction": way});
        draw(&mut e, &gpu, &project(&look(&a, &b, "dissolve", style)), f)
    };
    // Halfway each has gone half the width: the outgoing one's line is at 260, the other's off.
    assert_eq!(lit(&at(0.0, "right", CUT)), [260, 261, 262, 263]);
    // To the left the outgoing one's is off and the incoming one's at 260.
    assert_eq!(lit(&at(0.0, "left", CUT)), [260, 261, 262, 263]);
    // Smeared: 1.875 widths a transition in the middle, a frame a twentieth of it, half a shutter.
    let smeared = lit(&at(25.0, "right", CUT));
    let want = 1.875 * 320.0 / 20.0 * 0.5;
    assert!((smeared.len() as f64 - want - 3.0).abs() <= 3.0, "{} pixels wide, not {want}", smeared.len());
    let middle = f64::from(smeared[0] + smeared[smeared.len() - 1]) / 2.0;
    assert!((middle - 261.5).abs() < 1.0, "and about where it is: {middle}");
    // Up and down, a line that goes that way stays as sharp as it was.
    let up = at(100.0, "up", CUT);
    assert_eq!(lit(&up), [100, 101, 102, 103]);
    assert!(up.at(101, 90)[0] > 250.0 && up.at(99, 90)[0] < 1.0);
}

/// A zoom enlarges about the middle and a blur is as wide as it says, at every size; both mix.
#[test]
fn a_zoom_enlarges_and_a_blur_blurs() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("passages-zoom");
    let (a, b) = (lined(&dir, "a.mkv", 200, "black"), lined(&dir, "b.mkv", 100, "black"));
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let mut at = |motion: &str, amount: f64, f: i64, k: u32| {
        let p = project(&look(&a, &b, "dissolve", json!({"motion": motion, "amount": amount})));
        sized(&mut e, &gpu, &p, f, (W / k, H / k))
    };
    // A quarter of the way: 1 + 6 * 0.5 to the power of a quarter.
    let pic = at("zoom", 50.0, CUT - 5, 1);
    let scale = 4f64.powf(0.25);
    let lit: Vec<u32> = (0..W).filter(|x| pic.at(*x, 90)[0] > 60.0).collect();
    let middle = f64::from(lit[0] + lit[lit.len() - 1] + 1) / 2.0;
    let want = 160.0 + (202.0 - 160.0) * scale;
    assert!((middle - want).abs() < 1.5, "the line is at {middle}, not {want}: {lit:?}");
    // Out of focus in the middle: 0.08 heights at the most, times a half.
    for k in [1, 2] {
        let pic = at("blur", 50.0, CUT, k);
        let light: Vec<f64> =
            (0..pic.w).map(|x| (2.0 * f64::from(pic.at(x, pic.h / 2)[0]) / 255.0).powf(2.4)).collect();
        let right = &light[light.len() * 150 / 320..];
        let sum: f64 = right.iter().sum();
        let mean = right.iter().enumerate().map(|(x, v)| x as f64 * v).sum::<f64>() / sum;
        let var = right.iter().enumerate().map(|(x, v)| (x as f64 - mean).powi(2) * v).sum::<f64>() / sum;
        let want = 0.04 * f64::from(pic.h);
        assert!((var.sqrt() - want).abs() < 0.15 * want + 0.5, "/{k}: {} not {want}", var.sqrt());
        // Half of each, mixed as a cross dissolve does, and next to no light is lost (a little at the
        // edges of a hard line, which lie between two samples).
        assert!(k == 2 || (sum - 4.0).abs() < 0.6, "{sum}");
    }
}

/// On an upper track, with a clip smaller than the frame, what is below neither moves nor blurs; and
/// a side that is not there is what is below.
#[test]
fn what_is_below_stays_as_it_is() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("passages-below");
    let (a, b, below) = (map(&dir, 30), map(&dir, 220), map(&dir, 120));
    let mut e = Engine::new(&gpu, EngineOptions::default());
    for (kind, motion) in ALL.into_iter().filter(|m| m.1 != "luma") {
        let small = json!({"track": 2, "transition": kind, "transitionStyle": {"motion": motion},
            "transform": {"x": 0, "y": 0, "scale": 25, "rotation": 0}});
        let mut v = pair(&a, &b, small.clone());
        for (k, x) in [("track", &small["track"]), ("transform", &small["transform"])] {
            v["clips"][0][k] = x.clone();
        }
        v["media"].as_array_mut().unwrap().push(media("low", &below));
        v["clips"].as_array_mut().unwrap().push(
            json!({"id": "low", "mediaId": "low", "type": "video", "track": 1, "start": 0, "duration": 2, "in": 0}),
        );
        for f in [CUT - 7, CUT, CUT + 7] {
            let pic = draw(&mut e, &gpu, &project(&v), f);
            // (A zoom has it over everything but the corners; a pan along its way.)
            for (x, y) in [(4, 4), (310, 6), (12, 172), (300, 170)] {
                let got = pic.at(x, y);
                let want = [120.0, 40.0 + (x / 2) as f32, 40.0 + y as f32];
                let shines = motion == "leak" || (motion == "zoom" && f == CUT);
                assert!(shines || (0..3).all(|i| (got[i] - want[i]).abs() < 1.0), "{motion} {f}: {got:?} not {want:?}");
            }
        }
        let mut off = v.clone();
        off["clips"][0]["enabled"] = json!(false);
        let first = draw(&mut e, &gpu, &project(&off), CUT - HALF + 1).at(122, 70);
        assert!((first[0] - 120.0).abs() < 30.0, "{motion}: from what is below {first:?}");
        // The last frame before the end is nearly what comes after it.
        let (last, after) =
            (draw(&mut e, &gpu, &project(&v), CUT + HALF - 1), draw(&mut e, &gpu, &project(&v), CUT + HALF));
        let jump = last.px.iter().zip(&after.px).filter(|(a, b)| (a[0] - b[0]).abs() > 0.2).count();
        assert!(jump < (W * H / 16) as usize / 5, "{motion}: {jump} pixels jump at the end");
    }
}

/// A wipe whose picture is gone is played as a mix and says so; a multiplied clip keeps its mode in
/// a transition that would draw it by itself.
#[test]
fn what_cannot_be_drawn_is_a_mix_and_says_so() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("passages-gone");
    let (a, b) = (map(&dir, 30), map(&dir, 220));
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let mix = project(&pair(&a, &b, json!({"transition": "dissolve"})));
    let mut v = by_ramp(&dir, &a, &b, json!({}));
    v["media"][2]["offline"] = json!(true);
    let p = project(&v);
    assert!(apart(&draw(&mut e, &gpu, &p, CUT), &draw(&mut e, &gpu, &mix, CUT)) < 0.6);
    let plan = splice_engine::plan::plan_frame(&p, CUT, Strictness::Monitor).unwrap();
    assert!(plan.notices.iter().any(|n| format!("{:?}", n.kind).contains("picture this wipe goes by")));
    let modes = |style: Value| {
        let mut v =
            pair(&a, &b, json!({"transition": "dissolve", "transitionStyle": style, "effects": {"blend": "multiply"}}));
        v["clips"][0]["effects"] = json!({"blend": "multiply"});
        project(&v)
    };
    let (whip, plain) = (modes(json!({"motion": "whip"})), modes(Value::Null));
    assert_eq!(apart(&draw(&mut e, &gpu, &whip, CUT), &draw(&mut e, &gpu, &plain, CUT)), 0.0);
}

/// The picture a wipe goes by is footage like any other: with its file gone an export is refused by
/// its name, as when a clip's own is, and not made with a dissolve in its place.
#[test]
fn an_export_without_the_wipes_picture_is_refused() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("passages-picture-gone");
    let (a, b) = (map(&dir, 30), map(&dir, 220));
    let v = by_ramp(&dir, &a, &b, json!({}));
    let p = project(&v);
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let end = p.frame_rate.frame_ceil(p.timeline_end());
    let mut check = |p: &Project, range: (i64, i64)| splice_engine::export::check_footage(&mut e, p, range.0, range.1);
    check(&p, (0, end)).unwrap();
    std::fs::remove_file(dir.join("ramp.png")).unwrap();
    let said = check(&p, (0, end)).unwrap_err().to_string();
    assert!(said.contains("ramp"), "{said}");
    // Not where the wipe is not shown, nor for a transition that goes by none.
    check(&p, (0, 2)).unwrap();
    let mut plain = v.clone();
    plain["clips"][1]["transition"] = json!("dissolve");
    plain["clips"][1]["transitionStyle"] = Value::Null;
    check(&project(&plain), (0, end)).unwrap();
}
