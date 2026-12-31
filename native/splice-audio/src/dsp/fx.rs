//! An effects insert (clip `audioFx`, track `trackMix[n].fx`, `masterFx`): validated settings
//! (`audio_dsp.normalize`, its bounds, defaults and messages) and the processing chain in the
//! order below. The reference's four stages keep the reference's order (de-noise, gate, EQ,
//! compressor); the native ones sit where they have least to undo:
//!
//! 1. **boost**: a quiet recording at its working level before any threshold is compared with it;
//! 2. **hum removal**: steady tones out before the de-noise and the gate measure what is left;
//! 3. **de-noise**, 4. **gate**: the noise between words, while it is still quieter than them;
//! 5. **pitch**: after the noise has gone (its jumps look for likeness in the sound), before the
//!    tone controls, so an EQ band acts at the frequency that is heard;
//! 6. **EQ**; 7. **de-esser**: after an EQ that may have brought the esses up, before the
//!    compressor, which would bring them up again;
//! 8. **compressor**;
//! 9. **echo**, 10. **reverb**: on the finished sound, and repeats ring in the room;
//! 11. **limiter**: last, so its ceiling holds whatever the others made.
//!
//! A clip's level, fades and pan come between 8 and 9 when it has any of 9 to 11
//! ([`FxSettings::split`]): the tail of a sound that faded out is as quiet as it was, and rings on
//! past the clip's end; the ceiling holds what leaves the clip. The master bus has EQ, compressor
//! and limiter.

use serde_json::Value;
use splice_model::schema::{AudioFx, Dynamics, Equalizer};

use super::biquad::{self, BandKind, Coefficients};
use super::deess::{DeessSettings, Deesser};
use super::delay::{Echo, EchoSettings};
use super::denoise::{Denoise, DenoiseSettings};
use super::dynamics::{Compressor, CompressorSettings, Gate, GateSettings};
use super::limiter::{self, Limiter, LimiterSettings};
use super::pitch::{self, Pitch, PitchSettings};
use super::reverb::{Reverb, ReverbSettings};
use crate::Error;

/// At most this many EQ bands.
pub const MAX_EQ_BANDS: usize = 8;

/// The most a clip or track can be boosted, dB (the compressor's largest make-up gain).
pub use splice_model::validate::features::MAX_BOOST_DB;
/// An EQ band's limits: frequency (Hz), Q, gain (dB).
pub const EQ_FREQ: (f64, f64) = (20.0, 20000.0);
pub const EQ_Q: (f64, f64) = (0.1, 18.0);
pub const EQ_GAIN: (f64, f64) = (-24.0, 24.0);
/// The reference's default Q: the literal 0.7071, not √½.
#[allow(clippy::approx_constant)]
pub const EQ_DEFAULT_Q: f64 = 0.7071;

/// One setting of a stage: its key in the project, what it is called, its unit, and the
/// reference's bounds and default (`audio-dsp.js` `BOUNDS`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Param {
    pub key: &'static str,
    pub name: &'static str,
    pub unit: &'static str,
    pub min: f64,
    pub max: f64,
    pub default: f64,
}

/// A stage's settings.
#[derive(Debug)]
pub struct Stage {
    pub name: &'static str,
    pub params: &'static [Param],
}

const fn param(
    key: &'static str,
    name: &'static str,
    unit: &'static str,
    (min, max, default): (f64, f64, f64),
) -> Param {
    Param { key, name, unit, min, max, default }
}

pub static COMPRESSOR: Stage = Stage {
    name: "compressor",
    params: &[
        param("threshold", "threshold", "dBFS", (-60.0, 0.0, -18.0)),
        param("ratio", "ratio", ":1", (1.0, 20.0, 3.0)),
        param("attack", "attack", "ms", (0.01, 2000.0, 10.0)),
        param("release", "release", "ms", (0.01, 9000.0, 120.0)),
        // 20·log10(8), the reference's bound.
        param("knee", "knee", "dB", (0.0, 18.06179973983887, 6.0)),
        param("makeup", "make-up gain", "dB", (0.0, 36.0, 0.0)),
    ],
};
pub static GATE: Stage = Stage {
    name: "gate",
    params: &[
        param("threshold", "threshold", "dBFS", (-80.0, 0.0, -50.0)),
        param("range", "range", "dB", (-90.0, 0.0, -24.0)),
        param("ratio", "ratio", ":1", (1.0, 9000.0, 4.0)),
        param("attack", "attack", "ms", (0.01, 9000.0, 2.0)),
        param("release", "release", "ms", (0.01, 9000.0, 120.0)),
    ],
};
pub static DENOISE: Stage = Stage {
    name: "de-noise",
    params: &[
        param("amount", "amount", "dB", (1.0, 40.0, 12.0)),
        param("floor", "noise floor", "dBFS", (-80.0, -20.0, -50.0)),
    ],
};

