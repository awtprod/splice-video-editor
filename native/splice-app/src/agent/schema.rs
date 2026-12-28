//! The part of JSON Schema the tools' arguments are described in, and the check of what a model
//! sends against it: a model can leave a field out, make one up or put a word where a number
//! goes, whatever its service says it checks. (The project's own types keep fields they do not
//! know, for newer versions, so a made-up one would be stored and do nothing.)

use serde_json::{Map, Value, json};

/// An object with these fields and no others.
pub fn object(fields: &[(&str, Value)], required: &[&str]) -> Value {
    let properties: Map<String, Value> = fields.iter().map(|(k, v)| (k.to_string(), v.clone())).collect();
    json!({ "type": "object", "properties": properties, "required": required, "additionalProperties": false })
}

/// A number in a range.
pub fn number(min: f64, max: f64, about: &str) -> Value {
    json!({ "type": "number", "minimum": min, "maximum": max, "description": about })
}

/// A whole number in a range.
pub fn whole(min: i64, max: i64, about: &str) -> Value {
    json!({ "type": "integer", "minimum": min, "maximum": max, "description": about })
}

/// A time or a length in seconds.
pub fn seconds(about: &str) -> Value {
    json!({ "type": "number", "minimum": 0, "description": about })
}

pub fn text(about: &str) -> Value {
    json!({ "type": "string", "description": about })
}

pub fn flag(about: &str) -> Value {
    json!({ "type": "boolean", "description": about })
}

pub fn choice<S: AsRef<str>>(of: &[S], about: &str) -> Value {
    let of: Vec<&str> = of.iter().map(AsRef::as_ref).collect();
    json!({ "type": "string", "enum": of, "description": about })
}

pub fn list(items: Value, min: usize, max: usize, about: &str) -> Value {
    json!({ "type": "array", "items": items, "minItems": min, "maxItems": max, "description": about })
}

/// The same, or `null` (which clears it).
pub fn or_null(mut schema: Value) -> Value {
    if let Some(t) = schema.get("type").cloned() {
        schema["type"] = json!([t, "null"]);
    }
    if let Some(of) = schema.get_mut("enum").and_then(Value::as_array_mut) {
        of.push(Value::Null);
    }
    schema
}

/// A tool's arguments as a model is told them, without what says nothing: every message pays for
/// them. (That there are no fields but these is said once; [`check`] holds each object to it.)
pub fn told(schema: &Value) -> Value {
    let mut v = shorter(schema);
    v["additionalProperties"] = false.into();
    v
}

fn shorter(v: &Value) -> Value {
    match v {
        Value::Object(o) => {
            let says = |(k, v): &(&String, &Value)| match k.as_str() {
                "description" => *v != "",
                "required" => *v != &json!([]),
                "additionalProperties" => false,
                _ => true,
            };
            o.iter().filter(says).map(|(k, v)| (k.clone(), shorter(v))).collect::<Map<_, _>>().into()
        }
        Value::Array(a) => a.iter().map(shorter).collect(),
        // (100.0 is 100.)
        Value::Number(n) => match n.as_f64() {
            Some(f) if n.is_f64() && f.fract() == 0.0 && f.abs() < 1e9 => (f as i64).into(),
            _ => v.clone(),
        },
        _ => v.clone(),
    }
}

fn is(kind: &str, v: &Value) -> bool {
    match kind {
        "object" => v.is_object(),
        "array" => v.is_array(),
        "string" => v.is_string(),
        "number" => v.is_number(),
        "integer" => v.as_f64().is_some_and(|n| n.fract() == 0.0),
        "boolean" => v.is_boolean(),
        "null" => v.is_null(),
        _ => false,
    }
}

/// Whether `v` is what `schema` describes; the reason names the field.
pub fn check(schema: &Value, v: &Value) -> Result<(), String> {
    check_at(schema, v, "")
}

fn check_at(schema: &Value, v: &Value, at: &str) -> Result<(), String> {
    let here = || if at.is_empty() { "the arguments".to_string() } else { format!("\"{at}\"") };
    let kinds: Vec<&str> = match &schema["type"] {
        Value::String(k) => vec![k],
        Value::Array(ks) => ks.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    };
    if !kinds.is_empty() && !kinds.iter().any(|k| is(k, v)) {
        return Err(format!("{} must be of type {}.", here(), kinds.join(" or ")));
    }
    if v.is_null() {
        return Ok(());
    }
    if let Some(of) = schema["enum"].as_array()
        && !of.contains(v)
    {
        let of: Vec<String> =
            of.iter().filter(|o| !o.is_null()).map(|o| o.as_str().map_or(o.to_string(), Into::into)).collect();
        return Err(format!("{} must be one of: {}.", here(), of.join(", ")));
    }
    if let Some(n) = v.as_f64() {
        let (min, max) = (schema["minimum"].as_f64(), schema["maximum"].as_f64());
        if min.is_some_and(|m| n < m) || max.is_some_and(|m| n > m) {
            return Err(match (min, max) {
                (Some(a), Some(b)) => format!("{} must be from {a} to {b}.", here()),
                (Some(a), None) => format!("{} must be {a} or more.", here()),
                (_, b) => format!("{} must be {} or less.", here(), b.unwrap_or_default()),
            });
        }
    }
    if let Some(list) = v.as_array() {
        let (min, max) = (schema["minItems"].as_u64(), schema["maxItems"].as_u64());
        let n = list.len() as u64;
        if min.is_some_and(|m| n < m) || max.is_some_and(|m| n > m) {
            return Err(format!("{} must have {} to {} entries.", here(), min.unwrap_or(0), max.unwrap_or(u64::MAX)));
        }
        for (i, item) in list.iter().enumerate() {
            check_at(&schema["items"], item, &format!("{at}[{i}]"))?;
        }
    }
    if let (Some(o), Some(fields)) = (v.as_object(), schema["properties"].as_object()) {
        let of = |k: &str| if at.is_empty() { k.to_string() } else { format!("{at}.{k}") };
        for k in schema["required"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            if !o.contains_key(k) {
                return Err(format!("\"{}\" is missing.", of(k)));
            }
        }
        for (k, v) in o {
            match fields.get(k) {
                Some(s) => check_at(s, v, &of(k))?,
                None => {
                    let known: Vec<&str> = fields.keys().map(String::as_str).collect();
                    return Err(format!("There is no \"{}\". Use: {}.", of(k), known.join(", ")));
                }
            }
        }
    }
    Ok(())
}

