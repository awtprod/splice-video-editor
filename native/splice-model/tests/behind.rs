//! A title behind a person: the clip, the title above it, and above that a copy of the clip that shows
//! only them.

use serde_json::{Value, json};
use splice_model::edit::Ids;
use splice_model::edit::behind::{Behind, take_mask, title_behind, untitled};
use splice_model::edit::ops::{self, Ctx};
use splice_model::migrate::open_any;
use splice_model::schema::{Clip, Mask};
use splice_model::{ClipId, Time, ValidProject};

const CTX: Ctx = Ctx { time: Time::ZERO, selected: None, linking: true, block: None };

fn project(clips: Value, more: Value) -> ValidProject {
    let mut p = json!({"name": "t", "width": 1920, "height": 1080, "fps": 25, "clips": clips,
        "media": [{"id": "m", "name": "m", "src": "/m.mov", "type": "video", "duration": 20, "audioChannels": 2}]});
    p.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
    ValidProject::check(open_any(&p.to_string()).unwrap().project).unwrap()
}

fn clip(id: &str, track: i64, start: f64) -> Value {
    json!({"id": id, "type": "video", "mediaId": "m", "track": track, "start": start, "duration": 4, "in": 2})
}

fn with(mut a: Value, b: Value) -> Value {
    a.as_object_mut().unwrap().extend(b.as_object().unwrap().clone());
    a
}

/// The mask of the person is an ellipse here.
fn behind(p: &ValidProject, id: &str) -> Result<(ValidProject, Behind), String> {
    let mut ids = Ids::counter("new-");
    let new = serde_json::from_value::<Mask>(json!({"shape": "ellipse"})).unwrap();
    let made = title_behind(p, &ClipId::from(id), "HELLO", |m| m.shape == "ellipse", new, CTX, &mut ids);
    Ok(made.map_err(|e| e.to_string())?.expect("an edit"))
}

fn shapes(c: &Clip) -> Vec<&str> {
    c.effects.iter().flat_map(|e| e.masks.iter().flatten()).map(|m| m.shape.as_str()).collect()
}

#[test]
fn the_title_goes_between_the_clip_and_its_copy() {
    let sound = with(clip("s", -1, 1.0), json!({"type": "audio", "linkGroup": "g"}));
    let p = project(
        json!([with(clip("c", 1, 1.0), json!({"linkGroup": "g", "speed": 2, "opacity": 100})), sound]),
        json!({}),
    );
    let (next, made) = behind(&p, "c").unwrap();
    let [under, title, copy] = [&ClipId::from("c"), &made.title, &made.copy].map(|id| next.clip(id).unwrap().clone());
    assert_eq!([&under, &title, &copy].map(|c| c.track.index()), [1, 2, 3]);
    assert!([&title, &copy].iter().all(|c| (c.start, c.duration) == (under.start, under.duration)));
    assert_eq!(title.title.as_deref(), Some("HELLO"));
    assert_eq!(title.title_style.as_ref().unwrap()["y"], 50, "where a person is, not at the foot of the picture");
    // The copy shows the same, without a second sound, and goes along with the clip and its sound.
    assert_eq!((copy.source_in, copy.speed, copy.opacity), (under.source_in, under.speed, under.opacity));
    assert_eq!((copy.embedded_audio, under.embedded_audio), (Some(false), None));
    let group = &p.clip("s").unwrap().link_group;
    assert!(group.is_some() && [&copy, &under].iter().all(|c| c.link_group == *group));
    assert_eq!(title.link_group, None, "who deletes the title keeps the shot");
    assert!(!made.whole, "nothing was cut out of it before");
    assert_eq!((shapes(&copy), shapes(&under), made.mask), (vec!["ellipse"], vec![], 0));
}

#[test]
fn a_mask_that_is_there_goes_to_the_copy_with_its_keyframes() {
    let key = |v: f64| json!([{"time": 0, "value": v}]);
    let c = with(
        clip("c", 2, 0.0),
        json!({
        "effects": {"masks": [{"shape": "rectangle", "enabled": false}, {"shape": "ellipse"},
            {"shape": "rectangle", "invert": true, "enabled": false}]},
        "keyframes": {"mask.0.x": key(1.0), "mask.1.x": key(2.0), "mask.2.x": key(3.0), "scale": key(50.0)}}),
    );
    let (next, made) = behind(&project(json!([c]), json!({})), "c").unwrap();
    let (under, copy) = (next.clip("c").unwrap(), next.clip(&made.copy).unwrap());
    assert_eq!(
        (shapes(under), shapes(copy), made.mask),
        (vec!["rectangle", "rectangle"], vec!["rectangle", "ellipse", "rectangle"], 1)
    );
    assert!(made.whole, "the clip was cut by it");
    let keys = |c: &Clip| {
        let keys = c.keyframes.clone().unwrap_or_default();
        keys.iter().map(|(n, k)| (n.clone(), k[0].value)).collect::<std::collections::BTreeMap<_, _>>()
    };
    let of = |l: &[(&str, f64)]| l.iter().map(|(n, v)| (n.to_string(), *v)).collect();
    assert_eq!(keys(under), of(&[("mask.0.x", 1.0), ("mask.1.x", 3.0), ("scale", 50.0)]));
    assert_eq!(keys(copy).len(), 4);
    let mut one = (**under).clone();
    assert!(take_mask(&mut one, 5).is_none() && take_mask(&mut one, 1).is_some());
    assert_eq!(keys(&one), of(&[("mask.0.x", 1.0), ("scale", 50.0)]));
}

