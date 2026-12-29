//! Masks and windows that read what was worked out of the picture ([`splice_engine::maps`]), with
//! maps made by hand: an orange disc that moves before a blue background is the subject, and nearer
//! than what is behind it. What is drawn is judged by what is seen, so it does not matter which
//! frame of the file a clip shows, or where.

mod common;

use std::path::PathBuf;
use std::sync::Arc;

use serde_json::{Value, json};
use splice_engine::maps::{
    self, About, Content, Data, Frames, Kind, Making, Map, Maps, Shows, Span, State, depth_value,
};
use splice_engine::stabilize::{self, FileIdentity, Motion, Store};
use splice_engine::track::Go;
use splice_engine::{Engine, EngineOptions, ExportOptions, NoticeKind, Strictness};
use splice_model::Project;
use splice_render::Gpu;
use splice_testmedia::{self as tm, Moving, moving};

const W: usize = 320;
const H: usize = 180;
const FRAMES: usize = 48;
const RADIUS: f64 = 34.0;
const SHAKE: &str = "0123456789abcdef0123456789abcdef";

/// How a hand shakes the camera, pixels.
fn hand(t: f64) -> [f64; 2] {
    [5.0 * (t * 1.9).sin(), 4.0 * (t * 2.7 + 1.0).sin()]
}

fn thing(t: f64) -> [f64; 4] {
    [80.0 + 3.2 * t + hand(t)[0], 90.0 + hand(t)[1], 1.0, 0.0]
}

/// The film and the maps of it.
struct Film {
    dir: PathBuf,
    path: PathBuf,
    maps: Arc<Maps>,
    subject: String,
    depth: String,
}

/// The map of frame `n`, at half the picture's size: how much of each sample is the disc; or its
/// depth: 20 percent, before a floor that goes from 60 on the left to 100 on the right.
fn map(kind: Kind, n: usize) -> Map {
    let (w, h) = (W / 2, H / 2);
    let at = thing(n as f64);
    let part = |i: usize| {
        let (x, y) = ((i % w) as f64 * 2.0 + 0.5, (i / w) as f64 * 2.0 + 0.5);
        ((RADIUS - (x - at[0]).hypot(y - at[1])) / 2.0 + 0.5).clamp(0.0, 1.0)
    };
    let data = match kind {
        Kind::Subject => Data::Subject((0..w * h).map(|i| (part(i) * 255.0).round() as u8).collect()),
        Kind::Depth => {
            let of = |i: usize| if part(i) >= 0.5 { 20.0 } else { 60.0 + 40.0 * (i % w) as f32 / w as f32 };
            Data::Depth((0..w * h).map(|i| depth_value(of(i))).collect())
        }
    };
    Map { width: w as u32, height: h as u32, data }
}

/// When frame `n` is shown.
fn span(n: usize) -> Span {
    let at = |n: usize| (n as f64 / 24.0 * 1e6).round() as i64;
    Span { from: if n == 0 { i64::MIN } else { at(n) }, to: if n + 1 == FRAMES { i64::MAX } else { at(n + 1) } }
}

impl Film {
    fn new(name: &str) -> Film {
        let dir = tm::scratch(name);
        let path = dir.join("clip.mov");
        let scene = Moving {
            width: W,
            height: H,
            radius: RADIUS,
            frames: FRAMES,
            thing: &thing,
            world: &hand,
            contrast: 0.6,
            ..Default::default()
        };
        moving(&path, &scene, &["-c:v", "png", "-pix_fmt", "rgb24"]);
        let mut f = Film { maps: Maps::new(dir.join("maps")), dir, path, subject: String::new(), depth: String::new() };
        f.subject = f.make(Kind::Subject, 0..FRAMES);
        f.depth = f.make(Kind::Depth, 0..FRAMES);
        f
    }

    fn about(&self, kind: Kind) -> About {
        About::new(kind, "by hand", 1, "", &Content::of(&self.path).unwrap())
    }

    /// Puts frames of a map there.
    fn make(&self, kind: Kind, frames: std::ops::Range<usize>) -> String {
        let mut w = self.maps.write(&self.about(kind)).unwrap();
        frames.for_each(|n| w.put(n as u64, span(n), &map(kind, n)).unwrap());
        w.id().into()
    }