pub static HUM: Stage = Stage {
    name: "hum removal",
    params: &[
        param("frequency", "frequency", "Hz", (50.0, 60.0, 50.0)),
        param("strength", "strength", "dB", (0.0, 60.0, 30.0)),
        param("harmonics", "number of harmonics", "", (1.0, 20.0, 8.0)),
    ],
};
pub static PITCH: Stage =
    Stage { name: "pitch", params: &[param("semitones", "shift", "semitones", (-12.0, 12.0, 0.0))] };
pub static DEESS: Stage = Stage {
    name: "de-esser",
    params: &[
        param("frequency", "frequency", "Hz", (2000.0, 12000.0, 6000.0)),
        param("threshold", "threshold", "dBFS", (-60.0, 0.0, -30.0)),
        param("amount", "amount", "dB", (0.0, 24.0, 6.0)),
    ],
};
pub static ECHO: Stage = Stage {
    name: "echo",
    params: &[
        param("time", "time", "ms", (20.0, 2000.0, 350.0)),
        param("feedback", "feedback", "%", (0.0, 90.0, 35.0)),
        param("amount", "amount", "%", (0.0, 100.0, 30.0)),
    ],
};
pub static REVERB: Stage = Stage {
    name: "reverb",
    params: &[
        param("amount", "amount", "%", (0.0, 100.0, 20.0)),
        param("size", "size", "%", (0.0, 100.0, 40.0)),
        param("damping", "damping", "%", (0.0, 100.0, 50.0)),
        param("predelay", "pre-delay", "ms", (0.0, 200.0, 15.0)),
    ],
};
pub static LIMITER: Stage = Stage {
    name: "limiter",
    params: &[
        param("ceiling", "ceiling", "dBTP", (-24.0, 0.0, -1.0)),
        param("release", "release", "ms", (1.0, 2000.0, 100.0)),
    ],
};

/// Hum removal settings in user units.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HumSettings {
    /// 50 or 60 Hz.
    pub frequency: f64,
    /// How far down each harmonic is taken, dB, 0 to 60.
    pub strength: f64,
    /// Harmonics taken down, the first one the hum itself, 1 to 20.
    pub harmonics: f64,
}

impl HumSettings {
    /// A bell at each harmonic, `strength` dB down at its centre. Its poles are 5 + n Hz apart from
    /// it (3 dB down that far across), so a voice between two harmonics is left alone and mains
    /// that wander by a tenth of a hertz are still caught.
    fn sections(&self, rate: f64) -> Vec<Coefficients> {
        (1..=self.harmonics as i64)
            .map(|n| (n as f64, n as f64 * self.frequency))
            .filter(|(_, f)| *f < biquad::NYQUIST_GUARD * rate && self.strength > 0.0)
            .map(|(n, f)| {
                let amp = 10f64.powf(-self.strength / 40.0);
                biquad::coefficients(BandKind::Peak, f, -self.strength, f / ((5.0 + n) * amp), rate)
            })
            .collect()
    }
}

impl Stage {
    /// The setting `key` of `d`: its default when absent, refused outside its bounds.
    fn read(&self, d: &Dynamics, key: &str) -> Result<f64, Error> {
        let p = self.params.iter().find(|p| p.key == key).expect("a setting of this stage");
        let unit = if p.unit == ":1" || p.unit.is_empty() { String::new() } else { format!(" ({})", p.unit) };
        number(d, key, p.default, &format!("{} {}{unit}", self.name, p.name), p.min, p.max)
    }
}

/// Reads a setting of a native stage.
type Read = Box<dyn Fn(&Dynamics, &str) -> Result<f64, Error>>;

