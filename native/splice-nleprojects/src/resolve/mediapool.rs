//! Media-pool rows for a file Resolve has never imported, authored from its measured facts
//! (`resolve/mediapool.py`, itself ported from ai-agent-resolve, where every rule was checked
//! leave-one-out against Resolve 21.1's own rows).
//!
//! [`author`] takes a file's facts (`ffprobe -show_format -show_streams`, its size, its
//! modification time on the wall clock of the machine Resolve reads it on, its creation time) and
//! a template clip of the same kind that Resolve saved, and returns the rows Resolve would have
//! written had it imported the file: identities fresh, derived values from the facts,
//! project-local values from the placement, constant and unexplained values copied from the
//! template. A kind with too little evidence, a file outside the envelope its kind was checked
//! on, or a template without its own facts is `unverified` (written only on the caller's
//! opt-in, and reported); camera RAW, rotated pictures, camera metadata and other unproven kinds
//! are refused with the reason.

#![allow(clippy::type_complexity)]

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use serde_json::Value as Json;

use super::blobs::{self, Entry, Kd, Pb};
use super::codec::{
    self, CodecError, contains_text, edit_kd, edit_message, kd_decode, kd_get, kd_set, kd_value_of, pb_decode,
    pb_encode, pb_get, pb_remove, rewrap, unwrap,
};
use super::rows::{self, Frac, Row, Value, civil_from_days, date_exists, days_from_civil, weekday};

/// The rates Resolve was seen to store.
pub fn standard_rates() -> [Frac; 10] {
    [
        Frac::new(24000, 1001),
        Frac::int(24),
        Frac::int(25),
        Frac::new(30000, 1001),
        Frac::int(30),
        Frac::new(48000, 1001),
        Frac::int(48),
        Frac::int(50),
        Frac::new(60000, 1001),
        Frac::int(60),
    ]
}

fn drop_frame_rate(rate: Frac) -> bool {
    rate == Frac::new(30000, 1001) || rate == Frac::new(60000, 1001)
}

pub const STILL_EXTENSIONS: [&str; 8] = ["png", "jpg", "jpeg", "tif", "tiff", "bmp", "dpx", "exr"];
pub const MAX_SECONDS: i128 = 24 * 3600;
pub const FIRST_YEAR: i64 = 1970;
pub const LAST_YEAR: i64 = 2079;
pub const MAX_STREAMS: usize = 64;
pub const MAX_TEXT: usize = 4096;
pub const MAX_PATH: usize = 1024;
const DAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
const WINDOWS_FORBIDDEN: &str = "<>:\"/\\|?*";

fn latest_seconds() -> i64 {
    days_from_civil(LAST_YEAR, 12, 31) * 86400 + 23 * 3600 + 59 * 60 + 59
}

fn max_us() -> i128 {
    latest_seconds() as i128 * 1_000_000 + 999_999
}

/// pixel format -> (class, bytes per pixel).
fn picture_classes() -> [(&'static str, &'static str, Frac); 5] {
    [
        ("yuv420p", "8-bit 4:2:0", Frac::new(3, 2)),
        ("yuvj420p", "8-bit 4:2:0", Frac::new(3, 2)),
        ("yuv420p10le", "10-bit 4:2:0", Frac::int(3)),
        ("yuv422p10le", "10-bit 4:2:2", Frac::new(8, 3)),
        ("yuva444p12le", "12-bit 4:4:4:4", Frac::int(8)),
    ]
}

fn audio_codec_of(name: &str) -> Option<(&'static str, i64)> {
    Some(match name {
        "pcm_s16le" | "pcm_s16be" => ("Linear PCM", 1),
        "pcm_s24le" | "pcm_s24be" => ("Linear PCM", 2),
        "aac" => ("AAC", 3),
        "mp3" => ("MP3", 3),
        _ => return None,
    })
}

fn pixels(fmt: &str) -> Option<(&'static str, &'static str)> {
    Some(match fmt {
        "yuv420p" | "yuvj420p" => ("8", "4:2:0"),
        "yuv420p10le" => ("10", "4:2:0"),
        "yuv422p10le" => ("10", "4:2:2"),
        "yuva444p12le" => ("12", "4:4:4:4"),
        "rgba" => ("8", "RGBA"),
        "rgb24" => ("8", "RGB"),
        "gray" => ("8", "gray"),
        _ => return None,
    })
}

pub const CLIP_TYPES: [&str; 2] = ["Sm2MpVideoClip", "Sm2MpAudioClip"];
pub const METADATA_TYPE: &str = "BtMetadataLockableBlob";
pub const MEDIA_TABLES: [&str; 7] = [
    "Sm2MpMedia",
    "BtVideoInfo",
    "BtAudioInfo",
    "BtAudioInfo_Sm2MpMedia",
    "Sm2MpFolder_Sm2MpMedia",
    "BtLockableBlob",
    "SmPreset",
];
const JOIN: [&str; 4] = ["DbOwner", "DbAssociate", "DbPropertyName", "DbIndex"];

fn required_columns(table: &str) -> &'static [&'static str] {
    match table {
        "Sm2MpMedia" => &[
            "Sm2MpMedia_id",
            "DbType",
            "Name",
            "MpFolder",
            "Sm2MpFolder_id",
            "Video",
            "UniqueMediaPoolItemId",
            "PTZRPreset",
            "FieldsBlob",
        ],
        "BtVideoInfo" => {
            &["BtVideoInfo_id", "Sm2MpMedia_id", "Clip", "Time", "Geometry", "Proxy", "VideoMetadata", "MediaMetadata"]
        }
        "BtAudioInfo" => &["BtAudioInfo_id", "Sm2MpMedia_id", "Clip", "TracksBA", "MediaMetadata"],
        "BtAudioInfo_Sm2MpMedia" | "Sm2MpFolder_Sm2MpMedia" => &JOIN,
        "BtLockableBlob" => {
            &["BtLockableBlob_id", "DbType", "BtLockableBlobMap_id", "FieldsBlob", "BlobOwner", "DbSavedTime"]
        }
        "SmPreset" => &["SmPreset_id", "Sm2MpMedia_id"],
        _ => &[],
    }
}

pub const CLIP_26_NOTE: &str = "Clip field 26 (the folder without its drive) is not written: Resolve writes it on some \
                                clips only, and what decides that is an open question";

fn clip_wire(number: u64) -> Option<u8> {
    Some(match number {
        1 | 2 | 3 | 5 | 6 | 7 | 26 => 2,
        13 | 14 | 15 | 16 | 18 => 0,
        _ => return None,
    })
}
const CLIP_PROJECT_LOCAL: [u64; 2] = [14, 26];
const TIME_KEYS: [&str; 6] = ["UniqueId", "Timecode", "StartFrame", "NumFrames", "FrameRate", "DbType"];
const GEOMETRY_KEYS: [&str; 6] =
    ["UniqueId", "Resolution", "IsResolutionTransposed", "FrameSize", "ScanType", "DbType"];
const PROXY_KEYS: [&str; 3] = ["UniqueId", "DbType", "DataManagerID"];
const VIDEO_METADATA_KEYS: [&str; 3] = ["UniqueId", "DbType", "ActualReelNumber"];
const TRACK_KEYS: [&str; 10] = [
    "UniqueId",
    "StartTime",
    "SampleRate",
    "NumChannels",
    "IdxTrack",
    "Duration",
    "DbType",
    "CodecName",
    "ChannelLayout",
    "BitDepth",
];
const EXTENTS_KEYS: [&str; 6] = ["Type", "MediaExtents", "CodecName", "ChannelVecBA", "BitDepth", "SampleRate"];
const MEDIA_CLEARED: [&str; 5] = ["CurPlayheadPosition", "PTZRPreset", "PinsBA", "VideoMetadata", "MediaMetadata"];
const UNVERIFIED_HINT: &str =
    "allow unverified media to write it anyway (the report lists why), or import the file in Resolve";

/// A refusal with a code: `bad_facts`, `cannot_derive`, `not_exact`, `vfr_without_timecode`,
/// `unsupported_kind`, `kind_mismatch`, `bad_template`, `no_template`, `bad_placement`,
/// `id_collision`, `unverified` (and the item writer's `bad_media`, `unsupported_item`). An
/// empty code is an unguarded decoding error the next public entry point names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaPoolError {
    /// Code.
    pub code: String,
    /// Message.
    pub message: String,
    /// What to do.
    pub hint: String,
}

impl std::fmt::Display for MediaPoolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

/// Result alias.
pub type MResult<T> = Result<T, MediaPoolError>;

impl From<CodecError> for MediaPoolError {
    fn from(e: CodecError) -> Self {
        MediaPoolError { code: String::new(), message: format!("CodecError: {}", e.0), hint: String::new() }
    }
}

impl From<blobs::BlobError> for MediaPoolError {
    fn from(e: blobs::BlobError) -> Self {
        MediaPoolError { code: String::new(), message: format!("BlobError: {}", e.0), hint: String::new() }
    }
}

/// A refusal.
pub fn refuse(code: &str, message: impl Into<String>, hint: &str) -> MediaPoolError {
    MediaPoolError { code: code.into(), message: message.into(), hint: hint.into() }
}

fn measure_again(code: &str, message: impl Into<String>) -> MediaPoolError {
    refuse(code, message, "measure the file again")
}

fn bad_tpl(why: impl Into<String>) -> MediaPoolError {
    refuse("bad_template", why, "use a template clip from a project Resolve saved, of the same kind")
}

fn unguarded(message: impl Into<String>) -> MediaPoolError {
    MediaPoolError { code: String::new(), message: message.into(), hint: String::new() }
}

/// Name an unguarded error with `code` (`guarded`).
pub fn guarded<T>(code: &str, r: MResult<T>) -> MResult<T> {
    r.map_err(|mut e| {
        if e.code.is_empty() {
            e.code = code.into();
            e.message = e.message.chars().take(600).collect();
        }
        e
    })
}

// --------------------------------------------------------------------------- facts

fn has_control(s: &str) -> bool {
    s.chars().any(|c| (c as u32) < 0x20 || c as u32 == 0x7f)
}

fn digits(s: &str, min: usize, max: usize) -> bool {
    (min..=max).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit())
}

fn rational_text(s: &str) -> bool {
    let Some((a, b)) = s.split_once('/') else { return false };
    let part = |p: &str| digits(p.strip_prefix('-').unwrap_or(p), 1, 12);
    part(a) && part(b)
}

/// `TIMECODE_TAG`: `HH:MM:SS[:;.]FF` (two or three frame digits).
pub fn timecode_tag_ok(s: &str) -> bool {
    let b = s.as_bytes();
    // (ASCII first: the slices below must not cut through a character.)
    s.is_ascii()
        && (b.len() == 11 || b.len() == 12)
        && digits(&s[0..2], 2, 2)
        && b[2] == b':'
        && digits(&s[3..5], 2, 2)
        && b[5] == b':'
        && digits(&s[6..8], 2, 2)
        && matches!(b[8], b':' | b';' | b'.')
        && digits(&s[9..], 2, 3)
}

const TEXT_FIELDS: [&str; 21] = [
    "codec_type",
    "codec_name",
    "codec_tag_string",
    "profile",
    "pix_fmt",
    "color_space",
    "color_transfer",
    "color_primaries",
    "color_range",
    "chroma_location",
    "field_order",
    "sample_aspect_ratio",
    "display_aspect_ratio",
    "sample_fmt",
    "sample_rate",
    "channel_layout",
    "bits_per_raw_sample",
    "r_frame_rate",
    "avg_frame_rate",
    "time_base",
    "nb_frames",
];
const INT_FIELDS: [(&str, i64, i64); 10] = [
    ("width", 1, 65536),
    ("height", 1, 65536),
    ("level", -(1 << 31), (1 << 31) - 1),
    ("has_b_frames", 0, (1 << 31) - 1),
    ("coded_width", 0, 65536),
    ("coded_height", 0, 65536),
    ("initial_padding", 0, (1 << 31) - 1),
    ("channels", 1, 64),
    ("bits_per_sample", 0, 64),
    ("duration_ts", 0, (1 << 62) - 1),
];

/// One ffprobe stream, checked: only the fields the writer reads.
#[derive(Debug, Clone)]
pub struct Stream {
    /// Index.
    pub index: i64,
    text: HashMap<&'static str, String>,
    ints: HashMap<&'static str, i64>,
    /// An attached picture (cover art).
    pub attached_picture: bool,
    /// Tags in order.
    pub tags: Vec<(String, String)>,
    /// Degrees, 0..360.
    pub rotation: i64,
}

impl Stream {
    /// A text field.
    pub fn t(&self, name: &str) -> Option<&str> {
        self.text.get(name).map(String::as_str)
    }

    /// An integer field.
    pub fn i(&self, name: &str) -> Option<i64> {
        self.ints.get(name).copied()
    }

    fn parse(raw: &Json) -> MResult<Stream> {
        let Some(raw) = raw.as_object() else { return Err(measure_again("bad_facts", "a stream is not an object")) };
        let index = raw.get("index").and_then(Json::as_i64).filter(|i| (0..=1023).contains(i));
        let Some(index) = index.filter(|_| raw.get("index").is_some_and(|v| v.is_i64() || v.is_u64())) else {
            return Err(measure_again("bad_facts", "a stream has no index"));
        };
        let mut text = HashMap::new();
        for name in TEXT_FIELDS {
            match raw.get(name) {
                None | Some(Json::Null) => {}
                Some(Json::String(s)) if s.chars().count() <= MAX_TEXT && !has_control(s) => {
                    text.insert(name, s.clone());
                }
                _ => return Err(measure_again("bad_facts", format!("stream {index}: {name} is not plain text"))),
            }
        }
        for name in ["sample_rate", "bits_per_raw_sample", "nb_frames"] {
            if let Some(v) = text.get(name)
                && !digits(v, 1, 9)
            {
                let shown: String = v.chars().take(20).collect();
                return Err(measure_again(
                    "bad_facts",
                    format!("stream {index}: {name} '{shown}' is not decimal digits"),
                ));
            }
        }
        for name in ["r_frame_rate", "avg_frame_rate", "time_base"] {
            if let Some(v) = text.get(name)
                && !rational_text(v)
            {
                let shown: String = v.chars().take(20).collect();
                return Err(measure_again("bad_facts", format!("stream {index}: {name} '{shown}' is not a rational")));
            }
        }
        let mut ints = HashMap::new();
        for (name, low, high) in INT_FIELDS {
            match raw.get(name) {
                None | Some(Json::Null) => {}
                Some(v) if (v.is_i64() || v.is_u64()) && v.as_i64().is_some_and(|x| (low..=high).contains(&x)) => {
                    ints.insert(name, v.as_i64().expect("checked"));
                }
                _ => {
                    return Err(measure_again(
                        "bad_facts",
                        format!("stream {index}: {name} is not a whole number in range"),
                    ));
                }
            }
        }
        let empty = serde_json::Map::new();
        let disposition = match raw.get("disposition") {
            None | Some(Json::Null) => &empty,
            Some(Json::Object(o)) => o,
            _ => {
                return Err(measure_again("bad_facts", format!("stream {index}: disposition or tags are not objects")));
            }
        };
        let tags = match raw.get("tags") {
            None | Some(Json::Null) => &empty,
            Some(Json::Object(o)) if o.len() <= 256 => o,
            _ => {
                return Err(measure_again("bad_facts", format!("stream {index}: disposition or tags are not objects")));
            }
        };
        let attached_picture = disposition.get("attached_pic").and_then(Json::as_i64) == Some(1)
            && disposition.get("attached_pic").is_some_and(|v| v.is_i64() || v.is_u64());
        let tags = checked_tags(tags)?;
        let side = match raw.get("side_data_list") {
            None | Some(Json::Null) => Vec::new(),
            Some(Json::Array(a)) if a.len() <= 32 => a.clone(),
            _ => return Err(measure_again("bad_facts", format!("stream {index}: side data is not a short list"))),
        };
        let mut rotation: i64 = 0;
        for entry in &side {
            let Some(value) = entry.as_object().and_then(|o| o.get("rotation")) else { continue };
            if value.is_null() {
                continue;
            }
            let Some(x) = value.as_f64().filter(|x| value.is_number() && x.is_finite() && x.abs() <= 360.0) else {
                return Err(measure_again(
                    "bad_facts",
                    format!("stream {index}: a rotation is not a number of degrees"),
                ));
            };
            rotation = x.round_ties_even() as i64;
        }
        if rotation == 0
            && let Some((_, v)) = tags.iter().find(|(k, _)| k.to_lowercase() == "rotate")
        {
            rotation = v.parse::<i64>().unwrap_or(0);
        }
        Ok(Stream { index, text, ints, attached_picture, tags, rotation: rotation.rem_euclid(360) })
    }
}

