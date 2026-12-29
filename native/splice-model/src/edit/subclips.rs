//! Subclips: a part of a file with a name of its own in the bins (`bins.js` `createSubclip`),
//! its edges changed, and what is trimmed past them.
//!
//! A subclip always hangs on the file itself, not on another subclip, and its clips count their
//! source from its first frame. While it is restricted (the reference's default) its clips cannot
//! be trimmed past its edges. One that is not restricted has no clips of its own: what is placed
//! from it is a clip of the original, named after it, so that both of its ends can be pulled out,
//! and every program that reads the project understands it.

use std::sync::Arc;

use serde_json::Value;

use super::curves::source_delta;
use super::ops::{Ctx, Outcome, ensure_unblocked};
use super::{commit, resolve_subclip};
use crate::error::{Code, Result, fail};
use crate::ids::MediaId;
use crate::schema::{Clip, ClipKind, Media, Project};
use crate::time::{FrameRate, Time};
use crate::timecode;
use crate::valid::ValidProject;

/// A part of a media item to be kept as one of its own.
#[derive(Debug, Clone, PartialEq)]
pub struct Subclip {
    /// The file, sequence or subclip it is a part of.
    pub of: MediaId,
    /// Its first moment and its end, in the time of `of`.
    pub range: (Time, Time),
    /// Its name (`None`: the original's and a number).
    pub name: Option<String>,
    /// The bin it is filed in (`None`: the original's).
    pub bin: Option<Option<String>>,
    /// Its clips cannot be trimmed past its edges.
    pub restricted: bool,
}

/// What changes of a subclip.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SubclipPatch {
    /// Its name.
    pub name: Option<String>,
    /// Its first moment and its end, in the time of the file it is a part of.
    pub range: Option<(Time, Time)>,
    /// Whether its clips stop at its edges.
    pub restricted: Option<bool>,
}

/// What the reference carries over from the file: its facts, not what was decided about it.
const FACTS: [&str; 15] = [
    "width",
    "height",
    "sourcePath",
    "reel",
    "camera",
    "rawFormat",
    "rawFormatLabel",
    "rawDecoderAvailable",
    "rawDecoderName",
    "rawDecoderMessage",
    "rawDefaults",
    "rawMetadata",
    "rawEstimated",
    "rawCapabilities",
    "timecode",
];

/// The next free name for a subclip of an item called `name` (`nextSubclipName`).
pub fn next_name(p: &Project, name: &str) -> String {
    (1..=p.media.len() + 1)
        .map(|i| format!("{name} Subclip {i}"))
        .find(|n| !p.media.iter().any(|m| m.name == *n))
        .unwrap_or_else(|| format!("{name} Subclip"))
}

/// Why no subclip can be made of an item.
pub fn why_not(m: &Media) -> Option<&'static str> {
    if m.multicam.is_some() {
        Some("A multicam clip has no subclips: make them of its cameras.")
    } else if m.still == Some(true) {
        Some("A still has no part to make a subclip of: any length can be cut from it.")
    } else if m.adjustment == Some(true) || m.native_generator.is_some() {
        Some("This item has no frames of its own to make a subclip of.")
    } else {
        None
    }
}

/// Whether an item is a subclip.
pub fn is_subclip(m: &Media) -> bool {
    m.parent_media_id.as_deref().is_some_and(|p| !p.is_empty())
}

/// The part of its file a subclip is, in the file's own time.
pub fn range_of(p: &Project, m: &Media) -> (Time, Time) {
    let from = resolve_subclip(p, Some(m)).1;
    (from, from + m.duration)
}

/// `range` inside a file `length` long, at least a frame of `rate`.
fn checked(range: (Time, Time), length: Time, rate: FrameRate) -> Result<(Time, Time)> {
    let limit = |t: Time| if length > Time::ZERO { t.min(length) } else { t };
    let (from, to) = (limit(range.0.max(Time::ZERO)), limit(range.1));
    if to <= from {
        return fail(Code::InvalidSubclip, "A subclip's end must come after its start, inside the original.");
    }
    if to - from < rate.frame() - Time::TICK {
        return fail(Code::InvalidSubclip, "A subclip is at least one frame long.");
    }
    Ok((from, to))
}

