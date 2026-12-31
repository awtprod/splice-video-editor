//! The edit operations, ported from `engine.js` (`Editor.*`) and `workspace.js` (nudge,
//! markers). Each is a pure function of a project and its arguments: `Ok(Some(next))`,
//! `Ok(None)` for no change, or a typed refusal with the reference's message.
//!
//! Tolerances the reference writes in seconds (`1e-6`, `1e-5`, `.001`) are ticks here; every
//! timeline position is on the frame grid, so they decide exactly as the reference does.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use serde_json::Value;

use super::curves::{self, clip_keyframe_window, source_delta};
use super::{
    Edge, Ids, clip_at, commit, following_transition, is_blend, is_endless, is_still, linked_clips, media_duration_of,
    partners_at_edge, partners_within, requested_transition_length, resolve, scale, transition_before,
    transition_length, unscale,
};
use crate::error::{Code, ModelError, Result, fail};
use crate::ids::{ClipId, LinkGroupId, MediaId};
use crate::schema::*;
use crate::time::{FrameRate, Time};
use crate::valid::ValidProject;

use crate::time::TICKS_PER_SECOND;
// The reference's tolerances, in seconds: 1e-7, 1e-6, 1e-5, .001, .01, .05.
const E7: Time = Time::from_ticks(TICKS_PER_SECOND / 10_000_000);
const E6: Time = Time::from_ticks(TICKS_PER_SECOND / 1_000_000);
const E5: Time = Time::from_ticks(TICKS_PER_SECOND / 100_000);
const MS: Time = Time::MILLISECOND;
const CENTISECOND: Time = Time::from_ticks(TICKS_PER_SECOND / 100);
const FIFTY_MS: Time = Time::from_ticks(TICKS_PER_SECOND / 20);

thread_local! {
    static REFERENCE_ROUNDING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Run `f` with the reference's own rounding where splice-model deliberately differs (a trim
/// stopped by the source's limit, and a speed change, may then round past the source). For the
/// conformance test, which uses it to show that such a difference is that rounding and nothing
/// else; never for editing.
#[doc(hidden)]
pub fn with_reference_rounding<R>(f: impl FnOnce() -> R) -> R {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            REFERENCE_ROUNDING.with(|r| r.set(self.0));
        }
    }
    let _restore = Restore(REFERENCE_ROUNDING.with(|r| r.replace(true)));
    f()
}

fn reference_rounding() -> bool {
    REFERENCE_ROUNDING.with(|r| r.get())
}

/// The editor state an operation reads besides the project.
#[derive(Debug, Clone, Copy)]
pub struct Ctx<'a> {
    /// The playhead.
    pub time: Time,
    /// The selected clip.
    pub selected: Option<&'a str>,
    /// Linked selection on (and not suspended).
    pub linking: bool,
    /// While Splice's engine is stopped every edit is refused with this message
    /// (`Editor.setEditBlock`); operations that would change nothing still change nothing.
    pub block: Option<&'a str>,
}

impl Ctx<'_> {
    /// The editor state with linked selection off (`Editor.withoutLinks`).
    pub fn without_links(self) -> Self {
        Ctx { linking: false, ..self }
    }
}

/// Whether the conformance test's reference rounding is on (see [`with_reference_rounding`]).
#[doc(hidden)]
pub fn reference_rounding_on() -> bool {
    reference_rounding()
}

/// `assertEditable`: refuse while edits are blocked.
pub fn ensure_unblocked(ctx: &Ctx) -> Result<()> {
    match ctx.block {
        Some(message) => fail(Code::Refused, message),
        None => Ok(()),
    }
}

/// An operation's result: the next project, or `None` for no change.
pub type Outcome = Result<Option<ValidProject>>;

fn snap(p: &Project, t: Time) -> Time {
    p.frame_rate.snap(t)
}
fn frame(p: &Project) -> Time {
    p.frame_rate.frame()
}
/// Video track 1.
fn first_video() -> TrackRef {
    TrackRef::video(1).expect("track 1 exists")
}
/// Audio track 1.
fn first_audio() -> TrackRef {
    TrackRef::audio(1).expect("track 1 exists")
}
fn locked_message(kind: &ClipKind, track: TrackRef) -> String {
    format!("Unlock {} track {} before editing.", kind.as_str(), track.index())
}
/// `ensureEditable(clip, destination)`.
fn ensure_editable(p: &Project, clip: &Clip, destination: TrackRef) -> Result<()> {
    if p.track_locked(&clip.kind, clip.track) || p.track_locked(&clip.kind, destination) {
        return fail(Code::TrackLocked, locked_message(&clip.kind, clip.track));
    }
    Ok(())
}
pub(super) fn ensure_linked_editable(p: &Project, clip: &Clip, linking: bool) -> Result<()> {
    ensure_editable(p, clip, clip.track)?;
    for other in linked_clips(p, clip, linking) {
        ensure_editable(p, other, other.track)?;
    }
    Ok(())
}
fn find<'a>(p: &'a Project, id: &str) -> Option<&'a Arc<Clip>> {
    p.clip(id)
}
fn clip_mut<'a>(p: &'a mut Project, id: &str) -> Option<crate::clips::ClipMut<'a>> {
    let i = p.clips.position(id)?;
    Some(p.clips.make_mut(i))
}
/// The result of an edit that changes only the sequence's marks or track states: its clips and
/// media are the valid before-state's own, so the header's validation is the whole check.
fn header_only(next: Project) -> Result<ValidProject> {
    super::checks::validate_header(&next)?;
    Ok(ValidProject::checked_edit(next))
}
fn fresh_color() -> ClipColor {
    ClipColor { brightness: Some(100.0), contrast: Some(100.0), saturation: Some(100.0), ..Default::default() }
}

// ------------------------------------------------------------------ cutting

/// `shiftFadeClocks`: a piece's picture-dip and fade clocks continue where the original's were.
fn shift_fade_clocks(clip: &mut Clip, original: &Clip, shift: Time) {
    if let Some(c) = &original.picture_dip {
        clip.picture_dip = Some(Clock { origin: c.origin + scale(shift, c.rate), ..c.clone() });
    }
    if let Some(c) = &original.fade_clock {
        clip.fade_clock = Some(Clock { origin: c.origin + scale(shift, c.rate), ..c.clone() });
    }
}

/// `resizeKeyframes`: keys for a clip whose head moved by `shift` and whose length changed.
fn resize_keyframes(p: &Project, clip: &mut Clip, original: &Clip, shift: Time) {
    shift_fade_clocks(clip, original, shift);
    let Some(keys) = &original.keyframes else { return };
    clip.keyframes = Some(if shift.abs() < E6 && (original.duration - clip.duration).abs() < E6 {
        keys.clone()
    } else {
        clip_keyframe_window(keys, shift, shift + clip.duration, p.frame_rate)
    });
}

/// `splitClipAt`: cut `clip` at `cut`. `clip` becomes the left piece; the right piece (a new
/// id) is returned, or `None` when the cut is at an edge. `base` is the project before the edit
/// (the reference's transition index), `source` the project being edited.
pub fn split_clip_at(
    base: &Project,
    clip: &mut Clip,
    cut: Time,
    source: &Project,
    ids: &mut Ids,
) -> Result<Option<Clip>> {
    let offset = cut - clip.start;
    let duration = clip.duration;
    if offset <= E6 || offset >= duration - E6 {
        return Ok(None);
    }
    let kind = clip.transition_kind();
    if is_blend(&kind) && offset < transition_length(base, clip) - transition_before(base, clip) - E6 {
        return fail(Code::CutInsideTransition, "Move the cut outside the transition before splitting this clip.");
    }
    if kind == Transition::Native {
        return fail(Code::CutInsideTransition, "Replace the imported transition before splitting this clip.");
    }
    let following = following_transition(base, &clip.id).and_then(|f| {
        source
            .clips
            .iter()
            .find(|o| o.id == f.id && matches!(o.transition_kind(), Transition::Dissolve | Transition::Wipe))
    });
    if let Some(f) = following
        && cut > f.start - transition_before(base, f) + E6
    {
        return fail(Code::CutInsideTransition, "Move the cut outside the start of the following transition.");
    }
    let speed = clip.speed();
    let mut right = clip.clone();
    right.id = ids.fresh();
    right.start = cut;
    right.duration = duration - offset;
    right.source_in =
        if clip.is_reverse() { clip.source_in } else { clip.source_in + source_delta(clip, Time::ZERO, offset) };
    right.transition = Some(Transition::None);
    right.premiere_track = None;
    right.premiere_index = None;
    right.transition_before = None;
    right.transition_duration = None;
    right.transition_match_name = None;
    right.transition_clock = None;
    crate::transition::clear(&mut right);
    // How the sound comes in was chosen for the clip's cut, not for the one made here.
    if sound_choice(&right) {
        right.audio_transition = None;
    }
    for key in [
        "premiereTrack",
        "premiereIndex",
        "transitionBefore",
        "transitionDuration",
        "transitionMatchName",
        "transitionClock",
    ] {
        right.extra.shift_remove(key);
    }
    shift_fade_clocks(&mut right, clip, offset);
    if clip.picture_dip.is_some() && clip.transition_match_name.is_some() {
        right.transition_match_name = clip.transition_match_name.clone();
    }
    let mut keys = clip.keyframes.clone().unwrap_or_default();
    let fade_in = clip.fade_in.unwrap_or(Time::ZERO).clamp_to(Time::ZERO, duration);
    let fade_out = clip.fade_out.unwrap_or(Time::ZERO).clamp_to(Time::ZERO, duration);
    let in_fade = if reference_rounding() {
        // The reference compares its floats; at a cut exactly on a fade's end their noise decides.
        let rf = |t: Time| crate::migrate::reference_float(t, source.frame_rate);
        let (off, dur) = (rf(cut) - rf(clip.start), rf(duration));
        let fi = rf(clip.fade_in.unwrap_or(Time::ZERO)).clamp(0.0, dur);
        let fo = rf(clip.fade_out.unwrap_or(Time::ZERO)).clamp(0.0, dur);
        off < fi || off > dur - fo
    } else {
        offset < fade_in || offset > duration - fade_out
    };
    if clip.fade_clock.is_none() && in_fade {
        if keys.get("volume").is_some_and(|v| !v.is_empty()) {
            return fail(Code::CutInsideTransition, "Move the cut outside the combined fade and gain automation.");
        }
        let gain = clip.volume.unwrap_or(100.0);
        let mut times = vec![Time::ZERO, duration, fade_in.min(duration), (duration - fade_out).max(Time::ZERO)];
        let (fi, fo, d) = (fade_in.as_secs_f64(), fade_out.as_secs_f64(), duration.as_secs_f64());
        if fade_in > Time::ZERO && fade_out > Time::ZERO && fade_in + fade_out > duration {
            times.push(Time::from_secs_f64(d * fi / (fi + fo)).expect("finite"));
        }
        times.sort();
        times.dedup();
        let points = times
            .into_iter()
            .map(|t| {
                let ts = t.as_secs_f64();
                let a = if fi > 0.0 { ts / fi } else { 1.0 };
                let b = if fo > 0.0 { (d - ts) / fo } else { 1.0 };
                Keyframe {
                    time: t,
                    value: gain * 1f64.min(a).min(b),
                    interp: None,
                    in_handle: None,
                    out_handle: None,
                    ease: None,
                    extra: Default::default(),
                }
            })
            .collect();
        keys.insert("volume".into(), points);
        clip.fade_in = Some(Time::ZERO);
        right.fade_out = Some(Time::ZERO);
    }
    if clip.fade_clock.is_none() {
        clip.fade_out = Some(Time::ZERO);
        right.fade_in = Some(Time::ZERO);
    }
    if keys.values().any(|v| !v.is_empty()) {
        clip.keyframes = Some(clip_keyframe_window(&keys, Time::ZERO, offset, source.frame_rate));
        right.keyframes = Some(clip_keyframe_window(&keys, offset, duration, source.frame_rate));
    }
    clip.duration = offset;
    if clip.is_reverse() {
        clip.source_in += scale(duration - offset, speed);
    }
    Ok(Some(right))
}

/// `splitClips`: cut the chosen clips at a frame; members of a cut link group wholly after the
/// cut join the right-hand group.
pub(super) fn split_clips(
    base: &Project,
    source: &mut Project,
    chosen: &HashSet<ClipId>,
    cut: Time,
    ids: &mut Ids,
) -> Result<()> {
    let chosen_ids: Vec<&str> = chosen.iter().map(|c| c.as_str()).collect();
    let crossing_at: Vec<usize> = source
        .clips
        .positions_of(&chosen_ids)
        .into_iter()
        .filter(|&i| {
            let c = &source.clips[i];
            c.start < cut - E6 && c.end() > cut + E6
        })
        .collect();
    let crossing: HashSet<ClipId> = crossing_at.iter().map(|&i| source.clips[i].id.clone()).collect();
    let mut groups: HashMap<LinkGroupId, LinkGroupId> = HashMap::new();
    for &i in &crossing_at {
        if let Some(g) = &source.clips[i].link_group
            && !groups.contains_key(g)
        {
            groups.insert(g.clone(), ids.fresh());
        }
    }
    // The clips to visit, in timeline order: the crossing ones and the members of their groups.
    let mut visit: Vec<usize> = crossing_at.clone();
    for g in groups.keys() {
        let h = crate::clips::text_hash(g);
        visit.extend(source.clips.entries().filter(|(_, _, s)| s.group_hash == h).map(|(i, _, _)| i));
    }
    visit.sort_unstable();
    visit.dedup();
    let mut rights = Vec::new();
    for i in visit {
        let id = source.clips[i].id.clone();
        if crossing.contains(&id) {
            let mut c = (*source.clips[i]).clone();
            let right = split_clip_at(base, &mut c, cut, source, ids)?;
            source.clips.set(i, Arc::new(c));
            let Some(mut right) = right else { continue };
            if let Some(g) = &source.clips[i].link_group {
                right.link_group = groups.get(g).cloned();
            }
            rights.push(Arc::new(right));
        } else if let Some(g) = source.clips[i].link_group.clone()
            && groups.contains_key(&g)
            && source.clips[i].start >= cut - E6
        {
            source.clips.make_mut(i).link_group = groups.get(&g).cloned();
        }
    }
    source.clips.extend(rights);
    super::drop_lone_links(source);
    Ok(())
}

/// `Editor.split()`: cut the selected clip (or the top picture at the playhead) and its linked
/// partners at the playhead.
pub fn split(p: &ValidProject, ctx: Ctx, ids: &mut Ids) -> Outcome {
    let clip = ctx.selected.and_then(|id| find(p, id)).or_else(|| clip_at(p, &ClipKind::Video, ctx.time));
    let cut = snap(p, ctx.time);
    let Some(clip) = clip else { return Ok(None) };
    if cut <= clip.start || cut >= clip.end() {
        return Ok(None);
    }
    ensure_linked_editable(p, clip, ctx.linking)?;
    let mut chosen: HashSet<ClipId> = HashSet::from([clip.id.clone()]);
    chosen.extend(linked_clips(p, clip, ctx.linking).iter().map(|c| c.id.clone()));
    ensure_unblocked(&ctx)?;
    let mut next = p.to_project();
    split_clips(p, &mut next, &chosen, cut, ids)?;
    commit(p, next, ctx.without_links())
}

