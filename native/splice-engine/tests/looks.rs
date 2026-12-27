//! Flip, lens correction, the key on brightness, the mosaic of a whole clip, glow, vignette and
//! drop shadow, as the engine draws them, by numbers. What a correction hides stays hidden under
//! each of them.

mod common;

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use splice_engine::plan::Strictness;
use splice_engine::{Engine, EngineOptions};
use splice_model::Project;
use splice_render::Gpu;
use splice_render::looks::Lens;
use splice_testmedia as tm;

const W: u32 = 320;
const H: u32 = 180;

fn project(value: &Value) -> Project {
    splice_model::migrate::open_any(&value.to_string()).expect("project opens").project
}

fn with(mut a: Value, b: Value) -> Value {
    a.as_object_mut().unwrap().extend(b.as_object().unwrap().clone());
    a
}

/// `formula`: the red, green and blue at X, Y, in 8 bits.
fn plate(dir: &Path, name: &str, [r, g, b]: [&str; 3]) -> PathBuf {
    let path = dir.join(format!("{name}.mkv"));
    let graph = format!(
        "nullsrc=s={W}x{H}:r=24:d=2,format=gbrp,geq=r='{r}':g='{g}':b='{b}',setparams=color_primaries=bt709:color_trc=bt709"
    );
    tm::ffmpeg(&["-f", "lavfi", "-i", &graph, "-c:v", "ffv1", path.to_str().unwrap()]);
    path
}

/// Every pixel says where it is: its green rises to the right, its blue downwards.
fn map(dir: &Path) -> PathBuf {
    plate(dir, "map", ["120", "40+X/2", "40+Y"])
}

/// Grey, with "writing" in the middle (black and white squares of 4 pixels), and a white disc.
fn writing(dir: &Path) -> PathBuf {
    let f =
        "if(between(X,110,209)*between(Y,60,119),255*mod(floor(X/4)+floor(Y/4),2),if(lt(hypot(X-50,Y-90),20),255,110))";
    plate(dir, "writing", [f, f, f])
}

/// The writing in a corner, larger (squares of 8 pixels): a lens correction moves it far.
/// The second: nothing written there, and as much light (half of white is code 180).
fn cornered(dir: &Path) -> (PathBuf, PathBuf) {
    let of = |name, inside| {
        let f = format!("if(between(X,48,127)*between(Y,28,75),{inside},110)");
        plate(dir, name, [&f, &f, &f])
    };
    (of("cornered", "255*mod(floor(X/8)+floor((Y+4)/8),2)"), of("blank", "180"))
}

/// One grey all over.
fn flat(dir: &Path, grey: u8) -> PathBuf {
    let g = grey.to_string();
    plate(dir, &format!("flat{grey}"), [&g, &g, &g])
}

fn media(id: &str, path: &Path) -> Value {
    json!({"id": id, "name": id, "src": path, "type": "video", "duration": 2})
}

fn clip(more: Value) -> Value {
    with(json!({"id": "c", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 2, "in": 0}), more)
}

fn sequence(media: Value, clips: Value) -> Value {
    json!({"name": "s", "width": W, "height": H, "fps": 24, "media": media, "clips": clips})
}

fn single(path: &Path, more: Value) -> Project {
    project(&sequence(json!([media("m", path)]), json!([clip(more)])))
}

/// The clip on V2 over all of `below`.
fn over(below: &Path, path: &Path, more: Value) -> Project {
    let under = clip(json!({"id": "u", "mediaId": "u"}));
    let top = clip(with(json!({"track": 2}), more));
    project(&sequence(json!([media("m", path), media("u", below)]), json!([under, top])))
}

fn finish(f: Value) -> Value {
    json!({"finish": f})
}

struct Pic {
    w: u32,
    h: u32,
    px: Vec<[f32; 4]>,
}

impl Pic {
    fn at(&self, x: u32, y: u32) -> [f64; 3] {
        let p = self.px[(y * self.w + x) as usize];
        [p[0], p[1], p[2]].map(|v| f64::from(v) * 255.0)
    }
    fn bits(&self) -> Vec<[u32; 4]> {
        self.px.iter().map(|p| p.map(f32::to_bits)).collect()
    }
}

fn sized(e: &mut Engine, gpu: &Gpu, p: &Project, frame: i64, (w, h): (u32, u32), strict: Strictness) -> Pic {
    let (tex, ..) = e.render_frame(gpu, p, frame, w, h, strict).expect("renders");
    let (w, h, px) = splice_render::read_texture(gpu, &tex).expect("reads");
    Pic { w, h, px: px.as_chunks::<4>().0.to_vec() }
}

fn draw(e: &mut Engine, gpu: &Gpu, p: &Project) -> Pic {
    sized(e, gpu, p, 12, (W, H), Strictness::Monitor)
}

