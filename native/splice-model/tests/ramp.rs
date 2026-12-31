//! Speed ramps (`edit::ramp`): presets that keep the clip's source span, the clip and its linked
//! sound together, ripple on and off, removal at the average speed, the ramp's sound, and the
//! refusals (a J- or L-cut, a reversed clip). Each result reopens and is one undo step.

use serde_json::{Value, json};
use splice_model::edit::curves::{ramp_points, ramp_source};
use splice_model::edit::ops::Ctx;
use splice_model::edit::ramp::{self, PRESETS};
use splice_model::edit::session::Editor;
use splice_model::migrate::{ImportOptions, import_reference, open_native, save_native};
use splice_model::{Code, Time, ValidProject};

fn base() -> Value {
    json!({"name": "P", "width": 1920, "height": 1080, "fps": 25,
    "media": [{"id": "m", "name": "M", "src": "m.mov", "type": "video", "duration": 60, "audioChannels": 2}],
    "clips": [
        {"id": "v", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 4, "in": 1, "linkGroup": "g"},
        {"id": "a", "mediaId": "m", "type": "audio", "track": -1, "start": 0, "duration": 4, "in": 1, "linkGroup": "g"},
        {"id": "next", "mediaId": "m", "type": "video", "track": 1, "start": 4, "duration": 2, "in": 10}
    ]})
}

fn open(v: &Value) -> ValidProject {
    import_reference(v, ImportOptions::default()).and_then(|i| i.valid()).expect("valid")
}

fn ctx() -> Ctx<'static> {
    Ctx { time: Time::ZERO, selected: None, linking: true, block: None }
}

fn reopens(p: &ValidProject) {
    let back = open_native(&save_native(p)).expect("reopens");
    assert_eq!(&back, p.project(), "native round trip");
}

fn span(p: &ValidProject, id: &str) -> f64 {
    let c = p.clip(id).unwrap();
    ramp_points(c).map_or(c.duration.as_secs_f64() * c.speed(), |k| ramp_source(&k, c.duration.as_secs_f64()))
}

#[test]
fn every_preset_keeps_the_source_span_on_the_clip_and_its_sound() {
    for (id, name, _) in PRESETS {
        let p = open(&base());
        let keys = ramp::preset_ramp(id, 4.0).unwrap();
        let r = ramp::set_speed_ramp(&p, "v", Some(keys.clone()), true, ctx()).unwrap().unwrap();
        let (v, a) = (r.clip("v").unwrap(), r.clip("a").unwrap());
        // The source In and Out kept (within a frame of rounding the length).
        assert!((span(&r, "v") - 4.0).abs() < 0.2, "{name}: plays {} s of source", span(&r, "v"));
        assert_eq!(v.duration, a.duration, "{name}: the sound with the picture");
        assert_eq!(v.keyframes.as_ref().unwrap()["speed"], a.keyframes.as_ref().unwrap()["speed"]);
        assert_eq!(v.keyframes.as_ref().unwrap()["speed"].len(), keys.len());
        let frames = v.duration.as_secs_f64() * 25.0;
        assert!((frames - frames.round()).abs() < 1e-6, "{name}: whole frames ({frames})");
        // The ripple moved the next clip by the change.
        let change = v.duration.as_secs_f64() - 4.0;
        assert!((r.clip("next").unwrap().start.as_secs_f64() - (4.0 + change)).abs() < 1e-9, "{name}: rippled");
        reopens(&r);
        println!(
            "{name}: {:.2} s, keys {:?}",
            v.duration.as_secs_f64(),
            v.keyframes.as_ref().unwrap()["speed"].iter().map(|k| (k.time.as_secs_f64(), k.value)).collect::<Vec<_>>()
        );
    }
}

#[test]
fn a_ramp_that_outgrows_the_gap_is_refused_without_ripple_and_removing_it_keeps_the_length() {
    let p = open(&base());
    // Smooth Slow-Mo lengthens the clip: the next clip is right after it.
    let keys = ramp::preset_ramp("smoothSlowMo", 4.0).unwrap();
    let e = ramp::set_speed_ramp(&p, "v", Some(keys.clone()), false, ctx()).unwrap_err();
    assert_eq!(e.code, Code::Refused);
    assert!(e.message.contains("Turn on Ripple"), "{}", e.message);
    // With room (the next clip moved away) it goes on.
    let mut v = base();
    v["clips"][2]["start"] = json!(20);
    let roomy = open(&v);
    let r = ramp::set_speed_ramp(&roomy, "v", Some(keys), false, ctx()).unwrap().unwrap();
    let long = r.clip("v").unwrap().duration;
    assert!(long.as_secs_f64() > 4.0);
    assert_eq!(r.clip("next").unwrap().start.as_secs_f64(), 20.0, "nothing moved");
    // Removed: the same length, at its average speed.
    let played = span(&r, "v");
    let off = ramp::set_speed_ramp(&r, "v", None, false, ctx()).unwrap().unwrap();
    let c = off.clip("v").unwrap();
    assert!(c.keyframes.as_ref().is_none_or(|k| !k.contains_key("speed")));
    assert_eq!(c.duration, long);
    assert!((c.speed() - played / long.as_secs_f64()).abs() < 1e-4, "average speed {}", c.speed());
    reopens(&off);
}

