//! How strong a clip's noise is, from the clip itself.
//!
//! A few hundred small windows of a few frames are looked at. In most pictures some of them show
//! nothing but noise: the quietest tenth says how strong it is (and in the next octave, how
//! coarse). Where even the quietest windows differ much from one another, everything is textured;
//! then what changes from a frame to the next one says it, in the windows that change least.

use splice_media::{Family, Matrix, VideoFrame};

use super::{Denoise, LEVELS, Noise, codes};

/// Windows looked at in a frame, at most.
const WINDOWS: u32 = 400;
/// What a window's sides are, and the pixels round it the two octaves need.
const LUMA_SIDE: usize = 24;
const CHROMA_SIDE: usize = 16;
const ROUND: usize = 6;
/// The part of the windows that counts as quiet.
const QUIET: f64 = 0.1;

/// How much stronger noise usually is at each of [`LEVELS`]: most in the dark (a camera's own curve
/// spreads it there).
pub fn usual_levels() -> [f64; 5] {
    LEVELS.map(|y| 0.78 + 0.6 * (-y / 0.3).exp())
}

/// What a frame's windows held.
#[derive(Clone, Copy, Debug)]
struct Window {
    /// Its mean brightness.
    y: f64,
    /// The energy of the finest two octaves, in the frame and in its difference from the next one.
    here: [f64; 2],
    next: Option<[f64; 2]>,
}

/// Frames of a clip, looked at one by one: a codec leaves some of them far quieter than others.
#[derive(Default)]
pub struct Measure {
    /// Each frame's windows, of brightness and of the colours.
    frames: Vec<[Vec<Window>; 2]>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Measured {
    pub noise: Denoise,
    /// `false`: nothing in the pictures was quiet enough to be sure.
    pub sure: bool,
}

/// Reads a frame's brightness and colours in system memory.
struct Reader<'a> {
    frame: &'a VideoFrame,
    order: [usize; 3],
    rgb: bool,
    gray: bool,
    sub: (u32, u32),
    /// Each component's offset and scale.
    codes: [(f32, f32); 3],
}

impl Reader<'_> {
    fn new(frame: &VideoFrame) -> Reader<'_> {
        let l = &frame.layout;
        let gbr = l.family == Family::Yuv && frame.color.matrix == Matrix::Rgb;
        let rgb = gbr || l.family == Family::Rgb;
        let gray = l.family == Family::Gray;
        let order = if gbr { [2, 0, 1] } else { [0, 1, 2] };
        let depth = |i: usize| l.components.get(i).map_or(8, |c| c.depth);
        Reader {
            frame,
            order,
            rgb,
            gray,
            sub: if rgb || gray { (0, 0) } else { (l.log2_chroma_w.into(), l.log2_chroma_h.into()) },
            codes: [0, 1, 2].map(|i| codes(frame.color.range, i > 0 && !rgb, depth(order[i]))),
        }
    }

    fn code(&self, i: usize, x: u32, y: u32) -> f32 {
        let (offset, scale) = self.codes[i];
        (self.frame.sample(self.order[i], x, y) as f32 - offset) * scale
    }

    fn luma(&self, x: u32, y: u32) -> f32 {
        if !self.rgb {
            return self.code(0, x, y);
        }
        let [r, g, b] = [0, 1, 2].map(|i| self.code(i, x, y));
        0.2126 * r + 0.7152 * g + 0.0722 * b
    }

    fn colour(&self, which: usize, x: u32, y: u32) -> f32 {
        // (`sample` asks for a place in the picture.)
        let (x, y) = (x << self.sub.0, y << self.sub.1);
        if !self.rgb {
            return self.code(1 + which, x, y);
        }
        let c = self.code(if which == 0 { 2 } else { 0 }, x, y);
        (c - self.luma(x, y)) / if which == 0 { 1.8556 } else { 1.5748 }
    }
}

/// A square of `side` + 2 [`ROUND`] samples: the energy of its finest two octaves, and its mean.
fn octaves(d: &[f32], side: usize) -> ([f64; 2], f64) {
    const K: [f32; 5] = [0.0625, 0.25, 0.375, 0.25, 0.0625];
    let n = side + 2 * ROUND;
    let blur = |d: &[f32], apart: usize, from: usize| {
        let mut across = vec![0f32; n * n];
        let mut both = vec![0f32; n * n];
        for y in from - 2 * apart..n - from + 2 * apart {
            for x in from..n - from {
                across[y * n + x] = (0..5).map(|k| K[k] * d[y * n + x + k * apart - 2 * apart]).sum();
            }
        }
        for y in from..n - from {
            for x in from..n - from {
                both[y * n + x] = (0..5).map(|k| K[k] * across[(y + k * apart - 2 * apart) * n + x]).sum();
            }
        }
        both
    };
    let one = blur(d, 1, 2);
    let two = blur(&one, 2, ROUND);
    let (mut e, mut mean) = ([0.0; 2], 0.0);
    for y in ROUND..n - ROUND {
        for x in ROUND..n - ROUND {
            let i = y * n + x;
            e[0] += f64::from(d[i] - one[i]).powi(2);
            e[1] += f64::from(one[i] - two[i]).powi(2);
            mean += f64::from(two[i]);
        }
    }
    let all = (side * side) as f64;
    (e.map(|e| e / all), mean / all)
}

