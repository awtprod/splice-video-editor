//! Masks and windows that read what was worked out of the picture ([`splice_engine::maps`]), with
//! maps made by hand: an orange disc that moves before a blue background is the subject, and nearer
//! than what is behind it. What is drawn is judged by what is seen, so it does not matter which
//! frame of the file a clip shows, or where.

mod common;
#[path = "common/nested.rs"]
mod nested;

use std::path::PathBuf;
use std::sync::Arc;

use serde_json::{Value, json};
use splice_engine::maps::{
    self, About, Content, Data, Frames, Kind, Making, Map, Maps, Of, Shows, Span, State, depth_value,
};
use splice_engine::stabilize::{self, FileIdentity, Motion, Store};
use splice_engine::track::Go;
use splice_engine::{
    Engine, EngineError, EngineOptions, ExportOptions, NoticeKind, SequenceId, Shape, Strictness, Walk,
};
use splice_media::{HwPreference, VideoDecoder, VideoOptions};
use splice_model::{Project, Time, ValidProject};
use splice_render::{Compositor, Gpu};
use splice_testmedia::{self as tm, Moving, moving};

const W: usize = 320;
const H: usize = 180;
const FRAMES: usize = 48;
const RADIUS: f64 = 34.0;
/// What is said of a mask whose map is not whole.
const LACKS: &str = "its mask uses is not worked out for all of it: press";
const SHAKE: &str = "0123456789abcdef0123456789abcdef";

/// How a hand shakes the camera, pixels.
fn hand(t: f64) -> [f64; 2] {
    [5.0 * (t * 1.9).sin(), 4.0 * (t * 2.7 + 1.0).sin()]
}

fn thing(t: f64) -> [f64; 4] {
    [80.0 + 3.2 * t + hand(t)[0], 90.0 + hand(t)[1], 1.0, 0.0]
}

