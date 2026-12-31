//! Differential conformance: replay every trace the reference editor recorded
//! (`native/conformance/traces`) through splice-model and require the same outcome.
//!
//! For each operation, the project before it is the reference's own state, migrated to exact
//! time. Undo and redo are ordinary records. Then:
//!
//! - **refused** by the reference: splice-model refuses with the same message, the one `Code`
//!   listed for it (`EXPECTED_CODES`; the generic invalid-clip message's cause per record), and a
//!   context that names a clip the operation touched (or the clip the cause names);
//! - **unchanged**: splice-model reports no change;
//! - **accepted**: splice-model's project equals the reference's, in the reference shape, after
//!   renaming only the ids the operation created and link group names.
//!
//! # Equality
//!
//! Every number agrees when its nearest whole tick count is at most one apart: one tick,
//! exactly, for times and values alike. Strict checks no rule can excuse: migrating the
//! reference's state reports no snap except the listed `edit-checks` fixtures; every frame
//! position splice-model writes is bit-for-bit `k / fps`; its project's duration is its clips'
//! end; and the result saves and reopens as the same project.
//!
//! # Listed divergences: predictions, not tolerances
//!
//! A record that differs passes only when a listed cause PREDICTS splice-model's outcome and the
//! outcome equals the prediction exactly. A rule's eligibility comes from the reference's record
//! and the before-state only, never from splice-model's outcome; and wherever the reference
//! changed nothing, splice-model must change nothing, exactly, except where the rule's cause
//! itself does (`cause_may_change`). Most predictions are the reference's own logic
//! (`ops::with_reference_rounding`) run on a counterfactual before-state that removes the cause:
//!
//! - **rounding past the source**: a trim the source stopped between frames; the trimmed clip's
//!   source ends at its last whole frame and each partner's 10 ms sooner (at the start edge, the
//!   In moves to a whole frame and is given back).
//! - **minimum length**: refused with `edit.minimum-length`, naming the clip that would be shorter
//!   than a frame or lengthened against the drag.
//! - **already past its source**: an end trim of a clip already past its source; its source ends
//!   where it reads now.
//! - **source allowance**: the reference's 10 ms past the source; the source 10 ms shorter, or,
//!   for a clip already past it, long enough.
//! - **literal rate**: a literal 23.976 / 29.97 / 59.94. Eligible when the reference's logic at
//!   exactly that float rate reproduces its outcome (to that rate's resolution, as its frames are
//!   not whole ticks); the prediction is the same logic at the rational rate.
//! - **half-frame speed tie**, **fade at a cut**, **clip marker at a clip's edge**: an exact
//!   boundary, where the reference's float picks a side; the prediction is computed exactly.
//! - **separated sound**: a picture's own sound, separated, stays switched off with its clip and
//!   keeps the transition it came in with; exactly the picture's, on the one new clip.
//! - **float noise**: the reference rewrote times by float noise only; no change.
//! - **ripple of an unmoved edge**: no change, where the reference snaps synced sound.
//! - **sub-tick keyframe time**: the same interpolation with the key at its nearest tick.
//! - **nullClip**: refused with `clip.id`, where the reference crashes.
//! - **extract without sync lock**: the reference's extract also cuts and closes up the tracks
//!   whose sync lock is off; splice-model's leaves them, as every other ripple does. The same
//!   extract on the timeline without their clips, which are then put back as they were.
//! - **extract past a linked clip**: where a clip that ends after the range begins is linked to one
//!   that does too and stays (locked, or without sync lock), the reference pulls the two apart, and
//!   mostly ends their link; splice-model refuses (`edit.link-aligned`).
//! - **a title's start**: the reference lets a title begin no earlier than what it was cut from;
//!   a title has no footage, so splice-model lets it (one that plays backwards, end later). The same trim with an hour before each title.
//!
//! # The self-test
//!
//! Every passing record, history included, receives every corruption that applies to it
//! (`INJECTIONS`: an unrelated clip's In by 2 ticks, 2 ppm and a frame, its start, length, track,
//! label, opacity, pan, volume and transition; a marker's time, note, colour and length; the
//! project's name and length; no change instead; a change instead; a wrong refusal code or clip;
//! an unlisted migration snap), and each must fail the record. The test counts tries and catches
//! per class and per rule and fails if any is zero. It runs in release builds (CI) or with
//! `SPLICE_INJECT=1`.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::sync::Arc;

use serde_json::Value;
use splice_model::edit::ops::{self, ClipPatch, Ctx, MarkerPatch, Move, PlaceMode, Placement, TrackPatch};
use splice_model::edit::session::Editor;
use splice_model::edit::{Edge, Ids, commit};
use splice_model::migrate::{ImportOptions, MigrationReport, export_reference, import_reference};
use splice_model::schema::{Clip, ClipKind, Project, SourceMarks, TrackRef, Transition};
use splice_model::time::TICKS_PER_SECOND;
use splice_model::{ClipId, Code, FrameRate, ModelError, Time, ValidProject};

/// The committed corpus, or another recorded with the same tool (`SPLICE_TRACES_DIR`).
fn traces_dir() -> PathBuf {
    match std::env::var_os("SPLICE_TRACES_DIR") {
        Some(dir) => PathBuf::from(dir),
        None => PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("conformance").join("traces"),
    }
}

fn read_trace(path: &PathBuf) -> Vec<Value> {
    let file = std::fs::File::open(path).expect("trace");
    let reader = BufReader::new(flate2::read::GzDecoder::new(file));
    reader.lines().map(|l| serde_json::from_str(&l.expect("line")).expect("json")).collect()
}

