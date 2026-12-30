//! Where a source lives, how a timeline file names it, and what its file says about itself
//! (start timecode, rate, reel, audio layout): the reference's `interchange/media.py`.
//!
//! A media item may already carry the metadata (`sourcePath`, `rate`, `timecode`, `dropFrame`,
//! `reel`, `vfr`, `audioStreams`, `audioStreamDetails`). The original file is probed only for
//! fields that are missing, through a [`Prober`] (the command-line tool uses `ffprobe`, as the
//! reference does; the application can answer from `splice-media`), and all probes of one export
//! share a [`ProbeBudget`].

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use num_bigint::BigInt;
use num_traits::{Signed, ToPrimitive, Zero};
use serde_json::Value;

use crate::py::{self, get};
use crate::ratio::{self, Q, q};
use crate::timecode;

/// Seconds one probe may take.
pub const PROBE_TIMEOUT: f64 = 20.0;
/// Files one export may probe.
pub const MAX_PROBES: i64 = 500;
/// Seconds of probing one export may spend.
pub const PROBE_SECONDS: f64 = 60.0;
const STILL_EXTENSIONS: [&str; 6] = [".png", ".bmp", ".jpg", ".jpeg", ".tif", ".tiff"];

// -- paths and URLs ---------------------------------------------------------------------------

fn drive_match(path: &str) -> Option<(char, &str)> {
    let mut chars = path.chars();
    let letter = chars.next()?;
    if !letter.is_ascii_alphabetic() || chars.next()? != ':' {
        return None;
    }
    let sep = chars.next()?;
    if sep != '\\' && sep != '/' {
        return None;
    }
    Some((letter, &path[3..]))
}

fn unc_match(path: &str) -> Option<(&str, &str)> {
    let rest = path.strip_prefix("\\\\")?;
    let end = rest.find(['\\', '/'])?;
    if end == 0 {
        return None;
    }
    Some((&rest[..end], &rest[end + 1..]))
}

/// A POSIX, drive-letter or UNC absolute path.
pub fn is_absolute_path(path: &str) -> bool {
    !path.is_empty() && (path.starts_with('/') || drive_match(path).is_some() || unc_match(path).is_some())
}

