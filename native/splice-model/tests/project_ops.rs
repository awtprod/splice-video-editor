//! The operations the native application adds (`edit::project_ops`): the media pool, bins,
//! relinking, the inspector's clip writes, track mix and track counts. Each result must reopen
//! through the native format, and each is one undo step through the session.

use serde_json::{Value, json};
use splice_model::edit::ops::{self, Ctx};
use splice_model::edit::project_ops::{self as po, ClipLook, ClipSound, MediaPatch, MixPatch};
use splice_model::edit::session::Editor;
use splice_model::migrate::{ImportOptions, import_reference, open_native, save_native};
use splice_model::schema::{AudioFx, AudioTransition, AutomationPoint, ChannelMap, Media, MediaKind, TrackKind};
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

fn secs(s: i64) -> Time {
    Time::from_ratio(s, 1).expect("in range")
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

#[test]
fn a_clips_sound_is_set_within_its_ranges_and_defaults_are_absent() {
    let p = open(&base());
    let boost = AudioFx { boost: Some(24.0), ..Default::default() };
    let sound = ClipSound {
        volume: Some(150.0),
        fade_in: Some(secs(1)),
        channel_map: Some(ChannelMap::Left),
        fx: Some(Some(boost.clone())),
        ..Default::default()
    };
    let set = po::set_clip_sound(&p, "a", &sound, ctx()).unwrap().unwrap();
    let c = set.clip("a").unwrap();
    assert_eq!((c.volume, c.fade_in, c.fade_out), (Some(150.0), Some(secs(1)), None));
    assert_eq!((&c.channel_map, &c.audio_fx), (&Some(ChannelMap::Left), &Some(boost)));
    reopens(&set);
    let back = ClipSound {
        fade_in: Some(Time::ZERO),
        channel_map: Some(ChannelMap::Stereo),
        fx: Some(Some(AudioFx::default())),
        ..Default::default()
    };
    let plain = po::set_clip_sound(&set, "a", &back, ctx()).unwrap().unwrap();
    let c = plain.clip("a").unwrap();
    assert_eq!((c.fade_in, &c.channel_map, &c.audio_fx), (None, &None, &None));
    let refused = |p: &ValidProject, id: &str, s: ClipSound| po::set_clip_sound(p, id, &s, ctx()).unwrap_err().code;
    for v in [201.0, -1.0, f64::NAN] {
        assert_eq!(refused(&p, "a", ClipSound { volume: Some(v), ..Default::default() }), Code::InvalidArgument);
    }
    let long = ClipSound { fade_out: Some(secs(3)), ..Default::default() };
    assert_eq!(refused(&p, "a", long), Code::InvalidArgument, "a fade longer than its clip");
    let loud = AudioFx { boost: Some(37.0), ..Default::default() };
    assert!(po::set_clip_sound(&p, "a", &ClipSound { fx: Some(Some(loud)), ..Default::default() }, ctx()).is_err());
    let mut v = base();
    v["trackState"] = json!({"audio:-1": {"locked": true}});
    let locked = open(&v);
    // Every setting, one that is at its value already too: the lock is what is told.
    for sound in [
        ClipSound { volume: Some(50.0), ..Default::default() },
        ClipSound { fade_in: Some(secs(1)), ..Default::default() },
        ClipSound { fade_out: Some(Time::ZERO), ..Default::default() },
        ClipSound { channel_map: Some(ChannelMap::Stereo), ..Default::default() },
        ClipSound { transition: Some(AudioTransition::Auto), ..Default::default() },
        ClipSound { fx: Some(None), ..Default::default() },
    ] {
        assert_eq!(refused(&locked, "a", sound.clone()), Code::TrackLocked, "{sound:?}");
    }
}

#[test]
fn track_and_master_effects_are_stored_and_removed_and_only_tracks_boost() {
    let p = open(&base());
    let boost = AudioFx { boost: Some(6.0), ..Default::default() };
    let set = po::set_track_fx(&p, 1, Some(boost.clone()), ctx()).unwrap().unwrap();
    assert_eq!(set.track_mix.as_ref().unwrap()["-1"].fx, Some(boost.clone()));
    reopens(&set);
    let cleared = po::set_track_fx(&set, 1, None, ctx()).unwrap().unwrap();
    assert!(cleared.track_mix.is_none());
    let eq: AudioFx =
        serde_json::from_value(json!({"eq": {"bands": [{"type": "peak", "freq": 1000, "gain": 3}]}})).unwrap();
    let master = po::set_master_fx(&p, Some(eq.clone()), ctx()).unwrap().unwrap();
    assert_eq!(master.master_fx, Some(eq));
    reopens(&master);
    assert!(po::set_master_fx(&master, None, ctx()).unwrap().unwrap().master_fx.is_none());
    assert!(po::set_master_fx(&p, Some(boost), ctx()).is_err(), "the master bus has no boost");
}

#[test]
fn track_automation_is_kept_in_order_and_in_range() {
    let p = open(&base());
    let at = |t: i64, value: f64| AutomationPoint { time: secs(t), value, ease: None, extra: Default::default() };
    let set = po::set_track_automation(&p, 1, false, vec![at(2, 50.0), at(0, 100.0)], ctx()).unwrap().unwrap();
    let set = po::set_track_automation(&set, 1, true, vec![at(1, -100.0)], ctx()).unwrap().unwrap();
    let keys = set.track_mix.as_ref().unwrap()["-1"].keyframes.clone().unwrap();
    assert_eq!(keys.volume, Some(vec![at(0, 100.0), at(2, 50.0)]));
    assert_eq!(keys.pan, Some(vec![at(1, -100.0)]));
    reopens(&set);
    let none = po::set_track_automation(&set, 1, true, Vec::new(), ctx()).unwrap().unwrap();
    let none = po::set_track_automation(&none, 1, false, Vec::new(), ctx()).unwrap().unwrap();
    assert!(none.track_mix.is_none(), "no points: the fader and the pan apply again");
    let many = (0..=po::MAX_AUTOMATION_POINTS as i64).map(|i| at(i, 1.0)).collect();
    for (pan, bad) in [
        (false, vec![at(0, 201.0)]),
        (true, vec![at(0, -101.0)]),
        (false, vec![at(0, f64::NAN)]),
        (false, vec![at(-1, 1.0)]),
        (false, vec![at(1, 1.0), at(1, 2.0)]),
        (false, many),
    ] {
        assert_eq!(po::set_track_automation(&p, 1, pan, bad, ctx()).unwrap_err().code, Code::InvalidArgument);
    }
}

#[test]
fn a_cuts_unused_footage_is_counted_in_whole_frames() {
    let mut v = base();
    // The first clip ends 10 frames before its 60 s source does; the second starts 5 frames in.
    v["clips"] = json!([
        {"id": "x", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 2, "in": 57.6},
        {"id": "y", "mediaId": "m", "type": "video", "track": 1, "start": 2, "duration": 2, "in": 0.2}
    ]);
    let p = open(&v);
    let (x, y) = (p.clip("x").unwrap(), p.clip("y").unwrap());
    let before = ops::clip_before(&p, y).expect("x ends where y starts");
    assert_eq!(before.id, x.id);
    assert_eq!(ops::transition_room(&p, y, Some(before), 100), (5, 10));
    assert_eq!(ops::transition_room(&p, y, Some(before), 4), (4, 4), "never more than asked for");
    assert!(ops::clip_before(&p, x).is_none());
}

#[test]
fn a_kept_fade_never_replaces_volume_keys() {
    use splice_model::edit::Ids;
    use splice_model::edit::multicam::switch_angle;
    use splice_model::schema::ClipKind;
    // A sound that fades in over 0.8 s, cut by a camera switch at 0.2 s: the first piece lies inside the fade.
    let whole = open(&json!({"name": "P", "width": 1920, "height": 1080, "fps": 25, "media": [
        {"id": "dc", "name": "dc", "type": "video", "duration": 3, "src": "", "audioChannels": 2},
        {"id": "mc", "name": "mc", "type": "video", "duration": 3, "src": "",
         "multicam": {"angles": [{"mediaId": "dc"}, {"mediaId": "dc"}], "audioMode": "follow"}}],
        "clips": [
        {"id": "v", "type": "video", "mediaId": "mc", "track": 1, "start": 0, "duration": 2, "in": 0,
         "embeddedAudio": false, "linkGroup": "g"},
        {"id": "a", "type": "audio", "mediaId": "mc", "track": -1, "start": 0, "duration": 2, "in": 0, "linkGroup": "g",
         "fadeIn": 0.8}]}));
    let at = Ctx { time: Time::from_secs_f64(0.2).unwrap(), ..ctx() };
    let cut = switch_angle(&whole, 1, true, at, &mut Ids::counter("n")).unwrap().unwrap().project;
    let id = cut.clips.iter().find(|c| c.kind == ClipKind::Audio && c.start == Time::ZERO).unwrap().id.clone();
    let out = ClipSound { fade_out: Some(Time::from_ratio(3, 25).unwrap()), ..Default::default() };
    // Without keys the kept fade becomes keys.
    let kept = po::set_clip_sound(&cut, id.as_str(), &out, ctx()).unwrap().unwrap();
    let keys = kept.clip(id.as_str()).unwrap().keyframes.as_ref().unwrap()["volume"].len();
    assert!(keys >= 2, "{keys}");
    // With keys of the user's own it is refused, in words.
    let mut keyed = cut.to_project();
    let place = keyed.clips.position(id.as_str()).unwrap();
    keyed.clips.make_mut(place).keyframes = Some(
        serde_json::from_value(json!({"volume": [{"time": "0", "value": 30}, {"time": "1/10", "value": 70}]})).unwrap(),
    );
    let keyed = ValidProject::check(keyed).unwrap();
    let e = po::set_clip_sound(&keyed, id.as_str(), &out, ctx()).unwrap_err();
    assert!(e.code == Code::Refused && e.message.contains("remove the volume keys first"), "{}", e.message);
}

/// The input slot: one step for many items, a LUT or an input colour and never both, kept by the
/// project file with what another version wrote beside it.
#[test]
fn an_items_input_is_a_colour_or_a_lut() {
    use splice_model::edit::project_ops::{MediaInput, set_media_inputs};
    use splice_model::input_color::{Input, InputColor, SPACES, input_of};
    use splice_model::schema::Lut;
    use std::sync::Arc;
    let mut v = base();
    v["media"].as_array_mut().unwrap().extend([
        json!({"id": "n", "name": "N", "src": "n.mov", "type": "video", "duration": 60}),
        json!({"id": "s", "name": "Sound", "src": "s.wav", "type": "audio", "duration": 60}),
        json!({"id": "r", "name": "Raw", "src": "r.braw", "type": "video", "duration": 60, "raw": true}),
        json!({"id": "sub", "name": "Sub", "src": "m.mov", "type": "video", "duration": 5, "parentMediaId": "m",
               "subclipIn": 1}),
    ]);
    let p = open(&v);
    let id = |s: &str| MediaId::from(s);
    let colour = |s: &str| MediaInput::Color(InputColor::new(s));
    let lut: Lut =
        serde_json::from_value(json!({"size": 2, "data": [0,0,0, 1,0,0, 0,1,0, 1,1,0, 0,0,1, 1,0,1, 0,1,1, 1,1,1]}))
            .unwrap();
    let lut = Arc::new(lut);
    let mut ed = Editor::new(p.clone());
    let both = [(id("m"), colour("sony-slog3")), (id("n"), colour("panasonic-vlog"))];
    assert!(ed.apply(|p, c, _| set_media_inputs(p, &both, c)).unwrap());
    let set = ed.project().clone();
    reopens(&set);
    assert_eq!(set.media[0].input_color.as_ref().unwrap().space, "sony-slog3");
    // The same again is no edit; one undo takes both back.
    assert!(!ed.apply(|p, c, _| set_media_inputs(p, &both, c)).unwrap());
    assert!(ed.undo());
    assert_eq!(*ed.project(), p);
    // A LUT takes the colour's place, a colour the LUT's; clearing leaves neither.
    let one = |p: &ValidProject, i: MediaInput| set_media_inputs(p, &[(id("m"), i)], ctx()).unwrap().unwrap();
    let with_lut = one(&set, MediaInput::Lut(lut.clone()));
    reopens(&with_lut);
    assert!(with_lut.media[0].input_lut.is_some() && with_lut.media[0].input_color.is_none());
    let back = one(&with_lut, colour("hlg"));
    assert!(back.media[0].input_lut.is_none() && back.media[0].input_color.is_some());
    assert_eq!(one(&back, MediaInput::Clear).media[0], p.media[0]);
    // Sound and RAW have none; an unknown colour is refused, by the edit and in a file.
    for bad in [(id("s"), colour("hlg")), (id("r"), colour("hlg")), (id("s"), MediaInput::Lut(lut.clone()))] {
        assert_eq!(set_media_inputs(&p, &[bad], ctx()).unwrap_err().code, Code::InvalidMedia);
    }
    let e = set_media_inputs(&p, &[(id("m"), colour("sony-slog9"))], ctx()).unwrap_err();
    assert_eq!(e.code, Code::InvalidSourceColour);
    for bad in [json!({"space": "sony-slog9"}), json!({}), json!("hlg"), json!({"space": "hlg", "fullRange": 1})] {
        let mut v = v.clone();
        v["media"][0]["inputColor"] = bad.clone();
        let read = import_reference(&v, ImportOptions::default()).and_then(|i| i.valid());
        assert!(read.is_err(), "{bad} is refused");
    }
    for (space, _) in SPACES {
        one(&p, colour(space));
    }
    // A subclip without its own takes its parent's; the nearest wins.
    let chain = |p: &ValidProject| match input_of([&*p.media[4], &*p.media[0]]) {
        Some(Input::Color(c)) => c.space.clone(),
        Some(Input::Lut(_)) => "lut".into(),
        None => "none".into(),
    };
    assert_eq!((chain(&p), chain(&set)), ("none".to_string(), "sony-slog3".to_string()));
    let own = set_media_inputs(&set, &[(id("sub"), colour("pq"))], ctx()).unwrap().unwrap();
    assert_eq!(chain(&own), "pq");
    // What another version wrote beside it stays, also through the reference's format.
    let mut v = v.clone();
    v["media"][0]["inputColor"] = json!({"space": "hlg", "note": "kept"});
    let read = open(&v);
    reopens(&read);
    let out = splice_model::migrate::export_reference(&read);
    assert_eq!(out["media"][0]["inputColor"], json!({"space": "hlg", "note": "kept"}));
    assert!(splice_model::migrate::export_reference(&p)["media"][0].get("inputColor").is_none());
    // A new file's range is its own.
    let full = InputColor { full_range: true, ..InputColor::new("panasonic-vlog") };
    let full = one(&p, MediaInput::Color(full));
    let patch = MediaPatch { src: Some("other.mov".into()), ..Default::default() };
    let relinked = po::update_media(&full, &[id("m")], &patch, ctx()).unwrap().unwrap();
    assert!(!relinked.media[0].input_color.as_ref().unwrap().full_range);
}

/// What other applications' files do not carry is named: an input colour through its subclips,
/// a subclip's own LUT (a whole source's LUT is reported with the source).
#[test]
fn an_input_that_is_not_carried_is_named() {
    use splice_model::input_color::not_carried;
    let root = json!({"id": "m", "inputColor": {"space": "sony-slog3"}});
    let lut = json!({"id": "l", "inputLut": {"title": "Show"}});
    let find = |id: &str| [&root, &lut].into_iter().find(|m| m["id"] == id);
    let of = |v: Value| not_carried(Box::leak(Box::new(v)), find);
    let slog = Some("input colour (Sony S-Log3 / S-Gamut3)".to_string());
    assert_eq!(not_carried(&root, find), slog);
    assert_eq!(of(json!({"id": "s", "parentMediaId": "m"})), slog);
    assert_eq!(not_carried(&lut, find), None);
    let own = json!({"id": "s", "parentMediaId": "m", "inputLut": {"title": "Show"}});
    assert_eq!(of(own), Some("input LUT (Show)".into()));
    assert_eq!(of(json!({"id": "s", "parentMediaId": "gone"})), None);
    assert_eq!(of(json!({"id": "s", "parentMediaId": "s"})), None);
}
