//! Write Splice timelines into a copy of a Resolve project, the seed (`resolve/writer.py`).
//!
//! The writer works on a private copy of a project Resolve saved: everything Splice does not
//! author is carried over row for row, unchanged. For each timeline it compares Splice's clips
//! with the seed's items (by the Resolve item id the reader kept) and changes only what was
//! edited: a trim or move updates `Start`, `Duration` and `In`; a deleted clip's item is removed;
//! a new clip becomes a new item ([`super::items`]), its media from the pool or authored from the
//! file's facts ([`super::mediapool`]); links, a disabled picture, a sound clip's volume and a
//! track's lock and on/off state are written where the bytes are proven. Everything else is
//! reported per clip and never dropped silently. The written copy is then read back with
//! Splice's own reader and compared with what was meant ([`super::save`]).

#![allow(clippy::type_complexity)]

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use rusqlite::Connection;
use serde_json::{Map, Value as Json};

use super::blobs;
use super::codec;
use super::effects;
use super::importer::{self, Model};
use super::items::{self, MediaView};
use super::json::{self, same, truthy};
use super::mediapool::{self, AuthoredClip, ClipRows, Facts, Kind, MediaPoolError};
use super::rows::{self, Frac, Row, Value};

pub const SUPPORTED_VERSIONS: [i64; 1] = [17];
const RESOLVE_TRIGGERS: [(&str, &str); 2] = [
    (
        "Delete_BtVideoInfo_trigger",
        "CREATE TRIGGER Delete_BtVideoInfo_trigger AFTER DELETE ON BtVideoInfo BEGIN DELETE FROM BtLockableBlob WHERE \
         1 = (SELECT Enable FROM TriggerControl WHERE Name = 'master_trigger') AND BlobOwner = OLD.BtVideoInfo_id; END",
    ),
    (
        "Delete_BtAudioInfo_trigger",
        "CREATE TRIGGER Delete_BtAudioInfo_trigger AFTER DELETE ON BtAudioInfo BEGIN DELETE FROM BtLockableBlob WHERE \
         1 = (SELECT Enable FROM TriggerControl WHERE Name = 'master_trigger') AND BlobOwner = OLD.BtAudioInfo_id; END",
    ),
];
pub const MAX_CLIPS: usize = 20_000;
pub const EXACT: &str = "written";
pub const OPT_IN: &str = "opt-in";
pub const NOT_WRITTEN: &str = "not written";
const TRACK_LOCKED: i64 = 0x1;
const TRACK_OFF: i64 = 0x2;
const CLIP_OFF: i64 = 0x2;
const EPSILON: f64 = 1e-4;

/// Project fields and what the writer does with them.
pub const PROJECT_FIELDS: [(&str, &str); 34] = [
    ("name", "written"),
    ("clips", "written"),
    ("media", "written"),
    ("startTimecode", "written"),
    ("trackNames", "written"),
    ("trackCounts", "written"),
    ("trackState", "written"),
    ("trackMix", "written"),
    ("fps", "written"),
    ("frameRate", "written"),
    ("width", "reported"),
    ("height", "reported"),
    ("markers", "reported"),
    ("captions", "reported"),
    ("captionStyle", "reported"),
    ("dropFrame", "reported"),
    ("marks", "reported"),
    ("duration", "derived"),
    ("startFrame", "derived"),
    ("resolveSource", "meta"),
    ("resolveTimeline", "meta"),
    ("resolveTimelineIds", "meta"),
    ("resolveTimelines", "meta"),
    ("resolveTrackFlags", "meta"),
    ("compatibilityWarnings", "meta"),
    ("compatibilityDetails", "meta"),
    ("premiereSequences", "meta"),
    ("bins", "meta"),
    ("id", "meta"),
    ("version", "meta"),
    ("savedAt", "meta"),
    ("revision", "meta"),
    ("masterFx", "reported"),
    ("trackCounts", "written"),
];

/// Clip fields and what the writer does with them.
pub const CLIP_FIELDS: [&str; 56] = [
    "id",
    "type",
    "track",
    "start",
    "duration",
    "in",
    "mediaId",
    "linkGroup",
    "enabled",
    "volume",
    "transform",
    "transition",
    "transitionDuration",
    "transitionBefore",
    "transitionMatchName",
    "speed",
    "reverse",
    "keyframes",
    "color",
    "opacity",
    "fadeIn",
    "transitionClock",
    "fadeClock",
    "pictureDip",
    "fadeOut",
    "pan",
    "title",
    "titleStyle",
    "text",
    "audioFx",
    "audioTransition",
    "channelMap",
    "rawSettings",
    "markers",
    "embeddedAudio",
    "audioStream",
    "nestedSequence",
    "multicamAngle",
    "multicamAudioAngle",
    "colorLabel",
    "effects",
    "nativeTimeRemap",
    "nativeUnsupported",
    "resolveItemId",
    "resolveFrames",
    "resolveFlags",
    "resolveLut",
    "resolveLutLoaded",
    "resolveTransitionId",
    "premiereTrack",
    "premiereIndex",
    "premiereId",
    "nativeId",
    "locked",
    "selected",
    "resolveTrackFlags",
];

const COLOR_FIELDS: [(&str, f64); 6] = [
    ("brightness", 100.0),
    ("contrast", 100.0),
    ("saturation", 100.0),
    ("exposure", 0.0),
    ("temperature", 0.0),
    ("tint", 0.0),
];
const TRANSFORM_FIELDS: [(&str, f64); 4] = [("x", 0.0), ("y", 0.0), ("scale", 100.0), ("rotation", 0.0)];

fn default_of(field: &str) -> Option<Json> {
    Some(match field {
        "speed" => Json::from(1),
        "reverse" => Json::Bool(false),
        "opacity" => Json::from(100),
        "fadeIn" | "fadeOut" | "pan" | "audioStream" => Json::from(0),
        "title" | "colorLabel" => Json::from(""),
        "markers" => Json::Array(vec![]),
        "keyframes" | "color" => Json::Object(Map::new()),
        "nativeTimeRemap" | "titleStyle" | "text" | "embeddedAudio" | "nestedSequence" | "multicamAngle"
        | "multicamAudioAngle" | "effects" | "rawSettings" => Json::Null,
        _ => return None,
    })
}

/// A colour setting's name in a report.
fn in_words(key: &str) -> &str {
    if key == splice_model::grade::REFERENCE_KEYS { "keyframes of the tone" } else { key }
}

fn effect_line(label: &str) -> &'static str {
    match label {
        "crop" => "Crop (Resolve sizing crops are not written)",
        "masks" => "Masks (Resolve power windows are not written)",
        "chroma key" => "Chroma keys (the Resolve keyer is not written)",
        "blend" => "Blend modes (Resolve composite modes are not written)",
        "stabilization" => "Stabilization (Resolve stabilizes from its own analysis: stabilize the clip there)",
        "speed ramp" => "Speed ramps (time remapping)",
        _ => "Splice clip effects",
    }
}

/// Why the project cannot be written as asked; nothing was placed. `class` names the
/// reference's exception (`WriteError`, `PlaceError`, `ResolveError`, `MediaPoolError`,
/// `ValueError`, `OSError`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SaveError {
    /// The reference's exception class.
    pub class: &'static str,
    /// Message.
    pub message: String,
    /// A media-pool refusal's code.
    pub code: Option<String>,
}

impl std::fmt::Display for SaveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl SaveError {
    /// A `WriteError`.
    pub fn write(m: impl Into<String>) -> SaveError {
        SaveError { class: "WriteError", message: m.into(), code: None }
    }

    /// A `PlaceError`.
    pub fn place(m: impl Into<String>) -> SaveError {
        SaveError { class: "PlaceError", message: m.into(), code: None }
    }

    /// A `ResolveError`.
    pub fn resolve(m: impl Into<String>) -> SaveError {
        SaveError { class: "ResolveError", message: m.into(), code: None }
    }

    /// A `ValueError`.
    pub fn value(m: impl Into<String>) -> SaveError {
        SaveError { class: "ValueError", message: m.into(), code: None }
    }

    /// An `OSError`.
    pub fn os(e: &std::io::Error) -> SaveError {
        SaveError { class: "OSError", message: strerror(e), code: None }
    }
}

impl From<crate::Error> for SaveError {
    fn from(e: crate::Error) -> SaveError {
        SaveError::resolve(e.message)
    }
}

impl From<MediaPoolError> for SaveError {
    fn from(e: MediaPoolError) -> SaveError {
        SaveError { class: "MediaPoolError", message: e.message, code: Some(e.code) }
    }
}

impl From<rusqlite::Error> for SaveError {
    fn from(e: rusqlite::Error) -> SaveError {
        SaveError { class: "DatabaseError", message: e.to_string(), code: None }
    }
}

/// An OS error's text without Rust's ` (os error N)` suffix.
pub fn strerror(e: &std::io::Error) -> String {
    let text = e.to_string();
    match text.find(" (os error ") {
        Some(i) => text[..i].to_string(),
        None => text,
    }
}

/// Result alias.
pub type SResult<T> = Result<T, SaveError>;

