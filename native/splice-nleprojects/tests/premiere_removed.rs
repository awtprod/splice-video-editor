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

fn clip_of(p: &Value, index: usize) -> &Value {
    &p["clips"][index]
}

/// A clip with the given animation on, saved and reopened the way the editor would hold it.
fn animated(fixture_name: &str, index: usize, set: impl Fn(&mut Value)) -> Value {
    let mut p = fixture(fixture_name);
    set(&mut p["clips"][index]);
    save(&p)
}

fn keys(values: &[(f64, f64)]) -> Value {
    Value::Array(values.iter().map(|(t, v)| json!({"time": t, "value": v})).collect())
}

fn without_keys(p: &mut Value, index: usize, which: &[&str]) {
    for k in which {
        if let Some(o) = p["clips"][index]["keyframes"].as_object_mut() {
            o.remove(*k);
        }
    }
    if p["clips"][index]["keyframes"].as_object().is_some_and(|o| o.is_empty()) {
        p["clips"][index].as_object_mut().unwrap().remove("keyframes");
    }
}

fn near(a: &Value, b: f64) -> bool {
    a.as_f64().is_some_and(|a| (a - b).abs() < 0.01)
}

#[test]
fn scale_and_rotation_keyframes_taken_off_leave_the_static_values() {
    let mut p = animated("09_keyframes.prproj", 0, |c| {
        c["keyframes"]["scale"] = keys(&[(0.5, 120.0), (1.5, 150.0)]);
        c["keyframes"]["rotation"] = keys(&[(0.5, 10.0), (1.5, 30.0)]);
    });
    assert!(clip_of(&p, 0)["keyframes"]["scale"].as_array().is_some_and(|k| k.len() == 2));
    assert!(clip_of(&p, 0)["keyframes"]["rotation"].as_array().is_some_and(|k| k.len() == 2));
    without_keys(&mut p, 0, &["scale", "rotation"]);
    p["clips"][0]["transform"]["scale"] = json!(130);
    p["clips"][0]["transform"]["rotation"] = json!(15);
    let back = save(&p);
    let c = clip_of(&back, 0);
    assert!(c["keyframes"].get("scale").is_none() && c["keyframes"].get("rotation").is_none(), "{c}");
    assert!(near(&c["transform"]["scale"], 130.0) && near(&c["transform"]["rotation"], 15.0), "{c}");
    // The opacity animation it did not touch is still there.
    assert!(c["keyframes"]["opacity"].as_array().is_some_and(|k| k.len() == 4), "{c}");
}

#[test]
fn opacity_keyframes_taken_off_leave_the_static_opacity() {
    let mut p = fixture("09_keyframes.prproj");
    without_keys(&mut p, 0, &["opacity"]);
    p["clips"][0]["opacity"] = json!(60);
    let back = save(&p);
    let c = clip_of(&back, 0);
    assert!(c["keyframes"].get("opacity").is_none(), "{c}");
    assert!(near(&c["opacity"], 60.0), "{c}");
}

#[test]
fn opacity_keyframes_taken_off_with_full_opacity_are_gone_too() {
    let mut p = fixture("09_keyframes.prproj");
    without_keys(&mut p, 0, &["opacity"]);
    p["clips"][0].as_object_mut().unwrap().remove("opacity");
    let back = save(&p);
    let c = clip_of(&back, 0);
    assert!(c.get("keyframes").is_none_or(|k| k.get("opacity").is_none()), "{c}");
    assert!(c["opacity"].is_null() || near(&c["opacity"], 100.0), "{c}");
}

#[test]
fn volume_keyframes_taken_off_leave_the_static_volume() {
    let mut p = animated("13_track_mute.prproj", 1, |c| {
        c["keyframes"]["volume"] = keys(&[(0.0, 50.0), (0.4, 80.0), (0.9, 60.0)]);
        c["volume"] = json!(80);
    });
    assert!(clip_of(&p, 1)["keyframes"]["volume"].as_array().is_some_and(|k| k.len() == 3), "{}", p["clips"][1]);
    without_keys(&mut p, 1, &["volume"]);
    p["clips"][1]["volume"] = json!(70);
    let back = save(&p);
    let c = clip_of(&back, 1);
    assert!(c.get("keyframes").is_none_or(|k| k.get("volume").is_none()), "{c}");
    assert!(near(&c["volume"], 70.0) && c["fadeIn"].as_f64().unwrap_or(0.0) == 0.0, "{c}");
}

#[test]
fn a_fade_taken_off_with_the_volume_changed_too() {
    let mut p = animated("13_track_mute.prproj", 1, |c| {
        c["fadeIn"] = json!(0.5);
        c["fadeOut"] = json!(0.25);
    });
    p["clips"][1]["fadeIn"] = json!(0.0);
    p["clips"][1]["fadeOut"] = json!(0.0);
    p["clips"][1]["volume"] = json!(40);
    let c = save(&p);
    let c = clip_of(&c, 1);
    assert!(c["fadeIn"].as_f64().unwrap_or(0.0) == 0.0 && c["fadeOut"].as_f64().unwrap_or(0.0) == 0.0, "{c}");
    assert!(near(&c["volume"], 40.0), "{c}");
}

