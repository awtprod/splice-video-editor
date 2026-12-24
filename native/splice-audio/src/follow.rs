//! The sound transitions of a project in the interchange shape (the JSON the format writers
//! take): what a sound comes in with is its own transition or its linked picture's, with its
//! override, as [`crate::plan::sound_in`] decides it for the mix.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use serde_json::{Map, Value, json};
use splice_model::migrate::{ImportOptions, import_reference};

use crate::plan;

/// How a clip's sound comes in, as it is mixed.
#[derive(Debug, Clone, PartialEq)]
pub struct Heard {
    /// A crossfade with the sound before it; otherwise a dip (out before the cut, in after it).
    pub crossfade: bool,
    /// Its length in seconds, and the part of it before the clip's start.
    pub duration: f64,
    pub before: f64,
    /// A constant-power crossfade.
    pub power: bool,
    /// The picture clip it follows (its place in `clips`), when it has none of its own.
    pub follows: Option<usize>,
    /// It is a dip that no sound of its own track leads up to, given as the fade in it sounds like.
    /// A writer that puts another sound right before it makes that crossfade: there it is a dip.
    pub lone_dip: bool,
}

impl Heard {
    /// The two sound the same, whatever clip either follows.
    pub fn same(&self, other: &Heard) -> bool {
        let near = |a: f64, b: f64| (a - b).abs() < 1e-6;
        (self.crossfade, self.power) == (other.crossfade, other.power)
            && near(self.duration, other.duration)
            && near(self.before, other.before)
    }
}

/// What each of `clips` comes in with: `None` for a cut (and for titles and clips that cannot be
/// read), or why the mix refuses it. A dip no sound leads up to (the first clip, or one after a
/// gap) only fades in after the cut, as a crossfade with nothing before it does: it is that, and
/// [`Heard::lone_dip`]. Before it means on its own track, as in the mix: a camera clip's sound is on
/// its picture's track, not on a sound track, wherever a format puts it.
pub fn sounds_in(clips: &[Value], fps: f64) -> Vec<Option<Result<Heard, String>>> {
    let mut out = vec![None; clips.len()];
    let given = |c: &Value, key: &str, plain: &[&str]| {
        c.get(key).and_then(Value::as_str).is_some_and(|v| !v.is_empty() && !plain.contains(&v))
    };
    let kind = |c: &Value| c.get("type").and_then(Value::as_str).unwrap_or("").to_owned();
    let told = |c: &Value| given(c, "transition", &["none", "native"]) || given(c, "audioTransition", &["auto"]);
    if !clips.iter().any(told) {
        return out;
    }
    // Only the fields the rule reads, so nothing else in the project can stand in its way.
    let bare: Vec<Value> = (clips.iter().enumerate())
        .filter(|(_, c)| kind(c) == "audio" || (kind(c) == "video" && told(c)))
        .filter_map(|(i, c)| {
            let mut m: Map<String, Value> = [
                "type",
                "start",
                "duration",
                "linkGroup",
                "transition",
                "transitionDuration",
                "transitionBefore",
                "transitionMatchName",
                "transitionClock",
                "audioTransition",
            ]
            .into_iter()
            .filter_map(|k| Some((k.to_owned(), c.get(k).filter(|v| !v.is_null())?.clone())))
            .collect();
            m.insert("id".into(), Value::from(i.to_string()));
            m.insert("track".into(), Value::from(if kind(c) == "audio" { -1 } else { 1 }));
            m.insert("in".into(), Value::from(0));
            let timed = ["start", "duration"].iter().all(|k| m.get(*k).is_some_and(Value::is_number));
            timed.then_some(Value::Object(m))
        })
        .collect();
    let project = json!({"name": "", "width": 16, "height": 16, "fps": fps, "media": [], "clips": bare});
    let options = ImportOptions { validate: false, ..Default::default() };
    let Ok(project) = import_reference(&project, options).map(|i| i.project) else { return out };
    let number = |c: &Value, key: &str| c.get(key).and_then(Value::as_f64);
    let place = |c: &Value, at: f64| Some((kind(c), number(c, "track")? as i64, (at * fps).round() as i64));
    let ends: HashSet<_> = (clips.iter())
        .filter(|c| kind(c) == "audio" || c.get("embeddedAudio") != Some(&Value::Bool(false)))
        .filter_map(|c| place(c, number(c, "start")? + number(c, "duration")?))
        .collect();
    let led = |c: &Value| number(c, "start").and_then(|at| place(c, at)).is_none_or(|cut| ends.contains(&cut));
    for clip in project.clips.iter().map(Arc::as_ref) {
        let Some(at) = clip.id.parse::<usize>().ok().filter(|at| *at < out.len()) else { continue };
        out[at] = match plan::sound_in(&project, clip) {
            Ok(None) => None,
            Ok(Some(s))
                if !s.crossfade && clips[at].get("transitionClock").is_none_or(Value::is_null) && !led(&clips[at]) =>
            {
                let duration = (s.duration - s.before).as_secs_f64();
                (duration * fps > 0.5).then_some(Ok(Heard {
                    crossfade: true,
                    duration,
                    before: 0.0,
                    power: s.power,
                    follows: s.follows.and_then(|id| id.parse().ok()),
                    lone_dip: true,
                }))
            }
            Ok(Some(s)) => Some(Ok(Heard {
                crossfade: s.crossfade,
                duration: s.duration.as_secs_f64(),
                before: s.before.as_secs_f64(),
                power: s.power,
                follows: s.follows.and_then(|id| id.parse().ok()),
                lone_dip: false,
            })),
            Err(e) => Some(Err(e.to_string())),
        };
    }
    out
}

/// What the sound of each of `clips` goes out under in the mix: the clip that starts where it ends
/// on its own track, and what that clip comes in with ([`sounds_in`], given as `heard`). A camera
/// clip's sound goes out with the next *picture*, also when that has no sound, or one that cuts.
pub fn sounds_out(clips: &[Value], fps: f64, heard: &[Option<Result<Heard, String>>]) -> Vec<Option<(usize, Heard)>> {
    let number = |c: &Value, key: &str| c.get(key).and_then(Value::as_f64);
    let kind = |c: &Value| c.get("type").and_then(Value::as_str).unwrap_or("").to_owned();
    let place = |c: &Value, at: f64| Some((kind(c), number(c, "track")? as i64, (at * fps).round() as i64));
    let mut next = HashMap::new();
    for (n, (c, h)) in clips.iter().zip(heard).enumerate() {
        if let Some(Ok(h)) = h
            && !h.lone_dip
            && (h.crossfade || h.before * fps >= 0.5)
            && let Some(at) = number(c, "start").and_then(|at| place(c, at))
        {
            next.entry(at).or_insert_with(|| (n, h.clone()));
        }
    }
    let sounds = |c: &Value| match kind(c).as_str() {
        "audio" => true,
        "video" => c.get("embeddedAudio") != Some(&Value::Bool(false)),
        _ => false,
    };
    (clips.iter().enumerate())
        .map(|(n, c)| {
            let end = number(c, "start")? + number(c, "duration")?;
            next.get(&place(c, end)?).filter(|(by, _)| *by != n && sounds(c)).cloned()
        })
        .collect()
}
