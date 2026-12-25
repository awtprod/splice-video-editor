//! Following a part of a picture from frame to frame ([`Tracker`]): how the thing a window was put
//! on moves, grows and turns. Pictures in, motion out; [`crate::track`] reads the frames and knows
//! about clips.
//!
//! * **Pictures.** The luma of the frames as they are stored ([`Luma`]), made at most
//!   [`WIDTH`] wide. Of an interlaced frame, the field that is shown first.
//! * **Points.** Corners inside the window (Shi and Tomasi's measure: a patch that changes in
//!   every direction), spread over it, up to [`POINTS`]. Those near its middle count more: a window
//!   drawn loosely holds some of the background too.
//! * **From one frame to the next** each is found by Lucas and Kanade's method on a pyramid,
//!   coarse to fine, and back again; one that does not come back to where it was is not believed.
//!   Patches are compared after taking out their brightness and contrast, so a change of light is
//!   no movement.
//! * **Against drift** each point then keeps to its picture from when it was chosen, turned and
//!   scaled as the thing is now. Errors add up only as far as points are replaced.
//! * **Together** they say one movement, scale and turn: the one that most of them agree on (random
//!   pairs, then least squares over those that agree). Whatever moves by itself is left out.
//! * **It stops** rather than guess: when too few of the points that knew the thing are still
//!   found and agree ([`Lost`]). A new point is only believed after it has gone along with the
//!   others for some frames, so what comes in front of the thing never becomes it.

use splice_media::{Family, FieldOrder, ScanType, VideoFrame};

/// The widest picture tracked in, in pixels: UHD is halved.
pub(crate) const WIDTH: u32 = 1920;
/// The most points followed at once.
const POINTS: usize = 90;
/// Points needed to begin, and to go on.
const BEGIN: usize = 5;
const LEAST: usize = 4;
/// The share of the points there have been that must still agree.
const SHARE: f64 = 0.35;
/// Half a patch's side.
const R: usize = 7;
const SIDE: usize = 2 * R + 1;
const N: usize = SIDE * SIDE;
/// How alike two patches must be (their correlation): from one frame to the next, and to a
/// point's first picture.
const ALIKE: f32 = 0.75;
const AS_FIRST: f32 = 0.8;
/// How far off the way there and back may end, pixels.
const RETURN: f64 = 0.8;
/// How far from the common movement a point may be, pixels: the first fit's, and the last's.
const AGREE: [f64; 2] = [2.5, 1.2];
/// Frames a new point goes along before it is believed, and a lost one is kept.
const PROOF: u8 = 3;
const PATIENCE: u8 = 3;

/// Why the thing is not followed any further.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lost {
    /// Nothing in the window has corners or texture to hold on to.
    Plain,
    /// It has left the picture.
    Out,
    /// It is covered, or looks too different.
    Covered,
}

/// A frame's luma, 0 to 65535, smaller by a whole factor.
pub(crate) struct Luma {
    pub w: usize,
    pub h: usize,
    v: Vec<u16>,
}

impl Luma {
    #[cfg(test)]
    fn new(w: usize, h: usize, f: impl Fn(usize, usize) -> f64) -> Luma {
        let v = (0..w * h).map(|i| (f(i % w, i / w).clamp(0.0, 1.0) * 65535.0).round() as u16).collect();
        Luma { w, h, v }
    }

    /// By how much a picture this wide is reduced.
    pub fn factor(width: u32) -> u32 {
        width.div_ceil(WIDTH).max(1)
    }

    pub fn bytes(&self) -> usize {
        self.v.len() * 2
    }

    /// `frame`'s (R'G'B': ¼R + ½G + ¼B).
    pub fn of(frame: &VideoFrame, k: u32) -> Result<Luma, String> {
        let frame = &frame.to_cpu().map_err(|e| e.to_string())?;
        let k = k.max(1) as usize;
        let (w, h) = (frame.width as usize / k, frame.height as usize / k);
        if w < 4 * SIDE || h < 4 * SIDE {
            return Err("This picture is too small to track in.".into());
        }
        // The rows of the field shown first; those between them are made from it.
        let field = match frame.scan {
            ScanType::Interlaced(FieldOrder::TopFirst) => Some(0),
            ScanType::Interlaced(FieldOrder::BottomFirst) => Some(1),
            _ => None,
        };
        let rows = frame.height as usize;
        let near = move |y: usize| match field {
            Some(f) if y % 2 != f => {
                let last = if rows % 2 == f { rows - 2 } else { rows - 1 };
                [if y == 0 { 1 } else { y - 1 }, (y + 1).min(last)]
            }
            _ => [y, y],
        };
        let mut v = vec![0u16; w * h];
        // (A few threads: reading a UHD picture takes as long as following a window in it.)
        let parts = if frame.width as usize * rows > 1_000_000 { 4 } else { 1 };
        let each = h.div_ceil(parts);
        std::thread::scope(|s| {
            for (i, out) in v.chunks_mut(each * w).enumerate() {
                let mut work = move || reduce(frame, k, w, i * each, &near, out);
                if parts == 1 { work() } else { drop(s.spawn(work)) }
            }
        });
        Ok(Luma { w, h, v })
    }
}

/// Fills `out` with rows of `frame`'s luma from `top`, `k` samples to one each way.
fn reduce(frame: &VideoFrame, k: usize, w: usize, top: usize, near: &dyn Fn(usize) -> [usize; 2], out: &mut [u16]) {
    let layout = &frame.layout;
    let most = |c: usize| f64::from((1u32 << layout.components[c].depth) - 1);
    let y = layout.components[0];
    let plain = layout.family != Family::Rgb && layout.planes[y.plane as usize].channels == 1;
    let plane = frame.plane(y.plane as usize);
    let mut sums = vec![0u32; w];
    for (i, row) in out.chunks_mut(w).enumerate() {
        sums.fill(0);
        let mut scale = 65535.0 / (2 * k * k) as f64;
        for yy in (top + i) * k..(top + i + 1) * k {
            for line in near(yy) {
                match &plane {
                    Some(p) if plain => {
                        let bytes = p.row(line as u32);
                        if layout.planes[y.plane as usize].bytes_per_sample == 2 {
                            for (s, b) in sums.iter_mut().zip(bytes.chunks_exact(2 * k)) {
                                let two = b.as_chunks::<2>().0;
                                *s += two.iter().map(|b| u32::from(u16::from_le_bytes(*b) >> y.shift)).sum::<u32>();
                            }
                        } else {
                            for (s, b) in sums.iter_mut().zip(bytes.chunks_exact(k)) {
                                *s += b.iter().map(|b| u32::from(*b)).sum::<u32>();
                            }
                        }
                    }
                    _ => {
                        for (x, s) in sums.iter_mut().enumerate() {
                            for xx in x * k..(x + 1) * k {
                                let at = |c| frame.sample(c, xx as u32, line as u32);
                                *s +=
                                    if layout.family == Family::Rgb { (at(0) + 2 * at(1) + at(2)) / 4 } else { at(0) };
                            }
                        }
                    }
                }
            }
        }
        scale /= most(0);
        for (o, s) in row.iter_mut().zip(&sums) {
            *o = (f64::from(*s) * scale).round().min(65535.0) as u16;
        }
    }
}

