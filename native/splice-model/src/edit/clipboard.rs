//! Cut, copy and paste of timeline clips (`workspace.js` `withLinked`, `pasteClips`): the clips
//! keep their tracks and the time between them, and land from the playhead with new ids and
//! link groups of their own. A paste overwrites what it lands on, as the source monitor's
//! Overwrite does (the reference refuses it); [`PasteMode::Insert`] makes room instead.
//!
//! Beyond the reference, a [`ClipSet`] carries the media its clips use, so it can be pasted
//! into another project or into a sequence with another frame rate: media the target does not
//! have comes along, and the clips move onto its frame grid as a sequence's do when its rate
//! changes ([`super::sequence`]).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use serde_json::Value;

use super::nest::{media_depth, referenced_media};
use super::ops::{Ctx, Lost, Outcome, clear_range, ensure_unblocked, insert_space, own_sound_transition};
use super::sequence::refit_clip;
use super::{Ids, commit, linked_clips};
use crate::error::{Code, Result, fail};
use crate::ids::{ClipId, LinkGroupId, MediaId};
use crate::input_color::{Input, asks, input_of};
use crate::schema::{Clip, Lane, Media, Project, Transition};
use crate::time::{FrameRate, Time};
use crate::valid::ValidProject;
use crate::validate::MAX_NEST_DEPTH;

/// Copied clips: in timeline order at the times they had, with the media they use.
#[derive(Clone, Debug, PartialEq)]
pub struct ClipSet {
    /// The clips.
    pub clips: Vec<Arc<Clip>>,
    /// Every media item they need (subclip parents and multicam angles too).
    pub media: Vec<Arc<Media>>,
    /// The rate of the sequence they came from.
    pub rate: FrameRate,
}

impl ClipSet {
    /// The same for another project than the one it was copied in, where the clips that something
    /// of these follows are not: it follows nothing. (What is pasted as clips sees to that itself.)
    pub fn elsewhere(&self) -> ClipSet {
        let mut set = self.clone();
        for c in &mut set.clips {
            crate::follow::rename(Arc::make_mut(c), |_| None);
        }
        set
    }

    /// The first frame any of the clips is on.
    fn first(&self) -> Time {
        let t = self.clips.iter().map(|c| c.start).min().unwrap_or(Time::ZERO);
        self.rate.frames(self.rate.frame_floor(t))
    }
}

/// How a paste treats what is already at the playhead.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PasteMode {
    /// What lies under a pasted clip on its own track goes: clips there are trimmed, split or
    /// removed, and nothing else moves. What lies in a gap between pasted clips stays.
    Overwrite,
    /// Later clips on the pasted tracks and on sync-locked tracks move along to make room.
    Insert,
}

/// Where a paste lands in the whole project.
#[derive(Clone, Copy, Debug, Default)]
pub struct Target<'a> {
    /// The clips come from this document: a media item with the same id is the same item.
    pub same_document: bool,
    /// The nested sequences open around this one, by id (a sequence cannot hold itself).
    pub open: &'a [String],
}

/// What a paste made.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Pasted {
    /// The new clips.
    pub clips: Vec<ClipId>,
    /// Their end.
    pub end: Time,
    /// The names of the media items that came along.
    pub media: Vec<String>,
    /// Items the project had already, with another input colour or LUT than the copied clips
    /// had: a sentence for each. The project's own stays.
    pub read_otherwise: Vec<String>,
    /// The new clips with something that followed a track of a clip that is not here: it follows
    /// nothing now.
    pub let_go: Vec<ClipId>,
}

/// Copies clips `ids`, with their linked partners when `linking`.
pub fn copy_clips(p: &ValidProject, ids: &[ClipId], linking: bool) -> Result<ClipSet> {
    let mut chosen: HashSet<&str> = HashSet::new();
    for c in ids.iter().filter_map(|id| p.clip(id)) {
        chosen.insert(c.id.as_str());
        chosen.extend(linked_clips(p, c, linking).into_iter().map(|o| o.id.as_str()));
    }
    let mut clips: Vec<Arc<Clip>> = p.clips.iter().filter(|c| chosen.contains(c.id.as_str())).cloned().collect();
    if clips.is_empty() {
        return fail(Code::InvalidArgument, "Select clips on the timeline first.");
    }
    clips.sort_by_key(|c| (c.start, c.track));
    // A transition from a clip that is not copied would have nothing to come from.
    let left_behind: HashSet<(Lane, i64)> = p
        .clips
        .iter()
        .filter(|c| !chosen.contains(c.id.as_str()))
        .map(|c| (c.lane(), p.frame_rate.frame_round(c.end())))
        .collect();
    let mut lost = Lost::default();
    for c in &mut clips {
        if (c.transition_kind() != Transition::None || own_sound_transition(c))
            && left_behind.contains(&(c.lane(), p.frame_rate.frame_round(c.start)))
        {
            lost.add(c);
            let c = Arc::make_mut(c);
            c.transition = Some(Transition::None);
            c.transition_before = None;
            c.transition_duration = None;
            c.transition_match_name = None;
            c.transition_clock = None;
            crate::transition::clear(c);
        }
    }
    // What was chosen for the sound of such a transition stays behind with it.
    for i in lost.choices(clips.iter()) {
        Arc::make_mut(&mut clips[i]).audio_transition = None;
    }
    // What followed a piece of a clip that was cut goes with the piece that is copied.
    crate::follow::to_copied(p, &mut clips);
    let media = referenced_media(p, &clips);
    Ok(ClipSet { clips, media, rate: p.frame_rate })
}

