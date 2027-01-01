//! Where the camera of a clip was, frame by frame of its source ([`Camera`]), and what is put into
//! the scene it saw ([`Placed`]), so that it stays where it is.
//!
//! The reference application has none of this and leaves the fields alone.
//!
//! **It belongs to the source**, as a track does ([`crate::track`]): its frames are at the times of
//! the file's own, so splitting, trimming, reversing, retiming and copying a clip change nothing in
//! it. It says which file it was measured in, and has a name of its own ([`Camera::id`]): what is
//! placed names that, and so finds it on whatever piece of the clip is shown.
//!
//! **The scene.** x to the right, y down, z away; its size is free. It begins where the first frame's
//! camera was, turned as that was. Once a floor was chosen ([`set_floor`]) it is y = 0, up is −y, and
//! 0, 0, 0 is the point that was chosen as its middle.
//!
//! **In the file** the path is one text of digits as a track's is: for each frame its time, the
//! camera's turn (a quaternion, 1/1,000,000), its place (1/100,000 of a unit) and its focal length
//! (1/100,000 of the picture's width), each as its change. A frame takes about 25 letters.

use std::sync::Arc;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;
use serde_with::skip_serializing_none;

use crate::edit::checks::commit;
use crate::edit::ops::{Ctx, Outcome};
use crate::error::{Code, fail};
use crate::ids::ClipId;
use crate::js::{self, array, finite, get, has, plain_object, string};
use crate::schema::{Clip, ClipKind, Extra, Project};
use crate::space::{
    M3, V3, add, apply, back, cross, dot, least, of_quaternion, plane, product, quaternion, rotation_of, spread, sub,
    times, transposed, turned, unit,
};
use crate::time::Time;
use crate::track::{Numbers, micros, put, time_of};
use crate::valid::ValidProject;

/// Frames a camera has at most: two and a half minutes at 24 a second. (Longer ones drift, where points
/// are not seen for long.)
pub const MAX_FRAMES: usize = 3_600;
/// Points of the scene kept with it, at most.
pub const MAX_POINTS: usize = 500;
/// The longest name of a camera or of the file it was measured in.
const MAX_NAME: usize = 64;
/// How far anything may be from the middle of the scene, units.
pub const FAR: f64 = 1e6;
/// The sizes a thing may have, units.
pub const SIZES: (f64, f64) = (1e-4, 1e6);
/// The distance its points are at, in the middle: what gives a scene that has no size one.
pub const USUAL: f64 = 10.0;
const LATEST: i64 = 48 * 3600 * 1_000_000;
const TURN: f64 = 1e6;
const PLACE: f64 = 1e5;
const FOCAL: f64 = 1e5;
/// The most a lens bends, and the shortest and longest focal length, picture widths.
const BEND: f64 = 1.0;
const FOCALS: (f64, f64) = (0.05, 200.0);

/// How a clip's camera moved.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Camera {
    /// Its name: what is placed in its scene has it too.
    pub id: String,
    /// The file it was measured in ([`crate::track::Track::file`]).
    pub file: String,
    /// It only turns (a tripod): how far away things are is not known (absent: it moves).
    pub turns: Option<bool>,
    /// It zooms (absent: one focal length).
    pub zooms: Option<bool>,
    /// It moves, but one that only turns explains much of the pictures too: perhaps it stood on a tripod while
    /// something large went past (absent: that is not so, or the user said that it moved).
    pub tripod: Option<bool>,
    /// The pictures do not show how long its lens is (absent: they do, or it was given).
    pub lens: Option<Lens>,
    /// The picture's width over its height.
    pub aspect: f64,
    /// What the lens bends: a place `q` (picture widths from the middle) is at `q · (1 + bend · |q|²)`.
    pub bend: f64,
    /// How far off its points are seen on average, pixels of the file's picture.
    pub error: f64,
    /// The share of what was followed that fits, percent: the rest moved by itself.
    pub fits: f64,
    /// A floor was chosen: it is y = 0.
    pub floor: Option<bool>,
    /// Where it was, frame by frame.
    pub path: Path,
    /// Points of the scene.
    pub points: Points,
    /// Unknown fields.
    #[serde(flatten)]
    pub extra: Extra,
}

/// What the focal length of a camera goes by whose pictures do not show it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Lens {
    /// Nothing: longer and shorter ones explain them as well. How far away things are and how a floor
    /// lies goes by it.
    Unseen,
    /// The file's own word.
    File,
}

/// The camera at one frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Shot {
    /// The frame's time in the source, microseconds.
    pub time: i64,
    /// From the scene to the camera.
    pub turn: M3,
    /// Where it is.
    pub at: V3,
    /// Its focal length, picture widths.
    pub focal: f64,
}

/// A point of the scene.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Point {
    /// Where it is.
    pub at: V3,
    /// The first and last frame it was seen in: their times, microseconds.
    pub seen: (i64, i64),
}

