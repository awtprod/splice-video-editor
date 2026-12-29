//! A Splice project as the frame-exact cut list every writer shares (the reference's
//! `interchange/cut.py`).
//!
//! Splice stores seconds. Record positions snap to the sequence's frame grid and source positions
//! to the source's own grid (the sequence grid for sound-only and still media), so every writer
//! emits the same frames. Anything a cut list cannot hold (grades, LUTs, pan, nested sequences,
//! Premiere-native effects) is recorded in [`Report`] against the clip, so writers add only what
//! their own format loses.

use std::collections::HashMap;

use num_bigint::BigInt;
use num_traits::{One, Signed, ToPrimitive, Zero};
use serde_json::Value;
use splice_audio::follow::Heard;
use splice_model::migrate;

use crate::media::{self, MediaRoots, ProbeBudget, Prober, Source};
use crate::py::{self, get, has};
use crate::ratio::{self, Q, q, qr};
use crate::timecode;

/// Most clips and sources an export takes.
pub const MAX_CLIPS: usize = 20_000;
/// Most keyframes per property.
pub const MAX_KEYFRAMES: usize = 2_000;
/// The transitions a cut list carries.
pub const TRANSITIONS: [&str; 3] = ["dissolve", "wipe", "fade"];
/// The animated properties a cut list carries.
pub const KEYFRAME_KEYS: [&str; 6] = ["opacity", "x", "y", "scale", "rotation", "volume"];
/// Splice's marker colours.
pub const MARKER_COLORS: [&str; 8] = ["green", "red", "purple", "orange", "yellow", "white", "blue", "cyan"];
/// Most clip markers per clip.
pub const MAX_CLIP_MARKERS: usize = 1000;
const RAW_SETTING_KEYS: [&str; 8] =
    ["iso", "exposure", "kelvin", "tint", "colorSpace", "gamma", "highlightRecovery", "debayer"];

/// What kind of refusal (the reference's exception classes; all are `ValueError`s there).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    /// `InterchangeError` or a reader's `ValueError`.
    Interchange,
    /// `xmlsafe.UnsafeXML`: refused for safety (size, elements, nesting, DTD features).
    UnsafeXml,
    /// `budget.BudgetExceeded`: out of time or visits, or cancelled.
    Budget,
}

/// A refused export or import, with the message the user sees.
#[derive(Debug, Clone, PartialEq)]
pub struct InterchangeError {
    /// The message.
    pub message: String,
    /// Which kind.
    pub kind: ErrorKind,
}

#[allow(non_snake_case)]
/// An [`ErrorKind::Interchange`] error.
pub fn InterchangeError(message: String) -> InterchangeError {
    InterchangeError { message, kind: ErrorKind::Interchange }
}

impl std::fmt::Display for InterchangeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for InterchangeError {}

impl From<String> for InterchangeError {
    fn from(message: String) -> InterchangeError {
        InterchangeError(message)
    }
}

impl From<&str> for InterchangeError {
    fn from(message: &str) -> InterchangeError {
        InterchangeError(message.to_string())
    }
}

impl From<crate::budget::BudgetExceeded> for InterchangeError {
    fn from(e: crate::budget::BudgetExceeded) -> InterchangeError {
        InterchangeError { message: e.0, kind: ErrorKind::Budget }
    }
}

impl From<crate::xml::XmlError> for InterchangeError {
    fn from(e: crate::xml::XmlError) -> InterchangeError {
        let kind =
            if matches!(e, crate::xml::XmlError::Unsafe(_)) { ErrorKind::UnsafeXml } else { ErrorKind::Interchange };
        InterchangeError { message: e.message().to_string(), kind }
    }
}

/// Result of interchange work.
pub type Result<T> = std::result::Result<T, InterchangeError>;

/// A transition into a clip.
#[derive(Debug, Clone, PartialEq)]
pub struct Transition {
    /// `dissolve`, `wipe` or `fade` (dip to black).
    pub kind: String,
    /// Length in frames.
    pub frames: i64,
    /// Frames before the cut.
    pub before: i64,
    /// A constant-power sound crossfade.
    pub power: bool,
}

/// One clip of the cut list.
#[derive(Debug, Clone)]
pub struct Event {
    /// The Splice clip id.
    pub id: String,
    /// `video`, `audio` or `title`.
    pub kind: String,
    /// Positive picture/title tracks, negative sound tracks.
    pub track: i64,
    /// Sequence frames from the export's first frame.
    pub record_in: i64,
    /// Length in frames.
    pub frames: i64,
    /// Index into [`Cut::sources`].
    pub source: Option<usize>,
    /// Seconds from the media file's first sample.
    pub source_in: Q,
    /// Constant speed.
    pub speed: Q,
    /// Plays backwards.
    pub reverse: bool,
    /// Display name.
    pub name: String,
    /// Plays.
    pub enabled: bool,
    /// A picture clip that also plays its own sound.
    pub embedded_audio: bool,
    /// The transition into it.
    pub transition: Option<Transition>,
    /// Volume in percent.
    pub volume: f64,
    /// Fade-in frames.
    pub fade_in: i64,
    /// Fade-out frames.
    pub fade_out: i64,
    /// key -> `[(frame from clip start, value)]`, in the clip's order.
    pub keyframes: Vec<(String, Vec<(i64, f64)>)>,
    /// x, y, scale, rotation (Splice units).
    pub transform: Transform,
    /// Opacity in percent.
    pub opacity: f64,
    /// Link group.
    pub link_group: Option<String>,
    /// Title text.
    pub text: String,
    /// Title style (an object).
    pub title_style: Value,
    /// Clip markers.
    pub markers: Vec<Marker>,
    /// The source audio stream it plays.
    pub audio_stream: Option<i64>,
    /// Channel mapping.
    pub channel_map: String,
    /// Pan.
    pub pan: f64,
    /// The exact source in point for sound.
    pub sound_in: Option<Q>,
    /// The sequence rate.
    pub rate: Q,
    /// The numeric fields (`volume`, `pan`, `opacity`, `x`, `y`, `scale`, `rotation`) whose
    /// reference value is a Python `int` (the default, or a limit it was clamped to) rather than
    /// a float; writers that dump the values keep the type.
    pub int_valued: Vec<&'static str>,
}

/// A clip's position, scale and rotation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Transform {
    /// Horizontal position, percent of the frame width.
    pub x: f64,
    /// Vertical position, percent of the frame height.
    pub y: f64,
    /// Scale in percent.
    pub scale: f64,
    /// Rotation in degrees.
    pub rotation: f64,
}

impl Transform {
    /// A property by name.
    pub fn get(&self, key: &str) -> f64 {
        match key {
            "x" => self.x,
            "y" => self.y,
            "scale" => self.scale,
            _ => self.rotation,
        }
    }
}

/// `_number(value, default, low, high)` with Python's result type: an `int` when the default
/// (an int) is used or the value is clamped to (or equals) a limit (`max(low, x)` and
/// `min(high, x)` return the int limit on a tie), else the float. Records `key` in `ints` then.
fn limited(ints: &mut Vec<&'static str>, key: &'static str, value: &Value, default: f64, low: f64, high: f64) -> f64 {
    match py::finite(value) {
        Some(x) if x > low && x < high => x,
        Some(x) => {
            ints.push(key);
            if x <= low { low } else { high }
        }
        None => {
            ints.push(key);
            default
        }
    }
}

impl Event {
    /// The text whose first line is a title's name: its own, or a roll's one short name.
    pub(crate) fn titled(&self) -> &str {
        if title_moves(&self.title_style) { &self.name } else { &self.text }
    }

    /// A numeric field as the reference's JSON writes it: an integer where its value is a
    /// Python `int` (see [`Event::int_valued`]), else a float.
    pub fn number_json(&self, key: &str, value: f64) -> Value {
        if self.int_valued.contains(&key) && value.fract() == 0.0 { Value::from(value as i64) } else { py::jf(value) }
    }

    /// The end frame.
    pub fn record_out(&self) -> i64 {
        self.record_in + self.frames
    }

    /// Seconds of source the clip consumes.
    pub fn source_span(&self) -> Q {
        q(self.frames) / &self.rate * &self.speed
    }

    /// The keyframes of one property.
    pub fn keys(&self, key: &str) -> Option<&Vec<(i64, f64)>> {
        self.keyframes.iter().find(|(k, _)| k == key).map(|(_, v)| v).filter(|v| !v.is_empty())
    }
}

/// A sequence or clip marker.
#[derive(Debug, Clone, PartialEq)]
pub struct Marker {
    /// Record frame from the export's first frame.
    pub frame: i64,
    /// Name.
    pub name: String,
    /// Splice id.
    pub id: String,
    /// Frames at the sequence rate (0 for a point marker).
    pub duration: i64,
    /// A Splice colour or empty.
    pub color: String,
    /// Note.
    pub note: String,
    /// A clip marker's position in its media file (seconds from the first sample).
    pub source: Option<Q>,
}

/// A Splice marker colour or empty.
pub fn marker_color(value: &Value) -> String {
    value.as_str().filter(|c| MARKER_COLORS.contains(c)).unwrap_or("").to_string()
}