/// Pastes `set` with its first frame at the playhead. One edit; `made` says what was made.
pub fn paste_clips(
    p: &ValidProject,
    set: &ClipSet,
    mode: PasteMode,
    target: Target,
    ctx: Ctx,
    ids: &mut Ids,
    made: &mut Pasted,
) -> Outcome {
    if set.clips.is_empty() {
        return fail(Code::InvalidArgument, "Copy clips on the timeline first.");
    }
    ensure_unblocked(&ctx)?;
    let mut next = p.to_project();
    let mut brought = Brought { set, target, map: HashMap::new(), names: Vec::new(), read_otherwise: Vec::new() };
    for m in &set.media {
        brought.item(&mut next, &m.id, ids, 0)?;
    }
    let at = p.frame_rate.snap(ctx.time).max(Time::ZERO);
    let first = set.first();
    let mut groups: HashMap<LinkGroupId, usize> = HashMap::new();
    for g in set.clips.iter().filter_map(|c| c.link_group.as_ref()) {
        *groups.entry(g.clone()).or_default() += 1;
    }
    let mut links: HashMap<LinkGroupId, LinkGroupId> = HashMap::new();
    let mut clips = Vec::with_capacity(set.clips.len());
    for old in &set.clips {
        let mut c = (**old).clone();
        c.start -= first;
        if !super::uses::rename(&mut c, |id| brought.map.get(id).cloned()) {
            return fail(Code::ClipMediaMissing, "The source of a copied clip is gone.");
        }
        let mut c = refit_clip(&next, &c, set.rate, p.frame_rate)?;
        c.id = ids.fresh();
        c.start += at;
        c.premiere_index = None;
        c.premiere_track = None;
        c.link_group =
            c.link_group.filter(|g| groups[g] > 1).map(|g| links.entry(g).or_insert_with(|| ids.fresh()).clone());
        clips.push(c);
    }
    // What follows a copied clip follows its copy; what follows another goes on with it where that
    // clip is, in the sequence it was copied in, and follows nothing elsewhere.
    let copies: HashMap<&ClipId, ClipId> =
        set.clips.iter().zip(&clips).map(|(old, new)| (&old.id, new.id.clone())).collect();
    let mut let_go = Vec::new();
    for c in &mut clips {
        let here = |id: &ClipId| (target.same_document && p.clip(id).is_some()).then(|| id.clone());
        if crate::follow::rename(c, |id| copies.get(id).cloned().or_else(|| here(id))) {
            let_go.push(c.id.clone());
        }
    }
    crate::identity::renew(p, &mut clips);
    let clips: Vec<Arc<Clip>> = clips.into_iter().map(Arc::new).collect();
    let end = clips.iter().map(|c| c.end()).max().unwrap_or(at);
    *made = Pasted {
        clips: clips.iter().map(|c| c.id.clone()).collect(),
        end,
        media: brought.names,
        read_otherwise: brought.read_otherwise,
        let_go,
    };
    // `at_ends`: transitions that start where a pasted stretch ends go too.
    let place = |at_ends: bool, ids: &mut Ids| {
        let mut next = next.clone();
        match mode {
            PasteMode::Insert => {
                let lanes: HashSet<Lane> = clips.iter().map(|c| c.lane()).collect();
                let length = p.frame_rate.frames(p.frame_rate.frame_ceil(end - at));
                insert_space(p, &mut next, &lanes, at, length, ids)?;
            }
            PasteMode::Overwrite => {
                for ((from, to), lanes) in extents(&clips) {
                    clear_range(p, &mut next, &lanes, from, to, at_ends, ids)?.settle(&mut next);
                }
            }
        }
        next.clips.extend(clips.iter().cloned());
        commit(p, next, ctx)
    };
    let mut trial = ids.clone();
    match place(false, &mut trial) {
        // The clip after the paste dissolves in from the pasted one, which has no frames to
        // spare for it: the dissolve goes, not the paste.
        Err(e) if e.code == Code::TransitionHandles && mode == PasteMode::Overwrite => place(true, ids),
        placed => {
            *ids = trial;
            placed
        }
    }
}

