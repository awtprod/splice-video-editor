//! Exact media time: rational numbers and timestamps with integer rescaling.
//!
//! Nothing in the public API of this crate carries time as `f64` seconds. Frames carry their
//! presentation timestamp in the stream's own time base, positions are frame indices or
//! integer sample counts, and conversions between time bases round with integer arithmetic.
//!
//! `splice-model` will own the project-wide exact `Time` type. Until it exists this crate keeps
//! this small local [`Rational`]; when it lands, `Rational` and [`Timestamp`] should become (or
//! convert losslessly into) that type, and [`Timestamp::seconds`] / [`Rational::to_f64`] stay
//! the only ways out to floating point (UI and clock code only).

use std::cmp::Ordering;
use std::fmt;

use serde::Serialize;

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
        if den == 0 {
            return None;
        }
        Some(Self::reduce(num as i128, den as i128))
    }

    fn reduce(mut num: i128, mut den: i128) -> Rational {
        if den < 0 {
            num = -num;
            den = -den;
        }
        let g = gcd(num.unsigned_abs(), den.unsigned_abs()).max(1) as i128;
        let (mut num, mut den) = (num / g, den / g);
        // Keep it representable: if a product overflowed i64 after reduction, approximate by
        // scaling both down (only reachable with absurd time bases).
        while num.abs() > i64::MAX as i128 || den > i64::MAX as i128 {
            num /= 2;
            den = (den / 2).max(1);
        }
        Rational { num: num as i64, den: den as i64 }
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
    fn timestamps_convert_exactly() {
        let t = Timestamp::new(3600 * 90000 + 3003, r(1, 90000));
        assert_eq!(t.time(), r(3600 * 30000 + 1001, 30000));
        assert_eq!(t.to_samples(48000), 3600 * 48000 + 1602);
        let o = Timestamp::new(3600 * 90000, r(1, 90000));
        assert_eq!(t.since(o), r(1001, 30000));
    }
}
