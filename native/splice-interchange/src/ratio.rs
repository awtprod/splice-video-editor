//! Exact rationals of any size: the reference's `fractions.Fraction`.
//!
//! The reference turns Splice's float seconds into exact time with `Fraction(repr(x))` (the
//! shortest decimal that reads back as the float, not the float's binary value), rounds with
//! Python's `round` (half to even) or `math.floor(x + 1/2)` (half up), and converts back with
//! `float(Fraction)` (correctly rounded). The helpers here do the same, so a frame number the
//! reference computes is the frame number computed here.

use num_bigint::{BigInt, Sign};
use num_integer::Integer;
use num_rational::BigRational;
use num_traits::{One, Signed, ToPrimitive, Zero};

/// An exact rational number.
pub type Q = BigRational;

/// `n` as a rational.
pub fn q(n: i64) -> Q {
    Q::from_integer(BigInt::from(n))
}

/// `n / d` as a rational (`d` must not be zero).
pub fn qr(n: i64, d: i64) -> Q {
    Q::new(BigInt::from(n), BigInt::from(d))
}

/// A big integer as a rational.
pub fn qi(n: &BigInt) -> Q {
    Q::from_integer(n.clone())
}

/// `Fraction(repr(x))`: the shortest decimal that reads back as `x`, exactly. `None` for a
/// value that is not finite (Python raises there).
pub fn from_repr(x: f64) -> Option<Q> {
    if !x.is_finite() {
        return None;
    }
    if x == 0.0 {
        return Some(Q::zero());
    }
    // `{:e}` prints the shortest round-trip digits, as Python's repr does.
    let text = format!("{x:e}");
    parse_decimal(&text)
}

/// A decimal literal (`-12.5e-3`, `7`, `.5`) as an exact rational.
pub fn parse_decimal(text: &str) -> Option<Q> {
    let text = text.trim();
    let (negative, body) = match text.as_bytes().first()? {
        b'-' => (true, &text[1..]),
        b'+' => (false, &text[1..]),
        _ => (false, text),
    };
    let (mantissa, exponent) = match body.find(['e', 'E']) {
        Some(at) => (&body[..at], body[at + 1..].parse::<i64>().ok()?),
        None => (body, 0),
    };
    let (whole, fraction) = match mantissa.find('.') {
        Some(at) => (&mantissa[..at], &mantissa[at + 1..]),
        None => (mantissa, ""),
    };
    if whole.is_empty() && fraction.is_empty() {
        return None;
    }
    if !whole.bytes().chain(fraction.bytes()).all(|b| b.is_ascii_digit()) {
        return None;
    }
    // Bounded: a decimal exponent past these is no time or rate anything here reads.
    if !(-400..=400).contains(&exponent) || whole.len() + fraction.len() > 800 {
        return None;
    }
    let digits: BigInt = format!("{whole}{fraction}0").parse::<BigInt>().ok()? / 10;
    let scale = exponent - fraction.len() as i64;
    let mut value = qi(&digits);
    if scale >= 0 {
        value *= qi(&num_traits::pow(BigInt::from(10), scale as usize));
    } else {
        value /= qi(&num_traits::pow(BigInt::from(10), (-scale) as usize));
    }
    Some(if negative { -value } else { value })
}

/// The float a rational is nearest (Python's `float(Fraction)`): correctly rounded, ties to
/// even. Values beyond the float range are infinite.
pub fn to_f64(value: &Q) -> f64 {
    let negative = value.is_negative();
    let num = value.numer().abs();
    let den = value.denom().clone();
    if num.is_zero() {
        return if negative { -0.0 } else { 0.0 };
    }
    // An integer quotient of at least 55 bits: value = (quotient + remainder/den') * 2^shift.
    let shift = num.bits() as i64 - den.bits() as i64 - 56;
    let (quotient, remainder) =
        if shift >= 0 { num.div_rem(&(den << (shift as usize))) } else { (num << ((-shift) as usize)).div_rem(&den) };
    let top = quotient.bits() as i64 + shift - 1; // value in [2^top, 2^(top+1))
    if top > 1023 {
        return if negative { f64::NEG_INFINITY } else { f64::INFINITY };
    }
    // 53 significant bits for a normal float, fewer for a subnormal one.
    let keep = if top >= -1022 { 53 } else { top + 1075 };
    if keep <= 0 {
        // At most half the smallest subnormal: only above exactly half rounds up.
        let exactly_half =
            keep == 0 && remainder.is_zero() && quotient == (BigInt::one() << (quotient.bits() as usize - 1));
        let result = if keep == 0 && !exactly_half { f64::from_bits(1) } else { 0.0 };
        return if negative { -result } else { result };
    }
    let drop = quotient.bits() as i64 - keep;
    let mut mantissa = &quotient >> (drop as usize);
    let dropped = &quotient - (&mantissa << (drop as usize));
    let half = BigInt::one() << ((drop - 1) as usize);
    if dropped > half || (dropped == half && (!remainder.is_zero() || mantissa.is_odd())) {
        mantissa += 1;
    }
    let result = scale_pow2(mantissa.to_u64().unwrap_or(u64::MAX) as f64, shift + drop);
    if negative { -result } else { result }
}

