//! Replace edit and freeze frames: a clip's source changed in place, its position, length and
//! attributes kept. (The reference has neither; a freeze is its speed ramp held at 0 %.)

use std::collections::HashSet;
use std::sync::Arc;

use super::curves::{PRIMARY_COLOR_KEYS, Point, clip_keyframe_window, curve_value, float_time, source_delta};
use super::ops::{
    Ctx, Outcome, base_clip, ensure_linked_editable, ensure_unblocked, has_sound, insert_space, source_at,
    source_selection, split_clips,
};
use super::{Ids, commit, linked_clips};
use crate::error::{Code, Result, fail};
use crate::ids::{ClipId, MediaId};
use crate::schema::{Clip, ClipKind, Extra, Keyframe, Lane, MediaKind, SourceMarks, Transition};
use crate::time::Time;
use crate::valid::ValidProject;

/// Replaces clip `id`'s source with `media` from its source In mark (its start without one):
/// the clip and its linked partner keep their place, length, speed, grade, effects and
/// keyframes. What belongs to the old shot goes: its clip markers, stabilisation, RAW settings
/// and name. A source without sound leaves the linked sound as it was, unlinked (`silent`
/// says so). Refused when the source is too short from its In. One edit.
pub fn replace_clip(p: &ValidProject, id: &str, media: &MediaId, ctx: Ctx, silent: &mut bool) -> Outcome {
    replace_clip_from(p, id, media, None, ctx, silent)
}

/// [`replace_clip`] from this time in the source on, in place of its In mark.
pub fn replace_clip_from(
    p: &ValidProject,
    id: &str,
    media: &MediaId,
    from: Option<Time>,
    ctx: Ctx,
    silent: &mut bool,
) -> Outcome {
    *silent = false;
    let Some(clip) = p.clip(id) else { return fail(Code::InvalidArgument, "Select the clip to replace.") };
    let Some(item) = p.media_by_id(media) else { return fail(Code::InvalidArgument, "Media is unavailable.") };
    let sounds = item.kind == MediaKind::Audio || has_sound(p, item);
    match clip.kind {
        ClipKind::Video if item.kind == MediaKind::Audio => {
            return fail(
                Code::InvalidArgument,
                format!("{} has only sound. Select a sound clip to replace.", item.name),
            );
        }
        ClipKind::Audio if !sounds => {
            return fail(Code::InvalidArgument, format!("{} has no sound to replace this clip with.", item.name));
        }
        ClipKind::Video | ClipKind::Audio => {}
        _ => return fail(Code::InvalidArgument, "Titles have no source to replace."),
    }
    ensure_linked_editable(p, clip, ctx.linking)?;
    ensure_unblocked(&ctx)?;
    let mut marks = SourceMarks { mark_out: None, ..item.source_marks.clone().unwrap_or_default() };
    marks.mark_in = from.or(marks.mark_in);
    let selection = source_selection(p, item, &marks, item.source_audio_stream.as_ref())?;
    let from = marks.mark_in.unwrap_or(Time::ZERO).max(Time::ZERO);
    let mut next = p.to_project();
    for old in std::iter::once(clip).chain(linked_clips(p, clip, ctx.linking)) {
        let Some(i) = next.clips.position(&old.id) else { continue };
        if (old.kind == ClipKind::Audio && !sounds) || (old.kind != ClipKind::Audio && item.kind == MediaKind::Audio) {
            next.clips.make_mut(i).link_group = None;
            *silent = true;
            continue;
        }
        // A J- or L-cut's sound starts as much before or after the In as it did.
        let source_in = from + (old.source_in - clip.source_in);
        let needed = source_delta(old, Time::ZERO, old.duration);
        let short = item.still != Some(true) && item.duration != Time::ZERO && source_in + needed > item.duration;
        if source_in < Time::ZERO || short {
            return fail(
                Code::BeyondSource,
                format!(
                    "{} is too short from its In mark: this clip needs {:.2} s and there are {:.2} s. Move the In mark earlier or shorten the clip.",
                    item.name,
                    needed.as_secs_f64(),
                    (item.duration - source_in).max(Time::ZERO).as_secs_f64()
                ),
            );
        }
        let fresh = base_clip(old.id.clone(), old.kind.clone(), old.track, item, p, &selection, old.start, None);
        let mut c = next.clips.make_mut(i);
        c.media_id = fresh.media_id;
        c.source_in = source_in;
        c.title = fresh.title;
        c.multicam_angle = fresh.multicam_angle;
        c.multicam_audio_angle = None;
        c.audio_stream = fresh.audio_stream;
        c.nested_sequence = fresh.nested_sequence;
        c.extra.shift_remove("audioStream");
        c.extra.extend(fresh.extra);
        c.markers = None;
        c.raw_settings = None;
        c.native_time_remap = None;
        c.premiere_index = None;
        c.premiere_track = None;
        if let Some(fx) = &mut c.effects {
            fx.stabilize = None;
        }
        // (Another picture has another camera, and another noise.)
        c.camera = None;
        if let Some(d) = &mut c.denoise {
            d.noise = None;
        }
        crate::maps::let_go(p, old, &mut c);
    }
    super::subclips::let_new_go(p, &mut next, media);
    commit(p, next, if *silent { ctx.without_links() } else { ctx })
}

