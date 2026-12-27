//! Speed ramps as the reference makes them (`effects.js` `rampDuration`, `PRESETS`,
//! `presetRamp`; `effects-ui.js` `rampChange`, `speedAudioChange`): a clip's `speed` keys keep
//! its source In and Out, so its length follows the curve.

use std::collections::HashSet;
use std::sync::Arc;

use super::commit;
use super::curves::{Point, ramp_source, source_delta};
use super::ops::{Ctx, Outcome, ensure_unblocked, source_limit};
use crate::error::{Code, Result, fail};
use crate::ids::ClipId;
use crate::schema::{Clip, ClipKind, Effects};
use crate::time::Time;
use crate::valid::ValidProject;

/// The longest a ramp may make a clip (`rampDuration`'s limit), seconds.
pub const RAMP_LIMIT: f64 = 7200.0;
/// The speed a key may have, percent (`KEY_BOUNDS.speed`).
pub const SPEED_KEY_RANGE: (f64, f64) = (0.0, 1600.0);
/// The sound of a speed ramp (`effects.speedAudio`): id and name, the default first.
pub const SPEED_AUDIO: [(&str, &str); 3] =
    [("pitch", "Keep pitch"), ("varispeed", "Varispeed (pitch follows speed)"), ("mute", "Mute")];

/// A preset: its id, its name, and its keys as (fraction of the length, percent, easing).
pub type Preset = (&'static str, &'static str, &'static [(f64, f64, Option<&'static str>)]);

/// The reference's ramp presets (`PRESETS`), in its order.
pub const PRESETS: [Preset; 4] = [
    (
        "smoothSlowMo",
        "Smooth Slow-Mo",
        &[
            (0.0, 100.0, Some("easeInOut")),
            (0.3, 25.0, Some("hold")),
            (0.7, 25.0, Some("easeInOut")),
            (1.0, 100.0, None),
        ],
    ),
    ("fastToSlow", "Fast-to-Slow", &[(0.0, 400.0, Some("easeInOut")), (0.5, 50.0, None), (1.0, 50.0, None)]),
    ("speedUp", "Speed Up", &[(0.0, 100.0, Some("easeIn")), (0.5, 300.0, None), (1.0, 300.0, None)]),
    (
        "freeze",
        "Freeze Middle",
        &[(0.0, 100.0, Some("hold")), (0.4, 0.0, Some("hold")), (0.6, 100.0, None), (1.0, 100.0, None)],
    ),
];

/// A key in float seconds.
pub fn point(time: f64, value: f64, interp: Option<&str>) -> Point {
    Point {
        time,
        value,
        interp: interp.map(str::to_string),
        in_handle: None,
        out_handle: None,
        ease: None,
        extra: Default::default(),
    }
}

/// How long the ramp `points` takes to play `span` seconds of source (`rampDuration`: 80
/// bisections up to [`RAMP_LIMIT`]); `None` if it never does.
pub fn ramp_duration(points: &[Point], span: f64) -> Option<f64> {
    if span <= 0.0 {
        return Some(0.0);
    }
    if ramp_source(points, RAMP_LIMIT) < span {
        return None;
    }
    let (mut low, mut high) = (0.0, RAMP_LIMIT);
    for _ in 0..80 {
        let middle = (low + high) / 2.0;
        if ramp_source(points, middle) < span {
            low = middle;
        } else {
            high = middle;
        }
    }
    Some(high)
}

/// The keys of preset `id` that play `span` seconds of source exactly (`presetRamp`: the time
/// axis scaled so the integral is the span).
pub fn preset_ramp(id: &str, span: f64) -> Result<Vec<Point>> {
    let Some((_, _, keys)) = PRESETS.iter().find(|p| p.0 == id) else {
        return fail(Code::InvalidArgument, "Unknown speed preset");
    };
    let make = |length: f64| keys.iter().map(|(at, v, e)| point(at * length, *v, *e)).collect::<Vec<_>>();
    let unit = ramp_source(&make(1.0), 1.0);
    if unit <= 0.0 || !unit.is_finite() {
        return fail(Code::InvalidSpeed, "This ramp never plays the source.");
    }
    Ok(make(span / unit))
}

