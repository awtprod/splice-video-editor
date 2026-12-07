//! Camera motion from sparse features tracked over time, for stabilisation.
//!
//! - **Features**: corners (Shi–Tomasi: the smaller eigenvalue of the gradients' structure tensor
//!   over a 7 × 7 window), at most two in each cell of a grid over the picture, so a strongly
//!   textured object cannot outnumber the background; found again where tracks have died.
//! - **Tracking**: pyramidal Lucas–Kanade on 15 × 15 patches, each patch normalised to zero mean
//!   and unit spread (a change of light, a fade, a light from one side is not motion), checked
//!   forward and backward (a track that does not come back within half a pixel is dropped). The
//!   tracks are shared out over worker threads.
//! - **Motion**: between neighbouring frames, a rotation about the centre and a shift fitted by
//!   RANSAC (MSAC scores) to the tracks' moves, refined on its inliers. Not moving is always a
//!   candidate and the default: a motion is taken only when it explains the moves far better than
//!   not moving does (against the spread of its inliers' errors) and its inliers cover the
//!   picture (three of four columns and three of four rows of it), so a person walking past a
//!   locked-off camera, or an object crossing a plain wall, is not the camera.
//! - **Against the first frame**: every track keeps where its point was in the first frame
//!   (where the camera's pose put it when the track was found), and the pose is fitted the same
//!   way to those, so the tripod pose does not drift with the steps.

/// A grey picture, 0..1.
pub(crate) struct Img {
    pub w: usize,
    pub h: usize,
    pub v: Vec<f32>,
}

/// One level of a picture's pyramid, with its gradients.
struct Level {
    w: usize,
    h: usize,
    v: Vec<f32>,
    gx: Vec<f32>,
    gy: Vec<f32>,
}

impl Level {
    fn new(w: usize, h: usize, v: Vec<f32>) -> Level {
        let mut gx = vec![0.0f32; w * h];
        let mut gy = vec![0.0f32; w * h];
        for y in 1..h.saturating_sub(1) {
            for x in 1..w.saturating_sub(1) {
                let i = y * w + x;
                gx[i] = 0.5 * (v[i + 1] - v[i - 1]);
                gy[i] = 0.5 * (v[i + w] - v[i - w]);
            }
        }
        Level { w, h, v, gx, gy }
    }

    /// Bilinear samples of the picture and its gradients at (x, y); `None` outside.
    fn sample(&self, x: f64, y: f64) -> Option<(f64, f64, f64)> {
        if !(x >= 1.0 && y >= 1.0 && x < (self.w - 2) as f64 && y < (self.h - 2) as f64) {
            return None;
        }
        let (x0, y0) = (x as usize, y as usize);
        let (fx, fy) = ((x - x0 as f64) as f32, (y - y0 as f64) as f32);
        let i = y0 * self.w + x0;
        let lerp = |g: &[f32]| {
            let top = g[i] * (1.0 - fx) + g[i + 1] * fx;
            let bottom = g[i + self.w] * (1.0 - fx) + g[i + self.w + 1] * fx;
            (top * (1.0 - fy) + bottom * fy) as f64
        };
        Some((lerp(&self.v), lerp(&self.gx), lerp(&self.gy)))
    }

    /// Half the size (2 × 2 means).
    fn half(&self) -> Level {
        let (w, h) = (self.w / 2, self.h / 2);
        let mut v = Vec::with_capacity(w * h);
        for y in 0..h {
            for x in 0..w {
                let i = 2 * y * self.w + 2 * x;
                v.push(0.25 * (self.v[i] + self.v[i + 1] + self.v[i + self.w] + self.v[i + self.w + 1]));
            }
        }
        Level::new(w, h, v)
    }
}

