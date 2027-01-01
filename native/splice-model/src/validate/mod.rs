//! `validateProject` and `validateTrackMix` from `engine.js`, ported rule for rule over the
//! project JSON the reference saves. Same accept/refuse outcome, same message, in the same order
//! of checks (the first failing rule is the one reported).
//!
//! The reference skips items an earlier edit already passed; `tests/edit-checks.cjs` proves that
//! skipping never changes an outcome, so this port always checks everything.
//!
//! [`export_limits`] adds the export's scale limits (`render_movie.py` `_validate_timeline`).

pub mod features;

use std::collections::HashSet;

use serde_json::Value;

use crate::error::{Code, ModelError, Result, fail};
use crate::js::{self, array, finite, get, integer, nullish, plain_object, string, truthy};

/// Deepest nesting of sequences inside sequences.
pub const MAX_NEST_DEPTH: usize = 4;
/// Tracks of each kind.
pub const MAX_TRACKS: i64 = 64;
/// Timeline length: a clip must end within 24 hours.
pub const MAX_TIMELINE_SECONDS: f64 = 24.0 * 3600.0;
/// Clips the export accepts (`render_movie.MAX_CLIPS`).
pub const MAX_CLIPS: usize = 20_000;
/// Media items in a project the export accepts (`render_movie.MAX_MEDIA_POOL`).
pub const MAX_MEDIA_POOL: usize = 50_000;
/// Largest frame the export accepts.
pub const MAX_FRAME: (f64, f64) = (8192.0, 4320.0);

const INVALID_CLIP: &str = "This project file has an invalid clip.";
const INVALID_MEDIA: &str = "This project file has invalid media.";

fn wrap(code: Code) -> impl Fn(String) -> ModelError {
    move |message| ModelError::new(code, message)
}

/// A nested sequence's identity, for the cycle check: its `nestedSequence` id when it has one.
#[derive(Clone, PartialEq)]
enum NestKey {
    Number(f64),
    Text(String),
}

fn nested_ancestors(item: &Value, seen: &[NestKey]) -> Result<Vec<NestKey>> {
    let id = get(item, "nestedSequence");
    let key = match id {
        Some(Value::Number(n)) if n.as_f64().is_some_and(|f| f.fract() == 0.0) => n.as_f64().map(NestKey::Number),
        Some(Value::String(s)) if !s.is_empty() => Some(NestKey::Text(s.clone())),
        _ => None,
    };
    if let Some(key) = &key
        && seen.contains(key)
    {
        return fail(Code::CircularNesting, "Circular nested sequence reference.");
    }
    let mut next = seen.to_vec();
    next.extend(key);
    Ok(next)
}

fn track_state_key_ok(key: &str) -> bool {
    let digits = |s: &str| !s.is_empty() && !s.starts_with('0') && s.bytes().all(|b| b.is_ascii_digit());
    if let Some(n) = key.strip_prefix("video:") {
        digits(n)
    } else if let Some(n) = key.strip_prefix("audio:-") {
        digits(n)
    } else if let Some(n) = key.strip_prefix("title:") {
        digits(n)
    } else {
        false
    }
}

/// The length of a text as every limit on one counts it: in UTF-16 units, the reference's
/// `length`. Most emoji are two.
pub fn text_length(text: &str) -> usize {
    text.encode_utf16().count()
}

/// The longest start of `text` within `limit` ([`text_length`]).
pub fn text_within(text: &str, limit: usize) -> &str {
    let mut length = 0;
    let end = text.char_indices().find(|(_, c)| {
        length += c.len_utf16();
        length > limit
    });
    &text[..end.map_or(text.len(), |(at, _)| at)]
}

/// The longest name of a marker, in UTF-16 units.
pub const MARKER_NAME_LIMIT: usize = 500;
/// The longest note of a marker, in UTF-16 units.
pub const MARKER_NOTE_LIMIT: usize = 4000;