// ------------------------------------------------------------------------------- pyramid

struct Level {
    w: usize,
    h: usize,
    v: Vec<f32>,
}

impl Level {
    /// Between samples (`None`: outside).
    #[inline]
    fn at(&self, x: f64, y: f64) -> Option<f32> {
        if !(x >= 0.0 && y >= 0.0) {
            return None;
        }
        let (i, j) = (x as usize, y as usize);
        if i + 1 >= self.w || j + 1 >= self.h {
            return None;
        }
        let (fx, fy) = ((x - i as f64) as f32, (y - j as f64) as f32);
        let o = j * self.w + i;
        let (a, b) = (&self.v[o..o + 2], &self.v[o + self.w..o + self.w + 2]);
        let (top, low) = (a[0] + (a[1] - a[0]) * fx, b[0] + (b[1] - b[0]) * fx);
        Some(top + (low - top) * fy)
    }

    fn half(&self) -> Level {
        let (w, h) = (self.w / 2, self.h / 2);
        let mut v = Vec::with_capacity(w * h);
        for y in 0..h {
            let (a, b) = (&self.v[2 * y * self.w..][..2 * w], &self.v[(2 * y + 1) * self.w..][..2 * w]);
            v.extend((0..w).map(|x| (a[2 * x] + a[2 * x + 1] + b[2 * x] + b[2 * x + 1]) * 0.25));
        }
        Level { w, h, v }
    }
}

/// A part of a picture at its size, a half, a quarter, ...
struct Pyramid {
    x: usize,
    y: usize,
    levels: Vec<Level>,
}

/// Left, top, right, bottom, pixels.
pub(crate) type Rect = [f64; 4];

impl Pyramid {
    fn of(l: &Luma, r: Rect) -> Pyramid {
        let clip = |v: f64, most: usize| v.clamp(0.0, most as f64) as usize;
        let (x0, y0) = (clip(r[0].floor(), l.w), clip(r[1].floor(), l.h));
        let (x1, y1) = (clip(r[2].ceil() + 1.0, l.w).max(x0), clip(r[3].ceil() + 1.0, l.h).max(y0));
        let (w, h) = (x1 - x0, y1 - y0);
        let mut v = Vec::with_capacity(w * h);
        for y in y0..y1 {
            v.extend(l.v[y * l.w + x0..y * l.w + x1].iter().map(|v| f32::from(*v) / 65535.0));
        }
        let mut levels = vec![Level { w, h, v }];
        while levels.len() < 6 {
            let last = &levels[levels.len() - 1];
            if last.w.min(last.h) < 2 * (SIDE + 4) {
                break;
            }
            let next = last.half();
            levels.push(next);
        }
        Pyramid { x: x0, y: y0, levels }
    }

    /// A picture position on level `l`.
    fn down(&self, p: [f64; 2], l: usize) -> [f64; 2] {
        let k = f64::from(1u32 << l);
        [(p[0] - self.x as f64 + 0.5) / k - 0.5, (p[1] - self.y as f64 + 0.5) / k - 0.5]
    }

    fn up(&self, p: [f64; 2], l: usize) -> [f64; 2] {
        let k = f64::from(1u32 << l);
        [(p[0] + 0.5) * k - 0.5 + self.x as f64, (p[1] + 0.5) * k - 0.5 + self.y as f64]
    }
}

/// A square of a picture to be found again.
#[derive(Clone)]
struct Patch {
    /// Its samples without their mean, and its slope each way.
    v: [f32; N],
    dx: [f32; N],
    dy: [f32; N],
    /// Its contrast, and the slopes' matrix, inverted.
    contrast: f32,
    inverse: [f32; 3],
}

impl Patch {
    /// The one round `p` (`None`: it reaches outside, or changes in no more than one direction).
    fn of(l: &Level, p: [f64; 2]) -> Option<Patch> {
        let mut wide = [0f32; (SIDE + 2) * (SIDE + 2)];
        let from = [p[0] - (R + 1) as f64, p[1] - (R + 1) as f64];
        for (i, w) in wide.iter_mut().enumerate() {
            *w = l.at(from[0] + (i % (SIDE + 2)) as f64, from[1] + (i / (SIDE + 2)) as f64)?;
        }
        let (mut v, mut dx, mut dy) = ([0.0; N], [0.0; N], [0.0; N]);
        let mut sum = [0f32; 4];
        for i in 0..N {
            let o = (i / SIDE + 1) * (SIDE + 2) + i % SIDE + 1;
            v[i] = wide[o];
            dx[i] = (wide[o + 1] - wide[o - 1]) * 0.5;
            dy[i] = (wide[o + SIDE + 2] - wide[o - SIDE - 2]) * 0.5;
            sum[0] += v[i];
            sum[1] += dx[i] * dx[i];
            sum[2] += dx[i] * dy[i];
            sum[3] += dy[i] * dy[i];
        }
        let mean = sum[0] / N as f32;
        v.iter_mut().for_each(|x| *x -= mean);
        let contrast = v.iter().map(|x| x * x).sum::<f32>().sqrt();
        let d = sum[1] * sum[3] - sum[2] * sum[2];
        if contrast < 1e-4 || d <= 1e-4 * (sum[1] + sum[3]).powi(2) {
            return None;
        }
        Some(Patch { v, dx, dy, contrast, inverse: [sum[3] / d, -sum[2] / d, sum[1] / d] })
    }

