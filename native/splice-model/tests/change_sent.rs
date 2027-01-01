//! Changes that were written out and read again (`splice_model::change`), as others get them: they
//! do the same there as here, are small and quick, and what is accepted makes a project that opens.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Instant;

use serde_json::{Value, json};
use splice_model::change::{Change, Whole, Why};
use splice_model::edit::ops::{self, ClipPatch, Move};
use splice_model::edit::project_ops::{self, ClipLook};
use splice_model::edit::session::Editor;
use splice_model::edit::{Ids, nest};
use splice_model::migrate::{ImportOptions, import_reference, open_native, save_native};
use splice_model::schema::{Clip, Lut, Media, Project, SCHEMA_VERSION, TrackRef};
use splice_model::{ClipId, MediaId, Time, ValidProject};

/// Three clips of ten seconds one after another on V1, one alone on V2, and a camera's film that has
/// two sound streams.
fn base() -> ValidProject {
    let clip = |id: &str, track: i64, start: i64| json!({"id": id, "mediaId": "m", "type": "video", "track": track, "start": start, "duration": 10, "in": 5});
    let v = json!({"name": "P", "width": 1920, "height": 1080, "fps": 25,
        "media": [{"id": "m", "name": "Interview", "src": "/a.mov", "type": "video", "duration": 60},
            {"id": "cam", "name": "Cam", "src": "/c.mxf", "type": "video", "duration": 60, "audioChannels": 2, "audioStreams": 2}],
        "clips": [clip("a", 1, 0), clip("b", 1, 10), clip("c", 1, 20), clip("over", 2, 40)]});
    import_reference(&v, ImportOptions::default()).and_then(|i| i.valid()).expect("valid")
}

fn session(p: &ValidProject, who: &str) -> Editor {
    let mut e = Editor::new(p.clone());
    e.ids = Ids::counter(who);
    e
}

fn sent(c: &Change) -> Change {
    serde_json::from_str(&serde_json::to_string(c).unwrap()).unwrap()
}

/// What differs, as somebody else gets it.
fn between(was: &ValidProject, now: &ValidProject) -> Change {
    sent(&Change::between(was, now))
}

fn read(v: Value) -> Change {
    serde_json::from_value(v).expect("a change")
}

fn written_change(c: &Change) -> Value {
    serde_json::to_value(c).unwrap()
}

fn written(p: &Project) -> Value {
    serde_json::to_value(Project { duration: None, ..p.clone() }).unwrap()
}

fn look(e: &mut Editor, clip: &str, look: &ClipLook) {
    assert!(e.apply(|p, ctx, _| project_ops::set_clip_look(p, clip, look, ctx)).expect("an edit"));
}

fn opacity(v: f64) -> ClipLook {
    ClipLook { opacity: Some(v), ..Default::default() }
}

fn volume(e: &mut Editor, clip: &str, v: f64) {
    let patch = ClipPatch { volume: Some(v), ..Default::default() };
    assert!(e.apply(|p, ctx, _| ops::update_clip(p, clip, &patch, ctx)).expect("an edit"));
}

fn delete(e: &mut Editor, clip: &str) {
    assert!(e.apply(|p, ctx, ids| ops::delete_clips(p, &[ClipId::from(clip)], false, ctx, ids)).expect("an edit"));
}

/// `base` with clips "a" and "b" nested, and the item they are in.
fn with_a_nest() -> (ValidProject, MediaId) {
    let p = base();
    let mut e = session(&p, "n");
    let mut taken = Default::default();
    nest::all_ids(&p, &mut taken);
    let clips = [ClipId::from("a"), ClipId::from("b")];
    let nested = |p: &ValidProject, ctx: ops::Ctx<'_>, ids: &mut Ids| {
        nest::nest_selection(p, &clips, true, "Opening", 0, &taken, ids, &mut None, ctx)
    };
    assert!(e.apply(nested).unwrap());
    let m = e.project().media.iter().find(|m| m.nested_project.is_some()).unwrap().id.clone();
    (e.project().clone(), m)
}

fn inside(p: &ValidProject, m: &MediaId) -> ValidProject {
    ValidProject::check(p.media_by_id(m).unwrap().nested_project.as_deref().unwrap().clone()).unwrap()
}

/// A field that is `null` in one's own project is one that is not there in what others got.
#[test]
fn a_clip_that_was_sent_is_the_same_clip() {
    let p = base();
    let mut me = session(&p, "x");
    me.time = Time::from_secs(60);
    assert!(me.apply(|p, ctx, ids| ops::add_to_timeline(p, "cam", ctx, ids)).unwrap());
    let one = me.project().clone();
    let theirs = between(&p, &one).on(&p).unwrap();
    assert!(Change::between(&theirs, &one).is_empty());

    // I take it off again, or undo that I put it there.
    let new = one.clips.iter().find(|c| c.media_id.as_deref() == Some("cam")).unwrap().id.to_string();
    delete(&mut me, &new);
    assert_eq!(between(&one, me.project()).on(&theirs).expect("it is as it was").clips.len(), 4);
    // They take it off, and I get that.
    let mut ben = session(&theirs, "y");
    delete(&mut ben, &new);
    let mut mine = session(&one, "z");
    mine.absorb(&between(&theirs, ben.project())).expect("it is as it was");
    assert_eq!(mine.project().clips.len(), 4);
}

