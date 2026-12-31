//! The everyday edits: cut, copy and paste (`edit::clipboard`), paste attributes, sequence
//! settings, freeze frames and replace. Every result reopens through the native format.

use serde_json::{Value, json};
use splice_model::edit::Edge;
use splice_model::edit::Ids;
use splice_model::edit::attributes::{Attributes, paste_attributes};
use splice_model::edit::clipboard::{ClipSet, PasteMode, Pasted, Target, copy_clips, duplicate_clips, paste_clips};
use splice_model::edit::curves::{curve_value, ramp_points, source_delta};
use splice_model::edit::nest::with_nest;
use splice_model::edit::ops::{self, source_at};
use splice_model::edit::ops::{Ctx, PlaceMode, Placement, delete_clips, place_source};
use splice_model::edit::ramp::set_speed_ramp;
use splice_model::edit::replace::{freeze_from, insert_freeze, replace_clip};
use splice_model::edit::sequence::{Besides, SequenceSettings, besides, set_sequence};
use splice_model::migrate::{ImportOptions, import_reference, open_native, save_native};
use splice_model::schema::{AudioTransition, Clip, ClipKind, SourceMarks, Transition};
use splice_model::{ClipId, Code, FrameRate, MediaId, Time, ValidProject};

/// Two linked shots cut together on V1/A1 with a title over the cut, at 25 fps.
fn base() -> Value {
    json!({"name": "P", "width": 1920, "height": 1080, "fps": 25,
    "media": [
        {"id": "m", "name": "Interview", "src": "/clips/interview.mov", "type": "video", "duration": 60, "audioChannels": 2},
        {"id": "b", "name": "Street", "src": "/clips/street.mov", "type": "video", "duration": 10},
        {"id": "w", "name": "Music", "src": "/clips/music.wav", "type": "audio", "duration": 90, "audioChannels": 2}],
    "clips": [
        {"id": "v1", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 2, "in": 1, "linkGroup": "g", "embeddedAudio": false},
        {"id": "a1", "mediaId": "m", "type": "audio", "track": -1, "start": 0, "duration": 2, "in": 1, "linkGroup": "g"},
        {"id": "v2", "mediaId": "m", "type": "video", "track": 1, "start": 2, "duration": 3, "in": 20, "linkGroup": "h", "embeddedAudio": false},
        {"id": "a2", "mediaId": "m", "type": "audio", "track": -1, "start": 2, "duration": 3, "in": 20, "linkGroup": "h"},
        {"id": "t", "type": "title", "track": 2, "start": 1, "duration": 2, "in": 0, "title": "Name"}
    ]})
}

fn open(v: &Value) -> ValidProject {
    import_reference(v, ImportOptions::default()).and_then(|i| i.valid()).expect("valid")
}

fn at(t: f64) -> Ctx<'static> {
    Ctx { time: Time::from_secs_f64(t).unwrap(), selected: None, linking: true, block: None }
}

fn ids(list: &[&str]) -> Vec<ClipId> {
    list.iter().map(|s| ClipId::from(*s)).collect()
}

fn reopens(p: &ValidProject) {
    let back = open_native(&save_native(p)).expect("reopens");
    assert_eq!(&back, p.project(), "native round trip");
}

const HERE: Target<'static> = Target { same_document: true, open: &[] };

fn paste(p: &ValidProject, set: &ClipSet, mode: PasteMode, t: f64) -> Result<(ValidProject, Pasted), String> {
    let mut made = Pasted::default();
    let next = paste_clips(p, set, mode, HERE, at(t), &mut Ids::counter("new-"), &mut made).map_err(|e| e.message)?;
    let next = next.expect("changed");
    reopens(&next);
    Ok((next, made))
}

fn secs(t: Time) -> f64 {
    t.as_secs_f64()
}

fn place(c: &Clip) -> (i32, f64, f64, f64) {
    (c.track.signed(), secs(c.start), secs(c.duration), secs(c.source_in))
}

#[test]
fn a_paste_keeps_tracks_timing_and_links_and_makes_new_clips() {
    let p = open(&base());
    // The picture alone is selected: its sound comes with it.
    let set = copy_clips(&p, &ids(&["v2", "t"]), true).unwrap();
    assert_eq!(set.clips.len(), 3);
    let (next, made) = paste(&p, &set, PasteMode::Overwrite, 10.0).unwrap();
    assert_eq!(next.clips.len(), 8);
    let new: Vec<&Clip> = made.clips.iter().map(|i| next.clip(i).unwrap().as_ref()).collect();
    let mut places: Vec<_> = new.iter().map(|c| place(c)).collect();
    places.sort_by(|a, b| a.partial_cmp(b).unwrap());
    // The title started a second before the shot: it still does.
    assert_eq!(places, [(-1, 11.0, 3.0, 20.0), (1, 11.0, 3.0, 20.0), (2, 10.0, 2.0, 0.0)]);
    assert_eq!(secs(made.end), 14.0);
    let links: Vec<_> = new.iter().filter_map(|c| c.link_group.clone()).collect();
    assert_eq!(links.len(), 2);
    assert_eq!(links[0], links[1]);
    assert_ne!(links[0].as_str(), "h", "a link group of their own");
    assert!(made.media.is_empty(), "the project has the media");
    // With linked selection off only what is selected is copied, and the copy is not half a link.
    let alone = copy_clips(&p, &ids(&["v2"]), false).unwrap();
    let (next, made) = paste(&p, &alone, PasteMode::Overwrite, 10.0).unwrap();
    assert_eq!(next.clip(&made.clips[0]).unwrap().link_group, None);
    assert_eq!(copy_clips(&p, &[], true).unwrap_err().code, Code::InvalidArgument);
}

/// The clips on `track`, in order: where each is and its source In.
fn lane(p: &ValidProject, track: i32) -> Vec<(f64, f64, f64)> {
    let mut v: Vec<_> = p.clips.iter().map(|c| place(c)).filter(|c| c.0 == track).map(|c| (c.1, c.2, c.3)).collect();
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    v
}

#[test]
fn a_paste_overwrites_what_it_lands_on_and_moves_nothing_else() {
    let mut v = base();
    // A one-second shot with sound, to paste.
    v["clips"].as_array_mut().unwrap().extend([
        json!({"id": "v3", "mediaId": "m", "type": "video", "track": 1, "start": 10, "duration": 1, "in": 40, "linkGroup": "k", "embeddedAudio": false}),
        json!({"id": "a3", "mediaId": "m", "type": "audio", "track": -1, "start": 10, "duration": 1, "in": 40, "linkGroup": "k"}),
    ]);
    let p = open(&v);
    let set = copy_clips(&p, &ids(&["v3"]), true).unwrap();
    let link = |p: &ValidProject, track: i32, start: f64| {
        let c = p.clips.iter().find(|c| c.track.signed() == track && secs(c.start) == start);
        c.unwrap_or_else(|| panic!("a clip on {track} at {start}")).link_group.clone().expect("linked")
    };
    // Inside the second shot: it is split around the paste, and each half keeps its own sound.
    let (next, made) = paste(&p, &set, PasteMode::Overwrite, 3.0).unwrap();
    for track in [1, -1] {
        let want = [(0.0, 2.0, 1.0), (2.0, 1.0, 20.0), (3.0, 1.0, 40.0), (4.0, 1.0, 22.0), (10.0, 1.0, 40.0)];
        assert_eq!(lane(&next, track), want, "track {track}");
    }
    let links: Vec<_> = [2.0, 3.0, 4.0].iter().map(|t| link(&next, 1, *t)).collect();
    assert_eq!(links, [2.0, 3.0, 4.0].map(|t| link(&next, -1, t)));
    assert!(links[0] != links[1] && links[1] != links[2] && links[0] != links[2]);
    assert_eq!((made.clips.len(), secs(made.end)), (2, 4.0));
    // The title is on a track nothing lands on.
    assert_eq!(lane(&next, 2), [(1.0, 2.0, 0.0)]);
    // Across the cut: the end of one and the start of the other go.
    let (next, _) = paste(&p, &set, PasteMode::Overwrite, 1.52).unwrap();
    for track in [1, -1] {
        let want = [(0.0, 1.52, 1.0), (1.52, 1.0, 40.0), (2.52, 2.48, 20.52), (10.0, 1.0, 40.0)];
        assert_eq!(lane(&next, track), want, "track {track}");
    }
    // Over a whole clip, exactly: it goes.
    let first = copy_clips(&p, &ids(&["v1"]), true).unwrap();
    let (next, _) = paste(&p, &first, PasteMode::Overwrite, 10.0).unwrap();
    assert!(next.clip("v3").is_none() && next.clip("a3").is_none());
    // The picture alone: the sound under it stays whole and linked, as Overwrite leaves it.
    let picture = copy_clips(&p, &ids(&["v3"]), false).unwrap();
    let (next, _) = paste(&p, &picture, PasteMode::Overwrite, 3.0).unwrap();
    assert_eq!(lane(&next, -1), lane(&p, -1));
    let marks =
        SourceMarks { mark_in: Some(Time::from_secs(40)), mark_out: Some(Time::from_secs(41)), ..Default::default() };
    let how = Placement {
        mode: PlaceMode::Overwrite,
        track: Some(1),
        audio_track: None,
        marks: Some(marks),
        at: Some(Time::from_secs(3)),
    };
    let overwrite = place_source(&p, "m", &how, at(3.0), &mut Ids::counter("new-")).unwrap().unwrap();
    assert_eq!(lane(&next, 1), lane(&overwrite, 1));
    let partners = |p: &ValidProject| {
        let g = p.clip("a2").unwrap().link_group.clone();
        let mut s: Vec<_> = p.clips.iter().filter(|c| g.is_some() && c.link_group == g).map(|c| place(c)).collect();
        s.sort_by(|a, b| a.partial_cmp(b).unwrap());
        s
    };
    assert_eq!(partners(&next), partners(&overwrite));
}