/// A clip and, with linked selection on, the clips of its link group.
fn members<'a>(p: &'a ValidProject, clip: &'a Arc<Clip>, linking: bool) -> Vec<&'a Arc<Clip>> {
    let mut v = vec![clip];
    if let Some(g) = clip.link_group.as_ref().filter(|_| linking) {
        v.extend(p.clips.iter().filter(|o| o.id != clip.id && o.link_group.as_ref() == Some(g)));
    }
    v
}

/// Puts the ramp `keys` on clip `id` and its link group (`rampChange`), or removes the ramp
/// (`None`: the clip keeps its length at its average speed). The clip keeps its source span: its
/// length follows the curve, in whole frames. With `ripple`, the clips after it on unlocked,
/// sync-locked tracks move by the change; without, a ramp that needs more than the gap after
/// it is refused. A J- or L-cut and a reversed clip are refused. One edit.
pub fn set_speed_ramp(p: &ValidProject, id: &str, keys: Option<Vec<Point>>, ripple: bool, ctx: Ctx) -> Outcome {
    ensure_unblocked(&ctx)?;
    let Some(clip) = p.clips.iter().find(|c| c.id.as_str() == id) else { return Ok(None) };
    if clip.native_time_remap.is_some() {
        return fail(Code::InvalidSpeed, "Edit this Premiere speed curve in Premiere.");
    }
    let rate = p.frame_rate;
    let fps = rate.as_f64();
    let group = members(p, clip, ctx.linking);
    let half = 0.5 / fps;
    let split = group.iter().skip(1).find(|m| {
        (m.start.as_secs_f64() - clip.start.as_secs_f64()).abs() > half
            || (m.duration.as_secs_f64() - clip.duration.as_secs_f64()).abs() > half
    });
    if let Some(m) = split.filter(|_| keys.is_some()) {
        let side = if m.kind == ClipKind::Audio { "sound" } else { "picture" };
        return fail(
            Code::Refused,
            format!(
                "Speed ramps cannot go on a J- or L-cut yet: this clip's {side} starts or ends at a different time, and one ramp cannot keep both sides in sync. Either trim both sides to the same edges (a straight cut), ramp, then Alt+drag the sound edge back out; or unlink them (Ctrl/Cmd+L) to ramp the picture alone."
            ),
        );
    }
    // Keys in time order, whatever order they came in: the length is worked out from them.
    let keys = match keys {
        Some(mut points) => {
            if points.is_empty() || points.iter().any(|k| !k.time.is_finite() || !k.value.is_finite()) {
                return fail(Code::InvalidSpeed, "A speed ramp needs keys with a time and a speed.");
            }
            points.sort_by(|a, b| a.time.total_cmp(&b.time));
            Some(points)
        }
        None => None,
    };
    let span = source_delta(clip, Time::ZERO, clip.duration).as_secs_f64();
    let ids: HashSet<&ClipId> = group.iter().map(|m| &m.id).collect();
    let old_end = clip.start + clip.duration;
    let mut next = p.to_project();
    let mut new_length = clip.duration;
    for m in &group {
        let Some(i) = next.clips.position(&m.id) else { continue };
        let mut c = next.clips.make_mut(i);
        match &keys {
            None => {
                let d = c.duration.as_secs_f64();
                let mut average =
                    if d > 0.0 { source_delta(&c, Time::ZERO, c.duration).as_secs_f64() / d } else { 1.0 };
                if average == 0.0 {
                    // A freeze frame plays again, at normal speed or what its source has left for it.
                    let left = source_limit(p, m).map_or(d, |l| (l - m.source_in).as_secs_f64());
                    average = (left / d).min(1.0);
                }
                if let Some(k) = c.keyframes.as_mut() {
                    k.shift_remove("speed");
                    if k.is_empty() {
                        c.keyframes = None;
                    }
                }
                c.speed = Some(((average * 1e4).round() / 1e4).clamp(0.1, 16.0));
            }
            Some(points) => {
                if c.reverse == Some(true) {
                    return fail(Code::InvalidSpeed, "Speed ramps play forward. Turn off Reverse to ramp this clip.");
                }
                let length = match ramp_duration(points, span) {
                    Some(l) if l >= 1.0 / fps => l,
                    _ => return fail(Code::InvalidSpeed, "This ramp never plays the clip's source to its Out point."),
                };
                let ordered = points.clone();
                // Keys kept where they were (an edit of one key's speed or easing moves none).
                let old = c.keyframes.as_ref().and_then(|k| k.get("speed")).cloned().unwrap_or_default();
                let keys = super::curves::keys_keeping_times(&ordered, &old, rate);
                c.keyframes.get_or_insert_with(Default::default).insert("speed".to_string(), keys);
                let frames = ((length * fps).round() as i64).max(1);
                c.duration = rate.frames(frames);
                // Rounded up to a whole frame it may read past the source's end, by half a frame at
                // the ramp's last speed: a frame less then.
                if frames > 1
                    && source_limit(p, m).is_some_and(|l| c.source_in + source_delta(&c, Time::ZERO, c.duration) > l)
                {
                    c.duration = rate.frames(frames - 1);
                }
                if m.id == clip.id {
                    new_length = c.duration;
                }
            }
        }
    }
    // A picture and its sound last as long as each other: where rounding made them a frame apart,
    // both have the shorter length (which neither source ends before).
    if keys.is_some() {
        let lengths = group.iter().filter_map(|m| Some(next.clips[next.clips.position(&m.id)?].duration));
        new_length = lengths.min().unwrap_or(new_length);
        for m in &group {
            if let Some(i) = next.clips.position(&m.id) {
                next.clips.make_mut(i).duration = new_length;
            }
        }
    }
    let change = new_length - clip.duration;
    if change != Time::ZERO {
        let lanes: HashSet<_> = group.iter().map(|m| (m.kind == ClipKind::Audio, m.track)).collect();
        let tolerance = Time::from_secs_f64(0.001).unwrap_or(Time::ZERO);
        let following: Vec<Arc<Clip>> =
            p.clips.iter().filter(|o| !ids.contains(&o.id) && o.start + tolerance >= old_end).cloned().collect();
        if ripple {
            for o in &following {
                if p.track_locked(&o.kind, o.track) || !p.sync_locked(&o.kind, o.track) {
                    continue;
                }
                let Some(i) = next.clips.position(&o.id) else { continue };
                let moved = rate.frames(((o.start + change).as_secs_f64() * fps).round().max(0.0) as i64);
                next.clips.make_mut(i).start = moved;
            }
        } else if change > Time::ZERO
            && following.iter().any(|o| {
                lanes.contains(&(o.kind == ClipKind::Audio, o.track)) && o.start + tolerance < old_end + change
            })
        {
            return fail(
                Code::Refused,
                "This ramp makes the clip longer than the gap after it. Turn on Ripple (R) to move the following clips along.",
            );
        }
    }
    commit(p, next, ctx)
}

/// The sound of clip `id`'s speed ramp, on its whole link group (`speedAudioChange`). One edit.
pub fn set_speed_audio(p: &ValidProject, id: &str, mode: &str, ctx: Ctx) -> Outcome {
    ensure_unblocked(&ctx)?;
    if !SPEED_AUDIO.iter().any(|(m, _)| *m == mode) {
        return fail(Code::InvalidArgument, "Invalid ramp audio mode");
    }
    let Some(clip) = p.clips.iter().find(|c| c.id.as_str() == id) else { return Ok(None) };
    let mut next = p.to_project();
    for m in members(p, clip, ctx.linking) {
        let Some(i) = next.clips.position(&m.id) else { continue };
        let mut c = next.clips.make_mut(i);
        c.effects.get_or_insert_with(Effects::default).speed_audio = Some(mode.to_string());
    }
    commit(p, next, ctx)
}
