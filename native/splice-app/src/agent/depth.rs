//! The tool for depth masks ([`crate::depth`]): the assistant says with a point or with numbers which
//! distances to take, and is told how far away things are and how much of the picture that is.

use std::fmt::Write as _;

use serde_json::Value;
use splice_engine::maps::{Map, Shows, State, Take, coverage};
use splice_model::ClipId;
use splice_model::maps::DEPTH;
use splice_model::schema::Clip;
use splice_model::secondary::{self, Secondary};
use splice_model::track::Target;
use splice_models::depth::PACK;

use super::schema::{flag, number, object, seconds, text, whole};
use super::subject::{beside, shown};
use super::tools::{Did, Kind, Measure, Tool, clip_of, not_hidden, these, time_of};
use crate::app::SpliceApp;
use crate::commands::Command;
use crate::depth::{Wanted, there};
use crate::effects::{ClipFx, new_mask};
use crate::grade;
use crate::maps_ui::{APART, MapEdit};

pub fn tools() -> Vec<Tool> {
    vec![Tool {
        name: "depth_mask",
        kind: Kind::Change,
        about: "Takes what is between two distances from the camera, to cut out, correct, blur or hide it. Not when a person or thing is to stay as it is (\"what is far away grey, him in colour\"): a distance cuts through them; use magic_mask. Look first; give x and y of a thing for its distance, or near and far. It takes a second or two a frame. The answer tells the distances (0 nearest, 100 farthest) and how much is taken. Follow a thing that comes nearer or goes away by keyframes on mask.0.near and mask.0.far (or secondary.1.window.near and far).",
        schema: object(
            &[
                ("clip", text("The clip's id.")),
                ("mask", whole(0, 7, "Which of its masks; its depth mask, or a new one, unless given.")),
                ("window", whole(1, 255, "The secondary correction whose window it is or becomes, instead of a mask.")),
                ("correction", flag("Makes a new secondary correction with it as the window (then set_color).")),
                ("x", number(0.0, 100.0, "Percent of the frame you were shown (look), from the left.")),
                ("y", number(0.0, 100.0, "From the top.")),
                ("at", seconds("Which frame that was (the playhead's if not given).")),
                ("near", number(0.0, 100.0, "Where what is taken begins; 0: open.")),
                ("far", number(0.0, 100.0, "Where it ends; 100: open.")),
                ("softness", number(0.0, 100.0, "How far it fades out at both ends.")),
                ("outside", flag("Takes everything but that (false: that).")),
            ],
            &["clip"],
        ),
        run: depth_mask,
        says: |p, a| {
            let of = match (a["window"].is_number(), a["correction"] == true) {
                (true, _) => "set the depth window of a correction",
                (_, true) => "correct by depth",
                _ => "mask by depth",
            };
            let what = match (a["x"].is_number(), a["near"].as_f64(), a["far"].as_f64()) {
                (true, ..) => ", at the distance of a place in the picture".into(),
                (_, None, None) => String::new(),
                (_, near, far) => format!(", {:.0} to {:.0}%", near.unwrap_or(0.0), far.unwrap_or(100.0)),
            };
            // (What is there is not worked out again.)
            let there = |c: &Clip| {
                let masks = c.effects.iter().flat_map(|e| e.masks.iter().flatten());
                let windows = secondary::list(c).iter().filter_map(|s| s.window.as_ref()).collect::<Vec<_>>();
                masks.chain(windows).any(|m| m.shape == DEPTH && m.map.is_some())
            };
            let clip = clip_of(p, &a["clip"]).ok().filter(|c| p.clip(c).is_some_and(|c| !there(c)));
            let shows = clip.and_then(|c| Shows::of(p, &c).ok());
            let long = shows.map(|(s, _)| crate::subject::about(crate::depth::takes(s.times(None).count())));
            let long = long.map(|l| format!(" (working out the depth takes {l})")).unwrap_or_default();
            format!("In {}: {of}{what}{long}", these(p, &a["clip"]))
        },
    }]
}