/// What the formats could not represent, each entry naming the clip.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Report {
    /// The clips whose hidden parts (a face, a number plate) show in the exported timelines.
    pub uncovered: Vec<String>,
    /// Lost in every format.
    pub general: Vec<String>,
    /// Lost in one format (`FCPXML`, `EDL`, `OTIO`, `XML`, `AAF`), in the order first written.
    pub by_format: Vec<(String, Vec<String>)>,
}

impl Report {
    /// A format's entry, once.
    pub fn add(&mut self, fmt: &str, message: impl Into<String>) {
        let message = message.into();
        let entries = match self.by_format.iter_mut().position(|(f, _)| f == fmt) {
            Some(at) => &mut self.by_format[at].1,
            None => {
                self.by_format.push((fmt.to_string(), Vec::new()));
                &mut self.by_format.last_mut().expect("pushed").1
            }
        };
        if !entries.contains(&message) {
            entries.push(message);
        }
    }

    /// A general entry, once.
    pub fn note(&mut self, message: impl Into<String>) {
        let message = message.into();
        if !self.general.contains(&message) {
            self.general.push(message);
        }
    }

    /// One format's entries.
    pub fn format(&self, fmt: &str) -> &[String] {
        self.by_format.iter().find(|(f, _)| f == fmt).map(|(_, v)| v.as_slice()).unwrap_or(&[])
    }

    /// The warning that stands above everything else (`None`: nothing hidden comes to light).
    pub fn warning(&self) -> Option<String> {
        splice_model::secondary::uncovered(&self.uncovered)
    }

    /// Entries in total.
    pub fn count(&self) -> usize {
        usize::from(!self.uncovered.is_empty())
            + self.general.len()
            + self.by_format.iter().map(|(_, v)| v.len()).sum::<usize>()
    }
}

/// The cut list.
#[derive(Debug, Clone)]
pub struct Cut {
    /// Sequence name.
    pub name: String,
    /// Sequence rate.
    pub rate: Q,
    /// Frame width.
    pub width: i64,
    /// Frame height.
    pub height: i64,
    /// Start timecode, frames at `rate`.
    pub tc_start: i64,
    /// Drop-frame timecode.
    pub drop: bool,
    /// Length of the exported range in frames.
    pub frames: i64,
    /// The clips.
    pub events: Vec<Event>,
    /// Every source of the project (media id order).
    pub sources: Vec<Source>,
    /// Sequence markers.
    pub markers: Vec<Marker>,
    /// What could not be carried.
    pub report: Report,
    /// First exported frame of the Splice timeline.
    pub range_start: i64,
    /// The project's `trackMix`.
    pub track_mix: Value,
    /// `[(from, to)]` applied to media paths.
    pub path_rules: Vec<(String, String)>,
    /// Tracks hidden in Splice (`trackState["video:N"].hidden`), by their signed number (sound
    /// tracks negative). Their clips are disabled in the cut list.
    pub hidden_tracks: Vec<i64>,
}

impl Cut {
    /// The label of a record frame.
    pub fn timecode(&self, frame: i64) -> Result<String> {
        Ok(timecode::frames_timecode(self.tc_start.saturating_add(frame), &self.rate, self.drop)?)
    }

    /// How a report names a clip: name, track and record timecode.
    pub fn label(&self, event: &Event) -> String {
        let track = format!("{}{}", if event.track < 0 { 'A' } else { 'V' }, event.track.abs());
        let name = if event.name.is_empty() { "Clip" } else { &event.name };
        let tc = self.timecode(event.record_in).unwrap_or_else(|e| e.message);
        format!("{name} ({track} at {tc})")
    }

    /// The source of an event.
    pub fn source(&self, event: &Event) -> Option<&Source> {
        event.source.map(|i| &self.sources[i])
    }

    /// Sources in order of first use by the events.
    pub fn used_sources(&self) -> Vec<usize> {
        let mut seen = Vec::new();
        for event in &self.events {
            if let Some(i) = event.source
                && !seen.contains(&i)
            {
                seen.push(i);
            }
        }
        seen
    }
}

/// A frame count kept within ±2^62, so sums of two never overflow (the reference's integers
/// are unbounded; only times beyond a billion years differ).
fn frame(value: &BigInt) -> i64 {
    value.to_i64().unwrap_or(if value < &BigInt::zero() { i64::MIN } else { i64::MAX }).clamp(-(1 << 62), 1 << 62)
}

fn seconds_frames(seconds: f64, rate: &Q) -> i64 {
    frame(&timecode::seconds_frames(seconds, rate))
}

fn speed_of(value: &Value) -> Q {
    let speed = py::number(value, 1.0, 0.1, 16.0);
    ratio::limit_denominator(&ratio::from_repr(speed).unwrap_or_else(|| q(1)), 10000)
}

fn int_key(key: &str) -> Result<i64> {
    timecode::py_int(key)
        .and_then(|v| v.to_i64())
        .ok_or_else(|| InterchangeError(format!("invalid literal for int() with base 10: {}", py::repr_str(key))))
}

/// Options of an export (the reference's `options` dict).
pub struct CutOptions<'a> {
    /// The export options as JSON.
    pub options: &'a Value,
    /// Splice's media folders.
    pub roots: &'a MediaRoots,
    /// Reads metadata a media item lacks.
    pub prober: &'a dyn Prober,
}

