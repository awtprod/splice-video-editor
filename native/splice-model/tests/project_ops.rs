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

fn read(v: &Value) -> splice_model::Result<ValidProject> {
    import_reference(v, ImportOptions::default()).and_then(|i| i.valid())
}

fn open(v: &Value) -> ValidProject {
    read(v).expect("valid")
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
    assert_eq!((relinked.media[1].offline, &relinked.media[1].original_src), (None, &None));
    reopens(&relinked);
    // Where the item named an original beside its proxy, the chosen file is that now.
    let mut proxied = base();
    proxied["media"][0]["originalSrc"] = json!("gone.mov");
    proxied["media"][0]["path"] = json!("card/gone.mov");
    let mut ed = Editor::new(open(&proxied));
    let patch = MediaPatch { src: Some("found.mov".into()), ..Default::default() };
    assert!(ed.apply(|p, c, _| po::update_media(p, &[MediaId::from("m")], &patch, c)).unwrap());
    let m = &ed.project().media[0];
    assert_eq!((&*m.src, m.original_src.as_deref(), &m.path), ("found.mov", Some("found.mov"), &None));
    reopens(ed.project());
    assert!(ed.undo());
    assert_eq!(*ed.project(), open(&proxied));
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
    let at = |t: i64, value: f64| AutomationPoint {
        time: secs(t),
        value,
        ease: None,
        duck: None,
        extra: Default::default(),
    };
    let set = po::set_track_automation(&p, 1, false, vec![at(2, 50.0), at(0, 100.0)], ctx()).unwrap().unwrap();
    let set = po::set_track_automation(&set, 1, true, vec![at(1, -100.0)], ctx()).unwrap().unwrap();
    let keys = set.track_mix.as_ref().unwrap()["-1"].keyframes.clone().unwrap();
    assert_eq!(keys.volume, Some(vec![at(0, 100.0), at(2, 50.0)]));
    assert_eq!(keys.pan, Some(vec![at(1, -100.0)]));
    reopens(&set);
    // Which points ducking made is kept in the file, and is true or false there.
    let made = AutomationPoint { duck: Some(true), ..at(3, 10.0) };
    let ducked = po::set_track_automation(&set, 1, false, vec![at(0, 100.0), made], ctx()).unwrap().unwrap();
    reopens(&ducked);
    let mut v = base();
    v["trackMix"] = json!({"-1": {"keyframes": {"volume": [{"time": 1, "value": 50, "duck": true}]}}});
    let read = open(&v).track_mix.as_ref().unwrap()["-1"].keyframes.clone().unwrap().volume.unwrap();
    assert_eq!(read[0].duck, Some(true));
    v["trackMix"]["-1"]["keyframes"]["volume"][0]["duck"] = json!("yes");
    let e = import_reference(&v, ImportOptions::default()).and_then(|i| i.valid()).unwrap_err();
    assert_eq!(e.message, "In track volume keyframes, \"duck\" is true or false.");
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

/// What other applications' files do not carry is named: an input colour through its subclips.
/// A LUT in its place is the reference's to report, which says nothing of a subclip's own.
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
    assert_eq!(of(own), None);
    assert_eq!(of(json!({"id": "s", "parentMediaId": "gone"})), None);
    assert_eq!(of(json!({"id": "s", "parentMediaId": "s"})), None);
}

