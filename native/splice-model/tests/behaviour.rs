//! Review-round-3 repros: behaviour the reviewer found wrong, each of which failed before its
//! fix. A marked placement stays inside its source, `commit` returns only projects that reopen,
//! an outward trim never shortens, and a volume-only edit is not judged on source it does not
//! read.

use serde_json::{Value, json};
use splice_model::edit::commit;
use splice_model::edit::ops::{self, Ctx};
use splice_model::migrate::{ImportOptions, import_reference};
use splice_model::{Time, ValidProject};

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
fn marked_place_keeps_source_inside() {
    let mut v = base();
    v["media"][0]["duration"] = json!(0.995);
    v["clips"] = json!([]);
    v["marks"] = json!({"in":0,"out":1});
    let p = open(&v);
    let how = ops::Placement {
        mode: ops::PlaceMode::Overwrite,
        track: Some(1),
        audio_track: Some(-1),
        marks: None,
        at: None,
    };
    if let Ok(Some(after)) = ops::place_source(&p, "m", &how, ctx(), &mut Default::default()) {
        for c in &after.clips {
            let end = c.source_in + c.duration.mul_f64(c.speed()).unwrap();
            assert!(
                end <= p.media[0].duration,
                "{} reads {} ticks beyond end",
                c.id,
                (end - p.media[0].duration).ticks()
            );
        }
    }
}
#[test]
fn commit_rate_must_reopen() {
    let p = open(&base());
    let mut after = p.to_project();
    after.frame_rate = splice_model::FrameRate::new(24000, 1001).unwrap();
    if let Ok(Some(q)) = commit(&p, after, ctx()) {
        splice_model::migrate::open_native(&splice_model::migrate::save_native(&q)).unwrap();
    }
}
#[test]
fn commit_media_change_must_reopen() {
    let p = open(&base());
    let mut after = p.to_project();
    std::sync::Arc::make_mut(&mut after.media[0]).name.push('x');
    after.clips.make_mut(0).start = Time::TICK;
    if let Ok(Some(q)) = commit(&p, after, ctx().without_links()) {
        splice_model::migrate::open_native(&splice_model::migrate::save_native(&q)).unwrap();
    }
}
#[test]
fn m11_reference_floor() {
    let mut v = base();
    v["media"][0]["duration"] = json!(2);
    v["clips"].as_array_mut().unwrap().truncate(1);
    v["clips"][0].as_object_mut().unwrap().remove("linkGroup");
    let p = open(&v);
    let q = ops::with_reference_rounding(|| ops::set_clip_speed(&p, "v", 1.5, ctx())).unwrap().unwrap();
    assert_eq!(q.clips[0].duration, p.frame_rate.frames(16));
}
#[test]
fn last_track_on_live_edit() {
    let p = open(&base());
    let q = ops::move_clips(&p, &[ops::Move { id: "v".into(), start: Time::ZERO, track: 1000 }], ctx().without_links())
        .unwrap()
        .unwrap();
    assert_eq!(q.clips[0].track.signed(), 1000);
    splice_model::migrate::open_native(&splice_model::migrate::save_native(&q)).unwrap();
}
#[test]
fn small_outward_drag_does_not_shorten_sound() {
    let mut v = base();
    v["clips"].as_array_mut().unwrap().remove(0);
    v["clips"].as_array_mut().unwrap().truncate(1);
    v["clips"][0]["duration"] = json!(1.009);
    v["clips"][0].as_object_mut().unwrap().remove("linkGroup");
    let p = open(&v);
    let c = &p.clips[0];
    let at = c.end() + Time::from_micros_approx(3000);
    if let Ok(Some(q)) = ops::trim_edge(&p, &c.id, splice_model::edit::Edge::End, at, false, ctx()) {
        assert!(q.clips[0].end() >= c.end(), "outward {:?} from {} shortened to {}", at, c.end(), q.clips[0].end());
    }
}
#[test]
fn volume_does_not_require_more_source() {
    let mut v = base();
    let mut a = v["clips"][1].clone();
    a.as_object_mut().unwrap().remove("linkGroup");
    a["duration"] = json!(0.025);
    a["in"] = json!(0.975);
    v["clips"] = json!([a]);
    v["media"][0]["duration"] = json!(1);
    let p = open(&v);
    let q =
        ops::update_clip(&p, "a", &ops::ClipPatch { volume: Some(77.), ..Default::default() }, ctx()).unwrap().unwrap();
    assert_eq!(q.clips[0].duration, p.clips[0].duration);
}

