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
    // Quotient and remainder first: adding half the divisor could overflow.
    let (q, r) = (n / d, n % d);
    if r.unsigned_abs() >= d.unsigned_abs() - r.unsigned_abs() { if n >= 0 { q + 1 } else { q - 1 } } else { q }
}

/// `num × TICKS_PER_SECOND / den` in ticks, rounded to nearest (halves away from zero),
/// exactly (256-bit product), clamped to `i64`'s range without changing sign. `den != 0`.
fn ticks_wide(num: i128, den: i128) -> i64 {
    if num == 0 || den == 0 {
        return 0;
    }
    let negative = (num < 0) != (den < 0);
    let (hi, lo) = mul_wide(num.unsigned_abs(), TICKS_PER_SECOND as u128);
    let d = den.unsigned_abs();
    let ((qh, ql), r) = div_wide(hi, lo, d);
    let mut q = if qh != 0 { u128::MAX } else { ql };
    if r >= d - r && q != u128::MAX {
        q += 1;
    }
    let limit = if negative { i64::MIN.unsigned_abs() as u128 } else { i64::MAX as u128 };
    let q = q.min(limit);
    if negative { (q as i128).wrapping_neg() as i64 } else { q as i64 }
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
        let ticks = ticks_wide(num, den);
        Self::checked_reduce(ticks as i128, TICKS_PER_SECOND as i128).unwrap_or(Rational::ZERO)
    }

    /// `self ± o` when it does not fit exactly: each term to the nearest tick, then summed
    /// (saturating at `Time`'s range), with the module's one-time warning.
    fn rounded_sum(self, o: Rational, subtract: bool) -> Rational {
        // Each term in ticks, unclamped (|num| × TICKS_PER_SECOND fits i128), summed, then
        // clamped once: within a tick of the exact sum, saturating on the right side.
        let ticks = |r: Rational| div_round(r.num as i128 * TICKS_PER_SECOND as i128, r.den as i128);
        let (a, b) = (ticks(self), ticks(o));
        let sum = if subtract { a - b } else { a + b };
        Self::checked_reduce(sum.clamp(i64::MIN as i128, i64::MAX as i128), TICKS_PER_SECOND as i128)
            .unwrap_or(Rational::ZERO)
    }

    /// The unreduced `self ± o` in `i128` (`None` only past `i128`, which reduction may bring
    /// back into range): no operand is negated, so `i64::MIN` operands are fine.
    fn sum_parts(self, o: Rational, subtract: bool) -> Option<(i128, i128)> {
        let a = self.num as i128 * o.den as i128;
        let b = o.num as i128 * self.den as i128;
        let num = if subtract { a.checked_sub(b)? } else { a.checked_add(b)? };
        Some((num, self.den as i128 * o.den as i128))
    }

    /// `self + o`, `None` when the exact result does not fit.
    pub fn checked_add(self, o: Rational) -> Option<Rational> {
        let (n, d) = self.sum_parts(o, false)?;
        Self::checked_reduce(n, d)
    }

    /// `self − o`, `None` when the exact result does not fit (`MIN − MIN` is 0).
    pub fn checked_sub(self, o: Rational) -> Option<Rational> {
        let (n, d) = self.sum_parts(o, true)?;
        Self::checked_reduce(n, d)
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
        self.checked_add(o).unwrap_or_else(|| self.rounded_sum(o, false))
    }
}

