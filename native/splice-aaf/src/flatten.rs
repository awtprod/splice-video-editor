//! Nested-sequence and multicam sound flattened to plain clips of source media, on the
//! reference-shaped project (`interchange/aaf/plan.py` `flatten`, and `render_movie`'s
//! `_expand_editorial_clips` for multicam angles and subclips).

use serde_json::{Map, Value as Json, json};

use crate::cut::InterchangeError;
use crate::media::truthy;

pub const MAX_NESTING: usize = 4;
const MAX_TIMELINE_SECONDS: f64 = 12.0 * 3600.0;
const MAX_SOURCE_SECONDS: f64 = 48.0 * 3600.0;

fn f(v: Option<&Json>, default: f64) -> f64 {
    match v {
        Some(Json::Number(n)) => n.as_f64().unwrap_or(default),
        Some(Json::String(s)) => s.trim().parse().unwrap_or(default),
        Some(Json::Bool(b)) => *b as i32 as f64,
        _ => default,
    }
}

/// `float(clip.get(key) or default)`.
fn f_or(v: Option<&Json>, default: f64) -> f64 {
    match v {
        Some(x) if truthy(x) => f(Some(x), default),
        _ => default,
    }
}

fn s(v: Option<&Json>) -> String {
    match v {
        Some(Json::String(s)) => s.clone(),
        Some(Json::Null) | None => "None".into(),
        Some(other) => other.to_string(),
    }
}

/// `render_movie._number`: a finite number in range, or the reference's error.
fn strict(value: Option<&Json>, label: &str, low: f64, high: f64) -> Result<f64, String> {
    let Some(Json::Number(n)) = value else { return Err(format!("Invalid {label}")) };
    let v = n.as_f64().filter(|v| v.is_finite()).ok_or_else(|| format!("Invalid {label}"))?;
    if !(low..=high).contains(&v) {
        return Err(format!(
            "Invalid {label}: {} is outside the supported range {} to {}",
            crate::media::py_g(v),
            crate::media::py_g(low),
            crate::media::py_g(high)
        ));
    }
    Ok(v)
}

/// A copy of `project` whose nested-sequence and multicam sound is plain clips of source media.
pub fn flatten(project: &Json, notes: &mut Vec<String>) -> Result<Json, InterchangeError> {
    let mut project = project.clone();
    for _ in 0..MAX_NESTING {
        if !flatten_nested_once(&mut project, notes)? {
            break;
        }
    }
    let media = project.get("media").and_then(Json::as_array).cloned().unwrap_or_default();
    if media.iter().any(|m| m.get("multicam").is_some_and(truthy)) {
        let multicam_ids: Vec<Json> = media
            .iter()
            .filter(|m| m.get("multicam").is_some_and(truthy))
            .filter_map(|m| m.get("id").cloned())
            .collect();
        let count = project
            .get("clips")
            .and_then(Json::as_array)
            .map(|cs| cs.iter().filter(|c| c.get("mediaId").is_some_and(|id| multicam_ids.contains(id))).count())
            .unwrap_or(0);
        project = expand_editorial_clips(&project)
            .map_err(|e| InterchangeError(format!("Multicam clips could not be flattened for the AAF: {e}")))?;
        if count > 0 {
            notes.push(format!(
                "{count} multicam clip{} flattened to the angles they play; multicam sound that plays all angles \
                 arrives on the \"MC sound\" tracks.",
                if count != 1 { "s" } else { "" }
            ));
        }
    }
    Ok(project)
}

/// On a clip whose sound goes out under the transition of the clip after it on its track, which may
/// not be in the AAF (a picture without sound) or not beside it there.
pub const GOES_OUT: &str = "soundGoesOut";
/// On a clip of a nested sequence: the clip that played it. Sounds of two such never cross.
pub const NESTED_IN: &str = "nestedIn";

