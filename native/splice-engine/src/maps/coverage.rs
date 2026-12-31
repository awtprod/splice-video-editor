//! From a map of a frame to how much of each place a mask takes: the depth's near and far end, and
//! for both kinds expansion and feather, in the masks' units (fractions of the picture's height).
//! Done once for a frame and its numbers, on the processor; the renderer only samples it.

use splice_render::maps::{Coverage, Taken};

use super::{Data, Map, depth_of};

/// What a mask takes of a map, at one frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Take {
    /// Of a depth: near and far (0..1; 0 and 1 are open ends: whatever is nearer or farther still
    /// belongs to them), and how far beyond either it fades out.
    pub depth: Option<[f32; 3]>,
    /// How wide the edge fades, half of it inside, and how far the shape is widened (under 0:
    /// narrowed), of the picture's height.
    pub feather: f32,
    pub expansion: f32,
}

impl Take {
    /// It in the renderer's terms.
    pub(crate) fn taken(&self) -> Taken {
        match self.depth {
            Some([near, far, _]) => Taken::Depth { near_open: near <= 0.0, far_open: far >= 1.0 },
            None => Taken::Subject,
        }
    }

    /// It as something to look up by.
    pub(crate) fn key(&self) -> [u32; 5] {
        let [a, b, c] = self.depth.unwrap_or([-1.0; 3]);
        [a, b, c, self.feather, self.expansion].map(f32::to_bits)
    }
}

/// How much of each place of `map` is taken (`aspect`: the picture's display width / height).
pub fn coverage(map: &Map, take: &Take, aspect: f64) -> Coverage {
    let (w, h) = (map.width as usize, map.height as usize);
    let mut v = match (&map.data, take.depth) {
        (Data::Subject(d), _) => d.iter().map(|v| f32::from(*v) / 255.0).collect(),
        (Data::Depth(d), Some(range)) => between(d, w, range),
        (Data::Depth(_), None) => vec![0.0; w * h],
    };
    // (Samples to a height, across and down.)
    let (across, down) = ((w as f64 / aspect) as f32, h as f32);
    if take.expansion != 0.0 {
        let narrow = take.expansion < 0.0;
        if narrow {
            v.iter_mut().for_each(|v| *v = 1.0 - *v);
        }
        widen(&mut v, w, h, take.expansion.abs() * across, take.expansion.abs() * down);
        if narrow {
            v.iter_mut().for_each(|v| *v = 1.0 - *v);
        }
    }
    if take.feather > 0.0 {
        // Twice, and as wide together as the masks' straight ramp: round where a corner is.
        let part = take.feather * std::f32::consts::FRAC_1_SQRT_2;
        for _ in 0..2 {
            lines(&mut v, Lines::rows(w, h), |l, out| mean(l, part * across, out));
            lines(&mut v, Lines::columns(w, h), |l, out| mean(l, part * down, out));
        }
    }
    Coverage::new(map.width, map.height, &v).expect("a map has a fair size").taking(take.taken())
}

/// The part of a depth from `near` to `far`.
fn between(d: &[u16], w: usize, [near, far, soft]: [f32; 3]) -> Vec<f32> {
    let h = d.len() / w;
    let at = |i: usize| depth_of(d[i]) / 100.0;
    // How far beyond either end; under 0: between them.
    let beyond = |v: f32| {
        let below = if near <= 0.0 { -1.0 } else { near - v };
        let over = if far >= 1.0 { -1.0 } else { v - far };
        below.max(over)
    };
    let mut out = Vec::with_capacity(d.len());
    for i in 0..d.len() {
        let v = at(i);
        let by = beyond(v);
        if by <= 0.0 {
            out.push(1.0);
            continue;
        }
        // Beside a sample that is taken, an end is as soft as the depth changes to that one: no
        // steps on a floor that goes away, and no line round a thing that is wholly beyond it.
        let (x, y) = (i % w, i / w);
        let beside = [(x > 0).then(|| i - 1), (x + 1 < w).then(|| i + 1), (y > 0).then(|| i - w)];
        let beside = beside.into_iter().chain([(y + 1 < h).then(|| i + w)]).flatten();
        let taken = beside.map(at).filter(|n| beyond(*n) <= 0.0);
        let edge = taken.map(|n| 1.0 - by / (v - n).abs().max(by)).fold(0.0, f32::max);
        let t = if soft > 0.0 { (by / soft).min(1.0) } else { 1.0 };
        out.push(edge.max(1.0 - t * t * (3.0 - 2.0 * t)));
    }
    out
}

