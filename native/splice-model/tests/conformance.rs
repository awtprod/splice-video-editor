//! Differential conformance: replay every trace the reference editor recorded
//! (`native/conformance/traces`, made by `native/conformance/tools/record.cjs`) through
//! splice-model and require the same outcome.
//!
//! For each operation, the project before it is the reference's own state, migrated to exact
//! time. Then:
//!
//! - **refused** by the reference: splice-model refuses too, with the same message;
//! - **unchanged**: splice-model reports no change;
//! - **accepted**: splice-model accepts, and its project equals the reference's after migration.
//!
//! # Equality
//!
//! Both projects are written in the reference shape by the same writer (`export_reference`) and
//! compared field by field, the top-level `duration` included. The one normalisation: clip and
//! marker ids the operation created, and every link group name, are renamed in order of
//! appearance (the reference's are random UUIDs). Everything else must match: the same ids in the
//! same order, tracks, kinds, frame positions, and every number within one tick (1/282,240,000 s,
//! absolutely). Migrating the reference's after-state must not have snapped anything (its
//! `MigrationReport` must be clean), and every frame position splice-model writes must be exactly
//! the float the reference's `snap` writes (`k / fps`).
//!
//! Each refusal message must map to one `Code` across the corpus; the test prints the table.
//!
//! Undo and redo replay on a splice-model `Editor` session whose undo steps are made by
//! splice-model's own operations, so they check which operations make an undo step.
//!
//! # Listed divergences
//!
//! A record that differs passes only when one of these reasons holds, each checked narrowly, and
//! the test prints how many each excused:
//!
//! - **nullClip**: `edit-checks`' null clip, which crashes the reference before its check runs.
//! - **float noise**: the reference "changed" a value by float noise only (13.559999999999999 s
//!   to 13.56 s): migrating its after-state gives exactly the before-state, and splice-model made
//!   no change.
//! - **rounding past the source**: re-running the operation with the reference's own rounding
//!   (`ops::with_reference_rounding`) reproduces the reference's outcome exactly. Where a trim
//!   stops at the source's limit, or a speed change, the reference can round up to half a frame
//!   past the source; splice-model keeps every frame inside it.
//! - **float tie at an exact boundary**: the same re-run reproduces the reference for another
//!   operation, where a value lands exactly on a boundary and the reference's float noise decides.
//! - **half-frame speed tie**: `setClipSpeed` whose exact new length is a whole number of frames
//!   and a half; the reference's float noise picks the frame (see `half_frame_tie`).
//! - **literal rate**: the project stores a literal `23.976` or `29.97`, which the reference uses
//!   as is (1 ppm slower than the 24000/1001 or 30000/1001 the project means) and splice-model
//!   reads as the standard rational. Re-running at exactly the literal rate reproduces the
//!   reference's outcome (within two ticks, the literal rate's frames not being whole ticks).
//! - **off-grid test data**: `edit-checks`' timeline itself places clips at random floats off the
//!   frame grid (`tests/edit-checks.cjs`); those clips' snapped positions are the only report.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::{BufRead, BufReader};
use std::path::PathBuf;

use serde_json::Value;
use splice_model::edit::ops::{self, ClipPatch, Ctx, MarkerPatch, Move, PlaceMode, Placement, TrackPatch};
use splice_model::edit::session::Editor;
use splice_model::edit::{Edge, Ids, commit};
use splice_model::migrate::{ImportOptions, export_reference, import_reference};
use splice_model::schema::{ClipKind, Project, SourceMarks, TrackRef, Transition};
use splice_model::time::TICKS_PER_SECOND;
use splice_model::{ClipId, Code, FrameRate, ModelError, Time, ValidProject};

fn traces_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("conformance").join("traces")
}

fn read_trace(path: &PathBuf) -> Vec<Value> {
    let file = std::fs::File::open(path).expect("trace");
    let reader = BufReader::new(flate2::read::GzDecoder::new(file));
    reader.lines().map(|l| serde_json::from_str(&l.expect("line")).expect("json")).collect()
}

