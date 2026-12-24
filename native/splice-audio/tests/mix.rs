//! The mixer on in-memory sources: placement to the sample, linked picture and sound, fades,
//! crossfades, reverse, speed, layouts, stems and seeking. No FFmpeg.

use std::sync::Arc;

use serde_json::{Value, json};
use splice_audio::Layout;
use splice_audio::mixer::{Master, Mixer, MixerOptions};
use splice_audio::plan::{self, Plan, PlanOptions};
use splice_audio::source::MemoryProvider;

const RATE: u32 = 48000;

fn project(clips: Value, extra: Value) -> splice_model::Project {
    let mut p = json!({
        "name": "t", "width": 32, "height": 18, "fps": 25,
        "media": [
            {"id": "count", "name": "count", "type": "audio", "duration": 60, "src": ""},
            {"id": "dc", "name": "dc", "type": "audio", "duration": 60, "src": ""},
            {"id": "cam", "name": "cam", "type": "video", "duration": 60, "src": ""},
            {"id": "mono", "name": "mono", "type": "audio", "duration": 60, "src": ""}
        ],
        "clips": clips,
    });
    if let Value::Object(m) = extra {
        for (k, v) in m {
            p[k] = v;
        }
    }
    let options = splice_model::migrate::ImportOptions { validate: false, rate: None };
    splice_model::migrate::import_reference(&p, options).expect("imports").project
}

/// A counter: stereo, sample i of both channels is `(i mod 4096) / 8192` (exact in `f32`),
/// the right channel negated; a DC source of 0.5; a camera file whose sound is the counter;
/// a mono counter.
fn provider() -> Arc<MemoryProvider> {
    let n = RATE as usize * 60;
    let count = |i: usize| (i % 4096) as f32 / 8192.0;
    let mut m = MemoryProvider::new();
    m.insert("count", RATE, 2, (0..n).flat_map(|i| [count(i), -count(i)]).collect());
    m.insert("cam", RATE, 2, (0..n).flat_map(|i| [count(i), -count(i)]).collect());
    m.insert("dc", RATE, 2, vec![0.5; n * 2]);
    m.insert("mono", RATE, 1, (0..n).map(count).collect());
    Arc::new(m)
}

fn render(p: &splice_model::Project, layout: Layout, fold: bool, start: i64, frames: usize) -> Vec<Vec<f32>> {
    render_with(p, MixerOptions { rate: RATE, layout, fold_51: fold, ..Default::default() }, start, frames)
}

fn render_with(p: &splice_model::Project, opts: MixerOptions, start: i64, frames: usize) -> Vec<Vec<f32>> {
    let plan = Arc::new(Plan::new(p, &PlanOptions::default()).expect("plans"));
    let ch = opts.output_layout().channels();
    let mut mixer = Mixer::new(plan, provider(), opts);
    let mut out = vec![vec![0f32; frames]; ch];
    mixer.render(start, &mut out, frames).expect("renders");
    out
}

fn count(i: i64) -> f32 {
    (i.rem_euclid(4096)) as f32 / 8192.0
}

#[test]
fn a_clip_plays_its_source_to_the_sample() {
    // Start 1.23456 s (between samples: 59258.88 → sample 59259), In 2.5 s (sample 120000).
    let p = project(
        json!([{"id": "a", "type": "audio", "mediaId": "count", "track": -1, "start": 1.23456, "duration": 2, "in": 2.5}]),
        json!({}),
    );
    let first = 59259i64;
    let out = render(&p, Layout::Stereo, false, first - 10, 2000);
    for (k, (l, r)) in out[0].iter().zip(&out[1]).enumerate() {
        let n = first - 10 + k as i64;
        let want = if n < first { 0.0 } else { count(120000 + n - first) };
        assert_eq!(*l, want, "sample {n}");
        assert_eq!(*r, -want, "sample {n}");
    }
}

#[test]
fn linked_picture_and_sound_land_on_the_same_samples() {
    // A camera clip's own sound and the same sound as a linked clip, at a frame start.
    let embedded = project(
        json!([{"id": "v", "type": "video", "mediaId": "cam", "track": 1, "start": 0.52, "duration": 2, "in": 1.04}]),
        json!({}),
    );
    let linked = project(
        json!([
            {"id": "v", "type": "video", "mediaId": "cam", "track": 1, "start": 0.52, "duration": 2, "in": 1.04, "embeddedAudio": false, "linkGroup": "g"},
            {"id": "a", "type": "audio", "mediaId": "count", "track": -1, "start": 0.52, "duration": 2, "in": 1.04, "linkGroup": "g"}
        ]),
        json!({}),
    );
    let a = render(&embedded, Layout::Stereo, false, 0, 48000 * 3);
    let b = render(&linked, Layout::Stereo, false, 0, 48000 * 3);
    assert_eq!(a, b);
    assert_eq!(a[0][24960], count(49920));
    assert_eq!(a[0][24959], 0.0);
}