/// The picture lightly blurred (a 1-2-1 kernel twice each way, σ ≈ 1: 8-bit steps and grain
/// count less) and its pyramid, down to about 40 pixels on the shorter side, four levels at most.
fn pyramid(img: Img) -> Vec<Level> {
    let (w, h) = (img.w, img.h);
    let mut v = img.v;
    let mut tmp = vec![0.0f32; w * h];
    for _ in 0..2 {
        for y in 0..h {
            for x in 0..w {
                let (l, r) = (x.saturating_sub(1), (x + 1).min(w - 1));
                tmp[y * w + x] = 0.25 * v[y * w + l] + 0.5 * v[y * w + x] + 0.25 * v[y * w + r];
            }
        }
        for y in 0..h {
            let (u, d) = (y.saturating_sub(1), (y + 1).min(h - 1));
            for x in 0..w {
                v[y * w + x] = 0.25 * tmp[u * w + x] + 0.5 * tmp[y * w + x] + 0.25 * tmp[d * w + x];
            }
        }
    }
    let mut levels = vec![Level::new(w, h, v)];
    while levels.len() < 6 {
        let last = levels.last().expect("one");
        if last.w.min(last.h) < 40 {
            break;
        }
        let next = last.half();
        levels.push(next);
    }
    levels
}

/// The picture's noise: the spread of each pixel against its neighbours' mean in the flattest
/// tenth of 8 × 8 tiles (texture raises it elsewhere; in the flattest tiles what is left is
/// grain), scaled to the noise's own spread for grain that changes from pixel to pixel; 0..1.
fn noise(img: &Img) -> f64 {
    let (w, h) = (img.w, img.h);
    let mut tiles = Vec::new();
    for ty in (1..h.saturating_sub(9)).step_by(8) {
        for tx in (1..w.saturating_sub(9)).step_by(8) {
            let mut d: Vec<f64> = Vec::with_capacity(64);
            for y in ty..ty + 8 {
                for x in tx..tx + 8 {
                    let i = y * w + x;
                    let mean = 0.25 * (img.v[i - 1] + img.v[i + 1] + img.v[i - w] + img.v[i + w]);
                    d.push((img.v[i] - mean).abs() as f64);
                }
            }
            let (_, m, _) = d.select_nth_unstable_by(32, f64::total_cmp);
            tiles.push(*m);
        }
    }
    if tiles.is_empty() {
        return 0.0;
    }
    let tenth = tiles.len() / 10;
    // |x − mean of four| has a spread of σ·√1.25 for independent noise.
    1.4826 * *tiles.select_nth_unstable_by(tenth, f64::total_cmp).1 / 1.25f64.sqrt()
}

/// Half the patch side.
const HALF: i32 = 7;

/// Tracks the point `p` of `a` into `b`, starting from `start` (level-0 pixels): where it went,
/// or `None` when the patch leaves a picture, has no structure, or does not settle.
fn lk(a: &[Level], b: &[Level], p: (f64, f64), start: (f64, f64), finest: usize) -> Option<(f64, f64)> {
    lk_match(a, b, p, start, finest).map(|(q, _)| q)
}

