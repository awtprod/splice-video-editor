//! Exact media time: rational numbers and timestamps with integer rescaling.
//!
//! Nothing in the public API of this crate carries time as `f64` seconds. Frames carry their
//! presentation timestamp in the stream's own time base, positions are frame indices or
//! integer sample counts, and conversions between time bases round with integer arithmetic.
//!
//! # Stream time and project time
//!
//! [`Timestamp`] stays the decoder's truth: a presentation time exact in the stream's own time
//! base. The project's time is `splice_model::Time` (whole ticks of 1/282,240,000 s, re-exported
//! here as [`Time`]) and its rates are `splice_model::FrameRate` ([`FrameRate`]). They meet
//! through one explicit function per direction:
//!
//! * stream → project: [`Rational::to_time`] / [`Timestamp::to_time`] are **lossless**: they
//!   return the exact `Time` when the tick divides the value (every time base and rate Splice
//!   meets: 1/90,000, 1/15,360, 1/12,800, 1/1,000, 1/600, 1001/30000, 48 kHz samples ...) and an
//!   [`InexactTime`] carrying the exact rational and its nearest tick otherwise, so a caller
//!   cannot round without saying so. `to_time_nearest` is the rounding form, named.
//! * project → stream: [`Timestamp::from_time_floor`] (seeks: the frame shown at a time) and
//!   [`Timestamp::from_time_nearest`] (display) say their rounding in their names. Both are exact
//!   integer arithmetic.
//! * Rates: [`Rational::to_frame_rate`] and [`Rational::from_frame_rate`] are exact.
//!
//! The conversion points (`VideoFrame::{time, timestamp, duration_time}`,
//! `VideoInfo::{start, start_offset, frame_rate}`, `FrameIndex::{time_of, frame_at}`,
//! `VideoDecoder::seek_time`, `AudioDecoder::{open, seek_sample}`) each have a `Time` form:
//! `VideoFrame::model_time`, `VideoFrame::model_duration`, `VideoInfo::model_frame_rate`,
//! `VideoInfo::model_start_offset`, `FrameIndex::time_of_model`, `FrameIndex::frame_at_time`,
//! `VideoDecoder::seek_model_time`, `AudioDecoder::seek_time`.
//!
//! # Overflow
//!
//! Arithmetic on [`Rational`] is exact while the reduced result fits `i64 / i64`. The
//! `checked_*` methods return `None` beyond that. The operators (`+`, `-`, `*`) never panic: a
//! result that does not fit is rounded **to the nearest tick** (the project's resolution,
//! 3.5 ns) and a warning is logged once. (They used to halve numerator and denominator until the
//! value fit, an approximation that could drift without anyone knowing.) Only a time base with
//! an absurd denominator can reach it; decoder time bases are 32-bit.

use std::cmp::Ordering;
use std::fmt;

use serde::Serialize;

pub use splice_model::time::TICKS_PER_SECOND;
pub use splice_model::{FrameRate, Time};

/// A reduced fraction `num / den` with `den > 0`. Values are kept in lowest terms so that
/// equality is structural.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
pub struct Rational {
    pub num: i64,
    pub den: i64,
}

fn gcd(mut a: u128, mut b: u128) -> u128 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

/// Divides `n / d` rounding to the nearest integer, halves away from zero (FFmpeg's
/// `AV_ROUND_NEAR_INF`). `d` must be positive.
fn div_round(n: i128, d: i128) -> i128 {
    debug_assert!(d > 0);
    let half = d / 2;
    if n >= 0 { (n + half) / d } else { -((-n + half) / d) }
}

fn clamp_i64(v: i128) -> i64 {
    v.clamp(i64::MIN as i128, i64::MAX as i128) as i64
}

impl Rational {
    pub const ZERO: Rational = Rational { num: 0, den: 1 };
    pub const ONE: Rational = Rational { num: 1, den: 1 };

    /// `num / den`, reduced. Returns `None` if `den` is zero.
    pub fn new(num: i64, den: i64) -> Option<Rational> {
        Self::checked_reduce(num as i128, den as i128)
    }

    /// The reduced fraction, when it fits `i64 / i64`.
    fn checked_reduce(mut num: i128, mut den: i128) -> Option<Rational> {
        if den == 0 {
            return None;
        }
        if den < 0 {
            num = num.checked_neg()?;
            den = den.checked_neg()?;
        }
        let g = gcd(num.unsigned_abs(), den.unsigned_abs()).max(1) as i128;
        let (num, den) = (num / g, den / g);
        Some(Rational { num: i64::try_from(num).ok()?, den: i64::try_from(den).ok()? })
    }

