//! Secondary colour corrections in the project: what is taken and refused, what both forms of a
//! project file keep, and what the edits that move keyframes and grades about do with them.

use serde_json::{Value, json};
use splice_model::edit::Ids;
use splice_model::edit::attributes::{Attributes, paste_attributes};
use splice_model::edit::clipboard::copy_clips;
use splice_model::edit::ops::{Ctx, set_clip_speed, split_clip_at};
use splice_model::migrate::{export_reference, open_any, open_native, save_native};
use splice_model::schema::Clip;
use splice_model::secondary::{self, MAX, Secondary};
use splice_model::{ClipId, Project, Time, ValidProject};

const CTX: Ctx = Ctx { time: Time::ZERO, selected: None, linking: false, block: None };

fn file(color: Value) -> Value {
    json!({"name": "t", "width": 1280, "height": 720, "fps": 25,
    "media": [{"id": "m", "name": "m.mp4", "path": "/m.mp4", "src": "/m.mp4", "type": "video", "duration": 20}],
    "clips": [
        {"id": "a", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 4, "in": 0, "color": color},
        {"id": "b", "mediaId": "m", "type": "video", "track": 1, "start": 4, "duration": 8, "in": 0},
    ]})
}

fn open(color: Value) -> Result<ValidProject, String> {
    let p = open_any(&file(color).to_string()).map_err(|e| e.message)?.project;
    ValidProject::check(p).map_err(|e| e.message)
}

fn skin() -> Value {
    json!({"id": 3, "name": "Skin", "invert": false,
        "qualifier": {"hue": {"low": 350, "high": 40, "soft": 12}, "luma": {"low": 10, "high": 90}, "black": 5, "white": 80},
        "window": {"shape": "ellipse", "x": 40, "feather": 20},
        "correction": {"exposure": 0.5, "hue": -10, "lift": [0, 0.1, 0, 0]},
        "later": {"kept": true}})
}

fn keyed() -> Value {
    json!({"exposure": 0.25, "secondaries": [skin()], "secondaryKeyframes": {
        "secondary.3.exposure": [{"time": 0, "value": 0}, {"time": 4, "value": 2, "interp": "linear"}],
        "secondary.3.window.x": [{"time": 1, "value": 10}, {"time": 3, "value": 90}]}})
}

fn clip(p: &Project) -> Clip {
    p.clips.iter().find(|c| c.id == *"a").unwrap().as_ref().clone()
}

/// A clip with no colour and no keyframes.
fn bare() -> Clip {
    let mut c = clip(&open(json!({"exposure": 1})).unwrap());
    c.color = None;
    c
}

fn keys(p: &Project, id: &str) -> Vec<String> {
    p.clip(id).unwrap().keyframes.iter().flatten().map(|(n, _)| n.clone()).collect()
}

#[test]
fn both_forms_of_a_project_file_keep_all_of_it() {
    let p = open(keyed()).unwrap();
    let a = p.clip("a").unwrap();
    let s = secondary::find(a, 3).unwrap();
    assert_eq!(s.extra["later"], json!({"kept": true}));
    assert_eq!(keys(&p, "a"), ["secondary.3.exposure", "secondary.3.window.x"]);

    let native = open_native(&save_native(&p)).unwrap();
    assert_eq!(native, *p, "the editor's own file");

    // In the reference's form none of its names are where the reference looks for its own.
    let out = export_reference(&p);
    let clip = &out["clips"][0];
    assert!(clip.get("keyframes").is_none(), "{clip}");
    assert_eq!(clip["color"]["secondaryKeyframes"].as_object().unwrap().len(), 2);
    let back = open_any(&out.to_string()).unwrap().project;
    assert_eq!(back, *p, "and back");
}

#[test]
fn a_known_keyframe_stays_where_the_reference_reads_it() {
    let mut f = file(keyed());
    f["clips"][0]["keyframes"] = json!({"scale": [{"time": 0, "value": 100}, {"time": 2, "value": 150}]});
    let p = open_any(&f.to_string()).unwrap().project;
    assert_eq!(keys(&p, "a").len(), 3);
    let out = export_reference(&p);
    assert_eq!(out["clips"][0]["keyframes"].as_object().unwrap().keys().collect::<Vec<_>>(), ["scale"]);
}

#[test]
fn a_project_without_them_says_nothing_of_them() {
    let p = open(json!({"exposure": 0.25})).unwrap();
    for text in [save_native(&p), export_reference(&p).to_string()] {
        assert!(!text.contains("secondar"), "{text}");
    }
}