/// Python's `urllib.parse.quote(text, safe)`: UTF-8 bytes, unreserved characters and `safe`
/// kept, everything else `%XX`.
pub fn quote(text: &str, safe: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for b in text.bytes() {
        let c = b as char;
        if b.is_ascii_alphanumeric() || "_.-~".contains(c) || (b < 0x80 && safe.contains(c)) {
            out.push(c);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Python's `urllib.parse.unquote`: `%XX` sequences decoded as UTF-8 (invalid sequences
/// replaced).
pub fn unquote(text: &str) -> String {
    if !text.contains('%') {
        return text.to_string();
    }
    let bytes = text.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && bytes[i + 1].is_ascii_hexdigit()
            && bytes[i + 2].is_ascii_hexdigit()
        {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("00");
            out.push(u8::from_str_radix(hex, 16).unwrap_or(0));
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// An absolute Windows, UNC, macOS or Linux path as a percent-encoded `file:` URL.
pub fn file_url(path: &str) -> Result<String, String> {
    if let Some((letter, rest)) = drive_match(path) {
        let parts: Vec<String> = rest.split(['\\', '/']).map(|p| quote(p, "")).collect();
        return Ok(format!("file:///{}:/{}", letter.to_ascii_uppercase(), parts.join("/")));
    }
    if let Some((host, rest)) = unc_match(path) {
        let parts: Vec<String> = rest.split(['\\', '/']).map(|p| quote(p, "")).collect();
        return Ok(format!("file://{}/{}", quote(host, ""), parts.join("/")));
    }
    if path.starts_with('/') {
        return Ok(format!("file://{}", quote(path, "/")));
    }
    Err(format!("{} is not an absolute path", py::repr_str(path)))
}

/// A timeline file's media reference as a local path: `file:` URLs (percent-decoded;
/// `file:///C:/x`, `file://localhost/x`, `file://host/share/x` as UNC) or a bare path.
pub fn path_from_url(value: &str) -> Result<String, String> {
    let text = py::strip(value);
    if text.is_empty() || text.chars().count() > 4096 {
        return Err("Media reference is empty or too long".into());
    }
    let path = if text.get(..5).is_some_and(|head| head.eq_ignore_ascii_case("file:")) {
        let (host, raw_path) = split_file_url(text);
        let mut decoded = unquote(&raw_path);
        if !host.is_empty() && !host.eq_ignore_ascii_case("localhost") {
            decoded = format!("\\\\{}{}", unquote(&host), decoded.replace('/', "\\"));
        } else if is_slash_drive(&decoded) {
            decoded = decoded[1..].replace('/', "\\");
        }
        decoded
    } else if has_scheme(text) {
        return Err(format!("Unsupported media URL scheme in {}", py::repr_str(&py::take(text, 80))));
    } else {
        if text.contains('%') && text.contains('/') { unquote(text) } else { text.to_string() }
    };
    if path.contains('\0') {
        return Err("Media reference contains a NUL byte".into());
    }
    Ok(path)
}

fn is_slash_drive(path: &str) -> bool {
    let b = path.as_bytes();
    b.len() >= 4 && b[0] == b'/' && b[1].is_ascii_alphabetic() && b[2] == b':' && (b[3] == b'/' || b[3] == b'\\')
}

fn has_scheme(text: &str) -> bool {
    // ^[A-Za-z][A-Za-z0-9+.-]+://
    let b = text.as_bytes();
    if b.is_empty() || !b[0].is_ascii_alphabetic() {
        return false;
    }
    let mut i = 1;
    while i < b.len() && (b[i].is_ascii_alphanumeric() || matches!(b[i], b'+' | b'.' | b'-')) {
        i += 1;
    }
    i >= 2 && text[i..].starts_with("://")
}

/// `urlsplit(text)`'s netloc and path for a `file:` URL (query and fragment dropped).
fn split_file_url(text: &str) -> (String, String) {
    let rest = &text[5..];
    let rest = rest.split(['?', '#']).next().unwrap_or("");
    if let Some(after) = rest.strip_prefix("//") {
        match after.find('/') {
            Some(at) => (after[..at].to_string(), after[at..].to_string()),
            None => (after.to_string(), String::new()),
        }
    } else {
        (String::new(), rest.to_string())
    }
}

/// The file name of a POSIX or Windows path.
pub fn base_name(path: &str) -> String {
    if path.contains('\\') || drive_match(path).is_some() {
        // PureWindowsPath(path).name
        let trimmed = path.trim_end_matches(['\\', '/']);
        let last = trimmed.rsplit(['\\', '/']).next().unwrap_or("");
        // a bare drive ("C:") has no name
        if last.len() == 2 && last.ends_with(':') { String::new() } else { last.to_string() }
    } else {
        let trimmed = path.trim_end_matches('/');
        let last = trimmed.rsplit('/').next().unwrap_or("");
        if last == "." || last == ".." {
            if last == ".." { "..".into() } else { String::new() }
        } else {
            last.to_string()
        }
    }
}

/// The lower-case suffix of a file name (`Path(name).suffix`).
pub fn suffix(name: &str) -> String {
    let name = base_name(name);
    match name.rfind('.') {
        Some(at) if at > 0 && at < name.len() - 1 => name[at..].to_lowercase(),
        _ => String::new(),
    }
}

// -- probing ----------------------------------------------------------------------------------

/// What a file says about itself.
#[derive(Debug, Clone, Default)]
pub struct Probe {
    /// Snapped picture rate.
    pub rate: Option<Q>,
    /// The rate as the file reports it.
    pub raw_rate: Option<String>,
    /// Variable frame rate.
    pub vfr: bool,
    /// Start timecode label.
    pub timecode: Option<String>,
    /// Length in seconds.
    pub duration: Option<Q>,
    /// Picture width.
    pub width: Option<i64>,
    /// Picture height.
    pub height: Option<i64>,
    /// Sample (pixel) aspect ratio.
    pub sar: Option<Q>,
    /// Has a picture stream.
    pub has_video: bool,
    /// Has sound.
    pub has_audio: bool,
    /// `{index, channels, layout, codec}` per audio stream.
    pub audio_streams: Vec<AudioStream>,
    /// Sample rate of the first audio stream.
    pub audio_rate: Option<i64>,
    /// Broadcast WAV time reference (samples).
    pub time_reference: Option<i64>,
    /// Reel name.
    pub reel: Option<String>,
}

/// One audio stream of a source.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioStream {
    /// The index the record gives (any JSON value, normally the stream number).
    pub index: Value,
    /// Channel count.
    pub channels: i64,
    /// Channel layout name.
    pub layout: String,
    /// Codec name.
    pub codec: String,
}

fn tag(tags: &Value, names: &[&str]) -> Option<String> {
    let map = tags.as_object()?;
    for (key, value) in map {
        if names.contains(&key.to_lowercase().as_str())
            && let Some(text) = value.as_str()
            && !py::strip(text).is_empty()
        {
            return Some(py::strip(text).to_string());
        }
    }
    None
}

/// `'N:D'`, `'N/D'` or a number as a pixel aspect ratio within 1/10 to 10.
pub fn parse_sar(value: &Value) -> Option<Q> {
    let number = match value {
        Value::Bool(_) => return None,
        Value::Number(n) => {
            let x = n.as_f64()?;
            if !x.is_finite() {
                return None;
            }
            ratio::from_repr(x)?
        }
        Value::String(s) => {
            let t = s.trim();
            let (a, b) = t.split_once([':', '/'])?;
            let (a, b) = (a.trim(), b.trim());
            let ok = |x: &str| !x.is_empty() && x.len() <= 6 && x.bytes().all(|c| c.is_ascii_digit());
            if !ok(a) || !ok(b) {
                return None;
            }
            let (top, bottom): (i64, i64) = (a.parse().ok()?, b.parse().ok()?);
            if top == 0 || bottom == 0 {
                return None;
            }
            ratio::qr(top, bottom)
        }
        _ => return None,
    };
    if number >= ratio::qr(1, 10) && number <= q(10) { Some(number) } else { None }
}

/// Whether a stream says that its pictures are to be turned by a quarter.
fn on_side(stream: &Value) -> bool {
    let said = get(stream, "side_data_list").as_array().into_iter().flatten().find_map(|d| get(d, "rotation").as_f64());
    let quarters = said.unwrap_or(0.0) / 90.0;
    (quarters - quarters.round()).abs() < 1e-3 && quarters.round().rem_euclid(2.0) == 1.0
}

/// The probe from ffprobe's JSON (`-show_streams -show_format`).
pub fn parse_probe(data: &Value) -> Probe {
    let streams: Vec<&Value> =
        get(data, "streams").as_array().map(|a| a.iter().filter(|s| s.is_object()).collect()).unwrap_or_default();
    let fmt = get(data, "format");
    let video = streams.iter().copied().find(|s| {
        get(s, "codec_type").as_str() == Some("video") && !py::truthy(get(get(s, "disposition"), "attached_pic"))
    });
    let audio: Vec<&Value> =
        streams.iter().copied().filter(|s| get(s, "codec_type").as_str() == Some("audio")).collect();
    let mut result = Probe { has_video: video.is_some(), has_audio: !audio.is_empty(), ..Probe::default() };
    if let Some(video) = video {
        let average = timecode::parse_rate(get(video, "avg_frame_rate"));
        let base = timecode::parse_rate(get(video, "r_frame_rate"));
        let raw = if py::truthy(get(video, "avg_frame_rate")) {
            get(video, "avg_frame_rate")
        } else {
            get(video, "r_frame_rate")
        };
        result.raw_rate = if py::truthy(raw) { Some(py::str_of(raw)) } else { None };
        result.rate = timecode::snap_rate(average.clone()).or_else(|| timecode::snap_rate(base.clone()));
        result.vfr = match (&average, &base) {
            (Some(a), Some(b)) => (a - b).abs() > b / q(1000),
            _ => false,
        } || result.rate.is_none();
        result.width = get(video, "width").as_i64();
        result.height = get(video, "height").as_i64();
        result.sar = parse_sar(get(video, "sample_aspect_ratio"));
        // (A phone's film is as large as it stands: so it is shown, here and there.)
        let first = get(data, "frames").as_array().into_iter().flatten().find(|f| get(f, "media_type") == "video");
        if on_side(video) || first.is_some_and(on_side) {
            (result.width, result.height) = (result.height, result.width);
            result.sar = result.sar.map(|s| q(1) / s);
        }
    }
    let mut timecodes = vec![video.and_then(|v| tag(get(v, "tags"), &["timecode"]))];
    for s in &streams {
        if video.is_some_and(|v| std::ptr::eq(*s, v)) {
            continue;
        }
        timecodes.push(tag(get(s, "tags"), &["timecode"]));
    }
    timecodes.push(tag(get(fmt, "tags"), &["timecode"]));
    result.timecode = timecodes.into_iter().flatten().next();
    result.reel = tag(get(fmt, "tags"), &["reel_name", "reel", "com.apple.proapps.reel"])
        .or_else(|| video.and_then(|v| tag(get(v, "tags"), &["reel_name", "reel"])));
    if let Some(reference) = tag(get(fmt, "tags"), &["time_reference"])
        && !reference.is_empty()
        && reference.chars().all(|c| c.is_ascii_digit())
    {
        result.time_reference = reference.parse().ok();
    }
    for (index, stream) in audio.iter().take(64).enumerate() {
        let channels =
            py::float_of(get(stream, "channels")).filter(|x| x.is_finite()).map(|x| x.trunc() as i64).unwrap_or(0);
        result.audio_streams.push(AudioStream {
            index: Value::from(index),
            channels,
            layout: get(stream, "channel_layout").as_str().unwrap_or("").to_string(),
            codec: get(stream, "codec_name").as_str().unwrap_or("").to_string(),
        });
    }
    if let Some(first) = audio.first() {
        let rate = get(first, "sample_rate");
        result.audio_rate = match rate {
            Value::String(s) => timecode::py_int(s).and_then(|v| v.to_i64()).filter(|v| *v != 0),
            Value::Number(n) => n.as_i64().filter(|v| *v != 0),
            _ => None,
        };
    }
    let duration = if py::truthy(get(fmt, "duration")) {
        get(fmt, "duration")
    } else if let Some(v) = video {
        get(v, "duration")
    } else {
        &py::NONE
    };
    let text = if py::truthy(duration) { py::str_of(duration) } else { "0".into() };
    result.duration = ratio::parse_decimal(&text).filter(|d| *d > Q::zero() && *d <= q(86400 * 2));
    result
}

/// Probes one export may still run: at most `count` files and `seconds` in total.
#[derive(Debug, Clone)]
pub struct ProbeBudget {
    /// Probes left.
    pub count: i64,
    deadline: Instant,
    /// Seconds allowed.
    pub seconds: f64,
    /// Sources left unprobed because the budget ran out.
    pub skipped: Vec<String>,
}

impl ProbeBudget {
    /// A budget of `count` probes and `seconds`.
    pub fn new(count: i64, seconds: f64) -> ProbeBudget {
        let span = if seconds.is_finite() && seconds > 0.0 {
            Duration::from_secs_f64(seconds.min(1e9))
        } else {
            Duration::ZERO
        };
        ProbeBudget { count: count.max(0), deadline: Instant::now() + span, seconds, skipped: Vec::new() }
    }

    /// Seconds left.
    pub fn remaining(&self) -> f64 {
        self.deadline.saturating_duration_since(Instant::now()).as_secs_f64()
    }

    /// Seconds the next probe may take, or `None` when spent.
    pub fn take(&mut self) -> Option<f64> {
        let left = self.remaining();
        if self.count <= 0 || left < 0.5 {
            return None;
        }
        self.count -= 1;
        Some(PROBE_TIMEOUT.min(left))
    }
}

/// Reads what a media file says about itself.
pub trait Prober {
    /// Probes one local regular file within `timeout` seconds; `Err` with the reference's
    /// message when it is unreadable.
    fn probe(&self, path: &Path, timeout: f64) -> Result<Probe, String>;
}

/// Probes with the `ffprobe` command, as the reference does (`-protocol_whitelist file`).
#[derive(Debug, Clone)]
pub struct Ffprobe {
    /// The command (default `ffprobe` on `PATH`).
    pub command: PathBuf,
}

impl Default for Ffprobe {
    fn default() -> Ffprobe {
        Ffprobe { command: PathBuf::from("ffprobe") }
    }
}

fn file_name(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// Whether a file is a photo by its name: that says with its picture how it is to be turned (Exif).
fn is_photo(path: &Path) -> bool {
    let ending = path.extension().and_then(|e| e.to_str()).unwrap_or_default().to_ascii_lowercase();
    ["jpg", "jpeg", "png", "webp", "tif", "tiff", "heic", "heif", "avif"].contains(&ending.as_str())
}

impl Prober for Ffprobe {
    fn probe(&self, path: &Path, timeout: f64) -> Result<Probe, String> {
        let name = file_name(path);
        if !path.is_file() {
            return Err(format!("{name} is not a readable file"));
        }
        let mut child = std::process::Command::new(&self.command)
            .args(["-v", "error", "-protocol_whitelist", "file", "-show_streams", "-show_format", "-of", "json"])
            .args(if is_photo(path) { &["-show_frames", "-read_intervals", "%+#1"][..] } else { &[] })
            .arg(format!("file:{}", path.display()))
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| format!("Could not probe {name}: {e}"))?;
        let mut stdout = child.stdout.take();
        let reader = std::thread::spawn(move || {
            let mut out = Vec::new();
            if let Some(s) = stdout.as_mut() {
                let _ = std::io::Read::read_to_end(s, &mut out);
            }
            out
        });
        let deadline = Instant::now() + Duration::from_secs_f64(timeout.clamp(0.0, 1e6));
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if Instant::now() >= deadline => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!("Could not probe {name}: timed out after {} seconds", py::g(timeout)));
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(5)),
                Err(e) => return Err(format!("Could not probe {name}: {e}")),
            }
        };
        let out = reader.join().unwrap_or_default();
        if !status.success() {
            return Err(format!("ffprobe could not read {name}"));
        }
        let data: Value =
            serde_json::from_slice(&out).map_err(|e| format!("ffprobe returned unreadable data for {name}: {e}"))?;
        Ok(parse_probe(&data))
    }
}

