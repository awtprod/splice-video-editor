//! Blur, sharpening and grain, and the blur and mosaic of a selection, in the project: what is
//! taken and refused, what both forms of a project file keep, what edits do with them, and what an
//! exchange report says of them.

use serde_json::{Value, json};
use splice_model::edit::Ids;
use splice_model::edit::attributes::{Attributes, paste_attributes};
use splice_model::edit::clipboard::copy_clips;
use splice_model::edit::ops::{Ctx, split_clip_at};
use splice_model::finish::{self, Finish};
use splice_model::migrate::{export_reference, open_any, open_native, save_native};
use splice_model::{Time, ValidProject, secondary};

const CTX: Ctx = Ctx { time: Time::ZERO, selected: None, linking: false, block: None };

fn open_with(extra: Value) -> Result<ValidProject, String> {
    let mut a = json!({"id": "a", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 4, "in": 0});
    a.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    let file = json!({"name": "t", "width": 1280, "height": 720, "fps": 25,
    "media": [{"id": "m", "name": "m.mp4", "path": "/m.mp4", "src": "/m.mp4", "type": "video", "duration": 20}],
    "clips": [a, {"id": "b", "mediaId": "m", "type": "video", "track": 1, "start": 4, "duration": 8, "in": 0}]});
    let p = open_any(&file.to_string()).map_err(|e| e.message)?.project;
    ValidProject::check(p).map_err(|e| e.message)
}

fn open(finish: Value) -> Result<ValidProject, String> {
    open_with(json!({"finish": finish}))
}

fn all() -> Value {
    json!({
        "blur": {"amount": 2.5, "direction": "across"},
        "sharpen": {"amount": 80.0, "radius": 0.2, "threshold": 0.0},
        "grain": {"amount": 30.0, "size": 0.3, "color": true, "seed": 4294967295.0, "later": 1},
        "keyframes": {
            "finish.blur.amount": [{"time": 0, "value": 0}, {"time": 4, "value": 25, "interp": "linear"}],
            "finish.grain.size": [{"time": 1, "value": 0.05}]
        },
        "other": {"kept": true}
    })
}

fn keys(p: &ValidProject, id: &str) -> Vec<String> {
    p.clip(id).unwrap().keyframes.iter().flatten().map(|(n, _)| n.clone()).collect()
}

#[test]
fn both_forms_of_a_project_file_keep_all_of_it() {
    let p = open(all()).unwrap();
    let c = p.clip("a").unwrap();
    assert_eq!(keys(&p, "a"), ["finish.blur.amount", "finish.grain.size"]);
    let f = c.finish.as_ref().unwrap();
    assert_eq!(
        (f.value("sharpen.radius"), f.value("blur.amount"), f.value("grain.size")),
        (Some(0.2), Some(2.5), Some(0.3))
    );
    let native = open_native(&save_native(&p)).unwrap();
    assert_eq!(native.clip("a").unwrap().finish, c.finish);
    assert_eq!(native.clip("a").unwrap().keyframes, c.keyframes);
    let reference = export_reference(&p);
    // Where the reference finds no effect and no keyframe it would refuse.
    assert_eq!(reference["clips"][0]["finish"], all());
    assert!(reference["clips"][0].get("keyframes").is_none() && reference["clips"][0].get("effects").is_none());
    let again = open_any(&reference.to_string()).unwrap().project;
    assert_eq!(again.clip("a").unwrap(), c);
    // And a project without them says nothing of them.
    let plain = open_with(json!({})).unwrap();
    assert!(!save_native(&plain).contains("finish") && !export_reference(&plain).to_string().contains("finish"));
}

