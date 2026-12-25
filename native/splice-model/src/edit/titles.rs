//! Titles as the reference makes and edits them (`engine.js` `addTitle` and `titleTrack`;
//! `inspector.js`'s Title section): a new title is four seconds of "Your title" at the playhead,
//! above every video track (V4 at least), and its fields are the clip's `title` (the text) and
//! its `titleStyle`. The reference has a typeface, size, colour, anchor, alignment and outline;
//! native adds the weight and slant, spacing, the shadow's settings and a box behind the text
//! ([`STYLE`]: every key, its range and what a title without it looks like). Its position, scale,
//! rotation, opacity, colour and effects are the clip's own, as on any picture clip.

use std::sync::Arc;

use serde_json::{Map, Value, json};

use super::commit;
use super::ops::{Ctx, Outcome, ensure_unblocked};
use super::project_ops::MAX_TRACK_COUNT;
use crate::error::{Code, Result, fail};
use crate::ids::ClipId;
use crate::schema::{Clip, ClipKind, TrackRef};
use crate::time::Time;
use crate::valid::ValidProject;
use crate::validate::text_length;

/// A new title's length, seconds (`addTitle`).
pub const TITLE_SECONDS: f64 = 4.0;
/// The longest title text, in UTF-16 units (the reference's `maxlength`).
pub const TITLE_TEXT_LIMIT: usize = 500;
/// The longest text of a title that rolls or crawls, in bytes.
pub const ROLL_TEXT_LIMIT: usize = 64 << 10;
/// Its most lines.
pub const ROLL_LINES: usize = 2000;
/// How a title moves, as stored (`motion`): not at all, up, or to the left or right.
pub const MOTIONS: [&str; 4] = ["none", "roll", "crawlLeft", "crawlRight"];
/// The most lines of a title that stands still, and with a style of their own ([`LineStyle`]).
pub const TITLE_LINES: usize = 20;
/// A line's size, percent of the title's.
pub const LINE_SIZE: (f64, f64) = (25.0, 400.0);
/// The longest name of a field, in characters.
pub const FIELD_NAME: usize = 40;
/// What a heading in a roll begins with.
pub const ROLL_HEADING: &str = "# ";
/// The typefaces every copy of Splice has (they come with it), the default first.
pub const TITLE_FONTS: [&str; 2] = ["DM Sans", "IBM Plex Mono"];
/// The alignments, as stored.
pub const TITLE_ALIGNS: [&str; 3] = ["left", "center", "right"];
/// The size's range, percent of the frame height (`inspector.js`).
pub const TITLE_SIZE: (f64, f64) = (2.0, 100.0);
/// The anchor's range, percent of the frame.
pub const TITLE_ANCHOR: (f64, f64) = (0.0, 100.0);
/// The outline's range, pixels.
pub const TITLE_OUTLINE: (f64, f64) = (0.0, 8.0);

/// The track a new title goes on (`titleTrack`): above every video clip, V4 at least, V64 at
/// most. Native also steps over a picture clip already there at that time (the reference would
/// overlap it), up to V64.
pub fn title_track(p: &ValidProject, start: Time, end: Time) -> Option<TrackRef> {
    let above = p
        .clips
        .iter()
        .filter(|c| c.kind == ClipKind::Video)
        .map(|c| u32::from(c.track.index()) + 1)
        .max()
        .unwrap_or(0)
        .clamp(4, MAX_TRACK_COUNT);
    (above..=MAX_TRACK_COUNT).find_map(|n| {
        let t = TrackRef::video(i64::from(n))?;
        let taken =
            p.clips.iter().any(|c| c.kind != ClipKind::Audio && c.track == t && c.start < end && c.end() > start);
        (!taken).then_some(t)
    })
}

