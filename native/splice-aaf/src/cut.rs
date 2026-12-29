//! A reference-shaped Splice project as a frame-exact cut list (`interchange/cut.py`), the part a
//! sound turnover needs: record positions snapped to the sequence's frame grid, source positions
//! to the source's own grid (and the exact sound In point beside them), transitions, fades,
//! keyframes, clip markers and the export range. Anything a turnover cannot carry is recorded in
//! the [`Report`] against the clip, with the reference's wording.
//!
//! This is a port of the reference's shared cut builder limited to what the AAF writer reads; the
//! picture-only notes it makes (camera RAW decode settings, named Splice effects) are not ported
//! (see `docs/native/architecture.md`). When `splice-interchange` lands its cut, the AAF plan
//! should take that one instead.

use std::collections::{BTreeMap, HashMap};

use serde_json::{Map, Value as Json};
use splice_model::migrate;

use crate::media::{self, ProbeBudget, Resolver, Source, TimecodeState, clean, py_g, resolve_source, truthy};
use crate::q::Q;
use crate::timecode::{frames_timecode, q_frames, seconds_frames, sequence_rate, timecode_frames};

pub const MAX_CLIPS: usize = 20_000;
pub const MAX_KEYFRAMES: usize = 2_000;
pub const MAX_CLIP_MARKERS: usize = 1000;
const TRANSITIONS: [&str; 3] = ["dissolve", "wipe", "fade"];
const KEYFRAME_KEYS: [&str; 6] = ["opacity", "x", "y", "scale", "rotation", "volume"];
const MARKER_COLORS: [&str; 8] = ["green", "red", "purple", "orange", "yellow", "white", "blue", "cyan"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InterchangeError(pub String);

impl std::fmt::Display for InterchangeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for InterchangeError {}

pub fn refuse<T>(message: impl Into<String>) -> Result<T, InterchangeError> {
    Err(InterchangeError(message.into()))
}

/// Per-format list of what could not be represented, each entry naming the clip.
#[derive(Clone, Debug, Default)]
pub struct Report {
    pub general: Vec<String>,
    pub by_format: Vec<(String, Vec<String>)>,
}

impl Report {
    pub fn add(&mut self, format: &str, message: impl Into<String>) {
        let message = message.into();
        let entries = match self.by_format.iter().position(|(f, _)| f == format) {
            Some(i) => &mut self.by_format[i].1,
            None => {
                self.by_format.push((format.to_string(), Vec::new()));
                &mut self.by_format.last_mut().expect("just pushed").1
            }
        };
        if !entries.contains(&message) {
            entries.push(message);
        }
    }

    pub fn note(&mut self, message: impl Into<String>) {
        let message = message.into();
        if !self.general.contains(&message) {
            self.general.push(message);
        }
    }

    pub fn format(&self, format: &str) -> &[String] {
        self.by_format.iter().find(|(f, _)| f == format).map(|(_, v)| v.as_slice()).unwrap_or(&[])
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Video,
    Audio,
    Title,
}

#[derive(Clone, Debug)]
pub struct Transition {
    /// "dissolve", "wipe" or "fade" (dip to black).
    pub kind: String,
    pub frames: i64,
    /// Frames of the transition before the cut.
    pub before: i64,
    pub power: bool,
}

#[derive(Clone, Debug)]
pub struct Marker {
    pub frame: i64,
    pub name: String,
    pub id: String,
    pub duration: i64,
    pub color: String,
    pub note: String,
}

#[derive(Clone, Debug)]
pub struct Event {
    pub id: String,
    pub kind: Kind,
    /// > 0 picture and title tracks, < 0 sound tracks.
    pub track: i64,
    /// Sequence frames from the export's first frame.
    pub record_in: i64,
    pub frames: i64,
    /// Index into [`Cut::sources`].
    pub source: Option<usize>,
    /// Seconds from the media file's first sample, on the source's frame grid.
    pub source_in: Q,
    pub speed: Q,
    pub reverse: bool,
    pub name: String,
    pub enabled: bool,
    pub embedded_audio: bool,
    pub transition: Option<Transition>,
    pub volume: f64,
    pub fade_in: i64,
    pub fade_out: i64,
    /// key → [(frame from the clip's start, value)].
    pub keyframes: BTreeMap<String, Vec<(i64, f64)>>,
    pub link_group: Option<String>,
    pub markers: Vec<Marker>,
    pub audio_stream: Option<i64>,
    pub channel_map: String,
    pub pan: f64,
    /// The exact source In point (seconds), not snapped to frames, for sound.
    pub sound_in: Option<Q>,
    /// See [`crate::flatten::GOES_OUT`] and [`crate::flatten::NESTED_IN`].
    pub goes_out: bool,
    pub nested_in: Option<String>,
}

impl Event {
    pub fn record_out(&self) -> i64 {
        self.record_in + self.frames
    }
}

pub struct Cut {
    pub name: String,
    pub rate: Q,
    pub width: i64,
    pub height: i64,
    pub tc_start: i64,
    pub drop: bool,
    pub frames: i64,
    pub events: Vec<Event>,
    pub sources: Vec<Source>,
    pub source_index: HashMap<String, usize>,
    pub markers: Vec<Marker>,
    pub report: Report,
    pub range_start: i64,
    pub track_mix: Map<String, Json>,
    pub path_rules: Vec<(String, String)>,
}

impl Cut {
    pub fn timecode(&self, frame: i64) -> String {
        frames_timecode(self.tc_start + frame, self.rate, self.drop).unwrap_or_else(|_| "--:--:--:--".into())
    }

    /// How a report names a clip: name, track and record timecode.
    pub fn label(&self, event: &Event) -> String {
        let track = format!("{}{}", if event.track < 0 { "A" } else { "V" }, event.track.abs());
        let name = if event.name.is_empty() { "Clip" } else { &event.name };
        format!("{name} ({track} at {})", self.timecode(event.record_in))
    }

    pub fn source(&self, event: &Event) -> Option<&Source> {
        event.source.map(|i| &self.sources[i])
    }
}

/// `float(value)` clamped to `[low, high]`, `default` when not a finite number.
pub fn number(value: Option<&Json>, default: f64, low: f64, high: f64) -> f64 {
    let n = match value {
        Some(Json::Number(n)) => n.as_f64(),
        Some(Json::Bool(b)) => Some(if *b { 1.0 } else { 0.0 }),
        Some(Json::String(s)) => s.trim().parse::<f64>().ok(),
        _ => None,
    };
    match n {
        Some(v) if v.is_finite() => v.clamp(low, high),
        _ => default,
    }
}

fn any(value: Option<&Json>, default: f64) -> f64 {
    number(value, default, f64::NEG_INFINITY, f64::INFINITY)
}

fn speed_of(value: Option<&Json>) -> Q {
    Q::from_f64(number(value.or(Some(&Json::from(1))), 1.0, 0.1, 16.0)).limit_denominator(10000)
}

fn marker_color(value: Option<&Json>) -> String {
    match value {
        Some(Json::String(s)) if MARKER_COLORS.contains(&s.as_str()) => s.clone(),
        _ => String::new(),
    }
}

/// Names of the enabled audio effects in a clip, track or master setting.
pub fn effects_named(fx: Option<&Json>) -> Vec<&'static str> {
    let Some(Json::Object(fx)) = fx else { return Vec::new() };
    let mut out = Vec::new();
    for (key, name) in [("eq", "EQ"), ("comp", "compressor"), ("gate", "gate"), ("denoise", "de-noise")] {
        if let Some(Json::Object(effect)) = fx.get(key) {
            let enabled = effect.get("enabled") != Some(&Json::Bool(false));
            if enabled && (key != "eq" || effect.get("bands").is_some_and(truthy)) {
                out.push(name);
            }
        }
    }
    if fx.get("boost").and_then(Json::as_f64).is_some_and(|b| b != 0.0) {
        out.push("boost");
    }
    for (key, main, name) in NATIVE_SOUND {
        if let Some(Json::Object(effect)) = fx.get(key)
            && effect.get("enabled") != Some(&Json::Bool(false))
            && (main.is_empty() || effect.get(main).and_then(Json::as_f64) != Some(0.0))
        {
            out.push(name);
        }
    }
    out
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

fn str_id(v: &Json) -> String {
    match v {
        Json::String(s) => s.clone(),
        Json::Number(n) => n.to_string(),
        Json::Bool(b) => {
            if *b {
                "True".into()
            } else {
                "False".into()
            }
        }
        Json::Null => "None".into(),
        other => other.to_string(),
    }
}

/// Options of a turnover that the cut reads.
#[derive(Clone, Debug, Default)]
pub struct CutOptions {
    pub start_timecode: Option<Json>,
    pub drop_frame: Option<bool>,
    pub range: Option<Json>,
    pub path_map: Option<Json>,
    pub unknown_timecode: Option<String>,
    pub max_probes: Option<f64>,
    pub probe_seconds: Option<f64>,
}

impl CutOptions {
    pub fn from_json(options: &Map<String, Json>) -> CutOptions {
        CutOptions {
            start_timecode: options.get("startTimecode").filter(|v| truthy(v)).cloned(),
            drop_frame: options.get("dropFrame").filter(|v| !v.is_null()).map(truthy),
            range: options.get("range").cloned(),
            path_map: options.get("pathMap").cloned(),
            unknown_timecode: options.get("unknownTimecode").and_then(Json::as_str).map(String::from),
            max_probes: options.get("maxProbes").and_then(Json::as_f64),
            probe_seconds: options.get("probeSeconds").and_then(Json::as_f64),
        }
    }
}

fn span(clip: &Map<String, Json>, rate: Q) -> (i64, i64) {
    let start = number(clip.get("start"), 0.0, 0.0, f64::INFINITY);
    let duration = number(clip.get("duration"), 0.0, 0.0, f64::INFINITY);
    (seconds_frames(start, rate), seconds_frames(start + duration, rate))
}

pub fn build_cut(project: &Json, options: &CutOptions, resolver: &Resolver) -> Result<Cut, InterchangeError> {
    let Some(p) = project.as_object() else { return refuse("Invalid project") };
    let (Some(Json::Array(clips)), Some(Json::Array(media_list))) = (p.get("clips"), p.get("media")) else {
        return refuse("Invalid project");
    };
    if clips.len() > MAX_CLIPS || media_list.len() > MAX_CLIPS {
        return refuse(format!("Timeline interchange supports up to {MAX_CLIPS} clips and sources"));
    }
    let rate = sequence_rate(p.get("fps").unwrap_or(&Json::from(25))).map_err(InterchangeError)?;
    let width = number(p.get("width"), 1920.0, 16.0, 16384.0) as i64;
    let height = number(p.get("height"), 1080.0, 16.0, 16384.0) as i64;
    let drop_rate = crate::timecode::is_drop_rate(rate);
    let drop = drop_rate
        && match options.drop_frame {
            Some(wanted) => wanted,
            None => p.get("dropFrame") != Some(&Json::Bool(false)),
        };
    let start = options.start_timecode.clone().or_else(|| p.get("startTimecode").filter(|v| truthy(v)).cloned());
    let tc_start = match &start {
        Some(Json::Number(n)) if n.is_i64() || n.is_u64() => {
            let v = n.as_i64().unwrap_or(-1);
            if v < 0 {
                return refuse("Sequence start timecode: it is before 00:00:00:00");
            }
            v
        }
        other => {
            let text = match other {
                Some(Json::String(s)) => s.clone(),
                Some(v) if truthy(v) => str_id(v),
                _ => "01:00:00:00".into(),
            };
            timecode_frames(&text, rate, Some(drop))
                .map_err(|e| InterchangeError(format!("Sequence start timecode: {e}")))?
        }
    };
    let mut report = Report::default();
    let max_probes =
        options.max_probes.map(|v| v.clamp(0.0, media::MAX_PROBES as f64) as usize).unwrap_or(media::MAX_PROBES);
    let probe_seconds =
        options.probe_seconds.map(|v| v.clamp(0.0, media::PROBE_SECONDS)).unwrap_or(media::PROBE_SECONDS);
    let mut budget = ProbeBudget::new(max_probes, probe_seconds);
    let rules = media::path_rules(options.path_map.as_ref()).map_err(InterchangeError)?;
    // media by id, and subclips resolved to their root media and offset
    let mut media_by_id: HashMap<String, &Map<String, Json>> = HashMap::new();
    for item in media_list {
        if let Some(obj) = item.as_object()
            && let Some(id) = obj.get("id").filter(|v| !v.is_null())
        {
            media_by_id.insert(str_id(id), obj);
        }
    }
    let mut subclips: HashMap<String, (String, f64, Option<String>)> = HashMap::new();
    for (mid, item) in &media_by_id {
        if !item.get("parentMediaId").is_some_and(truthy) {
            continue;
        }
        let (mut cur, mut offset, mut seen, mut valid) = (mid.clone(), 0.0f64, Vec::new(), true);
        loop {
            if seen.contains(&cur) {
                valid = false;
                break;
            }
            seen.push(cur.clone());
            let Some(entry) = media_by_id.get(&cur) else { break };
            if !entry.get("parentMediaId").is_some_and(truthy) {
                break;
            }
            offset += number(entry.get("subclipIn"), 0.0, 0.0, f64::INFINITY);
            let parent = str_id(&entry["parentMediaId"]);
            if !media_by_id.contains_key(&parent) {
                valid = false;
                break;
            }
            cur = parent;
        }
        if valid {
            let name = clean(item.get("name").unwrap_or(&Json::Null), 240);
            subclips.insert(mid.clone(), (cur, offset, (!name.is_empty()).then_some(name)));
        }
    }
    let mut sources = Vec::new();
    let mut source_index = HashMap::new();
    for item in media_list {
        let Some(obj) = item.as_object() else { continue };
        let Some(id) = obj.get("id").filter(|v| !v.is_null()) else { continue };
        let mid = str_id(id);
        if subclips.contains_key(&mid) {
            continue;
        }
        let mut source = resolve_source(obj, rate, &mut budget, resolver);
        if let (Some(path), false) = (source.path.clone(), rules.is_empty()) {
            source.original_path = Some(path.clone());
            let (mapped, rule) = media::map_path(&path, &rules);
            source.path = Some(mapped.clone());
            source.path_rule = rule;
            if let Some(problem) = media::invalid_on_target(&path, rule.map(|r| &rules[r])) {
                report.note(format!(
                    "Path mapping: source {} maps to {mapped}, but {problem}; the receiving machine cannot find it \
                     there. Rename the file (or map it to a POSIX path) and export again.",
                    source.name
                ));
            }
        }
        source_index.insert(mid, sources.len());
        sources.push(source);
    }
    if !budget.skipped.is_empty() {
        let mut shown = budget.skipped.iter().take(20).cloned().collect::<Vec<_>>().join(", ");
        if budget.skipped.len() > 20 {
            shown += &format!(" and {} more", budget.skipped.len() - 20);
        }
        report.note(format!(
            "Probing stopped after {} s or {} files; not probed: {shown}. Their start timecode, rate and audio \
             layout come only from what Splice already knew.",
            py_g(budget.seconds),
            media::MAX_PROBES
        ));
    }
    let total = clips.iter().filter_map(Json::as_object).map(|c| span(c, rate).1).max().unwrap_or(0);
    let (mut first, mut last) = (0, total);
    if let Some(Json::Object(range)) = &options.range {
        first = seconds_frames(number(range.get("start"), 0.0, 0.0, f64::INFINITY), rate).max(0);
        let end_default = Q::int(total).div(rate).to_f64();
        last = total.min(seconds_frames(number(range.get("end"), end_default, 0.0, f64::INFINITY), rate));
        if last <= first {
            return refuse("The export range is empty");
        }
    }
    let name = {
        let raw = p.get("name").filter(|v| truthy(v)).cloned().unwrap_or(Json::String("Untitled".into()));
        let n = clean(&raw, 200);
        if n.is_empty() { "Untitled".to_string() } else { n }
    };
    let mut cut = Cut {
        name,
        rate,
        width,
        height,
        tc_start,
        drop,
        frames: last - first,
        events: Vec::new(),
        sources,
        source_index,
        markers: Vec::new(),
        report,
        range_start: first,
        track_mix: p.get("trackMix").and_then(Json::as_object).cloned().unwrap_or_default(),
        path_rules: rules,
    };
    if frames_timecode(tc_start + cut.frames, rate, drop).is_err() {
        return refuse("The sequence runs past 24 hours of timecode; choose an earlier start timecode");
    }
    let items: HashMap<String, &Json> =
        media_list.iter().filter_map(|m| Some((str_id(m.get("id").filter(|v| !v.is_null())?), m))).collect();
    for clip in clips.iter().filter_map(Json::as_object) {
        if let Some(event) = make_event(&mut cut, clip, &subclips) {
            let input = clip.get("mediaId").and_then(|id| items.get(&str_id(id)));
            if event.kind != Kind::Audio
                && let Some(input) =
                    input.and_then(|m| splice_model::input_color::not_carried(m, |id| items.get(id).copied()))
            {
                cut.report.note(format!(
                    "{}: the {input} of its source is not carried; set it where you open this.",
                    event.name
                ));
            }
            let item = clip.get("mediaId").map(str_id).and_then(|id| media_by_id.get(&id).copied());
            let fields: Vec<&str> = [
                ("scene", "scene"),
                ("shot", "shot"),
                ("take", "take"),
                ("logNote", "log note"),
                ("colorLabel", "label"),
                ("bin", "bin"),
                ("camera", "camera"),
            ]
            .iter()
            .filter(|(k, _)| item.is_some_and(|i| i.get(*k).is_some_and(truthy)))
            .map(|(_, l)| *l)
            .collect();
            if !fields.is_empty() {
                cut.report.note(format!("{}: editorial metadata omitted: {}.", event.name, fields.join(", ")));
            }
            cut.events.push(event);
        }
    }
    timecode_policy(&mut cut, options.unknown_timecode.as_deref())?;
    separate_overlaps(&mut cut);
    cut.events.sort_by_key(|e| (e.kind == Kind::Audio, e.track.abs(), e.record_in));
    if let Some(Json::Array(markers)) = p.get("markers") {
        for marker in markers.iter().filter_map(Json::as_object) {
            let frame = seconds_frames(number(marker.get("time"), 0.0, 0.0, f64::INFINITY), rate);
            if first <= frame && frame < last.max(first + 1) {
                let name =
                    clean(marker.get("name").filter(|v| truthy(v)).unwrap_or(&Json::String("Marker".into())), 500);
                cut.markers.push(Marker {
                    frame: frame - first,
                    name,
                    id: clean(marker.get("id").unwrap_or(&Json::Null), 64),
                    duration: seconds_frames(number(marker.get("duration"), 0.0, 0.0, f64::INFINITY), rate),
                    color: marker_color(marker.get("color")),
                    note: clean(marker.get("note").unwrap_or(&Json::Null), 4000),
                });
            } else {
                let shown = match marker.get("name") {
                    Some(Json::String(s)) => s.clone(),
                    Some(other) => str_id(other),
                    None => "None".into(),
                };
                cut.report.note(format!("Marker \"{shown}\" lies outside the export range and was not exported."));
            }
        }
    }
    if let Some(Json::Array(captions)) = p.get("captions") {
        for caption in captions.iter().filter_map(Json::as_object) {
            let text: String = match caption.get("text") {
                Some(Json::String(s)) => s.chars().take(40).collect(),
                Some(other) => str_id(other).chars().take(40).collect(),
                None => String::new(),
            };
            let at = (seconds_frames(number(caption.get("start"), 0.0, 0.0, f64::INFINITY), rate) - first).max(0);
            cut.report.note(format!(
                "Caption \"{text}\" at {}: captions are not part of timeline interchange; export them as subtitles.",
                cut.timecode(at)
            ));
        }
        if !captions.is_empty() && p.get("captionStyle").is_some_and(Json::is_object) {
            cut.report
                .note("How the captions look is not exported: burn them into a picture export to keep it.".to_string());
        }
    }
    let mix = cut.track_mix.clone();
    for (key, mix) in &mix {
        let Some(mix) = mix.as_object() else { continue };
        let Ok(number_key) = key.trim().parse::<i64>() else { continue };
        let track = number_key.abs();
        let gain_changed = mix.get("gain").is_some_and(|g| g.as_f64() != Some(100.0));
        if gain_changed
            || mix.get("pan").is_some_and(truthy)
            || mix.get("mute").is_some_and(truthy)
            || mix.get("solo").is_some_and(truthy)
            || mix.get("outputStages").is_some_and(truthy)
        {
            cut.report.note(format!(
                "Audio track A{track} mixer settings (gain, pan, mute or solo) are not carried; interchange formats \
                 have no track mixer."
            ));
        }
        let keyframes = mix.get("keyframes").and_then(Json::as_object);
        let mut lost: Vec<String> = effects_named(mix.get("fx")).iter().map(|s| s.to_string()).collect();
        if keyframes.is_some_and(|k| k.get("volume").is_some_and(truthy)) {
            lost.push("volume automation".into());
        }
        if keyframes.is_some_and(|k| k.get("pan").is_some_and(truthy)) {
            lost.push("pan automation".into());
        }
        if let Some(stem) = mix.get("stem").filter(|v| truthy(v)) {
            lost.push(format!("stem \"{}\"", str_id(stem)));
        }
        if let Some(route) = mix.get("route").filter(|v| !v.is_null() && v.as_str() != Some("front")) {
            lost.push(format!("5.1 placement ({})", str_id(route)));
        }
        if mix.get("channels").and_then(Json::as_str) == Some("mono") {
            lost.push("mono track".into());
        }
        if !lost.is_empty() {
            cut.report.note(format!(
                "Audio track A{track}: {} not carried; interchange formats have no track effects, automation or \
                 stems. Export stems or iso WAVs for the mixer.",
                lost.join(", ")
            ));
        }
    }
    let master = effects_named(p.get("masterFx"));
    if !master.is_empty() {
        cut.report.note(format!("Master bus {} not carried; deliver a printed mix or stems.", master.join(" and ")));
    }
    Ok(cut)
}

fn make_event(
    cut: &mut Cut,
    clip: &Map<String, Json>,
    subclips: &HashMap<String, (String, f64, Option<String>)>,
) -> Option<Event> {
    let rate = cut.rate;
    let kind = match clip.get("type").and_then(Json::as_str) {
        Some("video") => Some(Kind::Video),
        Some("audio") => Some(Kind::Audio),
        Some("title") => Some(Kind::Title),
        _ => None,
    };
    let raw_media_id = clip.get("mediaId").filter(|v| !v.is_null()).map(str_id);
    let sub = raw_media_id.as_ref().and_then(|id| subclips.get(id));
    let (source_idx, sub_offset, sub_name) = match sub {
        Some((parent, offset, name)) => (cut.source_index.get(parent).copied(), *offset, name.clone()),
        None => (raw_media_id.as_ref().and_then(|id| cut.source_index.get(id).copied()), 0.0, None),
    };
    let name = if kind == Some(Kind::Title) {
        let text = |most| clean(clip.get("title").unwrap_or(&Json::Null), most);
        splice_model::edit::titles::roll_name(&text(4000), clip.get("titleStyle")).unwrap_or_else(|| text(240))
    } else if let Some(n) = sub_name {
        n
    } else if let Some(i) = source_idx {
        cut.sources[i].name.clone()
    } else {
        clean(clip.get("name").filter(|v| truthy(v)).unwrap_or(&Json::String("Clip".into())), 240)
    };
    let (start, end) = span(clip, rate);
    let frames = end - start;
    let track = {
        let t = number(clip.get("track"), 1.0, -64.0, 64.0) as i64;
        if t == 0 { 1 } else { t }
    };
    let at = if start >= cut.range_start {
        frames_timecode(cut.tc_start + (start - cut.range_start).max(0), rate, cut.drop)
            .unwrap_or_else(|_| "--:--:--:--".into())
    } else {
        "before the range".into()
    };
    let label = format!(
        "{} ({}{} at {at})",
        if name.is_empty() { "Clip" } else { &name },
        if track < 0 { "A" } else { "V" },
        track.abs()
    );
    let report = &mut cut.report;
    let Some(kind) = kind.filter(|_| frames > 0) else {
        report.note(format!("{label}: not exported because it has no supported type or length."));
        return None;
    };
    if start + frames <= cut.range_start || start >= cut.range_start + cut.frames {
        return None;
    }
    if kind != Kind::Title && source_idx.is_none() {
        report.note(format!("{label}: not exported because its source is missing from the project."));
        return None;
    }
    let source = source_idx.map(|i| cut.sources[i].clone());
    if let Some(s) = &source {
        if s.multicam {
            report.note(format!(
                "{label}: not exported because it is an un-flattened multicam clip; flatten multicam before timeline \
                 interchange export."
            ));
            return None;
        }
        if s.adjustment {
            report.note(format!(
                "{label}: adjustment clip: its grade of the tracks beneath is not carried; export that grade as a .cube \
                 LUT from the Color section to rebuild it."
            ));
            if let Some(note) = clip.get("color").and_then(splice_model::grade::not_carried) {
                report.note(format!("{label}: {note}"));
            }
            return None;
        }
        if s.nested || s.generator {
            let what = if s.nested { "a nested sequence" } else { "a Premiere-native generator" };
            report.note(format!(
                "{label}: not exported because it is {what}; decompose in place or export that sequence."
            ));
            return None;
        }
    }
    let mut event = Event {
        id: clip.get("id").map(str_id).unwrap_or_else(|| "None".into()),
        kind,
        track,
        record_in: start,
        frames,
        source: source_idx,
        source_in: Q::ZERO,
        speed: speed_of(clip.get("speed")),
        reverse: clip.get("reverse").is_some_and(truthy),
        name: name.clone(),
        enabled: clip.get("enabled") != Some(&Json::Bool(false)) && clip.get("disabled") != Some(&Json::Bool(true)),
        embedded_audio: false,
        transition: None,
        volume: number(clip.get("volume"), 100.0, 0.0, 200.0),
        fade_in: seconds_frames(number(clip.get("fadeIn"), 0.0, 0.0, f64::INFINITY), rate),
        fade_out: seconds_frames(number(clip.get("fadeOut"), 0.0, 0.0, f64::INFINITY), rate),
        keyframes: BTreeMap::new(),
        link_group: clip.get("linkGroup").and_then(Json::as_str).map(String::from),
        markers: Vec::new(),
        audio_stream: match clip.get("audioStream") {
            Some(Json::Number(n)) if n.is_i64() => n.as_i64(),
            _ => None,
        },
        channel_map: match clip.get("channelMap").and_then(Json::as_str) {
            Some(m @ ("left" | "right" | "mono" | "swap")) => m.to_string(),
            _ => "stereo".into(),
        },
        pan: number(clip.get("pan"), 0.0, -100.0, 100.0),
        sound_in: None,
        goes_out: clip.contains_key(crate::flatten::GOES_OUT),
        nested_in: clip.get(crate::flatten::NESTED_IN).and_then(Json::as_str).map(str::to_string),
    };
    let asked = any(clip.get("speed").or(Some(&Json::from(1))), 1.0);
    if (asked - event.speed.to_f64()).abs() > 1e-6 {
        report.note(format!(
            "{label}: speed {}x is outside the 0.1x-16x timeline interchange carries; written as {}x.",
            py_g(asked),
            py_g(event.speed.to_f64())
        ));
    }
    if let Some(s) = &source {
        let grid = match s.rate {
            Some(r) if !s.still => r,
            _ => rate,
        };
        let clip_in = number(clip.get("in"), 0.0, 0.0, f64::INFINITY);
        event.sound_in = Some(Q::from_f64(clip_in).add(Q::from_f64(sub_offset)));
        let exact = Q::from_f64(clip_in + sub_offset).mul(grid);
        let frame = exact.round_half_up();
        event.source_in = if s.still { Q::ZERO } else { Q::new(frame, 1).div(grid) };
        if !s.still && exact.sub(Q::new(frame, 1)).abs() > Q::new(1, 1000) {
            report.note(format!(
                "{label}: its source in point ({:.4} s) falls between source frames; exported at frame {frame} ({:.4} s).",
                exact.div(grid).to_f64(),
                Q::new(frame, 1).div(grid).to_f64()
            ));
        }
        event.embedded_audio =
            kind == Kind::Video && clip.get("embeddedAudio") != Some(&Json::Bool(false)) && s.has_audio && !s.still;
    }
    if clip.get("transitionClock").is_some_and(truthy) {
        report.note(format!("{label}: cropped transition timing is not carried by timeline interchange."));
    }
    if clip.get("pictureDip").is_some_and(truthy) || clip.get("fadeClock").is_some_and(truthy) {
        report.note(format!("{label}: retimed fades are not carried by timeline interchange."));
    }
    let empty = Map::new();
    let keys = clip.get("keyframes").and_then(Json::as_object).unwrap_or(&empty);
    for (key, points) in keys {
        let Some(points) = points.as_array().filter(|_| KEYFRAME_KEYS.contains(&key.as_str())) else {
            report.note(format!("{label}: keyframes for \"{key}\" are not carried by timeline interchange."));
            continue;
        };
        let mut kept: Vec<(i64, f64)> = points
            .iter()
            .take(MAX_KEYFRAMES)
            .filter_map(Json::as_object)
            .map(|p| (seconds_frames(number(p.get("time"), 0.0, 0.0, f64::INFINITY), rate), any(p.get("value"), 0.0)))
            .collect();
        kept.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal)));
        if !kept.is_empty() {
            event.keyframes.insert(key.clone(), kept);
        }
    }
    let style = clip.get("transition").and_then(Json::as_str);
    match style {
        Some(s) if TRANSITIONS.contains(&s) && kind != Kind::Title => {
            let mut requested = number(clip.get("transitionDuration"), 0.5, 0.0, f64::INFINITY);
            if requested == 0.0 {
                requested = 0.5;
            }
            let requested = requested.max(1.0 / rate.to_f64()).min(7200.0);
            let before = number(clip.get("transitionBefore"), 0.0, 0.0, f64::INFINITY).min(requested);
            let length = seconds_frames(requested, rate).min(frames + seconds_frames(before, rate));
            // (A sound's "fade" is a dip: `plan` writes the cut and says so.)
            event.transition = Some(Transition {
                kind: s.to_string(),
                frames: length.max(1),
                before: seconds_frames(before, rate),
                power: clip.get("transitionMatchName").and_then(Json::as_str) == Some("Constant Power"),
            });
        }
        Some(s) if TRANSITIONS.contains(&s) => {
            report.note(format!("{label}: title transitions are not carried; the title cuts in and out."));
        }
        Some("native") => {
            let what =
                clip.get("transitionMatchName").filter(|v| truthy(v)).map(str_id).unwrap_or_else(|| "unknown".into());
            report
                .note(format!("{label}: its Premiere-native transition ({what}) is not carried; the cut is exported."));
        }
        _ => {
            let given = clip.get("transition");
            let none = matches!(given, None | Some(Json::Null))
                || matches!(given, Some(Json::String(s)) if s.is_empty() || s == "none");
            if !none && kind != Kind::Title {
                let shown = given.map(str_id).unwrap_or_default();
                report.note(format!("{label}: transition \"{shown}\" is not carried; the cut is exported."));
            }
        }
    }
    let color = clip.get("color").and_then(Json::as_object).unwrap_or(&empty);
    let graded = ["brightness", "contrast", "saturation"]
        .iter()
        .any(|k| color.get(*k).is_some_and(|v| v.as_f64() != Some(100.0)))
        || ["exposure", "temperature", "tint", "lift", "gamma", "gain", "curves"]
            .iter()
            .any(|k| color.get(*k).is_some_and(truthy));
    let lut = color.get("lut").is_some_and(truthy);
    if graded || lut {
        report.note(format!(
            "{label}: its Splice grade{} is not carried; grade from the source media.",
            if lut { " and LUT" } else { "" }
        ));
    }
    let grade = color.get("grade").and_then(Json::as_object).unwrap_or(&empty);
    let tools: Vec<&str> = [
        ("colour wheels", ["lift", "gamma", "gain", "offset"].iter().any(|k| grade.get(*k).is_some_and(truthy))),
        ("curves", grade.get("curves").is_some_and(truthy)),
        ("hue vs saturation curve", grade.get("hueSat").is_some_and(truthy)),
        ("contrast pivot", grade.contains_key("pivot")),
    ]
    .iter()
    .filter(|(_, present)| *present)
    .map(|(n, _)| *n)
    .collect();
    if !tools.is_empty() {
        report.note(format!(
            "{label}: its {} are not carried; Export .cube in the Color section takes the whole grade as a LUT.",
            tools.join(", ")
        ));
    }
    let keyed: Vec<&str> = ["exposure", "temperature", "tint", "brightness", "contrast", "saturation"]
        .into_iter()
        .filter(|k| keys.get(*k).is_some_and(truthy))
        .collect();
    if !keyed.is_empty() {
        report.note(format!("{label}: its grade keyframes ({}) are not carried.", keyed.join(", ")));
    }
    if let Some(note) = clip.get("color").and_then(splice_model::grade::not_carried) {
        report.note(format!("{label}: {note}"));
    }
    if let Some(note) = clip.get("color").and_then(splice_model::secondary::not_carried) {
        report.note(format!("{label}: {note}"));
    }
    // (An AAF holds sound, and a rendered movie as its picture: nothing hidden shows in it.)
    if let Some(note) = splice_model::finish::not_carried(&Json::Object(clip.clone())) {
        report.note(format!("{label}: {note}"));
    }
    if let Some(note) = splice_model::transition::not_carried(&Json::Object(clip.clone())) {
        report.note(format!("{label}: {note}"));
    }
    if let Some(note) = splice_model::separate::not_carried(&Json::Object(clip.clone())) {
        report.note(format!("{label}: {note}"));
    }
    if let Some(note) = splice_model::denoise::not_carried(&Json::Object(clip.clone())) {
        report.note(format!("{label}: {note}"));
    }
    if let Some(note) = splice_model::maps::not_carried(&Json::Object(clip.clone())) {
        report.note(format!("{label}: {note}"));
    }
    if grade.get("bypass").is_some_and(truthy) {
        report.note(format!(
            "{label}: its grade is bypassed in Splice; receiving apps get the ungraded clip and none of its grade."
        ));
    }
    if let Some(s) = &source {
        if let Some(l) = &s.input_lut {
            report.note(format!("{label}: the input LUT of its source ({l}) is not carried."));
        }
        if let Some(m) = &s.color_matrix {
            report.note(format!("{label}: the untagged color matrix override of its source ({m}) is not carried."));
        }
    }
    if !matches!(clip.get("pan"), None | Some(Json::Null)) && clip.get("pan").and_then(Json::as_f64) != Some(0.0) {
        report.note(format!("{label}: clip pan is not carried by timeline interchange."));
    }
    let effects = effects_named(clip.get("audioFx"));
    if !effects.is_empty() {
        report.note(format!(
            "{label}: its audio {} {} not carried; receiving apps play the clip unprocessed.",
            effects.join(", "),
            if effects.len() == 1 { "is" } else { "are" }
        ));
    }
    if let Some(m) = clip.get("channelMap").filter(|v| !v.is_null() && v.as_str() != Some("stereo")) {
        report.note(format!("{label}: its channel mapping ({}) is not carried.", str_id(m)));
    }
    if let Some(t) = clip.get("audioTransition").filter(|v| !v.is_null() && v.as_str() != Some("auto")) {
        report.note(format!("{label}: its sound transition override ({}) is not carried.", str_id(t)));
    }
    let volume_points = keys.get("volume").and_then(Json::as_array);
    if volume_points.is_some_and(|ps| ps.iter().any(|p| p.get("ease").is_some_and(truthy))) {
        report.note(format!("{label}: eased volume keyframes are exported as linear ramps."));
    }
    if clip.get("nativeVolumeOutsideTrim").is_some_and(truthy) {
        report.note(format!(
            "{label}: its Premiere volume keyframes outside the trimmed part of the clip are not carried."
        ));
    }
    if clip.get("nativeTimeRemap").is_some_and(truthy) {
        report.note(format!(
            "{label}: its Premiere time-remapping curve is exported as a constant {}x speed.",
            py_g(event.speed.to_f64())
        ));
    }
    if keys.get("speed").is_some_and(truthy) {
        report.note(format!(
            "{label}: its speed ramp is exported as a constant {}x speed (its average); the clip keeps its source \
             In and Out, but the timing inside it is not carried.",
            py_g(event.speed.to_f64())
        ));
    }
    let eased: Vec<&String> = keys
        .iter()
        .filter(|(k, points)| {
            KEYFRAME_KEYS.contains(&k.as_str())
                && points.as_array().is_some_and(|ps| {
                    ps.iter().any(|p| {
                        p.as_object().is_some_and(|p| {
                            !matches!(p.get("interp"), None | Some(Json::Null))
                                && p.get("interp").and_then(Json::as_str) != Some("linear")
                        })
                    })
                })
        })
        .map(|(k, _)| k)
        .collect();
    if !eased.is_empty() {
        let names: Vec<&str> = eased.iter().map(|s| s.as_str()).collect();
        report.note(format!(
            "{label}: its eased, held or bezier keyframes ({}) are exported as linear ramps between the keys.",
            names.join(", ")
        ));
    }
    let streams = source.as_ref().map(|s| s.audio_streams.len()).unwrap_or(0);
    if !matches!(clip.get("audioStream"), None | Some(Json::Null))
        || (source.is_some() && streams > 1 && kind != Kind::Title)
    {
        let count = if source.is_some() { streams.to_string() } else { "several".into() };
        report.note(format!(
            "{label}: the source has {count} audio streams; receiving apps choose their own channel mapping."
        ));
    }
    if !event.enabled {
        report.note(format!("{label}: disabled in Splice."));
    }
    trim_to_range(cut, &mut event);
    if let Some(Json::Array(raw)) = clip.get("markers") {
        event.markers = clip_markers(cut, &event, clip, raw, &label);
    }
    Some(event)
}