#[test]
fn fades_are_linear_on_the_sample_clock() {
    let p = project(
        json!([{"id": "a", "type": "audio", "mediaId": "dc", "track": -1, "start": 0, "duration": 2, "in": 0, "fadeIn": 0.5, "fadeOut": 0.25}]),
        json!({}),
    );
    let out = render(&p, Layout::Stereo, false, 0, 96000);
    for n in [0usize, 1, 12000, 23999, 24000, 50000] {
        let want = 0.5 * f64::min(1.0, n as f64 / 48000.0 / 0.5);
        assert!((out[0][n] as f64 - want).abs() < 1e-6, "{n}: {}", out[0][n]);
    }
    for n in [84000usize, 90000, 95999] {
        let want = 0.5 * ((2.0 - n as f64 / 48000.0) / 0.25).min(1.0);
        assert!((out[0][n] as f64 - want).abs() < 1e-6, "{n}: {}", out[0][n]);
    }
}

#[test]
fn a_dissolve_crossfades_linearly_and_constant_power_by_sine() {
    for (power, name) in [(false, "Cross Dissolve"), (true, "Constant Power")] {
        let p = project(
            json!([
                {"id": "a", "type": "audio", "mediaId": "dc", "track": -1, "start": 0, "duration": 2, "in": 0},
                {"id": "b", "type": "audio", "mediaId": "dc", "track": -1, "start": 2, "duration": 2, "in": 5,
                 "transition": "dissolve", "transitionDuration": 0.8, "transitionBefore": 0.4, "transitionMatchName": name}
            ]),
            json!({}),
        );
        let out = render(&p, Layout::Stereo, false, 0, 4 * 48000);
        // Crossfade from 1.6 s to 2.4 s.
        for t in [1.7f64, 2.0, 2.3] {
            let x = (t - 1.6) / 0.8;
            let (inc, out_leg) = if power {
                ((std::f64::consts::PI * x / 2.0).sin(), (std::f64::consts::PI * (1.0 - x) / 2.0).sin())
            } else {
                (x, 1.0 - x)
            };
            let n = (t * 48000.0) as usize;
            let want = 0.5 * (inc + out_leg);
            assert!((out[0][n] as f64 - want).abs() < 2e-4, "{name} at {t}: {} vs {want}", out[0][n]);
        }
        assert!((out[0][(1.5 * 48000.0) as usize] - 0.5).abs() < 1e-6);
        assert!((out[0][(2.5 * 48000.0) as usize] - 0.5).abs() < 1e-6);
    }
}

#[test]
fn a_reversed_clip_plays_its_source_backwards_exactly() {
    let p = project(
        json!([{"id": "a", "type": "audio", "mediaId": "count", "track": -1, "start": 0, "duration": 1, "in": 3, "reverse": true}]),
        json!({}),
    );
    let out = render(&p, Layout::Stereo, false, 0, 48000);
    // Source span 3 s .. 4 s (samples 144000..192000) backwards.
    for n in [0i64, 1, 4095, 4096, 47999] {
        assert_eq!(out[0][n as usize], count(192000 - 1 - n), "{n}");
    }
}

