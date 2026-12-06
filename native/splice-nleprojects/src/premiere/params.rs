//! Component parameter values (py-premiere `ComponentParam`): static values, keyframes and
//! styled-text payloads.

use super::document::Document;
use super::flatbuf;
use super::model::py_int;
use crate::xml::Element;
use crate::{Error, Result};

/// A decoded parameter value (`_decode_value`).
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    /// `true`/`false`.
    Bool(bool),
    /// A scalar.
    Num(f64),
    /// A colon-separated point.
    List(Vec<f64>),
    /// Anything else, raw.
    Text(String),
}

impl Value {
    /// The number Python's `isinstance(value, (int, float))` would accept (bools count).
    pub fn number(&self) -> Option<f64> {
        match self {
            Value::Num(v) => Some(*v),
            Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
            _ => None,
        }
    }
}

fn is_scalar(s: &str) -> bool {
    // -?\d+(\.\d*)?([eE][-+]?\d+)?\Z
    let b = s.as_bytes();
    let mut i = 0;
    if b.first() == Some(&b'-') {
        i += 1;
    }
    let d0 = i;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
    }
    if i == d0 {
        return false;
    }
    if i < b.len() && b[i] == b'.' {
        i += 1;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
    }
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        i += 1;
        if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
            i += 1;
        }
        let e0 = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == e0 {
            return false;
        }
    }
    i == b.len()
}

fn float_of(s: &str) -> f64 {
    // `is_scalar` guarantees a decimal Rust parses; a trailing dot ("100.") is fine for Rust too.
    let t = s.strip_suffix('.').unwrap_or(s);
    t.parse::<f64>().unwrap_or(f64::NAN)
}

/// `_decode_value`.
pub fn decode_value(field: &str) -> Value {
    match field {
        "true" => return Value::Bool(true),
        "false" => return Value::Bool(false),
        _ => {}
    }
    if field.contains(':') {
        let parts: Vec<&str> = field.split(':').collect();
        if parts.iter().all(|p| is_scalar(p)) {
            return Value::List(parts.iter().map(|p| float_of(p)).collect());
        }
        return Value::Text(field.to_string());
    }
    if is_scalar(field) {
        return Value::Num(float_of(field));
    }
    Value::Text(field.to_string())
}

fn split_keyframe(entry: &str) -> Result<(i64, String)> {
    let (ticks, rest) = entry.split_once(',').unwrap_or((entry, ""));
    let value = rest.split_once(',').map(|(v, _)| v).unwrap_or(rest);
    Ok((py_int(ticks)?, value.to_string()))
}

/// A parameter element with its document.
pub struct Param<'a> {
    /// The parameter object.
    pub e: &'a Element,
    /// Its document.
    pub doc: &'a Document,
}

impl Param<'_> {
    /// `Name`.
    pub fn name(&self) -> &str {
        self.e.find_text("Name").unwrap_or("")
    }

    /// The serialization class.
    pub fn class_id(&self) -> &str {
        self.e.get("ClassID").unwrap_or("")
    }

    /// Keyframed.
    pub fn is_time_varying(&self) -> bool {
        if self.e.find_text("IsTimeVarying") == Some("true") {
            return true;
        }
        !self.e.find_text("Keyframes").unwrap_or("").trim().is_empty()
    }

    /// The static value, `None` when nothing is stored.
    pub fn value(&self) -> Result<Option<Value>> {
        match self.e.find_text("StartKeyframe") {
            Some(t) if !t.is_empty() => Ok(Some(decode_value(&split_keyframe(t)?.1))),
            _ => Ok(None),
        }
    }

    fn entries(&self) -> Result<Vec<(i64, String)>> {
        match self.e.find_text("Keyframes") {
            Some(t) if !t.is_empty() => t.split(';').filter(|s| !s.is_empty()).map(split_keyframe).collect(),
            _ => Ok(vec![]),
        }
    }

    /// Keyframe times in ticks.
    pub fn keys(&self) -> Result<Vec<i64>> {
        Ok(self.entries()?.into_iter().map(|(t, _)| t).collect())
    }

    /// The value at an existing key (first entry with that time).
    pub fn value_at_key(&self, ticks: i64) -> Result<Option<Value>> {
        Ok(self.entries()?.into_iter().find(|(t, _)| *t == ticks).map(|(_, v)| decode_value(&v)))
    }

    /// The arbitrary-data payload (`_payload`), through the hash index.
    pub fn payload(&self) -> Option<Vec<u8>> {
        let e = self.e.find("StartKeyframeValue")?;
        self.doc.payload_ref(e)
    }

    /// `text`: styled text, or a UTF-16LE text payload.
    pub fn text(&self) -> Option<String> {
        let raw = self.payload()?;
        if raw.get(8..12) == Some(&flatbuf::TEXT_MAGIC[..]) {
            return Some(flatbuf::decode_caption_text(&raw));
        }
        if raw.len() % 2 != 0 {
            return None;
        }
        let units: Vec<u16> = raw.chunks(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        let s = String::from_utf16(&units).ok()?;
        if flatbuf::is_payload_text(&s) { Some(s) } else { None }
    }

    /// `font_family` of a styled-text payload.
    pub fn font_family(&self) -> Result<Option<String>> {
        let Some(raw) = self.payload() else { return Ok(None) };
        if raw.get(8..12) != Some(&flatbuf::TEXT_MAGIC[..]) {
            return Ok(None);
        }
        Ok(Some(flatbuf::read_font_family(&raw)?))
    }
}

/// Error for a keyframe value that is not a number.
pub fn not_number(what: &str) -> Error {
    Error::invalid(format!("Premiere {what} keyframe value is not a number"))
}