/// The clip's markers on the record frames the editor shows them on (`migrate::marker_frames`): the
/// report counts the ones an AAF leaves out, and names one the clip does not show.
fn clip_markers(cut: &mut Cut, event: &Event, clip: &Map<String, Json>, raw: &[Json], label: &str) -> Vec<Marker> {
    let rate = cut.rate;
    let shown = migrate::marker_frames(clip, rate.to_f64());
    let mut out = Vec::new();
    for marker in raw.iter().take(MAX_CLIP_MARKERS).filter_map(Json::as_object) {
        let mut name = clean(marker.get("name").filter(|v| truthy(v)).unwrap_or(&Json::String("Marker".into())), 500);
        if name.is_empty() {
            name = "Marker".into();
        }
        let time = any(marker.get("time"), -1.0);
        let shown = shown(time)
            .map(|frame| frame - cut.range_start)
            .filter(|frame| (event.record_in..event.record_out()).contains(frame));
        let Some(frame) = shown else {
            let range = if cut.range_start != 0 || cut.frames != 0 { " in the export range" } else { "" };
            cut.report.note(format!(
                "{label}: clip marker \"{name}\" lies outside the part of its source the clip shows{range} and was not exported."
            ));
            continue;
        };
        out.push(Marker {
            frame,
            name,
            id: clean(marker.get("id").unwrap_or(&Json::Null), 64),
            duration: seconds_frames(number(marker.get("duration"), 0.0, 0.0, f64::INFINITY), rate),
            color: marker_color(marker.get("color")),
            note: clean(marker.get("note").unwrap_or(&Json::Null), 4000),
        });
    }
    out
}