#[test]
fn only_one_fade_taken_off_keeps_the_other() {
    let faded = animated("13_track_mute.prproj", 1, |c| {
        c["fadeIn"] = json!(0.5);
        c["fadeOut"] = json!(0.25);
    });
    let mut p = faded.clone();
    p["clips"][1]["fadeIn"] = json!(0.0);
    let c = save(&p);
    let c = clip_of(&c, 1);
    assert!(c["fadeIn"].as_f64().unwrap_or(0.0) == 0.0 && near(&c["fadeOut"], 0.25), "{c}");
    let mut p = faded;
    p["clips"][1]["fadeOut"] = json!(0.0);
    let c = save(&p);
    let c = clip_of(&c, 1);
    assert!(near(&c["fadeIn"], 0.5) && c["fadeOut"].as_f64().unwrap_or(0.0) == 0.0, "{c}");
}

#[test]
fn a_clip_moved_or_trimmed_with_its_fade_taken_off_loses_the_fade() {
    let mut p = animated("13_track_mute.prproj", 1, |c| c["fadeIn"] = json!(0.5));
    let start = p["clips"][1]["start"].as_f64().unwrap();
    p["clips"][1]["fadeIn"] = json!(0.0);
    p["clips"][1]["start"] = json!(start + 1.0);
    let duration = p["clips"][1]["duration"].as_f64().unwrap();
    p["clips"][1]["duration"] = json!(duration - 0.5);
    let c = save(&p);
    let c = clip_of(&c, 1);
    assert!(c["fadeIn"].as_f64().unwrap_or(0.0) == 0.0, "{c}");
}

/// Every stored value, key list and "animated" flag of every parameter, in file order.
fn animation_lines(bytes: &[u8]) -> Vec<String> {
    use std::io::Read;
    let mut text = Vec::new();
    if bytes.starts_with(&[0x1f, 0x8b]) {
        flate2::read::GzDecoder::new(bytes).read_to_end(&mut text).expect("gzip");
    } else {
        text = bytes.to_vec();
    }
    String::from_utf8_lossy(&text)
        .lines()
        .map(str::trim)
        .filter(|l| {
            l.starts_with("<Keyframes>") || l.starts_with("<IsTimeVarying>") || l.starts_with("<StartKeyframe>")
        })
        .map(str::to_string)
        .collect()
}

/// Many Premiere clips are animated in ways Splice cannot show: opening and saving them with
/// nothing changed leaves every one of their parameters as it was.
#[test]
fn saving_every_fixture_unchanged_leaves_all_animation_as_it_was() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures");
    let (mut checked, mut unseen) = (0, 0);
    let mut names: Vec<_> = std::fs::read_dir(&dir)
        .expect("fixtures")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|e| e == "prproj"))
        .collect();
    names.sort();
    for path in names {
        let bytes = std::fs::read(&path).expect("fixture");
        let first = open_project(&bytes, 0, &OpenOptions::default()).expect("opens");
        let count = first["premiereSequences"].as_array().map_or(1, Vec::len).max(1);
        for index in 0..count {
            let opened = open_project(&bytes, index as i64, &OpenOptions::default()).expect("opens");
            // (A sequence with no clips is rebuilt around a new master clip: nothing of it to compare.)
            if opened["clips"].as_array().is_none_or(Vec::is_empty) {
                continue;
            }
            let name = format!("{} sequence {index}", path.file_name().unwrap().to_string_lossy());
            let project = import_reference(&opened, ImportOptions::default()).and_then(|i| i.valid());
            let saved = project
                .map_err(|e| format!("{e:?}"))
                .and_then(|p| save_project(&export_reference(&p), &Roots::default()).map_err(|e| format!("{e:?}")));
            let Ok(saved) = saved else {
                eprintln!("{name}: {}", saved.err().unwrap_or_default());
                continue;
            };
            let before = animation_lines(&bytes);
            assert_eq!(before, animation_lines(&saved), "{name}");
            let shown = opened["clips"].as_array().unwrap().iter().filter(|c| c.get("keyframes").is_some()).count();
            let hidden = before.iter().filter(|l| l.starts_with("<Keyframes>")).count();
            unseen += usize::from(hidden > 0 && shown == 0);
            checked += 1;
        }
    }
    assert!(checked >= 30, "only {checked} sequences were saved");
    assert!(unseen >= 3, "the fixtures no longer hold animation Splice cannot show");
}