fn rational_oracle_input(before: &Value, record: &Value, file: &str) -> Value {
    let p = migrate(before);
    let stored_rate = before["fps"].as_f64().expect("reference fps");
    let seconds_at_rate = |value| {
        let time = splice_model::migrate::exact_from_reference(value, stored_rate, p.frame_rate);
        splice_model::migrate::reference_float(time, p.frame_rate)
    };
    let convert = |value: Option<&mut Value>| {
        if let Some(v) = value
            && let Some(seconds) = v.as_f64()
        {
            *v = Value::from(seconds_at_rate(seconds));
        }
    };

    let op = record["op"].as_str().expect("operation");
    let mut args = record["args"].clone();
    match op {
        "trimEdge" | "setMark" => convert(args.get_mut("at")),
        "rollEdit" => convert(args.get_mut("boundary")),
        "slipClip" | "slideClip" => convert(args.get_mut("delta")),
        "moveClip" => convert(args.get_mut("start")),
        "placeSource" => {
            for field in ["/options/at", "/options/marks/in", "/options/marks/out"] {
                convert(args.pointer_mut(field));
            }
        }
        "moveClips" => {
            for placement in args["placements"].as_array_mut().expect("placements") {
                convert(placement.get_mut("start"));
            }
        }
        _ => {}
    }
    let seq = record["seq"].as_str().expect("sequence");
    let step = record["step"].as_u64().expect("step");
    let mut ctx = record["state"].clone();
    ctx["time"] = Value::from(seconds_at_rate(ctx["time"].as_f64().unwrap_or(0.0)));
    serde_json::json!({"name": format!("{file}/{seq}/{step}"), "before": export_reference(&p), "op": op,
        "args": args, "ctx": {"time": ctx["time"], "selected": ctx["selected"], "linked": ctx["linked"], "block": ctx["block"]}})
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
/// A source coordinate argument (a clip marker's time or length, source In and Out marks): file
/// seconds, read as migration reads source coordinates (never rescaled at a literal rate).
fn source_seconds(p: &Project, v: Option<&Value>) -> Option<Time> {
    let s = v.filter(|v| !v.is_null())?.as_f64()?;
    let fps = REFERENCE_FPS.with(|f| f.get());
    Some(if fps != p.frame_rate.as_f64() {
        splice_model::migrate::float_side_ticks(s, fps, p.frame_rate)
    } else {
        splice_model::migrate::exact_from_reference(s, fps, p.frame_rate)
    })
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
                // The reference counts a marked range's frames at its own (float) rate, so its
                // marks are frame positions: read like every frame-derived position (at a literal
                // rate, the same frame of the exact rate), as the placed clip's In then is.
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
            // A clip marker's time and length are source coordinates; a sequence marker's are
            // timeline coordinates.
            let on_clip =
                p.clips.iter().any(|c| c.markers.iter().flatten().any(|m| m.id.as_deref() == args["id"].as_str()));
            let time = |v: Option<&Value>| if on_clip { source_seconds(p, v) } else { opt_seconds(p, v) };
            let mp = MarkerPatch {
                name: patch["name"].as_str().map(str::to_owned),
                color: patch["color"].as_str().map(str::to_owned),
                note: patch["note"].as_str().map(str::to_owned),
                duration: time(patch.get("duration")),
                time: time(patch.get("time")),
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

// ---------------------------------------------------------------- comparing

/// Two numbers agree when their nearest whole tick counts are at most one apart. Every number is
/// compared this way, times and values alike: the comparator is one tick, exactly.
fn same_number(x: f64, y: f64) -> bool {
    let scale = TICKS_PER_SECOND as f64;
    ((x * scale).round() - (y * scale).round()).abs() <= 1.0
}

fn same_value(a: Option<&Value>, b: Option<&Value>) -> bool {
    match (a, b) {
        (Some(Value::Number(x)), Some(Value::Number(y))) => {
            same_number(x.as_f64().unwrap_or(f64::NAN), y.as_f64().unwrap_or(f64::NAN))
        }
        (Some(x), Some(y)) => {
            let mut d = Vec::new();
            differ(x, y, "", &mut d);
            d.is_empty()
        }
        (None, None) => true,
        _ => false,
    }
}

/// One difference between two projects in the reference shape.
#[derive(Debug, Clone)]
struct Diff {
    /// `.clips[v3].in`, `.name`, `.markers[new#0].time`, ...
    path: String,
    ours: Option<Value>,
    theirs: Option<Value>,
}

impl std::fmt::Display for Diff {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {} / {}", self.path, short(self.ours.as_ref()), short(self.theirs.as_ref()))
    }
}

fn differ(a: &Value, b: &Value, path: &str, out: &mut Vec<Diff>) {
    let diff =
        |out: &mut Vec<Diff>| out.push(Diff { path: path.to_owned(), ours: Some(a.clone()), theirs: Some(b.clone()) });
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            if !same_number(x.as_f64().unwrap_or(f64::NAN), y.as_f64().unwrap_or(f64::NAN)) {
                diff(out);
            }
        }
        (Value::Object(x), Value::Object(y)) => {
            let keys: BTreeSet<&String> = x.keys().chain(y.keys()).collect();
            for k in keys {
                let at = format!("{path}.{k}");
                match (x.get(k), y.get(k)) {
                    (Some(p), Some(q)) => differ(p, q, &at, out),
                    (p, q) => out.push(Diff { path: at, ours: p.cloned(), theirs: q.cloned() }),
                }
            }
        }
        (Value::Array(x), Value::Array(y)) => {
            if x.len() != y.len() {
                out.push(Diff {
                    path: format!("{path}.length"),
                    ours: Some(Value::from(x.len())),
                    theirs: Some(Value::from(y.len())),
                });
            }
            for (i, (p, q)) in x.iter().zip(y).enumerate() {
                let label = p.get("id").and_then(Value::as_str).map_or(i.to_string(), str::to_owned);
                differ(p, q, &format!("{path}[{label}]"), out);
            }
        }
        _ => {
            if a != b {
                diff(out);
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

/// The ids a before-state has (clips, sequence and clip markers): anything else is new.
fn known_ids(before: &Value) -> HashSet<String> {
    let mut known: HashSet<String> = collect_ids(before, "clips").into_iter().collect();
    known.extend(collect_ids(before, "markers"));
    known
}

/// A project in the reference shape after the one normalisation (see the module docs).
fn shape(p: &Project, known: &HashSet<String>) -> Value {
    canonical(export_reference(p), known)
}

/// The value at a canonical path (`.clips[v3].in`, `.clips[v3].keyframes.opacity[0].value`).
fn value_at<'v>(v: &'v Value, path: &str) -> Option<&'v Value> {
    let mut at = v;
    for part in path.trim_start_matches('.').split('.') {
        match part.split_once('[') {
            Some((key, rest)) => {
                let label = rest.trim_end_matches(']');
                let list = at.get(key)?.as_array()?;
                at = list
                    .iter()
                    .find(|item| item.get("id").and_then(Value::as_str) == Some(label))
                    .or_else(|| label.parse::<usize>().ok().and_then(|i| list.get(i)))?;
            }
            None => at = at.get(part)?,
        }
    }
    Some(at)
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

// ---------------------------------------------------------------- outcomes and codes

/// What an operation did. A refusal carries the message and, for splice-model's, the code and
/// the clip its context names.
#[derive(Debug, Clone)]
enum Outcome {
    Refused(String, Option<&'static str>, Option<String>),
    Unchanged,
    Accepted(Box<Project>),
}

fn describe(o: &Outcome) -> String {
    match o {
        Outcome::Refused(m, code, clip) => format!("refused {m:?} ({code:?}, clip {clip:?})"),
        Outcome::Unchanged => "made no change".into(),
        Outcome::Accepted(_) => "accepted".into(),
    }
}

fn outcome_of(result: Result<Option<ValidProject>, ModelError>) -> Outcome {
    match result {
        Err(e) => Outcome::Refused(e.message, Some(e.code.as_str()), e.context.clip),
        Ok(None) => Outcome::Unchanged,
        Ok(Some(p)) => Outcome::Accepted(Box::new(p.into_project())),
    }
}

fn expected(outcome: &Value, rate: Option<FrameRate>) -> (Outcome, Option<MigrationReport>) {
    if let Some(m) = outcome.get("refused").and_then(Value::as_str) {
        return (Outcome::Refused(m.to_owned(), None, None), None);
    }
    if outcome.get("unchanged").is_some() {
        return (Outcome::Unchanged, None);
    }
    let imported = import(&outcome["accepted"], rate);
    (Outcome::Accepted(Box::new(imported.project)), Some(imported.report))
}

/// The `Code` each reference refusal message must come with, by message prefix.
const EXPECTED_CODES: &[(&str, &str)] = &[
    ("A title in this project has invalid text.", "clip.title"),
    ("A transition is at least one frame long.", "edit.argument"),
    ("Choose a clip speed between 10% and 1600%.", "edit.speed"),
    ("Choose a valid timeline track.", "edit.argument"),
    ("Choose insert, overwrite or append.", "edit.argument"),
    ("Circular nested sequence reference.", "project.nesting-cycle"),
    ("Circular subclip reference.", "subclip.cycle"),
    ("Clip extends beyond available source footage.", "edit.beyond-source"),
    ("Fitting this source range to the timeline range needs a speed outside", "edit.speed"),
    ("Linked audio and video must be edited together.", "edit.link-together"),
    ("Linked audio and video must stay aligned.", "edit.link-aligned"),
    ("Linked clip cannot be trimmed beyond its source.", "edit.beyond-source"),
    ("Mark a range at least one sequence frame long.", "edit.argument"),
    ("Mark a timeline In and Out first (I and O).", "edit.argument"),
    ("Media is unavailable.", "edit.argument"),
    ("Move blocked: ", "edit.overlap"),
    ("Move the cut outside the start of the following transition.", "edit.cut-in-transition"),
    ("Move the cut outside the transition before splitting this clip.", "edit.cut-in-transition"),
    ("Multicam angle references missing media.", "multicam.missing-media"),
    ("Mute audio tracks instead of hiding them.", "edit.argument"),
    ("Nested multicam clips are not supported.", "multicam.nested"),
    ("Select a clip under the playhead to add a clip marker.", "edit.argument"),
    ("Select a clip with an incoming transition.", "edit.argument"),
    ("Select a picture clip and a sound clip to link them.", "edit.refused"),
    ("Speed ramps on multicam clips are not supported.", "clip.effect-source"),
    ("Splice's engine has stopped.", "edit.refused"),
    ("Stabilize the clips inside a nested or multicam clip", "clip.effect-source"),
    ("Subclip references missing parent media.", "subclip.missing-parent"),
    ("The clips at this cut on ", "edit.transition-handles"),
    ("The edit would start before the beginning of the sequence.", "edit.argument"),
    ("The selection is already at the start of the sequence.", "edit.refused"),
    ("The source has too little media after its In mark", "edit.beyond-source"),
    ("The source has too little media before its Out mark", "edit.beyond-source"),
    ("There is no picture clip on ", "edit.refused"),
    ("There is no room to move the selection and keep its track spacing.", "edit.argument"),
    ("This project file has a clip placed past 24 hours on the timeline.", "clip.past-24h"),
    ("This project file has an invalid channel mapping.", "clip.audio-setting"),
    ("This project file has an invalid sound transition.", "clip.audio-setting"),
    ("This project file has an invalid transition clock.", "clip.clock"),
    ("This project file has invalid effects:", "clip.effects"),
    ("This project file has invalid keyframes.", "clip.keyframes"),
    ("This project file has invalid markers.", "markers.invalid"),
    ("This project file has invalid media.", "media.invalid"),
    ("This project file has invalid settings or timeline data.", "project.settings"),
    ("This project file has invalid track controls.", "track.controls"),
    ("This speed would make the clip shorter than a timeline frame.", "edit.speed"),
    ("This transition needs ", "edit.transition-handles"),
    ("Unlock ", "edit.track-locked"),
];

/// The reference words a dozen clip causes as one message; the cause of each record that has it
/// is the edit it makes (`tests/edit-checks.cjs` names them): its code and the clip it names.
const INVALID_CLIP: &str = "This project file has an invalid clip.";
const INVALID_CLIP_CAUSES: &[(&str, &str, Option<&str>)] = &[
    // `edit-checks` cases: the field each breaks, on the first clip (in order) the validator meets.
    ("edit:negStart", "clip.start", Some("w0")),
    ("edit:nanDuration", "clip.duration", Some("w0")),
    ("edit:zeroDuration", "clip.duration", Some("w1")),
    ("edit:negIn", "clip.in", Some("w1")),
    ("edit:negRipple", "clip.start", Some("w0")),
    ("edit:nanRipple", "clip.start", Some("w0")),
    ("edit:infStart", "clip.start", Some("w4")),
    ("edit:stringStart", "clip.start", Some("w4")),
    ("edit:dupId", "clip.duplicate-id", Some("w5")),
    ("edit:dupIdShared", "clip.duplicate-id", Some("w5")),
    ("edit:badType", "clip.type", Some("w5")),
    ("edit:badTrack", "clip.track", Some("w5")),
    ("edit:badLabel", "clip.color-label", Some("w5")),
    ("edit:badLink", "clip.link-group", Some("w5")),
    ("edit:missingMedia", "clip.media-missing", Some("w5")),
    // The media w5 plays is removed: v2, earlier in the list, plays it too.
    ("edit:removeMedia", "clip.media-missing", Some("v2")),
    // The nested sequence's first clip (w2, nested from the timeline) gets a negative start.
    ("edit:nestBadInner", "clip.start", Some("w2")),
];

/// The one code (and clip) a reference refusal must come with.
fn expected_refusal(r: &Record, message: &str) -> Result<(&'static str, Option<String>), String> {
    // A marker update that leaves a clip marker invalid: the clip holding the marker.
    if message == INVALID_CLIP && r.op == "updateMarker" {
        let holder = r
            .before
            .clips
            .iter()
            .find(|c| c.markers.iter().flatten().any(|m| m.id.as_deref() == r.args["id"].as_str()));
        return Ok(("clip.markers", holder.map(|c| c.id.to_string())));
    }
    // An operation that leaves a clip invalid: the reference's own logic names the cause.
    if message == INVALID_CLIP && r.op != "edit" && !r.history() {
        return match r.reference_rerun() {
            Outcome::Refused(m, Some(code), clip) if m == INVALID_CLIP => Ok((code, clip.clone())),
            other => Err(format!("the reference's logic does not reproduce {INVALID_CLIP:?}: {}", describe(other))),
        };
    }
    if message == INVALID_CLIP {
        return INVALID_CLIP_CAUSES
            .iter()
            .find(|(label, _, _)| *label == r.label)
            .map(|(_, code, clip)| (*code, clip.map(str::to_owned)))
            .ok_or_else(|| format!("no cause is listed for {INVALID_CLIP:?} on {}", r.label));
    }
    EXPECTED_CODES
        .iter()
        .find(|(prefix, _)| message.starts_with(prefix))
        .map(|(_, code)| (*code, None))
        .ok_or_else(|| format!("no expected code is listed for {message:?}"))
}

// ---------------------------------------------------------------- records

/// The literal float rate a project stored, as an exact rational (`23.976` is 2997/125), when it
/// is not exactly the standard rational the model reads it as.
fn literal_rate(fps: f64) -> Option<FrameRate> {
    let standard = FrameRate::from_fps(fps)?;
    if standard.as_f64() == fps {
        return None;
    }
    FrameRate::new((fps * 1000.0).round() as u32, 1000)
}

/// `edit-checks`' own timeline puts these clips off the frame grid on purpose
/// (`tests/edit-checks.cjs`): the only snaps migration may report, by clip, field and
/// displacement in frames.
const OFF_GRID_FIXTURES: &[(&str, &str, f64)] = &[
    ("w1", "start", 0.026273108099729825),
    ("w4", "start", -0.44353374393813283),
    ("w5", "start", 0.267423860387737),
    ("w6", "start", 0.33187976448436984),
    ("w7", "start", -0.1089194505980231),
    ("w8", "start", -0.1483394471686097),
    ("w9", "start", -0.49517783731914733),
    ("w10", "start", -0.11569886473716906),
    ("w11", "start", 0.15463861318085037),
    ("w12", "start", -0.2833700199996656),
    ("w13", "start", -0.005188608078697143),
];

/// One recorded operation and what the replay knows about it.
struct Record<'a> {
    op: &'a str,
    label: String,
    seq: &'a str,
    args: &'a Value,
    outcome: &'a Value,
    before: &'a ValidProject,
    before_value: &'a Value,
    known: HashSet<String>,
    time: Time,
    selected: Option<ClipId>,
    linking: bool,
    block: Option<String>,
    ref_fps: f64,
    raw_time: f64,
    theirs: Outcome,
    report: Option<MigrationReport>,
    literal: std::cell::OnceCell<bool>,
    theirs_shape: std::cell::OnceCell<Option<Value>>,
    before_shape: std::cell::OnceCell<Value>,
    /// The leaves of the before-state the reference left unchanged (see `unchanged_but_changed`).
    kept: std::cell::OnceCell<(BTreeMap<String, Value>, BTreeSet<String>)>,
    reference_rerun: std::cell::OnceCell<Outcome>,
    oracle: Option<Arc<Value>>,
    predictions: std::cell::OnceCell<Vec<(&'static str, Expect)>>,
}

impl Record<'_> {
    fn history(&self) -> bool {
        matches!(self.op, "undo" | "redo")
    }
    fn ctx(&self, time: Time) -> Ctx<'_> {
        Ctx { time, selected: self.selected.as_deref(), linking: self.linking, block: self.block.as_deref() }
    }
    fn before_shape(&self) -> &Value {
        self.before_shape.get_or_init(|| shape(self.before, &self.known))
    }
    fn theirs_shape(&self) -> Option<&Value> {
        self.theirs_shape
            .get_or_init(|| match &self.theirs {
                Outcome::Accepted(p) => Some(shape(p, &self.known)),
                _ => None,
            })
            .as_ref()
    }
    /// The operation again, with the reference's own rounding.
    fn reference_rerun(&self) -> &Outcome {
        self.reference_rerun.get_or_init(|| self.rerun_on(self.before))
    }
    /// The operation with the reference's rounding on a before-state the cause changed (a
    /// media length), the result given that change back.
    fn rerun_on(&self, before: &Project) -> Outcome {
        self.rerun_shifted(before, &[])
    }
    /// `rerun_on`, giving back In points the cause moved (clip id, amount).
    fn rerun_shifted(&self, before: &Project, offsets: &[(String, Time)]) -> Outcome {
        let Ok(before_valid) = ValidProject::check(before.clone()) else {
            return Outcome::Refused("the counterfactual state is invalid".into(), None, None);
        };
        let mut ids = Ids::counter("rerun-");
        let out = outcome_of(ops::with_reference_rounding(|| {
            run(self.op, self.args, &before_valid, self.ctx(self.time), &mut ids)
        }));
        match out {
            Outcome::Accepted(mut p) => {
                // Give back the media the cause changed (copies made for single clips included).
                p.clips.for_each_mut(|slot| {
                    if let Some(original) = slot.media_id.as_deref().and_then(|m| m.strip_prefix("cf:")) {
                        let original = original.split_once('|').map_or(original, |(m, _)| m).to_owned();
                        slot.to_mut().media_id = Some(original.into());
                    }
                });
                p.media = self.before.media.clone();
                for (id, offset) in offsets {
                    if let Some(i) = p.clips.position(id) {
                        let mut c = p.clips.make_mut(i);
                        c.source_in += *offset;
                    }
                }
                Outcome::Accepted(p)
            }
            other => other,
        }
    }
    /// The clip the operation names and, with linking on, its link group: the clips it touches.
    fn touched(&self) -> HashSet<String> {
        let mut out = HashSet::new();
        for list in [&self.args["ids"], &self.args["moves"], &self.args["placements"]] {
            for item in list.as_array().into_iter().flatten() {
                if let Some(id) = item.as_str().or_else(|| item["id"].as_str()) {
                    out.insert(id.to_owned());
                }
            }
        }
        // A marker's clip.
        if let Some(holder) =
            self.before.clips.iter().find(|c| {
                c.markers.iter().flatten().any(|m| m.id.is_some() && m.id.as_deref() == self.args["id"].as_str())
            })
        {
            out.insert(holder.id.to_string());
        }
        for key in ["id", "clipId"] {
            if let Some(clip) = self.args[key].as_str().and_then(|id| self.before.clip(id)) {
                out.insert(clip.id.to_string());
                if self.linking {
                    out.extend(splice_model::edit::group_members(self.before, clip).iter().map(|c| c.id.to_string()));
                }
            }
        }
        out
    }
    fn theirs_project(&self) -> Option<&Project> {
        match &self.theirs {
            Outcome::Accepted(p) => Some(p),
            _ => None,
        }
    }
}

/// How far past its source a clip reads (positive: past the end or before the start), exactly.
fn past_source(p: &Project, id: &str) -> Option<Time> {
    let c = p.clip(id)?;
    let media = c.media_id.as_deref().and_then(|m| p.media_by_id(m))?;
    if media.still == Some(true) {
        return None;
    }
    let used = c.duration.mul_f64(c.speed()).ok()?;
    Some((c.source_in + used - media.duration).max(Time::ZERO - c.source_in))
}

/// Whether the reference's raw after-state differs from its raw before-state only by float noise
/// (numbers within 1e-9 s, nothing else), and does differ.
fn raw_noise_only(before: &Value, after: &Value) -> bool {
    let mut d = Vec::new();
    raw_numbers_differ(before, after, &mut d);
    let mut shape_diffs = Vec::new();
    differ(before, after, "", &mut shape_diffs);
    !d.is_empty()
        && d.iter().all(|&(x, y)| (x - y).abs() <= 1e-9)
        && shape_diffs.iter().all(|s| matches!((&s.ours, &s.theirs), (Some(Value::Number(_)), Some(Value::Number(_)))))
}

fn raw_numbers_differ(a: &Value, b: &Value, out: &mut Vec<(f64, f64)>) {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) if x != y => {
            out.push((x.as_f64().unwrap_or(f64::NAN), y.as_f64().unwrap_or(f64::NAN)))
        }
        (Value::Object(x), Value::Object(y)) => {
            for (k, p) in x {
                if let Some(q) = y.get(k) {
                    raw_numbers_differ(p, q, out);
                }
            }
        }
        (Value::Array(x), Value::Array(y)) => x.iter().zip(y).for_each(|(p, q)| raw_numbers_differ(p, q, out)),
        _ => {}
    }
}