#[test]
fn track_routes_and_fold_downs() {
    let mix = json!({"trackMix": {"-1": {"route": "front"}, "-2": {"route": "center"}, "-3": {"route": "lfe"}, "-4": {"route": "surround"}}});
    let clips = json!([
        {"id": "a", "type": "audio", "mediaId": "dc", "track": -1, "start": 0, "duration": 1, "in": 0},
        {"id": "b", "type": "audio", "mediaId": "dc", "track": -2, "start": 0, "duration": 1, "in": 0, "volume": 50},
        {"id": "c", "type": "audio", "mediaId": "dc", "track": -3, "start": 0, "duration": 1, "in": 0, "volume": 20},
        {"id": "d", "type": "audio", "mediaId": "dc", "track": -4, "start": 0, "duration": 1, "in": 0, "volume": 10}
    ]);
    let p = project(clips, mix);
    let s = render(&p, Layout::Surround51, false, 100, 1);
    let g = splice_audio::layout::ROUTE_GAIN;
    let want = [0.5, 0.5, g * 0.25 * 2.0, g * 0.1 * 2.0, 0.05, 0.05];
    for c in 0..6 {
        assert!((s[c][0] - want[c]).abs() < 1e-6, "channel {c}: {} vs {}", s[c][0], want[c]);
    }
    let d = render(&p, Layout::Surround51, true, 100, 1);
    let lo = want[0] + g * want[2] + g * want[4];
    assert!((d[0][0] - lo).abs() < 1e-6 && (d[1][0] - lo).abs() < 1e-6, "{d:?}");
    let m = render(&p, Layout::Mono, false, 100, 1);
    let st = render(&p, Layout::Stereo, false, 100, 1);
    assert!((m[0][0] - g * (st[0][0] + st[1][0])).abs() < 1e-6);
}

#[test]
fn a_mono_source_is_placed_with_the_equal_power_law() {
    let p = project(
        json!([{"id": "a", "type": "audio", "mediaId": "mono", "track": -1, "start": 0, "duration": 1, "in": 0, "pan": 50}]),
        json!({}),
    );
    let out = render(&p, Layout::Stereo, false, 0, 4000);
    let angle = 1.5 * std::f64::consts::FRAC_PI_4;
    for n in [100usize, 3000] {
        assert!((out[0][n] as f64 - angle.cos() * count(n as i64) as f64).abs() < 1e-7);
        assert!((out[1][n] as f64 - angle.sin() * count(n as i64) as f64).abs() < 1e-7);
    }
}

#[test]
fn stems_sum_to_the_mix_and_mute_solo_apply() {
    let mix = json!({"trackMix": {"-1": {"stem": "Dialogue"}, "-2": {"stem": "Music", "gain": 50}, "-3": {"mute": true}},
                     "masterFx": {"eq": {"bands": [{"type": "peak", "freq": 1000, "q": 1, "gain": -3}]}}});
    let clips = json!([
        {"id": "a", "type": "audio", "mediaId": "count", "track": -1, "start": 0, "duration": 1, "in": 0},
        {"id": "b", "type": "audio", "mediaId": "dc", "track": -2, "start": 0.3, "duration": 1, "in": 0},
        {"id": "c", "type": "audio", "mediaId": "dc", "track": -3, "start": 0, "duration": 1, "in": 0}
    ]);
    let p = project(clips, mix);
    let opts = |master| MixerOptions { rate: RATE, master, ..Default::default() };
    let full = render_with(&p, opts(Master::Full), 0, 70000);
    let mut sum = vec![vec![0f32; 70000]; 2];
    for keys in [[-1], [-2]] {
        let plan = Plan::new(&p, &PlanOptions { tracks: Some(keys.into_iter().collect()) }).unwrap();
        let mut m = Mixer::new(Arc::new(plan), provider(), opts(Master::EqOnly));
        let mut out = vec![vec![0f32; 70000]; 2];
        m.render(0, &mut out, 70000).unwrap();
        for c in 0..2 {
            for i in 0..70000 {
                sum[c][i] += out[c][i];
            }
        }
    }
    let residual = (0..70000).map(|i| (sum[0][i] - full[0][i]).abs()).fold(0.0, f32::max);
    assert!(residual < 1e-6, "stems differ from the mix by {residual}");
    // Solo A2: only it plays.
    let mut soloed = mix_json_with_solo();
    soloed["trackMix"]["-2"]["solo"] = json!(true);
    let p = project(
        json!([
            {"id": "a", "type": "audio", "mediaId": "dc", "track": -1, "start": 0, "duration": 1, "in": 0},
            {"id": "b", "type": "audio", "mediaId": "dc", "track": -2, "start": 0, "duration": 1, "in": 0}
        ]),
        soloed,
    );
    let out = render(&p, Layout::Stereo, false, 1000, 1);
    assert!((out[0][0] - 0.5).abs() < 1e-6, "{out:?}");
}

fn mix_json_with_solo() -> Value {
    json!({"trackMix": {"-1": {}, "-2": {}}})
}

