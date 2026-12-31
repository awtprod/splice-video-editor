//! Per-layer colour: the node chain a layer's pixels pass through between being read and being
//! blended, and blend modes.
//!
//! **Where it runs.** Inside each layer's own draw, per output pixel, after the source has been
//! converted to R'G'B' and brought into the **working signal**: Rec. 709 R'G'B' in the target's
//! primaries, encoded with the curve the compositor's signal blending uses (the reference's
//! working space, `color-grade.js`). For SDR BT.709 sources that is the decoded R'G'B' itself.
//! For PQ and HLG sources on an SDR timeline it is the reference's tone map
//! ([`ToneMap`]: linear light with 203 cd/m² at 1.0, BT.709 primaries, FFmpeg's Möbius curve on
//! the largest component, BT.1886-encoded).
//!
//! **The chain**, in the reference's order (`color-grade.js` `evaluate`, `color_grade.py`
//! `_static_chain`):
//!
//! ```text
//! [HDR pre-tone-map primaries] → tone map →            (HDR sources on SDR timelines only)
//! input LUT → [tone, vibrance] → pre (1D) → saturation (3×3) → post (1D ×3) →
//! hue vs saturation (3D) → [the other hue curves] → secondary corrections ([`crate::secondary`]) → look LUT (mixed by its intensity) → clamp to 0..1
//! ```
//!
//! What is in brackets is Splice's own ([`crate::tone`], [`crate::hue_curves`]): formulas that cut
//! nothing, and in the shader of those layers only that have them ([`ColourChain::has_more`]).
//!
//! With grade keyframes the chain runs twice, once with each neighbouring keyframe's tables, and
//! the two results are mixed by the (eased) weight the engine passes per frame, as the reference
//! mixes the two graded pictures.
//!
//! **Tables, not formulas.** Each stage is the reference's own table (4,096-entry 1D tables read
//! with linear interpolation, 3D lattices read trilinearly, as FFmpeg's `lut1d` and `lut3d` read
//! them), built on the CPU by the caller (`splice-engine`) and read here from storage buffers in
//! f32. Nothing rounds to 8 or 10 bits.
//!
//! **Slots for effects.** [`ColourChain`] is the per-layer node list; the effects slice adds its
//! nodes (keys, masks) between the clamp and the gain, where `effects_engine.fit_effects` puts
//! them relative to the grade in the reference.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use crate::secondary::{Params, Secondaries};
use crate::{Gpu, HueCurves, Result, Tone};

/// Entries of each 1D grade table (`color-grade.js` `TABLE`).
pub const TABLE: usize = 4096;
/// Lattice points per axis of the hue-vs-saturation table.
pub const HUE_SAT_SIZE: u32 = 33;

/// A LUT as the compositor reads it.
#[derive(Clone, Debug, PartialEq)]
pub struct Lut {
    /// `Lattice`: `size³` RGB samples, red fastest (`.cube` order), read trilinearly.
    /// `Curve`: three `size`-entry curves (RGB interleaved), read with linear interpolation.
    pub kind: LutKind,
    pub size: u32,
    pub data: Vec<f32>,
    /// The input range mapped onto the table (`DOMAIN_MIN` / `DOMAIN_MAX`).
    pub domain_min: [f32; 3],
    pub domain_max: [f32; 3],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LutKind {
    Lattice,
    Curve,
}

impl Lut {
    /// A content hash (cache identity on the GPU).
    pub fn fingerprint(&self) -> u64 {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        self.kind.hash(&mut h);
        self.size.hash(&mut h);
        for v in self.domain_min.iter().chain(&self.domain_max).chain(&self.data) {
            v.to_bits().hash(&mut h);
        }
        h.finish()
    }

    /// Checks the shape (sizes as the reference allows: 2–65 per axis, 2–65,536 entries).
    pub fn valid(&self) -> bool {
        let n = self.size as usize;
        let shape = match self.kind {
            LutKind::Lattice => (2..=65).contains(&n) && self.data.len() == n * n * n * 3,
            LutKind::Curve => (2..=65536).contains(&n) && self.data.len() == n * 3,
        };
        shape && (0..3).all(|c| self.domain_min[c] < self.domain_max[c]) && self.data.iter().all(|v| v.is_finite())
    }
}

/// The reference's grade at one set of control values, as tables (`color-grade.js` `tables`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GradeTables {
    /// Tone and vibrance, before all the rest: nothing is cut yet.
    pub tone: Option<Tone>,
    /// Brightness and contrast about the pivot ([`TABLE`] entries, all channels).
    pub pre: Option<Vec<f32>>,
    /// Saturation about Rec. 709 luma (rows).
    pub matrix: Option<[[f32; 3]; 3]>,
    /// Exposure, white balance, wheels and curves, per channel ([`TABLE`] entries each).
    pub post: Option<[Vec<f32>; 3]>,
    /// Hue vs saturation: a [`HUE_SAT_SIZE`]³ lattice.
    pub hue_sat: Option<Vec<f32>>,
    /// The other curves of hue, brightness and saturation.
    pub hue_curves: Option<HueCurves>,
}

impl GradeTables {
    pub fn is_identity(&self) -> bool {
        self.tone.is_none()
            && self.pre.is_none()
            && self.matrix.is_none()
            && self.post.is_none()
            && self.hue_sat.is_none()
            && self.hue_curves.is_none()
    }
}

/// The reference's primary grade of an HDR source before its tone map (`render_movie.py`
/// `_hdr_grade` with an SDR delivery): brightness and contrast (about 0.5) and saturation on
/// the BT.1886-encoded light, then exposure and white balance as gains in linear light. Values
/// are not clamped.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HdrPrimaries {
    /// `slope · v + offset` on the encoded light (`None`: brightness and contrast neutral).
    pub slope_offset: Option<[f32; 2]>,
    /// Saturation matrix rows (`None`: neutral).
    pub saturation: Option<[[f32; 3]; 3]>,
    /// Linear gains per channel.
    pub gains: [f32; 3],
    /// Tone and vibrance, on the light's 2.4-encoded value.
    pub tone: Option<Tone>,
}

impl HdrPrimaries {
    /// Changes nothing (one side of a pair of grade keyframes may be neutral).
    pub const NEUTRAL: HdrPrimaries =
        HdrPrimaries { slope_offset: None, saturation: None, gains: [1.0; 3], tone: None };
}

/// The colour wheels in an HDR program: the formula of the SDR wheels on the light's 2.4-encoded
/// value (reference white at 1), without its clamps, so highlights over white are turned with
/// the rest instead of cut. Up to white it gives what the SDR wheels give.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HdrWheels {
    pub lift: [f32; 3],
    /// The exponent (`2^-gamma`).
    pub power: [f32; 3],
    pub gain: [f32; 3],
    pub offset: [f32; 3],
}