#[test]
fn a_mask_that_was_switched_off_is_switched_on_for_the_copy() {
    let c = with(clip("c", 1, 0.0), json!({"effects": {"masks": [{"shape": "ellipse", "enabled": false}]}}));
    let (next, made) = behind(&project(json!([c]), json!({})), "c").unwrap();
    let copy = next.clip(&made.copy).unwrap();
    assert_eq!(copy.effects.as_ref().unwrap().masks.as_ref().unwrap()[0].enabled, None);
    assert!(!made.whole, "it cut nothing out");
}

#[test]
fn where_the_copy_would_be_seen_it_is_refused_with_the_reason() {
    let why = |more: Value| behind(&project(json!([with(clip("c", 1, 1.0), more)]), json!({})), "c").unwrap_err();
    let masks = |l: Value| json!({"effects": {"masks": l}});
    // Masks add up: the other one's part would lie over the title as well.
    for l in [json!([{"shape": "rectangle"}, {"shape": "ellipse"}]), json!([{"shape": "rectangle"}])] {
        assert!(why(masks(l)).contains("another mask"));
    }
    assert!(why(json!({"effects": {"bypass": true}})).contains("switched off"));
    // What was cut away is not brought back unasked.
    assert!(why(masks(json!([{"shape": "ellipse", "invert": true}]))).contains("leaves the thing out"));
    assert!(why(masks(json!([{"shape": "ellipse", "invert": true, "enabled": false}]))).contains("leaves the thing"));
    let two = json!([{"shape": "ellipse"}, {"shape": "ellipse", "invert": true}]);
    assert!(why(masks(two)).contains("leaves the thing out"), "the second one of two");
    // The thing would show twice, or through what is to come.
    let key = |name: &str, v: f64| json!({"keyframes": {name: [{"time": 0, "value": v}, {"time": 1, "value": 100}]}});
    assert!(why(json!({"opacity": 50})).contains("not opaque"));
    assert!(why(key("opacity", 0.0)).contains("not opaque"));
    assert!(why(json!({"effects": {"blend": "multiply"}})).contains("blend mode"));
    for part in [json!({"shadow": {"opacity": 60}}), json!({"glow": {"amount": 40}})] {
        assert!(why(json!({"finish": part})).contains("shadow or a glow"));
    }
    assert!(why(key("finish.glow.amount", 0.0)).contains("shadow or a glow"));
    for kind in ["dissolve", "wipe", "fade"] {
        assert!(why(json!({"transition": kind})).contains("transition"));
        let after = with(clip("d", 1, 5.0), json!({"transition": kind}));
        let p = project(json!([clip("c", 1, 1.0), after]), json!({}));
        assert!(behind(&p, "c").unwrap_err().contains("transition"), "{kind} out of it");
    }
    // What says nothing of the kind, does not stand in the way.
    let plain = json!({"opacity": 100, "effects": {"blend": "normal", "masks": [{"shape": "rectangle", "enabled": false}]},
        "finish": {"shadow": {"opacity": 0}, "glow": {"amount": 0}, "vignette": {"amount": 30}}});
    let other = with(clip("d", 2, 5.0), json!({"transition": "dissolve"}));
    let p = project(json!([with(clip("c", 1, 1.0), plain), clip("e", 1, 5.0), other]), json!({}));
    behind(&p, "c").unwrap();
}

#[test]
fn the_copy_goes_with_the_clip_and_the_title_by_itself() {
    let (next, made) = behind(&project(json!([clip("c", 1, 1.0)]), json!({})), "c").unwrap();
    let moved = splice_model::edit::linked_clips(&next, next.clip("c").unwrap(), true);
    let moved: Vec<&ClipId> = moved.iter().map(|c| &c.id).collect();
    assert_eq!(moved, [&made.copy]);
    let is = |m: &Mask| m.shape == "ellipse";
    let gone = |ids: &[&ClipId]| {
        let ids: Vec<ClipId> = ids.iter().map(|id| (*id).clone()).collect();
        ops::delete_clips(&next, &ids, false, CTX, &mut Ids::default()).unwrap().unwrap()
    };
    // Without the title the shot and its copy are there, and the copy is known for one that is left.
    let left = gone(&[&made.title]);
    assert!(left.clip("c").is_some() && left.clip(&made.copy).is_some() && left.clips.len() == 2);
    assert_eq!(untitled(&next, &left, is), std::slice::from_ref(&made.copy));
    assert_eq!((untitled(&next, &next, is), untitled(&left, &left, is)), (vec![], vec![]));
    // The shot takes its copy along.
    let title = gone(&[&"c".into()]);
    assert_eq!((title.clips.len(), untitled(&next, &title, is)), (1, vec![]));
}

#[test]
fn tracks_that_are_taken_locked_or_hidden_are_stepped_over() {
    let clips = json!([clip("c", 1, 1.0), clip("a", 2, 4.5), clip("b", 3, 6.0)]);
    let states = json!({"trackState": {"video:4": {"locked": true}, "video:5": {"hidden": true}}});
    let p = project(clips.clone(), states);
    let (next, made) = behind(&p, "c").unwrap();
    // On 2 another begins before the clip ends; on 3 it comes later.
    let track = |id: &ClipId| next.clip(id).unwrap().track.index();
    assert_eq!((track(&made.title), track(&made.copy)), (3, 6));
    // What cannot be: with a reason, and nothing changed.
    let p = project(clips, json!({"trackState": {"video:1": {"locked": true}}}));
    assert!(behind(&p, "c").unwrap_err().contains("Unlock"));
    assert!(behind(&p, "nobody").unwrap_err().contains("Select the clip"));
    let top = project(json!([clip("c", 63, 0.0)]), json!({}));
    assert!(behind(&top, "c").unwrap_err().contains("no two free video tracks"));
}
