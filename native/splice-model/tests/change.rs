//! Several people in one project (`splice_model::change`, `Editor::absorb`): what each does is laid
//! onto what the others did, in full or not at all, and undo takes back only one's own.

use std::sync::Arc;

use serde_json::{Value, json};
use splice_model::change::{Change, Why};
use splice_model::edit::ops::{self, ClipPatch, Move};
use splice_model::edit::project_ops::{self, ClipLook, MediaPatch};
use splice_model::edit::session::Editor;
use splice_model::edit::{Ids, nest};
use splice_model::migrate::{ImportOptions, import_reference};
use splice_model::schema::Project;
use splice_model::{ClipId, MediaId, Time, ValidProject};

/// Three clips of ten seconds one after another on V1, and one alone on V2.
fn base() -> ValidProject {
    let clip = |id: &str, track: i64, start: i64| json!({"id": id, "mediaId": "m", "type": "video", "track": track, "start": start, "duration": 10, "in": 5});
    let v = json!({"name": "P", "width": 1920, "height": 1080, "fps": 25,
        "media": [{"id": "m", "name": "Interview", "src": "/a.mov", "type": "video", "duration": 60}],
        "clips": [clip("a", 1, 0), clip("b", 1, 10), clip("c", 1, 20), clip("over", 2, 40)]});
    import_reference(&v, ImportOptions::default()).and_then(|i| i.valid()).expect("valid")
}

/// A session of one of them, whose new ids nobody else makes.
fn session(p: &ValidProject, who: &str) -> Editor {
    let mut e = Editor::new(p.clone());
    e.ids = Ids::counter(who);
    e
}

fn id(s: &str) -> ClipId {
    ClipId::from(s)
}

fn change(e: &mut Editor, clip: &str, patch: ClipPatch) {
    assert!(e.apply(|p, ctx, _| ops::update_clip(p, clip, &patch, ctx)).expect("an edit"));
}

fn volume(v: f64) -> ClipPatch {
    ClipPatch { volume: Some(v), ..Default::default() }
}

fn opacity(e: &mut Editor, clip: &str, v: f64) {
    let look = ClipLook { opacity: Some(v), ..Default::default() };
    assert!(e.apply(|p, ctx, _| project_ops::set_clip_look(p, clip, &look, ctx)).expect("an edit"));
}

fn delete(e: &mut Editor, clip: &str, ripple: bool) {
    assert!(e.apply(|p, ctx, ids| ops::delete_clips(p, &[id(clip)], ripple, ctx, ids)).expect("an edit"));
}

fn put(e: &mut Editor, clip: &str, start: i64, track: i32) -> splice_model::Result<bool> {
    let m = Move { id: id(clip), start: Time::from_secs(start), track };
    e.apply(|p, ctx, _| ops::move_clips(p, std::slice::from_ref(&m), ctx))
}

fn names(p: &Project) -> Vec<&str> {
    p.clips.iter().map(|c| c.id.as_str()).collect()
}

#[test]
fn different_things_and_different_fields_of_one_thing_go_together() {
    let p = base();
    let (mut anna, mut ben) = (session(&p, "x"), session(&p, "y"));
    change(&mut anna, "a", volume(0.5));
    delete(&mut anna, "c", false);
    opacity(&mut ben, "a", 25.0);
    ben.time = Time::from_secs(45);
    assert!(ben.apply(ops::add_marker).unwrap());

    let theirs = Change::between(&p, ben.project());
    anna.absorb(&theirs).expect("nothing is in the way");
    let a = anna.project().clip("a").unwrap();
    assert_eq!((a.volume, a.opacity), (Some(0.5), Some(25.0)));
    assert_eq!(names(anna.project()), ["a", "b", "over"]);
    assert_eq!(anna.project().markers.iter().flatten().count(), 1);

    // Markers of both, each kept.
    let mut again = session(&p, "z");
    assert!(again.apply(ops::add_marker).unwrap());
    let both = Change::between(&p, again.project()).on(anna.project()).unwrap();
    assert_eq!(both.markers.iter().flatten().count(), 2);
}

#[test]
fn the_same_thing_done_twice_is_done_once() {
    let p = base();
    let (mut anna, mut ben) = (session(&p, "x"), session(&p, "y"));
    for e in [&mut anna, &mut ben] {
        delete(e, "b", false);
        change(e, "a", volume(0.5));
    }
    anna.absorb(&Change::between(&p, ben.project())).expect("both wanted the same");
    assert_eq!(names(anna.project()), ["a", "c", "over"]);
}

#[test]
fn where_both_changed_the_same_nothing_is_done_and_it_says_what() {
    let p = base();
    let (mut anna, mut ben) = (session(&p, "x"), session(&p, "y"));
    change(&mut anna, "a", volume(0.5));
    change(&mut ben, "a", volume(0.75));
    opacity(&mut ben, "b", 50.0);
    let theirs = Change::between(&p, ben.project());
    let e = theirs.on(anna.project()).unwrap_err();
    assert_eq!((e.clip(), e.field(), e.why), (Some("a"), Some("volume"), Why::Changed));
    let before = anna.project().clone();
    assert!(anna.absorb(&theirs).is_err());
    assert!(ValidProject::ptr_eq(&before, anna.project()), "all of it or nothing");
    // Asked to, what is free is done.
    let (free, left) = theirs.as_far_as_free(anna.project());
    assert_eq!(left.len(), 1);
    assert_eq!(
        (free.clip("a").unwrap().volume, free.clip("b").unwrap().opacity),
        (Some(0.5), Some(50.0)),
        "what was there first stays"
    );

    // One takes away what the other works on: either way round.
    let (mut anna, mut ben) = (session(&p, "x"), session(&p, "y"));
    delete(&mut anna, "a", false);
    change(&mut ben, "a", volume(0.75));
    let gone = Change::between(&p, ben.project()).on(anna.project()).unwrap_err();
    assert_eq!((gone.clip(), gone.why), (Some("a"), Why::Gone));
    let changed = Change::between(&p, anna.project()).on(ben.project()).unwrap_err();
    assert_eq!((changed.clip(), changed.why), (Some("a"), Why::Changed));
}

