//! What follows a track in a project file, and in edits that leave the track alone (`follow`).

use serde_json::{Value, json};
use splice_model::ValidProject;
use splice_model::edit::attributes::{Attributes, paste_attributes};
use splice_model::edit::clipboard::{PasteMode, Pasted, Target as To, copy_clips, duplicate_clips, paste_clips};
use splice_model::edit::multicam::switch_angle;
use splice_model::edit::nest::nest_selection;
use splice_model::edit::ops::{Ctx, delete_clips, split};
use splice_model::edit::subclips::free_clip;
use splice_model::edit::{Ids, commit};
use splice_model::follow::{Follow, all_of, comes_back, track_of};
use splice_model::migrate::{ImportOptions, import_reference, open_native, save_native};
use splice_model::schema::Clip;
use splice_model::track::{Sample, Samples, Target};
use splice_model::{ClipId, Project, Time};

fn open(title: Value, mask: Value) -> Result<ValidProject, String> {
    let clip = |id: &str, track: i64, of: Value| {
        let mut c = json!({"id": id, "type": "video", "track": track, "start": 0, "duration": 4, "in": 0});
        c.as_object_mut().unwrap().extend(of.as_object().unwrap().clone());
        c
    };
    let v = json!({"name": "P", "width": 1920, "height": 1080, "fps": 25, "bins": [],
        "media": [{"id": "m", "name": "Film", "src": "/f.mov", "type": "video", "duration": 60, "fps": 25}],
        "clips": [
            clip("c", 1, json!({"mediaId": "m", "effects": {"masks": [{"shape": "ellipse"}, {"shape": "rectangle"}]}})),
            clip("d", 2, json!({"mediaId": "m", "effects": {"masks": [mask]}})),
            clip("t", 3, json!({"type": "title", "title": "Here", "transform": {"x": 5}, "follow": title})),
            clip("u", 4, json!({"type": "title", "title": "There"}))]});
    import_reference(&v, ImportOptions::default()).and_then(|i| i.valid()).map_err(|e| e.to_string())
}

fn on(mask: u64) -> Value {
    json!({"clip": "c", "mask": mask, "home": [0.4, 0.5, 0.2, 0.0], "scale": true})
}

fn plain() -> Value {
    json!({"shape": "ellipse"})
}

fn target(p: &splice_model::Project, id: &str) -> Vec<(Option<Target>, Target)> {
    all_of(p.clip(id).unwrap()).into_iter().map(|(w, f): (_, &Follow)| (w, f.target())).collect()
}

#[test]
fn what_follows_is_kept_in_the_file_and_what_cannot_be_is_refused() {
    let masked = json!({"shape": "ellipse", "follow": on(1)});
    let p = open(on(0), masked).expect("opens");
    assert_eq!(&open_native(&save_native(&p)).expect("reopens"), p.project());
    assert_eq!(target(&p, "t"), [(None, Target::Mask(0))]);
    assert_eq!(target(&p, "d"), [(Some(Target::Mask(0)), Target::Mask(1))]);
    for (bad, says) in [
        (json!({"mask": 0, "home": [0, 0, 1, 0]}), "which clip"),
        (json!({"clip": "c", "home": [0, 0, 1, 0]}), "one mask or one window"),
        (json!({"clip": "c", "mask": 0, "window": 1, "home": [0, 0, 1, 0]}), "one mask or one window"),
        (json!({"clip": "c", "mask": 0, "home": [0, 0, 0, 0]}), "a size above 0"),
        (json!({"clip": "c", "mask": 0, "home": [0, 0, 1]}), "a size above 0"),
        (json!({"clip": "c", "mask": 0, "home": [0, 0, 1, 0], "scale": 1}), "true or false"),
    ] {
        let e = open(bad.clone(), plain()).expect_err("refused");
        assert!(e.contains("follow") && e.contains(says), "{bad}: {e}");
    }
    let track = json!({"file": "x", "runs": [{"anchor": [0.5, 0.5], "path": "A"}]});
    let both = json!({"shape": "ellipse", "follow": on(0), "track": track});
    let e = open(on(0), both).expect_err("refused");
    assert!(e.contains("it can do one of them"), "{e}");
}

