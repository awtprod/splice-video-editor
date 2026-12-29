//! Clip effects drawn in a layer's own pass: masks, the chroma key and its spill suppression, the
//! alpha matte view, and the stabilised picture's per-frame transform.
//!
//! The maths is the reference application's (`effects_engine.py`, `effects.js`): a mask is a
//! signed distance in units of the picture's height, softened by its feather and widened by its
//! expansion; several masks add up as `1 − Π(1 − coverage)`; the key is a distance in the
//! source's Cb/Cr plane (8-bit video-range codes / 255) to the key colour converted with the
//! source's own matrix. Everything runs in f32 in the layer's draw, after the layer is resampled,
//! the same for the monitor and the export. The CPU functions here are the same formulas (in
//! f64), for tests and for callers that need a value without the GPU.
//!
//! Where they run in a layer's pass (see `composite.rs`):
//!
//! * **Stabilisation** moves where the layer reads its source: the output pixel is mapped into
//!   the stabilised picture (the coordinates every other effect and the crop use), then through
//!   [`Stabilised::inner`] into the source. Where that falls outside the source the picture is
//!   opaque black, as the reference's stabilised intermediate is (`vidstabtransform crop=black`).
//! * **The key** reads the sampled Y'CbCr (or the R'G'B' converted to it) before anything else
//!   touches the colour: its matte multiplies the alpha, its despilled chroma replaces the
//!   source's, ahead of the grade (the reference keys before the grade, `fit_effects`).
//! * **Masks** multiply the alpha at the stabilised picture's coordinates `u, v` (0..1 over the
//!   picture) with the picture's display aspect, after the crop.
//! * **The matte view** (monitor only) draws the layer's final alpha (crop, masks, key, opacity)
//!   as opaque grey, as `effects-ui.js`'s "View alpha matte".

use crate::composite::Affine;

/// Masks per clip (`effects_engine.MAX_MASKS`).
pub const MAX_MASKS: usize = 8;
/// Corners of a polygon mask (`effects_engine.MAX_POLYGON_POINTS`).
pub const MAX_POLYGON_POINTS: usize = 16;

/// A mask's outline.
#[derive(Clone, Debug, PartialEq)]
pub enum MaskShape {
    Rectangle,
    Ellipse,
    /// Corners in units of the mask's box (`points` / 100: −2..2), drawn with straight edges.
    Polygon(Vec<[f64; 2]>),
    /// What was worked out of the source's picture ([`crate::maps`]); it lies on that and has no
    /// place of its own (feather and expansion are in it). `None`: it is not there, and the mask
    /// selects nothing, inverted or not.
    Map(Option<std::sync::Arc<crate::maps::Coverage>>),
}

/// One mask at one frame, in the reference's `mask_params` units: centre, size, feather and
/// expansion as fractions (of the picture's width for `x` and `w`, of its height otherwise;
/// distances are in units of the picture's height), rotation in radians (clockwise on screen).
#[derive(Clone, Debug, PartialEq)]
pub struct Mask {
    pub shape: MaskShape,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub angle: f64,
    pub feather: f64,
    pub expansion: f64,
    pub opacity: f64,
    pub invert: bool,
}

impl Mask {
    /// The mask's coverage (0..1, opacity included) at picture position `u, v` (0..1) of a
    /// picture whose width / height is `aspect` (`effects_engine.mask_coverage`).
    /// (One made from the picture: at `u, v` of the source's.)
    pub fn coverage(&self, u: f64, v: f64, aspect: f64) -> f64 {
        if let MaskShape::Map(map) = &self.shape {
            let m = map.as_ref().map(|m| m.at(u, v)).map(|m| if self.invert { 1.0 - m } else { m });
            return m.unwrap_or(0.0) * self.opacity;
        }
        let (px, py) = ((u - self.x) * aspect, v - self.y);
        let (c, s) = (self.angle.cos(), self.angle.sin());
        let (qx, qy) = (c * px + s * py, -s * px + c * py);
        let mut d = match &self.shape {
            MaskShape::Rectangle => box_distance(qx, qy, self.w / 2.0 * aspect, self.h / 2.0),
            MaskShape::Ellipse => {
                let hx = (self.w / 2.0 * aspect).max(1e-6);
                let hy = (self.h / 2.0).max(1e-6);
                ((qx / hx).hypot(qy / hy) - 1.0) * hx.min(hy)
            }
            MaskShape::Polygon(points) => {
                let corners: Vec<(f64, f64)> = points.iter().map(|p| (p[0] * self.w * aspect, p[1] * self.h)).collect();
                let mut d = 1e9_f64;
                let mut inside = false;
                for i in 0..corners.len() {
                    let (ax, ay) = corners[i];
                    let (bx, by) = corners[(i + 1) % corners.len()];
                    d = d.min(segment_distance(qx, qy, ax, ay, bx, by));
                    if (ay > qy) != (by > qy) && qx < (bx - ax) * (qy - ay) / (by - ay) + ax {
                        inside = !inside;
                    }
                }
                if inside { -d } else { d }
            }
            MaskShape::Map(_) => unreachable!("above"),
        };
        d -= self.expansion;
        let mut coverage = if self.feather > 0.0 {
            (0.5 - d / self.feather).clamp(0.0, 1.0)
        } else if d <= 0.0 {
            1.0
        } else {
            0.0
        };
        if self.invert {
            coverage = 1.0 - coverage;
        }
        coverage * self.opacity
    }
}

