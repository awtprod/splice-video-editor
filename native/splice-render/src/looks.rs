//! Lens correction, the key on brightness, glow, vignette and drop shadow: what they are, and their
//! shader code. Where each stands among a layer's effects is in [`crate::finish`].
//!
//! **Lens.** A wide lens bends straight lines outwards: its picture is taken with an angle where a
//! straight one has that angle's tangent. The correction reads, at a distance `r` from the middle
//! (half a diagonal is 1), the picture at `atan(r·t)/t`, and the other way round at
//! `tan(r·t)/tan(t)`. Both never read further out than `r`: no edge of the picture comes into view,
//! and what a crop or the frame leaves out stays out. The picture's own effects (its stabiliser, its
//! masks and its corrections' windows) are then placed on the picture as it was taken, so what they
//! cover stays covered however strong the correction is.
//!
//! **Glow** is light: what is brighter than a threshold, blurred and added to the picture. It is
//! made from the picture after everything that hides or blurs, so it can only carry what is seen.
//!
//! **Drop shadow.** The layer's own alpha (its crop, masks and keys done), moved, blurred, coloured
//! and drawn under it. The two are one picture: a clip at half opacity lets the picture below through
//! both, and not its own shadow through itself.

use crate::composite::Affine;

/// A lens correction: -1 to 1, over 0 straightens lines that bulge outwards.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Lens {
    pub amount: f64,
}

/// The strongest corrections' angles (radians at half a diagonal).
const OUT: f64 = 1.5;
const IN: f64 = 0.8;

impl Lens {
    fn angle(&self) -> f64 {
        let a = self.amount.clamp(-1.0, 1.0);
        if a > 0.0 { a * OUT } else { a * IN }
    }

    /// Where the picture `u, v` (0..1) is read, for one of this `aspect`.
    pub fn source(&self, u: f64, v: f64, aspect: f64) -> (f64, f64) {
        let (x, y) = ((u - 0.5) * aspect, v - 0.5);
        let k = self.factor(x.hypot(y) * 2.0 / aspect.hypot(1.0));
        (0.5 + (u - 0.5) * k, 0.5 + (v - 0.5) * k)
    }

    /// The other way: where in the corrected picture is what was at `u, v`.
    pub fn result(&self, u: f64, v: f64, aspect: f64) -> (f64, f64) {
        let (x, y) = ((u - 0.5) * aspect, v - 0.5);
        let (r, t) = (x.hypot(y) * 2.0 / aspect.hypot(1.0), self.angle());
        if r < 1e-6 || t == 0.0 {
            let k = if t < 0.0 { t.tan() / t } else { 1.0 };
            return (0.5 + (u - 0.5) * k, 0.5 + (v - 0.5) * k);
        }
        // (An angle of a quarter turn and more is out of sight.)
        let to = if t > 0.0 { (r * t).min(1.55).tan() / t } else { (r * (-t).tan()).atan() / -t };
        (0.5 + (u - 0.5) * to / r, 0.5 + (v - 0.5) * to / r)
    }

    fn factor(&self, r: f64) -> f64 {
        let (r, t) = (r.max(1e-5), self.angle());
        match t {
            0.0 => 1.0,
            t if t > 0.0 => (r * t).atan() / (r * t),
            t => (r * -t).min(1.5).tan() / (r * (-t).tan()),
        }
    }

    pub(crate) fn params(&self, aspect: f64) -> [f32; 4] {
        [self.angle() as f32, aspect as f32, (2.0 / aspect.hypot(1.0)) as f32, 0.0]
    }
}

/// `fx_lens(uv, params)`: where a picture is read.
pub(crate) const LENS_FN: &str = r#"
fn fx_lens(uv: vec2<f32>, lens: vec4<f32>) -> vec2<f32> {
    let d = uv - vec2<f32>(0.5);
    let r = max(length(d * vec2<f32>(lens.y, 1.0)) * lens.z, 1e-5);
    let t = abs(lens.x);
    let k = select(atan(r * t) / (r * t), tan(min(r * t, 1.5)) / (r * tan(t)), lens.x < 0.0);
    return vec2<f32>(0.5) + d * k;
}
"#;

/// Keeps what is as bright as a range of the source's own signal (0..1).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LumaKey {
    pub low: f64,
    pub high: f64,
    /// How wide the slope inside each end is.
    pub softness: f64,
    pub invert: bool,
}

impl LumaKey {
    /// How much of brightness `y` is kept.
    pub fn alpha(&self, y: f64) -> f64 {
        let up = |x: f64| {
            if self.softness > 0.0 { (x / self.softness).clamp(0.0, 1.0) } else { f64::from(u8::from(x >= 0.0)) }
        };
        // (An end at the end of the scale keeps what is beyond it.)
        let low = if self.low > 0.0 { up(y - self.low) } else { 1.0 };
        let high = if self.high < 1.0 { up(self.high - y) } else { 1.0 };
        let a = low * high;
        if self.invert { 1.0 - a } else { a }
    }

