//! A flat thing followed through a film: a screen, a sign, a wall. Between two pictures of a plane
//! everything on it moves by one map of three rows.
//!
//! From one frame to the next that map comes from the points that [`crate::camera_points`] follows.
//! Then it is put right by small pictures of the plane that were taken where the four corners were set
//! ([`Mark`]), each looked for where it has to be and bent as it has to be: so nothing adds up over the
//! frames, and what was covered for a while is found again. New ones are taken where the first ones
//! have gone.
//!
//! What is not on the plane (somebody who walks past, a reflection) fits no such map. A frame that
//! shows too little of the plane to say where its corners are has none; after a few of those it ends.

use std::collections::{HashMap, HashSet};

use splice_model::pin::{between, onto};
use splice_model::space::{M3, ONE, apply, inverse, product};

use crate::camera_math::{Chance, solve};
use crate::camera_points::{Follower, Spot};
use crate::tracker::{Luma, Patch, each};

/// Points followed at once.
const POINTS: usize = 160;
/// Points to begin with, and to go on with, at least.
const FIRST: usize = 14;
const LEAST: usize = 8;
/// How far off a point may be to be on the plane, pixels; and from where on it is let go of.
const FITS: f64 = 1.5;
const GONE: f64 = 4.0;
/// The share of the marks found that are on the plane, at least.
const SHARE: f64 = 0.5;
/// How alike a mark has to be, and how near to where it has to be, pixels.
const ALIKE: f32 = 0.75;
const NEAR: f64 = 5.0;
/// Below how many found new marks are taken, and how many there are at most.
const SOME: usize = 60;
const MARKS: usize = 480;
/// Frames a point has gone with the plane to become a mark.
const PROVEN: usize = 6;
/// Frames one after the other that may not show enough of it.
const UNSURE: usize = 12;
/// How uncertain a corner may be, pixels.
const LOOSE: f64 = 1.5;
/// How far the corners may be from the marks ([`reach`]): where less is seen of it, the marks say
/// little of the far corners, and soon there are some on what is before it.
const REACH: f64 = 50.0;
/// The share of the marks round one that have to be found too for it to be on the plane, not by chance.
const AMONG: f64 = 0.4;
/// How much larger than between the corners the part is that points are taken from: the edge itself
/// is the best thing to hold on to; and for a plain surface, whose frame is.
const ROUND: f64 = 1.06;
const FRAME: f64 = 1.4;

/// Why it ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Lost {
    /// Too little to hold on to, at the first picture.
    Plain,
    /// Too few points are left, or they say too little of the corners.
    Few,
}

/// A small picture of the plane.
struct Mark {
    /// Where it is on the first picture.
    home: [f64; 2],
    /// Where it was when it was taken, and the map then.
    at: [f64; 2],
    then: M3,
    patch: Box<Patch>,
}

pub(crate) struct Plane {
    follower: Follower,
    /// The corners in the first picture, its pixels.
    quad: [[f64; 2]; 4],
    round: f64,
    marks: Vec<Mark>,
    /// Where each point was on the first picture when it was first seen, while that was sure.
    home: HashMap<usize, [f64; 2]>,
    /// From the first picture to the last one; and to the last that was sure.
    map: M3,
    sure: M3,
    unsure: usize,
    /// How far off the marks on it are (root mean square), pixels.
    pub error: f64,
}

fn on(m: &M3, p: [f64; 2]) -> Option<[f64; 2]> {
    let [x, y, w] = apply(m, [p[0], p[1], 1.0]);
    (w > 1e-9).then(|| [x / w, y / w])
}

fn off(m: &M3, (from, to): &([f64; 2], [f64; 2])) -> f64 {
    on(m, *from).map_or(f64::MAX, |q| (q[0] - to[0]).hypot(q[1] - to[1]))
}

/// `q` made larger about its middle.
fn grown(q: &[[f64; 2]; 4], by: f64) -> [[f64; 2]; 4] {
    let middle = [0, 1].map(|a| q.iter().map(|p| p[a]).sum::<f64>() / 4.0);
    q.map(|p| [0, 1].map(|a| middle[a] + by * (p[a] - middle[a])))
}

fn inside(q: &[[f64; 2]; 4], p: [f64; 2]) -> bool {
    let side = |i: usize| {
        let (a, b) = (q[i], q[(i + 1) % 4]);
        (b[0] - a[0]) * (p[1] - a[1]) - (b[1] - a[1]) * (p[0] - a[0])
    };
    let s: [f64; 4] = std::array::from_fn(side);
    s.iter().all(|v| *v > 0.0) || s.iter().all(|v| *v < 0.0)
}