/// The picture clip `id` can hold a frame at `at`: it plays there and has frames of its own.
fn freezable<'a>(p: &'a ValidProject, id: &str, at: Time) -> Result<&'a Arc<Clip>> {
    let Some(clip) = p.clip(id).filter(|c| c.kind == ClipKind::Video) else {
        return fail(Code::InvalidArgument, "Select a picture clip to freeze.");
    };
    if at < clip.start || at >= clip.end() {
        return fail(Code::InvalidArgument, "Move the playhead over the clip, to the frame to freeze.");
    }
    let item = p.media_of(clip);
    if super::is_still(p, clip) || item.is_some_and(|m| m.native_generator.is_some()) {
        return fail(Code::InvalidArgument, "This clip is a still picture already.");
    }
    if item.is_some_and(|m| m.multicam.is_some()) {
        return fail(Code::InvalidSpeed, "Flatten the multicam clip to freeze a frame of it.");
    }
    if clip.native_time_remap.is_some() {
        return fail(Code::InvalidSpeed, "Edit this Premiere speed curve in Premiere.");
    }
    Ok(clip)
}

/// Makes `c` hold the source frame at `source`.
fn hold(c: &mut Clip, source: Time) {
    let key = Keyframe {
        time: Time::ZERO,
        value: 0.0,
        interp: Some("hold".into()),
        in_handle: None,
        out_handle: None,
        ease: None,
        extra: Extra::new(),
    };
    c.reverse = None;
    c.source_in = source;
    c.keyframes.get_or_insert_with(Default::default).insert("speed".into(), vec![key]);
}

/// Freezes picture clip `id` from `at` to its end: cut there, the rest holding that frame (the
/// whole clip when `at` is its first frame). Its length and its linked sound stay as they are.
/// One edit; `made` is the frozen clip.
pub fn freeze_from(
    p: &ValidProject,
    id: &str,
    at: Time,
    ctx: Ctx,
    ids: &mut Ids,
    made: &mut Option<ClipId>,
) -> Outcome {
    let at = p.frame_rate.snap(at);
    let clip = freezable(p, id, at)?;
    ensure_linked_editable(p, clip, false)?;
    ensure_unblocked(&ctx)?;
    let source = source_at(clip, at - clip.start);
    let mut next = p.to_project();
    let held = if at == clip.start {
        clip.id.clone()
    } else {
        split_clips(p, &mut next, &HashSet::from([clip.id.clone()]), at, ids)?;
        match next.clips.iter().find(|c| c.lane() == clip.lane() && c.start == at) {
            Some(c) => c.id.clone(),
            None => return fail(Code::InvalidArgument, "Move the playhead over the clip, to the frame to freeze."),
        }
    };
    if let Some(i) = next.clips.position(&held) {
        hold(&mut next.clips.make_mut(i), source);
    }
    *made = Some(held);
    // Only the picture is cut, as when it is cut with linked selection off.
    commit(p, next, ctx.without_links())
}

/// Inserts a freeze of the frame picture clip `id` shows at `at`, `length` long: the clip is cut
/// there and the rest of it, and every sync-locked track, moves along. One edit; `made` is the
/// frozen clip.
pub fn insert_freeze(
    p: &ValidProject,
    id: &str,
    at: Time,
    length: Time,
    ctx: Ctx,
    ids: &mut Ids,
    made: &mut Option<ClipId>,
) -> Outcome {
    let rate = p.frame_rate;
    let at = rate.snap(at);
    let clip = freezable(p, id, at)?;
    ensure_linked_editable(p, clip, false)?;
    ensure_unblocked(&ctx)?;
    let local = at - clip.start;
    let mut held = (**clip).clone();
    held.id = ids.fresh();
    held.start = at;
    held.duration = rate.snap(length).max(rate.frame());
    held.link_group = None;
    held.embedded_audio = Some(false);
    held.transition = Some(Transition::None);
    held.transition_before = None;
    held.transition_duration = None;
    held.transition_match_name = None;
    held.transition_clock = None;
    crate::transition::clear(&mut held);
    held.markers = None;
    held.premiere_index = None;
    held.premiere_track = None;
    // Everything else as it is on that frame.
    held.keyframes = held.keyframes.map(|k| {
        let mut k = clip_keyframe_window(&k, local, local + rate.frame(), rate);
        k.shift_remove("volume");
        for list in k.values_mut() {
            list.retain(|key| key.time <= float_time(0.0, rate));
        }
        // A grade control keeps keys either side of the cut so a blend between graded pictures
        // is right; a held frame has one value, the one the control had at that time.
        for (name, list) in clip.keyframes.iter().flatten() {
            if PRIMARY_COLOR_KEYS.contains(&name.as_str()) && !list.is_empty() {
                let points: Vec<Point> = list.iter().map(Point::of).collect();
                let value = curve_value(&points, local.as_secs_f64(), 0.0);
                let key = Keyframe {
                    time: Time::ZERO,
                    value,
                    interp: None,
                    in_handle: None,
                    out_handle: None,
                    ease: None,
                    extra: Extra::new(),
                };
                k.insert(name.clone(), vec![key]);
            }
        }
        k.retain(|_, list| !list.is_empty());
        k
    });
    hold(&mut held, source_at(clip, local));
    let mut next = p.to_project();
    let lanes: HashSet<Lane> = HashSet::from([clip.lane()]);
    insert_space(p, &mut next, &lanes, at, held.duration, ids)?;
    *made = Some(held.id.clone());
    next.clips.push(Arc::new(held));
    commit(p, next, ctx)
}