/// `Editor.addEditAll()`: cut every clip on an unlocked track at the playhead.
pub fn add_edit_all(p: &ValidProject, ctx: Ctx, ids: &mut Ids) -> Outcome {
    let cut = snap(p, ctx.time);
    let chosen: HashSet<ClipId> = p
        .clips
        .iter()
        .filter(|c| !p.track_locked(&c.kind, c.track) && c.start < cut - E6 && c.end() > cut + E6)
        .map(|c| c.id.clone())
        .collect();
    if chosen.is_empty() {
        return Ok(None);
    }
    ensure_unblocked(&ctx)?;
    let mut next = p.to_project();
    split_clips(p, &mut next, &chosen, cut, ids)?;
    commit(p, next, ctx.without_links())
}

/// Clip indices by sync-anchor shift.
type Buckets = Vec<(i64, Vec<usize>)>;

/// Link bookkeeping for edits that cut link groups apart (`linkSides`).
pub(super) struct LinkSides {
    anchors: HashMap<ClipId, f64>,
    origins: HashMap<ClipId, LinkGroupId>,
    sides: BTreeMap<String, LinkGroupId>,
}

impl LinkSides {
    fn new(source: &Project, groups: &HashSet<LinkGroupId>) -> LinkSides {
        let mut anchors = HashMap::new();
        let mut origins = HashMap::new();
        for c in &source.clips {
            if let Some(g) = c.link_group.as_ref().filter(|g| groups.contains(*g)) {
                anchors.insert(c.id.clone(), super::checks::sync_anchor(c));
                origins.insert(c.id.clone(), g.clone());
            }
        }
        LinkSides { anchors, origins, sides: BTreeMap::new() }
    }
    /// Whether `assign` would change a clip of this id.
    fn touches(&self, id: &str) -> bool {
        self.origins.contains_key(id)
    }
    fn assign(&mut self, piece: &mut Clip, original_id: &str, side: &str, ids: &mut Ids) {
        let Some(origin) = self.origins.get(original_id).cloned() else { return };
        let key = format!("{origin}:{side}");
        let group = self.sides.entry(key).or_insert_with(|| ids.fresh()).clone();
        let anchor = self.anchors[original_id];
        self.anchors.insert(piece.id.clone(), anchor);
        self.origins.insert(piece.id.clone(), origin);
        piece.link_group = Some(group);
    }
    pub(super) fn settle(&self, source: &mut Project) {
        let owned: HashSet<&LinkGroupId> = self.sides.values().collect();
        let fps = source.frame_rate.as_f64();
        let mut buckets: Vec<(LinkGroupId, Buckets)> = Vec::new();
        for (i, c) in source.clips.iter().enumerate() {
            let (Some(anchor), Some(g)) = (self.anchors.get(&c.id), c.link_group.as_ref()) else { continue };
            if !owned.contains(g) {
                continue;
            }
            let moved = crate::time::round_half_up((super::checks::sync_anchor(c) - anchor) * fps * 100.0) as i64;
            let entry = match buckets.iter().position(|(k, _)| k == g) {
                Some(n) => &mut buckets[n].1,
                None => {
                    buckets.push((g.clone(), Vec::new()));
                    &mut buckets.last_mut().expect("pushed").1
                }
            };
            match entry.iter_mut().find(|(m, _)| *m == moved) {
                Some((_, list)) => list.push(i),
                None => entry.push((moved, vec![i])),
            }
        }
        for (_, by_shift) in buckets {
            let mut sets: Vec<&Vec<usize>> = by_shift.iter().map(|(_, l)| l).collect();
            sets.sort_by_key(|s| std::cmp::Reverse(s.len()));
            let keep = if sets[0].len() >= 2 { Some(sets[0]) } else { None };
            for set in &sets {
                if keep.is_some_and(|k| std::ptr::eq(k, *set)) {
                    continue;
                }
                for &i in *set {
                    source.clips.make_mut(i).link_group = None;
                }
            }
        }
    }
}

fn lane_in(lanes: &HashSet<Lane>, c: &Clip) -> bool {
    lanes.contains(&c.lane())
}

/// Whether a sound clip has a transition by its own setting (not only by following its picture).
pub(super) fn own_sound_transition(c: &Clip) -> bool {
    matches!(c.audio_transition, Some(AudioTransition::Crossfade | AudioTransition::Dip))
}

/// Whether how a clip's sound comes in was chosen: a crossfade, a dip or a cut. The choice is made
/// for one transition, and goes when that does.
pub(super) fn sound_choice(c: &Clip) -> bool {
    own_sound_transition(c) || c.audio_transition == Some(AudioTransition::Cut)
}

/// The clips that lost their transition in an edit, for what was chosen for their sounds.
#[derive(Default)]
pub(super) struct Lost {
    clips: HashSet<ClipId>,
    /// Their links and starts, and whether a picture's transition is among them: a linked sound that
    /// starts with a picture came in with it. (A camera clip can lose its sound's crossfade alone.)
    links: HashMap<(LinkGroupId, Time), bool>,
}

impl Lost {
    /// `c`, as it was, lost its transition.
    pub(super) fn add(&mut self, c: &Clip) {
        self.clips.insert(c.id.clone());
        if let Some(g) = &c.link_group {
            *self.links.entry((g.clone(), c.start)).or_default() |=
                c.kind == ClipKind::Video && c.transition_kind() != Transition::None;
        }
    }

    /// The one rule for what was chosen for a sound (a crossfade, a dip or a cut): it was for the
    /// clip's own transition or a linked picture's, and goes when one of them went and none is left.
    /// The places in `clips`, as they are now, of those whose choice goes.
    pub(super) fn choices<'a>(&self, clips: impl Iterator<Item = &'a Arc<Clip>> + Clone) -> Vec<usize> {
        if self.clips.is_empty() {
            return Vec::new();
        }
        let blends = |c: &Clip| is_blend(&c.transition_kind());
        let link = |c: &Clip| c.link_group.clone().map(|g| (g, c.start)).filter(|l| self.links.contains_key(l));
        let pictures = clips.clone().filter(|c| c.kind == ClipKind::Video && blends(c));
        let left: HashSet<_> = pictures.filter_map(|c| link(c)).collect();
        let goes = |c: &Clip| {
            let with = if c.kind == ClipKind::Audio { link(c) } else { None };
            (self.clips.contains(&c.id) || with.as_ref().is_some_and(|l| self.links[l]))
                && with.is_none_or(|l| !left.contains(&l))
        };
        let gone = clips.enumerate().filter(|(_, c)| sound_choice(c) && !blends(c) && goes(c));
        gone.map(|(i, _)| i).collect()
    }
}

/// Takes away in `next` what was chosen for a sound whose transition is `lost`, also on a track the
/// edit is not on (one locked in `p` is left as it is).
fn drop_choices(p: &Project, next: &mut Project, lost: &Lost) {
    for i in lost.choices(next.clips.iter()) {
        if !p.track_locked(&next.clips[i].kind, next.clips[i].track) {
            next.clips.make_mut(i).audio_transition = None;
        }
    }
}

/// Whether the transition into `c` goes when what is between two times is taken out of its track
/// (`gone`), or something else is put there: it is on in that time, or its cut is at its edge.
pub fn transition_goes(p: &Project, c: &Clip, from: Time, to: Time, gone: bool) -> bool {
    let t = c.transition_kind();
    if !(is_blend(&t) || t == Transition::Native) {
        return false;
    }
    let head = c.start - transition_before(p, c);
    let tail = head + requested_transition_length(p, c);
    let cut_in_range = c.start >= from - E6 && if gone { c.start <= to + E6 } else { c.start < to - E6 };
    cut_in_range || (head < to - E6 && tail > from + E6)
}

/// `clearRange`: remove material between two times on the given lanes, cutting clips that
/// cross the range. Call `settle` on the result once the edit has moved what it moves.
pub(super) fn clear_range(
    base: &Project,
    source: &mut Project,
    lanes: &HashSet<Lane>,
    from: Time,
    to: Time,
    lift: bool,
    ids: &mut Ids,
) -> Result<LinkSides> {
    let crossing = |c: &Clip| lane_in(lanes, c) && c.start < to - E6 && c.end() > from + E6;
    let mut lost = Lost::default();
    for i in 0..source.clips.len() {
        let c = &source.clips[i];
        if lane_in(lanes, c) && transition_goes(source, c, from, to, lift) {
            lost.add(c);
            let mut c = source.clips.make_mut(i);
            c.transition = Some(Transition::None);
            c.transition_before = None;
            c.transition_duration = None;
            c.transition_clock = None;
            c.transition_match_name = None;
            crate::transition::clear(&mut c);
        }
    }
    drop_choices(base, source, &lost);
    let touched: HashSet<LinkGroupId> =
        source.clips.iter().filter(|c| crossing(c)).filter_map(|c| c.link_group.clone()).collect();
    let spanning: HashSet<LinkGroupId> = source
        .clips
        .iter()
        .filter(|c| {
            c.link_group.as_ref().is_some_and(|g| touched.contains(g))
                && !crossing(c)
                && c.start < from - E6
                && c.end() > to + E6
        })
        .filter_map(|c| c.link_group.clone())
        .collect();
    let mut links = LinkSides::new(source, &touched);
    let mut kept = crate::clips::Clips::new();
    let snapshot = source.clone();
    for (_, original, summary) in snapshot.clips.entries() {
        let spans = original.link_group.as_ref().is_some_and(|g| spanning.contains(g));
        let side = |s: &'static str| if spans { "spanning" } else { s };
        if !crossing(original) && !links.touches(&original.id) {
            kept.push_summarized(original.clone(), *summary);
            continue;
        }
        let mut clip = (**original).clone();
        if !crossing(original) {
            let s = side(if original.start >= to - E6 { "after" } else { "before" });
            links.assign(&mut clip, &original.id, s, ids);
            kept.push(Arc::new(clip));
            continue;
        }
        let head = original.start < from - E6;
        let tail = original.end() > to + E6;
        if head && tail {
            let mut middle = split_clip_at(base, &mut clip, from, &snapshot, ids)?.expect("inside");
            let mut right = split_clip_at(base, &mut middle, to, &snapshot, ids)?.expect("inside");
            links.assign(&mut clip, &original.id, side("before"), ids);
            links.assign(&mut right, &original.id, side("after"), ids);
            kept.push(Arc::new(clip));
            kept.push(Arc::new(right));
        } else if head {
            split_clip_at(base, &mut clip, from, &snapshot, ids)?;
            links.assign(&mut clip, &original.id, side("before"), ids);
            kept.push(Arc::new(clip));
        } else if tail {
            let Some(mut right) = split_clip_at(base, &mut clip, to, &snapshot, ids)? else { continue };
            right.premiere_index = original.premiere_index.clone();
            right.premiere_track = original.premiere_track.clone();
            right.id = original.id.clone();
            links.assign(&mut right, &original.id, side("after"), ids);
            kept.push(Arc::new(right));
        }
    }
    source.clips = kept;
    Ok(links)
}

/// `insertSpace`: open a gap on the target lanes and every sync-locked track.
pub(super) fn insert_space(
    base: &Project,
    source: &mut Project,
    lanes: &HashSet<Lane>,
    at: Time,
    length: Time,
    ids: &mut Ids,
) -> Result<()> {
    let moves = |p: &Project, c: &Clip| {
        !p.track_locked(&c.kind, c.track) && (lane_in(lanes, c) || p.sync_locked(&c.kind, c.track))
    };
    let touched: HashSet<LinkGroupId> = source
        .clips
        .iter()
        .filter(|c| moves(source, c) && c.start < at - E5 && c.end() > at + E5)
        .filter_map(|c| c.link_group.clone())
        .collect();
    let mut links = LinkSides::new(source, &touched);
    let mut additions = Vec::new();
    for i in 0..source.clips.len() {
        {
            let c = &source.clips[i];
            let untouched_before = !moves(source, c) || (c.start < at - E5 && c.end() <= at + E5);
            if untouched_before && !links.touches(&c.id) {
                continue;
            }
        }
        let mut clip = (*source.clips[i]).clone();
        let id = clip.id.clone();
        if !moves(source, &clip) {
            let side = if clip.start >= at - E5 { "after" } else { "before" };
            links.assign(&mut clip, &id, side, ids);
        } else if clip.start >= at - E5 {
            clip.start += length;
            links.assign(&mut clip, &id, "after", ids);
        } else if clip.end() > at + E5 {
            let right = split_clip_at(base, &mut clip, at, source, ids)?;
            links.assign(&mut clip, &id, "before", ids);
            if let Some(mut right) = right {
                right.start += length;
                links.assign(&mut right, &id, "after", ids);
                additions.push(Arc::new(right));
            }
        } else {
            links.assign(&mut clip, &id, "before", ids);
        }
        if *source.clips[i] != clip {
            source.clips.set(i, Arc::new(clip));
        }
    }
    source.clips.extend(additions);
    links.settle(source);
    Ok(())
}

// ------------------------------------------------------------------ delete, lift, extract

/// `Editor.deleteClips(ids, {ripple})`: delete (lift) or ripple delete clips and the linked
/// partners within them.
pub fn delete_clips(p: &ValidProject, chosen: &[ClipId], ripple: bool, ctx: Ctx, ids: &mut Ids) -> Outcome {
    let mut selected: HashSet<ClipId> = chosen.iter().cloned().collect();
    let members: Vec<&Arc<Clip>> = p.clips.iter().filter(|c| selected.contains(&c.id)).collect();
    for clip in &members {
        for linked in partners_within(p, clip, ctx.linking) {
            selected.insert(linked.id.clone());
        }
    }
    let mut removing: Vec<&Arc<Clip>> = p.clips.iter().filter(|c| selected.contains(&c.id)).collect();
    if removing.is_empty() {
        return Ok(None);
    }
    for clip in &removing {
        ensure_editable(p, clip, clip.track)?;
    }
    removing.sort_by_key(|c| c.start);
    let mut spans: Vec<(Time, Time)> = Vec::new();
    for clip in removing {
        match spans.last_mut() {
            Some(last) if clip.start <= last.1 + MS => last.1 = last.1.max(clip.end()),
            _ => spans.push((clip.start, clip.end())),
        }
    }
    let moves = |c: &Clip| !p.track_locked(&c.kind, c.track) && p.sync_locked(&c.kind, c.track);
    ensure_unblocked(&ctx)?;
    let mut next = p.to_project();
    next.clips.retain(|c| !selected.contains(&c.id));
    if ripple {
        let mut settles = Vec::new();
        if ctx.linking {
            for &(begin, end) in &spans {
                let spanning: HashSet<Lane> = next
                    .clips
                    .iter()
                    .filter(|c| {
                        c.link_group.is_some()
                            && moves(c)
                            && c.start < begin - E6
                            && c.end() > end + E6
                            && next.clips.iter().any(|o| {
                                o.link_group == c.link_group && o.id != c.id && moves(o) && o.start >= end - MS
                            })
                    })
                    .map(|c| c.lane())
                    .collect();
                if !spanning.is_empty() {
                    settles.push(clear_range(p, &mut next, &spanning, begin, end, false, ids)?);
                }
            }
        }
        next.clips.for_each_mut(|c| {
            if !moves(c) {
                return;
            }
            let shift =
                spans.iter().filter(|(_, end)| *end <= c.start + MS).fold(Time::ZERO, |sum, (b, e)| sum + (*e - *b));
            if shift != Time::ZERO {
                let start = snap(p, c.start - shift).max(Time::ZERO);
                c.to_mut().start = start;
            }
        });
        for links in &settles {
            links.settle(&mut next);
        }
    }
    super::drop_lone_links(&mut next);
    commit(p, next, ctx)
}

