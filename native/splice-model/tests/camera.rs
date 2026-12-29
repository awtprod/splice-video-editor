//! A clip's camera as the project keeps it, and what is placed in its scene.

use std::sync::Arc;

use serde_json::{Value, json};
use splice_model::camera::{
    self as model, Camera, Lens, MAX_FRAMES, MAX_POINTS, Path, Placed, Point, Points, Shot, Stands, footage, set_floor,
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
        tripod: None,
        lens: Some(Lens::Unseen),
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
    assert_eq!(footage(&p, "cafe", None, at(0.5)).unwrap().id.as_str(), "a");
    assert_eq!(footage(&p, "cafe", None, at(1.5)).unwrap().id.as_str(), "b");
    assert_eq!(footage(&p, "cafe", None, at(7.0)).unwrap().id.as_str(), "b");
    assert!(footage(&p, "other", None, at(1.0)).is_none());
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
        ("tripod", json!("perhaps")),
        ("lens", json!("long")),
        ("lens", json!(true)),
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

/// The project of [`project`] as JSON, changed.
fn changed(p: &ValidProject, change: impl FnOnce(&mut Value)) -> ValidProject {
    let mut v: Value = serde_json::from_str(&splice_model::migrate::save_native(p)).unwrap();
    change(&mut v);
    ValidProject::check(open_any(&v.to_string()).unwrap().project).unwrap()
}

/// The clip with this id in a project's JSON.
fn of<'a>(v: &'a mut Value, id: &str) -> &'a mut Value {
    v["clips"].as_array_mut().unwrap().iter_mut().find(|c| c["id"] == id).unwrap()
}

#[test]
fn of_two_copies_of_a_shot_the_one_that_is_seen_counts() {
    // The shot again above, on tracks 3 and 4; "a" and "b" are on track 1.
    let more = |v: &mut Value| {
        for (id, track) in [("low", 3), ("high", 4)] {
            let mut c = of(v, "a").clone();
            (c["id"], c["track"]) = (json!(id), json!(track));
            v["clips"].as_array_mut().unwrap().push(c);
        }
    };
    let p = changed(&project(&camera(), None), more);
    let who = |p: &Project, t: f64| footage(p, "cafe", None, at(t)).unwrap().id.to_string();
    assert_eq!((who(&p, 0.5), who(&p, 1.5)), ("high".into(), "b".into()));
    let off = changed(&p, |v| of(v, "high")["enabled"] = json!(false));
    assert_eq!(who(&off, 0.5), "low");
    let hidden = changed(&off, |v| {
        v["trackState"] = json!({"video:3": {"hidden": true}});
    });
    assert_eq!(who(&hidden, 0.5), "a", "{:?}", hidden.track_state);
    // A copy on a screen is not what others stand in.
    let pinned = changed(&p, |v| of(v, "high")["cornerPin"] = json!({"x1": 9}));
    assert_eq!(who(&pinned, 0.5), "low");
}

