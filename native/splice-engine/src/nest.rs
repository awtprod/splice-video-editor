//! Nested sequences and multicam clips in the frame plan.
//!
//! **Nested sequences** (`Media::nested_project`). The reference export renders each nested
//! sequence into an intermediate file at the nest's own size and rate, then cuts that file into
//! the parent like any other source (`render_movie.render_to_file`). The engine does the same
//! without the file: a clip of a nest is a layer whose content ([`Content::Nested`]) is the
//! child's own [`FramePlan`] at the child frame the clip's source time picks (on the child's
//! frame grid, exactly as a source frame is picked), drawn at the child's size and then placed,
//! fitted, transformed, faded, retimed and transitioned as a source is. A nest is at most four
//! levels deep and may not contain itself (the reference's refusals and messages); what the
//! child cannot draw is reported on the parent clip.
//!
//! **Multicam clips** are planned as the plain clips of their angles
//! (`splice_model::editorial::expand_multicam`, shared with the mixer). [`multicam_at`] and
//! `Engine::render_multicam` give the multi-angle viewer.

use std::hash::{Hash as _, Hasher as _};
use std::sync::Arc;

use serde_json::Value;
use splice_model::schema::Media;
use splice_model::{ClipId, MediaId, Project, Time};

use crate::plan::{self, Content, FramePlan, Pick, SAMPLE_TOLERANCE, Strictness};
use crate::{EngineError, Notice, NoticeKind};

/// How deep a nested sequence may be (the reference's "four levels").
pub const MAX_NEST_DEPTH: usize = 4;

/// Where a sequence sits in a nest: its depth and the ids of the nested sequences around it.
#[derive(Clone, Debug, Default)]
pub struct Nesting {
    pub depth: usize,
    seen: Vec<String>,
}

impl Nesting {
    /// The top: a sequence rendered on its own.
    pub const ROOT: Nesting = Nesting { depth: 0, seen: Vec::new() };

    /// The nesting inside `media`'s nested sequence, refusing a fifth level and a sequence
    /// inside itself (by `nestedSequence` id, as the reference checks).
    pub fn enter(&self, media: &Media) -> Result<Nesting, EngineError> {
        let key = match &media.nested_sequence {
            Some(Value::String(s)) if !s.is_empty() => Some(format!("s:{s}")),
            Some(Value::Number(n)) => Some(format!("n:{n}")),
            _ => None,
        };
        if let Some(k) = &key
            && self.seen.contains(k)
        {
            return Err(EngineError::Plan("Circular nested sequence reference".into()));
        }
        if self.depth >= MAX_NEST_DEPTH {
            return Err(EngineError::Plan("Nested sequences exceed four levels".into()));
        }
        let mut seen = self.seen.clone();
        seen.extend(key);
        Ok(Nesting { depth: self.depth + 1, seen })
    }
}

/// A nested sequence's length as a source: its media duration or its last clip's end, whichever
/// is later (the reference's intermediate is rendered that long, black after the clips).
pub fn nested_length(media: &Media, child: &Project) -> Time {
    media.duration.max(child.clips.end()).max(Time::ZERO)
}

/// Frames the nest supplies as a source (at least one).
pub fn nested_frames(media: &Media, child: &Project) -> i64 {
    child.frame_rate.frame_ceil(nested_length(media, child)).max(1)
}

/// The child frame shown at source time `t` (seconds into the child's timeline): the last frame
/// starting at or before `t + 1 µs` (`t − 1 µs` reversed), on the child's frame grid, held at
/// the first and last frames.
pub fn nested_frame(media: &Media, child: &Project, t: Time, pick: Pick) -> i64 {
    let rate = child.frame_rate;
    let f = match pick {
        Pick::First => 0,
        Pick::AtOrBefore => rate.frame_floor(t + SAMPLE_TOLERANCE),
        Pick::Before => rate.frame_floor(t - SAMPLE_TOLERANCE),
    };
    f.clamp(0, nested_frames(media, child) - 1)
}

/// A nest's content at source time `t`, with the child's notices reported on the parent clip.
#[allow(clippy::too_many_arguments)]
pub(crate) fn nested_content(
    media: &Media,
    child: &Project,
    t: Time,
    pick: Pick,
    strict: Strictness,
    nesting: &Nesting,
    clip: &ClipId,
    notices: &mut Vec<Notice>,
) -> Result<Content, EngineError> {
    let inner = nesting.enter(media)?;
    let frame = nested_frame(media, child, t, pick);
    let plan = plan::plan_frame_in(child, frame, strict, &inner)?;
    notices.extend(plan.notices.iter().map(|n| from_nest(n, media, clip)));
    Ok(Content::Nested { media: media.id.clone(), plan: Arc::new(plan) })
}

