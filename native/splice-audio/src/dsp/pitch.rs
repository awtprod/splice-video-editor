//! Pitch without a change of length, on a running sound.
//!
//! The same two steps as [`super::stretch`] (stretch with aligned grains, then resample), folded
//! into one so that it can sit in an effects chain with a delay of a few hundredths of a second:
//! a reader moves through the sound `r = 2^(semitones/12)` samples per output sample (windowed-sinc
//! interpolation, its cutoff lowered when `r` is over 1 so nothing folds back). It therefore
//! drifts away from where it should be; when it is [`DRIFT`] off, it jumps back to the place, near
//! where it should be, that sounds most like where it is (the largest normalized cross-correlation
//! over 10 ms, after S. Roucos and A. Wilgus, "High quality time-scale modification for speech",
//! ICASSP 1985, and WSOLA), with an 8 ms cross-fade between two parts that match.
//!
//! All channels jump together, so the image holds. The delay is fixed ([`latency`]) and the mixer
//! makes it good; the sound itself is within [`DRIFT`] and the jump's reach (25 ms) of its time.
//! At 0 semitones the sound passes unchanged.

use std::sync::Arc;

use super::stretch::{SINC_PHASES, SINC_STEPS, SincTable, sinc_table};

/// Pitch settings in user units.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PitchSettings {
    /// -12 to 12; hundredths count.
    pub semitones: f64,
}

/// How far the reader drifts before it jumps, seconds.
const DRIFT: f64 = 0.012;
/// How far past the right place, against the drift, it may land.
const REACH: f64 = 0.025;
/// The part compared, and the cross-fade.
const COMPARE: f64 = 0.010;
const FADE: f64 = 0.008;

fn samples(seconds: f64, rate: f64) -> usize {
    (seconds * rate).round() as usize
}

/// Samples the shifter delays the sound by: the jump's reach, the part compared there, and the
/// interpolator's half width.
pub fn latency(rate: f64) -> usize {
    samples(REACH + COMPARE, rate) + 24
}

/// A running pitch shifter.
#[derive(Clone)]
pub struct Pitch {
    ratio: f64,
    table: Arc<SincTable>,
    /// Per channel, the last `buf.len()` input samples (a ring by input number).
    buf: Vec<Vec<f64>>,
    /// Input samples taken.
    taken: i64,
    /// The reader, and the one it is fading from: places in the input, relative to where the
    /// output is.
    at: f64,
    from: Option<(f64, usize)>,
    latency: i64,
    drift: f64,
    reach: i64,
    compare: usize,
    fade: usize,
}

impl Pitch {
    pub fn new(s: &PitchSettings, rate: f64, channels: usize) -> Pitch {
        let latency = latency(rate);
        // From the oldest place read (a jump back, and the drift before the next) to the newest.
        let hold = latency + samples(REACH + 2.0 * DRIFT + 2.0 * FADE, rate) + 64;
        Pitch::with(s, rate, vec![vec![0.0; hold]; channels], 0)
    }

    fn with(s: &PitchSettings, rate: f64, buf: Vec<Vec<f64>>, taken: i64) -> Pitch {
        let ratio = 2f64.powf(s.semitones / 12.0);
        let step = if ratio > 1.0 { (SINC_STEPS * ratio.log2() - 1e-9).ceil().max(0.0) as u32 } else { 0 };
        Pitch {
            ratio,
            table: Arc::new(sinc_table(step)),
            buf,
            taken,
            at: 0.0,
            from: None,
            latency: latency(rate) as i64,
            drift: DRIFT * rate,
            reach: samples(REACH, rate) as i64,
            compare: samples(COMPARE, rate),
            fade: samples(FADE, rate).max(1),
        }
    }

    /// The same with other settings, on the sound it has (the caller fades from the one to the other).
    pub fn retuned(&self, s: &PitchSettings, rate: f64) -> Pitch {
        let mut p = Pitch::with(s, rate, self.buf.clone(), self.taken);
        // Up and down drift to opposite sides, each with room on its own only: from one to the
        // other (and from 0 semitones or to it) the reader starts in place.
        if (self.ratio - 1.0) * (p.ratio - 1.0) > 0.0 {
            p.at = self.at;
            p.from = self.from;
        }
        p
    }

    #[inline]
    fn input(buf: &[f64], n: i64) -> f64 {
        buf[n.rem_euclid(buf.len() as i64) as usize]
    }