/// [`lk`], and how well the patches match at the end (their normalised correlation, −1..1).
fn lk_match(a: &[Level], b: &[Level], p: (f64, f64), start: (f64, f64), finest: usize) -> Option<((f64, f64), f64)> {
    let top = a.len().min(b.len()) - 1;
    let mut d = (start.0 - p.0, start.1 - p.1);
    let n = ((2 * HALF + 1) * (2 * HALF + 1)) as usize;
    let mut tv = vec![0.0f64; n];
    let mut tg = vec![(0.0f64, 0.0f64); n];
    let mut iv = vec![0.0f64; n];
    let mut ncc = -1.0;
    let finest = finest.min(top);
    'levels: for level in (finest..=top).rev() {
        let k = (1u32 << level) as f64;
        let (la, lb) = (&a[level], &b[level]);
        let (px, py) = (p.0 / k, p.1 / k);
        let (mut dx, mut dy) = (d.0 / k, d.1 / k);
        // The template, normalised to zero mean and unit spread (a level where the patch does not
        // fit, near an edge, is skipped).
        let mut i = 0;
        for oy in -HALF..=HALF {
            for ox in -HALF..=HALF {
                let Some((v, gx, gy)) = la.sample(px + ox as f64, py + oy as f64) else {
                    if level > finest {
                        continue 'levels;
                    }
                    return None;
                };
                tv[i] = v;
                tg[i] = (gx, gy);
                i += 1;
            }
        }
        let mean = tv.iter().sum::<f64>() / n as f64;
        let spread = (tv.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / n as f64).sqrt();
        if spread < 1e-5 {
            return None;
        }
        let (mut hxx, mut hxy, mut hyy) = (0.0, 0.0, 0.0);
        for (v, g) in tv.iter_mut().zip(tg.iter_mut()) {
            *v = (*v - mean) / spread;
            *g = (g.0 / spread, g.1 / spread);
            hxx += g.0 * g.0;
            hxy += g.0 * g.1;
            hyy += g.1 * g.1;
        }
        let det = hxx * hyy - hxy * hxy;
        // λmin·λmax = det, λmin + λmax = trace: λmin/λmax ≥ r when det ≥ r/(1+r)²·trace².
        if det <= 0.02 / 1.0404 * (hxx + hyy).powi(2) || hxx + hyy <= 0.0 {
            if level > finest {
                continue 'levels;
            }
            return None;
        }
        for _ in 0..12 {
            let mut i = 0;
            for oy in -HALF..=HALF {
                for ox in -HALF..=HALF {
                    let Some((v, _, _)) = lb.sample(px + dx + ox as f64, py + dy + oy as f64) else {
                        if level > finest {
                            continue 'levels;
                        }
                        return None;
                    };
                    iv[i] = v;
                    i += 1;
                }
            }
            let m = iv.iter().sum::<f64>() / n as f64;
            let s = (iv.iter().map(|v| (v - m).powi(2)).sum::<f64>() / n as f64).sqrt();
            if s < 1e-5 {
                return None;
            }
            let (mut bx, mut by, mut corr) = (0.0, 0.0, 0.0);
            for ((v, t), g) in iv.iter().zip(&tv).zip(&tg) {
                let u = (v - m) / s;
                let e = u - t;
                bx += g.0 * e;
                by += g.1 * e;
                corr += u * t;
            }
            ncc = corr / n as f64;
            let (sx, sy) = ((hyy * bx - hxy * by) / det, (hxx * by - hxy * bx) / det);
            dx -= sx;
            dy -= sy;
            if sx.hypot(sy) < 0.01 {
                break;
            }
        }
        d = (dx * k, dy * k);
    }
    let q = (p.0 + d.0, p.1 + d.1);
    q.0.is_finite().then_some((q, ncc))
}

/// A tracked point: where it is now, and where it was in the first frame.
#[derive(Clone, Copy)]
struct Track {
    at: (f64, f64),
    first: (f64, f64),
    /// Frames in a row it has not followed the motion taken.
    off: u32,
}

/// A motion: rotation about the centre (radians) and the shift, `b = R(a − c) + c + t`.
pub(crate) type Motion = [f64; 3];

fn apply(m: &Motion, c: (f64, f64), p: (f64, f64)) -> (f64, f64) {
    let (s, co) = m[2].sin_cos();
    let (x, y) = (p.0 - c.0, p.1 - c.1);
    (co * x - s * y + c.0 + m[0], s * x + co * y + c.1 + m[1])
}

fn invert(m: &Motion, c: (f64, f64), q: (f64, f64)) -> (f64, f64) {
    let (s, co) = (-m[2]).sin_cos();
    let (x, y) = (q.0 - c.0 - m[0], q.1 - c.1 - m[1]);
    (co * x - s * y + c.0, s * x + co * y + c.1)
}

/// A robust fit ([`fit`]).
pub(crate) struct Fitted {
    pub motion: Motion,
    /// The motion is believed (it beat not moving clearly, its inliers cover the picture).
    pub moved: bool,
    /// Not moving is believed (enough points, across the picture, stayed where they were).
    pub still: bool,
    /// Which points follow the motion taken (or not moving).
    inliers: Vec<bool>,
}

