//! Bringing clips to a level: how loud one clip is by itself, and the volume and boost that bring
//! it to a loudness (LUFS) or a peak (dBFS).
//!
//! A clip is measured as the mix plays it over its own length, with its speed, channels, fades,
//! pan and effects, and without everything that is not its own: the other clips, its track's
//! fader, pan, automation, effects, mute and solo, and the master. So clips brought to one level
//! have it before the mixer, wherever they lie.
//!
//! A clip's volume is a plain gain and is changed first; what is over 200 % goes to its boost. The
//! boost comes before the effects and the limiter after the volume, so with one of the effects
//! that answer to level (gate, de-noise, de-esser, compressor, limiter) a decibel more is not a
//! decibel louder: such a clip is measured again at each step until it is there.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

pub use splice_model::edit::levels::Level;
use splice_model::edit::levels::MAX_BOOST;
use splice_model::schema::Clip;
use splice_model::{ClipId, Project};

use crate::Error;
use crate::loudness::{Measurement, Meter, MonoWeighting, TARGET_RANGE};
use crate::mixer::{Mixer, MixerOptions};
use crate::plan::{Plan, PlanOptions};
use crate::source::SourceProvider;

/// What a clip is brought to.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Target {
    /// Integrated loudness, LUFS (EBU R128 / BS.1770).
    Loudness(f64),
    /// The highest sample, dBFS.
    Peak(f64),
}

/// The peaks a clip can be brought to, dBFS.
pub const PEAK_RANGE: (f64, f64) = (-40.0, 0.0);
/// As near as a level is brought, and past which it is said that it was not reached.
const NEAR: f64 = 0.05;
/// Steps for a clip whose effects answer to level.
const STEPS: usize = 12;
/// What a decibel more must give at least: less, and the effects (a limiter at its ceiling) take
/// the level away again and only squash the sound. It is not driven into them past that.
const WORTH: f64 = 0.25;
const RATE: u32 = crate::DEFAULT_RATE;
const BLOCK: usize = 4096;

impl Target {
    pub fn check(self) -> Result<(), String> {
        let (v, (low, high), name, unit) = match self {
            Target::Loudness(v) => (v, TARGET_RANGE, "The loudness", "LUFS"),
            Target::Peak(v) => (v, PEAK_RANGE, "The peak", "dBFS"),
        };
        if (low..=high).contains(&v) { Ok(()) } else { Err(format!("{name} to reach is {low} to {high} {unit}.")) }
    }

    fn of(self, m: &Measurement) -> f64 {
        match self {
            Target::Loudness(_) => m.integrated,
            Target::Peak(_) => m.sample_peak,
        }
    }

    fn value(self) -> f64 {
        match self {
            Target::Loudness(v) | Target::Peak(v) => v,
        }
    }

    /// `v` as this target's level in words.
    pub fn text(self, v: f64) -> String {
        match self {
            Target::Loudness(_) => format!("{v:.1} LUFS"),
            Target::Peak(_) => format!("{v:.1} dBFS"),
        }
    }
}

/// What became of one clip.
#[derive(Debug, Clone, PartialEq)]
pub struct Levelled {
    pub clip: ClipId,
    /// The level it had and has with `set`, in the target's unit; not finite: silence.
    pub before: f64,
    pub after: f64,
    /// Its volume and boost to reach the target, or as near as they go.
    pub set: Option<Level>,
    /// Why it is not there.
    pub note: Option<String>,
}

/// `p` with clip `id` alone to be heard, by itself (see the module's text).
fn alone(p: &Project, id: &str) -> Project {
    let mut next = p.clone();
    next.track_mix = None;
    next.master_fx = None;
    next.extra.shift_remove("renderOptions");
    for i in 0..next.clips.len() {
        // (Switched off, not taken away: a crossfade with the next clip and a transition of the
        // linked picture are the clip's own sound.)
        let other = next.clips.get(i).is_some_and(|c| *c.id != *id && c.is_enabled());
        if other {
            next.clips.make_mut(i).enabled = Some(false);
        }
    }
    next
}

/// The clip's own sound measured; `Ok(None)`: it makes none. `at` is told the seconds done.
fn measured(
    p: &Project,
    provider: &Arc<dyn SourceProvider>,
    cancel: &AtomicBool,
    at: &dyn Fn(f64),
) -> Result<Option<Measurement>, Error> {
    let plan = Arc::new(Plan::new(p, &PlanOptions::default())?);
    let Some(start) = plan.events.iter().map(|e| e.first_sample(RATE)).min() else { return Ok(None) };
    let end = plan.events.iter().map(|e| e.end_sample(RATE)).max().unwrap_or(start);
    let start = start.max(0);
    let opts = MixerOptions { rate: RATE, strict: true, ..Default::default() };
    let mut mixer = Mixer::new(plan, provider.clone(), opts);
    let mut meter = Meter::with_layout(2, RATE, None, MonoWeighting::Mono)?;
    let (mut n, mut buf) = (start, vec![vec![0f32; BLOCK]; 2]);
    while n < end {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Invalid(CANCELLED.into()));
        }
        let len = (end - n).min(BLOCK as i64) as usize;
        mixer.render(n, &mut buf, len)?;
        meter.add(&[&buf[0][..len], &buf[1][..len]], len)?;
        n += len as i64;
        at((n - start) as f64 / f64::from(RATE));
    }
    Ok(Some(meter.measurement()))
}

/// What a cancelled measurement fails with.
pub const CANCELLED: &str = "cancelled";

/// Whether the clip's effects answer to how loud it is.
fn answers(c: &Clip) -> bool {
    let on = |d: &Option<splice_model::schema::Dynamics>| d.as_ref().is_some_and(|d| d.enabled != Some(false));
    c.audio_fx.as_ref().is_some_and(|f| [&f.gate, &f.denoise, &f.deess, &f.comp, &f.limiter].into_iter().any(on))
}