#[test]
fn a_field_that_is_null_is_not_there() {
    let p = base();
    let with = |v: Option<Value>, in_clip: bool| {
        let mut q = p.to_project();
        if let Some(v) = v {
            if in_clip {
                let mut c = (**p.clip("a").unwrap()).clone();
                c.extra.insert("zz".into(), v);
                q.clips.set(0, Arc::new(c));
            } else {
                q.extra.insert("zz".into(), v);
            }
        }
        ValidProject::check(q).unwrap()
    };
    for in_clip in [false, true] {
        let states = [None, Some(Value::Null), Some(json!(1)), Some(json!({"q": null})), Some(json!([null, 1]))];
        for (a, b) in states.iter().flat_map(|a| states.iter().map(move |b| (a, b))) {
            let (was, now) = (with(a.clone(), in_clip), with(b.clone(), in_clip));
            let c = Change::between(&was, &now);
            assert_eq!(sent(&c), c, "{a:?} to {b:?}");
            let got = sent(&c).on(&was).unwrap_or_else(|e| panic!("{a:?} to {b:?}: {e}"));
            assert!(Change::between(&got, &now).is_empty(), "{a:?} to {b:?}");
        }
        let nothing = [(None, Some(Value::Null)), (Some(json!([{"k": 1}])), Some(json!([{"k": 1, "n": null}])))];
        for (a, b) in nothing {
            assert!(Change::between(&with(a, in_clip), &with(b.clone(), in_clip)).is_empty(), "{b:?}");
        }
    }
}

/// `-0.0` and `0.0` are the same number.
#[test]
fn minus_nought_is_nought() {
    let p = base();
    let mut me = session(&p, "x");
    volume(&mut me, "a", 0.0);
    let first = me.project().clone();
    let patch = ClipPatch { volume: Some(-0.0), color_label: Some("blue".into()), ..Default::default() };
    assert!(me.apply(|p, ctx, _| ops::update_clip(p, "a", &patch, ctx)).unwrap());
    let then = me.project().clone();
    assert!(then.clip("a").unwrap().volume.is_some_and(f64::is_sign_negative));
    let theirs = between(&first, &then).on(&first).unwrap();
    delete(&mut me, "a");
    assert_eq!(between(&then, me.project()).on(&theirs).expect("it is as it was").clips.len(), 3);
}

/// What others send does not say what version of the format this Splice's project is.
#[test]
fn a_project_stays_one_that_opens() {
    let (p, m) = with_a_nest();
    let item = written(&p)["media"].as_array().unwrap().iter().find(|x| x["id"] == m.as_str()).unwrap().clone();
    for version in [json!(999), json!(0), json!(1), json!("x")] {
        let set = json!({"fields": {"schemaVersion": {"set": [null, version]}}});
        let mut new = item.clone();
        new["id"] = json!("another");
        new["nestedProject"]["schemaVersion"] = version.clone();
        for c in [
            set.clone(),
            json!({"media": {"changed": [[m.as_str(), {"nested": set}]]}}),
            json!({"media": {"changed": [[m.as_str(), {"fields": {"nestedProject": set}}]]}}),
            json!({"media": {"added": [[null, new]]}}),
        ] {
            let Ok(q) = read(c.clone()).on(&p) else { continue };
            assert_eq!(q.schema_version, SCHEMA_VERSION, "{c}");
            let again = open_native(&save_native(&q)).unwrap_or_else(|e| panic!("{c}: {e}"));
            assert_eq!(written(&again), written(&q), "{c}");
        }
    }
}

#[test]
fn one_thing_is_told_of_once() {
    let p = base();
    let c = written(&p)["clips"][0].clone();
    let marker = |id: &str, name: &str| json!({"id": id, "name": name, "time": "1"});
    for twice in [
        json!({"clips": {"changed": [["a", {"fields": {}}], ["a", {"fields": {}}]]}}),
        json!({"clips": {"gone": [["a", 1], ["a", 1]]}}),
        json!({"clips": {"gone": [["a", 1]], "changed": [["a", {"fields": {}}]]}}),
        json!({"media": {"changed": [["m", {}], ["m", {}]]}}),
        json!({"fields": {"markers": {"items": {"changed": [["k", {"fields": {}}], ["k", {"fields": {}}]]}}}}),
    ] {
        let e = read(twice.clone()).on(&p).expect_err(&twice.to_string());
        assert_eq!(e.why, Why::Impossible, "{twice}");
    }
    // Two new ones by one name are two different ones.
    let mut other = c.clone();
    (other["id"], other["start"]) = (json!("n"), json!("70"));
    let mut third = other.clone();
    third["start"] = json!("90");
    let e = read(json!({"clips": {"added": [[null, other], [null, third]]}})).on(&p).unwrap_err();
    assert_eq!(e.why, Why::There);
    let list =
        json!({"fields": {"markers": {"items": {"added": [[null, marker("k", "x")], ["k", marker("k", "y")]]}}}});
    assert_eq!(read(list).on(&p).unwrap_err().why, Why::There);
    // Nor one that is there already, just as it is: each time would cost as much as there is of it.
    let mut p = p.to_project();
    p.extra.insert("shots".into(), json!([marker("k", "x")]));
    let p = ValidProject::check(p).unwrap();
    let all = written(&p);
    for (list, in_fields) in [("clips", false), ("media", false), ("shots", true)] {
        let there = &all[list][0];
        let items = json!({"added": [[null, there], [null, there]]});
        let twice = if in_fields { json!({"fields": {list: {"items": items}}}) } else { json!({list: items}) };
        let e = read(twice).on(&p).expect_err(list);
        assert_eq!((e.why, e.at.join(" ")), (Why::There, format!("{list} {}", there["id"].as_str().unwrap())));
    }
}

/// Something new that is there already, just as it is, is in nobody's way.
#[test]
fn what_is_there_already_is_no_clash() {
    let mut p = base().to_project();
    p.extra.insert("shots".into(), json!([{"id": "k", "name": "x"}]));
    let p = ValidProject::check(p).unwrap();
    let all = written(&p);
    for (list, in_fields) in [("clips", false), ("media", false), ("shots", true)] {
        let added = |field: &str, v: Value| {
            let mut new = all[list][0].clone();
            new[field] = v;
            let items = json!({"added": [[null, new]]});
            read(if in_fields { json!({"fields": {list: {"items": items}}}) } else { json!({list: items}) })
        };
        // (Also with a field that is `null`, which is not there.)
        for (field, v) in [("name", all[list][0]["name"].clone()), ("zz", Value::Null)] {
            let next = added(field, v).on(&p).unwrap_or_else(|e| panic!("{list}, {field}: {e}"));
            assert!(between(&p, &next).is_empty(), "{list}, {field}");
        }
        assert_eq!(added("zz", json!(1)).on(&p).unwrap_err().why, Why::There, "{list}");
    }
}