/// `validMarker`: a sequence or clip marker.
pub fn valid_marker(marker: &Value) -> bool {
    let text = |key: &str, max: usize| match get(marker, key) {
        None => true,
        Some(v) => v.as_str().is_some_and(|s| text_length(s) <= max),
    };
    let day = MAX_TIMELINE_SECONDS;
    plain_object(Some(marker)).is_some()
        && string(get(marker, "name")).is_some_and(|n| text_length(n) <= MARKER_NAME_LIMIT)
        && finite(get(marker, "time")).is_some_and(|t| (0.0..=day).contains(&t))
        && text("id", 128)
        && text("color", 32)
        && text("note", MARKER_NOTE_LIMIT)
        && get(marker, "duration").is_none_or(|d| d.as_f64().is_some_and(|d| (0.0..=day).contains(&d)))
}

/// `validateTrackMix(key, mix)`.
pub fn validate_track_mix(key: &str, mix: &Value) -> Result<()> {
    let canonical = {
        let body = key.strip_prefix('-').unwrap_or(key);
        !body.is_empty() && !body.starts_with('0') && body.bytes().all(|b| b.is_ascii_digit()) && body.len() <= 3
    };
    if !canonical || key.parse::<i64>().map_or(true, |n| n.abs() > MAX_TRACKS) {
        return fail(Code::InvalidMixer, "This project file has an invalid audio mixer track.");
    }
    let bad_number = |name: &str| get(mix, name).is_some() && finite(get(mix, name)).is_none();
    let bad_bool = |name: &str| get(mix, name).is_some() && js::boolean(get(mix, name)).is_none();
    if plain_object(Some(mix)).is_none()
        || bad_number("gain")
        || bad_number("pan")
        || bad_bool("mute")
        || bad_bool("solo")
    {
        return fail(Code::InvalidMixer, "This project file has invalid audio mixer settings.");
    }
    if finite(get(mix, "gain")).is_some_and(|g| !(0.0..=200.0).contains(&g)) {
        return fail(Code::InvalidMixer, "Track gain must be between 0% and 200%.");
    }
    if finite(get(mix, "pan")).is_some_and(|p| !(-100.0..=100.0).contains(&p)) {
        return fail(Code::InvalidMixer, "Track pan must be between -100 and 100.");
    }
    if let Some(stages) = get(mix, "outputStages") {
        let ok = array(Some(stages)).is_some_and(|list| {
            list.len() <= 64
                && list.iter().all(|s| {
                    finite(get(s, "gain")).is_some_and(|g| (0.0..=200.0).contains(&g))
                        && finite(get(s, "pan")).is_some_and(|p| p.abs() <= 100.0)
                })
        });
        if !ok {
            return fail(Code::InvalidMixer, "Invalid nested output mixer settings.");
        }
    }
    features::validate_fx(get(mix, "fx"), &features::ALL_FX).map_err(wrap(Code::InvalidAudioFx))?;
    let keyframes = get(mix, "keyframes");
    if !nullish(keyframes) {
        let ok = plain_object(keyframes).is_some_and(|k| k.keys().all(|name| name == "volume" || name == "pan"));
        if !ok {
            return fail(Code::InvalidAutomation, "Track automation has volume and pan keyframes only.");
        }
        let k = keyframes.expect("present");
        if truthy(get(k, "volume")) {
            features::validate_automation(get(k, "volume"), 0.0, 200.0, 2000, "track volume")
                .map_err(wrap(Code::InvalidAutomation))?;
        }
        if truthy(get(k, "pan")) {
            features::validate_automation(get(k, "pan"), -100.0, 100.0, 2000, "track pan")
                .map_err(wrap(Code::InvalidAutomation))?;
        }
    }
    let route = get(mix, "route");
    if route.is_some() && !string(route).is_some_and(|r| ["front", "center", "lfe", "surround"].contains(&r)) {
        return fail(Code::InvalidMixer, "Invalid track routing.");
    }
    let channels = get(mix, "channels");
    if channels.is_some() && !string(channels).is_some_and(|c| c == "stereo" || c == "mono") {
        return fail(Code::InvalidMixer, "Invalid track channels.");
    }
    let stem = get(mix, "stem");
    if stem.is_some() && !string(stem).is_some_and(|s| text_length(s) <= 32) {
        return fail(Code::InvalidMixer, "Stem names are up to 32 characters.");
    }
    Ok(())
}