impl Stage {
    /// A native stage's settings and how to read them, when it is there and on. `needed` is the
    /// setting that says how much it does: it has no default.
    fn on<'a>(&'static self, d: &'a Option<Dynamics>, needed: &str) -> Result<Option<(&'a Dynamics, Read)>, Error> {
        let Some(d) = d else { return Ok(None) };
        if let Some(k) = d.settings.keys().find(|k| !self.params.iter().any(|p| p.key == **k)) {
            return Err(Error::Invalid(format!("Invalid {} setting: {k}", self.name)));
        }
        if !d.settings.contains_key(needed) {
            let p = self.params.iter().find(|p| p.key == needed).expect("a setting of this stage");
            return Err(bound_error(&format!("{} {} ({})", self.name, p.name, p.unit), p.min, p.max));
        }
        if !enabled(d, self.name)? {
            return Ok(None);
        }
        Ok(Some((d, Box::new(move |d, key| self.read(d, key)))))
    }
}

/// Whether every effect of `fx` is one the master bus has.
fn master_can(fx: &AudioFx) -> bool {
    [&fx.gate, &fx.denoise, &fx.hum, &fx.pitch, &fx.deess, &fx.echo, &fx.reverb].iter().all(|s| s.is_none())
}

/// One enabled EQ band.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Band {
    pub kind: BandKind,
    pub freq: f64,
    pub gain: f64,
    pub q: f64,
}

/// Validated settings; `None`/empty for stages that are off.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FxSettings {
    /// Gain before everything else, dB (0: none).
    pub boost: f64,
    pub denoise: Option<DenoiseSettings>,
    pub gate: Option<GateSettings>,
    pub eq: Vec<Band>,
    pub comp: Option<CompressorSettings>,
    pub hum: Option<HumSettings>,
    pub pitch: Option<PitchSettings>,
    pub deess: Option<DeessSettings>,
    pub echo: Option<EchoSettings>,
    pub reverb: Option<ReverbSettings>,
    pub limiter: Option<LimiterSettings>,
}

impl FxSettings {
    /// True when no stage does anything.
    pub fn is_empty(&self) -> bool {
        *self == FxSettings::default()
    }

    /// The stages before a clip's level, and those after it (echo, reverb, limiter), `None` when
    /// there are none of those.
    pub fn split(&self) -> (FxSettings, Option<FxSettings>) {
        let after = FxSettings { echo: self.echo, reverb: self.reverb, limiter: self.limiter, ..FxSettings::default() };
        let before = FxSettings { echo: None, reverb: None, limiter: None, ..self.clone() };
        (before, (!after.is_empty()).then_some(after))
    }

    /// Samples the chain delays the sound by: the mixer reads that much ahead. It depends on which
    /// stages are there, not on what they are set to.
    pub fn latency(&self, rate: u32) -> usize {
        let r = rate as f64;
        self.pitch.map_or(0, |_| pitch::latency(r)) + self.limiter.map_or(0, |_| limiter::latency(r))
    }

    /// How long the chain is heard after its input ends, seconds.
    pub fn tail(&self) -> f64 {
        self.echo.map_or(0.0, |e| e.tail()) + self.reverb.map_or(0.0, |r| r.tail())
    }

