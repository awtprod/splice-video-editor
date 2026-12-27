//! Clips brought to a level and music ducked under speech, checked by measuring the mix that the
//! project then has.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::{Value, json};
use splice_audio::duck::{Ducking, duck, speech};
use splice_audio::level::{Level, Levelled, Target, level_clips};
use splice_audio::loudness::{Meter, MonoWeighting};
use splice_audio::mixer::{Mixer, MixerOptions};
use splice_audio::plan::{Plan, PlanOptions};
use splice_audio::source::{MemoryProvider, SourceProvider};
use splice_model::schema::TrackMix;
use splice_model::{ClipId, Project};

const RATE: u32 = 48000;
const R: f64 = RATE as f64;
static RUN: AtomicBool = AtomicBool::new(false);

fn project(clips: Value, more: Value) -> Project {
    let mut p = json!({
        "name": "t", "width": 32, "height": 18, "fps": 25,
        "media": [
            {"id": "s", "name": "s", "type": "audio", "duration": 60, "src": ""},
            {"id": "m", "name": "m", "type": "audio", "duration": 60, "src": ""},
        ],
        "clips": clips,
    });
    for (k, v) in more.as_object().unwrap() {
        p[k] = v.clone();
    }
    let options = splice_model::migrate::ImportOptions { validate: true, rate: None };
    splice_model::migrate::import_reference(&p, options).expect("imports").project
}

fn clip(id: &str, media: &str, track: i32, start: f64, duration: f64, more: Value) -> Value {
    let mut c = json!({
        "id": id, "type": "audio", "mediaId": media, "track": track, "start": start, "duration": duration, "in": start
    });
    for (k, v) in more.as_object().unwrap() {
        c[k] = v.clone();
    }
    c
}

/// Speech-like: a tone of 220 Hz with harmonics, its level going up and down between -40 dB and
/// full four times a second (so a compressor has work), silent where `on` says so.
fn voice(seconds: f64, amp: f64, on: impl Fn(f64) -> bool) -> Vec<f32> {
    let at = |n: usize| {
        let t = n as f64 / R;
        if !on(t) {
            return 0.0;
        }
        let w = std::f64::consts::TAU * 220.0 * t;
        let swell = 10f64.powf(-(1.0 + (std::f64::consts::TAU * 4.0 * t).cos()));
        (amp * swell * (w.sin() + 0.5 * (2.0 * w).sin() + 0.3 * (5.0 * w).sin()) / 1.8) as f32
    };
    (0..(seconds * R) as usize).map(at).collect()
}

fn sources(s: Vec<f32>, m: Vec<f32>) -> Arc<dyn SourceProvider> {
    let mut p = MemoryProvider::new();
    for (id, v) in [("s", s), ("m", m)] {
        p.insert(id, RATE, 2, v.iter().flat_map(|x| [*x, *x]).collect());
    }
    Arc::new(p)
}

fn mix(p: &Project, sound: &Arc<dyn SourceProvider>, from: f64, to: f64) -> Vec<Vec<f32>> {
    let plan = Arc::new(Plan::new(p, &PlanOptions::default()).expect("plans"));
    let (a, n) = ((from * R) as i64, ((to - from) * R) as usize);
    let mut m = Mixer::new(plan, sound.clone(), MixerOptions { rate: RATE, strict: true, ..Default::default() });
    let mut out = vec![vec![0f32; a as usize + n]; 2];
    m.render(0, &mut out, a as usize + n).expect("renders");
    out.iter().map(|c| c[a as usize..].to_vec()).collect()
}

/// Loudness and highest sample of what a part of the mix plays.
fn reads(p: &Project, sound: &Arc<dyn SourceProvider>, from: f64, to: f64) -> (f64, f64) {
    let v = mix(p, sound, from, to);
    let mut m = Meter::with_layout(2, RATE, None, MonoWeighting::Mono).unwrap();
    m.add(&[&v[0], &v[1]], v[0].len()).unwrap();
    let r = m.measurement();
    (r.integrated, r.sample_peak)
}

fn level(p: &Project, ids: &[&str], target: Target, sound: &Arc<dyn SourceProvider>) -> (Project, Vec<Levelled>) {
    let ids: Vec<ClipId> = ids.iter().map(|i| ClipId::from(*i)).collect();
    let got = level_clips(p, &ids, target, sound, &RUN, &|_| {}).expect("measures");
    let mut next = p.clone();
    for l in &got {
        if let Some(set) = l.set {
            let i = next.clips.position(&l.clip).unwrap();
            set.put(&mut next.clips.make_mut(i));
        }
    }
    (next, got)
}

