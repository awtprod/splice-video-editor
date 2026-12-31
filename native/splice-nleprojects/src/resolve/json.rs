//! Python's view of JSON values, as the Resolve writer's comparisons need it.

use serde_json::{Map, Value as Json};

/// `isinstance(v, (int, float)) and not isinstance(v, bool)`.
pub fn number(v: Option<&Json>) -> Option<f64> {
    match v {
        Some(Json::Number(n)) => n.as_f64(),
        _ => None,
    }
}

/// `isinstance(v, (int, float))` (bools count, as Python's do).
pub fn number_or_bool(v: Option<&Json>) -> Option<f64> {
    match v {
        Some(Json::Bool(b)) => Some(*b as i64 as f64),
        other => number(other),
    }
}

/// `type(v) is int` (a JSON integer, not a bool).
pub fn int(v: Option<&Json>) -> Option<i64> {
    match v {
        Some(Json::Number(n)) if n.is_i64() || n.is_u64() => n.as_i64(),
        _ => None,
    }
}

/// Python truthiness.
pub fn truthy(v: Option<&Json>) -> bool {
    crate::py::truthy(v)
}

/// Python `==` of two JSON values (numbers by value, `True == 1`).
pub fn py_eq(a: &Json, b: &Json) -> bool {
    let num = |v: &Json| match v {
        Json::Bool(x) => Some(*x as i64 as f64),
        Json::Number(n) => n.as_f64(),
        _ => None,
    };
    match (a, b) {
        (Json::Object(x), Json::Object(y)) => {
            x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| py_eq(v, w)))
        }
        (Json::Array(x), Json::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(v, w)| py_eq(v, w)),
        _ => match (num(a), num(b)) {
            (Some(x), Some(y)) => x == y,
            _ => a == b,
        },
    }
}

/// `_same`: numbers to a millionth, dicts and lists element by element, otherwise `==`.
pub fn same(a: &Json, b: &Json) -> bool {
    if let (Json::Number(x), Json::Number(y)) = (a, b) {
        return (x.as_f64().unwrap_or(f64::NAN) - y.as_f64().unwrap_or(f64::NAN)).abs() <= 1e-6;
    }
    match (a, b) {
        (Json::Object(x), Json::Object(y)) => {
            x.len() == y.len() && x.keys().all(|k| y.contains_key(k)) && x.iter().all(|(k, v)| same(v, &y[k]))
        }
        (Json::Array(x), Json::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(v, w)| same(v, w)),
        _ => py_eq(a, b),
    }
}

/// `d.get(k, default)`: the stored value (even null) or the default.
pub fn get_or(d: &Map<String, Json>, k: &str, default: &Json) -> Json {
    d.get(k).cloned().unwrap_or_else(|| default.clone())
}

/// `d.get(k) or default` for a dict value.
pub fn obj(v: Option<&Json>) -> Option<&Map<String, Json>> {
    v.and_then(Json::as_object)
}

/// A dict-valued key as a map, `{}` otherwise.
pub fn obj_or_empty(v: Option<&Json>) -> Map<String, Json> {
    v.and_then(Json::as_object).cloned().unwrap_or_default()
}

/// A string value (non-string values: None).
pub fn s(v: Option<&Json>) -> Option<&str> {
    v.and_then(Json::as_str)
}

/// A dict key for a JSON value (`dict[value]`), `None` for missing.
pub fn key(v: Option<&Json>) -> String {
    match v {
        None | Some(Json::Null) => "\u{0}None".into(),
        Some(Json::String(s)) => s.clone(),
        Some(other) => format!("\u{0}{other}"),
    }
}

/// Python's `str()` of a number for messages.
pub fn show(v: &Json) -> String {
    match v {
        Json::Number(n) if n.is_f64() => crate::py::repr_f64(n.as_f64().unwrap_or(0.0)),
        Json::Number(n) => n.to_string(),
        Json::String(s) => s.clone(),
        Json::Null => "None".into(),
        Json::Bool(b) => if *b { "True" } else { "False" }.into(),
        other => other.to_string(),
    }
}

/// Python's `round()` of a double to an integer (ties to even).
pub fn round(x: f64) -> i64 {
    x.round_ties_even() as i64
}

/// `effects_engine.describe`: names of a clip's configured effects, for loss reports.
pub fn describe_effects(effects: &Map<String, Json>) -> Vec<String> {
    let mut names = Vec::new();
    if effects.is_empty() {
        return names;
    }
    if truthy(effects.get("crop")) {
        names.push("crop".to_string());
    }
    if truthy(effects.get("masks")) {
        names.push("masks".into());
    }
    if truthy(effects.get("key")) {
        names.push("chroma key".into());
    }
    let blend = effects.get("blend").cloned().unwrap_or_else(|| Json::from("normal"));
    if !py_eq(&blend, &Json::from("normal")) {
        names.push(format!("{} blend mode", show(&blend)));
    }
    if truthy(effects.get("stabilize")) {
        names.push("stabilization".into());
    }
    if truthy(effects.get("bypass")) && !names.is_empty() {
        names = names.into_iter().map(|n| format!("{n} (bypassed)")).collect();
    }
    names
}