impl HdrWheels {
    /// One pixel of light, on the CPU (tests).
    pub fn apply(&self, lin: [f32; 3]) -> [f32; 3] {
        [0, 1, 2].map(|c| {
            let e = lin[c].max(0.0).powf(1.0 / 2.4) + self.offset[c];
            let v = self.gain[c] * (e + self.lift[c] * (1.0 - e));
            v.max(0.0).powf(self.power[c]).powf(2.4)
        })
    }
}

/// The HDR-to-SDR conversion of the reference (`media_proxy.py` `HDR_TO_REC709`): PQ or HLG to
/// linear light with `ref_white` cd/m² at 1.0, BT.709 primaries, FFmpeg's `tonemap=mobius` with
/// `param` and `peak` on the largest component, and the BT.1886 inverse EOTF.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ToneMap {
    pub ref_white: f32,
    pub param: f32,
    pub peak: f32,
}

impl Default for ToneMap {
    /// The reference's: 203 cd/m² reference white, Möbius 0.78, peak 1000 cd/m² (4.926108).
    fn default() -> Self {
        ToneMap { ref_white: 203.0, param: 0.78, peak: 4.926108 }
    }
}

/// A layer's colour nodes. Build once per distinct grade (the engine caches them) and share.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ColourChain {
    /// HDR sources: primaries before the tone map.
    pub hdr: Option<HdrPrimaries>,
    /// Grade keyframes of a source graded in light (a camera's log, or any in an HDR program; of
    /// another HDR source the tone's):
    /// the primaries of the next keyframe, mixed in light by [`LayerColour::mix`]. Needs `hdr`.
    pub hdr_next: Option<HdrPrimaries>,
    /// HDR programs: the colour wheels.
    pub wheels: Option<HdrWheels>,
    /// A technical input LUT at full strength (`media.inputLut`).
    pub input: Option<Arc<Lut>>,
    /// The grade (keyframe A).
    pub grade: GradeTables,
    /// Grade keyframes: the tables of the next keyframe, mixed by [`LayerColour::mix`].
    pub next: Option<GradeTables>,
    /// The clip has such keyframes, though this frame may not be between two of them: it is drawn
    /// with one shader from its start to its end.
    pub moves: bool,
    /// The clip has tone, vibrance or hue curves at some time, though maybe not at this frame: as
    /// `moves`.
    pub more: bool,
    /// The creative LUT and its intensity, 0–1.
    pub look: Option<(Arc<Lut>, f32)>,
    /// Clamp the result to 0..1 (the reference clamps every graded picture).
    pub clamp: bool,
}

impl ColourChain {
    /// Whether the chain changes anything (an HDR tone map is decided by the source, not here).
    pub fn is_identity(&self) -> bool {
        self.hdr.is_none()
            && self.wheels.is_none()
            && self.input.is_none()
            && self.grade.is_identity()
            && self.next.as_ref().is_none_or(GradeTables::is_identity)
            && self.look.is_none()
            && !self.clamp
    }

    /// Whether it needs the stages of [`crate::tone`] and [`crate::hue_curves`] in its shader.
    pub fn has_more(&self) -> bool {
        let tables = |t: &GradeTables| t.tone.is_some() || t.hue_curves.is_some();
        let light = |p: &Option<HdrPrimaries>| p.is_some_and(|p| p.tone.is_some());
        self.more
            || tables(&self.grade)
            || self.next.as_ref().is_some_and(tables)
            || light(&self.hdr)
            || light(&self.hdr_next)
    }

    /// A content hash of the tables (not the LUTs, which are cached by their own fingerprint).
    pub fn fingerprint(&self) -> u64 {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        let floats = |h: &mut std::collections::hash_map::DefaultHasher, v: &[f32]| {
            v.len().hash(h);
            for x in v {
                x.to_bits().hash(h);
            }
        };
        let tables = |h: &mut std::collections::hash_map::DefaultHasher, t: &GradeTables| {
            if let Some(p) = &t.pre {
                1u8.hash(h);
                floats(h, p);
            }
            if let Some(m) = &t.matrix {
                2u8.hash(h);
                floats(h, &m.concat());
            }
            if let Some(p) = &t.post {
                3u8.hash(h);
                for c in p {
                    floats(h, c);
                }
            }
            if let Some(s) = &t.hue_sat {
                4u8.hash(h);
                floats(h, s);
            }
            if let Some(t) = &t.tone {
                8u8.hash(h);
                floats(h, &t.floats());
            }
            if let Some(c) = &t.hue_curves {
                9u8.hash(h);
                c.tables().iter().for_each(|t| floats(h, t));
            }
            5u8.hash(h);
        };
        tables(&mut h, &self.grade);
        if let Some(n) = &self.next {
            tables(&mut h, n);
        }
        for p in [&self.hdr, &self.hdr_next].into_iter().flatten() {
            6u8.hash(&mut h);
            if let Some(so) = p.slope_offset {
                floats(&mut h, &so);
            }
            if let Some(m) = p.saturation {
                floats(&mut h, &m.concat());
            }
            floats(&mut h, &p.gains);
            if let Some(t) = &p.tone {
                10u8.hash(&mut h);
                floats(&mut h, &t.floats());
            }
        }
        if let Some(w) = &self.wheels {
            7u8.hash(&mut h);
            for v in [w.lift, w.power, w.gain, w.offset] {
                floats(&mut h, &v);
            }
        }
        self.input.as_ref().map(|l| l.fingerprint()).hash(&mut h);
        self.look.as_ref().map(|(l, m)| (l.fingerprint(), m.to_bits())).hash(&mut h);
        self.clamp.hash(&mut h);
        h.finish()
    }

    /// The chain on one working-signal pixel, on the CPU, exactly as the shader computes it
    /// (tests, and a reference for the GPU). `mix` is the weight of [`ColourChain::next`].
    pub fn evaluate(&self, rgb: [f32; 3], mix: f32) -> [f32; 3] {
        let mut w = rgb;
        if let Some(l) = &self.input {
            w = apply_lut(l, 1.0, w);
        }
        let side = |t: &GradeTables| {
            let mut v = apply_tables(t, w);
            if let Some((l, m)) = &self.look {
                v = apply_lut(l, *m, v);
            }
            if self.clamp {
                v = v.map(|x| x.clamp(0.0, 1.0));
            }
            v
        };
        let a = side(&self.grade);
        match &self.next {
            Some(n) if mix > 0.0 => {
                let b = side(n);
                [0, 1, 2].map(|c| a[c] + (b[c] - a[c]) * mix)
            }
            _ => a,
        }
    }
}

/// `color-grade.js` `lookup1D`.
pub fn lookup_1d(table: &[f32], v: f32) -> f32 {
    let n = table.len();
    let p = v.clamp(0.0, 1.0) * (n - 1) as f32;
    let lo = (p as usize).min(n - 2);
    let f = p - lo as f32;
    table[lo] + f * (table[lo + 1] - table[lo])
}

