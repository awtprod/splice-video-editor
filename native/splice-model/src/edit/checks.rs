//! The gate every edit passes (`Editor.editProject`): `normalizeRamps`, `dropLoneLinks` when
//! linking is off, `validateProject`, `assertLockedTracksUnchanged`, `assertLinksStayAligned`
//! when linking is on, `assertNoNewOverlaps` and `assertTransitionHandles`, in that order, with
//! the reference's messages.

use std::collections::HashMap;
use std::sync::Arc;

use super::{curves, drop_lone_links, requested_transition_length, transition_before};
use crate::error::{Code, Result, fail};
use crate::schema::{Clip, ClipKind, Project, Transition};
use crate::time::Time;

/// Check and finish an edit: `Ok(Some(next))` when it lands, `Ok(None)` when it changes nothing.
pub fn commit(before: &Project, mut after: Project, ctx: super::ops::Ctx) -> Result<Option<Project>> {
    super::ops::ensure_unblocked(&ctx)?;
    let linking = ctx.linking;
    curves::normalize_ramps(&mut after);
    if !linking {
        drop_lone_links(&mut after);
    }
    crate::validate::project(&crate::migrate::export_reference(&after))?;
    let changed = changed_clips(before, &after);
    locked_tracks_unchanged(before, &after, &changed)?;
    if linking {
        links_stay_aligned(before, &after)?;
    }
    no_new_overlaps(before, &after, &changed)?;
    transition_handles(before, &after)?;
    after.duration = before.duration;
    if before == &after {
        return Ok(None);
    }
    after.duration = Some(after.timeline_end());
    Ok(Some(after))
}

/// Clips that are new or differ from the clip with their id before (`shareUnchanged`'s `changed`).
fn changed_clips<'a>(before: &Project, after: &'a Project) -> Vec<&'a Arc<Clip>> {
    let prior: HashMap<&str, &Arc<Clip>> = before.clips.iter().map(|c| (c.id.as_str(), c)).collect();
    after.clips.iter().filter(|c| prior.get(c.id.as_str()).is_none_or(|p| ***p != ***c)).collect()
}

fn locked_refusal<T>(clip: &Clip) -> Result<T> {
    fail(Code::TrackLocked, format!("Unlock {} track {} before editing.", clip.kind.as_str(), clip.track.abs()))
}

