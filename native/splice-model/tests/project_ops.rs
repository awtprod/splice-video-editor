//! The operations the native application adds (`edit::project_ops`): the media pool, bins,
//! relinking, the inspector's clip writes, track mix and track counts. Each result must reopen
//! through the native format, and each is one undo step through the session.

use serde_json::{Value, json};
use splice_model::edit::ops::Ctx;
use splice_model::edit::project_ops::{self as po, ClipLook, MediaPatch, MixPatch};
use splice_model::edit::session::Editor;
use splice_model::migrate::{ImportOptions, import_reference, open_native, save_native};
use splice_model::schema::{Media, MediaKind, TrackKind};
use splice_model::{Code, MediaId, Time, ValidProject};

fn base() -> Value {
    json!({"name": "P", "width": 1920, "height": 1080, "fps": 25,
    "media": [{"id": "m", "name": "M", "src": "m.mov", "type": "video", "duration": 60, "audioChannels": 2}],
    "clips": [
        {"id": "v", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 2, "in": 1, "linkGroup": "g"},
        {"id": "a", "mediaId": "m", "type": "audio", "track": -1, "start": 0, "duration": 2, "in": 1, "linkGroup": "g"}
    ]})
}

fn open(v: &Value) -> ValidProject {
    import_reference(v, ImportOptions::default()).and_then(|i| i.valid()).expect("valid")
}

fn ctx() -> Ctx<'static> {
    Ctx { time: Time::ZERO, selected: None, linking: true, block: None }
}

fn reopens(p: &ValidProject) {
    let text = save_native(p);
    let back = open_native(&text).expect("reopens");
    assert_eq!(&back, p.project(), "native round trip");
}

fn media(id: &str, name: &str) -> Media {
    serde_json::from_value(
        json!({"id": id, "name": name, "src": format!("{name}.wav"), "type": "audio", "duration": "3"}),
    )
    .expect("media")
}

#[test]
fn media_is_added_relinked_filed_and_removed() {
    let p = open(&base());
    let added = po::add_media(&p, vec![media("n", "N")], ctx()).unwrap().unwrap();
    assert_eq!(added.media.len(), 2);
    assert_eq!(added.media[1].kind, MediaKind::Audio);
    reopens(&added);
    // A duplicate id is refused.
    let e = po::add_media(&added, vec![media("n", "N2")], ctx()).unwrap_err();
    assert_eq!(e.code, Code::InvalidMedia);
    // Relinking sets the file and clears offline.
    let off = po::update_media(
        &added,
        &[MediaId::from("n")],
        &MediaPatch { offline: Some(true), ..Default::default() },
        ctx(),
    )
    .unwrap()
    .unwrap();
    assert_eq!(off.media[1].offline, Some(true));
    let relinked = po::update_media(
        &off,
        &[MediaId::from("n")],
        &MediaPatch { src: Some("moved/N.wav".into()), ..Default::default() },
        ctx(),
    )
    .unwrap()
    .unwrap();
    assert_eq!(relinked.media[1].src, "moved/N.wav");
    assert_eq!(relinked.media[1].offline, None);
    reopens(&relinked);
    // Bins: filing into a missing bin is refused; add it and file.
    let patch = MediaPatch { bin: Some(Some("Sound".into())), ..Default::default() };
    assert_eq!(po::update_media(&relinked, &[MediaId::from("n")], &patch, ctx()).unwrap_err().code, Code::InvalidBins);
    let binned = po::add_bin(&relinked, "Sound", ctx()).unwrap().unwrap();
    let nested = po::add_bin(&binned, "Sound/Effects", ctx()).unwrap().unwrap();
    assert!(po::add_bin(&nested, "Sound", ctx()).unwrap().is_none(), "an existing bin changes nothing");
    let filed = po::update_media(&nested, &[MediaId::from("n")], &patch, ctx()).unwrap().unwrap();
    assert_eq!(filed.media[1].bin.as_deref(), Some("Sound"));
    reopens(&filed);
    // Removing the bin returns its media to the top.
    let unbinned = po::remove_bin(&filed, "Sound", ctx()).unwrap().unwrap();
    assert!(unbinned.bins.as_ref().is_none_or(|b| b.is_empty()));
    assert_eq!(unbinned.media[1].bin, None);
    // A used item cannot be removed; an unused one can.
    assert_eq!(po::remove_media(&unbinned, &[MediaId::from("m")], ctx()).unwrap_err().code, Code::Refused);
    let removed = po::remove_media(&unbinned, &[MediaId::from("n")], ctx()).unwrap().unwrap();
    assert_eq!(removed.media.len(), 1);
    reopens(&removed);
}