/// A time as the reference shape writes it.
fn time_value(t: Time, rate: FrameRate) -> Value {
    Value::from(splice_model::migrate::reference_float(t, rate))
}

// ---------------------------------------------------------------- predictions

/// What a listed cause makes splice-model's outcome be. Every rule predicts one outcome, exactly.
#[derive(Debug, Clone)]
enum Expect {
    /// A refusal with this code, naming this clip (when the cause names one), in these words
    /// (when the cause fixes them).
    Refused {
        code: &'static str,
        clip: Option<String>,
        message: Option<String>,
    },
    Unchanged,
    /// Exactly this state.
    State(Box<Project>),
    RawState(Arc<Value>),
    /// The reference's state with these canonical paths set (`None`: absent); nothing else may
    /// differ (the derived timeline length aside, which is checked against the clips).
    Patch(Vec<(String, Option<Value>)>),
}

/// The listed divergences, in the order they are tried (see the module docs).
const REASONS: &[&str] = &[
    "nullClip",
    "float noise",
    "rounding past the source",
    "minimum length",
    "already past its source",
    "source allowance",
    "half-frame speed tie",
    "literal rate",
    "fade at a cut",
    "separated sound",
    "clip marker at a clip's edge",
    "ripple of an unmoved edge",
    "sub-tick keyframe time",
    "extract without sync lock",
    "extract past a linked clip",
    "a title's start",
];

/// Ops whose reference implementation can rewrite a time it did not change by float noise.
const NOISE_OPS: &[&str] = &["trimEdge", "slipClip", "moveClips", "moveClip", "rollEdit", "slideClip", "nudge"];

/// Reference refusals of a trim that come after it computed its (rounded) edit.
fn after_the_edit(message: &str) -> bool {
    message.starts_with("Move blocked: ")
        || message.starts_with("This transition needs ")
        || message.starts_with("The clips at this cut on ")
        || message == "Linked clip cannot be trimmed beyond its source."
        || message.starts_with("Splice's engine has stopped.")
        || message == "Linked audio and video must stay aligned."
}

fn as_expect(o: &Outcome) -> Expect {
    match o {
        Outcome::Refused(m, code, clip) => {
            Expect::Refused { code: code.unwrap_or("?"), clip: clip.clone(), message: Some(m.clone()) }
        }
        Outcome::Unchanged => Expect::Unchanged,
        Outcome::Accepted(p) => Expect::State(p.clone()),
    }
}

fn oracle_expect(r: &Record, v: &Value) -> Expect {
    if let Some(p) = v.get("accepted") {
        assert!(p.is_object(), "rational oracle accepted state must be a project");
        Expect::RawState(Arc::new(canonical(p.clone(), &r.known)))
    } else if let Some(message) = v.get("refused").and_then(Value::as_str) {
        let (code, clip) = expected_refusal(r, message).expect("rational oracle refusal code");
        Expect::Refused { code, clip, message: Some(message.to_owned()) }
    } else if v.get("unchanged") == Some(&Value::Bool(true)) {
        Expect::Unchanged
    } else {
        panic!("invalid rational oracle outcome: {v}")
    }
}

/// The trimmed edge's requested move, from the before-state and the arguments.
fn requested(r: &Record) -> Option<(Edge, Time, std::cmp::Ordering)> {
    let clip = r.args["id"].as_str().and_then(|id| r.before.clip(id))?;
    let edge = edge(&r.args["edge"]);
    let at = seconds(r.before, &r.args["at"]);
    let old = if edge == Edge::Start { clip.start } else { clip.end() };
    Some((edge, at, at.cmp(&old)))
}

