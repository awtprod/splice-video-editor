//! Secondary colour corrections: a clip's list of corrections that each change only a selection
//! of its picture. A selection is a colour range (the qualifier) times a shape (the window),
//! either of them optional; the correction has the primary grade's controls and a hue shift.
//!
//! The reference application has none. They are kept in the clip's colour
//! (`color.secondaries`), which the reference leaves as it finds it. Their keyframes are the
//! clip's, beside its others, named `secondary.<id>.<field>`: splitting, trimming, changing the
//! speed and pasting treat them like the rest. The reference's export refuses names it does not
//! know, so a project in its form has them in `color.secondaryKeyframes` instead
//! ([`crate::migrate`]).

use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_with::skip_serializing_none;

use crate::js::{self, array, finite, get, has, nullish, plain_object, string};
use crate::schema::{Clip, ClipColor, Extra, Mask};
use crate::validate::features;

/// Secondary corrections a clip has at most.
pub const MAX: usize = 8;
/// Keyframes of one of their values (as the effects').
const MAX_KEYS: usize = 100;
/// The longest name.
pub const MAX_NAME: usize = 60;
/// What a keyframe list's name begins with.
pub const PREFIX: &str = "secondary.";
/// Where a project in the reference's form keeps the keyframes.
pub const REFERENCE_KEYS: &str = "secondaryKeyframes";

/// One secondary correction.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Secondary {
    /// 1 to [`MAX`], its own in the clip: what its keyframes are named by.
    #[serde(deserialize_with = "whole")]
    pub id: u8,
    /// What the editor calls it.
    pub name: Option<String>,
    /// Switched on (absent: on).
    pub enabled: Option<bool>,
    /// Corrects everything but the selection.
    pub invert: Option<bool>,
    /// The colours selected (absent: all).
    pub qualifier: Option<Qualifier>,
    /// The part of the picture selected (absent: all of it).
    pub window: Option<Mask>,
    /// What is done to the selection.
    pub correction: Option<Correction>,
    /// Unknown fields.
    #[serde(flatten)]
    pub extra: Extra,
}

/// An id, `3.0` too: to the reference, and to [`validate`], that is 3.
fn whole<'de, D: serde::Deserializer<'de>>(d: D) -> Result<u8, D::Error> {
    let n = f64::deserialize(d)?;
    (0..=u8::MAX).find(|i| f64::from(*i) == n).ok_or_else(|| serde::de::Error::custom("an id is a small whole number"))
}

/// A colour range: a pixel is selected by every range that is there.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Qualifier {
    /// Degrees, 0-360. A low above the high goes round through red.
    pub hue: Option<Range>,
    /// Percent.
    pub saturation: Option<Range>,
    /// Percent.
    pub luma: Option<Range>,
    /// The selection's strength (percent) up to which it counts as none.
    pub black: Option<f64>,
    /// The strength from which it counts as all.
    pub white: Option<f64>,
    /// Unknown fields.
    #[serde(flatten)]
    pub extra: Extra,
}

/// A range with soft edges: whole from `low` to `high`, gone `soft` beyond them.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Range {
    /// Where the range begins.
    pub low: f64,
    /// Where it ends.
    pub high: f64,
    /// How far beyond either end the selection fades out.
    pub soft: Option<f64>,
    /// Unknown fields.
    #[serde(flatten)]
    pub extra: Extra,
}

impl Range {
    /// `low` to `high`, `soft` beyond them.
    pub fn new(low: f64, high: f64, soft: f64) -> Range {
        Range { low, high, soft: (soft != 0.0).then_some(soft), extra: Default::default() }
    }
}

