//! Cut, copy and paste of timeline clips (`workspace.js` `withLinked`, `pasteClips`): the clips
//! keep their tracks and the time between them, and land from the playhead with new ids and
//! link groups of their own. As in the reference, a paste that would land on another clip is
//! refused; [`PasteMode::Insert`] makes room instead.
//!
//! Beyond the reference, a [`ClipSet`] carries the media its clips use, so it can be pasted
//! into another project or into a sequence with another frame rate: media the target does not
//! have comes along, and the clips move onto its frame grid as a sequence's do when its rate
//! changes ([`super::sequence`]).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use serde_json::Value;

use super::nest::{media_depth, referenced_media};
use super::ops::{Ctx, Outcome, ensure_unblocked, insert_space, locked_message};
use super::sequence::refit_clip;
use super::{Ids, commit, linked_clips};
use crate::error::{Code, Result, fail};
use crate::ids::{ClipId, LinkGroupId, MediaId};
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
    /// The first frame any of the clips is on.
    fn first(&self) -> Time {
        let t = self.clips.iter().map(|c| c.start).min().unwrap_or(Time::ZERO);
        self.rate.frames(self.rate.frame_floor(t))
    }
}

/// How a paste treats what is already at the playhead.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PasteMode {
    /// Refused where a clip is in the way.
    Place,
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
    for c in &mut clips {
        if c.transition_kind() != Transition::None
            && left_behind.contains(&(c.lane(), p.frame_rate.frame_round(c.start)))
        {
            let c = Arc::make_mut(c);
            c.transition = Some(Transition::None);
            c.transition_before = None;
            c.transition_duration = None;
            c.transition_match_name = None;
            c.transition_clock = None;
        }
    }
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
    let mut brought = Brought { set, target, map: HashMap::new(), names: Vec::new() };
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
        if p.track_locked(&old.kind, old.track) {
            return fail(Code::TrackLocked, locked_message(&old.kind, old.track));
        }
        let mut c = (**old).clone();
        c.start -= first;
        if let Some(id) = &c.media_id {
            let Some((id, sequence)) = brought.map.get(id) else {
                return fail(Code::ClipMediaMissing, "The source of a copied clip is gone.");
            };
            c.media_id = Some(id.clone());
            if c.nested_sequence.is_some() {
                c.nested_sequence = sequence.clone();
            }
        }
        let mut c = refit_clip(&next, &c, set.rate, p.frame_rate)?;
        c.id = ids.fresh();
        c.start += at;
        c.premiere_index = None;
        c.premiere_track = None;
        c.link_group =
            c.link_group.filter(|g| groups[g] > 1).map(|g| links.entry(g).or_insert_with(|| ids.fresh()).clone());
        clips.push(Arc::new(c));
    }
    let end = clips.iter().map(|c| c.end()).max().unwrap_or(at);
    if mode == PasteMode::Insert {
        let lanes: HashSet<Lane> = clips.iter().map(|c| c.lane()).collect();
        let length = p.frame_rate.frames(p.frame_rate.frame_ceil(end - at));
        insert_space(p, &mut next, &lanes, at, length, ids)?;
    }
    *made = Pasted { clips: clips.iter().map(|c| c.id.clone()).collect(), end, media: brought.names };
    next.clips.extend(clips);
    commit(p, next, ctx).map_err(|mut e| {
        if e.code == Code::Overlap && mode == PasteMode::Place {
            e.message.push_str(" Move the playhead to a gap, or use Paste insert to make room.");
        }
        e
    })
}

/// The media of a [`ClipSet`] being matched to a project's, or added to it.
struct Brought<'a> {
    set: &'a ClipSet,
    target: Target<'a>,
    /// The set's item id → the project's, and its nested sequence id.
    map: HashMap<MediaId, (MediaId, Option<Value>)>,
    names: Vec<String>,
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
                    Some(o) => o.clone(),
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
        if let Some((new, sequence)) = c.media_id.as_ref().and_then(|m| map.get(m)).cloned() {
            let c = c.to_mut();
            c.media_id = Some(new);
            if c.nested_sequence.is_some() {
                c.nested_sequence = sequence;
            }
        }
    });
}

/// Copies of clips `ids` right after them (after the last one's end), with their linked
/// partners when linked selection is on. Later clips move along when they are in the way.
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
    let ctx = Ctx { time: p.frame_rate.frames(p.frame_rate.frame_ceil(end)), ..ctx };
    let target = Target { same_document: true, ..target };
    let mut trial = ids.clone();
    match paste_clips(p, &set, PasteMode::Place, target, ctx, &mut trial, made) {
        Err(e) if e.code == Code::Overlap => paste_clips(p, &set, PasteMode::Insert, target, ctx, ids, made),
        placed => {
            *ids = trial;
            placed
        }
    }
}