    /// Channel `c` at input place `p`, interpolated.
    fn read(&self, c: usize, p: f64) -> f64 {
        let (base, frac) = (p.floor(), p - p.floor());
        let phase = frac * SINC_PHASES as f64;
        let k = (phase as usize).min(SINC_PHASES - 1);
        let mix = phase - k as f64;
        // Between two phases of the table; the last one's neighbour is the first, a sample on.
        let (a, next, shift) = if k + 1 < SINC_PHASES {
            (&self.table.kernels[k], &self.table.kernels[k + 1], 0)
        } else {
            (&self.table.kernels[k], &self.table.kernels[0], 1)
        };
        let first = base as i64 - self.table.half + 1;
        let buf = &self.buf[c];
        let (mut x, mut y) = (0.0, 0.0);
        for (t, (a, b)) in a.iter().zip(next).enumerate() {
            let n = first + t as i64;
            x += *a as f64 * Pitch::input(buf, n);
            y += *b as f64 * Pitch::input(buf, n + shift);
        }
        x + (y - x) * mix
    }

    /// The channels' mean at input `n`.
    #[inline]
    fn mono(&self, n: i64) -> f64 {
        self.buf.iter().map(|b| Pitch::input(b, n)).sum()
    }

    /// Where to jump to from `at` (relative to the output's input place `now`): the drift undone
    /// and up to the reach beyond, whichever sounds most like what the reader is about to play.
    fn landing(&self, now: i64) -> f64 {
        let (low, high) = if self.ratio > 1.0 { (-self.reach, 0) } else { (0, self.reach) };
        let here = now + self.at.floor() as i64;
        let target: Vec<f64> = (0..self.compare).map(|i| self.mono(here + i as i64)).collect();
        let score = |d: i64, step: usize| {
            let (mut dot, mut energy) = (0.0, 0.0);
            for i in (0..self.compare).step_by(step) {
                let v = self.mono(now + d + i as i64);
                dot += target[i] * v;
                energy += v * v;
            }
            dot / (energy + 1e-12).sqrt()
        };
        let mut best = (0i64, f64::MIN);
        let mut d = low;
        while d <= high {
            let v = score(d, 4);
            // The nearest of equals: a steady sound keeps its time.
            if v > best.1 + 1e-9 || (v > best.1 - 1e-9 && d.abs() < best.0.abs()) {
                best = (d, v);
            }
            d += 2;
        }
        let around = (best.0 - 2).max(low)..=(best.0 + 2).min(high);
        best = (best.0, f64::MIN);
        for d in around {
            let v = score(d, 1);
            if v > best.1 {
                best = (d, v);
            }
        }
        // Between samples: the top of the parabola through the best and its neighbours.
        let (d, v) = best;
        let (a, b) = (score(d - 1, 1), score(d + 1, 1));
        let bend = a - 2.0 * v + b;
        let part = if bend < 0.0 { (0.5 * (a - b) / bend).clamp(-0.5, 0.5) } else { 0.0 };
        d as f64 + part + (self.at - self.at.floor())
    }

    /// Processes planar `channels` in place; what comes out is [`latency`] samples late.
    pub fn process(&mut self, channels: &mut [Vec<f64>], frames: usize) {
        let n = channels.len().min(self.buf.len());
        let hold = self.buf[0].len() as i64;
        for i in 0..frames {
            let slot = (self.taken % hold) as usize;
            for (b, x) in self.buf.iter_mut().zip(channels.iter()) {
                b[slot] = x[i];
            }
            let now = self.taken - self.latency;
            self.taken += 1;
            if self.ratio == 1.0 {
                for (b, x) in self.buf.iter().zip(channels.iter_mut()) {
                    x[i] = Pitch::input(b, now);
                }
                continue;
            }
            if self.from.is_none() && self.at.abs() >= self.drift {
                let to = self.landing(now);
                self.from = Some((self.at, 0));
                self.at = to;
            }
            for (c, x) in channels.iter_mut().enumerate().take(n) {
                let new = self.read(c, now as f64 + self.at);
                x[i] = match self.from {
                    None => new,
                    Some((from, k)) => {
                        let w = 0.5 - 0.5 * (std::f64::consts::PI * (k as f64 + 0.5) / self.fade as f64).cos();
                        let old = self.read(c, now as f64 + from);
                        old + (new - old) * w
                    }
                };
            }
            let step = self.ratio - 1.0;
            self.at += step;
            if let Some((from, k)) = &mut self.from {
                *from += step;
                *k += 1;
                if *k >= self.fade {
                    self.from = None;
                }
            }
        }
    }
}
