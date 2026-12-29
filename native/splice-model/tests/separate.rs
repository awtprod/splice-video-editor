//! Separated sound in the project: what is taken and refused, what both forms of a project file keep, what
//! edits do with it, and what an exchange report says of it.

use serde_json::{Value, json};
use splice_model::edit::Ids;
use splice_model::edit::attributes::{Attributes, paste_attributes};
use splice_model::edit::clipboard::copy_clips;
use splice_model::edit::ops::{Ctx, split_clip_at, toggle_link};
use splice_model::edit::project_ops::{ClipSound, set_clip_sound};
use splice_model::edit::session::Editor;
use splice_model::migrate::{export_reference, open_any, open_native, save_native};
use splice_model::separate::{Separate, SeparateInto, not_carried};
use splice_model::{Time, ValidProject};

const CTX: Ctx = Ctx { time: Time::ZERO, selected: None, linking: false, block: None };

/// `a` has a picture and sound of its own, `s` is sound.
fn open(separate: Value) -> Result<ValidProject, String> {
    let mut file = json!({"name": "t", "width": 1280, "height": 720, "fps": 25,
    "media": [{"id": "m", "name": "m.mp4", "path": "/m.mp4", "src": "/m.mp4", "type": "video", "duration": 20, "audioChannels": 2}],
    "clips": [
        {"id": "a", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 4, "in": 0, "separate": separate},
        {"id": "s", "mediaId": "m", "type": "audio", "track": -1, "start": 4, "duration": 8, "in": 0}]});
    if separate.is_null() {
        file["clips"][0].as_object_mut().unwrap().remove("separate");
    }
    let p = open_any(&file.to_string()).map_err(|e| e.message)?.project;
    ValidProject::check(p).map_err(|e| e.message)
}

fn all() -> Value {
    json!({"into": "music", "voice": -60.0, "drums": 3.5, "bass": -12.0, "rest": 0.0, "more": "x"})
}

fn of(p: &ValidProject, id: &str) -> Option<Separate> {
    p.clip(id).unwrap().separate.clone()
}

#[test]
fn both_forms_of_a_project_file_keep_all_of_it() {
    let p = open(all()).unwrap();
    let s = of(&p, "a").unwrap();
    let gains: Vec<f32> = s.gains().collect();
    assert!(s.into == SeparateInto::Music && s.is_heard() && gains[0] == 0.0 && gains[3] == 1.0);
    assert!((gains[1] - 1.4962).abs() < 1e-3 && (gains[2] - 0.2512).abs() < 1e-3, "{gains:?}");
    assert_eq!(of(&ValidProject::check(open_native(&save_native(&p)).unwrap()).unwrap(), "a").as_ref(), Some(&s));
    let reference = export_reference(&p);
    assert_eq!(reference["clips"][0]["separate"], all());
    assert_eq!(open_any(&reference.to_string()).unwrap().project.clip("a").unwrap().separate.as_ref(), Some(&s));
    let plain = open(json!(null)).unwrap();
    assert!(!save_native(&plain).contains("separate") && !export_reference(&plain).to_string().contains("separate"));
}

#[test]
fn damaged_values_are_refused_with_what_is_allowed() {
    for (bad, says) in [
        (json!([]), "Invalid sound separation: not an object"),
        (json!({}), "use voice or music"),
        (json!({"into": "drums"}), "use voice or music"),
        (json!({"into": "voice", "rest": -61}), "rest: use a number from -60 to 12 dB"),
        (json!({"into": "music", "bass": 12.5}), "bass: use a number from -60 to 12 dB"),
        (json!({"into": "voice", "voice": "loud"}), "voice: use a number from -60 to 12 dB"),
        (json!({"into": "voice", "drums": 0}), "drums: only when it is separated into music"),
    ] {
        let e = open(bad.clone()).expect_err(&bad.to_string());
        assert!(e.contains(says), "{bad}: {e}");
    }
    for fine in [json!(null), json!({"into": "voice"}), json!({"into": "voice", "rest": -60}), all()] {
        assert!(open(fine.clone()).is_ok(), "{fine}");
    }
}