    pub(crate) fn params(&self) -> [f32; 4] {
        let low = if self.low > 0.0 { self.low } else { -1e6 };
        let high = if self.high < 1.0 { self.high } else { 1e6 };
        let soft = self.softness.max(1e-5) as f32;
        [low as f32, high as f32, soft, if self.invert { 1.0 } else { 0.0 }]
    }
}

/// `fx_luma(y, params)`: how much of a brightness is kept.
pub(crate) const LUMA_FN: &str = r#"
fn fx_luma(y: f32, k: vec4<f32>) -> f32 {
    let a = clamp((y - k.x) / k.z, 0.0, 1.0) * clamp((k.y - y) / k.z, 0.0, 1.0);
    return select(a, 1.0 - a, k.w > 0.5);
}
"#;

/// What is bright shines over what is round it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Glow {
    /// How much of the light is added.
    pub amount: f64,
    /// How far it reaches: a standard deviation, a fraction of the picture's height.
    pub size: f64,
    /// Signal (0..1) under this does not shine.
    pub threshold: f64,
}

/// Darker or lighter towards the edges.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Vignette {
    /// -1 (black) to 1 (white).
    pub amount: f64,
    /// Where the middle of the slope is: 0 the middle of the picture, 1 its corners.
    pub size: f64,
    pub softness: f64,
    /// -1 (nearly a rectangle) to 1 (a circle).
    pub roundness: f64,
}

impl Vignette {
    pub(crate) fn params(&self) -> [f32; 4] {
        [self.amount as f32, self.size as f32, self.softness.max(1e-3) as f32, self.roundness as f32]
    }
}

/// `fin_vignette(code values, place 0..1, aspect, params)`. Needs [`crate::finish::Code::wgsl`].
pub(crate) const VIGNETTE_FN: &str = r#"
fn fin_vignette(code: vec3<f32>, uv: vec2<f32>, aspect: f32, v: vec4<f32>) -> vec3<f32> {
    let p = abs(uv - vec2<f32>(0.5)) * 2.0;
    // How far out it is, the corners 1: a circle, the picture's own oval, nearly its rectangle.
    let circle = vec2<f32>(aspect, 1.0) * (1.4142135 / length(vec2<f32>(aspect, 1.0)));
    let q = max(p * mix(vec2<f32>(1.0), circle, max(v.w, 0.0)), vec2<f32>(1e-6));
    let n = 2.0 + 10.0 * max(-v.w, 0.0);
    let d = pow((pow(q.x, n) + pow(q.y, n)) * 0.5, 1.0 / n);
    let m = abs(v.x) * smoothstep(v.y - v.z * 0.5, v.y + v.z * 0.5, d);
    if (m <= 0.0) { return code; }
    let s = fin_sig(code);
    if (v.x < 0.0) { return fin_unsig(s * (1.0 - m)); }
    return fin_unsig(s + max(vec3<f32>(1.0) - s, vec3<f32>(0.0)) * m);
}
"#;

/// A shadow under a layer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shadow {
    /// How far off it is, output pixels.
    pub offset: [f64; 2],
    /// Its softness, a standard deviation in output pixels.
    pub blur: f64,
    pub opacity: f64,
    /// R'G'B' codes (sRGB, 0..1).
    pub colour: [f32; 3],
}

impl Shadow {
    /// The layer's shape is drawn this many times smaller, and with so many pixels of the output
    /// round it.
    pub(crate) fn plan(&self) -> (u32, u32) {
        let mut times = 1;
        while times < 8 && self.blur / f64::from(2 * times) >= 3.3 {
            times *= 2;
        }
        let far = crate::finish::reach(self.blur) + self.offset[0].abs().max(self.offset[1].abs());
        let k = f64::from(times);
        (times, ((far / k).ceil() * k) as u32)
    }

    /// Output pixels → the shape's.
    pub(crate) fn shape(&self) -> Affine {
        let (times, pad) = self.plan();
        let k = 1.0 / f64::from(times);
        Affine::translate(f64::from(pad), f64::from(pad)).then(Affine::scale(k, k))
    }
}

