//! What of a nested sequence is not shown any more in the one around it, once something is done there.

use std::collections::HashMap;

use splice_model::Time;
use splice_model::edit::curves::source_delta;
use splice_model::schema::{Clip, ClipKind, Project};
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

/// Which parts of the sequence nested in `nest` are seen in `p`, in its own time; or, of its `sound`, heard.
fn shown(p: Option<&Project>, nest: &str, sound: bool) -> Vec<Part> {
    let of = |p: &Project, c: &Clip| {
        // (An angle begins at a time of its own.)
        let angle = p.media_of(c).is_some_and(|m| m.multicam.is_some());
        let length = source_delta(c, Time::ZERO, c.duration);
        if angle { (f64::MIN, f64::MAX) } else { part((c.source_in, c.source_in + length)) }
    };
    let plays = |c: &&Clip| c.enabled != Some(false) && (c.kind == ClipKind::Audio) == sound;
    p.into_iter().flat_map(|p| showing(p, nest).into_iter().filter(plays).map(move |c| of(p, c))).collect()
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