fn box_distance(qx: f64, qy: f64, hx: f64, hy: f64) -> f64 {
    let (dx, dy) = (qx.abs() - hx, qy.abs() - hy);
    dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0)
}

fn segment_distance(px: f64, py: f64, ax: f64, ay: f64, bx: f64, by: f64) -> f64 {
    let (ex, ey) = (bx - ax, by - ay);
    let (wx, wy) = (px - ax, py - ay);
    let length = ex * ex + ey * ey;
    let h = if length > 0.0 { ((wx * ex + wy * ey) / length).clamp(0.0, 1.0) } else { 0.0 };
    (wx - ex * h).hypot(wy - ey * h)
}

/// The union of masks at `u, v` (`effects_engine.masks_alpha`): 1 with none.
pub fn masks_alpha(masks: &[Mask], u: f64, v: f64, aspect: f64) -> f64 {
    if masks.is_empty() {
        return 1.0;
    }
    1.0 - masks.iter().fold(1.0, |keep, m| keep * (1.0 - m.coverage(u, v, aspect)))
}

/// The crop's alpha at `u, v` (`effects_engine.crop_alpha`): edges (left, right, top, bottom) as
/// fractions of the picture, feather as a fraction of its height.
pub fn crop_alpha([left, right, top, bottom]: [f64; 4], feather: f64, u: f64, v: f64, aspect: f64) -> f64 {
    let d = ((u - left) * aspect).min((1.0 - right - u) * aspect).min(v - top).min(1.0 - bottom - v);
    if feather > 0.0 {
        (d / feather).clamp(0.0, 1.0)
    } else if d >= 0.0 {
        1.0
    } else {
        0.0
    }
}

/// The chroma key at one frame (`effects_engine.key_params`): the key colour's Cb and Cr as 8-bit
/// video-range codes / 255 under the source's matrix, its direction from neutral, and the
/// controls in the reference's units.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Key {
    pub cb: f64,
    pub cr: f64,
    pub dx: f64,
    pub dy: f64,
    /// 0..0.4.
    pub similarity: f64,
    /// 0..0.4.
    pub smoothness: f64,
    /// 0..1.
    pub spill: f64,
    /// 0..0.9.
    pub choke: f64,
    /// 0..1.
    pub feather: f64,
    pub invert: bool,
    /// The source matrix's Kr and Kb (an R'G'B' source is converted to Cb/Cr with them).
    pub kr: f64,
    pub kb: f64,
}

/// Cb/Cr neutral (128 / 255).
pub const NEUTRAL: f64 = 128.0 / 255.0;

/// The reference's three key matrices (`effects_engine.KR_KB`).
pub fn key_matrix(name: &str) -> (f64, f64) {
    match name {
        "bt601" => (0.299, 0.114),
        "bt2020" => (0.2627, 0.0593),
        _ => (0.2126, 0.0722),
    }
}

