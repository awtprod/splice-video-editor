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
//! Each refusal's `Code` must be the one listed for the reference's message (`EXPECTED_CODES`).
//!
//! Undo and redo replay on a splice-model `Editor` session whose undo steps are made by
//! splice-model's own operations, so they check which operations make an undo step.
//!
//! # Listed divergences
//!
//! A record that differs passes only when one of these holds (`excused`): each is a predicate on
//! the operation, the fields that may differ and by how much, with everything else matching
//! exactly; where it relies on the reference's own rounding, the re-run with that rounding must
//! reproduce the reference's whole outcome. The test prints how many each excused, by operation.
//!
//! - **nullClip**: `edit-checks`' null clip, which crashes the reference before its check runs.
//! - **float noise**: the reference rewrote a time it did not change by float noise only (its raw
//!   numbers within 1e-9 s, its migrated state exactly the before-state); splice-model made no
//!   change.
//! - **rounding past the source**: a trim the source's limit stopped; the reference rounds the edge
//!   up to a frame past the source (or clamps a start trim's In at 0, or ripples the following
//!   clips a frame further than it trimmed); splice-model rounds inward.
//! - **minimum length**: a trim the one-frame minimum would turn against the drag; splice-model
//!   refuses with `edit.minimum-length`.
//! - **source allowance**: the reference lets an edit leave a clip up to 10 ms past its source,
//!   and refuses edits to a clip that already is; splice-model the reverse.
//! - **half-frame speed tie**: `setClipSpeed` whose exact new length is a whole number of frames
//!   and a half; splice-model rounds it up, the reference's float came out a frame lower.
//! - **literal rate**: a project storing a literal `23.976` / `29.97` / `59.94`. Migration
//!   rescales its timeline exactly, so timeline coordinates match exactly; source coordinates the
//!   reference derives from its float frame may differ by the rates' 1 ppm of the distances
//!   involved.
//! - **float tie at an exact boundary**: a cut exactly at a fade's end (the reference bakes the
//!   same fade into keyframes), a playhead exactly on a clip's edge (each puts a clip marker on a
//!   different clip).
//! - **ripple of an unmoved edge**: a ripple trim whose clamped shift moves no edge; the
//!   reference still ripples by it, snapping off-grid sound onto the grid; splice-model makes no
//!   change.
//! - **reversed partner**: an end trim of a reversed clip linked to a forward one; both refuse,
//!   the reference for the source, splice-model (whose inward rounding passes that check) for
//!   alignment.
//! - **sub-tick keyframe time**: a key time that is not a whole tick; a value resampled next to
//!   it differs by at most the slope times a tick.
//!
//! The gate tests itself: every passing record is corrupted (renamed, a wrong code, an unlisted
//! snap, a corruption next to its reason) and judged again, and every corruption must fail.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::{BufRead, BufReader};
use std::path::PathBuf;

use serde_json::Value;
use splice_model::edit::ops::{self, ClipPatch, Ctx, MarkerPatch, Move, PlaceMode, Placement, TrackPatch};
use splice_model::edit::session::Editor;
use splice_model::edit::{Edge, Ids, commit};
use splice_model::migrate::{ImportOptions, MigrationReport, export_reference, import_reference};
use splice_model::schema::{ClipKind, Project, SourceMarks, TrackRef, Transition};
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

// ---------------------------------------------------------------- comparing

const TICK_SECONDS: f64 = 1.0 / TICKS_PER_SECOND as f64;

/// Two numbers agree when within one tick, absolutely (plus the float representation's own
/// rounding, a few ulps of the larger), whatever they measure.
fn same_number(x: f64, y: f64) -> bool {
    (x - y).abs() <= TICK_SECONDS + 4.0 * f64::EPSILON * x.abs().max(y.abs())
}

/// One difference between two projects in the reference shape.
#[derive(Debug, Clone)]
struct Diff {
    /// `.clips[v3].in`, `.name`, `.markers[new#0].time`, ...
    path: String,
    ours: Option<Value>,
    theirs: Option<Value>,
}