/// A new title, `id`, at `at` (on the frame grid): four seconds of "Your title" on
/// [`title_track`]. One edit.
pub fn add_title(p: &ValidProject, id: ClipId, at: Time, ctx: Ctx) -> Outcome {
    ensure_unblocked(&ctx)?;
    let rate = p.frame_rate;
    let start = rate.frames(rate.frame_round(at).max(0));
    let duration = rate.frames((TITLE_SECONDS * rate.as_f64()).round().max(1.0) as i64);
    let Some(track) = title_track(p, start, start + duration) else {
        return fail(Code::Refused, "No free video track for a title at this point.");
    };
    if p.track_locked(&ClipKind::Title, track) {
        return fail(Code::TrackLocked, "Unlock the title track before editing.");
    }
    let clip: Clip = serde_json::from_value(json!({
        "id": id, "mediaId": null, "type": "title", "track": track, "start": start,
        "duration": duration, "in": Time::ZERO, "title": "Your title",
        "color": {"brightness": 100, "contrast": 100, "saturation": 100},
        "volume": 100, "transition": "none"
    }))
    .map_err(|e| crate::error::ModelError::new(Code::Refused, e.to_string()))?;
    let mut next = p.to_project();
    next.clips.push(Arc::new(clip));
    commit(p, next, ctx)
}

/// What a key of `titleStyle` holds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Rule {
    /// A number in a range, and the one a title without the key has (`None`: the reference's
    /// fixed look, which no number of this key's unit is exactly).
    Number(f64, f64, Option<f64>),
    /// `#rrggbb`.
    Colour(&'static str),
    /// On or off.
    Flag(bool),
    /// One of these, the first unless said otherwise.
    Choice(&'static [&'static str]),
    /// A font family's name.
    Family,
    /// The lines' own sizes, weights and fields ([`LineStyle`]).
    Lines,
}

/// A line of a title with its own size and weight (an entry of `lines`; every line after the
/// last entry is as the last). One with a name is a field of the title, filled in under it.
#[derive(Clone, Debug, PartialEq)]
pub struct LineStyle {
    /// The field's name, or nothing.
    pub name: String,
    /// Percent of the title's size.
    pub size: f64,
    /// Its weight (`None`: the title's).
    pub weight: Option<f64>,
}

impl Default for LineStyle {
    fn default() -> Self {
        LineStyle { name: String::new(), size: 100.0, weight: None }
    }
}

impl LineStyle {
    /// An entry as it is stored: what says nothing is left out.
    fn store(&self) -> Value {
        let mut o = Map::new();
        if !self.name.is_empty() {
            o.insert("name".into(), self.name.as_str().into());
        }
        if self.size != 100.0 {
            o.insert("size".into(), self.size.into());
        }
        if let Some(w) = self.weight {
            o.insert("weight".into(), w.into());
        }
        Value::Object(o)
    }

    /// What an entry says, or the nearest there is.
    fn read(v: &Value) -> LineStyle {
        let number = |k: &str, (lo, hi): (f64, f64)| {
            v.get(k).and_then(Value::as_f64).filter(|n| n.is_finite()).map(|n| n.clamp(lo, hi))
        };
        let name = v.get("name").and_then(Value::as_str).unwrap_or("");
        let name: String = name.trim().chars().filter(|c| !c.is_control()).take(FIELD_NAME).collect();
        LineStyle {
            name: name.trim_end().into(),
            size: number("size", LINE_SIZE).unwrap_or(100.0),
            weight: number("weight", WEIGHTS),
        }
    }
}

/// A font's weights.
const WEIGHTS: (f64, f64) = (1.0, 1000.0);

/// What `lines` holds for these lines.
pub fn lines_value(lines: &[LineStyle]) -> Value {
    lines.iter().map(LineStyle::store).collect()
}

