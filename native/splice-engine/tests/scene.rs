//! Things placed in a tracked scene: where they are drawn, by the pixels, against the same camera
//! worked out here.

mod common;
#[path = "common/nested.rs"]
mod nested;

use std::path::PathBuf;
use std::sync::Arc;

use serde_json::{Value, json};
use splice_engine::plan::{Content, FramePlan, Strictness, plan_frame};
use splice_engine::scene::{ABOVE, AWAY, BENT, FOLDED, GONE, UNKNOWN, folded, footage_maps, lost, lost_within, rests};
use splice_engine::stabilize::{self, Motion, Stabilizer, Store};
use splice_engine::{Engine, EngineOptions, track};
use splice_model::camera::{Camera, Path, Placed, Point, Points, Shot};
use splice_model::edit::Ids;
use splice_model::edit::ops::{Ctx, split};
use splice_model::schema::Clip;
use splice_model::space::{dot, sub, times, transposed, turn, turned};
use splice_model::{Project, Time, ValidProject};
use splice_render::Gpu;
use splice_testmedia as tm;

/// The sequence, and the footage's pictures: another shape, so that they are fitted.
const W: f64 = 640.0;
const H: f64 = 360.0;
const FILM: (f64, f64) = (320.0, 240.0);
const FRAMES: usize = 72;
const BEND: f64 = -0.08;

/// The camera of a frame of the film: it goes sideways and nearer, and looks about.
fn shot(i: usize) -> Shot {
    let t = i as f64 / 24.0;
    let time = splice_model::track::micros(Time::from_secs_f64(t).unwrap());
    Shot { time, turn: turn([0.25 + 0.05 * t, -0.1 * t, 0.06 * t]), at: [0.5 * t, -0.1 * t, 0.7 * t], focal: 0.9 }
}

fn camera(file: String, frames: std::ops::Range<usize>) -> Camera {
    let seen = (0, 3_000_000);
    Camera {
        id: "beef".into(),
        file,
        turns: None,
        zooms: None,
        tripod: None,
        lens: None,
        aspect: FILM.0 / FILM.1,
        bend: BEND,
        error: 0.3,
        fits: 98.0,
        floor: Some(true),
        path: Path::new(&frames.map(shot).collect::<Vec<_>>()).unwrap(),
        points: Points::new(&[Point { at: [0.0, 2.0, 6.0], seen }]).unwrap(),
        extra: Default::default(),
    }
}

/// Flat on a floor two units below, and one that stands turned.
fn lies() -> Placed {
    Placed {
        camera: "beef".into(),
        position: [0.4, 2.0, 7.0],
        rotation: [-90.0, 20.0, 0.0],
        size: 6.0,
        anchor: [0.5, 0.5],
        extra: Default::default(),
    }
}

fn stands() -> Placed {
    Placed { position: [-0.5, 0.6, 6.0], rotation: [0.0, 35.0, 5.0], size: 5.0, anchor: [0.4, 0.6], ..lies() }
}

struct Set {
    dir: PathBuf,
    film: PathBuf,
}

impl Set {
    fn new(name: &str) -> Set {
        let dir = tm::scratch(name);
        let (film, bar) = (dir.join("film.mkv"), dir.join("bar.png"));
        let black = format!("color=black:s={}x{}:r=24:d=3", FILM.0, FILM.1);
        tm::ffmpeg(&["-f", "lavfi", "-i", &black, "-c:v", "ffv1", film.to_str().unwrap()]);
        // A red bar, 240 by 100, in the middle of a picture that is clear otherwise.
        let bar_of = format!(
            "nullsrc=s={W}x{H}:d=1,format=rgba,geq=r=255:g=0:b=0:a='255*lte(abs(X+.5-{W}/2),120)*lte(abs(Y+.5-{H}/2),50)'"
        );
        tm::ffmpeg(&["-f", "lavfi", "-i", &bar_of, "-frames:v", "1", bar.to_str().unwrap()]);
        Set { dir, film }
    }

    /// The film for two seconds from its half second on, and the bar over all of it.
    fn project(&self, film: Value, placed: Placed) -> Project {
        let mut camera_clip =
            json!({"id": "c", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 2, "in": 0.5});
        camera_clip.as_object_mut().unwrap().extend(film.as_object().unwrap().clone());
        let bar = json!({"id": "t", "mediaId": "b", "type": "video", "track": 2, "start": 0, "duration": 2, "in": 0});
        let p = json!({"name": "s", "width": W, "height": H, "fps": 24, "media": [
                {"id": "m", "name": "m", "src": self.film, "path": self.film, "type": "video", "duration": 3},
                {"id": "b", "name": "b", "src": self.dir.join("bar.png"), "path": self.dir.join("bar.png"),
                 "type": "video", "still": true, "duration": 5}],
            "clips": [camera_clip, bar]});
        let mut p = splice_model::migrate::open_any(&p.to_string()).expect("the project opens").project;
        let c = Arc::new(camera(track::print(&self.film).unwrap(), 0..FRAMES));
        change(&mut p, "c", |clip| clip.camera = Some(c));
        change(&mut p, "t", |clip| clip.placed = Some(placed));
        p
    }
}

fn change(p: &mut Project, id: &str, f: impl FnOnce(&mut Clip)) {
    let i = p.clips.position(id).unwrap();
    f(&mut p.clips.make_mut(i));
}

/// How the footage lies on the frame: scaled by `s` about the middle, then moved.
type Lies = (f64, [f64; 2], bool);
const WHOLE: Lies = (1.0, [0.0; 2], false);

/// The area and the middle of what the frame shows of the bar: each place of it looked up on the
/// bar's plane.
fn truth(p: &Placed, film: usize, lies: Lies) -> [f64; 3] {
    seen(p, film, lies, &|q| q)
}