/// Neither touched what the other did, but two clips cannot be in one place.
#[test]
fn what_cannot_be_together_is_refused() {
    let p = base();
    let (mut anna, mut ben) = (session(&p, "x"), session(&p, "y"));
    assert!(put(&mut anna, "over", 50, 1).unwrap());
    assert!(put(&mut ben, "c", 55, 1).unwrap());
    let e = Change::between(&p, ben.project()).on(anna.project()).unwrap_err();
    assert_eq!(e.why, Why::Impossible);
    assert!(e.to_string().contains("already has a clip there"), "{e}");
    // The item a clip is of is taken away by the other.
    let (mut anna, mut ben) = (session(&p, "x"), session(&p, "y"));
    for c in ["a", "b", "c", "over"] {
        delete(&mut anna, c, false);
    }
    assert!(anna.apply(|p, ctx, _| project_ops::remove_media(p, &[MediaId::from("m")], ctx)).unwrap());
    ben.time = Time::from_secs(60);
    assert!(ben.apply(|p, ctx, ids| ops::add_to_timeline(p, "m", ctx, ids)).unwrap());
    assert_eq!(Change::between(&p, ben.project()).on(anna.project()).unwrap_err().why, Why::Impossible);
}

/// A ripple moves everything after it; what somebody else did to one of those clips stays.
#[test]
fn a_ripple_takes_others_work_along() {
    let p = base();
    let (mut anna, mut ben) = (session(&p, "x"), session(&p, "y"));
    delete(&mut anna, "a", true);
    opacity(&mut ben, "c", 50.0);
    anna.absorb(&Change::between(&p, ben.project())).unwrap();
    let c = anna.project().clip("c").unwrap();
    assert_eq!((c.start, c.opacity), (Time::from_secs(10), Some(50.0)));
    assert!(anna.try_undo().unwrap());
    let c = anna.project().clip("c").unwrap();
    assert_eq!((c.start, c.opacity), (Time::from_secs(20), Some(50.0)));
}

#[test]
fn undo_and_redo_are_of_ones_own_steps_alone() {
    let p = base();
    let (mut anna, mut ben) = (session(&p, "x"), session(&p, "y"));
    change(&mut anna, "a", volume(0.5));
    change(&mut anna, "b", volume(0.5));
    opacity(&mut ben, "a", 25.0);
    anna.absorb(&Change::between(&p, ben.project())).unwrap();
    assert_eq!(anna.undo_depth(), 2, "theirs is no step");
    change(&mut anna, "c", volume(0.5));

    let of = |e: &Editor| ["a", "b", "c"].map(|c| e.project().clip(c).unwrap().volume.unwrap_or(1.0));
    let theirs = |e: &Editor| e.project().clip("a").unwrap().opacity;
    for left in [[0.5, 0.5, 1.0], [0.5, 1.0, 1.0], [1.0, 1.0, 1.0]] {
        assert!(anna.try_undo().unwrap());
        assert_eq!((of(&anna), theirs(&anna)), (left, Some(25.0)));
    }
    assert!(!anna.try_undo().unwrap());
    // More comes in between undo and redo.
    let mut third = session(anna.project(), "z");
    opacity(&mut third, "b", 75.0);
    anna.absorb(&Change::between(anna.project(), third.project())).unwrap();
    for done in [[0.5, 1.0, 1.0], [0.5, 0.5, 1.0], [0.5, 0.5, 0.5]] {
        assert!(anna.try_redo().unwrap());
        assert_eq!(of(&anna), done);
    }
    assert!(!anna.try_redo().unwrap());
    assert_eq!((theirs(&anna), anna.project().clip("b").unwrap().opacity), (Some(25.0), Some(75.0)));
}

/// A step whose thing somebody else has changed since is given up, with a word; the one before
/// it can still be undone.
#[test]
fn a_step_that_others_have_overtaken_is_given_up() {
    let p = base();
    let mut anna = session(&p, "x");
    change(&mut anna, "b", volume(0.5));
    change(&mut anna, "a", volume(0.5));
    let mut ben = session(anna.project(), "y");
    change(&mut ben, "a", volume(0.75));
    anna.absorb(&Change::between(anna.project(), ben.project())).unwrap();
    let e = anna.try_undo().unwrap_err();
    assert_eq!(e.code, splice_model::Code::Overtaken);
    assert!(e.message.contains("Interview"), "{}", e.message);
    assert_eq!(anna.project().clip("a").unwrap().volume, Some(0.75));
    assert!(anna.try_undo().unwrap());
    assert_eq!(anna.project().clip("b").unwrap().volume, p.clip("b").unwrap().volume);
    assert_eq!(anna.project().clip("a").unwrap().volume, Some(0.75));
    assert!(!anna.try_undo().unwrap());
}

