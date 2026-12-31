//! The reference's limits, exactly at and one past each boundary: track numbers, marker counts,
//! the 1 ms overlap tolerance, the link-alignment tolerance and the undo history length.

use serde_json::{Value, json};
use splice_model::edit::commit;
use splice_model::edit::ops::{self, Ctx};
use splice_model::edit::session::{Editor, HISTORY_LIMIT};
use splice_model::migrate::{ImportOptions, import_reference, open_native, save_native};
use splice_model::{Code, FrameRate, Project, Time, ValidProject, validate};

fn base() -> Value {
    json!({"name": "B", "width": 1920, "height": 1080, "fps": 25,
    "media": [{"id": "m", "name": "M", "src": "m.mp4", "type": "video", "duration": 60, "audioChannels": 2}],
    "clips": [
        {"id": "v", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 1, "in": 1, "linkGroup": "g"},
        {"id": "a", "mediaId": "m", "type": "audio", "track": -1, "start": 0, "duration": 1, "in": 1, "linkGroup": "g"},
        {"id": "b", "mediaId": "m", "type": "audio", "track": -2, "start": 1, "duration": 1, "in": 5},
        {"id": "c", "mediaId": "m", "type": "audio", "track": -2, "start": 0, "duration": 1, "in": 9}
    ]})
}

fn open(v: &Value) -> ValidProject {
    import_reference(v, ImportOptions::default()).and_then(|i| i.valid()).expect("valid")
}

fn ctx() -> Ctx<'static> {
    Ctx { time: Time::ZERO, selected: None, linking: true, block: None }
}

#[test]
fn project_frame_rate_limit_applies_on_open_and_edit() {
    let before = open(&base());
    let mut sequence = before.to_project();
    sequence.clips = Default::default();
    sequence.media.clear();
    for (num, den, supported) in [(1000, 1, true), (1_000_001, 1000, false)] {
        sequence.frame_rate = FrameRate::new(num, den).unwrap();
        let mut outer = before.to_project();
        std::sync::Arc::make_mut(&mut outer.media[0]).nested_project = Some(Box::new(sequence.clone()));
        for project in [&sequence, &outer] {
            for result in [
                open_native(&save_native(project)).map(|_| ()),
                ValidProject::check(project.clone()).map(|_| ()),
                commit(&before, project.clone(), ctx()).map(|_| ()),
            ] {
                assert_eq!(result.map_err(|e| e.code), if supported { Ok(()) } else { Err(Code::UnsupportedRate) });
            }
        }
        let options = ImportOptions { rate: Some(sequence.frame_rate), ..ImportOptions::default() };
        let mut reference = base();
        reference["clips"] = json!([]);
        assert_eq!(
            import_reference(&reference, options).err().map(|e| e.code),
            (!supported).then_some(Code::UnsupportedRate)
        );
    }
}

#[test]
fn appending_the_same_clip_arc_rejects_duplicate_id() {
    let before = open(&base());
    for change_marks in [false, true] {
        let mut after = before.to_project();
        after.clips.push(after.clips[0].clone());
        if change_marks {
            after.marks = Some(splice_model::schema::Marks { mark_in: Some(Time::ZERO), ..Default::default() });
        }
        assert_eq!(commit(&before, after, ctx()).unwrap_err().code, Code::DuplicateClipId);
    }
}

#[test]
fn equal_replacement_matches_only_one_prior_occurrence() {
    let before = open(&base());
    let mut after = before.to_project();
    let replacement = std::sync::Arc::new((*before.clips[0]).clone());
    after.clips.set(0, replacement.clone());
    assert!(commit(&before, after.clone(), ctx()).unwrap().is_none());
    after.marks = Some(splice_model::schema::Marks { mark_in: Some(Time::ZERO), ..Default::default() });
    after.clips.push(replacement);
    assert_eq!(commit(&before, after, ctx()).unwrap_err().code, Code::DuplicateClipId);
}

#[test]
fn mixer_tracks_stop_at_64() {
    for (key, ok) in [("64", true), ("-64", true), ("65", false), ("-65", false), ("0", false)] {
        let mut v = base();
        v["trackMix"] = json!({key: {"gain": 100}});
        assert_eq!(validate::project(&v).is_ok(), ok, "trackMix {key}");
    }
}

