//! What a Premiere save must check before it edits anything: the project's shape (malformed
//! input is an error, never an empty timeline), and every field the writer does not write
//! (each must still read as the original does; any other value would be dropped silently, so
//! the save is refused naming it). A clip Premiere does not have (placed, pasted, or the new
//! piece of a cut one) has no original: there such a field must be at its default.
//!
//! The reference writer silently ignores such fields (a clip's new media, unknown clip settings,
//! track counts, media renames); the native writer refuses them.

use std::collections::HashMap;

use serde_json::{Map, Value as Json};
use splice_model::edit::titles;

use super::sounds::Refusal;
use crate::{Error, Result};

fn shape(what: &str) -> Error {
    Error::invalid(format!("Invalid project: {what}"))
}

fn list_of_objects(p: &Map<String, Json>, key: &str, required: bool) -> Result<()> {
    match p.get(key) {
        None if required => Err(shape(&format!("`{key}` is missing"))),
        None => Ok(()),
        Some(Json::Array(items)) => match items.iter().position(|v| !v.is_object()) {
            Some(i) => Err(shape(&format!("`{key}[{i}]` is not an object"))),
            None => Ok(()),
        },
        Some(_) => Err(shape(&format!("`{key}` is not a list"))),
    }
}

fn object(p: &Map<String, Json>, key: &str) -> Result<()> {
    match p.get(key) {
        None | Some(Json::Null) | Some(Json::Object(_)) => Ok(()),
        Some(_) => Err(shape(&format!("`{key}` is not an object"))),
    }
}

/// The shape every save needs: `clips` a list of objects (an empty list is a real, empty
/// timeline), and the optional lists and maps of the right kind.
pub fn validate_shape(p: &Map<String, Json>) -> Result<()> {
    list_of_objects(p, "clips", true)?;
    for key in ["media", "captions", "markers"] {
        list_of_objects(p, key, false)?;
    }
    for key in ["trackState", "trackMix", "trackCounts"] {
        object(p, key)?;
    }
    for (key, state) in p.get("trackState").and_then(Json::as_object).into_iter().flatten() {
        if !state.is_object() {
            return Err(shape(&format!("`trackState.{key}` is not an object")));
        }
    }
    for (key, mix) in p.get("trackMix").and_then(Json::as_object).into_iter().flatten() {
        if !mix.is_object() {
            return Err(shape(&format!("`trackMix.{key}` is not an object")));
        }
    }
    match p.get("premiereManaged") {
        None | Some(Json::Null) => {}
        Some(Json::Array(keys)) => {
            for (i, k) in keys.iter().enumerate() {
                let ok =
                    k.as_array().is_some_and(|a| a.len() == 3 && a[0].is_string() && a[1].is_i64() && a[2].is_i64());
                if !ok {
                    return Err(shape(&format!("`premiereManaged[{i}]` is not [kind, track, index]")));
                }
            }
        }
        Some(_) => return Err(shape("`premiereManaged` is not a list")),
    }
    for (i, c) in p["clips"].as_array().into_iter().flatten().enumerate() {
        let c = c.as_object().expect("checked");
        for key in ["start", "duration"] {
            if !c.get(key).is_some_and(Json::is_number) {
                return Err(shape(&format!("`clips[{i}].{key}` is not a number")));
            }
        }
    }
    Ok(())
}

/// Null, false, zero, "", [] and {}: what an absent field reads as.
fn neutral(v: Option<&Json>) -> bool {
    match v {
        None | Some(Json::Null) | Some(Json::Bool(false)) => true,
        Some(Json::Number(n)) => n.as_f64() == Some(0.0),
        Some(Json::String(s)) => s.is_empty(),
        Some(Json::Array(a)) => a.is_empty(),
        Some(Json::Object(o)) => o.is_empty(),
        _ => false,
    }
}

fn same(a: Option<&Json>, b: Option<&Json>) -> bool {
    match (a, b) {
        (Some(Json::Number(x)), Some(Json::Number(y))) => x.as_f64() == y.as_f64(),
        (Some(Json::Object(x)), Some(Json::Object(y))) => x.keys().chain(y.keys()).all(|k| same(x.get(k), y.get(k))),
        (Some(Json::Array(x)), Some(Json::Array(y))) => {
            x.len() == y.len() && x.iter().zip(y).all(|(a, b)| same(Some(a), Some(b)))
        }
        (a, b) if neutral(a) && neutral(b) => true,
        (a, b) => a == b,
    }
}

