//! Ducking: music that goes down while there is speech on another track, as ordinary volume
//! automation on the music's track.
//!
//! The speech track is measured as it is heard (its clips, effects, fader and automation; not its
//! mute and solo, and not the master): its level every 10 ms over 30 ms, both channels together.
//! Where that is over the threshold there is speech; what lasts less than 60 ms (a click) is not,
//! and pauses shorter than the longest one bridged are part of it. The music is at its lower level
//! from the first word to the last: the fade down ends where the speech begins, the fade up begins
//! where it ends.
//!
//! The points made are marked ([`AutomationPoint::duck`]). Made again, those are replaced and no
//! others; what the person set (their own points, or else the fader) is what the music goes down
//! from.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use splice_model::edit::curves;
use splice_model::schema::AutomationPoint;
use splice_model::time::FrameRate;
use splice_model::{Project, Time};

use crate::Error;
use crate::level::CANCELLED;
use crate::mixer::{Master, Mixer, MixerOptions};
use crate::plan::{MAX_TRACK_KEYFRAMES, Plan, PlanOptions, automation};
use crate::source::SourceProvider;

/// How the music goes down.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ducking {
    /// How far, dB.
    pub amount: f64,
    /// The fades down and up, seconds.
    pub down: f64,
    pub up: f64,
    /// Over this level there is speech, dBFS.
    pub threshold: f64,
    /// Pauses shorter than this are bridged, seconds.
    pub pause: f64,
}

impl Default for Ducking {
    fn default() -> Ducking {
        Ducking { amount: 12.0, down: 0.25, up: 0.6, threshold: -40.0, pause: 0.8 }
    }
}

/// The settings: name, unit, lowest and highest.
pub const BOUNDS: [(&str, &str, f64, f64); 5] = [
    ("How far the music goes down", "dB", 1.0, 60.0),
    ("The fade down", "s", 0.0, 5.0),
    ("The fade up", "s", 0.0, 10.0),
    ("The speech threshold", "dBFS", -60.0, 0.0),
    ("The longest pause bridged", "s", 0.0, 10.0),
];

impl Ducking {
    pub fn check(&self) -> Result<(), String> {
        let values = [self.amount, self.down, self.up, self.threshold, self.pause];
        match BOUNDS.iter().zip(values).find(|((_, _, low, high), v)| !(low..=high).contains(&v)) {
            Some(((name, unit, low, high), _)) => Err(format!("{name} is {low} to {high} {unit}.")),
            None => Ok(()),
        }
    }
}

const RATE: u32 = crate::DEFAULT_RATE;
/// 10 ms at 48 kHz, and the windows' and the shortest speech's length in those.
const HOP: usize = 480;
const WINDOW: usize = 3;
const SHORTEST: usize = 6;

/// Where there is speech on sound track `track` (1 for A1), in seconds, before any pause is
/// bridged. `progress` is told how much is done, from 0 to 1.
pub fn speech(
    p: &Project,
    track: u16,
    threshold: f64,
    provider: Arc<dyn SourceProvider>,
    cancel: &AtomicBool,
    progress: &dyn Fn(f64),
) -> Result<Vec<(f64, f64)>, Error> {
    let key = -i32::from(track);
    let mut p = p.clone();
    p.master_fx = None;
    p.extra.shift_remove("renderOptions");
    // (Another track's solo would silence it as well.)
    for mix in p.track_mix.iter_mut().flat_map(|m| m.values_mut()) {
        (mix.mute, mix.solo) = (None, None);
    }
    let plan = Arc::new(Plan::new(&p, &PlanOptions { tracks: Some(BTreeSet::from([key])) })?);
    let Some(end) = plan.events.iter().map(|e| e.end_sample(RATE)).max() else { return Ok(Vec::new()) };
    let opts = MixerOptions { rate: RATE, master: Master::Off, strict: true, ..Default::default() };
    let mut mixer = Mixer::new(plan, provider, opts);
    let hops = (end as usize).div_ceil(HOP);
    let mut power = Vec::with_capacity(hops);
    let mut buf = vec![vec![0f32; HOP * 10]; 2];
    while power.len() < hops {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Invalid(CANCELLED.into()));
        }
        let n = 10.min(hops - power.len());
        mixer.render((power.len() * HOP) as i64, &mut buf, n * HOP)?;
        for h in 0..n {
            let sum = |c: &Vec<f32>| c[h * HOP..(h + 1) * HOP].iter().map(|x| f64::from(*x).powi(2)).sum::<f64>();
            power.push((sum(&buf[0]) + sum(&buf[1])) / (2 * HOP) as f64);
        }
        progress(power.len() as f64 / hops as f64);
    }
    Ok(spans(&power, 10f64.powf(threshold / 10.0)))
}