/// A prober that reads nothing (every probe fails): for exports that must not touch files.
#[derive(Debug, Clone, Default)]
pub struct NoProbe;

impl Prober for NoProbe {
    fn probe(&self, path: &Path, _timeout: f64) -> Result<Probe, String> {
        Err(format!("{} is not a readable file", file_name(path)))
    }
}

// -- where a media item's file is -----------------------------------------------------------

/// Splice's own media folders, where URLs in a project (`/media/...`, `/assets/...`,
/// `/media/linked/<id>/<name>`) resolve. Without them only the paths a media item carries
/// (`sourcePath`, `path`) are used, as the reference outside a Splice checkout.
#[derive(Debug, Clone, Default)]
pub struct MediaRoots {
    /// The managed media folder (`<data>/media`); its parent holds `linked-media.json`.
    pub media_root: Option<PathBuf>,
    /// The application folder whose `assets/` holds the bundled media.
    pub app_root: Option<PathBuf>,
}

/// Which file a timeline file names for one media item.
#[derive(Debug, Clone)]
pub struct Reference {
    /// Absolute path written into the timeline file.
    pub path: Option<String>,
    /// A readable file on this machine.
    pub local: Option<PathBuf>,
    /// `linked`, `managed`, `bundled`, `external` or `none`.
    pub kind: &'static str,
    /// A note for the report.
    pub note: Option<String>,
}

const LINK_PREFIX: &str = "/media/linked/";

fn url_path(src: &str) -> String {
    // urlparse(src).path, unquoted
    let mut rest = src;
    if has_scheme(src) || src.starts_with("//") {
        if let Some(at) = src.find("//") {
            let after = &src[at + 2..];
            rest = after.find('/').map(|i| &after[i..]).unwrap_or("");
        }
    } else if let Some(colon) = src.find(':') {
        let scheme = &src[..colon];
        if !scheme.is_empty()
            && scheme.chars().all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c))
            && scheme.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
        {
            rest = &src[colon + 1..];
        }
    }
    let rest = rest.split(['?', '#']).next().unwrap_or("");
    unquote(rest)
}

impl MediaRoots {
    fn registry(&self) -> Option<Value> {
        let media = self.media_root.as_ref()?;
        let file = media.parent()?.join("linked-media.json");
        let text = std::fs::read_to_string(file).ok()?;
        let data: Value = serde_json::from_str(&text).ok()?;
        get(&data, "links").is_object().then(|| get(&data, "links").clone())
    }

