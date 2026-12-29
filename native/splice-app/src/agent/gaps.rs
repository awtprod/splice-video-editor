//! The tools of what came after the first ones: subclips, what follows a track, and
//! deliverables. Each runs the interface's own commands, as [`super::change`]'s do.

use serde_json::{Value, json};
use splice_model::edit::subclips::{Subclip, SubclipPatch, is_subclip, range_of};
use splice_model::schema::Media;
use splice_model::track::Target;
use splice_model::{Project, Time};

use super::change::short;
use super::schema::{choice, flag, object, seconds, text, whole};
use super::tools::{Did, Kind, Tool, clip_of, media_of, secs, these};
use crate::app::SpliceApp;
use crate::commands::Command;
use crate::following::{self, FollowEdit};
use crate::subclips::Do;

type Run = Result<Did, String>;

pub fn tools() -> Vec<Tool> {
    let tool = |name, about, schema, run, says| Tool { name, kind: Kind::Change, about, schema, run, says };
    let follow = tool(
        "follow_track",
        "Makes a title, a picture, or a mask or correction window of it, go along with what track_motion tracked on another clip; it stays where it is at the playhead and moves with the thing from there, its own position being the offset. To track for this alone give the other clip a mask that is off (enabled false): it hides nothing. Without \"to\" it lists the tracks there are.",
        object(
            &[
                ("clip", text("What is to follow.")),
                ("mask", whole(0, 31, "This mask of it, from 0, not the clip itself.")),
                ("window", whole(1, 255, "Or the window of this secondary correction.")),
                ("to", text("The clip that is tracked.")),
                ("to_mask", whole(0, 31, "Which of its tracks, where several are.")),
                ("to_window", whole(1, 255, "Or this one.")),
                ("size", flag("It grows and shrinks with the thing.")),
                ("turn", flag("It turns with it.")),
                ("center", flag("Put it on the thing.")),
                ("end", choice(&["stop", "keyframes"], "Stops following: back to its own place, or as keyframes.")),
            ],
            &["clip"],
        ),
        follow_track,
        |p, a| {
            let of = |mask: &str, window: &str, clip: &str| match (a[mask].as_u64(), a[window].as_u64()) {
                (_, Some(_)) => format!("a correction's window of {}", these(p, &a[clip])),
                (Some(n), _) => format!("mask {} of {}", n + 1, these(p, &a[clip])),
                _ => these(p, &a[clip]),
            };
            let who = of("mask", "window", "clip");
            match a["end"].as_str() {
                Some("stop") => format!("Let {who} follow nothing"),
                Some(_) => format!("Write how {who} follows as keyframes"),
                None if a["to"].is_string() => {
                    format!("Let {who} follow the track of {}", of("to_mask", "to_window", "to"))
                }
                None => format!("Change how {who} follows"),
            }
        },
    );
    let subclip = tool(
        "set_subclip",
        "Makes a subclip, a named part of a media item in the bins that add_clip places like any other: \"of\" with from and to, or \"clip\" for the part a timeline clip shows. With \"subclip\" it changes that one; its clips keep their frames.",
        object(
            &[
                ("of", text("The media item's id.")),
                ("clip", text("A timeline clip's id.")),
                ("subclip", text("The subclip to change.")),
                ("from", seconds("Its start, seconds in the original.")),
                ("to", seconds("Its end, seconds in the original.")),
                ("name", text("Its name.")),
                ("restrict", flag("Trims stop at its edges; true unless given.")),
                ("free_clip", text("Only this: a subclip's timeline clip that may be trimmed past the edges now.")),
            ],
            &[],
        ),
        set_subclip,
        |p, a| {
            let named =
                |k: &str| a[k].as_str().and_then(|m| p.media_by_id(m)).map_or("an item".into(), |m| short(&m.name));
            let name = a["name"].as_str().map(|n| format!(" “{}”", short(n))).unwrap_or_default();
            if a["free_clip"].is_string() {
                format!("Let {} be trimmed past its subclip", these(p, &a["free_clip"]))
            } else if a["subclip"].is_string() {
                format!("Change the subclip “{}”", named("subclip"))
            } else if a["clip"].is_string() {
                format!("Make the subclip{name} of {}", these(p, &a["clip"]))
            } else {
                format!("Make the subclip{name} of “{}”", named("of"))
            }
        },
    );
    vec![subclip, follow]
}

