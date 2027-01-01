//! The gate every edit passes (`Editor.editProject`): the engine-stopped block,
//! `normalizeRamps`, `dropLoneLinks` when linking is off, `validateProject`,
//! `assertLockedTracksUnchanged`, `assertLinksStayAligned` when linking is on,
//! `assertNoNewOverlaps` and `assertTransitionHandles`, in that order, with the reference's
//! messages.
//!
//! # Incremental
//!
//! An edit's cost follows what it changed, not the project's size. Unchanged clips are the
//! previous state's own `Arc`s, so one pass of pointer lookups finds the clips an edit made or
//! changed (a changed clip pairs with its prior by id) and those it removed. Validation then
//! checks only those clips, the project's settings when they changed, and everything when the
//! media pool changed (no edit operation changes it). Locks, links, overlaps and transition
//! handles look only at the touched clips, link groups and lanes, as the reference's delta checks
//! do.
//!
//! Debug builds (every test) also run the full `validateProject` after each commit and require
//! the same outcome, so the incremental checks are proven equivalent on every traced edit.

use std::borrow::Cow;
use std::cell::OnceCell;
use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasherDefault, Hasher};
use std::sync::Arc;

use serde_json::Value;

use super::{curves, requested_transition_length, transition_before};
use crate::error::{Code, ModelError, Result, fail};
use crate::ids::ClipId;
use crate::schema::{Clip, ClipKind, Lane, Media, Project, TrackRef, Transition};
use crate::time::Time;
use crate::valid::ValidProject;

/// `.001` s, the reference's overlap tolerance.
pub const OVERLAP_EPS: Time = Time::MILLISECOND;

/// A small, fast, non-cryptographic hasher for pointers and numbers (FxHash's mixing step), which
/// are the program's own. Text goes through SipHash first: ids may be somebody else's, made to have
/// one hash and so to be looked through one by one. (With a key that is always the same: what an
/// edit says must not change from run to run.)
#[derive(Default, Clone, Copy)]
pub struct FastHasher(u64);
impl Hasher for FastHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        let mut text = std::hash::DefaultHasher::new();
        text.write(bytes);
        self.write_u64(text.finish());
    }
    fn write_u8(&mut self, n: u8) {
        self.write_u64(u64::from(n));
    }
    // (A clip's lane, which is asked about for every clip.)
    fn write_u16(&mut self, n: u16) {
        self.write_u64(u64::from(n));
    }
    fn write_u32(&mut self, n: u32) {
        self.write_u64(u64::from(n));
    }
    fn write_u64(&mut self, n: u64) {
        self.0 = (self.0.rotate_left(5) ^ n).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95);
    }
    fn write_usize(&mut self, n: usize) {
        self.write_u64(n as u64);
    }
}
/// A [`FastHasher`] builder.
pub type FastBuild = BuildHasherDefault<FastHasher>;
type Fast = FastBuild;

/// What an edit changed in the clip list.
pub struct Delta<'a> {
    /// Clips that are new or differ from the clip with their id before (`shareUnchanged`'s
    /// `changed`), in timeline order.
    pub changed: Vec<&'a Arc<Clip>>,
    /// The previous version of each changed clip that existed before, by id.
    pub prior: HashMap<&'a str, &'a Arc<Clip>, Fast>,
    /// Clips whose id is gone.
    pub removed: Vec<&'a Arc<Clip>>,
    /// The clip list is not the same clips in the same order.
    pub reordered: bool,
}

impl<'a> Delta<'a> {
    fn compute(before: &'a Project, after: &'a Project) -> Delta<'a> {
        let (fresh, gone) = after.clips.diff(&before.clips);
        let mut gone_by_id: HashMap<&str, &Arc<Clip>, Fast> = gone.iter().map(|c| (c.id.as_str(), *c)).collect();
        let mut prior = HashMap::default();
        let mut changed = Vec::with_capacity(fresh.len());
        for c in fresh {
            // A valid before-state has one clip per ID. Only one replacement can match it.
            if let Some(previous) = gone_by_id.remove(c.id.as_str()) {
                prior.insert(c.id.as_str(), previous);
                if **previous == **c {
                    continue;
                }
            }
            changed.push(c);
        }
        let removed = gone.into_iter().filter(|c| gone_by_id.contains_key(c.id.as_str())).collect::<Vec<_>>();
        let reordered = changed.is_empty()
            && removed.is_empty()
            && !after.clips.same_order(&before.clips)
            && !before.clips.iter().zip(after.clips.iter()).all(|(a, b)| a.id == b.id);
        Delta { changed, prior, removed, reordered }
    }
    fn is_empty(&self) -> bool {
        self.changed.is_empty() && self.removed.is_empty() && !self.reordered
    }
    /// Lanes holding a changed, prior or removed clip.
    fn lanes(&self) -> HashSet<Lane, Fast> {
        self.changed.iter().chain(self.prior.values()).chain(&self.removed).map(|c| c.lane()).collect()
    }
}