/// A notice from inside nest `media`, reported on the parent clip that shows it.
pub fn from_nest(n: &Notice, media: &Media, clip: &ClipId) -> Notice {
    let inner = n.clip.as_deref().map(|c| format!(", clip {c}")).unwrap_or_default();
    let place = format!(" (in nested sequence {:?}{inner})", media.name);
    Notice {
        clip: Some(clip.clone()),
        kind: match &n.kind {
            NoticeKind::NotRenderedYet(what) => NoticeKind::NotRenderedYet(format!("{what}{place}")),
            NoticeKind::Warning(what) => NoticeKind::Warning(format!("{what}{place}")),
            NoticeKind::Adrift(why) => NoticeKind::Adrift(format!("{why}{place}")),
            NoticeKind::NoPicture(why) => NoticeKind::NoPicture(format!("{why}{place}")),
            NoticeKind::Dropped { file, first, last, shown } => {
                NoticeKind::Dropped { file: format!("{file}{place}"), first: *first, last: *last, shown: *shown }
            }
        },
    }
}

/// A video layer of a plan ([`video_layers`]).
pub struct VideoLayer<'a> {
    /// The sequence it reads from.
    pub seq: &'a Project,
    pub layer: &'a crate::plan::LayerPlan,
    /// The speed through every level, and whether it plays backwards through them all.
    pub speed: f64,
    pub reverse: bool,
    /// Which clip it is: the same for every frame of a clip, in one nested sequence.
    pub place: u64,
}

/// Every video layer of a plan with the sequence it reads from, nests followed (for decode
/// ahead).
pub fn video_layers<'a>(seq: &'a Project, plan: &'a FramePlan) -> Vec<VideoLayer<'a>> {
    let mut out = Vec::new();
    fn walk<'a>(
        seq: &'a Project,
        plan: &'a FramePlan,
        speed: f64,
        reverse: bool,
        place: u64,
        out: &mut Vec<VideoLayer<'a>>,
    ) {
        for layer in plan.layers() {
            let clip = seq.clip(&layer.clip);
            let s = speed * clip.map_or(1.0, |c| c.speed());
            let r = reverse != clip.is_some_and(|c| c.is_reverse());
            let mut hash = std::collections::hash_map::DefaultHasher::new();
            (place, layer.clip.as_str()).hash(&mut hash);
            let place = hash.finish();
            match &layer.content {
                Content::Video { .. } => out.push(VideoLayer { seq, layer, speed: s, reverse: r, place }),
                Content::Nested { media, plan } => {
                    if let Some(child) = seq.media_by_id(media).and_then(|m| m.nested_project.as_deref()) {
                        walk(child, plan, s, r, place, out);
                    }
                }
                _ => {}
            }
        }
    }
    walk(seq, plan, 1.0, false, 0, &mut out);
    out
}

/// Where the playhead is in a multicam clip, for the multi-angle viewer.
#[derive(Clone, Debug, PartialEq)]
pub struct MulticamPosition {
    /// The multicam clip on the timeline.
    pub clip: ClipId,
    /// Its multicam media item.
    pub media: MediaId,
    /// The multicam's own time at the playhead (`in + local × speed`, reversed from the end).
    pub time: Time,
    /// The angle on screen.
    pub active: usize,
    /// The number of angles.
    pub angles: usize,
    /// The clip plays backwards: frames are picked as a reversed clip's are (the last frame
    /// starting before the time).
    pub reverse: bool,
}

/// The multicam clip at sequence time `t` (the selected one if it covers `t`, else the highest
/// multicam picture clip there, as the reference's viewer chooses), and its own time at the
/// start of the frame shown at `t` (the instant the program samples).
pub fn multicam_at(seq: &Project, selected: Option<&str>, t: Time) -> Option<MulticamPosition> {
    // The frame the program shows at `t` starts at its frame boundary; the viewer samples there
    // too, so both pick the same source frame.
    let t = seq.frame_rate.frames(seq.frame_rate.frame_floor(t));
    let clip = splice_model::edit::multicam::active_multicam_clip(seq, selected, t)?;
    let media = seq.media_of(clip)?;
    let mc = media.multicam.as_ref()?;
    let local = t - clip.start;
    let speed = clip.speed();
    let along = if clip.is_reverse() { clip.duration - local } else { local };
    let time = clip.source_in + along.mul_f64(speed).unwrap_or(Time::ZERO);
    Some(MulticamPosition {
        clip: clip.id.clone(),
        media: media.id.clone(),
        time,
        active: clip.multicam_angle.map_or(0, usize::from).min(mc.angles.len().saturating_sub(1)),
        angles: mc.angles.len(),
        reverse: clip.is_reverse(),
    })
}
