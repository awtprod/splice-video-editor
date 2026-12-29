//! What does not do what it was made to do, in words: something that follows or stands in what is not
//! there, corners that stand still where the surface was not found, corners that give no picture. The
//! same words are on the timeline's marks, in what is said after an edit ([`left`]), and in the
//! question before an export ([`asks_too`]).

use std::collections::HashMap;
use std::sync::Arc;

use splice_engine::subject::{ASKED_THEN, LIKE_THIS};
use splice_model::follow as model;
use splice_model::pin;
use splice_model::schema::{Clip, ClipKind};
use splice_model::{ClipId, Project, Time, ValidProject};

use crate::agent::tools::clip_name;
use crate::app::SpliceApp;
use crate::following::{first_of, stands_still, times};

/// What the mark on footage says whose camera may have been taken for one that moves.
const TRIPOD: &str = "Its camera was tracked as one that moves. It may also have stood on a tripod while something large \
    went past: 3D camera in the effect controls asks which";
/// Clips named in that question at most.
const NAMED: usize = 6;
/// Sequences in sequences looked into.
const DEEP: usize = 8;
const ALL: (Time, Time) = (Time::ZERO, Time::MAX);

type Span = (Time, Time);

/// The parts of `all` within `span`.
fn cut(all: Vec<Span>, (from, to): Span) -> Vec<Span> {
    all.into_iter().map(|(a, b)| (a.max(from), b.min(to))).filter(|s| s.0 < s.1).collect()
}

/// When the corners of a clip stand still, or give no picture, on the timeline.
fn corners(p: &Project, c: &Clip) -> [Vec<Span>; 2] {
    let on = |all: Vec<Span>| all.into_iter().map(|(a, b)| (c.start + a, c.start + b)).collect();
    [on(pin::stills(c, p.frame_rate.frame())), on(splice_engine::scene::folded(p, c))]
}

fn said_of([still, folded]: &[Vec<Span>; 2], p: &Project) -> Vec<String> {
    let still = times(p, still)
        .map(|when| format!("Its corners do not go along {when}: the surface they are on was not found there"));
    let folded = times(p, folded).map(|when| {
        format!("Its corners cross each other, fold over or lie in a line {when}: it shows nothing, and what it covers is seen")
    });
    still.into_iter().chain(folded).collect()
}

/// What is to be said of clip `c` for the time `span` of the timeline.
fn said(p: &Project, c: &Clip, span: Span) -> Vec<String> {
    if c.kind == ClipKind::Audio {
        return Vec::new();
    }
    let mut out = Vec::new();
    if model::any(c) {
        let all = model::all_of(c);
        if all.iter().any(|(_, f)| model::track_of(p, f).is_none()) {
            out.push(splice_engine::follow::GONE.to_string());
        } else {
            let still = |f| stands_still(p, &cut(splice_engine::follow::still(p, c, f), span));
            out.extend(all.iter().find_map(|(_, f)| still(f)));
        }
    }
    out.extend(splice_engine::scene::lost_within(p, c, span).map(String::from));
    if pin::is_on(c) {
        out.extend(said_of(&corners(p, c).map(|all| cut(all, span)), p));
    }
    out
}

/// What the timeline says of the clips, found once for each state of the project.
#[derive(Default)]
pub struct Marks {
    of: Option<ValidProject>,
    said: HashMap<ClipId, Arc<[String]>>,
    /// What the user was told of before an export since they last pressed Export: a yes is to that.
    pub(crate) told: Vec<String>,
    /// How many clips were looked at (tests).
    pub made: usize,
}

impl Marks {
    pub fn get(&mut self, p: &ValidProject, c: &Clip) -> Arc<[String]> {
        if self.of.as_ref().is_none_or(|was| !ValidProject::ptr_eq(was, p)) {
            self.said.clear();
            self.of = Some(p.clone());
        }
        if let Some(known) = self.said.get(&c.id) {
            return known.clone();
        }
        self.made += 1;
        // (A question, not something lost: no export asks about it.)
        let tripod = c.camera.as_ref().is_some_and(|k| k.tripod == Some(true)).then(|| TRIPOD.to_string());
        let found: Arc<[String]> = said(p, c, ALL).into_iter().chain(tripod).collect();
        self.said.insert(c.id.clone(), found.clone());
        found
    }
}

