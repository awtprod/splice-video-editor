//! Opening, migrating and saving: reference projects round-trip, unknown fields survive,
//! off-grid values are reported, the native format round-trips exactly, and float rates map to
//! exact ones.

use serde_json::{Value, json};
use splice_model::migrate::{ImportOptions, export_reference, import_reference, open_any, open_native, save_native};
use splice_model::{Code, FrameRate, Time};

fn project(fps: f64) -> Value {
    let f = |n: f64| n / fps;
    json!({
        "name": "Round trip", "width": 1920, "height": 1080, "fps": fps, "startTimecode": 0,
        "futureProjectSetting": {"from": "a newer build"},
        "media": [
            {"id": "m", "name": "M", "src": "m.mp4", "type": "video", "duration": 20.002, "audioChannels": 2,
             "probe": {"codec": "h264"}, "sourceMarks": {"in": f(10.0)}},
            {"id": "s", "name": "S", "src": "s.wav", "type": "audio", "duration": 30}
        ],
        "clips": [
            {"id": "v", "mediaId": "m", "type": "video", "track": 1, "start": f(12.0), "duration": f(48.0), "in": f(3.0),
             "title": "", "volume": 100, "transition": "dissolve", "transitionDuration": 0.5, "linkGroup": "g",
             "color": {"brightness": 100, "contrast": 100, "saturation": 100, "hdrMode": "pq"},
             "keyframes": {"opacity": [{"time": 0, "value": 100}, {"time": f(10.0), "value": 0, "interp": "easeIn"}]},
             "newClipFeature": [1, 2, 3]},
            {"id": "a", "mediaId": "m", "type": "audio", "track": -1, "start": f(12.0), "duration": f(48.0), "in": f(3.0),
             "linkGroup": "g", "volume": "loud"},
            {"id": "t", "mediaId": null, "type": "title", "track": 3, "start": 0, "duration": f(25.0), "in": 0, "title": "Hi"}
        ],
        "markers": [{"id": "k", "name": "Note", "time": f(7.0), "color": "red"}],
        "marks": {"in": f(5.0), "out": f(30.0)}
    })
}

fn close(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => (x.as_f64().unwrap() - y.as_f64().unwrap()).abs() < 1e-9,
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| close(v, w)))
        }
        (Value::Array(x), Value::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(v, w)| close(v, w)),
        _ => a == b,
    }
}

#[test]
fn reference_projects_round_trip_with_unknown_fields() {
    for fps in [25.0, 23.976, 30000.0 / 1001.0, 59.94, 24.0, 50.0] {
        let original = project(fps);
        let imported = import_reference(&original, ImportOptions::default()).expect("valid");
        assert!(imported.report.is_clean(), "{fps}: {:?}", imported.report);
        let exported = export_reference(&imported.project);
        assert!(close(&original, &exported), "{fps}: export differs\n{original}\n{exported}");
        // Unknown fields and wrongly typed known ones survive untouched.
        assert_eq!(exported["futureProjectSetting"], json!({"from": "a newer build"}));
        assert_eq!(exported["clips"][0]["newClipFeature"], json!([1, 2, 3]));
        assert_eq!(exported["clips"][1]["volume"], json!("loud"));
        assert_eq!(exported["clips"][2]["mediaId"], Value::Null);
        assert_eq!(exported["media"][0]["probe"], json!({"codec": "h264"}));
    }
}

#[test]
fn ntsc_frames_become_exact() {
    let imported = import_reference(&project(23.976), ImportOptions::default()).unwrap();
    let p = &imported.project;
    assert_eq!(p.frame_rate, FrameRate::FPS_23_976);
    let v = p.clip("v").unwrap();
    assert_eq!(v.start, FrameRate::FPS_23_976.frames(12));
    assert_eq!(v.start, Time::from_ratio(12 * 1001, 24000).unwrap());
    assert_eq!(v.duration.ticks(), 48 * 2_942_940);
    let df = import_reference(&project(30000.0 / 1001.0), ImportOptions::default()).unwrap().project;
    assert_eq!(df.frame_rate, FrameRate::FPS_29_97);
    assert!(df.uses_drop_frame());
}