/// Every prediction for a record: (rule, expected outcome) for each rule the record and the
/// before-state make eligible. Nothing here reads splice-model's outcome.
fn predict(r: &Record) -> Vec<(&'static str, Expect)> {
    let mut out = Vec::new();
    let rate = r.before.frame_rate;
    let f = rate.frame();
    let theirs_msg = match &r.theirs {
        Outcome::Refused(m, ..) => Some(m.as_str()),
        _ => None,
    };
    let rerun_same = || !r.history() && same_outcome(r.reference_rerun(), &r.theirs, &r.known);

    // The reference crashes on `edit-checks`' null clip before its check runs; ours names the
    // clip's missing id.
    if r.label == "edit:nullClip" && theirs_msg == Some("Cannot read properties of null (reading 'keyframes')") {
        out.push(("nullClip", Expect::Refused { code: "clip.id", clip: None, message: Some(INVALID_CLIP.into()) }));
    }
    // The reference rewrote a time it did not change by float noise only.
    if NOISE_OPS.contains(&r.op)
        && literal_rate(r.ref_fps).is_none()
        && let Some(theirs) = r.theirs_project()
        && project_diffs(r.before, theirs, &r.known).is_empty()
        && raw_noise_only(r.before_value, &r.outcome["accepted"])
    {
        out.push(("float noise", Expect::Unchanged));
    }
    if r.op == "trimEdge" && rerun_same() {
        let touched = r.touched();
        // A trim the source's end stopped between frames: the reference rounds the edge to the
        // nearest frame, up to half a frame past the source, and lets linked partners read up to
        // 10 ms past theirs (and may then collide, or meet the stopped engine); splice-model stops
        // at the last whole frame inside the source and lets no partner read past it. Its outcome
        // is the reference's own on the same timeline with the trimmed clip's source ending at
        // that last whole frame and each partner's 10 ms shorter.
        if let Some((cf, offsets)) = trim_counterfactual(r) {
            out.push(("rounding past the source", as_expect(&r.rerun_shifted(&cf, &offsets))));
        }
        if let Some(expect) = title_start(r) {
            out.push(("a title's start", expect));
        }
        // An end trim of a clip that already reads past its source's end: the reference clamps
        // the edge to the source, moving it (inward, even against an outward drag) by less than
        // the frame its snapped length can follow; splice-model moves no edge it cannot. Its
        // outcome is the reference's own with each such clip's source ending where it reads now.
        if let Some(cf) = drag_counterfactual(r) {
            out.push(("already past its source", as_expect(&r.rerun_on(&cf))));
        }
        // A trim the one-frame minimum would turn against the drag: refused, naming the clip.
        if let Some((edge, at, drag)) = requested(r)
            && let Some(clip) = r.args["id"].as_str().and_then(|id| r.before.clip(id))
        {
            let inward = (edge == Edge::End && drag == std::cmp::Ordering::Less)
                || (edge == Edge::Start && drag == std::cmp::Ordering::Greater);
            let mut short: Option<String> = None;
            if inward && clip.duration < f && r.theirs_project().is_some() {
                short = Some(clip.id.to_string());
            }
            if theirs_msg == Some("Linked clip cannot be trimmed beyond its source.") {
                let boundary = rate.snap(at);
                let change = match edge {
                    Edge::End => (boundary - clip.end()).max(f - clip.duration),
                    Edge::Start => (clip.start - boundary).max(f - clip.duration),
                };
                short = short.or_else(|| {
                    splice_model::edit::partners_at_edge(r.before, clip, edge, r.linking)
                        .iter()
                        .find(|p| p.duration + change < f - Time::MILLISECOND)
                        .map(|p| p.id.to_string())
                });
            }
            if let Some(id) = short {
                out.push((
                    "minimum length",
                    Expect::Refused {
                        code: "edit.minimum-length",
                        clip: Some(id),
                        message: Some(ops::MINIMUM_LENGTH.into()),
                    },
                ));
            }
        }
        // A ripple trim whose shift moves no edge: the reference still ripples by it, snapping
        // off-grid following clips onto the frame grid; splice-model makes no change.
        if r.args["ripple"].as_bool() == Some(true)
            && let Some(theirs) = r.theirs_project()
        {
            let d = project_diffs(r.before, theirs, &r.known);
            let only_snaps = !d.is_empty()
                && d.iter().all(|d| {
                    d.path == ".duration"
                        || clip_field(&d.path).is_some_and(|(c, f2)| {
                            f2 == "start"
                                && !touched.contains(c)
                                && matches!((r.before.clip(c), theirs.clip(c)), (Some(b), Some(t))
                                    if !rate.is_on_grid(b.start) && rate.is_on_grid(t.start) && (t.start - b.start).abs() < f)
                        })
                });
            if only_snaps {
                out.push(("ripple of an unmoved edge", Expect::Unchanged));
            }
        }
    }
    // The reference allows an edit to leave a clip up to 10 ms past its source, and refuses an
    // edit of a clip that already reads past it by any amount; splice-model allows neither
    // reading past nor reading further past. Its outcome is the reference's own on the same
    // timeline with those clips' sources 10 ms shorter (cancelling the allowance), or, for a clip
    // that already read past its source, long enough.
    if rerun_same()
        && let Some(cf) = allowance_counterfactual(r)
    {
        out.push(("source allowance", as_expect(&r.rerun_on(&cf))));
    }
    // `setClipSpeed` whose exact new length is a whole number of frames and a half: splice-model
    // rounds it up; the reference's float came out a frame lower. Its linked partners follow.
    if r.op == "setClipSpeed"
        && let (Some(theirs), Some(clip), Some(speed)) =
            (r.theirs_project(), r.args["id"].as_str().and_then(|id| r.before.clip(id)), r.args["speed"].as_f64())
    {
        let frames = clip.duration.ticks() as f64 / rate.frame_ticks_f64() * clip.speed() / speed;
        let (up, down) = (rate.frames(frames.ceil() as i64), rate.frames(frames.floor() as i64));
        if (frames - frames.floor() - 0.5).abs() < 1e-9 && theirs.clip(&clip.id).is_some_and(|c| c.duration == down) {
            let mut patch = vec![(format!(".clips[{}].duration", clip.id), Some(time_value(up, rate)))];
            for id in r.touched() {
                if id != clip.id.as_str()
                    && let (Some(b), Some(t)) = (r.before.clip(&id), theirs.clip(&id))
                    && b.duration != t.duration
                {
                    patch.push((format!(".clips[{id}].duration"), Some(time_value(t.duration + f, rate))));
                }
            }
            out.push(("half-frame speed tie", Expect::Patch(patch)));
        }
    }
    // A cut exactly at a fade's end: the reference's offset came out a hair short, so it baked
    // the fade into volume keys (0 at 0, the clip's volume at the fade's length); splice-model
    // keeps the fade.
    let fade = fade_patch(r);
    if !fade.is_empty() {
        out.push(("fade at a cut", Expect::Patch(fade.clone())));
    }
    // A picture's own sound separated from it (Ctrl/Cmd+L): the reference switches a disabled
    // clip's sound on and drops the crossfade or dip it came in with; splice-model's sound is heard
    // as it was in the picture.
    let sound = separated_sound_patch(r);
    if !sound.is_empty() {
        out.push(("separated sound", Expect::Patch(sound)));
    }
    // A project storing a literal 23.976 / 29.97 / 59.94: the reference measures with its float
    // frame, 1 ppm off the rational. When the reference's own logic at exactly that float rate
    // reproduces its outcome (to that rate's resolution: its frames are not whole ticks),
    // splice-model's outcome is the same logic at the rational rate, exactly; with a trim or a
    // source allowance as above, on that cause's timeline.
    if literal_rate(r.ref_fps).is_some() && !r.history() && literal_reproduces(r) {
        out.push(("literal rate", oracle_expect(r, r.oracle.as_deref().expect("rational reference outcome"))));
    }
    // A clip marker with the playhead exactly on a clip's edge: whether that clip is under the
    // playhead is the reference's float's call. splice-model puts the same marker on the clip it
    // picks at that exact time, at that clip's source time.
    if r.op == "addClipMarker"
        && let Some(expect) = marker_moved(r)
    {
        out.push(("clip marker at a clip's edge", Expect::State(Box::new(expect))));
    }
    // A keyframe time the reference stores that is not a whole number of ticks: migration keeps
    // the nearest tick, so a value resampled between it and its neighbour is the same
    // interpolation with that tick time.
    let keys = subtick_patch(r);
    if !keys.is_empty() {
        out.push(("sub-tick keyframe time", Expect::Patch(keys)));
    }
    if let Some(expect) = extract_past_a_linked_clip(r) {
        out.push(("extract past a linked clip", expect));
    } else if let Some(expect) = extract_without_sync_lock(r) {
        out.push(("extract without sync lock", expect));
    }
    out
}

/// Whether an extract leaves a clip's track as it is.
fn left_by_extract(r: &Record, c: &Clip) -> bool {
    let state = r.before.track_state_of(&c.kind, c.track);
    state.locked == Some(true) || state.sync_locked == Some(false)
}

/// See "extract past a linked clip".
fn extract_past_a_linked_clip(r: &Record) -> Option<Expect> {
    if r.op != "liftRange" || r.args["extract"] != true {
        return None;
    }
    let from = r.before.marks.as_ref().filter(|m| m.mark_out.is_some())?.mark_in?;
    let (stay, go): (Vec<_>, Vec<_>) = r
        .before
        .clips
        .iter()
        .filter(|c| c.link_group.is_some() && (c.end() - from).as_secs_f64() > 1e-6)
        .partition(|c| left_by_extract(r, c));
    let apart = go.iter().any(|c| stay.iter().any(|s| s.link_group == c.link_group));
    apart.then_some(Expect::Refused { code: "edit.link-aligned", clip: None, message: None })
}

/// See "extract without sync lock".
fn extract_without_sync_lock(r: &Record) -> Option<Expect> {
    if r.op != "liftRange" || r.args["extract"] != true {
        return None;
    }
    let locked = |c: &Clip| r.before.track_locked(&c.kind, c.track);
    let stays = |c: &Clip| !locked(c) && left_by_extract(r, c);
    let all: Vec<&Arc<Clip>> = r.before.clips.iter().collect();
    if !all.iter().any(|c| stays(c)) {
        return None;
    }
    if all.iter().all(|c| stays(c) || locked(c)) {
        return Some(Expect::Refused { code: "edit.refused", clip: None, message: None });
    }
    let mut without = r.before.to_project();
    without.clips = all.iter().filter(|c| !stays(c)).map(|c| Arc::clone(c)).collect();
    // (Their links to clips that stay are of what lies before the range: nothing of that changes.)
    let with_a_stayer =
        |c: &Clip| c.link_group.is_some() && all.iter().any(|x| stays(x) && x.link_group == c.link_group);
    without.clips.for_each_mut(|slot| {
        if with_a_stayer(slot) {
            slot.to_mut().link_group = None;
        }
    });
    Some(match r.rerun_on(&without) {
        Outcome::Accepted(mut p) => {
            let mut clips: Vec<Arc<Clip>> = p.clips.iter().cloned().collect();
            for c in &mut clips {
                if let Some(b) = r.before.clip(&c.id).filter(|b| with_a_stayer(b)) {
                    Arc::make_mut(c).link_group.clone_from(&b.link_group);
                }
            }
            // Back into its place: before what is left of the clip that came after it.
            for (i, c) in all.iter().enumerate().filter(|(_, c)| stays(c)) {
                let next = all[i + 1..].iter().find_map(|n| clips.iter().position(|x| x.id == n.id));
                clips.insert(next.unwrap_or(clips.len()), Arc::clone(c));
            }
            p.clips = clips.into_iter().collect();
            as_expect(&outcome_of(commit(r.before, *p, r.ctx(r.time))))
        }
        other => as_expect(&other),
    })
}

/// The clip and the rest of a canonical path (`.clips[v3].in` is `("v3", "in")`).
fn clip_field(path: &str) -> Option<(&str, &str)> {
    let rest = path.strip_prefix(".clips[")?;
    let close = rest.find(']')?;
    Some((&rest[..close], rest[close + 1..].strip_prefix('.')?))
}

/// The fade a cut exactly at its end turned into keys: per clip, the fade-in kept and no keys.
fn fade_patch(r: &Record) -> Vec<(String, Option<Value>)> {
    const CUTS: &[&str] = &["placeSource", "liftRange", "split", "addEditAll", "deleteClips", "rippleDelete"];
    let Some(theirs) = r.theirs_project() else { return Vec::new() };
    if !CUTS.contains(&r.op) {
        return Vec::new();
    }
    let rate = r.before.frame_rate;
    let mut out = Vec::new();
    for c in theirs.clips.iter() {
        let Some(b) = r.before.clip(&c.id) else { continue };
        let Some(fade) = b.fade_in.filter(|x| *x > Time::ZERO) else { continue };
        let keys = c.keyframes.as_ref().and_then(|k| (k.len() == 1).then(|| k.get("volume")).flatten());
        let baked = b.keyframes.is_none()
            && c.fade_in.is_none_or(|x| x == Time::ZERO)
            && keys.is_some_and(|k| {
                k.len() == 2
                    && k[0].time == Time::ZERO
                    && k[0].value == 0.0
                    && k[1].time == fade
                    && (k[1].value - c.volume.unwrap_or(100.0)).abs() < 1e-9
            });
        if baked {
            out.push((format!(".clips[{}].fadeIn", c.id), Some(time_value(fade, rate))));
            out.push((format!(".clips[{}].keyframes", c.id), None));
        }
    }
    out
}

/// What the sound clip the reference made of a picture's own sound lacks of the picture: that it is
/// switched off, and the transition the sound came in with.
fn separated_sound_patch(r: &Record) -> Vec<(String, Option<Value>)> {
    let ids = strings(&r.args["ids"]);
    let (Some(theirs), true) = (r.theirs_project(), r.op == "toggleLink" && ids.len() == 1) else { return Vec::new() };
    let Some(b) = r.before.clip(&ids[0]).filter(|b| b.kind == ClipKind::Video && b.link_group.is_none()) else {
        return Vec::new();
    };
    if theirs.clips.len() != r.before.clips.len() + 1 {
        return Vec::new();
    }
    let path = |f: &str| format!(".clips[new#0].{f}");
    let was = |f: &str| value_at(r.before_shape(), &format!(".clips[{}].{f}", b.id)).cloned();
    let mut out = Vec::new();
    if !b.is_enabled() {
        out.push((path("enabled"), Some(Value::from(false))));
    }
    let comes_in = match b.transition_kind() {
        Transition::Dissolve | Transition::Wipe => "dissolve",
        Transition::Fade => "fade",
        _ => return out,
    };
    out.push((path("transition"), Some(Value::from(comes_in))));
    for f in ["transitionDuration", "transitionBefore", "transitionClock"] {
        if let Some(v) = was(f) {
            out.push((path(f), Some(v)));
        }
    }
    out
}

/// A before-state in which some clips read their own copy of their media, of the given length.
fn with_own_media(before: &Project, lengths: &[(String, Time)]) -> Project {
    let mut cf = before.clone();
    for (id, length) in lengths {
        let Some(i) = cf.clips.position(id) else { continue };
        let Some(m) = cf.clips[i].media_id.clone() else { continue };
        let Some(item) = cf.media_by_id(&m).cloned() else { continue };
        let mut copy = (*item).clone();
        copy.id = format!("cf:{m}|{id}").into();
        copy.duration = *length;
        let copy_id = copy.id.clone();
        cf.media.push(std::sync::Arc::new(copy));
        cf.clips.make_mut(i).media_id = Some(copy_id);
    }
    cf
}