/// A file's input is the file's in every sequence that cuts it: the copies nested sequences
/// hold, at any depth, change in the same step; other files there do not.
#[test]
fn an_items_input_reaches_its_copies_in_nests() {
    use splice_model::edit::project_ops::{MediaInput, set_media_inputs};
    use splice_model::input_color::InputColor;
    let nest = |id: &str, p: Value| json!({"id": id, "name": id, "src": "", "type": "video", "duration": 2, "nestedProject": p});
    let sub = json!({"id": "sub", "name": "Sub", "src": "m.mov", "type": "video", "duration": 5, "parentMediaId": "m",
                     "subclipIn": 1});
    let other = json!({"id": "o", "name": "O", "src": "o.mov", "type": "video", "duration": 9});
    let mut deep = base();
    deep["media"][0]["id"] = json!("other-id");
    deep["clips"] =
        json!([{"id": "v", "mediaId": "other-id", "type": "video", "track": 1, "start": 0, "duration": 2, "in": 0}]);
    let mut inner = base();
    let mut parts = [sub.clone(), sub.clone()];
    for (part, key) in parts.iter_mut().zip(["subclipIn", "subclipOut"]) {
        part["id"] = json!(key);
        part["name"] = json!(key);
        part[key] = json!(3);
    }
    inner["media"].as_array_mut().unwrap().extend([sub.clone(), other.clone(), nest("n2", deep)]);
    inner["media"].as_array_mut().unwrap().extend(parts);
    let mut v = base();
    v["media"].as_array_mut().unwrap().extend([sub, other, nest("n", inner)]);
    let mut ed = Editor::new(open(&v));
    let before = ed.project().clone();
    let inputs = |p: &ValidProject| -> Vec<(String, Option<String>)> {
        fn walk(p: &splice_model::Project, at: &str, out: &mut Vec<(String, Option<String>)>) {
            for m in &p.media {
                match m.nested_project.as_deref() {
                    Some(n) => walk(n, &format!("{at}{}/", m.name), out),
                    None => out.push((format!("{at}{}", m.name), m.input_color.as_ref().map(|c| c.space.clone()))),
                }
            }
        }
        let mut out = Vec::new();
        walk(p, "", &mut out);
        out
    };
    let set = [(MediaId::from("m"), MediaInput::Color(InputColor::new("sony-slog3")))];
    // A subclip's own input reaches its copy, not other parts of the file.
    let part = [(MediaId::from("sub"), MediaInput::Color(InputColor::new("sony-slog3")))];
    assert!(ed.apply(|p, c, _| set_media_inputs(p, &part, c)).unwrap());
    let with: Vec<String> = inputs(ed.project()).into_iter().filter(|i| i.1.is_some()).map(|i| i.0).collect();
    assert_eq!(with, ["Sub", "n/Sub"]);
    assert!(ed.undo());
    assert!(ed.apply(|p, c, _| set_media_inputs(p, &set, c)).unwrap());
    reopens(ed.project());
    let slog = Some("sony-slog3".to_string());
    let want = |name: &str| if name.ends_with('M') { slog.clone() } else { None };
    let now = inputs(ed.project());
    assert_eq!(now.len(), 9, "{now:?}");
    assert!(now.iter().all(|(name, input)| *input == want(name)), "{now:?}");
    assert!(ed.undo());
    assert_eq!(*ed.project(), before, "one step");
}

