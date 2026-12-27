//! The native effects (hum removal, pitch, de-esser, echo, reverb, limiter) by measurement, as the
//! mix plays them: tones, impulses and noise of known level in, levels, times and spectra out;
//! what is delayed by looking ahead is made good; tails; and settings changed while they sound.

use std::sync::Arc;

use serde_json::{Value, json};
use splice_audio::dsp::truepeak::TruePeak;
use splice_audio::mixer::{Mixer, MixerOptions};
use splice_audio::plan::{Plan, PlanOptions};
use splice_audio::source::MemoryProvider;

const RATE: u32 = 48000;
const R: f64 = RATE as f64;

fn plan(clips: Value, mix: Value, master: Value) -> Arc<Plan> {
    let mut p = json!({
        "name": "t", "width": 32, "height": 18, "fps": 25,
        "media": [{"id": "s", "name": "s", "type": "audio", "duration": 60, "src": ""}],
        "clips": clips, "trackMix": mix,
    });
    if !master.is_null() {
        p["masterFx"] = master;
    }
    let options = splice_model::migrate::ImportOptions { validate: true, rate: None };
    let p = splice_model::migrate::import_reference(&p, options).expect("imports").project;
    Arc::new(Plan::new(&p, &PlanOptions::default()).expect("plans"))
}

fn clip(start: f64, duration: f64, fx: Value) -> Value {
    json!({"id": format!("c{start}"), "type": "audio", "mediaId": "s", "track": -1, "start": start, "duration": duration, "in": start, "audioFx": fx})
}

/// `sound` is the whole source, a stereo pair of the same.
fn source(sound: Vec<f32>) -> Arc<MemoryProvider> {
    let mut m = MemoryProvider::new();
    m.insert("s", RATE, 2, sound.iter().flat_map(|x| [*x, *x]).collect());
    Arc::new(m)
}

fn mixer(plan: Arc<Plan>, sound: Vec<f32>) -> Mixer {
    let opts = MixerOptions { rate: RATE, preroll: RATE as usize / 4, ..Default::default() };
    Mixer::new(plan, source(sound), opts)
}

/// `seconds` of the mix from 0, left.
fn render(plan: Arc<Plan>, sound: Vec<f32>, seconds: f64) -> Vec<f32> {
    let n = (seconds * R) as usize;
    let mut out = vec![vec![0f32; n]; 2];
    mixer(plan, sound).render(0, &mut out, n).expect("renders");
    out.swap_remove(0)
}

/// One clip of `sound` with `fx`, `seconds` long, and the mix `more` seconds past it.
fn through(fx: Value, sound: Vec<f32>, seconds: f64, more: f64) -> Vec<f32> {
    render(plan(json!([clip(0.0, seconds, fx)]), json!({}), Value::Null), sound, seconds + more)
}

fn tone(freq: f64, amp: f64, seconds: f64) -> Vec<f32> {
    (0..(seconds * R) as usize).map(|n| (amp * (std::f64::consts::TAU * freq * n as f64 / R).sin()) as f32).collect()
}

fn add(a: &[f32], b: &[f32]) -> Vec<f32> {
    a.iter().zip(b).map(|(a, b)| a + b).collect()
}

fn noise(amp: f32, seconds: f64) -> Vec<f32> {
    let mut x = 0x2545_F491_4F6C_DD1Du64;
    (0..(seconds * R) as usize)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            amp * ((x >> 40) as f32 / (1u32 << 23) as f32 - 1.0)
        })
        .collect()
}

fn impulse(at: usize, amp: f32, seconds: f64) -> Vec<f32> {
    let mut x = vec![0f32; (seconds * R) as usize];
    x[at] = amp;
    x
}

/// The level of the tone at `freq` in `x`, dB re full scale (a Hann-windowed DFT bin).
fn level(x: &[f32], freq: f64) -> f64 {
    let (mut re, mut im, mut sum) = (0.0, 0.0, 0.0);
    let len = x.len() as f64;
    for (n, x) in x.iter().enumerate() {
        let w = 0.5 - 0.5 * (std::f64::consts::TAU * (n as f64 + 0.5) / len).cos();
        let p = std::f64::consts::TAU * freq * n as f64 / R;
        re += w * *x as f64 * p.cos();
        im += w * *x as f64 * p.sin();
        sum += w;
    }
    20.0 * (2.0 * re.hypot(im) / sum).max(1e-12).log10()
}

fn rms(x: &[f32]) -> f64 {
    (x.iter().map(|x| (*x as f64).powi(2)).sum::<f64>() / x.len() as f64).sqrt()
}

