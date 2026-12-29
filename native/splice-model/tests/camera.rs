//! A clip's camera as the project keeps it, and what is placed in its scene.

use std::sync::Arc;

use serde_json::{Value, json};
use splice_model::camera::{
    self as model, Camera, MAX_FRAMES, MAX_POINTS, Path, Placed, Point, Points, Shot, Stands, footage, set_floor,
    through_lens,
};
use splice_model::edit::ops::Ctx;
use splice_model::migrate::open_any;
use splice_model::space::{
    M3, ONE, V3, apply, cross, dot, length, product, sub, times, transposed, turn, turned, unit,
};
use splice_model::{Project, Time, ValidProject};

const CTX: Ctx = Ctx { time: Time::ZERO, selected: None, linking: false, block: None };
const ASPECT: f64 = 16.0 / 9.0;

/// A camera that goes sideways over a floor 1.5 below it, and tilts down a little.
fn shots(n: usize) -> Vec<Shot> {
    let of = |i: usize| Shot {
        time: 1_000_000 + 41_667 * i as i64,
        turn: turn([0.2, 0.01 * i as f64, 0.0]),
        at: [0.1 * i as f64, 0.0, 0.0],
        focal: 0.9,
    };
    (0..n).map(of).collect()
}

fn points() -> Vec<Point> {
    let seen = (1_000_000, 3_000_000);
    let floor = (0..12).map(|i| Point { at: [f64::from(i % 4) - 1.5, 1.5, 3.0 + f64::from(i / 4)], seen });
    let wall = (0..12).map(|i| Point { at: [f64::from(i % 4) - 1.5, 1.0 - f64::from(i / 4), 8.0], seen });
    floor.chain(wall).collect()
}

fn camera() -> Camera {
    Camera {
        id: "cafe".into(),
        file: "f".into(),
        turns: None,
        zooms: None,
        aspect: ASPECT,
        bend: 0.0,
        error: 0.4,
        fits: 97.0,
        floor: None,
        path: Path::new(&shots(40)).unwrap(),
        points: Points::new(&points()).unwrap(),
        extra: Default::default(),
    }
}

fn project(camera: &Camera, placed: Option<&Placed>) -> ValidProject {
    let camera = serde_json::to_value(camera).unwrap();
    let clip = |id: &str, start: f64, at: f64| {
        json!({"id": id, "mediaId": "m", "type": "video", "track": 1, "start": start, "duration": 1, "in": at,
            "camera": camera})
    };
    let mut title = json!({"id": "t", "mediaId": null, "type": "title", "track": 2, "start": 0, "duration": 2, "in": 0,
        "title": "Here"});
    if let Some(p) = placed {
        title["placed"] = serde_json::to_value(p).unwrap();
    }
    let p = json!({"name": "s", "width": 1920, "height": 1080, "fps": 24,
        "media": [{"id": "m", "name": "m", "src": "m.mp4", "type": "video", "duration": 10}],
        "clips": [clip("a", 0.0, 1.0), clip("b", 1.0, 2.0), title]});
    let text = open_any(&p.to_string()).unwrap().project;
    ValidProject::check(text).unwrap()
}

fn at(seconds: f64) -> Time {
    Time::from_micros_approx((seconds * 1e6) as i64)
}

fn near(a: [f64; 2], b: [f64; 2], most: f64) {
    assert!((a[0] - b[0]).abs() < most && (a[1] - b[1]).abs() < most, "{a:?} {b:?}");
}

/// Where a sheet's place is seen.
fn on(m: &M3, bend: f64, p: [f64; 2]) -> [f64; 2] {
    let q = apply(m, [p[0], p[1], 1.0]);
    through_lens([q[0] / q[2], q[1] / q[2]], bend, ASPECT)
}

#[test]
fn a_camera_is_kept_as_it_was() {
    let c = camera();
    let text = serde_json::to_string(&c).unwrap();
    let back: Camera = serde_json::from_str(&text).unwrap();
    assert_eq!(back, c);
    for (a, b) in back.path.list().iter().zip(shots(40)) {
        assert_eq!(a.time, b.time);
        assert!(length(sub(a.at, b.at)) < 1e-5 && (a.focal - b.focal).abs() < 1e-5);
        let off = product(&a.turn, &transposed(&b.turn));
        assert!((0..3).all(|r| (0..3).all(|c| (off[r][c] - ONE[r][c]).abs() < 3e-6)), "{off:?}");
    }
    assert!(text.len() < 40 * 30 + 24 * 40 + 400, "{} letters", text.len());
    // Through the project's file, and with a second clip of the same camera.
    let p = project(&c, None);
    let again = open_any(&splice_model::migrate::save_native(&p)).unwrap().project;
    assert_eq!(again.clip("a").unwrap().camera.as_deref(), Some(&c));
    assert_eq!(footage(&p, "cafe", at(0.5)).unwrap().id.as_str(), "a");
    assert_eq!(footage(&p, "cafe", at(1.5)).unwrap().id.as_str(), "b");
    assert_eq!(footage(&p, "cafe", at(7.0)).unwrap().id.as_str(), "b");
    assert!(footage(&p, "other", at(1.0)).is_none());
}

