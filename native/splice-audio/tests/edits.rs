//! The everyday edits (copy, overwrite paste, paste insert, paste attributes, reverse)
//! on clips with sound settings: what is heard after them, measured in the mix.

use std::sync::Arc;

use serde_json::{Value, json};
use splice_audio::mixer::{Mixer, MixerOptions};
use splice_audio::plan::{Plan, PlanOptions};
use splice_audio::source::MemoryProvider;
use splice_audio::{Layout, plan};
use splice_model::edit::attributes::{Attributes, paste_attributes, retime};
use splice_model::edit::clipboard::{PasteMode, Pasted, Target, copy_clips, paste_clips};
use splice_model::edit::ops::{Ctx, clip_before, split};
use splice_model::edit::{Ids, is_blend};
use splice_model::migrate::{ImportOptions, import_reference};
use splice_model::schema::{Clip, ClipKind};
use splice_model::{ClipId, Time, ValidProject};

/// Low, to be quick: only levels are measured.
const RATE: u32 = 12_000;

fn open(clips: Value, media: Value) -> ValidProject {
    let p = json!({"name": "E", "width": 64, "height": 36, "fps": 25, "media": media, "clips": clips});
    import_reference(&p, ImportOptions::default()).and_then(|i| i.valid()).expect("valid")
}

fn at(seconds: f64) -> Ctx<'static> {
    Ctx { time: Time::from_secs_f64(seconds).unwrap(), selected: None, linking: true, block: None }
}

fn media() -> Value {
    json!([
        {"id": "x", "name": "x", "type": "video", "duration": 20, "src": "x.mov", "audioChannels": 2},
        {"id": "y", "name": "y", "type": "video", "duration": 20, "src": "y.mov", "audioChannels": 2},
        {"id": "z", "name": "z", "type": "video", "duration": 20, "src": "z.mov", "audioChannels": 2},
        // As long as the clips made of it: no frames to spare.
        {"id": "tight", "name": "tight", "type": "video", "duration": 1, "src": "t.mov", "audioChannels": 2}
    ])
}

/// The left side of the mix, `seconds` long: every source is a steady level of its own.
fn heard(p: &ValidProject, seconds: usize) -> Vec<f32> {
    let mut sources = MemoryProvider::new();
    for (id, level, long) in [("x", 0.1f32, 20), ("y", 0.2, 20), ("z", 0.4, 20), ("tight", 0.3, 1)] {
        let side = |s: f32| (0..long * RATE as usize).flat_map(move |_| [s, s * 0.5]);
        sources.insert(id, RATE, 2, side(level).collect::<Vec<f32>>());
    }
    render(p, sources, seconds)
}

fn render(p: &ValidProject, sources: MemoryProvider, seconds: usize) -> Vec<f32> {
    let plan = Arc::new(Plan::new(p, &PlanOptions::default()).expect("plans"));
    let frames = seconds * RATE as usize;
    let mut out = vec![vec![0f32; frames]; 2];
    let options = MixerOptions { rate: RATE, layout: Layout::Stereo, ..Default::default() };
    Mixer::new(plan, Arc::new(sources), options).render(0, &mut out, frames).expect("renders");
    out.remove(0)
}

/// A linked picture and sound, `extra` on the sound and `cut` on the picture.
fn pair(id: &str, media: &str, start: f64, length: f64, source: f64, cut: Value, extra: Value) -> [Value; 2] {
    let one = |kind: &str, more: &Value| {
        let mut c = json!({"id": format!("{id}-{kind}"), "type": kind, "mediaId": media, "start": start,
            "duration": length, "in": source, "track": if kind == "audio" { -1 } else { 1 }, "embeddedAudio": false,
            "linkGroup": id});
        c.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        c
    };
    [one("video", &cut), one("audio", &extra)]
}

/// Everything a sound can have, on two linked pairs with a dissolve between them that the sound
/// follows, and a third after them with a dissolve of the sound's own.
fn scene() -> ValidProject {
    let dissolve = json!({"transition": "dissolve", "transitionDuration": 0.4, "transitionBefore": 0.2});
    let clips = [
        pair("a", "x", 0.0, 2.0, 1.0, json!({}), json!({"fadeIn": 0.4, "volume": 80, "audioFx": {"boost": 6}})),
        pair(
            "b",
            "y",
            2.0,
            2.0,
            1.0,
            dissolve.clone(),
            json!({"channelMap": "right", "pan": -20,
            "keyframes": {"volume": [{"time": 0, "value": 100}, {"time": 1, "value": 20, "ease": true}, {"time": 1.6, "value": 90}]}}),
        ),
        pair("c", "z", 4.0, 2.0, 1.0, json!({}), {
            let mut own = dissolve;
            own["fadeOut"] = json!(0.6);
            own["audioFx"] = json!({"comp": {"threshold": -30, "ratio": 4}});
            own
        }),
    ];
    open(clips.concat().into(), media())
}