/// Sample for sample the same, or where it is not.
fn same(got: &[f32], want: &[f32], what: &str) {
    assert_eq!(got.len(), want.len(), "{what}");
    if let Some(n) = got.iter().zip(want).position(|(a, b)| a != b) {
        let off = got.iter().zip(want).filter(|(a, b)| a != b).count();
        panic!("{what}: sample {n} is {}, not {} ({off} of {} differ)", got[n], want[n], got.len());
    }
}

fn db(x: f64) -> f64 {
    20.0 * x.max(1e-12).log10()
}

fn at(seconds: f64) -> usize {
    (seconds * R) as usize
}

#[test]
fn hum_removal_takes_the_hum_and_its_harmonics_and_leaves_what_lies_between() {
    for hum in [50.0, 60.0] {
        // Hum with 4 harmonics, one beyond those asked for, and a voice between them.
        let voice = [75.0, 330.0, 1000.0, 4000.0];
        let mut x = vec![0f32; at(6.0)];
        for f in (1..=5).map(|n| n as f64 * hum).chain(voice) {
            x = add(&x, &tone(f, 0.05, 6.0));
        }
        let fx = json!({"hum": {"frequency": hum, "strength": 40, "harmonics": 4}});
        let y = through(fx, x.clone(), 6.0, 0.0);
        let (x, y) = (&x[at(3.0)..at(5.0)], &y[at(3.0)..at(5.0)]);
        for n in 1..=4 {
            let f = n as f64 * hum;
            let change = level(y, f) - level(x, f);
            assert!((change + 40.0).abs() < 0.5, "{f} Hz of {hum} Hz hum: {change:.2} dB");
        }
        for f in voice.into_iter().chain([5.0 * hum]) {
            let change = level(y, f) - level(x, f);
            assert!(change.abs() < 0.5, "{f} Hz beside {hum} Hz hum: {change:.2} dB");
        }
    }
}

#[test]
fn a_de_esser_turns_down_loud_esses_by_its_amount_and_nothing_else() {
    let fx = json!({"deess": {"frequency": 5000, "threshold": -30, "amount": 8}});
    // An ess at -12 dBFS over a vowel; then the same ess at -40, under the threshold.
    let vowel = tone(400.0, 0.2, 2.0);
    let ess = tone(9000.0, 0.25, 2.0);
    let y = through(fx.clone(), add(&vowel, &ess), 2.0, 0.0);
    let part = at(1.0)..at(1.5);
    let (e, v) = (level(&y[part.clone()], 9000.0) - db(0.25), level(&y[part.clone()], 400.0) - db(0.2));
    assert!((e + 8.0).abs() < 0.8, "the ess goes down by {e:.2} dB");
    assert!(v.abs() < 0.1, "the vowel by {v:.2} dB");
    let quiet = add(&vowel, &tone(9000.0, 0.01, 2.0));
    let y = through(fx.clone(), quiet.clone(), 2.0, 0.0);
    same(&y, &quiet, "nothing over the threshold: the sound as it was");
    // It lets go again: a vowel after the ess is not dull.
    let mut x = add(&vowel, &tone(9000.0, 0.01, 2.0));
    x[..at(1.0)].copy_from_slice(&add(&vowel, &ess)[..at(1.0)]);
    let y = through(fx, x, 2.0, 0.0);
    let after = level(&y[at(1.4)..at(1.8)], 9000.0) - db(0.01);
    assert!(after.abs() < 0.1, "0.4 s after the ess: {after:.2} dB");
}