#[test]
fn each_clip_is_brought_to_the_loudness_or_the_peak_by_itself() {
    let sound = sources(voice(30.0, 0.5, |_| true), voice(30.0, 0.02, |_| true));
    // Loud, quiet (its volume is not enough), with keyframes; the track's fader, a master effect,
    // a solo elsewhere and a sound over them change nothing.
    let clips = json!([
        clip("a", "s", -1, 0.0, 5.0, json!({"volume": 150, "pan": 30})),
        clip("b", "m", -1, 5.0, 5.0, json!({"fadeIn": 0.5})),
        clip(
            "c",
            "s",
            -1,
            10.0,
            5.0,
            json!({"keyframes": {"volume": [
            {"time": 0, "value": 40}, {"time": 5, "value": 80}]}})
        ),
        clip("d", "s", -2, 0.0, 15.0, json!({})),
    ]);
    let more = json!({
        "trackMix": {"-1": {"gain": 30, "mute": true, "fx": {"boost": 6}}, "-2": {"solo": true}},
        "masterFx": {"limiter": {"ceiling": -20}},
    });
    let p = project(clips, more);
    for target in [Target::Loudness(-16.0), Target::Peak(-3.0)] {
        let (mut next, got) = level(&p, &["a", "b", "c"], target, &sound);
        next.track_mix = None;
        next.master_fx = None;
        let d = next.clips.position("d").unwrap();
        next.clips.make_mut(d).enabled = Some(false);
        for (l, from) in got.iter().zip([0.0, 5.0, 10.0]) {
            let (lufs, peak) = reads(&next, &sound, from, from + 5.0);
            let (is, want) = match target {
                Target::Loudness(v) => (lufs, v),
                Target::Peak(v) => (peak, v),
            };
            println!("{}: {:.2} -> {is:.2} (said {:.2}), {:?} {:?}", l.clip, l.before, l.after, l.set, l.note);
            assert!((is - want).abs() < 0.06, "{}: {is} for {want}", l.clip);
            assert!((l.after - is).abs() < 0.03 && l.note.is_none(), "{}: says {}", l.clip, l.after);
        }
        // The volume first: only the quiet one needs a boost, and has all of its volume.
        let fx = |id: &str| next.clips.iter().find(|c| &*c.id == id).unwrap().audio_fx.clone();
        assert_eq!((fx("a"), fx("c")), (None, None));
        assert!(fx("b").unwrap().boost.unwrap() > 10.0);
        let c = next.clips.iter().find(|c| &*c.id == "c").unwrap();
        let k = &c.keyframes.as_ref().unwrap()["volume"];
        assert!((k[1].value / k[0].value - 2.0).abs() < 1e-3 && c.volume.is_none(), "{k:?}");
        // Again: nothing to do.
        let (_, again) = level(&next, &["a", "b", "c"], target, &sound);
        assert!(again.iter().all(|l| l.set.is_none()), "{again:?}");
    }
}

#[test]
fn a_clip_whose_effects_answer_to_level_gets_there_and_one_that_cannot_says_so() {
    let sound = sources(voice(30.0, 0.4, |_| true), voice(30.0, 0.0025, |_| true));
    let comp = json!({"comp": {"threshold": -30, "ratio": 3, "attack": 5, "release": 80, "knee": 6, "makeup": 0}});
    let held = json!({"limiter": {"ceiling": -16}});
    let clips = json!([
        clip("comp", "s", -1, 0.0, 5.0, json!({"audioFx": comp})),
        clip("held", "s", -1, 5.0, 5.0, json!({"audioFx": held})),
        clip("faint", "m", -1, 10.0, 5.0, json!({})),
        clip("off", "s", -1, 15.0, 1.0, json!({"enabled": false})),
        clip("shut", "s", -1, 20.0, 1.0, json!({"volume": 0})),
    ]);
    let p = project(clips, json!({}));
    let (next, got) = level(&p, &["comp", "held", "faint", "off", "shut"], Target::Loudness(-14.0), &sound);
    for l in &got {
        println!("{}: {:.2} -> {:.2} {:?} {:?}", l.clip, l.before, l.after, l.set, l.note);
    }
    let is = reads(&next, &sound, 0.0, 5.0).0;
    assert!((is + 14.0).abs() < 0.11 && got[0].note.is_none(), "{is}");
    let is = reads(&next, &sound, 5.0, 10.0).0;
    assert!((is - got[1].after).abs() < 0.05, "says {} is {is}", got[1].after);
    assert!(got[1].note.as_deref().unwrap().contains("hold it back"), "{:?}", got[1]);
    let all = got[2].set.unwrap();
    assert!((all.volume, all.boost) == (200.0, 36.0), "{all:?}");
    assert!(got[2].note.as_deref().unwrap().contains("with all of its volume and boost"));
    assert_eq!(got[3].note.as_deref(), Some("is disabled"));
    assert_eq!((got[4].note.as_deref(), got[4].set), (Some("is silent"), None));
    // Nearly no volume and all of the boost: down is not off, and not left as it is.
    let faint = Level { volume: 0.04, boost: 36.0 };
    let to = faint.louder(-40.0);
    assert_eq!((to.volume, to.boost), (0.001, 36.0));
    assert_eq!(Level { volume: 0.0, boost: 0.0 }.louder(-3.0).volume, 0.0);
    assert_eq!(Target::Loudness(0.0).check().unwrap_err(), "The loudness to reach is -36 to -8 LUFS.");
    assert_eq!(Target::Peak(1.0).check().unwrap_err(), "The peak to reach is -40 to 0 dBFS.");
}