impl std::ops::Sub for Rational {
    type Output = Rational;
    fn sub(self, o: Rational) -> Rational {
        self.checked_sub(o).unwrap_or_else(|| self.rounded_sum(o, true))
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

/// `|a| × |b|` as a 256-bit number (high, low).
fn mul_wide(a: u128, b: u128) -> (u128, u128) {
    let (a1, a0) = (a >> 64, a & u64::MAX as u128);
    let (b1, b0) = (b >> 64, b & u64::MAX as u128);
    let (p00, p01, p10, p11) = (a0 * b0, a0 * b1, a1 * b0, a1 * b1);
    let mid = (p00 >> 64) + (p01 & u64::MAX as u128) + (p10 & u64::MAX as u128);
    let lo = (p00 & u64::MAX as u128) | (mid << 64);
    let hi = p11 + (p01 >> 64) + (p10 >> 64) + (mid >> 64);
    (hi, lo)
}

/// `(hi, lo) / d` and the remainder, for `d > 0` (bit by bit; only the rare wide case uses it).
fn div_wide(hi: u128, lo: u128, d: u128) -> ((u128, u128), u128) {
    let (mut qh, mut ql, mut r) = (0u128, 0u128, 0u128);
    for i in (0..256).rev() {
        let bit = if i >= 128 { (hi >> (i - 128)) & 1 } else { (lo >> i) & 1 };
        let carry = r >> 127;
        r = (r << 1) | bit;
        if carry == 1 || r >= d {
            r = r.wrapping_sub(d);
            if i >= 128 {
                qh |= 1 << (i - 128);
            } else {
                ql |= 1 << i;
            }
        }
    }
    ((qh, ql), r)
}

#[derive(Clone, Copy, PartialEq)]
enum Round {
    Nearest,
    Floor,
}

/// `v × from / to` exactly in 256 bits, rounded as asked, clamped to `i64`. Never panics.
fn rescale_with(v: i64, from: Rational, to: Rational, round: Round) -> i64 {
    // v × from / to = v × from.num × to.den / (from.den × to.num)
    let d = from.den as i128 * to.num as i128;
    if d == 0 {
        return 0;
    }
    let negative = (v < 0) ^ (from.num < 0) ^ (to.den < 0) ^ (d < 0);
    let m1 = v.unsigned_abs() as u128 * from.num.unsigned_abs() as u128;
    let (hi, lo) = mul_wide(m1, to.den.unsigned_abs() as u128);
    let ud = d.unsigned_abs();
    let ((qh, ql), r) = div_wide(hi, lo, ud);
    if v == 0 || (hi == 0 && lo == 0) {
        return 0;
    }
    // The magnitude, saturated past i64.
    let limit = if negative { i64::MIN.unsigned_abs() as u128 } else { i64::MAX as u128 };
    let mut q = if qh != 0 { u128::MAX } else { ql };
    let up = match round {
        Round::Nearest => r >= ud - r,
        Round::Floor => negative && r != 0,
    };
    if up && q != u128::MAX {
        q += 1;
    }
    let q = q.min(limit);
    if negative { (q as i128).wrapping_neg() as i64 } else { q as i64 }
}

/// Rescales `v` from time base `from` to time base `to`, rounding to nearest (halves away
/// from zero), like `av_rescale_q_rnd(.., AV_ROUND_NEAR_INF)`. Exact for every input (256-bit
/// intermediate); results beyond `i64` saturate.
pub fn rescale(v: i64, from: Rational, to: Rational) -> i64 {
    rescale_with(v, from, to, Round::Nearest)
}

/// Like [`rescale`] but rounding down (towards −∞).
pub fn rescale_floor(v: i64, from: Rational, to: Rational) -> i64 {
    rescale_with(v, from, to, Round::Floor)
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

    /// `self − origin` as an exact project [`Time`]; see [`Rational::to_time`]. Exactness is
    /// decided on the exact difference, never on a rounded one: in one time base the difference
    /// of the timestamps is converted; across time bases each instant must be exact.
    pub fn since_time(self, origin: Timestamp) -> std::result::Result<Time, InexactTime> {
        if self.time_base == origin.time_base {
            let delta = self.pts as i128 - origin.pts as i128;
            let tb = self.time_base;
            let n = delta * tb.num as i128;
            let exact = Rational::checked_reduce(n, tb.den as i128);
            let ticks_num = n.checked_mul(TICKS_PER_SECOND as i128);
            let inexact = |nearest| InexactTime { exact: exact.unwrap_or_else(|| self.since(origin)), nearest };
            let Some(tn) = ticks_num else { return Err(inexact(None)) };
            let d = tb.den as i128;
            if d != 0 && tn % d == 0 {
                return i64::try_from(tn / d).ok().and_then(Time::checked_from_ticks).ok_or_else(|| inexact(None));
            }
            let nearest =
                if d > 0 { i64::try_from(div_round(tn, d)).ok().and_then(Time::checked_from_ticks) } else { None };
            return Err(inexact(nearest));
        }
        // Across time bases: the exact interval (pa·na·db − pb·nb·da) / (da·db) when it fits
        // 128 bits, so two equal instants an off-tick base apart are still an exact zero.
        let (ta, tb) = (self.time_base, origin.time_base);
        let exact = (|| {
            let a = (self.pts as i128).checked_mul(ta.num as i128)?.checked_mul(tb.den as i128)?;
            let b = (origin.pts as i128).checked_mul(tb.num as i128)?.checked_mul(ta.den as i128)?;
            let n = a.checked_sub(b)?;
            let d = (ta.den as i128).checked_mul(tb.den as i128)?;
            let tn = n.checked_mul(TICKS_PER_SECOND as i128)?;
            Some((tn, d))
        })();
        if let Some((tn, d)) = exact
            && d > 0
        {
            if tn % d == 0 {
                return i64::try_from(tn / d)
                    .ok()
                    .and_then(Time::checked_from_ticks)
                    .ok_or(InexactTime { exact: self.since(origin), nearest: None });
            }
            let nearest = i64::try_from(div_round(tn, d)).ok().and_then(Time::checked_from_ticks);
            return Err(InexactTime { exact: self.since(origin), nearest });
        }
        match (self.to_time(), origin.to_time()) {
            (Ok(a), Ok(b)) => a.checked_sub(b).ok_or(InexactTime { exact: self.since(origin), nearest: None }),
            (a, b) => {
                let near = |r: std::result::Result<Time, InexactTime>| r.map_or_else(|e| e.nearest, Some);
                let nearest = near(a).zip(near(b)).and_then(|(a, b)| a.checked_sub(b));
                Err(InexactTime { exact: self.since(origin), nearest })
            }
        }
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
    fn extreme_operands_neither_panic_nor_flip_sign() {
        let min = Rational::from_int(i64::MIN);
        assert_eq!(min.checked_sub(min), Some(Rational::ZERO));
        assert_eq!(min - min, Rational::ZERO);
        assert_eq!(min.checked_add(min), None);
        let max = Rational::from_int(i64::MAX);
        // 4 × MAX / (1/MAX) is far past i64: saturates, positive.
        assert_eq!(rescale(4, max, r(1, i64::MAX)), i64::MAX);
        assert_eq!(rescale(-4, max, r(1, i64::MAX)), i64::MIN);
        assert_eq!(rescale_floor(4, max, r(1, i64::MAX)), i64::MAX);
        // Wide but in range: 2^62 × (2^62/3) / (2^62) = 2^62/3, exactly rounded.
        let big = 1i64 << 62;
        assert_eq!(
            rescale(big, r(big, 3), r(big, 1)),
            (big as i128 / 3 + if (big as i128 % 3) * 2 >= 3 { 1 } else { 0 }) as i64
        );
        assert_eq!(rescale_floor(-7, r(1, 2), r(1, 1)), -4);
        assert_eq!(rescale(-7, r(1, 2), r(1, 1)), -4);
        assert_eq!(rescale(7, r(1, 2), r(1, 1)), 4);
    }

    /// An independent arbitrary-precision oracle (base 2^32 limbs, schoolbook multiply,
    /// shift-subtract division) for the operator tests.
    #[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
    struct Big(Vec<u32>); // little-endian magnitude, no trailing zeros

    impl Big {
        fn from(mut v: u128) -> Big {
            let mut d = Vec::new();
            while v > 0 {
                d.push(v as u32);
                v >>= 32;
            }
            Big(d)
        }
        fn is_zero(&self) -> bool {
            self.0.is_empty()
        }
        fn trim(mut self) -> Big {
            while self.0.last() == Some(&0) {
                self.0.pop();
            }
            self
        }
        fn mul(&self, o: &Big) -> Big {
            let mut r = vec![0u64; self.0.len() + o.0.len() + 1];
            for (i, &a) in self.0.iter().enumerate() {
                let mut carry = 0u64;
                for (j, &b) in o.0.iter().enumerate() {
                    let t = r[i + j] + a as u64 * b as u64 + carry;
                    r[i + j] = t & 0xffff_ffff;
                    carry = t >> 32;
                }
                let mut k = i + o.0.len();
                while carry > 0 {
                    let t = r[k] + carry;
                    r[k] = t & 0xffff_ffff;
                    carry = t >> 32;
                    k += 1;
                }
            }
            Big(r.into_iter().map(|v| v as u32).collect()).trim()
        }
        fn cmp_mag(&self, o: &Big) -> std::cmp::Ordering {
            self.0.len().cmp(&o.0.len()).then_with(|| self.0.iter().rev().cmp(o.0.iter().rev()))
        }
        fn sub(&self, o: &Big) -> Big {
            let mut r = self.0.clone();
            let mut borrow = 0i64;
            for (i, x) in r.iter_mut().enumerate() {
                let t = *x as i64 - o.0.get(i).copied().unwrap_or(0) as i64 - borrow;
                borrow = (t < 0) as i64;
                *x = t.rem_euclid(1 << 32) as u32;
            }
            Big(r).trim()
        }
        fn shl1(&self, bit: u32) -> Big {
            let mut r = Vec::with_capacity(self.0.len() + 1);
            let mut carry = bit;
            for &x in &self.0 {
                r.push((x << 1) | carry);
                carry = x >> 31;
            }
            r.push(carry);
            Big(r).trim()
        }
        fn bits(&self) -> usize {
            self.0.len() * 32
        }
        fn bit(&self, i: usize) -> u32 {
            (self.0.get(i / 32).copied().unwrap_or(0) >> (i % 32)) & 1
        }
        /// (quotient, remainder) by shift-subtract.
        fn divmod(&self, d: &Big) -> (Big, Big) {
            let mut q = vec![0u32; self.0.len().max(1)];
            let mut r = Big(vec![]);
            for i in (0..self.bits()).rev() {
                r = r.shl1(self.bit(i));
                if r.cmp_mag(d) != std::cmp::Ordering::Less {
                    r = r.sub(d);
                    q[i / 32] |= 1 << (i % 32);
                }
            }
            (Big(q).trim(), r)
        }
        fn to_u128(&self) -> Option<u128> {
            (self.0.len() <= 4).then(|| self.0.iter().rev().fold(0u128, |a, &x| (a << 32) | x as u128))
        }
    }

    /// The operator's promised result for the exact value n/d (signs separate): the reduced
    /// fraction when it fits i64, else the nearest tick (halves away from zero), saturated.
    fn oracle(negative: bool, n: &Big, d: &Big) -> Rational {
        if n.is_zero() {
            return Rational::ZERO;
        }
        // Reduce by Euclid on the oracle's own numbers.
        let (mut a, mut b) = (n.clone(), d.clone());
        while !b.is_zero() {
            let r = a.divmod(&b).1;
            a = b;
            b = r;
        }
        let (rn, rd) = (n.divmod(&a).0, d.divmod(&a).0);
        if let (Some(x), Some(y)) = (rn.to_u128(), rd.to_u128()) {
            let limit = if negative { i64::MIN.unsigned_abs() as u128 } else { i64::MAX as u128 };
            if x <= limit && y <= i64::MAX as u128 {
                let x = if negative { (x as i128).wrapping_neg() as i64 } else { x as i64 };
                return Rational { num: x, den: y as i64 };
            }
        }
        let scaled = n.mul(&Big::from(TICKS_PER_SECOND as u128));
        let (q, r) = scaled.divmod(d);
        let up = r.shl1(0).cmp_mag(d) != std::cmp::Ordering::Less;
        let q = q.to_u128().unwrap_or(u128::MAX).saturating_add(up as u128);
        let limit = if negative { i64::MIN.unsigned_abs() as u128 } else { i64::MAX as u128 };
        let q = q.min(limit);
        let ticks = if negative { (q as i128).wrapping_neg() } else { q as i128 };
        Rational::checked_reduce(ticks, TICKS_PER_SECOND as i128).unwrap()
    }

    #[test]
    fn operators_match_a_big_integer_oracle_and_never_flip_sign() {
        let m = i64::MAX;
        let x = Rational::new(m, m - 1).unwrap();
        // The review's case: x × x is just over one second.
        assert_eq!(x * x, Rational::ONE);
        let mut rng = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };
        let edges = [1, 2, 3, 1001, 30000, 90000, i64::MAX / 3, i64::MAX - 1, i64::MAX];
        let pick = |next: &mut dyn FnMut() -> u64| -> i64 {
            let v = match next() % 4 {
                0 => edges[(next() % edges.len() as u64) as usize],
                1 => (next() >> 1) as i64,
                2 => (next() >> 33) as i64 + 1,
                _ => (next() % 100_000) as i64 + 1,
            };
            v.max(1)
        };
        for _ in 0..4000 {
            let (an, ad, bn, bd) = (pick(&mut next), pick(&mut next), pick(&mut next), pick(&mut next));
            let sa = next() % 2 == 0;
            let sb = next() % 2 == 0;
            let a = Rational::new(if sa { -an } else { an }, ad).unwrap();
            let b = Rational::new(if sb { -bn } else { bn }, bd).unwrap();
            let mag = |r: Rational| Big::from(r.num.unsigned_abs() as u128);
            let den = |r: Rational| Big::from(r.den as u128);
            // a × b and a ÷ b
            let neg = (a.num < 0) != (b.num < 0);
            assert_eq!(a * b, oracle(neg, &mag(a).mul(&mag(b)), &den(a).mul(&den(b))), "{a} × {b}");
            if let Some(q) = a.checked_div(b) {
                assert_eq!(q, oracle(neg, &mag(a).mul(&den(b)), &den(a).mul(&mag(b))), "{a} ÷ {b}");
            }
            // a ± b: signs of the cross terms decide.
            for subtract in [false, true] {
                let l = mag(a).mul(&den(b));
                let mut rn_neg = b.num < 0;
                if subtract {
                    rn_neg = !rn_neg;
                }
                let r = mag(b).mul(&den(a));
                let (neg, n) = match ((a.num < 0), rn_neg) {
                    (x, y) if x == y => (x, {
                        // l + r
                        let mut s = l.clone();
                        let mut carry = 0u64;
                        let len = s.0.len().max(r.0.len());
                        s.0.resize(len, 0);
                        for (i, limb) in s.0.iter_mut().enumerate() {
                            let t = *limb as u64 + r.0.get(i).copied().unwrap_or(0) as u64 + carry;
                            *limb = t as u32;
                            carry = t >> 32;
                        }
                        if carry > 0 {
                            s.0.push(carry as u32);
                        }
                        s
                    }),
                    (x, _) => {
                        if l.cmp_mag(&r) != std::cmp::Ordering::Less {
                            (x, l.sub(&r))
                        } else {
                            (!x, r.sub(&l))
                        }
                    }
                };
                let d = den(a).mul(&den(b));
                let got = if subtract { a - b } else { a + b };
                let exact = oracle(neg, &n, &d);
                if exact.den == TICKS_PER_SECOND || got != exact {
                    // Past 64 bits the operator sums the two rounded terms: within a tick of the
                    // exact value, and never of the other sign.
                    let t = |r: Rational| ticks_wide(r.num as i128, r.den as i128) as i128;
                    assert!((t(got) - t(exact)).abs() <= 1, "{a} ± {b}: {got} vs {exact}");
                    assert!(!(got.num > 0 && exact.num < 0) && !(got.num < 0 && exact.num > 0), "sign: {a} ± {b}");
                }
            }
        }
    }

    #[test]
    fn since_time_decides_exactness_on_the_exact_difference() {
        // 1/11 s steps: neither instant is a whole tick, but 11 of them are a whole second.
        let a = Timestamp::new(22, r(1, 11));
        let b = Timestamp::new(11, r(1, 11));
        assert_eq!(a.since_time(b), Ok(Time::from_secs(1)));
        assert!(Timestamp::new(12, r(1, 11)).since_time(b).is_err());
        // Extreme pts in one time base: no overflow.
        let far = Timestamp::new(i64::MAX, r(1, 90000));
        let near = Timestamp::new(i64::MAX - 90000, r(1, 90000));
        assert_eq!(far.since_time(near), Ok(Time::from_secs(1)));
        // Across bases: one 1/11 s step and two 1/22 s steps are the same instant.
        assert_eq!(Timestamp::new(1, r(1, 11)).since_time(Timestamp::new(2, r(1, 22))), Ok(Time::ZERO));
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