#[test]
fn a_limiter_holds_the_true_peak_and_leaves_what_is_under_it_alone() {
    // Peaks between the samples: a quarter-rate tone 45° off them, whose samples read 3 dB low.
    let quarter: Vec<f32> = (0..at(2.0))
        .map(|n| {
            let loud = if (at(0.5)..at(1.0)).contains(&n) { 1.0 } else { 0.1 };
            (loud * (std::f64::consts::FRAC_PI_2 * n as f64 + std::f64::consts::FRAC_PI_4).sin()) as f32
        })
        .collect();
    let bursts: Vec<f32> =
        noise(0.9, 2.0).iter().enumerate().map(|(n, x)| if n / 3000 % 3 == 0 { *x } else { x * 0.05 }).collect();
    for (what, x) in [("a tone between samples", quarter), ("bursts of noise", bursts)] {
        for release in [1, 100, 2000] {
            let y = through(json!({"limiter": {"ceiling": -6, "release": release}}), x.clone(), 2.0, 0.0);
            let mut tp = TruePeak::new(1);
            tp.add(&[&y], y.len(), |_, _| ());
            let peak = db(tp.max_peak() as f64);
            assert!(peak <= -6.0 + 0.1, "{what}, release {release}: {peak:.3} dBTP");
            assert!(peak >= -7.0, "{what}, release {release}: held at the ceiling, not under it: {peak:.3} dBTP");
        }
    }
    // Under the ceiling every sample is the one that went in, at its own time.
    let quiet = noise(0.2, 1.0);
    same(&through(json!({"limiter": {"ceiling": -6}}), quiet.clone(), 1.0, 0.0), &quiet, "under the ceiling");
    // The release: 99 % of the way back in its time.
    let mut x = vec![0.1f32; at(2.0)];
    x[at(0.5)..at(0.6)].fill(1.0);
    let y = through(json!({"limiter": {"ceiling": -20, "release": 500}}), x, 2.0, 0.0);
    let gain = |t: f64| y[at(t)] as f64 / 0.1;
    let (half, end) = ((gain(0.6 + 0.25) - 0.1) / 0.9, (gain(0.6 + 0.51) - 0.1) / 0.9);
    assert!((half - 0.9).abs() < 0.01 && (end - 0.99).abs() < 0.003, "half the release {half:.3}, all of it {end:.4}");
}

#[test]
fn an_echo_repeats_at_its_time_and_dies_by_its_feedback() {
    let fx = json!({"echo": {"time": 250, "feedback": 50, "amount": 80}});
    let y = through(fx, impulse(4800, 0.5, 1.0), 0.5, 3.0);
    for k in 0..6 {
        let n = 4800 + k * 12000;
        let want = if k == 0 { 0.5 } else { 0.5 * 0.8 * 0.5f64.powi(k as i32 - 1) };
        assert!((y[n] as f64 - want).abs() < 1e-6, "repeat {k}: {} not {want}", y[n]);
    }
    assert_eq!(y.iter().filter(|x| x.abs() > 1e-4).count(), 13, "and nothing between them, to 60 dB down");
}

/// Seconds the sound's energy after `from` takes to fall 60 dB (Schroeder's backward integral,
/// read from 5 to 35 dB down).
fn decay(y: &[f32], from: usize) -> f64 {
    let mut sum = 0.0;
    let mut left: Vec<f64> = y[from..]
        .iter()
        .rev()
        .map(|x| {
            sum += (*x as f64).powi(2);
            sum
        })
        .collect();
    left.reverse();
    let when = |d: f64| left.iter().position(|e| *e < left[0] * 10f64.powf(d / 10.0)).expect("decays") as f64 / R;
    2.0 * (when(-35.0) - when(-5.0))
}

#[test]
fn a_reverb_starts_after_its_pre_delay_and_lasts_as_long_as_its_room() {
    let fx = |amount: f64, size: f64, damping: f64, predelay: f64| json!({"reverb": {"amount": amount, "size": size, "damping": damping, "predelay": predelay}});
    for (size, seconds) in [(0.0, 0.25), (50.0, 1.118), (100.0, 5.0)] {
        let y = through(fx(100.0, size, 0.0, 0.0), impulse(4800, 1.0, 0.5), 0.2, 6.5);
        let took = decay(&y, 4801);
        assert!((took / seconds - 1.0).abs() < 0.12, "size {size}: 60 dB in {took:.2} s, not {seconds}");
    }
    // The first reflection comes the pre-delay later, no earlier.
    let first = |predelay: f64| {
        let y = through(fx(100.0, 30.0, 50.0, predelay), impulse(4800, 1.0, 0.5), 0.2, 1.0);
        assert_eq!(y[4800], 1.0, "the sound itself is not changed");
        (4801..y.len()).find(|n| y[*n].abs() > 1e-6).expect("a reflection") - 4800
    };
    assert_eq!(first(120.0) - first(20.0), 4800, "100 ms more pre-delay is 100 ms later");
    // Damped, high sound dies away faster than low.
    let burst = |f: f64| {
        let mut x = tone(f, 0.5, 1.0);
        x[at(0.3)..].fill(0.0);
        let y = through(fx(100.0, 60.0, 80.0, 0.0), x, 0.4, 3.0);
        db(rms(&y[at(0.9)..at(1.1)]))
    };
    assert!(burst(300.0) - burst(8000.0) > 12.0, "low {:.1} dB, high {:.1} dB", burst(300.0), burst(8000.0));
    // At 100 % steady noise is about as loud wet as dry, in any room; at 0 % nothing is added.
    let x = noise(0.2, 9.0);
    for size in [0.0, 40.0, 100.0] {
        let y = through(fx(100.0, size, 0.0, 0.0), x.clone(), 9.0, 0.0);
        let wet: Vec<f32> = y.iter().zip(&x).map(|(y, x)| y - x).collect();
        let against = db(rms(&wet[at(7.0)..])) - db(rms(&x[at(7.0)..]));
        assert!(against.abs() < 2.0, "size {size}: wet {against:.2} dB against dry");
    }
    same(&through(fx(0.0, 100.0, 0.0, 0.0), x.clone(), 9.0, 0.0), &x, "at 0 %");
}

