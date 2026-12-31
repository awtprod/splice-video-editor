//! Nested sequences as the reference makes them (`nested.js` `nestSelection`,
//! `applyChildToProject`): the selected clips (and their linked partners) become a sequence of
//! their own, held by a new media item, and one clip of it (a picture and a linked sound clip
//! when there is sound) takes their place on the timeline. Stepping into a nest edits that
//! sequence; stepping out writes it back into its media item.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use serde_json::{Value, json};

use super::Ids;
use super::checks::FastBuild;
use super::commit;
use super::ops::{Ctx, Outcome, ensure_unblocked};
use super::project_ops::MAX_TRACK_COUNT;
use crate::clips::Clips;
use crate::error::{Code, Result, fail};
use crate::ids::{ClipId, MediaId};
use crate::schema::{AutomationPoint, Clip, ClipKind, Media, Project, TrackRef};
use crate::time::{FrameRate, Time};
use crate::valid::ValidProject;
use crate::validate::MAX_NEST_DEPTH;

/// A media item is a nested sequence this editor can step into.
pub fn is_nest(m: &Media) -> bool {
    m.nested_project.is_some() && m.nested_sequence.as_ref().and_then(Value::as_str).is_some_and(|s| !s.is_empty())
}

/// How many levels of nesting `p` holds below it (`subtreeDepth`).
pub fn subtree_depth(p: &Project) -> usize {
    p.media.iter().map(|m| media_depth(m)).max().unwrap_or(0)
}

pub(super) fn media_depth(m: &Media) -> usize {
    m.nested_project.as_deref().map_or(0, |n| 1 + subtree_depth(n))
}

/// The first free "Nested Sequence N" (`nextSequenceName`).
pub fn next_nest_name(p: &Project) -> String {
    let taken: HashSet<&str> = p.media.iter().map(|m| m.name.as_str()).collect();
    (1..999).map(|i| format!("Nested Sequence {i}")).find(|n| !taken.contains(n.as_str())).unwrap_or_else(|| {
        format!(
            "Nested Sequence {}",
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
        )
    })
}

/// The media `clips` need (`collectReferencedMedia`, [`super::uses`]), in pool order.
pub(super) fn referenced_media(p: &Project, clips: &[Arc<Clip>]) -> Vec<Arc<Media>> {
    let needed = super::uses::needed(p, clips.iter().map(|c| &**c));
    p.media.iter().filter(|m| needed.contains(&m.id)).cloned().collect()
}

/// A sequence plays sound (`sequenceHasAudio`): an enabled sound clip, or an enabled picture
/// clip with its sound from media that has some.
pub fn sequence_has_audio(p: &Project) -> bool {
    p.clips.iter().filter(|c| c.enabled != Some(false)).any(|c| match c.kind {
        ClipKind::Audio => true,
        ClipKind::Video if c.embedded_audio != Some(false) => p
            .media
            .iter()
            .find(|m| Some(&m.id) == c.media_id.as_ref())
            .is_some_and(|m| m.still != Some(true) && (m.audio_channels.unwrap_or(0) > 0 || m.multicam.is_some())),
        _ => false,
    })
}

/// The automation `points` between `from` and `from + span`, on the nest's clock, with the
/// curve's values at both ends (`automationWindow`; a segment cut by an end keeps its easing).
fn automation_window(points: &[AutomationPoint], from: Time, span: Time) -> Vec<AutomationPoint> {
    let mut o = points.to_vec();
    o.sort_by_key(|p| p.time);
    let at = |t: Time| {
        if t <= o[0].time {
            return o[0].value;
        }
        for w in o.windows(2) {
            let (a, b) = (&w[0], &w[1]);
            if t <= b.time {
                let mut u = (t - a.time).as_secs_f64() / (b.time - a.time).as_secs_f64().max(1e-12);
                if a.ease == Some(true) {
                    u = u * u * (3.0 - 2.0 * u);
                }
                return a.value + (b.value - a.value) * u;
            }
        }
        o[o.len() - 1].value
    };
    let ease_at = |t: Time| o.iter().rfind(|p| p.time <= t).is_some_and(|p| p.ease == Some(true));
    let point = |time: Time, value: f64, ease: bool| AutomationPoint {
        time,
        value,
        ease: ease.then_some(true),
        duck: None,
        extra: Default::default(),
    };
    let tiny = Time::from_secs_f64(1e-9).unwrap_or(Time::ZERO);
    let mut out = vec![point(Time::ZERO, at(from), ease_at(from))];
    out.extend(
        o.iter()
            .filter(|p| p.time > from + tiny && p.time + tiny < from + span)
            .map(|p| point(p.time - from, p.value, p.ease == Some(true))),
    );
    out.push(point(span, at(from + span), false));
    out
}

