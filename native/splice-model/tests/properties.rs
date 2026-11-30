//! Invariants after any sequence of operations (proptest): starting from the recorded
//! projects (23.976, 25 and 29.97 drop-frame), random operations with random arguments, valid
//! and invalid, run through an `Editor` session. After every accepted operation:
//!
//! - no two clips overlap on a lane;
//! - every link group has at least two members;
//! - every clip lies within its source (constant-speed clips of finite, non-still media);
//! - every timeline position is on the frame grid (sound clips: the frame or 48 kHz grid);
//! - the project passes `validateProject`;
//! - undo then redo returns the identical state.

use std::collections::HashMap;
use std::io::{BufRead, BufReader};

use proptest::prelude::*;
use serde_json::Value;
use splice_model::edit::ops::{self, ClipPatch, Move, PlaceMode, Placement, TrackPatch};
use splice_model::edit::session::Editor;
use splice_model::edit::{Edge, is_still, media_duration_of};
use splice_model::migrate::{ImportOptions, export_reference, import_reference};
use splice_model::schema::{ClipKind, Project, SourceMarks};
use splice_model::{Time, validate};

fn start_projects() -> Vec<Project> {
    let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../conformance/traces");
    let mut out = Vec::new();
    for name in ["fuzz-23.976.jsonl.gz", "fuzz-25.jsonl.gz", "fuzz-29.97df.jsonl.gz"] {
        let file = std::fs::File::open(dir.join(name)).expect("trace");
        let reader = BufReader::new(flate2::read::GzDecoder::new(file));
        for line in reader.lines().take(400) {
            let v: Value = serde_json::from_str(&line.expect("line")).expect("json");
            if v.get("op").is_none() {
                let mut p = import_reference(&v["project"], ImportOptions::default()).expect("valid").project;
                // Every third project starts with a clip reading 5 ms past its source (the
                // reference's 10 ms allowance lets such projects exist): no edit may make that worse.
                if out.len() % 3 == 0 {
                    let found = p.clips.iter().find_map(|c| {
                        let m = c.media_id.as_deref()?;
                        let i = p.media.iter().position(|x| x.id == *m && x.still != Some(true))?;
                        (c.ramp().is_none() && c.kind == ClipKind::Video)
                            .then(|| (i, c.source_in + splice_model::edit::scale(c.duration, c.speed())))
                    });
                    if let Some((i, used)) = found {
                        std::sync::Arc::make_mut(&mut p.media[i]).duration = used - Time::from_micros_approx(5_000);
                    }
                }
                out.push(p);
            }
        }
    }
    out
}

/// How far past its source a clip reads (negative: inside).
fn past(p: &Project, c: &splice_model::schema::Clip) -> Option<Time> {
    if c.ramp().is_some() || is_still(p, c) {
        return None;
    }
    Some(c.source_in + splice_model::edit::scale(c.duration, c.speed()) - media_duration_of(p, c)?)
}

/// The edit rule: no clip reads past its source unless it already did, and then no further (a new
/// piece of a clip, no further than the clips of its source did).
fn source_rule(before: &Project, after: &Project) -> Result<(), String> {
    for c in after.clips.iter() {
        let Some(now) = past(after, c) else { continue };
        let was = match before.clip(&c.id) {
            Some(b) => past(before, b),
            None => before.clips.iter().filter(|b| b.media_id == c.media_id).filter_map(|b| past(before, b)).max(),
        }
        .unwrap_or(Time::ZERO)
        .max(Time::ZERO);
        if now > was {
            return Err(format!("{} reads {now} past its source (before: {was})", c.id));
        }
    }
    Ok(())
}