/// Every key of `titleStyle` Splice draws, what it holds, and what to call it.
///
/// Sizes and distances are percent of the frame height, so a title keeps its look in a sequence
/// of another size; the outline is the reference's (180ths of it).
pub const STYLE: [(&str, Rule, &str); 32] = [
    ("fontFamily", Rule::Family, "a typeface"),
    ("fontWeight", Rule::Number(1.0, 1000.0, Some(400.0)), "a weight"),
    ("fontStyle", Rule::Choice(&["normal", "italic"]), "a slant"),
    ("fontSize", Rule::Number(TITLE_SIZE.0, TITLE_SIZE.1, Some(8.0)), "a size"),
    ("color", Rule::Colour("#ffffff"), "a colour"),
    ("x", Rule::Number(TITLE_ANCHOR.0, TITLE_ANCHOR.1, Some(50.0)), "a horizontal anchor"),
    ("y", Rule::Number(TITLE_ANCHOR.0, TITLE_ANCHOR.1, Some(78.0)), "a vertical position"),
    ("align", Rule::Choice(&["center", "left", "right"]), "an alignment"),
    // Percent of the type size.
    ("letterSpacing", Rule::Number(-20.0, 200.0, Some(0.0)), "a letter spacing"),
    ("lineSpacing", Rule::Number(50.0, 400.0, Some(120.0)), "a line spacing"),
    ("strokeWidth", Rule::Number(TITLE_OUTLINE.0, TITLE_OUTLINE.1, Some(0.0)), "an outline"),
    ("strokeColor", Rule::Colour("#000000"), "an outline colour"),
    ("shadow", Rule::Flag(true), "a shadow"),
    ("shadowColor", Rule::Colour("#000000"), "a shadow colour"),
    // Without them, 3 pixels right and down at any size, as the reference draws it.
    ("shadowX", Rule::Number(-20.0, 20.0, None), "a shadow offset"),
    ("shadowY", Rule::Number(-20.0, 20.0, None), "a shadow offset"),
    ("shadowBlur", Rule::Number(0.0, 20.0, Some(0.0)), "a shadow softness"),
    ("shadowOpacity", Rule::Number(0.0, 100.0, Some(100.0)), "a shadow opacity"),
    ("box", Rule::Flag(false), "a box"),
    ("boxColor", Rule::Colour("#000000"), "a box colour"),
    ("boxOpacity", Rule::Number(0.0, 100.0, Some(60.0)), "a box opacity"),
    ("boxPadding", Rule::Number(0.0, 20.0, Some(2.0)), "a box padding"),
    ("boxRadius", Rule::Number(0.0, 20.0, Some(0.0)), "a corner radius"),
    ("lines", Rule::Lines, "line sizes and weights"),
    // A credit roll or a crawl, over the clip's length: from off the frame to off it unless it
    // starts or ends on the frame.
    ("motion", Rule::Choice(&MOTIONS), "a roll or crawl"),
    ("motionStart", Rule::Flag(false), "a start on the frame"),
    ("motionEnd", Rule::Flag(false), "an end on the frame"),
    // Seconds: at rest at the end, and to get up to speed or come to rest on the frame.
    ("motionHold", Rule::Number(0.0, 600.0, Some(0.0)), "a hold"),
    ("motionEase", Rule::Number(0.0, 60.0, Some(0.0)), "an ease"),
    // A roll's two columns: the gap between them, percent of the frame width.
    ("motionGap", Rule::Number(0.0, 50.0, Some(4.0)), "a column gap"),
    // Its headings (a line that begins with "# "): percent of the type size, and their weight.
    ("motionHeadSize", Rule::Number(25.0, 400.0, Some(130.0)), "a heading size"),
    ("motionHeadWeight", Rule::Number(1.0, 1000.0, Some(700.0)), "a heading weight"),
];

/// Whether a key says how a title moves and not how it looks: a look put on it leaves them.
pub fn is_motion(key: &str) -> bool {
    key.starts_with("motion")
}

/// Why a text cannot be a title's that moves (`moves`) or stands still.
fn check_text(text: &str, moves: bool) -> Result<()> {
    if !moves && text_length(text) > TITLE_TEXT_LIMIT {
        return fail(Code::InvalidArgument, format!("A title has at most {TITLE_TEXT_LIMIT} characters."));
    }
    if moves && (text.len() > ROLL_TEXT_LIMIT || text.split('\n').count() > ROLL_LINES) {
        let kib = ROLL_TEXT_LIMIT >> 10;
        return fail(
            Code::InvalidArgument,
            format!("A roll or crawl has at most {ROLL_LINES} lines and {kib} KB of text."),
        );
    }
    Ok(())
}

/// The first line of a title that has any text, without a heading's mark: what stands for the
/// whole of it where there is one line.
pub fn first_line<'a>(text: &'a str, style: StyleOf<'_>) -> Option<&'a str> {
    let line = text.lines().find(|l| !l.trim().is_empty())?.trim();
    Some(line.strip_prefix(ROLL_HEADING).filter(|_| style.choice("motion") == "roll").unwrap_or(line))
}