/// What is kept as one text, shared by every copy of the clip.
macro_rules! packed {
    ($(#[$doc:meta])* $name:ident, $of:ty, $encode:ident, $decode:ident) => {
        $(#[$doc])*
        #[derive(Clone)]
        pub struct $name(Arc<(String, Vec<$of>)>);

        impl $name {
            /// These as the file has them (rounded to its steps), or why they cannot be kept.
            pub fn new(list: &[$of]) -> Result<$name, String> {
                $name::read($encode(list))
            }

            fn read(text: String) -> Result<$name, String> {
                let list = $decode(&text)?;
                Ok($name(Arc::new((text, list))))
            }

            /// All of them.
            pub fn list(&self) -> &[$of] {
                &self.0.1
            }
        }

        impl std::fmt::Debug for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                write!(f, "{} of them", self.0.1.len())
            }
        }

        impl PartialEq for $name {
            fn eq(&self, other: &$name) -> bool {
                Arc::ptr_eq(&self.0, &other.0) || self.0.0 == other.0.0
            }
        }

        impl Serialize for $name {
            fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                s.serialize_str(&self.0.0)
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(d: D) -> Result<$name, D::Error> {
                $name::read(String::deserialize(d)?).map_err(serde::de::Error::custom)
            }
        }
    };
}

packed!(
    /// A camera's frames, in the order of their times; at least one.
    Path,
    Shot,
    encode_path,
    decode_path
);
packed!(
    /// A scene's points.
    Points,
    Point,
    encode_points,
    decode_points
);

fn encode_path(list: &[Shot]) -> String {
    let mut out = String::with_capacity(list.len() * 25);
    let (mut before, mut step, mut last) = ([0i64; 9], 0i64, [1.0, 0.0, 0.0, 0.0]);
    for s in list {
        let mut q = quaternion(&s.turn);
        // (A turn has two: the one that goes on from the last.)
        if q.iter().zip(last).map(|(a, b)| a * b).sum::<f64>() < 0.0 {
            q = q.map(|v| -v);
        }
        last = q;
        let round = |v: f64, k: f64| (v * k).round() as i64;
        let now = [
            s.time,
            round(q[0], TURN),
            round(q[1], TURN),
            round(q[2], TURN),
            round(q[3], TURN),
            round(s.at[0], PLACE),
            round(s.at[1], PLACE),
            round(s.at[2], PLACE),
            round(s.focal, FOCAL),
        ];
        let by: [i64; 9] = std::array::from_fn(|i| now[i].wrapping_sub(before[i]));
        put(&mut out, by[0].wrapping_sub(step));
        by[1..].iter().for_each(|v| put(&mut out, *v));
        (before, step) = (now, by[0]);
    }
    out
}

fn decode_path(text: &str) -> Result<Vec<Shot>, String> {
    let bad = |what: &str| Err(format!("its path {what}"));
    let (mut list, mut before, mut step) = (Vec::new(), [0i64; 9], 0i64);
    let mut numbers = Numbers::of(text);
    while let Some(more) = numbers.next(true)? {
        if list.len() == MAX_FRAMES {
            return bad(&format!("has more than {MAX_FRAMES} frames"));
        }
        // (Numbers of 55 bits: these sums cannot overflow before a bound stops them.)
        step += more;
        let mut now = before;
        now[0] += step;
        for v in &mut now[1..] {
            *v += numbers.next(false)?.unwrap_or(0);
        }
        if !(list.is_empty() || now[0] > before[0]) {
            return bad("goes back in time");
        }
        let at = [now[5], now[6], now[7]].map(|v| v as f64 / PLACE);
        let focal = now[8] as f64 / FOCAL;
        let q = [now[1], now[2], now[3], now[4]].map(|v| v as f64 / TURN);
        if !(0..=LATEST).contains(&now[0])
            || at.iter().any(|v| v.abs() > FAR)
            || q.iter().any(|v| v.abs() > 1.001)
            || !(FOCALS.0..=FOCALS.1).contains(&focal)
        {
            return bad("goes too far");
        }
        let Some(turn) = of_quaternion(q) else { return bad("has a turn that is none") };
        list.push(Shot { time: now[0], turn, at, focal });
        before = now;
    }
    if list.is_empty() { bad("is empty") } else { Ok(list) }
}

fn encode_points(list: &[Point]) -> String {
    let mut out = String::with_capacity(list.len() * 24);
    for p in list {
        p.at.iter().for_each(|v| put(&mut out, (v * PLACE).round() as i64));
        put(&mut out, p.seen.0);
        put(&mut out, p.seen.1 - p.seen.0);
    }
    out
}

