//! Corner pin ([`Pin`]): the four corners of a clip's picture, each moved on its own, so that the
//! picture lies on a screen or a sign that is seen at an angle.
//!
//! A corner is said as how far it is from where it would be, percent of the picture's width and
//! height, so 0 is no change and the clip's position, size and rotation go on moving all of it. The
//! corners are numbered as they are seen, clockwise from the upper left. Each number can have
//! keyframes, named `pin.x1` to `pin.y4` ([`FIELDS`]).
//!
//! The reference application does not know it and leaves it alone.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_with::skip_serializing_none;

use crate::js::{self, array, finite, get, has, plain_object};
use crate::schema::{Clip, Extra, Keyframe};
use crate::space::{M3, inverse, product};
use crate::time::Time;

/// What its keyframes' names begin with.
pub const PREFIX: &str = "pin.";
/// Its numbers: across and down for each corner.
pub const FIELDS: [&str; 8] = ["x1", "y1", "x2", "y2", "x3", "y3", "x4", "y4"];
/// The keyframes that say where the surface was found that the corners go along with: 1 from there on,
/// 0 where it was not ([`stills`]), a half where the user put them. There are none if nothing was followed.
pub const FOUND: &str = "pin.found";
const BY_HAND: f64 = 0.5;
/// How far a corner may be moved, percent.
pub const MOST: f64 = 1000.0;
/// Keyframes of one of its numbers, at most: a tracked surface has one for each frame.
pub const MAX_KEYS: usize = 20_000;

/// The corners of a clip's picture.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Pin {
    /// The upper left corner, moved right and down.
    pub x1: Option<f64>,
    /// Down.
    pub y1: Option<f64>,
    /// The upper right one.
    pub x2: Option<f64>,
    /// Down.
    pub y2: Option<f64>,
    /// The lower right one.
    pub x3: Option<f64>,
    /// Down.
    pub y3: Option<f64>,
    /// The lower left one.
    pub x4: Option<f64>,
    /// Down.
    pub y4: Option<f64>,
    /// Switched on (absent: on).
    pub enabled: Option<bool>,
    /// Unknown fields.
    #[serde(flatten)]
    pub extra: Extra,
}

impl Pin {
    /// One of [`FIELDS`].
    pub fn field(&mut self, name: &str) -> Option<&mut Option<f64>> {
        Some(match name {
            "x1" => &mut self.x1,
            "y1" => &mut self.y1,
            "x2" => &mut self.x2,
            "y2" => &mut self.y2,
            "x3" => &mut self.x3,
            "y3" => &mut self.y3,
            "x4" => &mut self.x4,
            "y4" => &mut self.y4,
            _ => return None,
        })
    }

    /// All of [`FIELDS`], percent.
    pub fn values(&self) -> [f64; 8] {
        let c = self;
        [c.x1, c.y1, c.x2, c.y2, c.x3, c.y3, c.x4, c.y4].map(|v| v.unwrap_or(0.0))
    }
}

/// The keyframes' name of a field.
pub fn key(field: &str) -> String {
    format!("{PREFIX}{field}")
}

/// The field a keyframes' name is of.
pub fn parse_key(name: &str) -> Option<&'static str> {
    let field = name.strip_prefix(PREFIX)?;
    FIELDS.into_iter().find(|f| *f == field)
}

/// Whether a clip's corners have keyframes.
pub fn keyed(c: &Clip) -> bool {
    c.keyframes.as_ref().is_some_and(|k| k.iter().any(|(n, l)| parse_key(n).is_some() && !l.is_empty()))
}

/// Whether the corners of a clip are moved at all, and that is on.
pub fn is_on(c: &Clip) -> bool {
    let own = c.corner_pin.as_ref();
    own.is_none_or(|p| p.enabled != Some(false)) && (own.is_some_and(|p| p.values() != [0.0; 8]) || keyed(c))
}