/// Why clip `c` does less than it did in `before`: its scene is gone or not there for a while, its
/// corners stand still or give no picture where they did not.
pub(crate) fn new(before: &Project, now: &Project, c: &Clip) -> Option<String> {
    if c.kind == ClipKind::Audio || !(c.placed.is_some() || pin::is_on(c)) {
        return None;
    }
    let was = before.clip(&c.id);
    // (What it stands in: the scene went, not its own place.)
    let flat = splice_engine::scene::lost(now, c)
        .filter(|why| was.is_some_and(|b| b.placed == c.placed && splice_engine::scene::lost(before, b) != Some(why)));
    if let Some(flat) = flat {
        return Some(flat.to_string());
    }
    if !pin::is_on(c) || was.is_some_and(|b| **b == *c) {
        return None;
    }
    // (One that was so already is nothing new, in its place on the timeline or in the clip.)
    let old = was.map(|b| corners(before, b)).unwrap_or_default();
    let moved = was.map_or(Time::ZERO, |b| c.start - b.start);
    let of = corners(now, c);
    let new: [Vec<Span>; 2] = std::array::from_fn(|i| {
        let known =
            |s: &Span| old[i].iter().any(|w| (w.0 <= s.0 && s.1 <= w.1) || (w.0 + moved <= s.0 && s.1 <= w.1 + moved));
        of[i].iter().filter(|s| !known(s)).copied().collect()
    });
    said_of(&new, now).into_iter().next()
}

/// What the frames of `p` from `span` show that lost its place, the sequences in it too, each once.
fn shown(p: &Project, span: Span, deep: usize, out: &mut Vec<String>) {
    let seen = |c: &&Arc<Clip>| {
        c.kind != ClipKind::Audio
            && c.is_enabled()
            && !p.track_hidden(&c.kind, c.track)
            && c.start < span.1
            && span.0 < c.end()
    };
    for c in p.clips.iter().filter(seen) {
        for why in said(p, c, span) {
            let line = format!("“{}” on {}: {why}.", clip_name(p, c), c.track);
            if !out.contains(&line) {
                out.push(line);
            }
        }
        // (A part of a sequence, too, plays that sequence.)
        let root = p.media_of(c).and_then(|m| splice_engine::plan::root_media(p, m).ok()).filter(|_| deep < DEEP);
        if let Some((nest, into)) = root.and_then(|(m, into)| Some((m.nested_project.as_deref()?, into))) {
            let at = |t: Time| splice_model::edit::ops::source_at(c, t.clamp(c.start, c.end()) - c.start) + into;
            let (a, b) = (at(span.0), at(span.1));
            shown(nest, (a.min(b), a.max(b) + nest.frame_rate.frame()), deep + 1, out);
        }
    }
}

/// What the frames `first` up to `stop` show that lost its place.
pub fn in_frames(p: &Project, (first, stop): (i64, i64)) -> Vec<String> {
    let mut out = Vec::new();
    shown(p, (p.frame_rate.frames(first), p.frame_rate.frames(stop)), 0, &mut out);
    out
}

/// The first of what lost its place, as the user reads it.
pub(crate) fn named(all: Vec<String>) -> String {
    first_of(all, NAMED).join(" ")
}

/// The one question before an export: `ready` is what the masks have to say, and `left` lost its place. What
/// is missing still refuses it, and says what is asked later.
pub(crate) fn asks_too(ready: Result<(), String>, left: Vec<String>) -> Result<(), String> {
    if left.is_empty() {
        return ready;
    }
    let left = named(left);
    Err(match ready {
        Ok(()) => format!("{left} {LIKE_THIS}"),
        Err(why) => match why.strip_suffix(LIKE_THIS) {
            Some(lost) => format!("{lost}{left} {LIKE_THIS}"),
            None if why.contains(ASKED_THEN) => format!("{why} {left}"),
            None => format!("{why} {ASKED_THEN} {left}"),
        },
    })
}

impl SpliceApp {
    /// What an export of these frames shows that lost its place. The user is told of it now.
    pub(crate) fn tell_left(&mut self, p: &Project, frames: (i64, i64)) -> Vec<String> {
        let all = in_frames(p, frames);
        let told = &mut self.timeline.marks.told;
        for line in &all {
            if !told.contains(line) {
                told.push(line.clone());
            }
        }
        all
    }

    /// The same, where nobody agreed to it. `agreed`: they said yes, to what they were told of and nothing else.
    pub(crate) fn not_agreed(&mut self, p: &Project, frames: (i64, i64), agreed: bool) -> Vec<String> {
        let known = self.timeline.marks.told.len();
        let all = self.tell_left(p, frames);
        let new = self.timeline.marks.told.len() > known;
        if agreed && !new { Vec::new() } else { all }
    }
}
