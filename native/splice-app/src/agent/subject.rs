//! The tool for magic masks ([`crate::subject`]): the assistant looks at the picture, says with points
//! what to take, and is told where the outline came out, so that it can see to it.

use serde_json::{Value, json};
use splice_engine::maps::{Data, Map, Shows, State};
use splice_model::maps::{Click, SUBJECT};
use splice_model::secondary::{self, Secondary};
use splice_model::track::Target;
use splice_model::{ClipId, Project};

use super::schema::{choice, flag, list, number, object, seconds, text, whole};
use super::tools::{ASKS, Did, Kind, Measure, Offer, Tool, clip_name, clip_of, not_hidden, these, time_of};
use crate::app::SpliceApp;
use crate::commands::Command;
use crate::subject::{InFrame, SubjectEdit, Use, Wanted};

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
            ("x", number(0.0, 100.0, "Percent of the frame you were shown (look), from the left.")),
            ("y", number(0.0, 100.0, "From the top.")),
            ("at", seconds("Which frame that was (the playhead's if not given).")),
            ("leave_out", flag("This is not part of it.")),
            ("thing", whole(1, 4, "Which of several things in one mask; 1 unless given.")),
        ],
        &["x", "y"],
    );
    let uses: Vec<&str> = USES.iter().map(|u| u.0).collect();
    vec![Tool {
        name: "magic_mask",
        kind: Kind::Change,
        about: "Cuts a person or a thing out of a clip and follows it, by clicks on it: to remove, blur, hide or correct (grey, darker) all but it, or to put text behind it. Look first; click the middle of it, and of each part the outline misses. The answer says where the outline is. When it fits, follow (about a second a frame), then look at several moments and click where it is wrong.",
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
                ("text_behind", text("A new title's words, put behind it.")),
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
            what.extend(a["text_behind"].as_str().map(|t| {
                // (An id that is taken for its words, which is refused.)
                let title = p.clip(t).map_or(t.to_string(), |c| clip_name(p, c));
                format!("put “{}” behind it", super::change::short(&title))
            }));
            what.extend((a["follow"] == true).then(|| {
                let shows = clip_of(p, &a["clip"]).ok().and_then(|c| Shows::of(p, &c).ok());
                let long = shows.map(|(s, _)| splice_engine::subject::takes(&s, &[], s.times(None).count()));
                let long = long.map(|l| format!(" ({})", crate::subject::about(l))).unwrap_or_default();
                format!("follow it through the clip{long}")
            }));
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
        let (new, mut frames): (Vec<_>, Vec<_>) = new.into_iter().unzip();
        seen = frames.pop();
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
    let source = clip.clone();
    if let Some(text) = a["text_behind"].as_str() {
        if let Target::Window(_) = target {
            return Err("A title goes behind a clip's own magic mask: leave out use and window.".into());
        }
        if let Some(c) = p.clip(text) {
            let name = clip_name(&p, c);
            return Err(format!(
                "text_behind is the words of a new title, not an id. For “{name}”: give its words, then delete it."
            ));
        }
        let made = app.text_behind(&clip, text)?.ok_or("It could not be done.")?;
        (clip, target, title) = (made.copy, Target::Mask(made.mask), Some(made.title));
    }
    let time = seen.as_ref().map(|s| s.time).or(clicks.last().map(|c| c.time)).unwrap_or_default();
    // (Of a call without clicks: as it was seen when that place was clicked on.)
    let seen = seen.or_else(|| {
        let all = app.subject.seen.lock().unwrap_or_else(|e| e.into_inner());
        all.iter().rfind(|s| s.time == time && s.clip == source).cloned()
    });
    if a["follow"] == true {
        app.run(Command::Subject(SubjectEdit::Follow(clip.clone(), target)))?;
    }
    app.subject.asked = Some(Wanted { clip, target, time, title, seen });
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

/// The frame the assistant was shown at `at` (seconds, or none: the playhead's), and where `clip` was in it.
/// Whatever takes a place from the assistant for a mask that reads a map (or for what a map says there) turns it
/// with this ([`InFrame::picture`]). Not for a drawn mask: that lies on the steadied picture
/// ([`PictureMap::of`](crate::effects::PictureMap::of)).
pub(super) fn shown(app: &SpliceApp, clip: &ClipId, at: &Value) -> Result<InFrame, String> {
    let p = app.doc.project();
    let t = time_of(p, at)?.unwrap_or(app.doc.editor.time);
    if let Some(c) = p.clip(clip).filter(|c| t < c.start || t >= c.end()) {
        let (a, b) = (c.start.as_secs_f64(), c.end().as_secs_f64());
        return Err(format!("The clip is on the timeline from {a:.2} to {b:.2} s: click then."));
    }
    // (Its times have three decimals: that may be the frame before.)
    let frame = p.frame_rate.frame_floor(t);
    let seen = app.subject.seen.lock().unwrap_or_else(|e| e.into_inner());
    let there = seen.iter().filter(|s| s.clip == *clip && (s.frame - frame).abs() <= 1 && s.holds(p));
    there.min_by_key(|s| (s.frame - frame).abs()).cloned().ok_or_else(|| {
        format!("Look at {:.3} s first: x and y are counted in the frame you were shown.", t.as_secs_f64())
    })
}

/// What is said of a place where the clip's picture is not.
pub(super) fn beside(x: f64, y: f64) -> String {
    format!("The clip's picture is not at x {x}, y {y} of that frame.")
}

/// A click at a place of a frame the assistant was shown, and that frame.
fn click(app: &SpliceApp, clip: &ClipId, c: &Value) -> Result<(Click, InFrame), String> {
    let there = shown(app, clip, &c["at"])?;
    let of = |k: &str| c[k].as_f64().unwrap_or_default();
    let object = c["thing"].as_u64().unwrap_or(1).clamp(1, 4) as u8 - 1;
    let click = there.click((of("x"), of("y")), c["leave_out"] != true, object);
    Ok((click.ok_or_else(|| beside(of("x"), of("y")))?, there))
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
    let lost = app.map_lost(clip, target);
    let mut v = json!({ "clip": clip, "outline": map.as_ref().zip(of.seen.as_ref()).map(|(m, f)| place(m, |x, y| f.picture(x, y))), "followed": left });
    if !lost.is_empty() {
        let rate = app.doc.project().frame_rate;
        let at = lost.said(|f| format!("{:.2}", rate.frames(f).as_secs_f64()));
        let n = lost.frames.len();
        v["notFound"] =
            json!(format!("in {n} of these frames, at {at} s: look there, and click on it where it can be seen"));
    }
    if let Some(title) = &of.title {
        v["title"] = json!(title);
        v["about"] = json!(format!("{clip} is the copy. {}", crate::subject::COPY_TOO));
    }
    match target {
        Target::Mask(n) => v["mask"] = json!(n),
        Target::Window(id) => {
            v["window"] = json!(id);
            let c = app.doc.project().clip(clip).ok_or(gone)?;
            if splice_engine::secondary::blurs_a_ground(c, id) {
                v["note"] = json!(not_hidden(&format!("correction {id}")));
            }
        }
    }
    Ok(v.to_string())
}

/// Where an outline is in the frame and how much of that it takes, in words. `picture` says what of the
/// map (0 to 1) is at a place of the frame, percent.
fn place(map: &Map, picture: impl Fn(f64, f64) -> Option<(f64, f64)>) -> String {
    const STEPS: usize = 200;
    let Data::Subject(d) = &map.data else { return String::new() };
    let (w, h) = (map.width as usize, map.height as usize);
    let percent = |i: usize| (i as f64 + 0.5) * 100.0 / STEPS as f64;
    let on = |x: usize, y: usize| {
        let of = |v: f64, n: usize| ((v * n as f64) as usize).min(n - 1);
        picture(percent(x), percent(y)).is_some_and(|(u, v)| d[of(v, h) * w + of(u, w)] >= 128)
    };
    let all: Vec<_> = (0..STEPS * STEPS).map(|i| (i % STEPS, i / STEPS)).filter(|(x, y)| on(*x, *y)).collect();
    let ends = |of: fn(&(usize, usize)) -> usize| Some((all.iter().map(of).min()?, all.iter().map(of).max()? + 1));
    let (Some((l, r)), Some((t, b))) = (ends(|p| p.0), ends(|p| p.1)) else {
        return "nothing was found there".into();
    };
    let share = all.len() as f64 * 100.0 / (STEPS * STEPS) as f64;
    let of = |v: usize| (v * 100) as f64 / STEPS as f64;
    format!("x {} to {}, y {} to {} of the frame, {share:.1}% of it", of(l), of(r), of(t), of(b))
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
        let whole = |x: f64, y: f64| Some((x / 100.0, y / 100.0));
        assert_eq!(place(&map(d.clone()), whole), "x 20 to 50, y 20 to 60 of the frame, 2.0% of it");
        // Half as large, and mirrored.
        let on = |v: &(f64, f64)| (0.0..1.0).contains(&v.0) && (0.0..1.0).contains(&v.1);
        let small = |x: f64, y: f64| Some((1.0 - (x - 25.0) / 50.0, (y - 25.0) / 50.0)).filter(on);
        assert_eq!(place(&map(d), small), "x 50 to 65, y 35 to 55 of the frame, 0.5% of it");
        assert_eq!(place(&map(vec![100; 200]), whole), "nothing was found there");
    }
}
