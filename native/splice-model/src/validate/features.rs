//! The per-feature validators `validateProject` calls, ported word for word:
//! `effects.js` (`validateEffects`, `validateKeyframes`, `validateEffectsSource`),
//! `color-grade.js` (`validateGrade`, `keyTimes`), `audio-dsp.js` (`validateFx`,
//! `validateAutomation`), `lut.js` (`validate`) and `raw-inspector.js` (`validateRawSettings`).
//!
//! Each returns the bare message the reference throws; `validate::project` wraps it with the
//! code and any prefix the reference adds.

use serde_json::Value;

use crate::js::{self, array, finite, get, has, integer, nullish, plain_object, string};

type Msg = std::result::Result<(), String>;

fn fail(message: impl Into<String>) -> Msg {
    Err(message.into())
}

// ------------------------------------------------------------------ effects.js

const INTERPOLATIONS: [&str; 6] = ["linear", "hold", "easeIn", "easeOut", "easeInOut", "bezier"];
/// Blend modes a clip can use.
pub const BLEND_MODES: [&str; 10] =
    ["normal", "multiply", "screen", "overlay", "add", "darken", "lighten", "softLight", "hardLight", "difference"];
const MASK_SHAPES: [&str; 5] = ["rectangle", "ellipse", "polygon", crate::maps::DEPTH, crate::maps::SUBJECT];
/// Masks per clip.
pub const MAX_MASKS: usize = 8;
const MAX_POLYGON_POINTS: usize = 16;
const SPEED_AUDIO: [&str; 3] = ["pitch", "varispeed", "mute"];
pub(crate) const MASK_PROPS: [(&str, f64, f64); 8] = [
    ("x", -100.0, 200.0),
    ("y", -100.0, 200.0),
    ("width", 0.0, 400.0),
    ("height", 0.0, 400.0),
    ("rotation", -360.0, 360.0),
    ("feather", 0.0, 100.0),
    ("expansion", -100.0, 100.0),
    ("opacity", 0.0, 100.0),
];
const CROP_PROPS: [(&str, f64, f64); 5] =
    [("left", 0.0, 100.0), ("right", 0.0, 100.0), ("top", 0.0, 100.0), ("bottom", 0.0, 100.0), ("feather", 0.0, 100.0)];
const KEY_PROPS: [(&str, f64, f64); 5] = [
    ("similarity", 0.0, 100.0),
    ("smoothness", 0.0, 100.0),
    ("spill", 0.0, 100.0),
    ("choke", 0.0, 100.0),
    ("feather", 0.0, 100.0),
];
const STABILIZE_PROPS: [(&str, f64, f64); 4] =
    [("smoothing", 1.0, 120.0), ("maxShift", -1.0, 500.0), ("zoom", -50.0, 100.0), ("autoZoom", 0.0, 2.0)];

/// The reference's `finite(value, label, low, high)`.
fn bounded(value: Option<&Value>, label: &str, low: f64, high: f64) -> Msg {
    match finite(value) {
        Some(n) if n >= low && n <= high => Ok(()),
        _ => fail(format!("Invalid {label}")),
    }
}

fn in_range(value: Option<&Value>, low: f64, high: f64) -> bool {
    finite(value).is_some_and(|n| n >= low && n <= high)
}

/// Bounds of an effect keyframe property (`KEY_BOUNDS`): speed, crop.*, mask.N.*.
fn key_bounds(key: &str) -> Option<(f64, f64)> {
    if key == "speed" {
        return Some((0.0, 1600.0));
    }
    if let Some(name) = key.strip_prefix("crop.") {
        return CROP_PROPS.iter().find(|p| p.0 == name).map(|p| (p.1, p.2));
    }
    let rest = key.strip_prefix("mask.")?;
    let (index, name) = rest.split_once('.')?;
    let index: usize = index.parse().ok().filter(|_| index == "0" || !index.starts_with('0'))?;
    if index >= MAX_MASKS {
        return None;
    }
    MASK_PROPS.iter().chain(&crate::maps::FIELDS).find(|p| p.0 == name).map(|p| (p.1, p.2))
}

pub(crate) fn validate_point_shape(point: &Value, label: &str) -> Msg {
    if !nullish(get(point, "interp")) && !string(get(point, "interp")).is_some_and(|s| INTERPOLATIONS.contains(&s)) {
        return fail(format!("Invalid {label} keyframe interpolation"));
    }
    for name in ["inHandle", "outHandle"] {
        let handle = get(point, name);
        if nullish(handle) {
            continue;
        }
        match array(handle) {
            Some(h) if h.len() == 2 => {
                bounded(h.first(), &format!("{label} keyframe {name}"), 0.0, 1.0)?;
                bounded(h.get(1), &format!("{label} keyframe {name}"), -2.0, 3.0)?;
            }
            _ => return fail(format!("Invalid {label} keyframe {name}")),
        }
    }
    if has(point, "ease") && js::boolean(get(point, "ease")).is_none() {
        return fail(format!("Invalid {label} keyframe: ease must be true or false"));
    }
    Ok(())
}

fn slice40(key: &str) -> String {
    key.chars().take(40).collect()
}

