//! Save Splice timelines as a new project in a Resolve disk library (`resolve/save.py`).
//!
//! One path for the dialog's check and its save: the seed is copied into a staging folder (for a
//! check, Splice's own private folder; for a save, the library's staging folder on the projects'
//! file system), the writer changes the copy, the copy is verified, and only a save that passed
//! every check is moved into `Projects` with one rename ([`super::place`]). The checks after
//! writing: SQLite's integrity check and the seed's journal mode, page size and encoding kept;
//! every seed row the writer did not mean to change unchanged (compared row by row, the new
//! project id standing for the old); and the project read back with Splice's own reader, each
//! written timeline compared with what was meant.
//!
//! The reference never writes a `.drp`: a project opened from a `.drp` is saved as a new library
//! project whose seed is made from the `.drp` ([`super::drp_seed`]), and only when the user
//! allows unproven changes.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use rusqlite::Connection;
use serde_json::{Map, Value as Json, json};
use sha2::{Digest, Sha256};

use super::facts;
use super::importer;
use super::items;
use super::mediapool::{self, ClipRows, Facts};
use super::place::{self, Staging};
use super::rows::{self, Row, Value};
use super::source;
use super::writer::{self, EXACT, Expected, FactsFor, Report, SResult, SaveError, Seed, Timeline, Writer, strerror};
pub use super::writer::{Hooks, Step};

pub const MAX_TIMELINES: usize = 64;
pub const MAX_NEW_FILES: usize = 500;

// --------------------------------------------------------------------------- fingerprints

/// A row's key in a fingerprint.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Key {
    /// Its id (the project id masked).
    Id(String),
    /// A join row's owner, child and property.
    Join(String, String, String),
    /// Any other row, by its values.
    Other(String),
}

fn value_text(v: &Value) -> String {
    match v {
        Value::Null => "n".into(),
        Value::Integer(i) => format!("i{i}"),
        Value::Real(f) => format!("r{:016x}", f.to_bits()),
        Value::Text(s) => format!("t{s}"),
        Value::Blob(b) => format!("b{}", b.iter().map(|x| format!("{x:02x}")).collect::<String>()),
    }
}

fn masked(v: &Value, project_id: &str, new_id: Option<&str>) -> Value {
    match v {
        Value::Text(s) if s == project_id || Some(s.as_str()) == new_id => Value::Text("\u{0}project id".into()),
        other => other.clone(),
    }
}

