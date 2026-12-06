//! Premiere and Resolve reading and writing on the repository's Adobe-authored and synthetic
//! fixtures. The reference's own expectations run against the binary through
//! `tests/nle_projects.py` (see the crate README); these tests pin the same results in Rust.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use splice_nleprojects::cli::Roots;
use splice_nleprojects::premiere::{OpenOptions, open_project, save_project};
use splice_nleprojects::resolve::{Pick, open_drp, open_library_project};

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(repo().join("tests/fixtures").join(name)).expect("fixture")
}

fn data(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data").join(name)
}

fn open(bytes: &[u8], index: i64) -> Value {
    open_project(bytes, index, &OpenOptions::default()).expect("opens")
}

fn audio_clip(p: &Value) -> &Value {
    p["clips"].as_array().unwrap().iter().find(|c| c["type"] == "audio").unwrap()
}

#[test]
fn every_adobe_fixture_sequence_opens() {
    let mut opened = 0;
    for entry in std::fs::read_dir(repo().join("tests/fixtures")).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().and_then(|e| e.to_str()) != Some("prproj") {
            continue;
        }
        let bytes = std::fs::read(&path).unwrap();
        let first = open(&bytes, 0);
        let n = first["premiereSequences"].as_array().map(Vec::len).unwrap_or(0).max(1);
        for i in 0..n {
            let p = open(&bytes, i as i64);
            assert!(p["clips"].is_array(), "{}", path.display());
            opened += 1;
        }
    }
    assert_eq!(opened, 45);
}

#[test]
fn premiere_values_match_the_reference() {
    let p = open(&fixture("10_audio_volume.prproj"), 0);
    assert!((audio_clip(&p)["volume"].as_f64().unwrap() - 35.0).abs() < 1e-3);
    let mute = open(&fixture("13_track_mute.prproj"), 0);
    assert_eq!(mute["trackState"]["video:1"]["hidden"], json!(true));
    assert_eq!((mute["startTimecode"].as_i64(), mute["dropFrame"].as_bool()), (Some(29), Some(true)));
    assert!(open(&fixture("13_track_mute.prproj"), 1).get("startTimecode").is_none());
    let captions = open(&fixture("29_captions.prproj"), 0);
    assert!(!captions["captions"].as_array().unwrap().is_empty());
    // A transition Splice does not map stays native, with its match name.
    let wipe = open(&fixture("39_transition_wipe.prproj"), 1);
    assert_eq!(
        (&wipe["clips"][0]["transition"], &wipe["clips"][0]["transitionMatchName"]),
        (&json!("native"), &json!("ADBE Band Wipe"))
    );
    assert!(open_project(&fixture("10_audio_volume.prproj"), 5, &OpenOptions::default()).is_err());
}

#[test]
fn premiere_edits_round_trip_through_the_original() {
    let bytes = fixture("10_audio_volume.prproj");
    let mut p = open(&bytes, 0);
    let path = p["media"][0]["path"].clone();
    for c in p["clips"].as_array_mut().unwrap() {
        if c["type"] == "audio" {
            c["volume"] = json!(45);
            c["duration"] = json!(1.2);
            break;
        }
    }
    let saved = save_project(&p, &Roots::default()).expect("saves");
    let again = open(&saved, 0);
    assert!((audio_clip(&again)["duration"].as_f64().unwrap() - 1.2).abs() < 1e-9);
    assert!((audio_clip(&again)["volume"].as_f64().unwrap() - 45.0).abs() < 1e-9);
    assert_eq!(again["media"][0]["path"], path);

    let mut m = open(&fixture("13_track_mute.prproj"), 0);
    m["trackState"]["video:1"].as_object_mut().unwrap().remove("hidden");
    m["startTimecode"] = json!(107892);
    m["dropFrame"] = json!(false);
    let shown = open(&save_project(&m, &Roots::default()).unwrap(), 0);
    assert!(shown["trackState"].get("video:1").and_then(|s| s.get("hidden")).is_none());
    assert_eq!((shown["startTimecode"].as_i64(), shown["dropFrame"].as_bool()), (Some(107892), Some(false)));
}

#[test]
fn premiere_writes_what_it_cannot_carry_as_a_refusal() {
    let new = json!({"name": "New", "fps": 25, "media": [], "clips": []});
    let e = save_project(&new, &Roots::default()).unwrap_err();
    assert!(e.message.contains("not ported"), "{e}");
    let mut p = open(&fixture("07_transitions.prproj"), 0);
    p["clips"]
        .as_array_mut()
        .unwrap()
        .push(json!({"type": "title", "title": "New", "start": 0, "duration": 1, "track": 2}));
    assert!(save_project(&p, &Roots::default()).unwrap_err().message.contains("not ported"));
}

fn without_source(mut v: Value) -> Value {
    v.as_object_mut().unwrap().remove("resolveSource");
    v
}

#[test]
fn resolve_drp_and_library_match_the_reference() {
    let drp = std::fs::read(data("sample.drp")).unwrap();
    for i in 0..2 {
        let expected: Value =
            serde_json::from_str(&std::fs::read_to_string(data(&format!("sample.drp.{i}.json"))).unwrap()).unwrap();
        assert_eq!(without_source(open_drp(&drp, Pick::Index(i), None).unwrap()), expected, "drp timeline {i}");
        let scratch = std::env::temp_dir();
        let lib = open_library_project(&data("sample-library.db"), Pick::Index(i), None, Some(&scratch)).unwrap();
        let expected: Value =
            serde_json::from_str(&std::fs::read_to_string(data(&format!("sample-library.db.{i}.json"))).unwrap())
                .unwrap();
        assert_eq!(without_source(lib), expected, "library timeline {i}");
    }
}

#[test]
fn resolve_reading_never_changes_the_library() {
    let dir = std::env::temp_dir().join(format!("nle-lib-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("Project.db");
    std::fs::copy(data("sample-library.db"), &db).unwrap();
    let before = std::fs::read(&db).unwrap();
    open_library_project(&db, Pick::Index(0), None, Some(&std::env::temp_dir())).unwrap();
    assert_eq!(std::fs::read(&db).unwrap(), before);
    let names: Vec<String> =
        std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    assert_eq!(names, vec!["Project.db".to_string()]);
    let _ = std::fs::remove_dir_all(&dir);
}
