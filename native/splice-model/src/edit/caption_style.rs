//! How the captions look in the picture (native; the reference has one look and burns none in):
//! the project's `captionStyle`, a whole `titleStyle` (a title without a key looks as it does,
//! so do they) with three keys of its own: which edge the captions stand at, how far from it,
//! and how many characters a line has at most (without the key as many as there is room for).
//! Without it they look as the reference shows them
//! over its monitor. The captions themselves are not changed by it, nor is a file of them.

use serde_json::{Map, Value, json};

use super::commit;
use super::ops::{Ctx, Outcome, ensure_unblocked};
use super::titles::{Rule, STYLE, StyleOf, TitlePatch, check_in, is_motion};
use crate::error::{Code, Result, fail};
use crate::schema::{Caption, Project};
use crate::time::Time;
use crate::valid::ValidProject;

/// The project's key.
pub const CAPTION_STYLE: &str = "captionStyle";
/// The edges captions stand at, as stored.
pub const PLACES: [&str; 2] = ["bottom", "top"];

/// The keys of a caption style that a title does not have, as [`STYLE`]'s.
pub(super) const OWN: [(&str, Rule, &str); 3] = [
    ("captionPlace", Rule::Choice(&PLACES), "a place"),
    // Percent of the frame height; the least is the edge of the action safe area.
    ("captionMargin", Rule::Number(5.0, 45.0, Some(5.0)), "a margin"),
    ("captionChars", Rule::Number(10.0, 100.0, None), "a line length"),
];

/// The keys a caption style takes, each with what may be in it and what it is.
pub fn keys() -> impl Iterator<Item = &'static (&'static str, Rule, &'static str)> {
    STYLE.iter().filter(|k| shared(k.0)).chain(&OWN)
}

/// Whether captions take a title's key: they have a place of their own, and stand still.
fn shared(key: &str) -> bool {
    !is_motion(key) && !matches!(key, "x" | "y" | "lines")
}

fn check(key: &str, v: &Value) -> Result<()> {
    if OWN.iter().any(|o| o.0 == key) {
        return check_in(&OWN, key, v);
    }
    if !shared(key) {
        return fail(Code::InvalidArgument, format!("Captions have no {key:?}."));
    }
    check_in(&STYLE, key, v)
}

/// The look of captions nobody has given one: white in a dark box, as the reference shows them.
pub fn plain() -> Map<String, Value> {
    let look = json!({"fontSize": 5, "shadow": false, "box": true, "boxOpacity": 73, "boxPadding": 1});
    look.as_object().cloned().unwrap_or_default()
}

/// A project's caption style ([`plain`] when it has none), for [`StyleOf::map`].
pub fn caption_style(p: &Project) -> Map<String, Value> {
    p.extra.get(CAPTION_STYLE).and_then(Value::as_object).cloned().unwrap_or_else(plain)
}

/// The colour of the captions on screen: the style's, or without one the first caption's own (an
/// imported one's).
pub fn caption_colour(p: &Project, showing: Option<&Caption>) -> String {
    let own = showing.and_then(|c| c.extra.get("fillColor")).and_then(Value::as_str);
    match own.filter(|c| super::titles::is_hex_colour(c)) {
        Some(own) if !caption_style(p).contains_key("color") => own.to_string(),
        _ => StyleOf::map(&caption_style(p)).colour("color").to_string(),
    }
}

/// The captions on screen at `t`.
pub fn on_screen(p: &Project, t: Time) -> impl Iterator<Item = &Caption> {
    p.captions.iter().flatten().filter(move |c| c.start <= t && t < c.start + c.duration)
}

/// Changes the captions' look (`None`: back to the plain one). A look put on whole
/// ([`TitlePatch::look`]) leaves what is the captions' own. One edit.
pub fn set_caption_style(p: &ValidProject, patch: Option<&TitlePatch>, ctx: Ctx) -> Outcome {
    let mut style = caption_style(p);
    match patch {
        None => style = plain(),
        Some(patch) => {
            let mut values = patch.values();
            if patch.replace {
                values.retain(|(k, _)| shared(k));
                style.retain(|k, _| OWN.iter().any(|o| o.0 == k));
            }
            for (k, v) in values {
                // (Nothing for the length of a line: as long as there is room for.)
                if k == "captionChars" && v.is_null() {
                    style.remove(k);
                    continue;
                }
                check(k, &v)?;
                style.insert(k.into(), v);
            }
        }
    }
    ensure_unblocked(&ctx)?;
    let mut next = p.to_project();
    if style == plain() {
        next.extra.remove(CAPTION_STYLE);
    } else {
        next.extra.insert(CAPTION_STYLE.into(), Value::Object(style));
    }
    commit(p, next, ctx)
}