fn decode_points(text: &str) -> Result<Vec<Point>, String> {
    let mut list = Vec::new();
    let mut numbers = Numbers::of(text);
    while let Some(x) = numbers.next(true)? {
        if list.len() == MAX_POINTS {
            return Err(format!("it has more than {MAX_POINTS} points"));
        }
        let mut next = || numbers.next(false).map(Option::unwrap_or_default);
        let (y, z, from, lasts) = (next()?, next()?, next()?, next()?);
        let at = [x, y, z].map(|v| v as f64 / PLACE);
        if at.iter().any(|v| v.abs() > FAR) || !(0..=LATEST).contains(&from) || !(0..=LATEST).contains(&lasts) {
            return Err("one of its points is too far away".into());
        }
        list.push(Point { at, seen: (from, from + lasts) });
    }
    Ok(list)
}

/// A clip that is in the scene of a camera. Everything the clip does on the frame (its position,
/// size, rotation, crop, masks and effects) it does on a sheet the size of the frame; that stands in
/// the scene.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Placed {
    /// The camera it is seen by ([`Camera::id`]).
    pub camera: String,
    /// Where in the scene it is.
    pub position: V3,
    /// How the sheet is turned, degrees about x, y and z: about z first, then x, then y. 0, 0, 0
    /// faces a camera that looks along z; −90, 0, 0 lies on the floor.
    pub rotation: V3,
    /// How wide the sheet is, in the scene's units.
    pub size: f64,
    /// The point of the frame that is at `position`, fractions of its width and height.
    pub anchor: [f64; 2],
    /// Unknown fields.
    #[serde(flatten)]
    pub extra: Extra,
}

/// How a thing is put at a point.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stands {
    /// Turned to the camera.
    Faces,
    /// Upright on the floor, turned to the camera.
    Upright,
    /// Flat on the floor.
    Lies,
    /// On the surface that the points round it make.
    Surface,
}

impl Shot {
    /// Where the camera sees `x`, fractions of a picture `aspect` times as wide as high, and how far
    /// ahead it is (`None`: behind the camera).
    pub fn sees(&self, x: V3, bend: f64, aspect: f64) -> Option<([f64; 2], f64)> {
        let y = apply(&self.turn, sub(x, self.at));
        if y[2] <= 1e-6 {
            return None;
        }
        Some((through_lens([self.focal * y[0] / y[2], self.focal * y[1] / y[2]], bend, aspect), y[2]))
    }

    /// The direction in the scene of what is seen at `p`, fractions of the picture.
    pub fn ray(&self, p: [f64; 2], bend: f64, aspect: f64) -> V3 {
        let seen = [p[0] - 0.5, (p[1] - 0.5) / aspect];
        let r = seen[0].hypot(seen[1]);
        let mut q = r;
        for _ in 0..12 {
            q -= (q * (1.0 + bend * q * q) - r) / (1.0 + 3.0 * bend * q * q).max(0.1);
        }
        let k = if r > 1e-9 { (q / r).max(0.0) } else { 1.0 } / self.focal;
        unit(back(&self.turn, [seen[0] * k, seen[1] * k, 1.0]))
    }

    /// The way it looks.
    pub fn ahead(&self) -> V3 {
        self.turn[2]
    }
}

/// Where a lens that bends by `bend` shows what a straight one shows at `q` (picture widths from the
/// middle): fractions of a picture `aspect` times as wide as high. (A lens is known no farther out
/// than its picture goes: beyond that it goes on evenly.)
pub fn through_lens(q: [f64; 2], bend: f64, aspect: f64) -> [f64; 2] {
    let k = 1.0 + bend * (q[0] * q[0] + q[1] * q[1]).min(0.5);
    [0.5 + q[0] * k, 0.5 + q[1] * k * aspect]
}

impl Camera {
    /// Whether it goes somewhere.
    pub fn moves(&self) -> bool {
        self.turns != Some(true)
    }

    /// The camera of the frame shown at `time` of the source; before its first frame and after its
    /// last it stands where it was there. `before`: the frame before that time is meant.
    pub fn shot(&self, time: Time, before: bool) -> &Shot {
        let t = micros(time) + if before { -2 } else { 2 };
        let list = self.path.list();
        &list[list.partition_point(|s| s.time <= t).saturating_sub(1)]
    }

    /// The first and last time it was measured at.
    pub fn span(&self) -> (Time, Time) {
        let list = self.path.list();
        (time_of(list[0].time), time_of(list[list.len() - 1].time))
    }

    /// Whether the frame shown at `time` was measured.
    pub fn knows(&self, time: Time) -> bool {
        let [from, to] = self.known();
        (from..=to).contains(&micros(time))
    }

    /// The first and the last time at which it was, µs.
    fn known(&self) -> [i64; 2] {
        let list = self.path.list();
        let last = list.len() - 1;
        let frame = if last > 0 { (list[last].time - list[0].time) / last as i64 } else { 100_000 };
        [list[0].time - 2, list[last].time + frame * 3 / 2]
    }

