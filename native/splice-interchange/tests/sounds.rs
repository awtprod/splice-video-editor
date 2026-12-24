//! The transition a sound comes in with, in every interchange format: a linked sound follows its
//! picture's in Splice, so the formats, which only know a clip's own, must be given it.

mod common;

use serde_json::{Value, json};
use splice_audio::follow::sounds_in;
use splice_interchange::api::{self, Content};
use splice_interchange::media::MediaRoots;

use common::at;

const TITLE: &str = "A001_C002_tc2h.mov (A1 at 01:00:02:00)";

/// Two cameras end to end, each a picture on V1 with its linked sound on A1; `picture` and
/// `sound` are the second one's settings.
fn pairs(picture: Value, sound: Value) -> Value {
    let mut project = common::synthetic();
    let clip = |id: &str, media: &str, kind: &str, start: i64, source: i64, extra: &Value| {
        let mut c = json!({"id": id, "mediaId": media, "type": kind, "track": if kind == "audio" { -1 } else { 1 },
            "start": at(start), "duration": at(start + 48) - at(start), "in": at(source), "title": "", "volume": 100,
            "transition": "none", "embeddedAudio": false, "linkGroup": media});
        c.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        c
    };
    let none = json!({});
    project["clips"] = json!([
        clip("v1", "camera_a", "video", 0, 24, &none),
        clip("a1", "camera_a", "audio", 0, 24, &none),
        clip("v2", "camera_b", "video", 48, 48, &picture),
        clip("a2", "camera_b", "audio", 48, 48, &sound),
    ]);
    project["markers"] = json!([]);
    project
}

fn with(style: &str, frames: i64, before: i64) -> Value {
    json!({"transition": style, "transitionDuration": at(frames), "transitionBefore": at(before)})
}

/// The four files (FCPXML, FCP 7 XML, OTIO, the sound EDL) and the report.
fn export(project: &Value) -> ([String; 4], String) {
    let roots = MediaRoots::default();
    let options = json!({"formats": ["fcpxml", "xmeml", "otio", "edl"], "unknownTimecode": "zero", "audioEdl": true});
    let exported = api::export_timeline(project, &options, &common::env(&roots)).expect("exports");
    let file = |wanted: &dyn Fn(&str) -> bool| match exported.files.iter().find(|(name, _)| wanted(name)) {
        Some((_, Content::Text(t))) => t.clone(),
        _ => panic!("missing among {:?}", exported.files.iter().map(|f| &f.0).collect::<Vec<_>>()),
    };
    let files = [
        file(&|n| n.ends_with(".fcpxml")),
        file(&|n| n.ends_with(".xml")),
        file(&|n| n.ends_with(".otio")),
        file(&|n| n.contains("-A") && n.ends_with(".edl")),
    ];
    (files, exported.report)
}

/// How many crossfades of sound each of the four files holds (FCP 7 XML has one per channel).
const ONE: [usize; 4] = [1, 2, 1, 1];

fn crossfades(files: &[String; 4]) -> [usize; 4] {
    let otio: Value = serde_json::from_str(&files[2]).expect("OTIO JSON");
    let tracks = otio["tracks"]["children"].as_array().unwrap().iter().filter(|t| t["kind"] == "Audio");
    [
        files[0].matches("<transition name=\"Audio Crossfade\"").count(),
        files[1].matches("<effectid>KGAudioTransCrossFade").count(),
        tracks.flat_map(|t| t["children"].as_array().unwrap()).filter(|c| c["OTIO_SCHEMA"] == "Transition.1").count(),
        files[3].lines().filter(|l| l.contains(" D    ")).count(),
    ]
}

/// (Frames, of them before the cut) of the second sound's transition in each file, opened again.
fn reopened(files: &[String; 4]) -> Vec<Option<(i64, i64)>> {
    let roots = MediaRoots::default();
    let frames = |v: &Value| (v.as_f64().unwrap_or(0.0) * 24000.0 / 1001.0).round() as i64;
    ["t.fcpxml", "t.xml", "t.otio"]
        .iter()
        .zip(files)
        .map(|(name, text)| {
            let p = api::import_timeline(name, text, &json!({"fps": "24000/1001"}), &common::env(&roots)).unwrap();
            let clips = p["clips"].as_array().unwrap();
            let sounds: Vec<&Value> = clips.iter().filter(|c| c["type"] == "audio").collect();
            assert_eq!(sounds.len(), 2, "{name}: {sounds:#?}");
            let second = sounds.iter().find(|c| frames(&c["start"]) == 48).expect("the second sound");
            (second["transition"] == "dissolve")
                .then(|| (frames(&second["transitionDuration"]), frames(&second["transitionBefore"])))
        })
        .collect()
}