/// `validateProject(value)`: the whole project, nested sequences included.
pub fn project(value: &Value) -> Result<()> {
    validate_at(value, 0, &[])
}

fn validate_at(value: &Value, depth: usize, seen: &[NestKey]) -> Result<()> {
    if depth > MAX_NEST_DEPTH {
        return fail(Code::NestingTooDeep, "This project nests sequences more than four levels deep.");
    }
    let positive = |key: &str| finite(get(value, key)).is_some_and(|n| n > 0.0);
    if !truthy(Some(value))
        || !js::typeof_object(Some(value))
        || string(get(value, "name")).is_none()
        || !positive("width")
        || !positive("height")
        || !positive("fps")
        || array(get(value, "media")).is_none()
        || array(get(value, "clips")).is_none()
    {
        return fail(Code::InvalidSettings, "This project file has invalid settings or timeline data.");
    }
    let fps = finite(get(value, "fps")).expect("checked");
    if let Some(states) = get(value, "trackState") {
        let Some(map) = plain_object(Some(states)) else {
            return fail(Code::InvalidTrackControls, "This project file has invalid track controls.");
        };
        for (key, state) in map {
            let bad_bool = |name: &str| get(state, name).is_some() && js::boolean(get(state, name)).is_none();
            if !track_state_key_ok(key)
                || plain_object(Some(state)).is_none()
                || bad_bool("locked")
                || bad_bool("syncLocked")
                || bad_bool("hidden")
            {
                return fail(Code::InvalidTrackControls, "This project file has invalid track controls.");
            }
        }
    }
    if let Some(counts) = get(value, "trackCounts") {
        let count_ok = |name: &str| integer(get(counts, name)).is_some_and(|n| (1.0..=64.0).contains(&n));
        if !truthy(Some(counts)) || !count_ok("video") || !count_ok("audio") {
            return fail(Code::InvalidTrackCounts, "This project file has invalid track counts.");
        }
    }
    if !nullish(get(value, "masterFx")) {
        features::validate_fx(get(value, "masterFx"), &features::MASTER_FX).map_err(wrap(Code::InvalidAudioFx))?;
    }
    if !nullish(get(value, "trackMix")) {
        let Some(map) = plain_object(get(value, "trackMix")) else {
            return fail(Code::InvalidMixer, "This project file has invalid audio mixer settings.");
        };
        for (key, mix) in map {
            validate_track_mix(key, mix)?;
        }
    }
    let marks = get(value, "marks");
    if !nullish(marks) {
        let edge_bad = |edge: &str| {
            let v = marks.and_then(|m| get(m, edge));
            !nullish(v) && !finite(v).is_some_and(|n| n >= 0.0)
        };
        let both = marks.and_then(|m| finite(get(m, "in"))).zip(marks.and_then(|m| finite(get(m, "out"))));
        let crossed = !nullish(marks.and_then(|m| get(m, "in")))
            && !nullish(marks.and_then(|m| get(m, "out")))
            && both.is_some_and(|(i, o)| o <= i);
        if plain_object(marks).is_none() || edge_bad("in") || edge_bad("out") || crossed {
            return fail(Code::InvalidMarks, "This project file has an invalid timeline In/Out range.");
        }
    }
    let start_tc = get(value, "startTimecode");
    if !nullish(start_tc) && !integer(start_tc).is_some_and(|n| n >= 0.0 && n < 24.0 * 3600.0 * fps.ceil()) {
        return fail(Code::InvalidStartTimecode, "This project file has an invalid start timecode.");
    }
    if !nullish(get(value, "dropFrame")) && js::boolean(get(value, "dropFrame")).is_none() {
        return fail(Code::InvalidTimecodeSetting, "This project file has an invalid timecode setting.");
    }
    let markers = get(value, "markers");
    if !nullish(markers) {
        let ok = array(markers).is_some_and(|list| list.len() <= 10_000 && list.iter().all(valid_marker));
        if !ok {
            return fail(Code::InvalidMarkers, "This project file has invalid markers.");
        }
    }
    let captions = get(value, "captions");
    if !nullish(captions) {
        let ok = array(captions).is_some_and(|list| {
            list.iter().all(|c| {
                truthy(Some(c))
                    && string(get(c, "text")).is_some()
                    && finite(get(c, "start")).is_some()
                    && finite(get(c, "duration")).is_some()
            })
        });
        if !ok {
            return fail(Code::InvalidCaptions, "This project file has invalid captions.");
        }
    }
    let bins = get(value, "bins");
    if !nullish(bins) && !array(bins).is_some_and(|list| list.iter().all(Value::is_string)) {
        return fail(Code::InvalidBins, "This project file has invalid bins.");
    }
    for field in ["premiereSequences", "compatibilityWarnings"] {
        let entries = get(value, field);
        if !nullish(entries) && !array(entries).is_some_and(|list| list.iter().all(Value::is_string)) {
            return fail(Code::InvalidPremiereMetadata, "This project file has invalid Premiere metadata.");
        }
    }

    let media = array(get(value, "media")).expect("checked");
    let mut by_id: std::collections::HashMap<&str, &Value> = std::collections::HashMap::with_capacity(media.len());
    for item in media {
        let id = string(get(item, "id"));
        let ok = truthy(Some(item))
            && id.is_some()
            && string(get(item, "name")).is_some()
            && string(get(item, "src")).is_some()
            && string(get(item, "type")).is_some_and(|t| t == "video" || t == "audio")
            && finite(get(item, "duration")).is_some_and(|d| d >= 0.0)
            && !by_id.contains_key(id.expect("checked"));
        if !ok {
            return fail(Code::InvalidMedia, INVALID_MEDIA);
        }
        let id = id.expect("checked");
        if truthy(get(item, "nestedProject")) {
            let ancestors = nested_ancestors(item, seen)?;
            validate_at(get(item, "nestedProject").expect("checked"), depth + 1, &ancestors)?;
        }
        if !nullish(get(item, "multicam")) {
            let mc = get(item, "multicam");
            let angles = mc.and_then(|m| array(get(m, "angles")));
            if !truthy(mc) || !js::typeof_object(mc) || angles.is_none_or(|a| a.is_empty() || a.len() > 9) {
                return fail(Code::InvalidMulticam, "This project file has an invalid multicam clip.");
            }
            let mc = mc.expect("checked");
            let angles = angles.expect("checked");
            let mode = get(mc, "audioMode");
            if !nullish(mode) && !string(mode).is_some_and(|m| ["camera1", "follow", "all", "fixed"].contains(&m)) {
                return fail(Code::InvalidMulticam, "This project file has an invalid multicam audio mode.");
            }
            let audio_angle = get(mc, "audioAngle");
            if !nullish(audio_angle) && !integer(audio_angle).is_some_and(|a| a >= 0.0 && (a as usize) < angles.len()) {
                return fail(Code::InvalidMulticam, "This project file has an invalid multicam audio angle.");
            }
            for angle in angles {
                let bad = |name: &str, strict: bool| {
                    let v = get(angle, name);
                    !nullish(v) && !finite(v).is_some_and(|n| if strict { n > 0.0 } else { n >= 0.0 })
                };
                if !truthy(Some(angle))
                    || string(get(angle, "mediaId")).is_none()
                    || bad("offset", false)
                    || bad("in", false)
                    || bad("duration", true)
                {
                    return fail(Code::InvalidMulticam, "This project file has an invalid multicam angle.");
                }
            }
        }
        if !nullish(get(item, "parentMediaId")) {
            if !string(get(item, "parentMediaId")).is_some_and(|p| !p.is_empty()) {
                return fail(Code::InvalidSubclip, "This project file has an invalid subclip parent.");
            }
            let sub_in = get(item, "subclipIn");
            if !nullish(sub_in) && !finite(sub_in).is_some_and(|n| n >= 0.0) {
                return fail(Code::InvalidSubclip, "This project file has an invalid subclip in point.");
            }
            let sub_out = get(item, "subclipOut");
            // `item.subclipOut <= (item.subclipIn || 0)`
            let floor = finite(sub_in).unwrap_or(0.0);
            if !nullish(sub_out) && !finite(sub_out).is_some_and(|n| n > floor) {
                return fail(Code::InvalidSubclip, "This project file has an invalid subclip out point.");
            }
        }
        if let Some(matrix) = get(item, "colorMatrix")
            && !string(Some(matrix)).is_some_and(|m| m == "bt709" || m == "bt601")
        {
            return fail(Code::InvalidSourceColour, "This project file has an invalid source colour setting.");
        }
        if get(item, "adjustment").is_some() && js::boolean(get(item, "adjustment")).is_none() {
            return fail(Code::InvalidMedia, INVALID_MEDIA);
        }
        if !nullish(get(item, "inputLut")) {
            features::validate_lut(get(item, "inputLut").expect("checked"), 100.0).map_err(wrap(Code::InvalidLut))?;
        }
        if let Some(input) = get(item, "inputColor").filter(|v| !v.is_null()) {
            let known = string(get(input, "space")).is_some_and(|s| crate::input_color::space_name(s).is_some());
            let flag = |k: &str| get(input, k).is_none_or(serde_json::Value::is_boolean);
            if !known || !flag("detected") || !flag("fullRange") {
                return fail(
                    Code::InvalidSourceColour,
                    "This project file has an input colour this version of Splice does not know.",
                );
            }
        }
        by_id.insert(id, item);
    }
    // Those whose parents have been followed to the end.
    let mut led: HashSet<&str> = HashSet::new();
    for item in media {
        if truthy(get(item, "parentMediaId")) {
            let mut current = item;
            let mut chain: HashSet<&str> = HashSet::new();
            while let Some(parent) = string(get(current, "parentMediaId")).filter(|p| !p.is_empty()) {
                let id = string(get(current, "id")).unwrap_or_default();
                if chain.contains(&id) {
                    return fail(Code::CircularSubclip, "Circular subclip reference.");
                }
                if led.contains(&id) {
                    break;
                }
                chain.insert(id);
                let Some(next) = by_id.get(parent) else {
                    return fail(Code::SubclipMissingParent, "Subclip references missing parent media.");
                };
                current = next;
            }
            led.extend(chain);
        }
        if truthy(get(item, "multicam")) {
            for angle in array(get(get(item, "multicam").expect("checked"), "angles")).expect("checked") {
                let Some(target) = string(get(angle, "mediaId")).and_then(|id| by_id.get(id)) else {
                    return fail(Code::MulticamMissingMedia, "Multicam angle references missing media.");
                };
                if truthy(get(target, "multicam")) {
                    return fail(Code::NestedMulticam, "Nested multicam clips are not supported.");
                }
            }
        }
    }

    let clips = array(get(value, "clips")).expect("checked");
    let mut clip_ids: std::collections::HashSet<&str> = std::collections::HashSet::with_capacity(clips.len());
    let lookup = |m: &str| by_id.get(m).map(|v| std::borrow::Cow::Borrowed(*v));
    let exists = |m: &str| by_id.contains_key(m);
    for clip in clips {
        let id = string(get(clip, "id"));
        check_clip(clip, id.is_some_and(|i| clip_ids.contains(i)), &exists, &lookup)?;
        if let Some(id) = id {
            clip_ids.insert(id);
        }
    }
    Ok(())
}