#[test]
fn a_gap_between_pasted_clips_overwrites_nothing() {
    // The two shots with a second of nothing between them, over one long clip.
    let mut v = base();
    v["clips"][2]["start"] = json!(3);
    v["clips"][3]["start"] = json!(3);
    v["clips"].as_array_mut().unwrap().push(
        json!({"id": "long", "mediaId": "m", "type": "video", "track": 1, "start": 10, "duration": 20, "in": 0, "embeddedAudio": false}),
    );
    let p = open(&v);
    let set = copy_clips(&p, &ids(&["v1", "v2"]), true).unwrap();
    let (next, made) = paste(&p, &set, PasteMode::Overwrite, 12.0).unwrap();
    let want = [(10.0, 2.0, 0.0), (12.0, 2.0, 1.0), (14.0, 1.0, 4.0), (15.0, 3.0, 20.0), (18.0, 12.0, 8.0)];
    assert_eq!(lane(&next, 1)[2..], want);
    assert_eq!(made.clips.len(), 4);
    // Two that touch: the clip under both goes on after the second.
    let p = open(&{
        let mut v = v.clone();
        v["clips"][2]["start"] = json!(2);
        v["clips"][3]["start"] = json!(2);
        v
    });
    let set = copy_clips(&p, &ids(&["v1", "v2"]), true).unwrap();
    let (next, _) = paste(&p, &set, PasteMode::Overwrite, 12.0).unwrap();
    assert_eq!(lane(&next, 1)[2..], [(10.0, 2.0, 0.0), (12.0, 2.0, 1.0), (14.0, 3.0, 20.0), (17.0, 13.0, 7.0)]);
}

#[test]
fn a_paste_over_a_dissolve_removes_it_and_is_never_refused_for_one() {
    let mut v = base();
    // The dissolve lies wholly in the second shot, from the cut on.
    v["clips"][2]["transition"] = json!("dissolve");
    v["clips"][2]["transitionDuration"] = json!(0.4);
    v["clips"][2]["transitionBefore"] = json!(0);
    // A shot with no source to spare after its end.
    v["clips"].as_array_mut().unwrap().push(
        json!({"id": "tail", "mediaId": "b", "type": "video", "track": 1, "start": 10, "duration": 1, "in": 9, "embeddedAudio": false}),
    );
    v["clips"].as_array_mut().unwrap().push(
        json!({"id": "room", "mediaId": "b", "type": "video", "track": 1, "start": 12, "duration": 1, "in": 2, "embeddedAudio": false}),
    );
    let p = open(&v);
    let kind = |t: f64, which: &str| {
        let set = copy_clips(&p, &ids(&[which]), false).unwrap();
        let (next, _) = paste(&p, &set, PasteMode::Overwrite, t).unwrap();
        let c =
            next.clips.iter().filter(|c| c.track.signed() == 1).find(|c| secs(c.source_in) >= 20.0).unwrap().clone();
        c.transition_kind().as_str().to_string()
    };
    // On it: gone. Beside it, on the first shot's middle: untouched.
    assert_eq!((kind(1.6, "room"), kind(2.2, "room")), ("none".into(), "none".into()));
    assert_eq!(kind(0.4, "room"), "dissolve");
    // Up to the cut: it comes from the pasted shot now, when that has the frames for it.
    assert_eq!(kind(1.0, "room"), "dissolve");
    assert_eq!(kind(1.0, "tail"), "none");
}

#[test]
fn paste_insert_makes_room_and_a_locked_track_refuses_both() {
    let p = open(&base());
    let set = copy_clips(&p, &ids(&["v2"]), true).unwrap();
    // Between the shots: the second one and its sound move along; the title is cut there too
    // (its track is sync-locked) and its rest moves.
    let (next, made) = paste(&p, &set, PasteMode::Insert, 2.0).unwrap();
    assert_eq!(place(next.clip("v2").unwrap()), (1, 5.0, 3.0, 20.0));
    assert_eq!(place(next.clip("a2").unwrap()), (-1, 5.0, 3.0, 20.0));
    assert_eq!(place(next.clip("t").unwrap()), (2, 1.0, 1.0, 0.0));
    assert!(next.clips.iter().any(|c| c.kind == ClipKind::Title && secs(c.start) == 5.0));
    assert!(made.clips.iter().all(|i| secs(next.clip(i).unwrap().start) == 2.0));
    // A locked track refuses both, naming it.
    let mut v = base();
    v["trackState"] = json!({"audio:-1": {"locked": true}});
    let locked = open(&v);
    for mode in [PasteMode::Overwrite, PasteMode::Insert] {
        // In the clear and over a clip.
        for t in [10.0, 1.0] {
            assert_eq!(paste(&locked, &set, mode, t).unwrap_err(), "Unlock audio track 1 before editing.");
        }
    }
}

#[test]
fn a_transition_is_kept_only_with_the_clip_it_comes_from() {
    let mut v = base();
    v["clips"][2]["transition"] = json!("dissolve");
    v["clips"][2]["transitionDuration"] = json!(0.4);
    let p = open(&v);
    let alone = copy_clips(&p, &ids(&["v2"]), true).unwrap();
    let both = copy_clips(&p, &ids(&["v1", "v2"]), true).unwrap();
    let dissolves = |s: &ClipSet| {
        let (n, m) = paste(&p, s, PasteMode::Overwrite, 20.0).unwrap();
        m.clips.iter().filter(|i| n.clip(i).unwrap().transition_kind().as_str() == "dissolve").count()
    };
    assert_eq!((dissolves(&alone), dissolves(&both)), (0, 1));
}

#[test]
fn a_duplicate_follows_the_original_and_pushes_only_what_is_in_the_way() {
    let p = open(&base());
    let run = |which: &[&str]| {
        let mut made = Pasted::default();
        let mut new = Ids::counter("new-");
        let next = duplicate_clips(&p, &ids(which), HERE, at(0.0), &mut new, &mut made).unwrap().unwrap();
        reopens(&next);
        (next, made)
    };
    // The last shot: there is room after it.
    let (next, made) = run(&["v2"]);
    assert!(made.clips.iter().all(|i| secs(next.clip(i).unwrap().start) == 5.0));
    assert_eq!(place(next.clip("t").unwrap()), (2, 1.0, 2.0, 0.0), "nothing else moved");
    // The first: the second makes room.
    let (next, made) = run(&["v1"]);
    assert!(made.clips.iter().all(|i| secs(next.clip(i).unwrap().start) == 2.0));
    assert_eq!(place(next.clip("v2").unwrap()), (1, 4.0, 3.0, 20.0), "moved along whole, not overwritten");
    assert_eq!(place(next.clip("a2").unwrap()), (-1, 4.0, 3.0, 20.0));
}

#[test]
fn clips_from_another_project_bring_their_media_and_never_take_a_strangers() {
    let from = open(&base());
    let set = copy_clips(&from, &ids(&["v2"]), true).unwrap();
    // Another project whose "m" is a different file, at another rate.
    let to = open(&json!({"name": "Q", "width": 1280, "height": 720, "fps": 24,
        "media": [{"id": "m", "name": "Other", "src": "/clips/other.mov", "type": "video", "duration": 5}], "clips": []}));
    let mut made = Pasted::default();
    let there = Target { same_document: false, open: &[] };
    let mut new = Ids::counter("new-");
    let next = paste_clips(&to, &set, PasteMode::Overwrite, there, at(1.0), &mut new, &mut made).unwrap().unwrap();
    reopens(&next);
    assert_eq!(made.media, ["Interview"]);
    assert_eq!(next.media.len(), 2);
    for i in &made.clips {
        let c = next.clip(i).unwrap();
        assert_eq!(next.media_of(c).unwrap().src, "/clips/interview.mov");
        assert_eq!((secs(c.start), secs(c.duration)), (1.0, 3.0));
    }
    // Pasted again: the media is there now.
    let again = paste_clips(&next, &set, PasteMode::Overwrite, there, at(5.0), &mut new, &mut made).unwrap().unwrap();
    assert_eq!((again.media.len(), made.media.len()), (2, 0));
}

