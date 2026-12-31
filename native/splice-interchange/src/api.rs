//! Timeline interchange entry points (the reference's `interchange/api.py`).
//!
//! [`export_timeline`] returns the timeline files (FCPXML 1.10, CMX 3600 EDLs, OpenTimelineIO,
//! Final Cut Pro 7 XML), a plain-text report of what each format could not carry, and with
//! `options.package` a turnover zip of both. The report lists every clip-level loss; nothing is
//! dropped without a line in it.
//!
//! [`import_timeline`] reads FCPXML, FCP 7 XML, a CMX 3600 EDL or OTIO into a new project whose
//! `compatibilityWarnings` list everything that was not imported. An import is bounded in time
//! and in the timeline items it may visit ([`crate::budget`]) and can be stopped with [`cancel`]
//! and the `options.jobId` it was started with.
//!
//! Both work on the reference project shape (JSON, float seconds); [`crate::model`] wraps them for
//! `splice-model` projects.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use serde_json::{Map, Value, json};

use crate::budget::Budget;
use crate::cut::{self, Cut, CutOptions, InterchangeError, Result};
use crate::media::{MediaRoots, Prober};
use crate::py::{self, get};
use crate::ratio;
use crate::timecode;
use crate::{edl, fcpxml, otio, xmeml, zip};

/// The formats in the order they are written.
pub const FORMATS: [&str; 5] = ["fcpxml", "edl", "otio", "xmeml", "aaf"];
/// Largest timeline file imported.
pub const MAX_IMPORT_BYTES: usize = 30 * 1024 * 1024;
/// The option that asks for a reference movie request in the package.
pub const REFERENCE_MOVIE_OPTION: &str = "referenceMovie";
/// The option for a package holding only that request.
pub const REQUEST_ONLY_OPTION: &str = "referenceRequestOnly";

fn title(fmt: &str) -> &'static str {
    match fmt {
        "fcpxml" => "FCPXML",
        "edl" => "EDL",
        "otio" => "OTIO",
        "xmeml" => "XML",
        _ => "AAF",
    }
}

fn heading(fmt: &str) -> &'static str {
    match fmt {
        "fcpxml" => "FCPXML 1.10 (DaVinci Resolve, Final Cut Pro)",
        "edl" => "CMX3600 EDL",
        "otio" => "OpenTimelineIO",
        "xmeml" => "Final Cut Pro 7 XML (Premiere Pro, Resolve, Avid)",
        _ => "AAF for sound post (Pro Tools, Fairlight, Nuendo)",
    }
}

fn tested_in(fmt: &str) -> &'static [&'static str] {
    match fmt {
        "xmeml" => &[
            "Adobe Premiere Pro 27 imported Splice's Final Cut 7 XML for three test timelines with zero cut differences.",
            "A reversed linked pair arrives unlinked in Premiere; Premiere's own re-export of that sequence also wrote the reversed pair unlinked.",
            "Premiere shows its own Link Media dialog when mapped paths do not exist.",
        ],
        "fcpxml" => &["DaVinci Resolve 21.1 imported the FCPXML frame-exact, verified on one test timeline."],
        "edl" => &["DaVinci Resolve 21.1 conforms EDLs by timecode only and refuses audio-only EDLs."],
        "otio" => &[
            "DaVinci Resolve 21.1 cancelled an OTIO import in the one attempt made (unverified since the OTIO writer was changed to match OpenTimelineIO 0.18).",
        ],
        _ => &[
            "Verified with pyaaf2 1.7.1 and olefile 0.47 (independent readers, test suite only): mob structure, clip timing to the sample, source timecode, handles, gain and fades. Not yet opened in Pro Tools, Fairlight or Nuendo.",
        ],
    }
}

/// Where media is and how missing metadata is read, for one request.
pub struct Env<'a> {
    /// Splice's media folders.
    pub roots: &'a MediaRoots,
    /// Reads metadata a media item lacks (ffprobe in the command-line tool).
    pub prober: &'a dyn Prober,
    /// The report's "Written" time (UTC, `YYYY-MM-DD HH:MM`); `None` for now.
    pub written: Option<String>,
}

/// A file an export wrote.
#[derive(Debug, Clone, PartialEq)]
pub enum Content {
    /// Text (XML, EDL, JSON).
    Text(String),
    /// Binary (AAF).
    Binary(Vec<u8>),
}