fn area(q: &[[f64; 2]; 4]) -> f64 {
    let turn = |i: usize| q[i][0] * q[(i + 1) % 4][1] - q[(i + 1) % 4][0] * q[i][1];
    (0..4).map(turn).sum::<f64>().abs() / 2.0
}

impl Plane {
    /// The plane between `quad` (pixels) of the first picture. `pixel`: how wide its pixels are.
    pub fn new(luma: &Luma, quad: [[f64; 2]; 4], pixel: f64) -> Result<Plane, Lost> {
        for round in [ROUND, FRAME] {
            let mut p = Plane {
                follower: Follower::new(pixel),
                quad,
                round,
                marks: Vec::new(),
                home: HashMap::new(),
                map: ONE,
                sure: ONE,
                unsure: 0,
                error: 0.0,
            };
            p.follower.go_on(luma, &|_| true);
            p.fill(luma);
            p.mark(&[], 1);
            if p.marks.len() >= FIRST {
                return Ok(p);
            }
        }
        Err(Lost::Plain)
    }

    /// Whether the frame round a plain surface is followed.
    pub fn by_its_frame(&self) -> bool {
        self.round == FRAME
    }

    /// Where the corners are by `map`, pixels.
    fn corners(&self, map: &M3) -> Option<[[f64; 2]; 4]> {
        let q = self.quad.map(|p| on(map, p));
        let q = [q[0]?, q[1]?, q[2]?, q[3]?];
        onto(&q).map(|_| q)
    }

    /// New points where there is room for them on the plane.
    fn fill(&mut self, luma: &Luma) {
        let Some(q) = self.corners(&self.map) else { return };
        let (w, h) = (luma.w as f64, luma.h as f64);
        let q = grown(&q, self.round);
        let part = |p: [f64; 2]| inside(&q, [p[0] * w - 0.5, p[1] * h - 0.5]);
        self.follower.fill(&part, POINTS, area(&q).min(w * h));
        let Some(back) = inverse(&self.map).filter(|_| self.unsure == 0) else { return };
        for s in self.follower.points().filter(|s| s.frames == 1) {
            if let Some(p) = on(&back, s.at) {
                self.home.insert(s.id, p);
            }
        }
    }

    /// Whether a point is where the plane has gone since it was first seen: not on something before it.
    fn with_it(&self, s: &Spot) -> bool {
        self.home.get(&s.id).is_some_and(|home| off(&self.map, &(*home, s.at)) <= FITS)
    }

    /// Takes marks where points are that have been there for `frames`, but for where some were `found`.
    fn mark(&mut self, found: &[[f64; 2]], frames: usize) {
        let (Some(back), Some(q)) = (inverse(&self.map), self.corners(&self.map)) else { return };
        let Some(level) = self.follower.picture() else { return };
        let apart = (area(&q) / POINTS as f64).sqrt() * 0.5;
        let room = POINTS.saturating_sub(found.len()).min(MARKS.saturating_sub(self.marks.len()));
        let free = |p: &Spot| found.iter().all(|f| (f[0] - p.at[0]).hypot(f[1] - p.at[1]) >= apart);
        let new = self.follower.points().filter(|p| p.frames >= frames && free(p) && self.with_it(p)).filter_map(|p| {
            let patch = Box::new(Patch::of(level, p.at)?);
            Some(Mark { home: on(&back, p.at)?, at: p.at, then: self.map, patch })
        });
        let new: Vec<Mark> = new.take(room).collect();
        self.marks.extend(new);
    }

    /// The marks that are found where `map` has them: from the first picture to here.
    fn found(&self, map: &M3) -> Vec<([f64; 2], [f64; 2])> {
        let Some(level) = self.follower.picture() else { return Vec::new() };
        let one = |m: &Mark| {
            let to = product(map, &inverse(&m.then)?);
            let start = on(&to, m.at)?;
            let (x, y) = (on(&to, [m.at[0] + 1.0, m.at[1]])?, on(&to, [m.at[0], m.at[1] + 1.0])?);
            let bent = [0, 1].map(|c| [x[c] - start[c], y[c] - start[c]]);
            let (p, like) = m.patch.find(level, start, bent, 0.005)?;
            (like >= ALIKE && (p[0] - start[0]).hypot(p[1] - start[1]) <= NEAR).then_some((m.home, p))
        };
        each(&self.marks, one).into_iter().flatten().collect()
    }