/// Keys the writer writes (or checks and refuses) for an original clip.
const CLIP_WRITTEN: [&str; 26] = [
    "id",
    "start",
    "duration",
    "in",
    "track",
    "type",
    "speed",
    "reverse",
    "enabled",
    "color",
    "volume",
    "transform",
    "opacity",
    "keyframes",
    "fadeIn",
    "fadeOut",
    "pan",
    "titleStyle",
    "title",
    "transition",
    "transitionBefore",
    "transitionDuration",
    "transitionMatchName",
    "linkGroup",
    "premiereTrack",
    "premiereIndex",
];
/// Inside a clip's maps: the keys the effects writer writes.
const COLOR_WRITTEN: [&str; 7] = ["brightness", "exposure", "contrast", "saturation", "temperature", "tint", "lut"];
const TRANSFORM_WRITTEN: [&str; 4] = ["x", "y", "scale", "rotation"];
const TITLE_WRITTEN: [&str; 8] = ["x", "y", "fontFamily", "fontSize", "align", "color", "strokeColor", "strokeWidth"];
const KEYFRAMES_WRITTEN: [&str; 6] = ["x", "y", "scale", "rotation", "opacity", "volume"];
/// Project keys the writer writes, checks or derives.
const PROJECT_WRITTEN: [&str; 18] = [
    "name",
    "width",
    "height",
    "fps",
    "startTimecode",
    "dropFrame",
    "trackState",
    "trackMix",
    "captions",
    "markers",
    "clips",
    "media",
    "duration",
    "compatibilityWarnings",
    "premiereOriginal",
    "premiereManaged",
    "premiereSequence",
    "premiereSequences",
];
/// A caption's `track` is not written: moving a caption to another track is refused.
const CAPTION_WRITTEN: [&str; 9] = [
    "id",
    "start",
    "duration",
    "text",
    "fontFamily",
    "fontSize",
    "fillColor",
    "premiereCaptionTrack",
    "premiereCaptionIndex",
];

/// A setting's name on screen, for the ones a refusal can meet.
fn on_screen(key: &str) -> Option<&'static str> {
    Some(match key {
        "audioTransition" => "Sound transition",
        "channelMap" => "Channels",
        "audioStream" => "The sound stream it plays",
        "markers" => "Its markers",
        "effects" => "Its picture effects",
        "finish" => "Its flip, lens correction, luma key, blur, sharpening, mosaic, glow, vignette, grain or shadow",
        "transitionStyle" => "The look of its transition (kind, direction, edge, colour)",
        "denoise" => "Its noise reduction",
        "separate" => "The levels of its separated sound",
        "rawSettings" => "Its Camera RAW settings",
        "colorLabel" => "Its colour label",
        "follow" => "The track it follows",
        "camera" => "Its tracked 3D camera",
        "placed" => "The scene it stands in",
        "cornerPin" => "Its pinned corners",
        "multicamAngle" | "multicamAudioAngle" => "Its multicam angle",
        "pictureDip" | "fadeClock" | "transitionClock" => "A fade or dip that runs across a cut",
        "nativeVolumeOutsideTrim" => "Volume keyframes outside the part of the clip in use",
        "nativeTimeRemap" => "Its time remapping",
        "embeddedAudio" => "Its own sound",
        "nestedSequence" => "The nested sequence it shows",
        "grade" => "Wheels and Curves",
        "secondaries" | "secondaryKeyframes" => "Secondary corrections",
        "lutIntensity" | "lutName" | "lut" => "LUT",
        "exposure" => "Exposure",
        "temperature" => "Temperature",
        "tint" => "Tint",
        "brightness" => "Brightness",
        "contrast" => "Contrast",
        "saturation" => "Saturation",
        "toneKeyframes" => "Keyframes of the tone",
        name if splice_model::grade::is_key(name) => splice_model::grade::TONE.iter().find(|t| t.0 == name)?.1,
        "x" => "Horizontal",
        "y" => "Vertical",
        "scale" => "Scale",
        "rotation" => "Rotation",
        "opacity" => "Opacity",
        "volume" => "Volume",
        "speed" => "Speed",
        "pan" => "Pan",
        "masterFx" => "Sound effects of the master",
        "trackCounts" => "The number of tracks",
        "marks" => "In and Out marks",
        "captionStyle" => "The look of the captions",
        "bins" => "Changed bins",
        "fx" => "Sound effects",
        "keyframes" => "Automation",
        "route" => "5.1 placement",
        "channels" => "A mono track",
        "stem" => "The stem name",
        "track" => "Another caption track",
        _ => return None,
    })
}