fn digest(row: &Row, project_id: &str, new_id: Option<&str>) -> String {
    let mut h = Sha256::new();
    for (column, value) in row {
        h.update(column.as_bytes());
        h.update([0]);
        h.update(value_text(&masked(value, project_id, new_id)).as_bytes());
        h.update([1]);
    }
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

fn key_part(v: &Value, project_id: &str, new_id: Option<&str>) -> String {
    match v {
        Value::Text(s) if s == project_id || Some(s.as_str()) == new_id => "\u{0}project".into(),
        Value::Text(s) => s.clone(),
        other => format!("\u{0}{}", value_text(other)),
    }
}

/// Per table, per row key, the rows' digests (the project id masked everywhere).
pub type Fingerprint = BTreeMap<String, HashMap<Key, Vec<String>>>;

/// `{table: {key: digests}}` of every row of a database.
pub fn fingerprint(conn: &Connection, project_id: &str, new_id: Option<&str>) -> SResult<Fingerprint> {
    let tables: Vec<String> = {
        let mut st = conn.prepare("SELECT name FROM sqlite_master WHERE type='table'")?;
        st.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?
    };
    let mut out = Fingerprint::new();
    for table in tables {
        let mut st = conn.prepare(&format!("SELECT * FROM \"{}\"", table.replace('"', "\"\"")))?;
        let names: Vec<String> = st.column_names().map(|s| s.to_string()).collect();
        let mut rows_out: HashMap<Key, Vec<String>> = HashMap::new();
        let mut q = st.query([])?;
        while let Some(r) = q.next()? {
            let mut row = Row::new();
            for (i, n) in names.iter().enumerate() {
                row.insert(n.clone(), r.get::<_, Value>(i)?);
            }
            let id = format!("{table}_id");
            let key = if let Some(v) = row.get(&id) {
                Key::Id(key_part(v, project_id, new_id))
            } else if ["DbOwner", "DbAssociate", "DbPropertyName"].iter().all(|c| row.contains_key(*c)) {
                Key::Join(
                    key_part(&row["DbOwner"], project_id, new_id),
                    key_part(&row["DbAssociate"], project_id, new_id),
                    key_part(&row["DbPropertyName"], project_id, new_id),
                )
            } else {
                Key::Other(row.iter().map(|(k, v)| format!("{k}={}", value_text(v))).collect::<Vec<_>>().join("\u{1f}"))
            };
            rows_out.entry(key).or_default().push(digest(&row, project_id, new_id));
        }
        out.insert(table, rows_out);
    }
    Ok(out)
}

/// What a finished writer meant to change (owned, so the seed can be closed).
pub struct Plan {
    /// Expectations per timeline.
    pub expected: Vec<Expected>,
    /// Updated rows.
    pub updates: Vec<(String, String, Row)>,
    /// Deleted items.
    pub deletes: Vec<String>,
    /// Inserted rows.
    pub inserts: Vec<(String, Row)>,
    /// Re-ordered tracks.
    pub track_orders: Vec<String>,
    /// Updated tracks.
    pub track_updates: Vec<String>,
    /// Updated sequences.
    pub sequence_updates: Vec<String>,
    /// Renamed timelines (id, media id).
    pub renames: Vec<(String, Option<String>)>,
    /// Media left out.
    pub removed_media: Vec<ClipRows>,
    /// Media authored.
    pub authored: Vec<(String, Option<mediapool::AuthoredClip>)>,
    /// Operations.
    pub operations: BTreeSet<String>,
}

impl Plan {
    fn of(w: &mut Writer) -> Plan {
        Plan {
            expected: std::mem::take(&mut w.expected),
            updates: std::mem::take(&mut w.updates),
            deletes: std::mem::take(&mut w.deletes),
            inserts: std::mem::take(&mut w.inserts),
            track_orders: w.track_orders.iter().map(|(t, _)| t.clone()).collect(),
            track_updates: w.track_updates.iter().map(|(t, _)| t.clone()).collect(),
            sequence_updates: w.sequence_updates.iter().map(|(s, _, _)| s.clone()).collect(),
            renames: w.renames.iter().map(|(t, _)| (t.id.clone(), t.media.clone())).collect(),
            removed_media: std::mem::take(&mut w.removed_media),
            authored: std::mem::take(&mut w.authored),
            operations: std::mem::take(&mut w.operations),
        }
    }
}

/// Every seed row the writer was not meant to change, unchanged: the first difference, or None.
pub fn unchanged_rows(before: &Fingerprint, after: &Fingerprint, plan: &Plan) -> Option<String> {
    let mut items_changed: HashSet<String> = plan.updates.iter().map(|u| u.1.clone()).collect();
    items_changed.extend(plan.deletes.iter().cloned());
    items_changed.extend(plan.inserts.iter().map(|(_, r)| rows::pystr(rows::get(r, "Sm2TiItem_id"))));
    let tracks: HashSet<String> = plan.track_orders.iter().chain(&plan.track_updates).cloned().collect();
    let sequences: HashSet<String> = plan.sequence_updates.iter().cloned().collect();
    let mut renamed: HashSet<String> = plan.renames.iter().map(|(t, _)| t.clone()).collect();
    renamed.extend(plan.renames.iter().filter_map(|(_, m)| m.clone()));
    let mut media_ids: HashSet<String> = HashSet::new();
    for c in &plan.removed_media {
        media_ids.extend(c.ids());
    }
    for (_, a) in &plan.authored {
        if let Some(a) = a {
            media_ids.extend(ClipRows::from_tables(&a.rows).ids());
        }
    }
    let mut folders: HashSet<String> =
        plan.removed_media.iter().map(|c| rows::pystr(rows::get(&c.folder_link, "DbOwner"))).collect();
    for (_, a) in &plan.authored {
        if let Some(a) = a
            && let Some((_, links)) = a.rows.iter().find(|(t, _)| *t == "Sm2MpFolder_Sm2MpMedia")
            && let Some(l) = links.first()
        {
            folders.insert(rows::pystr(rows::get(l, "DbOwner")));
        }
    }
    let mut allowed: HashMap<&str, HashSet<String>> = HashMap::new();
    allowed.insert("Sm2TiItem", items_changed.clone());
    allowed.insert("Sm2TiTrack", plan.track_updates.iter().cloned().collect());
    allowed.insert("Sm2Sequence", sequences);
    allowed.insert("Sm2Timeline", renamed.clone());
    allowed.insert("Sm2MpMedia", renamed.union(&media_ids).cloned().collect());
    allowed.insert("SM_Project", HashSet::from(["\u{0}project".to_string()]));
    for t in mediapool::MEDIA_TABLES {
        allowed.entry(t).or_default().extend(media_ids.iter().cloned());
    }
    // The copies of a grade or a composition that new items have: rows of their own, whole.
    let mut joins: HashSet<(&str, &str, &str)> = HashSet::new();
    for (table, row) in plan.inserts.iter().filter(|(t, _)| t != "Sm2TiItem") {
        if let Some(id) = rows::filled(row, &format!("{table}_id")) {
            allowed.entry(table).or_default().insert(id.to_string());
        } else if let (Some(owner), Some(child)) = (rows::filled(row, "DbOwner"), rows::filled(row, "DbAssociate")) {
            joins.insert((table, owner, child));
        }
    }
    let empty = HashMap::new();
    let none = HashSet::new();
    let tables: BTreeSet<&String> = before.keys().chain(after.keys()).collect();
    for table in tables {
        let old = before.get(table).unwrap_or(&empty);
        let new = after.get(table).unwrap_or(&empty);
        let free = allowed.get(table.as_str()).unwrap_or(&none);
        let mut keys: Vec<&Key> = old.keys().chain(new.keys()).collect::<HashSet<_>>().into_iter().collect();
        keys.sort();
        for key in keys {
            if old.get(key) == new.get(key) {
                continue;
            }
            match key {
                Key::Id(id) if free.contains(id) => continue,
                Key::Join(owner, child, _prop) => {
                    if !old.contains_key(key) && joins.contains(&(table.as_str(), owner.as_str(), child.as_str())) {
                        continue;
                    }
                    if table == "Sm2TiItem_Sm2TiTrack" && (tracks.contains(owner) || items_changed.contains(child)) {
                        continue;
                    }
                    if table == "Sm2MpFolder_Sm2MpMedia" && (folders.contains(owner) || media_ids.contains(child)) {
                        continue;
                    }
                    if table == "BtAudioInfo_Sm2MpMedia" && (media_ids.contains(owner) || media_ids.contains(child)) {
                        continue;
                    }
                }
                _ => {}
            }
            let shown = match key {
                Key::Id(i) => i.clone(),
                Key::Join(a, b, c) => format!("('{a}', '{b}', '{c}')"),
                Key::Other(o) => o.clone(),
            };
            return Some(format!(
                "{table} row {} changed though the writer did not mean to change it",
                shown.chars().take(80).collect::<String>()
            ));
        }
    }
    None
}

fn track_numbers(timeline: &Timeline) -> HashMap<String, (&'static str, i64)> {
    let mut out = HashMap::new();
    for kind in ["video", "audio"] {
        for (n, track) in timeline.of(kind).iter().enumerate() {
            let number = n as i64 + 1;
            out.insert(
                rows::pystr(rows::get(track, "Sm2TiTrack_id")),
                (kind, if kind == "video" { number } else { -number }),
            );
        }
    }
    out
}

fn whole_frames(v: &Value) -> Option<i64> {
    rows::pystr(v).split('|').next()?.trim().parse().ok()
}

fn seed_length(row: &Row) -> f64 {
    let v = rows::get(row, "Duration");
    if *v == Value::Null {
        return 0.0;
    }
    match super::blobs::parse_frames(Some(&rows::pystr(v))) {
        Ok((w, f)) => w as f64 + f.unwrap_or(0.0),
        Err(_) => 0.0,
    }
}

/// Every track's transitions in the written project, compared with what was meant.
pub fn transitions_per_cut(
    seed: &Seed,
    timeline: &Timeline,
    transitions: &[writer::TransitionOut],
    name: &str,
) -> SResult<Vec<String>> {
    let mut out = Vec::new();
    for kind in ["video", "audio"] {
        for (n, track) in timeline.of(kind).iter().enumerate() {
            let track_id = rows::pystr(rows::get(track, "Sm2TiTrack_id"));
            let mut members = Vec::new();
            for link in seed.rows(
                "Sm2TiItem_Sm2TiTrack",
                "DbOwner = ? AND DbPropertyName = 'Items' ORDER BY DbIndex",
                &[&track_id],
            )? {
                if let Some(m) = seed.row("Sm2TiItem", &rows::pystr(rows::get(&link, "DbAssociate")))? {
                    members.push(m);
                }
            }
            let mut found: Vec<(Option<i64>, i64, Option<String>)> = members
                .iter()
                .filter(|m| rows::text(m, "DbType") == Some(items::TRANSITION))
                .map(|m| {
                    (
                        whole_frames(rows::get(m, "Start")),
                        seed_length(m).round_ties_even() as i64,
                        rows::text(m, "PrettyType").map(str::to_string),
                    )
                })
                .collect();
            found.sort();
            let mut meant: Vec<(Option<i64>, i64, Option<String>)> = transitions
                .iter()
                .filter(|t| t.track == track_id)
                .map(|t| (Some(t.start), t.duration, t.pretty.clone()))
                .collect();
            meant.sort();
            let title = if kind == "video" { "Video" } else { "Audio" };
            let label = format!("{name} · {title} {}", n + 1);
            if found != meant {
                out.push(format!(
                    "{label}: {} transition(s) read back, {} meant{}",
                    found.len(),
                    meant.len(),
                    if found.len() != meant.len() { "" } else { " (another length, start or kind)" }
                ));
            }
            for w in found.windows(2) {
                if let (Some(a), Some(b)) = (w[0].0, w[1].0)
                    && b < a + w[0].1
                {
                    out.push(format!("{label}: two transitions overlap at frame {b} (one cut holds one transition)"));
                }
            }
            let mut edges = HashSet::new();
            for m in &members {
                if rows::text(m, "DbType") != Some(items::TRANSITION)
                    && let Some(s) = whole_frames(rows::get(m, "Start"))
                {
                    edges.insert(s);
                    edges.insert(s + seed_length(m).round_ties_even() as i64);
                }
            }
            for (start, length, _) in &found {
                if let Some(s) = start
                    && !edges.iter().any(|e| *s <= *e && *e <= s + length)
                {
                    out.push(format!("{label}: a transition at frame {s} is on no clip edge"));
                }
            }
        }
    }
    Ok(out)
}

/// The written project read with Splice's own reader and compared with what was meant.
pub fn read_back(path: &Path, plan: &Plan, scratch: Option<&Path>) -> SResult<Vec<String>> {
    let src = source::load_library(path, scratch, None)?;
    let mut model = importer::read(&src)?;
    let seed = Seed::open(path)?;
    let mut differences = Vec::new();
    for (table, row) in &plan.inserts {
        if table == "Sm2TiItem" {
            let written = seed.row(table, &rows::pystr(rows::get(row, "Sm2TiItem_id")))?;
            for column in ["pLmVerTable", "CompositionTable"] {
                if written.as_ref().map(|w| rows::filled(w, column)) != Some(rows::filled(row, column)) {
                    differences.push(format!("a new clip’s grade or Fusion composition ({column}) is not its own"));
                }
            }
            continue;
        }
        let written = match rows::filled(row, &format!("{table}_id")) {
            Some(id) => seed.row(table, id)?.as_ref() == Some(row),
            None => seed
                .rows(
                    table,
                    "DbOwner = ? AND DbAssociate = ?",
                    &[rows::get(row, "DbOwner"), rows::get(row, "DbAssociate")],
                )?
                .contains(row),
        };
        if !written {
            differences.push(format!("the copy of a clip's grade or Fusion composition ({table}) is not as it was"));
        }
    }
    for exp in &plan.expected {
        let name = &exp.name;
        let Some(index) = model.timelines.iter().position(|t| t.id == exp.timeline.id) else {
            differences.push(format!("{name}: the timeline is missing"));
            continue;
        };
        let project = importer::to_splice(&mut model, index as i64, None, Map::new())?;
        let start_frame = project.get("startFrame").and_then(Json::as_i64);
        if start_frame != Some(exp.start) {
            differences.push(format!(
                "{name}: starts at frame {}, not {}",
                start_frame.map_or("None".into(), |s| s.to_string()),
                exp.start
            ));
        }
        let numbers = track_numbers(&exp.timeline);
        let mut found: HashMap<String, &Map<String, Json>> = HashMap::new();
        for c in project.get("clips").and_then(Json::as_array).into_iter().flatten() {
            if let Some(c) = c.as_object()
                && let Some(id) = c.get("resolveItemId").and_then(Json::as_str).filter(|s| !s.is_empty())
            {
                found.insert(id.to_string(), c);
            }
        }
        for (item_id, want) in &exp.items {
            let place = format!("{name} · item {}", item_id.chars().take(8).collect::<String>());
            let Some(clip) = found.get(item_id) else {
                differences.push(format!("{place}: not read back"));
                continue;
            };
            let (kind, number) = numbers.get(&want.track).copied().unwrap_or(("?", 0));
            let frames =
                |i: usize| clip.get("resolveFrames").and_then(|f| f.get(i)).and_then(Json::as_i64).unwrap_or(i64::MIN);
            let got = (
                clip.get("type").and_then(Json::as_str).unwrap_or("").to_string(),
                clip.get("track").and_then(Json::as_i64).unwrap_or(0),
                frames(0),
                frames(1),
                frames(2),
            );
            let meant = (kind.to_string(), number, want.start, want.duration, want.i);
            if got != meant {
                differences.push(format!(
                    "{place}: read back as ('{}', {}, {}, {}, {}), meant ('{}', {}, {}, {}, {})",
                    got.0, got.1, got.2, got.3, got.4, meant.0, meant.1, meant.2, meant.3, meant.4
                ));
            }
            let disabled = clip.get("enabled") == Some(&Json::Bool(false));
            if want.disabled != disabled {
                differences.push(format!(
                    "{place}: disabled is {}, meant {}",
                    if disabled { "True" } else { "False" },
                    if want.disabled { "True" } else { "False" }
                ));
            }
            if let (Some(row), Some(media)) = (seed.row("Sm2TiItem", item_id)?, &want.media)
                && !matches!(media, rows::Value::Null)
                && rows::get(&row, "MediaRef") != media
            {
                differences.push(format!("{place}: points to other media than meant"));
            }
            if let Some(row) = seed.row("Sm2TiItem", item_id)?
                && matches!(rows::text(&row, "DbType"), Some(items::PICTURE) | Some(items::SOUND))
                && let Some(partners) = &want.partners
            {
                let links: BTreeSet<String> = items::links_of(&row)?.into_iter().collect();
                if links != *partners {
                    differences.push(format!("{place}: linked to {links:?}, meant {partners:?}"));
                }
                // Every link written goes to an item that is still there and links back (a link left as
                // it was in the seed is the seed's own).
                let seeds: Option<BTreeSet<String>> = exp
                    .timeline
                    .item(item_id)
                    .and_then(|i| items::links_of(&i.3).ok())
                    .map(|l| l.into_iter().collect());
                for partner in links.iter().filter(|_| seeds.as_ref() != Some(&links)) {
                    let there = seed.row("Sm2TiItem", partner)?;
                    match there {
                        None if exp.timeline.item(partner).is_some() => {
                            differences.push(format!("{place}: linked to an item that is no longer there"));
                        }
                        Some(other)
                            if exp.items.iter().any(|(i, _)| i == partner)
                                && !items::links_of(&other)?.contains(item_id) =>
                        {
                            differences.push(format!("{place}: linked to an item that does not link back"));
                        }
                        _ => {}
                    }
                }
            }
        }
        let expected_ids: HashSet<&String> = exp.items.iter().map(|(i, _)| i).collect();
        let extra = found.keys().filter(|k| !expected_ids.contains(k) && exp.timeline.item(k).is_none()).count();
        if extra > 0 {
            differences.push(format!("{name}: {extra} item(s) read back that were not written"));
        }
        for t in &exp.transitions {
            let row = seed.row("Sm2TiItem", &t.id)?;
            let wrong = match &row {
                None => true,
                Some(r) => {
                    let first = |c: &str| rows::pystr(rows::get(r, c)).split('|').next().unwrap_or("").to_string();
                    rows::pystr(rows::get(r, "Sm2TiTrack_id")) != t.track
                        || (first("Start") != t.start.to_string() && !t.seed)
                        || (first("Duration") != t.duration.to_string() && !t.seed)
                }
            };
            if wrong {
                differences.push(format!("{name}: a transition is not where it was meant to be"));
            }
        }
        differences.extend(transitions_per_cut(&seed, &exp.timeline, &exp.transitions, name)?);
    }
    Ok(differences)
}

// --------------------------------------------------------------------------- the request

/// A checked save request.
pub struct Request {
    library: String,
    name: String,
    user: Option<String>,
    seed: Map<String, Json>,
    timelines: Vec<Map<String, Json>>,
    mappings: Vec<(String, String)>,
    allow_unverified: bool,
    allow_unproven: bool,
    keep_media: bool,
    confirm: bool,
}

impl Request {
    /// Check a payload.
    pub fn parse(payload: &Json) -> SResult<Request> {
        let library = payload.get("library").and_then(Json::as_str);
        let Some(library) = library.filter(|l| !l.trim().is_empty() && l.chars().count() <= 4096 && !l.contains('\0'))
        else {
            return Err(SaveError::resolve("Choose the Resolve library folder."));
        };
        let name = place::check_name(payload.get("name").and_then(Json::as_str))?;
        let user = payload.get("user").and_then(Json::as_str).filter(|u| !u.is_empty()).map(str::to_string);
        let seed = payload.get("seed").and_then(Json::as_object).cloned().unwrap_or_default();
        if !matches!(seed.get("kind").and_then(Json::as_str), Some("library") | Some("drp") | Some("template")) {
            return Err(SaveError::resolve("Say which project the new one is made from (its seed)."));
        }
        let timelines = match payload.get("timelines") {
            Some(Json::Array(a)) if !a.is_empty() && a.len() <= MAX_TIMELINES && a.iter().all(Json::is_object) => {
                a.iter().map(|t| t.as_object().cloned().expect("checked")).collect()
            }
            _ => return Err(SaveError::resolve("Choose at least one timeline to save.")),
        };
        let mappings = facts::check_mappings(payload.get("pathMap")).map_err(SaveError::value)?;
        let allow = payload.get("allow").and_then(Json::as_object).cloned().unwrap_or_default();
        Ok(Request {
            library: library.trim().to_string(),
            name,
            user,
            seed,
            timelines,
            mappings,
            allow_unverified: allow.get("unverifiedMedia") == Some(&Json::Bool(true)),
            allow_unproven: allow.get("unproven") == Some(&Json::Bool(true)),
            keep_media: payload.get("keepTemplateMedia") == Some(&Json::Bool(true)),
            confirm: payload.get("confirm") == Some(&Json::Bool(true)),
        })
    }

    fn seed_kind(&self) -> &str {
        self.seed.get("kind").and_then(Json::as_str).unwrap_or("")
    }
}

/// Facts of the files the save needs, measured once each.
pub struct Measurer<'h> {
    hook: Option<writer::MeasureHook<'h>>,
    mappings: Vec<(String, String)>,
    media_files: HashMap<String, PathBuf>,
    cache: HashMap<(String, String), (Option<Facts>, String)>,
    local_of: HashMap<String, Map<String, Json>>,
    /// Rule index -> (Resolve path, file name), in order.
    pub rules_used: BTreeMap<usize, Vec<(String, String)>>,
}