/// `color-grade.js` `trilinear` (lattice `size`³, red fastest).
pub fn trilinear(data: &[f32], size: u32, c: [f32; 3]) -> [f32; 3] {
    let n = size as usize;
    let p = c.map(|v| v.clamp(0.0, 1.0) * (n - 1) as f32);
    let i = p.map(|v| (v as usize).min(n - 2));
    let f = [p[0] - i[0] as f32, p[1] - i[1] as f32, p[2] - i[2] as f32];
    let at = |x: usize, y: usize, z: usize, ch: usize| data[3 * (x + n * y + n * n * z) + ch];
    let lerp = |a: f32, b: f32, t: f32| a + t * (b - a);
    [0, 1, 2].map(|ch| {
        let (x0, y0, z0) = (i[0], i[1], i[2]);
        let c00 = lerp(at(x0, y0, z0, ch), at(x0 + 1, y0, z0, ch), f[0]);
        let c10 = lerp(at(x0, y0 + 1, z0, ch), at(x0 + 1, y0 + 1, z0, ch), f[0]);
        let c01 = lerp(at(x0, y0, z0 + 1, ch), at(x0 + 1, y0, z0 + 1, ch), f[0]);
        let c11 = lerp(at(x0, y0 + 1, z0 + 1, ch), at(x0 + 1, y0 + 1, z0 + 1, ch), f[0]);
        lerp(lerp(c00, c10, f[1]), lerp(c01, c11, f[1]), f[2])
    })
}

/// `color-grade.js` `applyLook`: the domain mapped onto 0..1, the lattice or curve, mixed with
/// the input by `mix` (the input keeps whatever is outside the domain: HDR highlights survive a
/// partial mix).
pub fn apply_lut(l: &Lut, mix: f32, rgb: [f32; 3]) -> [f32; 3] {
    if mix <= 0.0 {
        return rgb;
    }
    let n = [0, 1, 2].map(|c| (rgb[c] - l.domain_min[c]) / (l.domain_max[c] - l.domain_min[c]));
    let out = match l.kind {
        LutKind::Lattice => trilinear(&l.data, l.size, n),
        LutKind::Curve => [0, 1, 2].map(|c| {
            let m = l.size as usize;
            let p = n[c].clamp(0.0, 1.0) * (m - 1) as f32;
            let lo = (p as usize).min(m - 2);
            let f = p - lo as f32;
            let a = l.data[lo * 3 + c];
            a + f * (l.data[(lo + 1) * 3 + c] - a)
        }),
    };
    [0, 1, 2].map(|c| rgb[c] * (1.0 - mix) + out[c] * mix)
}

fn apply_tables(t: &GradeTables, rgb: [f32; 3]) -> [f32; 3] {
    let mut v = t.tone.map_or(rgb, |t| t.apply(rgb));
    if let Some(p) = &t.pre {
        v = v.map(|x| lookup_1d(p, x));
    }
    if let Some(m) = &t.matrix {
        v = [0, 1, 2].map(|r| m[r][0] * v[0] + m[r][1] * v[1] + m[r][2] * v[2]);
    }
    if let Some(p) = &t.post {
        v = [lookup_1d(&p[0], v[0]), lookup_1d(&p[1], v[1]), lookup_1d(&p[2], v[2])];
    }
    if let Some(h) = &t.hue_sat {
        v = trilinear(h, HUE_SAT_SIZE, v);
    }
    if let Some(c) = &t.hue_curves {
        v = c.apply(v);
    }
    v
}

/// FFmpeg's `tonemap=mobius` on one linear pixel (`vf_tonemap.c`, `desat=0`).
pub fn mobius(rgb: [f32; 3], j: f32, peak: f32) -> [f32; 3] {
    let sig = rgb[0].max(rgb[1]).max(rgb[2]).max(1e-6);
    if sig <= j {
        return rgb;
    }
    let a = -j * j * (peak - 1.0) / (j * j - 2.0 * j + peak);
    let b = (j * j - 2.0 * j * peak + peak) / (peak - 1.0).max(1e-6);
    let mapped = (b * b + 2.0 * b * j + j * j) / (b - a) * (sig + a) / (sig + b);
    rgb.map(|v| v * mapped / sig)
}

/// How a layer combines with what is below it (`effects_engine.py` `BLEND_MODES`). Formulas
/// per channel on the blend space's values, `b` the backdrop and `s` the layer; the layer's
/// alpha then mixes the result over the backdrop (W3C compositing: with an opaque backdrop,
/// `b + (B(b, s) − b) · α`, the reference's rule).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum BlendMode {
    #[default]
    Normal,
    Multiply,
    Screen,
    Overlay,
    Add,
    Darken,
    Lighten,
    SoftLight,
    HardLight,
    Difference,
}

impl BlendMode {
    pub const ALL: [BlendMode; 10] = [
        BlendMode::Normal,
        BlendMode::Multiply,
        BlendMode::Screen,
        BlendMode::Overlay,
        BlendMode::Add,
        BlendMode::Darken,
        BlendMode::Lighten,
        BlendMode::SoftLight,
        BlendMode::HardLight,
        BlendMode::Difference,
    ];

    /// The reference's names (`normal`, `multiply`, ..., `softLight`, `hardLight`).
    pub fn parse(name: &str) -> Option<BlendMode> {
        Some(match name {
            "normal" => BlendMode::Normal,
            "multiply" => BlendMode::Multiply,
            "screen" => BlendMode::Screen,
            "overlay" => BlendMode::Overlay,
            "add" => BlendMode::Add,
            "darken" => BlendMode::Darken,
            "lighten" => BlendMode::Lighten,
            "softLight" => BlendMode::SoftLight,
            "hardLight" => BlendMode::HardLight,
            "difference" => BlendMode::Difference,
            _ => return None,
        })
    }

    /// One channel (`effects_engine.blend_channel`).
    pub fn channel(self, b: f32, s: f32) -> f32 {
        match self {
            BlendMode::Normal => s,
            BlendMode::Multiply => b * s,
            BlendMode::Screen => b + s - b * s,
            BlendMode::Overlay => {
                if b <= 0.5 {
                    2.0 * s * b
                } else {
                    1.0 - 2.0 * (1.0 - s) * (1.0 - b)
                }
            }
            BlendMode::Add => (b + s).min(1.0),
            BlendMode::Darken => b.min(s),
            BlendMode::Lighten => b.max(s),
            BlendMode::SoftLight => {
                if s <= 0.5 {
                    b - (1.0 - 2.0 * s) * b * (1.0 - b)
                } else {
                    let d = if b <= 0.25 { ((16.0 * b - 12.0) * b + 4.0) * b } else { b.max(0.0).sqrt() };
                    b + (2.0 * s - 1.0) * (d - b)
                }
            }
            BlendMode::HardLight => {
                if s <= 0.5 {
                    2.0 * s * b
                } else {
                    1.0 - 2.0 * (1.0 - s) * (1.0 - b)
                }
            }
            BlendMode::Difference => (b - s).abs(),
        }
    }