/// The correction's controls, in the primary grade's units ([`ClipColor`],
/// [`crate::schema::Grade`]), and what hides the selection.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Correction {
    /// Stops, -4 to 4.
    pub exposure: Option<f64>,
    /// -100 to 100.
    pub temperature: Option<f64>,
    /// -100 to 100.
    pub tint: Option<f64>,
    /// Percent, 0-200.
    pub contrast: Option<f64>,
    /// The code value contrast turns about, 0.05-0.95.
    pub pivot: Option<f64>,
    /// Percent, 0-200.
    pub saturation: Option<f64>,
    /// Degrees the hue is turned, -180 to 180.
    pub hue: Option<f64>,
    /// Lift wheel `[r, g, b, master]`.
    pub lift: Option<[f64; 4]>,
    /// Gamma wheel.
    pub gamma: Option<[f64; 4]>,
    /// Gain wheel.
    pub gain: Option<[f64; 4]>,
    /// Offset wheel.
    pub offset: Option<[f64; 4]>,
    /// Hides the selection under a mosaic: the size of its squares, percent of the picture's
    /// height, 0-25.
    pub mosaic: Option<f64>,
    /// Hides the selection under a blur: how far it reaches, percent of the picture's height, 0-25
    /// (its standard deviation).
    pub blur: Option<f64>,
    /// Unknown fields.
    #[serde(flatten)]
    pub extra: Extra,
}

/// The values that can be keyframed: (field, low, high, default). The window's are a mask's.
pub const FIELDS: [(&str, f64, f64, f64); 20] = [
    ("exposure", -4.0, 4.0, 0.0),
    ("temperature", -100.0, 100.0, 0.0),
    ("tint", -100.0, 100.0, 0.0),
    ("contrast", 0.0, 200.0, 100.0),
    ("pivot", 0.05, 0.95, 0.5),
    ("saturation", 0.0, 200.0, 100.0),
    ("hue", -180.0, 180.0, 0.0),
    ("mosaic", 0.0, 25.0, 0.0),
    ("blur", 0.0, 25.0, 0.0),
    ("window.x", -100.0, 200.0, 50.0),
    ("window.y", -100.0, 200.0, 50.0),
    ("window.width", 0.0, 400.0, 50.0),
    ("window.height", 0.0, 400.0, 50.0),
    ("window.rotation", -360.0, 360.0, 0.0),
    ("window.feather", 0.0, 100.0, 0.0),
    ("window.expansion", -100.0, 100.0, 0.0),
    ("window.opacity", 0.0, 100.0, 100.0),
    ("window.near", 0.0, 100.0, 0.0),
    ("window.far", 0.0, 100.0, 100.0),
    ("window.softness", 0.0, 100.0, 0.0),
];

/// The bounds and default of a keyframable field.
pub fn field(name: &str) -> Option<(f64, f64, f64)> {
    FIELDS.iter().find(|f| f.0 == name).map(|f| (f.1, f.2, f.3))
}

/// The keyframe list of correction `id`'s `field`.
pub fn key(id: u8, field: &str) -> String {
    format!("{PREFIX}{id}.{field}")
}

/// The correction and field a keyframe list's name says (`None`: not a secondary's).
pub fn parse_key(name: &str) -> Option<(u8, &str)> {
    let (id, field) = name.strip_prefix(PREFIX)?.split_once('.')?;
    let known = (1..=MAX as u8).find(|n| n.to_string() == id)?;
    self::field(field).map(|_| (known, field))
}

impl Secondary {
    /// Switched on.
    pub fn is_on(&self) -> bool {
        self.enabled != Some(false)
    }

    /// A field's own value (`None`: absent, or it has no window).
    pub fn value(&self, field: &str) -> Option<f64> {
        let mut s = self.clone();
        *s.slot(field)?
    }

    /// Sets a field (`None`: its default). A window's field needs the window.
    pub fn set(&mut self, field: &str, value: Option<f64>) {
        if let Some(f) = self.slot(field) {
            *f = value;
        }
        if self.correction.as_ref().is_some_and(|c| *c == Correction::default()) {
            self.correction = None;
        }
    }

    fn slot(&mut self, field: &str) -> Option<&mut Option<f64>> {
        if let Some(name) = field.strip_prefix("window.") {
            let w = self.window.as_mut()?;
            return Some(match name {
                "x" => &mut w.x,
                "y" => &mut w.y,
                "width" => &mut w.width,
                "height" => &mut w.height,
                "rotation" => &mut w.rotation,
                "feather" => &mut w.feather,
                "expansion" => &mut w.expansion,
                "opacity" => &mut w.opacity,
                "near" => &mut w.near,
                "far" => &mut w.far,
                "softness" => &mut w.softness,
                _ => return None,
            });
        }
        let c = self.correction.get_or_insert_with(Default::default);
        Some(match field {
            "exposure" => &mut c.exposure,
            "temperature" => &mut c.temperature,
            "tint" => &mut c.tint,
            "contrast" => &mut c.contrast,
            "pivot" => &mut c.pivot,
            "saturation" => &mut c.saturation,
            "hue" => &mut c.hue,
            "mosaic" => &mut c.mosaic,
            "blur" => &mut c.blur,
            _ => return None,
        })
    }
}