fn checked_tags(tags: &serde_json::Map<String, Json>) -> MResult<Vec<(String, String)>> {
    let mut out = Vec::new();
    for (key, value) in tags {
        let Some(value) = value.as_str().filter(|v| key.chars().count() <= 256 && v.chars().count() <= MAX_TEXT) else {
            return Err(measure_again("bad_facts", "a tag is not text"));
        };
        let lower = key.to_lowercase();
        let shown: String = value.chars().take(40).collect();
        if lower == "timecode" && !timecode_tag_ok(value) {
            return Err(measure_again(
                "bad_facts",
                format!("the {key} tag '{shown}' is not HH:MM:SS:FF in ASCII digits"),
            ));
        }
        if lower == "rotate" {
            let d = value.strip_prefix('-').unwrap_or(value);
            if !digits(d, 1, 4) {
                return Err(measure_again("bad_facts", format!("the rotate tag '{shown}' is not whole degrees")));
            }
        }
        out.push((key.clone(), value.to_string()));
    }
    Ok(out)
}

/// The path Resolve will see, as the facts state it: `windows` or `posix`.
pub fn check_path(path: &str) -> MResult<&'static str> {
    if path.is_empty() || path.chars().count() > MAX_PATH || has_control(path) {
        return Err(measure_again("bad_facts", "the media path is not plain text of at most 1,024 characters"));
    }
    let b = path.as_bytes();
    let drive = b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\';
    if drive || path.starts_with("\\\\") {
        let body = if drive { &path[3..] } else { &path[2..] };
        let parts: Vec<&str> = body.split('\\').collect();
        if path.starts_with("\\\\") && parts.len() < 3 {
            return Err(measure_again("bad_facts", format!("the share path '{path}' names no folder on the share")));
        }
        for part in &parts {
            if part.is_empty()
                || *part == "."
                || *part == ".."
                || part.ends_with([' ', '.'])
                || part.chars().any(|c| WINDOWS_FORBIDDEN.contains(c))
            {
                return Err(measure_again(
                    "bad_facts",
                    format!("the Windows path '{path}' has a part Windows refuses"),
                ));
            }
        }
        if parts.len() < 2 {
            return Err(measure_again(
                "bad_facts",
                format!("the file '{path}' sits at the root of its drive, a form Resolve was not seen to store"),
            ));
        }
        return Ok("windows");
    }
    if path.starts_with('/') && !path.contains('\\') {
        let parts: Vec<&str> = path[1..].split('/').collect();
        if parts.iter().any(|p| p.is_empty() || *p == "." || *p == "..") || parts.len() < 2 {
            return Err(measure_again(
                "bad_facts",
                format!("the path '{path}' has an empty, . or .. part, or sits at the root"),
            ));
        }
        return Ok("posix");
    }
    Err(measure_again(
        "bad_facts",
        format!("the media path '{path}' is neither an absolute Windows path nor an absolute Mac or Linux path"),
    ))
}

/// A wall-clock time: year, month, day, hour, minute, second.
pub type Civil = (i64, i64, i64, i64, i64, i64);

/// Checked facts of one file.
#[derive(Debug, Clone)]
pub struct Facts {
    /// The path as Resolve sees it.
    pub path: String,
    /// `windows` or `posix`.
    pub style: &'static str,
    /// Folder part.
    pub folder: String,
    /// File name.
    pub name: String,
    /// Lower-case extension.
    pub extension: String,
    /// Bytes.
    pub size: i64,
    /// Modification time on the wall clock.
    pub mtime_local: Civil,
    /// Creation time (ns since 1970, UTC).
    pub ctime_utc_ns: Option<i128>,
    /// Streams.
    pub streams: Vec<Stream>,
    /// Container tags.
    pub format_tags: Vec<(String, String)>,
}

impl Facts {
    /// Check raw facts.
    pub fn parse(raw: &Json) -> MResult<Facts> {
        let Some(raw) = raw.as_object() else { return Err(measure_again("bad_facts", "the facts are not an object")) };
        let path = raw.get("path").and_then(Json::as_str).unwrap_or("").to_string();
        let style = check_path(&path)?;
        let sep = if style == "windows" { '\\' } else { '/' };
        let (folder, name) = match path.rfind(sep) {
            Some(i) => (path[..i].to_string(), path[i + 1..].to_string()),
            None => (String::new(), path.clone()),
        };
        let extension = match name.rfind('.') {
            Some(i) if i > 0 => name[i + 1..].to_lowercase(),
            _ => String::new(),
        };
        let size = raw.get("size").filter(|v| v.is_i64() || v.is_u64()).and_then(Json::as_i64);
        let Some(size) = size.filter(|s| (0..1i64 << 50).contains(s)) else {
            return Err(measure_again("bad_facts", "the size is not a whole number of bytes"));
        };
        let mtime_local = local_time(raw.get("mtime_local").and_then(Json::as_str))?;
        let ctime_utc_ns = match raw.get("ctime_utc") {
            None | Some(Json::Null) => None,
            Some(v) => Some(utc_ns(v.as_str(), "ctime_utc")?),
        };
        let Some(probe) = raw.get("ffprobe").and_then(Json::as_object) else {
            return Err(measure_again("bad_facts", "the facts have no ffprobe output"));
        };
        let empty_list = Vec::new();
        let empty = serde_json::Map::new();
        let streams = match probe.get("streams") {
            None | Some(Json::Null) => &empty_list,
            Some(Json::Array(a)) if a.len() <= MAX_STREAMS => a,
            _ => return Err(measure_again("bad_facts", "the ffprobe output is not streams and a format")),
        };
        let fmt = match probe.get("format") {
            None | Some(Json::Null) => &empty,
            Some(Json::Object(o)) => o,
            _ => return Err(measure_again("bad_facts", "the ffprobe output is not streams and a format")),
        };
        let streams = streams.iter().map(Stream::parse).collect::<MResult<Vec<_>>>()?;
        let format_tags = match fmt.get("tags") {
            None | Some(Json::Null) => Vec::new(),
            Some(Json::Object(o)) => checked_tags(o)?,
            _ => return Err(measure_again("bad_facts", "a tag is not text")),
        };
        Ok(Facts { path, style, folder, name, extension, size, mtime_local, ctime_utc_ns, streams, format_tags })
    }
}

fn two(s: &str) -> Option<i64> {
    if s.len() == 2 && s.bytes().all(|b| b.is_ascii_digit()) { s.parse().ok() } else { None }
}

/// `"Fri Mar 13 04:05:06 2026"` (the day padded with a space or not).
fn local_time(text: Option<&str>) -> MResult<Civil> {
    let err = || measure_again("bad_facts", "the modification time is not in the form \"Fri Mar 13 04:05:06 2026\"");
    let text = text.ok_or_else(err)?;
    if !text.is_ascii() || text.len() < 20 {
        return Err(err());
    }
    let (dow, rest) = (&text[..3], &text[3..]);
    let day_index = DAYS.iter().position(|d| *d == dow).ok_or_else(err)?;
    let rest = rest.strip_prefix(' ').ok_or_else(err)?;
    let month = MONTHS.iter().position(|m| rest.starts_with(m)).ok_or_else(err)?;
    let rest = rest[3..].strip_prefix(' ').ok_or_else(err)?;
    let rest = rest.trim_start_matches(' ');
    let (day, rest) = rest.split_once(' ').ok_or_else(err)?;
    if !digits(day, 1, 2) {
        return Err(err());
    }
    let (clock, year) = rest.split_once(' ').ok_or_else(err)?;
    if !digits(year, 4, 4) || clock.len() != 8 || &clock[2..3] != ":" || &clock[5..6] != ":" {
        return Err(err());
    }
    let (h, mi, s) =
        (two(&clock[0..2]).ok_or_else(err)?, two(&clock[3..5]).ok_or_else(err)?, two(&clock[6..8]).ok_or_else(err)?);
    let (y, m, d): (i64, i64, i64) =
        (year.parse().map_err(|_| err())?, month as i64 + 1, day.parse().map_err(|_| err())?);
    if !date_exists(y, m, d) || h > 23 || mi > 59 || s > 59 {
        return Err(measure_again("bad_facts", "the modification time names a date that does not exist"));
    }
    if weekday(days_from_civil(y, m, d)) != day_index {
        return Err(measure_again("bad_facts", "the modification time names the wrong weekday for its date"));
    }
    Ok((y, m, d, h, mi, s))
}

/// `YYYY-MM-DDTHH:MM:SS[.fffffffff]Z` -> ns since 1970.
fn parse_iso(text: &str) -> Option<Result<i128, ()>> {
    let b = text.as_bytes();
    if b.len() < 20 || !text.is_ascii() || !text.ends_with('Z') {
        return None;
    }
    let body = &text[..text.len() - 1];
    let (whole, frac) = match body.split_once('.') {
        Some((w, f)) => (w, Some(f)),
        None => (body, None),
    };
    if whole.len() != 19 {
        return None;
    }
    let wb = whole.as_bytes();
    if wb[4] != b'-' || wb[7] != b'-' || wb[10] != b'T' || wb[13] != b':' || wb[16] != b':' {
        return None;
    }
    if !digits(&whole[0..4], 4, 4) {
        return None;
    }
    let y: i64 = whole[0..4].parse().ok()?;
    let m = two(&whole[5..7])?;
    let d = two(&whole[8..10])?;
    let h = two(&whole[11..13])?;
    let mi = two(&whole[14..16])?;
    let s = two(&whole[17..19])?;
    if let Some(f) = frac
        && !digits(f, 1, 9)
    {
        return None;
    }
    if !date_exists(y, m, d) || h > 23 || mi > 59 || s > 59 {
        return Some(Err(()));
    }
    let fraction: i128 = format!("{:0<9}", frac.unwrap_or("0"))[..9].parse().unwrap_or(0);
    let seconds = days_from_civil(y, m, d) as i128 * 86400 + (h * 3600 + mi * 60 + s) as i128;
    Some(Ok(seconds * 1_000_000_000 + fraction))
}

fn utc_ns(text: Option<&str>, what: &str) -> MResult<i128> {
    match text.and_then(parse_iso) {
        None => Err(measure_again("bad_facts", format!("{what} is not a UTC time"))),
        Some(Err(())) => Err(measure_again("bad_facts", format!("{what} names a date that does not exist"))),
        Some(Ok(v)) => Ok(v),
    }
}

// --------------------------------------------------------------------------- formulas

/// `Fri Mar 13 04:05:06 2026` with the day padded to two places.
pub fn qt_local_time(v: Civil) -> MResult<String> {
    if !(FIRST_YEAR..=LAST_YEAR).contains(&v.0) {
        return Err(measure_again(
            "bad_facts",
            format!("the modification time lies in {}, not from {FIRST_YEAR} to {LAST_YEAR}", v.0),
        ));
    }
    let wd = weekday(days_from_civil(v.0, v.1, v.2));
    Ok(format!("{} {} {:2} {:02}:{:02}:{:02} {:04}", DAYS[wd], MONTHS[(v.1 - 1) as usize], v.2, v.3, v.4, v.5, v.0))
}

/// The picture stream (not cover art).
pub fn video_stream(facts: &Facts) -> Option<&Stream> {
    facts.streams.iter().find(|s| s.t("codec_type") == Some("video") && !s.attached_picture)
}

/// The sound streams.
pub fn audio_streams(facts: &Facts) -> Vec<&Stream> {
    facts.streams.iter().filter(|s| s.t("codec_type") == Some("audio")).collect()
}

fn rational(text: Option<&str>, what: &str) -> MResult<Frac> {
    let Some(text) = text else { return Err(measure_again("cannot_derive", format!("{what} is missing"))) };
    let (num, den) = text.split_once('/').unwrap_or((text, ""));
    let (num, den): (i128, i128) = (num.parse().unwrap_or(0), den.parse().unwrap_or(0));
    if den <= 0 || num <= 0 {
        return Err(measure_again("cannot_derive", format!("{what} is '{text}', not a positive rate")));
    }
    Ok(Frac::new(num, den))
}

/// The frame rate Resolve stores for the file.
pub fn video_rate(facts: &Facts) -> MResult<Frac> {
    let Some(video) = video_stream(facts) else {
        return Err(measure_again("cannot_derive", "the file has no video stream to take a frame rate from"));
    };
    let rate = if let Some(tmcd) = facts.streams.iter().find(|s| s.t("codec_tag_string") == Some("tmcd")) {
        rational(tmcd.t("avg_frame_rate"), "the timecode track's avg_frame_rate")?
    } else {
        let base = rational(video.t("r_frame_rate"), "the video stream's r_frame_rate")?;
        let avg = rational(video.t("avg_frame_rate"), "the video stream's avg_frame_rate")?;
        if base != avg {
            return Err(refuse(
                "vfr_without_timecode",
                format!(
                    "the frame rate varies (r_frame_rate {}, avg_frame_rate {}) and the file has no timecode track",
                    base.text(),
                    avg.text()
                ),
                "transcode the file to a constant frame rate",
            ));
        }
        avg
    };
    if !standard_rates().contains(&rate) {
        return Err(measure_again(
            "not_exact",
            format!("the frame rate {} is not one Resolve was seen to store", rate.text()),
        ));
    }
    Ok(rate)
}

/// Whole frames of the picture.
pub fn video_frames(facts: &Facts, rate: Frac) -> MResult<i64> {
    let video = video_stream(facts);
    let Some(ts) = video.and_then(|v| v.i("duration_ts")) else {
        return Err(measure_again("cannot_derive", "the video stream has no duration_ts"));
    };
    let base = rational(video.and_then(|v| v.t("time_base")), "the video stream's time_base")?;
    let exact = Frac::int(ts as i128).times(base).times(rate);
    if exact.d != 1 {
        return Err(measure_again(
            "not_exact",
            format!("the video lasts {}/{} frames, not a whole number", exact.n, exact.d),
        ));
    }
    if exact < Frac::int(1) || exact > rate.times(Frac::int(MAX_SECONDS)) {
        return Err(measure_again("cannot_derive", "the video is shorter than a frame or longer than 24 hours"));
    }
    Ok(exact.n as i64)
}

fn timecode_in(tags: &[(String, String)]) -> Option<String> {
    tags.iter().find(|(k, v)| k.to_lowercase() == "timecode" && !v.trim().is_empty()).map(|(_, v)| v.trim().to_string())
}