    /// The reduced fraction; one that does not fit `i64 / i64` is rounded to the nearest tick
    /// (see the module documentation), with a warning logged once.
    fn reduce(num: i128, den: i128) -> Rational {
        if let Some(r) = Self::checked_reduce(num, den) {
            return r;
        }
        static WARNED: std::sync::Once = std::sync::Once::new();
        WARNED.call_once(|| {
            log::warn!("a time value overflowed 64 bits; rounded to the nearest tick (1/{TICKS_PER_SECOND} s)")
        });
        let (num, den) = if den < 0 { (-num, -den) } else { (num, den) };
        let ticks = div_round(num.saturating_mul(TICKS_PER_SECOND as i128), den.max(1));
        Self::checked_reduce(clamp_i64(ticks) as i128, TICKS_PER_SECOND as i128).unwrap_or(Rational::ZERO)
    }

    /// `self + o`, `None` when the exact result does not fit.
    pub fn checked_add(self, o: Rational) -> Option<Rational> {
        Self::checked_reduce(
            self.num as i128 * o.den as i128 + o.num as i128 * self.den as i128,
            self.den as i128 * o.den as i128,
        )
    }

    /// `self − o`, `None` when the exact result does not fit.
    pub fn checked_sub(self, o: Rational) -> Option<Rational> {
        self.checked_add(Rational { num: o.num.checked_neg()?, den: o.den })
    }

    /// `self × o`, `None` when the exact result does not fit.
    pub fn checked_mul(self, o: Rational) -> Option<Rational> {
        Self::checked_reduce(self.num as i128 * o.num as i128, self.den as i128 * o.den as i128)
    }

    /// This many seconds as an exact project [`Time`], or [`InexactTime`] (with the nearest tick)
    /// when the tick does not divide it. Lossless: `Ok` only when nothing is rounded.
    pub fn to_time(self) -> std::result::Result<Time, InexactTime> {
        let n = self.num as i128 * TICKS_PER_SECOND as i128;
        let d = self.den as i128;
        if n % d == 0
            && let Some(t) = i64::try_from(n / d).ok().and_then(Time::checked_from_ticks)
        {
            return Ok(t);
        }
        Err(InexactTime { exact: self, nearest: self.to_time_nearest() })
    }

    /// This many seconds rounded to the nearest tick (halves upwards); `None` out of `Time`'s
    /// range. The rounding form of [`Rational::to_time`].
    pub fn to_time_nearest(self) -> Option<Time> {
        Time::from_ratio_round(self.num as i128, self.den as i128)
    }

    /// A project time as exact rational seconds (always exact).
    pub fn from_time(t: Time) -> Rational {
        Self::reduce(t.ticks() as i128, TICKS_PER_SECOND as i128)
    }

    /// The rate as a project [`FrameRate`], exactly; `None` unless positive and both terms fit
    /// 32 bits.
    pub fn to_frame_rate(self) -> Option<FrameRate> {
        FrameRate::new(u32::try_from(self.num).ok()?, u32::try_from(self.den).ok()?)
    }

    /// A project rate as a rational, exactly.
    pub fn from_frame_rate(rate: FrameRate) -> Rational {
        Rational { num: rate.num() as i64, den: rate.den() as i64 }
    }

    /// An integer.
    pub fn from_int(v: i64) -> Rational {
        Rational { num: v, den: 1 }
    }

    pub fn is_zero(self) -> bool {
        self.num == 0
    }

    /// `self ÷ o`, `None` when `o` is zero.
    pub fn checked_div(self, o: Rational) -> Option<Rational> {
        if o.num == 0 {
            return None;
        }
        Some(Self::reduce(self.num as i128 * o.den as i128, self.den as i128 * o.num as i128))
    }

    pub fn recip(self) -> Option<Rational> {
        Rational::new(self.den, self.num)
    }

    /// `self × v`, rounded to the nearest integer (halves away from zero).
    pub fn mul_int_round(self, v: i64) -> i64 {
        clamp_i64(div_round(self.num as i128 * v as i128, self.den as i128))
    }

    /// `self × v`, rounded down.
    pub fn mul_int_floor(self, v: i64) -> i64 {
        clamp_i64((self.num as i128 * v as i128).div_euclid(self.den as i128))
    }

    /// The nearest `f64`. For UI and clock code only.
    pub fn to_f64(self) -> f64 {
        self.num as f64 / self.den as f64
    }

    /// The nearest rational with denominator `den` to an `f64` (UI input only).
    pub fn from_f64_with_den(v: f64, den: i64) -> Rational {
        Rational::new((v * den as f64).round() as i64, den).unwrap_or(Rational::ZERO)
    }

    /// From FFmpeg's `AVRational`; `None` for 0/0 or a zero denominator ("unknown").
    pub fn from_ff(r: ffmpeg_next::Rational) -> Option<Rational> {
        Rational::new(r.numerator() as i64, r.denominator() as i64)
    }
}