/// (Where work is shared it may turn out that a step did not hold: it is as if it had been taken back.)
#[test]
fn a_step_that_others_took_back_is_none_to_undo() {
    let p = base();
    let mut ann = session(&p, "a");
    opacity(&mut ann, "b", 50.0);
    let kept = ann.project().clone();
    delete(&mut ann, "c", false);
    let back = Change::between(ann.project(), &kept);
    ann.absorb(&back).unwrap();
    assert!(ann.undo());
    let opacity = |e: &Editor| e.project().clip("b").unwrap().opacity;
    assert_eq!(opacity(&ann), p.clip("b").unwrap().opacity, "the step before it was taken back");
    assert_eq!(names(ann.project()), names(&p));
    assert!(!ann.undo());
    assert!(ann.redo());
    assert_eq!(opacity(&ann), Some(50.0));
    assert!(!ann.redo(), "nor does it come back");
    assert_eq!(names(ann.project()), names(&p));
}

/// What is joined, or typed letter by letter, is one step also when theirs comes in between.
#[test]
fn a_step_goes_on_while_others_work() {
    let p = base();
    for typed in [false, true] {
        let mut anna = session(&p, "x");
        change(&mut anna, "b", volume(0.5));
        let on = |e: &mut Editor, on: bool| if typed { e.typing(on.then(|| "volume".into())) } else { e.join(on) };
        on(&mut anna, true);
        change(&mut anna, "a", volume(0.1));
        on(&mut anna, false);
        let mut ben = session(anna.project(), "y");
        opacity(&mut ben, "c", 50.0);
        anna.absorb(&Change::between(anna.project(), ben.project())).unwrap();
        on(&mut anna, true);
        change(&mut anna, "a", volume(0.12));
        on(&mut anna, false);
        assert_eq!(anna.undo_depth(), 2);
        assert!(anna.try_undo().unwrap());
        let was = |c: &str| anna.project().clip(c).unwrap().volume;
        assert_eq!((was("a"), was("b")), (p.clip("a").unwrap().volume, Some(0.5)));
        assert_eq!(anna.project().clip("c").unwrap().opacity, Some(50.0));
        assert!(anna.try_undo().unwrap());
        assert_eq!(anna.project().clip("b").unwrap().volume, p.clip("b").unwrap().volume);
        assert_eq!(anna.project().clip("c").unwrap().opacity, Some(50.0));
    }
}

/// With nobody else there, undo then redo is the very same state, as it always was.
#[test]
fn alone_nothing_is_different() {
    let mut e = session(&base(), "x");
    change(&mut e, "a", volume(0.5));
    let now = e.project().clone();
    e.absorb(&Change::default()).unwrap();
    assert!(e.undo() && e.redo());
    assert!(ValidProject::ptr_eq(&now, e.project()));
}

#[test]
fn work_in_a_nested_sequence_goes_together_with_work_around_it() {
    let p = base();
    let mut e = session(&p, "x");
    let mut taken = Default::default();
    nest::all_ids(&p, &mut taken);
    let clips = [id("a"), id("b")];
    let nested = |p: &ValidProject, ctx: ops::Ctx<'_>, ids: &mut Ids| {
        nest::nest_selection(p, &clips, true, "Opening", 0, &taken, ids, &mut None, ctx)
    };
    assert!(e.apply(nested).unwrap());
    let p = e.project().clone();
    let media = p.media.iter().find(|m| m.nested_project.is_some()).unwrap().id.clone();
    let inside = |p: &ValidProject| p.media_by_id(&media).unwrap().nested_project.as_deref().unwrap().clone();
    let write = |p: &ValidProject, inner: &Editor| {
        let next = nest::with_nest(p, &media, inner.project());
        ValidProject::check(next).unwrap()
    };
    let first = inside(&p).clips[0].id.clone();
    let mut anna = session(&ValidProject::check(inside(&p)).unwrap(), "x");
    let mut ben = session(&ValidProject::check(inside(&p)).unwrap(), "y");
    change(&mut anna, &first, volume(0.5));
    opacity(&mut ben, &first, 50.0);
    let mut cleo = session(&p, "z");
    change(&mut cleo, "c", volume(0.25));

    let all = [write(&p, &anna), write(&p, &ben), cleo.project().clone()];
    let mut now = p.clone();
    for one in &all {
        now = Change::between(&p, one).on(&now).expect("nothing is in the way");
    }
    let c = inside(&now).clip(&first).unwrap().clone();
    assert_eq!((c.volume, c.opacity), (Some(0.5), Some(50.0)));
    assert_eq!(now.clip("c").unwrap().volume, Some(0.25));

    // Told apart for somebody who has the nest open: what is in it, and what is around it.
    let mut change = Change::between(&p, &now);
    let within = change.take_nested(&media);
    let theirs = within.on(&ValidProject::check(inside(&p)).unwrap()).unwrap();
    assert_eq!(theirs.clip(&first).unwrap().opacity, Some(50.0));
    let around = change.on(&p).unwrap();
    assert_eq!((around.clip("c").unwrap().volume, inside(&around)), (Some(0.25), inside(&p)));
    assert!(!change.ends_nest(&media));
}