/// The pass that makes the shadow's picture. (`p.b`: as for a blurred picture. `p.a.xyz`: where the
/// shape is; `p.w[0]`: the colour's signal and the opacity; `p.w[1]`: the offset, the shape's scale,
/// the layer's own opacity.)
pub(crate) fn shade(own: bool) -> String {
    let own = if own {
        // One picture with the layer, whatever its opacity: what the layer covers has no shadow.
        "    let o = p.w[1].w;\n    let c = clamp(textureLoad(full, vec2<i32>(pos.xy), 0).a, 0.0, 1.0);\n    a = a * o * (1.0 - c) / max(1.0 - o * c, 1e-6);\n"
    } else {
        ""
    };
    format!(
        r#"
// The shape between its pixels: from a reduced picture, or (a small blur) from its own.
fn shape(at: vec2<f32>) -> f32 {{
    if (p.b.x > 1.5) {{ return fin_up(at).a; }}
    let n = vec2<i32>(textureDimensions(src)) - vec2<i32>(1);
    let i = floor(at - vec2<f32>(0.5));
    let f = at - vec2<f32>(0.5) - i;
    let a = clamp(vec2<i32>(i), vec2<i32>(0), n);
    let b = clamp(vec2<i32>(i) + vec2<i32>(1), vec2<i32>(0), n);
    return mix(mix(textureLoad(src, a, 0).a, textureLoad(src, vec2<i32>(b.x, a.y), 0).a, f.x),
        mix(textureLoad(src, vec2<i32>(a.x, b.y), 0).a, textureLoad(src, b, 0).a, f.x), f.y);
}}
@fragment
fn fs(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {{
    let at = (pos.xy - p.w[1].xy + vec2<f32>(f32(p.a.x))) * p.w[1].z;
    var a = clamp(shape(at), 0.0, 1.0) * p.w[0].w;
{own}    if (a <= 0.0) {{ return vec4<f32>(0.0); }}
    return vec4<f32>(fin_unsig(p.w[0].rgb) * a, a);
}}
"#
    )
}

/// The pass that adds a glow (`p.b.z`: how much; the blurred light is `src`).
pub(crate) const GLOW: &str = r#"
@fragment
fn fs(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let was = textureLoad(full, vec2<i32>(pos.xy), 0);
    let glow = max(fin_up(pos.xy), vec4<f32>(0.0)) * p.b.z;
    if (glow.a <= 1e-6) { return was; }
    var light = glow.rgb;
    if (was.a > 0.0) { light = light + fin_light(was.rgb / was.a) * was.a; }
    // (Where there is no picture the light covers what is below as much as it is there.)
    let a = was.a + (1.0 - was.a) * min(glow.a, 1.0);
    return vec4<f32>(fin_dark(light / a) * a, a);
}
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lens_correction_reads_inside_the_picture_and_can_be_undone() {
        for amount in [-1.0, -0.4, 0.01, 0.5, 1.0] {
            let l = Lens { amount };
            for aspect in [16.0 / 9.0, 1.0, 0.5] {
                for (u, v) in [(0.0, 0.0), (1.0, 0.3), (0.5, 0.0), (0.51, 0.5), (0.2, 0.9)] {
                    let (x, y) = l.source(u, v, aspect);
                    assert!((x - 0.5).abs() <= (u - 0.5_f64).abs() + 1e-12, "{amount} {u} {v}: {x}");
                    assert!((y - 0.5).abs() <= (v - 0.5_f64).abs() + 1e-12, "{amount} {u} {v}: {y}");
                    let (bu, bv) = l.result(x, y, aspect);
                    assert!((bu - u).abs() < 1e-6 && (bv - v).abs() < 1e-6, "{amount} {aspect}: {u},{v} and {bu},{bv}");
                }
            }
        }
        // A corner of the picture stays there only the one way; its middle is as large the other way.
        let near = |a: (f64, f64), b: (f64, f64)| (a.0 - b.0).abs() + (a.1 - b.1).abs() < 1e-6;
        assert!(near(Lens { amount: -1.0 }.source(0.0, 0.0, 1.5), (0.0, 0.0)));
        assert!(Lens { amount: 1.0 }.source(0.0, 0.0, 1.5).0 > 0.1);
        assert!(near(Lens { amount: 0.0 }.source(0.2, 0.7, 1.5), (0.2, 0.7)));
    }

    #[test]
    fn a_luma_key_keeps_its_range() {
        let k = LumaKey { low: 0.2, high: 0.8, softness: 0.1, invert: false };
        let near = |y: f64, a: f64| assert!((k.alpha(y) - a).abs() < 1e-9, "{y}: {}", k.alpha(y));
        [(0.1, 0.0), (0.2, 0.0), (0.25, 0.5), (0.3, 1.0), (0.7, 1.0), (0.75, 0.5), (0.8, 0.0), (0.9, 0.0)]
            .into_iter()
            .for_each(|(y, a)| near(y, a));
        assert!((LumaKey { invert: true, ..k }.alpha(0.25) - 0.5).abs() < 1e-9);
        let open = LumaKey { low: 0.0, high: 1.0, ..k };
        assert_eq!((open.alpha(-0.05), open.alpha(1.08)), (1.0, 1.0));
        assert_eq!(LumaKey { softness: 0.0, ..k }.alpha(0.2), 1.0);
    }

    #[test]
    fn a_soft_shadow_is_made_from_a_small_shape() {
        let s = |blur, x| Shadow { offset: [x, 3.0], blur, opacity: 1.0, colour: [0.0; 3] };
        assert_eq!(s(0.0, 4.0).plan(), (1, 6));
        assert_eq!(s(7.0, 0.0).plan().0, 2);
        let (times, pad) = s(200.0, 500.0).plan();
        assert!(times == 8 && pad % 8 == 0 && pad >= 1300);
    }
}