/// Whether a clip reads a source whose length matters (not a still, no ramp).
fn plain_source(p: &Project, c: &splice_model::schema::Clip) -> Option<Time> {
    let media = c.media_id.as_deref().and_then(|m| p.media_by_id(m))?;
    (media.still != Some(true) && c.ramp().is_none()).then_some(media.duration)
}

/// The trim's counterfactual (see "rounding past the source"), when the record is a trim the
/// source stopped (the reference's outcome reads past a source, or is a refusal that comes after
/// its rounded edit): the before-state, and the In points to give back. At the end edge the
/// trimmed clip's source ends at its last whole frame and each partner's 10 ms sooner; at the
/// start edge the trimmed clip's In moves to its last whole frame (given back afterwards) and each
/// partner's 1 ms earlier (the reference's start allowance).
fn trim_counterfactual(r: &Record) -> Option<(Project, Vec<(String, Time)>)> {
    if r.op != "trimEdge" || r.history() {
        return None;
    }
    let touched = r.touched();
    let theirs_msg = match &r.theirs {
        Outcome::Refused(m, ..) => Some(m.as_str()),
        _ => None,
    };
    let past_in_theirs = r.theirs_project().is_some_and(|t| {
        touched.iter().any(|id| {
            past_source(t, id).is_some_and(|x| x > Time::ZERO)
                || matches!((r.before.clip(id), t.clip(id)), (Some(b), Some(c))
                    if c.source_in == Time::ZERO && b.source_in > Time::ZERO && r.before.frame_rate.is_on_grid(b.start))
        })
    });
    if !(past_in_theirs || theirs_msg.is_some_and(after_the_edit)) {
        return None;
    }
    let rate = r.before.frame_rate;
    let target = r.args["id"].as_str()?;
    let start_edge = edge(&r.args["edge"]) == Edge::Start;
    let mut lengths = Vec::new();
    let mut offsets: Vec<(String, Time)> = Vec::new();
    let mut cf = r.before.to_project();
    for id in &touched {
        let c = r.before.clip(id)?;
        let Some(m) = plain_source(r.before, c) else { continue };
        let speed = c.speed();
        // A reversed clip reads its source backwards: its start edge meets the source's end, its
        // end edge the source's start.
        let at_start = start_edge != c.is_reverse();
        match (at_start, id == target) {
            (false, true) => {
                let used = splice_model::edit::scale(c.duration, speed);
                let room = splice_model::edit::unscale(m - c.source_in - used, speed);
                let whole = c.source_in + used + splice_model::edit::scale(rate.frames(rate.frame_floor(room)), speed);
                if whole < m && whole >= c.source_in + used {
                    lengths.push((id.clone(), whole));
                }
            }
            (false, false) => lengths.push((id.clone(), m - Time::from_ticks(TICKS_PER_SECOND / 100))),
            (true, true) => {
                let whole = splice_model::edit::scale(
                    rate.frames(rate.frame_floor(splice_model::edit::unscale(c.source_in, speed))),
                    speed,
                );
                let rest = c.source_in - whole;
                if rest > Time::ZERO {
                    let i = cf.clips.position(id)?;
                    cf.clips.make_mut(i).source_in = whole;
                    offsets.push((id.clone(), rest));
                }
            }
            (true, false) => {
                let i = cf.clips.position(id)?;
                cf.clips.make_mut(i).source_in = c.source_in - Time::MILLISECOND;
                offsets.push((id.clone(), Time::MILLISECOND));
            }
        }
    }
    let target_changed = lengths.iter().any(|(id, _)| id == target) || offsets.iter().any(|(id, _)| id == target);
    target_changed.then(|| (with_own_media(&cf, &lengths), offsets))
}

/// See "a title's start": the reference's own outcome with an hour before the start of each title
/// that the trim would take further back than it goes, given back afterwards. (One that plays
/// backwards begins at its end edge.)
fn title_start(r: &Record) -> Option<Expect> {
    let (edge, at, _) = requested(r).filter(|_| r.op == "trimEdge" && !r.history())?;
    let target = r.before.clip(r.args["id"].as_str()?)?;
    let to = r.before.frame_rate.snap(at);
    let back = if edge == Edge::Start { target.start - to } else { to - target.end() };
    let hour = Time::from_secs(3600);
    let mut cf = r.before.to_project();
    let mut offsets = Vec::new();
    for id in r.touched() {
        let i = cf.clips.position(&id)?;
        let c = &r.before.clips[i];
        if c.kind == ClipKind::Title
            && (edge == Edge::Start) != c.is_reverse()
            && splice_model::edit::scale(back, c.speed()) > c.source_in
        {
            cf.clips.make_mut(i).source_in += hour;
            offsets.push((id, Time::ZERO - hour));
        }
    }
    if offsets.is_empty() {
        return None;
    }
    let mut out = r.rerun_shifted(&cf, &offsets);
    if let Outcome::Accepted(p) = &mut out {
        for (id, _) in &offsets {
            let i = p.clips.position(id)?;
            let kept = p.clips[i].source_in.max(Time::ZERO);
            p.clips.make_mut(i).source_in = kept;
        }
    }
    Some(as_expect(&out))
}

/// The drag's counterfactual (see "already past its source"): an end trim dragged outward where a
/// touched clip already reads past its source's end, with that clip's source ending where it
/// reads now.
fn drag_counterfactual(r: &Record) -> Option<Project> {
    if r.op != "trimEdge" || r.history() || edge(&r.args["edge"]) != Edge::End {
        return None;
    }
    let mut lengths = Vec::new();
    for id in r.touched() {
        let c = r.before.clip(&id)?;
        let Some(m) = plain_source(r.before, c) else { continue };
        let reads = c.source_in + splice_model::edit::scale(c.duration, c.speed());
        if !c.is_reverse() && reads > m {
            lengths.push((id.clone(), reads));
        }
    }
    (!lengths.is_empty()).then(|| with_own_media(r.before, &lengths))
}

/// The source allowance's counterfactual (see "source allowance").
fn allowance_counterfactual(r: &Record) -> Option<Project> {
    if r.history() {
        return None;
    }
    let allowance = Time::from_ticks(TICKS_PER_SECOND / 100);
    let mut lengths = Vec::new();
    match &r.theirs {
        Outcome::Accepted(theirs) => {
            for c in theirs.clips.iter() {
                let (Some(m), Some(past)) = (plain_source(theirs, c), past_source(theirs, &c.id)) else { continue };
                let was = past_source(r.before, &c.id).unwrap_or(Time::ZERO);
                if past > Time::ZERO && past <= allowance && was <= Time::ZERO && r.before.clip(&c.id).is_some() {
                    lengths.push((c.id.to_string(), m - allowance));
                }
            }
        }
        Outcome::Refused(m, ..)
            if m == "Clip extends beyond available source footage."
                || m == "Linked clip cannot be trimmed beyond its source." =>
        {
            for c in r.before.clips.iter() {
                let (Some(media), Some(past)) = (plain_source(r.before, c), past_source(r.before, &c.id)) else {
                    continue;
                };
                if past > Time::ZERO {
                    lengths.push((c.id.to_string(), media + past + Time::from_secs(1)));
                }
            }
        }
        _ => {}
    }
    (!lengths.is_empty()).then(|| with_own_media(r.before, &lengths))
}

/// Whether the reference's own logic at exactly its stored float rate reproduces its outcome, to
/// that rate's resolution: a frame of 2997/125 s is not a whole number of ticks, so each time
/// may differ by a few ticks, and a value derived from times by as much as those ticks move it.
fn literal_reproduces(r: &Record) -> bool {
    *r.literal.get_or_init(|| {
        let Some(rate) = literal_rate(r.ref_fps) else { return false };
        let Ok(before) = ValidProject::check(import(r.before_value, Some(rate)).project) else { return false };
        let time = splice_model::migrate::exact_from_reference(r.raw_time, r.ref_fps, rate);
        let mut ids = Ids::counter("literal-");
        let ours = outcome_of(ops::with_reference_rounding(|| run(r.op, r.args, &before, r.ctx(time), &mut ids)));
        let (theirs, _) = expected(r.outcome, Some(rate));
        // A change smaller than the resolution is no change, on either side.
        let before_shape = shape(&before, &r.known);
        let settle = |o: Outcome| match o {
            Outcome::Accepted(p) if near(&shape(&p, &r.known), &before_shape, false) => Outcome::Unchanged,
            other => other,
        };
        let (ours, theirs) = (settle(ours), settle(theirs));
        // A fade the reference baked at a cut exactly on its end (see "fade at a cut") is set
        // aside on the clips it concerns.
        let baked: HashSet<String> =
            fade_patch(r).iter().filter_map(|(path, _)| clip_field(path).map(|(c, _)| c.to_owned())).collect();
        let strip = |mut v: Value| {
            for c in v["clips"].as_array_mut().into_iter().flatten() {
                if c["id"].as_str().is_some_and(|id| baked.contains(id))
                    && let Some(o) = c.as_object_mut()
                {
                    o.shift_remove("fadeIn");
                    o.shift_remove("keyframes");
                }
            }
            v
        };
        let ok = match (&ours, &theirs) {
            (Outcome::Accepted(a), Outcome::Accepted(b)) => {
                near(&strip(shape(a, &r.known)), &strip(shape(b, &r.known)), false)
            }
            _ => same_outcome(&ours, &theirs, &r.known),
        };
        if !ok && std::env::var("SPLICE_DEBUG_LITERAL").is_ok() {
            let d = match (&ours, &theirs) {
                (Outcome::Accepted(a), Outcome::Accepted(b)) => {
                    project_diffs(a, b, &r.known).into_iter().take(3).map(|d| d.to_string()).collect()
                }
                _ => vec![describe(&ours), describe(&theirs)],
            };
            println!("LITERAL {} {}: {:?}", r.seq, r.label, d);
        }
        ok
    })
}

/// The literal rate's resolution (see `literal_reproduces`): 4 ticks, plus 1e-7 of the value;
/// a clip marker's time, which both editors round to whole microseconds, a microsecond more; and
/// keys of one property closer than that resolution are one key (the reference merges keys
/// within 1e-9 s, the ticks of a literal frame are a few times that).
fn near(a: &Value, b: &Value, marker: bool) -> bool {
    let resolution = 4.0 / TICKS_PER_SECOND as f64;
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            let (x, y) = (x.as_f64().unwrap_or(f64::NAN), y.as_f64().unwrap_or(f64::NAN));
            (x - y).abs() <= resolution + 1e-7 * y.abs() + if marker { 1e-6 } else { 0.0 }
        }
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len()
                && x.iter()
                    .all(|(k, v)| y.get(k).is_some_and(|w| near(v, w, (marker && k == "time") || (k == "markers"))))
        }
        (Value::Array(x), Value::Array(y)) => {
            let merged = |list: &Vec<Value>| -> Vec<Value> {
                let mut out: Vec<Value> = Vec::new();
                for item in list {
                    let t = item.get("time").and_then(Value::as_f64);
                    let keyed = item.get("value").is_some() && t.is_some();
                    if keyed
                        && let Some(last) = out.last_mut()
                        && let (Some(a), Some(b)) = (last.get("time").and_then(Value::as_f64), t)
                        && (a - b).abs() <= resolution
                    {
                        *last = item.clone();
                        continue;
                    }
                    out.push(item.clone());
                }
                out
            };
            let (x, y) = (merged(x), merged(y));
            x.len() == y.len() && x.iter().zip(&y).all(|(v, w)| near(v, w, marker))
        }
        _ => a == b,
    }
}