#[test]
fn a_pitch_shift_moves_every_tone_by_its_ratio_and_keeps_level_and_length() {
    for semitones in [-12.0, -5.0, -0.5, 0.35, 3.0, 7.0, 12.0f64] {
        for f in [150.0, 440.0, 2500.0] {
            let y = through(json!({"pitch": {"semitones": semitones}}), tone(f, 0.25, 3.0), 3.0, 0.0);
            let part = &y[at(1.0)..at(2.5)];
            let moved = f * 2f64.powf(semitones / 12.0);
            let change = level(part, moved) - db(0.25);
            // What is not the shifted tone: the rest of the power.
            let rest = db((rms(part).powi(2) - (10f64.powf(level(part, moved) / 20.0)).powi(2) / 2.0).max(0.0).sqrt())
                - db(0.25 / 2f64.sqrt());
            println!("{semitones:>5} semitones, {f} Hz: level {change:+.2} dB, the rest {rest:.1} dB");
            assert!(change.abs() < 0.5, "{semitones} semitones, {f} Hz: {change:.2} dB at {moved:.1} Hz");
            assert!(rest < -18.0, "{semitones} semitones, {f} Hz: the rest is {rest:.1} dB");
        }
    }
    // Same length, and a word is where it was: a burst's middle within a jump's reach.
    for semitones in [-12, 12] {
        let mut x = vec![0f32; at(3.0)];
        x[at(1.0)..at(2.0)].copy_from_slice(&tone(300.0, 0.5, 1.0));
        let y = through(json!({"pitch": {"semitones": semitones}}), x, 3.0, 0.0);
        let on: Vec<usize> = (0..y.len()).filter(|n| y[*n].abs() > 0.1).collect();
        let (from, to) = (on[0] as f64 / R, on[on.len() - 1] as f64 / R);
        assert!((from - 1.0).abs() < 0.026 && (to - 2.0).abs() < 0.026, "{semitones}: from {from:.3} to {to:.3} s");
    }
    let x = noise(0.5, 1.0);
    same(&through(json!({"pitch": {"semitones": 0}}), x.clone(), 1.0, 0.0), &x, "0 semitones is the sound itself");
}

/// Every stage that looks ahead, set so that it changes nothing: what it delays must be made good.
#[test]
fn what_looks_ahead_is_never_late_on_a_clip_a_track_or_the_master() {
    let x = noise(0.1, 2.0);
    let look = json!({"pitch": {"semitones": 0}, "limiter": {"ceiling": 0}});
    let none = json!({});
    let master = json!({"limiter": {"ceiling": 0}});
    let clips = |fx: &Value| {
        // Two tracks of the same sound: one late against the other would comb, not double.
        let mut b = clip(0.2, 1.0, none.clone());
        b["track"] = json!(-2);
        b["id"] = json!("b");
        json!([clip(0.2, 1.0, fx.clone()), b])
    };
    let mix = |fx: &Value| json!({"-1": {"fx": fx}, "-2": {}});
    let plain = render(plan(clips(&none), mix(&none), Value::Null), x.clone(), 1.5);
    for (what, p) in [
        ("clip", plan(clips(&look), mix(&none), Value::Null)),
        ("track", plan(clips(&none), mix(&look), Value::Null)),
        ("master", plan(clips(&none), mix(&none), master.clone())),
        ("all three", plan(clips(&look), mix(&look), master)),
    ] {
        same(&render(p.clone(), x.clone(), 1.5), &plain, &format!("{what}: from the start"));
        // And from the middle, where the mix has to have read ahead of a position it starts at.
        let mut out = vec![vec![0f32; 4800]; 2];
        mixer(p, x.clone()).render(31_111, &mut out, 4800).unwrap();
        same(&out[0], &plain[31_111..31_111 + 4800], &format!("{what}: from the middle"));
    }
}