    fn wgsl(self) -> &'static str {
        match self {
            BlendMode::Normal => "return s;",
            BlendMode::Multiply => "return b * s;",
            BlendMode::Screen => "return b + s - b * s;",
            BlendMode::Overlay => {
                "return select(vec3<f32>(1.0) - 2.0 * (vec3<f32>(1.0) - s) * (vec3<f32>(1.0) - b), 2.0 * s * b, b <= vec3<f32>(0.5));"
            }
            BlendMode::Add => "return min(vec3<f32>(1.0), b + s);",
            BlendMode::Darken => "return min(b, s);",
            BlendMode::Lighten => "return max(b, s);",
            BlendMode::SoftLight => {
                "let d = select(sqrt(max(b, vec3<f32>(0.0))), ((16.0 * b - 12.0) * b + 4.0) * b, b <= vec3<f32>(0.25));\n    return select(b + (2.0 * s - 1.0) * (d - b), b - (1.0 - 2.0 * s) * b * (vec3<f32>(1.0) - b), s <= vec3<f32>(0.5));"
            }
            BlendMode::HardLight => {
                "return select(vec3<f32>(1.0) - 2.0 * (vec3<f32>(1.0) - s) * (vec3<f32>(1.0) - b), 2.0 * s * b, s <= vec3<f32>(0.5));"
            }
            BlendMode::Difference => "return abs(b - s);",
        }
    }
}

/// A layer's colour: its chain and, with grade keyframes, the weight of the next keyframe's
/// tables at this frame.
#[derive(Clone, Debug)]
pub struct LayerColour {
    pub chain: Arc<ColourChain>,
    /// 0..1: weight of [`ColourChain::next`].
    pub mix: f32,
    /// Corrections of selected parts of the picture, between the grade and the look LUT.
    pub secondaries: Option<Arc<Secondaries>>,
}

impl LayerColour {
    /// Whether it changes nothing.
    pub fn is_identity(&self) -> bool {
        self.chain.is_identity() && self.secondaries.is_none()
    }
}

// ---- GPU side ----

/// Header layout of a chain's table buffer (f32 indices; integers stored exactly).
mod hdr {
    pub const FLAGS: usize = 0;
    pub const A: usize = 1; // pre, post, hue_sat offsets; matrix at A + 3 .. A + 12
    pub const B: usize = 13;
    pub const INPUT: usize = 25; // kind, size, min xyz, max xyz
    pub const LOOK: usize = 33; // kind, size, min xyz, max xyz, mix
    pub const HDR: usize = 42; // slope, offset, gains xyz, matrix 9, flags
    pub const NEXT: usize = 56; // the next keyframe's, as HDR
    pub const WHEELS: usize = 70; // lift, power, gain, offset: 3 each
    pub const TONE: usize = 82; // the grade's, the next one's, and on light the same two
    pub const HUE: usize = TONE + 4 * crate::tone::FLOATS; // offsets: the grade's, the next one's
    pub const LEN: usize = HUE + 2;
}

const F_PRE_A: u32 = 1;
const F_MAT_A: u32 = 2;
const F_POST_A: u32 = 4;
const F_HS_A: u32 = 8;
const F_NEXT: u32 = 16;
const F_PRE_B: u32 = 32;
const F_MAT_B: u32 = 64;
const F_POST_B: u32 = 128;
const F_HS_B: u32 = 256;
const F_INPUT: u32 = 512;
const F_LOOK: u32 = 1024;
const F_CLAMP: u32 = 2048;
const F_HDR_SO: u32 = 4096;
const F_HDR_SAT: u32 = 8192;
const F_HDR_NEXT: u32 = 16384;
const F_NEXT_SO: u32 = 32768;
const F_NEXT_SAT: u32 = 65536;
const F_WHEELS: u32 = 131072;
/// Tone stages, as [`hdr::TONE`] has them, and hue curves. (The flags are kept in one f32: 2²³ is
/// the last.)
const F_TONE: [u32; 4] = [1 << 18, 1 << 19, 1 << 20, 1 << 21];
const F_HUE: [u32; 2] = [1 << 22, 1 << 23];

/// The f32 contents of a chain's table buffer.
fn table_buffer(chain: &ColourChain) -> Vec<f32> {
    let mut out = vec![0f32; hdr::LEN];
    let mut flags = 0u32;
    let put = |out: &mut Vec<f32>, t: &GradeTables, at: usize, f: [u32; 4]| -> u32 {
        let mut flags = 0;
        if let Some(p) = &t.pre {
            out[at] = out.len() as f32;
            out.extend_from_slice(p);
            flags |= f[0];
        }
        if let Some(m) = &t.matrix {
            for r in 0..3 {
                for c in 0..3 {
                    out[at + 3 + r * 3 + c] = m[r][c];
                }
            }
            flags |= f[1];
        }
        if let Some(p) = &t.post {
            out[at + 1] = out.len() as f32;
            for c in p {
                out.extend_from_slice(c);
            }
            flags |= f[2];
        }
        if let Some(h) = &t.hue_sat {
            out[at + 2] = out.len() as f32;
            out.extend_from_slice(h);
            flags |= f[3];
        }
        flags
    };
    flags |= put(&mut out, &chain.grade, hdr::A, [F_PRE_A, F_MAT_A, F_POST_A, F_HS_A]);
    if let Some(n) = &chain.next {
        flags |= F_NEXT | put(&mut out, n, hdr::B, [F_PRE_B, F_MAT_B, F_POST_B, F_HS_B]);
    }
    let lut = |out: &mut Vec<f32>, l: &Lut, at: usize| {
        out[at] = if l.kind == LutKind::Curve { 1.0 } else { 0.0 };
        out[at + 1] = l.size as f32;
        out[at + 2..at + 5].copy_from_slice(&l.domain_min);
        out[at + 5..at + 8].copy_from_slice(&l.domain_max);
    };
    if let Some(l) = &chain.input {
        lut(&mut out, l, hdr::INPUT);
        flags |= F_INPUT;
    }
    if let Some((l, mix)) = &chain.look {
        lut(&mut out, l, hdr::LOOK);
        out[hdr::LOOK + 8] = *mix;
        flags |= F_LOOK;
    }
    if chain.clamp {
        flags |= F_CLAMP;
    }
    let primaries = |out: &mut Vec<f32>, p: &HdrPrimaries, h: usize, f_so: u32, f_sat: u32| {
        let mut flags = 0;
        if let Some([s, o]) = p.slope_offset {
            out[h] = s;
            out[h + 1] = o;
            flags |= f_so;
        }
        out[h + 2..h + 5].copy_from_slice(&p.gains);
        if let Some(m) = p.saturation {
            for r in 0..3 {
                out[h + 5 + r * 3..h + 8 + r * 3].copy_from_slice(&m[r]);
            }
            flags |= f_sat;
        }
        flags
    };
    flags |= primaries(&mut out, &chain.hdr.unwrap_or(HdrPrimaries::NEUTRAL), hdr::HDR, F_HDR_SO, F_HDR_SAT);
    if let Some(p) = &chain.hdr_next {
        flags |= F_HDR_NEXT | primaries(&mut out, p, hdr::NEXT, F_NEXT_SO, F_NEXT_SAT);
    }
    if let Some(w) = &chain.wheels {
        out[hdr::WHEELS..hdr::WHEELS + 12].copy_from_slice(&[w.lift, w.power, w.gain, w.offset].concat());
        flags |= F_WHEELS;
    }
    let light = [&chain.hdr, &chain.hdr_next].map(|p| p.as_ref().and_then(|p| p.tone));
    let next = chain.next.as_ref();
    for (i, t) in [chain.grade.tone, next.and_then(|n| n.tone), light[0], light[1]].iter().enumerate() {
        let Some(t) = t else { continue };
        let at = hdr::TONE + i * crate::tone::FLOATS;
        out[at..at + crate::tone::FLOATS].copy_from_slice(&t.floats());
        flags |= F_TONE[i];
    }
    for (i, c) in [chain.grade.hue_curves.as_ref(), next.and_then(|n| n.hue_curves.as_ref())].iter().enumerate() {
        let Some(c) = c else { continue };
        out[hdr::HUE + i] = out.len() as f32;
        c.tables().iter().for_each(|t| out.extend_from_slice(t));
        flags |= F_HUE[i];
    }
    out[hdr::FLAGS] = flags as f32;
    out
}

