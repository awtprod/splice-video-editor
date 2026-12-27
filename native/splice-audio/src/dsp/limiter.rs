//! A look-ahead true-peak limiter that runs as a stream (clips, tracks and the master bus; the
//! export's own ceiling, [`crate::loudness::envelope`], sees the whole program first).
//!
//! For every sample the 4× oversampled peak around it ([`TruePeak`]) gives the gain that brings
//! it to the ceiling, `r = min(1, ceiling / peak)`. The gain applied is made of those in three
//! steps, each of which can only be at or below what the peak needs when the peak plays:
//!
//! 1. the least `r` within the next `W` samples (the look-ahead, 4 ms);
//! 2. a one-pole rise back to 1 (the release), which a lower `r` cuts short;
//! 3. the mean of the last `W` of that: the gain slides down to a peak in a straight line
//!    instead of stepping, and has arrived when it plays.
//!
//! All channels take the same gain, so the image does not move. Below the ceiling the gain is
//! exactly 1 and the sound is only delayed ([`latency`]), which the mixer makes good.

use std::collections::VecDeque;

use super::truepeak::TruePeak;

/// Limiter settings in user units.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LimiterSettings {
    /// dBTP, -24 to 0.
    pub ceiling: f64,
    /// ms for 99 % of the way back, 1 to 2000 (the compressor's meaning of a release).
    pub release: f64,
}

/// The look-ahead, samples.
fn ahead(rate: f64) -> usize {
    ((0.004 * rate).round() as usize).max(8)
}

/// Samples the limiter delays the sound by.
pub fn latency(rate: f64) -> usize {
    ahead(rate) + TruePeak::DELAY
}

/// Gains are summed as whole numbers, so the running mean of a million ones is one.
const ONE: f64 = (1u64 << 40) as f64;

/// A running limiter.
#[derive(Clone)]
pub struct Limiter {
    ceiling: f64,
    back: f64,
    window: usize,
    peaks: TruePeak,
    /// Input positions and gains, rising: the front is the least gain of the window.
    least: VecDeque<(i64, f64)>,
    released: f64,
    recent: VecDeque<u64>,
    sum: u64,
    /// The sound waiting for its gain, per channel.
    wait: Vec<VecDeque<f64>>,
    /// Samples in; the true peak still to come of the last ones.
    scratch: Vec<Vec<f32>>,
}

impl Limiter {
    pub fn new(s: &LimiterSettings, rate: f64, channels: usize) -> Limiter {
        let window = ahead(rate);
        let mut l = Limiter {
            ceiling: 1.0,
            back: 1.0,
            window,
            peaks: TruePeak::new(channels),
            least: VecDeque::new(),
            released: 1.0,
            recent: std::iter::repeat_n(ONE as u64, window).collect(),
            sum: ONE as u64 * window as u64,
            wait: vec![std::iter::repeat_n(0.0, latency(rate)).collect(); channels],
            scratch: vec![Vec::new(); channels],
        };
        l.set(s, rate);
        l
    }

    fn set(&mut self, s: &LimiterSettings, rate: f64) {
        self.ceiling = 10f64.powf(s.ceiling / 20.0);
        self.back = 1.0 - (-100f64.ln() * 1000.0 / (s.release * rate)).exp();
    }

    /// The same with other settings, going on from where this one is.
    pub fn retuned(&self, s: &LimiterSettings, rate: f64) -> Limiter {
        let mut l = self.clone();
        l.set(s, rate);
        l
    }

    /// Processes planar `channels` in place; what comes out went in [`latency`] samples before.
    pub fn process(&mut self, channels: &mut [Vec<f64>], frames: usize) {
        let n = channels.len().min(self.wait.len());
        for (s, x) in self.scratch.iter_mut().zip(channels.iter()) {
            s.clear();
            s.extend(x[..frames].iter().map(|x| *x as f32));
        }
        let planes: Vec<&[f32]> = self.scratch.iter().map(|s| s.as_slice()).collect();
        let (ceiling, back, window) = (self.ceiling, self.back, self.window);
        let (least, released, recent, sum, wait) =
            (&mut self.least, &mut self.released, &mut self.recent, &mut self.sum, &mut self.wait);
        let mut i = 0;
        self.peaks.add(&planes, frames, |at, peak| {
            // `peak` belongs to the input at `at`; the gain below is that of input `at - window`,
            // whose own peak and the `window` after it have all been seen.
            let r = (ceiling / (peak as f64).max(1e-30)).min(1.0);
            while least.back().is_some_and(|b| b.1 >= r) {
                least.pop_back();
            }
            least.push_back((at, r));
            // One more than the window: a peak between two samples is the earlier one's, and the
            // later one needs its gain as well.
            while least.front().is_some_and(|f| f.0 < at - window as i64 - 1) {
                least.pop_front();
            }
            let hold = least.front().map_or(1.0, |f| f.1);
            // The last hair of the way back is taken at once, so the gain does reach 1.
            *released = hold.min(if *released > 1.0 - 1e-7 { 1.0 } else { *released + back * (1.0 - *released) });
            // Rounded down: never above what was asked.
            let g = (*released * ONE) as u64;
            *sum += g;
            recent.push_back(g);
            *sum -= recent.pop_front().unwrap_or(0);
            let gain = if *sum == ONE as u64 * window as u64 { 1.0 } else { *sum as f64 / (ONE * window as f64) };
            for (x, w) in channels.iter_mut().zip(wait.iter_mut()).take(n) {
                w.push_back(x[i]);
                x[i] = w.pop_front().unwrap_or(0.0) * gain;
            }
            i += 1;
        });
    }
}