#[test]
fn a_tail_rings_on_past_the_clip_and_does_not_leak_past_a_seek() {
    let fx = json!({"reverb": {"amount": 100, "size": 50}, "echo": {"time": 300, "amount": 50}});
    let x = noise(0.3, 8.0);
    let one = plan(json!([clip(0.0, 1.0, fx.clone()), clip(6.0, 1.0, json!({}))]), json!({}), Value::Null);
    let y = render(one.clone(), x.clone(), 6.0);
    // The clip's sound stops at 1 s; what rings after it is there at once, and gone by 4 s.
    let (last, next, later) = (rms(&y[at(0.9)..at(1.0)]), rms(&y[at(1.0)..at(1.1)]), rms(&y[at(4.0)..at(4.5)]));
    assert!(db(next) - db(last) > -12.0, "right after the clip: {:.1} dB", db(next) - db(last));
    assert!(db(later) < -70.0, "3 s later: {:.1} dB", db(later));
    // A seek past it, on the mixer that was playing it, is as quiet as a mixer that never did.
    let mut m = mixer(one.clone(), x.clone());
    let mut out = vec![vec![0f32; at(1.2)]; 2];
    m.render(0, &mut out, at(1.2)).unwrap();
    m.render(at(1.6) as i64, &mut out, 4800).unwrap();
    assert!(out[0][..4800].iter().all(|x| *x == 0.0), "the tail leaks past a seek");
    // (A track's effects are run in before the place: what they hold is that and no more.)
    let track = plan(json!([clip(0.0, 3.0, json!({}))]), json!({"-1": {"fx": fx.clone()}}), Value::Null);
    let mut played = mixer(track.clone(), x.clone());
    played.render(at(1.0) as i64, &mut out, at(1.2)).unwrap();
    played.render(at(2.5) as i64, &mut out, 4800).unwrap();
    let mut fresh = vec![vec![0f32; 4800]; 2];
    mixer(track, x.clone()).render(at(2.5) as i64, &mut fresh, 4800).unwrap();
    same(&out[0][..4800], &fresh[0], "a track after a seek");
    // Cut in two, the clip rings as it did whole: each half's tail runs on under the other.
    let cut = plan(json!([clip(0.0, 0.48, fx.clone()), clip(0.48, 0.52, fx)]), json!({}), Value::Null);
    let halves = render(cut, x, 5.0);
    let worst = halves.iter().zip(&y).map(|(a, b)| (a - b).abs()).fold(0f32, f32::max);
    assert!(worst < 1e-5, "a cut is heard in the tail: {worst}");
}

#[test]
fn a_clips_limiter_holds_the_clip_and_its_tracks_fader_moves_it() {
    // +6 dB on the clip into its own ceiling of -12, the track's fader at 200 %.
    let mut c = clip(0.0, 1.0, json!({"limiter": {"ceiling": -12}}));
    c["volume"] = json!(200);
    for (gain, want) in [(100, -12.0), (200, -5.98), (50, -18.02)] {
        let y =
            render(plan(json!([c.clone()]), json!({"-1": {"gain": gain}}), Value::Null), tone(500.0, 0.5, 1.0), 1.0);
        let peak = db(y[at(0.5)..].iter().fold(0f32, |m, x| m.max(x.abs())) as f64);
        assert!((peak - want).abs() < 0.1, "fader {gain}: {peak:.2} dB, not {want}");
    }
}

fn everything(k: f64) -> Value {
    json!({
        "boost": 3.0 * k, "hum": {"strength": 40.0 * k}, "denoise": {"amount": 1.0 + 11.0 * k},
        "gate": {"threshold": -80.0 + 20.0 * k}, "pitch": {"semitones": 5.0 * k},
        "eq": {"bands": [{"type": "peak", "freq": 800, "gain": 0.1 + 6.0 * k}]},
        "deess": {"amount": 12.0 * k}, "comp": {"threshold": -10.0 - 20.0 * k},
        "echo": {"amount": 60.0 * k, "feedback": 60}, "reverb": {"amount": 60.0 * k, "size": 80},
        "limiter": {"ceiling": -3}
    })
}