/// `Editor.liftRange({extract})`: remove the timeline In-Out range, leaving a gap (lift) or closing
/// it (extract). A lift is on every unlocked track; an extract is a ripple, see [`remove_ranges`].
pub fn lift_range(p: &ValidProject, extract: bool, ctx: Ctx, ids: &mut Ids) -> Outcome {
    let marks = p.marks.clone().unwrap_or_default();
    let (Some(from), Some(to)) = (marks.mark_in, marks.mark_out) else {
        return fail(Code::InvalidArgument, "Mark a timeline In and Out first (I and O).");
    };
    ensure_unblocked(&ctx)?;
    let mut next = p.to_project();
    clear_ranges(p, &mut next, &[(from, to)], extract, &[], ids)?;
    if extract {
        next.marks = None;
    }
    commit(p, next, ctx)
}

/// Removes several stretches of the timeline, one after another and apart from each other: what
/// [`lift_range`] does with each, in one edit and checked once, so that the hesitations of an hour
/// go in a moment. The marks stay.
///
/// Without `close` they go on every unlocked track. With it the gaps are closed, as in every ripple:
/// a track without sync lock stays as it is, unless it is one of `about`, the tracks the edit is
/// about; and the captions go along with what they are written under. It is refused where that would
/// pull linked clips apart.
pub fn remove_ranges(
    p: &ValidProject,
    ranges: &[(Time, Time)],
    close: bool,
    about: &[TrackRef],
    ctx: Ctx,
    ids: &mut Ids,
) -> Outcome {
    let ranges: Vec<(Time, Time)> = ranges.iter().map(|r| (snap(p, r.0), snap(p, r.1))).collect();
    if ranges.iter().any(|r| r.0 < Time::ZERO || r.1 <= r.0) || ranges.windows(2).any(|w| w[1].0 < w[0].1) {
        return fail(Code::InvalidArgument, "The stretches to remove have to come one after another.");
    }
    ensure_unblocked(&ctx)?;
    let mut next = p.to_project();
    clear_ranges(p, &mut next, &ranges, close, about, ids)?;
    commit(p, next, ctx)
}

/// Whether [`remove_ranges`] that closes the gaps cuts a clip and moves it.
pub fn ripples(p: &Project, about: &[TrackRef], c: &Clip) -> bool {
    !p.track_locked(&c.kind, c.track) && (about.contains(&c.track) || p.sync_locked(&c.kind, c.track))
}

/// Refuses to close a gap from `from` on where a clip would be cut or moved and one linked to it would
/// not, because its track does not go along: from there on the two would be out of sync.
fn partners_go_along(p: &Project, from: Time, goes: &dyn Fn(&Clip) -> bool) -> Result<()> {
    // (What ends before stays where it is on every track.)
    let linked = p.clips.iter().filter(|c| c.end() > from + E6).filter_map(|c| Some((c.link_group.as_ref()?, c)));
    let mut moved: HashMap<&LinkGroupId, &Arc<Clip>> = HashMap::new();
    let mut stay = Vec::new();
    for (group, c) in linked {
        if goes(c) {
            moved.entry(group).or_insert(c);
        } else {
            stay.push((group, c));
        }
    }
    let Some((with, c)) = stay.into_iter().find_map(|(g, c)| Some((moved.get(g)?, c))) else { return Ok(()) };
    let (why, how) = if p.track_locked(&c.kind, c.track) {
        ("is locked", format!("Unlock {}", c.track))
    } else {
        ("has its sync lock off", format!("Turn on the sync lock of {}", c.track))
    };
    let what = format!("{} {why}, and a clip on it is linked to one on {}", c.track, with.track);
    fail(Code::LinkedAligned, format!("{what}: the two would come out of sync. {how}, or unlink the clips."))
}

fn clear_ranges(
    p: &ValidProject,
    next: &mut Project,
    ranges: &[(Time, Time)],
    close: bool,
    about: &[TrackRef],
    ids: &mut Ids,
) -> Result<()> {
    let goes = |c: &Clip| if close { ripples(p, about, c) } else { !p.track_locked(&c.kind, c.track) };
    let lanes: HashSet<Lane> = p.clips.iter().filter(|c| goes(c)).map(|c| c.lane()).collect();
    if close && lanes.is_empty() && !p.clips.is_empty() {
        return fail(Code::Refused, "Every track is locked or has its sync lock off, so nothing would be taken out.");
    }
    if close && let Some(first) = ranges.first() {
        partners_go_along(p, first.0, &goes)?;
    }
    // From the last to the first, whose times then still hold.
    for &(from, to) in ranges.iter().rev() {
        let links = clear_range(p, next, &lanes, from, to, true, ids)?;
        if close {
            next.clips.for_each_mut(|c| {
                if lanes.contains(&c.lane()) && c.start >= to - E6 {
                    let start = snap(p, c.start - (to - from));
                    c.to_mut().start = start;
                }
            });
        }
        links.settle(next);
    }
    if close && let Some(captions) = &mut next.captions {
        // How much is gone before a time.
        let gone = |t: Time| ranges.iter().fold(Time::ZERO, |sum, r| sum + (t.min(r.1) - r.0).max(Time::ZERO));
        captions.retain_mut(|c| {
            let end = c.start + c.duration;
            let (start, end) = (c.start - gone(c.start), end - gone(end));
            let stays = end > start || c.duration <= Time::ZERO;
            (c.start, c.duration) = (start, end - start);
            stays
        });
    }
    Ok(())
}

// ------------------------------------------------------------------ placing source

/// Whether a media item carries sound (`hasSound`).
pub fn has_sound(p: &Project, item: &Media) -> bool {
    let sounds = |m: &Media| m.still != Some(true) && m.audio_channels.unwrap_or(0) > 0;
    if let Some(mc) = item.multicam.as_ref().filter(|m| !m.angles.is_empty()) {
        return mc.angles.iter().any(|a| {
            let (target, _) = super::resolve_subclip(p, p.media_by_id(&a.media_id).map(|m| m.as_ref()));
            target.is_some_and(|t| t.kind == MediaKind::Audio || sounds(t))
        });
    }
    if item.parent_media_id.is_some() {
        let (parent, _) = super::resolve_subclip(p, Some(item));
        return parent.is_some_and(|t| t.kind == MediaKind::Video && sounds(t));
    }
    item.kind == MediaKind::Video && sounds(item)
}

/// A source range for a new edit (`sourceSelection`).
#[derive(Debug, Clone)]
pub struct Selection {
    /// Source In.
    pub source_in: Time,
    /// Timeline length.
    pub duration: Time,
    /// The audio stream, when the source has several.
    pub audio_stream: Option<Value>,
}

/// `sourceSelection(item, marks, stream)`.
pub fn source_selection(
    p: &ValidProject,
    item: &Media,
    marks: &SourceMarks,
    stream: Option<&Value>,
) -> Result<Selection> {
    let used = p.clips.iter().find(|c| c.media_id.as_deref() == Some(&item.id)).map(|c| c.duration);
    let available = if item.duration != Time::ZERO { item.duration } else { used.unwrap_or(Time::from_secs(5)) };
    let rate = p.frame_rate;
    let whole = rate.frame_floor(available + Time::TICK);
    let mut selection = Selection {
        source_in: Time::ZERO,
        duration: if whole >= 1 { rate.frames(whole) } else { available },
        audio_stream: None,
    };
    if marks.mark_in.is_some() || marks.mark_out.is_some() {
        let from = marks.mark_in.map_or(Time::ZERO, |i| i.clamp_to(Time::ZERO, available));
        let to = marks.mark_out.map_or(available, |o| o.clamp_to(from, available));
        let frames = rate.frame_round(to - from).min(rate.frame_floor(available - from + Time::TICK));
        if frames < 1 {
            return fail(Code::InvalidArgument, "Mark a range at least one sequence frame long.");
        }
        selection = Selection { source_in: from, duration: rate.frames(frames), audio_stream: None };
    }
    if item.audio_streams.unwrap_or(0) > 1 {
        let streams = item.audio_streams.unwrap_or(0) as f64;
        let valid = match stream {
            Some(Value::Null) => true,
            Some(v) => v.as_f64().is_some_and(|n| n.fract() == 0.0 && n >= 0.0 && n < streams),
            None => false,
        };
        selection.audio_stream = Some(if valid {
            stream.cloned().expect("valid")
        } else {
            item.audio_stream.clone().unwrap_or(Value::Null)
        });
    }
    Ok(selection)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn base_clip(
    id: ClipId,
    kind: ClipKind,
    track: TrackRef,
    item: &Media,
    p: &Project,
    sel: &Selection,
    start: Time,
    speed: Option<f64>,
) -> Clip {
    let mut extra = Extra::new();
    if let Some(s) = &sel.audio_stream {
        extra.insert("audioStream".into(), s.clone());
    }
    let multicam_angle = item.multicam.as_ref().map(|mc| {
        mc.angles
            .iter()
            .position(|a| p.media_by_id(&a.media_id).is_some_and(|m| m.kind == MediaKind::Video))
            .unwrap_or(0) as u8
    });
    Clip {
        id,
        media_id: Some(item.id.clone()),
        kind,
        track,
        start,
        duration: sel.duration,
        source_in: sel.source_in,
        title: Some(String::new()),
        title_style: None,
        color: None,
        volume: Some(100.0),
        pan: None,
        opacity: None,
        transform: None,
        transition: Some(Transition::None),
        transition_duration: None,
        transition_before: None,
        transition_match_name: None,
        transition_style: None,
        transition_clock: None,
        picture_dip: None,
        fade_clock: None,
        fade_in: None,
        fade_out: None,
        audio_transition: None,
        link_group: None,
        enabled: None,
        embedded_audio: None,
        speed,
        reverse: None,
        multicam_angle,
        multicam_audio_angle: None,
        color_label: None,
        markers: None,
        keyframes: None,
        effects: None,
        finish: None,
        denoise: None,
        camera: None,
        placed: None,
        corner_pin: None,
        follow: None,
        raw_settings: None,
        audio_fx: None,
        separate: None,
        channel_map: None,
        audio_stream: sel.audio_stream.clone().filter(|v| !v.is_null()),
        nested_sequence: item.nested_sequence.clone().filter(|v| !v.is_null()),
        premiere_track: None,
        premiere_index: None,
        native_time_remap: None,
        extra: if sel.audio_stream.as_ref().is_some_and(Value::is_null) { extra } else { Extra::new() },
    }
}

/// `sourceClips`: the clips a new edit places (a linked picture and sound pair for camera media
/// with sound).
#[allow(clippy::too_many_arguments)]
fn source_clips(
    p: &Project,
    item: &Media,
    sel: &Selection,
    speed: Option<f64>,
    start: Time,
    video_track: Option<TrackRef>,
    audio_track: Option<TrackRef>,
    ids: &mut Ids,
) -> Vec<Clip> {
    if item.kind == MediaKind::Audio || video_track.is_none() {
        let track = audio_track.unwrap_or_else(first_audio);
        return vec![base_clip(ids.fresh(), ClipKind::Audio, track, item, p, sel, start, speed)];
    }
    let mut picture =
        base_clip(ids.fresh(), ClipKind::Video, video_track.expect("checked"), item, p, sel, start, speed);
    picture.color = Some(fresh_color());
    let Some(audio_track) = audio_track.filter(|_| has_sound(p, item)) else { return vec![picture] };
    let group: LinkGroupId = ids.fresh();
    picture.embedded_audio = Some(false);
    picture.link_group = Some(group.clone());
    let mut sound = base_clip(ids.fresh(), ClipKind::Audio, audio_track, item, p, sel, start, speed);
    sound.link_group = Some(group);
    vec![picture, sound]
}

/// How a source is placed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaceMode {
    /// Push later material right.
    Insert,
    /// Replace what is there.
    Overwrite,
    /// After the last clip on the target lanes.
    Append,
}

/// Arguments of [`place_source`].
#[derive(Debug, Clone)]
pub struct Placement {
    /// Insert, overwrite or append.
    pub mode: PlaceMode,
    /// The picture's video track (or, for a sound file, its audio track).
    pub track: Option<i64>,
    /// Where a camera clip's sound goes (`None`: picture only).
    pub audio_track: Option<i64>,
    /// Source marks to use instead of the item's own.
    pub marks: Option<SourceMarks>,
    /// A drop position (a drag), instead of the playhead and timeline marks.
    pub at: Option<Time>,
}

/// Where a source's picture and sound go.
#[derive(Debug, Default)]
struct Lanes {
    set: HashSet<Lane>,
    picture: Option<TrackRef>,
    sound: Option<TrackRef>,
}

/// The tracks a placed item goes on, checked: a picture (or a sound file) on `track`, a camera
/// clip's sound on `audio_track`.
fn target_lanes(p: &ValidProject, item: &Media, track: Option<i64>, audio_track: Option<i64>) -> Result<Lanes> {
    let picture_track = if item.kind == MediaKind::Video { track } else { None };
    let sound_track = if item.kind == MediaKind::Audio {
        track
    } else if has_sound(p, item) {
        audio_track
    } else {
        None
    };
    if picture_track.is_none() && sound_track.is_none() {
        if item.kind == MediaKind::Video && !has_sound(p, item) {
            return fail(Code::InvalidArgument, format!("{} has no sound to place on an audio track.", item.name));
        }
        return fail(Code::InvalidArgument, "Choose a timeline track.");
    }
    let mut lanes = Lanes::default();
    for (kind, n) in [(ClipKind::Video, picture_track), (ClipKind::Audio, sound_track)] {
        let Some(n) = n else { continue };
        let Some(track) = TrackRef::from_signed(n).filter(|t| t.is_audio() == (kind == ClipKind::Audio)) else {
            return fail(Code::InvalidArgument, "Choose a valid timeline track.");
        };
        if p.track_locked(&kind, track) {
            return fail(Code::TrackLocked, locked_message(&kind, track));
        }
        lanes.set.insert(track);
        if kind == ClipKind::Audio {
            lanes.sound = Some(track);
        } else {
            lanes.picture = Some(track);
        }
    }
    Ok(lanes)
}