fn scale_pow2(mut value: f64, mut exponent: i64) -> f64 {
    // Multiply in steps so neither factor overflows or underflows on the way.
    while exponent > 0 {
        let step = exponent.min(1000);
        value *= 2f64.powi(step as i32);
        exponent -= step;
        if value.is_infinite() {
            return value;
        }
    }
    while exponent < 0 {
        let step = (-exponent).min(1000);
        value /= 2f64.powi(step as i32);
        exponent += step;
    }
    value
}

/// `math.floor(value)`.
pub fn floor(value: &Q) -> BigInt {
    value.floor().to_integer()
}

/// `math.ceil(value)`.
pub fn ceil(value: &Q) -> BigInt {
    value.ceil().to_integer()
}

/// `math.floor(value + 1/2)`: nearest, halves up.
pub fn round_half_up(value: &Q) -> BigInt {
    floor(&(value + qr(1, 2)))
}

/// Python's `round(Fraction)`: nearest, halves to even.
pub fn round_half_even(value: &Q) -> BigInt {
    let down = floor(value);
    let rest = value - qi(&down);
    let half = qr(1, 2);
    if rest > half || (rest == half && down.is_odd()) { down + 1 } else { down }
}

/// Python's `int(Fraction)`: towards zero.
pub fn trunc(value: &Q) -> BigInt {
    value.trunc().to_integer()
}

/// An integer that fits, else `None`.
pub fn to_i64(value: &BigInt) -> Option<i64> {
    value.to_i64()
}

/// `int` as `i64`, saturating (callers bound the values first).
pub fn sat(value: &BigInt) -> i64 {
    value.to_i64().unwrap_or(if value.sign() == Sign::Minus { i64::MIN } else { i64::MAX })
}

/// A rational's `numerator/denominator` text (`rate_text` style without the `/1`).
pub fn text(value: &Q) -> String {
    if value.denom().is_one() { value.numer().to_string() } else { format!("{}/{}", value.numer(), value.denom()) }
}

/// The smallest of two rationals.
pub fn min(a: &Q, b: &Q) -> Q {
    if a <= b { a.clone() } else { b.clone() }
}

/// The largest of two rationals.
pub fn max(a: &Q, b: &Q) -> Q {
    if a >= b { a.clone() } else { b.clone() }
}

/// `Fraction.limit_denominator(max_denominator)`: the closest fraction with a denominator at
/// most `max_denominator` (Python's algorithm, ties to the smaller denominator's bound).
pub fn limit_denominator(value: &Q, max_denominator: i64) -> Q {
    let max_d = BigInt::from(max_denominator);
    if value.denom() <= &max_d {
        return value.clone();
    }
    let (mut p0, mut q0, mut p1, mut q1) = (BigInt::zero(), BigInt::one(), BigInt::one(), BigInt::zero());
    let (mut n, mut d) = (value.numer().clone(), value.denom().clone());
    loop {
        let a = n.div_floor(&d);
        let q2 = &q0 + &a * &q1;
        if q2 > max_d {
            break;
        }
        let p2 = &p0 + &a * &p1;
        p0 = p1;
        q0 = q1;
        p1 = p2;
        q1 = q2;
        let next = &n - &a * &d;
        n = d;
        d = next;
        if d.is_zero() {
            break;
        }
    }
    let k = (&max_d - &q0).div_floor(&q1);
    let bound1 = Q::new(&p0 + &k * &p1, &q0 + &k * &q1);
    let bound2 = Q::new(p1, q1);
    if (&bound2 - value).abs() <= (&bound1 - value).abs() { bound2 } else { bound1 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repr_is_the_shortest_decimal() {
        assert_eq!(from_repr(0.1).unwrap(), qr(1, 10));
        assert_eq!(from_repr(1001.0 / 24000.0).unwrap(), parse_decimal("0.04170833333333333").unwrap());
        assert_eq!(from_repr(-2.5e-7).unwrap(), qr(-25, 100_000_000));
        assert_eq!(from_repr(1e300).unwrap(), qi(&num_traits::pow(BigInt::from(10), 300)));
    }

    #[test]
    fn float_conversion_is_correctly_rounded() {
        for (n, d) in [(1i64, 3i64), (2, 3), (1001, 24000), (24000, 1001), (-7, 9), (1, 1 << 60), (123_456_789, 1000)] {
            assert_eq!(to_f64(&qr(n, d)), n as f64 / d as f64, "{n}/{d}");
        }
        assert_eq!(to_f64(&from_repr(0.1).unwrap()), 0.1);
        assert_eq!(to_f64(&from_repr(1e-310).unwrap()), 1e-310);
        assert_eq!(to_f64(&from_repr(5e-324).unwrap()), 5e-324);
        // ties to even: 2^53 + 1 lies halfway between 2^53 and 2^53 + 2
        assert_eq!(to_f64(&q((1 << 53) + 1)), (1u64 << 53) as f64);
        assert_eq!(to_f64(&q((1 << 53) + 3)), ((1u64 << 53) + 4) as f64);
    }

    #[test]
    fn rounding_matches_python() {
        assert_eq!(round_half_even(&qr(5, 2)), BigInt::from(2));
        assert_eq!(round_half_even(&qr(7, 2)), BigInt::from(4));
        assert_eq!(round_half_even(&qr(-5, 2)), BigInt::from(-2));
        assert_eq!(round_half_up(&qr(5, 2)), BigInt::from(3));
        assert_eq!(limit_denominator(&from_repr(0.3333333).unwrap(), 10000), qr(1, 3));
        assert_eq!(limit_denominator(&from_repr(2.0).unwrap(), 10000), q(2));
    }
}
