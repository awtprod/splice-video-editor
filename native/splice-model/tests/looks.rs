//! Flip, lens correction, luma key, whole mosaic, glow, vignette and drop shadow in the project:
//! what is taken and refused, what both forms of a file keep, and what a report says of them.

use serde_json::{Value, json};
use splice_model::edit::attributes::{Attributes, paste_attributes};
use splice_model::edit::clipboard::copy_clips;
use splice_model::edit::ops::Ctx;
use splice_model::finish::{self, FIELDS, PARTS};
use splice_model::migrate::{export_reference, open_any, open_native, save_native};
use splice_model::{ClipId, Time, ValidProject};

const CTX: Ctx = Ctx { time: Time::ZERO, selected: None, linking: false, block: None };

fn open(finish: Value) -> Result<ValidProject, String> {
    let file = json!({"name": "t", "width": 1280, "height": 720, "fps": 25,
    "media": [{"id": "m", "name": "m.mp4", "path": "/m.mp4", "src": "/m.mp4", "type": "video", "duration": 20}],
    "clips": [{"id": "a", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 4, "in": 0,
               "finish": finish}]});
    ValidProject::check(open_any(&file.to_string()).map_err(|e| e.message)?.project).map_err(|e| e.message)
}

fn all() -> Value {
    json!({
        "flip": {"horizontal": true, "vertical": true},
        "lens": {"amount": -20.0},
        "lumaKey": {"low": 5.0, "high": 90.0, "softness": 3.0, "invert": true},
        "mosaic": {"amount": 4.0},
        "glow": {"amount": 60.0, "size": 2.0, "threshold": 70.0, "later": 1},
        "vignette": {"amount": -40.0, "size": 80.0, "softness": 30.0, "roundness": 10.0},
        "shadow": {"opacity": 50.0, "distance": 2.0, "angle": 90.0, "blur": 1.0, "color": "#102030"},
        "keyframes": {"finish.vignette.amount": [{"time": 0, "value": -100}, {"time": 4, "value": 100}],
            "finish.shadow.angle": [{"time": 1, "value": 360}]}
    })
}

#[test]
fn both_forms_of_a_file_keep_them() {
    let p = open(all()).unwrap();
    let c = p.clip("a").unwrap();
    let f = c.finish.as_ref().unwrap();
    assert_eq!((f.flips(), f.value("lumaKey.high"), f.value("shadow.angle")), ([true; 2], Some(90.0), Some(90.0)));
    assert_eq!(c.keyframes.as_ref().unwrap().len(), 2);
    let native = open_native(&save_native(&p)).unwrap();
    assert_eq!(native.clip("a").unwrap(), c);
    let reference = export_reference(&p);
    assert_eq!(reference["clips"][0]["finish"], all());
    assert!(reference["clips"][0].get("effects").is_none() && reference["clips"][0].get("keyframes").is_none());
    assert_eq!(open_any(&reference.to_string()).unwrap().project.clip("a").unwrap(), c);
}

/// Every number is refused outside its bounds, in words that say what is allowed, and taken at them.
#[test]
fn every_value_has_bounds_and_says_them() {
    for (field, low, high, neutral) in FIELDS {
        assert!((low..=high).contains(&neutral), "{field}");
        let (part, name) = field.split_once('.').unwrap();
        let word = PARTS.iter().find(|p| p.0 == part).unwrap().1;
        let value = |v: Value| open(json!({part: {name: v}}));
        for fine in [low, high, neutral] {
            assert!(value(json!(fine)).is_ok(), "{field} {fine}");
        }
        for bad in [json!(low - 0.01), json!(high + 0.01), json!("1"), json!(true)] {
            let e = value(bad.clone()).expect_err(field);
            assert_eq!(e, format!("Invalid {word}: {name}: use a number from {low} to {high}."), "{bad}");
        }
        let keyed = |v: f64| open(json!({"keyframes": {format!("finish.{field}"): [{"time": 0, "value": v}]}}));
        assert!(keyed(high).is_ok() && keyed(high + 1.0).unwrap_err().contains(field), "{field}");
    }
    for (bad, says) in [
        (json!({"flip": {"horizontal": 1}}), "Invalid flip: horizontal must be true or false"),
        (json!({"flip": {"vertical": "no"}}), "vertical must be true or false"),
        (json!({"lumaKey": {"invert": 0}}), "Invalid luma key: invert must be true or false"),
        (json!({"shadow": {"color": "black"}}), "Invalid drop shadow: the color is written #rrggbb"),
        (json!({"shadow": {"color": 7}}), "#rrggbb"),
        (json!({"glow": []}), "Invalid glow: not an object"),
        (json!({"keyframes": {"finish.flip.horizontal": []}}), "keyframes of finish.flip.horizontal"),
    ] {
        let e = open(bad.clone()).expect_err(&bad.to_string());
        assert!(e.contains(says), "{bad}: {e}");
    }
}

