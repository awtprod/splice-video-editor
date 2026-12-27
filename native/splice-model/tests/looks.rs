//! Flip, lens correction, luma key, whole mosaic, glow, vignette and drop shadow in the project:
//! what is taken and refused, what both forms of a file keep, and what a report says of them.

use serde_json::{Value, json};
use splice_model::ValidProject;
use splice_model::finish::{self, FIELDS, PARTS};
use splice_model::migrate::{export_reference, open_any, open_native, save_native};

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
