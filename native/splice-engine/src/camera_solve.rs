//! How a camera moved, from where points of the scene are seen in its pictures ([`solve`]): numbers
//! in, numbers out. [`crate::camera_points`] follows the points, [`crate::camera`] knows about files.
//!
//! * **Units.** A place in a picture is counted from its middle in picture widths, x to the right and
//!   y down; so is the focal length. A world has no size of its own: its scale is free.
//! * **The camera** is where it is (`at`), how it is turned (`turn`, from the world to the camera: x
//!   right, y down, z ahead), its focal length, and one number for what the lens bends (`bend`): a
//!   place `q` is drawn at `q · (1 + bend · |q|²)`.
//! * **Keys.** The movement is worked out on some of the frames first ([`keys`]): so far apart that
//!   there is something to see between them.
//! * **Hypotheses.** Does the camera only turn, or does it move; does it zoom? Each is solved, and the
//!   simplest that explains the pictures about as well as the best is taken ([`choose`]).
//! * **A moving camera** begins with two keys ([`five_points`], random fives, a focal length out of
//!   several where the file names none), and grows key by key: where the next one is from the points
//!   known, then the points that it adds, then all of it at once by least squares ([`World::adjust`],
//!   the points eliminated first).
//! * **What moves by itself** fits no camera. Each sum counts what is far off less the farther off it
//!   is, and in the end the points that do not fit are thrown out.
//! * **Then every frame**, the points again from all of them, and the path as smooth as what was
//!   seen allows ([`World::smooth`]).

use std::sync::Arc;

use crate::camera_math::{
    Chance, M3, ONE, V3, add, apply, back, cameras_of, cross, dot, five_points, inverse, length, product,
    solve as linear, straightened, sub, times, transposed, turn, turn_of, unit,
};

/// A pixel of a picture 960 wide: what the distances below are in.
pub(crate) const PIXEL: f64 = 1.0 / 960.0;
/// Points to find a frame's camera from, at least.
const LEAST: usize = 8;
/// Trails that two frames that begin a world have in common, at least.
const COMMON: usize = 20;
/// The share of the points of a frame that go on into the next, at least: where fewer do, it is
/// another shot. (Measured: 92 % and more within a shot, 85 % where a few frames were taken out of it,
/// 15 % and less at a cut.)
const GOES_ON: f64 = 0.33;
/// Frames that are keys, at most, and that are all solved at once.
const KEYS: usize = 420;
/// The share of the points at a key of a long take that those before and after it both have to have:
/// with less the camera drifts away over so many of them, or is lost. (Measured on made scenes of 1000
/// to 10 000 frames: 0.27 and more was within 2 % of the way, 0.24 and less was up to 25 % off.)
const SHARED: f64 = 0.26;
/// Keys of a long take that are solved at once while it grows (the whole only now and then), and how
/// many of them stay where they are.
const NEAR: usize = 40;
const STAY: usize = 3;
const AT_ONCE: usize = 150;
/// Points in a world while it grows, at most; and while it begins.
const SPOTS: usize = 900;
const FIRST: usize = 220;
/// Focal lengths to begin with where none is known, picture widths.
const FOCALS: [f64; 8] = [0.55, 0.7, 0.88, 1.1, 1.4, 1.85, 2.6, 4.2];
/// The shortest and longest there are.
pub(crate) const FOCAL: (f64, f64) = (0.2, 40.0);
/// How far a focal length may be from the one it began with, at first sight (in its logarithm).
const LOOSE: f64 = 0.35;
/// How far a zoom goes in a frame, at first sight; and from one of a few frames to the next.
const ZOOMS: f64 = 0.03;
const HELD: f64 = 0.1;
/// The most a lens bends.
const BEND: f64 = 0.6;
/// How far off a sighting may be to fit, pixels of 960.
const FITS: f64 = 2.0;
/// The share of what is seen that has to fit a camera that only turns for the rest to be things that
/// move.
const MOST: f64 = 0.65;
/// The share that may be left over by it without a moving camera being tried as well; and how much of
/// what is left a moving one has to explain to be taken.
const LEFT: f64 = 0.08;
const BETTER: f64 = 0.6;
/// Where one that only turns explains this much, one that moves may be wrong: it is asked about. (Of shots
/// from a moving camera through a scene with depth it explained 36 % at most, with a bus of 55 % before a
/// tripod 44 %. A slider with little near by may be asked about as well: the pictures are the same.)
const PERHAPS: f64 = 0.4;
/// The same where one explains it that turns as the one that was found and stands in the middle of its way, to
/// so many pixels of 960: a stiff thing that is most of what is seen for a while is taken for the scene, and
/// one that only turns is then found nowhere. (Vans and trains before a panned tripod: 27 % and more. Cameras
/// that move past what is near: 5 to 25 %, and a few up to 30 %.)
const STANDS: f64 = 0.25;
const ALIKE: f64 = 3.0;
/// How much longer and shorter a focal length is held to see whether the pictures say which it is; and
/// how much worse that has to be ([`World::lens_shows`]: 0 to 1 where nothing says it, 7 where it is
/// found to 3 %, hundreds in most shots).
const OTHER: f64 = 1.25;
const WORSE: f64 = 12.0;
/// The farthest a point is put, times the distance between the cameras that saw it.
const FAR: f64 = 2000.0;

/// One point of the scene in the pictures that show it, one after the other.
#[derive(Clone, Debug, Default)]
pub(crate) struct Trail {
    /// The first frame's number.
    pub first: usize,
    pub at: Vec<[f64; 2]>,
}

impl Trail {
    fn get(&self, frame: usize) -> Option<[f64; 2]> {
        self.at.get(frame.checked_sub(self.first)?).copied()
    }
}

/// The camera of one frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct View {
    pub turn: M3,
    pub at: V3,
    /// The logarithm of its focal length.
    zoom: f64,
}

impl View {
    pub fn focal(&self) -> f64 {
        self.zoom.exp()
    }

    pub(crate) fn begin(focal: f64) -> View {
        View { turn: ONE, at: [0.0; 3], zoom: focal.ln() }
    }

    /// Where the camera sees `x` (`None`: behind it).
    pub fn sees(&self, bend: f64, x: V3) -> Option<[f64; 2]> {
        let y = apply(&self.turn, sub(x, self.at));
        if y[2] <= 1e-9 {
            return None;
        }
        let k = self.focal() / y[2];
        let q = [y[0] * k, y[1] * k];
        let s = 1.0 + bend * (q[0] * q[0] + q[1] * q[1]);
        Some([q[0] * s, q[1] * s])
    }

    /// The direction in the world of what is seen at `p`.
    pub fn ray(&self, bend: f64, p: [f64; 2]) -> V3 {
        let (q, f) = (unbent(p, bend), self.focal());
        unit(back(&self.turn, [q[0] / f, q[1] / f, 1.0]))
    }
}

/// A place as a lens that does not bend draws it.
pub(crate) fn unbent(p: [f64; 2], bend: f64) -> [f64; 2] {
    let r = p[0].hypot(p[1]);
    let mut q = r;
    for _ in 0..8 {
        q -= (q * (1.0 + bend * q * q) - r) / (1.0 + 3.0 * bend * q * q).max(0.1);
    }
    let k = if r > 1e-12 { (q / r).max(0.0) } else { 1.0 };
    [p[0] * k, p[1] * k]
}

/// What a camera may do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Does {
    /// It goes somewhere (else it only turns).
    pub moves: bool,
    pub zooms: bool,
}

#[derive(Clone, Copy)]
struct Sight {
    view: usize,
    at: [f64; 2],
}

#[derive(Clone)]
struct Spot {
    trail: usize,
    seen: Arc<[Sight]>,
    /// Where it is, once that is known (a camera that only turns: in which direction).
    x: Option<V3>,
}

/// A point of the solved scene.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Point {
    pub at: V3,
    pub trail: usize,
    /// How far off it is seen on average, picture widths.
    pub error: f64,
}

#[derive(Clone, Debug)]
pub(crate) struct Solved {
    pub does: Does,
    /// One for each frame.
    pub views: Vec<View>,
    pub bend: f64,
    pub points: Vec<Point>,
    /// The mean distance between where the points are seen and where they should be, widths.
    pub error: f64,
    /// The share of all that was seen that fits.
    pub fits: f64,
    /// Whether the pictures say what its focal length is, or it was known.
    pub lens: Lens,
    /// It goes somewhere, and one that only turns explains much of what is seen as well: what that leaves
    /// over is near and stands still, or is something large that went past a tripod.
    pub tripod: bool,
    /// How much of what was seen one explains that stands ([`World::stands`]).
    pub stands: f64,
}

/// Where the focal length of a moving camera is from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Lens {
    /// The pictures show it, or it was given.
    Sure,
    /// The file names it, and the pictures do not show it.
    File,
    /// Longer and shorter ones explain the pictures as well.
    Unsure,
}

/// What is known of a camera beforehand.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Wanted {
    /// Its focal length, picture widths.
    pub focal: Option<f64>,
    /// About what it is: a file's own word, which does not know of a stabiliser's crop.
    pub about: Option<f64>,
    /// Whether it goes somewhere.
    pub moves: Option<bool>,
}

/// Why there is no camera.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Refused {
    /// It stands still.
    Still,
    /// Too few points could be followed at this frame: a cut, a blur, or nothing to hold on to.
    Lost(usize),
    /// Most of what was followed ends at this frame: another shot begins, or the camera swings fast.
    Cut(usize),
    /// Of what fits, too little goes on from the frame before this one: the camera of what comes before may
    /// be another's than that of what comes after.
    Apart(usize),
    /// So long, for how soon its points are gone, that its keys have too little in common.
    Long,
    /// Nothing explains what was seen: the best mean error, widths, and the share that fits.
    Unclear(f64, f64),
    Cancelled,
}

/// What a sum of squares counts of a square `e` (in pixels of 960) that may be about `soft` off.
fn counts(e: f64, soft: f64) -> f64 {
    soft * soft * (e / (soft * soft)).ln_1p()
}

fn square(a: [f64; 2], b: [f64; 2]) -> f64 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2)) / (PIXEL * PIXEL)
}

/// How a place moves with the camera (its turn, its place, its zoom), the point, and the lens.
struct Slopes {
    off: [f64; 2],
    view: [[f64; 7]; 2],
    bend: [f64; 2],
    x: [V3; 2],
}

fn slopes(v: &View, bend: f64, x: V3, seen: [f64; 2]) -> Option<Slopes> {
    let y = apply(&v.turn, sub(x, v.at));
    if y[2] <= 1e-9 {
        return None;
    }
    let k = v.focal() / y[2];
    let q = [y[0] * k, y[1] * k];
    let r = q[0] * q[0] + q[1] * q[1];
    let s = 1.0 + bend * r;
    let unit = 1.0 / PIXEL;
    let bent = |d: [f64; 2]| {
        let along = 2.0 * bend * (q[0] * d[0] + q[1] * d[1]);
        [(s * d[0] + along * q[0]) * unit, (s * d[1] + along * q[1]) * unit]
    };
    // By the point as the camera has it.
    let by = [bent([k, 0.0]), bent([0.0, k]), bent([-q[0] / y[2], -q[1] / y[2]])];
    let mut out = Slopes {
        off: [(q[0] * s - seen[0]) * unit, (q[1] * s - seen[1]) * unit],
        view: [[0.0; 7]; 2],
        bend: [q[0] * r * unit, q[1] * r * unit],
        x: [[0.0; 3]; 2],
    };
    let zoom = bent(q);
    for c in 0..2 {
        let g = [by[0][c], by[1][c], by[2][c]];
        // A turn ω moves y by ω × y.
        let turned = cross(y, g);
        let moved = back(&v.turn, g);
        out.x[c] = moved;
        out.view[c] = [turned[0], turned[1], turned[2], -moved[0], -moved[1], -moved[2], zoom[c]];
    }
    Some(out)
}

impl View {
    fn stepped(&self, by: &[f64; 7]) -> View {
        View {
            turn: straightened(&product(&turn([by[0], by[1], by[2]]), &self.turn)),
            at: add(self.at, [by[3], by[4], by[5]]),
            zoom: (self.zoom + by[6].clamp(-0.5, 0.5)).clamp(FOCAL.0.ln(), FOCAL.1.ln()),
        }
    }