/// Gives every sound of `project`, and of the sequences nested in it, the transition the mix plays
/// as its own: a linked sound follows its picture's, and `audioTransition` overrides either
/// ([`splice_audio::follow`]). Before flattening, which takes the links apart.
pub fn sounds_as_heard(project: &mut Json, depth: usize) {
    let fps = f_or(project.get("fps"), 25.0);
    if let Some(clips) = project.get_mut("clips").and_then(Json::as_array_mut) {
        let heard = splice_audio::follow::sounds_in(clips, fps);
        let out = splice_audio::follow::sounds_out(clips, fps, &heard);
        for ((clip, heard), out) in clips.iter_mut().zip(heard).zip(out) {
            if let Some(c) = clip.as_object_mut() {
                c.remove(GOES_OUT);
                if out.is_some() {
                    c.insert(GOES_OUT.into(), json!(true));
                }
            }
            let text = |k: &str| clip.get(k).and_then(Json::as_str).unwrap_or("");
            let told = !matches!(text("audioTransition"), "" | "auto");
            let own = matches!(text("transition"), "dissolve" | "wipe");
            let sound = text("type") == "audio"
                || (text("type") == "video" && told && clip.get("embeddedAudio") != Some(&json!(false)));
            let Some(c) = clip.as_object_mut().filter(|_| sound && (told || !own)) else { continue };
            let set = match heard {
                Some(Ok(h)) => json!({
                    "transition": if h.crossfade { "dissolve" } else { "fade" },
                    "transitionDuration": h.duration,
                    "transitionBefore": h.before,
                    "transitionMatchName": if h.power { "Constant Power" } else { "Constant Gain" },
                }),
                None if told => json!({"transition": "none"}),
                // (Nothing to add, or a transition the mix refuses: as it is.)
                None | Some(Err(_)) => continue,
            };
            c.extend(set.as_object().cloned().unwrap_or_default());
            c.remove("audioTransition");
        }
    }
    for item in project.get_mut("media").and_then(Json::as_array_mut).into_iter().flatten() {
        if let Some(nested) = item.get_mut("nestedProject").filter(|n| n.is_object() && depth < MAX_NESTING) {
            sounds_as_heard(nested, depth + 1);
        }
    }
}

pub fn needs_flattening(project: &Json) -> bool {
    project.get("media").and_then(Json::as_array).is_some_and(|media| {
        media
            .iter()
            .any(|m| m.get("nestedProject").is_some_and(Json::is_object) || m.get("multicam").is_some_and(truthy))
    })
}

