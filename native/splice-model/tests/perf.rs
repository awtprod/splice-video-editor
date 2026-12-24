//! Edit cost at scale: local edits (move, trim, split, slip, roll, add marker) on timelines of
//! 1,000, 10,000 and 20,000 clips (64 tracks of linked picture and sound, 50 sources), median of
//! repeated runs, in a release build.
//!
//! The target is 1 ms at 10,000 clips and 2 ms at 20,000; the test fails when a median exceeds
//! 2 ms at 1,000 or 10,000 clips or 4 ms at 20,000 (twice the target, for CI machines). "Move" is
//! `move_clips` on a linked picture and its sound, as the timeline drags them.
//! Debug builds also run the full validator after every edit (to prove the incremental one
//! equivalent), so the timing assertion runs in release builds only:
//!
//! Bulk edits (thousands of shots at once) are held to what the same edit costs without a choice made
//! for any sound: that must not make it many times slower.
//!
//! ```text
//! cargo test -p splice-model --release --test perf -- --nocapture
//! ```

use std::time::Instant;

use serde_json::{Value, json};
use splice_model::edit::Edge;
use splice_model::edit::Ids;
use splice_model::edit::clipboard::{PasteMode, Pasted, Target, copy_clips, paste_clips};
use splice_model::edit::ops::{self, Ctx, Move};
use splice_model::migrate::{ImportOptions, import_reference};
use splice_model::{ClipId, Time, ValidProject};

/// One timing at a time.
fn serial() -> std::sync::MutexGuard<'static, ()> {
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    ONE.lock().unwrap_or_else(|e| e.into_inner())
}

/// The benchmark timeline (for profiling from other tests).
pub fn build_pub(n: usize, tracks: i64) -> Value {
    build(n, tracks)
}

fn build(n: usize, tracks: i64) -> Value {
    let fps = 25.0;
    let media: Vec<Value> = (0..50)
        .map(|i| {
            json!({"id": format!("m{i}"), "name": format!("m{i}"), "src": format!("m{i}.mp4"), "type": "video",
                "duration": 3600.0, "audioChannels": 2})
        })
        .collect();
    let pairs = tracks / 2;
    // Exactly `n` clips: the pairs are shared out evenly, the remainder going to the first lanes.
    let (per_lane_base, extra_pairs) = (n / 2 / pairs as usize, n / 2 % pairs as usize);
    let mut clips = Vec::new();
    for lane in 1..=pairs {
        let per_lane = per_lane_base + usize::from((lane as usize) <= extra_pairs);
        let mut t = 0i64;
        for i in 0..per_lane {
            let len = 25 + ((i * 7 + lane as usize) % 50) as i64;
            let base = json!({"mediaId": format!("m{}", (i + lane as usize) % 50), "start": t as f64 / fps,
                "duration": len as f64 / fps, "in": (10 + i % 100) as f64 / fps, "title": "", "volume": 100,
                "transition": if i % 5 == 1 { "dissolve" } else { "none" }, "transitionDuration": 0.2,
                "linkGroup": format!("g{lane}-{i}")});
            let mut v = base.clone();
            v["id"] = json!(format!("v{lane}-{i}"));
            v["type"] = json!("video");
            v["track"] = json!(lane);
            v["color"] = json!({"brightness": 100, "contrast": 100, "saturation": 100});
            let mut a = base;
            a["id"] = json!(format!("a{lane}-{i}"));
            a["type"] = json!("audio");
            a["track"] = json!(-lane);
            a["transition"] = json!("none");
            clips.push(v);
            clips.push(a);
            t += len + if i % 9 == 0 { 3 } else { 0 };
        }
    }
    json!({"name": "big", "width": 1920, "height": 1080, "fps": fps, "media": media, "clips": clips,
        "trackCounts": {"video": pairs, "audio": pairs}, "markers": [{"id": "mk", "name": "M", "time": 1.0}]})
}

fn median<R>(reps: usize, mut f: impl FnMut() -> R) -> (f64, R) {
    let mut times = Vec::with_capacity(reps);
    let mut last = None;
    for _ in 0..reps {
        let t0 = Instant::now();
        last = Some(f());
        times.push(t0.elapsed().as_secs_f64() * 1e3);
    }
    times.sort_by(f64::total_cmp);
    (times[times.len() / 2], last.expect("ran"))
}

