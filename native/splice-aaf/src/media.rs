//! One media item of a reference-shaped project as a turnover sees it (`interchange/media.py`):
//! where its original lives, its start timecode, rate, length and sound layout. The file is probed
//! only for fields the item does not carry, within one export's probe budget.

use std::path::{Path, PathBuf};
use std::time::Instant;

use serde_json::Value as Json;

use crate::q::Q;
use crate::timecode::{is_drop_frame, snap_rate, timecode_frames};

pub const MAX_PROBES: usize = 500;
pub const PROBE_SECONDS: f64 = 60.0;
const STILL_EXTENSIONS: [&str; 6] = [".png", ".bmp", ".jpg", ".jpeg", ".tif", ".tiff"];

/// Text safe for every format: control characters removed, at most `limit` characters.
pub fn clean(value: &Json, limit: usize) -> String {
    let text = match value {
        Json::Null => String::new(),
        Json::String(s) => s.clone(),
        Json::Bool(b) => {
            if *b {
                "True".into()
            } else {
                "False".into()
            }
        }
        Json::Number(n) => n.to_string(),
        other => other.to_string(),
    };
    clean_str(&text, limit)
}

pub fn clean_str(text: &str, limit: usize) -> String {
    text.chars().filter(|&c| !matches!(c as u32, 0..=8 | 0x0b | 0x0c | 0x0e..=0x1f | 0x7f)).take(limit).collect()
}

fn is_drive(path: &str) -> bool {
    let b = path.as_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/')
}

fn is_unc(path: &str) -> bool {
    path.starts_with("\\\\") && path[2..].find(['\\', '/']).is_some_and(|i| i > 0)
}

pub fn is_absolute_path(path: &str) -> bool {
    !path.is_empty() && (path.starts_with('/') || is_drive(path) || is_unc(path))
}