/// `build_cut(project, options)`.
pub fn build_cut(project: &Value, settings: &CutOptions<'_>) -> Result<Cut> {
    let options = settings.options;
    let (Some(clips), Some(media)) = (get(project, "clips").as_array(), get(project, "media").as_array()) else {
        return Err("Invalid project".into());
    };
    if !project.is_object() {
        return Err("Invalid project".into());
    }
    if clips.len() > MAX_CLIPS || media.len() > MAX_CLIPS {
        return Err(format!("Timeline interchange supports up to {MAX_CLIPS} clips and sources").into());
    }
    let fps = if has(project, "fps") { get(project, "fps").clone() } else { Value::from(25) };
    let rate = timecode::sequence_rate(&fps)?;
    let width = py::number(get(project, "width"), 1920.0, 16.0, 16384.0).trunc() as i64;
    let height = py::number(get(project, "height"), 1080.0, 16.0, 16384.0).trunc() as i64;
    let drop_rate = timecode::is_drop_rate(&rate);
    let wanted = get(options, "dropFrame");
    let drop =
        drop_rate && if !wanted.is_null() { py::truthy(wanted) } else { !py::is_false(get(project, "dropFrame")) };
    let tc_start = start_frames(options, project, &rate, drop)?;
    let mut report = Report::default();
    let max_probes = py::number(get(options, "maxProbes"), media::MAX_PROBES as f64, f64::NEG_INFINITY, f64::INFINITY);
    let max_probes = (max_probes.trunc().max(0.0) as i64).min(media::MAX_PROBES);
    let probe_seconds =
        media::PROBE_SECONDS.min(py::number(get(options, "probeSeconds"), media::PROBE_SECONDS, 0.0, f64::INFINITY));
    let mut budget = ProbeBudget::new(max_probes, probe_seconds);
    let rules = media::path_rules(get(options, "pathMap"))?;
    // media by id (the first position of an id, the last item with it)
    let mut media_by_id: Vec<(String, &Value)> = Vec::new();
    let mut media_index: HashMap<String, usize> = HashMap::new();
    for item in media {
        if item.is_object() && !get(item, "id").is_null() {
            let id = py::str_of(get(item, "id"));
            match media_index.get(&id) {
                Some(at) => media_by_id[*at].1 = item,
                None => {
                    media_index.insert(id.clone(), media_by_id.len());
                    media_by_id.push((id, item));
                }
            }
        }
    }
    let lookup = |id: &str| media_index.get(id).map(|at| media_by_id[*at].1);
    let mut subclips: HashMap<String, Subclip> = HashMap::new();
    for (mid, item) in &media_by_id {
        if !py::truthy(get(item, "parentMediaId")) {
            continue;
        }
        let (mut cur, mut offset, mut seen, mut valid) = (mid.clone(), 0.0f64, Vec::<String>::new(), true);
        loop {
            if seen.contains(&cur) {
                valid = false;
                break;
            }
            seen.push(cur.clone());
            let Some(entry) = lookup(&cur) else { break };
            if !py::truthy(get(entry, "parentMediaId")) {
                break;
            }
            offset += py::number(get(entry, "subclipIn"), 0.0, 0.0, f64::INFINITY);
            let parent_id = py::str_of(get(entry, "parentMediaId"));
            if lookup(&parent_id).is_none() {
                valid = false;
                break;
            }
            cur = parent_id;
        }
        if valid {
            let name_value = if py::truthy(get(item, "name")) { get(item, "name").clone() } else { Value::from("") };
            let name = py::clean(&name_value, 240);
            subclips.insert(mid.clone(), (cur, offset, if name.is_empty() { None } else { Some(name) }));
        }
    }
    let mut sources: Vec<Source> = Vec::new();
    let mut source_ids: Vec<String> = Vec::new();
    let mut source_index: HashMap<String, usize> = HashMap::new();
    for item in media {
        if !item.is_object() || get(item, "id").is_null() {
            continue;
        }
        let mid = py::str_of(get(item, "id"));
        if subclips.contains_key(&mid) {
            continue;
        }
        let mut source = media::resolve_source(item, &rate, &mut budget, settings.roots, settings.prober);
        if let Some(path) = source.path.clone()
            && !rules.is_empty()
        {
            let (mapped, rule) = media::map_path(&path, &rules);
            source.original_path = Some(path.clone());
            source.path = Some(mapped.clone());
            source.path_rule = rule;
            if let Some(problem) = media::invalid_on_target(&path, rule.map(|r| &rules[r])) {
                report.note(format!(
                    "Path mapping: source {} maps to {mapped}, but {problem}; the receiving machine cannot find it there. \
                     Rename the file (or map it to a POSIX path) and export again.",
                    source.name
                ));
            }
        }
        match source_index.get(&mid) {
            Some(at) => sources[*at] = source,
            None => {
                source_index.insert(mid.clone(), source_ids.len());
                source_ids.push(mid);
                sources.push(source);
            }
        }
    }
    if !budget.skipped.is_empty() {
        let mut shown = budget.skipped.iter().take(20).cloned().collect::<Vec<_>>().join(", ");
        if budget.skipped.len() > 20 {
            shown.push_str(&format!(" and {} more", budget.skipped.len() - 20));
        }
        report.note(format!(
            "Probing stopped after {} s or {} files; not probed: {shown}. Their start timecode, rate and audio layout \
             come only from what Splice already knew.",
            py::g(budget.seconds),
            media::MAX_PROBES
        ));
    }
    let total = clips.iter().filter(|c| c.is_object()).map(|c| span(c, &rate).1).max().unwrap_or(0);
    let (mut first, mut last) = (0i64, total);
    let range = get(options, "range");
    if range.is_object() {
        first = seconds_frames(py::number(get(range, "start"), 0.0, 0.0, f64::INFINITY), &rate).max(0);
        let end = match py::finite(get(range, "end")) {
            Some(x) => seconds_frames(x.max(0.0), &rate),
            None => total,
        };
        last = total.min(end);
        if last <= first {
            return Err("The export range is empty".into());
        }
    }
    let name = {
        let raw = if py::truthy(get(project, "name")) { get(project, "name").clone() } else { Value::from("Untitled") };
        let cleaned = py::clean(&raw, 200);
        if cleaned.is_empty() { "Untitled".to_string() } else { cleaned }
    };
    let track_mix = match get(project, "trackMix") {
        Value::Object(m) => Value::Object(m.clone()),
        _ => Value::Object(Default::default()),
    };
    let mut cut = Cut {
        name,
        rate: rate.clone(),
        width,
        height,
        tc_start,
        drop,
        frames: last - first,
        events: Vec::new(),
        sources,
        markers: Vec::new(),
        report,
        range_start: first,
        track_mix,
        path_rules: rules,
        hidden_tracks: Vec::new(),
    };
    if timecode::frames_timecode(tc_start.saturating_add(cut.frames), &rate, drop).is_err() {
        return Err("The sequence runs past 24 hours of timecode; choose an earlier start timecode".into());
    }
    // What each sound comes in with, which can be its linked picture's transition.
    let heard = splice_audio::follow::sounds_in(clips, ratio::to_f64(&rate));
    let mut placed: Vec<Option<usize>> = vec![None; clips.len()];
    for (n, (clip, heard)) in clips.iter().zip(&heard).enumerate().filter(|(_, (c, _))| c.is_object()) {
        if let Some(event) = event_of(&mut cut, clip, heard.as_ref(), &subclips, &source_index)? {
            placed[n] = Some(cut.events.len());
            let item = lookup(&py::str_of(get(clip, "mediaId"))).unwrap_or(&py::NONE);
            let fields: Vec<&str> = [
                ("scene", "scene"),
                ("shot", "shot"),
                ("take", "take"),
                ("logNote", "log note"),
                ("colorLabel", "label"),
                ("bin", "bin"),
                ("camera", "camera"),
            ]
            .into_iter()
            .filter(|(key, _)| py::truthy(get(item, key)))
            .map(|(_, label)| label)
            .collect();
            let name = event.name.clone();
            if event.kind == "video"
                && let Some(input) = splice_model::input_color::not_carried(item, lookup)
            {
                cut.report
                    .note(format!("{name}: the {input} of its source is not carried; set it where you open this."));
            }
            cut.events.push(event);
            if !fields.is_empty() {
                cut.report.note(format!("{name}: editorial metadata omitted: {}.", fields.join(", ")));
            }
        }
    }
    let dipping = camera_sounds(&mut cut, clips, &heard, &placed);
    hide_tracks(&mut cut, get(project, "trackState"));
    // (A hidden track's sounds are clips of their own now, their dips listed.)
    for (id, label) in dipping {
        if cut.events.iter().any(|e| e.id == id && e.embedded_audio) {
            cut.report.note(format!(
                "{label}: its sound dips with its picture; timeline interchange has no such sound transition, so the \
                 sound is exported with a crossfade."
            ));
        }
    }
    timecode_policy(&mut cut, get(options, "unknownTimecode"))?;
    separate_overlaps(&mut cut);
    cut.events.sort_by_key(|e| (e.kind == "audio", e.track.abs(), e.record_in));
    let markers = get(project, "markers").as_array().cloned().unwrap_or_default();
    for marker in &markers {
        if !marker.is_object() {
            continue;
        }
        let at = seconds_frames(py::number(get(marker, "time"), 0.0, 0.0, f64::INFINITY), &rate);
        if first <= at && at < last.max(first + 1) {
            let name_value =
                if py::truthy(get(marker, "name")) { get(marker, "name").clone() } else { Value::from("Marker") };
            cut.markers.push(Marker {
                frame: at - first,
                name: py::clean(&name_value, 500),
                id: py::clean(get(marker, "id"), 64),
                duration: seconds_frames(py::number(get(marker, "duration"), 0.0, 0.0, f64::INFINITY), &rate),
                color: marker_color(get(marker, "color")),
                note: py::clean(get(marker, "note"), 4000),
                source: None,
            });
        } else {
            cut.report.note(format!(
                "Marker \"{}\" lies outside the export range and was not exported.",
                py::str_of(get(marker, "name"))
            ));
        }
    }
    let captions = get(project, "captions").as_array().cloned().unwrap_or_default();
    for caption in captions.iter().filter(|c| c.is_object()) {
        let text = if has(caption, "text") { py::str_of(get(caption, "text")) } else { String::new() };
        let at = (seconds_frames(py::number(get(caption, "start"), 0.0, 0.0, f64::INFINITY), &rate) - first).max(0);
        let tc = cut.timecode(at)?;
        cut.report.note(format!(
            "Caption \"{}\" at {tc}: captions are not part of timeline interchange; export them as subtitles.",
            py::take(&text, 40)
        ));
    }
    if !captions.is_empty() && get(project, "captionStyle").is_object() {
        cut.report
            .note("How the captions look is not exported: burn them into a picture export to keep it.".to_string());
    }
    let mixes: Vec<(String, Value)> =
        cut.track_mix.as_object().map(|m| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect()).unwrap_or_default();
    for (key, mix) in mixes {
        if !mix.is_object() {
            continue;
        }
        let gain_changed = has(&mix, "gain") && !py::eq_num(get(&mix, "gain"), 100.0);
        if gain_changed
            || py::truthy(get(&mix, "pan"))
            || py::truthy(get(&mix, "mute"))
            || py::truthy(get(&mix, "solo"))
            || py::truthy(get(&mix, "outputStages"))
        {
            cut.report.note(format!(
                "Audio track A{} mixer settings (gain, pan, mute or solo) are not carried; interchange formats have no track mixer.",
                int_key(&key)?.abs()
            ));
        }
        let keyframes = get(&mix, "keyframes");
        let mut lost: Vec<String> = effects_named(get(&mix, "fx")).into_iter().map(str::to_string).collect();
        if py::truthy(get(keyframes, "volume")) {
            lost.push("volume automation".into());
        }
        if py::truthy(get(keyframes, "pan")) {
            lost.push("pan automation".into());
        }
        if py::truthy(get(&mix, "stem")) {
            lost.push(format!("stem \"{}\"", py::str_of(get(&mix, "stem"))));
        }
        let route = get(&mix, "route");
        if !route.is_null() && route.as_str() != Some("front") {
            lost.push(format!("5.1 placement ({})", py::str_of(route)));
        }
        if get(&mix, "channels").as_str() == Some("mono") {
            lost.push("mono track".into());
        }
        if !lost.is_empty() {
            cut.report.note(format!(
                "Audio track A{}: {} not carried; interchange formats have no track effects, automation or stems. Export \
                 stems or iso WAVs for the mixer.",
                int_key(&key)?.abs(),
                lost.join(", ")
            ));
        }
    }
    let master = effects_named(get(project, "masterFx"));
    if !master.is_empty() {
        cut.report.note(format!("Master bus {} not carried; deliver a printed mix or stems.", master.join(" and ")));
    }
    Ok(cut)
}