fn rate_of(m: &Media, p: &Project) -> FrameRate {
    m.fps.and_then(FrameRate::from_fps).unwrap_or(p.frame_rate)
}

/// Makes a subclip with the id `id`.
pub fn add_subclip(p: &ValidProject, id: MediaId, s: &Subclip, ctx: Ctx) -> Outcome {
    let Some(of) = p.media_by_id(&s.of) else { return fail(Code::InvalidMedia, "Media is unavailable.") };
    let (Some(file), shift) = resolve_subclip(p, Some(of)) else {
        return fail(Code::SubclipMissingParent, "Media is unavailable.");
    };
    if let Some(why) = why_not(of).or_else(|| why_not(file)) {
        return fail(Code::InvalidSubclip, why);
    }
    if let Some(Some(bin)) = &s.bin
        && !p.bins.iter().flatten().any(|b| b == bin)
    {
        return fail(Code::InvalidBins, format!("There is no bin named {bin}."));
    }
    ensure_unblocked(&ctx)?;
    let rate = rate_of(of, p);
    let (from, to) = checked(s.range, of.duration, rate)?;
    let name = s.name.as_deref().map(str::trim).filter(|n| !n.is_empty());
    let mut m: Media = file.clone();
    m.id = id;
    m.name = name.map_or_else(|| next_name(p, &of.name), Into::into);
    m.duration = to - from;
    m.parent_media_id = Some(file.id.clone());
    (m.subclip_in, m.subclip_out) = (Some(shift + from), Some(shift + to));
    m.subclip_limits = Some(s.restricted);
    m.fps = of.fps.or(file.fps);
    m.bin = s.bin.clone().unwrap_or_else(|| of.bin.clone());
    m.color_label = of.color_label.clone();
    // (What it reads the file as is the file's, until it is given its own.)
    (m.input_color, m.input_lut) = (of.input_color.clone(), of.input_lut.clone());
    if file.id == of.id {
        (m.input_color, m.input_lut) = (None, None);
    }
    (m.source_marks, m.nested_project, m.nested_sequence) = (None, None, None);
    (m.source_audio_stream, m.thumb) = (of.source_audio_stream.clone(), None);
    m.extra.retain(|k, _| FACTS.contains(&k.as_str()));
    let label = [of, file].into_iter().find_map(|m| m.extra.get("timecode")).and_then(Value::as_str);
    let label = label.and_then(|l| Some((timecode::parse_smpte(l, rate, None).ok()?, l.contains(';'))));
    m.extra.shift_remove("timecode");
    if let Some((frames, drop)) = label {
        let at = timecode::format_wrapped(frames + rate.frame_round(from), rate, drop);
        m.extra.insert("timecode".into(), at.into());
    }
    let mut next = p.to_project();
    next.media.push(Arc::new(m));
    commit(p, next, ctx)
}

/// `c`, a clip of subclip `item`, as a clip of the file itself, named after the subclip.
fn let_go(c: &mut Clip, item: &Media, file: &MediaId, shift: Time) {
    c.media_id = Some(file.clone());
    c.source_in += shift;
    for m in c.markers.iter_mut().flatten() {
        m.time += shift;
    }
    if c.title.as_deref().is_none_or(|t| t.trim().is_empty()) {
        c.title = Some(item.name.clone());
    }
}

/// Whether clips of `item` can be clips of the file instead: it is read as the file is.
fn read_alike(p: &Project, item: &Media) -> bool {
    let file = resolve_subclip(p, Some(item)).0;
    let own = item.input_color.is_some() || item.input_lut.is_some();
    !own || file.is_some_and(|f| (&f.input_color, &f.input_lut) == (&item.input_color, &item.input_lut))
}

/// Clips of `next` that play subclip `id` and did not in `p`, when it is not restricted: clips of
/// its file from now on, so that they can be trimmed past both of its edges.
pub(super) fn let_new_go(p: &Project, next: &mut Project, id: &str) {
    let Some(item) = p.media_by_id(id).filter(|m| is_subclip(m) && m.subclip_limits == Some(false)).cloned() else {
        return;
    };
    let (Some(file), shift) = resolve_subclip(p, Some(&item)) else { return };
    if !read_alike(p, &item) {
        return;
    }
    let file = file.id.clone();
    let plays = |c: &Clip| c.media_id.as_ref() == Some(&item.id);
    let new: Vec<_> = next
        .clips
        .iter()
        .filter(|c| plays(c) && !p.clip(&c.id).is_some_and(|c| plays(c)))
        .map(|c| c.id.clone())
        .collect();
    for id in new {
        if let Some(i) = next.clips.position(&id) {
            let_go(&mut next.clips.make_mut(i), &item, &file, shift);
        }
    }
}