fn ids(list: &[&str]) -> Vec<ClipId> {
    list.iter().map(|i| ClipId::from(*i)).collect()
}

fn paste(p: &ValidProject, of: &[&str], mode: PasteMode, time: f64) -> Result<(ValidProject, Pasted), String> {
    let set = copy_clips(p, &ids(of), true).map_err(|e| e.message)?;
    let target = Target { same_document: true, open: &[] };
    let mut made = Pasted::default();
    let next = paste_clips(p, &set, mode, target, at(time), &mut Ids::counter("p"), &mut made);
    Ok((next.map_err(|e| e.message)?.expect("an edit"), made))
}

/// Every transition with a part before its cut has a clip there to come from.
fn no_transition_hangs(p: &ValidProject, what: &str) {
    for c in p.clips.iter().filter(|c| is_blend(&c.transition_kind())) {
        let leads = c.transition_before.is_some_and(|b| b > Time::ZERO);
        assert!(!leads || clip_before(p, c).is_some(), "{what}: {} comes in from a clip that is not there", c.id);
        assert!(plan::sound_in(p, c).is_ok(), "{what}");
    }
}

fn same(a: &[f32], b: &[f32], from: f64, to: f64, what: &str) {
    let (from, to) = ((from * f64::from(RATE)) as usize, (to * f64::from(RATE)) as usize);
    for n in from..to {
        assert!((a[n] - b[n]).abs() < 2e-5, "{what}: {} for {} at {} s", b[n], a[n], n as f64 / f64::from(RATE));
    }
}

#[test]
fn copied_clips_sound_the_same_where_they_are_pasted() {
    let p = scene();
    let before = heard(&p, 16);
    let all = ["a-video", "b-video", "c-video"];
    for mode in [PasteMode::Overwrite, PasteMode::Insert] {
        let (next, made) = paste(&p, &all, mode, 8.0).unwrap();
        assert_eq!(made.clips.len(), 6);
        let after = heard(&next, 16);
        same(&before, &after, 0.0, 8.0, "the originals");
        same(&before[..8 * RATE as usize], &after[8 * RATE as usize..], 0.0, 8.0, "the copies");
        // Setting for setting, but for what a copy has of its own.
        for (old, new) in p.clips.iter().map(|c| (c, next.clip(&made.clips[place(&p, c)]).unwrap())) {
            let bare = |c: &Clip| {
                let mut c = c.clone();
                (c.id, c.link_group, c.start) = ("".into(), None, Time::ZERO);
                c
            };
            assert_eq!(bare(old), bare(new));
        }
        no_transition_hangs(&next, "pasted whole");
    }
    // Without the clip it crosses from, a copy comes in with a cut, on its picture and its sound.
    for id in ["b-video", "c-audio"] {
        let (next, made) = paste(&p, &[id], PasteMode::Overwrite, 8.0).unwrap();
        for c in made.clips.iter().map(|i| next.clip(i).unwrap()) {
            assert_eq!(plan::sound_in(&next, c).unwrap(), None, "{id}");
        }
    }
}

/// Where a clip is in the order a copy keeps (by start, then track).
fn place(p: &ValidProject, c: &Clip) -> usize {
    let mut order: Vec<&Arc<Clip>> = p.clips.iter().collect();
    order.sort_by_key(|c| (c.start, c.track));
    order.iter().position(|o| o.id == c.id).unwrap()
}