/// Points that must agree for a motion (or for not moving) to be believed.
const MIN_INLIERS: usize = 10;
/// A motion must lower the points' summed (capped) squared error by this many times the spread
/// of its inliers' errors squared (noise alone: a few).
const CHI: f64 = 40.0;
/// The share of the picture's width and height a motion's inliers must span.
const SPREAD: f64 = 0.4;
/// The least share of a motion's inliers on each side of the picture's middle, both ways.
const SIDE_SHARE: f64 = 0.15;
/// Points outside a gathered motion's main group that must move with it ([`fit`]).
const MIN_ELSEWHERE: usize = 3;
/// The least normalised correlation of a tracked patch with where it went.
const MIN_MATCH: f64 = 0.75;

fn xorshift(s: &mut u64) -> u64 {
    *s ^= *s << 13;
    *s ^= *s >> 7;
    *s ^= *s << 17;
    *s
}

/// Fits the motion taking each `from` to its `to` (picture `w`×`h`, centre `c`), points within
/// `tol` pixels counting as following it.
fn fit(pairs: &[((f64, f64), (f64, f64))], w: f64, h: f64, tol: f64, seed: u64, extra: Option<Motion>) -> Fitted {
    let c = (w / 2.0, h / 2.0);
    let none = || Fitted { motion: [0.0; 3], moved: false, still: false, inliers: vec![false; pairs.len()] };
    if pairs.len() < MIN_INLIERS {
        return none();
    }
    let err = |m: &Motion, (a, b): &((f64, f64), (f64, f64))| {
        let q = apply(m, c, *a);
        (q.0 - b.0).hypot(q.1 - b.1)
    };
    let cost = |m: &Motion| pairs.iter().map(|p| err(m, p).min(tol).powi(2)).sum::<f64>();
    let zero = [0.0; 3];
    let mut best = (cost(&zero), zero);
    if let Some(m) = extra {
        let k = cost(&m);
        if k < best.0 {
            best = (k, m);
        }
    }
    let mut rng = seed | 1;
    let n = pairs.len();
    for i in 0..300 {
        let a = (xorshift(&mut rng) % n as u64) as usize;
        let m = if i % 3 == 0 {
            // A shift alone, from one point.
            let (p, q) = pairs[a];
            [q.0 - p.0, q.1 - p.1, 0.0]
        } else {
            let b = (xorshift(&mut rng) % n as u64) as usize;
            let ((p1, q1), (p2, q2)) = (pairs[a], pairs[b]);
            let (vp, vq) = ((p2.0 - p1.0, p2.1 - p1.1), (q2.0 - q1.0, q2.1 - q1.1));
            if vp.0.hypot(vp.1) < 0.1 * w.min(h) {
                continue;
            }
            let angle = vq.1.atan2(vq.0) - vp.1.atan2(vp.0);
            let angle = (angle + std::f64::consts::PI).rem_euclid(2.0 * std::f64::consts::PI) - std::f64::consts::PI;
            if angle.abs() > 0.2 {
                continue;
            }
            let r = apply(&[0.0, 0.0, angle], c, p1);
            [q1.0 - r.0, q1.1 - r.1, angle]
        };
        let k = cost(&m);
        if k < best.0 {
            best = (k, m);
        }
    }
    // Refined on its inliers (least squares: centroids, then the angle).
    let mut m = best.1;
    if m != zero {
        for _ in 0..3 {
            let used: Vec<&((f64, f64), (f64, f64))> = pairs.iter().filter(|p| err(&m, p) < tol).collect();
            if used.len() < 2 {
                break;
            }
            let k = used.len() as f64;
            let pa = used.iter().fold((0.0, 0.0), |s, (a, _)| (s.0 + a.0 / k, s.1 + a.1 / k));
            let pb = used.iter().fold((0.0, 0.0), |s, (_, b)| (s.0 + b.0 / k, s.1 + b.1 / k));
            let (mut dot, mut cross) = (0.0, 0.0);
            for (a, b) in &used {
                let (ax, ay, bx, by) = (a.0 - pa.0, a.1 - pa.1, b.0 - pb.0, b.1 - pb.1);
                dot += ax * bx + ay * by;
                cross += ax * by - ay * bx;
            }
            let angle = if used.len() >= 3 { cross.atan2(dot) } else { 0.0 };
            let r = apply(&[0.0, 0.0, angle], c, pa);
            m = [pb.0 - r.0, pb.1 - r.1, angle];
        }
    }
    let inliers_of = |m: &Motion| pairs.iter().map(|p| err(m, p) < tol).collect::<Vec<bool>>();
    let spread = |inl: &[bool]| {
        let pts: Vec<(f64, f64)> = pairs.iter().zip(inl).filter(|(_, i)| **i).map(|(p, _)| p.1).collect();
        pts.len() >= MIN_INLIERS && spread_over(&pts, w, h)
    };
    let (moved_inl, still_inl) = (inliers_of(&m), inliers_of(&zero));
    let still = spread(&still_inl);
    if m == zero {
        return Fitted { motion: zero, moved: false, still, inliers: still_inl };
    }
    let mut errs: Vec<f64> = pairs.iter().zip(&moved_inl).filter(|(_, i)| **i).map(|(p, _)| err(&m, p)).collect();
    let mid = errs.len() / 2;
    let sigma = if errs.is_empty() {
        tol
    } else {
        (1.4826 * *errs.select_nth_unstable_by(mid, f64::total_cmp).1).max(0.03)
    };
    let chi = (cost(&zero) - cost(&m)) / (sigma * sigma);
    if std::env::var_os("SPLICE_DIAG").is_some() {
        eprintln!(
            "FIT tol {tol} n {} m {:?} inl {} still_inl {} chi {:.0} sigma {:.3} spread {} still_spread {}",
            pairs.len(),
            m.map(|v| (v * 100.0).round() / 100.0),
            moved_inl.iter().filter(|&&x| x).count(),
            still_inl.iter().filter(|&&x| x).count(),
            chi,
            sigma,
            spread(&moved_inl),
            still
        );

    }
    // Or the motion's points gather in one part of the picture (the one strongly textured thing
    // in a dim room), and the points elsewhere move with it too, more of them than stay still:
    // the camera moved (an object moving past a still camera leaves the points elsewhere still,
    // or there are none).
    let elsewhere = || {
        let mut xs: Vec<f64> = pairs.iter().zip(&moved_inl).filter(|(_, i)| **i).map(|(p, _)| p.1.0).collect();
        let mut ys: Vec<f64> = pairs.iter().zip(&moved_inl).filter(|(_, i)| **i).map(|(p, _)| p.1.1).collect();
        if xs.len() < MIN_INLIERS {
            return false;
        }
        xs.sort_by(f64::total_cmp);
        ys.sort_by(f64::total_cmp);
        let q = |v: &[f64], f: f64| v[((v.len() - 1) as f64 * f).round() as usize];
        // The group's box (10th to 90th percentile) grown by a third of its size and a tenth of
        // the picture: points beyond it are elsewhere, not the group's own edges.
        let (bx0, bx1, by0, by1) = (q(&xs, 0.1), q(&xs, 0.9), q(&ys, 0.1), q(&ys, 0.9));
        let (gx, gy) = (0.3 * (bx1 - bx0) + 0.1 * w, 0.3 * (by1 - by0) + 0.1 * h);
        let (x0, x1, y0, y1) = (bx0 - gx, bx1 + gx, by0 - gy, by1 + gy);
        let (mut with, mut still_out) = (0, 0);
        for ((p, &mi), &si) in pairs.iter().zip(&moved_inl).zip(&still_inl) {
            let (x, y) = p.1;
            if x >= x0 && x <= x1 && y >= y0 && y <= y1 {
                continue;
            }
            with += usize::from(mi);
            still_out += usize::from(si && !mi);
        }
        with >= MIN_ELSEWHERE && with > 2 * still_out
    };
    if chi >= CHI && (spread(&moved_inl) || elsewhere()) {
        Fitted { motion: m, moved: true, still: false, inliers: moved_inl }
    } else {
        Fitted { motion: zero, moved: false, still, inliers: still_inl }
    }
}