fn trim_to_range(cut: &mut Cut, event: &mut Event) {
    let (first, last) = (cut.range_start, cut.range_start + cut.frames);
    let head = (first - event.record_in).max(0);
    let tail = (event.record_out() - last).max(0);
    if let Some(t) = &event.transition {
        let window = event.record_in - t.before;
        if window < first || head != 0 {
            cut.report.note(format!(
                "{}: its transition starts before the export range (or the timeline) and was replaced by a cut.",
                event.name
            ));
            event.transition = None;
        }
    }
    if head != 0 || tail != 0 {
        let step = Q::ONE.div(cut.rate).mul(event.speed);
        let shift = if event.reverse { tail } else { head };
        event.source_in = event.source_in.add(Q::int(shift).mul(step));
        if let Some(s) = event.sound_in {
            event.sound_in = Some(s.add(Q::int(shift).mul(step)));
        }
        if let Some(s) = cut.source(event)
            && !s.still
        {
            let grid = s.rate.unwrap_or(cut.rate);
            event.source_in = Q::new(event.source_in.mul(grid).round_half_up(), 1).div(grid);
        }
        event.frames -= head + tail;
        event.fade_in = (event.fade_in - head).max(0);
        event.fade_out = (event.fade_out - tail).max(0);
        let frames = event.frames;
        for points in event.keyframes.values_mut() {
            *points = window(points, head, head + frames);
        }
    }
    event.record_in = event.record_in.max(first) - first;
}

