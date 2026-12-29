//! Grades, looks and keyframes: what the colour page and the inspector change on one clip.
//!
//! * [`parse_cube`] reads a `.cube` look (the reference's `lut.js` `parseCube`, same limits and
//!   messages): a 3D lattice, or a 1D file kept whole in `curve` with a lattice of its curves
//!   for the monitor.
//! * [`edit_clip`] changes one clip through `splice-model`'s commit (validated, one undo step).
//! * [`PROPS`] are the keyframeable properties the interface shows; [`set_value`] sets one at
//!   a clip-local time, as a keyframe once the property is animated (an editor's auto-key), as
//!   the clip's own value otherwise.

use std::path::Path;
use std::sync::Arc;

use splice_model::edit::Ids;
use splice_model::edit::curves::{Point, curve_value};
use splice_model::edit::ops::{Ctx, Outcome};
use splice_model::grade::{TONE_MAX, TONE_MIN};
use splice_model::schema::{Clip, ClipColor, Keyframe, Lut, LutCurve, Transform};
use splice_model::{Time, ValidProject, secondary};

/// Largest 3D LUT, points per axis.
pub const MAX_SIZE: usize = 65;
/// Largest 1D LUT, entries.
pub const MAX_SIZE_1D: usize = 65536;
const MAX_CHARS: usize = 16_000_000;
const MAX_EXTRA_LINES: usize = 10_000;

fn number(t: &str) -> Option<f64> {
    // Plain decimal text only (no hex, inf or nan).
    let b = t.as_bytes();
    let body = t.strip_prefix(['+', '-']).unwrap_or(t);
    let (mantissa, exponent) = match body.find(['e', 'E']) {
        Some(i) => (&body[..i], Some(&body[i + 1..])),
        None => (body, None),
    };
    let digits = mantissa.bytes().filter(u8::is_ascii_digit).count();
    let dots = mantissa.bytes().filter(|&c| c == b'.').count();
    let ok_mantissa = digits > 0 && dots <= 1 && mantissa.bytes().all(|c| c.is_ascii_digit() || c == b'.');
    let ok_exponent = exponent.is_none_or(|e| {
        let e = e.strip_prefix(['+', '-']).unwrap_or(e);
        !e.is_empty() && e.bytes().all(|c| c.is_ascii_digit())
    });
    if b.is_empty() || !ok_mantissa || !ok_exponent {
        return None;
    }
    t.parse().ok()
}

fn valid_sample(v: f64) -> bool {
    v.is_finite() && (-4.0..=4.0).contains(&v)
}

fn valid_domain(v: &[f64]) -> bool {
    v.len() == 3 && v.iter().all(|x| x.is_finite() && x.abs() <= 16.0)
}

fn size_token(t: Option<&str>, limit: usize, kind: &str) -> Result<usize, String> {
    let n =
        t.filter(|t| (1..=6).contains(&t.len()) && t.bytes().all(|c| c.is_ascii_digit())).and_then(|t| t.parse().ok());
    match n {
        Some(n) if (2..=limit).contains(&n) => Ok(n),
        _ => Err(format!("Use a {kind} LUT with 2–{limit} points{}.", if kind == "3D" { " per axis" } else { "" })),
    }
}

/// Linear interpolation of one channel of an `n`-entry curve at `t` in 0..1 (FFmpeg's lut1d).
fn curve_at(curve: &[f64], n: usize, ch: usize, t: f64) -> f64 {
    let pos = (t * (n - 1) as f64).clamp(0.0, (n - 1) as f64);
    let low = pos.floor() as usize;
    let high = (low + 1).min(n - 1);
    curve[low * 3 + ch] + (pos - low as f64) * (curve[high * 3 + ch] - curve[low * 3 + ch])
}

/// A 1D LUT's three curves as a 3D lattice (the same function under trilinear lookup); curves
/// longer than the 3D limit are resampled.
fn expand_1d(curve: &[f64], n: usize) -> (usize, Vec<f64>) {
    let size = n.min(MAX_SIZE);
    let levels: Vec<Vec<f64>> =
        (0..3)
            .map(|ch| {
                (0..size)
                    .map(|i| {
                        if size == n { curve[i * 3 + ch] } else { curve_at(curve, n, ch, i as f64 / (size - 1) as f64) }
                    })
                    .collect()
            })
            .collect();
    let mut data = Vec::with_capacity(size * size * size * 3);
    for b in 0..size {
        for g in 0..size {
            for r in 0..size {
                data.extend([levels[0][r], levels[1][g], levels[2][b]]);
            }
        }
    }
    (size, data)
}