fn apart(a: &Pic, b: &Pic) -> f32 {
    assert_eq!((a.w, a.h), (b.w, b.h));
    a.px.iter().zip(&b.px).flat_map(|(a, b)| (0..4).map(move |c| (a[c] - b[c]).abs())).fold(0.0, f32::max) * 255.0
}

fn mean(a: &Pic, b: &Pic) -> f64 {
    let all = a.px.iter().zip(&b.px).flat_map(|(a, b)| (0..3).map(move |c| f64::from((a[c] - b[c]).abs())));
    all.sum::<f64>() / (3 * a.px.len()) as f64 * 255.0
}

/// How much writing can be read anywhere, whichever way it lies and however large: places where
/// the picture goes up and down again (or down and up), by the least of the two steps.
fn read(p: &Pic) -> f64 {
    let g = |x: u32, y: u32| f64::from(p.px[(y * p.w + x) as usize][1]);
    let mut all = 0.0;
    for step in [2, 4, 6] {
        for y in 0..p.h {
            for x in 0..p.w - 2 * step {
                let (a, b, c) = (g(x, y), g(x + step, y), g(x + 2 * step, y));
                if (b - a) * (b - c) > 0.0 {
                    all += (b - a).abs().min((b - c).abs());
                }
            }
        }
    }
    all / f64::from(p.w * p.h)
}

fn nested(flat: Value) -> Value {
    let nest = json!({"id": "n", "name": "n", "src": "", "type": "video", "duration": 2, "nestedProject": flat});
    sequence(json!([nest]), json!([with(clip(json!({})), json!({"mediaId": "n"}))]))
}

#[test]
fn a_flip_is_the_mirrored_picture_to_the_pixel_with_its_crop_and_masks() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("looks-flip");
    let path = map(&dir);
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let crop = json!({"effects": {"crop": {"left": 25, "top": 10, "right": 0, "bottom": 0, "feather": 0},
        "masks": [{"shape": "ellipse", "x": 60, "y": 40, "width": 50, "height": 60, "feather": 5, "rotation": 20}]}});
    for more in [json!({}), crop.clone(), with(crop, json!({"opacity": 60}))] {
        let plain = draw(&mut e, &gpu, &single(&path, more.clone()));
        for (across, up) in [(true, false), (false, true), (true, true)] {
            let flip = finish(json!({"flip": {"horizontal": across, "vertical": up}}));
            let got = draw(&mut e, &gpu, &single(&path, with(more.clone(), flip)));
            let px = (0..H).flat_map(|y| (0..W).map(move |x| (x, y)));
            let back = |(x, y): (u32, u32)| {
                let (x, y) = (if across { W - 1 - x } else { x }, if up { H - 1 - y } else { y });
                plain.px[(y * W + x) as usize]
            };
            let want = Pic { w: W, h: H, px: px.map(back).collect() };
            assert!(apart(&got, &want) < 0.6, "{more} {across} {up}: {}", apart(&got, &want));
            assert!(apart(&got, &plain) > 50.0);
        }
    }
    // Moved, turned and scaled as it was: about its own middle.
    let moved = json!({"transform": {"scale": 50, "x": 25}});
    let p = single(&path, with(moved.clone(), finish(json!({"flip": {"horizontal": true}}))));
    let (a, b) = (draw(&mut e, &gpu, &single(&path, moved)), draw(&mut e, &gpu, &p));
    let shown = |p: &Pic| (0..W).filter(|x| p.at(*x, H / 2)[0] > 60.0).collect::<Vec<_>>();
    assert!(!shown(&a).is_empty() && shown(&a) == shown(&b), "in the same place");
}

#[test]
fn nothing_is_nothing_to_the_bit() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("looks-zero");
    let path = writing(&dir);
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let every = json!({"lens": {"amount": 40}, "lumaKey": {"low": 30}, "mosaic": {"amount": 9}, "glow": {"amount": 90},
        "vignette": {"amount": -50}, "shadow": {"opacity": 70}});
    for base in [json!({}), json!({"color": {"exposure": 0.4}, "transform": {"scale": 70}, "opacity": 80})] {
        let plain = draw(&mut e, &gpu, &over(&flat(&dir, 200), &path, base.clone())).bits();
        for nothing in [
            json!({"flip": {"horizontal": false}, "lens": {"amount": 0}, "mosaic": {"amount": 0}}),
            json!({"lumaKey": {"low": 0, "high": 100, "softness": 50, "invert": true}}),
            json!({"glow": {"amount": 0, "size": 20, "threshold": 0}, "vignette": {"amount": 0, "size": 0}}),
            json!({"shadow": {"opacity": 0, "distance": 20, "blur": 5, "color": "#ff0000"}}),
            json!({"keyframes": {"finish.glow.amount": [{"time": 0, "value": 0}, {"time": 0.6, "value": 0}],
                "finish.vignette.amount": [{"time": 1, "value": 0}, {"time": 2, "value": 50}]}}),
        ] {
            let p = over(&flat(&dir, 200), &path, with(base.clone(), finish(nothing.clone())));
            assert!(draw(&mut e, &gpu, &p).bits() == plain, "{base} {nothing}");
        }
        let off = with(finish(every.clone()), json!({"effects": {"bypass": true}}));
        let p = over(&flat(&dir, 200), &path, with(base.clone(), off));
        assert!(draw(&mut e, &gpu, &p).bits() == plain, "{base}: bypassed");
    }
}

