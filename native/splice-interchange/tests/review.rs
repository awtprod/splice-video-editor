//! Regressions from the review of PR 45: hidden tracks, a start timecode of zero, bounded CLI
//! reads, byte-faithful XML encodings, whole reel names and reported keyframe caps.

mod common;

use serde_json::{Value, json};
use splice_interchange::api::{self, Content};
use splice_interchange::cut::{self, CutOptions};
use splice_interchange::media::{MediaRoots, NoProbe};
use splice_interchange::project::{self, Timeline};
use splice_interchange::ratio;

fn export(project: &Value, formats: &[&str]) -> api::Exported {
    let roots = MediaRoots::default();
    let env = common::env(&roots);
    let options = json!({"formats": formats, "unknownTimecode": "zero"});
    api::export_timeline(project, &options, &env).expect("exports")
}

fn file<'a>(exported: &'a api::Exported, suffix: &str) -> &'a str {
    exported
        .files
        .iter()
        .find(|(name, _)| name.ends_with(suffix))
        .map(|(_, content)| match content {
            Content::Text(t) => t.as_str(),
            Content::Binary(_) => "",
        })
        .unwrap_or_else(|| panic!("no {suffix}"))
}

// 1. A hidden track contributes no picture: every format shows its clips as hidden.
#[test]
fn hidden_tracks_stay_hidden_in_every_format() {
    let mut project = common::synthetic();
    project["trackState"] = json!({"video:1": {"hidden": true}});
    let exported = export(&project, &["fcpxml", "xmeml", "otio", "edl"]);
    assert!(exported.report.contains("Track V1 is hidden in Splice"), "{}", exported.report);

    // FCPXML: the V1 clips (the primary storyline) are disabled
    let fcpxml = file(&exported, ".fcpxml");
    // the primary storyline's own clips (anchored clips nest one level deeper)
    let spine_clips: Vec<&str> = fcpxml.lines().filter(|l| l.starts_with("            <asset-clip")).collect();
    assert!(!spine_clips.is_empty());
    assert!(spine_clips.iter().all(|l| l.contains("enabled=\"0\"")), "{spine_clips:#?}");

    // FCP 7 XML: the V1 track and its clip items are disabled
    let xml = file(&exported, ".xml");
    let v1 = &xml[xml.find("MZ.TrackName=\"V1\"").expect("V1")..];
    let v1 = &v1[..v1.find("</track>").expect("end of V1")];
    assert!(v1.contains("<enabled>FALSE</enabled>"));
    assert!(!v1.contains("<enabled>TRUE</enabled>"), "a V1 item is still enabled");

    // OTIO: the V1 track and its clips are disabled
    let otio: Value = serde_json::from_str(file(&exported, ".otio")).expect("OTIO JSON");
    let tracks = otio["tracks"]["children"].as_array().expect("tracks");
    let v1 = tracks.iter().find(|t| t["name"] == "V1").expect("V1");
    assert_eq!(v1["enabled"], json!(false));
    for clip in v1["children"].as_array().expect("items").iter().filter(|c| c["OTIO_SCHEMA"] == "Clip.2") {
        assert_eq!(clip["enabled"], json!(false), "{}", clip["name"]);
    }

    // EDL: a list cannot disable an event, so the hidden clips are left out (V1 keeps only the
    // sequence markers' locators), and that is reported
    let v1 = file(&exported, "-V1.edl");
    assert!(!v1.lines().any(|l| l.split_whitespace().nth(2) == Some("V")), "an event in the V1 EDL:\n{v1}");
    assert!(v1.contains("* LOC:"), "{v1}");
    assert!(exported.report.contains("left out of the EDL"), "{}", exported.report);

    // a visible project still turns over V1 as visible
    let visible = export(&common::synthetic(), &["fcpxml"]);
    assert!(
        !file(&visible, ".fcpxml")
            .lines()
            .any(|l| l.contains("<asset-clip") && !l.contains("lane=") && l.contains("enabled=\"0\""))
    );
}

fn tc_start(fps: Value, start: Value) -> Result<i64, String> {
    let roots = MediaRoots::default();
    let mut project = common::synthetic();
    project["fps"] = fps;
    let options = json!({"startTimecode": start, "unknownTimecode": "zero"});
    cut::build_cut(&project, &CutOptions { options: &options, roots: &roots, prober: &NoProbe })
        .map(|c| c.tc_start)
        .map_err(|e| e.message)
}