/// Boost apart from the other sound effects, as the panel shows them.
fn effects_named(now: Option<&Json>, was: Option<&Json>) -> &'static str {
    let (now, was) = (now.unwrap_or(&Json::Null), was.unwrap_or(&Json::Null));
    let boost = !same(now.get("boost"), was.get("boost"));
    let rest = |v: &Json| v.as_object().map(|o| o.iter().filter(|(k, _)| *k != "boost").count() > 0) == Some(true);
    match (boost, rest(now) || rest(was)) {
        (true, false) => "Boost",
        (true, true) => "Boost with other Sound effects",
        _ => "Sound effects",
    }
}

fn unwritten(what: &str) -> Error {
    super::not_saved(what)
}

/// The refusal of setting `key` of `whose` (a clip, a track): by its name on screen, else as one
/// of the `kind` it belongs to.
fn setting(whose: &str, key: &str, kind: &str, now: Option<&Json>, was: Option<&Json>) -> Error {
    let name = if key == "audioFx" { effects_named(now, was) } else { on_screen(key).unwrap_or(kind) };
    unwritten(&if whose.is_empty() { name.to_owned() } else { format!("{whose}: {name}") })
}

fn check_map(
    whose: &str,
    kind: &str,
    incoming: Option<&Json>,
    original: Option<&Json>,
    written: &[&str],
) -> Result<()> {
    let empty = Map::new();
    let a = incoming.and_then(Json::as_object).unwrap_or(&empty);
    let b = original.and_then(Json::as_object).unwrap_or(&empty);
    for key in a.keys().chain(b.keys()) {
        if !written.contains(&key.as_str()) && !same(set(key, a.get(key)), set(key, b.get(key))) {
            return Err(setting(whose, key, kind, a.get(key), b.get(key)));
        }
    }
    Ok(())
}

/// A clip setting as the checks compare it: one at the value it has when it is absent (Splice
/// writes it when a control is set and put back) reads as absent.
fn set<'a>(key: &str, v: Option<&'a Json>) -> Option<&'a Json> {
    let default = match key {
        "audioTransition" => v.and_then(Json::as_str) == Some("auto"),
        "channelMap" => v.and_then(Json::as_str) == Some("stereo"),
        "lutIntensity" => v.and_then(Json::as_f64) == Some(100.0),
        "separate" => !v.is_some_and(splice_model::separate::heard),
        _ => false,
    };
    v.filter(|_| !default)
}

/// Every keyframe is written as a linear one: refuse a held, eased or curved segment, which
/// would come back as a straight line.
fn check_keyframes(clip: &str, keyframes: Option<&Json>) -> Result<()> {
    for (key, points) in keyframes.and_then(Json::as_object).into_iter().flatten() {
        let points = points.as_array().map(Vec::as_slice).unwrap_or_default();
        for (i, point) in points.iter().enumerate() {
            let linear = match point.get("interp").filter(|v| !v.is_null()) {
                Some(kind) => kind.as_str() == Some("linear"),
                None => neutral(point.get("ease")),
            };
            // The last key's own curve leads nowhere.
            if !linear && i + 1 < points.len() {
                let name = on_screen(key).unwrap_or("Keyframes");
                return Err(unwritten(&format!("{clip}: {name} with a held or eased keyframe")));
            }
        }
    }
    Ok(())
}

fn media_identity(media: &[Json], id: Option<&Json>) -> Option<(Option<String>, Option<String>, Option<i64>)> {
    let id = id?.as_str()?;
    let m = media.iter().find(|m| m.get("id").and_then(Json::as_str) == Some(id))?;
    Some((
        m.get("premiereItemUID").and_then(Json::as_str).map(str::to_string),
        m.get("path").and_then(Json::as_str).map(str::to_string),
        m.get("nestedSequence").and_then(Json::as_i64),
    ))
}

