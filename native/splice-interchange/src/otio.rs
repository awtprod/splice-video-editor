//! OpenTimelineIO JSON (`.otio`) written and read without the `opentimelineio` package (the
//! reference's `interchange/otio.py`).
//!
//! The writer emits what OpenTimelineIO 0.17/0.18 serializes, field for field and in its order:
//! `Timeline.1` > `Stack.1` > `Track.1` holding `Clip.2`, `Gap.1` and `Transition.1`, times as
//! `RationalTime.1` at exact NTSC rates written as doubles. Speed is a `LinearTimeWarp.1`
//! effect; everything else Splice knows is kept under `metadata.splice`.

use std::collections::HashMap;

use num_bigint::BigInt;
use num_traits::{One, Signed, ToPrimitive, Zero};
use serde_json::{Map, Value, json};

use crate::budget::Budget;
use crate::cut::{Cut, Event, InterchangeError, Marker, Report, Result};
use crate::edl::{label, path_from_url, pystr};
use crate::media::{self, MediaRoots, Source};
use crate::project::{self, StartFrames, Timeline};
use crate::py::{self, jf};
use crate::ratio::{self, Q, q};
use crate::timecode;

#[path = "otio_json.rs"]
mod otio_json;

use otio_json::{Doc, LoadError, Node};

const FORMAT: &str = "OTIO";
const MAX_OTIO_BYTES: usize = 30 * 1024 * 1024;

fn to_otio(color: &str) -> &'static str {
    match color {
        "green" => "GREEN",
        "purple" => "PURPLE",
        "orange" => "ORANGE",
        "yellow" => "YELLOW",
        "white" => "WHITE",
        "blue" => "BLUE",
        "cyan" => "CYAN",
        _ => "RED",
    }
}

fn from_otio(color: &str) -> Option<&'static str> {
    Some(match color {
        "GREEN" => "green",
        "RED" | "PINK" => "red",
        "PURPLE" | "MAGENTA" => "purple",
        "ORANGE" => "orange",
        "YELLOW" => "yellow",
        "WHITE" | "BLACK" => "white",
        "BLUE" => "blue",
        "CYAN" => "cyan",
        _ => return None,
    })
}

fn err(message: String) -> InterchangeError {
    InterchangeError(message)
}

// -- export -------------------------------------------------------------------------------------

fn object(pairs: Vec<(&str, Value)>) -> Value {
    let mut map = Map::new();
    for (k, v) in pairs {
        map.insert(k.to_string(), v);
    }
    Value::Object(map)
}

fn rational(value: &Q, rate: &Q) -> Value {
    object(vec![
        ("OTIO_SCHEMA", json!("RationalTime.1")),
        ("rate", jf(ratio::to_f64(rate))),
        ("value", jf(ratio::to_f64(value))),
    ])
}

fn time_range(start: &Q, duration: &Q, rate: &Q) -> Value {
    object(vec![
        ("OTIO_SCHEMA", json!("TimeRange.1")),
        ("duration", rational(duration, rate)),
        ("start_time", rational(start, rate)),
    ])
}

fn gap(frames: i64, rate: &Q) -> Value {
    object(vec![
        ("OTIO_SCHEMA", json!("Gap.1")),
        ("metadata", json!({})),
        ("name", json!("")),
        ("source_range", time_range(&Q::zero(), &q(frames), rate)),
        ("effects", json!([])),
        ("markers", json!([])),
        ("enabled", json!(true)),
        ("color", Value::Null),
    ])
}

/// `_json_safe`: object keys sorted (recursively), as OTIO writes a metadata dictionary.
fn json_safe(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let mut out = Map::new();
            for key in keys {
                out.insert(key.clone(), json_safe(&map[key]));
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(json_safe).collect()),
        other => other.clone(),
    }
}

/// Python's `json.dumps(value, indent=4, ensure_ascii=False)`.
fn dumps(value: &Value) -> String {
    fn string(text: &str, out: &mut String) {
        out.push('"');
        for c in text.chars() {
            match c {
                '"' => out.push_str("\\\""),
                '\\' => out.push_str("\\\\"),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                '\u{8}' => out.push_str("\\b"),
                '\u{c}' => out.push_str("\\f"),
                c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
                c => out.push(c),
            }
        }
        out.push('"');
    }
    fn write(value: &Value, level: usize, out: &mut String) {
        let pad = |n: usize| "    ".repeat(n);
        match value {
            Value::Object(map) if !map.is_empty() => {
                out.push_str("{\n");
                for (i, (k, v)) in map.iter().enumerate() {
                    out.push_str(&pad(level + 1));
                    string(k, out);
                    out.push_str(": ");
                    write(v, level + 1, out);
                    if i + 1 < map.len() {
                        out.push(',');
                    }
                    out.push('\n');
                }
                out.push_str(&pad(level));
                out.push('}');
            }
            Value::Object(_) => out.push_str("{}"),
            Value::Array(list) if !list.is_empty() => {
                out.push_str("[\n");
                for (i, v) in list.iter().enumerate() {
                    out.push_str(&pad(level + 1));
                    write(v, level + 1, out);
                    if i + 1 < list.len() {
                        out.push(',');
                    }
                    out.push('\n');
                }
                out.push_str(&pad(level));
                out.push(']');
            }
            Value::Array(_) => out.push_str("[]"),
            Value::String(s) => string(s, out),
            Value::Number(n) if n.is_f64() => out.push_str(&py::repr(n.as_f64().unwrap_or(0.0))),
            Value::Number(n) => out.push_str(&n.to_string()),
            Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            Value::Null => out.push_str("null"),
        }
    }
    let mut out = String::new();
    write(value, 0, &mut out);
    out
}