/// The project-level settings (every header field but the sequence's annotations: its marks,
/// markers and captions) are the same. A change to one of these can make clips that were valid
/// invalid (a new frame rate leaves them off its grid), so it takes the whole native validation.
fn settings_eq(a: &Project, b: &Project) -> bool {
    a.schema_version == b.schema_version
        && a.name == b.name
        && a.width == b.width
        && a.height == b.height
        && a.frame_rate == b.frame_rate
        && a.start_timecode == b.start_timecode
        && a.drop_frame == b.drop_frame
        && a.track_counts == b.track_counts
        && a.track_state == b.track_state
        && a.track_mix == b.track_mix
        && a.master_fx == b.master_fx
        && a.bins == b.bins
        && a.premiere_sequences == b.premiere_sequences
        && a.compatibility_warnings == b.compatibility_warnings
        && a.extra == b.extra
}

/// Every project field but the clip list and media pool is the same.
pub(crate) fn header_eq(a: &Project, b: &Project) -> bool {
    a.schema_version == b.schema_version
        && a.name == b.name
        && a.width == b.width
        && a.height == b.height
        && a.frame_rate == b.frame_rate
        && a.start_timecode == b.start_timecode
        && a.drop_frame == b.drop_frame
        && a.track_counts == b.track_counts
        && a.track_state == b.track_state
        && a.track_mix == b.track_mix
        && a.master_fx == b.master_fx
        && a.marks == b.marks
        && a.markers == b.markers
        && a.captions == b.captions
        && a.bins == b.bins
        && a.premiere_sequences == b.premiere_sequences
        && a.compatibility_warnings == b.compatibility_warnings
        && a.extra == b.extra
}

fn media_same(a: &Project, b: &Project) -> bool {
    a.media.len() == b.media.len() && a.media.iter().zip(&b.media).all(|(x, y)| Arc::ptr_eq(x, y) || x == y)
}

/// `validateProject` for what the edit changed (see the module documentation).
fn validate_delta(before: &Project, after: &Project, delta: &Delta) -> Result<()> {
    if !header_eq(before, after) {
        validate_header(after)?;
    }
    let many = delta.changed.len() > 32;
    let mut counts: HashMap<&str, u32, Fast> = HashMap::default();
    if many {
        for c in after.clips.iter() {
            *counts.entry(c.id.as_str()).or_default() += 1;
        }
    }
    // (Found, and written out for the checks that ask what is in it, once for all clips of an item.)
    let of: HashSet<&str, Fast> = delta.changed.iter().filter_map(|c| c.media_id.as_deref()).collect();
    let items: HashMap<&str, (&Arc<Media>, OnceCell<Value>), Fast> = after
        .media
        .iter()
        .filter(|m| of.contains(m.id.as_str()))
        .map(|m| (m.id.as_str(), (m, OnceCell::new())))
        .collect();
    let has_media = |id: &str| items.contains_key(id) || after.media_by_id(id).is_some();
    let media_value = |id: &str| match items.get(id) {
        Some((m, v)) => Some(Cow::Borrowed(v.get_or_init(|| crate::migrate::media_json(m, after)))),
        None => after.media_by_id(id).map(|m| Cow::Owned(crate::migrate::media_json(m, after))),
    };
    let mut luts = crate::luts::Valid::default();
    for clip in &delta.changed {
        let taken = if many { counts[clip.id.as_str()] > 1 } else { after.clips.count_id(&clip.id) > 1 };
        let mut shown = Cow::Borrowed(&**clip);
        if let Some(l) = clip.color.as_ref().and_then(|c| c.lut.as_ref()).and_then(|l| luts.stand_in(l))
            && let Some(color) = &mut std::sync::Arc::make_mut(shown.to_mut()).color
        {
            color.lut = Some(l);
        }
        let value = crate::migrate::clip_json(&shown, after);
        crate::validate::check_clip(&value, taken, &has_media, &media_value)?;
        crate::migrate::check_native_clip(after.frame_rate, clip)?;
    }
    Ok(())
}