fn import(value: &Value, rate: Option<FrameRate>) -> splice_model::migrate::Imported {
    import_reference(value, ImportOptions { validate: false, rate }).expect("reference state migrates")
}

fn migrate(value: &Value) -> Project {
    import(value, None).project
}

thread_local! {
    /// The float rate the current sequence's reference stored (`fps`), for reading its times.
    static REFERENCE_FPS: std::cell::Cell<f64> = const { std::cell::Cell::new(25.0) };
}

fn seconds(p: &Project, v: &Value) -> Time {
    let s = v.as_f64().expect("number");
    splice_model::migrate::exact_from_reference(s, REFERENCE_FPS.with(|f| f.get()), p.frame_rate)
}
fn opt_seconds(p: &Project, v: Option<&Value>) -> Option<Time> {
    v.filter(|v| !v.is_null()).map(|v| seconds(p, v))
}
fn strings(v: &Value) -> Vec<ClipId> {
    v.as_array().map(|a| a.iter().filter_map(|s| s.as_str().map(ClipId::from)).collect()).unwrap_or_default()
}
fn edge(v: &Value) -> Edge {
    if v.as_str() == Some("start") || v.as_str() == Some("in") { Edge::Start } else { Edge::End }
}
fn kind(v: &Value) -> ClipKind {
    ClipKind::parse(v.as_str().unwrap_or("video"))
}

