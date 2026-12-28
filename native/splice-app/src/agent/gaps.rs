//! The tools of what came after the first ones: subclips, what follows a track, and
//! deliverables. Each runs the interface's own commands, as [`super::change`]'s do.

use serde_json::{Value, json};
use splice_model::edit::subclips::{Subclip, SubclipPatch, is_subclip, range_of};
use splice_model::schema::Media;
use splice_model::{Project, Time};

use super::change::short;
use super::schema::{flag, object, seconds, text};
use super::tools::{Did, Kind, Tool, clip_of, media_of, secs, these};
use crate::app::SpliceApp;
use crate::commands::Command;
use crate::subclips::Do;

type Run = Result<Did, String>;

pub fn tools() -> Vec<Tool> {
    let tool = |name, about, schema, run, says| Tool { name, kind: Kind::Change, about, schema, run, says };
    vec![tool(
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
    )]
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
