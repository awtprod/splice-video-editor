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
                out.push(import_reference(&v["project"], ImportOptions::default()).expect("valid").project);
            }
        }
    }
    out
}

fn check(p: &Project) -> Result<(), String> {
    validate::project(&export_reference(p)).map_err(|e| format!("validation: {e}"))?;
    let eps = Time::from_ticks(70_560);
    for (i, a) in p.clips.iter().enumerate() {
        for b in &p.clips[i + 1..] {
            if a.lane() == b.lane() && a.start < b.end() - eps && b.start < a.end() - eps {
                return Err(format!("{} and {} overlap", a.id, b.id));
            }
        }
        let on_frames = p.frame_rate.is_on_grid(a.start) && p.frame_rate.is_on_grid(a.duration);
        let on_samples = a.start.to_samples(48_000).is_some() && a.duration.to_samples(48_000).is_some();
        if !(on_frames || (a.kind == ClipKind::Audio && on_samples)) {
            return Err(format!("{} is off the grid: {} + {}", a.id, a.start, a.duration));
        }
        if a.ramp().is_none()
            && !is_still(p, a)
            && let Some(max) = media_duration_of(p, a)
        {
            let used = a.source_in + a.duration.mul_f64(a.speed());
            if used > max + Time::from_ticks(705_600) {
                return Err(format!("{} reads past its source: {used} > {max}", a.id));
            }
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
    (0u8..22, 0usize..1000, 0usize..1000, -40i64..40, any::<bool>())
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
            &[Move { id: clip.id.clone(), start: (clip.start + f(s.frames)).max(Time::ZERO), track: clip.track }],
            ctx,
        ),
        10 => ops::nudge(p, std::slice::from_ref(&clip.id), s.frames.signum() * if s.flag { 5 } else { 1 }, ctx),
        11 => ops::toggle_enabled(p, std::slice::from_ref(&clip.id), None, ctx),
        12 => ops::toggle_link(p, &[clip.id.clone(), other.id.clone()], ctx, ids).map(|r| r.map(|(n, _)| n)),
        13 => {
            ops::set_track_state(p, clip.track, &clip.kind, TrackPatch { locked: Some(s.flag), ..Default::default() })
        }
        14 => ops::set_mark(p, if s.flag { Edge::Start } else { Edge::End }, Some(clip.start + f(s.frames.abs()))),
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
        _ => ops::delete_clips(p, &[clip.id.clone(), other.id.clone()], true, ctx, ids),
    });
    matches!(result, Ok(true))
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 48, ..ProptestConfig::default() })]
    #[test]
    fn invariants_hold_after_any_operations(start in 0usize..1000, steps in proptest::collection::vec(step(), 1..40)) {
        let projects = start_projects();
        let project = projects[start % projects.len()].clone();
        prop_assert!(check(&project).is_ok(), "start: {:?}", check(&project));
        let mut editor = Editor::new(project);
        for s in &steps {
            if !apply(&mut editor, s) {
                continue;
            }
            let now = editor.project().clone();
            prop_assert!(check(&now).is_ok(), "after {:?}: {:?}", s, check(&now));
            prop_assert!(editor.undo());
            prop_assert!(editor.redo());
            prop_assert!(std::sync::Arc::ptr_eq(editor.project(), &now), "undo then redo returns the identical state");
        }
    }
}