    /// Where it is in `l`, looked for from `p`, its sides laid along `m`; and how alike it is there.
    fn find(&self, l: &Level, mut p: [f64; 2], m: [[f64; 2]; 2], fine: f64) -> Option<([f64; 2], f32)> {
        let mut seen = [0f32; N];
        let from = p;
        let mut read = |p: [f64; 2]| {
            let mut mean = 0.0;
            for (i, s) in seen.iter_mut().enumerate() {
                let (x, y) = ((i % SIDE) as f64 - R as f64, (i / SIDE) as f64 - R as f64);
                *s = l.at(p[0] + m[0][0] * x + m[0][1] * y, p[1] + m[1][0] * x + m[1][1] * y)?;
                mean += *s;
            }
            mean /= N as f32;
            let (mut own, mut both) = (0f32, 0f32);
            for (s, v) in seen.iter_mut().zip(&self.v) {
                *s -= mean;
                own += *s * *s;
                both += *s * v;
            }
            Some((seen, own.sqrt(), both))
        };
        for _ in 0..20 {
            let (seen, own, _) = read(p)?;
            if own < 1e-5 {
                return None;
            }
            let gain = self.contrast / own;
            let (mut a, mut b) = (0f32, 0f32);
            for i in 0..N {
                let e = seen[i] * gain - self.v[i];
                a += e * self.dx[i];
                b += e * self.dy[i];
            }
            let by = [
                f64::from(self.inverse[0] * a + self.inverse[1] * b),
                f64::from(self.inverse[1] * a + self.inverse[2] * b),
            ];
            // (A step of more than the patch says only that it is not there.)
            let long = by[0].hypot(by[1]);
            let cut = if long > R as f64 / 2.0 { R as f64 / 2.0 / long } else { 1.0 };
            p[0] -= cut * (m[0][0] * by[0] + m[0][1] * by[1]);
            p[1] -= cut * (m[1][0] * by[0] + m[1][1] * by[1]);
            if (p[0] - from[0]).hypot(p[1] - from[1]) > 2.0 * SIDE as f64 {
                return None;
            }
            if long < fine {
                break;
            }
        }
        let (_, own, both) = read(p)?;
        Some((p, both / (own * self.contrast).max(1e-9)))
    }
}

const STRAIGHT: [[f64; 2]; 2] = [[1.0, 0.0], [0.0, 1.0]];

/// Where the patch of `a` at `p` is in `b`, looked for from `start`; and how alike it is there.
fn follow(a: &Pyramid, b: &Pyramid, p: [f64; 2], start: [f64; 2]) -> Option<([f64; 2], f32)> {
    let mut at = start;
    let mut like = None;
    for l in (0..a.levels.len().min(b.levels.len())).rev() {
        let found = Patch::of(&a.levels[l], a.down(p, l))
            .and_then(|t| t.find(&b.levels[l], b.down(at, l), STRAIGHT, if l == 0 { 0.01 } else { 0.05 }));
        // (A level where it cannot be told goes by the one above.)
        if let Some((q, how)) = found {
            at = b.up(q, l);
            like = (l == 0).then_some(how);
        } else {
            like = None;
        }
    }
    Some((at, like?))
}

/// Corners of `l` that `inside` lets through, the strongest first, no two nearer than `apart`:
/// positions on the level.
fn corners(l: &Level, inside: &dyn Fn([f64; 2]) -> bool, apart: f64, taken: &[[f64; 2]], most: usize) -> Vec<[f64; 2]> {
    const E: usize = 3;
    let (w, h) = (l.w, l.h);
    if w < 2 * E + 3 || h < 2 * E + 3 {
        return Vec::new();
    }
    // The slopes' products, summed over squares of 7 × 7: along the rows, then down the columns.
    let mut rows: Vec<[f32; 3]> = vec![[0.0; 3]; w * h];
    let mut line = vec![[0f32; 3]; w];
    for y in 1..h - 1 {
        for (x, products) in line.iter_mut().enumerate().take(w - 1).skip(1) {
            let o = y * w + x;
            let (a, b) = ((l.v[o + 1] - l.v[o - 1]) * 0.5, (l.v[o + w] - l.v[o - w]) * 0.5);
            *products = [a * a, a * b, b * b];
        }
        let mut sum = [0f32; 3];
        for x in 0..w {
            for c in 0..3 {
                sum[c] += line[x][c] - if x > 2 * E { line[x - 2 * E - 1][c] } else { 0.0 };
                if x >= E {
                    rows[y * w + x - E][c] = sum[c];
                }
            }
        }
    }
    let mut score = vec![0f32; w * h];
    let mut down = vec![[0f32; 3]; w];
    let mut best = 0f32;
    for y in 0..h {
        for (x, sum) in down.iter_mut().enumerate() {
            for c in 0..3 {
                sum[c] += rows[y * w + x][c] - if y > 2 * E { rows[(y - 2 * E - 1) * w + x][c] } else { 0.0 };
            }
            if y > 2 * E && x > E && x + E + 1 < w {
                let [a, b, c] = *sum;
                let least = 0.5 * (a + c - ((a - c).powi(2) + 4.0 * b * b).sqrt());
                score[(y - E) * w + x] = least;
                best = best.max(least);
            }
        }
    }
    // Weaker than noise in a good picture, or nothing beside the strongest: no corner.
    let floor = (best * 0.01).max((2 * E + 1).pow(2) as f32 * 0.002f32.powi(2));
    let mut found: Vec<(f32, usize)> = Vec::new();
    for y in 1..h - 1 {
        for x in 1..w - 1 {
            let (o, s) = (y * w + x, score[y * w + x]);
            let top = |p: usize| s >= score[p - 1] && s >= score[p] && s >= score[p + 1];
            if s > floor && top(o - w) && top(o) && top(o + w) && inside([x as f64, y as f64]) {
                found.push((s, o));
            }
        }
    }
    found.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
    let mut out: Vec<[f64; 2]> = Vec::new();
    for (_, o) in found {
        let p = [(o % w) as f64, (o / w) as f64];
        if out.len() == most {
            break;
        }
        if taken.iter().chain(&out).all(|q| (p[0] - q[0]).hypot(p[1] - q[1]) >= apart) {
            out.push(p);
        }
    }
    out
}

// -------------------------------------------------------------------- one movement for all