#[test]
fn a_seek_lands_on_the_same_samples_as_playing_through() {
    let p = project(
        json!([
            {"id": "a", "type": "audio", "mediaId": "count", "track": -1, "start": 0.5, "duration": 3, "in": 1, "fadeIn": 0.3},
            {"id": "b", "type": "audio", "mediaId": "count", "track": -2, "start": 1.1, "duration": 2, "in": 7, "reverse": true}
        ]),
        json!({}),
    );
    let whole = render(&p, Layout::Stereo, false, 0, 4 * 48000);
    let plan = Arc::new(Plan::new(&p, &PlanOptions::default()).unwrap());
    let mut mixer = Mixer::new(plan, provider(), MixerOptions::default());
    for start in [100_000i64, 30_000, 150_000, 57_600] {
        let mut out = vec![vec![0f32; 5000]; 2];
        mixer.render(start, &mut out, 5000).unwrap();
        for c in 0..2 {
            assert_eq!(&out[c][..], &whole[c][start as usize..start as usize + 5000], "seek to {start}");
        }
    }
}

#[test]
fn constant_speed_keeps_length_and_level() {
    let p = project(
        json!([{"id": "a", "type": "audio", "mediaId": "dc", "track": -1, "start": 0, "duration": 2, "in": 0, "speed": 0.5}]),
        json!({}),
    );
    let out = render(&p, Layout::Stereo, false, 0, 2 * 48000 + 100);
    let mid = &out[0][4800..2 * 48000 - 4800];
    assert!(mid.iter().all(|v| (v - 0.5).abs() < 1e-3), "a stretched DC stays at its level");
    assert!(out[0][2 * 48000..].iter().all(|v| *v == 0.0), "and stops at the clip's end");
}

#[test]
fn the_mix_does_not_depend_on_how_it_is_read() {
    use splice_audio::render::{MixSource, PcmSource};
    let fx = json!({"eq": {"bands": [{"type": "peak", "freq": 40, "q": 12, "gain": 9}]},
                    "comp": {"threshold": -30, "ratio": 4, "attack": 5, "release": 300}});
    let p = project(
        json!([
            {"id": "a", "type": "audio", "mediaId": "count", "track": -1, "start": 0, "duration": 3, "in": 0, "audioFx": fx},
            {"id": "b", "type": "audio", "mediaId": "count", "track": -2, "start": 0.37, "duration": 2, "in": 0.5, "speed": 0.7}
        ]),
        json!({"trackMix": {"-2": {"fx": {"comp": {"threshold": -26, "ratio": 6, "attack": 2, "release": 400}}}}}),
    );
    let read_all = |pull: Option<usize>, block: usize| {
        let plan = Arc::new(Plan::new(&p, &PlanOptions::default()).unwrap());
        let mixer = Mixer::new(plan, provider(), MixerOptions::default());
        let mut src = MixSource::new(mixer, 0, 3 * 48000).with_pull(pull);
        let mut out = vec![Vec::new(); 2];
        let mut buf = vec![vec![0f32; block]; 2];
        loop {
            let n = src.read(&mut buf).unwrap();
            if n == 0 {
                break;
            }
            for c in 0..2 {
                out[c].extend_from_slice(&buf[c][..n]);
            }
        }
        out
    };
    let whole = read_all(None, 8192);
    for (pull, block) in [(Some(1300), 8192), (Some(997), 4800), (None, 333), (Some(1), 64)] {
        assert_eq!(read_all(pull, block), whole, "pull {pull:?} block {block}");
    }
}

#[test]
fn a_boost_comes_before_the_effects_on_a_clip_and_on_a_track() {
    let clip = |fx: Value| {
        json!([{"id": "a", "type": "audio", "mediaId": "dc", "track": -1, "start": 0, "duration": 2, "in": 0,
            "volume": 1, "audioFx": fx}])
    };
    // 0.5 at 1 % is 0.005 (-46 dBFS); 24 dB more is 0.0792 (-22 dBFS).
    let up = 10f32.powf(24.0 / 20.0);
    let level = |p: &splice_model::Project| render(p, Layout::Stereo, false, 48000, 480)[0][479];
    let plain = level(&project(clip(json!({})), json!({})));
    let boosted = level(&project(clip(json!({"boost": 24})), json!({})));
    assert!((boosted / plain - up).abs() < 1e-3, "{plain} to {boosted}");
    let track = level(&project(clip(json!({})), json!({"trackMix": {"-1": {"fx": {"boost": 24}}}})));
    assert!((track / plain - up).abs() < 1e-3, "{plain} to {track}");
    // A gate at -30 dBFS on the track shuts the plain sound and lets the boosted one through.
    let gate = json!({"threshold": -30, "range": -90, "ratio": 9000, "release": 1});
    let gated = |fx: Value| level(&project(clip(json!({})), json!({"trackMix": {"-1": {"fx": fx}}})));
    let (shut, open) = (gated(json!({"gate": gate})), gated(json!({"gate": gate, "boost": 24})));
    assert!(shut < plain * 0.01, "{shut}");
    assert!((open / plain - up).abs() < 0.05, "{open}");
}

