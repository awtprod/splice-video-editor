//! Tone, vibrance and the curves over hue, brightness and saturation in the project: what is taken
//! and refused, in the words a person reads, and what both forms of a project file keep.

use serde_json::{Value, json};
use splice_model::ValidProject;
use splice_model::grade::{CURVES, TONE, not_carried};
use splice_model::migrate::{export_reference, open_any, open_native, save_native};

fn file(color: Value, keyframes: Value) -> Value {
    json!({"name": "t", "width": 1280, "height": 720, "fps": 25,
    "media": [{"id": "m", "name": "m.mp4", "path": "/m.mp4", "src": "/m.mp4", "type": "video", "duration": 20}],
    "clips": [{"id": "a", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 8, "in": 0,
        "color": color, "keyframes": keyframes}]})
}

fn open_with(color: Value, keyframes: Value) -> Result<ValidProject, String> {
    let p = open_any(&file(color, keyframes).to_string()).map_err(|e| e.message)?.project;
    ValidProject::check(p).map_err(|e| e.message)
}

fn open(color: Value) -> Result<ValidProject, String> {
    open_with(color, json!({}))
}

fn full() -> Value {
    json!({"highlights": -100, "shadows": 100, "whites": 12.5, "blacks": -7, "vibrance": 33,
        "toneKeyframes": {"shadows": [{"time": 0, "value": 10}, {"time": 2, "value": 50, "interp": "easeIn"}],
            "vibrance": [{"time": 2, "value": -100}]},
        "grade": {"hueHue": [[0, -180], [0.5, 180]], "hueBrightness": [[0.25, 0]], "brightnessSat": [[0, 2], [1, 0]],
            "satSat": [[0, 1], [0.5, 1.5], [1, 1]], "hueSat": [[0.1, 1.5]]}})
}

#[test]
fn both_forms_of_a_project_file_keep_all_of_it() {
    let p = open(full()).unwrap();
    let c = p.clip("a").unwrap();
    let color = c.color.as_ref().unwrap();
    assert_eq!(TONE.map(|t| color.tone(t.0)), [Some(-100.0), Some(100.0), Some(12.5), Some(-7.0), Some(33.0)]);
    let g = color.grade.as_ref().unwrap();
    assert_eq!(CURVES.each_ref().map(|c| g.curve(c.field).map(Vec::len)), [Some(2), Some(1), Some(2), Some(3)]);
    let keys: Vec<&str> = c.keyframes.iter().flatten().map(|(n, _)| n.as_str()).collect();
    assert_eq!(keys, ["shadows", "vibrance"], "keyframes are the clip's, beside the exposure's");
    let native = save_native(&p);
    assert_eq!(open_native(&native).unwrap(), *p);
    // Under names a person can write by hand.
    let v: Value = serde_json::from_str(&native).unwrap();
    let found = |name: &str| v.to_string().contains(&format!("\"{name}\""));
    assert!(TONE.iter().map(|t| t.0).chain(CURVES.iter().map(|c| c.field)).all(found));
    // In the reference's form its keyframe names are only the reference's own.
    let r: Value = serde_json::from_str(&export_reference(&p).to_string()).unwrap();
    let c = &r["clips"][0];
    assert!(c["keyframes"].as_object().is_none_or(|k| k.is_empty()), "{c}");
    assert_eq!(c["color"]["toneKeyframes"].as_object().unwrap().len(), 2);
    assert_eq!(open_any(&r.to_string()).unwrap().project, *p);
    // A project without any of it says nothing of it.
    let plain = save_native(&open(json!({"exposure": 1})).unwrap());
    assert!(!TONE.iter().any(|t| plain.contains(t.0)) && !plain.contains("tone") && !plain.contains("hueHue"));
}

#[test]
fn what_is_out_of_range_is_refused_with_what_is_allowed() {
    let says = |color: Value| open(color).err().unwrap_or_default();
    for (field, label) in TONE {
        for bad in [json!(100.5), json!(-101), json!("5"), json!([1])] {
            let said = says(json!({field: bad}));
            assert!(said.contains(&format!("{label} is -100 to 100.")), "{field} {bad}: {said}");
        }
        assert_eq!(says(json!({field: 100})), "");
        let said = says(json!({"toneKeyframes": {field: [{"time": 0, "value": 101}]}}));
        assert!(said.contains(&format!("{label} is -100 to 100.")), "{said}");
    }
    for c in &CURVES {
        let curve = |points: Value| says(json!({"grade": {c.field: points}}));
        let many = |n: usize| json!((0..n).map(|i| json!([i as f64 / 20.0, c.neutral])).collect::<Vec<_>>());
        assert_eq!(curve(many(16)), "");
        assert!(curve(many(17)).contains(&format!("{} has at most 16 points.", c.name)));
        assert_eq!(curve(json!([[0, c.low], [0.999, c.high]])), "");
        let range = format!("{} from {} to {}", c.changes, c.low, c.high);
        for bad in [json!([[0, c.high + 0.1]]), json!([[0, c.low - 0.1]]), json!([[-0.1, 1]]), json!([[0]]), json!([4])]
        {
            assert!(curve(bad.clone()).contains(&range), "{bad}: {}", curve(bad.clone()));
        }
        // Once round the circle is where it began; the other two end at 1.
        assert_eq!(curve(json!([[0, 1], [1, 1]])).is_empty(), !c.is_hue, "{}", c.name);
        assert!(curve(json!([[0.5, 1], [0.5, 1]])).contains("from left to right"));
        assert!(curve(json!({"a": 1})).contains("is a list of points"));
    }
    assert!(says(json!({"toneKeyframes": 7})).contains("not a list"));
    assert!(says(json!({"toneKeyframes": {"midtones": []}})).contains("no keyframes of midtones"));
}

/// The grade's keyframes stand at 16 times at most, whichever controls they are of.
#[test]
fn sixteen_grade_keyframe_times_together() {
    let keys = |from: usize, n: usize| -> Value {
        (from..from + n).map(|i| json!({"time": i as f64 / 4.0, "value": 1})).collect::<Vec<_>>().into()
    };
    let with = |tone: Value, exposure: Value| {
        open_with(json!({"toneKeyframes": {"whites": tone}}), json!({"exposure": exposure})).err().unwrap_or_default()
    };
    assert_eq!(with(keys(0, 16), keys(0, 16)), "");
    assert_eq!(with(keys(8, 8), keys(0, 8)), "");
    assert!(with(keys(8, 9), keys(0, 8)).contains("keyframes at 16 times at most"));
    // The editor's own file is held to the same.
    let good = save_native(&open_with(json!({"toneKeyframes": {"whites": keys(8, 8)}}), json!({})).unwrap());
    let mut bad: Value = serde_json::from_str(&good).unwrap();
    bad["clips"][0]["keyframes"]["whites"][0]["value"] = json!(500);
    let said = open_native(&bad.to_string()).and_then(ValidProject::check).unwrap_err().message;
    assert!(said.contains("Whites is -100 to 100."), "{said}");
}

#[test]
fn a_report_names_what_is_set_and_nothing_else() {
    assert_eq!(not_carried(&json!({"exposure": 1, "highlights": 0, "grade": {"satSat": [[0, 1]]}})), None);
    assert_eq!(not_carried(&json!({"vibrance": 5})).unwrap(), "its vibrance is not carried.");
    let all = not_carried(&full()).unwrap();
    assert_eq!(
        all,
        "its highlights, shadows, whites, blacks, vibrance, hue vs hue curve, hue vs brightness curve, brightness vs \
         saturation curve and saturation vs saturation curve (with keyframes; a .cube \
         holds them at one moment) are not carried."
    );
}
