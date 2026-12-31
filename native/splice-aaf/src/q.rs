//! Exact fractions, as the reference computes with Python's `Fraction`.
//!
//! `Q` is a reduced `i128` fraction. The reference turns every float it reads into the exact
//! decimal of its shortest representation (`Fraction(repr(x))`); [`Q::from_f64`] does the same.
//! Sample positions, frame edges and levels in a turnover stay far inside `i128`; should an
//! operation still overflow (a float with dozens of decimals), both sides are first rounded to the
//! nearest 2⁻⁶⁰ and the operation retried, so nothing panics and the error stays below 10⁻¹⁸.

use std::cmp::Ordering;
use std::fmt;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Q {
    n: i128,
    d: i128,
}

fn gcd(mut a: i128, mut b: i128) -> i128 {
    a = a.abs();
    b = b.abs();
    while b != 0 {
        let t = a % b;
        a = b;
        b = t;
    }
    a
}

/// Floor division that rounds towards negative infinity, as Python's `//`.
fn floor_div(a: i128, b: i128) -> i128 {
    let q = a / b;
    if (a % b != 0) && ((a < 0) != (b < 0)) { q - 1 } else { q }
}

const COARSE: i128 = 1 << 60;

// Named methods, not the operator traits: these saturate instead of overflowing (see the module docs).
#[allow(clippy::should_implement_trait)]
impl Q {
    pub const ZERO: Q = Q { n: 0, d: 1 };
    pub const ONE: Q = Q { n: 1, d: 1 };
    pub const HALF: Q = Q { n: 1, d: 2 };

    /// `n / d`, reduced. `d` must not be zero (a zero denominator gives zero).
    pub fn new(n: i128, d: i128) -> Q {
        if d == 0 {
            return Q::ZERO;
        }
        let g = gcd(n, d).max(1);
        let (mut n, mut d) = (n / g, d / g);
        if d < 0 {
            n = -n;
            d = -d;
        }
        Q { n, d }
    }

    pub fn int(n: i64) -> Q {
        Q { n: n as i128, d: 1 }
    }

    pub fn numer(self) -> i128 {
        self.n
    }

    pub fn denom(self) -> i128 {
        self.d
    }

    /// The exact decimal of `x`'s shortest round-trip form (`Fraction(repr(x))`). Not finite: zero.
    pub fn from_f64(x: f64) -> Q {
        if !x.is_finite() {
            return Q::ZERO;
        }
        if x == 0.0 {
            return Q::ZERO;
        }
        // Rust prints the shortest round-trip digits without an exponent, as Python's repr
        // does up to 1e16 (the values are the same either way).
        let text = format!("{x}");
        Q::parse_decimal(&text).unwrap_or_else(|| Q::from_f64_binary(x))
    }

    /// `Fraction(x)`: the float's exact binary value (tiny magnitudes below 2⁻¹⁰⁰ are zero).
    pub fn from_f64_binary(x: f64) -> Q {
        if !x.is_finite() || x == 0.0 {
            return Q::ZERO;
        }
        let bits = x.to_bits();
        let sign = if bits >> 63 == 1 { -1 } else { 1 };
        let exponent = ((bits >> 52) & 0x7ff) as i32;
        let fraction = (bits & ((1u64 << 52) - 1)) as i128;
        let (mantissa, exp) =
            if exponent == 0 { (fraction, -1074) } else { (fraction | (1i128 << 52), exponent - 1075) };
        if exp >= 0 {
            if exp > 60 {
                return Q::new(sign * i64::MAX as i128, 1);
            }
            return Q::new(sign * (mantissa << exp), 1);
        }
        let shift = -exp;
        if shift > 120 {
            // keep the top bits: below 2^-68 relative it does not matter to any caller
            let drop = shift - 120;
            if drop >= 53 {
                return Q::ZERO;
            }
            return Q::new(sign * (mantissa >> drop), 1i128 << 120);
        }
        Q::new(sign * mantissa, 1i128 << shift)
    }