impl Diff {
    fn numbers(&self) -> Option<(f64, f64)> {
        Some((self.ours.as_ref()?.as_f64()?, self.theirs.as_ref()?.as_f64()?))
    }
    /// The clip a path is in, and the rest of the path (`in`, `markers[k].time`).
    fn clip_field(&self) -> Option<(&str, &str)> {
        let rest = self.path.strip_prefix(".clips[")?;
        let close = rest.find(']')?;
        Some((&rest[..close], rest[close + 1..].strip_prefix('.')?))
    }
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

/// The differences between two projects, after the one normalisation (see the module docs).
fn project_diffs(ours: &Project, theirs: &Project, known: &HashSet<String>) -> Vec<Diff> {
    let mut diffs = Vec::new();
    differ(&canonical(export_reference(ours), known), &canonical(export_reference(theirs), known), "", &mut diffs);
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

// ---------------------------------------------------------------- outcomes and codes

/// What an operation did.
#[derive(Debug, Clone)]
enum Outcome {
    /// The message, and splice-model's code (the reference has none).
    Refused(String, Option<&'static str>),
    Unchanged,
    Accepted(Box<Project>),
}

fn describe(o: &Outcome) -> String {
    match o {
        Outcome::Refused(m, _) => format!("refused {m:?}"),
        Outcome::Unchanged => "made no change".into(),
        Outcome::Accepted(_) => "accepted".into(),
    }
}

fn expected(outcome: &Value, rate: Option<FrameRate>) -> (Outcome, Option<MigrationReport>) {
    if let Some(m) = outcome.get("refused").and_then(Value::as_str) {
        return (Outcome::Refused(m.to_owned(), None), None);
    }
    if outcome.get("unchanged").is_some() {
        return (Outcome::Unchanged, None);
    }
    let imported = import(&outcome["accepted"], rate);
    (Outcome::Accepted(Box::new(imported.project)), Some(imported.report))
}

/// The differences between two outcomes (`None`: different kinds or messages).
fn outcome_diffs(ours: &Outcome, theirs: &Outcome, known: &HashSet<String>) -> Option<Vec<Diff>> {
    match (ours, theirs) {
        (Outcome::Refused(a, _), Outcome::Refused(b, _)) if a == b => Some(Vec::new()),
        (Outcome::Unchanged, Outcome::Unchanged) => Some(Vec::new()),
        (Outcome::Accepted(a), Outcome::Accepted(b)) => Some(project_diffs(a, b, known)),
        _ => None,
    }
}

fn same_outcome(ours: &Outcome, theirs: &Outcome, known: &HashSet<String>) -> bool {
    outcome_diffs(ours, theirs, known).is_some_and(|d| d.is_empty())
}

/// The `Code` each reference refusal message must come with, by message prefix. The reference
/// words a dozen clip causes as one message ("This project file has an invalid clip."); that
/// message may carry any of splice-model's distinct `clip.*` codes, with the field path that names
/// the cause.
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

/// Whether `code` is the one expected for the reference's refusal `message`.
fn code_expected(message: &str, code: &str) -> Result<(), String> {
    if message == "This project file has an invalid clip." {
        return if code.starts_with("clip.") && code != "clip.invalid" {
            Ok(())
        } else {
            Err(format!("{message:?} came with {code}, not one of the clip.* causes"))
        };
    }
    match EXPECTED_CODES.iter().find(|(prefix, _)| message.starts_with(prefix)) {
        Some((_, wanted)) if *wanted == code => Ok(()),
        Some((_, wanted)) => Err(format!("{message:?} came with {code}, expected {wanted}")),
        None => Err(format!("no expected code is listed for {message:?} (splice-model gave {code})")),
    }
}

// ---------------------------------------------------------------- the gate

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

/// Ops whose reference implementation can rewrite a time it did not change by float noise.
const NOISE_OPS: &[&str] = &["trimEdge", "slipClip", "moveClips", "moveClip", "rollEdit", "slideClip", "nudge"];

/// The listed divergences (see the module docs).
const REASONS: &[&str] = &[
    "nullClip",
    "float noise",
    "rounding past the source",
    "minimum length",
    "source allowance",
    "half-frame speed tie",
    "literal rate",
    "float tie at an exact boundary",
    "ripple of an unmoved edge",
    "reversed partner",
    "sub-tick keyframe time",
];

/// One recorded operation and what the replay knows about it. Re-runs are computed once.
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
    theirs: Outcome,
    report: Option<MigrationReport>,
    reference_rerun: std::cell::OnceCell<Outcome>,
}

fn outcome_of(result: Result<Option<ValidProject>, ModelError>) -> Outcome {
    match result {
        Err(e) => Outcome::Refused(e.message, Some(e.code.as_str())),
        Ok(None) => Outcome::Unchanged,
        Ok(Some(p)) => Outcome::Accepted(Box::new(p.into_project())),
    }
}

impl Record<'_> {
    fn ctx(&self, time: Time) -> Ctx<'_> {
        Ctx { time, selected: self.selected.as_deref(), linking: self.linking, block: self.block.as_deref() }
    }
    /// The operation again, with the reference's own rounding.
    fn reference_rerun(&self) -> &Outcome {
        self.reference_rerun.get_or_init(|| {
            let mut ids = Ids::counter("rerun-");
            outcome_of(ops::with_reference_rounding(|| {
                run(self.op, self.args, self.before, self.ctx(self.time), &mut ids)
            }))
        })
    }
    /// The clip the operation names and, with linking on, its link group: the clips it touches.
    fn touched(&self) -> HashSet<String> {
        let mut out = HashSet::new();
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
}

/// How far past its source a clip reads (positive: past the end or before the start), exactly.
fn past_source(p: &Project, id: &str) -> Option<Time> {
    let c = p.clip(id)?;
    let media = c.media_id.as_deref().and_then(|m| p.media_by_id(m))?;
    let used = c.duration.mul_f64(c.speed()).ok()?;
    Some((c.source_in + used - media.duration).max(Time::ZERO - c.source_in))
}

/// Whether the reference's raw after-state differs from its raw before-state only by float noise
/// (numbers within 1e-9 s, nothing else), and does differ.
fn raw_noise_only(before: &Value, after: &Value) -> bool {
    let mut diffs = Vec::new();
    differ(before, after, "", &mut diffs);
    // `differ` already ignores differences within a tick; look again with a zero tolerance.
    let mut exact = Vec::new();
    raw_numbers_differ(before, after, &mut exact);
    diffs.iter().all(|d| d.numbers().is_some_and(|(x, y)| (x - y).abs() <= 1e-9))
        && !exact.is_empty()
        && exact.iter().all(|&(x, y)| (x - y).abs() <= 1e-9)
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

/// The value at a canonical path (`.clips[v3].in`) of a project in the reference shape.
fn value_at<'v>(v: &'v Value, path: &str) -> Option<&'v Value> {
    let mut at = v;
    for part in path.trim_start_matches('.').split('.') {
        match part.split_once('[') {
            Some((key, rest)) => {
                let id = rest.trim_end_matches(']');
                at = at.get(key)?.as_array()?.iter().find(|item| item["id"].as_str() == Some(id))?;
            }
            None => at = at.get(part)?,
        }
    }
    Some(at)
}

/// The verdict on one record: `Ok(None)` when splice-model's outcome is the reference's,
/// `Ok(Some(reason))` when it differs only as a listed divergence allows, `Err` otherwise.
fn judge(r: &Record, ours: &Outcome) -> Result<Option<&'static str>, String> {
    // Strict checks no listed divergence can excuse.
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
    if let (Outcome::Refused(message, Some(code)), Outcome::Refused(theirs, None)) = (ours, &r.theirs)
        && message == theirs
    {
        code_expected(theirs, code)?;
    }
    if let Outcome::Accepted(p) = ours {
        frame_floats_exact(p)?;
    }
    let diffs = outcome_diffs(ours, &r.theirs, &r.known);
    if diffs.as_ref().is_some_and(Vec::is_empty) {
        return Ok(None);
    }
    for reason in REASONS {
        if excused(r, ours, diffs.as_deref(), reason) {
            return Ok(Some(reason));
        }
    }
    Err(match diffs {
        Some(mut d) => {
            d.truncate(std::env::var("SPLICE_DIFFS").ok().and_then(|n| n.parse().ok()).unwrap_or(6));
            format!("projects differ:\n      {}", d.iter().map(Diff::to_string).collect::<Vec<_>>().join("\n      "))
        }
        None => format!("reference {}, splice-model {}", describe(&r.theirs), describe(ours)),
    })
}