fn depth_mask(app: &mut SpliceApp, a: &Value) -> Result<Did, String> {
    app.needs_pack(PACK)?;
    if app.map_progress().is_some() {
        return Err("Another analysis is running: wait until it is done, or ask the user to stop it.".into());
    }
    let p = app.doc.project().clone();
    let clip = clip_of(&p, &a["clip"])?;
    let of = |k: &str| a[k].as_f64();
    let place = match (of("x"), of("y")) {
        (Some(x), Some(y)) => Some((x, y)),
        (None, None) => None,
        _ => return Err("A place has both x and y.".into()),
    };
    if place.is_some() && (of("near").is_some() || of("far").is_some()) {
        return Err("Give a place, or near and far: not both.".into());
    }
    let time = time_of(&p, &a["at"])?.unwrap_or(app.doc.editor.time);
    let c = p.clip(&clip).expect("looked up");
    if !(c.start..c.end()).contains(&time) {
        let (from, to) = (c.start.as_secs_f64(), c.end().as_secs_f64());
        return Err(format!("The clip is on the timeline from {from:.2} to {to:.2} s: give at within that."));
    }
    // (Where the clip was in the frame that was shown: it may be fitted, moved, turned, stabilised.)
    let seen = shown(app, &clip, &a["at"]);
    let at = match place {
        Some((x, y)) => {
            let (u, v) = seen.as_ref().map_err(String::clone)?.picture(x, y).ok_or_else(|| beside(x, y))?;
            Some([u, v])
        }
        None => None,
    };
    app.doc.editor.time = time;
    let target = target(app, &clip, a)?;
    if let Some(outside) = a["outside"].as_bool() {
        let now = app.doc.project().clip(&clip).and_then(|c| target.of(c)?.invert) == Some(true);
        if now != outside {
            app.edit(|p, ctx, _| {
                grade::edit_clip(p, &clip, ctx, |c| {
                    target.of_mut(c).into_iter().for_each(|m| m.invert = outside.then_some(true));
                })
            })?;
        }
    }
    app.run(Command::Map(MapEdit::Make(clip.clone(), target)))?;
    app.depth.asked =
        Some(Wanted { clip, target, time, at, seen: seen.ok(), ends: ["near", "far", "softness"].map(of) });
    Ok(Did::Measuring(Measure::Depth))
}

/// The mask or window that is meant, made if there is none.
fn target(app: &mut SpliceApp, clip: &ClipId, a: &Value) -> Result<Target, String> {
    let c = app.doc.project().clip(clip).cloned().ok_or("That clip is gone.")?;
    let masks = c.effects.as_ref().and_then(|e| e.masks.clone()).unwrap_or_default();
    let given = match (a["window"].as_u64(), a["mask"].as_u64()) {
        (Some(id), _) => Some(Target::Window(id as u8)),
        (_, n) => n.map(|n| Target::Mask(n as usize)),
    };
    if let Some(t) = given {
        // (A correction that is there and has no window gets one.)
        if let Target::Window(id) = t
            && secondary::list(&c).iter().any(|s| s.id == id && s.window.is_none())
        {
            let mut c = Clip::clone(&c);
            secondary::find_mut(&mut c, id).ok_or("That correction is gone.")?.window = Some(new_mask(DEPTH));
            app.run(Command::SetGrade(clip.clone(), Box::new(grade::copy_grade(&c))))?;
            return Ok(t);
        }
        let is = t.of(&c).is_some_and(|m| m.shape == DEPTH);
        return if is { Ok(t) } else { Err("That is no depth mask: leave mask and window out for a new one.".into()) };
    }
    if a["correction"] == true {
        let mut c = Clip::clone(&c);
        let id = secondary::add(&mut c, Secondary { window: Some(new_mask(DEPTH)), ..Default::default() })?;
        app.run(Command::SetGrade(clip.clone(), Box::new(grade::copy_grade(&c))))?;
        app.secondaries.open = Some(id);
        return Ok(Target::Window(id));
    }
    if let Some(n) = masks.iter().position(|m| m.shape == DEPTH) {
        return Ok(Target::Mask(n));
    }
    if masks.len() >= grade::MAX_MASKS {
        return Err(format!("A clip has at most {} masks.", grade::MAX_MASKS));
    }
    let mut fx = ClipFx::of(&c);
    fx.effects.get_or_insert_with(Default::default).masks.get_or_insert_with(Vec::new).push(new_mask(DEPTH));
    app.run(Command::SetFx(clip.clone(), Box::new(fx)))?;
    app.effects.mask = Some(masks.len());
    Ok(Target::Mask(masks.len()))
}

/// Said with every answer: that a limit runs through a face is not seen in a small picture of the frame.
const CLOSE: &str = " Before you say what it takes: look, large, at the person or thing it is about, all of it. If \
                     the limit runs through that, take magic_mask instead.";

/// What came of the last call, once the depth is there; and whether it is still being worked out.
pub(super) fn found(app: &mut SpliceApp) -> (Option<Result<String, String>>, bool) {
    app.take_followed();
    // (The panel puts after it how far it is.)
    app.agent.far = app.map_progress().map(|_| "Working out the depth…".into());
    if app.agent.far.is_some() {
        return (None, true);
    }
    let asked = app.depth.asked.take();
    (asked.map(|w| told(app, &w)), false)
}