/// Every one of them, one at a time.
fn each() -> Vec<(&'static str, Value)> {
    vec![
        ("flip", json!({"flip": {"horizontal": true, "vertical": true}})),
        ("lens out", json!({"lens": {"amount": 100}})),
        ("lens in", json!({"lens": {"amount": -100}})),
        ("luma key", json!({"lumaKey": {"low": 30, "softness": 5}})),
        ("luma key, reversed", json!({"lumaKey": {"low": 30, "high": 90, "softness": 0, "invert": true}})),
        ("mosaic", json!({"mosaic": {"amount": 1}})),
        ("glow", json!({"glow": {"amount": 200, "size": 1, "threshold": 10}})),
        ("a glow of all", json!({"glow": {"amount": 200, "size": 0.1, "threshold": 0}})),
        ("vignette", json!({"vignette": {"amount": -100, "size": 40, "softness": 10}})),
        ("lighter vignette", json!({"vignette": {"amount": 60, "size": 0, "softness": 100}})),
        ("shadow", json!({"lumaKey": {"low": 30}, "shadow": {"opacity": 100, "distance": 12, "blur": 0}})),
        (
            "all",
            json!({"flip": {"vertical": true}, "lens": {"amount": 60}, "glow": {"amount": 100, "threshold": 0},
            "vignette": {"amount": -50}, "shadow": {"opacity": 80}, "sharpen": {"amount": 300, "threshold": 0}}),
        ),
    ]
}

/// The writing under a correction's window, however it is hidden, cannot be read with any of them,
/// at any size, in a nest, with the grade bypassed or half a transition through.
#[test]
fn what_is_hidden_stays_hidden_under_every_one_of_them() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("looks-hidden");
    let ((path, blank), below) = (cornered(&dir), flat(&dir, 60));
    let mut e = Engine::new(&gpu, EngineOptions::default());
    // Two pixels larger than the writing all round.
    let (x, y) = (100.0 * 88.0 / 320.0, 100.0 * 52.0 / 180.0);
    let window = json!({"shape": "rectangle", "x": x, "y": y, "width": 100.0 * 84.0 / 320.0,
        "height": 100.0 * 52.0 / 180.0, "feather": 0});
    let wide = ("a wide glow", json!({"glow": {"amount": 200, "size": 3, "threshold": 0}}));
    for (what, f) in each().into_iter().chain([wide]) {
        let open = read(&draw(&mut e, &gpu, &over(&below, &path, finish(f.clone()))));
        assert!(open > 0.005, "{what}: the writing itself: {open}");
        for by in [json!({"mosaic": 25}), json!({"blur": 12})] {
            for bypass in [false, true] {
                let color = json!({"grade": {"bypass": bypass},
                    "secondaries": [{"id": 1, "window": window, "correction": by}]});
                let more = with(finish(f.clone()), json!({"color": color}));
                let (p, bare) = (over(&below, &path, more.clone()), over(&below, &blank, more));
                for (w, h) in [(W, H), (W / 2, H / 2), (W / 4, H / 4), (2 * W, 2 * H)] {
                    let mut at = |p| read(&sized(&mut e, &gpu, p, 12, (w, h), Strictness::Monitor));
                    // (More than where nothing is written: a vignette and a square have edges.)
                    let left = at(&p) - at(&bare);
                    assert!(left < 0.0011, "{what}, {by}, bypassed {bypass}, {w}x{h}: {left} of {open}");
                }
            }
        }
        // As a nest's own, and on the nest.
        let hidden = json!({"color": {"secondaries": [{"id": 1, "window": window, "correction": {"mosaic": 25}}]}});
        let mut left = |path: &Path, on: bool| {
            let own = if on { json!({}) } else { finish(f.clone()) };
            let mut p = nested(sequence(json!([media("m", path)]), json!([clip(with(own, hidden.clone()))])));
            if on {
                p["clips"][0]["finish"] = f.clone();
            }
            read(&draw(&mut e, &gpu, &project(&p)))
        };
        for on in [false, true] {
            let left = left(&path, on) - left(&blank, on);
            assert!(left < 0.0011, "{what}, a nest's own {}: {left} of {open}", !on);
        }
    }
}