    fn linked(&self, src: &str) -> Result<(String, Option<PathBuf>), String> {
        let path = url_path(src);
        let rest = path.strip_prefix(LINK_PREFIX).ok_or("not linked")?;
        let (identifier, name) = rest.split_once('/').unwrap_or((rest, ""));
        let valid_id =
            identifier.len() == 32 && identifier.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
        let links = self.registry().ok_or("Media file is unavailable")?;
        let entry = if valid_id { get(&links, identifier) } else { &py::NONE };
        let (Some(entry_path), Some(entry_name)) = (get(entry, "path").as_str(), get(entry, "name").as_str()) else {
            return Err("Media file is unavailable".into());
        };
        if entry_name != name {
            return Err("Media file is unavailable".into());
        }
        let local = std::fs::metadata(entry_path).ok().and_then(|meta| {
            let size_ok = get(entry, "size").as_u64() == Some(meta.len());
            let mtime_ok =
                mtime_ns(&meta).is_some_and(|m| get(entry, "mtimeNs").as_i64().is_some_and(|e| e as i128 == m));
            (meta.is_file() && size_ok && mtime_ok).then(|| PathBuf::from(entry_path))
        });
        Ok((entry_path.to_string(), local))
    }

    fn managed(&self, src: &str) -> Result<PathBuf, String> {
        let mut path = url_path(src);
        if path.starts_with("assets/") {
            path = format!("/{path}");
        }
        let (base, rest) = if let Some(rest) = path.strip_prefix("/media/") {
            (self.media_root.clone().ok_or("no media folder")?, rest.to_string())
        } else if let Some(rest) = path.strip_prefix("/assets/") {
            (self.app_root.clone().ok_or("no application folder")?.join("assets"), rest.to_string())
        } else {
            return Err("Media must be an uploaded file or bundled asset".into());
        };
        let base = resolve(&base).ok_or("").map_err(|_| "Media file is unavailable")?;
        let resolved = resolve(&base.join(rest)).ok_or("").map_err(|_| "Media file is unavailable")?;
        if !resolved.is_file() || !resolved.starts_with(&base) {
            return Err("Media file is unavailable".into());
        }
        Ok(resolved)
    }

    /// A file the server derived (edit proxy, nested preview) rather than a user's media: its
    /// folder in the managed media folder carries the `.splice-derived` marker.
    fn is_proxy(&self, path: &Path) -> bool {
        let Some(media) = self.media_root.as_ref().and_then(|m| resolve(m)) else { return false };
        let Some(directory) = path.parent() else { return false };
        let in_media = directory.parent().and_then(resolve).is_some_and(|p| p == media);
        in_media && !directory.join(".splice-import").exists() && directory.join(".splice-derived").exists()
    }

    /// `media_reference(item)`: the original behind a media item, never Splice's internal URL
    /// and never a proxy.
    pub fn reference(&self, item: &Value) -> Reference {
        let registry = self.media_root.is_some() || self.app_root.is_some();
        let mut proxy_only = false;
        for key in ["originalSrc", "src"] {
            let Some(value) = get(item, key).as_str() else { continue };
            if value.is_empty() || !registry {
                continue;
            }
            if value.starts_with(LINK_PREFIX) {
                match self.linked(value) {
                    Ok((path, local)) => {
                        let note = local.is_none().then(|| {
                            "the linked original is offline on this machine (moved or its drive is disconnected); its \
                             recorded path is written"
                                .to_string()
                        });
                        return Reference { path: Some(path), local, kind: "linked", note };
                    }
                    Err(_) => continue,
                }
            }
            let Ok(resolved) = self.managed(value) else { continue };
            if self.is_proxy(&resolved) {
                proxy_only = true;
                continue;
            }
            let managed = self.media_root.as_ref().and_then(|m| resolve(m)).is_some_and(|m| resolved.starts_with(m));
            return Reference {
                path: Some(resolved.to_string_lossy().into_owned()),
                local: Some(resolved),
                kind: if managed { "managed" } else { "bundled" },
                note: None,
            };
        }
        for key in ["sourcePath", "path"] {
            let Some(value) = get(item, key).as_str() else { continue };
            if !is_absolute_path(value) {
                continue;
            }
            let local = (!value.starts_with("\\\\") && Path::new(value).is_file()).then(|| PathBuf::from(value));
            if local.as_ref().is_some_and(|l| self.is_proxy(l)) {
                proxy_only = true;
                continue;
            }
            return Reference { path: Some(value.to_string()), local, kind: "external", note: None };
        }
        if proxy_only {
            return Reference {
                path: None,
                local: None,
                kind: "none",
                note: Some(
                    "only an edit proxy is on record; proxies are never turned over, so relink the original".into(),
                ),
            };
        }
        Reference { path: None, local: None, kind: "none", note: None }
    }

    /// `_playable(path)`: the Splice URL of a file inside Splice's own media folders, else empty.
    pub fn playable(&self, path: &str) -> String {
        let windows = cfg!(windows);
        let Some(path) = local_path_text(path, windows) else { return String::new() };
        for (prefix, base) in
            [("/assets/", self.app_root.as_ref().map(|r| r.join("assets"))), ("/media/", self.media_root.clone())]
        {
            let Some(base) = base else { continue };
            // Only a path that names the folder is looked at, so a path on a slow mount is never touched.
            if !lexically_inside(&path, &splice_model::paths::plain(&base).to_string_lossy(), windows) {
                continue;
            }
            let Some(resolved) = resolve(Path::new(&path)) else { continue };
            let Some(root) = resolve(&base) else { continue };
            if resolved.is_file()
                && let Ok(relative) = resolved.strip_prefix(&root)
            {
                let posix: Vec<String> =
                    relative.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
                return format!("{prefix}{}", quote(&posix.join("/"), "/"));
            }
        }
        String::new()
    }
}

/// `path` as the text to compare and open, when it can name a file on this machine: absolute, not
/// a network share (`\\server\share`), and a drive path (`C:\x`) only on Windows, where a verbatim
/// path (`\\?\C:\x`) is taken in its ordinary form. `windows` is the system's, a parameter so that
/// either rule can be tested anywhere.
pub fn local_path_text(path: &str, windows: bool) -> Option<String> {
    let shown = if windows { splice_model::paths::plain_text(path) } else { path.to_string() };
    if shown.is_empty() || !is_absolute_path(&shown) || shown.starts_with("\\\\") {
        return None;
    }
    let colon = shown.chars().take(3).any(|c| c == ':');
    (!colon || (windows && drive_match(&shown).is_some())).then_some(shown)
}

/// Whether `path` lies under folder `base`, by name only (nothing is read): separators and `..`
/// resolved, and on Windows, whose drive letters and names ignore letter case, case ignored.
fn lexically_inside(path: &str, base: &str, windows: bool) -> bool {
    let (path, base) = (comparable(path, windows), comparable(base, windows));
    path.starts_with(&format!("{}/", base.trim_end_matches('/')))
}