#[test]
fn it_is_pasted_with_the_motion_to_what_can_follow_the_same() {
    let ctx = Ctx { time: Time::ZERO, selected: None, linking: true, block: None };
    let p = open(on(0), plain()).expect("opens");
    let set = copy_clips(&p, &["t".into()], true).expect("copies");
    let motion = Attributes { motion: true, ..Default::default() };
    let q = paste_attributes(&p, &set, &["u".into()], motion, ctx).expect("pastes").expect("changed");
    assert_eq!(q.clip("u").unwrap().follow, p.clip("t").unwrap().follow);
    // Not to the clip whose track it is: it would run away from itself.
    let q = paste_attributes(&p, &set, &["c".into()], motion, ctx).expect("pastes").expect("changed");
    assert!(q.clip("c").unwrap().follow.is_none() && q.clip("c").unwrap().transform.is_some());
}

// ------------------------------------------------------ what is followed is cut, copied, replaced

const CTX: Ctx<'static> = Ctx { time: Time::ZERO, selected: None, linking: true, block: None };

fn s(t: f64) -> Time {
    Time::from_secs_f64(t).unwrap()
}

/// A track of something that is at `x`.
fn track(x: f64) -> Value {
    let one = [Sample { time: 0, at: [x, 0.5], scale: 1.0, rotation: 0.0 }];
    json!({"file": "x", "runs": [{"anchor": [0.5, 0.5], "path": Samples::new(&one).unwrap()}]})
}

/// Film `c` with mask 0 tracked and mask 1 tracked on another thing; `d` later, the same film with a
/// track of a third thing on its mask 0; title `t` follows mask 0 of `c`, `d2`'s mask follows it too.
fn tracked() -> ValidProject {
    let v = json!({"name": "P", "width": 1920, "height": 1080, "fps": 25, "bins": [],
        "media": [{"id": "m", "name": "Film", "src": "/f.mov", "type": "video", "duration": 60, "fps": 25}],
        "clips": [
            {"id": "c", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 4, "in": 0,
             "effects": {"masks": [{"shape": "ellipse", "track": track(0.1)}, {"shape": "ellipse", "track": track(0.2)}]}},
            {"id": "d", "mediaId": "m", "type": "video", "track": 1, "start": 4, "duration": 4, "in": 0,
             "effects": {"masks": [{"shape": "ellipse", "track": track(0.3)}]}},
            {"id": "d2", "mediaId": "m", "type": "video", "track": 2, "start": 0, "duration": 4, "in": 0,
             "effects": {"masks": [{"shape": "rectangle", "follow": on(0)}]}},
            {"id": "t", "type": "title", "title": "Here", "track": 3, "start": 0, "duration": 6, "in": 0, "follow": on(0)}]});
    import_reference(&v, ImportOptions::default()).and_then(|i| i.valid()).expect("valid")
}

/// The clip that title `t` (or a copy of it) follows, where its track is found.
fn found(p: &Project, id: &str) -> Option<String> {
    let f = p.clip(id).unwrap().follow.as_ref()?;
    track_of(p, f).map(|_| f.clip.to_string())
}

fn cut_at(p: &ValidProject, t: f64) -> ValidProject {
    let c: ClipId = "c".into();
    split(p, Ctx { time: s(t), selected: Some(&c), ..CTX }, &mut Ids::counter("s-")).unwrap().unwrap()
}

fn delete(p: &ValidProject, id: &str) -> ValidProject {
    delete_clips(p, &[id.into()], false, CTX, &mut Ids::counter("z-")).unwrap().unwrap()
}

#[test]
fn it_goes_on_with_the_piece_that_is_left_and_never_with_a_stranger() {
    let q = cut_at(&tracked(), 1.0);
    let left = delete(&q, "c");
    assert_eq!(found(&left, "t").as_deref(), Some("s-1"), "the edit names the piece that is left");
    assert_eq!(all_of(left.clip("d2").unwrap())[0].1.clip, *"s-1", "a mask's too");
    // With that gone too there is `d`: the same film, a track on the same mask, of another thing.
    let none = delete(&left, "s-1");
    assert_eq!(found(&none, "t"), None);
    assert_eq!(none.clip("t").unwrap().follow.as_ref().unwrap().clip, *"s-1", "said to be gone, not given away");
    // A piece that is not on the timeline when the title is says nothing either.
    let mut away = q.to_project();
    let i = away.clips.position("s-1").unwrap();
    away.clips.make_mut(i).start = s(20.0);
    let away = commit(&q, away, CTX).unwrap().unwrap();
    assert_eq!(found(&delete(&away, "c"), "t"), None);
}