fn moved(event: &Event) -> bool {
    [("x", 0.0), ("y", 0.0), ("scale", 100.0), ("rotation", 0.0)]
        .iter()
        .any(|(k, d)| (event.transform.get(k) - d).abs() > 1e-9)
}

struct Writer<'a> {
    cut: &'a Cut,
    report: &'a mut Report,
}

impl Writer<'_> {
    fn note(&mut self, event: &Event, message: &str) -> Result<()> {
        let label = label(self.cut, event)?;
        self.report.add(FORMAT, format!("{label}: {message}"));
        Ok(())
    }

    fn source_rate<'s>(&'s self, source: &'s Source) -> &'s Q {
        source.rate.as_ref().filter(|r| !r.is_zero()).unwrap_or(&self.cut.rate)
    }

    fn reference(&mut self, source: &Source) -> Result<Value> {
        let rate = self.source_rate(source).clone();
        let url = match source.path.as_deref().filter(|p| !p.is_empty()) {
            Some(path) => media::file_url(path).map_err(err)?,
            None => {
                self.report.add(
                    FORMAT,
                    format!("Source {}: its original path is unknown; target_url is the bare file name.", source.name),
                );
                media::base_name(&source.name)
            }
        };
        let mut splice = Map::new();
        splice.insert("mediaId".into(), json!(source.id));
        if let Some(tc) = source.timecode.as_deref().filter(|t| !t.is_empty()) {
            splice.insert("timecode".into(), json!(tc));
        }
        if let Some(reel) = source.reel.as_deref().filter(|r| !r.is_empty()) {
            splice.insert("reel".into(), json!(reel));
        }
        let start = &source.start * &rate;
        let duration = if source.still { Q::zero() } else { &source.duration * &rate };
        Ok(object(vec![
            ("OTIO_SCHEMA", json!("ExternalReference.1")),
            ("metadata", json_safe(&json!({ "splice": Value::Object(splice) }))),
            ("name", json!(source.name)),
            ("available_range", time_range(&start, &duration, &rate)),
            ("available_image_bounds", Value::Null),
            ("target_url", json!(url)),
        ]))
    }

    fn marker(&self, marker: &Marker, start: &Q, rate: &Q) -> Value {
        object(vec![
            ("OTIO_SCHEMA", json!("Marker.2")),
            ("metadata", json!({})),
            ("name", json!(marker.name)),
            ("color", json!(to_otio(&marker.color))),
            ("marked_range", time_range(start, &(q(marker.duration) / &self.cut.rate * rate), rate)),
            ("comment", json!(marker.note)),
        ])
    }

    fn clip(&mut self, event: &Event, sound_copy: bool) -> Result<Value> {
        let cut = self.cut;
        let seq = &cut.rate;
        let mut metadata = Map::new();
        metadata.insert("trackNumber".into(), json!(event.track));
        metadata.insert("clipId".into(), json!(event.id));
        let mut name = event.name.clone();
        let (reference, source_range) = if event.kind == "title" {
            let lines = pystr::splitlines(event.titled());
            let first_line = lines.first().copied().unwrap_or("Title");
            let mut first = pystr::take(pystr::strip(first_line), 120).to_string();
            if first.is_empty() {
                first = "Title".into();
            }
            name = first.clone();
            metadata.insert("title".into(), json!(event.text));
            metadata.insert("titleStyle".into(), event.title_style.clone());
            self.note(
                event,
                &format!(
                    "title \"{first}\" is a GeneratorReference (generator_kind \"SpliceTitle\"); Premiere Pro and Resolve show \
                     it as an offline placeholder named after its text. Recreate the title there."
                ),
            )?;
            let reference = object(vec![
                ("OTIO_SCHEMA", json!("GeneratorReference.1")),
                ("metadata", json!({})),
                ("name", json!(format!("Splice title: {first}"))),
                ("available_range", Value::Null),
                ("available_image_bounds", Value::Null),
                ("generator_kind", json!("SpliceTitle")),
                ("parameters", json_safe(&json!({ "text": event.text }))),
            ]);
            (reference, time_range(&Q::zero(), &q(event.frames), seq))
        } else {
            let source = cut.source(event).ok_or_else(|| err("'NoneType' object has no attribute 'rate'".into()))?;
            let rate = self.source_rate(source).clone();
            let reference = self.reference(source)?;
            let start = (&source.start + &event.source_in) * &rate;
            (reference, time_range(&start, &(q(event.frames) / seq * &rate), &rate))
        };
        let mut lost: Vec<String> = Vec::new();
        if event.volume != 100.0 {
            metadata.insert("volume".into(), jf(event.volume));
            lost.push(format!("gain {} %", py::g(event.volume)));
        }
        if event.opacity != 100.0 {
            metadata.insert("opacity".into(), jf(event.opacity));
            lost.push(format!("opacity {} %", py::g(event.opacity)));
        }
        if event.fade_in != 0 {
            metadata.insert("fadeIn".into(), jf(ratio::to_f64(&(q(event.fade_in) / seq))));
            lost.push(format!("fade in {} frames", event.fade_in));
        }
        if event.fade_out != 0 {
            metadata.insert("fadeOut".into(), jf(ratio::to_f64(&(q(event.fade_out) / seq))));
            lost.push(format!("fade out {} frames", event.fade_out));
        }
        if moved(event) {
            let tf = event.transform;
            metadata.insert(
                "transform".into(),
                json!({
                    "x": event.number_json("x", tf.x),
                    "y": event.number_json("y", tf.y),
                    "scale": event.number_json("scale", tf.scale),
                    "rotation": event.number_json("rotation", tf.rotation),
                }),
            );
            lost.push(format!(
                "scale {} %, position {} / {}, rotation {}°",
                py::g(tf.scale),
                py::g(tf.x),
                py::g(tf.y),
                py::g(tf.rotation)
            ));
        }
        if !event.keyframes.is_empty() {
            let mut keys = Map::new();
            for (key, points) in &event.keyframes {
                let list: Vec<Value> = points
                    .iter()
                    .map(|(f, v)| json!({"time": jf(ratio::to_f64(&(q(*f) / seq))), "value": jf(*v)}))
                    .collect();
                keys.insert(key.clone(), Value::Array(list));
            }
            metadata.insert("keyframes".into(), Value::Object(keys));
            let mut names: Vec<&str> = event.keyframes.iter().map(|(k, _)| k.as_str()).collect();
            names.sort_unstable();
            names.dedup();
            lost.push(format!("keyframes on {}", names.join(", ")));
        }
        if let Some(group) = event.link_group.as_deref().filter(|g| !g.is_empty()) {
            metadata.insert("linkGroup".into(), json!(group));
        }
        if event.kind == "video" {
            metadata.insert("embeddedAudio".into(), json!(event.embedded_audio));
        }
        if sound_copy {
            metadata.insert("embeddedFrom".into(), json!(event.id));
        }
        let mut effects = Vec::new();
        if !event.speed.is_one() || event.reverse {
            let scalar = ratio::to_f64(&event.speed) * if event.reverse { -1.0 } else { 1.0 };
            effects.push(object(vec![
                ("OTIO_SCHEMA", json!("LinearTimeWarp.1")),
                ("metadata", json!({})),
                ("name", json!("Speed")),
                ("effect_name", json!("LinearTimeWarp")),
                ("enabled", json!(true)),
                ("time_scalar", jf(scalar)),
            ]));
        }
        if !lost.is_empty() && !sound_copy {
            self.note(
                event,
                &format!(
                    "{}: kept only in metadata.splice; Premiere Pro and Resolve do not apply it, so set it again there (FCPXML \
                     and FCP 7 XML carry it).",
                    lost.join("; ")
                ),
            )?;
        }
        let mut clip_markers = Vec::new();
        if event.kind != "title" && !sound_copy {
            let source = cut.source(event).ok_or_else(|| err("'NoneType' object has no attribute 'start'".into()))?;
            let rate = self.source_rate(source).clone();
            for m in &event.markers {
                let at = (&source.start + m.source.clone().unwrap_or_default()) * &rate;
                clip_markers.push(self.marker(m, &at, &rate));
            }
        }
        Ok(object(vec![
            ("OTIO_SCHEMA", json!("Clip.2")),
            ("metadata", json_safe(&json!({ "splice": Value::Object(metadata) }))),
            ("name", json!(name)),
            ("source_range", source_range),
            ("effects", Value::Array(effects)),
            ("markers", Value::Array(clip_markers)),
            ("enabled", json!(event.enabled)),
            ("color", Value::Null),
            ("media_references", json!({ "DEFAULT_MEDIA": reference })),
            ("active_media_reference_key", json!("DEFAULT_MEDIA")),
        ]))
    }

    fn transition(&mut self, event: &Event) -> Result<Option<Value>> {
        let Some(tr) = &event.transition else { return Ok(None) };
        if tr.kind != "dissolve" {
            let what = if tr.kind == "fade" { "dip to black" } else { "wipe" };
            self.note(event, &format!("{what} written as an SMPTE dissolve."))?;
        }
        let rate = &self.cut.rate;
        Ok(Some(object(vec![
            ("OTIO_SCHEMA", json!("Transition.1")),
            ("metadata", json!({"splice": {"constantPower": tr.power, "kind": tr.kind}})),
            ("name", json!("Cross Dissolve")),
            ("in_offset", rational(&q(tr.before), rate)),
            ("out_offset", rational(&q(tr.frames - tr.before), rate)),
            ("transition_type", json!("SMPTE_Dissolve")),
        ])))
    }

    fn track(&mut self, name: &str, kind: &str, events: &[&Event], sound_copy: bool) -> Result<Value> {
        let mut ordered: Vec<&Event> = events.to_vec();
        ordered.sort_by_key(|e| e.record_in);
        let mut children = Vec::new();
        let mut cursor = 0i64;
        for event in ordered {
            if event.record_in > cursor {
                children.push(gap(event.record_in - cursor, &self.cut.rate));
            }
            if let Some(t) = self.transition(event)? {
                children.push(t);
            }
            children.push(self.clip(event, sound_copy)?);
            cursor = event.record_out();
        }
        Ok(object(vec![
            ("OTIO_SCHEMA", json!("Track.1")),
            ("metadata", json!({})),
            ("name", json!(name)),
            ("source_range", Value::Null),
            ("effects", json!([])),
            ("markers", json!([])),
            ("enabled", json!(!events.first().is_some_and(|e| self.cut.hidden_tracks.contains(&e.track)))),
            ("color", Value::Null),
            ("children", Value::Array(children)),
            ("kind", json!(kind)),
        ]))
    }

    fn document(&mut self) -> Result<Value> {
        let cut = self.cut;
        let mut tracks = Vec::new();
        let mut pictures: Vec<i64> = cut.events.iter().filter(|e| e.kind != "audio").map(|e| e.track).collect();
        pictures.sort_unstable();
        pictures.dedup();
        for &track in &pictures {
            let events: Vec<&Event> = cut.events.iter().filter(|e| e.kind != "audio" && e.track == track).collect();
            tracks.push(self.track(&format!("V{track}"), "Video", &events, false)?);
        }
        let mut sounds: Vec<i64> = cut.events.iter().filter(|e| e.kind == "audio").map(|e| -e.track).collect();
        sounds.sort_unstable();
        sounds.dedup();
        for track in sounds {
            let events: Vec<&Event> = cut.events.iter().filter(|e| e.kind == "audio" && e.track == -track).collect();
            tracks.push(self.track(&format!("A{track}"), "Audio", &events, false)?);
        }
        for &track in &pictures {
            let embedded: Vec<&Event> =
                cut.events.iter().filter(|e| e.kind == "video" && e.track == track && e.embedded_audio).collect();
            if !embedded.is_empty() {
                tracks.push(self.track(&format!("V{track} sound"), "Audio", &embedded, true)?);
            }
        }
        let markers: Vec<Value> = cut.markers.iter().map(|m| self.marker(m, &q(m.frame), &cut.rate)).collect();
        if !cut.markers.is_empty() || cut.events.iter().any(|e| !e.markers.is_empty()) {
            self.report.add(
                FORMAT,
                "Markers keep their name, colour, note (the comment) and duration; clip markers stay on their clips.",
            );
        }
        let metadata = json!({"splice": {
            "width": cut.width,
            "height": cut.height,
            "rate": timecode::rate_text(&cut.rate),
            "dropFrame": cut.drop,
            "startTimecode": timecode::frames_timecode(cut.tc_start, &cut.rate, cut.drop)?,
        }});
        let stack = object(vec![
            ("OTIO_SCHEMA", json!("Stack.1")),
            ("metadata", json!({})),
            ("name", json!(cut.name)),
            ("source_range", Value::Null),
            ("effects", json!([])),
            ("markers", Value::Array(markers)),
            ("enabled", json!(true)),
            ("color", Value::Null),
            ("children", Value::Array(tracks)),
        ]);
        Ok(object(vec![
            ("OTIO_SCHEMA", json!("Timeline.1")),
            ("metadata", json_safe(&metadata)),
            ("name", json!(cut.name)),
            ("global_start_time", rational(&q(cut.tc_start), &cut.rate)),
            ("tracks", stack),
        ]))
    }
}