#[test]
fn silence_bad_samples_and_block_sizes_do_no_harm() {
    let all = plan(
        json!([clip(0.0, 2.0, everything(1.0))]),
        json!({"-1": {"fx": everything(1.0)}}),
        json!({"limiter": {"ceiling": -1}}),
    );
    assert!(render(all.clone(), vec![0.0; at(2.0)], 3.0).iter().all(|x| *x == 0.0), "silence stays silence");
    // A sample that is not a number, one that is infinite, and the smallest there are.
    let mut x = noise(0.3, 2.0);
    (x[1000], x[2000]) = (f32::NAN, f32::INFINITY);
    x[3000..4000].fill(f32::MIN_POSITIVE / 8.0);
    let y = render(all.clone(), x.clone(), 6.0);
    assert!(y.iter().all(|v| v.is_finite()), "one bad sample spoils what follows");
    assert!(rms(&y[at(1.0)..at(1.5)]) > 0.01, "and the sound goes on");
    // The same samples whatever the pieces it is asked for in.
    let mut m = mixer(all, x);
    let (mut out, mut got, mut n) = (vec![vec![0f32; 5000]; 2], Vec::new(), 1);
    while got.len() < at(2.5) {
        n = (n * 7 + 3) % 4999 + 1;
        m.render(got.len() as i64, &mut out, n).unwrap();
        got.extend_from_slice(&out[0][..n]);
    }
    let first = got.iter().zip(&y).position(|(a, b)| a != b);
    assert_eq!(first.filter(|n| *n < at(2.5)), None, "differs from there on");
}

/// The largest change of slope between neighbouring samples: a click, in a slow smooth sound.
fn roughest(y: &[f32]) -> (f32, usize) {
    y.windows(3)
        .enumerate()
        .map(|(i, w)| ((w[2] - 2.0 * w[1] + w[0]).abs(), i))
        .fold((0.0, 0), |a, b| if b.0 > a.0 { b } else { a })
}

#[test]
fn settings_changed_while_they_sound_step_nowhere_and_arrive() {
    // A low tone through everything at once, each part jumping its whole way: on the clip, on its
    // track, and the clip's level and the track's fader and pan.
    let sound = tone(110.0, 0.2, 8.0);
    let at_clip = |k: f64| {
        let mut c = clip(0.0, 8.0, everything(k));
        c["volume"] = json!(100.0 * k);
        c["pan"] = json!(-60.0 * k);
        plan(json!([c]), json!({}), Value::Null)
    };
    let on_track = |k: f64| {
        let mix = json!({"-1": {"fx": everything(k), "gain": 150.0 * k, "pan": 40.0 * k}});
        plan(json!([clip(0.0, 8.0, json!({}))]), mix, json!({"comp": {"threshold": -5.0 - 40.0 * k}}))
    };
    type Shape<'a> = &'a dyn Fn(f64) -> Arc<Plan>;
    let shapes: [(&str, Shape); 2] = [("clip", &at_clip), ("track", &on_track)];
    for (what, shape) in shapes {
        let mut m = mixer(shape(0.4), sound.clone());
        let mut out = vec![vec![0f32; 256]; 2];
        let mut y = Vec::new();
        for i in 0..(at(6.0) / 256) {
            // A drag: a move every 3 blocks (16 ms), then a jump of the whole range.
            let k = match i {
                200..=500 => Some(0.5 + 0.5 * ((i - 200) as f64 / 30.0).sin()),
                560 => Some(0.0),
                620 => Some(1.0),
                _ => None,
            };
            if let Some(k) = k.filter(|_| i % 3 == 2 || i >= 560) {
                assert!(m.retune(shape(k), |_| (1.0, 1.0)), "{what}: taken in place");
            }
            m.render((i * 256) as i64, &mut out, 256).unwrap();
            y.extend_from_slice(&out[0]);
        }
        let (steady, _) = roughest(&y[at(0.6)..at(1.0)]);
        let (moved, when) = roughest(&y[at(1.05)..]);
        println!("{what}: roughest {moved:.5} while moving, {steady:.5} before");
        assert!(moved < 0.004, "{what}: a step of {moved} {:.3} s in", 1.05 + when as f64 / R);
        // It ends up where a mix made with those settings is.
        let want = render(shape(1.0), sound.clone(), 6.0);
        // (Its level: the pitch's jumps fall elsewhere after a drag, so not its every sample.)
        let part = at(5.0)..at(5.9);
        let off = db(rms(&y[part.clone()])) - db(rms(&want[part]));
        assert!(off.abs() < 0.3, "{what}: {off:.2} dB from a mix made with those settings");
    }
}

