//! Perspective: a layer drawn flat, with all that is done to it, and then taken through a
//! homography (a thing that stands in a tracked scene, a corner pin).
//!
//! The flat picture is drawn as fine as it is seen where it is seen nearest, and only the part of it
//! that is in the picture. Each pixel of the result is then the mean of what it covers of it, so what
//! lies far away does not flicker and every edge is smooth. A plane that goes past the camera is cut
//! where it would be behind it.

use crate::composite::{Affine, Rect};

/// Where a flat layer goes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Through {
    /// The output's pixels, as the layer is drawn flat, to where they are seen: `(x, y, 1)` times
    /// these rows is `(X·w, Y·w, w)`, with `w` over 0 in front of the camera.
    pub rows: [[f64; 3]; 3],
    /// What there is of the flat layer (output pixels); beyond it nothing is drawn.
    pub part: Rect,
    /// The lens it is seen through: `rows` say where a straight one would show it.
    pub lens: Option<Bent>,
}

/// A lens that shows what lies `r` from its middle at `r · (1 + by · r²)`: outwards or inwards.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bent {
    /// The output's pixels to the lens' own measure, from its middle.
    pub to: Affine,
    pub by: f64,
}

/// (Beyond this squared distance it goes on evenly.)
const EDGE: f64 = 0.5;

impl Bent {
    /// Where the lens shows what a straight one shows at an output pixel.
    fn bends(&self, (x, y): (f64, f64)) -> Option<(f64, f64)> {
        let (a, b) = self.to.apply(x, y);
        let k = 1.0 + self.by * (a * a + b * b).min(EDGE);
        Some(self.to.inverse()?.apply(a * k, b * k))
    }

    /// The other way round.
    fn unbends(&self, (x, y): (f64, f64)) -> Option<(f64, f64)> {
        let (a, b) = self.to.apply(x, y);
        let (far, edge) = (a.hypot(b), 1.0 + self.by * EDGE);
        let mut r = far / edge.max(0.1);
        if r * r < EDGE {
            for _ in 0..8 {
                r -= (r * (1.0 + self.by * r * r) - far) / (1.0 + 3.0 * self.by * r * r).max(0.1);
            }
        }
        let k = if far > 1e-9 { r / far } else { 1.0 };
        Some(self.to.inverse()?.apply(a * k, b * k))
    }
}

/// How much of a flat picture is drawn, and how fine.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Sheet {
    /// Its top left corner (output pixels of the flat layer), and its pixels to one of those.
    pub from: [f64; 2],
    pub fine: f64,
    /// How many pixels one of the layer's becomes, where that is most.
    pub grows: f64,
    pub size: (u32, u32),
    /// Where it is seen, output pixels.
    pub seen: Rect,
    /// Output pixels, or the lens' measure if there is one, to its pixels (rows as in
    /// [`Through::rows`]).
    pub back: [[f64; 3]; 3],
    pub lens: Option<Bent>,
    /// What there is, in its pixels.
    pub part: Rect,
}

/// Nearer than this (of the farthest) a plane is taken to be behind the camera.
const NEAR: f64 = 1e-4;

