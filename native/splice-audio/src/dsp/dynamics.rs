//! Compressor and gate: feed-forward designs after D. Giannoulis, M. Massberg and J. D. Reiss,
//! "Digital Dynamic Range Compressor Design — A Tutorial and Analysis", *Journal of the Audio
//! Engineering Society* 60(6), 2012.
//!
//! Per sample (all channels linked by their largest absolute value, so the stereo image holds):
//!
//! 1. **Level** `x_G = 20·log10(max |x|)` dB.
//! 2. **Gain computer** (the paper's static curve, section 2.2): for a compressor with threshold
//!    `T`, ratio `R` and knee width `W` dB,
//!    `y_G = x_G` below the knee, `T + (x_G − T)/R` above it, and
//!    `x_G + (1/R − 1)(x_G − T + W/2)² / (2W)` inside it (`|x_G − T| ≤ W/2`), a quadratic that
//!    meets both lines with their slopes. The gate is the same construction for downward
//!    expansion: `T + R·(x_G − T)` below the knee.
//! 3. **Gain reduction** `x_L = x_G − y_G` dB (≥ 0), smoothed in the log domain by the paper's
//!    smooth branching peak detector (section 3.3):
//!    `y_L[n] = α·y_L[n−1] + (1 − α)·x_L[n]`, with `α = α_A` while the reduction is rising and
//!    `α_R` while it falls (a gate opens with its attack and closes with its release), and
//!    `α = exp(−1 / (τ·f_s))`.
//! 4. **Gain** `10^((−y_L + makeup) / 20)`; a gate's reduction is held within its range.
//!
//! **Times.** Splice's attack and release are the time the gain reduction takes to move 99 % of
//! a step (`τ = t / ln 100`): 90 % of it arrives in half the stated time, as the reference's
//! compressor measures (`test_compressor_timing_is_reported_honestly`). The gate's knee is fixed
//! at 9.03 dB (the reference's level-ratio knee of 2.828).
//!
//! Detection, gain computer and smoothing differ in structure from FFmpeg's `acompressor`/
//! `agate`, which the reference runs (they smooth the linear level, then apply a Hermite knee):
//! static curves agree exactly outside the knee and within the reference tests' tolerances
//! inside it; time behaviour agrees within the timing test's range. This is recorded as an
//! intended divergence in the architecture doc.

/// The gate's knee, dB.
pub const GATE_KNEE_DB: f64 = 9.031;
/// Largest compressor knee, dB.
pub const MAX_KNEE_DB: f64 = 18.0618;
/// Levels below this (dB) are treated as this (silence has no logarithm).
const FLOOR_DB: f64 = -200.0;

/// Compressor settings in user units.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CompressorSettings {
    /// dBFS, -60 to 0.
    pub threshold: f64,
    /// 1 to 20.
    pub ratio: f64,
    /// Milliseconds for 99 % of a rise in gain reduction.
    pub attack: f64,
    /// Milliseconds for 99 % of a fall in gain reduction.
    pub release: f64,
    /// Knee width, dB, 0 to 18.06.
    pub knee: f64,
    /// dB, 0 to 36.
    pub makeup: f64,
}

/// Gate settings in user units.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GateSettings {
    /// dBFS, -80 to 0.
    pub threshold: f64,
    /// Expansion ratio below the threshold, 1 to 9000.
    pub ratio: f64,
    /// Milliseconds to open (99 %).
    pub attack: f64,
    /// Milliseconds to close (99 %).
    pub release: f64,
    /// dB, -90 to 0: the most the gate attenuates.
    pub range: f64,
}

/// The smoothing coefficient for a 99 % time of `ms` at `rate`.
fn alpha(ms: f64, rate: f64) -> f64 {
    let tau = (ms / 1000.0) / 100f64.ln();
    (-1.0 / (tau * rate)).exp()
}

fn level_db(level: f64) -> f64 {
    if level > 0.0 { (20.0 * level.log10()).max(FLOOR_DB) } else { FLOOR_DB }
}

/// The compressor's static curve: output level for input level `x` (dB).
pub fn compressor_curve(x: f64, threshold: f64, ratio: f64, knee: f64) -> f64 {
    let over = x - threshold;
    if knee > 0.0 && 2.0 * over.abs() <= knee {
        let d = over + knee / 2.0;
        x + (1.0 / ratio - 1.0) * d * d / (2.0 * knee)
    } else if 2.0 * over > knee {
        threshold + over / ratio
    } else {
        x
    }
}

/// The gate's static curve (downward expansion): output level for input level `x` (dB).
pub fn gate_curve(x: f64, threshold: f64, ratio: f64, knee: f64) -> f64 {
    let over = x - threshold;
    if knee > 0.0 && 2.0 * over.abs() <= knee {
        let d = over - knee / 2.0;
        x + (1.0 - ratio) * d * d / (2.0 * knee)
    } else if 2.0 * over < -knee {
        threshold + ratio * over
    } else {
        x
    }
}

/// A compressor's per-sample state.
#[derive(Debug, Clone)]
pub struct Compressor {
    s: CompressorSettings,
    attack: f64,
    release: f64,
    /// Smoothed gain reduction, dB (≥ 0).
    reduction_db: f64,
    /// Largest reduction since the last [`Compressor::take_reduction`], dB.
    most_db: f64,
}

