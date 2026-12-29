//! The tool for magic masks ([`crate::subject`]): the assistant looks at the picture, says with points
//! what to take, and is told where the outline came out, so that it can see to it.

use serde_json::{Value, json};
use splice_engine::maps::{Data, Map, State};
use splice_model::maps::{Click, SUBJECT};
use splice_model::secondary::{self, Secondary};
use splice_model::track::Target;
use splice_model::{ClipId, Project};

use super::schema::{choice, flag, list, number, object, seconds, text, whole};
use super::tools::{ASKS, Did, Kind, Measure, Offer, Tool, clip_of, these, time_of};
use crate::app::SpliceApp;
use crate::commands::Command;
use crate::subject::{SubjectEdit, Use, Wanted};

pub(super) fn offered(e: &SubjectEdit) -> Offer {
    match e {
        // (Which mask the user's own clicks go to.)
        SubjectEdit::Tool(_) => ASKS,
        _ => Offer::Tool("magic_mask"),
    }
}

/// What is done with the thing, as the tool calls it.
const USES: [(&str, Use); 4] = [
    ("blur_background", Use::Blur),
    ("hide_background", Use::Hide),
    ("correct_background", Use::Background),
    ("correct_subject", Use::Itself),
];

pub fn tools() -> Vec<Tool> {
    let click = object(
        &[
            ("x", number(0.0, 100.0, "Percent of the clip's own picture, from the left.")),
            ("y", number(0.0, 100.0, "From the top.")),
            ("at", seconds("On the timeline (the playhead if not given).")),
            ("leave_out", flag("This is not part of it.")),
            ("thing", whole(1, 4, "Which of several things in one mask; 1 unless given.")),
        ],
        &["x", "y"],
    );
    let uses: Vec<&str> = USES.iter().map(|u| u.0).collect();
    vec![Tool {
        name: "magic_mask",
        kind: Kind::Change,
        about: "Cuts a person or a thing out of a clip and follows it, by clicks on it: to remove, blur, hide or correct the background, or to put text behind it. Look first; click the middle of it, and of each part the outline misses. The answer says where the outline is. When it fits, follow (about a second a frame), then look at several moments, and click where it is wrong.",
        schema: object(
            &[
                ("clip", text("The clip's id.")),
                ("clicks", list(click, 1, 20, "Added to those there are.")),
                ("window", whole(1, 255, "The secondary correction whose window it is; its mask unless given.")),
                ("start_over", flag("Forget the clicks there are first.")),
                ("follow", flag("Follow it through the clip.")),
                (
                    "use",
                    choice(
                        &uses,
                        "The mask becomes a secondary correction's window (then set_color); without this it cuts the thing out.",
                    ),
                ),
                ("text_behind", text("Puts this title behind it.")),
            ],
            &["clip"],
        ),
        run: magic_mask,
        says: |p, a| {
            let who = these(p, &a["clip"]);
            let of = match a["window"].is_number() {
                true => "the window",
                false => "a magic mask",
            };
            let mut what = Vec::new();
            if let Some(n) = a["clicks"].as_array().map(Vec::len) {
                what.push(format!("set {of} by {n} click{}", if n == 1 { "" } else { "s" }));
            }
            what.extend(USES.iter().find(|u| a["use"] == u.0).map(|u| u.0.replace('_', " ")));
            what.extend(a["text_behind"].as_str().map(|t| format!("put “{}” behind it", super::change::short(t))));
            what.extend((a["follow"] == true).then(|| "follow it through the clip".into()));
            if what.is_empty() {
                what.push(format!("change {of}"));
            }
            format!("In {who}: {}", what.join(", "))
        },
    }]
}

fn magic_mask(app: &mut SpliceApp, a: &Value) -> Result<Did, String> {
    app.needs_subject()?;
    if app.map_progress().is_some() {
        return Err("Another analysis is running: wait until it is done, or ask the user to stop it.".into());
    }
    let p = app.doc.project().clone();
    let mut clip = clip_of(&p, &a["clip"])?;
    if !a["window"].is_number() && !a["clicks"].is_array() {
        nothing_to_go_by(&p, &clip)?;
    }
    let mut target = match a["window"].as_u64() {
        Some(id) => Target::Window(id as u8),
        None => Target::Mask(app.own_magic_mask(&clip)?),
    };
    let is = |app: &SpliceApp, c: &ClipId, t: Target| {
        app.doc.project().clip(c).and_then(|c| t.of(c)).filter(|m| m.shape == SUBJECT).cloned()
    };
    let mask =
        is(app, &clip, target).ok_or("That correction has no magic mask. Leave the window out, and give use.")?;
    if a["start_over"] == true && mask.clicks.is_some() {
        app.run(Command::Subject(SubjectEdit::StartOver(clip.clone(), target)))?;
    }
    let (mut seen, mut title) = (None, None);
    if let Some(list) = a["clicks"].as_array() {
        let new = list.iter().map(|c| click(app, &clip, c)).collect::<Result<Vec<_>, _>>()?;
        seen = new.last().map(|c| c.time);
        app.run(Command::Subject(SubjectEdit::Click(clip.clone(), target, new)))?;
    }
    let clicks = is(app, &clip, target).and_then(|m| m.clicks).unwrap_or_default();
    if clicks.is_empty() {
        return Err("Say with clicks what to take: look at the clip first.".into());
    }
    if let Some((_, how)) = USES.iter().find(|u| a["use"] == u.0) {
        let Target::Mask(n) = target else { return Err("It is a correction's window already: leave use out.".into()) };
        app.run(Command::Subject(SubjectEdit::Use(clip.clone(), n, *how)))?;
        target = Target::Window(app.secondaries.open.ok_or("The correction is gone.")?);
    }
    if let Some(text) = a["text_behind"].as_str() {
        if let Target::Window(_) = target {
            return Err("A title goes behind a clip's own magic mask: leave out use and window.".into());
        }
        let made = app.text_behind(&clip, text)?.ok_or("It could not be done.")?;
        (clip, target, title) = (made.copy, Target::Mask(made.mask), Some(made.title));
    }
    if a["follow"] == true {
        app.run(Command::Subject(SubjectEdit::Follow(clip.clone(), target)))?;
    }
    let time = seen.or(clicks.last().map(|c| c.time)).unwrap_or_default();
    app.subject.asked = Some(Wanted { clip, target, time, title });
    Ok(Did::Measuring(Measure::Subject))
}

