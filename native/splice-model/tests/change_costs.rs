//! What somebody sends (`splice_model::change`) costs nobody else more than there is of it, however it
//! was made up.

use std::sync::Arc;
use std::time::Instant;

use serde_json::{Value, json};
use splice_model::camera::{Camera, Lens, Path, Placed, Point, Points, Shot};
use splice_model::change::{Change, Why};
use splice_model::edit::ops::{self, Ctx};
use splice_model::edit::session::Editor;
use splice_model::edit::{Ids, commit};
use splice_model::migrate::{ImportOptions, import_reference};
use splice_model::schema::{Clip, Media, Project};
use splice_model::track::{Sample, Samples, Target};
use splice_model::{Time, ValidProject, follow};

fn base() -> ValidProject {
    let clip = |id: &str, track: i64, start: i64| json!({"id": id, "mediaId": "m", "type": "video", "track": track, "start": start, "duration": 10, "in": 5});
    let v = json!({"name": "P", "width": 1920, "height": 1080, "fps": 25,
        "media": [{"id": "m", "name": "Interview", "src": "/a.mov", "type": "video", "duration": 60}],
        "clips": [clip("a", 1, 0), clip("b", 1, 10)]});
    import_reference(&v, ImportOptions::default()).and_then(|i| i.valid()).expect("valid")
}

/// The best of three, as other programs run as well.
fn took(f: impl Fn()) -> f64 {
    (0..3).map(|_| (Instant::now(), f()).0.elapsed().as_secs_f64()).fold(f64::MAX, f64::min)
}

/// `p` with something changed, and what that is as somebody else gets it.
fn sent(p: &ValidProject, f: impl FnOnce(&mut Project)) -> (Change, ValidProject) {
    let mut next = p.to_project();
    f(&mut next);
    let next = ValidProject::check(next).unwrap();
    let text = serde_json::to_string(&Change::between(p, &next)).unwrap();
    (serde_json::from_str(&text).unwrap(), next)
}

/// Much that lies far down is not copied again for each level that a change goes down beside it.
#[test]
fn far_down_is_not_dear() {
    let took = |levels: usize, list: bool| {
        let with = |x: i64| {
            let deep = (0..levels).fold(json!({"id": "k", "x": x, "much": vec![1; 50_000]}), |v, _| match list {
                true => json!({"id": "k", "a": [v]}),
                false => json!({"a": v}),
            });
            move |p: &mut Project| {
                let mut c = (*p.clips[0]).clone();
                c.extra.insert("zz".into(), deep.clone());
                p.clips.set(0, Arc::new(c));
            }
        };
        let (_, first) = sent(&base(), with(0));
        let (change, next) = sent(&first, with(1));
        assert!(Change::between(&change.on(&first).unwrap(), &next).is_empty());
        took(|| assert!(change.on(&first).is_ok()))
    };
    for (list, most) in [(false, 40), (true, 14)] {
        let (near, far) = (took(1, list), took(most, list));
        assert!(far < 3.0 * near, "{far} s far down, {near} s near the top, lists: {list}");
    }
}