#[test]
fn an_overwrite_paste_changes_only_what_is_under_it() {
    let p = scene();
    let before = heard(&p, 8);
    // Two seconds of the first pair and one of a source with nothing to spare, laid from every
    // fifth of a second on: over a cut, up to it, from it on, inside a clip.
    let tight = pair("t", "tight", 20.0, 1.0, 0.0, json!({}), json!({}));
    let mut with_tight = p.to_project();
    let extra = open(tight.to_vec().into(), media());
    with_tight.clips.extend(extra.clips.iter().cloned());
    let p = ValidProject::check(with_tight).unwrap();
    for (of, length) in [("a-video", 2.0), ("t-video", 1.0), ("c-audio", 2.0)] {
        for fifth in 0..30 {
            let from = f64::from(fifth) / 5.0;
            let what = format!("{of} at {from}");
            let (next, _) = paste(&p, &[of], PasteMode::Overwrite, from).unwrap_or_else(|e| panic!("{what}: {e}"));
            no_transition_hangs(&next, &what);
            let after = heard(&next, 8);
            // (A crossfade at an edge of the paste, or cut by it, is within 0.2 s of it or gone with
            // its other half; a compressor takes a little longer to settle.)
            same(&before, &after, 0.0, (from - 0.4).max(0.0), &what);
            let settled = if from + length > 3.8 { from + length + 1.2 } else { from + length + 0.4 };
            if settled < 3.8 {
                same(&before, &after, settled, 3.8, &what);
            }
            // The curve of the clip cut in two goes on where it was.
            let keyed = next.clips.iter().filter(|c| c.kind == ClipKind::Audio && c.pan == Some(-20.0));
            assert!(keyed.clone().all(|c| c.keyframes.as_ref().is_some_and(|k| k.contains_key("volume"))), "{what}");
        }
    }
}

#[test]
fn a_sounds_own_crossfade_goes_with_the_cut_it_was_on() {
    let dissolve = json!({"transition": "dissolve", "transitionDuration": 0.4, "transitionBefore": 0.2});
    for own in ["crossfade", "dip"] {
        let clips = [
            pair("a", "x", 0.0, 2.0, 1.0, json!({}), json!({})),
            pair("b", "y", 2.0, 2.0, 1.0, dissolve.clone(), json!({"audioTransition": own})),
            pair("t", "tight", 20.0, 1.0, 0.0, json!({}), json!({})),
        ];
        let p = open(clips.concat().into(), media());
        assert!(plan::sound_in(&p, p.clip("b-audio").unwrap()).unwrap().is_some());
        // Copied without the clip before it, it comes in with a cut, as its picture does.
        for mode in [PasteMode::Overwrite, PasteMode::Insert] {
            let (next, made) = paste(&p, &["b-video"], mode, 8.0).unwrap();
            for c in made.clips.iter().map(|i| next.clip(i).unwrap()) {
                assert_eq!(plan::sound_in(&next, c).unwrap(), None, "{own}: the copy {}", c.id);
            }
        }
        // A cut made inside it is only a cut.
        let (time, on) = (Time::from_secs_f64(3.0).unwrap(), "b-video");
        let ctx = Ctx { selected: Some(on), ..at(3.0) };
        let next = split(&p, ctx, &mut Ids::counter("r")).unwrap().unwrap();
        let right = next.clips.iter().find(|c| c.kind == ClipKind::Audio && c.start == time).unwrap();
        assert_eq!(plan::sound_in(&next, right).unwrap(), None, "{own}: after a razor");
        // A clip pasted up to its cut (with nothing to spare to cross from), over it or inside: what is
        // left of it after the paste, and the paste, come in with a cut.
        for from in [1.0, 1.4, 1.8, 2.8] {
            let (next, made) = paste(&p, &["t-video"], PasteMode::Overwrite, from).unwrap();
            let sounds = next.clips.iter().filter(|c| c.kind == ClipKind::Audio && c.media_id.as_deref() == Some("y"));
            let left = sounds.max_by_key(|c| c.start).unwrap();
            for c in made.clips.iter().map(|i| next.clip(i).unwrap()).chain([left]) {
                assert_eq!(plan::sound_in(&next, c).unwrap(), None, "{own}: {} after a paste at {from}", c.id);
            }
        }
    }
}

const SOUND: Attributes = Attributes {
    title: false,
    motion: false,
    opacity: false,
    effects: false,
    colour: false,
    raw: false,
    speed: false,
    sound: true,
};