/// A relinked item asks its new file what colour it names, in the project itself: the answer goes
/// into the states that asked and no other, however often the item is relinked meanwhile, inside
/// nests, and after the project was closed; a colour chosen meanwhile stays.
#[test]
fn only_the_states_that_asked_get_the_new_files_colour() {
    use splice_model::edit::project_ops::{MediaInput, set_media_inputs};
    use splice_model::input_color::{InputColor, asks};
    let word = |s: &str| InputColor { detected: true, ..InputColor::new(s) };
    let id = || MediaId::from("m");
    let relink = |ed: &mut Editor, to: &str| {
        let patch = MediaPatch { src: Some(to.into()), ..Default::default() };
        assert!(ed.apply(|p, c, _| po::update_media(p, &[id()], &patch, c)).unwrap());
    };
    let set =
        |ed: &mut Editor, i: MediaInput| ed.apply(|p, c, _| set_media_inputs(p, &[(id(), i.clone())], c)).unwrap();
    fn says(m: &Media) -> &str {
        let c = m.input_color.as_ref().map(|c| c.space.as_str());
        if asks(m) { "?" } else { c.unwrap_or("-") }
    }
    let now = |ed: &Editor| says(&ed.project().media[0]).to_string();
    let answer =
        |ed: &mut Editor, src: &str, c: Option<&str>| ed.file_colour(&|m: &Media| m.src == src, c.map(word).as_ref());
    let mut ed = Editor::new(open(&base()));
    let first = ed.project().clone();
    // An item that never had a file's word does not ask for one.
    relink(&mut ed, "n.mov");
    assert!(!answer(&mut ed, "n.mov", Some("pq")) && now(&ed) == "-");
    ed.undo();
    set(&mut ed, MediaInput::Color(word("hlg")));
    // Two relinks before either file is read, the first one's answer last.
    relink(&mut ed, "a.mov");
    relink(&mut ed, "b.mov");
    assert_eq!(now(&ed), "?");
    assert!(answer(&mut ed, "b.mov", Some("sony-slog3")) && now(&ed) == "sony-slog3");
    assert!(answer(&mut ed, "a.mov", Some("arri-logc4")) && now(&ed) == "sony-slog3");
    assert!(!answer(&mut ed, "b.mov", Some("pq")), "asked once");
    reopens(ed.project());
    relink(&mut ed, "m.mov");
    assert!(answer(&mut ed, "m.mov", Some("panasonic-vlog")));
    for want in ["sony-slog3", "arri-logc4", "hlg", "-"] {
        assert!(ed.undo());
        assert_eq!(now(&ed), want);
    }
    assert_eq!(*ed.project(), first, "as it was opened");
    // A file that names nothing has answered too; so has one with a colour of a newer version.
    while ed.redo() {}
    for nothing in [None, Some("sony-slog9")] {
        relink(&mut ed, "c.mov");
        assert!(answer(&mut ed, "c.mov", nothing) && now(&ed) == "-");
        ed.undo();
    }
    // Edits since the relink, one of them undone: every one of those states gets the word.
    relink(&mut ed, "r.mov");
    for name in ["x", "y", "z"] {
        let patch = MediaPatch { name: Some(name.into()), ..Default::default() };
        assert!(ed.apply(|p, c, _| po::update_media(p, &[id()], &patch, c)).unwrap());
    }
    ed.undo();
    assert!(answer(&mut ed, "r.mov", Some("hlg")));
    ed.redo();
    for _ in 0..4 {
        assert_eq!(now(&ed), "hlg", "{}", ed.project().media[0].name);
        ed.undo();
    }
    assert_eq!(now(&ed), "panasonic-vlog", "before the relink");
    // A choice ends the question; asking again is no edit.
    relink(&mut ed, "d.mov");
    assert!(!set(&mut ed, MediaInput::Ask));
    set(&mut ed, MediaInput::Color(InputColor::new("canon-clog3")));
    let chosen = ed.project().clone();
    assert!(!asks(&chosen.media[0]));
    assert!(answer(&mut ed, "d.mov", Some("pq")), "the step before it had asked");
    assert_eq!(*ed.project(), chosen);
    ed.undo();
    assert_eq!(now(&ed), "pq");
    // Closed before the answer, in a nest too; a file edited by hand does not get two inputs.
    relink(&mut ed, "e.mov");
    let mut v: Value = serde_json::from_str(&save_native(ed.project())).unwrap();
    assert_eq!(v["media"][0]["inputColorAsk"], true);
    let inner = v.clone();
    let mut nest = v["media"][0].clone();
    nest.as_object_mut().unwrap().remove("inputColorAsk");
    for (key, to) in [("id", json!("n")), ("src", json!("")), ("nestedProject", inner)] {
        nest[key] = to;
    }
    let mut both = v["media"][0].clone();
    both["id"] = json!("both");
    both["inputLut"] = json!(lut(2));
    let mut silent = v["media"][0].clone();
    silent["id"] = json!("silent");
    silent.as_object_mut().unwrap().remove("inputColorAsk");
    v["media"].as_array_mut().unwrap().extend([nest, both, silent]);
    let mut ed = Editor::new(ValidProject::check(open_native(&v.to_string()).unwrap()).unwrap());
    assert!(answer(&mut ed, "e.mov", Some("pq")));
    let p = ed.project();
    assert_eq!((now(&ed), says(&p.media[1].nested_project.as_ref().unwrap().media[0])), ("pq".into(), "pq"));
    assert!(p.media[2].input_color.is_none() && p.media[2].input_lut.is_some());
    assert_eq!(says(&p.media[3]), "-", "the same file, but this item did not ask");
    reopens(p);
}

