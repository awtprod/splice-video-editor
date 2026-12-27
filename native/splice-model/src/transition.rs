//! How a transition looks beyond its type: which way a wipe goes, whether it pushes or slides, how
//! soft its edge is, and what colour a dip goes through.
//!
//! The reference application has one wipe (a hard edge from left to right) and one dip (to black),
//! and refuses a transition it does not know. So every transition here is one of its own, a `wipe`
//! or a `fade`, with a field beside it (`transitionStyle`) that it leaves as it finds it. Length,
//! alignment, unused footage and the sound go by the type: a push is a wipe to all of them.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_with::skip_serializing_none;

use crate::js::{finite, get, has, nullish, plain_object, string};
use crate::schema::{Clip, Extra, Transition};

/// The look of a clip's transition. Its default is the reference's: a hard wipe to the right, a dip
/// to black.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct TransitionStyle {
    /// What a wipe does: `wipe` (absent) uncovers the incoming clip, `push` moves both clips,
    /// `slide` moves the incoming one over the other.
    pub motion: Option<String>,
    /// The way a wipe, push or slide goes: `right` (absent), `left`, `down` or `up`.
    pub direction: Option<String>,
    /// How wide a wipe's soft edge is, percent of the frame's height, 0-100 (absent: 0, hard).
    pub softness: Option<f64>,
    /// The colour a dip goes through, `#rrggbb` (absent: black).
    pub color: Option<String>,
    /// Unknown fields.
    #[serde(flatten)]
    pub extra: Extra,
}

/// What a wipe does.
pub const MOTIONS: [&str; 3] = ["wipe", "push", "slide"];
/// The ways it goes.
pub const DIRECTIONS: [&str; 4] = ["right", "left", "down", "up"];
/// The softest edge, percent of the frame's height.
pub const MAX_SOFTNESS: f64 = 100.0;

/// `#rrggbb` as codes.
pub fn hex(text: &str) -> Option<[u8; 3]> {
    let t = text.strip_prefix('#').filter(|t| t.len() == 6 && t.bytes().all(|b| b.is_ascii_hexdigit()))?;
    let byte = |i: usize| u8::from_str_radix(&t[i..i + 2], 16).ok();
    Some([byte(0)?, byte(2)?, byte(4)?])
}

impl TransitionStyle {
    /// One of [`MOTIONS`].
    pub fn motion(&self) -> &str {
        self.motion.as_deref().unwrap_or(MOTIONS[0])
    }

    /// One of [`DIRECTIONS`].
    pub fn direction(&self) -> &str {
        self.direction.as_deref().unwrap_or(DIRECTIONS[0])
    }

    /// The dip's colour.
    pub fn color(&self) -> [u8; 3] {
        self.color.as_deref().and_then(hex).unwrap_or([0; 3])
    }

    /// The same without what says nothing, and without what a transition of `kind` does not have
    /// (`None`: nothing is left).
    pub fn tidy(mut self, kind: &Transition) -> Option<TransitionStyle> {
        let wipe = *kind == Transition::Wipe;
        self.motion = self.motion.filter(|m| wipe && m != MOTIONS[0]);
        self.direction = self.direction.filter(|d| wipe && d != DIRECTIONS[0]);
        self.softness = self.softness.filter(|s| wipe && self.motion.is_none() && *s != 0.0);
        self.color = self.color.filter(|c| *kind == Transition::Fade && hex(c) != Some([0; 3]));
        (self != TransitionStyle::default()).then_some(self)
    }
}

/// Takes the look off a clip whose transition is gone. (A dip that was cut or trimmed goes on by its
/// own clock, in its colour.)
pub(crate) fn clear(c: &mut Clip) {
    if c.picture_dip.is_none() {
        c.transition_style = None;
    }
}

/// What an exchange report says of the look, for a clip in the reference's form (`None`: it is the
/// one every program has).
pub fn not_carried(clip: &Value) -> Option<String> {
    let style = get(clip, "transitionStyle").filter(|s| plain_object(Some(s)).is_some())?;
    let kind = Transition::parse(string(get(clip, "transition"))?);
    let style = serde_json::from_value::<TransitionStyle>(style.clone()).ok()?;
    // (A field this version does not know says nothing it could name.)
    let style = TransitionStyle { extra: Extra::default(), ..style }.tidy(&kind)?;
    let way = |d: &str| match d {
        "left" => "to the left",
        "down" => "downwards",
        "up" => "upwards",
        _ => "to the right",
    };
    let [r, g, b] = style.color();
    Some(match kind {
        Transition::Fade => {
            format!("its dip through the colour #{r:02x}{g:02x}{b:02x} is not carried: it goes to black.")
        }
        _ => {
            let soft = if style.softness.is_some() { " with a soft edge" } else { "" };
            format!(
                "its {} {}{soft} is not carried: it is treated as a plain wipe.",
                style.motion(),
                way(style.direction())
            )
        }
    })
}

/// Checks a clip's `transitionStyle`.
pub fn validate(style: &Value) -> Result<(), String> {
    if nullish(Some(style)) {
        return Ok(());
    }
    let bad = |m: &str| Err(format!("Invalid transition style: {m}."));
    if plain_object(Some(style)).is_none() {
        return bad("not an object");
    }
    let one_of =
        |name: &str, list: &[&str]| !has(style, name) || string(get(style, name)).is_some_and(|s| list.contains(&s));
    if !one_of("motion", &MOTIONS) {
        return bad("the motion is wipe, push or slide");
    }
    if !one_of("direction", &DIRECTIONS) {
        return bad("the direction is right, left, down or up");
    }
    if has(style, "softness") && !finite(get(style, "softness")).is_some_and(|n| (0.0..=MAX_SOFTNESS).contains(&n)) {
        return bad("softness: use a number from 0 to 100");
    }
    if has(style, "color") && string(get(style, "color")).and_then(hex).is_none() {
        return bad("the color is written #rrggbb");
    }
    Ok(())
}
