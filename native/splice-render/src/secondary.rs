//! Secondary corrections: a colour correction of a selected part of a layer, in the layer's own
//! draw, between its grade (hue vs saturation is the last of that) and its look LUT.
//!
//! **What selects.** A *qualifier* (ranges of hue, saturation and luma with soft edges, cleaned up
//! by a black and a white clip) times a *window* (one [`Mask`], by the same maths as the masks of
//! [`crate::fx`]), the whole of it inverted on request. The qualifier reads the picture as it comes
//! to this correction: the working signal after the grade and after every correction before it. So
//! moving the grade moves what is selected, and a second correction can select by the first one's
//! result.
//!
//! **What corrects.** The grade's own stages in its own order: contrast about the pivot,
//! saturation (with the hue turn, one 3×3 matrix), exposure and white balance as gains, the wheels.
//! They are formulas here, not tables, so a keyframed correction uploads a few hundred bytes a
//! frame.
//!
//! All of it runs per *output* pixel in f32, on the picture as resampled to the output: a smaller
//! monitor picture selects by the same rule from the averaged pixels it shows. In an HDR program the
//! signal is the light's 2.4-encoded value with reference white at 1, and nothing is clamped: up to
//! white the same as on a Rec. 709 timeline, above it carried on.
//!
//! Layers without secondaries keep the shader they always had.

use std::hash::{Hash, Hasher};

use crate::colour::HdrWheels;
use crate::fx::{MAX_MASKS, MAX_POLYGON_POINTS, Mask};
use crate::maps::Taken;

/// Secondary corrections a layer has at most.
pub const MAX_SECONDARIES: usize = 8;

const LUMA: [f32; 3] = [0.2126, 0.7152, 0.0722];
/// A colour difference (max − min, 0..1) from which a pixel's hue counts in full: four 8-bit
/// codes. Below it the hue is mostly rounding and noise, and a grey has none.
const CHROMA: f32 = 4.0 / 255.0;
/// Slack at a hard edge, for rounding.
const EDGE: f32 = 1e-5;

/// A range with soft edges, 0..1 (a hue: in turns, and a low above the high goes round 0).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Range {
    pub low: f32,
    pub high: f32,
    pub soft: f32,
}

/// The colours a correction selects.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Qualifier {
    pub hue: Option<Range>,
    pub saturation: Option<Range>,
    pub luma: Option<Range>,
    /// The selection at and below which there is none, and from which there is all (0..1).
    pub black: f32,
    pub white: f32,
}

/// What is done to the selected part.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Correction {
    /// Contrast about the pivot: `slope · v + offset`.
    pub contrast: Option<[f32; 2]>,
    /// Saturation and the hue turn (rows).
    pub matrix: Option<[[f32; 3]; 3]>,
    /// Exposure and white balance.
    pub gains: [f32; 3],
    pub wheels: Option<HdrWheels>,
}

impl Correction {
    /// Changes nothing.
    pub const NEUTRAL: Correction = Correction { contrast: None, matrix: None, gains: [1.0; 3], wheels: None };
}

/// One secondary correction at one frame.
#[derive(Clone, Debug, PartialEq)]
pub struct Secondary {
    pub qualifier: Option<Qualifier>,
    pub window: Option<Mask>,
    /// Selects everything but that.
    pub invert: bool,
    pub correction: Correction,
    /// Hides what is selected ([`crate::finish`], after the whole colour): the side of a mosaic's
    /// cells and a blur's standard deviation, fractions of the picture's height (0: not).
    pub mosaic: f64,
    pub blur: f64,
}

/// A layer's secondary corrections at one frame, in the order they are done.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Secondaries {
    /// At most [`MAX_SECONDARIES`].
    pub list: Vec<Secondary>,
    /// An HDR program: nothing is clamped.
    pub open: bool,
    /// Shows what this one of the list selects: the rest of the picture is drawn in low-contrast
    /// grey. The monitor's.
    pub view: Option<usize>,
    /// Draws, instead of the picture, how much the corrections that hide something select: the
    /// four from this fourth on, in red, green, blue and alpha.
    pub mattes: Option<usize>,
}

fn within(d: f32, soft: f32) -> f32 {
    if soft <= 0.0 {
        return if d <= EDGE { 1.0 } else { 0.0 };
    }
    let t = (d / soft).clamp(0.0, 1.0);
    1.0 - t * t * (3.0 - 2.0 * t)
}

