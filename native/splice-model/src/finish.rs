//! A clip's blur, sharpening and film grain.
//!
//! The reference application has none, and refuses an effect or a keyframe it does not know. They
//! are therefore in a field of their own beside the clip's effects (`finish`), which it leaves as
//! it finds it. Their keyframes are the clip's, beside its others, named `finish.<part>.<field>`:
//! splitting, trimming, changing the speed and pasting treat them like the rest. In the
//! reference's form they are in `finish.keyframes` ([`crate::migrate`]).
//!
//! Every size is a percentage of the picture's height, so that a clip looks the same in HD, in
//! UHD, from a proxy and on a reduced monitor.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_with::skip_serializing_none;

use crate::js::{self, array, finite, get, has, nullish, plain_object, string};
use crate::schema::{Clip, Extra, Keyframes};
use crate::validate::features;

/// What a keyframe list's name begins with.
pub const PREFIX: &str = "finish.";
/// Where a project in the reference's form keeps the keyframes, in `finish`.
pub const REFERENCE_KEYS: &str = "keyframes";
/// Keyframes of one value (as the effects').
const MAX_KEYS: usize = 100;

/// Blur, sharpening and grain.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Finish {
    /// Blur of the whole picture.
    pub blur: Option<Blur>,
    /// Sharpening.
    pub sharpen: Option<Sharpen>,
    /// Film grain.
    pub grain: Option<Grain>,
    /// Unknown fields.
    #[serde(flatten)]
    pub extra: Extra,
}

/// A soft blur.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Blur {
    /// How far it reaches, percent of the picture's height, 0-25 (its standard deviation).
    pub amount: Option<f64>,
    /// `both` (absent), `across` or `up`.
    pub direction: Option<String>,
    /// Unknown fields.
    #[serde(flatten)]
    pub extra: Extra,
}

/// Which ways a blur goes.
pub const DIRECTIONS: [&str; 3] = ["both", "across", "up"];

/// Sharpening: what is lighter or darker than its surroundings becomes more so.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Sharpen {
    /// Percent of the difference that is added, 0-500.
    pub amount: Option<f64>,
    /// How large the surroundings are, percent of the picture's height, 0.02-2.
    pub radius: Option<f64>,
    /// Differences up to this are left alone (noise), percent, 0-25.
    pub threshold: Option<f64>,
    /// Unknown fields.
    #[serde(flatten)]
    pub extra: Extra,
}

/// Film grain, new on every frame.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Grain {
    /// 0-100.
    pub amount: Option<f64>,
    /// The size of a grain, percent of the picture's height, 0.05-2.
    pub size: Option<f64>,
    /// Grain in every colour by itself, not only in the brightness (absent: no).
    pub color: Option<bool>,
    /// Which grain: with the clip and the frame it is all that the grain is made from. A whole
    /// number up to 4,294,967,295 (absent: 0).
    pub seed: Option<f64>,
    /// Unknown fields.
    #[serde(flatten)]
    pub extra: Extra,
}

/// The values that can be keyframed: (name, low, high, default). The names are the keyframe
/// lists', without [`PREFIX`].
pub const FIELDS: [(&str, f64, f64, f64); 6] = [
    ("blur.amount", 0.0, 25.0, 0.0),
    ("sharpen.amount", 0.0, 500.0, 0.0),
    ("sharpen.radius", 0.02, 2.0, 0.1),
    ("sharpen.threshold", 0.0, 25.0, 1.0),
    ("grain.amount", 0.0, 100.0, 0.0),
    ("grain.size", 0.05, 2.0, 0.15),
];

/// The parts, each reset by itself.
pub const PARTS: [&str; 3] = ["blur", "sharpen", "grain"];

/// The field a keyframe list's name says (`None`: not one of these).
pub fn parse_key(name: &str) -> Option<&'static str> {
    let name = name.strip_prefix(PREFIX)?;
    FIELDS.iter().find(|f| f.0 == name).map(|f| f.0)
}

/// The bounds and default of a keyframable field.
pub fn field(name: &str) -> Option<(f64, f64, f64)> {
    FIELDS.iter().find(|f| f.0 == name).map(|f| (f.1, f.2, f.3))
}

impl Finish {
    /// A field's own value (`None`: absent).
    pub fn value(&self, field: &str) -> Option<f64> {
        let mut f = self.clone();
        *f.slot(field)?
    }

    /// Sets a field (`None`: its default).
    pub fn set(&mut self, field: &str, value: Option<f64>) {
        if let Some(f) = self.slot(field) {
            *f = value;
        }
        self.tidy();
    }

    fn slot(&mut self, field: &str) -> Option<&mut Option<f64>> {
        let (part, name) = field.split_once('.')?;
        Some(match (part, name) {
            ("blur", "amount") => &mut self.blur.get_or_insert_with(Default::default).amount,
            ("sharpen", "amount") => &mut self.sharpen.get_or_insert_with(Default::default).amount,
            ("sharpen", "radius") => &mut self.sharpen.get_or_insert_with(Default::default).radius,
            ("sharpen", "threshold") => &mut self.sharpen.get_or_insert_with(Default::default).threshold,
            ("grain", "amount") => &mut self.grain.get_or_insert_with(Default::default).amount,
            ("grain", "size") => &mut self.grain.get_or_insert_with(Default::default).size,
            _ => return None,
        })
    }

