//! Edit operations, the checks every edit passes, and undo.
//!
//! Every operation in [`ops`] is a pure function: it takes a project (and the playhead,
//! selection and linked-selection state the reference's operation reads) and returns
//! `Ok(Some(next))`, `Ok(None)` when the operation changes nothing (the reference returns
//! silently), or `Err` with a typed refusal. Projects share unchanged clips and media
//! (`Arc`), so a new state costs one vector of pointers plus the clips the edit touched.
//!
//! [`commit`] is `Editor.editProject`'s gate: ramps normalized, lone links dropped, then
//! `validateProject`, the lock check, the link check, the overlap check and the transition
//! handle check, in that order. [`session::Editor`] keeps the history for undo and redo.

pub mod attributes;
pub mod behind;
pub mod caption_style;
pub mod captions;
pub mod checks;
pub mod clipboard;
pub mod curves;
mod fades;
pub mod levels;
pub mod multicam;
pub mod nest;
pub mod ops;
pub mod project_ops;
pub mod ramp;
pub mod replace;
pub mod sequence;
pub mod session;
pub mod subclips;
pub mod titles;
pub mod uses;

use std::sync::Arc;

use crate::schema::{Clip, ClipKind, Lane, Media, Project, TrackRef, Transition};
use crate::time::Time;

pub use checks::commit;
use curves::PRIMARY_COLOR_KEYS;

/// `t × factor` for the edit code. Factors here are clip speeds and ramp rates, finite and
/// non-zero by construction ([`Clip::speed`] filters anything else), so the only failure is an
/// overflow when scaling an unbounded limit (`Time::MAX`); that saturates, keeping the limit
/// unbounded. Anything else is a bug, caught in debug builds.
pub fn scale(t: Time, factor: f64) -> Time {
    debug_assert!(factor.is_finite(), "edit factors are finite");
    t.mul_f64(factor).unwrap_or(if (t.ticks() as f64 * factor) < 0.0 { Time::MIN } else { Time::MAX })
}

/// `t / factor` for the edit code, under the same rules as [`scale`].
pub fn unscale(t: Time, factor: f64) -> Time {
    debug_assert!(factor.is_finite() && factor != 0.0, "edit factors are finite and non-zero");
    t.div_f64(factor).unwrap_or(if (t.ticks() as f64 / factor) < 0.0 { Time::MIN } else { Time::MAX })
}

/// Where new ids come from. The reference uses `crypto.randomUUID()`; tests and traces use a
/// counter so runs are reproducible.
#[derive(Debug, Clone)]
pub struct Ids {
    prefix: String,
    // (extra hyphens after the prefix, numeric suffix). Another hyphen opens a new
    // namespace when a persisted ID already has the largest possible suffix.
    high_water: (usize, u64),
}

impl Ids {
    /// Ids `<prefix>1`, `<prefix>2`, ...
    pub fn counter(prefix: &str) -> Ids {
        Ids { prefix: prefix.to_owned(), high_water: (0, 0) }
    }

    fn reserve(&mut self, id: &str) {
        // (Hyphens come one by one, each after more ids than anybody makes: a great many are somebody's
        // who would have every id to come be that long. So is a number near the end with the last of them,
        // after which there would be no new ids.)
        const HYPHENS: usize = 64;
        if let Some(tail) = id.strip_prefix(&self.prefix) {
            let digits = tail.trim_start_matches('-');
            let hyphens = tail.len() - digits.len();
            if let Ok(number) = digits.parse::<u64>()
                && (hyphens < HYPHENS || hyphens == HYPHENS && number <= u64::MAX / 2)
            {
                self.high_water = self.high_water.max((hyphens, number));
            }
        }
    }

    /// Keeps clear of the ids a project has.
    pub fn reserve_project(&mut self, project: &Project) {
        for media in &project.media {
            self.reserve(&media.id);
            if let Some(nested) = &media.nested_project {
                self.reserve_project(nested);
            }
        }
        for clip in &project.clips {
            self.reserve(&clip.id);
            if let Some(group) = &clip.link_group {
                self.reserve(group);
            }
            for id in clip.markers.iter().flatten().filter_map(|marker| marker.id.as_ref()) {
                self.reserve(id);
            }
        }
        for id in project.markers.iter().flatten().filter_map(|marker| marker.id.as_ref()) {
            self.reserve(id);
        }
        for id in project.captions.iter().flatten().filter_map(|caption| caption.id.as_ref()) {
            self.reserve(id);
        }
    }