fn flatten_nested_once(project: &mut Json, notes: &mut Vec<String>) -> Result<bool, InterchangeError> {
    let media: Vec<Map<String, Json>> = project
        .get("media")
        .and_then(Json::as_array)
        .map(|m| m.iter().filter_map(|x| x.as_object().cloned()).collect())
        .unwrap_or_default();
    let nested: Vec<(Json, Map<String, Json>)> = media
        .iter()
        .filter(|m| m.get("nestedProject").is_some_and(Json::is_object))
        .map(|m| (m.get("id").cloned().unwrap_or(Json::Null), m.clone()))
        .collect();
    if nested.is_empty() {
        return Ok(false);
    }
    let clips: Vec<Map<String, Json>> = project
        .get("clips")
        .and_then(Json::as_array)
        .map(|c| c.iter().filter_map(|x| x.as_object().cloned()).collect())
        .unwrap_or_default();
    let base = clips
        .iter()
        .filter(|c| c.get("type").and_then(Json::as_str) == Some("audio"))
        .filter_map(|c| c.get("track").and_then(Json::as_f64))
        .filter(|t| *t < 0.0)
        .map(|t| t.abs() as i64)
        .max()
        .unwrap_or(0);
    let mut kept: Vec<Json> = Vec::new();
    let mut changed = false;
    let mut child_tracks: Vec<((Json, i64, Json), i64)> = Vec::new();
    for clip in &clips {
        let item = nested.iter().find(|(id, _)| clip.get("mediaId") == Some(id)).map(|(_, m)| m);
        let Some(item) = item.filter(|_| clip.get("type").and_then(Json::as_str) != Some("title")) else {
            kept.push(Json::Object(clip.clone()));
            continue;
        };
        changed = true;
        let child = item.get("nestedProject").cloned().unwrap_or(Json::Null);
        let label: String = {
            let raw =
                item.get("name").filter(|v| truthy(v)).map(|v| s(Some(v))).unwrap_or_else(|| "Nested sequence".into());
            raw.chars().take(80).collect()
        };
        if clip.get("enabled") == Some(&Json::Bool(false))
            || clip.get("disabled") == Some(&Json::Bool(true))
            || (clip.get("type").and_then(Json::as_str) == Some("video")
                && clip.get("embeddedAudio") == Some(&Json::Bool(false)))
        {
            continue;
        }
        let speed = f_or(clip.get("speed"), 1.0);
        let keyframes = clip.get("keyframes").and_then(Json::as_object);
        if (speed - 1.0).abs() > 1e-9
            || clip.get("reverse").is_some_and(truthy)
            || keyframes.is_some_and(|k| k.get("speed").is_some_and(truthy))
        {
            notes.push(format!(
                "{label}: a nested sequence played at another speed or reversed is not flattened into the AAF; render \
                 it to a file and place that instead."
            ));
            continue;
        }
        let lost: Vec<&str> = [
            ("volume keyframes", keyframes.is_some_and(|k| k.get("volume").is_some_and(truthy))),
            ("fades", clip.get("fadeIn").is_some_and(truthy) || clip.get("fadeOut").is_some_and(truthy)),
            ("pan", clip.get("pan").is_some_and(truthy)),
            ("audio effects", clip.get("audioFx").is_some_and(truthy)),
            (
                "sound transitions",
                clip.contains_key(GOES_OUT)
                    || matches!(clip.get("transition").and_then(Json::as_str), Some("dissolve" | "wipe" | "fade")),
            ),
        ]
        .iter()
        .filter(|(_, p)| *p)
        .map(|(n, _)| *n)
        .collect();
        let start = f_or(clip.get("start"), 0.0);
        let offset = f_or(clip.get("in"), 0.0);
        let duration = f_or(clip.get("duration"), 0.0);
        let level = f(clip.get("volume"), 100.0) / 100.0;
        let child_media: Vec<Map<String, Json>> = child
            .get("media")
            .and_then(Json::as_array)
            .map(|m| m.iter().filter_map(|x| x.as_object().cloned()).collect())
            .unwrap_or_default();
        let mut count = 0usize;
        for inner in child.get("clips").and_then(Json::as_array).into_iter().flatten() {
            let Some(inner) = inner.as_object() else { continue };
            let kind = inner.get("type").and_then(Json::as_str);
            if !matches!(kind, Some("audio" | "video")) {
                continue;
            }
            if kind == Some("video") && inner.get("embeddedAudio") == Some(&Json::Bool(false)) {
                continue;
            }
            if inner.get("enabled") == Some(&Json::Bool(false)) || inner.get("disabled") == Some(&Json::Bool(true)) {
                continue;
            }
            let i_start = f_or(inner.get("start"), 0.0);
            let i_dur = f_or(inner.get("duration"), 0.0);
            let lo = i_start.max(offset);
            let hi = (i_start + i_dur).min(offset + duration);
            if hi <= lo + 1e-9 {
                continue;
            }
            let mut out = inner.clone();
            out.insert("id".into(), Json::String(format!("{}/{}", s(clip.get("id")), s(inner.get("id")))));
            out.insert("type".into(), json!("audio"));
            out.remove("linkGroup");
            out.insert(NESTED_IN.into(), Json::String(s(clip.get("id"))));
            let track_number = inner.get("track").and_then(Json::as_f64).map(|t| t as i64).unwrap_or(-1);
            let key = (
                clip.get("mediaId").cloned().unwrap_or(Json::Null),
                track_number,
                inner.get("type").cloned().unwrap_or(Json::Null),
            );
            let track = match child_tracks.iter().find(|(k, _)| *k == key) {
                Some((_, t)) => *t,
                None => {
                    let t = -(base + child_tracks.len() as i64 + 1);
                    child_tracks.push((key, t));
                    t
                }
            };
            out.insert("track".into(), json!(track));
            let inner_speed = f_or(inner.get("speed"), 1.0);
            out.insert("in".into(), json!(f_or(inner.get("in"), 0.0) + (lo - i_start) * inner_speed));
            out.insert("start".into(), json!(start + (lo - offset)));
            out.insert("duration".into(), json!(hi - lo));
            out.insert("volume".into(), json!(f(inner.get("volume"), 100.0) * level));
            if lo > i_start + 1e-9 {
                out.remove("fadeIn");
                out.insert("transition".into(), json!("none"));
            }
            if hi < i_start + i_dur - 1e-9 {
                out.remove("fadeOut");
                out.remove(GOES_OUT);
            }
            let has_volume_keys =
                out.get("keyframes").and_then(Json::as_object).is_some_and(|k| k.get("volume").is_some_and(truthy));
            if (lo > i_start + 1e-9 || hi < i_start + i_dur - 1e-9) && has_volume_keys {
                let points = out["keyframes"]["volume"].clone();
                let sliced = window_volume(&points, lo - i_start, hi - lo).map_err(|e| {
                    InterchangeError(format!(
                        "{label}: the volume keyframes of a clip in the nested sequence are invalid ({e})"
                    ))
                })?;
                out.insert("keyframes".into(), json!({ "volume": sliced }));
            }
            // The nested clip's own level applies to the keys as it does to the clip's volume.
            if has_volume_keys
                && (level - 1.0).abs() > 1e-9
                && let Some(points) =
                    out.get_mut("keyframes").and_then(|k| k.get_mut("volume")).and_then(Json::as_array_mut)
            {
                for point in points {
                    if let Some(value) = point.get("value").and_then(Json::as_f64) {
                        point["value"] = json!(value * level);
                    }
                }
            }
            let nest_id = item.get("id").cloned().unwrap_or(Json::Null);
            let Some(new_id) = copy_child_media(project, &nest_id, &child_media, inner.get("mediaId"), &mut Vec::new())
            else {
                continue;
            };
            out.insert("mediaId".into(), Json::String(new_id));
            kept.push(Json::Object(out));
            count += 1;
        }
        let mut note = format!(
            "{label}: nested sequence flattened to {count} source clip{} on their own tracks",
            if count != 1 { "s" } else { "" }
        );
        if !lost.is_empty() {
            note += &format!("; its {} on the nested clip are not carried", lost.join(", "));
        }
        note += "; the nested sequence's own track mixer is not carried.";
        notes.push(note);
    }
    let used: Vec<Json> = kept.iter().filter_map(|c| c.get("mediaId").cloned()).collect();
    if let Some(Json::Array(media)) = project.get_mut("media") {
        media.retain(|m| {
            let id = m.get("id").cloned().unwrap_or(Json::Null);
            !(m.is_object() && nested.iter().any(|(n, _)| *n == id) && !used.contains(&id))
        });
    }
    if let Some(p) = project.as_object_mut() {
        p.insert("clips".into(), Json::Array(kept));
    }
    Ok(changed)
}