/// What an export returns.
#[derive(Debug, Clone)]
pub struct Exported {
    /// `(file name, content)` in order.
    pub files: Vec<(String, Content)>,
    /// The turnover report.
    pub report: String,
    /// Entries in the report's loss lists.
    pub issues: usize,
    /// `(name, zip bytes)` when a package was asked for.
    pub package: Option<(String, Vec<u8>)>,
    /// The cut list, with every loss.
    pub cut: Cut,
}

impl Exported {
    /// The reference's result: `{files: [{name, content|base64}], report, issues, package?}`.
    pub fn to_json(&self) -> Value {
        let files: Vec<Value> = self
            .files
            .iter()
            .map(|(name, content)| match content {
                Content::Text(text) => json!({"name": name, "content": text}),
                Content::Binary(data) => json!({"name": name, "base64": zip::base64(data)}),
            })
            .collect();
        let mut out = Map::new();
        out.insert("files".into(), Value::Array(files));
        out.insert("report".into(), Value::from(self.report.clone()));
        out.insert("issues".into(), Value::from(self.issues));
        if let Some((name, data)) = &self.package {
            out.insert("package".into(), json!({"name": name, "base64": zip::base64(data)}));
        }
        Value::Object(out)
    }
}

/// `name` as the files of an export are called.
pub fn safe(name: &str) -> String {
    let mut out = String::new();
    let mut dash = false;
    for c in name.chars() {
        if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
            out.push(c);
            dash = false;
        } else if !dash {
            out.push('-');
            dash = true;
        }
    }
    let trimmed: String = py::take(out.trim_matches('-'), 80);
    if trimmed.is_empty() { "timeline".into() } else { trimmed }
}

/// The UTC time now as `YYYY-MM-DD HH:MM`.
pub fn utc_now() -> String {
    let seconds =
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    let days = seconds.div_euclid(86400);
    let rest = seconds.rem_euclid(86400);
    // civil_from_days (Howard Hinnant)
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}", rest / 3600, rest / 60 % 60)
}

fn used_sources(cut: &Cut) -> Vec<usize> {
    let mut seen: Vec<usize> = Vec::new();
    for event in &cut.events {
        if let Some(i) = event.source {
            let s = &cut.sources[i];
            if !s.nested && !s.generator && !seen.contains(&i) {
                seen.push(i);
            }
        }
    }
    seen.sort_by_key(|i| cut.sources[*i].name.to_lowercase());
    seen
}

fn location(kind: &str) -> &str {
    match kind {
        "linked" => "linked original",
        "managed" => {
            "managed copy in Splice's media folder (an uploaded file, not the camera original); the receiving machine needs \
             this file, so copy it with the turnover"
        }
        "bundled" => "file bundled with Splice; the receiving machine needs a copy of it",
        "external" => "path recorded in the project (not linked in Splice)",
        other => other,
    }
}

/// The report's media lines.
pub fn media_lines(cut: &Cut) -> Vec<String> {
    let mut lines = Vec::new();
    for i in used_sources(cut) {
        let source = &cut.sources[i];
        let Some(path) = source.path.as_ref().filter(|p| !p.is_empty()) else {
            lines.push(format!(
                "  - {}: no file referenced (offline in Splice); relink it before turning over",
                source.name
            ));
            continue;
        };
        let place = location(source.location);
        match (&source.original_path, source.path_rule) {
            (Some(original), Some(_)) => {
                lines.push(format!("  - {}: {place} {original}, written as {path}", source.name))
            }
            _ => lines.push(format!("  - {}: {place} {path}", source.name)),
        }
    }
    lines
}

/// The report's path mapping lines.
pub fn path_map_lines(cut: &Cut) -> Vec<String> {
    let used = used_sources(cut);
    let mut lines = Vec::new();
    for (index, (source, target)) in cut.path_rules.iter().enumerate() {
        let count = used.iter().filter(|i| cut.sources[**i].path_rule == Some(index)).count();
        lines.push(format!(
            "  {}. {source} -> {target} ({count} source{})",
            index + 1,
            if count == 1 { "" } else { "s" }
        ));
    }
    let missed: Vec<String> = used
        .iter()
        .map(|i| &cut.sources[*i])
        .filter(|s| s.path.as_ref().is_some_and(|p| !p.is_empty()) && s.path_rule.is_none())
        .map(|s| s.name.clone())
        .collect();
    if !missed.is_empty() {
        let mut line = format!(
            "  Not under any mapping, written unchanged: {}",
            missed.iter().take(20).cloned().collect::<Vec<_>>().join(", ")
        );
        if missed.len() > 20 {
            line.push_str(&format!(" and {} more", missed.len() - 20));
        }
        lines.push(line);
    }
    lines
}