/// What an edit may do while a pinned copy of the shot is about: only what this edit itself pins, puts into a
/// scene or places is refused, whatever lies where.
#[test]
fn a_pinned_copy_elsewhere_stops_no_everyday_edit() {
    use splice_model::pin::Pin;
    use splice_model::schema::Clip;
    let c = camera();
    let placed = c.place(at(1.0), [0.5, 0.7], Stands::Faces, [0.5; 2]).unwrap();
    let pin = || Some(Pin { x1: Some(5.0), ..Default::default() });
    let one = |p: &ValidProject, id: &str, f: &dyn Fn(&mut Clip)| -> Project {
        let mut next = p.to_project();
        let i = next.clips.position(id).unwrap_or_else(|| panic!("no {id}"));
        f(&mut next.clips.make_mut(i));
        next
    };
    let longer = |p: &ValidProject| one(p, "t", &|c| c.duration = at(3.0));
    let shorter = |p: &ValidProject| one(p, "a", &|c| c.duration = at(0.5));
    let off = |p: &ValidProject| one(p, "a", &|c| c.enabled = Some(false));
    let gone = |p: &ValidProject| {
        let mut next = p.to_project();
        next.clips.retain(|c| c.id != "a");
        next
    };
    // (What was after it comes into its place.)
    let ripple = |p: &ValidProject| {
        let mut next = p.to_project();
        next.clips.retain(|c| c.id != "a");
        let i = next.clips.position("b").unwrap();
        next.clips.make_mut(i).start = Time::ZERO;
        next
    };
    let hidden = |p: &ValidProject| changed(p, |v| v["trackState"] = json!({"video:1": {"hidden": true}})).to_project();
    // (Another name, as a paste and the second half of a split have.)
    let again = |p: &ValidProject| {
        let mut next = p.to_project();
        let mut c = (**p.clip("b").unwrap()).clone();
        (c.id, c.start, c.track) = ("b2".into(), at(0.5), splice_model::schema::TrackRef::video(8).unwrap());
        next.clips.push(std::sync::Arc::new(c));
        next
    };
    let moved = |p: &ValidProject| one(p, "t", &|c| c.placed.as_mut().unwrap().size *= 2.0);
    let faint = |p: &ValidProject| one(p, "t", &|c| c.opacity = Some(50.0));
    let pinning = |id: &'static str| move |p: &ValidProject| one(p, id, &|c| c.corner_pin = pin());
    let placing = |id: &'static str| {
        let placed = placed.clone();
        move |p: &ValidProject| one(p, id, &|c| c.placed = Some(placed.clone()))
    };
    let unplaced = |id: &'static str| move |v: &mut Value| drop(of(v, id).as_object_mut().unwrap().remove("placed"));
    let bent = |v: &mut Value, id: &str| of(v, id)["cornerPin"] = json!({"x1": 5});

    // The shot is cut in two on track 1: "a" for a second, then "b"; the title "t" is on track 2.
    type Make<'a> = &'a dyn Fn(&mut Value);
    type Edit<'a> = (&'a str, &'a dyn Fn(&ValidProject) -> Project, Option<&'a str>);
    let (corners, scene, itself) =
        (Some("would not go along"), Some("cannot stand in another"), Some("shows that scene itself"));
    let later: Make = &|v| {
        // The pinned part comes after the title.
        of(v, "t")["duration"] = json!(at(1.0));
        bent(v, "b");
    };
    let above: Make = &|v| {
        // At the same time, above the title.
        (of(v, "b")["start"], of(v, "b")["track"]) = (json!(at(0.0)), json!(3));
        bent(v, "b");
    };
    let between: Make = &|v| {
        (of(v, "b")["start"], of(v, "b")["track"], of(v, "t")["track"]) = (json!(at(0.0)), json!(2), json!(4));
        bent(v, "b");
    };
    let partly: Make = &|v| bent(v, "b");
    let apart: Make = &|_| {};
    let (pin_a, pin_b, put_a, put_t) = (pinning("a"), pinning("b"), placing("a"), placing("t"));
    let everyday: [Edit; 9] = [
        ("the title longer", &longer, None),
        ("the footage shorter", &shorter, None),
        ("the footage off", &off, None),
        ("the footage gone", &gone, None),
        ("the footage gone, the rest moved up", &ripple, None),
        ("its track hidden", &hidden, None),
        ("the other copy once more", &again, None),
        ("the title larger in the scene", &moved, None),
        ("the title fainter", &faint, None),
    ];
    let table: [(&str, Make, &[Edit]); 9] = [
        ("later", later, &everyday),
        ("above", above, &everyday),
        ("between", between, &everyday),
        ("for a part of it", partly, &everyday),
        ("nothing is pinned", apart, &everyday),
        ("later", later, &[("the footage pinned", &pin_a, corners), ("itself placed", &put_a, itself)]),
        // (The other one is what it stands in while there is one that is flat.)
        ("above", above, &[("the footage pinned", &pin_a, corners)]),
        ("nothing is pinned", apart, &[("one part pinned", &pin_a, corners), ("the other", &pin_b, corners)]),
        (
            "for a part of it",
            &|v| {
                bent(v, "b");
                unplaced("t")(v);
            },
            &[("the title placed", &put_t, corners)],
        ),
    ];
    let start = project(&c, Some(&placed));
    for (how, make, edits) in table {
        let p = changed(&start, make);
        for (what, edit, refused) in edits {
            let got = splice_model::edit::commit(&p, edit(&p), CTX);
            let why = got.as_ref().err().map(|e| e.message.clone());
            println!("pinned {how}: {what}: {}", why.as_deref().unwrap_or("done"));
            match refused {
                None => assert_eq!(why, None, "pinned {how}: {what}"),
                Some(text) => assert!(why.is_some_and(|w| w.contains(text)), "pinned {how}: {what}"),
            }
        }
    }
    // Footage of a scene something stands in, put into another scene.
    let other = Camera { id: "face".into(), ..c };
    let p = changed(&start, |v| {
        of(v, "b")["camera"] = serde_json::to_value(&other).unwrap();
        of(v, "t")["duration"] = json!(at(1.0));
    });
    let into = one(&p, "a", &|c| c.placed = Some(Placed { camera: "face".into(), ..placed.clone() }));
    let e = splice_model::edit::commit(&p, into, CTX).unwrap_err();
    assert!(e.message.contains(scene.unwrap()), "{}", e.message);
}

