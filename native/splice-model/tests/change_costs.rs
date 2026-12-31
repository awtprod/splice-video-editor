//! What somebody sends (`splice_model::change`) costs nobody else more than there is of it, however it
//! was made up.

use std::sync::Arc;
use std::time::Instant;

use serde_json::json;
use splice_model::camera::{Camera, Lens, Path, Placed, Point, Points, Shot};
use splice_model::change::{Change, Why};
use splice_model::edit::commit;
use splice_model::edit::ops::Ctx;
use splice_model::migrate::{ImportOptions, import_reference};
use splice_model::schema::{Clip, Media, Project};
use splice_model::{Time, ValidProject};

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