/// The sequence start timecode in frames: `options.startTimecode`, else the project's, else
/// 01:00:00:00. A whole number (an integer, or a float with no fraction) is a frame count, text
/// is a label. Unlike the reference, which tests truthiness first, a start of `0` (or `0.0`) is
/// midnight, the same as `"00:00:00:00"`; only an absent, null or empty value means the default.
fn start_frames(options: &Value, project: &Value, rate: &Q, drop: bool) -> Result<i64> {
    let given = |v: &Value| !(v.is_null() || v.as_str() == Some(""));
    let start = [get(options, "startTimecode"), get(project, "startTimecode")].into_iter().find(|v| given(v));
    let fail = |e: String| InterchangeError(format!("Sequence start timecode: {e}"));
    match start {
        None => Ok(timecode::timecode_frames("01:00:00:00", rate, Some(drop)).map_err(fail)?),
        Some(Value::Number(n)) => {
            let frames = match (n.as_i64(), n.as_f64()) {
                (Some(i), _) => i,
                (None, Some(x)) if x.is_finite() && x.fract() == 0.0 && x.abs() < (1u64 << 62) as f64 => x as i64,
                (None, Some(x)) if x.is_finite() && x.fract() == 0.0 => i64::MAX,
                _ => return Err(fail(format!("{n} is not a whole number of frames"))),
            };
            if frames < 0 {
                return Err(fail("it is before 00:00:00:00".into()));
            }
            Ok(frames.min(1 << 62))
        }
        Some(other) => Ok(timecode::timecode_frames(&py::str_of(other), rate, Some(drop)).map_err(fail)?),
    }
}

/// A camera clip's sound is written with its picture, and so comes in and goes out with the picture's
/// transitions. Lists the sounds that go out under a picture that has no sound there to cross with,
/// and returns those (id, label) that dip with their picture.
fn camera_sounds(
    cut: &mut Cut,
    clips: &[Value],
    heard: &[Option<std::result::Result<splice_audio::follow::Heard, String>>],
    placed: &[Option<usize>],
) -> Vec<(String, String)> {
    let out = splice_audio::follow::sounds_out(clips, ratio::to_f64(&cut.rate), heard);
    let mut dipping = Vec::new();
    for (n, at) in placed.iter().enumerate() {
        let Some(event) = at.map(|at| &cut.events[at]).filter(|e| e.embedded_audio && e.enabled) else { continue };
        let label = cut.label(event);
        let told = |t: &str| ["cut", "crossfade", "dip"].contains(&t);
        if event.transition.as_ref().is_some_and(|t| t.kind == "fade")
            && !get(&clips[n], "audioTransition").as_str().is_some_and(told)
        {
            dipping.push((event.id.clone(), label.clone()));
        }
        let crosses = |j: usize| placed[j].is_some_and(|at| cut.events[at].embedded_audio && cut.events[at].enabled);
        if out[n].as_ref().is_some_and(|(j, _)| !crosses(*j)) {
            cut.report.note(format!(
                "{label}: its sound fades out with the transition of the next picture, which has no sound there to \
                 cross with; the sound is exported as a cut."
            ));
        }
    }
    dipping
}

/// A hidden picture track contributes no picture, but its clips still play their own sound
/// (Splice's rule: hiding is picture only). Its clips are exported with the picture disabled
/// (FCPXML `enabled="0"`, FCP 7 XML and OTIO `enabled` on the clip and the track; an EDL leaves
/// them out), and a clip that plays its camera sound gets that sound as its own enabled clip,
/// linked to the picture, on a spare sound track: every format then carries "picture hidden,
/// sound playing", and Splice reopens it so. The reference ignores `trackState` and turns
/// hidden tracks over as visible ones.
fn hide_tracks(cut: &mut Cut, state: &Value) {
    let hidden = |key: &str| py::is_true(get(get(state, key), "hidden"));
    let mut tracks: Vec<i64> = Vec::new();
    let mut sounds: Vec<Event> = Vec::new();
    let spare = cut.events.iter().filter(|e| e.kind == "audio").map(|e| e.track.abs()).max().unwrap_or(0);
    let mut sound_tracks: Vec<(i64, i64)> = Vec::new();
    // Ids already taken: a sound copy's id never repeats a clip's (a clip named "x-sound" next
    // to the hidden clip "x" made two events share an id, and the export failed).
    let mut taken: std::collections::HashSet<String> = cut.events.iter().map(|e| e.id.clone()).collect();
    for event in cut.events.iter_mut() {
        if event.kind == "audio" {
            continue;
        }
        let key = format!("video:{}", event.track);
        let is_hidden = if event.kind == "title" {
            // a title track's own state, else the picture track it shares (engine.js trackState)
            let own = format!("title:{}", event.track);
            if get(state, &own).is_object() { hidden(&own) } else { hidden(&key) }
        } else {
            hidden(&key)
        };
        if !is_hidden {
            continue;
        }
        if !tracks.contains(&event.track) {
            tracks.push(event.track);
        }
        if event.enabled && event.kind == "video" && event.embedded_audio {
            let track = match sound_tracks.iter().find(|(v, _)| *v == event.track) {
                Some((_, a)) => *a,
                None => {
                    let a = -(spare + 1 + sound_tracks.len() as i64);
                    sound_tracks.push((event.track, a));
                    a
                }
            };
            let group = event.link_group.clone().unwrap_or_else(|| format!("hidden-{}", event.id));
            let mut sound = event.clone();
            sound.id = format!("{}-sound", event.id);
            let mut n = 2;
            while taken.contains(&sound.id) {
                sound.id = format!("{}-sound-{n}", event.id);
                n += 1;
            }
            taken.insert(sound.id.clone());
            sound.kind = "audio".into();
            sound.track = track;
            sound.embedded_audio = false;
            sound.markers.clear();
            sound.link_group = Some(group.clone());
            if sound.transition.as_ref().is_some_and(|t| t.kind == "fade") {
                sound.transition = None;
                cut.report.note(format!(
                    "{}: its sound dips out and in again; timeline interchange has no such sound transition, so the \
                     sound is exported as a cut.",
                    sound.name
                ));
            } else if let Some(transition) = sound.transition.as_mut() {
                transition.kind = "dissolve".into();
            }
            sounds.push(sound);
            event.link_group = Some(group);
            event.embedded_audio = false;
        }
        event.enabled = false;
    }
    cut.events.extend(sounds);
    tracks.sort();
    for track in &tracks {
        let sound = sound_tracks
            .iter()
            .find(|(v, _)| v == track)
            .map(|(_, a)| {
                format!(
                    " Its clips' own sound still plays: it is written as separate sound clips on A{}, linked to the pictures.",
                    a.abs()
                )
            })
            .unwrap_or_default();
        cut.report.note(format!(
            "Track V{track} is hidden in Splice: its picture is exported disabled (FCPXML, FCP 7 XML and OTIO mark the \
             clips disabled; an EDL leaves them out), so the receiving app does not show it.{sound}"
        ));
    }
    cut.hidden_tracks = tracks;
}

/// Names of the enabled audio effects in a clip, track or master setting.
pub fn effects_named(fx: &Value) -> Vec<&'static str> {
    if !fx.is_object() {
        return Vec::new();
    }
    let boost = get(fx, "boost").as_f64().is_some_and(|b| b != 0.0).then_some("boost");
    [("eq", "EQ"), ("comp", "compressor"), ("gate", "gate"), ("denoise", "de-noise")]
        .into_iter()
        .filter(|(key, _)| {
            let effect = get(fx, key);
            effect.is_object()
                && !py::is_false(get(effect, "enabled"))
                && (*key != "eq" || py::truthy(get(effect, "bands")))
        })
        .map(|(_, name)| name)
        .chain(boost)
        .chain(NATIVE_SOUND.iter().filter(|(key, main, _)| native_on(get(fx, key), main)).map(|(_, _, name)| *name))
        .collect()
}

/// The sound effects the reference does not have: key, the setting that at 0 leaves the sound as
/// it is ("" for none), name.
const NATIVE_SOUND: [(&str, &str, &str); 6] = [
    ("hum", "strength", "hum removal"),
    ("pitch", "semitones", "pitch"),
    ("deess", "amount", "de-esser"),
    ("echo", "amount", "echo"),
    ("reverb", "amount", "reverb"),
    ("limiter", "", "limiter"),
];

fn native_on(effect: &Value, main: &str) -> bool {
    effect.is_object()
        && !py::is_false(get(effect, "enabled"))
        && (main.is_empty() || get(effect, main).as_f64() != Some(0.0))
}

/// `effects_engine.describe(effects)`: names of a clip's configured picture effects.
pub fn describe_effects(effects: &Value) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    if !py::truthy(effects) {
        return names;
    }
    if py::truthy(get(effects, "crop")) {
        names.push("crop".into());
    }
    if py::truthy(get(effects, "masks")) {
        names.push("masks".into());
    }
    if py::truthy(get(effects, "key")) {
        names.push("chroma key".into());
    }
    if has(effects, "blend") && get(effects, "blend").as_str() != Some("normal") {
        names.push(format!("{} blend mode", py::str_of(get(effects, "blend"))));
    }
    if py::truthy(get(effects, "stabilize")) {
        names.push("stabilization".into());
    }
    if py::truthy(get(effects, "bypass")) && !names.is_empty() {
        names = names.into_iter().map(|n| format!("{n} (bypassed)")).collect();
    }
    names
}