/// WGSL for the chain (bind group 2: `tb` tables, `li` input LUT, `lk` look LUT).
pub(crate) const CHAIN_WGSL: &str = r#"
@group(2) @binding(0) var<storage, read> tb: array<f32>;
@group(2) @binding(1) var<storage, read> li: array<f32>;
@group(2) @binding(2) var<storage, read> lk: array<f32>;

fn hflag(bit: u32) -> bool { return (u32(tb[0]) & bit) != 0u; }
fn t1(off: u32, v: f32) -> f32 {
    let p = clamp(v, 0.0, 1.0) * 4095.0;
    let lo = min(u32(p), 4094u);
    let a = tb[off + lo];
    return a + (p - f32(lo)) * (tb[off + lo + 1u] - a);
}
fn tv(i: u32) -> vec3<f32> { return vec3<f32>(tb[i], tb[i + 1u], tb[i + 2u]); }
fn iv(i: u32) -> vec3<f32> { return vec3<f32>(li[i], li[i + 1u], li[i + 2u]); }
fn kv(i: u32) -> vec3<f32> { return vec3<f32>(lk[i], lk[i + 1u], lk[i + 2u]); }
fn lerp3(a: vec3<f32>, b: vec3<f32>, t: f32) -> vec3<f32> { return a + t * (b - a); }
"#;

/// A trilinear lookup over one storage array (`fetch` reads three floats at an index).
fn trilinear_fn(name: &str, fetch: &str) -> String {
    format!(
        r#"
fn {name}(off: u32, n: u32, c: vec3<f32>) -> vec3<f32> {{
    let p = clamp(c, vec3<f32>(0.0), vec3<f32>(1.0)) * f32(n - 1u);
    let i = min(vec3<u32>(p), vec3<u32>(n - 2u));
    let f = p - vec3<f32>(i);
    let dy = 3u * n;
    let dz = 3u * n * n;
    let o = off + 3u * i.x + dy * i.y + dz * i.z;
    let c00 = lerp3({fetch}(o), {fetch}(o + 3u), f.x);
    let c10 = lerp3({fetch}(o + dy), {fetch}(o + 3u + dy), f.x);
    let c01 = lerp3({fetch}(o + dz), {fetch}(o + 3u + dz), f.x);
    let c11 = lerp3({fetch}(o + dy + dz), {fetch}(o + 3u + dy + dz), f.x);
    return lerp3(lerp3(c00, c10, f.y), lerp3(c01, c11, f.y), f.z);
}}
"#
    )
}

/// A LUT node over one storage array: domain, lattice or curve, mix.
fn lut_fn(name: &str, arr: &str, tri: &str, at: usize) -> String {
    format!(
        r#"
fn {name}(rgb: vec3<f32>, mix_: f32) -> vec3<f32> {{
    let dmin = vec3<f32>(tb[{a2}u], tb[{a3}u], tb[{a4}u]);
    let dmax = vec3<f32>(tb[{a5}u], tb[{a6}u], tb[{a7}u]);
    let n = (rgb - dmin) / (dmax - dmin);
    let size = u32(tb[{a1}u]);
    var out: vec3<f32>;
    if (tb[{a0}u] > 0.5) {{
        let p = clamp(n, vec3<f32>(0.0), vec3<f32>(1.0)) * f32(size - 1u);
        let i = min(vec3<u32>(p), vec3<u32>(size - 2u));
        let f = p - vec3<f32>(i);
        let a = vec3<f32>({arr}[i.x * 3u], {arr}[i.y * 3u + 1u], {arr}[i.z * 3u + 2u]);
        let b = vec3<f32>({arr}[i.x * 3u + 3u], {arr}[i.y * 3u + 4u], {arr}[i.z * 3u + 5u]);
        out = a + f * (b - a);
    }} else {{
        out = {tri}(0u, size, n);
    }}
    return rgb * (1.0 - mix_) + out * mix_;
}}
"#,
        a0 = at,
        a1 = at + 1,
        a2 = at + 2,
        a3 = at + 3,
        a4 = at + 4,
        a5 = at + 5,
        a6 = at + 6,
        a7 = at + 7,
    )
}

