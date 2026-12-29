//! Depth that holds still. The net looks at every picture by itself: the same wall gets another
//! number in the next one, and a mask made of it flickers. Three things are done about it, a frame at
//! a time, with nothing in memory but the frame before:
//!
//! 1. **Where everything was** ([`Motion`]): blocks of the picture are looked for in the one before.
//! 2. **One scale**: the net's numbers are fitted (a factor and an offset) to those the same places had
//!    before, whatever moved by itself left out. The first picture's own range is 0 to 100 percent.
//! 3. **Smoothing along the motion**, where the picture and the depth say it is the same place: what
//!    was hidden, or changed its distance, is taken as the net gives it. So edges stay sharp.
//!
//! At a cut nothing is found again, and it begins anew. A flash or a few black pictures are no cut: what
//! was before them is kept until it is known that the shot does not go on ([`Steady::goes_on`]). A few
//! pictures of another place in the middle of a shot are a shot of their own ([`Steady::between`]).
//! Depths that were worked out apart are put on one scale the same way ([`Steady::onto`]).

/// How far a new value goes to the net's: the rest is what the place had before.
const NEW: f32 = 0.25;
/// Depths that differ by this much (percent) are mostly not the same place, or it has moved.
const SAME_DEPTH: f32 = 4.0;
/// So are places whose lightness differs by this much (a picture's own spread is 0.2).
const SAME_LIGHT: f32 = 0.05;
/// As far as a depth is stored, percent: what is nearer or farther gets the end of it, and says no more
/// than that.
pub const STORED: std::ops::RangeInclusive<f32> = -50.0..=150.0;
/// The side of a block that is looked for, samples.
const BLOCK: usize = 8;

/// Depths of the pictures of one shot, one after the other.
#[derive(Default)]
pub struct Steady {
    before: Option<Before>,
}

struct Before {
    /// Percent of the shot's depth: 0 near, 100 far.
    percent: Plane,
    look: Look,
}

/// What a picture is known again by.
#[derive(Clone)]
pub struct Look {
    light: Vec<Plane>,
    /// The part of it that is burnt out.
    burnt: f32,
}

impl Look {
    pub fn of(rgb: &[u8], width: u32, height: u32) -> Look {
        let white = |p: &&[u8; 3]| p.iter().all(|v| *v > 247);
        let all = rgb.as_chunks().0;
        let burnt = all.iter().filter(white).count() as f32 / all.len().max(1) as f32;
        Look { light: light(rgb, width as usize, height as usize), burnt }
    }

    /// Whether `now` is of the same shot, a moment later or before.
    pub fn goes_on(&self, now: &Look) -> bool {
        Motion::of(&now.light, &self.light).is_some()
    }

    /// All black, or white.
    fn is_nothing(&self) -> bool {
        let v = &self.light[0].v;
        v.iter().map(|v| f64::from(v * v)).sum::<f64>() < 0.02 * v.len() as f64
    }

    /// Whether `now`, which does not go on from this, may still be the same place, drowned in a flash or
    /// in the dark, or with a hand before the lens. Else it is a picture of its own.
    pub fn drowned(&self, now: &Look) -> bool {
        // (Of the same place, washed out or in part hidden, 0.6 to 0.9; of others up to 0.5. A strong
        // flash has less than that, but burns half of the picture out.)
        now.is_nothing() || now.burnt > 0.5 || Motion::found(&now.light, &self.light).1 > 0.6
    }
}

/// The net's lowest (farthest) and highest numbers in a picture, without the odd sample.
pub fn range(disparity: &[f32]) -> [f32; 2] {
    let mut some: Vec<f32> = disparity.iter().step_by(1 + disparity.len() / 50_000).copied().collect();
    if some.is_empty() {
        return [0.0, 1.0];
    }
    some.sort_unstable_by(f32::total_cmp);
    let at = |part: f32| some[(part * (some.len() - 1) as f32) as usize];
    [at(0.002), at(0.998)]
}

impl Steady {
    /// Goes on after a frame that was worked out before: its depths and its picture.
    pub fn after(percent: Vec<f32>, rgb: &[u8], width: u32, height: u32) -> Steady {
        let (width, height) = (width as usize, height as usize);
        let fits = percent.len() == width * height && rgb.len() == 3 * percent.len();
        let of = |v| Plane { w: width, h: height, v };
        Steady {
            before: fits.then(|| Before { percent: of(percent), look: Look::of(rgb, width as u32, height as u32) }),
        }
    }

    fn fitting(&self, width: u32, height: u32) -> Option<&Before> {
        self.before.as_ref().filter(|b| (b.percent.w, b.percent.h) == (width as usize, height as usize))
    }

    /// The next picture's depth, percent. `disparity`: the net's. `None`: it does not go on from the one
    /// before. Then a shot begins with it ([`Steady::begin`]), unless one of the next goes on
    /// ([`Steady::goes_on`]): then it is only in between ([`Steady::between`]).
    pub fn next(&mut self, disparity: &[f32], rgb: &[u8], width: u32, height: u32) -> Option<Vec<f32>> {
        let before = self.fitting(width, height)?;
        let look = Look::of(rgb, width, height);
        let percent = held(before, disparity, &look.light)?;
        let (w, h) = (width as usize, height as usize);
        self.before = Some(Before { percent: Plane { w, h, v: percent.clone() }, look });
        Some(percent)
    }