/// Reads a `.cube` LUT (`title`: what to call it, usually the file name).
pub fn parse_cube(text: &str, title: &str) -> Result<Lut, String> {
    if text.len() > MAX_CHARS {
        return Err("The LUT file is too large.".into());
    }
    let mut kind: Option<&str> = None;
    let mut size = 0usize;
    let mut expected = 0usize;
    let mut domain_min = [0.0; 3];
    let mut domain_max = [1.0; 3];
    let mut data: Vec<f64> = Vec::new();
    let mut lines = 0usize;
    for source in text.split('\n') {
        let source = source.strip_suffix('\r').unwrap_or(source);
        if source.is_empty() {
            continue;
        }
        let line = source.split('#').next().unwrap_or("").trim();
        if line.is_empty() && !source.contains('#') {
            continue;
        }
        lines += 1;
        if lines > MAX_SIZE * MAX_SIZE * MAX_SIZE + MAX_EXTRA_LINES {
            return Err("The LUT has too many lines.".into());
        }
        if line.is_empty() {
            continue;
        }
        let parts: Vec<&str> = line.split_whitespace().collect();
        let key = parts[0].to_ascii_uppercase();
        if key == "TITLE" {
            continue;
        }
        match key.as_str() {
            "LUT_3D_SIZE" | "LUT_1D_SIZE" => {
                if kind.is_some() {
                    return Err("Use one LUT_3D_SIZE or LUT_1D_SIZE line.".into());
                }
                let k = if key == "LUT_3D_SIZE" { "3D" } else { "1D" };
                kind = Some(k);
                if parts.len() != 2 {
                    return Err("Invalid LUT size.".into());
                }
                size = size_token(parts.get(1).copied(), if k == "3D" { MAX_SIZE } else { MAX_SIZE_1D }, k)?;
                expected = if k == "3D" { size * size * size } else { size };
                data.reserve(expected * 3);
            }
            "DOMAIN_MIN" | "DOMAIN_MAX" => {
                let v: Vec<f64> = parts[1..].iter().map(|p| number(p).unwrap_or(f64::NAN)).collect();
                if !valid_domain(&v) {
                    return Err("Invalid LUT domain.".into());
                }
                let d = [v[0], v[1], v[2]];
                if key == "DOMAIN_MIN" {
                    domain_min = d;
                } else {
                    domain_max = d;
                }
            }
            "LUT_3D_INPUT_RANGE" | "LUT_1D_INPUT_RANGE" => {
                let v: Vec<f64> = parts[1..].iter().map(|p| number(p).unwrap_or(f64::NAN)).collect();
                if v.len() != 2 || !valid_domain(&[v[0], v[0], v[1]]) {
                    return Err("Invalid LUT input range.".into());
                }
                domain_min = [v[0]; 3];
                domain_max = [v[1]; 3];
            }
            _ => {
                if size == 0 {
                    return Err("The LUT size must appear before its samples.".into());
                }
                let v: Vec<f64> = if parts.len() == 3 {
                    parts.iter().map(|p| number(p).unwrap_or(f64::NAN)).collect()
                } else {
                    vec![]
                };
                if v.len() != 3 || !v.iter().all(|x| valid_sample(*x)) {
                    return Err("Invalid LUT color sample.".into());
                }
                if data.len() / 3 >= expected {
                    return Err("The LUT has too many samples.".into());
                }
                data.extend(v);
            }
        }
    }
    // (As the picture is drawn, with single precision.)
    if (0..3).any(|i| domain_min[i] as f32 >= domain_max[i] as f32) {
        return Err("The LUT domain has no usable range.".into());
    }
    if size == 0 || data.len() / 3 != expected {
        return Err("The LUT sample count does not match its size.".into());
    }
    let mut extra = splice_model::schema::Extra::new();
    extra.insert("title".into(), title.chars().take(120).collect::<String>().into());
    let (lattice_size, lattice, curve) = if kind == Some("1D") {
        let (s, d) = expand_1d(&data, size);
        (s, d, Some(LutCurve { size: size as u32, data, extra: Default::default() }))
    } else {
        (size, data, None)
    };
    Ok(Lut {
        size: lattice_size as u32,
        data: lattice,
        domain_min: Some(domain_min),
        domain_max: Some(domain_max),
        curve,
        extra,
    })
}

/// Reads a `.cube` file, named after it.
pub fn read_cube(path: &Path) -> Result<Lut, String> {
    let meta = std::fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if meta.len() > MAX_CHARS as u64 {
        return Err("The LUT file is too large.".into());
    }
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let title = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    parse_cube(&text, &title)
}

/// A LUT's name: its title, else "LUT".
pub fn lut_title(l: &Lut) -> String {
    l.extra.get("title").and_then(|t| t.as_str()).filter(|t| !t.is_empty()).unwrap_or("LUT").to_string()
}

/// Changes clip `id` with `f` (validated by the model; refused like any edit).
pub fn edit_clip(p: &ValidProject, id: &str, ctx: Ctx, f: impl FnOnce(&mut Clip)) -> Outcome {
    let mut next = p.to_project();
    let Some(i) = next.clips.position(id) else { return Ok(None) };
    {
        let mut c = next.clips.make_mut(i);
        f(&mut c);
        splice_model::pin::settle(&mut c);
    }
    splice_model::edit::commit(p, next, ctx)
}