/// A nest that an item gets, loses, or has another of is told of, and clashes as other fields do.
#[test]
fn a_nest_comes_and_goes() {
    let (p, m) = with_a_nest();
    let i = p.media.iter().position(|x| x.id == m).unwrap();
    let with = |f: &dyn Fn(&mut Option<Box<Project>>)| {
        let mut q = p.to_project();
        let item = Arc::make_mut(&mut q.media[i]);
        f(&mut item.nested_project);
        if item.nested_project.is_none() {
            item.src = "/rendered.mov".into();
        }
        ValidProject::check(q).unwrap()
    };
    let none = with(&|n| *n = None);
    let theirs = with(&|n| n.as_mut().unwrap().name = "theirs".into());
    for (was, now) in [(&p, &none), (&none, &p), (&none, &theirs)] {
        let c = between(was, now);
        assert!(c.ends_nest(&m));
        assert_eq!(written(&c.on(was).unwrap()), written(now));
    }
    assert!(!between(&p, &theirs).ends_nest(&m));
    // One rendered it, the other worked on in it: neither is lost without a word.
    assert_eq!(between(&p, &none).on(&theirs).unwrap_err().field(), Some("nestedProject"));
    assert_eq!(between(&p, &theirs).on(&none).unwrap_err().why, Why::Gone);
    // Two gave it a nest, each their own.
    assert!(between(&none, &p).on(&theirs).is_err());
}

/// How long an item with a nest is follows from the nest that the two made together.
#[test]
fn two_people_change_the_length_of_a_nest() {
    let (p, m) = with_a_nest();
    let inner = inside(&p, &m);
    // The nest with another clip of its first one at each of these places.
    let grown = |more: &[(&str, i64, i64)]| {
        let mut q = inner.to_project();
        for (name, at, track) in more {
            let mut c = (*inner.clips[0].as_ref()).clone();
            c.id = ClipId::from(*name);
            c.start = Time::from_secs(*at);
            c.track = TrackRef::from_signed(*track).unwrap();
            q.clips.push(Arc::new(c));
        }
        let q = ValidProject::check(q).unwrap();
        ValidProject::check(nest::with_nest(&p, &m, &q)).unwrap()
    };
    let says = |p: &ValidProject| p.media_by_id(&m).unwrap().duration;
    let as_written_back =
        |p: &ValidProject| says(&ValidProject::check(nest::with_nest(p, &m, &inside(p, &m))).unwrap());

    // Both make it longer, on tracks of their own.
    let (one, two) = (grown(&[("p1", 30, 2)]), grown(&[("q1", 35, 3)]));
    for (first, second) in [(&one, &two), (&two, &one)] {
        let both = between(&p, second).on(first).expect("nothing is in the way");
        assert_eq!(both.media_by_id(&m).unwrap().nested_project.as_ref().unwrap().clips.len(), 4);
        assert_eq!(says(&both), Time::from_secs(45));
        assert_eq!(as_written_back(&both), says(&both));
    }
    // One takes away its end, the other puts something in before that.
    let long = grown(&[("far", 70, 1)]);
    let mut short = session(&inside(&long, &m), "x");
    delete(&mut short, "far");
    let short = ValidProject::check(nest::with_nest(&long, &m, short.project())).unwrap();
    let more = grown(&[("far", 70, 1), ("mid", 50, 2)]);
    for (first, second) in [(&short, &more), (&more, &short)] {
        let both = between(&long, second).on(first).expect("nothing is in the way");
        assert_eq!(says(&both), Time::from_secs(60));
    }
    // Or it is as long as what one of the clips of it uses, which is no news either.
    let used = |p: &ValidProject| {
        let mut q = p.to_project();
        let clip = (**p.clips.iter().find(|c| c.media_id.as_ref() == Some(&m)).unwrap()).clone();
        for (name, start, seconds) in [("most", 200, 90), ("less", 400, 20)] {
            let (id, start, duration) = (name.into(), Time::from_secs(start), Time::from_secs(seconds));
            q.clips.push(Arc::new(Clip { id, start, duration, ..clip.clone() }));
        }
        let i = q.media.iter().position(|x| x.id == m).unwrap();
        Arc::make_mut(&mut q.media[i]).duration = Time::from_secs(90);
        ValidProject::check(q).unwrap()
    };
    let (was, one, two) = (used(&long), used(&short), used(&more));
    for (first, second) in [(&one, &two), (&two, &one)] {
        let c = between(&was, second);
        assert_eq!(written_change(&c)["media"]["changed"][0][1].get("fields"), None);
        assert_eq!(says(&c.on(first).unwrap()), Time::from_secs(90));
        assert_eq!(as_written_back(first), Time::from_secs(90));
    }
    // A length that does not follow from the nest is told, and stays.
    let mut own = more.to_project();
    let i = own.media.iter().position(|x| x.id == m).unwrap();
    Arc::make_mut(&mut own.media[i]).duration = Time::from_secs(300);
    let own = ValidProject::check(own).unwrap();
    assert_eq!(says(&between(&long, &own).on(&long).unwrap()), Time::from_secs(300));
}