impl<'h> Measurer<'h> {
    fn new(request: &Request, media_files: HashMap<String, PathBuf>, hooks: Hooks<'h>) -> Measurer<'h> {
        let mut local_of = HashMap::new();
        for project in &request.timelines {
            for m in project.get("media").and_then(Json::as_array).into_iter().flatten() {
                if let Some(m) = m.as_object()
                    && crate::py::truthy(m.get("resolveMediaId"))
                    && crate::py::truthy(m.get("src"))
                {
                    local_of.entry(super::json::key(m.get("resolveMediaId"))).or_insert_with(|| m.clone());
                }
            }
        }
        Measurer {
            hook: hooks.measure,
            mappings: request.mappings.clone(),
            media_files,
            cache: HashMap::new(),
            local_of,
            rules_used: BTreeMap::new(),
        }
    }

    fn local(&self, media: &Map<String, Json>) -> Option<PathBuf> {
        let src = media.get("src").and_then(Json::as_str).filter(|s| !s.is_empty())?;
        self.media_files.get(src).cloned()
    }
}

impl FactsFor for Measurer<'_> {
    fn plays(&self, media: &Map<String, Json>) -> Option<PathBuf> {
        self.local(media).filter(|p| p.is_file())
    }

    fn facts(&mut self, media: &Map<String, Json>, template: bool) -> (Option<Facts>, String) {
        let (local, resolve_path) = if template {
            let Some(entry) = self.local_of.get(&super::json::key(media.get("resolveMediaId"))).cloned() else {
                return (None, "the template file is not linked in Splice".into());
            };
            (self.local(&entry), media.get("templatePath").and_then(Json::as_str).unwrap_or("").to_string())
        } else {
            let local = self.local(media);
            let path = media.get("path").and_then(Json::as_str).unwrap_or("");
            let windows = path.get(1..3) == Some(":\\") || path.starts_with("\\\\");
            let resolve_path = if windows && crate::py::truthy(media.get("resolveMediaId")) {
                path.to_string()
            } else if let Some(l) = &local {
                let (mapped, rule) = facts::mapped(&l.to_string_lossy(), &self.mappings);
                if let Some(rule) = rule {
                    let name = l.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    let list = self.rules_used.entry(rule).or_default();
                    match list.iter_mut().find(|(p, _)| *p == mapped) {
                        Some(slot) => slot.1 = name,
                        None => list.push((mapped.clone(), name)),
                    }
                }
                mapped
            } else {
                String::new()
            };
            (local, resolve_path)
        };
        let Some(local) = local else { return (None, "its file is not on this computer".into()) };
        let key = (local.to_string_lossy().into_owned(), resolve_path.clone());
        if !self.cache.contains_key(&key) && self.cache.len() >= MAX_NEW_FILES {
            return (None, format!("more than {MAX_NEW_FILES} new files in one save"));
        }
        if !self.cache.contains_key(&key) {
            let measured = match self
                .hook
                .and_then(|h| h(&local, &resolve_path))
                .unwrap_or_else(|| facts::measure(&local, &resolve_path))
            {
                Ok(f) => (Some(f), local.to_string_lossy().into_owned()),
                Err(e) => (None, e.message),
            };
            self.cache.insert(key.clone(), measured);
        }
        self.cache[&key].clone()
    }
}