#[test]
fn marker_counts_stop_at_10000_and_1000() {
    let markers =
        |n: usize| Value::Array((0..n).map(|i| json!({"name": "m", "time": i as f64 / 25.0 % 3600.0})).collect());
    let mut v = base();
    v["markers"] = markers(10_000);
    assert!(validate::project(&v).is_ok());
    v["markers"] = markers(10_001);
    assert_eq!(validate::project(&v).unwrap_err().code, Code::InvalidMarkers);
    let mut v = base();
    v["clips"][0]["markers"] = markers(1_000);
    assert!(validate::project(&v).is_ok());
    v["clips"][0]["markers"] = markers(1_001);
    assert_eq!(validate::project(&v).unwrap_err().code, Code::InvalidClipMarkers);
}

/// A clip moved to overlap its neighbour by exactly 1 ms is allowed (the reference's tolerance);
/// one tick more is an overlap.
#[test]
fn the_overlap_tolerance_is_one_millisecond() {
    let before = open(&base());
    let place = |start: Time| {
        let mut after = before.to_project();
        let i = after.clips.position("c").expect("c");
        after.clips.make_mut(i).start = start;
        after.clips.make_mut(i).duration = Time::from_secs(1);
        commit(&before, after, ctx())
    };
    // c ends where b starts (1 s); move c later so its end overlaps b's start.
    let exactly = place(Time::MILLISECOND);
    assert!(matches!(exactly, Ok(Some(_))), "{exactly:?}");
    let over = place(Time::MILLISECOND + Time::TICK).unwrap_err();
    assert_eq!(over.code, Code::Overlap);
}

#[test]
fn a_move_beside_sub_millisecond_audio_reopens_in_either_clip_order() {
    let mut value = base();
    value["clips"] = json!([
        {"id":"long","mediaId":"m","type":"audio","track":-1,"start":0.04,"duration":1,"in":0},
        {"id":"short","mediaId":"m","type":"audio","track":-1,"start":0,"duration":0.0005,"in":0},
        {"id":"later","mediaId":"m","type":"audio","track":-1,"start":2,"duration":1,"in":0}
    ]);
    for _ in 0..2 {
        let mut editor = Editor::new(open(&value));
        let place = ops::Move { id: "long".into(), start: Time::ZERO, track: -1 };
        assert!(editor.apply(|p, ctx, _| ops::move_clips(p, &[place], ctx)).unwrap());
        let project = editor.project();
        assert_eq!(open_native(&save_native(project)).unwrap(), project.to_project());

        // The short clip must not hide an overlap between the two longer clips.
        let mut invalid = project.to_project();
        invalid.clips.make_mut(2).start = project.frame_rate.frame();
        assert_eq!(open_native(&save_native(&invalid)).unwrap_err().code, Code::Overlap);
        value["clips"].as_array_mut().unwrap().swap(0, 1);
    }
}

/// Linked picture and sound may drift by 1 ms between edits (the reference's tolerance), not more.
#[test]
fn linked_clips_stay_within_one_millisecond() {
    let before = open(&base());
    let nudge_sound = |by: Time| {
        let mut after = before.to_project();
        let i = after.clips.position("a").expect("a");
        let start = after.clips[i].start;
        after.clips.make_mut(i).start = start + by;
        commit(&before, after, ctx())
    };
    assert!(matches!(nudge_sound(Time::from_micros_approx(500)), Ok(Some(_))));
    assert!(matches!(nudge_sound(Time::MILLISECOND), Ok(Some(_))));
    let drift = nudge_sound(Time::from_micros_approx(1_500)).unwrap_err();
    assert_eq!(drift.code, Code::LinkedAligned);
}

#[test]
fn undo_keeps_fifty_steps() {
    assert_eq!(HISTORY_LIMIT, 50);
    let mut editor = Editor::new(open(&base()));
    for frame in 1..=60 {
        let at = Time::from_ratio(frame, 25).expect("frame");
        assert!(editor.apply(|p, c, _| ops::set_mark(p, splice_model::edit::Edge::Start, Some(at), c)).unwrap());
    }
    assert_eq!(editor.undo_depth(), 50);
    let top = editor.project().clone();
    let mut undone = 0;
    while editor.undo() {
        undone += 1;
    }
    assert_eq!(undone, 50);
    while editor.redo() {}
    assert!(ValidProject::ptr_eq(editor.project(), &top));
}