/// Moves, turns and scales: (x, y) → (a·x − b·y + x₀, b·x + a·y + y₀).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Similar {
    pub a: f64,
    pub b: f64,
    pub at: [f64; 2],
}

impl Similar {
    pub const NONE: Similar = Similar { a: 1.0, b: 0.0, at: [0.0; 2] };

    pub fn map(&self, p: [f64; 2]) -> [f64; 2] {
        [self.a * p[0] - self.b * p[1] + self.at[0], self.b * p[0] + self.a * p[1] + self.at[1]]
    }

    pub fn inverse(&self) -> Similar {
        let d = self.a * self.a + self.b * self.b;
        let (a, b) = (self.a / d, -self.b / d);
        let at = [-(a * self.at[0] - b * self.at[1]), -(b * self.at[0] + a * self.at[1])];
        Similar { a, b, at }
    }

    pub fn scale(&self) -> f64 {
        self.a.hypot(self.b)
    }

    /// Radians, clockwise on a screen.
    pub fn angle(&self) -> f64 {
        self.b.atan2(self.a)
    }
}

/// A point at home (where the thing was at the start), where it is now, and what it counts.
type Pair = ([f64; 2], [f64; 2], f64);

/// The movement most of `pairs` agree on within `agree` pixels, and which do. Few points close
/// together say little of scale and turn: those then stay near `before`'s.
fn common(pairs: &[Pair], before: &Similar, agree: f64) -> Option<(Similar, Vec<bool>)> {
    if pairs.is_empty() {
        return None;
    }
    let off = |s: &Similar, p: &Pair| {
        let q = s.map(p.0);
        (q[0] - p.1[0]).hypot(q[1] - p.1[1])
    };
    let votes = |s: &Similar| pairs.iter().filter(|p| off(s, p) <= agree).map(|p| p.2).sum::<f64>();
    let mut best = (*before, votes(before));
    let mut try_one = |s: Similar| {
        let v = votes(&s);
        if v > best.1 {
            best = (s, v);
        }
    };
    // Each point's movement alone, with the scale and turn there were.
    for (home, now, _) in pairs {
        let q = Similar { at: [0.0; 2], ..*before }.map(*home);
        try_one(Similar { at: [now[0] - q[0], now[1] - q[1]], ..*before });
    }
    // Pairs of points, far enough apart to say more. (The same ones every time.)
    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    let mut any = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % pairs.len() as u64) as usize
    };
    for _ in 0..100 {
        let (p, q) = (&pairs[any()], &pairs[any()]);
        let (h, n) = ([q.0[0] - p.0[0], q.0[1] - p.0[1]], [q.1[0] - p.1[0], q.1[1] - p.1[1]]);
        let d = h[0] * h[0] + h[1] * h[1];
        if d < 100.0 {
            continue;
        }
        let (a, b) = ((h[0] * n[0] + h[1] * n[1]) / d, (h[0] * n[1] - h[1] * n[0]) / d);
        let change = a.hypot(b) / before.scale();
        if !(0.7..1.4).contains(&change) {
            continue;
        }
        let at = [p.1[0] - a * p.0[0] + b * p.0[1], p.1[1] - b * p.0[0] - a * p.0[1]];
        try_one(Similar { a, b, at });
    }
    let mut s = best.0;
    for _ in 0..5 {
        // Least squares over those that agree, the farther off the less.
        let weigh = |p: &Pair| p.2 * (1.0 - (off(&s, p) / (1.5 * agree)).powi(2)).max(0.0).powi(2);
        let list: Vec<(&Pair, f64)> = pairs.iter().map(|p| (p, weigh(p))).filter(|p| p.1 > 0.0).collect();
        let total: f64 = list.iter().map(|p| p.1).sum();
        if total <= 0.0 {
            return None;
        }
        let mean = |f: &dyn Fn(&Pair) -> f64| list.iter().map(|(p, w)| f(p) * w).sum::<f64>() / total;
        let (hx, hy) = (mean(&|p| p.0[0]), mean(&|p| p.0[1]));
        let (nx, ny) = (mean(&|p| p.1[0]), mean(&|p| p.1[1]));
        // (As sure of the scale and turn before, to 2 % a frame, as of a place to 0.3 pixels.)
        let sure = 225.0;
        let (mut a, mut b, mut d) = (sure * before.a, sure * before.b, sure);
        for (p, w) in &list {
            let (x, y, u, v) = (p.0[0] - hx, p.0[1] - hy, p.1[0] - nx, p.1[1] - ny);
            a += w * (x * u + y * v);
            b += w * (x * v - y * u);
            d += w * (x * x + y * y);
        }
        let (a, b) = (a / d, b / d);
        s = Similar { a, b, at: [nx - a * hx + b * hy, ny - b * hx - a * hy] };
    }
    let with = pairs.iter().map(|p| off(&s, p) <= agree).collect();
    Some((s, with))
}

/// `f` of each of `list`, on a few threads.
fn each<T: Sync, R: Send>(list: &[T], f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let f = &f;
    std::thread::scope(|s| {
        let parts = list.chunks(list.len().div_ceil(4).max(8));
        let work: Vec<_> = parts.map(|p| s.spawn(move || p.iter().map(f).collect::<Vec<R>>())).collect();
        work.into_iter().flat_map(|w| w.join().expect("a point's search ends")).collect()
    })
}

// ------------------------------------------------------------------------------- tracker

/// The part of the picture to follow: where it is and what counts of it.
pub(crate) trait Region {
    /// Whether a place (fractions of the picture) is in it, and how near its middle: 1 there, 0 at
    /// its edge.
    fn depth(&self, p: [f64; 2]) -> Option<f64>;
    /// The box round it, fractions.
    fn bounds(&self) -> Rect;
}

struct Point {
    /// Where on the thing it is: its place in the first frame, in square pixels.
    home: [f64; 2],
    /// Its picture when it was chosen, and how the thing was then.
    patch: Box<Patch>,
    then: Similar,
    weight: f64,
    /// Frames it went along with the others, up to [`PROOF`], and has not since.
    proof: u8,
    missed: u8,
    /// Frames its first picture was not found though it was.
    changed: u8,
}