// --------------------------------------------------------------------------- running a save

/// What the caller holds: kept originals, Splice's private folder, the local files of media URLs.
pub struct Context<'h> {
    /// A kept `Project.db` copy of the seed (by its SHA-256), if any.
    pub original_library: Option<PathBuf>,
    /// A kept `.drp` of the seed, if any.
    pub original_drp: Option<PathBuf>,
    /// Splice's private folder.
    pub scratch: PathBuf,
    /// Media URL -> local file.
    pub media_files: HashMap<String, PathBuf>,
    /// Whether a `.drp` may seed a save (the server passes its converter).
    pub drp_seed: bool,
    /// The time to stamp new media with (seconds since 1970).
    pub now: i64,
    /// Fault injection for tests (production: `Hooks::default()`).
    pub hooks: Hooks<'h>,
}

fn copy_seed(source: &Path, target: &Path, hooks: Hooks) -> SResult<()> {
    let result = (|| -> std::io::Result<()> {
        if let Some(at) = hooks.at {
            at(Step::CopySeed, target, None).map_err(|e| std::io::Error::other(e.message))?;
        }
        let mut from = std::fs::File::open(source)?;
        let mut to = std::fs::OpenOptions::new().write(true).create(true).truncate(true).open(target)?;
        std::io::copy(&mut from, &mut to)?;
        Ok(())
    })();
    result.map_err(|e| {
        SaveError::resolve(format!(
            "Splice could not copy the seed project into the library ({}); nothing was placed.",
            strerror(&e)
        ))
    })
}