/// The plain-text turnover report.
pub fn report_text(cut: &Cut, formats: &[&str], files: &[(String, Content)], written: &str) -> Result<String> {
    let report = &cut.report;
    let rate = ratio::to_f64(&cut.rate);
    let mut range = format!(
        "Range {} - {} ({} frames",
        timecode::frames_timecode(cut.tc_start, &cut.rate, cut.drop)?,
        cut.timecode(cut.frames)?,
        cut.frames
    );
    if cut.range_start != 0 {
        range.push_str(&format!(", starting {} frames into the Splice timeline", cut.range_start));
    }
    range.push(')');
    let sources: Vec<usize> = {
        let mut seen = Vec::new();
        for e in &cut.events {
            if let Some(i) = e.source
                && !seen.contains(&i)
            {
                seen.push(i);
            }
        }
        seen
    };
    // What comes to light stands above everything else.
    let mut lines: Vec<String> = report.warning().into_iter().flat_map(|w| [w, String::new()]).collect();
    lines.extend([
        format!("Splice timeline turnover report: {}", cut.name),
        format!("Written {written} UTC"),
        format!(
            "Frame rate {} ({} fps), {} x {}, {} frame timecode",
            timecode::rate_text(&cut.rate),
            py::fixed(rate, 3),
            cut.width,
            cut.height,
            if cut.drop { "drop" } else { "non-drop" }
        ),
        range,
        format!("Clips {}, sources {}, markers {}", cut.events.len(), sources.len(), cut.markers.len()),
        String::new(),
        "Files:".into(),
    ]);
    lines.extend(files.iter().map(|(name, _)| format!("  {name}")));
    lines.push(String::new());
    lines.push("Media the timeline files reference:".into());
    let media = media_lines(cut);
    if media.is_empty() {
        lines.push("  (no media)".into());
    } else {
        lines.extend(media);
    }
    if !cut.path_rules.is_empty() {
        lines.push(String::new());
        lines.push(
            "Path mapping (applied to every media path in the files above; where several rules match a path, the longest \
             \"from\" folder wins, whatever the order):"
                .into(),
        );
        lines.extend(path_map_lines(cut));
        lines.push(
            "  The receiving application will ask to locate media if the mapped paths do not exist there (Premiere Pro: \
             its Link Media dialog; Resolve: offline clips to relink)."
                .into(),
        );
    }
    lines.push(String::new());
    lines.push("Not carried by any format (all formats):".into());
    if report.general.is_empty() {
        lines.push("  (nothing)".into());
    } else {
        lines.extend(report.general.iter().map(|e| format!("  - {e}")));
    }
    for fmt in formats {
        lines.push(String::new());
        lines.push(format!("{}:", heading(fmt)));
        let entries = report.format(title(fmt));
        if entries.is_empty() {
            lines.push("  (everything above aside, nothing further)".into());
        } else {
            lines.extend(entries.iter().map(|e| format!("  - {e}")));
        }
        lines.push("  Tested in other applications:".into());
        lines.extend(tested_in(fmt).iter().map(|f| format!("    {f}")));
    }
    Ok(lines.join("\n") + "\n")
}

fn options_of(options: &Value) -> Result<Value> {
    match options {
        Value::Null => Ok(Value::Object(Map::new())),
        Value::Object(_) => Ok(options.clone()),
        _ => Err("Interchange options must be an object".into()),
    }
}