/// Whether one listed divergence explains the difference exactly.
fn excused(r: &Record, ours: &Outcome, diffs: Option<&[Diff]>, reason: &str) -> bool {
    let rate = r.before.frame_rate;
    match reason {
        // The reference crashes on `edit-checks`' null clip before its check runs.
        "nullClip" => {
            r.label == "edit:nullClip"
                && matches!((ours, &r.theirs), (Outcome::Refused(a, Some(code)), Outcome::Refused(b, _))
                    if a == "This project file has an invalid clip." && b == "Cannot read properties of null (reading 'keyframes')"
                        && code_expected(a, code).is_ok())
        }
        // The reference rewrote a time it did not change by float noise, and nothing else.
        "float noise" => {
            let (Outcome::Unchanged, Outcome::Accepted(after)) = (ours, &r.theirs) else { return false };
            NOISE_OPS.contains(&r.op)
                && project_diffs(r.before, after, &r.known).is_empty()
                && raw_noise_only(r.before_value, &r.outcome["accepted"])
        }
        // A trim the source's limit stopped: the reference rounds the edge to the nearest frame,
        // up to half a frame past the source; splice-model rounds inward.
        "rounding past the source" => {
            if r.op != "trimEdge" || !same_outcome(r.reference_rerun(), &r.theirs, &r.known) {
                return false;
            }
            let touched = r.touched();
            let ripple = r.args["ripple"].as_bool() == Some(true);
            let frame = rate.frame().as_secs_f64();
            // The source limit is what stopped the trim: a touched clip is within a frame of it.
            let at_limit = |p: &Project| {
                touched.iter().any(|id| {
                    let speed = p.clip(id).map_or(1.0, |c| c.speed().abs());
                    past_source(p, id)
                        .is_some_and(|t| t > Time::ZERO - rate.frame().mul_f64(speed).unwrap_or(Time::MAX))
                })
            };
            // Only the trimmed edge differs, by one frame (and with a ripple trim, every later
            // start by the same frame), and the timeline end.
            // A source In moves with the edge by a frame of the clip's own speed (and the
            // literal rate's 1 ppm).
            let max_speed =
                touched.iter().filter_map(|id| r.before.clip(id)).map(|c| c.speed().abs()).fold(1.0, f64::max);
            let only_the_edge = |d: &[Diff]| {
                !d.is_empty()
                    && d.iter().all(|d| {
                        let bound = if d.path.ends_with(".in") { frame * max_speed * (1.0 + 2e-6) } else { frame };
                        d.numbers().is_some_and(|(x, y)| (x - y).abs() <= bound + TICK_SECONDS)
                            && (d.path == ".duration"
                                || d.clip_field().is_some_and(|(c, f)| {
                                    (touched.contains(c)
                                        && (matches!(f, "start" | "duration" | "in")
                                            || (f.starts_with("keyframes.") && f.ends_with(".time"))))
                                        || (ripple && f == "start" && !touched.contains(c))
                                }))
                    })
            };
            // A ripple trim moves every later clip by the trimmed clip's change of length: each
            // untouched clip moves by that change in both outcomes, or in neither.
            let target = r.args["id"].as_str().unwrap_or("");
            let ripple_ok = |mine: &Project, theirs: &Project| {
                let change = |p: &Project| match (p.clip(target), r.before.clip(target)) {
                    (Some(a), Some(b)) => Some(a.duration - b.duration),
                    _ => None,
                };
                let (Some(d_mine), Some(d_theirs)) = (change(mine), change(theirs)) else { return false };
                // Both round the trimmed length and the following clips' shift separately (a sound
                // clip's snapped length may change by a fraction of a frame more or less than the
                // shift), and the reference's shift may be a frame more than ours. Every moved
                // clip moves by one shift on each side, within a frame of the length change.
                let near = |x: Time, y: Time| (x - y).abs() <= Time::TICK;
                let f = rate.frame() + Time::TICK;
                let mut shifts: Vec<(Time, Time)> = Vec::new();
                let ok = r.before.clips.iter().filter(|c| !touched.contains(c.id.as_str())).all(|c| {
                    match (mine.clip(&c.id), theirs.clip(&c.id)) {
                        (Some(a), Some(b)) => {
                            let (da, db) = (a.start - c.start, b.start - c.start);
                            if near(da, Time::ZERO) && near(db, Time::ZERO) {
                                return true;
                            }
                            shifts.push((da, db));
                            ripple && (da - d_mine).abs() <= f && (db - d_theirs).abs() <= f && (db - da).abs() <= f
                        }
                        _ => false,
                    }
                });
                // Each side snaps an off-grid (synced sound) clip onto the grid itself, so shifts may
                // differ clip to clip; the difference between the two sides is one amount.
                ok && shifts.windows(2).all(|w| near(w[0].1 - w[0].0, w[1].1 - w[1].0))
            };
            // The reference reads past the source, or clamps a start trim's In at 0 (reading
            // before the source by shifting the picture against it).
            let edge_start = matches!(r.args["edge"].as_str(), Some("start" | "in"));
            let theirs_past = |theirs: &Project, mine: &Project| {
                touched.iter().any(|id| {
                    past_source(theirs, id).is_some_and(|t| t > Time::ZERO)
                        || (edge_start
                            && matches!((theirs.clip(id), mine.clip(id)), (Some(t), Some(m))
                                if t.source_in == Time::ZERO && m.source_in > Time::ZERO
                                    && m.source_in < rate.frame().mul_f64(m.speed().abs() * (1.0 + 2e-6)).unwrap_or(Time::MAX) + Time::TICK))
                })
            };
            match (ours, &r.theirs) {
                (Outcome::Accepted(mine), Outcome::Accepted(theirs)) => {
                    // Theirs reads past the source (or ripples a frame further than it trimmed);
                    // ours no further past than before.
                    let gap = ripple
                        && diffs.is_some_and(|d| {
                            d.iter().all(|d| {
                                d.path == ".duration"
                                    || d.clip_field().is_some_and(|(c, f)| !touched.contains(c) && f == "start")
                            })
                        });
                    (theirs_past(theirs, mine) || gap)
                        && touched
                            .iter()
                            .all(|id| past_source(mine, id) <= past_source(r.before, id).map(|t| t.max(Time::ZERO)))
                        && at_limit(mine)
                        && ripple_ok(mine, theirs)
                        && diffs.is_some_and(only_the_edge)
                }
                // The edge was already at the source's last whole frame: ours stays, theirs rounds
                // out (and may then collide, or meet the stopped engine's refusal).
                (Outcome::Unchanged, Outcome::Accepted(theirs)) => {
                    at_limit(r.before)
                        && touched.iter().any(|id| past_source(theirs, id).is_some_and(|t| t > Time::ZERO))
                        && ripple_ok(r.before, theirs)
                        && only_the_edge(&project_diffs(r.before, theirs, &r.known))
                }
                (Outcome::Unchanged, Outcome::Refused(..)) => at_limit(r.before),
                // The reference refuses for a partner its rounding takes past the source; ours
                // rounds inward, keeping every clip inside its source.
                (Outcome::Accepted(mine), Outcome::Refused(m, _)) => {
                    m == "Linked clip cannot be trimmed beyond its source."
                        && at_limit(mine)
                        && touched
                            .iter()
                            .all(|id| past_source(mine, id) <= past_source(r.before, id).map(|t| t.max(Time::ZERO)))
                        && {
                            // Ours ripples every following clip by one shift, within a frame of
                            // the trimmed length's change.
                            let d_mine =
                                mine.clip(target).zip(r.before.clip(target)).map(|(a, b)| a.duration - b.duration);
                            let moved: Vec<Time> = r
                                .before
                                .clips
                                .iter()
                                .filter(|c| !touched.contains(c.id.as_str()))
                                .filter_map(|c| Some(mine.clip(&c.id)?.start - c.start))
                                .filter(|d| d.abs() > Time::TICK)
                                .collect();
                            d_mine.is_some_and(|d| moved.iter().all(|m| (*m - d).abs() <= rate.frame() + Time::TICK))
                                && moved.windows(2).all(|w| (w[0] - w[1]).abs() <= Time::TICK)
                                && (ripple || moved.is_empty())
                        }
                        && project_diffs(r.before, mine, &r.known).iter().all(|d| {
                            d.path == ".duration"
                                || d.clip_field().is_some_and(|(c, f)| {
                                    (touched.contains(c)
                                        && (matches!(f, "start" | "duration" | "in")
                                            || (f.starts_with("keyframes.") && f.ends_with(".time"))))
                                        || (ripple && f == "start" && !touched.contains(c))
                                })
                        })
                }
                _ => false,
            }
        }
        // The reference lets a clip an edit changes read up to 10 ms past its source (and checks
        // only a trim's partners, a speed change's own clip); splice-model lets none read past
        // it (or further past than before). Its refusal names the source; the reference, with
        // its own rounding re-run here, either accepts a state that reads past the source by at
        // most the allowance and a frame of rounding, or refuses for what that rounding then hits.
        "source allowance" => {
            const OPS: &[&str] =
                &["trimEdge", "setClipSpeed", "addDefaultTransition", "setTransitionTiming", "moveClip", "updateClip"];
            if !OPS.contains(&r.op) || !same_outcome(r.reference_rerun(), &r.theirs, &r.known) {
                return false;
            }
            let allowance = Time::from_ticks(TICKS_PER_SECOND / 100) + rate.frame();
            // A clip that already read past its source (by at most the allowance): splice-model
            // lets an edit leave it no further past; the reference refuses the edit.
            if let Outcome::Refused(m, _) = &r.theirs
                && m == "Clip extends beyond available source footage."
            {
                let already = |id: &str| past_source(r.before, id).is_some_and(|t| t > Time::ZERO && t <= allowance);
                // The clips the operation names, or (Ctrl+D names none) those it changed.
                let mut touched = r.touched();
                // (the clips whose transition it set)
                if let Outcome::Accepted(mine) = ours {
                    touched.extend(project_diffs(r.before, mine, &r.known).iter().filter_map(|d| {
                        d.clip_field().filter(|(_, f)| f.starts_with("transition")).map(|(c, _)| c.to_owned())
                    }));
                }
                return touched.iter().any(|id| already(id))
                    && match ours {
                        // Only what the edit may change: a touched clip's timing and transition.
                        Outcome::Accepted(mine) => {
                            touched
                                .iter()
                                .all(|id| past_source(mine, id) <= past_source(r.before, id).map(|t| t.max(Time::ZERO)))
                                && project_diffs(r.before, mine, &r.known).iter().all(|d| {
                                    d.path == ".duration"
                                        || d.clip_field().is_some_and(|(c, f)| {
                                            touched.contains(c)
                                                && (matches!(f, "start" | "duration" | "in" | "speed")
                                                    || f.starts_with("transition"))
                                        })
                                })
                        }
                        // ... and then meets the stopped engine.
                        Outcome::Refused(m, Some("edit.refused")) => r.block.as_deref() == Some(m.as_str()),
                        _ => false,
                    };
            }
            // A speed change: the reference keeps the rounded length, reading up to 10 ms past the
            // source; splice-model takes a frame less and stays inside. Only the clip's (and its
            // partners') lengths differ, by that frame.
            if let (Outcome::Accepted(mine), Outcome::Accepted(theirs)) = (ours, &r.theirs) {
                let touched = r.touched();
                return r.op == "setClipSpeed"
                    && touched
                        .iter()
                        .any(|id| past_source(theirs, id).is_some_and(|t| t > Time::ZERO && t <= allowance))
                    && touched
                        .iter()
                        .all(|id| past_source(mine, id) <= past_source(r.before, id).map(|t| t.max(Time::ZERO)))
                    && diffs.is_some_and(|d| {
                        !d.is_empty()
                            && d.iter().all(|d| {
                                (d.path == ".duration"
                                    || d.clip_field().is_some_and(|(c, f)| touched.contains(c) && f == "duration"))
                                    && d.numbers().is_some_and(|(x, y)| {
                                        (y - x - rate.frame().as_secs_f64()).abs() <= TICK_SECONDS
                                    })
                            })
                    });
            }
            // Our refusal names the source (or the minimum length) in its own words.
            let Outcome::Refused(message, Some(code)) = ours else { return false };
            let words = match *code {
                "edit.beyond-source" => {
                    message == "Linked clip cannot be trimmed beyond its source."
                        || message == "Clip extends beyond available source footage."
                }
                "edit.minimum-length" => message == ops::MINIMUM_LENGTH,
                _ => false,
            };
            if !words {
                return false;
            }
            match &r.theirs {
                Outcome::Accepted(theirs) => theirs.clips.iter().any(|c| {
                    past_source(theirs, &c.id).is_some_and(|t| t > Time::ZERO && t <= allowance)
                        && past_source(r.before, &c.id).is_some_and(|t| t <= Time::ZERO)
                }),
                Outcome::Refused(..) => r.op == "trimEdge" || *code == "edit.beyond-source",
                Outcome::Unchanged => false,
            }
        }
        // A trim the one-frame minimum would turn against the drag (a clip shorter than a frame,
        // or a linked partner left shorter than one): the reference lengthens the clip or calls it
        // "beyond its source"; splice-model refuses with the minimum-length code.
        "minimum length" => {
            let Outcome::Refused(_, Some("edit.minimum-length")) = ours else { return false };
            r.op == "trimEdge"
                && same_outcome(r.reference_rerun(), &r.theirs, &r.known)
                && match &r.theirs {
                    Outcome::Refused(m, _) => m == "Linked clip cannot be trimmed beyond its source.",
                    Outcome::Accepted(theirs) => r.touched().iter().any(|id| {
                        matches!((r.before.clip(id), theirs.clip(id)), (Some(b), Some(a)) if b.duration < rate.frame() && a.duration >= rate.frame())
                    }),
                    Outcome::Unchanged => false,
                }
        }
        // `setClipSpeed` whose exact new length is a whole number of frames and a half: the
        // reference's float noise picks a side, splice-model rounds the exact half up.
        "half-frame speed tie" => {
            let (Outcome::Accepted(mine), Outcome::Accepted(theirs)) = (ours, &r.theirs) else { return false };
            let Some(clip) = r.args["id"].as_str().and_then(|id| r.before.clip(id)) else { return false };
            let Some(speed) = r.args["speed"].as_f64() else { return false };
            let frames = clip.duration.ticks() as f64 / rate.frame_ticks_f64() * clip.speed() / speed;
            if r.op != "setClipSpeed" || (frames - frames.floor() - 0.5).abs() > 1e-9 {
                return false;
            }
            // splice-model rounds the exact half up, the reference's float came out a frame lower:
            // the clip at the upper frame and every linked partner one frame longer, nothing else.
            let (up, down) = (rate.frames(frames.ceil() as i64), rate.frames(frames.floor() as i64));
            let group: HashSet<String> = r.touched();
            matches!((mine.clip(&clip.id), theirs.clip(&clip.id)), (Some(a), Some(b)) if a.duration == up && b.duration == down)
                && group.iter().all(|id| match (mine.clip(id), theirs.clip(id)) {
                    (Some(a), Some(b)) => a.duration == b.duration || a.duration - b.duration == rate.frame(),
                    _ => false,
                })
                && diffs.is_some_and(|d| {
                    !d.is_empty()
                        && d.iter().all(|d| {
                            d.path == ".duration"
                                || d.clip_field().is_some_and(|(c, f)| group.contains(c) && f == "duration")
                        })
                })
        }
        // A project that stores a literal `23.976` / `29.97` / `59.94`. Migration rescales its
        // timeline exactly (frames are kept), so timeline coordinates must match exactly; the
        // reference measures source distances with its float rate, 1 ppm off the rational, so
        // source coordinates may differ by that ratio of the distances involved. And the
        // operation re-run at exactly the literal rate gives the reference's whole outcome.
        "literal rate" => {
            if literal_rate(r.ref_fps).is_none() {
                return false;
            }
            let before = export_reference(r.before);
            // One side made no change and the other moved only source coordinates by the rate's
            // 1 ppm (a slip whose room is 1 ppm of a frame at one rate and none at the other).
            let (mine, diffs): (&Project, Vec<Diff>) = match (ours, &r.theirs, diffs) {
                (Outcome::Accepted(mine), Outcome::Accepted(_), Some(d)) => (mine, d.to_vec()),
                (Outcome::Accepted(mine), Outcome::Unchanged, None) if r.op == "slipClip" => {
                    (mine, project_diffs(mine, r.before, &r.known))
                }
                _ => return false,
            };
            let mine_value = canonical(export_reference(mine), &r.known);
            // A fade baked at a cut exactly on its end (see the float tie) may come with it.
            let baked = match &r.theirs {
                Outcome::Accepted(theirs) => fade_baked_clips(mine, theirs, &diffs),
                _ => HashSet::new(),
            };
            let diffs: Vec<Diff> = diffs
                .into_iter()
                .filter(|d| {
                    !d.clip_field().is_some_and(|(c, f)| baked.contains(c) && (f == "fadeIn" || f == "keyframes"))
                })
                .collect();
            !diffs.is_empty()
                && diffs.iter().all(|d| {
                    let Some((clip, field)) = d.clip_field() else { return false };
                    let source = field == "in"
                        || (field.starts_with("markers[")
                            && (field.ends_with(".time") || field.ends_with(".duration")));
                    let Some((x, y)) = d.numbers() else { return false };
                    let was = value_at(&before, &d.path).and_then(Value::as_f64).unwrap_or(0.0);
                    let extent = value_at(&mine_value, &format!(".clips[{clip}].duration"))
                        .and_then(Value::as_f64)
                        .unwrap_or(0.0)
                        * value_at(&mine_value, &format!(".clips[{clip}].speed"))
                            .and_then(Value::as_f64)
                            .unwrap_or(1.0)
                            .abs();
                    source && (x - y).abs() <= 1.1e-6 * (y.abs() + was.abs() + extent) + TICK_SECONDS
                })
        }
        // A value exactly on a boundary, which the reference's float puts a hair to one side.
        "float tie at an exact boundary" => {
            let Some(diffs) = diffs else { return false };
            let (Outcome::Accepted(mine), Outcome::Accepted(theirs)) = (ours, &r.theirs) else { return false };
            // A cut exactly at a fade's end: the reference's offset came out a hair short, so it
            // baked the fade into volume keyframes; splice-model keeps the fade. The same ramp.
            let fade_baked = || {
                let baked = fade_baked_clips(mine, theirs, diffs);
                !baked.is_empty()
                    && diffs.iter().all(|d| {
                        d.clip_field().is_some_and(|(c, f)| baked.contains(c) && (f == "fadeIn" || f == "keyframes"))
                    })
            };
            // A clip marker at a playhead exactly on a clip's edge: whether that clip is under the
            // playhead is the reference's float's call, so each puts the marker on a different clip.
            let marker_at_cut = || {
                let clips: Vec<&str> = diffs.iter().filter_map(|d| d.clip_field().map(|(c, _)| c)).collect();
                r.op == "addClipMarker"
                    && clips.len() == 2
                    && diffs.iter().all(|d| d.path.ends_with(".markers.length"))
                    && match (r.before.clip(clips[0]), r.before.clip(clips[1])) {
                        (Some(a), Some(b)) => [a.start, a.end(), b.start, b.end()].contains(&r.time),
                        _ => false,
                    }
                    && {
                        let added = |p: &Project| {
                            clips.iter().find_map(|id| {
                                let now = p.clip(id)?.markers.as_ref().map_or(0, Vec::len);
                                let was = r.before.clip(id)?.markers.as_ref().map_or(0, Vec::len);
                                (now > was).then(|| p.clip(id)?.markers.as_ref()?.last().cloned()).flatten()
                            })
                        };
                        matches!((added(mine), added(theirs)), (Some(a), Some(b)) if a.name == b.name && a.color == b.color)
                    }
            };
            fade_baked() || marker_at_cut()
        }
        // A ripple trim whose shift moves no edge (the source stopped it less than half a frame
        // out, so the trimmed clip's snapped length stays): the reference still ripples the
        // following clips by that shift and snaps each, which moves only off-grid ones (synced
        // sound) onto the frame grid, out of sync with their pictures; splice-model makes no change.
        "ripple of an unmoved edge" => {
            let (Outcome::Unchanged, Outcome::Accepted(theirs)) = (ours, &r.theirs) else { return false };
            let touched = r.touched();
            r.op == "trimEdge"
                && r.args["ripple"].as_bool() == Some(true)
                && same_outcome(r.reference_rerun(), &r.theirs, &r.known)
                && {
                    let d = project_diffs(r.before, theirs, &r.known);
                    !d.is_empty()
                        && d.iter().all(|d| {
                            d.path == ".duration"
                                || d.clip_field().is_some_and(|(c, f)| {
                                    f == "start"
                                        && !touched.contains(c)
                                        && match (r.before.clip(c), theirs.clip(c)) {
                                            (Some(b), Some(t)) => {
                                                !rate.is_on_grid(b.start)
                                                    && rate.is_on_grid(t.start)
                                                    && (t.start - b.start).abs() < rate.frame()
                                            }
                                            _ => false,
                                        }
                                })
                        })
                }
        }
        // A link group pairing a reversed clip with a forward one: an end trim changes the
        // reversed clip's In and not the forward one's, which both editors' alignment rule refuses.
        // The reference meets its source check first (the requested shift takes the reversed In
        // before the source's start); splice-model's inward rounding of that shift passes the
        // source check, and the alignment check refuses.
        "reversed partner" => {
            let touched = r.touched();
            let reversed: Vec<bool> =
                touched.iter().filter_map(|id| r.before.clip(id)).map(|c| c.is_reverse()).collect();
            r.op == "trimEdge"
                && reversed.iter().any(|x| *x)
                && reversed.iter().any(|x| !*x)
                && same_outcome(r.reference_rerun(), &r.theirs, &r.known)
                && matches!((ours, &r.theirs), (Outcome::Refused(_, Some("edit.link-aligned")), Outcome::Refused(m, _))
                    if m == "Linked clip cannot be trimmed beyond its source.")
        }
        // A keyframe time the reference stores that is not a whole number of ticks (9/26 s):
        // migration keeps the nearest tick (within 1.8 ns), so a value the edit resamples between
        // that key and its neighbour differs by at most the segment's slope times a tick.
        "sub-tick keyframe time" => {
            let Some(diffs) = diffs else { return false };
            let before = &r.before_value;
            !diffs.is_empty()
                && diffs.iter().all(|d| {
                    let Some((clip, field)) = d.clip_field() else { return false };
                    let Some(rest) = field.strip_prefix("keyframes.") else { return false };
                    let Some((prop, _)) = rest.split_once('[') else { return false };
                    let Some(keys) = before["clips"]
                        .as_array()
                        .and_then(|cs| cs.iter().find(|c| c["id"].as_str() == Some(clip)))
                        .and_then(|c| c["keyframes"][prop].as_array())
                    else {
                        return false;
                    };
                    let points: Vec<(f64, f64)> =
                        keys.iter().filter_map(|k| Some((k["time"].as_f64()?, k["value"].as_f64()?))).collect();
                    let sub_tick = points.iter().any(|(t, _)| {
                        let ticks = t * TICKS_PER_SECOND as f64;
                        (ticks - ticks.round()).abs() > 1e-3
                    });
                    let slope = points
                        .windows(2)
                        .filter(|w| w[1].0 > w[0].0)
                        .map(|w| ((w[1].1 - w[0].1) / (w[1].0 - w[0].0)).abs())
                        .fold(0.0, f64::max);
                    field.ends_with(".value")
                        && sub_tick
                        && d.numbers().is_some_and(|(x, y)| (x - y).abs() <= slope * TICK_SECONDS + 1e-12 * y.abs())
                })
        }
        _ => false,
    }
}

