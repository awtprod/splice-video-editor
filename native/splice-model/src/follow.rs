//! Following: a title, a picture or a mask that goes along with the thing another clip's track is
//! on ([`crate::track`]). The track stays where it was made, in the mask it moves; what follows
//! only names that mask. So it goes on following when the track is corrected, and when the clip
//! that has it is trimmed, slipped, retimed or put elsewhere in the frame.
//!
//! **What is followed** is the mask as it lies on the frame: where its middle is, how large it is
//! and how it is turned ([`Thing`]).
//!
//! **The offset is the follower's own place.** [`Follow::home`] is where the thing was when the
//! two were joined: there the follower is where the user put it, and elsewhere it is moved, scaled
//! and turned about the thing by what the thing did since ([`Moved`]). Its own position, size,
//! rotation and their keyframes stay as they are; to move it is to change its offset.
//!
//! The reference application has none and leaves the field alone.

use std::cell::OnceCell;
use std::collections::HashMap;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_with::skip_serializing_none;

use crate::ids::ClipId;
use crate::js::{self, array, finite, get, has, plain_object, string};
use crate::schema::{Clip, ClipKind, Extra, Project};
use crate::time::Time;
use crate::track::{Target, Track, footage};

/// What a clip or a mask goes along with.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Follow {
    /// The clip whose mask or window has the track.
    pub clip: ClipId,
    /// Which of its masks (their place in the list) ...
    pub mask: Option<usize>,
    /// ... or the window of which of its secondary corrections.
    pub window: Option<u8>,
    /// Where the thing was when they were joined: x and y (fractions of the frame's width and
    /// height), its size (of the frame's height) and rotation (degrees, clockwise).
    pub home: [f64; 4],
    /// It grows and shrinks with the thing (absent: no).
    pub scale: Option<bool>,
    /// It turns with it (absent: no).
    pub rotation: Option<bool>,
    /// Unknown fields.
    #[serde(flatten)]
    pub extra: Extra,
}

/// Where a tracked mask is on the frame, in the units of [`Follow::home`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Thing {
    /// Its middle.
    pub at: [f64; 2],
    /// How large it is.
    pub size: f64,
    /// How it is turned.
    pub turn: f64,
}

/// What a thing did since a follower was joined to it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Moved {
    /// Where it was, fractions of the frame.
    pub from: [f64; 2],
    /// Where it is.
    pub to: [f64; 2],
    /// How many times its size it has, if that is followed (else 1).
    pub scale: f64,
    /// How far it has turned, degrees clockwise, if that is followed (else 0).
    pub turn: f64,
}

/// The farthest a thing may be from the frame, in frames.
const FAR: f64 = 1e4;
/// The smallest and largest size, and the most degrees.
const SIZES: (f64, f64) = (1e-6, 1e6);
const TURNS: f64 = 1e6;

impl Follow {
    /// What it follows on its clip.
    pub fn target(&self) -> Target {
        self.window.map_or(Target::Mask(self.mask.unwrap_or(0)), Target::Window)
    }

    /// Following `target` of clip `clip`, joined where the thing is `home`.
    pub fn of(clip: ClipId, target: Target, home: Thing, scale: bool, rotation: bool) -> Follow {
        let (mask, window) = match target {
            Target::Mask(n) => (Some(n), None),
            Target::Window(id) => (None, Some(id)),
        };
        let mut f = Follow {
            clip,
            mask,
            window,
            home: [0.0; 4],
            scale: scale.then_some(true),
            rotation: rotation.then_some(true),
            extra: Extra::default(),
        };
        f.join(home);
        f
    }

    /// Joins them anew where the thing is `home`.
    pub fn join(&mut self, home: Thing) {
        let near = |v: f64, far: f64| if v.is_finite() { v.clamp(-far, far) } else { 0.0 };
        let size = if home.size.is_finite() { home.size.clamp(SIZES.0, SIZES.1) } else { 1.0 };
        self.home = [near(home.at[0], FAR), near(home.at[1], FAR), size, near(home.turn, TURNS)];
    }

    /// What the thing, now `now`, did since they were joined, as far as it is followed.
    pub fn moved(&self, now: &Thing) -> Moved {
        let [x, y, size, turn] = self.home;
        Moved {
            from: [x, y],
            to: now.at,
            scale: if self.scale == Some(true) { now.size / size.max(SIZES.0) } else { 1.0 },
            turn: if self.rotation == Some(true) { now.turn - turn } else { 0.0 },
        }
    }
}