/// Whether points spread over a `w`×`h` picture: from the 5th to the 95th percentile they span
/// [`SPREAD`] of its width and of its height (a person walking past, as tall as the picture,
/// spans a third of the width), with [`SIDE_SHARE`] of them on each side of the middle, both
/// ways (a few stray points do not stretch an object across the picture).
pub(crate) fn spread_over(pts: &[(f64, f64)], w: f64, h: f64) -> bool {
    if pts.len() < 3 {
        return false;
    }
    let (mut xs, mut ys): (Vec<f64>, Vec<f64>) = pts.iter().copied().unzip();
    let extent = |v: &mut Vec<f64>| {
        v.sort_by(f64::total_cmp);
        let n = v.len() - 1;
        v[(n as f64 * 0.95).round() as usize] - v[(n as f64 * 0.05).round() as usize]
    };
    let share = |v: &[f64], mid: f64| {
        let low = v.iter().filter(|&&x| x < mid).count() as f64 / v.len() as f64;
        low.min(1.0 - low) >= SIDE_SHARE
    };
    share(&xs, w / 2.0) && share(&ys, h / 2.0) && extent(&mut xs) >= SPREAD * w && extent(&mut ys) >= SPREAD * h
}

/// What a frame's measurement says ([`Tracker::measure`]).
pub(crate) struct Measured {
    /// The motion since the frame before, and whether it is believed (moved, or clearly still).
    pub step: Motion,
    pub step_sure: bool,
    /// The pose against the first frame, measured directly, and whether it is believed.
    pub pose: Motion,
    pub pose_sure: bool,
    /// Tracks followed into this frame (well matched, both ways).
    pub tracked: usize,
    /// The picture is grainy (features are found on a coarser level).
    pub grainy: bool,
}

