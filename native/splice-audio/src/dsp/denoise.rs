//! De-noise (`audio_dsp.noise_filter`, `audio-dsp.js` `NoiseReducer`): three complementary
//! bands (one-pole low-passes at 350 Hz and 3.5 kHz) that sum to the dry signal; each band's
//! power is tracked (8 ms) and the band is attenuated by the share of it a stationary noise floor
//! explains, never below `-amount` dB. Per channel, in `f64`. The design is the reference's own
//! (it writes it as an expression for FFmpeg's `aeval` evaluator); no FFmpeg code is involved.

/// De-noise settings in user units.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DenoiseSettings {
    /// Most reduction, dB, 1 to 40.
    pub amount: f64,
    /// Noise floor, dBFS, -80 to -20.
    pub floor: f64,
}

#[derive(Debug, Clone)]
pub struct Denoise {
    low: f64,
    wide: f64,
    smoothing: f64,
    noise: [f64; 3],
    minimum: f64,
    /// Per channel: two low-pass histories and three band powers.
    state: Vec<[f64; 5]>,
}

impl Denoise {
    pub fn new(s: &DenoiseSettings, rate: f64, channels: usize) -> Denoise {
        let tau = 2.0 * std::f64::consts::PI;
        let a = 1.0 - (-tau * 350.0 / rate).exp();
        let b = 1.0 - (-tau * 3500.0 / rate).exp();
        let smoothing = 1.0 - (-1.0 / (0.008 * rate)).exp();
        let low = a / (2.0 - a);
        let wide = b / (2.0 - b);
        let cross = a * b / (a + b - a * b);
        let power = 2.0 * 10f64.powf(s.floor / 10.0);
        let fractions = [low, wide + low - 2.0 * cross, 1.0 + wide - 2.0 * b];
        Denoise {
            low: a,
            wide: b,
            smoothing,
            noise: fractions.map(|f| f * power),
            minimum: 10f64.powf(-s.amount / 20.0),
            state: vec![[0.0; 5]; channels],
        }
    }

    /// The same with other settings, going on from where this one is.
    pub fn retuned(&self, s: &DenoiseSettings, rate: f64) -> Denoise {
        Denoise { state: self.state.clone(), ..Denoise::new(s, rate, self.state.len()) }
    }

    /// Processes channel `ch` in place.
    pub fn process(&mut self, ch: usize, samples: &mut [f64]) {
        let Some(state) = self.state.get_mut(ch) else { return };
        for x in samples.iter_mut() {
            let input = *x;
            state[0] += self.low * (input - state[0]);
            state[1] += self.wide * (input - state[1]);
            let bands = [state[0], state[1] - state[0], input - state[1]];
            let mut out = 0.0;
            for (band, value) in bands.into_iter().enumerate() {
                state[band + 2] += self.smoothing * (value * value - state[band + 2]);
                let power = state[band + 2];
                out += value * f64::max(self.minimum, 1.0 - self.noise[band] / f64::max(1e-20, power));
            }
            *x = out;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loud_signal_passes_nearly_unchanged() {
        let mut d = Denoise::new(&DenoiseSettings { amount: 12.0, floor: -60.0 }, 48000.0, 1);
        let mut x: Vec<f64> = (0..48000).map(|n| 0.5 * (n as f64 * 0.05).sin()).collect();
        let dry = x.clone();
        d.process(0, &mut x);
        let err = x[24000..].iter().zip(&dry[24000..]).map(|(a, b)| (a - b).abs()).fold(0.0, f64::max);
        assert!(err < 1e-3, "{err}");
    }
}