/// `otio.write(cut)`: the document as `opentimelineio` 0.18 would serialize it (4-space indent,
/// UTF-8, no trailing newline).
pub fn write(cut: &mut Cut) -> Result<String> {
    if cut.frames <= 0 {
        return Err("The timeline is empty".into());
    }
    let mut report = std::mem::take(&mut cut.report);
    let result = Writer { cut, report: &mut report }.document();
    cut.report = report;
    Ok(dumps(&result?))
}

// -- import -------------------------------------------------------------------------------------

const MIN_RATE: f64 = 1.0 / 60.0;
const MAX_RATE: f64 = 1_000_000.0;
const MAX_SPEED: f64 = 1_000_000.0;
/// `str(x)` of anything shown in full (bounded by the document itself).
const FULL: usize = usize::MAX;

/// The checks and exact values of `_rt` once its two numbers are read.
fn exact_rt(rate: f64, amount: f64, what: &str) -> Result<(Q, Q)> {
    if !(MIN_RATE..=MAX_RATE).contains(&rate) || amount.abs() > 1e12 {
        return Err(err(format!("{what} is out of range")));
    }
    let decimal = ratio::from_repr(rate).unwrap_or_default();
    let exact = timecode::snap_rate(timecode::parse_rate_q(&decimal))
        .unwrap_or_else(|| ratio::limit_denominator(&decimal, 1001));
    if exact <= Q::zero() {
        return Err(err(format!("{what} is out of range")));
    }
    Ok((ratio::from_repr(amount).unwrap_or_default(), exact))
}