    /// The same as times of the file.
    pub fn measured(&self) -> [Time; 2] {
        self.known().map(Time::from_micros_approx)
    }

    /// The points seen at `time`: which they are and where in the picture, fractions.
    pub fn seen(&self, time: Time) -> Vec<(usize, [f64; 2])> {
        let shot = self.shot(time, false);
        let t = micros(time) + 2;
        let of = |(i, p): (usize, &Point)| {
            let (at, _) = shot.sees(p.at, self.bend, self.aspect)?;
            ((p.seen.0..=p.seen.1 + 4).contains(&t) && at.iter().all(|v| (0.0..=1.0).contains(v))).then_some((i, at))
        };
        self.points.list().iter().enumerate().filter_map(of).collect()
    }

    /// The point seen nearest to `p` at `time` of all that are there then.
    pub fn nearest(&self, time: Time, p: [f64; 2]) -> Option<usize> {
        let far = |q: &[f64; 2]| (q[0] - p[0]).hypot((q[1] - p[1]) / self.aspect);
        self.seen(time).into_iter().min_by(|a, b| far(&a.1).total_cmp(&far(&b.1))).map(|s| s.0)
    }

    /// Puts a sheet where the picture shows `p` (fractions) at `time`: with `anchor` of the frame
    /// there, as wide as the picture is at that distance.
    pub fn place(&self, time: Time, p: [f64; 2], stands: Stands, anchor: [f64; 2]) -> Result<Placed, String> {
        let shot = self.shot(time, false);
        let ray = shot.ray(p, self.bend, self.aspect);
        let floor = matches!(stands, Stands::Upright | Stands::Lies);
        if floor && self.floor != Some(true) {
            return Err("Choose the floor first: three or more points that lie on it.".into());
        }
        let seen = self.seen(time);
        let far = |q: &[f64; 2]| (q[0] - p[0]).hypot((q[1] - p[1]) / self.aspect);
        let mut near: Vec<(f64, V3)> = seen.iter().map(|(i, q)| (far(q), self.points.list()[*i].at)).collect();
        near.sort_by(|a, b| a.0.total_cmp(&b.0));
        let meets = |(on, up): (V3, V3)| {
            let down = dot(ray, up);
            let t = dot(sub(on, shot.at), up) / down;
            (down.abs() > 1e-6 && t > 0.0 && t.is_finite() && t < FAR).then(|| add(shot.at, times(ray, t)))
        };
        let nearest = near.first().map(|(d, x)| (*d, *x));
        let ahead = |x: V3| add(shot.at, times(ray, dot(sub(x, shot.at), shot.ahead()) / dot(ray, shot.ahead())));
        let none = "No point of the scene is seen near there: click nearer to one, or go to another frame.";
        let (position, facing) = match stands {
            Stands::Lies | Stands::Upright => {
                let x = meets(([0.0; 3], [0.0, -1.0, 0.0]))
                    .ok_or("The floor is not seen there: click below the horizon.")?;
                (x, None)
            }
            Stands::Surface => {
                let close: Vec<V3> = near.iter().take(8).filter(|n| n.0 < 0.2).map(|n| n.1).collect();
                let (on, mut out) = plane(&close).filter(|_| close.len() >= 4).ok_or(none)?;
                if dot(out, ray) > 0.0 {
                    out = times(out, -1.0);
                }
                (meets((on, out)).ok_or(none)?, Some(out))
            }
            Stands::Faces => (ahead(nearest.filter(|n| n.0 < 0.2).ok_or(none)?.1), None),
        };
        let level = |v: V3| unit([v[0], 0.0, v[2]]);
        let away = sub(position, shot.at);
        // The sheet's own directions: right, down, and away from who reads it.
        let sides = |z: V3, down: V3| {
            let x = unit(cross(down, z));
            transposed(&[x, cross(z, x), z])
        };
        let down = shot.turn[1];
        let m = match (stands, facing) {
            (Stands::Lies, _) => {
                let ahead = level(away);
                transposed(&[unit(cross([0.0, 1.0, 0.0], ahead)), times(ahead, -1.0), [0.0, 1.0, 0.0]])
            }
            (Stands::Upright, _) => sides(level(away), [0.0, 1.0, 0.0]),
            (_, Some(out)) => {
                // (On a surface that is nearly level, down is towards the camera.)
                let z = times(out, -1.0);
                let down = if dot(z, down).abs() > 0.9 { times(shot.ahead(), -1.0) } else { down };
                sides(z, down)
            }
            _ => transposed(&shot.turn),
        };
        let size = dot(away, shot.ahead()).max(1e-3) / shot.focal;
        Ok(Placed {
            camera: self.id.clone(),
            position,
            rotation: rotation_of(&m),
            size: size.clamp(SIZES.0, SIZES.1),
            anchor,
            extra: Extra::default(),
        })
    }