/// An unused id source for edits that make no ids.
pub fn no_ids(_: &mut Ids) {}

/// A grade with nothing left in it is no grade.
pub fn tidy(c: Option<ClipColor>) -> Option<ClipColor> {
    c.filter(|c| *c != ClipColor::default())
}

/// What a keyframeable property is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Prop {
    /// The keyframe list's name in the project.
    pub name: &'static str,
    pub label: &'static str,
    pub min: f64,
    pub max: f64,
    /// The value with no change.
    pub neutral: f64,
    pub suffix: &'static str,
    pub group: Group,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Group {
    Picture,
    Sound,
    Grade,
    /// A clip effect's value (`crop.*`, `mask.N.*`; see [`effect_props`]).
    Effect,
    /// A secondary correction's value (`secondary.N.*`; see [`secondary_props`]).
    Secondary,
    /// Blur, sharpening and grain (`finish.*`; see [`crate::finish_ui`]).
    Finish,
}

const fn prop(
    name: &'static str,
    label: &'static str,
    min: f64,
    max: f64,
    neutral: f64,
    suffix: &'static str,
    group: Group,
) -> Prop {
    Prop { name, label, min, max, neutral, suffix, group }
}

/// The keyframeable properties of the inspector and the colour page (the grade's are
/// `splice_engine::colour::ANIMATED`).
pub const PROPS: [Prop; 17] = [
    prop("opacity", "Opacity", 0.0, 100.0, 100.0, " %", Group::Picture),
    prop("scale", "Scale", 10.0, 400.0, 100.0, " %", Group::Picture),
    prop("x", "Horizontal", -100.0, 100.0, 0.0, " %", Group::Picture),
    prop("y", "Vertical", -100.0, 100.0, 0.0, " %", Group::Picture),
    prop("rotation", "Rotation", -180.0, 180.0, 0.0, "°", Group::Picture),
    prop("volume", "Volume", 0.0, 200.0, 100.0, " %", Group::Sound),
    prop("exposure", "Exposure", -4.0, 4.0, 0.0, " st", Group::Grade),
    prop("temperature", "Temperature", -100.0, 100.0, 0.0, "", Group::Grade),
    prop("tint", "Tint", -100.0, 100.0, 0.0, "", Group::Grade),
    prop("brightness", "Brightness", 0.0, 200.0, 100.0, " %", Group::Grade),
    prop("contrast", "Contrast", 0.0, 200.0, 100.0, " %", Group::Grade),
    prop("saturation", "Saturation", 0.0, 200.0, 100.0, " %", Group::Grade),
    prop("vibrance", "Vibrance", TONE_MIN, TONE_MAX, 0.0, "", Group::Grade),
    prop("highlights", "Highlights", TONE_MIN, TONE_MAX, 0.0, "", Group::Grade),
    prop("shadows", "Shadows", TONE_MIN, TONE_MAX, 0.0, "", Group::Grade),
    prop("whites", "Whites", TONE_MIN, TONE_MAX, 0.0, "", Group::Grade),
    prop("blacks", "Blacks", TONE_MIN, TONE_MAX, 0.0, "", Group::Grade),
];

/// The property called `name` (the inspector's, the grade's, an effect's or a secondary
/// correction's).
pub fn prop_named(name: &str) -> Option<&'static Prop> {
    PROPS
        .iter()
        .find(|p| p.name == name)
        .or_else(|| effect_props().iter().find(|p| p.name == name))
        .or_else(|| secondary_props().iter().find(|p| p.name == name))
        .or_else(|| finish_props().iter().find(|p| p.name == name))
}

/// The keyframeable values of a clip's blur, sharpening, grain and the other effects beside them.
pub(crate) fn finish_props() -> &'static [Prop] {
    static TABLE: std::sync::OnceLock<Vec<Prop>> = std::sync::OnceLock::new();
    TABLE.get_or_init(|| {
        crate::finish_ui::props()
            .map(|(field, label, (min, max, neutral))| {
                // A fixed table, made once: the names live as long as the program.
                let name: &'static str = Box::leak(format!("{}{field}", splice_model::finish::PREFIX).into_boxed_str());
                prop(name, label, min, max, neutral, if field == "shadow.angle" { "°" } else { " %" }, Group::Finish)
            })
            .collect()
    })
}

