//! The points of a scene that [`crate::camera_solve`] works from: corners all over the picture, each
//! followed from frame to frame as long as it looks like itself, new ones where others have left.
//! The searching is [`crate::tracker`]'s.
//!
//! Each point is found from the frame before, there and back; then by its own picture, bent the way
//! its neighbours have gone since that was taken, so that small errors do not add up. When it has
//! come to look too different it gets a new picture, from where it was last sure.

use crate::camera_solve::Trail;
use crate::tracker::{Level, Luma, Patch, Pyramid, STRAIGHT, corners, each, follow};

/// Points followed at once.
const POINTS: usize = 340;
/// The width a picture is made smaller to, pixels.
const WIDTH: f64 = 1280.0;
/// How alike a point has to be from one frame to the next, and to its own picture; and below what it
/// gets a new one.
const ALIKE: f32 = 0.8;
const OWN: f32 = 0.8;
const WELL: f32 = 0.88;
/// How far off the way there and back may end, and its own picture may be from there, pixels.
const RETURN: f64 = 0.6;
const APART: f64 = 1.5;
/// Points near one that say how its surroundings are bent.
const NEAR: usize = 10;

struct Live {
    id: usize,
    first: usize,
    /// Where it was in each frame since, pixels.
    at: Vec<[f64; 2]>,
    patch: Box<Patch>,
    /// The frame that is from.
    of: usize,
}

impl Live {
    fn get(&self, frame: usize) -> Option<[f64; 2]> {
        self.at.get(frame.checked_sub(self.first)?).copied()
    }
}

/// A point in the last frame.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Spot {
    pub id: usize,
    pub at: [f64; 2],
    /// Where it was in the one before.
    pub was: Option<[f64; 2]>,
    /// In how many frames it has been seen.
    pub frames: usize,
}

pub(crate) struct Follower {
    size: (usize, usize),
    /// A pixel's width over its height.
    pixel: f64,
    last: Option<Pyramid>,
    frames: usize,
    live: Vec<Live>,
    /// The number the next one gets.
    next: usize,
    done: Vec<Trail>,
}

impl Follower {
    /// For pictures whose pixels are `pixel` times as wide as high.
    pub fn new(pixel: f64) -> Follower {
        Follower { size: (0, 0), pixel, last: None, frames: 0, live: Vec::new(), next: 0, done: Vec::new() }
    }

    /// By how much a picture `width` pixels wide is made smaller for it.
    pub fn factor(width: u32) -> f64 {
        let f = f64::from(width) / WIDTH;
        if f < 1.2 { 1.0 } else { f }
    }

    /// Follows them all into the next frame; `free` says where there may be any (fractions).
    pub fn step(&mut self, luma: &Luma, free: &(dyn Fn([f64; 2]) -> bool + Sync)) {
        self.go_on(luma, free);
        if self.live.len() * 10 < POINTS * 9 || (self.frames - 1).is_multiple_of(8) {
            self.fill(free, POINTS, luma.w as f64 * luma.h as f64);
        }
    }

    /// Follows those there are into the next frame.
    pub fn go_on(&mut self, luma: &Luma, free: &(dyn Fn([f64; 2]) -> bool + Sync)) {
        self.size = (luma.w, luma.h);
        let (w, h) = (luma.w as f64, luma.h as f64);
        let b = Pyramid::of(luma, [0.0, 0.0, w, h]);
        let part = |p: [f64; 2]| [(p[0] + 0.5) / w, (p[1] + 0.5) / h];
        let now = self.frames;
        if let Some(a) = self.last.take() {
            let live = &self.live;
            // From the frame before, there and back.
            let to = each(live, |l| {
                let n = l.at.len();
                let p = l.at[n - 1];
                let by = if n > 1 { [p[0] - l.at[n - 2][0], p[1] - l.at[n - 2][1]] } else { [0.0; 2] };
                let (q, _) = follow(&a, &b, p, [p[0] + by[0], p[1] + by[1]], 9).filter(|f| f.1 >= ALIKE)?;
                let (r, _) = follow(&b, &a, q, p, 0)?;
                let there = (r[0] - p[0]).hypot(r[1] - p[1]) <= RETURN && free(part(q));
                there.then_some(q)
            });
            // By their own pictures.
            let list: Vec<usize> = (0..live.len()).filter(|i| to[*i].is_some()).collect();
            let sure = each(&list, |i| -> Option<([f64; 2], Option<Box<Patch>>)> {
                let (l, q) = (&live[*i], to[*i]?);
                let bent = bend(live, &to, *i);
                let close = |p: [f64; 2]| (p[0] - q[0]).hypot(p[1] - q[1]) <= APART;
                let level = &b.levels[0];
                match l.patch.find(level, q, bent, 0.005).filter(|(p, like)| close(*p) && *like >= OWN) {
                    Some((p, like)) if like >= WELL => Some((p, None)),
                    Some((p, _)) => Some((p, Some(Box::new(Patch::of(level, p)?)))),
                    None => Some((q, Some(Box::new(Patch::of(level, q)?)))),
                }
            });
            let mut at = vec![None; self.live.len()];
            list.into_iter().zip(sure).for_each(|(i, s)| at[i] = s);
            let mut left = Vec::with_capacity(self.live.len());
            for (mut l, at) in std::mem::take(&mut self.live).into_iter().zip(at) {
                match at {
                    Some((p, patch)) => {
                        l.at.push(p);
                        if let Some(patch) = patch {
                            (l.patch, l.of) = (patch, now);
                        }
                        left.push(l);
                    }
                    None => self.finish(l),
                }
            }
            self.live = left;
        }
        self.last = Some(b);
        self.frames += 1;
    }

