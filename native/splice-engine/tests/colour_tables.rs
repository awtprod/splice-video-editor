//! The grade's tables against the reference's own (`color_grade.tables`), recorded by
//! `native/conformance/tools/colour-tables.py`: brightness and contrast about the pivot,
//! saturation, exposure and white balance, the four wheels, the curves and hue vs saturation,
//! and the controls the reference grades with at each grade keyframe.

use std::io::Read;

use serde_json::Value;
use splice_engine::colour::{colour_at, grade_tables, key_times};
use splice_model::schema::{Clip, ClipColor};

fn traces() -> Value {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../conformance/traces/colour-tables.json.gz");
    let mut text = String::new();
    flate2::read::GzDecoder::new(std::fs::File::open(path).expect("trace")).read_to_string(&mut text).unwrap();
    serde_json::from_str(&text).unwrap()
}

fn check(name: &str, case: usize, ours: &[f32], samples: &Value) {
    for s in samples.as_array().unwrap() {
        let (i, want) = (s[0].as_u64().unwrap() as usize, s[1].as_f64().unwrap());
        let got = ours[i] as f64;
        // f32 storage of an f64 table: within a few ULPs (the browser stores f32 too).
        assert!((got - want).abs() <= 2e-6, "case {case} {name}[{i}]: {got} vs reference {want}");
    }
}

#[test]
fn tables_match_the_reference() {
    let t = traces();
    let cases = t["tables"].as_array().unwrap();
    assert!(cases.len() >= 40);
    for (n, case) in cases.iter().enumerate() {
        let colour: ClipColor = serde_json::from_value(case["color"].clone()).unwrap();
        let ours = grade_tables(&colour);
        match (&ours.pre, &case["pre"]) {
            (None, Value::Null) => {}
            (Some(p), s) if !s.is_null() => check("pre", n, p, s),
            (a, b) => panic!("case {n}: pre {} vs reference {}", a.is_some(), !b.is_null()),
        }
        match (&ours.matrix, &case["matrix"]) {
            (None, Value::Null) => {}
            (Some(m), s) if !s.is_null() => {
                for r in 0..3 {
                    for c in 0..3 {
                        let want = s[r][c].as_f64().unwrap();
                        assert!((m[r][c] as f64 - want).abs() < 1e-6, "case {n} matrix");
                    }
                }
            }
            (a, b) => panic!("case {n}: matrix {} vs reference {}", a.is_some(), !b.is_null()),
        }
        match (&ours.post, &case["post"]) {
            (None, Value::Null) => {}
            (Some(p), s) if !s.is_null() => {
                for c in 0..3 {
                    check("post", n, &p[c], &s[c]);
                }
            }
            (a, b) => panic!("case {n}: post {} vs reference {}", a.is_some(), !b.is_null()),
        }
        match (&ours.hue_sat, &case["hueSat"]) {
            (None, Value::Null) => {}
            (Some(h), s) if !s.is_null() => check("hueSat", n, h, s),
            (a, b) => panic!("case {n}: hueSat {} vs reference {}", a.is_some(), !b.is_null()),
        }
    }
}

#[test]
fn keyframed_controls_match_the_reference() {
    let t = traces();
    for (n, case) in t["keyframes"].as_array().unwrap().iter().enumerate() {
        let mut clip = case["clip"].clone();
        let obj = clip.as_object_mut().unwrap();
        for (k, v) in [("id", "c1"), ("type", "video"), ("mediaId", "m1")] {
            obj.insert(k.into(), Value::String(v.into()));
        }
        for (k, v) in [("track", 1.0), ("start", 0.0), ("duration", 4.0), ("in", 0.0)] {
            obj.insert(k.into(), serde_json::json!(v));
        }
        let project = serde_json::json!({
            "name": "keys", "fps": 25, "width": 64, "height": 36,
            "media": [{"id": "m1", "name": "m.mov", "type": "video", "src": "/media/m.mov", "duration": 10}],
            "clips": [clip],
        });
        let opened = splice_model::migrate::open_any(&project.to_string()).expect("project opens").project;
        let clip: Clip = (*opened.clips[0]).clone();
        let times = key_times(&clip);
        let want: Vec<f64> = case["times"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect();
        assert_eq!(times.len(), want.len(), "case {n}");
        for (i, t) in times.iter().enumerate() {
            assert!((t - want[i]).abs() < 1e-9, "case {n} time {i}");
            let ours = serde_json::to_value(colour_at(&clip, *t)).unwrap();
            for (k, v) in case["colors"][i].as_object().unwrap() {
                let got = ours[k].as_f64().unwrap_or(f64::NAN);
                assert!((got - v.as_f64().unwrap()).abs() < 1e-9, "case {n} at {t}: {k} {got} vs {v}");
            }
        }
    }
}
