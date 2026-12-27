//! Reverb: a feedback delay network (J.-M. Jot and A. Chaigne, "Digital Delay Networks for
//! Designing Artificial Reverberators", 90th AES Convention, 1991), written from the paper's
//! structure.
//!
//! ```text
//! x → pre-delay → two all-pass diffusers → 8 delay lines ─┬→ wet left, wet right
//!                                             ↑ mixing ← decay and damping per line
//! ```
//!
//! - The lines feed each other through a Householder reflection `I - (2/8)·11ᵀ`, which keeps
//!   energy, so the decay is what each line's gain makes it: `g = 10^(-3·m / (T·rate))` for a line
//!   of `m` samples, a fall of 60 dB in `T` seconds whatever the line (the paper's equation 9).
//! - Damping is a one-pole low-pass in each line's loop with unity gain at 0 Hz: high sound decays
//!   faster than low.
//! - Size sets `T` (0.25 to 5 s) and the lines' length (0.35 to 1 of the longest).
//! - The wet sound is scaled so that at 100 % steady noise is about as loud wet as dry, whatever
//!   the size: with an input of power `P` on each side the lines give back `4·P·g² / (1 - g²)`.
//!
//! The dry sound passes unchanged. Everything is linear and runs from silence, so two halves of a
//! cut sound ring on exactly as the whole does.

use super::delay::Line;

/// Reverb settings in user units.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ReverbSettings {
    /// The reverberated sound's level against the dry sound, %, 0 to 100.
    pub amount: f64,
    /// %, 0 to 100: a small room to a hall.
    pub size: f64,
    /// %, 0 to 100: how much faster high sound dies away.
    pub damping: f64,
    /// ms before the first reflection, 0 to 200.
    pub predelay: f64,
}

const LINES: usize = 8;
/// The lines at full size, seconds: spread over an octave and a half, no two in a simple ratio.
const LENGTHS: [f64; LINES] = [0.0297, 0.0341, 0.0389, 0.0437, 0.0523, 0.0601, 0.0683, 0.0797];
/// The diffusers, seconds, and their gain.
const DIFFUSE: [f64; 2] = [0.0047, 0.0131];
const DIFFUSE_GAIN: f64 = 0.6;
/// The longest pre-delay, ms.
const MOST_PREDELAY: f64 = 200.0;
/// Which way each line goes into each side, and comes out of it (rows of a Hadamard matrix, so
/// the two sides are uncorrelated).
const LEFT: [f64; LINES] = [1.0, -1.0, 1.0, -1.0, 1.0, -1.0, 1.0, -1.0];
const RIGHT: [f64; LINES] = [1.0, 1.0, -1.0, -1.0, 1.0, 1.0, -1.0, -1.0];

impl ReverbSettings {
    /// Seconds the sound takes to fall by 60 dB (undamped).
    pub fn decay(&self) -> f64 {
        0.25 * 20f64.powf(self.size / 100.0)
    }

    /// How long it is heard after the sound ends, seconds: 72 dB down.
    pub fn tail(&self) -> f64 {
        if self.amount <= 0.0 { 0.0 } else { self.predelay / 1000.0 + 0.1 + 1.2 * self.decay() }
    }
}

/// A running reverb for one channel, or for a stereo pair (the first two channels).
#[derive(Debug, Clone)]
pub struct Reverb {
    pre: Vec<Line>,
    diffuse: Vec<[Line; 2]>,
    lines: Vec<Line>,
    low: [f64; LINES],
    predelay: usize,
    diffuse_at: [usize; 2],
    at: [usize; LINES],
    gain: [f64; LINES],
    damp: f64,
    wet: f64,
}

impl Reverb {
    pub fn new(s: &ReverbSettings, rate: f64, channels: usize) -> Reverb {
        let sides = channels.clamp(1, 2);
        let samples = |t: f64| (t * rate).round().max(1.0) as usize;
        let mut r = Reverb {
            pre: vec![Line::new(samples(MOST_PREDELAY / 1000.0) + 1); sides],
            diffuse: vec![DIFFUSE.map(|t| Line::new(samples(t))); sides],
            lines: LENGTHS.iter().map(|t| Line::new(samples(*t))).collect(),
            low: [0.0; LINES],
            predelay: 1,
            diffuse_at: DIFFUSE.map(samples),
            at: [1; LINES],
            gain: [0.0; LINES],
            damp: 0.0,
            wet: 0.0,
        };
        r.set(s, rate);
        r
    }

    fn set(&mut self, s: &ReverbSettings, rate: f64) {
        let scale = 0.35 + 0.65 * s.size / 100.0;
        let decay = s.decay();
        self.predelay = (s.predelay / 1000.0 * rate).round() as usize + 1;
        let mut power = 0.0;
        for k in 0..LINES {
            self.at[k] = ((LENGTHS[k] * scale * rate).round() as usize).max(1);
            self.gain[k] = 10f64.powf(-3.0 * self.at[k] as f64 / (decay * rate));
            power += self.gain[k] * self.gain[k] / LINES as f64;
        }
        // The low-pass's pole: 0 (none) to 0.8 at 48 kHz, the same corner at any rate.
        self.damp = (0.8 * s.damping / 100.0).powf(48000.0 / rate);
        self.wet = s.amount / 100.0 * ((1.0 - power) / (4.0 * power)).sqrt();
    }

    /// The same with other settings, on the sound already in its lines.
    pub fn retuned(&self, s: &ReverbSettings, rate: f64) -> Reverb {
        let mut r = self.clone();
        r.set(s, rate);
        r
    }

    /// Processes planar `channels` in place.
    pub fn process(&mut self, channels: &mut [Vec<f64>], frames: usize) {
        let sides = self.pre.len().min(channels.len());
        for i in 0..frames {
            let mut feed = [0.0f64; 2];
            for c in 0..sides {
                self.pre[c].push(channels[c][i]);
                let mut x = self.pre[c].read(self.predelay);
                for (line, at) in self.diffuse[c].iter_mut().zip(self.diffuse_at) {
                    let d = line.read(at);
                    let v = x - DIFFUSE_GAIN * d;
                    line.push(v);
                    x = d + DIFFUSE_GAIN * v;
                }
                feed[c] = x;
            }
            if sides == 1 {
                feed[1] = feed[0];
            }
            let mut out = [0.0f64; LINES];
            let mut sum = 0.0;
            for k in 0..LINES {
                let d = self.lines[k].read(self.at[k]);
                self.low[k] = d + self.damp * (self.low[k] - d);
                if self.low[k].abs() < 1e-15 {
                    self.low[k] = 0.0;
                }
                out[k] = self.gain[k] * self.low[k];
                sum += out[k];
            }
            let share = sum * 2.0 / LINES as f64;
            let (mut left, mut right) = (0.0, 0.0);
            for k in 0..LINES {
                // Each side into every line at half power, so the network's input keeps energy.
                let x = (LEFT[k] * feed[0] + RIGHT[k] * feed[1]) * 0.5;
                self.lines[k].push(x + out[k] - share);
                left += LEFT[k] * out[k];
                right += RIGHT[k] * out[k];
            }
            channels[0][i] += self.wet * left;
            if sides == 2 {
                channels[1][i] += self.wet * right;
            }
        }
    }
}