#[test]
fn what_is_wrong_is_refused() {
    let good = serde_json::to_value(camera()).unwrap();
    let open = |c: Value, placed: Value| {
        let p = json!({"name": "s", "width": 1920, "height": 1080, "fps": 24,
            "media": [{"id": "m", "name": "m", "src": "m.mp4", "type": "video", "duration": 10}],
            "clips": [{"id": "a", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 1, "in": 1,
                "camera": c, "placed": placed}]});
        open_any(&p.to_string()).and_then(|o| ValidProject::check(o.project)).map(|_| ()).map_err(|e| e.to_string())
    };
    let stands =
        json!({"camera": "cafe", "position": [0, 0, 5], "rotation": [0, 0, 0], "size": 2, "anchor": [0.5, 0.5]});
    assert_eq!(open(good.clone(), stands.clone()), Ok(()));
    for (field, value) in [
        ("path", json!("")),
        ("path", json!("!!")),
        ("path", json!("AAA")),
        ("points", json!("gggggggggggggggggg")),
        ("aspect", json!(0)),
        ("bend", json!(5)),
        ("turns", json!("yes")),
        ("id", json!("")),
        ("file", Value::Null),
        ("error", json!(-1)),
    ] {
        let mut c = good.clone();
        c[field] = value.clone();
        assert!(open(c, stands.clone()).is_err(), "{field} {value}");
    }
    for (field, value) in [
        ("camera", json!(3)),
        ("position", json!([0, 0])),
        ("position", json!([0, 0, 1e9])),
        ("rotation", json!([0, "x", 0])),
        ("size", json!(0)),
        ("anchor", json!([0.5, 99])),
    ] {
        let mut s = stands.clone();
        s[field] = value.clone();
        assert!(open(good.clone(), s).is_err(), "{field} {value}");
    }
    assert!(Path::new(&shots(MAX_FRAMES + 1)).is_err());
    assert!(Path::new(&[]).is_err());
    assert!(Points::new(&vec![points()[0]; MAX_POINTS + 1]).is_err());
    let mut back = shots(3);
    back.swap(0, 2);
    assert!(Path::new(&back).is_err());
}

#[test]
fn a_sheet_is_seen_where_its_places_are() {
    let mut c = camera();
    for bend in [0.0, -0.15] {
        c.bend = bend;
        let shot = c.shot(at(2.0), false);
        let placed = Placed {
            camera: "cafe".into(),
            position: [1.5, 0.4, 5.0],
            rotation: [-30.0, 40.0, 10.0],
            size: 0.4,
            anchor: [0.3, 0.8],
            extra: Default::default(),
        };
        let m = placed.sheet(shot, ASPECT).unwrap();
        let sides = transposed(&turned(placed.rotation));
        for p in [[0.3, 0.8], [0.0, 0.0], [1.0, 1.0], [0.5, 0.2]] {
            let (u, v) = ((p[0] - 0.3) * 0.4, (p[1] - 0.8) * 0.4 / ASPECT);
            let x = splice_model::space::add(
                placed.position,
                splice_model::space::add(times(sides[0], u), times(sides[1], v)),
            );
            let (seen, ahead) = shot.sees(x, bend, ASPECT).unwrap();
            near(on(&m, bend, p), seen, 1e-9);
            assert!((apply(&m, [p[0], p[1], 1.0])[2] - ahead).abs() < 1e-9);
        }
        let ray = shot.ray([0.7, 0.9], bend, ASPECT);
        near(shot.sees(splice_model::space::add(shot.at, times(ray, 4.0)), bend, ASPECT).unwrap().0, [0.7, 0.9], 1e-6);
        assert_eq!(Placed { position: [0.0, 0.0, -5.0], ..placed }.sheet(shot, ASPECT), None, "behind it");
    }
}

