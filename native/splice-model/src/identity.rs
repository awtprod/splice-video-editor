//! What tells one tracked thing from another: the number ([`Track::id`]) of what a track is on.
//!
//! A track belongs to one mask or window, and says where that goes in one file. Cut the clip, and
//! each piece has the mask with a track of its own, which can be corrected or made anew on that
//! piece alone; it is still a track of the same thing, as the number says. So a number stays with
//! a mask while its track is trimmed, slipped, tracked on or tracked again, and every piece that a
//! cut makes has it too.
//!
//! What only looks the same is another thing: a pasted or duplicated clip, a copy of a mask in its
//! clip, effects or a grade put on another clip, and a mask that is tracked after its track was
//! deleted get a new number. Clips that are pasted together stay each other's pieces.
//!
//! Numbers are given in one place, as part of every edit ([`settle`], in
//! [`crate::edit::commit`]), and by a paste ([`renew`]). They are of one sequence. Projects of
//! before there were any have none until their first edit: there the same measurements of the same
//! file are the same thing ([`Track::same_thing`]).

use std::borrow::Cow;
use std::collections::HashSet;
use std::sync::Arc;

use crate::follow::tracked;
use crate::schema::{Clip, Project};
use crate::track::{MAX_ID, Target, Track};

/// The tracks of a clip.
fn tracks(c: &Clip) -> impl Iterator<Item = (Target, &Track)> {
    // (Most clips have none, and this is asked of all in every edit.)
    let none = c.effects.is_none() && c.color.is_none();
    let all = if none { Vec::new() } else { tracked(c) };
    all.into_iter().filter_map(move |t| Some((t, t.of(c)?.track.as_ref()?)))
}

fn number(c: &mut Clip, target: Target, id: u64) {
    if let Some(t) = target.of_mut(c).and_then(|m| m.track.as_mut()) {
        t.id = Some(id);
    }
}

/// The numbers that are taken.
#[derive(Default)]
struct Numbers(HashSet<u64>);

impl Numbers {
    fn of<'a>(clips: impl Iterator<Item = &'a Clip>) -> Numbers {
        Numbers(clips.flat_map(tracks).filter_map(|(_, t)| t.id).collect())
    }

    fn fresh(&mut self) -> u64 {
        let last = self.0.iter().max().copied().unwrap_or(0);
        let next = if last < MAX_ID { last + 1 } else { (1..).find(|n| !self.0.contains(n)).unwrap_or(MAX_ID) };
        self.0.insert(next);
        next
    }
}

/// Which numbers the things have that these tracks are on. (Two masks of one clip may have been
/// measured alike: two things.)
#[derive(Default)]
struct Known(Vec<(Track, Vec<u64>)>);

impl Known {
    /// The number of the thing that `t` is on, none of the ones `not`.
    fn find(&self, t: &Track, not: &[u64]) -> Option<u64> {
        let of = self.0.iter().filter(|(k, _)| k.measured_as(t));
        of.flat_map(|(_, ids)| ids).find(|id| !not.contains(id)).copied()
    }

    fn add(&mut self, t: &Track, id: u64) {
        match self.0.iter_mut().find(|(k, _)| k.measured_as(t)) {
            Some((_, ids)) if ids.contains(&id) => {}
            Some((_, ids)) => ids.push(id),
            None => self.0.push((t.clone(), vec![id])),
        }
    }

    fn of<'a>(clips: impl Iterator<Item = &'a Clip>) -> Known {
        let mut known = Known::default();
        clips.flat_map(tracks).filter_map(|(_, t)| Some((t, t.id?))).for_each(|(t, id)| known.add(t, id));
        known
    }
}

/// Whether every track of `c` has a number, and no two the same.
fn whole(c: &Clip) -> bool {
    let mut seen = Vec::new();
    tracks(c).all(|(_, t)| t.id.is_some_and(|id| !seen.contains(&id) && (seen.push(id), true).1))
}

/// Numbers for the tracks without one (or with that of another track of their clip): the same for
/// the same measurements of the same file.
fn complete(clips: &[&Clip], numbers: &mut Numbers) -> Vec<(usize, Vec<(Target, u64)>)> {
    let mut known = Known::of(clips.iter().copied());
    let mut out = Vec::new();
    for (i, c) in clips.iter().enumerate().filter(|(_, c)| !whole(c)) {
        let (mut has, mut new) = (Vec::new(), Vec::new());
        for (target, t) in tracks(c) {
            match t.id.filter(|id| !has.contains(id)) {
                Some(id) => has.push(id),
                None => new.push((target, t)),
            }
        }
        let mut given = Vec::new();
        for (target, t) in new {
            let id = known.find(t, &has).unwrap_or_else(|| numbers.fresh());
            known.add(t, id);
            has.push(id);
            given.push((target, id));
        }
        out.push((i, given));
    }
    out
}

