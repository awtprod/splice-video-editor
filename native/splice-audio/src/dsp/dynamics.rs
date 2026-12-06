//! Compressor and gate: FFmpeg's `acompressor` and `agate` per-sample algorithms (peak detection,
//! channels linked by their maximum), as the reference export runs them and `audio-dsp.js` ports
//! them. Detector and gain maths in `f64`.

/// FFmpeg's `acompressor` takes the knee as a level ratio, 1 to 8.
pub const MAX_KNEE: f64 = 8.0;
/// The gate's fixed knee (`GATE_KNEE`), a level ratio.
pub const GATE_KNEE: f64 = 2.828427125;
/// `acompressor`'s lowest threshold (-60 dBFS).
const MIN_THRESHOLD: f64 = 0.000976563;

fn hermite(x: f64, x0: f64, x1: f64, p0: f64, p1: f64, m0: f64, m1: f64) -> f64 {
    let width = x1 - x0;
    let t = (x - x0) / width;
    let (m0, m1) = (m0 * width, m1 * width);
    let t2 = t * t;
    let t3 = t2 * t;
    let ct2 = -3.0 * p0 - 2.0 * m0 + 3.0 * p1 - m1;
    let ct3 = 2.0 * p0 + m0 - 2.0 * p1 + m1;
    ct3 * t3 + ct2 * t2 + m0 * t + p0
}

fn coeff(ms: f64, rate: f64) -> f64 {
    f64::min(1.0, 1.0 / (ms * rate / 4000.0))
}

/// Compressor settings in user units.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CompressorSettings {
    /// dBFS, -60 to 0.
    pub threshold: f64,
    /// 1 to 20.
    pub ratio: f64,
    /// Milliseconds.
    pub attack: f64,
    /// Milliseconds.
    pub release: f64,
    /// dB, 0 to 20·log10(8).
    pub knee: f64,
    /// dB, 0 to 36.
    pub makeup: f64,
}

/// Gate settings in user units.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GateSettings {
    /// dBFS, -80 to 0.
    pub threshold: f64,
    /// 1 to 9000.
    pub ratio: f64,
    pub attack: f64,
    pub release: f64,
    /// dB, -90 to 0: the most the gate attenuates.
    pub range: f64,
}

/// A compressor's per-sample state.
#[derive(Debug, Clone)]
pub struct Compressor {
    lin: f64,
    ratio: f64,
    makeup: f64,
    thres: f64,
    knee: f64,
    attack: f64,
    release: f64,
    lin_knee_start: f64,
    knee_start: f64,
    knee_stop: f64,
    compressed_knee_stop: f64,
    /// Smallest gain since the last [`Compressor::take_reduction`] (for the meter).
    reduction: f64,
}

impl Compressor {
    pub fn new(s: &CompressorSettings, rate: f64) -> Compressor {
        let threshold = f64::max(10f64.powf(s.threshold / 20.0), MIN_THRESHOLD);
        let knee = MAX_KNEE.min(f64::max(1.0, 10f64.powf(s.knee / 20.0)));
        let lin_knee_start = threshold / knee.sqrt();
        let lin_knee_stop = threshold * knee.sqrt();
        let thres = threshold.ln();
        let knee_stop = lin_knee_stop.ln();
        Compressor {
            lin: 0.0,
            ratio: s.ratio,
            makeup: 10f64.powf(s.makeup / 20.0),
            thres,
            knee,
            attack: coeff(s.attack, rate),
            release: coeff(s.release, rate),
            lin_knee_start,
            knee_start: lin_knee_start.ln(),
            knee_stop,
            compressed_knee_stop: (knee_stop - thres) / s.ratio + thres,
            reduction: 1.0,
        }
    }