/// `validateKeyframes`: interpolation fields of every keyframe, and bounds of effect keys.
pub fn validate_keyframes(keyframes: Option<&Value>) -> Msg {
    let Some(object) = plain_object(keyframes) else { return Ok(()) };
    for (key, points) in object {
        let list = array(Some(points)).map(Vec::as_slice).unwrap_or(&[]);
        for point in list {
            validate_point_shape(point, key)?;
        }
        let Some((low, high)) = key_bounds(key) else {
            if key.starts_with("mask.") || key.starts_with("crop.") {
                let is_mask = key
                    .strip_prefix("mask.")
                    .and_then(|r| r.split_once('.'))
                    .is_some_and(|(n, _)| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
                return fail(if is_mask {
                    format!("Invalid keyframes: {} (a clip has at most {MAX_MASKS} masks)", slice40(key))
                } else {
                    format!("Invalid keyframes: {}", slice40(key))
                });
            }
            continue;
        };
        if list.len() > 100 {
            return fail(format!("A clip has more than 100 {key} keyframes, the export limit"));
        }
        for point in list {
            bounded(get(point, "time"), &format!("{key} keyframe time"), 0.0, 48.0 * 3600.0)?;
            bounded(get(point, "value"), &format!("{key} keyframe value"), low, high)?;
        }
    }
    Ok(())
}

fn flag(section: &Value, name: &str, label: &str) -> Msg {
    if has(section, name) && js::boolean(get(section, name)).is_none() {
        return fail(format!("Invalid {label} {name}"));
    }
    Ok(())
}

/// `section(value, label)`: null passes (and is skipped), a non-object fails.
fn section<'a>(value: Option<&'a Value>, label: &str) -> std::result::Result<Option<&'a Value>, String> {
    if nullish(value) {
        return Ok(None);
    }
    if plain_object(value).is_none() {
        return Err(format!("Invalid {label}"));
    }
    Ok(value.filter(|v| js::truthy(Some(v))))
}

fn props(section: &Value, list: &[(&str, f64, f64)], prefix: &str) -> Msg {
    for (name, low, high) in list {
        if has(section, name) {
            bounded(get(section, name), &format!("{prefix}{name}"), *low, *high)?;
        }
    }
    Ok(())
}

fn number_or_zero(value: Option<&Value>) -> f64 {
    // `(crop.left || 0)`: a falsy value counts as 0; a number counts as itself.
    finite(value).unwrap_or(0.0)
}

/// One mask of a clip's effects, or a secondary correction's window; `n` says which in the
/// messages (" 2").
pub(crate) fn validate_mask(mask: &Value, n: &str) -> Msg {
    let shape = string(get(mask, "shape"));
    if !js::truthy(Some(mask)) || !js::typeof_object(Some(mask)) || !shape.is_some_and(|s| MASK_SHAPES.contains(&s)) {
        return fail(format!("Invalid mask{n}"));
    }
    props(mask, &MASK_PROPS, &format!("mask{n} "))?;
    flag(mask, "invert", "mask")?;
    flag(mask, "enabled", "mask")?;
    crate::maps::validate(mask, shape.unwrap_or_default(), n)?;
    if shape == Some("polygon") {
        let points = array(get(mask, "points")).filter(|p| p.len() >= 3 && p.len() <= MAX_POLYGON_POINTS);
        let Some(points) = points else {
            return fail(format!("A polygon mask has 3 to {MAX_POLYGON_POINTS} points"));
        };
        for point in points {
            let Some(pair) = point.as_array().filter(|p| p.len() == 2) else {
                return fail(format!("Invalid mask{n} point"));
            };
            bounded(pair.first(), "mask point", -200.0, 200.0)?;
            bounded(pair.get(1), "mask point", -200.0, 200.0)?;
        }
    }
    if let Some(follow) = get(mask, "follow") {
        crate::follow::validate(follow, &format!("mask{n} "))?;
        if get(mask, "track").is_some() {
            return fail(format!("Mask{n} has a track and follows another: it can do one of them"));
        }
    }
    match get(mask, "track") {
        Some(track) => crate::track::validate(track, &format!("mask{n} ")),
        None => Ok(()),
    }
}

