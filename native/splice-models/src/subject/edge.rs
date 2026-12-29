//! The outline of the nets is 256 cells wide. Here its edge is laid on the picture's own: hair, fingers
//! and seams come from the full picture, by a guided filter (He, Sun and Tang, 2010) with the picture's
//! three colours as the guide, in a band along the outline only. Further in it is all inside, further
//! out all outside, whatever the picture looks like there.

use super::CELLS;
use super::shot::{LIMIT, Picture};

/// How the edge is laid.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Edge {
    /// How far the filter looks, in cells.
    pub reach: f32,
    /// How much two colours must differ to be two things (their variance, colours being 0 to 1).
    pub smooth: f32,
    /// How far from the outline the picture decides, in cells.
    pub band: usize,
    /// The share of a pixel up to which it counts as outside (and from one less this as inside).
    pub firm: f32,
    /// How much of the outline the colours round a place must explain to be believed: from the first of
    /// these a little, from the second wholly. Dark hair before a dark door explains nothing.
    pub told: (f32, f32),
    pub times: usize,
}

impl Default for Edge {
    fn default() -> Edge {
        Edge { reach: 3.0, smooth: 3e-5, band: 2, firm: 0.15, told: (0.5, 0.8), times: 2 }
    }
}

/// The share of each pixel of `picture` that is inside, 0 to 255: `cells` are [`CELLS`] x [`CELLS`]
/// numbers over the whole picture, over 0 inside.
pub fn lay(picture: &Picture, cells: &[f32], edge: Edge) -> Vec<u8> {
    let (w, h) = (picture.width, picture.height);
    let mut out = vec![0u8; w * h];
    if w == 0 || h == 0 || cells.len() != CELLS * CELLS || picture.rgb.len() != w * h * 3 {
        return out;
    }
    let cells = &mended(cells);
    let (across, down) = (steps(w), steps(h));
    // Where the outline goes, and that made wider.
    let sign = |x: usize, y: usize| cells[y * CELLS + x] > 0.0;
    let mut near = vec![false; CELLS * CELLS];
    let (mut x0, mut y0, mut x1, mut y1) = (CELLS, CELLS, 0, 0);
    for y in 0..CELLS {
        for x in 0..CELLS {
            let me = sign(x, y);
            if (x + 1 < CELLS && sign(x + 1, y) != me) || (y + 1 < CELLS && sign(x, y + 1) != me) {
                let b = edge.band;
                let (l, r) = (x.saturating_sub(b), (x + 1 + b).min(CELLS - 1));
                let (t, d) = (y.saturating_sub(b), (y + 1 + b).min(CELLS - 1));
                (t..=d).for_each(|y| near[y * CELLS + l..=y * CELLS + r].fill(true));
                (x0, y0, x1, y1) = (x0.min(l), y0.min(t), x1.max(r), y1.max(d));
            }
        }
    }
    for (y, line) in out.chunks_exact_mut(w).enumerate() {
        line.iter_mut().zip(&across).for_each(|(o, a)| *o = (share(cell(cells, a, &down[y])) * 255.0).round() as u8);
    }
    if x0 > x1 {
        return out;
    }
    // The part of the picture the band is in, and round it what the filter looks at.
    let far = (edge.reach * (w as f32).max(h as f32) / CELLS as f32).max(1.0);
    let by = ((far / 4.0) as usize).clamp(1, 8);
    let r = ((far / by as f32).round() as usize).max(1);
    let pad = 2 * r * by + by;
    let from = |c: usize, of: usize| (c * of / CELLS).saturating_sub(pad) / by * by;
    let to = |c: usize, of: usize| (((c + 1) * of).div_ceil(CELLS) + pad).min(of);
    let (left, right, top, bottom) = (from(x0, w), to(x1, w), from(y0, h), to(y1, h));
    let (sw, sh) = ((right - left).div_ceil(by), (bottom - top).div_ceil(by));

    // Each time from what came of the one before: an edge that is a little off moves the rest of the way.
    for _ in 0..edge.times {
        // The guide (its colours, 0 to 1) and the outline, `by` times smaller.
        let mut means: Vec<Vec<f32>> = vec![vec![0.0; sw * sh]; 14];
        for y in 0..sh {
            let (l0, l1) = (top + y * by, (top + (y + 1) * by).min(bottom));
            for x in 0..sw {
                let (p0, p1) = (left + x * by, (left + (x + 1) * by).min(right));
                let (mut sum, mut p) = ([0f32; 3], 0f32);
                for l in l0..l1 {
                    p += out[l * w + p0..l * w + p1].iter().map(|v| f32::from(*v)).sum::<f32>();
                    for q in picture.rgb[(l * w + p0) * 3..(l * w + p1) * 3].as_chunks::<3>().0 {
                        (0..3).for_each(|c| sum[c] += f32::from(q[c]));
                    }
                }
                let all = ((l1 - l0) * (p1 - p0)) as f32 * 255.0;
                let (g, p) = (sum.map(|s| s / all), p / all);
                let all = [
                    g[0],
                    g[1],
                    g[2],
                    p,
                    g[0] * p,
                    g[1] * p,
                    g[2] * p,
                    g[0] * g[0],
                    g[0] * g[1],
                    g[0] * g[2],
                    g[1] * g[1],
                    g[1] * g[2],
                    g[2] * g[2],
                    p * p,
                ];
                means.iter_mut().zip(all).for_each(|(m, v)| m[y * sw + x] = v);
            }
        }
        means.iter_mut().for_each(|m| mean(m, sw, sh, r));
        let mut fit: Vec<Vec<f32>> = vec![vec![0.0; sw * sh]; 5];
        for i in 0..sw * sh {
            let m: [f32; 14] = std::array::from_fn(|k| means[k][i]);
            let (g, p) = ([m[0], m[1], m[2]], m[3]);
            let c = [m[4] - g[0] * p, m[5] - g[1] * p, m[6] - g[2] * p];
            let e = edge.smooth;
            let (rr, rg, rb) = (m[7] - g[0] * g[0] + e, m[8] - g[0] * g[1], m[9] - g[0] * g[2]);
            let (gg, gb, bb) = (m[10] - g[1] * g[1] + e, m[11] - g[1] * g[2], m[12] - g[2] * g[2] + e);
            let i0 = [gg * bb - gb * gb, gb * rb - rg * bb, rg * gb - gg * rb];
            let (i1, i2) =
                ([i0[1], rr * bb - rb * rb, rb * rg - rr * gb], [i0[2], rb * rg - rr * gb, rr * gg - rg * rg]);
            let all = rr * i0[0] + rg * i0[1] + rb * i0[2];
            let dot = |a: [f32; 3]| (a[0] * c[0] + a[1] * c[1] + a[2] * c[2]) / all;
            // (Colours that hardly vary: rounding can leave nothing to divide by.)
            let a = if all > e * e * e * 0.5 { [dot(i0), dot(i1), dot(i2)] } else { [0.0; 3] };
            (0..3).for_each(|k| fit[k][i] = a[k]);
            // How much of the outline the colours explain here.
            let varies = m[13] - p * p;
            let told = (a[0] * c[0] + a[1] * c[1] + a[2] * c[2]) / varies.max(1e-4);
            fit[4][i] = told.clamp(0.0, 1.0) * varies.max(1e-4);
            means[0][i] = varies.max(1e-4);
            fit[3][i] = p - a[0] * g[0] - a[1] * g[1] - a[2] * g[2];
        }
        fit.iter_mut().for_each(|m| mean(m, sw, sh, r));
        // (Windows that have none of the outline in them do not count.)
        mean(&mut means[0], sw, sh, r);
        fit[4].iter_mut().zip(&means[0]).for_each(|(t, v)| *t /= v);

        // Back at the picture's size, where the band is.
        let weight: Vec<f32> = near.iter().map(|n| f32::from(*n)).collect();
        let place = |i: usize, n: usize| {
            let x = ((i as f32 + 0.5) / by as f32 - 0.5).clamp(0.0, (n - 1) as f32);
            (x as usize, (x as usize + 1).min(n - 1), x - x.floor())
        };
        let columns: Vec<_> = (left..right).map(|x| place(x - left, sw)).collect();
        for y in top..bottom {
            let row = down[y];
            if !(near[row.a * CELLS + x0..=row.a * CELLS + x1].iter().any(|n| *n)
                || near[row.b * CELLS + x0..=row.b * CELLS + x1].iter().any(|n| *n))
            {
                continue;
            }
            let (a, b, t) = place(y - top, sh);
            let line: [Vec<f32>; 5] = std::array::from_fn(|k| {
                let (a, b) = (&fit[k][a * sw..(a + 1) * sw], &fit[k][b * sw..(b + 1) * sw]);
                a.iter().zip(b).map(|(a, b)| a + (b - a) * t).collect()
            });
            for (x, &(a, b, t)) in (left..right).zip(&columns) {
                let band = cell(&weight, &across[x], &row);
                if band <= 0.0 {
                    continue;
                }
                let v: [f32; 5] = std::array::from_fn(|k| line[k][a] + (line[k][b] - line[k][a]) * t);
                let q = &picture.rgb[(y * w + x) * 3..];
                let guided = (v[0] * f32::from(q[0]) + v[1] * f32::from(q[1]) + v[2] * f32::from(q[2])) / 255.0 + v[3];
                let trust = ((v[4] - edge.told.0) / (edge.told.1 - edge.told.0)).clamp(0.0, 1.0);
                let band = band * trust;
                let guided = ((guided - edge.firm) / (1.0 - 2.0 * edge.firm)).clamp(0.0, 1.0);
                let plain = f32::from(out[y * w + x]) / 255.0;
                out[y * w + x] = ((plain + (guided - plain) * band) * 255.0).round() as u8;
            }
        }
    }
    out
}