    /// Validates `fx`. `master` refuses gate and de-noise, which the master bus does not have.
    pub fn from_model(fx: Option<&AudioFx>, master: bool) -> Result<FxSettings, Error> {
        let Some(fx) = fx else { return Ok(FxSettings::default()) };
        let label = if master { "master effects" } else { "audio effects" };
        if !fx.extra.is_empty() || (master && !master_can(fx)) {
            let kinds = if master {
                "eq, comp, limiter"
            } else {
                "eq, comp, gate, denoise, boost, hum, pitch, deess, echo, reverb, limiter"
            };
            return Err(Error::Invalid(format!("Invalid {label}: use {kinds}")));
        }
        let mut out = FxSettings::default();
        if let Some(b) = fx.boost {
            if master {
                return Err(Error::Invalid(format!("Invalid {label}: use eq, comp, limiter")));
            }
            out.boost = check(b, "boost (dB)", 0.0, MAX_BOOST_DB)?;
        }
        if let Some(d) = &fx.denoise
            && enabled(d, "de-noise")?
        {
            let v = |key| DENOISE.read(d, key);
            out.denoise = Some(DenoiseSettings { amount: v("amount")?, floor: v("floor")? });
        }
        if let Some(g) = &fx.gate
            && enabled(g, "gate")?
        {
            let v = |key| GATE.read(g, key);
            out.gate = Some(GateSettings {
                threshold: v("threshold")?,
                ratio: v("ratio")?,
                attack: v("attack")?,
                release: v("release")?,
                range: v("range")?,
            });
        }
        if let Some(eq) = &fx.eq {
            out.eq = eq_bands(eq)?;
        }
        if let Some(c) = &fx.comp
            && enabled(c, "compressor")?
        {
            let v = |key| COMPRESSOR.read(c, key);
            out.comp = Some(CompressorSettings {
                threshold: v("threshold")?,
                ratio: v("ratio")?,
                attack: v("attack")?,
                release: v("release")?,
                knee: v("knee")?,
                makeup: v("makeup")?,
            });
        }
        if let Some((h, v)) = HUM.on(&fx.hum, "strength")? {
            let s = HumSettings {
                frequency: v(h, "frequency")?,
                strength: v(h, "strength")?,
                harmonics: v(h, "harmonics")?,
            };
            if (s.frequency != 50.0 && s.frequency != 60.0) || s.harmonics.fract() != 0.0 {
                return Err(Error::Invalid(
                    "Invalid hum removal: use 50 or 60 Hz and a whole number of harmonics".into(),
                ));
            }
            out.hum = Some(s);
        }
        if let Some((p, v)) = PITCH.on(&fx.pitch, "semitones")? {
            out.pitch = Some(PitchSettings { semitones: v(p, "semitones")? });
        }
        if let Some((d, v)) = DEESS.on(&fx.deess, "amount")? {
            out.deess = Some(DeessSettings {
                frequency: v(d, "frequency")?,
                threshold: v(d, "threshold")?,
                amount: v(d, "amount")?,
            });
        }
        if let Some((e, v)) = ECHO.on(&fx.echo, "amount")? {
            out.echo = Some(EchoSettings { time: v(e, "time")?, feedback: v(e, "feedback")?, amount: v(e, "amount")? });
        }
        if let Some((r, v)) = REVERB.on(&fx.reverb, "amount")? {
            out.reverb = Some(ReverbSettings {
                amount: v(r, "amount")?,
                size: v(r, "size")?,
                damping: v(r, "damping")?,
                predelay: v(r, "predelay")?,
            });
        }
        if let Some((l, v)) = LIMITER.on(&fx.limiter, "ceiling")? {
            out.limiter = Some(LimiterSettings { ceiling: v(l, "ceiling")?, release: v(l, "release")? });
        }
        Ok(out)
    }

    /// The EQ's cookbook sections at `rate`.
    pub fn eq_sections(&self, rate: f64) -> Vec<Coefficients> {
        self.eq.iter().map(|b| biquad::coefficients(b.kind, b.freq, b.gain, b.q, rate)).collect()
    }

    /// Plain words for a report (`audio_dsp.describe`).
    pub fn describe(&self) -> String {
        let mut parts = Vec::new();
        if self.boost != 0.0 {
            parts.push(format!("boost {} dB", fmt_g(self.boost)));
        }
        if let Some(d) = &self.denoise {
            parts.push(format!("de-noise {} dB", fmt_g(d.amount)));
        }
        if let Some(g) = &self.gate {
            parts.push(format!("gate {} dBFS", fmt_g(g.threshold)));
        }
        if !self.eq.is_empty() {
            parts.push(format!("EQ ({} band{})", self.eq.len(), if self.eq.len() == 1 { "" } else { "s" }));
        }
        if let Some(c) = &self.comp {
            parts.push(format!("compressor {} dBFS {}:1", fmt_g(c.threshold), fmt_g(c.ratio)));
        }
        if let Some(h) = &self.hum {
            parts.push(format!("hum removal {} Hz {} dB", fmt_g(h.frequency), fmt_g(h.strength)));
        }
        if let Some(p) = &self.pitch {
            parts.push(format!("pitch {} semitones", fmt_g(p.semitones)));
        }
        if let Some(d) = &self.deess {
            parts.push(format!("de-esser {} dB", fmt_g(d.amount)));
        }
        if let Some(e) = &self.echo {
            parts.push(format!("echo {} ms {} %", fmt_g(e.time), fmt_g(e.amount)));
        }
        if let Some(r) = &self.reverb {
            parts.push(format!("reverb {} %", fmt_g(r.amount)));
        }
        if let Some(l) = &self.limiter {
            parts.push(format!("limiter {} dBTP", fmt_g(l.ceiling)));
        }
        parts.join(", ")
    }
}