    /// New ones in the last frame where `free` lets them be and there is room, up to `most` over
    /// `area` pixels.
    pub fn fill(&mut self, free: &dyn Fn([f64; 2]) -> bool, most: usize, area: f64) {
        let Some(b) = &self.last else { return };
        let (w, h) = (self.size.0 as f64, self.size.1 as f64);
        let now = self.frames - 1;
        let taken: Vec<[f64; 2]> = self.live.iter().filter_map(|l| l.at.last().copied()).collect();
        let apart = (area / most as f64).sqrt() * 0.55;
        let edge = 10.0;
        let inside = |p: [f64; 2]| {
            let part = [(p[0] + 0.5) / w, (p[1] + 0.5) / h];
            p[0] > edge && p[1] > edge && p[0] < w - 1.0 - edge && p[1] < h - 1.0 - edge && free(part)
        };
        let room = most.saturating_sub(taken.len());
        for p in corners(&b.levels[0], &inside, apart, &taken, room) {
            if let Some(patch) = Patch::of(&b.levels[0], p) {
                self.live.push(Live { id: self.next, first: now, at: vec![p], patch: Box::new(patch), of: now });
                self.next += 1;
            }
        }
    }

    /// The points in the last frame, pixels.
    pub fn points(&self) -> impl Iterator<Item = Spot> {
        self.live.iter().filter_map(|l| {
            let was = l.at.len().checked_sub(2).map(|i| l.at[i]);
            Some(Spot { id: l.id, at: *l.at.last()?, was, frames: l.at.len() })
        })
    }

    /// The last frame.
    pub fn picture(&self) -> Option<&Level> {
        self.last.as_ref().map(|p| &p.levels[0])
    }

    /// Lets go of those that `keep` does not want.
    pub fn retain(&mut self, keep: impl Fn(usize) -> bool) {
        self.live.retain(|l| keep(l.id));
    }

    fn finish(&mut self, l: Live) {
        if l.at.len() < 3 {
            return;
        }
        let (w, h) = (self.size.0 as f64, self.size.1 as f64);
        let of = |p: &[f64; 2]| [(p[0] + 0.5) / w - 0.5, (p[1] + 0.5 - h / 2.0) / (w * self.pixel)];
        self.done.push(Trail { first: l.first, at: l.at.iter().map(of).collect() });
    }

    /// What was followed: each point as long as it was seen.
    pub fn end(mut self) -> Vec<Trail> {
        for l in std::mem::take(&mut self.live) {
            self.finish(l);
        }
        self.done
    }
}