fn check(p: &Project) -> Result<(), String> {
    validate::project(&export_reference(p)).map_err(|e| format!("validation: {e}"))?;
    let eps = Time::MILLISECOND;
    let all = p.clips.to_vec();
    for (i, a) in all.iter().enumerate() {
        for b in &all[i + 1..] {
            if a.lane() == b.lane() && a.start < b.end() - eps && b.start < a.end() - eps {
                return Err(format!("{} and {} overlap", a.id, b.id));
            }
        }
        let on_frames = p.frame_rate.is_on_grid(a.start) && p.frame_rate.is_on_grid(a.duration);
        let on_samples = a.start.to_samples(48_000).is_some() && a.duration.to_samples(48_000).is_some();
        if !(on_frames || (a.kind == ClipKind::Audio && on_samples)) {
            return Err(format!("{} is off the grid: {} + {}", a.id, a.start, a.duration));
        }
    }
    let mut groups: HashMap<&str, usize> = HashMap::new();
    for c in &p.clips {
        if let Some(g) = &c.link_group {
            *groups.entry(g).or_default() += 1;
        }
    }
    if let Some((g, _)) = groups.iter().find(|(_, n)| **n < 2) {
        return Err(format!("link group {g} has one member"));
    }
    for t in [p.marks.as_ref().and_then(|m| m.mark_in), p.marks.as_ref().and_then(|m| m.mark_out)].into_iter().flatten()
    {
        if !p.frame_rate.is_on_grid(t) {
            return Err(format!("a mark is off the grid: {t}"));
        }
    }
    for m in p.markers.iter().flatten() {
        if !p.frame_rate.is_on_grid(m.time) {
            return Err(format!("marker {:?} is off the grid", m.name));
        }
    }
    Ok(())
}

#[derive(Debug, Clone)]
struct Step {
    kind: u8,
    pick: usize,
    other: usize,
    frames: i64,
    flag: bool,
}

fn step() -> impl Strategy<Value = Step> {
    (0u8..25, 0usize..1000, 0usize..1000, -40i64..40, any::<bool>())
        .prop_map(|(kind, pick, other, frames, flag)| Step { kind, pick, other, frames, flag })
}

fn apply(e: &mut Editor, s: &Step) -> bool {
    let p = e.project().clone();
    if p.clips.is_empty() {
        return false;
    }
    let clip = p.clips[s.pick % p.clips.len()].clone();
    let other = p.clips[s.other % p.clips.len()].clone();
    let f = |n: i64| p.frame_rate.frames(n);
    e.time = p.frame_rate.frames((s.pick as i64 * 7) % (p.frame_rate.frame_round(p.timeline_end()) + 1));
    e.selected = Some(clip.id.clone());
    e.linked_selection = s.flag || !s.kind.is_multiple_of(3);
    let media = p.media[s.other % p.media.len()].clone();
    let result = e.apply(|p, ctx, ids| match s.kind {
        0 => ops::split(p, ctx, ids),
        1 => ops::add_edit_all(p, ctx, ids),
        2 => ops::delete_clips(p, std::slice::from_ref(&clip.id), s.flag, ctx, ids),
        3 => ops::trim_edge(
            p,
            &clip.id,
            if s.flag { Edge::Start } else { Edge::End },
            if s.flag { clip.start } else { clip.end() } + f(s.frames / 3),
            false,
            ctx,
        ),
        4 => ops::trim_edge(p, &clip.id, Edge::End, clip.end() + f(s.frames / 4), true, ctx),
        5 => ops::slip_clip(p, &clip.id, f(s.frames), ctx),
        6 => ops::slide_clip(p, &clip.id, f(s.frames / 4), ctx),
        7 => ops::roll_edit(p, &clip.id, &other.id, clip.end() + f(s.frames / 5), ctx),
        8 => ops::update_clip(
            p,
            &clip.id,
            &ClipPatch { start: Some((clip.start + f(s.frames)).max(Time::ZERO)), ..Default::default() },
            ctx,
        ),
        9 => ops::move_clips(
            p,
            &[Move {
                id: clip.id.clone(),
                start: (clip.start + f(s.frames)).max(Time::ZERO),
                track: clip.track.signed(),
            }],
            ctx,
        ),
        10 => ops::nudge(p, std::slice::from_ref(&clip.id), s.frames.signum() * if s.flag { 5 } else { 1 }, ctx),
        11 => ops::toggle_enabled(p, std::slice::from_ref(&clip.id), None, ctx),
        12 => ops::toggle_link(p, &[clip.id.clone(), other.id.clone()], ctx, ids).map(|r| r.map(|(n, _)| n)),
        13 => ops::set_track_state(
            p,
            clip.track,
            &clip.kind,
            TrackPatch { locked: Some(s.flag), ..Default::default() },
            ctx,
        ),
        14 => ops::set_mark(p, if s.flag { Edge::Start } else { Edge::End }, Some(clip.start + f(s.frames.abs())), ctx),
        15 => ops::lift_range(p, s.flag, ctx, ids),
        16 => {
            let how = Placement {
                mode: if s.flag { PlaceMode::Insert } else { PlaceMode::Overwrite },
                track: Some(if media.kind == splice_model::schema::MediaKind::Audio {
                    -1
                } else {
                    1 + (s.pick % 3) as i64
                }),
                audio_track: Some(-1 - (s.other % 3) as i64),
                marks: Some(SourceMarks {
                    mark_in: Some(f(s.frames.abs())),
                    mark_out: None,
                    extra: Default::default(),
                }),
                at: None,
            };
            ops::place_source(p, &media.id, &how, ctx, ids)
        }
        17 => ops::set_clip_speed(p, &clip.id, if s.flag { 2.0 } else { 0.5 }, ctx),
        18 => ops::add_marker(p, ctx, ids),
        19 => ops::add_transition(p, ctx),
        20 => ops::mark_clip(p, ctx),
        21 => ops::add_clip_marker(p, ctx, ids),
        22 => ops::add_default_transition(p, s.flag, f(s.frames.abs() + 1), clip.track, clip.start, ctx)
            .map(|r| r.map(|(n, _)| n)),
        23 => ops::set_transition_timing(
            p,
            &clip.id,
            Some(f(s.frames.abs())),
            Some(if s.flag { "start" } else { "center" }),
            ctx,
        ),
        _ => ops::delete_clips(p, &[clip.id.clone(), other.id.clone()], true, ctx, ids),
    });
    matches!(result, Ok(true))
}