/// The start timecode: the picture's tag, else any stream's, else the container's.
pub fn start_timecode(facts: &Facts) -> Option<String> {
    if let Some(v) = video_stream(facts)
        && let Some(tc) = timecode_in(&v.tags)
    {
        return Some(tc);
    }
    for s in &facts.streams {
        if let Some(tc) = timecode_in(&s.tags) {
            return Some(tc);
        }
    }
    timecode_in(&facts.format_tags)
}

/// Frames of a `HH:MM:SS:FF` timecode (drop-frame counted at 29.97 and 59.94).
pub fn timecode_frames(text: &str, fps: Frac) -> Result<i128, String> {
    let text = text.trim();
    if !timecode_tag_ok(text) {
        return Err(format!("'{text}' is not a HH:MM:SS:FF timecode"));
    }
    let n = |a: usize, b: usize| text[a..b].parse::<i128>().unwrap_or(0);
    let (hours, minutes, seconds, frame) = (n(0, 2), n(3, 5), n(6, 8), n(9, text.len()));
    let nominal = fps.f64().round_ties_even() as i128;
    for (value, limit) in [(hours, 24), (minutes, 60), (seconds, 60), (frame, nominal)] {
        if value >= limit {
            return Err(format!("'{text}' is out of range at {} fps", fps.text()));
        }
    }
    let count = ((hours * 60 + minutes) * 60 + seconds) * nominal + frame;
    if text.as_bytes()[8] == b':' {
        return Ok(count);
    }
    if !drop_frame_rate(fps) {
        return Err(format!("'{text}' is drop-frame, which exists only at 29.97 and 59.94 fps"));
    }
    let skip = nominal / 15;
    if seconds == 0 && frame < skip && minutes % 10 != 0 {
        return Err(format!("'{text}' names a frame number drop-frame timecode skips"));
    }
    let total = hours * 60 + minutes;
    Ok(count - skip * (total - total / 10))
}

/// Seconds of a start timecode.
pub fn start_seconds(timecode: Option<&str>, rate: Frac) -> MResult<f64> {
    let Some(tc) = timecode else { return Ok(0.0) };
    match timecode_frames(tc, rate) {
        Ok(frames) => Ok(frames as f64 / rate.f64()),
        Err(e) => Err(measure_again("cannot_derive", format!("the start timecode cannot be read: {e}"))),
    }
}

fn sample_rate(s: &Stream) -> MResult<i64> {
    let Some(text) = s.t("sample_rate") else {
        return Err(measure_again("cannot_derive", format!("audio stream {} has no sample_rate", s.index)));
    };
    let rate: i64 = text.parse().unwrap_or(0);
    if !(1000..=384000).contains(&rate) {
        return Err(measure_again("cannot_derive", format!("audio stream {} has a sample rate of {rate}", s.index)));
    }
    Ok(rate)
}

fn audio_samples(s: &Stream) -> MResult<i64> {
    let Some(ts) = s.i("duration_ts") else {
        return Err(measure_again("cannot_derive", format!("audio stream {} has no duration_ts", s.index)));
    };
    let rate = sample_rate(s)?;
    let samples = Frac::int(ts as i128)
        .times(rational(s.t("time_base"), "the audio time_base")?)
        .times(Frac::int(rate as i128))
        .floor();
    if samples < 1 || samples > rate as i128 * MAX_SECONDS {
        return Err(measure_again(
            "cannot_derive",
            format!("audio stream {} holds no samples or more than 24 hours", s.index),
        ));
    }
    Ok(samples as i64)
}

fn channels(s: &Stream) -> MResult<i64> {
    s.i("channels")
        .ok_or_else(|| measure_again("cannot_derive", format!("audio stream {} has no channel count", s.index)))
}

fn audio_codec(s: &Stream) -> MResult<(&'static str, i64)> {
    audio_codec_of(s.t("codec_name").unwrap_or("")).ok_or_else(|| {
        measure_again(
            "cannot_derive",
            format!("audio codec {} has no known Resolve codec name", py_opt(s.t("codec_name"))),
        )
    })
}

fn py_opt(v: Option<&str>) -> String {
    match v {
        Some(s) => format!("'{s}'"),
        None => "None".into(),
    }
}

fn channel_layout(s: &Stream) -> MResult<Option<i64>> {
    let Some(layout) = s.t("channel_layout") else { return Ok(None) };
    let count = match layout {
        "mono" => 1,
        "stereo" => 2,
        _ => return Err(measure_again("cannot_derive", format!("channel layout '{layout}' is not known"))),
    };
    if Some(count) != s.i("channels") {
        return Err(measure_again("bad_facts", format!("audio stream {}: layout and channel count disagree", s.index)));
    }
    Ok(Some(count))
}

fn creation_us(facts: &Facts) -> MResult<i128> {
    if let Some((_, tag)) = facts.format_tags.iter().find(|(k, _)| k == "creation_time") {
        let value = match parse_iso(tag) {
            Some(Ok(ns)) => Some(ns.div_euclid(1000)),
            _ => None,
        };
        match value {
            Some(v) if (0..=max_us()).contains(&v) => return Ok(v),
            _ => {
                let shown: String = tag.chars().take(40).collect();
                return Err(measure_again(
                    "cannot_derive",
                    format!("the creation_time tag '{shown}' is not a UTC time from {FIRST_YEAR} to {LAST_YEAR}"),
                ));
            }
        }
    }
    let Some(ns) = facts.ctime_utc_ns else {
        return Err(refuse(
            "cannot_derive",
            "the file has no creation_time tag and its creation time is not known on this computer",
            "add a creation_time tag, or import the file in Resolve",
        ));
    };
    let value = ns.div_euclid(1000);
    if !(0..=max_us()).contains(&value) {
        return Err(measure_again(
            "cannot_derive",
            format!("the file's creation time does not lie from {FIRST_YEAR} to {LAST_YEAR}"),
        ));
    }
    Ok(value)
}

fn picture_class(s: &Stream) -> MResult<(&'static str, Frac)> {
    let fmt = s.t("pix_fmt").unwrap_or("");
    picture_classes().iter().find(|(f, _, _)| *f == fmt).map(|(_, c, b)| (*c, *b)).ok_or_else(|| {
        measure_again("cannot_derive", format!("pixel format {} has no known frame size rule", py_opt(s.t("pix_fmt"))))
    })
}

/// Bytes Resolve records for one frame.
pub fn frame_size(width: i64, height: i64, bpp: Frac) -> MResult<i64> {
    let value = Frac::int(width as i128 * (height + (height & 1)) as i128).times(bpp);
    if value.d != 1 {
        return Err(measure_again("not_exact", format!("a {width}x{height} frame is not a whole number of bytes")));
    }
    Ok(value.n as i64 + 8192)
}

fn resolution(s: &Stream) -> MResult<(i64, i64, bool)> {
    let (Some(w), Some(h)) = (s.i("width"), s.i("height")) else {
        return Err(measure_again("cannot_derive", format!("video stream {} has no width or height", s.index)));
    };
    if s.rotation == 90 || s.rotation == 270 { Ok((h, w, true)) } else { Ok((w, h, false)) }
}

// --------------------------------------------------------------------------- kinds

pub const ENVELOPE_PROPERTIES: [&str; 26] = [
    "resolution",
    "coded_size",
    "frame_rate",
    "drop_frame",
    "bit_depth",
    "chroma",
    "video_profile",
    "video_level",
    "field_order",
    "sample_aspect_ratio",
    "display_aspect_ratio",
    "has_b_frames",
    "color_range",
    "chroma_location",
    "video_raw_bits",
    "video_time_base",
    "video_stream_rates",
    "audio",
    "audio_profile",
    "audio_codec",
    "audio_sample_format",
    "audio_bits_per_sample",
    "audio_raw_bits",
    "audio_channel_layout",
    "audio_initial_padding",
    "audio_time_base",
];

/// One sound stream's kind: codec name, depth, channels, sample rate, layout present.
pub type AudioKind = (String, i64, i64, i64, bool);

/// A kind of file.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Kind {
    /// `video`, `audio` or `still`.
    pub media: String,
    /// Container (extension).
    pub container: String,
    /// Picture codec tag.
    pub codec: Option<String>,
    /// Picture class.
    pub picture: Option<String>,
    /// Rotated a quarter turn.
    pub transposed: bool,
    /// Has a start timecode.
    pub timecode: bool,
    /// Sound streams.
    pub audio: Vec<AudioKind>,
    /// Pixel format, colour tags and rotation (None from rows).
    pub look: Option<Vec<String>>,
}

impl Kind {
    /// The kind without its look (`kind[:7]`).
    pub fn base(&self) -> Kind {
        Kind { look: None, ..self.clone() }
    }
}

/// A kind in words.
pub fn kind_label(k: &Kind) -> String {
    let mut parts = vec![k.media.clone(), k.container.clone()];
    parts.extend(k.codec.iter().filter(|s| !s.is_empty()).cloned());
    parts.extend(k.picture.iter().filter(|s| !s.is_empty()).cloned());
    if k.transposed {
        parts.push("transposed".into());
    }
    parts.push(if k.timecode { "timecode" } else { "no timecode" }.into());
    for a in &k.audio {
        parts.push(format!("{}/{}/{}ch/{}{}", a.0, a.1, a.2, a.3, if a.4 { "+layout" } else { "" }));
    }
    parts.join(" ")
}

fn v_int(v: Option<i64>) -> String {
    v.map_or("-".into(), |x| x.to_string())
}

fn v_str(v: Option<&str>) -> String {
    v.map_or("-".into(), str::to_string)
}

/// The envelope properties of a file.
pub fn envelope_of(facts: &Facts) -> MResult<BTreeMap<&'static str, String>> {
    let mut out: BTreeMap<&'static str, String> = ENVELOPE_PROPERTIES.iter().map(|p| (*p, "-".to_string())).collect();
    if let Some(v) = video_stream(facts) {
        if let (Some(w), Some(h)) = (v.i("width"), v.i("height")) {
            out.insert("resolution", format!("{w}x{h}"));
        }
        if v.i("coded_width").is_some() || v.i("coded_height").is_some() {
            out.insert("coded_size", format!("{}x{}", v_int(v.i("coded_width")), v_int(v.i("coded_height"))));
        }
        let pix = v.t("pix_fmt");
        let (depth, chroma) = match pix.and_then(pixels) {
            Some((d, c)) => (d.to_string(), c.to_string()),
            None => (format!("?{}", pix.unwrap_or("None")), format!("?{}", pix.unwrap_or("None"))),
        };
        out.insert("bit_depth", depth);
        out.insert("chroma", chroma);
        out.insert("video_profile", v_str(v.t("profile")));
        out.insert("video_level", v_int(v.i("level")));
        out.insert("field_order", v_str(v.t("field_order")));
        out.insert("sample_aspect_ratio", v_str(v.t("sample_aspect_ratio")));
        out.insert("display_aspect_ratio", v_str(v.t("display_aspect_ratio")));
        out.insert("has_b_frames", v_int(v.i("has_b_frames")));
        out.insert("color_range", v_str(v.t("color_range")));
        out.insert("chroma_location", v_str(v.t("chroma_location")));
        out.insert("video_raw_bits", v_str(v.t("bits_per_raw_sample")));
        out.insert("video_time_base", v_str(v.t("time_base")));
        out.insert("video_stream_rates", format!("{} {}", v_str(v.t("r_frame_rate")), v_str(v.t("avg_frame_rate"))));
        if !STILL_EXTENSIONS.contains(&facts.extension.as_str()) {
            let rate = video_rate(facts)?;
            out.insert("frame_rate", format!("{}/{}", rate.n, rate.d));
            if let Some(tc) = start_timecode(facts) {
                out.insert(
                    "drop_frame",
                    if tc.as_bytes().get(8) != Some(&b':') { "drop-frame" } else { "non-drop" }.into(),
                );
            }
        }
    }
    let audio = audio_streams(facts);
    if !audio.is_empty() {
        let join = |f: &dyn Fn(&Stream) -> String| audio.iter().map(|s| f(s)).collect::<Vec<_>>().join("+");
        out.insert(
            "audio",
            join(&|s| {
                format!(
                    "{} Hz {} ch",
                    s.t("sample_rate").unwrap_or("None"),
                    v_int(s.i("channels")).replace('-', "None")
                )
            }),
        );
        out.insert("audio_profile", join(&|s| v_str(s.t("profile").filter(|p| !p.is_empty()))));
        out.insert("audio_codec", join(&|s| v_str(s.t("codec_name"))));
        out.insert("audio_sample_format", join(&|s| v_str(s.t("sample_fmt"))));
        out.insert("audio_bits_per_sample", join(&|s| v_int(s.i("bits_per_sample"))));
        out.insert("audio_raw_bits", join(&|s| v_str(s.t("bits_per_raw_sample"))));
        out.insert("audio_channel_layout", join(&|s| v_str(s.t("channel_layout"))));
        out.insert("audio_initial_padding", join(&|s| v_int(s.i("initial_padding"))));
        out.insert("audio_time_base", join(&|s| v_str(s.t("time_base"))));
    }
    Ok(out)
}

fn look_of(facts: &Facts) -> Vec<String> {
    let Some(v) = video_stream(facts) else { return Vec::new() };
    ["pix_fmt", "color_space", "color_transfer", "color_primaries", "color_range"]
        .iter()
        .map(|k| v.t(k).filter(|s| !s.is_empty()).unwrap_or("-").to_string())
        .chain([v.rotation.to_string()])
        .collect()
}

/// The kind of a measured file.
pub fn kind_of_facts(facts: &Facts) -> MResult<Kind> {
    guarded("bad_facts", {
        let video = video_stream(facts);
        let media = match video {
            None => "audio",
            Some(_) if STILL_EXTENSIONS.contains(&facts.extension.as_str()) => "still",
            Some(_) => "video",
        };
        let (mut codec, mut picture, mut transposed) = (None, None, false);
        if let Some(v) = video {
            let tag = v.t("codec_tag_string").unwrap_or("");
            if media == "video" {
                codec = Some(if tag.chars().count() == 4 && tag.chars().all(|c| c.is_ascii_alphanumeric()) {
                    tag.to_string()
                } else {
                    format!("?{}", v.t("codec_name").unwrap_or("None"))
                });
                let fmt = v.t("pix_fmt").unwrap_or("");
                picture = Some(match picture_classes().iter().find(|(f, _, _)| *f == fmt) {
                    Some((_, c, _)) => c.to_string(),
                    None => format!("?{}", v.t("pix_fmt").unwrap_or("None")),
                });
            }
            transposed = v.rotation == 90 || v.rotation == 270;
        }
        let mut audio = Vec::new();
        for s in audio_streams(facts) {
            let (name, depth) = match audio_codec(s) {
                Ok((n, d)) => (n.to_string(), d),
                Err(_) => (format!("?{}", s.t("codec_name").unwrap_or("None")), 0),
            };
            audio.push((
                name,
                depth,
                s.i("channels").unwrap_or(0),
                s.t("sample_rate").and_then(|r| r.parse().ok()).unwrap_or(0),
                s.t("channel_layout").is_some(),
            ));
        }
        Ok(Kind {
            media: media.into(),
            container: facts.extension.clone(),
            codec,
            picture,
            transposed,
            timecode: media == "video" && start_timecode(facts).is_some(),
            audio,
            look: Some(look_of(facts)),
        })
    })
}

/// A kind's evidence: status, files checked, note, envelope.
pub struct KindStatus {
    /// `verified` or `unverified`.
    pub status: &'static str,
    /// Files checked.
    pub files: u32,
    /// Note.
    pub note: &'static str,
    /// Allowed values per property (None: no envelope).
    pub envelope: Option<HashMap<&'static str, Vec<String>>>,
}