/// `export_timeline(project, options)`.
pub fn export_timeline(project: &Value, options: &Value, env: &Env<'_>) -> Result<Exported> {
    let options = options_of(options)?;
    let request_only = py::truthy(get(&options, REQUEST_ONLY_OPTION));
    if request_only && !(py::truthy(get(&options, "package")) && py::truthy(get(&options, REFERENCE_MOVIE_OPTION))) {
        return Err("A reference movie request alone is only written into a turnover package".into());
    }
    let requested = get(&options, "formats");
    let requested: Vec<Value> = if py::truthy(requested) {
        match requested {
            Value::Array(list) => list.clone(),
            _ => return Err("Choose the timeline formats as a list".into()),
        }
    } else if request_only {
        Vec::new()
    } else {
        vec![Value::from("fcpxml")]
    };
    let formats: Vec<&str> = FORMATS.into_iter().filter(|f| requested.iter().any(|r| r.as_str() == Some(f))).collect();
    if request_only && !formats.is_empty() {
        return Err("A reference movie request alone has no timeline formats".into());
    }
    if formats.is_empty() && !request_only {
        return Err("Choose at least one timeline format".into());
    }
    let mut cut = cut::build_cut(project, &CutOptions { options: &options, roots: env.roots, prober: env.prober })?;
    if cut.events.is_empty() && cut.markers.is_empty() {
        let mut parts = vec!["The timeline has nothing to export.".to_string()];
        parts.extend(cut.report.general.iter().cloned());
        return Err(InterchangeError(parts.join(" ")));
    }
    let base = safe(&cut.name);
    let mut files: Vec<(String, Content)> = Vec::new();
    if formats.contains(&"fcpxml") {
        files.push((format!("{base}.fcpxml"), Content::Text(fcpxml::write(&mut cut)?)));
    }
    if formats.contains(&"edl") {
        match edl::write(&mut cut, py::truthy(get(&options, "audioEdl"))) {
            Ok(lists) => {
                for (suffix, text) in lists {
                    files.push((format!("{base}-{suffix}.edl"), Content::Text(text)));
                }
            }
            // with nothing an EDL can list (every picture hidden, say), the other formats are
            // still written and the report says why there is no EDL; asked alone, it is refused
            Err(e) if formats.len() > 1 && e.message == edl::NOTHING_TO_LIST => {
                cut.report.add(
                    "EDL",
                    "No EDL was written: no clip is left that an EDL can list (every picture is hidden or disabled, and \
                     no sound list was asked for, or it is empty too). The other formats were written.",
                );
            }
            Err(e) => return Err(e),
        }
    }
    if formats.contains(&"otio") {
        files.push((format!("{base}.otio"), Content::Text(otio::write(&mut cut)?)));
    }
    if formats.contains(&"xmeml") {
        files.push((format!("{base}.xml"), Content::Text(xmeml::write(&mut cut)?)));
    }
    if formats.contains(&"aaf") {
        // AAF is its own crate (splice-aaf); refusing beats a turnover silently missing its AAF.
        return Err("AAF is not written by splice-interchange; export it with splice-aaf".into());
    }
    let written = env.written.clone().unwrap_or_else(utc_now);
    let report = report_text(&cut, &formats, &files, &written)?;
    let issues = cut.report.count();
    let mut package = None;
    if py::truthy(get(&options, "package")) {
        let mut entries: Vec<(String, Vec<u8>)> = Vec::new();
        for (name, content) in &files {
            let data = match content {
                Content::Text(t) => t.as_bytes().to_vec(),
                Content::Binary(b) => b.clone(),
            };
            entries.push((format!("{base}/{name}"), data));
        }
        if !request_only {
            entries.push((format!("{base}/{base}-REPORT.txt"), report.as_bytes().to_vec()));
        }
        if py::truthy(get(&options, REFERENCE_MOVIE_OPTION)) {
            let request = json!({
                "render": "reference movie with burnt-in timecode",
                "status": "not rendered by the timeline exporter",
                "range": {"startFrame": cut.range_start, "frames": cut.frames},
                "startTimecode": timecode::frames_timecode(cut.tc_start, &cut.rate, cut.drop)?,
                "rate": timecode::rate_text(&cut.rate),
                "dropFrame": cut.drop,
            });
            entries
                .push((format!("{base}/REFERENCE-MOVIE-REQUEST.json"), (py_json_indent(&request) + "\n").into_bytes()));
        }
        package = Some((format!("{base}-turnover.zip"), zip::stored(&entries)));
    }
    Ok(Exported { files, report, issues, package, cut })
}