/// The monitor, the export and its file, a nest, a multicam clip and another size show one picture.
#[test]
fn every_place_draws_the_same() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("looks-places");
    let path = map(&dir);
    let mut e = Engine::new(&gpu, EngineOptions::default());
    for (what, f) in each() {
        let one = finish(f.clone());
        let plain = sequence(json!([media("m", &path)]), json!([clip(one.clone())]));
        let p = project(&plain);
        let want = draw(&mut e, &gpu, &p);
        let export = sized(&mut e, &gpu, &p, 12, (W, H), Strictness::Export);
        assert_eq!(apart(&export, &want), 0.0, "{what}: the export");
        let nest = draw(&mut e, &gpu, &project(&nested(plain)));
        // (A nest's picture ends a little over white, whatever is brighter inside.)
        let white = |p: &Pic| Pic { w: p.w, h: p.h, px: p.px.iter().map(|p| p.map(|v| v.min(1.0))).collect() };
        let d = apart(&white(&nest), &white(&want));
        assert!(d < 1.5, "{what}: a nest: {d}");
        let mc = json!({"id": "mc", "name": "mc", "src": "", "type": "video", "duration": 2,
            "multicam": {"angles": [{"mediaId": "m"}, {"mediaId": "m"}], "audioMode": "camera1"}});
        let angle = with(clip(one.clone()), json!({"mediaId": "mc", "multicamAngle": 1}));
        let mc = project(&sequence(json!([media("m", &path), mc]), json!([angle])));
        assert!(apart(&draw(&mut e, &gpu, &mc), &want) < 1.5, "{what}: a multicam clip");
        // Half as large and twice as large: each pixel the mean of its four.
        let twice = sized(&mut e, &gpu, &p, 12, (2 * W, 2 * H), Strictness::Monitor);
        let four = |w: u32, p: &Pic, x: u32, y: u32| {
            let at = |dx, dy| p.px[((2 * y + dy) * w * 2 + 2 * x + dx) as usize];
            let all = [at(0, 0), at(1, 0), at(0, 1), at(1, 1)];
            std::array::from_fn(|c| all.iter().map(|p| p[c]).sum::<f32>() / 4.0)
        };
        let small = |w: u32, h: u32, p: &Pic| Pic {
            w,
            h,
            px: (0..h).flat_map(|y| (0..w).map(move |x| (x, y))).map(|(x, y)| four(w, p, x, y)).collect(),
        };
        let d = mean(&small(W, H, &twice), &want);
        assert!(d < 1.0, "{what}: twice as large: {d}");
        let half = sized(&mut e, &gpu, &p, 12, (W / 2, H / 2), Strictness::Monitor);
        let d = mean(&half, &small(W / 2, H / 2, &want));
        assert!(d < 1.6, "{what}: half as large: {d}");
    }
    // The same picture in twice as many pixels, as a proxy's original is of the proxy.
    let large = dir.join("large.mkv");
    let graph = format!(
        "nullsrc=s={}x{}:r=24:d=2,format=gbrp,geq=r=120:g='40+X/4':b='40+Y/2',setparams=color_primaries=bt709:color_trc=bt709",
        2 * W,
        2 * H
    );
    tm::ffmpeg(&["-f", "lavfi", "-i", &graph, "-c:v", "ffv1", large.to_str().unwrap()]);
    for (what, f) in each() {
        let one = |e: &mut Engine, path: &Path| draw(e, &gpu, &single(path, finish(f.clone())));
        let (a, b) = (one(&mut e, &path), one(&mut e, &large));
        assert!(mean(&a, &b) < 1.2, "{what}: from another size: {}", mean(&a, &b));
    }
    let all = finish(each().pop().unwrap().1);
    let p = single(&path, all);
    let out = dir.join("out.mkv");
    let codec = splice_media::encode::VideoCodec::parse("ffv1_444").unwrap();
    splice_engine::export::export(&mut e, &gpu, &p, &out, splice_engine::ExportOptions::picture(codec)).unwrap();
    let (file, want) = (draw(&mut e, &gpu, &single(&out, json!({}))), draw(&mut e, &gpu, &p));
    assert!(mean(&file, &want) < 1.5, "the file: {}", mean(&file, &want));
}