/// Puts arguments into the form the tools read. Out goes what a model wrote as `null` for "nothing
/// to say" where the schema has no `null` (some services make every field be there), and a whole
/// number written `3.0` becomes `3`.
pub fn tidy(schema: &Value, v: &mut Value) {
    let whole = |k: &Value| k == "integer" || k.as_array().is_some_and(|ks| ks.iter().any(|k| k == "integer"));
    if let Some(n) = v.as_f64().filter(|n| v.is_f64() && whole(&schema["type"]) && n.fract() == 0.0 && n.abs() < 1e15) {
        *v = json!(n as i64);
    }
    if let (Some(o), Some(fields)) = (v.as_object_mut(), schema["properties"].as_object()) {
        o.retain(|k, v| {
            let takes_null = fields.get(k).is_none_or(|s| match &s["type"] {
                Value::Array(ks) => ks.iter().any(|k| k == "null"),
                _ => false,
            });
            !v.is_null() || takes_null
        });
        for (k, v) in o.iter_mut() {
            if let Some(s) = fields.get(k) {
                tidy(s, v);
            }
        }
    }
    if let Some(list) = v.as_array_mut() {
        list.iter_mut().for_each(|v| tidy(&schema["items"], v));
    }
}

/// Puts `change` over `v` (RFC 7396): fields it has replace, `null` clears, the rest stays.
pub fn merge(v: &mut Value, change: &Value) {
    let Some(change) = change.as_object() else {
        *v = change.clone();
        return;
    };
    if !v.is_object() {
        *v = json!({});
    }
    let o = v.as_object_mut().expect("an object");
    for (k, c) in change {
        if c.is_null() {
            o.remove(k);
        } else {
            merge(o.entry(k.clone()).or_insert(Value::Null), c);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn schema() -> Value {
        object(
            &[
                ("clip", text("")),
                ("gain", number(0.0, 200.0, "")),
                ("mode", choice(&["a", "b"], "")),
                ("n", whole(1, 9, "")),
                ("keys", list(object(&[("t", seconds(""))], &["t"]), 1, 3, "")),
                ("crop", or_null(object(&[("left", number(0.0, 100.0, ""))], &[]))),
            ],
            &["clip"],
        )
    }

    #[test]
    fn what_a_model_gets_wrong_is_named() {
        let said = |v: Value| check(&schema(), &v).err().unwrap_or_default();
        assert_eq!(said(json!({"clip": "c", "gain": 20, "mode": "a", "n": 3.0, "keys": [{"t": 1.5}]})), "");
        assert_eq!(said(json!({"gain": 20})), "\"clip\" is missing.");
        assert_eq!(said(json!({"clip": 4})), "\"clip\" must be of type string.");
        assert_eq!(said(json!({"clip": "c", "gain": 300})), "\"gain\" must be from 0 to 200.");
        assert_eq!(said(json!({"clip": "c", "mode": "z"})), "\"mode\" must be one of: a, b.");
        assert_eq!(said(json!({"clip": "c", "n": 1.5})), "\"n\" must be of type integer.");
        assert_eq!(said(json!({"clip": "c", "keys": [{"t": 1}, {"t": -1}]})), "\"keys[1].t\" must be 0 or more.");
        assert_eq!(said(json!({"clip": "c", "keys": []})), "\"keys\" must have 1 to 3 entries.");
        assert!(said(json!({"clip": "c", "colour": 1})).starts_with("There is no \"colour\". Use: "));
        assert!(said(json!({"clip": "c", "crop": {"top": 1}})).starts_with("There is no \"crop.top\". Use: "));
        assert_eq!(said(json!({"clip": "c", "crop": null})), "");
        assert_eq!(said(json!([1])), "the arguments must be of type object.");
    }

    #[test]
    fn a_model_is_told_what_says_something() {
        let s = object(&[("crop", object(&[("left", number(0.0, 0.5, "")), ("on", flag("On."))], &[]))], &["crop"]);
        assert_eq!(
            told(&s),
            json!({ "type": "object", "required": ["crop"], "additionalProperties": false, "properties": { "crop": {
                "type": "object",
                "properties": {
                    "left": { "type": "number", "minimum": 0, "maximum": 0.5 },
                    "on": { "type": "boolean", "description": "On." },
                },
            } } })
        );
    }

    #[test]
    fn a_blank_is_nothing_said_unless_it_clears() {
        let mut v = json!({"clip": "c", "gain": null, "crop": null, "keys": [{"t": 1}]});
        tidy(&schema(), &mut v);
        assert_eq!(v, json!({"clip": "c", "crop": null, "keys": [{"t": 1}]}));
    }

    #[test]
    fn a_change_leaves_the_rest() {
        let mut v = json!({"a": 1, "b": {"c": 2, "d": [1, 2]}});
        merge(&mut v, &json!({"b": {"d": [3], "e": {"f": null, "g": 1}}, "a": null}));
        assert_eq!(v, json!({"b": {"c": 2, "d": [3], "e": {"g": 1}}}));
    }
}