    /// The camera that sees the points `x` where they were seen, from about here; what it may
    /// change. With it, what [`counts`] says of them all.
    fn settled(&self, seen: &[(V3, [f64; 2])], bend: f64, does: Does, soft: f64) -> (View, f64) {
        let mut on: Vec<usize> = vec![0, 1, 2];
        on.extend(does.moves.then_some([3, 4, 5]).into_iter().flatten());
        on.extend(does.zooms.then_some(6));
        let n = on.len();
        let cost = |v: &View| -> f64 {
            let of = |(x, at): &(V3, [f64; 2])| v.sees(bend, *x).map_or(1e6, |p| square(p, *at));
            let pull = if does.zooms { ((v.zoom - self.zoom) / HELD).powi(2) } else { 0.0 };
            pull + seen.iter().map(|s| counts(of(s), soft)).sum::<f64>()
        };
        let (mut v, mut best, mut damp) = (*self, cost(self), 1e-3);
        for _ in 0..25 {
            let (mut a, mut b) = (vec![0.0; n * n], vec![0.0; n]);
            for (x, at) in seen {
                let Some(s) = slopes(&v, bend, *x, *at) else { continue };
                let w = 1.0 / (1.0 + (s.off[0].powi(2) + s.off[1].powi(2)) / (soft * soft));
                for c in 0..2 {
                    for (i, p) in on.iter().enumerate() {
                        b[i] -= w * s.view[c][*p] * s.off[c];
                        for (j, q) in on[..=i].iter().enumerate() {
                            a[i * n + j] += w * s.view[c][*p] * s.view[c][*q];
                        }
                    }
                }
            }
            if does.zooms {
                a[n * n - 1] += 1.0 / HELD.powi(2);
                b[n - 1] -= (v.zoom - self.zoom) / HELD.powi(2);
            }
            let mut better = false;
            let mut small = false;
            for _ in 0..6 {
                let (mut m, mut step) = (a.clone(), b.clone());
                for i in 0..n {
                    m[i * n + i] += damp * a[i * n + i] + 1e-9;
                }
                if linear(&mut m, &mut step, n) {
                    let mut by = [0.0; 7];
                    on.iter().zip(&step).for_each(|(p, s)| by[*p] = *s);
                    let next = v.stepped(&by);
                    let c = cost(&next);
                    if c < best {
                        small = best - c < 1e-7 * best;
                        (v, best, better) = (next, c, true);
                        damp = (damp * 0.2).max(1e-9);
                        break;
                    }
                }
                damp *= 8.0;
            }
            if !better || small {
                break;
            }
        }
        (v, best)
    }
}

/// Where the rays of several views meet: the point nearest to them all, and the cosine between those
/// that are farthest apart.
fn meet(rays: &[(V3, V3)]) -> Option<(V3, f64)> {
    let (mut m, mut b) = ([[0.0; 3]; 3], [0.0; 3]);
    let mut apart = 1.0f64;
    for (at, d) in rays {
        apart = apart.min(dot(*d, rays[0].1));
        for r in 0..3 {
            for c in 0..3 {
                let v = f64::from(r == c) - d[r] * d[c];
                m[r][c] += v;
                b[r] += v * at[c];
            }
        }
    }
    inverse(&m).map(|m| (apply(&m, b), apart))
}

#[derive(Clone)]
struct World {
    does: Does,
    views: Vec<View>,
    known: Vec<bool>,
    spots: Vec<Spot>,
    bend: f64,
    /// The focal length is known, and stays.
    fixed: bool,
    /// The focal length it began with (its logarithm), and how firmly it is held there: a zoom's is
    /// let go once all of it is known, else it wanders off while little is.
    from: f64,
    hold: f64,
    /// These views stay where they are while it is adjusted.
    stay: Vec<usize>,
}

/// Which of a world's numbers may change besides its cameras and points.
#[derive(Clone, Copy)]
struct Free {
    focal: bool,
    bend: bool,
}

impl World {
    fn new(does: Does, frames: usize, spots: &[Spot], focal: f64, fixed: bool) -> World {
        World {
            does,
            views: vec![View::begin(focal); frames],
            known: vec![false; frames],
            spots: spots.to_vec(),
            bend: 0.0,
            fixed,
            from: focal.ln(),
            hold: if does.zooms { 0.03 } else { LOOSE },
            stay: Vec::new(),
        }
    }

    /// Where a point is that is seen at these places: least squares from where its rays meet.
    fn spot(&self, seen: &[Sight], soft: f64) -> Option<V3> {
        let seen: Vec<Sight> = seen.iter().filter(|s| self.known[s.view]).copied().collect();
        let rays: Vec<(V3, V3)> =
            seen.iter().map(|s| (self.views[s.view].at, self.views[s.view].ray(self.bend, s.at))).collect();
        let first = rays.first()?;
        if !self.does.moves {
            return Some(unit(rays.iter().fold([0.0; 3], |s, r| add(s, r.1))));
        }
        if seen.len() < 2 {
            return None;
        }
        let base = rays.iter().map(|r| length(sub(r.0, first.0))).fold(0.0, f64::max);
        if base <= 1e-12 {
            return None;
        }
        let far = add(first.0, times(first.1, base * FAR));
        let mut x = match meet(&rays) {
            Some((x, _)) if dot(sub(x, first.0), first.1) > 1e-3 * base && length(sub(x, first.0)) < base * FAR => x,
            _ => far,
        };
        let cost = |x: V3| -> f64 {
            let of = |s: &Sight| self.views[s.view].sees(self.bend, x).map_or(1e6, |p| square(p, s.at));
            seen.iter().map(|s| counts(of(s), soft)).sum()
        };
        let mut best = cost(x);
        let mut damp = 1e-4;
        for _ in 0..12 {
            let (mut m, mut b) = ([[0.0; 3]; 3], [0.0; 3]);
            for s in &seen {
                let Some(g) = slopes(&self.views[s.view], self.bend, x, s.at) else { continue };
                let w = 1.0 / (1.0 + (g.off[0].powi(2) + g.off[1].powi(2)) / (soft * soft));
                for c in 0..2 {
                    b = sub(b, times(g.x[c], w * g.off[c]));
                    for r in 0..3 {
                        m[r] = add(m[r], times(g.x[c], w * g.x[c][r]));
                    }
                }
            }
            for (i, row) in m.iter_mut().enumerate() {
                row[i] = row[i] * (1.0 + damp) + 1e-12;
            }
            let Some(m) = inverse(&m) else { break };
            let next = add(x, apply(&m, b));
            let c = cost(next);
            if c < best && length(sub(next, first.0)) < base * FAR {
                let small = best - c < 1e-6 * best;
                (x, best) = (next, c);
                damp *= 0.2;
                if small {
                    break;
                }
            } else {
                damp *= 10.0;
            }
        }
        Some(x)
    }

    /// The mean square distance of a spot's sightings, pixels of 960.
    fn off(&self, s: &Spot, x: V3) -> f64 {
        let seen = s.seen.iter().filter(|s| self.known[s.view]);
        let (sum, n) = seen.fold((0.0, 0), |(sum, n), s| {
            (sum + self.views[s.view].sees(self.bend, x).map_or(1e6, |p| square(p, s.at)), n + 1)
        });
        sum / f64::from(n.max(1))
    }

    /// Finds the points not known yet, and gives up those farther off than `most` pixels.
    fn find_spots(&mut self, most: f64, again: bool) {
        let me = &*self;
        let of = |s: &Spot| -> Option<V3> {
            let x = if again { me.spot(&s.seen, 1.0) } else { s.x.or_else(|| me.spot(&s.seen, 1.0)) }?;
            (me.off(s, x) <= most * most).then_some(x)
        };
        let found = in_parts(&self.spots, of);
        self.spots.iter_mut().zip(found).for_each(|(s, x)| s.x = x);
    }

    /// What view `v` sees of the points that are known.
    fn seen_by(&self, v: usize) -> Vec<(V3, [f64; 2])> {
        let of = |s: &Spot| Some((s.x?, s.seen.iter().find(|s| s.view == v)?.at));
        self.spots.iter().filter_map(of).collect()
    }

    /// Finds the camera of `v` from about where that of `near` is; `false`: too little is seen there.
    fn add_view(&mut self, v: usize, near: usize) -> bool {
        let seen = self.seen_by(v);
        if seen.len() < LEAST {
            return false;
        }
        let mut view = self.views[near];
        for soft in [16.0, 4.0, 1.0] {
            view = view.settled(&seen, self.bend, self.does, soft).0;
        }
        self.views[v] = view;
        self.known[v] = true;
        true
    }

    /// All that is known at once: cameras, points, focal length and lens, by least squares.
    fn adjust(&mut self, free: Free, rounds: usize) {
        let soft = 1.0;
        let on: Vec<usize> = (0..self.views.len()).filter(|v| self.known[*v]).collect();
        let mut slot = vec![usize::MAX; self.views.len()];
        on.iter().enumerate().for_each(|(i, v)| slot[*v] = i);
        let mut parts: Vec<usize> = vec![0, 1, 2];
        parts.extend(self.does.moves.then_some([3, 4, 5]).into_iter().flatten());
        parts.extend(self.does.zooms.then_some(6));
        let d = parts.len();
        // The lens's: the focal length and what it bends.
        let whole = [free.focal && !self.does.zooms && !self.fixed, free.bend];
        let g = d * on.len();
        let n = g + whole.iter().filter(|w| **w).count();
        // (The point farthest from the first camera stands still: a world's size is free.)
        let (mut best, mut damp) = (self.cost(soft), 1e-4);
        let turns = !self.does.moves;
        for _ in 0..rounds {
            let me = &*self;
            let list: Vec<&Spot> = me.spots.iter().filter(|s| s.x.is_some()).collect();
            // For a damping: the cameras' system, and how each point goes along.
            type Block = (usize, Vec<V3>);
            let system = |damp: f64| {
                let work = |spots: &[&Spot]| {
                    let (mut a, mut b) = (vec![0.0; n * n], vec![0.0; n]);
                    let mut points: Vec<(M3, V3, Vec<Block>)> = Vec::with_capacity(spots.len());
                    for s in spots {
                        let x = s.x.unwrap_or_default();
                        let (mut v, mut e) = ([[0.0; 3]; 3], [0.0; 3]);
                        let mut blocks: Vec<Block> = Vec::with_capacity(s.seen.len() + 1);
                        let mut lens = vec![[0.0; 3]; n - g];
                        for sight in s.seen.iter() {
                            let i = slot[sight.view];
                            if i == usize::MAX {
                                continue;
                            }
                            let Some(j) = slopes(&me.views[sight.view], me.bend, x, sight.at) else { continue };
                            let w = 1.0 / (1.0 + (j.off[0].powi(2) + j.off[1].powi(2)) / (soft * soft));
                            let mut own = vec![[0.0; 3]; d];
                            for c in 0..2 {
                                let mut last = [0.0; 2];
                                let mut m = 0;
                                for (k, value) in [j.view[c][6], j.bend[c]].into_iter().enumerate() {
                                    if whole[k] {
                                        last[m] = value;
                                        m += 1;
                                    }
                                }
                                let wide = &last[..m];
                                for (r, p) in parts.iter().enumerate() {
                                    let value = w * j.view[c][*p];
                                    b[i * d + r] -= value * j.off[c];
                                    for (q, z) in parts[..=r].iter().enumerate() {
                                        a[(i * d + r) * n + i * d + q] += value * j.view[c][*z];
                                    }
                                    for (q, z) in wide.iter().enumerate() {
                                        a[(g + q) * n + i * d + r] += value * z;
                                    }
                                    own[r] = add(own[r], times(j.x[c], value));
                                }
                                for (r, z) in wide.iter().enumerate() {
                                    b[g + r] -= w * z * j.off[c];
                                    for (q, y) in wide[..=r].iter().enumerate() {
                                        a[(g + r) * n + g + q] += w * z * y;
                                    }
                                    lens[r] = add(lens[r], times(j.x[c], w * z));
                                }
                                e = sub(e, times(j.x[c], w * j.off[c]));
                                for r in 0..3 {
                                    v[r] = add(v[r], times(j.x[c], w * j.x[c][r]));
                                }
                            }
                            blocks.push((i * d, own));
                        }
                        let size = v[0][0] + v[1][1] + v[2][2];
                        for r in 0..3 {
                            v[r][r] = v[r][r] * (1.0 + damp) + 1e-12 * size + 1e-30;
                            if turns {
                                // (How far away it is does not matter.)
                                v[r] = add(v[r], times(x, size * x[r]));
                            }
                        }
                        let Some(v) = inverse(&v) else {
                            points.push(([[0.0; 3]; 3], [0.0; 3], Vec::new()));
                            continue;
                        };
                        if n > g {
                            blocks.push((g, lens));
                        }
                        // The point is taken out: what is left says what the cameras do.
                        let ve = apply(&v, e);
                        for (i, (at, w)) in blocks.iter().enumerate() {
                            for (r, row) in w.iter().enumerate() {
                                b[at + r] -= dot(*row, ve);
                                let rv = apply(&v, *row);
                                for (to, other) in &blocks[..=i] {
                                    let line = (at + r) * n + to;
                                    for (q, o) in other.iter().enumerate() {
                                        a[line + q] -= dot(rv, *o);
                                    }
                                }
                            }
                        }
                        points.push((v, e, blocks));
                    }
                    (a, b, points)
                };
                let each = list.len().div_ceil(threads(list.len())).max(1);
                std::thread::scope(|s| {
                    let jobs: Vec<_> = list.chunks(each).map(|c| s.spawn(|| work(c))).collect();
                    let mut done = jobs.into_iter().map(|j| j.join().expect("a sum ends"));
                    let mut all = done.next().unwrap_or((vec![0.0; n * n], vec![0.0; n], Vec::new()));
                    for (a, b, points) in done {
                        all.0.iter_mut().zip(a).for_each(|(x, y)| *x += y);
                        all.1.iter_mut().zip(b).for_each(|(x, y)| *x += y);
                        all.2.extend(points);
                    }
                    all
                })
            };
            let mut better = false;
            let mut small = false;
            for _ in 0..5 {
                let (mut a, mut b, points) = system(damp);
                self.pulls(&on, d, g, whole, n, &mut a, &mut b);
                for v in &self.stay {
                    (slot[*v] * d..(slot[*v] + 1) * d).for_each(|i| a[i * n + i] += 1e15);
                }
                for i in 0..n {
                    a[i * n + i] += damp * a[i * n + i].abs() + 1e-9;
                }
                if !linear(&mut a, &mut b, n) || b.iter().any(|v| !v.is_finite()) {
                    damp *= 10.0;
                    continue;
                }
                let mut next = self.clone();
                for (i, v) in on.iter().enumerate() {
                    let mut by = [0.0; 7];
                    parts.iter().enumerate().for_each(|(r, p)| by[*p] = b[i * d + r]);
                    next.views[*v] = self.views[*v].stepped(&by);
                }
                let mut rest = b[g..].iter();
                if whole[0] {
                    let by = rest.next().map_or(0.0, |v| v.clamp(-0.3, 0.3));
                    next.views.iter_mut().for_each(|v| v.zoom = (v.zoom + by).clamp(FOCAL.0.ln(), FOCAL.1.ln()));
                }
                if whole[1] {
                    next.bend = (self.bend + rest.next().unwrap_or(&0.0)).clamp(-BEND, BEND);
                }
                let mut of = points.iter();
                for s in next.spots.iter_mut() {
                    let Some(x) = &mut s.x else { continue };
                    let Some((v, e, blocks)) = of.next() else { break };
                    let left = blocks.iter().fold(*e, |sum, (at, w)| {
                        w.iter().enumerate().fold(sum, |sum, (r, row)| sub(sum, times(*row, b[at + r])))
                    });
                    *x = add(*x, apply(v, left));
                    if turns {
                        *x = unit(*x);
                    }
                }
                let c = next.cost(soft);
                if c < best {
                    small = best - c < 1e-7 * best;
                    (*self, best, better) = (next, c, true);
                    damp = (damp * 0.2).max(1e-9);
                    break;
                }
                damp *= 10.0;
            }
            if !better || small {
                break;
            }
        }
    }