/// The same, with the sheet's fractions taken to the bar's picture by `own`.
fn seen(p: &Placed, film: usize, (s, by, mirrored): Lies, own: &dyn Fn([f64; 2]) -> [f64; 2]) -> [f64; 3] {
    let sides = transposed(&turned(p.rotation));
    let (shot, k, aspect) = (shot(film), H / FILM.1, FILM.0 / FILM.1);
    let is = |x: f64, y: f64| {
        let on = [W / 2.0 + (x - W / 2.0 - by[0]) / s, H / 2.0 + (y - H / 2.0 - by[1]) / s];
        let u = (on[0] - (W - FILM.0 * k) / 2.0) / (FILM.0 * k);
        let ray = shot.ray([if mirrored { 1.0 - u } else { u }, on[1] / H], BEND, aspect);
        let away = sub(p.position, shot.at);
        let t = dot(away, sides[2]) / dot(ray, sides[2]);
        let from = sub(times(ray, t), away);
        let at = [dot(from, sides[0]) / p.size + p.anchor[0], dot(from, sides[1]) * W / H / p.size + p.anchor[1]];
        t > 0.0 && in_bar(own(at))
    };
    area(&is)
}

fn in_bar(q: [f64; 2]) -> bool {
    (q[0] - 0.5).abs() < 120.0 / W && (q[1] - 0.5).abs() < 50.0 / H
}

/// The area and the middle of the places of the frame that are in it.
fn area(is: &dyn Fn(f64, f64) -> bool) -> [f64; 3] {
    let (mut n, mut sx, mut sy) = (0.0, 0.0, 0.0);
    for i in 0..(W * 2.0) as usize * (H * 2.0) as usize {
        let (x, y) = (((i % 1280) as f64 + 0.5) / 2.0, ((i / 1280) as f64 + 0.5) / 2.0);
        if is(x, y) {
            (n, sx, sy) = (n + 0.25, sx + x / 4.0, sy + y / 4.0);
        }
    }
    [n, sx / n, sy / n]
}

/// What is red in a frame, and what is said of it.
fn red(e: &mut Engine, gpu: &Gpu, p: &Project, frame: i64, by: u32, strict: Strictness) -> ([f64; 3], Vec<String>) {
    let (tex, _, r) = e.render_frame(gpu, p, frame, W as u32 / by, H as u32 / by, strict).expect("renders");
    let (w, _, px) = splice_render::read_texture(gpu, &tex).expect("reads");
    let (mut n, mut sx, mut sy) = (0.0, 0.0, 0.0);
    for (i, c) in px.as_chunks::<4>().0.iter().enumerate() {
        let v = f64::from(c[0]);
        n += v;
        sx += v * ((i as u32 % w) as f64 + 0.5);
        sy += v * ((i as u32 / w) as f64 + 0.5);
    }
    let k = f64::from(by);
    ([n * k * k, k * sx / n.max(1e-9), k * sy / n.max(1e-9)], r.notices.into_iter().map(|n| n.kind.text()).collect())
}

#[track_caller]
fn near(got: [f64; 3], want: [f64; 3], what: &str) {
    println!("{what}: {got:.2?}, truth {want:.2?}");
    let ok =
        (got[0] / want[0] - 1.0).abs() < 0.006 && (got[1] - want[1]).abs() < 0.15 && (got[2] - want[2]).abs() < 0.15;
    assert!(ok, "{what}: {got:.2?}, not {want:.2?}");
}

#[test]
fn it_stays_where_it_was_put_however_the_footage_is_shown() {
    let Some(gpu) = common::gpu() else { return };
    let set = Set::new("scene-stays");
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let full = Strictness::Export;
    for (name, placed) in [("lies", lies()), ("stands", stands())] {
        let p = set.project(json!({}), placed.clone());
        for frame in [0i64, 17, 47] {
            let film = frame as usize + 12;
            let want = truth(&placed, film, WHOLE);
            near(red(&mut e, &gpu, &p, frame, 1, full).0, want, &format!("{name} {frame}"));
            near(red(&mut e, &gpu, &p, frame, 2, Strictness::Monitor).0, want, &format!("{name} {frame}, half size"));
        }
        // Scaled and moved, mirrored, twice as fast, backwards.
        let small = json!({"transform": {"scale": 60, "x": 10, "y": -5}});
        let lies_so = (0.6, [64.0, -18.0], false);
        let got = red(&mut e, &gpu, &set.project(small, placed.clone()), 20, 1, full).0;
        near(got, truth(&placed, 32, lies_so), &format!("{name} smaller"));
        let pushed = json!({"keyframes": {"scale": [{"time": 0, "value": 100}, {"time": 40.0 / 24.0, "value": 60}]}});
        let got = red(&mut e, &gpu, &set.project(pushed, placed.clone()), 20, 1, full).0;
        near(got, truth(&placed, 32, (0.8, [0.0; 2], false)), &format!("{name} while its size changes"));
        let mirrored = json!({"finish": {"flip": {"horizontal": true}}});
        let got = red(&mut e, &gpu, &set.project(mirrored, placed.clone()), 20, 1, full).0;
        near(got, truth(&placed, 32, (1.0, [0.0; 2], true)), &format!("{name} mirrored"));
        let fast = json!({"speed": 2, "duration": 1});
        let got = red(&mut e, &gpu, &set.project(fast, placed.clone()), 10, 1, full).0;
        near(got, truth(&placed, 32, WHOLE), &format!("{name} fast"));
    }
    // Its lens straightened: the thing is where the picture has gone there.
    let small = Placed { size: 0.8, anchor: [0.5; 2], ..stands() };
    let amount = json!({"finish": {"lens": {"amount": 40}}});
    let got = red(&mut e, &gpu, &set.project(amount, small.clone()), 5, 1, full).0;
    let aspect = FILM.0 / FILM.1;
    let ([u, v], _) = shot(17).sees(small.position, BEND, aspect).unwrap();
    let (u, v) = splice_render::looks::Lens { amount: 0.4 }.result(u, v, aspect);
    let want = [W / 2.0 + (u - 0.5) * H * aspect, v * H];
    println!("straightened: {got:.2?}, truth {want:.2?}");
    assert!((got[1] - want[0]).abs() < 0.3 && (got[2] - want[1]).abs() < 0.3, "{got:?} {want:?}");
    // Cut in two: each piece says where its own frames were.
    let p = ValidProject::check(set.project(json!({}), stands())).unwrap();
    let ctx = Ctx { time: Time::from_secs(1), selected: Some("c"), linking: false, block: None };
    let cut = split(&p, ctx, &mut Ids::counter("s-")).unwrap().unwrap();
    assert!(cut.clips.len() > p.clips.len());
    let (got, said) = red(&mut e, &gpu, &cut, 40, 1, full);
    near(got, truth(&stands(), 52, WHOLE), "second piece");
    assert!(said.is_empty(), "{said:?}");
}