#[test]
fn two_subclips_of_one_file_stay_two_in_another_project() {
    let mut v = base();
    for (id, from) in [("s1", 1), ("s2", 10)] {
        v["media"].as_array_mut().unwrap().push(json!({"id": id, "name": id, "src": "/clips/interview.mov",
            "type": "video", "duration": 4, "audioChannels": 2, "parentMediaId": "m", "subclipIn": from, "subclipOut": from + 4}));
        v["clips"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id": format!("c{id}"), "mediaId": id, "type": "video", "track": 1,
            "start": from + 9, "duration": 2, "in": 0, "embeddedAudio": false}));
    }
    let from = open(&v);
    let mut to = open(&json!({"name": "Q", "width": 1920, "height": 1080, "fps": 25, "media": [], "clips": []}));
    let mut new = Ids::counter("new-");
    let there = Target { same_document: false, open: &[] };
    for (n, (clip, starts)) in [("cs1", 1.0), ("cs2", 10.0), ("cs1", 1.0)].into_iter().enumerate() {
        let set = copy_clips(&from, &ids(&[clip]), true).unwrap();
        let mut made = Pasted::default();
        let t = at(n as f64 * 5.0);
        to = paste_clips(&to, &set, PasteMode::Overwrite, there, t, &mut new, &mut made).unwrap().unwrap();
        reopens(&to);
        let item = to.media_of(to.clip(&made.clips[0]).unwrap()).unwrap();
        assert_eq!(item.subclip_in.map(secs), Some(starts), "{clip} plays its own range");
    }
    assert_eq!(to.media.len(), 3, "the file and its two subclips, once each");
}

#[test]
fn a_nest_from_another_project_is_a_nest_of_its_own_and_none_goes_into_itself() {
    let nest = |inner: &str| {
        json!({"name": "P", "width": 1920, "height": 1080, "fps": 25,
        "media": [{"id": "n", "name": "Nested Sequence 1", "src": "", "type": "video", "duration": 2,
            "nestedSequence": "nest-n", "nestedProject": {"name": "Nested Sequence 1", "width": 1920, "height": 1080, "fps": 25,
                "media": [{"id": "x", "name": inner, "src": format!("/clips/{inner}.mov"), "type": "video", "duration": 5}],
                "clips": [{"id": "c", "mediaId": "x", "type": "video", "track": 1, "start": 0, "duration": 2, "in": 0}]}}],
        "clips": [{"id": "k", "mediaId": "n", "type": "video", "track": 1, "start": 0, "duration": 2, "in": 0, "nestedSequence": "nest-n"}]})
    };
    let (one, two) = (open(&nest("one")), open(&nest("two")));
    let set = copy_clips(&one, &ids(&["k"]), true).unwrap();
    let mut made = Pasted::default();
    let mut new = Ids::counter("new-");
    let there = Target { same_document: false, open: &[] };
    let next = paste_clips(&two, &set, PasteMode::Overwrite, there, at(4.0), &mut new, &mut made).unwrap().unwrap();
    reopens(&next);
    let c = next.clip(&made.clips[0]).unwrap();
    let m = next.media_of(c).unwrap();
    assert_eq!(m.nested_project.as_ref().unwrap().media[0].name, "one");
    assert_ne!(m.nested_sequence, two.media[0].nested_sequence);
    assert_eq!(c.nested_sequence, m.nested_sequence);
    // In the same document it is the same nest.
    let (next, _) = paste(&one, &set, PasteMode::Overwrite, 4.0).unwrap();
    assert_eq!(next.media.len(), 1);
    // Inside itself, and past four levels: refused.
    let inside = open(&json!({"name": "in", "width": 1920, "height": 1080, "fps": 25, "media": [], "clips": []}));
    let run = |open: &[String], new: &mut Ids| {
        let to = Target { same_document: true, open };
        paste_clips(&inside, &set, PasteMode::Overwrite, to, at(0.0), new, &mut Pasted::default()).unwrap_err().code
    };
    assert_eq!(run(&["nest-n".into()], &mut new), Code::CircularNesting);
    assert_eq!(run(&["a".into(), "b".into(), "c".into(), "d".into()], &mut new), Code::NestingTooDeep);
}

fn graded() -> ValidProject {
    let mut v = base();
    let c = &mut v["clips"][0];
    c["transform"] = json!({"scale": 150, "x": 10});
    c["opacity"] = json!(60);
    c["color"] = json!({"brightness": 100, "contrast": 130, "saturation": 80});
    c["effects"] = json!({"crop": {"left": 10}, "blend": "screen", "masks": [{"shape": "ellipse", "width": 40}]});
    c["keyframes"] = json!({"opacity": [{"time": 0, "value": 0}, {"time": 1, "value": 60}, {"time": 2, "value": 100}]});
    v["clips"][1]["volume"] = json!(50);
    v["clips"][1]["keyframes"] = json!({"volume": [{"time": 0, "value": 0}, {"time": 2, "value": 50}],
        "pan": [{"time": 0, "value": -100}, {"time": 1, "value": 100}]});
    open(&v)
}

#[test]
fn pasted_attributes_are_the_chosen_ones_with_keyframes_fitted_to_the_clip() {
    let p = graded();
    let set = copy_clips(&p, &ids(&["v1"]), true).unwrap();
    let all =
        Attributes { motion: true, opacity: true, effects: true, colour: true, sound: true, ..Default::default() };
    let next = paste_attributes(&p, &set, &ids(&["v2", "a2"]), all, at(0.0)).unwrap().unwrap();
    reopens(&next);
    let (from, v2, a2) = (p.clip("v1").unwrap(), next.clip("v2").unwrap(), next.clip("a2").unwrap());
    assert_eq!(
        (&v2.transform, v2.opacity, &v2.color, &v2.effects),
        (&from.transform, from.opacity, &from.color, &from.effects)
    );
    assert_eq!(v2.effects.as_ref().unwrap().masks.as_ref().map(Vec::len), Some(1));
    assert_eq!(a2.volume, Some(50.0));
    // Two seconds of keys on a clip of three.
    let times = |c: &Clip, k: &str| -> Vec<f64> {
        c.keyframes.as_ref().unwrap()[k].iter().map(|k| (secs(k.time) * 100.0).round() / 100.0).collect()
    };
    assert_eq!(times(v2, "opacity"), [0.0, 1.5, 3.0]);
    assert_eq!((times(a2, "volume"), times(a2, "pan")), (vec![0.0, 3.0], vec![0.0, 1.5]));
    assert!(!v2.keyframes.as_ref().unwrap().contains_key("volume"), "the sound's keys go on the sound");
    assert_eq!(place(v2), place(p.clip("v2").unwrap()), "place and source untouched");
    // Only what is ticked; the rest stays the clip's own.
    let only = Attributes { opacity: true, ..Default::default() };
    let next = paste_attributes(&p, &set, &ids(&["v2", "a2", "t"]), only, at(0.0)).unwrap().unwrap();
    assert_eq!(next.clip("v2").unwrap().color, p.clip("v2").unwrap().color);
    assert_eq!(next.clip("a2"), p.clip("a2"));
    assert_eq!(times(next.clip("t").unwrap(), "opacity"), [0.0, 1.0, 2.0]);
    // From a clip without them, they are reset.
    let plain = copy_clips(&p, &ids(&["v2"]), true).unwrap();
    let next = paste_attributes(&p, &plain, &ids(&["v1", "a1"]), all, at(0.0)).unwrap().unwrap();
    let v1 = next.clip("v1").unwrap();
    assert!(v1.transform.is_none() && v1.effects.is_none() && v1.keyframes.is_none());
    assert!(next.clip("a1").unwrap().keyframes.is_none());
    let none = paste_attributes(&p, &set, &ids(&["v2"]), Attributes::default(), at(0.0));
    assert_eq!(none.unwrap_err().code, Code::InvalidArgument);
}

#[test]
fn pasted_speed_keeps_the_source_range_and_takes_the_sound_along() {
    let mut v = base();
    v["clips"][0]["speed"] = json!(2);
    v["clips"][1]["speed"] = json!(2);
    v["clips"][0]["reverse"] = json!(true);
    v["clips"][1]["reverse"] = json!(true);
    let p = open(&v);
    let speed = Attributes { speed: true, ..Default::default() };
    let set = copy_clips(&p, &ids(&["v1"]), true).unwrap();
    let next = paste_attributes(&p, &set, &ids(&["v2", "a2"]), speed, at(0.0)).unwrap().unwrap();
    reopens(&next);
    for id in ["v2", "a2"] {
        let c = next.clip(id).unwrap();
        assert_eq!((c.speed(), c.is_reverse(), secs(c.duration), secs(c.source_in)), (2.0, true, 1.52, 20.0), "{id}");
    }
    // A slower speed that runs into the next clip is refused with the reason.
    let mut v = base();
    v["clips"][2]["speed"] = json!(0.5);
    v["clips"][3]["speed"] = json!(0.5);
    let p = open(&v);
    let set = copy_clips(&p, &ids(&["v2"]), true).unwrap();
    let e = paste_attributes(&p, &set, &ids(&["v1"]), speed, at(0.0)).unwrap_err();
    assert!(e.message.contains("leave Speed out"), "{}", e.message);
}