impl Key {
    /// A key of colour `rgb` (sRGB code values) under a matrix with `kr`, `kb`; controls in the
    /// project's percent (similarity, smoothness, spill, choke, feather: 0..100).
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        rgb: [u8; 3],
        (kr, kb): (f64, f64),
        similarity: f64,
        smoothness: f64,
        spill: f64,
        choke: f64,
        feather: f64,
        invert: bool,
    ) -> Key {
        let [r, g, b] = rgb.map(|c| c as f64 / 255.0);
        let y = kr * r + (1.0 - kr - kb) * g + kb * b;
        let cb = (128.0 + 224.0 * (b - y) / (2.0 * (1.0 - kb))) / 255.0;
        let cr = (128.0 + 224.0 * (r - y) / (2.0 * (1.0 - kr))) / 255.0;
        let (dx, dy) = (cb - NEUTRAL, cr - NEUTRAL);
        let length = dx.hypot(dy);
        let (dx, dy) = if length > 1e-9 { (dx / length, dy / length) } else { (0.0, 0.0) };
        Key {
            cb,
            cr,
            dx,
            dy,
            similarity: similarity / 100.0 * 0.4,
            smoothness: smoothness / 100.0 * 0.4,
            spill: spill / 100.0,
            choke: choke / 100.0 * 0.9,
            feather: feather / 100.0,
            invert,
            kr,
            kb,
        }
    }

    /// The matte (1 kept, 0 keyed) at chroma `cb, cr` (codes / 255; `effects_engine.key_alpha`).
    pub fn alpha(&self, cb: f64, cr: f64) -> f64 {
        let d = (cb - self.cb).hypot(cr - self.cr);
        let mut a = if self.smoothness > 0.0 {
            ((d - self.similarity) / self.smoothness).clamp(0.0, 1.0)
        } else if d > self.similarity {
            1.0
        } else {
            0.0
        };
        a = ((a - self.choke) / (1.0 - self.choke)).clamp(0.0, 1.0);
        a += self.feather * (a * a * (3.0 - 2.0 * a) - a);
        if self.invert { 1.0 - a } else { a }
    }

    /// Chroma with the key colour's direction pulled toward neutral (`effects_engine.despill`).
    pub fn despill(&self, cb: f64, cr: f64) -> (f64, f64) {
        let (mut x, mut y) = (cb - NEUTRAL, cr - NEUTRAL);
        let p = x * self.dx + y * self.dy;
        if p > 0.0 {
            x -= self.dx * p * self.spill;
            y -= self.dy * p * self.spill;
        }
        (NEUTRAL + x, NEUTRAL + y)
    }
}

/// A stabilised layer at one frame: `inner` maps the stabilised picture's pixels (the frame's
/// own size, centres at +0.5) to the source's.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stabilised {
    pub inner: Affine,
}

/// A layer's effects at one frame. `Default` is none.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LayerFx {
    /// At most [`MAX_MASKS`] masks, each polygon at most [`MAX_POLYGON_POINTS`] corners.
    pub masks: Vec<Mask>,
    pub key: Option<Key>,
    pub stabilised: Option<Stabilised>,
    /// The key on brightness ([`crate::looks`]), beside the one on colour.
    pub luma: Option<crate::looks::LumaKey>,
    /// The lens correction ([`crate::looks`]).
    pub lens: Option<crate::looks::Lens>,
    /// Draw the layer's alpha as opaque grey (the monitor's matte view).
    pub matte_view: bool,
}

impl LayerFx {
    pub fn is_empty(&self) -> bool {
        *self == LayerFx::default()
    }
}

/// What an adjustment layer's window holds (frame coordinates): the crop and the masks
/// (`effects_engine.adjustment_alpha`), and how a target pixel maps onto the sequence frame.
#[derive(Clone, Debug, PartialEq)]
pub struct AdjustWindow {
    /// Crop edges as fractions of the frame, and feather (fraction of its height).
    pub crop: Option<[f64; 5]>,
    pub masks: Vec<Mask>,
    /// Target pixel → sequence frame pixel (the inverse of the monitor's fit; identity for an
    /// export).
    pub to_frame: Affine,
    /// The sequence frame's size in pixels.
    pub frame: (u32, u32),
}

/// The mask and key uniforms, appended to a layer's or an adjustment pass's parameters.
#[repr(C)]
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub(crate) struct FxParams {
    /// Picture aspect (width / height), mask count, flags (1 key on Y'CbCr, 3 key on R'G'B';
    /// 4 an adjustment window's crop), the window crop's feather.
    pub head: [f32; 4],
    /// Key: cb, cr, dx, dy.
    pub key0: [f32; 4],
    /// Key: similarity, smoothness, spill, choke.
    pub key1: [f32; 4],
    /// Key: feather, invert, Kr, Kb.
    pub key2: [f32; 4],
    /// Stabilised picture → source: x = stab0 · (x, y, 1), y = stab1 · (x, y, 1).
    pub stab0: [f32; 4],
    pub stab1: [f32; 4],
    /// An adjustment window's crop: left, right, top, bottom (fractions of the frame).
    pub crop: [f32; 4],
    /// [`crate::looks::Lens`] and [`crate::looks::LumaKey`].
    pub lens: [f32; 4],
    pub luma: [f32; 4],
    /// Per mask: (x, y, w, h), (angle, feather, expansion, opacity), (shape, invert, points, first).
    pub masks: [[f32; 4]; 3 * MAX_MASKS],
    /// Polygon corners, two per entry.
    pub poly: [[f32; 4]; MAX_MASKS * MAX_POLYGON_POINTS / 2],
}