fn q(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

// --------------------------------------------------------------------------- the report

/// What is written exactly, written only with an opt-in, and not written: one line per kind of
/// thing with a count and up to five places.
#[derive(Debug, Default)]
pub struct Report {
    entries: HashMap<(String, String), Vec<String>>,
    order: Vec<(String, String)>,
    /// Opt-ins that would write more.
    pub needs: BTreeSet<String>,
    /// Notes.
    pub notes: Vec<String>,
    /// The clips whose hidden parts (a face, a number plate) show in Resolve.
    pub uncovered: Vec<String>,
}

impl Report {
    /// Add a line (and a place).
    pub fn add(&mut self, status: &str, what: &str, place: Option<String>, need: Option<&str>) {
        let key = (status.to_string(), what.to_string());
        if !self.entries.contains_key(&key) {
            self.entries.insert(key.clone(), Vec::new());
            self.order.push(key.clone());
        }
        if let Some(p) = place {
            self.entries.get_mut(&key).expect("added").push(p);
        }
        if let Some(n) = need {
            self.needs.insert(n.into());
        }
    }

    pub(crate) fn at(&mut self, status: &str, what: &str, place: impl Into<String>) {
        self.add(status, what, Some(place.into()), None);
    }

    /// The lines.
    pub fn lines(&self) -> Vec<Json> {
        self.order
            .iter()
            .map(|key| {
                let places = &self.entries[key];
                serde_json::json!({
                    "status": key.0, "what": key.1, "count": places.len().max(1),
                    "examples": places.iter().take(5).collect::<Vec<_>>(),
                    "all": places.iter().take(2000).collect::<Vec<_>>(),
                })
            })
            .collect()
    }
}

// --------------------------------------------------------------------------- the seed

fn sql(e: rusqlite::Error) -> SaveError {
    SaveError::write(format!("The seed copy cannot be read ({e})."))
}

/// The staged copy of the seed, open for writing.
pub struct Seed {
    /// Its path.
    pub path: std::path::PathBuf,
    /// The connection.
    pub conn: Connection,
    /// Page size.
    pub page_size: i64,
    /// Text encoding.
    pub encoding: String,
    /// Columns per table, in schema order.
    pub columns: Vec<(String, Vec<String>)>,
    /// The project id.
    pub project_id: String,
    /// `ProjectVersion`.
    pub version: i64,
}

fn read_row(r: &rusqlite::Row, names: &[String]) -> rusqlite::Result<Row> {
    let mut out = Row::new();
    for (i, n) in names.iter().enumerate() {
        out.insert(n.clone(), r.get::<_, Value>(i)?);
    }
    Ok(out)
}

impl Seed {
    /// Open and check the copy.
    pub fn open(path: &Path) -> SResult<Seed> {
        let conn =
            Connection::open(path).map_err(|e| SaveError::write(format!("The seed copy cannot be opened ({e}).")))?;
        conn.execute_batch("PRAGMA trusted_schema = OFF").map_err(sql)?;
        let journal: String = conn.query_row("PRAGMA journal_mode", [], |r| r.get(0)).map_err(sql)?;
        let journal = journal.to_lowercase();
        let page_size: i64 = conn.query_row("PRAGMA page_size", [], |r| r.get(0)).map_err(sql)?;
        let encoding: String = conn.query_row("PRAGMA encoding", [], |r| r.get(0)).map_err(sql)?;
        if journal != "delete" {
            return Err(SaveError::write(format!(
                "The seed is in journal mode “{journal}”, not Resolve's rollback journal."
            )));
        }
        let check = integrity(&conn)?;
        if check != ["ok"] {
            return Err(SaveError::write(
                "The seed project is damaged (SQLite integrity check failed); nothing was written.",
            ));
        }
        let names: Vec<String> = {
            let mut st = conn.prepare("SELECT name FROM sqlite_master WHERE type='table'").map_err(sql)?;
            st.query_map([], |r| r.get(0)).map_err(sql)?.collect::<rusqlite::Result<_>>().map_err(sql)?
        };
        let mut columns = Vec::new();
        for name in names {
            let mut st = conn.prepare(&format!("PRAGMA table_info({})", q(&name))).map_err(sql)?;
            let cols: Vec<String> =
                st.query_map([], |r| r.get(1)).map_err(sql)?.collect::<rusqlite::Result<_>>().map_err(sql)?;
            columns.push((name, cols));
        }
        let triggers: Vec<(String, Option<String>)> = {
            let mut st = conn.prepare("SELECT name, sql FROM sqlite_master WHERE type='trigger'").map_err(sql)?;
            st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                .map_err(sql)?
                .collect::<rusqlite::Result<_>>()
                .map_err(sql)?
        };
        for (name, text) in triggers {
            let text = text.unwrap_or_default().split_whitespace().collect::<Vec<_>>().join(" ");
            if !RESOLVE_TRIGGERS.iter().any(|(n, s)| *n == name && *s == text) {
                return Err(SaveError::write(
                    "The seed holds database triggers Resolve does not create; it was not saved by Resolve.",
                ));
            }
        }
        for table in ["SM_Project", "Sm2TiItem", "Sm2TiItem_Sm2TiTrack", "Sm2TiTrack", "Sm2Sequence", "Sm2Timeline"] {
            if !columns.iter().any(|(n, _)| n == table) {
                return Err(SaveError::write(format!(
                    "The seed has no {table} table, so it is not a Resolve project."
                )));
            }
        }
        let projects: Vec<(Value, Value)> = {
            let mut st = conn.prepare("SELECT SM_Project_id, ProjectVersion FROM SM_Project").map_err(sql)?;
            st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                .map_err(sql)?
                .collect::<rusqlite::Result<_>>()
                .map_err(sql)?
        };
        if projects.len() != 1 {
            return Err(SaveError::write("The seed does not hold exactly one project."));
        }
        let project_id = rows::pystr(&projects[0].0);
        let version = match &projects[0].1 {
            Value::Integer(v) => *v,
            other => {
                return Err(SaveError::write(format!(
                    "Splice writes projects of Resolve 21 (project version 17); this one is version {}. Open it in \
                     Resolve 21, save it, and try again.",
                    rows::pystr(other)
                )));
            }
        };
        if !SUPPORTED_VERSIONS.contains(&version) {
            return Err(SaveError::write(format!(
                "Splice writes projects of Resolve 21 (project version 17); this one is version {version}. Open it in \
                 Resolve 21, save it, and try again."
            )));
        }
        let item_columns = &columns.iter().find(|(n, _)| n == "Sm2TiItem").expect("checked").1;
        if items::ITEM_COLUMNS.iter().any(|c| !item_columns.iter().any(|x| x == c))
            || item_columns.len() != items::ITEM_COLUMNS.len()
        {
            return Err(SaveError::write(
                "The seed's timeline items have other columns than Resolve 21.1 writes; it may come from another \
                 Resolve version.",
            ));
        }
        Ok(Seed { path: path.to_path_buf(), conn, page_size, encoding, columns, project_id, version })
    }

    /// A table's columns.
    pub fn cols(&self, table: &str) -> Option<&Vec<String>> {
        self.columns.iter().find(|(n, _)| n == table).map(|(_, c)| c)
    }

    /// Rows of a table matching a condition.
    pub fn rows(&self, table: &str, cond: &str, args: &[&dyn rusqlite::ToSql]) -> SResult<Vec<Row>> {
        if self.cols(table).is_none() {
            return Ok(Vec::new());
        }
        let mut st = self.conn.prepare(&format!("SELECT * FROM {} WHERE {cond}", q(table))).map_err(sql)?;
        let names: Vec<String> = st.column_names().map(|s| s.to_string()).collect();
        let out =
            st.query_map(args, |r| read_row(r, &names)).map_err(sql)?.collect::<rusqlite::Result<_>>().map_err(sql)?;
        Ok(out)
    }

    /// Every row of a table.
    pub fn all(&self, table: &str) -> SResult<Vec<Row>> {
        self.rows(table, "1", &[])
    }

    /// The row with id `rid`.
    pub fn row(&self, table: &str, rid: &str) -> SResult<Option<Row>> {
        Ok(self.rows(table, &format!("{} = ?", q(&format!("{table}_id"))), &[&rid])?.into_iter().next())
    }

    /// Every id of every table.
    pub fn ids(&self) -> SResult<HashSet<String>> {
        let mut out = HashSet::new();
        for (table, cols) in &self.columns {
            let id = format!("{table}_id");
            if !cols.contains(&id) {
                continue;
            }
            let mut st = self.conn.prepare(&format!("SELECT {} FROM {}", q(&id), q(table))).map_err(sql)?;
            for v in st.query_map([], |r| r.get::<_, Value>(0)).map_err(sql)? {
                let v = v.map_err(sql)?;
                if v != Value::Null {
                    out.insert(rows::pystr(&v));
                }
            }
        }
        Ok(out)
    }

    /// Insert a row (its columns must be the table's).
    pub fn insert(&self, table: &str, row: &Row) -> SResult<()> {
        let Some(cols) = self.cols(table) else {
            return Err(SaveError::write(format!("The seed has no {table} table.")));
        };
        if let Some(unknown) = row.keys().find(|c| !cols.contains(c)) {
            return Err(SaveError::write(format!("The seed's {table} table has no column {unknown}.")));
        }
        let names: Vec<&String> = row.keys().collect();
        let text = format!(
            "INSERT INTO {} ({}) VALUES ({})",
            q(table),
            names.iter().map(|c| q(c)).collect::<Vec<_>>().join(", "),
            names.iter().map(|_| "?").collect::<Vec<_>>().join(", ")
        );
        let values: Vec<&Value> = names.iter().map(|c| &row[*c]).collect();
        self.conn.execute(&text, rusqlite::params_from_iter(values))?;
        Ok(())
    }

    /// Update a row by id.
    pub fn update(&self, table: &str, rid: &str, values: &Row) -> SResult<()> {
        if values.is_empty() {
            return Ok(());
        }
        let text = format!(
            "UPDATE {} SET {} WHERE {} = ?",
            q(table),
            values.keys().map(|c| format!("{} = ?", q(c))).collect::<Vec<_>>().join(", "),
            q(&format!("{table}_id"))
        );
        let mut params: Vec<Value> = values.values().cloned().collect();
        params.push(Value::Text(rid.into()));
        self.conn.execute(&text, rusqlite::params_from_iter(params))?;
        Ok(())
    }
}

/// `PRAGMA integrity_check` rows.
pub fn integrity(conn: &Connection) -> SResult<Vec<String>> {
    let mut st = conn.prepare("PRAGMA integrity_check").map_err(sql)?;
    let out =
        st.query_map([], |r| r.get::<_, String>(0)).map_err(sql)?.collect::<rusqlite::Result<_>>().map_err(sql)?;
    Ok(out)
}

// --------------------------------------------------------------------------- Splice values

fn fraction_of(v: Option<&Json>) -> Option<Frac> {
    let text = match v {
        None | Some(Json::Null) => "None".to_string(),
        Some(v) => json::show(v),
    };
    let (num, den) = text.split_once('/').unwrap_or((&text, ""));
    let num: i128 = num.trim().parse().ok()?;
    let den: i128 = if den.is_empty() { 1 } else { den.trim().parse().ok()? };
    if den == 0 {
        return None;
    }
    let f = Frac::new(num, den);
    if f.n > 0 { Some(f) } else { None }
}

/// The note for times rounded to whole frames.
pub const ROUNDED: &str = "Clip positions between frames rounded to the nearest frame (Resolve stores whole frames)";

fn frames_of(
    seconds: Option<&Json>,
    rate: Frac,
    what: &'static str,
    place: &str,
    rounded: &mut Vec<&'static str>,
) -> SResult<i64> {
    let Some(x) =
        json::number_or_bool(seconds).filter(|x| x.is_finite()).filter(|_| !matches!(seconds, Some(Json::Bool(_))))
    else {
        return Err(SaveError::write(format!("{place}: its {what} is not a number.")));
    };
    let exact = x * rate.n as f64 / rate.d as f64;
    let whole = json::round(exact);
    if (exact - whole as f64).abs() > 1e-3 && !rounded.contains(&what) {
        rounded.push(what);
    }
    Ok(whole)
}

fn seed_frames(row: &Row, column: &str) -> Option<f64> {
    let v = rows::get(row, column);
    if *v == Value::Null {
        return if column == "In" { Some(0.0) } else { None };
    }
    let text = rows::pystr(v);
    match blobs::parse_frames(Some(&text)) {
        Ok((frames, fraction)) => Some(frames as f64 + fraction.unwrap_or(0.0)),
        Err(_) => None,
    }
}

fn whole_frames(row: &Row, column: &str) -> i64 {
    let v = rows::get(row, column);
    if *v == Value::Null {
        return 0;
    }
    blobs::parse_frames(Some(&rows::pystr(v))).map(|(f, _)| f).unwrap_or(0)
}

fn volume_db(percent: f64) -> f64 {
    crate::py::round(20.0 * (percent / 100.0).log10(), 9)
}

fn position_x(percent: f64, width: i64) -> f64 {
    crate::py::round(percent / 100.0 * width as f64, 6) / width as f64
}

struct Imported {
    volume: f64,
    x: f64,
}

fn imported(item: &Row, kind: &str) -> Imported {
    let mut out = Imported { volume: 100.0, x: 0.0 };
    let Some(data) = rows::blob(item, "EffectFiltersBA").filter(|d| !d.is_empty()) else { return out };
    let Ok(payload) = codec::unwrap(data, "EffectFiltersBA") else { return out };
    let Ok(list) = importer::decode_effects(&payload) else { return out };
    for e in list {
        let param = |id: u64| e.params.iter().find(|(k, _)| *k == id).and_then(|(_, v)| *v);
        if kind == "audio"
            && e.kind == Some(effects::AUDIO_VOLUME)
            && let Some(db) = param(effects::VOLUME_DB)
        {
            out.volume = importer::volume_percent(db).0;
        }
        if kind == "video" && e.kind == Some(effects::TRANSFORM) {
            if let Some(x) = param(effects::POSITION_X) {
                out.x = crate::py::round(x * 100.0, 6);
            }
            out.x = out.x.clamp(-100.0, 100.0);
        }
    }
    out
}

// --------------------------------------------------------------------------- one timeline of the seed

/// One timeline of the seed: its sequence, rate, start and tracks.
#[derive(Debug, Clone)]
pub struct Timeline {
    /// Resolve id.
    pub id: String,
    /// Name.
    pub name: String,
    /// Its media pool entry.
    pub media: Option<String>,
    /// Its sequence id.
    pub sequence: String,
    /// The rate.
    pub rate: Frac,
    /// Start in seconds.
    pub start_seconds: f64,
    /// Start in frames.
    pub start: i64,
    /// Video tracks, then audio tracks.
    pub tracks: Vec<(&'static str, Vec<Row>)>,
    /// Items: id, kind, track id, row (in track order).
    pub items: Vec<(String, &'static str, String, Row)>,
    index: HashMap<String, usize>,
    /// Item ids per track in `DbIndex` order.
    pub order: HashMap<String, Vec<String>>,
}

impl Timeline {
    /// Read one timeline of the seed.
    pub fn new(seed: &Seed, entry: &importer::Timeline) -> SResult<Timeline> {
        let name = entry.name.clone();
        let container = entry.container.get("DbId").unwrap_or("").to_string();
        let sequence = entry.sequence.and_then(|s| s.get("DbId")).map(str::to_string);
        let row = match &sequence {
            Some(id) => seed.row("Sm2Sequence", id)?,
            None => None,
        };
        let Some(row) = row else {
            return Err(SaveError::write(format!("The timeline “{name}” has no sequence in the seed.")));
        };
        let unreadable =
            |e: String| SaveError::write(format!("The timeline “{name}” has an unreadable rate or start ({e})."));
        let rate_blob = rows::blob(&row, "FrameRate").ok_or_else(|| unreadable("no frame rate".into()))?;
        let fps = blobs::frame_rate(rate_blob).map_err(|e| unreadable(e.0))?;
        let (n, d) = importer::rational(fps);
        let rate = Frac::new(n as i128, d as i128);
        let ext = rows::blob(&row, "MediaExtents").ok_or_else(|| unreadable("no extents".into()))?;
        let (start_seconds, _length) = blobs::extents(ext).map_err(|e| unreadable(e.0))?;
        let start = json::round(start_seconds * rate.f64());
        let mut video = Vec::new();
        let mut audio = Vec::new();
        for join in seed.rows("Sm2SequenceContainer_Sm2TiTrack", "DbOwner = ? ORDER BY DbIndex", &[&container])? {
            let Some(track) = seed.row("Sm2TiTrack", &rows::pystr(rows::get(&join, "DbAssociate")))? else { continue };
            match rows::text(&join, "DbPropertyName") {
                Some("VideoTrackVec") => video.push(track),
                Some("AudioTrackVec") => audio.push(track),
                _ => {}
            }
        }
        let tracks = vec![("video", video), ("audio", audio)];
        let mut items = Vec::new();
        let mut index = HashMap::new();
        let mut order = HashMap::new();
        for (kind, list) in &tracks {
            for track in list {
                let tid = rows::pystr(rows::get(track, "Sm2TiTrack_id"));
                let links = seed.rows(
                    "Sm2TiItem_Sm2TiTrack",
                    "DbOwner = ? AND DbPropertyName = 'Items' ORDER BY DbIndex",
                    &[&tid],
                )?;
                order.insert(tid.clone(), links.iter().map(|l| rows::pystr(rows::get(l, "DbAssociate"))).collect());
                for link in links {
                    if let Some(item) = seed.row("Sm2TiItem", &rows::pystr(rows::get(&link, "DbAssociate")))? {
                        let id = rows::pystr(rows::get(&item, "Sm2TiItem_id"));
                        match index.get(&id) {
                            Some(&i) => items[i] = (id.clone(), *kind, tid.clone(), item),
                            None => {
                                index.insert(id.clone(), items.len());
                                items.push((id, *kind, tid.clone(), item));
                            }
                        }
                    }
                }
            }
        }
        Ok(Timeline {
            id: entry.id.clone(),
            name,
            media: entry.media.clone(),
            sequence: sequence.unwrap_or_default(),
            rate,
            start_seconds,
            start,
            tracks,
            items,
            index,
            order,
        })
    }

    /// The tracks of a kind.
    pub fn of(&self, kind: &str) -> &[Row] {
        self.tracks.iter().find(|(k, _)| *k == kind).map(|(_, t)| t.as_slice()).unwrap_or(&[])
    }

    /// The id of track `number` (1-based) of a kind.
    pub fn track_id(&self, kind: &str, number: i64) -> Option<String> {
        let list = self.of(kind);
        if number >= 1 && number as usize <= list.len() {
            Some(rows::pystr(rows::get(&list[number as usize - 1], "Sm2TiTrack_id")))
        } else {
            None
        }
    }

    /// Every track id.
    pub fn track_ids(&self) -> Vec<String> {
        self.tracks.iter().flat_map(|(_, l)| l.iter().map(|t| rows::pystr(rows::get(t, "Sm2TiTrack_id")))).collect()
    }

    /// Whether the import reads this track (it takes the first `MAX_TRACKS` of each kind).
    pub fn imported_track(&self, track_id: &str) -> bool {
        self.tracks.iter().any(|(_, list)| {
            list.iter().take(importer::MAX_TRACKS).any(|t| rows::pystr(rows::get(t, "Sm2TiTrack_id")) == track_id)
        })
    }

    /// Whether a transition of this track lies over a cut between two clips (else it fades one).
    fn joins_two(&self, track_id: &str, transition: &Row) -> bool {
        let (Some(s), Some(d)) = (seed_frames(transition, "Start"), seed_frames(transition, "Duration")) else {
            return true;
        };
        let clips: Vec<(f64, f64)> = (self.items.iter())
            .filter(|(_, _, t, row)| t == track_id && rows::text(row, "DbType") != Some(items::TRANSITION))
            .filter_map(|(.., row)| Some((seed_frames(row, "Start")?, seed_frames(row, "Duration")?)))
            .collect();
        clips.iter().any(|(cut, _)| s <= *cut && *cut <= s + d && clips.iter().any(|(at, len)| at + len == *cut))
    }

    /// An item by id.
    pub fn item(&self, id: &str) -> Option<&(String, &'static str, String, Row)> {
        self.index.get(id).map(|&i| &self.items[i])
    }
}

/// A crossfade the writer may add: its track and span.
#[derive(Debug, Clone)]
pub struct Candidate {
    clip: Map<String, Json>,
    track: String,
    s: i64,
    frames: i64,
    name: &'static str,
    /// Start and end frame.
    pub span: (f64, f64),
    place: String,
}

/// The first crossfade of `accepted` that overlaps a kept transition of its track or one of the
/// others starting before it (the earlier one wins), as an index.
pub fn first_overlap(
    accepted: &[(String, (f64, f64))],
    kept_spans: &HashMap<String, Vec<(f64, f64, String)>>,
) -> Option<usize> {
    let mut by: Vec<(String, Vec<(f64, usize)>)> = Vec::new();
    for (n, (track, span)) in accepted.iter().enumerate() {
        match by.iter_mut().find(|(t, _)| t == track) {
            Some(g) => g.1.push((span.0, n)),
            None => by.push((track.clone(), vec![(span.0, n)])),
        }
    }
    for (track, mut group) in by {
        group.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal).then(a.1.cmp(&b.1)));
        let mut end: Option<f64> = None;
        for (_, n) in group {
            let span = accepted[n].1;
            if kept_spans.get(&track).is_some_and(|ks| ks.iter().any(|k| k.0 < span.1 && span.0 < k.1)) {
                return Some(n);
            }
            if end.is_some_and(|e| span.0 < e) {
                return Some(n);
            }
            end = Some(end.map_or(span.1, |e| e.max(span.1)));
        }
    }
    None
}

/// What another piece, or a copy, of an item takes along.
#[derive(Debug, Default)]
struct Carried {
    /// The new item's id.
    item_id: String,
    /// Whether its copy of the grade is written (`None`: there is none).
    grade: Option<bool>,
    /// The same of the Fusion composition.
    composition: Option<bool>,
    /// The new item's own columns, and the other tables' rows.
    columns: Row,
    rows: Vec<(String, Row)>,
}

/// One Splice clip that will be on the timeline.
#[derive(Debug, Clone)]
pub struct Placed {
    /// The clip.
    pub clip: Map<String, Json>,
    /// Its item id.
    pub item_id: String,
    /// `video` or `audio`.
    pub kind: &'static str,
    /// Track id.
    pub track_id: String,
    /// Start (frames from 0).
    pub s: i64,
    /// Duration.
    pub d: i64,
    /// Source in.
    pub i: i64,
    /// Index of its new row in the inserts (a new item).
    pub new: Option<usize>,
    /// What it plays.
    pub view: Option<MediaView>,
    /// Its partners (None: unreadable link data).
    pub partners: Option<Vec<String>>,
    /// Disabled is not written for it.
    pub skip_disabled: bool,
}

/// A transition the written project holds.
#[derive(Debug, Clone)]
pub struct TransitionOut {
    /// Item id.
    pub id: String,
    /// Track id.
    pub track: String,
    /// Start frame.
    pub start: i64,
    /// Length.
    pub duration: i64,
    /// Kept from the seed.
    pub seed: bool,
    /// `PrettyType`.
    pub pretty: Option<String>,
    /// `video` or `audio`.
    pub kind: &'static str,
}

/// What a written item should read back as.
#[derive(Debug, Clone)]
pub struct Expect {
    /// Track id.
    pub track: String,
    /// Start relative to the timeline start.
    pub start: i64,
    /// Duration.
    pub duration: i64,
    /// Source in.
    pub i: i64,
    /// Partners.
    pub partners: Option<BTreeSet<String>>,
    /// Disabled.
    pub disabled: bool,
    /// The media pool entry it points to.
    pub media: Option<Value>,
}

/// One written timeline's expectations.
pub struct Expected {
    /// The seed's timeline.
    pub timeline: Timeline,
    /// Item id -> expectation.
    pub items: Vec<(String, Expect)>,
    /// Transitions.
    pub transitions: Vec<TransitionOut>,
    /// Its start.
    pub start: i64,
    /// Its name.
    pub name: String,
}

/// A step of a save where a test may inject a fault ([`Hooks::at`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// Before the seed is copied into the staging folder (the copy's target).
    CopySeed,
    /// Before the writer applies its changes (the written copy, its connection).
    Apply,
    /// Right after the writer's transaction, before the self-checks.
    AfterApply,
    /// Right before the move into the library (the folder being moved).
    Rename,
}

/// The save's step hook.
pub type AtHook<'h> = &'h (dyn Fn(Step, &Path, Option<&Connection>) -> SResult<()> + Sync);
/// Changes the transitions a timeline writes (and the rows to insert): rate, a fresh id.
pub type TransitionsHook<'h> = &'h (dyn Fn(&mut Vec<TransitionOut>, &mut Vec<(String, Row)>, Frac, String) + Sync);
/// Replaces the overlap check of new crossfades: the call number, the spans, the kept spans.
pub type OverlapHook<'h> =
    &'h (dyn Fn(usize, &[(String, (f64, f64))], &HashMap<String, Vec<(f64, f64, String)>>) -> Option<usize> + Sync);

/// Replaces measuring a new file (`Some` result): the local file, the path Resolve sees.
pub type MeasureHook<'h> = &'h (dyn Fn(&Path, &str) -> Option<mediapool::MResult<Facts>> + Sync);

/// Fault injection for tests, at the production steps (the reference's tests patch its functions
/// at the same places). Production callers pass `Hooks::default()`.
#[derive(Default, Clone, Copy)]
pub struct Hooks<'h> {
    /// Called at each [`Step`]; an error stops the save there.
    pub at: Option<AtHook<'h>>,
    /// Adds differences to the read-back comparison.
    pub read_back: Option<&'h (dyn Fn(&mut Vec<String>) + Sync)>,
    /// Changes a timeline's transitions after the writer planned them.
    pub transitions: Option<TransitionsHook<'h>>,
    /// Replaces [`first_overlap`].
    pub first_overlap: Option<OverlapHook<'h>>,
    /// Changes what an item takes from its media clip.
    pub media_view: Option<&'h (dyn Fn(&mut MediaView) + Sync)>,
    /// Replaces measuring a new file (`Some` result).
    pub measure: Option<MeasureHook<'h>>,
}

/// Facts of the files a save needs, measured once each (`save.Measurer`).
pub trait FactsFor {
    /// `(facts or None, the local file or why it could not be measured)`.
    fn facts(&mut self, media: &Map<String, Json>, template: bool) -> (Option<Facts>, String);
    /// The file Splice plays for a media item, when it is on this computer.
    fn plays(&self, _media: &Map<String, Json>) -> Option<PathBuf> {
        None
    }
}

type Refusal = (&'static str, String, String, Option<&'static str>);

/// Plans and applies the changes of every timeline, then the project's own.
pub struct Writer<'w, 's> {
    /// The seed.
    pub seed: &'w Seed,
    model: &'w mut Model<'s>,
    /// The report.
    pub report: &'w mut Report,
    facts_for: &'w mut dyn FactsFor,
    hooks: Hooks<'w>,
    /// New media that could not be measured: (where, why).
    pub unmeasured: Vec<(String, String)>,
    allow_unverified: bool,
    allow_unproven: bool,
    /// Keep a template's media.
    pub keep_template_media: bool,
    now: i64,
    taken: HashSet<String>,
    /// The seed's media clips.
    pub clips: Vec<(String, ClipRows)>,
    skipped_clips: Vec<(String, String)>,
    /// Files authored (resolve path -> clip, None when refused), in order.
    pub authored: Vec<(String, Option<AuthoredClip>)>,
    refusals: HashMap<String, Refusal>,
    /// Expectations per timeline.
    pub expected: Vec<Expected>,
    /// Inserted rows.
    pub inserts: Vec<(String, Row)>,
    /// Updates: table, id, values.
    pub updates: Vec<(String, String, Row)>,
    /// Deleted item ids.
    pub deletes: Vec<String>,
    /// Track id -> item order.
    pub track_orders: Vec<(String, Vec<String>)>,
    /// Track id -> column values.
    pub track_updates: Vec<(String, Row)>,
    /// Sequence id -> (start, timeline).
    pub sequence_updates: Vec<(String, i64, Timeline)>,
    /// Renamed timelines.
    pub renames: Vec<(Timeline, String)>,
    /// Media left out (template mode).
    pub removed_media: Vec<ClipRows>,
    /// What the save does.
    pub operations: BTreeSet<String>,
    delta: i64,
    tail: Vec<u8>,
    current: Option<Timeline>,
    current_media: HashMap<String, Map<String, Json>>,
    base_clips: HashMap<String, Map<String, Json>>,
    base_media: HashMap<String, Map<String, Json>>,
    width: i64,
    kept_decorated: HashSet<String>,
    seed_stills: Option<Vec<(ClipRows, Option<Facts>)>>,
    /// The local file each new media path was first made for (by name key).
    authored_from: HashMap<String, String>,
}