/// `validateEffects`.
pub fn validate_effects(effects: Option<&Value>) -> Msg {
    if nullish(effects) {
        return Ok(());
    }
    let Some(object) = plain_object(effects) else { return fail("Invalid clip effects") };
    let effects = effects.expect("present");
    const ALLOWED: [&str; 7] = ["crop", "masks", "key", "blend", "stabilize", "speedAudio", "bypass"];
    let unknown: Vec<&str> = object.keys().map(String::as_str).filter(|k| !ALLOWED.contains(k)).collect();
    if !unknown.is_empty() {
        return fail(format!("Unknown clip effect: {}", unknown.join(", ")));
    }
    flag(effects, "bypass", "effects")?;
    if let Some(crop) = section(get(effects, "crop"), "crop")? {
        props(crop, &CROP_PROPS, "crop ")?;
        flag(crop, "enabled", "crop")?;
        if number_or_zero(get(crop, "left")) + number_or_zero(get(crop, "right")) > 100.0
            || number_or_zero(get(crop, "top")) + number_or_zero(get(crop, "bottom")) > 100.0
        {
            return fail("The crop removes more than the whole picture");
        }
    }
    let masks = get(effects, "masks");
    if !nullish(masks) {
        let Some(list) = array(masks).filter(|l| l.len() <= MAX_MASKS) else {
            return fail(format!("A clip has at most {MAX_MASKS} masks"));
        };
        for (number, mask) in list.iter().enumerate() {
            validate_mask(mask, &format!(" {}", number + 1))?;
        }
    }
    if let Some(key) = section(get(effects, "key"), "chroma key")? {
        if has(key, "color") {
            let ok = string(get(key, "color"))
                .is_some_and(|c| c.len() == 7 && c.starts_with('#') && c[1..].bytes().all(|b| b.is_ascii_hexdigit()));
            if !ok {
                return fail("Invalid key color");
            }
        }
        props(key, &KEY_PROPS, "key ")?;
        flag(key, "invert", "key")?;
        flag(key, "enabled", "key")?;
    }
    let blend = get(effects, "blend");
    if !nullish(blend) && !string(blend).is_some_and(|b| BLEND_MODES.contains(&b)) {
        return fail("Invalid blend mode");
    }
    if let Some(stabilize) = section(get(effects, "stabilize"), "stabilization")? {
        let analysis = get(stabilize, "analysis");
        if !nullish(analysis)
            && !string(analysis)
                .is_some_and(|a| a.len() == 32 && a.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
        {
            return fail("Invalid stabilization analysis");
        }
        props(stabilize, &STABILIZE_PROPS, "stabilization ")?;
        if has(stabilize, "autoZoom") && integer(get(stabilize, "autoZoom")).is_none() {
            return fail("Invalid stabilization autoZoom");
        }
        flag(stabilize, "tripod", "stabilization")?;
        flag(stabilize, "enabled", "stabilization")?;
        let source = get(stabilize, "source");
        if !nullish(source) {
            let ok = array(source).is_some_and(|s| {
                s.len() == 2 && s.iter().all(|v| v.as_f64().is_some_and(|n| n >= 0.0)) && s[1].as_f64() > s[0].as_f64()
            });
            if !ok {
                return fail("Invalid stabilization source range");
            }
        }
    }
    let speed_audio = get(effects, "speedAudio");
    if !nullish(speed_audio) && !string(speed_audio).is_some_and(|s| SPEED_AUDIO.contains(&s)) {
        return fail("Invalid ramp audio mode");
    }
    Ok(())
}

/// The refusal for a speed ramp on a multicam clip.
pub const MULTICAM_RAMP: &str = "Speed ramps on multicam clips are not supported. Flatten the multicam clip first.";
/// The refusal for stabilizing a nested, multicam or generated clip.
pub const STABILIZE_SOURCE: &str = "Stabilize the clips inside a nested or multicam clip, or a video clip";
/// The refusal for stabilizing a camera RAW clip.
pub const STABILIZE_RAW: &str =
    "Splice cannot stabilize a camera RAW clip yet. Stabilize an exported copy of the clip instead.";

/// `validateEffectsSource`: effects a clip's media cannot take.
pub fn validate_effects_source(clip: &Value, item: Option<&Value>) -> Msg {
    let Some(item) = item else { return Ok(()) };
    if string(get(clip, "type")) != Some("video") {
        return Ok(());
    }
    let ramped = get(clip, "keyframes").and_then(|k| array(get(k, "speed"))).is_some_and(|s| !s.is_empty());
    if ramped && js::truthy(get(item, "multicam")) {
        return fail(MULTICAM_RAMP);
    }
    let stabilized = get(clip, "effects").is_some_and(|e| js::truthy(get(e, "stabilize")));
    if stabilized
        && (js::truthy(get(item, "nestedProject"))
            || js::truthy(get(item, "multicam"))
            || !nullish(get(item, "nativeGenerator")))
    {
        return fail(STABILIZE_SOURCE);
    }
    if stabilized && get(item, "raw") == Some(&Value::Bool(true)) {
        return fail(STABILIZE_RAW);
    }
    Ok(())
}

// ------------------------------------------------------------------ color-grade.js

pub(crate) const WHEELS: [(&str, f64, f64); 4] =
    [("lift", -1.0, 1.0), ("gamma", -1.0, 1.0), ("gain", 0.0, 4.0), ("offset", -1.0, 1.0)];
const CURVES: [&str; 4] = ["master", "red", "green", "blue"];
/// Grade controls a keyframe can animate, with their limits.
pub const ANIMATED: [(&str, f64, f64); 6] = [
    ("exposure", -4.0, 4.0),
    ("temperature", -100.0, 100.0),
    ("tint", -100.0, 100.0),
    ("brightness", 0.0, 200.0),
    ("contrast", 0.0, 200.0),
    ("saturation", 0.0, 200.0),
];

fn grade_fail(message: impl std::fmt::Display) -> Msg {
    fail(format!("Invalid clip grade: {message}"))
}

fn check_points(points: Option<&Value>, name: &str, y_high: f64) -> Msg {
    let Some(list) = array(points).filter(|l| l.len() <= 16) else {
        return grade_fail(format!("{name} has more than 16 points"));
    };
    let mut last = -1.0;
    for point in list {
        let pair = point.as_array().filter(|p| p.len() == 2);
        let ok = pair.is_some_and(|p| in_range(p.first(), 0.0, 1.0) && in_range(p.get(1), 0.0, y_high));
        if !ok {
            return grade_fail(format!("{name} point"));
        }
        let x = pair.expect("checked")[0].as_f64().expect("checked");
        if x <= last {
            return grade_fail(format!("{name} points must be in increasing order"));
        }
        last = x;
    }
    Ok(())
}

/// `validateGrade` (clip.color.grade). Unknown keys are allowed.
pub fn validate_grade(grade: Option<&Value>) -> Msg {
    if nullish(grade) {
        return Ok(());
    }
    if plain_object(grade).is_none() {
        return grade_fail("not an object");
    }
    let grade = grade.expect("present");
    for (name, low, high) in WHEELS {
        let Some(value) = get(grade, name) else { continue };
        let ok = value.as_array().is_some_and(|w| w.len() == 4 && w.iter().all(|v| in_range(Some(v), low, high)));
        if !ok {
            return grade_fail(name);
        }
    }
    if get(grade, "pivot").is_some() && !in_range(get(grade, "pivot"), 0.05, 0.95) {
        return grade_fail("pivot");
    }
    if get(grade, "bypass").is_some() && js::boolean(get(grade, "bypass")).is_none() {
        return grade_fail("bypass");
    }
    if let Some(curves) = get(grade, "curves") {
        let Some(object) = plain_object(Some(curves)) else { return grade_fail("curves") };
        for (key, points) in object {
            if !CURVES.contains(&key.as_str()) {
                return grade_fail("curve name");
            }
            check_points(Some(points), &format!("{key} curve"), 1.0)?;
            if points.as_array().is_some_and(|p| p.len() == 1) {
                return grade_fail(format!("{key} curve needs two points"));
            }
        }
    }
    if let Some(hue_sat) = get(grade, "hueSat") {
        check_points(Some(hue_sat), "hue vs saturation", 2.0)?;
        if hue_sat.as_array().is_some_and(|p| p.iter().any(|point| point[0].as_f64().unwrap_or(0.0) >= 1.0)) {
            return grade_fail("hue vs saturation hue");
        }
    }
    Ok(())
}

/// The distinct times of the grade keyframes the reference has (of a list it would take).
pub(crate) fn grade_key_times(keyframes: Option<&Value>) -> Vec<f64> {
    let lists = ANIMATED.iter().filter_map(|a| array(keyframes.and_then(|k| get(k, a.0))));
    let mut times: Vec<f64> = lists.flatten().filter_map(|p| finite(get(p, "time"))).collect();
    times.sort_by(f64::total_cmp);
    times.dedup();
    times
}

/// `keyTimes`: at most 16 keyframes per grade control and 16 distinct grade keyframe times.
pub fn validate_grade_key_times(keyframes: Option<&Value>) -> Msg {
    let mut times: Vec<f64> = Vec::new();
    for (key, low, high) in ANIMATED {
        let points = keyframes.and_then(|k| get(k, key)).filter(|v| !v.is_null());
        let list = match points {
            None => continue,
            Some(p) => match p.as_array() {
                Some(list) if list.len() <= 16 => list,
                _ => return grade_fail(format!("too many {key} keyframes")),
            },
        };
        for point in list {
            if !in_range(get(point, "time"), -1e9, 1e9) || !in_range(get(point, "value"), low, high) {
                return grade_fail(format!("{key} keyframe"));
            }
            let t = get(point, "time").and_then(Value::as_f64).expect("checked");
            if !times.contains(&t) {
                times.push(t);
            }
        }
    }
    if times.len() > 16 {
        return grade_fail("at most 16 distinct grade keyframe times");
    }
    Ok(())
}

// ------------------------------------------------------------------ audio-dsp.js

const EQ_TYPES: [&str; 5] = ["highpass", "lowpass", "lowshelf", "highshelf", "peak"];
/// Bounds of each audio effect setting (`BOUNDS`).
fn dsp_bounds(kind: &str) -> &'static [(&'static str, f64, f64)] {
    const KNEE: f64 = 18.061_799_739_838_87; // 20·log10(8)
    match kind {
        "comp" => &[
            ("threshold", -60.0, 0.0),
            ("ratio", 1.0, 20.0),
            ("attack", 0.01, 2000.0),
            ("release", 0.01, 9000.0),
            ("knee", 0.0, KNEE),
            ("makeup", 0.0, 36.0),
        ],
        "gate" => &[
            ("threshold", -80.0, 0.0),
            ("ratio", 1.0, 9000.0),
            ("attack", 0.01, 9000.0),
            ("release", 0.01, 9000.0),
            ("range", -90.0, 0.0),
        ],
        "denoise" => &[("amount", 1.0, 40.0), ("floor", -80.0, -20.0)],
        "band" => &[("freq", 20.0, 20000.0), ("q", 0.1, 18.0), ("gain", -24.0, 24.0)],
        _ => &[],
    }
}