#[test]
fn damaged_and_unknown_values_are_refused_with_the_reason() {
    let with = |f: &dyn Fn(&mut Value)| {
        let mut c = keyed();
        f(&mut c);
        open(c).err().unwrap_or_default()
    };
    type Change = Box<dyn Fn(&mut Value)>;
    let set = |path: &'static str, v: Value| -> Change {
        Box::new(move |c: &mut Value| {
            let (parent, name) = path.rsplit_once('/').unwrap();
            let at = if parent.is_empty() { c } else { c.pointer_mut(parent).unwrap() };
            match at {
                Value::Array(l) => l[name.parse::<usize>().unwrap()] = v.clone(),
                o => o[name] = v.clone(),
            }
        })
    };
    for (change, says) in [
        (set("/secondaries", json!({"a": 1})), "not a list"),
        (set("/secondaries/0", json!(4)), "not an object"),
        (set("/secondaries/0/id", json!(0)), "id must be 1 to 8"),
        (set("/secondaries/0/id", json!(9)), "id must be 1 to 8"),
        (set("/secondaries/0/id", json!(1.5)), "id must be 1 to 8"),
        (set("/secondaries/0/id", json!("3")), "id must be 1 to 8"),
        (set("/secondaries/0/name", json!("n".repeat(61))), "at most 60 characters"),
        (set("/secondaries/0/enabled", json!("yes")), "enabled must be true or false"),
        (set("/secondaries/0/invert", json!(1)), "invert must be true or false"),
        (set("/secondaries/0/qualifier", json!([])), "qualifier"),
        (set("/secondaries/0/qualifier/hue", json!({"low": 3})), "needs a low and a high"),
        (set("/secondaries/0/qualifier/hue/high", json!(361)), "hue high: use a number from 0 to 360"),
        (set("/secondaries/0/qualifier/hue/soft", json!(181)), "hue softness"),
        (set("/secondaries/0/qualifier/luma/low", json!(95)), "ends before it begins"),
        (set("/secondaries/0/qualifier/saturation", json!({"low": -1, "high": 5})), "saturation low"),
        (set("/secondaries/0/qualifier/black", json!(80)), "below the white clip"),
        (set("/secondaries/0/qualifier/white", json!(101)), "white clip"),
        (set("/secondaries/0/window", json!({"shape": "star"})), "Invalid mask"),
        (set("/secondaries/0/window/x", json!(1e9)), "x"),
        (set("/secondaries/0/correction", json!("strong")), "correction"),
        (set("/secondaries/0/correction/exposure", json!(4.1)), "exposure: use a number from -4 to 4"),
        (set("/secondaries/0/correction/pivot", json!(0)), "pivot"),
        (set("/secondaries/0/correction/hue", json!(181)), "hue"),
        (set("/secondaries/0/correction/lift", json!([0, 0, 0])), "lift"),
        (set("/secondaries/0/correction/gain", json!([0, 0, 0, 5])), "gain"),
        (set("/secondaryKeyframes", json!([])), "its keyframes"),
        (set("/secondaryKeyframes/secondary.9.exposure", json!([{"time": 0, "value": 0}])), "secondary.9.exposure"),
        (set("/secondaryKeyframes/secondary.3.sparkle", json!([{"time": 0, "value": 0}])), "secondary.3.sparkle"),
        (set("/secondaryKeyframes/secondary.3.tint", json!([{"time": 0, "value": 101}])), "secondary.3.tint"),
    ] {
        let said = with(&*change);
        assert!(said.contains(says), "wanted {says:?}, got {said:?}");
    }
    // A keyframe list has at most 100 keys.
    let keys = |n: usize| json!((0..n).map(|i| json!({"time": i as f64 / 25.0, "value": 0})).collect::<Vec<_>>());
    assert_eq!(with(&*set("/secondaryKeyframes/secondary.3.exposure", keys(100))), "");
    let many = with(&*set("/secondaryKeyframes/secondary.3.exposure", keys(101)));
    assert!(many.contains("secondary.3.exposure"), "{many:?}");
    // Two of one id, and one too many.
    let two = open(json!({"secondaries": [skin(), skin()]})).unwrap_err();
    assert!(two.contains("two have the id 3"), "{two}");
    let nine: Vec<Value> = (1..=9).map(|i| json!({"id": i})).collect();
    assert_eq!(open(json!({"secondaries": nine})).unwrap_err(), secondary::full());
    // The editor's own file is held to the same.
    let good = save_native(&open(keyed()).unwrap());
    assert!(good.contains("\"secondary.3.exposure\""));
    let bad = good.replace("secondary.3.exposure", "secondary.3.sparkle");
    assert!(open_native(&bad).and_then(ValidProject::check).is_err(), "an unknown value's keyframes");
}

