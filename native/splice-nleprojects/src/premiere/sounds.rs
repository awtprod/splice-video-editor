//! The transition each sound comes in with, for a Premiere save. In Splice a sound takes its
//! linked picture's transition, or its own with an override; a Premiere file has only what is on
//! the sound's track. So the save goes by what the mix plays ([`splice_audio::follow`]): a
//! crossfade is written on the sound's track, a cut leaves none there, and a dip, which Premiere
//! has no sound transition for, is refused.

use std::collections::{HashMap, HashSet};

use serde_json::{Map, Value as Json, json};
use splice_audio::follow::{Heard, sounds_in, sounds_out};
use splice_model::{FrameRate, timecode};

use crate::{Error, py};

type Clip = Map<String, Json>;

/// The sound of clips whose transition is not simply their own.
#[derive(Default)]
pub struct Sounds {
    /// Sound clips whose crossfade is the one the mix plays, given or their own, by place.
    pub given: HashMap<usize, String>,
    /// What the camera sound of each new picture comes in with, by place.
    pub camera: HashMap<usize, Heard>,
    /// What the camera sound of each new picture goes out under, by place: the clip after it on its
    /// track, and that one's transition.
    pub out: HashMap<usize, (usize, Heard)>,
    /// Sound clips whose dip is written as a fade in, because no sound clip leads up to it. (A
    /// camera sound put on their track would.)
    pub lone_dips: HashSet<usize>,
    /// What cannot be saved.
    pub refused: Vec<Refusal>,
}

/// What a camera sound finds after it on a sound track it could go on.
#[derive(Clone, Copy, PartialEq)]
pub enum After {
    /// Nothing that starts there, or a sound that cuts in.
    Cut,
    /// The sound it goes out under in the mix: Premiere crossfades the two.
    Partner,
    /// A sound that comes in otherwise: Premiere would crossfade the two.
    Other,
}

fn number(c: &Clip, k: &str, or: f64) -> f64 {
    py::float_of(c.get(k), or).unwrap_or(or)
}

/// The sound clip that starts at `at` (seconds) on sound track `track` (from 0).
pub fn starting(clips: &[Clip], track: usize, at: f64, fps: f64) -> Option<&Clip> {
    clips.iter().find(|c| {
        c.get("type").and_then(Json::as_str) == Some("audio")
            && number(c, "track", -1.0) as i64 == -(track as i64) - 1
            && (number(c, "start", 0.0) - at).abs() * fps < 0.5
    })
}

/// What `clips` have at `end` (seconds) on sound track `track` (from 0) for a sound that goes out
/// with `out`.
pub fn after(clips: &[Clip], track: usize, end: f64, fps: f64, out: Option<&Heard>) -> After {
    match starting(clips, track, end, fps).map(|c| (c, own(c))) {
        None | Some((_, "none")) => After::Cut,
        Some((c, "dissolve")) => {
            let comes = Heard {
                crossfade: true,
                duration: number(c, "transitionDuration", 0.5),
                before: number(c, "transitionBefore", 0.0),
                power: c.get("transitionMatchName").and_then(Json::as_str) == Some("Constant Power"),
                follows: None,
                lone_dip: false,
            };
            if out.is_some_and(|o| o.same(&comes)) { After::Partner } else { After::Other }
        }
        Some(_) => After::Other,
    }
}

/// A clip as a person finds it: its name, track and start.
pub fn label(p: &Clip, c: &Clip) -> String {
    let text = |c: &Clip, k: &str| c.get(k).and_then(Json::as_str).filter(|s| !s.is_empty()).map(str::to_owned);
    let media = p.get("media").and_then(Json::as_array).into_iter().flatten().filter_map(Json::as_object);
    let rolls = text(c, "title").and_then(|t| splice_model::edit::titles::roll_name(&t, c.get("titleStyle")));
    let name = rolls
        .or_else(|| text(c, "title"))
        .or_else(|| media.clone().find(|m| m.get("id") == c.get("mediaId")).and_then(|m| text(m, "name")))
        .unwrap_or_else(|| "A clip".into());
    let name = match name.char_indices().nth(60) {
        Some((at, _)) => format!("{}…", name[..at].trim_end()),
        None => name,
    };
    let track = py::float_of(c.get("track"), 1.0).unwrap_or(1.0) as i64;
    let side = if track < 0 { 'A' } else { 'V' };
    let at = py::float_of(p.get("fps"), 25.0).and_then(FrameRate::from_fps).map(|rate| {
        let start = py::float_of(c.get("start"), 0.0).unwrap_or(0.0);
        let frames =
            (start * rate.as_f64()).round() as i64 + p.get("startTimecode").and_then(Json::as_i64).unwrap_or(0);
        let drop = rate.is_drop_frame_rate() && p.get("dropFrame") != Some(&Json::Bool(false));
        timecode::format(frames, rate, drop)
    });
    format!("“{name}” ({side}{} at {})", track.unsigned_abs(), at.unwrap_or_default())
}