#[test]
fn a_boost_out_of_range_or_on_the_master_bus_is_refused() {
    let clip = |boost: Value| {
        json!([{"id": "a", "type": "audio", "mediaId": "dc", "track": -1, "start": 0, "duration": 2, "in": 0,
            "audioFx": {"boost": boost}}])
    };
    for (p, ok) in [
        (project(clip(json!(36)), json!({})), true),
        (project(clip(json!(36.1)), json!({})), false),
        (project(clip(json!(-1)), json!({})), false),
        (project(clip(json!(0)), json!({"masterFx": {"boost": 6}})), false),
    ] {
        assert_eq!(Plan::new(&p, &PlanOptions::default()).is_ok(), ok);
    }
}

#[test]
fn a_sounds_transition_is_its_own_or_its_linked_pictures() {
    let p = |sound: Value| {
        let mut b = json!({"id": "b", "type": "audio", "mediaId": "count", "track": -1, "start": 2, "duration": 2,
            "in": 5, "linkGroup": "g"});
        for (k, v) in sound.as_object().unwrap() {
            b[k] = v.clone();
        }
        project(
            json!([
                {"id": "a", "type": "audio", "mediaId": "count", "track": -1, "start": 0, "duration": 2, "in": 0},
                {"id": "v", "type": "video", "mediaId": "cam", "track": 1, "start": 2, "duration": 2, "in": 5,
                 "embeddedAudio": false, "linkGroup": "g",
                 "transition": "dissolve", "transitionDuration": 0.8, "transitionBefore": 0.4},
                b
            ]),
            json!({}),
        )
    };
    let sound = |v: Value| {
        let p = p(v);
        plan::sound_in(&p, p.clip("b").unwrap()).unwrap()
    };
    let follows = sound(json!({})).expect("the picture's dissolve crossfades its sound");
    assert_eq!(follows.follows.as_deref(), Some("v"));
    assert!(follows.crossfade);
    assert_eq!((follows.duration.as_secs_f64(), follows.before.as_secs_f64()), (0.8, 0.4));
    assert_eq!(sound(json!({"audioTransition": "cut"})), None);
    let own = sound(json!({"transition": "dissolve", "transitionDuration": 0.4})).expect("its own");
    assert_eq!((own.follows, own.duration.as_secs_f64()), (None, 0.4));
    let p = p(json!({}));
    assert_eq!(plan::sound_in(&p, p.clip("a").unwrap()).unwrap(), None);
}