/// The stretches of time `clips` cover on their tracks, with the tracks each is on (a picture
/// and its sound are cleared together, so the clips cut there keep their links). Clips that
/// touch are one stretch: each one cleared costs a pass over the sequence.
fn extents(clips: &[Arc<Clip>]) -> BTreeMap<(Time, Time), HashSet<Lane>> {
    let mut lanes: HashMap<Lane, Vec<(Time, Time)>> = HashMap::new();
    let mut ordered: Vec<&Arc<Clip>> = clips.iter().collect();
    ordered.sort_by_key(|c| c.start);
    for c in ordered {
        let list = lanes.entry(c.lane()).or_default();
        match list.last_mut().filter(|(_, to)| c.start <= *to) {
            Some((_, to)) => *to = c.end().max(*to),
            None => list.push((c.start, c.end())),
        }
    }
    let mut out: BTreeMap<(Time, Time), HashSet<Lane>> = BTreeMap::new();
    for (lane, list) in lanes {
        for extent in list {
            out.entry(extent).or_default().insert(lane);
        }
    }
    out
}

/// The media of a [`ClipSet`] being matched to a project's, or added to it.
struct Brought<'a> {
    set: &'a ClipSet,
    target: Target<'a>,
    /// The set's item id → the project's, and its nested sequence id.
    map: HashMap<MediaId, (MediaId, Option<Value>)>,
    names: Vec<String>,
    read_otherwise: Vec<String>,
}

impl Brought<'_> {
    /// Finds or adds the item `id` of the set (what it depends on first).
    fn item(&mut self, next: &mut Project, id: &MediaId, ids: &mut Ids, depth: usize) -> Result<MediaId> {
        if let Some((found, _)) = self.map.get(id) {
            return Ok(found.clone());
        }
        let gone = || fail(Code::ClipMediaMissing, "The source of a copied clip is gone.");
        let Some(old) = self.set.media.iter().find(|m| &m.id == id) else { return gone() };
        if depth > self.set.media.len() {
            return fail(Code::CircularSubclip, "The source of a copied clip refers to itself.");
        }
        let kept = self.target.same_document.then(|| next.media.iter().find(|m| &m.id == id).cloned()).flatten();
        let item = match kept {
            Some(m) => m,
            None => {
                if self.target.same_document && holds(old, self.target.open) {
                    return fail(Code::CircularNesting, "A sequence cannot be pasted inside itself.");
                }
                if self.target.open.len() + media_depth(old) > MAX_NEST_DEPTH {
                    return fail(Code::NestingTooDeep, format!("Maximum nesting depth is {MAX_NEST_DEPTH} levels."));
                }
                let mut m = (**old).clone();
                if let Some(parent) = &m.parent_media_id {
                    m.parent_media_id = Some(self.item(next, parent, ids, depth + 1)?);
                }
                if let Some(mc) = &mut m.multicam {
                    for a in &mut mc.angles {
                        a.media_id = self.item(next, &a.media_id, ids, depth + 1)?;
                    }
                }
                match next.media.iter().find(|o| same_source(o, &m)) {
                    Some(o) => {
                        self.read_otherwise.extend(reads_otherwise(o, &m));
                        o.clone()
                    }
                    None => {
                        if !self.target.same_document || next.media.iter().any(|o| o.id == m.id) {
                            m.id = ids.fresh();
                            renew(&mut m, ids);
                        }
                        if m.bin.as_ref().is_some_and(|b| !next.bins.iter().flatten().any(|o| o == b)) {
                            m.bin = None;
                        }
                        self.names.push(m.name.clone());
                        let m = Arc::new(m);
                        next.media.push(m.clone());
                        m
                    }
                }
            }
        };
        self.map.insert(id.clone(), (item.id.clone(), item.nested_sequence.clone()));
        Ok(item.id.clone())
    }
}