/// Run one traced operation in splice-model.
fn run(
    op: &str,
    args: &Value,
    before: &ValidProject,
    ctx: Ctx,
    ids: &mut Ids,
) -> Result<Option<ValidProject>, ModelError> {
    let p = before;
    let id = |k: &str| args[k].as_str().unwrap_or("").to_owned();
    match op {
        "split" => ops::split(p, ctx, ids),
        "addEditAll" => ops::add_edit_all(p, ctx, ids),
        "deleteClips" => {
            ops::delete_clips(p, &strings(&args["ids"]), args["ripple"].as_bool().unwrap_or(false), ctx, ids)
        }
        "liftRange" => ops::lift_range(p, args["extract"].as_bool().unwrap_or(false), ctx, ids),
        "setMark" => ops::set_mark(p, edge(&args["edge"]), opt_seconds(p, args.get("at")), ctx),
        "clearMarks" => ops::clear_marks(p, ctx),
        "markClip" => {
            let sel = args["id"].as_str();
            ops::mark_clip(p, Ctx { selected: sel, ..ctx })
        }
        "placeSource" => {
            let o = &args["options"];
            let mode = match o["mode"].as_str().unwrap_or("overwrite") {
                "insert" => PlaceMode::Insert,
                "append" => PlaceMode::Append,
                "overwrite" => PlaceMode::Overwrite,
                _ => return Err(ModelError::new(Code::InvalidArgument, "Choose insert, overwrite or append.")),
            };
            if p.media_by_id(&id("id")).is_none() {
                return Err(ModelError::new(Code::InvalidArgument, "Media is unavailable."));
            }
            let marks = o.get("marks").filter(|m| !m.is_null()).map(|m| SourceMarks {
                mark_in: opt_seconds(p, m.get("in")),
                mark_out: opt_seconds(p, m.get("out")),
                extra: Default::default(),
            });
            let how = Placement {
                mode,
                track: o["track"].as_i64(),
                audio_track: o.get("audioTrack").and_then(Value::as_i64),
                marks,
                at: opt_seconds(p, o.get("at")),
            };
            ops::place_source(p, &id("id"), &how, ctx, ids)
        }
        "addToTimeline" => ops::add_to_timeline(p, &id("id"), ctx, ids),
        "moveClip" => {
            let patch = ClipPatch {
                start: Some(seconds(p, &args["start"])),
                track: args["track"].as_i64(),
                ..Default::default()
            };
            ops::update_clip(p, &id("id"), &patch, ctx)
        }
        "moveClips" => {
            let moves: Vec<Move> = args["placements"]
                .as_array()
                .expect("placements")
                .iter()
                .map(|m| Move {
                    id: m["id"].as_str().unwrap_or("").into(),
                    start: seconds(p, &m["start"]),
                    track: m["track"].as_i64().unwrap_or(0) as i32,
                })
                .collect();
            ops::move_clips(p, &moves, ctx)
        }
        "nudge" => ops::nudge(p, &strings(&args["ids"]), args["frames"].as_i64().unwrap_or(0), ctx),
        "trimEdge" => ops::trim_edge(
            p,
            &id("id"),
            edge(&args["edge"]),
            seconds(p, &args["at"]),
            args["ripple"].as_bool().unwrap_or(false),
            ctx,
        ),
        "rollEdit" => ops::roll_edit(p, &id("left"), &id("right"), seconds(p, &args["boundary"]), ctx),
        "slipClip" => ops::slip_clip(p, &id("id"), seconds(p, &args["delta"]), ctx),
        "slideClip" => ops::slide_clip(p, &id("id"), seconds(p, &args["delta"]), ctx),
        "toggleEnabled" => ops::toggle_enabled(p, &strings(&args["ids"]), args["lead"].as_str(), ctx),
        "toggleLink" => ops::toggle_link(p, &strings(&args["ids"]), ctx, ids).map(|r| r.map(|(n, _)| n)),
        "setTrackState" => {
            let patch = &args["patch"];
            let tp = TrackPatch {
                locked: patch["locked"].as_bool(),
                sync_locked: patch["syncLocked"].as_bool(),
                hidden: patch["hidden"].as_bool(),
            };
            let track = TrackRef::from_signed(args["track"].as_i64().unwrap_or(0))
                .ok_or_else(|| ModelError::new(Code::InvalidArgument, "Choose a valid timeline track."))?;
            ops::set_track_state(p, track, &kind(&args["kind"]), tp, ctx)
        }
        "addMarker" => ops::add_marker(p, ctx, ids),
        "removeMarker" => ops::update_marker(p, &id("id"), None, ctx),
        "addClipMarker" => ops::add_clip_marker(p, ctx, ids),
        "updateMarker" => {
            let patch = &args["patch"];
            let mp = MarkerPatch {
                name: patch["name"].as_str().map(str::to_owned),
                color: patch["color"].as_str().map(str::to_owned),
                note: patch["note"].as_str().map(str::to_owned),
                duration: opt_seconds(p, patch.get("duration")),
                time: opt_seconds(p, patch.get("time")),
            };
            ops::update_marker(p, &id("id"), Some(&mp), ctx)
        }
        "addDefaultTransition" => {
            let o = &args["options"];
            let audio = args["kind"].as_str() == Some("audio");
            let track = TrackRef::from_signed(o["track"].as_i64().unwrap_or(if audio { -1 } else { 1 }))
                .ok_or_else(|| ModelError::new(Code::InvalidArgument, "Choose a valid timeline track."))?;
            let at = opt_seconds(p, o.get("at")).unwrap_or(ctx.time);
            ops::add_default_transition(p, audio, seconds(p, &args["length"]), track, at, ctx)
                .map(|r| r.map(|(n, _)| n))
        }
        "setTransitionTiming" => {
            let t = &args["timing"];
            ops::set_transition_timing(p, &id("id"), opt_seconds(p, t.get("duration")), t["align"].as_str(), ctx)
        }
        "addTransition" => ops::add_transition(p, ctx),
        "setClipSpeed" => ops::set_clip_speed(p, &id("id"), args["speed"].as_f64().unwrap_or(f64::NAN), ctx),
        "updateClip" => {
            let patch = &args["patch"];
            let cp = ClipPatch {
                reverse: patch["reverse"].as_bool(),
                transition: patch["transition"].as_str().map(Transition::parse),
                transition_duration: opt_seconds(p, patch.get("transitionDuration")),
                ..Default::default()
            };
            ops::update_clip(p, &id("id"), &cp, ctx)
        }
        "edit" => {
            let candidate = &args["candidate"];
            splice_model::validate::project(candidate)?;
            let after = import_reference(candidate, ImportOptions { validate: false, rate: None })?.project;
            commit(before, after, ctx)
        }
        other => panic!("trace has an operation this test does not know: {other}"),
    }
}

