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
    let odd_rate = json!({"name": "New", "fps": 12, "media": [], "clips": []});
    let e = save_project(&odd_rate, &Roots::default()).unwrap_err();
    assert!(e.message.contains("Premiere export supports"), "{e}");
    let mut p = open(&fixture("07_transitions.prproj"), 0);
    p["captions"] = json!([{"start": 0, "duration": 1, "text": "New caption"}]);
    assert_eq!(
        save_project(&p, &Roots::default()).unwrap_err().message,
        "New captions cannot be saved to Premiere yet. Save a Splice project instead."
    );
}

#[test]
fn a_new_project_saves_and_reopens() {
    let new = json!({"name": "New", "fps": 25, "media": [], "clips": [{"type": "title", "title": "Hello", "start": 0.5, "duration": 1, "track": 2}],
        "startTimecode": 90000, "markers": [{"id": "m", "name": "Mark", "time": 1.0}]});
    let p = open(&save_project(&new, &Roots::default()).unwrap(), 0);
    assert_eq!(
        (p["name"].as_str(), p["fps"].as_f64(), p["startTimecode"].as_i64()),
        (Some("New"), Some(25.0), Some(90000))
    );
    assert_eq!(p["clips"][0]["title"], "Hello");
    assert_eq!(p["clips"][0]["titleStyle"]["fontFamily"], "DM Sans");
    assert_eq!(p["markers"][0]["name"], "Mark");
    assert_eq!(p["trackCounts"]["video"], 4);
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

fn scratch_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("nle-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn libraries_open_from_folders_with_spaces_hashes_percent_and_non_ascii_names() {
    // `?` cannot be in a Windows file name; elsewhere it is tested too.
    let odd = if cfg!(windows) {
        "Resolve Projects #1 100% Pr\u{f6}jekte \u{5f71}"
    } else {
        "Resolve Projects #1 100% ?x Pr\u{f6}jekte \u{5f71}"
    };
    let dir = scratch_dir("odd").join(odd);
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("Project.db");
    std::fs::copy(data("sample-library.db"), &db).unwrap();
    let expected: Value =
        serde_json::from_str(&std::fs::read_to_string(data("sample-library.db.0.json")).unwrap()).unwrap();
    assert_eq!(
        without_source(open_library_project(&db, Pick::Index(0), None, Some(&std::env::temp_dir())).unwrap()),
        expected
    );
    // Listing reads each project in place through the same URI.
    let (projects, _) = splice_nleprojects::resolve::list_library(&dir).unwrap();
    assert_eq!((projects[0]["name"].as_str(), &projects[0]["error"]), (Some("Harbor Lights"), &Value::Null));
    let _ = std::fs::remove_dir_all(dir.parent().unwrap());
}

/// A write-ahead log header (SQLite's WAL format) claiming `page_size`, followed by one frame
/// of stale bytes.
fn wal(page_size: u32) -> Vec<u8> {
    let mut w = Vec::new();
    w.extend(0x377f_0682u32.to_be_bytes());
    w.extend(3_007_000u32.to_be_bytes());
    w.extend(page_size.to_be_bytes());
    w.extend([0u8; 20]);
    w.extend([0u8; 24]);
    w.extend(std::iter::repeat_n(0xA5u8, page_size as usize));
    w
}

#[test]
fn a_sibling_wal_with_another_page_size_is_never_read() {
    // RUSTSEC-2026-0459: SQLite < 3.54 could return uninitialised page-cache memory for a
    // database opened with a sibling -wal of another page size. A library project with a -wal
    // beside it is being saved: it is refused before anything is copied or opened, and the
    // snapshot SQLite opens (read-only, immutable, in a private folder) never has a sibling.
    let dir = scratch_dir("wal");
    let db = dir.join("Project.db");
    std::fs::copy(data("sample-library.db"), &db).unwrap();
    std::fs::write(dir.join("Project.db-wal"), wal(1024)).unwrap();
    let err = open_library_project(&db, Pick::Index(0), None, Some(&std::env::temp_dir())).unwrap_err();
    assert!(err.message.contains("saving this project"), "{err}");
    let (projects, _) = splice_nleprojects::resolve::list_library(&dir).unwrap();
    assert_eq!(projects[0]["error"], json!("Resolve is saving this project"));
    // A stray shared-memory file alone does not change what is read.
    std::fs::remove_file(dir.join("Project.db-wal")).unwrap();
    std::fs::write(dir.join("Project.db-shm"), vec![0x5Au8; 32768]).unwrap();
    let expected: Value =
        serde_json::from_str(&std::fs::read_to_string(data("sample-library.db.0.json")).unwrap()).unwrap();
    assert_eq!(
        without_source(open_library_project(&db, Pick::Index(0), None, Some(&std::env::temp_dir())).unwrap()),
        expected
    );
    // Opened in place with a mismatched -wal anyway (immutable, as listing does), SQLite reads
    // the database file only.
    std::fs::write(dir.join("Project.db-wal"), wal(1024)).unwrap();
    let conn = splice_nleprojects::resolve::source::connect(
        &db,
        std::time::Instant::now() + std::time::Duration::from_secs(5),
    )
    .unwrap();
    let name: String = conn.query_row("SELECT ProjectName FROM SM_Project", [], |r| r.get(0)).unwrap();
    assert_eq!(name, "Harbor Lights");
    let check: String = conn.query_row("PRAGMA quick_check(1)", [], |r| r.get(0)).unwrap();
    assert_eq!(check, "ok");
    drop(conn);
    let _ = std::fs::remove_dir_all(&dir);
}

fn refused(p: &Value, needle: &str) {
    let err = save_project(p, &Roots::default()).expect_err("must be refused");
    assert!(err.message.contains(needle), "{err}");
}

#[test]
fn a_malformed_clip_list_is_an_error_never_an_empty_timeline() {
    let base = open(&fixture("10_audio_volume.prproj"), 0);
    for (clips, needle) in [
        (None, "`clips` is missing"),
        (Some(Value::Null), "`clips` is not a list"),
        (Some(json!("x")), "`clips` is not a list"),
        (Some(json!({"0": {}})), "`clips` is not a list"),
    ] {
        let mut p = base.clone();
        match clips {
            None => {
                p.as_object_mut().unwrap().remove("clips");
            }
            Some(c) => p["clips"] = c,
        }
        refused(&p, needle);
    }
    let mut one_bad = base.clone();
    one_bad["clips"].as_array_mut().unwrap().push(json!(7));
    refused(&one_bad, "`clips[2]` is not an object");
    let mut no_start = base.clone();
    no_start["clips"][0].as_object_mut().unwrap().remove("start");
    refused(&no_start, "`clips[0].start` is not a number");
    for (key, value) in [
        ("media", json!(null)),
        ("markers", json!("m")),
        ("captions", json!([1])),
        ("trackState", json!([])),
        ("premiereManaged", json!([["video", 0]])),
    ] {
        let mut p = base.clone();
        p[key] = value;
        assert!(save_project(&p, &Roots::default()).is_err(), "{key}");
    }
    // A real empty list is an empty timeline.
    let mut empty = base.clone();
    empty["clips"] = json!([]);
    assert_eq!(open(&save_project(&empty, &Roots::default()).unwrap(), 0)["clips"], json!([]));
}

#[test]
fn text_xml_cannot_carry_is_refused_and_every_save_reads_back() {
    let base = open(&fixture("10_audio_volume.prproj"), 0);
    let mut p = base.clone();
    p["name"] = json!("Edited\u{1}cut");
    refused(&p, "U+0001");
    // A marker's text is JSON inside the XML, where a control character is escaped: it is
    // carried, and reads back.
    let mut m = base.clone();
    m["markers"] = json!([{"id": "n", "name": "Bad\u{1b}marker", "time": 0.5}]);
    assert_eq!(open(&save_project(&m, &Roots::default()).unwrap(), 0)["markers"][0]["name"], "Bad\u{1b}marker");
    // Characters XML carries survive a save and a reopen.
    let mut ok = base.clone();
    ok["name"] = json!("Cut \u{e9}\u{5f71} <&> \"q\" \u{1f3ac}");
    assert_eq!(open(&save_project(&ok, &Roots::default()).unwrap(), 0)["name"], ok["name"]);
}

#[test]
fn every_edit_is_written_or_refused_never_dropped() {
    // A bin move of media found by its Premiere id, and of media found by its path.
    let generators = open(&fixture("34_generators.prproj"), 0);
    let mut by_uid = generators.clone();
    let m = by_uid["media"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|m| m.get("premiereItemUID").is_some_and(|u| !u.is_null()) && m.get("bin").is_some())
        .unwrap();
    m["bin"] = json!("ReviewBin");
    refused(&by_uid, "Media moved to another bin cannot");
    let base = open(&fixture("10_audio_volume.prproj"), 0);
    let mut by_path = base.clone();
    by_path["media"][0]["bin"] = json!("ReviewBin");
    refused(&by_path, "Media moved to another bin cannot");
    // A clip's new media, an unknown clip setting, a colour setting Premiere does not get, a
    // renamed media item, more tracks, a caption setting and a mixer setting Premiere lacks.
    let mut swap = open(&fixture("07_transitions.prproj"), 0);
    let other = swap["clips"][1]["mediaId"].clone();
    swap["clips"][0]["mediaId"] = other;
    refused(&swap, ": another source for a clip");
    let mut label = base.clone();
    label["clips"][0]["colorLabel"] = json!("red");
    refused(&label, ": Its colour label");
    let mut wheels = base.clone();
    for c in wheels["clips"].as_array_mut().unwrap() {
        if c["type"] == "video" {
            c["color"]["highlights"] = json!(20);
        }
    }
    let audio_only = wheels["clips"].as_array().unwrap().iter().all(|c| c["type"] != "video");
    if !audio_only {
        refused(&wheels, ": A colour setting");
    }
    let mut rename = base.clone();
    rename["media"][0]["name"] = json!("Renamed.wav");
    refused(&rename, "Renamed media");
    let mut tracks = base.clone();
    tracks["trackCounts"]["video"] = json!(9);
    refused(&tracks, "The number of tracks");
    let mut eq = base.clone();
    eq["trackMix"] = json!({"-1": {"gain": 100, "pan": 0, "mute": false, "solo": false, "eq": [1]}});
    refused(&eq, "A1: A mixer setting");
    let captions = open(&fixture("29_captions.prproj"), 0);
    let mut cap = captions.clone();
    cap["captions"][0]["position"] = json!("top");
    refused(&cap, "A changed caption style");
    // The untouched project still saves.
    for p in [&generators, &base, &captions] {
        save_project(p, &Roots::default()).unwrap();
    }
}

#[test]
fn number_types_are_the_references() {
    // The reference keeps an int default an int through round(): a clip with no volume
    // component is the int 100, a track with no stored level the int gain 100.
    let p = open(&fixture("07_transitions.prproj"), 0);
    assert!(p["clips"].as_array().unwrap().iter().all(|c| c["volume"].is_i64()), "{}", p["clips"]);
    let audio = open(&fixture("10_audio_volume.prproj"), 0);
    assert!(audio_clip(&audio)["volume"].is_f64());
    // A muted track whose fader stores no level: the reference's gain is the int 100.
    let muted = open(&fixture("17_audio_mute.prproj"), 0);
    assert_eq!(muted["trackMix"]["-1"]["gain"], json!(100));
    assert!(muted["trackMix"]["-1"]["gain"].is_i64() && muted["trackMix"]["-1"]["pan"].is_f64());
}

#[test]
fn edits_premiere_does_not_get_are_refused_not_saved_unapplied() {
    // A transition the writer does not author (Premiere's own, read as `native`).
    let t = open(&fixture("07_transitions.prproj"), 0);
    let at = t["clips"].as_array().unwrap().iter().position(|c| c["transition"] == "native").unwrap();
    let mut longer = t.clone();
    longer["clips"][at]["transitionDuration"] = json!(t["clips"][at]["transitionDuration"].as_f64().unwrap() * 1.5);
    refused(&longer, "changed or copied transition of Premiere's own");
    let mut style = t.clone();
    style["clips"][at]["transition"] = json!("iris");
    refused(&style, "changed or copied transition of Premiere's own");
    // Volume on a picture clip.
    let mut loud = t.clone();
    let pic = loud["clips"].as_array().unwrap().iter().position(|c| c["type"] == "video").unwrap();
    loud["clips"][pic]["volume"] = json!(50);
    refused(&loud, ": Volume of a picture clip");
    // A caption moved to another track.
    let c = open(&fixture("29_captions.prproj"), 0);
    let mut moved = c.clone();
    moved["captions"][0]["track"] = json!(1);
    refused(&moved, "Another caption track");
    // Unchanged, all three still save; removing the native transition is written.
    for p in [&t, &c] {
        save_project(p, &Roots::default()).unwrap();
    }
    let mut cut = t.clone();
    cut["clips"][at]["transition"] = json!("none");
    let again = open(&save_project(&cut, &Roots::default()).unwrap(), 0);
    assert_eq!(again["clips"][at]["transition"], "none");
}