impl Moved {
    /// Where a point that goes along is, in a frame `aspect` times as wide as high.
    pub fn map(&self, p: [f64; 2], aspect: f64) -> [f64; 2] {
        let (sin, cos) = self.turn.to_radians().sin_cos();
        let (x, y) = ((p[0] - self.from[0]) * aspect, p[1] - self.from[1]);
        let s = self.scale;
        [self.to[0] + s * (cos * x - sin * y) / aspect, self.to[1] + s * (sin * x + cos * y)]
    }

    /// A way on the frame, taken back to what it is for the follower's own place.
    pub fn undone(&self, by: [f64; 2], aspect: f64) -> [f64; 2] {
        let (sin, cos) = (-self.turn).to_radians().sin_cos();
        let (x, y, s) = (by[0] * aspect, by[1], self.scale.max(SIZES.0));
        [(cos * x - sin * y) / s / aspect, (sin * x + cos * y) / s]
    }
}

/// The track of what `f` follows, on the clip it names (`None`: the clip, its mask or the track
/// is gone).
pub fn track_of<'a>(p: &'a Project, f: &Follow) -> Option<&'a Track> {
    f.target().of(p.clip(&f.clip)?)?.track.as_ref()
}

/// Everything on `c` that has a track.
pub fn tracked(c: &Clip) -> Vec<Target> {
    let masks = c.effects.as_ref().and_then(|e| e.masks.as_ref()).map_or(0, Vec::len);
    let windows = crate::secondary::list(c).iter().map(|s| Target::Window(s.id));
    let all = (0..masks).map(Target::Mask).chain(windows);
    all.filter(|t| t.of(c).is_some_and(|m| m.track.is_some())).collect()
}

/// What follows something: clip `id` itself (`None`), or one of its masks or windows.
pub fn get_of(c: &Clip, what: Option<Target>) -> Option<&Follow> {
    match what {
        None => c.follow.as_ref(),
        Some(t) => t.of(c)?.follow.as_ref(),
    }
}

/// Makes it follow something, or nothing; a mask that follows another clip's track has none itself.
pub fn set_of(c: &mut Clip, what: Option<Target>, follow: Option<Follow>) {
    match what {
        None => c.follow = follow,
        Some(t) => {
            if let Some(m) = t.of_mut(c) {
                if follow.is_some() {
                    m.track = None;
                }
                m.follow = follow;
            }
        }
    }
}

/// All that a clip has that follows something.
pub fn all_of(c: &Clip) -> Vec<(Option<Target>, &Follow)> {
    let masks = c.effects.as_ref().and_then(|e| e.masks.as_ref()).map_or(0, Vec::len);
    let windows = crate::secondary::list(c).iter().map(|s| Target::Window(s.id));
    let targets = (0..masks).map(Target::Mask).chain(windows).map(Some);
    std::iter::once(None).chain(targets).filter_map(|t| Some((t, get_of(c, t)?))).collect()
}

/// Why clip `c` (`what`: its mask or window) cannot follow anything.
pub fn why_not(p: &Project, c: &Clip, what: Option<Target>) -> Option<&'static str> {
    let adjustment = p.media_of(c).is_some_and(|m| m.adjustment == Some(true));
    match what {
        _ if c.kind == ClipKind::Audio => Some("A sound has no place to follow with."),
        None if adjustment => {
            Some("An adjustment clip covers the whole frame: give it a mask, and let the mask follow.")
        }
        Some(t) => match t.of(c) {
            None => Some("This mask or window is not there any more."),
            Some(m) if m.is_map() => Some(
                "A depth or subject mask is where the picture says: it has no place of its own that could follow \
                 something.",
            ),
            Some(_) => None,
        },
        None => None,
    }
}

/// Whether anything of a clip follows something.
pub fn any(c: &Clip) -> bool {
    let mask = |m: &crate::schema::Mask| m.follow.is_some();
    c.follow.is_some()
        || c.effects.as_ref().and_then(|e| e.masks.as_ref()).is_some_and(|l| l.iter().any(mask))
        || crate::secondary::list(c).iter().any(|s| s.window.as_ref().is_some_and(mask))
}

/// Whether what clip `to` follows, and so on, comes back to clip `id`: then nothing of `id` can
/// follow `to`, as it would follow itself.
pub fn comes_back(p: &Project, id: &ClipId, to: &ClipId) -> bool {
    let mut seen = std::collections::HashSet::new();
    let mut at = Some(to);
    while let Some(c) = at.filter(|c| seen.insert(*c)) {
        if c == id {
            return true;
        }
        at = p.clip(c).and_then(|c| c.follow.as_ref()).map(|f| &f.clip);
    }
    false
}