/// Refuse any edit the writer would drop: `clips` are the project's as they will be written
/// ([`super::sounds::settle`]), `original` is the project as opening the original
/// `.prproj` gives it.
pub fn check_unwritten(
    p: &Map<String, Json>,
    clips: &[Map<String, Json>],
    original: &Json,
    refused: &mut Vec<Refusal>,
) -> Result<()> {
    let o = original.as_object().ok_or_else(|| Error::invalid("the original project could not be read"))?;
    for key in p.keys().chain(o.keys()) {
        if !PROJECT_WRITTEN.contains(&key.as_str()) && !same(p.get(key), o.get(key)) {
            return Err(setting("", key, "A project setting this version does not know", p.get(key), o.get(key)));
        }
    }
    let empty = vec![];
    let in_media = p.get("media").and_then(Json::as_array).unwrap_or(&empty);
    let orig_media = o.get("media").and_then(Json::as_array).unwrap_or(&empty);
    // Media renames: an item matched by its Premiere id or its path keeps its name.
    for m in in_media {
        let uid = m.get("premiereItemUID").and_then(Json::as_str);
        let path = m.get("path").and_then(Json::as_str);
        let found = orig_media.iter().find(|x| {
            (uid.is_some() && x.get("premiereItemUID").and_then(Json::as_str) == uid)
                || (uid.is_none() && path.is_some() && x.get("path").and_then(Json::as_str) == path)
        });
        if let Some(x) = found
            && !same(m.get("name"), x.get("name"))
        {
            return Err(unwritten("Renamed media"));
        }
    }
    check_clips(p, clips, Some(o), refused);
    // Captions kept from the original: their unwritten settings too.
    let cap_key = |c: &Json| Some((c.get("premiereCaptionTrack")?.as_i64()?, c.get("premiereCaptionIndex")?.as_i64()?));
    let caps: HashMap<(i64, i64), &Json> = o
        .get("captions")
        .and_then(Json::as_array)
        .unwrap_or(&empty)
        .iter()
        .filter_map(|c| cap_key(c).map(|k| (k, c)))
        .collect();
    for c in p.get("captions").and_then(Json::as_array).unwrap_or(&empty) {
        if let Some(orig) = cap_key(c).and_then(|k| caps.get(&k)) {
            check_map("", "A changed caption style", Some(c), Some(orig), &CAPTION_WRITTEN)?;
        }
    }
    // Track states and mixer settings beyond what Premiere stores (`video:1`, `-1`).
    let track = |key: &str| {
        let number = key.rsplit([':', '-']).next().unwrap_or(key);
        format!("{}{number}", if key.starts_with('-') || key.starts_with("audio") { 'A' } else { 'V' })
    };
    for (key, state) in p.get("trackState").and_then(Json::as_object).into_iter().flatten() {
        let orig = o.get("trackState").and_then(|t| t.get(key));
        check_map(&track(key), "A track setting", Some(state), orig, &["locked", "syncLocked", "hidden"])?;
    }
    for (key, mix) in p.get("trackMix").and_then(Json::as_object).into_iter().flatten() {
        let orig = o.get("trackMix").and_then(|t| t.get(key));
        let written = ["gain", "pan", "mute", "solo", "outputStages"];
        check_map(&track(key), "A mixer setting", Some(mix), orig, &written)?;
    }
    Ok(())
}

/// A nested sequence's contents as the app holds them: through the same import and export the
/// editor does, so snapped times, added defaults and the like cannot tell two reads apart. A
/// child that does not import is compared as it is.
fn settled(child: &Json, cuts: bool) -> Json {
    let mut v = child.clone();
    if cuts {
        super::sounds::mark_cuts(&mut v);
    }
    if let Some(o) = v.as_object_mut() {
        o.remove("premiereOriginal");
        o.remove("premiereManaged");
    }
    let mut v = match splice_model::migrate::import_reference(&v, Default::default()) {
        Ok(i) => splice_model::migrate::export_reference(&i.project),
        Err(_) => v,
    };
    only_what_is_edited(&mut v);
    v
}

/// Leaves of a nest (and the nests in it) what is an edit of its sequence. Its length follows from
/// its clips, and of a media item only which one it is counts, as for the open sequence: Splice
/// itself writes there what it finds out about a file (its colour, its length, a proxy).
fn only_what_is_edited(nest: &mut Json) {
    let Some(o) = nest.as_object_mut() else { return };
    o.remove("duration");
    let used: std::collections::HashSet<String> = (o.get("clips").and_then(Json::as_array).into_iter().flatten())
        .filter_map(|c| c.get("mediaId").and_then(Json::as_str).map(str::to_owned))
        .collect();
    let Some(media) = o.get_mut("media").and_then(Json::as_array_mut) else { return };
    media.retain(|m| m.get("id").and_then(Json::as_str).is_some_and(|id| used.contains(id)));
    for m in media.iter_mut() {
        if let Some(m) = m.as_object_mut() {
            m.retain(|k, _| {
                ["id", "name", "premiereItemUID", "path", "nestedSequence", "nestedProject"].contains(&k.as_str())
            });
        }
        if let Some(inner) = m.get_mut("nestedProject") {
            only_what_is_edited(inner);
        }
    }
}