/// The cells of the feature grid across the picture, and the features kept in each.
const GRID_X: usize = 16;
const PER_CELL: usize = 2;

/// Follows features over a clip, frame by frame ([`Tracker::measure`], then
/// [`Tracker::commit`]).
pub(crate) struct Tracker {
    w: usize,
    h: usize,
    previous: Option<Vec<Level>>,
    current: Option<Vec<Level>>,
    tracks: Vec<Track>,
    threads: usize,
    frame: u64,
    /// The pose committed for the frame before.
    pose: Motion,
    /// The finest pyramid level features are found and tracked on: 0, or coarser for a grainy
    /// picture (averaging takes the grain down), from the first frame's noise.
    finest: usize,
}

impl Tracker {
    pub fn new(w: usize, h: usize) -> Tracker {
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).clamp(1, 8);
        Tracker { w, h, previous: None, current: None, tracks: Vec::new(), threads, frame: 0, pose: [0.0; 3], finest: 0 }
    }

    /// Measures the next frame against the one before (starting the search at `guess`, a whole
    /// picture's shift when one is known) and against the first.
    pub fn measure(&mut self, img: Img, guess: (f64, f64)) -> Measured {
        if self.frame == 0 {
            let sigma = noise(&img);
            self.finest = if sigma < 1.5 / 255.0 {
                0
            } else if sigma < 4.0 / 255.0 {
                1
            } else {
                2
            };
        }
        let levels = pyramid(img);
        self.frame += 1;
        let Some(previous) = self.previous.take() else {
            self.current = Some(levels);
            return Measured { step: [0.0; 3], step_sure: true, pose: [0.0; 3], pose_sure: true, tracked: 0, grainy: self.finest > 0 };
        };
        // Track every point forward, then back.
        let chunk = self.tracks.len().div_ceil(self.threads).max(16);
        let finest = self.finest;
        let moved: Vec<Option<(f64, f64)>> = std::thread::scope(|scope| {
            let handles: Vec<_> = self
                .tracks
                .chunks(chunk)
                .map(|tracks| {
                    let (a, b) = (&previous, &levels);
                    scope.spawn(move || {
                        tracks
                            .iter()
                            .map(|t| {
                                let p = t.at;
                                let (q, ncc) = lk_match(a, b, p, (p.0 + guess.0, p.1 + guess.1), finest)?;
                                // A patch that does not look like itself (grain over a plain
                                // wall, a point an object covered) is no track.
                                if ncc < MIN_MATCH {
                                    return None;
                                }
                                let back = lk(b, a, q, p, finest)?;
                                ((back.0 - p.0).hypot(back.1 - p.1) < 0.5 * (1 << finest) as f64).then_some(q)
                            })
                            .collect::<Vec<_>>()
                    })
                })
                .collect();
            handles.into_iter().flat_map(|h| h.join().expect("tracking thread")).collect()
        });
        let mut kept = Vec::with_capacity(self.tracks.len());
        let (mut steps, mut poses) = (Vec::new(), Vec::new());
        for (t, q) in self.tracks.iter().zip(moved) {
            if let Some(q) = q {
                steps.push((t.at, q));
                poses.push((t.first, q));
                kept.push(Track { at: q, ..*t });
            }
        }
        let (w, h) = (self.w as f64, self.h as f64);
        let step = fit(&steps, w, h, 1.0, self.frame, None);
        // The pose where the steps put the frame is a candidate too.
        let predicted = step.moved.then(|| {
            let c = (w / 2.0, h / 2.0);
            let (s, p) = (step.motion, self.pose);
            let t = apply(&[0.0, 0.0, s[2]], (0.0, 0.0), (p[0], p[1]));
            let _ = c;
            [t.0 + s[0], t.1 + s[1], p[2] + s[2]]
        });
        // Against the first frame, from the points that followed this frame's step (moving with
        // the camera, or still with it): an object moving on its own does not set the pose.
        let decided = step.moved || step.still;
        let followed: Vec<((f64, f64), (f64, f64))> =
            poses.iter().zip(&step.inliers).filter(|(_, i)| !decided || **i).map(|(p, _)| *p).collect();
        let pose = fit(&followed, w, h, 2.0, self.frame ^ 0x9e37_79b9, predicted.or(Some(self.pose)));
        // Points that keep not following the motion taken (an object moving on its own) are let
        // go after a few frames, so their cells can find others.
        for (t, &i) in kept.iter_mut().zip(&step.inliers) {
            t.off = if i { 0 } else { t.off + 1 };
        }
        kept.retain(|t| t.off < 5);
        self.tracks = kept;
        self.previous = Some(previous);
        self.current = Some(levels);
        let tracked = self.tracks.len();
        Measured {
            step: step.motion,
            step_sure: step.moved || step.still,
            pose: pose.motion,
            pose_sure: pose.moved || pose.still,
            tracked,
            grainy: self.finest > 0,
        }
    }

    /// Takes the frame measured last as the one to measure the next against, its pose against
    /// the first frame being `pose`, and finds new features where tracks are missing.
    pub fn commit(&mut self, pose: &Motion) {
        self.pose = *pose;
        let Some(levels) = self.current.take() else { return };
        let (w, h) = (self.w, self.h);
        let grid_y = ((GRID_X * h) as f64 / w as f64).round().clamp(4.0, 16.0) as usize;
        let (cw, ch) = (w as f64 / GRID_X as f64, h as f64 / grid_y as f64);
        let cell = |p: (f64, f64)| ((p.0 / cw) as usize).min(GRID_X - 1) + ((p.1 / ch) as usize).min(grid_y - 1) * GRID_X;
        let mut count = vec![0usize; GRID_X * grid_y];
        for t in &self.tracks {
            count[cell(t.at)] += 1;
        }
        if count.iter().any(|&n| n < PER_CELL) {
            let c = (w as f64 / 2.0, h as f64 / 2.0);
            let finest = self.finest.min(levels.len() - 1);
            let k = (1 << finest) as f64;
            for p in corners(&levels[finest], grid_y).into_iter().map(|(x, y)| (x * k, y * k)) {
                let i = cell(p);
                if count[i] >= PER_CELL || self.tracks.iter().any(|t| (t.at.0 - p.0).hypot(t.at.1 - p.1) < 6.0) {
                    continue;
                }
                count[i] += 1;
                self.tracks.push(Track { at: p, first: invert(pose, c, p), off: 0 });
            }
        }
        self.previous = Some(levels);
    }
}