/// The stretches of a clip's own time by whether the surface was found that its corners go along with:
/// from, to, and what [`FOUND`] says. (What a clip was made longer by at its beginning comes before the
/// first of them: nothing was found there.)
fn stretches(c: &Clip) -> Vec<(Time, Time, f64)> {
    let list = c.keyframes.as_ref().and_then(|k| k.get(FOUND)).map(Vec::as_slice).unwrap_or(&[]);
    let Some(first) = list.first() else { return Vec::new() };
    let to = |i: usize| list.get(i + 1).map_or(c.duration, |n| n.time.min(c.duration));
    let front = (Time::ZERO, first.time.min(c.duration), if first.value > 0.75 { 0.0 } else { first.value });
    let own = list.iter().enumerate().map(|(i, k)| (k.time.max(Time::ZERO), to(i), k.value));
    std::iter::once(front).chain(own).filter(|s| s.0 < s.1).collect()
}

/// [`FOUND`]'s keyframes for a part of a clip, from its `from` up to `to`: at the end of what was found
/// one says so, for when the clip is made longer again. (Its corners' keyframes are cut there too.)
pub(crate) fn found_window(list: &[Keyframe], from: Time, to: Time) -> Vec<Keyframe> {
    let mut out: Vec<Keyframe> = Vec::new();
    for k in list.iter().filter(|k| k.time < to) {
        let time = (k.time - from).max(Time::ZERO);
        if time == Time::ZERO {
            out.clear();
        }
        out.push(Keyframe { time, ..k.clone() });
    }
    let end = out.last().filter(|k| k.value > 0.75).map(|k| Keyframe { time: to - from, value: 0.0, ..k.clone() });
    out.extend(end);
    out
}

/// The times of a clip's corners' keyframes.
fn times(c: &Clip) -> impl Iterator<Item = Time> + '_ {
    let own = c.keyframes.iter().flatten().filter(|(n, _)| parse_key(n).is_some());
    own.flat_map(|(_, l)| l.iter().map(|k| k.time))
}

/// When corners that go along with a surface stand still, as it was not found there: from and to, in the
/// clip's own time. (Where the user gave them keyframes since, [`by_hand`], they do not.) `frame`: how
/// long one is.
pub fn stills(c: &Clip, frame: Time) -> Vec<(Time, Time)> {
    if !is_on(c) || !keyed(c) {
        return Vec::new();
    }
    let mut out: Vec<(Time, Time)> = Vec::new();
    for (from, to, _) in stretches(c).into_iter().filter(|s| s.2 < 0.25) {
        match out.last_mut() {
            Some(l) if l.1 >= from => l.1 = l.1.max(to),
            _ => out.push((from, to)),
        }
    }
    // (A clip need not begin and end on a frame.)
    out.retain(|s| (s.1 - s.0).as_secs_f64() > 0.9 * frame.as_secs_f64());
    out
}

/// The user put the corners somewhere at clip-local `local`: in that stretch they are as wanted.
pub fn by_hand(c: &mut Clip, local: Time) {
    let Some(found) = c.keyframes.as_mut().and_then(|k| k.get_mut(FOUND)) else { return };
    let Some(i) = found.iter().rposition(|k| k.time <= local) else {
        // (Before all of it: the clip was made longer there.)
        let first = found.first().filter(|k| k.value > 0.75).cloned();
        found.splice(0..0, first.map(|k| Keyframe { time: Time::ZERO, value: BY_HAND, ..k }));
        return;
    };
    if let Some(k) = found.get_mut(i).filter(|k| k.value < 0.25) {
        k.value = BY_HAND;
    }
}

/// The user took a keyframe of the corners away at clip-local `local`: a stretch in which they put none any
/// more is as it was before [`by_hand`].
pub fn taken(c: &mut Clip, local: Time) {
    let at = stretches(c).into_iter().find(|s| s.0 <= local && local < s.1 && s.2 == BY_HAND);
    let Some((from, to, _)) = at.filter(|s| !times(c).any(|t| s.0 <= t && t < s.1)) else { return };
    let Some(found) = c.keyframes.as_mut().and_then(|k| k.get_mut(FOUND)) else { return };
    found.iter_mut().filter(|k| k.time < to && k.time >= from).for_each(|k| k.value = 0.0);
}

/// Corners without keyframes go along with nothing: what was found is of no use to them.
pub fn settle(c: &mut Clip) {
    if !keyed(c)
        && let Some(k) = c.keyframes.as_mut()
    {
        k.shift_remove(FOUND);
        if k.is_empty() {
            c.keyframes = None;
        }
    }
}