/// Only the very same values count as set once more, not something else of the same kind: also in a nest.
#[test]
fn a_number_that_is_drawn_along_is_told_from_others() {
    let p = base();
    let step = |e: &mut Editor, edit: &dyn Fn(&mut Editor)| {
        let was = e.project().clone();
        edit(e);
        Change::between(&was, e.project())
    };
    type Edit<'e> = &'e dyn Fn(&mut Editor);
    let edits: [(&str, Edit, bool); 6] = [
        ("the same", &|e| change(e, "a", volume(0.6)), true),
        ("another setting", &|e| opacity(e, "a", 50.0), false),
        ("another clip", &|e| change(e, "b", volume(0.6)), false),
        (
            "another clip away too",
            &|e| {
                change(e, "a", volume(0.6));
                delete(e, "b", false);
            },
            false,
        ),
        ("the clip away", &|e| delete(e, "a", false), false),
        ("more than that", &|e| change(e, "a", ClipPatch { speed: Some(2.0), ..volume(0.6) }), false),
    ];
    let within = |c: &Change, was: &ValidProject| {
        // (What `c` does, done in a nest.)
        let mut item = (*was.media[0]).clone();
        (item.id, item.src, item.nested_project) = ("n".into(), String::new(), Some(Box::new(was.to_project())));
        let around = Project { media: vec![Arc::new(item)], clips: Default::default(), ..was.to_project() };
        let mut next = around.clone();
        Arc::make_mut(&mut next.media[0]).nested_project = Some(Box::new(c.on(was).unwrap().to_project()));
        Change::between(&around, &next)
    };
    for (what, edit, same) in edits {
        let mut e = session(&p, "x");
        let first = step(&mut e, &|e| change(e, "a", volume(0.5)));
        let after = e.project().clone();
        let next = step(&mut e, edit);
        assert_eq!(first.sets_the_same(&next), same, "{what}");
        assert_eq!(within(&first, &p).sets_the_same(&within(&next, &after)), same, "{what} in a nest");
        assert!(!first.sets_the_same(&within(&next, &after)) && !first.sets_the_same(&Change::default()));
    }
    // Of a list without names a number is set again, also one in a keyframe, but one thing more in it is
    // another step.
    let lists = [
        ([json!([1]), json!([2])], true),
        ([json!([{"at": 1}, {"at": 2}]), json!([{"at": 1}, {"at": 3}])], true),
        ([json!([{"at": 1}]), json!([{"at": 1}, {"at": 2}])], false),
        ([json!([{"at": 1}]), json!([{"at": 1, "ease": "in"}])], false),
        ([json!([{"at": 1}]), json!([{"to": 1}])], false),
        ([json!([{"at": 1}]), json!([{"at": [1]}])], false),
        ([json!([1]), json!(1)], false),
    ];
    for (lists, same) in lists {
        let mut e = session(&p, "x");
        let [first, next] = lists.map(|list| {
            step(&mut e, &|e| {
                let mut next = e.project().to_project();
                next.extra.insert("shots".into(), list.clone());
                assert!(e.apply(|_, _, _| Ok(Some(ValidProject::check(next).unwrap()))).unwrap());
            })
        });
        assert_eq!(first.sets_the_same(&next), same);
    }
}

/// New clips and new orders come out as they were made.
#[test]
fn the_order_is_kept() {
    let p = base();
    let list = |ids: &[&str]| {
        let mut q = p.to_project();
        q.clips = ids.iter().map(|i| p.clip(i).unwrap().clone()).collect();
        ValidProject::check(q).unwrap()
    };
    let turned = list(&["over", "a", "c", "b"]);
    let some = list(&["over", "b"]);
    for (from, to) in [(&p, &turned), (&turned, &p), (&some, &turned), (&some, &p), (&turned, &some)] {
        let got = Change::between(from, to).on(from).unwrap();
        assert_eq!(names(&got), names(to));
    }
}

#[test]
fn items_change_as_clips_do() {
    let mut first = session(&base(), "x");
    assert!(first.apply(|p, ctx, _| project_ops::add_bin(p, "Day 1", ctx)).unwrap());
    let p = first.project().clone();
    let (mut anna, mut ben) = (session(&p, "x"), session(&p, "y"));
    let patch = |e: &mut Editor, patch: MediaPatch| {
        assert!(e.apply(|p, ctx, _| project_ops::update_media(p, &[MediaId::from("m")], &patch, ctx)).unwrap());
    };
    patch(&mut anna, MediaPatch { name: Some("Ada".into()), ..Default::default() });
    patch(&mut ben, MediaPatch { bin: Some(Some("Day 1".into())), ..Default::default() });
    anna.absorb(&Change::between(&p, ben.project())).unwrap();
    let m = anna.project().media_by_id("m").unwrap();
    assert_eq!((m.name.as_str(), m.bin.as_deref()), ("Ada", Some("Day 1")));
}