/// The full check of an edit that changed only the sequence's header (marks, track states): the
/// header's validation, as [`commit`] runs it for a changed header.
pub(crate) fn validate_header(after: &Project) -> Result<()> {
    let header = Project { clips: crate::clips::Clips::new(), media: Vec::new(), ..after.clone() };
    crate::validate::project(&crate::migrate::export_reference(&header))
}

/// Check and finish an edit: `Ok(Some(next))` when it lands, `Ok(None)` when it changes nothing.
pub fn commit(before: &ValidProject, mut after: Project, ctx: super::ops::Ctx) -> Result<Option<ValidProject>> {
    super::ops::ensure_unblocked(&ctx)?;
    let linking = ctx.linking;
    after.clips.for_each_mut_unshared(&before.clips, |clip| {
        if let Some(speed) = curves::normalized_ramp_speed(clip) {
            clip.to_mut().speed = Some(speed);
        }
    });
    if !linking {
        super::drop_lone_links(&mut after);
    }
    let delta = Delta::compute(before, &after);
    // Settings or media changes can invalidate untouched clips and nested sequences.
    let incremental = media_same(before, &after) && settings_eq(before, &after);
    let validated =
        if incremental { validate_delta(before, &after, &delta) } else { crate::migrate::validate_native(&after) };
    #[cfg(debug_assertions)]
    if incremental {
        // Compare the incremental checks against every clip. Lane overlaps are checked below.
        let full = crate::validate::project(&crate::migrate::export_reference(&crate::luts::checked(&after)))
            .and_then(|()| after.clips.iter().try_for_each(|c| crate::migrate::check_native_clip(after.frame_rate, c)));
        assert_eq!(
            validated.as_ref().err().map(|e| &e.message),
            full.as_ref().err().map(|e| &e.message),
            "the incremental validation disagrees with the full native validation"
        );
    }
    validated?;
    locked_tracks_unchanged(before, &after, &delta)?;
    if linking {
        links_stay_aligned(before, &after, &delta)?;
    }
    no_new_overlaps(&after, &delta)?;
    transition_handles(before, &after, &delta)?;
    if !delta.changed.is_empty() {
        crate::camera::untangled(before, &after)?;
    }
    if delta.is_empty() && header_eq(before, &after) && media_same(before, &after) {
        return Ok(None);
    }
    // (After the checks: what follows a clip on another track may be locked, and only learns the name.)
    crate::follow::settle(before, &mut after);
    after.duration = Some(after.timeline_end());
    Ok(Some(ValidProject::checked_edit(after)))
}

/// `after`, made from `before` by laying somebody else's edits onto it, as a project that is known
/// to be valid. Those passed the gate where they were made: locks, links and handles are not asked
/// about again, only whether the two together are a project that can be.
pub(crate) fn settled(before: &ValidProject, mut after: Project) -> Result<ValidProject> {
    after.duration = Some(after.timeline_end());
    if media_same(before, &after) && settings_eq(before, &after) {
        let delta = Delta::compute(before, &after);
        validate_delta(before, &after, &delta)?;
        no_new_overlaps(&after, &delta)?;
    } else {
        crate::migrate::validate_native(&after)?;
        if far_down(&after) && !far_down(before) {
            return fail(Code::Refused, "There are too many subclips of one another.");
        }
    }
    Ok(ValidProject::checked_edit(after))
}

/// Whether somewhere a subclip is of a subclip, and so on, more often than anybody makes them (here they
/// are all of the file itself): for each of its clips all of them are looked for, again and again.
fn far_down(p: &Project) -> bool {
    const MOST: usize = 16;
    let of = |m: &Media| m.parent_media_id.as_deref().filter(|id| !id.is_empty()).map(str::to_owned);
    let parents: HashMap<&str, String, Fast> = p.media.iter().filter_map(|m| Some((m.id.as_str(), of(m)?))).collect();
    let up = |id: &&str| std::iter::successors(parents.get(id), |id| parents.get(id.as_str())).nth(MOST).is_some();
    parents.keys().any(up) || p.media.iter().filter_map(|m| m.nested_project.as_deref()).any(far_down)
}