/// When a clip goes that many follow, its other pieces are looked for once, and once for each of those which
/// of the pieces follow it themselves.
#[test]
fn what_many_follow_goes_quickly() {
    const MANY: i64 = 1_200;
    let one = [Sample { time: 0, at: [0.1, 0.5], scale: 1.0, rotation: 0.0 }];
    let track = json!({"file": "x", "runs": [{"anchor": [0.5, 0.5], "path": Samples::new(&one).unwrap()}]});
    let follow = |c: String| json!({"clip": c, "mask": 0, "home": [0.4, 0.5, 0.2, 0.0]});
    let film = |id: &str, lane: i64, start: i64, duration: i64, mask: Value| {
        json!({"id": id, "mediaId": "m", "type": "video", "track": lane, "start": start, "duration": duration, "in": 0,
            "effects": {"masks": [mask]}})
    };
    let of_it = json!({"shape": "ellipse", "track": track});
    let mut clips = vec![film("a", 1, 0, 50, of_it.clone()), film("b", 1, 50, 1, of_it.clone())];
    let mut media =
        vec![json!({"id": "m", "name": "Film", "src": "/f.mov", "type": "video", "duration": 9_000, "fps": 25})];
    // Pieces of it that each follow the one before, every one of an item of its own; and with each a title that
    // follows "a".
    for i in 0..MANY {
        let mut item = media[0].clone();
        item["id"] = json!(format!("m{i}"));
        media.push(item);
        let mut piece = film(&format!("p{i}"), 2, 100 + i, 1, of_it.clone());
        piece["mediaId"] = json!(format!("m{i}"));
        piece["follow"] = follow(if i == 0 { "long0".into() } else { format!("p{}", i - 1) });
        clips.push(piece);
        clips.push(json!({"id": format!("t{i}"), "type": "title", "title": "Here", "track": 3, "start": 100 + i,
            "duration": 1, "in": 0, "follow": follow("a".into())}));
    }
    // And long ones, that all the pieces lead to, of which a mask follows "a".
    for k in 0..40 {
        let mask = json!({"shape": "ellipse", "follow": follow("a".into())});
        let mut long = film(&format!("long{k}"), 4 + k, 100, MANY, mask);
        if k < 39 {
            long["follow"] = follow(format!("long{}", k + 1));
        }
        clips.push(long);
    }
    let v = json!({"name": "P", "width": 1920, "height": 1080, "fps": 25, "clips": clips, "media": media,
        "trackCounts": {"video": 44, "audio": 1}});
    let p = import_reference(&v, ImportOptions::default()).and_then(|i| i.valid()).expect("valid");
    let ctx = Ctx { time: Time::ZERO, selected: None, linking: false, block: None };
    let without = |id: &str| ops::delete_clips(&p, &[id.into()], false, ctx, &mut Ids::counter("z")).unwrap().unwrap();
    let left = without("a");
    for (id, what, on) in [("t0", None, "p0"), ("t1199", None, "p1199"), ("long7", Some(Target::Mask(0)), "a")] {
        assert_eq!(*follow::get_of(left.clip(id).unwrap(), what).unwrap().clip, *on, "{id}");
    }
    let (followed, other) = (took(|| drop(without("a"))), took(|| drop(without("b"))));
    assert!(followed < 5.0 * other, "{followed} s, and {other} s for one that nothing follows");
}

/// When many clips go at once that others follow, the file of each piece that is left is looked up once: the
/// way to it can be long.
#[test]
fn the_files_of_what_is_left_are_looked_up_once() {
    const GONE: i64 = 100;
    let one = [Sample { time: 0, at: [0.1, 0.5], scale: 1.0, rotation: 0.0 }];
    let track = json!({"file": "x", "runs": [{"anchor": [0.5, 0.5], "path": Samples::new(&one).unwrap()}]});
    let item = |id: String| json!({"id": id, "name": "Film", "src": "/f.mov", "type": "video", "duration": 9_000});
    // Subclips of subclips behind many other items, and another one of the same film.
    let mut media = vec![item("m".into())];
    media.extend((0..500).map(|i| item(format!("other{i}"))));
    for i in 0..15 {
        let mut part = item(format!("s{i}"));
        part["parentMediaId"] = json!(if i == 0 { "m".into() } else { format!("s{}", i - 1) });
        media.push(part);
    }
    let mut part = item("g".into());
    part["parentMediaId"] = json!("s13");
    media.push(part);
    let film = |id: String, of: &str, lane: i64, start: i64, duration: i64| {
        json!({"id": id, "mediaId": of, "type": "video", "track": lane, "start": start, "duration": duration, "in": 0,
            "effects": {"masks": [{"shape": "ellipse", "track": track}]}})
    };
    let mut clips = Vec::new();
    for i in 0..GONE {
        clips.push(film(format!("followed{i}"), "g", 1, i, 1));
        clips.push(film(format!("alone{i}"), "g", 2, 1_000 + i, 1));
        clips.push(json!({"id": format!("t{i}"), "type": "title", "title": "Here", "track": 3, "start": i,
            "duration": 1, "in": 0,
            "follow": {"clip": format!("followed{i}"), "mask": 0, "home": [0.4, 0.5, 0.2, 0.0]}}));
    }
    clips.extend((0..200).map(|i| film(format!("left{i}"), "s14", 4 + i % 40, i / 40 * 20, 20)));
    let v = json!({"name": "P", "width": 1920, "height": 1080, "fps": 25, "clips": clips, "media": media,
        "trackCounts": {"video": 44, "audio": 1}});
    let p = import_reference(&v, ImportOptions::default()).and_then(|i| i.valid()).expect("valid");
    let ctx = Ctx { time: Time::ZERO, selected: None, linking: false, block: None };
    let without = |which: &str| {
        let ids: Vec<_> = (0..GONE).map(|i| format!("{which}{i}").into()).collect();
        ops::delete_clips(&p, &ids, false, ctx, &mut Ids::counter("z")).unwrap().unwrap()
    };
    let on = follow::get_of(without("followed").clip("t0").unwrap(), None).map(|f| f.clip.to_string());
    assert!(on.as_ref().is_some_and(|on| on.starts_with("left")), "{on:?}");
    let (followed, alone) = (took(|| drop(without("followed"))), took(|| drop(without("alone"))));
    assert!(followed < 20.0 * alone, "{followed} s, and {alone} s for ones that nothing follows");
}