/// Every audio effect kind a clip or track can carry.
pub const ALL_FX: [&str; 4] = ["eq", "comp", "gate", "denoise"];
/// The master bus carries EQ and compression only.
pub const MASTER_FX: [&str; 2] = ["eq", "comp"];

fn dsp_check(section: Option<&Value>, bounds: &[(&str, f64, f64)], label: &str) -> Msg {
    let Some(section) = plain_object(section).map(|_| section.expect("present")) else {
        return fail(format!("Invalid {label} settings"));
    };
    if get(section, "enabled").is_some() && js::boolean(get(section, "enabled")).is_none() {
        return fail(format!("Invalid {label} setting: enabled must be true or false"));
    }
    for (key, low, high) in bounds {
        if get(section, key).is_some() && !in_range(get(section, key), *low, *high) {
            return fail(format!(
                "Invalid {label} {key}: use a number from {} to {}",
                js::number_text(*low),
                js::fixed2_text(*high)
            ));
        }
    }
    Ok(())
}

/// The most a clip or track is boosted, dB ([`crate::schema::AudioFx::boost`]).
pub const MAX_BOOST_DB: f64 = 36.0;

/// A setting of a native sound effect: its key in the project, what a person calls it, its unit,
/// and its bounds. `needed`: the stage says how much it does, so it is refused without it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FxField {
    /// Its key in the project.
    pub key: &'static str,
    /// What a person calls it.
    pub name: &'static str,
    /// Its unit.
    pub unit: &'static str,
    /// The least it can be.
    pub min: f64,
    /// The most it can be.
    pub max: f64,
    /// The stage is refused without it.
    pub needed: bool,
}