fn env(values: &[(&'static str, &[&str])]) -> HashMap<&'static str, Vec<String>> {
    let mut out: HashMap<&'static str, Vec<String>> =
        ENVELOPE_PROPERTIES.iter().map(|p| (*p, vec!["-".to_string()])).collect();
    for (k, v) in values {
        out.insert(*k, v.iter().map(|s| s.to_string()).collect());
    }
    out
}

fn bt709(pix: &str) -> Vec<String> {
    [pix, "bt709", "bt709", "bt709", "tv", "0"].iter().map(|s| s.to_string()).collect()
}

fn pcm(depth: i64, count: i64, layout: bool) -> AudioKind {
    ("Linear PCM".into(), depth, count, 48000, layout)
}

fn audio_kind(container: &str, streams: Vec<AudioKind>) -> Kind {
    Kind {
        media: "audio".into(),
        container: container.into(),
        codec: None,
        picture: None,
        transposed: false,
        timecode: false,
        audio: streams,
        look: Some(Vec::new()),
    }
}

fn video_kind(codec: &str, picture: &str, timecode: bool, look: Vec<String>, audio: Vec<AudioKind>) -> Kind {
    Kind {
        media: "video".into(),
        container: if codec == "avc1" { "mp4" } else { "mov" }.into(),
        codec: Some(codec.into()),
        picture: Some(picture.into()),
        transposed: false,
        timecode,
        audio,
        look: Some(look),
    }
}

const UHD: &str = "3840x2160";
const HD: &str = "1920x1080";
const NTSC: &str = "30000/1001";
const FILM: &str = "24000/1001";

fn wav(count: i64, layout: &str) -> HashMap<&'static str, Vec<String>> {
    let audio = format!("48000 Hz {count} ch");
    env(&[
        ("audio", &[audio.as_str()]),
        ("audio_channel_layout", &[layout]),
        ("audio_codec", &["pcm_s24le"]),
        ("audio_sample_format", &["s32"]),
        ("audio_bits_per_sample", &["24"]),
        ("audio_raw_bits", &["24"]),
        ("audio_initial_padding", &["0"]),
        ("audio_time_base", &["1/48000"]),
    ])
}

fn prores(extra: &[(&'static str, &[&str])]) -> HashMap<&'static str, Vec<String>> {
    let rates = format!("{NTSC} {NTSC}");
    let mut values: Vec<(&'static str, &[&str])> = vec![
        ("resolution", &[HD]),
        ("coded_size", &[HD]),
        ("frame_rate", &[NTSC]),
        ("video_level", &["-99"]),
        ("field_order", &["progressive"]),
        ("has_b_frames", &["0"]),
        ("color_range", &["tv"]),
        ("video_time_base", &["1/30000"]),
    ];
    values.extend_from_slice(extra);
    let mut out = env(&values);
    out.insert("video_stream_rates", vec![rates]);
    out
}

/// The kinds that may be authored (from the other repository's corpus gate on two Resolve 21.1
/// saves).
pub fn kinds() -> Vec<(Kind, KindStatus)> {
    let aac44: AudioKind = ("AAC".into(), 3, 2, 44100, true);
    let aac48: AudioKind = ("AAC".into(), 3, 2, 48000, true);
    let film_rates = format!("{FILM} {FILM}");
    let mut h264 = env(&[
        ("resolution", &[UHD]),
        ("coded_size", &[UHD]),
        ("frame_rate", &[FILM]),
        ("drop_frame", &["non-drop"]),
        ("bit_depth", &["8"]),
        ("chroma", &["4:2:0"]),
        ("video_profile", &["High"]),
        ("video_level", &["51"]),
        ("field_order", &["progressive"]),
        ("sample_aspect_ratio", &["1:1"]),
        ("display_aspect_ratio", &["16:9"]),
        ("has_b_frames", &["1"]),
        ("color_range", &["tv"]),
        ("chroma_location", &["left"]),
        ("video_raw_bits", &["8"]),
        ("video_time_base", &["1/24000"]),
        ("audio", &["48000 Hz 2 ch"]),
        ("audio_codec", &["pcm_s16be"]),
        ("audio_sample_format", &["s16"]),
        ("audio_bits_per_sample", &["16"]),
        ("audio_initial_padding", &["0"]),
        ("audio_time_base", &["1/48000"]),
    ]);
    h264.insert("video_stream_rates", vec![film_rates]);
    let still = Kind {
        media: "still".into(),
        container: "png".into(),
        codec: None,
        picture: None,
        transposed: false,
        timecode: false,
        audio: vec![],
        look: Some(["rgba", "gbr", "-", "-", "pc", "0"].iter().map(|s| s.to_string()).collect()),
    };
    let s = |status, files, note, envelope| KindStatus { status, files, note, envelope };
    vec![
        (
            video_kind("avc1", "8-bit 4:2:0", true, bt709("yuv420p"), vec![pcm(1, 2, false)]),
            s("verified", 68, "", Some(h264)),
        ),
        (audio_kind("wav", vec![pcm(2, 2, false)]), s("verified", 29, "", Some(wav(2, "-")))),
        (audio_kind("wav", vec![pcm(2, 2, true)]), s("verified", 29, "", Some(wav(2, "stereo")))),
        (
            video_kind("apch", "10-bit 4:2:2", true, bt709("yuv422p10le"), vec![]),
            s(
                "verified",
                17,
                "",
                Some(prores(&[
                    ("drop_frame", &["non-drop"]),
                    ("bit_depth", &["10"]),
                    ("chroma", &["4:2:2"]),
                    ("video_profile", &["HQ"]),
                    ("video_raw_bits", &["10"]),
                ])),
            ),
        ),
        (
            video_kind(
                "ap4h",
                "12-bit 4:4:4:4",
                false,
                ["yuva444p12le", "-", "-", "-", "tv", "0"].iter().map(|s| s.to_string()).collect(),
                vec![],
            ),
            s(
                "unverified",
                7,
                "Sm2MpMedia.FieldsBlob #1.#3 is on every ProRes 4444 clip with values no rule derives",
                Some(prores(&[
                    ("bit_depth", &["12"]),
                    ("chroma", &["4:4:4:4"]),
                    ("video_profile", &["4444"]),
                    ("video_raw_bits", &["12"]),
                    ("sample_aspect_ratio", &["-", "1:1"]),
                    ("display_aspect_ratio", &["-", "16:9"]),
                ])),
            ),
        ),
        (audio_kind("wav", vec![pcm(2, 1, false)]), s("verified", 6, "", Some(wav(1, "-")))),
        (audio_kind("wav", vec![pcm(2, 1, true)]), s("verified", 4, "", Some(wav(1, "mono")))),
        (
            still,
            s(
                "verified",
                3,
                "a still whose name holds a digit is refused",
                Some({
                    let mut e = env(&[
                        ("resolution", &[UHD]),
                        ("coded_size", &[UHD]),
                        ("bit_depth", &["8"]),
                        ("chroma", &["RGBA"]),
                        ("video_level", &["-99"]),
                        ("sample_aspect_ratio", &["1:1"]),
                        ("display_aspect_ratio", &["16:9"]),
                        ("has_b_frames", &["0"]),
                        ("color_range", &["pc"]),
                        ("video_time_base", &["1/25"]),
                    ]);
                    e.insert("video_stream_rates", vec!["25/1 25/1".into()]);
                    e
                }),
            ),
        ),
        (
            audio_kind("mp3", vec![("MP3".into(), 3, 2, 44100, true)]),
            s(
                "verified",
                2,
                "",
                Some(env(&[
                    ("audio", &["44100 Hz 2 ch"]),
                    ("audio_codec", &["mp3"]),
                    ("audio_sample_format", &["fltp"]),
                    ("audio_bits_per_sample", &["0"]),
                    ("audio_channel_layout", &["stereo"]),
                    ("audio_initial_padding", &["0"]),
                    ("audio_time_base", &["1/14112000"]),
                ])),
            ),
        ),
        (audio_kind("m4a", vec![aac44]), s("unverified", 1, "one AAC .m4a file (with cover art)", None)),
        (
            audio_kind("mp3", vec![("MP3".into(), 3, 2, 48000, true)]),
            s("unverified", 1, "one 48 kHz .mp3 file (with cover art)", None),
        ),
        (audio_kind("wav", vec![pcm(1, 2, false)]), s("unverified", 1, "one 16-bit .wav file", None)),
        (
            video_kind(
                "apch",
                "10-bit 4:2:2",
                false,
                ["yuv422p10le", "bt709", "-", "-", "tv", "0"].iter().map(|s| s.to_string()).collect(),
                vec![],
            ),
            s("unverified", 1, "one ProRes file without a timecode or transfer and primaries tags", None),
        ),
        (
            video_kind("hvc1", "10-bit 4:2:0", true, bt709("yuv420p10le"), vec![aac48]),
            s("unverified", 1, "one 10-bit HEVC file Resolve rendered", None),
        ),
    ]
}

/// The evidence for a kind, if any.
pub fn kind_status(kind: &Kind) -> Option<KindStatus> {
    kinds().into_iter().find(|(k, _)| k == kind).map(|(_, s)| s)
}

fn outside_envelope(envelope: &Option<HashMap<&'static str, Vec<String>>>, facts: &Facts) -> MResult<Vec<String>> {
    let Some(envelope) = envelope else { return Ok(Vec::new()) };
    let values = envelope_of(facts)?;
    let mut reasons = Vec::new();
    for prop in ENVELOPE_PROPERTIES {
        let allowed = envelope.get(prop);
        let value = &values[prop];
        if allowed.is_none_or(|a| !a.contains(value)) {
            let checked = match allowed {
                Some(a) if !a.is_empty() => {
                    let mut s: Vec<&String> = a.iter().collect::<BTreeSet<_>>().into_iter().collect();
                    s.sort();
                    s.iter().map(|x| x.as_str()).collect::<Vec<_>>().join(", ")
                }
                _ => "nothing".into(),
            };
            reasons.push(format!(
                "the file's {} {value} lies outside the evidence for its kind (checked: {checked})",
                prop.replace('_', " ")
            ));
        }
    }
    Ok(reasons)
}

// --------------------------------------------------------------------------- template clips

/// Every row one media clip owns (`audio` in `DbIndex` order).
#[derive(Debug, Clone)]
pub struct ClipRows {
    /// `Sm2MpMedia` row.
    pub media: Row,
    /// `BtVideoInfo` row.
    pub video: Option<Row>,
    /// `BtAudioInfo` rows.
    pub audio: Vec<Row>,
    /// `BtAudioInfo_Sm2MpMedia` rows.
    pub audio_links: Vec<Row>,
    /// `Sm2MpFolder_Sm2MpMedia` row.
    pub folder_link: Row,
    /// `BtLockableBlob` rows.
    pub lockables: Vec<Row>,
    /// `SmPreset` rows.
    pub presets: Vec<Row>,
}

/// Rows per media table.
pub type Tables = Vec<(&'static str, Vec<Row>)>;

impl ClipRows {
    /// `str(Sm2MpMedia_id)`.
    pub fn media_id(&self) -> String {
        rows::pystr(rows::get(&self.media, "Sm2MpMedia_id"))
    }

    /// A sound-only clip.
    pub fn is_audio_clip(&self) -> bool {
        rows::text(&self.media, "DbType") == Some("Sm2MpAudioClip")
    }

    /// Rows per table, non-empty tables only, in [`MEDIA_TABLES`] order.
    pub fn tables(&self) -> Tables {
        let out: Tables = vec![
            ("Sm2MpMedia", vec![self.media.clone()]),
            ("BtVideoInfo", self.video.iter().cloned().collect()),
            ("BtAudioInfo", self.audio.clone()),
            ("BtAudioInfo_Sm2MpMedia", self.audio_links.clone()),
            ("Sm2MpFolder_Sm2MpMedia", vec![self.folder_link.clone()]),
            ("BtLockableBlob", self.lockables.clone()),
            ("SmPreset", self.presets.clone()),
        ];
        out.into_iter().filter(|(_, r)| !r.is_empty()).collect()
    }

    /// From [`ClipRows::tables`]' shape.
    pub fn from_tables(t: &Tables) -> ClipRows {
        let get = |name: &str| t.iter().find(|(n, _)| *n == name).map(|(_, r)| r.clone()).unwrap_or_default();
        ClipRows {
            media: get("Sm2MpMedia").into_iter().next().unwrap_or_default(),
            video: get("BtVideoInfo").into_iter().next(),
            audio: get("BtAudioInfo"),
            audio_links: get("BtAudioInfo_Sm2MpMedia"),
            folder_link: get("Sm2MpFolder_Sm2MpMedia").into_iter().next().unwrap_or_default(),
            lockables: get("BtLockableBlob"),
            presets: get("SmPreset"),
        }
    }

    /// Every id the clip's rows hold.
    pub fn ids(&self) -> HashSet<String> {
        let mut found = HashSet::new();
        found.insert(self.media_id());
        found.insert(match rows::get(&self.media, "UniqueMediaPoolItemId") {
            Value::Null => String::new(),
            Value::Text(s) if s.is_empty() => String::new(),
            v => rows::pystr(v),
        });
        if let Some(v) = &self.video {
            found.insert(rows::pystr(rows::get(v, "BtVideoInfo_id")));
        }
        found.extend(self.audio.iter().map(|a| rows::pystr(rows::get(a, "BtAudioInfo_id"))));
        found.extend(self.lockables.iter().map(|r| rows::pystr(rows::get(r, "BtLockableBlob_id"))));
        found.extend(self.presets.iter().map(|r| rows::pystr(rows::get(r, "SmPreset_id"))));
        found.remove("");
        found
    }
}

fn vkey(v: &Value) -> String {
    match v {
        Value::Text(s) => s.clone(),
        Value::Null => "\u{0}null".into(),
        other => format!("\u{0}{other:?}"),
    }
}

/// Group media rows by clip: `({media id: ClipRows}, {media id: reason not a template})`, both
/// in pool order.
pub fn clips_from_rows(tables: &HashMap<&str, Vec<Row>>) -> MResult<(Vec<(String, ClipRows)>, Vec<(String, String)>)> {
    guarded(
        "bad_template",
        (|| {
            for table in MEDIA_TABLES {
                for row in tables.get(table).map(Vec::as_slice).unwrap_or(&[]) {
                    if let Some(missing) = required_columns(table).iter().find(|c| !row.contains_key(**c)) {
                        return Err(bad_tpl(format!("the {table} table has no column {missing}")));
                    }
                }
            }
            let mut owned: HashMap<String, HashMap<&str, Vec<Row>>> = HashMap::new();
            let mut own = |key: &Value, slot: &'static str, row: &Row| {
                owned.entry(vkey(key)).or_default().entry(slot).or_default().push(row.clone());
            };
            let list = |t: &str| tables.get(t).cloned().unwrap_or_default();
            for r in list("BtVideoInfo") {
                own(rows::get(&r, "Sm2MpMedia_id"), "video", &r);
            }
            for r in list("BtAudioInfo") {
                own(rows::get(&r, "Sm2MpMedia_id"), "audio", &r);
            }
            for r in list("BtAudioInfo_Sm2MpMedia") {
                own(rows::get(&r, "DbOwner"), "audio_links", &r);
            }
            for r in list("Sm2MpFolder_Sm2MpMedia") {
                own(rows::get(&r, "DbAssociate"), "folder_links", &r);
            }
            for r in list("SmPreset") {
                own(rows::get(&r, "Sm2MpMedia_id"), "presets", &r);
            }
            let mut lockables: HashMap<String, Vec<Row>> = HashMap::new();
            for r in list("BtLockableBlob") {
                lockables.entry(vkey(rows::get(&r, "BlobOwner"))).or_default().push(r);
            }
            let (mut clips, mut skipped) = (Vec::new(), Vec::new());
            let empty = HashMap::new();
            for media in list("Sm2MpMedia") {
                let mid = rows::filled(&media, "Sm2MpMedia_id").unwrap_or("").to_string();
                if !rows::text(&media, "DbType").is_some_and(|t| CLIP_TYPES.contains(&t)) {
                    continue;
                }
                match one_clip(&media, owned.get(&mid).unwrap_or(&empty), &lockables) {
                    Ok(c) => {
                        clips.retain(|(k, _): &(String, ClipRows)| *k != mid);
                        clips.push((mid, c));
                    }
                    Err(e) => {
                        skipped.retain(|(k, _): &(String, String)| *k != mid);
                        skipped.push((mid, e.message));
                    }
                }
            }
            Ok((clips, skipped))
        })(),
    )
}

fn one_clip(media: &Row, owned: &HashMap<&str, Vec<Row>>, lockables: &HashMap<String, Vec<Row>>) -> MResult<ClipRows> {
    let Some(mid) = rows::filled(media, "Sm2MpMedia_id") else { return Err(bad_tpl("the clip has no Sm2MpMedia_id")) };
    let empty = Vec::new();
    let slot = |s: &str| owned.get(s).unwrap_or(&empty);
    let (video_rows, audio_rows, links, folders) =
        (slot("video"), slot("audio"), slot("audio_links"), slot("folder_links"));
    let video = if rows::text(media, "DbType") == Some("Sm2MpVideoClip") {
        if video_rows.len() != 1 {
            return Err(bad_tpl(format!("a video clip needs one BtVideoInfo row, it has {}", video_rows.len())));
        }
        let v = video_rows[0].clone();
        if rows::filled(&v, "BtVideoInfo_id").is_none() || rows::get(media, "Video") != rows::get(&v, "BtVideoInfo_id")
        {
            return Err(bad_tpl("Sm2MpMedia.Video does not name its BtVideoInfo row"));
        }
        Some(v)
    } else {
        if !video_rows.is_empty() || rows::present(media, "Video") {
            return Err(bad_tpl("a sound clip has a BtVideoInfo row"));
        }
        if audio_rows.is_empty() {
            return Err(bad_tpl("a sound clip has no BtAudioInfo row"));
        }
        None
    };
    if audio_rows.len() > 16 {
        return Err(bad_tpl(format!("the clip has {} audio infos", audio_rows.len())));
    }
    if links.iter().any(|l| rows::text(l, "DbPropertyName") != Some("EmbeddedAudioVec")) {
        return Err(bad_tpl("an audio join row has another property than EmbeddedAudioVec"));
    }
    let mut by_id: Vec<(Value, Row)> = Vec::new();
    for a in audio_rows {
        let id = rows::get(a, "BtAudioInfo_id").clone();
        if id == Value::Null || by_id.iter().any(|(k, _)| *k == id) {
            return Err(bad_tpl("two BtAudioInfo rows share an id, or one has none"));
        }
        by_id.push((id, a.clone()));
    }
    if links.iter().any(|r| rows::int(r, "DbIndex").is_none()) {
        return Err(bad_tpl("an EmbeddedAudioVec join row's DbIndex is not a whole number"));
    }
    let mut order = links.clone();
    order.sort_by_key(|r| rows::int(r, "DbIndex").unwrap_or(0));
    let indexes: Vec<i64> = order.iter().map(|r| rows::int(r, "DbIndex").unwrap_or(-1)).collect();
    if indexes != (0..audio_rows.len() as i64).collect::<Vec<_>>() || links.len() != audio_rows.len() {
        return Err(bad_tpl("the EmbeddedAudioVec join rows are missing, repeated or out of order"));
    }
    let named: HashSet<String> = order.iter().map(|r| vkey(rows::get(r, "DbAssociate"))).collect();
    let ids: HashSet<String> = by_id.iter().map(|(k, _)| vkey(k)).collect();
    if named != ids {
        return Err(bad_tpl("the EmbeddedAudioVec join rows do not name the clip's audio infos"));
    }
    let audio: Vec<Row> = order
        .iter()
        .map(|r| by_id.iter().find(|(k, _)| k == rows::get(r, "DbAssociate")).map(|(_, a)| a.clone()).expect("named"))
        .collect();
    if folders.len() != 1 {
        return Err(bad_tpl(format!("the clip has {} MediaVec join rows, not one", folders.len())));
    }
    let folder = folders[0].clone();
    if rows::text(&folder, "DbPropertyName") != Some("MediaVec")
        || rows::get(&folder, "DbOwner") != rows::get(media, "Sm2MpFolder_id")
        || rows::get(media, "MpFolder") != rows::get(media, "Sm2MpFolder_id")
    {
        return Err(bad_tpl("the clip's bin join row does not agree with its MpFolder"));
    }
    if audio.iter().any(|a| rows::filled(a, "BtAudioInfo_id").is_none()) {
        return Err(bad_tpl("a BtAudioInfo row's id is not text"));
    }
    let owner = match &video {
        Some(v) => rows::get(v, "BtVideoInfo_id").clone(),
        None => rows::get(&audio[0], "BtAudioInfo_id").clone(),
    };
    let mut keys: BTreeSet<String> = BTreeSet::new();
    keys.insert(mid.to_string());
    keys.extend(audio.iter().map(|a| vkey(rows::get(a, "BtAudioInfo_id"))));
    if let Some(v) = &video {
        keys.insert(vkey(rows::get(v, "BtVideoInfo_id")));
    }
    let mut found = Vec::new();
    for k in &keys {
        found.extend(lockables.get(k).cloned().unwrap_or_default());
    }
    if found.iter().any(|r| rows::text(r, "DbType") != Some(METADATA_TYPE) || *rows::get(r, "BlobOwner") != owner) {
        return Err(bad_tpl("the clip owns a lockable blob this writer does not know"));
    }
    if found.len() > 1 {
        return Err(bad_tpl("the clip has more than one metadata blob"));
    }
    let presets = slot("presets").clone();
    if rows::present(media, "PTZRPreset")
        && !presets.iter().any(|p| rows::get(p, "SmPreset_id") == rows::get(media, "PTZRPreset"))
    {
        return Err(bad_tpl("Sm2MpMedia.PTZRPreset names no preset of the clip"));
    }
    Ok(ClipRows {
        media: media.clone(),
        video,
        audio,
        audio_links: order,
        folder_link: folder,
        lockables: found,
        presets,
    })
}

fn need_blob<'a>(row: &'a Row, column: &str, what: &str) -> MResult<&'a [u8]> {
    rows::blob(row, column).ok_or_else(|| unguarded(format!("CodecError: {what} is not an enveloped message")))
}

fn clip_fields(blob: &[u8], what: &str) -> MResult<HashMap<u64, Pb>> {
    let mut out = HashMap::new();
    for (n, _w, v) in pb_decode(&unwrap(blob, what)?, what)? {
        out.entry(n).or_insert(v);
    }
    Ok(out)
}

fn first_info(clip: &ClipRows) -> MResult<&Row> {
    clip.video.as_ref().or(clip.audio.first()).ok_or_else(|| bad_tpl("the clip has no info row"))
}

/// `(folder, file name)` of a clip's file, from its first info's `Clip` blob.
pub fn clip_name(clip: &ClipRows) -> MResult<(String, String)> {
    let fields = clip_fields(need_blob(first_info(clip)?, "Clip", "Clip")?, "Clip")?;
    let (Some(Pb::Bytes(folder)), Some(Pb::Bytes(name))) = (fields.get(&1), fields.get(&2)) else {
        return Err(bad_tpl("the clip's folder or file name is not text"));
    };
    let text = |b: &Vec<u8>| String::from_utf8(b.clone()).map_err(|e| unguarded(format!("UnicodeDecodeError: {e}")));
    Ok((text(folder)?, text(name)?))
}

fn kd_is_int(v: &Kd) -> Option<i128> {
    match v {
        Kd::Int(i) => Some(*i as i128),
        Kd::UInt(u) => Some(*u as i128),
        _ => None,
    }
}

fn picture_of_rows(geometry: &[Entry]) -> MResult<(String, bool)> {
    let res = kd_value_of(geometry, "Resolution")?;
    let size = kd_value_of(geometry, "FrameSize")?;
    let transposed = matches!(kd_value_of(geometry, "IsResolutionTransposed")?, Some(Kd::Bool(true)));
    let (Some(Kd::Bytes(Some(res))), Some(size)) = (res, size) else {
        return Err(bad_tpl("Geometry has no Resolution or FrameSize"));
    };
    let Some(size) = kd_is_int(size) else { return Err(bad_tpl("Geometry has no Resolution or FrameSize")) };
    let (mut w, mut h) = blobs::resolution(res)?;
    if transposed {
        (w, h) = (h, w);
    }
    let mut seen = Vec::new();
    for (_, name, bpp) in picture_classes() {
        if seen.contains(&name) {
            continue;
        }
        seen.push(name);
        if let Ok(v) = frame_size(w as i64, h as i64, bpp)
            && v as i128 == size
        {
            return Ok((name.to_string(), transposed));
        }
    }
    Ok((format!("?{size}/{w}x{h}"), transposed))
}

/// The kind of a saved clip from its rows (no look: rows do not record it).
pub fn kind_of_rows(clip: &ClipRows) -> MResult<Kind> {
    guarded(
        "bad_template",
        (|| {
            let (_folder, name) = clip_name(clip)?;
            let container = match name.rfind('.') {
                Some(i) if i > 0 => name[i + 1..].to_lowercase(),
                _ => String::new(),
            };
            let (mut codec, mut picture, mut transposed, mut timecode) = (None, None, false, false);
            let media = match &clip.video {
                None => "audio",
                Some(v) => {
                    let media = if STILL_EXTENSIONS.contains(&container.as_str()) { "still" } else { "video" };
                    let geometry = kd_decode(need_blob(v, "Geometry", "Geometry")?, "Geometry")?;
                    let (p, t) = picture_of_rows(&geometry)?;
                    picture = Some(p);
                    transposed = t;
                    let time = kd_decode(need_blob(v, "Time", "Time")?, "Time")?;
                    if media == "video" {
                        let tag = clip_fields(need_blob(v, "Clip", "Clip")?, "Clip")?.get(&5).cloned();
                        codec = match tag {
                            Some(Pb::Bytes(b)) => {
                                Some(b.iter().map(|&c| if c < 128 { c as char } else { '\u{fffd}' }).collect())
                            }
                            _ => None,
                        };
                        timecode = kd_get(&time, "Timecode")?.is_some();
                    } else {
                        picture = None;
                    }
                    media
                }
            };
            let mut audio = Vec::new();
            for info in &clip.audio {
                let tracks = kd_decode(need_blob(info, "TracksBA", "TracksBA")?, "TracksBA")?;
                let Some(Kd::Bytes(Some(inner))) =
                    (tracks.len() == 1 && tracks[0].key == "0").then(|| tracks[0].value.clone())
                else {
                    return Err(bad_tpl("TracksBA does not hold one track"));
                };
                let track = kd_decode(&inner, "TracksBA track")?;
                let number = |key: &str| -> MResult<i64> {
                    match kd_value_of(&track, key)?.and_then(kd_is_int) {
                        Some(v) => Ok(v as i64),
                        None => Err(bad_tpl(format!("the audio track's {key} is not a whole number"))),
                    }
                };
                let Some(Kd::Str(Some(codec_name))) = kd_value_of(&track, "CodecName")?.cloned() else {
                    return Err(bad_tpl("the audio track has no codec name"));
                };
                audio.push((
                    codec_name,
                    number("BitDepth")?,
                    number("NumChannels")?,
                    number("SampleRate")?,
                    kd_get(&track, "ChannelLayout")?.is_some(),
                ));
            }
            Ok(Kind { media: media.into(), container, codec, picture, transposed, timecode, audio, look: None })
        })(),
    )
}

// --------------------------------------------------------------------------- authoring

/// Where the new clip goes, and the project-local values a fresh import takes.
#[derive(Debug, Clone)]
pub struct Placement {
    /// Bin id.
    pub folder_id: String,
    /// Index in the bin.
    pub folder_index: i64,
    /// Project frame rate.
    pub project_rate: Frac,
    /// Date added (seconds since 1970).
    pub added_at: i64,
    /// The project's lockable map id.
    pub lockable_map_id: Option<String>,
    /// Metadata save age.
    pub saved_age_ms: i64,
}

/// A uuid in lower-case text.
pub fn is_uuid(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 36
        && b.iter().enumerate().all(|(i, c)| {
            if [8, 13, 18, 23].contains(&i) { *c == b'-' } else { c.is_ascii_digit() || (b'a'..=b'f').contains(c) }
        })
}

impl Placement {
    fn check(&self) -> MResult<()> {
        let r = |why: &str| refuse("bad_placement", format!("the placement's {why}"), "");
        if !is_uuid(&self.folder_id) {
            return Err(r("bin id is not a uuid text"));
        }
        if !(0..1i64 << 31).contains(&self.folder_index) {
            return Err(r("index in the bin is out of range"));
        }
        if !standard_rates().contains(&self.project_rate) {
            return Err(r(&format!("project frame rate {} is not a standard rate", self.project_rate.text())));
        }
        if !(0..=latest_seconds()).contains(&self.added_at) {
            return Err(r("date added is out of range"));
        }
        if self.lockable_map_id.as_deref().is_some_and(|m| !is_uuid(m)) {
            return Err(r("lockable map id is not a uuid text"));
        }
        if self.saved_age_ms < 0 {
            return Err(r("metadata save age is out of range"));
        }
        Ok(())
    }
}

/// A template clip and, when its file could be measured, its facts.
pub struct Template<'a> {
    /// Rows.
    pub rows: &'a ClipRows,
    /// Facts of its file.
    pub facts: Option<&'a Facts>,
}

/// A clip authored from facts.
#[derive(Debug, Clone)]
pub struct AuthoredClip {
    /// Its kind.
    pub kind: Kind,
    /// `verified` or `unverified`.
    pub status: &'static str,
    /// New media id.
    pub media_id: String,
    /// Rows per table.
    pub rows: Tables,
    /// Why not verified.
    pub unverified: Vec<String>,
    /// Notes.
    pub notes: Vec<String>,
    /// The template's media id.
    pub template_media_id: String,
}

struct Ids<'a> {
    taken: &'a HashSet<String>,
    template: HashSet<String>,
    new_id: &'a mut dyn FnMut() -> String,
    made: HashSet<String>,
}

impl Ids<'_> {
    fn next(&mut self) -> MResult<String> {
        let value = (self.new_id)();
        if !is_uuid(&value) {
            return Err(refuse("id_collision", format!("the id source gave '{value}', not a uuid text"), ""));
        }
        if self.made.contains(&value) || self.taken.contains(&value) || self.template.contains(&value) {
            return Err(refuse("id_collision", format!("the new id {value} is already used"), ""));
        }
        self.made.insert(value.clone());
        Ok(value)
    }
}

