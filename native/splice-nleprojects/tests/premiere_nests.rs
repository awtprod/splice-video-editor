//! A save back to Premiere writes the one sequence that is open: a change inside a nested
//! sequence would be dropped, so it is refused naming the nest (and an untouched project, with
//! the nests as Premiere has them, still saves).

use std::path::Path;

use serde_json::{Value, json};
use splice_model::migrate::{ImportOptions, export_reference, import_reference};
use splice_nleprojects::cli::Roots;
use splice_nleprojects::premiere::audit::check_nests;
use splice_nleprojects::premiere::{OpenOptions, mark_cuts, open_project, save_project};

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures").join(name)).expect("fixture")
}

/// What the editor holds after opening, and hands to a save: through its import and export.
fn as_the_editor_has_it(mut p: Value) -> Value {
    mark_cuts(&mut p);
    let project = import_reference(&p, ImportOptions::default()).and_then(|i| i.valid()).expect("valid");
    export_reference(&project)
}

fn opened(name: &str, index: i64) -> Value {
    as_the_editor_has_it(open_project(&fixture(name), index, &OpenOptions::default()).expect("opens"))
}

fn save(p: &Value) -> Result<Vec<u8>, String> {
    save_project(p, &Roots::default()).map_err(|e| e.message)
}

fn refused_naming(p: &Value, nest: &str) {
    let e = save(p).expect_err("must be refused");
    assert!(e.contains(&format!("\"{nest}\"")) && e.contains("Save a Splice project instead"), "{e}");
    for word in ["`", "nestedProject", "reference"] {
        assert!(!e.contains(word), "{e}");
    }
}

/// The nests of `p`, with their clips.
fn nests(p: &mut Value) -> Vec<&mut Value> {
    p["media"].as_array_mut().unwrap().iter_mut().filter_map(|m| m.get_mut("nestedProject")).collect()
}

#[test]
fn an_untouched_project_saves_for_every_fixture_and_sequence() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures");
    let (mut with_nests, mut saved) = (0, 0);
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_none_or(|e| e != "prproj") {
            continue;
        }
        let bytes = std::fs::read(&path).unwrap();
        let count = open_project(&bytes, 0, &OpenOptions::default()).expect("opens")["premiereSequences"]
            .as_array()
            .map_or(0, Vec::len);
        for index in 0..count as i64 {
            let p = open_project(&bytes, index, &OpenOptions::default()).expect("opens");
            let mut p = as_the_editor_has_it(p);
            let nested = !nests(&mut p).is_empty();
            match save(&p) {
                Ok(_) => {
                    saved += 1;
                    with_nests += usize::from(nested);
                }
                // (Other refusals are other tests' business.)
                Err(e) => assert!(!e.contains("nested sequence"), "{path:?} {index}: {e}"),
            }
        }
    }
    assert!(saved >= 20 && with_nests >= 15, "{saved} saved, {with_nests} with nests");
}

#[test]
fn a_clip_changed_inside_a_nest_is_refused_by_the_nests_name() {
    let mut p = opened("13_track_mute.prproj", 1);
    nests(&mut p)[0]["clips"][0]["start"] = json!(1.0);
    refused_naming(&p, "Seq A");
}

#[test]
fn a_clip_deleted_inside_a_nest_is_refused() {
    let mut p = opened("13_track_mute.prproj", 1);
    nests(&mut p)[1]["clips"].as_array_mut().unwrap().pop();
    refused_naming(&p, "Seq A");
}

#[test]
fn every_clip_removed_from_a_nest_is_refused() {
    let mut p = opened("13_track_mute.prproj", 1);
    for n in nests(&mut p) {
        n["clips"] = json!([]);
    }
    refused_naming(&p, "Seq A");
}

#[test]
fn one_of_two_instances_that_disagree_is_refused() {
    // Both instances are the one sequence: only the second was changed.
    let mut p = opened("13_track_mute.prproj", 1);
    assert_eq!(p["media"].as_array().unwrap().iter().filter(|m| m["nestedSequence"] == 0).count(), 2);
    nests(&mut p)[1]["clips"][0]["duration"] = json!(0.5);
    refused_naming(&p, "Seq A");
}

#[test]
fn only_the_nests_name_markers_or_track_states_changed_is_refused() {
    let mut named = opened("13_track_mute.prproj", 1);
    nests(&mut named)[0]["name"] = json!("Other");
    refused_naming(&named, "Seq A");
    let mut marked = opened("13_track_mute.prproj", 1);
    nests(&mut marked)[0]["markers"] = json!([{"id": "k", "time": 0.5, "name": "A", "note": "", "color": "red"}]);
    refused_naming(&marked, "Seq A");
    let mut locked = opened("13_track_mute.prproj", 1);
    nests(&mut locked)[0]["trackState"] = json!({"video:1": {"locked": true}});
    refused_naming(&locked, "Seq A");
}

