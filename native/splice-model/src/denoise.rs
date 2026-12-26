//! A clip's noise reduction.
//!
//! In a field of its own beside the clip's effects (`denoise`), as [`crate::finish`]: the reference
//! application has none and leaves the field as it finds it. It has no keyframes: how noisy a camera
//! was does not change with the time of a clip.
//!
//! What is measured from the clip (`noise`) and what the user asks for (`luma`, `color`) are two
//! things: 100 % takes out what was measured. A clip that is switched on without a measurement gets a
//! usual camera's, until its own is known ([`Editor::clip_noise`](crate::edit::session::Editor::clip_noise)).

use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_with::skip_serializing_none;

use crate::js::{self, array, finite, get, has, nullish, plain_object};
use crate::schema::Extra;

/// Percent of the noise that can be asked to go, at most (as if there were so much of it).
pub const MOST: f64 = 300.0;
/// Frames before and after, at most.
pub const MOST_FRAMES: u8 = 2;
/// Frames before and after when none are said.
pub const FRAMES: u8 = 1;
/// Brightnesses the noise is known at.
pub const LEVELS: usize = 5;

/// Noise reduction. A clip without it has none.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Denoise {
    /// Off, with its settings kept (absent: on).
    pub enabled: Option<bool>,
    /// How much of the noise in the brightness goes, percent, 0-300 (absent: 100).
    pub luma: Option<f64>,
    /// How much of the noise in the colours goes, percent, 0-300 (absent: 100).
    pub color: Option<f64>,
    /// How many frames before and after are looked at too, 0-2 (absent: 1).
    pub frames: Option<f64>,
    /// The noise as measured (absent: a usual camera's).
    pub noise: Option<Noise>,
    /// Unknown fields.
    #[serde(flatten)]
    pub extra: Extra,
}

/// How strong a clip's noise is.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Noise {
    /// The spread of its finest part in the brightness, percent of the signal's range, 0-50.
    pub luma: f64,
    /// How strong the next coarser part is, percent of that, 10-200.
    pub luma_grain: f64,
    /// The same of the colours.
    pub color: f64,
    /// As `luma_grain`, of the colours.
    pub color_grain: f64,
    /// How much stronger it is at five brightnesses, from dark to light, 0.05-20.
    pub levels: [f64; LEVELS],
    /// How many samples wide the pictures were that it was measured on.
    pub width: Option<f64>,
    /// It could not be told well from the picture's detail (absent: it could).
    pub unsure: Option<bool>,
    /// Unknown fields.
    #[serde(flatten)]
    pub extra: Extra,
}

impl Denoise {
    /// Whether it takes anything out.
    pub fn is_on(&self) -> bool {
        self.enabled != Some(false) && self.amounts() != [0.0; 2]
    }

    /// Whether the clip's own noise is still to be measured: it is switched on, and none is known.
    pub fn unmeasured(&self) -> bool {
        self.enabled != Some(false) && self.noise.is_none()
    }

    /// How much of the noise goes, of the brightness and of the colours, 0-3.
    pub fn amounts(&self) -> [f64; 2] {
        [self.luma, self.color].map(|v| v.unwrap_or(100.0).clamp(0.0, MOST) / 100.0)
    }

    /// Frames looked at before and after.
    pub fn each_side(&self) -> u8 {
        self.frames.map_or(FRAMES, |f| f.clamp(0.0, f64::from(MOST_FRAMES)) as u8)
    }
}

/// What an exchange report says of a clip's noise reduction, after the clip's name (`None`: the
/// clip, in the reference's form, has none that shows).
pub fn not_carried(clip: &Value) -> Option<&'static str> {
    let d = get(clip, "denoise").filter(|d| plain_object(Some(d)).is_some())?;
    let d: Denoise = serde_json::from_value(d.clone()).ok()?;
    d.is_on().then_some("its noise reduction is not carried.")
}

/// Checks a clip's `denoise`.
pub fn validate(denoise: &Value) -> Result<(), String> {
    let bad = |m: String| Err(format!("Invalid noise reduction: {m}."));
    if nullish(Some(denoise)) {
        return Ok(());
    }
    if plain_object(Some(denoise)).is_none() {
        return bad("not an object".into());
    }
    if has(denoise, "enabled") && js::boolean(get(denoise, "enabled")).is_none() {
        return bad("enabled must be true or false".into());
    }
    let within = |o: &Value, f: &str, low: f64, high: f64| match finite(get(o, f)) {
        Some(n) if n >= low && n <= high => Ok(()),
        _ => Err(format!(
            "Invalid noise reduction: {f}: use a number from {} to {}.",
            js::number_text(low),
            js::number_text(high)
        )),
    };
    for f in ["luma", "color"] {
        if has(denoise, f) {
            within(denoise, f, 0.0, MOST)?;
        }
    }
    if has(denoise, "frames") && !finite(get(denoise, "frames")).is_some_and(|n| [0.0, 1.0, 2.0].contains(&n)) {
        return bad("frames before and after: 0, 1 or 2".into());
    }
    let Some(noise) = get(denoise, "noise").filter(|n| !n.is_null()) else { return Ok(()) };
    if plain_object(Some(noise)).is_none() {
        return bad("the measured noise is not an object".into());
    }
    for (f, low, high) in
        [("luma", 0.0, 50.0), ("lumaGrain", 10.0, 200.0), ("color", 0.0, 50.0), ("colorGrain", 10.0, 200.0)]
    {
        within(noise, f, low, high)?;
    }
    if has(noise, "width") {
        within(noise, "width", 1.0, 65536.0)?;
    }
    if has(noise, "unsure") && js::boolean(get(noise, "unsure")).is_none() {
        return bad("unsure must be true or false".into());
    }
    let level = |v: &Value| finite(Some(v)).is_some_and(|n| (0.05..=20.0).contains(&n));
    if !array(get(noise, "levels")).is_some_and(|l| l.len() == LEVELS && l.iter().all(level)) {
        return bad(format!("levels: use {LEVELS} numbers from 0.05 to 20"));
    }
    Ok(())
}
