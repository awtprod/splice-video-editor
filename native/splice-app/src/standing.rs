//! What does not do what it was made to do, in words: something that follows or stands in what is not
//! there, corners that stand still where the surface was not found, corners that give no picture. The
//! same words are on the timeline's marks, in what is said after an edit ([`left`]), and in the
//! question before an export ([`asks_too`]).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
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
/// Lines in that question at most.
const NAMED: usize = 6;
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

/// Something that is so of a clip, and when.
struct Said {
    says: String,
    /// Whether the words have the times already.
    dated: bool,
    when: Vec<Span>,
}

/// What is to be said of clip `c`, for these of its timeline frames.
/// (`base`: the project's folder.)
fn said(p: &Project, base: Option<&Path>, c: &Clip, frames: (i64, i64)) -> Vec<Said> {
    if c.kind == ClipKind::Audio || frames.0 >= frames.1 {
        return Vec::new();
    }
    let span = (p.frame_rate.frames(frames.0), p.frame_rate.frames(frames.1));
    let mut out = Vec::new();
    if splice_engine::upright::stands(p, base, c) {
        out.push(Said { says: stands_now(), dated: true, when: Vec::new() });
    }
    if model::any(c) {
        let all = model::all_of(c);
        if all.iter().any(|(_, f)| model::track_of(p, f).is_none()) {
            out.push(Said { says: splice_engine::follow::GONE.into(), dated: false, when: vec![span] });
        } else {
            let mut when: Vec<Span> =
                all.iter().flat_map(|(_, f)| cut(splice_engine::follow::still(p, c, f), span)).collect();
            when.sort();
            when.dedup();
            out.extend(stands_still(p, &when).map(|says| Said { says, dated: true, when }));
        }
    }
    let scene = splice_engine::scene::lost_within(p, c, frames).into_iter();
    out.extend(scene.map(|(why, when)| Said { says: why.into(), dated: false, when }));
    if pin::is_on(c) {
        let of = corners(p, c).map(|all| cut(all, span));
        for says in said_of(&of, p) {
            out.push(Said { says, dated: true, when: of.concat() });
        }
    }
    out
}

/// The line that an edit added to the status line: gone when a later edit makes it untrue.
pub(crate) struct Noted {
    /// The project before that edit.
    pub was: ValidProject,
    /// The clips it is about.
    pub clips: Vec<ClipId>,
    pub line: String,
}

/// What is said of what a clip that plays a sequence shows of it: that changes with the clip, how many frames it
/// is seen (the next one's transition has a part in that) and the media only.
struct Inside {
    of: Arc<Clip>,
    long: i64,
    says: Arc<[String]>,
}

/// What the timeline says of the clips, found once for each state of the project.
#[derive(Default)]
pub struct Marks {
    of: Option<ValidProject>,
    said: HashMap<ClipId, Arc<[String]>>,
    inside: HashMap<ClipId, Inside>,
    /// What edits added to the status line, and the project for which it was looked at last.
    pub(crate) noted: Vec<Noted>,
    pub(crate) noted_in: Option<ValidProject>,
    /// What the user was told of before an export since they last pressed Export ([`Left::is`]): a yes is to
    /// that.
    pub(crate) told: HashSet<String>,
    /// The project's folder ([`splice_engine::upright`]).
    base: Option<PathBuf>,
    /// How many files had been looked at for [`splice_engine::upright`].
    looks: u64,
    /// How many clips were looked at (tests).
    pub made: usize,
}

impl Marks {
    /// The project is in this folder.
    pub(crate) fn stand_in(&mut self, base: Option<&Path>) {
        if self.base.as_deref() != base {
            (self.base, self.of, self.inside) = (base.map(Path::to_path_buf), None, HashMap::new());
        }
    }

