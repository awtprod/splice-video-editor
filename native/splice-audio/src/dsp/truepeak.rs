//! True peak: the largest absolute value of the signal 4× oversampled (ITU-R BS.1770-4 annex 2),
//! used both to measure a program and to find the peaks the limiter holds under its ceiling, so
//! the two always agree.
//!
//! The interpolator is a polyphase windowed sinc, 32 input taps per phase (Kaiser, β = 8.6,
//! cutoff 0.98 of Nyquist, each phase normalized to unity gain), flat to well above 20 kHz at
//! 48 kHz. (The `ebur128` crate's shorter interpolator reads a steady 12 kHz tone 45° off the
//! samples about 0.03 dB low, and a limiter detecting with it let that tone through a −1 dBTP
//! ceiling, measured at −0.92 dBTP by an independent resampler; the reference detects with a
//! 64-tap resampler.) The true peak also includes the samples themselves. A signal's end counts
//! as silence after it ([`TruePeak::flush`]), so a peak on the last sample is seen.

const HALF: usize = 16;
const TAPS: usize = 2 * HALF;
const PHASES: usize = 4;
const BETA: f64 = 8.6;
const CUTOFF: f64 = 0.98;

fn bessel_i0(x: f64) -> f64 {
    let mut sum = 1.0;
    let mut term = 1.0;
    let q = x * x / 4.0;
    for k in 1..50 {
        term *= q / (k * k) as f64;
        sum += term;
        if term < sum * 1e-17 {
            break;
        }
    }
    sum
}

fn table() -> [[f32; TAPS]; PHASES] {
    let mut out = [[0f32; TAPS]; PHASES];
    let norm = bessel_i0(BETA);
    for (p, row) in out.iter_mut().enumerate() {
        let mut taps = [0f64; TAPS];
        for (k, t) in taps.iter_mut().enumerate() {
            // Offset of input k from the output point, in input samples.
            let d = (HALF as f64 - 1.0) - k as f64 + p as f64 / PHASES as f64;
            let x = std::f64::consts::PI * CUTOFF * d;
            let sinc = if d == 0.0 { 1.0 } else { x.sin() / x };
            let r = d / (HALF as f64 + 0.5);
            let w = if r.abs() >= 1.0 { 0.0 } else { bessel_i0(BETA * (1.0 - r * r).sqrt()) / norm };
            *t = sinc * w;
        }
        let sum: f64 = taps.iter().sum();
        for (o, t) in row.iter_mut().zip(taps) {
            *o = (t / sum) as f32;
        }
    }
    out
}

/// A streaming 4× true-peak detector for planar channels.
#[derive(Clone)]
pub struct TruePeak {
    taps: [[f32; TAPS]; PHASES],
    /// Per channel: the last `TAPS - 1` samples, then the block being processed.
    hist: Vec<Vec<f32>>,
    /// Input samples seen (per channel).
    seen: u64,
    /// The largest value so far, per channel.
    peak: Vec<f32>,
    /// Oversampled points still to come whose taps reach across a gap ([`TruePeak::resume`]).
    blind: usize,
}

impl TruePeak {
    pub fn new(channels: usize) -> TruePeak {
        TruePeak {
            taps: table(),
            hist: vec![vec![0.0; TAPS - 1]; channels],
            seen: 0,
            peak: vec![0.0; channels],
            blind: 0,
        }
    }

    /// What comes next does not follow what came before: `silence` lies before it, or sound that
    /// was not given. The jump is not in the signal, so it makes no peak: next to sound that is
    /// not known only the samples themselves count, until the taps are past it.
    pub fn resume(&mut self, silence: bool) {
        for h in &mut self.hist {
            h.fill(0.0);
        }
        self.blind = if silence { 0 } else { TAPS - 1 };
    }

    /// The delay, in input samples, between an input and the oversampled values around it.
    pub const DELAY: usize = HALF;

    /// Adds `frames` of planar `channels`. `each(position, peak)` is told, for every input
    /// position (`DELAY` samples behind the newest), the largest absolute value over the four
    /// oversampled points from it to the next sample, across channels.
    pub fn add(&mut self, channels: &[&[f32]], frames: usize, mut each: impl FnMut(i64, f32)) {
        let start = self.seen as i64 - Self::DELAY as i64;
        let mut maxes = vec![0f32; frames];
        for (c, data) in channels.iter().enumerate().take(self.hist.len()) {
            let h = &mut self.hist[c];
            h.extend_from_slice(&data[..frames]);
            let mut peak = self.peak[c];
            for n in 0..frames {
                let window = &h[n..n + TAPS];
                let mut m = window[HALF - 1].abs();
                for row in self.taps.iter().filter(|_| n >= self.blind) {
                    let mut acc = 0f32;
                    for (a, b) in window.iter().zip(row.iter()) {
                        acc += a * b;
                    }
                    m = m.max(acc.abs());
                }
                peak = peak.max(m);
                maxes[n] = maxes[n].max(m);
            }
            self.peak[c] = peak;
            let keep = h.len() - (TAPS - 1);
            h.drain(..keep);
        }
        for (n, m) in maxes.into_iter().enumerate() {
            each(start + n as i64, m);
        }
        self.seen += frames as u64;
        self.blind = self.blind.saturating_sub(frames);
    }