/// The clips whose only differences are a fade-in splice-model keeps and the reference baked into
/// the same volume ramp (keys 0 at 0 and the clip's volume at the fade's length): the reference's
/// offset at a cut exactly on the fade's end came out a hair short of it.
fn fade_baked_clips(mine: &Project, theirs: &Project, diffs: &[Diff]) -> HashSet<String> {
    let clips: HashSet<&str> = diffs
        .iter()
        .filter_map(|d| d.clip_field().filter(|(_, f)| *f == "fadeIn" || *f == "keyframes").map(|(c, _)| c))
        .collect();
    clips
        .into_iter()
        .filter(|id| {
            let (Some(a), Some(b)) = (mine.clip(id), theirs.clip(id)) else { return false };
            let Some(fade) = a.fade_in.filter(|f| *f > Time::ZERO) else { return false };
            let keys = b.keyframes.as_ref().and_then(|k| (k.len() == 1).then(|| k.get("volume")).flatten());
            a.keyframes.is_none()
                && b.fade_in.is_none_or(|f| f == Time::ZERO)
                && keys.is_some_and(|k| {
                    k.len() == 2
                        && k[0].time == Time::ZERO
                        && k[0].value == 0.0
                        && (k[1].time - fade).abs() <= Time::TICK
                        && (k[1].value - a.volume.unwrap_or(100.0)).abs() < 1e-9
                })
        })
        .map(str::to_owned)
        .collect()
}