/// Volume keyframes of a child clip seen through the window `offset .. offset + length`, with
/// points at both window edges carrying the level played there (linear between keys).
fn window_volume(points: &Json, offset: f64, length: f64) -> Result<Vec<Json>, String> {
    window_keys(points, offset, length, (0.0, 200.0))
}

fn window_keys(points: &Json, offset: f64, length: f64, bounds: (f64, f64)) -> Result<Vec<Json>, String> {
    let list = points.as_array().ok_or("Invalid keyframes")?;
    let mut ordered: Vec<(f64, f64)> = Vec::new();
    for p in list {
        let Some(p) = p.as_object() else { return Err("Invalid keyframes".into()) };
        let t = strict(p.get("time"), "keyframe time", 0.0, MAX_SOURCE_SECONDS)?;
        let v = strict(p.get("value"), "keyframe value", bounds.0, bounds.1)?;
        ordered.push((t, v));
    }
    if ordered.is_empty() {
        return Ok(Vec::new());
    }
    ordered.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    if ordered.windows(2).any(|w| w[1].0 <= w[0].0) {
        return Err("Duplicate keyframes".into());
    }
    let value_at = |at: f64| -> f64 {
        if at <= ordered[0].0 {
            return ordered[0].1;
        }
        for w in ordered.windows(2) {
            if at <= w[1].0 {
                let fraction = (at - w[0].0) / (w[1].0 - w[0].0);
                return w[0].1 + (w[1].1 - w[0].1) * fraction;
            }
        }
        ordered[ordered.len() - 1].1
    };
    let mut out = vec![json!({"time": 0, "value": value_at(offset)})];
    out.extend(
        ordered
            .iter()
            .filter(|(t, _)| offset < *t && *t < offset + length)
            .map(|(t, v)| json!({"time": t - offset, "value": v})),
    );
    out.push(json!({"time": length, "value": value_at(offset + length)}));
    Ok(out)
}