fn private_dir(scratch: &Path) -> SResult<PathBuf> {
    for _ in 0..16 {
        let p = scratch.join(format!("splice-resolve-save-{}", &super::uuid4()[..8]));
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut b = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            b.mode(0o700);
        }
        match b.create(&p) {
            Ok(()) => return Ok(p),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(SaveError::os(&e)),
        }
    }
    Err(SaveError::resolve("Cannot make a private folder for the check."))
}

struct Private(Option<PathBuf>);

impl Drop for Private {
    fn drop(&mut self) {
        if let Some(p) = self.0.take() {
            let _ = std::fs::remove_dir_all(p);
        }
    }
}

/// Check (`confirm` false) or save one request; returns the report.
pub fn run(payload: &Json, ctx: &Context<'_>) -> SResult<Json> {
    let request = Request::parse(payload)?;
    let mut report = Report::default();
    let (library, _root, users) = place::library_users(&request.library)?;
    let u = place::pick_user(&users, request.user.as_deref())?;
    let (user, projects) = users[u].clone();
    place::check_new(&projects, &request.name)?;
    let mut staging: Option<Staging> = None;
    let mut private = Private(None);
    let outcome = (|| -> SResult<Json> {
        let target = if request.confirm {
            let s = Staging::new(&request.library, &request.name, Some(&user))?;
            let db = s.db();
            staging = Some(s);
            db
        } else {
            let p = private_dir(&ctx.scratch)?;
            private.0 = Some(p.clone());
            p.join("Project.db")
        };
        let seed_label = stage_seed(&request, &projects, &target, ctx, &mut report)?;
        let mut result = write(&request, &target, ctx, &mut report)?;
        result.insert("seed".into(), seed_label);
        result.insert("library".into(), Json::from(library.to_string_lossy().into_owned()));
        result.insert("user".into(), Json::from(user.clone()));
        if let Some(s) = staging.as_mut() {
            let mut notes: Vec<Json> = result.get("notes").and_then(Json::as_array).cloned().unwrap_or_default();
            if !s.cleaned.is_empty() {
                notes.push(Json::from(format!(
                    "Removed {} item(s) an interrupted save had left in the library's staging folder.",
                    s.cleaned.len()
                )));
            }
            let hooks = ctx.hooks;
            let placed = s.finish_with(&|folder| match hooks.at {
                Some(at) => at(Step::Rename, folder, None),
                None => Ok(()),
            })?;
            notes.extend(s.notes.iter().cloned().map(Json::from));
            result.insert("notes".into(), Json::Array(notes));
            result.insert("written".into(), Json::Bool(true));
            result.insert(
                "project".into(),
                json!({"name": request.name, "path": placed.join("Project.db").to_string_lossy()}),
            );
        } else {
            result.insert("written".into(), Json::Bool(false));
        }
        Ok(Json::Object(result))
    })();
    if let Some(mut s) = staging {
        s.close();
    }
    drop(private);
    outcome
}