/// The first free track of `kind` for `from..to` among `clips`: `preferred`, then V1/A1 outwards
/// (`freeTrack`), skipping `unavailable` ones.
fn free_track(
    clips: &[&Arc<Clip>],
    audio: bool,
    preferred: TrackRef,
    (from, to): (Time, Time),
    unavailable: impl Fn(TrackRef) -> bool,
) -> Option<TrackRef> {
    let make = |n: i64| if audio { TrackRef::audio(n) } else { TrackRef::video(n) };
    let candidates = std::iter::once(preferred).chain((1..=i64::from(MAX_TRACK_COUNT)).filter_map(make));
    for t in candidates {
        if unavailable(t) {
            continue;
        }
        let busy = clips
            .iter()
            .any(|c| (c.kind == ClipKind::Audio) == audio && c.track == t && c.start < to && c.end() > from);
        if !busy {
            return Some(t);
        }
    }
    None
}

/// Adds every id in `p` and in the sequences nested in it to `out`: media, clips, link groups,
/// markers, captions and nested-sequence ids.
pub fn all_ids(p: &Project, out: &mut HashSet<String>) {
    let text = |v: &Option<Value>| match v {
        Some(Value::String(s)) => Some(s.clone()),
        Some(Value::Number(n)) => Some(n.to_string()),
        _ => None,
    };
    for m in &p.media {
        out.insert(m.id.as_str().to_string());
        out.extend(text(&m.nested_sequence));
        if let Some(n) = m.nested_project.as_deref() {
            all_ids(n, out);
        }
    }
    for c in p.clips.iter() {
        out.insert(c.id.as_str().to_string());
        out.extend(c.link_group.as_ref().map(|g| g.as_str().to_string()));
        out.extend(text(&c.nested_sequence));
        out.extend(c.markers.iter().flatten().filter_map(|m| m.id.as_ref().map(|i| i.as_str().to_string())));
    }
    out.extend(p.markers.iter().flatten().filter_map(|m| m.id.as_ref().map(|i| i.as_str().to_string())));
    out.extend(p.captions.iter().flatten().filter_map(|c| c.id.clone()));
}

/// What [`nest_selection`] made.
#[derive(Clone, Debug, PartialEq)]
pub struct Nested {
    /// The new media item holding the sequence.
    pub media: MediaId,
    /// The clips that took the selection's place (the picture first).
    pub clips: Vec<ClipId>,
    /// The sequence's name.
    pub name: String,
}