    pub fn get(&mut self, p: &ValidProject, c: &Arc<Clip>) -> Arc<[String]> {
        let looks = splice_engine::upright::looks();
        if std::mem::replace(&mut self.looks, looks) != looks {
            (self.of, self.inside) = (None, HashMap::new());
        }
        if self.of.as_ref().is_none_or(|was| !ValidProject::ptr_eq(was, p)) {
            self.said.clear();
            if !self.of.as_ref().is_some_and(|was| crate::timeline::same_but_clips(was, p)) {
                self.inside.clear();
            }
            self.inside.retain(|id, _| p.clip(id).is_some());
            self.of = Some(p.clone());
        }
        if let Some(known) = self.said.get(&c.id) {
            return known.clone();
        }
        self.made += 1;
        // (A question, not something lost: no export asks about it.)
        let tripod = c.camera.as_ref().is_some_and(|k| k.tripod == Some(true)).then(|| TRIPOD.to_string());
        let all = said(p, self.base.as_deref(), c, splice_engine::maps::spans(p, c)).into_iter().map(|s| s.says);
        let found: Arc<[String]> = all.chain(tripod).chain(self.inside(p, c).iter().cloned()).collect();
        self.said.insert(c.id.clone(), found.clone());
        found
    }

    fn inside(&mut self, p: &Project, c: &Arc<Clip>) -> Arc<[String]> {
        let plays = p.media_of(c).and_then(|m| splice_engine::plan::root_media(p, m).ok());
        if c.kind != ClipKind::Video || !plays.is_some_and(|(m, _)| m.nested_project.is_some() || m.multicam.is_some())
        {
            return Arc::default();
        }
        let (first, stop) = splice_engine::maps::spans(p, c);
        let long = stop - first;
        if let Some(known) = self.inside.get(&c.id).filter(|i| i.long == long && crate::timeline::as_before(&i.of, c)) {
            return known.says.clone();
        }
        let (mut lines, base) = (Vec::new(), self.base.clone());
        splice_engine::maps::each_inside(p, c, &mut |seq, c, frames| {
            for Left { line, .. } in lefts((p, base.as_deref()), seq, c, frames) {
                let line = format!("In “{}”: {line}", seq.name);
                if !lines.contains(&line) {
                    lines.push(line);
                }
            }
        });
        let found: Arc<[String]> = first_of(lines, NAMED).into();
        self.inside.insert(c.id.clone(), Inside { of: c.clone(), long, says: found.clone() });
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
    let known = was.filter(|b| b.placed == c.placed).map(|b| splice_engine::scene::lost(before, b));
    let flat = known.and_then(|known| splice_engine::scene::lost(now, c).into_iter().find(|why| !known.contains(why)));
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

/// What the user is told that lost its place since the project was `was`, of the clips `of`, and which clips
/// those are (nothing: all is as well as it was).
pub(crate) fn let_go_since(
    was: &ValidProject,
    now: &ValidProject,
    of: &dyn Fn(&ClipId) -> bool,
) -> (String, Vec<ClipId>) {
    let mut clips = crate::following::let_go(was, now);
    clips.retain(of);
    let names: Vec<String> = clips.iter().filter_map(|id| Some(clip_name(now, now.clip(id)?))).collect();
    let line = crate::following::said_let_go(&names, "the clip, the mask or the track it followed is gone");
    let mut lost = Vec::new();
    for c in now.clips.iter().filter(|c| of(&c.id)) {
        if let Some(why) = new(was, now, c) {
            lost.push(format!("“{}” on {}: {why}.", clip_name(now, c), c.track));
            clips.push(c.id.clone());
        }
    }
    (line.into_iter().chain(first_of(lost, 1)).collect::<Vec<_>>().join(" "), clips)
}

/// Something that lost its place in what an export draws.
#[derive(Clone)]
pub(crate) struct Left {
    /// As the user reads it.
    line: String,
    /// What a yes to it is to: this clip of this project, all the times, and what is so then. (The line names
    /// two times at most, and two clips may have one name.)
    is: String,
}

/// What the frames `first` up to `stop` show that lost its place, the sequences in it too, each line once.
fn all_left(p: &Project, base: Option<&Path>, frames: (i64, i64)) -> Vec<Left> {
    let mut out: Vec<Left> = Vec::new();
    splice_engine::maps::each_seen(p, frames, &mut |seq, c, frames| {
        for l in lefts((p, base), seq, c, frames) {
            if !out.iter().any(|o| o.is == l.is) {
                out.push(l);
            }
        }
    });
    out
}

/// What these frames of clip `c` of `seq`, a sequence of `p`'s (in the folder `base`), lost.
fn lefts(
    (p, base): (&Project, Option<&Path>),
    seq: &Project,
    c: &Clip,
    frames: (i64, i64),
) -> impl Iterator<Item = Left> {
    said(seq, base, c, frames).into_iter().map(|Said { says, dated, when }| {
        let at = times(seq, &when).filter(|_| !dated).map(|t| format!(" ({t})")).unwrap_or_default();
        let line = format!("“{}” on {}: {says}{at}.", clip_name(seq, c), c.track);
        Left { line, is: is_of(p, seq, c, &says, &when) }
    })
}

/// [`Left::is`].
fn is_of(p: &Project, seq: &Project, c: &Clip, says: &str, when: &[Span]) -> String {
    let when: Vec<_> = when.iter().map(|w| [w.0.ticks(), w.1.ticks()]).collect();
    serde_json::json!([p.name, seq.name, c.id, says, when]).to_string()
}

/// What is said of a clip that stands since ([`splice_engine::upright`]).
fn stands_now() -> String {
    format!("{}, then choose “{}” in its menu", splice_engine::upright::STANDS, crate::upright::RIGHT)
}

/// The same, as the user reads it.
pub fn in_frames(p: &Project, frames: (i64, i64)) -> Vec<String> {
    all_left(p, None, frames).into_iter().map(|l| l.line).collect()
}

/// The first of what lost its place, a line for each.
pub(crate) fn named(all: Vec<String>) -> String {
    first_of(all, NAMED).join("\n")
}

/// The one question before an export: `ready` is what the masks have to say, and `left` lost its place. What
/// is missing still refuses it, and says what is asked later.
pub(crate) fn asks_too(ready: Result<(), String>, left: Vec<String>) -> Result<(), String> {
    if left.is_empty() {
        return ready;
    }
    let left = named(left);
    Err(match ready {
        Ok(()) => format!("{left}\n{LIKE_THIS}"),
        Err(why) => match why.strip_suffix(LIKE_THIS) {
            Some(lost) => format!("{lost}{left}\n{LIKE_THIS}"),
            None if why.contains(ASKED_THEN) => format!("{why}\n{left}"),
            None => format!("{why}\n{ASKED_THEN}\n{left}"),
        },
    })
}

impl SpliceApp {
    /// What an export of these frames shows that lost its place, what the user has not been told of yet first.
    /// They are told of it now.
    pub(crate) fn tell_left(&mut self, p: &Project, base: Option<&Path>, frames: (i64, i64)) -> Vec<String> {
        self.told_left(p, base, frames).0
    }

    /// The same, where nobody agreed to it. `agreed`: they said yes, to what they were told of and nothing else.
    pub(crate) fn not_agreed(
        &mut self,
        p: &Project,
        base: Option<&Path>,
        frames: (i64, i64),
        agreed: bool,
    ) -> Vec<String> {
        let (all, new) = self.told_left(p, base, frames);
        if agreed && !new { Vec::new() } else { all }
    }

    /// Which clips of `p` and of the sequences in it stand now, as the user was told.
    pub(crate) fn told_upright(
        &self,
        p: &ValidProject,
        base: Option<&Path>,
    ) -> impl Fn(&Project, &Clip) -> bool + use<> {
        let (p, base) = (p.clone(), base.map(Path::to_path_buf));
        let told = self.timeline.marks.told.clone();
        move |seq, c| {
            splice_engine::upright::stands(seq, base.as_deref(), c)
                && told.contains(&is_of(&p, seq, c, &stands_now(), &[]))
        }
    }

    /// The lines, and whether there is something new among them.
    fn told_left(&mut self, p: &Project, base: Option<&Path>, frames: (i64, i64)) -> (Vec<String>, bool) {
        let told = &mut self.timeline.marks.told;
        let (known, new): (Vec<Left>, Vec<Left>) =
            all_left(p, base, frames).into_iter().partition(|l| told.contains(&l.is));
        told.extend(new.iter().map(|l| l.is.clone()));
        let is_new = !new.is_empty();
        let mut lines: Vec<String> = Vec::new();
        for l in new.into_iter().chain(known) {
            if !lines.contains(&l.line) {
                lines.push(l.line);
            }
        }
        (lines, is_new)
    }
}