/// The spans over `threshold` (mean square) of a level every [`HOP`] samples.
fn spans(power: &[f64], threshold: f64) -> Vec<(f64, f64)> {
    let loud = |i: usize| {
        let w = &power[i.saturating_sub(WINDOW / 2)..(i + WINDOW / 2 + 1).min(power.len())];
        // (NaN from a broken file is not speech.)
        w.iter().sum::<f64>() / w.len() as f64 > threshold
    };
    let mut out = Vec::new();
    let mut from = None;
    for i in 0..=power.len() {
        match (i < power.len() && loud(i), from) {
            (true, None) => from = Some(i),
            (false, Some(a)) => {
                if i - a >= SHORTEST {
                    out.push((a, i));
                }
                from = None;
            }
            _ => {}
        }
    }
    let seconds = |i: usize| (i * HOP) as f64 / f64::from(RATE);
    out.into_iter().map(|(a, b)| (seconds(a), seconds(b))).collect()
}

/// The music track's volume points with the ducking made (`speech` empty: taken away), the
/// person's own as they were.
#[derive(Debug, Clone, PartialEq)]
pub struct Ducked {
    pub points: Vec<AutomationPoint>,
    /// How many times the music goes down.
    pub times: usize,
    /// The person's own points that lie where it is down: the music is as loud there as they say.
    pub own: usize,
}