/// `p` with a number on every track.
pub(crate) fn numbered(p: &Project) -> Cow<'_, Project> {
    if p.clips.iter().all(|c| whole(c)) {
        return Cow::Borrowed(p);
    }
    let clips: Vec<&Clip> = p.clips.iter().map(|c| &**c).collect();
    let given = complete(&clips, &mut Numbers::of(clips.iter().copied()));
    let mut next = p.clone();
    for (i, given) in given {
        let mut c = next.clips.make_mut(i);
        given.into_iter().for_each(|(target, id)| number(&mut c, target, id));
    }
    Cow::Owned(next)
}

/// Clips about to be pasted into `p`: other things than those they are copies of, but pieces of
/// each other as they were.
pub(crate) fn renew(p: &Project, clips: &mut [Clip]) {
    if clips.iter().all(|c| tracks(c).next().is_none()) {
        return;
    }
    let mut numbers = Numbers::of(p.clips.iter().map(|c| &**c).chain(clips.iter()));
    let given = complete(&clips.iter().collect::<Vec<_>>(), &mut numbers);
    for (i, given) in given {
        given.into_iter().for_each(|(target, id)| number(&mut clips[i], target, id));
    }
    let mut new = std::collections::HashMap::new();
    for c in clips {
        let all: Vec<_> = tracks(c).filter_map(|(target, t)| Some((target, t.id?))).collect();
        for (target, id) in all {
            number(c, target, *new.entry(id).or_insert_with(|| numbers.fresh()));
        }
    }
}

/// Part of every edit: gives the tracks of `after` their numbers. `before` is [`numbered`].
pub(crate) fn settle(before: &Project, after: &mut Project) {
    let has = |c: &&Arc<Clip>| tracks(c).next().is_some();
    let same = |c: &Arc<Clip>| before.clips.find(&c.id).is_some_and(|b| Arc::ptr_eq(b, c));
    let changed: Vec<Arc<Clip>> = after.clips.iter().filter(has).filter(|c| !same(c)).cloned().collect();
    if changed.is_empty() {
        return;
    }
    let mut numbers = Numbers::of(before.clips.iter().chain(after.clips.iter()).map(|c| &**c));
    let mut known = None;
    for c in changed {
        let was: Option<Vec<(Target, &Track)>> = before.clips.find(&c.id).map(|b| tracks(b).collect());
        let old = |target: Target| was.iter().flatten().find(|(t, _)| *t == target).and_then(|(_, t)| t.id);
        let mut given: Vec<(Target, u64)> = Vec::new();
        // The tracks that say themselves what they are on, those in the place they had first.
        let all: Vec<_> = tracks(&c).collect();
        let named = |stays: bool| {
            all.iter().filter_map(|(t, k)| Some((*t, k.id?))).filter(move |(t, id)| (old(*t) == Some(*id)) == stays)
        };
        for (target, id) in named(true).chain(named(false)) {
            // (One that this clip did not have is a copy from another. A new clip is a piece.)
            let own = was.as_ref().is_none_or(|w| w.iter().any(|(_, t)| t.id == Some(id)));
            let free = given.iter().all(|(_, g)| *g != id);
            given.push((target, if own && free { id } else { numbers.fresh() }));
        }
        // The others: measured as before, or anew in the same place.
        for (target, track) in all.iter().filter(|(_, t)| t.id.is_none()) {
            let taken: Vec<u64> = given.iter().map(|(_, id)| *id).collect();
            let id = match &was {
                Some(was) => {
                    let alike = |k: &Track| k.measured_as(track) && k.id.is_some_and(|id| !taken.contains(&id));
                    let here = was.iter().find(|(t, k)| t == target && alike(k));
                    let kept = here.or_else(|| was.iter().find(|(_, k)| alike(k))).and_then(|(_, k)| k.id);
                    kept.or_else(|| old(*target)).filter(|id| !taken.contains(id))
                }
                None => known.get_or_insert_with(|| Known::of(before.clips.iter().map(|c| &**c))).find(track, &taken),
            };
            given.push((*target, id.unwrap_or_else(|| numbers.fresh())));
        }
        given.retain(|(target, id)| all.iter().any(|(t, k)| t == target && k.id != Some(*id)));
        if !given.is_empty()
            && let Some(i) = after.clips.position(&c.id)
        {
            let mut c = after.clips.make_mut(i);
            given.into_iter().for_each(|(target, id)| number(&mut c, target, id));
        }
    }
}