fn fmt_g(v: f64) -> String {
    if v.fract() == 0.0 { format!("{}", v as i64) } else { format!("{v}") }
}

fn enabled(d: &Dynamics, label: &str) -> Result<bool, Error> {
    Ok(d.enabled.unwrap_or(true)).and_then(|e| {
        if d.settings.get("enabled").is_some_and(|v| !v.is_boolean()) {
            Err(Error::Invalid(format!("Invalid {label} setting: enabled must be true or false")))
        } else {
            Ok(e)
        }
    })
}

fn bound_error(label: &str, low: f64, high: f64) -> Error {
    Error::Invalid(format!("Invalid {label}: use a number from {} to {}", fmt_num(low), fmt_num(high)))
}

/// Python's `%g`, enough for the bounds used here.
fn fmt_num(v: f64) -> String {
    let s = format!("{v:.6}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    s.to_string()
}

fn check(value: f64, label: &str, low: f64, high: f64) -> Result<f64, Error> {
    if value.is_finite() && low <= value && value <= high { Ok(value) } else { Err(bound_error(label, low, high)) }
}

fn number(d: &Dynamics, key: &str, default: f64, label: &str, low: f64, high: f64) -> Result<f64, Error> {
    match d.settings.get(key) {
        None => Ok(default),
        Some(Value::Number(n)) => check(n.as_f64().unwrap_or(f64::NAN), label, low, high),
        Some(_) => Err(bound_error(label, low, high)),
    }
}

fn eq_bands(eq: &Equalizer) -> Result<Vec<Band>, Error> {
    if eq.enabled == Some(false) {
        return Ok(Vec::new());
    }
    if eq.bands.len() > MAX_EQ_BANDS {
        return Err(Error::Invalid(format!("Invalid EQ: use at most {MAX_EQ_BANDS} bands")));
    }
    let mut out = Vec::new();
    for band in &eq.bands {
        let Some(kind) = BandKind::parse(&band.kind) else {
            return Err(Error::Invalid(
                "Invalid EQ band: type must be highpass, lowpass, lowshelf, highshelf, peak".into(),
            ));
        };
        if band.enabled == Some(false) {
            continue;
        }
        let freq = check(band.freq, "EQ frequency (Hz)", EQ_FREQ.0, EQ_FREQ.1)?;
        let q = check(band.q.unwrap_or(EQ_DEFAULT_Q), "EQ Q", EQ_Q.0, EQ_Q.1)?;
        let mut gain = check(band.gain.unwrap_or(0.0), "EQ gain (dB)", EQ_GAIN.0, EQ_GAIN.1)?;
        if matches!(kind, BandKind::HighPass | BandKind::LowPass) {
            gain = 0.0;
        } else if gain.abs() < 1e-9 {
            continue; // a 0 dB bell or shelf is the identity
        }
        out.push(Band { kind, freq, gain, q });
    }
    Ok(out)
}

/// Gain reduction since the last read, dB (≤ 0), per dynamics stage.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Reduction {
    pub gate_db: f64,
    pub comp_db: f64,
}

/// Samples a change of settings fades over (10 ms).
pub fn fade_samples(rate: u32) -> usize {
    (rate as usize / 100).max(1)
}

/// How much of the new setting is heard `at` samples into its fade of `of`.
#[inline]
pub fn fade_part(at: usize, of: usize) -> f64 {
    (at + 1).min(of) as f64 / of as f64
}

/// A stage at work on planar sound.
trait Run {
    fn run(&mut self, x: &mut [Vec<f64>], frames: usize);
}

/// The boost, as a factor.
struct Gain(f64);

/// Biquads in a row, with their state per channel per section.
struct Filters {
    sections: Vec<Coefficients>,
    states: Vec<Vec<biquad::State>>,
}

impl Filters {
    fn new(sections: Vec<Coefficients>, channels: usize) -> Filters {
        Filters { states: vec![vec![biquad::State::default(); sections.len()]; channels], sections }
    }
}

