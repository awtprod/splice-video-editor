//! Opening, migrating and saving: reference projects round-trip, unknown fields survive,
//! off-grid values are reported, the native format round-trips exactly, and float rates map to
//! exact ones.

use serde_json::{Value, json};
use splice_model::migrate::{
    ImportOptions, export_reference, import_reference, is_newer, open_any, open_native, save_native,
};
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
             "linkGroup": "g", "opacity": "half"},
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
    // Rates whose stored float is exactly the rational Splice reads them as round-trip unchanged.
    for fps in [25.0, 24000.0 / 1001.0, 30000.0 / 1001.0, 60000.0 / 1001.0, 24.0, 50.0] {
        let original = project(fps);
        let imported = import_reference(&original, ImportOptions::default()).expect("valid");
        assert!(imported.report.is_clean(), "{fps}: {:?}", imported.report);
        let exported = export_reference(&imported.project);
        assert!(close(&original, &exported), "{fps}: export differs\n{original}\n{exported}");
        // Unknown fields and wrongly typed known ones survive untouched.
        assert_eq!(exported["futureProjectSetting"], json!({"from": "a newer build"}));
        assert_eq!(exported["clips"][0]["newClipFeature"], json!([1, 2, 3]));
        assert_eq!(exported["clips"][1]["opacity"], json!("half"));
        assert_eq!(exported["clips"][2]["mediaId"], Value::Null);
        assert_eq!(exported["media"][0]["probe"], json!({"codec": "h264"}));
        // And through the native format.
        let text = save_native(&imported.project);
        assert_eq!(open_native(&text).unwrap(), imported.project);
    }
}

#[test]
fn literal_ntsc_rates_are_read_as_their_exact_rationals() {
    for (fps, rate) in [(23.976, FrameRate::FPS_23_976), (29.97, FrameRate::FPS_29_97), (59.94, FrameRate::FPS_59_94)] {
        let imported = import_reference(&project(fps), ImportOptions::default()).unwrap();
        assert_eq!(imported.project.frame_rate, rate);
        assert_eq!(imported.report.reference_fps, Some(fps));
        assert!(imported.report.notes.iter().any(|n| n.contains(&format!("fps {fps} was read as exactly {rate}"))));
        // Frame k keeps its number: 12 frames stored as 12 / 23.976 is exactly frame 12.
        assert_eq!(imported.project.clip("v").unwrap().start, rate.frames(12));
        let exported = export_reference(&imported.project);
        assert_eq!(exported["fps"], json!(rate.as_f64()));
    }
}

#[test]
fn ntsc_frames_become_exact() {
    let imported = import_reference(&project(24000.0 / 1001.0), ImportOptions::default()).unwrap();
    let p = &imported.project;
    assert_eq!(p.frame_rate, FrameRate::FPS_23_976);
    let v = p.clip("v").unwrap();
    assert_eq!(v.start, FrameRate::FPS_23_976.frames(12));
    assert_eq!(v.start, Time::from_ratio(12 * 1001, 24000).unwrap());
    assert_eq!(v.duration.ticks(), 48 * 11_771_760);
    let df = import_reference(&project(30000.0 / 1001.0), ImportOptions::default()).unwrap().project;
    assert_eq!(df.frame_rate, FrameRate::FPS_29_97);
    assert!(df.uses_drop_frame());
}

#[test]
fn off_grid_values_are_reported_not_hidden() {
    let mut p = project(25.0);
    p["clips"][0]["start"] = json!(0.4801); // 12.0025 frames
    p["clips"][1]["start"] = json!(0.4801); // sound may sit between frames: kept exact
    p["markers"][0]["time"] = json!(1.013); // a marker label: kept exact
    let imported = import_reference(&p, ImportOptions::default()).unwrap();
    let paths: Vec<&str> = imported.report.off_grid.iter().map(|o| o.path.as_str()).collect();
    assert_eq!(paths, vec!["clips[v].start"]);
    assert_eq!(imported.report.off_grid[0].snapped, FrameRate::whole(25).unwrap().frames(12));
    let a = imported.project.clip("a").unwrap();
    assert_eq!(a.start, Time::from_secs_f64(0.4801).unwrap());
    // The sound's end stays where it was (0.4801 + 48 frames), so its length absorbs the start.
    assert_eq!(a.start + a.duration, Time::from_secs_f64(0.4801 + 48.0 / 25.0).unwrap());
    assert_eq!(imported.project.markers.as_ref().unwrap()[0].time, Time::from_secs_f64(1.013).unwrap());
}