#[test]
fn a_fade_taken_off_the_sound_leaves_its_linked_picture_alone() {
    let mut p = fixture("13_track_mute.prproj");
    for i in 0..2 {
        p["clips"][i]["linkGroup"] = json!("pair");
    }
    p["clips"][1]["fadeIn"] = json!(0.5);
    let faded = save(&p);
    assert!(
        faded["clips"][0]["linkGroup"].is_string() && faded["clips"][0]["linkGroup"] == faded["clips"][1]["linkGroup"]
    );
    assert!(near(&faded["clips"][1]["fadeIn"], 0.5));
    let mut p = faded.clone();
    p["clips"][1]["fadeIn"] = json!(0.0);
    let back = save(&p);
    assert_eq!(back["clips"][0], faded["clips"][0]);
    assert_eq!(back["clips"][1]["fadeIn"].as_f64().unwrap_or(0.0), 0.0);
    assert!(
        back["clips"][1]["linkGroup"].is_string() && back["clips"][1]["linkGroup"] == back["clips"][0]["linkGroup"]
    );
}

#[test]
fn keyframes_taken_off_a_clip_that_was_moved_are_gone_too() {
    let mut p = animated("09_keyframes.prproj", 0, |c| c["keyframes"]["scale"] = keys(&[(0.5, 120.0), (1.5, 150.0)]));
    let start = p["clips"][0]["start"].as_f64().unwrap();
    without_keys(&mut p, 0, &["scale", "opacity"]);
    p["clips"][0]["transform"]["scale"] = json!(140);
    p["clips"][0]["opacity"] = json!(80);
    p["clips"][0]["start"] = json!(start + 2.0);
    let back = save(&p);
    let c = clip_of(&back, 0);
    assert!(c.get("keyframes").is_none_or(|k| k.get("scale").is_none() && k.get("opacity").is_none()), "{c}");
    assert!(near(&c["transform"]["scale"], 140.0) && near(&c["opacity"], 80.0), "{c}");
}

fn save_bytes(p: &Value) -> Vec<u8> {
    let project = import_reference(p, ImportOptions::default()).and_then(|i| i.valid()).expect("valid");
    save_project(&export_reference(&project), &Roots::default()).expect("saves")
}

/// Nested sequences and generators are read without their levels, colour and animation: what
/// Premiere has there was not "taken off" by anybody, and an unchanged save leaves it.
#[test]
fn what_splice_does_not_show_of_nested_sequences_and_generators_is_left_as_it_is() {
    let settings: [(&str, &str, Value); 9] = [
        ("video", "opacity keys", json!({"keyframes": {"opacity": keys(&[(0.1, 20.0), (0.5, 90.0)])}})),
        ("video", "scale keys", json!({"keyframes": {"scale": keys(&[(0.1, 120.0), (0.5, 90.0)])}})),
        ("video", "opacity", json!({"opacity": 40})),
        ("video", "scale", json!({"transform": {"scale": 130}})),
        ("video", "colour", json!({"color": {"exposure": 1, "contrast": 120}})),
        ("video", "brightness", json!({"color": {"brightness": 140}})),
        ("audio", "volume", json!({"volume": 60})),
        ("audio", "fades", json!({"fadeIn": 0.3, "fadeOut": 0.2})),
        ("audio", "volume keys", json!({"keyframes": {"volume": keys(&[(0.0, 50.0), (0.4, 80.0)])}})),
    ];
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures");
    let read = |bytes: &[u8], index| open_project(bytes, index, &OpenOptions::default()).expect("opens");
    // A nested sequence that is there, and a generator placed on the timeline.
    let nested = (std::fs::read(dir.join("74_subsequence.prproj")).unwrap(), 1);
    let generator = {
        let mut p = read(&std::fs::read(dir.join("34_generators.prproj")).unwrap(), 0);
        let made =
            p["media"].as_array().unwrap().iter().find(|m| !m["nativeGenerator"].is_null()).unwrap()["id"].clone();
        p["clips"].as_array_mut().unwrap().push(json!({"id": "made", "mediaId": made, "type": "video", "track": 3,
            "start": 0, "duration": 2, "in": 0, "title": "", "color": {}, "volume": 100, "transition": "none"}));
        (save_bytes(&p), 0)
    };
    let mut wrong = Vec::new();
    let mut tried = 0;
    for (name, (project, index)) in [("nested", &nested), ("generator", &generator)] {
        for (kind, what, set) in &settings {
            let mut p = read(project, *index);
            let media = p["media"].clone();
            let bare = |c: &Value| {
                let m = media.as_array().unwrap().iter().find(|m| m["id"] == c["mediaId"]);
                c["type"] == **kind
                    && m.is_some_and(|m| !m["nestedSequence"].is_null() || !m["nativeGenerator"].is_null())
            };
            let mut some = false;
            for c in p["clips"].as_array_mut().unwrap().iter_mut().filter(|c| bare(c)) {
                some = true;
                for (k, v) in set.as_object().unwrap() {
                    c[k] = v.clone();
                }
            }
            if !some {
                continue;
            }
            tried += 1;
            let bytes = save_bytes(&p);
            let before = animation_lines(&bytes);
            assert_ne!(before, animation_lines(project), "{name}, {what}: it was written");
            let after = animation_lines(&save_bytes(&read(&bytes, *index)));
            if before != after {
                wrong.push(format!("{name}: {what}"));
            }
        }
    }
    assert!(wrong.is_empty() && tried == 15, "{tried} tried, changed by an unchanged save: {wrong:?}");
}