fn locked_refusal<T>(clip: &Clip) -> Result<T> {
    fail(Code::TrackLocked, format!("Unlock {} track {} before editing.", clip.kind.as_str(), clip.track.index()))
}

/// `assertLockedTracksUnchanged` (its delta form).
fn locked_tracks_unchanged(before: &Project, after: &Project, delta: &Delta) -> Result<()> {
    for clip in &delta.changed {
        if let Some(p) = delta.prior.get(clip.id.as_str())
            && before.track_locked(&p.kind, p.track)
        {
            return locked_refusal(p);
        }
        if after.track_locked(&clip.kind, clip.track) {
            return locked_refusal(clip);
        }
    }
    for clip in &delta.removed {
        if before.track_locked(&clip.kind, clip.track) {
            return locked_refusal(clip);
        }
    }
    Ok(())
}

/// Where a clip's source frame 0 sits on the timeline (`syncAnchor`), in float seconds.
pub fn sync_anchor(clip: &Clip) -> f64 {
    let speed = clip.speed();
    if clip.is_reverse() {
        clip.end().as_secs_f64() + clip.source_in.as_secs_f64() / speed
    } else {
        clip.start.as_secs_f64() - clip.source_in.as_secs_f64() / speed
    }
}

/// The reference's link-alignment tolerance, seconds.
pub const LINK_TOLERANCE: f64 = 0.001;

/// `assertLinksStayAligned`, over the link groups the edit touched (all of them past 64, as the
/// reference does).
fn links_stay_aligned(before: &Project, after: &Project, delta: &Delta) -> Result<()> {
    let together = || fail(Code::LinkedTogether, "Linked audio and video must be edited together.");
    let aligned = || fail(Code::LinkedAligned, "Linked audio and video must stay aligned.");
    let mut touched: HashSet<&str, Fast> = HashSet::default();
    for c in delta.changed.iter().chain(delta.prior.values()).chain(&delta.removed) {
        if let Some(g) = &c.link_group {
            touched.insert(g);
        }
    }
    if touched.is_empty() {
        return Ok(());
    }
    let all = touched.len() > 64;
    let hashes: HashSet<u64, Fast> = touched.iter().map(|g| crate::clips::text_hash(g)).collect();
    let wanted = |g: &str| all || touched.contains(g);
    let group = |p: &'_ Project| {
        let mut order: Vec<String> = Vec::new();
        let mut groups: HashMap<String, Vec<Arc<Clip>>, Fast> = HashMap::default();
        for (_, c, summary) in p.clips.entries() {
            if summary.group_hash == 0 || !(all || hashes.contains(&summary.group_hash)) {
                continue;
            }
            if let Some(k) = c.link_group.as_deref().filter(|k| wanted(k)) {
                let list = groups.entry(k.to_owned()).or_default();
                if list.is_empty() {
                    order.push(k.to_owned());
                }
                list.push(c.clone());
            }
        }
        (order, groups)
    };
    let (order, groups) = group(before);
    let (_, after_groups) = group(after);
    let members_before: HashSet<&str, Fast> = groups.values().flatten().map(|c| c.id.as_str()).collect();
    let member_hashes: HashSet<u64, Fast> = members_before.iter().map(|id| crate::clips::text_hash(id)).collect();
    let current: HashMap<&str, &Arc<Clip>, Fast> = after
        .clips
        .entries()
        .filter(|(_, c, s)| member_hashes.contains(&s.id_hash) && members_before.contains(c.id.as_str()))
        .map(|(_, c, _)| (c.id.as_str(), c))
        .collect();
    let empty = Vec::new();
    for key in &order {
        let members = &groups[key];
        let after_members = after_groups.get(key).unwrap_or(&empty);
        if after_members.len() == members.len()
            && after_members.iter().zip(members).all(|(a, b)| Arc::ptr_eq(a, b) || a == b)
        {
            continue;
        }
        if !after_members.is_empty() && super::pieces_group(members.iter().map(|m| m.as_ref())) {
            if members
                .iter()
                .any(|m| current.get(m.id.as_str()).is_some_and(|c| c.link_group.as_deref() != Some(key.as_str())))
            {
                return together();
            }
            let priors: HashMap<&str, &Arc<Clip>, Fast> = members.iter().map(|m| (m.id.as_str(), m)).collect();
            let shifts: Vec<f64> = after_members
                .iter()
                .filter_map(|c| priors.get(c.id.as_str()).map(|p| sync_anchor(c) - sync_anchor(p)))
                .collect();
            if shifts.iter().any(|s| (s - shifts[0]).abs() > LINK_TOLERANCE) {
                return aligned();
            }
            continue;
        }
        if !after_members.is_empty() && after_members.len() != members.len() {
            return together();
        }
        if after_members.is_empty() {
            continue;
        }
        let mut changes = Vec::with_capacity(members.len());
        for m in members {
            let Some(next) = current.get(m.id.as_str()) else { return together() };
            changes.push([
                (next.start - m.start).as_secs_f64(),
                (next.duration - m.duration).as_secs_f64(),
                (next.source_in - m.source_in).as_secs_f64(),
            ]);
        }
        for values in &changes[1..] {
            if values.iter().zip(&changes[0]).any(|(v, first)| (v - first).abs() > LINK_TOLERANCE) {
                return aligned();
            }
        }
    }
    Ok(())
}