#[test]
fn footage_with_something_in_its_scene_is_not_bent() {
    let c = camera();
    let placed = c.place(at(1.0), [0.5, 0.7], Stands::Faces, [0.5; 2]).unwrap();
    let p = project(&c, Some(&placed));
    let edit = |p: &ValidProject, id: &str, f: &dyn Fn(&mut splice_model::schema::Clip)| {
        let mut next = p.to_project();
        let i = next.clips.position(id).unwrap();
        f(&mut next.clips.make_mut(i));
        splice_model::edit::commit(p, next, CTX)
    };
    let pin = splice_model::pin::Pin { x1: Some(5.0), ..Default::default() };
    let bend = |c: &mut splice_model::schema::Clip| c.corner_pin = Some(pin.clone());
    let e = edit(&p, "b", &bend).unwrap_err();
    assert!(e.message.contains("would not go along"), "{}", e.message);
    // Switched off it bends nothing; nor does one on footage that nothing stands in.
    let off = |c: &mut splice_model::schema::Clip| {
        c.corner_pin = Some(splice_model::pin::Pin { enabled: Some(false), ..pin.clone() });
    };
    assert!(edit(&p, "b", &off).unwrap().is_some());
    let free = project(&c, None);
    let bent = edit(&free, "b", &bend).unwrap().unwrap();
    let e = edit(&bent, "t", &|c| c.placed = Some(placed.clone())).unwrap_err();
    assert!(e.message.contains("would not go along"), "{}", e.message);
    // Footage in its own scene, or in another's that something stands in.
    let e = edit(&p, "a", &|c| c.placed = Some(placed.clone())).unwrap_err();
    assert!(e.message.contains("shows that scene itself"), "{}", e.message);
}

#[test]
fn a_pin_is_pasted_with_its_keyframes() {
    use splice_model::edit::attributes::{Attributes, paste_attributes};
    use splice_model::edit::clipboard::copy_clips;
    let key = |t: f64, v: f64| json!({"time": at(t), "value": v});
    let p = changed(&project(&camera(), None), |v| {
        let a = of(v, "a");
        a["cornerPin"] = json!({"x1": 5, "y3": -4});
        a["keyframes"] = json!({"pin.x1": [key(0.0, 5.0), key(0.5, 9.0)], "pin.found": [key(0.0, 1.0)],
            "exposure": [key(0.0, 1.0)]});
        of(v, "b")["keyframes"] = json!({"pin.y2": [key(0.0, 3.0), key(0.5, 1.0)]});
    });
    let motion = Attributes { motion: true, ..Default::default() };
    let paste = |from: &str, to: &str| {
        let set = copy_clips(&p, &[from.into()], false).unwrap();
        paste_attributes(&p, &set, &[to.into()], motion, CTX).unwrap().unwrap().clip(to).unwrap().clone()
    };
    let b = paste("a", "b");
    let names: Vec<&String> = b.keyframes.iter().flatten().map(|k| k.0).collect();
    assert_eq!(names, ["pin.x1", "pin.found"]);
    assert_eq!(b.keyframes.as_ref().unwrap()["pin.x1"], p.clip("a").unwrap().keyframes.as_ref().unwrap()["pin.x1"]);
    assert_eq!(b.corner_pin, p.clip("a").unwrap().corner_pin);
    // Without a pin there: none is left.
    let set = copy_clips(&p, &["t".into()], false).unwrap();
    let b = paste_attributes(&p, &set, &["b".into()], motion, CTX).unwrap().unwrap().clip("b").unwrap().clone();
    assert!(b.keyframes.is_none() && b.corner_pin.is_none(), "{b:?}");
}