/// The share of a place that is inside, from its number.
fn share(v: f32) -> f32 {
    (0.5 + v * 0.75).clamp(0.0, 1.0)
}

/// Holes and specks of up to this many cells are none.
const SPECK: usize = 16;

/// The cells without what the net leaves in them where it is not sure: a chequered pattern of one cell and
/// the next, and holes and specks.
fn mended(cells: &[f32]) -> Vec<f32> {
    let far = |i: usize, d: isize| i.saturating_add_signed(d).min(CELLS - 1);
    let three = |v: &[f32], at: &dyn Fn(usize, usize, isize) -> usize| -> Vec<f32> {
        (0..CELLS * CELLS)
            .map(|i| {
                let (x, y) = (i % CELLS, i / CELLS);
                (v[at(x, y, -1)] + 2.0 * v[i] + v[at(x, y, 1)]) / 4.0
            })
            .collect()
    };
    let v: Vec<f32> = cells.iter().map(|c| c.clamp(-LIMIT, LIMIT)).collect();
    let v = three(&v, &|x, y, d| y * CELLS + far(x, d));
    let mut v = three(&v, &|x, y, d| far(y, d) * CELLS + x);
    let mut seen = vec![false; CELLS * CELLS];
    let (mut todo, mut part) = (Vec::new(), Vec::new());
    for i in 0..CELLS * CELLS {
        if std::mem::replace(&mut seen[i], true) {
            continue;
        }
        let inside = v[i] > 0.0;
        part.clear();
        todo.push(i);
        while let Some(i) = todo.pop() {
            part.push(i);
            let (x, y) = (i % CELLS, i / CELLS);
            for n in [y * CELLS + far(x, -1), y * CELLS + far(x, 1), far(y, -1) * CELLS + x, far(y, 1) * CELLS + x] {
                if (v[n] > 0.0) == inside && !std::mem::replace(&mut seen[n], true) {
                    todo.push(n);
                }
            }
        }
        if part.len() <= SPECK {
            part.iter().for_each(|i| v[*i] = if inside { -1.0 } else { 1.0 });
        }
    }
    v
}