/// How long a nest is follows from what is in it. Two may have it otherwise all the same (a step that
/// is taken back brings back the old one): that is no difference, and in nobody's way.
#[test]
fn a_nest_has_no_length_to_differ_in() {
    let (p, m) = with_a_nest();
    let i = p.media.iter().position(|x| x.id == m).unwrap();
    let edit = |f: &dyn Fn(&mut Project)| {
        let mut q = p.to_project();
        f(&mut q);
        ValidProject::check(q).unwrap()
    };
    let nest = |q: &mut Project, i: usize, f: &dyn Fn(&mut Project)| {
        f(Arc::make_mut(&mut q.media[i]).nested_project.as_deref_mut().expect("a nest"));
    };
    // With another nest in it.
    let of_length = |length: Option<Time>| {
        edit(&|q| {
            let mut deep = (*p.media[i]).clone();
            (deep.id, deep.nested_sequence) = ("deep".into(), Some("sequence-deep".into()));
            nest(q, i, &|n| {
                n.media.push(Arc::new(deep.clone()));
                n.duration = length;
                let last = n.media.len() - 1;
                nest(n, last, &|n| n.duration = length);
            });
        })
    };
    let here = of_length(Some(Time::from_secs(20)));
    let gone = edit(&|q| {
        q.clips.retain(|c| c.media_id.as_ref() != Some(&m));
        q.media.remove(i);
    });
    let rendered = edit(&|q| {
        let item = Arc::make_mut(&mut q.media[i]);
        (item.nested_project, item.src) = (None, "/rendered.mov".into());
    });
    for length in [None, Some(Time::from_secs(7))] {
        let there = of_length(length);
        assert!(between(&here, &there).is_empty());
        for (a, b) in [(&here, &there), (&there, &here)] {
            for next in [&gone, &rendered] {
                assert_eq!(written(&between(a, next).on(b).expect("it is the same")), written(next));
            }
            assert!(between(b, &between(&gone, a).on(b).expect("it is there already")).is_empty());
        }
    }
}

fn lut(seed: usize) -> Arc<Lut> {
    let size = 33usize;
    let data: Vec<f64> = (0..size * size * size * 3).map(|i| ((i + seed) % 997) as f64 / 997.0).collect();
    Arc::new(serde_json::from_value(json!({"size": size, "data": data, "title": format!("look {seed}")})).unwrap())
}

/// `p` with `l` on these of its clips.
fn graded(p: &ValidProject, l: &Arc<Lut>, clips: &[&str]) -> ValidProject {
    let mut q = p.to_project();
    for c in clips {
        let i = q.clips.position(c).unwrap();
        q.clips.make_mut(i).color.get_or_insert_with(Default::default).lut = Some(l.clone());
    }
    ValidProject::check(q).unwrap()
}

fn lut_of<'a>(p: &'a ValidProject, clip: &str) -> Option<&'a Arc<Lut>> {
    p.clip(clip).unwrap().color.as_ref()?.lut.as_ref()
}

/// How many LUTs there are in memory for the clips of `p`.
fn held(p: &ValidProject) -> usize {
    p.clips.iter().filter_map(|c| lut_of(p, &c.id)).map(Arc::as_ptr).collect::<HashSet<_>>().len()
}

const ALL: [&str; 4] = ["a", "b", "c", "over"];

/// The samples of a LUT are sent to somebody once, when they get it, and are in memory once.
#[test]
fn a_lut_is_sent_once() {
    let size = |c: &Change| serde_json::to_string(c).unwrap().len();
    let (p, l) = (base(), lut(0));
    let samples = serde_json::to_string(&*l).unwrap().len();
    let with = graded(&p, &l, &ALL);
    let given = between(&p, &with);
    assert!(size(&given) < samples + 3000, "{} for one of {samples}", size(&given));
    let mut ben = session(&p, "y");
    ben.absorb(&given).unwrap();
    assert_eq!((written(ben.project()) == written(&with), held(ben.project())), (true, 1));

    // Work on clips that have it is told without it, and it stays one.
    let mut me = session(&with, "x");
    for (i, c) in ALL.into_iter().enumerate() {
        let was = me.project().clone();
        volume(&mut me, c, 0.5);
        look(&mut me, c, &opacity(10.0 + i as f64));
        let step = between(&was, me.project());
        assert!(size(&step) < 1000, "{} for one step", size(&step));
        ben.absorb(&step).unwrap();
    }
    // A copy of such a clip, and one that is taken away.
    let was = me.project().clone();
    let mut q = was.to_project();
    let mut copy = (**was.clip("a").unwrap()).clone();
    (copy.id, copy.start) = (ClipId::from("copy"), Time::from_secs(100));
    q.clips.push(Arc::new(copy));
    me.replace_current(ValidProject::check(q).unwrap());
    delete(&mut me, "over");
    ben.absorb(&between(&was, me.project())).unwrap();
    assert_eq!((written(ben.project()) == written(me.project()), held(ben.project())), (true, 1));

    // Another one instead of it, and none. Two who choose another each are in each other's way.
    let (was, other) = (me.project().clone(), graded(me.project(), &lut(1), &["b"]));
    ben.absorb(&between(&was, &other)).unwrap();
    assert_eq!((lut_of(ben.project(), "b"), held(ben.project())), (Some(&lut(1)), 2));
    let third = between(&was, &graded(&was, &lut(2), &["b"]));
    assert_eq!(third.on(ben.project()).unwrap_err().why, Why::Changed);
    let mut q = other.to_project();
    let b = q.clips.position("b").unwrap();
    q.clips.make_mut(b).color.as_mut().unwrap().lut = None;
    let none = ValidProject::check(q).unwrap();
    ben.absorb(&between(&other, &none)).unwrap();
    assert_eq!((lut_of(ben.project(), "b"), held(ben.project())), (None, 1));
}