impl Through {
    /// Nothing moved: the whole of an output of this size.
    pub fn none(w: u32, h: u32) -> Through {
        let part = Rect { x0: 0.0, y0: 0.0, x1: f64::from(w), y1: f64::from(h) };
        Through { rows: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]], part, lens: None }
    }

    /// Where a place of the flat layer is seen (`None`: behind the camera).
    pub fn apply(&self, x: f64, y: f64) -> Option<(f64, f64)> {
        let [a, b, w] = self.rows.map(|r| r[0] * x + r[1] * y + r[2]);
        if w <= 1e-9 {
            return None;
        }
        self.lens.map_or(Some((a / w, b / w)), |l| l.bends((a / w, b / w)))
    }

    /// The place of the flat layer that is seen at an output pixel (`None`: its plane is not there).
    pub fn undone(&self, x: f64, y: f64) -> Option<(f64, f64)> {
        let (x, y) = self.lens.map_or(Some((x, y)), |l| l.unbends((x, y)))?;
        let [a, b, w] = inverse(&self.rows)?.map(|r| r[0] * x + r[1] * y + r[2]);
        (w > 1e-12).then(|| (a / w, b / w))
    }

    /// How many times as large as it is flat it is seen in an output of `size`, where that is most (0:
    /// nothing of it is seen).
    pub fn grows(&self, size: (u32, u32)) -> f64 {
        self.sheet(size, u32::MAX).map_or(0.0, |s| s.grows)
    }

    /// What is seen of it in an output of `size`. `most`: the largest texture. `None`: nothing.
    pub(crate) fn sheet(&self, size: (u32, u32), most: u32) -> Option<Sheet> {
        let (w, h) = (f64::from(size.0), f64::from(size.1));
        let p = self.part;
        let [a, b, c] = self.rows;
        if self.rows.iter().flatten().any(|v| !v.is_finite()) || p.x1 <= p.x0 || p.y1 <= p.y0 {
            return None;
        }
        let mut seen = vec![[p.x0, p.y0], [p.x1, p.y0], [p.x1, p.y1], [p.x0, p.y1]];
        let at = |r: &[f64; 3], q: [f64; 2]| r[0] * q[0] + r[1] * q[1] + r[2];
        let far = seen.iter().map(|q| at(&c, *q)).fold(0.0, f64::max);
        // Where the picture's rim would be seen through a straight lens.
        let around = |list: &mut dyn Iterator<Item = (f64, f64)>| {
            let none = Rect { x0: f64::MAX, y0: f64::MAX, x1: f64::MIN, y1: f64::MIN };
            list.fold(none, |r, (x, y)| Rect { x0: r.x0.min(x), y0: r.y0.min(y), x1: r.x1.max(x), y1: r.y1.max(y) })
        };
        let mut rim = Rect { x0: 0.0, y0: 0.0, x1: w, y1: h };
        if let Some(l) = &self.lens {
            let part = (0..=8).map(|i| f64::from(i) / 8.0);
            let all = part.flat_map(|t| [(t * w, 0.0), (t * w, h), (0.0, t * h), (w, t * h)]);
            let r = around(&mut all.chain([l.to.inverse()?.apply(0.0, 0.0)]).filter_map(|p| l.unbends(p)));
            rim =
                Rect { x0: r.x0.min(0.0) - 2.0, y0: r.y0.min(0.0) - 2.0, x1: r.x1.max(w) + 2.0, y1: r.y1.max(h) + 2.0 };
        }
        // (Every side of the picture, and the camera's own plane, is a straight line on the sheet.)
        let less = |r: [f64; 3], k: f64, by: f64| std::array::from_fn(|i| by * (k * c[i] - r[i]));
        let front = [c[0], c[1], c[2] - far * NEAR];
        for side in [front, less(a, rim.x0, -1.0), less(b, rim.y0, -1.0), less(a, rim.x1, 1.0), less(b, rim.y1, 1.0)] {
            let mut kept = Vec::with_capacity(seen.len() + 1);
            for (i, q) in seen.iter().enumerate() {
                let next = seen[(i + 1) % seen.len()];
                let (d, e) = (at(&side, *q), at(&side, next));
                if d >= 0.0 {
                    kept.push(*q);
                }
                if (d > 0.0 && e < 0.0) || (d < 0.0 && e > 0.0) {
                    let t = d / (d - e);
                    kept.push([q[0] + t * (next[0] - q[0]), q[1] + t * (next[1] - q[1])]);
                }
            }
            seen = kept;
            if seen.len() < 3 {
                return None;
            }
        }
        let flat = around(&mut seen.iter().map(|q| (q[0], q[1])));
        // (Seen through a lens, its sides are curves.)
        let along = seen.iter().enumerate().flat_map(|(i, q)| {
            let next = seen[(i + 1) % seen.len()];
            (0..8)
                .map(move |k| f64::from(k) / 8.0)
                .map(move |t| [q[0] + t * (next[0] - q[0]), q[1] + t * (next[1] - q[1])])
        });
        let shown = around(&mut along.filter_map(|q| self.apply(q[0], q[1])));
        let loose = if self.lens.is_some() { 8.0 } else { 1.0 };
        // How many pixels one of the layer's becomes, where that is most: at a corner of what is seen.
        // (And a fifth more at least, for what is read between its pixels to stay sharp.)
        let mut fine = 0f64;
        for q in &seen {
            let z = at(&c, *q);
            let (x, y) = (at(&a, *q) / z, at(&b, *q) / z);
            let [u, v] = [0, 1].map(|i| ((a[i] - x * c[i]) / z).hypot((b[i] - y * c[i]) / z));
            fine = fine.max(u).max(v);
        }
        let grows = fine;
        // (In steps, and from a corner that stays: a picture that is not drawn again for each frame
        // a little finer and a little to the side does not shimmer.)
        let mut fine = 2f64.powf((2.0 * fine.clamp(0.4, 64.0).log2() + 0.5 - 1e-3).ceil() / 2.0);
        let (fw, fh) = (flat.x1 - flat.x0, flat.y1 - flat.y0);
        let room = 4.0 * w.max(256.0) * h.max(256.0);
        let limit = f64::from(most) - 72.0;
        fine = fine.min((room / (fw * fh).max(1e-9)).sqrt()).min(limit / fw.max(1e-9)).min(limit / fh.max(1e-9));
        let start = |v: f64| (v * fine).floor() - 2.0;
        let (x, y) = (start(flat.x0), start(flat.y0));
        let side = |to: f64, from: f64| (((to * fine).ceil() + 2.0 - from).max(1.0) as u32).next_multiple_of(64);
        let from = [x / fine, y / fine];
        // Output pixels to the layer's, and on to the sheet's.
        let mut inverse = inverse(&self.rows)?;
        if let Some(l) = &self.lens {
            let t = l.to.inverse()?;
            inverse =
                inverse.map(|r| [r[0] * t.a + r[1] * t.d, r[0] * t.b + r[1] * t.e, r[0] * t.c + r[1] * t.f + r[2]]);
        }
        let k = |r: usize, i: usize| (inverse[r][i] - from[r] * inverse[2][i]) * fine;
        Some(Sheet {
            from,
            fine,
            grows,
            size: (side(flat.x1, x).min(most), side(flat.y1, y).min(most)),
            seen: Rect {
                x0: (shown.x0 - loose).floor().max(0.0),
                y0: (shown.y0 - loose).floor().max(0.0),
                x1: (shown.x1 + loose).ceil().min(w),
                y1: (shown.y1 + loose).ceil().min(h),
            },
            back: [[k(0, 0), k(0, 1), k(0, 2)], [k(1, 0), k(1, 1), k(1, 2)], inverse[2]],
            lens: self.lens,
            part: Rect {
                x0: (p.x0 - from[0]) * fine,
                y0: (p.y0 - from[1]) * fine,
                x1: (p.x1 - from[0]) * fine,
                y1: (p.y1 - from[1]) * fine,
            },
        })
    }
}