/// Gives a clip's corners `keys`, which make them go along with a surface that was found from `from` up to
/// `to` (its own time), but for these `gaps`. Its other keyframes stay, and in a gap those the user put there
/// (not those of a surface that was found there before); how many times with one were replaced, but for `at`,
/// is what comes back.
pub fn go_along(
    c: &mut Clip,
    keys: Vec<(String, Vec<Keyframe>)>,
    (from, to): (Time, Time),
    gaps: &[(Time, Time)],
    at: Time,
    frame: Time,
) -> usize {
    let near = |a: Time, b: Time| (a - b).as_secs_f64().abs() < 0.5 * frame.as_secs_f64();
    let mut all = stretches(c);
    // (Before anything was followed, all of them are the user's.)
    let own = |t: Time| all.iter().find(|s| s.0 <= t && t < s.1).is_none_or(|s| s.2 < 0.75);
    let kept: Vec<Time> = times(c).filter(|t| own(*t) && gaps.iter().any(|g| g.0 <= *t && *t < g.1)).collect();
    let within = |t: Time| (from <= t || near(from, t)) && t < to && !near(to, t) && !kept.contains(&t);
    let mut old: Vec<Time> = times(c).filter(|t| within(*t) && !near(*t, at)).collect();
    old.sort_unstable();
    old.dedup();
    if all.is_empty() {
        let hand = |a: Time, b: Time| if times(c).any(|t| a <= t && t < b && !within(t)) { BY_HAND } else { 0.0 };
        all = vec![(Time::ZERO, from, hand(Time::ZERO, from)), (to, c.duration.max(to), hand(to, Time::MAX))];
    }
    let mut next: Vec<(Time, f64)> = Vec::new();
    let before = all.iter().filter(|s| s.0 < from && !near(s.0, from)).map(|s| (s.0, s.2));
    let after = all.iter().filter(|s| s.1 > to && !near(s.1, to)).map(|s| (s.0.max(to), s.2));
    let hand = |g: &(Time, Time)| if kept.iter().any(|t| g.0 <= *t && *t < g.1) { BY_HAND } else { 0.0 };
    let gaps = gaps.iter().flat_map(|g| [(g.0, hand(g)), (g.1, 1.0)]);
    for (time, value) in before.chain([(from, 1.0)]).chain(gaps).chain(after) {
        if next.last().is_none_or(|l| l.1 != value) {
            next.push((time, value));
        }
    }
    next[0].0 = Time::ZERO;
    // (Where a clip that is made longer will show more than was followed.)
    if next.last().is_some_and(|l| l.1 == 1.0) {
        next.push((to, 0.0));
    }
    let hold = |(time, value): (Time, f64)| Keyframe {
        time,
        value,
        interp: Some("hold".into()),
        in_handle: None,
        out_handle: None,
        ease: None,
        extra: Default::default(),
    };
    let map = c.keyframes.get_or_insert_with(Default::default);
    for (name, list) in keys {
        let own = map.entry(name).or_default();
        own.retain(|k| !within(k.time));
        own.extend(list);
        own.sort_by_key(|k| k.time);
    }
    map.insert(FOUND.into(), next.into_iter().map(hold).collect());
    old.len()
}

/// The corners of a picture that nothing moves, fractions of it.
pub const CORNERS: [[f64; 2]; 4] = [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];

/// Where values (percent) put the corners, fractions of the picture.
pub fn corners(values: &[f64; 8]) -> [[f64; 2]; 4] {
    std::array::from_fn(|i| [0, 1].map(|a| CORNERS[i][a] + values[2 * i + a] / 100.0))
}