/// A picture's lines in one direction: where each begins, how far apart its samples are, and how
/// many it has.
struct Lines {
    of: Vec<(usize, usize)>,
    step: usize,
}

impl Lines {
    fn rows(w: usize, h: usize) -> Lines {
        Lines { of: (0..h).map(|y| (y * w, w)).collect(), step: 1 }
    }

    fn columns(w: usize, h: usize) -> Lines {
        Lines { of: (0..w).map(|x| (x, h)).collect(), step: w }
    }

    /// Down to the right, or (`left`) to the left.
    fn slanted(w: usize, h: usize, left: bool) -> Lines {
        let side = |x: usize| if left { w - 1 - x } else { x };
        let top = (0..w).map(|x| (side(x), (w - x).min(h)));
        let edge = (1..h).map(|y| (y * w + side(0), w.min(h - y)));
        Lines { of: top.chain(edge).collect(), step: if left { w - 1 } else { w + 1 } }
    }
}

/// Does `work` (a line in, the same line out) on every line.
fn lines(v: &mut [f32], lines: Lines, mut work: impl FnMut(&[f32], &mut Vec<f32>)) {
    let (mut line, mut out) = (Vec::new(), Vec::new());
    for (first, n) in lines.of {
        line.clear();
        line.extend((0..n).map(|k| v[first + k * lines.step]));
        out.clear();
        work(&line, &mut out);
        for (k, o) in out.iter().enumerate() {
            v[first + k * lines.step] = *o;
        }
    }
}

/// Each place gets the most that is within a radius of it (an octagon: a line in each of four
/// directions, one after the other).
fn widen(v: &mut [f32], w: usize, h: usize, across: f32, down: f32) {
    const STRAIGHT: f32 = std::f32::consts::SQRT_2 - 1.0;
    const SLANTED: f32 = 1.0 - std::f32::consts::FRAC_1_SQRT_2;
    let slanted = SLANTED * across.min(down);
    lines(v, Lines::rows(w, h), |l, out| most(l, STRAIGHT * across + 2.0 * (SLANTED * across - slanted), out));
    lines(v, Lines::columns(w, h), |l, out| most(l, STRAIGHT * down + 2.0 * (SLANTED * down - slanted), out));
    if w > 1 && h > 1 {
        lines(v, Lines::slanted(w, h, false), |l, out| most(l, slanted, out));
        lines(v, Lines::slanted(w, h, true), |l, out| most(l, slanted, out));
    }
}

/// The largest value within `reach` samples either way (of a part of a sample, that part of it).
fn most(l: &[f32], reach: f32, out: &mut Vec<f32>) {
    let whole = reach as usize;
    let part = reach - whole as f32;
    // The places that may still be the largest, the largest first.
    let mut queue: std::collections::VecDeque<usize> = std::collections::VecDeque::new();
    let mut next = 0;
    for i in 0..l.len() {
        while next < l.len() && next <= i + whole {
            while queue.back().is_some_and(|b| l[*b] <= l[next]) {
                queue.pop_back();
            }
            queue.push_back(next);
            next += 1;
        }
        while queue.front().is_some_and(|f| f + whole < i) {
            queue.pop_front();
        }
        let m = queue.front().map_or(l[i], |f| l[*f]);
        let beyond = [i.checked_sub(whole + 1), Some(i + whole + 1)];
        let far = beyond.into_iter().flatten().filter_map(|k| l.get(k)).fold(m, |a, b| a.max(*b));
        out.push(m + (far - m) * part);
    }
}

