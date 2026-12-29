//! The look of a transition (direction, push and slide, a soft edge, a dip's colour) in the
//! project: what is taken and refused, what a file keeps, and what edits do with it.

use serde_json::{Value, json};
use splice_model::edit::Ids;
use splice_model::edit::clipboard::copy_clips;
use splice_model::edit::ops::{ClipPatch, Ctx, set_transition_timing, split_clip_at, update_clip};
use splice_model::migrate::{export_reference, open_any, open_native, save_native};
use splice_model::schema::{Clip, Transition};
use splice_model::transition::{TransitionStyle, not_carried};
use splice_model::{Time, ValidProject};

const CTX: Ctx = Ctx { time: Time::ZERO, selected: None, linking: false, block: None };

fn open(extra: Value) -> Result<ValidProject, String> {
    let mut b = json!({"id": "b", "mediaId": "m", "type": "video", "track": 1, "start": 4, "duration": 8, "in": 4,
                       "transition": "wipe", "transitionDuration": 1, "transitionBefore": 0.5});
    b.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    let file = json!({"name": "t", "width": 1280, "height": 720, "fps": 25,
    "media": [{"id": "m", "name": "m.mp4", "path": "/m.mp4", "src": "/m.mp4", "type": "video", "duration": 20}],
    "clips": [{"id": "a", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 4, "in": 0}, b]});
    let p = open_any(&file.to_string()).map_err(|e| e.message)?.project;
    ValidProject::check(p).map_err(|e| e.message)
}

fn b(p: &ValidProject) -> &Clip {
    p.clip("b").unwrap()
}

fn style(v: Value) -> TransitionStyle {
    serde_json::from_value(v).unwrap()
}

fn set(p: &ValidProject, kind: Transition, s: Option<Value>) -> Option<ValidProject> {
    let patch = ClipPatch { transition: Some(kind), transition_style: s.map(style), ..Default::default() };
    update_clip(p, "b", &patch, CTX).unwrap()
}

#[test]
fn both_forms_of_a_project_file_keep_a_look_and_a_plain_one_says_nothing() {
    let look = json!({"motion": "push", "direction": "up", "softness": 12.5, "color": "#FF8000", "later": 1});
    let p = open(json!({"transitionStyle": look})).unwrap();
    let s = b(&p).transition_style.clone().unwrap();
    assert_eq!((s.motion(), s.direction(), s.softness, s.color()), ("push", "up", Some(12.5), [255, 128, 0]));
    assert_eq!(**open_native(&save_native(&p)).unwrap().clip("b").unwrap(), *b(&p));
    let reference = export_reference(&p);
    assert_eq!(reference["clips"][1]["transitionStyle"], look);
    // Its type is one the reference application knows.
    assert_eq!(reference["clips"][1]["transition"], "wipe");
    let plain = open(json!({})).unwrap();
    assert!(!save_native(&plain).contains("transitionStyle"));
    assert!(!export_reference(&plain).to_string().contains("transitionStyle"));
}

#[test]
fn what_is_out_of_bounds_is_refused_and_says_what_is_allowed() {
    for (bad, says) in [
        (json!(3), "not an object"),
        (json!({"motion": "spin"}), "wipe, push, slide, iris"),
        (json!({"direction": "sideways"}), "right, left, down, up"),
        (json!({"direction": 1}), "right, left, down, up"),
        (json!({"motion": "iris", "direction": "up"}), "iris is one of out, in"),
        (json!({"motion": "blur", "direction": "up"}), "no direction"),
        (json!({"motion": "iris", "border": 21}), "border: use a number from 0 to 20"),
        (json!({"motion": "zoom", "amount": 101}), "amount: use a number from 0 to 100"),
        (json!({"ease": "bounce"}), "in, out or inOut"),
        (json!({"motion": "luma", "picture": ""}), "a media item"),
        (json!({"softness": 101}), "a number from 0 to 100"),
        (json!({"softness": -0.1}), "a number from 0 to 100"),
        (json!({"softness": "wide"}), "a number from 0 to 100"),
        (json!({"color": "white"}), "#rrggbb"),
        (json!({"color": "#fffffg"}), "#rrggbb"),
        (json!({"color": "#+1+1+1"}), "#rrggbb"),
    ] {
        let e = open(json!({"transitionStyle": bad})).unwrap_err();
        assert!(e.contains(says) && e.contains("transition style"), "{bad}: {e}");
    }
}