/// `Editor.placeSource`: three- and four-point editing from a source into the timeline.
pub fn place_source(p: &ValidProject, id: &str, how: &Placement, ctx: Ctx, ids: &mut Ids) -> Outcome {
    let Some(item) = p.media_by_id(id) else { return fail(Code::InvalidArgument, "Media is unavailable.") };
    let Lanes { set: lane_set, picture, sound } = target_lanes(p, item, how.track, how.audio_track)?;
    let marks = how.marks.clone().or_else(|| item.source_marks.clone()).unwrap_or_default();
    let has_in = marks.mark_in.is_some();
    let has_out = marks.mark_out.is_some();
    let range = source_selection(p, item, &marks, item.source_audio_stream.as_ref())?;
    let timeline = p.marks.clone().unwrap_or_default();
    let rate = p.frame_rate;
    let (mut length, mut source_in, mut speed) = (range.duration, range.source_in, 1.0);
    let mut dragged = false;
    let mut start;
    if let Some(at) = how.at {
        start = at.max(Time::ZERO);
        dragged = true;
    } else if how.mode == PlaceMode::Append {
        start = p
            .clips
            .iter()
            .filter(|c| lane_set.contains(&c.lane()))
            .map(|c| c.end())
            .max()
            .unwrap_or(Time::ZERO)
            .max(Time::ZERO);
    } else if let (Some(tin), Some(tout)) = (timeline.mark_in, timeline.mark_out) {
        start = tin;
        length = rate.frames(rate.frame_round(tout - tin));
        if has_in && has_out && rate.frame_round(range.duration) != rate.frame_round(length) {
            speed = range.duration.ticks() as f64 / length.ticks() as f64;
            if !(0.1..=16.0).contains(&speed) {
                return fail(
                    Code::InvalidSpeed,
                    "Fitting this source range to the timeline range needs a speed outside 10% to 1600%.",
                );
            }
        } else if !has_in && has_out {
            source_in = marks.mark_out.expect("has out") - length;
        }
    } else if let Some(tin) = timeline.mark_in {
        start = tin;
    } else if let Some(tout) = timeline.mark_out {
        start = tout - length;
    } else {
        start = ctx.time;
    }
    start = snap(p, start);
    if start < Time::ZERO {
        return fail(Code::InvalidArgument, "The edit would start before the beginning of the sequence.");
    }
    if source_in < -E6 {
        return fail(Code::BeyondSource, "The source has too little media before its Out mark for this range.");
    }
    if item.still != Some(true)
        && item.duration != Time::ZERO
        && source_in + scale(length, speed)
            > item.duration + if reference_rounding() { CENTISECOND } else { Time::ZERO }
    {
        return fail(
            Code::BeyondSource,
            "The source has too little media after its In mark to fill the timeline range.",
        );
    }
    let selection =
        Selection { source_in: source_in.max(Time::ZERO), duration: length, audio_stream: range.audio_stream };
    let used_marks =
        !dragged && how.mode != PlaceMode::Append && (timeline.mark_in.is_some() || timeline.mark_out.is_some());
    ensure_unblocked(&ctx)?;
    let mut next = p.to_project();
    if how.mode == PlaceMode::Insert {
        insert_space(p, &mut next, &lane_set, start, length, ids)?;
    } else {
        clear_range(p, &mut next, &lane_set, start, start + length, false, ids)?.settle(&mut next);
    }
    let clips = source_clips(p, item, &selection, (speed != 1.0).then_some(speed), start, picture, sound, ids);
    next.clips.extend(clips.into_iter().map(Arc::new));
    super::subclips::let_new_go(p, &mut next, id);
    if used_marks {
        next.marks = None;
    }
    commit(p, next, ctx)
}

/// A source of [`place_in_a_row`], with the tracks [`Placement`] has for it.
#[derive(Debug, Clone)]
pub struct RowItem {
    /// The source.
    pub media: MediaId,
    /// Its picture's track, or a sound file's.
    pub track: Option<i64>,
    /// Its sound's track.
    pub audio_track: Option<i64>,
}

/// What [`place_in_a_row`] did.
#[derive(Debug)]
pub struct Row {
    /// `None`: nothing could be placed.
    pub next: Option<ValidProject>,
    /// How many were.
    pub placed: usize,
    /// Why the last item that could not be placed was left out.
    pub refused: Option<String>,
}

/// Whole sources one after another from `at` on, in one edit: what [`place_source`] does with
/// each at the end of the one before it, but checked once for all, so that a thousand are placed
/// in a moment. Those that go on no track are left out; where the timeline cannot make room, all are.
pub fn place_in_a_row(
    p: &ValidProject,
    items: &[RowItem],
    insert: bool,
    at: Time,
    ctx: Ctx,
    ids: &mut Ids,
) -> Result<Row> {
    ensure_unblocked(&ctx)?;
    let media: HashMap<&str, &Media> = p.media.iter().map(|m| (m.id.as_str(), &**m)).collect();
    let find = |i: &RowItem| -> Result<(Lanes, &Media, Selection)> {
        let Some(item) = media.get(i.media.as_str()) else {
            return fail(Code::InvalidArgument, "Media is unavailable.");
        };
        let lanes = target_lanes(p, item, i.track, i.audio_track)?;
        let marks = item.source_marks.clone().unwrap_or_default();
        Ok((lanes, item, source_selection(p, item, &marks, item.source_audio_stream.as_ref())?))
    };
    // Neighbours on the same tracks take their room together.
    struct Run {
        lanes: HashSet<Lane>,
        from: Time,
        to: Time,
        clips: Vec<Clip>,
    }
    let mut runs: Vec<Run> = Vec::new();
    let (mut placed, mut refused) = (0, None);
    let mut start = snap(p, at.max(Time::ZERO));
    for i in items {
        let (lanes, item, selection) = match find(i) {
            Ok(found) => found,
            Err(why) => {
                refused = Some(why.message);
                continue;
            }
        };
        let clips = source_clips(p, item, &selection, None, start, lanes.picture, lanes.sound, ids);
        let to = snap(p, start + selection.duration);
        match runs.last_mut().filter(|r| r.lanes == lanes.set) {
            Some(run) => {
                run.to = to;
                run.clips.extend(clips);
            }
            None => runs.push(Run { lanes: lanes.set, from: start, to, clips }),
        }
        start = to;
        placed += 1;
    }
    let mut next = p.to_project();
    for run in runs {
        // (Past everything there is nothing to move or to cut.)
        if next.clips.iter().any(|c| c.end() > run.from) {
            if insert {
                insert_space(p, &mut next, &run.lanes, run.from, run.to - run.from, ids)?;
            } else {
                clear_range(p, &mut next, &run.lanes, run.from, run.to, false, ids)?.settle(&mut next);
            }
        }
        next.clips.extend(run.clips.into_iter().map(Arc::new));
    }
    for i in items {
        super::subclips::let_new_go(p, &mut next, &i.media);
    }
    Ok(Row { next: if placed > 0 { commit(p, next, ctx)? } else { None }, placed, refused })
}

/// `Editor.addToTimeline(id)`: append a source after the last picture (sound files at the
/// playhead), on V1/A1.
pub fn add_to_timeline(p: &ValidProject, id: &str, ctx: Ctx, ids: &mut Ids) -> Outcome {
    let Some(item) = p.media_by_id(id) else { return Ok(None) };
    let start = if item.kind == MediaKind::Audio {
        ctx.time
    } else {
        p.clips
            .iter()
            .filter(|c| c.kind == ClipKind::Video)
            .map(|c| c.end())
            .max()
            .unwrap_or(Time::ZERO)
            .max(Time::ZERO)
    };
    let selection =
        source_selection(p, item, &item.source_marks.clone().unwrap_or_default(), item.source_audio_stream.as_ref())?;
    let track = if item.kind == MediaKind::Audio { first_audio() } else { first_video() };
    let sound = if item.kind == MediaKind::Audio {
        Some(track)
    } else if has_sound(p, item) {
        free_audio_track(p, start, start + selection.duration, first_audio(), None)
    } else {
        None
    };
    let clips = source_clips(p, item, &selection, None, start, Some(track), sound, ids);
    ensure_unblocked(&ctx)?;
    let mut next = p.to_project();
    next.clips.extend(clips.into_iter().map(Arc::new));
    super::subclips::let_new_go(p, &mut next, id);
    commit(p, next, ctx)
}

/// `freeAudioTrack`: the first unlocked audio track free between two times.
fn free_audio_track(p: &Project, from: Time, to: Time, preferred: TrackRef, ignore: Option<&str>) -> Option<TrackRef> {
    let mut candidates = vec![preferred];
    candidates.extend(
        (1..=64) /* the reference's freeAudioTrack looks at A1-A64 */
            .filter_map(TrackRef::audio)
            .filter(|t| *t != preferred),
    );
    candidates.into_iter().find(|&track| {
        !p.track_locked(&ClipKind::Audio, track)
            && !p.clips.iter().any(|c| {
                Some(c.id.as_str()) != ignore
                    && c.kind == ClipKind::Audio
                    && c.track == track
                    && c.start < to - E6
                    && c.end() > from + E6
            })
    })
}

// ------------------------------------------------------------------ moving and patching

/// A change to a clip's fields (`Editor.updateClip(id, patch)`): `Some` fields are set.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ClipPatch {
    /// New start.
    pub start: Option<Time>,
    /// New length.
    pub duration: Option<Time>,
    /// New source In.
    pub source_in: Option<Time>,
    /// New track.
    pub track: Option<i64>,
    /// New speed.
    pub speed: Option<f64>,
    /// Reverse on or off.
    pub reverse: Option<bool>,
    /// New transition.
    pub transition: Option<Transition>,
    /// The new transition's look (only with `transition`; without it, the plain one).
    pub transition_style: Option<crate::transition::TransitionStyle>,
    /// New transition length.
    pub transition_duration: Option<Time>,
    /// New lead of the transition before the cut.
    pub transition_before: Option<Time>,
    /// New colour label.
    pub color_label: Option<String>,
    /// New volume.
    pub volume: Option<f64>,
}

/// `Editor.updateClip(id, patch)`.
pub fn update_clip(p: &ValidProject, id: &str, patch: &ClipPatch, ctx: Ctx) -> Outcome {
    let Some(clip) = find(p, id) else { return Ok(None) };
    if let Some(t) = patch.track
        && (t.unsigned_abs() > 64 /* the reference's own updateClip limit */ || (if clip.kind == ClipKind::Audio { t >= 0 } else { t <= 0 }))
    {
        return fail(Code::InvalidArgument, "Choose a valid timeline track.");
    }
    let destination =
        patch.track.map_or(clip.track, |t| TrackRef::from_signed(t).expect("a track that exists: checked above"));
    ensure_editable(p, clip, destination)?;
    let clear_dip = (clip.picture_dip.is_some() || clip.transition_clock.is_some())
        && (patch.transition.is_some() || patch.transition_duration.is_some());
    let look = patch.transition.as_ref().and_then(|t| patch.transition_style.clone()?.tidy(t));
    let all_same = patch.start.is_none_or(|v| v == clip.start)
        && patch.duration.is_none_or(|v| v == clip.duration)
        && patch.source_in.is_none_or(|v| v == clip.source_in)
        && patch.track.is_none_or(|v| v == i64::from(clip.track.signed()))
        && patch.speed.is_none_or(|v| Some(v) == clip.speed)
        && patch.reverse.is_none_or(|v| Some(v) == clip.reverse)
        && patch
            .transition
            .as_ref()
            .is_none_or(|v| Some(v) == clip.transition.as_ref() && look == clip.transition_style)
        && patch.transition_duration.is_none_or(|v| Some(v) == clip.transition_duration)
        && patch.transition_before.is_none_or(|v| Some(v) == clip.transition_before)
        && patch.color_label.as_ref().is_none_or(|v| Some(v) == clip.color_label.as_ref())
        && patch.volume.is_none_or(|v| Some(v) == clip.volume);
    if !clear_dip && all_same {
        return Ok(None);
    }
    let linked_field = patch.start.is_some()
        || patch.duration.is_some()
        || patch.source_in.is_some()
        || patch.speed.is_some()
        || patch.reverse.is_some();
    let trimmed = patch.duration.is_some_and(|d| d != clip.duration);
    let edge = if trimmed && patch.start.is_some_and(|s| s != clip.start) { Edge::Start } else { Edge::End };
    let partners: Vec<&Arc<Clip>> = if !linked_field {
        Vec::new()
    } else if trimmed {
        partners_at_edge(p, clip, edge, ctx.linking)
    } else {
        linked_clips(p, clip, ctx.linking)
    };
    let mut changes: Vec<(ClipId, ClipPatch)> = vec![(ClipId::from(id), patch.clone())];
    for partner in partners {
        ensure_editable(p, partner, partner.track)?;
        let linked = ClipPatch {
            start: patch.start.map(|s| partner.start + s - clip.start),
            duration: patch.duration.map(|d| partner.duration + d - clip.duration),
            source_in: patch.source_in.map(|i| partner.source_in + i - clip.source_in),
            speed: patch.speed,
            reverse: patch.reverse,
            ..Default::default()
        };
        changes.push((partner.id.clone(), linked));
    }
    let mut next = p.to_project();
    for (cid, change) in &changes {
        let original = find(p, cid).expect("present");
        let start = change.start.unwrap_or(original.start);
        let source_in = change.source_in.unwrap_or(original.source_in);
        let duration = change.duration.unwrap_or(original.duration);
        let speed = change.speed.or(original.speed).unwrap_or(1.0);
        let beyond_source =
            || ModelError::new(Code::BeyondSource, "Clip extends beyond available source footage.").at_clip(cid);
        if start < Time::ZERO || source_in < Time::ZERO || duration <= Time::ZERO || !(0.1..=16.0).contains(&speed) {
            return Err(beyond_source());
        }
        let mut target = clip_mut(&mut next, cid).expect("present");
        if let Some(v) = change.start {
            target.start = snap(p, v);
        }
        if let Some(v) = change.duration {
            target.duration = snap(p, v);
        }
        if let Some(v) = change.source_in {
            target.source_in = v;
        }
        if let Some(v) = change.track {
            target.track = TrackRef::from_signed(v).expect("a track that exists: the patch was checked above");
        }
        if let Some(v) = change.speed {
            target.speed = Some(v);
        }
        if let Some(v) = change.reverse {
            // Only the source turns round. Fades and keyframes (volume, pan, motion) are times of the
            // clip on the timeline: they stay where they are drawn and heard.
            target.reverse = Some(v);
        }
        if let Some(v) = &change.transition {
            target.transition = Some(v.clone());
            target.transition_style = look.clone();
        }
        if let Some(v) = change.transition_duration {
            target.transition_duration = Some(v);
        }
        if let Some(v) = change.transition_before {
            target.transition_before = Some(v);
        }
        if let Some(v) = &change.color_label {
            target.color_label = Some(v.clone());
        }
        if let Some(v) = change.volume {
            target.volume = Some(v);
        }
        if target.id == id && clear_dip {
            target.picture_dip = None;
            target.transition_clock = None;
        }
        if change.transition == Some(Transition::None) {
            target.transition_before = None;
            target.transition_match_name = None;
        }
        if change.duration.is_some() {
            if change.speed.is_some()
                && let Some(keys) = original.keyframes.as_ref()
            {
                let ratio = target.duration.ticks() as f64 / original.duration.ticks() as f64;
                target.keyframes = Some(
                    keys.iter()
                        .map(|(k, points)| {
                            let scaled = points
                                .iter()
                                .map(|pt| Keyframe {
                                    time: curves::float_time(pt.time.as_secs_f64() * ratio, p.frame_rate),
                                    ..pt.clone()
                                })
                                .collect();
                            (k.clone(), scaled)
                        })
                        .collect(),
                );
            } else {
                let shift = if edge == Edge::Start { target.start - original.start } else { Time::ZERO };
                resize_keyframes(p, &mut target, original, shift);
            }
        }
        let reads_changed = change.duration.is_some() || change.source_in.is_some() || change.speed.is_some();
        if (reads_changed || reference_rounding())
            && let Some(limit) = source_limit(p, original)
        {
            // The reference checks the requested length at nominal speed. Native edits also
            // check the length actually written and integrate the candidate's resized ramp.
            let end = if reference_rounding() {
                source_in + scale(duration, speed)
            } else {
                source_end_used(&target, source_in, duration.max(target.duration), Time::ZERO)
            };
            if end > limit {
                return Err(beyond_source());
            }
        }
    }
    if patch.transition == Some(Transition::None) && clip.kind == ClipKind::Video && is_blend(&clip.transition_kind()) {
        let mut lost = Lost::default();
        lost.add(clip);
        drop_choices(p, &mut next, &lost);
    }
    commit(p, next, ctx)
}

/// One clip's new place in [`move_clips`].
#[derive(Debug, Clone)]
pub struct Move {
    /// The clip.
    pub id: ClipId,
    /// New start (snapped to the frame grid).
    pub start: Time,
    /// New track.
    pub track: i32,
}