const fn fx_field(
    key: &'static str,
    name: &'static str,
    unit: &'static str,
    range: (f64, f64),
    needed: bool,
) -> FxField {
    FxField { key, name, unit, min: range.0, max: range.1, needed }
}

/// The sound effects only Splice has (the reference knows neither their keys nor their messages):
/// key in `audioFx`, name, settings. The limiter is on the master bus too.
pub const NATIVE_FX: [(&str, &str, &[FxField]); 6] = [
    (
        "hum",
        "Hum removal",
        &[
            fx_field("frequency", "frequency", "Hz", (50.0, 60.0), false),
            fx_field("strength", "strength", "dB", (0.0, 60.0), true),
            fx_field("harmonics", "number of harmonics", "", (1.0, 20.0), false),
        ],
    ),
    ("pitch", "Pitch", &[fx_field("semitones", "shift", "semitones", (-12.0, 12.0), true)]),
    (
        "deess",
        "De-esser",
        &[
            fx_field("frequency", "frequency", "Hz", (2000.0, 12000.0), false),
            fx_field("threshold", "threshold", "dBFS", (-60.0, 0.0), false),
            fx_field("amount", "amount", "dB", (0.0, 24.0), true),
        ],
    ),
    (
        "echo",
        "Echo",
        &[
            fx_field("time", "time", "ms", (20.0, 2000.0), false),
            fx_field("feedback", "feedback", "%", (0.0, 90.0), false),
            fx_field("amount", "amount", "%", (0.0, 100.0), true),
        ],
    ),
    (
        "reverb",
        "Reverb",
        &[
            fx_field("amount", "amount", "%", (0.0, 100.0), true),
            fx_field("size", "size", "%", (0.0, 100.0), false),
            fx_field("damping", "damping", "%", (0.0, 100.0), false),
            fx_field("predelay", "pre-delay", "ms", (0.0, 200.0), false),
        ],
    ),
    (
        "limiter",
        "Limiter",
        &[
            fx_field("ceiling", "ceiling", "dBTP", (-24.0, 0.0), true),
            fx_field("release", "release", "ms", (1.0, 2000.0), false),
        ],
    ),
];

/// Whether the native effect `kind` can sit on the master bus.
pub fn native_on_master(kind: &str) -> bool {
    kind == "limiter"
}

/// Checks one native effect's settings.
fn native_fx(kind: &str, label: &str, fields: &[FxField], section: &Value) -> Msg {
    let Some(object) = plain_object(Some(section)) else {
        return fail(format!("{label} settings must be an object."));
    };
    if get(section, "enabled").is_some() && js::boolean(get(section, "enabled")).is_none() {
        return fail(format!("{label}: enabled is true or false."));
    }
    if let Some(k) = object.keys().find(|k| *k != "enabled" && !fields.iter().any(|f| f.key == *k)) {
        let known: Vec<&str> = fields.iter().map(|f| f.key).collect();
        return fail(format!("{label} has no setting {k:?}: use {}.", known.join(", ")));
    }
    for f in fields {
        let value = get(section, f.key);
        let unit = if f.unit.is_empty() { String::new() } else { format!(" {}", f.unit) };
        let range = match (kind, f.key) {
            ("hum", "frequency") => "50 or 60 Hz".to_string(),
            _ => format!("{} to {}{unit}", js::number_text(f.min), js::number_text(f.max)),
        };
        if value.is_none() && f.needed {
            return fail(format!("{label} needs its {} ({:?}): {range}.", f.name, f.key));
        }
        let whole = value.and_then(Value::as_f64).is_none_or(|v| v.fract() == 0.0);
        let bad = value.is_some() && !in_range(value, f.min, f.max)
            || kind == "hum" && f.key == "harmonics" && !whole
            || kind == "hum"
                && f.key == "frequency"
                && !value.and_then(Value::as_f64).is_none_or(|v| v == 50.0 || v == 60.0);
        if bad {
            let whole = if f.key == "harmonics" { ", a whole number" } else { "" };
            return fail(format!("{label} {} is {range}{whole}.", f.name));
        }
    }
    Ok(())
}

