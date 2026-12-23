//! An effects insert (clip `audioFx`, track `trackMix[n].fx`, `masterFx`): validated settings
//! (`audio_dsp.normalize`, its bounds, defaults and messages) and the processing chain in the
//! reference's order: de-noise, gate, EQ, compressor; a boost (native only) comes first.

use serde_json::Value;
use splice_model::schema::{AudioFx, Dynamics, Equalizer};

use super::biquad::{self, BandKind, Coefficients};
use super::denoise::{Denoise, DenoiseSettings};
use super::dynamics::{Compressor, CompressorSettings, Gate, GateSettings};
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

impl Stage {
    /// The setting `key` of `d`: its default when absent, refused outside its bounds.
    fn read(&self, d: &Dynamics, key: &str) -> Result<f64, Error> {
        let p = self.params.iter().find(|p| p.key == key).expect("a setting of this stage");
        let unit = if p.unit == ":1" { String::new() } else { format!(" ({})", p.unit) };
        number(d, key, p.default, &format!("{} {}{unit}", self.name, p.name), p.min, p.max)
    }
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
}

impl FxSettings {
    /// True when no stage does anything.
    pub fn is_empty(&self) -> bool {
        self.boost == 0.0 && self.denoise.is_none() && self.gate.is_none() && self.eq.is_empty() && self.comp.is_none()
    }

    /// Validates `fx`. `master` refuses gate and de-noise, which the master bus does not have.
    pub fn from_model(fx: Option<&AudioFx>, master: bool) -> Result<FxSettings, Error> {
        let Some(fx) = fx else { return Ok(FxSettings::default()) };
        let label = if master { "master effects" } else { "audio effects" };
        if !fx.extra.is_empty() || (master && (fx.gate.is_some() || fx.denoise.is_some())) {
            let kinds = if master { "eq, comp" } else { "eq, comp, gate, denoise" };
            return Err(Error::Invalid(format!("Invalid {label}: use {kinds}")));
        }
        let mut out = FxSettings::default();
        if let Some(b) = fx.boost {
            if master {
                return Err(Error::Invalid(format!("Invalid {label}: use eq, comp")));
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

/// A running chain for `channels` channels at `rate`. Processing allocates nothing.
pub struct FxChain {
    settings: FxSettings,
    /// The boost as a factor.
    boost: f64,
    denoise: Option<Denoise>,
    gate: Option<Gate>,
    eq: Vec<Coefficients>,
    /// Per channel per band.
    eq_state: Vec<Vec<biquad::State>>,
    comp: Option<Compressor>,
    /// Per-channel `f64` scratch, `max_block` long.
    scratch: Vec<Vec<f64>>,
}

impl FxChain {
    pub fn new(settings: FxSettings, rate: u32, channels: usize, max_block: usize) -> FxChain {
        let r = rate as f64;
        let eq = settings.eq_sections(r);
        FxChain {
            boost: if settings.boost == 0.0 { 1.0 } else { 10f64.powf(settings.boost / 20.0) },
            denoise: settings.denoise.as_ref().map(|s| Denoise::new(s, r, channels)),
            gate: settings.gate.as_ref().map(|s| Gate::new(s, r)),
            eq_state: vec![vec![biquad::State::default(); eq.len()]; channels],
            eq,
            comp: settings.comp.as_ref().map(|s| Compressor::new(s, r)),
            scratch: vec![vec![0.0; max_block]; channels],
            settings,
        }
    }

    pub fn settings(&self) -> &FxSettings {
        &self.settings
    }

    pub fn is_empty(&self) -> bool {
        self.settings.is_empty()
    }

    /// Processes planar `channels` (each `frames` long, at most `max_block`) in place.
    pub fn process(&mut self, channels: &mut [&mut [f32]], frames: usize) {
        if self.is_empty() {
            return;
        }
        let nch = channels.len().min(self.scratch.len());
        for (c, data) in channels.iter().enumerate().take(nch) {
            for (s, x) in self.scratch[c][..frames].iter_mut().zip(data[..frames].iter()) {
                *s = *x as f64 * self.boost;
            }
        }
        if let Some(d) = &mut self.denoise {
            for c in 0..nch {
                d.process(c, &mut self.scratch[c][..frames]);
            }
        }
        if let Some(g) = &mut self.gate {
            for n in 0..frames {
                let level = (0..nch).fold(0.0f64, |m, c| m.max(self.scratch[c][n].abs()));
                let gain = g.gain(level);
                for c in 0..nch {
                    self.scratch[c][n] *= gain;
                }
            }
        }
        for (c, states) in self.eq_state.iter_mut().enumerate().take(nch) {
            for (coef, st) in self.eq.iter().zip(states.iter_mut()) {
                for x in self.scratch[c][..frames].iter_mut() {
                    *x = st.tick(coef, *x);
                }
            }
        }
        if let Some(k) = &mut self.comp {
            for n in 0..frames {
                let level = (0..nch).fold(0.0f64, |m, c| m.max(self.scratch[c][n].abs()));
                let gain = k.gain(level);
                for c in 0..nch {
                    self.scratch[c][n] *= gain;
                }
            }
        }
        for (c, data) in channels.iter_mut().enumerate().take(nch) {
            for (x, s) in data[..frames].iter_mut().zip(self.scratch[c][..frames].iter()) {
                *x = *s as f32;
            }
        }
    }

    /// Gain reduction since the last call, for meters.
    pub fn take_reduction(&mut self) -> Reduction {
        let db = |g: f64| 20.0 * g.max(1e-6).log10();
        Reduction {
            gate_db: self.gate.as_mut().map_or(0.0, |g| db(g.take_reduction())),
            comp_db: self.comp.as_mut().map_or(0.0, |c| db(c.take_reduction())),
        }
    }
}