/// A clip's secondary corrections, in the order they are done.
pub fn list(c: &Clip) -> &[Secondary] {
    c.color.as_ref().and_then(|c| c.secondaries.as_deref()).unwrap_or(&[])
}

/// Correction `id` of a clip.
pub fn find(c: &Clip, id: u8) -> Option<&Secondary> {
    list(c).iter().find(|s| s.id == id)
}

/// Correction `id` of a clip, to change.
pub fn find_mut(c: &mut Clip, id: u8) -> Option<&mut Secondary> {
    c.color.as_mut()?.secondaries.as_mut()?.iter_mut().find(|s| s.id == id)
}

/// What an exchange report says of a clip's corrections, after the clip's name (`None`: its
/// colour, in the reference's form, has none).
pub fn not_carried(color: &Value) -> Option<String> {
    let list = array(get(color, "secondaries")).filter(|l| !l.is_empty())?;
    let names: Vec<String> = list.iter().map(name_of).collect();
    let keyed = plain_object(get(color, REFERENCE_KEYS)).is_some_and(|k| !k.is_empty());
    Some(format!(
        "its secondary corrections ({}){} are not carried, and a .cube of its grade does not hold them.",
        names.join(", "),
        if keyed { " and their keyframes" } else { "" }
    ))
}

/// The names of the corrections that hide a part of the picture (a blur or a mosaic, keyframed or
/// not), of a clip's colour in the reference's form.
pub fn hiding(color: &Value) -> Vec<String> {
    let keys = plain_object(get(color, REFERENCE_KEYS));
    let list = array(get(color, "secondaries")).map(Vec::as_slice).unwrap_or(&[]);
    list.iter()
        .filter(|s| js::boolean(get(s, "enabled")) != Some(false))
        .filter(|s| {
            let id = finite(get(s, "id")).unwrap_or(0.0) as u8;
            ["mosaic", "blur"].into_iter().any(|f| {
                let keyed = keys.and_then(|k| array(k.get(&key(id, f)))).filter(|l| !l.is_empty());
                match keyed {
                    Some(l) => l.iter().any(|p| finite(get(p, "value")).is_some_and(|n| n > 0.0)),
                    None => get(s, "correction").and_then(|c| finite(get(c, f))).is_some_and(|n| n > 0.0),
                }
            })
        })
        .map(name_of)
        .collect()
}

/// The warning at the top of an exchange report when parts of clips are hidden here and will not be
/// there: `clips` are the clips' names (`None`: none are).
pub fn uncovered(clips: &[String]) -> Option<String> {
    const NAMED: usize = 5;
    if clips.is_empty() {
        return None;
    }
    let mut named = clips.iter().take(NAMED).cloned().collect::<Vec<_>>().join(", ");
    if clips.len() > NAMED {
        named += &format!(" and {} more", clips.len() - NAMED);
    }
    Some(format!(
        "WARNING: hidden parts of the picture (a face, a number plate) will be visible in this file. Splice hides part \
         of {named}. This format cannot hold that, so the other program shows what is under it. Hide it again there, or \
         hand over a rendered movie."
    ))
}

fn name_of(s: &Value) -> String {
    let name = string(get(s, "name")).filter(|n| !n.trim().is_empty());
    name.map_or_else(|| format!("Correction {}", js::number_text(finite(get(s, "id")).unwrap_or(0.0))), Into::into)
}

/// The refusal of one correction too many.
pub fn full() -> String {
    format!("A clip has at most {MAX} secondary corrections. Remove one first.")
}