#[test]
fn what_goes_past_the_camera_is_cut_and_then_gone() {
    let Some(gpu) = common::gpu() else { return };
    let set = Set::new("scene-past");
    let mut e = Engine::new(&gpu, EngineOptions::default());
    // A road under the camera: its near end is behind it.
    let road = Placed { position: [0.0, 2.0, 2.0], rotation: [-90.0, 0.0, 0.0], size: 24.0, ..lies() };
    let p = set.project(json!({}), road);
    let (got, said) = red(&mut e, &gpu, &p, 20, 1, Strictness::Monitor);
    assert!(got[0] > 5_000.0 && got[2] > H / 2.0 && said.is_empty(), "{got:?} {said:?}");
    let behind = Placed { position: [0.0, 0.0, -9.0], ..stands() };
    let (got, said) = red(&mut e, &gpu, &set.project(json!({}), behind), 20, 1, Strictness::Export);
    assert!(got[0] == 0.0 && said.is_empty(), "{got:?} {said:?}");
}

#[test]
fn what_is_not_known_is_said() {
    let Some(gpu) = common::gpu() else { return };
    let set = Set::new("scene-said");
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let good = set.project(json!({}), stands());
    let monitor = Strictness::Monitor;
    // The footage ends before it does.
    let mut p = good.clone();
    change(&mut p, "c", |c| c.duration = Time::from_secs(1));
    let (got, said) = red(&mut e, &gpu, &p, 40, 1, monitor);
    near(got, truth(&stands(), 35, WHOLE), "after its end");
    assert!(said.iter().any(|s| s == AWAY), "{said:?}");
    // Tracked for a part only.
    let mut p = good.clone();
    let print = track::print(&set.film).unwrap();
    change(&mut p, "c", |c| c.camera = Some(Arc::new(camera(print, 0..30))));
    assert_eq!(red(&mut e, &gpu, &p, 10, 1, monitor).1, Vec::<String>::new());
    assert_eq!(red(&mut e, &gpu, &p, 40, 1, monitor).1, [UNKNOWN]);
    // No camera: flat, where it is by itself.
    let mut p = good.clone();
    change(&mut p, "c", |c| c.camera = None);
    let (got, said) = red(&mut e, &gpu, &p, 10, 1, monitor);
    near(got, [24_000.0, W / 2.0, H / 2.0], "flat");
    assert_eq!(said, [GONE]);
    // Another file's camera: the monitor says so and the export refuses.
    let mut p = good.clone();
    change(&mut p, "c", |c| c.camera = Some(Arc::new(camera("1-2-3".into(), 0..FRAMES))));
    assert_eq!(red(&mut e, &gpu, &p, 10, 1, monitor).1, [splice_engine::camera::OTHER_FILE]);
    let refused = e.render_frame(&gpu, &p, 10, W as u32, H as u32, Strictness::Export);
    assert!(refused.is_err_and(|e| e.to_string().contains("another file")));
    // One that was tracked while the film lay on its side, as wide then as it is high now: the same.
    let mut p = good.clone();
    change(&mut p, "c", |c| Arc::make_mut(c.camera.as_mut().unwrap()).aspect = FILM.1 / FILM.0);
    assert_eq!(red(&mut e, &gpu, &p, 10, 1, monitor).1, [splice_engine::camera::LAY]);
    let refused = e.render_frame(&gpu, &p, 10, W as u32, H as u32, Strictness::Export);
    assert!(refused.is_err_and(|e| e.to_string().contains("on its side")));
}

/// Corners pinned: by themselves, on a clip that is moved and turned, at a keyframe, and in a scene.
#[test]
fn pinned_corners_are_where_they_were_put() {
    use splice_model::pin::{Pin, corners, onto};
    let Some(gpu) = common::gpu() else { return };
    let set = Set::new("scene-pin");
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let values = [12.0, 20.0, -25.0, 8.0, -10.0, -30.0, 6.0, -5.0];
    let [x1, y1, x2, y2, x3, y3, x4, y4] = values.map(Some);
    let pin = Pin { x1, y1, x2, y2, x3, y3, x4, y4, ..Default::default() };
    let back = splice_model::space::inverse(&onto(&corners(&values)).unwrap()).unwrap();
    let own = |[u, v]: [f64; 2]| {
        let [x, y, w] = splice_model::space::apply(&back, [u, v, 1.0]);
        if w > 0.0 { [x / w, y / w] } else { [9.0; 2] }
    };
    let mut p = set.project(json!({}), stands());
    change(&mut p, "t", |c| (c.placed, c.corner_pin) = (None, Some(pin.clone())));
    let want = area(&|x, y| in_bar(own([x / W, y / H])));
    near(red(&mut e, &gpu, &p, 5, 1, Strictness::Export).0, want, "pinned");
    near(red(&mut e, &gpu, &p, 5, 2, Strictness::Monitor).0, want, "pinned, half size");
    // Its own size, place and turn come after.
    let mut moved = p.clone();
    change(&mut moved, "t", |c| {
        c.transform = Some(serde_json::from_value(json!({"scale": 70, "x": 10, "y": -5, "rotation": 25})).unwrap());
    });
    let (sin, cos) = 25f64.to_radians().sin_cos();
    let want = area(&|x, y| {
        let (a, b) = ((x - W / 2.0 - 64.0) / 0.7, (y - H / 2.0 + 18.0) / 0.7);
        in_bar(own([0.5 + (cos * a + sin * b) / W, 0.5 + (cos * b - sin * a) / H]))
    });
    let mut plain = moved.clone();
    change(&mut plain, "t", |c| c.corner_pin = None);
    // (A turned picture has soft edges, pinned or not: that much less red.)
    let soft = red(&mut e, &gpu, &plain, 5, 1, Strictness::Export).0[0] / (24_000.0 * 0.49);
    assert!((0.99..1.01).contains(&soft), "{soft}");
    let want = [want[0] * soft, want[1], want[2]];
    near(red(&mut e, &gpu, &moved, 5, 1, Strictness::Export).0, want, "moved");
    // Half way between two keyframes it is half as far; switched off it is not pinned.
    let mut keyed = p.clone();
    change(&mut keyed, "t", |c| {
        let list = |v: f64| {
            let end = json!({"time": "1", "value": 2.0 * v});
            serde_json::from_value(json!([{"time": "0", "value": 0}, end])).unwrap()
        };
        let keys = splice_model::pin::FIELDS.iter().zip(values);
        c.corner_pin = None;
        c.keyframes = Some(keys.map(|(f, v)| (splice_model::pin::key(f), list(v))).collect());
    });
    let want = area(&|x, y| in_bar(own([x / W, y / H])));
    near(red(&mut e, &gpu, &keyed, 12, 1, Strictness::Export).0, want, "keyframes");
    change(&mut keyed, "t", |c| c.corner_pin = Some(Pin { enabled: Some(false), ..Default::default() }));
    near(red(&mut e, &gpu, &keyed, 12, 1, Strictness::Export).0, [24_000.0, W / 2.0, H / 2.0], "off");
    // On its sheet in a scene.
    let mut placed = p.clone();
    change(&mut placed, "t", |c| c.placed = Some(stands()));
    let want = seen(&stands(), 17, WHOLE, &own);
    near(red(&mut e, &gpu, &placed, 5, 1, Strictness::Export).0, want, "in a scene");
    // Crossed corners show nothing, and it is said, with when that is.
    assert_eq!(folded(&keyed, keyed.clip("t").unwrap()), []);
    change(&mut p, "t", |c| c.corner_pin = Some(Pin { x1: Some(150.0), ..pin.clone() }));
    let (got, said) = red(&mut e, &gpu, &p, 5, 1, Strictness::Export);
    assert!(got[0] == 0.0 && said == [FOLDED], "{got:?} {said:?}");
    assert_eq!(folded(&p, p.clip("t").unwrap()), [(Time::ZERO, Time::from_secs(2))]);
    // Two good places with a crossing between them: the first corner goes past the third and back.
    let path = |c: &mut Clip| {
        let list =
            |v: [f64; 3]| json!([0, 1, 2].map(|i| json!({"time": Time::from_secs_f64(i as f64 * 0.5), "value": v[i]})));
        let all = json!({"pin.x1": list([0.0, 150.0, 0.0]), "pin.y1": list([0.0, 150.0, 0.0])});
        (c.corner_pin, c.keyframes) = (None, Some(serde_json::from_value(all).unwrap()));
    };
    change(&mut p, "t", path);
    let all = folded(&p, p.clip("t").unwrap());
    let empty: Vec<bool> = (0..24).map(|f| red(&mut e, &gpu, &p, f, 4, Strictness::Monitor).1 == [FOLDED]).collect();
    let n = |t: Time| (t.as_secs_f64() * 24.0).round() as usize;
    assert_eq!(all.len(), 1, "{all:?}");
    let want: Vec<bool> = (0..24).map(|f| (n(all[0].0)..n(all[0].1)).contains(&f)).collect();
    assert_eq!(empty, want, "{all:?}");
    assert!(!empty[0] && empty[12] && !empty[23]);
}