#[test]
fn off_grid_values_are_reported_not_hidden() {
    let mut p = project(25.0);
    p["clips"][0]["start"] = json!(0.4801); // 12.0025 frames
    p["clips"][1]["start"] = json!(0.4801); // sound: allowed between frames, onto the sample grid
    p["markers"][0]["time"] = json!(1.013);
    let imported = import_reference(&p, ImportOptions::default()).unwrap();
    let paths: Vec<&str> = imported.report.off_grid.iter().map(|o| o.path.as_str()).collect();
    assert_eq!(paths, vec!["clips[v].start", "clips[a].start", "markers[0].time"]);
    assert_eq!(imported.report.off_grid[0].grid, "frame");
    assert_eq!(imported.report.off_grid[0].snapped, FrameRate::whole(25).unwrap().frames(12));
    assert_eq!(imported.report.off_grid[1].grid, "sample");
    assert_eq!(imported.project.clip("a").unwrap().start.to_samples(48_000), Some(23_045));
}

#[test]
fn native_format_round_trips_exactly() {
    let imported = import_reference(&project(23.976), ImportOptions::default()).unwrap();
    let text = save_native(&imported.project);
    let value: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(value["schemaVersion"], 1);
    assert_eq!(value["frameRate"], "24000/1001");
    assert_eq!(value["clips"][0]["start"], "1001/2000");
    assert_eq!(value["clips"][0]["newClipFeature"], json!([1, 2, 3]));
    let reopened = open_native(&text).unwrap();
    assert_eq!(reopened, imported.project);
    assert_eq!(open_any(&text).unwrap().project, imported.project);
    let newer = text.replacen("\"schemaVersion\": 1", "\"schemaVersion\": 99", 1);
    assert_eq!(open_native(&newer).unwrap_err().code, Code::Unreadable);
}

#[test]
fn opening_validates_like_the_reference() {
    let mut p = project(25.0);
    p["clips"][0]["duration"] = json!(0);
    let error = import_reference(&p, ImportOptions::default()).unwrap_err();
    assert_eq!(error.code, Code::InvalidClip);
    assert_eq!(error.message, "This project file has an invalid clip.");
    // A start timecode stored as text by older builds is converted, as the reference does.
    let mut p = project(30000.0 / 1001.0);
    p["startTimecode"] = json!("01:00:00;00");
    let opened = import_reference(&p, ImportOptions::default()).unwrap().project;
    assert_eq!(opened.start_timecode, Some(107_892));
    assert_eq!(opened.drop_frame, Some(true));
    assert_eq!(opened.timecode().label(Time::ZERO), "01:00:00;00");
    // Old title-lane controls fold into the video track.
    let mut p = project(25.0);
    p["trackState"] = json!({"title:3": {"locked": true}});
    let opened = import_reference(&p, ImportOptions::default()).unwrap().project;
    let states = opened.track_state.unwrap();
    assert!(!states.contains_key("title:3"));
    assert_eq!(states["video:3"].locked, Some(true));
}

#[test]
fn rich_sequence_markers_and_clip_markers() {
    let mut p = project(25.0);
    p["markers"] =
        json!([{"id": "k", "name": "Check", "time": 0.28, "color": "red", "note": "focus", "duration": 0.96}]);
    p["clips"][0]["markers"] = json!([{"id": "c", "name": "Beat", "time": 3.21, "color": "blue"}]);
    let imported = import_reference(&p, ImportOptions::default()).unwrap();
    assert!(imported.report.is_clean(), "clip markers are source times: {:?}", imported.report);
    let m = &imported.project.markers.as_ref().unwrap()[0];
    assert_eq!((m.color.as_deref(), m.note.as_deref()), (Some("red"), Some("focus")));
    assert_eq!(m.duration, Some(FrameRate::whole(25).unwrap().frames(24)));
    let clip_marker = &imported.project.clip("v").unwrap().markers.as_ref().unwrap()[0];
    assert_eq!(clip_marker.time, Time::from_secs_f64(3.21).unwrap());
    assert!(close(&p, &export_reference(&imported.project)));
    for (field, value, message) in [
        ("markers", json!([{"name": "x".repeat(501), "time": 0}]), "This project file has invalid markers."),
        ("markers", json!([{"name": "x", "time": 0, "duration": -1}]), "This project file has invalid markers."),
        ("markers", json!([{"name": "x", "time": 86_401}]), "This project file has invalid markers."),
    ] {
        let mut bad = project(25.0);
        bad[field] = value;
        assert_eq!(import_reference(&bad, ImportOptions::default()).unwrap_err().message, message);
    }
    let mut bad = project(25.0);
    bad["clips"][0]["markers"] = json!([{"name": "x", "time": 0, "note": 5}]);
    assert_eq!(
        import_reference(&bad, ImportOptions::default()).unwrap_err().message,
        "This project file has an invalid clip."
    );
}