/// `raw_decode.unapplied_settings(settings, capabilities)`.
fn unapplied_settings(settings: &Value, capabilities: Option<&Value>) -> Vec<&'static str> {
    let Some(caps) = capabilities.filter(|c| py::truthy(c)) else { return Vec::new() };
    if !settings.is_object() {
        return Vec::new();
    }
    let allowed: Vec<String> =
        get(caps, "settings").as_array().map(|a| a.iter().map(py::str_of).collect()).unwrap_or_default();
    let mut out: Vec<&'static str> = Vec::new();
    for key in RAW_SETTING_KEYS {
        let lookup = if key == "debayer" && !has(settings, "debayer") { "debayerQuality" } else { key };
        let value = get(settings, lookup);
        if value.is_null() {
            continue;
        }
        let listed = |list: &str| get(caps, list).as_array().filter(|a| !a.is_empty());
        if !allowed.iter().any(|a| a == key)
            || (key == "colorSpace" && listed("colorSpaces").is_some_and(|l| !l.contains(value)))
            || (key == "gamma" && listed("gammas").is_some_and(|l| !l.contains(value)))
        {
            out.push(key);
        }
    }
    if let Some(pairs) = get(caps, "pairs").as_array().filter(|p| !p.is_empty())
        && !out.contains(&"colorSpace")
        && !out.contains(&"gamma")
    {
        let pair = Value::Array(vec![get(settings, "colorSpace").clone(), get(settings, "gamma").clone()]);
        if !pairs.contains(&pair) {
            out.push("colorSpace");
            out.push("gamma");
        }
    }
    out
}

fn signed_g(x: f64) -> String {
    let text = py::g(x);
    if text.starts_with('-') || x.is_nan() { text } else { format!("+{text}") }
}

/// Notes a clip's blur, glow, flip and so on, its noise reduction, its depth and subject masks, and the picture it hides (a part
/// or all of it).
fn note_finish(cut: &mut Cut, clip: &Value, label: &str) {
    if let Some(note) = splice_model::finish::not_carried(clip) {
        cut.report.note(format!("{label}: {note}"));
    }
    if let Some(note) = splice_model::transition::not_carried(clip) {
        cut.report.note(format!("{label}: {note}"));
    }
    if let Some(note) = splice_model::separate::not_carried(clip) {
        cut.report.note(format!("{label}: {note}"));
    }
    if let Some(note) = splice_model::denoise::not_carried(clip) {
        cut.report.note(format!("{label}: {note}"));
    }
    if let Some(note) = splice_model::maps::not_carried(clip) {
        cut.report.note(format!("{label}: {note}"));
    }
    let shows = !py::is_false(get(clip, "enabled")) && !py::is_true(get(clip, "disabled"));
    let hides = splice_model::finish::hides(clip) || !splice_model::secondary::hiding(get(clip, "color")).is_empty();
    if shows && hides {
        cut.report.uncovered.push(label.to_string());
    }
}

/// A subclip's root media id, its offset into it and its own name.
type Subclip = (String, f64, Option<String>);
/// Spans already placed on each `(side, track)`.
type Busy = Vec<((i64, i64), Vec<(i64, i64)>)>;