/// `_number(value, what)` of a JSON value (`None` when the key is absent: the default).
fn json_number(value: Option<&Value>, default: f64, what: &str) -> Result<f64> {
    let not_number = || err(format!("{what} is not a number"));
    let number = match value {
        None => default,
        Some(Value::Number(n)) => n.as_f64().filter(|x| x.is_finite()).ok_or_else(not_number)?,
        Some(Value::String(s)) => py::parse_float(s).ok_or_else(not_number)?,
        Some(_) => return Err(not_number()),
    };
    if !number.is_finite() {
        return Err(err(format!("{what} is out of range")));
    }
    Ok(number)
}

/// The reference's `otio._rt(value, what)` for a JSON value: `(amount, exact rate)` of a
/// `RationalTime`, or its `ValueError`.
pub fn rt(value: &Value, what: &str) -> Result<(Q, Q)> {
    let schema = py::get(value, "OTIO_SCHEMA");
    let schema = if py::has(value, "OTIO_SCHEMA") { py::str_of(schema) } else { String::new() };
    if !value.is_object() || !schema.starts_with("RationalTime") {
        return Err(err(format!("{what} is not a RationalTime")));
    }
    let map = value.as_object();
    let rate = json_number(map.and_then(|m| m.get("rate")), 0.0, what)?;
    let amount = json_number(map.and_then(|m| m.get("value")), 0.0, what)?;
    exact_rt(rate, amount, what)
}