impl Default for FxParams {
    fn default() -> Self {
        bytemuck::Zeroable::zeroed()
    }
}

/// Puts masks (at most [`MAX_MASKS`]) in a uniform block's `masks` and `poly`, as `fx_mask` reads
/// them, and gives how many.
pub(crate) fn write_masks<'a>(
    block: &mut [[f32; 4]; 3 * MAX_MASKS],
    poly: &mut [[f32; 4]; MAX_MASKS * MAX_POLYGON_POINTS / 2],
    masks: impl IntoIterator<Item = &'a Mask>,
    maps: &[&crate::maps::Coverage],
) -> usize {
    let mut next = 0usize;
    let mut count = 0;
    for (i, m) in masks.into_iter().take(MAX_MASKS).enumerate() {
        let (shape, points) = match &m.shape {
            MaskShape::Rectangle => (0.0, &[][..]),
            MaskShape::Ellipse => (1.0, &[][..]),
            MaskShape::Polygon(p) => (2.0, &p[..p.len().min(MAX_POLYGON_POINTS)]),
            MaskShape::Map(map) => {
                let there = map.as_ref().and_then(|m| Some((m, maps.iter().position(|n| std::ptr::eq(*n, &**m))?)));
                let (w, h, n) = there.map_or((1, 1, 0), |(m, n)| (m.width, m.height, n));
                let opacity = if there.is_some() { m.opacity as f32 } else { 0.0 };
                block[3 * i] = [w as f32, h as f32, 0.0, 0.0];
                block[3 * i + 1] = [0.0, 0.0, 0.0, opacity];
                block[3 * i + 2] = [3.0, if m.invert { 1.0 } else { 0.0 }, 0.0, n as f32];
                count = i + 1;
                continue;
            }
        };
        block[3 * i] = [m.x as f32, m.y as f32, m.w.max(0.0) as f32, m.h.max(0.0) as f32];
        block[3 * i + 1] = [m.angle as f32, m.feather as f32, m.expansion as f32, m.opacity as f32];
        block[3 * i + 2] = [shape, if m.invert { 1.0 } else { 0.0 }, points.len() as f32, next as f32];
        for p in points {
            let slot = &mut poly[next / 2];
            let o = (next % 2) * 2;
            slot[o] = p[0] as f32;
            slot[o + 1] = p[1] as f32;
            next += 1;
        }
        count = i + 1;
    }
    count
}

impl FxParams {
    pub(crate) fn masks(&mut self, masks: &[Mask], maps: &[&crate::maps::Coverage], aspect: f64) {
        self.head[0] = aspect as f32;
        self.head[1] = write_masks(&mut self.masks, &mut self.poly, masks, maps) as f32;
    }

    pub(crate) fn key(&mut self, k: &Key, rgb_source: bool) {
        self.head[2] = if rgb_source { 3.0 } else { 1.0 };
        self.key0 = [k.cb as f32, k.cr as f32, k.dx as f32, k.dy as f32];
        self.key1 = [k.similarity as f32, k.smoothness as f32, k.spill as f32, k.choke as f32];
        self.key2 = [k.feather as f32, if k.invert { 1.0 } else { 0.0 }, k.kr as f32, k.kb as f32];
    }

    pub(crate) fn stabilised(&mut self, s: &Stabilised) {
        let a = &s.inner;
        self.stab0 = [a.a as f32, a.b as f32, a.c as f32, 0.0];
        self.stab1 = [a.d as f32, a.e as f32, a.f as f32, 0.0];
    }
}

/// The WGSL struct of [`FxParams`] (its fields in a struct `F`).
pub(crate) const FX_STRUCT: &str = r#"
struct F {
    head: vec4<f32>,
    key0: vec4<f32>,
    key1: vec4<f32>,
    key2: vec4<f32>,
    stab0: vec4<f32>,
    stab1: vec4<f32>,
    crop: vec4<f32>,
    lens: vec4<f32>,
    luma: vec4<f32>,
    masks: array<vec4<f32>, 24>,
    poly: array<vec4<f32>, 64>,
}
"#;