/// Refuses a call without clicks for a clip that has no magic mask of its own: the one it had may have
/// become a correction's window.
fn nothing_to_go_by(p: &Project, clip: &ClipId) -> Result<(), String> {
    let Some(c) = p.clip(clip) else { return Ok(()) };
    if c.effects.iter().flat_map(|e| e.masks.iter().flatten()).any(|m| m.shape == SUBJECT) {
        return Ok(());
    }
    let its = |s: &&Secondary| s.window.as_ref().is_some_and(|w| w.shape == SUBJECT);
    let ids: Vec<String> = secondary::list(c).iter().filter(its).map(|s| s.id.to_string()).collect();
    Err(match ids.is_empty() {
        true => "Say with clicks what to take: look at the clip first.".into(),
        false => {
            format!("Its magic mask is the window of correction {}: give window, and leave use out.", ids.join(" or "))
        }
    })
}

fn click(app: &SpliceApp, clip: &ClipId, c: &Value) -> Result<Click, String> {
    let p = app.doc.project();
    let t = time_of(p, &c["at"])?.unwrap_or(app.doc.editor.time);
    let of = |k: &str| c[k].as_f64().unwrap_or_default();
    let object = c["thing"].as_u64().unwrap_or(1).clamp(1, 4) as u8 - 1;
    app.click_at(clip, t, (of("x"), of("y")), c["leave_out"] != true, object).map_err(|_| {
        let of = p.clip(clip).map(|c| (c.start.as_secs_f64(), c.end().as_secs_f64())).unwrap_or_default();
        format!("The clip is on the timeline from {:.2} to {:.2} s: click then.", of.0, of.1)
    })
}

/// What came of the last call, once it is there; and whether it is still being worked on.
pub(super) fn found(app: &mut SpliceApp) -> (Option<Result<String, String>>, bool) {
    app.take_outline();
    app.take_followed();
    if app.subject.busy() || app.map_progress().is_some() {
        return (None, true);
    }
    let Some(asked) = app.subject.asked.take() else { return (None, false) };
    if let Some(e) = app.subject.failed.take() {
        return (Some(Err(e)), false);
    }
    (Some(told(app, &asked)), false)
}

fn told(app: &mut SpliceApp, of: &Wanted) -> Result<String, String> {
    let (clip, target) = (&of.clip, of.target);
    if let Some(e) = app.map_failure(clip, target) {
        return Err(e);
    }
    let gone = "The mask is gone.";
    let id = app.doc.project().clip(clip).and_then(|c| target.of(c)?.map.clone()).ok_or(gone)?.id;
    let (maps, at) = (app.shared_maps(), splice_model::track::time_of(of.time));
    let map = maps.at(&id, (at, false)).and_then(|n| maps.frame(&id, n)).or_else(|| app.subject.outlined(&id));
    let left = match app.map_stands(clip, target).unwrap_or(State::Never) {
        State::Whole => json!("all of the clip"),
        State::Lacking(n) => json!(format!("all but {n} frames of the clip: it selects nothing there")),
        _ => json!("nothing yet: call this again with follow"),
    };
    let mut v = json!({ "clip": clip, "outline": map.as_ref().map(place), "followed": left });
    if let Some(title) = &of.title {
        v["title"] = json!(title);
    }
    match target {
        Target::Mask(n) => v["mask"] = json!(n),
        Target::Window(id) => v["window"] = json!(id),
    }
    Ok(v.to_string())
}

/// Where an outline is and how much of the picture it takes, in words.
fn place(map: &Map) -> String {
    let Data::Subject(d) = &map.data else { return String::new() };
    let (w, h) = (map.width as usize, map.height as usize);
    let on = |x: usize, y: usize| d[y * w + x] >= 128;
    let columns: Vec<usize> = (0..w).filter(|x| (0..h).any(|y| on(*x, y))).collect();
    let rows: Vec<usize> = (0..h).filter(|y| (0..w).any(|x| on(x, *y))).collect();
    let (Some((l, r)), Some((t, b))) = (columns.first().zip(columns.last()), rows.first().zip(rows.last())) else {
        return "nothing was found there".into();
    };
    let share = d.iter().filter(|v| **v >= 128).count() as f64 * 100.0 / d.len().max(1) as f64;
    let of = |v: usize, all: usize| (v * 100).div_ceil(all.max(1));
    format!("x {} to {}, y {} to {}, {share:.1}% of the picture", of(*l, w), of(r + 1, w), of(*t, h), of(b + 1, h))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_outline_is_told_by_its_place_and_size() {
        let mut d = vec![0; 200];
        for (x, y) in [(4, 2), (5, 2), (4, 3), (9, 5)] {
            d[y * 20 + x] = 200;
        }
        let map = |d| Map { width: 20, height: 10, data: Data::Subject(d) };
        assert_eq!(place(&map(d)), "x 20 to 50, y 20 to 60, 2.0% of the picture");
        assert_eq!(place(&map(vec![100; 200])), "nothing was found there");
    }
}