#[test]
fn a_floor_is_level_and_what_was_placed_stays_where_it_was_seen() {
    let c = camera();
    let t = at(1.6);
    let faces = c.place(t, [0.5, 0.75], Stands::Faces, [0.5, 1.0]).unwrap();
    assert!(c.place(t, [0.5, 0.75], Stands::Lies, [0.5, 0.5]).unwrap_err().contains("floor first"));
    let before = faces.sheet(c.shot(t, false), ASPECT).unwrap();
    near(on(&before, 0.0, [0.5, 1.0]), [0.5, 0.75], 1e-9);
    // As wide as the picture, turned to the camera.
    near(on(&before, 0.0, [0.0, 1.0]), [0.0, 0.75], 1e-6);

    let p = project(&c, Some(&faces));
    let ctx = CTX;
    let picks: Vec<usize> = (0..12).collect();
    assert!(set_floor(&p, &"a".into(), &[0, 1], None, ctx).is_err(), "two points");
    assert!(set_floor(&p, &"a".into(), &[0, 1, 2], None, ctx).is_err(), "in a line");
    assert!(set_floor(&p, &"a".into(), &[0, 1, 99], None, ctx).is_err());
    let next = set_floor(&p, &"a".into(), &picks, Some(5), ctx).unwrap().unwrap();
    let d = next.clip("a").unwrap().camera.clone().unwrap();
    assert!(Arc::ptr_eq(&d, next.clip("b").unwrap().camera.as_ref().unwrap()), "both pieces have it");
    assert_ne!(d.id, c.id);
    assert_eq!(d.floor, Some(true));
    let list = d.points.list();
    assert!(picks.iter().all(|i| list[*i].at[1].abs() < 1e-4), "level");
    assert!(length(list[5].at) < 1e-4, "its middle is the point that was chosen");
    assert!(list[20].at[1] < -0.5 && d.path.list()[0].at[1] < -1.0, "up is where the camera is");
    let placed = next.clip("t").unwrap().placed.clone().unwrap();
    assert_eq!(placed.camera, d.id);
    let after = placed.sheet(d.shot(t, false), ASPECT).unwrap();
    for p in [[0.0, 0.0], [1.0, 0.0], [0.4, 1.0]] {
        near(on(&before, 0.0, p), on(&after, 0.0, p), 1e-4);
    }

    // On the floor, upright on it, and on the wall.
    let lies = d.place(t, [0.4, 0.8], Stands::Lies, [0.5, 0.5]).unwrap();
    assert!(lies.position[1].abs() < 1e-6 && (lies.rotation[0] + 90.0).abs() < 1e-3, "{lies:?}");
    let shot = d.shot(t, false);
    let flat = lies.sheet(shot, ASPECT).unwrap();
    near(on(&flat, 0.0, [0.5, 0.5]), [0.4, 0.8], 1e-6);
    assert!(on(&flat, 0.0, [0.5, 0.4])[1] < 0.8, "its top is farther away");
    let stands = d.place(t, [0.4, 0.8], Stands::Upright, [0.5, 1.0]).unwrap();
    assert!(stands.position[1].abs() < 1e-6 && stands.rotation[0].abs() < 1e-3 && stands.rotation[2].abs() < 1e-3);
    let (_, wall) = d.seen(t).into_iter().find(|(i, _)| *i == 17).unwrap();
    let wall = d.place(t, wall, Stands::Surface, [0.5, 0.5]).unwrap();
    let away = transposed(&turned(wall.rotation))[2];
    let truth = unit(cross(sub(list[13].at, list[12].at), sub(list[16].at, list[12].at)));
    assert!(dot(away, truth).abs() > 0.9999, "{away:?} {truth:?}");
    assert!(d.place(t, [0.4, 0.1], Stands::Lies, [0.5; 2]).unwrap_err().contains("horizon"));

    // Dragged on its plane it stays on it.
    let to: V3 = d.on_plane(shot, &lies, [0.6, 0.9]).unwrap();
    assert!(to[1].abs() < 1e-6);
    near(shot.sees(to, d.bend, ASPECT).unwrap().0, [0.6, 0.9], 1e-6);
}

/// Points on rubble do not tip a floor over to the side; points that agree are taken at their word.
#[test]
fn a_floor_through_uneven_points_is_level() {
    let lean = |floor: &[V3]| {
        let mut all = points();
        all.iter_mut().zip(floor).for_each(|(p, at)| p.at = *at);
        let c = Camera { points: Points::new(&all).unwrap(), ..camera() };
        let picks: Vec<usize> = (0..floor.len()).collect();
        let next = set_floor(&project(&c, None), &"a".into(), &picks, None, CTX).unwrap().unwrap();
        // (The first picture's way to the right, in the scene with that floor.)
        let right = next.clip("a").unwrap().camera.as_ref().unwrap().path.list()[0].turn[0];
        right[1].asin().to_degrees()
    };
    let rubble = [[-1.0, 1.55, 4.0], [-0.4, 1.48, 4.4], [0.1, 1.35, 5.2], [0.8, 1.2, 4.6], [0.3, 1.52, 3.4]];
    assert!(lean(&rubble).abs() < 3.5, "{}", lean(&rubble));
    let hill = [0, 1, 2, 3, 4].map(|i| {
        let (x, z) = (f64::from(i) * 0.5 - 1.0, 4.0 + f64::from(i % 2));
        [x, 1.5 - 0.2 * x, z]
    });
    assert!((lean(&hill).abs() - 0.2f64.atan().to_degrees()).abs() < 0.05, "{}", lean(&hill));
    assert!((lean(&hill[..3]).abs() - 0.2f64.atan().to_degrees()).abs() < 0.05, "{}", lean(&hill[..3]));
}

#[test]
fn a_camera_that_only_turns_has_no_floor() {
    let mut c = camera();
    c.turns = Some(true);
    let p = project(&c, None);
    let e = set_floor(&p, &"a".into(), &[0, 1, 2, 5], None, CTX).unwrap_err().to_string();
    assert!(e.contains("only turns"), "{e}");
    assert!(model::why_not(&p, p.clip("t").unwrap()).is_none());
    let _: &Project = &p;
}
