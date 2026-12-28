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

use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_with::skip_serializing_none;

use crate::ids::ClipId;
use crate::js::{self, array, finite, get, has, plain_object, string};
use crate::schema::{Clip, ClipKind, Extra, Project};
use crate::track::{Target, Track};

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
        Some(t) if t.of(c).is_none() => Some("This mask or window is not there any more."),
        _ => None,
    }
}

/// After mask `n` of clip `id` was taken out of its list: what followed a later one names it by its
/// new place, and what followed that one follows nothing.
pub fn mask_removed(p: &mut Project, id: &str, n: usize) {
    let after = |f: &Follow| f.clip == *id && f.mask.is_some_and(|m| m >= n);
    let found: Vec<_> = p
        .clips
        .iter()
        .map(|c| (c.id.clone(), all_of(c).into_iter().filter(|(_, f)| after(f)).map(|(t, _)| t).collect::<Vec<_>>()))
        .filter(|(_, l)| !l.is_empty())
        .collect();
    for (id, list) in found {
        let Some(i) = p.clips.position(&id) else { continue };
        let mut c = p.clips.make_mut(i);
        for what in list {
            let f = get_of(&c, what).cloned().and_then(|mut f| {
                let m = f.mask?;
                f.mask = Some(m.checked_sub(1).filter(|_| m > n)?);
                Some(f)
            });
            set_of(&mut c, what, f);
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