    /// Where on its sheet's plane a placed thing is when the camera sees it at `p` (`None`: the plane is
    /// not seen there).
    pub fn on_plane(&self, shot: &Shot, placed: &Placed, p: [f64; 2]) -> Option<V3> {
        let away = transposed(&turned(placed.rotation))[2];
        let ray = shot.ray(p, self.bend, self.aspect);
        let t = dot(sub(placed.position, shot.at), away) / dot(ray, away);
        let x = add(shot.at, times(ray, t));
        (t.is_finite() && t > 0.0 && x.iter().all(|v| v.abs() <= FAR)).then_some(x)
    }

    /// The scene moved: `x` is at `by · (x − from)`.
    fn moved(&self, by: &M3, from: V3, id: String) -> Result<Camera, String> {
        let to = |x: V3| apply(by, sub(x, from));
        let back = transposed(by);
        let shot = |s: &Shot| Shot { turn: product(&s.turn, &back), at: to(s.at), ..*s };
        let point = |p: &Point| Point { at: to(p.at), ..*p };
        Ok(Camera {
            id,
            path: Path::new(&self.path.list().iter().map(shot).collect::<Vec<_>>())?,
            points: Points::new(&self.points.list().iter().map(point).collect::<Vec<_>>())?,
            ..self.clone()
        })
    }
}

impl Placed {
    /// It in a scene that was moved as [`Camera::moved`] does.
    fn moved(&self, by: &M3, from: V3, id: String) -> Placed {
        Placed {
            camera: id,
            position: apply(by, sub(self.position, from)),
            rotation: rotation_of(&product(by, &turned(self.rotation))),
            ..self.clone()
        }
    }

    /// Where the sheet, as wide as `aspect` times its height, is seen by a camera at `shot` with a
    /// straight lens: a map of the frame's fractions, in three rows, to picture widths from the middle
    /// (which [`through_lens`] takes to the picture's fractions); the third number it gives is how far
    /// ahead the place is, and above 0 before the camera. `None`: all of it is behind the camera.
    pub fn sheet(&self, shot: &Shot, aspect: f64) -> Option<M3> {
        let [ax, ay] = self.anchor;
        // The scene's place of the frame's (u, v): u · x + v · y + o.
        let along = transposed(&turned(self.rotation));
        let (x, y) = (times(along[0], self.size), times(along[1], self.size / aspect));
        let o = sub(sub(self.position, times(x, ax)), times(y, ay));
        let [x, y, o] = [apply(&shot.turn, x), apply(&shot.turn, y), apply(&shot.turn, sub(o, shot.at))];
        let farthest = o[2] + x[2].max(0.0) + y[2].max(0.0);
        let row = |r: usize, k: f64| [k * x[r], k * y[r], k * o[r]];
        (farthest > 1e-6).then(|| [row(0, shot.focal), row(1, shot.focal), row(2, 1.0)])
    }
}

/// The clip whose camera is `id` and that is shown at `time`; else the nearest in time. `on`: the clip that
/// stands in that scene, or is to.
pub fn footage<'a>(p: &'a Project, id: &str, on: Option<&Clip>, time: Time) -> Option<&'a Arc<Clip>> {
    footage_of(p, &pieces(p, id), on, time)
}

/// The clips whose camera is `id`: the shot may have been cut, or be there more than once.
pub fn pieces<'a>(p: &'a Project, id: &str) -> Vec<&'a Arc<Clip>> {
    p.clips.iter().filter(|c| c.camera.as_ref().is_some_and(|c| c.id == id)).collect()
}

/// [`footage`] among `pieces`: of those that are there one below what stands in it (one above, a detail in
/// a corner, would cover that), then one that is seen, then one that lies flat (a copy may be pinned to a
/// screen), then the topmost.
pub fn footage_of<'a>(p: &Project, pieces: &[&'a Arc<Clip>], on: Option<&Clip>, time: Time) -> Option<&'a Arc<Clip>> {
    let off = |c: &Clip| (c.start - time).max(time + Time::TICK - c.end()).max(Time::ZERO);
    let above = |c: &Clip| on.is_some_and(|on| c.track.index() > on.track.index());
    let unseen = |c: &Clip| !c.is_enabled() || p.track_hidden(&c.kind, c.track);
    let order = |c: &Clip| (off(c), above(c), unseen(c), bent(c), std::cmp::Reverse(c.track.index()));
    pieces.iter().copied().min_by_key(|c| order(c))
}

/// Whether a clip's picture is seen in perspective itself: what is placed in its scene cannot go
/// along with that.
pub fn bent(c: &Clip) -> bool {
    c.placed.is_some() || crate::pin::is_on(c)
}