#[test]
fn a_pasted_ramp_is_stretched_to_play_the_clips_own_source_range() {
    let mut v = base();
    let ramp = json!({"speed": [{"time": 0, "value": 100}, {"time": 2, "value": 300}]});
    v["clips"][0]["keyframes"] = ramp.clone();
    v["clips"][1]["keyframes"] = ramp;
    let p = open(&v);
    let speed = Attributes { speed: true, ..Default::default() };
    let set = copy_clips(&p, &ids(&["v1"]), true).unwrap();
    let next = paste_attributes(&p, &set, &ids(&["v2"]), speed, at(0.0)).unwrap().unwrap();
    reopens(&next);
    // The ramp plays four seconds in two; this clip has three to play.
    for id in ["v2", "a2"] {
        let c = next.clip(id).unwrap();
        let knots: Vec<_> = ramp_points(c).unwrap().iter().map(|k| (k.time, k.value)).collect();
        assert_eq!(knots, [(0.0, 100.0), (1.5, 300.0)], "{id}");
        assert_eq!((secs(c.source_in), secs(c.duration)), (20.0, 1.52), "{id}");
    }
}

fn settings(p: &ValidProject, rate: FrameRate) -> SequenceSettings {
    SequenceSettings::of(p).at_rate(rate)
}

#[test]
fn a_new_rate_moves_cuts_to_the_new_frames_and_leaves_sound_where_it_was() {
    let mut v = base();
    // A cut at frame 53 of 25 fps (2.12 s), and unbroken sound under it.
    for (i, start, len, from) in [(0, 0.0, 2.12, 1.0), (1, 0.0, 2.12, 1.0), (2, 2.12, 3.0, 20.0), (3, 2.12, 3.0, 3.12)]
    {
        v["clips"][i]["start"] = json!(start);
        v["clips"][i]["duration"] = json!(len);
        v["clips"][i]["in"] = json!(from);
    }
    v["startTimecode"] = json!(90_000 + 24);
    v["markers"] = json!([{"id": "k", "name": "M", "time": 2.12}]);
    v["marks"] = json!({"in": 1.04, "out": 2.12});
    let p = open(&v);
    let film = FrameRate::new(24000, 1001).unwrap();
    let mut moved = Vec::new();
    let next = set_sequence(&p, &settings(&p, film), at(0.0), &mut moved).unwrap().unwrap();
    reopens(&next);
    assert_eq!(next.frame_rate, film);
    assert_eq!(next.timecode().label(Time::ZERO), "01:00:00:23", "the start keeps its label");
    for c in &next.clips {
        assert!(film.is_on_grid(c.start) && film.is_on_grid(c.duration), "{}", c.id);
        let old = p.clip(&c.id).unwrap();
        let near = |a: Time, b: Time| secs(a - b).abs() <= secs(film.frame()) / 2.0 + 1e-9;
        assert!(near(c.start, old.start) && near(c.end(), old.end()), "{} by half a frame at most", c.id);
        if c.kind == ClipKind::Audio {
            let plays = |c: &Clip| secs(c.source_in) - secs(c.start);
            assert!((plays(c) - plays(old)).abs() < 1e-6, "{} plays when it did", c.id);
        } else {
            assert_eq!(c.source_in, old.source_in, "the first frame is the one chosen");
        }
    }
    assert_eq!(next.clip("v1").unwrap().end(), next.clip("v2").unwrap().start, "still cut together");
    assert_eq!(next.markers.as_ref().unwrap()[0].time, next.clip("v2").unwrap().start);
    let marks = next.marks.as_ref().unwrap();
    let near = |s: f64| Some(film.snap(Time::from_secs_f64(s).unwrap()));
    assert_eq!((marks.mark_in, marks.mark_out), (near(1.04), near(2.12)), "on the new frames");
    assert!(moved.iter().any(|m| m.id.as_str() == "v2" && m.start != Time::ZERO));
    // And back: the cut is where it was.
    let back = set_sequence(&next, &settings(&next, p.frame_rate), at(0.0), &mut moved).unwrap().unwrap();
    assert_eq!(back.clip("v2").unwrap().start, p.clip("v2").unwrap().start);
}

#[test]
fn a_new_rate_leaves_reversed_sound_where_it_was() {
    let mut v = base();
    // Its end is off the new frames: 2.12 s is 50.88 frames of 24.
    for i in [0, 1] {
        v["clips"][i]["duration"] = json!(2.12);
        v["clips"][i]["speed"] = json!(2);
        v["clips"][i]["reverse"] = json!(true);
    }
    for i in [2, 3] {
        v["clips"][i]["start"] = json!(2.12);
    }
    let p = open(&v);
    let next = set_sequence(&p, &settings(&p, FrameRate::whole(24).unwrap()), at(0.0), &mut Vec::new());
    let next = next.unwrap().unwrap();
    reopens(&next);
    let (old, new) = (p.clip("a1").unwrap(), next.clip("a1").unwrap());
    assert_eq!(secs(new.end()), 2.125);
    // What plays at a second.
    let at_one = |c: &Clip| secs(c.source_in) + (secs(c.end()) - 1.0) * c.speed();
    assert!((at_one(new) - at_one(old)).abs() < 1e-6, "{} {}", at_one(new), at_one(old));
}

#[test]
fn a_new_rate_says_what_changes_besides_the_clips() {
    let mut v = base();
    v["clips"][2]["transition"] = json!("dissolve");
    v["clips"][2]["transitionDuration"] = json!(0.48);
    v["markers"] = json!([{"id": "k", "name": "On both", "time": 2}, {"id": "l", "name": "Off", "time": 2.12}]);
    v["marks"] = json!({"in": 1, "out": 2.12});
    let to = |v: &Value, rate: u32| {
        let p = open(v);
        let next = set_sequence(&p, &settings(&p, FrameRate::whole(rate).unwrap()), at(0.0), &mut Vec::new());
        besides(&p, &next.unwrap().unwrap())
    };
    let all = Besides { transitions: 1, markers: 1, marks_moved: true, marks_dropped: false };
    assert_eq!(to(&v, 24), all);
    // A marker whose length alone changes: 1 s is a frame of both, 1.52 s is not.
    let mut long = v.clone();
    long["markers"] = json!([{"id": "k", "name": "On both", "time": 1, "duration": 0.52}]);
    assert_eq!(to(&long, 24), all);
    assert_eq!(to(&v, 50), Besides::default(), "every frame of 25 is one of 50");
    // 12.48 and 11.52 frames of 24: In and Out meet.
    v["marks"] = json!({"in": 0.48, "out": 0.52});
    assert_eq!(to(&v, 24), Besides { marks_moved: false, marks_dropped: true, ..all });
}

#[test]
fn a_marker_ends_on_the_frame_nearest_its_end_at_a_new_rate() {
    // 12.48 frames of 24 and 12.48 more: the end is 24.96, so 25, not 12 and 12.
    let mut v = base();
    v["markers"] = json!([{"id": "k", "name": "Range", "time": 0.52, "duration": 0.52}]);
    let p = open(&v);
    let to = FrameRate::whole(24).unwrap();
    let next = set_sequence(&p, &settings(&p, to), at(0.0), &mut Vec::new()).unwrap().unwrap();
    let m = &next.markers.as_ref().unwrap()[0];
    assert_eq!((m.time, m.duration), (to.frames(12), Some(to.frames(13))));
}

#[test]
fn a_new_rate_that_only_rounds_a_converted_project_says_nothing() {
    // Seconds as another program writes them for 29.97 meant literally, off a frame, and of a
    // length that is no whole number of frames.
    let mut v = base();
    v["fps"] = json!(29.97);
    v["clips"].as_array_mut().unwrap().truncate(1);
    v["clips"][0]["transition"] = json!("fade");
    v["clips"][0]["transitionDuration"] = json!(1);
    let frame = |n: f64| n / 29.97;
    v["markers"] = json!([
        {"id": "k", "name": "Literal", "time": frame(107892.0), "duration": frame(30.0)},
        {"id": "l", "name": "Off", "time": 2.015, "duration": 0.99}]);
    v["marks"] = json!({"in": 1.004, "out": frame(53946.0)});
    // 14 frames to six decimals, a third of a microsecond short of them.
    v["clips"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id": "v3", "mediaId": "m", "type": "video", "track": 2, "start": 9,
        "duration": 2, "in": 1, "transition": "fade", "transitionDuration": 0.467133, "embeddedAudio": false}));
    let p = open(&v);
    let (ntsc, double) = (p.frame_rate, FrameRate::new(60000, 1001).unwrap());
    let next = set_sequence(&p, &settings(&p, double), at(0.0), &mut Vec::new()).unwrap().unwrap();
    assert_eq!(besides(&p, &next), Besides::default(), "every frame of 29.97 is one of 59.94");
    for (a, b) in p.markers.iter().flatten().zip(next.markers.iter().flatten()) {
        assert_eq!(b.time, ntsc.snap(a.time), "{} is on the frame it was shown at", b.name);
    }
    // A size alone changes nothing else either.
    let tall = SequenceSettings { width: 1080, height: 1920, ..SequenceSettings::of(&p) };
    let next = set_sequence(&p, &tall, at(0.0), &mut Vec::new()).unwrap().unwrap();
    assert_eq!(besides(&p, &next), Besides::default());
}

