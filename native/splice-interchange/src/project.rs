//! A Splice project from a timeline read out of FCPXML, FCP 7 XML, an EDL or OTIO (the
//! reference's `interchange/project.py`, `build_project`).
//!
//! Readers hand over plain records: media (`key`, `name`, `path`, `kind`, `duration` and the
//! timecode facts the file had) and clips in seconds with a track number (`"audio-auto"` asks for
//! the first free sound track). Sources inside Splice's own media folders play at once; every
//! other source arrives offline with its original path. Every reader warning becomes a
//! `compatibilityWarnings` entry.

use num_traits::ToPrimitive;
use serde_json::{Map, Value, json};
use splice_model::validate::{MARKER_NAME_LIMIT, MARKER_NOTE_LIMIT, text_within};

use crate::cut::{InterchangeError, Result};
use crate::media::{self, MediaRoots};
use crate::py::{self, get, jf};
use crate::ratio::{self, Q};
use crate::timecode;

/// Most clips an import makes.
pub const MAX_IMPORT_CLIPS: usize = 20_000;
/// Most tracks of each kind.
pub const MAX_TRACKS: i64 = 64;
/// A clip must end within 24 hours of the timeline start.
pub const MAX_TIMELINE_SECONDS: f64 = 24.0 * 3600.0;
/// And start within a week of its source's first frame.
pub const MAX_SOURCE_SECONDS: f64 = 7.0 * 24.0 * 3600.0;
const KEYFRAME_KEYS: [&str; 6] = ["opacity", "x", "y", "scale", "rotation", "volume"];
const LIMITS: [(&str, f64, f64); 5] = [
    ("volume", 0.0, 200.0),
    ("opacity", 0.0, 100.0),
    ("fadeIn", 0.0, 7200.0),
    ("fadeOut", 0.0, 7200.0),
    ("pan", -100.0, 100.0),
];
const TRANSFORM: [(&str, f64, f64); 4] =
    [("x", -100.0, 100.0), ("y", -100.0, 100.0), ("scale", 10.0, 400.0), ("rotation", -180.0, 180.0)];
/// Spans already placed on each `(side, track)`.
type Busy = Vec<((i64, i64), Vec<(f64, f64)>)>;
const MARKER_COLORS: [&str; 8] = ["green", "red", "purple", "orange", "yellow", "white", "blue", "cyan"];

/// The style keys the reference reads, by its own rules.
const REFERENCE_STYLE: [&str; 6] = ["fontFamily", "color", "align", "fontSize", "x", "y"];

fn transform_label(key: &str) -> &str {
    match key {
        "x" => "horizontal position %",
        "y" => "vertical position %",
        "scale" => "scale %",
        "rotation" => "rotation (degrees)",
        "opacity" => "opacity %",
        "volume" => "volume %",
        other => other,
    }
}

fn keyframe_limits(key: &str) -> (f64, f64) {
    match key {
        "opacity" => (0.0, 100.0),
        "volume" => (0.0, 200.0),
        other => {
            TRANSFORM.iter().find(|(k, _, _)| *k == other).map(|(_, l, h)| (*l, *h)).unwrap_or((f64::MIN, f64::MAX))
        }
    }
}

/// `_seconds(value)`: a finite float rounded to 9 decimals.
fn seconds(value: &Value) -> Result<f64> {
    match py::float_of(value) {
        Some(x) if x.is_finite() => Ok(py::round_to(x, 9)),
        Some(_) => Err(InterchangeError("non-finite time".into())),
        None => Err(InterchangeError(format!("could not convert {} to float", py::repr_value(value)))),
    }
}

fn text(value: &Value, limit: usize) -> String {
    py::clean(value, limit)
}

