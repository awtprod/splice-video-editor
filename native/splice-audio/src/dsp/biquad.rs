//! RBJ "Audio EQ Cookbook" biquads (`audio_dsp.biquad`, `audio-dsp.js` `biquad`) run as FFmpeg's
//! `biquad=...:precision=f64` runs them: direct form I in `f64`.

/// The band shapes the parametric EQ offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BandKind {
    HighPass,
    LowPass,
    LowShelf,
    HighShelf,
    Peak,
}

impl BandKind {
    /// The reference's names (`highpass`, `lowpass`, `lowshelf`, `highshelf`, `peak`).
    pub fn parse(name: &str) -> Option<BandKind> {
        Some(match name {
            "highpass" => BandKind::HighPass,
            "lowpass" => BandKind::LowPass,
            "lowshelf" => BandKind::LowShelf,
            "highshelf" => BandKind::HighShelf,
            "peak" => BandKind::Peak,
            _ => return None,
        })
    }
}

/// Bands above this fraction of the sample rate are moved down to it (the cookbook formulas are
/// undefined at Nyquist).
pub const NYQUIST_GUARD: f64 = 0.49;

/// Normalized coefficients `(b0, b1, b2, a1, a2)` with `a0 = 1`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Coefficients {
    pub b0: f64,
    pub b1: f64,
    pub b2: f64,
    pub a1: f64,
    pub a2: f64,
}

/// The cookbook coefficients, formula for formula as `audio_dsp.biquad`.
pub fn coefficients(kind: BandKind, freq: f64, gain_db: f64, q: f64, rate: f64) -> Coefficients {
    let freq = freq.min(NYQUIST_GUARD * rate);
    let w0 = 2.0 * std::f64::consts::PI * freq / rate;
    let (cosw, sinw) = (w0.cos(), w0.sin());
    let alpha = sinw / (2.0 * q);
    let amp = 10f64.powf(gain_db / 40.0);
    let (b, a) = match kind {
        BandKind::LowPass => {
            ([(1.0 - cosw) / 2.0, 1.0 - cosw, (1.0 - cosw) / 2.0], [1.0 + alpha, -2.0 * cosw, 1.0 - alpha])
        }
        BandKind::HighPass => {
            ([(1.0 + cosw) / 2.0, -(1.0 + cosw), (1.0 + cosw) / 2.0], [1.0 + alpha, -2.0 * cosw, 1.0 - alpha])
        }
        BandKind::Peak => {
            ([1.0 + alpha * amp, -2.0 * cosw, 1.0 - alpha * amp], [1.0 + alpha / amp, -2.0 * cosw, 1.0 - alpha / amp])
        }
        BandKind::LowShelf => {
            let root = 2.0 * amp.sqrt() * alpha;
            (
                [
                    amp * ((amp + 1.0) - (amp - 1.0) * cosw + root),
                    2.0 * amp * ((amp - 1.0) - (amp + 1.0) * cosw),
                    amp * ((amp + 1.0) - (amp - 1.0) * cosw - root),
                ],
                [
                    (amp + 1.0) + (amp - 1.0) * cosw + root,
                    -2.0 * ((amp - 1.0) + (amp + 1.0) * cosw),
                    (amp + 1.0) + (amp - 1.0) * cosw - root,
                ],
            )
        }
        BandKind::HighShelf => {
            let root = 2.0 * amp.sqrt() * alpha;
            (
                [
                    amp * ((amp + 1.0) + (amp - 1.0) * cosw + root),
                    -2.0 * amp * ((amp - 1.0) + (amp + 1.0) * cosw),
                    amp * ((amp + 1.0) + (amp - 1.0) * cosw - root),
                ],
                [
                    (amp + 1.0) - (amp - 1.0) * cosw + root,
                    2.0 * ((amp - 1.0) - (amp + 1.0) * cosw),
                    (amp + 1.0) - (amp - 1.0) * cosw - root,
                ],
            )
        }
    };
    Coefficients { b0: b[0] / a[0], b1: b[1] / a[0], b2: b[2] / a[0], a1: a[1] / a[0], a2: a[2] / a[0] }
}

/// `|H(e^jw)|` of a cascade in dB (`magnitude_db`).
pub fn magnitude_db(sections: &[Coefficients], freq: f64, rate: f64) -> f64 {
    let w = 2.0 * std::f64::consts::PI * freq / rate;
    let mut total = 1.0;
    for s in sections {
        let nr = s.b0 + s.b1 * w.cos() + s.b2 * (2.0 * w).cos();
        let ni = -s.b1 * w.sin() - s.b2 * (2.0 * w).sin();
        let dr = 1.0 + s.a1 * w.cos() + s.a2 * (2.0 * w).cos();
        let di = -s.a1 * w.sin() - s.a2 * (2.0 * w).sin();
        total *= nr.hypot(ni) / dr.hypot(di);
    }
    20.0 * f64::max(total, 1e-30).log10()
}

/// One biquad's state for one channel: direct form I, as FFmpeg's `biquad_dbl`.
#[derive(Debug, Clone, Copy, Default)]
pub struct State {
    i1: f64,
    i2: f64,
    o1: f64,
    o2: f64,
}

impl State {
    /// The state of a filter that joins a running sound where `before` (the filter ahead of it in
    /// the chain, or the one it replaces) is: as if it had passed that sound unchanged so far.
    pub fn joining(before: &State) -> State {
        State { i1: before.o1, i2: before.o2, o1: before.o1, o2: before.o2 }
    }

    /// The state of a filter put ahead of the one at `after`.
    pub fn before(after: &State) -> State {
        State { i1: after.i1, i2: after.i2, o1: after.i1, o2: after.i2 }
    }

    /// One sample through `c`.
    #[inline]
    pub fn tick(&mut self, c: &Coefficients, x: f64) -> f64 {
        let y = x * c.b0 + self.i1 * c.b1 + self.i2 * c.b2 - self.o1 * c.a1 - self.o2 * c.a2;
        self.i2 = self.i1;
        self.i1 = x;
        self.o2 = self.o1;
        self.o1 = y;
        y
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peak_band_gain_at_centre() {
        let c = coefficients(BandKind::Peak, 1000.0, 6.0, 1.0, 48000.0);
        assert!((magnitude_db(&[c], 1000.0, 48000.0) - 6.0).abs() < 1e-9);
    }

    #[test]
    fn highpass_is_3db_down_at_corner_for_butterworth_q() {
        let c = coefficients(BandKind::HighPass, 100.0, 0.0, std::f64::consts::FRAC_1_SQRT_2, 48000.0);
        assert!((magnitude_db(&[c], 100.0, 48000.0) + 3.0103).abs() < 1e-3);
    }

    #[test]
    fn impulse_response_matches_the_transfer_function() {
        let c = coefficients(BandKind::LowShelf, 200.0, -9.0, 0.8, 48000.0);
        let mut s = State::default();
        // DC gain of a low shelf is its gain.
        let mut y = 0.0;
        for _ in 0..200000 {
            y = s.tick(&c, 1.0);
        }
        assert!((20.0 * y.log10() + 9.0).abs() < 1e-6, "{y}");
    }
}