/// The mask and key functions, reading the parameters at `params` (`l.fx` in a layer's pass,
/// `adj.fx` in an adjustment pass). Fields are read in place: a function returning the whole
/// block by value made a masked layer take seconds per frame on Intel's driver.
/// `maps`: a mask can be one of [`crate::maps`] (whose functions the shader has then).
pub(crate) fn fx_fns(params: &str, maps: bool) -> String {
    [SHAPE_FNS, &mask_fn(maps), FX_FNS].concat().replace("fx().", &format!("{params}."))
}

/// The functions of one mask over another block with `masks` and `poly`, at `block`, named
/// `<block>_mask`; `shapes`: with the distances they use, for a shader without [`fx_fns`].
pub(crate) fn mask_fns(block: &str, shapes: bool, maps: bool) -> String {
    let own = mask_fn(maps).replace("fx().", &format!("{block}.")).replace("fx_mask", &format!("{block}_mask"));
    let own = own.replace("fx_point", &format!("{block}_point"));
    if shapes { [SHAPE_FNS, &own].concat() } else { own }
}

fn mask_fn(maps: bool) -> String {
    MASK_FNS.replace("    MAP\n", if maps { crate::maps::BRANCH } else { "" })
}

const SHAPE_FNS: &str = r#"
fn fx_box(q: vec2<f32>, h: vec2<f32>) -> f32 {
    let d = abs(q) - h;
    return length(max(d, vec2<f32>(0.0))) + min(max(d.x, d.y), 0.0);
}
fn fx_seg(p: vec2<f32>, a: vec2<f32>, b: vec2<f32>) -> f32 {
    let e = b - a;
    let w = p - a;
    let len = dot(e, e);
    var h = 0.0;
    if (len > 0.0) { h = clamp(dot(w, e) / len, 0.0, 1.0); }
    return length(w - e * h);
}
"#;

const MASK_FNS: &str = r#"fn fx_point(k: i32) -> vec2<f32> {
    let v = fx().poly[k / 2];
    return select(v.xy, v.zw, (k % 2) == 1);
}
fn fx_mask(i: i32, uv: vec2<f32>, aspect: f32) -> f32 {
    let A = fx().masks[3 * i];
    let B = fx().masks[3 * i + 1];
    let C = fx().masks[3 * i + 2];
    MAP
    let p = vec2<f32>((uv.x - A.x) * aspect, uv.y - A.y);
    let c = cos(B.x);
    let s = sin(B.x);
    let q = vec2<f32>(c * p.x + s * p.y, -s * p.x + c * p.y);
    var d = 0.0;
    if (C.x < 0.5) {
        d = fx_box(q, vec2<f32>(A.z / 2.0 * aspect, A.w / 2.0));
    } else if (C.x < 1.5) {
        let h = max(vec2<f32>(A.z / 2.0 * aspect, A.w / 2.0), vec2<f32>(1e-6));
        d = (length(q / h) - 1.0) * min(h.x, h.y);
    } else {
        let n = i32(C.z);
        let first = i32(C.w);
        let scale = vec2<f32>(A.z * aspect, A.w);
        d = 1e9;
        var inside = false;
        for (var j = 0; j < n; j = j + 1) {
            let a = fx_point(first + j) * scale;
            let b = fx_point(first + (j + 1) % n) * scale;
            d = min(d, fx_seg(q, a, b));
            if ((a.y > q.y) != (b.y > q.y) && q.x < (b.x - a.x) * (q.y - a.y) / (b.y - a.y) + a.x) {
                inside = !inside;
            }
        }
        if (inside) { d = -d; }
    }
    d = d - B.z;
    var cov = select(0.0, 1.0, d <= 0.0);
    if (B.y > 0.0) { cov = clamp(0.5 - d / B.y, 0.0, 1.0); }
    if (C.y > 0.5) { cov = 1.0 - cov; }
    return cov * B.w;
}
"#;