#[test]
fn pasted_sound_attributes_land_and_their_automation_fits_the_clip() {
    let clips = [
        pair(
            "a",
            "x",
            0.0,
            2.0,
            1.0,
            json!({}),
            json!({"volume": 50, "pan": 30, "fadeIn": 0.2,
            "audioFx": {"boost": 6, "eq": {"on": true, "bands": [{"type": "peak", "freq": 1000, "gain": 3, "q": 1}]}},
            "keyframes": {"volume": [{"time": 0, "value": 100}, {"time": 1, "value": 0}, {"time": 2, "value": 100}],
                          "pan": [{"time": 0.5, "value": -50}, {"time": 1.5, "value": 50}]}}),
        ),
        // Twice as long, a quarter as long, and as long but twice as fast.
        pair("long", "x", 3.0, 4.0, 1.0, json!({}), json!({"keyframes": {"volume": [{"time": 0, "value": 5}]}})),
        pair("short", "x", 8.0, 0.5, 1.0, json!({}), json!({})),
        pair("fast", "x", 10.0, 2.0, 1.0, json!({"speed": 2}), json!({"speed": 2})),
    ];
    let p = open(clips.concat().into(), media());
    let set = copy_clips(&p, &ids(&["a-video"]), true).unwrap();
    let to = ids(&["long-video", "long-audio", "short-audio", "fast-audio"]);
    let next = paste_attributes(&p, &set, &to, SOUND, at(0.0)).unwrap().unwrap();
    let from = p.clip("a-audio").unwrap();
    let times = |c: &Clip, key: &str| -> Vec<(f64, f64)> {
        let keys = &c.keyframes.as_ref().unwrap()[key];
        keys.iter().map(|k| ((k.time.as_secs_f64() * 100.0).round() / 100.0, k.value)).collect()
    };
    for (id, ratio) in [("long-audio", 2.0), ("short-audio", 0.25), ("fast-audio", 1.0)] {
        let c = next.clip(id).unwrap();
        assert_eq!((c.volume, c.pan, &c.audio_fx), (from.volume, from.pan, &from.audio_fx), "{id}");
        for (key, want) in
            [("volume", vec![(0.0, 100.0), (1.0, 0.0), (2.0, 100.0)]), ("pan", vec![(0.5, -50.0), (1.5, 50.0)])]
        {
            let want: Vec<(f64, f64)> = want.into_iter().map(|(t, v)| (t * ratio, v)).collect();
            for (got, want) in times(c, key).iter().zip(&want) {
                // (On a frame.)
                assert!((got.0 - want.0).abs() <= 0.02 + 1e-9 && got.1 == want.1, "{id} {key}: {got:?} for {want:?}");
            }
        }
        // Its own fades and place are not attributes.
        let own = p.clip(id).unwrap();
        assert_eq!((c.fade_in, c.start, c.duration, c.speed), (own.fade_in, own.start, own.duration, own.speed));
    }
    // Heard: silent in the middle of each, wherever that is.
    let mix = heard(&next, 13);
    let level = |s: f64| mix[(s * f64::from(RATE)) as usize].abs();
    for (start, length) in [(0.0, 2.0), (3.0, 4.0), (8.0, 0.5), (10.0, 2.0)] {
        let (middle, late) = (level(start + length / 2.0), level(start + length * 0.9));
        // (The short clip's middle key is on the nearest frame.)
        assert!(middle < 0.15 * late, "the clip at {start}: {middle} in the middle, {late} later");
    }
    // The picture was not given the sound's, and with the speed too the curve fits the new length.
    assert_eq!(next.clip("long-video"), p.clip("long-video"));
    let both = Attributes { speed: true, ..SOUND };
    let set = copy_clips(&p, &ids(&["fast-audio"]), true).unwrap();
    let sped = paste_attributes(&p, &set, &ids(&["a-audio"]), both, at(0.0)).unwrap().unwrap();
    let c = sped.clip("a-audio").unwrap();
    assert_eq!((c.duration.as_secs_f64(), c.keyframes.is_none(), c.audio_fx.is_none()), (1.0, true, true));
    let set = copy_clips(&p, &ids(&["a-audio"]), true).unwrap();
    let slowed = paste_attributes(&p, &set, &ids(&["fast-audio"]), both, at(0.0)).unwrap().unwrap();
    let c = slowed.clip("fast-audio").unwrap();
    assert_eq!(c.duration.as_secs_f64(), 4.0);
    assert_eq!(times(c, "volume"), [(0.0, 100.0), (2.0, 0.0), (4.0, 100.0)]);
}

