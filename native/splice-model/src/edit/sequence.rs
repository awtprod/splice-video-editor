//! Sequence settings (`engine.js` `setTimecodeSettings`, and beyond the reference the frame size
//! and rate of a sequence with clips in it).
//!
//! A new rate has another frame grid, and every picture must start and end on it. Each cut
//! goes to the nearest new frame, so clips that touched still touch. A picture keeps its
//! first source frame, or starts a fraction of a frame earlier in its source when there is not
//! enough left at the end (one that uses all of its source ends a frame early instead); sound keeps playing at exactly the times it did (only where it starts
//! and ends moves), so continuous sound stays continuous over a cut. No clip reads past the
//! end of its source because of the change. A clip that would have no frame left refuses it.

use std::sync::Arc;

use super::ops::{Ctx, Outcome, ensure_unblocked, source_end_used, source_limit};
use super::{checks, commit, scale, transition_length};
use crate::error::{Code, Result, fail};
use crate::ids::ClipId;
use crate::schema::{Clip, ClipKind, Project, Transition};
use crate::time::{FrameRate, Time};
use crate::timecode;
use crate::valid::ValidProject;

/// The smallest and largest frame sides a sequence may have (the export's limits).
pub const WIDTH: (u32, u32) = (16, 8192);
/// See [`WIDTH`].
pub const HEIGHT: (u32, u32) = (16, 4320);
/// The slowest and fastest sequence rates (the reference's new project dialog).
pub const FPS: (f64, f64) = (1.0, 60.0);

/// A sequence's settings.
#[derive(Clone, Debug, PartialEq)]
pub struct SequenceSettings {
    /// Frame width in pixels.
    pub width: u32,
    /// Frame height in pixels.
    pub height: u32,
    /// The rate.
    pub rate: FrameRate,
    /// The first frame's timecode, in frames at `rate`.
    pub start_timecode: i64,
    /// Drop-frame labels (29.97 and 59.94 only).
    pub drop_frame: bool,
}

impl SequenceSettings {
    /// The settings `p` has.
    pub fn of(p: &Project) -> SequenceSettings {
        let tc = p.timecode();
        SequenceSettings {
            width: p.width,
            height: p.height,
            rate: tc.rate,
            start_timecode: tc.start,
            drop_frame: tc.drop_frame,
        }
    }

    /// These settings at another rate, the first frame keeping its label (its frame number the
    /// last of that second when the new rate has fewer).
    pub fn at_rate(&self, rate: FrameRate) -> SequenceSettings {
        let drop = rate.is_drop_frame_rate() && (self.drop_frame || !self.rate.is_drop_frame_rate());
        let mut f = timecode::fields(self.start_timecode, self.rate, self.drop_frame);
        f[0] %= 24;
        f[3] = f[3].min(i64::from(rate.nominal()) - 1);
        let start = timecode::fields_to_frames(f, rate, drop)
            // A label drop-frame skips: the first one of that minute.
            .or_else(|_| timecode::fields_to_frames([f[0], f[1], f[2], i64::from(rate.nominal()) / 15], rate, drop))
            .unwrap_or(0);
        SequenceSettings { rate, start_timecode: start, drop_frame: drop, ..self.clone() }
    }
}

const E6: Time = Time::from_ticks(crate::time::TICKS_PER_SECOND / 1_000_000);

/// A clip whose place or length changed with the rate.
#[derive(Clone, Debug, PartialEq)]
pub struct Moved {
    /// The clip.
    pub id: ClipId,
    /// How much later it starts.
    pub start: Time,
    /// How much later it ends.
    pub end: Time,
}

/// What a new rate does besides moving clips.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Besides {
    /// Transitions that got shorter.
    pub transitions: usize,
    /// Sequence markers that moved, or whose length changed.
    pub markers: usize,
    /// In or Out moved.
    pub marks_moved: bool,
    /// In and Out met and were dropped.
    pub marks_dropped: bool,
}

/// What [`set_sequence`] changed from `before` to `after` besides where clips are.
pub fn besides(before: &Project, after: &Project) -> Besides {
    // Likewise in whole frames of the old rate.
    let whole = |t: Time| before.frame_rate.frames(before.frame_rate.frame_floor(t + E6));
    let shorter = |c: &Clip| {
        after.clip(&c.id).is_some_and(|n| transition_length(after, n) + E6 < whole(transition_length(before, c)))
    };
    // On the frame each is shown at: a converted project may hold times a hair or, for a rate
    // meant literally, some hundred microseconds beside it, and tidying that moves nothing.
    let on = |p: &Project, t: Time| p.frame_rate.snap(t);
    let at = |p: &Project| {
        p.markers.iter().flatten().map(|m| (on(p, m.time), m.duration.map(|d| on(p, m.time + d)))).collect::<Vec<_>>()
    };
    let marks = |p: &Project| p.marks.as_ref().map(|m| (m.mark_in.map(|t| on(p, t)), m.mark_out.map(|t| on(p, t))));
    Besides {
        transitions: before.clips.iter().filter(|c| c.transition_kind() != Transition::None && shorter(c)).count(),
        markers: at(before).iter().zip(at(after)).filter(|(a, b)| *a != b).count(),
        marks_moved: after.marks.is_some() && marks(before) != marks(after),
        marks_dropped: before.marks.is_some() && after.marks.is_none(),
    }
}