/// Two pieces that both followed the third do not follow each other when that is gone.
#[test]
fn of_two_pieces_that_followed_it_only_one_follows_the_other() {
    let mut p = tracked().to_project();
    let film = (**p.clip("c").unwrap()).clone();
    let on_c = p.clip("t").unwrap().follow.clone();
    for (id, lane) in [("p", 4), ("q", 5)] {
        let track = splice_model::schema::TrackRef::video(lane).unwrap();
        p.clips.push(std::sync::Arc::new(Clip { id: id.into(), track, follow: on_c.clone(), ..film.clone() }));
    }
    let left = delete(&ValidProject::check(p).unwrap(), "c");
    assert_eq!((found(&left, "p").as_deref(), found(&left, "q")), (Some("q"), None));
}

#[test]
fn a_locked_title_does_not_stop_the_cut_below_it() {
    let mut q = cut_at(&tracked(), 1.0).to_project();
    q.track_state = serde_json::from_value(json!({"video:3": {"locked": true}})).unwrap();
    let q = ValidProject::check(q).unwrap();
    assert!(q.track_locked(&splice_model::schema::ClipKind::Title, q.clip("t").unwrap().track), "it is locked");
    assert_eq!(found(&delete(&q, "c"), "t").as_deref(), Some("s-1"));
}

fn paste(p: &ValidProject, onto: &ValidProject, ids: &[&str], same: bool) -> (ValidProject, String, Pasted) {
    let set = copy_clips(p, &ids.iter().map(|i| ClipId::from(*i)).collect::<Vec<_>>(), true).unwrap();
    let (mut made, at) = (Pasted::default(), Ctx { time: s(20.0), ..CTX });
    let to = To { same_document: same, open: &[] };
    let mut fresh = Ids::counter("q-");
    let q = paste_clips(onto, &set, PasteMode::Overwrite, to, at, &mut fresh, &mut made).unwrap().unwrap();
    let title = q.clips.iter().find(|c| made.clips.contains(&c.id) && c.title.is_some()).unwrap().id.to_string();
    (q, title, made)
}

#[test]
fn a_copy_follows_the_copy_and_alone_only_what_is_there() {
    let p = tracked();
    for (onto, same) in [(&p, true), (&tracked(), false)] {
        let (q, title, made) = paste(&p, onto, &["c", "t"], same);
        let follows = found(&q, &title).expect("found");
        assert!(made.clips.iter().any(|c| *c == *follows) && made.let_go.is_empty(), "{follows}");
    }
    // Alone: where the film is, it goes on with it; in another project it lets go, and that is said
    // (there is a clip `c` with a track there, someone else's).
    let (q, title, made) = paste(&p, &p, &["t"], true);
    assert_eq!((found(&q, &title).as_deref(), made.let_go.len()), (Some("c"), 0));
    let (q, title, made) = paste(&p, &tracked(), &["t"], false);
    assert!(q.clip(&title).unwrap().follow.is_none());
    assert_eq!(made.let_go, [ClipId::from(title.as_str())]);
    // Copied with the other piece of the film: with that one.
    let cut = cut_at(&p, 1.0);
    let (q, title, made) = paste(&cut, &tracked(), &["s-1", "t"], false);
    let follows = found(&q, &title).expect("found");
    assert!(made.clips.iter().any(|c| *c == *follows), "{follows}");
}

#[test]
fn a_nest_of_a_piece_and_the_title_keeps_them_together() {
    let q = cut_at(&tracked(), 1.0);
    let ids = ["s-1".into(), "t".into()];
    let mut fresh = Ids::counter("n-");
    let r = nest_selection(&q, &ids, true, "N", 0, &Default::default(), &mut fresh, &mut None, CTX).unwrap().unwrap();
    let inside = r.media.iter().find_map(|m| m.nested_project.as_deref()).unwrap();
    assert_eq!(found(inside, "t").as_deref(), Some("s-1"));
}