#[test]
fn a_reversed_clip_keeps_its_fades_and_automation_where_they_are_heard() {
    let settings = json!({"fadeIn": 0.4, "fadeOut": 0.8,
        "keyframes": {"volume": [{"time": 0, "value": 100}, {"time": 1, "value": 30}, {"time": 1.4, "value": 80}]}});
    let p = open(pair("a", "x", 0.0, 2.0, 1.0, json!({}), settings).to_vec().into(), media());
    let turned = retime(&p, "a-video", 1.0, true, at(0.0)).unwrap().unwrap();
    assert!(turned.clips.iter().all(|c| c.is_reverse()), "the picture and its sound");
    // On a steady sound the levels are all there is to hear, and they stay where they were.
    let before = heard(&p, 2);
    assert!(before[..20].iter().all(|x| x.abs() < 1e-3) && before[RATE as usize / 2] > 0.01);
    same(&before, &heard(&turned, 2), 0.0, 2.0, "reversed");
    // What is under them does run backwards.
    let rising = || {
        let mut m = MemoryProvider::new();
        m.insert("x", RATE, 2, (0..20 * RATE).flat_map(|n| [n as f32 / (20 * RATE) as f32; 2]).collect::<Vec<f32>>());
        m
    };
    let (on, back) = (render(&p, rising(), 2), render(&turned, rising(), 2));
    let ratio = |n: usize| f64::from(back[n] / on[n]);
    // (From 1 to 3 s of the source: at a quarter of the way 2.5 s is heard for 1.5 s.)
    assert!((ratio(RATE as usize / 2) - 2.5 / 1.5).abs() < 0.01 && (ratio(RATE as usize * 3 / 2) - 0.6).abs() < 0.01);
    // At twice the speed the curve is squeezed with the clip, and turned back it is the same clip.
    let quick = retime(&p, "a-video", 2.0, true, at(0.0)).unwrap().unwrap();
    let keys = &quick.clip("a-audio").unwrap().keyframes.as_ref().unwrap()["volume"];
    let near = |t: Time, s: f64| (t.as_secs_f64() - s).abs() <= 0.021;
    assert!(near(keys[1].time, 0.5) && near(keys[2].time, 0.7), "{keys:?}");
    assert_eq!(heard(&retime(&turned, "a-video", 1.0, false, at(0.0)).unwrap().unwrap(), 2), before);
}

#[test]
fn a_dip_no_sound_leads_up_to_is_heard_as_the_fade_in_the_formats_write() {
    let fade = |frames: i32, before: i32, name: &str| {
        json!({"transition": "fade", "transitionDuration": f64::from(frames) / 25.0,
            "transitionBefore": f64::from(before) / 25.0, "transitionMatchName": name})
    };
    // After a clip that ends 4 frames earlier, and as the first there is.
    for first in [false, true] {
        for (frames, before) in [(20, 0), (20, 8), (60, 5)] {
            for name in ["Constant Gain", "Constant Power"] {
                let clips = |sound: Value| {
                    let mut all = pair("b", "y", 2.0, 2.0, 1.0, json!({}), sound).to_vec();
                    if !first {
                        all.extend(pair("a", "x", 0.0, 1.84, 1.0, json!({}), json!({})));
                    }
                    all
                };
                let dip = clips(fade(frames, before, name));
                let told = splice_audio::follow::sounds_in(&dip, 25.0)[1].clone().unwrap().unwrap();
                assert!(told.crossfade && told.before == 0.0, "{told:?}");
                let written = clips(json!({"transition": "dissolve", "transitionDuration": told.duration,
                    "transitionMatchName": if told.power { "Constant Power" } else { "Constant Gain" }}));
                let [a, b] = [dip, written].map(|c| heard(&open(c.into(), media()), 4));
                same(&a, &b, 0.0, 4.0, "a dip and what is written for it");
                assert!(a[(2.2 * f64::from(RATE)) as usize] < 0.19, "it fades in");
            }
        }
    }
    // Up to a sound it is a dip still.
    let dip = pair("b", "y", 2.0, 2.0, 1.0, json!({}), fade(20, 8, "")).to_vec();
    let up_to = |mut all: Vec<Value>| {
        all.extend(dip.clone());
        let n = all.len() - 1;
        splice_audio::follow::sounds_in(&all, 25.0)[n].clone().unwrap().unwrap().crossfade
    };
    assert!(!up_to(pair("a", "x", 0.0, 2.0, 1.0, json!({}), json!({})).to_vec()));
    assert!(up_to(pair("a", "x", 0.0, 2.0, 1.0, json!({}), json!({"track": -2})).to_vec()), "on another track");
    // A fraction of a frame short of the cut is up to it, to the nearest frame, as in the mix.
    for (short, leads) in [(0.3, true), (0.49, true), (0.7, false), (1.0, false)] {
        let all = pair("a", "x", 0.0, 2.0 - short / 25.0, 1.0, json!({}), json!({})).to_vec();
        assert_eq!(!up_to(all), leads, "{short} frames short");
    }
}