// ---------------------------------------------------------------- equality

/// Ids of the items in `field`; for `markers`, the clips' markers too.
fn collect_ids(v: &Value, field: &str) -> Vec<String> {
    let ids = |list: &Value| -> Vec<String> {
        list.as_array()
            .map(|a| a.iter().filter_map(|c| c["id"].as_str().map(str::to_owned)).collect())
            .unwrap_or_default()
    };
    let mut out = ids(&v[field]);
    if field == "markers" {
        for clip in v["clips"].as_array().into_iter().flatten() {
            out.extend(ids(&clip["markers"]));
        }
    }
    out
}

/// Rename the ids an operation created (clips, sequence and clip markers) and every link group,
/// in order of appearance.
fn canonical(mut v: Value, before: &HashSet<String>) -> Value {
    let mut names: HashMap<String, String> = HashMap::new();
    let mut fresh = 0;
    for field in ["clips", "markers"] {
        for id in collect_ids(&v, field) {
            if !before.contains(&id) && !names.contains_key(&id) {
                names.insert(id, format!("new#{fresh}"));
                fresh += 1;
            }
        }
    }
    let rename = |item: &mut Value, names: &HashMap<String, String>| {
        if let Some(id) = item["id"].as_str().and_then(|id| names.get(id)).cloned() {
            item["id"] = Value::String(id);
        }
    };
    let mut groups: HashMap<String, String> = HashMap::new();
    for field in ["clips", "markers"] {
        if let Some(items) = v[field].as_array_mut() {
            for item in items {
                rename(item, &names);
                if let Some(markers) = item.get_mut("markers").and_then(Value::as_array_mut) {
                    for marker in markers {
                        rename(marker, &names);
                    }
                }
                if let Some(g) = item.get("linkGroup").and_then(Value::as_str).map(str::to_owned) {
                    let n = groups.len();
                    let name = groups.entry(g).or_insert_with(|| format!("group#{n}")).clone();
                    item["linkGroup"] = Value::String(name);
                }
            }
        }
    }
    v
}

const TICK_SECONDS: f64 = 1.0 / TICKS_PER_SECOND as f64;

fn differ(a: &Value, b: &Value, path: &str, ticks: f64, out: &mut Vec<String>) {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            let (x, y) = (x.as_f64().unwrap_or(0.0), y.as_f64().unwrap_or(0.0));
            // Times within `ticks` ticks (a hair of float slack: both sides are floats of whole
            // ticks); keyframe values, computed from such times, within what one tick of time can
            // move them (a 2,500 %/s ramp: 1e-5).
            let bound = if path.ends_with(".value") { 1e-5 } else { (ticks + 0.01) * TICK_SECONDS };
            if (x - y).abs() > bound {
                out.push(format!("{path}: {x} / {y}"));
            }
        }
        (Value::Object(x), Value::Object(y)) => {
            let keys: BTreeSet<&String> = x.keys().chain(y.keys()).collect();
            for k in keys {
                match (x.get(k), y.get(k)) {
                    (Some(p), Some(q)) => differ(p, q, &format!("{path}.{k}"), ticks, out),
                    (p, q) => out.push(format!("{path}.{k}: {} / {}", short(p), short(q))),
                }
            }
        }
        (Value::Array(x), Value::Array(y)) => {
            if x.len() != y.len() {
                out.push(format!("{path}: {} items / {}", x.len(), y.len()));
            }
            for (i, (p, q)) in x.iter().zip(y).enumerate() {
                let label = p.get("id").and_then(Value::as_str).map_or(i.to_string(), str::to_owned);
                differ(p, q, &format!("{path}[{label}]"), ticks, out);
            }
        }
        _ => {
            if a != b {
                out.push(format!("{path}: {} / {}", short(Some(a)), short(Some(b))));
            }
        }
    }
}

fn short(v: Option<&Value>) -> String {
    v.map_or("absent".into(), |v| {
        let t = v.to_string();
        if t.len() > 80 { format!("{}…", &t[..80]) } else { t }
    })
}