/// What comes from somebody else may be anything: it is refused, whatever it is.
#[test]
fn nonsense_is_refused() {
    let p = base();
    let mut anna = session(&p, "x");
    change(&mut anna, "a", volume(0.5));
    delete(&mut anna, "b", false);
    assert!(anna.apply(|p, ctx, ids| { ops::split(p, ops::Ctx { time: Time::from_secs(5), ..ctx }, ids) }).unwrap());
    let good = serde_json::to_value(Change::between(&p, anna.project())).unwrap();
    // Every value of it in turn is something else.
    fn places(v: &Value, at: String, out: &mut Vec<String>) {
        match v {
            Value::Object(o) => o.iter().for_each(|(k, v)| places(v, format!("{at}/{k}"), out)),
            Value::Array(a) => a.iter().enumerate().for_each(|(i, v)| places(v, format!("{at}/{i}"), out)),
            _ => {}
        }
        out.push(at);
    }
    let mut all = Vec::new();
    places(&good, String::new(), &mut all);
    assert!(all.len() > 30);
    let mut refused = 0;
    for at in &all {
        for bad in [json!(null), json!(-1), json!("x"), json!([]), json!({}), json!([[["x"]]]), json!({"set": [1, {}]})]
        {
            let mut v = good.clone();
            *v.pointer_mut(at).unwrap() = bad;
            let laid = serde_json::from_value::<Change>(v).ok().and_then(|c| c.on(&p).ok());
            match laid {
                None => refused += 1,
                Some(now) => drop(ValidProject::check(now.to_project()).expect("what is accepted can be")),
            }
        }
    }
    assert!(refused > all.len(), "{refused} of {}", all.len() * 7);
}

/// Undo of a step that others had to do with while it was still being added to: they took back what
/// it had done, and then undid that.
#[test]
fn a_step_that_was_open_undoes_what_a_closed_one_does() {
    let open = |e: &mut Editor, how: &str, on: bool| match how {
        "joined" => e.join(on),
        "typed" => e.typing(on.then(|| "volume".into())),
        _ => {}
    };
    let sync = |was: &ValidProject, from: &Editor, to: &mut Editor| {
        to.absorb(&Change::between(was, from.project())).expect("nothing is in the way");
    };
    for how in ["closed", "joined", "typed"] {
        // A clip that Anna puts in.
        let p = base();
        let (mut anna, mut ben) = (session(&p, "x"), session(&p, "y"));
        anna.time = Time::from_secs(60);
        open(&mut anna, how, true);
        assert!(anna.apply(|p, ctx, ids| ops::add_to_timeline(p, "m", ctx, ids)).unwrap());
        open(&mut anna, how, false);
        let new = anna.project().clips.iter().find(|c| p.clip(&c.id).is_none()).unwrap().id.to_string();
        sync(&p, &anna, &mut ben);
        let was = ben.project().clone();
        delete(&mut ben, &new, false);
        sync(&was, &ben, &mut anna);
        let was = ben.project().clone();
        assert!(ben.try_undo().unwrap());
        sync(&was, &ben, &mut anna);
        assert!(anna.try_undo().unwrap(), "{how}");
        assert_eq!(names(anna.project()), ["a", "b", "c", "over"], "{how}");

        // A volume that she sets.
        let (mut anna, mut ben) = (session(&p, "x"), session(&p, "y"));
        change(&mut anna, "a", volume(0.3));
        sync(&p, &anna, &mut ben);
        let was = anna.project().clone();
        open(&mut anna, how, true);
        change(&mut anna, "a", volume(0.5));
        open(&mut anna, how, false);
        sync(&was, &anna, &mut ben);
        let was = ben.project().clone();
        change(&mut ben, "a", volume(0.3));
        sync(&was, &ben, &mut anna);
        let was = ben.project().clone();
        assert!(ben.try_undo().unwrap());
        sync(&was, &ben, &mut anna);
        assert!(anna.try_undo().unwrap(), "{how}");
        assert_eq!(anna.project().clip("a").unwrap().volume, Some(0.3), "{how}");
    }
}

/// What others made is called what one's own next clips would have been.
#[test]
fn new_things_are_not_called_what_others_made() {
    let p = base();
    let (mut anna, mut ben) = (session(&p, "x"), session(&p, "x"));
    let add = |e: &mut Editor, at: i64| {
        e.time = Time::from_secs(at);
        assert!(e.apply(|p, ctx, ids| ops::add_to_timeline(p, "m", ctx, ids)).expect("an id of its own"));
    };
    add(&mut ben, 60);
    ben.time = Time::from_secs(5);
    assert!(ben.apply(ops::split).unwrap());
    assert!(ben.apply(ops::add_marker).unwrap());
    let made = ben.project().clips.len();
    anna.absorb(&Change::between(&p, ben.project())).unwrap();
    add(&mut anna, 80);
    anna.time = Time::from_secs(15);
    assert!(anna.apply(ops::split).unwrap());
    assert!(anna.apply(ops::add_marker).unwrap());
    assert_eq!(anna.project().clips.len(), made + 2);
    assert_eq!(anna.project().markers.iter().flatten().count(), 2);
}

/// A selected clip that others take away leaves nothing selected, not the first clip there is.
#[test]
fn a_selected_clip_that_others_take_away() {
    let p = base();
    for (gone, left) in [("over", None), ("c", Some(id("over")))] {
        let (mut anna, mut ben) = (session(&p, "x"), session(&p, "y"));
        anna.selected = Some(id("over"));
        delete(&mut ben, gone, false);
        anna.absorb(&Change::between(&p, ben.project())).unwrap();
        assert_eq!(anna.selected, left);
    }
}