fn closed(entries: &[Entry], known: &[&str], what: &str) -> MResult<()> {
    let unknown: Vec<&str> =
        entries.iter().filter(|e| !known.contains(&e.key.as_str())).map(|e| e.key.as_str()).collect();
    if !unknown.is_empty() {
        return Err(bad_tpl(format!(
            "{what} holds keys this writer does not know: {:?}",
            &unknown[..unknown.len().min(5)]
        )));
    }
    Ok(())
}

/// A rate as Resolve stores it: a little-endian double and 8 zero bytes.
pub fn rate_bytes(rate: Frac) -> Vec<u8> {
    let mut out = rate.f64().to_le_bytes().to_vec();
    out.extend([0u8; 8]);
    out
}

fn zigzag(n: i64) -> u64 {
    ((n << 1) ^ (n >> 63)) as u64
}

struct AudioInfo {
    codec: &'static str,
    bit_depth: i64,
    channels: i64,
    sample_rate: i64,
    samples: i64,
    layout: Option<i64>,
    extent: f64,
}

struct Derived {
    name: String,
    folder: String,
    mtime_text: String,
    created_us: i128,
    rate: Option<Frac>,
    frames: Option<i64>,
    timecode: Option<String>,
    resolution: Option<(i64, i64)>,
    frame_size: Option<i64>,
    codec_tag: Option<String>,
    start: f64,
    audio: Vec<AudioInfo>,
}