impl std::ops::Add for Rational {
    type Output = Rational;
    fn add(self, o: Rational) -> Rational {
        Rational::reduce(
            self.num as i128 * o.den as i128 + o.num as i128 * self.den as i128,
            self.den as i128 * o.den as i128,
        )
    }
}

impl std::ops::Sub for Rational {
    type Output = Rational;
    fn sub(self, o: Rational) -> Rational {
        self + Rational { num: -o.num, den: o.den }
    }
}

impl std::ops::Mul for Rational {
    type Output = Rational;
    fn mul(self, o: Rational) -> Rational {
        Rational::reduce(self.num as i128 * o.num as i128, self.den as i128 * o.den as i128)
    }
}

impl PartialOrd for Rational {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Rational {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.num as i128 * other.den as i128).cmp(&(other.num as i128 * self.den as i128))
    }
}

impl fmt::Display for Rational {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.num, self.den)
    }
}

/// A stream time that the project's tick cannot hold exactly (a time base like 1/11, or a
/// value out of range): the exact value and the nearest tick (`None` when out of range).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InexactTime {
    pub exact: Rational,
    pub nearest: Option<Time>,
}

impl fmt::Display for InexactTime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.nearest {
            Some(t) => write!(f, "{} s is not a whole number of ticks (nearest {t})", self.exact),
            None => write!(f, "{} s is out of the project's time range", self.exact),
        }
    }
}

impl std::error::Error for InexactTime {}

/// Rescales `v` from time base `from` to time base `to`, rounding to nearest (halves away
/// from zero), like `av_rescale_q_rnd(.., AV_ROUND_NEAR_INF)`.
pub fn rescale(v: i64, from: Rational, to: Rational) -> i64 {
    // v × from / to = v × from.num × to.den / (from.den × to.num)
    let n = v as i128 * from.num as i128 * to.den as i128;
    let d = from.den as i128 * to.num as i128;
    if d == 0 {
        return 0;
    }
    if d < 0 { clamp_i64(div_round(-n, -d)) } else { clamp_i64(div_round(n, d)) }
}

/// Like [`rescale`] but rounding down (towards −∞).
pub fn rescale_floor(v: i64, from: Rational, to: Rational) -> i64 {
    let n = v as i128 * from.num as i128 * to.den as i128;
    let d = from.den as i128 * to.num as i128;
    if d == 0 {
        return 0;
    }
    let (n, d) = if d < 0 { (-n, -d) } else { (n, d) };
    clamp_i64(n.div_euclid(d))
}

/// A presentation timestamp in a time base: the exact instant `pts × time_base` seconds on the
/// stream's clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
pub struct Timestamp {
    pub pts: i64,
    pub time_base: Rational,
}

impl Timestamp {
    pub fn new(pts: i64, time_base: Rational) -> Timestamp {
        Timestamp { pts, time_base }
    }

    /// The exact time in seconds.
    pub fn time(self) -> Rational {
        Rational::from_int(self.pts) * self.time_base
    }

    /// This instant in another time base, rounded to nearest.
    pub fn rescale(self, to: Rational) -> i64 {
        rescale(self.pts, self.time_base, to)
    }

    /// This instant as a sample index at `rate` Hz, rounded to nearest.
    pub fn to_samples(self, rate: u32) -> i64 {
        rescale(self.pts, self.time_base, Rational { num: 1, den: rate.max(1) as i64 })
    }

    /// `self − other` in seconds, exactly.
    pub fn since(self, other: Timestamp) -> Rational {
        self.time() - other.time()
    }

    /// Seconds as `f64`. For UI and clock code only.
    pub fn seconds(self) -> f64 {
        self.time().to_f64()
    }

    /// This instant (seconds on the stream's clock) as an exact project [`Time`]; see
    /// [`Rational::to_time`].
    pub fn to_time(self) -> std::result::Result<Time, InexactTime> {
        Rational::from_int(self.pts)
            .checked_mul(self.time_base)
            .map_or(Err(InexactTime { exact: self.time(), nearest: None }), Rational::to_time)
    }

    /// `self − origin` as an exact project [`Time`]; see [`Rational::to_time`].
    pub fn since_time(self, origin: Timestamp) -> std::result::Result<Time, InexactTime> {
        self.since(origin).to_time()
    }

    /// The last timestamp in `time_base` at or before `t` (a seek: the frame shown at `t`).
    pub fn from_time_floor(t: Time, time_base: Rational) -> Timestamp {
        Timestamp::new(rescale_floor(t.ticks(), Rational { num: 1, den: TICKS_PER_SECOND }, time_base), time_base)
    }