/// `Editor.moveClips(placements)`: move clips, keeping their track spacing.
pub fn move_clips(p: &ValidProject, moves: &[Move], ctx: Ctx) -> Outcome {
    // The last placement of an id wins (the reference builds a Map); the clips move in timeline
    // order, found through the id index rather than by reading every clip.
    let by_id: HashMap<&str, &Move> = moves.iter().map(|m| (m.id.as_str(), m)).collect();
    let ids: Vec<&str> = by_id.keys().copied().collect();
    let at = p.clips.positions_of(&ids);
    ensure_unblocked(&ctx)?;
    let mut next = p.to_project();
    for i in at {
        let c = &p.clips[i];
        let m = by_id[c.id.as_str()];
        let Some(track) =
            TrackRef::from_signed(i64::from(m.track)).filter(|t| t.is_audio() == (c.kind == ClipKind::Audio))
        else {
            return Err(ModelError::new(
                Code::InvalidArgument,
                "There is no room to move the selection and keep its track spacing.",
            )
            .at_clip(&c.id)
            .at_path(format!("moves[{}].track={}", c.id, m.track)));
        };
        let start = snap(p, m.start);
        let mut c = next.clips.make_mut(i);
        c.start = start;
        c.track = track;
    }
    commit(p, next, ctx)
}

/// `workspace.js` nudge: move the chosen clips (and, with linked selection, their whole link
/// groups) by whole frames.
pub fn nudge(p: &ValidProject, chosen: &[ClipId], frames: i64, ctx: Ctx) -> Outcome {
    let mut ids: HashSet<&str> = chosen.iter().map(|c| c.as_str()).collect();
    if ctx.linking {
        for c in p.clips.iter().filter(|c| chosen.contains(&c.id)) {
            if let Some(g) = &c.link_group {
                ids.extend(p.clips.iter().filter(|o| o.link_group.as_ref() == Some(g)).map(|o| o.id.as_str()));
            }
        }
    }
    let picked: Vec<&Arc<Clip>> = p.clips.iter().filter(|c| ids.contains(c.id.as_str())).collect();
    if picked.is_empty() {
        return Ok(None);
    }
    let step = p.frame_rate.frames(frames);
    if picked.iter().any(|c| c.start + step < -E6) {
        return fail(Code::Refused, "The selection is already at the start of the sequence.");
    }
    let moves: Vec<Move> =
        picked.iter().map(|c| Move { id: c.id.clone(), start: c.start + step, track: c.track.signed() }).collect();
    move_clips(p, &moves, ctx)
}

// ------------------------------------------------------------------ trimming

fn bound_inf(t: Option<Time>) -> Time {
    t.unwrap_or(Time::MAX)
}