/// The same for the LUTs of media items, and in nests, and in a whole project that is sent.
#[test]
fn luts_of_items_and_in_nests() {
    let (p, m) = with_a_nest();
    let l = lut(0);
    let first = inside(&p, &m).clips[0].id.clone();
    let inner = graded(&inside(&p, &m), &l, &[&first]);
    let mut q = nest::with_nest(&p, &m, &inner);
    let i = q.media.iter().position(|x| x.id == "m").unwrap();
    Arc::make_mut(&mut q.media[i]).input_lut = Some(l.clone());
    let with = graded(&ValidProject::check(q).unwrap(), &l, &["c"]);

    let pointers = |p: &ValidProject| {
        let own = p.media_by_id("m").unwrap().input_lut.as_ref().map(Arc::as_ptr);
        let nested = p.media_by_id(&m).unwrap().nested_project.as_ref().unwrap().clip(&first).cloned();
        let nested = nested.and_then(|c| c.color.as_ref()?.lut.as_ref().map(Arc::as_ptr));
        [own, nested, lut_of(p, "c").map(Arc::as_ptr)]
    };
    let got = between(&p, &with).on(&p).unwrap();
    assert_eq!(written(&got), written(&with));
    assert!(pointers(&got).iter().all(|p| p.is_some() && *p == pointers(&got)[0]), "one for all of them");
    // Work around the item, and on it.
    let mut me = session(&with, "x");
    let name = project_ops::MediaPatch { name: Some("Ada".into()), ..Default::default() };
    assert!(me.apply(|p, ctx, _| project_ops::update_media(p, &["m".into(), m.clone()], &name, ctx)).unwrap());
    let step = between(&with, me.project());
    assert!(serde_json::to_string(&step).unwrap().len() < 1000);
    assert_eq!(written(&step.on(&got).unwrap()), written(me.project()));
    // The nest goes, and comes back with what is in it.
    let mut gone = with.to_project();
    let at = gone.media.iter().position(|x| x.id == m).unwrap();
    let item = Arc::make_mut(&mut gone.media[at]);
    (item.nested_project, item.src) = (None, "/rendered.mov".into());
    let gone = ValidProject::check(gone).unwrap();
    for (was, now) in [(&with, &gone), (&gone, &with)] {
        assert_eq!(written(&between(was, now).on(was).unwrap()), written(now));
    }

    let text = serde_json::to_string(&Whole::of(&with)).unwrap();
    let samples = serde_json::to_string(&*l).unwrap().len();
    assert!(text.len() < samples + 6000, "{} for one of {samples}", text.len());
    let whole = serde_json::from_str::<Whole>(&text).unwrap().open().unwrap();
    assert_eq!(written(&whole), written(&with));
    assert!(pointers(&whole).iter().all(|p| p.is_some() && *p == pointers(&whole)[0]), "one for all of them");
}

/// Names of LUTs that somebody else sent are not taken on trust.
#[test]
fn luts_that_are_not_what_they_are_called() {
    let p = base();
    let with = graded(&p, &lut(0), &["a", "b"]);
    let good = serde_json::to_value(Change::between(&p, &with)).unwrap();
    let name = good["luts"].as_object().unwrap().keys().next().unwrap().clone();
    let other = serde_json::to_value(&*lut(1)).unwrap();
    let whole = serde_json::to_value(Whole::of(&with)).unwrap();
    let open = |v: &Value| serde_json::from_value::<Whole>(v.clone()).unwrap().open();
    assert!(read(good.clone()).on(&p).is_ok() && open(&whole).is_ok());
    let swaps: [&dyn Fn(&mut Value); 4] = [
        // It is not there, it is another one, or only says that it is it, or cannot be one.
        &|v| *v = json!({}),
        &|v| v[&name] = other.clone(),
        &|v| v[&name] = json!({"size": 0, "data": [], "standsFor": name}),
        &|v| v[&name]["data"][0] = json!(99),
    ];
    for (i, swap) in swaps.iter().enumerate() {
        let (mut c, mut w) = (good.clone(), whole.clone());
        swap(&mut c["luts"]);
        swap(&mut w["luts"]);
        assert_eq!(read(c).on(&p).unwrap_err().why, Why::Impossible, "case {i}");
        assert!(open(&w).is_err(), "case {i}");
    }
    // How long it is follows from what is in it, whatever they say.
    let mut long = whole.clone();
    long["project"]["duration"] = json!("7");
    assert_eq!(open(&long).unwrap().duration, Some(with.timeline_end()));
    // Something that is of the wrong version, or not a project that can be.
    for (at, bad) in [("/project/schemaVersion", json!(1)), ("/project/clips/0/duration", json!("-1"))] {
        let mut w = whole.clone();
        *w.pointer_mut(at).unwrap() = bad;
        assert!(serde_json::from_value::<Whole>(w).ok().is_none_or(|w| w.open().is_err()), "{at}");
    }
}

/// A timeline of `n` clips, pictures on V1 to V8 each linked with their sound.
fn long(n: usize) -> ValidProject {
    let mut clips = Vec::new();
    for i in 0..n / 2 {
        let (lane, at) = (1 + i as i64 % 8, i as i64 / 8);
        for (kind, track) in [("video", lane), ("audio", -lane)] {
            clips.push(json!({"id": format!("{kind}{i}"), "mediaId": "m", "type": kind, "track": track, "start": at,
                "duration": 1, "in": 5, "linkGroup": format!("g{i}")}));
        }
    }
    let v = json!({"name": "Long", "width": 1920, "height": 1080, "fps": 25, "clips": clips,
        "media": [{"id": "m", "name": "Interview", "src": "/a.mov", "type": "video", "duration": 60, "audioChannels": 2}],
        "trackCounts": {"video": 8, "audio": 8}});
    import_reference(&v, ImportOptions::default()).and_then(|i| i.valid()).expect("valid")
}

/// How much longer `f` takes for eight times as much: 8 where it is told in order, 64 where all is
/// gone through for each. (The best of three, as other programs run as well.)
fn grows(f: impl Fn(usize) -> Box<dyn Fn()>, n: usize) -> f64 {
    let took = |n: usize| {
        let run = f(n);
        (0..3).map(|_| (Instant::now(), run()).0.elapsed().as_secs_f64()).fold(f64::MAX, f64::min)
    };
    let small = took(n).max(1e-5);
    took(8 * n) / small
}