/// What reports call a title that rolls or crawls, which can be hours of credits (`None`: it
/// stands still, and they name it by its text as the reference does).
pub fn roll_name(text: &str, style: Option<&Value>) -> Option<String> {
    const NAME: usize = 60;
    let style = StyleOf(style.and_then(Value::as_object));
    if style.choice("motion") == MOTIONS[0] {
        return None;
    }
    let line = first_line(text, style).unwrap_or("").replace('\t', " ");
    Some(match line.char_indices().nth(NAME) {
        Some((at, _)) => format!("{}…", line[..at].trim_end()),
        None => line,
    })
}

/// What a key holds (`None`: not one Splice draws).
pub fn rule(key: &str) -> Option<Rule> {
    STYLE.iter().chain(&super::caption_style::OWN).find(|s| s.0 == key).map(|s| s.1)
}

/// A title's `titleStyle` as Splice reads it: a value that is missing, of the wrong kind or not
/// one of the choices is what a title without it has, a number out of range the nearest in it.
#[derive(Clone, Copy, Debug, Default)]
pub struct StyleOf<'a>(Option<&'a Map<String, Value>>);

impl<'a> StyleOf<'a> {
    /// A title clip's style.
    pub fn clip(clip: &'a Clip) -> StyleOf<'a> {
        StyleOf(clip.title_style.as_ref().and_then(Value::as_object))
    }

    /// A stored style, such as a preset's.
    pub fn map(style: &'a Map<String, Value>) -> StyleOf<'a> {
        StyleOf(Some(style))
    }

    fn get(self, key: &str) -> Option<&'a Value> {
        self.0.and_then(|s| s.get(key))
    }

    /// A number (`None`: absent, and the look without it is not a number of this unit).
    pub fn number_or_none(self, key: &str) -> Option<f64> {
        let Some(Rule::Number(lo, hi, default)) = rule(key) else { return None };
        self.get(key).and_then(Value::as_f64).filter(|v| v.is_finite()).map(|v| v.clamp(lo, hi)).or(default)
    }

    /// A number, or 0 where [`StyleOf::number_or_none`] has none.
    pub fn number(self, key: &str) -> f64 {
        self.number_or_none(key).unwrap_or(0.0)
    }

    /// A switch.
    pub fn flag(self, key: &str) -> bool {
        let default = matches!(rule(key), Some(Rule::Flag(true)));
        self.get(key).and_then(Value::as_bool).unwrap_or(default)
    }

    /// `#rrggbb`.
    pub fn colour(self, key: &str) -> &'a str {
        let default = match rule(key) {
            Some(Rule::Colour(c)) => c,
            _ => "#000000",
        };
        self.get(key).and_then(Value::as_str).filter(|c| is_hex_colour(c)).unwrap_or(default)
    }

    /// One of a key's words.
    pub fn choice(self, key: &str) -> &'a str {
        let Some(Rule::Choice(of)) = rule(key) else { return "" };
        self.get(key).and_then(Value::as_str).filter(|c| of.contains(c)).unwrap_or(of[0])
    }

    /// Its lines' own styles (none: every line is as the title).
    pub fn lines(self) -> Vec<LineStyle> {
        let list = self.get("lines").and_then(Value::as_array).map_or(&[][..], Vec::as_slice);
        list.iter().take(TITLE_LINES).map(LineStyle::read).collect()
    }

    /// The font family's name.
    pub fn family(self) -> &'a str {
        self.get("fontFamily").and_then(Value::as_str).filter(|f| !f.trim().is_empty()).unwrap_or(TITLE_FONTS[0])
    }
}

/// Refuses a value a `titleStyle` key does not take, and a key Splice does not draw.
fn check_value(key: &str, v: &Value) -> Result<()> {
    check_in(&STYLE, key, v)
}

