//! A fade or an animation taken off a clip is gone from the Premiere project too.

use std::path::Path;

use serde_json::{Value, json};
use splice_model::migrate::{ImportOptions, export_reference, import_reference};
use splice_nleprojects::cli::Roots;
use splice_nleprojects::premiere::{OpenOptions, open_project, save_project};

fn fixture(name: &str) -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures").join(name);
    open(&std::fs::read(path).expect("fixture"))
}

fn open(bytes: &[u8]) -> Value {
    open_project(bytes, 0, &OpenOptions::default()).expect("opens")
}

/// As the editor holds and saves it.
fn save(p: &Value) -> Value {
    let project = import_reference(p, ImportOptions::default()).and_then(|i| i.valid()).expect("valid");
    open(&save_project(&export_reference(&project), &Roots::default()).expect("saves"))
}

#[test]
fn a_fade_taken_off_is_gone_from_premiere() {
    let mut p = fixture("13_track_mute.prproj");
    p["clips"][1]["fadeIn"] = json!(0.5);
    p["clips"][1]["fadeOut"] = json!(0.25);
    let mut faded = save(&p);
    assert_eq!(faded["clips"][1]["fadeIn"], json!(0.5));
    faded["clips"][1]["fadeIn"] = json!(0.0);
    faded["clips"][1]["fadeOut"] = json!(0.0);
    let clip = &save(&faded)["clips"][1];
    assert!(clip["fadeIn"].as_f64().unwrap_or(0.0) == 0.0 && clip["fadeOut"].as_f64().unwrap_or(0.0) == 0.0, "{clip}");
}

#[test]
fn keyframes_taken_off_are_gone_from_premiere() {
    let mut p = fixture("09_keyframes.prproj");
    assert!(p["clips"][0]["keyframes"]["opacity"].as_array().is_some_and(|k| k.len() > 1));
    p["clips"][0].as_object_mut().unwrap().remove("keyframes");
    let clip = &save(&p)["clips"][0];
    assert!(clip["keyframes"]["opacity"].as_array().is_none_or(Vec::is_empty), "{}", clip["keyframes"]);
}