fn copy_child_media(
    project: &mut Json,
    nest_id: &Json,
    child_media: &[Map<String, Json>],
    media_id: Option<&Json>,
    seen: &mut Vec<String>,
) -> Option<String> {
    let media_id = media_id?;
    let source = child_media.iter().find(|m| m.get("id") == Some(media_id))?;
    let new_id = format!("{}/{}", s(Some(nest_id)), s(Some(media_id)));
    let exists = project
        .get("media")
        .and_then(Json::as_array)
        .is_some_and(|m| m.iter().any(|x| x.get("id").and_then(Json::as_str) == Some(new_id.as_str())));
    if seen.contains(&new_id) || exists {
        return Some(new_id);
    }
    seen.push(new_id.clone());
    let mut copied = source.clone();
    copied.insert("id".into(), Json::String(new_id.clone()));
    let index = {
        let media = project.get_mut("media")?.as_array_mut()?;
        media.push(Json::Object(copied.clone()));
        media.len() - 1
    };
    if let Some(Json::Object(mc)) = copied.get("multicam")
        && let Some(Json::Array(angles)) = mc.get("angles")
    {
        let mut new_angles = angles.clone();
        for angle in new_angles.iter_mut() {
            let target = angle.get("mediaId").cloned();
            if target.as_ref().is_some_and(|t| child_media.iter().any(|m| m.get("id") == Some(t)))
                && let Some(id) = copy_child_media(project, nest_id, child_media, target.as_ref(), seen)
            {
                angle["mediaId"] = Json::String(id);
            }
        }
        project["media"][index]["multicam"]["angles"] = Json::Array(new_angles);
    }
    if let Some(parent) = copied.get("parentMediaId").cloned()
        && child_media.iter().any(|m| m.get("id") == Some(&parent))
        && let Some(id) = copy_child_media(project, nest_id, child_media, Some(&parent), seen)
    {
        project["media"][index]["parentMediaId"] = Json::String(id);
    }
    Some(new_id)
}

fn fade_clock(clip: &Map<String, Json>, key: &str) -> Result<(f64, f64, f64), String> {
    let Some(Json::Object(clock)) = clip.get(key) else { return Err("Invalid retimed fade".into()) };
    let origin = strict(clock.get("origin"), "fade origin", -MAX_TIMELINE_SECONDS, MAX_TIMELINE_SECONDS)?;
    let rate = strict(clock.get("rate"), "fade rate", -16.0, 16.0)?;
    let duration = strict(clock.get("duration"), "fade duration", 0.001, MAX_TIMELINE_SECONDS)?;
    if rate == 0.0 || (key == "transitionClock" && rate != 1.0) {
        return Err("Invalid fade rate".into());
    }
    Ok((origin, rate, duration))
}