    /// What holds the lens where nothing in the pictures says otherwise, and a zoom together.
    #[allow(clippy::too_many_arguments)]
    fn pulls(&self, on: &[usize], d: usize, g: usize, whole: [bool; 2], n: usize, a: &mut [f64], b: &mut [f64]) {
        let mut at = g;
        if whole[0] {
            a[at * n + at] += 1.0 / self.hold.powi(2);
            b[at] -= (self.views[on[0]].zoom - self.from) / self.hold.powi(2);
            at += 1;
        }
        if whole[1] {
            a[at * n + at] += 1.0 / 0.04f64.powi(2);
            b[at] -= self.bend / 0.04f64.powi(2);
        }
        if self.does.zooms {
            let first = d - 1;
            a[first * n + first] += 1.0 / self.hold.powi(2);
            b[first] -= (self.views[on[0]].zoom - self.from) / self.hold.powi(2);
            for (i, w) in on.windows(2).enumerate() {
                let k = 1.0 / (ZOOMS * (w[1] - w[0]) as f64).powi(2);
                let by = (self.views[w[1]].zoom - self.views[w[0]].zoom) * k;
                let (p, q) = (i * d + d - 1, (i + 1) * d + d - 1);
                a[p * n + p] += k;
                a[q * n + q] += k;
                a[q * n + p] -= k;
                b[p] += by;
                b[q] -= by;
            }
        }
    }

    fn cost(&self, soft: f64) -> f64 {
        let on: Vec<&View> = self.views.iter().zip(&self.known).filter(|v| *v.1).map(|v| v.0).collect();
        let first = on.first().map_or(self.from, |v| v.zoom);
        let mut sum = 0.0;
        if !self.fixed || self.does.zooms {
            sum += ((first - self.from) / self.hold).powi(2);
        }
        sum += (self.bend / 0.04).powi(2);
        if self.does.zooms {
            let mut before: Option<(usize, f64)> = None;
            for (i, v) in self.views.iter().enumerate().filter(|(i, _)| self.known[*i]) {
                if let Some((j, z)) = before {
                    sum += ((v.zoom - z) / (ZOOMS * (i - j) as f64)).powi(2);
                }
                before = Some((i, v.zoom));
            }
        }
        let of = |s: &Spot| -> f64 {
            let Some(x) = s.x else { return 0.0 };
            let one = |s: &Sight| self.views[s.view].sees(self.bend, x).map_or(1e6, |p| square(p, s.at));
            s.seen.iter().filter(|s| self.known[s.view]).map(|s| counts(one(s), soft)).sum()
        };
        sum + in_parts(&self.spots, of).into_iter().sum::<f64>()
    }

    /// How badly it explains what is seen in the keys it knows, or in all of them, points it has no
    /// place for included: 0 is perfect, about 3 nothing at all.
    fn poor(&self, all: bool) -> f64 {
        let nothing = counts(16.0, 1.0);
        let of = |s: &Spot| -> (f64, usize) {
            let seen = s.seen.iter().filter(|t| all || self.known[t.view]);
            let one = |t: &Sight| match s.x.filter(|_| self.known[t.view]) {
                Some(x) => {
                    let e = self.views[t.view].sees(self.bend, x).map_or(1e6, |p| square(p, t.at));
                    counts(e, 1.0).min(nothing)
                }
                None => nothing,
            };
            seen.fold((0.0, 0), |(sum, n), t| (sum + one(t), n + 1))
        };
        let (sum, n) = in_parts(&self.spots, of).into_iter().fold((0.0, 0), |a, b| (a.0 + b.0, a.1 + b.1));
        sum / n.max(1) as f64
    }

    /// The share of what is seen in the keys that is where it should be, within `near` pixels.
    fn fitting(&self, near: f64) -> f64 {
        let (mut fit, mut all) = (0, 0);
        for s in &self.spots {
            all += s.seen.len();
            let Some(x) = s.x else { continue };
            let there =
                |t: &&Sight| self.views[t.view].sees(self.bend, x).is_some_and(|p| square(p, t.at) < near * near);
            fit += s.seen.iter().filter(there).count();
        }
        fit as f64 / all.max(1) as f64
    }

    /// The mean distance of the sightings that fit, pixels; and their share of all.
    fn seen_well(&self) -> (f64, f64) {
        let (mut sum, mut fit, mut all) = (0.0, 0usize, 0usize);
        for s in &self.spots {
            all += s.seen.len();
            let Some(x) = s.x else { continue };
            for t in s.seen.iter() {
                let e = self.views[t.view].sees(self.bend, x).map_or(1e3, |p| square(p, t.at).sqrt());
                if e < FITS {
                    sum += e;
                    fit += 1;
                }
            }
        }
        (sum / fit.max(1) as f64, fit as f64 / all.max(1) as f64)
    }

    /// Where the fewest points that fit go on from the frame before, and how many (every view is a frame).
    fn holds(&self) -> (usize, usize) {
        let mut on = vec![0; self.views.len()];
        for s in &self.spots {
            let Some(x) = s.x else { continue };
            let there =
                |t: &Sight| self.views[t.view].sees(self.bend, x).is_some_and(|p| square(p, t.at) < FITS * FITS);
            for w in s.seen.windows(2).filter(|w| w[0].view + 1 == w[1].view && there(&w[0]) && there(&w[1])) {
                on[w[1].view] += 1;
            }
        }
        on.into_iter().enumerate().skip(1).min_by_key(|n| n.1).unwrap_or((0, usize::MAX))
    }

    /// How much of all that was seen a camera explains that turns as this one does but stands in the middle
    /// of its way: 0 to 1.
    fn stands(&self) -> f64 {
        let n = self.views.len().max(1) as f64;
        let middle = self.views.iter().fold([0.0; 3], |sum, v| add(sum, times(v.at, 1.0 / n)));
        let standing: Vec<View> = self.views.iter().map(|v| View { at: middle, ..*v }).collect();
        let (mut fit, mut all) = (0, 0);
        for s in self.spots.iter().filter(|s| s.seen.len() > 2) {
            all += s.seen.len();
            let (Some(x), v) = (s.x, &self.views[s.seen[s.seen.len() / 2].view]) else { continue };
            let Some(p) = v.sees(self.bend, x) else { continue };
            let far = add(middle, times(v.ray(self.bend, p), 1e6));
            let sees =
                |t: &&Sight| standing[t.view].sees(self.bend, far).is_some_and(|p| square(p, t.at) < ALIKE * ALIKE);
            fit += s.seen.iter().filter(sees).count();
        }
        fit as f64 / all.max(1) as f64
    }

    /// How much worse a longer and a shorter focal length explain the keys, the one that does better:
    /// in all, counted in what one sighting is off now.
    fn lens_shows(&self) -> f64 {
        let own = self.poor(true);
        let with = |by: f64| {
            let mut w = self.clone();
            w.views.iter_mut().for_each(|v| v.zoom = (v.zoom + by).clamp(FOCAL.0.ln(), FOCAL.1.ln()));
            (w.from, w.hold) = (self.views[0].zoom + by, 1e-3);
            w.adjust(Free { focal: true, bend: true }, 25);
            w.poor(true) - own
        };
        let seen: usize = self.spots.iter().map(|s| s.seen.len()).sum();
        with(OTHER.ln()).min(with(-OTHER.ln())) * seen as f64 / own.max(1e-9)
    }

    /// `smooth` where it explains what was seen about as well.
    fn or_as_good(self, smooth: World) -> World {
        let ((error, fits), (off, still)) = (self.seen_well(), smooth.seen_well());
        if still > fits - 0.02 && off < 1.15 * error + 0.05 { smooth } else { self }
    }

    /// Adjusts the known views nearest to `v`, and what they see, to the rest as it is.
    fn adjust_near(&mut self, v: usize) {
        let mut on: Vec<usize> = (0..self.views.len()).filter(|k| self.known[*k]).collect();
        on.sort_by_key(|k| k.abs_diff(v));
        let far: Vec<usize> = on.iter().take(NEAR).rev().take(STAY).copied().collect();
        let mut known = vec![false; self.views.len()];
        on.iter().take(NEAR).for_each(|k| known[*k] = true);
        let there = |s: &Spot| s.x.is_some() && s.seen.iter().any(|t| known[t.view]);
        let which: Vec<usize> = (0..self.spots.len()).filter(|i| there(&self.spots[*i])).collect();
        let mut part = World {
            views: self.views.clone(),
            spots: which.iter().map(|i| self.spots[*i].clone()).collect(),
            known,
            stay: far,
            ..*self
        };
        part.adjust(Free { focal: false, bend: false }, 6);
        self.views = part.views;
        which.into_iter().zip(part.spots).for_each(|(i, s)| self.spots[i].x = s.x);
    }

    /// Adds the views that are not known, `most` at most, the nearest to those that are first.
    fn grow(&mut self, most: usize, goes: &dyn Fn() -> bool) -> bool {
        let mut refused = vec![false; self.views.len()];
        for added in 0..most {
            if !goes() {
                return false;
            }
            let next = (0..self.views.len())
                .filter(|v| !self.known[*v] && !refused[*v])
                .filter_map(|v| {
                    let near = (0..self.views.len()).filter(|k| self.known[*k]).min_by_key(|k| k.abs_diff(v))?;
                    Some((near.abs_diff(v), v, near))
                })
                .min();
            let Some((_, v, near)) = next else { break };
            if !self.add_view(v, near) {
                refused[v] = true;
                continue;
            }
            self.find_spots(8.0, false);
            let count = self.known.iter().filter(|k| **k).count();
            if count <= 6 || added % 4 == 3 {
                if count <= 2 * NEAR || count % NEAR < 4 {
                    self.adjust(Free { focal: count > 2, bend: false }, 6);
                } else {
                    self.adjust_near(v);
                }
                self.find_spots(6.0, false);
                refused.fill(false);
            }
        }
        self.adjust(Free { focal: true, bend: false }, 12);
        self.find_spots(4.0, true);
        true
    }