const STEADY: &str = "0123456789abcdef0123456789abcdef";

/// An analysis of the film that says it was shaken.
fn shaken(set: &Set) -> Motion {
    let shake = |i: usize| if i % 2 == 1 { [9.0, -6.0, 0.02] } else { [-8.0, 5.0, -0.02] };
    Motion {
        version: stabilize::VERSION,
        file: stabilize::FileIdentity::of(&set.film).unwrap(),
        width: FILM.0 as u32,
        height: FILM.1 as u32,
        turned: false,
        first: 0,
        source: [0.0, FRAMES as f64 / 24.0],
        offset: 0.0,
        steps: (0..FRAMES).map(|i| if i == 0 { [0.0; 3] } else { shake(i) }).collect(),
        tripod: vec![[0.0; 3]; FRAMES],
        shake: 1.0,
    }
}

/// A sequence with something in a scene, or pinned, that another sequence plays: the same picture.
#[test]
fn it_is_the_same_picture_in_a_nested_sequence() {
    let Some(gpu) = common::gpu() else { return };
    let set = Set::new("scene-nested");
    Store::new(set.dir.join("store")).save(STEADY, &shaken(&set)).unwrap();
    let options = EngineOptions { stabilize_store: Some(set.dir.join("store")), ..Default::default() };
    let mut e = Engine::new(&gpu, options);
    let steady = json!({"effects": {"stabilize": {"analysis": STEADY, "smoothing": 12, "zoom": 15}}});
    let pin = splice_model::pin::Pin { x1: Some(12.0), y1: Some(20.0), x3: Some(-10.0), ..Default::default() };
    let mask = json!({"masks": [{"shape": "ellipse", "x": 45, "y": 50, "width": 30, "height": 20}]});
    let mask: splice_model::schema::Effects = serde_json::from_value(mask).unwrap();
    let small = json!({"transform": {"scale": 60, "x": 10, "y": -5}});
    type Own<'a> = &'a dyn Fn(&mut Clip);
    let table: [(&str, Value, Own, Own); 6] = [
        ("stands in a scene", json!({}), &|_| (), &|c| c.placed = None),
        ("in the scene of small footage", small, &|_| (), &|c| c.placed = None),
        ("in the scene of stabilised footage", steady, &|_| (), &|c| c.placed = None),
        ("masked, in a scene", json!({}), &|c| c.effects = Some(mask.clone()), &|c| c.placed = None),
        ("pinned", json!({}), &|c| (c.placed, c.corner_pin) = (None, Some(pin.clone())), &|c| c.corner_pin = None),
        ("pinned, in a scene", json!({}), &|c| c.corner_pin = Some(pin.clone()), &|c| c.placed = None),
    ];
    for (what, film, own, without) in table {
        let mut p = set.project(film, stands());
        change(&mut p, "t", own);
        let mut flat = p.clone();
        change(&mut flat, "t", without);
        nested::is_the_same(&mut e, &gpu, (&p, &flat), what);
    }
}