#[test]
fn a_j_cut_and_a_reversed_clip_are_refused_and_the_ramp_sound_goes_on_the_group() {
    let mut v = base();
    v["clips"][1]["duration"] = json!(3);
    let p = open(&v);
    let keys = ramp::preset_ramp("speedUp", 4.0).unwrap();
    let e = ramp::set_speed_ramp(&p, "v", Some(keys.clone()), true, ctx()).unwrap_err();
    assert!(e.message.contains("J- or L-cut"), "{}", e.message);
    let mut v = base();
    v["clips"][0]["reverse"] = json!(true);
    v["clips"][1]["reverse"] = json!(true);
    let e = ramp::set_speed_ramp(&open(&v), "v", Some(keys), true, ctx()).unwrap_err();
    assert!(e.message.contains("Turn off Reverse"), "{}", e.message);
    let p = open(&base());
    let r = ramp::set_speed_audio(&p, "v", "mute", ctx()).unwrap().unwrap();
    for id in ["v", "a"] {
        assert_eq!(r.clip(id).unwrap().effects.as_ref().unwrap().speed_audio.as_deref(), Some("mute"));
    }
    assert!(ramp::set_speed_audio(&p, "v", "chipmunk", ctx()).is_err());
}

#[test]
fn a_ramp_and_its_removal_are_one_undo_step_each() {
    let mut ed = Editor::new(open(&base()));
    let keys = ramp::preset_ramp("freeze", 4.0).unwrap();
    assert!(ed.apply(|p, c, _| ramp::set_speed_ramp(p, "v", Some(keys), true, c)).unwrap());
    assert!(ed.project().clip("v").unwrap().ramp().is_some());
    assert!(ed.undo());
    assert!(ed.project().clip("v").unwrap().ramp().is_none());
    assert_eq!(ed.project().clip("next").unwrap().start.as_secs_f64(), 4.0);
}

/// Keys that come in out of order, or not at all, give the same ramp as the same keys in order,
/// or an error: never a panic and never a length worked out from the wrong key first.
#[test]
fn ramp_keys_given_out_of_order_or_empty_are_dealt_with() {
    let p = open(&base());
    let key = |t: f64, v: f64| ramp::point(t, v, None);
    let sorted = vec![key(0.0, 100.0), key(4.0, 200.0)];
    let unsorted = vec![key(4.0, 200.0), key(0.0, 100.0)];
    let a = ramp::set_speed_ramp(&p, "v", Some(sorted), false, ctx()).unwrap().unwrap();
    let b = ramp::set_speed_ramp(&p, "v", Some(unsorted), false, ctx()).unwrap().unwrap();
    assert_eq!(a.clip("v").unwrap().duration, b.clip("v").unwrap().duration);
    assert_eq!(a.clip("v").unwrap().keyframes, b.clip("v").unwrap().keyframes);
    let none = ramp::set_speed_ramp(&p, "v", Some(vec![]), false, ctx()).unwrap_err();
    assert_eq!(none.code, Code::InvalidSpeed);
    let nan = ramp::set_speed_ramp(&p, "v", Some(vec![key(0.0, f64::NAN)]), false, ctx()).unwrap_err();
    assert_eq!(nan.code, Code::InvalidSpeed);
    // No keys at all play no source, whoever asks.
    assert_eq!(ramp_source(&[], 3.0), 0.0);
}

/// A ramp whose length rounds up to a whole frame does not read past the source's end (which a film
/// export refuses).
#[test]
fn a_ramp_to_the_end_of_the_source_stays_inside_it() {
    for frames in 100..200 {
        let length = f64::from(frames) / 25.0;
        let mut v = base();
        v["media"][0]["duration"] = json!(1.0 + length);
        for i in 0..2 {
            v["clips"][i]["duration"] = json!(length);
        }
        v["clips"][2]["in"] = json!(0);
        v["clips"][2]["duration"] = json!(1);
        v["clips"][2]["start"] = json!(10);
        let p = open(&v);
        for keys in [[(0.0, 100.0), (0.5, 1600.0)], [(0.0, 100.0), (1.0, 400.0)]] {
            let keys = keys.map(|(time, value)| ramp::point(time, value, None)).to_vec();
            let r = ramp::set_speed_ramp(&p, "v", Some(keys), true, ctx()).unwrap().unwrap();
            for id in ["v", "a"] {
                let over = span(&r, id) - length;
                assert!(over < 1e-6, "{length} s: {id} reads {over} s past the end");
                assert!(over > -16.0 / 25.0, "{length} s: {id} leaves {over} s");
            }
            assert_eq!(r.clip("v").unwrap().duration, r.clip("a").unwrap().duration);
        }
    }
}

/// With linked selection off a ramp and its sound mode are the chosen clip's alone.
#[test]
fn a_ramp_with_linked_selection_off_is_the_clips_alone() {
    let p = open(&base());
    let alone = Ctx { linking: false, ..ctx() };
    let keys = ramp::preset_ramp("smoothSlowMo", 4.0).unwrap();
    let r = ramp::set_speed_ramp(&p, "v", Some(keys), true, alone).unwrap().unwrap();
    assert!(r.clip("v").unwrap().ramp().is_some());
    assert_eq!(r.clip("a").unwrap(), p.clip("a").unwrap());
    let r = ramp::set_speed_audio(&p, "a", "varispeed", alone).unwrap().unwrap();
    assert_eq!(r.clip("v").unwrap(), p.clip("v").unwrap());
}