const OWN_READING: &str = "This subclip has an input colour of its own, which its clips would lose. Give the original that input colour first.";

/// Frees clip `id` (and the clips linked to it) from the subclip it is of: it can be trimmed past
/// the subclip's edges then (`removeClipSubclipLimits`).
pub fn free_clip(p: &ValidProject, id: &str, ctx: Ctx) -> Outcome {
    let Some(clip) = p.clip(id) else { return fail(Code::InvalidArgument, "That clip is gone.") };
    let Some(item) = p.media_of(clip).filter(|m| is_subclip(m)).cloned() else {
        return fail(Code::InvalidSubclip, "This clip is not of a subclip.");
    };
    let (Some(file), shift) = resolve_subclip(p, Some(&item)) else {
        return fail(Code::SubclipMissingParent, "The original of this subclip is missing.");
    };
    if !read_alike(p, &item) {
        return fail(Code::InvalidSubclip, OWN_READING);
    }
    ensure_unblocked(&ctx)?;
    let mut next = p.to_project();
    let group: Vec<_> = super::group_members(p, clip)
        .into_iter()
        .filter(|o| o.media_id == clip.media_id)
        .chain([clip])
        .map(|c| c.id.clone())
        .collect();
    for id in group {
        if let Some(i) = next.clips.position(&id) {
            let_go(&mut next.clips.make_mut(i), &item, &file.id, shift);
        }
    }
    commit(p, next, ctx)
}