/// Two clips on one lane overlap by more than [`OVERLAP_EPS`].
pub fn same_lane_overlap(a: &Clip, b: &Clip) -> bool {
    (a.kind == ClipKind::Audio) == (b.kind == ClipKind::Audio)
        && a.track == b.track
        && a.start < b.end() - OVERLAP_EPS
        && b.start < a.end() - OVERLAP_EPS
}

fn unchanged(clip: &Clip, prior: Option<&Arc<Clip>>) -> bool {
    prior.is_some_and(|p| {
        p.start == clip.start && p.duration == clip.duration && p.track == clip.track && p.kind == clip.kind
    })
}

/// `assertNoNewOverlaps` (its delta form, both branches, so the clip the message names is the
/// reference's). A clip the edit did not change is its own prior.
fn no_new_overlaps(after: &Project, delta: &Delta) -> Result<()> {
    if delta.changed.is_empty() {
        return Ok(());
    }
    let lane_key = |c: &Clip| (c.kind == ClipKind::Audio, c.track);
    let touched: HashSet<(bool, TrackRef), Fast> = delta.changed.iter().map(|c| lane_key(c)).collect();
    let touched_lanes: HashSet<Lane, Fast> = delta.changed.iter().map(|c| c.lane()).collect();
    let changed_ids: HashSet<&str, Fast> = delta.changed.iter().map(|c| c.id.as_str()).collect();
    let prior_of = |c: &Arc<Clip>| -> Option<Arc<Clip>> {
        if changed_ids.contains(c.id.as_str()) {
            delta.prior.get(c.id.as_str()).map(|p| (*p).clone())
        } else {
            Some(c.clone())
        }
    };
    let check = |later: &Arc<Clip>, earlier: &Arc<Clip>| -> Result<()> {
        let prior = prior_of(later);
        let old_other = prior_of(earlier);
        if unchanged(later, prior.as_ref()) && unchanged(earlier, old_other.as_ref()) {
            return Ok(());
        }
        let was_overlapping = match (&prior, &old_other) {
            (Some(p), Some(o)) => same_lane_overlap(p, o),
            _ => false,
        };
        if !was_overlapping {
            let moved = if unchanged(later, prior.as_ref()) { earlier } else { later };
            return fail(
                Code::Overlap,
                format!(
                    "Move blocked: {} track {} already has a clip there.",
                    moved.kind.as_str(),
                    moved.track.index()
                ),
            );
        }
        Ok(())
    };
    if delta.changed.len() <= 16 {
        let position = |c: &Arc<Clip>| after.clips.iter().position(|o| Arc::ptr_eq(o, c));
        for (_, other, summary) in after.clips.entries() {
            if !touched_lanes.contains(&summary.lane) {
                continue;
            }
            for clip in &delta.changed {
                if clip.lane() != summary.lane || clip.start >= summary.end || summary.start >= clip.end() {
                    continue;
                }
                if Arc::ptr_eq(clip, other) || !same_lane_overlap(clip, other) {
                    continue;
                }
                let clip_first =
                    clip.start < other.start || (clip.start == other.start && position(clip) < position(other));
                if clip_first {
                    check(other, clip)?;
                } else {
                    check(clip, other)?;
                }
            }
        }
        return Ok(());
    }
    type LaneClips<'a> = Vec<((bool, TrackRef), Vec<&'a Arc<Clip>>)>;
    let mut lanes: LaneClips = Vec::new();
    for (_, clip, summary) in after.clips.entries() {
        if !touched_lanes.contains(&summary.lane) {
            continue;
        }
        let key = lane_key(clip);
        if !touched.contains(&key) {
            continue;
        }
        match lanes.iter_mut().find(|(k, _)| *k == key) {
            Some((_, list)) => list.push(clip),
            None => lanes.push((key, vec![clip])),
        }
    }
    for (_, mut clips) in lanes {
        clips.sort_by_key(|c| c.start);
        let mut running: Vec<&Arc<Clip>> = Vec::new();
        for clip in clips {
            running.retain(|o| o.end() - OVERLAP_EPS > clip.start);
            for other in &running {
                if same_lane_overlap(clip, other) {
                    check(clip, other)?;
                }
            }
            running.push(clip);
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Copy)]
struct Shortage {
    incoming: f64,
    outgoing: f64,
    before: f64,
    after: f64,
}