impl Run for Gain {
    fn run(&mut self, x: &mut [Vec<f64>], frames: usize) {
        x.iter_mut().flat_map(|x| x[..frames].iter_mut()).for_each(|x| *x *= self.0);
    }
}

impl Run for Filters {
    fn run(&mut self, x: &mut [Vec<f64>], frames: usize) {
        for (x, states) in x.iter_mut().zip(&mut self.states) {
            for (coef, st) in self.sections.iter().zip(states) {
                for x in x[..frames].iter_mut() {
                    *x = st.tick(coef, *x);
                }
            }
        }
    }
}

impl Run for Denoise {
    fn run(&mut self, x: &mut [Vec<f64>], frames: usize) {
        for (c, x) in x.iter_mut().enumerate() {
            self.process(c, &mut x[..frames]);
        }
    }
}

/// A gain made for every sample from the channels' largest.
fn linked(x: &mut [Vec<f64>], frames: usize, mut gain: impl FnMut(f64) -> f64) {
    for n in 0..frames {
        let g = gain(x.iter().fold(0.0f64, |m, x| m.max(x[n].abs())));
        for x in x.iter_mut() {
            x[n] *= g;
        }
    }
}

impl Run for Gate {
    fn run(&mut self, x: &mut [Vec<f64>], frames: usize) {
        linked(x, frames, |level| self.gain(level));
    }
}

impl Run for Compressor {
    fn run(&mut self, x: &mut [Vec<f64>], frames: usize) {
        linked(x, frames, |level| self.gain(level));
    }
}

macro_rules! run_by_process {
    ($($stage:ty),*) => {$(
        impl Run for $stage {
            fn run(&mut self, x: &mut [Vec<f64>], frames: usize) {
                self.process(x, frames);
            }
        }
    )*};
}
run_by_process!(Pitch, Deesser, Echo, Reverb, Limiter);

/// A stage's place in the chain: the stage, when it is on, and what stood there before its last
/// change of settings while the sound fades from one to the other. The fade is each stage's own,
/// at its own output: a fade at the end of the chain would leave a step in the delay lines of the
/// stages after the one that changed, heard when it came out of them.
struct Slot<T> {
    now: Option<T>,
    old: Option<Option<T>>,
}

impl<T: Run> Slot<T> {
    fn new(now: Option<T>) -> Slot<T> {
        Slot { now, old: None }
    }

    /// Puts `new` in its place.
    fn change(&mut self, new: Option<T>) {
        self.old = Some(std::mem::replace(&mut self.now, new));
    }

    fn run(&mut self, x: &mut [Vec<f64>], frames: usize, (at, of): (usize, usize), spare: &mut [Vec<f64>]) {
        let Some(old) = &mut self.old else {
            if let Some(now) = &mut self.now {
                now.run(x, frames);
            }
            return;
        };
        for (s, x) in spare.iter_mut().zip(x.iter()) {
            s[..frames].copy_from_slice(&x[..frames]);
        }
        let spare = &mut spare[..x.len()];
        if let Some(old) = old {
            old.run(spare, frames);
        }
        if let Some(now) = &mut self.now {
            now.run(x, frames);
        }
        for (new, old) in x.iter_mut().zip(spare) {
            for (i, (n, o)) in new[..frames].iter_mut().zip(&old[..frames]).enumerate() {
                *n = o + (*n - o) * fade_part(at + i, of);
            }
        }
    }
}

/// A running chain for `channels` channels at `rate`.
pub struct FxChain {
    settings: FxSettings,
    rate: u32,
    boost: Slot<Gain>,
    hum: Slot<Filters>,
    denoise: Slot<Denoise>,
    gate: Slot<Gate>,
    pitch: Slot<Pitch>,
    eq: Slot<Filters>,
    deess: Slot<Deesser>,
    comp: Slot<Compressor>,
    echo: Slot<Echo>,
    reverb: Slot<Reverb>,
    limiter: Slot<Limiter>,
    /// A change of settings is fading.
    fading: bool,
    /// Per-channel `f64` scratch, `max_block` long, and as much for the old settings' sound.
    scratch: Vec<Vec<f64>>,
    spare: Vec<Vec<f64>>,
}