const ITEMS: usize = 10;

fn lut(size: usize) -> splice_model::schema::Lut {
    let n = size * size * size * 3;
    let data: Vec<f64> = (0..n).map(|i| i as f64 / n as f64).collect();
    serde_json::from_value(json!({"size": size, "data": data})).unwrap()
}

/// `ITEMS` picture files with a clip of each; `item` and `clip` are added to every one.
fn many(item: &Value, clip: &Value) -> Value {
    let merged = |mut v: Value, more: &Value| {
        v.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        v
    };
    let media: Vec<Value> = (0..ITEMS)
        .map(|i| {
            let m = json!({"id": format!("m{i}"), "name": format!("M{i}"), "src": format!("m{i}.mov"),
                           "type": "video", "duration": 60});
            merged(m, item)
        })
        .collect();
    let clips: Vec<Value> = (0..ITEMS)
        .map(|i| {
            let c = json!({"id": format!("c{i}"), "mediaId": format!("m{i}"), "type": "video", "track": 1,
                           "start": i * 2, "duration": 2, "in": 0});
            merged(c, clip)
        })
        .collect();
    json!({"name": "P", "width": 1920, "height": 1080, "fps": 25, "media": media, "clips": clips})
}

/// Every LUT of the project, those of its nests too.
fn held(p: &splice_model::Project) -> Vec<std::sync::Arc<splice_model::schema::Lut>> {
    let mut out: Vec<std::sync::Arc<splice_model::schema::Lut>> =
        p.media.iter().filter_map(|m| m.input_lut.clone()).collect();
    out.extend(p.clips.iter().filter_map(|c| c.color.as_ref()?.lut.clone()));
    out.extend(p.media.iter().filter_map(|m| m.nested_project.as_deref()).flat_map(held));
    out
}