    /// A fresh id.
    pub fn fresh<T: From<String>>(&mut self) -> T {
        let (depth, number) = self.high_water;
        self.high_water = match number.checked_add(1) {
            Some(next) => (depth, next),
            None => (depth + 1, 1),
        };
        let (depth, number) = self.high_water;
        T::from(format!("{}{}{number}", self.prefix, "-".repeat(depth)))
    }
}

impl Default for Ids {
    fn default() -> Ids {
        Ids::counter("id-")
    }
}

/// Which edge of a clip an edit moves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edge {
    /// The first frame.
    Start,
    /// The end.
    End,
}

/// A clip's resolved source (`resolveClipMedia`): the media item that supplies frames after
/// following subclips and multicam angles, and the range it can supply.
#[derive(Debug, Clone)]
pub struct Resolved<'a> {
    /// The playable item (a subclip's root, a multicam angle's media).
    pub item: Option<&'a Media>,
    /// The clip's own media item.
    pub media: Option<&'a Media>,
    /// Source time added to the clip's `in` to reach the item's time.
    pub in_shift: Time,
    /// The first usable time (a multicam angle's offset).
    pub min_time: Time,
    /// The end of usable time (`None`: unlimited).
    pub max_time: Option<Time>,
}

fn duration_or_infinite(m: &Media) -> Option<Time> {
    (m.duration != Time::ZERO).then_some(m.duration)
}

/// Follow a subclip chain to its root, adding up the subclip in points.
pub fn resolve_subclip<'a>(project: &'a Project, item: Option<&'a Media>) -> (Option<&'a Media>, Time) {
    let mut current = item;
    let mut shift = Time::ZERO;
    let mut seen: Vec<&str> = Vec::new();
    while let Some(cur) = current {
        let Some(parent_id) = cur.parent_media_id.as_deref().filter(|p| !p.is_empty()) else { break };
        if seen.contains(&cur.id.as_str()) {
            break;
        }
        seen.push(&cur.id);
        shift += cur.subclip_in.unwrap_or(Time::ZERO);
        match project.media_by_id(parent_id) {
            Some(parent) => current = Some(parent),
            None => break,
        }
    }
    (current, shift)
}

/// `resolveClipMedia`.
pub fn resolve<'a>(project: &'a Project, clip: &Clip) -> Resolved<'a> {
    let Some(media) = project.media_of(clip).map(|m| m.as_ref()) else {
        return Resolved { item: None, media: None, in_shift: Time::ZERO, min_time: Time::ZERO, max_time: None };
    };
    if let Some(mc) = media.multicam.as_ref().filter(|m| !m.angles.is_empty()) {
        let mut idx = clip.multicam_angle.map_or(0, i64::from);
        if clip.kind == ClipKind::Audio {
            use crate::schema::AudioMode;
            if let Some(a) = clip.multicam_audio_angle {
                idx = a as i64;
            } else {
                match &mc.audio_mode {
                    None | Some(AudioMode::Camera1) => idx = 0,
                    Some(AudioMode::Fixed) => idx = mc.audio_angle.map_or(0, i64::from),
                    _ => {}
                }
            }
        }
        let idx = idx.clamp(0, mc.angles.len() as i64 - 1) as usize;
        let angle = &mc.angles[idx];
        let angle_media = project.media_by_id(&angle.media_id).map(|m| m.as_ref());
        let (item, shift) = resolve_subclip(project, angle_media);
        let offset = angle.offset.unwrap_or(Time::ZERO);
        let ang_in = angle.source_in.unwrap_or(Time::ZERO);
        let ang_dur =
            angle.duration.filter(|d| *d != Time::ZERO).or_else(|| angle_media.and_then(duration_or_infinite));
        return Resolved {
            item,
            media: Some(media),
            in_shift: ang_in + shift,
            min_time: offset,
            max_time: ang_dur.map(|d| offset + d),
        };
    }
    if media.parent_media_id.is_some() {
        let (item, shift) = resolve_subclip(project, Some(media));
        let max = if media.subclip_limits == Some(false) {
            Some(media.duration.max(item.map_or(Time::ZERO, |i| i.duration) - shift))
        } else {
            duration_or_infinite(media)
        };
        return Resolved { item, media: Some(media), in_shift: shift, min_time: Time::ZERO, max_time: max };
    }
    Resolved {
        item: Some(media),
        media: Some(media),
        in_shift: Time::ZERO,
        min_time: Time::ZERO,
        max_time: duration_or_infinite(media),
    }
}