/// Nests clips `ids` (with their link groups when `linked`) as a sequence named `name` (blank:
/// the next "Nested Sequence N"). `open` is how many nests are open above this sequence (the
/// depth limit counts them). Refused: nothing selected, a clip on a locked track, more than
/// [`MAX_NEST_DEPTH`] levels, or no free track for the nest's picture or its sound (a sound
/// track must be at unity: unmuted, no gain, pan, effects or automation). One edit; `made`
/// says what was made. `taken` holds every id of the whole project (see [`all_ids`]: the
/// sequences around this one and inside other nests too); no new id is one of them.
#[allow(clippy::too_many_arguments)]
pub fn nest_selection(
    p: &ValidProject,
    ids: &[ClipId],
    linked: bool,
    name: &str,
    open: usize,
    taken: &HashSet<String>,
    fresh: &mut Ids,
    made: &mut Option<Nested>,
    ctx: Ctx,
) -> Outcome {
    let mut chosen: HashSet<ClipId> = ids.iter().filter(|i| p.clip(i.as_str()).is_some()).cloned().collect();
    if linked {
        let groups: HashSet<_> =
            p.clips.iter().filter(|c| chosen.contains(&c.id)).filter_map(|c| c.link_group.clone()).collect();
        chosen.extend(
            p.clips.iter().filter(|c| c.link_group.as_ref().is_some_and(|g| groups.contains(g))).map(|c| c.id.clone()),
        );
    }
    let selected: Vec<&Arc<Clip>> = p.clips.iter().filter(|c| chosen.contains(&c.id)).collect();
    if selected.is_empty() {
        return fail(Code::InvalidArgument, "Select one or more clips on the timeline to nest.");
    }
    for c in &selected {
        if p.track_locked(&c.kind, c.track) {
            let kind = if c.kind == ClipKind::Audio { "audio" } else { "video" };
            return fail(Code::TrackLocked, format!("Unlock {kind} track {} before nesting.", c.track.index()));
        }
    }
    let inner = selected
        .iter()
        .filter_map(|c| c.media_id.as_ref().and_then(|m| p.media.iter().find(|x| &x.id == m)))
        .map(|m| media_depth(m))
        .max()
        .unwrap_or(0);
    if open + 1 + inner > MAX_NEST_DEPTH {
        return fail(Code::NestingTooDeep, format!("Maximum nesting depth is {MAX_NEST_DEPTH} levels."));
    }
    ensure_unblocked(&ctx)?;
    let name = Some(name.trim()).filter(|n| !n.is_empty()).map_or_else(|| next_nest_name(p), str::to_string);
    let rate = p.frame_rate;
    let snap = |t: Time| rate.frames(rate.frame_round(t));
    // The nest is whole frames around all of it: a sound may start and end between two frames, and
    // stays where it is against the picture.
    let first = rate.frames(rate.frame_floor(selected.iter().map(|c| c.start).min().expect("some")));
    let last = selected.iter().map(|c| c.end()).max().expect("some");
    let span = rate.frames(rate.frame_ceil(last - first)).max(rate.frames(1));
    // The nest: the clips from its start, the media they use, the tracks' settings (automation
    // moved onto its clock with the clips).
    let child_clips: Vec<Arc<Clip>> = selected
        .iter()
        .map(|c| {
            let mut copy = (***c).clone();
            copy.start =
                if c.kind == ClipKind::Audio { c.start - first } else { snap(c.start - first) }.max(Time::ZERO);
            copy.premiere_index = None;
            copy.premiere_track = None;
            Arc::new(copy)
        })
        .collect();
    let project = p.to_project();
    let mut child = Project {
        name: name.clone(),
        media: referenced_media(&project, &child_clips),
        clips: crate::clips::Clips::from_vec(child_clips),
        duration: Some(span),
        marks: None,
        markers: None,
        captions: None,
        bins: None,
        premiere_sequences: None,
        compatibility_warnings: None,
        master_fx: None,
        extra: Default::default(),
        ..project.clone()
    };
    crate::follow::settle(&project, &mut child);
    if let Some(mix) = child.track_mix.as_mut() {
        for m in mix.values_mut() {
            if let Some(k) = m.keyframes.as_mut() {
                for points in [&mut k.volume, &mut k.pan].into_iter().flatten() {
                    if !points.is_empty() {
                        *points = automation_window(points, first, span);
                    }
                }
            }
        }
    }
    let has_video = selected.iter().any(|c| c.kind != ClipKind::Audio);
    let has_audio = sequence_has_audio(&child);
    let mut taken = taken.clone();
    all_ids(&project, &mut taken);
    let mut unique = |taken: &mut HashSet<String>| -> String {
        loop {
            let id: String = fresh.fresh();
            if taken.insert(id.clone()) {
                return id;
            }
        }
    };
    let media_id = MediaId::from(unique(&mut taken));
    let seq = {
        let mut n = 0u32;
        loop {
            let s =
                if n == 0 { format!("nest-{}", media_id.as_str()) } else { format!("nest-{}-{n}", media_id.as_str()) };
            if taken.insert(s.clone()) {
                break s;
            }
            n += 1;
        }
    };
    let mut item: Media = serde_json::from_value(json!({
        "id": media_id, "name": name, "src": "", "type": if has_video { "video" } else { "audio" },
        "duration": span, "fps": rate.as_f64(), "width": p.width, "height": p.height,
        "audioChannels": if has_audio { 2 } else { 0 }, "nestedSequence": seq
    }))
    .map_err(|e| crate::error::ModelError::new(Code::InvalidMedia, e.to_string()))?;
    item.nested_project = Some(Box::new(child));
    // Where the nest goes: the lowest visible picture track of the selection, and a sound track
    // at unity (the nest's mix is already the tracks' mix).
    let remaining: Vec<&Arc<Clip>> = p.clips.iter().filter(|c| !chosen.contains(&c.id)).collect();
    let pictures: Vec<&&Arc<Clip>> = selected.iter().filter(|c| c.kind != ClipKind::Audio).collect();
    let visible: Vec<&&Arc<Clip>> = pictures.iter().copied().filter(|c| !p.track_hidden(&c.kind, c.track)).collect();
    let window = (first, first + span);
    let video_track = if has_video {
        let pref = if visible.is_empty() { &pictures } else { &visible }.iter().map(|c| c.track).min().expect("some");
        let found = free_track(&remaining, false, pref, window, |t| {
            p.track_locked(&ClipKind::Video, t) || (!visible.is_empty() && p.track_hidden(&ClipKind::Video, t))
        });
        match found {
            Some(t) => Some(t),
            None => return fail(Code::Refused, "No free unlocked video track for the nested sequence."),
        }
    } else {
        None
    };
    let mix = p.track_mix.clone().unwrap_or_default();
    let solo = mix.values().any(|m| m.solo == Some(true));
    let audio_track = if has_audio {
        let pref = selected
            .iter()
            .filter(|c| c.kind == ClipKind::Audio)
            .map(|c| c.track)
            .min_by_key(|t| t.index())
            .unwrap_or_else(|| TrackRef::audio(1).expect("A1"));
        let found = free_track(&remaining, true, pref, window, |t| {
            let m = mix.get(&t.signed().to_string()).cloned().unwrap_or_default();
            let on = |e: Option<bool>| e != Some(false);
            let fx = m.fx.as_ref().is_some_and(|f| {
                f.eq.as_ref().is_some_and(|s| on(s.enabled))
                    || [&f.comp, &f.gate, &f.denoise].into_iter().flatten().any(|s| on(s.enabled))
                    || f.boost.is_some_and(|b| b != 0.0)
            });
            let keys = m.keyframes.as_ref().is_some_and(|k| {
                k.volume.as_ref().is_some_and(|v| !v.is_empty()) || k.pan.as_ref().is_some_and(|v| !v.is_empty())
            });
            p.track_locked(&ClipKind::Audio, t)
                || m.mute == Some(true)
                || m.gain.unwrap_or(100.0) != 100.0
                || m.pan.unwrap_or(0.0) != 0.0
                || m.output_stages.as_ref().is_some_and(|s| !s.is_empty())
                || fx
                || keys
                || m.channels.as_deref() == Some("mono")
                || m.route.as_deref().is_some_and(|r| r != "front")
                || (solo && m.solo != Some(true) && p.clips.iter().any(|c| c.track == t))
        });
        match found {
            Some(t) => Some(t),
            None => {
                return fail(
                    Code::Refused,
                    "The nested mix needs a free, unlocked audio track with unity gain and centered pan.",
                );
            }
        }
    } else {
        None
    };
    let link = (video_track.is_some() && audio_track.is_some()).then(|| unique(&mut taken));
    let mut created: Vec<Arc<Clip>> = Vec::new();
    let base = |kind: &str, track: TrackRef, id: ClipId| {
        json!({
            "id": id, "mediaId": media_id, "type": kind, "track": track, "start": first,
            "duration": span, "in": Time::ZERO, "title": "", "volume": 100, "transition": "none",
            "nestedSequence": seq
        })
    };
    let to_clip = |v: Value| -> Result<Clip> {
        serde_json::from_value(v).map_err(|e| crate::error::ModelError::new(Code::Refused, e.to_string()))
    };
    if let Some(t) = video_track {
        let mut v = base("video", t, ClipId::from(unique(&mut taken)));
        v["color"] = json!({"brightness": 100, "contrast": 100, "saturation": 100});
        if link.is_some() || !has_audio {
            v["embeddedAudio"] = json!(false);
        }
        if let Some(g) = &link {
            v["linkGroup"] = json!(g);
        }
        created.push(Arc::new(to_clip(v)?));
    }
    if let Some(t) = audio_track {
        let mut v = base("audio", t, ClipId::from(unique(&mut taken)));
        if let Some(g) = &link {
            v["linkGroup"] = json!(g);
        }
        created.push(Arc::new(to_clip(v)?));
    }
    let mut next = project;
    if let (Some(t), true) = (audio_track, solo) {
        let m = next.track_mix.get_or_insert_with(Default::default).entry(t.signed().to_string()).or_default();
        if m.solo != Some(true) {
            m.solo = Some(true);
        }
    }
    next.media.push(Arc::new(item));
    next.clips.retain(|c| !chosen.contains(&c.id));
    *made = Some(Nested { media: media_id, clips: created.iter().map(|c| c.id.clone()).collect(), name });
    next.clips.extend(created);
    commit(p, next, ctx)
}