/// `validateFx(fx, kinds)`, and the native `boost` of clips and tracks (which the reference does
/// not know: its message names its own kinds).
pub fn validate_fx(fx: Option<&Value>, kinds: &[&str]) -> Msg {
    if nullish(fx) {
        return Ok(());
    }
    let boosts = kinds.contains(&"gate");
    let native = |k: &str| NATIVE_FX.iter().any(|(kind, ..)| *kind == k) && (boosts || native_on_master(k));
    let ok = plain_object(fx)
        .is_some_and(|o| o.keys().all(|k| kinds.contains(&k.as_str()) || (boosts && k == "boost") || native(k)));
    if !ok {
        return fail(format!("Invalid audio effects: use {}", kinds.join(", ")));
    }
    let fx = fx.expect("present");
    if get(fx, "boost").is_some() && !in_range(get(fx, "boost"), 0.0, MAX_BOOST_DB) {
        return fail(format!("Invalid boost: use a number from 0 to {}", js::number_text(MAX_BOOST_DB)));
    }
    if let Some(eq) = get(fx, "eq") {
        dsp_check(Some(eq), &[], "EQ")?;
        let Some(bands) = array(get(eq, "bands")).filter(|b| b.len() <= 8) else {
            return fail("Invalid EQ: use at most 8 bands");
        };
        for band in bands {
            dsp_check(Some(band), dsp_bounds("band"), "EQ band")?;
            if !string(get(band, "type")).is_some_and(|t| EQ_TYPES.contains(&t)) {
                return fail("Invalid EQ band type");
            }
            if finite(get(band, "freq")).is_none() {
                return fail("Invalid EQ band frequency");
            }
        }
    }
    for (kind, label) in [("comp", "compressor"), ("gate", "gate"), ("denoise", "de-noise")] {
        if let Some(section) = get(fx, kind) {
            dsp_check(Some(section), dsp_bounds(kind), label)?;
        }
    }
    for (kind, label, fields) in NATIVE_FX {
        if let Some(section) = get(fx, kind) {
            native_fx(kind, label, fields, section)?;
        }
    }
    Ok(())
}

/// `validateAutomation(points, low, high, limit, label)`.
pub fn validate_automation(points: Option<&Value>, low: f64, high: f64, limit: usize, label: &str) -> Msg {
    let Some(list) = array(points).filter(|l| l.len() <= limit) else {
        return fail(format!("Invalid {label} keyframes: at most {limit}"));
    };
    let mut times: Vec<f64> = Vec::new();
    for point in list {
        let time = finite(get(point, "time"));
        let ok = js::truthy(Some(point))
            && time.is_some_and(|t| t >= 0.0)
            && in_range(get(point, "value"), low, high)
            && (get(point, "ease").is_none() || js::boolean(get(point, "ease")).is_some())
            && !times.contains(&time.unwrap_or(f64::NAN));
        if !ok {
            return fail(format!(
                "Invalid {label} keyframe: value {} to {}, one per time",
                js::number_text(low),
                js::number_text(high)
            ));
        }
        if get(point, "duck").is_some_and(|d| !d.is_boolean()) {
            return fail(format!("In {label} keyframes, \"duck\" is true or false."));
        }
        times.push(time.expect("checked"));
    }
    Ok(())
}

// ------------------------------------------------------------------ lut.js

fn valid_domain(values: Option<&Value>) -> bool {
    array(values).is_some_and(|v| v.len() == 3 && v.iter().all(|x| x.as_f64().is_some_and(|n| n.abs() <= 16.0)))
}
fn valid_sample(value: &Value) -> bool {
    value.as_f64().is_some_and(|n| (-4.0..=4.0).contains(&n))
}