/// The times (frames' own) at which something else may be true of the scene clip `c` is placed in, of
/// which these are the `pieces`: its first and last frame, and where one of them begins or ends.
fn moments(p: &Project, c: &Clip, pieces: &[&Arc<Clip>]) -> Vec<Time> {
    let last = p.frame_rate.frame();
    let ends = pieces.iter().filter(|f| f.start <= c.end() && c.start <= f.end());
    let ends = ends.flat_map(|f| [f.start - last, f.start, f.end() - last, f.end()]);
    let inside = ends.filter(|t| *t > c.start && *t < c.end() - last);
    let mut all: Vec<Time> = [c.start, (c.end() - last).max(c.start)].into_iter().chain(inside).collect();
    all.sort_unstable();
    all.dedup();
    all
}

/// Refuses an edit that itself pins the corners of footage something stands in the scene of, puts such
/// footage into a scene, or puts something into the scene of footage that is so. (Where one that was so
/// already comes under something by a cut, a paste or a longer clip, that is said and marked instead: nobody
/// is to be kept from cutting by a copy elsewhere.)
pub(crate) fn untangled(before: &Project, after: &Project) -> crate::error::Result<()> {
    if !after.clips.iter().any(|c| c.camera.is_some() && bent(c)) {
        return Ok(());
    }
    let made = |f: &Clip| before.clip(&f.id).is_some_and(|b| !bent(b));
    // (Most edits bend no footage: then only what they put into a scene is looked at.)
    let bends: Vec<&str> = after
        .clips
        .iter()
        .filter(|f| f.camera.is_some() && bent(f) && made(f))
        .filter_map(|f| Some(f.camera.as_ref()?.id.as_str()))
        .collect();
    let of = |c: &Arc<Clip>| {
        c.placed.as_ref()?;
        let was = before.clip(&c.id);
        let shows = |c: &Clip| c.placed.as_ref().is_some_and(|s| c.camera.as_ref().is_some_and(|k| k.id == s.camera));
        if shows(c) {
            let new = was.is_some_and(|b| !shows(b));
            return new.then_some("This clip shows that scene itself: it cannot stand in it.");
        }
        let put =
            was.is_some_and(|b| b.placed.is_none() || b.placed != c.placed && on_bent(before, b).next().is_none());
        if !put && !c.placed.as_ref().is_some_and(|s| bends.contains(&s.camera.as_str())) {
            return None;
        }
        let on = on_bent(after, c).find(|f| put || made(f))?;
        Some(match on.placed.is_some() {
            true => "A scene cannot stand in another scene.",
            false => {
                "Something stands in the scene of this footage, and would not go along when its corners are pinned. \
                 Take that out of the scene, or the corner pin off the footage."
            }
        })
    };
    after.clips.iter().find_map(of).map_or(Ok(()), |why| fail(Code::InvalidArgument, why))
}

/// The [`bent`] clips that clip `c` stands in the scene of, at one time or another.
fn on_bent<'a>(p: &'a Project, c: &'a Clip) -> impl Iterator<Item = &'a Arc<Clip>> {
    let mut pieces = c.placed.as_ref().map(|s| pieces(p, &s.camera)).unwrap_or_default();
    pieces.sort_by_key(|f| f.start);
    let (mut near, mut next) = (Vec::new(), 0);
    let shown = moments(p, c, &pieces).into_iter().filter_map(move |t| {
        // (There can be thousands of them. Of those that have ended only the last count from here on, and of
        // those that are still to come the first.)
        let begun = next + pieces[next..].partition_point(|f| f.start <= t);
        near.extend_from_slice(&pieces[next..begun]);
        next = begun;
        let last = near.iter().map(|f: &&Arc<Clip>| f.end()).max();
        near.retain(|f| f.end() > t || Some(f.end()) == last);
        let coming = pieces[next..].iter().take_while(|f| f.start == pieces[next].start);
        let all: Vec<_> = near.iter().chain(coming).copied().collect();
        footage_of(p, &all, Some(c), t)
    });
    shown.filter(|f| bent(f))
}