struct Reader<'a> {
    doc: &'a Doc,
}

impl Reader<'_> {
    fn get(&self, id: Option<usize>, key: &str) -> Option<usize> {
        id.and_then(|i| self.doc.get(i, key))
    }

    /// `_dict(value)`: the id when it is a dict.
    fn dict(&self, id: Option<usize>) -> Option<usize> {
        id.filter(|i| self.doc.is_dict(*i))
    }

    fn str_of(&self, id: Option<usize>, limit: usize) -> String {
        match id {
            Some(i) => self.doc.str_of(i, limit),
            None => "None".into(),
        }
    }

    /// `str(d.get(key, ''))`.
    fn schema(&self, id: Option<usize>) -> String {
        match self.get(id, "OTIO_SCHEMA") {
            Some(i) => self.doc.str_of(i, FULL),
            None => String::new(),
        }
    }

    fn schema_starts(&self, id: Option<usize>, prefix: &str) -> bool {
        match self.get(id, "OTIO_SCHEMA") {
            Some(i) => self.doc.str_of(i, prefix.len() + 1).starts_with(prefix),
            None => false,
        }
    }

    fn truthy(&self, id: Option<usize>) -> bool {
        id.is_some_and(|i| self.doc.truthy(i))
    }

    /// `str(x or default)`.
    fn text_or(&self, id: Option<usize>, default: &str, limit: usize) -> String {
        if self.truthy(id) { self.str_of(id, limit) } else { default.to_string() }
    }

    /// `_number(value, what)`.
    fn number(&self, id: Option<usize>, default: f64, what: &str) -> Result<f64> {
        let not_number = || err(format!("{what} is not a number"));
        let number = match id.map(|i| self.doc.node(i)) {
            None => default,
            Some(Node::Int(i)) => match i.to_f64() {
                Some(x) if x.is_finite() => x,
                _ => return Err(not_number()),
            },
            Some(Node::Float(f)) => *f,
            Some(Node::Str(s)) => py::parse_float(s).ok_or_else(not_number)?,
            Some(_) => return Err(not_number()),
        };
        if !number.is_finite() {
            return Err(err(format!("{what} is out of range")));
        }
        Ok(number)
    }

    /// `_rt(value, what)`: (value, exact rate).
    fn rt(&self, id: Option<usize>, what: &str) -> Result<(Q, Q)> {
        let id = self.dict(id).filter(|i| self.schema_starts(Some(*i), "RationalTime"));
        let Some(id) = id else { return Err(err(format!("{what} is not a RationalTime"))) };
        let rate = self.number(self.doc.get(id, "rate"), 0.0, what)?;
        let amount = self.number(self.doc.get(id, "value"), 0.0, what)?;
        exact_rt(rate, amount, what)
    }

    fn seconds(&self, id: Option<usize>, what: &str) -> Result<Q> {
        let (amount, rate) = self.rt(id, what)?;
        Ok(amount / rate)
    }

    fn range(&self, id: Option<usize>, what: &str) -> Result<(Q, Q)> {
        let Some(id) = self.dict(id) else { return Err(err(format!("{what} is missing"))) };
        Ok((self.seconds(self.doc.get(id, "start_time"), what)?, self.seconds(self.doc.get(id, "duration"), what)?))
    }

    /// `_read_marker`: {time, name, note, color, duration} with `origin` subtracted.
    fn marker(&self, marker: usize, origin: &Q, warnings: &mut Vec<String>) -> Option<Value> {
        let range = self.get(self.dict(Some(marker)), "marked_range");
        let Ok((at, length)) = self.range(range, "marker") else {
            warnings.push("A marker with an unreadable range was skipped.".into());
            return None;
        };
        let mut found = Map::new();
        found.insert("time".into(), jf(ratio::to_f64(&(at - origin))));
        let name = self.text_or(self.doc.get(marker, "name"), "Marker", 500);
        found.insert("name".into(), json!(pystr::take(&name, 500)));
        if let Some(comment) = self.doc.get(marker, "comment").and_then(|c| self.doc.as_str(c))
            && !pystr::strip(comment).is_empty()
        {
            found.insert("note".into(), json!(pystr::take(comment, 4000)));
        }
        let color_id = self.doc.get(marker, "color");
        let color = if self.truthy(color_id) { pystr::upper(&self.str_of(color_id, 16)) } else { String::new() };
        if let Some(color) = from_otio(&color) {
            found.insert("color".into(), json!(color));
        }
        if length > Q::zero() {
            found.insert("duration".into(), jf(ratio::to_f64(&length)));
        }
        Some(Value::Object(found))
    }
}