    /// Follows it into the next picture: where its corners are there, if enough of it is seen.
    pub fn step(&mut self, luma: &Luma) -> Result<Option<[[f64; 2]; 4]>, Lost> {
        self.follower.go_on(luma, &|_| true);
        let last = self.corners(&self.map).ok_or(Lost::Few)?;
        let spots: Vec<Spot> = self.follower.points().collect();
        let moves: Vec<_> = spots.iter().filter_map(|s| Some((s.was?, s.at))).collect();
        let by = if moves.len() < LEAST { None } else { fit(&moves, &ONE, &last) };
        let by = by.map_or(ONE, |b| b.0);
        let next = product(&by, &self.map);
        // Where the marks are, from there; or from where it was last seen, if that finds more.
        let mut pairs = self.found(&next);
        if self.unsure > 0 {
            let other = self.found(&self.sure);
            if other.len() > pairs.len() {
                pairs = other;
            }
        }
        let good = if pairs.len() < LEAST { None } else { self.right(&pairs, &next) };
        match &good {
            Some((map, error)) => (self.map, self.sure, self.error, self.unsure) = (*map, *map, *error, 0),
            None => (self.map, self.unsure) = (next, self.unsure + 1),
        }
        if self.unsure > UNSURE {
            return Err(Lost::Few);
        }
        // Points that have gone another way, or off it.
        let here = self.corners(&self.map).ok_or(Lost::Few)?;
        let part = grown(&here, self.round);
        let sure = self.unsure == 0;
        let stays = |s: &Spot| {
            inside(&part, s.at)
                && s.was.is_none_or(|was| off(&by, &(was, s.at)) <= GONE)
                && (!sure || s.frames < PROVEN / 2 || self.with_it(s))
        };
        let keep: HashSet<usize> = spots.iter().filter(|s| stays(s)).map(|s| s.id).collect();
        self.follower.retain(|id| keep.contains(&id));
        self.home.retain(|id, _| keep.contains(id));
        self.fill(luma);
        if good.is_none() {
            return Ok(None);
        }
        let map = self.map;
        let on_it: Vec<[f64; 2]> = pairs.iter().filter(|p| off(&map, p) <= FITS).map(|p| p.1).collect();
        if on_it.len() < SOME {
            self.mark(&on_it, PROVEN);
        }
        Ok(Some(here))
    }

    /// The map that the marks give, and how far off they are; nothing if they do not say enough.
    fn right(&self, pairs: &[([f64; 2], [f64; 2])], next: &M3) -> Option<(M3, f64)> {
        let (map, loose) = fit(pairs, next, &self.quad)?;
        let near: Vec<f64> = pairs.iter().map(|p| off(&map, p)).filter(|d| *d <= FITS).collect();
        let few = near.len() < LEAST || (near.len() as f64) < SHARE * pairs.len() as f64;
        self.corners(&map)?;
        let error = (near.iter().map(|d| d * d).sum::<f64>() / near.len().max(1) as f64).sqrt();
        let homes: Vec<[f64; 2]> = pairs.iter().filter(|p| off(&map, p) <= FITS).map(|p| p.0).collect();
        // (On what is before it a mark is found now and then too: where few of those round it are.)
        let wide = area(&self.quad) / 40.0;
        let round = |p: &[f64; 2], q: &[f64; 2]| (p[0] - q[0]).powi(2) + (p[1] - q[1]).powi(2) < wide;
        let seen = |p: &&[f64; 2]| {
            let there = self.marks.iter().filter(|m| round(p, &m.home)).count();
            homes.iter().filter(|q| round(p, q)).count() as f64 >= AMONG * there as f64
        };
        let homes: Vec<[f64; 2]> = homes.iter().filter(seen).copied().collect();
        let reach = reach(&homes, &self.quad);
        log::trace!("plane: loose {loose:.3}, reach {reach:.1}, {} of {} marks", near.len(), pairs.len());
        // (The marks near one another are off together: from far away they say less than they seem to.)
        (!few && reach <= REACH && loose * (reach / EVEN).max(1.0).sqrt() <= LOOSE).then_some((map, error))
    }
}

/// What [`reach`] is where marks are all over it.
const EVEN: f64 = 6.0;