/// The boost of `s`, when it has one.
fn gain_of(s: &FxSettings) -> Option<Gain> {
    (s.boost != 0.0).then(|| Gain(10f64.powf(s.boost / 20.0)))
}

impl FxChain {
    pub fn new(settings: FxSettings, rate: u32, channels: usize, max_block: usize) -> FxChain {
        let r = rate as f64;
        let filters = |sections: Vec<Coefficients>| (!sections.is_empty()).then(|| Filters::new(sections, channels));
        FxChain {
            rate,
            boost: Slot::new(gain_of(&settings)),
            hum: Slot::new(settings.hum.and_then(|h| filters(h.sections(r)))),
            denoise: Slot::new(settings.denoise.as_ref().map(|s| Denoise::new(s, r, channels))),
            gate: Slot::new(settings.gate.as_ref().map(|s| Gate::new(s, r))),
            pitch: Slot::new(settings.pitch.as_ref().map(|s| Pitch::new(s, r, channels))),
            eq: Slot::new(filters(settings.eq_sections(r))),
            deess: Slot::new(settings.deess.as_ref().map(|s| Deesser::new(s, r, channels))),
            comp: Slot::new(settings.comp.as_ref().map(|s| Compressor::new(s, r))),
            echo: Slot::new(settings.echo.as_ref().map(|s| Echo::new(s, r, channels))),
            reverb: Slot::new(settings.reverb.as_ref().map(|s| Reverb::new(s, r, channels))),
            limiter: Slot::new(settings.limiter.as_ref().map(|s| Limiter::new(s, r, channels))),
            fading: false,
            scratch: vec![vec![0.0; max_block]; channels],
            spare: vec![Vec::new(); channels],
            settings,
        }
    }

    pub fn settings(&self) -> &FxSettings {
        &self.settings
    }

    /// Nothing to do, now or in a fade.
    pub fn is_empty(&self) -> bool {
        self.settings.is_empty() && !self.fading
    }

    /// Other settings, without a step in the sound: every stage goes on from what it knows of it
    /// (filter memories, detectors, what is in the delay lines), and a stage that changes fades
    /// from its old settings to its new ones over [`fade_samples`], which
    /// [`FxChain::process_fading`] is told the place in; [`FxChain::settle`] ends it.
    pub fn retune(&mut self, settings: FxSettings) {
        if settings == self.settings {
            return;
        }
        let old = std::mem::replace(&mut self.settings, settings);
        let new = &self.settings;
        let r = self.rate as f64;
        let channels = self.scratch.len();
        if new.boost != old.boost {
            self.boost.change(gain_of(new));
        }
        if new.hum != old.hum {
            let mut next = Filters::new(new.hum.map_or(Vec::new(), |h| h.sections(r)), channels);
            if let Some(was) = &self.hum.now {
                for (n, o) in next.states.iter_mut().zip(&was.states) {
                    n.iter_mut().zip(o).for_each(|(n, o)| *n = *o);
                }
            }
            self.hum.change(Some(next));
        }
        if new.denoise != old.denoise {
            let next = new.denoise.as_ref().map(|s| match &self.denoise.now {
                Some(was) => was.retuned(s, r),
                None => Denoise::new(s, r, channels),
            });
            self.denoise.change(next);
        }
        if new.gate != old.gate {
            let mut next = new.gate.as_ref().map(|s| Gate::new(s, r));
            if let (Some(n), Some(was)) = (&mut next, &self.gate.now) {
                n.keep_detector(was);
            }
            self.gate.change(next);
        }
        if new.pitch != old.pitch {
            let next = new.pitch.as_ref().map(|s| match &self.pitch.now {
                Some(was) => was.retuned(s, r),
                None => Pitch::new(s, r, channels),
            });
            self.pitch.change(next);
        }
        if new.eq != old.eq {
            let mut next = Filters::new(new.eq_sections(r), channels);
            if let Some(was) = &self.eq.now {
                // A band is the one it was by its place when as many are on; otherwise by its
                // settings (one was added, removed or switched), and one that is new joins the
                // sound as it is there.
                let same = old.eq.len() == new.eq.len();
                for (k, band) in new.eq.iter().enumerate() {
                    let from = if same { Some(k) } else { old.eq.iter().position(|b| b == band) };
                    for (n, o) in next.states.iter_mut().zip(&was.states) {
                        n[k] = match from {
                            Some(w) => o[w],
                            None if k > 0 => biquad::State::joining(&n[k - 1]),
                            None => o.first().map_or(biquad::State::default(), biquad::State::before),
                        };
                    }
                }
            }
            self.eq.change((!next.sections.is_empty()).then_some(next));
        }
        if new.deess != old.deess {
            let next = new.deess.as_ref().map(|s| match &self.deess.now {
                Some(was) => was.retuned(s, r),
                None => Deesser::new(s, r, channels),
            });
            self.deess.change(next);
        }
        if new.comp != old.comp {
            let mut next = new.comp.as_ref().map(|s| Compressor::new(s, r));
            if let (Some(n), Some(was)) = (&mut next, &self.comp.now) {
                n.keep_detector(was);
            }
            self.comp.change(next);
        }
        if new.echo != old.echo {
            let next = new.echo.as_ref().map(|s| match &self.echo.now {
                Some(was) => was.retuned(s, r),
                None => Echo::new(s, r, channels),
            });
            self.echo.change(next);
        }
        if new.reverb != old.reverb {
            let next = new.reverb.as_ref().map(|s| match &self.reverb.now {
                Some(was) => was.retuned(s, r),
                None => Reverb::new(s, r, channels),
            });
            self.reverb.change(next);
        }
        if new.limiter != old.limiter {
            let next = new.limiter.as_ref().map(|s| match &self.limiter.now {
                Some(was) => was.retuned(s, r),
                None => Limiter::new(s, r, channels),
            });
            self.limiter.change(next);
        }
        self.fading = true;
        for s in &mut self.spare {
            s.resize(self.scratch[0].len(), 0.0);
        }
    }

