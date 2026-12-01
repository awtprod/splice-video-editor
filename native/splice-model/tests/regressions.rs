//! Review round 2's repros, one test per finding (each failed before its fix):
//!
//! - `public_commit_off_grid`, `mismatched_track_kind`, `forged_summary`: no public path yields an
//!   invalid `ValidProject`.
//! - `time_identity`, `time_micro_overflow`, `minus_min_track`: checked arithmetic stays in range.
//! - `nested_future_version`, `schema_ticks`: every nesting level's schema version is checked;
//!   version-1 times (old tick size) open exactly.
//! - `linked_speed_source`, `subframe_speed_change`: speed changes keep every clip they reach
//!   inside its source and do not round a sound clip's length to frames first.
//! - `trim_drag_direction`, `short_link_is_not_beyond_source`: trims never move an edge against
//!   the drag and name the real cause.
//! - `m13_pieces_group`, `last_track_is_usable`: mutants M13 and "track 64 excluded".
//! - `reference_rounding_unwind`, `js_rounding`, `destination_context`, `random_clones`.
use serde_json::{Value, json};
use splice_model::edit::commit;
use splice_model::edit::ops::{self, Ctx};
use splice_model::edit::session::Editor;
use splice_model::migrate::{ImportOptions, import_reference};
use splice_model::{Code, Time, ValidProject};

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
fn public_commit_off_grid() {
    // A picture one tick off the frame grid: the edit gate refuses it, as a native open does.
    let before = open(&base());
    let mut after = before.to_project();
    after.clips.make_mut(0).start = Time::TICK;
    match commit(&before, after, ctx().without_links()) {
        Err(e) => assert_eq!(e.code, Code::OffGrid, "{}", e.message),
        Ok(result) => {
            let result = result.expect("a change");
            assert!(
                splice_model::migrate::validate_native(&result).is_ok(),
                "commit produced an off-grid ValidProject"
            );
        }
    }
}
#[test]
fn time_identity() {
    assert_eq!(Time::MAX.mul_f64(1.).unwrap(), Time::MAX);
}
#[test]
fn mismatched_track_kind() {
    let before = open(&base());
    let result = ops::set_track_state(
        &before,
        splice_model::schema::TrackRef::audio(1).unwrap(),
        &splice_model::schema::ClipKind::Video,
        ops::TrackPatch { locked: Some(true), ..Default::default() },
        ctx(),
    );
    assert!(result.is_err());
}
#[test]
fn minus_min_track() {
    assert!(splice_model::schema::TrackRef::from_signed(i64::MIN).is_none());
}
#[test]
fn time_micro_overflow() {
    assert_eq!(Time::from_micros_approx(i64::MAX), Time::MAX);
}
#[test]
fn random_clones() {
    let mut p = base();
    p["clips"] = json!([]);
    for i in 0..512 {
        let mut c = base()["clips"][0].clone();
        c["id"] = json!(format!("v{i}"));
        c["start"] = json!(i * 2);
        c.as_object_mut().unwrap().remove("linkGroup");
        p["clips"].as_array_mut().unwrap().push(c);
    }
    for i in 0..128 {
        let mut c = p["clips"][i].clone();
        c["track"] = json!(-1);
        c["type"] = json!("audio");
        c["id"] = json!(format!("a{i}"));
        c["linkGroup"] = json!(format!("g{i}"));
        p["clips"][i]["linkGroup"] = c["linkGroup"].clone();
        p["clips"].as_array_mut().unwrap().push(c);
    }
    let mut sessions = [Editor::new(open(&p)), Editor::new(open(&p))];
    let mut seed = 211u64;
    for step in 0..800 {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        let branch = (seed >> 63) as usize;
        if step % 79 == 0 {
            sessions[branch] = sessions[1 - branch].clone();
        }
        let e = &mut sessions[branch];
        let before = e.project().clone();
        let i = (seed >> 16) as usize % before.clips.len();
        let c = &before.clips[i];
        e.time = c.start + before.frame_rate.frame();
        e.selected = Some(c.id.clone());
        let result = match (seed >> 32) % 13 {
            0 => e.try_undo(),
            1 => e.try_redo(),
            2 => e.apply(ops::split),
            3 => e.apply(ops::add_marker),
            4 => e.apply(|p, ctx, _| {
                ops::trim_edge(p, &c.id, splice_model::edit::Edge::End, c.end() - p.frame_rate.frame(), false, ctx)
            }),
            5 => e.apply(|p, ctx, _| ops::slip_clip(p, &c.id, p.frame_rate.frame(), ctx)),
            6 => e.apply(|p, ctx, _| ops::slip_clip(p, "absent", p.frame_rate.frame(), ctx)),
            7 => e.apply(|p, ctx, ids| ops::delete_clips(p, std::slice::from_ref(&c.id), true, ctx, ids)),
            8 => e.apply(|p, ctx, ids| ops::lift_range(p, true, ctx, ids)),
            9 => e.apply(|p, ctx, _| {
                ops::set_transition_timing(p, &c.id, Some(p.frame_rate.frames(4)), Some("center"), ctx)
            }),
            10 => e.apply(|p, ctx, _| {
                ops::roll_edit(
                    p,
                    &c.id,
                    &before.clips[(i + 1) % before.clips.len()].id,
                    c.end() - p.frame_rate.frame(),
                    ctx,
                )
            }),
            11 => e.apply(|p, ctx, _| {
                ops::trim_edge(p, &c.id, splice_model::edit::Edge::End, c.end() - p.frame_rate.frame(), true, ctx)
            }),
            _ => e.apply(|p, ctx, _| ops::mark_clip(p, ctx)),
        };
        if result.is_err() {
            assert!(ValidProject::ptr_eq(&before, e.project()));
        }
        for s in &sessions {
            splice_model::migrate::validate_native(s.project()).unwrap();
            for (i, c) in s.project().clips.iter().enumerate() {
                assert_eq!(s.project().clip_index(&c.id), Some(i));
            }
        }
    }
}
#[test]
fn nested_future_version() {
    let p = open(&base());
    let mut v: Value = serde_json::from_str(&splice_model::migrate::save_native(&p)).unwrap();
    let mut nested = v.clone();
    nested["schemaVersion"] = json!(90);
    v["media"][0]["nestedProject"] = nested;
    assert!(splice_model::migrate::open_native(&v.to_string()).is_err(), "future nested project silently accepted");
}
#[test]
fn forged_summary() {
    // A caller can no longer hand `Clips` a summary (`push_summarized` is crate-private; see the
    // compile-fail doctest on `Clips`): every public way in recomputes it, so the index always
    // agrees with the clips.
    let mut p = open(&base()).to_project();
    let mut copy = (*p.clips[0]).clone();
    copy.id = "extra".into();
    copy.start = Time::from_secs(40);
    p.clips.push(std::sync::Arc::new(copy));
    let v = ValidProject::check(p).unwrap();
    assert!(v.clip("extra").is_some(), "validated project lost indexed clip");
    assert_eq!(v.clips.summary(v.clips.len() - 1).start, Time::from_secs(40));
}
#[test]
fn linked_speed_source() {
    let mut v = base();
    let mut sound = v["media"][0].clone();
    sound["id"] = json!("short");
    sound["duration"] = json!(2);
    v["media"].as_array_mut().unwrap().push(sound);
    v["clips"][1]["mediaId"] = json!("short");
    let p = open(&v);
    // The partner may not read past its 2 s source: the change is refused (the reference reads
    // to 2.008 s, within its 10 ms allowance), or keeps it inside.
    let result = ops::set_clip_speed(&p, "v", 1.2, ctx());
    if let Err(e) = &result {
        assert_eq!(e.code, Code::BeyondSource, "{}", e.message);
    }
    if let Ok(Some(after)) = result {
        let a = after.clip("a").unwrap();
        let used = a.source_in + a.duration.mul_f64(a.speed()).unwrap();
        assert!(used <= Time::from_secs(2), "linked sound reads to {} seconds", used.as_secs_f64());
    }
}
#[test]
fn trim_drag_direction() {
    let mut v = base();
    v["clips"][1]["duration"] = json!(0.01);
    let p = open(&v);
    let c = p.clip("a").unwrap();
    // Dragging inward never lengthens: splice-model refuses with the minimum-length code (the
    // reference lengthens the 10 ms clip to a frame, 40 ms).
    match ops::trim_edge(&p, "a", splice_model::edit::Edge::End, Time::ZERO, false, ctx().without_links()) {
        Err(e) => assert_eq!(e.code, Code::MinimumLength, "{}", e.message),
        Ok(Some(after)) => assert!(
            after.clip("a").unwrap().end() <= c.end(),
            "inward drag extended 10 ms clip to {}",
            after.clip("a").unwrap().end()
        ),
        Ok(None) => {}
    }
}
#[test]
fn short_link_is_not_beyond_source() {
    let mut v = base();
    v["clips"][1]["start"] = json!(0.92);
    v["clips"][1]["duration"] = json!(0.08);
    let p = open(&v);
    let e = ops::trim_edge(&p, "v", splice_model::edit::Edge::End, Time::from_ratio(22, 25).unwrap(), false, ctx())
        .unwrap_err();
    assert!(!e.message.contains("beyond its source"), "{}", e.message);
    assert_eq!(e.code, Code::MinimumLength);
}
#[test]
fn schema_ticks() {
    let before = open(&base());
    let mut v: Value = serde_json::from_str(&splice_model::migrate::save_native(&before)).unwrap();
    v["schemaVersion"] = json!(1);
    v["fps"] = json!(25);
    v["clips"][1]["in"] = json!("17/70560000");
    let p = splice_model::migrate::open_native(&v.to_string()).unwrap();
    assert_eq!(p.clips[1].source_in.ticks(), 68);
    v["clips"][1]["in"] = json!("576460752303423488/70560000");
    assert!(splice_model::migrate::open_native(&v.to_string()).is_err());
}
#[test]
fn js_rounding() {
    assert_eq!(splice_model::js::to_fixed(0.125, 2), "0.13");
    assert_eq!(splice_model::js::to_fixed(-0.001, 2), "-0.00");
}
#[test]
fn subframe_speed_change() {
    let mut v = base();
    v["clips"][1]["duration"] = json!(0.016);
    v["clips"][1].as_object_mut().unwrap().remove("linkGroup");
    v["clips"][0].as_object_mut().unwrap().remove("linkGroup");
    let p = open(&v);
    let after = ops::set_clip_speed(&p, "a", 0.1, ctx()).unwrap().unwrap();
    assert_eq!(after.clip("a").unwrap().duration, p.frame_rate.frames(4));
}
#[test]
fn m13_pieces_group() {
    let mut v = base();
    v["clips"][2]["track"] = json!(-1);
    v["clips"][2]["linkGroup"] = json!("g");
    v["clips"][2]["start"] = json!(2);
    let p = open(&v);
    let mut after = p.to_project();
    after.clips.make_mut(1).start = Time::from_ratio(3, 2000).unwrap();
    assert_eq!(commit(&p, after, ctx()).unwrap_err().code, Code::LinkedAligned);
}
#[test]
fn reference_rounding_unwind() {
    let _ = std::panic::catch_unwind(|| ops::with_reference_rounding(|| panic!("interrupted comparison")));
    assert!(!ops::reference_rounding_on(), "normal editing now uses reference rounding");
}
#[test]
fn destination_context() {
    let p = open(&base());
    let e = ops::move_clips(&p, &[ops::Move { id: "v".into(), start: Time::ZERO, track: 1001 }], ctx()).unwrap_err();
    println!("{e:?}");
    assert!(e.context.clip.is_some() || e.message.contains("65"));
}

#[test]
fn last_track_is_usable() {
    // The last track of each kind exists (and round-trips), one more does not.
    use splice_model::schema::{MAX_TRACKS_PER_KIND, TrackRef};
    let last = i64::from(MAX_TRACKS_PER_KIND);
    for n in [-last, last, -64, 64, -1, 1] {
        assert_eq!(TrackRef::from_signed(n).unwrap().signed() as i64, n);
    }
    for n in [0, last + 1, -last - 1] {
        assert!(TrackRef::from_signed(n).is_none(), "{n}");
    }
}