/// Adds `s` after the clip's others, under an id none of them has, and gives the id.
pub fn add(c: &mut Clip, s: Secondary) -> Result<u8, String> {
    let at = list(c).len();
    insert(c, s, at)
}

fn insert(c: &mut Clip, mut s: Secondary, at: usize) -> Result<u8, String> {
    let id = (1..=MAX as u8).find(|id| find(c, *id).is_none()).ok_or_else(full)?;
    s.id = id;
    // (Keyframes a damaged file left under the id would animate the new one.)
    drop_keys(c, |n| n == id);
    c.color.get_or_insert_with(Default::default).secondaries.get_or_insert_with(Vec::new).insert(at, s);
    Ok(id)
}

/// Copies correction `id`, with its keyframes, right after it, and gives the copy's id.
pub fn duplicate(c: &mut Clip, id: u8) -> Result<u8, String> {
    let at = list(c).iter().position(|s| s.id == id).ok_or("That correction is gone.")?;
    let s = list(c)[at].clone();
    let new = insert(c, s, at + 1)?;
    if let Some(keys) = c.keyframes.as_mut() {
        let copies: Vec<_> = keys
            .iter()
            .filter_map(|(n, l)| parse_key(n).filter(|k| k.0 == id).map(|k| (key(new, k.1), l.clone())))
            .collect();
        keys.extend(copies);
    }
    Ok(new)
}

/// Removes correction `id` and its keyframes.
pub fn remove(c: &mut Clip, id: u8) {
    if let Some(l) = c.color.as_mut().and_then(|c| c.secondaries.as_mut()) {
        l.retain(|s| s.id != id);
    }
    prune(c);
}

/// Moves correction `id` to place `to` of the list.
pub fn move_to(c: &mut Clip, id: u8, to: usize) {
    if let Some(l) = c.color.as_mut().and_then(|c| c.secondaries.as_mut())
        && let Some(from) = l.iter().position(|s| s.id == id)
    {
        let s = l.remove(from);
        l.insert(to.min(l.len()), s);
    }
}

/// Tidies up after a change of the colour: an empty list is no list, and the keyframes of
/// corrections (or windows, or of what a window's shape has not) that are gone go too.
pub fn prune(c: &mut Clip) {
    if let Some(color) = c.color.as_mut() {
        if color.secondaries.as_ref().is_some_and(Vec::is_empty) {
            color.secondaries = None;
        }
        if *color == ClipColor::default() {
            c.color = None;
        }
    }
    let kept: Vec<_> = list(c).iter().map(|s| (s.id, s.window.as_ref().map(|w| w.shape.clone()))).collect();
    if let Some(k) = c.keyframes.as_mut() {
        k.retain(|n, _| match parse_key(n) {
            Some((id, f)) => kept.iter().filter(|k| k.0 == id).any(|(_, window)| match f.strip_prefix("window.") {
                Some(f) => window.as_ref().is_some_and(|shape| crate::maps::has_field(shape, f)),
                None => true,
            }),
            None => true,
        });
    }
    if c.keyframes.as_ref().is_some_and(|k| k.is_empty()) {
        c.keyframes = None;
    }
}

fn drop_keys(c: &mut Clip, gone: impl Fn(u8) -> bool) {
    if let Some(k) = c.keyframes.as_mut() {
        k.retain(|n, _| !parse_key(n).is_some_and(|(id, _)| gone(id)));
    }
}

// ------------------------------------------------------------------ validation

type Msg = Result<(), String>;

fn number(o: &Value, name: &str, low: f64, high: f64, what: &str) -> Msg {
    if has(o, name) && !finite(get(o, name)).is_some_and(|n| n >= low && n <= high) {
        return Err(format!("{what}: use a number from {} to {}", js::number_text(low), js::fixed2_text(high)));
    }
    Ok(())
}

fn flag(o: &Value, name: &str) -> Msg {
    if has(o, name) && js::boolean(get(o, name)).is_none() {
        return Err(format!("{name} must be true or false"));
    }
    Ok(())
}

fn object<'a>(o: &'a Value, name: &str) -> Result<Option<&'a Value>, String> {
    match get(o, name) {
        None => Ok(None),
        v if plain_object(v).is_some() => Ok(v),
        _ => Err(name.to_string()),
    }
}