    fn mask(&self, kind: Kind) -> Value {
        match kind {
            Kind::Subject => json!({"shape": "subject", "map": {"id": self.subject, "source": [0, 2]},
                "clicks": [{"time": 0, "x": 25, "y": 50, "keep": true, "object": 0}]}),
            Kind::Depth => {
                json!({"shape": "depth", "map": {"id": self.depth, "source": [0, 2]}, "near": 0, "far": 40})
            }
        }
    }

    fn clip(&self, more: Value) -> Value {
        with(json!({"id": "c", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 2, "in": 0}), more)
    }

    fn project(&self, clip: Value) -> Project {
        self.open(json!([self.clip(clip)]))
    }

    fn media(&self) -> Value {
        json!({"id": "m", "name": "clip.mov", "src": self.path, "path": self.path, "type": "video", "duration": 2})
    }

    fn open(&self, clips: Value) -> Project {
        open(json!({"name": "s", "width": W, "height": H, "fps": 24, "media": [self.media()], "clips": clips}))
    }

    fn engine(&self, gpu: &Gpu) -> Engine {
        self.engine_with(gpu, Some(self.maps.clone()))
    }

    fn engine_with(&self, gpu: &Gpu, maps: Option<Arc<Maps>>) -> Engine {
        let options = EngineOptions { maps, stabilize_store: Some(self.dir.join("shake")), ..Default::default() };
        Engine::new(gpu, options)
    }
}

