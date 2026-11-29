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

/// `+n.toFixed(2)` as text.
pub fn fixed2_text(n: f64) -> String {
    let rounded: f64 = format!("{n:.2}").parse().unwrap_or(n);
    number_text(rounded)
}

/// `===` between two JSON values the way the reference compares ids (numbers by value).
pub fn same_scalar(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        _ => a == b,
    }
}