/// `assertLockedTracksUnchanged` (its delta form).
fn locked_tracks_unchanged(before: &Project, after: &Project, changed: &[&Arc<Clip>]) -> Result<()> {
    let prior: HashMap<&str, &Arc<Clip>> = before.clips.iter().map(|c| (c.id.as_str(), c)).collect();
    for clip in changed {
        if let Some(p) = prior.get(clip.id.as_str())
            && before.track_locked(&p.kind, p.track)
        {
            return locked_refusal(p);
        }
        if after.track_locked(&clip.kind, clip.track) {
            return locked_refusal(clip);
        }
    }
    let present: std::collections::HashSet<&str> = after.clips.iter().map(|c| c.id.as_str()).collect();
    for clip in &before.clips {
        if !present.contains(clip.id.as_str()) && before.track_locked(&clip.kind, clip.track) {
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

/// `assertLinksStayAligned`.
fn links_stay_aligned(before: &Project, after: &Project) -> Result<()> {
    let together = || fail(Code::LinkedTogether, "Linked audio and video must be edited together.");
    let aligned = || fail(Code::LinkedAligned, "Linked audio and video must stay aligned.");
    let group = |p: &Project| {
        let mut g: Vec<(String, Vec<Arc<Clip>>)> = Vec::new();
        let mut index: HashMap<String, usize> = HashMap::new();
        for c in &p.clips {
            if let Some(k) = &c.link_group {
                let i = *index.entry(k.clone()).or_insert_with(|| {
                    g.push((k.clone(), Vec::new()));
                    g.len() - 1
                });
                g[i].1.push(c.clone());
            }
        }
        g
    };
    let groups = group(before);
    let after_groups: HashMap<String, Vec<Arc<Clip>>> = group(after).into_iter().collect();
    let current: HashMap<&str, &Arc<Clip>> = after.clips.iter().map(|c| (c.id.as_str(), c)).collect();
    for (key, members) in &groups {
        let empty = Vec::new();
        let after_members = after_groups.get(key).unwrap_or(&empty);
        if after_members.len() == members.len() && after_members.iter().zip(members).all(|(a, b)| a == b) {
            continue;
        }
        if !after_members.is_empty() && super::pieces_group(members.iter().map(|m| m.as_ref())) {
            if members.iter().any(|m| current.get(m.id.as_str()).is_some_and(|c| c.link_group.as_ref() != Some(key))) {
                return together();
            }
            let priors: HashMap<&str, &Arc<Clip>> = members.iter().map(|m| (m.id.as_str(), m)).collect();
            let shifts: Vec<f64> = after_members
                .iter()
                .filter_map(|c| priors.get(c.id.as_str()).map(|p| sync_anchor(c) - sync_anchor(p)))
                .collect();
            if shifts.iter().any(|s| (s - shifts[0]).abs() > 0.001) {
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
            if values.iter().zip(&changes[0]).any(|(v, first)| (v - first).abs() > 0.001) {
                return aligned();
            }
        }
    }
    Ok(())
}

/// `.001` s, the reference's overlap tolerance.
pub const OVERLAP_EPS: Time = Time::MILLISECOND;

fn same_lane_overlap(a: &Clip, b: &Clip) -> bool {
    (a.kind == ClipKind::Audio) == (b.kind == ClipKind::Audio)
        && a.track == b.track
        && a.start < b.end() - OVERLAP_EPS
        && b.start < a.end() - OVERLAP_EPS
}

fn unchanged(clip: &Clip, prior: Option<&&Arc<Clip>>) -> bool {
    prior.is_some_and(|p| {
        p.start == clip.start && p.duration == clip.duration && p.track == clip.track && p.kind == clip.kind
    })
}

/// `assertNoNewOverlaps` (its delta form, both branches, so the clip the message names is the
/// reference's).
fn no_new_overlaps(before: &Project, after: &Project, changed: &[&Arc<Clip>]) -> Result<()> {
    if changed.is_empty() {
        return Ok(());
    }
    let original: HashMap<&str, &Arc<Clip>> = before.clips.iter().map(|c| (c.id.as_str(), c)).collect();
    let lane_key = |c: &Clip| (c.kind == ClipKind::Audio, c.track);
    let touched: std::collections::HashSet<(bool, i32)> = changed.iter().map(|c| lane_key(c)).collect();
    let check = |later: &Clip, earlier: &Clip| -> Result<()> {
        let prior = original.get(later.id.as_str());
        let old_other = original.get(earlier.id.as_str());
        if unchanged(later, prior) && unchanged(earlier, old_other) {
            return Ok(());
        }
        let was_overlapping = match (prior, old_other) {
            (Some(p), Some(o)) => same_lane_overlap(p, o),
            _ => false,
        };
        if !was_overlapping {
            let moved = if unchanged(later, prior) { earlier } else { later };
            return fail(
                Code::Overlap,
                format!("Move blocked: {} track {} already has a clip there.", moved.kind.as_str(), moved.track.abs()),
            );
        }
        Ok(())
    };
    if changed.len() <= 16 {
        let position: HashMap<*const Clip, usize> =
            after.clips.iter().enumerate().map(|(i, c)| (Arc::as_ptr(c), i)).collect();
        for other in &after.clips {
            if !touched.contains(&lane_key(other)) {
                continue;
            }
            for clip in changed {
                if Arc::ptr_eq(clip, other) || !same_lane_overlap(clip, other) {
                    continue;
                }
                let clip_first = clip.start < other.start
                    || (clip.start == other.start && position[&Arc::as_ptr(clip)] < position[&Arc::as_ptr(other)]);
                if clip_first {
                    check(other, clip)?;
                } else {
                    check(clip, other)?;
                }
            }
        }
        return Ok(());
    }
    type LaneClips<'a> = Vec<((bool, i32), Vec<&'a Arc<Clip>>)>;
    let mut lanes: LaneClips = Vec::new();
    for clip in &after.clips {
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

fn shortages(p: &Project) -> HashMap<String, Shortage> {
    let mut out = HashMap::new();
    let transitions: Vec<&Arc<Clip>> =
        p.clips.iter().filter(|c| c.transition.as_ref().is_some_and(super::is_blend)).collect();
    if transitions.is_empty() {
        return out;
    }
    let media: HashMap<&str, &crate::schema::Media> = p.media.iter().map(|m| (m.id.as_str(), m.as_ref())).collect();
    let media_of = |c: &Clip| c.media_id.as_deref().and_then(|id| media.get(id).copied());
    let boundary = |c: &Clip, at: Time| (c.kind.as_str().to_owned(), c.track, p.frame_rate.frame_round(at));
    let mut ends: HashMap<(String, i32, i64), &Arc<Clip>> = HashMap::new();
    for c in &p.clips {
        if c.kind != ClipKind::Title && media_of(c).is_none_or(|m| m.native_generator != Some(DIP_GENERATOR)) {
            ends.insert(boundary(c, c.end()), c);
        }
    }
    for clip in transitions {
        let before = transition_before(p, clip).as_secs_f64();
        let after = requested_transition_length(p, clip).as_secs_f64() - before;
        let prior = ends.get(&boundary(clip, clip.start)).copied();
        let prior_media = prior.and_then(|c| media_of(c));
        let current = media_of(clip);
        let speed = clip.speed();
        let (start, dur, cin) = (clip.start.as_secs_f64(), clip.duration.as_secs_f64(), clip.source_in.as_secs_f64());
        let in_spare = if clip.is_reverse() {
            current.map_or(f64::NAN, |m| (m.duration.as_secs_f64() - cin) / speed - dur)
        } else {
            cin / speed
        };
        let out_spare = match prior {
            Some(pc) => {
                let ps = pc.speed();
                if pc.is_reverse() {
                    pc.source_in.as_secs_f64() / ps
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

/// `assertTransitionHandles`: no transition may come to need more unused source than it had.
fn transition_handles(before: &Project, after: &Project) -> Result<()> {
    let now = shortages(after);
    if now.is_empty() {
        return Ok(());
    }
    let original = shortages(before);
    // The reference walks a Map in insertion (clip) order.
    for clip in &after.clips {
        let Some(limits) = now.get(&clip.id) else { continue };
        let prior = original.get(&clip.id);
        if limits.incoming > prior.map_or(0.0, |p| p.incoming) + 1e-6 {
            return fail(
                Code::TransitionHandles,
                format!(
                    "This transition needs {} s of unused incoming footage.",
                    crate::js::to_fixed(limits.before, 2)
                ),
            );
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
