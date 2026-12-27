//! The sound sync on made-up envelopes: unrelated clips must not match, true ones must be found.

use super::*;

/// A small deterministic random source.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }
    fn between(&mut self, a: f64, b: f64) -> f64 {
        a + (b - a) * self.next()
    }
}

/// The loudness of speech, every 10 ms: syllable bursts of 80-180 ms about 4 a second in phrases
/// of 1-4 s, with pauses of 0.3-2 s between them.
fn speech(seed: u64, seconds: f64) -> Vec<f64> {
    let mut r = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    for _ in 0..8 {
        r.next();
    }
    let n = (seconds * ENV_RATE) as usize;
    let mut amp = vec![0.0; n];
    let mut t = r.between(0.0, 1.0);
    while t < seconds {
        let end = t + r.between(1.0, 4.0);
        while t < end.min(seconds) {
            let len = r.between(0.08, 0.18);
            let a = r.between(0.3, 1.0);
            for i in 0..(len * ENV_RATE) as usize {
                let k = (t * ENV_RATE) as usize + i;
                if k < n {
                    amp[k] += a * (std::f64::consts::PI * i as f64 / (len * ENV_RATE)).sin().powi(2);
                }
            }
            t += r.between(0.15, 0.3);
        }
        t += r.between(0.3, 2.0);
    }
    amp
}

/// What a camera hears: the source at `gain`, a second talker (or the room) at `crosstalk` of it,
/// and a little steady noise, as the energy per window.
fn camera(source: &[f64], gain: f64, other: &[f64], crosstalk: f64) -> Vec<f64> {
    source.iter().zip(other).map(|(s, o)| (gain * s).powi(2) + (crosstalk * o).powi(2) + 1e-7).collect()
}

fn env(energy: &[f64]) -> Vec<f32> {
    shape(energy).expect("not silent")
}

fn independent(seed: u64, seconds: f64) -> Vec<f32> {
    let a = speech(seed, seconds);
    env(&a.iter().map(|v| v * v + 1e-7).collect::<Vec<_>>())
}

fn white(seed: u64, seconds: f64) -> Vec<f32> {
    let mut r = Rng(seed.wrapping_mul(0x2545_F491_4F6C_DD1D) | 1);
    (0..(seconds * ENV_RATE) as usize).map(|_| (r.next() + r.next() + r.next() - 1.5) as f32).collect()
}

/// A smoothed LCG noise, as the first review's proof made.
fn smoothed(seed: u64, seconds: f64) -> Vec<f32> {
    let mut x = seed as u32 ^ 0x1234_5678;
    let noise: Vec<f32> = (0..(seconds * ENV_RATE) as usize + 4)
        .map(|_| {
            x = x.wrapping_mul(1103515245).wrapping_add(12345);
            (x >> 16) as f32 / 65536.0
        })
        .collect();
    let s: Vec<f32> = noise.windows(5).map(|w| w.iter().sum::<f32>() / 5.0).collect();
    let half = 50;
    (0..s.len())
        .map(|i| {
            let (a, b) = (i.saturating_sub(half), (i + half + 1).min(s.len()));
            s[i] - s[a..b].iter().sum::<f32>() / (b - a) as f32
        })
        .collect()
}

/// Makes an envelope from a seed and a length in seconds.
type Make = fn(u64, f64) -> Vec<f32>;

fn accepted(a: &[f32], b: &[f32]) -> bool {
    find_lag(a, b, 60.0).is_some_and(|l| l.is_sure())
}

/// Clips that have nothing to do with each other are never lined up, however short they are: the
/// extremes of a long search have only a second or two of sound to go on.
#[test]
fn unrelated_clips_are_not_synced() {
    let kinds: [(&str, Make); 3] = [("white", white), ("smoothed", smoothed), ("speech", independent)];
    for (secs, seeds) in [(3.0, 60), (10.0, 40), (30.0, 20), (120.0, 4)] {
        for (name, make) in kinds {
            let taken = (0..seeds).filter(|s| accepted(&make(s * 2 + 1, secs), &make(s * 2 + 2, secs))).count();
            assert_eq!(taken, 0, "{taken} of {seeds} unrelated {name} envelopes of {secs} s were synced");
        }
    }
}