/// Corners of the picture, strongest first within each cell of the grid (`GRID_X` × `grid_y`),
/// at most `PER_CELL` a cell, eight pixels apart: the smaller eigenvalue of the structure tensor
/// over 7 × 7, a local maximum, at least [`MIN_CORNER`] of the picture's strongest; `(x, y)` in
/// level-0 pixels.
fn corners(l: &Level, grid_y: usize) -> Vec<(f64, f64)> {
    let (w, h) = (l.w, l.h);
    let margin = (HALF as usize + 4).min(w / 4).min(h / 4);
    // Integral images of gx², gx·gy, gy².
    let mut sums = [vec![0.0f64; (w + 1) * (h + 1)], vec![0.0f64; (w + 1) * (h + 1)], vec![0.0f64; (w + 1) * (h + 1)]];
    for y in 0..h {
        let mut row = [0.0f64; 3];
        for x in 0..w {
            let i = y * w + x;
            let (gx, gy) = (l.gx[i] as f64, l.gy[i] as f64);
            row[0] += gx * gx;
            row[1] += gx * gy;
            row[2] += gy * gy;
            for k in 0..3 {
                sums[k][(y + 1) * (w + 1) + x + 1] = sums[k][y * (w + 1) + x + 1] + row[k];
            }
        }
    }
    let r = 3usize;
    let box_sum = |k: usize, x: usize, y: usize| {
        let (x0, y0, x1, y1) = (x - r, y - r, x + r + 1, y + r + 1);
        sums[k][y1 * (w + 1) + x1] - sums[k][y0 * (w + 1) + x1] - sums[k][y1 * (w + 1) + x0] + sums[k][y0 * (w + 1) + x0]
    };
    let mut score = vec![0.0f64; w * h];
    let mut strongest = 0.0f64;
    for y in margin..h - margin {
        for x in margin..w - margin {
            let (a, b, c) = (box_sum(0, x, y), box_sum(1, x, y), box_sum(2, x, y));
            let root = (0.25 * (a - c).powi(2) + b * b).sqrt();
            let (least, most) = (0.5 * (a + c) - root, 0.5 * (a + c) + root);
            // Structure both ways: an edge, a ramp or 8-bit steps on shading slide along
            // themselves.
            let least = if least >= CORNERNESS * most { least } else { 0.0 };
            score[y * w + x] = least;
            strongest = strongest.max(least);
        }
    }
    let floor = (MIN_CORNER * strongest).max(1e-12);
    let (cw, ch) = (w as f64 / GRID_X as f64, h as f64 / grid_y as f64);
    let mut cells: Vec<Vec<(f64, usize, usize)>> = vec![Vec::new(); GRID_X * grid_y];
    for y in margin + 1..h - margin - 1 {
        for x in margin + 1..w - margin - 1 {
            let s = score[y * w + x];
            if s < floor {
                continue;
            }
            let neighbours = [y * w + x - 1, y * w + x + 1, (y - 1) * w + x, (y + 1) * w + x, (y - 1) * w + x - 1, (y + 1) * w + x + 1, (y - 1) * w + x + 1, (y + 1) * w + x - 1];
            if neighbours.iter().any(|&j| score[j] > s) {
                continue;
            }
            let i = ((x as f64 / cw) as usize).min(GRID_X - 1) + ((y as f64 / ch) as usize).min(grid_y - 1) * GRID_X;
            cells[i].push((s, x, y));
        }
    }
    let mut out = Vec::new();
    for c in &mut cells {
        c.sort_by(|a, b| b.0.total_cmp(&a.0));
        let mut taken: Vec<(usize, usize)> = Vec::new();
        for &(_, x, y) in c.iter() {
            if taken.len() >= PER_CELL {
                break;
            }
            if taken.iter().all(|&(tx, ty)| (tx as f64 - x as f64).hypot(ty as f64 - y as f64) >= 8.0) {
                taken.push((x, y));
            }
        }
        out.extend(taken.into_iter().map(|(x, y)| (x as f64, y as f64)));
    }
    out
}

/// A corner must be at least this share of the picture's strongest.
const MIN_CORNER: f64 = 0.0005;
/// A corner's smaller eigenvalue must be at least this share of its larger.
const CORNERNESS: f64 = 0.03;