impl Compressor {
    pub fn new(s: &CompressorSettings, rate: f64) -> Compressor {
        let mut s = *s;
        s.knee = s.knee.clamp(0.0, MAX_KNEE_DB);
        Compressor {
            attack: alpha(s.attack, rate),
            release: alpha(s.release, rate),
            s,
            reduction_db: 0.0,
            most_db: 0.0,
        }
    }

    /// The gain for the next sample whose linked peak level is `level` (make-up included).
    #[inline]
    pub fn gain(&mut self, level: f64) -> f64 {
        let x = level_db(level);
        let target = x - compressor_curve(x, self.s.threshold, self.s.ratio, self.s.knee);
        let a = if target > self.reduction_db { self.attack } else { self.release };
        self.reduction_db = a * self.reduction_db + (1.0 - a) * target;
        self.most_db = self.most_db.max(self.reduction_db);
        10f64.powf((self.s.makeup - self.reduction_db) / 20.0)
    }

    /// The largest gain reduction since the last call, as a gain ≤ 1, and resets it.
    pub fn take_reduction(&mut self) -> f64 {
        10f64.powf(-std::mem::replace(&mut self.most_db, 0.0) / 20.0)
    }

    /// Keeps the detector of `prior` so a settings change does not click.
    pub fn keep_detector(&mut self, prior: &Compressor) {
        self.reduction_db = prior.reduction_db;
    }
}

/// A gate's per-sample state.
#[derive(Debug, Clone)]
pub struct Gate {
    s: GateSettings,
    open: f64,
    close: f64,
    reduction_db: f64,
    most_db: f64,
}

impl Gate {
    pub fn new(s: &GateSettings, rate: f64) -> Gate {
        Gate { open: alpha(s.attack, rate), close: alpha(s.release, rate), s: *s, reduction_db: 0.0, most_db: 0.0 }
    }

    #[inline]
    pub fn gain(&mut self, level: f64) -> f64 {
        let x = level_db(level);
        let target = (x - gate_curve(x, self.s.threshold, self.s.ratio, GATE_KNEE_DB)).min(-self.s.range);
        // Reduction rising: the gate closes (release); falling: it opens (attack).
        let a = if target > self.reduction_db { self.close } else { self.open };
        self.reduction_db = a * self.reduction_db + (1.0 - a) * target;
        self.most_db = self.most_db.max(self.reduction_db);
        10f64.powf(-self.reduction_db / 20.0)
    }

    pub fn take_reduction(&mut self) -> f64 {
        10f64.powf(-std::mem::replace(&mut self.most_db, 0.0) / 20.0)
    }

    pub fn keep_detector(&mut self, prior: &Gate) {
        self.reduction_db = prior.reduction_db;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compressor_static_curve_and_knee() {
        // Hard knee: 12 dB over at 4:1 comes out 3 dB over.
        assert!((compressor_curve(-8.0, -20.0, 4.0, 0.0) - (-17.0)).abs() < 1e-12);
        assert_eq!(compressor_curve(-30.0, -20.0, 4.0, 0.0), -30.0);
        // A soft knee meets both lines at its edges.
        let (t, r, w) = (-20.0, 4.0, 6.0);
        assert!((compressor_curve(t - w / 2.0, t, r, w) - (t - w / 2.0)).abs() < 1e-12);
        assert!((compressor_curve(t + w / 2.0, t, r, w) - (t + w / 2.0 / r)).abs() < 1e-12);
    }

    #[test]
    fn compressor_settles_on_its_curve_and_reaches_90_percent_in_half_the_attack() {
        let s =
            CompressorSettings { threshold: -20.0, ratio: 4.0, attack: 20.0, release: 200.0, knee: 0.0, makeup: 2.0 };
        let mut c = Compressor::new(&s, 48000.0);
        let level = 10f64.powf(-8.0 / 20.0);
        let mut g = 1.0;
        let mut t90 = None;
        for n in 0..48000 {
            g = c.gain(level);
            if t90.is_none() && 20.0 * g.log10() - 2.0 <= -0.9 * 9.0 {
                t90 = Some(n as f64 / 48.0);
            }
        }
        assert!((20.0 * g.log10() - (2.0 - 9.0)).abs() < 1e-6, "{}", 20.0 * g.log10());
        let t90 = t90.unwrap();
        assert!((t90 - 10.0).abs() < 0.2, "90 % after {t90} ms");
    }

    #[test]
    fn gate_floors_at_range_and_opens_above_threshold() {
        let s = GateSettings { threshold: -40.0, ratio: 9000.0, attack: 1.0, release: 1.0, range: -24.0 };
        let mut g = Gate::new(&s, 48000.0);
        let mut v = 1.0;
        for _ in 0..48000 {
            v = g.gain(10f64.powf(-70.0 / 20.0));
        }
        assert!((20.0 * v.log10() + 24.0).abs() < 1e-9);
        for _ in 0..48000 {
            v = g.gain(0.5);
        }
        assert!((v - 1.0).abs() < 1e-9, "{v}");
    }
}