#[test]
fn a_transition_that_would_start_before_the_sequence_is_refused_for_that() {
    let mut v = base();
    v["clips"][2]["transition"] = json!("dissolve");
    v["clips"][2]["transitionBefore"] = json!(0.16);
    v["clips"][2]["transitionDuration"] = json!(0.32);
    v["clips"].as_array_mut().unwrap().drain(..2);
    let p = open(&v);
    let to = |t: f64| {
        let place = ops::Move { id: "v2".into(), start: at(t).time, track: 1 };
        ops::move_clips(&p, &[place], at(0.0).without_links()).map(|_| ())
    };
    let e = to(0.0).unwrap_err();
    assert_eq!(e.code, Code::TransitionHandles);
    assert_eq!(e.message, "This transition needs 0.16 s of unused incoming footage.", "the reference's own");
    assert!(e.shown().starts_with("This transition starts 0.16 s before its clip"));
    to(0.16).expect("room for it");
    // Too little footage is another reason.
    v["clips"][0]["in"] = json!(0.08);
    v["clips"][0]["transitionBefore"] = json!(0.04);
    v["clips"][0]["transitionDuration"] = json!(0.08);
    let p = open(&v);
    let e = ops::trim_edge(&p, "v2", Edge::Start, at(1.92).time, false, at(0.0).without_links()).unwrap_err();
    assert_eq!(e.shown(), "This transition needs 0.04 s of unused incoming footage.");
}

#[test]
fn a_marker_on_a_reversed_nest_that_stores_no_rate_reads_its_sequences() {
    let inner = json!({"name": "N", "width": 1920, "height": 1080, "fps": 60, "media": [], "clips": []});
    let p = open(&json!({"name": "P", "width": 1920, "height": 1080, "fps": 25,
        "media": [{"id": "n", "name": "N", "src": "", "type": "video", "duration": 9, "nestedSequence": "nest-n",
            "nestedProject": inner}],
        "clips": [{"id": "v", "mediaId": "n", "type": "video", "track": 1, "start": 0, "duration": 4, "in": 1,
            "reverse": true, "nestedSequence": "nest-n", "embeddedAudio": false}]}));
    assert_eq!(p.media[0].fps, None);
    let sixty = FrameRate::whole(60).unwrap();
    for t in [0.0, 1.0, 1.04, 3.96] {
        let next = ops::add_clip_marker(&p, at(t), &mut Ids::counter("n")).unwrap().unwrap();
        let marker = next.clip("v").unwrap().markers.as_ref().unwrap()[0].time;
        let frame = |t: Time| sixty.frame_floor(t + Time::from_ticks(1000));
        assert_eq!(frame(marker), frame(source_at(p.clip("v").unwrap(), at(t).time)), "{t}");
    }
}

#[test]
fn a_marker_on_a_held_frame_is_listed_where_the_hold_begins() {
    let mut v = base();
    v["clips"][2]["keyframes"] = json!({"speed": [
        {"time": 0, "value": 100}, {"time": 1, "value": 100, "easing": "hold"}, {"time": 1.04, "value": 0}, {"time": 3, "value": 0}]});
    let p = open(&v);
    for (t, from) in [(2.4, 2.4), (4.0, 3.04), (4.96, 3.04)] {
        let next = ops::add_clip_marker(&p, at(t), &mut Ids::counter("n")).unwrap().unwrap();
        let c = next.clip("v2").unwrap();
        let local = ops::local_for(c, p.frame_rate, c.markers.as_ref().unwrap()[0].time).expect("it is shown");
        assert!((secs(c.start + local) - from).abs() < 0.001, "{t}: {}", secs(c.start + local));
    }
    // Outside what the clip plays: nowhere.
    let c = p.clip("v1").unwrap();
    for (source, there) in [(0.99, false), (1.0, true), (2.99, true), (3.0, false)] {
        assert_eq!(ops::local_for(c, p.frame_rate, at(source).time).is_some(), there, "{source}");
    }
}

#[test]
fn drop_frame_stays_as_it_was_between_the_two_drop_frame_rates() {
    let (ntsc, double) = (FrameRate::new(30000, 1001).unwrap(), FrameRate::new(60000, 1001).unwrap());
    for drop in [true, false] {
        let mut v = base();
        v["fps"] = json!(29.97);
        v["dropFrame"] = json!(drop);
        v["clips"] = json!([]);
        let p = open(&v);
        assert_eq!((p.frame_rate, SequenceSettings::of(&p).drop_frame), (ntsc, drop));
        let next = set_sequence(&p, &settings(&p, double), at(0.0), &mut Vec::new()).unwrap().unwrap();
        let there = SequenceSettings::of(&next);
        assert_eq!(there.drop_frame, drop);
        assert_eq!(settings(&next, ntsc).drop_frame, drop, "and back");
    }
}

#[test]
fn a_nests_media_item_takes_its_new_size_and_rate() {
    let inner = json!({"name": "N", "width": 1920, "height": 1080, "fps": 25, "media": [], "clips": []});
    let p = open(&json!({"name": "P", "width": 1920, "height": 1080, "fps": 25, "clips": [],
        "media": [{"id": "n", "name": "N", "src": "", "type": "video", "duration": 2, "fps": 25, "width": 1920,
            "height": 1080, "nestedSequence": "nest-n", "nestedProject": inner}]}));
    let child = ValidProject::try_from(p.media[0].nested_project.as_deref().unwrap().clone()).unwrap();
    let tall = SequenceSettings { width: 1080, height: 1920, ..settings(&child, FrameRate::whole(50).unwrap()) };
    let child = set_sequence(&child, &tall, at(0.0), &mut Vec::new()).unwrap().unwrap();
    let item = with_nest(&p, &MediaId::from("n"), &child).media[0].clone();
    assert_eq!((item.extra["width"].as_u64(), item.extra["height"].as_u64()), (Some(1080), Some(1920)));
    assert_eq!(item.fps, Some(50.0));
}

#[test]
fn a_new_rate_never_reads_past_a_source_and_shortens_a_transition_with_no_handle_left() {
    // The first shot ends on its source's last frame less the handle its dissolve uses.
    let mut v = base();
    v["clips"][0]["start"] = json!(0.04);
    v["clips"][0]["duration"] = json!(2.08);
    v["clips"][0]["in"] = json!(57.44);
    v["clips"][1]["start"] = json!(0.04);
    v["clips"][1]["duration"] = json!(2.08);
    v["clips"][1]["in"] = json!(57.44);
    for i in [2, 3] {
        v["clips"][i]["start"] = json!(2.12);
        v["clips"][i]["duration"] = json!(40);
    }
    v["clips"][2]["transition"] = json!("dissolve");
    v["clips"][2]["transitionDuration"] = json!(0.48);
    let p = open(&v);
    for (n, d) in [(24, 1), (24000, 1001), (30000, 1001), (30, 1), (50, 1), (60, 1)] {
        let rate = FrameRate::new(n, d).unwrap();
        let next = set_sequence(&p, &settings(&p, rate), at(0.0), &mut Vec::new()).unwrap().unwrap();
        reopens(&next);
        for c in next.clips.iter().filter(|c| c.media_id.is_some()) {
            assert!(secs(c.source_in + source_delta(c, Time::ZERO, c.duration)) <= 60.0 + 1e-9, "{rate} {}", c.id);
        }
        let dissolve = next.clip("v2").unwrap().transition_duration.unwrap();
        assert!(secs(dissolve) > 0.4 && secs(dissolve) <= 0.48 + 1e-9, "{rate}: {}", secs(dissolve));
    }
}

#[test]
fn a_new_rate_opens_no_gap_after_a_clip_that_plays_its_source_to_the_end() {
    // Both first shots run to their source's last frame, with source to spare before their In.
    let mut v = base();
    for i in [0, 1] {
        v["clips"][i]["start"] = json!(0.04);
        v["clips"][i]["duration"] = json!(2.08);
        v["clips"][i]["in"] = json!(57.92);
    }
    for i in [2, 3] {
        v["clips"][i]["start"] = json!(2.12);
        v["clips"][i]["duration"] = json!(40);
    }
    let p = open(&v);
    for (n, d) in [(24, 1), (24000, 1001), (30000, 1001), (30, 1), (50, 1), (60, 1)] {
        let rate = FrameRate::new(n, d).unwrap();
        let next = set_sequence(&p, &settings(&p, rate), at(0.0), &mut Vec::new()).unwrap().unwrap();
        reopens(&next);
        let (a, b) = (next.clip("v1").unwrap(), next.clip("v2").unwrap());
        assert_eq!(a.end(), b.start, "{rate}");
        let plays_to = secs(a.source_in + source_delta(a, Time::ZERO, a.duration));
        assert!(plays_to <= 60.0 + 1e-9 && secs(a.source_in) > 57.92 - 1.0 / rate.as_f64(), "{rate}: {plays_to}");
    }
}