/// The differences between two projects, after the one normalisation (see the module docs).
fn project_diffs(ours: &Project, theirs: &Project, before: &Value, ticks: f64) -> Vec<String> {
    let mut known: HashSet<String> = collect_ids(before, "clips").into_iter().collect();
    known.extend(collect_ids(before, "markers"));
    let mut diffs = Vec::new();
    differ(
        &canonical(export_reference(ours), &known),
        &canonical(export_reference(theirs), &known),
        "",
        ticks,
        &mut diffs,
    );
    diffs
}

/// Every frame position splice-model writes is exactly `k / fps`, the reference's `snap`.
fn frame_floats_exact(ours: &Project) -> Result<(), String> {
    let value = export_reference(ours);
    let rate = ours.frame_rate;
    let fps = rate.as_f64();
    for (clip, typed) in value["clips"].as_array().into_iter().flatten().zip(ours.clips.iter()) {
        for (key, t) in [("start", typed.start), ("duration", typed.duration)] {
            if !rate.is_on_grid(t) {
                continue;
            }
            let k = rate.frame_round(t);
            let written = clip[key].as_f64().unwrap_or(f64::NAN);
            if written.to_bits() != (k as f64 / fps).to_bits() {
                return Err(format!("clips[{}].{key} written as {written}, not {} / {fps}", typed.id, k));
            }
        }
    }
    Ok(())
}

/// `setClipSpeed` at an exact half frame: the exact new length (frames × old speed / new speed)
/// is a whole number and a half, both sides accepted, and the only differences are the lengths
/// of that clip and its linked partners, one frame apart. The reference rounds its float there,
/// whose noise picks the frame; splice-model rounds the exact half up.
fn half_frame_tie(before: &Project, args: &Value, ours: &Outcome, theirs: &Outcome, before_value: &Value) -> bool {
    let (Outcome::Accepted(a), Outcome::Accepted(b)) = (ours, theirs) else { return false };
    let Some(clip) = args["id"].as_str().and_then(|id| before.clip(id)) else { return false };
    let Some(speed) = args["speed"].as_f64() else { return false };
    let rate = before.frame_rate;
    let exact = rate.frame_round(clip.duration) as f64 * clip.speed() / speed;
    if (exact - exact.floor() - 0.5).abs() > 1e-9 {
        return false;
    }
    let group: Vec<&str> = std::iter::once(clip.id.as_str())
        .chain(splice_model::edit::group_members(before, clip).iter().map(|c| c.id.as_str()))
        .collect();
    let diffs = project_diffs(a, b, before_value, 1.0);
    !diffs.is_empty()
        && diffs.iter().all(|d| group.iter().any(|id| d.starts_with(&format!(".clips[{id}].duration:"))))
        && group.iter().all(|id| match (a.clip(id), b.clip(id)) {
            (Some(x), Some(y)) => x.duration == y.duration || (x.duration - y.duration).abs() == rate.frame(),
            _ => false,
        })
}

// ---------------------------------------------------------------- replay

/// What an operation did.
#[derive(Debug)]
enum Outcome {
    Refused(String),
    Unchanged,
    Accepted(Box<Project>),
}

fn expected(outcome: &Value, rate: Option<FrameRate>) -> (Outcome, Option<splice_model::migrate::MigrationReport>) {
    if let Some(m) = outcome.get("refused").and_then(Value::as_str) {
        return (Outcome::Refused(m.to_owned()), None);
    }
    if outcome.get("unchanged").is_some() {
        return (Outcome::Unchanged, None);
    }
    let imported = import(&outcome["accepted"], rate);
    (Outcome::Accepted(Box::new(imported.project)), Some(imported.report))
}