fn check(s: &Value, taken: &mut Vec<u8>) -> Msg {
    if plain_object(Some(s)).is_none() {
        return Err("not an object".into());
    }
    let id = finite(get(s, "id")).and_then(|n| (1..=MAX as u8).find(|i| f64::from(*i) == n));
    let Some(id) = id else { return Err(format!("id must be 1 to {MAX}")) };
    if taken.contains(&id) {
        return Err(format!("two have the id {id}"));
    }
    taken.push(id);
    if has(s, "name") && !string(get(s, "name")).is_some_and(|n| crate::validate::text_length(n) <= MAX_NAME) {
        return Err(format!("the name is text of at most {MAX_NAME} characters"));
    }
    flag(s, "enabled")?;
    flag(s, "invert")?;
    if let Some(q) = object(s, "qualifier")? {
        for (name, high, soft) in [("hue", 360.0, 180.0), ("saturation", 100.0, 100.0), ("luma", 100.0, 100.0)] {
            let Some(r) = object(q, name)? else { continue };
            let (Some(lo), Some(hi)) = (finite(get(r, "low")), finite(get(r, "high"))) else {
                return Err(format!("the {name} range needs a low and a high"));
            };
            number(r, "low", 0.0, high, &format!("{name} low"))?;
            number(r, "high", 0.0, high, &format!("{name} high"))?;
            number(r, "soft", 0.0, soft, &format!("{name} softness"))?;
            if name != "hue" && lo > hi {
                return Err(format!("the {name} range ends before it begins"));
            }
        }
        number(q, "black", 0.0, 100.0, "black clip")?;
        number(q, "white", 0.0, 100.0, "white clip")?;
        let (black, white) = (finite(get(q, "black")).unwrap_or(0.0), finite(get(q, "white")).unwrap_or(100.0));
        if black >= white {
            return Err("the black clip must be below the white clip".into());
        }
    }
    if let Some(w) = get(s, "window") {
        features::validate_mask(w, "")?;
    }
    if let Some(c) = object(s, "correction")? {
        for (name, low, high, _) in FIELDS.iter().filter(|f| !f.0.starts_with("window.")) {
            number(c, name, *low, *high, name)?;
        }
        for (name, low, high) in features::WHEELS {
            if has(c, name)
                && !array(get(c, name)).is_some_and(|w| {
                    w.len() == 4 && w.iter().all(|v| finite(Some(v)).is_some_and(|n| n >= low && n <= high))
                })
            {
                return Err(name.into());
            }
        }
    }
    Ok(())
}

/// Checks a clip's colour in the reference's form: its corrections and their keyframes.
pub fn validate(color: &Value) -> Msg {
    let bad = |m: String| format!("Invalid secondary correction: {m}.");
    if let Some(list) = get(color, "secondaries") {
        let Some(list) = array(Some(list)) else { return Err(bad("not a list".into())) };
        if list.len() > MAX {
            return Err(full());
        }
        let mut taken = Vec::new();
        for s in list {
            check(s, &mut taken).map_err(bad)?;
        }
    }
    let keys = get(color, REFERENCE_KEYS);
    if nullish(keys) {
        return Ok(());
    }
    let Some(object) = plain_object(keys) else { return Err(bad("its keyframes".into())) };
    for (name, points) in object {
        let Some((low, high, _)) = parse_key(name).and_then(|(_, f)| field(f)) else {
            let name: String = name.chars().take(40).collect();
            return Err(bad(format!("keyframes of {name}")));
        };
        let Some(points) = array(Some(points)) else { return Err(bad(format!("{name} keyframes"))) };
        if points.len() > MAX_KEYS {
            return Err(format!("A clip has more than {MAX_KEYS} {name} keyframes, the export limit"));
        }
        for p in points {
            let within = |f: &str, lo: f64, hi: f64| finite(get(p, f)).is_some_and(|n| n >= lo && n <= hi);
            if !within("time", 0.0, 48.0 * 3600.0) || !within("value", low, high) {
                return Err(bad(format!("{name} keyframe")));
            }
            features::validate_point_shape(p, name)?;
        }
    }
    Ok(())
}