/// On an adjustment clip: a mosaic, a glow and a vignette of the picture under it, as on the clip.
/// What an adjustment clip has no picture for does nothing.
#[test]
fn an_adjustment_clip_does_them_to_what_is_under_it() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("looks-adjust");
    let path = writing(&dir);
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let adj = json!({"id": "adj", "name": "adj", "src": "", "type": "video", "duration": 10, "adjustment": true});
    let mut on = |f: Value| {
        let top = with(clip(finish(f)), json!({"id": "a", "mediaId": "adj", "track": 2}));
        draw(&mut e, &gpu, &project(&sequence(json!([media("m", &path), adj]), json!([clip(json!({})), top]))))
    };
    let plain = on(json!({}));
    let mut own = Engine::new(&gpu, EngineOptions::default());
    for f in [
        json!({"mosaic": {"amount": 8}}),
        json!({"glow": {"amount": 150, "size": 4, "threshold": 50}}),
        json!({"vignette": {"amount": -80, "size": 60, "roundness": -50}}),
    ] {
        let want = draw(&mut own, &gpu, &single(&path, finish(f.clone())));
        let got = on(f.clone());
        assert!(apart(&got, &want) < 1.5, "{f}: {}", apart(&got, &want));
        assert!(apart(&got, &plain) > 20.0, "{f} does something");
    }
    let none = json!({"flip": {"horizontal": true}, "lens": {"amount": 80}, "lumaKey": {"low": 50}, "shadow": {"opacity": 90}});
    assert!(on(none).bits() == plain.bits());
}

#[test]
fn a_lens_correction_reads_where_it_says_and_brings_no_edge_into_view() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("looks-lens");
    let (path, below) = (map(&dir), flat(&dir, 255));
    let mut e = Engine::new(&gpu, EngineOptions::default());
    for amount in [-100.0, -30.0, 25.0, 100.0] {
        let got = draw(&mut e, &gpu, &over(&below, &path, finish(json!({"lens": {"amount": amount}}))));
        let lens = Lens { amount: amount / 100.0 };
        for (x, y) in [(0, 0), (319, 0), (0, 179), (319, 179), (160, 90), (40, 100), (250, 20), (3, 90), (160, 176)] {
            let (u, v) = lens.source((f64::from(x) + 0.5) / 320.0, (f64::from(y) + 0.5) / 180.0, 320.0 / 180.0);
            let want = [120.0, 40.0 + (u * 320.0 - 0.5) / 2.0, 40.0 + v * 180.0 - 0.5];
            let p = got.at(x, y);
            let off = (0..3).map(|i| (p[i] - want[i]).abs()).fold(0.0, f64::max);
            assert!(off < 1.6, "{amount} at {x},{y}: {p:?}, not {want:?}");
        }
        assert!((0..W).all(|x| got.at(x, 0)[0] < 130.0 && got.at(x, H - 1)[0] < 130.0), "an edge of what is below");
    }
}

#[test]
fn a_vignette_leaves_the_middle_alone_and_shades_the_corners() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("looks-vignette");
    let path = flat(&dir, 128);
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let mut at = |v: Value| draw(&mut e, &gpu, &single(&path, finish(json!({"vignette": v}))));
    let dark = at(json!({"amount": -100, "size": 60, "softness": 40}));
    // Up to 40 % of the way out nothing, from 80 % on black, and half between.
    assert!((dark.at(160, 90)[1] - 128.0).abs() < 0.6 && dark.at(1, 1)[1] < 0.6, "{:?}", dark.at(1, 1));
    // Along the middle row the distance is |x| / √2 of the oval's: 60 % is 0.849 of the way to the side.
    let half = dark.at((160.0 + 160.0 * 0.6 * 2f64.sqrt()) as u32, 90)[1];
    assert!((half - 64.0).abs() < 3.0, "{half}");
    let less = at(json!({"amount": -50, "size": 60, "softness": 40}));
    assert!((less.at(1, 1)[1] - 64.0).abs() < 1.0, "{:?}", less.at(1, 1));
    let light = at(json!({"amount": 100, "size": 60, "softness": 40}));
    assert!((light.at(1, 1)[1] - 255.0).abs() < 1.0 && (light.at(160, 90)[1] - 128.0).abs() < 0.6);
    // Every way the same: the picture is its own mirror.
    for (x, y) in [(10, 10), (100, 5), (3, 60)] {
        let of = [(x, y), (W - 1 - x, y), (x, H - 1 - y), (W - 1 - x, H - 1 - y)].map(|(x, y)| dark.at(x, y)[1]);
        assert!(of.iter().all(|v| (v - of[0]).abs() < 0.1), "{of:?}");
    }
    // A circle is as far down as across; nearly a rectangle has the middle of a side as dark as near a corner.
    let round = at(json!({"amount": -100, "size": 40, "softness": 40, "roundness": 100}));
    let (across, down) = (round.at(160 + 70, 90)[1], round.at(160, 90 + 70)[1]);
    assert!((across - down).abs() < 1.5 && (10.0..120.0).contains(&across), "{across} {down}");
    let square = at(json!({"amount": -100, "size": 90, "softness": 20, "roundness": -100}));
    assert!((square.at(315, 90)[1] - square.at(315, 40)[1]).abs() < 8.0 && square.at(315, 90)[1] < 90.0);
}