#[test]
fn the_inspector_writes_name_opacity_and_transform() {
    let p = open(&base());
    let look = ClipLook {
        name: Some(" Wide ".into()),
        opacity: Some(50.0),
        scale: Some(120.0),
        x: Some(-10.0),
        ..Default::default()
    };
    let next = po::set_clip_look(&p, "v", &look, ctx()).unwrap().unwrap();
    let v = next.clip("v").unwrap();
    assert_eq!(v.title.as_deref(), Some("Wide"));
    assert_eq!(v.opacity, Some(50.0));
    let t = v.transform.as_ref().unwrap();
    assert_eq!((t.scale, t.x, t.y, t.rotation), (Some(120.0), Some(-10.0), None, None));
    reopens(&next);
    // Back to the defaults writes nothing.
    let reset = ClipLook { scale: Some(100.0), x: Some(0.0), ..Default::default() };
    let next2 = po::set_clip_look(&next, "v", &reset, ctx()).unwrap().unwrap();
    assert_eq!(next2.clip("v").unwrap().transform.as_ref().and_then(|t| t.scale), Some(100.0));
    // Out of range and picture-on-sound are refused.
    let bad = ClipLook { opacity: Some(101.0), ..Default::default() };
    assert_eq!(po::set_clip_look(&p, "v", &bad, ctx()).unwrap_err().code, Code::InvalidArgument);
    let bad = ClipLook { rotation: Some(f64::NAN), ..Default::default() };
    assert_eq!(po::set_clip_look(&p, "v", &bad, ctx()).unwrap_err().code, Code::InvalidArgument);
    let on_sound = ClipLook { scale: Some(50.0), ..Default::default() };
    assert_eq!(po::set_clip_look(&p, "a", &on_sound, ctx()).unwrap_err().code, Code::InvalidArgument);
    // A sound clip can be renamed.
    let named = po::set_clip_look(&p, "a", &ClipLook { name: Some("Room tone".into()), ..Default::default() }, ctx());
    assert!(named.unwrap().is_some());
}

#[test]
fn a_locked_track_refuses_the_inspector() {
    let mut v = base();
    v["trackState"] = json!({"video:1": {"locked": true}});
    let p = open(&v);
    let e = po::set_clip_look(&p, "v", &ClipLook { opacity: Some(10.0), ..Default::default() }, ctx()).unwrap_err();
    assert_eq!(e.code, Code::TrackLocked);
}

#[test]
fn track_mix_mute_and_solo_use_the_reference_key() {
    let p = open(&base());
    let muted = po::set_track_mix(&p, 1, MixPatch { mute: Some(true), ..Default::default() }, ctx()).unwrap().unwrap();
    assert_eq!(muted.track_mix.as_ref().unwrap()["-1"].mute, Some(true));
    reopens(&muted);
    assert!(
        po::set_track_mix(&muted, 1, MixPatch { mute: Some(true), ..Default::default() }, ctx()).unwrap().is_none()
    );
    let soloed =
        po::set_track_mix(&muted, 2, MixPatch { solo: Some(true), ..Default::default() }, ctx()).unwrap().unwrap();
    assert_eq!(soloed.track_mix.as_ref().unwrap()["-2"].solo, Some(true));
    let cleared =
        po::set_track_mix(&soloed, 1, MixPatch { mute: Some(false), ..Default::default() }, ctx()).unwrap().unwrap();
    assert!(!cleared.track_mix.as_ref().unwrap().contains_key("-1"), "an all-default mix is removed");
    assert_eq!(po::set_track_mix(&p, 0, MixPatch::default(), ctx()).unwrap_err().code, Code::InvalidArgument);
}