    /// The path as smooth as what was seen allows: each camera is held by the points it sees, as
    /// sure as they make it, and by its neighbours, as sure as the path as a whole is even. Where
    /// many points are seen that changes nothing to speak of; where few are, it no longer trembles.
    fn smooth(&mut self, noise: f64) {
        let n = self.views.len();
        if n < 5 {
            return;
        }
        // How uneven it is: the middle one of its second differences, and where it is much more so
        // for a while (a camera that stands, then goes) as those there say.
        let uneven = |of: &dyn Fn(usize) -> V3| -> Vec<f64> {
            let all: Vec<f64> = (1..n - 1).map(|i| length(sub(add(of(i - 1), of(i + 1)), times(of(i), 2.0)))).collect();
            let usual = middle(all.clone());
            let most =
                |i: usize| all[i.saturating_sub(3)..(i + 4).min(all.len())].iter().fold(0.0, |a: f64, b| a.max(*b));
            (0..all.len()).map(|i| 1.0 / usual.max(0.3 * most(i)).powi(2).max(1e-14)).collect()
        };
        let turned = |i: usize| turn_of(&product(&self.views[i].turn, &transposed(&self.views[n / 2].turn)));
        let sure = [uneven(&turned), uneven(&|i| self.views[i].at), uneven(&|i| [self.views[i].zoom, 0.0, 0.0])];
        let mut parts: Vec<usize> = vec![0, 1, 2];
        parts.extend(self.does.moves.then_some([3, 4, 5]).into_iter().flatten());
        parts.extend(self.does.zooms.then_some(6));
        let d = parts.len();
        let size = n * d;
        // (A few thousand frames: only what is near the diagonal is kept in reach, in pieces.)
        const PIECE: usize = 240;
        if n > PIECE {
            let mut from = 0;
            while from < n {
                let to = (from + PIECE).min(n);
                let from_ = to.saturating_sub(PIECE);
                let views = |list: &[View]| list[from_..to].to_vec();
                let seen = |s: &Spot| Spot {
                    seen: s
                        .seen
                        .iter()
                        .filter(|t| (from_..to).contains(&t.view))
                        .map(|t| Sight { view: t.view - from_, ..*t })
                        .collect(),
                    ..s.clone()
                };
                let mut piece = World {
                    views: views(&self.views),
                    known: vec![true; to - from_],
                    spots: self.spots.iter().map(seen).filter(|s| !s.seen.is_empty()).collect(),
                    ..self.clone()
                };
                piece.smooth(noise);
                // (Its ends are its neighbours' to say.)
                let margin = 20;
                let first = if from_ == 0 { 0 } else { from_ + margin };
                let last = if to == n { n } else { to - margin };
                for i in first..last {
                    self.views[i] = piece.views[i - from_];
                }
                if to == n {
                    break;
                }
                from = to - 2 * margin;
            }
            return;
        }
        let mut per: Vec<Vec<(V3, [f64; 2])>> = vec![Vec::new(); n];
        for s in &self.spots {
            if let Some(x) = s.x {
                s.seen.iter().for_each(|t| per[t.view].push((x, t.at)));
            }
        }
        let weight = 1.0 / (noise * noise).max(1e-4);
        for _ in 0..2 {
            let (mut a, mut b) = (vec![0.0; size * size], vec![0.0; size]);
            for (i, list) in per.iter().enumerate() {
                for (x, at) in list {
                    let Some(s) = slopes(&self.views[i], self.bend, *x, *at) else { continue };
                    let w = weight / (1.0 + s.off[0].powi(2) + s.off[1].powi(2));
                    for c in 0..2 {
                        for (r, p) in parts.iter().enumerate() {
                            b[i * d + r] -= w * s.view[c][*p] * s.off[c];
                            for (q, z) in parts[..=r].iter().enumerate() {
                                a[(i * d + r) * size + i * d + q] += w * s.view[c][*p] * s.view[c][*z];
                            }
                        }
                    }
                }
            }
            for i in 1..n - 1 {
                // The turns are counted from the middle one's, so that small steps add up.
                let to = transposed(&self.views[i].turn);
                let near = |j: usize| turn_of(&product(&self.views[j].turn, &to));
                let bow = add(near(i - 1), near(i + 1));
                let place = sub(add(self.views[i - 1].at, self.views[i + 1].at), times(self.views[i].at, 2.0));
                let zoom = self.views[i - 1].zoom + self.views[i + 1].zoom - 2.0 * self.views[i].zoom;
                let off = [bow[0], bow[1], bow[2], place[0], place[1], place[2], zoom];
                for (r, p) in parts.iter().enumerate() {
                    let k = sure[p / 3][i - 1];
                    let row = [(i - 1, 1.0), (i, -2.0), (i + 1, 1.0)];
                    for (j, u) in row {
                        b[j * d + r] -= k * u * off[*p];
                        for (m, v) in row {
                            if m <= j {
                                a[(j * d + r) * size + m * d + r] += k * u * v;
                            }
                        }
                    }
                }
            }
            for i in 0..size {
                a[i * size + i] += 1e-9;
            }
            if !linear(&mut a, &mut b, 3 * d) {
                return;
            }
            for (i, v) in self.views.iter_mut().enumerate() {
                let mut by = [0.0; 7];
                parts.iter().enumerate().for_each(|(r, p)| by[*p] = b[i * d + r]);
                *v = v.stepped(&by);
            }
        }
    }
}

fn threads(n: usize) -> usize {
    if n < 64 { 1 } else { 4 }
}

/// `f` of each of `list`, on a few threads when there are many.
fn in_parts<T: Sync, R: Send>(list: &[T], f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    if threads(list.len()) == 1 {
        return list.iter().map(f).collect();
    }
    let f = &f;
    std::thread::scope(|s| {
        let parts = list.chunks(list.len().div_ceil(4));
        let work: Vec<_> = parts.map(|p| s.spawn(move || p.iter().map(f).collect::<Vec<R>>())).collect();
        work.into_iter().flat_map(|w| w.join().expect("a sum ends")).collect()
    })
}

fn middle(mut list: Vec<f64>) -> f64 {
    if list.is_empty() {
        return 0.0;
    }
    let at = list.len() / 2;
    *list.select_nth_unstable_by(at, f64::total_cmp).1
}

/// The frames to begin with: from one to the next the picture moves by a fortieth of its width, or a
/// good part of what was seen is gone; and never far apart.
fn keys(trails: &[Trail], frames: usize) -> Vec<usize> {
    let mut step = 24.0;
    loop {
        let mut out = vec![0];
        let mut from = 0;
        while from + 1 < frames {
            let live: Vec<&Trail> = trails.iter().filter(|t| t.get(from).is_some()).collect();
            let mut next = from + 1;
            for f in from + 1..(from + 25).min(frames) {
                let moved: Vec<f64> =
                    live.iter().filter_map(|t| Some(square(t.get(from)?, t.get(f)?).sqrt())).collect();
                next = f;
                if moved.len() * 10 < live.len() * 7 || middle(moved) > step {
                    break;
                }
            }
            out.push(next);
            from = next;
        }
        if out.len() <= 7 && frames > 8 && step > 3.0 {
            step /= 1.6;
            continue;
        }
        if out.len() > KEYS {
            // (A long shot: evenly fewer.)
            let n = out.len() - 1;
            out = (0..KEYS).map(|i| out[i * n / (KEYS - 1)]).collect();
        }
        return out;
    }
}

/// Two keys to begin a world with, the best first: much of what one shows is in the other, moved in a
/// way that no turning explains.
fn beginnings(spots: &[Spot], count: usize, focal: f64) -> Vec<(usize, usize)> {
    let mut found: Vec<(f64, usize, usize)> = Vec::new();
    for a in 0..count {
        for b in a + 1..(a + 13).min(count) {
            let both = in_both(spots, a, b);
            if both.len() < COMMON {
                continue;
            }
            let view = View::begin(focal);
            let seen: Vec<(V3, [f64; 2])> = both.iter().map(|(_, p, q)| (view.ray(0.0, *p), *q)).collect();
            let turned = view.settled(&seen, 0.0, Does { moves: false, zooms: false }, 4.0).0;
            let off = seen.iter().map(|(x, q)| turned.sees(0.0, *x).map_or(100.0, |p| square(p, *q).sqrt()));
            let parallax = middle(off.collect());
            found.push((parallax.min(30.0) * (both.len() as f64).min(120.0).sqrt(), a, b));
        }
    }
    found.sort_by(|a, b| b.0.total_cmp(&a.0));
    let mut out: Vec<(usize, usize)> = Vec::new();
    let near = count.div_ceil(6);
    for (_, a, b) in found {
        if out.iter().all(|(c, d)| a.abs_diff(*c) + b.abs_diff(*d) > near) {
            out.push((a, b));
            if out.len() == 3 {
                break;
            }
        }
    }
    out
}

fn in_both(spots: &[Spot], a: usize, b: usize) -> Vec<(usize, [f64; 2], [f64; 2])> {
    let of = |(i, s): (usize, &Spot)| {
        let at = |v: usize| s.seen.iter().find(|s| s.view == v).map(|s| s.at);
        Some((i, at(a)?, at(b)?))
    };
    spots.iter().enumerate().filter_map(of).collect()
}

/// The world of the two views `a` and `b`, for a focal length.
fn two_views(world: &World, a: usize, b: usize, chance: &mut Chance) -> Option<World> {
    let focal = world.views[a].focal();
    let both = in_both(&world.spots, a, b);
    let rays: Vec<(V3, V3)> =
        both.iter().map(|(_, p, q)| ([p[0] / focal, p[1] / focal, 1.0], [q[0] / focal, q[1] / focal, 1.0])).collect();
    if rays.len() < COMMON {
        return None;
    }
    // How far off the line it should be on each point is, at most 2 pixels.
    let poor = |e: &M3| -> f64 {
        let columns = transposed(e);
        rays.iter()
            .map(|(p, q)| {
                let (l, m) = (apply(e, *p), apply(&columns, *q));
                let d = dot(*q, l);
                let slope = l[0] * l[0] + l[1] * l[1] + m[0] * m[0] + m[1] * m[1];
                (d * d / slope.max(1e-30) * (focal / PIXEL).powi(2)).min(4.0)
            })
            .sum()
    };
    let mut best: Option<(f64, M3)> = None;
    for _ in 0..150 {
        let mut pick = [0usize; 5];
        for i in 0..5 {
            pick[i] = chance.below(rays.len());
            if pick[..i].contains(&pick[i]) {
                pick[i] = (pick[i] + 1) % rays.len();
            }
        }
        for e in five_points(&pick.map(|i| rays[i])) {
            let p = poor(&e);
            if best.as_ref().is_none_or(|b| p < b.0) {
                best = Some((p, e));
            }
        }
    }
    let (_, e) = best?;
    // The one of the four with the scene before both cameras.
    let ahead = |(r, t): &(M3, V3)| -> usize {
        let at = times(back(r, *t), -1.0);
        let before = |(p, q): &&(V3, V3)| {
            let rays = [([0.0; 3], unit(*p)), (at, unit(back(r, *q)))];
            let Some((x, _)) = meet(&rays) else { return false };
            x[2] > 0.0 && apply(r, sub(x, at))[2] > 0.0
        };
        rays.iter().filter(before).count()
    };
    let (r, t) = cameras_of(&e).into_iter().max_by_key(ahead)?;
    let mut w = world.clone();
    w.views[b] = View { turn: r, at: times(back(&r, t), -1.0), ..w.views[a] };
    (w.known[a], w.known[b]) = (true, true);
    w.find_spots(4.0, false);
    w.adjust(Free { focal: false, bend: false }, 8);
    w.find_spots(4.0, true);
    (w.spots.iter().filter(|s| s.x.is_some()).count() >= LEAST).then_some(w)
}