/// The masks of `c`, set by an edit.
fn with_masks(p: &ValidProject, f: impl FnOnce(&mut Vec<splice_model::schema::Mask>)) -> ValidProject {
    let mut q = p.to_project();
    let i = q.clips.position("c").unwrap();
    f(q.clips.make_mut(i).effects.as_mut().unwrap().masks.as_mut().unwrap());
    commit(p, q, CTX).unwrap().unwrap()
}

#[test]
fn it_goes_along_with_its_mask_through_the_list_and_not_with_the_next_one() {
    let p = tracked();
    let on = |p: &Project| p.clip("t").unwrap().follow.as_ref().map(|f| f.target());
    assert_eq!(on(&with_masks(&p, |m| m.swap(0, 1))), Some(Target::Mask(1)));
    let fresh: splice_model::schema::Mask = serde_json::from_value(plain()).unwrap();
    assert_eq!(on(&with_masks(&p, |m| m.insert(0, fresh.clone()))), Some(Target::Mask(1)));
    // Taken out: the other mask, in its place now, is on another thing.
    assert_eq!(on(&with_masks(&p, |m| drop(m.remove(0)))), None);
    assert_eq!(on(&with_masks(&p, |m| m.truncate(1))), Some(Target::Mask(0)));
    // Tracked anew, or its track taken off to do so: the same mask still.
    let anew = with_masks(&p, |m| m[0].track = serde_json::from_value(track(0.9)).unwrap());
    assert_eq!(on(&anew), Some(Target::Mask(0)));
    assert_eq!(on(&with_masks(&p, |m| m[0].track = None)), Some(Target::Mask(0)));
}

#[test]
fn effects_pasted_make_nothing_follow_itself_and_give_no_stranger_away() {
    let p = tracked();
    let effects = Attributes { effects: true, ..Default::default() };
    // `d2`'s mask follows `c`: on `c` it would follow itself. What followed the masks that `c` had
    // follows nothing.
    let set = copy_clips(&p, &["d2".into()], false).unwrap();
    let q = paste_attributes(&p, &set, &["c".into()], effects, CTX).unwrap().unwrap();
    assert!(all_of(q.clip("c").unwrap()).is_empty() && q.clip("t").unwrap().follow.is_none());
    // `d` has a mask alike, on another thing.
    let set = copy_clips(&p, &["d".into()], false).unwrap();
    let q = paste_attributes(&p, &set, &["c".into()], effects, CTX).unwrap().unwrap();
    assert!(q.clip("c").unwrap().effects.as_ref().unwrap().masks.as_ref().unwrap()[0].track.is_some());
    assert_eq!(q.clip("t").unwrap().follow, None);
    // In a ring: the film follows `d`, and `d` gets a mask that follows the film.
    let mut r = p.to_project();
    let i = r.clips.position("c").unwrap();
    r.clips.make_mut(i).follow =
        serde_json::from_value(json!({"clip": "d", "mask": 0, "home": [0.4, 0.5, 0.2, 0.0]})).unwrap();
    let r = ValidProject::check(r).unwrap();
    assert!(comes_back(&r, &"d".into(), &"c".into()) && !comes_back(&r, &"t".into(), &"c".into()));
    for (from, what) in [("d2", effects), ("t", Attributes { motion: true, ..Default::default() })] {
        let set = copy_clips(&r, &[from.into()], false).unwrap();
        let q = paste_attributes(&r, &set, &["d".into()], what, CTX).unwrap().unwrap_or(r.clone());
        assert!(all_of(q.clip("d").unwrap()).is_empty(), "{from}");
    }
    // From another project what they followed is not here, whatever has its name.
    let set = copy_clips(&p, &["t".into()], false).unwrap().elsewhere();
    assert!(set.clips.iter().all(|c| c.follow.is_none()));
}

// ------------------------------------------------------------------- what a track is on: its number