    /// The timestamp in `time_base` nearest to `t` (halves away from zero; display).
    pub fn from_time_nearest(t: Time, time_base: Rational) -> Timestamp {
        Timestamp::new(rescale(t.ticks(), Rational { num: 1, den: TICKS_PER_SECOND }, time_base), time_base)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(n: i64, d: i64) -> Rational {
        Rational::new(n, d).unwrap()
    }

    #[test]
    fn rationals_reduce_and_compare() {
        assert_eq!(r(2, 4), r(1, 2));
        assert_eq!(r(1, -2), r(-1, 2));
        assert!(r(1001, 30000) < r(1, 29));
        assert_eq!(r(1, 3) + r(1, 6), r(1, 2));
        assert_eq!(r(1001, 30000) * Rational::from_int(30), r(1001, 1000));
        assert!(Rational::new(1, 0).is_none());
    }

    #[test]
    fn rescale_rounds_to_nearest_with_integers() {
        // 29.97 fps frame 1 in a 1/600 time base: 20.02 -> 20.
        assert_eq!(rescale(1, r(1001, 30000), r(1, 600)), 20);
        // 90 kHz 3003 ticks -> 48 kHz samples: 1601.6 -> 1602.
        assert_eq!(rescale(3003, r(1, 90000), r(1, 48000)), 1602);
        assert_eq!(rescale(-3003, r(1, 90000), r(1, 48000)), -1602);
        assert_eq!(rescale_floor(3003, r(1, 90000), r(1, 48000)), 1601);
        assert_eq!(rescale_floor(-3003, r(1, 90000), r(1, 48000)), -1602);
        // Halves go away from zero.
        assert_eq!(rescale(1, r(1, 2), r(1, 1)), 1);
        assert_eq!(rescale(-1, r(1, 2), r(1, 1)), -1);
        // Large values (a day at 90 kHz) do not overflow.
        assert_eq!(rescale(86_400 * 90_000, r(1, 90000), r(1, 48000)), 86_400 * 48_000);
    }

    #[test]
    fn stream_times_convert_losslessly_into_project_time() {
        // Every time base Splice meets is exact in ticks.
        for (tb, pts) in [
            (r(1, 90000), 3003i64),
            (r(1, 15360), 512),
            (r(1, 12800), 1),
            (r(1, 1000), 1),
            (r(1, 600), 7),
            (r(1001, 30000), 1),
            (r(1, 48000), 1),
            (r(1, 44100), 1),
        ] {
            let ts = Timestamp::new(pts, tb);
            let t = ts.to_time().expect("exact");
            assert_eq!(Rational::from_time(t), ts.time(), "{tb}");
            // And back, both roundings agree on an exact value.
            assert_eq!(Timestamp::from_time_floor(t, tb), ts);
            assert_eq!(Timestamp::from_time_nearest(t, tb), ts);
        }
        // 1/11 s is not a whole number of ticks: the error says so and carries the nearest.
        let e = Timestamp::new(1, r(1, 11)).to_time().unwrap_err();
        assert_eq!(e.exact, r(1, 11));
        assert_eq!(e.nearest, Some(Time::from_ticks(25_658_182)));
        // Project → stream: floor for seeks, nearest for display.
        let t = Time::from_ticks(TICKS_PER_SECOND / 3); // 1/3 s
        assert_eq!(Timestamp::from_time_floor(t, r(1, 1000)).pts, 333);
        assert_eq!(Timestamp::from_time_nearest(Time::from_ticks(TICKS_PER_SECOND * 2 / 3), r(1, 1000)).pts, 667);
        assert_eq!(Timestamp::from_time_floor(-t, r(1, 1000)).pts, -334);
        // Rates.
        assert_eq!(r(30000, 1001).to_frame_rate(), Some(FrameRate::FPS_29_97));
        assert_eq!(Rational::from_frame_rate(FrameRate::FPS_23_976), r(24000, 1001));
        assert_eq!(r(-25, 1).to_frame_rate(), None);
    }

    #[test]
    fn overflow_is_checked_not_halved() {
        let big = r(i64::MAX, 1);
        assert_eq!(big.checked_add(Rational::ONE), None);
        assert_eq!(r(1, i64::MAX).checked_mul(r(1, 3)), None);
        // The operator rounds to the nearest tick instead of drifting by halving.
        let tiny = r(1, i64::MAX / 2) * r(1, 7);
        assert_eq!(tiny, Rational::ZERO);
        let third = r(i64::MAX / 3, i64::MAX) * r(1, 1);
        assert_eq!(third, r(i64::MAX / 3, i64::MAX));
        assert_eq!(Rational::new(i64::MIN, -1), None);
    }

    #[test]
    fn timestamps_convert_exactly() {
        let t = Timestamp::new(3600 * 90000 + 3003, r(1, 90000));
        assert_eq!(t.time(), r(3600 * 30000 + 1001, 30000));
        assert_eq!(t.to_samples(48000), 3600 * 48000 + 1602);
        let o = Timestamp::new(3600 * 90000, r(1, 90000));
        assert_eq!(t.since(o), r(1001, 30000));
    }
}