/// A hue range's middle (0..1) and half width; `None`: all the way round, which selects nothing.
fn arc(r: &Range) -> Option<(f32, f32)> {
    let span = if r.high >= r.low { r.high - r.low } else { r.high + 1.0 - r.low };
    (span < 1.0).then(|| ((r.low + span / 2.0).fract(), span / 2.0))
}

/// Hue in turns of a colour with `max` and `max − min > 0`.
pub(crate) fn hue(p: [f32; 3], high: f32, d: f32) -> f32 {
    let h = if high == p[0] {
        (p[1] - p[2]) / d
    } else if high == p[1] {
        2.0 + (p[2] - p[0]) / d
    } else {
        4.0 + (p[0] - p[1]) / d
    } / 6.0;
    if h < 0.0 { h + 1.0 } else { h }
}

/// What a qualifier's ranges are compared with.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Reading {
    /// Turns from red (`None`: no colour at all).
    pub hue: Option<f32>,
    /// How far a hue counts, 0..1: less than all of it next to grey.
    pub colour: f32,
    /// 0..1.
    pub saturation: f32,
    /// 0..1.
    pub luma: f32,
}

impl Reading {
    pub fn of(rgb: [f32; 3]) -> Reading {
        let p = rgb.map(|v| v.max(0.0));
        let high = p[0].max(p[1]).max(p[2]);
        let d = high - p[0].min(p[1]).min(p[2]);
        Reading {
            hue: (d > 0.0).then(|| hue(p, high, d)),
            colour: (d / CHROMA).min(1.0),
            saturation: if high > 0.0 { d / high } else { 0.0 },
            luma: (LUMA[0] * p[0] + LUMA[1] * p[1] + LUMA[2] * p[2]).min(1.0),
        }
    }
}

impl Qualifier {
    /// How much of a pixel is selected, 0..1.
    pub fn matte(&self, rgb: [f32; 3]) -> f32 {
        let c = Reading::of(rgb);
        let mut m = 1.0;
        if let Some((middle, half)) = self.hue.as_ref().and_then(arc) {
            m = c.hue.map_or(0.0, |h| {
                let away = (h - middle).abs();
                within(away.min(1.0 - away) - half, self.hue.map_or(0.0, |r| r.soft)) * c.colour
            });
        }
        if let Some(r) = &self.saturation {
            m *= within((r.low - c.saturation).max(c.saturation - r.high), r.soft);
        }
        if let Some(r) = &self.luma {
            m *= within((r.low - c.luma).max(c.luma - r.high), r.soft);
        }
        ((m - self.black) / (self.white - self.black).max(1e-6)).clamp(0.0, 1.0)
    }
}

impl Secondary {
    /// Whether what it selects is hidden.
    pub fn hides(&self) -> bool {
        self.mosaic > 0.0 || self.blur > 0.0
    }

    /// Whether what it selects is a background, when its window's map takes `taken`: a blur of it is then made for
    /// its look, and may be read near the outline ([`Taken::is_ground`]).
    pub fn is_ground(&self, taken: Taken) -> bool {
        let turned = self.window.as_ref().is_some_and(|w| w.invert) != self.invert;
        taken.is_ground(turned, self.qualifier.is_some())
    }

    /// How much of the pixel `rgb` at `u, v` (0..1 over the picture) is corrected, 0..1.
    pub fn matte(&self, rgb: [f32; 3], u: f64, v: f64, aspect: f64) -> f32 {
        let q = self.qualifier.as_ref().map_or(1.0, |q| q.matte(rgb));
        let m = q * self.window.as_ref().map_or(1.0, |w| w.coverage(u, v, aspect) as f32);
        if self.invert { 1.0 - m } else { m }
    }
}

impl Correction {
    /// How much of what is below zero (an HDR picture's colours outside Rec. 709) contrast,
    /// saturation and hue leave. A brightness worked out with it would be far too low, so they
    /// work without it, as the primary's do. It goes over the first quarter of their way: none of
    /// them begins with a jump.
    fn keeps_low(&self) -> f32 {
        let slope = self.contrast.map_or(0.0, |c| (c[0] - 1.0).abs());
        let turned = self
            .matrix
            .iter()
            .flat_map(|m| (0..9).map(|i| (m[i / 3][i % 3] - if i % 4 == 0 { 1.0 } else { 0.0 }).abs()));
        let far = turned.fold(slope, f32::max);
        (1.0 - 4.0 * far).max(0.0)
    }