/// The volume and boost that bring one clip to `target` (its project's other settings untouched).
pub fn level_clip(
    p: &Project,
    id: &ClipId,
    target: Target,
    provider: &Arc<dyn SourceProvider>,
    cancel: &AtomicBool,
    at: &dyn Fn(f64),
) -> Result<Levelled, Error> {
    let none = |note: &str| {
        let silent = f64::NEG_INFINITY;
        Ok(Levelled { clip: id.clone(), before: silent, after: silent, set: None, note: Some(note.into()) })
    };
    let Some(clip) = p.clips.iter().find(|c| c.id == *id) else { return none("is no longer there") };
    if !clip.is_enabled() {
        return none("is disabled");
    }
    let mut p = alone(p, id);
    let i = p.clips.position(id).unwrap_or(0);
    let clip = clip.clone();
    let Some(m) = measured(&p, provider, cancel, at)? else { return none("makes no sound") };
    let before = target.of(&m);
    if !before.is_finite() {
        let short = matches!(target, Target::Loudness(_)) && m.sample_peak > -70.0;
        return none(if short { "is too short or too quiet to have a loudness" } else { "is silent" });
    }
    let was = Level::of(&clip);
    let near = |v: f64| (v - target.value()).abs() <= NEAR;
    let mut best = (before, was);
    let (mut db, mut last) = (0.0, before);
    let mut slope = 1.0;
    // Decibels that were not worth it.
    let mut most = f64::INFINITY;
    for _ in 0..STEPS {
        if near(best.0) || most - db < 0.25 {
            break;
        }
        let ask = db + (target.value() - last) / slope;
        let to = was.louder(if ask < most { ask } else { (db + most) / 2.0 });
        // As the volume and the boost are stored; what is over them is not asked for again.
        let now = 20.0 * (to.volume / was.volume).log10() + to.boost - was.boost;
        if (now - db).abs() < 1e-3 {
            break;
        }
        let mut c = (*clip).clone();
        to.put(&mut c);
        // (A quiet clip's gating is absolute, at -70 LUFS: more of it counts once it is louder.)
        let level = if answers(&clip) || before < -50.0 {
            *p.clips.make_mut(i) = c;
            measured(&p, provider, cancel, at)?.map_or(f64::NEG_INFINITY, |m| target.of(&m))
        } else {
            before + now
        };
        if !level.is_finite() {
            break;
        }
        let gave = (level - last) / (now - db);
        if now > db && gave < WORTH {
            most = now;
            continue;
        }
        slope = gave.clamp(WORTH, 2.0);
        if (level - target.value()).abs() < (best.0 - target.value()).abs() {
            best = (level, to);
        }
        (db, last) = (now, level);
    }
    let (after, set) = best;
    let short = (after - target.value()).abs();
    let note = (short > 0.1).then(|| {
        if after > target.value() {
            format!("is {short:.1} dB over")
        } else if set.boost >= MAX_BOOST {
            format!("is {short:.1} dB short with all of its volume and boost")
        } else {
            format!("is {short:.1} dB short: its effects hold it back")
        }
    });
    Ok(Levelled { clip: id.clone(), before, after, set: (set != was).then_some(set), note })
}

/// Brings each of `clips` to `target` by itself, several at a time. `progress` is told how much is
/// done, from 0 to 1. The same order as `clips`; an error of one is its note.
pub fn level_clips(
    p: &Project,
    clips: &[ClipId],
    target: Target,
    provider: &Arc<dyn SourceProvider>,
    cancel: &AtomicBool,
    progress: &(dyn Fn(f64) + Sync),
) -> Result<Vec<Levelled>, Error> {
    target.check().map_err(Error::Invalid)?;
    let length = |id: &ClipId| p.clips.iter().find(|c| c.id == *id).map_or(0.0, |c| c.duration.as_secs_f64());
    let all = clips.iter().map(length).sum::<f64>().max(1e-3);
    let many = std::thread::available_parallelism().map_or(1, |n| n.get() / 2).clamp(1, 4).min(clips.len());
    let next = std::sync::atomic::AtomicUsize::new(0);
    let done = std::sync::Mutex::new((vec![0.0; clips.len()], 0.0));
    let out = std::sync::Mutex::new(clips.iter().map(|_| None).collect::<Vec<_>>());
    std::thread::scope(|s| {
        for _ in 0..many {
            s.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(id) = clips.get(i) else { return };
                    let long = length(id);
                    // (Never back: a clip measured again counts once.)
                    let tell = |seconds: f64| {
                        let Ok(mut d) = done.lock() else { return };
                        let now = seconds.min(long);
                        if now > d.0[i] {
                            d.1 += now - d.0[i];
                            d.0[i] = now;
                            progress((d.1 / all).min(1.0));
                        }
                    };
                    let got = level_clip(p, id, target, provider, cancel, &tell);
                    if let Ok(mut out) = out.lock() {
                        out[i] = Some(got);
                    }
                }
            });
        }
    });
    if cancel.load(Ordering::Relaxed) {
        return Err(Error::Invalid(CANCELLED.into()));
    }
    let out = out.into_inner().unwrap_or_default();
    let silent = f64::NEG_INFINITY;
    Ok(out
        .into_iter()
        .zip(clips)
        .map(|(got, id)| match got {
            Some(Ok(l)) => l,
            Some(Err(e)) => failed(id, format!("could not be measured: {e}"), silent),
            None => failed(id, "could not be measured".into(), silent),
        })
        .collect())
}

fn failed(id: &ClipId, note: String, silent: f64) -> Levelled {
    Levelled { clip: id.clone(), before: silent, after: silent, set: None, note: Some(note) }
}