/// Opening a project makes equal LUTs one, wherever they are, and says no to a bad one.
#[test]
fn a_projects_equal_luts_are_one_after_opening() {
    use std::sync::Arc;
    let (a, b) = (json!(lut(3)), json!(lut(2)));
    let mut v = many(&json!({"inputLut": a}), &json!({"color": {"lut": a}}));
    v["media"][1]["inputLut"] = b.clone();
    let inner = many(&json!({"inputLut": a}), &json!({}));
    v["media"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id": "n", "name": "N", "src": "", "type": "video", "duration": 10, "nestedProject": inner}));
    let opened = open(&v);
    let again = open_native(&save_native(&opened)).unwrap();
    assert_eq!(&again, opened.project());
    for p in [opened.project(), &again] {
        let luts = held(p);
        assert_eq!(luts.len(), 3 * ITEMS);
        let mut kinds: Vec<_> = luts.iter().map(Arc::as_ptr).collect();
        kinds.sort();
        kinds.dedup();
        assert_eq!(kinds.len(), 2, "one of each");
        assert_eq!((p.media[1].input_lut.as_ref().unwrap().size, luts[0].size), (2, 3));
    }
    // The same samples under another title or over another domain are another LUT.
    let mut two = many(&json!({"inputLut": b}), &json!({}));
    two["media"][1]["inputLut"]["title"] = json!("Show");
    two["media"][2]["inputLut"]["domainMax"] = json!([2, 2, 2]);
    let luts = held(open(&two).project());
    assert!(!Arc::ptr_eq(&luts[0], &luts[1]) && !Arc::ptr_eq(&luts[0], &luts[2]) && Arc::ptr_eq(&luts[0], &luts[3]));
    assert_eq!((luts[1].extra["title"].as_str(), luts[2].domain_max), (Some("Show"), Some([2.0; 3])));
    assert_eq!((luts[0].extra.get("title"), luts[0].domain_max), (None, None));
    // One bad copy among good ones is refused, in an item, a clip and a nest.
    let mut bad = a.clone();
    bad["data"][5] = json!(9.0);
    let places: [&dyn Fn(&mut Value) -> &mut Value; 3] =
        [&|v| &mut v["media"][7]["inputLut"], &|v| &mut v["clips"][7]["color"]["lut"], &|v| {
            &mut v["media"][ITEMS]["nestedProject"]["media"][7]["inputLut"]
        }];
    for place in places {
        let mut v = v.clone();
        *place(&mut v) = bad.clone();
        assert!(read(&v).is_err(), "refused");
    }
    // And by an edit.
    let bad: Arc<splice_model::schema::Lut> = Arc::new(serde_json::from_value(bad).unwrap());
    let e = po::set_media_inputs(&opened, &[("m4".into(), po::MediaInput::Lut(bad))], ctx()).unwrap_err();
    assert_eq!(
        e.code,
        read(&{
            let mut v = v.clone();
            v["media"][4]["inputLut"]["data"][5] = json!(9.0);
            v
        })
        .unwrap_err()
        .code
    );
    assert_ne!(e.code, Code::Refused);
}

/// A bin named `A/B` where `A` does not exist makes `A` too, in one undo step: a bin without its
/// parent is listed nowhere.
#[test]
fn a_bin_with_a_missing_parent_makes_the_parent() {
    let mut ed = Editor::new(open(&base()));
    assert!(ed.apply(|p, c, _| po::add_bin(p, "Day1/Takes/Wide", c)).unwrap());
    assert_eq!(
        ed.project().bins.as_deref(),
        Some(&["Day1".to_string(), "Day1/Takes".into(), "Day1/Takes/Wide".into()][..])
    );
    reopens(ed.project());
    // A bin that exists changes nothing.
    assert!(!ed.apply(|p, c, _| po::add_bin(p, "Day1/Takes", c)).unwrap());
    assert!(ed.undo());
    assert!(ed.project().bins.as_ref().is_none_or(|b| b.is_empty()));
}

/// Relinking an item reaches the copies the nested sequences hold, at any depth, in the same
/// step: the ones naming the old file, not the ones naming another file. An item that lives only
/// inside a nest can be relinked too.
#[test]
fn a_relink_reaches_the_copies_in_nests() {
    let nest = |id: &str, p: Value| json!({"id": id, "name": id, "src": "", "type": "video", "duration": 2, "nestedProject": p});
    let mut deep = base();
    deep["media"][0]["src"] = json!("old.mov");
    deep["media"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id": "only", "name": "only", "src": "lost.mov", "type": "video", "duration": 4}));
    let mut elsewhere = base();
    elsewhere["media"][0]["src"] = json!("other-file.mov");
    let mut inner = base();
    inner["media"][0]["src"] = json!("old.mov");
    inner["media"].as_array_mut().unwrap().push(nest("n2", deep));
    let mut v = base();
    v["media"][0]["src"] = json!("old.mov");
    v["media"].as_array_mut().unwrap().extend([nest("n", inner), nest("x", elsewhere)]);
    let mut ed = Editor::new(open(&v));
    let before = ed.project().clone();
    let srcs = |p: &ValidProject, id: &str| -> Vec<String> {
        fn walk(p: &splice_model::Project, id: &str, out: &mut Vec<String>) {
            for m in &p.media {
                if m.id.as_str() == id {
                    out.push(m.src.clone());
                }
                if let Some(n) = m.nested_project.as_deref() {
                    walk(n, id, out);
                }
            }
        }
        let mut out = Vec::new();
        walk(p.project(), id, &mut out);
        out
    };
    let relink = |ed: &mut Editor, id: &str, to: &str| {
        let patch = MediaPatch { src: Some(to.into()), ..Default::default() };
        ed.apply(|p, c, _| po::update_media(p, &[MediaId::from(id)], &patch, c)).unwrap()
    };
    assert!(relink(&mut ed, "m", "new.mov"));
    // The top, the copy in `n`, the one in `n2` inside it; the copy that named another file stays.
    assert_eq!(srcs(ed.project(), "m"), ["new.mov", "new.mov", "new.mov", "other-file.mov"]);
    reopens(ed.project());
    assert!(ed.undo());
    assert_eq!(*ed.project(), before, "one undo step");
    // An item that only a nest holds.
    assert!(relink(&mut ed, "only", "found.mov"));
    assert_eq!(srcs(ed.project(), "only"), ["found.mov"]);
}