#[test]
fn keyframes_go_beside_the_ones_the_reference_reads() {
    let p = open_with(json!({"keyframes": {"opacity": [{"time": 0, "value": 10}]}, "finish": all(),
        "color": {"secondaries": [{"id": 1}], "secondaryKeyframes": {"secondary.1.blur": [{"time": 0, "value": 3}]}}}))
    .unwrap();
    assert_eq!(keys(&p, "a").len(), 4);
    let out = export_reference(&p);
    let c = &out["clips"][0];
    assert_eq!(c["keyframes"].as_object().unwrap().len(), 1);
    assert_eq!(c["finish"]["keyframes"].as_object().unwrap().len(), 2);
    assert_eq!(c["color"]["secondaryKeyframes"].as_object().unwrap().len(), 1);
    // Keyframes alone (no value of the clip's own) are kept too.
    let p = open(json!({"keyframes": {"finish.blur.amount": [{"time": 0, "value": 3}]}})).unwrap();
    assert!(p.clip("a").unwrap().finish.is_none() && keys(&p, "a").len() == 1);
    let again = open_any(&export_reference(&p).to_string()).unwrap().project;
    assert_eq!(again.clip("a"), p.clip("a"));
}

#[test]
fn damaged_values_are_refused_with_the_reason() {
    for (bad, says) in [
        (json!([]), "not an object"),
        (json!({"blur": 3}), "Invalid blur: not an object"),
        (json!({"blur": {"amount": 26}}), "Invalid blur: amount: use a number from 0 to 25"),
        (json!({"blur": {"amount": -1}}), "from 0 to 25"),
        (json!({"blur": {"amount": "much"}}), "from 0 to 25"),
        (json!({"blur": {"direction": "round"}}), "both, across or up"),
        (json!({"sharpen": {"radius": 0}}), "Invalid sharpening: radius: use a number from 0.02 to 2"),
        (json!({"sharpen": {"threshold": 26}}), "threshold"),
        (json!({"sharpen": {"amount": 501}}), "from 0 to 500"),
        (json!({"grain": {"size": 0.01}}), "Invalid grain: size: use a number from 0.05 to 2"),
        (json!({"grain": {"color": 1}}), "color must be true or false"),
        (json!({"grain": {"seed": 0.5}}), "seed is a whole number"),
        (json!({"grain": {"seed": 4294967296u64}}), "seed is a whole number"),
        (json!({"keyframes": 1}), "its keyframes"),
        (json!({"keyframes": {"finish.blur.direction": []}}), "keyframes of finish.blur.direction"),
        (json!({"keyframes": {"finish.blur.amount": [{"time": 0, "value": 30}]}}), "finish.blur.amount keyframe"),
        (json!({"keyframes": {"finish.blur.amount": [{"time": -1, "value": 3}]}}), "finish.blur.amount keyframe"),
        (
            json!({"keyframes": {"finish.blur.amount": (0..101).map(|i| json!({"time": i, "value": 1})).collect::<Vec<_>>()}}),
            "more than 100",
        ),
    ] {
        let e = open(bad.clone()).expect_err(&bad.to_string());
        assert!(e.contains(says), "{bad}: {e}");
    }
    for fine in [json!(null), json!({}), json!({"blur": null}), json!({"grain": {"seed": 7.0}})] {
        assert!(open(fine.clone()).is_ok(), "{fine}");
    }
    let hide = |c: Value| open_with(json!({"color": {"secondaries": [{"id": 1, "correction": c}]}}));
    assert!(hide(json!({"blur": 25, "mosaic": 4})).is_ok());
    assert!(hide(json!({"blur": 26})).unwrap_err().contains("blur: use a number from 0 to 25"));
    assert!(hide(json!({"mosaic": -1})).unwrap_err().contains("mosaic: use a number from 0 to 25"));
}

