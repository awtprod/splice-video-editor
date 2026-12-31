//! JavaScript value semantics over JSON, for the checks ported from the reference.
//!
//! A JSON object field that is absent is JavaScript's `undefined`; `null` is `null`. The trace
//! recorder writes JavaScript's non-finite numbers (which JSON cannot hold) as the object
//! `{"$nonFinite": "NaN" | "Infinity" | "-Infinity"}`: like `NaN`, it is neither a number, a
//! string, `null` nor `undefined`, so every check treats it as the reference treats `NaN`.

use serde_json::{Map, Value};

/// A property read: `None` is `undefined`.
pub fn get<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    value.as_object().and_then(|object| object.get(key))
}

/// `x == null`: undefined or null.
pub fn nullish(value: Option<&Value>) -> bool {
    matches!(value, None | Some(Value::Null))
}

/// The number, when `typeof x === "number"` and it is finite (`Number.isFinite`).
pub fn finite(value: Option<&Value>) -> Option<f64> {
    value.and_then(Value::as_f64)
}

/// `Number.isFinite(x)`.
pub fn is_finite(value: Option<&Value>) -> bool {
    finite(value).is_some()
}

/// `Number.isInteger(x)`.
pub fn integer(value: Option<&Value>) -> Option<f64> {
    finite(value).filter(|n| n.fract() == 0.0)
}

/// `typeof x === "string"`.
pub fn string(value: Option<&Value>) -> Option<&str> {
    value.and_then(Value::as_str)
}

/// `typeof x === "boolean"`.
pub fn boolean(value: Option<&Value>) -> Option<bool> {
    value.and_then(Value::as_bool)
}

/// `!!x`.
pub fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|n| n != 0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(_)) => true,
        Some(Value::Object(o)) => !is_non_finite(o),
    }
}

fn is_non_finite(object: &Map<String, Value>) -> bool {
    object.len() == 1 && object.contains_key("$nonFinite")
}

/// `x && typeof x === "object" && !Array.isArray(x)`: a plain object.
pub fn plain_object(value: Option<&Value>) -> Option<&Map<String, Value>> {
    value.and_then(Value::as_object).filter(|o| !is_non_finite(o))
}

/// `typeof x === "object"` for a value that may be null (`typeof null === "object"`).
pub fn typeof_object(value: Option<&Value>) -> bool {
    matches!(value, Some(Value::Null | Value::Array(_))) || plain_object(value).is_some()
}

/// `Array.isArray(x)`.
pub fn array(value: Option<&Value>) -> Option<&Vec<Value>> {
    value.and_then(Value::as_array)
}

/// `Object.keys(x)` of a plain object (empty for anything else).
pub fn keys(value: Option<&Value>) -> Vec<&str> {
    plain_object(value).map(|o| o.keys().map(String::as_str).collect()).unwrap_or_default()
}

/// `key in x` for an object.
pub fn has(value: &Value, key: &str) -> bool {
    value.as_object().is_some_and(|o| o.contains_key(key))
}

/// JavaScript's `String(number)` for the numbers the messages print.
pub fn number_text(n: f64) -> String {
    if n.fract() == 0.0 && n.abs() < 1e21 { format!("{}", n as i64) } else { format!("{n}") }
}

/// JavaScript's `x.toFixed(digits)`: the exact binary value of `x` rounded to `digits` decimals,
/// a tie going to the larger magnitude (`(0.125).toFixed(2)` is `"0.13"`, where Rust's `{:.2}`
/// rounds the tie to even, `"0.12"`), for |x| < 1e21.
pub fn to_fixed(x: f64, digits: u32) -> String {
    if !x.is_finite() || x.abs() >= 1e21 || digits > 20 {
        return format!("{x:.*}", digits as usize);
    }
    let negative = x < 0.0;
    let bits = x.abs().to_bits();
    let exponent = ((bits >> 52) & 0x7ff) as i32;
    let fraction = bits & ((1u64 << 52) - 1);
    let (mantissa, exp2) = if exponent == 0 { (fraction, -1074) } else { (fraction | (1u64 << 52), exponent - 1075) };
    let scale = 10u128.pow(digits);
    // n = floor(|x| · 10^digits + 1/2), computed exactly: |x| = mantissa · 2^exp2.
    let n: u128 = if exp2 >= 0 {
        // An integer below 1e21 (< 2⁷⁰): exact.
        ((mantissa as u128) << exp2 as u32) * scale
    } else if -exp2 < 120 {
        let shift = (-exp2) as u32;
        let numerator = (mantissa as u128) * scale * 2 + (1u128 << shift);
        numerator >> (shift + 1)
    } else {
        0
    };
    let whole = n / scale;
    let rest = n % scale;
    // JavaScript keeps the sign of a negative number that rounds to zero: (-0.001).toFixed(2) is
    // "-0.00". Negative zero is not `< 0`, so (-0).toFixed(2) is "0.00".
    let sign = if negative { "-" } else { "" };
    if digits == 0 {
        format!("{sign}{whole}")
    } else {
        format!("{sign}{whole}.{rest:0width$}", width = digits as usize)
    }
}

/// `+n.toFixed(2)` as text.
pub fn fixed2_text(n: f64) -> String {
    let rounded: f64 = to_fixed(n, 2).parse().unwrap_or(n);
    number_text(rounded)
}

/// `===` between two JSON values the way the reference compares ids (numbers by value).
pub fn same_scalar(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        _ => a == b,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn to_fixed_matches_javascript() {
        for (x, text) in [
            (0.125, "0.13"),
            (0.625, "0.63"),
            (0.375, "0.38"),
            (1.005, "1.00"),
            (0.5, "0.50"),
            (2.0 / 3.0, "0.67"),
            (20.0 * 8f64.log10(), "18.06"),
            (7200.0, "7200.00"),
            (-0.125, "-0.13"),
            (-0.001, "-0.00"),
            (-0.004, "-0.00"),
            (-0.005, "-0.01"),
            (-0.0, "0.00"),
            (0.0, "0.00"),
            (12_345_678_901_234_567.0, "12345678901234568.00"),
        ] {
            assert_eq!(to_fixed(x, 2), text, "{x}");
        }
        assert_eq!(fixed2_text(-0.001), "0");
        assert_eq!(fixed2_text(-0.125), "-0.13");
    }
}