/// Percent-encodes everything but unreserved characters and those in `safe`.
pub fn quote(text: &str, safe: &str) -> String {
    let mut out = String::new();
    for b in text.as_bytes() {
        let c = *b as char;
        if c.is_ascii_alphanumeric() || "_.-~".contains(c) || (c.is_ascii() && safe.contains(c)) {
            out.push(c);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub fn unquote(text: &str) -> String {
    let b = text.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let Ok(v) = u8::from_str_radix(std::str::from_utf8(&b[i + 1..i + 3]).unwrap_or("zz"), 16)
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// An absolute Windows, UNC, macOS or Linux path as a percent-encoded `file:` URL.
pub fn file_url(path: &str) -> Option<String> {
    if is_drive(path) {
        let rest = &path[3..];
        let parts: Vec<String> = rest.split(['\\', '/']).map(|p| quote(p, "")).collect();
        return Some(format!("file:///{}:/{}", path[..1].to_uppercase(), parts.join("/")));
    }
    if is_unc(path) {
        let body = &path[2..];
        let (host, rest) = body.split_once(['\\', '/']).unwrap_or((body, ""));
        let parts: Vec<String> = rest.split(['\\', '/']).map(|p| quote(p, "")).collect();
        return Some(format!("file://{}/{}", quote(host, ""), parts.join("/")));
    }
    if path.starts_with('/') {
        return Some(format!("file://{}", quote(path, "/")));
    }
    None
}

/// The name of the file a path names (Windows or POSIX separators).
pub fn base_name(path: &str) -> String {
    if path.contains('\\') || is_drive(path) {
        path.rsplit(['\\', '/']).next().unwrap_or("").to_string()
    } else {
        path.rsplit('/').next().unwrap_or("").to_string()
    }
}

fn suffix_lower(name: &str) -> String {
    let base = base_name(name);
    match base.rfind('.') {
        Some(i) if i > 0 => base[i..].to_lowercase(),
        _ => String::new(),
    }
}

pub fn stem(name: &str) -> String {
    let base = base_name(name);
    match base.rfind('.') {
        Some(i) if i > 0 => base[..i].to_string(),
        _ => base,
    }
}

/// What probing a file found.
#[derive(Clone, Debug, Default)]
pub struct Probe {
    pub rate: Option<Q>,
    pub raw_rate: Option<String>,
    pub vfr: bool,
    pub timecode: Option<String>,
    pub duration: Option<Q>,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub has_video: bool,
    pub has_audio: bool,
    pub audio_streams: Vec<(i64, i64)>,
    pub audio_rate: Option<i64>,
    pub time_reference: Option<i64>,
    pub reel: Option<String>,
}

/// Probes left to one export: a count and a deadline.
pub struct ProbeBudget {
    pub count: usize,
    pub deadline: Instant,
    pub seconds: f64,
    pub skipped: Vec<String>,
}

impl ProbeBudget {
    pub fn new(count: usize, seconds: f64) -> ProbeBudget {
        let seconds = seconds.max(0.0);
        ProbeBudget {
            count,
            deadline: Instant::now() + std::time::Duration::from_secs_f64(seconds.min(3600.0)),
            seconds,
            skipped: Vec::new(),
        }
    }

    fn take(&mut self) -> bool {
        let left = self.deadline.saturating_duration_since(Instant::now()).as_secs_f64();
        if self.count == 0 || left < 0.5 {
            return false;
        }
        self.count -= 1;
        true
    }
}

/// Where a source lives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Location {
    Managed,
    External,
    None,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TimecodeState {
    Embedded,
    None,
    Unknown,
}

/// Everything a turnover needs about one source, in exact terms.
#[derive(Clone, Debug)]
pub struct Source {
    pub id: String,
    pub name: String,
    /// The absolute path written into the file (after path mapping).
    pub path: Option<String>,
    /// A readable file on this machine.
    pub local: Option<PathBuf>,
    pub audio_kind: bool,
    pub still: bool,
    pub rate: Option<Q>,
    pub timecode: Option<String>,
    pub drop: bool,
    pub tc_frames: Option<i64>,
    pub tc_rate: Option<Q>,
    pub start: Q,
    pub timecode_state: TimecodeState,
    pub duration: Q,
    pub has_video: bool,
    pub has_audio: bool,
    /// `(stream index, channels)`.
    pub audio_streams: Vec<(i64, i64)>,
    pub audio_rate: Option<i64>,
    pub notes: Vec<String>,
    pub nested: bool,
    pub multicam: bool,
    pub generator: bool,
    pub adjustment: bool,
    pub input_lut: Option<String>,
    pub color_matrix: Option<String>,
    pub location: Location,
    pub original_path: Option<String>,
    pub path_rule: Option<usize>,
}

impl Source {
    fn empty(id: String, name: String, audio_kind: bool) -> Source {
        Source {
            id,
            name,
            path: None,
            local: None,
            audio_kind,
            still: false,
            rate: None,
            timecode: None,
            drop: false,
            tc_frames: None,
            tc_rate: None,
            start: Q::ZERO,
            timecode_state: TimecodeState::Unknown,
            duration: Q::ZERO,
            has_video: true,
            has_audio: false,
            audio_streams: Vec::new(),
            audio_rate: None,
            notes: Vec::new(),
            nested: false,
            multicam: false,
            generator: false,
            adjustment: false,
            input_lut: None,
            color_matrix: None,
            location: Location::None,
            original_path: None,
            path_rule: None,
        }
    }
}

fn stream_list(value: &Json) -> Option<Vec<(i64, i64)>> {
    let list = value.as_array()?;
    let mut out = Vec::new();
    for (index, stream) in list.iter().take(64).enumerate() {
        if let Some(obj) = stream.as_object() {
            let channels = obj.get("channels").and_then(json_int).unwrap_or(0).clamp(0, 64);
            let idx = obj.get("index").and_then(json_int).unwrap_or(index as i64);
            out.push((idx, channels));
        }
    }
    Some(out)
}

/// An integer from a JSON number (floats truncated, as Python's `int()`); booleans are refused.
pub fn json_int(v: &Json) -> Option<i64> {
    match v {
        Json::Number(n) => n.as_i64().or_else(|| n.as_f64().filter(|f| f.is_finite()).map(|f| f.trunc() as i64)),
        Json::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

fn sample_rate(item: &serde_json::Map<String, Json>) -> Option<i64> {
    let mut candidates = vec![item.get("audioSampleRate"), item.get("sampleRate")];
    if let Some(Json::Array(details)) = item.get("audioStreamDetails") {
        candidates.extend(details.iter().map(|d| d.get("sampleRate")));
    }
    for v in candidates.into_iter().flatten() {
        if let Json::Number(n) = v
            && let Some(f) = n.as_f64()
            && (1000.0..=768000.0).contains(&f)
        {
            return Some(f as i64);
        }
    }
    None
}

fn dimension(v: Option<&Json>) -> Option<i64> {
    let f = v?.as_f64()?;
    (1.0..=16384.0).contains(&f).then_some(f as i64)
}

fn stream_count(v: Option<&Json>) -> Option<i64> {
    match v? {
        Json::Number(n) => n.as_f64().map(|f| (f as i64).clamp(0, 64)),
        _ => None,
    }
}

/// Resolves `src` URLs of the Splice server (`/media/<relative>`) under a media root.
#[derive(Clone, Debug, Default)]
pub struct Resolver {
    pub media_root: Option<PathBuf>,
}

impl Resolver {
    fn managed(&self, src: &str) -> Option<PathBuf> {
        let rel = unquote(src.strip_prefix("/media/")?);
        let bytes = rel.as_bytes();
        let drive = bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';
        if rel.starts_with("linked/")
            || rel.starts_with('/')
            || rel.contains('\\')
            || drive
            || rel.split('/').any(|p| p == ".." || p == "." || p.is_empty())
        {
            return None;
        }
        // A link inside the root can still lead out of it: compare the real locations.
        let root = self.media_root.as_ref()?.canonicalize().ok()?;
        let path = root.join(&rel).canonicalize().ok()?;
        (path.is_file() && path.starts_with(&root)).then_some(path)
    }
}

fn reference(item: &serde_json::Map<String, Json>, resolver: &Resolver) -> (Option<String>, Option<PathBuf>, Location) {
    for key in ["originalSrc", "src"] {
        if let Some(Json::String(value)) = item.get(key)
            && let Some(local) = resolver.managed(value)
        {
            let resolved = local.canonicalize().map(|r| splice_model::paths::plain(&r)).unwrap_or(local);
            return (Some(resolved.to_string_lossy().into_owned()), Some(resolved), Location::Managed);
        }
    }
    for key in ["sourcePath", "path"] {
        if let Some(Json::String(value)) = item.get(key)
            && is_absolute_path(value)
        {
            let local = (!value.starts_with("\\\\") && Path::new(value).is_file()).then(|| PathBuf::from(value));
            return (Some(value.clone()), local, Location::External);
        }
    }
    (None, None, Location::None)
}

/// Describes one media item; probing, when a field is missing, spends `budget`.
pub fn resolve_source(
    item: &serde_json::Map<String, Json>,
    sequence_rate: Q,
    budget: &mut ProbeBudget,
    resolver: &Resolver,
) -> Source {
    let raw_name = item.get("name").filter(|v| truthy(v)).or_else(|| item.get("id")).cloned().unwrap_or(Json::Null);
    let mut name = clean(&raw_name, 240);
    if name.is_empty() {
        name = "Media".into();
    }
    let id = item.get("id").map(|v| match v {
        Json::String(s) => s.clone(),
        other => other.to_string(),
    });
    let audio_kind = item.get("type").and_then(Json::as_str) == Some("audio");
    let mut source = Source::empty(id.unwrap_or_default(), name.clone(), audio_kind);
    let nested_seq = match item.get("nestedSequence") {
        Some(Json::Number(_)) => true,
        Some(Json::String(s)) => !s.is_empty(),
        _ => false,
    };
    if nested_seq || item.get("nestedProject").is_some_and(truthy) {
        source.nested = true;
        return source;
    }
    if item.get("multicam").is_some_and(truthy) {
        source.multicam = true;
        return source;
    }
    if item.get("nativeGenerator").is_some_and(|v| !v.is_null()) || item.get("nativeUnsupported").is_some_and(truthy) {
        source.generator = true;
        source.adjustment = item.get("adjustment") == Some(&Json::Bool(true));
        return source;
    }
    if let Some(Json::Object(lut)) = item.get("inputLut") {
        let title = lut.get("title").filter(|v| truthy(v)).cloned().unwrap_or(Json::String("LUT".into()));
        source.input_lut = Some(clean(&title, 120));
    }
    if let Some(Json::String(m)) = item.get("colorMatrix")
        && (m == "bt709" || m == "bt601")
    {
        source.color_matrix = Some(m.clone());
    }
    let (path, local, location) = reference(item, resolver);
    source.path = path;
    source.local = local;
    source.location = location;
    let suffix = suffix_lower(source.path.as_deref().unwrap_or(&name));
    source.still = item.get("still").is_some_and(truthy) || STILL_EXTENSIONS.contains(&suffix.as_str());
    let mut details = item.get("audioStreamDetails").and_then(stream_list);
    if details.is_none() {
        details = item.get("audioStreams").and_then(stream_list);
    }
    let count = stream_count(item.get("audioStreams"));
    let audio_known = details.is_some() || count == Some(0);
    let rate_known = item.get("rate").and_then(snap_rate).is_some() || source.audio_kind || source.still;
    let timecode_known = item.contains_key("timecode");
    let shape_known = !(item.get("type").and_then(Json::as_str) != Some("audio"))
        || source.still
        || item.get("sampleAspectRatio").is_some_and(|v| !v.is_null())
        || (dimension(item.get("width")).is_some() && dimension(item.get("height")).is_some());
    let item_rate = sample_rate(item);
    let mut time_reference = match item.get("timeReference") {
        Some(Json::Number(n)) => n.as_i64().filter(|v| *v >= 0),
        _ => None,
    };
    let sound_known = !source.audio_kind
        || (item_rate.is_some() && (time_reference.is_some() || item.get("timeReference").is_some_and(Json::is_null)));
    let needs_probe = !(rate_known && audio_known && timecode_known && sound_known && shape_known);
    let mut probe: Option<Probe> = None;
    if needs_probe {
        if let Some(local) = source.local.clone() {
            if !budget.take() {
                budget.skipped.push(name.clone());
                source.notes.push(format!(
                    "not probed: this export's probe budget ({} s, {MAX_PROBES} files) ran out",
                    py_g(budget.seconds)
                ));
            } else {
                match crate::probe::probe_file(&local) {
                    Ok(p) => probe = Some(p),
                    Err(e) => source.notes.push(e),
                }
            }
        } else {
            source.notes.push("the original file is not on this machine, so its metadata could not be read".into());
        }
    }
    let rate = item
        .get("rate")
        .and_then(snap_rate)
        .or_else(|| probe.as_ref().and_then(|p| p.rate))
        .or_else(|| item.get("fps").and_then(snap_rate));
    let probe_vfr = probe.as_ref().is_some_and(|p| p.vfr && p.has_video);
    let vfr = item.get("vfr").is_some_and(truthy) || probe_vfr;
    if vfr {
        let raw = probe.as_ref().and_then(|p| p.raw_rate.clone()).map(|r| format!(" ({r})")).unwrap_or_default();
        source.notes.push(format!("variable frame rate source{raw}"));
    }
    source.has_video = !source.audio_kind && !probe.as_ref().is_some_and(|p| !p.has_video);
    source.rate = if source.has_video && !source.still { rate } else { None };
    if let Some(d) = details.filter(|d| !d.is_empty()) {
        source.audio_streams = d;
    } else if probe.as_ref().is_some_and(|p| !p.audio_streams.is_empty()) && !audio_known {
        source.audio_streams = probe.as_ref().map(|p| p.audio_streams.clone()).unwrap_or_default();
    } else if let Some(count) = count.filter(|c| *c > 0) {
        let channels = stream_count(item.get("audioChannels")).filter(|c| *c > 0);
        source.audio_streams = (0..count).map(|i| (i, channels.unwrap_or(2))).collect();
        if channels.is_none() {
            source.notes.push(format!(
                "{count} audio stream{} with no channel layout on record; written as stereo",
                if count > 1 { "s" } else { "" }
            ));
        }
    } else if let Some(Json::Array(list)) = item.get("audioStreamChannels") {
        source.audio_streams =
            list.iter().take(64).enumerate().map(|(i, c)| (i as i64, stream_count(Some(c)).unwrap_or(0))).collect();
    } else if let Some(c) = stream_count(item.get("audioChannels")).filter(|c| *c > 0) {
        source.audio_streams = vec![(0, c)];
    }
    source.has_audio = !source.audio_streams.is_empty() || source.audio_kind;
    source.audio_rate = probe.as_ref().and_then(|p| p.audio_rate).or(item_rate);
    let item_duration = item.get("duration").and_then(Json::as_f64).unwrap_or(0.0);
    source.duration = probe.as_ref().and_then(|p| p.duration).unwrap_or_else(|| Q::from_f64(item_duration));
    // start timecode
    let tc_rate = source.rate.unwrap_or(sequence_rate);
    let mut label = match item.get("timecode") {
        Some(Json::String(s)) if !s.is_empty() => Some(s.clone()),
        _ => None,
    };
    let from_item = label.is_some();
    if label.is_none() {
        label = probe.as_ref().and_then(|p| p.timecode.clone());
    }
    if let Some(r) = probe.as_ref().and_then(|p| p.time_reference) {
        time_reference = Some(r);
    }
    if let Some(label) = label {
        let drop = if item.contains_key("dropFrame") && from_item {
            item.get("dropFrame").is_some_and(truthy)
        } else {
            is_drop_frame(&label)
        };
        match timecode_frames(&label, tc_rate, Some(drop)) {
            Ok(frames) => {
                source.timecode = Some(label);
                source.drop = drop;
                source.tc_frames = Some(frames);
                source.tc_rate = Some(tc_rate);
                source.start = Q::int(frames).div(tc_rate);
                source.timecode_state = TimecodeState::Embedded;
            }
            Err(e) => source.notes.push(format!("start timecode '{label}' is unreadable: {e}")),
        }
    } else if let (Some(reference), Some(rate), false) =
        (time_reference, source.audio_rate.filter(|r| *r > 0), source.has_video)
    {
        source.start = Q::new(reference as i128, rate as i128);
        source.tc_rate = Some(sequence_rate);
        source.tc_frames = Some(source.start.mul(sequence_rate).floor() as i64);
        source.timecode_state = TimecodeState::Embedded;
        source.notes.push("start time read from the Broadcast WAV time reference".into());
    } else if probe.is_some() || item.contains_key("timecode") {
        source.timecode_state = TimecodeState::None;
    }
    source
}

/// Python's truthiness of a JSON value.
pub fn truthy(v: &Json) -> bool {
    match v {
        Json::Null => false,
        Json::Bool(b) => *b,
        Json::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Json::String(s) => !s.is_empty(),
        Json::Array(a) => !a.is_empty(),
        Json::Object(o) => !o.is_empty(),
    }
}

/// Python's `f'{x:g}'`.
pub fn py_g(x: f64) -> String {
    if x == x.trunc() && x.abs() < 1e16 {
        return format!("{}", x as i64);
    }
    let s = format!("{:.6}", x);
    // %g: 6 significant digits, trailing zeros removed
    let magnitude = if x == 0.0 { 0 } else { x.abs().log10().floor() as i32 };
    let decimals = (5 - magnitude).max(0) as usize;
    let s2 = format!("{:.*}", decimals, x);
    let t = if s2.contains('.') { s2.trim_end_matches('0').trim_end_matches('.').to_string() } else { s2 };
    if t.is_empty() { s } else { t }
}

// -- path mapping for cross-machine turnovers --------------------------------------------------------

pub const MAX_PATH_RULES: usize = 32;

/// Validated `[(from, to)]` from the export option `pathMap`.
pub fn path_rules(value: Option<&Json>) -> Result<Vec<(String, String)>, String> {
    let Some(value) = value else { return Ok(Vec::new()) };
    match value {
        Json::Null => return Ok(Vec::new()),
        Json::String(s) if s.is_empty() => return Ok(Vec::new()),
        Json::Array(a) if a.is_empty() => return Ok(Vec::new()),
        _ => {}
    }
    let Some(list) = value.as_array().filter(|l| l.len() <= MAX_PATH_RULES) else {
        return Err(format!("Path mapping must be a list of up to {MAX_PATH_RULES} rules"));
    };
    let mut rules = Vec::new();
    for rule in list {
        let Some(rule) = rule.as_object() else {
            return Err("Each path mapping rule needs a \"from\" and a \"to\" path".into());
        };
        let mut sides = Vec::new();
        for side in ["from", "to"] {
            let ok = match rule.get(side) {
                Some(Json::String(t)) => {
                    !t.trim().is_empty()
                        && t.chars().count() <= 1024
                        && clean_str(t, usize::MAX) == *t
                        && !t.contains('\0')
                }
                _ => false,
            };
            if !ok {
                return Err(format!("Path mapping \"{side}\" must be a path of up to 1024 characters"));
            }
            sides.push(rule[side].as_str().unwrap_or("").trim().to_string());
        }
        let (source, target) = (sides[0].clone(), sides[1].clone());
        if !is_absolute_path(&source) || !is_absolute_path(&target) {
            let a: String = source.chars().take(60).collect();
            let b: String = target.chars().take(60).collect();
            return Err(format!(
                "Path mapping '{a}' -> '{b}': both sides must be absolute paths (/Volumes/..., /mnt/..., X:\\... or \\\\server\\share\\...)"
            ));
        }
        rules.push((source, target));
    }
    Ok(rules)
}

fn components(path: &str) -> (&'static str, Vec<String>) {
    if is_drive(path) {
        let parts: Vec<String> = path.split(['\\', '/']).filter(|p| !p.is_empty()).map(String::from).collect();
        let mut out = vec![parts[0].to_uppercase()];
        out.extend(parts[1..].iter().cloned());
        return ("drive", out);
    }
    if is_unc(path) {
        return ("unc", path.split(['\\', '/']).filter(|p| !p.is_empty()).map(String::from).collect());
    }
    ("posix", path.split('/').filter(|p| !p.is_empty()).map(String::from).collect())
}

fn join(style: &str, parts: &[String]) -> String {
    match style {
        "drive" => format!("{}\\{}", parts[0], parts[1..].join("\\")),
        "unc" => format!("\\\\{}", parts.join("\\")),
        _ => format!("/{}", parts.join("/")),
    }
}

/// `(new path, rule index)` for the rule whose `from` is the longest whole-component prefix.
pub fn map_path(path: &str, rules: &[(String, String)]) -> (String, Option<usize>) {
    let (style, parts) = components(path);
    let mut best: Option<(usize, usize, &str)> = None;
    for (index, (source, target)) in rules.iter().enumerate() {
        let (source_style, head) = components(source);
        if source_style != style || head.len() > parts.len() {
            continue;
        }
        let same =
            |a: &String, b: &String| if style != "posix" { a.to_lowercase() == b.to_lowercase() } else { a == b };
        if head.iter().zip(&parts).all(|(a, b)| same(a, b)) && best.is_none_or(|b| head.len() > b.0) {
            best = Some((head.len(), index, target));
        }
    }
    let Some((length, index, target)) = best else { return (path.to_string(), None) };
    let (target_style, mut base) = components(target);
    base.extend(parts[length..].iter().cloned());
    (join(target_style, &base), Some(index))
}

/// Why the mapped form of `path` cannot exist on the target system, or `None`.
pub fn invalid_on_target(path: &str, rule: Option<&(String, String)>) -> Option<String> {
    let rule = rule?;
    let windows = |p: &str| is_drive(p) || is_unc(p);
    if !windows(&rule.1) || windows(path) {
        return None;
    }
    let (_, parts) = components(path);
    let (_, head) = components(&rule.0);
    let carried = &parts[head.len().min(parts.len())..];
    let mut bad: Vec<char> = carried.iter().flat_map(|p| p.chars()).filter(|c| "\\:?*\"<>|".contains(*c)).collect();
    bad.sort();
    bad.dedup();
    if !bad.is_empty() {
        let shown: Vec<String> = bad.iter().map(|c| c.to_string()).collect();
        return Some(format!("its name contains {}, which Windows does not allow in a path", shown.join(" ")));
    }
    for part in carried {
        let head = part.split('.').next().unwrap_or("").trim_end_matches(' ').to_uppercase();
        let device = ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"].contains(&head.as_str())
            || ((head.starts_with("COM") || head.starts_with("LPT"))
                && head.chars().count() == 4
                && head.chars().nth(3).is_some_and(|c| c.is_ascii_digit() || "¹²³".contains(c)));
        if device {
            return Some(format!(
                "\"{part}\" is a name Windows reserves for a device (CON, PRN, AUX, NUL, CONIN$, CONOUT$, COM0-9, LPT0-9)"
            ));
        }
        if part.ends_with('.') || part.ends_with(' ') {
            return Some(format!(
                "\"{part}\" ends in a {}, which Windows removes from a name",
                if part.ends_with('.') { "dot" } else { "space" }
            ));
        }
    }
    None
}

/// A WAV or BWF file name (`.wav`, `.bwf`, any case).
pub fn suffix_is_wav(name: &str) -> bool {
    matches!(suffix_lower(name).as_str(), ".wav" | ".bwf")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(file_url("/a b/c#.wav").unwrap(), "file:///a%20b/c%23.wav");
        assert_eq!(file_url("c:\\Media\\é.wav").unwrap(), "file:///C:/Media/%C3%A9.wav");
        assert_eq!(file_url("\\\\server\\share\\x y.wav").unwrap(), "file://server/share/x%20y.wav");
        assert!(file_url("relative.wav").is_none());
        assert_eq!(base_name("C:\\x\\y.wav"), "y.wav");
        assert_eq!(unquote("a%20b%2"), "a b%2");
    }

    #[test]
    fn mapping() {
        let rules = path_rules(Some(&serde_json::json!([{"from": "/Volumes/A", "to": "X:\\Media"}]))).unwrap();
        assert_eq!(map_path("/Volumes/A/day1/c.mov", &rules), ("X:\\Media\\day1\\c.mov".into(), Some(0)));
        assert!(invalid_on_target("/Volumes/A/a:b.mov", Some(&rules[0])).is_some());
    }

    #[test]
    fn managed_media_stays_inside_the_root() {
        let base = std::env::temp_dir().join(format!("splice-aaf-managed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let root = base.join("media");
        std::fs::create_dir_all(root.join("linked")).unwrap();
        std::fs::create_dir_all(root.join("ab")).unwrap();
        std::fs::write(base.join("secret.wav"), b"x").unwrap();
        std::fs::write(root.join("ab/a b%c.wav"), b"x").unwrap();
        std::fs::write(root.join("linked/x.wav"), b"x").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&base, root.join("out")).unwrap();
        let resolver = Resolver { media_root: Some(root.clone()) };
        // A file inside the root whose name has encoded characters is found.
        let found = resolver.managed("/media/ab/a%20b%25c.wav").expect("a file inside the root");
        assert!(found.starts_with(root.canonicalize().unwrap()));
        for src in [
            "/media/%2e%2e/secret.wav",
            "/media/ab/%2e%2e/%2e%2e/secret.wav",
            "/media/%2fetc/passwd",
            "/media/%5c%5cserver%5cshare%5cx.wav",
            "/media/ab%5c..%5c..%5csecret.wav",
            "/media/c%3a/x.wav",
            "/media/%6cinked/x.wav",
            "/media/linked/x.wav",
            "/media/ab//a b%c.wav",
            "/media/out/secret.wav",
        ] {
            assert_eq!(resolver.managed(src), None, "{src}");
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn general_format() {
        assert_eq!(py_g(60.0), "60");
        assert_eq!(py_g(2.0), "2");
        assert_eq!(py_g(0.5), "0.5");
        assert_eq!(py_g(1.25), "1.25");
    }
}