fn short_audio_pair() -> ValidProject {
    let mut value = base();
    value["clips"] = json!([
        {"id":"left","mediaId":"m","type":"audio","track":-1,"start":0,"duration":0.02,"in":1},
        {"id":"right","mediaId":"m","type":"audio","track":-1,"start":0.02,"duration":1,"in":2}
    ]);
    open(&value)
}

#[test]
fn short_audio_roll_does_not_reverse_drag() {
    let project = short_audio_pair();
    let cut = project.clips[1].start;
    let drag = cut - Time::from_micros_approx(5000);
    assert!(ops::roll_edit(&project, "left", "right", drag, ctx()).unwrap().is_none());
}

#[test]
fn slide_cannot_extend_short_audio_past_source() {
    let mut value = base();
    value["clips"] = json!([
        {"id":"left","mediaId":"m","type":"audio","track":-1,"start":0,"duration":1.021,"in":1},
        {"id":"right","mediaId":"m","type":"audio","track":-1,"start":1.022,"duration":0.4,"in":0}
    ]);
    value["media"][0]["duration"] = json!(2.068);
    let project = open(&value);
    assert!(project.clips[0].source_in + project.clips[0].duration < project.media[0].duration);
    assert!(ops::slide_clip(&project, "right", project.frame_rate.frame(), ctx()).unwrap().is_none());
}

#[test]
fn short_audio_slide_does_not_reverse_drag() {
    let project = short_audio_pair();
    assert!(ops::slide_clip(&project, "right", -project.frame_rate.frame(), ctx()).unwrap().is_none());
}

#[test]
fn minimum_track_input() {
    let project = open(&base());
    let patch = ops::ClipPatch { track: Some(i64::MIN), ..Default::default() };
    assert!(ops::update_clip(&project, "a", &patch, ctx()).is_err());
}

#[test]
fn zero_roll_and_slide_do_not_move_short_audio() {
    let project = short_audio_pair();
    assert!(ops::roll_edit(&project, "left", "right", project.clips[1].start, ctx()).unwrap().is_none());
    assert!(ops::slide_clip(&project, "right", Time::ZERO, ctx()).unwrap().is_none());
}

#[test]
fn legal_roll_and_slide_still_move_forward() {
    let mut value = base();
    value["clips"] = json!([
        {"id":"left","mediaId":"m","type":"audio","track":-1,"start":0,"duration":1,"in":1},
        {"id":"right","mediaId":"m","type":"audio","track":-1,"start":1,"duration":1,"in":2}
    ]);
    let project = open(&value);
    let frame = project.frame_rate.frame();
    let rolled =
        ops::roll_edit(&project, "left", "right", project.clips[1].start + frame, ctx()).unwrap().expect("legal roll");
    assert_eq!(rolled.clip("right").unwrap().start, project.clips[1].start + frame);
    let slid = ops::slide_clip(&project, "right", frame, ctx()).unwrap().expect("legal slide");
    assert_eq!(slid.clip("right").unwrap().start, project.clips[1].start + frame);
}

#[test]
fn roll_with_outgoing_speed_ramp_respects_source_end() {
    let mut value = base();
    value["media"][0]["duration"] = json!(2.2);
    value["clips"] = json!([
        {"id":"left","mediaId":"m","type":"video","track":1,"start":0,"duration":1,"in":0,
         "keyframes":{"speed":[{"time":0,"value":100},{"time":1,"value":300}]}},
        {"id":"right","mediaId":"m","type":"video","track":1,"start":1,"duration":1,"in":0}
    ]);
    let project = open(&value);
    let cut = project.clips[1].start;
    let frame = project.frame_rate.frame();
    let legal =
        ops::roll_edit(&project, "left", "right", cut + frame, ctx()).unwrap().expect("one frame of source room");
    let left = legal.clip("left").unwrap();
    let end = left.source_in + splice_model::edit::curves::source_delta(left, Time::ZERO, left.duration);
    assert!(end <= legal.media[0].duration);
    assert_eq!(legal.clip("right").unwrap().start, cut + frame);

    let clamped = ops::roll_edit(&project, "left", "right", cut + frame + frame, ctx())
        .unwrap()
        .expect("roll can use its remaining source room");
    assert_eq!(clamped.clip("right").unwrap().start, cut + frame);
    let left = clamped.clip("left").unwrap();
    let end = left.source_in + splice_model::edit::curves::source_delta(left, Time::ZERO, left.duration);
    assert!(end <= clamped.media[0].duration);
}