/// The numbers of the tracks of a clip's masks.
fn ids(p: &Project, clip: &str) -> Vec<Option<u64>> {
    let c = p.clip(clip).unwrap();
    let masks = c.effects.iter().filter_map(|e| e.masks.as_ref()).flatten();
    masks.map(|m| m.track.as_ref().and_then(|t| t.id)).collect()
}

/// Mask `n` of clip `id` tracked again: what the tracker found, with the number the old track had.
fn track_again(p: &ValidProject, id: &str, n: usize, x: f64) -> ValidProject {
    let mut q = p.to_project();
    let i = q.clips.position(id).unwrap();
    let mut c = q.clips.make_mut(i);
    let old = &mut Target::Mask(n).of_mut(&mut c).unwrap().track;
    let id = old.as_ref().and_then(|t| t.id);
    *old = serde_json::from_value(track(x)).unwrap();
    old.as_mut().unwrap().id = id;
    drop(c);
    commit(p, q, CTX).unwrap().unwrap()
}

/// `p` as an older Splice wrote it: its tracks have no numbers.
fn older(p: &ValidProject) -> ValidProject {
    let mut q = p.to_project();
    for i in 0..q.clips.len() {
        let mut c = q.clips.make_mut(i);
        for m in c.effects.iter_mut().filter_map(|e| e.masks.as_mut()).flatten() {
            m.track.iter_mut().for_each(|t| t.id = None);
        }
    }
    ValidProject::check(q).unwrap()
}

#[test]
fn a_piece_stays_one_when_its_track_or_the_others_is_made_anew() {
    let cut = cut_at(&tracked(), 1.0);
    let mine = ids(&cut, "c");
    assert!(mine[0].is_some() && mine[1].is_some() && mine[0] != mine[1], "{mine:?}");
    assert_eq!(ids(&cut, "s-1"), mine, "a piece has the numbers");
    assert!(!mine.contains(&ids(&cut, "d")[0]), "another clip's track is on another thing");
    // (A project cut by an older Splice has none until now.)
    for (cut, what) in [(cut.clone(), "cut now"), (older(&cut), "cut before there were numbers")] {
        for anew in ["c", "s-1"] {
            let q = track_again(&cut, anew, 0, 0.7);
            assert_eq!(ids(&q, "c")[0], ids(&q, "s-1")[0], "{what}, {anew}");
            // Saved and opened, and the piece that is followed deleted.
            let q = ValidProject::check(open_native(&save_native(&q)).unwrap()).unwrap();
            let left = delete(&q, "c");
            assert_eq!(found(&left, "t").as_deref(), Some("s-1"), "{what}, {anew}");
            assert_eq!(all_of(left.clip("d2").unwrap())[0].1.clip, *"s-1", "{what}, {anew}: a mask's too");
            assert_eq!(found(&delete(&left, "s-1"), "t"), None, "{what}, {anew}: not a stranger's");
        }
        // Both anew, and cut once more; into a nest with what follows.
        let q = track_again(&track_again(&cut, "c", 0, 0.7), "s-1", 0, 0.8);
        let at = Ctx { time: s(2.0), selected: Some("s-1"), ..CTX };
        let q = split(&q, at, &mut Ids::counter("x-")).unwrap().unwrap();
        let left = delete(&delete(&q, "c"), "s-1");
        assert_eq!(found(&left, "t").as_deref(), Some("x-1"), "{what}");
        let (both, mut fresh) = (["s-1".into(), "x-1".into(), "t".into()], Ids::counter("n-"));
        let r = nest_selection(&q, &both, true, "N", 0, &Default::default(), &mut fresh, &mut None, CTX);
        let r = r.unwrap().unwrap();
        let inside = r.media.iter().find_map(|m| m.nested_project.as_deref()).unwrap();
        assert_eq!((found(inside, "t").as_deref(), ids(inside, "x-1")), (Some("x-1"), ids(&q, "c")), "{what}");
    }
}