#[test]
fn a_sound_goes_out_under_what_comes_in_after_it_on_its_track() {
    let out = |mut clips: Vec<Value>| {
        clips.insert(0, pair("a", "x", 0.0, 2.0 - 0.3 / 25.0, 1.0, json!({}), json!({}))[1].clone());
        clips.insert(0, pair("c", "x", 0.0, 2.0, 1.0, json!({"embeddedAudio": true}), json!({}))[0].clone());
        let heard = splice_audio::follow::sounds_in(&clips, 25.0);
        let out = splice_audio::follow::sounds_out(&clips, 25.0, &heard);
        [0, 1].map(|n| out[n].as_ref().map(|(by, h)| (*by, h.crossfade)))
    };
    let next = |picture: Value, sound: Value| pair("b", "y", 2.0, 2.0, 1.0, picture, sound).to_vec();
    let dissolve = json!({"transition": "dissolve", "transitionDuration": 0.8, "transitionBefore": 0.4});
    let dip = json!({"transition": "fade", "transitionDuration": 0.8, "transitionBefore": 0.4});
    assert_eq!(out(next(json!({}), json!({}))), [None, None]);
    // The camera sound goes with the next picture, silent as it is; the other with the linked sound.
    assert_eq!(out(next(dissolve, json!({}))), [Some((2, true)), Some((3, true))]);
    assert_eq!(out(next(dip.clone(), json!({}))), [Some((2, false)), Some((3, false))]);
    assert_eq!(out(next(json!({}), dip)), [None, Some((3, false))]);
}

/// What the mix of `p` sounds like, both sides, from a source that rises and falls so that a
/// different speed, direction or place in the source is heard at once.
fn heard_both(p: &ValidProject, seconds: usize) -> Vec<Vec<f32>> {
    let mut sources = MemoryProvider::new();
    let n = 20 * RATE as usize;
    let tone: Vec<f32> = (0..n)
        .flat_map(|i| {
            let x = i as f32 / n as f32;
            [0.1 + 0.8 * x, 0.9 - 0.7 * (x * 7.0).fract()]
        })
        .collect();
    sources.insert("x", RATE, 2, tone);
    let plan = Arc::new(Plan::new(p, &PlanOptions::default()).expect("plans"));
    let frames = seconds * RATE as usize;
    let mut out = vec![vec![0f32; frames]; 2];
    let options = MixerOptions { rate: RATE, layout: Layout::Stereo, ..Default::default() };
    Mixer::new(plan, Arc::new(sources), options).render(0, &mut out, frames).expect("renders");
    out
}