/// `Ok(())` when two outcomes agree (projects within `ticks`).
fn agree(ours: &Outcome, theirs: &Outcome, before: &Value, ticks: f64) -> Result<(), String> {
    match (ours, theirs) {
        (Outcome::Refused(a), Outcome::Refused(b)) if a == b => Ok(()),
        (Outcome::Unchanged, Outcome::Unchanged) => Ok(()),
        (Outcome::Accepted(a), Outcome::Accepted(b)) => {
            let mut diffs = project_diffs(a, b, before, ticks);
            if diffs.is_empty() {
                return Ok(());
            }
            diffs.truncate(6);
            Err(format!("projects differ:\n      {}", diffs.join("\n      ")))
        }
        (ours, theirs) => Err(format!("reference {}, splice-model {}", describe(theirs), describe(ours))),
    }
}

fn describe(o: &Outcome) -> String {
    match o {
        Outcome::Refused(m) => format!("refused {m:?}"),
        Outcome::Unchanged => "made no change".into(),
        Outcome::Accepted(_) => "accepted".into(),
    }
}

/// The exact rational of a literal float rate (`23.976` is 2997/125), when the stored float is
/// not exactly the standard rational the model reads it as.
fn literal_rate(fps: f64) -> Option<FrameRate> {
    let standard = FrameRate::from_fps(fps)?;
    if standard.as_f64() == fps {
        return None;
    }
    FrameRate::new((fps * 1000.0).round() as u32, 1000)
}

#[derive(Default)]
struct Tally {
    records: usize,
    accepted: usize,
    refused: usize,
    unchanged: usize,
    passed: usize,
    excused: usize,
}