/// A nested sequence's picture that was kept is drawn again when the footage of a scene changes, which
/// need not be drawn itself: its file, and what it is stabilised by.
#[test]
fn a_kept_picture_is_not_shown_when_the_footage_has_changed() {
    let Some(gpu) = common::gpu() else { return };
    let set = Set::new("scene-kept");
    let options = EngineOptions { stabilize_store: Some(set.dir.join("store")), ..Default::default() };
    let mut e = Engine::new(&gpu, options);
    let analyse = |s: std::sync::Arc<Stabilizer>| {
        // (About the frame that is looked at.)
        let id = s.start(&set.film, 1.2, 1.5).expect("starts");
        assert!(matches!(s.wait(&id), stabilize::Status::Done { .. }));
        id
    };
    // (The same film has the same analysis in every store.)
    let id = analyse(Stabilizer::new(Store::new(set.dir.join("other"))));
    let own = e.stabilizer().expect("it has a store");
    let steady = json!({"enabled": false, "effects": {"stabilize": {"analysis": id, "smoothing": 12, "zoom": 15}}});
    let p = nested::nest(&set.project(steady, stands()));
    let mut look = |strict| nested::drawn(&mut e, &gpu, &p, 20, strict);
    let (raw, said) = look(Strictness::Monitor);
    assert!(said.len() == 1 && said[0].contains(stabilize::MISSING), "{said:?}");
    assert_eq!(look(Strictness::Monitor), (raw.clone(), said));
    assert_eq!(analyse(own), id);
    let (still, said) = look(Strictness::Monitor);
    assert!(said.is_empty(), "{said:?}");
    // Another film in its place: that has no camera.
    let black = format!("color=black:s={}x{}:r=24:d=4", FILM.0, FILM.1);
    tm::ffmpeg(&["-y", "-f", "lavfi", "-i", &black, "-c:v", "ffv1", set.film.to_str().unwrap()]);
    let (flat, said) = look(Strictness::Monitor);
    assert!(said.iter().any(|s| s.contains(splice_engine::camera::OTHER_FILE)), "{said:?}");
    assert!(nested::apart(&flat, &still) > 0.5);
}

