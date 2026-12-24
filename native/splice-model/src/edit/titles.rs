//! Titles as the reference makes and edits them (`engine.js` `addTitle` and `titleTrack`;
//! `inspector.js`'s Title section): a new title is four seconds of "Your title" at the playhead,
//! above every video track (V4 at least), and its fields are the clip's `title` (the text) and
//! its `titleStyle` (typeface, size, colour, anchor, alignment and outline). Its opacity is the
//! clip's own, as on any picture clip.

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
/// The typefaces the inspector offers (`inspector.js`), the default first.
pub const TITLE_FONTS: [&str; 3] = ["DM Sans", "IBM Plex Mono", "DejaVu Sans"];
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

/// A change to a title's fields (`None`: unchanged).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TitlePatch {
    /// The text (several lines; at most [`TITLE_TEXT_LIMIT`] characters).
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
}

/// `#rrggbb`.
pub fn is_hex_colour(s: &str) -> bool {
    s.len() == 7 && s.starts_with('#') && s[1..].chars().all(|c| c.is_ascii_hexdigit())
}

fn check(v: Option<f64>, (lo, hi): (f64, f64), what: &str) -> Result<()> {
    match v {
        Some(x) if !x.is_finite() || x < lo || x > hi => {
            fail(Code::InvalidArgument, format!("Choose {what} from {lo} to {hi}."))
        }
        _ => Ok(()),
    }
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
    if patch.text.as_ref().is_some_and(|t| text_length(t) > TITLE_TEXT_LIMIT) {
        return fail(Code::InvalidArgument, format!("A title has at most {TITLE_TEXT_LIMIT} characters."));
    }
    if patch.font.as_ref().is_some_and(|f| f.trim().is_empty() || f.chars().count() > 100) {
        return fail(Code::InvalidArgument, "Choose a typeface.");
    }
    check(patch.size, TITLE_SIZE, "a size")?;
    check(patch.x, TITLE_ANCHOR, "a horizontal anchor")?;
    check(patch.y, TITLE_ANCHOR, "a vertical position")?;
    check(patch.stroke_width, TITLE_OUTLINE, "an outline")?;
    if patch.align.as_ref().is_some_and(|a| !TITLE_ALIGNS.contains(&a.as_str())) {
        return fail(Code::InvalidArgument, "Align a title left, center or right.");
    }
    if [&patch.color, &patch.stroke_color].into_iter().flatten().any(|c| !is_hex_colour(c)) {
        return fail(Code::InvalidArgument, "Choose a colour as #rrggbb.");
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
        let mut put = |k: &str, v: Option<Value>| {
            if let Some(v) = v {
                style.insert(k.to_string(), v);
            }
        };
        put("fontFamily", patch.font.clone().map(Value::from));
        put("fontSize", patch.size.map(Value::from));
        put("color", patch.color.clone().map(Value::from));
        put("x", patch.x.map(Value::from));
        put("y", patch.y.map(Value::from));
        put("align", patch.align.clone().map(Value::from));
        put("strokeWidth", patch.stroke_width.map(Value::from));
        put("strokeColor", patch.stroke_color.clone().map(Value::from));
        if !style.is_empty() {
            c.title_style = Some(Value::Object(style));
        }
    }
    commit(p, next, ctx)
}
