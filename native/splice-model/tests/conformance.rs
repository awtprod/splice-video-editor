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
//! Equality: both projects are written in the reference shape (`export_reference`, the same
//! writer for both) and compared field by field. Clip and marker ids the operation created, and
//! every link group name, are renamed in order of appearance (the reference's are random UUIDs);
//! everything else must match: the same ids in the same order, the same tracks and kinds, and
//! the same frame positions. Numbers compare within 1e-6 (relative above 1): a timeline frame is
//! at least 1/60 s, so any frame difference fails, while a source time computed through a float
//! speed may differ from the reference's float by rounding.
//!
//! Undo and redo replay on a splice-model `Editor` session whose undo steps are made by
//! splice-model's own operations, so they check which operations make an undo step.
//!
//! `KNOWN_DIVERGENCES` lists the places where the reference is wrong and splice-model
//! deliberately differs; each entry says why. The test prints coverage per operation.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{BufRead, BufReader};
use std::path::PathBuf;

use serde_json::Value;
use splice_model::edit::ops::{self, ClipPatch, Ctx, MarkerPatch, Move, PlaceMode, Placement, TrackPatch};
use splice_model::edit::session::Editor;
use splice_model::edit::{Edge, Ids, commit};
use splice_model::migrate::{ImportOptions, export_reference, import_reference};
use splice_model::schema::{ClipKind, Project, SourceMarks, Transition};
use splice_model::{Code, ModelError, Time};

/// Where the reference is wrong: (trace selector, the reference's message, splice-model's
/// message, why). The selector is `op` or `op:edit-case`.
const KNOWN_DIVERGENCES: &[(&str, &str, &str, &str)] = &[(
    "edit:nullClip",
    "Cannot read properties of null (reading 'keyframes')",
    "This project file has an invalid clip.",
    "editProject runs normalizeRamps before validateProject, and normalizeRamps reads `clip.keyframes` of a null clip: \
     the edit is refused by a TypeError, not by the check. splice-model refuses it with the check's message.",
)];

fn traces_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("conformance").join("traces")
}

fn read_trace(path: &PathBuf) -> Vec<Value> {
    let file = std::fs::File::open(path).expect("trace");
    let reader = BufReader::new(flate2::read::GzDecoder::new(file));
    reader.lines().map(|l| serde_json::from_str(&l.expect("line")).expect("json")).collect()
}