    fn parse_decimal(text: &str) -> Option<Q> {
        let (negative, body) = match text.strip_prefix('-') {
            Some(rest) => (true, rest),
            None => (false, text),
        };
        let (whole, frac) = body.split_once('.').unwrap_or((body, ""));
        if whole.len() > 30 || frac.len() > 30 || !whole.bytes().chain(frac.bytes()).all(|b| b.is_ascii_digit()) {
            return None;
        }
        let digits = format!("{whole}{frac}");
        let n: i128 = digits.parse().ok()?;
        let d = 10i128.checked_pow(frac.len() as u32)?;
        Some(Q::new(if negative { -n } else { n }, d))
    }

    fn coarse(self) -> Q {
        if self.d <= COARSE {
            return self;
        }
        // nearest multiple of 2^-60, computed without overflow: n / d * 2^60
        let whole = floor_div(self.n, self.d);
        let rest = self.n - whole * self.d; // 0 <= rest < d
        // rest * 2^60 / d without overflow: rest < d < 2^127; scale down d first
        let shift = 128 - (self.d.leading_zeros() as i32) - 63;
        let (r, dd) = if shift > 0 { (rest >> shift, self.d >> shift) } else { (rest, self.d) };
        let frac = (r * COARSE + dd / 2) / dd.max(1);
        Q::new(whole.saturating_mul(COARSE).saturating_add(frac), COARSE)
    }

    fn try_add(a: Q, b: Q) -> Option<Q> {
        let g = gcd(a.d, b.d);
        let da = a.d / g;
        let n = a.n.checked_mul(b.d / g)?.checked_add(b.n.checked_mul(da)?)?;
        Some(Q::new(n, da.checked_mul(b.d)?))
    }

    fn try_mul(a: Q, b: Q) -> Option<Q> {
        let g1 = gcd(a.n, b.d).max(1);
        let g2 = gcd(b.n, a.d).max(1);
        let n = (a.n / g1).checked_mul(b.n / g2)?;
        let d = (a.d / g2).checked_mul(b.d / g1)?;
        Some(Q::new(n, d))
    }

    pub fn add(self, other: Q) -> Q {
        Q::try_add(self, other)
            .or_else(|| Q::try_add(self.coarse(), other.coarse()))
            .unwrap_or_else(|| Q::new(i64::MAX as i128, 1))
    }

    pub fn sub(self, other: Q) -> Q {
        self.add(Q { n: -other.n, d: other.d })
    }

    pub fn mul(self, other: Q) -> Q {
        Q::try_mul(self, other)
            .or_else(|| Q::try_mul(self.coarse(), other.coarse()))
            .unwrap_or_else(|| Q::new(i64::MAX as i128, 1))
    }

    /// `self / other`; division by zero gives zero.
    pub fn div(self, other: Q) -> Q {
        if other.n == 0 {
            return Q::ZERO;
        }
        self.mul(Q::new(other.d, other.n))
    }

    pub fn neg(self) -> Q {
        Q { n: -self.n, d: self.d }
    }

    pub fn abs(self) -> Q {
        Q { n: self.n.abs(), d: self.d }
    }

    /// `math.floor`.
    pub fn floor(self) -> i128 {
        floor_div(self.n, self.d)
    }

    /// `math.ceil`.
    pub fn ceil(self) -> i128 {
        -floor_div(-self.n, self.d)
    }

    /// `math.floor(self + 1/2)`: nearest, halves up.
    pub fn round_half_up(self) -> i128 {
        self.add(Q::HALF).floor()
    }

    /// Python's `round()` of a Fraction: nearest, halves to even.
    pub fn round_half_even(self) -> i128 {
        let floor = self.floor();
        let rest = self.sub(Q::new(floor, 1));
        match rest.cmp(&Q::HALF) {
            Ordering::Less => floor,
            Ordering::Greater => floor + 1,
            Ordering::Equal => {
                if floor % 2 == 0 {
                    floor
                } else {
                    floor + 1
                }
            }
        }
    }

    pub fn to_f64(self) -> f64 {
        self.n as f64 / self.d as f64
    }