    /// A part with nothing in it is no part.
    fn tidy(&mut self) {
        self.blur = self.blur.take().filter(|p| *p != Blur::default());
        self.sharpen = self.sharpen.take().filter(|p| *p != Sharpen::default());
        self.grain = self.grain.take().filter(|p| *p != Grain::default());
    }
}

/// Changes a clip's finish; one with nothing in it is none.
pub fn edit<R>(c: &mut Clip, change: impl FnOnce(&mut Finish) -> R) -> R {
    let mut f = c.finish.take().unwrap_or_default();
    let r = change(&mut f);
    f.tidy();
    c.finish = (f != Finish::default()).then_some(f);
    r
}

/// Takes one of [`PARTS`] off a clip, with its keyframes.
pub fn remove(c: &mut Clip, part: &str) {
    edit(c, |f| match part {
        "blur" => f.blur = None,
        "sharpen" => f.sharpen = None,
        "grain" => f.grain = None,
        _ => {}
    });
    if let Some(k) = c.keyframes.as_mut() {
        k.retain(|n, _| parse_key(n).is_none_or(|f| f.split('.').next() != Some(part)));
        if k.is_empty() {
            c.keyframes = None;
        }
    }
}

/// Whether a clip has keyframes of `part`.
pub fn is_keyed(k: Option<&Keyframes>, part: &str) -> bool {
    k.into_iter()
        .flatten()
        .any(|(n, l)| !l.is_empty() && parse_key(n).is_some_and(|f| f.split('.').next() == Some(part)))
}

/// What an exchange report says of a clip's blur, sharpening and grain, after the clip's name
/// (`None`: the clip, in the reference's form, has none that show).
pub fn not_carried(clip: &Value) -> Option<String> {
    let finish = get(clip, "finish").filter(|f| plain_object(Some(f)).is_some())?;
    let keys = get(finish, REFERENCE_KEYS).and_then(|k| plain_object(Some(k)));
    let used: Vec<&str> = [("blur", "blur"), ("sharpen", "sharpening"), ("grain", "grain")]
        .into_iter()
        .filter(|(part, _)| {
            let own = get(finish, part).and_then(|p| finite(get(p, "amount"))).is_some_and(|n| n > 0.0);
            let name = format!("{PREFIX}{part}.amount");
            own || keys.and_then(|k| array(k.get(&name))).is_some_and(|l| !l.is_empty())
        })
        .map(|(_, word)| word)
        .collect();
    let (last, first) = used.split_last()?;
    let words = if first.is_empty() { (*last).to_string() } else { format!("{} and {last}", first.join(", ")) };
    Some(format!("its {words} {} not carried.", if first.is_empty() { "is" } else { "are" }))
}

// ------------------------------------------------------------------ validation

/// Checks a clip's `finish` in the reference's form, its keyframes with it.
pub fn validate(finish: &Value) -> Result<(), String> {
    if nullish(Some(finish)) {
        return Ok(());
    }
    if plain_object(Some(finish)).is_none() {
        return Err("Invalid blur, sharpening and grain: not an object.".into());
    }
    for (part, word) in [("blur", "blur"), ("sharpen", "sharpening"), ("grain", "grain")] {
        let bad = |m: String| Err(format!("Invalid {word}: {m}."));
        let Some(p) = get(finish, part).filter(|p| !p.is_null()) else { continue };
        if plain_object(Some(p)).is_none() {
            return bad("not an object".into());
        }
        for (field, low, high, _) in FIELDS {
            let Some(name) = field.strip_prefix(part).and_then(|n| n.strip_prefix('.')) else { continue };
            if has(p, name) && !finite(get(p, name)).is_some_and(|n| n >= low && n <= high) {
                return bad(format!("{name}: use a number from {} to {}", js::number_text(low), js::number_text(high)));
            }
        }
        if has(p, "direction") && !string(get(p, "direction")).is_some_and(|d| DIRECTIONS.contains(&d)) {
            return bad("the direction is both, across or up".into());
        }
        if has(p, "color") && js::boolean(get(p, "color")).is_none() {
            return bad("color must be true or false".into());
        }
        let whole = |n: f64| n.fract() == 0.0 && (0.0..=f64::from(u32::MAX)).contains(&n);
        if has(p, "seed") && !finite(get(p, "seed")).is_some_and(whole) {
            return bad(format!("the seed is a whole number from 0 to {}", u32::MAX));
        }
    }
    let keys = get(finish, REFERENCE_KEYS);
    if nullish(keys) {
        return Ok(());
    }
    let bad = |m: &str| Err(format!("Invalid blur, sharpening and grain: {m}."));
    let Some(object) = plain_object(keys) else { return bad("its keyframes") };
    for (name, points) in object {
        let Some((low, high, _)) = parse_key(name).and_then(field) else {
            let name: String = name.chars().take(40).collect();
            return bad(&format!("keyframes of {name}"));
        };
        let Some(points) = array(Some(points)) else { return bad(&format!("{name} keyframes")) };
        if points.len() > MAX_KEYS {
            return Err(format!("A clip has more than {MAX_KEYS} {name} keyframes, the export limit"));
        }
        for p in points {
            let within = |f: &str, lo: f64, hi: f64| finite(get(p, f)).is_some_and(|n| n >= lo && n <= hi);
            if !within("time", 0.0, 48.0 * 3600.0) || !within("value", low, high) {
                return bad(&format!("{name} keyframe"));
            }
            features::validate_point_shape(p, name)?;
        }
    }
    Ok(())
}