#[test]
fn reference_traces_replay_identically() {
    let mut paths: Vec<PathBuf> = std::fs::read_dir(traces_dir())
        .expect("native/conformance/traces exists (run native/conformance/tools/record.cjs)")
        .map(|e| e.expect("entry").path())
        .filter(|p| p.to_string_lossy().ends_with(".jsonl.gz"))
        .collect();
    paths.sort();
    assert!(!paths.is_empty(), "no traces");
    let mut tally: BTreeMap<String, Tally> = BTreeMap::new();
    let mut reasons: BTreeMap<&'static str, usize> = BTreeMap::new();
    let mut codes: BTreeMap<String, BTreeSet<&'static str>> = BTreeMap::new();
    let mut failures: Vec<String> = Vec::new();
    for path in &paths {
        let file = path.file_name().expect("name").to_string_lossy().to_string();
        let mut reference: Option<Value> = None;
        let mut session: Option<Editor> = None;
        let mut ref_fps = 25.0;
        for record in read_trace(path) {
            if record.get("op").is_none() {
                let project = record["project"].clone();
                ref_fps = project["fps"].as_f64().unwrap_or(25.0);
                REFERENCE_FPS.with(|f| f.set(ref_fps));
                session = Some(Editor::new(
                    ValidProject::check(migrate(&project)).expect("the reference's project is valid"),
                ));
                reference = Some(project);
                continue;
            }
            let (op, args, state, outcome) = (&record["op"], &record["args"], &record["state"], &record["outcome"]);
            let op = op.as_str().expect("op");
            let seq = record["seq"].as_str().unwrap_or("?");
            let step = record["step"].as_u64().unwrap_or(0);
            let label =
                if op == "edit" { format!("edit:{}", args["name"].as_str().unwrap_or("")) } else { op.to_owned() };
            let where_ = format!("{file} {seq} step {step} {label}");
            let editor = session.as_mut().expect("header first");
            let before_value = reference.clone().expect("header first");
            let before = editor.project().clone();
            STATE_TIME.with(|t| t.set(state["time"].as_f64()));
            editor.time = splice_model::migrate::exact_from_reference(
                state["time"].as_f64().unwrap_or(0.0),
                ref_fps,
                before.frame_rate,
            );
            editor.selected = state["selected"].as_str().map(ClipId::from);
            editor.linked_selection = state["linked"].as_bool().unwrap_or(true);
            editor.edit_block = state["block"].as_str().map(str::to_owned);
            let t = tally.entry(op.to_owned()).or_default();
            t.records += 1;
            let result: Result<bool, ModelError> = match op {
                "undo" => editor.try_undo(),
                "redo" => editor.try_redo(),
                _ => editor.apply(|p, ctx, ids| run(op, args, p, ctx, ids)),
            };
            let ours = match &result {
                Err(e) => Outcome::Refused(e.message.clone()),
                Ok(false) => Outcome::Unchanged,
                Ok(true) => Outcome::Accepted(Box::new(editor.project().as_ref().clone())),
            };
            if let Err(e) = &result {
                codes.entry(e.message.clone()).or_default().insert(e.code.as_str());
            }
            let (theirs, report) = expected(outcome, None);
            match &theirs {
                Outcome::Refused(_) => t.refused += 1,
                Outcome::Unchanged => t.unchanged += 1,
                Outcome::Accepted(_) => t.accepted += 1,
            }
            let mut verdict = agree(&ours, &theirs, &before_value, 1.0);
            // Strict checks on an accepted state.
            if verdict.is_ok() {
                if let Some(report) = &report {
                    let snapped: Vec<&str> = report.off_grid.iter().map(|o| o.path.as_str()).collect();
                    let test_data = seq == "edit-checks" && snapped.iter().all(|p| p.starts_with("clips[w"));
                    if !snapped.is_empty() {
                        if test_data {
                            *reasons.entry("off-grid test data").or_default() += 1;
                        } else {
                            verdict = Err(format!("migrating the reference's state snapped {snapped:?}"));
                        }
                    }
                }
                if let Outcome::Accepted(p) = &ours
                    && let Err(e) = frame_floats_exact(p)
                {
                    verdict = Err(e);
                }
            }
            let mut excused: Option<&'static str> = None;
            if let Err(problem) = &verdict {
                excused = excuse(op, &label, &ours, &theirs, &before, &before_value, args, editor, ref_fps, outcome);
                if excused.is_none() {
                    failures.push(format!("{where_}: {problem}"));
                }
            }
            match (excused, &verdict) {
                (Some(reason), _) => {
                    *reasons.entry(reason).or_default() += 1;
                    t.excused += 1;
                    t.passed += 1;
                    // Keep the undo history in step with the reference's.
                    match (&ours, &theirs) {
                        (Outcome::Unchanged | Outcome::Refused(_), Outcome::Accepted(_)) => {
                            editor.push_history(before.clone())
                        }
                        (Outcome::Accepted(_), Outcome::Unchanged | Outcome::Refused(_)) => editor.pop_history(),
                        _ => {}
                    }
                }
                (None, Ok(())) => t.passed += 1,
                (None, Err(_)) => {}
            }
            // Continue from the reference's state (its ids), keeping splice-model's undo steps.
            match theirs {
                Outcome::Accepted(after) => {
                    editor.replace_current(
                        ValidProject::check(*after).unwrap_or_else(|e| panic!("{where_}: the reference's state: {e}")),
                    );
                    reference = Some(outcome["accepted"].clone());
                }
                _ => editor.replace_current(before.clone()),
            }
        }
    }
    println!("\n| Operation | Traces | Accepted | Refused | Unchanged | Passing | Excused |");
    println!("|---|---:|---:|---:|---:|---:|---:|");
    let mut total = Tally::default();
    for (op, t) in &tally {
        println!(
            "| `{op}` | {} | {} | {} | {} | {} | {} |",
            t.records, t.accepted, t.refused, t.unchanged, t.passed, t.excused
        );
        total.records += t.records;
        total.passed += t.passed;
        total.excused += t.excused;
    }
    println!("| **all** | {} | | | | {} | {} |\n", total.records, total.passed, total.excused);
    println!("Excused, by listed divergence:");
    for (reason, n) in &reasons {
        println!("  {reason}: {n}");
    }
    println!("\nRefusal messages and their codes:");
    let mut ambiguous = Vec::new();
    for (message, set) in &codes {
        println!("  {} <- {message}", set.iter().copied().collect::<Vec<_>>().join(", "));
        // The reference words a dozen clip causes as one message; splice-model gives each its own
        // code, all in the clip family. Every other message has one code.
        let family = message == "This project file has an invalid clip." && set.iter().all(|c| c.starts_with("clip."));
        if set.len() > 1 && !family {
            ambiguous.push(message.clone());
        }
    }
    assert!(ambiguous.is_empty(), "messages with more than one code: {ambiguous:?}");
    let shown: Vec<&String> = failures.iter().take(60).collect();
    assert!(
        failures.is_empty(),
        "{} of {} records differ from the reference:\n{}",
        failures.len(),
        total.records,
        shown.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("\n")
    );
}

