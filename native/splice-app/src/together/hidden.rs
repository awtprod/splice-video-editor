//! What of a nested sequence is not shown any more in the one around it, once something is done there.

use std::collections::HashMap;
use std::sync::Arc;

use splice_model::Time;
use splice_model::edit::curves::source_delta;
use splice_model::edit::resolve_subclip;
use splice_model::editorial::{AngleSpan, angle, angles_of, is_multicam};
use splice_model::schema::{Clip, ClipKind, Media, Project};
use splice_together::words::{inside, showing};

use super::news::What;

/// From where to where, in seconds.
pub(super) type Part = (f64, f64);

/// What of `all` is not in `part`. (What is at the very end of that is in it.)
pub(super) fn without(all: &[Part], (from, to): Part) -> Vec<Part> {
    const NEAR: f64 = 1e-6;
    let left = all.iter().flat_map(|(a, b)| [(*a, b.min(from - NEAR)), (a.max(to + NEAR), *b)]);
    left.filter(|(a, b)| a <= b).collect()
}

/// The shortest that something is shown, seconds: a frame that stands still.
const MOMENT: f64 = 1e-3;

fn part((from, to): (Time, Time)) -> Part {
    let from = from.as_secs_f64();
    (from, to.as_secs_f64().max(from + MOMENT))
}

/// Which parts of the sequence nested in `nest` a clip shows, in the time of that; or, of its `sound`, has heard.
fn plays(p: &Project, c: &Clip, nest: &str, sound: bool) -> Vec<Part> {
    let Some(media) = p.media_of(c) else { return Vec::new() };
    let only_sound = c.kind == ClipKind::Audio;
    let items = if !is_multicam(media) {
        let whole = AngleSpan { offset: Time::ZERO, source_in: Time::ZERO, duration: None };
        if only_sound == sound { vec![(media, whole)] } else { Vec::new() }
    } else {
        let Ok(chosen) = angles_of(c, media) else { return Vec::new() };
        let heard = only_sound || c.embedded_audio != Some(false) && !chosen.picture_has_sound;
        let angles = match sound {
            true if heard => chosen.sound,
            false if !only_sound => vec![chosen.picture],
            _ => Vec::new(),
        };
        angles.into_iter().filter_map(|i| angle(p, media, i).ok()).collect()
    };
    let end = c.source_in + source_delta(c, Time::ZERO, c.duration);
    let of = |(item, span): (&Arc<Media>, AngleSpan)| {
        // (A subclip counts from its own first frame, and an angle from where it begins.)
        let (file, shift) = resolve_subclip(p, Some(item));
        let (from, to) = (c.source_in.max(span.offset), span.duration.map_or(end, |d| end.min(span.offset + d)));
        let own = |t: Time| t - span.offset + span.source_in + shift;
        (file.is_some_and(|f| f.id == *nest) && from <= to).then(|| part((own(from), own(to))))
    };
    items.into_iter().filter_map(of).collect()
}

/// Which parts of the sequence nested in `nest` are seen in `p`, in its own time; or, of its `sound`, heard.
fn shown(p: Option<&Project>, nest: &str, sound: bool) -> Vec<Part> {
    let on = |c: &&Clip| c.enabled != Some(false);
    p.into_iter().flat_map(|p| showing(p, nest).into_iter().filter(on).flat_map(|c| plays(p, c, nest, sound))).collect()
}

/// What of a nested sequence is not shown any more in the one around it.
pub(super) struct Hidden {
    pub parts: Vec<Part>,
    /// Nothing of it is seen any more, or heard.
    pub all: bool,
    /// It is not there any more.
    pub gone: bool,
}

impl Hidden {
    /// The sequence inside `nests`, of the project that `was` and is this `now`.
    pub fn of(was: &Project, now: &Project, nests: &[String]) -> Hidden {
        let mut hidden = Hidden { parts: Vec::new(), all: false, gone: inside(now, nests).is_none() };
        let Some((nest, around)) = nests.split_last() else { return hidden };
        for sound in [false, true] {
            let [before, after] = [was, now].map(|p| shown(inside(p, around), nest, sound));
            hidden.all |= !before.is_empty() && after.is_empty();
            hidden.parts.extend(after.iter().fold(before, |left, part| without(&left, *part)));
        }
        hidden
    }

    /// Whether something that is `at` these places in it is hidden. (What has no place of its own is there
    /// for as long as any of it is.)
    pub fn has(&self, at: &[Part]) -> bool {
        const LEAST: f64 = MOMENT / 10.0;
        let meets = |(a, b): &Part| self.parts.iter().any(|(from, to)| b.min(*to) - a.max(*from) > LEAST);
        if at.is_empty() { self.all } else { at.iter().any(meets) }
    }
}

pub(super) fn place(c: &Clip) -> Part {
    part((c.start, c.end()))
}

/// Where the things of `p` are that have a place in it.
pub(super) fn places(p: &Project) -> HashMap<(What, &str), Part> {
    let of_clips = p.clips.iter().flat_map(|c| c.markers.iter().flatten().map(|m| (m.id.as_deref(), place(c))));
    let captions = p.captions.iter().flatten().map(|c| (c.id.as_deref(), part((c.start, c.start + c.duration))));
    let markers = p.markers.iter().flatten().map(|m| (m.id.as_deref(), part((m.time, m.time))));
    let words = of_clips.chain(captions).chain(markers).filter_map(|(id, at)| Some(((What::Words, id?), at)));
    p.clips.iter().map(|c| ((What::Clips, &*c.id), place(c))).chain(words).collect()
}