#[test]
fn one_fade_of_a_piece_cut_at_a_camera_switch_leaves_the_other_as_it_sounded() {
    use splice_model::edit::Ids;
    use splice_model::edit::multicam::switch_angle;
    use splice_model::edit::ops::Ctx;
    use splice_model::edit::project_ops::{ClipSound, set_clip_sound};
    use splice_model::schema::{ClipKind, Clock};
    use splice_model::{Time, ValidProject};
    let secs = |s: f64| Time::from_secs_f64(s).unwrap();
    let ctx = |s: f64| Ctx { time: secs(s), selected: None, linking: true, block: None };
    let mut steady = MemoryProvider::new();
    steady.insert("dc", RATE, 2, vec![0.5; 3 * 48000 * 2]);
    let steady = Arc::new(steady);
    let level = |p: &ValidProject| {
        let plan = Arc::new(Plan::new(p, &PlanOptions::default()).expect("plans"));
        let mut out = vec![vec![0f32; 2 * 48000]; 2];
        let opts = MixerOptions { rate: RATE, layout: Layout::Stereo, ..Default::default() };
        Mixer::new(plan, steady.clone(), opts).render(0, &mut out, 2 * 48000).expect("renders");
        out.remove(0)
    };
    // Two cameras with the same steady sound for 2 s, faded in over 0.8 s and out over 0.6 s.
    let clips = json!([
        {"id": "v", "type": "video", "mediaId": "mc", "track": 1, "start": 0, "duration": 2, "in": 0, "embeddedAudio": false, "linkGroup": "g"},
        {"id": "a", "type": "audio", "mediaId": "mc", "track": -1, "start": 0, "duration": 2, "in": 0, "linkGroup": "g",
         "fadeIn": 0.8, "fadeOut": 0.6}
    ]);
    let media = json!({"media": [
        {"id": "dc", "name": "dc", "type": "video", "duration": 3, "src": "", "audioChannels": 2},
        {"id": "mc", "name": "mc", "type": "video", "duration": 3, "src": "",
         "multicam": {"angles": [{"mediaId": "dc"}, {"mediaId": "dc"}], "audioMode": "follow"}}
    ]});
    let whole = ValidProject::check(project(clips, media)).expect("valid");
    let uncut = level(&whole);
    // The camera cut: after the fade in, inside it, inside the fade out, and between the two.
    for cut in [0.52, 0.2, 1.0, 1.2, 1.6, 1.8] {
        let p = switch_angle(&whole, 1, true, ctx(cut), &mut Ids::counter("n")).unwrap().unwrap().project;
        let before = level(&p);
        for (n, (a, b)) in uncut.iter().zip(&before).enumerate() {
            assert!((a - b).abs() < 1e-5, "the cut itself changes sample {n}: {a} to {b}");
        }
        let pieces: Vec<_> = p.clips.iter().filter(|c| c.kind == ClipKind::Audio).cloned().collect();
        assert_eq!(pieces.len(), 2);
        // Every piece, plain and with its clock run at another speed or backwards (as a nest
        // played at a speed leaves it): the same fades, written another way.
        for (piece, rate) in pieces.iter().flat_map(|c| [(c, 1.0), (c, 2.0), (c, -1.0)]) {
            let mut next = p.to_project();
            let at = next.clips.position(piece.id.as_str()).unwrap();
            {
                let mut c = next.clips.make_mut(at);
                let k = c.fade_clock.clone().expect("a cut fade has a clock");
                let by = |t: Time, f: f64| t.mul_f64(f).unwrap();
                let (i, o) = (c.fade_in.unwrap(), c.fade_out.unwrap());
                if rate == 2.0 {
                    (c.fade_in, c.fade_out) = (Some(by(i, 2.0)), Some(by(o, 2.0)));
                    c.fade_clock =
                        Some(Clock { origin: by(k.origin, 2.0), rate, duration: by(k.duration, 2.0), extra: k.extra });
                } else if rate == -1.0 {
                    (c.fade_in, c.fade_out) = (Some(o), Some(i));
                    c.fade_clock =
                        Some(Clock { origin: k.duration - k.origin, rate, duration: k.duration, extra: k.extra });
                }
            }
            let start = ValidProject::check(next).expect("valid");
            for (n, (a, b)) in level(&start).iter().zip(&before).enumerate() {
                assert!((a - b).abs() < 2e-5, "cut {cut}, rate {rate}, sample {n}: {a}, not {b}");
            }
            for new in [0.0, 0.12] {
                for out in [true, false] {
                    let what = format!("cut {cut}, piece at {}, rate {rate}, fade {new} out {out}", piece.start);
                    let t = Some(secs(new));
                    let sound = if out {
                        ClipSound { fade_out: t, ..Default::default() }
                    } else {
                        ClipSound { fade_in: t, ..Default::default() }
                    };
                    let Some(edited) = set_clip_sound(&start, piece.id.as_str(), &sound, ctx(0.0)).expect("edits")
                    else {
                        continue;
                    };
                    let after = level(&edited);
                    let (a, b) = (piece.start.as_secs_f64(), piece.end().as_secs_f64());
                    for n in (0..after.len()).step_by(37) {
                        let s = n as f64 / 48000.0;
                        // What the fades are worth here, by the clip's own 0.8 s and 0.6 s.
                        let (fade_in, fade_out) = ((s / 0.8).min(1.0), ((2.0 - s) / 0.6).min(1.0));
                        let want = match (s >= a && s < b, out) {
                            (false, _) => fade_in.min(fade_out),
                            (true, true) if new == 0.0 || b - s >= new => fade_in,
                            (true, false) if new == 0.0 || s - a >= new => fade_out,
                            _ => continue,
                        };
                        assert!((after[n] as f64 - 0.5 * want).abs() < 1e-4, "{what}: {} for {want} at {s}", after[n]);
                    }
                    if new > 0.0 {
                        let edge = if out { b - 1e-4 } else { a + 1e-4 };
                        assert!(after[(edge * 48000.0) as usize].abs() < 1e-3, "{what}: the new fade is silent there");
                    }
                }
            }
        }
    }
}