    /// The gain for the next sample whose linked peak level is `level` (make-up included).
    #[inline]
    pub fn gain(&mut self, level: f64) -> f64 {
        self.lin += (level - self.lin) * if level > self.lin { self.attack } else { self.release };
        let g = if !(self.lin > 0.0 && self.lin > self.lin_knee_start) {
            1.0
        } else {
            let slope = self.lin.ln();
            let mut gain = (slope - self.thres) / self.ratio + self.thres;
            if self.knee > 1.0 && slope < self.knee_stop {
                gain = hermite(
                    slope,
                    self.knee_start,
                    self.knee_stop,
                    self.knee_start,
                    self.compressed_knee_stop,
                    1.0,
                    1.0 / self.ratio,
                );
            }
            (gain - slope).exp()
        };
        self.reduction = self.reduction.min(g);
        g * self.makeup
    }

    /// The largest gain reduction since the last call (a gain ≤ 1), and resets it.
    pub fn take_reduction(&mut self) -> f64 {
        std::mem::replace(&mut self.reduction, 1.0)
    }

    /// Keeps the detector of `prior` so a settings change does not click.
    pub fn keep_detector(&mut self, prior: &Compressor) {
        self.lin = prior.lin;
    }
}

/// A gate's per-sample state.
#[derive(Debug, Clone)]
pub struct Gate {
    lin: f64,
    ratio: f64,
    range: f64,
    thres: f64,
    attack: f64,
    release: f64,
    lin_knee_stop: f64,
    knee_start: f64,
    knee_stop: f64,
    reduction: f64,
}

impl Gate {
    pub fn new(s: &GateSettings, rate: f64) -> Gate {
        let threshold = 10f64.powf(s.threshold / 20.0);
        let lin_knee_start = threshold / GATE_KNEE.sqrt();
        let lin_knee_stop = threshold * GATE_KNEE.sqrt();
        Gate {
            lin: 0.0,
            ratio: s.ratio,
            range: 10f64.powf(s.range / 20.0),
            thres: threshold.ln(),
            attack: coeff(s.attack, rate),
            release: coeff(s.release, rate),
            lin_knee_stop,
            knee_start: lin_knee_start.ln(),
            knee_stop: lin_knee_stop.ln(),
            reduction: 1.0,
        }
    }

    #[inline]
    pub fn gain(&mut self, level: f64) -> f64 {
        self.lin += (level - self.lin) * if level > self.lin { self.attack } else { self.release };
        let g = if !(self.lin > 0.0 && self.lin < self.lin_knee_stop) {
            1.0
        } else {
            let slope = self.lin.ln();
            let ratio = self.ratio;
            let mut gain = (slope - self.thres) * ratio + self.thres;
            if self.knee_start < self.knee_stop && slope > self.knee_start {
                gain = hermite(
                    slope,
                    self.knee_start,
                    self.knee_stop,
                    (self.knee_start - self.thres) * ratio + self.thres,
                    self.knee_stop,
                    ratio,
                    1.0,
                );
            }
            f64::max(self.range, (gain - slope).exp())
        };
        self.reduction = self.reduction.min(g);
        g
    }

    pub fn take_reduction(&mut self) -> f64 {
        std::mem::replace(&mut self.reduction, 1.0)
    }

    pub fn keep_detector(&mut self, prior: &Gate) {
        self.lin = prior.lin;
    }
}

/// The linked peak level of frame `n` of planar `channels`.
#[inline]
pub fn linked_level(channels: &[&mut [f32]], n: usize) -> f64 {
    channels.iter().fold(0.0f64, |m, c| m.max((c[n] as f64).abs()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compressor_steady_state_gain_follows_ratio_above_the_knee() {
        let s = CompressorSettings { threshold: -20.0, ratio: 4.0, attack: 1.0, release: 10.0, knee: 0.0, makeup: 0.0 };
        let mut c = Compressor::new(&s, 48000.0);
        let level = 10f64.powf(-8.0 / 20.0); // 12 dB over
        let mut g = 1.0;
        for _ in 0..48000 {
            g = c.gain(level);
        }
        // 12 dB over at 4:1 comes out 3 dB over: 9 dB of reduction.
        assert!((20.0 * g.log10() + 9.0).abs() < 1e-6, "{}", 20.0 * g.log10());
    }

    #[test]
    fn gate_floors_at_range() {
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
        assert_eq!(v, 1.0);
    }
}