#[test]
fn track_gain_and_pan_are_stored_in_range_and_unity_is_absent() {
    let p = open(&base());
    let patch = |gain, pan| MixPatch { gain, pan, ..Default::default() };
    let set = po::set_track_mix(&p, 1, patch(Some(50.0), Some(-30.0)), ctx()).unwrap().unwrap();
    let mix = &set.track_mix.as_ref().unwrap()["-1"];
    assert_eq!((mix.gain, mix.pan), (Some(50.0), Some(-30.0)));
    reopens(&set);
    let back = po::set_track_mix(&set, 1, patch(Some(100.0), Some(0.0)), ctx()).unwrap().unwrap();
    assert!(back.track_mix.is_none(), "unity gain and centre pan are the defaults, stored as absent");
    for bad in
        [patch(Some(201.0), None), patch(Some(-1.0), None), patch(None, Some(100.5)), patch(Some(f64::NAN), None)]
    {
        assert_eq!(po::set_track_mix(&p, 1, bad, ctx()).unwrap_err().code, Code::InvalidArgument);
    }
}

#[test]
fn tracks_are_added_and_removed_only_when_empty() {
    let mut v = base();
    v["trackState"] = json!({"audio:-3": {"locked": true}});
    v["trackMix"] = json!({"-3": {"mute": true}});
    let p = open(&v);
    assert_eq!(po::track_count(&p, TrackKind::Video), 4);
    assert_eq!(po::track_count(&p, TrackKind::Audio), 3);
    let more = po::set_track_count(&p, TrackKind::Video, 6, ctx()).unwrap().unwrap();
    assert_eq!(po::track_count(&more, TrackKind::Video), 6);
    reopens(&more);
    let fewer = po::set_track_count(&p, TrackKind::Audio, 2, ctx()).unwrap().unwrap();
    assert_eq!(po::track_count(&fewer, TrackKind::Audio), 2);
    assert!(fewer.track_state.is_none(), "the removed track's state goes with it");
    assert!(fewer.track_mix.is_none(), "and its mix");
    reopens(&fewer);
    let refused = po::set_track_count(&p, TrackKind::Video, 0, ctx()).unwrap_err();
    assert_eq!(refused.code, Code::InvalidTrackCounts);
    let mut v2 = base();
    v2["clips"][0]["track"] = json!(3);
    let p2 = open(&v2);
    let e = po::set_track_count(&p2, TrackKind::Video, 2, ctx()).unwrap_err();
    assert_eq!(e.code, Code::Refused);
    assert!(e.message.contains("V3"), "{}", e.message);
}

#[test]
fn each_operation_is_one_undo_step() {
    let p = open(&base());
    let mut ed = Editor::new(p.clone());
    assert!(ed.apply(|p, c, _| po::add_media(p, vec![media("n", "N")], c)).unwrap());
    assert!(
        ed.apply(|p, c, _| po::set_clip_look(p, "v", &ClipLook { opacity: Some(25.0), ..Default::default() }, c))
            .unwrap()
    );
    assert!(ed.apply(|p, c, _| po::set_track_count(p, TrackKind::Audio, 5, c)).unwrap());
    assert_eq!(ed.undo_depth(), 3);
    assert!(ed.undo() && ed.undo() && ed.undo());
    assert_eq!(ed.project(), &p);
    assert!(ed.redo());
    assert_eq!(ed.project().media.len(), 2);
}

#[test]
fn a_blocked_session_refuses_them() {
    let p = open(&base());
    let blocked = Ctx { block: Some("stopped"), ..ctx() };
    assert_eq!(po::add_media(&p, vec![media("n", "N")], blocked).unwrap_err().code, Code::Refused);
    assert_eq!(po::set_track_count(&p, TrackKind::Video, 5, blocked).unwrap_err().code, Code::Refused);
}