/// The mean over `wide` samples, the first and the last going on past the ends.
fn mean(l: &[f32], wide: f32, out: &mut Vec<f32>) {
    if wide <= 0.0 {
        out.extend_from_slice(l);
        return;
    }
    let mut sums = Vec::with_capacity(l.len() + 1);
    let mut sum = 0f64;
    sums.push(0.0);
    for v in l {
        sum += f64::from(*v);
        sums.push(sum);
    }
    let n = l.len();
    let (first, last) = (f64::from(l[0]), f64::from(l[n - 1]));
    let up_to = |t: f64| {
        if t <= 0.0 {
            t * first
        } else if t >= n as f64 {
            sum + (t - n as f64) * last
        } else {
            let k = t as usize;
            sums[k] + (t - k as f64) * f64::from(l[k])
        }
    };
    let half = f64::from(wide) / 2.0;
    out.extend((0..n).map(|i| {
        let middle = i as f64 + 0.5;
        ((up_to(middle + half) - up_to(middle - half)) / (2.0 * half)) as f32
    }));
}

#[cfg(test)]
mod tests {
    use super::super::depth_value;
    use super::*;
    use splice_render::{Mask, MaskShape};

    const W: usize = 192;
    const H: usize = 108;
    const ASPECT: f64 = 16.0 / 9.0;

    fn take(depth: Option<[f32; 3]>, feather: f32, expansion: f32) -> Take {
        Take { depth, feather, expansion }
    }

    fn subject(of: impl Fn(f64, f64) -> f64) -> Map {
        let at = |i: usize| of((i % W) as f64 / W as f64 + 0.5 / W as f64, (i / W) as f64 / H as f64 + 0.5 / H as f64);
        let data = Data::Subject((0..W * H).map(|i| (at(i) * 255.0).round() as u8).collect());
        Map { width: W as u32, height: H as u32, data }
    }

    fn worst(got: &Coverage, want: impl Fn(f64, f64) -> f64) -> (f64, f64, f64) {
        let mut worst = (0.0, 0.0, 0.0);
        for y in 0..H {
            for x in 0..W {
                let (u, v) = ((x as f64 + 0.5) / W as f64, (y as f64 + 0.5) / H as f64);
                let d = (got.at(u, v) - want(u, v)).abs();
                if d > worst.0 {
                    worst = (d, u, v);
                }
            }
        }
        worst
    }

    /// Feather and expansion do to a subject what they do to an ellipse of the same shape.
    #[test]
    fn feather_and_expansion_are_the_masks() {
        let ellipse = |feather, expansion| Mask {
            shape: MaskShape::Ellipse,
            x: 0.5,
            y: 0.5,
            w: 0.5 / ASPECT,
            h: 0.5,
            angle: 0.0,
            feather,
            expansion,
            opacity: 1.0,
            invert: false,
        };
        let sample = 1.0 / H as f64;
        let round = subject(|u, v| ellipse(1.5 * sample, 0.0).coverage(u, v, ASPECT));
        for (feather, expansion) in [(0.2, 0.0), (0.05, 0.0), (0.0, 0.1), (0.0, -0.1), (0.1, 0.06), (0.1, -0.0333)] {
            let got = coverage(&round, &take(None, feather as f32, expansion as f32), ASPECT);
            // (A hard edge may lie a sample beside the circle's, and an octagon's corners are 8 % out;
            // a soft one is rounder at its ends.)
            let off = worst(&got, |u, v| {
                let at = |e: f64| ellipse(f64::max(feather, 1.5 * sample), expansion + e).coverage(u, v, ASPECT);
                let by = 0.9 * sample + 0.04 * f64::abs(expansion);
                let (low, high) = (at(-by), at(by));
                got.at(u, v).clamp(low.min(high), low.max(high))
            });
            assert!(off.0 < 0.09, "feather {feather}, expansion {expansion}: {off:?}");
        }
    }

    #[test]
    fn nothing_jumps_when_the_expansion_starts() {
        let hair = subject(|u, v| if (0.3..0.6).contains(&u) { 0.3 + 0.7 * v } else { 0.0 });
        let own = coverage(&hair, &take(None, 0.0, 0.0), ASPECT);
        let little = coverage(&hair, &take(None, 0.0, 1e-4), ASPECT);
        assert!(worst(&little, |u, v| own.at(u, v)).0 < 0.02);
        let soft = coverage(&hair, &take(None, 1e-3, 0.0), ASPECT);
        assert!(worst(&soft, |u, v| own.at(u, v)).0 < 0.06);
    }