/// The source time Add Clip Marker writes on a clip for the record's playhead.
fn marker_time_at(r: &Record, id: &str) -> Option<Time> {
    let clip = r.before.clip(id)?;
    let rate = r.before.frame_rate;
    let at = rate.snap(r.time);
    let local = (at - clip.start).max(Time::ZERO).min(clip.duration - rate.frame());
    let source = ops::marker_at(r.before, clip, local);
    let seconds = (source.as_secs_f64() * 1e6).round() / 1e6;
    Some(splice_model::edit::curves::float_time(seconds, rate))
}

/// The reference's state with its new clip marker moved to the clip splice-model picks at the
/// exact playhead, when the playhead is exactly on a clip's edge and the two picks differ.
fn marker_moved(r: &Record) -> Option<Project> {
    let theirs = r.theirs_project()?;
    let rate = r.before.frame_rate;
    let (on, marker) = theirs.clips.iter().find_map(|c| {
        let had = r.before.clip(&c.id).map_or(0, |b| b.markers.as_ref().map_or(0, Vec::len));
        let now = c.markers.as_ref().map_or(0, Vec::len);
        if now == had + 1 { Some((c.id.to_string(), c.markers.as_ref()?.last()?.clone())) } else { None }
    })?;
    let t = r.time;
    if !r.before.clips.iter().any(|c| c.start == t || c.end() == t) {
        return None;
    }
    let under = |c: &splice_model::schema::Clip| {
        c.start <= t + Time::from_micros_approx(1) && t < c.end() - Time::from_micros_approx(1)
    };
    let pick = r
        .selected
        .as_deref()
        .and_then(|id| r.before.clip(id))
        .filter(|c| under(c))
        .or_else(|| splice_model::edit::clip_at(r.before, &ClipKind::Video, t))
        .or_else(|| splice_model::edit::clip_at(r.before, &ClipKind::Audio, t))?;
    if pick.id == on.as_str() || pick.kind == ClipKind::Title {
        return None;
    }
    let mut expect = theirs.clone();
    let i = expect.clips.position(&on)?;
    expect.clips.make_mut(i).markers.as_mut()?.pop();
    let j = expect.clips.position(&pick.id)?;
    let mut moved = marker;
    moved.time = marker_time_at(r, &pick.id)?;
    expect.clips.make_mut(j).markers.get_or_insert_with(Vec::new).push(moved);
    let _ = rate;
    Some(expect)
}

/// The values the reference resampled between keys whose time is not a whole tick, as the same
/// linear interpolation with those keys at their nearest tick.
fn subtick_patch(r: &Record) -> Vec<(String, Option<Value>)> {
    let Some(theirs) = r.theirs_project() else { return Vec::new() };
    let Some(theirs_shape) = r.theirs_shape() else { return Vec::new() };
    let mut out = Vec::new();
    let raw_clips = r.before_value["clips"].as_array();
    for (i, c) in theirs.clips.iter().enumerate() {
        let (Some(b), Some(raw)) = (
            r.before.clip(&c.id),
            raw_clips.and_then(|cs| cs.iter().find(|x| x["id"].as_str() == Some(c.id.as_str()))),
        ) else {
            continue;
        };
        let id = theirs_shape["clips"][i]["id"].as_str().unwrap_or_default().to_owned();
        for (prop, keys) in c.keyframes.iter().flatten() {
            let raw_keys: Vec<(f64, f64)> = raw["keyframes"][prop.as_str()]
                .as_array()
                .map(|a| a.iter().filter_map(|k| Some((k["time"].as_f64()?, k["value"].as_f64()?))).collect())
                .unwrap_or_default();
            let tick_keys: Vec<(f64, f64)> = b
                .keyframes
                .as_ref()
                .and_then(|k| k.get(prop))
                .map(|l| l.iter().map(|k| (k.time.as_secs_f64(), k.value)).collect())
                .unwrap_or_default();
            if raw_keys.len() != tick_keys.len()
                || !raw_keys.iter().any(|(t, _)| {
                    let x = t * TICKS_PER_SECOND as f64;
                    (x - x.round()).abs() > 1e-3
                })
            {
                continue;
            }
            // The clip's timeline moved by `head`: a key at time u of the new clip samples the old
            // clip at u + head.
            let head = (c.start - b.start).as_secs_f64();
            for (j, key) in keys.iter().enumerate() {
                let u = key.time.as_secs_f64() + head;
                let segment = raw_keys.windows(2).position(|w| w[0].0 <= u && u <= w[1].0);
                let Some(s) = segment else { continue };
                let (raw_v, (ta, va), (tb, vb)) = (key.value, tick_keys[s], tick_keys[s + 1]);
                let interpolated = va + (vb - va) * (u - ta) / (tb - ta);
                let (rta, rva) = raw_keys[s];
                let (rtb, rvb) = raw_keys[s + 1];
                let reference = rva + (rvb - rva) * (u - rta) / (rtb - rta);
                if (reference - raw_v).abs() < 1e-9 && (interpolated - raw_v).abs() > 1e-12 * raw_v.abs().max(1.0) {
                    out.push((format!(".clips[{id}].keyframes.{prop}[{j}].value"), Some(Value::from(interpolated))));
                }
            }
        }
    }
    out
}

// ---------------------------------------------------------------- the gate

/// The checks no listed divergence can excuse.
fn strict(r: &Record, ours: &Outcome, full: bool) -> Result<(), String> {
    if let Some(report) = &r.report {
        let unlisted: Vec<String> = report
            .off_grid
            .iter()
            .filter(|snap| {
                !(r.seq == "edit-checks"
                    && OFF_GRID_FIXTURES.iter().any(|(clip, field, off)| {
                        snap.path == format!("clips[{clip}].{field}") && (snap.off - off).abs() < 1e-9
                    }))
            })
            .map(|snap| format!("{} by {} frame", snap.path, snap.off))
            .collect();
        if !unlisted.is_empty() {
            return Err(format!(
                "migrating the reference's state snapped {} (not listed fixtures)",
                unlisted.join(", ")
            ));
        }
    }
    if let Outcome::Accepted(p) = ours {
        if p.duration != Some(p.timeline_end()) {
            return Err(format!("the project's duration {:?} is not its clips' end {}", p.duration, p.timeline_end()));
        }
        if full {
            frame_floats_exact(p)?;
            let reopened = splice_model::migrate::open_native(&splice_model::migrate::save_native(p))
                .map_err(|e| format!("the result does not reopen: {}", e.message))?;
            if export_reference(&reopened) != export_reference(p) {
                return Err("the result reopens as a different project".into());
            }
        }
    }
    // A refusal that matches the reference's message must carry the one code (and clip) listed
    // for it.
    if let (Outcome::Refused(message, code, clip), Outcome::Refused(theirs, ..)) = (ours, &r.theirs)
        && message == theirs
    {
        let (want, want_clip) =
            expected_refusal(r, theirs).map_err(|e| format!("{e} (splice-model: {code:?}, clip {clip:?})"))?;
        if *code != Some(want) {
            return Err(format!("{theirs:?} came with {code:?}, expected {want}"));
        }
        if want_clip.is_some() && *clip != want_clip {
            return Err(format!("{theirs:?} names clip {clip:?}, expected {want_clip:?}"));
        }
    }
    // A refusal that names a clip names one the operation touched: a clip its arguments name (and
    // their links), or for an edit, a clip the edit changed (or the clip its listed cause names).
    let listed = match (ours, &r.theirs) {
        (Outcome::Refused(m, ..), Outcome::Refused(t, ..)) if m == t => {
            expected_refusal(r, t).ok().and_then(|(_, clip)| clip)
        }
        _ => None,
    };
    if let Outcome::Refused(_, _, Some(c)) = ours
        && listed.as_ref() != Some(c)
    {
        let ok = if r.op == "edit" { edited_clips(r).contains(c) } else { r.touched().contains(c) };
        if !ok {
            return Err(format!("the refusal names clip {c}, which the operation does not touch"));
        }
    }
    Ok(())
}

/// The ids of the clips an `edit` record's candidate adds or changes.
fn edited_clips(r: &Record) -> HashSet<String> {
    let before: HashMap<&str, &Value> = r.before_value["clips"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| Some((c.get("id")?.as_str()?, c)))
        .collect();
    r.args["candidate"]["clips"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| {
            let id = c.get("id")?.as_str()?;
            (before.get(id) != Some(&c)).then(|| id.to_owned())
        })
        .collect()
}

/// Whether splice-model's outcome is exactly the predicted one.
fn meets(r: &Record, ours: &Outcome, expect: &Expect) -> Result<(), String> {
    match (expect, ours) {
        (Expect::Unchanged, Outcome::Unchanged) => Ok(()),
        (Expect::Refused { code, clip, message }, Outcome::Refused(m, c, cl)) => {
            if Some(*code) != *c {
                return Err(format!("expected code {code}, got {c:?}"));
            }
            if clip.is_some() && cl != clip {
                return Err(format!("expected clip {clip:?}, got {cl:?}"));
            }
            if message.as_ref().is_some_and(|x| x != m) {
                return Err(format!("expected {message:?}, got {m:?}"));
            }
            Ok(())
        }
        (Expect::State(p), Outcome::Accepted(mine)) => {
            let d = project_diffs(mine, p, &r.known);
            if d.is_empty() { Ok(()) } else { Err(format!("differs from the prediction at {}", d[0])) }
        }
        (Expect::RawState(p), Outcome::Accepted(mine)) => {
            let ours = shape(mine, &r.known);
            let mut d = Vec::new();
            differ(&ours, p, "", &mut d);
            if d.is_empty() { Ok(()) } else { Err(format!("differs from the prediction at {}", d[0])) }
        }
        (Expect::Patch(patch), Outcome::Accepted(mine)) => {
            let Some(theirs_shape) = r.theirs_shape() else { return Err("no reference state".into()) };
            let ours_shape = shape(mine, &r.known);
            let mut d = Vec::new();
            differ(&ours_shape, theirs_shape, "", &mut d);
            for diff in &d {
                if diff.path == ".duration" {
                    continue;
                }
                if !patch.iter().any(|(path, _)| *path == diff.path) {
                    return Err(format!("{diff} is not predicted"));
                }
            }
            for (path, want) in patch {
                if !same_value(value_at(&ours_shape, path), want.as_ref()) {
                    return Err(format!(
                        "{path}: {} / predicted {}",
                        short(value_at(&ours_shape, path)),
                        short(want.as_ref())
                    ));
                }
            }
            Ok(())
        }
        (Expect::Refused { message, .. }, o) => {
            Err(format!("predicted a refusal ({message:?}), splice-model {}", describe(o)))
        }
        (e, o) => Err(format!("predicted {}, splice-model {}", expect_name(e), describe(o))),
    }
}

fn expect_name(e: &Expect) -> &'static str {
    match e {
        Expect::Refused { .. } => "a refusal",
        Expect::Unchanged => "no change",
        Expect::State(_) | Expect::RawState(_) | Expect::Patch(_) => "a state",
    }
}

/// The differences between two outcomes (`None`: different kinds or messages).
fn outcome_diffs(ours: &Outcome, theirs: &Outcome, known: &HashSet<String>) -> Option<Vec<Diff>> {
    match (ours, theirs) {
        (Outcome::Refused(a, ..), Outcome::Refused(b, ..)) if a == b => Some(Vec::new()),
        (Outcome::Unchanged, Outcome::Unchanged) => Some(Vec::new()),
        (Outcome::Accepted(a), Outcome::Accepted(b)) => Some(project_diffs(a, b, known)),
        _ => None,
    }
}

fn project_diffs(ours: &Project, theirs: &Project, known: &HashSet<String>) -> Vec<Diff> {
    let mut diffs = Vec::new();
    differ(&shape(ours, known), &shape(theirs, known), "", &mut diffs);
    diffs
}

fn same_outcome(ours: &Outcome, theirs: &Outcome, known: &HashSet<String>) -> bool {
    outcome_diffs(ours, theirs, known).is_some_and(|d| d.is_empty())
}