fn key_of(c: &Clip) -> Option<(bool, i64, i64)> {
    Some((
        c.get("type").and_then(Json::as_str) == Some("audio"),
        c.get("premiereTrack")?.as_i64()?,
        c.get("premiereIndex")?.as_i64()?,
    ))
}

fn own(c: &Clip) -> &str {
    c.get("transition").and_then(Json::as_str).filter(|t| !t.is_empty()).unwrap_or("none")
}

/// The override, when one is chosen (`auto` is none).
fn chosen(c: &Clip) -> Option<&str> {
    c.get("audioTransition").and_then(Json::as_str).filter(|t| !t.is_empty() && *t != "auto")
}

/// Why a clip cannot be saved, as a sentence with its [`label`] in it: what is before and after it,
/// for one clip and for several.
#[derive(Clone, PartialEq)]
pub struct Refusal {
    clip: String,
    one: (&'static str, String),
    many: (&'static str, String),
}

/// The word for one clip or the one for several.
type Number = fn(&'static str, &'static str) -> &'static str;

impl Refusal {
    /// `before` and `after` give the words around the clips.
    pub fn new(clip: &str, before: impl Fn(Number) -> &'static str, after: impl Fn(Number) -> String) -> Refusal {
        let (one, many): (Number, Number) = (|one, _| one, |_, many| many);
        Refusal { clip: clip.into(), one: (before(one), after(one)), many: (before(many), after(many)) }
    }

    /// One about the sound of a clip.
    fn sound(clip: &str, after: impl Fn(Number) -> String) -> Refusal {
        Refusal::new(clip, |n| n("The sound of ", "The sounds of "), after)
    }
}

/// All of them in one message: a line for each reason with its clips, at most ten in all.
pub fn refuse(refused: &[Refusal]) -> Error {
    const MOST: usize = 10;
    let mut all: Vec<&Refusal> = Vec::new();
    refused.iter().for_each(|r| {
        if !all.contains(&r) {
            all.push(r)
        }
    });
    let mut lines: Vec<(&Refusal, Vec<&str>)> = Vec::new();
    for r in all.iter().take(MOST) {
        match lines.iter_mut().find(|(l, _)| (&l.one, &l.many) == (&r.one, &r.many)) {
            Some((_, clips)) => clips.push(&r.clip),
            None => lines.push((r, vec![&r.clip])),
        }
    }
    let mut lines: Vec<String> = (lines.into_iter())
        .map(|(r, clips)| {
            let (last, others) = clips.split_last().expect("one at least");
            let (and, (before, after)) = if others.is_empty() { ("", &r.one) } else { (" and ", &r.many) };
            format!("{before}{}{and}{last}{after}", others.join(", "))
        })
        .collect();
    match all.len().saturating_sub(MOST) {
        0 => {}
        1 => lines.push("There is 1 more.".into()),
        more => lines.push(format!("There are {more} more.")),
    }
    Error::unwritten(lines.join("\n"))
}

pub fn no_dip(clip: &str) -> Refusal {
    Refusal::sound(clip, |n| {
        format!(
            " {} out and in again, which Premiere has no transition for. Set {} Sound transition in the inspector to Cut \
             or Crossfade.",
            n("dips", "dip"),
            n("its", "their"),
        )
    })
}

/// A crossfade that starts before a clip no sound leads up to.
pub fn nothing_before(clip: &str) -> Refusal {
    Refusal::sound(clip, |n| {
        format!(
            " {} in from before the cut, but no sound ends there on {} for Premiere to crossfade with. Set {} Sound \
             transition in the inspector to Cut, or start the {} at the cut.",
            n("fades", "fade"),
            n("its track", "their tracks"),
            n("its", "their"),
            n("transition", "transitions"),
        )
    })
}

/// Something that keeps a camera sound from fading out under the next shot, for one clip and for
/// several, and what takes it out of the way ("" for nothing).
pub struct InTheWay {
    pub what: [String; 2],
    pub way: [String; 2],
}

impl InTheWay {
    pub fn new(what: [&str; 2], way: [&str; 2]) -> InTheWay {
        InTheWay { what: what.map(Into::into), way: way.map(Into::into) }
    }
}

/// A camera sound that goes out with the next picture's transition, where that cannot be written.
pub fn no_way_out(clip: &str, in_the_way: &[InTheWay]) -> Refusal {
    Refusal::sound(clip, |n| {
        let i = usize::from(n("", "many") == "many");
        let what: Vec<&str> = in_the_way.iter().map(|w| w.what[i].as_str()).collect();
        let ways: Vec<&str> = in_the_way.iter().map(|w| w.way[i].as_str()).filter(|w| !w.is_empty()).collect();
        let ways = if ways.is_empty() { String::new() } else { format!("{}, or ", ways.join(" and ")) };
        format!(
            " {} out under the next {}. Premiere can only be given that as a fade out of {} own, not with {} in the \
             way. To save, {ways}remove the {}.",
            n("fades", "fade"),
            n("shot", "shots"),
            n("its", "their"),
            what.join(" and "),
            n("transition after it", "transitions after them"),
        )
    })
}

/// A camera sound for which every track it can go on has a sound right after it that comes in by
/// itself: `next` is that on the first. `paired`: it can only go on that of the shot before it.
pub fn no_track_apart(clip: &str, next: &str, paired: bool) -> Refusal {
    Refusal::sound(clip, |n| {
        let other = if paired {
            n(
                "it crossfades with the shot before it on that track",
                "they crossfade with the shot before on that track",
            )
        } else {
            "no other audio track is free"
        };
        let cuts = n("cuts", "cut");
        format!(
            " {cuts} out where another sound fades in. Premiere would crossfade the two, and {other}. Set the Sound \
             transition of {next} to Cut."
        )
    })
}

/// A camera sound that finds another on the track it needs: that of the shot it `crossfades` with,
/// or any at all.
pub fn no_track(clip: &str, crossfades: bool) -> Refusal {
    Refusal::sound(clip, |n| {
        if crossfades {
            n(
                " crossfades with the shot before it, and another sound is in the way on that shot's audio track. Move \
                 that sound to another track, or set its Sound transition in the inspector to Cut.",
                " crossfade with the shots before them, and other sounds are in the way on those shots' audio tracks. \
                 Move those sounds to another track, or set the Sound transition of the clips named here to Cut.",
            )
        } else {
            n(
                " needs an audio track with no other sound on it as long as the clip lasts. Move or delete a sound clip \
                 there.",
                " need an audio track with no other sound on it as long as each clip lasts. Move or delete sound clips \
                 there.",
            )
        }
        .into()
    })
}

/// Marks every linked sound that cuts in Premiere under a transition of its picture as told to
/// "Cut" in an opened project, nested sequences included: Splice would have it follow the picture.
/// One with a transition of its own that only Premiere knows does not cut there: told so, the save
/// would take that away.
/// (Not part of [`super::open_project`], which gives what the reference application gives.)
pub fn mark_cuts(project: &mut Json) {
    let fps = py::float_of(project.get("fps"), 25.0).unwrap_or(25.0);
    if let Some(clips) = project.get_mut("clips").and_then(Json::as_array_mut) {
        let heard = sounds_in(clips, fps);
        for (c, heard) in clips.iter_mut().zip(heard) {
            let cuts = c.as_object().is_some_and(|c| c.get("type") == Some(&json!("audio")) && own(c) != "native");
            if cuts && matches!(heard, Some(Ok(h)) if h.follows.is_some()) {
                c["audioTransition"] = json!("cut");
            }
        }
    }
    for m in project.get_mut("media").and_then(Json::as_array_mut).into_iter().flatten() {
        m.get_mut("nestedProject").into_iter().for_each(mark_cuts);
    }
}

/// Puts on every sound clip the transition the mix plays, as the clip's own. A clip of the
/// `original` that comes in as it did there is left as Premiere has it.
pub fn settle(p: &Clip, clips: &mut [Clip], original: Option<&Clip>) -> Sounds {
    let fps = |p: &Clip| py::float_of(p.get("fps"), 25.0).unwrap_or(25.0);
    let list = |p: &Clip| p.get("clips").and_then(Json::as_array).cloned().unwrap_or_default();
    let before: HashMap<_, _> = match original {
        Some(o) => {
            let was = list(o);
            let heard = sounds_in(&was, fps(o));
            was.into_iter()
                .zip(heard)
                .filter_map(|(c, h)| {
                    let c = c.as_object()?.clone();
                    Some((key_of(&c)?, (c, h)))
                })
                .collect()
        }
        None => HashMap::new(),
    };
    let (now, rate) = (list(p), fps(p));
    let heard = sounds_in(&now, rate);
    let goes_out = sounds_out(&now, rate, &heard);
    let mut out = Sounds {
        out: goes_out.into_iter().enumerate().filter_map(|(n, o)| Some((n, o?))).collect(),
        ..Default::default()
    };
    for (n, heard) in heard.into_iter().enumerate() {
        let Some(c) = clips.get_mut(n) else { break };
        let audio = c.get("type").and_then(Json::as_str) == Some("audio");
        let was = key_of(c).and_then(|k| before.get(&k));
        // (Anything else is no choice Splice offers: refused by name with the other settings.)
        let known = chosen(c).is_none_or(|t| ["cut", "crossfade", "dip"].contains(&t));
        let camera = c.get("type").and_then(Json::as_str) == Some("video")
            && was.is_none()
            && c.get("embeddedAudio") != Some(&Json::Bool(false));
        if !known || (!audio && !camera) {
            continue;
        }
        let clip = label(p, c);
        let heard = heard.transpose().map_err(|e| {
            let before = |n: Number| n("The Sound transition of ", "The Sound transitions of ");
            Refusal::new(&clip, before, |_| format!(" cannot be saved to Premiere: {e}."))
        });
        if camera {
            match heard {
                Ok(Some(h)) => drop(out.camera.insert(n, h)),
                Ok(None) => {}
                Err(r) => out.refused.push(r),
            }
            c.remove("audioTransition");
            continue;
        }
        let unchanged = was.is_some_and(|(o, h)| {
            let same = match (&heard, h) {
                (Ok(None), None) => true,
                (Ok(Some(a)), Some(Ok(b))) => a.same(b),
                _ => false,
            };
            same && own(o) == own(c) && chosen(o) == chosen(c)
        });
        // Its own dissolve, and one only Premiere knows, are written (or kept) as they are.
        if unchanged || (chosen(c).is_none() && own(c) == "native") {
            continue;
        }
        if chosen(c).is_none() && own(c) == "dissolve" {
            out.given.insert(n, clip);
            continue;
        }
        match heard {
            Ok(None) => {
                if chosen(c).is_some() || own(c) != "none" {
                    c.insert("transition".into(), json!("none"));
                }
            }
            Ok(Some(h)) if h.crossfade => {
                for (key, value) in [
                    ("transition", json!("dissolve")),
                    ("transitionDuration", json!(h.duration)),
                    ("transitionBefore", json!(h.before)),
                    ("transitionMatchName", json!(if h.power { "Constant Power" } else { "Constant Gain" })),
                ] {
                    c.insert(key.into(), value);
                }
                if h.lone_dip {
                    out.lone_dips.insert(n);
                }
                out.given.insert(n, clip);
            }
            other => {
                c.insert("transition".into(), json!("none"));
                out.refused.push(other.err().unwrap_or_else(|| no_dip(&clip)));
            }
        }
        c.remove("audioTransition");
    }
    out
}