/// The same tolerance seen from the other clip: moving the later clip back over the earlier one
/// by exactly 1 ms is allowed, by one tick more it is not.
#[test]
fn the_overlap_tolerance_holds_from_either_side() {
    let before = open(&base());
    let place = |start: Time| {
        let mut after = before.to_project();
        let i = after.clips.position("b").expect("b");
        after.clips.make_mut(i).start = start;
        commit(&before, after, ctx())
    };
    assert!(matches!(place(Time::from_secs(1) - Time::MILLISECOND), Ok(Some(_))));
    assert_eq!(place(Time::from_secs(1) - Time::MILLISECOND - Time::TICK).unwrap_err().code, Code::Overlap);
}

/// A trim stopped by the end of a source that is not a whole number of frames (599.6 frames at
/// 29.97) keeps the clip inside the source; the reference rounds the length up to 600 frames and
/// reads 0.4 frame past the file.
#[test]
fn a_trim_stopped_by_the_source_stays_inside_it() {
    let v = json!({"name": "T", "width": 1920, "height": 1080, "fps": 30000.0 / 1001.0,
        "media": [{"id": "m", "name": "M", "src": "m.mp4", "type": "video", "duration": 599.6 * 1001.0 / 30000.0}],
        "clips": [{"id": "v", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 599.0 * 1001.0 / 30000.0, "in": 0}]});
    let p = open(&v);
    let rate = p.frame_rate;
    let clip = p.clip("v").expect("v").clone();
    let source_end = p.media[0].duration;
    let after =
        ops::trim_edge(&p, "v", splice_model::edit::Edge::End, clip.end() + rate.frame(), false, ctx()).unwrap();
    let kept = after.as_ref().and_then(|a| a.clip("v").map(|c| c.end())).unwrap_or(clip.end());
    assert!(kept <= source_end, "the trim reads past the source: {kept} > {source_end}");
    // Dragging out never shortens, and no drag never moves the edge.
    assert!(kept >= clip.end());
    assert_eq!(ops::trim_edge(&p, "v", splice_model::edit::Edge::End, clip.end(), false, ctx()).unwrap(), None);
    // The reference's rounding would read past it.
    let reference = ops::with_reference_rounding(|| {
        ops::trim_edge(&p, "v", splice_model::edit::Edge::End, clip.end() + rate.frame(), false, ctx())
    })
    .unwrap()
    .expect("the reference trims");
    assert!(reference.clip("v").expect("v").end() > source_end);
}

/// `setClipSpeed`'s 10 ms allowance, in both modes: 249 frames at 2× is 124.5 frames, which
/// rounds to 125 and would read 20 ms past a source that has 9.98 s after the clip's In. The
/// reference allows 10 ms and so takes 124 frames, as splice-model (which allows nothing) does.
#[test]
fn a_speed_change_keeps_within_the_source() {
    let v = json!({"name": "S", "width": 1920, "height": 1080, "fps": 25,
        "media": [{"id": "m", "name": "M", "src": "m.mp4", "type": "video", "duration": 10}],
        "clips": [{"id": "v", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 9.96, "in": 0.02}]});
    let p = open(&v);
    let frames = |p: &Project| p.frame_rate.frame_round(p.clip("v").expect("v").duration);
    let ours = ops::set_clip_speed(&p, "v", 2.0, ctx()).unwrap().expect("changed");
    assert_eq!(frames(&ours), 124);
    let reference =
        ops::with_reference_rounding(|| ops::set_clip_speed(&p, "v", 2.0, ctx())).unwrap().expect("changed");
    assert_eq!(frames(&reference), 124, "the reference's 10 ms allowance");
}

#[test]
fn non_finite_clip_volume_is_rejected_without_changing_gain_or_history() {
    let mut value = base();
    value["clips"][1]["volume"] = Value::Null;
    let mut editor = Editor::new(open(&value));
    assert_eq!(editor.project().clip("a").unwrap().volume, None);
    let set_gain = |editor: &mut Editor, gain| {
        let patch = ops::ClipPatch { volume: Some(gain), ..Default::default() };
        editor.apply(|p, ctx, _| ops::update_clip(p, "a", &patch, ctx))
    };
    assert!(set_gain(&mut editor, 37.5).unwrap());
    for gain in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let error = set_gain(&mut editor, gain).unwrap_err();
        assert_eq!(error.code, Code::InvalidVolume);
        assert_eq!(error.context.clip.as_deref(), Some("a"));
        let mut invalid = editor.project().to_project();
        invalid.clips.make_mut(1).volume = Some(gain);
        assert_eq!(ValidProject::check(invalid).unwrap_err(), error);
    }
    assert_eq!(editor.undo_depth(), 1);
    let reopened = open_native(&save_native(editor.project())).unwrap();
    assert_eq!(reopened.clip("a").unwrap().volume, Some(37.5));
}