const FX_FNS: &str = r#"fn fx_masks(uv: vec2<f32>) -> f32 {
    let n = i32(fx().head.y);
    if (n == 0) { return 1.0; }
    var keep = 1.0;
    for (var i = 0; i < n; i = i + 1) {
        keep = keep * (1.0 - fx_mask(i, uv, fx().head.x));
    }
    return 1.0 - keep;
}
// The key on chroma (codes / 255, video range): (matte, despilled cb, despilled cr).
fn fx_key(cbcr: vec2<f32>) -> vec3<f32> {
    let k0 = fx().key0;
    let k1 = fx().key1;
    let k2 = fx().key2;
    let d = length(cbcr - k0.xy);
    var a = select(0.0, 1.0, d > k1.x);
    if (k1.y > 0.0) { a = clamp((d - k1.x) / k1.y, 0.0, 1.0); }
    a = clamp((a - k1.w) / (1.0 - k1.w), 0.0, 1.0);
    a = a + k2.x * (a * a * (3.0 - 2.0 * a) - a);
    if (k2.y > 0.5) { a = 1.0 - a; }
    var x = cbcr - vec2<f32>(128.0 / 255.0);
    let p = dot(x, k0.zw);
    if (p > 0.0) { x = x - k0.zw * p * k1.z; }
    return vec3<f32>(a, vec2<f32>(128.0 / 255.0) + x);
}
// R'G'B' keyed through Cb/Cr under the key's matrix: (rgb with despilled chroma, matte).
fn fx_key_rgb(rgb: vec3<f32>) -> vec4<f32> {
    let kr = fx().key2.z;
    let kb = fx().key2.w;
    let kg = 1.0 - kr - kb;
    let y = kr * rgb.r + kg * rgb.g + kb * rgb.b;
    let c = vec2<f32>((rgb.b - y) / (2.0 * (1.0 - kb)), (rgb.r - y) / (2.0 * (1.0 - kr)));
    let k = fx_key(vec2<f32>(128.0 / 255.0) + c * (224.0 / 255.0));
    let d = (k.yz - vec2<f32>(128.0 / 255.0)) * (255.0 / 224.0);
    let r = y + 2.0 * (1.0 - kr) * d.y;
    let b = y + 2.0 * (1.0 - kb) * d.x;
    return vec4<f32>(r, (y - kr * r - kb * b) / kg, b, k.x);
}
"#;

#[cfg(test)]
mod tests {
    use super::*;

    fn ellipse() -> Mask {
        Mask {
            shape: MaskShape::Ellipse,
            x: 0.5,
            y: 0.5,
            w: 0.4,
            h: 0.5,
            angle: 0.0,
            feather: 0.0,
            expansion: 0.0,
            opacity: 1.0,
            invert: false,
        }
    }

    #[test]
    fn masks_follow_the_reference() {
        // test_effects.test_crop_masks_and_a_masked_adjustment_clip's ellipse on 160x96.
        let aspect = 160.0 / 96.0;
        let m = ellipse();
        assert_eq!(m.coverage(80.5 / 160.0, 48.5 / 96.0, aspect), 1.0);
        assert_eq!(m.coverage(40.5 / 160.0, 48.5 / 96.0, aspect), 0.0);
        let tri = Mask {
            shape: MaskShape::Polygon(vec![[-0.5, -0.5], [-0.2, -0.5], [-0.5, -0.2]]),
            w: 1.0,
            h: 1.0,
            ..ellipse()
        };
        assert_eq!(tri.coverage(6.5 / 160.0, 6.5 / 96.0, aspect), 1.0);
        assert_eq!(masks_alpha(&[m.clone(), tri], 6.5 / 160.0, 6.5 / 96.0, aspect), 1.0);
        let inv = Mask { invert: true, ..m.clone() };
        assert_eq!(inv.coverage(0.5, 0.5, aspect), 0.0);
        // A feather is half inside, half outside the edge.
        let soft = Mask { feather: 0.1, ..m };
        let edge = 0.5 + 0.2; // right edge of the ellipse, in u
        assert!((soft.coverage(edge, 0.5, aspect) - 0.5).abs() < 1e-9);
    }

    #[test]
    fn key_follows_the_reference() {
        // effects_engine.key_params({'color': '#20c040', similarity 4, smoothness 40}, 'bt709').
        let k = Key::new([0x20, 0xc0, 0x40], key_matrix("bt709"), 4.0, 40.0, 50.0, 0.0, 0.0, false);
        assert!((k.alpha(k.cb, k.cr)).abs() < 1e-12);
        assert!((k.alpha(NEUTRAL, NEUTRAL) - 1.0).abs() < 1e-12);
        let (cb, cr) = k.despill(k.cb, k.cr);
        assert!(((cb - NEUTRAL).hypot(cr - NEUTRAL) - (k.cb - NEUTRAL).hypot(k.cr - NEUTRAL) * 0.5).abs() < 1e-9);
        let choke = Key { choke: 0.3 * 0.9, ..k };
        let d = 0.1;
        assert!(choke.alpha(k.cb + d, k.cr) < k.alpha(k.cb + d, k.cr));
    }
}