/// What draws a thing in a scene is made before it is reached: no frame of it waits.
#[test]
fn it_is_drawn_at_once_when_it_is_reached() {
    use splice_engine::{Shape, Walk};
    let Some(gpu) = common::gpu() else { return };
    let set = Set::new("scene-ahead");
    let p = set.project(json!({}), stands());
    let mut e = Engine::new(&gpu, EngineOptions::default());
    e.set_waits(false);
    for file in [set.film.clone(), set.dir.join("bar.png")] {
        let options = splice_media::VideoOptions { hw: splice_media::HwPreference::Software, ..Default::default() };
        let first = splice_media::VideoDecoder::open(&file, &options).unwrap().seek_frame(0).unwrap();
        e.know(&file, Shape::of(&first));
    }
    for (what, p) in [("in it", p.clone()), ("nested", nested::nest(&p))] {
        let p = ValidProject::check(p).unwrap();
        let mut walk = Walk::default();
        walk.follow(&p, Time::ZERO, ((W as u32, H as u32), 0));
        while walk.step(&mut e, &gpu) {}
        while gpu.pipelines().1 > 0 {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let r = e.render_frame(&gpu, &p, 5, W as u32, H as u32, Strictness::Monitor);
        assert!(r.is_ok(), "{what}: {}", r.err().map(|e| e.to_string()).unwrap_or_default());
    }
}

/// Where the footage is, asked of the project and not of a frame that was drawn: the same as where a
/// small thing is drawn, however the footage is shown.
#[test]
fn where_the_footage_is_needs_no_frame_drawn() {
    let Some(gpu) = common::gpu() else { return };
    let set = Set::new("scene-asked");
    let store = Store::new(set.dir.join("store"));
    let id = STEADY;
    store.save(id, &shaken(&set)).unwrap();
    let options = EngineOptions { stabilize_store: Some(set.dir.join("store")), ..Default::default() };
    let mut e = Engine::new(&gpu, options);
    let find = |m: &splice_model::schema::Media| m.path.as_ref().map(PathBuf::from);
    let dot = Placed { position: [0.3, 0.2, 7.0], rotation: [0.0; 3], size: 0.6, anchor: [0.5; 2], ..stands() };
    let key = |a: f64, b: f64| json!([{"time": 0, "value": a}, {"time": 2, "value": b}]);
    for (what, own) in [
        ("as it is", json!({})),
        (
            "keyframed",
            json!({"keyframes": {"scale": key(60.0, 90.0), "x": key(-10.0, 15.0), "rotation": key(0.0, 20.0)}}),
        ),
        ("scaled", json!({"transform": {"scale": 60, "x": 10, "y": -5}})),
        ("mirrored", json!({"finish": {"flip": {"horizontal": true}}, "transform": {"scale": 80, "x": 8}})),
        ("stabilised", json!({"effects": {"stabilize": {"analysis": id, "smoothing": 12, "zoom": 15}}})),
        ("backwards", json!({"reverse": true})),
    ] {
        let p = set.project(own, dot.clone());
        for frame in [5i64, 40] {
            let film = if what == "backwards" { 59 - frame } else { 12 + frame } as usize;
            let ([u, v], _) = shot(film).sees(dot.position, BEND, FILM.0 / FILM.1).unwrap();
            let mut files = splice_engine::follow::Files::new(&find, Some(store.clone()));
            let (on, off) = footage_maps(&p, "c", p.frame_rate.frames(frame), &mut files).unwrap();
            let at = on([u, v]);
            let drawn = red(&mut e, &gpu, &p, frame, 1, Strictness::Export).0;
            println!("{what} {frame}: {:.2} {:.2}, drawn {drawn:.2?}", at[0] * W, at[1] * H);
            assert!((at[0] * W - drawn[1]).abs() < 0.4 && (at[1] * H - drawn[2]).abs() < 0.4, "{what} {frame}");
            let back = off(at);
            assert!((back[0] - u).abs() < 1e-6 && (back[1] - v).abs() < 1e-6, "{what}: {back:?}");
        }
    }
    // Where only a proxy is here (another file, with the same pictures), it is where it is by the original;
    // another original is refused.
    let mut p = set.project(json!({}), dot.clone());
    change(&mut p, "t", |c| c.corner_pin = Some(splice_model::pin::Pin { x1: Some(5.0), ..Default::default() }));
    let other = set.dir.join("proxy.mkv");
    tm::ffmpeg(&["-i", set.film.to_str().unwrap(), "-c", "copy", "-metadata", "title=proxy", other.to_str().unwrap()]);
    let of = |m: &splice_model::schema::Media| (m.id == *"m").then(|| other.clone()).or(find(m));
    let gone = |m: &splice_model::schema::Media| find(m).filter(|_| m.id != *"m");
    let at = |find: &dyn Fn(&splice_model::schema::Media) -> Option<PathBuf>, proxies: bool| {
        let mut files = match proxies {
            true => splice_engine::follow::Files::new(find, None).or_proxies(&of),
            false => splice_engine::follow::Files::new(find, None),
        };
        splice_engine::pin::lies(&p, "t", Time::from_secs(1), &mut files).map(|l| l.frame([0.4, 0.6]))
    };
    assert_eq!(at(&gone, true).unwrap(), at(&find, false).unwrap());
    assert!(at(&of, false).is_err());
    // Where a clip lies by itself: what it is placed at does not matter.
    let mut p = set.project(json!({}), stands());
    let t = json!({"x": 10, "y": -5, "scale": 50});
    change(&mut p, "t", |c| c.transform = Some(serde_json::from_value(t).unwrap()));
    let mut files = splice_engine::follow::Files::new(&find, None);
    let [middle, foot] = rests(&p, "t", Time::from_secs(9), &mut files).unwrap();
    let near = |a: [f64; 2], b: [f64; 2]| (a[0] - b[0]).abs() < 1e-9 && (a[1] - b[1]).abs() < 1e-9;
    assert!(near(middle, [0.6, 0.45]) && near(foot, [0.6, 0.7]), "{middle:?} {foot:?}");
}

#[test]
fn it_goes_along_when_its_footage_is_pushed_away() {
    let Some(gpu) = common::gpu() else { return };
    let set = Set::new("scene-pushed");
    let small = Placed { position: [1.2, 1.4, 7.0], size: 3.0, ..stands() };
    let mut e = Engine::new(&gpu, EngineOptions::default());
    for (motion, by) in [("push", 160.0), ("wipe", 0.0)] {
        let mut v: Value =
            serde_json::from_str(&splice_model::migrate::save_native(&set.project(json!({}), small.clone()))).unwrap();
        let next = json!({"id": "n", "mediaId": "m", "type": "video", "track": 1, "start": Time::from_secs(2),
            "duration": Time::from_secs(1), "in": Time::from_secs(1), "transition": "wipe",
            "transitionDuration": Time::from_secs(1), "transitionBefore": Time::from_secs_f64(0.5).unwrap(),
            "transitionStyle": {"motion": motion, "direction": "right"}});
        v["clips"].as_array_mut().unwrap().push(next);
        let p = splice_model::migrate::open_any(&v.to_string()).expect("opens").project;
        let want = truth(&small, 54, (1.0, [by, 0.0], false));
        near(red(&mut e, &gpu, &p, 42, 1, Strictness::Export).0, want, motion);
        let half = red(&mut e, &gpu, &p, 42, 2, Strictness::Monitor).0;
        assert!((half[1] - want[1]).hypot(half[2] - want[2]) < 0.3, "{motion}, half size: {half:?}");
    }
}

#[test]
fn footage_that_is_pinned_is_said_and_another_copy_is_taken() {
    let Some(gpu) = common::gpu() else { return };
    let set = Set::new("scene-copies");
    let mut e = Engine::new(&gpu, EngineOptions::default());
    // A large copy at the back and a small one above it.
    let mut v: Value =
        serde_json::from_str(&splice_model::migrate::save_native(&set.project(json!({}), stands()))).unwrap();
    let mut above = v["clips"][0].clone();
    (above["id"], above["track"]) = (json!("d"), json!(2));
    above["transform"] = json!({"scale": 60, "x": 10, "y": -5});
    v["clips"][1]["track"] = json!(3);
    v["clips"].as_array_mut().unwrap().push(above);
    let p = splice_model::migrate::open_any(&v.to_string()).expect("opens").project;
    let (small, monitor) = (truth(&stands(), 32, (0.6, [64.0, -18.0], false)), Strictness::Monitor);
    near(red(&mut e, &gpu, &p, 20, 1, monitor).0, small, "on the one above");
    let mut off = p.clone();
    change(&mut off, "d", |c| c.enabled = Some(false));
    near(red(&mut e, &gpu, &off, 20, 1, monitor).0, truth(&stands(), 32, WHOLE), "on the one below");
    // The small one above the bar: what stands in the large one stays there, and in sight.
    let mut over = p.clone();
    change(&mut over, "d", |c| {
        c.track = splice_model::schema::TrackRef::video(7).unwrap();
        c.transform = Some(serde_json::from_value(json!({"scale": 20, "x": 38, "y": 38})).unwrap());
    });
    near(red(&mut e, &gpu, &over, 20, 1, monitor).0, truth(&stands(), 32, WHOLE), "below a copy above it");
    // An old file with a pin on the footage.
    let pin = splice_model::pin::Pin { x1: Some(5.0), ..Default::default() };
    let mut pinned = p.clone();
    change(&mut pinned, "d", |c| c.corner_pin = Some(pin.clone()));
    let (got, said) = red(&mut e, &gpu, &pinned, 20, 1, monitor);
    near(got, truth(&stands(), 32, WHOLE), "not on the pinned one");
    assert!(said.is_empty() && lost(&pinned, pinned.clip("t").unwrap()).is_empty(), "{said:?}");
    change(&mut pinned, "c", |c| c.corner_pin = Some(pin));
    assert_eq!(red(&mut e, &gpu, &pinned, 20, 1, monitor).1, [BENT]);
    assert_eq!(lost(&pinned, pinned.clip("t").unwrap()), [BENT]);
}

/// A frame, the clip the thing stands in the scene of there, and what is said of it.
type Stood = (i64, &'static str, Option<&'static str>);

/// Which copy of a shot a thing stands in the scene of, by how the copies lie: the same in a sequence in the
/// sequence, and in a part of one.
#[test]
fn a_thing_stands_in_the_copy_that_lies_below_it() {
    let small = json!({"transform": {"scale": 25, "x": 30, "y": 30}});
    let pinned = json!({"cornerPin": {"x1": 5}});
    let off = json!({"enabled": false});
    let mask = json!({"effects": {"masks": [{"shape": "ellipse"}]}});
    let mask_off = json!({"effects": {"masks": [{"shape": "ellipse", "enabled": false}], "blend": "normal"}});
    let key = json!({"effects": {"key": {"color": "#00ff00"}}});
    let small_mask = json!({"effects": mask["effects"], "transform": small["transform"]});
    let dissolve = json!({"transition": "dissolve", "transitionDuration": 0.5, "transitionBefore": 0.25});
    let mut dissolve_to = dissolve.clone();
    dissolve_to["camera"] = Value::Null;
    // A copy: name, track, start and end in frames, and what else is so of it. The thing is on track 5, from
    // frame 0 to 48.
    type Copy<'a> = (&'a str, u16, i64, i64, Value);
    let none = || json!({});
    let table: Vec<(&str, Vec<Copy>, &[Stood])> = vec![
        ("the shot alone", vec![("v1", 1, 0, 48, none())], &[(20, "v1", None)]),
        (
            "a small copy above, for a while",
            vec![("v1", 1, 0, 48, none()), ("v7", 7, 12, 24, small.clone())],
            &[(6, "v1", None), (12, "v1", None), (20, "v1", None), (30, "v1", None)],
        ),
        (
            "a copy above all the time",
            vec![("v7", 7, 0, 48, none()), ("v1", 1, 0, 48, none())],
            &[(0, "v1", None), (47, "v1", None)],
        ),
        (
            "a copy between, for a while",
            vec![("v1", 1, 0, 48, none()), ("v3", 3, 12, 24, small.clone())],
            &[(6, "v1", None), (20, "v3", None), (30, "v1", None)],
        ),
        (
            "one between and one above",
            vec![("v7", 7, 0, 48, none()), ("v3", 3, 12, 24, small.clone()), ("v1", 1, 0, 48, none())],
            &[(6, "v1", None), (20, "v3", None)],
        ),
        (
            "a pinned copy between",
            vec![("v1", 1, 0, 48, none()), ("v3", 3, 0, 48, pinned.clone())],
            &[(20, "v1", None)],
        ),
        (
            "a copy between that is switched off",
            vec![("v1", 1, 0, 48, none()), ("v3", 3, 0, 48, off.clone())],
            &[(20, "v1", None)],
        ),
        (
            "a copy between on a hidden track",
            vec![("v1", 1, 0, 48, none()), ("v4", 4, 0, 48, none())],
            &[(20, "v1", None)],
        ),
        // (It stays where it is while what is below it is switched off to look at something.)
        (
            "the shot switched off, a copy above",
            vec![("v1", 1, 0, 48, off.clone()), ("v7", 7, 0, 48, small.clone())],
            &[(20, "v1", None)],
        ),
        (
            "the shot pinned, a copy above",
            vec![("v1", 1, 0, 48, pinned.clone()), ("v7", 7, 0, 48, small.clone())],
            &[(20, "v1", Some(BENT))],
        ),
        // (The person cut out of a shot, in front of what stands behind them, on another background.)
        ("only a cut-out above", vec![("v7", 7, 0, 48, mask.clone())], &[(20, "v7", None)]),
        (
            "below first, then a cut-out above",
            vec![("v1", 1, 0, 24, none()), ("v7", 7, 24, 48, key.clone())],
            &[(20, "v1", None), (30, "v7", None)],
        ),
        (
            "below first, then a cut-out in a corner above",
            vec![("v1", 1, 0, 24, none()), ("v7", 7, 24, 48, small_mask)],
            &[(20, "v1", None), (24, "v7", Some(ABOVE)), (47, "v7", Some(ABOVE))],
        ),
        (
            "only above, and nothing cut out",
            vec![("v7", 7, 0, 48, mask_off)],
            &[(0, "v7", Some(ABOVE)), (20, "v7", Some(ABOVE))],
        ),
        (
            "below first, then a small one above",
            vec![("v1", 1, 0, 24, none()), ("v7", 7, 0, 40, small.clone())],
            &[(23, "v1", None), (24, "v7", Some(ABOVE)), (39, "v7", Some(ABOVE)), (40, "v7", Some(AWAY))],
        ),
        ("only above, switched off", vec![("v7", 7, 0, 48, off.clone())], &[(20, "v7", None)]),
        ("tracked in part", vec![("v1", 1, 0, 48, json!({"in": 1.5}))], &[(20, "v1", None), (40, "v1", Some(UNKNOWN))]),
        (
            "a dissolve out of it, past what was tracked",
            vec![("v1", 1, 0, 24, json!({"in": 2.5})), ("v0", 1, 24, 48, dissolve_to)],
            &[(6, "v1", None), (20, "v1", Some(UNKNOWN)), (29, "v1", Some(UNKNOWN)), (30, "v1", Some(AWAY))],
        ),
        (
            "a dissolve into it",
            vec![("v0", 1, 0, 24, json!({"camera": null})), ("v1", 1, 24, 48, dissolve)],
            &[(17, "v1", Some(AWAY)), (18, "v1", None), (24, "v1", None)],
        ),
        (
            "cut in two, the rest of it pinned",
            vec![("v1", 1, 0, 24, none()), ("v2", 1, 24, 48, pinned)],
            &[(20, "v1", None), (30, "v2", Some(BENT))],
        ),
        (
            "shorter than the thing, a copy above later",
            vec![("v1", 1, 0, 24, none()), ("v7", 7, 36, 48, none())],
            &[(20, "v1", None), (25, "v1", Some(AWAY)), (34, "v7", Some(AWAY)), (40, "v7", Some(ABOVE))],
        ),
    ];
    let t = |frame: i64| frame as f64 / 24.0;
    let camera = camera("f".into(), 0..FRAMES);
    for (what, copies, want) in table {
        let clip = |(id, track, from, to, own): &Copy| {
            let mut c = json!({"id": id, "mediaId": "m", "type": "video", "track": track, "start": t(*from),
                "duration": t(to - from), "in": 0.5, "camera": camera});
            let of = c.as_object_mut().unwrap();
            of.extend(own.as_object().unwrap().clone());
            of.retain(|_, v| !v.is_null());
            c
        };
        let mut clips: Vec<Value> = copies.iter().map(clip).collect();
        clips.push(json!({"id": "t", "mediaId": null, "type": "title", "track": 5, "start": 0, "duration": 2, "in": 0,
            "title": "Here", "placed": stands()}));
        let spec = json!({"name": "s", "width": W, "height": H, "fps": 24, "trackState": {"video:4": {"hidden": true}},
            "media": [{"id": "m", "name": "m", "src": "f.mp4", "type": "video", "duration": 5}], "clips": clips});
        let inner = splice_model::migrate::open_any(&spec.to_string()).unwrap_or_else(|e| panic!("{what}: {e:?}"));
        let inner = inner.project;
        let stood = |plan: &FramePlan| -> (String, Vec<String>) {
            let layer = plan.layers().find(|l| l.clip == *"t").expect("the thing is drawn");
            let says = plan.notices.iter().filter(|n| n.clip.as_deref() == Some("t")).map(|n| n.kind.text());
            (layer.scene.as_ref().expect("it stands in a scene").under.clip.to_string(), says.collect())
        };
        // In a sequence, as it is and as a part of it from half a second on.
        let outer = json!({"name": "o", "width": W, "height": H, "fps": 24, "media": [
            {"id": "n", "name": "n", "src": "", "type": "video", "duration": 2,
             "nestedProject": spec},
            {"id": "sub", "name": "sub", "src": "", "type": "video", "duration": 1.5, "parentMediaId": "n", "subclipIn": 0.5, "subclipOut": 2}],
            "clips": [
            {"id": "n", "mediaId": "n", "type": "video", "track": 1, "start": 0, "duration": 2, "in": 0},
            {"id": "sub", "mediaId": "sub", "type": "video", "track": 1, "start": 2, "duration": 1.5, "in": 0}]});
        let outer =
            splice_model::migrate::open_any(&outer.to_string()).unwrap_or_else(|e| panic!("{what}: {e:?}")).project;
        let within = |frame: i64| {
            let plan = plan_frame(&outer, frame, Strictness::Export).unwrap();
            let l = plan.layers().next().expect("the sequence is drawn");
            let Content::Nested { plan: inside, .. } = &l.content else { panic!("no sequence") };
            // (What is said in it is said of the clip it is in.)
            let says: Vec<String> = plan.notices.iter().map(|n| n.kind.text()).collect();
            (stood(inside).0, says)
        };
        for (frame, on, says) in want {
            let got = stood(&plan_frame(&inner, *frame, Strictness::Export).unwrap());
            println!("{what}, frame {frame}: {got:?}");
            assert_eq!(got.0, *on, "{what}, frame {frame}");
            assert_eq!(got.1, says.iter().map(|s| s.to_string()).collect::<Vec<_>>(), "{what}, frame {frame}");
            for at in [Some(*frame), (*frame >= 12).then_some(frame + 36)].into_iter().flatten() {
                let (name, said) = within(at);
                assert_eq!(name, *on, "{what}, frame {at} of the outer");
                assert_eq!(
                    said.iter().any(|s| says.is_some_and(|w| s.contains(w))),
                    says.is_some(),
                    "{what}: {said:?}"
                );
            }
        }
        // Over all of it, and over a part: each frame has what is said there, and nothing else is said.
        let thing = inner.clip("t").unwrap();
        let each: Vec<_> = (0..48).map(|f| stood(&plan_frame(&inner, f, Strictness::Export).unwrap()).1).collect();
        for part in [0..48, 10..30, 24..25] {
            let said = lost_within(&inner, thing, (part.start, part.end));
            for f in 0..48 {
                let (at, end) = (inner.frame_rate.frames(f), inner.frame_rate.frames(f + 1));
                let then = said.iter().filter(|l| l.1.iter().any(|w| w.0 <= at && end <= w.1)).map(|l| l.0);
                let want = if part.contains(&f) { each[f as usize].clone() } else { Vec::new() };
                assert_eq!(then.collect::<Vec<_>>(), want, "{what}, frame {f} of {part:?}: {said:?}");
            }
        }
    }
}