/// Follows a region of the first picture through those after it (or before).
pub(crate) struct Tracker {
    size: (usize, usize),
    /// A pixel's width over its height: positions are in square pixels.
    pixel: f64,
    bounds: Rect,
    /// Places of the region at home, to see how much of it is in the picture.
    grid: Vec<[f64; 2]>,
    points: Vec<Point>,
    region: Box<dyn Region + Send + Sync>,
    now: Similar,
    /// How it moved in the last frame.
    speed: [f64; 2],
    /// The most points that agreed, forgotten slowly.
    peak: f64,
    /// Points wanted, and how far apart, at home.
    want: usize,
    apart: f64,
    since: u32,
}

impl Tracker {
    /// Begins on `first`, whose pixels are `pixel` times as wide as high.
    pub fn new(first: &Luma, pixel: f64, region: Box<dyn Region + Send + Sync>) -> Result<Tracker, Lost> {
        let (w, h) = (first.w as f64, first.h as f64);
        let b = region.bounds();
        let px = [b[0] * w - 0.5, b[1] * h - 0.5, b[2] * w - 0.5, b[3] * h - 0.5];
        let mut grid = Vec::new();
        for i in 0..400 {
            let (u, v) = ((f64::from(i % 20) + 0.5) / 20.0, (f64::from(i / 20) + 0.5) / 20.0);
            let p = [b[0] + (b[2] - b[0]) * u, b[1] + (b[3] - b[1]) * v];
            if region.depth(p).is_some() {
                grid.push([(p[0] * w - 0.5) * pixel, p[1] * h - 0.5]);
            }
        }
        let area = (px[2] - px[0]) * (px[3] - px[1]) * grid.len() as f64 / 400.0;
        let mut t = Tracker {
            size: (first.w, first.h),
            pixel,
            bounds: [px[0] * pixel, px[1], px[2] * pixel, px[3]],
            grid,
            points: Vec::new(),
            region,
            now: Similar::NONE,
            speed: [0.0; 2],
            peak: 0.0,
            want: ((area / 120.0) as usize).clamp(BEGIN + 1, POINTS),
            apart: ((area / POINTS as f64).sqrt() * 0.6).clamp(5.0, 40.0),
            since: 0,
        };
        if t.share_in() <= 0.0 {
            return Err(Lost::Out);
        }
        let picture = Pyramid::of(first, t.around(0.0));
        t.choose(&picture, PROOF);
        t.peak = t.points.len() as f64;
        if t.points.len() < BEGIN { Err(Lost::Plain) } else { Ok(t) }
    }

    /// Square pixels to the picture's.
    fn pixels(&self, p: [f64; 2]) -> [f64; 2] {
        [p[0] / self.pixel, p[1]]
    }

    fn square(&self, p: [f64; 2]) -> [f64; 2] {
        [p[0] * self.pixel, p[1]]
    }

    /// The share of the region that is in the picture now.
    fn share_in(&self) -> f64 {
        let (w, h) = (self.size.0 as f64, self.size.1 as f64);
        let within = |p: [f64; 2]| p[0] > -0.5 && p[1] > -0.5 && p[0] < w - 0.5 && p[1] < h - 0.5;
        let count = self.grid.iter().filter(|p| within(self.pixels(self.now.map(**p)))).count();
        count as f64 / self.grid.len().max(1) as f64
    }

    /// The box round the region now with `margin` more, picture pixels.
    fn around(&self, margin: f64) -> Rect {
        let b = self.bounds;
        let all = [[b[0], b[1]], [b[2], b[1]], [b[0], b[3]], [b[2], b[3]]].map(|p| self.pixels(self.now.map(p)));
        let least = |c: usize| all.iter().map(|p| p[c]).fold(f64::MAX, f64::min);
        let most = |c: usize| all.iter().map(|p| p[c]).fold(f64::MIN, f64::max);
        let m = margin + (SIDE + 2) as f64;
        [least(0) - m, least(1) - m, most(0) + m, most(1) + m]
    }

    /// Adds points where there are none, until there are enough; with `proof` already given.
    fn choose(&mut self, picture: &Pyramid, proof: u8) {
        let back = self.now.inverse();
        let (w, h) = (self.size.0 as f64, self.size.1 as f64);
        // A large region is looked over at half its size or less.
        let mut l = 0;
        while l + 1 < picture.levels.len() && picture.levels[l].v.len() > 400_000 {
            l += 1;
        }
        let k = f64::from(1u32 << l);
        let home = |p: [f64; 2]| back.map(self.square(picture.up(p, l)));
        let depth = |h0: [f64; 2]| self.region.depth([(h0[0] / self.pixel + 0.5) / w, (h0[1] + 0.5) / h]);
        let taken: Vec<[f64; 2]> =
            self.points.iter().map(|p| picture.down(self.pixels(self.now.map(p.home)), l)).collect();
        let apart = (self.apart * self.now.scale() / k).max(4.0);
        let room = self.want.saturating_sub(self.points.len());
        let found = corners(&picture.levels[l], &|p| depth(home(p)).is_some(), apart, &taken, room);
        let new: Vec<Point> = found
            .into_iter()
            .filter_map(|p| {
                let at = picture.up(p, l);
                let patch = Box::new(Patch::of(&picture.levels[0], picture.down(at, 0))?);
                let home = back.map(self.square(at));
                let weight = 0.3 + 0.7 * depth(home)?;
                Some(Point { home, patch, then: self.now, weight, proof, missed: 0, changed: 0 })
            })
            .collect();
        self.points.extend(new);
        self.since = 0;
    }

    /// How the thing has moved since the first picture, in square pixels of it.
    pub fn now(&self) -> Similar {
        self.now
    }