fn told(app: &mut SpliceApp, w: &Wanted) -> Result<String, String> {
    let (clip, target) = (&w.clip, w.target);
    if let Some(e) = app.map_failure(clip, target) {
        return Err(e);
    }
    app.doc.editor.time = w.time;
    let distance = w.at.map(|at| app.depth_at(clip, target, at)).transpose()?;
    if let Some(d) = distance {
        app.take_distance(clip, target, d)?;
    }
    let c = app.doc.project().clip(clip).cloned().ok_or("The clip is gone.")?;
    app.set_ends(clip, target, opened(w.ends, app.depth_ends(&c, target)))?;
    let c = app.doc.project().clip(clip).cloned().ok_or("The clip is gone.")?;
    let ends @ [near, far, softness] = app.depth_ends(&c, target);
    let which = match target {
        Target::Mask(n) => format!("Mask {n}"),
        Target::Window(id) => format!("The window of correction {id}"),
    };
    let outside = target.of(&c).is_some_and(|m| m.invert == Some(true));
    let but = if outside { "everything but " } else { "" };
    let mut said = format!("{which} takes {but}what is {near} to {far}% away, softness {softness}.");
    if let Some(d) = distance {
        let _ = write!(said, " At that place it is {d:.0}% away.");
    }
    if let Some(map) = app.depth_here(&c, target) {
        let on = |x: f64, y: f64| match &w.seen {
            Some(f) => f.picture(x, y),
            None => Some((x / 100.0, y / 100.0)),
        };
        let what = if w.seen.is_some() { "frame" } else { "clip's own picture" };
        let (part, at) = (share(&map, ends, outside, on), w.time.as_secs_f64());
        let _ = write!(said, " That is {part:.0}% of the {what} at {at:.2} s.");
        let _ = write!(said, " Distances over the {what}, a row at a time from the top: {}.", distances(&map, on));
    }
    if let Target::Window(id) = target
        && splice_engine::secondary::blurs_a_ground(&c, id)
    {
        let _ = write!(said, " {}", not_hidden(&format!("correction {id}")));
    }
    said.push_str(CLOSE);
    if let Some(fitted) = app.map_fitted(clip, target) {
        let _ = write!(said, " {fitted}");
    }
    if app.map_others(clip, target) {
        let _ = write!(said, " {APART}");
    }
    if let Some(State::Lacking(n)) = app.map_stands(clip, target) {
        let _ = write!(said, " {n} frames are not worked out: it selects nothing there.");
    }
    Ok(said)
}

/// The ends to set: one that is given beyond the other that is there opens that one.
fn opened([near, far, softness]: [Option<f64>; 3], [n, f, _]: [f64; 3]) -> [Option<f64>; 3] {
    match (near, far) {
        (Some(near), None) if near >= f => [Some(near), Some(100.0), softness],
        (None, Some(far)) if far <= n => [Some(0.0), Some(far), softness],
        _ => [near, far, softness],
    }
}

/// How far away what is in the frame is, percent: five places across, three rows from the top. `on` says
/// what of the map (0 to 1) is at a place of the frame, percent.
fn distances(map: &Map, on: impl Fn(f64, f64) -> Option<(f64, f64)>) -> String {
    let at = |i: i32, n: f64| (f64::from(i) + 0.5) * 100.0 / n;
    let one = |i, j| on(at(i, 5.0), at(j, 3.0)).and_then(|(u, v)| there(map, [u, v]));
    let row = |j| (0..5).map(|i| one(i, j).map_or("-".into(), |d| format!("{d:.0}"))).collect();
    let rows: Vec<Vec<String>> = (0..3).map(row).collect();
    rows.iter().map(|r| r.join(" ")).collect::<Vec<_>>().join(" / ")
}

/// The part of the frame that is taken, percent.
fn share(map: &Map, ends: [f64; 3], outside: bool, on: impl Fn(f64, f64) -> Option<(f64, f64)>) -> f64 {
    let depth = Some(ends.map(|v| (v / 100.0) as f32));
    let taken = coverage(map, &Take { depth, feather: 0.0, expansion: 0.0 }, 1.0);
    let n = 40;
    let at = |i: i32| (f64::from(i) + 0.5) * 100.0 / f64::from(n);
    let one = |i: i32| {
        let (u, v) = on(at(i % n), at(i / n))?;
        let t = taken.at(u, v);
        Some(if outside { 1.0 - t } else { t })
    };
    100.0 * (0..n * n).filter_map(one).sum::<f64>() / f64::from(n * n)
}

#[cfg(test)]
mod tests {
    use super::*;
    use splice_engine::maps::{Data, depth_value};

    #[test]
    fn the_picture_is_told_by_its_distances() {
        // 0 on the left to 100 on the right; the top row is a wall at 80.
        let of = |i: usize| if i < 100 * 20 { 80.0 } else { (i % 100) as f32 };
        let map = Map { width: 100, height: 60, data: Data::Depth((0..6000).map(|i| depth_value(of(i))).collect()) };
        let whole = |x: f64, y: f64| Some((x / 100.0, y / 100.0));
        assert_eq!(distances(&map, whole), "80 80 80 80 80 / 10 30 50 70 90 / 10 30 50 70 90");
        assert!((share(&map, [0.0, 50.0, 0.0], false, whole) - 100.0 / 3.0).abs() < 2.0);
        assert!((share(&map, [0.0, 50.0, 0.0], true, whole) - 200.0 / 3.0).abs() < 2.0);
        // Half as wide in the middle of the frame, and mirrored.
        let small = |x: f64, y: f64| (25.0..75.0).contains(&x).then(|| ((75.0 - x) / 50.0, y / 100.0));
        assert_eq!(distances(&map, small), "- 80 80 80 - / - 90 50 10 - / - 90 50 10 -");
        assert!((share(&map, [0.0, 50.0, 0.0], true, small) - 100.0 / 3.0).abs() < 2.0);
    }
}
