//! Python numeric rules the reference's outputs depend on.

use serde_json::Value;

/// Python's `round(x, n)`: correctly rounded to `n` decimals, ties to even.
pub fn round(x: f64, n: usize) -> f64 {
    if !x.is_finite() {
        return x;
    }
    let s = format!("{x:.n$}");
    s.parse::<f64>().unwrap_or(x)
}

/// A JSON number that keeps Python's int/float distinction.
pub fn num(x: f64) -> Value {
    serde_json::Number::from_f64(x).map(Value::Number).unwrap_or(Value::Null)
}

/// A JSON integer.
pub fn int(x: i64) -> Value {
    Value::from(x)
}

/// Python's `'%02x%02x%02x'` of a colour.
pub fn hex_color(c: [u8; 3]) -> String {
    format!("#{:02x}{:02x}{:02x}", c[0], c[1], c[2])
}

/// Python `float()` of a JSON value the reference reads with `float(item.get(...))`.
pub fn float_of(v: Option<&Value>, default: f64) -> Option<f64> {
    match v {
        None | Some(Value::Null) => Some(default),
        Some(Value::Number(n)) => n.as_f64(),
        Some(Value::Bool(b)) => Some(if *b { 1.0 } else { 0.0 }),
        Some(Value::String(s)) => s.trim().parse::<f64>().ok(),
        _ => None,
    }
}

/// Python truthiness of a JSON value.
pub fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}