fn event_of(
    cut: &mut Cut,
    clip: &Value,
    heard: Option<&std::result::Result<Heard, String>>,
    subclips: &HashMap<String, Subclip>,
    source_ids: &HashMap<String, usize>,
) -> Result<Option<Event>> {
    let rate = cut.rate.clone();
    let kind = get(clip, "type").as_str().filter(|k| ["video", "audio", "title"].contains(k)).map(str::to_string);
    let raw_media_id = if get(clip, "mediaId").is_null() { None } else { Some(py::str_of(get(clip, "mediaId"))) };
    let sub_entry = raw_media_id.as_ref().and_then(|id| subclips.get(id)).cloned();
    let mut sub_offset = 0.0;
    let mut sub_name: Option<String> = None;
    let source_index = if let Some((parent, offset, name)) = sub_entry {
        sub_offset = offset;
        sub_name = name;
        source_ids.get(&parent).copied()
    } else {
        raw_media_id.as_ref().and_then(|id| source_ids.get(id).copied())
    };
    let name = if kind.as_deref() == Some("title") {
        let rolls = splice_model::edit::titles::roll_name(&py::clean(get(clip, "title"), 4000), clip.get("titleStyle"));
        rolls.unwrap_or_else(|| py::clean(get(clip, "title"), 240))
    } else if let Some(n) = sub_name.clone() {
        n
    } else if let Some(i) = source_index {
        cut.sources[i].name.clone()
    } else {
        let raw = if py::truthy(get(clip, "name")) { get(clip, "name").clone() } else { Value::from("Clip") };
        py::clean(&raw, 240)
    };
    let (start, end) = span(clip, &rate);
    let frames = end - start;
    let track = {
        let t = py::number(get(clip, "track"), 1.0, -64.0, 64.0).trunc() as i64;
        if t == 0 { 1 } else { t }
    };
    let at = if start >= cut.range_start {
        timecode::frames_timecode(cut.tc_start.saturating_add((start - cut.range_start).max(0)), &rate, cut.drop)?
    } else {
        "before the range".to_string()
    };
    let label = format!(
        "{} ({}{} at {at})",
        if name.is_empty() { "Clip" } else { &name },
        if track < 0 { 'A' } else { 'V' },
        track.abs()
    );
    let report_note = |cut: &mut Cut, text: String| cut.report.note(text);
    let Some(kind) = kind.filter(|_| frames > 0) else {
        report_note(cut, format!("{label}: not exported because it has no supported type or length."));
        return Ok(None);
    };
    if start.saturating_add(frames) <= cut.range_start || start >= cut.range_start.saturating_add(cut.frames) {
        return Ok(None);
    }
    if kind != "title" && source_index.is_none() {
        report_note(cut, format!("{label}: not exported because its source is missing from the project."));
        return Ok(None);
    }
    if let Some(i) = source_index {
        let source = &cut.sources[i];
        if source.multicam {
            report_note(
                cut,
                format!(
                    "{label}: not exported because it is an un-flattened multicam clip; flatten multicam before timeline interchange export."
                ),
            );
            return Ok(None);
        }
        if source.adjustment {
            note_finish(cut, clip, &label);
            report_note(
                cut,
                format!(
                    "{label}: adjustment clip: its grade of the tracks beneath is not carried; export that grade as a .cube LUT from the Color section to rebuild it."
                ),
            );
            if let Some(note) = splice_model::grade::not_carried(get(clip, "color")) {
                report_note(cut, format!("{label}: {note}"));
            }
            return Ok(None);
        }
        if source.nested || source.generator {
            let what = if source.nested { "a nested sequence" } else { "a Premiere-native generator" };
            report_note(
                cut,
                format!("{label}: not exported because it is {what}; decompose in place or export that sequence."),
            );
            return Ok(None);
        }
    }
    let mut event = Event {
        id: py::str_of(get(clip, "id")),
        kind: kind.clone(),
        track,
        record_in: start,
        frames,
        source: source_index,
        source_in: Q::zero(),
        speed: q(1),
        reverse: false,
        name: name.clone(),
        enabled: true,
        embedded_audio: false,
        transition: None,
        volume: 100.0,
        fade_in: 0,
        fade_out: 0,
        keyframes: Vec::new(),
        transform: Transform { x: 0.0, y: 0.0, scale: 100.0, rotation: 0.0 },
        opacity: 100.0,
        link_group: None,
        text: String::new(),
        title_style: Value::Object(Default::default()),
        markers: Vec::new(),
        audio_stream: None,
        channel_map: "stereo".into(),
        pan: 0.0,
        sound_in: None,
        rate: rate.clone(),
        int_valued: Vec::new(),
    };
    event.enabled = !py::is_false(get(clip, "enabled")) && !py::is_true(get(clip, "disabled"));
    event.speed = speed_of(get(clip, "speed"));
    let asked = py::number_or(get(clip, "speed"), 1.0);
    let speed_f = ratio::to_f64(&event.speed);
    if (asked - speed_f).abs() > 1e-6 {
        cut.report.note(format!(
            "{label}: speed {}x is outside the 0.1x-16x timeline interchange carries; written as {}x.",
            py::g(asked),
            py::g(speed_f)
        ));
    }
    event.reverse = py::truthy(get(clip, "reverse"));
    event.link_group = get(clip, "linkGroup").as_str().map(str::to_string);
    if let Some(i) = source_index {
        let source = cut.sources[i].clone();
        let grid = match (&source.rate, source.still) {
            (Some(r), false) => r.clone(),
            _ => rate.clone(),
        };
        let clip_in = py::number(get(clip, "in"), 0.0, 0.0, f64::INFINITY);
        event.sound_in =
            Some(ratio::from_repr(clip_in).unwrap_or_default() + ratio::from_repr(sub_offset).unwrap_or_default());
        let exact = ratio::from_repr(clip_in + sub_offset).unwrap_or_default() * &grid;
        let at_frame = ratio::round_half_up(&exact);
        event.source_in = if source.still { Q::zero() } else { ratio::qi(&at_frame) / &grid };
        if !source.still && (&exact - ratio::qi(&at_frame)).abs() > qr(1, 1000) {
            cut.report.note(format!(
                "{label}: its source in point ({} s) falls between source frames; exported at frame {at_frame} ({} s).",
                py::fixed(ratio::to_f64(&(&exact / &grid)), 4),
                py::fixed(ratio::to_f64(&(ratio::qi(&at_frame) / &grid)), 4)
            ));
        }
        event.embedded_audio =
            kind == "video" && !py::is_false(get(clip, "embeddedAudio")) && source.has_audio && !source.still;
    }
    event.volume = limited(&mut event.int_valued, "volume", get(clip, "volume"), 100.0, 0.0, 200.0);
    event.audio_stream = if py::is_int(get(clip, "audioStream")) { get(clip, "audioStream").as_i64() } else { None };
    event.channel_map = get(clip, "channelMap")
        .as_str()
        .filter(|m| ["left", "right", "mono", "swap"].contains(m))
        .unwrap_or("stereo")
        .to_string();
    event.pan = limited(&mut event.int_valued, "pan", get(clip, "pan"), 0.0, -100.0, 100.0);
    event.fade_in = seconds_frames(py::number(get(clip, "fadeIn"), 0.0, 0.0, f64::INFINITY), &rate);
    event.fade_out = seconds_frames(py::number(get(clip, "fadeOut"), 0.0, 0.0, f64::INFINITY), &rate);
    let transform = get(clip, "transform");
    let tf = if transform.is_object() { transform } else { &py::NONE };
    let ints = &mut event.int_valued;
    event.transform = Transform {
        x: limited(ints, "x", get(tf, "x"), 0.0, -100.0, 100.0),
        y: limited(ints, "y", get(tf, "y"), 0.0, -100.0, 100.0),
        scale: limited(ints, "scale", get(tf, "scale"), 100.0, 10.0, 400.0),
        rotation: limited(ints, "rotation", get(tf, "rotation"), 0.0, -180.0, 180.0),
    };
    event.opacity = limited(&mut event.int_valued, "opacity", get(clip, "opacity"), 100.0, 0.0, 100.0);
    if kind == "title" {
        let most = title_text_limit(get(clip, "titleStyle"));
        event.text = py::clean(get(clip, "title"), most);
        event.title_style = if get(clip, "titleStyle").is_object() {
            get(clip, "titleStyle").clone()
        } else {
            Value::Object(Default::default())
        };
    }
    if py::truthy(get(clip, "transitionClock")) {
        cut.report.note(format!("{label}: cropped transition timing is not carried by timeline interchange."));
    }
    if py::truthy(get(clip, "pictureDip")) || py::truthy(get(clip, "fadeClock")) {
        cut.report.note(format!("{label}: retimed fades are not carried by timeline interchange."));
    }
    let keys_value = get(clip, "keyframes");
    let empty = serde_json::Map::new();
    let keys = keys_value.as_object().unwrap_or(&empty);
    for (key, points) in keys {
        let Some(list) = points.as_array().filter(|_| KEYFRAME_KEYS.contains(&key.as_str())) else {
            cut.report.note(format!("{label}: keyframes for \"{key}\" are not carried by timeline interchange."));
            continue;
        };
        if list.len() > MAX_KEYFRAMES {
            // the reference drops these silently; every loss is reported here
            let dropped = &list[MAX_KEYFRAMES..];
            let times: Vec<f64> = dropped.iter().filter_map(|p| py::finite(get(p, "time"))).collect();
            let span = match (times.iter().copied().reduce(f64::min), times.iter().copied().reduce(f64::max)) {
                (Some(a), Some(b)) => format!(" (from {} s to {} s)", py::g(a), py::g(b)),
                _ => String::new(),
            };
            cut.report.note(format!(
                "{label}: {} of its {} \"{key}\" keyframes, those after the first {MAX_KEYFRAMES}{span}, are not carried by \
                 timeline interchange.",
                dropped.len(),
                list.len()
            ));
        }
        let mut kept: Vec<(i64, f64)> = list
            .iter()
            .take(MAX_KEYFRAMES)
            .filter(|p| p.is_object())
            .map(|p| {
                (
                    seconds_frames(py::number(get(p, "time"), 0.0, 0.0, f64::INFINITY), &rate),
                    py::number_or(get(p, "value"), 0.0),
                )
            })
            .collect();
        kept.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)));
        if !kept.is_empty() {
            event.keyframes.push((key.clone(), kept));
        }
    }
    let style = get(clip, "transition");
    let style_text = style.as_str();
    // A sound comes in as the mix plays it: with its picture's transition when it has none of its
    // own, or as its override says. Its own dip is a dip too (the reference writes a crossfade and
    // does not say so).
    let told = get(clip, "audioTransition").as_str().is_some_and(|t| ["cut", "crossfade", "dip"].contains(&t));
    let own = style_text.is_some_and(|s| TRANSITIONS.contains(&s));
    let dips = style_text == Some("fade");
    let as_heard = kind == "audio" && (told || dips || (!own && heard.is_some()));
    let sized = |kind: &str, given: f64, before: f64, power: bool| {
        let requested = given.max(1.0 / ratio::to_f64(&rate)).min(7200.0);
        let before = seconds_frames(before.min(requested), &rate);
        let length = seconds_frames(requested, &rate).min(frames + before);
        Transition { kind: kind.to_string(), frames: length.max(1), before, power }
    };
    if as_heard {
        match heard {
            Some(Ok(h)) if h.crossfade => {
                event.transition = Some(sized("dissolve", h.duration, h.before, h.power));
            }
            Some(Ok(_)) => cut.report.note(format!(
                "{label}: its sound dips out and in again; timeline interchange has no such sound transition, so the \
                 sound is exported as a cut."
            )),
            Some(Err(e)) => {
                cut.report.note(format!("{label}: its sound transition is not carried ({e}); the cut is exported."))
            }
            None => {}
        }
    } else if own && kind != "title" {
        let style_text = style_text.unwrap_or_default();
        let given = py::number(get(clip, "transitionDuration"), 0.5, 0.0, f64::INFINITY);
        let given = if given == 0.0 { 0.5 } else { given };
        let before = py::number(get(clip, "transitionBefore"), 0.0, 0.0, f64::INFINITY);
        let power = get(clip, "transitionMatchName").as_str() == Some("Constant Power");
        event.transition = Some(sized(style_text, given, before, power));
    } else if own {
        cut.report.note(format!("{label}: title transitions are not carried; the title cuts in and out."));
    } else if style_text == Some("native") {
        let match_name = get(clip, "transitionMatchName");
        let shown = if py::truthy(match_name) { py::str_of(match_name) } else { "unknown".into() };
        cut.report
            .note(format!("{label}: its Premiere-native transition ({shown}) is not carried; the cut is exported."));
    } else if !(style.is_null() || style_text == Some("") || style_text == Some("none")) && kind != "title" {
        cut.report.note(format!("{label}: transition \"{}\" is not carried; the cut is exported.", py::str_of(style)));
    }
    let color = if get(clip, "color").is_object() { get(clip, "color") } else { &py::NONE };
    let graded =
        ["brightness", "contrast", "saturation"].iter().any(|k| has(color, k) && !py::eq_num(get(color, k), 100.0))
            || ["exposure", "temperature", "tint", "lift", "gamma", "gain", "curves"]
                .iter()
                .any(|k| py::truthy(get(color, k)));
    if graded || py::truthy(get(color, "lut")) {
        cut.report.note(format!(
            "{label}: its Splice grade{} is not carried; grade from the source media.",
            if py::truthy(get(color, "lut")) { " and LUT" } else { "" }
        ));
    }
    let grade = if get(color, "grade").is_object() { get(color, "grade") } else { &py::NONE };
    let tools: Vec<&str> = [
        ("colour wheels", ["lift", "gamma", "gain", "offset"].iter().any(|k| py::truthy(get(grade, k)))),
        ("curves", py::truthy(get(grade, "curves"))),
        ("hue vs saturation curve", py::truthy(get(grade, "hueSat"))),
        ("contrast pivot", has(grade, "pivot")),
    ]
    .into_iter()
    .filter(|(_, present)| *present)
    .map(|(name, _)| name)
    .collect();
    if !tools.is_empty() {
        cut.report.note(format!(
            "{label}: its {} are not carried; Export .cube in the Color section takes the whole grade as a LUT.",
            tools.join(", ")
        ));
    }
    let keyed: Vec<&str> = ["exposure", "temperature", "tint", "brightness", "contrast", "saturation"]
        .into_iter()
        .filter(|k| py::truthy(get(keys_value, k)))
        .collect();
    if !keyed.is_empty() {
        cut.report.note(format!("{label}: its grade keyframes ({}) are not carried.", keyed.join(", ")));
    }
    if let Some(note) = splice_model::grade::not_carried(color) {
        cut.report.note(format!("{label}: {note}"));
    }
    if let Some(note) = splice_model::secondary::not_carried(color) {
        cut.report.note(format!("{label}: {note}"));
    }
    note_finish(cut, clip, &label);
    if py::truthy(get(grade, "bypass")) {
        cut.report.note(format!(
            "{label}: its grade is bypassed in Splice; receiving apps get the ungraded clip and none of its grade."
        ));
    }
    if let Some(i) = source_index {
        if let Some(lut) = cut.sources[i].input_lut.clone() {
            cut.report.note(format!("{label}: the input LUT of its source ({lut}) is not carried."));
        }
        if let Some(matrix) = cut.sources[i].color_matrix.clone() {
            cut.report
                .note(format!("{label}: the untagged color matrix override of its source ({matrix}) is not carried."));
        }
    }
    let raw_settings = get(clip, "rawSettings");
    if raw_settings.is_object() && get(raw_settings, "decodeUsing").as_str() == Some("clip") {
        let capabilities = source_index.and_then(|i| cut.sources[i].raw_capabilities.clone());
        let ignored = unapplied_settings(raw_settings, capabilities.as_ref());
        let (mut applied, mut skipped): (Vec<String>, Vec<String>) = (Vec::new(), Vec::new());
        let value = |k: &str| get(raw_settings, k);
        let not_zero = |v: &Value| !(v.is_null() || py::eq_num(v, 0.0));
        let entries: Vec<(&str, Option<String>)> = vec![
            ("iso", (!value("iso").is_null()).then(|| format!("ISO {}", py::str_of(value("iso"))))),
            (
                "exposure",
                not_zero(value("exposure"))
                    .then(|| format!("exposure {} EV", signed_g(py::float_of(value("exposure")).unwrap_or(f64::NAN)))),
            ),
            (
                "kelvin",
                (!value("kelvin").is_null()).then(|| {
                    let k = py::float_of(value("kelvin")).unwrap_or(f64::NAN);
                    format!("{}K", py::round_int(k).map(|v| v.to_string()).unwrap_or_else(|| "nan".into()))
                }),
            ),
            (
                "tint",
                not_zero(value("tint"))
                    .then(|| format!("tint {}", signed_g(py::float_of(value("tint")).unwrap_or(f64::NAN)))),
            ),
            ("colorSpace", py::truthy(value("colorSpace")).then(|| py::str_of(value("colorSpace")))),
            ("gamma", py::truthy(value("gamma")).then(|| py::str_of(value("gamma")))),
            ("highlightRecovery", py::truthy(value("highlightRecovery")).then(|| "highlight recovery".to_string())),
        ];
        for (key, text) in entries {
            if let Some(text) = text {
                if ignored.contains(&key) { skipped.push(text) } else { applied.push(text) }
            }
        }
        let summary = if applied.is_empty() { String::new() } else { format!(" ({})", applied.join(", ")) };
        cut.report.note(format!(
            "{label}: its Splice Camera RAW decode overrides{summary} are not carried; receiving apps decode the original RAW using camera metadata."
        ));
        if !skipped.is_empty() {
            let tool = capabilities
                .as_ref()
                .map(|c| get(c, "tool"))
                .filter(|t| py::truthy(t))
                .map(py::str_of)
                .unwrap_or_else(|| "its decoder".into());
            cut.report.note(format!(
                "{label}: {tool} cannot take {}, so Splice's own export did not apply {} either.",
                skipped.join(", "),
                if skipped.len() == 1 { "it" } else { "them" }
            ));
        }
    }
    let pan = get(clip, "pan");
    if !(pan.is_null() || py::eq_num(pan, 0.0)) {
        cut.report.note(format!("{label}: clip pan is not carried by timeline interchange."));
    }
    let effects = effects_named(get(clip, "audioFx"));
    if !effects.is_empty() {
        cut.report.note(format!(
            "{label}: its audio {} {} not carried; receiving apps play the clip unprocessed.",
            effects.join(", "),
            if effects.len() == 1 { "is" } else { "are" }
        ));
    }
    let channel_map = get(clip, "channelMap");
    if !(channel_map.is_null() || channel_map.as_str() == Some("stereo")) {
        cut.report.note(format!("{label}: its channel mapping ({}) is not carried.", py::str_of(channel_map)));
    }
    let audio_transition = get(clip, "audioTransition");
    if !(as_heard || audio_transition.is_null() || audio_transition.as_str() == Some("auto")) {
        cut.report
            .note(format!("{label}: its sound transition override ({}) is not carried.", py::str_of(audio_transition)));
    }
    let eased_volume = match get(keys_value, "volume") {
        Value::Array(points) => points.iter().any(|p| p.is_object() && py::truthy(get(p, "ease"))),
        _ => false,
    };
    if eased_volume {
        cut.report.note(format!("{label}: eased volume keyframes are exported as linear ramps."));
    }
    if py::truthy(get(clip, "nativeVolumeOutsideTrim")) {
        cut.report.note(format!(
            "{label}: its Premiere volume keyframes outside the trimmed part of the clip are not carried."
        ));
    }
    if py::truthy(get(clip, "nativeTimeRemap")) {
        cut.report.note(format!(
            "{label}: its Premiere time-remapping curve is exported as a constant {}x speed.",
            py::g(speed_f)
        ));
    }
    if py::truthy(get(keys_value, "speed")) && keys_value.is_object() {
        cut.report.note(format!(
            "{label}: its speed ramp is exported as a constant {}x speed (its average); the clip keeps its source In and \
             Out, but the timing inside it is not carried.",
            py::g(speed_f)
        ));
    }
    let mut eased_keys: Vec<&String> = keys
        .iter()
        .filter(|(key, points)| {
            KEYFRAME_KEYS.contains(&key.as_str())
                && points.as_array().is_some_and(|ps| {
                    ps.iter().any(|p| {
                        p.is_object() && !(get(p, "interp").is_null() || get(p, "interp").as_str() == Some("linear"))
                    })
                })
        })
        .map(|(k, _)| k)
        .collect();
    eased_keys.sort();
    if !eased_keys.is_empty() {
        let shown: Vec<&str> = eased_keys.iter().map(|k| k.as_str()).collect();
        cut.report.note(format!(
            "{label}: its eased, held or bezier keyframes ({}) are exported as linear ramps between the keys.",
            shown.join(", ")
        ));
    }
    let effects_value = if get(clip, "effects").is_object() { get(clip, "effects") } else { &py::NONE };
    let named: Vec<String> = describe_effects(effects_value).into_iter().filter(|n| n != "speed ramp").collect();
    if !named.is_empty() {
        cut.report.note(format!(
            "{label}: its {} {} not carried by timeline interchange; receiving apps show the clip without {}",
            named.join(", "),
            if named.len() == 1 { "is" } else { "are" },
            if named.len() == 1 { "it." } else { "them." }
        ));
    }
    let streams = source_index.map(|i| cut.sources[i].audio_streams.len()).unwrap_or(0);
    if !get(clip, "audioStream").is_null() || (source_index.is_some() && streams > 1 && kind != "title") {
        let shown = if source_index.is_some() { streams.to_string() } else { "several".into() };
        cut.report.note(format!(
            "{label}: the source has {shown} audio streams; receiving apps choose their own channel mapping."
        ));
    }
    if !event.enabled {
        cut.report.note(format!("{label}: disabled in Splice."));
    }
    trim_to_range(cut, &mut event);
    if let Some(raw) = get(clip, "markers").as_array() {
        event.markers = clip_markers(cut, &event, clip, raw, sub_offset, &label);
        if source_index.is_none() {
            for marker in std::mem::take(&mut event.markers) {
                cut.report.note(format!("{label}: marker \"{}\" on this title was not exported.", marker.name));
            }
        }
    }
    Ok(Some(event))
}