/// Where a clip check looks up the clip's media item, as reference-shaped JSON (only needed for
/// clips with effects or keyframes).
pub type MediaLookup<'a> = &'a dyn Fn(&str) -> Option<std::borrow::Cow<'a, Value>>;

/// One clip's checks (`validateProject`'s clip loop), given whether its id is already taken,
/// whether a media id exists, and where to find a media item. Distinct codes, the reference's
/// one message.
pub fn check_clip(clip: &Value, taken: bool, has_media: &dyn Fn(&str) -> bool, media: MediaLookup<'_>) -> Result<()> {
    let id = string(get(clip, "id"));
    let kind = string(get(clip, "type"));
    let media_id = string(get(clip, "mediaId"));
    let start = finite(get(clip, "start"));
    let duration = finite(get(clip, "duration"));
    let small_int =
        |name: &str| get(clip, name).is_some() && !integer(get(clip, name)).is_some_and(|n| (0.0..=8.0).contains(&n));
    let link = get(clip, "linkGroup");
    let invalid = |code: Code, field: &str| {
        let mut e = ModelError::new(code, INVALID_CLIP);
        if let Some(id) = id {
            e = e.at_clip(id).at_path(format!("clips[{id}].{field}"));
        }
        Err(e)
    };
    if !truthy(Some(clip)) || id.is_none() {
        return invalid(Code::InvalidClipId, "id");
    }
    if taken {
        return invalid(Code::DuplicateClipId, "id");
    }
    if !kind.is_some_and(|k| ["video", "audio", "title"].contains(&k)) {
        return invalid(Code::InvalidClipType, "type");
    }
    if kind != Some("title") && !media_id.is_some_and(has_media) {
        return invalid(Code::ClipMediaMissing, "mediaId");
    }
    if !start.is_some_and(|s| s >= 0.0) {
        return invalid(Code::InvalidClipStart, "start");
    }
    if !duration.is_some_and(|d| d > 0.0) {
        return invalid(Code::InvalidClipDuration, "duration");
    }
    if !finite(get(clip, "in")).is_some_and(|i| i >= 0.0) {
        return invalid(Code::InvalidClipIn, "in");
    }
    if finite(get(clip, "track")).is_none() {
        return invalid(Code::InvalidClipTrack, "track");
    }
    if link.is_some() && !string(link).is_some_and(|l| text_length(l) <= 128) {
        return invalid(Code::InvalidLinkGroup, "linkGroup");
    }
    if small_int("multicamAngle") || small_int("multicamAudioAngle") {
        return invalid(Code::InvalidClipAngle, "multicamAngle");
    }
    if get(clip, "colorLabel").is_some() && string(get(clip, "colorLabel")).is_none() {
        return invalid(Code::InvalidColorLabel, "colorLabel");
    }
    if !get(clip, "markers").is_none_or(|m| m.as_array().is_some_and(|l| l.len() <= 1000 && l.iter().all(valid_marker)))
    {
        return invalid(Code::InvalidClipMarkers, "markers");
    }
    // Not a reference rule: the reference accepts any volume and then plays a NaN gain (a listed
    // divergence). `null` is the reference's "default" (`clip.volume ?? 100`).
    let volume = get(clip, "volume");
    if !nullish(volume) && finite(volume).is_none() {
        return Err(ModelError::invalid_clip_volume(id.expect("checked")));
    }
    if start.expect("checked") + duration.expect("checked") > MAX_TIMELINE_SECONDS {
        return fail(Code::ClipPast24Hours, "This project file has a clip placed past 24 hours on the timeline.");
    }
    if kind == Some("title") && !nullish(get(clip, "title")) && string(get(clip, "title")).is_none() {
        return fail(Code::InvalidTitle, "A title in this project has invalid text.");
    }
    if let Some(style) = get(clip, "transitionStyle") {
        crate::transition::validate(style).map_err(wrap(Code::InvalidEffects))?;
    }
    let transition_clock = get(clip, "transitionClock");
    if truthy(transition_clock) && !finite(transition_clock.and_then(|c| get(c, "rate"))).is_some_and(|r| r == 1.0) {
        return fail(Code::InvalidClock, "This project file has an invalid transition clock.");
    }
    for name in ["pictureDip", "fadeClock", "transitionClock"] {
        let clock = get(clip, name);
        if nullish(clock) {
            continue;
        }
        let rate = finite(clock.and_then(|c| get(c, "rate")));
        let ok = finite(clock.and_then(|c| get(c, "origin"))).is_some()
            && rate.is_some_and(|r| r != 0.0 && r.abs() <= 16.0)
            && finite(clock.and_then(|c| get(c, "duration"))).is_some_and(|d| d > 0.0);
        if !ok {
            return fail(Code::InvalidClock, "This project file has an invalid retimed fade.");
        }
    }
    if !nullish(get(clip, "audioFx")) {
        features::validate_fx(get(clip, "audioFx"), &features::ALL_FX).map_err(wrap(Code::InvalidAudioFx))?;
    }
    if let Some(separate) = get(clip, "separate") {
        crate::separate::validate(separate).map_err(wrap(Code::InvalidAudioFx))?;
    }
    let channel_map = get(clip, "channelMap");
    if channel_map.is_some()
        && !string(channel_map).is_some_and(|c| ["stereo", "left", "right", "mono", "swap"].contains(&c))
    {
        return fail(Code::InvalidAudioSetting, "This project file has an invalid channel mapping.");
    }
    let sound = get(clip, "audioTransition");
    if sound.is_some() && !string(sound).is_some_and(|s| ["auto", "cut", "crossfade", "dip"].contains(&s)) {
        return fail(Code::InvalidAudioSetting, "This project file has an invalid sound transition.");
    }
    let keyframes = get(clip, "keyframes");
    if !nullish(keyframes) {
        let ok = plain_object(keyframes).is_some_and(|k| {
            k.values().all(|points| {
                points.as_array().is_some_and(|list| {
                    list.iter().all(|p| {
                        truthy(Some(p)) && finite(get(p, "time")).is_some() && finite(get(p, "value")).is_some()
                    })
                })
            })
        });
        if !ok {
            return fail(Code::InvalidKeyframes, "This project file has invalid keyframes.");
        }
    }
    if truthy(keyframes) {
        features::validate_grade_key_times(keyframes).map_err(wrap(Code::InvalidGrade))?;
    }
    if !nullish(get(clip, "rawSettings")) {
        features::validate_raw_settings(get(clip, "rawSettings")).map_err(wrap(Code::InvalidRawSettings))?;
    }
    if truthy(keyframes) || truthy(get(clip, "effects")) {
        features::validate_keyframes(keyframes)
            .and_then(|()| features::validate_effects(get(clip, "effects")))
            .map_err(|m| {
                ModelError::new(Code::InvalidEffects, format!("This project file has invalid effects: {m}."))
            })?;
        let ramped = keyframes.and_then(|k| array(get(k, "speed"))).is_some_and(|s| !s.is_empty());
        if ramped && truthy(get(clip, "reverse")) {
            return fail(Code::InvalidEffects, "Speed ramps play forward. Turn off Reverse to ramp this clip.");
        }
        let item = media_id.and_then(media);
        features::validate_effects_source(clip, item.as_deref()).map_err(wrap(Code::UnsupportedEffect))?;
    }
    if let Some(finish) = get(clip, "finish") {
        crate::finish::validate(finish).map_err(wrap(Code::InvalidEffects))?;
    }
    if let Some(follow) = get(clip, "follow") {
        crate::follow::validate(follow, "").map_err(wrap(Code::InvalidEffects))?;
    }
    if let Some(denoise) = get(clip, "denoise") {
        crate::denoise::validate(denoise).map_err(wrap(Code::InvalidEffects))?;
    }
    if let Some(camera) = get(clip, "camera") {
        crate::camera::validate(camera).map_err(wrap(Code::InvalidEffects))?;
    }
    if let Some(placed) = get(clip, "placed") {
        crate::camera::validate_placed(placed).map_err(wrap(Code::InvalidEffects))?;
    }
    crate::pin::validate(get(clip, "cornerPin"), keyframes).map_err(wrap(Code::InvalidEffects))?;
    let color = get(clip, "color");
    let grade = color.and_then(|c| get(c, "grade"));
    if grade.is_some() {
        features::validate_grade(grade).map_err(wrap(Code::InvalidGrade))?;
    }
    if let Some(color) = color {
        crate::secondary::validate(color).map_err(wrap(Code::InvalidGrade))?;
        crate::grade::validate(color, keyframes).map_err(wrap(Code::InvalidGrade))?;
    }
    crate::maps::validate_clip(clip, || media_id.and_then(media)).map_err(wrap(Code::InvalidEffects))?;
    let lut = color.and_then(|c| get(c, "lut"));
    if truthy(lut) {
        let intensity = color.and_then(|c| get(c, "lutIntensity")).filter(|v| !v.is_null());
        let intensity = match intensity {
            None => 100.0,
            Some(v) => match v.as_f64().filter(|n| (0.0..=100.0).contains(n)) {
                Some(n) => n,
                None => return fail(Code::InvalidLut, "Invalid LUT intensity."),
            },
        };
        features::validate_lut(lut.expect("checked"), intensity).map_err(wrap(Code::InvalidLut))?;
    }
    Ok(())
}