/// `parent` with media item `media`'s sequence replaced by `child` (`applyChildToProject`): its
/// length the nest's (a frame at least) or what its clips use, its sound as the nest has it.
pub fn with_nest(parent: &Project, media: &MediaId, child: &Project) -> Project {
    let mut next = parent.clone();
    let rate = parent.frame_rate;
    let Some(i) = next.media.iter().position(|m| &m.id == media) else { return next };
    if let Some(before) = parent.media[i].nested_project.as_deref() {
        super::project_ops::carry_relinks(&mut next, before, child);
    }
    let used = uses(&parent.clips, &[media.as_str()].into_iter().collect()).get(media.as_str()).copied();
    put_in(Arc::make_mut(&mut next.media[i]), child, used, rate);
    next
}

/// How much of each item `of` the clips use: up to where in it.
pub(crate) fn uses<'a>(clips: &'a Clips, of: &HashSet<&str, FastBuild>) -> HashMap<&'a str, Time, FastBuild> {
    let mut out: HashMap<&str, Time, FastBuild> = HashMap::default();
    for c in clips.iter() {
        let Some(id) = c.media_id.as_deref().filter(|id| of.contains(id)) else { continue };
        let end = c.source_in + super::scale(c.duration, c.speed());
        out.entry(id).and_modify(|t| *t = end.max(*t)).or_insert(end);
    }
    out
}