/// The map (in three rows, the third over 0 where there is a picture) of a picture's fractions that
/// takes its corners to these. `None`: they are nearly in a line, or cross each other.
pub fn onto(q: &[[f64; 2]; 4]) -> Option<M3> {
    // Every three of them turn the same way round.
    let turn = |a: [f64; 2], b: [f64; 2], c: [f64; 2]| (b[0] - a[0]) * (c[1] - b[1]) - (b[1] - a[1]) * (c[0] - b[0]);
    let turns: [f64; 4] = std::array::from_fn(|i| turn(q[i], q[(i + 1) % 4], q[(i + 2) % 4]));
    let least = 1e-7;
    if !(turns.iter().all(|t| *t > least) || turns.iter().all(|t| *t < -least)) {
        return None;
    }
    let [a, b, c, d] = q;
    let s = [a[0] - b[0] + c[0] - d[0], a[1] - b[1] + c[1] - d[1]];
    let (p, r) = ([b[0] - c[0], b[1] - c[1]], [d[0] - c[0], d[1] - c[1]]);
    let by = p[0] * r[1] - r[0] * p[1];
    let g = (s[0] * r[1] - r[0] * s[1]) / by;
    let h = (p[0] * s[1] - s[0] * p[1]) / by;
    let row = |i: usize| [b[i] - a[i] + g * b[i], d[i] - a[i] + h * d[i], a[i]];
    let m = [row(0), row(1), [g, h, 1.0]];
    m.iter().flatten().all(|v| v.is_finite()).then_some(m)
}

/// The map between four places and four others.
pub fn between(from: &[[f64; 2]; 4], to: &[[f64; 2]; 4]) -> Option<M3> {
    Some(product(&onto(to)?, &inverse(&onto(from)?)?))
}

/// Checks a `cornerPin` in a project file, and its keyframes.
pub(crate) fn validate(pin: Option<&Value>, keyframes: Option<&Value>) -> Result<(), String> {
    let bad = |m: &str| Err(format!("Invalid corner pin: {m}"));
    if let Some(pin) = pin.filter(|p| !p.is_null()) {
        if plain_object(Some(pin)).is_none() {
            return bad("not an object");
        }
        for f in FIELDS {
            if has(pin, f) && !finite(get(pin, f)).is_some_and(|v| v.abs() <= MOST) {
                return bad(&format!("{f} is -{MOST} to {MOST} percent"));
            }
        }
        if has(pin, "enabled") && js::boolean(get(pin, "enabled")).is_none() {
            return bad("enabled must be true or false");
        }
    }
    let Some(object) = plain_object(keyframes) else { return Ok(()) };
    for (name, points) in object.iter().filter(|(n, _)| n.starts_with(PREFIX)) {
        let most = if name == FOUND { 1.0 } else { MOST };
        if parse_key(name).is_none() && name != FOUND {
            return bad(&format!("keyframes of {}", name.chars().take(40).collect::<String>()));
        }
        let list = array(Some(points)).map(Vec::as_slice).unwrap_or(&[]);
        if list.len() > MAX_KEYS {
            return bad(&format!("{name} has at most {MAX_KEYS} keyframes"));
        }
        if !list.iter().all(|p| {
            finite(get(p, "value")).is_some_and(|v| (if name == FOUND { 0.0 } else { -most }..=most).contains(&v))
        }) {
            return bad(&format!(
                "keyframes of {name} are at most {most}, from {}",
                if name == FOUND { 0.0 } else { -most }
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::space::apply;

    #[test]
    fn corners_go_where_they_are_put() {
        let q = [[0.1, -0.2], [0.9, 0.1], [1.2, 0.8], [-0.1, 1.1]];
        let m = onto(&q).unwrap();
        for (from, to) in CORNERS.iter().zip(q) {
            let [x, y, w] = apply(&m, [from[0], from[1], 1.0]);
            assert!(w > 0.0 && (x / w - to[0]).abs() < 1e-12 && (y / w - to[1]).abs() < 1e-12, "{from:?}");
        }
        let r = [[0.0, 0.0], [2.0, 0.1], [1.9, 1.5], [0.3, 1.0]];
        let m = between(&q, &r).unwrap();
        for (from, to) in q.iter().zip(r) {
            let [x, y, w] = apply(&m, [from[0], from[1], 1.0]);
            assert!((x / w - to[0]).abs() < 1e-9 && (y / w - to[1]).abs() < 1e-9, "{from:?}");
        }
        // Mirrored is one, crossed and in a line are none.
        assert!(onto(&[[1.0, 0.0], [0.0, 0.0], [0.0, 1.0], [1.0, 1.0]]).is_some());
        assert!(onto(&[[0.0, 0.0], [1.0, 1.0], [1.0, 0.0], [0.0, 1.0]]).is_none());
        assert!(onto(&[[0.0, 0.0], [1.0, 0.0], [2.0, 0.0], [0.0, 1.0]]).is_none());
        assert_eq!(corners(&[0.0; 8]), CORNERS);
    }
}