/// `_size(value, default)`.
fn size(doc: &Doc, id: Option<usize>, default: i64) -> i64 {
    match id.map(|i| doc.node(i)) {
        Some(Node::Int(v)) => match v.to_i64() {
            Some(n) if (16..=16384).contains(&n) => n,
            _ => default,
        },
        _ => default,
    }
}

/// `[VA](\d{1,2})` over the whole name: its number.
fn track_number(name: &str) -> Option<i64> {
    let mut chars = name.chars();
    if !matches!(chars.next(), Some('V' | 'A')) {
        return None;
    }
    let digits: Vec<u32> = chars.map(py::decimal_digit).collect::<Option<Vec<u32>>>()?;
    if digits.is_empty() || digits.len() > 2 {
        return None;
    }
    Some(digits.iter().fold(0i64, |n, d| n * 10 + *d as i64))
}

struct MediaRecord {
    map: Map<String, Value>,
}

/// `otio.read(data, budget)`.
pub fn read(data: &[u8], budget: &mut Budget, roots: &MediaRoots) -> Result<Value> {
    if data.len() > MAX_OTIO_BYTES {
        return Err("The OTIO file is larger than 30 MB".into());
    }
    let doc = match otio_json::loads(data) {
        Ok(doc) => doc,
        Err(LoadError::Decode(message)) => return Err(err(format!("The OTIO file is not valid JSON: {message}"))),
        Err(LoadError::Value(message)) => return Err(err(message)),
    };
    let r = Reader { doc: &doc };
    let root = Some(doc.root);
    if !doc.is_dict(doc.root) || !r.schema_starts(root, "Timeline.") {
        return Err("The OTIO file does not hold a Timeline".into());
    }
    let stack = r.dict(r.get(root, "tracks"));
    let children = r.get(stack, "children").filter(|c| matches!(doc.node(*c), Node::List(_)));
    let (Some(stack), Some(children)) = (stack, children) else {
        return Err("The OTIO timeline has no tracks".into());
    };
    let splice = r.dict(r.get(r.dict(r.get(root, "metadata")), "splice"));
    let global = r.get(root, "global_start_time");
    let (start, rate) = if r.truthy(global) { r.rt(global, "global start")? } else { (Q::zero(), q(25)) };
    let rate = timecode::snap_rate(timecode::parse_rate_q(&rate)).unwrap_or(rate);
    let mut warnings: Vec<String> = Vec::new();
    let mut clips: Vec<Value> = Vec::new();
    let mut media: Vec<MediaRecord> = Vec::new();
    let mut media_index: HashMap<String, usize> = HashMap::new();
    let mut markers: Vec<Value> = Vec::new();
    let (mut video_count, mut audio_count) = (0i64, 0i64);
    for &track in doc.list(children).iter().take(128) {
        budget.tick(1)?;
        if !doc.is_dict(track) || !r.schema_starts(Some(track), "Track.") {
            warnings.push("A nested stack or unknown track type was not imported.".into());
            continue;
        }
        let kind_id = doc.get(track, "kind");
        let audio = kind_id.and_then(|k| doc.as_str(k)) == Some("Audio");
        let kind = if audio { "audio" } else { "video" };
        let counted = if audio {
            audio_count += 1;
            audio_count
        } else {
            video_count += 1;
            video_count
        };
        let track_name = r.text_or(doc.get(track, "name"), "", 8);
        let number = track_number(&track_name).unwrap_or(counted);
        let mut cursor = Q::zero();
        let mut pending: Option<usize> = None;
        let items = doc.get(track, "children").map(|c| doc.list(c)).unwrap_or(&[]);
        for &item in items.iter().take(20000) {
            budget.tick(1)?;
            if !doc.is_dict(item) {
                warnings.push("A track item that is not an object was skipped.".into());
                continue;
            }
            let item_id = Some(item);
            let schema = r.schema(item_id);
            if schema.starts_with("Transition.") {
                pending = Some(item);
                continue;
            }
            let name_id = doc.get(item, "name");
            let (source_start, duration) =
                match r.range(doc.get(item, "source_range"), &format!("{} source range", r.str_of(name_id, FULL))) {
                    Ok(found) => found,
                    Err(error) => {
                        warnings.push(format!("{}: {error}; skipped.", r.text_or(name_id, "An item", FULL)));
                        pending = None;
                        continue;
                    }
                };
            if schema.starts_with("Gap.") {
                cursor += duration;
                pending = None;
                continue;
            }
            if !schema.starts_with("Clip.") {
                let shown = if r.truthy(name_id) { r.str_of(name_id, FULL) } else { schema.clone() };
                warnings.push(format!("{shown}: {schema} items are not supported; left as a gap."));
                cursor += duration;
                pending = None;
                continue;
            }
            let meta = r.dict(r.get(r.dict(doc.get(item, "metadata")), "splice"));
            let meta_get = |key: &str| r.get(meta, key);
            let reference = {
                let single = doc.get(item, "media_reference");
                if r.truthy(single) {
                    r.dict(single)
                } else {
                    let active = doc.get(item, "active_media_reference_key");
                    let key = match active {
                        None => Some("DEFAULT_MEDIA".to_string()),
                        Some(a) => doc.as_str(a).map(str::to_string),
                    };
                    match key {
                        Some(key) => r.dict(r.get(r.dict(doc.get(item, "media_references")), &key)),
                        None => None,
                    }
                }
            };
            let clip_name = pystr::take(&r.text_or(name_id, "Clip", 240), 240).to_string();
            let enabled = !doc.get(item, "enabled").is_some_and(|e| matches!(doc.node(e), Node::Bool(false)));
            let mut clip = Map::new();
            clip.insert("name".into(), json!(clip_name));
            if r.truthy(meta_get("embeddedFrom")) {
                cursor += duration;
                pending = None;
                continue;
            }
            let ref_schema_is = |prefix: &str| r.schema_starts(reference, prefix);
            let mut origin = Q::zero();
            let is_title = ref_schema_is("GeneratorReference")
                && r.get(reference, "generator_kind").and_then(|g| doc.as_str(g)) == Some("SpliceTitle");
            if is_title {
                let placed = meta_get("trackNumber").and_then(|p| match doc.node(p) {
                    Node::Int(v) => v.to_i64().filter(|n| *n > 0 && *n <= 99),
                    _ => None,
                });
                let title_id = meta_get("title");
                let text = if r.truthy(title_id) {
                    r.str_of(title_id, FULL)
                } else {
                    let param = r.get(r.dict(r.get(reference, "parameters")), "text");
                    if r.truthy(param) { r.str_of(param, FULL) } else { String::new() }
                };
                clip.insert("kind".into(), json!("title"));
                clip.insert("text".into(), json!(text));
                clip.insert("track".into(), json!(placed.unwrap_or(number)));
                if let Some(style) = meta_get("titleStyle").filter(|s| doc.is_dict(*s)) {
                    clip.insert("titleStyle".into(), doc.to_value(style, 64));
                }
            } else if ref_schema_is("ExternalReference") {
                let target = r.get(reference, "target_url");
                let url = if r.truthy(target) { r.str_of(target, FULL) } else { String::new() };
                let path = match path_from_url(&url) {
                    Ok(p) => p,
                    Err(error) => {
                        warnings.push(format!("{clip_name}: {error}"));
                        String::new()
                    }
                };
                let ref_name_id = r.get(reference, "name");
                let ref_name = if r.truthy(ref_name_id) { r.str_of(ref_name_id, FULL) } else { String::new() };
                let key = if !path.is_empty() {
                    path.clone()
                } else if !ref_name.is_empty() {
                    ref_name.clone()
                } else {
                    clip_name.clone()
                };
                let available = r.dict(r.get(reference, "available_range"));
                let mut length: Option<Q> = None;
                if available.is_some()
                    && let Ok((o, l)) = r.range(available, "available range")
                {
                    origin = o;
                    length = Some(l);
                }
                match media_index.get(&key) {
                    None => {
                        let media_rate = match available {
                            Some(a) => {
                                r.rt(doc.get(a, "start_time"), "rate").map(|(_, m)| m).unwrap_or_else(|_| rate.clone())
                            }
                            None => rate.clone(),
                        };
                        let mut record = Map::new();
                        record.insert("key".into(), json!(key));
                        let shown = if !ref_name.is_empty() {
                            ref_name.clone()
                        } else {
                            let base = media::base_name(&path);
                            if base.is_empty() { clip_name.clone() } else { base }
                        };
                        record.insert("name".into(), json!(shown));
                        record.insert("path".into(), json!(path));
                        record.insert("kind".into(), json!(kind));
                        record.insert(
                            "duration".into(),
                            match &length {
                                Some(l) if !l.is_zero() => jf(ratio::to_f64(l)),
                                _ => Value::Null,
                            },
                        );
                        record.insert("rate".into(), json!(timecode::rate_text(&media_rate)));
                        if available.is_some() && kind == "video" {
                            let frames: BigInt = ratio::round_half_even(&(&origin * &media_rate));
                            if let Ok(tc) = timecode::frames_timecode_big(&frames, &media_rate, false) {
                                record.insert("timecode".into(), json!(tc));
                            }
                        }
                        media_index.insert(key.clone(), media.len());
                        media.push(MediaRecord { map: record });
                    }
                    Some(at) => {
                        if kind == "video" {
                            media[*at].map.insert("kind".into(), json!("video"));
                        }
                    }
                }
                let (mut speed, mut reverse) = (1.0f64, false);
                for &effect in r.get(item_id, "effects").map(|e| doc.list(e)).unwrap_or(&[]) {
                    if !doc.is_dict(effect) {
                        continue;
                    }
                    if r.schema_starts(Some(effect), "LinearTimeWarp") {
                        let scalar = match r.number(doc.get(effect, "time_scalar"), 1.0, "speed") {
                            Ok(s) => s,
                            Err(error) => {
                                warnings.push(format!("{clip_name}: {error}; played at normal speed."));
                                continue;
                            }
                        };
                        if scalar.abs() > MAX_SPEED || (0.0 < scalar.abs() && scalar.abs() < 1.0 / MAX_SPEED) {
                            warnings.push(format!(
                                "{clip_name}: speed {}x is out of range; played at normal speed.",
                                py::g(scalar)
                            ));
                            continue;
                        }
                        speed = if scalar.abs() != 0.0 { scalar.abs() } else { 1.0 };
                        reverse = scalar < 0.0;
                    } else {
                        let effect_name = doc.get(effect, "effect_name");
                        let shown = if r.truthy(effect_name) {
                            r.str_of(effect_name, FULL)
                        } else {
                            r.str_of(doc.get(effect, "OTIO_SCHEMA"), FULL)
                        };
                        warnings.push(format!("{clip_name}: effect {shown} was not imported."));
                    }
                }
                let placed: Option<BigInt> = meta_get("trackNumber").and_then(|p| match doc.node(p) {
                    Node::Int(v) if !v.is_zero() => Some(v.clone()),
                    Node::Bool(true) => Some(BigInt::one()),
                    _ => None,
                });
                let track_value = match placed {
                    Some(p) if p.is_negative() == audio => Value::from(
                        p.to_i64()
                            .unwrap_or(if p.is_negative() { i64::MIN } else { i64::MAX })
                            .clamp(-(1 << 62), 1 << 62),
                    ),
                    _ => json!(if audio { -number } else { number }),
                };
                clip.insert("kind".into(), json!(kind));
                clip.insert("media".into(), json!(key));
                clip.insert("speed".into(), jf(speed));
                clip.insert("reverse".into(), json!(reverse));
                clip.insert("track".into(), track_value);
                clip.insert("in".into(), jf(ratio::to_f64(&(&source_start - &origin))));
                if kind == "video" {
                    clip.insert("embeddedAudio".into(), json!(r.truthy(meta_get("embeddedAudio"))));
                }
            } else {
                warnings.push(format!("{clip_name}: its media reference is missing; left as a gap."));
                cursor += duration;
                pending = None;
                continue;
            }
            for key in ["volume", "opacity", "fadeIn", "fadeOut", "transform", "linkGroup"] {
                if let Some(value) = meta_get(key) {
                    clip.insert(key.into(), doc.to_value(value, 64));
                }
            }
            let clip_kind = clip.get("kind").and_then(Value::as_str).unwrap_or("");
            if clip_kind == "video" || clip_kind == "audio" {
                let list = r.get(item_id, "markers").map(|m| doc.list(m)).unwrap_or(&[]);
                let found: Vec<Value> =
                    list.iter().take(1000).filter_map(|m| r.marker(*m, &origin, &mut warnings)).collect();
                if !found.is_empty() {
                    clip.insert("markers".into(), Value::Array(found));
                }
            }
            if let Some(keyframes) = meta_get("keyframes").filter(|k| doc.is_dict(*k)) {
                clip.insert("keyframes".into(), doc.to_value(keyframes, 64));
            }
            if let Some(transition) = pending.take() {
                let parsed = (|| -> Result<Value> {
                    let before = r.seconds(doc.get(transition, "in_offset"), "transition in offset")?;
                    let after = r.seconds(doc.get(transition, "out_offset"), "transition out offset")?;
                    let splice_meta = r.dict(r.get(r.dict(doc.get(transition, "metadata")), "splice"));
                    let kind_name = match r.get(splice_meta, "kind") {
                        None => Some("dissolve"),
                        Some(k) => doc.as_str(k),
                    };
                    let kind_name =
                        kind_name.filter(|k| ["dissolve", "wipe", "fade"].contains(k)).unwrap_or("dissolve");
                    Ok(json!({
                        "transition": kind_name,
                        "transitionDuration": jf(ratio::to_f64(&(&before + &after))),
                        "transitionBefore": jf(ratio::to_f64(&before)),
                    }))
                })();
                match parsed {
                    Ok(t) => {
                        clip.insert("transition".into(), t);
                    }
                    Err(error) => warnings.push(format!("{clip_name}: transition {error}; imported as a cut.")),
                }
            }
            clip.insert("start".into(), jf(ratio::to_f64(&cursor)));
            clip.insert("duration".into(), jf(ratio::to_f64(&duration)));
            clip.insert("enabled".into(), json!(enabled));
            clips.push(Value::Object(clip));
            cursor += duration;
        }
    }
    for &marker in r.get(Some(stack), "markers").map(|m| doc.list(m)).unwrap_or(&[]) {
        if let Some(found) = r.marker(marker, &Q::zero(), &mut warnings) {
            markers.push(found);
        }
    }
    let width = size(&doc, r.get(splice, "width"), 1920);
    let height = size(&doc, r.get(splice, "height"), 1080);
    let start_frames = if start >= Q::zero() {
        let rounded = ratio::round_half_even(&start);
        Some(match rounded.to_i64() {
            Some(f) => StartFrames::Frames(f),
            None => StartFrames::Exact(ratio::qi(&rounded)),
        })
    } else {
        None
    };
    let name_id = r.get(root, "name");
    let drop = r.get(splice, "dropFrame").is_some_and(|d| matches!(doc.node(d), Node::Bool(true)));
    project::build_project(
        Timeline {
            name: r.text_or(name_id, "Imported OTIO", FULL),
            rate,
            width,
            height,
            media: media.into_iter().map(|m| Value::Object(m.map)).collect(),
            clips,
            markers,
            warnings,
            start_frames,
            drop: Some(drop),
        },
        roots,
    )
}