/// The WGSL functions of the chain: `colour_chain(w, mix) -> vec3<f32>` on the working signal and
/// `hdr_primaries(lin, mix) -> vec3<f32>` and `hdr_wheels(lin) -> vec3<f32>` on light.
/// `secondaries`: each side of the grade goes through [`crate::secondary`]'s functions. `graded`:
/// the chain is more than nothing. `next`: the grade may be on its way to the next keyframe's. What is
/// not there is left out: Direct3D's compiler needs as long for a function that is never used as
/// for one that is, and the corrections are in each of the two grades. `more`: [`ColourChain::has_more`].
pub(crate) fn chain_wgsl(secondaries: bool, graded: bool, next: bool, more: bool) -> String {
    let (corrected, shown) =
        if secondaries { ("    v = secondaries(v);\n", "    v = sec_show(v);\n") } else { ("", "") };
    let mut s = String::from(CHAIN_WGSL);
    s.push_str(&trilinear_fn("tri_tb", "tv"));
    s.push_str(&trilinear_fn("tri_li", "iv"));
    s.push_str(&trilinear_fn("tri_lk", "kv"));
    s.push_str(&lut_fn("lut_input", "li", "tri_li", hdr::INPUT));
    s.push_str(&lut_fn("lut_look", "lk", "tri_lk", hdr::LOOK));
    if more {
        s.push_str(crate::tone::HUE_FN);
        s.push_str(&crate::tone::wgsl());
        s.push_str(&crate::hue_curves::wgsl());
    }
    let toned = |i: usize, v: &str| match more {
        true => {
            format!("    if (hflag({}u)) {{ {v} = tone({v}, {}u); }}\n", F_TONE[i], hdr::TONE + i * crate::tone::FLOATS)
        }
        false => String::new(),
    };
    let side = |name: &str, at: usize, f: [u32; 4]| {
        let next = usize::from(at == hdr::B);
        let toned = toned(next, "v");
        let curved = match more {
            true => {
                format!("    if (hflag({}u)) {{ v = hue_curves(v, u32(tb[{}u])); }}\n", F_HUE[next], hdr::HUE + next)
            }
            false => String::new(),
        };
        format!(
            r#"
fn {name}(rgb: vec3<f32>) -> vec3<f32> {{
    var v = rgb;
{toned}    if (hflag({pre}u)) {{
        let o = u32(tb[{a0}u]);
        v = vec3<f32>(t1(o, v.r), t1(o, v.g), t1(o, v.b));
    }}
    if (hflag({mat}u)) {{
        v = vec3<f32>(
            tb[{m0}u] * v.r + tb[{m1}u] * v.g + tb[{m2}u] * v.b,
            tb[{m3}u] * v.r + tb[{m4}u] * v.g + tb[{m5}u] * v.b,
            tb[{m6}u] * v.r + tb[{m7}u] * v.g + tb[{m8}u] * v.b);
    }}
    if (hflag({post}u)) {{
        let o = u32(tb[{a1}u]);
        v = vec3<f32>(t1(o, v.r), t1(o + 4096u, v.g), t1(o + 8192u, v.b));
    }}
    if (hflag({hs}u)) {{
        v = tri_tb(u32(tb[{a2}u]), 33u, v);
    }}
{curved}{corrected}    if (hflag({look}u)) {{ v = lut_look(v, tb[{lm}u]); }}
    if (hflag({clamp}u)) {{ v = clamp(v, vec3<f32>(0.0), vec3<f32>(1.0)); }}
{shown}    return v;
}}
"#,
            pre = f[0],
            mat = f[1],
            post = f[2],
            hs = f[3],
            look = F_LOOK,
            clamp = F_CLAMP,
            lm = hdr::LOOK + 8,
            a0 = at,
            a1 = at + 1,
            a2 = at + 2,
            m0 = at + 3,
            m1 = at + 4,
            m2 = at + 5,
            m3 = at + 6,
            m4 = at + 7,
            m5 = at + 8,
            m6 = at + 9,
            m7 = at + 10,
            m8 = at + 11,
        )
    };
    if !graded {
        let _ = write!(
            s,
            "fn colour_chain(rgb: vec3<f32>, mix_: f32) -> vec3<f32> {{\n    var v = rgb;\n{corrected}{shown}    return v;\n}}\n"
        );
    } else {
        s.push_str(&side("grade_a", hdr::A, [F_PRE_A, F_MAT_A, F_POST_A, F_HS_A]));
        let mut between = String::new();
        if next {
            s.push_str(&side("grade_b", hdr::B, [F_PRE_B, F_MAT_B, F_POST_B, F_HS_B]));
            let _ = write!(
                between,
                "    if (hflag({F_NEXT}u) && mix_ > 0.0) {{\n        let b = grade_b(w);\n        return a + (b - a) * mix_;\n    }}\n"
            );
        }
        let _ = write!(
            s,
            r#"
fn colour_chain(rgb: vec3<f32>, mix_: f32) -> vec3<f32> {{
    var w = rgb;
    if (hflag({F_INPUT}u)) {{ w = lut_input(w, 1.0); }}
    let a = grade_a(w);
{between}    return a;
}}
"#
        );
    }
    let light = |name: &str, h: usize, so: u32, sat: u32| {
        // (Colours outside Rec. 709 are below zero in its light: they stay so.)
        let next = usize::from(h == hdr::NEXT);
        let toned = match more {
            true => format!(
                "    if (hflag({}u)) {{\n        var e = sign(lin) * pow(abs(lin), vec3<f32>(1.0 / 2.4));\n    {}        lin = sign(e) * pow(abs(e), vec3<f32>(2.4));\n    }}\n",
                F_TONE[2 + next],
                toned(2 + next, "e"),
            ),
            false => String::new(),
        };
        format!(
            r#"
fn {name}(lin_in: vec3<f32>) -> vec3<f32> {{
    var lin = lin_in;
    let so = hflag({so}u);
    let sat = hflag({sat}u);
    if (so || sat) {{
        var g = pow(max(lin, vec3<f32>(0.0)), vec3<f32>(1.0 / 2.4));
        if (so) {{ g = g * tb[{h0}u] + vec3<f32>(tb[{h1}u]); }}
        if (sat) {{
            g = vec3<f32>(
                tb[{s0}u] * g.r + tb[{s1}u] * g.g + tb[{s2}u] * g.b,
                tb[{s3}u] * g.r + tb[{s4}u] * g.g + tb[{s5}u] * g.b,
                tb[{s6}u] * g.r + tb[{s7}u] * g.g + tb[{s8}u] * g.b);
        }}
        lin = pow(max(g, vec3<f32>(0.0)), vec3<f32>(2.4));
    }}
    lin = lin * vec3<f32>(tb[{g0}u], tb[{g1}u], tb[{g2}u]);
{toned}    return lin;
}}
"#,
            h0 = h,
            h1 = h + 1,
            g0 = h + 2,
            g1 = h + 3,
            g2 = h + 4,
            s0 = h + 5,
            s1 = h + 6,
            s2 = h + 7,
            s3 = h + 8,
            s4 = h + 9,
            s5 = h + 10,
            s6 = h + 11,
            s7 = h + 12,
            s8 = h + 13,
        )
    };
    s.push_str(&light("hdr_a", hdr::HDR, F_HDR_SO, F_HDR_SAT));
    s.push_str(&light("hdr_b", hdr::NEXT, F_NEXT_SO, F_NEXT_SAT));
    let w = hdr::WHEELS;
    let _ = write!(
        s,
        r#"
fn hdr_primaries(lin: vec3<f32>, mix_: f32) -> vec3<f32> {{
    let a = hdr_a(lin);
    if (hflag({F_HDR_NEXT}u) && mix_ > 0.0) {{ return a + (hdr_b(lin) - a) * mix_; }}
    return a;
}}
fn hdr_wheels(lin: vec3<f32>) -> vec3<f32> {{
    if (!hflag({F_WHEELS}u)) {{ return lin; }}
    let e = pow(max(lin, vec3<f32>(0.0)), vec3<f32>(1.0 / 2.4)) + tv({o}u);
    let v = tv({g}u) * (e + tv({w}u) * (vec3<f32>(1.0) - e));
    return pow(max(v, vec3<f32>(0.0)), tv({p}u) * 2.4);
}}
"#,
        p = w + 3,
        g = w + 6,
        o = w + 9,
    );
    s
}

