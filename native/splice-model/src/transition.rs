//! How a transition looks beyond its type: what kind of wipe or dissolve it is (an iris, a clock, a
//! whip pan, ...), which way it goes, how soft its edge is and what border it has, how strong it is,
//! how it eases, and what colour a dip goes through.
//!
//! The reference application has one dissolve, one wipe (a hard edge from left to right) and one dip
//! (to black), and refuses a transition it does not know. So every transition here is one of its
//! own, a `dissolve`, a `wipe` or a `fade`, with a field beside it (`transitionStyle`) that it leaves
//! as it finds it: the nearest there is. Length, alignment, unused footage and the sound go by the
//! type: a push is a wipe to all of them, a whip pan a dissolve.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_with::skip_serializing_none;

use crate::ids::MediaId;
use crate::js::{finite, get, has, nullish, plain_object, string};
use crate::schema::{Clip, Extra, Transition};

/// The look of a clip's transition. Its default is the reference's: a hard wipe to the right, a dip
/// to black.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct TransitionStyle {
    /// What a wipe does, one of [`MOTIONS`] (absent: the first), or a dissolve, one of [`MIXES`]
    /// (absent: a plain one).
    pub motion: Option<String>,
    /// The way it goes, one of [`directions`] (absent: the first).
    pub direction: Option<String>,
    /// How wide a wipe's soft edge is, percent of the frame's height, 0-100 (absent: 0, hard); of a
    /// clock and a picture, percent of the way.
    pub softness: Option<f64>,
    /// A border along a wipe's edge, percent of the frame's height, 0-20 (absent: none).
    pub border: Option<f64>,
    /// The colour a dip goes through, `#rrggbb` (absent: black); a border's (absent: white); a light
    /// leak's (absent: [`LEAK`]).
    pub color: Option<String>,
    /// How much a blur blurs, a zoom enlarges, a whip pan smears and a leak shines, 0-100 (absent:
    /// 50).
    pub amount: Option<f64>,
    /// How it gathers and loses speed: `in`, `out` or `inOut` (absent: neither).
    pub ease: Option<String>,
    /// The picture of a `luma` wipe, a media item: its dark parts change over first.
    pub picture: Option<MediaId>,
    /// Unknown fields.
    #[serde(flatten)]
    pub extra: Extra,
}

/// What a wipe does: `wipe` uncovers the incoming clip, `push` moves both clips, `slide` moves the
/// incoming one over the other; `iris` (round) and `box` open from the middle, `clock` goes round,
/// `luma` goes by the brightness of a picture.
pub const MOTIONS: [&str; 7] = ["wipe", "push", "slide", "iris", "box", "clock", "luma"];
/// What a dissolve does beside mixing: `film` mixes light, `blur` goes out of focus and back, `zoom`
/// flies into the one and out of the other, `whip` pans from one to the other, `leak` lets light in.
pub const MIXES: [&str; 5] = ["film", "blur", "zoom", "whip", "leak"];
/// The ways a straight edge goes, a pan and a leak.
pub const DIRECTIONS: [&str; 4] = ["right", "left", "down", "up"];
/// How it gathers and loses speed.
pub const EASES: [&str; 3] = ["in", "out", "inOut"];
/// The colour of a light leak that has none.
pub const LEAK: [u8; 3] = [0xff, 0x7a, 0x2e];
/// The widest border, percent of the frame's height.
pub const MAX_BORDER: f64 = 20.0;

/// The ways a transition can go, the first unless said (none: it has no direction).
pub fn directions(motion: &str) -> &'static [&'static str] {
    match motion {
        "wipe" | "push" | "slide" | "whip" | "leak" => &DIRECTIONS,
        "iris" | "box" => &["out", "in"],
        "clock" => &["clockwise", "anticlockwise"],
        "luma" => &["dark", "light"],
        _ => &[],
    }
}

/// Whether it is a wipe with an edge between the two clips, which can be soft and have a border.
pub fn has_edge(motion: &str) -> bool {
    matches!(motion, "wipe" | "iris" | "box" | "clock" | "luma")
}
/// The softest edge, percent of the frame's height.
pub const MAX_SOFTNESS: f64 = 100.0;

/// `#rrggbb` as codes.
pub fn hex(text: &str) -> Option<[u8; 3]> {
    let t = text.strip_prefix('#').filter(|t| t.len() == 6 && t.bytes().all(|b| b.is_ascii_hexdigit()))?;
    let byte = |i: usize| u8::from_str_radix(&t[i..i + 2], 16).ok();
    Some([byte(0)?, byte(2)?, byte(4)?])
}

impl TransitionStyle {
    /// What a wipe does, one of [`MOTIONS`]; or one of [`MIXES`].
    pub fn motion(&self) -> &str {
        self.motion.as_deref().unwrap_or(MOTIONS[0])
    }

    /// One of its [`directions`].
    pub fn direction(&self) -> &str {
        let all = directions(self.motion());
        let own = self.direction.as_deref().filter(|d| all.contains(d));
        own.or(all.first().copied()).unwrap_or_default()
    }

