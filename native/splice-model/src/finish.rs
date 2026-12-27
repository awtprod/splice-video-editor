//! A clip's blur, sharpening and film grain, and its other effects ([`parts`]).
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

mod parts;
pub use parts::{Flip, Glow, Lens, LumaKey, Mosaic, Shadow, Vignette};

/// What a keyframe list's name begins with.
pub const PREFIX: &str = "finish.";
/// Where a project in the reference's form keeps the keyframes, in `finish`.
pub const REFERENCE_KEYS: &str = "keyframes";
/// Keyframes of one value (as the effects').
const MAX_KEYS: usize = 100;

/// Blur, sharpening, grain and the other effects.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Finish {
    /// Blur of the whole picture.
    pub blur: Option<Blur>,
    /// Sharpening.
    pub sharpen: Option<Sharpen>,
    /// Film grain.
    pub grain: Option<Grain>,
    /// Mirrored.
    pub flip: Option<Flip>,
    /// Lens correction.
    pub lens: Option<Lens>,
    /// The key on brightness.
    pub luma_key: Option<LumaKey>,
    /// Squares over the whole picture.
    pub mosaic: Option<Mosaic>,
    /// Glow.
    pub glow: Option<Glow>,
    /// Darker or lighter edges.
    pub vignette: Option<Vignette>,
    /// Drop shadow.
    pub shadow: Option<Shadow>,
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
pub const FIELDS: [(&str, f64, f64, f64); 22] = [
    ("lens.amount", -100.0, 100.0, 0.0),
    ("lumaKey.low", 0.0, 100.0, 0.0),
    ("lumaKey.high", 0.0, 100.0, 100.0),
    ("lumaKey.softness", 0.0, 100.0, 10.0),
    ("blur.amount", 0.0, 25.0, 0.0),
    ("sharpen.amount", 0.0, 500.0, 0.0),
    ("sharpen.radius", 0.02, 2.0, 0.1),
    ("sharpen.threshold", 0.0, 25.0, 1.0),
    ("mosaic.amount", 0.0, 25.0, 0.0),
    ("glow.amount", 0.0, 200.0, 0.0),
    ("glow.size", 0.1, 25.0, 3.0),
    ("glow.threshold", 0.0, 100.0, 60.0),
    ("vignette.amount", -100.0, 100.0, 0.0),
    ("vignette.size", 0.0, 150.0, 75.0),
    ("vignette.softness", 0.0, 100.0, 50.0),
    ("vignette.roundness", -100.0, 100.0, 0.0),
    ("grain.amount", 0.0, 100.0, 0.0),
    ("grain.size", 0.05, 2.0, 0.15),
    ("shadow.opacity", 0.0, 100.0, 0.0),
    ("shadow.distance", 0.0, 25.0, 1.5),
    ("shadow.angle", 0.0, 360.0, 135.0),
    ("shadow.blur", 0.0, 10.0, 1.0),
];

/// The parts, each reset by itself: (name in a file, what it is called).
pub const PARTS: [(&str, &str); 10] = [
    ("flip", "flip"),
    ("lens", "lens correction"),
    ("lumaKey", "luma key"),
    ("blur", "blur"),
    ("sharpen", "sharpening"),
    ("mosaic", "mosaic"),
    ("glow", "glow"),
    ("vignette", "vignette"),
    ("grain", "grain"),
    ("shadow", "drop shadow"),
];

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
            _ => return self.part_slot(part, name),
        })
    }

    /// A part with nothing in it is no part.
    fn tidy(&mut self) {
        self.blur = self.blur.take().filter(|p| *p != Blur::default());
        self.sharpen = self.sharpen.take().filter(|p| *p != Sharpen::default());
        self.grain = self.grain.take().filter(|p| *p != Grain::default());
        self.flip = self.flip.take().filter(|p| *p != Flip::default());
        self.lens = self.lens.take().filter(|p| *p != Lens::default());
        self.luma_key = self.luma_key.take().filter(|p| *p != LumaKey::default());
        self.mosaic = self.mosaic.take().filter(|p| *p != Mosaic::default());
        self.glow = self.glow.take().filter(|p| *p != Glow::default());
        self.vignette = self.vignette.take().filter(|p| *p != Vignette::default());
        self.shadow = self.shadow.take().filter(|p| *p != Shadow::default());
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
        "flip" => f.flip = None,
        "lens" => f.lens = None,
        "lumaKey" => f.luma_key = None,
        "mosaic" => f.mosaic = None,
        "glow" => f.glow = None,
        "vignette" => f.vignette = None,
        "shadow" => f.shadow = None,
        _ => {}
    });
    if let Some(k) = c.keyframes.as_mut() {
        k.retain(|n, _| parse_key(n).is_none_or(|f| f.split('.').next() != Some(part)));
        if k.is_empty() {
            c.keyframes = None;
        }
    }
}