/// What Splice finds out about a file of the nest while it plays (its colour, its length, a proxy)
/// is written into the nest's media by Splice itself: no edit, so nothing to refuse.
#[test]
fn what_splice_learns_of_a_nests_media_is_no_edit() {
    let mut p = opened("13_track_mute.prproj", 1);
    for n in nests(&mut p) {
        n["duration"] = json!(99.0);
        let media = n["media"].as_array_mut().unwrap();
        assert!(!media.is_empty());
        for m in media.iter_mut() {
            m["duration"] = json!(98.0);
            m["inputColor"] = json!({"space": "slog3"});
            m["offline"] = json!(true);
            m["audioChannels"] = json!(4);
        }
        // Imported into the bin, on no track.
        media.push(json!({"id": "extra", "name": "B-roll", "src": "/x/b.mov", "type": "video", "duration": 3}));
    }
    save(&p).expect("saves");
    // Another file for the same item is an edit, as in the open sequence.
    let mut swapped = opened("13_track_mute.prproj", 1);
    nests(&mut swapped)[0]["media"][0]["path"] = json!("/x/other.mov");
    refused_naming(&swapped, "Seq A");
}

#[test]
fn a_change_in_the_open_sequence_alone_still_saves() {
    let mut p = opened("13_track_mute.prproj", 1);
    let name = json!("Renamed");
    p["name"] = name.clone();
    assert!(save(&p).is_ok());
}

/// A nest in a nest, which no fixture has: the deepest sequence that differs is named.
#[test]
fn a_change_one_level_deeper_names_the_deeper_nest() {
    let inner = json!({"name": "Inner", "width": 1920, "height": 1080, "fps": 25, "media": [],
        "clips": [{"id": "i1", "type": "video", "track": 1, "start": 0, "duration": 2, "in": 0, "title": "",
            "color": {}, "volume": 100, "transition": "none"}]});
    let middle = json!({"name": "Middle", "width": 1920, "height": 1080, "fps": 25,
        "clips": [{"id": "m1", "type": "video", "mediaId": "n2", "track": 1, "start": 0, "duration": 2, "in": 0,
            "title": "", "color": {}, "volume": 100, "transition": "none"}],
        "media": [{"id": "n2", "name": "Inner", "src": "", "type": "video", "duration": 2,
            "nestedSequence": 2, "nestedProject": inner}]});
    let project = |middle: &Value| {
        json!({"name": "Top", "width": 1920, "height": 1080, "fps": 25, "clips": [],
            "media": [{"id": "n1", "name": "Middle", "src": "", "type": "video", "duration": 2,
                "nestedSequence": 1, "nestedProject": middle}]})
    };
    let was = project(&middle);
    let now = |change: &dyn Fn(&mut Value)| {
        let mut m = middle.clone();
        change(&mut m);
        project(&m)
    };
    let top = was.as_object().unwrap();
    assert!(check_nests(top, &was).is_ok());
    let deeper = now(&|m| m["media"][0]["nestedProject"]["clips"][0]["duration"] = json!(1.0));
    let e = check_nests(deeper.as_object().unwrap(), &was).expect_err("refused").message;
    assert!(e.contains("\"Inner\""), "{e}");
    let nearer = now(&|m| m["name"] = json!("Changed"));
    let e = check_nests(nearer.as_object().unwrap(), &was).expect_err("refused").message;
    assert!(e.contains("\"Middle\""), "{e}");
}

/// Opened by the app, a sound that follows its picture's transition says "cut" in every nest: the
/// nest that was edited is named, not the first one that has such a sound.
#[test]
fn the_nest_that_was_changed_is_named_not_an_earlier_one() {
    let clip = |id: &str, kind: &str, track: i64, start: i64, transition: &str, group: &str| {
        json!({"id": id, "type": kind, "track": track, "start": start, "duration": 2, "in": 0, "title": "",
            "color": {}, "volume": 100, "transition": transition, "transitionDuration": 0.4,
            "transitionBefore": 0.2, "linkGroup": group, "mediaId": if kind == "audio" { "s" } else { "v" }})
    };
    let nest = |name: &str| {
        json!({"name": name, "width": 1920, "height": 1080, "fps": 25,
            "media": [{"id": "v", "name": "v", "src": "", "path": "/x/v.mov", "type": "video", "duration": 60},
                {"id": "s", "name": "s", "src": "", "path": "/x/s.wav", "type": "audio", "duration": 60}],
            "clips": [clip("a", "video", 1, 0, "none", "g1"), clip("b", "video", 1, 2, "dissolve", "g2"),
                clip("c", "audio", -1, 0, "none", "g1"), clip("d", "audio", -1, 2, "none", "g2")]})
    };
    let item = |id: &str, n: i64, name: &str| {
        json!({"id": id, "name": name, "src": "", "type": "video", "duration": 4, "nestedSequence": n,
            "nestedProject": nest(name)})
    };
    let was = json!({"name": "Top", "width": 1920, "height": 1080, "fps": 25, "clips": [],
        "media": [item("n1", 1, "First"), item("n2", 2, "Second")]});
    let mut now = was.clone();
    for n in nests(&mut now) {
        mark_cuts(n);
        assert_eq!(n["clips"][3]["audioTransition"], "cut", "else this shows nothing");
    }
    assert!(check_nests(now.as_object().unwrap(), &was).is_ok());
    nests(&mut now)[1]["clips"][0]["volume"] = json!(50);
    let e = check_nests(now.as_object().unwrap(), &was).expect_err("refused").message;
    assert!(e.contains("\"Second\""), "{e}");
}