#[test]
fn sequence_settings_are_refused_with_the_reason_when_they_cannot_hold_the_clips() {
    let mut v = base();
    v["fps"] = json!(50);
    for (i, start) in [(0, 0.0), (2, 0.02)] {
        v["clips"][i]["start"] = json!(start);
        v["clips"][i]["duration"] = json!(0.02);
    }
    v["clips"].as_array_mut().unwrap().retain(|c| c["type"] == "video");
    let p = open(&v);
    let refused = |s: SequenceSettings| set_sequence(&p, &s, at(0.0), &mut Vec::new()).unwrap_err();
    let now = SequenceSettings::of(&p);
    let e = refused(settings(&p, FrameRate::whole(24).unwrap()));
    assert!(e.message.contains("too short for 24 fps") && e.message.contains("V1"), "{}", e.message);
    for (w, h) in [(0, 1080), (1920, 9000), (1921, 1080)] {
        assert_eq!(refused(SequenceSettings { width: w, height: h, ..now.clone() }).code, Code::InvalidSettings);
    }
    assert_eq!(refused(settings(&p, FrameRate::whole(120).unwrap())).code, Code::UnsupportedRate);
    assert_eq!(refused(SequenceSettings { drop_frame: true, ..now.clone() }).code, Code::InvalidTimecodeSetting);
    assert_eq!(refused(SequenceSettings { start_timecode: -1, ..now.clone() }).code, Code::InvalidStartTimecode);
    assert!(set_sequence(&p, &now, at(0.0), &mut Vec::new()).unwrap().is_none(), "the same settings change nothing");
    // A size alone moves nothing; a clip on a locked track that has to move refuses.
    let tall = set_sequence(&p, &SequenceSettings { width: 1080, height: 1920, ..now }, at(0.0), &mut Vec::new());
    assert_eq!(tall.unwrap().unwrap().clips, p.clips);
    let mut v = base();
    v["clips"][4]["start"] = json!(1.04);
    v["trackState"] = json!({"video:2": {"locked": true}});
    let p = open(&v);
    let e = set_sequence(&p, &settings(&p, FrameRate::whole(24).unwrap()), at(0.0), &mut Vec::new()).unwrap_err();
    assert_eq!(e.code, Code::TrackLocked);
}

#[test]
fn a_freeze_holds_the_frame_under_the_playhead_and_leaves_the_sound_playing() {
    let p = open(&base());
    let mut held = None;
    let next = freeze_from(&p, "v2", at(3.0).time, at(3.0), &mut Ids::counter("new-"), &mut held).unwrap().unwrap();
    reopens(&next);
    let c = next.clip(&held.unwrap()).unwrap();
    assert_eq!(place(c), (1, 3.0, 2.0, 21.0));
    assert_eq!(source_delta(c, Time::ZERO, c.duration), Time::ZERO, "one frame for all of it");
    assert_eq!(place(next.clip("v2").unwrap()), (1, 2.0, 1.0, 20.0));
    assert_eq!(next.clip("a2"), p.clip("a2"));
    // On the first frame the whole clip is held; removing the ramp plays it again.
    let mut held = None;
    let whole = freeze_from(&p, "v2", at(2.0).time, at(2.0), &mut Ids::counter("new-"), &mut held).unwrap().unwrap();
    assert_eq!(held.unwrap().as_str(), "v2");
    let plays = splice_model::edit::ramp::set_speed_ramp(&whole, "v2", None, false, at(0.0)).unwrap().unwrap();
    assert_eq!(plays.clip("v2").unwrap().speed(), 1.0);
    // Beside the clip, on a title or a sound clip: refused.
    for (id, t) in [("v2", 1.0), ("t", 1.5), ("a2", 3.0)] {
        assert!(freeze_from(&p, id, at(t).time, at(t), &mut Ids::counter("new-"), &mut None).is_err(), "{id}");
    }
}

#[test]
fn a_frozen_reversed_clip_plays_on_from_its_frame_when_the_freeze_is_removed() {
    let mut v = base();
    v["clips"][2]["reverse"] = json!(true);
    let p = open(&v);
    let mut held = None;
    let next = freeze_from(&p, "v2", at(3.0).time, at(3.0), &mut Ids::counter("new-"), &mut held).unwrap().unwrap();
    let held = held.unwrap();
    let plays = set_speed_ramp(&next, &held, None, false, at(0.0)).unwrap().unwrap();
    reopens(&plays);
    let (frozen, c) = (next.clip(&held).unwrap(), plays.clip(&held).unwrap());
    assert_eq!(source_at(c, Time::ZERO), source_at(frozen, Time::ZERO));
}

#[test]
fn an_inserted_freeze_of_a_clip_with_its_own_sound_is_silent() {
    let p = open(&json!({"name": "P", "width": 1920, "height": 1080, "fps": 25,
        "media": [{"id": "m", "name": "I", "src": "/clips/i.mov", "type": "video", "duration": 60, "audioChannels": 2}],
        "clips": [{"id": "v", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 4, "in": 1}]}));
    assert_ne!(p.clip("v").unwrap().embedded_audio, Some(false), "it plays its own sound");
    let mut held = None;
    let mut new = Ids::counter("new-");
    let next = insert_freeze(&p, "v", at(1.0).time, at(2.0).time, at(0.0), &mut new, &mut held).unwrap().unwrap();
    let held = held.unwrap();
    for c in &next.clips {
        assert_eq!(c.embedded_audio == Some(false), c.id == held, "{} at {}", c.id, secs(c.start));
    }
    assert_eq!(next.clips.len(), 3);
}

#[test]
fn an_inserted_freeze_makes_room_on_every_track_and_keeps_the_look_of_its_frame() {
    let p = graded();
    let two = Time::from_secs(2);
    let mut held = None;
    let mut new = Ids::counter("new-");
    let next = insert_freeze(&p, "v1", at(0.52).time, two, at(0.0), &mut new, &mut held).unwrap().unwrap();
    reopens(&next);
    let c = next.clip(&held.unwrap()).unwrap();
    assert_eq!(place(c), (1, 0.52, 2.0, 1.52));
    assert!(c.link_group.is_none() && ramp_points(c).is_some());
    let keys = &c.keyframes.as_ref().unwrap()["opacity"];
    let points: Vec<_> = keys.iter().map(splice_model::edit::curves::Point::of).collect();
    for t in [0.0, 1.0, 1.96] {
        assert!((curve_value(&points, t, 100.0) - 31.2).abs() < 1e-6, "opacity as at 0.52 s");
    }
    assert_eq!(place(next.clip("v2").unwrap()), (1, 4.0, 3.0, 20.0));
    assert_eq!(place(next.clip("a2").unwrap()), (-1, 4.0, 3.0, 20.0));
    assert_eq!(secs(next.clip("t").unwrap().start), 3.0);
}

/// A frozen frame shows every animated property as it was at that moment: the grade controls
/// between two keys, before the first key and after the last, and the picture's other keys.
#[test]
fn an_inserted_freeze_holds_every_keyed_value_as_it_was_at_that_frame() {
    let t = |s: f64, v: f64| json!({"time": s, "value": v});
    let mut v = base();
    v["clips"] = json!([v["clips"][0].clone()]);
    v["clips"][0]["duration"] = json!(4);
    v["clips"][0].as_object_mut().unwrap().remove("linkGroup");
    v["clips"][0].as_object_mut().unwrap().remove("embeddedAudio");
    v["clips"][0]["color"] = json!({"brightness": 100, "contrast": 100, "saturation": 100});
    v["clips"][0]["keyframes"] = json!({
        "brightness": [t(0.0, 100.0), t(4.0, 200.0)],
        "contrast": [t(3.0, 180.0)],
        "saturation": [t(0.0, 20.0), t(1.0, 60.0)],
        "exposure": [t(1.0, -1.0), t(3.0, 1.0), t(3.5, 2.0)],
        "temperature": [{"time": 0, "value": 10, "interp": "hold"}, t(3.0, 50.0)],
        "opacity": [t(0.0, 100.0), t(4.0, 0.0)],
        "x": [t(3.0, 25.0)],
        "scale": [t(0.0, 100.0), t(1.0, 150.0), t(4.0, 50.0)],
        "rotation": [t(0.0, 0.0), t(4.0, 90.0)]
    });
    let p = open(&v);
    let before = &p.clip("v1").unwrap().keyframes.clone().unwrap();
    let local = Time::from_secs(2);
    let mut held = None;
    let next = insert_freeze(&p, "v1", local, Time::from_secs(1), at(0.0), &mut Ids::counter("f"), &mut held)
        .unwrap()
        .unwrap();
    let frozen = next.clip(&held.unwrap()).unwrap().keyframes.clone().unwrap();
    let points = |keys: &[splice_model::schema::Keyframe]| -> Vec<_> {
        keys.iter().map(splice_model::edit::curves::Point::of).collect()
    };
    for (name, keys) in before {
        if name == "volume" || name == "speed" {
            continue;
        }
        let wanted = curve_value(&points(keys), 2.0, f64::NAN);
        let list = frozen.get(name).unwrap_or_else(|| panic!("{name}: no keys on the frozen clip"));
        for t in [0.0, 0.5, 1.0] {
            let got = curve_value(&points(list), t, f64::NAN);
            assert!((got - wanted).abs() < 1e-9, "{name} at {t} s: {got} but the frame shows {wanted}");
        }
    }
}