/// Where was clicked.
fn clicks() -> Vec<splice_model::maps::Click> {
    vec![splice_model::maps::Click { time: 0, x: 25.0, y: 50.0, keep: true, object: 0, extra: Default::default() }]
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
    let at = |n: usize| splice_model::Time::from_secs_f64(n as f64 / 24.0).unwrap();
    let (first, last) = (splice_model::Time::MIN, splice_model::Time::MAX);
    Span { from: if n == 0 { first } else { at(n) }, to: if n + 1 == FRAMES { last } else { at(n + 1) } }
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
        let clicks = clicks();
        let of = if kind == Kind::Depth { Of::Depth } else { Of::Subject(&clicks) };
        About::now(of, &Content::of(&self.path).unwrap())
    }

    /// Puts frames of a map there.
    fn make(&self, kind: Kind, frames: std::ops::Range<usize>) -> String {
        let mut w = self.maps.write(&self.about(kind)).unwrap();
        frames.for_each(|n| w.put(n as u64, span(n), &map(kind, n)).unwrap());
        w.id().into()
    }

    fn mask(&self, kind: Kind) -> Value {
        match kind {
            Kind::Subject => {
                json!({"shape": "subject", "map": {"id": self.subject, "source": [0, 2]}, "clicks": clicks()})
            }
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
        turned: false,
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
    assert!(err.contains(LACKS), "{err}");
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
        let told = report.notices.iter().any(|n| matches!(&n.kind, NoticeKind::Warning(w) if w.contains(LACKS)));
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
    assert!(refused.contains("clip.mov at 0:00.0") && refused.contains(LACKS), "{refused}");
    let before =
        |frames| maps::check(&cut(json!({})), Some(&half), &|_| Some(f.path.clone()), frames, &|| true).map(|_| ());
    assert_eq!(before((0, 48)), Err(refused.clone()), "it is known before anything is drawn");
    assert_eq!(before((0, 24)), Ok(()));
    assert_eq!(export(&cut(json!({})), Some((0.0, 1.0))), Ok(24), "the part that is there");
    assert_eq!(export(&cut(json!({"duration": 1})), None), Ok(24), "trimmed to what is there");
    let hides = |more: Value| f.project(with(window(f.mask(Kind::Subject), json!({"mosaic": 20})), more));
    assert!(export(&hides(json!({})), None).unwrap_err().contains(LACKS), "what hides a part");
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
    assert!(refused.contains("was worked out from another file"), "{refused}");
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
        assert_eq!(
            (frames.len(), frames.span(0)),
            (1, Span { from: splice_model::Time::MIN, to: splice_model::Time::MAX })
        );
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
            let have = maps.frames(&about.id(), first as u64..=last as u64);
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
    // (What the row says names a button that is there: the same place says both.)
    assert!(State::Missing.says(Kind::Subject).unwrap().contains(Kind::Subject.button()));
    let state = || maps::state(&p, "c", &mask, &maps, None, None);
    assert_eq!(state(), State::Missing);
    let first = run(10);
    assert_eq!((first.frames, first.stopped, first.id.as_str()), (10, true, f.subject.as_str()));
    assert_eq!(state(), State::Lacking(14));
    let second = run(usize::MAX);
    assert_eq!((second.frames, second.stopped), (14, false));
    assert_eq!(state(), State::Whole);
    assert_eq!(maps.frames(&f.subject, ..), (12..36).collect::<Vec<u64>>());
    let mut e = f.engine_with(&gpu, Some(maps));
    let of = |own: Value| f.project(with(json!({"in": 0.5, "duration": 1}), own));
    for frame in [0, 11, 23] {
        on_the_disc("made by a worker", &mut e, &gpu, &of, &f.mask(Kind::Subject), frame);
    }
}

/// What the monitor says of a frame, and what it shows.
fn told(e: &mut Engine, gpu: &Gpu, p: &Project, frame: i64) -> (Px, Vec<String>) {
    let (tex, _, report) =
        e.render_frame(gpu, p, frame, p.width, p.height, Strictness::Monitor).expect("the monitor draws");
    let px = splice_render::read_texture(gpu, &tex).expect("reads").2;
    let said = report.notices.iter().filter_map(|n| match &n.kind {
        NoticeKind::Warning(w) => Some(w.clone()),
        _ => None,
    });
    (px.chunks(4).map(|c| [c[0], c[1], c[2]]).collect(), said.collect())
}

/// Another person is clicked on and the mask still names the map of the first one: nothing takes it for
/// what is asked for now, and least of all an export that would show who was to be hidden.
#[test]
fn a_map_of_other_clicks_is_shown_but_never_exported() {
    let Some(gpu) = common::gpu() else { return };
    let f = Film::new("maps-clicks");
    let mut e = f.engine(&gpu);
    let mut other = clicks();
    other.push(splice_model::maps::Click { x: 80.0, object: 1, ..other[0].clone() });
    let old = f.mask(Kind::Subject);
    let new = with(old.clone(), json!({"clicks": other}));
    let hides = |m: &Value| f.project(window(m.clone(), json!({"mosaic": 20})));
    let check = |p: &Project| maps::check(p, Some(&f.maps), &|_| Some(f.path.clone()), (0, 48), &|| true).map(|_| ());
    let file = Content::of(&f.path).unwrap();
    let state = |p: &Project| {
        let mask = splice_model::maps::masks(&p.clips[0]).next().unwrap().clone();
        maps::state(p, "c", &mask, &f.maps, Some(&file), None)
    };
    for of in [&hides as &dyn Fn(&Value) -> Project, &|m| f.project(masks(json!([m])))] {
        let (before, after) = (of(&old), of(&new));
        assert_eq!((state(&before), check(&before)), (State::Whole, Ok(())));
        assert_eq!(state(&after), State::OutOfDate);
        let refused = check(&after).unwrap_err();
        assert!(refused.contains("before the mask was changed: press Follow through the clip"), "{refused}");
        assert_eq!(draw_as(&mut e, &gpu, &after, 5, Strictness::Export).unwrap_err(), refused);
        // The monitor goes on with the old one, and says so.
        let ((want, quiet), (got, said)) = (told(&mut e, &gpu, &before, 5), told(&mut e, &gpu, &after, 5));
        assert!(want == got && quiet.is_empty(), "{quiet:?}");
        assert!(said.len() == 1 && said[0].contains("the old one is shown"), "{said:?}");
    }
    // In a nested sequence too, though the picture of the nest is there from before.
    let nest = |m: &Value| {
        let child = json!({"name": "inside", "width": W, "height": H, "fps": 24, "media": [f.media()],
                           "clips": [f.clip(window(m.clone(), json!({"mosaic": 20})))]});
        open(json!({"name": "top", "width": W, "height": H, "fps": 24,
            "media": [{"id": "n", "name": "n", "src": "", "type": "video", "duration": 2, "nestedSequence": "s-n",
                       "nestedProject": child}],
            "clips": [{"id": "o", "mediaId": "n", "type": "video", "track": 1, "start": 0, "duration": 2, "in": 0}]}))
    };
    assert!(told(&mut e, &gpu, &nest(&old), 5).1.is_empty());
    assert_eq!(told(&mut e, &gpu, &nest(&new), 5).1.len(), 1);
    assert!(check(&nest(&new)).is_err() && draw_as(&mut e, &gpu, &nest(&new), 5, Strictness::Export).is_err());
}

/// One byte of a frame's picture is wrong. The export stops where it is drawn and leaves nothing behind;
/// from then on it is known to lack, before the next one begins; it is made again and exported. What is
/// cut off is known before.
#[test]
fn an_export_does_not_draw_with_a_damaged_frame() {
    let Some(gpu) = common::gpu() else { return };
    let mut f = Film::new("maps-damaged");
    let folder = f.dir.join("maps").join(&f.subject);
    let run = std::fs::read_dir(&folder).unwrap().flatten().map(|e| e.path());
    let run = run.filter(|p| p.extension().is_some_and(|e| e == "frames")).last().unwrap();
    let whole = std::fs::read(&run).unwrap();
    // (Frame 30's picture: behind 30 others, each with the length it says after its head of 40.)
    let long = |at: usize| 40 + u32::from_le_bytes(whole[at + 32..at + 36].try_into().unwrap()) as usize;
    let at = (0..30).fold(0, |at, _| at + long(at));
    let mut e = f.engine(&gpu);
    let out = f.dir.join("out.mkv");
    let mut damaged = whole.clone();
    damaged[at + 60] ^= 0x20;
    for (bytes, before, lacks) in [(damaged, false, 1), (whole[..at + 60].to_vec(), true, FRAMES - 30)] {
        std::fs::write(&run, bytes).unwrap();
        f.maps = Maps::new(f.dir.join("maps"));
        let p = f.project(window(f.mask(Kind::Subject), json!({"mosaic": 20})));
        let mask = splice_model::maps::masks(&p.clips[0]).next().unwrap().clone();
        let file = Content::of(&f.path).unwrap();
        let state = || maps::state(&p, "c", &mask, &f.maps, Some(&file), None);
        let check = || maps::check(&p, Some(&f.maps), &|_| Some(f.path.clone()), (0, 48), &|| true);
        let mut own = f.engine(&gpu);
        std::mem::swap(&mut e, &mut own);
        let mut drawn = 0;
        let mut export = |drawn: &mut u64| {
            let codec = splice_engine::encode::VideoCodec::parse("ffv1_444").unwrap();
            let count = Arc::new(std::sync::atomic::AtomicU64::new(0));
            let c = count.clone();
            let progress = move |n, _| {
                c.store(n, std::sync::atomic::Ordering::Relaxed);
                splice_engine::ExportControl::Continue
            };
            let options = ExportOptions { progress: Some(Box::new(progress)), ..ExportOptions::picture(codec) };
            let made = splice_engine::export::export(&mut e, &gpu, &p, &out, options);
            *drawn = count.load(std::sync::atomic::Ordering::Relaxed);
            made.map(|r| r.frames).map_err(|e| e.to_string())
        };
        assert_eq!(check().is_err(), before);
        let refused = export(&mut drawn).unwrap_err();
        assert!(refused.contains(LACKS) && refused.contains("clip.mov at 0:00.0"), "{refused}");
        assert_eq!((drawn == 0, out.exists()), (before, false), "{drawn} were drawn");
        assert_eq!(state(), State::Lacking(lacks), "and the row has its button");
        assert_eq!((export(&mut drawn), drawn), (Err(refused), 0), "the next one does not begin");
        let there = f.maps.frames(&f.subject, ..);
        let gone: Vec<usize> = (0..FRAMES).filter(|n| !there.contains(&(*n as u64))).collect();
        assert_eq!((gone[0], gone.len()), (30, lacks));
        f.make(Kind::Subject, 30..30 + lacks);
        assert_eq!((state(), export(&mut drawn)), (State::Whole, Ok(48)));
        std::fs::remove_file(&out).unwrap();
        let more = std::fs::read_dir(&folder).unwrap().flatten().map(|e| e.path());
        more.filter(|p| *p != run && p.extension().is_some_and(|e| e == "frames"))
            .for_each(|p| std::fs::remove_file(p).unwrap());
    }
}

/// The look before an export is told to stop: it does, nothing is written, and nothing is said to lack.
/// A frame was made again: with the depths of a part that was fitted, or for one that was damaged. The monitor
/// draws it as an export does, though it has drawn the old one a moment ago.
#[test]
fn a_frame_that_was_made_again_is_drawn_from_the_new_one() {
    let Some(gpu) = common::gpu() else { return };
    let f = Film::new("maps-made-again");
    let p = f.project(masks(json!([f.mask(Kind::Depth)])));
    let mut monitor = f.engine(&gpu);
    let both = |monitor: &mut Engine| {
        let shown = draw(monitor, &gpu, &p, 6);
        let export = draw_as(&mut f.engine(&gpu), &gpu, &p, 6, Strictness::Export).unwrap();
        assert!(shown == export, "the monitor shows something else than the export");
        many(&shown, orange)
    };
    let there = both(&mut monitor);
    assert!(there > 100, "{there}");
    // Everything far away now: the mask takes nothing.
    let far = || {
        let old = map(Kind::Depth, 6);
        let Data::Depth(d) = &old.data else { panic!("not a depth") };
        Map { data: Data::Depth(d.iter().map(|_| depth_value(90.0)).collect()), ..old }
    };
    let mut to = f.maps.write(&f.about(Kind::Depth)).unwrap();
    let mut part = to.apart().unwrap();
    part.put(6, span(6), &far()).unwrap();
    to.join(part).unwrap();
    assert_eq!(both(&mut monitor), 0);
    // That one is damaged: the one before counts again.
    let folder = f.maps.root().join(&f.depth);
    let mut runs: Vec<_> = std::fs::read_dir(folder).unwrap().flatten().map(|e| e.path()).collect();
    runs.retain(|r| r.extension().is_some_and(|e| e == "frames"));
    runs.sort();
    let mut bytes = std::fs::read(&runs[runs.len() - 1]).unwrap();
    *bytes.last_mut().unwrap() ^= 1;
    std::fs::write(&runs[runs.len() - 1], bytes).unwrap();
    assert!(f.maps.frame(&f.depth, 6).is_some());
    assert_eq!(both(&mut monitor), there);
    f.maps.write(&f.about(Kind::Depth)).unwrap().put(6, span(6), &far()).unwrap();
    f.maps.state(&f.depth);
    assert_eq!(both(&mut monitor), 0, "and made anew");
}

#[test]
fn the_look_before_an_export_can_be_stopped() {
    let Some(gpu) = common::gpu() else { return };
    let f = Film::new("maps-stopped");
    let p = f.project(masks(json!([f.mask(Kind::Depth)])));
    let check = |go: bool| maps::check(&p, Some(&f.maps), &|_| Some(f.path.clone()), (0, 48), &|| go);
    assert_eq!((check(false), check(true)), (Ok(false), Ok(true)));
    let out = f.dir.join("out.mkv");
    let codec = splice_engine::encode::VideoCodec::parse("ffv1_444").unwrap();
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let options = ExportOptions { cancel: Some(stop.clone()), ..ExportOptions::picture(codec) };
    let mut e = f.engine(&gpu);
    assert!(matches!(
        splice_engine::export::check_footage(&mut e, &p, (0, 48), Some(&stop)),
        Err(splice_engine::EngineError::Cancelled)
    ));
    let made = splice_engine::export::export(&mut e, &gpu, &p, &out, options);
    assert!(matches!(made, Err(splice_engine::EngineError::Cancelled)) && !out.exists());
}

/// A nested sequence that is one of a multicam clip's angles is looked into when that angle is shown.
#[test]
fn a_nest_that_is_an_angle_is_checked_too() {
    let f = Film::new("maps-angle");
    let lost = json!({"shape": "depth", "map": {"id": "0".repeat(32), "source": [0, 2]}});
    let child = |m: &Value| {
        json!({"name": "inside", "width": W, "height": H, "fps": 24, "media": [f.media()],
               "clips": [f.clip(masks(json!([m])))]})
    };
    let top = |m: &Value, angle: usize, more: Value| {
        open(json!({"name": "top", "width": W, "height": H, "fps": 24,
            "media": [f.media(),
                {"id": "n", "name": "n", "src": "", "type": "video", "duration": 2, "nestedSequence": "s-n",
                 "nestedProject": child(m)},
                {"id": "mc", "name": "mc", "src": "", "type": "video", "duration": 2,
                 "multicam": {"angles": [{"mediaId": "m"}, {"mediaId": "n"}], "audioMode": "camera1"}}],
            "clips": [with(f.clip(json!({"mediaId": "mc", "multicamAngle": angle})), more)]}))
    };
    let check = |p: &Project| maps::check(p, Some(&f.maps), &|_| Some(f.path.clone()), (0, 48), &|| true);
    let refused = check(&top(&lost, 1, json!({}))).unwrap_err();
    assert!(refused.contains("clip.mov at 0:00.0") && refused.contains(LACKS), "{refused}");
    for fine in
        [top(&f.mask(Kind::Depth), 1, json!({})), top(&lost, 0, json!({})), top(&lost, 1, json!({"enabled": false}))]
    {
        assert_eq!(check(&fine), Ok(true));
    }
}

/// The clip's own file is gone while its picture still can be drawn (from a stand-in): whose map it is
/// cannot be said, and the drawing itself does not guess for an export, whoever has looked before.
#[test]
fn an_export_that_loses_the_file_does_not_guess() {
    let Some(gpu) = common::gpu() else { return };
    let f = Film::new("maps-lost");
    let gone = f.dir.join("gone.mov");
    for own in [None, Some(gone)] {
        let options = EngineOptions {
            maps: Some(f.maps.clone()),
            originals: Some(Arc::new(move |_| own.clone())),
            ..Default::default()
        };
        let mut e = Engine::new(&gpu, options);
        assert!(draw_as(&mut e, &gpu, &f.project(json!({})), 5, Strictness::Export).is_ok(), "without the mask");
        let p = f.project(masks(json!([f.mask(Kind::Depth)])));
        let refused = draw_as(&mut e, &gpu, &p, 5, Strictness::Export).unwrap_err();
        assert!(refused.contains("clip.mov at 0:00.0") && refused.contains("cannot be read"), "{refused}");
        assert!(draw_as(&mut e, &gpu, &p, 5, Strictness::Monitor).is_ok(), "the monitor goes on");
    }
}

/// A project that has such a mask on an adjustment clip all the same: the grade is not given to the
/// whole picture, the monitor says why, and the draw itself refuses for an export.
#[test]
fn an_adjustment_clip_with_one_does_nothing_and_says_so() {
    let Some(gpu) = common::gpu() else { return };
    let f = Film::new("maps-adjustment");
    let mut e = f.engine(&gpu);
    let bare = draw(&mut e, &gpu, &f.project(json!({})), 5);
    for kind in [Kind::Subject, Kind::Depth] {
        for invert in [false, true] {
            let mask = with(f.mask(kind), json!({"invert": invert}));
            let own = with(masks(json!([mask])), json!({"color": {"grade": {"exposure": -3}}}));
            for (what, of) in [("a window", window(mask, json!({"exposure": -3}))), ("a mask", own)] {
                let mut p = f.open(json!([f.clip(json!({})), with(f.clip(of), json!({"id": "a", "track": 2}))]));
                // (No editing and no opening lets it come to this.)
                let mut m = (*p.media[0]).clone();
                (m.id, m.adjustment, m.path, m.src) = ("adj".into(), Some(true), None, String::new());
                p.media.push(Arc::new(m));
                let n = p.clips.iter().position(|c| c.id == *"a").unwrap();
                p.clips.make_mut(n).media_id = Some("adj".into());
                assert!(splice_model::ValidProject::check(p.clone()).is_err(), "{what}");
                let (got, said) = told(&mut e, &gpu, &p, 5);
                assert!(got == bare, "{what}, {kind:?}, inverted {invert}: nothing is graded");
                assert!(said.len() == 1 && said[0] == maps::NO_PICTURE, "{said:?}");
                let refused = draw_as(&mut e, &gpu, &p, 5, Strictness::Export).unwrap_err();
                assert!(refused.contains(maps::NO_PICTURE), "{refused}");
            }
        }
    }
}

/// A file that asks to be turned, as a phone's: the picture that is looked at is upright, and what was
/// found in it lies on the thing in what is drawn.
#[test]
fn a_map_of_a_turned_file_lies_where_the_thing_is() {
    let Some(gpu) = common::gpu() else { return };
    let mut f = Film::new("maps-turned");
    let straight = f.path.display().to_string();
    let turns =
        [("90", false), ("-90", false), ("180", false), ("0", true), ("90", true), ("-90", true), ("180", true)];
    for (turn, flip) in turns {
        let to = f.dir.join(format!("turned{turn}{flip}.mov"));
        let name = to.display().to_string();
        let mut args = vec!["-display_rotation", turn];
        args.extend(flip.then_some("-display_hflip"));
        args.extend(["-i", &straight, "-c", "copy", &name]);
        tm::ffmpeg(&args);
        f.path = to;
        let mut frames = Frames::open(&f.path, 160).unwrap();
        let side = turn.contains("90");
        let up = |w: u32, h: u32| if side { (h, w) } else { (w, h) };
        // (FFmpeg turns the picture as the file says.)
        let (w, h) = up(W as u32, H as u32);
        let upright = frames.read(5, w, h).unwrap();
        let args = ["-v", "error", "-i", &name, "-vf", "select=eq(n\\,5)", "-frames:v", "1"];
        let want = tm::ffmpeg_output(&[&args[..], &["-f", "rawvideo", "-pix_fmt", "rgb24", "-"]].concat());
        assert_eq!(((upright.width, upright.height), want.len()), ((w, h), 3 * W * H));
        let worst = upright.data.iter().zip(&want).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
        assert!(worst <= 2, "turned {turn}, mirrored {flip}: {worst}");
        for kind in if flip { &[Kind::Depth][..] } else { &[Kind::Subject, Kind::Depth] } {
            let kind = *kind;
            // Found in the upright picture.
            let mut writer = f.maps.write(&f.about(kind)).unwrap();
            for n in [5, 6] {
                let (w, h) = up(160, 90);
                let seen = frames.read(n, w, h).unwrap();
                let is = |p: &[u8]| f32::from(p[0]) > 1.3 * f32::from(p[2]);
                let px = seen.data.chunks(3);
                let data = match kind {
                    Kind::Subject => Data::Subject(px.map(|p| if is(p) { 255 } else { 0 }).collect()),
                    Kind::Depth => Data::Depth(px.map(|p| depth_value(if is(p) { 20.0 } else { 80.0 })).collect()),
                };
                let map = Map { width: seen.width, height: seen.height, data };
                writer.put(n as u64, frames.span(n), &map).unwrap();
            }
            match kind {
                Kind::Subject => f.subject = writer.id().into(),
                Kind::Depth => f.depth = writer.id().into(),
            }
            let mut e = f.engine(&gpu);
            // (One that stands is fitted into the frame, small.)
            let scale = json!({"transform": {"scale": if side { 135 } else { 100 }}});
            let of = |own| f.project(with(scale.clone(), own));
            on_the_disc(&format!("turned {turn}, {kind:?}"), &mut e, &gpu, &of, &f.mask(kind), 5);
        }
    }
}

/// A picture that goes along with another clip's track takes its mask along: that lies on the picture,
/// wherever it is. (The mask itself can follow nothing.)
#[test]
fn a_picture_that_follows_takes_its_mask_along() {
    use splice_model::follow::{Follow, Thing, set_of};
    use splice_model::track::{Run, Sample, Samples, Target, Track, micros};
    let Some(gpu) = common::gpu() else { return };
    let f = Film::new("maps-follows");
    let (w, h) = (W as f64, H as f64);
    let sample = |i: usize| {
        let ([x, y, ..], time) = (thing(i as f64), splice_model::Time::from_secs_f64(i as f64 / 24.0).unwrap());
        Sample { time: micros(time), at: [x / w, y / h], scale: 1.0 + 0.01 * i as f64, rotation: 0.01 * i as f64 }
    };
    let path = Samples::new(&(0..FRAMES).map(sample).collect::<Vec<_>>()).unwrap();
    let runs = vec![Run { anchor: [thing(0.0)[0] / w, thing(0.0)[1] / h], path }];
    let file = splice_engine::track::print(&f.path).unwrap();
    let track =
        Track { file, scale: Some(true), rotation: Some(true), runs, moved: None, id: None, extra: Default::default() };
    let find = |_: &splice_model::schema::Media| Some(f.path.clone());
    let of = |own: Value| {
        // (The one that is followed is not seen itself.)
        let on = json!({"shape": "ellipse", "x": 25, "y": 50, "width": 20, "height": 30, "enabled": false});
        let led = with(f.clip(masks(json!([on]))), json!({"id": "led", "opacity": 0}));
        let small = json!({"track": 2, "transform": {"scale": 60, "x": 5, "y": 3}});
        let mut p = f.open(json!([led, with(f.clip(own), small)]));
        let target = Target::Mask(0);
        let i = p.clips.position("led").unwrap();
        target.of_mut(&mut p.clips.make_mut(i)).unwrap().track = Some(track.clone());
        let mut follow = Follow::of("led".into(), target, Thing { at: [0.0; 2], size: 1.0, turn: 0.0 }, true, true);
        let mut files = splice_engine::follow::Files::new(&find, None);
        follow.join(splice_engine::follow::thing_at(&p, &follow, 0, &mut files).expect("is somewhere"));
        let i = p.clips.position("c").unwrap();
        set_of(&mut p.clips.make_mut(i), None, Some(follow));
        p
    };
    let mut e = f.engine(&gpu);
    let (first, later) = (draw(&mut e, &gpu, &of(json!({})), 0), draw(&mut e, &gpu, &of(json!({})), 30));
    assert!(first != later, "it goes along");
    for kind in [Kind::Subject, Kind::Depth] {
        on_the_disc(&format!("following, {kind:?}"), &mut e, &gpu, &of, &f.mask(kind), 30);
    }
}

/// A clip of a subclip shows its file: the map of that is found, read at the right frames, and missed
/// where it is not there, above all by what hides a part.
#[test]
fn a_subclip_reads_the_map_of_its_file() {
    let Some(gpu) = common::gpu() else { return };
    let f = Film::new("maps-subclip");
    let part = |from: f64, to: f64, own: Value| {
        let sub = json!({"id": "s", "name": "a part", "src": "", "type": "video", "duration": to - from,
                         "parentMediaId": "m", "subclipIn": from, "subclipOut": to});
        let clip = with(f.clip(json!({"mediaId": "s", "in": 0.25, "duration": 0.5})), own);
        open(json!({"name": "s", "width": W, "height": H, "fps": 24, "media": [f.media(), sub], "clips": [clip]}))
    };
    let of = |own: Value| part(0.5, 1.5, own);
    let mut e = f.engine(&gpu);
    for (kind, frame) in [(Kind::Subject, 2), (Kind::Depth, 9)] {
        on_the_disc(&format!("a subclip, {kind:?}"), &mut e, &gpu, &of, &f.mask(kind), frame);
    }
    // Only the frames 18 to 29 of the file are there: those that the first of these shows.
    let half = Maps::new(f.dir.join("half"));
    let mut w = half.write(&f.about(Kind::Subject)).unwrap();
    (18..30).for_each(|n| w.put(n as u64, span(n), &map(Kind::Subject, n)).unwrap());
    let find = |m: &splice_model::schema::Media| {
        assert_eq!(m.id, *"m", "the file is asked for, not the part of it");
        Some(f.path.clone())
    };
    let hides = window(f.mask(Kind::Subject), json!({"mosaic": 20}));
    let state = |p: &Project| {
        let mask = splice_model::maps::masks(&p.clips[0]).next().unwrap().clone();
        maps::state(p, "c", &mask, &half, Some(&Content::of(&f.path).unwrap()), None)
    };
    let (there, not) = (of(hides.clone()), part(0.75, 1.75, hides));
    assert_eq!((state(&there), state(&not)), (State::Whole, State::Lacking(6)));
    assert_eq!(maps::check(&there, Some(&half), &find, (0, 12), &|| true), Ok(true));
    let refused = maps::check(&not, Some(&half), &find, (0, 12), &|| true).unwrap_err();
    assert!(refused.contains("a part at 0:00.0") && refused.contains("press"), "{refused}");
    let mut e = f.engine_with(&gpu, Some(half.clone()));
    assert!(draw_as(&mut e, &gpu, &there, 11, Strictness::Export).is_ok());
    assert_eq!(draw_as(&mut e, &gpu, &not, 11, Strictness::Export).unwrap_err(), refused, "and so does the drawing");
}

/// A nested sequence is one of the two sides of a transition, and shown in that alone: the export asks
/// for the maps of what is in it. (A sequence cannot be the picture that a wipe goes by.)
#[test]
fn both_sides_of_a_transition_need_their_maps() {
    let Some(gpu) = common::gpu() else { return };
    let f = Film::new("maps-transition");
    let ramp = f.dir.join("ramp.png");
    tm::ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "color=black:s=64x36,format=rgb24,geq=r=4*X:g=4*X:b=4*X",
        "-frames:v",
        "1",
        ramp.to_str().unwrap(),
    ]);
    let lost = with(f.mask(Kind::Subject), json!({"map": {"id": "0".repeat(32), "source": [0, 2]}}));
    let project = |mask: &Value, nest_first: bool, kind: &str, style: &Value| {
        let child = json!({"name": "inside", "width": W, "height": H, "fps": 24, "media": [f.media()],
                           "clips": [f.clip(window(mask.clone(), json!({"mosaic": 20})))]});
        let nest = json!({"id": "n", "name": "n", "src": "", "type": "video", "duration": 2, "nestedSequence": "s-n",
                          "nestedProject": child});
        let ramp =
            json!({"id": "r", "name": "r", "src": ramp, "path": ramp, "type": "video", "still": true, "duration": 5});
        let ids = if nest_first { ["n", "m"] } else { ["m", "n"] };
        let first = json!({"mediaId": ids[0], "duration": 1, "in": 0.5});
        let next = json!({"id": "d", "mediaId": ids[1], "start": 1, "duration": 1, "in": 0.5, "transition": kind,
                          "transitionStyle": style, "transitionDuration": 0.5, "transitionBefore": 0.25});
        open(json!({"name": "top", "width": W, "height": H, "fps": 24, "media": [f.media(), nest, ramp],
                    "clips": [f.clip(first), f.clip(next)]}))
    };
    let mut e = f.engine(&gpu);
    for (kind, style) in [
        ("wipe", json!({"motion": "luma", "picture": "r"})),
        ("wipe", json!({"motion": "iris"})),
        ("wipe", json!({"motion": "push"})),
        ("dissolve", json!({"motion": "blur"})),
        ("dissolve", json!({"motion": "whip"})),
        ("dissolve", json!({"motion": "film"})),
    ] {
        for nest_first in [true, false] {
            let what = format!("{kind} {style}, the nest first: {nest_first}");
            // Six frames each: the outgoing side after its end, the incoming one before its start.
            let within = if nest_first { (24, 30) } else { (18, 24) };
            let away = if nest_first { (30, 48) } else { (0, 18) };
            let check =
                |p: &Project, frames| maps::check(p, Some(&f.maps), &|_| Some(f.path.clone()), frames, &|| true);
            let whole = project(&f.mask(Kind::Subject), nest_first, kind, &style);
            assert_eq!(check(&whole, within), Ok(true), "{what}");
            let gone = project(&lost, nest_first, kind, &style);
            let refused = check(&gone, within).unwrap_err();
            assert!(refused.contains("clip.mov at 0:00.0") && refused.contains(LACKS), "{what}: {refused}");
            assert_eq!(check(&gone, away), Ok(true), "{what}: it is not seen there");
            let frame = within.0 + 2;
            assert!(draw_as(&mut e, &gpu, &whole, frame, Strictness::Export).is_ok(), "{what}");
            assert!(draw_as(&mut e, &gpu, &gone, frame, Strictness::Export).is_err(), "{what}");
        }
    }
}