/// `_clean_effects(clip, warnings)`: only well-typed, in-range values reach Splice; anything
/// else is dropped or limited with a warning.
pub fn clean_effects(clip: &Value, warnings: &mut Vec<String>) -> Map<String, Value> {
    let name = if py::truthy(get(clip, "name")) { py::str_of(get(clip, "name")) } else { "A clip".into() };
    let mut out = Map::new();
    for (key, low, high) in LIMITS {
        let value = get(clip, key);
        if value.is_null() {
            continue;
        }
        let Some(number) = py::finite(value) else {
            warnings.push(format!("{name}: {key} is not a number and was not imported."));
            continue;
        };
        if !(low <= number && number <= high) {
            warnings.push(format!(
                "{name}: {key} {} is outside {}-{} and was limited.",
                py::g(number),
                py::g(low),
                py::g(high)
            ));
        }
        out.insert(key.into(), jf(number.max(low).min(high)));
    }
    let transform = get(clip, "transform");
    if !transform.is_null() {
        let values: Vec<Option<f64>> = TRANSFORM
            .iter()
            .map(|(k, _, _)| if transform.is_object() { py::finite(get(transform, k)) } else { None })
            .collect();
        if values.iter().all(Option::is_some) {
            let mut clamped = Map::new();
            for ((key, low, high), value) in TRANSFORM.iter().zip(values) {
                let v = value.unwrap_or_default();
                if !(*low <= v && v <= *high) {
                    warnings.push(format!(
                        "{name}: {} {} is outside Splice's {} to {} and was set to {}.",
                        transform_label(key),
                        py::g(v),
                        py::g(*low),
                        py::g(*high),
                        py::g(v.max(*low).min(*high))
                    ));
                }
                clamped.insert((*key).into(), jf(v.max(*low).min(*high)));
            }
            out.insert("transform".into(), Value::Object(clamped));
        } else {
            warnings.push(format!("{name}: its transform is incomplete and was not imported."));
        }
    }
    if let Some(keyframes) = get(clip, "keyframes").as_object() {
        let mut cleaned = Map::new();
        for (key, points) in keyframes {
            let Some(points) = points.as_array().filter(|_| KEYFRAME_KEYS.contains(&key.as_str())) else {
                warnings.push(format!(
                    "{name}: keyframes for \"{}\" are not supported and were not imported.",
                    py::clean_text(key, 40)
                ));
                continue;
            };
            if points.len() > 2000 {
                // the reference drops these silently; Splice keeps 2,000 keys a property
                let dropped = &points[2000..];
                let times: Vec<f64> = dropped.iter().filter_map(|p| py::finite(get(p, "time"))).collect();
                let span = match (times.iter().copied().reduce(f64::min), times.iter().copied().reduce(f64::max)) {
                    (Some(a), Some(b)) => format!(" (from {} s to {} s)", py::g(a), py::g(b)),
                    _ => String::new(),
                };
                warnings.push(format!(
                    "{name}: {} of its {} {} keyframes, those after the first 2000{span}, were not imported (Splice keeps \
                     2000 a property).",
                    dropped.len(),
                    points.len(),
                    transform_label(key)
                ));
            }
            let mut good: Vec<(f64, f64)> = points
                .iter()
                .take(2000)
                .filter(|p| p.is_object())
                .filter_map(|p| Some((py::finite(get(p, "time"))?, py::finite(get(p, "value"))?)))
                .map(|(t, v)| (if t > 0.0 { t } else { 0.0 }, v))
                .collect();
            let (low, high) = keyframe_limits(key);
            let outside: Vec<f64> = good.iter().map(|(_, v)| *v).filter(|v| !(low <= *v && *v <= high)).collect();
            if !outside.is_empty() {
                let n = outside.len();
                let min = outside.iter().copied().fold(f64::INFINITY, f64::min);
                let max = outside.iter().copied().fold(f64::NEG_INFINITY, f64::max);
                warnings.push(format!(
                    "{name}: {n} {} keyframe{} outside Splice's {} to {} (from {} to {}) {} limited.",
                    transform_label(key),
                    if n != 1 { "s" } else { "" },
                    py::g(low),
                    py::g(high),
                    py::g(min),
                    py::g(max),
                    if n != 1 { "were" } else { "was" }
                ));
                for point in good.iter_mut() {
                    point.1 = point.1.max(low).min(high);
                }
            }
            if !good.is_empty() {
                cleaned.insert(
                    key.clone(),
                    Value::Array(good.into_iter().map(|(t, v)| json!({"time": jf(t), "value": jf(v)})).collect()),
                );
            }
        }
        if !cleaned.is_empty() {
            out.insert("keyframes".into(), Value::Object(cleaned));
        }
    }
    if let Some(group) = get(clip, "linkGroup").as_str().filter(|g| !g.is_empty()) {
        out.insert("linkGroup".into(), Value::from(py::clean_text(group, 128)));
    }
    if let Some(style) = get(clip, "titleStyle").as_object() {
        let style = Value::Object(style.clone());
        let mut clean_style = Map::new();
        if let Some(font) = get(&style, "fontFamily").as_str() {
            clean_style.insert("fontFamily".into(), Value::from(py::clean_text(font, 80)));
        }
        if let Some(color) = get(&style, "color").as_str()
            && color.len() == 7
            && color.starts_with('#')
            && color[1..].bytes().all(|b| b.is_ascii_hexdigit())
        {
            clean_style.insert("color".into(), Value::from(color));
        }
        if let Some(align) = get(&style, "align").as_str().filter(|a| ["left", "center", "right"].contains(a)) {
            clean_style.insert("align".into(), Value::from(align));
        }
        for (key, low, high) in [("fontSize", 1.0, 50.0), ("x", 0.0, 100.0), ("y", 0.0, 100.0)] {
            if let Some(n) = py::finite(get(&style, key)) {
                clean_style.insert(key.into(), jf(n.max(low).min(high)));
            }
        }
        // The keys native adds to the reference's.
        if let Some(own) = style.as_object() {
            let new = splice_model::edit::titles::clean_style(own);
            clean_style.extend(new.into_iter().filter(|(k, _)| !REFERENCE_STYLE.contains(&k.as_str())));
        }
        if !clean_style.is_empty() {
            out.insert("titleStyle".into(), Value::Object(clean_style));
        }
    }
    out
}