#[test]
fn long_timelines_neither_snap_silently_nor_drift() {
    for fps in [30000.0 / 1001.0, 60000.0 / 1001.0, 25.0] {
        let rate = FrameRate::from_fps(fps).unwrap();
        for hours in [1.0, 5.0, 20.0] {
            let frame = (hours * 3600.0 * fps).round();
            let on_frame = frame / fps;
            let mut p = project(fps);
            // Synced sound 7 samples after a frame: kept exactly 7 samples after it.
            p["clips"][1]["start"] = json!(on_frame + 7.0 / 48_000.0);
            p["clips"][1].as_object_mut().unwrap().remove("linkGroup");
            p["clips"][0].as_object_mut().unwrap().remove("linkGroup");
            // A picture clip 0.4 frame off its grid: reported at every length.
            p["clips"][0]["start"] = json!(on_frame + 300.4 / fps);
            let imported = import_reference(&p, ImportOptions::default()).unwrap();
            let sound = imported.project.clip("a").unwrap();
            let moved = sound.start - rate.frames(frame as i64);
            let samples = moved.as_secs_f64() * 48_000.0;
            assert!((samples - 7.0).abs() < 1e-3, "{fps} fps, {hours} h: the sound moved to {samples} samples");
            let reported: Vec<&str> = imported.report.off_grid.iter().map(|o| o.path.as_str()).collect();
            assert_eq!(reported, vec!["clips[v].start"], "{fps} fps, {hours} h: {reported:?}");
            assert!((imported.report.off_grid[0].off - 0.4).abs() < 1e-3);
        }
    }
}

#[test]
fn native_format_round_trips_exactly() {
    let imported = import_reference(&project(24000.0 / 1001.0), ImportOptions::default()).unwrap();
    let text = save_native(&imported.project);
    let value: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(value["schemaVersion"], 2);
    assert_eq!(value["frameRate"], "24000/1001");
    assert!(value.get("fps").is_none(), "one source of truth for the rate");
    assert_eq!(value["clips"][0]["start"], "1001/2000");
    assert_eq!(value["clips"][0]["newClipFeature"], json!([1, 2, 3]));
    let reopened = open_native(&text).unwrap();
    assert_eq!(reopened, imported.project);
    assert_eq!(open_any(&text).unwrap().project, imported.project);
}

#[test]
fn native_versions_and_the_migration_chain() {
    let imported = import_reference(&project(25.0), ImportOptions::default()).unwrap();
    let mut value: Value = serde_json::from_str(&save_native(&imported.project)).unwrap();
    let with = |v: &Value, version: Value| {
        let mut v = v.clone();
        v["schemaVersion"] = version;
        v.to_string()
    };
    // A version 1 file (which also stored the float rate) opens under version 2.
    value["fps"] = json!(25);
    assert_eq!(open_native(&with(&value, json!(1))).unwrap(), imported.project);
    for (version, message) in [
        (json!(0), "schemaVersion 0 is not a project format (formats start at 1)."),
        (json!(4_294_967_297u64), "schemaVersion 4294967297 is not a project format number."),
        (json!(1.5), "schemaVersion 1.5 is not a project format number."),
        (json!("1"), "schemaVersion \"1\" is not a project format number."),
    ] {
        let error = open_native(&with(&value, version)).unwrap_err();
        assert_eq!((error.code, error.message.as_str()), (Code::Unreadable, message));
    }
    let error = open_native(&with(&value, json!(3))).unwrap_err();
    assert_eq!(error.code, Code::NewerProject);
    assert_eq!(error.message, "This project was saved by a newer Splice (format 3). Update Splice to open it.");
    // A reference-shaped file with a stray schemaVersion is read as a reference project, and says so.
    let mut reference = project(25.0);
    reference["schemaVersion"] = json!(7);
    let imported = import_reference(&reference, ImportOptions::default()).unwrap();
    assert!(imported.report.notes.iter().any(|n| n.contains("schemaVersion 7 was ignored")));
}