/// A white square on black shines round itself: in linear light, twice as much for twice the
/// amount, as far at every size; what is under the threshold does not.
#[test]
fn a_glow_is_the_light_of_what_is_bright() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("looks-glow");
    let f = "if(between(X,140,179)*between(Y,70,109),255,if(lt(X,60),90,0))";
    let path = plate(&dir, "lamp", [f, f, f]);
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let mut at =
        |v: Value, size| sized(&mut e, &gpu, &single(&path, finish(json!({"glow": v}))), 12, size, Strictness::Monitor);
    let light = |v: f64| {
        // (BT.709's own curve.)
        let v = v / 255.0;
        if v < 0.081 { v / 4.5 } else { ((v + 0.099) / 1.099).powf(1.0 / 0.45) }
    };
    let glow = |amount: f64| json!({"amount": amount, "size": 5, "threshold": 60});
    let (one, two) = (at(glow(50.0), (W, H)), at(glow(100.0), (W, H)));
    let ring = [(184, 90), (190, 90), (200, 90), (160, 115)];
    for (x, y) in ring {
        let (a, b) = (light(one.at(x, y)[1]), light(two.at(x, y)[1]));
        assert!(a > 0.001 && (b / a - 2.0).abs() < 0.03, "{x},{y}: {a} {b}");
    }
    let steps = [184, 190, 200, 212].map(|x| one.at(x, 90)[1]);
    assert!(steps.is_sorted_by(|a, b| a > b), "{steps:?}");
    // The grey at the left is under the threshold: neither it nor what is beside it shines.
    assert!((one.at(20, 90)[1] - 90.0).abs() < 0.6 && one.at(70, 90)[1] < 0.6, "{:?}", one.at(70, 90));
    let none = at(json!({"amount": 100, "size": 5, "threshold": 100}), (W, H));
    assert!(none.at(184, 90)[1] < 0.6, "nothing is over 100 %");
    // As far at half the size and twice it.
    for by in [0.5, 2.0] {
        let other = at(glow(100.0), ((320.0 * by) as u32, (180.0 * by) as u32));
        for (x, y) in ring {
            let v = other.at((f64::from(x) * by) as u32, (f64::from(y) * by) as u32)[1];
            assert!((v - two.at(x, y)[1]).abs() < 14.0, "{by} at {x},{y}: {v} for {}", two.at(x, y)[1]);
        }
    }
    // A large one is made small: no steps in it.
    let wide = at(json!({"amount": 200, "size": 25, "threshold": 60}), (W * 2, H * 2));
    let row: Vec<f64> = (380..630).map(|x| wide.at(x, 180)[1]).collect();
    let jump = row.windows(2).map(|w| (w[0] - w[1]).abs()).fold(0.0, f64::max);
    assert!(jump < 2.0 && row[0] > row[240] + 3.0, "{jump}");
}

#[test]
fn a_shadow_is_where_its_angle_says_in_its_colour_under_the_clip() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("looks-shadow");
    let (path, below) = (flat(&dir, 90), flat(&dir, 220));
    let mut e = Engine::new(&gpu, EngineOptions::default());
    // The clip is x 80..240, y 45..135; its shadow a tenth of the height (18 pixels) off.
    let mut with_ = |s: Value, more: Value, size| {
        let p =
            over(&below, &path, with(with(json!({"transform": {"scale": 50}}), more), finish(json!({"shadow": s}))));
        sized(&mut e, &gpu, &p, 12, size, Strictness::Monitor)
    };
    let s = |angle: f64| json!({"opacity": 50, "distance": 10, "angle": angle, "blur": 0, "color": "#ff0000"});
    let half = |c: f64| (c + 220.0) / 2.0;
    for (angle, inside, outside) in [
        (90.0, (250, 90), (70, 90)),
        (180.0, (160, 145), (160, 35)),
        (270.0, (70, 90), (250, 90)),
        (0.0, (160, 35), (160, 145)),
    ] {
        let p = with_(s(angle), json!({}), (W, H));
        let (i, o, c) = (p.at(inside.0, inside.1), p.at(outside.0, outside.1), p.at(160, 90));
        assert!((o[0] - 220.0).abs() < 1.0 && (o[1] - 220.0).abs() < 1.0, "{angle}: {o:?}");
        assert!((c[1] - 90.0).abs() < 1.0, "{angle}: over the clip: {c:?}");
        assert!((i[0] - half(255.0)).abs() < 25.0 && i[1] < 170.0 && i[0] - i[1] > 60.0, "{angle}: {i:?}");
    }
    // Its edge is 18 pixels off, at every size.
    for by in [1.0, 0.5, 2.0] {
        let p = with_(s(90.0), json!({}), ((320.0 * by) as u32, (180.0 * by) as u32));
        let red = |x: f64| {
            let v = p.at((x * by) as u32, (90.0 * by) as u32);
            v[0] - v[1] > 40.0
        };
        assert!(red(255.0) && !red(261.0) && !red(238.0), "{by}");
    }
    // Soft: half as dark at the edge.
    let soft = with_(json!({"opacity": 100, "distance": 0, "blur": 5}), json!({}), (W, H));
    let hard = with_(json!({"opacity": 100, "distance": 0, "blur": 0}), json!({}), (W, H));
    let row = [241, 246, 252, 262].map(|x| soft.at(x, 90)[1]);
    assert!(row.is_sorted_by(|a, b| a < b) && row[0] < 170.0 && row[3] > 190.0, "{row:?}");
    assert!((hard.at(243, 90)[1] - 220.0).abs() < 1.0);
    // The clip and its shadow are one picture: at half opacity nothing of the shadow shows through it.
    let faint = with_(json!({"opacity": 100, "distance": 5, "angle": 90, "blur": 0}), json!({"opacity": 50}), (W, H));
    let bare = with_(json!({"opacity": 0}), json!({"opacity": 50}), (W, H));
    assert!((faint.at(160, 90)[1] - bare.at(160, 90)[1]).abs() < 1.0, "{:?}", faint.at(160, 90));
    assert!(faint.at(244, 90)[1] < 180.0);
    // One that fills the frame hides its shadow.
    let full = with_(s(135.0), json!({"transform": {"scale": 100}}), (W, H));
    let none = with_(json!({"opacity": 0}), json!({"transform": {"scale": 100}}), (W, H));
    assert!(apart(&full, &none) < 0.01, "{}", apart(&full, &none));
}