#[test]
fn a_look_changes_in_one_edit_and_goes_with_its_transition() {
    let p = open(json!({})).unwrap();
    let push = json!({"motion": "push", "direction": "left"});
    let p = set(&p, Transition::Wipe, Some(push.clone())).expect("the look alone is a change");
    assert_eq!(b(&p).transition_style, Some(style(push.clone())));
    assert!(set(&p, Transition::Wipe, Some(push)).is_none(), "the same again is none");
    // Length and alignment leave it.
    let longer = set_transition_timing(&p, "b", Some(Time::from_secs(2)), None, CTX).unwrap().unwrap();
    assert_eq!(b(&longer).transition_style, b(&p).transition_style);
    // What the type has no use for, and what says nothing, is not stored.
    let white = set(&p, Transition::Fade, Some(json!({"motion": "push", "softness": 3, "color": "#ffffff"}))).unwrap();
    assert_eq!(b(&white).transition_style, Some(style(json!({"color": "#ffffff"}))));
    let soft =
        set(&p, Transition::Wipe, Some(json!({"softness": 3, "color": "#ffffff", "direction": "right"}))).unwrap();
    assert_eq!(b(&soft).transition_style, Some(style(json!({"softness": 3.0}))));
    for (kind, s) in [
        (Transition::Wipe, None),
        (Transition::Wipe, Some(json!({"motion": "wipe", "softness": 0}))),
        (Transition::Fade, Some(json!({"color": "#000000"}))),
        (Transition::Dissolve, Some(json!({"direction": "up"}))),
        (Transition::None, Some(json!({"direction": "up"}))),
    ] {
        assert_eq!(b(&set(&white, kind, s).unwrap()).transition_style, None);
    }
}

/// Each kind keeps what it has a use for, whatever else the panel or the chat sent along.
#[test]
fn a_look_keeps_only_what_its_kind_has() {
    let p = open(json!({})).unwrap();
    let all = |motion: &str, way: &str| {
        json!({"motion": motion, "direction": way, "softness": 4, "border": 2, "color": "#102030", "amount": 80,
            "ease": "in", "picture": "m"})
    };
    let edge = json!({"softness": 4, "border": 2, "color": "#102030", "ease": "in"});
    for (kind, motion, way, keeps) in [
        (Transition::Wipe, "iris", "in", edge.clone()),
        (Transition::Wipe, "clock", "anticlockwise", edge.clone()),
        (Transition::Wipe, "push", "up", json!({"ease": "in"})),
        (Transition::Dissolve, "whip", "up", json!({"amount": 80})),
        (Transition::Dissolve, "leak", "up", json!({"amount": 80, "color": "#102030", "ease": "in"})),
    ] {
        let mut want = keeps;
        want.as_object_mut().unwrap().extend([("motion".into(), motion.into()), ("direction".into(), way.into())]);
        let q = set(&p, kind.clone(), Some(all(motion, way))).unwrap();
        assert_eq!(b(&q).transition_style, Some(style(want)), "{motion}");
        // Of another type nothing of it is left but what that has.
        let other = if kind == Transition::Wipe { Transition::Dissolve } else { Transition::Wipe };
        let left = b(&set(&p, other, Some(all(motion, way))).unwrap()).transition_style.clone().unwrap();
        assert_eq!(left.motion, None, "{motion}");
    }
    let luma = set(&p, Transition::Wipe, Some(json!({"motion": "luma", "picture": "m", "amount": 9}))).unwrap();
    assert_eq!(b(&luma).transition_style, Some(style(json!({"motion": "luma", "picture": "m"}))));
}