    /// What the picture before is known again by.
    pub fn look(&self) -> Option<&Look> {
        self.before.as_ref().map(|b| &b.look)
    }

    /// Whether a picture is of the shot of the one before.
    pub fn goes_on(&self, rgb: &[u8], width: u32, height: u32) -> bool {
        self.fitting(width, height).is_some_and(|b| b.look.goes_on(&Look::of(rgb, width, height)))
    }

    /// The depth of a picture in the middle of a shot that is not like the ones around it (a flash, black):
    /// the net's, as far as it is that of the place; else what was before it. The shot goes on from
    /// there as if it had not been. `None`: it is a picture of another place, and what was here says
    /// nothing about it (a shot of its own: [`Steady::begin`]).
    pub fn between(&self, disparity: &[f32], rgb: &[u8], width: u32, height: u32) -> Option<Vec<f32>> {
        let b = self.fitting(width, height)?;
        let look = Look::of(rgb, width, height);
        if !b.look.drowned(&look) {
            return None;
        }
        // (Of nothing but black or white the net makes something up.)
        let pairs: Vec<[f32; 3]> = disparity.iter().zip(&b.percent.v).step_by(13).map(|(d, p)| [*d, *p, 1.0]).collect();
        let line = fit(&pairs).filter(|(a, b)| !look.is_nothing() && alike(&pairs, *a, *b));
        Some(line.map_or_else(|| b.percent.v.clone(), |(a, b)| disparity.iter().map(|d| d * a + b).collect()))
    }

    /// The factor and the offset that put depths (percent) that were worked out apart, of a picture that
    /// goes on from the one before, on the scale of this. `None`: it does not go on.
    pub fn onto(&self, percent: &[f32], rgb: &[u8], width: u32, height: u32) -> Option<[f32; 2]> {
        let b = self.fitting(width, height)?;
        // (`fit` is made for numbers that grow with what is near.)
        let nearness: Vec<f32> = percent.iter().map(|p| -p).collect();
        let look = Look::of(rgb, width, height);
        let motion = Motion::of(&look.light, &b.look.light)?;
        let mut pairs = pairs(b, &nearness, &look.light[0], &motion);
        pairs.retain(|p| !cut_off(-p[0]));
        fit(&pairs).map(|(by, plus)| [-by, plus])
    }

    /// The depth of a shot's first picture. `shot`: the [`range`] that is 100 to 0 percent.
    pub fn begin(&mut self, disparity: &[f32], rgb: &[u8], width: u32, height: u32, shot: [f32; 2]) -> Vec<f32> {
        let [far, near] = shot;
        // (A picture without depth, a wall say, is not made to have some.)
        let deep = (near - far).max(0.05 * near.abs()).max(1e-3);
        let percent: Vec<f32> = disparity.iter().map(|d| (near - d) / deep * 100.0).collect();
        *self = Steady::after(percent.clone(), rgb, width, height);
        percent
    }
}

/// Depths across which a picture's own surfaces do not go within five samples, percent.
const JUMP: f32 = 8.0;

/// Makes the jumps of a depth sharp: a sample between a near thing and what is far behind it goes to
/// one of them. (There is nothing in between: a mask that takes the middle would draw a line round
/// everything near.)
pub fn crisp(percent: &mut [f32], width: u32) {
    let w = width as usize;
    let h = percent.len().checked_div(w).unwrap_or(0);
    if percent.is_empty() || percent.len() != w * h {
        return;
    }
    for _ in 0..2 {
        let (low, high) = (around(percent, w, f32::min), around(percent, w, f32::max));
        for ((p, low), high) in percent.iter_mut().zip(low).zip(high) {
            let deep = high - low;
            if deep > JUMP {
                let to = low + (((*p - low) / deep - 0.5) * 4.0 + 0.5).clamp(0.0, 1.0) * deep;
                *p += ((deep - JUMP) / JUMP).min(1.0) * (to - *p);
            }
        }
    }
}

/// The least (or the most) of the five by five samples round each.
fn around(d: &[f32], w: usize, of: fn(f32, f32) -> f32) -> Vec<f32> {
    let mut out = Vec::with_capacity(d.len());
    for line in d.chunks_exact(w) {
        out.extend((0..w).map(|x| line[x.saturating_sub(2)..(x + 3).min(w)].iter().copied().fold(line[x], of)));
    }
    let rows: Vec<&[f32]> = out.chunks_exact(w).collect();
    let mut all = Vec::with_capacity(d.len());
    for y in 0..rows.len() {
        let near = &rows[y.saturating_sub(2)..(y + 3).min(rows.len())];
        all.extend((0..w).map(|x| near.iter().fold(rows[y][x], |a, r| of(a, r[x]))));
    }
    all
}

/// Whether a depth may be one that was cut off when it was stored.
pub fn cut_off(percent: f32) -> bool {
    [STORED.start(), STORED.end()].iter().any(|e| (percent - **e).abs() < 0.1)
}

/// Most of the pairs are near a line.
fn alike(pairs: &[[f32; 3]], by: f32, plus: f32) -> bool {
    let near = pairs.iter().filter(|[x, y, _]| (x * by + plus - y).abs() < 2.0 * SAME_DEPTH).count();
    3 * near > 2 * pairs.len()
}