/// The square's samples, `None` past the plane's edge.
fn square(at: (u32, u32), side: usize, size: (u32, u32), f: impl Fn(u32, u32) -> f32) -> Option<Vec<f32>> {
    let n = (side + 2 * ROUND) as u32;
    let fits = at.0 + n <= size.0 && at.1 + n <= size.1;
    fits.then(|| (0..n * n).map(|i| f(at.0 + i % n, at.1 + i / n)).collect())
}

/// Middles of windows, evenly over a `size` picture, `side` apart or more.
fn places(size: (u32, u32), side: u32) -> Vec<(u32, u32)> {
    let far = (((u64::from(size.0) * u64::from(size.1)) / u64::from(WINDOWS)) as f64).sqrt() as u32;
    let step = far.max(side);
    let along = |n: u32| (0..n / step).map(move |i| i * step);
    along(size.1).flat_map(|y| along(size.0).map(move |x| (x, y))).collect()
}

impl Measure {
    /// Looks at a frame, and at how the `next` one of the film differs from it.
    pub fn add(&mut self, frame: &VideoFrame, next: Option<&VideoFrame>) {
        let same = |n: &&VideoFrame| (n.width, n.height) == (frame.width, frame.height) && n.layout == frame.layout;
        let (a, b) = (Reader::new(frame), next.filter(same).map(Reader::new));
        let whole = (frame.width, frame.height);
        let (mut luma, mut colour) = (Vec::new(), Vec::new());
        let look =
            |list: &mut Vec<Window>, at, side, size, y: Option<f64>, f: &dyn Fn(&Reader<'_>, u32, u32) -> f32| {
                let Some(here) = square(at, side, size, |x, y| f(&a, x, y)) else { return };
                let next = b.as_ref().and_then(|b| square(at, side, size, |x, y| f(b, x, y)));
                let differs = next.map(|n| {
                    let d: Vec<f32> =
                        here.iter().zip(&n).map(|(a, b)| (a - b) * std::f32::consts::FRAC_1_SQRT_2).collect();
                    octaves(&d, side).0
                });
                let (e, mean) = octaves(&here, side);
                list.push(Window { y: y.unwrap_or(mean), here: e, next: differs });
            };
        for at in places(whole, LUMA_SIDE as u32) {
            look(&mut luma, at, LUMA_SIDE, whole, None, &|r, x, y| r.luma(x, y));
        }
        if a.gray {
            self.frames.push([luma, colour]);
            return;
        }
        let small = (frame.width.div_ceil(1 << a.sub.0), frame.height.div_ceil(1 << a.sub.1));
        for at in places(small, CHROMA_SIDE as u32) {
            // Its brightness, from a few of its pixels.
            let mut y = 0.0;
            for i in 0..16u32 {
                let (x, j) = (at.0 + 7 + i % 4 * 4, at.1 + 7 + i / 4 * 4);
                y += f64::from(a.luma((x << a.sub.0).min(whole.0 - 1), (j << a.sub.1).min(whole.1 - 1))) / 16.0;
            }
            for which in 0..2 {
                look(&mut colour, at, CHROMA_SIDE, small, Some(y), &|r, x, y| r.colour(which, x, y));
            }
        }
        self.frames.push([luma, colour]);
    }