#[test]
fn native_files_are_validated_on_every_open() {
    let imported = import_reference(&project(25.0), ImportOptions::default()).unwrap();
    let good: Value = serde_json::from_str(&save_native(&imported.project)).unwrap();
    let broken = |edit: &dyn Fn(&mut Value)| {
        let mut v = good.clone();
        edit(&mut v);
        open_native(&v.to_string()).unwrap_err()
    };
    assert_eq!(broken(&|v| v["clips"][0]["duration"] = json!("-5")).code, Code::InvalidClipDuration);
    assert_eq!(broken(&|v| v["clips"][0]["mediaId"] = json!("nope")).code, Code::ClipMediaMissing);
    assert_eq!(broken(&|v| v["clips"][2]["track"] = json!(0)).code, Code::UnsupportedTrack);
    assert_eq!(broken(&|v| v["frameRate"] = json!("-3")).code, Code::Unreadable);
    let overlap = broken(&|v| v["clips"][2]["track"] = json!(1)); // the title onto V1, over clip v
    assert_eq!(overlap.code, Code::Overlap, "{overlap}");
    let off_grid = broken(&|v| v["clips"][0]["start"] = json!("1/1000"));
    assert_eq!(off_grid.code, Code::OffGrid);
    assert_eq!(off_grid.context.clip.as_deref(), Some("v"));
    assert!(open_any(&good.to_string()).is_ok());
}