fn close(a: &Json, b: &Json) -> bool {
    match (a, b) {
        (Json::Number(x), Json::Number(y)) => match (x.as_f64(), y.as_f64()) {
            (Some(x), Some(y)) => (x - y).abs() < 1e-9,
            _ => x == y,
        },
        (Json::Object(x), Json::Object(y)) => x.keys().chain(y.keys()).all(|k| match (x.get(k), y.get(k)) {
            (Some(a), Some(b)) => close(a, b),
            (a, b) => neutral(a) && neutral(b),
        }),
        (Json::Array(x), Json::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(a, b)| close(a, b)),
        _ => a == b,
    }
}

/// The name of the deepest nested sequence of `now` that is not what either of `was` has for the
/// same sequence number, if any (all settled).
fn changed_nest(now: &Json, was: [&Json; 2]) -> Option<String> {
    let media = |p: &Json| p.get("media").and_then(Json::as_array).cloned().unwrap_or_default();
    let was = was.map(media);
    for m in media(now) {
        let (Some(child), Some(n)) = (m.get("nestedProject").filter(|c| c.is_object()), m.get("nestedSequence")) else {
            continue;
        };
        let [Some(a), Some(b)] = was.each_ref().map(|w| {
            let same = w.iter().find(|w| w.get("nestedSequence") == Some(n));
            same.and_then(|w| w.get("nestedProject")).filter(|c| c.is_object())
        }) else {
            continue;
        };
        if let Some(name) = changed_nest(child, [a, b]) {
            return Some(name);
        }
        if !close(child, a) && !close(child, b) {
            let name = m.get("name").and_then(Json::as_str).or_else(|| child.get("name").and_then(Json::as_str));
            return Some(name.unwrap_or("").to_owned());
        }
    }
    None
}

/// Refuse a save whose nested sequences were edited: the writer writes the one sequence open,
/// so a change inside a nest would be dropped without a word. Each nest of `p` is compared, at
/// every depth, with the same sequence of the `original` as opened (a project saved as
/// `.splice` and opened again holds it the same way).
pub fn check_nests(p: &Map<String, Json>, original: &Json) -> Result<()> {
    // The nests of a project, settled one by one: the rest is checked by the other rules.
    let settle = |media: Option<&Json>, cuts: bool| -> Json {
        let nests = media.and_then(Json::as_array).into_iter().flatten();
        let nests = nests.filter(|m| m.get("nestedProject").is_some_and(Json::is_object)).map(|m| {
            let mut m = m.clone();
            m["nestedProject"] = settled(&m["nestedProject"], cuts);
            m
        });
        serde_json::json!({ "media": nests.collect::<Vec<_>>() })
    };
    let now = settle(p.get("media"), false);
    let [plain, cut] = [false, true].map(|cuts| settle(original.get("media"), cuts));
    // (Opened by the app, a sound that follows its picture's transition is marked "cut".)
    match changed_nest(&now, [&plain, &cut]) {
        Some(name) => Err(unwritten(&format!("Changes inside the nested sequence \"{name}\""))),
        None => Ok(()),
    }
}