impl Derived {
    fn new(facts: &Facts, kind: &Kind, placement: &Placement) -> MResult<Derived> {
        let mut d = Derived {
            name: facts.name.clone(),
            folder: facts.folder.clone(),
            mtime_text: qt_local_time(facts.mtime_local)?,
            created_us: creation_us(facts)?,
            rate: None,
            frames: None,
            timecode: None,
            resolution: None,
            frame_size: None,
            codec_tag: None,
            start: 0.0,
            audio: Vec::new(),
        };
        let video = video_stream(facts);
        if kind.media == "video" {
            let v = video.expect("a video kind has a picture");
            let rate = video_rate(facts)?;
            d.rate = Some(rate);
            d.frames = Some(video_frames(facts, rate)?);
            d.timecode = start_timecode(facts);
            d.start = start_seconds(d.timecode.as_deref(), rate)?;
            let (w, h, _) = resolution(v)?;
            d.resolution = Some((w, h));
            d.frame_size =
                Some(frame_size(v.i("width").unwrap_or(0), v.i("height").unwrap_or(0), picture_class(v)?.1)?);
            d.codec_tag = v.t("codec_tag_string").map(str::to_string);
        } else if kind.media == "still" {
            if facts.name.chars().any(|c| c.is_numeric()) {
                return Err(refuse(
                    "cannot_derive",
                    format!(
                        "the still's name '{}' holds a number, which Resolve may read as a frame number; that rule is not established",
                        facts.name
                    ),
                    "rename the still without digits",
                ));
            }
            if facts.size < 1 {
                return Err(measure_again("bad_facts", "the still is an empty file"));
            }
            d.rate = Some(placement.project_rate);
            d.frames = Some(1);
            let (w, h, _) = resolution(video.expect("a still has a picture"))?;
            d.resolution = Some((w, h));
            d.frame_size = Some(facts.size);
        }
        for s in audio_streams(facts) {
            let (samples, rate) = (audio_samples(s)?, sample_rate(s)?);
            let (codec, depth) = audio_codec(s)?;
            d.audio.push(AudioInfo {
                codec,
                bit_depth: depth,
                channels: channels(s)?,
                sample_rate: rate,
                samples,
                layout: channel_layout(s)?,
                extent: samples as f64 / rate as f64,
            });
        }
        Ok(d)
    }
}

fn check_picture_decoded(facts: &Facts) -> MResult<()> {
    let pictures = facts.streams.iter().filter(|s| s.t("codec_type") == Some("video") && !s.attached_picture).count();
    if pictures > 1 {
        return Err(refuse(
            "unsupported_kind",
            format!("{} has {pictures} video streams; how Resolve records a second picture was not seen", facts.name),
            "import the file in Resolve by hand",
        ));
    }
    if let Some(v) = video_stream(facts) {
        if v.t("codec_name").is_none() || v.i("width").is_none() || v.t("pix_fmt").is_none() {
            return Err(refuse(
                "cannot_derive",
                format!(
                    "ffprobe does not decode the picture of {} (camera RAW such as BRAW), so its size and frame count cannot be derived",
                    facts.name
                ),
                "author its proxy instead",
            ));
        }
        if v.rotation != 0 {
            return Err(refuse(
                "unsupported_kind",
                format!(
                    "{} is rotated ({} degrees, as phones record it); how Resolve stores a rotated picture is not proven",
                    facts.name, v.rotation
                ),
                "import the file in Resolve",
            ));
        }
    }
    Ok(())
}

/// The rows of a new media clip for `facts` built from `template` (see the module notes). A
/// result that would not be verified is refused (`unverified`) unless `allow_unverified`.
/// `seed_stills` (every still of the seed with its facts when measured) is the evidence a new
/// still needs.
#[allow(clippy::too_many_arguments)]
pub fn author(
    facts: &Facts,
    template: &Template,
    placement: &Placement,
    taken: &HashSet<String>,
    new_id: &mut dyn FnMut() -> String,
    allow_unverified: bool,
    seed_stills: &[(ClipRows, Option<Facts>)],
) -> MResult<AuthoredClip> {
    guarded(
        "bad_template",
        (|| {
            placement.check()?;
            check_picture_decoded(facts)?;
            let file_kind = kind_of_facts(facts)?;
            let rows_kind = kind_of_rows(template.rows)?;
            if file_kind.base() != rows_kind.base() {
                return Err(refuse(
                    "kind_mismatch",
                    format!("the template is a {}, the file a {}", kind_label(&rows_kind), kind_label(&file_kind)),
                    "give a template clip of the same kind",
                ));
            }
            let mut look_note = None;
            match template.facts {
                None => {
                    look_note = Some(
                        "the template's own facts are missing: its rows cannot be checked against its file (nor its colour \
                     and pixel format)",
                    )
                }
                Some(tf) => {
                    if kind_of_facts(tf)? != file_kind {
                        return Err(refuse(
                            "kind_mismatch",
                            "the template's file has another pixel format, colour tags or rotation",
                            "give a template clip whose file is of the same kind",
                        ));
                    }
                }
            }
            let Some(status) = kind_status(&file_kind) else {
                return Err(refuse(
                    "unsupported_kind",
                    format!("no evidence yet that the rows of a {} can be authored", kind_label(&file_kind)),
                    "import the file in Resolve by hand",
                ));
            };
            let derived = Derived::new(facts, &file_kind, placement)?;
            let mut writer = ClipWriter::new(facts, template.rows, placement, &derived, taken, new_id, false)?;
            let built = writer.build()?;
            let mut unverified = Vec::new();
            if status.status != "verified" {
                unverified.push(format!(
                    "kind not verified: {}",
                    if status.note.is_empty() { "a single file of this kind was checked" } else { status.note }
                ));
            }
            unverified.extend(outside_envelope(&status.envelope, facts)?);
            if facts.style != "windows" {
                unverified
                    .push("the path is not a Windows path: every verified clip was read by Resolve on Windows".into());
            }
            if let Some(n) = look_note {
                unverified.push(n.into());
            }
            if template.facts.is_some()
                && let Some(m) = template_mismatch(template, placement)
            {
                unverified.push(m);
            }
            let variant = if file_kind.media == "still" { still_radiometry_variant(template.rows) } else { None };
            if let Some(v) = variant {
                unverified.push(v);
            } else if file_kind.media == "still" {
                let mut stills: Vec<(&ClipRows, Option<&Facts>)> = vec![(template.rows, template.facts)];
                stills.extend(seed_stills.iter().map(|(r, f)| (r, f.as_ref())));
                if let Some(e) = still_form_evidence(&file_kind, &stills) {
                    unverified.push(e);
                }
            }
            if !unverified.is_empty() && !allow_unverified {
                return Err(refuse(
                    "unverified",
                    format!("the rows of {} would not be verified: {}", facts.name, unverified.join("; ")),
                    UNVERIFIED_HINT,
                ));
            }
            let mut notes = writer.notes.clone();
            notes.push(CLIP_26_NOTE.into());
            Ok(AuthoredClip {
                kind: file_kind,
                status: if unverified.is_empty() { "verified" } else { "unverified" },
                media_id: writer.media_id.clone(),
                rows: built,
                unverified,
                notes,
                template_media_id: template.rows.media_id(),
            })
        })(),
    )
}

/// `BtVideoInfo.Radiometry` fields every still in Resolve's plain form holds (some of them).
const PLAIN_STILL_RADIOMETRY: [u64; 6] = [1, 2, 5, 6, 19, 27];

/// Why a still authored from the template `rows` is not verified because of its colour
/// description, or None when the template holds the plain form.
pub fn still_radiometry_variant(rows: &ClipRows) -> Option<String> {
    let fields = rows
        .video
        .as_ref()
        .and_then(|v| rows::blob(v, "Radiometry"))
        .ok_or(())
        .and_then(|b| unwrap(b, "BtVideoInfo.Radiometry").map_err(|_| ()))
        .and_then(|p| blobs::protobuf(&p).map_err(|_| ()));
    let Ok(fields) = fields else {
        return Some(
            "the template still's colour description (Radiometry) cannot be read, so the new still's cannot be checked"
                .into(),
        );
    };
    let numbers: BTreeSet<u64> = fields.iter().map(|f| f.0).filter(|n| !PLAIN_STILL_RADIOMETRY.contains(n)).collect();
    if numbers.is_empty() {
        return None;
    }
    Some(format!(
        "the template still's colour description (Radiometry) is Resolve's second form (fields {}), and which file \
         property makes Resolve write that form is not established",
        numbers.iter().map(|n| format!("#{n}")).collect::<Vec<_>>().join(", ")
    ))
}

/// Why a new still of `file_kind` is not verified for want of evidence of its colour
/// description, or None.
pub fn still_form_evidence(file_kind: &Kind, stills: &[(&ClipRows, Option<&Facts>)]) -> Option<String> {
    let look = file_kind.look.clone().filter(|l| !l.is_empty()).unwrap_or_else(|| vec!["-".into()]);
    let mut same = Vec::new();
    for (rows, facts) in stills {
        let Some(facts) = facts else { continue };
        let Ok(other) = kind_of_facts(facts) else { continue };
        let other_look = other.look.clone().filter(|l| !l.is_empty()).unwrap_or_else(|| vec!["-".into()]);
        if other.media == "still" && other_look[0] == look[0] {
            same.push(*rows);
        }
    }
    if same.is_empty() {
        return Some(format!(
            "no still of the seed whose file Splice could measure has this pixel format ({}), so which of Resolve's two \
             colour descriptions the new still gets is not shown",
            look[0]
        ));
    }
    if same.iter().any(|r| still_radiometry_variant(r).is_some()) {
        return Some(format!(
            "the seed holds stills of this pixel format ({}) in both of Resolve's colour descriptions, so which one the \
             new still gets is not shown",
            look[0]
        ));
    }
    None
}

fn template_mismatch(template: &Template, placement: &Placement) -> Option<String> {
    let tf = template.facts?;
    let own = (|| {
        let kind = kind_of_facts(tf)?;
        let derived = Derived::new(tf, &kind, placement)?;
        let taken = HashSet::new();
        let mut fresh = super::uuid4;
        let mut w = ClipWriter::new(tf, template.rows, placement, &derived, &taken, &mut fresh, true)?;
        w.build()
    })();
    match own {
        Err(e) => Some(format!(
            "the template's facts are not trusted: authoring the template from them is refused ({})",
            e.message
        )),
        Ok(own) => compare_clip(template.rows, &ClipRows::from_tables(&own))
            .map(|first| format!("the template's facts are not trusted: authored from them it differs in {first}")),
    }
}

fn kd_tree(blob: &[u8], what: &str) -> Result<String, CodecError> {
    let entries = kd_decode(blob, what)?;
    let mut out = Vec::new();
    for e in entries {
        let value = match &e.value {
            Kd::Bytes(Some(b)) if b.len() >= 4 && b[..4] == [0, 0, 0, 1] => kd_tree(b, what)?,
            v => format!("{v:?}"),
        };
        out.push(format!("[{:?},{},{},{}]", e.key, e.vtype, e.null, value));
    }
    Ok(format!("[{}]", out.join(",")))
}

/// The first derived field in which two clips' rows differ, decoded, or None.
pub fn compare_clip(expected: &ClipRows, got: &ClipRows) -> Option<String> {
    let clip_part = |c: &ClipRows, row: Option<&Row>| -> Result<String, ()> {
        let row = row.ok_or(())?;
        let _ = c;
        let blob = rows::blob(row, "Clip").ok_or(())?;
        let fields = pb_decode(&unwrap(blob, "Clip").map_err(|_| ())?, "Clip").map_err(|_| ())?;
        Ok(format!("{:?}", fields.into_iter().filter(|f| !CLIP_PROJECT_LOCAL.contains(&f.0)).collect::<Vec<_>>()))
    };
    let kd_part = |row: Option<&Row>, col: &str| -> Result<String, ()> {
        let blob = rows::blob(row.ok_or(())?, col).ok_or(())?;
        kd_tree(blob, col).map_err(|_| ())
    };
    let still = clip_name(expected)
        .map(|(_, n)| STILL_EXTENSIONS.contains(&n.rsplit('.').next().unwrap_or("").to_lowercase().as_str()))
        .unwrap_or(false);
    type Read<'r> = Box<dyn Fn(&ClipRows) -> Result<String, ()> + 'r>;
    let mut pairs: Vec<(String, Read)> =
        vec![("Sm2MpMedia.Name".into(), Box::new(|c: &ClipRows| Ok(format!("{:?}", rows::get(&c.media, "Name")))))];
    if expected.video.is_some() {
        pairs.push(("BtVideoInfo.Clip".into(), Box::new(move |c: &ClipRows| clip_part(c, c.video.as_ref()))));
        pairs.push((
            "BtVideoInfo.Time".into(),
            Box::new(move |c: &ClipRows| {
                let blob = rows::blob(c.video.as_ref().ok_or(())?, "Time").ok_or(())?;
                let entries = kd_decode(blob, "Time").map_err(|_| ())?;
                Ok(format!(
                    "{:?}",
                    entries.into_iter().filter(|e| !(still && e.key == "FrameRate")).collect::<Vec<_>>()
                ))
            }),
        ));
        pairs
            .push(("BtVideoInfo.Geometry".into(), Box::new(move |c: &ClipRows| kd_part(c.video.as_ref(), "Geometry"))));
    }
    for i in 0..expected.audio.len() {
        pairs.push((format!("BtAudioInfo[{i}].Clip"), Box::new(move |c: &ClipRows| clip_part(c, c.audio.get(i)))));
        pairs.push((
            format!("BtAudioInfo[{i}].TracksBA"),
            Box::new(move |c: &ClipRows| kd_part(c.audio.get(i), "TracksBA")),
        ));
    }
    for (name, read) in pairs {
        match (read(expected), read(got)) {
            (Ok(a), Ok(b)) if a == b => continue,
            _ => return Some(name),
        }
    }
    None
}

struct ClipWriter<'a> {
    facts: &'a Facts,
    tpl: &'a ClipRows,
    placement: &'a Placement,
    d: &'a Derived,
    notes: Vec<String>,
    template_ids: HashSet<String>,
    keep_ids: bool,
    ids: Ids<'a>,
    media_id: String,
    video_id: Option<String>,
    audio_ids: Vec<String>,
}