/// An id that somebody else made to be a very long one does not have all that come after it be long.
#[test]
fn ids_stay_short() {
    let p = base();
    let mut anna = session(&p, "x");
    let mut theirs = p.to_project();
    let mut c = (**p.clip("over").unwrap()).clone();
    for (hyphens, start) in [(1_000_000, 100), (2, 200)] {
        (c.id, c.start) = (id(&format!("x{}7", "-".repeat(hyphens))), Time::from_secs(start));
        theirs.clips.push(std::sync::Arc::new(c.clone()));
    }
    anna.absorb(&Change::between(&p, &ValidProject::check(theirs).unwrap())).unwrap();
    assert!(anna.apply(|p, ctx, ids| ops::add_to_timeline(p, "m", ctx, ids)).unwrap());
    assert!(anna.project().clip("x--8").is_some());
}

/// Takes in what the hub has made of it, `next`, with which something done here is lost: this would be
/// as `without` if that had not been done.
fn lose(e: &mut Editor, without: &ValidProject, next: &ValidProject) {
    let was = e.project().clone();
    e.absorb(&Change::between(&was, next)).unwrap();
    e.forget_lost(&Change::between(&was, without));
}

/// A step that was not kept is none to undo, also when others change the same thing later on. Those
/// before and after it are.
#[test]
fn a_step_that_was_not_kept_is_forgotten() {
    let p = base();
    for joined in [false, true] {
        let mut anna = session(&p, "x");
        change(&mut anna, "b", volume(0.5));
        let before = anna.project().clone();
        anna.join(joined);
        delete(&mut anna, "a", false);
        anna.join(false);
        // The hub refuses that while the next step is on its way.
        let without = anna.project().clone();
        opacity(&mut anna, "c", 50.0);
        let next = Change::between(&without, &before).on(anna.project()).unwrap();
        lose(&mut anna, &next, &next);
        assert_eq!(anna.undo_depth(), 2);
        let mut ben = session(anna.project(), "y");
        change(&mut ben, "a", volume(0.75));
        anna.absorb(&Change::between(anna.project(), ben.project())).unwrap();
        assert!(anna.try_undo().unwrap());
        assert_eq!(anna.project().clip("c").unwrap().opacity, p.clip("c").unwrap().opacity);
        assert!(anna.try_undo().unwrap());
        assert_eq!(anna.project().clip("b").unwrap().volume, p.clip("b").unwrap().volume);
        assert!(!anna.try_undo().expect("nothing is left to undo"));
        assert_eq!(anna.project().clip("a").unwrap().volume, Some(0.75));
        assert!(anna.try_redo().unwrap() && anna.try_redo().unwrap() && !anna.try_redo().unwrap());
        assert_eq!(names(anna.project()), ["a", "b", "c", "over"]);
    }
}

/// Two change the same thing at once, and the other was first: the step here never was. So what
/// others do to that thing later is not undone with it.
#[test]
fn a_step_that_somebody_forestalled_is_forgotten() {
    let p = base();
    let gone: fn(&mut Editor) = |e| delete(e, "a", false);
    let quiet: fn(&mut Editor) = |e| change(e, "a", volume(0.5));
    for (mine, later) in [(gone, gone), (quiet, quiet), (quiet, gone)] {
        let (mut anna, mut ben) = (session(&p, "x"), session(&p, "y"));
        change(&mut anna, "b", volume(0.25));
        ben.absorb(&Change::between(&p, anna.project())).unwrap();
        let before = anna.project().clone();
        mine(&mut anna);
        change(&mut ben, "a", volume(0.75));
        lose(&mut anna, &before, ben.project());
        assert_eq!((anna.undo_depth(), anna.project()), (1, ben.project()));
        later(&mut ben);
        anna.absorb(&Change::between(anna.project(), ben.project())).unwrap();
        assert!(anna.try_undo().unwrap());
        assert_eq!(anna.project().clip("a"), ben.project().clip("a"), "that is Ben's");
        assert_eq!(anna.project().clip("b").unwrap().volume, p.clip("b").unwrap().volume);
        assert!(!anna.try_undo().unwrap());
    }
    // Two steps of which the later one lies on the earlier: somebody else was before both.
    let (mut anna, mut ben) = (session(&p, "x"), session(&p, "y"));
    change(&mut anna, "a", volume(0.5));
    change(&mut anna, "a", volume(0.25));
    change(&mut ben, "a", volume(0.75));
    lose(&mut anna, &p, ben.project());
    assert_eq!(anna.undo_depth(), 0);
    // Also where they came as one, after the line was lost; and one adds what the other changes.
    let (mut anna, mut ben) = (session(&p, "x"), session(&p, "y"));
    delete(&mut ben, "over", false);
    let was = ben.project().clone();
    anna.absorb(&Change::between(&p, &was)).unwrap();
    assert!(
        anna.apply(|p, ctx, ids| ops::add_to_timeline(p, "m", ops::Ctx { time: Time::from_secs(60), ..ctx }, ids))
            .unwrap()
    );
    let new = anna.project().clips.iter().find(|c| p.clip(&c.id).is_none()).unwrap().id.to_string();
    (0..3).for_each(|i| change(&mut anna, &new, volume(0.25 * f64::from(i))));
    delete(&mut anna, "c", false);
    lose(&mut anna, &was, &was);
    assert_eq!((anna.undo_depth(), anna.project()), (0, &was));
    // Or something is changed and then taken away: a clip, clips after one that is away already, an item,
    // and a marker.
    let mut anna = session(&p, "x");
    change(&mut anna, "b", volume(0.5));
    delete(&mut anna, "b", false);
    lose(&mut anna, &p, &p);
    assert_eq!((anna.undo_depth(), Change::between(anna.project(), &p)), (0, Change::default()));
    let mut q = p.to_project();
    let mut item = (*q.media[0]).clone();
    (item.id, item.name) = ("spare".into(), "Spare".into());
    q.media.push(std::sync::Arc::new(item));
    q.extra.insert("shots".into(), json!([{"id": "k", "name": "One"}]));
    let q = ValidProject::check(q).unwrap();
    let mut anna = session(&q, "x");
    delete(&mut anna, "a", false);
    change(&mut anna, "b", volume(0.5));
    delete(&mut anna, "b", false);
    change(&mut anna, "over", volume(0.5));
    delete(&mut anna, "over", false);
    let mut raw = |f: &dyn Fn(&mut Project)| {
        let mut next = anna.project().to_project();
        f(&mut next);
        let next = ValidProject::check(next).unwrap();
        assert!(anna.apply(|_, _, _| Ok(Some(next))).unwrap());
    };
    raw(&|p| std::sync::Arc::make_mut(&mut p.media[1]).name = "Another".into());
    raw(&|p| drop(p.media.remove(1)));
    raw(&|p| drop(p.extra.insert("shots".into(), json!([{"id": "k", "name": "Two"}]))));
    raw(&|p| drop(p.extra.insert("shots".into(), json!([]))));
    assert_eq!(anna.undo_depth(), 9);
    lose(&mut anna, &q, &q);
    assert_eq!((anna.undo_depth(), Change::between(anna.project(), &q)), (0, Change::default()));
    // Or both hold, and one after them does not.
    let mut anna = session(&p, "x");
    change(&mut anna, "a", volume(0.5));
    change(&mut anna, "a", volume(0.25));
    let before = anna.project().clone();
    change(&mut anna, "c", volume(0.1));
    lose(&mut anna, &before, &before);
    assert_eq!(anna.undo_depth(), 2);
    assert!(anna.try_undo().unwrap() && anna.try_undo().unwrap());
    assert_eq!(anna.project().clip("a"), p.clip("a"));
    // Or the later one does not hold, and the earlier does; and one that is undone.
    let (mut anna, mut ben) = (session(&p, "x"), session(&p, "y"));
    change(&mut anna, "a", volume(0.5));
    let first = anna.project().clone();
    change(&mut anna, "a", volume(0.25));
    lose(&mut anna, &first, &first);
    assert_eq!(anna.undo_depth(), 1);
    ben.absorb(&Change::between(&p, &first)).unwrap();
    assert!(anna.try_undo().unwrap());
    change(&mut ben, "a", volume(0.75));
    lose(&mut anna, &first, ben.project());
    assert_eq!((anna.undo_depth(), anna.redo_depth()), (0, 0), "it was not undone, and cannot be done again");
}