    /// Pushes silence through so the last inputs' oversampled values are seen.
    pub fn flush(&mut self, each: impl FnMut(i64, f32)) {
        let zeros = vec![0f32; Self::DELAY];
        let chans: Vec<&[f32]> = (0..self.hist.len()).map(|_| zeros.as_slice()).collect();
        self.add(&chans, zeros.len(), each);
    }

    /// The largest value seen in channel `c` (linear).
    pub fn peak(&self, c: usize) -> f32 {
        self.peak[c]
    }

    pub fn max_peak(&self) -> f32 {
        self.peak.iter().copied().fold(0.0, f32::max)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The peak away from the signal's abrupt start and end (whose Gibbs overshoot is real).
    fn settled_peak_db(x: &[f32]) -> f64 {
        let mut tp = TruePeak::new(1);
        let mut m = 0f32;
        let n = x.len() as i64;
        tp.add(&[x], x.len(), |at, v| {
            if at > 200 && at < n - 200 {
                m = m.max(v)
            }
        });
        20.0 * (m as f64).log10()
    }

    #[test]
    fn every_phase_is_flat_to_18_khz() {
        // The interpolator itself: each phase's frequency response, not a tone's maximum.
        let taps = table();
        for (p, row) in taps.iter().enumerate() {
            for k in 1..=180 {
                let f = k as f64 * 100.0;
                let w = 2.0 * std::f64::consts::PI * f / 48000.0;
                let (mut re, mut im) = (0.0, 0.0);
                for (n, t) in row.iter().enumerate() {
                    re += *t as f64 * (w * n as f64).cos();
                    im -= *t as f64 * (w * n as f64).sin();
                }
                let db = 20.0 * re.hypot(im).log10();
                assert!(db.abs() < 0.002, "phase {p} at {f} Hz: {db} dB");
            }
        }
    }

    #[test]
    fn reads_tones_at_any_phase_as_their_four_times_oversampled_peak() {
        // Off-grid phases and frequencies: the detector against the exact signal at the same
        // quarter-sample points (what 4× oversampling can see), within 0.01 dB.
        for f in [997.0, 4410.0, 9000.0, 12000.0, 15003.0, 18000.0] {
            for k in 0..16 {
                let phase = k as f64 * std::f64::consts::PI / 16.0 + 0.0137;
                let tone = |t: f64| (2.0 * std::f64::consts::PI * f * t / 48000.0 + phase).sin();
                let x: Vec<f32> = (0..4800).map(|n| (0.5 * tone(n as f64)) as f32).collect();
                let exact = (800..4000)
                    .flat_map(|n| (0..4).map(move |q| n as f64 + q as f64 / 4.0))
                    .map(|t| (0.5 * tone(t)).abs())
                    .fold(0.0, f64::max);
                let mut tp = TruePeak::new(1);
                let mut m = 0f32;
                tp.add(&[&x], x.len(), |at, v| {
                    if (800..4000).contains(&at) {
                        m = m.max(v)
                    }
                });
                let err = 20.0 * (m as f64 / exact).log10();
                assert!(err.abs() < 0.01, "{f} Hz, phase {phase:.3}: {err} dB");
            }
        }
    }

    #[test]
    fn finds_the_inter_sample_peak_of_a_quarter_rate_tone() {
        // 12 kHz at 48 kHz, 45 degrees off the samples: samples read 0.7071, the wave peaks at 1.
        let x: Vec<f32> = (0..4800)
            .map(|n| (2.0 * std::f64::consts::PI * 0.25 * n as f64 + std::f64::consts::FRAC_PI_4).sin() as f32)
            .collect();
        let db = settled_peak_db(&x);
        assert!(db > -0.02 && db < 0.02, "{db}");
    }

    #[test]
    fn phases_have_unity_gain_and_a_flat_passband() {
        for f in [1000.0, 10000.0, 18000.0] {
            let x: Vec<f32> =
                (0..9600).map(|n| (2.0 * std::f64::consts::PI * f * n as f64 / 48000.0).sin() as f32).collect();
            let db = settled_peak_db(&x);
            assert!(db.abs() < 0.005, "{f} Hz: {db}");
        }
    }
}