fn comparable(path: &str, windows: bool) -> String {
    if !windows {
        return normalize(path);
    }
    let text = path.replace('\\', "/");
    match drive_match(&text) {
        Some((letter, rest)) => format!("{}:{}", letter.to_lowercase(), normalize(&format!("/{rest}")).to_lowercase()),
        None => normalize(&text).to_lowercase(),
    }
}

/// `Path.resolve(strict=True)`: the absolute path with links followed, in the plain form Python
/// gives (`D:\x`, `\\server\share\x`), not the verbatim `\\?\` form Windows'
/// `canonicalize` returns.
fn resolve(path: &Path) -> Option<PathBuf> {
    let resolved = path.canonicalize().ok()?;
    Some(splice_model::paths::plain(&resolved))
}

#[cfg(unix)]
fn mtime_ns(meta: &std::fs::Metadata) -> Option<i128> {
    use std::os::unix::fs::MetadataExt;
    Some(meta.mtime() as i128 * 1_000_000_000 + meta.mtime_nsec() as i128)
}

#[cfg(not(unix))]
fn mtime_ns(meta: &std::fs::Metadata) -> Option<i128> {
    let t = meta.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?;
    Some(t.as_nanos() as i128)
}

fn normalize(path: &str) -> String {
    // os.path.normpath for a POSIX path
    let absolute = path.starts_with('/');
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if parts.last().is_some_and(|p| *p != "..") {
                    parts.pop();
                } else if !absolute {
                    parts.push("..");
                }
            }
            p => parts.push(p),
        }
    }
    let body = parts.join("/");
    if absolute {
        format!("/{body}")
    } else if body.is_empty() {
        ".".into()
    } else {
        body
    }
}

// -- one media item ---------------------------------------------------------------------------

/// Everything a writer needs about one source, in exact terms.
#[derive(Debug, Clone, Default)]
pub struct Source {
    /// Media id.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Absolute path written into the timeline file.
    pub path: Option<String>,
    /// Readable file on this machine.
    pub local: Option<PathBuf>,
    /// `video` or `audio`.
    pub kind: String,
    /// A still image.
    pub still: bool,
    /// Picture rate (snapped).
    pub rate: Option<Q>,
    /// Start timecode label as found.
    pub timecode: Option<String>,
    /// Drop-frame start timecode.
    pub drop: bool,
    /// Start timecode in frames at `tc_rate`.
    pub tc_frames: Option<i64>,
    /// The rate the start timecode counts.
    pub tc_rate: Option<Q>,
    /// Media start in seconds (the asset start).
    pub start: Q,
    /// `embedded`, `none` (no tag) or `unknown`.
    pub timecode_state: &'static str,
    /// Length in seconds.
    pub duration: Q,
    /// Picture width.
    pub width: Option<i64>,
    /// Picture height.
    pub height: Option<i64>,
    /// Sample aspect ratio (`None`: square or unknown).
    pub sar: Option<Q>,
    /// Has a picture.
    pub has_video: bool,
    /// Has sound.
    pub has_audio: bool,
    /// Its audio streams.
    pub audio_streams: Vec<AudioStream>,
    /// Sample rate.
    pub audio_rate: Option<i64>,
    /// Reel name.
    pub reel: Option<String>,
    /// Variable frame rate.
    pub vfr: bool,
    /// Notes for the report.
    pub notes: Vec<String>,
    /// A nested sequence.
    pub nested: bool,
    /// A multicam clip.
    pub multicam: bool,
    /// A Premiere-native generator.
    pub generator: bool,
    /// A Splice adjustment clip.
    pub adjustment: bool,
    /// Title of the source's input LUT.
    pub input_lut: Option<String>,
    /// Untagged matrix override.
    pub color_matrix: Option<String>,
    /// Camera RAW decoder capabilities.
    pub raw_capabilities: Option<Value>,
    /// See [`Reference::kind`].
    pub location: &'static str,
    /// Path on this machine before path mapping.
    pub original_path: Option<String>,
    /// Index of the mapping rule that applied.
    pub path_rule: Option<usize>,
}

impl Source {
    /// Sound channels in total.
    pub fn channels(&self) -> i64 {
        if self.audio_streams.is_empty() {
            if self.has_audio { 2 } else { 0 }
        } else {
            self.audio_streams.iter().map(|s| s.channels).sum()
        }
    }
}

fn stream_list(value: &Value) -> Option<Vec<AudioStream>> {
    let list = value.as_array()?;
    let mut streams = Vec::new();
    for (index, stream) in list.iter().take(64).enumerate() {
        if !stream.is_object() {
            continue;
        }
        let channels = match get(stream, "channels") {
            v if !py::truthy(v) => 0,
            v => int_of(v).map(|c| c.clamp(0, 64)).unwrap_or(0),
        };
        let index_value = if py::has(stream, "index") { get(stream, "index").clone() } else { Value::from(index) };
        streams.push(AudioStream {
            index: index_value,
            channels,
            layout: py::clean(get(stream, "layout"), 40),
            codec: py::clean(get(stream, "codec"), 40),
        });
    }
    Some(streams)
}

/// Python's `int(x)` for a JSON value (floats truncate, text parses as an integer).
pub fn int_of(value: &Value) -> Option<i64> {
    match value {
        Value::Bool(b) => Some(*b as i64),
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().filter(|x| x.is_finite()).map(|x| x.trunc() as i64)),
        Value::String(s) => timecode::py_int(s).and_then(|v| v.to_i64()),
        _ => None,
    }
}

fn sample_rate(item: &Value) -> Option<i64> {
    let mut candidates = vec![get(item, "audioSampleRate"), get(item, "sampleRate")];
    if let Some(details) = get(item, "audioStreamDetails").as_array() {
        candidates.extend(details.iter().filter(|d| d.is_object()).map(|d| get(d, "sampleRate")));
    }
    for value in candidates {
        if let Value::Number(n) = value
            && let Some(x) = n.as_f64()
            && (1000.0..=768000.0).contains(&x)
        {
            return Some(x.trunc() as i64);
        }
    }
    None
}

fn dimension_value(value: &Value) -> Option<i64> {
    match value {
        Value::Number(n) => {
            let x = n.as_f64()?;
            if x.is_nan() || !(1.0..=16384.0).contains(&x) { None } else { Some(x.trunc() as i64) }
        }
        _ => None,
    }
}

fn dimension_int(value: Option<i64>) -> Option<i64> {
    value.filter(|v| (1..=16384).contains(v))
}

fn stream_count(value: &Value) -> Option<i64> {
    match value {
        Value::Number(n) => {
            let x = n.as_f64()?;
            if !x.is_finite() {
                return None;
            }
            Some((x.trunc() as i64).clamp(0, 64))
        }
        _ => None,
    }
}