/// What the same places have now (`d`) and had before, and how surely they are the same.
fn pairs(b: &Before, d: &[f32], now: &Plane, motion: &Motion) -> Vec<[f32; 3]> {
    let (was, old) = (&b.percent, &b.look.light[0]);
    let (w, h) = (was.w, was.h);
    let mut pairs = Vec::with_capacity(w * h / 16);
    for y in (2..h).step_by(4) {
        for x in (2..w).step_by(4) {
            let [dx, dy] = motion.block(x / BLOCK, y / BLOCK);
            let (px, py) = (x as f32 + dx, y as f32 + dy);
            if inside(px, w) && inside(py, h) {
                let (there, off) = (was.at(px, py), (now.v[y * w + x] - old.at(px, py)) / SAME_LIGHT);
                if !cut_off(there) {
                    pairs.push([d[y * w + x], there, (-off * off).exp()]);
                }
            }
        }
    }
    pairs
}

/// `disparity` on the scale of the frame before, and smoothed; `None` after a cut.
fn held(b: &Before, disparity: &[f32], light: &[Plane]) -> Option<Vec<f32>> {
    let motion = Motion::of(light, &b.look.light)?;
    let (now, old, was) = (&light[0], &b.look.light[0], &b.percent);
    let (w, h) = (was.w, was.h);
    let (by, plus) = fit(&pairs(b, disparity, now, &motion))?;
    let mut out = Vec::with_capacity(w * h);
    for y in 0..h {
        for x in 0..w {
            let new = disparity[y * w + x] * by + plus;
            let mine = now.v[y * w + x];
            // Of the motions of the blocks around, the one that fits this sample.
            let mut best = (f32::MAX, new, 0.0);
            for [dx, dy] in motion.around(x, y) {
                let (px, py) = (x as f32 + dx, y as f32 + dy);
                if !inside(px, w) || !inside(py, h) {
                    continue;
                }
                let there = was.at(px, py);
                let (light, depth) = ((mine - old.at(px, py)) / SAME_LIGHT, (new - there) / SAME_DEPTH);
                let off = light * light + depth * depth;
                if off < best.0 {
                    best = (off, there, (-off).exp());
                }
            }
            out.push(new + (best.1 - new) * (1.0 - NEW) * best.2);
        }
    }
    Some(out)
}

fn inside(v: f32, n: usize) -> bool {
    v >= 0.0 && v <= (n - 1) as f32
}