    /// The colour of its dip, its border or its light.
    pub fn color(&self) -> [u8; 3] {
        self.color.as_deref().and_then(hex).unwrap_or(match self.motion.as_deref() {
            Some("leak") => LEAK,
            _ if self.border.is_some() => [255; 3],
            _ => [0; 3],
        })
    }

    /// How strong it is, 0-100.
    pub fn amount(&self) -> f64 {
        self.amount.unwrap_or(50.0)
    }

    /// The same without what says nothing, and without what a transition of `kind` does not have
    /// (`None`: nothing is left).
    pub fn tidy(mut self, kind: &Transition) -> Option<TransitionStyle> {
        let (wipe, mix) = (*kind == Transition::Wipe, *kind == Transition::Dissolve);
        let known: &[&str] = match kind {
            Transition::Wipe => &MOTIONS[1..],
            Transition::Dissolve => &MIXES,
            _ => &[],
        };
        self.motion = self.motion.filter(|m| known.contains(&m.as_str()));
        let motion = self.motion().to_string();
        let edge = wipe && has_edge(&motion);
        let ways = if wipe || (mix && self.motion.is_some()) { directions(&motion) } else { &[] };
        self.direction = self.direction.filter(|d| ways.iter().skip(1).any(|w| w == d));
        self.softness = self.softness.filter(|s| edge && *s != 0.0);
        self.border = self.border.filter(|b| edge && *b != 0.0);
        self.amount = self.amount.filter(|a| mix && !matches!(motion.as_str(), "wipe" | "film") && *a != 50.0);
        // (A whip pan has a speed of its own.)
        self.ease = self.ease.filter(|_| (wipe || mix) && motion != "whip");
        self.picture = self.picture.filter(|_| motion == "luma");
        let coloured = *kind == Transition::Fade || self.border.is_some() || motion == "leak";
        let own = self.color.take().filter(|_| coloured);
        let plain = self.color();
        self.color = own.filter(|c| hex(c) != Some(plain));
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
    let way = match style.direction() {
        "right" => " to the right",
        "left" => " to the left",
        "down" => " downwards",
        "up" => " upwards",
        "in" => " closing to the middle",
        "anticlockwise" => " anticlockwise",
        _ => "",
    };
    if kind == Transition::Fade {
        let [r, g, b] = style.color();
        return Some(format!("its dip through the colour #{r:02x}{g:02x}{b:02x} is not carried: it goes to black."));
    }
    let nearest = if kind == Transition::Wipe { "plain wipe" } else { "cross dissolve" };
    let own = style.motion.as_deref();
    let what = match (own, &kind) {
        (Some("iris"), _) => "round iris",
        (Some("box"), _) => "box iris",
        (Some("clock"), _) => "clock wipe",
        (Some("luma"), _) => "wipe by a picture",
        (Some("film"), _) => "film dissolve",
        (Some("blur"), _) => "blur dissolve",
        (Some("zoom"), _) => "zoom",
        (Some("whip"), _) => "whip pan",
        (Some("leak"), _) => "light leak",
        (Some(m), _) => m,
        (None, Transition::Wipe) => "wipe",
        _ => "dissolve",
    };
    let mut with = Vec::new();
    with.extend(style.softness.map(|_| "a soft edge"));
    with.extend(style.border.map(|_| "a border"));
    with.extend(style.ease.as_ref().map(|_| "an ease"));
    let with = if with.is_empty() { String::new() } else { format!(" with {}", with.join(" and ")) };
    let way = if own.is_some() || kind == Transition::Wipe { way } else { "" };
    Some(format!("its {what}{way}{with} is not carried: it is treated as a {nearest}."))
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
    let motions: Vec<&str> = MOTIONS.into_iter().chain(MIXES).collect();
    if !one_of("motion", &motions) {
        return bad(&format!("the motion is one of {}", motions.join(", ")));
    }
    let own = string(get(style, "motion")).unwrap_or(MOTIONS[0]);
    if !one_of("direction", directions(own)) {
        return match directions(own) {
            [] => bad(&format!("the motion {own} has no direction")),
            ways => bad(&format!("the direction of the motion {own} is one of {}", ways.join(", "))),
        };
    }
    for (name, most) in [("softness", MAX_SOFTNESS), ("border", MAX_BORDER), ("amount", 100.0)] {
        if has(style, name) && !finite(get(style, name)).is_some_and(|n| (0.0..=most).contains(&n)) {
            return bad(&format!("{name}: use a number from 0 to {most}"));
        }
    }
    if !one_of("ease", &EASES) {
        return bad("the ease is in, out or inOut");
    }
    if has(style, "picture") && !string(get(style, "picture")).is_some_and(|p| !p.is_empty()) {
        return bad("the picture is a media item");
    }
    if has(style, "color") && string(get(style, "color")).and_then(hex).is_none() {
        return bad("the color is written #rrggbb");
    }
    Ok(())
}