#[test]
fn a_replaced_clip_keeps_its_place_and_look_and_plays_the_new_source_from_its_in() {
    let mut v = base();
    v["media"][1]["audioChannels"] = json!(2);
    v["media"][1]["sourceMarks"] = json!({"in": 4, "out": 5});
    v["clips"][2]["color"] = json!({"brightness": 100, "contrast": 130, "saturation": 80});
    v["clips"][2]["effects"] = json!({"crop": {"left": 10}, "stabilize": {"smoothing": 10}});
    v["clips"][2]["title"] = json!("Old name");
    v["clips"][2]["markers"] = json!([{"id": "k", "name": "In the old shot", "time": 21}]);
    let p = open(&v);
    let mut silent = false;
    let next = replace_clip(&p, "v2", &MediaId::from("b"), at(0.0), &mut silent).unwrap().unwrap();
    reopens(&next);
    for id in ["v2", "a2"] {
        let (new, old) = (next.clip(id).unwrap(), p.clip(id).unwrap());
        assert_eq!(new.media_id.as_deref(), Some("b"));
        assert_eq!(place(new), (old.track.signed(), 2.0, 3.0, 4.0), "{id}");
        assert_eq!((&new.color, &new.link_group), (&old.color, &old.link_group));
    }
    let v2 = next.clip("v2").unwrap();
    assert!(v2.effects.as_ref().unwrap().crop.is_some());
    assert!(v2.effects.as_ref().unwrap().stabilize.is_none() && v2.title.as_deref() == Some(""));
    assert!(v2.markers.is_none(), "they name frames of the old source");
    assert!(!silent);
    // Too little source from the In: refused, saying how much there is.
    v["media"][1]["sourceMarks"] = json!({"in": 8});
    let p = open(&v);
    let e = replace_clip(&p, "v2", &MediaId::from("b"), at(0.0), &mut silent).unwrap_err();
    assert!(e.message.contains("needs 3.00 s and there are 2.00 s"), "{}", e.message);
    // At 200 % it plays twice its length: six of the ten seconds.
    for i in [2, 3] {
        v["clips"][i]["speed"] = json!(2);
    }
    v["media"][1]["sourceMarks"] = json!({"in": 4});
    let next = replace_clip(&open(&v), "v2", &MediaId::from("b"), at(0.0), &mut silent).unwrap().unwrap();
    assert_eq!(place(next.clip("v2").unwrap()), (1, 2.0, 3.0, 4.0));
    v["media"][1]["sourceMarks"] = json!({"in": 5});
    let e = replace_clip(&open(&v), "v2", &MediaId::from("b"), at(0.0), &mut silent).unwrap_err();
    assert!(e.message.contains("needs 6.00 s and there are 5.00 s"), "{}", e.message);
    // A silent source: the old sound stays, unlinked. Sound for a picture: refused.
    let p = open(&base());
    let next = replace_clip(&p, "v2", &MediaId::from("b"), at(0.0), &mut silent).unwrap().unwrap();
    assert!(silent);
    assert_eq!(next.clip("a2").unwrap().media_id.as_deref(), Some("m"));
    assert!(next.clip("a2").unwrap().link_group.is_none() && next.clip("v2").unwrap().link_group.is_none());
    assert!(replace_clip(&p, "v2", &MediaId::from("w"), at(0.0), &mut silent).is_err());
    assert!(replace_clip(&p, "t", &MediaId::from("b"), at(0.0), &mut silent).is_err());
    assert!(replace_clip(&p, "a2", &MediaId::from("w"), at(0.0), &mut silent).unwrap().is_some());
}

#[test]
fn a_cut_is_a_copy_and_a_delete() {
    let p = open(&base());
    let set = copy_clips(&p, &ids(&["v2"]), true).unwrap();
    let cut: Vec<ClipId> = set.clips.iter().map(|c| c.id.clone()).collect();
    let next = delete_clips(&p, &cut, false, at(0.0), &mut Ids::counter("new-")).unwrap().unwrap();
    assert_eq!(next.clips.len(), 3);
    let (next, _) = paste(&next, &set, PasteMode::Overwrite, 2.0).unwrap();
    assert_eq!(next.clips.len(), 5);
}

#[test]
fn removing_a_pictures_transition_leaves_a_sound_that_starts_elsewhere_alone() {
    // The linked sound comes in with the picture, 10 frames before it (J) or after it (L): only
    // with the picture does the choice made for it go with the picture's transition.
    for (by, goes) in [(0.0, true), (-0.4, false), (0.4, false)] {
        for told in ["crossfade", "dip", "cut"] {
            let mut p = base();
            let clips = p["clips"].as_array_mut().unwrap();
            for (n, key, by) in [(1, "duration", by), (3, "start", by), (3, "in", by), (3, "duration", -by)] {
                clips[n][key] = json!(clips[n][key].as_f64().unwrap() + by);
            }
            clips[3]["audioTransition"] = json!(told);
            for (key, value) in [("transition", json!("dissolve")), ("transitionDuration", json!(0.4))] {
                clips[2][key] = value;
            }
            let none = ops::ClipPatch { transition: Some(Transition::None), ..Default::default() };
            let next = ops::update_clip(&open(&p), "v2", &none, at(0.0)).unwrap().expect("changes");
            let left = next.clip("a2").unwrap().audio_transition.clone();
            let left = left.filter(|t| *t != AudioTransition::Auto);
            assert_eq!(left.is_none(), goes, "{by} {told}: {left:?}");
        }
    }
}

#[test]
fn a_choice_for_a_sound_is_for_one_transition_only() {
    // The second shot is dissolved in, and its sound was told how to come in.
    for told in ["cut", "crossfade", "dip"] {
        let mut v = base();
        for (key, value) in [("transition", json!("dissolve")), ("transitionDuration", json!(0.4))] {
            v["clips"][2][key] = value;
        }
        v["clips"][3]["audioTransition"] = json!(told);
        let p = open(&v);
        let choice = |p: &ValidProject, track: i32, start: f64| {
            let c = p.clips.iter().find(|c| c.track.signed() == track && secs(c.start) == start);
            c.unwrap_or_else(|| panic!("a clip on {track} at {start}")).audio_transition.clone()
        };
        let was = choice(&p, -1, 2.0);
        assert!(was.is_some());
        // Cut in two, by the razor or by what is pasted into it: the new piece has none.
        let next = ops::split(&p, Ctx { selected: Some("v2"), ..at(3.0) }, &mut Ids::counter("new-")).unwrap().unwrap();
        assert_eq!((choice(&next, -1, 2.0), choice(&next, -1, 3.0)), (was.clone(), None), "{told}: split");
        let (all, first) = (copy_clips(&p, &ids(&["v1", "v2"]), true), copy_clips(&p, &ids(&["v1"]), true));
        let (next, _) = paste(&p, first.as_ref().unwrap(), PasteMode::Insert, 4.0).unwrap();
        assert_eq!((choice(&next, -1, 2.0), choice(&next, -1, 6.0)), (was.clone(), None), "{told}: inserted into");
        // Its start pasted over, the transition goes, and the choice.
        let (next, _) = paste(&p, first.as_ref().unwrap(), PasteMode::Overwrite, 0.4).unwrap();
        assert_eq!(next.clip("v2").unwrap().transition_kind(), Transition::None);
        assert_eq!(choice(&next, -1, 2.4), None, "{told}: pasted over");
        // So it does where only the shot before is replaced, by one with no frames to spare.
        let mut other = copy_clips(&p, &ids(&["v1"]), true).unwrap();
        for c in &mut other.clips {
            std::sync::Arc::make_mut(c).source_in = Time::from_secs(58);
        }
        let (next, _) = paste(&p, &other, PasteMode::Overwrite, 0.0).unwrap();
        assert_eq!(next.clip("v2").unwrap().transition_kind(), Transition::None);
        assert_eq!(choice(&next, -1, 2.0), None, "{told}: the shot before it replaced");
        // Copied with both shots it stays; without the first there is no transition.
        let (next, _) = paste(&p, &all.unwrap(), PasteMode::Overwrite, 10.0).unwrap();
        assert_eq!(choice(&next, -1, 12.0), was, "{told}: copied");
        let (next, _) = paste(&p, &copy_clips(&p, &ids(&["v2"]), true).unwrap(), PasteMode::Overwrite, 10.0).unwrap();
        assert_eq!(choice(&next, -1, 10.0), None, "{told}: copied alone");
    }
}

#[test]
fn a_sound_told_to_cut_stays_so_while_its_picture_has_the_transition() {
    let mut v = base();
    for n in [2, 3] {
        for (key, value) in [("transition", json!("dissolve")), ("transitionDuration", json!(0.4))] {
            v["clips"][n][key] = value;
        }
    }
    v["clips"][3]["audioTransition"] = json!("cut");
    let p = open(&v);
    let cut = Some(AudioTransition::Cut);
    // Another sound pasted before it takes its own crossfade: it does not cross with the picture.
    let mut other = copy_clips(&p, &ids(&["a1"]), false).unwrap();
    std::sync::Arc::make_mut(&mut other.clips[0]).source_in = Time::from_secs(58);
    let (next, _) = paste(&p, &other, PasteMode::Overwrite, 0.0).unwrap();
    let a2 = next.clip("a2").unwrap();
    assert_eq!((a2.transition_kind(), &a2.audio_transition), (Transition::None, &cut));
    // The same for a copy without it, and with neither shot before it.
    for (copied, stays) in [(&["v1", "v2", "a2"][..], true), (&["v2", "a2"], false)] {
        let set = copy_clips(&p, &ids(copied), false).unwrap();
        let a2 = set.clips.iter().find(|c| c.id.as_str() == "a2").unwrap();
        assert_eq!(a2.audio_transition == cut, stays, "{copied:?}");
    }
    // Another kind or length of transition is the same one still.
    let other = ops::ClipPatch {
        transition: Some(Transition::Wipe),
        transition_duration: Some(Time::from_secs_f64(0.8).unwrap()),
        ..Default::default()
    };
    let next = ops::update_clip(&p, "v2", &other, at(0.0)).unwrap().unwrap();
    assert_eq!(next.clip("a2").unwrap().audio_transition, cut);
}