#[test]
fn a_sound_that_follows_its_picture_carries_the_crossfade_in_every_format() {
    for style in ["dissolve", "wipe"] {
        for (frames, before) in [(12, 6), (12, 0), (12, 12), (15, 4)] {
            let (files, report) = export(&pairs(with(style, frames, before), json!({})));
            assert_eq!(crossfades(&files), ONE, "{style} {frames} {before}\n{}", files[3]);
            assert_eq!(reopened(&files), [Some((frames, before)); 3], "{style}");
            // (In FCPXML both sounds are on their lane: a crossfade needs the one it comes from.)
            assert_eq!(files[0].matches("<asset-clip ").count(), 4);
            assert!(files[3].contains(&format!(" D    {frames:03} ")), "{}", files[3]);
            assert!(!report.contains("sound transition"), "{report}");
            // Exactly as with a dissolve of its own.
            assert_eq!(files, export(&pairs(with(style, frames, before), with("dissolve", frames, before))).0);
        }
    }
    // Without a transition there is none, and the linked pairs stay one clip each in FCPXML.
    let (files, _) = export(&pairs(json!({}), json!({})));
    assert_eq!(crossfades(&files), [0; 4]);
    assert_eq!(files[0].matches("<asset-clip ").count(), 2);
}

/// Whether Splice cuts to the second sound, following its picture or not, when it opens each of
/// the three files again.
fn cuts_again(files: &[String; 4]) -> [bool; 3] {
    let roots = MediaRoots::default();
    [("t.fcpxml", 0), ("t.xml", 1), ("t.otio", 2)].map(|(name, n)| {
        let options = json!({"fps": "24000/1001"});
        let p = api::import_timeline(name, &files[n], &options, &common::env(&roots)).unwrap();
        let clips = p["clips"].as_array().unwrap();
        let sounds: Vec<bool> = clips.iter().map(|c| c["type"] == "audio").collect();
        assert_eq!(sounds.iter().filter(|s| **s).count(), 2, "{name}");
        let heard = sounds_in(clips, 24000.0 / 1001.0);
        heard.iter().zip(sounds).all(|(h, sound)| !sound || h.is_none())
    })
}

#[test]
fn a_dip_of_the_sound_is_a_cut_and_listed_in_the_report() {
    let told = |to: &str| json!({"audioTransition": to});
    for (picture, sound) in [
        (with("fade", 12, 6), json!({})),
        (with("dissolve", 12, 6), told("dip")),
        // Its own, as the menu's "Sound dip" sets it.
        (json!({}), with("fade", 12, 6)),
        (json!({}), with("fade", 12, 0)),
        (with("dissolve", 12, 6), with("fade", 12, 6)),
    ] {
        let (files, report) = export(&pairs(picture.clone(), sound.clone()));
        assert_eq!(crossfades(&files), [0; 4], "{picture} {sound}");
        assert!(report.contains(&format!("{TITLE}: its sound dips out and in again")), "{report}");
        assert_eq!(cuts_again(&files), [true; 3], "{picture} {sound}");
    }
    for style in ["fade", "dissolve", "wipe"] {
        let (files, report) = export(&pairs(with(style, 12, 6), told("cut")));
        assert_eq!(crossfades(&files), [0; 4], "{style}");
        assert_eq!(cuts_again(&files), [true; 3], "{style}");
        // (In FCPXML the sounds are not in the pictures' A/V clips, which cross.)
        assert_eq!(files[0].matches("<asset-clip ").count(), 4, "{style}");
        assert!(!report.contains("sound transition"), "a cut is what it is: {report}");
        let (files, report) = export(&pairs(with(style, 12, 6), told("crossfade")));
        assert_eq!((crossfades(&files), reopened(&files)), (ONE, vec![Some((12, 6)); 3]), "{style}");
        assert!(!report.contains("sound transition"), "{report}");
    }
}

#[test]
fn a_hidden_pictures_camera_sound_keeps_its_crossfade_and_lists_its_dip() {
    let hidden = |style: &str| {
        let mut p = pairs(with(style, 12, 6), json!({}));
        p["clips"].as_array_mut().unwrap().retain(|c| c["type"] == "video");
        for c in p["clips"].as_array_mut().unwrap() {
            c.as_object_mut().unwrap().remove("embeddedAudio");
        }
        p["trackState"] = json!({"video:1": {"hidden": true}});
        export(&p)
    };
    for style in ["dissolve", "wipe"] {
        assert_eq!(crossfades(&hidden(style).0), ONE, "{style}");
    }
    let (files, report) = hidden("fade");
    assert_eq!(crossfades(&files), [0; 4]);
    assert!(report.contains("its sound dips out and in again"), "{report}");
}

#[test]
fn a_dip_no_sound_leads_up_to_is_a_fade_in_in_every_format() {
    // The second pair alone, after two seconds of nothing or at the start.
    let alone = |start: i64, picture: Value, sound: Value| {
        let mut p = pairs(picture, sound);
        let clips = p["clips"].as_array_mut().unwrap();
        clips.drain(..2);
        clips.iter_mut().for_each(|c| c["start"] = json!(at(start)));
        export(&p)
    };
    for start in [48, 0] {
        // As a crossfade of the sound with the same part after the cut, picture and all.
        let (want, _) = alone(start, with("fade", 12, 6), with("dissolve", 6, 0));
        assert_eq!(crossfades(&want), ONE);
        for (picture, sound) in [
            (with("fade", 12, 6), json!({})),
            (with("fade", 12, 6), with("fade", 12, 6)),
            (with("fade", 12, 6), json!({"audioTransition": "dip"})),
        ] {
            let (files, report) = alone(start, picture, sound.clone());
            assert_eq!(files, want, "at {start}: {sound}");
            assert!(!report.contains("its sound dips"), "{report}");
        }
    }
}