/// The keyframeable values of a clip's secondary corrections, in the model's order
/// ([`secondary::FIELDS`]) for each correction a clip can have.
pub fn secondary_props() -> &'static [Prop] {
    static TABLE: std::sync::OnceLock<Vec<Prop>> = std::sync::OnceLock::new();
    TABLE.get_or_init(|| {
        let ids = 1..=secondary::MAX as u8;
        ids.flat_map(|id| secondary::FIELDS.iter().map(move |f| (id, *f)))
            .map(|(id, (field, min, max, neutral))| {
                let (label, suffix) = match field.strip_prefix("window.") {
                    Some(w) => MASK_FIELDS.iter().find(|m| m.0 == w).map_or((field, ""), |m| (m.1, m.5)),
                    None => match field {
                        "pivot" => ("Contrast pivot", ""),
                        "hue" => ("Hue shift", "°"),
                        "blur" => ("Blur", " %"),
                        "mosaic" => ("Mosaic", " %"),
                        _ => PROPS.iter().find(|p| p.name == field).map_or((field, ""), |p| (p.label, p.suffix)),
                    },
                };
                // A fixed table, made once: the names live as long as the program.
                let name: &'static str = Box::leak(secondary::key(id, field).into_boxed_str());
                prop(name, label, min, max, neutral, suffix, Group::Secondary)
            })
            .collect()
    })
}

/// Correction `id`'s property for `field`.
pub fn secondary_prop(id: u8, field: &str) -> Option<&'static Prop> {
    prop_named(&secondary::key(id, field))
}

/// What is keyframed with `p` by one stopwatch: a correction's window's X and Y together, all four
/// pinned corners, else `p` alone.
pub fn together(p: &'static Prop) -> Vec<&'static Prop> {
    if splice_model::pin::parse_key(p.name).is_some() {
        return crate::pin_ui::names().into_iter().filter_map(prop_named).collect();
    }
    match secondary::parse_key(p.name) {
        Some((id, "window.x" | "window.y")) => {
            ["window.x", "window.y"].into_iter().filter_map(|f| secondary_prop(id, f)).collect()
        }
        _ => vec![p],
    }
}

/// Masks a clip may have (`effects.js` `MAX_MASKS`).
pub const MAX_MASKS: usize = 8;

/// The keyframeable effect values, as the reference names their keyframe lists (`KEY_BOUNDS`):
/// `crop.left|right|top|bottom|feather` and `mask.N.x|y|width|height|rotation|feather|expansion|
/// opacity` for the first [`MAX_MASKS`] masks. The neutral value is the engine's default.
pub fn effect_props() -> &'static [Prop] {
    static TABLE: std::sync::OnceLock<Vec<Prop>> = std::sync::OnceLock::new();
    TABLE.get_or_init(|| {
        let mut v = vec![
            prop("crop.left", "Left", 0.0, 100.0, 0.0, " %", Group::Effect),
            prop("crop.right", "Right", 0.0, 100.0, 0.0, " %", Group::Effect),
            prop("crop.top", "Top", 0.0, 100.0, 0.0, " %", Group::Effect),
            prop("crop.bottom", "Bottom", 0.0, 100.0, 0.0, " %", Group::Effect),
            prop("crop.feather", "Edge feather", 0.0, 100.0, 0.0, " %", Group::Effect),
        ];
        for n in 0..MAX_MASKS {
            for (field, label, min, max, neutral, suffix) in MASK_FIELDS {
                // A fixed table, made once: the names live as long as the program.
                let name: &'static str = Box::leak(format!("mask.{n}.{field}").into_boxed_str());
                v.push(prop(name, label, min, max, neutral, suffix, Group::Effect));
            }
        }
        const PINS: [&str; 8] = [
            "Upper left corner, right",
            "Upper left corner, down",
            "Upper right corner, right",
            "Upper right corner, down",
            "Lower right corner, right",
            "Lower right corner, down",
            "Lower left corner, right",
            "Lower left corner, down",
        ];
        let most = splice_model::pin::MOST;
        let pins = crate::pin_ui::names().into_iter().zip(PINS);
        v.extend(pins.map(|(name, label)| prop(name, label, -most, most, 0.0, " %", Group::Effect)));
        v
    })
}

/// A mask's keyframeable fields: (name, label, min, max, default, suffix), in the reference's
/// order (`effects-ui.js` `MASK_LABELS`); then what a depth mask has instead of a place.
pub const MASK_FIELDS: [(&str, &str, f64, f64, f64, &str); 11] = [
    ("x", "Centre X", -100.0, 200.0, 50.0, " %"),
    ("y", "Centre Y", -100.0, 200.0, 50.0, " %"),
    ("width", "Width", 0.0, 400.0, 50.0, " %"),
    ("height", "Height", 0.0, 400.0, 50.0, " %"),
    ("rotation", "Rotation", -360.0, 360.0, 0.0, "°"),
    ("feather", "Feather", 0.0, 100.0, 0.0, " %"),
    ("expansion", "Expansion", -100.0, 100.0, 0.0, " %"),
    ("opacity", "Opacity", 0.0, 100.0, 100.0, " %"),
    ("near", "Near", 0.0, 100.0, 0.0, " %"),
    ("far", "Far", 0.0, 100.0, 100.0, " %"),
    ("softness", "Softness", 0.0, 100.0, 0.0, " %"),
];

/// Which of them a mask of `shape` has, in the panels' order.
pub fn mask_fields(shape: &str) -> &'static [&'static str] {
    match shape {
        splice_model::maps::DEPTH => &["near", "far", "softness", "feather", "expansion", "opacity"],
        splice_model::maps::SUBJECT => &["feather", "expansion", "opacity"],
        _ => &["x", "y", "width", "height", "rotation", "feather", "expansion", "opacity"],
    }
}