/// Every leaf of a project in the reference shape, keyed by its path with list items named by
/// their ids (so a clip keeps its path when others are added or removed).
fn leaves(v: &Value, path: &str, out: &mut BTreeMap<String, Value>) {
    match v {
        Value::Object(o) => {
            for (k, x) in o {
                leaves(x, &format!("{path}.{k}"), out);
            }
        }
        Value::Array(a) => {
            for (i, x) in a.iter().enumerate() {
                let label = x.get("id").and_then(Value::as_str).map_or(i.to_string(), str::to_owned);
                leaves(x, &format!("{path}[{label}]"), out);
            }
        }
        leaf => {
            out.insert(path.to_owned(), leaf.clone());
        }
    }
}

/// The paths splice-model changed (from the before-state) that the reference did not: every
/// leaf, the derived timeline length aside.
fn unchanged_but_changed(r: &Record, ours_shape: &Value) -> Vec<String> {
    // The leaves the reference kept, and every leaf either state has.
    let (kept, known) = r.kept.get_or_init(|| {
        let mut before = BTreeMap::new();
        leaves(r.before_shape(), "", &mut before);
        let mut theirs = BTreeMap::new();
        if let Some(t) = r.theirs_shape() {
            leaves(t, "", &mut theirs);
        }
        let known: BTreeSet<String> = before.keys().chain(theirs.keys()).cloned().collect();
        let kept = before.into_iter().filter(|(k, v)| k != ".duration" && same_value(Some(v), theirs.get(k))).collect();
        (kept, known)
    });
    let mut ours = BTreeMap::new();
    leaves(ours_shape, "", &mut ours);
    let mut out: Vec<String> =
        kept.iter().filter(|(k, v)| !same_value(Some(v), ours.get(*k))).map(|(k, _)| k.to_owned()).collect();
    // A leaf neither the before-state nor the reference has.
    out.extend(ours.keys().filter(|k| !known.contains(*k)).cloned());
    out
}

/// The fields a rule's cause may change where the reference changed nothing: the clip-marker tie
/// puts the marker on another clip; the source allowance shortens the clip the operation names
/// (or a partner) to stay inside the source; at a literal rate, the clip the operation names may
/// move by the room the rational rate leaves and the float rate does not; a separated sound has a
/// switch and a transition the reference gave it none of.
fn cause_may_change(r: &Record, rule: &str, path: &str) -> bool {
    let named = || clip_field(path).is_some_and(|(c, _)| r.touched().contains(c));
    match rule {
        "clip marker at a clip's edge" => path.contains(".markers"),
        "source allowance" => {
            named() && clip_field(path).is_some_and(|(_, f)| matches!(f, "duration" | "start" | "in"))
        }
        "literal rate" => named() && clip_field(path).is_some_and(|(_, f)| f == "in"),
        "separated sound" => {
            clip_field(path).is_some_and(|(c, f)| c == "new#0" && (f == "enabled" || f.starts_with("transition")))
        }
        _ => false,
    }
}

/// The verdict on one record: `Ok(None)` when splice-model's outcome is the reference's,
/// `Ok(Some(rule))` when it is exactly what a listed cause predicts, `Err` otherwise.
fn judge(r: &Record, ours: &Outcome, full: bool) -> Result<Option<&'static str>, String> {
    strict(r, ours, full)?;
    let exact = match (ours, &r.theirs) {
        (Outcome::Accepted(a), Outcome::Accepted(_)) => {
            let ours_shape = shape(a, &r.known);
            let mut d = Vec::new();
            differ(&ours_shape, r.theirs_shape().expect("accepted"), "", &mut d);
            d.is_empty()
        }
        _ => same_outcome(ours, &r.theirs, &r.known),
    };
    if exact {
        return Ok(None);
    }
    // What the reference left unchanged, splice-model leaves unchanged, exactly, unless the rule's
    // cause changes it (`cause_may_change`).
    // (When the reference made no state, the rule's prediction is an exact state of its own.)
    let untouched = match (ours, &r.theirs) {
        (Outcome::Accepted(a), Outcome::Accepted(_)) => unchanged_but_changed(r, &shape(a, &r.known)),
        _ => Vec::new(),
    };
    let mut misses = Vec::new();
    for (rule, expect) in r.predictions.get_or_init(|| predict(r)) {
        if let Some(path) = untouched.iter().find(|p| !cause_may_change(r, rule, p)) {
            misses.push(format!("{rule}: {path} changed where the reference left it"));
            continue;
        }
        match meets(r, ours, expect) {
            Ok(()) => return Ok(Some(rule)),
            Err(e) => misses.push(format!("{rule}: {e}")),
        }
    }
    let what = match outcome_diffs(ours, &r.theirs, &r.known) {
        Some(mut d) => {
            d.truncate(std::env::var("SPLICE_DIFFS").ok().and_then(|n| n.parse().ok()).unwrap_or(6));
            format!("projects differ:\n      {}", d.iter().map(Diff::to_string).collect::<Vec<_>>().join("\n      "))
        }
        None => format!("reference {}, splice-model {}", describe(&r.theirs), describe(ours)),
    };
    Err(if misses.is_empty() { what } else { format!("{what}\n      (rules: {})", misses.join("; ")) })
}

// ---------------------------------------------------------------- injections

/// The corruptions the self-test makes in every passing record they apply to; each must fail it.
const INJECTIONS: &[&str] = &[
    "unrelated source In +2 ticks",
    "unrelated source In +2 ppm",
    "unrelated source In +1 frame",
    "unrelated start +1 frame",
    "unrelated length +1 frame",
    "unrelated track",
    "unrelated label",
    "unrelated opacity",
    "unrelated pan",
    "unrelated volume",
    "unrelated transition length",
    "marker time +1 frame",
    "marker note",
    "marker colour",
    "marker length",
    "project name",
    "project length +12 h",
    "no change instead",
    "a change instead",
    "wrong refusal code",
    "wrong refusal clip",
    "unlisted migration snap",
];

/// The corrupted variants of a passing record: (class, our outcome, the reference's outcome).
/// One injection: its class, our corrupted outcome, and (for a corruption of the reference's
/// record) the reference's outcome and migration report.
type Injection = (&'static str, Outcome, Option<(Outcome, Option<MigrationReport>)>);

fn injections(r: &Record, ours: &Outcome) -> Vec<Injection> {
    let mut out: Vec<Injection> = Vec::new();
    match ours {
        Outcome::Accepted(p) => {
            let f = p.frame_rate.frame();
            let theirs = r.theirs_project();
            // A clip the reference left as it was (or, when it made no state, one the
            // before-state has and ours kept).
            let unrelated = p.clips.iter().position(|c| {
                r.before
                    .clip(&c.id)
                    .is_some_and(|b| **b == **c && theirs.is_none_or(|t| t.clip(&c.id).is_some_and(|x| **x == **c)))
            });
            let mut with = |name: &'static str, change: &dyn Fn(&mut Project)| {
                let mut q = (**p).clone();
                change(&mut q);
                out.push((name, Outcome::Accepted(Box::new(q)), None));
            };
            if let Some(i) = unrelated {
                with("unrelated source In +2 ticks", &|q| q.clips.make_mut(i).source_in += Time::from_ticks(2));
                let in_now = p.clips[i].source_in;
                if in_now > Time::from_secs(1) {
                    with("unrelated source In +2 ppm", &|q| {
                        q.clips.make_mut(i).source_in += in_now.mul_f64(2e-6).unwrap_or(Time::TICK)
                    });
                }
                with("unrelated source In +1 frame", &|q| q.clips.make_mut(i).source_in += f);
                with("unrelated start +1 frame", &|q| q.clips.make_mut(i).start += f);
                with("unrelated length +1 frame", &|q| q.clips.make_mut(i).duration += f);
                with("unrelated track", &|q| {
                    let t = q.clips[i].track;
                    let next = splice_model::schema::TrackRef::new(t.kind(), i64::from(t.index()) + 1)
                        .or_else(|| splice_model::schema::TrackRef::new(t.kind(), i64::from(t.index()) - 1));
                    if let Some(next) = next {
                        q.clips.make_mut(i).track = next;
                    }
                });
                with("unrelated label", &|q| q.clips.make_mut(i).color_label = Some("injected".into()));
                with("unrelated opacity", &|q| q.clips.make_mut(i).opacity = Some(7.0));
                with("unrelated pan", &|q| q.clips.make_mut(i).pan = Some(9.0));
                with("unrelated volume", &|q| q.clips.make_mut(i).volume = Some(34.0));
                with("unrelated transition length", &|q| {
                    let mut c = q.clips.make_mut(i);
                    c.transition_duration = Some(c.transition_duration.unwrap_or(Time::ZERO) + f);
                });
            }
            // A sequence marker the reference left as it was.
            let marker = p.markers.as_ref().and_then(|list| {
                list.iter().position(|m| {
                    r.before.markers.iter().flatten().any(|b| b == m)
                        && theirs.is_none_or(|t| t.markers.iter().flatten().any(|x| x == m))
                })
            });
            if let Some(j) = marker {
                let edit = |q: &mut Project, change: &dyn Fn(&mut splice_model::schema::Marker)| {
                    if let Some(m) = q.markers.as_mut().and_then(|l| l.get_mut(j)) {
                        change(m);
                    }
                };
                with("marker time +1 frame", &|q| edit(q, &|m| m.time += f));
                with("marker note", &|q| edit(q, &|m| m.note = Some("injected".into())));
                with("marker colour", &|q| {
                    edit(q, &|m| m.color = Some(if m.color.as_deref() == Some("red") { "cyan" } else { "red" }.into()))
                });
                with("marker length", &|q| edit(q, &|m| m.duration = Some(m.duration.unwrap_or(Time::ZERO) + f)));
            }
            with("project name", &|q| q.name.push_str(" (injected)"));
            with("project length +12 h", &|q| {
                q.duration = Some(q.duration.unwrap_or(Time::ZERO) + Time::from_secs(12 * 3600))
            });
            if !matches!(r.theirs, Outcome::Unchanged) {
                out.push(("no change instead", Outcome::Unchanged, None));
            }
        }
        Outcome::Refused(m, code, clip) => {
            let wrong = if *code == Some("edit.refused") { "edit.argument" } else { "edit.refused" };
            out.push(("wrong refusal code", Outcome::Refused(m.clone(), Some(wrong), clip.clone()), None));
            if clip.is_some() {
                out.push(("wrong refusal clip", Outcome::Refused(m.clone(), *code, Some("injected".into())), None));
            }
            if !matches!(r.theirs, Outcome::Unchanged) {
                out.push(("no change instead", Outcome::Unchanged, None));
            }
        }
        Outcome::Unchanged => {
            let mut q = r.before.to_project();
            q.name.push_str(" (injected)");
            out.push(("a change instead", Outcome::Accepted(Box::new(q)), None));
        }
    }
    // The reference's state with a picture moved off the frame grid: migration reports it.
    if r.theirs_project().is_some() {
        let mut raw = r.outcome["accepted"].clone();
        if let Some(clip) = raw["clips"].as_array_mut().and_then(|c| c.iter_mut().find(|c| c["type"] == "video")) {
            let start = clip["start"].as_f64().unwrap_or(0.0) + 0.3 / r.ref_fps;
            clip["start"] = Value::from(start);
            let (t, rep) = expected(&serde_json::json!({"accepted": raw}), None);
            out.push(("unlisted migration snap", ours.clone(), Some((t, rep))));
        }
    }
    out
}

