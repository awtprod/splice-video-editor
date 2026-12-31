//! Shared fixtures: synthetic projects (no real media) and their exported files.
#![allow(dead_code)]

use std::collections::BTreeMap;

use serde_json::{Value, json};
use splice_interchange::api::{self, Content, Env};
use splice_interchange::media::{MediaRoots, NoProbe};

static NO_PROBE: NoProbe = NoProbe;

/// An environment that never touches files: no media folders, no probing.
pub fn env(roots: &MediaRoots) -> Env<'_> {
    Env { roots, prober: &NO_PROBE, written: Some("2026-01-01 00:00".into()) }
}

/// Seconds of `frames` at 24000/1001, as the float Splice stores.
pub fn at(frames: i64) -> f64 {
    frames as f64 * 1001.0 / 24000.0
}

fn media(key: &str, name: &str, kind: &str, rate: &str, timecode: &str) -> Value {
    json!({"id": key, "name": name, "src": "", "type": kind, "duration": 12, "path": name,
           "sourcePath": format!("/fuzz/card/{name}"), "rate": rate, "timecode": timecode, "audioStreams": 1,
           "audioChannels": 2, "width": 64, "height": 36, "sampleRate": 48000, "timeReference": null})
}

/// The reference's `synthetic_project` (tests/interchange_fixtures.py) with metadata on record
/// instead of probed files: a 23.976 timeline touching every interchange feature.
pub fn synthetic() -> Value {
    let clip = |id: &str, key: &str, start: i64, length: i64, source_in: f64, track: i64, kind: &str, extra: Value| {
        let mut c = json!({"id": id, "mediaId": key, "type": kind, "track": track, "start": at(start),
                           "duration": at(start + length) - at(start), "in": source_in, "title": "",
                           "color": {"brightness": 100, "contrast": 100, "saturation": 100}, "volume": 100, "transition": "none"});
        for (k, v) in extra.as_object().unwrap() {
            c[k] = v.clone();
        }
        c
    };
    let clips = vec![
        clip("v1-a", "camera_a", 0, 48, 0.0, 1, "video", json!({})),
        clip(
            "v1-b",
            "camera_b",
            48,
            48,
            at(24),
            1,
            "video",
            json!({"transition": "dissolve", "transitionDuration": at(12), "transitionBefore": at(6)}),
        ),
        clip("v1-slow", "camera_a", 120, 48, at(24), 1, "video", json!({"speed": 0.5})),
        clip("v1-fast", "camera_b", 168, 24, 0.0, 1, "video", json!({"speed": 2})),
        clip("v1-back", "camera_a", 192, 24, at(12), 1, "video", json!({"reverse": true})),
        clip(
            "v2-drop",
            "drop",
            24,
            48,
            6.0 * 1001.0 / 30000.0,
            2,
            "video",
            json!({"opacity": 50, "transform": {"x": 10, "y": -5, "scale": 80, "rotation": 0},
             "keyframes": {"opacity": [{"time": 0, "value": 20}, {"time": at(24), "value": 50}]}}),
        ),
        clip("v2-off", "plain", 80, 20, 1.0, 2, "video", json!({"enabled": false})),
        clip("v3-pic", "camera_a", 216, 48, at(48), 3, "video", json!({"embeddedAudio": false, "linkGroup": "jcut"})),
        clip("a1-snd", "camera_a", 204, 60, at(36), -1, "audio", json!({"linkGroup": "jcut"})),
        clip(
            "a2-tone",
            "tone",
            0,
            120,
            0.0,
            -2,
            "audio",
            json!({"volume": 70, "fadeIn": at(12), "fadeOut": at(24),
             "keyframes": {"volume": [{"time": at(24), "value": 70}, {"time": at(48), "value": 35}]}}),
        ),
        clip(
            "a2-tone2",
            "tone",
            120,
            80,
            at(120),
            -2,
            "audio",
            json!({"transition": "dissolve", "transitionDuration": at(12)}),
        ),
        json!({"id": "title", "mediaId": null, "type": "title", "track": 4, "start": at(0), "duration": at(48), "in": 0,
               "title": "SYNTHETIC TURNOVER", "color": {}, "volume": 100, "transition": "none"}),
    ];
    json!({"name": "Synthetic 23976 turnover", "width": 1920, "height": 1080, "fps": 24000.0 / 1001.0,
           "media": [media("camera_a", "A001_C001_tc1h.mov", "video", "24000/1001", "01:00:00:00"),
                     media("camera_b", "A001_C002_tc2h.mov", "video", "24000/1001", "02:00:00:00"),
                     media("drop", "B001_C001_df.mov", "video", "30000/1001", "00:59:59;28"),
                     media("plain", "plain_25.mp4", "video", "25", "00:00:00:00"),
                     media("tone", "room_tone.wav", "audio", "", "")],
           "clips": clips,
           "markers": [{"id": "mk1", "name": "Picture lock note", "time": at(30)}, {"id": "mk2", "name": "Music in", "time": at(130)}],
           "duration": at(264)})
}

/// `(kind, file name, text)` of each format exported from [`synthetic`].
pub fn seed_files(env: &Env<'_>) -> Vec<(String, String, String)> {
    let exported = api::export_timeline(
        &synthetic(),
        &json!({"formats": ["fcpxml", "edl", "otio", "xmeml"], "unknownTimecode": "zero"}),
        env,
    )
    .expect("the synthetic project exports");
    let pick = |suffix: &str| -> String {
        exported
            .files
            .iter()
            .find(|(name, _)| name.ends_with(suffix))
            .map(|(_, content)| match content {
                Content::Text(t) => t.clone(),
                Content::Binary(_) => String::new(),
            })
            .unwrap_or_else(|| panic!("no {suffix} file"))
    };
    vec![
        ("fcpxml".into(), "fuzz.fcpxml".into(), pick(".fcpxml")),
        ("xmeml".into(), "fuzz.xml".into(), pick(".xml")),
        ("edl".into(), "fuzz.edl".into(), pick("-V1.edl")),
        ("otio".into(), "fuzz.otio".into(), pick(".otio")),
    ]
}

/// Counts one outcome.
pub fn bump(counts: &mut BTreeMap<String, usize>, key: String) {
    *counts.entry(key).or_insert(0) += 1;
}