/// Much at a time takes as long as there is of it, not the square of that.
#[test]
fn bulk_edits_stay_quick() {
    const FEW: f64 = 30.0;
    let unlinked = |n: usize| -> Box<dyn Fn()> {
        let p = long(n);
        let ids: Vec<ClipId> = p.clips.iter().map(|c| c.id.clone()).collect();
        let mut e = session(&p, "x");
        assert!(e.apply(|p, ctx, fresh| ops::toggle_link(p, &ids, ctx, fresh).map(|r| r.map(|(n, _)| n))).unwrap());
        let (c, now) = (Change::between(&p, e.project()), e.project().clone());
        Box::new(move || assert_eq!(c.on(&p).unwrap().clips.len(), now.clips.len()))
    };
    let captions = |n: usize| -> Box<dyn Fn()> {
        let p = base();
        let with = |by: usize| {
            let line = |i: usize| json!({"id": format!("k{i}"), "text": "line", "start": format!("{}", i * 3 + by), "duration": "2"});
            let mut q = p.to_project();
            q.captions = serde_json::from_value((0..n).map(line).collect()).unwrap();
            ValidProject::check(q).unwrap()
        };
        let (a, b) = (with(0), with(1));
        let (moved, made) = (Change::between(&a, &b), Change::between(&p, &a));
        Box::new(move || {
            assert_eq!(moved.on(&a).unwrap().captions, b.captions);
            assert_eq!(made.on(&p).unwrap().captions, a.captions);
        })
    };
    // Each new one before all the others: a short text that has much done.
    let first = |n: usize| -> Box<dyn Fn()> {
        let p = long(2_000);
        let mut c = serde_json::to_value(&**p.clip("video1").unwrap()).unwrap();
        c.as_object_mut().unwrap().remove("linkGroup");
        let new = (0..n).map(|i| {
            (c["id"], c["start"]) = (json!(format!("h{i}")), json!(format!("{}", 1000 + i)));
            json!([null, c])
        });
        let many = read(json!({"clips": {"added": new.collect::<Vec<_>>()}}));
        Box::new(move || assert_eq!(many.on(&p).unwrap().clips.len(), 2_000 + n))
    };
    // Fields that this Splice does not know, all taken away; and a great many nests, all changed.
    let fields = |n: usize| -> Box<dyn Fn()> {
        let p = base();
        let mut with = p.to_project();
        with.extra = (0..n).map(|i| (format!("x{i}"), json!(1))).collect();
        let with = ValidProject::check(with).unwrap();
        let away = between(&with, &p);
        Box::new(move || assert!(away.on(&with).unwrap().extra.is_empty()))
    };
    // (Each with a clip of it on the timeline.)
    let nests = |n: usize| -> Box<dyn Fn()> {
        let (p, m) = with_a_nest();
        let clip = (**p.clips.iter().find(|c| c.media_id.as_ref() == Some(&m)).unwrap()).clone();
        let called = |name: &str| {
            let mut q = p.to_project();
            let mut item = (**p.media_by_id(&m).unwrap()).clone();
            item.nested_project.as_mut().unwrap().name = name.into();
            for i in 0..n {
                (item.id, item.nested_sequence) = (format!("many{i}").into(), Some(format!("sequence-{i}").into()));
                q.media.push(Arc::new(item.clone()));
                let (start, duration) = (Time::from_secs(i as i64 + 60), Time::from_secs(1));
                let of = Some(item.id.clone());
                q.clips.push(Arc::new(Clip {
                    id: format!("of{i}").into(),
                    media_id: of,
                    start,
                    duration,
                    ..clip.clone()
                }));
            }
            ValidProject::check(q).unwrap()
        };
        let (a, b) = (called("One"), called("Two"));
        let c = between(&a, &b);
        Box::new(move || assert!(between(&c.on(&a).unwrap(), &b).is_empty()))
    };
    // Items that are each a part of the next, one of which is renamed.
    let parts = |n: usize| -> Box<dyn Fn()> {
        let mut a = base().to_project();
        for i in 0..n {
            let of = if i + 1 == n { "m".into() } else { format!("item{}", i + 1) };
            let id = format!("item{i}").into();
            a.media.push(Arc::new(Media { id, parent_media_id: Some(of.into()), ..(*a.media[0]).clone() }));
        }
        let mut b = a.clone();
        Arc::make_mut(&mut b.media[1]).name = "Another".into();
        let (a, b) = (ValidProject::check(a).unwrap(), ValidProject::check(b).unwrap());
        let c = between(&a, &b);
        Box::new(move || assert!(between(&c.on(&a).unwrap(), &b).is_empty()))
    };
    for (what, by) in [
        ("unlinked", grows(unlinked, 1_000)),
        ("captions", grows(captions, 500)),
        ("first", grows(first, 1_000)),
        ("fields", grows(fields, 1_500)),
        ("nests", grows(nests, 1_000)),
        ("parts", grows(parts, 1_000)),
    ] {
        assert!(by < FEW, "{what}: eight times as much takes {by:.0} times as long");
    }
}