impl<'a> ClipWriter<'a> {
    fn new(
        facts: &'a Facts,
        tpl: &'a ClipRows,
        placement: &'a Placement,
        d: &'a Derived,
        taken: &'a HashSet<String>,
        new_id: &'a mut dyn FnMut() -> String,
        keep_ids: bool,
    ) -> MResult<ClipWriter<'a>> {
        let template_ids = tpl.ids();
        let mut ids = Ids {
            taken,
            template: if keep_ids { HashSet::new() } else { template_ids.clone() },
            new_id,
            made: HashSet::new(),
        };
        let media_id = if keep_ids { tpl.media_id() } else { ids.next()? };
        let video_id = match &tpl.video {
            Some(v) => Some(if keep_ids { rows::pystr(rows::get(v, "BtVideoInfo_id")) } else { ids.next()? }),
            None => None,
        };
        let mut audio_ids = Vec::new();
        for a in &tpl.audio {
            audio_ids.push(if keep_ids { rows::pystr(rows::get(a, "BtAudioInfo_id")) } else { ids.next()? });
        }
        if audio_ids.len() != d.audio.len() {
            return Err(refuse(
                "kind_mismatch",
                format!("the template has {} audio streams, the file {}", audio_ids.len(), d.audio.len()),
                "give a template of the same kind",
            ));
        }
        Ok(ClipWriter {
            facts,
            tpl,
            placement,
            d,
            notes: Vec::new(),
            template_ids,
            keep_ids,
            ids,
            media_id,
            video_id,
            audio_ids,
        })
    }

    fn fresh(&mut self, entries: &mut [Entry], what: &str) -> MResult<()> {
        let Some(i) = kd_get(entries, "UniqueId")? else { return Err(bad_tpl(format!("{what} has no UniqueId"))) };
        let Kd::Str(Some(old)) = &entries[i].value else { return Err(bad_tpl(format!("{what} has no UniqueId"))) };
        self.template_ids.insert(old.clone());
        if !self.keep_ids {
            entries[i].value = Kd::Str(Some(self.ids.next()?));
        }
        Ok(())
    }

    fn clip(&mut self, blob: &[u8], what: &str, video: bool, audio: Option<usize>) -> MResult<Vec<u8>> {
        let mut err: Option<MediaPoolError> = None;
        let mut notes = Vec::new();
        let mut template_ids = Vec::new();
        let mut new_ids: Vec<String> = Vec::new();
        // Ids are drawn inside the edit; draw one ahead (only used for field 7).
        let fresh7 = if video && !self.keep_ids { Some(self.ids.next()?) } else { None };
        if let Some(id) = &fresh7 {
            new_ids.push(id.clone());
        }
        let d = self.d;
        let out = edit_message(blob, what, |fields| {
            let numbers: Vec<u64> = fields.iter().map(|f| f.0).collect();
            let unknown: BTreeSet<u64> = numbers.iter().copied().filter(|n| clip_wire(*n).is_none()).collect();
            let unique: HashSet<u64> = numbers.iter().copied().collect();
            if !unknown.is_empty() || unique.len() != numbers.len() {
                err = Some(bad_tpl(format!("{what} holds fields this writer does not know or repeats: {:?}", unknown)));
                return Ok(());
            }
            if fields.iter().any(|f| clip_wire(f.0) != Some(f.1)) {
                err = Some(bad_tpl(format!("{what} has a field of an unexpected wire type")));
                return Ok(());
            }
            for number in CLIP_PROJECT_LOCAL {
                if pb_remove(fields, number) > 0 {
                    notes.push(format!("{what} field {number} (project-local) left out, as on a fresh import"));
                }
            }
            for f in fields.iter_mut() {
                match f.0 {
                    1 => f.2 = Pb::Bytes(d.folder.as_bytes().to_vec()),
                    2 | 6 => f.2 = Pb::Bytes(d.name.as_bytes().to_vec()),
                    3 => f.2 = Pb::Bytes(d.mtime_text.as_bytes().to_vec()),
                    5 => {
                        if video {
                            let Some(tag) = &d.codec_tag else {
                                err = Some(bad_tpl(format!("{what} has a codec field but the file has no codec tag")));
                                return Ok(());
                            };
                            f.2 = Pb::Bytes(tag.as_bytes().to_vec());
                        } else {
                            f.2 = Pb::Bytes(d.audio[audio.unwrap_or(0)].codec.as_bytes().to_vec());
                        }
                    }
                    7 => {
                        if !video {
                            err = Some(bad_tpl(format!("{what}: an audio Clip with field 7")));
                            return Ok(());
                        }
                        template_ids.push(String::from_utf8_lossy(f.2.bytes().unwrap_or_default()).into_owned());
                        if let Some(id) = &fresh7 {
                            f.2 = Pb::Bytes(id.as_bytes().to_vec());
                        }
                    }
                    13 => f.2 = Pb::Int(d.created_us as u64),
                    _ => {}
                }
            }
            for number in [1, 2, 3, 13] {
                pb_get(fields, number, what)?;
            }
            Ok(())
        });
        if let Some(e) = err {
            return Err(e);
        }
        let out = out?;
        self.notes.extend(notes);
        self.template_ids.extend(template_ids);
        Ok(out)
    }

    fn video(&mut self) -> MResult<Row> {
        let tpl = self.tpl.video.as_ref().expect("video template");
        let mut row = tpl.clone();
        row.insert("BtVideoInfo_id".into(), rows::t(self.video_id.clone().unwrap_or_default()));
        row.insert("Sm2MpMedia_id".into(), rows::t(self.media_id.clone()));
        row.insert("MediaMetadata".into(), Value::Null);
        row.insert(
            "Clip".into(),
            Value::Blob(self.clip(need_blob(tpl, "Clip", "BtVideoInfo.Clip")?, "BtVideoInfo.Clip", true, None)?),
        );
        let mut time = kd_decode(need_blob(tpl, "Time", "Time")?, "Time")?;
        closed(&time, &TIME_KEYS, "Time")?;
        self.fresh(&mut time, "Time")?;
        if kd_get(&time, "Timecode")?.is_some() {
            let Some(tc) = &self.d.timecode else {
                return Err(refuse("kind_mismatch", "the template has a timecode, the file none", ""));
            };
            kd_set(&mut time, "Timecode", Kd::Str(Some(tc.clone())), "Time")?;
        }
        match kd_value_of(&time, "StartFrame")? {
            Some(v) if kd_is_int(v) == Some(0) => {}
            _ => return Err(bad_tpl("Time.StartFrame is not 0")),
        }
        kd_set(&mut time, "NumFrames", Kd::Int(self.d.frames.unwrap_or(0)), "Time")?;
        kd_set(&mut time, "FrameRate", Kd::Bytes(Some(rate_bytes(self.d.rate.expect("rate")))), "Time")?;
        row.insert("Time".into(), Value::Blob(codec::kd_encode(&time)?));
        let mut geometry = kd_decode(need_blob(tpl, "Geometry", "Geometry")?, "Geometry")?;
        closed(&geometry, &GEOMETRY_KEYS, "Geometry")?;
        self.fresh(&mut geometry, "Geometry")?;
        let (w, h) = self.d.resolution.expect("resolution");
        let mut res = Vec::new();
        for v in [0u32, w as u32, 0, h as u32] {
            res.extend(v.to_be_bytes());
        }
        kd_set(&mut geometry, "Resolution", Kd::Bytes(Some(res)), "Geometry")?;
        kd_set(&mut geometry, "FrameSize", Kd::Int(self.d.frame_size.unwrap_or(0)), "Geometry")?;
        row.insert("Geometry".into(), Value::Blob(codec::kd_encode(&geometry)?));
        let mut proxy = kd_decode(need_blob(tpl, "Proxy", "Proxy")?, "Proxy")?;
        closed(&proxy, &PROXY_KEYS, "Proxy")?;
        self.fresh(&mut proxy, "Proxy")?;
        row.insert("Proxy".into(), Value::Blob(codec::kd_encode(&proxy)?));
        let mut meta = kd_decode(need_blob(tpl, "VideoMetadata", "VideoMetadata")?, "VideoMetadata")?;
        closed(&meta, &VIDEO_METADATA_KEYS, "VideoMetadata")?;
        self.fresh(&mut meta, "VideoMetadata")?;
        if kd_get(&meta, "ActualReelNumber")?.is_some() {
            return Err(refuse(
                "cannot_derive",
                "the template stores a reel number, and no rule for it is proven",
                "import the file in Resolve by hand",
            ));
        }
        row.insert("VideoMetadata".into(), Value::Blob(codec::kd_encode(&meta)?));
        Ok(row)
    }

    fn audio(&mut self, index: usize) -> MResult<Row> {
        let tpl = &self.tpl.audio[index];
        let mut row = tpl.clone();
        row.insert("BtAudioInfo_id".into(), rows::t(self.audio_ids[index].clone()));
        row.insert("Sm2MpMedia_id".into(), rows::t(self.media_id.clone()));
        row.insert("MediaMetadata".into(), Value::Null);
        let what = format!("BtAudioInfo[{index}].Clip");
        row.insert("Clip".into(), Value::Blob(self.clip(need_blob(tpl, "Clip", &what)?, &what, false, Some(index))?));
        let mut tracks = kd_decode(need_blob(tpl, "TracksBA", "TracksBA")?, "TracksBA")?;
        let inner = match (tracks.len(), tracks.first().map(|e| (&e.key, &e.value))) {
            (1, Some((k, Kd::Bytes(Some(b))))) if k == "0" => b.clone(),
            _ => return Err(bad_tpl("TracksBA does not hold one track")),
        };
        let mut t = kd_decode(&inner, "TracksBA track")?;
        closed(&t, &TRACK_KEYS, "TracksBA track")?;
        self.fresh(&mut t, "TracksBA track")?;
        let info = &self.d.audio[index];
        kd_set(&mut t, "StartTime", Kd::Double(self.d.start), "TracksBA track")?;
        kd_set(&mut t, "SampleRate", Kd::Int(info.sample_rate), "TracksBA track")?;
        kd_set(&mut t, "NumChannels", Kd::Int(info.channels), "TracksBA track")?;
        kd_set(&mut t, "Duration", Kd::Int(info.samples), "TracksBA track")?;
        kd_set(&mut t, "CodecName", Kd::Str(Some(info.codec.into())), "TracksBA track")?;
        kd_set(&mut t, "BitDepth", Kd::Int(info.bit_depth), "TracksBA track")?;
        let layout = kd_get(&t, "ChannelLayout")?;
        if layout.is_none() != info.layout.is_none() {
            return Err(refuse("kind_mismatch", "the template's channel layout differs", ""));
        }
        if let (Some(i), Some(l)) = (layout, info.layout) {
            t[i].value = Kd::Int(l);
        }
        tracks[0].value = Kd::Bytes(Some(codec::kd_encode(&t)?));
        row.insert("TracksBA".into(), Value::Blob(codec::kd_encode(&tracks)?));
        Ok(row)
    }

    fn extents(&self, blob: &[u8]) -> MResult<Vec<u8>> {
        let mut entries = kd_decode(blob, "the clip's audio extents")?;
        let keys: Vec<String> = entries.iter().map(|e| e.key.clone()).collect();
        if keys != (0..self.d.audio.len()).map(|i| i.to_string()).collect::<Vec<_>>() {
            return Err(bad_tpl("the clip's audio extents do not list its audio streams in order"));
        }
        for (i, entry) in entries.iter_mut().enumerate() {
            let info = &self.d.audio[i];
            let old_ref = rows::get(&self.tpl.audio[i], "BtAudioInfo_id").clone();
            let Kd::Bytes(Some(inner)) = &entry.value else {
                return Err(unguarded("CodecError: the clip's audio extents is not a keyed dict"));
            };
            let mut t = kd_decode(inner, "the clip's audio extents")?;
            closed(&t, &EXTENTS_KEYS, "the clip's audio extents")?;
            let mut ext = self.d.start.to_le_bytes().to_vec();
            ext.extend(info.extent.to_le_bytes());
            kd_set(&mut t, "MediaExtents", Kd::Bytes(Some(ext)), "extents")?;
            kd_set(&mut t, "CodecName", Kd::Str(Some(info.codec.into())), "extents")?;
            if kd_get(&t, "BitDepth")?.is_some() {
                kd_set(&mut t, "BitDepth", Kd::Int(info.bit_depth), "extents")?;
            }
            if kd_get(&t, "SampleRate")?.is_some() {
                kd_set(&mut t, "SampleRate", Kd::Int(info.sample_rate), "extents")?;
            }
            let Some(vi) = kd_get(&t, "ChannelVecBA")? else {
                return Err(bad_tpl("the clip's audio extents have no ChannelVecBA"));
            };
            let Kd::Bytes(Some(vec_blob)) = &t[vi].value else {
                return Err(unguarded("CodecError: ChannelVecBA is not a keyed dict"));
            };
            let mut c = kd_decode(vec_blob, "ChannelVecBA")?;
            let mut have: Vec<String> = c.iter().map(|e| e.key.clone()).collect();
            have.sort();
            let mut want: Vec<String> = (0..info.channels).map(|n| n.to_string()).collect();
            want.sort();
            if have != want {
                return Err(bad_tpl("ChannelVecBA does not list the stream's channels"));
            }
            for ch in c.iter_mut() {
                let n: i64 = ch.key.parse().unwrap_or(-1);
                let Kd::Bytes(Some(rb)) = &ch.value else {
                    return Err(unguarded("CodecError: ChannelVecBA entry is not a keyed dict"));
                };
                let mut r = kd_decode(rb, "ChannelVecBA entry")?;
                let Some(mi) = kd_get(&r, "MediaRef")? else {
                    return Err(bad_tpl("a ChannelVecBA entry does not name its audio info"));
                };
                if !matches!((&r[mi].value, &old_ref), (Kd::Str(Some(a)), Value::Text(b)) if a == b) {
                    return Err(bad_tpl("a ChannelVecBA entry does not name its audio info"));
                }
                r[mi].value = Kd::Str(Some(self.audio_ids[i].clone()));
                let idx = kd_get(&r, "ChannelIdx")?;
                if idx.is_none() != (n == 0) || idx.is_some_and(|x| kd_is_int(&r[x].value) != Some(n as i128)) {
                    return Err(bad_tpl("a ChannelVecBA entry has an unexpected ChannelIdx"));
                }
                if r.iter().any(|e| e.key != "MediaRef" && e.key != "ChannelIdx") {
                    return Err(bad_tpl("a ChannelVecBA entry holds keys this writer does not know"));
                }
                ch.value = Kd::Bytes(Some(codec::kd_encode(&r)?));
            }
            t[vi].value = Kd::Bytes(Some(codec::kd_encode(&c)?));
            entry.value = Kd::Bytes(Some(codec::kd_encode(&t)?));
        }
        Ok(codec::kd_encode(&entries)?)
    }

    fn media_level(&self, level: &[u8]) -> MResult<Vec<u8>> {
        let mut w = pb_decode(level, "the clip's media fields")?;
        let allowed: &[u64] = if self.d.audio.is_empty() { &[1] } else { &[1, 5] };
        let numbers: HashSet<u64> = w.iter().map(|f| f.0).collect();
        if !numbers.iter().all(|n| allowed.contains(n)) || numbers.len() != w.len() {
            return Err(bad_tpl("the clip's media fields hold fields this writer does not know"));
        }
        let xi = pb_get(&w, 1, "the clip's media fields")?;
        let mut xf = pb_decode(w[xi].2.bytes().unwrap_or_default(), "the clip's date fields")?;
        let mut sorted: Vec<u64> = xf.iter().map(|f| f.0).collect();
        sorted.sort();
        if sorted != [1, 6] {
            return Err(bad_tpl("the clip's date fields are not the known pair"));
        }
        let di = pb_get(&xf, 1, "the clip's date fields")?;
        let mut df = pb_decode(xf[di].2.bytes().unwrap_or_default(), "the clip's date added")?;
        if df.iter().map(|f| (f.0, f.1)).collect::<Vec<_>>() != [(2, 0)] {
            return Err(bad_tpl("the clip's date added is not one varint"));
        }
        df[0].2 = Pb::Int(zigzag(self.placement.added_at));
        xf[di].2 = Pb::Bytes(pb_encode(&df)?);
        w[xi].2 = Pb::Bytes(pb_encode(&xf)?);
        let extents: Vec<usize> = w.iter().enumerate().filter(|(_, f)| f.0 == 5).map(|(i, _)| i).collect();
        if !self.d.audio.is_empty() {
            if extents.len() != 1 {
                return Err(bad_tpl("the clip has audio but its FieldsBlob lists no audio extents"));
            }
            let e = self.extents(w[extents[0]].2.bytes().unwrap_or_default())?;
            w[extents[0]].2 = Pb::Bytes(e);
        }
        Ok(pb_encode(&w)?)
    }

    fn media_fields(&mut self, blob: &[u8]) -> MResult<Vec<u8>> {
        let mut err = None;
        let mut notes = Vec::new();
        let out = edit_message(blob, "Sm2MpMedia.FieldsBlob", |outer| {
            let first = pb_get(outer, 1, "Sm2MpMedia.FieldsBlob")?;
            let others: Vec<usize> = outer.iter().enumerate().filter(|(_, f)| f.0 != 1).map(|(i, _)| i).collect();
            if self.tpl.is_audio_clip() {
                let ri = pb_get(outer, 2, "Sm2MpMedia.FieldsBlob")?;
                let mut inner = pb_decode(outer[ri].2.bytes().unwrap_or_default(), "the sound clip's frame rate")?;
                if inner.iter().map(|f| (f.0, f.1)).collect::<Vec<_>>() != [(1, 1)] {
                    err = Some(bad_tpl("the sound clip's frame rate field is not one double"));
                    return Ok(());
                }
                inner[0].2 = Pb::Bytes(self.placement.project_rate.f64().to_le_bytes().to_vec());
                outer[ri].2 = Pb::Bytes(pb_encode(&inner)?);
                if others.len() != 1 {
                    err = Some(bad_tpl("a sound clip's FieldsBlob holds fields this writer does not know"));
                    return Ok(());
                }
                match self.media_level(outer[first].2.bytes().unwrap_or_default()) {
                    Ok(l) => outer[first].2 = Pb::Bytes(l),
                    Err(e) => err = Some(e),
                }
                return Ok(());
            }
            if !others.is_empty() {
                let o = &outer[others[0]];
                if others.len() != 1 || o.0 != 2 || !is_relink_history(o.2.bytes()) {
                    err = Some(bad_tpl("a video clip's FieldsBlob holds fields this writer does not know"));
                    return Ok(());
                }
                pb_remove(outer, 2);
                notes.push(
                    "the template's relink history (FieldsBlob field 2) left out, as on a fresh import".to_string(),
                );
            }
            let first = pb_get(outer, 1, "Sm2MpMedia.FieldsBlob")?;
            let mut v = pb_decode(outer[first].2.bytes().unwrap_or_default(), "Sm2MpMedia.FieldsBlob #1")?;
            if pb_remove(&mut v, 3) > 0 {
                notes.push("FieldsBlob #1.#3 (project-local) left out, as on a fresh import".to_string());
            }
            let mut numbers: Vec<u64> = v.iter().map(|f| f.0).collect();
            numbers.sort();
            if numbers != [1, 2] {
                err = Some(bad_tpl("a video clip's FieldsBlob #1 holds fields this writer does not know"));
                return Ok(());
            }
            let li = pb_get(&v, 1, "FieldsBlob #1.#1")?;
            match self.media_level(v[li].2.bytes().unwrap_or_default()) {
                Ok(l) => v[li].2 = Pb::Bytes(l),
                Err(e) => {
                    err = Some(e);
                    return Ok(());
                }
            }
            outer[first].2 = Pb::Bytes(pb_encode(&v)?);
            Ok(())
        });
        if let Some(e) = err {
            return Err(e);
        }
        let out = out?;
        self.notes.extend(notes);
        Ok(out)
    }

    fn media(&mut self) -> MResult<Row> {
        let mut row = self.tpl.media.clone();
        row.insert("Sm2MpMedia_id".into(), rows::t(self.media_id.clone()));
        if !self.keep_ids {
            row.insert("UniqueMediaPoolItemId".into(), rows::t(self.ids.next()?));
        }
        row.insert("Name".into(), rows::t(self.d.name.clone()));
        row.insert("MpFolder".into(), rows::t(self.placement.folder_id.clone()));
        row.insert("Sm2MpFolder_id".into(), rows::t(self.placement.folder_id.clone()));
        row.insert("Video".into(), self.video_id.clone().map_or(Value::Null, Value::Text));
        for c in MEDIA_CLEARED {
            if row.contains_key(c) {
                row.insert(c.into(), Value::Null);
            }
        }
        let fields = self.media_fields(need_blob(&self.tpl.media, "FieldsBlob", "Sm2MpMedia.FieldsBlob")?)?;
        row.insert("FieldsBlob".into(), Value::Blob(fields));
        Ok(row)
    }

    fn metadata(&mut self, tpl: &Row, owner: &str) -> MResult<Row> {
        let Some(map_id) = self.placement.lockable_map_id.clone() else {
            return Err(refuse(
                "cannot_derive",
                "the kind has a metadata blob and the project has no lockable map",
                "",
            ));
        };
        let mut row = tpl.clone();
        if !self.keep_ids {
            row.insert("BtLockableBlob_id".into(), rows::t(self.ids.next()?));
        }
        row.insert("BtLockableBlobMap_id".into(), rows::t(map_id));
        row.insert("BlobOwner".into(), rows::t(owner));
        row.insert("DbSavedTime".into(), Value::Integer(self.placement.saved_age_ms));
        let name = self.facts.name.clone();
        let mut err = None;
        let blob = edit_kd(need_blob(tpl, "FieldsBlob", "the metadata blob")?, "the metadata blob", |entries| {
            if entries.iter().map(|e| e.key.as_str()).collect::<Vec<_>>() != ["BlobData"] {
                err = Some(bad_tpl("the metadata blob is not one BlobData"));
                return Ok(());
            }
            let Kd::Bytes(Some(data)) = &entries[0].value else {
                return Err(CodecError("metadata BlobData is not an enveloped message".into()));
            };
            let edited = edit_message(data, "metadata BlobData", |fields| {
                let hi = pb_get(fields, 2, "metadata BlobData")?;
                let original = fields[hi].2.bytes().unwrap_or_default().to_vec();
                let payload = unwrap(&original, "metadata entries")?;
                let mut listed = pb_decode(&payload, "metadata entries")?;
                for entry in listed.iter_mut() {
                    if entry.0 != 2 || entry.1 != 2 {
                        err = Some(bad_tpl("a metadata entry is not field 2"));
                        return Ok(());
                    }
                    let mut sub = pb_decode(entry.2.bytes().unwrap_or_default(), "metadata entry")?;
                    if sub.iter().map(|f| (f.0, f.1)).collect::<Vec<_>>() != [(1, 0), (2, 2)] {
                        err = Some(bad_tpl("a metadata entry is not a key and a value"));
                        return Ok(());
                    }
                    if sub[0].2.int() == Some(215) {
                        sub[1].2 = Pb::Bytes(name.as_bytes().to_vec());
                    } else if !sub[1].2.bytes().unwrap_or_default().is_empty() {
                        err = Some(refuse(
                            "cannot_derive",
                            format!(
                                "metadata entry {} holds a value in the template and no rule derives it (camera metadata)",
                                sub[0].2.int().unwrap_or(0)
                            ),
                            "import the file in Resolve",
                        ));
                        return Ok(());
                    }
                    entry.2 = Pb::Bytes(pb_encode(&sub)?);
                }
                fields[hi].2 = Pb::Bytes(rewrap(&original, &pb_encode(&listed)?, "metadata entries")?);
                Ok(())
            })?;
            entries[0].value = Kd::Bytes(Some(edited));
            Ok(())
        });
        if let Some(e) = err {
            return Err(e);
        }
        row.insert("FieldsBlob".into(), Value::Blob(blob?));
        Ok(row)
    }

    fn build(&mut self) -> MResult<Tables> {
        let mut out: Tables = vec![("Sm2MpMedia", vec![self.media()?])];
        if self.tpl.video.is_some() {
            out.push(("BtVideoInfo", vec![self.video()?]));
        }
        let mut audio = Vec::new();
        for i in 0..self.tpl.audio.len() {
            audio.push(self.audio(i)?);
        }
        out.push(("BtAudioInfo", audio));
        let links = self
            .tpl
            .audio_links
            .iter()
            .enumerate()
            .map(|(i, l)| {
                let mut r = l.clone();
                r.insert("DbOwner".into(), rows::t(self.media_id.clone()));
                r.insert("DbAssociate".into(), rows::t(self.audio_ids[i].clone()));
                r
            })
            .collect();
        out.push(("BtAudioInfo_Sm2MpMedia", links));
        let mut folder = self.tpl.folder_link.clone();
        folder.insert("DbOwner".into(), rows::t(self.placement.folder_id.clone()));
        folder.insert("DbAssociate".into(), rows::t(self.media_id.clone()));
        folder.insert("DbIndex".into(), Value::Integer(self.placement.folder_index));
        out.push(("Sm2MpFolder_Sm2MpMedia", vec![folder]));
        let owner = self.video_id.clone().unwrap_or_else(|| self.audio_ids[0].clone());
        let mut locks = Vec::new();
        for r in self.tpl.lockables.clone() {
            locks.push(self.metadata(&r, &owner)?);
        }
        out.push(("BtLockableBlob", locks));
        if !self.tpl.presets.is_empty() {
            self.notes.push("the template's pan/tilt/zoom preset left out, as on a fresh import".into());
        }
        let result: Tables = out.into_iter().filter(|(_, r)| !r.is_empty()).collect();
        if !self.keep_ids {
            self.check_no_template_left(&result)?;
        }
        Ok(result)
    }

    fn check_no_template_left(&self, tables: &Tables) -> MResult<()> {
        let mut needles: Vec<(String, String)> = self
            .template_ids
            .iter()
            .filter(|i| !i.is_empty())
            .map(|i| (i.clone(), format!("template id {i}")))
            .collect();
        needles.sort();
        let mut extra = |value: Option<&str>, label: &str| {
            if let Some(v) = value.filter(|v| !v.is_empty())
                && v != self.placement.folder_id
                && Some(v) != self.placement.lockable_map_id.as_deref()
            {
                needles.push((v.to_string(), label.to_string()));
            }
        };
        extra(rows::text(&self.tpl.media, "MpFolder"), "the template's bin id");
        extra(
            self.tpl.lockables.first().and_then(|r| rows::text(r, "BtLockableBlobMap_id")),
            "the template's lockable map id",
        );
        let (folder, name) = clip_name(self.tpl)?;
        for (text, label) in [(folder, "the template's folder"), (name, "the template's file name")] {
            if !text.is_empty() && !self.d.folder.contains(&text) && !self.d.name.contains(&text) {
                needles.push((text, label.into()));
            }
        }
        for (table, table_rows) in tables {
            for row in table_rows {
                for (column, value) in row {
                    let bytes = match value {
                        Value::Text(s) => s.as_bytes().to_vec(),
                        Value::Blob(b) => b.clone(),
                        _ => continue,
                    };
                    if let Some(found) = contains_text(&bytes, &needles)? {
                        return Err(bad_tpl(format!(
                            "{found} is still in the new {table}.{column}: somewhere this writer does not rewrite"
                        )));
                    }
                }
            }
        }
        Ok(())
    }
}