/// How far the corners `quad` are from the places `at`, beside how widely those are spread, squared: 6
/// where they are all over it, 30 on one half of it, 80 on a third.
fn reach(at: &[[f64; 2]], quad: &[[f64; 2]; 4]) -> f64 {
    let n = at.len().max(1) as f64;
    let middle = [0, 1].map(|a| at.iter().map(|p| p[a]).sum::<f64>() / n);
    let sum = |a: usize, b: usize| at.iter().map(|p| (p[a] - middle[a]) * (p[b] - middle[b])).sum::<f64>() / n;
    let (xx, yy, xy) = (sum(0, 0), sum(1, 1), sum(0, 1));
    let whole = xx * yy - xy * xy;
    if whole <= 1e-9 {
        return f64::MAX;
    }
    let of = |p: &[f64; 2]| {
        let (x, y) = (p[0] - middle[0], p[1] - middle[1]);
        (yy * x * x - 2.0 * xy * x * y + xx * y * y) / whole
    };
    quad.iter().map(of).fold(0.0, f64::max)
}

/// The map of a plane that most of `pairs` fit, near `last` or not; and how uncertain it leaves the
/// corners `quad`, pixels.
fn fit(pairs: &[([f64; 2], [f64; 2])], last: &M3, quad: &[[f64; 2]; 4]) -> Option<(M3, f64)> {
    // (What is far off counts as much as what is just too far.)
    let sum = |m: &M3| pairs.iter().map(|p| (off(m, p) / FITS).powi(2).min(1.0)).sum::<f64>();
    let mut best = (sum(last), *last);
    let mut chance = Chance(0x9e37_79b9_7f4a_7c15);
    for _ in 0..240 {
        let four: [usize; 4] = std::array::from_fn(|_| chance.below(pairs.len()));
        // (In the order of a shape that does not cross itself.)
        let mut four = four.map(|i| pairs[i]);
        let middle = [0, 1].map(|a| four.iter().map(|p| p.0[a]).sum::<f64>() / 4.0);
        let angle = |p: &([f64; 2], [f64; 2])| (p.0[1] - middle[1]).atan2(p.0[0] - middle[0]);
        four.sort_by(|a, b| angle(a).total_cmp(&angle(b)));
        let Some(m) = between(&four.map(|p| p.0), &four.map(|p| p.1)) else { continue };
        let s = sum(&m);
        if s < best.0 {
            best = (s, m);
        }
    }
    // Least squares from there, in units of the plane's size about its middle.
    let middle = [0, 1].map(|a| quad.iter().map(|p| p[a]).sum::<f64>() / 4.0);
    let size = (area(quad).sqrt() / 2.0).max(1.0);
    let units: M3 = [[1.0 / size, 0.0, -middle[0] / size], [0.0, 1.0 / size, -middle[1] / size], [0.0, 0.0, 1.0]];
    let back = inverse(&units)?;
    let mut m = product(&best.1, &back);
    let mut loose = f64::MAX;
    for round in 0..8 {
        let k = m[2][2];
        if k.abs() < 1e-12 {
            return None;
        }
        m = m.map(|r| r.map(|v| v / k));
        let mut a = [0.0; 64];
        let mut b = [0.0; 8];
        let (mut square, mut count) = (0.0, 0.0);
        // How a place goes with each of the eight numbers.
        let slopes = |p: [f64; 2]| -> Option<([f64; 2], [[f64; 8]; 2])> {
            let [x, y, _] = apply(&units, [p[0], p[1], 1.0]);
            let [u, v, w] = apply(&m, [x, y, 1.0]);
            if w <= 1e-9 {
                return None;
            }
            let (u, v) = (u / w, v / w);
            let (x, y, o) = (x / w, y / w, 1.0 / w);
            Some(([u, v], [[x, y, o, 0.0, 0.0, 0.0, -u * x, -u * y], [0.0, 0.0, 0.0, x, y, o, -v * x, -v * y]]))
        };
        for (from, to) in pairs {
            let Some((at, j)) = slopes(*from) else { continue };
            let r = [to[0] - at[0], to[1] - at[1]];
            let far = r[0].hypot(r[1]) / FITS;
            if far > 2.0 {
                continue;
            }
            let much = 1.0 / (1.0 + far * far).powi(2);
            square += much * (r[0] * r[0] + r[1] * r[1]);
            count += much;
            for c in 0..2 {
                for i in 0..8 {
                    b[i] += much * j[c][i] * r[c];
                    for k in 0..=i {
                        a[i * 8 + k] += much * j[c][i] * j[c][k];
                    }
                }
            }
        }
        if round == 7 {
            // What is left of the error in the corners. (No less than what is seen of a pixel at all.)
            let noise = (square / (2.0 * count - 8.0).max(1.0)).sqrt().max(0.05);
            loose = 0.0;
            for p in quad {
                let (_, j) = slopes(*p)?;
                for j in j {
                    let mut x = j;
                    if !solve(&mut a.clone(), &mut x, 8) {
                        return None;
                    }
                    let much: f64 = x.iter().zip(j).map(|(x, j)| x * j).sum();
                    loose = loose.max(noise * much.max(0.0).sqrt());
                }
            }
            break;
        }
        if !solve(&mut a, &mut b, 8) {
            return None;
        }
        for (i, d) in b.iter().enumerate() {
            m[i / 3][i % 3] += d;
        }
    }
    let m = product(&m, &units);
    m.iter().flatten().all(|v| v.is_finite()).then_some((m, loose))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::camera_points::tests::patches;

    /// A plane with spots on it, seen through `map` (from its own pixels to the picture's), on
    /// something else that stands still; `more` is drawn over it.
    fn picture(map: &M3, more: &dyn Fn(f64, f64) -> Option<f64>) -> Luma {
        let back = inverse(map).unwrap();
        let spots = |x: f64, y: f64, s: f64| {
            (0..5)
                .map(f64::from)
                .map(|i| ((x * (0.11 + 0.05 * i) + s * i).sin() * (y * (0.13 + 0.04 * i) - i).cos()) / 5.0)
                .sum::<f64>()
        };
        Luma::made(640, 360, |x, y| {
            let (x, y) = (x as f64, y as f64);
            let p = on(&back, [x, y]).unwrap_or([-1.0; 2]);
            let own = (0.0..300.0).contains(&p[0]) && (0.0..200.0).contains(&p[1]);
            let v = if own { spots(p[0], p[1], 1.0) } else { 0.3 * spots(x, y, 2.0) };
            more(x, y).unwrap_or(0.5 + 0.45 * v)
        })
    }

    const QUAD: [[f64; 2]; 4] = [[0.0, 0.0], [300.0, 0.0], [300.0, 200.0], [0.0, 200.0]];

    /// It comes nearer, turns away and goes to the side.
    fn map(i: usize) -> M3 {
        let t = i as f64 / 40.0;
        let q = [
            [150.0 + 90.0 * t, 60.0 + 20.0 * t],
            [470.0 - 20.0 * t, 90.0 - 45.0 * t],
            [450.0 + 30.0 * t, 260.0 + 60.0 * t],
            [165.0 + 60.0 * t, 290.0 - 30.0 * t],
        ];
        between(&QUAD, &q).unwrap()
    }

    fn far(a: [[f64; 2]; 4], b: &M3) -> f64 {
        a.iter().zip(QUAD).map(|(a, p)| off(b, &(p, *a))).fold(0.0, f64::max)
    }

    #[test]
    fn a_plane_is_followed_past_what_covers_it() {
        // (Somebody goes past before it.)
        let past = |i: usize| {
            move |x: f64, y: f64| {
                let at = 30.0 + 14.0 * i as f64;
                (x > at && x < at + 70.0).then(|| 0.5 + 0.4 * ((x - at) * 0.5).sin() * (y * 0.4).cos())
            }
        };
        let first = picture(&map(0), &past(0));
        let mut p = Plane::new(&first, QUAD.map(|q| on(&map(0), q).unwrap()), 1.0).unwrap();
        let (mut worst, mut seen) = (0f64, 0);
        for i in 1..=40 {
            let q = p.step(&picture(&map(i), &past(i))).unwrap_or_else(|e| panic!("frame {i}: {e:?}"));
            let Some(q) = q else { continue };
            seen += 1;
            worst = worst.max(far(q, &map(i)));
            println!("{i}: {:.3} px, error {:.3}, {} marks", far(q, &map(i)), p.error, p.marks.len());
        }
        println!("a corner is {worst:.3} px off at most, in {seen} of 40");
        assert!(worst < 0.6 && seen >= 38, "{worst}, {seen}");
        assert!(!p.by_its_frame());
    }

    #[test]
    fn where_it_cannot_be_seen_it_ends() {
        let none = |_: f64, _: f64| None;
        let at = |i: usize| QUAD.map(|q| on(&map(i), q).unwrap());
        // Nothing there to hold on to.
        let flat = Luma::made(640, 360, |_, _| 0.5);
        assert!(matches!(Plane::new(&flat, at(0), 1.0), Err(Lost::Plain)));
        // Another picture.
        let mut p = Plane::new(&picture(&map(0), &none), at(0), 1.0).unwrap();
        p.step(&picture(&map(1), &none)).unwrap();
        assert_eq!((1..20).find_map(|_| p.step(&flat).err()), Some(Lost::Few));
        // It is covered but for a corner: that says nothing of the others.
        let mut p = Plane::new(&picture(&map(0), &none), at(0), 1.0).unwrap();
        let cover = |x: f64, y: f64| (x > 215.0 || y > 120.0).then_some(0.2);
        let steps: Vec<_> = (1..20).map(|i| p.step(&picture(&map(i), &cover))).collect();
        assert!(steps.contains(&Err(Lost::Few)), "{steps:?}");
        for (i, q) in steps.iter().enumerate().filter_map(|(i, s)| Some((i, (*s).ok()??))) {
            println!("covered, frame {}: {:.2} px", i + 1, far(q, &map(i + 1)));
        }
    }

    #[test]
    fn what_is_seen_of_it_has_to_say_where_its_corners_are() {
        let none = |_: f64, _: f64| None;
        let mut p = Plane::new(&picture(&map(0), &none), QUAD.map(|q| on(&map(0), q).unwrap()), 1.0).unwrap();
        let mut chance = Chance(7);
        // Marks between these places of the plane, each about `noise` pixels off.
        let mut marks = |n: usize, [a, b]: [[f64; 2]; 2], noise: f64| -> Vec<([f64; 2], [f64; 2])> {
            let mut any = |a: f64, b: f64| a + (b - a) * chance.below(1_000_000) as f64 / 1e6;
            let mut one = |_| {
                let q = [any(a[0], b[0]), any(a[1], b[1])];
                let to = on(&map(5), q).unwrap().map(|v| v + any(-noise, noise));
                (on(&map(0), q).unwrap(), to)
            };
            (0..n).map(&mut one).collect()
        };
        let to = product(&map(5), &inverse(&map(0)).unwrap());
        let whole = [[0.0, 0.0], [300.0, 200.0]];
        assert!(p.right(&marks(200, whole, 0.1), &to).is_some());
        assert!(p.right(&marks(200, [[0.0, 0.0], [150.0, 200.0]], 0.1), &to).is_some(), "one half of it");
        // A strip, however exactly; and marks all over it that are few and far off.
        assert!(p.right(&marks(300, [[0.0, 0.0], [40.0, 200.0]], 0.02), &to).is_none(), "a strip");
        // (Few there are, not few that are found.)
        p.marks.clear();
        assert!(p.right(&marks(16, whole, 0.2), &to).is_some());
        assert!(p.right(&marks(20, whole, 1.8), &to).is_none(), "few");
    }

    #[test]
    fn what_covers_nearly_all_of_it_is_not_taken_for_it() {
        // Something slides before nine tenths of it and stays there.
        let edge = |i: usize| (120.0 + 14.0 * i as f64).min(445.0);
        let shown = |i: usize| {
            let map = product(&[[1.0, 0.0, 0.0], [0.0, 1.0, 0.4 * i as f64], [0.0, 0.0, 1.0]], &map(0));
            let back = inverse(&map).unwrap();
            let picture = Luma::made(640, 360, |x, y| {
                let (x, y) = (x as f64, y as f64);
                let p = on(&back, [x, y]).unwrap_or([-1.0; 2]);
                let own = (0.0..300.0).contains(&p[0]) && (0.0..200.0).contains(&p[1]);
                match (x < edge(i), own) {
                    (true, _) => patches(x - edge(i), y, 1),
                    (_, true) => patches(p[0], p[1], 2),
                    _ => 0.3 + 0.3 * patches(x, y, 3),
                }
            });
            (picture, map)
        };
        let (first, at) = shown(0);
        let mut p = Plane::new(&first, QUAD.map(|q| on(&at, q).unwrap()), 1.0).unwrap();
        let mut kept = 0;
        for i in 1..=60 {
            let (picture, map) = shown(i);
            match p.step(&picture) {
                Ok(Some(q)) => {
                    let far = far(q, &map);
                    println!("frame {i}: {far:.2} px");
                    assert!(far < 2.0, "frame {i}: {far}");
                    kept += 1;
                }
                Ok(None) => {}
                Err(_) => break,
            }
        }
        assert!((8..45).contains(&kept), "{kept}");
    }
}