/// Makes the points of a music track that has `points` and else `fader` (percent).
pub fn duck(
    points: &[AutomationPoint],
    fader: f64,
    speech: &[(f64, f64)],
    how: &Ducking,
    rate: FrameRate,
) -> Result<Ducked, String> {
    how.check()?;
    let own: Vec<AutomationPoint> = points.iter().filter(|p| p.duck != Some(true)).cloned().collect();
    let keys = automation(Some(&own), "track volume", 0.0, 200.0).map_err(|e| e.to_string())?;
    let base = |frame: i64| curves::curve_value(&keys, rate.frames(frame).as_secs_f64(), fader).clamp(0.0, 200.0);
    // On frames, as every point set by hand: down by the first word, up after the last.
    let fps = rate.as_f64();
    let frames = |s: f64| ((s * fps).round() as i64).max(1);
    let (down, up) = (frames(how.down), frames(how.up));
    let gap = ((how.pause * fps).round() as i64).max(down + up);
    let mut spans: Vec<(i64, i64)> = Vec::new();
    for (a, b) in speech {
        let (a, b) = ((a * fps + 1e-6).floor() as i64, (b * fps - 1e-6).ceil() as i64);
        match spans.last_mut() {
            Some(last) if a - last.1 <= gap => last.1 = last.1.max(b),
            _ => spans.push((a, b.max(a + 1))),
        }
    }
    let low = 10f64.powf(-how.amount / 20.0);
    let taken: BTreeSet<Time> = own.iter().map(|p| p.time).collect();
    let mut out = own.clone();
    let mut put = |frame: i64, value: f64| {
        let time = rate.frames(frame);
        if !taken.contains(&time) {
            let value = (value * 100.0).round() / 100.0;
            out.push(AutomationPoint { time, value, ease: None, duck: Some(true), extra: Default::default() });
        }
    };
    let mut under = 0;
    for &(a, b) in &spans {
        // (Speech from the very start: down already, or on its way.)
        if a >= down {
            put(a - down, base(a - down));
        } else if a > 0 {
            let part = a as f64 / down as f64;
            put(0, base(0) * (low + (1.0 - low) * part));
        }
        put(a, base(a) * low);
        put(b, base(b) * low);
        put(b + up, base(b + up));
        under += taken.range(rate.frames((a - down).max(0))..=rate.frames(b + up)).count();
    }
    if out.len() > MAX_TRACK_KEYFRAMES {
        return Err(format!(
            "Going down for {} stretches of speech takes {} points, and a track has at most {MAX_TRACK_KEYFRAMES}. \
             Bridge longer pauses.",
            spans.len(),
            out.len()
        ));
    }
    out.sort_by_key(|p| p.time);
    Ok(Ducked { points: out, times: spans.len(), own: under })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rate() -> FrameRate {
        FrameRate::new(25, 1).unwrap()
    }

    fn at(p: &[AutomationPoint]) -> Vec<(f64, f64, bool)> {
        p.iter().map(|p| (p.time.as_secs_f64(), p.value, p.duck == Some(true))).collect()
    }

    #[test]
    fn the_music_is_down_from_the_first_word_to_the_last() {
        let how = Ducking { amount: 20.0, down: 0.2, up: 0.4, pause: 1.0, ..Default::default() };
        let d = duck(&[], 80.0, &[(2.0, 3.0), (3.9, 5.0), (7.0, 8.0)], &how, rate()).unwrap();
        // The pause of 0.9 s is bridged, the one of 2 s is not.
        let want = [(1.8, 80.0), (2.0, 8.0), (5.0, 8.0), (5.4, 80.0), (6.8, 80.0), (7.0, 8.0), (8.0, 8.0), (8.4, 80.0)];
        assert_eq!(at(&d.points), want.map(|(t, v)| (t, v, true)));
        assert_eq!((d.times, d.own), (2, 0));
        // Speech from the start: down already; close to it: on its way.
        let d = duck(&[], 100.0, &[(0.0, 1.0)], &how, rate()).unwrap();
        assert_eq!(at(&d.points)[0], (0.0, 10.0, true));
        let d = duck(&[], 100.0, &[(0.12, 1.0)], &how, rate()).unwrap();
        assert_eq!(at(&d.points)[..2], [(0.0, 64.0, true), (0.12, 10.0, true)]);
    }

    #[test]
    fn made_again_it_replaces_its_own_points_and_no_others() {
        let mine = |t: f64, value: f64| AutomationPoint {
            time: Time::from_secs_f64(t).unwrap(),
            value,
            ease: None,
            duck: None,
            extra: Default::default(),
        };
        // A rise from 50 to 100 % over ten seconds, set by hand.
        let own = [mine(0.0, 50.0), mine(10.0, 100.0)];
        let how = Ducking { amount: 20.0, down: 1.0, up: 1.0, ..Default::default() };
        let first = duck(&own, 70.0, &[(4.0, 6.0)], &how, rate()).unwrap();
        let want = [
            (0.0, 50.0, false),
            (3.0, 65.0, true),
            (4.0, 7.0, true),
            (6.0, 8.0, true),
            (7.0, 85.0, true),
            (10.0, 100.0, false),
        ];
        assert_eq!(at(&first.points), want);
        // The same again is the same; elsewhere, nothing of the first is left; none, as it was.
        assert_eq!(duck(&first.points, 70.0, &[(4.0, 6.0)], &how, rate()).unwrap(), first);
        let moved = duck(&first.points, 70.0, &[(8.0, 8.5)], &how, rate()).unwrap();
        assert_eq!(moved.points, duck(&own, 70.0, &[(8.0, 8.5)], &how, rate()).unwrap().points);
        assert_eq!(duck(&first.points, 70.0, &[], &how, rate()).unwrap().points, own);
        // A point of the person's in the speech stays as it is, and is counted.
        let own = [mine(5.0, 90.0)];
        let d = duck(&own, 70.0, &[(4.0, 6.0)], &how, rate()).unwrap();
        assert_eq!((d.own, d.points.iter().filter(|p| p.duck.is_none()).count()), (1, 1));
    }

    #[test]
    fn a_click_is_no_speech_and_the_limits_are_said() {
        let mut power = vec![1e-9; 200];
        power[20] = 1.0;
        power[100..150].fill(0.1);
        power[170] = f64::NAN;
        let s = spans(&power, 1e-4);
        assert_eq!(s.len(), 1);
        assert!((s[0].0 - 1.0).abs() < 0.021 && (s[0].1 - 1.5).abs() < 0.021, "{s:?}");
        assert!(spans(&[], 1e-4).is_empty());
        let e = duck(&[], 100.0, &[], &Ducking { amount: 0.0, ..Default::default() }, rate()).unwrap_err();
        assert_eq!(e, "How far the music goes down is 1 to 60 dB.");
        let many: Vec<_> = (0..600).map(|i| (i as f64 * 5.0, i as f64 * 5.0 + 1.0)).collect();
        let e = duck(&[], 100.0, &many, &Ducking::default(), rate()).unwrap_err();
        assert!(e.contains("Bridge longer pauses"), "{e}");
    }
}