fn migrate(value: &Value) -> Project {
    import_reference(value, ImportOptions { validate: false }).expect("reference state migrates").project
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
fn strings(v: &Value) -> Vec<String> {
    v.as_array().map(|a| a.iter().filter_map(|s| s.as_str().map(str::to_owned)).collect()).unwrap_or_default()
}
fn edge(v: &Value) -> Edge {
    if v.as_str() == Some("start") || v.as_str() == Some("in") { Edge::Start } else { Edge::End }
}
fn kind(v: &Value) -> ClipKind {
    ClipKind::parse(v.as_str().unwrap_or("video"))
}

/// Run one traced operation in splice-model.
fn run(op: &str, args: &Value, before: &Project, ctx: Ctx, ids: &mut Ids) -> Result<Option<Project>, ModelError> {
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
                    id: m["id"].as_str().unwrap_or("").to_owned(),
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
            ops::set_track_state(p, args["track"].as_i64().unwrap_or(0) as i32, &kind(&args["kind"]), tp, ctx)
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
            let track = o["track"].as_i64().unwrap_or(if audio { -1 } else { 1 }) as i32;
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
            let after = import_reference(candidate, ImportOptions { validate: false })?.project;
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
    if let Some(o) = v.as_object_mut() {
        o.remove("duration");
    }
    v
}

fn differ(a: &Value, b: &Value, path: &str, out: &mut Vec<String>) {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            let (x, y) = (x.as_f64().unwrap_or(0.0), y.as_f64().unwrap_or(0.0));
            if (x - y).abs() > 1e-6 * x.abs().max(y.abs()).max(1.0) {
                out.push(format!("{path}: {x} / {y}"));
            }
        }
        (Value::Object(x), Value::Object(y)) => {
            let keys: std::collections::BTreeSet<&String> = x.keys().chain(y.keys()).collect();
            for k in keys {
                match (x.get(k), y.get(k)) {
                    (Some(p), Some(q)) => differ(p, q, &format!("{path}.{k}"), out),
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
                differ(p, q, &format!("{path}[{label}]"), out);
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

// ---------------------------------------------------------------- replay

#[derive(Default)]
struct Tally {
    records: usize,
    accepted: usize,
    refused: usize,
    unchanged: usize,
    passed: usize,
    divergent: usize,
    noise: usize,
}

/// `trimEdge` clamps the moved edge to the source's first or last moment. When that moment is
/// off the frame grid, the reference snaps the new length to the nearest frame, which can put
/// the clip up to half a frame past its source (and then into the next clip, which it refuses
/// as an overlap); splice-model keeps the last whole frame inside the source. This is true of a
/// record exactly when the clamp hit an off-grid limit that snapping rounds outwards.
fn trim_rounds_past_source(before: &Project, args: &Value) -> bool {
    use splice_model::edit::{is_still, media_duration_of};
    let Some(clip) = args["id"].as_str().and_then(|id| before.clip(id)) else { return false };
    if is_still(before, clip) || clip.ramp().is_some() {
        return false;
    }
    let rate = before.frame_rate;
    let at = seconds(before, &args["at"]);
    let boundary = rate.snap(at);
    let speed = clip.speed();
    let end_edge = args["edge"].as_str() == Some("end");
    let source_end = media_duration_of(before, clip);
    let limit = match (end_edge, clip.is_reverse(), source_end) {
        (true, false, Some(e)) => Some(clip.start + splice_model::edit::unscale(e - clip.source_in, speed)),
        (true, true, _) => Some(clip.end() + splice_model::edit::unscale(clip.source_in, speed)),
        (false, false, _) => Some(clip.start - splice_model::edit::unscale(clip.source_in, speed)),
        (false, true, Some(e)) => Some(
            clip.start
                - splice_model::edit::unscale(
                    e - clip.source_in - splice_model::edit::scale(clip.duration, speed),
                    speed,
                ),
        ),
        _ => None,
    };
    let Some(limit) = limit else { return false };
    if rate.is_on_grid(limit) || (!end_edge && limit <= Time::ZERO) {
        return false;
    }
    if end_edge { boundary > limit && rate.snap(limit) > limit } else { boundary < limit && rate.snap(limit) < limit }
}

/// `setClipSpeed` keeps the source span to the nearest timeline frame: `round(frames × old /
/// new)`. When that is exactly half a frame (63 frames at 2×: 31.5), the reference rounds its
/// float, whose noise (2.5199999999999996 s for 63 frames) decides the frame either way;
/// splice-model computes it exactly and rounds the half up, as `Math.round` does for an exact
/// half. The two can differ by one frame there and only there.
fn half_frame_tie(before: &Project, args: &Value) -> bool {
    let Some(clip) = args["id"].as_str().and_then(|id| before.clip(id)) else { return false };
    let (Some(speed), frames) = (args["speed"].as_f64(), before.frame_rate.frame_round(clip.duration)) else {
        return false;
    };
    let exact = frames as f64 * clip.speed() / speed;
    (exact - exact.floor() - 0.5).abs() < 1e-9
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
    let mut failures: Vec<String> = Vec::new();
    let mut divergences_seen: HashSet<&str> = HashSet::new();
    let mut ties = 0;
    let mut past_source = 0;
    for path in &paths {
        let mut reference: Option<Value> = None;
        let mut ref_fps = 25.0;
        let mut session: Option<Editor> = None;
        for record in read_trace(path) {
            if record.get("op").is_none() {
                let project = record["project"].clone();
                ref_fps = project["fps"].as_f64().unwrap_or(25.0);
                REFERENCE_FPS.with(|f| f.set(ref_fps));
                session = Some(Editor::new(migrate(&project)));
                reference = Some(project);
                continue;
            }
            let (op, args, state, outcome) = (&record["op"], &record["args"], &record["state"], &record["outcome"]);
            let op = op.as_str().expect("op");
            let seq = record["seq"].as_str().unwrap_or("?");
            let step = record["step"].as_u64().unwrap_or(0);
            let editor = session.as_mut().expect("header first");
            let before_value = reference.clone().expect("header first");
            let before = editor.project().as_ref().clone();
            editor.time = splice_model::migrate::exact_from_reference(
                state["time"].as_f64().unwrap_or(0.0),
                ref_fps,
                before.frame_rate,
            );
            editor.selected = state["selected"].as_str().map(str::to_owned);
            editor.linked_selection = state["linked"].as_bool().unwrap_or(true);
            editor.edit_block = state["block"].as_str().map(str::to_owned);
            let label =
                if op == "edit" { format!("edit:{}", args["name"].as_str().unwrap_or("")) } else { op.to_owned() };
            let t = tally.entry(op.to_owned()).or_default();
            t.records += 1;
            let result: Result<bool, ModelError> = match op {
                "undo" => editor.try_undo(),
                "redo" => editor.try_redo(),
                _ => editor.apply(|p, ctx, ids| run(op, args, p, ctx, ids)),
            };
            let where_ = format!("{} {seq} step {step} {label}", path.file_name().unwrap().to_string_lossy());
            let mut ok = true;
            if let Some(message) = outcome.get("refused").and_then(Value::as_str) {
                t.refused += 1;
                match &result {
                    Err(e) if e.message == message => {}
                    Err(e) => {
                        let known =
                            KNOWN_DIVERGENCES.iter().find(|d| d.0 == label && d.1 == message && d.2 == e.message);
                        match known {
                            Some(d) => {
                                divergences_seen.insert(d.0);
                                t.divergent += 1;
                            }
                            None => {
                                ok = false;
                                failures.push(format!(
                                    "{where_}: reference refused {message:?}, splice-model {:?}",
                                    e.message
                                ));
                            }
                        }
                    }
                    Ok(_) if op == "trimEdge" && trim_rounds_past_source(&before, args) => {
                        t.divergent += 1;
                        past_source += 1;
                    }
                    Ok(changed) => {
                        ok = false;
                        failures.push(format!(
                            "{where_}: reference refused {message:?}, splice-model {}",
                            if *changed { "accepted" } else { "made no change" }
                        ));
                    }
                }
            } else if outcome.get("unchanged").is_some() {
                t.unchanged += 1;
                match &result {
                    Ok(false) => {}
                    Ok(true) => {
                        ok = false;
                        failures.push(format!("{where_}: reference made no change, splice-model changed the project"));
                    }
                    Err(e) => {
                        ok = false;
                        failures
                            .push(format!("{where_}: reference made no change, splice-model refused {:?}", e.message));
                    }
                }
            } else {
                t.accepted += 1;
                let after_value = outcome["accepted"].clone();
                match &result {
                    Ok(true) => {
                        let ours = export_reference(editor.project());
                        let theirs = export_reference(&migrate(&after_value));
                        let mut known: HashSet<String> = collect_ids(&before_value, "clips").into_iter().collect();
                        known.extend(collect_ids(&before_value, "markers"));
                        let mut diffs = Vec::new();
                        differ(&canonical(ours, &known), &canonical(theirs, &known), "", &mut diffs);
                        if !diffs.is_empty() && op == "trimEdge" && trim_rounds_past_source(&before, args) {
                            t.divergent += 1;
                            past_source += 1;
                        } else if !diffs.is_empty() && op == "setClipSpeed" && half_frame_tie(&before, args) {
                            // KNOWN_SPEED_TIE: see below.
                            t.divergent += 1;
                            ties += 1;
                        } else if !diffs.is_empty() {
                            ok = false;
                            diffs.truncate(6);
                            failures.push(format!("{where_}: projects differ:\n      {}", diffs.join("\n      ")));
                        }
                    }
                    Ok(false) if migrate(&after_value) == before => {
                        // The reference rewrote float noise only (13.559999999999999 s became
                        // 13.56 s): after migration nothing changed, which is what splice-model says.
                        t.noise += 1;
                    }
                    Ok(_) if op == "trimEdge" && trim_rounds_past_source(&before, args) => {
                        t.divergent += 1;
                        past_source += 1;
                    }
                    Ok(false) => {
                        ok = false;
                        failures.push(format!("{where_}: reference accepted, splice-model made no change"));
                    }
                    Err(e) => {
                        ok = false;
                        failures.push(format!("{where_}: reference accepted, splice-model refused {:?}", e.message));
                    }
                }
                // Continue from the reference's state (its ids), keeping splice-model's undo steps.
                editor.replace_current(migrate(&after_value));
                reference = Some(after_value);
            }
            if ok {
                t.passed += 1;
            }
        }
    }
    println!(
        "\n| Operation | Traces | Accepted | Refused | Unchanged | Passing | Float-noise accepts | Known divergence |"
    );
    println!("|---|---:|---:|---:|---:|---:|---:|---:|");
    let mut total = Tally::default();
    for (op, t) in &tally {
        println!(
            "| `{op}` | {} | {} | {} | {} | {} | {} | {} |",
            t.records, t.accepted, t.refused, t.unchanged, t.passed, t.noise, t.divergent
        );
        total.records += t.records;
        total.passed += t.passed;
        total.divergent += t.divergent;
    }
    println!("| **all** | {} | | | | {} | | {} |\n", total.records, total.passed, total.divergent);
    println!("half-frame speed ties (setClipSpeed): {ties}");
    println!("trims the reference rounds past the source (trimEdge): {past_source}");
    for d in KNOWN_DIVERGENCES {
        assert!(divergences_seen.contains(d.0), "known divergence {} no longer occurs: remove it", d.0);
    }
    let shown: Vec<&String> = failures.iter().take(40).collect();
    assert!(
        failures.is_empty(),
        "{} of {} records differ from the reference:\n{}",
        failures.len(),
        total.records,
        shown.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("\n")
    );
}