/// `mediaDurationOf`: the length of source a clip can use (`None`: unlimited).
pub fn media_duration_of(project: &Project, clip: &Clip) -> Option<Time> {
    let r = resolve(project, clip);
    match r.media {
        Some(m) if m.parent_media_id.is_some() && m.subclip_limits == Some(false) => r.max_time,
        Some(m) => duration_or_infinite(m),
        None => None,
    }
}

/// Whether a clip's source is a still (any length can be cut from it).
pub fn is_still(project: &Project, clip: &Clip) -> bool {
    resolve(project, clip).item.is_some_and(|i| i.still == Some(true))
}

/// Whether a clip can begin and end wherever it likes: a still, or a title, which has no source.
/// (The reference holds a title's start to the time before it that it was cut from.)
pub(crate) fn is_endless(project: &Project, clip: &Clip) -> bool {
    is_still(project, clip) || clip.kind == ClipKind::Title && !ops::reference_rounding_on()
}

/// Other clips in a clip's link group (`groupMembers`).
pub fn group_members<'a>(project: &'a Project, clip: &Clip) -> Vec<&'a Arc<Clip>> {
    match &clip.link_group {
        Some(g) => {
            let id = clip.id.as_str();
            let h = crate::clips::text_hash(g);
            project
                .clips
                .entries()
                .filter(|(_, o, s)| s.group_hash == h && o.link_group.as_deref() == Some(g.as_str()) && o.id != id)
                .map(|(_, o, _)| o)
                .collect()
        }
        None => Vec::new(),
    }
}

/// Linked partners when linked selection is active (`linkedClips`).
pub fn linked_clips<'a>(project: &'a Project, clip: &Clip, linking: bool) -> Vec<&'a Arc<Clip>> {
    if linking { group_members(project, clip) } else { Vec::new() }
}

/// A link group with two members on one lane: the pieces of one shot (`piecesGroup`).
pub fn pieces_group<'a>(members: impl IntoIterator<Item = &'a Clip>) -> bool {
    let mut lanes: Vec<Lane> = Vec::new();
    for m in members {
        let lane = m.lane();
        if lanes.contains(&lane) {
            return true;
        }
        lanes.push(lane);
    }
    false
}

/// Partners that move with an edit at one edge (`partnersAtEdge`).
pub fn partners_at_edge<'a>(project: &'a Project, clip: &Clip, edge: Edge, linking: bool) -> Vec<&'a Arc<Clip>> {
    let members = linked_clips(project, clip, linking);
    if members.is_empty() || !pieces_group(std::iter::once(clip).chain(members.iter().map(|m| m.as_ref()))) {
        return members;
    }
    let edge_of = |c: &Clip| if edge == Edge::Start { c.start } else { c.end() };
    let near = project.frame_rate.frame().ticks() as f64 * 0.5;
    members.into_iter().filter(|m| ((edge_of(m) - edge_of(clip)).ticks() as f64).abs() < near).collect()
}

/// Partners that lie within a clip (`partnersWithin`).
pub fn partners_within<'a>(project: &'a Project, clip: &Clip, linking: bool) -> Vec<&'a Arc<Clip>> {
    let members = linked_clips(project, clip, linking);
    if members.is_empty() || !pieces_group(std::iter::once(clip).chain(members.iter().map(|m| m.as_ref()))) {
        return members;
    }
    let eps = Time::from_secs_f64(1e-6).expect("finite");
    members.into_iter().filter(|m| m.start >= clip.start - eps && m.end() <= clip.end() + eps).collect()
}

/// A link group reduced to one clip is no longer a link (`dropLoneLinks`).
pub fn drop_lone_links(project: &mut Project) {
    // Counted by the link groups' hashes in the clip summaries (sorted, no clip is read): a group
    // whose hash no other clip shares has one member. (Two different groups with one 64-bit hash,
    // about one chance in 2³⁵ at 20,000 groups, would both keep their links.)
    let mut hashes: Vec<u64> = project.clips.summaries().map(|s| s.group_hash).filter(|h| *h != 0).collect();
    hashes.sort_unstable();
    let mut lone: Vec<u64> = Vec::new();
    let mut i = 0;
    while i < hashes.len() {
        let mut j = i + 1;
        while j < hashes.len() && hashes[j] == hashes[i] {
            j += 1;
        }
        if j - i == 1 {
            lone.push(hashes[i]);
        }
        i = j;
    }
    if lone.is_empty() {
        return;
    }
    let at: Vec<usize> = project
        .clips
        .entries()
        .filter(|(_, _, s)| s.group_hash != 0 && lone.binary_search(&s.group_hash).is_ok())
        .map(|(i, _, _)| i)
        .collect();
    for i in at {
        project.clips.make_mut(i).link_group = None;
    }
}