    /// Python's `Fraction.limit_denominator(max)` (3.12 and later).
    pub fn limit_denominator(self, max: i128) -> Q {
        if self.d <= max {
            return self;
        }
        let (mut p0, mut q0, mut p1, mut q1) = (0i128, 1i128, 1i128, 0i128);
        let (mut n, mut d) = (self.n, self.d);
        loop {
            let a = floor_div(n, d);
            let q2 = q0 + a * q1;
            if q2 > max {
                break;
            }
            let (np1, nq1) = (p0 + a * p1, q2);
            p0 = p1;
            q0 = q1;
            p1 = np1;
            q1 = nq1;
            let nd = n - a * d;
            n = d;
            d = nd;
        }
        let k = floor_div(max - q0, q1);
        let closer_to_p1 = match d.checked_mul(2).and_then(|v| v.checked_mul(q0 + k * q1)) {
            Some(lhs) => lhs <= self.d,
            None => false,
        };
        if closer_to_p1 { Q::new(p1, q1) } else { Q::new(p0 + k * p1, q0 + k * q1) }
    }

    pub fn is_integer(self) -> bool {
        self.d == 1
    }

    pub fn min(self, other: Q) -> Q {
        if self <= other { self } else { other }
    }

    pub fn max(self, other: Q) -> Q {
        if self >= other { self } else { other }
    }
}

impl Ord for Q {
    fn cmp(&self, other: &Q) -> Ordering {
        match (self.n.checked_mul(other.d), other.n.checked_mul(self.d)) {
            (Some(a), Some(b)) => a.cmp(&b),
            _ => {
                let (a, b) = (self.coarse(), other.coarse());
                match (a.n.checked_mul(b.d), b.n.checked_mul(a.d)) {
                    (Some(x), Some(y)) => x.cmp(&y),
                    _ => self.to_f64().partial_cmp(&other.to_f64()).unwrap_or(Ordering::Equal),
                }
            }
        }
    }
}

impl PartialOrd for Q {
    fn partial_cmp(&self, other: &Q) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Debug for Q {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.d == 1 { write!(f, "{}", self.n) } else { write!(f, "{}/{}", self.n, self.d) }
    }
}

impl fmt::Display for Q {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self, f)
    }
}

impl From<i64> for Q {
    fn from(n: i64) -> Q {
        Q::int(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decimals_are_exact() {
        assert_eq!(Q::from_f64(2.123457), Q::new(2123457, 1000000));
        assert_eq!(Q::from_f64(0.1), Q::new(1, 10));
        assert_eq!(Q::from_f64(-1.5), Q::new(-3, 2));
        assert_eq!(Q::from_f64(1e-7), Q::new(1, 10_000_000));
    }

    #[test]
    fn rounding_matches_python() {
        assert_eq!(Q::new(5, 2).round_half_even(), 2);
        assert_eq!(Q::new(7, 2).round_half_even(), 4);
        assert_eq!(Q::new(-5, 2).round_half_even(), -2);
        assert_eq!(Q::new(5, 2).round_half_up(), 3);
        assert_eq!(Q::new(-7, 3).floor(), -3);
        assert_eq!(Q::new(-7, 3).ceil(), -2);
    }

    #[test]
    fn limit_denominator_matches_python() {
        // Fraction(0.7).limit_denominator(100000) == 7/10; Fraction(1/3) -> 1/3
        assert_eq!(Q::from_f64_binary(0.7).limit_denominator(100000), Q::new(7, 10));
        assert_eq!(Q::from_f64_binary(1.0 / 3.0).limit_denominator(100000), Q::new(1, 3));
        assert_eq!(Q::from_f64_binary(std::f64::consts::PI).limit_denominator(1000), Q::new(355, 113));
        assert_eq!(Q::from_f64_binary(1e-20).limit_denominator(100000), Q::ZERO);
    }

    #[test]
    fn overflow_degrades_instead_of_panicking() {
        let a = Q::new((1i128 << 100) + 7, (1i128 << 100) + 1);
        let b = Q::new((1i128 << 100) + 5, (1i128 << 100) + 3);
        let s = a.add(b);
        assert!((s.to_f64() - 2.0).abs() < 1e-12, "{s:?}");
        let _ = a.mul(b).cmp(&b);
    }
}