/// The monitor's view of a clip's matte is the matte alone: no shadow beside it.
#[test]
fn the_matte_view_has_no_shadow() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("looks-shadow-matte");
    let (path, below) = (flat(&dir, 90), flat(&dir, 220));
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let shadow =
        finish(json!({"shadow": {"opacity": 100, "distance": 10, "angle": 90, "blur": 0, "color": "#00ff00"}}));
    let p = over(&below, &path, with(json!({"transform": {"scale": 50}}), shadow));
    assert!(draw(&mut e, &gpu, &p).at(249, 90)[1] > 254.0, "there is one");
    e.set_matte_view(Some("c".into()));
    let pic = draw(&mut e, &gpu, &p);
    let (beside, away) = (pic.at(249, 90), pic.at(20, 20));
    assert!((0..3).all(|i| (beside[i] - away[i]).abs() < 1.0), "{beside:?} {away:?}");
    assert!(pic.at(160, 90)[0] > 254.0, "the matte");
}

#[test]
fn a_luma_key_keeps_the_brightness_it_says() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("looks-luma");
    // A ramp from black to white; below it green.
    let ramp = plate(&dir, "ramp", ["255*X/319", "255*X/319", "255*X/319"]);
    let below = plate(&dir, "green", ["0", "200", "0"]);
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let mut shows = |k: Value| {
        let p = draw(&mut e, &gpu, &over(&below, &ramp, finish(json!({"lumaKey": k}))));
        // How much green there is at each tenth.
        (0..10).map(|i| p.at(16 + 32 * i, 90)).map(|v| if v[1] - v[0] > 12.0 { '.' } else { '#' }).collect::<String>()
    };
    assert_eq!(shows(json!({"low": 30, "softness": 0})), "...#######");
    assert_eq!(shows(json!({"high": 60, "softness": 0})), "######....");
    assert_eq!(shows(json!({"low": 30, "high": 60, "softness": 0})), "...###....");
    assert_eq!(shows(json!({"low": 30, "high": 60, "softness": 0, "invert": true})), "###...####");
    assert_eq!(shows(json!({"low": 0, "high": 100, "softness": 100})), "##########");
}

#[test]
fn keyframes_move_each_of_them() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("looks-keys");
    let (path, below) = (writing(&dir), flat(&dir, 200));
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let base = json!({"lens": {"amount": 40}, "lumaKey": {"low": 20, "softness": 20}, "mosaic": {"amount": 4},
        "glow": {"amount": 90, "threshold": 30}, "vignette": {"amount": -60}, "shadow": {"opacity": 70}});
    for (field, low, high, neutral) in splice_model::finish::FIELDS {
        let Some(part) = field.split('.').next().filter(|p| base.get(*p).is_some()) else { continue };
        let keys = json!({format!("finish.{field}"): [{"time": 0, "value": low, "interp": "linear"}, {"time": 1, "value": high}]});
        let mut f = json!({part: base[part], "keyframes": keys});
        let p = over(&below, &path, with(json!({"transform": {"scale": 60}}), finish(f.clone())));
        let at = |e: &mut Engine, frame| sized(e, &gpu, &p, frame, (W, H), Strictness::Monitor);
        let (start, middle) = (at(&mut e, 0), at(&mut e, 12));
        assert!(apart(&start, &middle) > 2.0, "{field}");
        // Half way it is what the value half way draws.
        f.as_object_mut().unwrap().remove("keyframes");
        let name = field.split('.').next_back().unwrap();
        f[part][name] = json!((low + high) / 2.0);
        let still = over(&below, &path, with(json!({"transform": {"scale": 60}}), finish(f)));
        let d = apart(&draw(&mut e, &gpu, &still), &middle);
        assert!(d < 0.01, "{field} (neutral {neutral}): {d}");
    }
}