    /// One pixel, on the CPU, as the shader does it.
    pub fn apply(&self, rgb: [f32; 3], open: bool) -> [f32; 3] {
        let cut = |v: [f32; 3]| if open { v } else { v.map(|x| x.clamp(0.0, 1.0)) };
        let mut v = cut(rgb);
        let low = v.map(|x| x.min(0.0) * self.keeps_low());
        if self.contrast.is_some() || self.matrix.is_some() {
            v = v.map(|x| x.max(0.0));
        }
        if let Some([slope, offset]) = self.contrast {
            v = cut(v.map(|x| x * slope + offset));
        }
        if let Some(m) = &self.matrix {
            v = [0, 1, 2].map(|r| m[r][0] * v[0] + m[r][1] * v[1] + m[r][2] * v[2]);
        }
        if self.contrast.is_some() || self.matrix.is_some() {
            v = [0, 1, 2].map(|c| v[c] + low[c]);
        }
        v = cut([0, 1, 2].map(|c| v[c] * self.gains[c]));
        if let Some(w) = &self.wheels {
            v = cut([0, 1, 2].map(|c| {
                let e = v[c] + w.offset[c];
                (w.gain[c] * (e + w.lift[c] * (1.0 - e))).max(0.0).powf(w.power[c])
            }));
        }
        v
    }
}

impl Secondaries {
    /// The corrections on one pixel of the signal after the grade, on the CPU (tests, and a
    /// reference for the GPU; without the view).
    pub fn evaluate(&self, rgb: [f32; 3], u: f64, v: f64, aspect: f64) -> [f32; 3] {
        self.list.iter().fold(rgb, |rgb, s| {
            let m = s.matte(rgb, u, v, aspect);
            if m <= 0.0 {
                return rgb;
            }
            let c = s.correction.apply(rgb, self.open);
            [0, 1, 2].map(|i| rgb[i] + (c[i] - rgb[i]) * m)
        })
    }
}

// ---- GPU side ----

/// `vec4`s per correction (see [`Params::of`]).
const ITEM: usize = 13;

/// The uniform block (`S` in the WGSL).
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
pub(crate) struct Params {
    /// Picture aspect (width / height), how many, 1 without clamps, the one shown (−1: none).
    head: [f32; 4],
    items: [[f32; 4]; ITEM * MAX_SECONDARIES],
    masks: [[f32; 4]; 3 * MAX_MASKS],
    poly: [[f32; 4]; MAX_MASKS * MAX_POLYGON_POINTS / 2],
}

const _: () = assert!(MAX_SECONDARIES == MAX_MASKS);

impl Params {
    pub(crate) fn of(s: &Secondaries, maps: &[&crate::maps::Coverage], aspect: f64) -> Params {
        let mut p: Params = bytemuck::Zeroable::zeroed();
        let list = &s.list[..s.list.len().min(MAX_SECONDARIES)];
        let view = s.view.filter(|v| *v < list.len()).map_or(-1.0, |v| v as f32);
        p.head = [aspect as f32, list.len() as f32, f32::from(u8::from(s.open)), view];
        let windows = list.iter().filter_map(|s| s.window.as_ref());
        let windows = crate::fx::write_masks(&mut p.masks, &mut p.poly, windows, maps);
        debug_assert_eq!(windows, list.iter().filter(|s| s.window.is_some()).count());
        let mut window = 0.0;
        let (mattes, mut hiding) = (s.mattes, 0);
        for (s, o) in list.iter().zip(p.items.as_chunks_mut::<ITEM>().0) {
            let range = |r: Option<&Range>| r.map_or([0.0; 4], |r| [r.low, r.high, r.soft, 1.0]);
            let q = s.qualifier.as_ref();
            let hue = q.and_then(|q| q.hue.as_ref());
            // Hue: middle, half width, softness.
            o[0] = hue.and_then(|r| arc(r).map(|(m, h)| [m, h, r.soft, 1.0])).unwrap_or_default();
            o[1] = range(q.and_then(|q| q.saturation.as_ref()));
            o[2] = range(q.and_then(|q| q.luma.as_ref()));
            // The clean-up (black, 1 / (white − black)), the window's mask (−1: none), inverted.
            let (black, white) = q.map_or((0.0, 1.0), |q| (q.black, q.white));
            o[3] = [black, 1.0 / (white - black).max(1e-6), -1.0, f32::from(u8::from(s.invert))];
            if s.window.is_some() {
                o[3][2] = window;
                window += 1.0;
            }
            let c = &s.correction;
            let stages = u8::from(c.contrast.is_some())
                | u8::from(c.matrix.is_some()) << 1
                | u8::from(c.wheels.is_some()) << 2
                | u8::from(*c != Correction::NEUTRAL) << 3;
            o[4] = [c.gains[0], c.gains[1], c.gains[2], f32::from(stages)];
            let [slope, offset] = c.contrast.unwrap_or([1.0, 0.0]);
            // (Its place in a drawing of the selections that hide, from 1; 0: none.)
            let place = mattes.filter(|_| s.hides()).and_then(|n| usize::checked_sub(hiding, 4 * n));
            o[5] = [slope, offset, place.filter(|p| *p < 4).map_or(0.0, |p| p as f32 + 1.0), 0.0];
            hiding += usize::from(s.hides());
            let row = |v: [f32; 3]| [v[0], v[1], v[2], 0.0];
            if let Some(m) = &c.matrix {
                o[6..9].copy_from_slice(&m.map(row));
            }
            if let Some(w) = &c.wheels {
                o[9..13].copy_from_slice(&[w.lift, w.power, w.gain, w.offset].map(row));
            }
        }
        p
    }

