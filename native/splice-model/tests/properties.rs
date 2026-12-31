//! Invariants after any sequence of operations (proptest): starting from the recorded
//! projects (23.976, 25 and 29.97 drop-frame), random operations with random arguments, valid
//! and invalid, run through an `Editor` session. After every accepted operation:
//!
//! - no two clips overlap on a lane;
//! - every link group has at least two members;
//! - every clip lies within its source (constant-speed clips of finite, non-still media);
//! - every timeline position is on the frame grid (sound clips: the frame or 48 kHz grid);
//! - the project passes `validateProject`;
//! - the project saves and reopens (`open_native(save_native(..))`) as the same project;
//! - a trim never moves its edge against the drag, however small the drag (a fraction of a frame);
//! - undo then redo returns the identical state.
//!
//! And of two people who each make such a sequence from the same state: what differs is laid onto
//! the other's state in full or not at all, both ways alike, and undo takes back only one's own.

use std::collections::HashMap;
use std::io::{BufRead, BufReader};

use proptest::prelude::*;
use serde_json::Value;
use splice_model::edit::curves::source_delta;
use splice_model::edit::ops::{self, ClipPatch, Move, PlaceMode, Placement, TrackPatch};
use splice_model::edit::session::Editor;
use splice_model::edit::{Edge, is_still, media_duration_of};
use splice_model::migrate::{ImportOptions, export_reference, import_reference};
use splice_model::schema::{ClipKind, Project, SourceMarks};
use splice_model::{Time, validate};

/// (Read once: it takes most of a second.)
fn start_projects() -> &'static [Project] {
    static ALL: std::sync::LazyLock<Vec<Project>> = std::sync::LazyLock::new(read_start_projects);
    &ALL
}

fn read_start_projects() -> Vec<Project> {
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
                // Two in three start with media that ends between frames (30 ms past the whole
                // frames it had): trims stopped by it, and placements near its end, then leave
                // off-grid sound lengths and reach for source the file does not have.
                if out.len() % 3 != 0 {
                    // ... and a three second timeline range marked, which an In-only placement fills.
                    if p.marks.is_none() {
                        p.marks = Some(splice_model::schema::Marks {
                            mark_in: Some(Time::ZERO),
                            mark_out: Some(p.frame_rate.frames(p.frame_rate.frame_round(Time::from_secs(3)))),
                            extra: Default::default(),
                        });
                    }
                    for m in p.media.iter_mut().filter(|m| m.still != Some(true) && m.duration > Time::ZERO) {
                        std::sync::Arc::make_mut(m).duration += Time::from_micros_approx(30_000);
                    }
                    // ... and sound clips ending 9 ms past a frame (an off-grid length a sound
                    // clip may have) where nothing follows closely and the source allows it.
                    let snapshot = p.clone();
                    for (n, c) in snapshot.clips.iter().enumerate() {
                        let grow = Time::from_micros_approx(9_000);
                        let room = snapshot.clips.iter().all(|o| {
                            o.id == c.id
                                || o.lane() != c.lane()
                                || o.start < c.start
                                || o.start >= c.end() + grow + grow
                        });
                        let linked = c.link_group.is_some();
                        let fits = media_duration_of(&snapshot, c).is_some_and(|m| {
                            c.source_in + splice_model::edit::scale(c.duration + grow, c.speed()) <= m
                        });
                        // Only where whole frames are whole samples (25 fps), or the length stays
                        // on neither grid for a reason that is the fixture's.
                        let whole_samples = snapshot.frame_rate.frame().to_samples(48_000).is_some();
                        if c.kind == ClipKind::Audio && whole_samples && !linked && room && fits && c.ramp().is_none() {
                            p.clips.make_mut(n).duration += grow;
                        }
                    }
                }
                out.push(p);
            }
        }
    }
    out
}