#[test]
fn a_copy_is_another_thing() {
    let p = cut_at(&tracked(), 1.0);
    let of = ids(&p, "c");
    let strangers = |q: &Project, id: &str, what: &str| {
        let now = ids(q, id);
        assert!(now.iter().all(|i| i.is_some() && !of.contains(i)), "{what}: {now:?}, copied from {of:?}");
        now
    };
    for p in [p.clone(), older(&p)] {
        // Pasted: pieces of each other as before, here and in another project that has the numbers too.
        for (onto, same) in [(&p, true), (&cut_at(&tracked(), 1.0), false)] {
            let (q, title, made) = paste(&p, onto, &["c", "s-1", "t"], same);
            let films: Vec<_> = made.clips.iter().filter(|c| **c != *title).collect();
            let there = |c: &ClipId| if same { strangers(&q, c, "pasted") } else { ids(&q, c) };
            assert_eq!(there(films[0]), there(films[1]));
            let kept = ids(onto, "c");
            assert!(kept.iter().flatten().all(|i| !ids(&q, films[0]).contains(&Some(*i))), "not the target's");
            let left = delete(&track_again(&q, films[1], 0, 0.6), &found(&q, &title).unwrap());
            let on = found(&left, &title).expect("goes on with the other copy");
            assert!(films.iter().any(|c| **c == *on), "{on}");
        }
        // Duplicated over the title's whole time: no piece, so nothing goes over to it.
        let (mut made, mut fresh) = (Pasted::default(), Ids::counter("q-"));
        let to = To { same_document: true, open: &[] };
        let q = duplicate_clips(&p, &["c".into()], to, CTX, &mut fresh, &mut made).unwrap().unwrap();
        strangers(&q, &made.clips[0], "duplicated");
        // Effects put on another clip, that had a track of its own.
        let effects = Attributes { effects: true, ..Default::default() };
        let set = copy_clips(&p, &["c".into()], false).unwrap();
        let q = paste_attributes(&p, &set, &["d".into()], effects, CTX).unwrap().unwrap();
        strangers(&q, "d", "effects");
        assert_eq!(ids(&q, "c"), ids(&q, "s-1"), "and those copied from stay what they are");
        // A copy of a mask beside it.
        let q = with_masks(&p, |m| m.push(m[0].clone()));
        assert_eq!(ids(&q, "c")[..2], ids(&q, "s-1"));
        assert!(!ids(&q, "c")[..2].contains(&ids(&q, "c")[2]));
    }
    // Its track deleted, then the same tracked anew: the user began again.
    let q = with_masks(&p, |m| m[0].track = None);
    let q = with_masks(&q, |m| m[0].track = serde_json::from_value(track(0.1)).unwrap());
    assert!(ids(&q, "c")[0].is_some() && ids(&q, "c")[0] != ids(&q, "s-1")[0]);
    assert_eq!(found(&delete(&q, "c"), "t"), None);
}

/// Of two masks with the same track the one that is followed stays it, whatever becomes of its track.
#[test]
fn a_mask_with_the_same_track_is_not_the_one_that_is_followed() {
    let on = |p: &Project| (p.clip("t").unwrap().follow.as_ref().map(|f| f.target()), found(p, "t").is_some());
    let first = Some(Target::Mask(0));
    let two = with_masks(&tracked(), |m| m.push(m[0].clone()));
    assert_eq!(on(&with_masks(&two, |m| drop(m.remove(0)))), (None, false));
    for two in [two.clone(), older(&two)] {
        assert_eq!(on(&two), (first, true));
        assert_eq!(on(&track_again(&two, "c", 0, 0.9)), (first, true));
        assert_eq!(on(&with_masks(&two, |m| m[0].track = None)), (first, false));
        // Cut, and the copy tracked anew: each piece's own first mask.
        let q = track_again(&cut_at(&two, 1.0), "c", 2, 0.9);
        assert_eq!(on(&delete(&q, "c")), (first, true));
        // In another place of the piece's list it is found by its number.
        let mut q = q.to_project();
        let i = q.clips.position("s-1").unwrap();
        q.clips.make_mut(i).effects.as_mut().unwrap().masks.as_mut().unwrap().swap(0, 1);
        let q = commit(&cut_at(&two, 1.0), q, CTX).unwrap().unwrap();
        assert_eq!(on(&delete(&q, "c")), (Some(Target::Mask(1)), true));
    }
}