/// The requested transition length (`requestedTransitionLength`): `transitionDuration` or
/// 0.5 s, at least one frame and at most two hours.
pub fn requested_transition_length(project: &Project, clip: &Clip) -> Time {
    let d = clip.transition_duration.filter(|d| *d != Time::ZERO).unwrap_or(Time::from_ratio(1, 2).expect("half"));
    d.clamp_to(project.frame_rate.frame(), Time::from_secs(7200))
}

/// How much of a clip's transition lies before its start (`transitionBefore`).
pub fn transition_before(project: &Project, clip: &Clip) -> Time {
    clip.transition_before.unwrap_or(Time::ZERO).clamp_to(Time::ZERO, requested_transition_length(project, clip))
}

/// The transition length that fits the clip (`transitionLength`).
pub fn transition_length(project: &Project, clip: &Clip) -> Time {
    requested_transition_length(project, clip).min(clip.duration + transition_before(project, clip))
}

/// Whether a transition is a dissolve, wipe or fade (`['dissolve','wipe','fade']`).
pub fn is_blend(t: &Transition) -> bool {
    matches!(t, Transition::Dissolve | Transition::Wipe | Transition::Fade)
}

fn frame_key(project: &Project, clip: &Clip, at: Time) -> (bool, &'static str, TrackRef, i64) {
    let kind = match clip.kind {
        ClipKind::Video => "video",
        ClipKind::Audio => "audio",
        ClipKind::Title => "title",
        ClipKind::Other(_) => "other",
    };
    (false, kind, clip.track, project.frame_rate.frame_round(at))
}

/// The dissolve or wipe that starts where a clip ends (`followingTransition`). The reference
/// reads an index of the current project keyed by clip id, so `base` is the project before the
/// edit and a clip the edit made (a new id) has none.
pub fn following_transition<'a>(base: &'a Project, id: &str) -> Option<&'a Arc<Clip>> {
    let clip = base.clip(id)?;
    // The reference's index keeps, per type, track and start frame, the last clip with a dissolve
    // or wipe (or a picture fade); a clip's follower is the one keyed by its own end frame. (The
    // index is empty when no clip has a sound-making transition; a follower would itself be one,
    // so looking on the clip's own lane only gives the same answer.)
    let key = frame_key(base, clip, clip.end());
    let lane = clip.lane();
    let next = base
        .clips
        .entries()
        .filter(|(_, _, s)| s.lane == lane)
        .map(|(_, c, _)| c)
        .filter(|c| {
            let t = c.transition_kind();
            (matches!(t, Transition::Dissolve | Transition::Wipe)
                || (c.kind == ClipKind::Video && t == Transition::Fade))
                && frame_key(base, c, c.start) == key
        })
        .last()?;
    (next.id != clip.id && next.transition_kind() != Transition::Fade).then_some(next)
}

/// The topmost enabled clip of a kind at a time, on a visible track (`at`).
pub fn clip_at<'a>(project: &'a Project, kind: &ClipKind, t: Time) -> Option<&'a Arc<Clip>> {
    let mut found: Vec<&Arc<Clip>> = project
        .clips
        .iter()
        .filter(|c| {
            let inside = if ops::reference_rounding_on() {
                // The reference compares its floats; at a clip's exact edge their noise decides.
                let rf = |x: Time| crate::migrate::reference_float(x, project.frame_rate);
                let (s, d, at) = (rf(c.start), rf(c.duration), rf(t));
                s <= at && at < s + d
            } else {
                c.start <= t && t < c.end()
            };
            &c.kind == kind
                && c.is_enabled()
                && inside
                && (*kind == ClipKind::Audio || !project.track_hidden(kind, c.track))
        })
        .collect();
    found.sort_by_key(|c| std::cmp::Reverse(c.track));
    found.first().copied()
}

/// `sameValue` for two projects: deep equality.
pub fn same_project(a: &Project, b: &Project) -> bool {
    a == b
}