// ---------------------------------------------------------------- injections

/// The corruptions the self-test makes; each must make the gate fail the record.
const INJECTIONS: &[&str] = &[
    "rename the project on Add Marker",
    "rename the project",
    "wrong refusal code",
    "unlisted migration snap",
    "next to rounding past the source",
    "next to the literal rate",
    "next to float noise",
    "next to a half-frame speed tie",
    "next to nullClip",
    "next to the source allowance or minimum length",
    "next to a float tie",
    "next to a ripple of an unmoved edge",
    "next to a reversed partner",
    "next to a sub-tick keyframe time",
];

/// The corrupted variants of a passing record: (injection, our outcome, the reference's
/// outcome and report).
fn injections(
    r: &Record,
    ours: &Outcome,
    reason: Option<&str>,
    every: bool,
) -> Vec<(&'static str, Outcome, Outcome, Option<MigrationReport>)> {
    let mut out = Vec::new();
    let theirs = || (r.theirs.clone(), r.report.clone());
    let renamed = |p: &Project| {
        let mut p = p.clone();
        p.name.push_str(" (injected)");
        Outcome::Accepted(Box::new(p))
    };
    if let Outcome::Accepted(p) = ours {
        let (t, rep) = theirs();
        out.push((if r.op == "addMarker" { INJECTIONS[0] } else { INJECTIONS[1] }, renamed(p), t, rep));
    }
    if let Outcome::Refused(m, Some(code)) = ours {
        let wrong = if *code == "edit.refused" { "edit.argument" } else { "edit.refused" };
        let (t, rep) = theirs();
        out.push((INJECTIONS[2], Outcome::Refused(m.clone(), Some(wrong)), t, rep));
    }
    if (every || reason.is_some()) && r.theirs_accepted() {
        let mut raw = r.outcome["accepted"].clone();
        if let Some(clip) = raw["clips"].as_array_mut().and_then(|c| c.iter_mut().find(|c| c["type"] == "video")) {
            let start = clip["start"].as_f64().unwrap_or(0.0) + 0.3 / r.ref_fps;
            clip["start"] = Value::from(start);
            let (t, rep) = expected(&serde_json::json!({"accepted": raw}), None);
            out.push((INJECTIONS[3], ours.clone(), t, rep));
        }
    }
    let shift_first = |p: &Project, field: &str| {
        let mut p = p.clone();
        if !p.clips.is_empty() {
            let f = p.frame_rate.frame();
            let mut c = p.clips.make_mut(0);
            match field {
                "in" => c.source_in += f,
                _ => c.start += f,
            }
        }
        Outcome::Accepted(Box::new(p))
    };
    match (reason, ours) {
        (Some("rounding past the source"), Outcome::Accepted(p)) => {
            let (t, rep) = theirs();
            let touched = r.touched();
            let mut q = (**p).clone();
            let untouched = q.clips.iter().position(|c| !touched.contains(c.id.as_str()));
            match untouched {
                Some(i) => {
                    let f = q.frame_rate.frame();
                    q.clips.make_mut(i).start += f;
                }
                None => q.name.push('!'),
            }
            out.push((INJECTIONS[4], Outcome::Accepted(Box::new(q)), t, rep));
        }
        (Some("literal rate"), Outcome::Accepted(p)) => {
            let (t, rep) = theirs();
            out.push((INJECTIONS[5], shift_first(p, "start"), t.clone(), rep.clone()));
            out.push((INJECTIONS[5], shift_first(p, "in"), t, rep));
        }
        (Some("float noise"), _) => {
            let mut raw = r.outcome["accepted"].clone();
            if let Some(clip) = raw["clips"].as_array_mut().and_then(|c| c.first_mut()) {
                let start = clip["start"].as_f64().unwrap_or(0.0) + 1e-6;
                clip["start"] = Value::from(start);
            }
            let (t, rep) = expected(&serde_json::json!({"accepted": raw}), None);
            out.push((INJECTIONS[6], ours.clone(), t, rep));
        }
        (Some("half-frame speed tie"), Outcome::Accepted(p)) => {
            let (t, rep) = theirs();
            let mut q = (**p).clone();
            if let Some(i) = r.args["id"].as_str().and_then(|id| q.clips.position(id)) {
                let f = q.frame_rate.frame();
                q.clips.make_mut(i).duration += f;
            }
            out.push((INJECTIONS[7], Outcome::Accepted(Box::new(q)), t, rep));
        }
        (Some("source allowance"), Outcome::Accepted(p)) => {
            let (t, rep) = theirs();
            out.push((INJECTIONS[9], shift_first(p, "start"), t, rep));
        }
        (Some("source allowance" | "minimum length"), Outcome::Refused(m, _)) => {
            let (t, rep) = theirs();
            out.push((INJECTIONS[9], Outcome::Refused(m.clone(), Some("edit.overlap")), t, rep));
        }
        (Some("float tie at an exact boundary"), Outcome::Accepted(p)) => {
            let (t, rep) = theirs();
            out.push((INJECTIONS[10], shift_first(p, "start"), t, rep));
        }
        (Some("ripple of an unmoved edge"), _) => {
            // The reference also moved an on-grid clip.
            let mut raw = r.outcome["accepted"].clone();
            if let Some(clip) = raw["clips"].as_array_mut().and_then(|c| c.iter_mut().find(|c| c["type"] == "video")) {
                let start = clip["start"].as_f64().unwrap_or(0.0) + 1.0 / r.ref_fps;
                clip["start"] = Value::from(start);
            }
            let (t, rep) = expected(&serde_json::json!({"accepted": raw}), None);
            out.push((INJECTIONS[11], ours.clone(), t, rep));
        }
        (Some("reversed partner"), Outcome::Refused(m, _)) => {
            let (t, rep) = theirs();
            out.push((INJECTIONS[12], Outcome::Refused(m.clone(), Some("edit.beyond-source")), t, rep));
        }
        (Some("sub-tick keyframe time"), Outcome::Accepted(p)) => {
            let (t, rep) = theirs();
            let mut q = (**p).clone();
            let target = q.clips.iter().position(|c| c.keyframes.as_ref().is_some_and(|k| !k.is_empty()));
            if let Some(i) = target {
                let mut c = q.clips.make_mut(i);
                if let Some(list) = c.keyframes.as_mut().and_then(|k| k.values_mut().next()) {
                    list[0].value += 1e-4;
                }
            }
            out.push((INJECTIONS[13], Outcome::Accepted(Box::new(q)), t, rep));
        }
        (Some("nullClip"), Outcome::Refused(_, code)) => {
            let (t, rep) = theirs();
            out.push((INJECTIONS[8], Outcome::Refused("This project file has invalid media.".into(), *code), t, rep));
        }
        _ => {}
    }
    out
}