const DIP_GENERATOR: i64 = 1_414_680_150;

/// Available handle length in timeline seconds, using the rate over the requested ramp segment.
fn ramp_handle_spare(c: &Clip, from: Time, to: Time, available: Time) -> f64 {
    let span = curves::source_delta(c, from, to);
    let length = (to - from).as_secs_f64();
    if span == Time::ZERO {
        // Holding a frame needs no extra footage. Preserve any shortage at the held frame itself.
        return length + available.min(Time::ZERO).as_secs_f64() / c.speed();
    }
    let rate = span.as_secs_f64() / length;
    available.as_secs_f64() / rate
}

/// `transitionShortages`, for the transitions on the given lanes (a shortage depends only on a
/// clip and the clip before it on its own lane).
fn shortages(p: &Project, lanes: &HashSet<Lane, Fast>) -> HashMap<ClipId, Shortage> {
    let mut out = HashMap::new();
    let on_lanes: Vec<&Arc<Clip>> =
        p.clips.entries().filter(|(_, _, s)| lanes.contains(&s.lane)).map(|(_, c, _)| c).collect();
    let transitions: Vec<&Arc<Clip>> =
        on_lanes.iter().copied().filter(|c| c.transition.as_ref().is_some_and(super::is_blend)).collect();
    if transitions.is_empty() {
        return out;
    }
    let media_of = |c: &Clip| c.media_id.as_deref().and_then(|id| p.media_by_id(id)).map(|m| m.as_ref());
    let boundary = |c: &Clip, at: Time| (c.kind.as_str().to_owned(), c.track, p.frame_rate.frame_round(at));
    let mut ends: HashMap<(String, TrackRef, i64), &Arc<Clip>> = HashMap::new();
    for c in on_lanes.iter().copied() {
        if c.kind != ClipKind::Title && media_of(c).is_none_or(|m| m.native_generator != Some(DIP_GENERATOR)) {
            ends.insert(boundary(c, c.end()), c);
        }
    }
    for clip in transitions {
        let lead = transition_before(p, clip);
        let trail = requested_transition_length(p, clip) - lead;
        let before = lead.as_secs_f64();
        let after = trail.as_secs_f64();
        let prior = ends.get(&boundary(clip, clip.start)).copied();
        let prior_media = prior.and_then(|c| media_of(c));
        let current = media_of(clip);
        let speed = clip.speed();
        let (start, dur, cin) = (clip.start.as_secs_f64(), clip.duration.as_secs_f64(), clip.source_in.as_secs_f64());
        let in_spare = if clip.is_reverse() {
            current.map_or(f64::NAN, |m| (m.duration.as_secs_f64() - cin) / speed - dur)
        } else if clip.ramp().is_some() {
            ramp_handle_spare(clip, -lead, Time::ZERO, clip.source_in)
        } else {
            cin / speed
        };
        let out_spare = match prior {
            Some(pc) => {
                let ps = pc.speed();
                if pc.is_reverse() {
                    pc.source_in.as_secs_f64() / ps
                } else if pc.ramp().is_some() {
                    prior_media.map_or(f64::NAN, |m| {
                        let used = pc.source_in + curves::source_delta(pc, Time::ZERO, pc.duration);
                        ramp_handle_spare(pc, pc.duration, pc.duration + trail, m.duration - used)
                    })
                } else {
                    prior_media.map_or(f64::NAN, |m| {
                        (m.duration.as_secs_f64() - pc.source_in.as_secs_f64()) / ps - pc.duration.as_secs_f64()
                    })
                }
            }
            None => f64::NAN,
        };
        let flag = |m: Option<&crate::schema::Media>, f: fn(&crate::schema::Media) -> Option<bool>| {
            m.is_some_and(|m| f(m) == Some(true))
        };
        let needs_out = clip.transition != Some(Transition::Fade)
            && prior.is_some_and(|pc| !Arc::ptr_eq(pc, clip))
            && !flag(prior_media, |m| m.offline)
            && !flag(prior_media, |m| m.still);
        let incoming =
            if before > 0.0 && !flag(current, |m| m.offline) && !flag(current, |m| m.still) && in_spare.is_finite() {
                (before - in_spare.min(start)).max(0.0)
            } else {
                0.0
            };
        let outgoing = if needs_out && out_spare.is_finite() { (after - out_spare).max(0.0) } else { 0.0 };
        if incoming > 1e-6 || outgoing > 1e-6 {
            out.insert(clip.id.clone(), Shortage { incoming, outgoing, before, after });
        }
    }
    out
}