// 2. A start of 0 is midnight whatever its spelling, at every rate.
#[test]
fn a_zero_start_timecode_is_midnight_in_every_spelling() {
    for (fps, label_sep, nominal) in [
        (json!(24000.0 / 1001.0), ':', 24),
        (json!(24), ':', 24),
        (json!(25), ':', 25),
        (json!(30000.0 / 1001.0), ';', 30),
        (json!(30), ':', 30),
        (json!(50), ':', 50),
        (json!(60000.0 / 1001.0), ';', 60),
        (json!(60), ':', 60),
    ] {
        let zero = format!("00:00:00{label_sep}00");
        for start in [json!(0), json!(0.0), json!(zero)] {
            assert_eq!(tc_start(fps.clone(), start.clone()), Ok(0), "fps {fps} start {start}");
        }
        // a whole number is a frame count, as an integer or a float, and equals its label
        let hour = nominal * 3600;
        let label = format!("00:01:00{label_sep}{:02}", if label_sep == ';' { nominal / 15 } else { 0 });
        let from_label = tc_start(fps.clone(), json!(label)).expect("label");
        assert_eq!(tc_start(fps.clone(), json!(from_label)), Ok(from_label), "fps {fps}");
        assert_eq!(tc_start(fps.clone(), json!(from_label as f64)), Ok(from_label), "fps {fps}");
        assert_eq!(tc_start(fps.clone(), json!(hour)), Ok(hour), "fps {fps}");
        // absent, null or empty: the default 01:00:00:00
        let default = tc_start(fps.clone(), json!(format!("01:00:00{label_sep}00"))).expect("default");
        for start in [Value::Null, json!("")] {
            assert_eq!(tc_start(fps.clone(), start), Ok(default), "fps {fps}");
        }
        assert!(tc_start(fps.clone(), json!(12.5)).unwrap_err().contains("not a whole number of frames"));
        assert!(tc_start(fps.clone(), json!(-1)).unwrap_err().contains("before 00:00:00:00"));
    }
    // the project's own start, read the same way
    let roots = MediaRoots::default();
    let mut project = common::synthetic();
    project["fps"] = json!(30000.0 / 1001.0);
    project["startTimecode"] = json!(0);
    let options = json!({"unknownTimecode": "zero"});
    let cut =
        cut::build_cut(&project, &CutOptions { options: &options, roots: &roots, prober: &NoProbe }).expect("cut");
    assert_eq!(cut.tc_start, 0);
    // and the EDL's record timecode starts at midnight
    let edl = file(&export(&project, &["edl"]), "-V1.edl").to_string();
    let first = edl.lines().find(|l| l.starts_with("001")).expect("an event");
    assert_eq!(first.split_whitespace().nth(6), Some("00:00:00;00"), "{first}");
}