/// The same where what the hub has made of it comes in two parts, as it does around a nest that is open,
/// and a step is still being added to.
#[test]
fn what_is_lost_is_forgotten_when_it_comes_in_two_parts() {
    let p = base();
    let (mut anna, mut ben) = (session(&p, "x"), session(&p, "y"));
    let both = [id("a"), id("b")];
    assert!(anna.apply(|p, ctx, ids| ops::delete_clips(p, &both, false, ctx, ids)).unwrap());
    anna.typing(Some("volume".into()));
    change(&mut anna, "over", volume(0.5));
    anna.typing(None);
    delete(&mut ben, "a", false);
    change(&mut ben, "b", volume(0.7));
    let one = ben.project().clone();
    change(&mut ben, "c", volume(0.3));

    let was = anna.project().clone();
    let on = |theirs: &ValidProject| Change::between(&p, &was).as_far_as_free(theirs).0;
    let (first, then) = (on(&one), on(ben.project()));
    let without = Change::between(ben.project(), &then).as_far_as_free(&p).0;
    anna.absorb_all(&[&Change::between(&was, &first), &Change::between(&first, &then)]).unwrap();
    anna.forget_lost(&Change::between(&was, &without));
    assert_eq!((anna.undo_depth(), anna.project()), (1, &then));
    assert!(anna.try_undo().unwrap());
    assert!(Change::between(anna.project(), ben.project()).is_empty());
}

/// What others took back may come to stand again: that is not lost with something else.
#[test]
fn a_step_that_others_took_back_is_not_forgotten_with_another() {
    let p = base();
    let mut anna = session(&p, "x");
    change(&mut anna, "a", volume(0.5));
    let done = anna.project().clone();
    anna.absorb(&Change::between(&done, &p)).unwrap();
    let before = anna.project().clone();
    change(&mut anna, "c", volume(0.1));
    lose(&mut anna, &before, &before);
    anna.absorb(&Change::between(&p, &done)).unwrap();
    assert_eq!((anna.undo_depth(), anna.project()), (1, &done));
    assert!(anna.try_undo().unwrap());
    assert!(Change::between(anna.project(), &p).is_empty());
}