/// How much of a requested extension fits, including any ramp keys beyond the current cut.
fn ramp_extension(clip: &Clip, points: &[curves::Point], edge: Edge, requested: Time, end_limit: Option<Time>) -> Time {
    if requested <= Time::ZERO {
        return Time::ZERO;
    }
    let fits = |extension: Time| {
        let local = if edge == Edge::Start { -extension } else { clip.duration + extension };
        let Some(offset) = Time::from_secs_f64(curves::ramp_source(points, local.as_secs_f64())) else { return false };
        let source = clip.source_in + offset;
        if edge == Edge::Start { source >= Time::ZERO } else { end_limit.is_none_or(|end| source <= end) }
    };
    if fits(requested) {
        return requested;
    }
    // Speed keys are non-negative, so the playable extensions form one interval.
    let (mut lo, mut hi) = (0, requested.ticks());
    while hi - lo > 1 {
        let mid = lo + (hi - lo) / 2;
        if fits(Time::from_ticks(mid)) {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    Time::from_ticks(lo)
}

/// `Editor.trimEdge(id, edge, at, {ripple})`.
pub fn trim_edge(p: &ValidProject, id: &str, edge: Edge, at: Time, ripple: bool, ctx: Ctx) -> Outcome {
    let Some(clip) = find(p, id) else { return Ok(None) };
    let partners = partners_at_edge(p, clip, edge, ctx.linking);
    for member in std::iter::once(clip).chain(partners.iter().copied()) {
        ensure_editable(p, member, member.track)?;
    }
    let (old_start, old_end) = (clip.start, clip.end());
    let boundary = snap(p, at);
    let speed = clip.speed();
    let still = is_endless(p, clip);
    let source_end = media_duration_of(p, clip);
    let (earliest, latest) = if still {
        (Time::ZERO, Time::MAX)
    } else if !reference_rounding()
        && let Some(points) = curves::ramp_points(clip)
    {
        let requested = if edge == Edge::Start { old_start - boundary } else { boundary - old_end };
        let extension = ramp_extension(clip, &points, edge, requested, source_limit(p, clip));
        (old_start - extension, old_end + extension)
    } else {
        let earliest = match (clip.is_reverse(), source_end) {
            (true, Some(e)) => old_start - unscale(e - clip.source_in - scale(clip.duration, speed), speed),
            (true, None) => Time::MIN,
            (false, _) => old_start - unscale(clip.source_in, speed),
        };
        let latest = match (clip.is_reverse(), source_end) {
            (true, _) => old_end + unscale(clip.source_in, speed),
            (false, Some(e)) => old_start + unscale(e - clip.source_in, speed),
            (false, None) => Time::MAX,
        };
        (earliest, latest)
    };
    let f = frame(p);
    let new_start =
        if edge == Edge::Start { boundary.clamp_to(earliest.max(Time::ZERO), old_end - f) } else { old_start };
    let new_end = if edge == Edge::End { boundary.clamp_to(old_start + f, latest) } else { old_end };
    let mut shift = if edge == Edge::Start { new_start - old_start } else { new_end - old_end };
    // splice-model's own rounding (the reference's is kept for the conformance re-runs): the
    // edge moves with the drag or not at all, and no clip the trim touches reads past its source
    // (or further past it than before); see `trim_fit`.
    if !reference_rounding() {
        let old_edge = if edge == Edge::Start { old_start } else { old_end };
        let drag = at.cmp(&old_edge);
        if drag == std::cmp::Ordering::Equal {
            return Ok(None);
        }
        let with_drag = |s: Time| s.cmp(&Time::ZERO) == drag;
        if shift != Time::ZERO && !with_drag(shift) {
            // The one-frame minimum moved the edge against the drag (a clip shorter than a frame
            // dragged inward): the reference lengthens it; splice-model refuses. A source the
            // clip already reads past does the same: no change.
            let by_minimum = if edge == Edge::End { new_end == old_start + f } else { new_start == old_end - f };
            if by_minimum {
                return Err(ModelError::new(Code::MinimumLength, MINIMUM_LENGTH).at_clip(&clip.id));
            }
            return Ok(None);
        }
        let members: Vec<&Arc<Clip>> = std::iter::once(clip).chain(partners.iter().copied()).collect();
        shift = trim_fit(p, &members, edge, shift, ripple)?;
    }
    if shift == Time::ZERO {
        return Ok(None);
    }
    let member_ids: HashSet<&str> =
        std::iter::once(clip.id.as_str()).chain(partners.iter().map(|c| c.id.as_str())).collect();
    let ripple_shift = if edge == Edge::Start { -shift } else { shift };
    let member_list: Vec<&str> = member_ids.iter().copied().collect();
    let member_at = p.clips.positions_of(&member_list);
    for member in member_at.iter().map(|&i| &p.clips[i]) {
        let mspeed = member.speed();
        let next_in = member.source_in
            + if edge == Edge::Start && !member.is_reverse() {
                source_delta(member, Time::ZERO, shift)
            } else if edge == Edge::End && member.is_reverse() {
                -scale(shift, mspeed)
            } else {
                Time::ZERO
            };
        let next_duration = member.duration + if edge == Edge::Start { -shift } else { shift };
        let max = media_duration_of(p, member);
        let used_end = if member.ramp().is_some() {
            member.source_in
                + source_delta(member, Time::ZERO, if edge == Edge::Start { shift } else { Time::ZERO } + next_duration)
        } else {
            next_in + scale(next_duration, mspeed)
        };
        if next_duration < f - MS && !reference_rounding() {
            return Err(ModelError::new(Code::MinimumLength, MINIMUM_LENGTH).at_clip(&member.id));
        }
        // The reference allows 10 ms past the source's end and 1 ms before its start;
        // splice-model allows none (or no more than the clip already reads past).
        let (early, late) = if reference_rounding() {
            (-MS, max.map(|m| m + CENTISECOND))
        } else {
            (Time::ZERO.min(member.source_in), source_limit(p, member))
        };
        if next_duration < f - MS || (!is_endless(p, member) && (next_in < early || late.is_some_and(|l| used_end > l)))
        {
            return Err(ModelError::new(Code::BeyondSource, "Linked clip cannot be trimmed beyond its source.")
                .at_clip(&member.id));
        }
    }
    ensure_unblocked(&ctx)?;
    let mut next = p.to_project();
    for &i in &member_at {
        let original = &p.clips[i];
        let mut member = next.clips.make_mut(i);
        let mspeed = member.speed();
        if edge == Edge::Start {
            if !ripple {
                member.start = snap(p, member.start + shift);
            }
            if !member.is_reverse() {
                member.source_in = (member.source_in + source_delta(&member, Time::ZERO, shift)).max(Time::ZERO);
            }
            member.duration = snap(p, member.duration - shift);
        } else {
            member.duration = snap(p, member.duration + shift);
            if member.is_reverse() {
                member.source_in = (member.source_in - scale(shift, mspeed)).max(Time::ZERO);
            }
        }
        let ramped = original.ramp().is_some() && !reference_rounding();
        let head = match edge {
            Edge::End => Time::ZERO,
            // The source In was moved along the original ramp by this exact shift.
            Edge::Start if ramped => shift,
            Edge::Start if ripple => original.duration - member.duration,
            Edge::Start => member.start - original.start,
        };
        resize_keyframes(p, &mut member, original, head);
        if ramped
            && source_limit(p, original)
                .is_some_and(|limit| source_end_used(&member, member.source_in, member.duration, Time::ZERO) > limit)
        {
            return Err(ModelError::new(Code::BeyondSource, "Linked clip cannot be trimmed beyond its source.")
                .at_clip(&member.id));
        }
    }
    if ripple {
        next.clips.for_each_mut(|c| {
            if !member_ids.contains(c.id.as_str())
                && c.start >= old_end - MS
                && !p.track_locked(&c.kind, c.track)
                && p.sync_locked(&c.kind, c.track)
            {
                let start = snap(p, c.start + ripple_shift).max(Time::ZERO);
                c.to_mut().start = start;
            }
        });
    }
    commit(p, next, ctx)
}

/// The message of [`Code::MinimumLength`].
pub const MINIMUM_LENGTH: &str =
    "A clip is at least one timeline frame long: this trim would lengthen it against the drag.";

/// The furthest into its source a clip may read after an edit: the source's end, or where it
/// reads now when it already reads past it (an edit may not make that worse). `None`: a still or
/// a clip without a source length. With the reference's rounding, its 10 ms allowance.
pub fn source_limit(p: &Project, c: &Clip) -> Option<Time> {
    if is_endless(p, c) {
        return None;
    }
    let m = media_duration_of(p, c)?;
    if reference_rounding() {
        return Some(m + CENTISECOND);
    }
    Some(m.max(source_end_used(c, c.source_in, c.duration, Time::ZERO)))
}

/// Where in its source a clip with this In and length stops reading (`head`: how much of the
/// timeline before its first frame a start trim moved, for ramps).
pub(super) fn source_end_used(c: &Clip, source_in: Time, duration: Time, head: Time) -> Time {
    if c.ramp().is_some() {
        c.source_in + source_delta(c, Time::ZERO, head + duration)
    } else {
        source_in + scale(duration, c.speed())
    }
}

/// A trimmed member's new start, In and length for a shift, as the trim writes them.
fn trimmed(p: &Project, member: &Clip, edge: Edge, shift: Time, ripple: bool) -> (Time, Time, Time) {
    match edge {
        Edge::Start => {
            let start = if ripple { member.start } else { snap(p, member.start + shift) };
            let source_in = if member.is_reverse() {
                member.source_in
            } else {
                member.source_in + source_delta(member, Time::ZERO, shift)
            };
            (start, source_in, snap(p, member.duration - shift))
        }
        Edge::End => {
            let source_in =
                if member.is_reverse() { member.source_in - scale(shift, member.speed()) } else { member.source_in };
            (member.start, source_in, snap(p, member.duration + shift))
        }
    }
}

/// The trim's shift once every member's snapped length is kept with the drag, at least a frame
/// long and inside its source. A shift that is not whole frames (the source's off-grid limit
/// clamped it) is rounding the members' snapped lengths may overshoot, so the whole-frame shifts
/// just inside it (and one frame less) are tried too; a whole-frame shift is tried as asked.
/// `Ok(ZERO)`: the trimmed clip itself fits at none (no change). A linked partner that is shorter
/// than a frame, or reads past its source, at every shift tried refuses, as the reference does,
/// with the cause's own code.
fn trim_fit(p: &Project, members: &[&Arc<Clip>], edge: Edge, shift: Time, ripple: bool) -> Result<Time> {
    let f = frame(p);
    let sign = if shift < Time::ZERO { -1 } else { 1 };
    let whole = Time::from_ticks(shift.ticks() / f.ticks() * f.ticks());
    let mut candidates = vec![shift];
    if whole != shift {
        for c in [whole, whole - Time::from_ticks(f.ticks() * sign)] {
            if c != Time::ZERO && (c < Time::ZERO) == (shift < Time::ZERO) {
                candidates.push(c);
            }
        }
    }
    // The first partner that is short, or reads past its source, at the last shift tried.
    let (mut partner_short, mut partner_past): (Option<&str>, Option<&str>) = (None, None);
    for candidate in candidates {
        let (mut fits, mut any_moved, mut target_fits) = (true, false, true);
        let (mut short, mut past): (Option<&str>, Option<&str>) = (None, None);
        for (n, member) in members.iter().enumerate() {
            let (_, source_in, duration) = trimmed(p, member, edge, candidate, ripple);
            let moved = match edge {
                Edge::End => duration - member.duration,
                Edge::Start => member.duration - duration,
            };
            let with_drag = moved == Time::ZERO || (moved < Time::ZERO) == (shift < Time::ZERO);
            // The trimmed clip's own edge is what the drag moves.
            any_moved |= n == 0 && moved != Time::ZERO;
            let head = if edge == Edge::Start { candidate } else { Time::ZERO };
            let inside = is_endless(p, member)
                || (source_in >= Time::ZERO.min(member.source_in)
                    && source_limit(p, member).is_none_or(|l| source_end_used(member, source_in, duration, head) <= l));
            let long = duration >= f;
            if n == 0 {
                target_fits = with_drag && inside && long;
            }
            // A partner's shortfall counts only at a shift the trimmed clip itself can take.
            if n > 0 && target_fits {
                short = short.or((!long).then_some(member.id.as_str()));
                past = past.or((!inside).then_some(member.id.as_str()));
            }
            fits &= with_drag && inside && long;
        }
        // The trimmed clip can take this shift and a partner cannot: the partner lacks the
        // footage (or the length), and the trim is refused rather than shortened for it.
        if target_fits && any_moved {
            if let Some(id) = short {
                return Err(ModelError::new(Code::MinimumLength, MINIMUM_LENGTH).at_clip(id));
            }
            if let Some(id) = past {
                return Err(
                    ModelError::new(Code::BeyondSource, "Linked clip cannot be trimmed beyond its source.").at_clip(id)
                );
            }
        }
        // A shift the trimmed clip's snapped length does not follow moves no edge: no change
        // (a partner's own snapping, or a ripple by it, would only move sound clips by a fraction
        // of a frame, away from their pictures).
        if !any_moved {
            return Ok(Time::ZERO);
        }
        if fits {
            return Ok(candidate);
        }
        (partner_short, partner_past) = (short, past);
    }
    if let Some(id) = partner_short {
        return Err(ModelError::new(Code::MinimumLength, MINIMUM_LENGTH).at_clip(id));
    }
    if let Some(id) = partner_past {
        return Err(ModelError::new(Code::BeyondSource, "Linked clip cannot be trimmed beyond its source.").at_clip(id));
    }
    Ok(Time::ZERO)
}

/// `Editor.rollEdit(leftId, rightId, boundary)`: move a cut, trimming both sides.
pub fn roll_edit(p: &ValidProject, left_id: &str, right_id: &str, boundary: Time, ctx: Ctx) -> Outcome {
    let (Some(left), Some(right)) = (find(p, left_id), find(p, right_id)) else { return Ok(None) };
    if left.kind != right.kind || left.track != right.track || (left.end() - right.start).abs() > FIFTY_MS {
        return Ok(None);
    }
    let outgoing: Vec<&Arc<Clip>> =
        std::iter::once(left).chain(partners_at_edge(p, left, Edge::End, ctx.linking)).collect();
    let incoming: Vec<&Arc<Clip>> =
        std::iter::once(right).chain(partners_at_edge(p, right, Edge::Start, ctx.linking)).collect();
    let left_ids: HashSet<&str> = outgoing.iter().map(|c| c.id.as_str()).collect();
    let right_ids: HashSet<&str> = incoming.iter().map(|c| c.id.as_str()).collect();
    if incoming.iter().any(|c| left_ids.contains(c.id.as_str())) {
        return Ok(None);
    }
    for c in outgoing.iter().chain(&incoming) {
        ensure_editable(p, c, c.track)?;
    }
    let requested = boundary - right.start;
    let extension = snap(p, requested).abs();
    let f = frame(p);
    let neg = |t: Time| if t == Time::MAX { Time::MIN } else { -t };
    let earliest = outgoing
        .iter()
        .map(|c| f - c.duration)
        .chain(incoming.iter().map(|c| (-c.start).max(neg(edit_room(p, c, Edge::Start, extension)))))
        .max()
        .expect("clips");
    let latest = outgoing
        .iter()
        .map(|c| edit_room(p, c, Edge::End, extension))
        .chain(incoming.iter().map(|c| c.duration - f))
        .min()
        .expect("clips");
    let rate = p.frame_rate;
    let lower = rate.frames(rate.frame_ceil(earliest - E7));
    let upper = rate.frames(rate.frame_floor(latest + E7));
    if requested == Time::ZERO
        || lower > upper
        || (requested < Time::ZERO && lower > Time::ZERO)
        || (requested > Time::ZERO && upper < Time::ZERO)
    {
        return Ok(None);
    }
    let shift = snap(p, requested).clamp_to(lower, upper);
    if shift.abs() < E7 {
        return Ok(None);
    }
    ensure_unblocked(&ctx)?;
    let mut next = p.to_project();
    let both: Vec<&str> = left_ids.iter().chain(&right_ids).copied().collect();
    for i in p.clips.positions_of(&both) {
        let cid = next.clips[i].id.clone();
        let is_left = left_ids.contains(cid.as_str());
        let original = (**find(p, &cid).expect("present")).clone();
        let mut c = next.clips.make_mut(i);
        let speed = c.speed();
        if is_left {
            c.duration += shift;
            if c.is_reverse() {
                c.source_in = (c.source_in - scale(shift, speed)).max(Time::ZERO);
            }
            resize_keyframes(p, &mut c, &original, Time::ZERO);
        } else {
            c.start += shift;
            c.duration -= shift;
            if !c.is_reverse() {
                c.source_in = (c.source_in + source_delta(&c, Time::ZERO, shift)).max(Time::ZERO);
            }
            let head = c.start - original.start;
            resize_keyframes(p, &mut c, &original, head);
        }
        if source_limit(p, &original)
            .is_some_and(|limit| source_end_used(&c, c.source_in, c.duration, Time::ZERO) > limit)
        {
            return Ok(None);
        }
    }
    commit(p, next, ctx)
}

/// `Editor.slipClip(id, delta)`: move the source under a clip, keeping its place.
pub fn slip_clip(p: &ValidProject, id: &str, delta: Time, ctx: Ctx) -> Outcome {
    let Some(clip) = find(p, id) else { return Ok(None) };
    if media_duration_of(p, clip).is_none() || is_still(p, clip) {
        return Ok(None);
    }
    ensure_linked_editable(p, clip, ctx.linking)?;
    let members: Vec<&Arc<Clip>> = std::iter::once(clip).chain(linked_clips(p, clip, ctx.linking)).collect();
    let (mut lower, mut upper) = (Time::MIN, Time::MAX);
    for m in &members {
        if is_still(p, m) {
            continue;
        }
        let before = transition_before(p, m);
        let after = following_transition(p, &m.id)
            .map_or(Time::ZERO, |f| requested_transition_length(p, f) - transition_before(p, f));
        let (lead, trail) = if m.is_reverse() { (after, before) } else { (before, after) };
        // Slipping changes only the source In, so this interval bounds the entire shifted read,
        // including the transition handles on either side of the speed ramp.
        let head = source_delta(m, -lead, Time::ZERO);
        let tail = source_delta(m, Time::ZERO, m.duration + trail);
        lower = lower.max(head - m.source_in);
        upper = upper.min(bound_inf(media_duration_of(p, m)) - m.source_in - tail);
    }
    if lower > upper {
        return fail(Code::BeyondSource, "Not enough source footage to slip the clip and keep its transitions.");
    }
    let shift = snap(p, delta).clamp_to(lower, upper);
    if shift == Time::ZERO {
        return Ok(None);
    }
    let ids: HashSet<&str> = members.iter().map(|m| m.id.as_str()).collect();
    ensure_unblocked(&ctx)?;
    let mut next = p.to_project();
    let list: Vec<&str> = ids.iter().copied().collect();
    for i in p.clips.positions_of(&list) {
        let mut c = next.clips.make_mut(i);
        c.source_in = (c.source_in + shift).max(Time::ZERO);
    }
    commit(p, next, ctx)
}

/// Source footage available for a handle or an edit at a timeline edge.
fn source_room(c: &Clip, edge: Edge, requested: Time, source_end: Option<Time>) -> Time {
    if let Some(points) = curves::ramp_points(c) {
        return ramp_extension(c, &points, edge, requested, source_end);
    }
    if (edge == Edge::Start) != c.is_reverse() {
        unscale(c.source_in, c.speed())
    } else {
        source_end.map_or(Time::MAX, |end| unscale(end - c.source_in, c.speed()) - c.duration)
    }
}

fn edit_room(p: &Project, c: &Clip, edge: Edge, requested: Time) -> Time {
    if is_endless(p, c) { Time::MAX } else { source_room(c, edge, requested, media_duration_of(p, c)) }
}

/// `Editor.slideClip(id, delta)`: move a clip between its neighbours, which give and take the
/// frames.
pub fn slide_clip(p: &ValidProject, id: &str, delta: Time, ctx: Ctx) -> Outcome {
    let Some(clip) = find(p, id) else { return Ok(None) };
    let f = frame(p);
    let near = f.ticks() / 2;
    let close = |a: Time, b: Time| (a - b).abs().ticks() < near;
    struct Part<'a> {
        member: &'a Arc<Clip>,
        before: Option<&'a Arc<Clip>>,
        after: Option<&'a Arc<Clip>>,
        lane: Vec<&'a Arc<Clip>>,
    }
    let parts: Vec<Part> = std::iter::once(clip)
        .chain(partners_within(p, clip, ctx.linking))
        .map(|member| {
            let lane: Vec<&Arc<Clip>> =
                p.clips.iter().filter(|o| o.id != member.id && o.lane() == member.lane()).collect();
            let before = lane.iter().copied().find(|o| close(o.end(), member.start));
            let after = lane.iter().copied().find(|o| close(o.start, member.end()));
            Part { member, before, after, lane }
        })
        .collect();
    let extension = snap(p, delta).abs();
    let (mut lower, mut upper) = (Time::MIN, Time::MAX);
    for part in &parts {
        for item in [Some(part.member), part.before, part.after].into_iter().flatten() {
            ensure_editable(p, item, item.track)?;
        }
        let m = part.member;
        let end = m.end();
        match part.before {
            Some(b) => {
                lower = lower.max(f - b.duration);
                upper = upper.min(edit_room(p, b, Edge::End, extension));
            }
            None => {
                let prior = part.lane.iter().filter(|o| o.start < m.start).map(|o| o.end()).max().unwrap_or(Time::ZERO);
                lower = lower.max(prior.max(Time::ZERO) - m.start);
            }
        }
        match part.after {
            Some(a) => {
                upper = upper.min(a.duration - f);
                let room = edit_room(p, a, Edge::Start, extension);
                lower = lower.max(if room == Time::MAX { Time::MIN } else { -room });
            }
            None => {
                let later = part.lane.iter().filter(|o| o.start >= end - Time::from_ticks(near)).map(|o| o.start).min();
                if let Some(l) = later {
                    upper = upper.min(l - end);
                }
            }
        }
    }
    let rate = p.frame_rate;
    let lo = if lower == Time::MIN { Time::MIN } else { rate.frames(rate.frame_ceil(lower - E7)) };
    let hi = if upper == Time::MAX { Time::MAX } else { rate.frames(rate.frame_floor(upper + E7)) };
    if delta == Time::ZERO
        || lo > hi
        || (delta < Time::ZERO && lo > Time::ZERO)
        || (delta > Time::ZERO && hi < Time::ZERO)
    {
        return Ok(None);
    }
    let shift = snap(p, delta).clamp_to(lo, hi);
    if shift.abs() < E7 {
        return Ok(None);
    }
    ensure_unblocked(&ctx)?;
    let mut next = p.to_project();
    for part in &parts {
        {
            let mut m = clip_mut(&mut next, &part.member.id).expect("present");
            m.start = snap(p, m.start + shift);
        }
        if let Some(b) = part.before {
            let mut left = clip_mut(&mut next, &b.id).expect("present");
            let speed = left.speed();
            left.duration = snap(p, left.duration + shift);
            if left.is_reverse() {
                left.source_in = (left.source_in - scale(shift, speed)).max(Time::ZERO);
            }
            resize_keyframes(p, &mut left, b, Time::ZERO);
            if source_limit(p, b)
                .is_some_and(|limit| source_end_used(&left, left.source_in, left.duration, Time::ZERO) > limit)
            {
                return Ok(None);
            }
        }
        if let Some(a) = part.after {
            let mut right = clip_mut(&mut next, &a.id).expect("present");
            right.start = snap(p, right.start + shift);
            right.duration = snap(p, right.duration - shift);
            if !right.is_reverse() {
                right.source_in = (right.source_in + source_delta(a, Time::ZERO, shift)).max(Time::ZERO);
            }
            resize_keyframes(p, &mut right, a, shift);
            if source_limit(p, a)
                .is_some_and(|limit| source_end_used(&right, right.source_in, right.duration, Time::ZERO) > limit)
            {
                return Ok(None);
            }
        }
    }
    commit(p, next, ctx)
}

// ------------------------------------------------------------------ enable, link

/// `Editor.toggleEnabled(ids, lead)`: disable every chosen clip when the lead is enabled,
/// otherwise enable them all; linked partners within each clip come along.
pub fn toggle_enabled(p: &ValidProject, chosen: &[ClipId], lead: Option<&str>, ctx: Ctx) -> Outcome {
    let mut wanted: HashSet<ClipId> = chosen.iter().cloned().collect();
    let mut picked: Vec<&Arc<Clip>> = p.clips.iter().filter(|c| wanted.contains(&c.id)).collect();
    for clip in picked.clone() {
        for partner in partners_within(p, clip, ctx.linking) {
            if wanted.insert(partner.id.clone()) {
                picked.push(partner);
            }
        }
    }
    if picked.is_empty() {
        return Ok(None);
    }
    let lead = lead.or(chosen.first().map(|c| c.as_str()));
    let lead_clip = picked.iter().find(|c| Some(c.id.as_str()) == lead).unwrap_or(&picked[0]);
    let disable = lead_clip.is_enabled();
    let changing: Vec<&&Arc<Clip>> =
        picked.iter().filter(|c| c.is_enabled() == disable || (!disable && c.enabled.is_some())).collect();
    for c in &changing {
        ensure_editable(p, c, c.track)?;
    }
    if changing.is_empty() {
        return Ok(None);
    }
    ensure_unblocked(&ctx)?;
    let mut next = p.to_project();
    next.clips.for_each_mut(|c| {
        if wanted.contains(&c.id) {
            let target = if disable { Some(false) } else { None };
            if c.enabled != target {
                c.to_mut().enabled = target;
            }
        }
    });
    commit(p, next, ctx)
}

fn has_embedded_audio(p: &Project, clip: &Clip) -> bool {
    if clip.kind != ClipKind::Video || clip.embedded_audio == Some(false) {
        return false;
    }
    resolve(p, clip).item.is_some_and(|i| i.still != Some(true) && i.audio_channels.unwrap_or(0) > 0)
}

/// `detachAudio(source, clip)`: give a picture clip's embedded sound its own linked clip.
fn detach_audio(source: &mut Project, index: usize, ids: &mut Ids) -> Result<ClipId> {
    let clip = source.clips[index].clone();
    let Some(track) =
        free_audio_track(source, clip.start - transition_before(source, &clip), clip.end(), first_audio(), None)
    else {
        return fail(Code::Refused, "There is no free, unlocked audio track for this clip's sound.");
    };
    let group = clip.link_group.clone().unwrap_or_else(|| ids.fresh());
    let mut sound = Clip {
        id: ids.fresh(),
        kind: ClipKind::Audio,
        track,
        title: Some(String::new()),
        volume: Some(clip.volume.unwrap_or(100.0)),
        transition: Some(Transition::None),
        link_group: Some(group.clone()),
        color: None,
        transition_duration: None,
        transition_before: None,
        transition_match_name: None,
        transition_style: None,
        transition_clock: None,
        picture_dip: None,
        keyframes: None,
        effects: None,
        finish: None,
        denoise: None,
        camera: None,
        placed: None,
        corner_pin: None,
        follow: None,
        raw_settings: None,
        embedded_audio: None,
        color_label: None,
        markers: None,
        opacity: None,
        transform: None,
        title_style: None,
        audio_transition: None,
        channel_map: None,
        audio_fx: None,
        nested_sequence: None,
        premiere_track: None,
        premiere_index: None,
        native_time_remap: None,
        extra: Extra::new(),
        ..(*clip).clone()
    };
    if clip.picture_dip.is_some() {
        sound.picture_dip = clip.picture_dip.clone();
        if clip.transition_match_name.is_some() {
            sound.transition_match_name = clip.transition_match_name.clone();
        }
    }
    let mut picture = (*clip).clone();
    let mut keys = Keyframes::new();
    // The sound's own levels move to it; the picture keeps its speed ramp and the sound gets a
    // copy, so the two stay in step and the sound is heard as it was.
    for name in ["volume", "pan"] {
        if let Some(moved) = picture.keyframes.as_mut().and_then(|k| k.shift_remove(name)) {
            keys.insert(name.into(), moved);
        }
    }
    if let Some(ramp) = picture.keyframes.as_ref().and_then(|k| k.get("speed")) {
        keys.insert("speed".into(), ramp.clone());
    }
    if !keys.is_empty() {
        sound.keyframes = Some(keys);
    }
    // How a ramp sounds and a Premiere speed curve belong to the sound too.
    if let Some(mode) = clip.effects.as_ref().and_then(|e| e.speed_audio.clone()) {
        sound.effects = Some(Effects { speed_audio: Some(mode), ..Effects::default() });
    }
    sound.native_time_remap = clip.native_time_remap.clone();
    sound.audio_transition = clip.audio_transition.clone();
    sound.channel_map = clip.channel_map.clone();
    sound.audio_fx = clip.audio_fx.clone();
    picture.embedded_audio = Some(false);
    picture.link_group = Some(group);
    picture.pan = None;
    picture.separate = None;
    picture.fade_in = None;
    picture.fade_out = None;
    picture.fade_clock = None;
    let sound_id = sound.id.clone();
    source.clips.set(index, Arc::new(picture));
    source.clips.push(Arc::new(sound));
    Ok(sound_id)
}

/// A sound that is unlinked from its picture still comes in as it did with it: the crossfade or dip
/// it followed is its own now (its length, its part before the cut, its curve and its clock).
fn keep_sound_in(sound: &mut Clip, picture: &Clip) {
    let heard = |t: &Transition| matches!(t, Transition::Dissolve | Transition::Wipe | Transition::Fade);
    if sound.kind != ClipKind::Audio || heard(&sound.transition_kind()) {
        return;
    }
    let of = picture.transition_kind();
    // (A sound with a crossfade or dip of its own choosing took only the length from the picture.)
    let own = matches!(sound.audio_transition, Some(AudioTransition::Crossfade | AudioTransition::Dip));
    if !heard(&of) && !own {
        return;
    }
    if heard(&of) {
        sound.transition = Some(if of == Transition::Fade { Transition::Fade } else { Transition::Dissolve });
    }
    if picture.transition_duration.is_some() {
        sound.transition_duration = picture.transition_duration;
    }
    if picture.transition_before.is_some() {
        sound.transition_before = picture.transition_before;
    }
    if picture.transition_clock.is_some() {
        sound.transition_clock = picture.transition_clock.clone();
    }
    if picture.transition_match_name.as_deref() == Some("Constant Power") {
        sound.transition_match_name = picture.transition_match_name.clone();
    }
}

/// What [`toggle_link`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkResult {
    /// Linked clips were unlinked.
    Unlinked,
    /// A camera clip's sound was separated.
    Separated,
    /// The chosen clips were linked.
    Linked,
}