fn stage_seed(
    request: &Request,
    projects: &Path,
    target: &Path,
    ctx: &Context<'_>,
    report: &mut Report,
) -> SResult<Json> {
    let kind = request.seed_kind();
    let label = |k: &str, default: &str| {
        let name = request
            .seed
            .get("project")
            .filter(|v| crate::py::truthy(Some(v)))
            .map(super::json::show)
            .unwrap_or(default.into());
        json!({"kind": k, "name": name})
    };
    if kind == "template" {
        let path = request.seed.get("path").and_then(Json::as_str).unwrap_or("");
        let Some(path) = place::project_db_inside(path, projects) else {
            return Err(SaveError::resolve("Choose the template among the projects of this library (and user)."));
        };
        let folder = private_dir(&ctx.scratch)?;
        let _cleanup = Private(Some(folder.clone()));
        let (copy, _digest) = source::snapshot(&path, &folder, 6, std::time::Duration::from_millis(500))?;
        copy_seed(&copy, target, ctx.hooks)?;
        let name =
            path.parent().and_then(Path::file_name).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        return Ok(json!({"kind": "template", "name": name}));
    }
    let sha = request.seed.get("sha256").and_then(Json::as_str).unwrap_or("");
    if sha.len() != 64 || !sha.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
        return Err(SaveError::resolve(
            "The project this timeline came from is not identified; open it again from Resolve.",
        ));
    }
    if kind == "library" {
        if let Some(kept) = &ctx.original_library {
            copy_seed(kept, target, ctx.hooks)?;
            // What was copied, not the name it had, says which version it is.
            if source::file_sha256(target).map_err(|e| SaveError::os(&e))? != sha {
                return Err(SaveError::resolve(
                    "Splice's copy of the project this timeline came from is damaged or is not the version that was \
                     opened. Open the project again from the library.",
                ));
            }
            return Ok(label("library", "the original project"));
        }
        let live = request.seed.get("path").and_then(Json::as_str).filter(|s| !s.is_empty());
        if let Some(live) = live.and_then(|l| place::project_db_inside(l, projects)) {
            let folder = private_dir(&ctx.scratch)?;
            let _cleanup = Private(Some(folder.clone()));
            let (copy, digest) = source::snapshot(&live, &folder, 6, std::time::Duration::from_millis(500))?;
            if digest != sha {
                return Err(SaveError::resolve(
                    "Resolve saved the original project again since Splice opened it, and Splice no longer holds the \
                     version it opened. Open the project again from the library and redo the save.",
                ));
            }
            copy_seed(&copy, target, ctx.hooks)?;
            return Ok(label("library", "the original project"));
        }
        return Err(SaveError::resolve("Splice no longer holds the original project; open it again from the library."));
    }
    let Some(kept) = &ctx.original_drp else {
        return Err(SaveError::resolve(
            "The original .drp is not on the server; send it again (the dialog does this itself).",
        ));
    };
    if !ctx.drp_seed {
        return Err(SaveError::resolve(
            "Saving a project opened from a .drp needs a Resolve 21 project in this library to take the database layout \
             from.",
        ));
    }
    // As for a library: the bytes held, not their name, say which version they are.
    if source::file_sha256(kept).map_err(|e| SaveError::os(&e))? != sha {
        return Err(SaveError::resolve(
            "Splice's copy of the .drp this timeline came from is damaged or is not the version that was opened. Open \
             the .drp again.",
        ));
    }
    let donor = schema_donor(projects)?;
    super::drp_seed::make_seed(kept, &donor, target, report, request.allow_unproven)?;
    Ok(label("drp", "the original .drp"))
}