#[test]
fn opening_validates_like_the_reference() {
    let mut p = project(25.0);
    p["clips"][0]["duration"] = json!(0);
    let error = import_reference(&p, ImportOptions::default()).unwrap_err();
    assert_eq!(error.code, Code::InvalidClipDuration);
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

/// Only a validated project can be edited: `ValidProject::check` runs the full validation, so a
/// project changed through its public fields (here two clips given one id, and a picture moved
/// off the frame grid) has to pass it again.
#[test]
fn a_valid_project_is_checked_in_full() {
    let imported = import_reference(&project(25.0), ImportOptions::default()).expect("valid");
    let valid = imported.clone().valid().expect("valid");
    assert_eq!(*valid, imported.project);
    let mut twin = valid.to_project();
    let id = twin.clips[0].id.clone();
    twin.clips.make_mut(1).id = id;
    assert_eq!(splice_model::ValidProject::check(twin).unwrap_err().code, Code::DuplicateClipId);
    let mut off = valid.to_project();
    let i = off.clips.iter().position(|c| c.kind == splice_model::schema::ClipKind::Video).expect("a picture");
    off.clips.make_mut(i).start = Time::from_micros_approx(1_234);
    assert_eq!(splice_model::ValidProject::check(off).unwrap_err().code, Code::OffGrid);
    // The original is untouched.
    assert!(splice_model::ValidProject::check(valid.to_project()).is_ok());
}

/// Keyframed properties keep the file's order through migration, export and the native format
/// (the reference keeps an object's key order; an ordered map in place of a sorted one).
#[test]
fn keyframes_keep_their_key_order() {
    let mut v = project(25.0);
    v["clips"][0]["keyframes"] = json!({
        "x": [{"time": 0, "value": 0}], "opacity": [{"time": 0, "value": 100}], "brightness": [{"time": 0, "value": 1}]
    });
    let order = |k: &Value| k.as_object().expect("keyframes").keys().cloned().collect::<Vec<_>>();
    let wanted = vec!["x".to_owned(), "opacity".into(), "brightness".into()];
    let imported = import_reference(&v, ImportOptions::default()).expect("valid").project;
    assert_eq!(imported.clips[0].keyframes.as_ref().expect("keys").keys().cloned().collect::<Vec<_>>(), wanted);
    assert_eq!(order(&export_reference(&imported)["clips"][0]["keyframes"]), wanted);
    let native = open_native(&save_native(&imported)).expect("opens");
    assert_eq!(order(&export_reference(&native)["clips"][0]["keyframes"]), wanted);
}

/// A project stored at a literal float rate is rescaled uniformly: every timeline coordinate keeps
/// its position in frames, so a linked pair's offset (here 7 samples) is kept to within a tick at
/// 1, 5 and 20 hours, at all three literal rates and both sample rates; source coordinates (the
/// In point) stay in the file's seconds; the report gives the scale and the largest shift.
/// (Before, sound positions were kept in seconds while pictures kept their frame: at 20 h a
/// 7-sample offset became 3,463 samples.)
#[test]
fn literal_rates_rescale_the_timeline_uniformly() {
    for fps in [23.976f64, 29.97, 59.94] {
        for hz in [44_100.0f64, 48_000.0] {
            for hours in [1.0f64, 5.0, 20.0] {
                let frame = (hours * 3600.0 * fps).round();
                let picture = frame / fps;
                let sound = picture + 7.0 / hz;
                let v = json!({"name": "L", "width": 1920, "height": 1080, "fps": fps,
                    "media": [{"id": "m", "name": "m", "src": "m.mp4", "type": "video", "duration": 7200, "audioChannels": 2}],
                    "clips": [
                        {"id": "v", "mediaId": "m", "type": "video", "track": 1, "linkGroup": "g", "start": picture,
                         "duration": 48.0 / fps, "in": 1234.5, "fadeIn": 12.0 / fps},
                        {"id": "a", "mediaId": "m", "type": "audio", "track": -1, "linkGroup": "g", "start": sound,
                         "duration": 48.0 / fps, "in": 1234.5 + 7.0 / hz,
                         "keyframes": {"volume": [{"time": 0, "value": 100}, {"time": 24.0 / fps, "value": 50}]}}
                    ],
                    "markers": [{"id": "k", "name": "K", "time": picture + 3.0 / fps}]});
                let label = format!("{fps} fps, {hz} Hz, {hours} h");
                let imported = import_reference(&v, ImportOptions::default()).expect("valid");
                let rescale = imported.report.rescale.clone().expect("a rescale report");
                assert!((rescale.scale - 0.999999).abs() < 1e-12, "{label}: scale {}", rescale.scale);
                assert!(
                    (rescale.largest_shift.as_secs_f64() - (sound + 48.0 / fps) * 1e-6).abs() < 1e-6,
                    "{label}: largest shift {} at {}",
                    rescale.largest_shift,
                    rescale.at
                );
                let p = imported.valid().expect("valid");
                let rate = p.frame_rate;
                let (pic, snd) = (p.clip("v").expect("v"), p.clip("a").expect("a"));
                // Frames are kept: the picture at frame k, 48 frames long, the fade 12 frames.
                assert_eq!(pic.start, rate.frames(frame as i64), "{label}");
                assert_eq!(pic.duration, rate.frames(48), "{label}");
                assert_eq!(pic.fade_in, Some(rate.frames(12)), "{label}");
                assert_eq!(p.markers.as_ref().expect("markers")[0].time, rate.frames(frame as i64 + 3), "{label}");
                assert_eq!(snd.keyframes.as_ref().expect("keys")["volume"][1].time, rate.frames(24), "{label}");
                // The linked offset: 7 samples, times the scale, to within a tick.
                let offset = (snd.start - pic.start).ticks() as f64;
                let wanted = 7.0 / hz * 0.999999 * splice_model::time::TICKS_PER_SECOND as f64;
                assert!((offset - wanted).abs() <= 1.0, "{label}: offset {offset} ticks, wanted {wanted}");
                // The sound ends where its picture does, 48 frames on, to within a tick.
                assert!((snd.end() - (pic.end() + (snd.start - pic.start))).abs() <= Time::TICK, "{label}");
                // Source coordinates are the file's seconds, not rescaled.
                assert!((pic.source_in.as_secs_f64() - 1234.5).abs() < 1e-8, "{label}: in {}", pic.source_in);
            }
        }
    }
}

/// A picture the reference places to end exactly at 24:00:00 (its float start 0.41 frame off the
/// grid) stays within the 24-hour limit: rounding would carry it past, so it is snapped down and
/// the report says so; the migrated project opens again.
#[test]
fn a_clip_ending_at_24_hours_stays_within_them() {
    let fps = 30000.0 / 1001.0;
    let v = json!({"name": "Day", "width": 1920, "height": 1080, "fps": fps,
        "media": [{"id": "m", "name": "m", "src": "m.mp4", "type": "video", "duration": 90000}],
        "clips": [{"id": "c1", "mediaId": "m", "type": "video", "track": 1, "start": 86395.02836666667,
                   "duration": 4.971633333333333, "in": 0}]});
    let imported = import_reference(&v, ImportOptions::default()).expect("valid in the reference");
    assert!(imported.report.notes.iter().any(|n| n.contains("within 24 hours")), "{:?}", imported.report);
    let c = imported.project.clip("c1").expect("c1").clone();
    assert!(c.end() <= Time::from_secs(86_400), "ends at {}", c.end());
    let native = save_native(&imported.project);
    open_native(&native).expect("the migrated project opens again");
}

/// A saved project says which Splice wrote it. One that cannot be read is called damaged only when
/// no newer Splice made it: the next one to get something new says so.
#[test]
fn a_project_of_a_newer_splice_says_so() {
    let now = env!("CARGO_PKG_VERSION");
    let imported = import_reference(&project(25.0), ImportOptions::default()).unwrap();
    let text = save_native(&imported.project);
    let mut value: Value = serde_json::from_str(&text).unwrap();
    // (Since films stand upright with a mark, which is no part of the version.)
    assert_eq!(value["writtenBy"], [now, "+upright"].concat());
    // It is said of the file, and is no part of the project.
    let opened = open_native(&text).unwrap();
    assert_eq!(opened, imported.project);
    assert!(!opened.extra.contains_key("writtenBy"));

    // Readable: opened, whatever wrote it. Something this one does not know: said by whom.
    let mut by = |version: &str, motion: Value| {
        value["writtenBy"] = version.into();
        value["clips"][0]["transitionStyle"] = json!({"motion": motion});
        open_native(&value.to_string())
    };
    assert!(by("99.0.0", Value::Null).is_ok());
    assert!(!splice_model::migrate::is_newer(&[now, "+upright"].concat()));
    let error = by("99.0.0+upright", json!("teleport")).unwrap_err();
    assert_eq!(error.code, Code::NewerProject);
    let said = format!(
        "This project was made with a newer Splice (99.0.0) and uses something this one ({now}) does not have."
    );
    assert!(error.message.starts_with(&said), "{}", error.message);
    for older in [now, "0.1.0", "", "next"] {
        let error = by(older, json!("teleport")).unwrap_err();
        assert!(error.code != Code::NewerProject && !error.message.contains("newer"), "{older}: {}", error.message);
    }

    let (numbers, _) = now.split_once('-').unwrap_or((now, ""));
    let major: u64 = numbers.split('.').next().unwrap().parse().unwrap();
    assert!(is_newer(&format!("{}.0.0-alpha.1", major + 1)) && is_newer("99.0.0"));
    if now.contains('-') {
        assert!(is_newer(numbers) && is_newer(&format!("{numbers}-beta.1")) && is_newer(&format!("{now}.1")));
    }
    assert!(!is_newer(now) && !is_newer("0.0.1") && !is_newer("0.1.0-alpha.9") && !is_newer("1") && !is_newer("a.b.c"));
}