fn window(points: &[(i64, f64)], start: i64, end: i64) -> Vec<(i64, f64)> {
    let value = |at: i64| -> f64 {
        if at <= points[0].0 {
            return points[0].1;
        }
        for w in points.windows(2) {
            let ((t0, v0), (t1, v1)) = (w[0], w[1]);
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

fn timecode_policy(cut: &mut Cut, policy: Option<&str>) -> Result<(), InterchangeError> {
    let mut used: Vec<usize> = Vec::new();
    for e in &cut.events {
        if let Some(i) = e.source
            && !cut.sources[i].still
            && !used.contains(&i)
        {
            used.push(i);
        }
    }
    let mut unknown: Vec<String> = used
        .iter()
        .filter(|&&i| cut.sources[i].timecode_state == TimecodeState::Unknown)
        .map(|&i| cut.sources[i].name.clone())
        .collect();
    unknown.sort();
    if !unknown.is_empty() && policy != Some("zero") {
        let mut shown = unknown.iter().take(8).cloned().collect::<Vec<_>>().join(", ");
        if unknown.len() > 8 {
            shown += &format!(" and {} more", unknown.len() - 8);
        }
        return refuse(format!(
            "Start timecode could not be read for {shown}. Relink the original files, or choose to write 00:00:00:00 \
             for unreadable sources (receiving apps may then show them offline)."
        ));
    }
    for &i in &used {
        let s = cut.sources[i].clone();
        for note in &s.notes {
            cut.report.note(format!("Source {}: {note}.", s.name));
        }
        if s.timecode_state == TimecodeState::None {
            cut.report.note(format!(
                "Source {} has no embedded start timecode; written as 00:00:00:00, which is what Resolve and Premiere \
                 assume for such files.",
                s.name
            ));
        }
    }
    let notes: Vec<String> = cut
        .events
        .iter()
        .filter(|e| {
            e.source.is_some_and(|i| cut.sources[i].timecode_state == TimecodeState::Unknown && !cut.sources[i].still)
        })
        .map(|e| {
            format!(
                "{}: source start timecode unknown, written as 00:00:00:00 by choice; the receiving app may import \
                 this clip offline.",
                cut.label(e)
            )
        })
        .collect();
    for n in notes {
        cut.report.note(n);
    }
    Ok(())
}

/// Interchange formats cannot hold two clips at once on one track; such a clip moves to a new track.
fn separate_overlaps(cut: &mut Cut) {
    let mut order: Vec<usize> = (0..cut.events.len()).collect();
    order.sort_by(|&a, &b| {
        let (ea, eb) = (&cut.events[a], &cut.events[b]);
        ea.record_in.cmp(&eb.record_in).then_with(|| ea.id.cmp(&eb.id))
    });
    let mut busy: HashMap<(i64, i64), Vec<(i64, i64)>> = HashMap::new();
    for i in order {
        let side = if cut.events[i].kind == Kind::Audio { -1 } else { 1 };
        let (record_in, record_out) = (cut.events[i].record_in, cut.events[i].record_out());
        let mut track = cut.events[i].track;
        while busy.get(&(side, track)).is_some_and(|spans| spans.iter().any(|&(s, e)| record_in < e && s < record_out))
        {
            track += side;
        }
        if track != cut.events[i].track {
            let label = cut.label(&cut.events[i]);
            cut.report.note(format!(
                "{label} overlapped another clip on its track and was moved to {}{}.",
                if side < 0 { "A" } else { "V" },
                track.abs()
            ));
            cut.events[i].track = track;
        }
        busy.entry((side, track)).or_default().push((record_in, record_out));
    }
}

/// `q_frames` re-exported for the plan (exact seconds to frames).
pub fn frames_of(seconds: Q, rate: Q) -> i64 {
    q_frames(seconds, rate)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_boost_is_named_among_the_effects_left_out() {
        let fx = serde_json::json!({"boost": 24, "comp": {"enabled": true}});
        assert_eq!(effects_named(Some(&fx)), ["compressor", "boost"]);
        let fx = serde_json::json!({"boost": 0});
        assert!(effects_named(Some(&fx)).is_empty());
    }

    #[test]
    fn the_native_sound_effects_are_named_among_the_effects_left_out() {
        let fx = serde_json::json!({
            "hum": {"strength": 20}, "pitch": {"semitones": -2}, "deess": {"amount": 6}, "echo": {"amount": 10},
            "reverb": {"amount": 25}, "limiter": {"ceiling": 0}, "gate": {}
        });
        let all = ["gate", "hum removal", "pitch", "de-esser", "echo", "reverb", "limiter"];
        assert_eq!(effects_named(Some(&fx)), all);
        // Off, or set to do nothing: nothing is lost.
        let fx = serde_json::json!({"echo": {"amount": 0}, "limiter": {"ceiling": -1, "enabled": false}});
        assert!(effects_named(Some(&fx)).is_empty());
    }
}