/// The clip's markers, each on the record frame the editor shows it on (`migrate::marker_frames`): on
/// a reversed or ramped clip, and where the source has another rate or the clip another speed,
/// the reference's own sum gives a neighbouring frame or none.
fn clip_markers(
    cut: &mut Cut,
    event: &Event,
    clip: &Value,
    raw: &[Value],
    sub_offset: f64,
    label: &str,
) -> Vec<Marker> {
    let mut out = Vec::new();
    let rate = cut.rate.clone();
    let source = cut.source(event).cloned().unwrap_or_default();
    let grid = match (&source.rate, source.still) {
        (Some(r), false) => r.clone(),
        _ => rate.clone(),
    };
    let shown = clip.as_object().map(|clip| migrate::marker_frames(clip, ratio::to_f64(&rate)));
    for marker in raw.iter().take(MAX_CLIP_MARKERS) {
        if !marker.is_object() {
            continue;
        }
        let name_value =
            if py::truthy(get(marker, "name")) { get(marker, "name").clone() } else { Value::from("Marker") };
        let mut name = py::clean(&name_value, 500);
        if name.is_empty() {
            name = "Marker".into();
        }
        let time = py::number_or(get(marker, "time"), -1.0);
        let shown = shown
            .as_ref()
            .and_then(|frame| frame(time))
            .map(|frame| frame - cut.range_start)
            .filter(|frame| (event.record_in..event.record_out()).contains(frame));
        let Some(at_frame) = shown else {
            let suffix = if cut.range_start != 0 || cut.frames != 0 { " in the export range" } else { "" };
            cut.report.note(format!(
                "{label}: clip marker \"{name}\" lies outside the part of its source the clip shows{suffix} and was not exported."
            ));
            continue;
        };
        let at = ratio::from_repr(time).unwrap_or_default() + ratio::from_repr(sub_offset).unwrap_or_default();
        let at = ratio::qi(&ratio::round_half_up(&(at * &grid))) / &grid;
        out.push(Marker {
            frame: at_frame,
            name,
            id: py::clean(get(marker, "id"), 64),
            duration: seconds_frames(py::number(get(marker, "duration"), 0.0, 0.0, f64::INFINITY), &rate),
            color: marker_color(get(marker, "color")),
            note: py::clean(get(marker, "note"), 4000),
            source: Some(marker_source(event, &rate, at_frame - event.record_in, at)),
        });
    }
    out
}