/// Nobody can say that a map is of a file that cannot be read: an export does not guess.
#[test]
fn an_export_needs_to_know_whose_file_it_is() {
    let f = Film::new("maps-unread");
    let p = f.project(masks(json!([f.mask(Kind::Depth)])));
    for find in [None, Some(f.dir.join("not there.mov"))] {
        let e = maps::check(&p, Some(&f.maps), &|_| find.clone(), (0, 48), &|| true).unwrap_err();
        assert!(e.contains("cannot be read"), "{e}");
    }
    assert_eq!(maps::check(&p, Some(&f.maps), &|_| Some(f.path.clone()), (0, 48), &|| true).map(|_| ()), Ok(()));
}

/// The background is blurred and the disc before it does not glow into it, by either kind, in the
/// monitor and in the export; and what draws that is made ahead of it.
#[test]
fn a_blurred_background_has_no_glow_round_the_thing() {
    let Some(gpu) = common::gpu() else { return };
    let film = Film::new("maps-glow");
    let looks = |kind, blur: f64| {
        let mut w = window(film.mask(kind), json!({"blur": blur}));
        w["color"]["secondaries"][0]["invert"] = json!(true);
        film.project(w)
    };
    // (First: what is drawn later makes the same pipelines.)
    let mut e = film.engine(&gpu);
    e.set_waits(false);
    let p = ValidProject::check(looks(Kind::Subject, 5.0)).unwrap();
    let options = VideoOptions { hw: HwPreference::Software, ..Default::default() };
    let frame = VideoDecoder::open(&film.path, &options).unwrap().seek_frame(0).unwrap();
    e.know(&film.path, Shape::of(&frame));
    let mut walk = Walk::default();
    walk.follow(&p, Time::ZERO, ((W as u32, H as u32), 0));
    while walk.step(&mut e, &gpu) {}
    let since = std::time::Instant::now();
    while gpu.pipelines().1 > 0 {
        assert!(since.elapsed().as_secs() < 240, "pipelines are not made");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let into = Compositor::target(&gpu, W as u32, H as u32).unwrap();
    let drawn = e.render(&gpu, &p, &SequenceId::Main, p.frame_rate.frames(6), &into);
    assert!(!matches!(drawn, Err(EngineError::Preparing)), "a frame waits for a pipeline");
    drawn.expect("draws");

    // The redness of the ground some pixels from the disc.
    let red = |px: &Px, n: i64, far: std::ops::Range<f64>| {
        let at = thing(n as f64);
        let away = |i: usize| ((i % W) as f64 - at[0]).hypot((i / W) as f64 - at[1]) - RADIUS;
        let ring: Vec<_> = (0..px.len()).filter(|i| far.contains(&away(*i))).map(|i| px[i]).collect();
        ring.iter().map(|p| p[0] / p[2]).sum::<f32>() / ring.len() as f32
    };
    for kind in [Kind::Subject, Kind::Depth] {
        let mut e = film.engine(&gpu);
        for n in [6, 30] {
            let px = draw(&mut e, &gpu, &looks(kind, 5.0), n);
            let (beside, far) = (red(&px, n, 4.0..10.0), red(&px, n, 40.0..60.0));
            // (A quarter more with the plain blur.)
            assert!((beside - far).abs() < 0.05, "{kind:?}, frame {n}: {beside} beside it, {far} away from it");
        }
    }
}

/// A background is blurred for its look in a nested sequence too, and not as what is to be hidden.
#[test]
fn a_blurred_background_is_the_same_in_a_nested_sequence() {
    let Some(gpu) = common::gpu() else { return };
    let f = Film::new("maps-ground-nested");
    let mut e = f.engine(&gpu);
    let of = |mask: Value, blur: f64| f.project(window(mask, json!({ "blur": blur })));
    let depth = |far: f64| with(f.mask(Kind::Depth), json!({"near": 40, "far": far}));
    // (With a far end that is not open it takes the same, as a thing between two depths: to hide it.)
    let (ground, hidden) = (of(depth(100.0), 8.0), of(depth(99.9), 8.0));
    nested::is_the_same(&mut e, &gpu, (&ground, &hidden), "a depth's background");
    let turned = with(f.mask(Kind::Subject), json!({"invert": true}));
    let bare = f.project(json!({}));
    nested::is_the_same(&mut e, &gpu, (&of(turned, 8.0), &bare), "a subject's background");
    let outside = with(depth(99.0), json!({"invert": true}));
    nested::is_the_same(&mut e, &gpu, (&of(outside, 8.0), &bare), "outside two distances");
}

/// Pinned by its corners, or standing in the scene of footage below: the map lies on the clip's own
/// picture, before the perspective and that footage's lens.
#[test]
fn seen_through_a_perspective_it_lies_on_the_thing() {
    use splice_model::camera::{Camera, Path, Placed, Point, Points, Shot};
    let Some(gpu) = common::gpu() else { return };
    let f = Film::new("maps-perspective");
    let shot = |i: usize| Shot {
        time: i as i64 * 1_000_000 / 24,
        turn: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
        at: [0.02 * i as f64, 0.0, 0.0],
        focal: 1.0,
    };
    let camera = Camera {
        id: "beef".into(),
        file: splice_engine::track::print(&f.path).unwrap(),
        turns: None,
        zooms: None,
        tripod: None,
        lens: None,
        aspect: W as f64 / H as f64,
        bend: -0.1,
        error: 0.2,
        fits: 99.0,
        floor: None,
        path: Path::new(&(0..FRAMES).map(shot).collect::<Vec<_>>()).unwrap(),
        points: Points::new(&[Point { at: [0.0, 0.0, 5.0], seen: (0, 1) }]).unwrap(),
        extra: Default::default(),
    };
    let placed = Placed {
        camera: "beef".into(),
        position: [0.2, 0.1, 6.0],
        rotation: [8.0, 40.0, 5.0],
        size: 6.0,
        anchor: [0.5, 0.5],
        extra: Default::default(),
    };
    let pinned = json!({"cornerPin": {"x1": 12, "y1": 9, "x2": -6, "y2": 20, "x3": -14, "y3": -8, "x4": 5, "y4": -3},
        "transform": {"scale": 95, "x": 2, "y": 1, "rotation": 4}});
    let stands = |own: Value| {
        let mut p = f.open(json!([
            with(f.clip(json!({})), json!({"id": "film", "opacity": 0})),
            with(f.clip(own), json!({"track": 2}))
        ]));
        let mut of = |id: &str, change: &dyn Fn(&mut splice_model::schema::Clip)| {
            let i = p.clips.position(id).unwrap();
            change(&mut p.clips.make_mut(i));
        };
        of("film", &|c| c.camera = Some(Arc::new(camera.clone())));
        of("c", &|c| c.placed = Some(placed.clone()));
        p
    };
    let mut e = f.engine(&gpu);
    let flat = draw(&mut e, &gpu, &f.project(json!({})), 17);
    for (what, of) in [
        ("pinned", &(|own| f.project(with(pinned.clone(), own))) as &dyn Fn(Value) -> Project),
        ("in a scene", &stands),
    ] {
        assert!(draw(&mut e, &gpu, &of(json!({})), 17) != flat, "{what}: it is seen through a perspective");
        for (kind, frame) in [(Kind::Subject, 3), (Kind::Depth, 17)] {
            on_the_disc(&format!("{what}, {kind:?}"), &mut e, &gpu, of, &f.mask(kind), frame);
        }
    }
}
/// A map that its maker made with another version is out of date, whichever kind it is and whichever
/// version is the later, and so is one of a maker that nobody knows: no export takes it, and the monitor
/// says what it shows.
#[test]
fn a_map_of_another_version_is_out_of_date() {
    let Some(gpu) = common::gpu() else { return };
    let f = Film::new("maps-version");
    let mut e = f.engine(&gpu);
    let file = Content::of(&f.path).unwrap();
    let others = [None, Some((0, "another")), Some((1, "")), Some((-1, ""))];
    for (kind, other) in [Kind::Subject, Kind::Depth].iter().flat_map(|k| others.map(|o| (*k, o))) {
        let clicks = clicks();
        let of = if kind == Kind::Depth { Of::Depth } else { Of::Subject(&clicks) };
        let (by, now) = kind.maker();
        let about = other.map_or_else(
            || About::now(of, &file),
            |(more, name)| About::new(of, &format!("{by}{name}"), now.strict_add_signed(more), &file),
        );
        let mut w = f.maps.write(&about).unwrap();
        (0..FRAMES).for_each(|n| w.put(n as u64, span(n), &map(kind, n)).unwrap());
        let mut mask = f.mask(kind);
        mask["map"]["id"] = about.id().into();
        for p in [f.project(masks(json!([mask]))), f.project(window(mask, json!({"mosaic": 20})))] {
            let m = splice_model::maps::masks(&p.clips[0]).next().unwrap().clone();
            let state = maps::state(&p, "c", &m, &f.maps, Some(&file), None);
            let check = maps::check(&p, Some(&f.maps), &|_| Some(f.path.clone()), (0, 48), &|| true);
            let said = told(&mut e, &gpu, &p, 5).1;
            if other.is_none() {
                assert_eq!((state, check, said.len()), (State::Whole, Ok(true), 0));
                continue;
            }
            assert_eq!(state, State::OtherVersion);
            let refused = check.unwrap_err();
            let says = format!("was worked out by another version of Splice: press {}", kind.button());
            assert!(refused.contains(&says), "{refused}");
            assert_eq!(draw_as(&mut e, &gpu, &p, 5, Strictness::Export).unwrap_err(), refused);
            assert!(said.len() == 1 && said[0].contains("the old one is shown"), "{said:?}");
        }
    }
}

/// Where something was lost an export asks, unless it is on the short list of what is harmless. (What of
/// these is seen in the picture: the application's tests.)
#[test]
fn an_export_asks_unless_nothing_hidden_can_appear() {
    use splice_engine::subject::uncovered;
    let f = Film::new("maps-asks");
    // Two things: the second is lost from frame 30 on, the first from 40.
    let mut two = clicks();
    two.push(splice_model::maps::Click { x: 70.0, object: 1, ..two[0].clone() });
    let about = About::now(Of::Subject(&two), &Content::of(&f.path).unwrap());
    let mut w = f.maps.write(&about).unwrap();
    for n in 0..FRAMES {
        let lost = 2 * u8::from(n >= 30) + u8::from(n >= 40);
        w.put_found(n as u64, span(n), &map(Kind::Subject, n), lost).unwrap();
    }
    let mask = json!({"shape": "subject", "map": {"id": about.id(), "source": [0, 2]}, "clicks": two});
    let m = |more: Value| with(mask.clone(), more);
    let asks = |p: &Project| uncovered(p, &f.maps, (0, 48)).iter().map(|u| u.frames).sum::<usize>();
    let one = |clip: Value| asks(&f.project(clip));
    let keys = |of: &str, values: &[f64]| {
        let all: Vec<Value> = values.iter().enumerate().map(|(i, v)| json!({"time": i, "value": v})).collect();
        json!({"keyframes": {of: all}})
    };
    let own = |more: Value| masks(json!([m(more)]));
    let hides = || window(mask.clone(), json!({"mosaic": 12}));
    let colour = |correction: Value| window(mask.clone(), correction);
    // (The second takes a range of what the first leaves.)
    let both = |first: Value, then: Value| {
        let range = json!({"hue": {"low": 100, "high": 180}});
        json!({"color": {"secondaries": [{"id": 4, "window": mask, "correction": first},
                                         {"id": 5, "qualifier": range, "correction": then}]}})
    };
    let grade = |s: Value| json!({"color": {"secondaries": [with(json!({"id": 4, "window": mask}), s)]}});

    let harmless = [
        ("cut out", own(json!({}))),
        ("its mask switched off", own(json!({"invert": true, "enabled": false}))),
        ("the effects bypassed", json!({"effects": {"bypass": true, "masks": [m(json!({"invert": true}))]}})),
        ("the clip switched off", with(own(json!({"invert": true})), json!({"enabled": false}))),
        ("the correction switched off", grade(json!({"enabled": false, "correction": {"mosaic": 12}}))),
        ("no opacity", own(json!({"invert": true, "opacity": 0}))),
        ("only keys of none", with(own(json!({"invert": true})), keys("mask.0.opacity", &[0.0, 0.0]))),
        ("a window without opacity", window(m(json!({"opacity": 0})), json!({"mosaic": 12}))),
        ("a window with keys of none", with(hides(), keys("secondary.4.window.opacity", &[0.0, 0.0]))),
        ("a correction that does nothing", grade(json!({}))),
        ("a colder one", colour(json!({"temperature": -40, "saturation": 0, "exposure": 0.7, "contrast": 120}))),
        ("a turned one", grade(json!({"invert": true, "correction": {"exposure": -1, "hue": 90}}))),
        ("its wheels", colour(json!({"lift": [0.0, 0.0, 0.0, 0.1], "gain": [1.1, 1, 1, 1]}))),
        ("its saturation keyed", with(colour(json!({})), keys("secondary.4.saturation", &[0.0, 150.0]))),
        ("a mosaic whose keys are 0", with(hides(), keys("secondary.4.mosaic", &[0.0, 0.0]))),
        ("an exposure whose keys do little", with(colour(json!({})), keys("secondary.4.exposure", &[0.0, 1.0]))),
        ("a contrast whose keys do nothing", with(colour(json!({})), keys("secondary.4.contrast", &[100.0, 100.0]))),
        ("a colour's window keyed", with(colour(json!({"hue": 9})), keys("secondary.4.window.opacity", &[0.0, 50.0]))),
    ];
    for (what, clip) in harmless {
        assert_eq!(one(clip), 0, "{what}");
    }
    let can_hide = [
        ("taken away", own(json!({"invert": true}))),
        ("a mosaic", hides()),
        ("a turned blur", grade(json!({"invert": true, "correction": {"blur": 5}}))),
        ("a mosaic that comes", with(colour(json!({})), keys("secondary.4.mosaic", &[0.0, 12.0]))),
        ("a blur that comes", with(colour(json!({"blur": 0})), keys("secondary.4.blur", &[0.0, 12.0]))),
        ("a mosaic that goes", with(hides(), keys("secondary.4.mosaic", &[12.0, 0.0]))),
        ("fading in", with(own(json!({"invert": true, "opacity": 0})), keys("mask.0.opacity", &[0.0, 100.0]))),
        (
            "a window fading in",
            with(
                window(m(json!({"opacity": 0})), json!({"mosaic": 12})),
                keys("secondary.4.window.opacity", &[0.0, 100.0]),
            ),
        ),
        ("all one grey", colour(json!({"contrast": 0}))),
        ("all black", colour(json!({"gain": [0, 0, 0, 1]}))),
        ("all white", colour(json!({"exposure": 4}))),
        ("keyed to black", with(colour(json!({})), keys("secondary.4.exposure", &[0.0, -4.0]))),
        ("dark together", both(json!({"exposure": -1.9}), json!({"exposure": -1.9}))),
        ("a range of the new colour hidden", both(json!({"hue": 120}), json!({"mosaic": 16}))),
        (
            "and one that is hidden at a key",
            with(both(json!({"hue": 120}), json!({})), keys("secondary.5.blur", &[0.0, 9.0])),
        ),
        (
            "the new colour keyed out",
            with(colour(json!({"hue": 120})), json!({"effects": {"key": {"color": "#00ff00"}}})),
        ),
        (
            "the new brightness keyed out",
            with(colour(json!({"exposure": 1})), json!({"finish": {"lumaKey": {"high": 60}}})),
        ),
        ("what is not known yet", colour(json!({"smear": 3}))),
        ("a mask of which that is so", own(json!({"smear": 3}))),
    ];
    for (what, clip) in can_hide {
        assert_eq!(one(clip), 18, "{what}");
    }

    // The clip's own mask, over what shows the same film.
    let place = |id: &str, track: u32, start: f64, more: Value| {
        with(f.clip(more), json!({"id": id, "track": track, "start": start}))
    };
    let above = || place("a", 2, 0.0, own(json!({})));
    let over = |below: Value| asks(&f.open(json!([above(), below])));
    assert_eq!(over(place("b", 1, 0.0, json!({}))), 18);
    assert_eq!(over(place("b", 1, 1.5, json!({"duration": 0.5}))), 12, "from frame 36 on");
    assert_eq!(over(place("b", 1, 0.0, json!({"duration": 1}))), 0, "it is over when the thing is lost");
    assert_eq!(over(place("b", 1, 0.0, json!({"enabled": false}))), 0);
    assert_eq!(over(place("b", 3, 0.0, json!({}))), 0, "that is seen anyway");
    assert_eq!(over(place("b", 3, 0.0, json!({"effects": {"blend": "difference"}}))), 18, "it was dark over itself");
    // On one track: the clip before it is under a wipe's edge.
    let wiped = |kind: &str| {
        let next = json!({"start": 1, "duration": 1, "in": 1, "transition": kind, "transitionDuration": 0.5});
        asks(&f.open(json!([place("b", 2, 0.0, json!({"duration": 1})), with(above(), next)])))
    };
    assert_eq!([wiped("wipe"), wiped("none")], [6, 0], "frames 30 to 35");
    // An adjustment layer above it that takes a range of what a correction leaves.
    let layered = |track: u32, start: f64, correction: Value| {
        let layer = json!({"id": "l", "name": "l", "src": "", "type": "video", "duration": 9, "adjustment": true});
        let does =
            json!({"mediaId": "l", "duration": 1, "color": {"secondaries": [{"id": 1, "correction": correction}]}});
        let clips = json!([place("a", 2, 0.0, colour(json!({"hue": 120}))), place("y", track, start, does)]);
        asks(&open(
            json!({"name": "s", "width": W, "height": H, "fps": 24, "media": [f.media(), layer], "clips": clips}),
        ))
    };
    let mosaic = || json!({"mosaic": 16});
    assert_eq!([layered(3, 0.5, mosaic()), layered(1, 0.5, mosaic())], [18, 0]);
    assert_eq!([layered(3, 2.5, mosaic()), layered(3, 0.5, json!({"hue": 9}))], [0, 0]);
    // (Another item of the bins that is the same file, and one that is another.)
    let of = |other: Value| {
        let below = place("b", 1, 0.0, json!({"mediaId": "o"}));
        let media = with(with(f.media(), json!({"id": "o"})), other);
        asks(&open(
            json!({"name": "s", "width": W, "height": H, "fps": 24, "media": [f.media(), media], "clips": [above(), below]}),
        ))
    };
    assert_eq!(of(json!({"name": "again"})), 18);
    assert_eq!(of(json!({"src": "other.mov", "path": "other.mov"})), 0);
    // (The same under another spelling, and under one that is of another system, where no file is.)
    let (path, copy) = (f.path.to_str().unwrap(), f.dir.join("copy.mov"));
    let dotted = path.replace("/clip.mov", "/./clip.mov");
    assert_eq!(of(json!({"src": dotted, "path": dotted})), 18);
    assert_eq!(of(json!({"src": "C:\\cards\\Clip.mov", "path": "C:\\cards\\Clip.mov"})), 18);
    std::fs::write(&copy, "another film").unwrap();
    assert_eq!(of(json!({"src": copy, "path": copy})), 0);
    assert_eq!(of(json!({"src": "", "path": "", "offline": true})), 18, "nobody knows what it shows");
    // In a nested sequence: the film below in it, below it, or neither.
    let nest = |inside: Value, outside: Value| {
        let child =
            json!({"name": "inside", "width": W, "height": H, "fps": 24, "media": [f.media()], "clips": inside});
        let nest = json!({"id": "n", "name": "n", "src": "", "type": "video", "duration": 2, "nestedSequence": "s-n",
                          "nestedProject": child});
        open(json!({"name": "top", "width": W, "height": H, "fps": 24, "media": [f.media(), nest], "clips": outside}))
    };
    let nested = |track: u32| place("x", track, 0.0, json!({"mediaId": "n"}));
    let plain = || place("b", 1, 0.0, json!({}));
    assert_eq!(asks(&nest(json!([above(), plain()]), json!([nested(1)]))), 18);
    assert_eq!(asks(&nest(json!([above()]), json!([nested(2), plain()]))), 18);
    assert_eq!(asks(&nest(json!([above()]), json!([nested(2)]))), 0);
    // (Nested twice it is asked about in both places, and said once.)
    let twice = nest(json!([place("a", 1, 0.0, hides())]), json!([nested(1), with(nested(2), json!({"id": "z"}))]));
    let all = uncovered(&twice, &f.maps, (0, 48));
    assert_eq!((all.len(), splice_engine::subject::told(&all).matches("was not found").count()), (2, 1));
    assert_eq!(asks(&nest(json!([plain()]), json!([above(), nested(1)]))), 18);
    // What is done to the nest reaches what is in it.
    let turned = || json!([place("a", 1, 0.0, colour(json!({"hue": 120})))]);
    let outside = |more: Value| json!([with(nested(1), more)]);
    assert_eq!(asks(&nest(turned(), outside(json!({})))), 0);
    let does = json!({"color": {"secondaries": [{"id": 1, "correction": {"mosaic": 16}}]}});
    assert_eq!(asks(&nest(turned(), outside(does))), 18);

    // A multicam clip shows one of its angles: a nested sequence, or the film.
    let angles = |inside: Value, shows: u32, more: Value| {
        let child =
            json!({"name": "inside", "width": W, "height": H, "fps": 24, "media": [f.media()], "clips": inside});
        let nest = json!({"id": "n", "name": "n", "src": "", "type": "video", "duration": 2, "nestedSequence": "s-n",
                          "nestedProject": child});
        // (An item as it was made before: a copy of its first angle's, the nested sequence and all.)
        let of = json!({"angles": [{"mediaId": "n", "duration": 2}, {"mediaId": "m", "duration": 2}]});
        let cam = with(nest.clone(), json!({"id": "cam", "multicam": of}));
        let mut clips = vec![place("x", 1, 0.0, json!({"mediaId": "cam", "multicamAngle": shows}))];
        clips.extend(more.as_array().unwrap().iter().cloned());
        let media = json!([f.media(), nest, cam]);
        asks(&open(json!({"name": "top", "width": W, "height": H, "fps": 24, "media": media, "clips": clips})))
    };
    let other = || json!([place("b", 1, 0.0, json!({"enabled": false}))]);
    let hidden = || json!([place("a", 1, 0.0, hides())]);
    assert_eq!([angles(hidden(), 0, json!([])), angles(hidden(), 1, json!([]))], [18, 0]);
    assert_eq!([angles(other(), 0, json!([above()])), angles(other(), 1, json!([above()]))], [0, 18]);

    // A picture file is the same all through its clip, wherever that begins.
    let still = f.dir.join("still.png");
    tm::ffmpeg(&["-i", f.path.to_str().unwrap(), "-frames:v", "1", still.to_str().unwrap()]);
    let about = About::now(Of::Subject(&two), &Content::of(&still).unwrap());
    let always = Span { from: splice_model::Time::MIN, to: splice_model::Time::MAX };
    f.maps.write(&about).unwrap().put_found(0, always, &map(Kind::Subject, 0), 1).unwrap();
    let cut = with(mask.clone(), json!({"map": {"id": about.id(), "source": [0, 0]}}));
    let from = |start: f64| {
        let at = |id: &str, track: u32, more: Value| place(id, track, start, with(json!({"mediaId": "p"}), more));
        let clips = json!([at("b", 1, json!({})), at("a", 2, masks(json!([cut])))]);
        let photo = json!({"id": "p", "name": "p", "src": still, "path": still, "type": "video", "duration": 5});
        open(json!({"name": "s", "width": W, "height": H, "fps": 24, "media": [photo], "clips": clips}))
    };
    for (start, first) in [(0.0, 0), (0.5, 12)] {
        let u = uncovered(&from(start), &f.maps, (0, 40));
        let what: Vec<_> = (first..40).map(|n| (n, 1)).collect();
        assert_eq!((u.len(), &u[0].what, u[0].frames), (1, &what, what.len()));
        assert!(u[0].at.starts_with(&format!("00:00:00:{first:02} to 00:00:01:15")), "{}", u[0].at);
    }

    // A yes to one of the things is not to the other that is lost in the same frame.
    let p = f.project(hides());
    let all = uncovered(&p, &f.maps, (0, 48));
    assert_eq!((all[0].what[0], all[0].what[17]), ((30, 2), (47, 3)));
    f.maps.agree(&all[0].map, &all[0].place, &all[0].what.iter().map(|w| (w.0, 2)).collect::<Vec<_>>()).unwrap();
    let rest = uncovered(&p, &f.maps, (0, 48));
    assert_eq!((rest.len(), rest[0].frames, rest[0].what[0]), (1, 8, (40, 3)));
    f.maps.agree(&rest[0].map, &rest[0].place, &rest[0].what).unwrap();
    assert_eq!(uncovered(&p, &f.maps, (0, 48)), vec![]);
    // Nor to the same when anything was changed that is drawn while it is: on the clip, below it, above it.
    let two = |more: Value, below: Value, top: Value| {
        f.open(json!([
            place("a", 2, 0.0, with(own(json!({"invert": true})), more)),
            place("b", 1, 0.5, below),
            place("d", 3, 0.5, top)
        ]))
    };
    let none = || json!({});
    let p = two(none(), none(), none());
    uncovered(&p, &f.maps, (0, 48)).iter().for_each(|u| f.maps.agree(&u.map, &u.place, &u.what).unwrap());
    assert_eq!(asks(&p), 0);
    let less = || json!({"opacity": 50});
    for (what, p) in [
        ("it", two(less(), none(), none())),
        ("below", two(none(), less(), none())),
        ("above", two(none(), none(), less())),
    ] {
        assert_eq!(asks(&p), 18, "{what}");
    }
}

/// A depth mask on the clip of a magic mask does not make it harmless that the thing was lost. What the depth
/// hides by itself stays hidden; what it hides by the colour that the magic mask has given it does not.
#[test]
fn depth_beside_a_magic_mask_does_not_keep_an_export_from_asking() {
    let Some(gpu) = common::gpu() else { return };
    let f = Film::new("maps-depth-and-lost");
    // Lost from frame 30 on, and nothing is taken then.
    let about = f.about(Kind::Subject);
    let mut w = f.maps.write(&about).unwrap();
    for n in 0..FRAMES {
        let mut m = map(Kind::Subject, n);
        if let (Data::Subject(d), true) = (&mut m.data, n >= 30) {
            d.fill(0);
        }
        w.put_found(n as u64, span(n), &m, u8::from(n >= 30)).unwrap();
    }
    let (thing, depth) = (f.mask(Kind::Subject), f.mask(Kind::Depth));
    let asks = |p: &Project| {
        let all = splice_engine::subject::uncovered(p, &f.maps, (0, 48));
        assert_eq!(all.is_empty(), maps::check(p, Some(&f.maps), &|_| Some(f.path.clone()), (0, 48), &|| true).is_ok());
        all.iter().map(|u| u.frames).sum::<usize>()
    };
    let corrections = |list: Value| f.project(json!({"color": {"secondaries": list}}));
    let green = json!({"id": 1, "window": thing, "correction": {"hue": 100}});
    let away = with(thing.clone(), json!({"invert": true}));
    let beside = |list: Value| f.project(with(masks(json!([depth])), json!({"color": {"secondaries": list}})));

    assert_eq!(asks(&f.project(masks(json!([away, depth])))), 18, "taken away, with a depth mask beside it");
    assert_eq!(asks(&f.project(masks(json!([depth, away])))), 18);
    let hides = json!({"id": 1, "window": thing, "correction": {"mosaic": 12}});
    let by_depth = json!({"id": 2, "window": depth, "invert": true, "correction": {"blur": 5}});
    assert_eq!(asks(&corrections(json!([hides, by_depth]))), 18, "what is behind is blurred as well");
    assert_eq!(asks(&beside(json!([hides]))), 18);

    // The depth hides the disc whether it was found or not. (It asks all the same: whatever can hide beside a
    // magic mask that only changes colours is taken for something that goes by them.)
    let by_depth = json!({"id": 2, "window": depth, "correction": {"mosaic": 12}});
    let p = corrections(json!([green, by_depth]));
    assert_eq!(asks(&p), 18);
    // And here only what is green of what is near: nothing, once the disc was lost.
    let q = json!({"hue": {"low": 60, "high": 200, "soft": 10}, "saturation": {"low": 20, "high": 100}});
    let by_colour = with(by_depth, json!({"qualifier": q}));
    let bare = corrections(json!([green]));
    // The same on an adjustment layer above the clip.
    let layer = json!({"id": "l", "name": "l", "src": "", "type": "video", "duration": 5, "adjustment": true});
    let clips = json!([
        f.clip(json!({"color": {"secondaries": [green]}})),
        with(
            f.clip(json!({"color": {"secondaries": [{"id": 1, "qualifier": q, "correction": {"mosaic": 12}}]}})),
            json!({"id": "a", "track": 2, "mediaId": "l"})
        )
    ]);
    let above =
        open(json!({"name": "s", "width": W, "height": H, "fps": 24, "media": [f.media(), layer], "clips": clips}));
    let mut e = f.engine(&gpu);
    let mut hidden = |p: &Project, n: i64| {
        let [a, b] = [p, &bare].map(|p| draw_as(&mut e, &gpu, p, n, Strictness::Monitor).unwrap());
        (0..a.len()).filter(|i| !same(&a[*i], &b[*i], 0.02)).count()
    };
    for p in [corrections(json!([green, by_colour])), above] {
        assert!(hidden(&p, 20) > 500, "a mosaic on the green disc");
        assert_eq!(hidden(&p, 40), 0, "and none when it is not green");
        assert_eq!(asks(&p), 18);
    }
    let between = json!({"id": 3, "correction": {"exposure": 0.1}});
    assert_eq!(asks(&corrections(json!([green, between, by_colour]))), 18, "nor with another one between them");
}

/// Another window fits the depths while this one exports: every frame is made from what was there when the export
/// began, and the monitor shows the new ones. Where the old ones are taken away the export ends.
#[test]
fn an_export_keeps_to_what_was_there_when_it_began() {
    let Some(gpu) = common::gpu() else { return };
    let f = Film::new("maps-export-began");
    let p = f.project(masks(json!([f.mask(Kind::Depth)])));
    let mut e = f.engine(&gpu);
    // Everything is far away: the mask takes nothing.
    let (root, about) = (f.maps.root().to_path_buf(), f.about(Kind::Depth));
    let fit = move || {
        let mut to = Maps::new(&root).write(&about).unwrap();
        let mut all = to.apart().unwrap();
        for n in 0..FRAMES {
            let old = map(Kind::Depth, n);
            let Data::Depth(d) = &old.data else { panic!("not a depth") };
            let data = Data::Depth(d.iter().map(|_| depth_value(90.0)).collect());
            all.put(n as u64, span(n), &Map { data, ..old }).unwrap();
        }
        to.join(all).unwrap();
        to
    };
    // The frames it writes, and what the same engine shows after it.
    let mut export = |name: &str, then: Box<dyn FnOnce()>| {
        let mut then = Some(then);
        let progress = move |n, _| {
            if let Some(then) = then.take_if(|_| n == 8) {
                then();
                // (A look at the folder is good for a second.)
                std::thread::sleep(std::time::Duration::from_millis(1100));
            }
            splice_engine::ExportControl::Continue
        };
        let codec = splice_engine::encode::VideoCodec::parse("ffv1_444").unwrap();
        let options = ExportOptions { progress: Some(Box::new(progress)), ..ExportOptions::picture(codec) };
        let out = f.dir.join(format!("{name}.mkv"));
        splice_engine::export::export(&mut e, &gpu, &p, &out, options).map_err(|e| e.to_string())?;
        let sums = tm::ffmpeg_output(&["-i", &out.display().to_string(), "-f", "framemd5", "-"]);
        let shown = many(&draw_as(&mut e, &gpu, &p, 20, Strictness::Monitor).unwrap(), orange);
        Ok::<_, String>((String::from_utf8(sums).unwrap(), shown))
    };
    let (alone, shown) = export("alone", Box::new(|| ())).unwrap();
    assert!(shown > 100 && alone.lines().filter(|l| !l.starts_with('#')).count() == 48, "{shown}: {alone}");
    let again = fit.clone();
    let (beside, shown) = export("beside", Box::new(move || drop(again()))).unwrap();
    assert!(beside == alone, "some of its frames are made from the new ones");
    assert_eq!(shown, 0, "the monitor");
    let made = fit();
    let refused = export("taken-back", Box::new(move || made.forget().unwrap())).unwrap_err();
    assert!(refused.contains(LACKS) && !f.dir.join("taken-back.mkv").exists(), "{refused}");
}