/// Multicam clips expanded into the angles they play, and subclips resolved to their parent media.
fn expand_editorial_clips(project: &Json) -> Result<Json, String> {
    let mut prepared = project.clone();
    let media: Vec<Map<String, Json>> = prepared
        .get("media")
        .and_then(Json::as_array)
        .map(|m| m.iter().filter_map(|x| x.as_object().cloned()).collect())
        .unwrap_or_default();
    let by_id = |id: &str| media.iter().find(|m| m.get("id").and_then(Json::as_str) == Some(id));
    let clips: Vec<Json> = prepared.get("clips").and_then(Json::as_array).cloned().unwrap_or_default();
    let angle_clip = |base: &Map<String, Json>,
                      angle: &Map<String, Json>,
                      kind: &str,
                      track: Json,
                      embedded: Option<bool>,
                      suffix: &str|
     -> Result<Option<Map<String, Json>>, String> {
        let ang_id = angle.get("mediaId").and_then(Json::as_str).ok_or("Multicam angle references missing media")?;
        let ang_media = by_id(ang_id).ok_or("Multicam angle references missing media")?;
        if ang_media.get("multicam").is_some_and(truthy) {
            return Err("Nested multicam clips inside multicam angles are unsupported".into());
        }
        let offset =
            strict(Some(angle.get("offset").unwrap_or(&json!(0))), "multicam angle offset", 0.0, MAX_SOURCE_SECONDS)?;
        let ang_in = strict(Some(angle.get("in").unwrap_or(&json!(0))), "multicam angle in", 0.0, MAX_SOURCE_SECONDS)?;
        let mut raw_dur = angle.get("duration").cloned().unwrap_or(Json::Null);
        if raw_dur.is_null() || raw_dur.as_f64() == Some(0.0) {
            raw_dur = ang_media.get("duration").cloned().unwrap_or(Json::Null);
        }
        let ang_dur = if truthy(&raw_dur) {
            strict(Some(&raw_dur), "multicam angle duration", 0.001, MAX_SOURCE_SECONDS)?
        } else {
            f64::INFINITY
        };
        let speed = strict(Some(base.get("speed").unwrap_or(&json!(1))), "speed", 0.1, 16.0)?;
        if base.get("keyframes").and_then(Json::as_object).is_some_and(|k| k.get("speed").is_some_and(truthy)) {
            return Err("Speed ramps on multicam clips are not supported. Flatten the multicam clip first.".into());
        }
        let mc_in = strict(Some(base.get("in").unwrap_or(&json!(0))), "source in", 0.0, MAX_SOURCE_SECONDS)?;
        let mc_dur = strict(Some(base.get("duration").unwrap_or(&json!(0))), "duration", 0.001, MAX_TIMELINE_SECONDS)?;
        let mc_start = strict(Some(base.get("start").unwrap_or(&json!(0))), "start", 0.0, MAX_TIMELINE_SECONDS)?;
        let mc_span = mc_dur * speed;
        let ov_start = mc_in.max(offset);
        let ov_end = (mc_in + mc_span).min(offset + ang_dur);
        if ov_end <= ov_start + 1e-6 {
            return Ok(None);
        }
        let mut out = base.clone();
        out.insert(
            "id".into(),
            Json::String(format!("{}{suffix}", base.get("id").and_then(Json::as_str).unwrap_or("mc"))),
        );
        out.insert("type".into(), json!(kind));
        out.insert("track".into(), track);
        out.insert("mediaId".into(), json!(ang_id));
        let out_start = if base.get("reverse").is_some_and(truthy) {
            mc_start + (mc_in + mc_span - ov_end) / speed
        } else {
            mc_start + (ov_start - mc_in) / speed
        };
        out.insert("start".into(), json!(out_start));
        let out_dur = (ov_end - ov_start) / speed;
        out.insert("duration".into(), json!(out_dur));
        let head = out_start - mc_start;
        if head > 1e-6 || out_dur < mc_dur - 1e-6 {
            if let Some(Json::Object(keys)) = base.get("keyframes")
                && !keys.is_empty()
            {
                let mut sliced = Map::new();
                for (k, points) in keys {
                    if points.as_array().is_some_and(|p| p.is_empty()) {
                        continue;
                    }
                    let bounds = if k == "volume" { (0.0, 200.0) } else { (f64::MIN, f64::MAX) };
                    let w = window_keys(points, head, out_dur, bounds)?;
                    sliced.insert(k.clone(), Json::Array(w));
                }
                out.insert("keyframes".into(), Json::Object(sliced));
            }
            for key in ["fadeClock", "pictureDip"] {
                if base.get(key).is_some_and(truthy) {
                    let (origin, rate, length) = fade_clock(base, key)?;
                    out.insert(key.into(), json!({"origin": origin + rate * head, "rate": rate, "duration": length}));
                } else if key == "fadeClock"
                    && (base.get("fadeIn").is_some_and(truthy) || base.get("fadeOut").is_some_and(truthy))
                {
                    out.insert(key.into(), json!({"origin": head, "rate": 1, "duration": mc_dur}));
                }
            }
            let transition = base.get("transition").and_then(Json::as_str);
            if matches!(transition, Some("fade" | "wipe" | "dissolve")) {
                let before = strict(
                    Some(base.get("transitionBefore").unwrap_or(&json!(0))),
                    "transition lead",
                    0.0,
                    MAX_SOURCE_SECONDS,
                )?;
                let span = (mc_dur + before).min(strict(
                    Some(base.get("transitionDuration").unwrap_or(&json!(0.5))),
                    "transition duration",
                    0.0,
                    MAX_SOURCE_SECONDS,
                )?);
                let is_fade = transition == Some("fade");
                if head >= span - before || (is_fade && (head > 0.0 || out_dur < span - before)) {
                    if is_fade && head < span - before && !out.get("pictureDip").is_some_and(truthy) {
                        let dip = if kind == "audio" {
                            json!({"origin": head + before, "rate": 1, "duration": span})
                        } else {
                            json!({"origin": head, "rate": 1, "duration": span - before})
                        };
                        out.insert("pictureDip".into(), dip);
                    }
                    out.insert("transition".into(), json!("none"));
                    out.remove("transitionBefore");
                    out.remove("transitionDuration");
                    out.remove("transitionClock");
                } else if head > 0.0 || out_dur < span - before {
                    let lead = if head > 0.0 { 0.0 } else { before };
                    let (origin, duration) = if base.get("transitionClock").is_some_and(truthy) {
                        let (o, _, d) = fade_clock(base, "transitionClock")?;
                        (o, d)
                    } else {
                        (0.0, span)
                    };
                    out.insert("transitionBefore".into(), json!(lead));
                    out.insert("transitionDuration".into(), json!((span - before - head).min(out_dur) + lead));
                    out.insert(
                        "transitionClock".into(),
                        json!({"origin": origin + before + head - lead, "rate": 1, "duration": duration}),
                    );
                }
            }
        }
        out.insert("in".into(), json!(ang_in + (ov_start - offset)));
        out.remove("multicamAngle");
        out.remove("multicamAudioAngle");
        if let Some(e) = embedded {
            out.insert("embeddedAudio".into(), json!(e));
        }
        Ok(Some(out))
    };
    let mut after = Vec::new();
    for clip in &clips {
        let Some(c) = clip.as_object().filter(|c| c.get("type").and_then(Json::as_str) != Some("title")) else {
            after.push(clip.clone());
            continue;
        };
        let mc = c
            .get("mediaId")
            .and_then(Json::as_str)
            .and_then(by_id)
            .and_then(|m| m.get("multicam"))
            .filter(|v| truthy(v));
        let Some(mc) = mc else {
            after.push(clip.clone());
            continue;
        };
        let angles = mc.get("angles").and_then(Json::as_array).filter(|a| (1..=9).contains(&a.len()));
        let Some(angles) = angles else { return Err("Invalid multicam clip: must have between 1 and 9 angles".into()) };
        let angles: Vec<&Map<String, Json>> = angles.iter().filter_map(Json::as_object).collect();
        if angles.len() != mc["angles"].as_array().map(Vec::len).unwrap_or(0) {
            return Err("Invalid multicam angle entry".into());
        }
        let index = |v: Option<&Json>, default: i64, what: &str| -> Result<usize, String> {
            match v {
                None => Ok(default as usize),
                Some(Json::Number(n)) if n.is_i64() && (0..angles.len() as i64).contains(&n.as_i64().unwrap_or(-1)) => {
                    Ok(n.as_i64().unwrap_or(0) as usize)
                }
                Some(other) => Err(format!("Invalid multicam {what} index: {}", s(Some(other)))),
            }
        };
        let angle_idx = index(c.get("multicamAngle"), 0, "angle")?;
        let audio_mode = mc.get("audioMode").and_then(Json::as_str).unwrap_or("camera1");
        if !matches!(audio_mode, "camera1" | "follow" | "all" | "fixed") {
            return Err(format!("Invalid multicam audio mode: {audio_mode}"));
        }
        let audio_angle = index(mc.get("audioAngle"), 0, "audio angle")?;
        let override_angle = match c.get("multicamAudioAngle") {
            None | Some(Json::Null) => None,
            v => Some(index(v, 0, "clip audio angle")?),
        };
        let audio_indices: Vec<usize> = match (override_angle, audio_mode) {
            (Some(o), _) => vec![o],
            (None, "follow") => vec![angle_idx],
            (None, "camera1") => vec![0],
            (None, "fixed") => vec![audio_angle],
            _ => (0..angles.len()).collect(),
        };
        let track = c.get("track").cloned().unwrap_or(Json::Null);
        match c.get("type").and_then(Json::as_str) {
            Some("video") => {
                if c.get("embeddedAudio") == Some(&Json::Bool(false)) {
                    if let Some(v) = angle_clip(c, angles[angle_idx], "video", track, Some(false), "")? {
                        after.push(Json::Object(v));
                    }
                } else if audio_mode == "follow" && override_angle.is_none() {
                    if let Some(v) = angle_clip(c, angles[angle_idx], "video", track, None, "")? {
                        after.push(Json::Object(v));
                    }
                } else {
                    if let Some(v) = angle_clip(c, angles[angle_idx], "video", track, Some(false), "")? {
                        after.push(Json::Object(v));
                    }
                    for idx in &audio_indices {
                        if let Some(a) = angle_clip(c, angles[*idx], "audio", json!(-64), None, &format!("-mca{idx}"))?
                        {
                            after.push(Json::Object(a));
                        }
                    }
                }
            }
            Some("audio") => {
                for idx in &audio_indices {
                    let suffix = if audio_indices.len() > 1 { format!("-mca{idx}") } else { String::new() };
                    if let Some(a) = angle_clip(c, angles[*idx], "audio", track.clone(), None, &suffix)? {
                        after.push(Json::Object(a));
                    }
                }
            }
            _ => after.push(clip.clone()),
        }
    }
    // subclips to their parent media and offset
    let mut resolved = Vec::new();
    for clip in after {
        let Some(c) = clip.as_object().filter(|c| c.get("type").and_then(Json::as_str) != Some("title")) else {
            resolved.push(clip);
            continue;
        };
        let mid = c.get("mediaId").and_then(Json::as_str).map(String::from);
        let Some(mid) = mid.filter(|m| by_id(m).is_some_and(|i| i.get("parentMediaId").is_some_and(truthy))) else {
            resolved.push(clip);
            continue;
        };
        let (mut current, mut total, mut seen) = (mid, 0.0, Vec::new());
        loop {
            if seen.contains(&current) {
                return Err("Circular subclip reference".into());
            }
            seen.push(current.clone());
            let Some(item) = by_id(&current).filter(|i| i.get("parentMediaId").is_some_and(truthy)) else { break };
            total += strict(Some(item.get("subclipIn").unwrap_or(&json!(0))), "subclip in", 0.0, MAX_SOURCE_SECONDS)?;
            current = s(item.get("parentMediaId"));
        }
        let mut out = c.clone();
        let clip_in = strict(Some(c.get("in").unwrap_or(&json!(0))), "source in", 0.0, MAX_SOURCE_SECONDS)?;
        out.insert("mediaId".into(), json!(current));
        out.insert("in".into(), json!(clip_in + total));
        resolved.push(Json::Object(out));
    }
    prepared["clips"] = Json::Array(resolved);
    Ok(prepared)
}