impl Drop for Film {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn open(value: Value) -> Project {
    splice_model::migrate::open_any(&value.to_string()).expect("the project opens").project
}

fn with(mut a: Value, b: Value) -> Value {
    a.as_object_mut().unwrap().extend(b.as_object().unwrap().clone());
    a
}

fn masks(list: Value) -> Value {
    json!({"effects": {"masks": list}})
}

fn window(w: Value, correction: Value) -> Value {
    json!({"color": {"secondaries": [{"id": 4, "window": w, "correction": correction}]}})
}

type Px = Vec<[f32; 3]>;

fn draw_as(e: &mut Engine, gpu: &Gpu, p: &Project, frame: i64, strict: Strictness) -> Result<Px, String> {
    let (tex, ..) = e.render_frame(gpu, p, frame, p.width, p.height, strict).map_err(|e| e.to_string())?;
    let px = splice_render::read_texture(gpu, &tex).expect("reads").2;
    Ok(px.chunks(4).map(|c| [c[0], c[1], c[2]]).collect())
}

/// What the monitor shows, which must be what the export writes.
fn draw(e: &mut Engine, gpu: &Gpu, p: &Project, frame: i64) -> Px {
    let shown = draw_as(e, gpu, p, frame, Strictness::Monitor).expect("the monitor draws");
    let written = draw_as(e, gpu, p, frame, Strictness::Export).expect("the export draws");
    assert!(shown == written, "frame {frame}: the export is not what the monitor shows");
    shown
}

fn orange(p: &[f32; 3]) -> bool {
    p[0] > p[2] * 1.3 && p[0] > 0.05
}

fn blue(p: &[f32; 3]) -> bool {
    p[2] > p[0] * 1.3 && p[2] > 0.05
}

fn many(px: &Px, is: impl Fn(&[f32; 3]) -> bool) -> usize {
    px.iter().filter(|p| is(p)).count()
}

/// Pixels well inside what `is` says (a map has half the picture's size: its edge is that soft).
fn inner(px: &Px, is: impl Fn(&[f32; 3]) -> bool) -> Vec<usize> {
    let far = |i: usize| {
        let (x, y) = ((i % W) as i64, (i / W) as i64);
        (-6..=6).all(|dy: i64| {
            (-6..=6).all(|dx: i64| {
                let (x, y) = (x + dx, y + dy);
                x < 0 || y < 0 || x >= W as i64 || y >= H as i64 || is(&px[y as usize * W + x as usize])
            })
        })
    };
    (0..px.len()).filter(|i| far(*i)).collect()
}

fn same(a: &[f32; 3], b: &[f32; 3], by: f32) -> bool {
    (0..3).all(|c| (a[c] - b[c]).abs() <= by)
}

const BY: f32 = 1.5 / 1023.0;

/// Whether what a mask or window of `mask` does at a frame is on the disc and only there.
fn on_the_disc(what: &str, e: &mut Engine, gpu: &Gpu, of: &dyn Fn(Value) -> Project, mask: &Value, frame: i64) {
    let bare = draw(e, gpu, &of(json!({})), frame);
    let (disc, behind) = (inner(&bare, orange), inner(&bare, |p| !orange(p)));
    assert!(disc.len() > 500 && behind.len() > 2000, "{what}, frame {frame}: {} and {}", disc.len(), behind.len());
    let turned = with(mask.clone(), json!({"invert": true}));
    let at = format!("{what}, frame {frame}");

    let cut = draw(e, gpu, &of(masks(json!([mask]))), frame);
    assert!(disc.iter().all(|i| same(&cut[*i], &bare[*i], BY)), "{at}: the disc is cut out whole");
    assert!(behind.iter().all(|i| same(&cut[*i], &[0.0; 3], BY)), "{at}: nothing else is");
    let hole = draw(e, gpu, &of(masks(json!([turned]))), frame);
    assert!(disc.iter().all(|i| same(&hole[*i], &[0.0; 3], BY)), "{at}: inverted, the disc is gone");
    assert!(behind.iter().all(|i| same(&hole[*i], &bare[*i], BY)), "{at}: inverted, the rest is there");

    let dark = json!({"exposure": -1.5});
    let graded = draw(e, gpu, &of(window(mask.clone(), dark.clone())), frame);
    assert!(disc.iter().all(|i| graded[*i][0] < 0.8 * bare[*i][0]), "{at}: the disc is graded");
    assert!(behind.iter().all(|i| same(&graded[*i], &bare[*i], BY)), "{at}: the background is not");
    let behind_it = draw(e, gpu, &of(window(turned.clone(), dark)), frame);
    assert!(disc.iter().all(|i| same(&behind_it[*i], &bare[*i], BY)), "{at}: the background graded, the disc is not");
    assert!(behind.iter().all(|i| behind_it[*i][2] < 0.8 * bare[*i][2] + BY), "{at}: the background is graded");

    // What hides a part of the picture is drawn in a pass of its own.
    let hidden = draw(e, gpu, &of(window(mask.clone(), json!({"mosaic": 20}))), frame);
    // (That pass reads the picture once more: beside one that hides nothing of it.)
    let beside = json!({"shape": "ellipse", "x": -50, "y": -50, "width": 1, "height": 1});
    let bare = draw(e, gpu, &of(window(beside.clone(), json!({"mosaic": 20}))), frame);
    // (Its masks are drawn in the last one, when the picture is in its place already.)
    let both = with(masks(json!([mask])), window(beside, json!({"mosaic": 20})));
    let cut = draw(e, gpu, &of(both), frame);
    assert!(disc.iter().all(|i| same(&cut[*i], &bare[*i], 3.0 * BY)), "{at}: the disc of a picture with a finish");
    assert!(behind.iter().all(|i| same(&cut[*i], &[0.0; 3], BY)), "{at}: and nothing else of it");
    let changed = |px: &Px, of: &[usize]| of.iter().filter(|i| !same(&px[**i], &bare[**i], 3.0 * BY)).count();
    assert!(changed(&hidden, &disc) > disc.len() / 2, "{at}: the disc is hidden");
    assert_eq!(changed(&hidden, &behind), 0, "{at}: the background is as it was");
}

/// Both kinds, as a clip's mask, a correction's window and what hides a part, wherever the clip puts
/// the picture and whichever frame of the file it shows.
#[test]
fn it_lies_on_the_thing_whatever_the_clip_does() {
    let Some(gpu) = common::gpu() else { return };
    let f = Film::new("maps-placed");
    let step = |i: usize| match i {
        0 => [0.0; 3],
        _ => [hand(i as f64)[0] - hand(i as f64 - 1.0)[0], hand(i as f64)[1] - hand(i as f64 - 1.0)[1], 0.0],
    };
    let motion = Motion {
        version: stabilize::VERSION,
        file: FileIdentity::of(&f.path).unwrap(),
        width: W as u32,
        height: H as u32,
        first: 0,
        source: [0.0, 2.0],
        offset: 0.0,
        steps: (0..FRAMES).map(step).collect(),
        tripod: vec![[0.0; 3]; FRAMES],
        shake: 1.0,
    };
    Store::new(f.dir.join("shake")).save(SHAKE, &motion).unwrap();
    let steady = json!({"effects": {"stabilize": {"analysis": SHAKE, "smoothing": 12}}});
    let lens = json!({"finish": {"lens": {"amount": 30}}});
    let place = json!({"transform": {"scale": 80, "x": 5, "y": -4, "rotation": 10}});
    let mut e = f.engine(&gpu);
    // (Each on two frames: the disc and the shake have moved between them.)
    for (n, (what, more)) in [
        ("plain", json!({})),
        ("moved and turned", place.clone()),
        ("larger than the frame", json!({"transform": {"scale": 130, "x": 12, "y": 5}})),
        ("stabilised", steady.clone()),
        ("stabilised, moved and turned", with(steady, place)),
        ("its lens put right", lens),
        ("trimmed", json!({"in": 0.5, "duration": 1})),
        ("backwards", json!({"reverse": true})),
        ("at twice its speed", json!({"speed": 2, "duration": 1})),
        ("slowed down, backwards", json!({"speed": 0.4, "duration": 5, "reverse": true})),
    ]
    .into_iter()
    .enumerate()
    {
        let of = |own: Value| {
            let mut clip = more.clone();
            for (k, v) in own.as_object().unwrap() {
                match (clip.get_mut(k), k.as_str()) {
                    (Some(have), "effects") => *have = with(have.clone(), v.clone()),
                    _ => clip[k] = v.clone(),
                }
            }
            f.project(clip)
        };
        let kinds = [Kind::Subject, Kind::Depth];
        for (frame, kind) in [3, 17].into_iter().zip([kinds[n % 2], kinds[(n + 1) % 2]]) {
            on_the_disc(&format!("{what}, {kind:?}"), &mut e, &gpu, &of, &f.mask(kind), frame);
        }
    }
    // A monitor that draws a smaller picture.
    for kind in [Kind::Subject, Kind::Depth] {
        let mut e = f.engine(&gpu);
        e.set_reduce(1);
        on_the_disc(&format!("reduced, {kind:?}"), &mut e, &gpu, &|own| f.project(own), &f.mask(kind), 9);
    }
}

#[test]
fn near_far_and_the_edge_are_keyframed() {
    let Some(gpu) = common::gpu() else { return };
    let f = Film::new("maps-keyframes");
    let mut e = f.engine(&gpu);
    let far = json!([{"time": 0, "value": 10}, {"time": 0.5, "value": 40}, {"time": 1, "value": 100}]);
    let depth = with(f.mask(Kind::Depth), json!({"far": 0}));
    let seen = |px: &Px| (many(px, orange), many(px, blue));
    let bare: Vec<_> = [0, 12, 24].map(|n| seen(&draw(&mut e, &gpu, &f.project(json!({})), n))).to_vec();
    let mask = f.project(with(masks(json!([depth.clone()])), json!({"keyframes": {"mask.0.far": far}})));
    let grade = window(depth, json!({"saturation": 0}));
    let grade = f.project(with(grade, json!({"keyframes": {"secondary.4.window.far": far}})));
    let got = [0, 12, 24].map(|n| seen(&draw(&mut e, &gpu, &mask, n)));
    let near = |a: usize, b: usize| a.abs_diff(b) <= 60 + b / 40;
    assert_eq!(got[0], (0, 0), "nothing is that near yet");
    assert!(near(got[1].0, bare[1].0) && got[1].1 < 200, "{got:?} of {bare:?}: the disc and its edge");
    assert_eq!(got[2], bare[2], "everything");
    let got = [0, 12, 24].map(|n| seen(&draw(&mut e, &gpu, &grade, n)));
    assert_eq!(got[0], bare[0], "nothing is graded yet");
    assert!(got[1].0 < 200 && near(got[1].1, bare[1].1), "{got:?} of {bare:?}: the disc is");
    assert_eq!(got[2], (0, 0), "everything is");

    // Near goes past everything: what is left is behind it.
    let from = json!([{"time": 0, "value": 0}, {"time": 0.5, "value": 40}, {"time": 1, "value": 100}]);
    let open = with(f.mask(Kind::Depth), json!({"far": 99.9}));
    let p = f.project(with(masks(json!([open])), json!({"keyframes": {"mask.0.near": from}})));
    let disc = inner(&draw(&mut e, &gpu, &f.project(json!({})), 12), orange);
    let half = draw(&mut e, &gpu, &p, 12);
    let got = [0, 12, 24].map(|n| seen(&draw(&mut e, &gpu, &p, n)));
    assert_eq!(got[0], bare[0], "everything");
    assert!(disc.len() > 2000 && disc.iter().all(|i| same(&half[*i], &[0.0; 3], BY)), "the disc is gone");
    assert!(near(got[1].1, bare[1].1), "{got:?} of {bare:?}: and only the disc");
    assert_eq!(got[2], (0, 0), "nothing is that far");

    // The subject widened and narrowed over time, and its opacity.
    let grown = json!([{"time": 0, "value": -5}, {"time": 1, "value": 5}]);
    let p = with(masks(json!([f.mask(Kind::Subject)])), json!({"keyframes": {"mask.0.expansion": grown}}));
    let (p, bare) = (f.project(p), f.project(json!({})));
    let mut lit = |n: i64| {
        let (cut, whole) = (draw(&mut e, &gpu, &p, n), draw(&mut e, &gpu, &bare, n));
        cut.iter().zip(&whole).filter(|(c, w)| c[1] > 0.5 * w[1]).count() as f64
    };
    let (a, b) = (lit(0), lit(24));
    let disc = |by: f64| std::f64::consts::PI * (RADIUS + by * 0.05 * H as f64).powi(2);
    assert!((a / disc(-1.0) - 1.0).abs() < 0.08 && (b / disc(1.0) - 1.0).abs() < 0.08, "{a} and {b}");
    let half = with(f.mask(Kind::Subject), json!({"opacity": 50}));
    let (whole, half) = (f.project(json!({})), f.project(masks(json!([half]))));
    let (whole, half) = (draw(&mut e, &gpu, &whole, 6), draw(&mut e, &gpu, &half, 6));
    let mid = inner(&whole, orange)[300];
    assert!((half[mid][0] / whole[mid][0] - 0.5).abs() < 0.01, "{:?} of {:?}", half[mid], whole[mid]);
}

/// Cut in two, copied to another place and trimmed, a clip has its map still: nothing is worked out
/// again.
#[test]
fn a_split_a_copy_and_a_nest_read_the_same_map() {
    use splice_model::ValidProject;
    use splice_model::edit::{
        Ids, clipboard,
        ops::{self, Ctx},
    };
    let Some(gpu) = common::gpu() else { return };
    let f = Film::new("maps-edits");
    let mut e = f.engine(&gpu);
    let clip = |t: f64, more: Value| with(f.clip(with(json!({"start": t}), more)), json!({"id": format!("c{t}")}));
    let own = with(masks(json!([f.mask(Kind::Subject)])), window(f.mask(Kind::Depth), json!({"exposure": -1})));
    let one = f.open(json!([clip(0.0, own.clone())]));
    let want: Vec<Px> = [2, 30, 40].map(|n| draw(&mut e, &gpu, &one, n)).to_vec();
    assert!(many(&want[1], |p| p[0] > 0.05) > 1000, "the disc is there");

    let time = |s: f64| splice_model::Time::from_secs_f64(s).unwrap();
    let ctx = |s: f64| Ctx { time: time(s), selected: None, linking: true, block: None };
    let valid = ValidProject::check(one).unwrap();
    let mut ids = Ids::counter("n");
    let cut = ops::split(&valid, ctx(1.0), &mut ids).unwrap().expect("cut");
    assert_eq!(cut.clips.len(), 2);
    for (n, want) in [2, 30, 40].into_iter().zip(&want) {
        assert!(&draw(&mut e, &gpu, &cut, n) == want, "frame {n} of the clip cut in two");
    }
    let copied = clipboard::copy_clips(&cut, &[cut.clips[1].id.clone()], true).unwrap();
    let target = clipboard::Target { same_document: true, open: &[] };
    let mut made = Default::default();
    let mode = clipboard::PasteMode::Overwrite;
    let pasted =
        clipboard::paste_clips(&cut, &copied, mode, target, ctx(3.0), &mut ids, &mut made).unwrap().expect("pasted");
    assert!(draw(&mut e, &gpu, &pasted, 72 + 30 - 24) == want[1], "the copy");

    // Inside a nested sequence; and when more of the map is there, the nest is drawn again.
    let nest = |f: &Film| {
        let child = json!({"name": "inside", "width": W, "height": H, "fps": 24, "media": [f.media()],
                           "clips": [clip(0.0, own.clone())]});
        let nest = json!({"id": "n", "name": "n", "src": "", "type": "video", "duration": 2, "nestedSequence": "s-n",
                          "nestedProject": child});
        open(json!({"name": "top", "width": W, "height": H, "fps": 24, "media": [nest],
            "clips": [{"id": "o", "mediaId": "n", "type": "video", "track": 1, "start": 0, "duration": 2, "in": 0}]}))
    };
    let near = |a: &Px, b: &Px| a.iter().zip(b).all(|(a, b)| same(a, b, 2.0 / 1023.0));
    assert!(near(&draw(&mut e, &gpu, &nest(&f), 30), &want[1]), "in a nest");
    let none = Maps::new(f.dir.join("later"));
    let mut late = f.engine_with(&gpu, Some(none.clone()));
    let empty = draw_as(&mut late, &gpu, &nest(&f), 30, Strictness::Monitor).unwrap();
    assert_eq!(many(&empty, |p| p[0] > 0.01), 0, "nothing was worked out yet");
    let err = draw_as(&mut late, &gpu, &nest(&f), 30, Strictness::Export).unwrap_err();
    assert!(err.contains(maps::MISSING), "{err}");
    for kind in [Kind::Subject, Kind::Depth] {
        none.write(&f.about(kind)).unwrap().put(30, span(30), &map(kind, 30)).unwrap();
    }
    let now = draw_as(&mut late, &gpu, &nest(&f), 30, Strictness::Monitor).unwrap();
    assert!(near(&now, &want[1]), "it is drawn again with what is there now");
}

/// What was not worked out selects nothing, with a word on the monitor; an export refuses before it
/// writes anything, and names the clip.
#[test]
fn what_is_not_there_selects_nothing_and_no_export_leaves_it_out() {
    let Some(gpu) = common::gpu() else { return };
    let f = Film::new("maps-missing");
    let half = Maps::new(f.dir.join("half"));
    let about = f.about(Kind::Subject);
    let mut w = half.write(&about).unwrap();
    (0..24).for_each(|n| w.put(n as u64, span(n), &map(Kind::Subject, n)).unwrap());
    let mut e = f.engine_with(&gpu, Some(half.clone()));
    let cut = |more: Value| f.project(with(masks(json!([f.mask(Kind::Subject)])), more));
    let turned = with(f.mask(Kind::Subject), json!({"invert": true}));

    let warned = |e: &mut Engine, p: &Project, n: i64| {
        let (tex, _, report) = e.render_frame(&gpu, p, n, W as u32, H as u32, Strictness::Monitor).unwrap();
        let px = splice_render::read_texture(&gpu, &tex).unwrap().2;
        let told = report.notices.iter().any(|n| matches!(&n.kind, NoticeKind::Warning(w) if w == maps::MISSING));
        (px.chunks(4).filter(|c| c[..3].iter().any(|v| *v > 0.01)).count(), told)
    };
    let (seen, told) = warned(&mut e, &cut(json!({})), 10);
    assert!(seen > 3000 && !told, "the first second is there");
    assert_eq!(warned(&mut e, &cut(json!({})), 30), (0, true), "the second is not");
    assert_eq!(warned(&mut e, &f.project(masks(json!([turned.clone()]))), 30), (0, true), "nor is it everything");
    let bare = draw(&mut e, &gpu, &f.project(json!({})), 30);
    for w in [f.mask(Kind::Subject), turned] {
        for more in [json!({}), json!({"invert": true})] {
            let mut p = window(w.clone(), json!({"exposure": -2}));
            let s = &mut p["color"]["secondaries"][0];
            *s = with(s.clone(), more);
            let got = draw_as(&mut e, &gpu, &f.project(p), 30, Strictness::Monitor).unwrap();
            assert!(got == bare, "a correction with such a window corrects nothing");
        }
    }

    let mut export = |p: &Project, range: Option<(f64, f64)>| {
        let to = f.dir.join("out.mkv");
        let time = |s: f64| splice_model::Time::from_secs_f64(s).unwrap();
        let codec = splice_engine::encode::VideoCodec::parse("ffv1_444").unwrap();
        let options = ExportOptions { range: range.map(|(a, b)| (time(a), time(b))), ..ExportOptions::picture(codec) };
        let result = splice_engine::export::export(&mut e, &gpu, p, &to, options).map(|r| r.frames);
        let there = to.exists();
        let _ = std::fs::remove_file(&to);
        assert_eq!(there, result.is_ok(), "{result:?}");
        result.map_err(|e| e.to_string())
    };
    let refused = export(&cut(json!({})), None).unwrap_err();
    assert!(refused.contains("clip.mov at 0:00.0") && refused.contains(maps::MISSING), "{refused}");
    let before = |frames| maps::check(&cut(json!({})), Some(&half), &|_| Some(f.path.clone()), frames);
    assert_eq!(before((0, 48)), Err(refused.clone()), "it is known before anything is drawn");
    assert_eq!(before((0, 24)), Ok(()));
    assert_eq!(export(&cut(json!({})), Some((0.0, 1.0))), Ok(24), "the part that is there");
    assert_eq!(export(&cut(json!({"duration": 1})), None), Ok(24), "trimmed to what is there");
    let hides = |more: Value| f.project(with(window(f.mask(Kind::Subject), json!({"mosaic": 20})), more));
    assert!(export(&hides(json!({})), None).unwrap_err().contains(maps::MISSING), "what hides a part");
    let off = with(f.mask(Kind::Subject), json!({"enabled": false}));
    assert_eq!(export(&f.project(masks(json!([off]))), None), Ok(48), "switched off");

    // The file was replaced by another one.
    let other = Film::new("maps-other");
    let mut swapped = cut(json!({"duration": 1}));
    std::fs::OpenOptions::new()
        .append(true)
        .open(&other.path)
        .and_then(|mut f| std::io::Write::write_all(&mut f, b"x"))
        .unwrap();
    let m = Arc::make_mut(&mut swapped.media[0]);
    let to = other.path.display().to_string();
    (m.path, m.src) = (Some(to.clone()), to);
    let refused = export(&swapped, None).unwrap_err();
    assert!(refused.contains(maps::OTHER_FILE), "{refused}");
}

/// A picture file has one map, whatever its clip's length.
#[test]
fn a_still_has_one() {
    let Some(gpu) = common::gpu() else { return };
    let mut f = Film::new("maps-still");
    let png = f.dir.join("one.png");
    let (from, to) = (f.path.display().to_string(), png.display().to_string());
    tm::ffmpeg(&["-i", &from, "-vf", "select=eq(n\\,7)", "-frames:v", "1", "-pix_fmt", "rgb24", &to]);
    f.path = png.clone();
    f.maps = Maps::new(f.dir.join("still"));
    for kind in [Kind::Subject, Kind::Depth] {
        let mut frames = Frames::open(&png, 160).unwrap();
        assert_eq!((frames.len(), frames.span(0)), (1, Span { from: i64::MIN, to: i64::MAX }));
        assert_eq!(frames.read(0, 160, 90).unwrap().data.len(), 160 * 90 * 3);
        let mut w = f.maps.write(&f.about(kind)).unwrap();
        w.put(0, frames.span(0), &map(kind, 7)).unwrap();
        match kind {
            Kind::Subject => f.subject = w.id().into(),
            Kind::Depth => f.depth = w.id().into(),
        }
    }
    let mut e = f.engine(&gpu);
    for kind in [Kind::Subject, Kind::Depth] {
        let of = |own: Value| {
            let mut p = f.project(own);
            Arc::make_mut(&mut p.media[0]).name = "one.png".into();
            p
        };
        let p = of(masks(json!([f.mask(kind)])));
        let mask = p.clips[0].effects.as_ref().unwrap().masks.as_ref().unwrap()[0].clone();
        let file = Content::of(&png).unwrap();
        assert_eq!(maps::state(&p, "c", &mask, &f.maps, Some(&file), None), State::Whole);
        on_the_disc(&format!("a still, {kind:?}"), &mut e, &gpu, &of, &f.mask(kind), 40);
    }
}

/// A worker as the analyses are: the frames a clip shows, one by one, those there already left out;
/// stopped, it keeps what it has and goes on from there. What it is given is the file's picture at
/// the times the engine asks for.
#[test]
fn a_worker_makes_what_the_clip_shows_and_goes_on_where_it_was_stopped() {
    let Some(gpu) = common::gpu() else { return };
    let f = Film::new("maps-worker");
    let maps = Maps::new(f.dir.join("made"));
    let p = f.project(json!({"in": 0.5, "duration": 1, "effects": {"masks": [f.mask(Kind::Subject)]}}));
    let run = |stop_after: usize| {
        let (maps, about, path) = (maps.clone(), f.about(Kind::Subject), f.path.clone());
        let shows = Shows::of(&p, "c").unwrap().0;
        let job = Making::start(move |c| {
            let mut frames = Frames::open(&path, 160)?;
            let (first, last) = frames.shown(&shows);
            let have = maps.frames(&about.id());
            let mut w = maps.write(&about)?;
            let left: Vec<usize> = (first..=last).filter(|n| !have.contains(&(*n as u64))).collect();
            let mut stopped = false;
            for (i, n) in left.iter().enumerate() {
                if i == stop_after || c.step(i, left.len()) != Go::On {
                    stopped = true;
                    break;
                }
                // The subject: what is orange in the picture it is given.
                let rgb = frames.read(*n, 160, 90)?;
                let of = |p: &[u8]| if f32::from(p[0]) > 1.3 * f32::from(p[2]) { 255 } else { 0 };
                let data = Data::Subject(rgb.data.chunks(3).map(of).collect());
                w.put(*n as u64, frames.span(*n), &Map { width: rgb.width, height: rgb.height, data })?;
            }
            Ok(maps::Made { id: w.id().into(), source: shows.range(), frames: w.written(), stopped })
        })
        .unwrap();
        loop {
            if let Some(r) = job.take() {
                break r.unwrap();
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    };
    let mask = p.clips[0].effects.as_ref().unwrap().masks.as_ref().unwrap()[0].clone();
    let state = || maps::state(&p, "c", &mask, &maps, None, None);
    assert_eq!(state(), State::Missing);
    let first = run(10);
    assert_eq!((first.frames, first.stopped, first.id.as_str()), (10, true, f.subject.as_str()));
    assert_eq!(state(), State::Lacking(14));
    let second = run(usize::MAX);
    assert_eq!((second.frames, second.stopped), (14, false));
    assert_eq!(state(), State::Whole);
    assert_eq!(maps.frames(&f.subject), (12..36).collect::<Vec<u64>>());
    let mut e = f.engine_with(&gpu, Some(maps));
    let of = |own: Value| f.project(with(json!({"in": 0.5, "duration": 1}), own));
    for frame in [0, 11, 23] {
        on_the_disc("made by a worker", &mut e, &gpu, &of, &f.mask(Kind::Subject), frame);
    }
}