/// Changes a subclip. Its clips on the timeline show the same frames as before; edges that would
/// leave some of those out are refused while it is restricted.
pub fn change_subclip(p: &ValidProject, id: &str, patch: &SubclipPatch, ctx: Ctx) -> Outcome {
    let Some(item) = p.media_by_id(id) else { return fail(Code::InvalidMedia, "Media is unavailable.") };
    if !is_subclip(item) {
        return fail(Code::InvalidSubclip, format!("{} is not a subclip.", item.name));
    }
    let (Some(file), shift) = resolve_subclip(p, Some(item)) else {
        return fail(Code::SubclipMissingParent, "The original of this subclip is missing.");
    };
    if patch.name.as_deref().is_some_and(|n| n.trim().is_empty()) {
        return fail(Code::InvalidMedia, "A media item needs a name.");
    }
    ensure_unblocked(&ctx)?;
    let restricted = patch.restricted.unwrap_or(item.subclip_limits != Some(false));
    let mut m = (**item).clone();
    if let Some(name) = &patch.name {
        m.name = name.trim().into();
    }
    if patch.restricted.is_some() {
        m.subclip_limits = Some(restricted);
    }
    let mut by = Time::ZERO;
    if let Some(range) = patch.range {
        let (from, to) = checked(range, file.duration, rate_of(item, p))?;
        by = from - shift;
        // (A subclip of a subclip, as other programs' projects have them, counts from that one.)
        let edge = item.subclip_in.unwrap_or(Time::ZERO) + by;
        if edge < Time::ZERO {
            return fail(Code::InvalidSubclip, "This subclip is part of another one and cannot begin before that.");
        }
        (m.subclip_in, m.subclip_out, m.duration) = (Some(edge), Some(edge + (to - from)), to - from);
        if by != Time::ZERO {
            m.extra.shift_remove("timecode");
        }
        m.source_marks = m.source_marks.take().and_then(|mut k| {
            let inside = |t: Option<Time>| t.map(|t| t - by).filter(|t| (Time::ZERO..=to - from).contains(t));
            (k.mark_in, k.mark_out) = (inside(k.mark_in), inside(k.mark_out));
            (k.mark_in.is_some() || k.mark_out.is_some()).then_some(k)
        });
    }
    let length = m.duration;
    let mut next = p.to_project();
    if restricted || !read_alike(p, item) {
        if !restricted && patch.restricted.is_some() && !read_alike(p, item) {
            return fail(Code::InvalidSubclip, OWN_READING);
        }
        let of_it = |c: &&Arc<Clip>| c.media_id.as_ref() == Some(&item.id);
        for c in p.clips.iter().filter(of_it).filter(|_| patch.range.is_some()) {
            let from = c.source_in - by;
            let to = from + source_delta(c, Time::ZERO, c.duration);
            if from < Time::ZERO || to > length + Time::from_micros_approx(1000) {
                let at = p.timecode().label(c.start);
                return fail(
                    Code::BeyondSource,
                    format!(
                        "Its clip at {at} shows frames outside these edges. Trim that clip first, or let trims go past the subclip's edges."
                    ),
                );
            }
            if let Some(i) = next.clips.position(&c.id).filter(|_| by != Time::ZERO) {
                let mut c = next.clips.make_mut(i);
                c.source_in = from;
                for k in c.markers.iter_mut().flatten() {
                    k.time -= by;
                }
            }
        }
    } else {
        let ids: Vec<_> =
            p.clips.iter().filter(|c| c.media_id.as_ref() == Some(&item.id)).map(|c| c.id.clone()).collect();
        for id in ids {
            if let Some(i) = next.clips.position(&id) {
                let_go(&mut next.clips.make_mut(i), &m, &file.id, shift);
            }
        }
    }
    if by != Time::ZERO {
        // Cameras of a multicam clip that play it stay in step.
        for item in next.media.iter_mut() {
            let plays = |m: &Media| m.multicam.iter().flat_map(|c| &c.angles).any(|a| a.media_id.as_str() == id);
            if !plays(item) {
                continue;
            }
            for a in Arc::make_mut(item).multicam.iter_mut().flat_map(|c| &mut c.angles) {
                if a.media_id.as_str() == id {
                    let from = a.source_in.unwrap_or(Time::ZERO) - by;
                    if from < Time::ZERO {
                        return fail(
                            Code::InvalidSubclip,
                            "A multicam clip shows frames before this start. Leave the start where it is.",
                        );
                    }
                    a.source_in = Some(from);
                }
            }
        }
    }
    if next.media.iter().any(|o| o.id == m.id && **o == m) && by == Time::ZERO && patch.restricted.is_none() {
        return Ok(None);
    }
    for o in next.media.iter_mut().filter(|o| o.id == m.id) {
        *o = Arc::new(m.clone());
    }
    commit(p, next, ctx)
}

/// `p` with every clip of a subclip as one of its original, and without the subclips nothing else
/// needs: for a format that has none. How many there were.
pub fn flattened(p: &ValidProject) -> (ValidProject, usize) {
    fn flat(p: &mut Project) -> usize {
        let was = p.clone();
        let mut count = 0;
        for item in was.media.iter().filter(|m| is_subclip(m)) {
            count += 1;
            let (Some(file), shift) = resolve_subclip(&was, Some(item)) else { continue };
            // (The writer takes no names of clips: nor one that `let_new_go` gave.)
            let named = |c: &Clip| c.kind != ClipKind::Title && c.title.as_ref() == Some(&item.name);
            for c in was.clips.iter() {
                let of = c.media_id.as_ref();
                if of != Some(&item.id) && !(of == Some(&file.id) && named(c)) {
                    continue;
                }
                let Some(i) = p.clips.position(&c.id) else { continue };
                let c = &mut p.clips.make_mut(i);
                let own = if named(c) { Some(String::new()) } else { c.title.clone() };
                if of == Some(&item.id) {
                    let_go(c, item, &file.id, shift);
                }
                c.title = own;
            }
        }
        let angles: Vec<MediaId> =
            was.media.iter().flat_map(|m| &m.multicam).flat_map(|m| &m.angles).map(|a| a.media_id.clone()).collect();
        p.media.retain(|m| !is_subclip(m) || angles.contains(&m.id));
        for m in p.media.iter_mut().filter(|m| m.nested_project.is_some()) {
            if let Some(nest) = Arc::make_mut(m).nested_project.as_deref_mut() {
                count += flat(nest);
            }
        }
        count
    }
    let mut next = p.to_project();
    match flat(&mut next) {
        0 => (p.clone(), 0),
        n => (ValidProject::checked_edit(next), n),
    }
}