/// Many clips change as quickly if each is of another item, far down the list, or all are of one with
/// much in it.
#[test]
fn what_item_clips_are_of_takes_no_time() {
    const CLIPS: usize = 500;
    const ITEMS: usize = 30_000;
    const LARGE: usize = 20_000;
    let mut p = base().to_project();
    let item = |p: &mut Project, id: String, much: usize| {
        let mut item = (*p.media[0]).clone();
        item.id = id.into();
        item.extra.insert("zz".into(), json!((0..much).collect::<Vec<_>>()));
        p.media.push(Arc::new(item));
    };
    item(&mut p, "large".into(), LARGE);
    (0..ITEMS).for_each(|i| item(&mut p, format!("item{i}"), 0));
    let took = |of: &dyn Fn(usize) -> String| {
        let mut a = p.clone();
        let mut clip = (**p.clips.find("over").unwrap()).clone();
        clip.keyframes = serde_json::from_value(json!({"opacity": [{"time": "0", "value": 10.0}]})).unwrap();
        for i in 0..CLIPS {
            let (id, start) = (format!("one{i}").into(), Time::from_secs(10 * (i as i64 + 6)));
            a.clips.push(Arc::new(Clip { id, start, media_id: Some(of(i).into()), ..clip.clone() }));
        }
        let mut b = a.clone();
        (0..b.clips.len()).for_each(|i| b.clips.make_mut(i).volume = Some(0.5));
        let (a, b) = (ValidProject::check(a).unwrap(), ValidProject::check(b).unwrap());
        let c = between(&a, &b);
        let once = || (Instant::now(), c.on(&a).unwrap()).0.elapsed().as_secs_f64();
        (0..3).map(|_| once()).fold(f64::MAX, f64::min)
    };
    let one = took(&|_| "m".into());
    let own = took(&|i| format!("item{}", ITEMS - 1 - i));
    let large = took(&|_| "large".into());
    assert!(own < 4.0 * one && large < 4.0 * one, "of one {one} s, of their own {own} s, of a large one {large} s");
}

/// One thing that is lost is looked for in all steps that came after it, each of which moved every
/// clip there is, without all of what they did being gone through each time.
#[test]
fn one_thing_that_is_lost_is_quickly_found() {
    const STEPS: usize = 40;
    let p = long(1_000);
    let mut e = session(&p, "x");
    volume(&mut e, "video400", 0.5);
    let before = e.project().clone();
    for i in 0..STEPS {
        let second = Time::from_secs(1);
        let on: Vec<Move> = (e.project().clips.iter())
            .map(|c| Move { id: c.id.clone(), start: c.start + second, track: c.track.signed() })
            .collect();
        assert!(e.apply(|p, ctx, _| ops::move_clips(p, &on, ctx)).unwrap(), "{i}");
    }
    let mut without = e.project().to_project();
    let i = without.clips.position("video400").unwrap();
    without.clips.make_mut(i).volume = p.clip("video400").unwrap().volume;
    let back = between(e.project(), &ValidProject::check(without).unwrap());
    e.absorb(&back).unwrap();
    let took = |f: &dyn Fn()| {
        let once = || (Instant::now(), f()).0.elapsed().as_secs_f64();
        (0..3).map(|_| once()).fold(f64::MAX, f64::min)
    };
    let lost = took(&|| {
        let mut e = e.clone();
        e.forget_lost(&back);
        assert_eq!(e.undo_depth(), STEPS);
    });
    let one_step = took(&|| assert!(!Change::between(&before, e.project()).is_empty()));
    assert!(lost < 8.0 * one_step, "{lost} s for {STEPS} steps, {one_step} s to tell what one did");
}

/// Something was taken off and another put there, in two steps, and neither held: then there is nothing
/// of them to undo, and what was there stays when others go back to it. Where the first of them held and
/// only what was done to it after that did not, the first can still be undone.
#[test]
fn what_was_taken_off_and_put_on_again_is_forgotten() {
    let (p, nest) = with_a_nest();
    type Put = Box<dyn Fn(&mut Project, Option<usize>)>;
    let one = |p: &mut Project, id: &str, f: &dyn Fn(&mut Clip)| {
        let i = p.clips.position(id).unwrap();
        f(&mut p.clips.make_mut(i));
    };
    let colour = move |p: &mut Project, k: Option<usize>| {
        one(p, "c", &|c: &mut Clip| {
            c.color = k.map(|k| {
                let lut = Some(lut(k));
                splice_model::schema::ClipColor { lut, ..Default::default() }
            });
        });
    };
    // (Another colour with the LUT that it had before.)
    let brighter = move |p: &mut Project, k: Option<usize>| {
        one(p, "c", &|c: &mut Clip| {
            c.color = k.map(|k| {
                let (lut, brightness) = (Some(lut(9)), Some(100.0 + k as f64));
                splice_model::schema::ClipColor { lut, brightness, ..Default::default() }
            });
        });
    };
    let marks = |p: &mut Project, k: Option<usize>| {
        p.marks = k.map(|k| serde_json::from_value(json!({"in": k.to_string(), "out": "9"})).unwrap());
    };
    let own = |p: &mut Project, k: Option<usize>| {
        let m = Arc::make_mut(&mut p.media[0]);
        m.extra.shift_remove("zz");
        k.map(|k| m.extra.insert("zz".into(), json!({"k": k, "of": "mine"})));
        m.input_lut = k.map(lut);
    };
    let of = nest.clone();
    let inside = move |p: &mut Project, k: Option<usize>| {
        let i = p.media.iter().position(|m| m.id == of).unwrap();
        marks(Arc::make_mut(&mut p.media[i]).nested_project.as_deref_mut().unwrap(), k);
    };
    let kinds: [(&str, Put); 5] = [
        ("a colour", Box::new(colour)),
        ("a brighter colour", Box::new(brighter)),
        ("marks", Box::new(marks)),
        ("an item's", Box::new(own)),
        ("in a nest", Box::new(inside)),
    ];
    for (what, put) in &kinds {
        let with = |p: &ValidProject, k: Option<usize>| {
            let mut next = p.to_project();
            put(&mut next, k);
            ValidProject::check(next).unwrap()
        };
        let go = |e: &mut Editor, k: Option<usize>| {
            let next = with(e.project(), k);
            assert!(e.apply(|_, _, _| Ok(Some(next))).unwrap(), "{what}");
        };
        let lose = |e: &mut Editor, without: &ValidProject, next: &ValidProject| {
            let was = e.project().clone();
            e.absorb(&between(&was, next)).unwrap();
            e.forget_lost(&between(&was, without));
        };
        let start = with(&p, Some(1));
        // Taken off, and another put there. Ben had put a third there.
        let mut anna = session(&start, "x");
        volume(&mut anna, "over", 0.5);
        let before = anna.project().clone();
        go(&mut anna, None);
        go(&mut anna, Some(2));
        let theirs = with(&before, Some(3));
        lose(&mut anna, &before, &theirs);
        assert!(anna.undo_depth() == 1 && *anna.project() == theirs, "{what}: {}", anna.undo_depth());
        anna.absorb(&between(&theirs, &before)).unwrap();
        assert!(anna.try_undo().unwrap());
        assert!(*anna.project() == start, "{what}");

        // Put there where nothing was, which held, and then changed, which did not: in one step or two.
        for joined in [false, true] {
            let nothing = with(&p, None);
            let mut anna = session(&nothing, "x");
            volume(&mut anna, "over", 0.5);
            let first = anna.project().clone();
            anna.join(joined);
            go(&mut anna, Some(1));
            let held = anna.project().clone();
            go(&mut anna, Some(2));
            anna.join(false);
            lose(&mut anna, &held, &held);
            assert!(anna.undo_depth() == 2 && *anna.project() == held, "{what} {joined}: {}", anna.undo_depth());
            assert!(anna.try_undo().unwrap());
            assert!(*anna.project() == first, "{what} {joined}");
        }
    }
}