#[test]
fn duration_patch_checks_resized_speed_ramp() {
    let ramp = |start, end, media_duration| {
        let mut value = base();
        value["media"][0]["duration"] = json!(media_duration);
        value["clips"] = json!([{"id":"v","mediaId":"m","type":"video","track":1,
            "start":0,"duration":1,"in":0,"speed":2,
            "keyframes":{"speed":[{"time":0,"value":start},{"time":1,"value":end}]}}]);
        open(&value)
    };
    let patch = ops::ClipPatch { duration: Some(Time::from_ratio(27, 25).unwrap()), ..Default::default() };
    // Both ramps use 2 s initially. The extra two frames use 0.24 s at 300% or 0.08 s at 100%.
    let rising = ramp(100, 300, 2.2);
    assert_eq!(ops::update_clip(&rising, "v", &patch, ctx()).unwrap_err().code, splice_model::Code::BeyondSource);
    let falling = ramp(300, 100, 2.1);
    let updated = ops::update_clip(&falling, "v", &patch, ctx()).unwrap().expect("two frames fit");
    assert_eq!(updated.clips[0].duration, patch.duration.unwrap());
}

#[test]
fn slide_into_a_falling_ramp_keeps_its_source_end() {
    let mut value = base();
    value["media"][0]["duration"] = json!(2);
    value["clips"] = json!([
        {"id":"moving","mediaId":"m","type":"video","track":1,"start":0,"duration":1,"in":0},
        {"id":"incoming","mediaId":"m","type":"video","track":1,"start":1,"duration":1,"in":0,
         "speed":2,"keyframes":{"speed":[{"time":0,"value":300},{"time":1,"value":100}]}}
    ]);
    let mut editor = splice_model::edit::session::Editor::new(open(&value));
    let frame = editor.project().frame_rate.frame();
    assert!(editor.apply(|p, ctx, _| ops::slide_clip(p, "moving", frame, ctx)).unwrap());
    let project = editor.project();
    let incoming = project.clip("incoming").unwrap();
    assert_eq!(project.clip("moving").unwrap().start, frame);
    assert_eq!(incoming.start, Time::from_secs(1) + frame);
    assert_eq!(incoming.duration, Time::from_secs(1) - frame);
    // The removed frame averages 296% speed, so its source span is 0.1184 s at 25 fps.
    assert_eq!(incoming.source_in, Time::from_secs_f64(0.1184).unwrap());
    let source_span = splice_model::edit::curves::source_delta(incoming, Time::ZERO, incoming.duration);
    assert_eq!(incoming.source_in + source_span, Time::from_secs(2));
}

#[test]
fn slip_limits_linked_clips_by_the_imported_speed_ramp() {
    let mut value = base();
    value["media"][0]["duration"] = json!(2.2);
    value["clips"] = json!([
        {"id":"v","mediaId":"m","type":"video","track":1,"start":0,"duration":1,"in":0,"linkGroup":"g",
         "keyframes":{"speed":[{"time":0,"value":100},{"time":1,"value":300}]}},
        {"id":"a","mediaId":"m","type":"audio","track":-1,"start":0,"duration":1,"in":0,"linkGroup":"g"}
    ]);
    for nominal in [None, Some(3)] {
        if let Some(speed) = nominal {
            value["clips"][0]["speed"] = json!(speed);
        }
        let mut editor = splice_model::edit::session::Editor::new(open(&value));
        let slip = |editor: &mut splice_model::edit::session::Editor, frames| {
            editor.apply(|p, ctx, _| ops::slip_clip(p, "a", p.frame_rate.frames(frames), ctx)).unwrap()
        };
        // The ramp consumes two seconds. The linked pair can slip five frames (0.2 s).
        assert!(slip(&mut editor, 10));
        let p = editor.project();
        assert_eq!(p.clips[0].source_in, Time::from_ratio(1, 5).unwrap());
        assert_eq!(p.clips[1].source_in, p.clips[0].source_in);
        assert_eq!(p.clips[0].source_in + Time::from_secs(2), p.media[0].duration);
        assert!(!slip(&mut editor, 1));
        assert!(slip(&mut editor, -1));
    }
}

