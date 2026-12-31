//! Database rows as the writer handles them (`dict` rows of `sqlite3` in the reference), and
//! the exact rationals the writer computes frame counts with (`fractions.Fraction`).

use std::cmp::Ordering;
use std::collections::BTreeMap;

pub use rusqlite::types::Value;

/// One row: column -> value.
pub type Row = BTreeMap<String, Value>;

/// The text of a column (`None` for NULL, missing or another type).
pub fn text<'a>(row: &'a Row, column: &str) -> Option<&'a str> {
    match row.get(column) {
        Some(Value::Text(s)) => Some(s),
        _ => None,
    }
}

/// Non-empty text (`_text`).
pub fn filled<'a>(row: &'a Row, column: &str) -> Option<&'a str> {
    text(row, column).filter(|s| !s.is_empty())
}

/// An integer column.
pub fn int(row: &Row, column: &str) -> Option<i64> {
    match row.get(column) {
        Some(Value::Integer(i)) => Some(*i),
        _ => None,
    }
}

/// A blob column.
pub fn blob<'a>(row: &'a Row, column: &str) -> Option<&'a [u8]> {
    match row.get(column) {
        Some(Value::Blob(b)) => Some(b),
        _ => None,
    }
}

/// Whether a column holds something other than NULL.
pub fn present(row: &Row, column: &str) -> bool {
    !matches!(row.get(column), None | Some(Value::Null))
}

/// A column's value, NULL when missing.
pub fn get<'a>(row: &'a Row, column: &str) -> &'a Value {
    static NULL: Value = Value::Null;
    row.get(column).unwrap_or(&NULL)
}

/// Python's `str()` of a value (ids are compared as text).
pub fn pystr(value: &Value) -> String {
    match value {
        Value::Null => "None".into(),
        Value::Integer(i) => i.to_string(),
        Value::Real(f) => crate::py::repr_f64(*f),
        Value::Text(s) => s.clone(),
        Value::Blob(b) => format!("b'{}'", String::from_utf8_lossy(b)),
    }
}

/// A text value.
pub fn t(s: impl Into<String>) -> Value {
    Value::Text(s.into())
}

/// A row from pairs.
pub fn row(pairs: Vec<(&str, Value)>) -> Row {
    pairs.into_iter().map(|(k, v)| (k.to_string(), v)).collect()
}

/// An exact rational (always normalized, positive denominator).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Frac {
    /// Numerator.
    pub n: i128,
    /// Denominator (> 0).
    pub d: i128,
}

fn gcd(mut a: i128, mut b: i128) -> i128 {
    a = a.abs();
    b = b.abs();
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a.max(1)
}

impl Frac {
    /// `n/d` (d != 0).
    pub fn new(n: i128, d: i128) -> Frac {
        let (n, d) = if d < 0 { (-n, -d) } else { (n, d) };
        let g = gcd(n, d);
        Frac { n: n / g, d: d / g }
    }

    /// A whole number.
    pub fn int(n: i128) -> Frac {
        Frac { n, d: 1 }
    }

    /// The nearest double.
    pub fn f64(self) -> f64 {
        self.n as f64 / self.d as f64
    }

    /// Product (reduced crosswise first, so the factors stay small).
    pub fn times(self, o: Frac) -> Frac {
        let g1 = gcd(self.n, o.d);
        let g2 = gcd(o.n, self.d);
        Frac::new((self.n / g1) * (o.n / g2), (self.d / g2) * (o.d / g1))
    }

    /// Sum.
    pub fn plus(self, o: Frac) -> Frac {
        Frac::new(self.n * o.d + o.n * self.d, self.d * o.d)
    }

    /// Difference.
    pub fn minus(self, o: Frac) -> Frac {
        Frac::new(self.n * o.d - o.n * self.d, self.d * o.d)
    }

    /// Quotient (o != 0).
    pub fn over(self, o: Frac) -> Frac {
        Frac::new(self.n * o.d, self.d * o.n)
    }

    /// `math.floor`.
    pub fn floor(self) -> i128 {
        self.n.div_euclid(self.d)
    }

    /// `math.ceil`.
    pub fn ceil(self) -> i128 {
        -((-self.n).div_euclid(self.d))
    }

    /// Absolute value.
    pub fn abs(self) -> Frac {
        Frac { n: self.n.abs(), d: self.d }
    }

    /// Python's `str(Fraction)`.
    pub fn text(self) -> String {
        if self.d == 1 { self.n.to_string() } else { format!("{}/{}", self.n, self.d) }
    }

    /// The exact value of a double (`Fraction(float)`).
    pub fn of_f64(x: f64) -> Option<Frac> {
        if !x.is_finite() {
            return None;
        }
        let mut d: i128 = 1;
        let mut v = x;
        while v.fract() != 0.0 && d < (1i128 << 100) {
            v *= 2.0;
            d *= 2;
        }
        if v.abs() > 1e30 {
            return None;
        }
        Some(Frac::new(v as i128, d))
    }

    /// `Fraction.limit_denominator(max)`.
    pub fn limit_denominator(self, max: i128) -> Frac {
        if self.d <= max {
            return self;
        }
        let (mut p0, mut q0, mut p1, mut q1) = (0i128, 1i128, 1i128, 0i128);
        let (mut n, mut d) = (self.n, self.d);
        loop {
            let a = n.div_euclid(d);
            let q2 = q0 + a * q1;
            if q2 > max {
                break;
            }
            (p0, q0, p1, q1) = (p1, q1, p0 + a * p1, q2);
            (n, d) = (d, n - a * d);
            if d == 0 {
                break;
            }
        }
        let k = (max - q0).div_euclid(q1);
        let b1 = Frac::new(p0 + k * p1, q0 + k * q1);
        let b2 = Frac::new(p1, q1);
        if b2.minus(self).abs() <= b1.minus(self).abs() { b2 } else { b1 }
    }
}

impl PartialOrd for Frac {
    fn partial_cmp(&self, o: &Frac) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}

impl Ord for Frac {
    fn cmp(&self, o: &Frac) -> Ordering {
        (self.n * o.d).cmp(&(o.n * self.d))
    }
}

/// Days from 1970-01-01 of a civil date (proleptic Gregorian).
pub fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// The civil date of a day count from 1970-01-01.
pub fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Whether a civil date exists.
pub fn date_exists(y: i64, m: i64, d: i64) -> bool {
    if !(1..=12).contains(&m) || d < 1 || !(1..=9999).contains(&y) {
        return false;
    }
    civil_from_days(days_from_civil(y, m, d)) == (y, m, d)
}

/// Monday = 0, as `datetime.weekday()`.
pub fn weekday(days: i64) -> usize {
    (days + 3).rem_euclid(7) as usize
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fractions_and_dates() {
        assert_eq!(Frac::new(30000, 1001).times(Frac::new(1001, 30000)), Frac::int(1));
        assert_eq!(Frac::of_f64(29.97002997002997).unwrap().limit_denominator(1001), Frac::new(30000, 1001));
        assert_eq!(Frac::new(-7, 2).floor(), -4);
        assert_eq!(Frac::new(7, 2).ceil(), 4);
        assert_eq!(days_from_civil(2026, 3, 13), 20525);
        assert_eq!(weekday(days_from_civil(2026, 3, 13)), 4);
        assert!(!date_exists(2026, 2, 29));
        assert!(date_exists(2024, 2, 29));
    }
}