/// Ctrl+L on a picture with its own sound: the sound it is given sounds exactly as it did
/// inside the picture, whatever the clip carries (the same fields the sound engine reads).
#[test]
fn separated_sound_sounds_as_it_did_in_the_picture() {
    let keys = json!({
        "volume": [{"time": 0, "value": 50}, {"time": 3, "value": 150}],
        "pan": [{"time": 0, "value": -80}, {"time": 3, "value": 80}],
        "speed": [{"time": 0, "value": 50}, {"time": 4, "value": 200}]
    });
    let loaded = json!({
        "volume": 80, "pan": 30, "fadeIn": 0.3, "fadeOut": 0.4, "keyframes": keys,
        "audioFx": {"boost": 6}, "channelMap": "left", "audioStream": 0,
        "effects": {"speedAudio": "varispeed"}
    });
    let reversed = json!({
        "volume": 90, "pan": -40, "speed": 2, "reverse": true, "fadeIn": 0.2, "fadeOut": 0.5,
        "audioFx": {"boost": 3}, "channelMap": "swap",
        "keyframes": {"volume": [{"time": 0, "value": 120}, {"time": 1, "value": 60}]}
    });
    let steady = json!({"speed": 1.5, "volume": 70});
    let remapped = {
        let mut c = steady.clone();
        c["nativeTimeRemap"] = json!({"curve": [1, 2, 3]});
        c
    };
    for (name, fields) in [("loaded", loaded), ("reversed", reversed), ("steady", steady), ("remapped", remapped)] {
        let mut clip =
            json!({"id": "v", "type": "video", "mediaId": "x", "track": 1, "start": 0, "duration": 4, "in": 1});
        clip.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
        let p = open(json!([clip]), media());
        let before = heard_both(&p, 5);
        let (after, _) =
            splice_model::edit::ops::toggle_link(&p, &[ClipId::from("v")], at(0.0), &mut Ids::counter("n"))
                .expect("separates")
                .expect("changes");
        let sound = after.clips.iter().find(|c| c.kind == ClipKind::Audio).expect("a sound clip");
        let picture = after.clip("v").unwrap();
        // The sound clip has what the sound engine reads from the clip it came from.
        let mut was = p.clip("v").unwrap().as_ref().clone();
        let keyed = |c: &Clip, k: &str| c.keyframes.as_ref().and_then(|keys| keys.get(k).cloned());
        for k in ["volume", "pan", "speed"] {
            assert_eq!(keyed(sound, k), keyed(&was, k), "{name}: {k} keys of the sound");
        }
        assert_eq!(keyed(picture, "speed"), keyed(&was, "speed"), "{name}: the picture keeps its ramp");
        assert!(keyed(picture, "volume").is_none() && keyed(picture, "pan").is_none(), "{name}");
        was.keyframes = None;
        assert_eq!(sound.volume, Some(was.volume.unwrap_or(100.0)), "{name}");
        assert_eq!(sound.pan, was.pan, "{name}");
        assert_eq!(sound.speed, picture.speed, "{name}");
        assert_eq!(sound.reverse, was.reverse, "{name}");
        assert_eq!(sound.fade_in, was.fade_in, "{name}");
        assert_eq!(sound.fade_out, was.fade_out, "{name}");
        assert_eq!(sound.audio_fx, was.audio_fx, "{name}");
        assert_eq!(sound.channel_map, was.channel_map, "{name}");
        assert_eq!(sound.audio_stream, was.audio_stream, "{name}");
        assert_eq!(sound.native_time_remap, was.native_time_remap, "{name}");
        assert_eq!(
            sound.effects.as_ref().and_then(|e| e.speed_audio.clone()),
            was.effects.and_then(|e| e.speed_audio),
            "{name}"
        );
        // And it is heard the same.
        let now = heard_both(&after, 5);
        for side in 0..2 {
            for (i, (a, b)) in before[side].iter().zip(&now[side]).enumerate() {
                assert!((a - b).abs() < 1e-5, "{name}: side {side} differs at frame {i}: {a} against {b}");
            }
        }
        assert!(now[0].iter().any(|v| v.abs() > 0.01), "{name}: silent");
    }
}

/// Pan keyframes on a clip are not played (only a track's pan can be automated); the plan says
/// so rather than leaving the sound to differ from the file without a word.
#[test]
fn pan_keys_on_a_clip_are_reported_as_not_played() {
    let clip = |keys: Value| {
        json!([{"id": "a", "type": "audio", "mediaId": "x", "track": -1, "start": 0, "duration": 2, "in": 0,
            "keyframes": keys}])
    };
    let keyed = open(clip(json!({"pan": [{"time": 0, "value": -100}, {"time": 2, "value": 100}]})), media());
    let notes = Plan::new(&keyed, &PlanOptions::default()).unwrap().notes;
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(notes[0].contains("Clip a") && notes[0].contains("pan keyframes are not played"), "{notes:?}");
    let plain = open(clip(json!({"volume": [{"time": 0, "value": 50}]})), media());
    assert!(Plan::new(&plain, &PlanOptions::default()).unwrap().notes.is_empty());
}

/// Two shots with their own sound and a transition between them: `extra` on the second.
fn two_shots(extra: Value) -> Value {
    let mut b = json!({"id": "b", "type": "video", "mediaId": "y", "track": 1, "start": 2, "duration": 2, "in": 1});
    b.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    json!([{"id": "a", "type": "video", "mediaId": "x", "track": 1, "start": 0, "duration": 2, "in": 1}, b])
}