#[test]
fn slip_reserves_source_for_both_ends_of_a_ramped_transition() {
    let mut value = base();
    value["media"][0]["duration"] = json!(3);
    value["clips"] = json!([
        {"id":"ramp","mediaId":"m","type":"video","track":1,"start":1,"duration":1,"in":0.4,
         "transition":"fade","transitionBefore":0.08,"transitionDuration":0.16,
         "keyframes":{"speed":[{"time":0,"value":300},{"time":1,"value":100}]}},
        {"id":"next","mediaId":"m","type":"video","track":1,"start":2,"duration":1,"in":0,
         "transition":"dissolve","transitionDuration":0.12}
    ]);
    let project = open(&value);
    // The 0.08 s lead needs 0.24 s at 300%. The 0.12 s trail needs 0.12 s at 100%.
    for (frames, expected_in) in [(-25, 0.24), (25, 0.88)] {
        let next = ops::slip_clip(&project, "ramp", project.frame_rate.frames(frames), ctx()).unwrap().unwrap();
        assert_eq!(next.clips[0].source_in, Time::from_secs_f64(expected_in).unwrap());
        // A further frame into either handle must also be refused by the commit path.
        let mut beyond = next.to_project();
        beyond.clips.make_mut(0).source_in += next.frame_rate.frames(frames.signum());
        assert_eq!(commit(&next, beyond, ctx()).unwrap_err().code, splice_model::Code::TransitionHandles);
    }
}

#[test]
fn ripple_trim_uses_the_same_ramp_window_as_its_source_in() {
    let mut value = base();
    value["media"][0]["duration"] = json!(2.062);
    value["clips"] = json!([{"id":"a","mediaId":"m","type":"audio","track":-1,
        "start":0,"duration":1.021,"in":0,
        "keyframes":{"speed":[{"time":0,"value":300},{"time":1.021,"value":100}]}}]);
    let mut editor = splice_model::edit::session::Editor::new(open(&value));
    assert!(
        editor
            .apply(|p, ctx, _| {
                ops::trim_edge(p, "a", splice_model::edit::Edge::Start, p.frame_rate.frame(), true, ctx)
            })
            .unwrap()
    );
    let clip = &editor.project().clips[0];
    assert_eq!(clip.start, Time::ZERO);
    assert_eq!(clip.duration, Time::from_secs(1));
    let end = clip.source_in + splice_model::edit::curves::source_delta(clip, Time::ZERO, clip.duration);
    // The complete ramp consumes 2.042 s, followed by 0.019 s at its final 100% rate.
    assert!((end - Time::from_secs_f64(2.061).unwrap()).abs() <= Time::TICK, "source end {end:?}");
}

#[test]
fn frozen_transition_handles_still_need_room_on_the_timeline() {
    use splice_model::schema::Transition;
    let mut value = base();
    value["clips"] = json!([{"id":"v","mediaId":"m","type":"video","track":1,"start":1,"duration":1,"in":0,
        "keyframes":{"speed":[{"time":0,"value":0},{"time":1,"value":100}]}}]);
    let patch = ops::ClipPatch {
        transition: Some(Transition::Fade),
        transition_before: Time::from_ratio(2, 25),
        transition_duration: Time::from_ratio(4, 25),
        ..Default::default()
    };
    assert!(ops::update_clip(&open(&value), "v", &patch, ctx()).unwrap().is_some());
    value["clips"][0]["start"] = json!(0.04);
    assert_eq!(
        ops::update_clip(&open(&value), "v", &patch, ctx()).unwrap_err().code,
        splice_model::Code::TransitionHandles
    );
}

#[test]
fn frozen_outgoing_handle_can_hold_at_the_source_end() {
    let mut value = base();
    value["media"][0]["duration"] = json!(0.5);
    value["clips"] = json!([
        {"id":"tail","mediaId":"m","type":"video","track":1,"start":0,"duration":1,"in":0,
         "keyframes":{"speed":[{"time":0,"value":100},{"time":1,"value":0}]}},
        {"id":"next","mediaId":"m","type":"video","track":1,"start":1,"duration":0.4,"in":0}
    ]);
    let patch = ops::ClipPatch {
        transition: Some(splice_model::schema::Transition::Dissolve),
        transition_duration: Time::from_ratio(2, 25),
        ..Default::default()
    };
    assert!(ops::update_clip(&open(&value), "next", &patch, ctx()).unwrap().is_some());
    value["clips"][0]["in"] = json!(0.04);
    assert_eq!(
        ops::update_clip(&open(&value), "next", &patch, ctx()).unwrap_err().code,
        splice_model::Code::TransitionHandles
    );
}