/// `c` on the grid of `to` instead of `from` (see the module documentation). `p` holds its
/// media.
pub(super) fn refit_clip(p: &Project, c: &Clip, from: FrameRate, to: FrameRate) -> Result<Clip> {
    let mut next = c.clone();
    if from == to {
        return Ok(next);
    }
    let first = to.frame_round(c.start);
    let mut frames = to.frame_round(c.end()) - first;
    if frames < 1 {
        return fail(
            Code::Refused,
            format!(
                "A clip on track {} at {} is too short for {to} fps: it would have no frame left. Lengthen or delete it first.",
                c.track,
                timecode::format(from.frame_round(c.start), from, false)
            ),
        );
    }
    next.start = to.frames(first);
    if c.kind == ClipKind::Audio && c.ramp().is_none() {
        let shift = if c.is_reverse() { c.end() - to.frames(first + frames) } else { next.start - c.start };
        next.source_in = (c.source_in + scale(shift, c.speed())).max(Time::ZERO);
    }
    if let Some(limit) = source_limit(p, c) {
        // A picture near the end of its source starts a fraction of a frame earlier in it rather
        // than losing a frame and leaving a gap before the next clip.
        let over = source_end_used(&next, next.source_in, to.frames(frames), Time::ZERO) - limit;
        if over > Time::ZERO && over <= next.source_in && c.kind != ClipKind::Audio && c.ramp().is_none() {
            next.source_in -= over;
        }
        while frames > 1 && source_end_used(&next, next.source_in, to.frames(frames), Time::ZERO) > limit {
            frames -= 1;
        }
    }
    next.duration = to.frames(frames);
    // Whole frames, never longer than they were.
    let whole = |t: Time| to.frames(to.frame_floor(t + E6));
    next.transition_before = c.transition_before.map(whole);
    next.transition_duration =
        c.transition_duration.map(|d| whole(d).max(next.transition_before.unwrap_or(Time::ZERO)).max(to.frame()));
    Ok(next)
}

/// Gives the sequence `settings`. `moved` lists the clips a new rate moved or resized, in
/// timeline order. One edit; refused with the reason when a setting is out of range, a clip is
/// too short for the new rate, or a clip that has to move is on a locked track.
pub fn set_sequence(p: &ValidProject, settings: &SequenceSettings, ctx: Ctx, moved: &mut Vec<Moved>) -> Outcome {
    moved.clear();
    let (from, to) = (p.frame_rate, settings.rate);
    let sized = (settings.width, settings.height) != (p.width, p.height);
    let out = |v: u32, (lo, hi): (u32, u32)| !(lo..=hi).contains(&v);
    if sized && (out(settings.width, WIDTH) || out(settings.height, HEIGHT)) {
        return fail(
            Code::InvalidSettings,
            format!("Choose a frame size from {}×{} to {}×{}.", WIDTH.0, HEIGHT.0, WIDTH.1, HEIGHT.1),
        );
    }
    if sized && (!settings.width.is_multiple_of(2) || !settings.height.is_multiple_of(2)) {
        return fail(Code::InvalidSettings, "Choose an even width and height: most video formats need them.");
    }
    if from != to && !(FPS.0..=FPS.1).contains(&to.as_f64()) {
        return fail(Code::UnsupportedRate, format!("Choose a frame rate from {} to {} fps.", FPS.0, FPS.1));
    }
    if settings.drop_frame && !to.is_drop_frame_rate() {
        return fail(Code::InvalidTimecodeSetting, "Drop-frame timecode is for 29.97 and 59.94 fps.");
    }
    if !(0..timecode::day_frames(to, settings.drop_frame)).contains(&settings.start_timecode) {
        return fail(Code::InvalidStartTimecode, "Choose a start timecode before 24:00:00:00.");
    }
    ensure_unblocked(&ctx)?;
    if *settings == SequenceSettings::of(p) {
        return Ok(None);
    }
    let mut next = p.to_project();
    next.width = settings.width;
    next.height = settings.height;
    next.frame_rate = to;
    next.start_timecode = Some(settings.start_timecode);
    next.drop_frame = to.is_drop_frame_rate().then_some(settings.drop_frame);
    if from == to {
        return commit(p, next, ctx);
    }
    for i in 0..next.clips.len() {
        let old = &p.clips[i];
        let clip = refit_clip(p, old, from, to)?;
        if clip.start != old.start || clip.duration != old.duration {
            moved.push(Moved { id: old.id.clone(), start: clip.start - old.start, end: clip.end() - old.end() });
        }
        if clip != **old {
            next.clips.set(i, Arc::new(clip));
        }
    }
    checks::shorten_transitions(p, &mut next);
    // From the frame each is shown at.
    let on = |t: Time| to.snap(from.snap(t));
    if let Some(m) = &mut next.marks {
        m.mark_in = m.mark_in.map(on);
        m.mark_out = m.mark_out.map(on);
        if m.mark_in.zip(m.mark_out).is_some_and(|(i, o)| o <= i) {
            next.marks = None;
        }
    }
    for m in next.markers.iter_mut().flatten() {
        let end = m.duration.map(|d| on(m.time + d));
        m.time = on(m.time);
        m.duration = end.map(|e| (e - m.time).max(Time::ZERO));
    }
    // The clips of a link group moved to the same frames; their sound's source In moved by less
    // than a frame to stay where it was, which the linked-edit check would refuse.
    commit(p, next, ctx.without_links())
}