/// A piece that is never on the timeline with the title, but begins where that ends.
#[test]
fn a_piece_that_only_touches_the_title_is_not_followed() {
    let mut q = cut_at(&tracked(), 1.0).to_project();
    let i = q.clips.position("t").unwrap();
    q.clips.make_mut(i).duration = s(1.0);
    let q = ValidProject::check(q).unwrap();
    let left = delete(&q, "c");
    assert_eq!(left.clip("t").unwrap().follow.as_ref().unwrap().clip, *"c", "said to be gone, not given away");
    // Nor when it is copied with that piece only.
    let set = copy_clips(&q, &["s-1".into(), "t".into()], true).unwrap();
    let t = set.clips.iter().find(|c| c.id == *"t").unwrap();
    assert_eq!(t.follow.as_ref().unwrap().clip, *"c");
}

#[test]
fn a_piece_let_go_of_its_subclip_is_one_still_and_another_camera_is_none() {
    let film =
        |id: &str, src: &str| json!({"id": id, "name": id, "src": src, "type": "video", "duration": 60, "fps": 25});
    let with = |mut a: Value, b: Value| {
        a.as_object_mut().unwrap().extend(b.as_object().unwrap().clone());
        a
    };
    let open = |media: Value, clip: Value| {
        let c = json!({"id": "c", "type": "video", "track": 1, "start": 0, "duration": 4, "in": 5,
            "effects": {"masks": [{"shape": "ellipse", "track": track(0.1)}]}});
        let v = json!({"name": "P", "width": 1920, "height": 1080, "fps": 25, "bins": [], "media": media, "clips": [with(c, clip),
            {"id": "t", "type": "title", "title": "Here", "track": 3, "start": 0, "duration": 4, "in": 0, "follow": on(0)}]});
        import_reference(&v, ImportOptions::default()).and_then(|i| i.valid()).expect("valid")
    };
    let part = json!({"parentMediaId": "m", "subclipIn": 5, "subclipOut": 25, "duration": 20});
    let p = open(json!([film("m", "/f.mov"), with(film("part", "/f.mov"), part)]), json!({"mediaId": "part"}));
    let q = free_clip(&cut_at(&p, 1.0), "s-1", CTX).unwrap().unwrap();
    assert_eq!(q.clip("s-1").unwrap().media_id.as_deref(), Some("m"), "of the file itself now");
    assert_eq!(found(&delete(&q, "c"), "t").as_deref(), Some("s-1"));

    let angle = |id: &str| json!({"id": id, "name": id, "mediaId": id, "offset": 0, "duration": 60, "in": 0});
    let cameras = with(film("mc", ""), json!({"multicam": {"angles": [angle("m"), angle("n")]}}));
    let media = json!([film("m", "/f.mov"), film("n", "/g.mov"), cameras]);
    let p = open(media, json!({"mediaId": "mc", "multicamAngle": 0}));
    let cut = |p: &ValidProject, to: usize, t: f64, by: &str| {
        switch_angle(p, to, true, Ctx { time: s(t), ..CTX }, &mut Ids::counter(by)).unwrap().unwrap().project
    };
    let q = cut(&p, 1, 1.0, "s-");
    assert_eq!(found(&delete(&q, "c"), "t"), None, "only the other camera is left");
    let back = cut(&q, 0, 2.0, "x-");
    assert_eq!(found(&delete(&back, "c"), "t").as_deref(), Some("x-1"), "the same camera again");
}

#[test]
fn a_number_that_is_none_is_refused() {
    let with = |id: Value| {
        let mut t = track(0.5);
        t["id"] = id;
        open(on(0), json!({"shape": "ellipse", "track": t}))
    };
    for bad in [json!(0), json!(-1), json!(1.5), json!("1"), json!(9_007_199_254_740_992u64)] {
        let e = with(bad.clone()).expect_err("refused");
        assert!(e.contains("its id is a number from 1"), "{bad}: {e}");
    }
    // At the end of the numbers there are others left.
    let p = with(json!(9_007_199_254_740_991u64)).expect("opens");
    let q = duplicate_clips(
        &p,
        &["d".into()],
        To { same_document: true, open: &[] },
        CTX,
        &mut Ids::counter("q-"),
        &mut Pasted::default(),
    );
    assert_eq!(ids(&q.unwrap().unwrap(), "q-1"), [Some(1)]);
}