/// What is done after something was lost is a step of its own, also when it would be one with that.
#[test]
fn what_comes_after_a_loss_is_another_step() {
    let p = base();
    let begun: [fn(&mut Editor); 2] = [|e| e.join(true), |e| e.typing(Some("volume".into()))];
    for begin in begun {
        let mut anna = session(&p, "x");
        change(&mut anna, "a", volume(0.5));
        let before = anna.project().clone();
        begin(&mut anna);
        change(&mut anna, "b", volume(0.5));
        lose(&mut anna, &before, &before);
        assert_eq!(anna.undo_depth(), 1);
        change(&mut anna, "b", volume(0.75));
        assert_eq!(anna.undo_depth(), 2);
        assert!(anna.try_undo().unwrap());
        assert_eq!(anna.project(), &before);

        // Also when it is an earlier one that was lost.
        let mut anna = session(&p, "x");
        change(&mut anna, "a", volume(0.5));
        begin(&mut anna);
        change(&mut anna, "b", volume(0.5));
        let mut without = anna.project().to_project();
        without.clips.set(0, p.clips[0].clone());
        let without = ValidProject::check(without).unwrap();
        lose(&mut anna, &without, &without);
        assert_eq!(anna.undo_depth(), 1);
        change(&mut anna, "c", volume(0.5));
        assert_eq!(anna.undo_depth(), 2);
        assert!(anna.try_undo().unwrap());
        assert_eq!(anna.project(), &without);
    }
}

/// Of a step that held in part, that part is what is undone, and nothing that others have done since
/// where the rest of it would have been.
#[test]
fn of_a_step_that_held_in_part_the_rest_is_forgotten() {
    let p = base();
    let theirs = |anna: &mut Editor, ben: &mut Editor| {
        let was = ben.project().clone();
        delete(ben, "a", false);
        anna.absorb(&Change::between(&was, ben.project())).unwrap();
    };
    // Two edits that are one step here: the first was taken, and with the second somebody was before her.
    let (mut anna, mut ben) = (session(&p, "x"), session(&p, "y"));
    anna.join(true);
    change(&mut anna, "b", volume(0.5));
    let taken = anna.project().clone();
    ben.absorb(&Change::between(&p, &taken)).unwrap();
    delete(&mut anna, "a", false);
    anna.join(false);
    change(&mut ben, "a", volume(0.75));
    lose(&mut anna, &taken, ben.project());
    assert_eq!((anna.undo_depth(), anna.project()), (1, ben.project()));
    theirs(&mut anna, &mut ben);
    assert!(anna.try_undo().unwrap());
    assert_eq!(names(anna.project()), ["b", "c", "over"]);
    assert_eq!(anna.project().clip("b"), p.clip("b"));
    assert!(!anna.try_undo().unwrap());

    // One edit of which only a part went on what others had done while the line was lost.
    let (mut anna, mut ben) = (session(&p, "x"), session(&p, "y"));
    assert!(anna.apply(|p, ctx, ids| ops::delete_clips(p, &[id("a"), id("b")], false, ctx, ids)).unwrap());
    change(&mut ben, "a", volume(0.75));
    let (next, clashes) = Change::between(&p, anna.project()).as_far_as_free(ben.project());
    assert_eq!((names(&next), clashes.len()), (vec!["a", "c", "over"], 1));
    let held = Change::between(ben.project(), &next).on(&p).unwrap();
    lose(&mut anna, &held, &next);
    ben.absorb(&Change::between(ben.project(), &next)).unwrap();
    theirs(&mut anna, &mut ben);
    assert!(anna.try_undo().unwrap());
    assert!(anna.project().clip("a").is_none() && anna.project().clip("b").is_some());
    assert!(!anna.try_undo().unwrap());

    // An undo that somebody was before: what was done before that to other things can still be undone.
    let (mut anna, mut ben) = (session(&p, "x"), session(&p, "y"));
    change(&mut anna, "a", volume(0.5));
    opacity(&mut anna, "b", 50.0);
    anna.join(true);
    change(&mut anna, "a", volume(0.25));
    change(&mut anna, "c", volume(0.25));
    anna.join(false);
    let done = anna.project().clone();
    ben.absorb(&Change::between(&p, &done)).unwrap();
    assert!(anna.try_undo().unwrap());
    change(&mut ben, "c", volume(0.75));
    lose(&mut anna, &done, ben.project());
    assert_eq!((anna.undo_depth(), anna.redo_depth()), (1, 0));
    assert!(anna.try_undo().unwrap());
    assert_eq!(anna.project().clip("b"), p.clip("b"));
    assert_eq!((anna.project().clip("a"), anna.project().clip("c")), (done.clip("a"), ben.project().clip("c")));
}

/// The last ids there are, which somebody has taken: there are others after them, also once the project
/// is opened again.
#[test]
fn ids_do_not_come_to_an_end() {
    let p = base();
    for (hyphens, number) in [(0, u64::MAX), (63, u64::MAX), (64, u64::MAX - 1), (64, u64::MAX), (65, 5)] {
        let mut theirs = p.to_project();
        let mut c = (**p.clip("over").unwrap()).clone();
        (c.id, c.start) = (id(&format!("x{}{number}", "-".repeat(hyphens))), Time::from_secs(500));
        theirs.clips.push(std::sync::Arc::new(c));
        let theirs = ValidProject::check(theirs).unwrap();
        let (mut anna, mut again) = (session(&p, "x"), theirs.clone());
        anna.absorb(&Change::between(&p, &theirs)).unwrap();
        for at in 10..13 {
            let mut opened = session(&again, "x");
            opened.ids.reserve_project(&again);
            for e in [&mut anna, &mut opened] {
                e.time = Time::from_secs(at * 100);
                assert!(e.apply(|p, ctx, ids| ops::add_to_timeline(p, "m", ctx, ids)).unwrap(), "{hyphens} {number}");
            }
            again = anna.project().clone();
        }
    }
}