#[test]
fn it_is_one_step_and_edits_carry_it() {
    let mut e = Editor::new(open(json!(null)).unwrap());
    let mut voice = Separate::new(SeparateInto::Voice);
    voice.set_level("rest", -60.0);
    voice.set_level("drums", 5.0);
    assert_eq!((voice.drums, voice.level("rest"), voice.is_heard()), (None, -60.0, true));
    let set = |s: Option<Separate>| ClipSound { separate: Some(s), ..Default::default() };
    e.apply(|p, c, _| set_clip_sound(p, "a", &set(Some(voice.clone())), c)).unwrap();
    assert_eq!((of(e.project(), "a"), e.undo_depth()), (Some(voice.clone()), 1));
    let p = e.project().clone();
    e.undo();
    assert_eq!(of(e.project(), "a"), None);
    // One that is out of bounds is refused by the project's own check.
    let loud = Separate { rest: Some(20.0), ..voice.clone() };
    let e = set_clip_sound(&p, "a", &set(Some(loud)), CTX).expect_err("too loud");
    assert!(e.message.contains("rest: use a number from -60 to 12 dB"), "{}", e.message);

    let mut left = p.clip("a").unwrap().as_ref().clone();
    let right = split_clip_at(&p, &mut left, Time::from_secs(2), &p, &mut Ids::default()).unwrap().unwrap();
    assert!(left.separate.as_ref() == Some(&voice) && right.separate == left.separate, "both parts of a cut");
    // Its sound as a clip of its own takes it along, and the picture keeps none.
    let (apart, _) = toggle_link(&p, &["a".into()], CTX, &mut Ids::default()).unwrap().unwrap();
    let sound = apart.clips.iter().find(|c| c.id != "a" && c.id != "s").expect("a sound clip");
    assert!(sound.separate.as_ref() == Some(&voice) && of(&apart, "a").is_none());
    // Pasted with the sound, not with the effects.
    let paste = |what: Attributes| {
        let set = copy_clips(&p, &["a".into()], false).unwrap();
        paste_attributes(&p, &set, &["s".into()], what, CTX).unwrap()
    };
    let effects = paste(Attributes { effects: true, ..Default::default() });
    assert!(effects.is_none_or(|p| of(&p, "s").is_none()));
    assert_eq!(of(&paste(Attributes { sound: true, ..Default::default() }).unwrap(), "s"), Some(voice));
}

/// A nested sequence has no parts of its own, however it is reached: nothing would be heard of the levels.
#[test]
fn it_is_not_pasted_on_a_nested_sequence() {
    let item = |id: &str, more: Value| {
        let mut m = json!({"id": id, "name": id, "src": "", "type": "video", "duration": 8, "audioChannels": 2});
        m.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        m
    };
    let nested = json!({"name": "in", "width": 1280, "height": 720, "fps": 25, "media": [], "clips": []});
    let angles = |of: &str| json!({"multicam": {"angles": [{"mediaId": "m"}, {"mediaId": of}], "audioMode": "fixed", "audioAngle": 1}});
    let clip = |id: &str, start: u32| json!({"id": id, "mediaId": id, "type": "video", "track": 1, "start": start, "duration": 2, "in": 0});
    let mut first = clip("m", 0);
    first["separate"] = all();
    let file = json!({"name": "t", "width": 1280, "height": 720, "fps": 25,
        "media": [item("m", json!({"path": "/m.mp4", "src": "/m.mp4"})), item("nest", json!({"nestedProject": nested})),
            item("sub", json!({"parentMediaId": "nest", "subclipIn": 1, "subclipOut": 5})),
            item("angle", angles("nest")), item("other", angles("m"))],
        "clips": [first, clip("nest", 2), clip("sub", 4), clip("angle", 6), clip("other", 8)]});
    let p = ValidProject::check(open_any(&file.to_string()).unwrap().project).unwrap();
    let ids = ["nest", "sub", "angle", "other"].map(Into::into);
    let set = copy_clips(&p, &["m".into()], false).unwrap();
    let pasted = paste_attributes(&p, &set, &ids, Attributes { sound: true, ..Default::default() }, CTX);
    let pasted = pasted.unwrap().unwrap();
    assert_eq!(ids.map(|id| of(&pasted, &id).is_some()), [false, false, false, true]);
}

#[test]
fn a_report_names_it_when_it_is_heard() {
    let says = |s: Value| not_carried(&json!({ "separate": s })).is_some();
    assert!(says(all()) && says(json!({"into": "voice", "rest": -60})));
    assert!(!says(json!({"into": "voice"})) && !says(json!({"into": "music", "bass": 0})) && !says(json!(null)));
    assert_eq!(not_carried(&json!({})), None);
}