/// `resolve_source(item, sequence_rate, budget)`: one media item described; probing a missing
/// field spends `budget`.
pub fn resolve_source(
    item: &Value,
    sequence_rate: &Q,
    budget: &mut ProbeBudget,
    roots: &MediaRoots,
    prober: &dyn Prober,
) -> Source {
    let raw_name = if py::truthy(get(item, "name")) {
        get(item, "name")
    } else if py::truthy(get(item, "id")) {
        get(item, "id")
    } else {
        &Value::Null
    };
    let mut name = if raw_name.is_null() { "Media".to_string() } else { py::clean(raw_name, 240) };
    if name.is_empty() {
        name = "Media".into();
    }
    let mut source = Source {
        id: py::str_of(get(item, "id")),
        name: name.clone(),
        kind: if get(item, "type").as_str() == Some("audio") { "audio".into() } else { "video".into() },
        has_video: true,
        timecode_state: "unknown",
        location: "none",
        ..Source::default()
    };
    let nested = get(item, "nestedSequence");
    let nested_set = match nested {
        Value::Number(_) => true,
        Value::String(s) => !s.is_empty(),
        _ => false,
    };
    if nested_set || py::truthy(get(item, "nestedProject")) {
        source.nested = true;
        return source;
    }
    if py::truthy(get(item, "multicam")) {
        source.multicam = true;
        return source;
    }
    if !get(item, "nativeGenerator").is_null() || py::truthy(get(item, "nativeUnsupported")) {
        source.generator = true;
        source.adjustment = py::is_true(get(item, "adjustment"));
        return source;
    }
    if let Some(lut) = get(item, "inputLut").as_object() {
        let title = lut.get("title").filter(|t| py::truthy(t)).map(py::str_of).unwrap_or_else(|| "LUT".into());
        source.input_lut = Some(py::take(&py::clean_text(&title, 240), 120));
    }
    if let Some(matrix) = get(item, "colorMatrix").as_str()
        && (matrix == "bt709" || matrix == "bt601")
    {
        source.color_matrix = Some(matrix.to_string());
    }
    if py::is_true(get(item, "raw")) {
        let estimated: Vec<String> = match get(item, "rawEstimated") {
            Value::Array(a) => a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect(),
            Value::String(s) => s.chars().map(|c| c.to_string()).collect(),
            _ => Vec::new(),
        };
        let guessed: Vec<&str> = ["timecode", "fps", "duration", "width", "height"]
            .into_iter()
            .filter(|f| estimated.iter().any(|e| e == f))
            .collect();
        // keep the record's order
        let guessed: Vec<&str> = estimated.iter().map(String::as_str).filter(|e| guessed.contains(e)).collect();
        if !guessed.is_empty() {
            source.notes.push(format!(
                "camera RAW {} could not be read from the file; Splice's placeholder was written",
                guessed.join(", ")
            ));
        }
        let look_names =
            [("iso", "ISO"), ("kelvin", "white balance (Kelvin)"), ("tint", "tint"), ("camera", "camera model")];
        let look: Vec<&str> =
            look_names.iter().filter(|(f, _)| estimated.iter().any(|e| e == f)).map(|(_, n)| *n).collect();
        if !look.is_empty() {
            source.notes.push(format!(
                "camera RAW {} not recorded in the file or a sidecar; Splice's decode used a placeholder (ISO 800, 5600 K, \
                 tint 0), not camera metadata",
                look.join(", ")
            ));
        }
        if get(item, "rawCapabilities").is_object() {
            source.raw_capabilities = Some(get(item, "rawCapabilities").clone());
        }
        let meta = get(item, "rawMetadata");
        if meta.is_object() && py::truthy(get(meta, "isSequence")) {
            source.notes.push("camera RAW frame sequence: the timeline references its first frame".into());
            if py::truthy(get(meta, "missingFrames")) {
                source.notes.push(format!(
                    "camera RAW frame sequence has {} missing frame numbers",
                    py::str_of(get(meta, "missingFrames"))
                ));
            }
        }
    }
    let reference = roots.reference(item);
    source.local = reference.local.clone();
    source.path = reference.path.clone();
    source.location = reference.kind;
    if let Some(note) = reference.note {
        source.notes.push(note);
    }
    let file_suffix = suffix(source.path.as_deref().unwrap_or(&name));
    source.still = py::truthy(get(item, "still")) || STILL_EXTENSIONS.contains(&file_suffix.as_str());
    let mut details = stream_list(get(item, "audioStreamDetails"));
    if details.is_none() {
        details = stream_list(get(item, "audioStreams"));
    }
    let count = stream_count(get(item, "audioStreams"));
    let audio_known = details.is_some() || count == Some(0);
    let rate_known = timecode::snap_value(get(item, "rate")).is_some() || source.kind == "audio" || source.still;
    let timecode_known = py::has(item, "timecode");
    let shape_known = source.kind != "video"
        || source.still
        || parse_sar(get(item, "sampleAspectRatio")).is_some()
        || (dimension_value(get(item, "width")).is_some() && dimension_value(get(item, "height")).is_some());
    let mut probe: Option<Probe> = None;
    let item_sample_rate = sample_rate(item);
    let reference_value = get(item, "timeReference");
    let mut time_reference = match reference_value {
        Value::Number(n) if n.is_i64() || n.is_u64() => n.as_i64().filter(|v| *v >= 0),
        _ => None,
    };
    let valid_reference = time_reference.is_some();
    if !valid_reference {
        time_reference = None;
    }
    let sound_known = source.kind != "audio"
        || (item_sample_rate.is_some()
            && (valid_reference || (py::has(item, "timeReference") && reference_value.is_null())));
    let needs_probe = !(rate_known && audio_known && timecode_known && sound_known && shape_known);
    if needs_probe {
        if let Some(local) = &reference.local {
            match budget.take() {
                None => {
                    budget.skipped.push(name.clone());
                    source.notes.push(format!(
                        "not probed: this export's probe budget ({} s, {MAX_PROBES} files) ran out",
                        py::g(budget.seconds)
                    ));
                }
                Some(timeout) => match prober.probe(local, timeout) {
                    Ok(p) => probe = Some(p),
                    Err(e) => source.notes.push(e),
                },
            }
        } else {
            source.notes.push("the original file is not on this machine, so its metadata could not be read".into());
        }
    }
    // rate
    let rate = timecode::snap_value(get(item, "rate"))
        .or_else(|| probe.as_ref().and_then(|p| p.rate.clone()))
        .or_else(|| timecode::snap_value(get(item, "fps")));
    source.vfr = py::truthy(get(item, "vfr")) || probe.as_ref().is_some_and(|p| p.vfr && p.has_video);
    if source.vfr {
        let raw = probe.as_ref().and_then(|p| p.raw_rate.clone());
        source.notes.push(format!("variable frame rate source{}", raw.map(|r| format!(" ({r})")).unwrap_or_default()));
    }
    source.has_video = source.kind == "video" && !probe.as_ref().is_some_and(|p| !p.has_video);
    source.rate = if source.has_video && !source.still { rate } else { None };
    // audio layout
    if let Some(d) = details.as_ref().filter(|d| !d.is_empty()) {
        source.audio_streams = d.clone();
    } else if let Some(p) = probe.as_ref().filter(|p| !p.audio_streams.is_empty() && !audio_known) {
        source.audio_streams = p.audio_streams.clone();
    } else if let Some(n) = count.filter(|n| *n > 0) {
        let given = stream_count(get(item, "audioChannels")).filter(|c| *c > 0);
        let channels = given.unwrap_or(2);
        source.audio_streams = (0..n)
            .map(|i| AudioStream { index: Value::from(i), channels, layout: String::new(), codec: String::new() })
            .collect();
        if given.is_none() {
            source.notes.push(format!(
                "{n} audio stream{} with no channel layout on record; written as stereo",
                if n > 1 { "s" } else { "" }
            ));
        }
    } else if let Some(list) = get(item, "audioStreamChannels").as_array() {
        source.audio_streams = list
            .iter()
            .take(64)
            .enumerate()
            .map(|(i, c)| AudioStream {
                index: Value::from(i),
                channels: stream_count(c).unwrap_or(0),
                layout: String::new(),
                codec: String::new(),
            })
            .collect();
    } else if let Some(c) = stream_count(get(item, "audioChannels")).filter(|c| *c > 0) {
        source.audio_streams =
            vec![AudioStream { index: Value::from(0), channels: c, layout: String::new(), codec: String::new() }];
    }
    source.has_audio = !source.audio_streams.is_empty() || source.kind == "audio";
    source.audio_rate = probe.as_ref().and_then(|p| p.audio_rate).or(item_sample_rate);
    // size and length
    source.width = dimension_value(get(item, "width")).or_else(|| dimension_int(probe.as_ref().and_then(|p| p.width)));
    source.height =
        dimension_value(get(item, "height")).or_else(|| dimension_int(probe.as_ref().and_then(|p| p.height)));
    source.sar = parse_sar(get(item, "sampleAspectRatio")).or_else(|| probe.as_ref().and_then(|p| p.sar.clone()));
    source.duration = probe.as_ref().and_then(|p| p.duration.clone()).unwrap_or_else(|| {
        let d = get(item, "duration");
        let x = if py::truthy(d) { py::float_of(d).unwrap_or(0.0) } else { 0.0 };
        ratio::from_repr(x).unwrap_or_default()
    });
    let reel = get(item, "reel")
        .as_str()
        .filter(|r| !r.is_empty())
        .map(str::to_string)
        .or_else(|| probe.as_ref().and_then(|p| p.reel.clone()));
    source.reel = reel.map(|r| py::clean_text(&r, 64)).filter(|r| !r.is_empty());
    // start timecode
    let tc_rate = source.rate.clone().unwrap_or_else(|| sequence_rate.clone());
    let mut label = get(item, "timecode").as_str().filter(|t| !t.is_empty()).map(str::to_string);
    let from_item = label.is_some();
    if label.is_none() {
        label = probe.as_ref().and_then(|p| p.timecode.clone());
    }
    if let Some(p) = &probe
        && p.time_reference.is_some()
    {
        time_reference = p.time_reference;
    }
    if let Some(label) = label.filter(|l| !l.is_empty()) {
        let drop = if py::has(item, "dropFrame") && from_item {
            py::truthy(get(item, "dropFrame"))
        } else {
            timecode::is_drop_frame(&label)
        };
        match timecode::timecode_frames(&label, &tc_rate, Some(drop)) {
            Ok(frames) => {
                source.start = q(frames) / &tc_rate;
                source.timecode = Some(label);
                source.drop = drop;
                source.tc_frames = Some(frames);
                source.tc_rate = Some(tc_rate);
                source.timecode_state = "embedded";
            }
            Err(error) => source.notes.push(format!("start timecode {} is unreadable: {error}", py::repr_str(&label))),
        }
    } else if let (Some(reference), Some(rate)) = (time_reference, source.audio_rate.filter(|r| *r != 0))
        && !source.has_video
    {
        source.start = ratio::qr(reference, rate);
        source.tc_rate = Some(sequence_rate.clone());
        source.tc_frames = ratio::trunc(&(&source.start * sequence_rate)).to_i64();
        source.timecode_state = "embedded";
        source.notes.push("start time read from the Broadcast WAV time reference".into());
    } else if probe.is_some() || py::has(item, "timecode") {
        source.timecode_state = "none";
    }
    source
}