    /// Goes from `a`, the picture it is at, to `b`, the next.
    pub fn step(&mut self, a: &Luma, b: &Luma) -> Result<(), Lost> {
        let margin = (self.size.0 as f64 / 10.0).max(48.0) + self.speed[0].hypot(self.speed[1]);
        let rect = self.around(margin);
        let (a, b) = (Pyramid::of(a, rect), Pyramid::of(b, rect));
        // On as it went; or else from where it is, or where the whole of it looks most alike (a
        // jolt, or a hand that turns round).
        let mut best = self.guess(&a, &b, self.speed);
        for whole in [false, true] {
            if best.as_ref().is_some_and(|g| g.2 >= 0.7) {
                break;
            }
            let by = if whole { self.search(&a, &b) } else { Some([0.0; 2]) };
            let next = by.and_then(|by| self.guess(&a, &b, by));
            if next.as_ref().map_or(0.0, |g| g.2) > best.as_ref().map_or(0.0, |g| g.2) {
                best = next;
            }
        }
        let lost = |t: &Tracker| if t.share_in() < 0.5 { Lost::Out } else { Lost::Covered };
        let Some((rough, seen, _)) = best else { return Err(lost(self)) };

        // Each point's own first picture, from there.
        let level = &b.levels[0];
        let mut pairs: Vec<Pair> = Vec::with_capacity(self.points.len());
        let mut of: Vec<(usize, bool)> = Vec::new();
        let own = each(&self.points, |p| {
            let at = rough.map(p.home);
            let then = p.then.inverse();
            let (x, y) = (rough.a * then.a - rough.b * then.b, rough.b * then.a + rough.a * then.b);
            let m = [[x, -y / self.pixel], [y * self.pixel, x]];
            let (q, _) = p.patch.find(level, b.down(self.pixels(at), 0), m, 0.01).filter(|f| f.1 >= AS_FIRST)?;
            let q = self.square(b.up(q, 0));
            ((q[0] - at[0]).hypot(q[1] - at[1]) <= AGREE[0] + 1.0).then_some(q)
        });
        for (i, (p, own)) in self.points.iter().zip(own).enumerate() {
            let Some(q) = own.or(seen[i]) else { continue };
            pairs.push((p.home, q, p.weight * if own.is_some() { 1.0 } else { 0.3 }));
            of.push((i, own.is_some()));
        }
        // Those that have proved themselves say how it moved.
        let known: Vec<Pair> =
            pairs.iter().zip(&of).filter(|(_, o)| self.points[o.0].proof >= PROOF).map(|(p, _)| *p).collect();
        let Some((now, _)) = common(&known, &rough, AGREE[1]) else { return Err(lost(self)) };
        let before = std::mem::replace(&mut self.now, now);
        let mut agree = 0;
        let mut found = vec![false; self.points.len()];
        for (pair, (i, first)) in pairs.iter().zip(&of) {
            let at = now.map(pair.0);
            if (at[0] - pair.1[0]).hypot(at[1] - pair.1[1]) > AGREE[1] {
                continue;
            }
            found[*i] = true;
            let p = &mut self.points[*i];
            agree += usize::from(p.proof >= PROOF);
            p.changed = if *first { 0 } else { p.changed + 1 };
        }
        let share = self.share_in();
        let step = now.scale() / before.scale();
        if agree < LEAST || (agree as f64) < SHARE * self.peak * share.min(1.0) || !(0.7..1.4).contains(&step) {
            return Err(lost(self));
        }
        if share < 0.25 {
            return Err(Lost::Out);
        }
        self.peak = (self.peak * 0.99).max(agree as f64);
        let middle = [(self.bounds[0] + self.bounds[2]) / 2.0, (self.bounds[1] + self.bounds[3]) / 2.0];
        let (from, to) = (before.map(middle), now.map(middle));
        self.speed = [to[0] - from[0], to[1] - from[1]];

        // Points that are not found go; those that look different by now get a new picture.
        for (p, found) in self.points.iter_mut().zip(&found) {
            if *found {
                (p.proof, p.missed) = ((p.proof + 1).min(PROOF), 0);
            } else {
                (p.proof, p.missed) = (if p.proof < PROOF { 0 } else { p.proof }, p.missed + 1);
            }
            if p.changed > PATIENCE {
                let at = [now.map(p.home)[0] / self.pixel, now.map(p.home)[1]];
                match Patch::of(level, b.down(at, 0)) {
                    Some(new) => (*p.patch, p.then, p.changed) = (new, now, 0),
                    None => p.missed = PATIENCE + 1,
                }
            }
        }
        self.points.retain(|p| p.missed <= if p.proof < PROOF { 1 } else { PATIENCE });
        self.since += 1;
        if self.points.len() * 4 < self.want * 3 && self.since >= 4 {
            self.choose(&b, 0);
        }
        Ok(())
    }

    /// By how much the region as a whole seems to have moved from `a` to `b`, roughly.
    fn search(&self, a: &Pyramid, b: &Pyramid) -> Option<[f64; 2]> {
        let r = self.around(-((SIDE + 2) as f64));
        // On the level where it is some 20 samples wide.
        let wide = (r[2] - r[0]).max(r[3] - r[1]);
        let l = ((wide / 20.0).log2().round().max(0.0) as usize).min(a.levels.len().min(b.levels.len()) - 1);
        let (from, to) = (a.down([r[0], r[1]], l), a.down([r[2], r[3]], l));
        let (a, b, k) = (&a.levels[l], &b.levels[l], f64::from(1u32 << l));
        let cut = |v: f64, most: usize| (v.round().max(0.0) as usize).min(most);
        let (x0, y0, x1, y1) = (cut(from[0], a.w), cut(from[1], a.h), cut(to[0], a.w), cut(to[1], a.h));
        if x1 < x0 + 5 || y1 < y0 + 5 || a.w != b.w || a.h != b.h {
            return None;
        }
        let (w, h) = (x1 - x0, y1 - y0);
        let n = (w * h) as f32;
        let row = |l: &'_ Level, x: usize, y: usize| -> std::ops::Range<usize> { y * l.w + x..y * l.w + x + w };
        let mean =
            |l: &Level, x: usize, y: usize| (0..h).map(|i| l.v[row(l, x, y + i)].iter().sum::<f32>()).sum::<f32>() / n;
        let was = mean(a, x0, y0);
        let mut best = (0f32, [0.0; 2]);
        for y in 0..=b.h - h {
            for x in 0..=b.w - w {
                let now = mean(b, x, y);
                let (mut own, mut both) = (1e-9f32, 0f32);
                for i in 0..h {
                    for (p, q) in a.v[row(a, x0, y0 + i)].iter().zip(&b.v[row(b, x, y + i)]) {
                        own += (q - now) * (q - now);
                        both += (p - was) * (q - now);
                    }
                }
                let like = both / own.sqrt();
                if like > best.0 {
                    best = (like, [(x as f64 - x0 as f64) * k, (y as f64 - y0 as f64) * k]);
                }
            }
        }
        (best.0 > 0.0).then(|| self.square(best.1))
    }