/// [`check_value`] for the keys `of`.
pub(super) fn check_in(of: &[(&str, Rule, &str)], key: &str, v: &Value) -> Result<()> {
    let Some((_, rule, what)) = of.iter().find(|s| s.0 == key) else {
        return fail(Code::InvalidArgument, format!("A title has no {key:?}."));
    };
    let good = match rule {
        Rule::Number(lo, hi, _) => {
            if !v.as_f64().is_some_and(|x| x.is_finite() && x >= *lo && x <= *hi) {
                return fail(Code::InvalidArgument, format!("Choose {what} from {lo} to {hi}."));
            }
            true
        }
        Rule::Colour(_) => {
            if !v.as_str().is_some_and(is_hex_colour) {
                return fail(Code::InvalidArgument, "Choose a colour as #rrggbb.");
            }
            true
        }
        Rule::Flag(_) => v.is_boolean(),
        Rule::Choice(of) => v.as_str().is_some_and(|c| of.contains(&c)),
        Rule::Family => v.as_str().is_some_and(|f| !f.trim().is_empty() && f.chars().count() <= 100),
        // (As it would be stored: no value out of range, no other key.)
        Rule::Lines => v
            .as_array()
            .is_some_and(|l| l.len() <= TITLE_LINES && l.iter().all(|e| same_entry(e, &LineStyle::read(e).store()))),
    };
    if good { Ok(()) } else { fail(Code::InvalidArgument, format!("Choose {what}.")) }
}

/// Whether an entry of `lines` says no more than `read`, what was understood of it.
fn same_entry(e: &Value, read: &Value) -> bool {
    e.as_object().is_some_and(|e| {
        e.iter().all(|(k, v)| match k.as_str() {
            "name" => v.as_str() == Some(read["name"].as_str().unwrap_or("")),
            "size" => v.as_f64() == Some(read["size"].as_f64().unwrap_or(100.0)),
            "weight" => v.is_number() && v.as_f64() == read["weight"].as_f64(),
            _ => false,
        })
    })
}

/// The part of `style` that is a title's look and holds good values (a look read from a file).
pub fn clean_style(style: &Map<String, Value>) -> Map<String, Value> {
    style.iter().filter(|(k, v)| check_value(k, v).is_ok()).map(|(k, v)| (k.clone(), v.clone())).collect()
}

/// What a style shows that a program or file which knows only the keys `carried` leaves out, to
/// name in a note: nothing for keys that say what a title without them has, or that belong to a
/// shadow or box that is off.
pub fn left_out(style: &Map<String, Value>, carried: &[&str]) -> Vec<&'static str> {
    let of = StyleOf::map(style);
    let mut out: Vec<&'static str> = Vec::new();
    for (key, rule, what) in STYLE {
        let shown = match rule {
            Rule::Number(_, _, default) => of.number_or_none(key) != default,
            Rule::Colour(default) => !of.colour(key).eq_ignore_ascii_case(default),
            Rule::Flag(default) => of.flag(key) != default,
            Rule::Choice(words) => of.choice(key) != words[0],
            Rule::Family => of.family() != TITLE_FONTS[0],
            Rule::Lines => of.lines().iter().any(|l| l.size != 100.0 || l.weight.is_some()),
        };
        let part = |of_: &str| key.starts_with(of_) && key != of_;
        let idle = part("motion")
            || (key == "lines" && of.choice("motion") != MOTIONS[0])
            || (part("shadow") && !of.flag("shadow"))
            || (part("box") && !of.flag("box"))
            || (key == "strokeColor" && of.number("strokeWidth") == 0.0);
        if shown && !idle && !carried.contains(&key) && !out.contains(&what) {
            out.push(what);
        }
    }
    out
}

/// A change to a title's fields (`None`: unchanged).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TitlePatch {
    /// The text (several lines; at most [`TITLE_TEXT_LIMIT`] characters, or [`ROLL_TEXT_LIMIT`]
    /// bytes and [`ROLL_LINES`] lines when it moves).
    pub text: Option<String>,
    /// `fontFamily`.
    pub font: Option<String>,
    /// `fontSize`, percent of the frame height.
    pub size: Option<f64>,
    /// `color`, `#rrggbb`.
    pub color: Option<String>,
    /// `x`: the horizontal anchor, percent of the frame width.
    pub x: Option<f64>,
    /// `y`: the vertical centre of the lines, percent of the frame height.
    pub y: Option<f64>,
    /// `align`: left, center or right.
    pub align: Option<String>,
    /// `strokeWidth`, pixels.
    pub stroke_width: Option<f64>,
    /// `strokeColor`, `#rrggbb`.
    pub stroke_color: Option<String>,
    /// Any other keys of [`STYLE`], and their values.
    pub more: Vec<(&'static str, Value)>,
    /// Every key the style has that this change does not set goes first (a saved look is put on
    /// whole, not over the last one).
    pub replace: bool,
}