#[test]
fn a_part_is_taken_off_with_its_keyframes_and_leaves_nothing() {
    let mut c = open(all()).unwrap().clip("a").unwrap().as_ref().clone();
    for (part, _) in PARTS {
        finish::remove(&mut c, part);
        assert!(!finish::is_keyed(c.keyframes.as_ref(), part), "{part}");
    }
    assert!(c.finish.is_none() && c.keyframes.is_none(), "{:?}", c.finish);
    finish::edit(&mut c, |f| f.set_flip([true, false]));
    assert_eq!(c.finish.as_ref().unwrap().flips(), [true, false]);
    finish::edit(&mut c, |f| f.set_flip([false; 2]));
    assert!(c.finish.is_none());
}

#[test]
fn a_report_names_what_shows_and_knows_what_hides() {
    let of = |f: Value| finish::not_carried(&json!({"finish": f}));
    assert_eq!(
        of(all()).unwrap(),
        "its flip, lens correction, luma key, mosaic, glow, vignette and drop shadow are not carried."
    );
    for nothing in [
        json!({"flip": {"horizontal": false}, "lens": {"amount": 0}, "vignette": {"size": 10}}),
        json!({"lumaKey": {"low": 0, "high": 100, "invert": true}, "shadow": {"distance": 5, "color": "#ffffff"}}),
    ] {
        assert_eq!(of(nothing.clone()), None, "{nothing}");
    }
    assert_eq!(of(json!({"vignette": {"amount": -3}})).unwrap(), "its vignette is not carried.");
    let keyed = json!({"keyframes": {"finish.lumaKey.low": [{"time": 0, "value": 3}]}});
    assert_eq!(of(keyed).unwrap(), "its luma key is not carried.");
    let hides = |f: Value| finish::hides(&f);
    assert!(hides(json!({"finish": {"mosaic": {"amount": 3}}})));
    let keys = |v: f64| json!({"finish": {"mosaic": {"amount": 3}, "keyframes": {"finish.mosaic.amount": [{"time": 0, "value": v}]}}});
    assert!(hides(keys(4.0)) && !hides(keys(0.0)));
    assert!(!hides(json!({"finish": {"mosaic": {"amount": 3}}, "effects": {"bypass": true}})));
    assert!(!hides(json!({"finish": {"glow": {"amount": 3}}})) && !hides(json!({})));
}

/// Pasted effects leave nothing on a title or an adjustment clip that it does not show: nobody could
/// see it there, and reports would speak of it.
#[test]
fn pasted_effects_leave_out_what_a_kind_of_clip_does_not_show() {
    let mut finish = all();
    for (part, v) in [
        ("blur", json!({"amount": 2.0})),
        ("sharpen", json!({"amount": 50.0})),
        ("grain", json!({"amount": 20.0})),
        (
            "keyframes",
            json!({"finish.lens.amount": [{"time": 0, "value": 20}], "finish.shadow.opacity": [{"time": 0, "value": 50}]}),
        ),
    ] {
        finish[part] = v;
    }
    let clip = |id: &str, media: &str, start: u32| json!({"id": id, "mediaId": media, "type": "video", "track": 1, "start": start, "duration": 4, "in": 0});
    let mut from = clip("a", "m", 0);
    from["finish"] = finish;
    let title = json!({"id": "t", "type": "title", "title": "T", "track": 2, "start": 0, "duration": 4, "in": 0});
    let project = json!({"name": "t", "width": 1280, "height": 720, "fps": 25, "media": [
        {"id": "m", "name": "m", "src": "/m.mov", "type": "video", "duration": 30},
        {"id": "adj", "name": "adj", "src": "", "type": "video", "duration": 30, "adjustment": true}],
        "clips": [from, clip("b", "m", 4), clip("j", "adj", 8), title]});
    let p = ValidProject::check(open_any(&project.to_string()).unwrap().project).unwrap();
    let set = copy_clips(&p, &["a".into()], false).unwrap();
    let what = Attributes { effects: true, ..Default::default() };
    let now = paste_attributes(&p, &set, &["b".into(), "j".into(), "t".into()], what, CTX).unwrap().unwrap();
    let parts = |id: &str| {
        let c = now.clip(&ClipId::from(id)).unwrap();
        let has = |part: &str| {
            let field = finish::FIELDS.iter().find(|f| f.0.split('.').next() == Some(part));
            let own = field.is_some_and(|f| c.finish.as_ref().is_some_and(|x| x.value(f.0).is_some()));
            let flips = part == "flip" && c.finish.as_ref().is_some_and(|f| f.flip.is_some());
            own || flips || finish::is_keyed(c.keyframes.as_ref(), part)
        };
        finish::PARTS.iter().map(|p| p.0).filter(|p| has(p)).collect::<Vec<_>>()
    };
    let but = |not: &[&str]| finish::PARTS.iter().map(|p| p.0).filter(|p| !not.contains(p)).collect::<Vec<_>>();
    assert_eq!(parts("b"), parts("a"), "a picture takes them all");
    assert_eq!(parts("a"), but(&[]));
    assert_eq!(parts("t"), but(&finish::NOT_ON_TITLES));
    assert_eq!(parts("j"), but(&finish::NOT_ON_ADJUSTMENTS));
}