/// A picture of one colour stays of one colour, to its last pixel: nothing comes in from beyond the
/// picture's edge or a crop's, and nothing of what is transparent.
#[test]
fn an_edge_leaves_no_seam_and_what_is_transparent_does_not_come_in() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("looks-edges");
    let (path, below) = (flat(&dir, 150), flat(&dir, 40));
    // Transparent (and black there) but for a square.
    let square = dir.join("square.mov");
    let graph = format!(
        "nullsrc=s={W}x{H}:r=24:d=2,format=rgba,geq=r='150*between(X,100,219)':g='150*between(X,100,219)':b='150*between(X,100,219)':a='255*between(X,100,219)*between(Y,50,129)',setparams=color_primaries=bt709:color_trc=bt709"
    );
    tm::ffmpeg(&["-f", "lavfi", "-i", &graph, "-c:v", "qtrle", square.to_str().unwrap()]);
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let crop = json!({"effects": {"crop": {"left": 25, "top": 0, "right": 0, "bottom": 30, "feather": 0}}});
    for f in [
        json!({"glow": {"amount": 60, "size": 6, "threshold": 10}}),
        json!({"glow": {"amount": 60, "size": 0.3, "threshold": 10}}),
        json!({"mosaic": {"amount": 11}}),
        json!({"mosaic": {"amount": 7}, "blur": {"amount": 3}, "glow": {"amount": 30, "threshold": 0}}),
    ] {
        let middle = draw(&mut e, &gpu, &over(&below, &path, finish(f.clone()))).at(160, 90)[1];
        for (what, file, more, [x0, x1, y0, y1]) in [
            ("the frame", &path, json!({}), [0, W, 0, H]),
            ("a crop", &path, crop.clone(), [80, W, 0, 126]),
            // (Over its own grey: any black of the transparent part is seen as such.)
            ("an alpha", &square, json!({}), [0, W, 0, H]),
        ] {
            for by in [1, 2] {
                let under = if file == &square { &path } else { &below };
                let p = over(under, file, with(more.clone(), finish(f.clone())));
                let pic = sized(&mut e, &gpu, &p, 12, (W * by, H * by), Strictness::Monitor);
                let inside = (y0 * by..y1 * by).flat_map(|y| (x0 * by..x1 * by).map(move |x| (x, y)));
                // (What is transparent does not shine: a cut-out's glow is less at its edge, and never
                // darker than the cut-out itself.)
                let least = if what == "an alpha" { 150.0 } else { middle };
                for (x, y) in inside {
                    let v = pic.at(x, y)[1];
                    assert!(
                        (least - 2.0..middle + 2.0).contains(&v),
                        "{f}, {what}, {by}: {v}, not {middle} at {x},{y}"
                    );
                }
            }
        }
    }
}

/// A mosaic over all of a clip covers its thumbnails too, and a picture from before it is not kept
/// on the monitor.
#[test]
fn a_mosaic_of_the_whole_clip_counts_as_hiding() {
    use splice_engine::secondary::{hides, hides_more};
    let of = |f: Value| single(Path::new("/none.mov"), f);
    let (plain, small, large) =
        (of(json!({})), of(finish(json!({"mosaic": {"amount": 4}}))), of(finish(json!({"mosaic": {"amount": 9}}))));
    let at = splice_model::Time::ZERO;
    assert!(!hides(&plain.clips[0]) && hides(&small.clips[0]));
    assert!(hides_more(&plain, &small, at) && hides_more(&small, &large, at));
    assert!(!hides_more(&large, &small, at) && !hides_more(&small, &small, at) && !hides_more(&small, &plain, at));
    let keyed = |v: f64| {
        let keys = json!({"finish.mosaic.amount": [{"time": 0, "value": 0}, {"time": 1, "value": v}]});
        of(finish(json!({"mosaic": {"amount": 5}, "keyframes": keys})))
    };
    assert!(hides(&keyed(3.0).clips[0]) && !hides(&keyed(0.0).clips[0]));
    let off = of(with(finish(json!({"mosaic": {"amount": 4}})), json!({"effects": {"bypass": true}})));
    assert!(!hides(&off.clips[0]));
    let nest = |p: &Value| project(&nested(p.clone()));
    let raw = |f: Value| sequence(json!([media("m", Path::new("/none.mov"))]), json!([clip(f)]));
    let (was, is) = (nest(&raw(json!({}))), nest(&raw(finish(json!({"mosaic": {"amount": 4}})))));
    assert!(hides_more(&was, &is, at));
}