/// Separating (or unlinking) a shot's sound changes nothing that is heard: not the crossfade or
/// dip it came in with, nor that the shot is switched off.
#[test]
fn separated_sound_keeps_its_crossfade_and_stays_off_with_its_shot() {
    let lasts = json!({"transitionDuration": 0.4, "transitionBefore": 0.2});
    let with = |more: Value| {
        let mut v = lasts.clone();
        v.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        v
    };
    let shots = [
        ("dissolve", with(json!({"transition": "dissolve"}))),
        ("wipe", with(json!({"transition": "wipe"}))),
        ("dip", with(json!({"transition": "fade"}))),
        ("equal power", with(json!({"transition": "dissolve", "transitionMatchName": "Constant Power"}))),
        ("cut sound", with(json!({"transition": "dissolve", "audioTransition": "cut"}))),
        ("off", json!({"enabled": false})),
    ];
    for (name, extra) in shots {
        let p = open(two_shots(extra), media());
        let before = heard(&p, 4);
        let (after, _) =
            splice_model::edit::ops::toggle_link(&p, &[ClipId::from("b")], at(0.0), &mut Ids::counter("n"))
                .expect("separates")
                .expect("changes");
        let sound = after.clips.iter().find(|c| c.kind == ClipKind::Audio).expect("a sound clip");
        assert_eq!(sound.is_enabled(), p.clip("b").unwrap().is_enabled(), "{name}");
        for (i, (a, b)) in before.iter().zip(&heard(&after, 4)).enumerate() {
            assert!((a - b).abs() < 1e-5, "{name}: differs at frame {i}: {a} against {b}");
        }
    }
    // A linked pair that is unlinked: a constant-power dissolve on a clock of its own.
    let cut = json!({"transition": "dissolve", "transitionDuration": 0.4, "transitionBefore": 0.2,
        "transitionMatchName": "Constant Power",
        "transitionClock": {"origin": 0.1, "rate": 1, "duration": 0.6}});
    let [a, b] = pair("one", "x", 0.0, 2.0, 1.0, json!({}), json!({}));
    let [c, d] = pair("two", "y", 2.0, 2.0, 1.0, cut, json!({}));
    let p = open(json!([a, b, c, d]), media());
    let before = heard(&p, 4);
    let (after, _) =
        splice_model::edit::ops::toggle_link(&p, &[ClipId::from("two-audio")], at(0.0), &mut Ids::counter("n"))
            .expect("unlinks")
            .expect("changes");
    for (i, (a, b)) in before.iter().zip(&heard(&after, 4)).enumerate() {
        assert!((a - b).abs() < 1e-5, "unlinked: differs at frame {i}: {a} against {b}");
    }
}

/// A nest sounds as the clips in it did: a track's boost once, and a sound that starts between two
/// frames where it was, though another clip ends just before it.
#[test]
fn a_nest_sounds_as_its_clips_did() {
    let clips = json!([
        {"id": "p", "type": "video", "mediaId": "x", "track": 1, "start": 1, "duration": 2, "in": 0, "embeddedAudio": false},
        {"id": "s", "type": "audio", "mediaId": "y", "track": -1, "start": 1.013, "duration": 1.501, "in": 1},
        {"id": "o", "type": "audio", "mediaId": "z", "track": -1, "start": 0, "duration": 1.013, "in": 1}
    ]);
    for (name, mix, chosen) in
        [("boost", json!({"-1": {"fx": {"boost": 6}}}), vec!["p", "s"]), ("between frames", json!({}), vec!["s"])]
    {
        let doc = json!({"name": "E", "width": 64, "height": 36, "fps": 25, "media": media(), "clips": clips,
            "trackMix": mix});
        let p = import_reference(&doc, ImportOptions::default()).and_then(|i| i.valid()).expect("valid");
        let chosen: Vec<ClipId> = chosen.into_iter().map(ClipId::from).collect();
        let mut fresh = Ids::counter("n");
        let (taken, mut made) = (Default::default(), None);
        let nested = splice_model::edit::nest::nest_selection(
            &p,
            &chosen,
            false,
            "N",
            0,
            &taken,
            &mut fresh,
            &mut made,
            at(0.0),
        )
        .expect("nests")
        .expect("changes");
        let (before, after) = (heard(&p, 4), heard(&nested, 4));
        for (i, (a, b)) in before.iter().zip(&after).enumerate() {
            assert!((a - b).abs() < 1e-4, "{name}: differs at frame {i}: {a} against {b}");
        }
    }
}