/// A step is lost while the one after it is still being added to, and others did a part of the lost one as
/// well: nothing of it is left to undo then either, and what they take away later does not come back.
#[test]
fn what_others_did_a_part_of_is_forgotten_before_an_open_step_too() {
    let p = base();
    for how in ["an edit", "typed", "joined"] {
        let (mut anna, mut ben) = (session(&p, "x"), session(&p, "y"));
        let both = ["a", "b"].map(ClipId::from);
        assert!(anna.apply(|p, ctx, ids| ops::delete_clips(p, &both, false, ctx, ids)).unwrap());
        anna.typing((how == "typed").then(|| "volume".into()));
        anna.join(how == "joined");
        volume(&mut anna, "over", 0.5);
        // Ben has deleted one of the two, and changed the other.
        delete(&mut ben, "a");
        volume(&mut ben, "b", 0.7);
        let (with, mut without) = (anna.project().clone(), session(&p, "x"));
        volume(&mut without, "over", 0.5);
        anna.absorb(&between(&with, &between(&p, without.project()).on(ben.project()).unwrap())).unwrap();
        anna.forget_lost(&between(&with, without.project()));
        assert_eq!(anna.undo_depth(), 1, "{how}");
        let was = ben.project().clone();
        delete(&mut ben, "b");
        anna.absorb(&between(&was, ben.project())).unwrap();
        while anna.try_undo().unwrap() {}
        assert!(*anna.project() == *ben.project(), "{how}");
    }
    // What held of an earlier step, before others changed the same, can still be undone.
    let mut anna = session(&p, "x");
    volume(&mut anna, "b", 0.1);
    anna.join(true);
    volume(&mut anna, "over", 0.5);
    let mut ben = session(anna.project(), "y");
    volume(&mut ben, "b", 0.7);
    anna.absorb(&between(anna.project(), ben.project())).unwrap();
    volume(&mut anna, "b", 0.1);
    // (That was too late, and then Ben made it the same.)
    anna.forget_lost(&between(anna.project(), ben.project()));
    assert_eq!(anna.undo_depth(), 2);
    let undone = [(); 2].map(|()| anna.try_undo().map_err(|e| e.message));
    let volumes = ["b", "over"].map(|c| anna.project().clip(c).unwrap().volume);
    assert_eq!((undone, volumes), ([Ok(true), Ok(true)], [None, None]));
}

/// Where a step that changed every clip was lost, the steps that went before and after are told by what
/// they did to each, and not by all that is in it.
#[test]
fn a_loss_in_every_clip_is_quickly_told() {
    const STEPS: usize = 8;
    let p = long(1_500);
    let all = |e: &mut Editor, f: &dyn Fn(&mut Clip)| {
        let mut next = e.project().to_project();
        (0..next.clips.len()).for_each(|i| f(&mut next.clips.make_mut(i)));
        let next = ValidProject::check(next).unwrap();
        assert!(e.apply(|_, _, _| Ok(Some(next))).unwrap());
    };
    let moved: &dyn Fn(&mut Clip) = &|c| c.start += Time::from_secs(1);
    let louder: &dyn Fn(&mut Clip) = &|c| c.volume = Some(c.volume.unwrap_or(1.0) / 2.0);
    for (kept, lost) in [(moved, louder), (louder, moved)] {
        let (mut anna, mut without) = (session(&p, "x"), session(&p, "x"));
        for i in 0..STEPS {
            [&mut anna, &mut without].into_iter().for_each(|e| all(e, kept));
            if i == STEPS / 2 {
                all(&mut anna, lost);
            }
        }
        let was = anna.project().clone();
        let back = between(&was, without.project());
        anna.absorb(&back).unwrap();
        let took =
            |f: &dyn Fn()| (0..3).map(|_| (Instant::now(), f()).0.elapsed().as_secs_f64()).fold(f64::MAX, f64::min);
        let told = took(&|| assert!(!Change::between(&was, without.project()).is_empty()));
        let lost = took(&|| anna.clone().forget_lost(&back));
        anna.forget_lost(&back);
        assert_eq!(anna.undo_depth(), STEPS);
        while anna.try_undo().unwrap() {
            assert!(without.try_undo().unwrap());
            assert!(Change::between(anna.project(), without.project()).is_empty());
        }
        assert!(lost < STEPS as f64 * told, "{lost} s for {STEPS} steps, {told} s to tell what differs");
    }
}