/// Between which two cells a pixel is.
#[derive(Clone, Copy)]
struct Step {
    a: usize,
    b: usize,
    t: f32,
}

fn steps(size: usize) -> Vec<Step> {
    let step = |i: usize| {
        let x = ((i as f32 + 0.5) * CELLS as f32 / size as f32 - 0.5).clamp(0.0, (CELLS - 1) as f32);
        Step { a: x as usize, b: (x as usize + 1).min(CELLS - 1), t: x - x.floor() }
    };
    (0..size).map(step).collect()
}

/// The number at a pixel, straight between the middles of the cells.
fn cell(cells: &[f32], x: &Step, y: &Step) -> f32 {
    let line = |y: usize| cells[y * CELLS + x.a] * (1.0 - x.t) + cells[y * CELLS + x.b] * x.t;
    line(y.a) * (1.0 - y.t) + line(y.b) * y.t
}

/// Each number becomes the mean of those up to `r` from it.
fn mean(v: &mut [f32], w: usize, h: usize, r: usize) {
    let mut line = vec![0.0f32; w];
    for row in v.chunks_exact_mut(w) {
        line.copy_from_slice(row);
        let mut sum: f64 = line[..r.min(w)].iter().map(|v| f64::from(*v)).sum();
        for x in 0..w {
            if x + r < w {
                sum += f64::from(line[x + r]);
            }
            if x > r {
                sum -= f64::from(line[x - r - 1]);
            }
            row[x] = (sum / ((x + r).min(w - 1) - x.saturating_sub(r) + 1) as f64) as f32;
        }
    }
    let was = v.to_vec();
    let mut sum: Vec<f64> = vec![0.0; w];
    for y in 0..r.min(h) {
        sum.iter_mut().zip(&was[y * w..]).for_each(|(s, v)| *s += f64::from(*v));
    }
    for y in 0..h {
        if y + r < h {
            sum.iter_mut().zip(&was[(y + r) * w..]).for_each(|(s, v)| *s += f64::from(*v));
        }
        if y > r {
            sum.iter_mut().zip(&was[(y - r - 1) * w..]).for_each(|(s, v)| *s -= f64::from(*v));
        }
        let n = ((y + r).min(h - 1) - y.saturating_sub(r) + 1) as f64;
        v[y * w..(y + 1) * w].iter_mut().zip(&sum).for_each(|(o, s)| *o = (s / n) as f32);
    }
}