/// The keyframeable crop fields' property names, in the panel's order.
pub const CROP_FIELDS: [&str; 5] = ["crop.left", "crop.right", "crop.top", "crop.bottom", "crop.feather"];

/// Mask `n`'s property for `field` (`x`, `y`, ...).
pub fn mask_prop(n: usize, field: &str) -> Option<&'static Prop> {
    prop_named(&format!("mask.{n}.{field}"))
}

fn mask_field<'a>(m: &'a mut splice_model::schema::Mask, field: &str) -> Option<&'a mut Option<f64>> {
    Some(match field {
        "x" => &mut m.x,
        "y" => &mut m.y,
        "width" => &mut m.width,
        "height" => &mut m.height,
        "rotation" => &mut m.rotation,
        "feather" => &mut m.feather,
        "expansion" => &mut m.expansion,
        "opacity" => &mut m.opacity,
        "near" => &mut m.near,
        "far" => &mut m.far,
        "softness" => &mut m.softness,
        _ => return None,
    })
}

fn crop_field<'a>(c: &'a mut splice_model::schema::Crop, field: &str) -> Option<&'a mut Option<f64>> {
    Some(match field {
        "left" => &mut c.left,
        "right" => &mut c.right,
        "top" => &mut c.top,
        "bottom" => &mut c.bottom,
        "feather" => &mut c.feather,
        _ => return None,
    })
}

/// An effect value's field on the clip (`None`: the clip has no such crop or mask).
fn effect_value(c: &Clip, name: &str) -> Option<f64> {
    if let Some(f) = splice_model::pin::parse_key(name) {
        return *c.corner_pin.clone()?.field(f)?;
    }
    let fx = c.effects.as_ref()?;
    let mut parts = name.split('.');
    match (parts.next()?, parts.next()?, parts.next()) {
        ("crop", field, None) => {
            let mut crop = fx.crop.clone()?;
            *crop_field(&mut crop, field)?
        }
        ("mask", n, Some(field)) => {
            let mut m = fx.masks.as_ref()?.get(n.parse::<usize>().ok()?)?.clone();
            *mask_field(&mut m, field)?
        }
        _ => None,
    }
}

/// Sets an effect value's field (absent when it is the default); a crop is made if there is
/// none, a mask must exist.
fn set_effect_value(c: &mut Clip, name: &str, stored: Option<f64>) {
    if let Some(f) = splice_model::pin::parse_key(name) {
        let mut pin = c.corner_pin.take().unwrap_or_default();
        if let Some(v) = pin.field(f) {
            *v = stored;
        }
        c.corner_pin = (pin != Default::default()).then_some(pin);
        return;
    }
    let mut parts = name.split('.');
    let (Some(kind), Some(a), b) = (parts.next(), parts.next(), parts.next()) else { return };
    let fx = c.effects.get_or_insert_with(Default::default);
    match (kind, b) {
        ("crop", None) => {
            if let Some(f) = crop_field(fx.crop.get_or_insert_with(Default::default), a) {
                *f = stored;
            }
        }
        ("mask", Some(field)) => {
            if let Some(m) = a.parse::<usize>().ok().and_then(|n| fx.masks.as_mut()?.get_mut(n))
                && let Some(f) = mask_field(m, field)
            {
                *f = stored;
            }
        }
        _ => {}
    }
}

/// Keyframe easing choices: (project name, label). `None` is linear.
pub const EASINGS: [(Option<&str>, &str); 6] = [
    (None, "Linear"),
    (Some("hold"), "Hold"),
    (Some("easeIn"), "Ease in"),
    (Some("easeOut"), "Ease out"),
    (Some("easeInOut"), "Ease in and out"),
    (Some("bezier"), "Bezier"),
];

/// The clip's own (unanimated) value of a property.
pub fn static_value(c: &Clip, p: &Prop) -> f64 {
    let t = c.transform.as_ref();
    let g = c.color.as_ref();
    let v = match p.name {
        "opacity" => c.opacity,
        "scale" => t.and_then(|t| t.scale),
        "x" => t.and_then(|t| t.x),
        "y" => t.and_then(|t| t.y),
        "rotation" => t.and_then(|t| t.rotation),
        "volume" => c.volume,
        "exposure" => g.and_then(|g| g.exposure),
        "temperature" => g.and_then(|g| g.temperature),
        "tint" => g.and_then(|g| g.tint),
        "brightness" => g.and_then(|g| g.brightness),
        "contrast" => g.and_then(|g| g.contrast),
        "saturation" => g.and_then(|g| g.saturation),
        name if splice_model::grade::is_key(name) => g.and_then(|g| g.tone(name)),
        name if p.group == Group::Effect => effect_value(c, name),
        name if p.group == Group::Secondary => {
            secondary::parse_key(name).and_then(|(id, field)| secondary::find(c, id)?.value(field))
        }
        name if p.group == Group::Finish => crate::finish_ui::field_of(name).and_then(|f| c.finish.as_ref()?.value(f)),
        _ => None,
    };
    v.unwrap_or(p.neutral)
}