impl LayerColour {
    /// Whether the grade goes from keyframe to keyframe (`next` in [`chain_wgsl`]).
    pub(crate) fn moves(&self) -> bool {
        (self.chain.moves || (self.chain.next.is_some() && self.mix > 0.0)) && !self.chain.is_identity()
    }
}

/// WGSL of a blend mode: `blend_mode(b, s) -> vec3<f32>`.
pub(crate) fn blend_wgsl(mode: BlendMode) -> String {
    format!("fn blend_mode(b: vec3<f32>, s: vec3<f32>) -> vec3<f32> {{\n    {}\n}}\n", mode.wgsl())
}

/// The CPU side of [`HdrPrimaries`] (tests).
pub fn hdr_primaries(p: &HdrPrimaries, lin: [f32; 3]) -> [f32; 3] {
    let mut lin = lin;
    if p.slope_offset.is_some() || p.saturation.is_some() {
        let mut g = lin.map(|v| v.max(0.0).powf(1.0 / 2.4));
        if let Some([s, o]) = p.slope_offset {
            g = g.map(|v| v * s + o);
        }
        if let Some(m) = p.saturation {
            g = [0, 1, 2].map(|r| m[r][0] * g[0] + m[r][1] * g[1] + m[r][2] * g[2]);
        }
        lin = g.map(|v| v.max(0.0).powf(2.4));
    }
    let lin = [lin[0] * p.gains[0], lin[1] * p.gains[1], lin[2] * p.gains[2]];
    let signed = |v: f32, by: f32| v.signum() * v.abs().powf(by);
    p.tone.map_or(lin, |t| t.apply(lin.map(|v| signed(v, 1.0 / 2.4))).map(|v| signed(v, 2.4)))
}

/// GPU buffers for chains and LUTs, cached by content (a few frames' worth: keyframed grades
/// change only their mix per frame).
pub(crate) struct ColourCache {
    tables: HashMap<u64, (wgpu::Buffer, u64)>,
    luts: HashMap<u64, (wgpu::Buffer, u64)>,
    binds: HashMap<(u64, u64, u64, u64), (wgpu::BindGroup, u64)>,
    secondaries: HashMap<u64, (wgpu::Buffer, u64)>,
    /// Content hashes by shared chain and LUT (the `Arc` is held so its address is not reused):
    /// hashing a 33³ LUT every frame cost about 3 ms.
    chain_ids: HashMap<usize, (Arc<ColourChain>, u64)>,
    lut_ids: HashMap<usize, (Arc<Lut>, u64)>,
    pub(crate) layout: wgpu::BindGroupLayout,
    dummy: wgpu::Buffer,
    no_secondaries: wgpu::Buffer,
    clock: u64,
}

const CACHE_TABLES: usize = 64;
const CACHE_LUTS: usize = 16;