/// Makes the plane through `picks` (points of clip `id`'s camera) its floor, with `origin`, one of its
/// points, in the middle (else the middle of the picks). No picks: the floor stays as it is, and only
/// the middle moves. What is placed in the scene stays where it is seen.
pub fn set_floor(p: &ValidProject, id: &ClipId, picks: &[usize], origin: Option<usize>, ctx: Ctx) -> Outcome {
    let refuse = |why: &str| fail(Code::InvalidArgument, why);
    let Some(camera) = p.clip(id).and_then(|c| c.camera.as_ref()) else {
        return refuse("Track this clip's camera first.");
    };
    if !camera.moves() {
        return refuse(
            "This camera only turns: how far away things are cannot be seen, so no floor can be found. Put things into \
             the scene facing the camera instead.",
        );
    }
    let list = camera.points.list();
    let at = |i: &usize| list.get(*i).map(|p| p.at);
    let Some(on) = picks.iter().map(at).collect::<Option<Vec<V3>>>() else {
        return refuse(&format!("This camera has points 0 to {}.", list.len().saturating_sub(1)));
    };
    let has = camera.floor == Some(true);
    let from = match origin.map(|i| at(&i).ok_or(i)).transpose() {
        Ok(x) => x,
        Err(_) => return refuse("This camera has no such point."),
    };
    let (by, from) = match (on.is_empty(), from) {
        (true, Some(x)) => {
            ([[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]], if has { [x[0], 0.0, x[2]] } else { x })
        }
        _ => match on_floor(camera, &on, from) {
            Some(to) => to,
            None => return refuse("A floor needs three points or more that are not in a line."),
        },
    };
    let old = camera.id.clone();
    let mut camera = match camera.moved(&by, from, renamed(&old, &from, &by)) {
        Ok(c) => c,
        Err(e) => return refuse(&format!("This floor cannot be used: {e}.")),
    };
    camera.floor = (has || !on.is_empty()).then_some(true);
    let new = camera.id.clone();
    let camera = Arc::new(camera);
    let mut next = p.to_project();
    for i in 0..next.clips.len() {
        let c = &next.clips[i];
        let own = c.camera.as_ref().is_some_and(|c| c.id == old);
        let placed = c.placed.as_ref().filter(|s| s.camera == old).map(|s| s.moved(&by, from, new.clone()));
        if own || placed.is_some() {
            let mut c = next.clips.make_mut(i);
            if own {
                c.camera = Some(camera.clone());
            }
            if placed.is_some() {
                c.placed = placed;
            }
        }
    }
    commit(p, next, ctx)
}

/// How level a camera is mostly held, radians.
const HELD: f64 = 0.05;

/// The way a scene is turned, and its place that comes to the middle, for the plane through `on` to be
/// its floor with what is under `origin` in the middle (`None`: these are in a line).
fn on_floor(camera: &Camera, on: &[V3], origin: Option<V3>) -> Option<(M3, V3)> {
    let (middle, mut spread) = spread(on)?;
    let mut up = least(&spread)?;
    // A few points on rubble or a rug say little of how a floor leans to the side, and a camera is
    // mostly held level: the less they agree on a plane, the more its floor is level across the
    // picture. (Points that agree, and three, are taken at their word.)
    if on.len() > 3 {
        let off = on.iter().map(|x| dot(sub(*x, middle), up).powi(2)).sum::<f64>() / (on.len() - 3) as f64;
        let shots = camera.path.list();
        let by = off / (HELD * HELD * shots.len() as f64);
        for right in shots.iter().map(|s| s.turn[0]) {
            for r in 0..3 {
                spread[r] = add(spread[r], times(right, by * right[r]));
            }
        }
        up = least(&spread).unwrap_or(up);
    }
    let from = origin.map_or(middle, |x| sub(x, times(up, dot(sub(x, middle), up))));
    // Up is the side the camera is on.
    let first = &camera.path.list()[0];
    if dot(sub(first.at, middle), up) < 0.0 {
        up = times(up, -1.0);
    }
    let y = times(up, -1.0);
    let ahead = first.ahead();
    let ahead = if dot(ahead, y).abs() > 0.999 { times(first.turn[1], -1.0) } else { ahead };
    let z = unit(sub(ahead, times(y, dot(ahead, y))));
    Some(([cross(y, z), y, z], from))
}

/// Another name for a camera whose scene was moved: a copy of the old one is not taken for it.
fn renamed(id: &str, from: &V3, by: &M3) -> String {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    let numbers = from.iter().chain(by.iter().flatten()).flat_map(|v| v.to_bits().to_le_bytes());
    for b in id.bytes().chain(numbers) {
        h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
    }
    format!("{h:016x}")
}

/// Why clip `c` cannot be put into a scene.
pub fn why_not(p: &Project, c: &Clip) -> Option<&'static str> {
    if c.kind == ClipKind::Audio {
        Some("A sound has no place in a scene.")
    } else if p.media_of(c).is_some_and(|m| m.adjustment == Some(true)) {
        Some("An adjustment clip covers the whole frame: it has no place in a scene.")
    } else {
        None
    }
}