/// Names what `c` follows as `to` has it; what is not known there is followed no more. Whether
/// something was.
pub(crate) fn rename(c: &mut Clip, to: impl Fn(&ClipId) -> Option<ClipId>) -> bool {
    let all: Vec<_> = all_of(c).into_iter().map(|(what, f)| (what, f.clone())).collect();
    let mut let_go = false;
    for (what, f) in all {
        let next = to(&f.clip).map(|clip| Follow { clip, ..f });
        let_go |= next.is_none();
        set_of(c, what, next);
    }
    let_go
}

/// What is left, in some clips, of ones that are gone. (Many may have followed one of those: what is the
/// same for all of them is worked out once.)
struct Left<'a> {
    /// The clips that are there.
    clips: &'a [Arc<Clip>],
    /// The place of the clip that each of them follows, if that is to be asked.
    leads: Vec<Option<usize>>,
    /// Their pieces of a thing on a clip that is gone, each with the mask that has the track.
    pieces: HashMap<(ClipId, Target), Vec<(usize, Target)>>,
    /// The file that each of them shows, once it has been looked up.
    files: Vec<OnceCell<Option<String>>>,
}

impl<'a> Left<'a> {
    fn new(clips: &'a [Arc<Clip>]) -> Left<'a> {
        Left {
            clips,
            leads: vec![None; clips.len()],
            pieces: HashMap::new(),
            files: vec![Default::default(); clips.len()],
        }
    }

    /// Another piece of clip `was` of `p`, which is gone, for what `f` says of clip `i`: one (of `now`)
    /// that is on the timeline with it at some time, and does not follow it itself; of several the one that
    /// is there longest; and the mask of it that has the track.
    fn piece_of(
        &mut self,
        (p, was): (&Project, &Clip),
        f: &Follow,
        now: &Project,
        i: usize,
    ) -> Option<(ClipId, Target)> {
        let (clips, leads, target, files) = (self.clips, &self.leads, f.target(), &self.files);
        let pieces = self.pieces.entry((was.id.clone(), target)).or_insert_with(|| {
            let others = clips.iter().enumerate().filter(|(_, c)| c.id != was.id);
            let file = footage(p, was);
            let same_file = |k: usize| file.is_some() && *files[k].get_or_init(|| footage(now, &clips[k])) == file;
            others.filter_map(|(k, c)| Some((k, piece_if(was, target, c, || same_file(k))?))).collect()
        });
        let own = &clips[i];
        let together = |c: &Clip| c.end().min(own.end()) - c.start.max(own.start);
        let mut known = vec![None; leads.len()];
        pieces
            .iter()
            .filter(|(k, _)| *k != i && together(&clips[*k]) > Time::ZERO && !leads_to(leads, *k, i, &mut known))
            .min_by_key(|(k, _)| (std::cmp::Reverse(together(&clips[*k])), clips[*k].start))
            .map(|(k, target)| (clips[*k].id.clone(), *target))
    }
}

/// Whether what `k` follows, and so on, comes to `to`; `known`: of which that is known already.
fn leads_to(leads: &[Option<usize>], k: usize, to: usize, known: &mut [Option<bool>]) -> bool {
    let (mut at, mut way) = (Some(k), Vec::new());
    let found = loop {
        match at {
            Some(k) if k == to => break true,
            Some(k) => match known[k] {
                Some(found) => break found,
                None => {
                    // (Going round among others it does not come there.)
                    known[k] = Some(false);
                    way.push(k);
                    at = leads[k];
                }
            },
            None => break false,
        }
    };
    if found {
        way.into_iter().for_each(|k| known[k] = Some(true));
    }
    found
}

/// If `c` is a piece of what clip `was` is or was (each with its project): the mask or window of `c`
/// whose track is on the thing that `target` of `was` is on. It shows the same file too: another
/// camera of a multicam clip is no piece, a clip that was let go of its subclip is one.
pub fn piece((p, was): (&Project, &Clip), target: Target, (now, c): (&Project, &Clip)) -> Option<Target> {
    piece_if(was, target, c, || footage(p, was).is_some_and(|f| footage(now, c) == Some(f)))
}

/// The same, where it is known otherwise whether both show `one_file`.
fn piece_if(was: &Clip, target: Target, c: &Clip, one_file: impl FnOnce() -> bool) -> Option<Target> {
    let thing = target.of(was)?.track.as_ref()?;
    let same = |t: &Target| t.of(c).and_then(|m| m.track.as_ref()).is_some_and(|t| t.same_thing(thing));
    let found = Some(target).filter(same).or_else(|| tracked(c).into_iter().find(same))?;
    (was.media_id == c.media_id && was.multicam_angle == c.multicam_angle || one_file()).then_some(found)
}

/// Before `clips` of `p` are copied: what follows a clip that is not among them, while another piece
/// of that is, follows that one.
pub(crate) fn to_copied(p: &Project, clips: &mut [Arc<Clip>]) {
    if !clips.iter().any(|c| any(c)) {
        return;
    }
    let set = clips.to_vec();
    let mut left = Left::new(&set);
    for (i, c) in clips.iter_mut().enumerate().filter(|(_, c)| any(c)) {
        let all: Vec<_> = all_of(c).into_iter().map(|(what, f)| (what, f.clone())).collect();
        for (what, f) in all.into_iter().filter(|(_, f)| set.iter().all(|c| c.id != f.clip)) {
            if let Some((clip, t)) = p.clip(&f.clip).and_then(|was| left.piece_of((p, was), &f, p, i)) {
                set_of(Arc::make_mut(c), what, Some(at(&Follow { clip, ..f }, t)));
            }
        }
    }
}

/// Where the mask or window `target` of clip `was` is on the clip as it is `now`: the one with its
/// track, wherever it is in the list; else the same mask in the same place, whose track was made
/// anew or taken off (`replaced`: not then, as the list is another clip's). `None`: it is gone.
fn now_at(was: &Clip, now: &Clip, target: Target, replaced: bool) -> Option<Target> {
    let of = |c, t: Target| t.of(c);
    let Some(old) = of(was, target) else { return Some(target) };
    let same = |t: &Target| match (&old.track, of(now, *t)) {
        (Some(a), Some(m)) => m.track.as_ref().is_some_and(|b| a.same_thing(b)),
        (None, Some(m)) => m == old,
        _ => false,
    };
    let count = |c: &Clip| c.effects.as_ref().and_then(|e| e.masks.as_ref()).map_or(0, Vec::len);
    let others: Vec<Target> = match target {
        Target::Mask(_) => (0..count(now)).map(Target::Mask).collect(),
        Target::Window(_) => Vec::new(),
    };
    if let Some(t) = std::iter::once(target).chain(others).find(same) {
        return Some(t);
    }
    let bare = |m: &crate::schema::Mask| crate::schema::Mask { track: None, follow: None, ..m.clone() };
    let fewer = matches!(target, Target::Mask(_)) && count(now) < count(was);
    let there = of(now, target).is_some_and(|m| old.track.is_none() || bare(m) == bare(old));
    (there && !fewer && !replaced).then_some(target)
}

/// The masks and windows of clip `id` were replaced by another clip's: what followed one of the old
/// ones goes on with it where it still is, and follows nothing where it is not.
pub(crate) fn replaced(before: &Project, after: &mut Project, id: &ClipId) {
    let (Some(was), Some(now)) = (before.clips.find(id).cloned(), after.clips.find(id).cloned()) else { return };
    let ids: Vec<ClipId> = after.clips.iter().filter(|c| any(c)).map(|c| c.id.clone()).collect();
    for follower in ids {
        change(after, &follower, |f| {
            if f.clip != *id { Some(f.clone()) } else { Some(at(f, now_at(&was, &now, f.target(), true)?)) }
        });
    }
}

fn at(f: &Follow, target: Target) -> Follow {
    let (mask, window) = match target {
        Target::Mask(n) => (Some(n), None),
        Target::Window(id) => (None, Some(id)),
    };
    Follow { mask, window, ..f.clone() }
}

/// Puts what `to` makes of it in place of everything clip `id` follows.
fn change(p: &mut Project, id: &ClipId, to: impl Fn(&Follow) -> Option<Follow>) {
    let Some(i) = p.clips.position(id) else { return };
    let Some(c) = p.clips.get(i) else { return };
    let changes: Vec<_> =
        all_of(c).into_iter().map(|(what, f)| (what, to(f), f)).filter(|(_, n, f)| n.as_ref() != Some(f)).collect();
    let changes: Vec<_> = changes.into_iter().map(|(what, n, _)| (what, n)).collect();
    if changes.is_empty() {
        return;
    }
    let mut c = p.clips.make_mut(i);
    changes.into_iter().for_each(|(what, n)| set_of(&mut c, what, n));
}

/// Part of every edit ([`crate::edit::commit`]), so that one undo takes it back: what follows a clip
/// that is gone goes on with the piece of it that is left ([`piece_of`]), and what follows a mask
/// goes along with that mask's place in its list. With no such piece it stays as it is, and is said
/// to have lost it; with no such mask it follows nothing, as another mask may come in that place.
///
/// What the edit itself made follow something is as the edit has it.
pub(crate) fn settle(before: &Project, after: &mut Project) {
    let before = &*crate::identity::numbered(before);
    crate::identity::settle(before, after);
    if !after.clips.iter().any(|c| any(c)) {
        return;
    }
    let clips = after.clips.to_vec();
    let mut left: Option<Left> = None;
    for (i, own) in clips.iter().enumerate().filter(|(_, c)| any(c)) {
        let id = &own.id;
        let earlier = before.clips.find(id);
        let as_before = |f: &Follow| earlier.is_none_or(|c| all_of(c).iter().any(|(_, g)| *g == f));
        let mut next: Vec<(Follow, Option<Follow>)> = Vec::new();
        for (_, f) in all_of(own).into_iter().filter(|(_, f)| as_before(f)) {
            let Some(was) = before.clips.find(&f.clip).cloned() else { continue };
            let new = match after.clips.find(&f.clip).cloned() {
                Some(now) if Arc::ptr_eq(&now, &was) => continue,
                Some(now) => now_at(&was, &now, f.target(), false).map(|t| at(f, t)),
                None => {
                    let left = left.get_or_insert_with(|| Left {
                        leads: after.clips.iter().map(|c| after.clips.position(&c.follow.as_ref()?.clip)).collect(),
                        ..Left::new(&clips)
                    });
                    match left.piece_of((before, &was), f, after, i) {
                        Some((clip, t)) => Some(at(&Follow { clip, ..f.clone() }, t)),
                        None => continue,
                    }
                }
            };
            next.push((f.clone(), new));
        }
        if !next.is_empty() {
            change(after, id, |f| next.iter().find(|(g, _)| g == f).map_or(Some(f.clone()), |(_, n)| n.clone()));
            if let Some(left) = &mut left {
                left.leads[i] = after.clips[i].follow.as_ref().and_then(|f| after.clips.position(&f.clip));
            }
        }
    }
}

/// Checks a `follow` in a project file.
pub(crate) fn validate(follow: &Value, what: &str) -> Result<(), String> {
    let bad = |m: &str| Err(format!("Invalid {what}follow: {m}"));
    if plain_object(Some(follow)).is_none() {
        return bad("not an object");
    }
    if !string(get(follow, "clip")).is_some_and(|c| !c.is_empty()) {
        return bad("it does not say which clip it follows");
    }
    let whole = |f: &str, most: u64| get(follow, f).map(|v| v.as_u64().is_some_and(|v| v <= most));
    match (whole("mask", 1000), whole("window", 255)) {
        (Some(true), None) | (None, Some(true)) => {}
        _ => return bad("it follows one mask or one window of its clip"),
    }
    let home = array(get(follow, "home")).filter(|l| l.len() == 4);
    let home = home.and_then(|l| l.iter().map(|v| finite(Some(v))).collect::<Option<Vec<f64>>>());
    let fits = |h: &Vec<f64>| {
        h[0].abs() <= FAR && h[1].abs() <= FAR && (SIZES.0..=SIZES.1).contains(&h[2]) && h[3].abs() <= TURNS
    };
    if !home.as_ref().is_some_and(fits) {
        return bad("home is a place, a size above 0 and a rotation");
    }
    for flag in ["scale", "rotation"] {
        if has(follow, flag) && js::boolean(get(follow, flag)).is_none() {
            return bad(&format!("{flag} must be true or false"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_follows_keeps_its_offset_and_grows_and_turns_about_the_thing() {
        let home = Thing { at: [0.4, 0.5], size: 0.2, turn: 10.0 };
        let mut f = Follow::of("c".into(), Target::Mask(0), home, false, false);
        let aspect = 16.0 / 9.0;
        let near =
            |a: [f64; 2], b: [f64; 2]| assert!((a[0] - b[0]).abs() < 1e-9 && (a[1] - b[1]).abs() < 1e-9, "{a:?} {b:?}");
        near(f.moved(&home).map([0.4, 0.3], aspect), [0.4, 0.3]);
        let now = Thing { at: [0.6, 0.7], size: 0.4, turn: 100.0 };
        near(f.moved(&now).map([0.4, 0.3], aspect), [0.6, 0.5]);
        // Twice as large and a quarter turn on: what was above is twice as far to the right.
        (f.scale, f.rotation) = (Some(true), Some(true));
        let moved = f.moved(&now);
        near(moved.map([0.4, 0.3], aspect), [0.6 + 0.4 / aspect, 0.7]);
        // A drag to the right on the frame is, for the follower itself, one upwards and half as far.
        near(moved.undone([0.1 / aspect, 0.0], aspect), [0.0, -0.05]);
    }
}
