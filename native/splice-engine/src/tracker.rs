//! Following a part of a picture from frame to frame ([`Tracker`]): how the thing a window was put
//! on moves, grows and turns. Pictures in, motion out; [`crate::track`] reads the frames and knows
//! about clips.
//!
//! The rule above all others: a track that stops is better than a wrong one that nobody notices.
//!
//! * **Pictures.** The luma of the frames as they are stored ([`Luma`]); of an interlaced frame,
//!   the field that is shown first. They are made smaller so far that what is followed is always
//!   about [`SIZE`] pixels large ([`Luma::factor`]): the same thing is followed by the same points
//!   and distances in HD and in UHD.
//! * **Points.** Corners inside the window (Shi and Tomasi's measure: a patch that changes in
//!   every direction), spread over it, up to [`POINTS`]. Each keeps the picture it had when it was
//!   chosen, and never gets another.
//! * **Each frame** they are looked for by Lucas and Kanade's method on a pyramid, coarse to fine,
//!   and back again, from where the movement so far says they will be. What counts is a point's
//!   own picture, turned and scaled as the thing is now; brightness and contrast are taken out of
//!   it. That a point agrees with the frame before only carries it over a short gap: it says that
//!   something moves smoothly, not that it is still the same thing.
//! * **Together** they say one movement, scale and turn: the one that most of them agree on (random
//!   pairs, then least squares over those that agree). Whatever moves by itself is left out.
//! * **A new point** counts only after it has gone along with the others, to within [`STRICT`], for
//!   the better part of a second: something that slides in front of the thing does not.
//! * **The thing or what is around it.** Points in a ring round the window say how the
//!   surroundings move. Where the window holds two movements (drawn loosely, or something in
//!   front), the one that is not theirs and is nearer the middle is the thing's. (Both are asked:
//!   what is round a face is its body too.)
//! * **A repeating pattern** (a fence, bricks) fits itself one step further. How far apart its
//!   repeats are is measured at the start, and no frame may be further from the expected place
//!   than well under half of that.
//! * **How sure it is** ([`State`]). The window's ground is divided into cells, and those that had
//!   something to hold on to at the start are remembered for good: while half of them hold, it is
//!   sure. Below that it goes on in doubt for a while; the frames in doubt count only when it
//!   becomes sure again, else the track ends at the last sure one ([`Lost`]).

use std::sync::Arc;

use splice_media::{Family, FieldOrder, ScanType, VideoFrame};

/// The most points followed at once.
const POINTS: usize = 90;
/// Points needed to begin, and to go on.
const BEGIN: usize = 5;
const LEAST: usize = 4;
/// The narrowest a picture is made, pixels.
const NARROW: f64 = 960.0;
/// The size of a region, the square root of its area in pixels, that the distances below are for.
const SIZE: f64 = 130.0;
/// The share of the thing that must be seen to be sure; and to be still there in the last picture,
/// to go on for a while without.
const SURE: f64 = 0.45;
const CARRIED: f64 = 0.4;
/// The share of it in the picture from which it was not lost by leaving it.
const INSIDE: f64 = 0.75;
/// How like its picture a point is that needs no successor.
const WELL: f32 = 0.92;
/// Frames in a row it may not be found in at all.
const BLIND: u32 = 3;
/// Frames in a row a point is found elsewhere before it is a stranger.
const STRAY: u32 = 3;
/// Samples each way that a repeating pattern is looked for in, and half of what is compared.
const REACH: i64 = 24;
/// So near a place that something is before, nothing new is looked for, pixels: the patches overlap.
const NEAR: f64 = 10.0;
/// Half a patch's side.
const R: usize = 7;
const SIDE: usize = 2 * R + 1;
const N: usize = SIDE * SIDE;
/// How alike two patches must be (their correlation): from one frame to the next, and to a
/// point's first picture.
const ALIKE: f32 = 0.75;
const AS_FIRST: f32 = 0.8;
/// A patch with less contrast than this part of its picture's, or than a third of a step of 8 bits, is
/// not it, however alike.
const FADED: f32 = 20.0;
const LITTLE: f32 = 0.33 / 255.0 * SIDE as f32;
/// How far off the way there and back may end, pixels.
const RETURN: f64 = 0.8;
/// How far from the common movement a point may be, pixels: from one frame to the next; by its first
/// picture (a face that turns or speaks is not stiff); and one that is not believed yet.
const NEXT: f64 = 2.5;
const AGREE: f64 = 3.0;
const STRICT: f64 = 1.8;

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

/// A frame's luma, 0 to 65535, made smaller.
pub(crate) struct Luma {
    pub w: usize,
    pub h: usize,
    v: Vec<u16>,
}

impl Luma {
    #[cfg(test)]
    pub(crate) fn made(w: usize, h: usize, f: impl Fn(usize, usize) -> f64) -> Luma {
        let v = (0..w * h).map(|i| (f(i % w, i / w).clamp(0.0, 1.0) * 65535.0).round() as u16).collect();
        Luma { w, h, v }
    }

    /// By how much a picture `width` pixels wide is reduced, of which a part of `area` pixels is
    /// followed: so that this part always has about the same size, whatever the picture's, but a
    /// large part of a picture is not made smaller than that needs.
    pub fn factor(width: u32, area: f64) -> f64 {
        let f = (area.sqrt() / SIZE).min(f64::from(width) / NARROW);
        if f < 1.2 { 1.0 } else { f }
    }

    pub fn bytes(&self) -> usize {
        self.v.len() * 2
    }

    /// `frame`'s (R'G'B': ¼R + ½G + ¼B).
    pub fn of(frame: &VideoFrame, by: f64) -> Result<Luma, String> {
        let frame = &frame.to_cpu().map_err(|e| e.to_string())?;
        let k = by.max(1.0) as usize;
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
        let all = Luma { w, h, v };
        Ok(if by > k as f64 { all.shrunk(by / k as f64) } else { all })
    }