/// Something that was put onto all clips, off again and on again is looked for in the steps before that
/// without every clip being written out for each of those.
#[test]
fn what_was_there_before_is_quickly_looked_for() {
    let (first, _) = sent(&base(), |p| {
        let mut c = (*p.clips[0]).clone();
        c.extra.insert("zz".into(), json!(vec![0; 300]));
        for i in 0..200 {
            let (id, start) = (format!("k{i}").into(), Time::from_secs(100 + i));
            p.clips.push(Arc::new(Clip { id, start, duration: Time::from_secs(1), ..c.clone() }));
        }
    });
    let took_to_forget = |steps: usize| {
        let mut e = Editor::new(first.on(&base()).unwrap());
        let edit = |e: &mut Editor, f: &dyn Fn(&mut Project)| {
            let mut next = e.project().to_project();
            f(&mut next);
            let next = ValidProject::check(next).unwrap();
            assert!(e.apply(|_, _, _| Ok(Some(next))).unwrap());
        };
        for i in 0..steps {
            edit(&mut e, &|p| p.clips.make_mut(0).volume = Some(0.1 + 0.001 * i as f64));
        }
        let all = |p: &mut Project, v: Option<f64>| {
            for i in 0..p.clips.len() {
                let of = |v| splice_model::schema::ClipColor { brightness: Some(v), ..Default::default() };
                p.clips.make_mut(i).color = v.map(of);
            }
        };
        e.join(true);
        edit(&mut e, &|p| all(p, Some(90.0)));
        let held = e.project().clone();
        edit(&mut e, &|p| all(p, Some(110.0)));
        let back = Change::between(e.project(), &held);
        e.absorb(&back).unwrap();
        took(|| e.clone().forget_lost(&back))
    };
    let (few, many) = (took_to_forget(1), took_to_forget(41));
    assert!(many < 2.3 * few, "{many} s where there are 40 steps more, else {few} s");
}

/// `n` subclips, each of the one before it.
fn chain(p: &mut Project, n: usize) {
    for i in 0..n {
        let mut m: Media = (*p.media[0]).clone();
        m.id = format!("sub{i}").into();
        m.parent_media_id = Some(if i == 0 { "m".into() } else { format!("sub{}", i - 1).into() });
        p.media.push(Arc::new(m));
    }
}

/// Subclips of subclips of subclips, which nobody makes here, do not come into a project that others
/// have open. One that has them goes on as it is.
#[test]
fn a_long_chain_of_subclips_is_not_taken() {
    let p = base();
    let (few, _) = sent(&p, |p| chain(p, 16));
    assert!(few.on(&p).is_ok());
    let (many, has) = sent(&p, |p| chain(p, 17));
    let e = many.on(&p).unwrap_err();
    assert_eq!((e.why, e.to_string().as_str()), (Why::Impossible, "There are too many subclips of one another."));
    let (more, _) = sent(&has, |p| Arc::make_mut(&mut p.media[0]).name = "Another".into());
    assert!(more.on(&has).is_ok());
    // Nor inside a nested sequence.
    let nest = |n: usize| {
        let mut inner = p.to_project();
        chain(&mut inner, n);
        let mut m: Media = (*p.media[0]).clone();
        (m.id, m.src, m.nested_sequence) = ("N".into(), String::new(), Some("s".into()));
        (m.duration, m.nested_project) = (inner.timeline_end(), Some(Box::new(inner)));
        sent(&p, |p| p.media.push(Arc::new(m))).0
    };
    assert!(nest(16).on(&p).is_ok());
    assert_eq!(nest(17).on(&p).unwrap_err().why, Why::Impossible);
}