/// `Editor.toggleLink(ids)` (Ctrl/Cmd+L): unlink linked clips, separate a camera clip's
/// embedded sound, or link the chosen picture and sound.
pub fn toggle_link(
    p: &ValidProject,
    chosen: &[ClipId],
    ctx: Ctx,
    ids: &mut Ids,
) -> Result<Option<(ValidProject, LinkResult)>> {
    let picked: Vec<&Arc<Clip>> = p.clips.iter().filter(|c| chosen.contains(&c.id)).collect();
    if picked.is_empty() {
        return Ok(None);
    }
    let groups: HashSet<&LinkGroupId> = picked.iter().filter_map(|c| c.link_group.as_ref()).collect();
    if !groups.is_empty() {
        for c in p.clips.iter().filter(|c| c.link_group.as_ref().is_some_and(|g| groups.contains(g))) {
            ensure_editable(p, c, c.track)?;
        }
        ensure_unblocked(&ctx)?;
        let mut next = p.to_project();
        let pictures: HashMap<(LinkGroupId, i64), Arc<Clip>> = p
            .clips
            .iter()
            .filter(|c| c.kind == ClipKind::Video && c.link_group.as_ref().is_some_and(|g| groups.contains(g)))
            .map(|c| ((c.link_group.clone().expect("grouped"), p.frame_rate.frame_round(c.start)), c.clone()))
            .collect();
        next.clips.for_each_mut(|c| {
            if c.kind != ClipKind::Audio {
                return;
            }
            let Some(g) = &c.link_group else { return };
            let Some(picture) = pictures.get(&(g.clone(), p.frame_rate.frame_round(c.start))) else { return };
            keep_sound_in(c.to_mut(), picture);
        });
        next.clips.for_each_mut(|c| {
            if c.link_group.as_ref().is_some_and(|g| groups.contains(g)) {
                c.to_mut().link_group = None;
            }
        });
        return Ok(commit(p, next, ctx)?.map(|n| (n, LinkResult::Unlinked)));
    }
    if picked.len() == 1 {
        let clip = picked[0];
        if !has_embedded_audio(p, clip) {
            return fail(Code::Refused, "Select a picture clip and a sound clip to link them.");
        }
        ensure_editable(p, clip, clip.track)?;
        ensure_unblocked(&ctx)?;
        let mut next = p.to_project();
        let index = next.clip_index(&clip.id).expect("present");
        let sound_id = detach_audio(&mut next, index, ids)?;
        next.clips.make_mut(index).link_group = None;
        {
            let mut sound = clip_mut(&mut next, &sound_id).expect("pushed");
            sound.link_group = None;
            keep_sound_in(&mut sound, clip);
        }
        return Ok(commit(p, next, ctx)?.map(|n| (n, LinkResult::Separated)));
    }
    if picked.iter().any(|c| c.kind == ClipKind::Title) {
        return fail(Code::Refused, "Titles cannot be linked.");
    }
    for c in &picked {
        ensure_editable(p, c, c.track)?;
    }
    let group: LinkGroupId = ids.fresh();
    ensure_unblocked(&ctx)?;
    let mut next = p.to_project();
    next.clips.for_each_mut(|c| {
        if chosen.contains(&c.id) {
            c.to_mut().link_group = Some(group.clone());
        }
    });
    Ok(commit(p, next, ctx)?.map(|n| (n, LinkResult::Linked)))
}

// ------------------------------------------------------------------ tracks, marks, markers

/// A change to a track's controls.
#[derive(Debug, Clone, Copy, Default)]
pub struct TrackPatch {
    /// Lock.
    pub locked: Option<bool>,
    /// Sync lock.
    pub sync_locked: Option<bool>,
    /// Hide (picture tracks only).
    pub hidden: Option<bool>,
}

/// `Editor.setTrackState(track, kind, patch)`. Not an edit through the checks (the reference
/// writes it directly); a title lane's state is stored under its video track.
pub fn set_track_state(p: &ValidProject, track: TrackRef, kind: &ClipKind, patch: TrackPatch, ctx: Ctx) -> Outcome {
    // The kind names the track's kind (titles share video tracks): a sound kind on a video
    // track, or the reverse, names no track.
    if crate::schema::TrackKind::of(kind) != track.kind() {
        return fail(Code::InvalidArgument, "Choose a valid timeline track.");
    }
    let key_kind = if *kind == ClipKind::Title { "video" } else { kind.as_str() };
    let key = format!("{key_kind}:{}", track.signed());
    let mut current = p.track_state_of(kind, track);
    current.locked = Some(current.locked.unwrap_or(false));
    current.sync_locked = Some(current.sync_locked.unwrap_or(true));
    let mut next_state = current.clone();
    if let Some(v) = patch.locked {
        next_state.locked = Some(v);
    }
    if let Some(v) = patch.sync_locked {
        next_state.sync_locked = Some(v);
    }
    if let Some(v) = patch.hidden {
        next_state.hidden = Some(v);
    }
    if next_state.locked == current.locked
        && next_state.sync_locked == current.sync_locked
        && (next_state.hidden == Some(true)) == (current.hidden == Some(true))
    {
        return Ok(None);
    }
    if next_state.hidden == Some(true) && *kind == ClipKind::Audio {
        return fail(Code::InvalidArgument, "Mute audio tracks instead of hiding them.");
    }
    if next_state.hidden != Some(true) {
        next_state.hidden = None;
    }
    ensure_unblocked(&ctx)?;
    let mut next = p.to_project();
    let states = next.track_state.get_or_insert_with(BTreeMap::new);
    states.insert(key, next_state);
    states.remove(&format!("title:{}", track.signed()));
    Ok(Some(header_only(next)?))
}

/// `Editor.setMark(edge, at)`: a timeline In or Out on the frame `at` is in (Out includes it);
/// `None` clears it.
pub fn set_mark(p: &ValidProject, edge: Edge, at: Option<Time>, ctx: Ctx) -> Outcome {
    let mut marks = p.marks.clone().unwrap_or_default();
    match at {
        None => match edge {
            Edge::Start => marks.mark_in = None,
            Edge::End => marks.mark_out = None,
        },
        Some(t) => {
            let rate = p.frame_rate;
            let mut frame = rate.frame_round(t).max(0);
            let end_frame = rate.frame_ceil(p.timeline_end() - E6.min(Time::TICK));
            if edge == Edge::End && end_frame > 0 && frame == end_frame {
                frame = end_frame - 1;
            }
            let value = rate.frames(if edge == Edge::End { frame + 1 } else { frame });
            match edge {
                Edge::Start => marks.mark_in = Some(value),
                Edge::End => marks.mark_out = Some(value),
            }
            if let (Some(i), Some(o)) = (marks.mark_in, marks.mark_out)
                && o <= i
            {
                match edge {
                    Edge::Start => marks.mark_out = None,
                    Edge::End => marks.mark_in = None,
                }
            }
        }
    }
    let current = p.marks.clone().unwrap_or_default();
    if marks == current {
        return Ok(None);
    }
    ensure_unblocked(&ctx)?;
    let mut next = p.to_project();
    next.marks = Some(marks);
    Ok(Some(header_only(next)?))
}

/// `Editor.clearMarks()`.
pub fn clear_marks(p: &ValidProject, ctx: Ctx) -> Outcome {
    match &p.marks {
        Some(m) if m.mark_in.is_some() || m.mark_out.is_some() || !m.extra.is_empty() => {
            ensure_unblocked(&ctx)?;
            let mut next = p.to_project();
            next.marks = None;
            Ok(Some(header_only(next)?))
        }
        _ => Ok(None),
    }
}

/// `Editor.markClip(id)`: mark a clip's range.
pub fn mark_clip(p: &ValidProject, ctx: Ctx) -> Outcome {
    let clip = ctx.selected.and_then(|id| find(p, id)).or_else(|| clip_at(p, &ClipKind::Video, ctx.time));
    let Some(clip) = clip else { return fail(Code::InvalidArgument, "Select a clip to mark its range.") };
    ensure_unblocked(&ctx)?;
    let mut next = p.to_project();
    next.marks = Some(Marks { mark_in: Some(clip.start), mark_out: Some(snap(p, clip.end())), extra: Extra::new() });
    Ok(Some(header_only(next)?))
}

/// "Marker N", N one more than the highest such number among every sequence and clip marker
/// (`markers.js` nextName).
fn next_marker_name(p: &Project) -> String {
    let all = p.markers.iter().flatten().chain(p.clips.iter().flat_map(|c| c.markers.iter().flatten()));
    let highest = all
        .filter_map(|m| m.name.strip_prefix("Marker "))
        .filter(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        .map(|n| n.parse::<f64>().unwrap_or(f64::INFINITY))
        .fold(0.0, f64::max);
    format!("Marker {}", crate::js::number_text(highest + 1.0))
}

/// `markers.js` addSequence (M): a green sequence marker on the playhead's frame. On a frame that
/// has one the reference opens it in the Markers panel instead: no change.
pub fn add_marker(p: &ValidProject, ctx: Ctx, ids: &mut Ids) -> Outcome {
    let rate = p.frame_rate;
    let frame = rate.frame_round(ctx.time);
    if p.markers.iter().flatten().any(|m| rate.frame_round(m.time) == frame) {
        return Ok(None);
    }
    let marker = Marker {
        id: Some(ids.fresh()),
        name: next_marker_name(p),
        time: rate.frames(frame),
        color: Some("green".into()),
        note: None,
        duration: None,
        extra: Extra::new(),
    };
    ensure_unblocked(&ctx)?;
    let mut next = p.to_project();
    next.markers.get_or_insert_with(Vec::new).push(marker);
    commit(p, next, ctx)
}

/// `match-frame.js` sourceAt: a source time in the frame a clip shows at clip-local time `local`,
/// that is, one from which forward play shows the same frame. (Backwards the reference goes back
/// a *sequence* frame, which is another frame when the source has another rate or speed.)
pub fn source_at(clip: &Clip, local: Time) -> Time {
    if clip.is_reverse() {
        // Backwards a clip shows the last frame that starts 1 µs or more before `end`, forwards
        // the last that starts up to 1 µs after its time (`splice-engine`'s sampling).
        let end = clip.source_in + scale(clip.duration - local, clip.speed());
        return (end - E6 - E6).max(clip.source_in);
    }
    clip.source_in + source_delta(clip, Time::ZERO, local)
}

/// `match-frame.js` localFor: the clip-local time at which `clip`, in a sequence of rate `rate`,
/// shows source time `source`; `None` when it never does. Backwards that is the frame that
/// plays `source`: the inverse of [`marker_at`] and of [`source_at`], which the reference's
/// formula is only when the source has the sequence's rate and the clip its speed.
pub fn local_for(clip: &Clip, rate: FrameRate, source: Time) -> Option<Time> {
    let offset = source - clip.source_in;
    let span = source_delta(clip, Time::ZERO, clip.duration);
    // (A frame held to the end, or all through, is shown too; the reference has it not.)
    let last = source_delta(clip, clip.duration - rate.frame(), clip.duration);
    let end = if clip.is_reverse() || last > E6 { span - E6 } else { span + E6 };
    if offset < -E6 || offset >= end {
        return None;
    }
    if clip.is_reverse() {
        // From its end back; a time on a frame's edge belongs to the frame that ends its play there.
        let back = clip.duration - unscale(offset + E6, clip.speed());
        return Some(rate.frames((rate.frame_ceil(back) - 1).max(0)));
    }
    if curves::ramp_points(clip).is_none() {
        // (Not by its reciprocal, which has no number at a speed next to nothing.)
        return Some(unscale(offset, clip.speed()).max(Time::ZERO));
    }
    // A ramp's source position only grows with time: bisect it.
    let (mut low, mut high) = (Time::ZERO, clip.duration);
    while high - low > Time::TICK {
        let middle = low + Time::from_ticks((high - low).ticks() / 2);
        if source_delta(clip, Time::ZERO, middle) < offset - E6 { low = middle } else { high = middle }
    }
    Some(if low == Time::ZERO { low } else { high })
}

/// The timeline frame a marker at source time `source` shows on: where the editor lists it and
/// jumps to ([`local_for`]), but never past the clip's last frame. `None` when the clip does not
/// show it.
pub fn marker_frame(clip: &Clip, rate: FrameRate, source: Time) -> Option<i64> {
    let local = local_for(clip, rate, source)?;
    Some(rate.frame_round(clip.start + local).min(rate.frame_round(clip.end()) - 1))
}

/// The source time of a clip marker at clip-local time `local`: on a reversed clip the
/// reference's own time as long as that is in the frame shown.
pub fn marker_at(p: &ValidProject, clip: &Clip, local: Time) -> Time {
    marker_at_rate(p, clip, local, None)
}

/// How near a literal frame's edge, in frames, a time is on it: some microseconds.
const LITERAL_EDGE: f64 = 2e-4;

/// [`marker_at`], `probed` being the rate read from the file of a media item that stores none.
fn marker_at_rate(p: &ValidProject, clip: &Clip, local: Time, probed: Option<FrameRate>) -> Time {
    let shown = source_at(clip, local);
    if !clip.is_reverse() {
        return shown;
    }
    let r = resolve(p, clip);
    let stored = r.item.and_then(|m| match (m.fps, &m.nested_project) {
        (Some(fps), _) => FrameRate::from_fps(fps),
        (None, Some(nest)) => Some(nest.frame_rate),
        (None, None) => probed,
    });
    // (A sequence whose own rate is the literal 23.976 counts a 23.976 file's frames by that.)
    let same = stored.is_none_or(|f| (f.as_f64() - p.frame_rate.as_f64()).abs() <= 0.005);
    let rate = if same { p.frame_rate } else { stored.unwrap_or(p.frame_rate) };
    // A picture stored with a literal 23.976 or 29.97 counts frames a millionth shorter than the
    // file's 1001/24000 s or 1001/30000 s. Where the frame shown ends on such a literal frame's
    // edge, a time that close to a frame's edge is on it; elsewhere, and so in a long source,
    // the file's own frames count.
    let end = (shown + E6 + E6 + r.in_shift).as_secs_f64() * rate.nominal() as f64 * 0.999;
    let literal = same && rate.den() != 1 && (end - end.round()).abs() < LITERAL_EDGE;
    let slack = if literal { scale(shown + r.in_shift, 2e-6) } else { Time::ZERO };
    let theirs = clip.source_in + scale((clip.duration - frame(p) - local).max(Time::ZERO), clip.speed());
    let number = |t: Time| rate.frame_floor(t + r.in_shift + E6);
    if number(theirs + slack) == number(shown - slack) { theirs } else { shown }
}

/// `markers.js` addClip (Alt+M): a blue clip marker on the selected clip (or the clip under the
/// playhead) at the playhead's source frame. On a source frame that has one: no change.
pub fn add_clip_marker(p: &ValidProject, ctx: Ctx, ids: &mut Ids) -> Outcome {
    add_clip_marker_probed(p, ctx, ids, |_| None)
}

/// [`add_clip_marker`], with the frame rates read from the files of media items: used for items
/// that store none.
pub fn add_clip_marker_probed(
    p: &ValidProject,
    ctx: Ctx,
    ids: &mut Ids,
    probed: impl Fn(&crate::MediaId) -> Option<FrameRate>,
) -> Outcome {
    let eps = E6;
    let selected =
        ctx.selected.and_then(|id| find(p, id)).filter(|c| c.start <= ctx.time + eps && ctx.time < c.end() - eps);
    let clip =
        selected.or_else(|| clip_at(p, &ClipKind::Video, ctx.time)).or_else(|| clip_at(p, &ClipKind::Audio, ctx.time));
    let Some(clip) = clip.filter(|c| c.kind != ClipKind::Title) else {
        return fail(Code::InvalidArgument, "Select a clip under the playhead to add a clip marker.");
    };
    let at = snap(p, ctx.time);
    let local = (at - clip.start).max(Time::ZERO).min(clip.duration - frame(p));
    let source = marker_at_rate(p, clip, local, resolve(p, clip).item.and_then(|m| probed(&m.id)));
    let half = frame(p).ticks() / 2;
    if clip.markers.iter().flatten().any(|m| (m.time - source).abs().ticks() < half) {
        return Ok(None);
    }
    let seconds = (source.as_secs_f64() * 1e6).round() / 1e6;
    let marker = Marker {
        id: Some(ids.fresh()),
        name: next_marker_name(p),
        time: curves::float_time(seconds, p.frame_rate),
        color: Some("blue".into()),
        note: None,
        duration: None,
        extra: Extra::new(),
    };
    ensure_unblocked(&ctx)?;
    let mut next = p.to_project();
    clip_mut(&mut next, &clip.id).expect("present").markers.get_or_insert_with(Vec::new).push(marker);
    commit(p, next, ctx)
}

/// A change to a marker (`markers.js` update): `Some` fields are set; an empty note removes it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MarkerPatch {
    /// New name.
    pub name: Option<String>,
    /// New colour name.
    pub color: Option<String>,
    /// New note (`""` removes it).
    pub note: Option<String>,
    /// New length.
    pub duration: Option<Time>,
    /// New time.
    pub time: Option<Time>,
}