impl Record<'_> {
    fn theirs_accepted(&self) -> bool {
        matches!(self.theirs, Outcome::Accepted(_))
    }
}

/// Judge a record again with the reference's outcome replaced.
fn judge_with(
    r: &Record,
    ours: &Outcome,
    theirs: Outcome,
    report: Option<MigrationReport>,
) -> Result<Option<&'static str>, String> {
    let swapped = Record {
        theirs,
        report,
        reference_rerun: r.reference_rerun.clone(),
        known: r.known.clone(),
        selected: r.selected.clone(),
        block: r.block.clone(),
        label: r.label.clone(),
        ..*r
    };
    judge(&swapped, ours)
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
    let mut reasons: BTreeMap<&'static str, BTreeMap<String, usize>> = BTreeMap::new();
    let mut fixtures = 0usize;
    let mut injected: BTreeMap<&'static str, (usize, usize)> = BTreeMap::new();
    let mut escaped: Vec<String> = Vec::new();
    let mut failures: Vec<String> = Vec::new();
    let mut record_index = 0usize;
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
            record_index += 1;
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
            let t = tally.entry(op.to_owned()).or_default();
            t.records += 1;
            let result: Result<bool, ModelError> = match op {
                "undo" => editor.try_undo(),
                "redo" => editor.try_redo(),
                _ => editor.apply(|p, ctx, ids| run(op, args, p, ctx, ids)),
            };
            let ours = match &result {
                Err(e) => Outcome::Refused(e.message.clone(), Some(e.code.as_str())),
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
                time: editor.time,
                selected: editor.selected.clone(),
                linking: editor.linked_selection,
                block: editor.edit_block.clone(),
                ref_fps,
                theirs,
                report,
                reference_rerun: std::cell::OnceCell::new(),
            };
            // Undo and redo cannot be re-run outside the session.
            let verdict = if matches!(op, "undo" | "redo") {
                match outcome_diffs(&ours, &r.theirs, &r.known) {
                    Some(d) if d.is_empty() => Ok(None),
                    _ => Err(format!("reference {}, splice-model {}", describe(&r.theirs), describe(&ours))),
                }
            } else {
                judge(&r, &ours)
            };
            if r.report.as_ref().is_some_and(|rep| !rep.off_grid.is_empty()) && verdict.is_ok() {
                fixtures += 1;
            }
            if verdict.is_err() && std::env::var("SPLICE_DEBUG_FAIL").is_ok() {
                let show = |p: &Project, id: &str| {
                    p.clip(id).map(|c| {
                        format!(
                            "start {} dur {} in {} speed {} past {:?}",
                            c.start,
                            c.duration,
                            c.source_in,
                            c.speed(),
                            past_source(p, id).map(|t| t.as_secs_f64())
                        )
                    })
                };
                println!(
                    "FAIL {where_} args {} | ours {:?} | linking {} partners {:?}",
                    r.args,
                    result.as_ref().err(),
                    r.linking,
                    r.args["id"].as_str().and_then(|id| r.before.clip(id)).map(|c| {
                        splice_model::edit::partners_at_edge(r.before, c, Edge::End, r.linking)
                            .iter()
                            .map(|p| (p.id.to_string(), p.kind.as_str(), p.track))
                            .collect::<Vec<_>>()
                    })
                );
                for id in r.touched() {
                    println!("  {id} before {:?}", show(r.before, &id));
                    if let Outcome::Accepted(m) = &ours {
                        println!("  {id} ours   {:?}", show(m, &id));
                    }
                    if let Outcome::Accepted(t) = &r.theirs {
                        println!("  {id} theirs {:?}", show(t, &id));
                    }
                    if let Outcome::Accepted(t) = r.reference_rerun() {
                        println!("  {id} rerun  {:?}", show(t, &id));
                    }
                }
                println!(
                    "  rerun {} | media {:?}",
                    describe(r.reference_rerun()),
                    r.touched()
                        .iter()
                        .filter_map(|id| r.before.clip(id).and_then(|c| c
                            .media_id
                            .as_deref()
                            .and_then(|m| r.before.media_by_id(m))
                            .map(|m| m.duration)))
                        .collect::<Vec<_>>()
                );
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
                    if !matches!(op, "undo" | "redo") {
                        for (name, bad_ours, bad_theirs, bad_report) in
                            injections(&r, &ours, *reason, record_index.is_multiple_of(25))
                        {
                            let entry = injected.entry(name).or_default();
                            entry.0 += 1;
                            match judge_with(&r, &bad_ours, bad_theirs, bad_report) {
                                Err(_) => entry.1 += 1,
                                Ok(how) => escaped.push(format!("{where_}: {name} passed ({how:?})")),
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
    println!("\nThe gate's self-test (corruptions injected into passing records, all must fail):");
    for name in INJECTIONS {
        let (tried, caught) = injected.get(name).copied().unwrap_or_default();
        println!("  {name}: {caught} of {tried} caught");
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
    let escaped_shown: Vec<&String> = escaped.iter().take(30).collect();
    assert!(
        escaped.is_empty(),
        "{} injected corruptions passed the gate:\n{}",
        escaped.len(),
        escaped_shown.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("\n")
    );
    for name in INJECTIONS {
        assert!(injected.get(name).is_some_and(|(tried, _)| *tried > 0), "the self-test never tried: {name}");
    }
}