/// Checks a `camera` in a project file.
pub(crate) fn validate(camera: &Value) -> Result<(), String> {
    let bad = |m: String| Err(format!("Invalid camera: {m}"));
    if plain_object(Some(camera)).is_none() {
        return bad("not an object".into());
    }
    let name = |f: &str| string(get(camera, f)).is_some_and(|f| !f.is_empty() && f.len() <= MAX_NAME);
    if !name("id") || !name("file") {
        return bad("it needs a name, and the file it is of".into());
    }
    for flag in ["turns", "zooms", "tripod", "floor"] {
        if has(camera, flag) && js::boolean(get(camera, flag)).is_none() {
            return bad(format!("{flag} must be true or false"));
        }
    }
    if has(camera, "lens") && !string(get(camera, "lens")).is_some_and(|l| ["unseen", "file"].contains(&l)) {
        return bad("lens is unseen or file".into());
    }
    for (f, least, most) in
        [("aspect", 0.01, 100.0), ("bend", -BEND, BEND), ("error", 0.0, 1000.0), ("fits", 0.0, 100.0)]
    {
        if !finite(get(camera, f)).is_some_and(|v| (least..=most).contains(&v)) {
            return bad(format!("{f} is {least} to {most}"));
        }
    }
    let text = |f: &str| string(get(camera, f));
    let (Some(path), Some(points)) = (text("path"), text("points")) else {
        return bad("it needs a path and points".into());
    };
    decode_path(path).map(|_| ()).and_then(|()| decode_points(points).map(|_| ())).or_else(bad)
}

/// Checks a `placed` in a project file.
pub(crate) fn validate_placed(placed: &Value) -> Result<(), String> {
    let bad = |m: &str| Err(format!("Invalid placed: {m}"));
    if plain_object(Some(placed)).is_none() {
        return bad("not an object");
    }
    if !string(get(placed, "camera")).is_some_and(|c| !c.is_empty() && c.len() <= MAX_NAME) {
        return bad("it does not say which camera sees it");
    }
    let numbers = |f: &str, n: usize, most: f64| {
        let list = array(get(placed, f)).filter(|l| l.len() == n);
        list.is_some_and(|l| l.iter().all(|v| finite(Some(v)).is_some_and(|v| v.abs() <= most)))
    };
    if !numbers("position", 3, FAR) {
        return bad("position is three numbers, -1000000 to 1000000");
    }
    if !numbers("rotation", 3, 3600.0) {
        return bad("rotation is three numbers of degrees, -3600 to 3600");
    }
    if !numbers("anchor", 2, 10.0) {
        return bad("anchor is two numbers, fractions of the frame, -10 to 10");
    }
    if !finite(get(placed, "size")).is_some_and(|v| (SIZES.0..=SIZES.1).contains(&v)) {
        return bad("size is 0.0001 to 1000000");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What something stands in at each time is what it is when all of the scene's pieces are looked at
    /// each time.
    #[test]
    fn a_scene_is_gone_through_once() {
        let mut seed = 7u64;
        let mut below = |n: u64| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (seed >> 33) % n
        };
        let shot = |i: i64| Shot { time: i, turn: crate::space::turn([0.0; 3]), at: [0.0; 3], focal: 0.9 };
        let (path, points) = (Path::new(&[shot(0), shot(9)]).unwrap(), Points::new(&[]).unwrap());
        let camera = serde_json::json!({"id": "cafe", "file": "f", "aspect": 1.5, "bend": 0, "error": 0, "fits": 0,
            "path": path, "points": points});
        let placed = serde_json::json!({"camera": "cafe", "position": [0, 0, 5], "rotation": [0, 0, 0], "size": 1,
            "anchor": [0.5, 0.5]});
        let clip = |id: String, track: u64, start: u64, long: u64| {
            serde_json::json!({"id": id, "mediaId": null, "type": "video", "track": track + 1, "in": "0",
                "start": Time::from_secs(start as i64), "duration": Time::from_secs(long as i64 + 1)})
        };
        let mut seen = 0;
        for _ in 0..500 {
            let mut clips = Vec::new();
            for i in 0..1 + below(12) {
                let mut c = clip(format!("p{i}"), below(6), below(40), below(12));
                c["camera"] = camera.clone();
                if below(2) == 0 {
                    c["cornerPin"] = serde_json::json!({"x1": 5});
                }
                clips.push(c);
            }
            let mut c = clip("on".into(), below(6), below(40), below(30));
            c["placed"] = placed.clone();
            clips.push(c);
            let p = serde_json::json!({"schemaVersion": 2, "name": "P", "width": 16, "height": 9, "frameRate": "25", "media": [],
                "clips": clips});
            let p: Project = serde_json::from_value(p).unwrap();
            let on = p.clip("on").unwrap();
            let pieces = pieces(&p, "cafe");
            let each = moments(&p, on, &pieces).into_iter().filter_map(|t| footage_of(&p, &pieces, Some(on), t));
            // (Two at one place on one track are alike here.)
            let each: Vec<_> = each.filter(|f| bent(f)).map(|f| f.track).collect();
            assert_eq!(on_bent(&p, on).map(|f| f.track).collect::<Vec<_>>(), each);
            seen += each.len();
        }
        assert!(seen > 500, "{seen}");
    }
}
