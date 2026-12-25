//! Noise reduction in the project: what is taken and refused, what both forms of a project file keep,
//! what edits do with it, and what an exchange report says of it.

use serde_json::{Value, json};
use splice_model::denoise::{self, Denoise};
use splice_model::edit::Ids;
use splice_model::edit::attributes::{Attributes, paste_attributes};
use splice_model::edit::clipboard::copy_clips;
use splice_model::edit::ops::{Ctx, split_clip_at};
use splice_model::migrate::{export_reference, open_any, open_native, save_native};
use splice_model::{Time, ValidProject};

const CTX: Ctx = Ctx { time: Time::ZERO, selected: None, linking: false, block: None };

fn open(denoise: Value) -> Result<ValidProject, String> {
    let mut file = json!({"name": "t", "width": 1280, "height": 720, "fps": 25,
    "media": [{"id": "m", "name": "m.mp4", "path": "/m.mp4", "src": "/m.mp4", "type": "video", "duration": 20}],
    "clips": [
        {"id": "a", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 4, "in": 0, "denoise": denoise},
        {"id": "b", "mediaId": "m", "type": "video", "track": 1, "start": 4, "duration": 8, "in": 0},
        {"id": "t", "type": "title", "title": "Hello", "start": 0, "duration": 4, "in": 0, "track": 2}]});
    if file["clips"][0]["denoise"].is_null() {
        file["clips"][0].as_object_mut().unwrap().remove("denoise");
    }
    let p = open_any(&file.to_string()).map_err(|e| e.message)?.project;
    ValidProject::check(p).map_err(|e| e.message)
}

fn all() -> Value {
    json!({"enabled": true, "luma": 80.0, "color": 150.0, "frames": 2.0, "later": 1,
        "noise": {"luma": 1.5, "lumaGrain": 45.0, "color": 1.1, "colorGrain": 40.0,
            "levels": [1.3, 1.1, 0.9, 0.85, 0.8], "width": 1920.0, "more": "x"}})
}

#[test]
fn both_forms_of_a_project_file_keep_all_of_it() {
    let p = open(all()).unwrap();
    let c = p.clip("a").unwrap();
    let d = c.denoise.as_ref().unwrap();
    assert_eq!((d.is_on(), d.amounts(), d.each_side()), (true, [0.8, 1.5], 2));
    assert_eq!(d.noise.as_ref().unwrap().luma_grain, 45.0);
    assert_eq!(&open_native(&save_native(&p)).unwrap().clip("a").unwrap().denoise, &c.denoise);
    let reference = export_reference(&p);
    assert_eq!(reference["clips"][0]["denoise"], all());
    assert_eq!(open_any(&reference.to_string()).unwrap().project.clip("a").unwrap(), c);
    let plain = open(json!(null)).unwrap();
    assert!(!save_native(&plain).contains("denoise") && !export_reference(&plain).to_string().contains("denoise"));
}

#[test]
fn what_is_not_said_is_the_usual() {
    let d = Denoise::default();
    assert_eq!((d.is_on(), d.amounts(), d.each_side()), (true, [1.0; 2], 1));
    assert!(!Denoise { enabled: Some(false), ..Default::default() }.is_on());
    assert!(!Denoise { luma: Some(0.0), color: Some(0.0), ..Default::default() }.is_on());
    assert!(open(json!({})).unwrap().clip("a").unwrap().denoise.is_some(), "an empty one is on");
}

#[test]
fn damaged_values_are_refused_with_the_reason() {
    let noise = |field: &str, v: Value| {
        let mut n = all();
        n["noise"][field] = v;
        n
    };
    for (bad, says) in [
        (json!([]), "Invalid noise reduction: not an object"),
        (json!({"enabled": 1}), "enabled must be true or false"),
        (json!({"luma": 301}), "luma: use a number from 0 to 300"),
        (json!({"color": -1}), "color: use a number from 0 to 300"),
        (json!({"luma": "much"}), "from 0 to 300"),
        (json!({"frames": 3}), "0, 1 or 2"),
        (json!({"frames": 1.5}), "0, 1 or 2"),
        (json!({"noise": 3}), "the measured noise is not an object"),
        (json!({"noise": {}}), "luma: use a number from 0 to 50"),
        (noise("luma", json!(51)), "luma: use a number from 0 to 50"),
        (noise("lumaGrain", json!(0)), "lumaGrain: use a number from 10 to 200"),
        (noise("colorGrain", json!(null)), "colorGrain"),
        (noise("levels", json!([1, 1, 1, 1])), "use 5 numbers from 0.05 to 20"),
        (noise("levels", json!([1, 1, 1, 1, 0])), "use 5 numbers from 0.05 to 20"),
        (noise("levels", json!([1, 1, 1, 1, "1"])), "use 5 numbers from 0.05 to 20"),
        (noise("width", json!(0)), "width"),
    ] {
        let e = open(bad.clone()).expect_err(&bad.to_string());
        assert!(e.contains(says), "{bad}: {e}");
    }
    for fine in [json!(null), json!({}), json!({"noise": null}), all()] {
        assert!(open(fine.clone()).is_ok(), "{fine}");
    }
}

#[test]
fn edits_carry_it() {
    let p = open(all()).unwrap();
    let was = p.clip("a").unwrap().denoise.clone();
    let mut left = p.clip("a").unwrap().as_ref().clone();
    let right = split_clip_at(&p, &mut left, Time::from_secs(2), &p, &mut Ids::default()).unwrap().unwrap();
    assert!(left.denoise == was && right.denoise == was, "both parts of a cut");
    // Pasted with the effects, not with the grade; a title takes none.
    let to = ["b".into(), "t".into()];
    let paste = |p: &ValidProject, from: &str, what: Attributes| {
        let set = copy_clips(p, &[from.into()], false).unwrap();
        paste_attributes(p, &set, &to, what, CTX).unwrap()
    };
    let colour = paste(&p, "a", Attributes { colour: true, ..Default::default() });
    assert!(colour.is_none_or(|p| p.clip("b").unwrap().denoise.is_none()));
    let effects = Attributes { effects: true, ..Default::default() };
    let now = paste(&p, "a", effects).unwrap();
    assert!(now.clip("b").unwrap().denoise == was && now.clip("t").unwrap().denoise.is_none());
    let off = paste(&now, "t", effects).unwrap();
    assert!(off.clip("b").unwrap().denoise.is_none(), "an attribute the copied clip lacks is reset");
}

#[test]
fn a_report_names_it_when_it_is_on() {
    let says = |d: Value| denoise::not_carried(&json!({"denoise": d}));
    assert_eq!(says(all()), Some("its noise reduction is not carried."));
    assert_eq!(says(json!({})), Some("its noise reduction is not carried."));
    assert_eq!(says(json!({"enabled": false, "luma": 80})), None);
    assert_eq!(says(json!({"luma": 0, "color": 0})), None);
    assert_eq!(says(json!(null)), None);
    assert_eq!(denoise::not_carried(&json!({})), None);
}