/// Sets the clip's own value of a property (the neutral value is stored as absent).
pub fn set_static(c: &mut Clip, p: &Prop, v: f64) {
    let v = v.clamp(p.min, p.max);
    let stored = ((v - p.neutral).abs() > 1e-9).then_some(v);
    match p.group {
        Group::Picture if p.name == "opacity" => c.opacity = stored,
        Group::Picture => {
            let mut t = c.transform.clone().unwrap_or(Transform {
                scale: None,
                x: None,
                y: None,
                rotation: None,
                extra: Default::default(),
            });
            match p.name {
                "scale" => t.scale = stored,
                "x" => t.x = stored,
                "y" => t.y = stored,
                _ => t.rotation = stored,
            }
            let empty =
                t.scale.is_none() && t.x.is_none() && t.y.is_none() && t.rotation.is_none() && t.extra.is_empty();
            c.transform = (!empty).then_some(t);
        }
        Group::Sound => c.volume = stored,
        Group::Effect => set_effect_value(c, p.name, stored),
        Group::Secondary => {
            if let Some((id, field)) = secondary::parse_key(p.name)
                && let Some(s) = secondary::find_mut(c, id)
            {
                s.set(field, stored);
            }
        }
        Group::Finish => {
            if let Some(field) = crate::finish_ui::field_of(p.name) {
                splice_model::finish::edit(c, |f| f.set(field, stored));
            }
        }
        Group::Grade => {
            let mut g = c.color.clone().unwrap_or_default();
            match p.name {
                "exposure" => g.exposure = stored,
                "temperature" => g.temperature = stored,
                "tint" => g.tint = stored,
                "brightness" => g.brightness = stored,
                "contrast" => g.contrast = stored,
                "saturation" => g.saturation = stored,
                name => {
                    if let Some(v) = g.tone_mut(name) {
                        *v = stored;
                    }
                }
            }
            c.color = tidy(Some(g));
        }
    }
}

/// The property's keyframes (time order).
pub fn keys<'a>(c: &'a Clip, p: &Prop) -> &'a [Keyframe] {
    c.keyframes.as_ref().and_then(|k| k.get(p.name)).map(Vec::as_slice).unwrap_or(&[])
}

/// What is said when a keyframe would be set while the playhead is not over the clip.
pub const KEY_OFF_CLIP: &str = "Move the playhead over the clip to set a keyframe there.";

/// Whether `after` has a keyframe that `before` has not (a key added, or one moved or changed in
/// value; its easing is no new key): a key written by clip-local time.
pub fn keys_written(before: &Clip, after: &Clip) -> bool {
    let Some(now) = after.keyframes.as_ref() else { return false };
    now.iter().any(|(name, list)| {
        let old = before.keyframes.as_ref().and_then(|k| k.get(name)).map(Vec::as_slice).unwrap_or(&[]);
        list.iter().any(|k| !old.iter().any(|o| o.time == k.time && o.value == k.value))
    })
}

/// Whether the property is animated.
pub fn animated(c: &Clip, p: &Prop) -> bool {
    !keys(c, p).is_empty()
}

/// The property's value at clip-local time `local`.
pub fn value_at(c: &Clip, p: &Prop, local: Time) -> f64 {
    let k = keys(c, p);
    if k.is_empty() {
        return static_value(c, p);
    }
    let points: Vec<Point> = k.iter().map(Point::of).collect();
    curve_value(&points, local.as_secs_f64(), static_value(c, p))
}

fn near(a: Time, b: Time, frame: Time) -> bool {
    let d = if a > b { a - b } else { b - a };
    d.as_secs_f64() * 2.0 < frame.as_secs_f64()
}

fn list_mut<'a>(c: &'a mut Clip, p: &Prop) -> &'a mut Vec<Keyframe> {
    c.keyframes.get_or_insert_with(Default::default).entry(p.name.to_string()).or_default()
}

fn drop_empty(c: &mut Clip, p: &Prop) {
    if let Some(k) = c.keyframes.as_mut() {
        if k.get(p.name).is_some_and(Vec::is_empty) {
            k.shift_remove(p.name);
        }
        if k.is_empty() {
            c.keyframes = None;
        }
    }
}

/// The key at `local` (within half a frame), if any.
pub fn key_index(c: &Clip, p: &Prop, local: Time, frame: Time) -> Option<usize> {
    keys(c, p).iter().position(|k| near(k.time, local, frame))
}