/// `markers.js` update(id, patch): change a sequence or clip marker, or remove it (`None`). One
/// undo step; a clip left without markers loses the list.
pub fn update_marker(p: &ValidProject, id: &str, patch: Option<&MarkerPatch>, ctx: Ctx) -> Outcome {
    let change = |list: &mut Vec<Marker>| -> bool {
        let Some(index) = list.iter().position(|m| m.id.as_deref() == Some(id)) else { return false };
        match patch {
            None => {
                list.remove(index);
            }
            Some(patch) => {
                let m = &mut list[index];
                if let Some(v) = &patch.name {
                    m.name = v.clone();
                }
                if let Some(v) = &patch.color {
                    m.color = Some(v.clone());
                }
                if let Some(v) = &patch.note {
                    m.note = (!v.is_empty()).then(|| v.clone());
                }
                if let Some(v) = patch.duration {
                    m.duration = Some(v);
                }
                if let Some(v) = patch.time {
                    m.time = v;
                }
            }
        }
        true
    };
    ensure_unblocked(&ctx)?;
    let mut next = p.to_project();
    let in_sequence = next.markers.as_mut().is_some_and(&change);
    if !in_sequence {
        let holder = next
            .clips
            .iter()
            .position(|c| c.markers.as_ref().is_some_and(|l| l.iter().any(|m| m.id.as_deref() == Some(id))));
        if let Some(i) = holder {
            let mut c = next.clips.make_mut(i);
            let list = c.markers.as_mut().expect("present");
            change(list);
            if list.is_empty() {
                c.markers = None;
            }
        }
    }
    commit(p, next, ctx)
}

/// What [`add_default_transition`] made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DefaultTransition {
    /// The clip that carries it.
    pub id: ClipId,
    /// Its length in frames.
    pub frames: i64,
    /// `center`, `start` or `end`.
    pub align: &'static str,
}

/// The unused footage at the cut `clip` starts on, in whole timeline frames up to `limit`:
/// before `clip`'s In point, and after the Out point of `outgoing` (stills, offline media and no
/// clip at all have as much as is asked for).
pub fn transition_room(p: &ValidProject, clip: &Clip, outgoing: Option<&Clip>, limit: i64) -> (i64, i64) {
    let rate = p.frame_rate;
    let spare_frames = |c: &Clip, edge: Edge| {
        let Some(item) = p.media_of(c) else { return limit };
        if item.still == Some(true) || item.offline == Some(true) {
            return limit;
        }
        let room = source_room(c, edge, rate.frames(limit), Some(item.duration));
        let room = if edge == Edge::Start { room.min(c.start) } else { room };
        ((room.as_secs_f64() * rate.as_f64() + 1e-6).floor().max(0.0) as i64).min(limit)
    };
    (spare_frames(clip, Edge::Start), outgoing.map_or(limit, |o| spare_frames(o, Edge::End)))
}

/// The clip that ends where `clip` starts, on the same track and of the same kind.
pub fn clip_before<'a>(p: &'a Project, clip: &Clip) -> Option<&'a Arc<Clip>> {
    let near = frame(p).ticks() / 2;
    p.clips
        .in_lane(clip.lane())
        .find(|c| c.kind == clip.kind && c.id != clip.id && (c.end() - clip.start).abs().ticks() < near)
}

/// `Editor.addDefaultTransition(kind, length, {track, at})` (Ctrl+D, Ctrl+Shift+D): a cross
/// dissolve (or crossfade) at the cut nearest `at` on `track`, `length` long and centred on the
/// cut; without the handles for that it starts or ends at the cut, and only then gets shorter.
pub fn add_default_transition(
    p: &ValidProject,
    audio: bool,
    length: Time,
    track: TrackRef,
    at: Time,
    ctx: Ctx,
) -> Result<Option<(ValidProject, DefaultTransition)>> {
    let rate = p.frame_rate;
    let kind = if audio { ClipKind::Audio } else { ClipKind::Video };
    let name = format!("{}{}", if audio { "A" } else { "V" }, track.index());
    let lane: Vec<&Arc<Clip>> = p.clips.iter().filter(|c| c.kind == kind && c.track == track).collect();
    let mut incoming: Option<&Arc<Clip>> = None;
    for c in &lane {
        if incoming.is_none_or(|i| (c.start - at).abs() < (i.start - at).abs()) {
            incoming = Some(c);
        }
    }
    let Some(incoming) = incoming else {
        return fail(
            Code::Refused,
            format!("There is no {} clip on {name} to add a transition to.", if audio { "sound" } else { "picture" }),
        );
    };
    ensure_editable(p, incoming, incoming.track)?;
    let outgoing = clip_before(p, incoming);
    let wanted = rate.frame_round(length).clamp(1, (7200.0 * rate.as_f64()) as i64);
    let (head_room, tail_room) = transition_room(p, incoming, outgoing.map(|o| &**o), wanted);
    let incoming_frames = rate.frame_round(incoming.duration).max(1);
    let modes: &[&'static str] = if outgoing.is_some() { &["center", "start", "end"] } else { &["start"] };
    for frames in (1..=wanted).rev() {
        for &align in modes {
            let before = match align {
                "center" => frames / 2,
                "end" => frames,
                _ => 0,
            };
            let after = frames - before;
            if before > head_room || after > tail_room || after > incoming_frames {
                continue;
            }
            let patch = ClipPatch {
                transition: Some(Transition::Dissolve),
                transition_duration: Some(rate.frames(frames)),
                transition_before: Some(rate.frames(before)),
                ..Default::default()
            };
            let made = DefaultTransition { id: incoming.id.clone(), frames, align };
            return Ok(update_clip(p, &incoming.id, &patch, ctx)?.map(|n| (n, made)));
        }
    }
    fail(
        Code::TransitionHandles,
        format!("The clips at this cut on {name} have no unused footage for a transition. Trim them to leave handles."),
    )
}

/// A transition's alignment on its cut (`Editor.transitionAlign`).
pub fn transition_align(p: &ValidProject, clip: &Clip) -> &'static str {
    let rate = p.frame_rate;
    let frames = rate.frame_round(requested_transition_length(p, clip));
    let before = rate.frame_round(transition_before(p, clip));
    if before == 0 {
        "start"
    } else if before == frames {
        "end"
    } else if before == frames.div_euclid(2) {
        "center"
    } else {
        "custom"
    }
}

/// `Editor.setTransitionTiming(id, {duration, align})`: a transition's length and its alignment
/// (`center`, `start` or `end`); either may be left out to keep it.
pub fn set_transition_timing(
    p: &ValidProject,
    id: &str,
    duration: Option<Time>,
    align: Option<&str>,
    ctx: Ctx,
) -> Outcome {
    let clip = find(p, id).filter(|c| c.transition.as_ref().is_some_and(|t| *t != Transition::None));
    let Some(clip) = clip else { return fail(Code::InvalidArgument, "Select a clip with an incoming transition.") };
    let rate = p.frame_rate;
    let frames = rate.frame_round(duration.unwrap_or_else(|| requested_transition_length(p, clip)));
    if frames < 1 {
        return fail(Code::InvalidArgument, "A transition is at least one frame long.");
    }
    let current = transition_align(p, clip);
    let mode = align.filter(|a| !a.is_empty()).or((current != "custom").then_some(current));
    let before = match mode {
        Some("center") => frames / 2,
        Some("end") => frames,
        Some("start") => 0,
        _ => frames.min(rate.frame_round(transition_before(p, clip))),
    };
    let patch = ClipPatch {
        transition_duration: Some(rate.frames(frames)),
        transition_before: Some(rate.frames(before)),
        ..Default::default()
    };
    update_clip(p, id, &patch, ctx)
}

// ------------------------------------------------------------------ transitions, speed

/// `Editor.addTransition()`: toggle a dissolve on the selected picture clip.
pub fn add_transition(p: &ValidProject, ctx: Ctx) -> Outcome {
    let Some(clip) = ctx.selected.and_then(|id| find(p, id)) else { return Ok(None) };
    if clip.kind != ClipKind::Video {
        return Ok(None);
    }
    let to = if clip.transition == Some(Transition::Dissolve) { Transition::None } else { Transition::Dissolve };
    update_clip(p, &clip.id, &ClipPatch { transition: Some(to), ..Default::default() }, ctx)
}

/// `Editor.setClipSpeed(id, speed)`: a constant speed, keeping the source span (to the nearest
/// timeline frame that the source can supply).
pub fn set_clip_speed(p: &ValidProject, id: &str, speed: f64, ctx: Ctx) -> Outcome {
    let Some(clip) = find(p, id) else { return Ok(None) };
    if clip.native_time_remap.is_some() {
        return fail(Code::InvalidSpeed, "Edit this Premiere speed curve in Premiere.");
    }
    if clip.ramp().is_some() {
        return fail(Code::InvalidSpeed, "Remove the speed ramp to set a constant speed.");
    }
    if !speed.is_finite() || !(0.1..=16.0).contains(&speed) {
        return fail(Code::InvalidSpeed, "Choose a clip speed between 10% and 1600%.");
    }
    let old = clip.speed();
    if (speed - old).abs() < 1e-6 {
        return Ok(None);
    }
    let fps = p.frame_rate.as_f64();
    // Source frames the clip plays, from its exact length (a sound clip's need not be whole
    // frames: 16 ms at 25 fps is 0.4 frame); the reference counts a float, whose noise decides
    // exact halves (see the conformance test's half-frame ties).
    let source_frames = if reference_rounding() {
        crate::migrate::reference_float(clip.duration, p.frame_rate) * old * fps
    } else {
        clip.duration.ticks() as f64 / p.frame_rate.frame_ticks_f64() * old
    };
    let available = match media_duration_of(p, clip) {
        Some(m) if !is_still(p, clip) => Some(m - clip.source_in),
        _ => None,
    };
    let mut frames = crate::time::round_half_up(source_frames / speed);
    let reads = |frames: f64| scale(p.frame_rate.frames(frames as i64), speed);
    let available_f = |a: Time| {
        if reference_rounding() {
            let m = media_duration_of(p, clip).map_or(f64::INFINITY, |m| m.as_secs_f64());
            m - crate::migrate::reference_float(clip.source_in, p.frame_rate)
        } else {
            a.as_secs_f64()
        }
    };
    // The reference floors when rounding reads more than 10 ms past the source; splice-model
    // when it reads past it at all.
    let slack = if reference_rounding() { 0.01 } else { 0.0 };
    if available.is_some_and(|a| frames * speed / fps > available_f(a) + slack) {
        frames = (source_frames / speed + 1e-6).floor();
    }
    // The reference lets a new speed read up to 10 ms past the source; splice-model keeps this
    // clip inside it (or no further past than before). Linked partners the change reaches are
    // checked by `update_clip`, which refuses one that would read past its source.
    if let Some(limit) = source_limit(p, clip).filter(|_| !reference_rounding()) {
        while frames >= 1.0 && clip.source_in + reads(frames) > limit {
            frames -= 1.0;
        }
        let _ = available;
    }
    if frames < 1.0 {
        return fail(Code::InvalidSpeed, "This speed would make the clip shorter than a timeline frame.");
    }
    let duration = p.frame_rate.frames(frames as i64);
    update_clip(p, id, &ClipPatch { speed: Some(speed), duration: Some(duration), ..Default::default() }, ctx)
}