/// The source time that is on frame `local` of `event` as exported, which plays at a constant
/// speed: the marker's own (`on_grid`, on its source's frames) where that is, else the time
/// `local` starts at, or on a reversed clip the middle of what it plays.
fn marker_source(event: &Event, rate: &Q, local: i64, on_grid: Q) -> Q {
    let step = &event.speed / rate;
    let position = (&on_grid - &event.source_in) / &step;
    let there = if event.reverse {
        // A time on a frame's edge belongs to the frame that ends its play there.
        let back = q(event.frames - local) - position;
        back > Q::zero() && back <= q(1)
    } else {
        // Near its start, so that it is `local` rounded and rounded down.
        let past = position - q(local);
        past >= Q::zero() && past < qr(49, 100)
    };
    if there {
        on_grid
    } else if event.reverse {
        &event.source_in + (q(event.frames - local) - qr(1, 2)) * step
    } else {
        &event.source_in + q(local) * step
    }
}

/// The length of a clip marker in record frames: its own is counted in its source's time.
pub fn marker_length(event: &Event, marker: &Marker) -> i64 {
    match marker.duration {
        0 => 0,
        n => frame(&ratio::round_half_up(&(q(n) / &event.speed))).max(1),
    }
}

/// `(first record frame, length in record frames)` of a clip marker on `event`, within it.
pub fn clip_marker_span(event: &Event, marker: &Marker) -> (i64, i64) {
    (marker.frame, marker_length(event, marker).min(event.record_out() - marker.frame))
}

fn trim_to_range(cut: &mut Cut, event: &mut Event) {
    let (first, last) = (cut.range_start, cut.range_start + cut.frames);
    let head = (first - event.record_in).max(0);
    let tail = (event.record_out() - last).max(0);
    if let Some(transition) = &event.transition {
        let window = event.record_in - transition.before;
        if window < first || head != 0 {
            cut.report.note(format!(
                "{}: its transition starts before the export range (or the timeline) and was replaced by a cut.",
                event.name
            ));
            event.transition = None;
        }
    }
    if head != 0 || tail != 0 {
        let step = Q::one() / &cut.rate * &event.speed;
        let moved = if event.reverse { tail } else { head };
        event.source_in += q(moved) * &step;
        if let Some(sound) = event.sound_in.as_mut() {
            *sound += q(moved) * &step;
        }
        if let Some(source) = cut.source(event)
            && !source.still
        {
            let grid = source.rate.clone().unwrap_or_else(|| cut.rate.clone());
            event.source_in = ratio::qi(&ratio::round_half_up(&(&event.source_in * &grid))) / &grid;
        }
        event.frames -= head + tail;
        event.fade_in = (event.fade_in - head).max(0);
        event.fade_out = (event.fade_out - tail).max(0);
        let end = head + event.frames;
        for (_, points) in event.keyframes.iter_mut() {
            *points = window(points, head, end);
        }
    }
    event.record_in = event.record_in.max(first) - first;
}

fn window(points: &[(i64, f64)], start: i64, end: i64) -> Vec<(i64, f64)> {
    let value = |at: i64| -> f64 {
        if at <= points[0].0 {
            return points[0].1;
        }
        for pair in points.windows(2) {
            let ((t0, v0), (t1, v1)) = (pair[0], pair[1]);
            if at <= t1 {
                return if t1 != t0 { v0 + (v1 - v0) * (at - t0) as f64 / (t1 - t0) as f64 } else { v1 };
            }
        }
        points[points.len() - 1].1
    };
    let mut out = vec![(0, value(start))];
    out.extend(points.iter().filter(|(t, _)| start < *t && *t < end).map(|(t, v)| (t - start, *v)));
    out.push((end - start, value(end)));
    out
}

/// First and end frame of a clip; both edges are rounded, so butted clips stay butted.
fn span(clip: &Value, rate: &Q) -> (i64, i64) {
    let start = py::number(get(clip, "start"), 0.0, 0.0, f64::INFINITY);
    (
        seconds_frames(start, rate),
        seconds_frames(start + py::number(get(clip, "duration"), 0.0, 0.0, f64::INFINITY), rate),
    )
}

fn timecode_policy(cut: &mut Cut, policy: &Value) -> Result<()> {
    let used: Vec<usize> = cut.used_sources().into_iter().filter(|i| !cut.sources[*i].still).collect();
    let mut unknown: Vec<String> = used
        .iter()
        .filter(|i| cut.sources[**i].timecode_state == "unknown")
        .map(|i| cut.sources[*i].name.clone())
        .collect();
    unknown.sort();
    if !unknown.is_empty() && policy.as_str() != Some("zero") {
        let mut shown = unknown.iter().take(8).cloned().collect::<Vec<_>>().join(", ");
        if unknown.len() > 8 {
            shown.push_str(&format!(" and {} more", unknown.len() - 8));
        }
        return Err(format!(
            "Start timecode could not be read for {shown}. Relink the original files, or choose to write 00:00:00:00 for \
             unreadable sources (receiving apps may then show them offline)."
        )
        .into());
    }
    for i in &used {
        let source = cut.sources[*i].clone();
        for note in &source.notes {
            cut.report.note(format!("Source {}: {note}.", source.name));
        }
        if source.timecode_state == "none" {
            cut.report.note(format!(
                "Source {} has no embedded start timecode; written as 00:00:00:00, which is what Resolve and Premiere \
                 assume for such files.",
                source.name
            ));
        }
    }
    let notes: Vec<String> = cut
        .events
        .iter()
        .filter(|e| cut.source(e).is_some_and(|s| s.timecode_state == "unknown" && !s.still))
        .map(|e| cut.label(e))
        .collect();
    for label in notes {
        cut.report.note(format!(
            "{label}: source start timecode unknown, written as 00:00:00:00 by choice; the receiving app may import this clip offline."
        ));
    }
    Ok(())
}

fn separate_overlaps(cut: &mut Cut) {
    let mut order: Vec<usize> = (0..cut.events.len()).collect();
    order.sort_by(|a, b| {
        let (ea, eb) = (&cut.events[*a], &cut.events[*b]);
        ea.record_in.cmp(&eb.record_in).then_with(|| ea.id.cmp(&eb.id))
    });
    let mut busy: Busy = Vec::new();
    for index in order {
        let event = &cut.events[index];
        let side = if event.kind == "audio" { -1 } else { 1 };
        let mut track = event.track;
        let (start, end) = (event.record_in, event.record_out());
        while busy.iter().any(|(k, spans)| *k == (side, track) && spans.iter().any(|(s, e)| start < *e && *s < end)) {
            track += side;
        }
        if track != event.track {
            let label = cut.label(event);
            cut.report.note(format!(
                "{label} overlapped another clip on its track and was moved to {}{}.",
                if side < 0 { 'A' } else { 'V' },
                track.abs()
            ));
            cut.events[index].track = track;
        }
        match busy.iter_mut().find(|(k, _)| *k == (side, track)) {
            Some((_, spans)) => spans.push((start, end)),
            None => busy.push(((side, track), vec![(start, end)])),
        }
    }
}

/// The most characters of a title with this style that are read: the reference's, or a credit
/// roll's.
pub(crate) fn title_text_limit(style: &Value) -> usize {
    if title_moves(style) { splice_model::edit::titles::ROLL_TEXT_LIMIT } else { 2000 }
}

/// Whether a title with this style rolls or crawls.
pub(crate) fn title_moves(style: &Value) -> bool {
    use splice_model::edit::titles::{MOTIONS, StyleOf};
    style.as_object().is_some_and(|s| StyleOf::map(s).choice("motion") != MOTIONS[0])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_boost_is_named_among_the_effects_left_out() {
        let fx = serde_json::json!({"boost": 24, "comp": {"enabled": true}});
        assert_eq!(effects_named(&fx), ["compressor", "boost"]);
        let fx = serde_json::json!({"boost": 0});
        assert!(effects_named(&fx).is_empty());
    }

    #[test]
    fn the_native_sound_effects_are_named_among_the_effects_left_out() {
        let fx = serde_json::json!({
            "hum": {"strength": 20}, "pitch": {"semitones": -2}, "deess": {"amount": 6}, "echo": {"amount": 10},
            "reverb": {"amount": 25}, "limiter": {"ceiling": 0}, "gate": {}
        });
        let all = ["gate", "hum removal", "pitch", "de-esser", "echo", "reverb", "limiter"];
        assert_eq!(effects_named(&fx), all);
        // Off, or set to do nothing: nothing is lost.
        let fx = serde_json::json!({"echo": {"amount": 0}, "limiter": {"ceiling": -1, "enabled": false}});
        assert!(effects_named(&fx).is_empty());
    }
}