/// Adds or moves a keyframe to `value` at `local` (a key within half a frame is replaced,
/// keeping its easing).
pub fn set_key(c: &mut Clip, p: &Prop, local: Time, value: f64, frame: Time) {
    let value = value.clamp(p.min, p.max);
    let i = key_index(c, p, local, frame);
    corner_put(c, p, local);
    let list = list_mut(c, p);
    match i {
        Some(i) => list[i].value = value,
        None => {
            let at = list.partition_point(|k| k.time < local);
            list.insert(
                at,
                Keyframe {
                    time: local,
                    value,
                    interp: None,
                    in_handle: None,
                    out_handle: None,
                    ease: None,
                    extra: Default::default(),
                },
            );
        }
    }
}

/// Removes the keyframe at `local`; the last one leaves the property at the value it had there.
pub fn remove_key(c: &mut Clip, p: &Prop, local: Time, frame: Time) -> bool {
    let Some(i) = key_index(c, p, local, frame) else { return false };
    let value = value_at(c, p, local);
    list_mut(c, p).remove(i);
    if keys(c, p).is_empty() {
        set_static(c, p, value);
    }
    drop_empty(c, p);
    if splice_model::pin::parse_key(p.name).is_some() {
        splice_model::pin::taken(c, local);
    }
    true
}

/// Animation on (a key with the value at `local`) or off (every key removed; the property keeps
/// the value it has at `local`), as an editor's stopwatch.
pub fn set_animated(c: &mut Clip, p: &Prop, on: bool, local: Time, frame: Time) {
    let value = value_at(c, p, local);
    if on {
        if !animated(c, p) {
            set_key(c, p, local, value, frame);
        }
    } else {
        if let Some(k) = c.keyframes.as_mut() {
            k.shift_remove(p.name);
        }
        drop_empty(c, p);
        set_static(c, p, value);
    }
}

/// Puts a picture's scale, position and rotation back, with their keyframes (opacity is left).
pub fn reset_position(c: &mut Clip) {
    for name in ["scale", "x", "y", "rotation"] {
        let p = prop_named(name).expect("a property of every picture");
        if let Some(k) = c.keyframes.as_mut() {
            k.shift_remove(name);
        }
        drop_empty(c, p);
        set_static(c, p, p.neutral);
    }
}

/// Sets a property at `local`: a keyframe once it is animated, the clip's own value otherwise.
pub fn set_value(c: &mut Clip, p: &Prop, local: Time, value: f64, frame: Time) {
    if animated(c, p) {
        set_key(c, p, local, value, frame);
    } else {
        corner_put(c, p, local);
        set_static(c, p, value);
    }
}

/// Where one of a clip's corners is put by the user, they do not go along with what they follow.
fn corner_put(c: &mut Clip, p: &Prop, local: Time) {
    if splice_model::pin::parse_key(p.name).is_some() {
        splice_model::pin::by_hand(c, local);
    }
}

/// The easing of the key at `local` (the segment that starts there).
pub fn set_easing(c: &mut Clip, p: &Prop, local: Time, frame: Time, easing: Option<&str>) -> bool {
    let Some(i) = key_index(c, p, local, frame) else { return false };
    let k = &mut list_mut(c, p)[i];
    k.interp = easing.map(str::to_string);
    k.ease = None;
    true
}

/// The nearest key time before (`forward == false`) or after `local`, of one property or (with
/// `None`) of any.
pub fn neighbour(c: &Clip, p: Option<&Prop>, local: Time, forward: bool, frame: Time) -> Option<Time> {
    let times = key_times(c, p);
    if forward {
        times.into_iter().find(|t| *t > local && !near(*t, local, frame))
    } else {
        times.into_iter().rev().find(|t| *t < local && !near(*t, local, frame))
    }
}

/// Every key time of a property (or, with `None`, of every property of [`PROPS`]), in order.
pub fn key_times(c: &Clip, p: Option<&Prop>) -> Vec<Time> {
    let mut t: Vec<Time> = match p {
        Some(p) => keys(c, p).iter().map(|k| k.time).collect(),
        None => PROPS.iter().flat_map(|p| keys(c, p).iter().map(|k| k.time)).collect(),
    };
    t.sort();
    t.dedup();
    t
}

/// A clip's grade with `f` applied, tidied.
pub fn with_grade(c: &Clip, f: impl FnOnce(&mut ClipColor)) -> Option<ClipColor> {
    let mut g = c.color.clone().unwrap_or_default();
    f(&mut g);
    tidy(Some(g))
}

/// What "copy grade" keeps: the grade and the grade's keyframes.
#[derive(Clone, Debug, PartialEq)]
pub struct GradeCopy {
    pub color: Option<ClipColor>,
    pub keys: Vec<(String, Vec<Keyframe>)>,
}

/// Whether a keyframe list is the grade's: a primary control's or a secondary correction's.
pub(crate) fn is_grade_key(name: &str) -> bool {
    name.starts_with(secondary::PREFIX) || PROPS.iter().any(|p| p.group == Group::Grade && p.name == name)
}

