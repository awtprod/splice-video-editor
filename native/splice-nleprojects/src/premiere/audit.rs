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

fn unwritten(what: &str) -> Error {
    Error::invalid(format!("{what} {}.", super::save_not_ported()))
}

fn check_map(what: &str, incoming: Option<&Json>, original: Option<&Json>, written: &[&str]) -> Result<()> {
    let empty = Map::new();
    let a = incoming.and_then(Json::as_object).unwrap_or(&empty);
    let b = original.and_then(Json::as_object).unwrap_or(&empty);
    for key in a.keys().chain(b.keys()) {
        if !written.contains(&key.as_str()) && !same(set(key, a.get(key)), set(key, b.get(key))) {
            return Err(unwritten(&format!("{what} `{key}`")));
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
        _ => false,
    };
    v.filter(|_| !default)
}

/// Every keyframe is written as a linear one: refuse a held, eased or curved segment, which
/// would come back as a straight line.
fn check_keyframes(what: &str, keyframes: Option<&Json>) -> Result<()> {
    for (key, points) in keyframes.and_then(Json::as_object).into_iter().flatten() {
        let points = points.as_array().map(Vec::as_slice).unwrap_or_default();
        for (i, point) in points.iter().enumerate() {
            let linear = match point.get("interp").filter(|v| !v.is_null()) {
                Some(kind) => kind.as_str() == Some("linear"),
                None => neutral(point.get("ease")),
            };
            // The last key's own curve leads nowhere.
            if !linear && i + 1 < points.len() {
                return Err(unwritten(&format!("{what} `{key}` with a held or eased key")));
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

/// Refuse any edit the writer would drop: `original` is the project as opening the original
/// `.prproj` gives it.
pub fn check_unwritten(p: &Map<String, Json>, original: &Json) -> Result<()> {
    let o = original.as_object().ok_or_else(|| Error::invalid("the original project could not be read"))?;
    for key in p.keys().chain(o.keys()) {
        if !PROJECT_WRITTEN.contains(&key.as_str()) && !same(p.get(key), o.get(key)) {
            return Err(unwritten(&format!("Changing the project's `{key}`")));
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
            return Err(unwritten("Renaming Premiere media"));
        }
    }
    check_clips(p, Some(o))?;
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
            check_map("A Premiere caption's", Some(c), Some(orig), &CAPTION_WRITTEN)?;
        }
    }
    // Track states and mixer settings beyond what Premiere stores.
    for (key, state) in p.get("trackState").and_then(Json::as_object).into_iter().flatten() {
        let orig = o.get("trackState").and_then(|t| t.get(key));
        check_map(&format!("Track state {key}"), Some(state), orig, &["locked", "syncLocked", "hidden"])?;
    }
    for (key, mix) in p.get("trackMix").and_then(Json::as_object).into_iter().flatten() {
        let orig = o.get("trackMix").and_then(|t| t.get(key));
        check_map(&format!("Track {key}'s mixer"), Some(mix), orig, &["gain", "pan", "mute", "solo", "outputStages"])?;
    }
    Ok(())
}

/// Refuse any clip setting the writer would drop: on a clip of the `original` project, one that
/// no longer reads as it did; on any other clip, one that is not at its default.
pub fn check_clips(p: &Map<String, Json>, original: Option<&Map<String, Json>>) -> Result<()> {
    let empty = vec![];
    let list = |p: Option<&Map<String, Json>>, key: &str| -> Vec<Json> {
        p.and_then(|p| p.get(key)).and_then(Json::as_array).cloned().unwrap_or_default()
    };
    let in_media = p.get("media").and_then(Json::as_array).unwrap_or(&empty);
    let (orig_media, orig_clips) = (list(original, "media"), list(original, "clips"));
    let key_of = |c: &Json| -> Option<(bool, i64, i64)> {
        Some((
            c.get("type").and_then(Json::as_str) == Some("audio"),
            c.get("premiereTrack")?.as_i64()?,
            c.get("premiereIndex").filter(|v| !v.is_null())?.as_i64()?,
        ))
    };
    let originals: HashMap<(bool, i64, i64), &Json> =
        orig_clips.iter().filter_map(|c| key_of(c).map(|k| (k, c))).collect();
    let nothing = Map::new();
    for c in p.get("clips").and_then(Json::as_array).unwrap_or(&empty) {
        let orig = key_of(c).and_then(|k| originals.get(&k)).and_then(|c| c.as_object());
        let a = c.as_object().expect("checked shape");
        let b = orig.unwrap_or(&nothing);
        let which = if orig.is_some() { "A Premiere clip's" } else { "A new or cut clip's" };
        let kind = a.get("type").and_then(Json::as_str).unwrap_or("");
        if orig.is_some() && media_identity(in_media, a.get("mediaId")) != media_identity(&orig_media, b.get("mediaId"))
        {
            return Err(unwritten("Replacing a Premiere clip's media"));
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
                return Err(unwritten(&format!("{which} `{k}`")));
            }
        }
        // A title's `title` is its text; any other clip's is a name Premiere would not get.
        if kind != "title" && !same(a.get("title"), b.get("title")) {
            return Err(unwritten(&format!("{which} name")));
        }
        // Volume is written to sound clips only (a picture clip's embedded sound has no volume
        // component the writer sets); a new picture's goes to the camera sound placed with it.
        if orig.is_some() && kind != "audio" && !same(a.get("volume"), b.get("volume")) {
            return Err(unwritten("The volume of a Premiere picture clip"));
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
            for k in ["transition", "transitionDuration", "transitionBefore", "transitionMatchName"] {
                if !same(a.get(k), b.get(k)) {
                    return Err(unwritten(&if orig.is_some() {
                        format!("Changing a Premiere transition the writer does not author (`{k}`)")
                    } else {
                        format!("{which} `{style}` transition")
                    }));
                }
            }
        }
        check_map(&format!("{which} colour setting"), a.get("color"), b.get("color"), &COLOR_WRITTEN)?;
        check_map(&format!("{which} transform setting"), a.get("transform"), b.get("transform"), &TRANSFORM_WRITTEN)?;
        check_map("A Premiere title's style setting", a.get("titleStyle"), b.get("titleStyle"), &TITLE_WRITTEN)?;
        check_map(&format!("{which} keyframed"), a.get("keyframes"), b.get("keyframes"), &KEYFRAMES_WRITTEN)?;
        check_keyframes(&format!("{which} keyframed"), a.get("keyframes"))?;
    }
    Ok(())
}