// 4. The command line refuses an oversized file before reading it.
#[cfg(unix)]
#[test]
fn the_cli_refuses_an_oversized_timeline_before_reading_it() {
    let dir = std::env::temp_dir().join(format!("splice-interchange-size-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("huge.edl");
    // 64 GiB, sparse: reading it whole would need 64 GiB of memory
    std::fs::File::create(&path).unwrap().set_len(64 << 30).unwrap();
    let started = std::time::Instant::now();
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_splice-interchange"))
        .args(["import", path.to_str().unwrap(), "--no-probe", "--options", "{\"fps\": 25}"])
        .output()
        .unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("larger than 30 MB"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
}

// 5. FCP 7 XML in Latin-1 or UTF-16 imports through the command line with its own text.
#[test]
fn xml_in_latin1_and_utf16_imports_byte_for_byte() {
    let mut project = common::synthetic();
    project["name"] = json!("Café");
    let utf8 = file(&export(&project, &["xmeml"]), ".xml").to_string();
    assert!(utf8.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\"?>"));
    let latin1: Vec<u8> =
        utf8.replacen("encoding=\"UTF-8\"", "encoding=\"ISO-8859-1\"", 1).chars().map(|c| c as u32 as u8).collect();
    let mut utf16: Vec<u8> = vec![0xff, 0xfe];
    for unit in utf8.replacen("encoding=\"UTF-8\"", "encoding=\"UTF-16\"", 1).encode_utf16() {
        utf16.extend_from_slice(&unit.to_le_bytes());
    }
    let dir = std::env::temp_dir().join(format!("splice-interchange-enc-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let roots = MediaRoots::default();
    let env = common::env(&roots);
    for (name, data) in [("latin1.xml", latin1), ("utf16.xml", utf16)] {
        let library =
            api::import_bytes(name, &data, &json!({}), &env).unwrap_or_else(|e| panic!("{name}: {}", e.message));
        assert_eq!(library["name"], json!("Café"), "{name}");
        let path = dir.join(name);
        std::fs::write(&path, &data).unwrap();
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_splice-interchange"))
            .args(["import", path.to_str().unwrap(), "--no-probe"])
            .output()
            .unwrap();
        assert!(out.status.success(), "{name}: {}", String::from_utf8_lossy(&out.stderr));
        let imported: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(imported["name"], json!("Café"), "{name}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

// 6. A reel shortened for the EDL keeps its whole name in the mapping comment, and is reported.
#[test]
fn a_shortened_reel_keeps_its_whole_name_and_is_reported() {
    let mut project = common::synthetic();
    for item in project["media"].as_array_mut().unwrap() {
        if item["id"] == "camera_a" {
            item["reel"] = json!("LONG_REEL_NAME");
        }
    }
    let exported = export(&project, &["edl"]);
    let edl = file(&exported, "-V1.edl");
    assert!(edl.contains("* REEL LONG_REE = A001_C001_tc1h.mov (reel LONG_REEL_NAME)"), "{edl}");
    assert!(exported.report.contains("its reel LONG_REEL_NAME is written as LONG_REE"), "{}", exported.report);
}

// 7. Keyframes past the 2,000 a property carries are reported, on export and on import.
#[test]
fn keyframes_past_the_cap_are_reported() {
    let mut project = common::synthetic();
    let mut keys: Vec<Value> = (0..2000).map(|i| json!({"time": i as f64 * 0.04, "value": 100})).collect();
    keys.push(json!({"time": 80.0, "value": 10}));
    let clip = project["clips"].as_array_mut().unwrap().iter_mut().find(|c| c["id"] == "v1-a").unwrap();
    clip["duration"] = json!(90.0);
    clip["keyframes"] = json!({"opacity": keys.clone()});
    project["clips"].as_array_mut().unwrap().retain(|c| c["track"] != json!(1) || c["id"] == "v1-a");
    let exported = export(&project, &["fcpxml"]);
    assert!(
        exported.report.contains("1 of its 2001 \"opacity\" keyframes, those after the first 2000 (from 80 s to 80 s)"),
        "{}",
        exported.report
    );

    let roots = MediaRoots::default();
    let built = project::build_project(
        Timeline {
            name: "T".into(),
            rate: ratio::q(25),
            width: 1920,
            height: 1080,
            media: vec![json!({"key": "k", "name": "a.mov", "path": "", "kind": "video"})],
            clips: vec![
                json!({"kind": "video", "media": "k", "name": "keyed", "start": 0, "duration": 90, "in": 0, "track": 1,
                               "keyframes": {"opacity": keys}}),
            ],
            ..Timeline::default()
        },
        &roots,
    )
    .expect("built");
    let warnings = built["compatibilityWarnings"].to_string();
    assert!(warnings.contains("keyed: 1 of its 2001 opacity % keyframes, those after the first 2000 (from 80 s to 80 s), were not imported"), "{warnings}");
}

// The differential seed 45: with two faults, the one earlier in the document is reported, as
// expat streams (here nesting past 64 levels before a byte ASCII cannot hold).
#[test]
fn the_first_fault_in_document_order_is_reported() {
    use splice_interchange::xml::{self, XmlError};
    let deep = format!("<?xml version=\"1.0\" encoding=\"ascii\"?><a>{}</a>", "<b>".repeat(70));
    let mut data = deep.into_bytes();
    data.extend_from_slice("é".as_bytes());
    assert!(matches!(xml::parse(&data), Err(XmlError::Unsafe(m)) if m.contains("nests elements too deeply")));
    let early = b"<?xml version=\"1.0\" encoding=\"ascii\"?><a>\xc3\xa9<b></b></a>";
    assert!(matches!(xml::parse(early), Err(XmlError::Invalid(m)) if m.contains("invalid token")));
}

fn import(name: &str, text: &str) -> Value {
    let roots = MediaRoots::default();
    let env = common::env(&roots);
    api::import_timeline(name, text, &json!({"fps": "24000/1001"}), &env)
        .unwrap_or_else(|e| panic!("{name}: {}", e.message))
}

/// A V1 picture that plays its own camera sound, and a clip on V2.
fn hidden_with_sound() -> Value {
    let mut project = common::synthetic();
    project["clips"].as_array_mut().unwrap().retain(|c| c["id"] == "v1-a" || c["id"] == "v2-drop");
    project["markers"] = json!([]);
    project["trackState"] = json!({"video:1": {"hidden": true}});
    project
}

// Review round 2, A: hiding a track hides its picture only; the clip's own sound still plays,
// in every format, and Splice reopens it so.
#[test]
fn a_hidden_track_keeps_playing_its_camera_sound() {
    let project = hidden_with_sound();
    let roots = MediaRoots::default();
    let env = common::env(&roots);
    let options = json!({"formats": ["fcpxml", "xmeml", "otio", "edl"], "unknownTimecode": "zero", "audioEdl": true});
    let exported = api::export_timeline(&project, &options, &env).expect("exports");
    assert!(exported.report.contains("Its clips' own sound still plays"), "{}", exported.report);

    // the sound list holds the camera sound
    let sound_edl = exported
        .files
        .iter()
        .find(|(name, _)| name.contains("-A") && name.ends_with(".edl"))
        .map(|(_, c)| match c {
            Content::Text(t) => t.clone(),
            Content::Binary(_) => String::new(),
        })
        .expect("a sound EDL");
    assert!(sound_edl.lines().any(|l| l.starts_with("001") && l.contains("A001_C00")), "{sound_edl}");

    // reopened from each format: the picture is disabled, its sound is an enabled clip of the
    // same file at the same time
    for (suffix, name) in [(".fcpxml", "t.fcpxml"), (".xml", "t.xml"), (".otio", "t.otio")] {
        let project = import(name, file(&exported, suffix));
        let media_of = |clip: &Value| {
            let id = clip["mediaId"].as_str().unwrap_or_default().to_string();
            project["media"].as_array().unwrap().iter().find(|m| m["id"] == json!(id)).map(|m| m["name"].clone())
        };
        let clips = project["clips"].as_array().unwrap();
        let picture = clips
            .iter()
            .find(|c| c["type"] == "video" && media_of(c) == Some(json!("A001_C001_tc1h.mov")))
            .unwrap_or_else(|| panic!("{name}: no picture"));
        assert_eq!(picture["enabled"], json!(false), "{name}: the hidden picture is enabled");
        let sound = clips
            .iter()
            .find(|c| c["type"] == "audio" && media_of(c) == Some(json!("A001_C001_tc1h.mov")))
            .unwrap_or_else(|| panic!("{name}: the camera sound is gone: {clips:#?}"));
        assert_ne!(sound["enabled"], json!(false), "{name}: the camera sound is disabled");
        assert_eq!(sound["start"], picture["start"], "{name}");
        assert_eq!(sound["duration"], picture["duration"], "{name}");
        // and the visible V2 clip is untouched
        assert!(clips.iter().any(|c| c["type"] == "video" && c["enabled"] != json!(false)), "{name}");
    }
}

// Review round 2, B: with every picture hidden, asking for an EDL among other formats writes the
// others and reports the missing EDL; asked alone, it is refused as before.
#[test]
fn an_empty_edl_does_not_stop_the_other_formats() {
    let mut project = common::synthetic();
    project["clips"].as_array_mut().unwrap().retain(|c| c["id"] == "v1-a");
    project["markers"] = json!([]);
    project["trackState"] = json!({"video:1": {"hidden": true}});
    let roots = MediaRoots::default();
    let env = common::env(&roots);
    let all = json!({"formats": ["fcpxml", "xmeml", "otio", "edl"], "unknownTimecode": "zero"});
    let exported = api::export_timeline(&project, &all, &env).unwrap_or_else(|e| panic!("{}", e.message));
    let names: Vec<&str> = exported.files.iter().map(|(n, _)| n.as_str()).collect();
    for suffix in [".fcpxml", ".xml", ".otio"] {
        assert!(names.iter().any(|n| n.ends_with(suffix)), "{suffix} missing: {names:?}");
    }
    assert!(exported.report.contains("No EDL was written"), "{}", exported.report);
    let alone = json!({"formats": ["edl"], "unknownTimecode": "zero"});
    let error = api::export_timeline(&project, &alone, &env).expect_err("an EDL alone has nothing to list");
    assert!(error.message.contains("no clips an EDL can list"), "{}", error.message);
}

/// A clip whose id is another hidden clip's id plus "-sound" (the id its sound copy takes): the
/// copy takes an id no clip has, the export succeeds and every sound comes back in each format
/// (two events shared an id and the export failed).
#[test]
fn a_hidden_clips_sound_copy_never_takes_another_clips_id() {
    let roots = MediaRoots::default();
    let env = common::env(&roots);
    let mut project = hidden_with_sound();
    let mut named = project["clips"][0].clone();
    named["id"] = json!("v1-a-sound");
    named["start"] = json!(10.0);
    project["clips"].as_array_mut().unwrap().push(named);
    let options = json!({"formats": ["fcpxml", "xmeml", "otio"], "unknownTimecode": "zero"});
    let exported = api::export_timeline(&project, &options, &env).expect("exports");
    for (suffix, name) in [(".fcpxml", "t.fcpxml"), (".xml", "t.xml"), (".otio", "t.otio")] {
        let back = import(name, file(&exported, suffix));
        let clips = back["clips"].as_array().unwrap();
        let sounds = clips.iter().filter(|c| c["type"] == "audio" && c["enabled"] != json!(false)).count();
        assert_eq!(sounds, 2, "{name}: both hidden pictures' camera sound plays: {clips:#?}");
        let ids: std::collections::HashSet<_> = clips.iter().map(|c| c["id"].to_string()).collect();
        assert_eq!(ids.len(), clips.len(), "{name}: every clip has its own id");
    }
}

/// An input colour is not in any of these formats: the report names it once for the file that
/// has it, and nothing is said of the others.
#[test]
fn an_input_colour_is_named_as_not_carried() {
    let mut project = common::synthetic();
    let plain = export(&project, &["fcpxml", "xmeml", "otio", "edl"]);
    assert!(!plain.report.contains("input colour"));
    for m in project["media"].as_array_mut().unwrap() {
        if m["id"] == "camera_a" {
            m["inputColor"] = json!({"space": "sony-slog3-cine", "detected": true});
        }
    }
    let exported = export(&project, &["fcpxml", "xmeml", "otio", "edl"]);
    let lines: Vec<&str> = exported.report.lines().filter(|l| l.contains("input colour")).collect();
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].contains("input colour (Sony S-Log3 / S-Gamut3.Cine) of its source is not carried"));
    // The files themselves are the same.
    for ((name, a), (_, b)) in plain.files.iter().zip(&exported.files) {
        if let (Content::Text(a), Content::Text(b)) = (a, b) {
            let differs: Vec<_> = a.lines().zip(b.lines()).filter(|(a, b)| a != b).collect();
            assert!(differs.iter().all(|(a, _)| !a.contains("camera_a")), "{name}: {differs:?}");
        }
    }
}

fn import_with(name: &str, text: &str, options: Value) -> Value {
    let roots = MediaRoots::default();
    api::import_timeline(name, text, &options, &common::env(&roots)).unwrap_or_else(|e| panic!("{}", e.message))
}

/// `FCM: DROP FRAME` in an EDL at a rate that does not drop frames is plain counting: the first
/// event at 01:00:00:00 starts the timeline there, and the clip is at its start.
#[test]
fn a_drop_frame_edl_at_a_non_drop_rate_keeps_its_places() {
    let edl = "TITLE: Cut\nFCM: DROP FRAME\n\n001  AX       V     C        00:00:00:00 00:00:02:00 01:00:00:00 01:00:02:00\n\
               * FROM CLIP NAME: a.mov\n";
    for fps in [24, 25, 30, 50] {
        let timeline = import_with("cut.edl", edl, json!({"fps": fps}));
        assert_eq!(timeline["startTimecode"], json!(fps * 3600), "{fps} fps");
        assert_eq!(timeline["clips"][0]["start"], json!(0.0), "{fps} fps");
    }
}

/// A position key that cannot be read is skipped with its Y, and the keys after it keep their own
/// Y; it never ends the import.
#[test]
fn a_position_key_that_cannot_be_read_is_skipped_for_x_and_y_together() {
    let mut project = common::synthetic();
    project["clips"][0]["keyframes"] = json!({
        "x": [{"time": 0, "value": 10}, {"time": 1, "value": 20}, {"time": 2, "value": 30}],
        "y": [{"time": 0, "value": 1}, {"time": 1, "value": 2}, {"time": 2, "value": 3}]});
    let text = file(&export(&project, &["fcpxml"]), ".fcpxml").to_string();
    let keys = |t: &str| {
        let timeline = import_with("cut.fcpxml", t, json!({}));
        let values = |axis: &str| -> Vec<f64> {
            timeline["clips"][0]["keyframes"][axis]
                .as_array()
                .map(|a| a.iter().map(|p| p["value"].as_f64().unwrap()).collect())
                .unwrap_or_default()
        };
        (values("x"), values("y"), timeline["compatibilityWarnings"].to_string())
    };
    let (xs, ys, _) = keys(&text);
    assert_eq!((xs.len(), ys, xs[0]), (3, vec![1.0, 2.0, 3.0], 10.0));
    // The first key has no readable time, the second a Y of "bad", the third only one value.
    let cases = [
        ("time=\"86486400/24000s\" value=\"17.777778 -1\"", "time=\"nope\" value=\"17.777778 -1\"", [2.0, 3.0]),
        ("value=\"35.555556 -2\"", "value=\"35.555556 bad\"", [1.0, 3.0]),
        ("value=\"53.333333 -3\"", "value=\"53.333333\"", [1.0, 2.0]),
    ];
    for (good, bad, kept) in cases {
        assert!(text.contains(good), "{good}");
        let (xs, ys, warnings) = keys(&text.replace(good, bad));
        assert_eq!((xs.len(), ys), (2, kept.to_vec()), "{bad}");
        assert!(warnings.contains("1 position keyframe could not be read and was skipped"), "{warnings}");
    }
}

/// A centred transition of odd length without a recorded cut point (as Final Cut Pro 7 and
/// Resolve write them): the outgoing clip ends where the incoming one starts.
#[test]
fn an_odd_transition_without_a_cut_point_leaves_no_gap_between_its_clips() {
    let text = file(&export(&common::synthetic(), &["xmeml"]), ".xml").to_string();
    let start = text.find("<transitionitem>").expect("a transition");
    let end = start + text[start..].find("</transitionitem>").unwrap();
    let item = &text[start..end];
    assert!(item.contains("<start>42</start>") && item.contains("<end>54</end>"), "{item}");
    let cut = item.lines().find(|l| l.contains("cutPointTicks")).unwrap();
    let odd = item.replace(cut, "").replace("<end>54</end>", "<end>53</end>");
    let gaps = |xml: &str| -> Vec<i64> {
        let timeline = import_with("cut.xml", xml, json!({}));
        let mut clips: Vec<&Value> = timeline["clips"].as_array().unwrap().iter().collect();
        clips.sort_by(|a, b| {
            (a["track"].as_i64(), a["start"].as_f64().map(f64::to_bits))
                .cmp(&(b["track"].as_i64(), b["start"].as_f64().map(f64::to_bits)))
        });
        let mut found = Vec::new();
        for pair in clips.windows(2) {
            if pair[0]["track"] == pair[1]["track"] {
                let gap = pair[1]["start"].as_f64().unwrap()
                    - pair[0]["start"].as_f64().unwrap()
                    - pair[0]["duration"].as_f64().unwrap();
                if gap.abs() > 1e-9 {
                    found.push((gap * 1e6).round() as i64);
                }
            }
        }
        found
    };
    assert_eq!(gaps(&text.replace(item, &odd)), gaps(&text));
}