/// `SpliceLUT.validate(lut, intensity)`.
pub fn validate_lut(lut: &Value, intensity: f64) -> Msg {
    let size = integer(get(lut, "size"));
    let data = array(get(lut, "data"));
    let shape_ok = size.is_some_and(|s| (2.0..=65.0).contains(&s))
        && data.is_some_and(|d| d.len() as f64 == size.expect("checked").powi(3) * 3.0);
    if !shape_ok {
        return fail("Invalid project LUT.");
    }
    // Destructuring defaults apply to undefined only.
    let default_min = Value::from(vec![0, 0, 0]);
    let default_max = Value::from(vec![1, 1, 1]);
    let min = get(lut, "domainMin").unwrap_or(&default_min);
    let max = get(lut, "domainMax").unwrap_or(&default_max);
    if !valid_domain(Some(min))
        || !valid_domain(Some(max))
        || (0..3).any(|c| min[c].as_f64().expect("checked") >= max[c].as_f64().expect("checked"))
    {
        return fail("Invalid project LUT domain.");
    }
    if let Some(curve) = get(lut, "curve") {
        let curve_size = integer(get(curve, "size"));
        let ok = js::truthy(Some(curve))
            && curve_size.is_some_and(|s| (2.0..=65536.0).contains(&s))
            && array(get(curve, "data")).is_some_and(|d| d.len() as f64 == curve_size.expect("checked") * 3.0);
        if !ok {
            return fail("Invalid project 1D LUT.");
        }
    }
    if !data.expect("checked").iter().all(valid_sample) {
        return fail("Invalid 3D LUT sample.");
    }
    if let Some(curve) = get(lut, "curve")
        && !array(get(curve, "data")).expect("checked").iter().all(valid_sample)
    {
        return fail("Invalid 1D LUT sample.");
    }
    if !(0.0..=100.0).contains(&intensity) {
        return fail("Invalid LUT intensity.");
    }
    Ok(())
}

// ------------------------------------------------------------------ raw-inspector.js

const RAW_COLOR_SPACES: [&str; 7] =
    ["rec709", "linear", "rec2020", "bmd_wide_gamut_gen5", "red_wide_gamut", "arri_wide_gamut_3", "arri_wide_gamut_4"];
const RAW_GAMMAS: [&str; 8] =
    ["rec709", "linear", "cinemadng_log", "bmd_film_gen5", "bmd_extended_video", "log3g10", "arri_logc3", "arri_logc4"];
const RAW_DEBAYER: [&str; 4] = ["full", "half", "quarter", "eighth"];