    /// A depth that goes from 0 on the left to 100 on the right.
    fn ramp() -> Map {
        let of = |i: usize| depth_value((i % W) as f32 / (W - 1) as f32 * 100.0);
        Map { width: W as u32, height: H as u32, data: Data::Depth((0..W * H).map(of).collect()) }
    }

    #[test]
    fn a_depth_is_taken_from_near_to_far_and_fades_beyond() {
        let got = coverage(&ramp(), &take(Some([0.25, 0.5, 0.1]), 0.0, 0.0), ASPECT);
        let at = |d: f64| got.at(d * (W - 1) as f64 / W as f64 + 0.5 / W as f64, 0.5);
        for (d, want) in [(0.1, 0.0), (0.2, 0.5), (0.26, 1.0), (0.49, 1.0), (0.55, 0.5), (0.61, 0.0)] {
            assert!((at(d) - want).abs() < 0.03, "{d}: {}", at(d));
        }
        // Without softness the end is as wide as a sample, not a step.
        let hard = coverage(&ramp(), &take(Some([0.0, 0.5013, 0.0]), 0.0, 0.0), ASPECT);
        let row: Vec<f64> = (0..W).map(|x| hard.at((x as f64 + 0.5) / W as f64, 0.5)).collect();
        assert_eq!(row.iter().filter(|v| **v > 0.01 && **v < 0.99).count(), 1, "{:?}", &row[90..100]);
        assert!((row.iter().sum::<f64>() - (0.5013 * (W - 1) as f64 + 1.0)).abs() < 0.02, "and lies where it is");
        // A thing before a far wall has no outline when it is itself beyond the end.
        let of = |i: usize| depth_value(if (50..90).contains(&(i % W)) { 20.0 } else { 80.0 });
        let thing = Map { width: W as u32, height: H as u32, data: Data::Depth((0..W * H).map(of).collect()) };
        let none = coverage(&thing, &take(Some([0.0, 0.1, 0.0]), 0.0, 0.0), ASPECT);
        assert_eq!(worst(&none, |_, _| 0.0).0, 0.0);
    }

    /// The renderer is told what it is: by that it blurs a background for its look and hides the rest.
    #[test]
    fn a_coverage_says_what_it_takes() {
        let depth = |near_open, far_open| Taken::Depth { near_open, far_open };
        for (range, taken) in [
            (Some([0.4, 1.0, 0.1]), depth(false, true)),
            (Some([0.0, 0.4, 0.1]), depth(true, false)),
            (Some([0.4, 0.7, 0.1]), depth(false, false)),
            (Some([0.0, 1.0, 0.1]), depth(true, true)),
            (None, Taken::Subject),
        ] {
            let map = if range.is_some() { ramp() } else { subject(|u, _| u) };
            let of = || coverage(&map, &take(range, 0.0, 0.0), ASPECT);
            let other = if taken == Taken::Subject { depth(true, true) } else { Taken::Subject };
            assert!(of() == of().taking(taken) && of() != of().taking(other), "{range:?}");
        }
    }

    #[test]
    fn the_ends_of_the_depth_are_open() {
        // (Something nearer than anything was, and farther.)
        let d = [-40.0, 0.0, 50.0, 100.0, 140.0].map(depth_value).to_vec();
        let map = Map { width: 5, height: 1, data: Data::Depth(d) };
        let of = |near, far| {
            let c = coverage(&map, &take(Some([near, far, 0.0]), 0.0, 0.0), ASPECT);
            [0, 1, 2, 3, 4].map(|x| c.at((f64::from(x) + 0.5) / 5.0, 0.5) > 0.9)
        };
        assert_eq!(of(0.0, 0.4), [true, true, false, false, false]);
        assert_eq!(of(0.6, 1.0), [false, false, false, true, true]);
        assert_eq!(of(0.0, 1.0), [true; 5]);
    }
}