impl<'w, 's> Writer<'w, 's> {
    /// A writer over the seed.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        seed: &'w Seed,
        model: &'w mut Model<'s>,
        report: &'w mut Report,
        facts_for: &'w mut dyn FactsFor,
        hooks: Hooks<'w>,
        allow_unverified: bool,
        allow_unproven: bool,
        keep_template_media: bool,
        now: i64,
    ) -> SResult<Writer<'w, 's>> {
        let taken = seed.ids()?;
        let mut tables: HashMap<&str, Vec<Row>> = HashMap::new();
        for t in mediapool::MEDIA_TABLES {
            tables.insert(t, seed.all(t)?);
        }
        let (clips, skipped_clips) = mediapool::clips_from_rows(&tables)?;
        let tail = items::picture_tail(&seed.rows("Sm2TiItem", "DbType = 'Sm2TiVideoClip'", &[])?);
        Ok(Writer {
            seed,
            model,
            report,
            facts_for,
            hooks,
            unmeasured: Vec::new(),
            allow_unverified,
            allow_unproven,
            keep_template_media,
            now,
            taken,
            clips,
            skipped_clips,
            authored: Vec::new(),
            refusals: HashMap::new(),
            expected: Vec::new(),
            inserts: Vec::new(),
            updates: Vec::new(),
            deletes: Vec::new(),
            track_orders: Vec::new(),
            track_updates: Vec::new(),
            sequence_updates: Vec::new(),
            renames: Vec::new(),
            removed_media: Vec::new(),
            operations: BTreeSet::new(),
            delta: 0,
            tail,
            current: None,
            current_media: HashMap::new(),
            base_clips: HashMap::new(),
            base_media: HashMap::new(),
            width: 1920,
            kept_decorated: HashSet::new(),
            seed_stills: None,
            authored_from: HashMap::new(),
        })
    }

    /// A fresh id no row holds.
    pub fn fresh(&mut self) -> String {
        loop {
            let v = super::uuid4();
            if self.taken.insert(v.clone()) {
                return v;
            }
        }
    }

    fn clip_rows(&self, id: &str) -> Option<&ClipRows> {
        self.clips.iter().find(|(k, _)| k == id).map(|(_, c)| c)
    }

    fn cur(&self) -> &Timeline {
        self.current.as_ref().expect("a timeline is being written")
    }

    // -- media ------------------------------------------------------------------------

    fn clip_for_media(&mut self, media: &Map<String, Json>, place: &str) -> SResult<Option<ClipRows>> {
        if let Some(rid) = json::s(media.get("resolveMediaId")).filter(|s| !s.is_empty()) {
            if let Some(c) = self.clip_rows(rid) {
                return Ok(Some(c.clone()));
            }
            if let Some((_, why)) = self.skipped_clips.iter().find(|(k, _)| k == rid) {
                let what = format!(
                    "Clips whose media-pool entry Splice cannot read as a file clip (its rows are not a complete clip: {why})"
                );
                self.report.at(NOT_WRITTEN, &what, place);
                return Ok(None);
            }
        }
        if truthy(media.get("nativeUnsupported")) {
            let what =
                format!("{} placeholders (Splice does not author them)", json::show(&media["nativeUnsupported"]));
            self.report.at(NOT_WRITTEN, &what, place);
            return Ok(None);
        }
        Ok(self.author_media(media, place)?.map(|a| ClipRows::from_tables(&a.rows)))
    }

    fn author_media(&mut self, media: &Map<String, Json>, place: &str) -> SResult<Option<AuthoredClip>> {
        let (facts, local) = self.facts_for.facts(media, false);
        let Some(facts) = facts else {
            self.unmeasured.push((place.to_string(), local.clone()));
            self.report.at(
                NOT_WRITTEN,
                "New media files that could not be measured (each file's reason is listed; link the file in Splice so it \
                 can be read)",
                format!("{place} ({local})"),
            );
            return Ok(None);
        };
        let key = facts.path.clone();
        // One destination path is one file: two different local files that land on the same name
        // (as the system that owns the path compares names), or on a pool item's path, would be one
        // take in Resolve.
        let windows = facts.style == "windows";
        let name_key = path_key(&key, windows);
        match self.authored_from.get(&name_key) {
            Some(first) if !same_file(first, &local) => {
                return Err(SaveError::write(format!(
                    "Two different files would both be saved as {key} in Resolve: {first} and {local}. Give one of \
                     them another name, or map their folders to different places. Nothing was written."
                )));
            }
            Some(_) => {}
            None => {
                let removed: HashSet<String> = self.removed_media.iter().map(ClipRows::media_id).collect();
                // The same file brought in once more is no other file. Of a pool item whose own file
                // is not known here (it is used elsewhere in the project, or offline) what Resolve
                // knows of it is compared: the same path, by the folders the user mapped, is taken to
                // be the same file unless that says otherwise, and the report says so.
                let mut taken = false;
                let mut another = |m: &super::importer::MediaInfo| {
                    let entry = self.current_media.values().find(|e| json::key(e.get("resolveMediaId")) == m.id);
                    match entry.and_then(|e| self.facts_for.plays(e)) {
                        Some(f) => !same_file(&f.to_string_lossy(), &local),
                        None => {
                            let unlike = unlike(m, &facts);
                            taken |= !unlike;
                            unlike
                        }
                    }
                };
                let other = self.model.media.iter().find(|m| {
                    !removed.contains(&m.id)
                        && m.path.as_deref().is_some_and(|p| path_key(p, windows) == name_key)
                        && another(m)
                });
                if let Some(other) = other {
                    return Err(SaveError::write(format!(
                        "The file {local} would be saved as {key} in Resolve, the path of the media {} that the \
                         project already holds. Give it another name, or map its folder to another place. Nothing was \
                         written.",
                        other.name.as_deref().unwrap_or("of the pool")
                    )));
                }
                if taken {
                    self.report.at(
                        EXACT,
                        "New files at the path of media the Resolve project already holds, taken to be the same file \
                         (check that they are)",
                        format!("{place} ({key})"),
                    );
                }
                self.authored_from.insert(name_key.clone(), local.clone());
            }
        }
        if let Some((k, existing)) = self.authored.iter().find(|(k, _)| path_key(k, windows) == name_key) {
            let (refused, existing) = (self.refusals.get(k).cloned(), existing.clone());
            if let Some(r) = refused.filter(|_| existing.is_none()) {
                self.media_refused(&r, place);
            }
            return Ok(existing);
        }
        let kind = mediapool::kind_of_facts(&facts)?;
        let label = short_kind(&kind);
        let mut templates = Vec::new();
        for (_, clip) in &self.clips {
            if let Ok(k) = mediapool::kind_of_rows(clip)
                && k.base() == kind.base()
            {
                templates.push(clip.clone());
            }
        }
        if templates.is_empty() {
            let refusal = if mediapool::kind_status(&kind).is_some() {
                (
                    NOT_WRITTEN,
                    format!(
                        "New {label} files not added: the seed's media pool holds no {label} to take Resolve's own fields \
                         from. Import any one such file into this project in Resolve, save, open the project in Splice \
                         again and save again"
                    ),
                    facts.name.clone(),
                    None,
                )
            } else {
                (
                    NOT_WRITTEN,
                    format!(
                        "New {label} files not added: no Resolve sample of this kind of file has been checked (import \
                         them in Resolve by hand)"
                    ),
                    facts.name.clone(),
                    None,
                )
            };
            return self.refuse_media(key, refusal, place);
        }
        let bin_id = self.timeline_bin()?;
        // Only the bin's own media list counts, and the clips already authored into this bin.
        let index =
            self.seed.rows("Sm2MpFolder_Sm2MpMedia", "DbOwner = ? AND DbPropertyName = 'MediaVec'", &[&bin_id])?.len()
                as i64
                + self
                    .authored
                    .iter()
                    .filter_map(|(_, a)| a.as_ref())
                    .filter(|a| authored_folder(a) == Some(&bin_id))
                    .count() as i64;
        let maps = self.seed.all("BtLockableBlobMap")?;
        let placement = mediapool::Placement {
            folder_id: bin_id,
            folder_index: index,
            project_rate: self.project_rate()?,
            added_at: self.now,
            lockable_map_id: if maps.len() == 1 {
                Some(rows::pystr(rows::get(&maps[0], "BtLockableBlobMap_id")))
            } else {
                None
            },
            saved_age_ms: 0,
        };
        let stills = if kind.media == "still" { self.seed_stills() } else { Vec::new() };
        let mut last: Option<(MediaPoolError, bool)> = None;
        for template in &templates {
            let template_facts = self.facts_for_template(template);
            let taken = self.taken.clone();
            let mut fresh = super::uuid4;
            let result = mediapool::author(
                &facts,
                &mediapool::Template { rows: template, facts: template_facts.as_ref() },
                &placement,
                &taken,
                &mut fresh,
                self.allow_unverified,
                &stills,
            );
            match result {
                Err(e) => {
                    let code = e.code.clone();
                    last = Some((e, template_facts.is_some()));
                    if code == "kind_mismatch" || code == "bad_template" {
                        continue;
                    }
                    break;
                }
                Ok(authored) => {
                    self.taken.extend(ClipRows::from_tables(&authored.rows).ids());
                    if authored.status == "unverified" {
                        let detail: String = format!(
                            "{}: {}",
                            facts.name,
                            authored.unverified.join("; ").chars().take(400).collect::<String>()
                        );
                        self.report.add(
                            OPT_IN,
                            &format!("New {label} files written although their rows are not verified (you allowed it)"),
                            Some(detail),
                            Some("unverifiedMedia"),
                        );
                    } else {
                        self.report.at(
                            EXACT,
                            "New media added to the media pool (rows authored from the file's measured facts, a verified kind)",
                            facts.name.clone(),
                        );
                    }
                    self.operations.insert("add_media".into());
                    self.authored.push((key, Some(authored.clone())));
                    return Ok(Some(authored));
                }
            }
        }
        let short = |m: &str, n: usize| m.chars().take(n).collect::<String>();
        let refusal = match &last {
            Some((e, had_facts)) if e.code == "unverified" => {
                let remedy = if !had_facts {
                    "link the seed's own media of this kind in Splice so its file can be measured, or allow unverified \
                     media to write them anyway"
                } else {
                    "allow unverified media to write them anyway"
                };
                (
                    OPT_IN,
                    format!(
                        "New {label} files not written: their rows would not be verified ({remedy}; what each file lacks \
                         is listed with it)"
                    ),
                    format!("{}: {}", facts.name, short(&e.message, 300)),
                    Some("unverifiedMedia"),
                )
            }
            Some((e, _)) if e.code == "kind_mismatch" => {
                let remedy = if mediapool::kind_status(&kind).is_none() {
                    "no Resolve sample with this look has been checked, so import them in Resolve by hand"
                } else {
                    "import one file with this look into this project in Resolve, save, and save from Splice again"
                };
                (
                    NOT_WRITTEN,
                    format!(
                        "New {label} files not added: the seed's media of this kind have another picture format or \
                         colour tags than these files ({remedy})"
                    ),
                    format!("{}: {}", facts.name, look(&kind)),
                    None,
                )
            }
            Some((e, _)) if e.code == "unsupported_kind" => (
                NOT_WRITTEN,
                format!(
                    "New {label} files not added: no Resolve sample of this kind of file (its picture format, colour tags \
                     or colour range) has been checked; import them in Resolve by hand"
                ),
                format!("{}: {}", facts.name, look(&kind)),
                None,
            ),
            other => (
                NOT_WRITTEN,
                format!("New {label} files Splice cannot author (the reason is listed with each file)"),
                format!(
                    "{}: {}",
                    facts.name,
                    other.as_ref().map_or("no template".to_string(), |(e, _)| short(&e.message, 300))
                ),
                None,
            ),
        };
        self.refuse_media(key, refusal, place)
    }

    fn refuse_media(&mut self, key: String, refusal: Refusal, place: &str) -> SResult<Option<AuthoredClip>> {
        self.authored.push((key.clone(), None));
        self.media_refused(&refusal, place);
        self.refusals.insert(key, refusal);
        Ok(None)
    }

    fn media_refused(&mut self, r: &Refusal, place: &str) {
        self.report.add(r.0, &r.1, Some(format!("{place} — {}", r.2)), r.3);
    }

    fn seed_stills(&mut self) -> Vec<(ClipRows, Option<Facts>)> {
        if self.seed_stills.is_none() {
            let mut stills = Vec::new();
            for (_, clip) in self.clips.clone() {
                match mediapool::kind_of_rows(&clip) {
                    Ok(k) if k.media == "still" => {}
                    _ => continue,
                }
                let f = self.facts_for_template(&clip);
                stills.push((clip, f));
            }
            self.seed_stills = Some(stills);
        }
        self.seed_stills.clone().unwrap_or_default()
    }

    fn facts_for_template(&mut self, clip: &ClipRows) -> Option<Facts> {
        let (folder, name) = mediapool::clip_name(clip).ok()?;
        let mut m = Map::new();
        m.insert("resolveMediaId".into(), Json::from(clip.media_id()));
        m.insert("templatePath".into(), Json::from(items::media_path(&folder, &name)));
        self.facts_for.facts(&m, true).0
    }

    fn timeline_bin(&self) -> SResult<String> {
        if let Some(media) = &self.cur().media
            && let Some(row) = self.seed.row("Sm2MpMedia", media)?
            && rows::present(&row, "MpFolder")
            && let Some(f) = rows::filled(&row, "MpFolder")
        {
            return Ok(f.to_string());
        }
        let folders = self.seed.rows("Sm2MpFolder", "MpFolder IS NULL", &[])?;
        match folders.first() {
            Some(f) => Ok(rows::pystr(rows::get(f, "Sm2MpFolder_id"))),
            None => Err(SaveError::write("The seed has no media pool bin to add media to.")),
        }
    }

    fn project_rate(&self) -> SResult<Frac> {
        Ok(mediapool::project_frame_rate(&self.seed.all("SM_Config")?).unwrap_or(self.cur().rate))
    }

    // -- one timeline -----------------------------------------------------------------

    /// Plan the changes of one timeline.
    pub fn write_timeline(&mut self, project: &Map<String, Json>, entry_index: usize) -> SResult<()> {
        let entry = self.model.timelines[entry_index].clone();
        let timeline = Timeline::new(self.seed, &entry)?;
        self.current = Some(timeline.clone());
        let name =
            json::s(project.get("name")).filter(|s| !s.is_empty()).map(str::to_string).unwrap_or(timeline.name.clone());
        let name = if truthy(project.get("name")) { json::show(&project["name"]) } else { name };
        let rate = fraction_of(project.get("frameRate")).or_else(|| {
            json::number_or_bool(project.get("fps")).and_then(Frac::of_f64).map(|f| f.limit_denominator(1001))
        });
        if rate != Some(timeline.rate) {
            return Err(SaveError::write(format!(
                "“{name}” runs at {} fps in Splice and {} fps in the seed. Changing a timeline's frame rate is not \
                 written; use a seed of the same rate.",
                crate::py::fmt_g(rate.map_or(0.0, Frac::f64)),
                crate::py::fmt_g(timeline.rate.f64())
            )));
        }
        let mut start = timeline.start;
        let day = 24 * 3600 * (timeline.rate.f64().round_ties_even() as i64).max(1);
        if let Some(wanted) = json::int(project.get("startTimecode"))
            && timeline.start >= 0
            && wanted != timeline.start.rem_euclid(day)
            && (0..day).contains(&wanted)
        {
            start = wanted;
            self.report.at(EXACT, "Timeline start timecode changed", name.clone());
        }
        self.delta = start - timeline.start;
        self.width = json::int(project.get("width")).filter(|w| (1..=32768).contains(w)).unwrap_or(1920);
        if name != timeline.name {
            self.renames.push((timeline.clone(), name.clone()));
            self.report.at(EXACT, "Timeline renamed", format!("{} → {name}", timeline.name));
        }
        let clips: Vec<Map<String, Json>> = project
            .get("clips")
            .and_then(Json::as_array)
            .map(|a| a.iter().filter_map(|c| c.as_object().cloned()).collect())
            .unwrap_or_default();
        if clips.len() > MAX_CLIPS {
            return Err(SaveError::write(format!("“{name}” has more than 20,000 clips.")));
        }
        let mut media: HashMap<String, Map<String, Json>> = HashMap::new();
        for m in project.get("media").and_then(Json::as_array).into_iter().flatten() {
            if let Some(m) = m.as_object() {
                media.insert(json::key(m.get("id")), m.clone());
            }
        }
        self.current_media = media.clone();
        let base = self.baseline(entry_index, project)?;
        self.base_clips = HashMap::new();
        for c in base.get("clips").and_then(Json::as_array).into_iter().flatten() {
            if let Some(c) = c.as_object()
                && truthy(c.get("resolveItemId"))
            {
                self.base_clips.insert(json::key(c.get("resolveItemId")), c.clone());
            }
        }
        self.base_media = HashMap::new();
        for m in base.get("media").and_then(Json::as_array).into_iter().flatten() {
            if let Some(m) = m.as_object() {
                self.base_media.insert(json::key(m.get("id")), m.clone());
            }
        }
        self.project_changes(project, &base, &name);
        self.tracks(project, &timeline, &name);
        let mut claimed: HashSet<String> = HashSet::new();
        let mut placed: Vec<Placed> = Vec::new();
        let mut sorted = clips.clone();
        sorted.sort_by(|a, b| {
            let sa = json::number_or_bool(a.get("start")).unwrap_or(0.0);
            let sb = json::number_or_bool(b.get("start")).unwrap_or(0.0);
            sa.partial_cmp(&sb).unwrap_or(std::cmp::Ordering::Equal).then_with(|| {
                json::show(a.get("id").unwrap_or(&Json::Null)).cmp(&json::show(b.get("id").unwrap_or(&Json::Null)))
            })
        });
        for clip in sorted {
            let m = media.get(&json::key(clip.get("mediaId"))).cloned().unwrap_or_default();
            if let Some(p) = self.clip(clip, m, &timeline, start, &mut claimed, &name)? {
                placed.push(p);
            }
        }
        self.links(&mut placed, &name);
        self.effects(&mut placed, &timeline, &name);
        let mut transitions = self.transitions(&placed, &timeline, &name)?;
        if let Some(h) = self.hooks.transitions {
            let id = self.fresh();
            h(&mut transitions, &mut self.inserts, timeline.rate, id);
        }
        let unclaimed: Vec<(String, Row)> = timeline
            .items
            .iter()
            .filter(|(id, _, _, row)| {
                !claimed.contains(id)
                    && rows::text(row, "DbType") != Some(items::TRANSITION)
                    && imported_item(row, &timeline)
                    // Only what this import gave to Splice can have been deleted in it.
                    && self.base_clips.contains_key(id)
            })
            .map(|(id, _, _, row)| (id.clone(), row.clone()))
            .collect();
        for (id, row) in unclaimed {
            self.delete(&id, &row, &name, false, false, false)?;
        }
        self.orders(&placed, &transitions, &timeline, start)?;
        let mut expected = Vec::new();
        for p in &placed {
            expected.push((
                p.item_id.clone(),
                Expect {
                    track: p.track_id.clone(),
                    start: p.s - start,
                    duration: p.d,
                    i: p.i,
                    partners: p.partners.as_ref().map(|v| v.iter().cloned().collect()),
                    disabled: p.kind == "video"
                        && p.clip.get("enabled") == Some(&Json::Bool(false))
                        && !p.skip_disabled,
                    media: match p.new {
                        Some(ix) => self.inserts.get(ix).map(|(_, r)| rows::get(r, "MediaRef").clone()),
                        None => timeline.item(&p.item_id).map(|i| rows::get(&i.3, "MediaRef").clone()),
                    },
                },
            ));
        }
        self.expected.push(Expected { timeline: timeline.clone(), items: expected, transitions, start, name });
        if start != timeline.start || self.timeline_changed(&timeline) {
            let seq = timeline.sequence.clone();
            self.sequence_updates.retain(|(s, _, _)| *s != seq);
            self.sequence_updates.push((seq, start, timeline));
        }
        Ok(())
    }

    fn baseline(&mut self, entry_index: usize, project: &Map<String, Json>) -> SResult<Map<String, Json>> {
        let mut source = Map::new();
        source.insert("format".into(), Json::from("library"));
        // Read as the native editor reads it: a disabled clip keeps its own opacity there.
        let was = (self.model.native, self.model.work);
        self.model.native = true;
        // (A project from before grades, the mixer and Fusion titles were opened has none of them.)
        self.model.work = truthy(project.get("resolveSource").and_then(|s| s.get(importer::WORK)));
        let read = importer::to_splice(self.model, entry_index as i64, None, source);
        (self.model.native, self.model.work) = was;
        match read {
            Ok(Json::Object(m)) => Ok(m),
            // Without it nothing says what was changed, or deleted.
            Ok(_) => Err(SaveError::write("The timeline as it was opened could not be read again.")),
            Err(e) => Err(SaveError::write(format!("The timeline as it was opened could not be read again: {e}"))),
        }
    }

    fn tracks(&mut self, project: &Map<String, Json>, timeline: &Timeline, name: &str) {
        let state = json::obj_or_empty(project.get("trackState"));
        let mix = json::obj_or_empty(project.get("trackMix"));
        let names = json::obj_or_empty(project.get("trackNames"));
        let counts = json::obj_or_empty(project.get("trackCounts"));
        for kind in ["video", "audio"] {
            let seed_tracks = timeline.of(kind).to_vec();
            let count = json::number_or_bool(counts.get(kind)).unwrap_or(0.0);
            let extra = count - seed_tracks.len() as f64;
            for (n, track) in seed_tracks.iter().enumerate() {
                let number = n as i64 + 1;
                if number as usize > importer::MAX_TRACKS {
                    break;
                }
                let key = format!("{kind}:{}", if kind == "video" { number } else { -number });
                let flags = match rows::get(track, "Flags") {
                    Value::Null => 0,
                    Value::Integer(i) => *i,
                    _ => continue,
                };
                let st = json::obj_or_empty(state.get(&key));
                let locked = truthy(st.get("locked"));
                let off = if kind == "video" {
                    truthy(st.get("hidden"))
                } else {
                    truthy(json::obj_or_empty(mix.get(&(-number).to_string())).get("mute"))
                };
                let wanted = (flags & !(TRACK_LOCKED | TRACK_OFF))
                    | if locked { TRACK_LOCKED } else { 0 }
                    | if off { TRACK_OFF } else { 0 };
                let title = if kind == "video" { "Video" } else { "Audio" };
                let label = format!("{name} · {title} {number}");
                let tid = rows::pystr(rows::get(track, "Sm2TiTrack_id"));
                if wanted != flags {
                    if self.allow_unproven {
                        self.track_update(&tid, "Flags", Value::Integer(wanted));
                        self.report.add(
                            OPT_IN,
                            "Track lock, hide or mute changed: written to the track (Resolve also keeps these switches \
                             in its Fairlight mixer, which Splice does not update; you allowed it)",
                            Some(label.clone()),
                            Some("unproven"),
                        );
                    } else {
                        self.report.add(
                            OPT_IN,
                            "Track lock, hide or mute changes not written: Resolve also keeps them in its Fairlight \
                             mixer, which Splice does not update. Allow unproven changes to write them to the track anyway",
                            Some(label.clone()),
                            Some("unproven"),
                        );
                    }
                }
                let default = format!("{title} {number}");
                let stored = match rows::get(track, "UserDefinedName") {
                    Value::Null => None,
                    Value::Text(s) if s.is_empty() => None,
                    v => Some(rows::pystr(v)),
                };
                let current = stored.unwrap_or(default);
                if let Some(wanted_name) = json::s(names.get(&key)).filter(|s| !s.is_empty())
                    && wanted_name != current
                {
                    self.track_update(&tid, "UserDefinedName", Value::Text(wanted_name.chars().take(256).collect()));
                    self.report.at(
                        EXACT,
                        "Track renamed",
                        format!("{label} → {}", wanted_name.chars().take(80).collect::<String>()),
                    );
                }
            }
            if extra > 0.0 {
                let shown = json::show(counts.get(kind).unwrap_or(&Json::Null));
                let shown_extra =
                    if shown.contains('.') { crate::py::repr_f64(extra) } else { (extra as i64).to_string() };
                self.report.at(
                    NOT_WRITTEN,
                    &format!(
                        "New {kind} tracks (adding a track to a Resolve timeline also needs its Fairlight mixer entries, \
                         which are not proven): their clips are listed below"
                    ),
                    format!("{name}: {shown_extra} track(s)"),
                );
            }
        }
    }

    fn track_update(&mut self, tid: &str, column: &str, value: Value) {
        match self.track_updates.iter_mut().find(|(t, _)| t == tid) {
            Some((_, r)) => {
                r.insert(column.into(), value);
            }
            None => {
                let mut r = Row::new();
                r.insert(column.into(), value);
                self.track_updates.push((tid.into(), r));
            }
        }
    }

    fn project_changes(&mut self, project: &Map<String, Json>, base: &Map<String, Json>, name: &str) {
        let rate = self.cur().rate.f64();
        let marker_key = |m: &Map<String, Json>| {
            let f = |k: &str| json::number_or_bool(m.get(k)).filter(|x| *x != 0.0).unwrap_or(0.0);
            let t = |k: &str| if truthy(m.get(k)) { json::show(&m[k]) } else { String::new() };
            (json::round(f("time") * rate), json::round(f("duration") * rate), t("name"), t("color"), t("note"))
        };
        let count = |list: Option<&Json>| {
            let mut out: BTreeMap<(i64, i64, String, String, String), i64> = BTreeMap::new();
            for m in list.and_then(Json::as_array).into_iter().flatten() {
                if let Some(m) = m.as_object() {
                    *out.entry(marker_key(m)).or_insert(0) += 1;
                }
            }
            out
        };
        let now = count(project.get("markers"));
        let before = count(base.get("markers"));
        let mut changed = BTreeSet::new();
        for (k, n) in &now {
            if n > before.get(k).unwrap_or(&0) {
                changed.insert(k.clone());
            }
        }
        for (k, n) in &before {
            if n > now.get(k).unwrap_or(&0) {
                changed.insert(k.clone());
            }
        }
        for key in changed {
            self.report.at(
                NOT_WRITTEN,
                "Timeline markers added, changed or removed in Splice (not written: the Resolve timeline keeps the \
                 markers it has)",
                format!("{name} · {} at frame {}", if key.2.is_empty() { "Marker" } else { &key.2 }, key.0),
            );
        }
        let captions: Vec<Json> = project
            .get("captions")
            .and_then(Json::as_array)
            .map(|a| a.iter().filter(|c| c.is_object()).cloned().collect())
            .unwrap_or_default();
        let base_captions = base.get("captions").filter(|c| truthy(Some(c))).cloned().unwrap_or(Json::Array(vec![]));
        if !same(&Json::Array(captions.clone()), &base_captions) {
            self.report.at(
                NOT_WRITTEN,
                "Captions (Resolve subtitle tracks are not written)",
                format!("{name}: {} cue(s)", captions.len()),
            );
        }
        if !same(project.get("captionStyle").unwrap_or(&Json::Null), base.get("captionStyle").unwrap_or(&Json::Null)) {
            self.report.at(NOT_WRITTEN, "The look of the captions", name.to_string());
        }
        let pair = |m: &Map<String, Json>| {
            (m.get("width").cloned().unwrap_or(Json::Null), m.get("height").cloned().unwrap_or(Json::Null))
        };
        let (pw, ph) = pair(project);
        let (bw, bh) = pair(base);
        if !json::py_eq(&pw, &bw) || !json::py_eq(&ph, &bh) {
            self.report.at(
                NOT_WRITTEN,
                "Timeline resolution changes (the Resolve timeline keeps its own)",
                format!("{name}: {}×{} → {}×{}", json::show(&bw), json::show(&bh), json::show(&pw), json::show(&ph)),
            );
        }
        if truthy(project.get("dropFrame")) != truthy(base.get("dropFrame")) {
            self.report.at(NOT_WRITTEN, "Drop-frame timecode setting changes", name.to_string());
        }
        let or_empty =
            |v: Option<&Json>| if truthy(v) { v.cloned().unwrap_or(Json::Null) } else { Json::Object(Map::new()) };
        if !same(&or_empty(project.get("marks")), &or_empty(base.get("marks"))) {
            self.report.at(NOT_WRITTEN, "Timeline In and Out marks", name.to_string());
        }
        let state = json::obj_or_empty(project.get("trackState"));
        let base_state = json::obj_or_empty(base.get("trackState"));
        let keys: BTreeSet<&String> = state.keys().chain(base_state.keys()).collect();
        for key in keys {
            let a = json::obj_or_empty(state.get(key));
            let b = json::obj_or_empty(base_state.get(key));
            let fields: BTreeSet<&String> = a.keys().chain(b.keys()).collect();
            for field in fields {
                let written = field == "locked" || field == "hidden";
                let dflt = Json::Bool(field == "syncLocked");
                if !written
                    && truthy(Some(&json::get_or(&a, field, &dflt))) != truthy(Some(&json::get_or(&b, field, &dflt)))
                {
                    self.report.at(
                        NOT_WRITTEN,
                        "Track sync lock and other track switches Splice cannot write",
                        format!("{name} · {key} ({field})"),
                    );
                }
            }
        }
        let mix = json::obj_or_empty(project.get("trackMix"));
        let base_mix = json::obj_or_empty(base.get("trackMix"));
        let keys: BTreeSet<&String> = mix.keys().chain(base_mix.keys()).collect();
        for key in keys {
            let a = json::obj_or_empty(mix.get(key));
            let b = json::obj_or_empty(base_mix.get(key));
            let fields: BTreeSet<&String> = a.keys().chain(b.keys()).collect();
            for field in fields {
                if field == "mute" {
                    continue;
                }
                let neutral = match field.as_str() {
                    "gain" => Json::from(100),
                    "pan" => Json::from(0),
                    "solo" => Json::Bool(false),
                    "outputStages" => Json::Array(vec![]),
                    _ => Json::Null,
                };
                if !same(&json::get_or(&a, field, &neutral), &json::get_or(&b, field, &neutral)) {
                    self.report.at(
                        NOT_WRITTEN,
                        "Track mixer gain, pan and solo (the Fairlight mixer is not written)",
                        format!("{name} · track {key} ({field})"),
                    );
                }
            }
        }
        for m in project.get("media").and_then(Json::as_array).into_iter().flatten() {
            let Some(m) = m.as_object() else { continue };
            let old = self.base_media.get(&json::key(m.get("id"))).cloned();
            let mname = |k: &str| truthy(m.get(k)).then(|| json::show(&m[k]));
            if let Some(old) = &old
                && !json::py_eq(m.get("name").unwrap_or(&Json::Null), old.get("name").unwrap_or(&Json::Null))
            {
                self.report.at(
                    NOT_WRITTEN,
                    "Media renamed in Splice (Resolve keeps its media-pool names)",
                    format!(
                        "{} → {}",
                        json::show(old.get("name").unwrap_or(&Json::Null)),
                        json::show(m.get("name").unwrap_or(&Json::Null))
                    ),
                );
            }
            let old_has = |k: &str| old.as_ref().is_some_and(|o| !o.is_empty() && truthy(o.get(k)));
            let old_val = |k: &str| old.as_ref().and_then(|o| o.get(k).cloned()).unwrap_or(Json::Null);
            if truthy(m.get("adjustment")) && !old_has("adjustment") {
                self.report.at(
                    NOT_WRITTEN,
                    "Adjustment clips (Resolve adjustment clips are not written)",
                    mname("name").unwrap_or("Adjustment clip".into()),
                );
            }
            if truthy(m.get("colorMatrix")) && !same(&m["colorMatrix"], &old_val("colorMatrix")) {
                self.report.at(
                    NOT_WRITTEN,
                    "Source color matrix overrides (Resolve keeps its clip attributes)",
                    format!("{} ({})", mname("name").unwrap_or("Media".into()), json::show(&m["colorMatrix"])),
                );
            }
            if truthy(m.get("inputLut")) && !same(&m["inputLut"], &old_val("inputLut")) {
                self.report.at(
                    NOT_WRITTEN,
                    "Source input LUTs (Resolve clip LUTs are not written)",
                    mname("name").unwrap_or("Media".into()),
                );
            }
            if truthy(m.get("inputColor")) && !same(&m["inputColor"], &old_val("inputColor")) {
                let what = m["inputColor"].get("space").and_then(Json::as_str).unwrap_or_default();
                self.report.at(
                    NOT_WRITTEN,
                    "Source input colours (Resolve's own input color space is not written)",
                    format!(
                        "{} ({})",
                        mname("name").unwrap_or("Media".into()),
                        splice_model::input_color::space_name(what).unwrap_or(what)
                    ),
                );
            }
            if truthy(m.get("rawAttachedProxy")) && !old_has("rawAttachedProxy") {
                self.report.at(
                    NOT_WRITTEN,
                    "Proxies attached to camera RAW in Splice (Resolve links the original RAW file)",
                    mname("name").unwrap_or("Media".into()),
                );
            }
        }
        if !same(&or_empty(project.get("masterFx")), &or_empty(base.get("masterFx"))) {
            self.report.at(NOT_WRITTEN, "Master bus effects", name.to_string());
        }
        for (field, value) in project {
            if PROJECT_FIELDS.iter().any(|(f, _)| f == field) || field.starts_with('_') {
                continue;
            }
            if same(value, base.get(field).unwrap_or(&Json::Null)) {
                continue;
            }
            self.report.at(
                NOT_WRITTEN,
                "Splice timeline settings Splice cannot write to Resolve",
                format!("{name} ({field})"),
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn clip(
        &mut self,
        mut clip: Map<String, Json>,
        media: Map<String, Json>,
        timeline: &Timeline,
        start: i64,
        claimed: &mut HashSet<String>,
        name: &str,
    ) -> SResult<Option<Placed>> {
        let kind = match json::s(clip.get("type")) {
            Some("video") => "video",
            Some("audio") => "audio",
            // A Fusion title opens as a title: its first piece is the item it was.
            Some("title")
                if json::s(clip.get("resolveItemId"))
                    .is_some_and(|r| !claimed.contains(r) && timeline.item(r).is_some_and(|i| i.1 == "video")) =>
            {
                "video"
            }
            _ => "",
        };
        let title = if truthy(clip.get("title")) {
            let title = json::show(&clip["title"]);
            splice_model::edit::titles::roll_name(&title, clip.get("titleStyle")).unwrap_or(title)
        } else if truthy(media.get("name")) {
            json::show(&media["name"])
        } else {
            "Clip".into()
        };
        let place = format!("{name} · {title} at {:.2} s", json::number_or_bool(clip.get("start")).unwrap_or(0.0));
        let mut skip_disabled = false;
        if kind.is_empty() {
            self.report.at(
                NOT_WRITTEN,
                "Titles and other Splice-only clips (Resolve titles are Fusion compositions)",
                place,
            );
            return Ok(None);
        }
        let nested = |m: &Map<String, Json>| {
            truthy(m.get("nestedProject")) || m.get("nestedSequence").is_some_and(|v| !v.is_null())
        };
        if nested(&media) || clip.get("nestedSequence").is_some_and(|v| !v.is_null()) {
            self.report.at(NOT_WRITTEN, "Nested sequences (decompose in place before saving to Resolve)", place);
            return Ok(None);
        }
        if truthy(media.get("multicam")) {
            self.report.at(
                NOT_WRITTEN,
                "Un-flattened multicam clips (flatten multicam before saving to Resolve)",
                place,
            );
            return Ok(None);
        }
        if clip.get("enabled") != Some(&Json::Bool(false))
            && (splice_model::finish::hides(&Json::Object(clip.clone()))
                || clip.get("color").is_some_and(|c| !splice_model::secondary::hiding(c).is_empty()))
        {
            self.report.uncovered.push(place.clone());
        }
        let mut media = media;
        let mut subclip_offset = 0.0;
        if truthy(media.get("parentMediaId")) {
            let mut cur = media.clone();
            let mut seen: HashSet<String> = HashSet::from([json::key(media.get("id"))]);
            while truthy(cur.get("parentMediaId")) {
                if let Some(x) = json::number(cur.get("subclipIn")).filter(|x| x.is_finite() && *x >= 0.0) {
                    subclip_offset += x;
                } else if !cur.contains_key("subclipIn") {
                    subclip_offset += 0.0;
                }
                let parent_id = json::key(cur.get("parentMediaId"));
                let parent = self.current_media.get(&parent_id).cloned();
                let Some(parent) = parent.filter(|_| !seen.contains(&parent_id)) else {
                    self.report.at(NOT_WRITTEN, "Subclips whose parent media is missing", place);
                    return Ok(None);
                };
                seen.insert(parent_id);
                cur = parent;
            }
            media = cur;
            if nested(&media) {
                self.report.at(NOT_WRITTEN, "Nested sequences (decompose in place before saving to Resolve)", place);
                return Ok(None);
            }
            if truthy(media.get("multicam")) {
                self.report.at(
                    NOT_WRITTEN,
                    "Un-flattened multicam clips (flatten multicam before saving to Resolve)",
                    place,
                );
                return Ok(None);
            }
        }
        let Some(track_number) = json::int(clip.get("track")) else {
            self.report.at(NOT_WRITTEN, "Clips without a track", place);
            return Ok(None);
        };
        let number = if kind == "video" { track_number } else { -track_number };
        let track_id = timeline.track_id(kind, number);
        let rid = json::s(clip.get("resolveItemId")).map(str::to_string);
        let mut seed = rid.as_ref().and_then(|r| timeline.item(r)).cloned();
        if let Some((_, skind, _, srow)) = &seed {
            let media_ref = rows::filled(srow, "MediaRef").map(str::to_string);
            // A clip whose media is no longer the item's own (Replace Clip, or a media made up in
            // Splice) is a new item with its own media, not the old shot.
            let replaced = rid
                .as_ref()
                .and_then(|r| self.base_clips.get(r))
                .is_some_and(|b| json::key(b.get("mediaId")) != json::key(clip.get("mediaId")));
            // (A generator or a Fusion title has no media: whatever is in its place now is another.)
            let other = match media.get("resolveMediaId") {
                Some(v) if truthy(Some(v)) => media_ref != Some(json::show(v)),
                _ => replaced,
            };
            if *skind != kind || other {
                seed = None;
            }
        }
        // Another piece or a copy of an item that is already in its place is a new item, with a copy
        // of the first one's grade and Fusion composition.
        let first = seed.take_if(|_| rid.as_ref().is_some_and(|r| claimed.contains(r)));
        let carried = match &first {
            Some((_, _, _, row)) if kind == "video" => Some(self.carried(row)?),
            _ => None,
        };
        let Some(track_id) = track_id else {
            let what = format!(
                "Clips on tracks the Resolve timeline does not have (new tracks are not written){}",
                if seed.is_some() { "; the Resolve item stays where it was" } else { "" }
            );
            self.report.at(NOT_WRITTEN, &what, place);
            if seed.is_some() {
                claimed.insert(rid.clone().unwrap_or_default());
            }
            return Ok(None);
        };
        let mut rounded: Vec<&'static str> = Vec::new();
        let mut rel = frames_of(clip.get("start"), timeline.rate, "start", &place, &mut rounded)?;
        let mut duration = frames_of(clip.get("duration"), timeline.rate, "duration", &place, &mut rounded)?;
        let in_secs =
            if truthy(clip.get("in")) { clip.get("in").cloned().unwrap_or(Json::Null) } else { Json::from(0) };
        let in_total = json::number_or_bool(Some(&in_secs)).map(|x| Json::from(x + subclip_offset)).unwrap_or(in_secs);
        let mut source_in = frames_of(Some(&in_total), timeline.rate, "source in point", &place, &mut rounded)?;
        if rel < 0 || duration < 1 || source_in < 0 {
            self.report.at(NOT_WRITTEN, "Clips before the timeline start or shorter than one frame", place);
            return Ok(None);
        }
        let graded = carried.as_ref().is_some_and(|c| c.grade == Some(true));
        self.not_written(&clip, kind, seed.as_ref().map(|s| &s.3), graded, &place);
        if let Some((sid, _, old_track, row)) = seed {
            claimed.insert(sid.clone());
            let mut update = Row::new();
            let old = (seed_frames(&row, "Start"), seed_frames(&row, "Duration"), seed_frames(&row, "In"));
            let rate = timeline.rate.f64();
            let num = |k: &str| json::number_or_bool(clip.get(k)).unwrap_or(0.0);
            let exact = (
                num("start") * rate,
                num("duration") * rate,
                (if truthy(clip.get("in")) { num("in") } else { 0.0 }) * rate,
            );
            let retimed = is_retimed(&row);
            if old.0.is_none_or(|o| ((o - timeline.start as f64) - exact.0).abs() > EPSILON) || start != timeline.start
            {
                update.insert("Start".into(), Value::Text((start + rel).to_string()));
            } else {
                rel = whole_frames(&row, "Start") - timeline.start;
            }
            if old.1.is_none_or(|o| (o - exact.1).abs() > EPSILON) {
                if retimed {
                    self.report.at(
                        NOT_WRITTEN,
                        "Trims of retimed (speed-changed) Resolve clips (the clip keeps Resolve's length and in point)",
                        place.clone(),
                    );
                    duration = whole_frames(&row, "Duration");
                } else {
                    update.insert("Duration".into(), Value::Text(duration.to_string()));
                }
            } else {
                duration = whole_frames(&row, "Duration");
            }
            let dbtype = rows::text(&row, "DbType").unwrap_or("").to_string();
            let media_item = dbtype == items::PICTURE || dbtype == items::SOUND;
            if let Some(o) = old.2 {
                if (o - exact.2).abs() > EPSILON {
                    if retimed || !media_item {
                        if retimed {
                            self.report.at(
                                NOT_WRITTEN,
                                "Changes to the in point of retimed (speed-changed) Resolve clips (the clip keeps \
                                 Resolve's in point)",
                                place.clone(),
                            );
                        } else {
                            self.report.at(
                                NOT_WRITTEN,
                                "Changes to the in point of generators and titles",
                                place.clone(),
                            );
                        }
                        source_in = whole_frames(&row, "In");
                    } else {
                        update.insert(
                            "In".into(),
                            if source_in != 0 { Value::Text(source_in.to_string()) } else { Value::Null },
                        );
                    }
                } else {
                    source_in = whole_frames(&row, "In");
                }
            }
            if old_track != track_id {
                update.insert("Sm2TiTrack_id".into(), Value::Text(track_id.clone()));
            }
            let disabled = clip.get("enabled") == Some(&Json::Bool(false));
            if dbtype == items::PICTURE
                && let Some(flags) = rows::int(&row, "Flags")
            {
                let wanted = (flags & !CLIP_OFF) | if disabled { CLIP_OFF } else { 0 };
                if wanted != flags {
                    update.insert("Flags".into(), Value::Integer(wanted));
                    self.report.at(EXACT, "Clips disabled or enabled", place.clone());
                }
            } else if disabled && dbtype == items::SOUND {
                if !rows::int(&row, "Flags").is_some_and(|f| f & CLIP_OFF != 0) {
                    self.report.at(
                        NOT_WRITTEN,
                        "Disabled sound clips (no Resolve sample shows how a sound clip is disabled)",
                        place.clone(),
                    );
                }
                skip_disabled = true;
            }
            let media_ref = rows::filled(&row, "MediaRef").map(str::to_string);
            let view = match (&media_ref, media_item) {
                (Some(m), true) => match self.clip_rows(m) {
                    Some(c) => {
                        let mut v = items::media_view(&c.clone())?;
                        if let Some(h) = self.hooks.media_view {
                            h(&mut v);
                        }
                        Some(v)
                    }
                    None => None,
                },
                _ => None,
            };
            let written = |w: &str| match w {
                "start" => "Start",
                "duration" => "Duration",
                _ => "In",
            };
            if rounded.iter().any(|w| update.contains_key(written(w))) {
                self.report.at(EXACT, ROUNDED, place.clone());
            }
            if !update.is_empty() {
                if update.contains_key("Start") || update.contains_key("Sm2TiTrack_id") {
                    self.operations.insert("move_items".into());
                }
                if update.contains_key("Duration") || update.contains_key("In") {
                    self.operations.insert("trim_items".into());
                }
                self.updates.push(("Sm2TiItem".into(), sid.clone(), update));
            }
            let current = if media_item { items::links_of(&row).ok() } else { Some(Vec::new()) };
            clip.insert("_skip".into(), Json::Array(vec![]));
            return Ok(Some(Placed {
                clip,
                item_id: sid,
                kind,
                track_id,
                s: start + rel,
                d: duration,
                i: source_in,
                new: None,
                view,
                partners: current,
                skip_disabled,
            }));
        }
        // A new item.
        let speed = clip.get("speed").cloned().unwrap_or(Json::from(1));
        if !json::py_eq(&speed, &Json::from(1)) || truthy(clip.get("reverse")) {
            self.report.at(
                NOT_WRITTEN,
                "New clips with a speed change or reversed (speed changes are not written)",
                place,
            );
            return Ok(None);
        }
        if truthy(media.get("nativeUnsupported")) || truthy(clip.get("nativeUnsupported")) {
            self.report.at(NOT_WRITTEN, "Copies of Resolve generators, titles, compound and multicam clips", place);
            return Ok(None);
        }
        let Some(clip_rows) = self.clip_for_media(&media, &place)? else { return Ok(None) };
        let view = match items::media_view(&clip_rows) {
            Ok(mut v) => {
                if let Some(h) = self.hooks.media_view {
                    h(&mut v);
                }
                v
            }
            Err(e) => {
                let what = format!(
                    "Clips whose media-pool entry cannot be read ({})",
                    e.message.chars().take(200).collect::<String>()
                );
                self.report.at(NOT_WRITTEN, &what, place);
                return Ok(None);
            }
        };
        let item_rows: Vec<&Row> = timeline.items.iter().map(|(_, _, _, r)| r).collect();
        let (media_start, why) = items::media_start(&view, &item_rows);
        let Some(media_start) = media_start else {
            self.report.at(
                NOT_WRITTEN,
                "New clips from media whose picture timecode and sound start differ (Resolve stores either as the \
                 clip's start and nothing shows which a new clip gets, so a wrong guess would show other frames; a new \
                 clip is written only where this timeline's clips of the same media start at its picture timecode): \
                 place it in Resolve",
                format!("{place} — {} ({})", view.name, why.unwrap_or_default()),
            );
            return Ok(None);
        };
        let item_id = match &carried {
            Some(c) => c.item_id.clone(),
            None => self.fresh(),
        };
        if kind == "audio" && json::int(clip.get("audioStream")).is_some_and(|s| s > 0) {
            self.report.at(NOT_WRITTEN, "New sound clips playing an audio stream other than the first", place);
            return Ok(None);
        }
        let columns = self.seed.cols("Sm2TiItem").cloned().unwrap_or_default();
        let new = items::NewItem {
            view: &view,
            picture: kind == "video",
            track_id: &track_id,
            index: 0,
            start: start + rel,
            duration,
            src_in: source_in,
            item_id: item_id.clone(),
        };
        let mut row = match items::author_item(&new, &columns, Some(&self.tail)) {
            Ok((row, _join)) => row,
            Err(e) => {
                let what =
                    format!("New clips the item writer refuses ({})", e.message.chars().take(200).collect::<String>());
                self.report.at(NOT_WRITTEN, &what, place);
                return Ok(None);
            }
        };
        row.insert("MediaStartTime".into(), Value::Real(media_start));
        if !rounded.is_empty() {
            self.report.at(EXACT, ROUNDED, place.clone());
        }
        if kind == "video" && clip.get("enabled") == Some(&Json::Bool(false)) {
            row.insert("Flags".into(), Value::Integer(CLIP_OFF));
            self.report.at(EXACT, "Clips disabled or enabled", place.clone());
        } else if kind == "audio" && clip.get("enabled") == Some(&Json::Bool(false)) {
            self.report.at(
                NOT_WRITTEN,
                "Disabled sound clips (no Resolve sample shows how a sound clip is disabled)",
                place.clone(),
            );
            skip_disabled = true;
        }
        let new = self.inserts.len();
        self.inserts.push(("Sm2TiItem".into(), row));
        if let Some(c) = carried {
            for (had, kept, lost) in [
                (
                    c.grade,
                    "Color page grades of cut and copied clips (each has a copy of its own)",
                    "Color page grades of cut and copied clips that other parts of the project share",
                ),
                (
                    c.composition,
                    "Fusion compositions of cut and copied clips (each has a copy of its own; check the timing of one \
                     that moves)",
                    "Fusion compositions of cut and copied clips that other parts of the project share",
                ),
            ] {
                match had {
                    Some(true) => self.report.at(EXACT, kept, place.clone()),
                    Some(false) => self.report.at(NOT_WRITTEN, lost, place.clone()),
                    None => {}
                }
            }
            self.inserts[new].1.extend(c.columns);
            self.inserts.extend(c.rows);
        }
        self.operations.insert("add_items".into());
        Ok(Some(Placed {
            clip,
            item_id,
            kind,
            track_id,
            s: start + rel,
            d: duration,
            i: source_in,
            new: Some(new),
            view: Some(view),
            partners: Some(Vec::new()),
            skip_disabled,
        }))
    }

    /// The rows that give another piece, or a copy, of `item` its own grade and Fusion composition:
    /// Resolve has them once for each item, also where two are the same.
    fn carried(&mut self, item: &Row) -> SResult<Carried> {
        const TABLE: &str = "ListMgt::LmVersionTable";
        const VERSION: &str = "ListMgt::LmVersion";
        const VERSIONS: &str = "ListMgt::LmVersion_ListMgt::LmVersionTable";
        const COMPOSITION: &str = "Sm2TiCompositionTable";
        let id_of = |table: &str| format!("{table}_id");
        let mut out = Carried { item_id: self.fresh(), ..Carried::default() };
        // A row that names a row this does not copy is not copied.
        let shares = |row: &Row, own: &[&str]| {
            row.iter().any(|(c, v)| {
                !own.contains(&c.as_str())
                    && matches!(v, Value::Text(t) if t.len() == 36 && t.bytes().filter(|b| *b == b'-').count() == 4)
            })
        };
        let own_item = rows::pystr(rows::get(item, "Sm2TiItem_id"));

        if let Some(old) = rows::filled(item, "pLmVerTable")
            && self.seed.cols(VERSION).is_some()
            && self.seed.cols(VERSIONS).is_some()
            && let Some(mut table) = self.seed.row(TABLE, old)?
        {
            let versions = self.seed.rows(VERSION, &format!("{} = ?", q(&id_of(TABLE))), &[&old])?;
            if versions.iter().any(|v| rows::int(v, "HasCorrection").is_some_and(|c| c != 0)) {
                let links = self.seed.rows(VERSIONS, "DbOwner = ?", &[&old])?;
                let known: Vec<String> = versions.iter().map(|v| rows::pystr(rows::get(v, &id_of(VERSION)))).collect();
                let knows = |v: &Value| known.contains(&rows::pystr(v));
                let mut whole = rows::text(&table, "Sm2TiItem_id") == Some(own_item.as_str())
                    && knows(rows::get(&table, "pActive"))
                    && links.iter().all(|l| knows(rows::get(l, "DbAssociate")))
                    && !shares(&table, &[&id_of(TABLE), "pActive", "Sm2TiItem_id"])
                    && !versions.iter().any(|v| shares(v, &[&id_of(VERSION), &id_of(TABLE)]))
                    && self.holders(&id_of(TABLE), old, &[TABLE, VERSION])?.is_empty();
                for v in &known {
                    whole &= self.holders(&id_of(VERSION), v, &[VERSION])?.is_empty();
                }
                out.grade = Some(whole);
                if whole {
                    let new = self.fresh();
                    let fresh: HashMap<String, String> = known.into_iter().map(|v| (v, self.fresh())).collect();
                    let renew = |row: &mut Row, column: &str| {
                        let v = fresh.get(&rows::pystr(rows::get(row, column))).cloned().unwrap_or_default();
                        row.insert(column.into(), rows::t(v));
                    };
                    table.insert(id_of(TABLE), rows::t(new.clone()));
                    table.insert("Sm2TiItem_id".into(), rows::t(out.item_id.clone()));
                    renew(&mut table, "pActive");
                    out.rows.push((TABLE.into(), table));
                    for mut v in versions {
                        renew(&mut v, &id_of(VERSION));
                        v.insert(id_of(TABLE), rows::t(new.clone()));
                        out.rows.push((VERSION.into(), v));
                    }
                    for mut l in links {
                        renew(&mut l, "DbAssociate");
                        l.insert("DbOwner".into(), rows::t(new.clone()));
                        out.rows.push((VERSIONS.into(), l));
                    }
                    out.columns.insert("pLmVerTable".into(), rows::t(new));
                }
            }
        }
        if let Some(old) = rows::filled(item, "CompositionTable")
            && let Some(mut table) = self.seed.row(COMPOSITION, old)?
            && rows::blob(&table, "CompositionBA").is_some_and(|b| !b.is_empty())
            && rows::int(&table, "ActiveCompositionIdx") != Some(-1)
        {
            let whole = rows::text(&table, "Sm2TiItem_id") == Some(own_item.as_str())
                && !shares(&table, &[&id_of(COMPOSITION), "Sm2TiItem_id"])
                && self.holders(&id_of(COMPOSITION), old, &[COMPOSITION])?.is_empty();
            out.composition = Some(whole);
            if whole {
                let new = self.fresh();
                table.insert(id_of(COMPOSITION), rows::t(new.clone()));
                table.insert("Sm2TiItem_id".into(), rows::t(out.item_id.clone()));
                out.rows.push((COMPOSITION.into(), table));
                out.columns.insert("CompositionTable".into(), rows::t(new));
            }
        }
        Ok(out)
    }

    /// The tables with a row whose `column` is `id`, but for `known`.
    fn holders(&self, column: &str, id: &str, known: &[&str]) -> SResult<Vec<String>> {
        let mut out = Vec::new();
        for (table, cols) in &self.seed.columns {
            if !known.contains(&table.as_str())
                && cols.iter().any(|c| c == column)
                && !self.seed.rows(table, &format!("{} = ? LIMIT 1", q(column)), &[&id])?.is_empty()
            {
                out.push(table.clone());
            }
        }
        Ok(out)
    }

    /// `graded`: another piece or a copy of an item, with a copy of its grade.
    fn not_written(&mut self, clip: &Map<String, Json>, kind: &str, seed: Option<&Row>, graded: bool, place: &str) {
        let origin = self.base_clips.get(&json::key(clip.get("resolveItemId"))).cloned();
        let shown_grade = origin.clone().filter(|_| graded || seed.is_some()).unwrap_or_default();
        let base = origin.filter(|_| seed.is_some());
        let dflt = |field: &str, default: Option<Json>| default_of(field).or(default).unwrap_or(Json::Null);
        let was = |field: &str, default: Option<Json>| match &base {
            Some(b) => b.get(field).cloned().unwrap_or_else(|| dflt(field, default)),
            None => dflt(field, default),
        };
        let now = |field: &str, default: Option<Json>| clip.get(field).cloned().unwrap_or_else(|| dflt(field, default));
        let changed = |field: &str, default: Option<Json>| !same(&now(field, default.clone()), &was(field, default));
        let mut lines: Vec<(String, String)> = Vec::new();
        let mut add = |what: &str, p: String| lines.push((what.to_string(), p));
        let retimed_seed = seed.is_some_and(is_retimed);
        if seed.is_some() && !retimed_seed && (changed("speed", None) || changed("reverse", None)) {
            add("Speed changes and reversed clips", place.into());
        } else if seed.is_some() && retimed_seed && (changed("speed", None) || changed("reverse", None)) {
            add("Speed changes of retimed Resolve clips (the clip keeps Resolve's speed)", place.into());
        }
        if changed("nativeTimeRemap", None) {
            add("Speed ramps (time remapping)", place.into());
        }
        let keyframes = json::obj_or_empty(clip.get("keyframes"));
        let was_keys = json::obj_or_empty(Some(&was("keyframes", None)));
        if let Some(speed) = keyframes.get("speed")
            && truthy(Some(speed))
            && !same(speed, was_keys.get("speed").unwrap_or(&Json::Null))
        {
            add("Speed ramps (time remapping)", format!("{place} (Splice speed keyframes)"));
        }
        if changed("effects", None) {
            let fx = json::obj_or_empty(clip.get("effects"));
            for name in json::describe_effects(&fx) {
                let label = name.replace(" (bypassed)", "");
                let line = if label.ends_with("blend mode") { effect_line("blend") } else { effect_line(&label) };
                add(line, format!("{place} ({name})"));
            }
        }
        let finish = splice_model::finish::shown(&Json::Object(clip.clone()));
        if !finish.is_empty() {
            let what = "Blur, glow, flip and the like (Resolve effects are not written)";
            add(what, format!("{place} ({})", finish.join(", ")));
        }
        if splice_model::transition::not_carried(&Json::Object(clip.clone())).is_some() {
            add("The way a wipe goes, its soft edge and a dip's colour", place.into());
        }
        if splice_model::separate::not_carried(&Json::Object(clip.clone())).is_some() {
            add("The levels of separated sound (voice, music, noise)", place.into());
        }
        if splice_model::denoise::not_carried(&Json::Object(clip.clone())).is_some() {
            add("Noise reduction (Resolve's own is not written)", place.into());
        }
        if splice_model::maps::not_carried(&Json::Object(clip.clone())).is_some() {
            add("Depth and subject masks (Resolve makes its own)", place.into());
        }
        let mut animated: Vec<&String> = keyframes
            .iter()
            .filter(|(k, v)| truthy(Some(v)) && !same(v, was_keys.get(*k).unwrap_or(&Json::Null)))
            .map(|(k, _)| k)
            .collect();
        animated.sort();
        if !animated.is_empty() {
            add(
                "Keyframes",
                format!("{place} ({})", animated.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")),
            );
        }
        let color = json::obj_or_empty(clip.get("color"));
        let before_color = json::obj_or_empty(shown_grade.get("color"));
        // (What was reset in Splice is only in the grade it was opened with.)
        let keys: BTreeSet<&String> = color.keys().chain(before_color.keys()).collect();
        let mut tone: Vec<&String> = keys
            .into_iter()
            .filter(|k| !["lut", "lutName", "lutIntensity"].contains(&k.as_str()))
            .filter(|k| {
                let neutral = match COLOR_FIELDS.iter().find(|(f, _)| f == k) {
                    Some((_, v)) => Json::from(*v),
                    None if splice_model::grade::is_key(k) => Json::from(0.0),
                    None => Json::Null,
                };
                !same(color.get(*k).unwrap_or(&neutral), before_color.get(*k).unwrap_or(&neutral))
            })
            .collect();
        tone.sort();
        // (The corrections' keyframes go with them, in their words.)
        let secondary = tone.iter().any(|k| *k == "secondaries");
        tone.retain(|k| !["secondaries", splice_model::secondary::REFERENCE_KEYS].contains(&k.as_str()));
        if secondary {
            add("Splice secondary corrections (Resolve grades are not written)", place.into());
        }
        if !tone.is_empty() {
            add(
                "Splice color adjustments (Resolve grades are not written)",
                format!("{place} ({})", tone.iter().map(|s| in_words(s)).collect::<Vec<_>>().join(", ")),
            );
        }
        // (The LUT its grade ends in is read from Resolve's folder, and is known by its name.)
        let lut = shown_grade.get("resolveLut").and_then(Json::as_str).map(super::grade::lut_name);
        // (Its file's own name may differ: the case of its letters, a link.)
        let loaded = clip.get("resolveLutLoaded").and_then(Json::as_str);
        let title = color.get("lut").and_then(|c| c.get("title")).and_then(Json::as_str);
        let its_own = lut.is_some() && title.is_some() && (title == lut || title == loaded);
        let what = "Splice LUTs (Resolve grades are not written)";
        if truthy(color.get("lut")) && !its_own {
            add(what, place.into());
        } else if its_own && !same(color.get("lutIntensity").unwrap_or(&Json::from(100)), &Json::from(100)) {
            add(what, format!("{place} (its strength)"));
        } else if lut.is_some() && !truthy(color.get("lut")) && truthy(clip.get("resolveLutLoaded")) {
            add(what, format!("{place} (taken off)"));
        }
        for (field, what) in [
            ("fadeIn", "Clip fades (Resolve fade handles are not written)"),
            ("transitionClock", "Cropped transition timing"),
            ("pictureDip", "Retimed picture dip"),
            ("fadeClock", "Retimed audio fade"),
            ("fadeOut", "Clip fades (Resolve fade handles are not written)"),
            ("markers", "Clip markers (not written: Resolve keeps the markers its clips have)"),
            ("title", "Clip names changed in Splice (Resolve keeps its item names)"),
            ("colorLabel", "Clip color labels (Resolve keeps its own clip colors)"),
            ("audioStream", "Changes of the audio stream an existing clip plays"),
        ] {
            if (field == "audioStream" || field == "title") && seed.is_none() {
                continue;
            }
            if field == "title" && json::s(clip.get("type")) == Some("title") {
                let x = |c: Option<Json>| {
                    c.and_then(|t| t.get("x").cloned()).filter(|x| truthy(Some(x))).unwrap_or(Json::from(0))
                };
                let moved = !same(&x(clip.get("transform").cloned()), &x(Some(was("transform", None))));
                if moved || changed("title", None) || changed("titleStyle", None) {
                    add(
                        "The text, look and place of Fusion titles changed in Splice (Resolve keeps its own)",
                        place.into(),
                    );
                }
                continue;
            }
            if changed(field, None) {
                add(what, place.into());
            }
        }
        if kind == "video" {
            let transform = json::obj_or_empty(clip.get("transform"));
            let old = json::obj_or_empty(Some(&was("transform", None)));
            let mut moved: Vec<&String> = transform
                .keys()
                .filter(|k| *k != "x")
                .filter(|k| {
                    let neutral = match TRANSFORM_FIELDS.iter().find(|(f, _)| f == k) {
                        Some((_, v)) => Json::from(*v),
                        None => Json::Null,
                    };
                    !same(&transform[*k], old.get(*k).unwrap_or(&neutral))
                })
                .collect();
            moved.sort();
            if !moved.is_empty() {
                add(
                    "Zoom, vertical position and rotation (transforms beyond position X are not proven)",
                    format!("{place} ({})", moved.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")),
                );
            }
            let opacity = clip.get("opacity").cloned().unwrap_or(Json::from(100));
            let stand_in = clip.get("enabled") == Some(&Json::Bool(false)) && json::py_eq(&opacity, &Json::from(0));
            if changed("opacity", None) && !stand_in {
                add("Opacity changes", place.into());
            }
            let embedded = clip.get("embeddedAudio");
            let not_false = embedded != Some(&Json::Bool(false));
            if not_false
                && (was("embeddedAudio", None) == Json::Bool(false) || (seed.is_none() && self.has_sound(clip)))
            {
                add(
                    "Sound a picture clip plays in Splice (a Resolve picture item carries no sound; give the picture a \
                     linked sound clip)",
                    place.into(),
                );
            }
        }
        for (field, neutral, label) in [
            ("audioFx", Json::Object(Map::new()), "Clip audio effects"),
            ("audioTransition", Json::from("auto"), "Sound transition override"),
            ("channelMap", Json::from("stereo"), "Clip channel mapping"),
        ] {
            if changed(field, Some(neutral)) {
                add(label, place.into());
            }
        }
        if let Some(raw) = clip.get("rawSettings").and_then(Json::as_object)
            && json::s(raw.get("decodeUsing")) == Some("clip")
            && changed("rawSettings", None)
        {
            add("Splice Camera RAW decode overrides (Resolve keeps its own Camera RAW settings)", place.into());
        }
        if changed("pan", None) {
            add("Clip pan", place.into());
        }
        for (field, value) in clip {
            if field.starts_with('_') || CLIP_FIELDS.contains(&field.as_str()) {
                continue;
            }
            if base.is_none()
                && (value.is_null()
                    || *value == Json::Bool(false)
                    || json::number(Some(value)) == Some(0.0)
                    || value.as_str() == Some("")
                    || value.as_array().is_some_and(Vec::is_empty)
                    || value.as_object().is_some_and(Map::is_empty))
            {
                continue;
            }
            if let Some(b) = &base
                && same(value, b.get(field).unwrap_or(&Json::Null))
            {
                continue;
            }
            add("Splice clip settings Splice cannot write to Resolve", format!("{place} ({field})"));
        }
        for (what, p) in lines {
            self.report.at(NOT_WRITTEN, &what, p);
        }
    }

    fn has_sound(&self, clip: &Map<String, Json>) -> bool {
        let media = self.current_media.get(&json::key(clip.get("mediaId"))).cloned().unwrap_or_default();
        json::s(media.get("type")) == Some("video")
            && !truthy(media.get("still"))
            && json::number_or_bool(media.get("audioChannels")).unwrap_or(0.0) > 0.0
    }

    fn links(&mut self, placed: &mut [Placed], name: &str) {
        let mut groups: Vec<(String, Vec<usize>)> = Vec::new();
        for (n, p) in placed.iter().enumerate() {
            if truthy(p.clip.get("linkGroup")) {
                let k = json::key(p.clip.get("linkGroup"));
                match groups.iter_mut().find(|(g, _)| *g == k) {
                    Some(g) => g.1.push(n),
                    None => groups.push((k, vec![n])),
                }
            }
        }
        let component = components(placed);
        // A partner this save deletes is no partner: a link to it is a link to nothing.
        let present: HashSet<&String> = placed.iter().map(|p| &p.item_id).collect();
        let doomed: HashSet<String> = self
            .cur()
            .items
            .iter()
            .filter(|(id, _, _, row)| {
                !present.contains(id)
                    && rows::text(row, "DbType") != Some(items::TRANSITION)
                    && imported_item(row, self.cur())
                    && self.base_clips.contains_key(id)
                    && self.work(id, row).is_ok_and(|w| w.is_empty())
            })
            .map(|(id, ..)| id.clone())
            .collect();
        for n in 0..placed.len() {
            let p = placed[n].clone();
            let title = if truthy(p.clip.get("title")) { json::show(&p.clip["title"]) } else { "Clip".into() };
            let place = format!("{name} · {title}");
            let group: Vec<usize> = if truthy(p.clip.get("linkGroup")) {
                groups
                    .iter()
                    .find(|(g, _)| *g == json::key(p.clip.get("linkGroup")))
                    .map(|g| g.1.clone())
                    .unwrap_or_default()
            } else {
                vec![n]
            };
            let members: BTreeSet<String> = group.iter().map(|&i| placed[i].item_id.clone()).collect();
            let current = p.partners.clone();
            // (A clip that is alone in the link group it keeps is saved as the reference saves it, with
            // Resolve's link as it was; the editor takes such a group off. Any other is rebuilt when a
            // partner of it goes.)
            let orphaned = (!truthy(p.clip.get("linkGroup")) || group.len() > 1)
                && current.as_ref().is_some_and(|c| c.iter().any(|x| doomed.contains(x)));
            if p.new.is_none() && current.is_some() && !orphaned && component.get(&p.item_id) == Some(&members) {
                continue;
            }
            let Some(current) = current else {
                self.report.at(
                    EXACT,
                    "Clips whose link data Splice cannot read keep their Resolve links as they are",
                    place,
                );
                continue;
            };
            // Nothing but the partners that go: what is left of the link stays as Resolve has it.
            let left = orphaned && p.new.is_none() && component.get(&p.item_id) == Some(&members);
            let mut ordered = group.clone();
            ordered.sort_by(|&a, &b| {
                let (x, y) = (&placed[a], &placed[b]);
                (x.kind != "video").cmp(&(y.kind != "video")).then(x.s.cmp(&y.s)).then(x.track_id.cmp(&y.track_id))
            });
            let partners: Vec<String> = if left {
                current.iter().filter(|x| !doomed.contains(*x)).cloned().collect()
            } else {
                ordered
                    .iter()
                    .filter(|&&i| placed[i].item_id != p.item_id && placed[i].kind != p.kind)
                    .map(|&i| placed[i].item_id.clone())
                    .collect()
            };
            if !left && group.iter().any(|&i| placed[i].kind == p.kind && placed[i].item_id != p.item_id) {
                self.report.at(
                    NOT_WRITTEN,
                    "Links between two pictures or two sounds (Resolve links a picture with its sound)",
                    place.clone(),
                );
            }
            placed[n].partners = Some(partners.clone());
            if let Some(ix) = p.new {
                match items::fresh_fields(p.kind == "video", &partners, Some(&self.tail)) {
                    Ok(blob) => {
                        self.inserts[ix].1.insert("FieldsBlob".into(), Value::Blob(blob));
                    }
                    Err(e) => {
                        self.report.at(NOT_WRITTEN, &format!("Links that cannot be written ({})", e.0), place);
                        placed[n].partners = Some(Vec::new());
                        continue;
                    }
                }
                if !partners.is_empty() {
                    self.operations.insert("add_linked_items".into());
                }
                continue;
            }
            let a: BTreeSet<&String> = current.iter().collect();
            let b: BTreeSet<&String> = partners.iter().collect();
            if a == b {
                placed[n].partners = Some(current.clone());
                continue;
            }
            let row = self.cur().item(&p.item_id).map(|x| x.3.clone()).unwrap_or_default();
            match items::relink(&row, &partners) {
                Err(e) => {
                    let what = format!(
                        "Link changes on clips whose link data cannot be edited ({})",
                        e.message.chars().take(120).collect::<String>()
                    );
                    self.report.at(NOT_WRITTEN, &what, place);
                    placed[n].partners = Some(current.clone());
                }
                Ok(blob) => {
                    self.update("Sm2TiItem", &p.item_id, "FieldsBlob", Value::Blob(blob));
                    self.report.at(EXACT, "Clips linked or unlinked", place);
                }
            }
        }
    }

    fn update(&mut self, table: &str, rid: &str, column: &str, value: Value) {
        for u in self.updates.iter_mut() {
            if u.0 == table && u.1 == rid {
                u.2.insert(column.into(), value);
                return;
            }
        }
        let mut r = Row::new();
        r.insert(column.into(), value);
        self.updates.push((table.into(), rid.into(), r));
    }

    fn set(&mut self, p: &Placed, column: &str, value: Value) {
        match p.new {
            Some(ix) => {
                self.inserts[ix].1.insert(column.into(), value);
            }
            None => self.update("Sm2TiItem", &p.item_id, column, value),
        }
    }

    fn effects(&mut self, placed: &mut [Placed], timeline: &Timeline, name: &str) {
        for p in placed.iter() {
            let row = match p.new {
                Some(ix) => self.inserts[ix].1.clone(),
                None => timeline.item(&p.item_id).map(|x| x.3.clone()).unwrap_or_default(),
            };
            let place = format!(
                "{name} · {} at {:.2} s",
                if truthy(p.clip.get("title")) { json::show(&p.clip["title"]) } else { "Clip".into() },
                json::number_or_bool(p.clip.get("start")).unwrap_or(0.0)
            );
            if p.new.is_none() && (p.view.is_none() || truthy(p.clip.get("nativeUnsupported"))) {
                continue;
            }
            let before = imported(&row, p.kind);
            let existing = rows::blob(&row, "EffectFiltersBA").filter(|b| !b.is_empty()).map(<[u8]>::to_vec);
            if p.kind == "audio" {
                let volume = p.clip.get("volume").cloned().unwrap_or(Json::from(100));
                let Some(volume) = json::number_or_bool(Some(&volume)) else { continue };
                if (volume - before.volume).abs() <= EPSILON {
                    continue;
                }
                if volume <= 0.0 {
                    self.report.at(NOT_WRITTEN, "Silenced clips (a volume of 0 % has no decibel value)", place);
                    continue;
                }
                let value = volume_db(volume);
                let blob = match &existing {
                    None => effects::single(effects::AUDIO_VOLUME, effects::VOLUME_DB, value),
                    Some(b) => effects::replace(b, effects::AUDIO_VOLUME, effects::VOLUME_DB, value),
                };
                match blob {
                    Err(_) => self.report.at(
                        NOT_WRITTEN,
                        "Volume changes on clips that carry other Resolve audio effects",
                        place,
                    ),
                    Ok(blob) => {
                        self.set(p, "EffectFiltersBA", Value::Blob(blob));
                        self.report.at(
                            EXACT,
                            "Clip volume changes (written in decibels, as Resolve stores them)",
                            place,
                        );
                    }
                }
            } else {
                let transform = json::obj_or_empty(p.clip.get("transform"));
                let x = match transform.get("x") {
                    Some(v) if truthy(Some(v)) => v.clone(),
                    _ => Json::from(0),
                };
                let Some(x) = json::number_or_bool(Some(&x)) else { continue };
                if (x - before.x).abs() <= EPSILON {
                    continue;
                }
                if !self.allow_unproven {
                    self.report.add(
                        OPT_IN,
                        "Position X changes not written: Resolve also stamps the clip when its Inspector changes, and \
                         that stamp is not reproduced. Allow unproven changes to write the position anyway",
                        Some(place),
                        Some("unproven"),
                    );
                    continue;
                }
                let value = position_x(x, self.width);
                let blob = match &existing {
                    None => effects::single(effects::TRANSFORM, effects::POSITION_X, value),
                    Some(b) => effects::replace(b, effects::TRANSFORM, effects::POSITION_X, value),
                };
                match blob {
                    Err(_) => self.report.at(
                        NOT_WRITTEN,
                        "Position X changes on clips that carry other Resolve effects",
                        place,
                    ),
                    Ok(blob) => {
                        self.set(p, "EffectFiltersBA", Value::Blob(blob));
                        self.report.add(
                            OPT_IN,
                            "Position X written (the Inspector change stamp Resolve adds is not; you allowed it)",
                            Some(place),
                            Some("unproven"),
                        );
                    }
                }
            }
        }
    }

    /// `(problem, frames, frames before, Resolve name)` of the sound crossfade a clip asks for.
    fn crossfade_gate(
        &self,
        p: &Placed,
        by_track: &HashMap<String, Vec<usize>>,
        placed: &[Placed],
        rate: Frac,
    ) -> (Option<String>, i64, i64, Option<&'static str>) {
        let r = rate.f64();
        let frames = json::round(json::number_or_bool(p.clip.get("transitionDuration")).unwrap_or(0.0) * r);
        let before_secs = if truthy(p.clip.get("transitionBefore")) {
            json::number_or_bool(p.clip.get("transitionBefore")).unwrap_or(0.0)
        } else {
            0.0
        };
        let before = json::round(before_secs * r);
        let outgoing: Vec<usize> = by_track
            .get(&p.track_id)
            .into_iter()
            .flatten()
            .copied()
            .filter(|&o| placed[o].item_id != p.item_id && placed[o].s + placed[o].d == p.s)
            .collect();
        let match_name = if truthy(p.clip.get("transitionMatchName")) {
            json::show(&p.clip["transitionMatchName"])
        } else {
            "Constant Power".into()
        };
        let resolve_name = items::splice_fade(&match_name);
        let mut problem = items::transition_problem(resolve_name.unwrap_or(&match_name), frames, rate);
        if problem.is_none() && json::s(p.clip.get("transition")) != Some("dissolve") {
            problem = Some("a fade at the start of a clip is not a crossfade between two clips".into());
        }
        if problem.is_none() && outgoing.len() != 1 {
            problem = Some("it does not sit between two clips that meet".into());
        }
        if problem.is_none() && before != items::frames_before(frames) {
            problem = Some(format!(
                "it is not centred on the cut the way Resolve centres one ({} frames before it)",
                items::frames_before(frames)
            ));
        }
        if problem.is_none() {
            let other = &placed[outgoing[0]];
            let after = frames - before;
            if (other.new.is_none() && other.view.is_none()) || p.view.is_none() {
                problem = Some("the media its neighbours play cannot be read".into());
            } else if p.i < before {
                problem = Some("the incoming clip has too few frames before its in point".into());
            } else {
                let ov = other.view.as_ref().expect("checked");
                let available = if ov.picture && other.kind == "video" {
                    ov.frames.unwrap_or(0)
                } else {
                    ov.sound_frames.unwrap_or(0)
                };
                if other.i + other.d + after > available {
                    problem = Some("the outgoing clip has too few frames after its out point".into());
                } else if after > p.d || before > other.d {
                    problem = Some("it is longer than one of its clips".into());
                }
            }
        }
        (problem, frames, before, resolve_name)
    }

    fn asked(clip: &Map<String, Json>, rate: Frac) -> Option<(String, i64, i64, Option<String>)> {
        let style = clip.get("transition").cloned().unwrap_or(Json::Null);
        let dur = json::number_or_bool(clip.get("transitionDuration")).unwrap_or(0.0);
        if style.is_null() || style == "none" || dur.is_nan() || dur <= 0.0 {
            return None;
        }
        let r = rate.f64();
        let before = if truthy(clip.get("transitionBefore")) {
            json::number_or_bool(clip.get("transitionBefore")).unwrap_or(0.0)
        } else {
            0.0
        };
        let matched = if json::s(clip.get("type")) == Some("audio") {
            Some(clip.get("transitionMatchName").map(json::show).unwrap_or("None".into()))
        } else {
            None
        };
        Some((json::show(&style), json::round(dur * r), json::round(before * r), matched))
    }

    fn as_read(row: &Row, kind: &str, s: f64, d: f64, cut: f64) -> Option<(String, i64, i64, Option<String>)> {
        let pretty = rows::text(row, "PrettyType");
        let (style, matched) = if kind == "audio" {
            ("dissolve".to_string(), Some(pretty.and_then(importer::audio_fade).map_or("None".into(), str::to_string)))
        } else {
            let style = match pretty {
                None | Some("Cross Dissolve") => if cut == s { "fade" } else { "dissolve" }.to_string(),
                Some(p) => p.to_string(),
            };
            (style, None)
        };
        let before = if style != "fade" { json::round(cut - s) } else { 0 };
        Some((style, json::round(d), before, matched))
    }

    fn work(&self, item_id: &str, row: &Row) -> SResult<Vec<String>> {
        let mut out: BTreeSet<String> = BTreeSet::new();
        for (table, cols) in &self.seed.columns {
            if table != "Sm2TiItem" && cols.iter().any(|c| c == "Sm2TiItem_id") {
                let found: Option<i64> = self
                    .seed
                    .conn
                    .query_row(&format!("SELECT 1 FROM {} WHERE Sm2TiItem_id = ? LIMIT 1", q(table)), [item_id], |r| {
                        r.get(0)
                    })
                    .ok();
                if found.is_some() {
                    out.insert(table.clone());
                }
            }
        }
        for (column, tag) in items::LATER_COLUMNS {
            if rows::present(row, column) {
                out.insert(tag.into());
            }
        }
        if !self.seed.rows("BtLockableBlob", "BlobOwner = ?", &[&item_id])?.is_empty() {
            out.insert("markers".into());
        }
        if !self.seed.rows("Sm2TiItem", "Sm2TiItem_Owner_id = ?", &[&item_id])?.is_empty() {
            out.insert("owned items".into());
        }
        Ok(out.into_iter().collect())
    }

    fn delete(
        &mut self,
        item_id: &str,
        row: &Row,
        name: &str,
        transition: bool,
        removed: bool,
        changed: bool,
    ) -> SResult<bool> {
        let work = self.work(item_id, row)?;
        let place = format!("{name} · {}", rows::filled(row, "Name").unwrap_or("Item"));
        if !work.is_empty() {
            self.report.at(
                NOT_WRITTEN,
                "Deleted clips that carry Resolve work (grade, Fusion, effects, markers): Splice does not delete them, \
                 so they stay in the Resolve timeline",
                format!("{place} ({})", work.join(", ")),
            );
            self.kept_decorated.insert(item_id.into());
            return Ok(false);
        }
        self.deletes.push(item_id.into());
        self.operations.insert("remove_items".into());
        if changed {
            return Ok(true);
        }
        let what = if transition {
            if removed { "Transitions removed in Splice" } else { "Transitions removed because their cut changed" }
        } else {
            "Clips deleted"
        };
        self.report.at(EXACT, what, place);
        Ok(true)
    }

    fn shift(&mut self, item_id: &str, row: &Row) -> SResult<()> {
        let text = rows::pystr(rows::get(row, "Start"));
        let (whole, rest) = match text.split_once('|') {
            Some((w, f)) => (w.to_string(), Some(f.to_string())),
            None => (text.clone(), None),
        };
        let Ok(w) = whole.trim().parse::<i64>() else {
            return Err(SaveError::write(
                "An item of the timeline has an unreadable start, so the start timecode cannot be changed.",
            ));
        };
        let Some(w) = w.checked_add(self.delta) else {
            return Err(SaveError::write(
                "An item of the timeline starts too far out for the start timecode to be changed.",
            ));
        };
        let moved = format!("{}{}", w, rest.map(|f| format!("|{f}")).unwrap_or_default());
        self.update("Sm2TiItem", item_id, "Start", Value::Text(moved));
        Ok(())
    }

    fn transitions(&mut self, placed: &[Placed], timeline: &Timeline, name: &str) -> SResult<Vec<TransitionOut>> {
        let mut out: Vec<TransitionOut> = Vec::new();
        let mut by_track: HashMap<String, Vec<usize>> = HashMap::new();
        for (n, p) in placed.iter().enumerate() {
            by_track.entry(p.track_id.clone()).or_default().push(n);
        }
        let mut kept: HashSet<String> = HashSet::new();
        let mut replaced: HashSet<String> = HashSet::new();
        let mut carriers: HashMap<String, usize> = HashMap::new();
        for (n, p) in placed.iter().enumerate() {
            if truthy(p.clip.get("resolveTransitionId")) {
                carriers.insert(json::key(p.clip.get("resolveTransitionId")), n);
            }
        }
        let touched: HashSet<String> = self
            .updates
            .iter()
            .filter(|u| ["Start", "Duration", "In", "Sm2TiTrack_id"].iter().any(|c| u.2.contains_key(*c)))
            .map(|u| u.1.clone())
            .collect();
        let mut kept_spans: HashMap<String, Vec<(f64, f64, String)>> = HashMap::new();
        // clip id -> (seed item, kind, track, row, s, d, place)
        let mut pending: Vec<(String, (String, &'static str, String, Row, f64, f64, String))> = Vec::new();
        let delta = self.delta;
        macro_rules! keep {
            ($item:expr, $kind:expr, $track:expr, $row:expr, $s:expr, $d:expr) => {{
                let (item_id, kind, track_id, row, s, d): (&String, &'static str, &String, &Row, f64, f64) =
                    ($item, $kind, $track, $row, $s, $d);
                kept.insert(item_id.clone());
                out.push(TransitionOut {
                    id: item_id.clone(),
                    track: track_id.clone(),
                    start: whole_frames(row, "Start") + delta,
                    duration: json::round(d),
                    seed: true,
                    pretty: rows::text(row, "PrettyType").map(str::to_string),
                    kind,
                });
                kept_spans.entry(track_id.clone()).or_default().push((s, s + d, item_id.clone()));
                if delta != 0 {
                    self.shift(item_id, row)?;
                }
            }};
        }
        for (item_id, kind, track_id, row) in &timeline.items {
            if rows::text(row, "DbType") != Some(items::TRANSITION) {
                continue;
            }
            let s = seed_frames(row, "Start").map(|s| s + delta as f64);
            let d = seed_frames(row, "Duration");
            let neighbours: Vec<usize> = by_track.get(track_id).cloned().unwrap_or_default();
            let order = timeline.order.get(track_id).cloned().unwrap_or_default();
            let at = order.iter().position(|x| x == item_id);
            let around = [
                at.filter(|&a| a > 0).map(|a| order[a - 1].clone()),
                at.filter(|&a| a + 1 < order.len()).map(|a| order[a + 1].clone()),
            ];
            let fade = !timeline.joins_two(track_id, row);
            let placed_ids: HashSet<&String> = neighbours.iter().map(|&n| &placed[n].item_id).collect();
            let meets = if delta == 0
                && around.iter().all(|n| n.as_ref().is_some_and(|n| placed_ids.contains(n) && !touched.contains(n)))
            {
                true
            } else {
                match (s, d) {
                    (Some(s), Some(d)) => neighbours.iter().any(|&e| {
                        let es = placed[e].s as f64;
                        // A fade at the head or the foot of a clip has one side only: it stays while
                        // that clip edge stays where it was. (A dissolve that lost a side does not.)
                        fade && (es == s || (placed[e].s + placed[e].d) as f64 == s + d)
                            || (es <= s + d
                                && s <= es
                                && neighbours.iter().any(|&o| o != e && (placed[o].s + placed[o].d) as f64 == es))
                    }),
                    _ => false,
                }
            };
            // A transition the import never showed (a track past the limit, an unreadable position)
            // is not Splice's to remove.
            if !timeline.imported_track(track_id) || s.is_none() || d.is_none() {
                keep!(item_id, *kind, track_id, row, s.unwrap_or(0.0), d.unwrap_or(0.0));
                continue;
            }
            let carrier = carriers.get(item_id).copied();
            let removed = carrier.is_some_and(|c| {
                let t = placed[c].clip.get("transition");
                t.is_none() || t == Some(&Json::Null) || t == Some(&Json::from("none"))
            });
            let place = format!("{name} · {}", rows::filled(row, "PrettyType").unwrap_or("Transition"));
            if meets
                && !removed
                && let (Some(c), Some(sv), Some(dv)) = (carrier, s, d)
            {
                let asked = Self::asked(&placed[c].clip, timeline.rate);
                let seen =
                    Self::as_read(row, kind, (whole_frames(row, "Start") + delta) as f64, dv, placed[c].s as f64);
                if asked.is_some() && asked != seen {
                    let mut problem = if *kind == "audio" && asked.as_ref().is_some_and(|a| a.0 == "dissolve") {
                        self.crossfade_gate(&placed[c], &by_track, placed, timeline.rate).0
                    } else {
                        Some("picture transitions are not written (no Resolve sample proves their rows)".to_string())
                    };
                    if problem.is_none() && !self.work(item_id, row)?.is_empty() {
                        problem = Some("the Resolve transition carries other Resolve work".into());
                    }
                    let at_s = json::number_or_bool(placed[c].clip.get("start")).unwrap_or(0.0);
                    match problem {
                        None => {
                            let cid = json::key(placed[c].clip.get("id"));
                            pending.retain(|(k, _)| *k != cid);
                            pending.push((
                                cid.clone(),
                                (
                                    item_id.clone(),
                                    *kind,
                                    track_id.clone(),
                                    row.clone(),
                                    sv,
                                    dv,
                                    format!("{place} at {at_s:.2} s"),
                                ),
                            ));
                            replaced.insert(cid);
                            continue;
                        }
                        Some(problem) => {
                            self.report.at(
                                NOT_WRITTEN,
                                &format!(
                                    "Changes to Resolve transitions (length, alignment or kind) not written: the \
                                     transition stays as it is in Resolve ({problem})"
                                ),
                                format!("{place} at {at_s:.2} s"),
                            );
                        }
                    }
                }
            }
            if meets && !removed {
                keep!(item_id, *kind, track_id, row, s.unwrap_or(0.0), d.unwrap_or(0.0));
                if carrier.is_none() && !rows::text(row, "PrettyType").is_some_and(|p| items::SOUND_PRETTY.contains(&p))
                {
                    self.report.at(EXACT, "Resolve transitions Splice does not show, kept on their cut", place);
                }
            } else {
                self.delete(item_id, row, name, true, removed, false)?;
            }
        }
        let mut candidates: Vec<Candidate> = Vec::new();
        for (n, p) in placed.iter().enumerate() {
            let style = json::s(p.clip.get("transition"));
            let dur = json::number_or_bool(p.clip.get("transitionDuration")).unwrap_or(0.0);
            if let Some(other) =
                style.filter(|s| !matches!(*s, "dissolve" | "fade" | "none") && !dur.is_nan() && dur > 0.0)
            {
                // A style Resolve is not written (a wipe, a dip...) is said, not dropped.
                let what = if p.kind == "video" {
                    "Picture transitions other than a dissolve or a fade (Resolve gets a cut)"
                } else {
                    "Sound transitions other than a crossfade (Resolve gets a cut)"
                };
                self.report.at(
                    NOT_WRITTEN,
                    what,
                    format!(
                        "{name} · {} at {:.2} s ({other})",
                        if truthy(p.clip.get("title")) { json::show(&p.clip["title"]) } else { "Clip".into() },
                        json::number_or_bool(p.clip.get("start")).unwrap_or(0.0)
                    ),
                );
                continue;
            }
            if !matches!(style, Some("dissolve") | Some("fade")) || dur.is_nan() || dur <= 0.0 {
                continue;
            }
            let seed_id = json::key(p.clip.get("resolveTransitionId"));
            if kept.contains(&seed_id) {
                continue;
            }
            let place = format!(
                "{name} · {} at {:.2} s",
                if truthy(p.clip.get("title")) { json::show(&p.clip["title"]) } else { "Clip".into() },
                json::number_or_bool(p.clip.get("start")).unwrap_or(0.0)
            );
            let r = timeline.rate.f64();
            let frames = json::round(dur * r);
            let before_secs = if truthy(p.clip.get("transitionBefore")) {
                json::number_or_bool(p.clip.get("transitionBefore")).unwrap_or(0.0)
            } else {
                0.0
            };
            let before = json::round(before_secs * r);
            let span = ((p.s - before) as f64, (p.s - before + frames) as f64);
            let on_cut: Vec<(f64, f64, String)> = kept_spans
                .get(&p.track_id)
                .into_iter()
                .flatten()
                .filter(|k| k.0 < span.1 && span.0 < k.1)
                .cloned()
                .collect();
            let cid = json::key(p.clip.get("id"));
            if !on_cut.is_empty() && !replaced.contains(&cid) {
                let seen = timeline.item(&on_cut[0].2).and_then(|(_, _, _, srow)| {
                    Self::as_read(
                        srow,
                        p.kind,
                        (whole_frames(srow, "Start") + delta) as f64,
                        on_cut[0].1 - on_cut[0].0,
                        p.s as f64,
                    )
                });
                if Self::asked(&p.clip, timeline.rate) != seen {
                    self.report.at(
                        NOT_WRITTEN,
                        "Transitions on a cut that keeps a Resolve transition (the Resolve one stays as it is; a second one \
                         is not added)",
                        place,
                    );
                }
                continue;
            }
            if p.kind == "video" {
                self.report.at(
                    NOT_WRITTEN,
                    "Picture transitions and fades (no Resolve sample proves their rows)",
                    place,
                );
                continue;
            }
            let (problem, frames, _before, resolve_name) = self.crossfade_gate(p, &by_track, placed, timeline.rate);
            if let Some(problem) = problem {
                self.report.at(
                    NOT_WRITTEN,
                    &format!("Sound crossfades Resolve cannot take as written ({problem})"),
                    place,
                );
                continue;
            }
            let start = p.s - items::frames_before(frames);
            let _ = n;
            candidates.push(Candidate {
                clip: p.clip.clone(),
                track: p.track_id.clone(),
                s: p.s,
                frames,
                name: resolve_name.expect("gated"),
                span: (start as f64, (start + frames) as f64),
                place,
            });
        }
        // A linked sound comes in with its picture's transition; Resolve gets neither, so both are
        // named (unless Resolve keeps the picture's as it was).
        let clips: Vec<Json> = placed.iter().map(|p| Json::Object(p.clip.clone())).collect();
        let heard = splice_audio::follow::sounds_in(&clips, timeline.rate.f64());
        for (p, h) in placed.iter().zip(heard) {
            let Some(Ok(h)) = h.filter(|_| p.kind == "audio") else { continue };
            // (A dip no sound leads up to is heard as a crossfade from nothing, and is a dip by name.)
            let told = p.clip.get("audioTransition").is_some_and(|t| !t.is_null() && t != "auto");
            let Some(picture) = h.follows.filter(|_| !told).and_then(|n| placed.get(n)) else { continue };
            if !kept.contains(&json::key(picture.clip.get("resolveTransitionId"))) {
                self.report.at(
                    NOT_WRITTEN,
                    if picture.clip.get("transition").is_none_or(|t| t != "fade") {
                        "Sound crossfades that follow a picture transition (the sound cuts in Resolve)"
                    } else {
                        "Sound dips that follow a picture transition (the sound cuts in Resolve)"
                    },
                    format!(
                        "{name} · {} at {:.2} s",
                        if truthy(p.clip.get("title")) { json::show(&p.clip["title"]) } else { "Clip".into() },
                        json::number_or_bool(p.clip.get("start")).unwrap_or(0.0)
                    ),
                );
            }
        }
        let offered: HashSet<String> = candidates.iter().map(|c| json::key(c.clip.get("id"))).collect();
        let unoffered: Vec<String> = pending.iter().map(|(k, _)| k.clone()).filter(|k| !offered.contains(k)).collect();
        let restore = |this: &mut Self,
                       pending: &mut Vec<(String, (String, &'static str, String, Row, f64, f64, String))>,
                       kept: &mut HashSet<String>,
                       kept_spans: &mut HashMap<String, Vec<(f64, f64, String)>>,
                       out: &mut Vec<TransitionOut>,
                       clip_id: &str,
                       why: &str|
         -> SResult<bool> {
            let Some(pos) = pending.iter().position(|(k, _)| k == clip_id) else { return Ok(false) };
            let (_, (item_id, kind, track_id, row, s, d, place)) = pending.remove(pos);
            kept.insert(item_id.clone());
            out.push(TransitionOut {
                id: item_id.clone(),
                track: track_id.clone(),
                start: whole_frames(&row, "Start") + delta,
                duration: json::round(d),
                seed: true,
                pretty: rows::text(&row, "PrettyType").map(str::to_string),
                kind,
            });
            kept_spans.entry(track_id.clone()).or_default().push((s, s + d, item_id.clone()));
            if delta != 0 {
                this.shift(&item_id, &row)?;
            }
            this.report.at(
                NOT_WRITTEN,
                &format!(
                    "Changes to Resolve transitions (length, alignment or kind) not written: the transition stays as it is \
                     in Resolve ({why})"
                ),
                place,
            );
            Ok(true)
        };
        for clip_id in unoffered {
            restore(
                self,
                &mut pending,
                &mut kept,
                &mut kept_spans,
                &mut out,
                &clip_id,
                "the new crossfade could not be written",
            )?;
        }
        let mut accepted = candidates.clone();
        let overlap_hook = self.hooks.first_overlap;
        let mut calls = 0;
        loop {
            let spans: Vec<(String, (f64, f64))> = accepted.iter().map(|c| (c.track.clone(), c.span)).collect();
            let found = match overlap_hook {
                Some(h) => h(calls, &spans, &kept_spans),
                None => first_overlap(&spans, &kept_spans),
            };
            calls += 1;
            let Some(bad) = found else { break };
            let c = accepted.remove(bad);
            let cid = json::key(c.clip.get("id"));
            if !restore(
                self,
                &mut pending,
                &mut kept,
                &mut kept_spans,
                &mut out,
                &cid,
                "it would overlap another transition on this track",
            )? {
                self.report.at(
                    NOT_WRITTEN,
                    "Sound crossfades Resolve cannot take as written (it would overlap another transition on this track)",
                    c.place.clone(),
                );
            }
        }
        for (_, (seed_item, _k, _t, row, _s, _d, _place)) in pending.clone() {
            self.delete(&seed_item, &row, name, true, false, true)?;
        }
        for c in accepted {
            let transition_id = self.fresh();
            let (row, _join) =
                items::author_transition(c.name, &c.track, 0, c.s, c.frames, timeline.rate, &transition_id)?;
            self.inserts.push(("Sm2TiItem".into(), row));
            out.push(TransitionOut {
                id: transition_id,
                track: c.track.clone(),
                start: c.span.0 as i64,
                duration: c.frames,
                seed: false,
                pretty: items::sound_kind(c.name).map(str::to_string),
                kind: "audio",
            });
            self.operations.insert("add_sound_transitions".into());
            if replaced.contains(&json::key(c.clip.get("id"))) {
                self.report.at(
                    EXACT,
                    "Resolve sound crossfades changed (length or kind): written anew the way Resolve writes one, centred \
                     on the cut",
                    c.place,
                );
            } else {
                self.report.at(EXACT, "Sound crossfades (Cross Fade 0 dB or +3 dB, centred on the cut)", c.place);
            }
        }
        Ok(out)
    }

    fn orders(
        &mut self,
        placed: &[Placed],
        transitions: &[TransitionOut],
        timeline: &Timeline,
        start: i64,
    ) -> SResult<()> {
        let kept = self.kept_decorated.clone();
        let mut tracks: Vec<(String, Vec<(f64, u8, String, f64)>)> =
            timeline.track_ids().into_iter().map(|t| (t, Vec::new())).collect();
        let mut handled: HashSet<String> = placed.iter().map(|p| p.item_id.clone()).collect();
        handled.extend(transitions.iter().map(|t| t.id.clone()));
        handled.extend(self.deletes.iter().cloned());
        let push = |tracks: &mut Vec<(String, Vec<(f64, u8, String, f64)>)>, track: &str, e: (f64, u8, String, f64)| {
            if let Some((_, l)) = tracks.iter_mut().find(|(t, _)| t == track) {
                l.push(e);
            }
        };
        for p in placed {
            push(&mut tracks, &p.track_id, (p.s as f64, 1, p.item_id.clone(), (p.s + p.d) as f64));
        }
        for t in transitions {
            push(&mut tracks, &t.track, (t.start as f64, 0, t.id.clone(), (t.start + t.duration) as f64));
        }
        for (item_id, _kind, track_id, row) in &timeline.items {
            if handled.contains(item_id) && !kept.contains(item_id) {
                continue;
            }
            let mut s = seed_frames(row, "Start");
            let d = seed_frames(row, "Duration");
            if s.is_some() && self.delta != 0 {
                s = s.map(|v| v + self.delta as f64);
                self.shift(item_id, row)?;
            }
            let is_clip = rows::text(row, "DbType") != Some(items::TRANSITION);
            push(
                &mut tracks,
                track_id,
                (s.unwrap_or(-1.0), if is_clip { 1 } else { 0 }, item_id.clone(), s.unwrap_or(0.0) + d.unwrap_or(0.0)),
            );
        }
        let mut touched: HashSet<String> = self
            .updates
            .iter()
            .filter(|u| u.2.contains_key("Start") || u.2.contains_key("Sm2TiTrack_id"))
            .map(|u| u.1.clone())
            .collect();
        touched.extend(self.deletes.iter().cloned());
        touched.extend(self.inserts.iter().map(|(_, r)| rows::pystr(rows::get(r, "Sm2TiItem_id"))));
        for (track_id, mut entries) in tracks {
            let seed = timeline.order.get(&track_id).cloned().unwrap_or_default();
            let seed_order: HashMap<&String, usize> = seed.iter().enumerate().map(|(n, i)| (i, n)).collect();
            entries.sort_by(|a, b| {
                a.0.partial_cmp(&b.0)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then(a.1.cmp(&b.1))
                    .then(
                        seed_order
                            .get(&a.2)
                            .copied()
                            .unwrap_or(seed_order.len())
                            .cmp(&seed_order.get(&b.2).copied().unwrap_or(seed_order.len())),
                    )
                    .then(a.2.cmp(&b.2))
            });
            let mut clips: Vec<&(f64, u8, String, f64)> = entries.iter().filter(|e| e.1 == 1 && e.0 >= 0.0).collect();
            clips.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
            for w in clips.windows(2) {
                if w[1].0 < w[0].3 - EPSILON {
                    return Err(SaveError::write(format!(
                        "Two clips overlap on one track of “{}” after the edit (at frame {}); Resolve keeps one clip per \
                         place on a track.",
                        timeline.name,
                        w[1].0 as i64 - start
                    )));
                }
            }
            let order: Vec<String> = entries.iter().map(|e| e.2.clone()).collect();
            let same_set = order.iter().collect::<HashSet<_>>() == seed.iter().collect::<HashSet<_>>();
            if order != seed && (!same_set || order.iter().any(|o| touched.contains(o)) || self.delta != 0) {
                self.track_orders.retain(|(t, _)| *t != track_id);
                self.track_orders.push((track_id, order));
            }
        }
        Ok(())
    }

    fn timeline_changed(&self, timeline: &Timeline) -> bool {
        let tracks: HashSet<String> = timeline.track_ids().into_iter().collect();
        self.track_orders.iter().any(|(t, _)| tracks.contains(t))
            || self.updates.iter().any(|u| {
                timeline.item(&u.1).is_some()
                    && ["Start", "Duration", "Sm2TiTrack_id"].iter().any(|c| u.2.contains_key(*c))
            })
            || self.deletes.iter().any(|d| timeline.item(d).is_some())
    }

    // -- the project's own changes ------------------------------------------------------

    /// Change the copy's rows in one transaction; returns the new project id.
    pub fn apply(&mut self, project_name: &str) -> SResult<String> {
        let project_id = self.fresh();
        let conn = &self.seed.conn;
        conn.execute_batch("BEGIN IMMEDIATE")
            .map_err(|e| SaveError::write(format!("Writing the project failed ({e}); nothing was placed.")))?;
        let result = (|| -> SResult<()> {
            for (table, columns) in &self.seed.columns {
                for column in columns {
                    conn.execute(
                        &format!(
                            "UPDATE {} SET {} = ? WHERE typeof({}) = 'text' AND {} = ?",
                            q(table),
                            q(column),
                            q(column),
                            q(column)
                        ),
                        [&project_id, &self.seed.project_id],
                    )?;
                }
            }
            conn.execute("UPDATE SM_Project SET ProjectName = ?", [project_name])?;
            for (timeline, name) in &self.renames {
                conn.execute("UPDATE Sm2Timeline SET Name = ? WHERE Sm2Timeline_id = ?", [name, &timeline.id])?;
                if let Some(m) = &timeline.media {
                    conn.execute("UPDATE Sm2MpMedia SET Name = ? WHERE Sm2MpMedia_id = ?", [name, m])?;
                }
            }
            self.remove_media()?;
            for (_, authored) in &self.authored {
                let Some(a) = authored else { continue };
                for table in mediapool::MEDIA_TABLES {
                    for row in a.rows.iter().filter(|(t, _)| *t == table).flat_map(|(_, r)| r) {
                        self.seed.insert(table, row)?;
                    }
                }
            }
            // Only now is every bin's list final: what was taken out and what was put in.
            self.renumber_media()?;
            for item_id in &self.deletes {
                conn.execute("DELETE FROM Sm2TiItem WHERE Sm2TiItem_id = ?", [item_id])?;
                conn.execute("DELETE FROM Sm2TiItem_Sm2TiTrack WHERE DbAssociate = ?", [item_id])?;
            }
            for (table, row) in &self.inserts {
                self.seed.insert(table, row)?;
            }
            for (table, rid, values) in &self.updates {
                self.seed.update(table, rid, values)?;
            }
            for (track_id, values) in &self.track_updates {
                self.seed.update("Sm2TiTrack", track_id, values)?;
            }
            for (track_id, order) in &self.track_orders {
                conn.execute(
                    "DELETE FROM Sm2TiItem_Sm2TiTrack WHERE DbOwner = ? AND DbPropertyName = 'Items'",
                    [track_id],
                )?;
                for (index, item_id) in order.iter().enumerate() {
                    let row = rows::row(vec![
                        ("DbOwner", rows::t(track_id.clone())),
                        ("DbAssociate", rows::t(item_id.clone())),
                        ("DbPropertyName", rows::t("Items")),
                        ("DbIndex", Value::Integer(index as i64)),
                    ]);
                    self.seed.insert("Sm2TiItem_Sm2TiTrack", &row)?;
                }
            }
            for (sequence_id, start, timeline) in &self.sequence_updates {
                let extents = self.extents(timeline, *start)?;
                conn.execute(
                    "UPDATE Sm2Sequence SET MediaExtents = ? WHERE Sm2Sequence_id = ?",
                    rusqlite::params![extents, sequence_id],
                )?;
            }
            Ok(())
        })();
        match result {
            Ok(()) => conn
                .execute_batch("COMMIT")
                .map_err(|e| SaveError::write(format!("Writing the project failed ({e}); nothing was placed.")))?,
            Err(e) => {
                let _ = conn.execute_batch("ROLLBACK");
                return Err(if e.class == "DatabaseError" {
                    SaveError::write(format!("Writing the project failed ({}); nothing was placed.", e.message))
                } else {
                    e
                });
            }
        }
        if integrity(conn)? != ["ok"] {
            return Err(SaveError::write("The written project fails SQLite's integrity check; nothing was placed."));
        }
        Ok(project_id)
    }

    fn extents(&self, timeline: &Timeline, start: i64) -> SResult<Vec<u8>> {
        let rate = timeline.rate.f64();
        let mut ends: Vec<f64> = Vec::new();
        for track_id in timeline.track_ids() {
            for row in self.seed.rows("Sm2TiItem", "Sm2TiTrack_id = ?", &[&track_id])? {
                if let (Some(s), Some(d)) = (seed_frames(&row, "Start"), seed_frames(&row, "Duration")) {
                    ends.push(s + d);
                }
            }
        }
        let start_seconds = if start != timeline.start { start as f64 / rate } else { timeline.start_seconds };
        let length =
            if ends.is_empty() { 0.0 } else { ends.iter().cloned().fold(f64::MIN, f64::max) / rate - start_seconds };
        let mut out = start_seconds.to_le_bytes().to_vec();
        out.extend(length.to_le_bytes());
        Ok(out)
    }

    fn remove_media(&self) -> SResult<()> {
        let conn = &self.seed.conn;
        for clip in &self.removed_media {
            for (table, list) in clip.tables() {
                let key = format!("{table}_id");
                for row in list {
                    if row.contains_key(&key) {
                        conn.execute(
                            &format!("DELETE FROM {} WHERE {} = ?", q(table), q(&key)),
                            [rows::get(&row, &key)],
                        )?;
                    } else {
                        conn.execute(
                            &format!(
                                "DELETE FROM {} WHERE DbOwner = ? AND DbAssociate = ? AND DbPropertyName = ?",
                                q(table)
                            ),
                            [
                                rows::get(&row, "DbOwner"),
                                rows::get(&row, "DbAssociate"),
                                rows::get(&row, "DbPropertyName"),
                            ],
                        )?;
                    }
                }
            }
        }
        Ok(())
    }

    /// Every bin whose media list changed counts 0..n again, in the order it had (new clips last).
    fn renumber_media(&self) -> SResult<()> {
        let conn = &self.seed.conn;
        let mut folders: Vec<String> = Vec::new();
        let moved = self.removed_media.iter().map(|c| rows::pystr(rows::get(&c.folder_link, "DbOwner")));
        for f in moved.chain(self.authored.iter().filter_map(|(_, a)| a.as_ref()).filter_map(authored_folder).cloned())
        {
            if !folders.contains(&f) {
                folders.push(f);
            }
        }
        for folder in folders {
            let links = self.seed.rows(
                "Sm2MpFolder_Sm2MpMedia",
                "DbOwner = ? AND DbPropertyName = 'MediaVec' ORDER BY DbIndex, rowid",
                &[&folder],
            )?;
            for (index, link) in links.iter().enumerate() {
                if rows::int(link, "DbIndex") != Some(index as i64) {
                    conn.execute(
                        "UPDATE Sm2MpFolder_Sm2MpMedia SET DbIndex = ? WHERE DbOwner = ? AND DbAssociate = ? AND \
                         DbPropertyName = 'MediaVec'",
                        rusqlite::params![index as i64, folder, rows::get(link, "DbAssociate")],
                    )?;
                }
            }
        }
        Ok(())
    }
}

/// The bin an authored clip is placed in.
fn authored_folder(a: &AuthoredClip) -> Option<&String> {
    let (_, rows) = a.rows.iter().find(|(t, _)| *t == "Sm2MpFolder_Sm2MpMedia")?;
    match rows.first()?.get("DbOwner")? {
        Value::Text(t) => Some(t),
        _ => None,
    }
}

fn components(placed: &[Placed]) -> HashMap<String, BTreeSet<String>> {
    let ids: Vec<&String> = placed.iter().map(|p| &p.item_id).collect();
    let mut parent: HashMap<String, String> = ids.iter().map(|i| ((*i).clone(), (*i).clone())).collect();
    fn root(parent: &mut HashMap<String, String>, x: &str) -> String {
        let mut x = x.to_string();
        while parent[&x] != x {
            let up = parent[&parent[&x]].clone();
            parent.insert(x.clone(), up.clone());
            x = up;
        }
        x
    }
    for p in placed {
        for partner in p.partners.iter().flatten() {
            if parent.contains_key(partner) {
                let a = root(&mut parent, &p.item_id);
                let b = root(&mut parent, partner);
                parent.insert(a, b);
            }
        }
    }
    let mut groups: HashMap<String, BTreeSet<String>> = HashMap::new();
    for i in &ids {
        let r = root(&mut parent, i);
        groups.entry(r).or_default().insert((*i).clone());
    }
    let mut out = HashMap::new();
    for i in &ids {
        let r = root(&mut parent, i);
        out.insert((*i).clone(), groups[&r].clone());
    }
    out
}

/// Whether what Resolve knows of a pool item is not true of a measured file: a picture for a sound,
/// another picture size (however it is turned), or a length that is more than half a second off. (What either does not
/// say, says nothing.)
fn unlike(m: &super::importer::MediaInfo, facts: &Facts) -> bool {
    let of = |kind: &str| facts.streams.iter().find(|s| !s.attached_picture && s.t("codec_type") == Some(kind));
    let seconds = |s: &super::mediapool::Stream| {
        let (num, den) = s.t("time_base")?.split_once('/')?;
        let unit = num.parse::<f64>().ok()? / den.parse::<f64>().ok()?;
        s.i("duration_ts").filter(|t| *t > 0).map(|t| t as f64 * unit).filter(|t| t.is_finite())
    };
    let turned = |(w, h): (i64, i64)| (w.min(h), w.max(h));
    let video = of("video");
    let size = video.and_then(|s| Some((s.i("width")?, s.i("height")?)));
    let known = m.resolution.map(|(w, h)| (i64::from(w), i64::from(h)));
    let length = match video {
        Some(_) => m.frames.zip(m.rate).filter(|(n, r)| *n > 0 && *r > 0.0).map(|(n, r)| n as f64 / r),
        None => m.audio_seconds.filter(|s| *s > 0.0),
    };
    let measured = video.or_else(|| of("audio")).and_then(seconds);
    let kind = matches!(m.kind, "video" | "audio") && (m.kind == "video") != video.is_some();
    kind || known.zip(size).is_some_and(|(a, b)| turned(a) != turned(b))
        || length.zip(measured).is_some_and(|(a, b)| (a - b).abs() > 0.5)
}

/// A path as the system that owns it compares names: Windows ignores case and takes `/` for `\`,
/// and does not keep dots or spaces at the end of a name.
fn path_key(path: &str, windows: bool) -> String {
    if !windows {
        return path.to_string();
    }
    path.replace('/', "\\")
        .split('\\')
        .map(|part| part.trim_end_matches(['.', ' ']).to_lowercase())
        .collect::<Vec<_>>()
        .join("\\")
}

/// Whether two local paths are the one file.
fn same_file(a: &str, b: &str) -> bool {
    a == b || std::fs::canonicalize(a).ok().zip(std::fs::canonicalize(b).ok()).is_some_and(|(x, y)| x == y)
}

/// Whether a clip's retime map really retimes it: the importer's own decoder tells (a map of any
/// length that is an identity map plays at full speed), and one it cannot read counts as a retime.
fn is_retimed(row: &Row) -> bool {
    match rows::get(row, "MediaTimemapBA") {
        Value::Null => false,
        Value::Blob(b) if b.is_empty() => false,
        Value::Blob(b) => !matches!(blobs::timemap(b), Ok(blobs::Timemap::Identity)),
        _ => true,
    }
}

fn imported_item(row: &Row, timeline: &Timeline) -> bool {
    let (Some(start), Some(duration)) = (seed_frames(row, "Start"), seed_frames(row, "Duration")) else { return false };
    if duration <= 0.0 || start < timeline.start as f64 {
        return false;
    }
    matches!(rows::text(row, "DbType"), Some("Sm2TiVideoClip") | Some("Sm2TiAudioClip") | Some("Sm2TiGenerator"))
}

/// A kind of file in a few words.
pub fn short_kind(kind: &Kind) -> String {
    let name = match kind.media.as_str() {
        "audio" => "sound",
        "video" => "picture",
        "still" => "still",
        other => other,
    };
    format!(
        ".{} {name}{}",
        kind.container,
        kind.codec.as_ref().filter(|c| !c.is_empty()).map(|c| format!(" ({c})")).unwrap_or_default()
    )
}

/// A kind's look in words.
pub fn look(kind: &Kind) -> String {
    let mut l: Vec<String> = kind.look.clone().unwrap_or_default();
    l.resize(6, "-".into());
    let (pix, space, transfer, primaries, range, rotation) = (&l[0], &l[1], &l[2], &l[3], &l[4], &l[5]);
    format!(
        "pixel format {pix}, colour space {space}, transfer {transfer}, primaries {primaries}, colour range {range}{}{}",
        if range == "-" { " (unset in the file)" } else { "" },
        if !["0", "-"].contains(&rotation.as_str()) { format!(", rotated {rotation}°") } else { String::new() }
    )
}

/// A template project: its one timeline is emptied and its media left out unless asked.
pub fn prepare_template(writer: &mut Writer, report_media: bool) -> SResult<usize> {
    let timelines: Vec<usize> =
        writer.model.timelines.iter().enumerate().filter(|(_, t)| t.kind == "timeline").map(|(i, _)| i).collect();
    if timelines.len() != 1 {
        return Err(SaveError::write(
            "Choose a template project with exactly one timeline (in Resolve: a new project with the settings you want \
             and one empty timeline, saved in this library).",
        ));
    }
    let entry = writer.model.timelines[timelines[0]].clone();
    let timeline = Timeline::new(writer.seed, &entry)?;
    for (item_id, _k, _t, row) in &timeline.items {
        if !matches!(rows::text(row, "DbType"), Some(items::PICTURE) | Some(items::SOUND) | Some(items::TRANSITION)) {
            return Err(SaveError::write(
                "The template's timeline holds titles, generators or other items Splice does not remove; choose a \
                 template with an empty timeline.",
            ));
        }
        if items::LATER_COLUMNS.iter().any(|(c, _)| rows::present(row, c))
            || !writer.seed.rows("BtLockableBlob", "BlobOwner = ?", &[item_id])?.is_empty()
        {
            return Err(SaveError::write(
                "The template's timeline holds clips with Resolve work (grades, Fusion, effects or markers); choose a \
                 template with an empty timeline.",
            ));
        }
    }
    if !writer.keep_template_media && report_media {
        writer.removed_media = writer.clips.iter().map(|(_, c)| c.clone()).collect();
        if !writer.removed_media.is_empty() {
            let n = writer.removed_media.len();
            writer.report.at(
                EXACT,
                "Template media left out of the new project (as you asked)",
                format!("{n} clip(s)"),
            );
        }
    }
    Ok(timelines[0])
}

/// The timeline entries of the model (for the save's lookups).
pub fn model_timelines<'m>(writer: &'m Writer) -> &'m [importer::Timeline<'m>] {
    &writer.model.timelines
}