/// The keys' world for what a camera `does`.
fn hypothesis(
    does: Does,
    spots: &[Spot],
    count: usize,
    wanted: Wanted,
    good: f64,
    goes: &dyn Fn() -> bool,
) -> Result<Option<World>, Refused> {
    let known = wanted.focal;
    let focals = match (known, wanted.about) {
        (Some(f), _) => vec![f],
        (_, Some(f)) => vec![f, f * 1.3],
        _ => FOCALS.to_vec(),
    };
    // It begins with some of what is seen from the views `on`: enough to tell which one is right.
    let empty = |f: f64, on: &[usize]| {
        let there = |s: &&Spot| on.iter().all(|v| s.seen.iter().any(|t| t.view == *v));
        let some: Vec<Spot> = spots.iter().filter(there).cloned().collect();
        let every = some.len().div_ceil(FIRST).max(1);
        let some: Vec<Spot> = some.into_iter().step_by(every).collect();
        World::new(does, count, &some, f, known.is_some())
    };
    let mut begun: Vec<(f64, World)> = Vec::new();
    if does.moves {
        let mut chance = Chance(0x9e37_79b9_7f4a_7c15);
        for (a, b) in beginnings(spots, count, known.or(wanted.about).unwrap_or(1.2)) {
            for f in &focals {
                if !goes() {
                    return Err(Refused::Cancelled);
                }
                let Some(mut w) = two_views(&empty(*f, &[a, b]), a, b, &mut chance) else { continue };
                w.grow(5, goes);
                begun.push((w.poor(false), w));
            }
        }
    } else {
        let start = count / 2;
        for f in &focals {
            let mut w = empty(*f, &[start]);
            w.known[start] = true;
            w.find_spots(8.0, false);
            w.grow(6, goes);
            begun.push((w.poor(false), w));
        }
    }
    begun.sort_by(|a, b| a.0.total_cmp(&b.0));
    begun.iter().for_each(|(poor, w)| {
        log::trace!(
            "camera begun: from {:.2}, {poor:.3}, {} points, {} keys",
            w.from.exp(),
            w.spots.iter().filter(|s| s.x.is_some()).count(),
            w.known.iter().filter(|k| **k).count()
        );
    });
    let mut best: Option<(f64, World)> = None;
    // (A few of them, of other focal lengths: where they lead tells them apart.)
    let (least, most) = match (does.moves, does.zooms) {
        _ if count > 2 * NEAR => (1, 2),
        (false, _) => (1, 1),
        (true, false) => (2, 4),
        (true, true) => (4, 4),
    };
    let mut grown: Vec<f64> = Vec::new();
    for (_, mut w) in begun {
        let zoom = if does.zooms { w.from } else { w.views[w.known.iter().position(|k| *k).unwrap_or(0)].zoom };
        if grown.iter().any(|z| (z - zoom).abs() < 0.15) {
            continue;
        }
        grown.push(zoom);
        w.spots = spots.to_vec();
        w.find_spots(4.0, false);
        if !w.grow(count, goes) {
            return Err(Refused::Cancelled);
        }
        w.hold = LOOSE;
        w.adjust(Free { focal: true, bend: true }, 25);
        w.find_spots(3.0, true);
        w.adjust(Free { focal: true, bend: true }, 40);
        let poor = w.poor(true);
        log::debug!("camera: from {:.3} to {:.3}: {poor:.3}", zoom.exp(), w.views[count / 2].focal());
        if best.as_ref().is_none_or(|b| poor < b.0) {
            best = Some((poor, w));
        }
        if grown.len() >= if poor < good { least } else { most } {
            break;
        }
    }
    Ok(best.map(|b| b.1))
}

/// The simplest of the hypotheses that explains the keys about as well as the best.
fn choose(
    spots: &[Spot],
    count: usize,
    wanted: Wanted,
    noise: f64,
    goes: &dyn Fn() -> bool,
) -> Result<Option<(World, bool)>, Refused> {
    let known = wanted.focal;
    let mut tried: Vec<(f64, World)> = Vec::new();
    // One that only turns and explains most of it, with how much.
    let mut turning: Option<(f64, World)> = None;
    // How much one that turns and does not zoom explains.
    let mut plain = 0.0;
    // As good as a perfect one: nothing else need be tried.
    let good = 1.2 * counts(2.0 * noise * noise, 1.0) + 0.005;
    let near = (2.6 * noise).max(0.4);
    for (moves, zooms) in [(false, false), (false, true), (true, false), (true, true)] {
        // (A focal length that is known does not change.)
        if zooms && known.is_some() || wanted.moves.is_some_and(|m| m != moves) {
            continue;
        }
        let Some(w) = hypothesis(Does { moves, zooms }, spots, count, wanted, good, goes)? else { continue };
        let poor = w.poor(true);
        let fits = w.fitting(near);
        log::debug!(
            "camera: moves {moves}, zooms {zooms}: {poor:.3} (good {good:.3}), fits {fits:.2}, focal {:.3}, bend {:.3}",
            w.views[count / 2].focal(),
            w.bend
        );
        if !moves && !zooms {
            plain = fits;
        }
        // Where most of what is seen says that the camera only turns, it does: then the rest moves by
        // itself (and would, for a camera that goes along with it, look like the scene).
        // (That a move is no zoom as well is only seen beside one that is.)
        // (But where it leaves more than a little over, what is left may be what is near, and the
        // rest far away: a slider, a boat. Then a camera that moves explains that too.)
        let turns = !moves && fits > MOST;
        if (poor < good && (!moves || known.is_some())) || (turns && (fits > 1.0 - LEFT || wanted.moves.is_some())) {
            let tripod = moves && (turning.is_some() || plain > PERHAPS);
            return Ok(Some((w, tripod)));
        }
        match &turning {
            Some((had, _)) if moves && fits > had + BETTER * (1.0 - had) => {}
            // (Nor will one that zooms as well.)
            Some((had, w)) if moves && !w.does.zooms && fits < had + 0.05 => break,
            Some(_) if moves => continue,
            _ if turns => {
                turning = turning.filter(|t| t.0 + 0.02 > fits).or(Some((fits, w)));
                continue;
            }
            _ => {}
        }
        tried.push((poor, w));
    }
    let tripod = turning.is_some() || plain > PERHAPS;
    if let Some((had, w)) = turning
        && !tried.iter().any(|t| t.1.does.moves && t.1.fitting(near) > had + BETTER * (1.0 - had))
    {
        return Ok(Some((w, false)));
    }
    Ok(simplest(tried, near).map(|w| (tripod && w.does.moves, w)).map(|(t, w)| (w, t)))
}

/// The first of what was tried, the simplest first, that explains about as much as the best.
fn simplest(mut tried: Vec<(f64, World)>, near: f64) -> Option<World> {
    // (A zoom that has fewer points fit than none was found with what moves by itself: a bus close by.)
    let straight = tried.iter().filter(|t| t.1.does.moves && !t.1.does.zooms).map(|t| t.1.fitting(near));
    let straight = straight.fold(0.0, f64::max);
    tried.retain(|(_, w)| !(w.does.moves && w.does.zooms) || w.fitting(near) + 0.05 > straight);
    let least = tried.iter().map(|t| t.0).fold(f64::MAX, f64::min);
    tried.into_iter().find(|(p, _)| *p <= least * 1.12 + 0.005).map(|t| t.1)
}

/// How exactly the points were followed, pixels of 960: how uneven each one's way is, without what all
/// of them do.
fn noise_of(trails: &[Trail], frames: usize) -> f64 {
    let mut all = Vec::new();
    // (Where the picture stands a codec repeats it, and nothing is off: that says nothing of the rest.)
    let mut still = Vec::new();
    for f in 1..frames.saturating_sub(1) {
        let of = |t: &Trail| -> Option<[f64; 2]> {
            let (a, b, c) = (t.get(f - 1)?, t.get(f)?, t.get(f + 1)?);
            Some([a[0] + c[0] - 2.0 * b[0], a[1] + c[1] - 2.0 * b[1]])
        };
        let list: Vec<[f64; 2]> = trails.iter().filter_map(of).collect();
        let by = middle(trails.iter().filter_map(|t| Some(square(t.get(f - 1)?, t.get(f + 1)?).sqrt())).collect());
        let to = if by > 0.1 { &mut all } else { &mut still };
        for c in 0..2 {
            let mid = middle(list.iter().map(|v| v[c]).collect());
            to.extend(list.iter().map(|v| (v[c] - mid).abs()));
        }
    }
    if all.is_empty() {
        all = still;
    }
    1.48 * middle(all) / 6f64.sqrt() / PIXEL
}

/// How the camera of `frames` pictures moved that show `trails`. `goes` says now and then whether to
/// go on.
pub(crate) fn solve(
    trails: &[Trail],
    frames: usize,
    wanted: Wanted,
    goes: &dyn Fn() -> bool,
) -> Result<Solved, Refused> {
    // Every frame must have something in common with the next.
    for f in 1..frames {
        let through = trails.iter().filter(|t| t.first < f && t.first + t.at.len() > f).count();
        if through < LEAST {
            return Err(Refused::Lost(f));
        }
        // (Those that begin in the frame before are none to go by yet.)
        let old = trails.iter().filter(|t| t.first + 1 < f && t.first + t.at.len() >= f);
        let (all, on) = old.fold((0, 0), |(all, on), t| (all + 1, on + usize::from(t.first + t.at.len() > f)));
        if all >= LEAST && (on as f64) < GOES_ON * all as f64 {
            return Err(Refused::Cut(f));
        }
    }
    let moved = |t: &Trail| {
        let of = |p: &[f64; 2]| square(*p, t.at[0]).sqrt();
        t.at.iter().map(of).fold(0.0, f64::max)
    };
    let mut far: Vec<f64> = trails.iter().filter(|t| t.at.len() >= frames.min(8)).map(moved).collect();
    far.sort_by(f64::total_cmp);
    if far.is_empty() {
        return Err(Refused::Lost(0));
    }
    let noise = noise_of(trails, frames);
    if far[far.len() / 2] < 0.5 + 4.0 * noise {
        return Err(Refused::Still);
    }

    let keys = keys(trails, frames);
    let sights = |t: &Trail, on: &[usize]| -> Arc<[Sight]> {
        let of = |(view, f): (usize, &usize)| Some(Sight { view, at: t.get(*f)? });
        on.iter().enumerate().filter_map(of).collect()
    };
    // (Keys that were made fewer have to share enough of the scene still, three that follow one another.)
    let at = |f: usize| trails.iter().filter(move |t| t.get(f).is_some());
    let share =
        |w: &[usize]| at(w[0]).filter(|t| t.get(w[2]).is_some()).count() as f64 / at(w[1]).count().max(1) as f64;
    let least = keys.windows(3).map(share).fold(1.0, f64::min);
    log::debug!("camera: {} keys, three share {least:.2}", keys.len());
    if keys.len() == KEYS && least < SHARED {
        return Err(Refused::Long);
    }
    let mut spots: Vec<Spot> = trails
        .iter()
        .enumerate()
        .map(|(trail, t)| Spot { trail, seen: sights(t, &keys), x: None })
        .filter(|s| s.seen.len() >= 3.min(keys.len()))
        .collect();
    if spots.len() > SPOTS {
        // (The longest; every key keeps some.)
        spots.sort_by_key(|s| std::cmp::Reverse(s.seen.len()));
        let mut have = vec![0; keys.len()];
        let mut left = SPOTS;
        spots.retain(|s| {
            let wanted = left > 0 || s.seen.iter().any(|t| have[t.view] < 40);
            if wanted {
                s.seen.iter().for_each(|t| have[t.view] += 1);
                left = left.saturating_sub(1);
            }
            wanted
        });
    }
    let unclear = Refused::Unclear(f64::MAX, 0.0);
    let (world, tripod) = choose(&spots, keys.len(), wanted, noise, goes)?.ok_or(unclear)?;
    let poor = world.poor(true);
    if poor > 1.6 {
        return Err(Refused::Unclear(poor.sqrt() * PIXEL, world.fitting(FITS)));
    }
    if let Some(v) = world.known.iter().position(|k| !k) {
        return Err(Refused::Lost(keys[v]));
    }
    let lens = if !world.does.moves || wanted.focal.is_some() {
        Lens::Sure
    } else {
        let worse = world.lens_shows();
        log::debug!("camera: another focal length is worse by {worse:.0}");
        if worse > WORSE { Lens::Sure } else { Lens::Unsure }
    };
    // (Who says that it moved is not asked.)
    let asks = |tripod: bool, stands: f64| tripod || wanted.moves.is_none() && stands > STANDS;
    // (Then the file's own word is better than none.)
    if let (Lens::Unsure, Some(focal)) = (lens, wanted.about) {
        let known = Wanted { focal: Some(focal), moves: Some(true), ..wanted };
        match solve(trails, frames, known, goes) {
            Ok(s) => return Ok(Solved { lens: Lens::File, tripod: asks(tripod, s.stands), ..s }),
            Err(Refused::Cancelled) => return Err(Refused::Cancelled),
            Err(_) => {}
        }
    }

    // Every frame: from between its keys, by the points; then the points by every frame.
    let mut views = Vec::with_capacity(frames);
    for w in keys.windows(2) {
        let i = views.iter().len();
        let n = keys.iter().position(|k| *k == w[0]).unwrap_or(0);
        let (a, b) = (&world.views[n], &world.views[n + 1]);
        let turned = turn_of(&product(&b.turn, &transposed(&a.turn)));
        for f in i..w[1] {
            let u = (f - w[0]) as f64 / (w[1] - w[0]) as f64;
            views.push(View {
                turn: product(&turn(times(turned, u)), &a.turn),
                at: add(a.at, times(sub(b.at, a.at), u)),
                zoom: a.zoom + (b.zoom - a.zoom) * u,
            });
        }
    }
    views.extend(world.views.last());
    views.truncate(frames);
    let mut place = vec![None; trails.len()];
    world.spots.iter().for_each(|s| place[s.trail] = s.x);
    let every: Vec<usize> = (0..frames).collect();
    let all = trails.iter().enumerate().map(|(trail, t)| Spot { trail, seen: sights(t, &every), x: place[trail] });
    let mut full = World { views, known: vec![true; frames], spots: all.collect(), ..world };
    for round in 0..3 {
        if !goes() {
            return Err(Refused::Cancelled);
        }
        // (What each frame sees: where it is, and where it is seen.)
        type Sees = Vec<(V3, [f64; 2])>;
        let per: Vec<Sees> = {
            let mut per = vec![Vec::new(); frames];
            for s in &full.spots {
                if let Some(x) = s.x {
                    s.seen.iter().for_each(|t| per[t.view].push((x, t.at)));
                }
            }
            per
        };
        let list: Vec<(View, &Sees)> = full.views.iter().copied().zip(&per).collect();
        let (bend, does) = (full.bend, full.does);
        let next =
            in_parts(&list, |(v, seen)| if seen.len() < LEAST { *v } else { v.settled(seen, bend, does, 1.0).0 });
        full.views = next;
        full.find_spots(if round == 0 { 3.0 } else { 2.0 }, true);
    }
    if frames <= AT_ONCE {
        full.adjust(Free { focal: true, bend: true }, 6);
        full.find_spots(2.0, true);
    }
    // (A path that is smoother than what was seen is not kept.)
    let mut smooth = full.clone();
    smooth.smooth(full.seen_well().0);
    let mut full = full.or_as_good(smooth);
    full.find_spots(1.5, true);
    let (error, fits) = full.seen_well();
    let of = |s: &Spot| {
        let x = s.x?;
        Some(Point { at: x, trail: s.trail, error: full.off(s, x).sqrt() * PIXEL })
    };
    let points: Vec<Point> = full.spots.iter().filter_map(of).collect();
    if error > 1.5 || fits < 0.25 || points.len() < 2 * LEAST {
        return Err(Refused::Unclear(error * PIXEL, fits));
    }
    let (f, on) = full.holds();
    log::debug!("camera: {on} points that fit go on to frame {f}, the fewest");
    if on < LEAST {
        return Err(Refused::Apart(f));
    }
    let stands = if full.does.moves { full.stands() } else { 0.0 };
    log::debug!("camera: one that stands and turns so explains {stands:.2}, asked {tripod}");
    let (does, bend, error) = (full.does, full.bend, error * PIXEL);
    Ok(Solved { does, views: full.views, bend, points, error, fits, lens, tripod: asks(tripod, stands), stands })
}