    /// Where the points are in `b` if it went on by `by`: the movement they agree on, each one's
    /// place, and the share of those that are known that agree.
    #[allow(clippy::type_complexity)]
    fn guess(&self, a: &Pyramid, b: &Pyramid, by: [f64; 2]) -> Option<(Similar, Vec<Option<[f64; 2]>>, f64)> {
        let seen: Vec<Option<[f64; 2]>> = each(&self.points, |p| {
            let was = self.now.map(p.home);
            let from = self.pixels(was);
            let start = self.pixels([was[0] + by[0], was[1] + by[1]]);
            let (to, like) = follow(a, b, from, start)?;
            if like < ALIKE {
                return None;
            }
            // (Not from where it should end: that would be no proof.)
            let (back, _) = follow(b, a, to, [to[0] - (start[0] - from[0]), to[1] - (start[1] - from[1])])?;
            ((back[0] - from[0]).hypot(back[1] - from[1]) <= RETURN).then(|| self.square(to))
        });
        let pairs: Vec<Pair> = self
            .points
            .iter()
            .zip(&seen)
            .filter(|(p, _)| p.proof >= PROOF)
            .filter_map(|(p, s)| Some((p.home, (*s)?, p.weight)))
            .collect();
        let before = Similar { at: [self.now.at[0] + by[0], self.now.at[1] + by[1]], ..self.now };
        let (s, with) = common(&pairs, &before, AGREE[0])?;
        let known = self.points.iter().filter(|p| p.proof >= PROOF).count();
        Some((s, seen, with.iter().filter(|w| **w).count() as f64 / known.max(1) as f64))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A smooth texture without repeats, 0 to 1.
    fn texture(x: f64, y: f64, seed: f64) -> f64 {
        let mut v = 0.0;
        for i in 0..9 {
            let i = f64::from(i);
            let angle = 2.4 * i + seed;
            let f = 0.12 * 1.33f64.powf(i * 0.7);
            v += ((x * angle.cos() + y * angle.sin()) * f + seed * 7.0 * (i + 1.0)).sin() / 9.0;
        }
        (0.5 + 1.2 * v).clamp(0.0, 1.0)
    }

    /// `f` over the whole picture, worked out once.
    fn once(cell: &'static std::sync::OnceLock<Vec<f64>>, seed: f64) -> &'static [f64] {
        cell.get_or_init(|| (0..W * H).map(|i| texture((i % W) as f64, (i / W) as f64, seed)).collect())
    }

    const W: usize = 480;
    const H: usize = 270;

    /// A disc of radius 60 with its own texture before another.
    struct Scene {
        /// Where the disc's middle is, its size and turn.
        thing: fn(f64) -> ([f64; 2], f64, f64),
        light: fn(f64) -> (f64, f64),
        noise: f64,
        /// Something else goes over it: the x its right edge has reached.
        cover: Option<fn(f64) -> f64>,
    }

    impl Default for Scene {
        fn default() -> Scene {
            Scene { thing: |_| ([200.0, 130.0], 1.0, 0.0), light: |_| (1.0, 0.0), noise: 0.0, cover: None }
        }
    }

    impl Scene {
        fn at(&self, i: usize) -> Luma {
            let t = i as f64;
            let (c, s, a) = (self.thing)(t);
            let (gain, lift) = (self.light)(t);
            let mut seed = 0x1234_5678u64 + 977 * i as u64;
            let noise: Vec<f64> = (0..W * H)
                .map(|_| {
                    seed ^= seed << 13;
                    seed ^= seed >> 7;
                    seed ^= seed << 17;
                    ((seed >> 40) as f64 / f64::from(1 << 24) - 0.5) * 2.0
                })
                .collect();
            static BEHIND: std::sync::OnceLock<Vec<f64>> = std::sync::OnceLock::new();
            let behind = once(&BEHIND, 5.0);
            Luma::new(W, H, |x, y| {
                let place = y * W + x;
                let (x, y) = (x as f64, y as f64);
                let (dx, dy) = (x - c[0], y - c[1]);
                let (sin, cos) = a.sin_cos();
                let (u, v) = ((cos * dx + sin * dy) / s, (cos * dy - sin * dx) / s);
                let edge = (60.5 - u.hypot(v)).clamp(0.0, 1.0);
                let mut p = behind[place] * (1.0 - edge);
                if edge > 0.0 {
                    p += texture(u, v, 1.0) * edge;
                }
                if self.cover.is_some_and(|f| x < f(t)) {
                    p = texture(x - self.cover.map_or(0.0, |f| f(t)), y, 9.0);
                }
                p * gain + lift + noise[place] * self.noise
            })
        }
    }

    /// A circle of the picture, `r` pixels round `c`.
    struct Circle([f64; 2], f64);

    impl Region for Circle {
        fn depth(&self, p: [f64; 2]) -> Option<f64> {
            let d = (p[0] * W as f64 - 0.5 - self.0[0]).hypot(p[1] * H as f64 - 0.5 - self.0[1]) / self.1;
            (d <= 1.0).then_some(1.0 - d)
        }
        fn bounds(&self) -> Rect {
            let (w, h) = (W as f64, H as f64);
            let ([x, y], r) = (self.0, self.1);
            [(x - r + 0.5) / w, (y - r + 0.5) / h, (x + r + 0.5) / w, (y + r + 0.5) / h]
        }
    }

    /// Follows the scene's disc: the largest error of its place, size and turn, and the frame
    /// it stopped at.
    fn run(scene: &Scene, frames: usize) -> ([f64; 3], Option<(usize, Lost)>) {
        let start = (scene.thing)(0.0);
        let mut last = scene.at(0);
        let mut t = Tracker::new(&last, 1.0, Box::new(Circle(start.0, 55.0))).expect("it begins");
        let mut worst = [0f64; 3];
        for i in 1..=frames {
            let next = scene.at(i);
            if let Err(why) = t.step(&last, &next) {
                return (worst, Some((i, why)));
            }
            let (c, s, a) = (scene.thing)(i as f64);
            let now = t.now();
            let q = now.map(start.0);
            let by = [(q[0] - c[0]).hypot(q[1] - c[1]), (now.scale() - s / start.1).abs(), (now.angle() - a).abs()];
            for (w, b) in worst.iter_mut().zip(by) {
                *w = w.max(b);
            }
            last = next;
        }
        (worst, None)
    }

    #[track_caller]
    fn holds(name: &str, scene: Scene, frames: usize, most: [f64; 3]) {
        let (worst, stop) = run(&scene, frames);
        println!("{name}: {worst:.4?} {stop:?}");
        assert_eq!(stop, None, "{name}: {worst:?}");
        assert!(worst.iter().zip(most).all(|(w, m)| *w <= m), "{name}: {worst:?}, at most {most:?}");
    }

    #[test]
    fn it_follows_what_it_was_put_on() {
        holds("still", Scene::default(), 20, [0.05, 0.001, 0.001]);
        holds(
            "pan",
            Scene { thing: |t| ([120.0 + 4.3 * t, 130.0 - 1.1 * t], 1.0, 0.0), ..Default::default() },
            50,
            [0.2, 0.004, 0.004],
        );
        let grows = |t: f64| ([240.0 + 1.0 * t, 135.0], 1.0 + 0.012 * t, 0.0);
        holds("grows", Scene { thing: grows, ..Default::default() }, 50, [0.4, 0.01, 0.008]);
        let turns = |t: f64| ([240.0, 135.0 + (t * 0.2).sin() * 10.0], 1.0, 0.03 * t);
        holds("turns", Scene { thing: turns, ..Default::default() }, 50, [0.4, 0.01, 0.01]);
        // A shaking hand: up to 25 pixels from one frame to the next (100 in HD), any way.
        let shakes =
            |t: f64| ([240.0 + 9.0 * (t * 1.9).sin(), 135.0 + 7.0 * (t * 2.7).cos()], 1.0, 0.01 * (t * 1.3).sin());
        holds("shakes", Scene { thing: shakes, ..Default::default() }, 50, [0.4, 0.008, 0.008]);
        let noisy = Scene { thing: |t| ([150.0 + 3.0 * t, 130.0], 1.0, 0.0), noise: 0.05, ..Default::default() };
        holds("noise", noisy, 50, [0.5, 0.01, 0.01]);
        // The light goes down to a third and up, with a lift.
        let light = |t: f64| (0.65 + 0.3 * (t * 0.25).cos(), 0.1 * (t * 0.1).sin());
        holds(
            "light",
            Scene { thing: |t| ([150.0 + 3.0 * t, 130.0], 1.0, 0.0), light, ..Default::default() },
            50,
            [0.3, 0.006, 0.006],
        );
    }

    #[test]
    fn it_stops_where_the_thing_goes() {
        // Out of the picture on the right: its middle is over the edge at frame 56.
        let (worst, stop) = run(&Scene { thing: |t| ([200.0 + 5.0 * t, 130.0], 1.0, 0.0), ..Default::default() }, 100);
        println!("out: {worst:?} {stop:?}");
        assert!(matches!(stop, Some((50..=66, Lost::Out))) && worst[0] < 1.5, "{worst:?} {stop:?}");
        // Covered from the left between frames 20 (its left edge) and 44 (all of it).
        let cover: fn(f64) -> f64 = |t| 40.0 + 5.0 * t;
        let (worst, stop) = run(&Scene { cover: Some(cover), ..Default::default() }, 100);
        println!("covered: {worst:?} {stop:?}");
        assert!(matches!(stop, Some((30..=44, Lost::Covered))) && worst[0] < 1.5, "{worst:?} {stop:?}");
        // All at once.
        let (_, stop) = run(&Scene { cover: Some(|t| if t < 10.0 { 0.0 } else { 480.0 }), ..Default::default() }, 100);
        assert_eq!(stop, Some((10, Lost::Covered)));
    }

    /// Half of it is covered from one frame to the next: the points there are not believed, one by
    /// one, before anything is asked of them all; the others are.
    #[test]
    fn a_covered_point_is_not_believed() {
        let scene = Scene { cover: Some(|t| if t < 1.0 { 0.0 } else { 200.0 }), ..Default::default() };
        let (first, next) = (scene.at(0), scene.at(1));
        let t = Tracker::new(&first, 1.0, Box::new(Circle([200.0, 130.0], 55.0))).unwrap();
        let area = [100.0, 30.0, 300.0, 230.0];
        let (_, seen, _) = t.guess(&Pyramid::of(&first, area), &Pyramid::of(&next, area), [0.0; 2]).unwrap();
        let side = |covered: bool| {
            let there = |x: f64| if covered { x < 190.0 } else { x > 210.0 };
            let of: Vec<bool> =
                t.points.iter().zip(&seen).filter(|(p, _)| there(p.home[0])).map(|(_, s)| s.is_some()).collect();
            (of.iter().filter(|b| **b).count(), of.len())
        };
        println!("covered {:?}, free {:?}", side(true), side(false));
        let ((wrong, covered), (right, free)) = (side(true), side(false));
        assert!(covered > 15 && free > 15 && wrong == 0 && right == free, "{wrong} of {covered}, {right} of {free}");
    }

    #[test]
    fn there_must_be_something_to_hold_on_to() {
        let begin = |f: &dyn Fn(usize, usize) -> f64| {
            Tracker::new(&Luma::new(W, H, f), 1.0, Box::new(Circle([200.0, 130.0], 55.0))).err()
        };
        assert_eq!(begin(&|_, _| 0.5), Some(Lost::Plain), "a wall");
        assert_eq!(begin(&|x, _| if x < 200 { 0.2 } else { 0.8 }), Some(Lost::Plain), "an edge");
        assert_eq!(begin(&|x, y| (x + y) as f64 / 750.0), Some(Lost::Plain), "a sky");
        assert_eq!(begin(&|x, y| texture(x as f64, y as f64, 1.0)), None);
        // Noise alone goes nowhere.
        let wall = |i| {
            let mut seed = 99u64 + i;
            let mut any = move || {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                (seed >> 40) as f64 / f64::from(1 << 24)
            };
            let v: Vec<f64> = (0..W * H).map(|_| 0.5 + 0.06 * (any() - 0.5)).collect();
            Luma::new(W, H, move |x, y| v[y * W + x])
        };
        if let Ok(mut t) = Tracker::new(&wall(1), 1.0, Box::new(Circle([200.0, 130.0], 55.0))) {
            assert!(t.step(&wall(1), &wall(2)).is_err());
        }
    }
}