/// Run one sequence; `Err` describes the first broken invariant.
fn run_sequence(start: usize, steps: &[Step]) -> Result<(), String> {
    let projects = start_projects();
    let project = projects[start % projects.len()].clone();
    check(&project).map_err(|e| format!("start: {e}"))?;
    let mut editor = Editor::new(splice_model::ValidProject::check(project).map_err(|e| format!("start: {e}"))?);
    for (n, s) in steps.iter().enumerate() {
        let previous = editor.project().clone();
        if !apply(&mut editor, s) {
            continue;
        }
        let now = editor.project().clone();
        check(&now).map_err(|e| format!("after step {n} {s:?}: {e}"))?;
        source_rule(&previous, &now).map_err(|e| format!("after step {n} {s:?}: {e}"))?;
        if !(editor.undo() && editor.redo() && splice_model::ValidProject::ptr_eq(editor.project(), &now)) {
            return Err(format!("after step {n} {s:?}: undo then redo did not return the identical state"));
        }
    }
    Ok(())
}

/// The fixed run every platform makes: the same seed, the same cases, no failure files (the
/// cases that once failed are pinned in `regressions` below instead). `SPLICE_PROPTEST_CASES`
/// and `SPLICE_PROPTEST_SEED` make a larger or different run.
#[test]
fn invariants_hold_after_any_operations() {
    use proptest::test_runner::{Config, RngAlgorithm, TestRng, TestRunner};
    let cases = std::env::var("SPLICE_PROPTEST_CASES").ok().and_then(|v| v.parse().ok()).unwrap_or(64);
    let seed: u64 = std::env::var("SPLICE_PROPTEST_SEED").ok().and_then(|v| v.parse().ok()).unwrap_or(20_261_130);
    let config = Config { cases, failure_persistence: None, ..Config::default() };
    let mut bytes = [0u8; 32];
    bytes[..8].copy_from_slice(&seed.to_le_bytes());
    let mut runner = TestRunner::new_with_rng(config, TestRng::from_seed(RngAlgorithm::ChaCha, &bytes));
    let strategy = (0usize..1000, proptest::collection::vec(step(), 1..40));
    let result = runner.run(&strategy, |(start, steps)| {
        run_sequence(start, &steps).map_err(proptest::test_runner::TestCaseError::fail)
    });
    if let Err(error) = result {
        panic!("seed {seed}: {error}");
    }
}

/// Sequences that once broke an invariant, pinned so every platform runs them.
#[test]
fn regressions() {
    // Seed 2 (and CI's random run), on the corpus of the time: two inserts of a whole 20 s source
    // at 29.97, then a one-frame ripple trim of the end; the trim rounded the length up past the
    // source. The start projects come from the traces, so tests/boundaries.rs keeps a
    // self-contained copy of the case (a_trim_stopped_by_the_source_stays_inside_it).
    let step = |kind, pick, other, frames, flag| Step { kind, pick, other, frames, flag };
    let cases: Vec<(usize, Vec<Step>)> =
        vec![(69, vec![step(16, 748, 140, 0, true), step(16, 771, 349, 0, true), step(4, 661, 0, 4, false)])];
    for (start, steps) in cases {
        if let Err(error) = run_sequence(start, &steps) {
            panic!("regression ({start}, {steps:?}): {error}");
        }
    }
}