/// Each distinct warning once, in first-seen order, with how many times it occurred.
pub fn counted(warnings: &[String], limit: usize) -> Vec<String> {
    let mut counts: Vec<(&String, usize)> = Vec::new();
    for warning in warnings {
        match counts.iter_mut().find(|(w, _)| *w == warning) {
            Some(slot) => slot.1 += 1,
            None => counts.push((warning, 1)),
        }
    }
    counts
        .into_iter()
        .map(|(w, n)| if n == 1 { py::clean_text(w, 1000) } else { format!("{} ({n} times)", py::clean_text(w, 980)) })
        .take(limit)
        .collect()
}

fn marker(record: &Value, identity: String, limit_time: f64) -> Option<Value> {
    if !record.is_object() {
        return None;
    }
    let at = py::finite(get(record, "time"))?;
    if !(0.0 <= at && at <= limit_time + 1e-6) {
        return None;
    }
    let name_value = if py::truthy(get(record, "name")) { get(record, "name").clone() } else { Value::from("Marker") };
    let mut name = text(&name_value, MARKER_NAME_LIMIT);
    if name.is_empty() {
        name = "Marker".into();
    }
    let mut out = Map::new();
    out.insert("id".into(), Value::from(identity));
    // (A longer one would have the whole timeline refused.)
    out.insert("name".into(), Value::from(text_within(&name, MARKER_NAME_LIMIT)));
    out.insert("time".into(), jf(py::round_to(at, 9)));
    let note =
        if py::truthy(get(record, "note")) { text(get(record, "note"), MARKER_NOTE_LIMIT) } else { String::new() };
    if !py::strip(&note).is_empty() {
        out.insert("note".into(), Value::from(text_within(&note, MARKER_NOTE_LIMIT)));
    }
    if let Some(color) = get(record, "color").as_str().filter(|c| MARKER_COLORS.contains(c)) {
        out.insert("color".into(), Value::from(color));
    }
    if let Some(length) = py::finite(get(record, "duration"))
        && length != 0.0
        && 0.0 < length
        && length <= 24.0 * 3600.0
    {
        out.insert("duration".into(), jf(py::round_to(length, 9)));
    }
    Some(Value::Object(out))
}