/// What to say when the project reads `here`, its own item, with another input colour or LUT
/// than the copied clips' project did (`there`). Of two items left to the file, one that has not
/// heard from it yet does not differ from the other.
fn reads_otherwise(here: &Media, there: &Media) -> Option<String> {
    let (a, b) = (input_of([here]), input_of([there]));
    let automatic = |i: &Option<Input>| match i {
        Some(Input::Color(c)) => c.detected,
        Some(Input::Lut(_)) => false,
        None => true,
    };
    let unheard = (asks(here) || asks(there)) && automatic(&a) && automatic(&b);
    let same = unheard
        || match (&a, &b) {
            (Some(Input::Color(a)), Some(Input::Color(b))) => a.space == b.space,
            _ => a == b,
        };
    let name = |i: Option<Input>| i.map_or("Automatic".into(), |i| i.name());
    (!same)
        .then(|| format!("{} keeps the input colour it has in this project ({}), not {}.", here.name, name(a), name(b)))
}

/// Whether `m` is, or holds, one of the nested sequences `open`.
fn holds(m: &Media, open: &[String]) -> bool {
    m.nested_sequence.as_ref().and_then(Value::as_str).is_some_and(|s| open.iter().any(|o| o == s))
        || m.nested_project.as_deref().is_some_and(|n| n.media.iter().any(|m| holds(m, open)))
}

/// Two media items play the same thing: the same file, range, angles or generator. (Nested
/// sequences are edited, so two of them are never taken for one.)
fn same_source(a: &Media, b: &Media) -> bool {
    let angles = |m: &Media| {
        m.multicam.as_ref().map(|c| {
            c.angles.iter().map(|a| (a.media_id.clone(), a.offset, a.source_in, a.duration)).collect::<Vec<_>>()
        })
    };
    a.nested_project.is_none()
        && b.nested_project.is_none()
        && a.kind == b.kind
        && a.src == b.src
        && a.original_src == b.original_src
        && a.duration == b.duration
        && a.still == b.still
        && a.native_generator == b.native_generator
        && a.adjustment == b.adjustment
        && a.parent_media_id == b.parent_media_id
        && (a.subclip_in, a.subclip_out, a.subclip_limits) == (b.subclip_in, b.subclip_out, b.subclip_limits)
        && angles(a) == angles(b)
        && (a.name == b.name || !a.src.is_empty())
}

/// New ids for the media and sequences nested in `m`, which comes from another project: an id
/// there says nothing about the item that has it here.
fn renew(m: &mut Media, ids: &mut Ids) {
    if m.nested_sequence.as_ref().is_some_and(|v| !v.is_null()) {
        m.nested_sequence = Some(Value::from(format!("nest-{}", ids.fresh::<String>())));
    }
    let Some(n) = m.nested_project.as_deref_mut() else { return };
    // The nest's own clips, markers and captions keep their ids: no later id may repeat one.
    ids.reserve_project(n);
    let mut map: HashMap<MediaId, (MediaId, Option<Value>)> = HashMap::new();
    for item in &mut n.media {
        let item = Arc::make_mut(item);
        let old = std::mem::replace(&mut item.id, ids.fresh());
        renew(item, ids);
        map.insert(old, (item.id.clone(), item.nested_sequence.clone()));
    }
    for item in &mut n.media {
        let item = Arc::make_mut(item);
        if let Some((new, _)) = item.parent_media_id.as_ref().and_then(|p| map.get(p)) {
            item.parent_media_id = Some(new.clone());
        }
        for a in item.multicam.iter_mut().flat_map(|c| &mut c.angles) {
            if let Some((new, _)) = map.get(&a.media_id) {
                a.media_id = new.clone();
            }
        }
    }
    n.clips.for_each_mut(|c| {
        if super::uses::named_by(c).next().is_some() {
            super::uses::rename(c.to_mut(), |id| map.get(id).cloned());
        }
    });
}

/// Copies of clips `ids` right after them (after the last one's end), with their linked
/// partners when linked selection is on. Later clips move along when they are in the way: a
/// duplicate never overwrites.
pub fn duplicate_clips(
    p: &ValidProject,
    chosen: &[ClipId],
    target: Target,
    ctx: Ctx,
    ids: &mut Ids,
    made: &mut Pasted,
) -> Outcome {
    let set = copy_clips(p, chosen, ctx.linking)?;
    let end = set.clips.iter().map(|c| c.end()).max().unwrap_or(Time::ZERO);
    let at = p.frame_rate.frames(p.frame_rate.frame_ceil(end));
    let shift = at - set.first();
    let later: Vec<&Arc<Clip>> = p.clips.iter().filter(|o| o.end() > at).collect();
    let in_the_way = set
        .clips
        .iter()
        .any(|c| later.iter().any(|o| o.lane() == c.lane() && o.start < c.end() + shift && o.end() > c.start + shift));
    let mode = if in_the_way { PasteMode::Insert } else { PasteMode::Overwrite };
    let target = Target { same_document: true, ..target };
    paste_clips(p, &set, mode, target, Ctx { time: at, ..ctx }, ids, made)
}