/// Makes `child` the sequence nested in `item`, with what the item says of it: its length the nest's
/// (a frame at least) or what the clips around it use ([`uses`]); its sound as the nest has it.
pub(crate) fn put_in(item: &mut Media, child: &Project, used: Option<Time>, rate: FrameRate) {
    let mut child = child.clone();
    let length = child.timeline_end().max(rate.frames(1));
    child.duration = Some(length);
    let has_audio = sequence_has_audio(&child);
    item.duration = length.max(used.unwrap_or(Time::ZERO));
    // New sequence settings inside the nest are its item's too.
    if let Some(old) = &item.nested_project {
        if old.frame_rate != child.frame_rate {
            item.fps = Some(child.frame_rate.as_f64());
        }
        if (old.width, old.height) != (child.width, child.height) {
            item.extra.insert("width".into(), child.width.into());
            item.extra.insert("height".into(), child.height.into());
        }
    }
    item.audio_channels = Some(if has_audio { item.audio_channels.unwrap_or(0).max(2) } else { 0 });
    item.src = String::new();
    item.nested_project = Some(Box::new(child));
}

/// Writes nest `media`'s edited sequence back (stepping out of it). One edit.
pub fn write_back(p: &ValidProject, media: &MediaId, child: &Project, ctx: Ctx) -> Outcome {
    if !p.media.iter().any(|m| &m.id == media) {
        return fail(Code::Refused, "The nested sequence's media item is gone.");
    }
    ensure_unblocked(&ctx)?;
    commit(p, with_nest(&p.to_project(), media, child), ctx)
}