fn timings(p: &ValidProject) -> Vec<(&'static str, f64)> {
    let n = p.clips.len();
    // The first linked pair on a middle lane with room after it for the move (every ninth clip
    // is followed by a gap).
    let f = p.frame_rate.frame();
    let room = |c: &splice_model::schema::Clip| {
        p.clips.iter().all(|o| o.lane() != c.lane() || o.id == c.id || o.start < c.start || o.start >= c.end() + f + f)
    };
    let lane = p.clips.iter().map(|c| c.track.signed()).max().unwrap_or(1) / 2;
    let middle = Time::from_ticks(p.timeline_end().ticks() / 2);
    let mid = p
        .clips
        .iter()
        .filter(|c| c.track.signed() == lane && c.start >= middle && room(c))
        .filter(|c| matches!(c.transition, None | Some(splice_model::schema::Transition::None)))
        .find(|c| {
            c.link_group
                .as_ref()
                .is_some_and(|g| p.clips.iter().any(|o| o.id != c.id && o.link_group.as_ref() == Some(g) && room(o)))
        })
        .expect("a linked pair with room")
        .clone();
    // A cut in the middle (a clip with a neighbour right after it) for the roll.
    let cut = (n / 2..n)
        .find_map(|i| {
            let left = &p.clips[i];
            p.clips.iter().find(|c| c.lane() == left.lane() && c.start == left.end()).map(|r| (left.clone(), r.clone()))
        })
        .expect("a cut");
    let id = mid.id.clone();
    let ctx = Ctx { time: mid.start + p.frame_rate.frames(3), selected: Some(&id), linking: true, block: None };
    let mut ids = Ids::default();
    let reps = 61;
    let mut out = Vec::new();
    let mut run = |label: &'static str, r: (f64, splice_model::Result<Option<ValidProject>>)| {
        assert!(matches!(r.1, Ok(Some(_))), "{label} on {n} clips: {:?}", r.1.map(|o| o.is_some()));
        out.push((label, r.0));
    };
    // The linked pair: the picture and its sound move together.
    let partner = mid
        .link_group
        .as_ref()
        .and_then(|g| p.clips.iter().find(|c| c.id != mid.id && c.link_group.as_ref() == Some(g)));
    let moves: Vec<Move> = std::iter::once(&mid)
        .chain(partner)
        .map(|c| Move { id: c.id.clone(), start: c.start + f, track: c.track.signed() })
        .collect();
    assert_eq!(moves.len(), 2, "a linked pair");
    run("move", median(reps, || ops::move_clips(p, &moves, ctx)));
    run("trim", median(reps, || ops::trim_edge(p, &id, Edge::End, mid.end() - f, false, ctx)));
    run("split", median(reps, || ops::split(p, ctx, &mut ids)));
    run("slip", median(reps, || ops::slip_clip(p, &id, f, ctx)));
    let (left, right) = &cut;
    run("roll", median(reps, || ops::roll_edit(p, &left.id, &right.id, left.end() - f, ctx)));
    run("add marker", median(reps, || ops::add_marker(p, ctx, &mut ids)));
    out
}

#[test]
fn local_edits_stay_fast_at_scale() {
    let _serial = serial();
    println!("\n| Clips | move | trim | split | slip | roll | add marker |");
    println!("|---:|---:|---:|---:|---:|---:|---:|");
    // Debug builds re-validate everything after each edit, so they time the small size only.
    let sizes: &[(usize, i64)] =
        if cfg!(debug_assertions) { &[(1_000, 8)] } else { &[(1_000, 8), (10_000, 64), (20_000, 64)] };
    for &(n, tracks) in sizes {
        let project =
            import_reference(&build(n, tracks), ImportOptions::default()).and_then(|i| i.valid()).expect("valid");
        assert_eq!(project.clips.len(), n, "the fixture builds exactly the requested clips");
        let results = timings(&project);
        let cells: Vec<String> = results.iter().map(|(_, ms)| format!("{ms:.3} ms")).collect();
        println!("| {} | {} |", project.clips.len(), cells.join(" | "));
        if cfg!(debug_assertions) {
            continue;
        }
        let bound = if n > 10_000 { 4.0 } else { 2.0 };
        for (label, ms) in results {
            assert!(ms <= bound, "{label} on {n} clips took {ms:.3} ms, over the {bound} ms bound");
        }
    }
}