    /// Ends the fade: the old settings' stages go.
    pub fn settle(&mut self) {
        self.fading = false;
        self.boost.old = None;
        self.hum.old = None;
        self.denoise.old = None;
        self.gate.old = None;
        self.pitch.old = None;
        self.eq.old = None;
        self.deess.old = None;
        self.comp.old = None;
        self.echo.old = None;
        self.reverb.old = None;
        self.limiter.old = None;
    }

    /// Processes planar `channels` (each `frames` long, at most `max_block`) in place.
    pub fn process(&mut self, channels: &mut [&mut [f32]], frames: usize) {
        self.process_fading(channels, frames, usize::MAX - frames);
    }

    /// As [`FxChain::process`], the first sample being `at` samples into a change of settings.
    /// A sample that is not a number counts as silence: one would stay in every filter and delay
    /// line for good.
    pub fn process_fading(&mut self, channels: &mut [&mut [f32]], frames: usize, at: usize) {
        if self.is_empty() {
            return;
        }
        let nch = channels.len().min(self.scratch.len());
        let (x, spare) = (&mut self.scratch[..nch], &mut self.spare[..nch]);
        for (s, data) in x.iter_mut().zip(channels.iter()) {
            for (s, x) in s[..frames].iter_mut().zip(data[..frames].iter()) {
                *s = if x.is_finite() { *x as f64 } else { 0.0 };
            }
        }
        let place = (at, fade_samples(self.rate));
        self.boost.run(x, frames, place, spare);
        self.hum.run(x, frames, place, spare);
        self.denoise.run(x, frames, place, spare);
        self.gate.run(x, frames, place, spare);
        self.pitch.run(x, frames, place, spare);
        self.eq.run(x, frames, place, spare);
        self.deess.run(x, frames, place, spare);
        self.comp.run(x, frames, place, spare);
        self.echo.run(x, frames, place, spare);
        self.reverb.run(x, frames, place, spare);
        self.limiter.run(x, frames, place, spare);
        for (data, s) in channels.iter_mut().zip(x.iter()) {
            for (x, s) in data[..frames].iter_mut().zip(&s[..frames]) {
                *x = *s as f32;
            }
        }
    }

    /// Gain reduction since the last call, for meters.
    pub fn take_reduction(&mut self) -> Reduction {
        let db = |g: f64| 20.0 * g.max(1e-6).log10();
        Reduction {
            gate_db: self.gate.now.as_mut().map_or(0.0, |g| db(g.take_reduction())),
            comp_db: self.comp.now.as_mut().map_or(0.0, |c| db(c.take_reduction())),
        }
    }
}
