//! De-esser: a high shelf that turns down by as much as the esses are too loud.
//!
//! The level of what lies above the chosen frequency (a second-order Butterworth high-pass, its
//! peak across channels, risen to in 0.5 ms and fallen from in 40 ms) is compared with the
//! threshold. A shelf takes what is over it off the high end, never more than the amount:
//!
//! `reduction = min(amount, max(0, level - threshold))` dB.
//!
//! The shelf is the state-variable filter of A. Simper, "Solving the continuous SVF equations using
//! trapezoidal integration and equivalent currents" (2013), which stays steady while its gain
//! moves. Its middle lies at 0.7 of the frequency, so most of the reduction is there from the
//! frequency on. With nothing over the threshold the sound passes unchanged.

use super::biquad::{self, BandKind, Coefficients, State};

/// De-esser settings in user units.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DeessSettings {
    /// Hz, 2000 to 12000: the sound above it is what is turned down.
    pub frequency: f64,
    /// dBFS, -60 to 0.
    pub threshold: f64,
    /// The most it takes off, dB, 0 to 24.
    pub amount: f64,
}

/// A running de-esser.
#[derive(Debug, Clone)]
pub struct Deesser {
    /// The detector's high-pass.
    split: Coefficients,
    states: Vec<State>,
    /// The shelf: `tan(π·f/rate)` of its middle, and each channel's two integrators.
    middle: f64,
    shelf: Vec<[f64; 2]>,
    threshold: f64,
    amount: f64,
    rise: f64,
    fall: f64,
    /// The high band's level, linear.
    level: f64,
}

/// The coefficient of a one-pole smoother with time constant `ms`.
fn one_pole(ms: f64, rate: f64) -> f64 {
    1.0 - (-1000.0 / (ms * rate)).exp()
}

impl Deesser {
    pub fn new(s: &DeessSettings, rate: f64, channels: usize) -> Deesser {
        Deesser {
            split: biquad::coefficients(BandKind::HighPass, s.frequency, 0.0, std::f64::consts::FRAC_1_SQRT_2, rate),
            states: vec![State::default(); channels],
            middle: (std::f64::consts::PI * 0.7 * s.frequency / rate).min(1.5).tan(),
            shelf: vec![[0.0; 2]; channels],
            threshold: s.threshold,
            amount: s.amount,
            rise: one_pole(0.5, rate),
            fall: one_pole(40.0, rate),
            level: 0.0,
        }
    }

    /// The same with other settings, going on from where this one is.
    pub fn retuned(&self, s: &DeessSettings, rate: f64) -> Deesser {
        let (states, shelf) = (self.states.clone(), self.shelf.clone());
        Deesser { states, shelf, level: self.level, ..Deesser::new(s, rate, self.states.len()) }
    }

    /// Processes planar `channels` in place.
    pub fn process(&mut self, channels: &mut [Vec<f64>], frames: usize) {
        let k = std::f64::consts::SQRT_2; // 1/Q
        // The filter's coefficients for a reduction (dB), and the output's mix of its parts.
        let set = |reduction: f64| {
            let a = 10f64.powf(-reduction / 40.0);
            let g = self.middle * a.sqrt();
            let a1 = 1.0 / (1.0 + g * (g + k));
            ([a1, g * a1, g * g * a1], [a * a, k * (1.0 - a) * a, 1.0 - a * a])
        };
        let mut last = 0.0;
        let (mut c, mut m) = set(last);
        for i in 0..frames {
            let mut peak = 0.0f64;
            for (x, st) in channels.iter().zip(&mut self.states) {
                peak = peak.max(st.tick(&self.split, x[i]).abs());
            }
            let toward = if peak > self.level { self.rise } else { self.fall };
            self.level += toward * (peak - self.level);
            if self.level < 1e-15 {
                self.level = 0.0;
            }
            let over = if self.level > 0.0 { 20.0 * self.level.log10() - self.threshold } else { 0.0 };
            let reduction = over.clamp(0.0, self.amount);
            if reduction != last {
                (c, m) = set(reduction);
                last = reduction;
            }
            for (x, s) in channels.iter_mut().zip(&mut self.shelf) {
                let v0 = x[i];
                let v3 = v0 - s[1];
                let v1 = c[0] * s[0] + c[1] * v3;
                let v2 = s[1] + c[1] * s[0] + c[2] * v3;
                *s = [2.0 * v1 - s[0], 2.0 * v2 - s[1]];
                for v in s.iter_mut().filter(|v| v.abs() < 1e-15) {
                    *v = 0.0;
                }
                if reduction > 0.0 {
                    x[i] = m[0] * v0 + m[1] * v1 + m[2] * v2;
                }
            }
        }
    }
}