/// Copies a clip's grade.
pub fn copy_grade(c: &Clip) -> GradeCopy {
    let all = c.keyframes.iter().flatten();
    let keys = all.filter(|(n, _)| is_grade_key(n)).map(|(n, k)| (n.clone(), k.clone())).collect();
    GradeCopy { color: c.color.clone(), keys }
}

/// Pastes a copied grade over a clip's own (its grade keyframes are replaced too).
pub fn paste_grade(c: &mut Clip, g: &GradeCopy) {
    c.color = g.color.clone();
    if let Some(k) = c.keyframes.as_mut() {
        k.retain(|name, _| !is_grade_key(name));
    }
    for (name, list) in &g.keys {
        c.keyframes.get_or_insert_with(Default::default).insert(name.clone(), list.clone());
    }
    if c.keyframes.as_ref().is_some_and(|k| k.is_empty()) {
        c.keyframes = None;
    }
}

/// A shared LUT for a clip's look (shared so the engine's LUT cache keys on one copy).
pub fn shared(l: Lut) -> Arc<Lut> {
    Arc::new(l)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reset (a paste of an empty grade) takes the keys of the primary controls and of the
    /// secondary corrections, and no others.
    #[test]
    fn an_empty_grade_pasted_takes_every_grade_key_and_no_other() {
        let key = |v: f64| serde_json::json!([{"time": "0", "value": v}, {"time": "1", "value": v + 1.0}]);
        let mut c: Clip = serde_json::from_value(serde_json::json!({
            "id": "c", "mediaId": "m", "type": "video", "track": 1, "start": "0", "duration": "2", "in": "0",
            "keyframes": {"exposure": key(0.0), "secondary.1.exposure": key(0.0), "opacity": key(50.0), "crop.left": key(5.0)}
        }))
        .unwrap();
        paste_grade(&mut c, &GradeCopy { color: None, keys: Vec::new() });
        let left: Vec<&str> = c.keyframes.iter().flatten().map(|k| k.0.as_str()).collect();
        assert_eq!(left, ["opacity", "crop.left"]);
    }

    #[test]
    fn cube_3d_and_1d() {
        let text = "TITLE \"x\"\n# c\nLUT_3D_SIZE 2\nDOMAIN_MIN 0 0 0\nDOMAIN_MAX 1 1 1\n\
                    0 0 0\n1 0 0\n0 1 0\n1 1 0\n0 0 1\n1 0 1\n0 1 1\n1 1 1\n";
        let l = parse_cube(text, "id").unwrap();
        assert_eq!(l.size, 2);
        assert_eq!(l.data.len(), 24);
        assert!(l.curve.is_none());
        assert_eq!(lut_title(&l), "id");
        let one = "LUT_1D_SIZE 3\r\n0 0 0\r\n0.25 0.5 0.75\r\n1 1 1\r\n";
        let l = parse_cube(one, "one").unwrap();
        assert_eq!(l.size, 3);
        assert_eq!(l.curve.as_ref().unwrap().size, 3);
        // Lattice point (r=1, g=0, b=2): red curve at 1, green at 0, blue at 2.
        let i = (2 * 9 + 1) * 3;
        assert_eq!(&l.data[i..i + 3], &[0.25, 0.0, 1.0]);
    }

    #[test]
    fn cube_refusals() {
        let bad = |t: &str| parse_cube(t, "x").unwrap_err();
        assert_eq!(bad("0 0 0\n"), "The LUT size must appear before its samples.");
        assert_eq!(bad("LUT_3D_SIZE 1\n"), "Use a 3D LUT with 2–65 points per axis.");
        assert_eq!(bad("LUT_3D_SIZE 2\n0 0 0\n"), "The LUT sample count does not match its size.");
        assert_eq!(bad("LUT_1D_SIZE 2\n0 0 0x1\n1 1 1\n"), "Invalid LUT color sample.");
        assert_eq!(bad("LUT_1D_SIZE 2\n0 0 9\n1 1 1\n"), "Invalid LUT color sample.");
        assert_eq!(bad("LUT_1D_SIZE 2\nLUT_3D_SIZE 2\n"), "Use one LUT_3D_SIZE or LUT_1D_SIZE line.");
        assert_eq!(bad("DOMAIN_MIN 1 1 1\nLUT_1D_SIZE 2\n0 0 0\n1 1 1\n"), "The LUT domain has no usable range.");
        // (No range left with the precision the picture is drawn with.)
        let close = "LUT_1D_SIZE 2\nDOMAIN_MIN 1 0 0\nDOMAIN_MAX 1.00000001 1 1\n0 0 0\n1 1 1\n";
        assert_eq!(bad(close), "The LUT domain has no usable range.");
        assert_eq!(bad("LUT_1D_SIZE 2\n0 0 0\n1 1 1\n1 1 1\n"), "The LUT has too many samples.");
        assert!(number("inf").is_none() && number("0x10").is_none() && number("").is_none() && number(".").is_none());
        assert_eq!(number("-1.5e-2"), Some(-0.015));
        assert_eq!(number(".5"), Some(0.5));
    }
}