#[test]
fn ordinary_trims_follow_the_speed_ramp_at_each_edge() {
    use splice_model::edit::Edge;
    let project = |first, last, last_key_time, start: f64, source_in: f64, media_duration: f64| {
        let mut value = base();
        value["media"][0]["duration"] = json!(media_duration);
        value["clips"] = json!([{"id":"v","mediaId":"m","type":"video","track":1,"start":start,
            "duration":1,"in":source_in,"speed":2,
            "keyframes":{"speed":[{"time":0,"value":first},{"time":last_key_time,"value":last}]}}]);
        open(&value)
    };
    let trim = |p: &ValidProject, edge, frame| {
        ops::trim_edge(p, "v", edge, p.frame_rate.frames(frame), false, ctx()).unwrap().expect("legal extension")
    };
    let falling = project(300, 100, 1, 0., 0., 2.2);
    for requested in [30, 31] {
        let next = trim(&falling, Edge::End, requested);
        let c = &next.clips[0];
        assert_eq!(c.end(), next.frame_rate.frames(30));
        assert_eq!(splice_model::edit::curves::source_delta(c, Time::ZERO, c.duration), next.media[0].duration);
    }
    let rising = project(100, 300, 1, 1., 0.2, 3.);
    let next = trim(&rising, Edge::Start, 19);
    assert_eq!(next.clips[0].start, next.frame_rate.frames(20));
    assert_eq!(next.clips[0].source_in, Time::ZERO);

    // The last key may lie past the cut. At 1.2 s this ramp has consumed 1.2 + 1.2² / 2.
    let ongoing = project(100, 300, 2, 0., 0., 1.92);
    assert_eq!(trim(&ongoing, Edge::End, 35).clips[0].duration, ongoing.frame_rate.frames(30));

    let frozen = project(100, 0, 1, 0., 0., 0.5);
    assert_eq!(trim(&frozen, Edge::End, 35).clips[0].duration, frozen.frame_rate.frames(35));
}

#[test]
fn rolls_and_slides_can_extend_either_frozen_edge() {
    for frozen_tail in [true, false] {
        let mut value = base();
        let (first, last) = if frozen_tail { (100, 0) } else { (0, 100) };
        value["media"][0]["duration"] = json!(0.5);
        value["clips"] = json!([
            {"id":"ramp","mediaId":"m","type":"video","track":1,"start":if frozen_tail {0} else {1},
                "duration":1,"in":0,"keyframes":{"speed":[{"time":0,"value":first},{"time":1,"value":last}]}},
            {"id":"plain","mediaId":"m","type":"video","track":1,"start":if frozen_tail {1.0} else {0.6},
                "duration":0.4,"in":0}
        ]);
        let p = open(&value);
        let frame = p.frame_rate.frame();
        let (left, right, shift) = if frozen_tail { ("ramp", "plain", frame) } else { ("plain", "ramp", -frame) };
        let cut = p.clip(right).unwrap().start;
        let roll = ops::roll_edit(&p, left, right, cut + shift, ctx()).unwrap().expect("legal roll");
        let slide = ops::slide_clip(&p, "plain", shift, ctx()).unwrap().expect("legal slide");
        for next in [roll, slide] {
            let ramp = next.clip("ramp").unwrap();
            assert_eq!(ramp.duration, Time::from_secs(1) + frame);
            assert_eq!(next.clip(right).unwrap().start, cut + shift);
            assert_eq!(
                splice_model::edit::curves::source_delta(ramp, Time::ZERO, ramp.duration),
                next.media[0].duration
            );
        }
    }
}

#[test]
fn default_dissolve_uses_an_alignment_the_ramp_can_supply() {
    let mut value = base();
    value["media"][0]["duration"] = json!(2.2);
    value["clips"] = json!([
        {"id":"left","mediaId":"m","type":"video","track":1,"start":0,"duration":1,"in":0,"speed":2,
         "keyframes":{"speed":[{"time":0,"value":100},{"time":1,"value":300}]}},
        {"id":"right","mediaId":"m","type":"video","track":1,"start":1,"duration":1,"in":0.5}
    ]);
    let p = open(&value);
    let right = p.clip("right").unwrap();
    let length = p.frame_rate.frames(4);
    let (next, made) =
        ops::add_default_transition(&p, false, length, right.track, right.start, ctx()).unwrap().unwrap();
    assert_eq!((made.frames, made.align), (4, "end"));
    assert_eq!(next.clip("right").unwrap().transition_before, Some(length));
}