/// `shots` linked shots of 2 s in a row, each dissolved into the next, their sounds told to cut or not.
fn row(shots: usize, told: bool) -> ValidProject {
    let mut clips = Vec::new();
    for i in 0..shots {
        let base = json!({"mediaId": "m", "start": i * 2, "duration": 2, "in": 5, "linkGroup": format!("g{i}")});
        let (mut v, mut a) = (base.clone(), base);
        for (c, id, kind, track) in [(&mut v, "v", "video", 1), (&mut a, "a", "audio", -1)] {
            c["id"] = json!(format!("{id}{i}"));
            c["type"] = json!(kind);
            c["track"] = json!(track);
        }
        v["embeddedAudio"] = json!(false);
        if i > 0 {
            v["transition"] = json!("dissolve");
            v["transitionDuration"] = json!(0.4);
            if told {
                a["audioTransition"] = json!("cut");
            }
        }
        clips.extend([v, a]);
    }
    let project = json!({"name": "row", "width": 640, "height": 360, "fps": 25, "clips": clips, "media": [
        {"id": "m", "name": "m", "src": "m.mp4", "type": "video", "duration": 60, "audioChannels": 2}]});
    import_reference(&project, ImportOptions::default()).and_then(|i| i.valid()).expect("valid")
}

/// Extract of nearly every shot, copy of every other one, and a paste of 3 in 5 over the others.
fn bulk(p: &ValidProject, shots: usize) -> [(&'static str, f64); 3] {
    let ctx = |s: usize| Ctx { time: Time::from_secs(s as i64), selected: None, linking: true, block: None };
    let mark = |p: &ValidProject, edge, s| ops::set_mark(p, edge, Some(Time::from_secs(s as i64)), ctx(0)).unwrap();
    let marked = mark(&mark(p, Edge::Start, shots / 50).expect("a mark"), Edge::End, shots * 2 - shots / 50);
    let marked = marked.expect("a mark");
    let ids = |of: &mut dyn Iterator<Item = usize>| of.map(|i| ClipId::from(format!("v{i}"))).collect::<Vec<_>>();
    let alternate = ids(&mut (1..shots).step_by(2));
    let set = copy_clips(p, &ids(&mut (shots / 5..shots * 4 / 5)), true).unwrap();
    let here = Target { same_document: true, open: &[] };
    let paste = || {
        let (mut ids, mut made) = (Ids::counter("n"), Pasted::default());
        paste_clips(p, &set, PasteMode::Overwrite, here, ctx(shots / 5 + 1), &mut ids, &mut made)
    };
    let (extract, r) = median(1, || ops::lift_range(&marked, true, ctx(0), &mut Ids::counter("n")));
    assert!(matches!(r, Ok(Some(_))), "extract");
    let (copy, r) = median(1, || copy_clips(p, &alternate, true).map(|s| s.clips.len()));
    assert_eq!(r.unwrap(), alternate.len() * 2);
    let (over, r) = median(1, paste);
    assert!(matches!(r, Ok(Some(_))), "paste");
    [("extract", extract), ("copy every other shot", copy), ("paste over", over)]
}

#[test]
fn a_choice_for_every_sound_does_not_slow_down_bulk_edits() {
    let _serial = serial();
    // (A debug build validates everything again after each edit: it only runs them.)
    let (shots, reps) = if cfg!(debug_assertions) { (100, 1) } else { (5_000, 9) };
    let rows = [false, true].map(|told| row(shots, told));
    // The fastest of runs taken in turn: what else the machine does meanwhile slows down both.
    let mut best = rows.each_ref().map(|p| bulk(p, shots));
    for _ in 1..reps {
        for (best, p) in best.iter_mut().zip(&rows) {
            for (b, (_, ms)) in best.iter_mut().zip(bulk(p, shots)) {
                b.1 = b.1.min(ms);
            }
        }
    }
    let [plain, told] = best;
    println!("\n| {} clips | No sound told | Every sound told to cut |\n|---|---:|---:|", shots * 2);
    for ((label, a), (_, b)) in plain.iter().zip(&told) {
        println!("| {label} | {a:.1} ms | {b:.1} ms |");
    }
    for ((label, a), (_, b)) in plain.iter().zip(&told) {
        // (Looking for each sound's picture among all the clips took 200 to 800 ms.)
        assert!(cfg!(debug_assertions) || *b <= a * 4.0 + 50.0, "{label}: {b:.1} ms, {a:.1} ms without a choice");
    }
}