/// (With the sign that keeps what is in front in front.)
fn inverse(m: &[[f64; 3]; 3]) -> Option<[[f64; 3]; 3]> {
    let c = |r: usize, s: usize| {
        let (a, b, d, e) = ((r + 1) % 3, (r + 2) % 3, (s + 1) % 3, (s + 2) % 3);
        m[a][d] * m[b][e] - m[a][e] * m[b][d]
    };
    let det: f64 = (0..3).map(|s| m[0][s] * c(0, s)).sum();
    let size = m.iter().flatten().fold(0f64, |a, v| a.max(v.abs()));
    (det.is_finite() && det.abs() > 1e-14 * size.powi(3))
        .then(|| std::array::from_fn(|r| std::array::from_fn(|s| c(s, r) / det)))
}

/// `through(pos)`: the mean of the sheet over an output pixel, premultiplied. (`l.inv0`, `l.inv1` and
/// `l.persp[0]` go to the sheet from the output, or from the measure of a lens, which `l.persp[2]` and
/// `[3]` go to; `l.persp[1]` is what there is of it.)
pub(crate) const FNS: &str = r#"
fn through_at(pos: vec2<f32>) -> vec3<f32> {
    var o = vec3<f32>(pos, 1.0);
    if (l.persp[3].w != 0.0) {
        // A straight lens would show it here.
        let p = vec2<f32>(dot(l.persp[2].xyz, o), dot(l.persp[3].xyz, o));
        let far = length(p);
        let by = l.persp[2].w;
        var r = far / max(1.0 + by * 0.5, 0.1);
        if (r * r < 0.5) {
            for (var i = 0; i < 5; i = i + 1) {
                r = r - (r * (1.0 + by * r * r) - far) / max(1.0 + 3.0 * by * r * r, 0.1);
            }
        }
        o = vec3<f32>(p * select(1.0, r / far, far > 1e-6), 1.0);
    }
    let z = dot(l.persp[0].xyz, o);
    return vec3<f32>(vec2<f32>(dot(l.inv0.xyz, o), dot(l.inv1.xyz, o)) / max(z, 1e-9), z);
}
fn through_tap(pos: vec2<f32>) -> vec4<f32> {
    let at = through_at(pos);
    if (at.z <= 0.0) { return vec4<f32>(0.0); }
    let q = at.xy;
    let r = l.persp[1];
    let in_ = clamp(min(q - r.xy, r.zw - q) + vec2<f32>(0.5), vec2<f32>(0.0), vec2<f32>(1.0));
    let cover = in_.x * in_.y;
    if (cover <= 0.0) { return vec4<f32>(0.0); }
    let n = vec2<i32>(textureDimensions(fin)) - vec2<i32>(1);
    // (From the pixels whose middles are on it: what is beyond an edge does not count twice.)
    let c = max(min(q - vec2<f32>(0.5), ceil(r.zw - vec2<f32>(0.5)) - vec2<f32>(1.0)), ceil(r.xy - vec2<f32>(0.5)));
    let i = floor(c);
    let f = c - i;
    let a = clamp(vec2<i32>(i), vec2<i32>(0), n);
    let b = clamp(vec2<i32>(i) + vec2<i32>(1), vec2<i32>(0), n);
    let t = mix(mix(textureLoad(fin, a, 0), textureLoad(fin, vec2<i32>(b.x, a.y), 0), f.x),
                mix(textureLoad(fin, vec2<i32>(a.x, b.y), 0), textureLoad(fin, b, 0), f.x), f.y);
    return t * cover;
}
fn through(pos: vec2<f32>) -> vec4<f32> {
    // How far a step across and one down go on the sheet.
    let q = through_at(pos).xy;
    let u = 2.0 * length(through_at(pos + vec2<f32>(0.5, 0.0)).xy - q);
    let v = 2.0 * length(through_at(pos + vec2<f32>(0.0, 0.5)).xy - q);
    let nu = i32(clamp(ceil(u), 2.0, 16.0));
    let nv = i32(clamp(ceil(v), 2.0, 16.0));
    var sum = vec4<f32>(0.0);
    for (var j = 0; j < nv; j = j + 1) {
        for (var i = 0; i < nu; i = i + 1) {
            let at = vec2<f32>((f32(i) + 0.5) / f32(nu), (f32(j) + 0.5) / f32(nv)) - vec2<f32>(0.5);
            sum = sum + through_tap(pos + at);
        }
    }
    return sum / f32(nu * nv);
}
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_drawn_flat_is_what_is_seen() {
        let whole = Through::none(1920, 1080).sheet((1920, 1080), 8192).unwrap();
        assert_eq!(whole.fine, 2f64.sqrt());
        assert_eq!(whole.seen, Rect { x0: 0.0, y0: 0.0, x1: 1920.0, y1: 1080.0 });
        assert!(whole.size.0 >= 2719 && whole.size.0 < 2800, "{whole:?}");
        // A floor that goes past the camera: cut there, and never larger than four pictures.
        let floor =
            Through { rows: [[1.0, -0.8, 400.0], [0.0, 0.1, 500.0], [0.0, -0.001, 1.0]], ..Through::none(1920, 1080) };
        let s = floor.sheet((1920, 1080), 8192).unwrap();
        assert!(u64::from(s.size.0) * u64::from(s.size.1) < 5 * 1920 * 1080, "{s:?}");
        // There and back.
        let (x, y) = floor.apply(700.0, 300.0).unwrap();
        let [a, b, c] = s.back.map(|r| r[0] * x + r[1] * y + r[2]);
        assert!(
            (a / c - (700.0 - s.from[0]) * s.fine).abs() < 1e-6 && (b / c - (300.0 - s.from[1]) * s.fine).abs() < 1e-6
        );
        assert!(c > 0.0);
        // Through a lens, and where that is seen flat.
        let to = Affine { c: -0.5, f: -0.28, ..Affine::scale(1.0 / 1920.0, 1.0 / 1920.0) };
        let bent = Through { lens: Some(Bent { to, by: -0.2 }), ..floor };
        let (x, y) = bent.apply(900.0, 300.0).unwrap();
        let straight = floor.apply(900.0, 300.0).unwrap();
        assert!((x - straight.0).hypot(y - straight.1) > 1.0);
        let (u, v) = bent.undone(x, y).unwrap();
        assert!((u - 900.0).abs() < 1e-6 && (v - 300.0).abs() < 1e-6, "{u} {v}");
        // Beside the picture, behind the camera, on its edge, or not a number: nothing.
        for rows in [
            [[1.0, 0.0, 3000.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
            [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, -1.0]],
            [[1.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 0.0, 1.0]],
            [[f64::NAN, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
        ] {
            assert_eq!(Through { rows, ..Through::none(1920, 1080) }.sheet((1920, 1080), 8192), None, "{rows:?}");
        }
    }
}