    /// `None`: there was nothing to measure (black, white, or a drawing without noise).
    pub fn done(&self) -> Option<Measured> {
        let usual = usual_levels();
        // How it goes with the brightness: each level's own windows against all of a frame's.
        let nearest = |y: f64| (0..5).min_by(|a, b| (LEVELS[*a] - y).abs().total_cmp(&(LEVELS[*b] - y).abs()));
        let told: [Option<f64>; 5] = std::array::from_fn(|i| {
            let of_frame = |[luma, _]: &[Vec<Window>; 2]| {
                let of: Vec<Window> = luma.iter().filter(|w| nearest(w.y) == Some(i)).copied().collect();
                // Texture is in the frame alone, and a codec's repeats are in the difference alone: only
                // what both say is the noise.
                let ratio = |f: &dyn Fn(&Window) -> Option<f64>| {
                    let (part, all) = (energies(&of, &usual, f), energies(luma, &usual, f));
                    (part.len() >= 20).then(|| (at(&part, QUIET) / at(&all, QUIET).max(1e-9)).clamp(0.2, 5.0))
                };
                let (a, b) = (ratio(&|w| Some(w.here[0]))?, ratio(&|w| Some(w.next?[0]))?);
                Some(if a > 1.0 && b > 1.0 {
                    a.min(b)
                } else if a < 1.0 && b < 1.0 {
                    a.max(b)
                } else {
                    1.0
                })
            };
            middle(self.frames.iter().filter_map(of_frame).collect())
        });
        let known: Vec<(usize, f64)> = told.iter().enumerate().filter_map(|(i, t)| Some((i, (*t)?))).collect();
        let levels: [f64; 5] = std::array::from_fn(|i| {
            usual[i] * known.iter().min_by_key(|(k, _)| k.abs_diff(i)).map_or(1.0, |(_, v)| *v)
        });
        let of = |which: usize| {
            let look = |f: &[Vec<Window>; 2]| {
                let (noise, sure) = strength(&f[which], &levels)?;
                if which == 0 {
                    return Some((noise, sure));
                }
                // The colours' noise goes with the light of red and of blue, not only with the
                // brightness (a log curve lifts it far where one of them is dark), and the quietest
                // windows are where it is least. So all are asked that hold nothing else: as fine as
                // noise is, and as strong in the difference from the next frame.
                let fine = 1.6 * noise.grain * noise.grain;
                let alone = |w: &&Window| {
                    w.here[1] < fine * w.here[0] && w.next.is_some_and(|n| (0.6..1.6).contains(&(n[0] / w.here[0])))
                };
                let of: Vec<Window> = f[1].iter().filter(alone).copied().collect();
                let level = at(&energies(&of, &levels, &|w| Some(w.here[0])), 0.5);
                let level =
                    if 4 * of.len() > f[1].len() { level.clamp(noise.level, 2.5 * noise.level) } else { noise.level };
                Some((Noise { level, ..noise }, sure))
            };
            let each: Vec<_> = self.frames.iter().filter_map(look).collect();
            let level = middle(each.iter().map(|n| n.0.level).collect())?;
            let grain = middle(each.iter().map(|n| n.0.grain).collect())?;
            Some((Noise { level, grain }, 2 * each.iter().filter(|n| n.1).count() > each.len()))
        };
        let (luma, sure) = of(0)?;
        let (colour, colour_sure) = of(1).unwrap_or((Noise::default(), true));
        Some(Measured { noise: Denoise { luma, colour, levels, amounts: [1.0; 2] }, sure: sure && colour_sure })
    }
}

fn middle(mut v: Vec<f64>) -> Option<f64> {
    v.sort_by(f64::total_cmp);
    v.get(v.len() / 2).copied()
}

/// How strong noise is at a brightness.
pub(super) fn at_level(levels: &[f64; 5], y: f64) -> f64 {
    let i = LEVELS.partition_point(|l| *l < y).clamp(1, 4);
    let t = ((y - LEVELS[i - 1]) / (LEVELS[i] - LEVELS[i - 1])).clamp(0.0, 1.0);
    levels[i - 1] * (1.0 - t) + levels[i] * t
}

/// What `f` says of the windows, as at a brightness where noise is 1, the quietest first. (Where the
/// signal is cut off, so is its noise. A window without any was painted, not filmed.)
fn energies(windows: &[Window], levels: &[f64; 5], f: &dyn Fn(&Window) -> Option<f64>) -> Vec<f64> {
    let seen = windows.iter().filter(|w| w.y > 0.012 && w.y < 0.97 && w.here[0] > 1e-9);
    let mut e: Vec<f64> = seen.filter_map(|w| Some(f(w)? / at_level(levels, w.y).powi(2))).collect();
    e.sort_by(f64::total_cmp);
    e
}

/// The deviation below which that `part` of them is.
fn at(energies: &[f64], part: f64) -> f64 {
    let i = (energies.len().max(1) - 1) as f64 * part;
    energies.get(i as usize).copied().unwrap_or(0.0).sqrt()
}

/// The noise of the quietest windows, and whether they are all alike.
fn strength(windows: &[Window], levels: &[f64; 5]) -> Option<(Noise, bool)> {
    let here: [Vec<f64>; 2] = [0, 1].map(|j| energies(windows, levels, &|w| Some(w.here[j])));
    if here[0].len() < 8 {
        return None;
    }
    let next: [Vec<f64>; 2] = [0, 1].map(|j| energies(windows, levels, &|w| Some(w.next?[j])));
    let spread = |e: &[f64]| at(e, 0.25) / at(e, 0.05).max(1e-9);
    // 0: the frame says it; 1: the change to the next one does.
    let unlike = ((spread(&here[0]) - 1.25) / 0.35).clamp(0.0, 1.0);
    let (a, a1) = (at(&here[0], QUIET), at(&here[1], QUIET));
    if next[0].len() < 8 {
        let grain = (a1 / a.max(1e-9)).clamp(0.3, 1.0);
        return Some((Noise { level: a, grain }, unlike < 1.0));
    }
    let (b, b1) = (at(&next[0], QUIET), at(&next[1], QUIET));
    let level = a * (1.0 - unlike) + a.min(b) * unlike;
    let grain = (a1 / a.max(1e-9)).min(b1 / b.max(1e-9)).clamp(0.3, 1.0);
    let still = spread(&next[0]) < 1.6;
    Some((Noise { level, grain }, unlike < 1.0 || still))
}