#[test]
fn where_a_surface_was_not_found_is_kept_through_cuts() {
    use splice_model::pin::{by_hand, stills};
    let key = |t: f64, v: f64| json!({"time": at(t), "value": v});
    let held = |t: f64, v: f64| json!({"time": at(t), "value": v, "interp": "hold"});
    let frame = at(1.0 / 24.0);
    // Found from its fourth frame to the end of its first half second.
    let p = changed(&project(&camera(), None), |v| {
        of(v, "t")["keyframes"] = json!({"pin.x1": [key(0.125, 5.0), key(0.5, 9.0)],
            "pin.found": [held(0.0, 0.0), held(0.125, 1.0), held(0.5 + 1.0 / 24.0, 0.0)]});
    });
    let said = |c: &splice_model::schema::Clip| -> Vec<(i64, i64)> {
        let n = |t: Time| (t.as_secs_f64() * 24.0).round() as i64;
        stills(c, frame).into_iter().map(|(a, b)| (n(a), n(b))).collect()
    };
    let t = p.clip("t").unwrap();
    assert_eq!(said(t), [(0, 3), (13, 48)]);
    let ctx = Ctx { time: at(1.0), selected: Some("t"), linking: false, block: None };
    let cut = splice_model::edit::ops::split(&p, ctx, &mut splice_model::edit::Ids::counter("s-")).unwrap().unwrap();
    let titles: Vec<_> = cut.clips.iter().filter(|c| c.title.is_some()).map(|c| said(c)).collect();
    assert_eq!(titles, [vec![(0, 3), (13, 24)], vec![(0, 24)]]);
    // Cut while it was found: what the first piece shows when it is made longer again was not.
    let ctx = Ctx { time: at(8.0 / 24.0), selected: Some("t"), linking: false, block: None };
    let cut = splice_model::edit::ops::split(&p, ctx, &mut splice_model::edit::Ids::counter("s-")).unwrap().unwrap();
    let mut piece = (**cut.clip("t").unwrap()).clone();
    assert_eq!(said(&piece), [(0, 3)]);
    piece.duration = at(1.0);
    assert_eq!(said(&piece), [(0, 3), (8, 24)]);
    // Corners given by hand there are as wanted; a pin that nothing was followed for says nothing.
    let mut c = (**t).clone();
    by_hand(&mut c, at(1.0));
    c.keyframes.as_mut().unwrap()["pin.x1"].push(serde_json::from_value(key(2.0, 1.0)).unwrap());
    assert_eq!(said(&c), [(0, 3)]);
    c.keyframes.as_mut().unwrap().shift_remove("pin.found");
    assert_eq!(said(&c), []);
    let wrong = |v: Value| {
        let mut p: Value = serde_json::from_str(&splice_model::migrate::save_native(&p)).unwrap();
        of(&mut p, "t")["keyframes"] = json!({"pin.found": [{"time": at(0.0), "value": v}]});
        open_any(&p.to_string()).is_err()
    };
    assert!(!wrong(json!(1)) && wrong(json!(2)) && wrong(json!("x")));
}