/// The parts a title has no use for (its picture is its text).
pub const NOT_ON_TITLES: [&str; 4] = ["flip", "lens", "lumaKey", "vignette"];
/// The parts an adjustment clip has no use for (it has no picture).
pub const NOT_ON_ADJUSTMENTS: [&str; 4] = ["flip", "lens", "lumaKey", "shadow"];

/// Whether a clip has keyframes of `part`.
pub fn is_keyed(k: Option<&Keyframes>, part: &str) -> bool {
    k.into_iter()
        .flatten()
        .any(|(n, l)| !l.is_empty() && parse_key(n).is_some_and(|f| f.split('.').next() == Some(part)))
}

/// Whether a field alone makes its part show (the others say how).
fn shows_by(field: &str) -> bool {
    field.ends_with(".amount") || matches!(field, "lumaKey.low" | "lumaKey.high" | "shadow.opacity")
}

/// Whether a part in the reference's form does anything.
fn shows(p: &Value, part: &str) -> bool {
    let of = |name: &str| finite(get(p, name));
    match part {
        "flip" => ["horizontal", "vertical"].iter().any(|n| js::boolean(get(p, n)) == Some(true)),
        "lumaKey" => of("low").is_some_and(|n| n > 0.0) || of("high").is_some_and(|n| n < 100.0),
        "shadow" => of("opacity").is_some_and(|n| n > 0.0),
        _ => of("amount").is_some_and(|n| n != 0.0),
    }
}

/// Whether a clip in the reference's form hides its whole picture under a mosaic: an exchange report
/// says so first, as it does of the parts a correction hides.
pub fn hides(clip: &Value) -> bool {
    let Some(finish) = get(clip, "finish").filter(|f| plain_object(Some(f)).is_some()) else { return false };
    let keys = get(finish, REFERENCE_KEYS).and_then(|k| array(get(k, "finish.mosaic.amount")));
    let bypass = get(clip, "effects").and_then(|e| js::boolean(get(e, "bypass"))) == Some(true);
    !bypass
        && match keys.filter(|k| !k.is_empty()) {
            Some(k) => k.iter().any(|p| finite(get(p, "value")).is_some_and(|n| n > 0.0)),
            None => get(finish, "mosaic").is_some_and(|p| shows(p, "mosaic")),
        }
}

/// What of these a clip in the reference's form shows, as [`PARTS`] calls them.
pub fn shown(clip: &Value) -> Vec<&'static str> {
    let Some(finish) = get(clip, "finish").filter(|f| plain_object(Some(f)).is_some()) else { return Vec::new() };
    let keys = get(finish, REFERENCE_KEYS).and_then(|k| plain_object(Some(k)));
    PARTS
        .into_iter()
        .filter(|(part, _)| {
            let own = get(finish, part).is_some_and(|p| shows(p, part));
            let keyed = |f: &&(&str, f64, f64, f64)| f.0.split('.').next() == Some(part) && shows_by(f.0);
            let mut keyed = FIELDS.iter().filter(keyed).map(|f| format!("{PREFIX}{}", f.0));
            own || keyed.any(|name| keys.and_then(|k| array(k.get(&name))).is_some_and(|l| !l.is_empty()))
        })
        .map(|(_, word)| word)
        .collect()
}

/// What an exchange report says of a clip's effects of this list, after the clip's name (`None`: the
/// clip, in the reference's form, has none that show).
pub fn not_carried(clip: &Value) -> Option<String> {
    let used = shown(clip);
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
        return Err("Invalid effects of a clip: its finish is not an object.".into());
    }
    for (part, word) in PARTS {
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
        if part == "shadow" {
            if has(p, "color") && string(get(p, "color")).and_then(crate::transition::hex).is_none() {
                return bad("the color is written #rrggbb".into());
            }
        } else if let Some(name) =
            ["color", "invert", "horizontal", "vertical"].iter().find(|n| has(p, n) && js::boolean(get(p, n)).is_none())
        {
            return bad(format!("{name} must be true or false"));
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
    let bad = |m: &str| Err(format!("Invalid effects of a clip (finish): {m}."));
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