/// How far past its source a clip reads (negative: inside). A speed-ramped clip reads where its
/// ramp's integral says (`source_delta`).
fn past(p: &Project, c: &splice_model::schema::Clip) -> Option<Time> {
    if is_still(p, c) {
        return None;
    }
    let used = if c.ramp().is_some() {
        c.source_in + source_delta(c, Time::ZERO, c.duration)
    } else {
        c.source_in + splice_model::edit::scale(c.duration, c.speed())
    };
    Some(used - media_duration_of(p, c)?)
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

/// A dragged edge never ends on the wrong side of where it was: outward never shortens, inward
/// never lengthens (the clip's own edge; it is the same clip whatever the trim did to partners).
fn drag_rule(before: &splice_model::schema::Clip, edge: Edge, at: Time, after: &Project) -> Result<(), String> {
    let Some(now) = after.clip(&before.id) else { return Err(format!("{} vanished in a trim", before.id)) };
    let (old, new) = if edge == Edge::Start { (before.start, now.start) } else { (before.end(), now.end()) };
    // The end moving later (or the start earlier) lengthens the clip.
    match at.cmp(&old) {
        std::cmp::Ordering::Greater if new < old => Err(format!("dragged to {at}, the edge went from {old} to {new}")),
        std::cmp::Ordering::Less if new > old => Err(format!("dragged to {at}, the edge went from {old} to {new}")),
        _ => Ok(()),
    }
}

/// The project survives a save and an open, unchanged.
fn reopens(p: &Project) -> Result<(), String> {
    let text = splice_model::migrate::save_native(p);
    let back = splice_model::migrate::open_native(&text).map_err(|e| format!("the project does not reopen: {e}"))?;
    if export_reference(&back) != export_reference(p) {
        return Err("the reopened project differs from the saved one".into());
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
    /// A fraction of a frame, in thousandths (a sub-frame drag distance, either way).
    sub: i64,
}

fn step() -> impl Strategy<Value = Step> {
    (0u8..26, 0usize..1000, 0usize..1000, -40i64..40, any::<bool>(), -1000i64..1000).prop_map(
        |(kind, pick, other, frames, flag, sub)| Step {
            kind: if matches!(kind, 11 | 18) { 3 } else { kind },
            pick,
            other,
            frames,
            flag,
            sub,
        },
    )
}

/// The trim a step asks for (kinds 3 and 4): the clip, its edge, where it is dragged to and
/// whether it ripples. The drag is whole frames plus a fraction of one.
fn trim_request(p: &Project, s: &Step) -> Option<(splice_model::schema::Clip, Edge, Time, bool)> {
    if p.clips.is_empty() || !matches!(s.kind, 3 | 4) {
        return None;
    }
    // Half the time a clip whose end is between frames (a sound clip), where snapping the
    // request can disagree with the drag.
    let off_grid: Vec<_> = p.clips.iter().filter(|c| !p.frame_rate.is_on_grid(c.end())).collect();
    let between = s.other.is_multiple_of(2) && !off_grid.is_empty();
    let clip =
        if between { off_grid[s.pick % off_grid.len()].clone() } else { p.clips[s.pick % p.clips.len()].clone() };
    let frame = p.frame_rate.frame();
    let fraction = Time::from_ticks(frame.ticks() * s.sub / 1000);
    let (edge, whole, ripple) = if between {
        // Its end, dragged less than a frame (either way) or a few frames.
        (Edge::End, if s.frames % 3 == 0 { s.frames / 12 } else { 0 }, s.kind == 4)
    } else if s.kind == 3 {
        (if s.flag { Edge::Start } else { Edge::End }, s.frames / 12, false)
    } else {
        (Edge::End, s.frames / 16, true)
    };
    let from = if edge == Edge::Start { clip.start } else { clip.end() };
    Some((clip.as_ref().clone(), edge, from + p.frame_rate.frames(whole) + fraction, ripple))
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
        3 | 4 => {
            let (target, edge, at, ripple) = trim_request(p, s).expect("a trim");
            ops::trim_edge(p, &target.id, edge, at, ripple, ctx)
        }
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
        24 => ops::delete_clips(p, &[clip.id.clone(), other.id.clone()], true, ctx, ids),
        _ => {
            // Four-point placement with marks inside the media and near its end.
            let end = if media.duration > Time::ZERO { media.duration } else { f(30) };
            let out =
                (end - Time::from_ticks(p.frame_rate.frame().ticks() * (s.sub.abs() % 700) / 100)).max(Time::ZERO);
            let from = (out - f(1 + s.frames.abs() % 20)).max(Time::ZERO);
            // Half the time only an In, so a marked timeline range sets the length: the In sits
            // 0 to 12 ms either side of where three seconds would just fit.
            let (from, out) = if s.sub % 2 == 0 {
                let fit =
                    (end - Time::from_secs(3) + Time::from_micros_approx(s.sub.abs() % 12 * 1000)).max(Time::ZERO);
                (fit, None)
            } else {
                (from, Some(out))
            };
            let how = Placement {
                mode: if s.flag { PlaceMode::Insert } else { PlaceMode::Overwrite },
                track: Some(if media.kind == splice_model::schema::MediaKind::Audio {
                    -1
                } else {
                    1 + (s.pick % 3) as i64
                }),
                audio_track: Some(-1 - (s.other % 3) as i64),
                marks: Some(SourceMarks { mark_in: Some(from), mark_out: out, extra: Default::default() }),
                at: None,
            };
            ops::place_source(p, &media.id, &how, ctx, ids)
        }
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
        let request = trim_request(&previous, s);
        if !apply(&mut editor, s) {
            continue;
        }
        let now = editor.project().clone();
        check(&now).map_err(|e| format!("after step {n} {s:?}: {e}"))?;
        source_rule(&previous, &now).map_err(|e| format!("after step {n} {s:?}: {e}"))?;
        if let Some((clip, edge, at, _)) = request {
            drag_rule(&clip, edge, at, &now).map_err(|e| format!("after step {n} {s:?}: {e}"))?;
        }
        reopens(&now).map_err(|e| format!("after step {n} {s:?}: {e}"))?;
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

/// A project with everything that has an id in the order of the ids: the same for two that differ
/// only in the order in which others' things came in.
fn contents(p: &Project) -> Value {
    fn sort(v: &mut Value) {
        match v {
            Value::Array(a) => {
                a.iter_mut().for_each(sort);
                if a.iter().all(|v| v["id"].is_string()) {
                    a.sort_by(|x, y| x["id"].as_str().cmp(&y["id"].as_str()));
                }
            }
            Value::Object(o) => o.values_mut().for_each(sort),
            _ => {}
        }
    }
    let mut v = serde_json::to_value(Project { duration: None, ..p.clone() }).expect("json");
    sort(&mut v);
    v
}

/// What came of two people's work from one state.
#[derive(Default, Debug)]
struct Two {
    together: usize,
    clashed: usize,
    alike: usize,
    undone: usize,
    overtaken: usize,
}

fn two_people(start: usize, mine: &[Step], theirs: &[Step], seen: &mut Two) -> Result<(), String> {
    use splice_model::ValidProject;
    use splice_model::change::Change;
    let projects = start_projects();
    let base = ValidProject::check(projects[start % projects.len()].clone()).map_err(|e| format!("start: {e}"))?;
    let (mut me, mut them) = (Editor::new(base.clone()), Editor::new(base.clone()));
    them.ids = splice_model::edit::Ids::counter("g1-");
    for (who, steps) in [(&mut me, mine), (&mut them, theirs)] {
        for s in steps {
            apply(who, s);
        }
    }
    let (a, b) = (me.project().clone(), them.project().clone());

    // Laid onto what it was made from it is the other state, also when it has been sent somewhere.
    let (by_me, by_them) = (Change::between(&base, &a), Change::between(&base, &b));
    for (change, to) in [(&by_me, &a), (&by_them, &b)] {
        let text = serde_json::to_string(change).expect("json");
        let sent: Change = serde_json::from_str(&text).map_err(|e| format!("it does not come back: {e}"))?;
        if sent != *change {
            return Err("sent, it is another change".into());
        }
        let got = sent.on(&base).map_err(|e| format!("not onto its own state: {e}"))?;
        if !Change::between(&got, to).is_empty() || got.clips != to.clips || contents(&got) != contents(to) {
            return Err("laid onto its own state it gives another".into());
        }
    }
    // Together: both ways the same, and a project that can be; or neither way.
    let both = match (by_them.on(&a), by_me.on(&b)) {
        (Ok(x), Ok(y)) => {
            if contents(&x) != contents(&y) {
                return Err("mine onto theirs is not theirs onto mine".into());
            }
            ValidProject::check(x.to_project()).map_err(|e| format!("together: {e}"))?;
            x
        }
        (Err(_), Err(_)) => {
            seen.clashed += 1;
            let (free, left) = by_them.as_far_as_free(&a);
            ValidProject::check(free.to_project()).map_err(|e| format!("as far as free: {e}"))?;
            return if left.is_empty() { Err("nothing was in the way, and yet it clashed".into()) } else { Ok(()) };
        }
        (x, y) => return Err(format!("only one way: {:?} and {:?}", x.err(), y.err())),
    };
    seen.together += 1;
    me.absorb(&by_them).map_err(|e| format!("absorbed: {e}"))?;
    if contents(me.project()) != contents(&both) {
        return Err("absorbed is not laid onto".into());
    }
    // (What both did alike, one's undo takes back for both.)
    let mut said = [by_me.clone(), Change::between(&b, &both)].map(|c| serde_json::to_value(c).expect("json"));
    for v in &mut said {
        if let Some(clips) = v["clips"].as_object_mut() {
            clips.retain(|k, _| k == "gone" || k == "changed");
        }
    }
    let alike = said[0] != said[1];
    seen.alike += usize::from(alike);
    // Undo takes back all of mine and nothing of theirs, and redo brings it again.
    let mut whole = true;
    loop {
        match me.try_undo() {
            Ok(true) => ValidProject::check(me.project().to_project()).map(drop).map_err(|e| format!("undone: {e}"))?,
            Ok(false) => break,
            Err(_) => whole = false,
        }
    }
    if !whole {
        seen.overtaken += 1;
        return Ok(());
    }
    seen.undone += 1;
    if !alike && contents(me.project()) != contents(&b) {
        return Err("with mine undone, it is not theirs alone".into());
    }
    while me.try_redo().map_err(|e| format!("redone: {e}"))? {}
    if contents(me.project()) != contents(&both) {
        return Err("done again, it is not what it was".into());
    }
    Ok(())
}

#[test]
fn two_people_at_once() {
    use proptest::test_runner::{Config, RngAlgorithm, TestRng, TestRunner};
    let cases = std::env::var("SPLICE_PROPTEST_CASES").ok().and_then(|v| v.parse().ok()).unwrap_or(96);
    let seed: u64 = std::env::var("SPLICE_PROPTEST_SEED").ok().and_then(|v| v.parse().ok()).unwrap_or(20_261_231);
    let config = Config { cases, failure_persistence: None, ..Config::default() };
    let mut bytes = [0u8; 32];
    bytes[..8].copy_from_slice(&seed.to_le_bytes());
    let mut runner = TestRunner::new_with_rng(config, TestRng::from_seed(RngAlgorithm::ChaCha, &bytes));
    let some = || proptest::collection::vec(step(), 1..5);
    let seen = std::cell::RefCell::new(Two::default());
    let result = runner.run(&(0usize..1000, some(), some()), |(start, mine, theirs)| {
        two_people(start, &mine, &theirs, &mut seen.borrow_mut())
            .map_err(|e| proptest::test_runner::TestCaseError::fail(format!("{e} ({start}, {mine:?}, {theirs:?})")))
    });
    if let Err(error) = result {
        panic!("seed {seed}: {error}");
    }
    let seen = seen.into_inner();
    println!("{seen:?}");
    assert!(seen.together > 10 && seen.clashed > 10 && seen.undone > seen.alike + 10, "{seen:?}");
}

/// Sequences that once broke an invariant, pinned so every platform runs them.
#[test]
fn regressions() {
    // Seed 2 (and CI's random run), on the corpus of the time: two inserts of a whole 20 s source
    // at 29.97, then a one-frame ripple trim of the end; the trim rounded the length up past the
    // source. The start projects come from the traces, so tests/boundaries.rs keeps a
    // self-contained copy of the case (a_trim_stopped_by_the_source_stays_inside_it).
    let step = |kind, pick, other, frames, flag| Step {
        kind: if matches!(kind, 11 | 18) { 3 } else { kind },
        pick,
        other,
        frames,
        flag,
        sub: 0,
    };
    let cases: Vec<(usize, Vec<Step>)> =
        vec![(69, vec![step(16, 748, 140, 0, true), step(16, 771, 349, 0, true), step(4, 661, 0, 4, false)])];
    for (start, steps) in cases {
        if let Err(error) = run_sequence(start, &steps) {
            panic!("regression ({start}, {steps:?}): {error}");
        }
    }
}

/// A sound clip whose edges sit between frames, dragged by every distance from -45 to 45 ms in
/// 1 ms steps (under a frame at 25 fps, and a little over): an edge never ends on the wrong side
/// of where it was dragged from, and what is accepted reopens.
#[test]
fn sub_frame_drags_never_go_against_the_drag() {
    use splice_model::edit::ops::Ctx;
    for (offset_ms, start_ms) in [(0i64, 0i64), (9, 0), (19, 0), (31, 0), (9, 1009), (-7, 2013)] {
        let media = serde_json::json!([{"id": "m", "name": "M", "src": "m.mp4", "type": "audio", "duration": 60}]);
        let clip = serde_json::json!({"id": "a", "mediaId": "m", "type": "audio", "track": -1,
            "start": 5.0 + start_ms as f64 / 1000.0, "duration": 2.0 + offset_ms as f64 / 1000.0, "in": 10.0});
        let project = serde_json::json!({"name": "S", "width": 1920, "height": 1080, "fps": 25,
            "media": media, "clips": [clip]});
        let p = import_reference(&project, ImportOptions::default()).and_then(|i| i.valid()).expect("valid");
        let ctx = Ctx { time: Time::ZERO, selected: None, linking: true, block: None };
        let c = p.clips[0].clone();
        for edge in [Edge::Start, Edge::End] {
            for ripple in [false, true] {
                let old = if edge == Edge::Start { c.start } else { c.end() };
                for d in -45i64..=45 {
                    let at = old + Time::from_micros_approx(d * 1000);
                    let Ok(Some(q)) = ops::trim_edge(&p, &c.id, edge, at, ripple, ctx) else { continue };
                    let new = if edge == Edge::Start { q.clips[0].start } else { q.clips[0].end() };
                    assert!(
                        (d >= 0 && new >= old) || (d <= 0 && new <= old),
                        "{edge:?} dragged {d} ms from {old} ended at {new} (clip {offset_ms}/{start_ms})"
                    );
                    reopens(&q).expect("reopens");
                }
            }
        }
    }
}

/// A project with its clips in order and new names for all ids, in that order: two that differ
/// only in the ids made up on the way are the same then.
fn renamed(p: &Project) -> String {
    let mut p = p.clone();
    let mut clips = p.clips.to_vec();
    clips.sort_by_key(|c| (c.track, c.start, c.kind == ClipKind::Audio));
    p.clips = clips.iter().cloned().collect();
    let mut text = serde_json::to_string(&export_reference(&p)).expect("json");
    let ids = clips.iter().flat_map(|c| [Some(c.id.to_string()), c.link_group.as_ref().map(|g| g.to_string())]);
    let mut seen = std::collections::HashSet::new();
    for (n, id) in ids.flatten().filter(|id| seen.insert(id.clone())).enumerate() {
        text = text.replace(&format!("\"{id}\""), &format!("\"#{n}\""));
    }
    text
}

/// Many sources placed in one edit end up as they do placed one after another.
#[test]
fn a_row_is_what_placing_one_by_one_gives() {
    let ctx = ops::Ctx { time: Time::ZERO, selected: None, linking: true, block: None };
    let (mut rows, mut cut, mut left_out) = (0, 0, 0);
    for (n, p) in start_projects().iter().enumerate() {
        let p = splice_model::ValidProject::check(p.clone()).expect("valid");
        let items: Vec<ops::RowItem> = (0..5)
            .map(|k| {
                let m = &p.media[(n + k * k) % p.media.len()];
                // Runs of the same tracks, and changes between them.
                let (track, sound) = (1 + (k as i64 / 2) % 2, (k != 2).then_some(-1 - (n as i64 % 2)));
                let track = if m.kind == splice_model::schema::MediaKind::Audio { -track } else { track };
                ops::RowItem { media: m.id.clone(), track: Some(track), audio_track: sound }
            })
            .collect();
        let end = p.clips.iter().map(|c| c.end()).max().unwrap_or_default();
        for (at, insert) in [0, 1, 3, 5].into_iter().flat_map(|q| [(q, false), (q, true)]) {
            let at = Time::from_ticks(end.ticks() / 4 * at + 12_345);
            let mut ids = splice_model::edit::Ids::counter("one-");
            let (mut now, mut then, mut placed, mut refused) = (p.clone(), at, 0, None);
            for i in &items {
                let how = Placement {
                    mode: if insert { PlaceMode::Insert } else { PlaceMode::Overwrite },
                    track: i.track,
                    audio_track: i.audio_track,
                    marks: None,
                    at: Some(then),
                };
                match ops::place_source(&now, &i.media, &how, ctx, &mut ids) {
                    Ok(next) => {
                        let next = next.expect("something was placed");
                        let old: std::collections::HashSet<_> = now.clips.iter().map(|c| c.id.clone()).collect();
                        let start = p.frame_rate.snap(then);
                        let new = next.clips.iter().filter(|c| {
                            !old.contains(&c.id) && c.start == start && c.media_id.as_ref() == Some(&i.media)
                        });
                        then = new.map(|c| c.end()).max().expect("the new clip");
                        (now, placed) = (next, placed + 1);
                    }
                    Err(why) => refused = Some(why.message),
                }
            }
            let row = ops::place_in_a_row(&p, &items, insert, at, ctx, &mut splice_model::edit::Ids::counter("row-"));
            let row = match row {
                Ok(row) => row,
                // (Then all of them are left out, not only those that do not go there.)
                Err(why) => {
                    assert_eq!(refused, Some(why.message), "project {n} at {at}, insert {insert}");
                    left_out += 1;
                    continue;
                }
            };
            assert_eq!((row.placed, &row.refused), (placed, &refused), "project {n} at {at}, insert {insert}");
            left_out += usize::from(refused.is_some());
            let Some(next) = row.next else { continue };
            check(&next).unwrap_or_else(|e| panic!("project {n} at {at}: {e}"));
            assert_eq!(renamed(&next), renamed(&now), "project {n} at {at}, insert {insert}");
            rows += 1;
            cut += usize::from(at < end);
        }
    }
    assert!(rows > 100 && cut > 50, "{rows} rows, {cut} of them into clips");
    println!("{rows} rows, {cut} into clips, {left_out} with some left out");
}