thread_local! {
    /// The reference's own playhead for the record being replayed (seconds).
    static STATE_TIME: std::cell::Cell<Option<f64>> = const { std::cell::Cell::new(None) };
}

fn outcome_state_time(_: &Value) -> Option<f64> {
    STATE_TIME.with(|t| t.get())
}

/// The listed divergence a differing record is, if any (see the module docs); each is checked by
/// reproducing the reference's outcome, not by its shape.
#[allow(clippy::too_many_arguments)]
fn excuse(
    op: &str,
    label: &str,
    ours: &Outcome,
    theirs: &Outcome,
    before: &ValidProject,
    before_value: &Value,
    args: &Value,
    editor: &Editor,
    ref_fps: f64,
    outcome: &Value,
) -> Option<&'static str> {
    if label == "edit:nullClip"
        && matches!((ours, theirs), (Outcome::Refused(a), Outcome::Refused(b))
            if a == "This project file has an invalid clip." && b == "Cannot read properties of null (reading 'keyframes')")
    {
        return Some("nullClip");
    }
    if let (Outcome::Unchanged, Outcome::Accepted(after)) = (ours, theirs)
        && **after == **before
    {
        return Some("float noise");
    }
    if op == "undo" || op == "redo" {
        return None;
    }
    if op == "setClipSpeed" && half_frame_tie(before, args, ours, theirs, before_value) {
        return Some("half-frame speed tie");
    }
    let ctx = Ctx {
        time: editor.time,
        selected: editor.selected.as_deref(),
        linking: editor.linked_selection,
        block: editor.edit_block.as_deref(),
    };
    let rerun = |project: &ValidProject| -> Outcome {
        let mut ids = Ids::counter("rerun-");
        match ops::with_reference_rounding(|| run(op, args, project, ctx, &mut ids)) {
            Err(e) => Outcome::Refused(e.message),
            Ok(None) => Outcome::Unchanged,
            Ok(Some(p)) => Outcome::Accepted(Box::new(p.into_project())),
        }
    };
    if agree(&rerun(before), theirs, before_value, 1.0).is_ok() {
        return Some(if matches!(op, "trimEdge" | "setClipSpeed") {
            "rounding past the source"
        } else {
            "float tie at an exact boundary"
        });
    }
    if let Some(rate) = literal_rate(ref_fps) {
        let lit_before = ValidProject::check(import(before_value, Some(rate)).project)
            .expect("the reference's project is valid at its literal rate");
        let raw_time = outcome_state_time(outcome).unwrap_or_else(|| editor.time.as_secs_f64());
        let lit_ctx_time = splice_model::migrate::exact_from_reference(raw_time, ref_fps, rate);
        let ctx = Ctx { time: lit_ctx_time, ..ctx };
        let mut ids = Ids::counter("literal-");
        let lit_ours = match ops::with_reference_rounding(|| run(op, args, &lit_before, ctx, &mut ids)) {
            Err(e) => Outcome::Refused(e.message),
            Ok(None) => Outcome::Unchanged,
            Ok(Some(p)) => Outcome::Accepted(Box::new(p.into_project())),
        };
        let (lit_theirs, _) = expected(outcome, Some(rate));
        // Two ticks (the literal rate's frames are not whole ticks), and the one microsecond by
        // which a 1 ppm rate difference can move the reference's whole-microsecond clip-marker time.
        let tolerance = if op == "addClipMarker" { 1e-6 / TICK_SECONDS } else { 2.0 };
        match agree(&lit_ours, &lit_theirs, before_value, tolerance) {
            Ok(()) => return Some("literal rate"),
            Err(e) if std::env::var("SPLICE_CONFORMANCE_DEBUG").is_ok() => println!("literal re-run: {e}"),
            Err(_) => {}
        }
    }
    None
}