    pub(crate) fn fingerprint(&self) -> u64 {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        bytemuck::bytes_of(self).hash(&mut h);
        h.finish() | 1
    }
}

/// The WGSL: `secondaries(v)` on the signal at the picture position in `sec_uv` (set it first),
/// and `sec_show(v)`, the view of a selection over the finished colour. `sec_left` is then how much
/// of the pixel no correction selects: 1 where it is as it was. `shapes`: the shader has
/// the mask functions of [`crate::fx`] already. `mattes`: `sec_hidden` is then what the hiding
/// corrections select ([`Secondaries::mattes`]); no other shader has any of that. `maps`: a window
/// can be one of [`crate::maps`].
pub(crate) fn wgsl(shapes: bool, mattes: bool, maps: bool) -> String {
    let mut s = String::new();
    s.push_str(&format!(
        r#"
struct S {{
    head: vec4<f32>,
    items: array<vec4<f32>, {}>,
    masks: array<vec4<f32>, {}>,
    poly: array<vec4<f32>, {}>,
}}
@group(2) @binding(3) var<uniform> sec: S;
var<private> sec_uv: vec2<f32>;
var<private> sec_shown: f32 = 1.0;
var<private> sec_left: f32 = 1.0;
"#,
        ITEM * MAX_SECONDARIES,
        3 * MAX_MASKS,
        MAX_MASKS * MAX_POLYGON_POINTS / 2,
    ));
    s.push_str(&crate::fx::mask_fns("sec", !shapes, maps));
    if mattes {
        s.push_str("var<private> sec_hidden: vec4<f32>;\n");
    }
    s.push_str(&SECONDARY_FNS.replace("        HIDDEN\n", if mattes { HIDDEN } else { "" }));
    s
}

/// Between two keyframes the grade is made twice: what either selects. (Not `sec_hidden[n] = …`:
/// Direct3D's compiler refuses to write, in a loop, to a part of a vector chosen while it runs.)
const HIDDEN: &str = r#"        let hidden = vec4<f32>(sec.items[o + 5].z) == vec4<f32>(1.0, 2.0, 3.0, 4.0);
        sec_hidden = max(sec_hidden, select(vec4<f32>(0.0), vec4<f32>(m), hidden));
"#;