/// The same speech heard by two cameras (one quieter, each with other talk over it, so the
/// envelopes correlate at about 0.5 to 0.9) is found at the right lag within 20 ms: the second
/// camera starts later, is much shorter, or only half or more of them overlap.
#[test]
fn the_same_speech_is_found_at_its_lag() {
    // (seconds of a, seconds of b, where b starts in the source when a starts at 0)
    let cases: [(f64, f64, f64); 5] =
        [(20.0, 20.0, 4.0), (60.0, 60.0, 7.5), (120.0, 15.0, 31.0), (20.0, 20.0, 6.0), (40.0, 40.0, -5.0)];
    for (la, lb, start) in cases {
        for cross in [0.05, 0.3] {
            for s in 0..6u64 {
                let (from, to) = (start.min(0.0), la.max(lb + start));
                let total = to - from + 1.0;
                let shift = (-from * ENV_RATE) as usize;
                let src = speech(s + 500, total);
                let ea = env(&camera(&src, 1.0, &speech(s + 900, total), cross));
                let eb = env(&camera(&src, 0.2, &speech(s + 1300, total), 0.2 * cross));
                let a = ea[shift..shift + (la * ENV_RATE) as usize].to_vec();
                let b0 = (shift as f64 + start * ENV_RATE) as usize;
                let b = eb[b0..b0 + (lb * ENV_RATE) as usize].to_vec();
                let l = find_lag(&a, &b, 60.0).expect("they overlap");
                assert!(l.is_sure(), "a {la} b {lb} start {start} cross {cross} seed {s}: {l:?}");
                assert!((l.seconds - start).abs() <= 0.02, "a {la} b {lb} start {start} seed {s}: {l:?}");
                assert!(l.correlation > 0.45, "{l:?}");
            }
        }
    }
}

/// A steady beat matches itself at every beat: no one lag stands out, so none is taken.
#[test]
fn a_steady_beat_is_not_a_match() {
    let beat =
        |phase: usize| -> Vec<f32> { (0..6000).map(|t| if (t + phase) % 50 < 8 { 6.0 } else { -1.0 }).collect() };
    assert!(!accepted(&beat(0), &beat(17)));
}

#[test]
fn a_silent_or_short_source_is_refused() {
    assert!(shape(&vec![1e-12; 1000]).is_none(), "silence has no envelope");
    let dir = std::env::temp_dir().join(format!("splice-sync-refuse-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let make = |name: &str, source: &str| {
        let f = dir.join(name);
        splice_testmedia::ffmpeg(&["-f", "lavfi", "-i", source, f.to_str().unwrap()]);
        (name.to_string(), f)
    };
    let silent = make("silent.wav", "anullsrc=r=48000:cl=mono:d=5");
    let short = make("short.wav", "sine=r=48000:f=220:d=1");
    let tone = make("tone.wav", "sine=r=48000:f=220:d=5");
    let why = sound_offsets(&[tone.clone(), silent]).unwrap_err();
    assert!(why.contains("silent"), "{why}");
    let why = sound_offsets(&[tone, short]).unwrap_err();
    assert!(why.contains("too little sound"), "{why}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A short clip that is the same sound as another's is found, though little of it is shared.
#[test]
fn a_short_clip_of_the_same_sound_is_found() {
    for seed in 0..10 {
        let a = smoothed(seed, 4.0);
        let b = a[50..].to_vec();
        let l = find_lag(&a, &b, 60.0).unwrap();
        assert!(l.is_sure(), "{l:?}");
        assert!((l.seconds - 0.5).abs() < 0.02, "{l:?}");
    }
}