impl TitlePatch {
    /// One key of [`STYLE`].
    pub fn one(key: &'static str, value: impl Into<Value>) -> TitlePatch {
        TitlePatch { more: vec![(key, value.into())], ..Default::default() }
    }

    /// A whole look: `style`'s good values, and nothing of the look before it.
    pub fn look(style: &Map<String, Value>) -> TitlePatch {
        let more = STYLE.iter().filter(|(k, ..)| !is_motion(k));
        let more = more.filter_map(|(k, ..)| style.get(*k).map(|v| (*k, v.clone())));
        let more = more.filter(|(k, v)| check_value(k, v).is_ok()).collect();
        TitlePatch { more, replace: true, ..Default::default() }
    }

    /// The style keys it sets.
    pub(super) fn values(&self) -> Vec<(&'static str, Value)> {
        let text = |v: &Option<String>| v.clone().map(Value::from);
        let number = |v: Option<f64>| v.map(Value::from);
        let named = [
            ("fontFamily", text(&self.font)),
            ("fontSize", number(self.size)),
            ("color", text(&self.color)),
            ("x", number(self.x)),
            ("y", number(self.y)),
            ("align", text(&self.align)),
            ("strokeWidth", number(self.stroke_width)),
            ("strokeColor", text(&self.stroke_color)),
        ];
        named.into_iter().filter_map(|(k, v)| Some((k, v?))).chain(self.more.iter().cloned()).collect()
    }
}

/// `#rrggbb`.
pub fn is_hex_colour(s: &str) -> bool {
    s.len() == 7 && s.starts_with('#') && s[1..].chars().all(|c| c.is_ascii_hexdigit())
}

/// Sets title `id`'s fields: the text is the clip's `title`, the rest are its `titleStyle`'s
/// keys (others there are kept). Anything but a title, a locked track, or a value out of range
/// is refused. One edit.
pub fn set_title(p: &ValidProject, id: &str, patch: &TitlePatch, ctx: Ctx) -> Outcome {
    let Some(clip) = p.clip(id) else { return Ok(None) };
    if clip.kind != ClipKind::Title {
        return fail(Code::InvalidArgument, "Only a title has title text and style.");
    }
    if p.track_locked(&clip.kind, clip.track) {
        return fail(Code::TrackLocked, "Unlock the title track before editing.");
    }
    let values = patch.values();
    for (k, v) in &values {
        check_value(k, v)?;
    }
    let moved = values.iter().rev().find(|(k, _)| *k == "motion").and_then(|(_, v)| v.as_str());
    let moves = moved.unwrap_or(StyleOf::clip(clip).choice("motion")) != MOTIONS[0];
    if patch.text.is_some() || moved.is_some() {
        check_text(patch.text.as_deref().or(clip.title.as_deref()).unwrap_or(""), moves)?;
    }
    ensure_unblocked(&ctx)?;
    let mut next = p.to_project();
    let i = next.clips.position(id).expect("found above");
    {
        let mut c = next.clips.make_mut(i);
        if let Some(t) = &patch.text {
            c.title = Some(t.replace('\r', ""));
        }
        let mut style: Map<String, Value> =
            c.title_style.as_ref().and_then(|v| v.as_object()).cloned().unwrap_or_default();
        if patch.replace {
            // (Keys Splice does not draw, another program's, stay, and how it moves.)
            style.retain(|k, _| rule(k).is_none() || is_motion(k));
        }
        let set = !values.is_empty();
        style.extend(values.into_iter().map(|(k, v)| (k.to_string(), v)));
        // (No lines of their own are no key.)
        style.retain(|k, v| k != "lines" || v.as_array().is_none_or(|l| !l.is_empty()));
        if !style.is_empty() || patch.replace || set {
            c.title_style = (!style.is_empty()).then_some(Value::Object(style));
        }
    }
    commit(p, next, ctx)
}