#[test]
fn edits_carry_them() {
    let p = open(all()).unwrap();
    // Split at two seconds: the blur's keyframes meet at the cut with the value it had there.
    let mut left = p.clip("a").unwrap().as_ref().clone();
    let right = split_clip_at(&p, &mut left, Time::from_secs(2), &p, &mut Ids::default()).unwrap().unwrap();
    assert_eq!(left.finish, right.finish);
    let first = right.keyframes.as_ref().unwrap()["finish.blur.amount"][0].value;
    assert!((first - 12.5).abs() < 0.5, "{first}");
    // Pasted with the effects, their times stretched; not with the colour.
    let set = copy_clips(&p, &["a".into()], false).unwrap();
    let paste = |what| paste_attributes(&p, &set, &["b".into()], what, CTX).unwrap();
    let with = paste(Attributes { effects: true, ..Default::default() }).unwrap();
    assert_eq!(with.clip("b").unwrap().finish, p.clip("a").unwrap().finish);
    assert_eq!(with.clip("b").unwrap().keyframes.as_ref().unwrap()["finish.blur.amount"][1].time, Time::from_secs(8));
    assert!(
        paste(Attributes { colour: true, ..Default::default() }).is_none_or(|p| p.clip("b").unwrap().finish.is_none())
    );
    // A paste from a clip without any takes them off.
    let bare = copy_clips(&with, &["b".into()], false).unwrap();
    assert!(
        paste_attributes(&p, &bare, &["a".into()], Attributes { effects: true, ..Default::default() }, CTX).is_ok()
    );
    let none = copy_clips(&p, &["b".into()], false).unwrap();
    let off = paste_attributes(&p, &none, &["a".into()], Attributes { effects: true, ..Default::default() }, CTX);
    let off = off.unwrap().unwrap();
    assert!(off.clip("a").unwrap().finish.is_none() && keys(&off, "a").is_empty());
}

#[test]
fn a_part_is_set_and_taken_off_by_itself() {
    let mut c = open(all()).unwrap().clip("a").unwrap().as_ref().clone();
    finish::remove(&mut c, "blur");
    assert!(c.finish.as_ref().unwrap().blur.is_none() && c.finish.as_ref().unwrap().grain.is_some());
    assert!(!finish::is_keyed(c.keyframes.as_ref(), "blur") && finish::is_keyed(c.keyframes.as_ref(), "grain"));
    let mut f = Finish::default();
    f.set("grain.amount", Some(3.0));
    assert_eq!(f.value("grain.amount"), Some(3.0));
    f.set("grain.amount", None);
    assert_eq!(f, Finish::default(), "nothing is left behind");
    assert!(f.value("grain.wrong").is_none());
}

#[test]
fn a_report_warns_of_what_will_be_uncovered_and_names_what_is_lost() {
    let clip = |c: Value| finish::not_carried(&c);
    assert_eq!(clip(json!({})), None);
    assert_eq!(clip(json!({"finish": {"sharpen": {"radius": 1}, "blur": {"amount": 0}}})), None);
    assert_eq!(clip(json!({"finish": {"blur": {"amount": 1}}})).unwrap(), "its blur is not carried.");
    assert_eq!(clip(json!({"finish": all()})).unwrap(), "its blur, sharpening and grain are not carried.");
    let keyed = json!({"finish": {"keyframes": {"finish.grain.amount": [{"time": 0, "value": 3}]}}});
    assert_eq!(clip(keyed).unwrap(), "its grain is not carried.");
    let color = json!({"secondaries": [
        {"id": 1, "name": "Face", "correction": {"blur": 3}},
        {"id": 2, "correction": {"mosaic": 2}},
        {"id": 3, "correction": {"exposure": 1, "blur": 0}},
        {"id": 4, "name": "Off", "enabled": false, "correction": {"blur": 3}},
        {"id": 5, "name": "Keyed"},
        {"id": 6, "name": "Keyed to nothing", "correction": {"blur": 3}},
    ], "secondaryKeyframes": {"secondary.5.blur": [{"time": 0, "value": 0}, {"time": 1, "value": 3}],
        "secondary.6.blur": [{"time": 0, "value": 0}]}});
    assert_eq!(secondary::hiding(&color), ["Face", "Correction 2", "Keyed"]);
    assert_eq!(secondary::uncovered(&[]), None);
    let some = secondary::uncovered(&["\"a\"".into(), "\"b\"".into()]).unwrap();
    assert!(some.starts_with("WARNING: hidden parts") && some.contains("part of \"a\", \"b\" (a face"), "{some}");
    let many: Vec<String> = (0..9).map(|i| i.to_string()).collect();
    assert!(secondary::uncovered(&many).unwrap().contains("0, 1, 2, 3, 4 and 4 more"));
}