impl ColourCache {
    pub(crate) fn new(gpu: &Gpu) -> ColourCache {
        let device = &gpu.device;
        let entry = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Storage { read_only: true },
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        };
        let secondaries = wgpu::BindGroupLayoutEntry {
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: wgpu::BufferSize::new(std::mem::size_of::<Params>() as u64),
            },
            ..entry(3)
        };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("layer colour"),
            entries: &[entry(0), entry(1), entry(2), secondaries],
        });
        let no_secondaries = Self::uniform(gpu, &Params::of(&Secondaries::default(), &[], 1.0));
        let dummy = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("colour dummy"),
            size: (hdr::LEN * 4) as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        // An empty chain's header: no stages, unit gains.
        gpu.queue.write_buffer(&dummy, 0, bytemuck::cast_slice(&table_buffer(&ColourChain::default())));
        ColourCache {
            tables: HashMap::new(),
            luts: HashMap::new(),
            binds: HashMap::new(),
            secondaries: HashMap::new(),
            chain_ids: HashMap::new(),
            lut_ids: HashMap::new(),
            layout,
            dummy,
            no_secondaries,
            clock: 0,
        }
    }

    fn uniform(gpu: &Gpu, p: &Params) -> wgpu::Buffer {
        let buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("secondaries"),
            size: std::mem::size_of::<Params>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        gpu.queue.write_buffer(&buffer, 0, bytemuck::bytes_of(p));
        buffer
    }

    fn upload(gpu: &Gpu, label: &str, data: &[f32]) -> wgpu::Buffer {
        let size = ((data.len().max(4) * 4) as u64).next_multiple_of(16);
        let buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(label),
            size,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut bytes: Vec<u8> = bytemuck::cast_slice(data).to_vec();
        bytes.resize(size as usize, 0);
        gpu.queue.write_buffer(&buffer, 0, &bytes);
        buffer
    }

    fn evict<K: Copy + Eq + Hash, V>(map: &mut HashMap<K, (V, u64)>, keep: usize) {
        while map.len() > keep {
            let Some(oldest) = map.iter().min_by_key(|(_, (_, t))| *t).map(|(k, _)| *k) else { break };
            map.remove(&oldest);
        }
    }

    /// The content hash of a shared chain (computed once per chain).
    fn chain_id(&mut self, chain: &Arc<ColourChain>) -> u64 {
        let key = Arc::as_ptr(chain) as usize;
        if let Some((_, id)) = self.chain_ids.get(&key) {
            return *id;
        }
        if self.chain_ids.len() >= 256 {
            self.chain_ids.clear();
        }
        let id = chain.fingerprint();
        self.chain_ids.insert(key, (chain.clone(), id));
        id
    }

    fn lut_fingerprint(&mut self, l: &Arc<Lut>) -> u64 {
        let key = Arc::as_ptr(l) as usize;
        if let Some((_, id)) = self.lut_ids.get(&key) {
            return *id;
        }
        if self.lut_ids.len() >= 64 {
            self.lut_ids.clear();
        }
        let id = l.fingerprint() | 1;
        self.lut_ids.insert(key, (l.clone(), id));
        id
    }

    /// A LUT's buffer key (0: none), uploading it when not cached.
    /// Its shape is checked once, when it is uploaded (not on every frame).
    fn lut_buffer(&mut self, gpu: &Gpu, l: Option<&Arc<Lut>>, now: u64) -> Result<u64> {
        let Some(l) = l else { return Ok(0) };
        let f = self.lut_fingerprint(l);
        match self.luts.get_mut(&f) {
            Some(e) => e.1 = now,
            None => {
                if !l.valid() {
                    return Err(crate::Error::Unsupported("a LUT of an invalid shape".into()));
                }
                let b = Self::upload(gpu, "lut", &l.data);
                self.luts.insert(f, (b, now));
            }
        }
        Ok(f)
    }

    /// The bind group of a layer's colour (uploading what is not cached yet) on a picture whose
    /// width / height is `aspect`, and which has these `maps`.
    pub(crate) fn bind(
        &mut self,
        gpu: &Gpu,
        colour: &LayerColour,
        maps: &[&crate::maps::Coverage],
        aspect: f64,
    ) -> Result<wgpu::BindGroup> {
        let chain = &colour.chain;
        let id = self.chain_id(chain);
        self.clock += 1;
        let now = self.clock;
        let input = self.lut_buffer(gpu, chain.input.as_ref(), now)?;
        let look = self.lut_buffer(gpu, chain.look.as_ref().map(|(l, _)| l), now)?;
        match self.tables.get_mut(&id) {
            Some(e) => e.1 = now,
            None => {
                let b = Self::upload(gpu, "grade tables", &table_buffer(chain));
                self.tables.insert(id, (b, now));
            }
        }
        let second = match colour.secondaries.as_deref() {
            Some(s) => {
                let p = Params::of(s, maps, aspect);
                let f = p.fingerprint();
                self.secondaries.entry(f).or_insert_with(|| (Self::uniform(gpu, &p), now)).1 = now;
                f
            }
            None => 0,
        };
        let key = (id, input, look, second);
        if let Some(e) = self.binds.get_mut(&key) {
            e.1 = now;
            return Ok(e.0.clone());
        }
        let buf = |k: u64| -> &wgpu::Buffer { if k == 0 { &self.dummy } else { &self.luts[&k].0 } };
        let second = if second == 0 { &self.no_secondaries } else { &self.secondaries[&second].0 };
        let bind = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("layer colour"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: self.tables[&id].0.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: buf(input).as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: buf(look).as_entire_binding() },
                wgpu::BindGroupEntry { binding: 3, resource: second.as_entire_binding() },
            ],
        });
        self.binds.insert(key, (bind.clone(), now));
        Self::evict(&mut self.binds, CACHE_TABLES);
        Self::evict(&mut self.tables, CACHE_TABLES);
        Self::evict(&mut self.luts, CACHE_LUTS);
        Self::evict(&mut self.secondaries, CACHE_TABLES);
        Ok(bind)
    }

    /// An empty chain's bind group (pipelines that have the colour group but no chain).
    pub(crate) fn empty(&self, gpu: &Gpu) -> wgpu::BindGroup {
        gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("no colour"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: self.dummy.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: self.dummy.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: self.dummy.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 3, resource: self.no_secondaries.as_entire_binding() },
            ],
        })
    }

    pub(crate) fn clear(&mut self) {
        self.tables.clear();
        self.luts.clear();
        self.binds.clear();
        self.secondaries.clear();
        self.chain_ids.clear();
        self.lut_ids.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_caches_keep_only_so_many() {
        let _one = crate::gpu::one_device();
        let Ok(gpu) = Gpu::new(&crate::GpuOptions { software: true, ..Default::default() }) else { return };
        let mut cache = ColourCache::new(&gpu);
        // As a drag of a correction's slider with a gain on the clip does: every picture another.
        let look = Arc::new(Lut {
            kind: LutKind::Curve,
            size: 2,
            data: vec![0.0, 0.0, 0.0, 1.0, 1.0, 1.0],
            domain_min: [0.0; 3],
            domain_max: [1.0; 3],
        });
        for i in 0..CACHE_TABLES + 40 {
            let v = 0.5 + i as f32 / 1000.0;
            let chain = Arc::new(ColourChain { look: Some((look.clone(), v)), ..Default::default() });
            let one = crate::secondary::Secondary {
                qualifier: None,
                window: None,
                invert: false,
                correction: crate::secondary::Correction { gains: [v; 3], ..crate::secondary::Correction::NEUTRAL },
                mosaic: 0.0,
                blur: 0.0,
            };
            let secondaries = Some(Arc::new(Secondaries { list: vec![one], ..Default::default() }));
            cache.bind(&gpu, &LayerColour { chain, mix: 0.0, secondaries }, &[], 1.0).unwrap();
        }
        let kept = [cache.secondaries.len(), cache.binds.len(), cache.tables.len()];
        assert_eq!(kept, [CACHE_TABLES; 3]);
    }

    #[test]
    fn mobius_matches_ffmpeg_shape() {
        // Below the knee: untouched. At the peak: 1.
        assert_eq!(mobius([0.5, 0.2, 0.1], 0.78, 4.926108), [0.5, 0.2, 0.1]);
        let top = mobius([4.926108, 0.0, 0.0], 0.78, 4.926108);
        assert!((top[0] - 1.0).abs() < 1e-5, "{top:?}");
        // Continuous at the knee.
        let k = mobius([0.7801, 0.0, 0.0], 0.78, 4.926108);
        assert!((k[0] - 0.7801).abs() < 1e-3);
    }

    #[test]
    fn blend_formulas() {
        assert_eq!(BlendMode::Multiply.channel(0.5, 0.5), 0.25);
        assert_eq!(BlendMode::Screen.channel(0.5, 0.5), 0.75);
        assert_eq!(BlendMode::Add.channel(0.7, 0.6), 1.0);
        assert!(
            (BlendMode::SoftLight.channel(0.2, 0.8) - (0.2 + 0.6 * ((((16.0 * 0.2) - 12.0) * 0.2 + 4.0) * 0.2 - 0.2)))
                .abs()
                < 1e-6
        );
        assert_eq!(BlendMode::parse("softLight"), Some(BlendMode::SoftLight));
        assert_eq!(BlendMode::parse("burn"), None);
    }

    #[test]
    fn lattice_lookup_hits_the_points() {
        // A 2-point lattice that swaps red and blue.
        let mut data = vec![];
        for b in 0..2 {
            for g in 0..2 {
                for r in 0..2 {
                    data.extend([b as f32, g as f32, r as f32]);
                }
            }
        }
        let l = Lut { kind: LutKind::Lattice, size: 2, data, domain_min: [0.0; 3], domain_max: [1.0; 3] };
        assert_eq!(apply_lut(&l, 1.0, [0.25, 0.5, 0.75]), [0.75, 0.5, 0.25]);
        let half = apply_lut(&l, 0.5, [1.5, 0.5, 0.0]);
        // Out of the domain: the lookup clamps, the dry half keeps the headroom.
        assert_eq!(half, [1.5 * 0.5, 0.5, 0.5]);
    }
}