const SECONDARY_FNS: &str = r#"
fn sec_within(d: f32, soft: f32) -> f32 {
    if (soft <= 0.0) { return select(0.0, 1.0, d <= 1e-5); }
    let t = clamp(d / soft, 0.0, 1.0);
    return 1.0 - t * t * (3.0 - 2.0 * t);
}
fn sec_matte(o: i32, v: vec3<f32>) -> f32 {
    let H = sec.items[o];
    let C = sec.items[o + 1];
    let Y = sec.items[o + 2];
    let q = sec.items[o + 3];
    var w = 1.0;
    if (q.z >= 0.0) { w = sec_mask(i32(q.z), sec_uv, sec.head.x); }
    // (Outside the window the colour does not matter.)
    if (w > 0.0) { w = w * sec_qualify(H, C, Y, q.xy, v); }
    return select(w, 1.0 - w, q.w > 0.5);
}
fn sec_qualify(H: vec4<f32>, C: vec4<f32>, Y: vec4<f32>, clean: vec2<f32>, v: vec3<f32>) -> f32 {
    var m = 1.0;
    let p = max(v, vec3<f32>(0.0));
    let high = max(max(p.r, p.g), p.b);
    let d = high - min(min(p.r, p.g), p.b);
    if (H.w > 0.5) {
        m = 0.0;
        if (d > 0.0) {
            var h = 0.0;
            if (high == p.r) { h = (p.g - p.b) / d; }
            else if (high == p.g) { h = 2.0 + (p.b - p.r) / d; }
            else { h = 4.0 + (p.r - p.g) / d; }
            h = h / 6.0;
            if (h < 0.0) { h = h + 1.0; }
            let away = abs(h - H.x);
            m = sec_within(min(away, 1.0 - away) - H.y, H.z) * min(d * (255.0 / 4.0), 1.0);
        }
    }
    if (C.w > 0.5) {
        var s = 0.0;
        if (high > 0.0) { s = d / high; }
        m = m * sec_within(max(C.x - s, s - C.y), C.z);
    }
    if (Y.w > 0.5) {
        let y = min(dot(p, vec3<f32>(0.2126, 0.7152, 0.0722)), 1.0);
        m = m * sec_within(max(Y.x - y, y - Y.y), Y.z);
    }
    return clamp((m - clean.x) * clean.y, 0.0, 1.0);
}
fn sec_cut(v: vec3<f32>) -> vec3<f32> {
    if (sec.head.z > 0.5) { return v; }
    return clamp(v, vec3<f32>(0.0), vec3<f32>(1.0));
}
fn sec_correct(o: i32, stages: u32, rgb: vec3<f32>) -> vec3<f32> {
    var v = sec_cut(rgb);
    let low = min(v, vec3<f32>(0.0));
    var far = 0.0;
    if ((stages & 3u) != 0u) { v = max(v, vec3<f32>(0.0)); }
    if ((stages & 1u) != 0u) {
        let c = sec.items[o + 5];
        v = sec_cut(v * c.x + vec3<f32>(c.y));
        far = abs(c.x - 1.0);
    }
    if ((stages & 2u) != 0u) {
        let r = sec.items[o + 6].xyz;
        let g = sec.items[o + 7].xyz;
        let b = sec.items[o + 8].xyz;
        v = vec3<f32>(dot(r, v), dot(g, v), dot(b, v));
        let d = max(max(abs(r - vec3<f32>(1.0, 0.0, 0.0)), abs(g - vec3<f32>(0.0, 1.0, 0.0))), abs(b - vec3<f32>(0.0, 0.0, 1.0)));
        far = max(far, max(max(d.x, d.y), d.z));
    }
    // (`Correction::keeps_low`)
    if ((stages & 3u) != 0u) { v = v + low * max(1.0 - 4.0 * far, 0.0); }
    v = sec_cut(v * sec.items[o + 4].xyz);
    if ((stages & 4u) != 0u) {
        let e = v + sec.items[o + 12].xyz;
        v = sec.items[o + 11].xyz * (e + sec.items[o + 9].xyz * (vec3<f32>(1.0) - e));
        v = sec_cut(pow(max(v, vec3<f32>(0.0)), sec.items[o + 10].xyz));
    }
    return v;
}
fn secondaries(rgb: vec3<f32>) -> vec3<f32> {
    var v = rgb;
    let n = i32(sec.head.y);
    let shown = i32(sec.head.w);
    if (shown >= 0) { sec_left = 0.0; }
    for (var i = 0; i < n; i = i + 1) {
        let o = 13 * i;
        let m = sec_matte(o, v);
        if (i == shown) { sec_shown = m; }
        HIDDEN
        let stages = u32(sec.items[o + 4].w);
        if (m > 0.0 && stages != 0u) {
            v = v + (sec_correct(o, stages, v) - v) * m;
            sec_left = sec_left * (1.0 - m);
        }
    }
    return v;
}
fn sec_show(v: vec3<f32>) -> vec3<f32> {
    if (sec.head.w < 0.0) { return v; }
    let grey = 0.4 + 0.2 * clamp(dot(v, vec3<f32>(0.2126, 0.7152, 0.0722)), 0.0, 1.0);
    return mix(vec3<f32>(grey), v, sec_shown);
}
"#;