/// A program that writes every number with a point: `3.0` is the id 3, in both forms.
#[test]
fn an_id_may_be_written_with_a_point() {
    let mut c = keyed();
    c["secondaries"][0]["id"] = json!(3.0);
    let p = open(c).unwrap();
    assert_eq!(*p, *open(keyed()).unwrap());
    assert_eq!(secondary::list(&clip(&p))[0].id, 3);
    let native = save_native(&p);
    assert_eq!(native.matches("\"id\": 3,").count(), 1, "{native}");
    let again = open_native(&native.replace("\"id\": 3,", "\"id\": 3.0,")).unwrap();
    assert_eq!(again, *p);
}

#[test]
fn a_ninth_is_refused_and_ids_are_given_again() {
    let mut c = bare();
    for i in 1..=MAX as u8 {
        assert_eq!(secondary::add(&mut c, Secondary::default()), Ok(i));
    }
    let before = c.clone();
    let message = "A clip has at most 8 secondary corrections. Remove one first.";
    assert_eq!(secondary::add(&mut c, Secondary::default()), Err(message.into()));
    assert_eq!(secondary::duplicate(&mut c, 2), Err(message.into()));
    assert_eq!(c, before);
    secondary::remove(&mut c, 2);
    secondary::move_to(&mut c, 8, 0);
    assert_eq!(secondary::duplicate(&mut c, 8), Ok(2), "the free one, right after the one it copies");
    let order: Vec<u8> = secondary::list(&c).iter().map(|s| s.id).collect();
    assert_eq!(order, [8, 2, 1, 3, 4, 5, 6, 7]);
    for i in 1..=MAX as u8 {
        secondary::remove(&mut c, i);
    }
    assert_eq!(c, bare(), "nothing is left behind");
    // Keyframes of an id nothing has (a damaged file) do not animate the correction that gets it.
    let mut stray = clip(&open(keyed()).unwrap());
    stray.color = None;
    assert!(stray.keyframes.is_some());
    while secondary::add(&mut stray, Secondary::default()).unwrap() != 3 {}
    assert!(stray.keyframes.iter().flatten().all(|(n, _)| !n.starts_with("secondary.3.")), "{:?}", stray.keyframes);
}

#[test]
fn keyframes_go_with_what_they_animate() {
    let p = open(keyed()).unwrap();
    let mut c = clip(&p);
    let new = secondary::duplicate(&mut c, 3).unwrap();
    let count = |c: &Clip, id: u8| {
        c.keyframes.iter().flatten().filter(|(n, _)| secondary::parse_key(n).is_some_and(|k| k.0 == id)).count()
    };
    assert_eq!((count(&c, 3), count(&c, new)), (2, 2));
    // Without its window the copy's window is not animated either; its exposure still is.
    secondary::find_mut(&mut c, new).unwrap().window = None;
    secondary::prune(&mut c);
    assert_eq!((count(&c, 3), count(&c, new)), (2, 1));
    secondary::remove(&mut c, 3);
    assert_eq!((count(&c, 3), count(&c, new)), (0, 1));
}

#[test]
fn a_split_leaves_every_keyframe_at_its_picture() {
    let p = open(keyed()).unwrap();
    let mut c = clip(&p);
    let right = split_clip_at(&p, &mut c, Time::from_secs_f64(2.0).unwrap(), &p, &mut Ids::default()).unwrap().unwrap();
    let right = right.keyframes.unwrap();
    let x = &right["secondary.3.window.x"];
    assert!(x.iter().any(|k| (k.time.as_secs_f64(), k.value) == (1.0, 90.0)), "{x:?}");
    // The value at the cut is what it was there.
    assert!((x[0].value - 50.0).abs() < 1e-6, "{x:?}");
}

#[test]
fn speed_and_pasted_attributes_stretch_them() {
    let p = open(keyed()).unwrap();
    let fast = set_clip_speed(&p, "a", 2.0, CTX).unwrap().unwrap();
    let ends = |p: &Project, id: &str| {
        p.clip(id).unwrap().keyframes.as_ref().unwrap()["secondary.3.exposure"].last().unwrap().time.as_secs_f64()
    };
    assert_eq!(ends(&fast, "a"), 2.0);
    let set = copy_clips(&p, &[ClipId::from("a")], false).unwrap();
    let b = [ClipId::from("b")];
    let colour = Attributes { colour: true, ..Default::default() };
    let pasted = paste_attributes(&p, &set, &b, colour, CTX).unwrap().unwrap();
    assert_eq!(secondary::list(pasted.clip("b").unwrap()), secondary::list(p.clip("a").unwrap()));
    assert_eq!(ends(&pasted, "b"), 8.0);
    let motion = Attributes { motion: true, opacity: true, effects: true, ..Default::default() };
    let other = paste_attributes(&p, &set, &b, motion, CTX).unwrap();
    assert!(other.is_none_or(|o| keys(&o, "b").is_empty()), "only with the colour");
}