#[test]
fn source_marks_are_stored_on_the_media_item_and_checked() {
    use splice_model::schema::SourceMarks;
    let p = open(&base());
    let marks = |i: f64, o: f64| SourceMarks {
        mark_in: Some(Time::from_secs_f64(i).unwrap()),
        mark_out: Some(Time::from_secs_f64(o).unwrap()),
        extra: Default::default(),
    };
    let patch = MediaPatch { source_marks: Some(Some(marks(1.0, 2.0))), ..Default::default() };
    let marked = po::update_media(&p, &[MediaId::from("m")], &patch, ctx()).unwrap().unwrap();
    assert_eq!(marked.media[0].source_marks.as_ref().unwrap().mark_in, Some(Time::from_secs(1)));
    reopens(&marked);
    // Out before In, or past the item's 60 s, is refused.
    let bad = MediaPatch { source_marks: Some(Some(marks(2.0, 1.0))), ..Default::default() };
    assert_eq!(po::update_media(&p, &[MediaId::from("m")], &bad, ctx()).unwrap_err().code, Code::InvalidMedia);
    let bad = MediaPatch { source_marks: Some(Some(marks(1.0, 61.0))), ..Default::default() };
    assert_eq!(po::update_media(&p, &[MediaId::from("m")], &bad, ctx()).unwrap_err().code, Code::InvalidMedia);
    // Clearing removes them.
    let clear = MediaPatch { source_marks: Some(None), ..Default::default() };
    let cleared = po::update_media(&marked, &[MediaId::from("m")], &clear, ctx()).unwrap().unwrap();
    assert!(cleared.media[0].source_marks.is_none());
}

#[test]
fn an_adjustment_clip_goes_above_what_it_overlaps_or_on_the_track_it_is_dropped_on() {
    // Clips on V1 (0–2 s) and V3 (1–4 s): made at 1.6 s it overlaps both, so it goes on V4.
    let mut v = base();
    v["clips"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id": "w", "mediaId": "m", "type": "video", "track": 3, "start": 1, "duration": 3, "in": 0}));
    let p = open(&v);
    let at = Time::from_secs_f64(1.6).unwrap();
    let ids = (splice_model::ClipId::from("adj"), MediaId::from("adj-media"));
    let made = po::add_adjustment_clip(&p, ids.clone(), at, None, ctx()).unwrap().unwrap();
    let c = made.clip("adj").unwrap();
    assert_eq!(c.track, splice_model::schema::TrackRef::video(4).unwrap());
    assert_eq!(c.start, at);
    assert_eq!(c.duration, Time::from_secs_f64(5.0).unwrap(), "five seconds");
    let m = made.media_of(c).unwrap();
    assert_eq!(m.adjustment, Some(true));
    assert_eq!(m.native_generator, Some(po::ADJUSTMENT_GENERATOR));
    assert_eq!(m.src, "");
    reopens(&made);
    // Dropped on V2, free there: on V2. On V1, which has a clip there: refused.
    let on2 =
        po::add_adjustment_clip(&p, ids.clone(), at, splice_model::schema::TrackRef::video(2), ctx()).unwrap().unwrap();
    assert_eq!(on2.clip("adj").unwrap().track.index(), 2);
    let e = po::add_adjustment_clip(&p, ids.clone(), at, splice_model::schema::TrackRef::video(1), ctx()).unwrap_err();
    assert_eq!(e.code, Code::Refused);
    // Past every clip: V1.
    let late = po::add_adjustment_clip(&p, ids, Time::from_secs_f64(10.0).unwrap(), None, ctx()).unwrap().unwrap();
    assert_eq!(late.clip("adj").unwrap().track.index(), 1);
}

#[test]
fn making_an_adjustment_clip_is_one_undo_step() {
    let mut ed = Editor::new(open(&base()));
    let ids = (splice_model::ClipId::from("adj"), MediaId::from("adj-media"));
    assert!(ed.apply(|p, c, _| po::add_adjustment_clip(p, ids, Time::ZERO, None, c)).unwrap());
    assert_eq!(ed.project().clips.len(), 3);
    assert_eq!(ed.project().media.len(), 2);
    assert!(ed.undo());
    assert_eq!(ed.project().clips.len(), 2);
    assert_eq!(ed.project().media.len(), 1);
}