fn follow_track(app: &mut SpliceApp, a: &Value) -> Run {
    let p = app.doc.project().clone();
    let id = clip_of(&p, &a["clip"])?;
    // (Never the clip itself for a number that is no mask's.)
    let of = |mask: &str, window: &str| match (&a[mask], &a[window]) {
        (Value::Null, Value::Null) => Ok(None),
        (m, Value::Null) => {
            m.as_u64().map(|n| Some(Target::Mask(n as usize))).ok_or(format!("\"{mask}\" must be a whole number."))
        }
        (_, w) => w
            .as_u64()
            .and_then(|n| u8::try_from(n).ok())
            .map(|n| Some(Target::Window(n)))
            .ok_or(format!("\"{window}\" must be a whole number.")),
    };
    let (what, target) = (of("mask", "window")?, of("to_mask", "to_window")?);
    if let Some(end) = a["end"].as_str() {
        let e = if end == "stop" { FollowEdit::Stop(id, what) } else { FollowEdit::Bake(id, what) };
        app.run(Command::Follow(e))?;
        return Ok(Did::Said(String::new()));
    }
    let now = splice_model::follow::get_of(p.clip(&id).expect("looked up"), what);
    let of = |k: &str, was: fn(&splice_model::follow::Follow) -> Option<bool>| {
        a[k].as_bool().unwrap_or(now.is_some_and(|f| was(f) == Some(true)))
    };
    let (scale, rotation) = (of("size", |f| f.scale), of("turn", |f| f.rotation));
    if a["to"].is_string() {
        let to = clip_of(&p, &a["to"])?;
        let on = |c: &following::Choice| c.clip == to && target.is_none_or(|t| t == c.target);
        let Some(c) = following::choices(&p, &id).into_iter().find(on) else {
            return Err(format!("{to} has no such track. {}", tracks(&p, &id)));
        };
        let e = FollowEdit::Join { clip: id.clone(), what, to, target: c.target, scale, rotation };
        app.run(Command::Follow(e))?;
    } else if now.is_none() {
        return Err(format!("It follows nothing yet: give \"to\". {}", tracks(&p, &id)));
    } else if a["size"].is_boolean() || a["turn"].is_boolean() {
        app.run(Command::Follow(FollowEdit::Use { clip: id.clone(), what, scale, rotation }))?;
    }
    if a["center"] == true {
        if what.is_some() {
            return Err("Only a clip is put on the thing: a mask is moved with set_effects.".into());
        }
        app.run(Command::Follow(FollowEdit::Centre(id)))?;
    }
    Ok(Did::Said(String::new()))
}

/// The tracks there are, for a refusal.
fn tracks(p: &splice_model::ValidProject, id: &str) -> String {
    let row = |c: &following::Choice| {
        let which = match c.target {
            Target::Mask(n) => format!("to_mask {n}"),
            Target::Window(id) => format!("to_window {id}"),
        };
        format!("{}, {which} “{}”", c.clip, short(&c.name))
    };
    let list: Vec<String> = following::choices(p, id).iter().take(20).map(row).collect();
    match list.is_empty() {
        true => "Nothing on the timeline is tracked: put a mask on the thing and use track_motion first.".into(),
        false => format!("Tracked: {}.", list.join("; ")),
    }
}

/// What `list_media` says of a subclip besides: whose part it is, and which.
pub fn subclip_row(p: &Project, m: &Media, row: &mut Value) {
    if is_subclip(m) {
        let (from, to) = range_of(p, m);
        let of = splice_model::edit::resolve_subclip(p, Some(m)).0.map_or("", |f| f.id.as_str());
        row["subclipOf"] = json!({ "media": of, "from": secs(from), "to": secs(to) });
        if m.subclip_limits == Some(false) {
            row["subclipOf"]["trimsGoPast"] = json!(true);
        }
    }
}

fn set_subclip(app: &mut SpliceApp, a: &Value) -> Run {
    let p = app.doc.project().clone();
    let time = |k: &str| a[k].as_f64().map(|s| Time::from_secs_f64(s).ok_or("That time is too far away.")).transpose();
    let (from, to) = (time("from")?, time("to")?);
    let (name, restrict) = (a["name"].as_str().map(str::to_owned), a["restrict"].as_bool());
    if a["free_clip"].is_string() {
        app.run(Command::Subclip(Do::Free(clip_of(&p, &a["free_clip"])?)))?;
        return Ok(Did::Said(String::new()));
    }
    if a["subclip"].is_string() {
        let id = media_of(&p, &a["subclip"])?.remove(0);
        let was = range_of(&p, p.media_by_id(&id).expect("looked up"));
        let range = (from.is_some() || to.is_some()).then(|| (from.unwrap_or(was.0), to.unwrap_or(was.1)));
        app.run(Command::Subclip(Do::Change(id, SubclipPatch { name, range, restricted: restrict })))?;
        return Ok(Did::Said(String::new()));
    }
    let (of, part) = if a["clip"].is_string() {
        app.shown_by(&clip_of(&p, &a["clip"])?)?
    } else {
        let id = media_of(&p, &a["of"])?.pop().ok_or("Say of what: \"of\" or \"clip\" is missing.")?;
        let length = p.media_by_id(&id).expect("looked up").duration;
        (id, (Time::ZERO, length))
    };
    let range = (from.unwrap_or(part.0), to.unwrap_or(part.1));
    app.run(Command::Subclip(Do::Make(Subclip { of, range, name, bin: None, restricted: restrict != Some(false) })))?;
    let now = app.doc.project();
    let made = now.media.iter().find(|m| p.media_by_id(&m.id).is_none());
    Ok(Did::Said(made.map(|m| format!("The new item: {} “{}”.", m.id, short(&m.name))).unwrap_or_default()))
}