#[test]
fn a_change_of_settings_keeps_what_the_effects_know() {
    // A compressor deep in reduction whose threshold moves by a hair must not let the sound jump;
    // a reverb whose amount moves keeps ringing.
    let sound = tone(200.0, 0.8, 4.0);
    let comp = |t: f64| {
        plan(
            json!([clip(0.0, 4.0, json!({"comp": {"threshold": t, "ratio": 20, "attack": 500, "release": 5000}}))]),
            json!({}),
            Value::Null,
        )
    };
    let mut m = mixer(comp(-30.0), sound);
    let mut out = vec![vec![0f32; at(1.0)]; 2];
    m.render(0, &mut out, at(1.0)).unwrap();
    let before = rms(&out[0][at(0.9)..]);
    assert!(m.retune(comp(-30.5), |_| (1.0, 1.0)));
    m.render(at(1.0) as i64, &mut out, at(0.1)).unwrap();
    let after = db(rms(&out[0][..at(0.1)])) - db(before);
    assert!(after.abs() < 0.6, "the compressor starts over: {after:.2} dB");
    let room =
        |a: f64| plan(json!([clip(0.0, 0.5, json!({"reverb": {"amount": a, "size": 70}}))]), json!({}), Value::Null);
    let mut m = mixer(room(80.0), noise(0.3, 0.5));
    m.render(0, &mut out, at(0.6)).unwrap();
    let ringing = rms(&out[0][at(0.55)..at(0.6)]);
    assert!(m.retune(room(40.0), |_| (1.0, 1.0)));
    m.render(at(0.6) as i64, &mut out, at(0.1)).unwrap();
    let change = db(rms(&out[0][at(0.02)..at(0.07)])) - db(ringing);
    assert!((-9.0..-5.0).contains(&change), "half the reverb is 6 dB less of the same tail: {change:.1} dB");
    // An echo still to come is not lost: turned down before it comes, it comes that much lower.
    let echo =
        |a: f64| plan(json!([clip(0.0, 0.2, json!({"echo": {"time": 300, "amount": a}}))]), json!({}), Value::Null);
    let first = |then: f64| {
        let mut m = mixer(echo(80.0), noise(0.3, 0.5));
        let mut out = vec![vec![0f32; at(0.25)]; 2];
        m.render(0, &mut out, at(0.25)).unwrap();
        assert!(m.retune(echo(then), |_| (1.0, 1.0)));
        m.render(at(0.25) as i64, &mut out, at(0.25)).unwrap();
        rms(&out[0][at(0.1)..at(0.2)])
    };
    let change = db(first(40.0)) - db(first(80.0));
    assert!(first(80.0) > 0.03 && (change + 6.02).abs() < 0.05, "half the echo is 6 dB less of it: {change:.2} dB");
}

#[test]
fn only_levels_and_settings_are_taken_in_place() {
    let base = json!([clip(0.0, 2.0, json!({"comp": {}}))]);
    let p = || plan(base.clone(), json!({"-1": {}}), Value::Null);
    let with = |key: &str, v: Value| {
        let mut c = base.clone();
        c[0][key] = v;
        plan(c, json!({"-1": {}}), Value::Null)
    };
    let mut m = mixer(p(), noise(0.2, 3.0));
    let mut out = vec![vec![0f32; 1024]; 2];
    m.render(0, &mut out, 1024).unwrap();
    for (what, plan) in [
        ("trimmed", with("duration", json!(1.5))),
        ("slipped", with("in", json!(0.5))),
        ("faster", with("speed", json!(1.5))),
        ("another channel", with("channelMap", json!("left"))),
        ("a limiter, which looks ahead", with("audioFx", json!({"limiter": {"ceiling": -1}}))),
        ("muted", plan(base.clone(), json!({"-1": {"mute": true}}), Value::Null)),
        ("another track", with("track", json!(-2))),
    ] {
        assert!(!m.retune(plan, |_| (1.0, 1.0)), "{what}: not the same sound");
    }
    for (what, plan) in [
        ("volume", with("volume", json!(20))),
        ("a fade", with("fadeIn", json!(1.0))),
        (
            "an EQ added",
            with("audioFx", json!({"comp": {}, "eq": {"bands": [{"type": "peak", "freq": 100, "gain": 3}]}})),
        ),
        ("effects off", with("audioFx", json!({"comp": {"enabled": false}}))),
        (
            "the fader automated",
            plan(base.clone(), json!({"-1": {"keyframes": {"volume": [{"time": 0, "value": 50}]}}}), Value::Null),
        ),
    ] {
        assert!(m.retune(plan, |_| (1.0, 1.0)), "{what}: taken in place");
    }
}