/// The export's scale limits (`render_movie._validate_timeline` and `_frame_size`): at most
/// 20,000 clips, 50,000 media items, 64 tracks of each kind and an 8192×4320 frame.
pub fn export_limits(value: &Value) -> Result<()> {
    let clips = array(get(value, "clips")).map_or(0, Vec::len);
    let media = array(get(value, "media")).map_or(0, Vec::len);
    if clips > MAX_CLIPS {
        return fail(Code::ExportLimit, format!("The timeline has {clips} items; export supports at most {MAX_CLIPS}"));
    }
    if media > MAX_MEDIA_POOL {
        return fail(
            Code::ExportLimit,
            format!("The project has {media} media items; export supports at most {MAX_MEDIA_POOL}"),
        );
    }
    let width = finite(get(value, "width")).unwrap_or(0.0);
    let height = finite(get(value, "height")).unwrap_or(0.0);
    if width > MAX_FRAME.0 || height > MAX_FRAME.1 {
        return fail(Code::ExportLimit, format!("The frame is {width}x{height}; export supports at most 8192x4320"));
    }
    for clip in array(get(value, "clips")).into_iter().flatten() {
        if finite(get(clip, "track")).is_some_and(|t| t.abs() > MAX_TRACKS as f64) {
            return fail(Code::ExportLimit, "A clip is on a track past the 64-track limit");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn base() -> Value {
        json!({"name": "T", "width": 1920, "height": 1080, "fps": 25,
            "media": [{"id": "m", "name": "M", "src": "m.mp4", "type": "video", "duration": 9}],
            "clips": [{"id": "c", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 1, "in": 0}]})
    }

    #[test]
    fn valid_and_invalid() {
        assert_eq!(project(&base()), Ok(()));
        let mut p = base();
        p["clips"][0]["start"] = json!(-1);
        assert_eq!(project(&p).unwrap_err().message, INVALID_CLIP);
        let mut p = base();
        p["clips"][0]["start"] = json!(86_400);
        assert_eq!(project(&p).unwrap_err().code, Code::ClipPast24Hours);
        let mut p = base();
        p["fps"] = json!(0);
        assert_eq!(project(&p).unwrap_err().code, Code::InvalidSettings);
        let mut p = base();
        p["trackState"] = json!({"video:0": {"locked": true}});
        assert_eq!(project(&p).unwrap_err().code, Code::InvalidTrackControls);
        let mut p = base();
        p["trackMix"] = json!({"-1": {"gain": 300}});
        assert_eq!(project(&p).unwrap_err().message, "Track gain must be between 0% and 200%.");
        let mut p = base();
        p["trackMix"] = json!({"01": {}});
        assert_eq!(project(&p).unwrap_err().message, "This project file has an invalid audio mixer track.");
    }

    #[test]
    fn nesting_depth_and_cycles() {
        let mut inner = base();
        for depth in 0..5 {
            let mut outer = base();
            outer["media"].as_array_mut().unwrap().push(json!({"id": format!("n{depth}"), "name": "N", "src": "",
                "type": "video", "duration": 1, "nestedSequence": depth, "nestedProject": inner}));
            inner = outer;
        }
        assert_eq!(project(&inner).unwrap_err().code, Code::NestingTooDeep);
        let mut p = base();
        let nest = json!({"id": "n", "name": "N", "src": "", "type": "video", "duration": 1, "nestedSequence": 7,
            "nestedProject": {"name": "I", "width": 1, "height": 1, "fps": 25, "clips": [],
                "media": [{"id": "x", "name": "X", "src": "", "type": "video", "duration": 1, "nestedSequence": 7,
                    "nestedProject": {"name": "J", "width": 1, "height": 1, "fps": 25, "clips": [], "media": []}}]}});
        p["media"].as_array_mut().unwrap().push(nest);
        assert_eq!(project(&p).unwrap_err().code, Code::CircularNesting);
    }
}