// -- path mapping -------------------------------------------------------------------------------

/// Most path mapping rules.
pub const MAX_PATH_RULES: usize = 32;

fn has_control(text: &str) -> bool {
    text.chars().any(|c| {
        let code = c as u32;
        code <= 0x08 || code == 0x0b || code == 0x0c || (0x0e..=0x1f).contains(&code) || code == 0x7f
    })
}

fn windows_style(path: &str) -> bool {
    drive_match(path).is_some() || unc_match(path).is_some()
}

/// Validated `[(from, to)]` from the export option `pathMap`.
pub fn path_rules(value: &Value) -> Result<Vec<(String, String)>, String> {
    match value {
        Value::Null => return Ok(Vec::new()),
        Value::String(s) if s.is_empty() => return Ok(Vec::new()),
        Value::Array(a) if a.is_empty() => return Ok(Vec::new()),
        _ => {}
    }
    let Some(list) = value.as_array().filter(|a| a.len() <= MAX_PATH_RULES) else {
        return Err(format!("Path mapping must be a list of up to {MAX_PATH_RULES} rules"));
    };
    let mut rules = Vec::new();
    for rule in list {
        if !rule.is_object() {
            return Err("Each path mapping rule needs a \"from\" and a \"to\" path".into());
        }
        let mut sides = Vec::new();
        for side in ["from", "to"] {
            match get(rule, side).as_str() {
                Some(text)
                    if !py::strip(text).is_empty()
                        && text.chars().count() <= 1024
                        && !has_control(text)
                        && !text.contains('\0') =>
                {
                    sides.push(py::strip(text).to_string())
                }
                _ => return Err(format!("Path mapping \"{side}\" must be a path of up to 1024 characters")),
            }
        }
        let (source, target) = (sides[0].clone(), sides[1].clone());
        if !is_absolute_path(&source) || !is_absolute_path(&target) {
            return Err(format!(
                "Path mapping {} -> {}: both sides must be absolute paths (/Volumes/..., /mnt/..., X:\\... or \\\\server\\share\\...)",
                py::repr_str(&py::take(&source, 60)),
                py::repr_str(&py::take(&target, 60))
            ));
        }
        rules.push((source, target));
    }
    Ok(rules)
}

fn components(path: &str) -> (&'static str, Vec<String>) {
    if drive_match(path).is_some() {
        let mut parts: Vec<String> = path.split(['\\', '/']).filter(|p| !p.is_empty()).map(str::to_string).collect();
        if let Some(first) = parts.first_mut() {
            *first = first.to_uppercase();
        }
        return ("drive", parts);
    }
    if unc_match(path).is_some() {
        return ("unc", path.split(['\\', '/']).filter(|p| !p.is_empty()).map(str::to_string).collect());
    }
    ("posix", path.split('/').filter(|p| !p.is_empty()).map(str::to_string).collect())
}