/// The picture of a wipe is not taken out of the bins under it.
#[test]
fn the_picture_of_a_wipe_stays() {
    let mut p = open(json!({"transitionStyle": {"motion": "luma", "picture": "g"}})).unwrap().to_project();
    let mut g = p.media[0].as_ref().clone();
    (g.id, g.name) = ("g".into(), "clouds.png".into());
    p.media.push(std::sync::Arc::new(g));
    let p = ValidProject::check(p).unwrap();
    let e = splice_model::edit::project_ops::remove_media(&p, &["g".into()], CTX).unwrap_err();
    assert!(e.message.contains("clouds.png is the picture of the wipe at"), "{}", e.message);
}

#[test]
fn it_goes_with_the_transition_when_a_clip_is_cut_or_copied_alone_but_a_running_dip_keeps_its_colour() {
    let p = open(json!({"transitionStyle": {"direction": "up"}})).unwrap();
    let cut = |p: &ValidProject, at: i64| {
        let mut left = b(p).clone();
        let right = split_clip_at(p, &mut left, Time::from_secs(at), p, &mut Ids::default()).unwrap().unwrap();
        (left.transition_style, right.transition_style)
    };
    assert_eq!(cut(&p, 8), (b(&p).transition_style.clone(), None));
    let copied = copy_clips(&p, &["b".into()], false).unwrap();
    assert_eq!(copied.clips[0].transition_style, None, "its neighbour stayed behind");
    // Cut in the middle of a dip, both parts go on by its clock.
    let dip = open(json!({"transition": "none", "transitionDuration": null, "transitionBefore": null,
        "pictureDip": {"origin": 0, "rate": 1, "duration": 4}, "transitionStyle": {"color": "#ffffff"}}))
    .unwrap();
    let (left, right) = cut(&dip, 6);
    assert!(left.is_some() && left == right && right.unwrap().color() == [255; 3]);
}

#[test]
fn a_report_names_what_other_programs_do_not_get() {
    let says = |kind: &str, s: Value| not_carried(&json!({"transition": kind, "transitionStyle": s}));
    assert_eq!(
        says("wipe", json!({"motion": "push", "direction": "up"})).unwrap(),
        "its push upwards is not carried: it is treated as a plain wipe."
    );
    assert!(says("wipe", json!({"softness": 5})).unwrap().contains("wipe to the right with a soft edge"));
    assert_eq!(
        says("wipe", json!({"motion": "iris", "direction": "in", "softness": 5, "border": 1})).unwrap(),
        "its round iris closing to the middle with a soft edge and a border is not carried: it is treated as a plain wipe."
    );
    assert_eq!(
        says("dissolve", json!({"motion": "whip", "direction": "left"})).unwrap(),
        "its whip pan to the left is not carried: it is treated as a cross dissolve."
    );
    assert_eq!(
        says("dissolve", json!({"ease": "in"})).unwrap(),
        "its dissolve with an ease is not carried: it is treated as a cross dissolve."
    );
    assert!(says("fade", json!({"color": "#FFFFFF"})).unwrap().contains("#ffffff"));
    for (kind, s) in [("wipe", json!({"color": "#ffffff"})), ("fade", json!({})), ("none", json!({"direction": "up"}))]
    {
        assert_eq!(says(kind, s), None);
    }
    assert_eq!(not_carried(&json!({"transition": "wipe"})), None);
    // A field of a later version is kept, and is nothing this one can name.
    for kind in ["wipe", "dissolve", "fade"] {
        assert_eq!(says(kind, json!({"later": 1})), None, "{kind}");
    }
    assert!(says("wipe", json!({"later": 1, "direction": "up"})).unwrap().contains("wipe upwards"));
}