#[test]
fn measuring_tells_how_far_it_is_and_stops_when_told() {
    let sound = sources(voice(60.0, 0.1, |_| true), Vec::new());
    let clips = json!([clip("a", "s", -1, 0.0, 30.0, json!({})), clip("b", "s", -1, 30.0, 30.0, json!({}))]);
    let p = project(clips, json!({}));
    let ids = ["a", "b"].map(ClipId::from);
    let told = std::sync::Mutex::new(Vec::new());
    level_clips(&p, &ids, Target::Peak(-1.0), &sound, &RUN, &|f| told.lock().unwrap().push(f)).unwrap();
    let told = told.into_inner().unwrap();
    assert!(told.len() > 100 && told.windows(2).all(|w| w[0] <= w[1]) && (told.last().unwrap() - 1.0).abs() < 1e-6);
    // Told to stop at a tenth, it goes no further.
    let (stop, most) = (AtomicBool::new(false), std::sync::Mutex::new(0.0f64));
    let e = level_clips(&p, &ids, Target::Peak(-1.0), &sound, &stop, &|f| {
        *most.lock().unwrap() = f;
        stop.store(f > 0.1, Ordering::Relaxed);
    });
    assert_eq!(e.unwrap_err().to_string(), "cancelled");
    assert!(*most.lock().unwrap() < 0.12);
}

#[test]
fn music_goes_down_under_speech_by_as_much_as_asked() {
    // Words from 4 to 7 s and 7.5 to 9 s (a short pause), and from 14 to 15 s; a click at 11.5 s.
    let on = |t: f64| (4.0..7.0).contains(&t) || (7.5..9.0).contains(&t) || (14.0..15.0).contains(&t);
    let words: Vec<f32> = (0..(20.0 * R) as usize)
        .map(|n| {
            let t = n as f64 / R;
            let click = (11.5..11.503).contains(&t);
            if on(t) || click { (0.2 * (std::f64::consts::TAU * 300.0 * t).sin()) as f32 } else { 0.0002 }
        })
        .collect();
    let music: Vec<f32> = (0..(20.0 * R) as usize)
        .map(|n| (0.3 * (std::f64::consts::TAU * 1000.0 * n as f64 / R).sin()) as f32)
        .collect();
    let sound = sources(words, music);
    let clips = json!([clip("v", "s", -1, 0.0, 20.0, json!({})), clip("m", "m", -2, 0.0, 20.0, json!({}))]);
    // The speech is muted and the music soloed while it is made: that is not what is asked.
    let mut p = project(clips, json!({"trackMix": {"-1": {"mute": true}, "-2": {"gain": 80, "solo": true}}}));
    let how = Ducking { amount: 15.0, down: 0.4, up: 0.8, threshold: -40.0, pause: 1.0 };
    let words = speech(&p, 1, how.threshold, sound.clone(), &RUN, &|_| {}).unwrap();
    println!("{words:?}");
    assert_eq!(words.len(), 3, "the click is no speech");
    let d = duck(&[], 80.0, &words, &how, p.frame_rate).unwrap();
    assert_eq!(d.times, 2, "the short pause is bridged");
    let mix_of = p.track_mix.as_mut().unwrap();
    let m: &mut TrackMix = mix_of.get_mut("-2").unwrap();
    m.keyframes.get_or_insert_default().volume = Some(d.points);
    // (The music's track alone.)
    let music = mix(&p, &sound, 0.0, 20.0).swap_remove(0);
    let level = |from: f64, to: f64| {
        let v = &music[(from * R) as usize..(to * R) as usize];
        10.0 * (v.iter().map(|x| f64::from(*x).powi(2)).sum::<f64>() / v.len() as f64).log10()
    };
    let full = level(1.0, 3.0);
    for (from, to) in [(4.0, 9.0), (14.0, 15.0)] {
        let under = level(from, to) - full;
        println!("{from} to {to} s: {under:.2} dB");
        assert!((under + 15.0).abs() < 0.05, "{under}");
        // Loud until the fade down starts, and again once the fade up is over.
        assert!((level(from - 0.6, from - 0.45) - full).abs() < 0.01, "{}", level(from - 0.6, from - 0.45) - full);
        assert!((level(to + 0.9, to + 1.1) - full).abs() < 0.01);
        assert!(level(to + 0.3, to + 0.5) - full < -3.0, "on its way up");
    }
}