fn is_relink_history(value: Option<&[u8]>) -> bool {
    let Some(v) = value else { return false };
    match kd_decode(v, "relink history") {
        Ok(entries) => {
            entries.iter().all(|e| ["VIDEO_INFO", "AUDIO_INFO_VEC", "AUDIO_TRACKS_EXTENTS"].contains(&e.key.as_str()))
        }
        Err(_) => false,
    }
}

/// The project's frame rate from `SM_Config` `SetupBA` field 69 (text such as `29.97`).
pub fn project_frame_rate(config_rows: &[Row]) -> Option<Frac> {
    if config_rows.len() != 1 {
        return None;
    }
    let blob = rows::blob(&config_rows[0], "FieldsBlob")?;
    let setup = blobs::keyed_dict(blob).ok()?;
    let Some(Kd::Bytes(Some(setup))) = setup.get("SetupBA") else { return None };
    let fields = blobs::protobuf(&unwrap(setup, "SetupBA").ok()?).ok()?;
    let texts: Vec<&[u8]> = fields.iter().filter(|f| f.0 == 69).filter_map(|f| f.2.bytes()).collect();
    if texts.len() != 1 {
        return None;
    }
    let text = std::str::from_utf8(texts[0]).ok()?;
    let (whole, frac) = text.split_once('.').map_or((text, None), |(a, b)| (a, Some(b)));
    if !digits(whole, 1, 3) || frac.is_some_and(|f| !digits(f, 1, 6)) {
        return None;
    }
    let scale = 10i128.pow(frac.map_or(0, |f| f.len()) as u32);
    let value = Frac::new(format!("{whole}{}", frac.unwrap_or("")).parse::<i128>().ok()?, scale);
    let nearest = standard_rates().into_iter().min_by(|a, b| value.minus(*a).abs().cmp(&value.minus(*b).abs()))?;
    if value.minus(nearest).abs() <= nearest.over(Frac::int(1000)) { Some(nearest) } else { None }
}

/// The local wall clock of a UNIX time, from the time zone data (`time.localtime`).
pub fn civil_of(seconds: i64, offset: i64) -> Civil {
    let t = seconds + offset;
    let (y, m, d) = civil_from_days(t.div_euclid(86400));
    let s = t.rem_euclid(86400);
    (y, m, d, s / 3600, s / 60 % 60, s % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timecodes_and_times() {
        let ntsc = Frac::new(30000, 1001);
        assert_eq!(timecode_frames("01:00:00:00", ntsc), Ok(108000));
        assert_eq!(timecode_frames("01:00:00;00", ntsc), Ok(107892));
        assert_eq!(timecode_frames("00:00:00:00", Frac::int(25)), Ok(0));
        assert!(timecode_frames("00:01:00;00", ntsc).is_err());
        assert_eq!(local_time(Some("Fri Mar 13 04:05:06 2026")), Ok((2026, 3, 13, 4, 5, 6)));
        assert_eq!(local_time(Some("Fri Mar  6 04:05:06 2026")), Ok((2026, 3, 6, 4, 5, 6)));
        assert!(local_time(Some("Thu Mar 13 04:05:06 2026")).is_err());
        assert_eq!(qt_local_time((2026, 3, 6, 4, 5, 6)).unwrap(), "Fri Mar  6 04:05:06 2026");
        assert_eq!(parse_iso("2026-01-02T03:04:05.000000Z"), Some(Ok(1_767_323_045_000_000_000)));
        assert!(check_path("E:\\Show\\a.wav").is_ok());
        assert!(check_path("E:\\a.wav").is_err());
        assert!(check_path("/a/../b.wav").is_err());
    }
}