/// Shortens the transitions that need more unused source in `after` than they did in `before`
/// by the frames they lack (moving a cut by part of a frame can take that much off a handle).
pub(super) fn shorten_transitions(before: &Project, after: &mut Project) {
    let lanes: HashSet<Lane, Fast> = after.clips.iter().map(|c| c.lane()).collect();
    let original = shortages(before, &lanes);
    let rate = after.frame_rate;
    for (id, now) in shortages(after, &lanes) {
        let had = original.get(&id);
        let lack = |now: f64, had: f64| {
            let more = Time::from_secs_f64(now - had).unwrap_or(Time::ZERO).max(Time::ZERO);
            rate.frames(rate.frame_ceil(more))
        };
        let incoming = lack(now.incoming, had.map_or(0.0, |s| s.incoming));
        let outgoing = lack(now.outgoing, had.map_or(0.0, |s| s.outgoing));
        let Some(i) = after.clips.position(&id) else { continue };
        let clip = &after.clips[i];
        let lead = transition_before(after, clip);
        let trail = requested_transition_length(after, clip) - lead;
        let lead = (lead - incoming).max(Time::ZERO);
        let length = lead + (trail - outgoing).max(Time::ZERO);
        let mut clip = after.clips.make_mut(i);
        clip.transition_before = Some(lead);
        clip.transition_duration = Some(length.max(rate.frame()));
    }
}

/// `assertTransitionHandles`: no transition may come to need more unused source than it had.
fn transition_handles(before: &Project, after: &Project, delta: &Delta) -> Result<()> {
    let lanes = delta.lanes();
    if lanes.is_empty() {
        return Ok(());
    }
    let now = shortages(after, &lanes);
    if now.is_empty() {
        return Ok(());
    }
    let original = shortages(before, &lanes);
    // The reference walks a Map in insertion (clip) order.
    for clip in after.clips.iter() {
        let Some(limits) = now.get(&clip.id) else { continue };
        let prior = original.get(&clip.id);
        if limits.incoming > prior.map_or(0.0, |p| p.incoming) + 1e-6 {
            let seconds = crate::js::to_fixed(limits.before, 2);
            let mut e = ModelError::new(
                Code::TransitionHandles,
                format!("This transition needs {seconds} s of unused incoming footage."),
            );
            // The reference says the same where the sequence's start is in the way.
            if (limits.incoming - (limits.before - clip.start.as_secs_f64())).abs() < 1e-9 {
                e.clearer = Some(format!(
                    "This transition starts {seconds} s before its clip, which would be before the start of the sequence. Place the clip later or remove the transition."
                ).into());
            }
            return Err(e);
        }
        if limits.outgoing > prior.map_or(0.0, |p| p.outgoing) + 1e-6 {
            return fail(
                Code::TransitionHandles,
                format!("This transition needs {} s of unused outgoing footage.", crate::js::to_fixed(limits.after, 2)),
            );
        }
    }
    Ok(())
}