/// `base` with a dissolve into the second shot, its sound told `told`, changed by `more`.
fn told(told: &str, more: impl Fn(&mut Vec<Value>)) -> ValidProject {
    let mut v = base();
    let clips = v["clips"].as_array_mut().unwrap();
    dissolve(&mut clips[2]);
    clips[3]["audioTransition"] = json!(told);
    more(clips);
    open(&v)
}

fn dissolve(c: &mut Value) {
    c["transition"] = json!("dissolve");
    c["transitionDuration"] = json!(0.4);
}

/// A copy of clip `n` of `clips` as `id` on `track`.
fn beside(clips: &mut Vec<Value>, n: usize, id: &str, track: i64) -> usize {
    let mut c = clips[n].clone();
    c["id"] = json!(id);
    c["track"] = json!(track);
    clips.push(c);
    clips.len() - 1
}

fn choice(p: &ValidProject, id: &str) -> Option<AudioTransition> {
    p.clip(id).unwrap_or_else(|| panic!("{id}")).audio_transition.clone()
}

fn undissolve(p: &ValidProject, id: &str) -> ValidProject {
    let none = ops::ClipPatch { transition: Some(Transition::None), ..Default::default() };
    ops::update_clip(p, id, &none, at(0.0)).unwrap().expect("changes")
}

#[test]
fn a_choice_goes_with_the_last_transition_it_can_be_for() {
    // What the shot before is pasted over with, with no frames to spare for a dissolve.
    let over = |p: &ValidProject, what: &[&str], linking: bool| {
        let mut set = copy_clips(p, &ids(what), linking).unwrap();
        for c in &mut set.clips {
            std::sync::Arc::make_mut(c).source_in = Time::from_secs(58);
        }
        paste(p, &set, PasteMode::Overwrite, 0.0).unwrap().0
    };
    for to in ["cut", "crossfade", "dip"] {
        // Two linked pictures: it is for the one that still dissolves.
        let p = told(to, |clips| {
            beside(clips, 0, "u1", 3);
            beside(clips, 2, "u2", 3);
        });
        let was = choice(&p, "a2");
        assert!(was.is_some());
        for (first, then) in [("v2", "u2"), ("u2", "v2")] {
            let one = undissolve(&p, first);
            assert_eq!(choice(&one, "a2"), was, "{to}: {then} dissolves still");
            assert_eq!(choice(&undissolve(&one, then), "a2"), None, "{to}: none does");
        }
        let next = over(&p, &["v1"], false);
        assert_eq!(next.clip("v2").unwrap().transition_kind(), Transition::None);
        assert_eq!(choice(&next, "a2"), was, "{to}: pasted over one of them");
        let set = copy_clips(&p, &ids(&["u1", "v2", "u2", "a1", "a2"]), false).unwrap();
        let copy = |set: &ClipSet, id: &str| set.clips.iter().find(|c| c.id.as_str() == id).unwrap().clone();
        assert_eq!(copy(&set, "v2").transition_kind(), Transition::None);
        assert_eq!(copy(&set, "a2").audio_transition, was, "{to}: copied with one of them");

        // Its own dissolve, copied with the sound before it but not the picture before.
        let p = told(to, |clips| dissolve(&mut clips[3]));
        let set = copy_clips(&p, &ids(&["v2", "a1", "a2"]), false).unwrap();
        let a2 = copy(&set, "a2");
        assert_eq!((a2.transition_kind(), a2.audio_transition.clone()), (Transition::Dissolve, was.clone()), "{to}");
        // And the other way round: the picture's is left.
        let set = copy_clips(&p, &ids(&["v1", "v2", "a2"]), false).unwrap();
        let a2 = copy(&set, "a2");
        assert_eq!((a2.transition_kind(), a2.audio_transition.clone()), (Transition::None, was.clone()), "{to}");

        // A linked camera clip that keeps its dissolve while the picture below loses its own.
        let p = told(to, |clips| {
            for (n, id) in [(0, "u1"), (2, "u2")] {
                let n = beside(clips, n, id, 3);
                clips[n]["embeddedAudio"] = json!(true);
            }
            clips.last_mut().unwrap()["audioTransition"] = json!(to);
        });
        let set = copy_clips(&p, &ids(&["u1", "v2", "u2"]), false).unwrap();
        let u2 = copy(&set, "u2");
        assert_eq!((u2.transition_kind(), u2.audio_transition.clone()), (Transition::Dissolve, was.clone()), "{to}");

        // On a track the paste is not on, unless that is locked.
        let p = told(to, |clips| {
            beside(clips, 3, "b2", -2);
        });
        let next = over(&p, &["v1"], true);
        assert_eq!((choice(&next, "a2"), choice(&next, "b2")), (None, None), "{to}: a second sound");
        assert_eq!(choice(&over(&p, &["v1"], false), "a2"), None, "{to}: the picture alone pasted over");
        let mut v = splice_model::migrate::export_reference(&p);
        v["trackState"]["audio:-2"] = json!({"locked": true});
        let next = over(&open(&v), &["v1"], true);
        assert_eq!((choice(&next, "a2"), choice(&next, "b2")), (None, was.clone()), "{to}: locked");

        // What another linked sound loses is not for this one.
        let p = told(to, |clips| {
            clips[2]["transition"] = json!("none");
            dissolve(&mut clips[3]);
            let b2 = beside(clips, 3, "b2", -2);
            clips[b2]["transition"] = json!("none");
        });
        let next = over(&p, &["a1"], false);
        assert_eq!((choice(&next, "a2"), choice(&next, "b2")), (None, was.clone()), "{to}: another sound's");

        // Nor is what another linked sound still has; and the picture's counts, whatever else goes
        // with it in the same edit.
        let p = told(to, |clips| {
            let b2 = beside(clips, 3, "b2", -2);
            dissolve(&mut clips[b2]);
        });
        let next = over(&p, &["v1"], false);
        assert_eq!(
            (choice(&next, "a2"), choice(&next, "b2")),
            (None, was.clone()),
            "{to}: another sound still dissolves"
        );
        assert_eq!(next.clip("b2").unwrap().transition_kind(), Transition::Dissolve);
        let p = told(to, |clips| {
            dissolve(&mut clips[3]);
            let b2 = beside(clips, 3, "b2", -2);
            clips[b2]["transition"] = json!("none");
        });
        let next = over(&p, &["v1"], true);
        assert_eq!((choice(&next, "a2"), choice(&next, "b2")), (None, None), "{to}: the picture's and a sound's");

        // A camera clip without a transition has none to lose: the linked sound's is its own.
        let p = told(to, |clips| {
            clips[2]["transition"] = json!("none");
            clips[2]["embeddedAudio"] = json!(true);
            clips[2]["audioTransition"] = json!("crossfade");
        });
        let set = copy_clips(&p, &ids(&["v2", "a1", "a2"]), false).unwrap();
        assert_eq!(
            (copy(&set, "v2").audio_transition.clone(), copy(&set, "a2").audio_transition.clone()),
            (None, was),
            "{to}"
        );
    }
}

#[test]
fn a_sound_that_starts_elsewhere_keeps_its_choice_in_a_paste_and_a_copy() {
    for to in ["cut", "crossfade", "dip"] {
        // The sound starts 10 frames before its picture (J) or after it (L).
        for by in [-0.4, 0.4] {
            let p = told(to, |clips| {
                for (n, key, by) in [(1, "duration", by), (3, "start", by), (3, "in", by), (3, "duration", -by)] {
                    clips[n][key] = json!(clips[n][key].as_f64().unwrap() + by);
                }
            });
            let was = choice(&p, "a2");
            assert!(was.is_some());
            let mut over = copy_clips(&p, &ids(&["v1"]), false).unwrap();
            std::sync::Arc::make_mut(&mut over.clips[0]).source_in = Time::from_secs(58);
            let (next, _) = paste(&p, &over, PasteMode::Overwrite, 0.0).unwrap();
            assert_eq!(next.clip("v2").unwrap().transition_kind(), Transition::None);
            assert_eq!(choice(&next, "a2"), was, "{to} {by}: pasted over");
            // With the sound before it and not the picture before.
            let set = copy_clips(&p, &ids(&["v2", "a1", "a2"]), false).unwrap();
            let of = |id: &str| set.clips.iter().find(|c| c.id.as_str() == id).unwrap();
            assert_eq!(of("v2").transition_kind(), Transition::None);
            assert_eq!(of("a2").audio_transition, was, "{to} {by}: copied");
        }
    }
}
