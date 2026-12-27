//! The grade's curves that read a pixel's hue, brightness or saturation and change its colour: hue
//! against hue and against brightness, and saturation against brightness and against itself.
//!
//! They stand where hue against saturation does, right after it: after everything that makes the
//! picture (tone, contrast, wheels, curves), so the colour picked on the curve is the one seen, and
//! before the secondary corrections and the look. All four read the pixel as it comes to them, so
//! none of them moves what another one selects.
//!
//! * The hue is turned at the same luma, in the plane a vectorscope shows, as a secondary
//!   correction's hue is.
//! * Brightness is a gain on all three channels. A grey has no hue: the gain comes in over the first
//!   [`FAINT`] of saturation, so noise next to grey does not flicker.
//! * The two saturations are one factor about the luma, the product of both.
//!
//! Nothing is cut here: beyond 0 and 1 a curve goes on at its end's value.

use crate::colour::{TABLE, lookup_1d};
use crate::secondary::hue;

/// The curves as tables of [`TABLE`] entries over 0..1 (a hue: once round, the last entry the first
/// again).
#[derive(Clone, Debug, PartialEq)]
pub struct HueCurves {
    /// Degrees by hue.
    pub turn: Vec<f32>,
    /// A gain by hue.
    pub brightness: Vec<f32>,
    /// A factor of the saturation by brightness.
    pub by_brightness: Vec<f32>,
    /// A factor of the saturation by saturation.
    pub by_saturation: Vec<f32>,
}

const LUMA: [f32; 3] = [0.2126, 0.7152, 0.0722];
/// The saturation from which a hue counts in full.
const FAINT: f32 = 0.3;

impl HueCurves {
    pub(crate) fn tables(&self) -> [&[f32]; 4] {
        [&self.turn, &self.brightness, &self.by_brightness, &self.by_saturation]
    }

    /// One pixel, on the CPU, as the shader does it.
    pub fn apply(&self, v: [f32; 3]) -> [f32; 3] {
        let p = v.map(|x| x.max(0.0));
        let high = p[0].max(p[1]).max(p[2]);
        let d = high - p[0].min(p[1]).min(p[2]);
        let h = if d > 0.0 { hue(p, high, d) } else { 0.0 };
        let s = if high > 0.0 { d / high } else { 0.0 };
        let y = LUMA[0] * v[0] + LUMA[1] * v[1] + LUMA[2] * v[2];
        let k = lookup_1d(&self.by_brightness, y) * lookup_1d(&self.by_saturation, s);
        let (sin, cos) = lookup_1d(&self.turn, h).to_radians().sin_cos();
        let (cb, cr) = ((v[2] - y) / (1.0 - LUMA[2]), (v[0] - y) / (1.0 - LUMA[0]));
        let r = (cb * sin + cr * cos) * (1.0 - LUMA[0]) * k;
        let b = (cb * cos - cr * sin) * (1.0 - LUMA[2]) * k;
        let g = -(LUMA[0] * r + LUMA[2] * b) / LUMA[1];
        let t = (s / FAINT).clamp(0.0, 1.0);
        let gain = 1.0 + (lookup_1d(&self.brightness, h) - 1.0) * t * t * (3.0 - 2.0 * t);
        [r, g, b].map(|c| (y + c) * gain)
    }
}

/// `hue_curves(v, o)`: the curves whose tables begin at `o` of the table buffer.
pub(crate) fn wgsl() -> String {
    let [kr, kg, kb] = LUMA;
    let (r1, b1) = (1.0 - kr, 1.0 - kb);
    let (t1, t2, t3) = (TABLE, 2 * TABLE, 3 * TABLE);
    format!(
        r#"
fn hue_curves(v: vec3<f32>, o: u32) -> vec3<f32> {{
    let p = max(v, vec3<f32>(0.0));
    let high = max(max(p.r, p.g), p.b);
    let d = high - min(min(p.r, p.g), p.b);
    var h = 0.0;
    var s = 0.0;
    if (d > 0.0) {{
        h = grade_hue(p, high, d);
        s = d / high;
    }}
    let y = dot(v, vec3<f32>({kr:?}, {kg:?}, {kb:?}));
    let k = t1(o + {t2}u, y) * t1(o + {t3}u, s);
    let a = radians(t1(o, h));
    let cb = (v.b - y) / {b1:?};
    let cr = (v.r - y) / {r1:?};
    let r = (cb * sin(a) + cr * cos(a)) * {r1:?} * k;
    let b = (cb * cos(a) - cr * sin(a)) * {b1:?} * k;
    let g = -({kr:?} * r + {kb:?} * b) / {kg:?};
    let gain = 1.0 + (t1(o + {t1}u, h) - 1.0) * smoothstep(0.0, {FAINT:?}, s);
    return (vec3<f32>(y) + vec3<f32>(r, g, b)) * gain;
}}
"#
    )
}