fn schema_donor(projects: &Path) -> SResult<PathBuf> {
    let mut entries: Vec<std::fs::DirEntry> =
        std::fs::read_dir(projects).map_err(|e| SaveError::os(&e))?.filter_map(Result::ok).collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let db = e.path().join("Project.db");
        if e.file_type().is_ok_and(|t| t.is_dir()) && db.is_file() {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
            let Ok(conn) = source::connect(&db, deadline) else { continue };
            let version: Option<i64> = conn.query_row("SELECT ProjectVersion FROM SM_Project", [], |r| r.get(0)).ok();
            if version == Some(17) {
                return Ok(db);
            }
        }
    }
    Err(SaveError::resolve(
        "Saving a project opened from a .drp needs one Resolve 21 project in this library to take the database layout \
         from; save any project in this library from Resolve 21 first.",
    ))
}

fn pragma(conn: &Connection, name: &str) -> SResult<Value> {
    Ok(conn.query_row(&format!("PRAGMA {name}"), [], |r| r.get::<_, Value>(0))?)
}

fn write(request: &Request, target: &Path, ctx: &Context<'_>, report: &mut Report) -> SResult<Map<String, Json>> {
    let scratch = Some(ctx.scratch.as_path());
    let src = source::load_library(target, scratch, None)?;
    let mut model = importer::read(&src)?;
    let seed = Seed::open(target)?;
    let (page_size, encoding) = (seed.page_size, seed.encoding.clone());
    let mut measurer = Measurer::new(request, ctx.media_files.clone(), ctx.hooks);
    let template = request.seed_kind() == "template";
    let (before, after, plan) = {
        let mut w = Writer::new(
            &seed,
            &mut model,
            report,
            &mut measurer,
            ctx.hooks,
            request.allow_unverified,
            request.allow_unproven,
            request.keep_media,
            ctx.now,
        )?;
        let mut entries: Vec<usize> = Vec::new();
        if template {
            if request.timelines.len() != 1 {
                return Err(SaveError::write("A template project takes one timeline; choose one."));
            }
            entries.push(writer::prepare_template(&mut w, true)?);
        } else {
            for project in &request.timelines {
                let tid = project.get("resolveSource").and_then(|s| s.get("timelineId")).and_then(Json::as_str);
                let found = writer::model_timelines(&w).iter().position(|t| Some(t.id.as_str()) == tid);
                let pname = project.get("name").map(super::json::show).unwrap_or("None".into());
                let Some(index) = found else {
                    return Err(SaveError::write(format!("The timeline “{pname}” is not in the original project.")));
                };
                if writer::model_timelines(&w)[index].kind != "timeline" {
                    return Err(SaveError::write(format!(
                        "“{pname}” is a Resolve compound or multicam clip; Splice writes timelines only."
                    )));
                }
                entries.push(index);
            }
        }
        let ids: HashSet<String> = entries.iter().map(|&i| writer::model_timelines(&w)[i].id.clone()).collect();
        if ids.len() != entries.len() {
            return Err(SaveError::write("The same timeline was chosen twice."));
        }
        for (project, &index) in request.timelines.iter().zip(&entries) {
            w.write_timeline(project, index)?;
        }
        if request.confirm && !w.unmeasured.is_empty() {
            // A save never places a project that leaves out clips the request holds because a
            // new file could not be measured here (an unknown time zone, a missing ffprobe, an
            // unlinked file): the reference reports them and saves anyway.
            let n = w.unmeasured.len();
            let shown: Vec<String> =
                w.unmeasured.iter().take(3).map(|(place, why)| format!("{place} ({why})")).collect();
            return Err(SaveError::write(format!(
                "{n} clip(s) would be left out because their new media could not be measured on this computer: {}. \
                 Nothing was placed; link the files in Splice (or fix what is named) and save again.",
                shown.join("; ")
            )));
        }
        let before = fingerprint(&seed.conn, &seed.project_id, None)?;
        if let Some(at) = ctx.hooks.at {
            at(Step::Apply, target, Some(&seed.conn))?;
        }
        let new_id = w.apply(&request.name)?;
        if let Some(at) = ctx.hooks.at {
            at(Step::AfterApply, target, Some(&seed.conn))?;
        }
        let after = fingerprint(&seed.conn, &seed.project_id, Some(&new_id))?;
        (before, after, Plan::of(&mut w))
    };
    let journal = match pragma(&seed.conn, "journal_mode")? {
        Value::Text(s) => s.to_lowercase(),
        other => rows::pystr(&other),
    };
    if pragma(&seed.conn, "page_size")? != Value::Integer(page_size)
        || pragma(&seed.conn, "encoding")? != Value::Text(encoding)
        || journal != "delete"
    {
        return Err(SaveError::write("The written project lost the seed's page size, encoding or journal mode."));
    }
    drop(seed);
    drop(model);
    drop(src);
    for suffix in ["-journal", "-wal", "-shm"] {
        let mut side = target.as_os_str().to_owned();
        side.push(suffix);
        if std::fs::symlink_metadata(&side).is_ok() {
            return Err(SaveError::write(format!(
                "Project.db{suffix} was left beside the written project; nothing was placed."
            )));
        }
    }
    if let Some(problem) = unchanged_rows(&before, &after, &plan) {
        return Err(SaveError::write(format!("Self-check failed: {problem}. Nothing was placed.")));
    }
    let mut differences = read_back(target, &plan, scratch)?;
    if let Some(h) = ctx.hooks.read_back {
        h(&mut differences);
    }
    if !differences.is_empty() {
        return Err(SaveError::write(format!(
            "Self-check failed: the written project does not read back as meant: {}. Nothing was placed.",
            differences.iter().take(5).cloned().collect::<Vec<_>>().join("; ")
        )));
    }
    for (index, (from, to)) in request.mappings.iter().enumerate() {
        for (resolve_path, name) in measurer.rules_used.get(&index).cloned().unwrap_or_default() {
            if !plan.authored.iter().any(|(k, a)| *k == resolve_path && a.is_some()) {
                continue;
            }
            report.at(
                EXACT,
                "Media paths mapped for the Resolve computer (where several rules match a path, the longest “from” \
                 folder wins, whatever the order)",
                format!("{from} => {to}: {name}"),
            );
        }
    }
    report.add(
        EXACT,
        "Everything else in the seed (bins, grades, Fusion, Fairlight, project settings) carried over unchanged, row \
         for row",
        None,
        None,
    );
    let mut out = Map::new();
    out.insert("ok".into(), Json::Bool(true));
    if let Some(warning) = splice_model::secondary::uncovered(&report.uncovered) {
        out.insert("warning".into(), Json::from(warning));
    }
    out.insert("lines".into(), Json::Array(report.lines()));
    out.insert("needs".into(), Json::Array(report.needs.iter().cloned().map(Json::from).collect()));
    out.insert("notes".into(), Json::Array(report.notes.iter().cloned().map(Json::from).collect()));
    out.insert("operations".into(), Json::Array(plan.operations.iter().cloned().map(Json::from).collect()));
    out.insert("selfCheck".into(), Json::from("passed"));
    Ok(out)
}