fn join(style: &str, parts: &[String]) -> String {
    match style {
        "drive" => {
            format!("{}\\{}", parts.first().cloned().unwrap_or_default(), parts.get(1..).unwrap_or(&[]).join("\\"))
        }
        "unc" => format!("\\\\{}", parts.join("\\")),
        _ => format!("/{}", parts.join("/")),
    }
}

/// `(new path, rule index)` for the rule whose `from` is the longest whole-component prefix of
/// `path`, else `(path, None)`.
pub fn map_path(path: &str, rules: &[(String, String)]) -> (String, Option<usize>) {
    let (style, parts) = components(path);
    let mut best: Option<(usize, usize, &str)> = None;
    for (index, (source, target)) in rules.iter().enumerate() {
        let (source_style, head) = components(source);
        if source_style != style || head.len() > parts.len() {
            continue;
        }
        let same = |a: &String, b: &String| if style != "posix" { py_lower(a) == py_lower(b) } else { a == b };
        if head.iter().zip(parts.iter()).all(|(a, b)| same(a, b)) && best.is_none_or(|b| head.len() > b.0) {
            best = Some((head.len(), index, target));
        }
    }
    let Some((length, index, target)) = best else { return (path.to_string(), None) };
    let (target_style, mut base) = components(target);
    base.extend(parts[length..].iter().cloned());
    (join(target_style, &base), Some(index))
}

fn py_lower(text: &str) -> String {
    text.to_lowercase()
}

fn windows_device(part: &str) -> bool {
    // (?:CON|PRN|AUX|NUL|CONIN\$|CONOUT\$|COM[0-9¹²³]|LPT[0-9¹²³]) *(?:\..*)?  (case-insensitive, full match)
    let upper: String = part.to_uppercase();
    let stems = ["CONIN$", "CONOUT$", "CON", "PRN", "AUX", "NUL"];
    let digit = |c: char| c.is_ascii_digit() || matches!(c, '¹' | '²' | '³');
    let mut rests: Vec<&str> = Vec::new();
    for stem in stems {
        if let Some(rest) = upper.strip_prefix(stem) {
            rests.push(rest);
        }
    }
    for stem in ["COM", "LPT"] {
        if let Some(rest) = upper.strip_prefix(stem) {
            let mut chars = rest.chars();
            if chars.next().is_some_and(digit) {
                rests.push(chars.as_str());
            }
        }
    }
    rests.into_iter().any(|rest| {
        let rest = rest.trim_start_matches(' ');
        rest.is_empty() || rest.starts_with('.')
    })
}

/// Why the mapped form of `path` cannot exist on the target system, or `None`.
pub fn invalid_on_target(path: &str, rule: Option<&(String, String)>) -> Option<String> {
    let rule = rule?;
    if !windows_style(&rule.1) || windows_style(path) {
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
        if windows_device(part) {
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

/// A source's duration floored to whole frames of `grid`.
pub fn floor_frames(duration: &Q, grid: &Q) -> BigInt {
    ratio::floor(&(duration * grid))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A phone's film is as large as it is shown: another program sets it to its size by that.
    #[test]
    fn a_film_that_is_to_be_turned_has_the_size_it_stands_in() {
        let of = |side: Value| {
            let stream = serde_json::json!({"codec_type": "video", "width": 1920, "height": 1080,
                "sample_aspect_ratio": "4:3", "side_data_list": side});
            let p = parse_probe(&serde_json::json!({ "streams": [stream] }));
            (p.width, p.height, p.sar)
        };
        let lies = (Some(1920), Some(1080), Some(ratio::qr(4, 3)));
        let stands = (Some(1080), Some(1920), Some(ratio::qr(3, 4)));
        let turned = |by: f64| of(serde_json::json!([{"side_data_type": "x"}, {"rotation": by}]));
        assert_eq!([turned(-90.0), turned(90.0), turned(270.0)], [stands.clone(), stands.clone(), stands]);
        assert_eq!([turned(0.0), turned(180.0), turned(12.0), of(Value::Null)], [(); 4].map(|_| lies.clone()));
    }

    /// A photo says it with its picture only, and ffprobe with the frame.
    #[test]
    fn a_photo_that_is_to_be_turned_has_the_size_it_stands_in() {
        let of = |by: i64| {
            let stream = serde_json::json!({"codec_type": "video", "width": 4000, "height": 3000});
            let frame = serde_json::json!({"media_type": "video", "side_data_list": [{"rotation": by}]});
            let p = parse_probe(&serde_json::json!({ "streams": [stream], "frames": [frame] }));
            (p.width, p.height)
        };
        assert_eq!((of(-90), of(180)), ((Some(3000), Some(4000)), (Some(4000), Some(3000))));
        assert!(is_photo(Path::new("a/IMG_1.JPG")) && !is_photo(Path::new("a/IMG_1.MOV")));
    }

    /// Which paths may be looked at on a machine of each kind (either is tested here).
    #[test]
    fn local_paths_by_system() {
        // Windows: a drive path is local, in any spelling; a share never is.
        for path in [r"C:\Data\a.mov", "C:/Data/a.mov", r"\\?\C:\Data\a.mov", "d:\\x"] {
            assert!(local_path_text(path, true).is_some(), "{path}");
        }
        assert_eq!(local_path_text(r"\\?\C:\Data\a.mov", true).as_deref(), Some(r"C:\Data\a.mov"));
        for path in
            [r"\\server\share\a.mov", r"\\?\UNC\server\share\a.mov", r"\\?\Volume{1234}\a.mov", r"C:a.mov", "a.mov", ""]
        {
            assert_eq!(local_path_text(path, true), None, "{path}");
        }
        // Elsewhere a drive path names nothing on this machine.
        for path in [r"C:\Data\a.mov", "C:/Data/a.mov", r"\\?\C:\Data\a.mov", r"\\server\share\a.mov"] {
            assert_eq!(local_path_text(path, false), None, "{path}");
        }
        assert_eq!(local_path_text("/Data/a:b.mov", false).as_deref(), Some("/Data/a:b.mov"));
    }

    #[test]
    fn folders_by_name_only() {
        // Windows: separators, `..` and letter case do not matter; a sibling or an escape is not inside.
        let inside = |path: &str, base: &str| lexically_inside(path, base, true);
        assert!(inside(r"C:\Data\Media\a b.mov", r"c:\data\media"));
        assert!(inside("C:/Data/Media/sub/../a.mov", r"C:\Data\Media\"));
        assert!(inside(r"c:\data\media\a.mov", r"C:\"));
        assert!(!inside(r"C:\Data\Media\..\Other\a.mov", r"C:\Data\Media"));
        assert!(!inside(r"C:\Data\MediaX\a.mov", r"C:\Data\Media"));
        assert!(!inside(r"D:\Data\Media\a.mov", r"C:\Data\Media"));
        assert!(!inside(r"C:\Data\Media", r"C:\Data\Media"));
        // POSIX: as before, and letter case matters.
        assert!(lexically_inside("/data/media/a/../b.mov", "/data/media", false));
        assert!(!lexically_inside("/data/Media/b.mov", "/data/media", false));
        assert!(!lexically_inside("/data/media/../x.mov", "/data/media", false));
    }
}