/// `json.dumps(value, indent=2)` (ASCII-escaped, Python's separators).
pub fn py_json_indent(value: &Value) -> String {
    fn write(value: &Value, level: usize, out: &mut String) {
        let pad = |n: usize| "  ".repeat(n);
        match value {
            Value::Object(map) if !map.is_empty() => {
                out.push_str("{\n");
                for (i, (k, v)) in map.iter().enumerate() {
                    out.push_str(&pad(level + 1));
                    out.push_str(&ascii_json_string(k));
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
            Value::String(s) => out.push_str(&ascii_json_string(s)),
            Value::Number(n) if n.is_f64() => out.push_str(&py::repr(n.as_f64().unwrap_or(0.0))),
            Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            Value::Null => out.push_str("null"),
            other => out.push_str(&other.to_string()),
        }
    }
    let mut out = String::new();
    write(value, 0, &mut out);
    out
}

/// A JSON string as Python's `json.dumps` writes it (non-ASCII as `\uXXXX`).
pub fn ascii_json_string(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 || (c as u32) > 0x7e => {
                let mut buf = [0u16; 2];
                for unit in c.encode_utf16(&mut buf) {
                    out.push_str(&format!("\\u{unit:04x}"));
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Which reader a file needs: `fcpxml`, `xmeml`, `otio` or `edl`.
pub fn detect(filename: &str, data: &[u8]) -> Result<&'static str> {
    let name = filename.to_lowercase();
    let head = &data[..data.len().min(4096)];
    let head = head.strip_prefix(b"\xef\xbb\xbf").unwrap_or(head);
    let start = head
        .iter()
        .position(|b| !matches!(b, b'\xef' | b'\xbb' | b'\xbf' | b' ' | b'\t' | b'\r' | b'\n'))
        .unwrap_or(head.len());
    let head = &head[start..];
    if name.ends_with(".fcpxml") || name.ends_with(".xml") || head.starts_with(b"<") {
        let xmeml = head.windows(6).enumerate().any(|(i, w)| {
            w == b"<xmeml"
                && head.get(i + 6).is_some_and(|b| matches!(b, b' ' | b'\t' | b'\r' | b'\n' | b'\x0b' | b'\x0c' | b'>'))
        });
        return Ok(if xmeml { "xmeml" } else { "fcpxml" });
    }
    if name.ends_with(".otio") || head.starts_with(b"{") {
        return Ok("otio");
    }
    let upper: Vec<u8> = data[..data.len().min(4096)].to_ascii_uppercase();
    let contains = |needle: &[u8]| upper.windows(needle.len()).any(|w| w == needle);
    if name.ends_with(".edl") || contains(b"FCM:") || contains(b"TITLE:") {
        return Ok("edl");
    }
    Err("Choose an .fcpxml, .xml, .edl or .otio timeline file".into())
}

fn dimension(value: &Value, default: i64) -> Result<i64> {
    if value.is_null() || value.as_str() == Some("") {
        return Ok(default);
    }
    // int(float(value)): the exact integer, however large, for the message
    let number = py::float_of(value)
        .filter(|x| x.is_finite())
        .and_then(|x| timecode::exact_f64(x.trunc()))
        .map(|q| ratio::trunc(&q))
        .ok_or_else(|| {
            InterchangeError(format!(
                "Frame size {} is not a whole number of pixels",
                py::repr_str(&py::take(&py::str_of(value), 20))
            ))
        })?;
    if number < num_bigint::BigInt::from(16) || number > num_bigint::BigInt::from(16384) {
        return Err(format!("Frame size {number} is outside 16-16384 pixels").into());
    }
    Ok(ratio::sat(&number))
}

fn jobs() -> &'static Mutex<HashMap<String, Arc<AtomicBool>>> {
    static JOBS: OnceLock<Mutex<HashMap<String, Arc<AtomicBool>>>> = OnceLock::new();
    JOBS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn valid_job(job: &Value) -> Option<String> {
    let text = job.as_str()?;
    (8..=64).contains(&text.len()).then_some(())?;
    text.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-').then(|| text.to_string())
}

/// Asks the running import `job` to stop; false when no such import is running.
pub fn cancel(job: &str) -> bool {
    let registry = jobs().lock().unwrap_or_else(|e| e.into_inner());
    match registry.get(job) {
        Some(flag) => {
            flag.store(true, Ordering::Relaxed);
            true
        }
        None => false,
    }
}

/// `import_timeline(filename, text, options)`: the reference-shaped project.
pub fn import_timeline(filename: &str, text: &str, options: &Value, env: &Env<'_>) -> Result<Value> {
    import_bytes(filename, text.as_bytes(), options, env)
}

/// The text a file starts with, for [`detect`]: UTF-8 as it is, UTF-16 (with a byte-order mark,
/// or the `<?` of an XML declaration) decoded.
fn detect_head(data: &[u8]) -> std::borrow::Cow<'_, [u8]> {
    let head = &data[..data.len().min(8192)];
    let units = |bytes: &[u8], little: bool| -> Vec<u8> {
        let units: Vec<u16> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| if little { u16::from_le_bytes(*c) } else { u16::from_be_bytes(*c) })
            .collect();
        String::from_utf16_lossy(&units).into_bytes()
    };
    if head.starts_with(&[0xff, 0xfe]) {
        std::borrow::Cow::Owned(units(&head[2..], true))
    } else if head.starts_with(&[0xfe, 0xff]) {
        std::borrow::Cow::Owned(units(&head[2..], false))
    } else if head.starts_with(b"<\0?\0") {
        std::borrow::Cow::Owned(units(head, true))
    } else if head.starts_with(b"\0<\0?") {
        std::borrow::Cow::Owned(units(head, false))
    } else {
        std::borrow::Cow::Borrowed(data)
    }
}

/// [`import_timeline`] of a file's bytes as they are: XML timelines keep their declared
/// encoding and byte-order mark (Latin-1, UTF-16), as the reference's readers take bytes.
pub fn import_bytes(filename: &str, data: &[u8], options: &Value, env: &Env<'_>) -> Result<Value> {
    let options = options_of(options)?;
    if data.len() > MAX_IMPORT_BYTES {
        return Err("The timeline file is larger than 30 MB".into());
    }
    let kind = detect(filename, &detect_head(data))?;
    let mut budget = Budget::default();
    let job = valid_job(get(&options, "jobId"));
    if let Some(job) = &job {
        jobs().lock().unwrap_or_else(|e| e.into_inner()).insert(job.clone(), budget.cancel_handle());
    }
    let result = (|| -> Result<Value> {
        let project = match kind {
            "fcpxml" => fcpxml::read(data, &mut budget, env.roots)?,
            "xmeml" => xmeml::read(data, &mut budget, env.roots)?,
            "otio" => otio::read(data, &mut budget, env.roots)?,
            _ => {
                let fps = get(&options, "fps");
                if fps.is_null() || fps.as_str() == Some("") {
                    return Err("An EDL does not say its frame rate; choose it (options.fps) and import again".into());
                }
                let mut edl_options = options.clone();
                if let Some(map) = edl_options.as_object_mut() {
                    map.insert("width".into(), Value::from(dimension(get(&options, "width"), 1920)?));
                    map.insert("height".into(), Value::from(dimension(get(&options, "height"), 1080)?));
                }
                edl::read(data, &edl_options, &mut budget, env.roots, env.prober)?
            }
        };
        budget.check()?;
        Ok(project)
    })();
    if let Some(job) = &job {
        let mut registry = jobs().lock().unwrap_or_else(|e| e.into_inner());
        if registry.get(job).is_some_and(|flag| Arc::ptr_eq(flag, &budget.cancel_handle())) {
            registry.remove(job);
        }
    }
    let mut project = result?;
    if get(&project, "clips").as_array().is_none_or(|c| c.is_empty()) {
        return Err("The timeline file contains no clips Splice can import".into());
    }
    let label = if kind == "xmeml" { "FCP 7 XML".to_string() } else { kind.to_uppercase() };
    if let Some(warnings) = project.get_mut("compatibilityWarnings").and_then(Value::as_array_mut) {
        warnings.insert(0, Value::from(format!("Imported from {} ({label}).", py::take(filename, 120))));
    }
    Ok(project)
}

/// A whole timeline file converted: imported, then exported in `format`, with the import's
/// warnings and the export's losses.
pub fn convert(
    filename: &str,
    data: &[u8],
    format: &str,
    import_options: &Value,
    export_options: &Value,
    env: &Env<'_>,
) -> Result<(Value, Exported)> {
    let project = import_bytes(filename, data, import_options, env)?;
    let mut options = options_of(export_options)?;
    if let Some(map) = options.as_object_mut() {
        map.insert("formats".into(), json!([format]));
        if !map.contains_key("unknownTimecode") {
            map.insert("unknownTimecode".into(), Value::from("zero"));
        }
    }
    let exported = export_timeline(&project, &options, env)?;
    Ok((project, exported))
}