#[test]
fn keyframes_outside_the_followed_time_stay() {
    use splice_model::pin::{by_hand, go_along, settle, stills, taken};
    let key = |t: f64, v: f64| json!({"time": at(t), "value": v});
    let frame = at(1.0 / 24.0);
    let p = changed(&project(&camera(), None), |v| {
        of(v, "t")["keyframes"] = json!({"pin.x1": [key(0.0, 1.0), key(0.75, 2.0), key(1.75, 3.0)], "pin.y2": [key(0.75, 4.0), key(1.0, 5.0)],
                "opacity": [key(1.0, 50.0)]});
    });
    let n = |t: Time| (t.as_secs_f64() * 24.0).round() as i64;
    let said = |c: &splice_model::schema::Clip| -> Vec<(i64, i64)> {
        stills(c, frame).into_iter().map(|(a, b)| (n(a), n(b))).collect()
    };
    let list = |c: &splice_model::schema::Clip, name: &str| -> Vec<(i64, f64)> {
        c.keyframes.as_ref().unwrap()[name].iter().map(|k| (n(k.time), k.value)).collect()
    };
    let new = |v: f64, from: f64| {
        let one = |t: f64| serde_json::from_value(key(t, v)).unwrap();
        vec![("pin.x1".to_string(), vec![one(from), one(from + 23.0 / 24.0)])]
    };
    // Followed from half a second to one and a half, from the user's keyframe at three quarters.
    let mut c = (**p.clip("t").unwrap()).clone();
    assert_eq!(go_along(&mut c, new(7.0, 0.5), (at(0.5), at(1.5)), &[], at(0.75), frame), 1);
    assert_eq!(list(&c, "pin.x1"), [(0, 1.0), (12, 7.0), (35, 7.0), (42, 3.0)]);
    assert_eq!(list(&c, "opacity"), [(24, 50.0)]);
    // The user's own on both sides: nothing stands still that was not wanted so.
    assert_eq!(said(&c), []);
    assert_eq!(list(&c, "pin.found"), [(0, 0.5), (12, 1.0), (36, 0.5)]);

    // Nothing of the user's: outside of it the corners stand still, until they are put somewhere there.
    let mut c = (**p.clip("t").unwrap()).clone();
    c.keyframes = None;
    assert_eq!(go_along(&mut c, new(7.0, 0.5), (at(0.5), at(1.5)), &[], at(0.75), frame), 0);
    assert_eq!(said(&c), [(0, 12), (36, 48)]);
    // Followed again from there on, over a part of what is there.
    let mut more = c.clone();
    assert_eq!(go_along(&mut more, new(8.0, 1.0), (at(1.0), at(2.0)), &[], at(1.75), frame), 1);
    assert_eq!(said(&more), [(0, 12)]);
    by_hand(&mut c, at(1.75));
    assert_eq!(said(&c), [(0, 12)]);
    // Not found for a while: what the user puts in there stays when it is followed again, and is as wanted.
    let gap = [(at(0.75), at(1.25))];
    let whole = || {
        let one = |t: f64| serde_json::from_value(key(t, 6.0)).unwrap();
        vec![("pin.x1".to_string(), [0.0, 17.0 / 24.0, 1.25, 47.0 / 24.0].map(one).into())]
    };
    let mut c = (**p.clip("t").unwrap()).clone();
    c.keyframes = None;
    assert_eq!(go_along(&mut c, whole(), (at(0.0), at(2.0)), &gap, at(0.0), frame), 0);
    assert_eq!(said(&c), [(18, 30)]);
    let put = serde_json::from_value(key(1.0, 9.0)).unwrap();
    c.keyframes.as_mut().unwrap()["pin.x1"].insert(2, put);
    by_hand(&mut c, at(1.0));
    let once = c.clone();
    assert_eq!((said(&c), go_along(&mut c, whole(), (at(0.0), at(2.0)), &gap, at(0.0), frame)), (vec![], 3));
    assert_eq!((c.keyframes.clone(), said(&c)), (once.keyframes.clone(), vec![]));
    // What was found there before goes, as it was not the user's; so does theirs where it is found now.
    let before = [(at(0.25), at(0.5))];
    assert_eq!(go_along(&mut c, whole(), (at(0.0), at(2.0)), &before, at(0.0), frame), 4);
    assert_eq!((said(&c), list(&c, "pin.x1").len()), (vec![(6, 12)], 4));
    go_along(&mut c, whole(), (at(0.0), at(2.0)), &[(at(0.6), at(0.9))], at(0.0), frame);
    assert!(said(&c).len() == 1, "{:?}", said(&c));
    // The keyframe taken away again, or all of them.
    let mut less = once.clone();
    less.keyframes.as_mut().unwrap()["pin.x1"].remove(2);
    taken(&mut less, at(1.0));
    assert_eq!(said(&less), [(18, 30)]);
    // (A file may still say what was found of corners that have no keyframes any more.)
    less.keyframes.as_mut().unwrap().retain(|n, _| n == "pin.found");
    less.corner_pin = Some(splice_model::pin::Pin { x1: Some(9.0), ..Default::default() });
    assert_eq!(said(&less), []);
    let mut none = once.clone();
    none.keyframes.as_mut().unwrap().retain(|n, _| n == "pin.found");
    none.corner_pin = Some(splice_model::pin::Pin { x1: Some(9.0), ..Default::default() });
    by_hand(&mut none, at(0.0));
    assert_eq!(said(&none), []);
    settle(&mut none);
    assert_eq!(none.keyframes, None);
    // All of it was found; then the clip is made longer.
    let mut c = (**p.clip("t").unwrap()).clone();
    c.keyframes = None;
    let ends = vec![(
        "pin.x1".to_string(),
        [0.0, 2.0 - 1.0 / 24.0].map(|t| serde_json::from_value(key(t, 1.0)).unwrap()).into(),
    )];
    go_along(&mut c, ends, (Time::ZERO, at(2.0)), &[], at(0.0), frame);
    assert_eq!(said(&c), []);
    c.duration = at(3.0);
    assert_eq!(said(&c), [(48, 72)]);
    // Something went before it for a quarter of a second.
    let mut c = (**p.clip("t").unwrap()).clone();
    c.keyframes = None;
    go_along(&mut c, new(7.0, 0.5), (at(0.5), at(1.5)), &[(at(0.75), at(1.0))], at(0.5), frame);
    assert_eq!(said(&c), [(0, 12), (18, 24), (36, 48)]);
}