/// `validateRawSettings` (clip.rawSettings).
pub fn validate_raw_settings(settings: Option<&Value>) -> Msg {
    if nullish(settings) {
        return Ok(());
    }
    if plain_object(settings).is_none() {
        return fail("This project file has invalid Camera RAW settings.");
    }
    let s = settings.expect("present");
    let one_of =
        |key: &str, list: &[&str]| get(s, key).is_none() || string(get(s, key)).is_some_and(|v| list.contains(&v));
    let range = |key: &str, low: f64, high: f64| get(s, key).is_none() || in_range(get(s, key), low, high);
    if !one_of("decodeUsing", &["camera", "clip"]) {
        return fail("This project file has invalid Camera RAW decode mode.");
    }
    if !range("iso", 50.0, 102_400.0) {
        return fail("This project file has an invalid Camera RAW ISO.");
    }
    if !range("exposure", -4.0, 4.0) {
        return fail("This project file has an invalid Camera RAW exposure.");
    }
    if !range("kelvin", 2000.0, 15_000.0) {
        return fail("This project file has an invalid Camera RAW white balance.");
    }
    if !range("tint", -100.0, 100.0) {
        return fail("This project file has an invalid Camera RAW tint.");
    }
    if !one_of("colorSpace", &RAW_COLOR_SPACES) {
        return fail("This project file has an invalid Camera RAW color space.");
    }
    if !one_of("gamma", &RAW_GAMMAS) {
        return fail("This project file has an invalid Camera RAW gamma.");
    }
    if get(s, "highlightRecovery").is_some() && js::boolean(get(s, "highlightRecovery")).is_none() {
        return fail("This project file has an invalid Camera RAW highlight recovery setting.");
    }
    if !one_of("debayer", &RAW_DEBAYER) || !one_of("debayerQuality", &RAW_DEBAYER) {
        return fail("This project file has an invalid Camera RAW debayer quality.");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn effects_messages() {
        assert_eq!(validate_effects(Some(&json!({"crop": {"left": "bad"}}))), fail("Invalid crop left"));
        assert_eq!(validate_effects(Some(&json!({"wobble": 1, "blur": 2}))), fail("Unknown clip effect: wobble, blur"));
        assert_eq!(
            validate_effects(Some(&json!({"crop": {"left": 60, "right": 50}}))),
            fail("The crop removes more than the whole picture")
        );
        assert_eq!(
            validate_effects(Some(&json!({"masks": [{"shape": "polygon", "points": [[0, 0]]}]}))),
            fail("A polygon mask has 3 to 16 points")
        );
        assert_eq!(validate_effects(Some(&json!({"stabilize": {"smoothing": 50}}))), Ok(()));
        assert_eq!(
            validate_effects(Some(&json!({"stabilize": {"autoZoom": 1.5}}))),
            fail("Invalid stabilization autoZoom")
        );
        assert_eq!(validate_effects(Some(&json!({"key": {"color": "#00ff0"}}))), fail("Invalid key color"));
        assert_eq!(validate_effects(Some(&json!({"bypass": 1}))), fail("Invalid effects bypass"));
    }

    #[test]
    fn keyframe_messages() {
        assert_eq!(
            validate_keyframes(Some(&json!({"mask.9.x": []}))),
            fail("Invalid keyframes: mask.9.x (a clip has at most 8 masks)")
        );
        assert_eq!(validate_keyframes(Some(&json!({"crop.wide": []}))), fail("Invalid keyframes: crop.wide"));
        assert_eq!(
            validate_keyframes(Some(&json!({"speed": [{"time": 0, "value": 2000}]}))),
            fail("Invalid speed keyframe value")
        );
        assert_eq!(
            validate_keyframes(Some(&json!({"opacity": [{"time": 0, "value": 1, "interp": "wobble"}]}))),
            fail("Invalid opacity keyframe interpolation")
        );
    }

    #[test]
    fn grade_dsp_lut_raw() {
        assert_eq!(validate_grade(Some(&json!({"bogus": true}))), Ok(()));
        assert_eq!(validate_grade(Some(&json!({"lift": [0, 0, 0]}))), fail("Invalid clip grade: lift"));
        assert_eq!(
            validate_grade(Some(&json!({"curves": {"red": [[0, 0]]}}))),
            fail("Invalid clip grade: red curve needs two points")
        );
        assert_eq!(
            validate_fx(Some(&json!({"comp": {"knee": 30}})), &ALL_FX),
            fail("Invalid compressor knee: use a number from 0 to 18.06")
        );
        assert_eq!(
            validate_fx(Some(&json!({"gate": {"attack": 0}})), &ALL_FX),
            fail("Invalid gate attack: use a number from 0.01 to 9000")
        );
        assert_eq!(validate_fx(Some(&json!({"gate": {}})), &MASTER_FX), fail("Invalid audio effects: use eq, comp"));
        assert_eq!(validate_fx(Some(&json!({"boost": 24, "eq": {"bands": []}})), &ALL_FX), Ok(()));
        for bad in [json!(-1), json!(36.5), json!("loud")] {
            assert_eq!(
                validate_fx(Some(&json!({"boost": bad})), &ALL_FX),
                fail("Invalid boost: use a number from 0 to 36")
            );
        }
        assert_eq!(validate_fx(Some(&json!({"boost": 3})), &MASTER_FX), fail("Invalid audio effects: use eq, comp"));
    }

    #[test]
    fn native_sound_effects_say_what_is_allowed() {
        let ok = json!({
            "hum": {"frequency": 60, "strength": 0, "harmonics": 20}, "pitch": {"semitones": -12},
            "deess": {"amount": 24, "enabled": false}, "echo": {"amount": 0, "time": 20, "feedback": 90},
            "reverb": {"amount": 100, "size": 0, "damping": 100, "predelay": 200}, "limiter": {"ceiling": -24, "release": 1}
        });
        assert_eq!(validate_fx(Some(&ok), &ALL_FX), Ok(()));
        for (fx, message) in [
            (json!({"reverb": {"amount": 101}}), "Reverb amount is 0 to 100 %."),
            (json!({"reverb": {}}), "Reverb needs its amount (\"amount\"): 0 to 100 %."),
            (json!({"reverb": 3}), "Reverb settings must be an object."),
            (
                json!({"reverb": {"amount": 1, "room": 2}}),
                "Reverb has no setting \"room\": use amount, size, damping, predelay.",
            ),
            (json!({"pitch": {"semitones": 12.5}}), "Pitch shift is -12 to 12 semitones."),
            (json!({"pitch": {"semitones": "2"}}), "Pitch shift is -12 to 12 semitones."),
            (json!({"hum": {"strength": 9, "frequency": 55}}), "Hum removal frequency is 50 or 60 Hz."),
            (
                json!({"hum": {"strength": 9, "harmonics": 2.5}}),
                "Hum removal number of harmonics is 1 to 20, a whole number.",
            ),
            (json!({"limiter": {"ceiling": 1}}), "Limiter ceiling is -24 to 0 dBTP."),
            (json!({"limiter": {"ceiling": 0, "enabled": 1}}), "Limiter: enabled is true or false."),
            (json!({"deess": {"amount": 3, "frequency": 100}}), "De-esser frequency is 2000 to 12000 Hz."),
            (json!({"echo": {"amount": 3, "feedback": 91}}), "Echo feedback is 0 to 90 %."),
        ] {
            assert_eq!(validate_fx(Some(&fx), &ALL_FX), fail(message));
        }
        // The master bus takes the limiter, none of the others.
        assert_eq!(validate_fx(Some(&json!({"limiter": {"ceiling": -1}})), &MASTER_FX), Ok(()));
        for (kind, ..) in NATIVE_FX.iter().filter(|(k, ..)| *k != "limiter") {
            let fx = json!({ *kind: {} });
            assert_eq!(validate_fx(Some(&fx), &MASTER_FX), fail("Invalid audio effects: use eq, comp"));
        }
        assert_eq!(validate_lut(&json!({"size": 2, "data": vec![0; 24]}), 100.0), Ok(()));
        assert_eq!(validate_lut(&json!({"size": 2, "data": vec![9; 24]}), 100.0), fail("Invalid 3D LUT sample."));
        assert_eq!(
            validate_raw_settings(Some(&json!({"iso": 10}))),
            fail("This project file has an invalid Camera RAW ISO.")
        );
    }
}