/// Measuring a solved camera against the true one.
#[cfg(test)]
pub(crate) mod truth {
    use super::*;

    /// The true camera of a frame: from the world to the camera, where it is, its focal length.
    pub type True = (M3, V3, f64);

    #[derive(Debug)]
    pub struct Off {
        /// The mean and largest error of the turn, degrees.
        pub turn: [f64; 2],
        /// The mean error of the direction it moves in, degrees (weighed by how far it goes).
        pub direction: f64,
        /// The mean and largest error of the place, percent of the length of the path.
        pub place: [f64; 2],
        /// The mean error of the focal length, percent.
        pub focal: f64,
    }

    /// How far off `views` are, once turned, moved and scaled onto the truth as a whole.
    pub fn off(views: &[View], truth: &[True]) -> Off {
        assert_eq!(views.len(), truth.len());
        let n = views.len() as f64;
        // From the solved world to the true one: the middle of what each frame says.
        let mut sum = [[0.0; 3]; 3];
        for (v, t) in views.iter().zip(truth) {
            let r = product(&transposed(&t.0), &v.turn);
            (0..3).for_each(|i| sum[i] = add(sum[i], r[i]));
        }
        let to = straightened(&sum);
        let mean = |list: &mut dyn Iterator<Item = V3>| times(list.fold([0.0; 3], add), 1.0 / n);
        let mine: Vec<V3> = views.iter().map(|v| apply(&to, v.at)).collect();
        let (a, b) = (mean(&mut mine.iter().copied()), mean(&mut truth.iter().map(|t| t.1)));
        let (mut both, mut own) = (0.0, 0.0);
        for (m, t) in mine.iter().zip(truth) {
            both += dot(sub(*m, a), sub(t.1, b));
            own += dot(sub(*m, a), sub(*m, a));
        }
        let scale = if own > 0.0 { both / own } else { 1.0 };
        let mine: Vec<V3> = mine.iter().map(|m| add(b, times(sub(*m, a), scale))).collect();
        let path: f64 = truth.windows(2).map(|w| length(sub(w[1].1, w[0].1))).sum();
        let turns: Vec<f64> = views
            .iter()
            .zip(truth)
            .map(|(v, t)| {
                let r = product(&product(&t.0, &to), &transposed(&v.turn));
                length(turn_of(&r)).to_degrees()
            })
            .collect();
        let places: Vec<f64> =
            mine.iter().zip(truth).map(|(m, t)| 100.0 * length(sub(*m, t.1)) / path.max(1e-9)).collect();
        let (mut direction, mut gone) = (0.0, 0.0);
        let far = (views.len() / 6).max(1);
        for i in far..views.len() {
            let (p, q) = (sub(mine[i], mine[i - far]), sub(truth[i].1, truth[i - far].1));
            let l = length(q);
            direction += l * length(cross(unit(p), unit(q))).atan2(dot(unit(p), unit(q))).to_degrees();
            gone += l;
        }
        let mean = |l: &[f64]| l.iter().sum::<f64>() / n;
        let most = |l: &[f64]| l.iter().copied().fold(0.0, f64::max);
        Off {
            turn: [mean(&turns), most(&turns)],
            direction: if gone > 0.0 { direction / gone } else { 0.0 },
            place: if path > 0.0 { [mean(&places), most(&places)] } else { [0.0; 2] },
            focal: views.iter().zip(truth).map(|(v, t)| 100.0 * (v.focal() / t.2 - 1.0).abs()).sum::<f64>() / n,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::truth::{Off, True, off};
    use super::*;

    /// A room: a floor, a wall far behind, and things that stand about; and somebody who walks
    /// through it, who is `crowd` of its points.
    struct Room {
        points: Vec<V3>,
        walks: usize,
    }

    fn room(chance: &mut Chance, crowd: f64) -> Room {
        let mut any = |a: f64, b: f64| a + (b - a) * chance.below(1_000_000) as f64 / 1e6;
        let mut points = Vec::new();
        for i in 0..700 {
            points.push(match i % 5 {
                0 | 1 => [any(-8.0, 8.0), 1.5, any(-3.0, 13.0)],
                2 => [any(-12.0, 12.0), any(-3.0, 1.5), 14.0],
                _ => {
                    let (x, z) = ((any(-3.0, 3.0)).round() * 2.0 + 0.7, any(1.0, 5.0).round() * 2.0);
                    [x + any(-0.4, 0.4), any(0.0, 1.5), z + any(-0.4, 0.4)]
                }
            });
        }
        let walks = (points.len() as f64 * crowd) as usize;
        (0..walks).for_each(|_| points.push([any(-0.5, 0.5), any(-0.5, 1.4), any(-0.2, 0.2)]));
        Room { points, walks }
    }

    /// The trails of a room for a camera, each place `noise` pixels of 960 off, in stretches of at
    /// most `long` frames.
    fn film(room: &Room, path: &[True], bend: f64, noise: f64, long: usize) -> Vec<Trail> {
        let mut chance = Chance(99);
        let mut any = || {
            let sum: f64 = (0..6).map(|_| chance.below(1_000_000) as f64 / 1e6).sum();
            (sum - 3.0) * 2f64.sqrt()
        };
        let mut out = Vec::new();
        for (i, p) in room.points.iter().enumerate() {
            let mut open: Option<Trail> = None;
            for (f, (turned, at, focal)) in path.iter().enumerate() {
                let mut p = *p;
                if i + room.walks >= room.points.len() {
                    let t = f as f64 / 24.0;
                    // (Nobody is stiff: each part swings by itself.)
                    let swing = |k: f64| 0.06 * (t * (5.0 + k % 4.0) + k).sin();
                    let n = i as f64;
                    p = add(p, [-2.5 + 1.8 * t + swing(n), swing(1.7 * n), 3.0 + 0.3 * t + swing(2.3 * n)]);
                }
                let v = View { turn: *turned, at: *at, zoom: focal.ln() };
                let seen = v.sees(bend, p).filter(|q| q[0].abs() < 0.5 && q[1].abs() < 0.28);
                if open.as_ref().is_some_and(|t| t.at.len() >= long + i % 17) {
                    out.extend(open.take());
                }
                match (seen, &mut open) {
                    (Some(q), o) => {
                        let q = [q[0] + any() * noise * PIXEL, q[1] + any() * noise * PIXEL];
                        o.get_or_insert_with(|| Trail { first: f, at: Vec::new() }).at.push(q);
                    }
                    (None, o) => out.extend(o.take()),
                }
            }
            out.extend(open);
        }
        out.retain(|t| t.at.len() > 2);
        out
    }

    fn look(at: V3, to: V3, roll: f64) -> M3 {
        let z = unit(sub(to, at));
        let x = unit(cross([0.0, 1.0, 0.0], z));
        product(&turn([0.0, 0.0, roll]), &[x, cross(z, x), z])
    }

    /// The share of what is seen in a film of `room` that stands still.
    fn stands(room: &Room, path: &[True], bend: f64) -> f64 {
        let seen = |r: &Room| film(r, path, bend, 0.0, 40).iter().map(|t| t.at.len()).sum::<usize>() as f64;
        let still = Room { points: room.points[..room.points.len() - room.walks].to_vec(), walks: 0 };
        seen(&still) / seen(room)
    }

    /// Solves a film with a known noise and a known share that stands still: the two numbers that are
    /// shown have to say those.
    fn solved(name: &str, path: &[True], bend: f64, crowd: f64, known: Option<f64>) -> (Solved, Off) {
        let room = room(&mut Chance(5), crowd);
        let noise = if crowd > 0.0 { 0.4 } else { 0.25 };
        let trails = film(&room, path, bend, noise, 40);
        let begun = std::time::Instant::now();
        let s = solve(&trails, path.len(), Wanted { focal: known, ..Default::default() }, &|| true)
            .unwrap_or_else(|e| panic!("{name}: {e:?}"));
        let o = off(&s.views, path);
        println!(
            "{name}: {:?}, {:.3} px, {:.0} % fit, {} points, bend {:.3}, {o:.3?}, {:.1} s",
            s.does,
            s.error / PIXEL,
            100.0 * s.fits,
            s.points.len(),
            s.bend,
            begun.elapsed().as_secs_f64()
        );
        // (The mean of how far off a place is whose x and y each are `noise` off.)
        let error = noise * std::f64::consts::FRAC_PI_2.sqrt();
        assert!((s.error / PIXEL / error - 1.0).abs() < 0.1, "{} for {error}", s.error / PIXEL);
        let still = stands(&room, path, bend);
        assert!((s.fits - still).abs() < 0.05, "{} for {still}", s.fits);
        (s, o)
    }

    fn frames(n: usize, f: impl Fn(f64) -> True) -> Vec<True> {
        (0..n).map(|i| f(i as f64 / 24.0)).collect()
    }

    fn hand(t: f64) -> True {
        let shake = |k: f64| (t * 2.1 + k).sin() * 0.6 + (t * 5.3 + 2.0 * k).sin() * 0.4;
        let at = [-0.8 + 0.5 * t + 0.08 * shake(0.0), 0.06 * shake(1.0), -5.0 + 0.4 * t + 0.05 * shake(2.0)];
        (look(at, [0.3 + 0.15 * shake(3.0), 0.4 + 0.1 * shake(4.0), 8.0], 0.02 * shake(5.0)), at, 0.9)
    }

    fn by_hand(name: &str, bend: f64, crowd: f64, known: Option<f64>) {
        let (s, o) = solved(name, &frames(48, hand), bend, crowd, known);
        assert_eq!(s.does, Does { moves: true, zooms: false });
        assert!(o.turn[1] < 0.3 && o.direction < 2.0 && o.place[1] < 2.0 && o.focal < 3.0, "{o:?}");
        assert!((s.bend - bend).abs() < 0.03, "{}", s.bend);
        assert_eq!((s.lens, s.tripod), (Lens::Sure, false));
    }

    #[test]
    fn a_hand_held_camera_is_found() {
        by_hand("hand", 0.0, 0.0, None);
    }

    #[test]
    fn a_hand_held_camera_is_found_though_somebody_walks_through() {
        by_hand("person", 0.0, 0.25, None);
    }

    #[test]
    fn a_lens_that_bends_is_found() {
        by_hand("lens", -0.12, 0.0, None);
    }

    #[test]
    fn a_focal_length_that_is_known_stays() {
        by_hand("known", 0.0, 0.0, Some(0.9));
    }

    #[test]
    fn a_camera_on_a_tripod_turns_and_goes_nowhere() {
        let path = frames(48, |t| (look([0.0; 3], [-3.0 + 3.0 * t, 0.3 + 0.2 * t, 8.0], 0.0), [0.0, 0.0, -4.0], 1.2));
        let (s, o) = solved("turn", &path, 0.0, 0.2, None);
        assert_eq!(s.does, Does { moves: false, zooms: false });
        assert!(o.turn[1] < 0.3 && o.focal < 3.0, "{o:?}");
        assert!(s.views.iter().all(|v| v.at == [0.0; 3]));
        let still = frames(24, |_| (ONE, [0.0; 3], 1.0));
        let trails = film(&room(&mut Chance(5), 0.2), &still, 0.0, 0.2, 40);
        assert_eq!(solve(&trails, 24, Wanted::default(), &|| true).unwrap_err(), Refused::Still);
    }

    #[test]
    fn a_zoom_on_a_tripod_is_no_move() {
        let zoom = |t: f64| 0.8 + 0.25 * t;
        let turns = frames(48, |t| (look([0.0; 3], [-2.0 + t, 0.3, 8.0], 0.0), [0.0, 0.0, -4.0], zoom(t)));
        let (s, o) = solved("zoom, turning", &turns, 0.0, 0.0, None);
        assert_eq!(s.does, Does { moves: false, zooms: true });
        assert!(o.turn[1] < 0.5 && o.focal < 6.0, "{o:?}");
    }

    #[test]
    fn a_camera_that_moves_and_zooms_is_found() {
        let zoom = |t: f64| 0.8 + 0.25 * t;
        let moves = frames(48, |t| {
            let (_, at, _) = hand(t);
            (look(at, [0.3, 0.4, 8.0], 0.0), at, zoom(t))
        });
        let (s, o) = solved("zoom, moving", &moves, 0.0, 0.0, None);
        assert_eq!(s.does, Does { moves: true, zooms: true });
        assert!(o.turn[1] < 0.5 && o.focal < 4.0 && o.place[1] < 4.0, "{o:?}");
    }

    #[test]
    fn what_cannot_be_solved_is_refused() {
        // Every point goes its own way.
        let mut chance = Chance(3);
        let mut any = || chance.below(1000) as f64 / 1000.0 - 0.5;
        let wild: Vec<Trail> = (0..150)
            .map(|_| {
                let (p, v) = ([any(), any() * 0.5], [any() * 0.03, any() * 0.03]);
                let turn = [any() * 0.01, any() * 0.01];
                Trail {
                    first: 0,
                    at: (0..30)
                        .map(|f| {
                            let (f, g) = (f as f64, (f as f64 - 15.0).powi(2) / 15.0);
                            [p[0] + v[0] * f + turn[0] * g, p[1] + v[1] * f + turn[1] * g]
                        })
                        .collect(),
                }
            })
            .collect();
        assert!(matches!(solve(&wild, 30, Wanted::default(), &|| true), Err(Refused::Unclear(..))));
        // A cut.
        let path = frames(40, hand);
        let mut cut = film(&room(&mut Chance(5), 0.0), &path, 0.0, 0.2, 60);
        for t in &mut cut {
            if t.first < 20 && t.first + t.at.len() > 20 {
                t.at.truncate(20 - t.first);
            }
        }
        assert_eq!(solve(&cut, 40, Wanted::default(), &|| true).unwrap_err(), Refused::Lost(20));
        // Too few points to say anything, though they fit.
        let turns = frames(24, |t| (look([0.0; 3], [t, 0.3, 8.0], 0.0), [0.0, 0.0, -4.0], 1.0));
        let few = film(&room(&mut Chance(5), 0.0), &turns, 0.0, 0.1, 60);
        let few: Vec<Trail> = few.into_iter().filter(|t| t.at.len() == 24).take(12).collect();
        assert_eq!(few.len(), 12);
        let known = Wanted { focal: Some(1.0), ..Default::default() };
        assert!(matches!(solve(&few, 24, known, &|| true), Err(Refused::Unclear(..))));
        assert_eq!(
            solve(&film(&room(&mut Chance(5), 0.0), &path, 0.0, 0.2, 60), 40, Wanted::default(), &|| false)
                .unwrap_err(),
            Refused::Cancelled
        );
    }

    const KNOWN: Wanted = Wanted { focal: Some(0.9), about: None, moves: None };

    #[test]
    fn another_shot_is_said_and_a_jump_within_one_is_not() {
        let own = |seed: u64, path: &[True]| film(&room(&mut Chance(seed), 0.0), path, 0.0, 0.2, 60);
        let mut both = own(5, &frames(20, hand));
        let other = frames(20, |t| (look([4.0, 0.0, 0.0], [2.0 + 0.4 * t, 0.5, 9.0], 0.0), [4.0, 0.0, 0.0], 0.9));
        // (A few points find something like themselves in the other shot.)
        let mut next: Vec<Trail> = own(6, &other).into_iter().map(|t| Trail { first: t.first + 20, ..t }).collect();
        let last = both.iter_mut().filter(|t| t.first + t.at.len() == 20);
        let some: Vec<&mut Trail> = last.enumerate().filter(|(i, _)| i % 7 == 0).map(|t| t.1).collect();
        assert!(some.len() > 2 * LEAST, "{}", some.len());
        for t in some {
            let i = next.iter().position(|n| n.first == 20).unwrap();
            t.at.extend(next.swap_remove(i).at);
        }
        both.extend(next);
        assert_eq!(solve(&both, 40, Wanted::default(), &|| true).unwrap_err(), Refused::Cut(20));
        // Six frames were taken out.
        let path = frames(40, |t| hand(if t < 20.0 / 24.0 { t } else { t + 0.25 }));
        let s = solve(&own(5, &path), 40, KNOWN, &|| true).unwrap();
        let o = off(&s.views, &path);
        assert!(o.turn[1] < 0.2 && o.place[1] < 1.0, "{o:?}");
    }

    #[test]
    fn a_camera_that_stands_for_a_while_is_found() {
        for goes_first in [false, true] {
            let begins = |f: usize| if goes_first { f.min(20) } else { f.saturating_sub(40) };
            let path: Vec<True> = (0..60).map(|f| hand(2.0 * begins(f) as f64 / 24.0)).collect();
            let mut trails = film(&room(&mut Chance(5), 0.0), &path, 0.0, 0.2, 200);
            // (A picture that is the same as the last is the same to the bit in a file.)
            for t in &mut trails {
                for i in 1..t.at.len() {
                    let f = t.first + i;
                    if begins(f) == begins(f - 1) {
                        t.at[i] = t.at[i - 1];
                    }
                }
            }
            // (How exactly they are followed is seen where it goes.)
            let noise = noise_of(&trails, 60);
            assert!((0.15..0.25).contains(&noise), "{noise}");
            let s = solve(&trails, 60, KNOWN, &|| true).unwrap_or_else(|e| panic!("{goes_first}: {e:?}"));
            let o = off(&s.views, &path);
            println!("goes first {goes_first}: {o:.3?}, {:.0} % fit", 100.0 * s.fits);
            assert!(o.turn[1] < 0.2 && o.place[1] < 2.0 && s.fits > 0.95, "{o:?}, {}", s.fits);
        }
    }

    /// What goes past a camera on `path` by itself, `fast` a second: it is seen as one that stands is by
    /// a camera that goes the other way.
    fn goes_past(points: Vec<V3>, path: &[True], fast: V3, share: f64, of: usize) -> Vec<Trail> {
        let own = |(f, (turned, at, focal)): (usize, &True)| (*turned, sub(*at, times(fast, f as f64 / 24.0)), *focal);
        let path: Vec<True> = path.iter().enumerate().map(own).collect();
        let mut trails = film(&Room { points, walks: 0 }, &path, 0.0, 0.25, 60);
        trails.truncate((share * of as f64 / (1.0 - share)) as usize);
        trails
    }

    fn cloud(seed: u64, n: usize, low: V3, high: V3) -> Vec<V3> {
        let mut chance = Chance(seed);
        let mut any = |k: usize| low[k] + (high[k] - low[k]) * chance.below(1_000_000) as f64 / 1e6;
        (0..n).map(|_| [any(0), any(1), any(2)]).collect()
    }

    #[test]
    fn a_van_that_crosses_before_a_tripod_is_asked_about_and_a_crowd_is_none() {
        let path = frames(32, |t| (look([0.0; 3], [0.9 * (t - 1.0), 0.4, 9.0], 0.0), [0.0; 3], 0.85));
        let mut place = cloud(3, 120, [-9.0, 1.5, 4.0], [9.0, 1.5, 16.0]);
        place.extend(cloud(4, 210, [-14.0, -4.0, 16.0], [14.0, 1.5, 17.0]));
        let still = film(&Room { points: place, walks: 0 }, &path, 0.0, 0.25, 60);
        let with = |focal: Option<f64>, moves: Option<bool>, more: Vec<Trail>| {
            let trails: Vec<Trail> = still.iter().cloned().chain(more).collect();
            let s = solve(&trails, 32, Wanted { moves, focal, about: None }, &|| true).unwrap();
            println!("{:?}, tripod {}, {:.0} % fit, {:.3?}", s.does, s.tripod, 100.0 * s.fits, off(&s.views, &path));
            s
        };
        // (With the lens known, as it takes much less then, but once.)
        for (share, focal) in [(0.15, None), (0.45, Some(0.85)), (0.65, Some(0.85))] {
            let van = || {
                goes_past(
                    cloud(6, 900, [-6.0, -0.8, 6.0], [-1.0, 1.4, 8.0]),
                    &path,
                    [1.9, 0.0, 0.25],
                    share,
                    still.len(),
                )
            };
            // A camera that moves explains all of it, and may be right.
            let s = with(focal, None, van());
            assert!(s.does.moves && s.tripod && s.fits > 0.95, "{share}");
            // Who says which it was is not asked again.
            let s = with(Some(0.85), Some(true), van());
            assert!(s.does.moves && !s.tripod);
            // (Of a van that is most of what is seen, one that only turns explains too little.)
            if share < 0.5 {
                let s = with(Some(0.85), Some(false), van());
                assert!(!s.does.moves && !s.tripod && off(&s.views, &path).turn[1] < 0.1);
            }
        }
        // People who each go their own way are no reason to move.
        let who = |k: usize| {
            let x = -5.0 + 1.2 * k as f64;
            let fast = if k.is_multiple_of(2) { 0.9 } else { -0.7 } + 0.05 * k as f64;
            goes_past(
                cloud(20 + k as u64, 60, [x, 0.0, 5.0], [x + 0.6, 1.5, 5.4]),
                &path,
                [fast, 0.0, 0.1 * k as f64 - 0.4],
                0.05,
                still.len(),
            )
        };
        let s = with(Some(0.85), None, (0..9).flat_map(who).collect());
        assert!(!s.does.moves && !s.tripod && s.fits < 0.85, "{:?}, {}", s.does, s.fits);
    }

    #[test]
    fn a_few_points_do_not_hold_two_halves_together() {
        let path = frames(40, hand);
        // Somebody close by hides all but twelve of the others for a moment, and is followed on; and
        // those twelve slip, each its own way.
        for slip in [0.0, 4.0] {
            let (mut trails, mut held) = (Vec::new(), 0);
            for t in film(&room(&mut Chance(5), 0.0), &path, 0.0, 0.2, 60) {
                let across = t.first < 20 && t.first + t.at.len() > 20;
                held += usize::from(across);
                let (a, b) = t.at.split_at(if across { 20 - t.first } else { t.at.len() });
                let (way, by) = (2.4 * held as f64, slip * PIXEL);
                let b = b.iter().map(|p| [p[0] + by * way.cos(), p[1] + by * way.sin()]);
                if across && held > 12 {
                    trails.push(Trail { first: t.first, at: a.to_vec() });
                    trails.push(Trail { first: 20, at: b.collect() });
                } else {
                    trails.push(Trail { first: t.first, at: a.iter().copied().chain(b).collect() });
                }
            }
            trails.retain(|t| t.at.len() > 2);
            // (No part of who goes by goes as another does.)
            for p in cloud(9, held, [-0.2, -0.2, 0.0], [0.2, 0.2, 6.0]) {
                let swing =
                    |f: usize| [0.03 * (0.4 * f as f64 + p[2]).sin(), 0.02 * (0.5 * f as f64 + 3.0 * p[2]).sin()];
                let of = |f: usize| [p[0] + swing(f)[0], p[1] + swing(f)[1]];
                trails.push(Trail { first: 14, at: (14..26).map(of).collect() });
            }
            let s = solve(&trails, 40, KNOWN, &|| true);
            match slip {
                0.0 => assert!(off(&s.unwrap().views, &path).place[1] < 1.0),
                _ => assert_eq!(s.err(), Some(Refused::Apart(20))),
            }
        }
    }

    /// A film as the camera that took it sees it, and `more` that goes by itself.
    fn as_it_was(path: &[True], more: Vec<Trail>) -> World {
        let trails: Vec<Trail> = film(&room(&mut Chance(5), 0.0), path, 0.0, 0.2, 60).into_iter().chain(more).collect();
        let seen = |t: &Trail| t.at.iter().enumerate().map(|(i, at)| Sight { view: t.first + i, at: *at }).collect();
        let spots: Vec<Spot> =
            trails.iter().enumerate().map(|(trail, t)| Spot { trail, seen: seen(t), x: None }).collect();
        let mut w = World::new(Does { moves: true, zooms: false }, path.len(), &spots, 0.9, false);
        w.views = path.iter().map(|(turn, at, focal)| View { turn: *turn, at: *at, zoom: focal.ln() }).collect();
        w.known = vec![true; path.len()];
        w
    }

    #[test]
    fn a_zoom_that_fits_fewer_points_is_none() {
        let path = frames(24, hand);
        let bus = goes_past(cloud(6, 900, [-1.5, -1.2, -1.0], [1.5, 1.2, 0.0]), &path, [2.5, 0.0, 0.0], 0.35, 600);
        let mut w = as_it_was(&path, bus);
        w.find_spots(3.0, true);
        // One that zooms goes a little with either: nothing is far off, and nothing fits.
        for (by, taken) in [(3.0, false), (0.2, true)] {
            let mut zoom = w.clone();
            zoom.does.zooms = true;
            zoom.views
                .iter_mut()
                .step_by(2)
                .for_each(|v| v.turn = product(&turn([by * PIXEL / 0.9, 0.0, 0.0]), &v.turn));
            println!("{by}: {} for {}", zoom.fitting(1.0), w.fitting(1.0));
            let tried = vec![(0.8, w.clone()), (0.6, zoom)];
            assert_eq!(simplest(tried, 1.0).unwrap().does.zooms, taken, "{by}");
        }
    }

    #[test]
    fn a_path_made_smooth_is_not_kept_where_it_fits_worse() {
        let mut w = as_it_was(&frames(24, hand), Vec::new());
        w.find_spots(3.0, true);
        // (A jolt of a pixel of 960 that is smoothed away, and one that nobody sees.)
        for (jolt, kept) in [(1.0, false), (0.05, true)] {
            let mut smooth = w.clone();
            smooth
                .views
                .iter_mut()
                .step_by(2)
                .for_each(|v| v.turn = product(&turn([jolt * PIXEL / 0.9, 0.0, 0.0]), &v.turn));
            let views = smooth.views.clone();
            assert_eq!(w.clone().or_as_good(smooth).views == views, kept, "{jolt}");
        }
    }

    #[test]
    fn a_lens_is_held_to_be_shorter_as_well_as_longer() {
        for (by, shown) in [(1.0, true), (OTHER, false), (1.0 / OTHER, false)] {
            // As it is explained by one that is `by` too long.
            let mut w = as_it_was(&frames(24, hand), Vec::new());
            w.views.iter_mut().for_each(|v| v.zoom += by.ln());
            w.find_spots(20.0, true);
            w.adjust(Free { focal: false, bend: false }, 25);
            assert_eq!(w.lens_shows() > WORSE, shown, "{by}");
        }
    }

    #[test]
    fn points_that_are_gone_at_once_are_no_cut() {
        // Grain: many points begin in every frame, and are not found again in the next.
        let path = frames(24, hand);
        let mut trails = film(&room(&mut Chance(5), 0.0), &path, 0.0, 0.2, 60);
        for f in 1..23 {
            trails.extend(
                cloud(f as u64, 1500, [-0.5, -0.28, 0.0], [0.5, 0.28, 0.0])
                    .iter()
                    .map(|p| Trail { first: f, at: vec![[p[0], p[1]]] }),
            );
        }
        let o = off(&solve(&trails, 24, KNOWN, &|| true).unwrap().views, &path);
        assert!(o.turn[1] < 0.3 && o.place[1] < 2.0, "{o:?}");
    }

    /// The points of a scene, of which `near` of a hundred stand near by and the rest far away.
    fn before_hills(near: usize) -> Room {
        let mut chance = Chance(8);
        let mut any = |a: f64, b: f64| a + (b - a) * chance.below(1_000_000) as f64 / 1e6;
        let points = (0..400).map(|i| match i % 100 < near {
            true => [any(-1.4, 1.8), any(0.4, 1.0), any(3.0, 4.5)],
            false => [any(-60.0, 60.0), any(-30.0, 8.0), any(110.0, 160.0)],
        });
        Room { points: points.collect(), walks: 0 }
    }

    #[test]
    fn what_is_near_shows_that_a_camera_slides() {
        let path = frames(40, |t| (ONE, [-0.4 + 0.5 * t, 0.0, 0.0], 0.9));
        for near in [10, 15, 30] {
            let s = solve(&film(&before_hills(near), &path, 0.0, 0.2, 60), 40, KNOWN, &|| true).unwrap();
            let o = off(&s.views, &path);
            println!("{near} % near: {:?}, {o:.3?}, {:.0} % fit", s.does, 100.0 * s.fits);
            assert!(s.does.moves && s.fits > 0.95 && o.place[1] < 2.0, "{near}: {:?} {o:?}", s.does);
        }
    }

    #[test]
    fn a_lens_that_the_pictures_do_not_show_is_no_guess() {
        // Straight on over flat ground: a longer lens and a steeper look are the same picture.
        let mut chance = Chance(4);
        let mut any = |a: f64, b: f64| a + (b - a) * chance.below(1_000_000) as f64 / 1e6;
        let ground = Room { points: (0..900).map(|_| [any(-14.0, 14.0), 8.0, any(-3.0, 26.0)]).collect(), walks: 0 };
        let path = frames(40, |t| (look([0.0; 3], [0.0, 8.0, 11.0], 0.0), [0.0, 0.0, 2.0 * t], 0.9));
        let trails = film(&ground, &path, 0.0, 0.2, 60);
        let moves = Wanted { moves: Some(true), ..Default::default() };
        let s = solve(&trails, 40, moves, &|| true).unwrap();
        assert_eq!(s.lens, Lens::Unsure, "{:.3}", s.views[0].focal());
        // The file's own word is taken then.
        let s = solve(&trails, 40, Wanted { about: Some(0.92), ..moves }, &|| true).unwrap();
        assert_eq!(s.lens, Lens::File);
        assert!((s.views[0].focal() - 0.92).abs() < 1e-9, "{}", s.views[0].focal());
        let o = off(&s.views, &path);
        assert!(o.turn[1] < 1.5 && o.place[1] < 1.0, "{o:?}");
        // And what is given is not doubted.
        assert_eq!(solve(&trails, 40, KNOWN, &|| true).unwrap().lens, Lens::Sure);
    }

    /// Points that go past, each for `long` frames.
    fn past(frames: usize, long: usize) -> Vec<Trail> {
        let mut chance = Chance(12);
        let mut any = || chance.below(1_000_000) as f64 / 1e6 - 0.5;
        let of = |i: usize| {
            let first = (i * long / 100).saturating_sub(long);
            let (x, y, fast) = (any(), 0.5 * any(), 0.004 + 0.003 * any());
            let at = (first..(first + long).min(frames)).map(|f| [x + fast * (f - first) as f64, y]).collect();
            Trail { first, at }
        };
        (0..(frames + long) * 100 / long).map(of).filter(|t| t.at.len() > 2).collect()
    }

    #[test]
    fn a_take_is_as_long_as_its_points_allow() {
        let trails = past(9000, 60);
        let list = keys(&trails, 9000);
        assert_eq!((list.len(), list[0], list[KEYS - 1]), (KEYS, 0, 8999));
        assert!(list.windows(2).all(|w| w[0] < w[1]));
        // (Keys 21 frames apart, and points that live for 80: nearly half is seen in three of them.)
        let refused = |n: usize, long: usize| solve(&past(n, long), n, KNOWN, &|| false).unwrap_err();
        assert_eq!(refused(9000, 80), Refused::Cancelled);
        assert_eq!(refused(9000, 45), Refused::Long);
    }

    /// A hall, and a camera that goes down it.
    fn down_a_hall(n: usize) -> (Room, Vec<True>) {
        let mut chance = Chance(9);
        let mut any = |a: f64, b: f64| a + (b - a) * chance.below(1_000_000) as f64 / 1e6;
        let points = (0..1900).map(|i| match i % 3 {
            0 => [any(-2.5, 2.5), 1.4, any(0.0, 44.0)],
            1 => [-2.5, any(-1.5, 1.4), any(0.0, 44.0)],
            _ => [2.5, any(-1.5, 1.4), any(0.0, 44.0)],
        });
        let hall = Room { points: points.collect(), walks: 0 };
        let path = frames(n, |t| {
            let at = [0.2 * (1.3 * t).sin(), 0.05 * (2.0 * t).sin(), 3.0 * t];
            (look(at, [at[0] + 2.2 * (1.5 * t).sin(), 0.1, at[2] + 6.0], 0.0), at, 0.9)
        });
        (hall, path)
    }

    #[test]
    fn a_piece_is_solved_as_the_rest_has_it() {
        let (hall, path) = down_a_hall(90);
        let trails = film(&hall, &path, 0.0, 0.4, 40);
        let of = |(trail, t): (usize, &Trail)| {
            let seen = t.at.iter().enumerate().map(|(i, p)| Sight { view: t.first + i, at: *p }).collect();
            Spot { trail, seen, x: None }
        };
        let spots: Vec<Spot> = trails.iter().enumerate().map(of).collect();
        let mut w = World::new(Does { moves: true, zooms: false }, 90, &spots, 0.9, true);
        w.views = path.iter().map(|(turn, at, focal)| View { turn: *turn, at: *at, zoom: focal.ln() }).collect();
        w.known.fill(true);
        w.find_spots(4.0, false);
        // (It is 40 of them, and three stay: the points that the rest sees too are held by those.)
        w.views[89].at[0] += 0.05;
        let before = w.views.clone();
        w.adjust_near(89);
        let by = |i: usize| length(sub(w.views[i].at, before[i].at));
        assert!((0..50).all(|i| by(i) == 0.0), "the rest");
        assert!((50..53).all(|i| by(i) < 1e-6), "{:?}", [by(50), by(51), by(52)]);
        assert!((53..89).any(|i| by(i) > 1e-4));
        assert!(length(sub(w.views[89].at, path[89].1)) < 0.01, "{}", by(89));
    }

    #[test]
    fn a_long_walk_is_found_piece_by_piece() {
        // (More keys than are solved at once while it grows, and more frames than are smoothed at once.)
        let (hall, path) = down_a_hall(280);
        let trails = film(&hall, &path, 0.0, 0.4, 40);
        assert!(keys(&trails, 280).len() > 2 * NEAR, "{}", keys(&trails, 280).len());
        let s = solve(&trails, 280, KNOWN, &|| true).unwrap();
        let o = off(&s.views, &path);
        // What it trembles by: how uneven its turn is beside the true one's.
        let bow = |of: &dyn Fn(usize) -> M3, i: usize| {
            let by = |a: usize, b: usize| turn_of(&product(&of(b), &transposed(&of(a))));
            sub(by(i, i + 1), by(i - 1, i))
        };
        let shakes =
            (1..279).map(|i| length(sub(bow(&|i| s.views[i].turn, i), bow(&|i| path[i].0, i))).powi(2)).sum::<f64>();
        let shakes = (shakes / 278.0).sqrt().to_degrees();
        println!("a long walk: {o:.3?}, trembles by {shakes:.4} degrees, {:.0} % fit", 100.0 * s.fits);
        assert!(o.turn[1] < 0.3 && o.place[1] < 1.0 && s.fits > 0.95, "{o:?}");
        assert!(shakes < 0.0135, "{shakes}");
    }
}