/// The factor and the offset that make the first of each pair the second, by their weights (the
/// third), those that do not fit left out more and more. `None`: too few do.
fn fit(pairs: &[[f32; 3]]) -> Option<(f32, f32)> {
    let mut line: Option<(f64, f64)> = None;
    for round in 0..12 {
        // (Percent: from what a first guess may be off to what the net is.)
        let off = [30.0, 15.0, 8.0, 5.0, 3.0][round.min(4)];
        let (mut n, mut sx, mut sy, mut sxx, mut syy, mut sxy) = (0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
        for [x, y, w] in pairs {
            let (x, y) = (f64::from(*x), f64::from(*y));
            let mut w = f64::from(*w);
            if let Some((a, b)) = line {
                let e = (a * x + b - y) / off;
                w *= 1.0 / (1.0 + e * e).powi(2);
            }
            (n, sx, sy) = (n + w, sx + w * x, sy + w * y);
            (sxx, syy, sxy) = (sxx + w * x * x, syy + w * y * y, sxy + w * x * y);
        }
        if n < 0.02 * pairs.len() as f64 + 10.0 {
            return None;
        }
        let (mx, my) = (sx / n, sy / n);
        let (vx, vy, c) = (sxx / n - mx * mx, syy / n - my * my, sxy / n - mx * my);
        // Nearer is less. (Neither is more certain than the other: the slope between both ways to
        // fit, which does not shrink a little with every frame.)
        line = Some(if vx > 1e-9 && vy > 1e-4 && c < 0.0 {
            let a = -(vy / vx).sqrt();
            (a, my - a * mx)
        } else {
            // All at one distance: only the offset.
            let a = line.map_or(-1.0, |l| l.0);
            (a, my - a * mx)
        });
    }
    line.map(|(a, b)| (a as f32, b as f32))
}

// --------------------------------------------------------------------------------- the motion

/// Numbers in rows.
#[derive(Clone)]
struct Plane {
    w: usize,
    h: usize,
    v: Vec<f32>,
}

impl Plane {
    /// Between its samples; at its edges, the edge.
    fn at(&self, x: f32, y: f32) -> f32 {
        let (x, y) = (x.clamp(0.0, (self.w - 1) as f32), y.clamp(0.0, (self.h - 1) as f32));
        let (i, j) = (x as usize, y as usize);
        let (a, b) = (x - i as f32, y - j as f32);
        let (k, l) = ((i + 1).min(self.w - 1), (j + 1).min(self.h - 1));
        let row = |j: usize| self.v[j * self.w + i] * (1.0 - a) + self.v[j * self.w + k] * a;
        row(j) * (1.0 - b) + row(l) * b
    }

    fn half(&self) -> Plane {
        let (w, h) = ((self.w / 2).max(1), (self.h / 2).max(1));
        let mut v = Vec::with_capacity(w * h);
        for y in 0..h {
            for x in 0..w {
                let (a, b) = (2 * x, (2 * x + 1).min(self.w - 1));
                let (c, d) = (2 * y * self.w, (2 * y + 1).min(self.h - 1) * self.w);
                v.push((self.v[c + a] + self.v[c + b] + self.v[d + a] + self.v[d + b]) / 4.0);
            }
        }
        Plane { w, h, v }
    }
}

/// The lightness of a picture, and of it at half the size, and again, down to a few blocks. On a
/// common scale: a lamp that goes on, or a fade, is not a change of the place.
fn light(rgb: &[u8], w: usize, h: usize) -> Vec<Plane> {
    let one = |p: &[u8; 3]| (0.299 * f32::from(p[0]) + 0.587 * f32::from(p[1]) + 0.114 * f32::from(p[2])) / 255.0;
    let mut v: Vec<f32> = rgb.as_chunks().0.iter().map(one).collect();
    let n = v.len().max(1) as f64;
    let mean = (v.iter().map(|v| f64::from(*v)).sum::<f64>() / n) as f32;
    let spread = (v.iter().map(|v| f64::from((v - mean).powi(2))).sum::<f64>() / n).sqrt() as f32;
    // (Of a picture of nothing, not its noise alone.)
    let by = 0.2 / spread.max(0.02);
    v.iter_mut().for_each(|v| *v = (*v - mean) * by);
    let mut out = vec![Plane { w, h, v }];
    while out.len() < 6 && out.last().is_some_and(|p| p.w.min(p.h) >= 4 * BLOCK) {
        out.push(out.last().expect("one").half());
    }
    out
}

/// Where each block of a picture is in the one before, samples from where it is now.
struct Motion {
    across: usize,
    down: usize,
    by: Vec<[f32; 2]>,
}

impl Motion {
    /// `None`: the pictures have nothing to do with each other.
    fn of(now: &[Plane], before: &[Plane]) -> Option<Motion> {
        // (In a shot 0.9 and more, and half of them together; after a cut 0.2 to 0.6, and hardly any.)
        Some(Motion::found(now, before)).filter(|m| m.1 > 0.9).map(|m| m.0)
    }

    /// From the smallest picture to the largest, each step around what the one before found; and how much
    /// the picture before, moved by this, is like the one now.
    fn found(now: &[Plane], before: &[Plane]) -> (Motion, f64) {
        let mut found: Option<Motion> = None;
        for (a, b) in now.iter().zip(before).rev() {
            let (across, down) = (a.w.div_ceil(BLOCK), a.h.div_ceil(BLOCK));
            let mut by = Vec::with_capacity(across * down);
            for j in 0..down {
                for i in 0..across {
                    let (x, y) = (i * BLOCK, j * BLOCK);
                    // (Standing still first: it wins where nothing tells them apart.)
                    let mut tries = vec![[0, 0]];
                    let reach = match &found {
                        None => 4,
                        Some(f) => {
                            tries.extend(
                                f.around(x / 2, y / 2)
                                    .map(|[dx, dy]| [(2.0 * dx).round() as i32, (2.0 * dy).round() as i32]),
                            );
                            1
                        }
                    };
                    by.push(look(a, b, x, y, &tries, reach));
                }
            }
            found = Some(Motion { across, down, by });
        }
        let m = found.expect("at least one picture");
        let like = likeness(&m, &now[0], &before[0]) + m.together();
        (m, like)
    }

    fn block(&self, i: usize, j: usize) -> [f32; 2] {
        self.by[j.min(self.down - 1) * self.across + i.min(self.across - 1)]
    }

    /// The motions of the four blocks whose middles are around a sample.
    fn around(&self, x: usize, y: usize) -> [[f32; 2]; 4] {
        let first = |v: usize| (v + BLOCK / 2).checked_sub(BLOCK).map_or(0, |v| v / BLOCK);
        let (i, j) = (first(x), first(y));
        [self.block(i, j), self.block(i + 1, j), self.block(i, j + 1), self.block(i + 1, j + 1)]
    }

    /// The part of the blocks that go where the one beside them goes.
    fn together(&self) -> f64 {
        let near = |a: [f32; 2], b: [f32; 2]| (a[0] - b[0]).abs() + (a[1] - b[1]).abs() < 1.5;
        let mut n = 0;
        for j in 0..self.down {
            for i in 0..self.across {
                n += usize::from(
                    near(self.block(i, j), self.block(i + 1, j)) && near(self.block(i, j), self.block(i, j + 1)),
                );
            }
        }
        n as f64 / self.by.len() as f64
    }
}

/// How alike two pictures are once the motion is taken out: the correlation of their blocks' detail.
fn likeness(m: &Motion, now: &Plane, before: &Plane) -> f64 {
    let (mut ab, mut aa, mut bb) = (0f64, 0f64, 0f64);
    for y in (0..now.h).step_by(3) {
        for x in (0..now.w).step_by(3) {
            let [dx, dy] = m.block(x / BLOCK, y / BLOCK);
            // (Detail: what a sample differs by from one a little way off, along a slant.)
            let there = |p: &Plane, dx: f32, dy: f32| {
                let (x, y) = (x as f32 + dx, y as f32 + dy);
                p.at(x, y) - p.at(x + 12.0, y + 9.0)
            };
            let (a, b) = (f64::from(there(now, 0.0, 0.0)), f64::from(there(before, dx, dy)));
            (ab, aa, bb) = (ab + a * b, aa + a * a, bb + b * b);
        }
    }
    // (Two pictures of nothing are alike.)
    if aa.max(bb) < 1e-5 * (now.v.len() / 9) as f64 { 1.0 } else { ab / (aa * bb).sqrt().max(1e-12) }
}

/// Looks for the block at (`x`, `y`) of `a` in `b`: around the best of `tries`, to a part of a sample.
fn look(a: &Plane, b: &Plane, x: usize, y: usize, tries: &[[i32; 2]], reach: i32) -> [f32; 2] {
    let (right, bottom) = ((x + BLOCK).min(a.w), (y + BLOCK).min(a.h));
    let off = |dx: i32, dy: i32| {
        let mut sum = 0.0;
        for j in y..bottom {
            let k = (j as i32 + dy).clamp(0, b.h as i32 - 1) as usize * b.w;
            for i in x..right {
                let l = (i as i32 + dx).clamp(0, b.w as i32 - 1) as usize;
                sum += (a.v[j * a.w + i] - b.v[k + l]).abs();
            }
        }
        // (A little for going far, so that a plain wall stands still.)
        sum + 0.002 * (dx.abs() + dy.abs()) as f32
    };
    let mut best = (f32::MAX, [0, 0]);
    let consider = |best: &mut (f32, [i32; 2]), dx, dy| {
        let o = off(dx, dy);
        if o < best.0 {
            *best = (o, [dx, dy]);
        }
    };
    for [dx, dy] in tries {
        consider(&mut best, *dx, *dy);
    }
    let [cx, cy] = best.1;
    for dy in -reach..=reach {
        for dx in -reach..=reach {
            consider(&mut best, cx + dx, cy + dy);
        }
    }
    let (o, [dx, dy]) = best;
    // Between samples: the lowest place of the curve through it and its neighbours.
    let part = |l: f32, r: f32| {
        let curve = l + r - 2.0 * o;
        if curve > 1e-6 { ((l - r) / (2.0 * curve)).clamp(-0.5, 0.5) } else { 0.0 }
    };
    [dx as f32 + part(off(dx - 1, dy), off(dx + 1, dy)), dy as f32 + part(off(dx, dy - 1), off(dx, dy + 1))]
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: usize = 160;
    const H: usize = 96;

    fn noise(x: i64, y: i64) -> f32 {
        let n = (x.wrapping_mul(374_761_393) ^ y.wrapping_mul(668_265_263)).wrapping_mul(1_274_126_177);
        ((n ^ (n >> 16)) & 0xff) as f32 / 255.0
    }

    /// Something with detail of some samples.
    fn cloth(x: f32, y: f32) -> f32 {
        let (x, y) = (x / 11.0, y / 11.0);
        let (i, j) = (x.floor(), y.floor());
        let (a, b) = (x - i, y - j);
        let n = |k: f32, l: f32| noise((i + k) as i64, (j + l) as i64);
        (n(0.0, 0.0) * (1.0 - a) + n(1.0, 0.0) * a) * (1.0 - b) + (n(0.0, 1.0) * (1.0 - a) + n(1.0, 1.0) * a) * b
    }

    /// Where the thing in front is in frame `t`.
    fn thing(t: usize) -> [f32; 2] {
        [30.0 + 3.0 * t as f32, 30.0 + (t as f32 * 0.7).sin() * 4.0]
    }

    fn is_thing(t: usize, x: usize, y: usize) -> bool {
        let [l, u] = thing(t);
        (l..l + 40.0).contains(&(x as f32)) && (u..u + 36.0).contains(&(y as f32))
    }

    /// A picture of frame `t`: a thing goes by in front of a wall, and the camera pans. `light`:
    /// how bright; `other`: another place altogether.
    fn picture(t: usize, light: f32, other: f32) -> Vec<u8> {
        // (Another place has another size of detail.)
        let size = if other > 0.0 { 3.0 } else { 1.0 };
        let one = |i: usize| {
            let (x, y) = (i % W, i / W);
            let (fx, fy) = (x as f32, y as f32);
            let [l, u] = thing(t);
            let v = if is_thing(t, x, y) {
                0.55 + 0.45 * cloth(size * (fx - l) + 900.0, size * (fy - u) + other)
            } else {
                0.5 * cloth(size * (fx + 1.4 * t as f32) + other, size * fy + other)
            };
            [(v * light * 255.0) as u8; 3]
        };
        (0..W * H).flat_map(one).collect()
    }

    /// Its true disparity: the wall goes from 1 to 3, the thing is at 8.
    fn truth(t: usize) -> Vec<f32> {
        let wall = |y: usize| 1.0 + 2.0 * y as f32 / H as f32;
        (0..W * H).map(|i| if is_thing(t, i % W, i / W) { 8.0 } else { wall(i / W) }).collect()
    }

    /// What a net makes of it: on another scale every time, and not quite.
    fn net(t: usize) -> Vec<f32> {
        let (by, plus) = (1.0 + 0.15 * (t as f32 * 1.7).sin(), 0.4 * (t as f32 * 2.3).cos());
        let n = |i: usize| 0.3 * (noise(i as i64, 77 + t as i64) - 0.5);
        truth(t).iter().enumerate().map(|(i, d)| (d + n(i)) * by + plus).collect()
    }

    fn percent(d: f32, [far, near]: [f32; 2]) -> f32 {
        (near - d) / (near - far) * 100.0
    }

    /// As a worker does it.
    fn go(s: &mut Steady, disparity: &[f32], rgb: &[u8], shot: [f32; 2]) -> Vec<f32> {
        let (w, h) = (W as u32, H as u32);
        s.next(disparity, rgb, w, h).unwrap_or_else(|| s.begin(disparity, rgb, w, h, shot))
    }

    fn mean(v: impl Iterator<Item = f32>) -> f32 {
        let (sum, n) = v.fold((0.0, 0), |(s, n), v| (s + v, n + 1));
        sum / n as f32
    }

    #[test]
    fn a_wandering_scale_is_held_and_edges_stay_where_the_thing_is() {
        let mut s = Steady::default();
        let shot = range(&net(0));
        let first = go(&mut s, &net(0), &picture(0, 1.0, 0.0), shot);
        // (What the first frame made of the wall's top and of the thing.)
        let of = |t: usize, p: &[f32], thing: bool| {
            let d = truth(t);
            let on = move |i: &usize| if thing { d[*i] == 8.0 } else { d[*i] < 1.2 };
            mean((0..W * H).filter(on).map(|i| p[i]))
        };
        let (wall, front) = (of(0, &first, false), of(0, &first, true));
        assert!(wall > 85.0 && front < 5.0, "{wall} {front}");
        for t in 1..24 {
            let raw: Vec<f32> = net(t).iter().map(|d| percent(*d, shot)).collect();
            let p = go(&mut s, &net(t), &picture(t, 1.0, 0.0), shot);
            assert!((of(t, &p, false) - wall).abs() < 2.5, "{t}: the wall at {} of {wall}", of(t, &p, false));
            assert!((of(t, &p, true) - front).abs() < 2.5, "{t}: the thing at {} of {front}", of(t, &p, true));
            // No trail behind it, no hole before it.
            let middle = (wall + front) / 2.0;
            let wrong = (0..W * H).filter(|i| (p[*i] < middle) != (truth(t)[*i] == 8.0)).count();
            assert!(wrong < 30, "{t}: {wrong} places on the wrong side of the edge");
            if t == 5 {
                assert!((of(t, &raw, true) - front).abs() > 5.0, "(the net alone does wander)");
            }
        }
        // And it is calmer than the net: the noise on what stands still for the camera's eye.
        let rough = |p: &[f32]| mean((1..W * 12).map(|i| (p[i] - p[i - 1]).abs()));
        let raw: Vec<f32> = net(24).iter().map(|d| percent(*d, shot)).collect();
        let p = go(&mut s, &net(24), &picture(24, 1.0, 0.0), shot);
        assert!(rough(&p) < 0.6 * rough(&raw), "{} of {}", rough(&p), rough(&raw));
    }

    #[test]
    fn it_begins_anew_at_a_cut_and_only_there() {
        let mut s = Steady::default();
        let (shot, twice) = (range(&net(0)), |d: Vec<f32>| d.iter().map(|d| 2.0 * d).collect::<Vec<_>>());
        go(&mut s, &net(0), &picture(0, 0.6, 0.0), shot);
        // A lamp goes on: the same shot.
        let p = go(&mut s, &twice(net(1)), &picture(1, 0.9, 0.0), shot);
        let thing = (0..W * H).find(|i| is_thing(1, i % W, i / W)).unwrap() + 20 * W + 20;
        assert!(p[thing].abs() < 8.0, "held: {}", p[thing]);
        // Another place: its own numbers, on the shot's scale.
        let p = go(&mut s, &twice(net(2)), &picture(2, 1.0, 5000.0), shot);
        let want: Vec<f32> = twice(net(2)).iter().map(|d| percent(*d, shot)).collect();
        assert_eq!(p, want);
    }

    /// There and back again, many times: no small error may add up.
    #[test]
    fn it_does_not_drift() {
        let (mut s, shot) = (Steady::default(), range(&net(0)));
        let first = go(&mut s, &net(0), &picture(0, 1.0, 0.0), shot);
        let mut last = first.clone();
        for _ in 0..12 {
            for t in (1..12).chain((0..11).rev()) {
                last = go(&mut s, &net(t), &picture(t, 1.0, 0.0), shot);
            }
        }
        let off = mean(first.iter().zip(&last).map(|(a, b)| (a - b).abs()));
        assert!(off < 4.0, "after 264 frames it is {off} percent off");
    }

    #[test]
    fn it_goes_on_after_a_frame_that_is_there() {
        let (w, h) = (W as u32, H as u32);
        let (mut s, shot) = (Steady::default(), range(&net(0)));
        go(&mut s, &net(0), &picture(0, 1.0, 0.0), shot);
        let one = go(&mut s, &net(1), &picture(1, 1.0, 0.0), shot);
        let two = go(&mut s, &net(2), &picture(2, 1.0, 0.0), shot);
        assert_eq!(
            Steady::after(one, &picture(1, 1.0, 0.0), w, h).next(&net(2), &picture(2, 1.0, 0.0), w, h),
            Some(two)
        );
        // Backwards too, and not after what does not fit.
        assert!(Steady::after(vec![0.0; 7], &picture(1, 1.0, 0.0), w, h).before.is_none());
    }

    /// Something stands before the wall that was not there a frame ago: it is as near as the net says, with
    /// nothing of the wall it hides.
    #[test]
    fn what_was_not_there_before_is_taken_as_it_is() {
        let (mut s, shot) = (Steady::default(), [1.0, 8.0]);
        let new = |i: usize| (100..124).contains(&(i % W)) && (24..48).contains(&(i / W));
        go(&mut s, &truth(0), &picture(0, 1.0, 0.0), shot);
        let mut rgb = picture(1, 1.0, 0.0);
        let mut d = truth(1);
        for i in (0..W * H).filter(|i| new(*i)) {
            let v = 0.55 + 0.45 * cloth((i % W) as f32 + 3000.0, (i / W) as f32);
            rgb[3 * i..3 * i + 3].fill((v * 255.0) as u8);
            d[i] = 6.0;
        }
        let p = s.next(&d, &rgb, W as u32, H as u32).expect("the same shot");
        let of = |i: usize| (8.0 - 6.0) / 7.0 * 100.0 - p[i];
        let off = (0..W * H).filter(|i| new(*i)).map(|i| of(i).abs()).fold(0.0, f32::max);
        assert!(off < 3.0, "up to {off} percent of the wall is left");
    }

    /// Along the edge of a thing that moves by itself a block has something of both, and one motion. The
    /// samples of the other are found by that of a block beside it: they are held steady too.
    #[test]
    fn the_edge_of_a_thing_is_held_steady_too() {
        let (mut s, shot) = (Steady::default(), range(&net(0)));
        go(&mut s, &net(0), &picture(0, 1.0, 0.0), shot);
        let (mut held, mut raw) = (Vec::new(), Vec::new());
        for t in 1..24 {
            let p = go(&mut s, &net(t), &picture(t, 1.0, 0.0), shot);
            // The wall's samples in blocks that are mostly the thing's, and the thing's in the others.
            let of_thing = |i: usize| is_thing(t, i % W, i / W);
            let odd = |i: &usize| {
                let (x, y) = (i % W / BLOCK * BLOCK, i / W / BLOCK * BLOCK);
                let block = (0..BLOCK * BLOCK).map(|k| (y + k / BLOCK) * W + x + k % BLOCK);
                let its = block.filter(|k| of_thing(*k)).count();
                if of_thing(*i) { its < 24 } else { its > 40 }
            };
            let line = fit(&truth(t).iter().zip(&p).map(|(d, p)| [*d, *p, 1.0]).collect::<Vec<_>>()).unwrap();
            let (n, by) = (net(t), (1.0 + 0.15 * (t as f32 * 1.7).sin(), 0.4 * (t as f32 * 2.3).cos()));
            for i in (0..W * H).filter(odd).filter(|_| t > 8) {
                held.push((p[i] - (truth(t)[i] * line.0 + line.1)).abs());
                raw.push((((n[i] - by.1) / by.0 - truth(t)[i]) * line.0).abs());
            }
        }
        let (held, raw) = (mean(held.into_iter()), mean(raw.into_iter()));
        assert!(held < 0.7 * raw, "{held} of the net's {raw}");
    }

    /// Of a flash it knows the depth before it, or the net's on that scale, and it goes on behind it.
    #[test]
    fn what_is_in_between_changes_nothing() {
        let (w, h) = (W as u32, H as u32);
        let (mut s, shot) = (Steady::default(), range(&net(0)));
        let first = go(&mut s, &net(0), &picture(0, 1.0, 0.0), shot);
        let (flash, black) = (vec![255; 3 * W * H], vec![0; 3 * W * H]);
        for nothing in [&flash, &black] {
            assert_eq!(s.next(&net(5), nothing, w, h), None);
            assert!(s.goes_on(&picture(2, 1.0, 0.0), w, h) && !s.goes_on(&picture(2, 1.0, 5000.0), w, h));
            assert_eq!(s.between(&net(5), nothing, w, h).as_ref(), Some(&first));
        }
        // Half drowned in light, but the net still sees something.
        let half: Vec<u8> = picture(1, 3.0, 0.0);
        assert!(!s.goes_on(&half, w, h));
        let p = s.between(&net(1), &half, w, h).unwrap();
        let want: Vec<f32> = truth(1).iter().map(|d| percent(*d, range(&truth(0)))).collect();
        let off = mean(p.iter().zip(&want).map(|(a, b)| (a - b).abs()));
        assert!(off < 5.0, "{off}");
        // Blinded, it sees something else there: then it is as it was.
        let blind: Vec<f32> = (0..W * H).map(|i| 20.0 * noise((i % W / 20) as i64, (i / W / 20) as i64)).collect();
        assert_eq!(s.between(&blind, &half, w, h).as_ref(), Some(&first));
        let next = s.next(&net(2), &picture(2, 1.0, 0.0), w, h).expect("it goes on");
        assert!((next[2] - first[2]).abs() < 4.0, "{} and {}", next[2], first[2]);
        assert!(Steady::default().between(&net(1), &half, w, h).is_none());
        // Another place is no flash, whatever the net says of it: neither what was here nor its scale.
        for other in [net(5), truth(9)] {
            assert_eq!(s.between(&other, &picture(1, 1.0, 5000.0), w, h), None);
        }
    }

    #[test]
    fn a_flash_that_burns_half_of_a_picture_out_is_no_other_place() {
        let look = |rgb: &[u8]| Look::of(rgb, W as u32, H as u32);
        let here = look(&picture(0, 1.0, 0.0));
        let flash = look(&picture(1, 9.0, 0.0));
        let like = Motion::found(&flash.light, &here.light).1;
        assert!(flash.burnt > 0.5 && flash.burnt < 0.95 && like < 0.6 && !flash.is_nothing(), "{} {like}", flash.burnt);
        assert!(here.drowned(&flash));
        assert!(!here.drowned(&look(&picture(1, 1.0, 5000.0))));
    }

    #[test]
    fn depths_that_were_worked_out_apart_are_put_on_one_scale() {
        let (w, h) = (W as u32, H as u32);
        let of = |t: usize, shot| truth(t).iter().map(|d| percent(*d, shot)).collect::<Vec<_>>();
        let s = Steady::after(of(3, [1.0, 8.0]), &picture(3, 1.0, 0.0), w, h);
        let [by, plus] = s.onto(&of(4, [0.0, 20.0]), &picture(4, 1.0, 0.0), w, h).unwrap();
        // (0 and 100 percent there are 20 and 0 here.)
        let want = [percent(20.0, [1.0, 8.0]), percent(0.0, [1.0, 8.0])];
        assert!((plus - want[0]).abs() < 1.0 && (100.0 * by + plus - want[1]).abs() < 1.0, "{by} {plus}: {want:?}");
        assert!(s.onto(&of(4, [0.0, 20.0]), &picture(4, 1.0, 5000.0), w, h).is_none(), "another shot");
        // The thing is nearer than what is stored: the wall alone tells the scale.
        let near = |t| of(t, [1.0, 3.0]).iter().map(|v| v.max(*STORED.start())).collect::<Vec<_>>();
        let s = Steady::after(near(3), &picture(3, 1.0, 0.0), w, h);
        let next = s.onto(&of(4, [0.0, 20.0]), &picture(4, 1.0, 0.0), w, h).unwrap();
        let want = [percent(20.0, [1.0, 3.0]), percent(0.0, [1.0, 3.0])];
        assert!((next[1] - want[0]).abs() < 15.0 && (100.0 * next[0] + next[1] - want[1]).abs() < 3.0, "{next:?}");
        // The later ones were cut off, over more than half of the picture: what is left tells it.
        let some = |t| of(t, [1.0, 1.7]).iter().map(|v| v.max(*STORED.start())).collect::<Vec<_>>();
        assert!(some(4).iter().filter(|v| cut_off(**v)).count() > W * H / 2);
        let s = Steady::after(of(3, [1.0, 8.0]), &picture(3, 1.0, 0.0), w, h);
        let next = s.onto(&some(4), &picture(4, 1.0, 0.0), w, h).unwrap();
        let want = [percent(1.7, [1.0, 8.0]), percent(1.0, [1.0, 8.0])];
        assert!((next[1] - want[0]).abs() < 1.0 && (100.0 * next[0] + next[1] - want[1]).abs() < 1.0, "{next:?}");
    }

    #[test]
    fn a_flat_wall_is_not_given_a_depth() {
        let flat: Vec<f32> = (0..W * H).map(|i| 5.0 + 0.02 * noise(i as i64, 3)).collect();
        let p = Steady::default().begin(&flat, &picture(0, 1.0, 0.0), W as u32, H as u32, range(&flat));
        assert!(p.iter().all(|v| v.abs() < 10.0));
        let none = Steady::default().begin(&[0.0; 4], &[0; 12], 2, 2, range(&[0.0; 4]));
        assert!(none.iter().all(|v| v.is_finite()));
    }

    #[test]
    fn a_jump_has_nothing_in_between() {
        // A near thing (10) before a far wall (90), soft over four samples, on a floor from 20 to 60.
        let w = 64;
        let of = |x: usize, y: usize| match y {
            0..32 => [90.0, 74.0, 58.0, 42.0, 26.0, 10.0][(x as i32 - 28).clamp(0, 5) as usize],
            _ => 20.0 + 40.0 * (y - 32) as f32 / 31.0,
        };
        let soft: Vec<f32> = (0..w * 64).map(|i| of(i % w, i / w)).collect();
        let mut d = soft.clone();
        crisp(&mut d, w as u32);
        for y in 0..28 {
            for x in 0..w {
                let v = d[y * w + x];
                // (The two in the very middle, 58 and 42 before, get nine tenths of the way.)
                let off = if [30, 31].contains(&x) { 8.5 } else { 1.5 };
                assert!((v - 90.0).abs() < off || (v - 10.0).abs() < off, "{x}, {y}: {v}");
                assert!((x <= 30) == (v > 50.0), "it stays where it was: {x}, {y}: {v}");
            }
        }
        assert_eq!(d[40 * w..], soft[40 * w..], "a floor that goes away is no jump");
        crisp(&mut [], 0);
        crisp(&mut [1.0; 7], 3);
    }
}