/// How the surroundings of point `i` have been bent since its picture was taken: by where those next
/// to it then are now (`to`).
fn bend(live: &[Live], to: &[Option<[f64; 2]>], i: usize) -> [[f64; 2]; 2] {
    let own = &live[i];
    let (Some(home), Some(here)) = (own.get(own.of), to[i]) else { return STRAIGHT };
    let mut near: Vec<(f64, [f64; 2], [f64; 2])> = live
        .iter()
        .zip(to)
        .enumerate()
        .filter(|(j, _)| *j != i)
        .filter_map(|(_, (l, q))| {
            let (p, q) = (l.get(own.of)?, (*q)?);
            let (from, by) = ([p[0] - home[0], p[1] - home[1]], [q[0] - here[0], q[1] - here[1]]);
            Some((from[0].hypot(from[1]), from, by))
        })
        .collect();
    if near.len() < 6 {
        return STRAIGHT;
    }
    let n = near.len().min(NEAR);
    near.select_nth_unstable_by(n - 1, |a, b| a.0.total_cmp(&b.0));
    near.truncate(n);
    // Least squares, held to what changes nothing as if by a few points a little way off.
    let hold = 300.0;
    let mut m = [hold, 0.0, hold];
    let mut r = [[hold, 0.0], [0.0, hold]];
    for (_, p, q) in &near {
        m = [m[0] + p[0] * p[0], m[1] + p[0] * p[1], m[2] + p[1] * p[1]];
        for c in 0..2 {
            r[c][0] += q[c] * p[0];
            r[c][1] += q[c] * p[1];
        }
    }
    let d = m[0] * m[2] - m[1] * m[1];
    let of = |r: [f64; 2]| [(r[0] * m[2] - r[1] * m[1]) / d, (r[1] * m[0] - r[0] * m[1]) / d];
    let bent = [of(r[0]), of(r[1])];
    // (Something else passes behind it, or before.)
    let det = bent[0][0] * bent[1][1] - bent[0][1] * bent[1][0];
    let off = |(_, p, q): &(f64, [f64; 2], [f64; 2])| {
        (0..2).map(|c| (bent[c][0] * p[0] + bent[c][1] * p[1] - q[c]).abs()).fold(0.0, f64::max)
    };
    let mut offs: Vec<f64> = near.iter().map(off).collect();
    offs.sort_by(f64::total_cmp);
    if !(0.25..4.0).contains(&det) || offs[offs.len() / 2] > 3.0 { STRAIGHT } else { bent }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Soft patches about 8 pixels large that nowhere repeat, others for each `seed`.
    pub(crate) fn patches(x: f64, y: f64, seed: u64) -> f64 {
        let spot = |i: f64, j: f64| {
            let mut h = (i as i64 as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (j as i64 as u64 ^ seed << 40);
            h = (h ^ (h >> 31)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            h = (h ^ (h >> 29)).wrapping_mul(0x94D0_49BB_1331_11EB);
            ((h ^ (h >> 32)) & 0xffff) as f64 / 65535.0
        };
        let (i, j) = ((x / 8.0).floor(), (y / 8.0).floor());
        let smooth = |v: f64| v * v * (3.0 - 2.0 * v);
        let (u, v) = (smooth(x / 8.0 - i), smooth(y / 8.0 - j));
        let row = |j: f64| spot(i, j) * (1.0 - u) + spot(i + 1.0, j) * u;
        0.1 + 0.8 * (row(j) * (1.0 - v) + row(j + 1.0) * v)
    }

    #[test]
    fn places_are_told_in_widths_of_the_picture_as_it_is_seen() {
        // It goes 3 pixels right and 2 down in each frame, and its pixels are 4:3 wide.
        let mut f = Follower::new(4.0 / 3.0);
        for i in 0..8 {
            let (x, y) = (3.0 * f64::from(i), 2.0 * f64::from(i));
            f.step(&Luma::made(480, 270, |a, b| patches(a as f64 - x, b as f64 - y, 1)), &|_| true);
        }
        let trails = f.end();
        assert!(trails.len() > 100, "{}", trails.len());
        for t in &trails {
            let n = t.at.len() - 1;
            let by = [t.at[n][0] - t.at[0][0], t.at[n][1] - t.at[0][1]].map(|v| v / n as f64);
            assert!((by[0] - 3.0 / 480.0).abs() < 2e-4 && (by[1] - 2.0 / 640.0).abs() < 2e-4, "{by:?}");
            // (As high as three quarters of 9/16 of its width.)
            assert!(t.at.iter().all(|p| p[0].abs() < 0.5 && p[1].abs() < 0.5 * 270.0 / 640.0));
        }
    }

    #[test]
    fn a_point_that_is_gone_is_not_followed_to_something_like_it() {
        // In the left half something else is shown from one frame to the next.
        let picture = |i: usize| {
            Luma::made(480, 270, move |x, y| {
                let seed = if i >= 4 && x < 240 { 2 } else { 1 };
                patches(x as f64 - i as f64, y as f64, seed)
            })
        };
        let mut f = Follower::new(1.0);
        (0..8).for_each(|i| f.step(&picture(i), &|_| true));
        let trails = f.end();
        let on = |t: &&Trail| t.first < 3 && t.first + t.at.len() > 5;
        let (wrong, right): (Vec<&Trail>, Vec<&Trail>) =
            trails.iter().filter(on).partition(|t| t.at[3 - t.first][0] < -0.03);
        println!("{} go on where all was changed, {} where nothing was", wrong.len(), right.len());
        assert!(right.len() > 100 && wrong.len() * 10 < right.len(), "{} and {}", wrong.len(), right.len());
    }
}