/// A title that is seen eight times as large: as sharp by its corners, or near in a scene, as by its
/// own size.
#[test]
fn a_title_seen_large_is_sharp() {
    use splice_engine::fonts;
    let Some(gpu) = common::gpu() else { return };
    let own = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fonts");
    fonts::use_fonts(fonts::Fonts::under(vec![own]));
    fonts::fonts().wait(std::time::Duration::from_secs(60)).unwrap();
    let set = Set::new("scene-title");
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let title = |own: Value, placed: Option<Placed>| {
        let mut v: Value =
            serde_json::from_str(&splice_model::migrate::save_native(&set.project(json!({}), stands()))).unwrap();
        let mut t = json!({"id": "t", "type": "title", "track": 2, "start": Time::ZERO, "duration": Time::from_secs(2),
            "in": Time::ZERO, "title": "HI", "titleStyle": {"size": 6, "x": 50, "y": 50, "align": "center"}});
        t.as_object_mut().unwrap().extend(own.as_object().unwrap().clone());
        v["clips"][1] = t;
        let mut p = splice_model::migrate::open_any(&v.to_string()).expect("opens").project;
        change(&mut p, "t", |c| c.placed = placed);
        p
    };
    // Straight before the first camera, 5 away, with a lens of 0.9 picture heights.
    let before = |size: f64| {
        let s = shot(12);
        let to = transposed(&s.turn);
        let at = splice_model::space::apply(&to, [0.0, 0.0, 5.0]);
        Placed {
            position: splice_model::space::add(s.at, at),
            rotation: splice_model::space::rotation_of(&to),
            size,
            anchor: [0.5; 2],
            ..stands()
        }
    };
    let mut steep = |p: &Project| {
        let (tex, ..) = e.render_frame(&gpu, p, 0, W as u32, H as u32, Strictness::Monitor).unwrap();
        let px = splice_render::read_texture(&gpu, &tex).unwrap().2;
        let row = |i: usize| (px[4 * i] - px[4 * i + 4]).abs();
        (0..px.len() / 4 - 1).filter(|i| i % W as usize != W as usize - 1).map(row).fold(0.0f32, f32::max)
    };
    let pin = json!({"x1": -350, "y1": -350, "x2": 350, "y2": -350, "x3": 350, "y3": 350, "x4": -350, "y4": 350});
    let own = steep(&title(json!({"transform": {"scale": 799}}), None));
    let pinned = steep(&title(json!({"cornerPin": pin}), None));
    let placed = steep(&title(json!({}), Some(before(5.0 / 0.9 * 16.0 / 9.0 * 8.0))));
    let plain = steep(&title(json!({}), None));
    println!("steepest edge: its own size {own:.3}, pinned {pinned:.3}, placed {placed:.3}; small {plain:.3}");
    assert!(own > 0.3 && pinned > 0.85 * own && placed > 0.75 * own);
}