/// A sequence start timecode a reader found: whole frames, or an exact rational count.
#[derive(Debug, Clone)]
pub enum StartFrames {
    /// Whole frames.
    Frames(i64),
    /// A count that may not be whole (rounded half to even).
    Exact(Q),
}

/// Everything a reader found, for [`build_project`].
#[derive(Debug, Clone, Default)]
pub struct Timeline {
    /// Sequence name.
    pub name: String,
    /// Sequence rate.
    pub rate: Q,
    /// Frame width.
    pub width: i64,
    /// Frame height.
    pub height: i64,
    /// Media records.
    pub media: Vec<Value>,
    /// Clip records.
    pub clips: Vec<Value>,
    /// Sequence marker records.
    pub markers: Vec<Value>,
    /// Reader warnings.
    pub warnings: Vec<String>,
    /// Start timecode.
    pub start_frames: Option<StartFrames>,
    /// Drop-frame start timecode.
    pub drop: Option<bool>,
}

/// Splice's project for an imported timeline.
pub fn build_project(timeline: Timeline, roots: &MediaRoots) -> Result<Value> {
    let Timeline { name, rate, width, height, media, clips, markers, mut warnings, start_frames, drop } = timeline;
    if clips.len() > MAX_IMPORT_CLIPS {
        return Err(format!("The timeline has more than {MAX_IMPORT_CLIPS} clips").into());
    }
    let mut ids: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    let mut items: Vec<Map<String, Value>> = Vec::new();
    for record in &media {
        let identity = format!("m{}", items.len() + 1);
        ids.insert(py::repr_value(get(record, "key")), items.len());
        let path = get(record, "path").as_str().unwrap_or("").to_string();
        let src = roots.playable(&path);
        let name_value = if py::truthy(get(record, "name")) {
            get(record, "name").clone()
        } else if !media::base_name(&path).is_empty() {
            Value::from(media::base_name(&path))
        } else {
            Value::from(identity.clone())
        };
        let mut item = Map::new();
        item.insert("id".into(), Value::from(identity.clone()));
        item.insert("name".into(), Value::from(text(&name_value, 240)));
        item.insert("src".into(), Value::from(src.clone()));
        item.insert("thumb".into(), Value::from(""));
        item.insert(
            "type".into(),
            Value::from(if get(record, "kind").as_str() == Some("audio") { "audio" } else { "video" }),
        );
        item.insert("duration".into(), jf(0.0));
        let shown_path = if !path.is_empty() {
            path.clone()
        } else if py::truthy(get(record, "name")) {
            py::str_of(get(record, "name"))
        } else {
            identity.clone()
        };
        item.insert("path".into(), Value::from(shown_path));
        item.insert("offline".into(), Value::from(src.is_empty()));
        if !path.is_empty() {
            item.insert("sourcePath".into(), Value::from(path.clone()));
        }
        for key in ["timecode", "rate", "dropFrame", "reel"] {
            match get(record, key) {
                Value::String(s) if !s.is_empty() => {
                    item.insert(key.into(), Value::from(py::clean_text(s, 64)));
                }
                Value::Bool(b) => {
                    item.insert(key.into(), Value::from(*b));
                }
                _ => {}
            }
        }
        if py::truthy(get(record, "duration")) {
            item.insert("duration".into(), jf(seconds(get(record, "duration"))?));
        }
        if !src.is_empty() {
            item.insert("originalSrc".into(), Value::from(src));
        }
        items.push(item);
    }
    let mut out: Vec<Value> = Vec::new();
    let mut busy: Busy = Vec::new();
    let mut ordered: Vec<&Value> = clips.iter().collect();
    let key_start = |c: &Value| py::float_of(get(c, "start")).unwrap_or(0.0);
    ordered.sort_by(|a, b| {
        key_start(a)
            .partial_cmp(&key_start(b))
            .unwrap_or(std::cmp::Ordering::Equal)
            .then((get(a, "kind").as_str() == Some("audio")).cmp(&(get(b, "kind").as_str() == Some("audio"))))
    });
    for (index, clip) in ordered.into_iter().enumerate() {
        let start = seconds(get(clip, "start"))?;
        let duration = seconds(get(clip, "duration"))?;
        let label = if py::truthy(get(clip, "name")) { py::str_of(get(clip, "name")) } else { "A clip".into() };
        let kind = get(clip, "kind").as_str().unwrap_or("video").to_string();
        if duration <= 0.0 {
            warnings.push(format!("{label} has no length and was skipped."));
            continue;
        }
        if start < 0.0 {
            warnings.push(format!("{label} starts before the timeline start and was skipped."));
            continue;
        }
        let source_in = if kind != "title" {
            let value = get(clip, "in");
            if py::truthy(value) { seconds(value)? } else { 0.0 }
        } else {
            0.0
        };
        if start + duration > MAX_TIMELINE_SECONDS {
            warnings.push(format!(
                "{label} ends more than 24 hours into the timeline (Splice's limit; no real timeline is that long) and was skipped."
            ));
            continue;
        }
        if source_in > MAX_SOURCE_SECONDS {
            warnings.push(format!(
                "{label} starts more than a week into its source (Splice's limit; no real recording is that long) and was skipped."
            ));
            continue;
        }
        let side: i64 = if kind == "audio" { -1 } else { 1 };
        let requested = get(clip, "track");
        let mut track = match requested {
            Value::Number(n) if (n.is_i64() || n.is_u64()) => n.as_i64().unwrap_or(0),
            _ => 0,
        };
        if requested.as_str() == Some("audio-auto") || track == 0 || (track < 0) != (side < 0) {
            track = side;
        }
        let wanted = track;
        while busy.iter().any(|(k, spans)| {
            *k == (side, track)
                && spans.iter().any(|(begin, end)| start < end - 1e-6 && *begin < start + duration - 1e-6)
        }) {
            track += side;
        }
        if track.abs() > MAX_TRACKS {
            return Err(format!("The timeline needs more than {MAX_TRACKS} tracks").into());
        }
        if track != wanted && requested.as_str() != Some("audio-auto") {
            warnings.push(format!(
                "{} overlapped another clip on its track and was placed on {}{}.",
                if py::truthy(get(clip, "name")) { py::str_of(get(clip, "name")) } else { "A clip".into() },
                if side < 0 { 'A' } else { 'V' },
                track.abs()
            ));
        }
        match busy.iter_mut().find(|(k, _)| *k == (side, track)) {
            Some((_, spans)) => spans.push((start, start + duration)),
            None => busy.push(((side, track), vec![(start, start + duration)])),
        }
        let mut data = Map::new();
        data.insert("id".into(), Value::from(format!("c{}", index + 1)));
        data.insert("mediaId".into(), Value::Null);
        data.insert("start".into(), jf(start));
        data.insert("duration".into(), jf(duration));
        data.insert("in".into(), Value::from(0));
        data.insert("track".into(), Value::from(track));
        data.insert("type".into(), Value::from(kind.clone()));
        data.insert("title".into(), Value::from(""));
        data.insert("color".into(), json!({}));
        data.insert("volume".into(), Value::from(100));
        data.insert("transition".into(), Value::from("none"));
        if kind != "title" {
            let key = get(clip, "media");
            let item_index = *ids
                .get(&py::repr_value(key))
                .ok_or_else(|| InterchangeError(format!("KeyError: {}", py::repr_value(key))))?;
            let media_id = format!("m{}", item_index + 1);
            data.insert("mediaId".into(), Value::from(media_id.clone()));
            let clip_in = if py::has(clip, "in") { seconds(get(clip, "in"))? } else { 0.0 };
            let clip_in = if clip_in > 0.0 { clip_in } else { 0.0 };
            data.insert("in".into(), jf(clip_in));
            data.insert("color".into(), json!({"brightness": 100, "contrast": 100, "saturation": 100}));
            let item = items.get_mut(item_index);
            let speed_value = if py::has(clip, "speed") { get(clip, "speed").clone() } else { Value::from(1) };
            let speed = py::finite(&speed_value).filter(|s| *s != 0.0).unwrap_or(1.0);
            let limited = speed.clamp(0.1, 16.0);
            let used = clip_in + duration * limited;
            if let Some(item) = item {
                let current = item.get("duration").and_then(Value::as_f64).unwrap_or(0.0);
                item.insert("duration".into(), jf(current.max(py::round_to(used, 9))));
            }
            if (speed - 1.0).abs() > 1e-9 {
                data.insert("speed".into(), jf(py::round_to(limited, 6)));
                if !(0.1..=16.0).contains(&speed) {
                    warnings.push(format!(
                        "{}: speed {}x is outside Splice's 0.1x-16x and was limited.",
                        py::str_of(get(clip, "name")),
                        py::g(speed)
                    ));
                }
            }
            if py::truthy(get(clip, "reverse")) {
                data.insert("reverse".into(), Value::from(true));
            }
            if kind == "video" {
                data.insert("embeddedAudio".into(), Value::from(py::truthy(get(clip, "embeddedAudio"))));
            }
        } else {
            let most = crate::cut::title_text_limit(get(clip, "titleStyle"));
            let title = text(get(clip, "text"), most);
            // (Blank lines and a tab at either end of a roll are part of how it goes past.)
            let moves = crate::cut::title_moves(get(clip, "titleStyle")) && !py::strip(&title).is_empty();
            let title = if moves { title } else { py::strip(&title).to_string() };
            data.insert("title".into(), Value::from(if title.is_empty() { "Title".to_string() } else { title }));
        }
        for (k, v) in clean_effects(clip, &mut warnings) {
            data.insert(k, v);
        }
        if py::is_false(get(clip, "enabled")) {
            data.insert("enabled".into(), Value::from(false));
            warnings.push(format!(
                "{} at {} s is disabled in the source timeline; Splice has no disabled state and plays it. Delete it if it should stay hidden.",
                if py::truthy(get(clip, "name")) { py::str_of(get(clip, "name")) } else { "A clip".into() },
                py::fixed(start, 2)
            ));
        }
        if kind != "title"
            && let Some(list) = get(clip, "markers").as_array()
        {
            let kept: Vec<Value> = list
                .iter()
                .take(1000)
                .enumerate()
                .filter_map(|(n, record)| {
                    marker(record, format!("c{}-marker-{}", index + 1, n + 1), MAX_SOURCE_SECONDS)
                })
                .collect();
            if !kept.is_empty() {
                data.insert("markers".into(), Value::Array(kept));
            }
        }
        let transition = get(clip, "transition");
        if transition.is_object()
            && get(transition, "transition").as_str().is_some_and(|t| ["dissolve", "wipe", "fade"].contains(&t))
        {
            let length = py::finite(get(transition, "transitionDuration"));
            let before = if py::has(transition, "transitionBefore") {
                py::finite(get(transition, "transitionBefore"))
            } else {
                Some(0.0)
            };
            match (length, before) {
                (Some(length), Some(before)) if length != 0.0 && length > 0.0 && 0.0 <= before && before <= length => {
                    data.insert("transition".into(), get(transition, "transition").clone());
                    data.insert("transitionDuration".into(), jf(length));
                    data.insert("transitionBefore".into(), jf(before));
                }
                _ => warnings.push(format!(
                    "{}: its transition has an invalid length and was imported as a cut.",
                    if py::truthy(get(clip, "name")) { py::str_of(get(clip, "name")) } else { "A clip".into() }
                )),
            }
        }
        out.push(Value::Object(data));
    }
    // A linked sound the file cuts under a transition of its picture: Splice would have it follow.
    let heard = splice_audio::follow::sounds_in(&out, ratio::to_f64(&rate));
    for (clip, heard) in out.iter_mut().zip(heard) {
        if get(clip, "type").as_str() == Some("audio") && matches!(heard, Some(Ok(h)) if h.follows.is_some()) {
            clip["audioTransition"] = Value::from("cut");
        }
    }
    let out_count = out.len();
    let used: Vec<String> = out.iter().filter_map(|c| get(c, "mediaId").as_str().map(str::to_string)).collect();
    let unused =
        items.iter().filter(|i| !used.iter().any(|u| Some(u.as_str()) == i.get("id").and_then(Value::as_str))).count();
    if unused > 0 {
        warnings.push(format!(
            "{unused} source{} the file lists but no imported clip uses {} left out.",
            if unused != 1 { "s" } else { "" },
            if unused != 1 { "were" } else { "was" }
        ));
        items.retain(|i| used.iter().any(|u| Some(u.as_str()) == i.get("id").and_then(Value::as_str)));
    }
    let total = out
        .iter()
        .map(|c| get(c, "start").as_f64().unwrap_or(0.0) + get(c, "duration").as_f64().unwrap_or(0.0))
        .fold(None, |acc: Option<f64>, x| Some(acc.map_or(x, |a| if x > a { x } else { a })))
        .unwrap_or(0.0);
    let video_tracks = out
        .iter()
        .filter(|c| get(c, "type").as_str() != Some("audio"))
        .filter_map(|c| get(c, "track").as_i64())
        .fold(4, i64::max);
    let audio_tracks = out
        .iter()
        .filter(|c| get(c, "type").as_str() == Some("audio"))
        .filter_map(|c| get(c, "track").as_i64())
        .map(|t| -t)
        .fold(3, i64::max);
    let name_value = if name.is_empty() { Value::from("Imported timeline") } else { Value::from(name) };
    let mut project_name = text(&name_value, 120);
    if project_name.is_empty() {
        project_name = "Imported timeline".into();
    }
    let kept_markers: Vec<Value> = markers
        .iter()
        .take(10000)
        .enumerate()
        .filter_map(|(i, record)| marker(record, format!("marker-{}", i + 1), total))
        .take(5000)
        .collect();
    let mut result = Map::new();
    result.insert("name".into(), Value::from(project_name));
    result.insert("width".into(), Value::from(width));
    result.insert("height".into(), Value::from(height));
    result.insert("fps".into(), jf(ratio::to_f64(&rate)));
    result.insert("media".into(), Value::Array(items.into_iter().map(Value::Object).collect()));
    result.insert("clips".into(), Value::Array(out));
    result.insert("captions".into(), json!([]));
    result.insert("markers".into(), Value::Array(kept_markers));
    result.insert("trackCounts".into(), json!({"video": video_tracks, "audio": audio_tracks}));
    result.insert("trackState".into(), json!({}));
    result.insert("duration".into(), if out_count == 0 { Value::from(0) } else { jf(total) });
    result.insert(
        "compatibilityWarnings".into(),
        Value::Array(counted(&warnings, 500).into_iter().map(Value::from).collect()),
    );
    let day = 24 * 3600 * ratio::to_f64(&rate).ceil() as i64;
    let start = match start_frames {
        Some(StartFrames::Frames(f)) => Some(Q::from_integer(f.into())),
        Some(StartFrames::Exact(q)) => Some(q),
        None => None,
    };
    if let Some(start) = start
        && start >= Q::from_integer(0.into())
        && start < Q::from_integer(day.into())
    {
        result.insert("startTimecode".into(), Value::from(ratio::round_half_even(&start).to_i64().unwrap_or(0)));
    }
    if timecode::is_drop_rate(&rate) {
        result.insert("dropFrame".into(), Value::from(drop.unwrap_or(false)));
    }
    Ok(Value::Object(result))
}