/// Refuse any clip setting the writer would drop: on a clip of the `original` project, one that
/// no longer reads as it did; on any other clip, one that is not at its default.
pub fn check_clips(
    p: &Map<String, Json>,
    clips: &[Map<String, Json>],
    original: Option<&Map<String, Json>>,
    refused: &mut Vec<Refusal>,
) {
    let empty = vec![];
    let list = |p: Option<&Map<String, Json>>, key: &str| -> Vec<Json> {
        p.and_then(|p| p.get(key)).and_then(Json::as_array).cloned().unwrap_or_default()
    };
    let in_media = p.get("media").and_then(Json::as_array).unwrap_or(&empty);
    let (orig_media, orig_clips) = (list(original, "media"), list(original, "clips"));
    let key_of = |c: &Map<String, Json>| -> Option<(bool, i64, i64)> {
        Some((
            c.get("type").and_then(Json::as_str) == Some("audio"),
            c.get("premiereTrack")?.as_i64()?,
            c.get("premiereIndex").filter(|v| !v.is_null())?.as_i64()?,
        ))
    };
    let originals: HashMap<(bool, i64, i64), &Map<String, Json>> =
        orig_clips.iter().filter_map(Json::as_object).filter_map(|c| key_of(c).map(|k| (k, c))).collect();
    let nothing = Map::new();
    let check = |a: &Map<String, Json>, clip: &str| -> Result<()> {
        let orig = key_of(a).and_then(|k| originals.get(&k)).copied();
        let b = orig.unwrap_or(&nothing);
        let kind = a.get("type").and_then(Json::as_str).unwrap_or("");
        if orig.is_some() && media_identity(in_media, a.get("mediaId")) != media_identity(&orig_media, b.get("mediaId"))
        {
            return Err(unwritten(&format!("{clip}: another source for a clip")));
        }
        for k in a.keys().chain(b.keys()) {
            // A new clip is placed with or without its camera sound, and a nested sequence is
            // refused where it is placed.
            let placed = orig.is_none() && ["embeddedAudio", "nestedSequence"].contains(&k.as_str());
            if k != "mediaId"
                && !placed
                && !CLIP_WRITTEN.contains(&k.as_str())
                && !same(set(k, a.get(k)), set(k, b.get(k)))
            {
                return Err(setting(clip, k, "A setting this version does not know", a.get(k), b.get(k)));
            }
        }
        // A title's `title` is its text; any other clip's is a name Premiere would not get.
        if kind != "title" && !same(a.get("title"), b.get("title")) {
            return Err(unwritten(&format!("{clip}: a changed Name")));
        }
        // Volume is written to sound clips only (a picture clip's embedded sound has no volume
        // component the writer sets); a new picture's goes to the camera sound placed with it.
        if orig.is_some() && kind != "audio" && !same(a.get("volume"), b.get("volume")) {
            return Err(unwritten(&format!("{clip}: Volume of a picture clip")));
        }
        // Transitions the writer does not author (Premiere's own, kept as `native`, or a style it
        // does not know) must stay exactly as they are.
        let style = a.get("transition").and_then(Json::as_str).unwrap_or("none");
        let authored = if kind == "audio" {
            ["none", "dissolve"].contains(&style)
        } else {
            ["none", "dissolve", "fade", "wipe"].contains(&style)
        };
        if !authored {
            // (The application holds times in its own unit: not the same to the last bit.)
            let near = |k: &str| {
                let [x, y] = [a, b].map(|c| c.get(k).and_then(Json::as_f64));
                x.zip(y).is_some_and(|(x, y)| (x - y).abs() < super::model::SAME)
            };
            for k in ["transition", "transitionDuration", "transitionBefore", "transitionMatchName"] {
                if !near(k) && !same(a.get(k), b.get(k)) {
                    return Err(unwritten(&format!("{clip}: a changed or copied transition of Premiere's own")));
                }
            }
        }
        check_map(clip, "A colour setting", a.get("color"), b.get("color"), &COLOR_WRITTEN)?;
        check_map(clip, "A position setting", a.get("transform"), b.get("transform"), &TRANSFORM_WRITTEN)?;
        let style = a.get("titleStyle").and_then(Json::as_object);
        let lost = style.map_or(Vec::new(), |s| titles::left_out(s, &TITLE_WRITTEN));
        if !lost.is_empty() {
            return Err(unwritten(&format!("{clip}: its title style ({})", lost.join(", "))));
        }
        let known: Vec<&str> = titles::STYLE.iter().map(|s| s.0).collect();
        check_map(clip, "A title style setting", a.get("titleStyle"), b.get("titleStyle"), &known)?;
        check_map(clip, "Keyframes", a.get("keyframes"), b.get("keyframes"), &KEYFRAMES_WRITTEN)?;
        check_keyframes(clip, a.get("keyframes"))
    };
    for a in clips {
        let clip = super::sounds::label(p, a);
        if let Err(e) = check(a, &clip) {
            let why = e.message.strip_prefix(&clip).unwrap_or(&e.message);
            refused.push(Refusal::new(&clip, |_| "", |_| why.to_owned()));
        }
    }
}