/// Judge a record again with the reference's outcome replaced (its predictions recomputed).
fn judge_with(
    r: &Record,
    ours: &Outcome,
    theirs: Outcome,
    report: Option<MigrationReport>,
) -> Result<Option<&'static str>, String> {
    let swapped = Record {
        theirs,
        report,
        theirs_shape: std::cell::OnceCell::new(),
        before_shape: r.before_shape.clone(),
        kept: std::cell::OnceCell::new(),
        literal: std::cell::OnceCell::new(),
        reference_rerun: r.reference_rerun.clone(),
        oracle: r.oracle.clone(),
        predictions: std::cell::OnceCell::new(),
        known: r.known.clone(),
        selected: r.selected.clone(),
        block: r.block.clone(),
        label: r.label.clone(),
        ..*r
    };
    judge(&swapped, ours, false)
}

// ---------------------------------------------------------------- the replay

#[derive(Default)]
struct Tally {
    records: usize,
    accepted: usize,
    refused: usize,
    unchanged: usize,
    passed: usize,
    excused: usize,
}

fn trace_paths() -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = std::fs::read_dir(traces_dir())
        .expect("native/conformance/traces exists (run native/conformance/tools/record.cjs)")
        .map(|e| e.expect("entry").path())
        .filter(|p| p.to_string_lossy().ends_with(".jsonl.gz"))
        .collect();
    paths.sort();
    assert!(!paths.is_empty(), "no traces");
    paths
}

#[test]
#[ignore = "regenerate the rational-rate reference fixture"]
fn generate_rational_oracle_input() {
    let output = std::env::var_os("SPLICE_LITERAL_EXPORT").expect("SPLICE_LITERAL_EXPORT path");
    let mut writer = std::io::BufWriter::new(std::fs::File::create(output).expect("oracle input"));
    for path in trace_paths() {
        let file = path.file_name().expect("file name").to_string_lossy();
        let rows = read_trace(&path);
        let mut before = &Value::Null;
        for record in &rows {
            let Some(op) = record["op"].as_str() else {
                before = &record["project"];
                continue;
            };
            if literal_rate(before["fps"].as_f64().expect("reference fps")).is_some() && !matches!(op, "undo" | "redo")
            {
                let input = rational_oracle_input(before, record, &file);
                serde_json::to_writer(&mut writer, &input).expect("oracle input JSON");
                writer.write_all(b"\n").expect("oracle input line");
            }
            if let Some(after) = record["outcome"].get("accepted") {
                before = after;
            }
        }
    }
    writer.flush().expect("finish oracle input");
}

fn read_rational_oracle() -> HashMap<String, Arc<Value>> {
    let path = traces_dir().parent().expect("trace directory parent").join("rational-oracle-output.jsonl.gz");
    let mut oracle = HashMap::new();
    for mut row in read_trace(&path) {
        let name = row["name"].as_str().expect("oracle name").to_owned();
        let outcome = row.get_mut("outcome").expect("oracle outcome").take();
        assert!(oracle.insert(name.clone(), Arc::new(outcome)).is_none(), "duplicate oracle {name}");
    }
    oracle
}

#[test]
fn reference_traces_replay_identically() {
    let paths = trace_paths();
    let rational_oracle = std::cell::OnceCell::new();
    // The self-test runs in release builds (CI runs this test there) or with SPLICE_INJECT=1;
    // debug builds replay without it (their edits also run the full validator, slowly).
    let inject = match std::env::var("SPLICE_INJECT").as_deref() {
        Ok("1") => true,
        Ok("0") => false,
        _ => !cfg!(debug_assertions),
    };
    let mut tally: BTreeMap<String, Tally> = BTreeMap::new();
    let mut reasons: BTreeMap<&'static str, BTreeMap<String, usize>> = BTreeMap::new();
    let mut fixtures = 0usize;
    let mut by_class: BTreeMap<&'static str, (usize, usize)> = BTreeMap::new();
    let mut by_rule: BTreeMap<&'static str, (usize, usize)> = BTreeMap::new();
    let mut uninjected = 0usize;
    let mut escaped: Vec<String> = Vec::new();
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
            editor.time = splice_model::migrate::exact_from_reference(
                state["time"].as_f64().unwrap_or(0.0),
                ref_fps,
                before.frame_rate,
            );
            editor.selected = state["selected"].as_str().map(ClipId::from);
            editor.linked_selection = state["linked"].as_bool().unwrap_or(true);
            editor.edit_block = state["block"].as_str().map(str::to_owned);
            let time_before = editor.time;
            let selected_before = editor.selected.clone();
            let t = tally.entry(op.to_owned()).or_default();
            t.records += 1;
            let result: Result<bool, ModelError> = match op {
                "undo" => editor.try_undo(),
                "redo" => editor.try_redo(),
                _ => editor.apply(|p, ctx, ids| run(op, args, p, ctx, ids)),
            };
            let ours = match &result {
                Err(e) => Outcome::Refused(e.message.clone(), Some(e.code.as_str()), e.context.clip.clone()),
                Ok(false) => Outcome::Unchanged,
                Ok(true) => Outcome::Accepted(Box::new(editor.project().as_ref().clone())),
            };
            let (theirs, report) = expected(outcome, None);
            match &theirs {
                Outcome::Refused(..) => t.refused += 1,
                Outcome::Unchanged => t.unchanged += 1,
                Outcome::Accepted(_) => t.accepted += 1,
            }
            let r = Record {
                op,
                label: label.clone(),
                seq,
                args,
                outcome,
                before: &before,
                before_value: &before_value,
                known: known_ids(&before_value),
                time: time_before,
                selected: selected_before,
                linking: editor.linked_selection,
                block: editor.edit_block.clone(),
                ref_fps,
                raw_time: state["time"].as_f64().unwrap_or(0.0),
                theirs,
                report,
                literal: std::cell::OnceCell::new(),
                theirs_shape: std::cell::OnceCell::new(),
                before_shape: std::cell::OnceCell::new(),
                kept: std::cell::OnceCell::new(),
                reference_rerun: std::cell::OnceCell::new(),
                oracle: if literal_rate(ref_fps).is_some() && !matches!(op, "undo" | "redo") {
                    let key = format!("{file}/{seq}/{step}");
                    Some(
                        rational_oracle
                            .get_or_init(read_rational_oracle)
                            .get(&key)
                            .unwrap_or_else(|| panic!("missing rational oracle {key}"))
                            .clone(),
                    )
                } else {
                    None
                },
                predictions: std::cell::OnceCell::new(),
            };
            let verdict = judge(&r, &ours, true).and_then(|reason| {
                if r.history()
                    && let (Outcome::Accepted(actual), Outcome::Accepted(expected)) = (&ours, &r.theirs)
                {
                    if actual != expected {
                        return Err("history restored a different project".into());
                    }
                    let expected_time = time_before.clamp_to(Time::ZERO, expected.timeline_end());
                    if editor.time != expected_time {
                        return Err(format!("playhead after {op}: {} / {expected_time}", editor.time));
                    }
                }
                Ok(reason)
            });
            if r.report.as_ref().is_some_and(|rep| !rep.off_grid.is_empty()) && verdict.is_ok() {
                fixtures += 1;
            }
            if verdict.is_err() && std::env::var("SPLICE_DEBUG_FAIL").is_ok() {
                let show = |p: &Project, id: &str| {
                    p.clip(id).map(|c| {
                        format!(
                            "start {} dur {} in {} speed {} rev {} past {:?} media {:?}",
                            c.start,
                            c.duration,
                            c.source_in,
                            c.speed(),
                            c.is_reverse(),
                            past_source(p, id).map(|t| t.as_secs_f64()),
                            c.media_id.as_deref().and_then(|m| p.media_by_id(m)).map(|m| m.duration)
                        )
                    })
                };
                println!("FAIL {where_} args {}", r.args);
                for id in r.touched() {
                    println!("  {id} before {:?}", show(r.before, &id));
                    if let Outcome::Accepted(t) = &r.theirs {
                        println!("  {id} theirs {:?}", show(t, &id));
                    }
                }
                if let Some((cf, _)) = trim_counterfactual(&r) {
                    for id in r.touched() {
                        println!("  {id} cf {:?}", show(&cf, &id));
                    }
                    println!("  cf rerun {}", describe(&r.rerun_on(&cf)));
                }
            }
            match &verdict {
                Err(problem) => failures.push(format!("{where_}: {problem}")),
                Ok(reason) => {
                    t.passed += 1;
                    if let Some(reason) = reason {
                        t.excused += 1;
                        *reasons.entry(reason).or_default().entry(label.clone()).or_default() += 1;
                        // Keep the undo history in step with the reference's.
                        match (&ours, &r.theirs) {
                            (Outcome::Unchanged | Outcome::Refused(..), Outcome::Accepted(_)) => {
                                editor.push_history(before.clone())
                            }
                            (Outcome::Accepted(_), Outcome::Unchanged | Outcome::Refused(..)) => editor.pop_history(),
                            _ => {}
                        }
                    }
                    // The gate's self-test: every corruption of a passing record must fail it.
                    if inject {
                        let list = injections(&r, &ours);
                        if list.is_empty() {
                            uninjected += 1;
                        }
                        for (class, bad_ours, bad_theirs) in list {
                            let verdict = match bad_theirs {
                                Some((t2, rep)) => judge_with(&r, &bad_ours, t2, rep),
                                None => judge(&r, &bad_ours, false),
                            };
                            let class_count = by_class.entry(class).or_default();
                            class_count.0 += 1;
                            let rule_count = reason.map(|x| by_rule.entry(x).or_default());
                            if let Some(c) = rule_count {
                                c.0 += 1;
                            }
                            match verdict {
                                Err(_) => {
                                    by_class.entry(class).or_default().1 += 1;
                                    if let Some(x) = reason {
                                        by_rule.entry(x).or_default().1 += 1;
                                    }
                                }
                                Ok(how) => escaped.push(format!("{where_}: {class} passed ({how:?})")),
                            }
                        }
                    }
                }
            }
            // Continue from the reference's state (its ids), keeping splice-model's undo steps.
            match r.theirs {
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
    println!("Excused, by listed divergence (and operation):");
    for (reason, by_op) in &reasons {
        let n: usize = by_op.values().sum();
        let ops: Vec<String> = by_op.iter().map(|(op, n)| format!("{op} {n}")).collect();
        println!("  {reason}: {n} ({})", ops.join(", "));
    }
    println!("  (states whose only migration report is a listed off-grid fixture: {fixtures})");
    if inject {
        println!("\nThe gate's self-test, by injection class (caught of tried):");
        for name in INJECTIONS {
            let (tried, caught) = by_class.get(name).copied().unwrap_or_default();
            println!("  {name}: {caught} of {tried}");
        }
        println!("By rule (injections into the records each rule excused, caught of tried):");
        for name in REASONS {
            let (tried, caught) = by_rule.get(name).copied().unwrap_or_default();
            println!("  {name}: {caught} of {tried}");
        }
        println!("Passing records no injection applied to: {uninjected}");
    }
    // SPLICE_CONFORMANCE_OUT=<file> writes every failure and escaped injection there.
    if let Ok(out) = std::env::var("SPLICE_CONFORMANCE_OUT") {
        std::fs::write(out, [failures.join("\n"), escaped.join("\n")].join("\n----\n")).expect("write");
    }
    let shown: Vec<&String> = failures.iter().take(60).collect();
    assert!(
        failures.is_empty(),
        "{} of {} records differ from the reference:\n{}",
        failures.len(),
        total.records,
        shown.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("\n")
    );
    if inject {
        let escaped_shown: Vec<&String> = escaped.iter().take(30).collect();
        assert!(
            escaped.is_empty(),
            "{} injected corruptions passed the gate:\n{}",
            escaped.len(),
            escaped_shown.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("\n")
        );
        assert_eq!(uninjected, 0, "passing records no injection applied to");
        for name in INJECTIONS {
            assert!(
                by_class.get(name).is_some_and(|(t, c)| *t > 0 && *c > 0),
                "injection class never tried or caught: {name}"
            );
        }
        for name in REASONS {
            assert!(by_rule.get(name).is_some_and(|(t, c)| *t > 0 && *c > 0), "rule never injected or caught: {name}");
        }
    }
}