#[test]
fn non_finite_speed_keys_are_rejected_without_changing_the_edit_session() {
    let mut value = base();
    value["clips"][0]["keyframes"] = json!({"speed": [{"time": 0, "value": 100}, {"time": 1, "value": 100}]});
    let before = open(&value);
    let mut editor = Editor::new(before.clone());
    let set_keys = |editor: &mut Editor, values: [f64; 2]| {
        editor.apply(|project, ctx, _| {
            let mut next = project.to_project();
            {
                let mut clip = next.clips.make_mut(0);
                let keys = clip.keyframes.as_mut().unwrap().get_mut("speed").unwrap();
                for (key, value) in keys.iter_mut().zip(values) {
                    key.value = value;
                }
            }
            commit(project, next, ctx)
        })
    };
    for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        for values in [[value, value], [100.0, value]] {
            assert_eq!(set_keys(&mut editor, values).unwrap_err().code, Code::InvalidKeyframes);
            assert!(ValidProject::ptr_eq(editor.project(), &before));
            assert_eq!(editor.undo_depth(), 0);
        }
    }
    assert!(set_keys(&mut editor, [100.0, 200.0]).unwrap());
    assert_eq!(editor.project().clip("v").unwrap().speed, Some(1.5));
    assert_eq!(editor.undo_depth(), 1);
}

/// Numbers in a file that no editor would write: an error or a sane value, never a panic.
#[test]
fn hostile_timecode_and_rate_numbers_do_not_panic() {
    for text in [
        r#"{"fps": 144115188075855872, "startTimecode": 0}"#,
        r#"{"fps": 29.97, "dropFrame": true, "startTimecode": "bad", "startFrame": 1e30}"#,
        r#"{"fps": 59.94, "dropFrame": true, "startTimecode": "bad", "startFrame": 9.2e18}"#,
        r#"{"fps": 1e300, "startTimecode": 100000000000}"#,
        r#"{"fps": 30, "startTimecode": 9223372036854775807}"#,
    ] {
        // Opening may refuse the file or take it; it must not panic.
        let _ = splice_model::migrate::open_any(text);
    }
    let frames = splice_model::timecode::label_count(i64::MAX, FrameRate::from_fps(29.97).unwrap(), true);
    assert!(frames >= i64::MAX - 1);
}

/// A clip too short for the frame grid keeps a length, and a clip as long as the day at a rate
/// that rounds it past the day is cut to fit: the file opens, saves and reopens.
#[test]
fn tiny_and_day_long_clips_come_in_with_a_length_and_a_start() {
    let one = |fps: f64, kind: &str, track: i32, start: f64, length: f64| {
        json!({"name": "Z", "width": 1920, "height": 1080, "fps": fps,
        "media": [{"id": "m", "name": "m", "src": "m.mp4", "type": "video", "duration": 90000, "audioChannels": 2}],
        "clips": [{"id": "c", "mediaId": "m", "type": kind, "track": track, "start": start, "duration": length, "in": 0}]})
    };
    for (v, what) in [
        (one(25.0, "video", 1, 0.0, 0.001), "a millisecond picture"),
        (one(25.0, "audio", -1, 0.0, 1e-12), "a sound of a picosecond"),
        (one(30000.0 / 1001.0, "video", 1, 0.0, 86_400.0), "a day at 29.97"),
        (one(30000.0 / 1001.0, "video", 1, 86_399.9, 0.1), "the last tenth of the day at 29.97"),
    ] {
        let p = import_reference(&v, ImportOptions::default()).unwrap_or_else(|e| panic!("{what}: {e:?}")).project;
        let c = p.clip("c").unwrap();
        assert!(c.duration > Time::ZERO && c.start >= Time::ZERO, "{what}: {} + {}", c.start, c.duration);
        assert!(c.end() <= Time::from_secs(86_400), "{what}");
        open_native(&save_native(&p)).unwrap_or_else(|e| panic!("{what}: reopens: {e:?}"));
    }
}