    /// It with `f` samples (1 to 2) to one each way, by the area they cover.
    fn shrunk(&self, f: f64) -> Luma {
        // The samples each new one covers, and how much of each.
        let parts = |n: usize| -> Vec<(usize, [f32; 3])> {
            let count = (n as f64 / f) as usize;
            let part = |i: usize| {
                let (a, b) = (i as f64 * f, (i + 1) as f64 * f);
                let first = (a as usize).min(n - 3);
                let of = |k: usize| {
                    let (x, y) = ((first + k) as f64, (first + k + 1) as f64);
                    ((b.min(y) - a.max(x)).max(0.0) / f) as f32
                };
                (first, [of(0), of(1), of(2)])
            };
            (0..count).map(part).collect()
        };
        let (across, down) = (parts(self.w), parts(self.h));
        let mut v = vec![0u16; across.len() * down.len()];
        let mut line = vec![0f32; self.w];
        for (out, (y, [a, b, c])) in v.chunks_mut(across.len()).zip(&down) {
            let row = |i: usize| &self.v[(y + i) * self.w..][..self.w];
            for (l, ((p, q), r)) in line.iter_mut().zip(row(0).iter().zip(row(1)).zip(row(2))) {
                *l = f32::from(*p) * a + f32::from(*q) * b + f32::from(*r) * c;
            }
            for (o, (x, [a, b, c])) in out.iter_mut().zip(&across) {
                let [p, q, r] = [line[*x], line[x + 1], line[x + 2]];
                *o = (p * a + q * b + r * c + 0.5) as u16;
            }
        }
        Luma { w: across.len(), h: down.len(), v }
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

pub(crate) struct Level {
    pub w: usize,
    pub h: usize,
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
pub(crate) struct Pyramid {
    x: usize,
    y: usize,
    pub levels: Vec<Level>,
}

/// Left, top, right, bottom, pixels.
pub(crate) type Rect = [f64; 4];

impl Pyramid {
    pub fn of(l: &Luma, r: Rect) -> Pyramid {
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
pub(crate) struct Patch {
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
    pub fn of(l: &Level, p: [f64; 2]) -> Option<Patch> {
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
    pub fn find(&self, l: &Level, mut p: [f64; 2], m: [[f64; 2]; 2], fine: f64) -> Option<([f64; 2], f32)> {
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
        // (With so little left of it, what is there may be anything: what a codec leaves in black.)
        if own < (self.contrast / FADED).max(LITTLE) {
            return None;
        }
        Some((p, both / (own * self.contrast).max(1e-9)))
    }
}

pub(crate) const STRAIGHT: [[f64; 2]; 2] = [[1.0, 0.0], [0.0, 1.0]];

/// Where the patch of `a` at `p` is in `b`, looked for from `start`; and how alike it is there.
pub(crate) fn follow(a: &Pyramid, b: &Pyramid, p: [f64; 2], start: [f64; 2], coarse: usize) -> Option<([f64; 2], f32)> {
    let mut at = start;
    let mut like = None;
    for l in (0..a.levels.len().min(b.levels.len()).min(coarse + 1)).rev() {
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
pub(crate) fn corners(
    l: &Level,
    inside: &dyn Fn([f64; 2]) -> bool,
    apart: f64,
    taken: &[[f64; 2]],
    most: usize,
) -> Vec<[f64; 2]> {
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
pub(crate) fn each<T: Sync, R: Send>(list: &[T], f: impl Fn(&T) -> R + Sync) -> Vec<R> {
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
    /// Its picture when it was chosen, and how the thing was then. It never gets another: a point
    /// that looks different is a new one, and has to prove itself.
    patch: Box<Patch>,
    then: Similar,
    weight: f64,
    cell: usize,
    /// It was there when tracking began.
    first: bool,
    /// Frames its picture was found where the thing says, frames since it was, and frames in a row
    /// it was found somewhere else.
    age: u32,
    missed: u32,
    stray: u32,
    like: f32,
    /// Frames since it looked as it did when it was chosen.
    changed: u32,
}

impl Point {
    /// It was there as it always was, and at once it is not: something is before it. (What turns
    /// away or changes looks less and less like its picture first.)
    fn hidden(&self, proof: u32) -> bool {
        self.missed > 0 && self.changed <= self.missed + proof / 2
    }
}

/// How one more frame went.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum State {
    /// Most of the thing was seen to be where the tracker says.
    Sure,
    /// It went on from the last picture, but not much of it looked as it should: that counts when
    /// it is sure again.
    Unsure,
    /// Nothing was found in this frame; the thing is where it was.
    Blind,
}

/// Cells of the region, each way.
const CELLS: usize = 6;

/// Follows a region of the first picture through those after it (or before).
pub(crate) struct Tracker {
    size: (usize, usize),
    /// A pixel's width over its height: positions are in square pixels.
    pixel: f64,
    /// How many times the usual size the region is: distances allowed go with it.
    unit: f64,
    /// Frames a new point goes along before it is believed.
    proof: u32,
    bounds: Rect,
    /// Places of the region at home, to see how much of it is in the picture.
    grid: Vec<[f64; 2]>,
    points: Vec<Point>,
    /// Where those were that something came before, and that have not been seen since.
    hidden: Vec<[f64; 2]>,
    /// The cells that had points when tracking began: what is to be seen of the thing.
    cells: Vec<Cell>,
    /// The weight of them all then: strangers that go do not leave less than half of it to be seen.
    whole: f64,
    region: Box<dyn Region + Send + Sync>,
    now: Similar,
    /// How it moved in the last frame.
    speed: [f64; 2],
    /// Frames since most of the thing was last seen, and since anything of it was; and the last
    /// picture where it was.
    doubt: u32,
    blind: u32,
    last: Arc<Luma>,
    /// How far off the pattern under it repeats.
    repeat: Option<f64>,
    /// What is round the region: places there at home and now, and how it all moved.
    round: Vec<([f64; 2], [f64; 2])>,
    world: Option<Similar>,
    /// Points wanted, and how far apart, at home.
    want: usize,
    apart: f64,
    since: u32,
}

#[derive(Clone, Copy, Default)]
struct Cell {
    middle: [f64; 2],
    weight: f64,
    wanted: bool,
}

/// One frame's points, by their first pictures.
struct Own {
    /// Where the thing should be, and somewhere else.
    here: Option<([f64; 2], f32)>,
    away: Option<[f64; 2]>,
}

impl Tracker {
    /// Begins on `first`, whose pixels are `pixel` times as wide as high; `rate` frames a second.
    pub fn new(
        first: &Arc<Luma>,
        pixel: f64,
        rate: f64,
        region: Box<dyn Region + Send + Sync>,
    ) -> Result<Tracker, Lost> {
        let (w, h) = (first.w as f64, first.h as f64);
        let b = region.bounds();
        let px = [b[0] * w - 0.5, b[1] * h - 0.5, b[2] * w - 0.5, b[3] * h - 0.5];
        let mut grid = Vec::new();
        let mut cells = vec![Cell::default(); CELLS * CELLS];
        const FINE: usize = 4 * CELLS;
        for i in 0..FINE * FINE {
            let (u, v) = (((i % FINE) as f64 + 0.5) / FINE as f64, ((i / FINE) as f64 + 0.5) / FINE as f64);
            let p = [b[0] + (b[2] - b[0]) * u, b[1] + (b[3] - b[1]) * v];
            if let Some(depth) = region.depth(p) {
                let at = [(p[0] * w - 0.5) * pixel, p[1] * h - 0.5];
                grid.push(at);
                let c = &mut cells[i / FINE / 4 * CELLS + i % FINE / 4];
                c.weight += (0.3 + 0.7 * depth) / 16.0;
                c.middle = [c.middle[0] + at[0], c.middle[1] + at[1]];
            }
        }
        let area = (px[2] - px[0]) * (px[3] - px[1]) * grid.len() as f64 / (FINE * FINE) as f64;
        let mut count = [0f64; CELLS * CELLS];
        let bounds = [px[0] * pixel, px[1], px[2] * pixel, px[3]];
        for p in &grid {
            count[cell_of(&bounds, *p)] += 1.0;
        }
        cells.iter_mut().zip(count).for_each(|(c, n)| c.middle = c.middle.map(|v| v / n.max(1.0)));
        let mut t = Tracker {
            size: (first.w, first.h),
            pixel,
            unit: ((area * pixel).sqrt() / SIZE).max(1.0),
            proof: ((rate * 0.8) as u32).clamp(12, 60),
            bounds,
            grid,
            points: Vec::new(),
            hidden: Vec::new(),
            cells,
            whole: 0.0,
            region,
            now: Similar::NONE,
            speed: [0.0; 2],
            doubt: 0,
            blind: 0,
            last: first.clone(),
            repeat: None,
            round: Vec::new(),
            world: Some(Similar::NONE),
            want: ((area / 120.0) as usize).clamp(BEGIN + 1, POINTS),
            apart: ((area / POINTS as f64).sqrt() * 0.6).clamp(5.0, 40.0),
            since: 0,
        };
        if t.share_in() <= 0.0 {
            return Err(Lost::Out);
        }
        let picture = Pyramid::of(first, t.around(0.0));
        t.choose(&picture, true);
        if t.points.len() < BEGIN {
            return Err(Lost::Plain);
        }
        for p in &t.points {
            t.cells[p.cell].wanted = true;
        }
        t.whole = weight_of(&t.cells);
        t.repeat = t.repeats(&Pyramid::of(first, t.around(REACH as f64 * 4.0)));
        t.look_round(first);
        Ok(t)
    }

    /// Square pixels to the picture's.
    fn pixels(&self, p: [f64; 2]) -> [f64; 2] {
        [p[0] / self.pixel, p[1]]
    }

    fn square(&self, p: [f64; 2]) -> [f64; 2] {
        [p[0] * self.pixel, p[1]]
    }

    fn within(&self, p: [f64; 2]) -> bool {
        let p = self.pixels(p);
        p[0] > -0.5 && p[1] > -0.5 && p[0] < self.size.0 as f64 - 0.5 && p[1] < self.size.1 as f64 - 0.5
    }

    /// The share of the region that is in the picture now.
    fn share_in(&self) -> f64 {
        let count = self.grid.iter().filter(|p| self.within(self.now.map(**p))).count();
        count as f64 / self.grid.len().max(1) as f64
    }

    /// The box round it as `s` puts it with `margin` more, picture pixels.
    fn box_of(&self, s: &Similar, margin: f64) -> Rect {
        let b = self.bounds;
        let all = [[b[0], b[1]], [b[2], b[1]], [b[0], b[3]], [b[2], b[3]]].map(|p| self.pixels(s.map(p)));
        let least = |c: usize| all.iter().map(|p| p[c]).fold(f64::MAX, f64::min);
        let most = |c: usize| all.iter().map(|p| p[c]).fold(f64::MIN, f64::max);
        [least(0) - margin, least(1) - margin, most(0) + margin, most(1) + margin]
    }

    fn around(&self, margin: f64) -> Rect {
        self.box_of(&self.now, margin + (SIDE + 2) as f64)
    }

    fn believed(&self, p: &Point) -> bool {
        p.first || p.age >= self.proof
    }

    /// Adds points where there are none, until there are enough.
    fn choose(&mut self, picture: &Pyramid, first: bool) {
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
        // (One that looks less and less like its picture gets a successor in good time.)
        let well = |p: &&Point| p.missed <= 2 && p.like >= WELL;
        let taken: Vec<[f64; 2]> =
            self.points.iter().filter(well).map(|p| picture.down(self.pixels(self.now.map(p.home)), l)).collect();
        let apart = (self.apart * self.now.scale() / k).max(4.0);
        let room = self.want.saturating_sub(taken.len()).min((2 * POINTS).saturating_sub(self.points.len()));
        let found = corners(&picture.levels[l], &|p| depth(home(p)).is_some(), apart, &taken, 4 * room);
        // No part of it gets most of them for being the most striking.
        let mut in_cell = [0usize; CELLS * CELLS];
        self.points.iter().filter(well).for_each(|p| in_cell[p.cell] += 1);
        let parts = self.cells.iter().filter(|c| c.weight > 0.0).count().max(1);
        let most = (2 * self.want).div_ceil(parts).max(2);
        // Where the thing is known to look otherwise, what is there now is not the thing.
        let known = |p: &&Point| self.believed(p) && p.hidden(self.proof);
        let hidden: Vec<[f64; 2]> =
            self.points.iter().filter(known).map(|p| p.home).chain(self.hidden.iter().copied()).collect();
        let mut new = Vec::new();
        for p in found {
            let at = picture.up(p, l);
            let Some(patch) = Patch::of(&picture.levels[0], picture.down(at, 0)) else { continue };
            let home = back.map(self.square(at));
            let Some(depth) = depth(home) else { continue };
            let cell = cell_of(&self.bounds, home);
            if in_cell[cell] >= most
                || new.len() >= room
                || hidden.iter().any(|h| (h[0] - home[0]).hypot(h[1] - home[1]) < NEAR)
            {
                continue;
            }
            in_cell[cell] += 1;
            let weight = 0.3 + 0.7 * depth;
            let patch = Box::new(patch);
            let then = self.now;
            new.push(Point {
                home,
                patch,
                then,
                weight,
                cell,
                first,
                age: 0,
                missed: 0,
                stray: 0,
                like: 1.0,
                changed: 0,
            });
        }
        self.points.extend(new);
        self.since = 0;
    }

    /// How the thing has moved since the first picture, in square pixels of it.
    pub fn now(&self) -> Similar {
        self.now
    }

    /// The share of what was to be seen of the thing (and is in the picture) where `found` says a
    /// point is.
    fn seen(&self, found: &dyn Fn(usize) -> bool) -> f64 {
        let mut with = [false; CELLS * CELLS];
        for (i, p) in self.points.iter().enumerate() {
            with[p.cell] |= found(i);
        }
        let (mut out, mut seen) = (0.0, 0.0);
        for (c, with) in self.cells.iter().zip(with).filter(|c| c.0.wanted) {
            let inside = self.within(self.now.map(c.middle));
            out += if inside { 0.0 } else { c.weight };
            seen += if inside && with { c.weight } else { 0.0 };
        }
        seen / (weight_of(&self.cells).max(self.whole / 2.0) - out).max(1e-9)
    }

    /// Goes on to `next`. Not to see the thing in a few frames is no loss: a flash, something that
    /// flies past.
    pub fn step(&mut self, next: Arc<Luma>) -> Result<State, Lost> {
        let last = self.last.clone();
        let (world, round) = (self.world, self.round.clone());
        let gone = self.go(&last, &next);
        if gone.is_err() {
            (self.world, self.round) = (world, round);
        }
        match gone {
            Ok(sure) => {
                (self.last, self.blind) = (next, 0);
                Ok(if sure { State::Sure } else { State::Unsure })
            }
            Err(Lost::Covered) if self.blind < BLIND => {
                self.blind += 1;
                Ok(State::Blind)
            }
            Err(Lost::Out) => Err(self.left()),
            Err(why) => Err(why),
        }
    }

    /// Whether it did leave the picture. Where it seemed to be in the last one may be anywhere:
    /// this goes by where it was, gone on as it went.
    fn left(&mut self) -> Lost {
        let by = self.speed.map(|v| v * f64::from(self.blind + 1));
        self.now.at = [self.now.at[0] + by[0], self.now.at[1] + by[1]];
        if self.share_in() < INSIDE { Lost::Out } else { Lost::Covered }
    }

    /// From `a`, the last picture it was seen in, to `b`. Whether most of it was there.
    fn go(&mut self, a: &Luma, b: &Luma) -> Result<bool, Lost> {
        let margin = (self.size.0 as f64 / 10.0).max(48.0) + self.speed[0].hypot(self.speed[1]);
        let rect = self.around(margin);
        let world = self.world_on(a, b);
        let (a, b) = (Pyramid::of(a, rect), Pyramid::of(b, rect));
        // On as it went; or else from where it is, or where the whole of it looks most alike (a
        // jolt, or a hand that turns round).
        let frames = f64::from(self.blind + 1);
        let mut best = self.guess(&a, &b, self.speed.map(|v| v * frames));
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
        let Some((rough, mut seen, _)) = best else { return Err(lost(self)) };

        // Each point's own first picture, from there.
        let level = &b.levels[0];
        let numbered: Vec<usize> = (0..self.points.len()).collect();
        let mut own = each(&numbered, |i| {
            let p = &self.points[*i];
            let at = rough.map(p.home);
            let then = p.then.inverse();
            let (x, y) = (rough.a * then.a - rough.b * then.b, rough.b * then.a + rough.a * then.b);
            let m = [[x, -y / self.pixel], [y * self.pixel, x]];
            let find = |from: [f64; 2]| {
                let (q, like) =
                    p.patch.find(level, b.down(self.pixels(from), 0), m, 0.01).filter(|f| f.1 >= AS_FIRST)?;
                let q = self.square(b.up(q, 0));
                (apart(q, from) <= (NEXT + AGREE) * self.unit).then_some((q, like))
            };
            let here = find(at);
            let away = seen[*i].filter(|_| here.is_none() && p.missed <= 2).and_then(find).map(|f| f.0);
            Own { here, away }
        });
        // They say how it moved. Those that look different just now, for as long as it is like that,
        // only by how they went on from the last picture.
        let trust = |p: &Point| {
            let long = f64::from(p.age.saturating_sub(self.proof)) / f64::from(4 * self.proof);
            if p.first { 1.0 } else { 0.3 + 0.7 * long.min(1.0) }
        };
        let mut pairs: Vec<Pair> = Vec::with_capacity(self.points.len());
        for (i, p) in self.points.iter().enumerate().filter(|(_, p)| self.believed(p)) {
            if let Some((q, _)) = own[i].here {
                pairs.push((p.home, q, p.weight * trust(p)));
            } else if let Some(q) = seen[i].filter(|_| p.missed <= self.doubt + 2) {
                pairs.push((p.home, q, p.weight * trust(p) * 0.1));
            }
        }
        let agree = AGREE * self.unit;
        let Some((mut now, _)) = common(&pairs, &rough, agree) else { return Err(lost(self)) };
        if let (Some(other), Some(world)) = (self.other(&own, &now), world)
            && self.surroundings(&now, &other, &world)
            && self.middle(&own, &other) > self.middle(&own, &now)
        {
            // (What went along with what is round it was never a part of it.)
            let there = |(p, o): (&Point, &Own)| {
                let at = o.here.map(|q| q.0).or(o.away);
                at.is_some_and(|q| apart(other.map(p.home), q) <= agree)
            };
            let keep: Vec<bool> = self.points.iter().zip(&own).map(there).collect();
            only(&mut self.points, &keep);
            only(&mut own, &keep);
            only(&mut seen, &keep);
            for (c, cell) in self.cells.iter_mut().enumerate() {
                cell.wanted = self.points.iter().any(|p| p.cell == c);
            }
            self.whole = weight_of(&self.cells);
            now = other;
        }
        let before = std::mem::replace(&mut self.now, now);
        let lost = |t: &mut Tracker| {
            let why = lost(t);
            t.now = before;
            why
        };
        let near = |p: &Point, q: [f64; 2]| {
            apart(now.map(p.home), q) <= self.unit * if self.believed(p) { AGREE } else { STRICT }
        };
        let here: Vec<bool> = self.points.iter().zip(&own).map(|(p, o)| o.here.is_some_and(|q| near(p, q.0))).collect();
        let on: Vec<bool> =
            self.points.iter().zip(&seen).zip(&here).map(|((p, s), h)| *h || s.is_some_and(|q| near(p, q))).collect();
        let held = self.seen(&|i| here[i] && self.believed(&self.points[i]));
        let carried =
            self.seen(&|i| on[i] && self.believed(&self.points[i]) && self.points[i].missed <= self.doubt + 2);
        let count = (0..here.len()).filter(|i| here[*i] && self.believed(&self.points[*i])).count();
        let share = self.share_in();
        if !(0.7..1.4).contains(&(now.scale() / before.scale())) {
            return Err(lost(self));
        }
        if share < 0.25 {
            return Err(Lost::Out);
        }
        let sure = held >= SURE && count >= LEAST;
        if !sure && (carried < CARRIED || self.doubt >= self.proof) {
            return Err(lost(self));
        }
        self.doubt = if sure { 0 } else { self.doubt + 1 };
        let middle = [(self.bounds[0] + self.bounds[2]) / 2.0, (self.bounds[1] + self.bounds[3]) / 2.0];
        let (from, to) = (before.map(middle), now.map(middle));
        self.speed = [(to[0] - from[0]) / frames, (to[1] - from[1]) / frames];

        let proof = self.proof;
        for (i, p) in self.points.iter_mut().enumerate() {
            let strange = !here[i] && (own[i].here.is_some() || own[i].away.is_some());
            p.stray = if strange { p.stray + 1 } else { 0 };
            if here[i] {
                (p.age, p.missed) = (p.age + 1, 0);
                p.like = own[i].here.map_or(p.like, |q| q.1);
                p.changed = if p.like >= WELL { 0 } else { p.changed + 1 };
            } else {
                p.missed += 1;
                p.changed += 1;
            }
        }
        // What is there but goes its own way was never a part of the thing; what is not seen may
        // come back, if it was believed.
        let strangers: Vec<usize> =
            self.points.iter().filter(|p| p.stray >= STRAY && p.first).map(|p| p.cell).collect();
        let hidden = &mut self.hidden;
        self.points.retain(|p| {
            let believed = p.first || p.age >= proof;
            let keep = p.stray < STRAY && p.missed <= if believed { 5 * proof } else { 1 };
            if !keep && believed && p.stray < STRAY && p.hidden(proof) && hidden.len() < 4 * POINTS {
                hidden.push(p.home);
            }
            keep
        });
        for c in strangers {
            let with = self.points.iter().any(|p| p.cell == c && p.first);
            self.cells[c].wanted &= with;
        }
        self.since += 1;
        let well = self.points.iter().filter(|p| p.missed <= 2 && p.like >= WELL).count();
        if sure && well * 4 < self.want * 3 && self.since >= 4 {
            self.choose(&b, false);
        }
        Ok(sure)
    }

    /// The movement of those of the first points whose picture is found, but not where the thing
    /// is, if they have one of their own and are no small part.
    fn other(&self, own: &[Own], now: &Similar) -> Option<Similar> {
        let agree = AGREE * self.unit;
        let mut pairs: Vec<Pair> = Vec::new();
        for (p, o) in self.points.iter().zip(own).filter(|(p, _)| p.first) {
            let at = o.here.map(|q| q.0).or(o.away);
            if let Some(q) = at.filter(|q| apart(now.map(p.home), *q) > agree) {
                pairs.push((p.home, q, p.weight));
            }
        }
        if pairs.len() < LEAST {
            return None;
        }
        let (s, with) = common(&pairs, now, agree)?;
        (with.iter().filter(|w| **w).count() >= LEAST).then_some(s)
    }

    /// How near the region's middle, by their weights, the first points are that go along with `s`.
    fn middle(&self, own: &[Own], s: &Similar) -> f64 {
        let at = |o: &Own| o.here.map(|q| q.0).or(o.away);
        let with =
            |(p, o): &(&Point, &Own)| p.first && at(o).is_some_and(|q| apart(s.map(p.home), q) <= AGREE * self.unit);
        let (n, sum) =
            self.points.iter().zip(own).filter(with).fold((0.0, 0.0), |t, (p, _)| (t.0 + 1.0, t.1 + p.weight));
        sum / f64::max(n, 1.0)
    }

    /// Whether `now` goes along with what is round the region and `other` does not: the window was
    /// put on the other then.
    fn surroundings(&self, now: &Similar, other: &Similar, world: &Similar) -> bool {
        let b = self.bounds;
        let off = |s: &Similar| {
            let of = |p: [f64; 2]| apart(s.map(p), world.map(p));
            (of([b[0], b[1]]) + of([b[2], b[1]]) + of([b[0], b[3]]) + of([b[2], b[3]])) / 4.0
        };
        off(other) > 1.5 * self.unit && off(now) < 0.35 * off(other)
    }

    /// Finds the places round the region again, and says how they all moved.
    fn world_on(&mut self, a: &Luma, b: &Luma) -> Option<Similar> {
        let before = self.world?;
        let rect = {
            let mut r = [f64::MAX, f64::MAX, f64::MIN, f64::MIN];
            for (_, p) in &self.round {
                let p = self.pixels(*p);
                r = [r[0].min(p[0]), r[1].min(p[1]), r[2].max(p[0]), r[3].max(p[1])];
            }
            let m = 48.0;
            [r[0] - m, r[1] - m, r[2] + m, r[3] + m]
        };
        if self.round.len() < 6 {
            self.world = None;
            return None;
        }
        let (pa, pb) = (Pyramid::of(a, rect), Pyramid::of(b, rect));
        let to = each(&self.round, |(_, p)| {
            let from = self.pixels(*p);
            let (q, _) = follow(&pa, &pb, from, from, 9).filter(|f| f.1 >= ALIKE)?;
            Some(self.square(q))
        });
        let mut round: Vec<_> = self.round.iter().zip(to).filter_map(|(r, q)| Some((r.0, q?))).collect();
        let pairs: Vec<Pair> = round.iter().map(|(h, q)| (*h, *q, 1.0)).collect();
        let found = common(&pairs, &before, NEXT * self.unit);
        self.world = found.map(|(s, with)| {
            let mut with = with.iter();
            round.retain(|_| with.next() == Some(&true));
            s
        });
        self.round = round;
        if self.round.len() < 12 {
            self.look_round(b);
        }
        self.world
    }

    /// Chooses places to follow round the region.
    fn look_round(&mut self, l: &Luma) {
        let Some(world) = self.world else { return };
        let wide = (self.bounds[2] - self.bounds[0]).min(self.bounds[3] - self.bounds[1]) * self.now.scale();
        let (inner, outer) = (self.box_of(&self.now, wide * 0.15), self.box_of(&self.now, (wide * 0.6).max(24.0)));
        let picture = Pyramid::of(l, outer);
        let level = &picture.levels[0];
        let edge = (SIDE / 2 + 2) as f64;
        let free = |p: [f64; 2]| {
            let at = picture.up(p, 0);
            let out = at[0] < inner[0] || at[1] < inner[1] || at[0] > inner[2] || at[1] > inner[3];
            out && p[0] > edge && p[1] > edge && p[0] < level.w as f64 - edge && p[1] < level.h as f64 - edge
        };
        let back = world.inverse();
        self.round = corners(level, &free, wide / 8.0, &[], 32)
            .into_iter()
            .map(|p| {
                let at = self.square(picture.up(p, 0));
                (back.map(at), at)
            })
            .collect();
    }

    /// How far off the nearest place is that looks the same as the region's middle, if there is one
    /// that does not hang together with it (an edge looks the same all along).
    fn repeats(&self, picture: &Pyramid) -> Option<f64> {
        let m = [(self.bounds[0] + self.bounds[2]) / 2.0, (self.bounds[1] + self.bounds[3]) / 2.0];
        let half = [(self.bounds[2] - self.bounds[0]) / 2.0, (self.bounds[3] - self.bounds[1]) / 2.0];
        let mut nearest: Option<f64> = None;
        for (l, level) in picture.levels.iter().enumerate().take(3) {
            let k = f64::from(1u32 << l);
            let c = picture.down(self.pixels(m), l).map(|v| v.round() as i64);
            let r = [half[0] / self.pixel / k, half[1] / k].map(|v| (v as i64).clamp(4, REACH));
            let reach = REACH;
            let inside = |dx: i64, dy: i64| {
                let (x, y) = (c[0] + dx, c[1] + dy);
                x - r[0] >= 0 && y - r[1] >= 0 && x + r[0] < level.w as i64 && y + r[1] < level.h as i64
            };
            if !inside(0, 0) {
                continue;
            }
            let row = |dx: i64, dy: i64, y: i64| {
                let o = (c[1] + dy + y) * level.w as i64 + c[0] + dx - r[0];
                &level.v[o as usize..(o + 2 * r[0] + 1) as usize]
            };
            let n = ((2 * r[0] + 1) * (2 * r[1] + 1)) as f32;
            let stats = |dx: i64, dy: i64| {
                let mean = (-r[1]..=r[1]).map(|y| row(dx, dy, y).iter().sum::<f32>()).sum::<f32>() / n;
                let (mut own, mut both) = (1e-9f32, 0f32);
                for y in -r[1]..=r[1] {
                    for (p, q) in row(0, 0, y).iter().zip(row(dx, dy, y)) {
                        own += (q - mean) * (q - mean);
                        both += p * (q - mean);
                    }
                }
                (own, both)
            };
            let (own, _) = stats(0, 0);
            if own.sqrt() < 1e-3 {
                continue;
            }
            let side = (2 * reach + 1) as usize;
            let mut like = vec![0f32; side * side];
            for (i, v) in like.iter_mut().enumerate() {
                let (dx, dy) = ((i % side) as i64 - reach, (i / side) as i64 - reach);
                if inside(dx, dy) {
                    let (theirs, both) = stats(dx, dy);
                    *v = both / (own * theirs).sqrt();
                }
            }
            // What hangs together with it.
            let mut open = vec![(reach as usize) * side + reach as usize];
            let mut same = vec![false; side * side];
            while let Some(i) = open.pop() {
                if std::mem::replace(&mut same[i], true) {
                    continue;
                }
                let (x, y) = (i % side, i / side);
                for (x, y) in [(x.wrapping_sub(1), y), (x + 1, y), (x, y.wrapping_sub(1)), (x, y + 1)] {
                    if x < side && y < side && like[y * side + x] > 0.65 && !same[y * side + x] {
                        open.push(y * side + x);
                    }
                }
            }
            for (i, v) in like.iter().enumerate() {
                if *v > 0.8 && !same[i] {
                    let (dx, dy) = ((i % side) as f64 - reach as f64, (i / side) as f64 - reach as f64);
                    let far = (dx * self.pixel).hypot(dy) * k;
                    nearest = Some(nearest.map_or(far, |n| n.min(far)));
                }
            }
        }
        nearest
    }

    /// How far from where it should be the thing may be looked for, and the coarsest level where a
    /// pattern that repeats can still be told.
    fn reach(&self) -> (f64, usize) {
        self.repeat.map_or((f64::MAX, 9), |r| {
            let r = r * self.now.scale();
            (0.4 * r, ((r / 6.0).log2().floor().max(0.0)) as usize)
        })
    }

    /// By how much the region as a whole seems to have moved from `a` to `b`, roughly.
    fn search(&self, a: &Pyramid, b: &Pyramid) -> Option<[f64; 2]> {
        let r = self.around(-((SIDE + 2) as f64));
        // On the level where it is some 20 samples wide.
        let wide = (r[2] - r[0]).max(r[3] - r[1]);
        let (reach, coarse) = self.reach();
        let l =
            ((wide / 20.0).log2().round().max(0.0) as usize).min(a.levels.len().min(b.levels.len()) - 1).min(coarse);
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
                let by = [(x as f64 - x0 as f64) * k, (y as f64 - y0 as f64) * k];
                if apart(self.square(by), self.speed) > reach {
                    continue;
                }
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
                    best = (like, by);
                }
            }
        }
        (best.0 > 0.0).then(|| self.square(best.1))
    }

    /// Where the points are in `b` if it went on by `by`: the movement they agree on, each one's
    /// place, and the share of those that are known that agree.
    #[allow(clippy::type_complexity)]
    fn guess(&self, a: &Pyramid, b: &Pyramid, by: [f64; 2]) -> Option<(Similar, Vec<Option<[f64; 2]>>, f64)> {
        let (reach, coarse) = self.reach();
        let last = |p: &Point| p.missed <= self.doubt + 2;
        let seen: Vec<Option<[f64; 2]>> = each(&self.points, |p| {
            if !last(p) {
                return None;
            }
            let was = self.now.map(p.home);
            let from = self.pixels(was);
            let start = self.pixels([was[0] + by[0], was[1] + by[1]]);
            let (to, like) = follow(a, b, from, start, coarse)?;
            if like < ALIKE {
                return None;
            }
            // (Not from where it should end: that would be no proof.)
            let back_from = [to[0] - (start[0] - from[0]), to[1] - (start[1] - from[1])];
            let (back, _) = follow(b, a, to, back_from, coarse)?;
            (apart(back, from) <= RETURN).then(|| self.square(to))
        });
        let known = |p: &Point| self.believed(p) && last(p);
        let pairs: Vec<Pair> = self
            .points
            .iter()
            .zip(&seen)
            .filter(|(p, _)| known(p))
            .filter_map(|(p, s)| Some((p.home, (*s)?, p.weight * if p.first { 1.0 } else { 0.5 })))
            .collect();
        let before = Similar { at: [self.now.at[0] + by[0], self.now.at[1] + by[1]], ..self.now };
        let (s, with) = common(&pairs, &before, NEXT * self.unit)?;
        let middle = [(self.bounds[0] + self.bounds[2]) / 2.0, (self.bounds[1] + self.bounds[3]) / 2.0];
        let (from, to) = (self.now.map(middle), s.map(middle));
        if apart([to[0] - from[0], to[1] - from[1]], self.speed) > reach {
            return None;
        }
        let known = self.points.iter().filter(|p| known(p)).count();
        Some((s, seen, with.iter().filter(|w| **w).count() as f64 / known.max(1) as f64))
    }
}

fn weight_of(cells: &[Cell]) -> f64 {
    cells.iter().filter(|c| c.wanted).map(|c| c.weight).sum()
}

/// Those of `list` that are to be kept.
fn only<T>(list: &mut Vec<T>, keep: &[bool]) {
    let mut keep = keep.iter();
    list.retain(|_| keep.next() == Some(&true));
}

fn apart(p: [f64; 2], q: [f64; 2]) -> f64 {
    (p[0] - q[0]).hypot(p[1] - q[1])
}

/// The cell of `bounds` a place is in.
fn cell_of(b: &Rect, p: [f64; 2]) -> usize {
    let of = |v: f64, a: f64, b: f64| (((v - a) / (b - a).max(1e-9) * CELLS as f64).max(0.0) as usize).min(CELLS - 1);
    of(p[1], b[1], b[3]) * CELLS + of(p[0], b[0], b[2])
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

    #[test]
    fn it_is_worked_on_at_one_size() {
        // A tenth of the width, and as high.
        let size = |width: u32| {
            let side = f64::from(width) / 10.0;
            side / Luma::factor(width, side * side)
        };
        for width in [1280, 1920, 2048, 3840, 7680] {
            assert!((size(width) - SIZE).abs() < 0.1 * SIZE, "{width}: {}", size(width));
        }
        // Half of a picture stays large enough to see what is in it.
        assert_eq!(Luma::factor(3840, 1920.0 * 1920.0), 4.0);
        // And nothing is made larger.
        assert_eq!(Luma::factor(3840, 50.0 * 50.0), 1.0);
    }

    #[test]
    fn what_is_left_in_black_is_not_the_thing() {
        let picture = |light: f64| {
            let l = Luma::made(64, 64, |x, y| light * texture(x as f64, y as f64, 2.0));
            Pyramid::of(&l, [0.0, 0.0, 64.0, 64.0]).levels.swap_remove(0)
        };
        let patch = Patch::of(&picture(1.0), [30.0, 30.0]).unwrap();
        let there = |light: f64| patch.find(&picture(light), [31.0, 30.0], STRAIGHT, 0.01).map(|f| f.1 > 0.95);
        assert_eq!(there(0.1), Some(true), "in a shadow it is");
        assert_eq!(there(0.02), None, "it looks alike, but nothing is left of it");
        // Something faint, of which half a step of 8 bits is left.
        let faint = Patch::of(&picture(0.02), [30.0, 30.0]).unwrap();
        assert!(faint.find(&picture(0.02), [31.0, 30.0], STRAIGHT, 0.01).is_some());
        assert!(faint.find(&picture(0.002), [31.0, 30.0], STRAIGHT, 0.01).is_none());
    }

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
            Luma::made(W, H, |x, y| {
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

    /// Follows the scene's disc: the largest error of its place, size and turn, and the first frame
    /// after the last it was sure of.
    fn run(scene: &Scene, frames: usize) -> ([f64; 3], Option<(usize, Lost)>) {
        let start = (scene.thing)(0.0);
        let first = Arc::new(scene.at(0));
        let mut t = Tracker::new(&first, 1.0, 24.0, Box::new(Circle(start.0, 55.0))).expect("it begins");
        let (mut worst, mut sure) = ([0f64; 3], 0);
        for i in 1..=frames {
            match t.step(Arc::new(scene.at(i))) {
                Ok(State::Sure) => sure = i,
                // (What it is not sure of counts only once it is again.)
                Ok(_) => continue,
                Err(why) => return (worst, Some((sure + 1, why))),
            }
            let (c, s, a) = (scene.thing)(i as f64);
            let now = t.now();
            let q = now.map(start.0);
            let by = [(q[0] - c[0]).hypot(q[1] - c[1]), (now.scale() - s / start.1).abs(), (now.angle() - a).abs()];
            for (w, b) in worst.iter_mut().zip(by) {
                *w = w.max(b);
            }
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

    #[test]
    fn what_is_lost_inside_the_picture_has_not_left_it() {
        let scene = Scene { thing: |t| ([60.0 + 4.0 * t, 130.0], 1.0, 0.0), ..Default::default() };
        let t = |middle: f64| {
            let first = Arc::new(scene.at(0));
            Tracker::new(&first, 1.0, 24.0, Box::new(Circle([middle, 130.0], 40.0))).unwrap()
        };
        assert_eq!(t(200.0).left(), Lost::Covered);
        assert_eq!(t(10.0).left(), Lost::Out, "half of it was out");
        let mut going = t(50.0);
        going.speed = [-20.0, 0.0];
        assert_eq!(going.left(), Lost::Covered);
        // Three frames later it is.
        let mut going = t(50.0);
        (going.speed, going.blind) = ([-20.0, 0.0], 2);
        assert_eq!(going.left(), Lost::Out);
    }

    /// Where a known point vanished at once nothing new is chosen, though its picture was no longer
    /// quite its first one shortly before; where it had long looked otherwise, a new one is.
    #[test]
    fn nothing_is_chosen_where_something_is_before_it() {
        let first = Arc::new(Scene::default().at(0));
        // (How many of the new points are near where a known one was missed for three frames.)
        let near = |changed: u32| {
            let mut t = Tracker::new(&first, 1.0, 24.0, Box::new(Circle([200.0, 130.0], 55.0))).unwrap();
            let known = t.points.len();
            for p in &mut t.points {
                (p.missed, p.changed) = (3, changed);
            }
            let picture = Pyramid::of(&first, t.around(0.0));
            t.choose(&picture, false);
            let (old, new) = t.points.split_at(known);
            new.iter().filter(|n| old.iter().any(|o| apart(o.home, n.home) < NEAR)).count()
        };
        assert_eq!([near(3), near(3 + 5), near(3 + 9)], [0; 3]);
        assert!(near(3 + 30) > 10);
    }

    /// Two frames in which nothing is to be seen: what is round the thing is known after them as
    /// before, and so is how fast it goes.
    #[test]
    fn what_was_known_before_a_blind_frame_is_known_after_it() {
        let scene = Scene {
            thing: |t| ([120.0 + 9.0 * t, 130.0], 1.0, 0.0),
            light: |t| if (6.0..8.0).contains(&t) { (0.0, 0.5) } else { (1.0, 0.0) },
            ..Default::default()
        };
        let mut t = Tracker::new(&Arc::new(scene.at(0)), 1.0, 24.0, Box::new(Circle([120.0, 130.0], 55.0))).unwrap();
        for i in 1..=5 {
            assert_eq!(t.step(Arc::new(scene.at(i))), Ok(State::Sure), "{i}");
        }
        let (world, round) = (t.world, t.round.clone());
        assert!(world.is_some() && round.len() >= 12);
        for i in 6..=7 {
            assert_eq!(t.step(Arc::new(scene.at(i))), Ok(State::Blind), "{i}");
            assert!(t.world == world && t.round == round, "{i}");
        }
        assert_eq!(t.step(Arc::new(scene.at(8))), Ok(State::Sure));
        assert!(t.world.is_some());
        assert!((t.speed[0] - 9.0).abs() < 0.5 && t.speed[1].abs() < 0.5, "{:?}", t.speed);
    }

    /// Half of it is covered from one frame to the next: the points there are not believed, one by
    /// one, before anything is asked of them all; the others are.
    #[test]
    fn a_covered_point_is_not_believed() {
        let scene = Scene { cover: Some(|t| if t < 1.0 { 0.0 } else { 200.0 }), ..Default::default() };
        let (first, next) = (Arc::new(scene.at(0)), scene.at(1));
        let t = Tracker::new(&first, 1.0, 24.0, Box::new(Circle([200.0, 130.0], 55.0))).unwrap();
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
            Tracker::new(&Arc::new(Luma::made(W, H, f)), 1.0, 24.0, Box::new(Circle([200.0, 130.0], 55.0))).err()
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
            Arc::new(Luma::made(W, H, move |x, y| v[y * W + x]))
        };
        if let Ok(mut t) = Tracker::new(&wall(1), 1.0, 24.0, Box::new(Circle([200.0, 130.0], 55.0))) {
            assert!((2..9).all(|i| t.step(wall(i)) != Ok(State::Sure)));
        }
    }
}