/// Up drifts to one side and down to the other: changed from down to up in the middle of a jump,
/// the reader would run past the newest sound into what was written a tenth of a second before.
#[test]
fn pitch_changed_from_down_to_up_plays_nothing_old() {
    use splice_audio::dsp::pitch::{Pitch, PitchSettings};
    let (down, up) = (PitchSettings { semitones: -12.0 }, PitchSettings { semitones: 12.0 });
    // (The burst is over in what comes out after its length, the delay and a jump's reach back.)
    for (from, to, first) in [(down, up, 4600), (up, down, 5200)] {
        for low in [20.0, 27.0, 35.0] {
            // (Low, so that a jump goes far: to where the same part of the wave comes again.)
            let mut x = tone(4000.0, 0.9, 0.2);
            x[2200..].copy_from_slice(&tone(low, 0.05, 0.2)[2200..]);
            let x: Vec<f64> = x.iter().map(|x| *x as f64).collect();
            let mut p = Pitch::new(&from, R, 1);
            p.process(&mut [x[..first].to_vec()], first);
            for change in (first..6400).step_by(40) {
                let mut after = [x[change..change + 1500].to_vec()];
                p.retuned(&to, R).process(&mut after, 1500);
                let most = after[0].iter().fold(0f64, |m, x| m.max(x.abs()));
                assert!(most < 0.08, "{} to {} at {change}, {low} Hz: {most:.3}", from.semitones, to.semitones);
                p.process(&mut [x[change..change + 40].to_vec()], 40);
            }
        }
    }
}

/// Pitch reads ahead, but not into what was trimmed off after the clip's end.
#[test]
fn pitch_plays_nothing_of_what_was_trimmed_off() {
    let mut x = tone(200.0, 0.01, 2.0);
    let end = at(1.0);
    x[end..].copy_from_slice(&tone(1000.0, 0.8, 1.0));
    for more in [json!({}), json!({"speed": 1.5})] {
        for semitones in [-12.0, -3.0, 5.0] {
            let mut c = clip(0.0, 1.0, json!({"pitch": {"semitones": semitones}}));
            c.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            let mut x = x.clone();
            if more.get("speed").is_some() {
                // (The clip then ends 1.5 s into its source.)
                x[end..at(1.5)].copy_from_slice(&tone(200.0, 0.01, 0.5));
            }
            let y = render(plan(json!([c]), json!({}), Value::Null), x, 1.0);
            let most = y.iter().fold(0f32, |m, x| m.max(x.abs()));
            assert!(most < 0.03, "{semitones} semitones, {more}: {most}");
            // And the clip's own sound goes on to its end.
            assert!(rms(&y[at(0.9)..at(0.97)]) > 0.004, "{semitones} semitones, {more}");
        }
    }
}

/// A fader that is held (a trim) while other settings are taken in place: the trim is of the new
/// sound once, and what fades out is as loud as it was.
#[test]
fn a_change_in_place_under_a_held_fader_steps_nowhere() {
    let level = |v: f64, fx: Value| {
        let mut c = clip(0.0, 2.0, fx);
        c["volume"] = json!(v);
        plan(json!([c]), json!({}), Value::Null)
    };
    let steady = vec![0.2f32; at(2.0)];
    // (A limiter that does nothing: the clip then has a tail's way through the mix.)
    for fx in [json!({}), json!({"limiter": {"ceiling": 0}})] {
        for (was, now) in [(2.0, 2.0), (2.0, 0.0), (0.0, 1.0), (1.0, 1.5)] {
            let mut m = mixer(level(100.0, fx.clone()), steady.clone());
            let mut out = vec![vec![0f32; 256]; 2];
            m.set_trims(&[(was, was)]);
            (0..40).for_each(|i| m.render(i * 256, &mut out, 256).unwrap());
            assert!((out[0][255] - 0.2 * was).abs() < 1e-3, "{}", out[0][255]);
            assert!(m.retune(level(50.0, fx.clone()), |_| (now, now)));
            let mut y = vec![out[0][255]];
            for i in 40..60 {
                m.render(i * 256, &mut out, 256).unwrap();
                y.extend_from_slice(&out[0]);
            }
            let (a, b) = (0.2 * was, 0.1 * now);
            assert!((y[y.len() - 1] - b).abs() < 1e-3, "{fx} {was} to {now}: ends at {}", y[y.len() - 1]);
            let step = y.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0, f32::max);
            assert!(step < 0.003, "{fx} {was} to {now}: a step of {step}");
            // (What is in the limiter still has the clip's old level, under the new fader.)
            let within = if fx.get("limiter").is_some() { 0.2 * now } else { b };
            let (low, high) = (a.min(b) - 1e-3, a.max(b).max(within) + 1e-3);
            let far = y.iter().fold((f32::MAX, f32::MIN), |f, x| (f.0.min(*x), f.1.max(*x)));
            assert!(far.0 > low && far.1 < high, "{fx} {was} to {now}: from {} to {}", far.0, far.1);
        }
    }
}