/// A scene of `n` pieces with things standing in it all along, over each of which goes a pinned copy that
/// is not what they stand in.
fn scene(n: i64) -> ValidProject {
    let shot = |i: i64| {
        let turn = splice_model::space::turn([0.2, 0.01 * i as f64, 0.0]);
        Shot { time: 1_000_000 + 41_667 * i, turn, at: [0.1 * i as f64, 0.0, 0.0], focal: 0.9 }
    };
    let point =
        |i: i32| Point { at: [f64::from(i % 4) - 1.5, 1.5, 3.0 + f64::from(i / 4)], seen: (1_000_000, 3_000_000) };
    let camera = Camera {
        id: "cafe".into(),
        file: "f".into(),
        turns: None,
        zooms: None,
        tripod: None,
        lens: Some(Lens::Unseen),
        aspect: 16.0 / 9.0,
        bend: 0.0,
        error: 0.4,
        fits: 97.0,
        floor: None,
        path: Path::new(&[shot(0), shot(1)]).unwrap(),
        points: Points::new(&(0..12).map(point).collect::<Vec<_>>()).unwrap(),
        extra: Default::default(),
    };
    let mut p = base().to_project();
    let clip = (*p.clips[0]).clone();
    for i in 0..n {
        for (lane, pinned) in [(1, false), (2, true)] {
            let mut c = clip.clone();
            (c.id, c.start, c.duration) = (format!("s{i}-{lane}").into(), Time::from_secs(100 + i), Time::from_secs(1));
            (c.track, c.camera) =
                (splice_model::schema::TrackRef::video(lane).unwrap(), Some(Arc::new(camera.clone())));
            c.corner_pin = pinned.then(|| splice_model::pin::Pin { x1: Some(5.0), ..Default::default() });
            p.clips.push(Arc::new(c));
        }
    }
    for i in 0..THINGS {
        let mut c = clip.clone();
        (c.id, c.start, c.duration) = (format!("t{i}").into(), Time::from_secs(100), Time::from_secs(n));
        c.track = splice_model::schema::TrackRef::video(3 + i as i64).unwrap();
        c.placed = Some(placed(0.0));
        p.clips.push(Arc::new(c));
    }
    p.duration = Some(p.timeline_end());
    ValidProject::check(p).unwrap()
}

/// How many stand in the [`scene`].
const THINGS: usize = 40;

fn placed(x: f64) -> Placed {
    let (camera, extra) = ("cafe".into(), Default::default());
    Placed { camera, position: [x, 0.0, 5.0], rotation: [0.0; 3], size: 2.0, anchor: [0.5, 0.5], extra }
}

/// However many pieces the scene has that things stand in: an edit of something else does not go through
/// them, and one of those things goes through each once.
#[test]
fn a_large_scene_takes_no_time() {
    // How long an edit takes that does `f` to these clips.
    let edit = |p: &ValidProject, clips: std::ops::Range<usize>, f: &dyn Fn(&mut Clip)| {
        let ctx = Ctx { time: Time::ZERO, selected: None, linking: false, block: None };
        let mut next = p.to_project();
        clips.for_each(|i| f(&mut next.clips.make_mut(i)));
        took(|| assert!(commit(p, next.clone(), ctx).unwrap().is_some()))
    };
    let louder: &dyn Fn(&mut Clip) = &|c| c.volume = Some(0.5);
    let times = |n: i64| {
        let p = scene(n);
        let (_, empty) = sent(&p, |p| (0..p.clips.len()).for_each(|i| p.clips.make_mut(i).placed = None));
        let things = p.clips.len() - THINGS..p.clips.len();
        let put = edit(&p, things, &|c| c.placed = Some(placed(1.0)));
        (edit(&p, 0..1, louder), edit(&empty, 0..1, louder), put)
    };
    let (few, many) = (times(200), times(800));
    let (with, without, _) = many;
    assert!(with < 3.0 * without, "another clip: {with} s, and {without} s where nothing stands in the scene");
    assert!(many.2 < 8.0 * few.2, "all that stand in it: {} s, and {} s in one of a fourth", many.2, few.2);
}
