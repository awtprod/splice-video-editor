//! Finishing: what is done to a layer's picture after its colour and needs a pixel's neighbours
//! (sharpen, the blur and the mosaic of a selection, mosaic, blur, glow), vignette and grain.
//!
//! **Order.** The whole colour chain, then sharpen, then the selections that are hidden (in the
//! order of the corrections, a correction's mosaic before its blur), then the layer's own mosaic, its
//! blur, its glow and its vignette, then grain. Sharpen stands before what hides, so that nothing
//! after a hidden face can bring any of it back; the blur may only spread it further, and the glow is
//! made from the picture that hides it. Grain is last, over all of it.
//!
//! **Light.** A blur and a mosaic mix *light* (linear, reference white at 1), as a lens out of
//! focus does: a lamp stays bright and a red beside a green does not go dark between them. Sharpen
//! and grain work on the *signal* (the light's 2.4 root; on an SDR program the program's own
//! signal), where equal steps look equal: sharpening in light draws thick bright lines and hardly
//! any dark ones, and grain in light would show in the shadows only. Sharpen adds one and the same
//! amount to red, green and blue, so its edge has the colour of what it is on. Light above
//! white and colours outside the program's space go through every step of an SDR program. An HDR
//! signal has no code for light below zero, nor PQ for light over 10,000 cd/m²: those are set to the
//! limit, as in the rest of the composite.
//!
//! **Where.** A layer that needs its neighbours is first drawn alone ([`Grid`]): its picture in its
//! own axes, its key, stabiliser and colour done, at the output's scale (never above its own
//! resolution), and where it is not turned on the output's very pixels. The passes work on that,
//! and the layer is then drawn from it with its transform, crop, masks and opacity as ever. So a
//! clip's edge stays its edge (the picture is continued past it with its last pixels), and a crop
//! and the masks cut what is blurred, not the other way round. What a crop takes away is not mixed
//! into what is left. Colours are premultiplied, so a transparent part has no colour to give.
//! Sizes are fractions of the picture's height, whatever its resolution.
//!
//! **What a map leaves out.** A window worked out of the picture ([`crate::maps`]) follows the
//! edge of a thing, and most often it is the ground behind it that is blurred: the plain blur of the
//! picture has the thing's own light in it, which then glows round it. Near such an edge the blur is therefore
//! the mean of what the selection takes only ([`Pass::Join`]). Of what plainly is a background
//! ([`crate::maps::Taken::is_ground`]) that is all: it is blurred for its look, and a mean of another width
//! beside the thing would be seen as a smudge.
//! All else is to be hidden, and there is more to it. A mean of fewer pixels hides less, and
//! the line where they end would be drawn sharp in it: so it is wider ([`WIDER`]), and a pixel counts
//! the less the nearer it is to the edge ([`Pass::Weigh`]), and one that is taken in part only not at
//! all ([`CLEAR`]). A pixel that has nearly nothing but taken ones round it gets the plain blur, and so
//! does one with too few of them to hide it (a small part, a gap in the thing that is narrower than
//! about three standard deviations: there the thing glows as in the plain blur). It costs a second
//! blur. A drawn window's blur stays the plain one. So does a mosaic, which has the same fault in the
//! squares that the edge goes through: the mean of a part of a square is that of a smaller square, and
//! would hide less.
//!
//! **Large blurs** are made on a picture halved until the blur is a few of its pixels wide, by
//! kernels whose spreads add up to the one asked for: halving by `1 3 3 1`, a Gaussian, and a cubic
//! B-spline back up.
//!
//! **Small pictures.** A layer drawn at less than half its size (a reduced monitor, a thumbnail) is
//! drawn from some of its pixels only, and fine writing then makes coarse patterns of its own that
//! no blur takes away. What is hidden is therefore taken from a picture that all of the layer's
//! pixels are in. It is also taken from the picture before sharpening.
//!
//! **Grain** is made where the layer is drawn, per output pixel, from the place in the picture, a
//! stored seed, the clip and the frame: whole-number arithmetic, the same on every machine. At every
//! place its spread is the same, so a small monitor picture shows it as strong as the export.
//!
//! A layer with none of these is drawn as it always was.

use std::fmt::Write as _;
use std::sync::Arc;

use splice_media::Primaries;

use crate::colour::LayerColour;
use crate::composite::{Affine, BlendSpace, ComposeSettings, Rect, SignalCurve};
use crate::convert::Linearize;
use crate::fx::MaskShape;
use crate::looks::{Glow, Shadow, Vignette};
use crate::pipelines::{Held, Want};
use crate::secondary::{Correction, Secondaries, Secondary};
use crate::{Error, Gpu, Result};

/// Blurs a picture (standard deviations, fractions of its height).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Blur {
    pub across: f64,
    pub up: f64,
}

/// Raises the difference between a pixel and its surroundings.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sharpen {
    /// How much of the difference is added (1: all of it once more).
    pub amount: f64,
    /// The surroundings' size (a standard deviation), a fraction of the picture's height.
    pub radius: f64,
    /// Differences up to this (of the signal, 0..1) are left alone.
    pub threshold: f64,
}

/// Film grain.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Grain {
    /// Its spread on a middle grey (a standard deviation of the signal, 0..1).
    pub amount: f64,
    /// A grain's size, a fraction of the picture's height.
    pub size: f64,
    /// Red, green and blue each have their own.
    pub colour: bool,
    /// What makes it this clip's and this frame's ([`Grain::seed`]).
    pub seed: [u32; 2],
}

impl Grain {
    /// The seed of one frame of one clip.
    pub fn seed(stored: u32, clip: &str, frame: i64) -> [u32; 2] {
        // FNV-1a, 64 bits: fixed, unlike the standard library's hasher.
        let bytes = clip.bytes().chain(stored.to_le_bytes()).chain(frame.to_le_bytes());
        let mut h = bytes.fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3));
        // (Frames that follow one another must not have seeds that do.)
        h = (h ^ (h >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        h = (h ^ (h >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        h ^= h >> 31;
        [h as u32, (h >> 32) as u32]
    }
}

/// A layer's finishing at one frame. `Default` is none. What hides a selection is in the layer's
/// secondary corrections ([`crate::secondary::Secondary::blur`]).
#[derive(Clone, Debug, Default)]
pub struct Finish {
    pub sharpen: Option<Sharpen>,
    pub blur: Option<Blur>,
    pub grain: Option<Grain>,
    /// The whole picture as squares, this high (0: not).
    pub mosaic: f64,
    pub glow: Option<Glow>,
    pub vignette: Option<Vignette>,
    /// The colour the hidden selections are read from, where it is not the layer's own: a
    /// bypassed grade hides what the grade selected.
    pub selections: Option<LayerColour>,
    /// What the sizes are fractions of, in the layer's pixels (0: its height). A title's picture is
    /// only as large as its text.
    pub height: f64,
    /// There is nothing round the picture (text): a blur goes on past its edges.
    pub alone: bool,
}

/// The largest standard deviation of a blur, a fraction of the height.
pub const MAX_BLUR: f64 = 0.25;
/// Below this many pixels a blur changes nothing.
const LEAST: f64 = 1e-3;
/// Taps of one pass at most.
const TAPS: usize = 48;

impl Finish {
    /// Whether it needs a pixel's neighbours (besides what the selections do).
    fn passes(&self) -> bool {
        self.sharpen.is_some_and(|s| s.amount > 0.0)
            || self.blur.is_some_and(|b| b.across > 0.0 || b.up > 0.0)
            || self.mosaic > 0.0
            || self.glow().is_some()
    }

    pub(crate) fn glow(&self) -> Option<&Glow> {
        self.glow.as_ref().filter(|g| g.amount > 0.0)
    }

    pub(crate) fn vignette(&self) -> Option<&Vignette> {
        self.vignette.as_ref().filter(|v| v.amount != 0.0)
    }

    /// Whether nothing is left to do where the layer is drawn.
    pub(crate) fn is_bare(&self) -> bool {
        self.grain().is_none() && self.vignette().is_none()
    }

    pub(crate) fn grain(&self) -> Option<&Grain> {
        self.grain.as_ref().filter(|g| g.amount > 0.0 && g.size > 0.0)
    }
}

/// What a selection of a layer is hidden by.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Hide {
    /// Its place in the list of corrections.
    pub at: usize,
    pub mosaic: f64,
    pub blur: f64,
    /// Its window is made from the picture: what is left out then does not mix into what is blurred.
    pub map: Option<ByMap>,
}

/// A selection whose window is made from the picture.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ByMap {
    /// Its values where nothing and everything is taken.
    range: [f64; 2],
    /// It is a background that is blurred for its look, not to hide it ([`crate::maps::Taken::is_ground`]).
    ground: bool,
}

/// What a layer's corrections hide.
pub(crate) fn hides(colour: Option<&LayerColour>) -> Vec<Hide> {
    let list = colour.and_then(|c| c.secondaries.as_deref()).map_or(&[][..], |s| &s.list);
    let list = &list[..list.len().min(crate::secondary::MAX_SECONDARIES)];
    let all = list.iter().enumerate();
    let map = |s: &Secondary| {
        let w = s.window.as_ref()?;
        let MaskShape::Map(map) = &w.shape else { return None };
        // (What nobody said anything of is hidden.)
        let ground = map.as_ref().and_then(|m| m.taken).is_some_and(|t| s.is_ground(t));
        let range = if s.invert { [1.0 - w.opacity, 1.0] } else { [0.0, w.opacity] };
        Some(ByMap { range, ground })
    };
    all.filter(|(_, s)| s.hides()).map(|(at, s)| Hide { at, mosaic: s.mosaic, blur: s.blur, map: map(s) }).collect()
}

/// What is to be done before a layer can be drawn (`None`: nothing, it is drawn as it is).
pub(crate) struct Work<'a> {
    pub finish: &'a Finish,
    pub hides: Vec<Hide>,
    /// The colour the selections are read from.
    pub selections: Option<&'a LayerColour>,
}

impl<'a> Work<'a> {
    pub(crate) fn of(finish: &'a Finish, colour: Option<&'a LayerColour>) -> Option<Work<'a>> {
        let selections = finish.selections.as_ref().or(colour);
        let hides = hides(selections);
        (!hides.is_empty() || finish.passes()).then_some(Work { finish, hides, selections })
    }

    /// Whether the clip's own blur is made from a picture that all of the layer's pixels are in
    /// (see [`Finisher::run`]); `unit`: the picture's height in pixels, across and up.
    pub(crate) fn blurs_calm(&self, unit: (f64, f64)) -> bool {
        let sharp = self.finish.sharpen.is_some_and(|s| s.amount > 0.0);
        !sharp && self.finish.blur.is_some_and(|b| (b.across * unit.0).max(b.up * unit.1) >= 1.0)
    }

    /// Whether the mosaic of the whole clip or its glow is made from such a picture.
    fn more_calm(&self, unit: (f64, f64)) -> (bool, bool) {
        let sharp = self.finish.sharpen.is_some_and(|s| s.amount > 0.0);
        let glows = self.finish.glow().is_some_and(|g| g.size.min(MAX_BLUR) * unit.0.max(unit.1) >= 1.0);
        (self.finish.mosaic > 0.0, !sharp && glows)
    }

    /// Whether any of it is.
    pub(crate) fn wants_calm(&self, unit: (f64, f64)) -> bool {
        let (mosaic, glow) = self.more_calm(unit);
        self.blurs_calm(unit) || mosaic || glow
    }

    /// The passes it needs ([`Finisher::run`]). `unit`: as in [`Work::blurs_calm`]; `fine`: from a
    /// picture drawn larger first.
    pub(crate) fn passes(&self, unit: (f64, f64), fine: bool) -> Vec<Pass> {
        let mut all = Vec::new();
        let seen = |r: f64| r.min(MAX_BLUR) * unit.0.max(unit.1) > LEAST;
        if fine {
            all.extend([Pass::Sum(Take::Light), Pass::Sum(Take::Plain), Pass::Mix { cells: false, matte: false }]);
        }
        if self.finish.sharpen.is_some_and(|s| s.amount > 0.0 && seen(s.radius)) {
            all.extend([Pass::Sum(Take::Luma), Pass::Sum(Take::Plain), Pass::Sharpen]);
        }
        if self.hides.iter().any(|h| h.mosaic > 0.0) {
            let mix = Pass::Mix { cells: true, matte: true };
            all.extend([Pass::Cells(Take::Light), Pass::Cells(Take::Plain), mix]);
        }
        if self.hides.iter().any(|h| h.map.is_some() && seen(h.blur)) {
            all.extend([Pass::Sum(Take::Taken), Pass::Sum(Take::Plain), Pass::Join]);
        }
        if self.hides.iter().any(|h| h.map.is_some_and(|m| !m.ground) && seen(h.blur)) {
            all.push(Pass::Weigh);
        }
        if self.finish.mosaic > 0.0 {
            let mix = Pass::Mix { cells: true, matte: false };
            all.extend([Pass::Cells(Take::Light), Pass::Cells(Take::Plain), mix]);
        }
        let own = self.finish.blur.is_some_and(|b| seen(b.across.max(b.up)));
        for (_, matte) in [(self.hides.iter().any(|h| seen(h.blur)), true), (own, false)].iter().filter(|b| b.0) {
            all.extend([Pass::Sum(Take::Light), Pass::Sum(Take::Plain), Pass::Mix { cells: false, matte: *matte }]);
        }
        if self.finish.glow().is_some_and(|g| seen(g.size)) {
            all.extend([Pass::Sum(Take::Bright), Pass::Sum(Take::Plain), Pass::Glow]);
        }
        all
    }

    /// How far it mixes across and up, as one blur's standard deviation (heights).
    pub(crate) fn reach(&self) -> (f64, f64) {
        let own = self.finish.blur.unwrap_or_default();
        let hidden: f64 = self.hides.iter().map(|h| h.mosaic / 4.0 + h.blur.min(MAX_BLUR)).sum();
        let hidden = hidden + self.finish.mosaic / 4.0 + self.finish.glow().map_or(0.0, |g| g.size.min(MAX_BLUR));
        (own.across.min(MAX_BLUR) + hidden, own.up.min(MAX_BLUR) + hidden)
    }

    /// The colours whose drawing gives the selections, four to a picture.
    pub(crate) fn mattes(&self) -> Vec<LayerColour> {
        let Some(c) = self.selections else { return Vec::new() };
        let Some(s) = c.secondaries.as_deref() else { return Vec::new() };
        (0..self.hides.len().div_ceil(4))
            .map(|n| {
                let secondaries = Some(Arc::new(Secondaries { mattes: Some(n), view: None, ..s.clone() }));
                LayerColour { secondaries, ..c.clone() }
            })
            .collect()
    }
}

/// A layer's colour without the corrections that only hide: what is outside them is then drawn as
/// it is without them, to the bit.
pub(crate) fn colour_alone(c: &LayerColour) -> Option<LayerColour> {
    let mut c = c.clone();
    if let Some(s) = c.secondaries.as_deref()
        && s.view.is_none()
        && s.list.iter().any(|s| s.correction == Correction::NEUTRAL)
    {
        let list: Vec<_> = s.list.iter().filter(|s| s.correction != Correction::NEUTRAL).cloned().collect();
        c.secondaries = (!list.is_empty()).then(|| Arc::new(Secondaries { list, ..s.clone() }));
    }
    (!c.is_identity()).then_some(c)
}

/// The picture a layer is drawn into for its passes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Grid {
    pub w: u32,
    pub h: u32,
    /// The layer's pixels → this picture's (no turn).
    pub to: Affine,
    /// Its pixels are the output's.
    pub exact: bool,
}

impl Grid {
    /// For a layer placed by `t` whose picture is `part` (its pixels), with `pad` pixels of the
    /// result added on every side.
    pub(crate) fn of(t: &Affine, part: Rect, pad: impl Fn(f64, f64) -> (f64, f64), most: u32) -> Grid {
        let (rw, rh) = ((part.x1 - part.x0).max(1e-6), (part.y1 - part.y0).max(1e-6));
        let upright = t.b == 0.0 && t.d == 0.0;
        if upright && t.a.abs() <= 1.0 && t.e.abs() <= 1.0 {
            let (px, py) = pad(t.a.abs(), t.e.abs());
            // The pixels whose middles the picture covers.
            let span = |k: f64, c: f64, lo: f64, hi: f64, pad: f64| {
                let (a, b) = (k * lo + c, k * hi + c);
                let first = (a.min(b) - pad - 0.5 - 1e-6).ceil();
                let last = (a.max(b) + pad - 0.5 + 1e-6).ceil().max(first + 1.0);
                (first, last - first)
            };
            let (x, w) = span(t.a, t.c, part.x0, part.x1, px);
            let (y, h) = span(t.e, t.f, part.y0, part.y1, py);
            if w <= f64::from(most) && h <= f64::from(most) {
                let to = Affine { c: t.c - x, f: t.f - y, ..*t };
                return Grid { w: w as u32, h: h as u32, to, exact: true };
            }
        }
        let (sx, sy) = (t.a.hypot(t.d).min(1.0), t.b.hypot(t.e).min(1.0));
        let (px, py) = pad(sx, sy);
        let side = |r: f64, s: f64, p: f64| (r * s + 2.0 * p - 1e-6).ceil().clamp(1.0, f64::from(most));
        let (w, h) = (side(rw, sx, px), side(rh, sy, py));
        // (The picture fills the whole of it: a pixel half outside would be half a pixel wrong.)
        let (sx, sy) = ((w - 2.0 * px).max(1.0) / rw, (h - 2.0 * py).max(1.0) / rh);
        let to = Affine { c: px - part.x0 * sx, f: py - part.y0 * sy, ..Affine::scale(sx, sy) };
        Grid { w: w as u32, h: h as u32, to, exact: false }
    }
}

/// How often a picture drawn this small must be drawn twice as large for all of its layer's pixels
/// to be in it (a pixel is drawn from four of the layer's).
pub(crate) fn finer(g: &Grid) -> u32 {
    let scale = g.to.a.abs().min(g.to.e.abs()).max(1.0 / 64.0);
    (0.5 / scale - 1e-6).max(0.5).log2().ceil().max(0.0) as u32
}

/// How a program's code values are made of light (what the passes' shaders are written for).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Code {
    space: BlendSpace,
    signal: SignalCurve,
    display: bool,
    wide: bool,
    /// Reference white, cd/m² (bits).
    white: u32,
}

impl Code {
    pub(crate) fn of(s: &ComposeSettings) -> Code {
        Code {
            space: s.blend_space,
            signal: s.signal,
            display: s.linearize == Linearize::Display,
            wide: s.target_primaries == Primaries::Bt2020,
            white: s.tone_map.unwrap_or_default().ref_white.to_bits(),
        }
    }

    /// `fin_light`/`fin_dark` (code values ↔ light, white at 1) and `fin_sig`/`fin_unsig` (code
    /// values ↔ the signal sharpen and grain work on). Needs [`crate::composite::TRANSFER_FNS`].
    pub(crate) fn wgsl(&self) -> String {
        let mut s = String::from(
            r#"
fn fin_root(l: vec3<f32>) -> vec3<f32> { return sign(l) * pow(abs(l), vec3<f32>(1.0 / 2.4)); }
fn fin_power(e: vec3<f32>) -> vec3<f32> { return sign(e) * pow(abs(e), vec3<f32>(2.4)); }
"#,
        );
        let each = |name: &str, one: &str| {
            format!(
                "fn {name}1(x: f32) -> f32 {{ {one} }}\nfn {name}(v: vec3<f32>) -> vec3<f32> {{ return vec3<f32>({name}1(v.r), {name}1(v.g), {name}1(v.b)); }}\n"
            )
        };
        let white = f32::from_bits(self.white);
        let luma = if self.wide { "0.2627, 0.6780, 0.0593" } else { "0.2126, 0.7152, 0.0722" };
        let _ = writeln!(s, "fn fin_luma(v: vec3<f32>) -> f32 {{ return dot(v, vec3<f32>({luma})); }}");
        if self.signal != SignalCurve::Sdr {
            s.push_str(&match self.signal {
                SignalCurve::Pq => {
                    each("fin_light", &format!("return pq_eotf(x) / {white:?};"))
                        + &each(
                            "fin_dark",
                            &format!(
                                "let p = pow(clamp(x * {white:?} / 10000.0, 0.0, 1.0), 2610.0 / 16384.0); return pow((3424.0 / 4096.0 + 2413.0 / 128.0 * p) / (1.0 + 2392.0 / 128.0 * p), 2523.0 / 32.0);"
                            ),
                        )
                }
                _ => {
                    each(
                        "fin_light",
                        &format!("return pow(max(hlg_inverse_oetf(x), 0.0), 1.2) * 1000.0 / {white:?};"),
                    ) + &each(
                        "fin_dark",
                        &format!(
                            "let e = pow(max(x, 0.0) * {white:?} / 1000.0, 1.0 / 1.2); let a = 0.17883277; if (e <= 1.0 / 12.0) {{ return sqrt(3.0 * e); }} return a * log(12.0 * e - (1.0 - 4.0 * a)) + 0.5 - a * log(4.0 * a);"
                        ),
                    )
                }
            });
            s.push_str(
                "fn fin_sig(c: vec3<f32>) -> vec3<f32> { return fin_root(fin_light(c)); }\nfn fin_unsig(e: vec3<f32>) -> vec3<f32> { return fin_dark(fin_power(e)); }\n",
            );
            return s;
        }
        // The SDR signal and its light, by the curve the layers were linearised with.
        s.push_str(&if self.display {
            "fn fin_open(e: vec3<f32>) -> vec3<f32> { return fin_power(e); }\nfn fin_close(l: vec3<f32>) -> vec3<f32> { return fin_root(l); }\n".to_string()
        } else {
            each("fin_open", "return sgn(x) * bt709_inverse_oetf(abs(x));")
                + &each(
                    "fin_close",
                    "let a = abs(x); if (a < 0.018) { return x * 4.5; } return sgn(x) * (1.099 * pow(a, 0.45) - 0.099);",
                )
        });
        let v = "(v: vec3<f32>) -> vec3<f32> { return";
        s.push_str(&match self.space {
            BlendSpace::Signal => format!(
                "fn fin_light{v} fin_open(v); }}\nfn fin_dark{v} fin_close(v); }}\nfn fin_sig{v} v; }}\nfn fin_unsig{v} v; }}\n"
            ),
            BlendSpace::Linear => format!(
                "fn fin_light{v} v; }}\nfn fin_dark{v} v; }}\nfn fin_sig{v} fin_close(v); }}\nfn fin_unsig{v} fin_open(v); }}\n"
            ),
        });
        s
    }
}

/// `fin_grain(code values, place in heights, amount, 1 / size, colour, seed)`.
pub(crate) const GRAIN_FNS: &str = r#"
// (Jarzynski and Olano, "Hash Functions for GPU Rendering", 2020: pcg3d.)
fn fin_hash(p: vec3<u32>) -> vec3<u32> {
    var v = p * 1664525u + vec3<u32>(1013904223u);
    v.x = v.x + v.y * v.z;
    v.y = v.y + v.z * v.x;
    v.z = v.z + v.x * v.y;
    v = v ^ (v >> vec3<u32>(16u));
    v.x = v.x + v.y * v.z;
    v.y = v.y + v.z * v.x;
    v.z = v.z + v.x * v.y;
    return v;
}
// Three numbers of mean 0 and spread 1 at a corner of the grain's grid.
fn fin_corner(c: vec2<i32>, seed: vec2<u32>) -> vec3<f32> {
    let h = fin_hash(vec3<u32>(bitcast<u32>(c.x), bitcast<u32>(c.y) ^ seed.y, seed.x));
    let two = vec3<f32>(h & vec3<u32>(0xffffu)) + vec3<f32>(h >> vec3<u32>(16u));
    return (two / 65535.0 - vec3<f32>(1.0)) * 2.4494897;
}
fn fin_grain(code: vec3<f32>, at: vec2<f32>, g: vec4<f32>, seed: vec2<u32>) -> vec3<f32> {
    // (The grid lies elsewhere on each frame.)
    let p = at * g.y + vec2<f32>(seed & vec2<u32>(0xffffu)) / 65536.0;
    let i = floor(p);
    let f = p - i;
    let t = f * f * (vec2<f32>(3.0) - 2.0 * f);
    let w = vec4<f32>((1.0 - t.x) * (1.0 - t.y), t.x * (1.0 - t.y), (1.0 - t.x) * t.y, t.x * t.y);
    let c = vec2<i32>(i);
    let sum = fin_corner(c, seed) * w.x + fin_corner(c + vec2<i32>(1, 0), seed) * w.y
        + fin_corner(c + vec2<i32>(0, 1), seed) * w.z + fin_corner(c + vec2<i32>(1, 1), seed) * w.w;
    // The same spread wherever the pixel is between the corners.
    var n = sum / sqrt(dot(w, w));
    if (g.z < 0.5) { n = n.xxx; }
    let v = fin_sig(code);
    // Black stays black, and burnt-out white keeps half of it.
    let y = clamp(fin_luma(v), 0.0, 1.0);
    let much = 1.1 * y / (y + 0.05) * (1.0 - 0.5 * smoothstep(0.6, 1.0, y));
    return fin_unsig(v + n * (g.x * much));
}
"#;

/// The grain's place in the uniform blocks: (spread, grains per height, colour, 1) and the seed.
/// `fin_grain`'s factor on a middle grey is 1.
pub(crate) fn grain_params(g: &Grain) -> ([f32; 4], [u32; 4]) {
    ([g.amount as f32, (1.0 / g.size) as f32, f32::from(u8::from(g.colour)), 1.0], [g.seed[0], g.seed[1], 0, 0])
}

/// One pass's uniform block.
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Params {
    /// The filter's step along its axis per result pixel, its first tap's offset, taps, axis (0
    /// across, 1 up).
    a: [i32; 4],
    /// A cell's size and where cell 0 begins (mosaic); the halvings' factors and the matte's
    /// channel (mixing); the selection's clear edge and its channel (what is taken); amount and
    /// threshold (sharpen).
    b: [f32; 4],
    /// Half the texture sizes' and other whole numbers: cells across and up.
    c: [f32; 4],
    w: [[f32; 4]; TAPS / 4],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Pass {
    /// A weighted sum along one axis, of light as it is, or taken from code values.
    Sum(Take),
    /// The mean of each cell along one axis.
    Cells(Take),
    /// A blurred (light) picture back over the full one, by a selection or everywhere.
    Mix {
        cells: bool,
        matte: bool,
    },
    /// What a selection takes, the less the nearer it is to its edge.
    Weigh,
    /// The mean of what a selection takes, near its edge and where it takes enough, for the mean of
    /// everything.
    Join,
    Sharpen,
    /// Blurred light added to the picture ([`crate::looks`]).
    Glow,
    /// A layer's shape as its shadow; `own`: not where the layer itself is.
    Shade {
        own: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Take {
    /// The values as they are.
    Plain,
    /// Code values as light.
    Light,
    /// Code values as light, where the selection clearly takes them ([`CLEAR`]).
    Taken,
    /// Code values as their luma's signal (in red).
    Luma,
    /// The light of what is brighter than the threshold (`p.b.x`).
    Bright,
}

/// A kernel's weights from its middle out, of variance `t` pixels²: the Gaussian at whole pixels.
/// Above 0.7 of a pixel it spreads by `t` very nearly and fades a pattern as the real one does, so
/// that a picture and its half-size copy look the same; below, it goes to nothing smoothly.
pub(crate) fn gaussian(t: f64) -> Vec<f64> {
    if t <= 0.0 {
        return vec![1.0];
    }
    let mut v = vec![1.0];
    while v.len() < TAPS / 2 {
        let w = (-((v.len() * v.len()) as f64) / (2.0 * t)).exp();
        if w < 1e-5 {
            break;
        }
        v.push(w);
    }
    let sum = v[0] + 2.0 * v[1..].iter().sum::<f64>();
    v.iter_mut().for_each(|x| *x /= sum);
    v
}

/// How a blur of standard deviation `s` pixels is made: the picture's reduction (a power of two)
/// and the variance left for the Gaussian, in reduced pixels².
pub(crate) fn plan(s: f64) -> (u32, f64) {
    let mut f = 1u32;
    while s / f64::from(2 * f) >= 1.6 {
        f *= 2;
    }
    if f == 1 {
        return (1, s * s);
    }
    let k = f64::from(f);
    // Halving by 1 3 3 1 spreads by 3/4 of a pixel² each time, the B-spline by a third of one.
    (f, (s * s - (k * k - 1.0) / 4.0 - k * k / 3.0) / (k * k))
}

/// How far a blur of `s` pixels reaches.
pub(crate) fn reach(s: f64) -> f64 {
    (4.0 * s).ceil() + 2.0
}

/// From where to where of its range a selection made from the picture takes a pixel for what is
/// beside its edge: a map is smaller than the picture, so its edge is soft and lies on the thing too.
const CLEAR: [f64; 2] = [0.8, 1.0];
/// How much wider than the plain blur the mean of what is taken is, and the blur of the selection
/// that tells how near its edge is.
const WIDER: [f64; 2] = [2.5, 1.5];
/// Of what is round a pixel ([`Pass::Join`]): how much must be taken that the mean of it counts, from none of it
/// to all, and with how much it is the plain blur again.
const FEW: [f32; 4] = [0.01, 0.04, 0.97, 0.995];
/// The same for a ground: only what no blur reaches is the plain blur (which has the thing in it).
const FEW_OF_GROUND: [f32; 4] = [0.002, 0.01, 2.0, 3.0];

/// Pixels a reduced picture has round it.
const MARGIN: i32 = 2;

struct Kept {
    texture: wgpu::Texture,
    used: u64,
}

/// Makes the passes. Kept by the compositor: its pipelines, and textures for reuse.
pub(crate) struct Finisher {
    /// The compositor's pipelines, all of them.
    pub(crate) held: Held,
    pub(crate) layout: wgpu::BindGroupLayout,
    /// What a finished layer is drawn from (group 0, binding 5: the other bindings are a frame's).
    pub(crate) drawn: wgpu::BindGroupLayout,
    free: Vec<Kept>,
    /// Frames begun, and whether they are told ([`crate::Compositor::begin_frame`]); if not, every
    /// composite is one.
    clock: u64,
    told: bool,
}

/// How many frames a texture is kept that none of them used. A layer that changes size needs other
/// textures at every frame, about ten each time: kept long, they fill the graphics memory. Two
/// monitors that take turns with one compositor still find theirs again.
const IDLE: u64 = 2;

impl Finisher {
    pub(crate) fn new(gpu: &Gpu) -> Finisher {
        let texture = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: false },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let uniform = wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: wgpu::BufferSize::new(std::mem::size_of::<Params>() as u64),
            },
            count: None,
        };
        let layout = gpu.device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("finish pass"),
            entries: &[uniform, texture(1), texture(2), texture(3)],
        });
        let drawn = gpu.device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("finished layer"),
            entries: &[texture(5)],
        });
        Finisher { held: Held::new(), layout, drawn, free: Vec::new(), clock: 0, told: false }
    }

    /// A composite begins. (A frame can be made of many: it is not one if frames are told.)
    pub(crate) fn tick(&mut self) {
        if !self.told {
            self.next();
        }
    }

    /// A frame begins, and all of them will be told.
    pub(crate) fn begin_frame(&mut self) {
        self.told = true;
        self.next();
    }

    /// What has been idle too long goes.
    fn next(&mut self) {
        self.clock += 1;
        let now = self.clock;
        self.free.retain(|k| now - k.used <= IDLE);
    }

    pub(crate) fn clear(&mut self) {
        self.free.clear();
    }

    /// The textures kept for reuse.
    #[cfg(test)]
    pub(crate) fn idle(&self) -> impl Iterator<Item = &wgpu::Texture> {
        self.free.iter().map(|k| &k.texture)
    }

    /// A texture of a size, to be given back.
    pub(crate) fn take(&mut self, gpu: &Gpu, w: u32, h: u32) -> Result<wgpu::Texture> {
        if let Some(i) = self.free.iter().position(|k| k.texture.width() == w && k.texture.height() == h) {
            return Ok(self.free.swap_remove(i).texture);
        }
        crate::Compositor::target(gpu, w, h)
    }

    /// Gives a texture back (the commands that use it are recorded: later ones wait for them).
    pub(crate) fn give(&mut self, texture: wgpu::Texture) {
        self.free.push(Kept { texture, used: self.clock });
    }

    pub(crate) fn bind_drawn(&self, gpu: &Gpu, texture: &wgpu::Texture) -> wgpu::BindGroup {
        gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("finished layer"),
            layout: &self.drawn,
            entries: &[wgpu::BindGroupEntry {
                binding: 5,
                resource: wgpu::BindingResource::TextureView(&texture.create_view(&Default::default())),
            }],
        })
    }

    /// Does `work` on `picture` (code values, premultiplied; it is given back) and gives the
    /// result, to be given back too. `mattes`: the selections, four to a picture. `unit`: a
    /// height's pixels across and up. `middle`: where the picture's middle is.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn run(
        &mut self,
        gpu: &Gpu,
        encoder: &mut wgpu::CommandEncoder,
        picture: wgpu::Texture,
        fine: Option<(wgpu::Texture, u32)>,
        mattes: &[wgpu::Texture],
        work: &Work<'_>,
        unit: (f64, f64),
        middle: (f64, f64),
        code: Code,
    ) -> Result<wgpu::Texture> {
        let mut job = Job { of: self, gpu, encoder, code };
        let mut now = picture;
        // A small picture is drawn from some of its layer's pixels only. Fine writing then makes
        // coarse patterns of its own, which no blur takes away: what is to be hidden, or blurred
        // by more than a pixel, is taken from a picture with all of them.
        let mut calm = match fine {
            Some((t, times)) => Some(job.halved(t, times)?),
            None => None,
        };
        let sharpen = work.finish.sharpen.filter(|s| s.amount > 0.0);
        if let Some(s) = &sharpen {
            let sharp = job.sharpen(&now, s, unit)?;
            let soft = sharp.map(|s| std::mem::replace(&mut now, s));
            // (What is hidden is taken from the picture before it: sharpened first, more of the
            // writing would be left.)
            match soft {
                Some(soft) if calm.is_none() && !work.hides.is_empty() => calm = Some(soft),
                Some(soft) => job.of.give(soft),
                None => {}
            }
        }
        let blurs_calm = work.blurs_calm(unit);
        let (squares_calm, glows_calm) = work.more_calm(unit);
        for (n, h) in work.hides.iter().enumerate() {
            // (The calm picture is made on only while something is still to be made from it.)
            let later = n + 1 < work.hides.len() || blurs_calm || squares_calm || glows_calm;
            let matte = mattes.get(n / 4).ok_or_else(|| Error::Unsupported("a selection was not drawn".into()))?;
            let matte = Some((matte, n % 4));
            if h.mosaic > 0.0 {
                let cells = job.cells(calm.as_ref().unwrap_or(&now), h.mosaic, unit, middle)?;
                calm = job.kept(calm, later || h.blur > 0.0);
                (now, calm) = job.over(now, calm, cells, matte)?;
            }
            if h.blur > 0.0 {
                let s = (h.blur.min(MAX_BLUR) * unit.0, h.blur.min(MAX_BLUR) * unit.1);
                if let Some(soft) = job.softened(calm.as_ref().unwrap_or(&now), s, matte.zip(h.map))? {
                    calm = job.kept(calm, later);
                    (now, calm) = job.over(now, calm, soft, matte)?;
                }
            }
        }
        if work.finish.mosaic > 0.0 {
            let cells = job.cells(calm.as_ref().unwrap_or(&now), work.finish.mosaic, unit, middle)?;
            calm = job.kept(calm, blurs_calm || glows_calm);
            (now, calm) = job.over(now, calm, cells, None)?;
        }
        if let Some(b) = work.finish.blur {
            let s = (b.across.min(MAX_BLUR) * unit.0, b.up.min(MAX_BLUR) * unit.1);
            if let Some(soft) = job.softened(calm.as_ref().filter(|_| blurs_calm).unwrap_or(&now), s, None)? {
                calm = job.kept(calm, glows_calm);
                (now, calm) = job.over(now, calm, soft, None)?;
            }
        }
        if let Some(g) = work.finish.glow() {
            now = job.glow(now, calm.as_ref().filter(|_| glows_calm), g, unit)?;
        }
        if let Some(t) = calm {
            job.of.give(t);
        }
        Ok(now)
    }
}

impl Finisher {
    /// The shadow of a layer whose shape is `shape` (drawn as [`Shadow::shape`] says; it is given
    /// back) on a target of `size`. `own`: the layer as it is on the target, and its opacity, where
    /// that is not 1. `colour`: the shadow's, as the signal `fin_unsig` takes.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn shade(
        &mut self,
        gpu: &Gpu,
        encoder: &mut wgpu::CommandEncoder,
        shape: wgpu::Texture,
        own: Option<(wgpu::Texture, f32)>,
        shadow: &Shadow,
        colour: [f32; 3],
        size: (u32, u32),
        code: Code,
    ) -> Result<wgpu::Texture> {
        let (times, pad) = shadow.plan();
        let mut job = Job { of: self, gpu, encoder, code };
        let s = shadow.blur / f64::from(times);
        let (soft, factor) = job.blurred(&shape, (s, s), Take::Plain, 0.0)?;
        let mut p: Params = bytemuck::Zeroable::zeroed();
        p.a[0] = pad as i32;
        p.b = [factor[0] as f32, factor[1] as f32, 0.0, 0.0];
        p.c = margins(factor);
        p.w[0] = [colour[0], colour[1], colour[2], shadow.opacity.clamp(0.0, 1.0) as f32];
        let own_opacity = own.as_ref().map_or(1.0, |o| o.1);
        p.w[1] = [shadow.offset[0] as f32, shadow.offset[1] as f32, 1.0 / times as f32, own_opacity];
        let pass = Pass::Shade { own: own.is_some() };
        let made = job.pass(pass, size, [&soft, own.as_ref().map_or(&soft, |o| &o.0), &soft], &p)?;
        [Some(soft), Some(shape), own.map(|o| o.0)].into_iter().flatten().for_each(|t| self.give(t));
        Ok(made)
    }
}

/// A selection: the picture it is in, and which of its four.
type Matte<'a> = (&'a wgpu::Texture, usize);
/// A selection made from the picture, and its values where nothing and everything is taken.
type Taken<'a> = (Matte<'a>, ByMap);

/// A blurred picture or a mosaic, in light, and where it is in the full one.
struct Soft {
    texture: wgpu::Texture,
    cells: bool,
    p: Params,
}

/// The passes over one picture.
struct Job<'a> {
    of: &'a mut Finisher,
    gpu: &'a Gpu,
    encoder: &'a mut wgpu::CommandEncoder,
    code: Code,
}

impl Job<'_> {
    /// One pass into a new texture. `from`: the picture read, the full picture, the selection
    /// (any that is not read may be any texture).
    fn pass(
        &mut self,
        pass: Pass,
        size: (u32, u32),
        from: [&wgpu::Texture; 3],
        params: &Params,
    ) -> Result<wgpu::Texture> {
        let gpu = self.gpu;
        let into = self.of.take(gpu, size.0, size.1)?;
        let uniform = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("finish params"),
            size: std::mem::size_of::<Params>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        gpu.queue.write_buffer(&uniform, 0, bytemuck::bytes_of(params));
        let views = from.map(|t| t.create_view(&Default::default()));
        let texture = |binding, v| wgpu::BindGroupEntry { binding, resource: wgpu::BindingResource::TextureView(v) };
        let bind = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("finish pass"),
            layout: &self.of.layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: uniform.as_entire_binding() },
                texture(1, &views[0]),
                texture(2, &views[1]),
                texture(3, &views[2]),
            ],
        });
        let Some(pipeline) = self.of.held.get(gpu, Want::Pass(pass, self.code))? else { return Ok(into) };
        let view = into.create_view(&Default::default());
        let mut p = self.encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("finish"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        p.set_pipeline(&pipeline);
        p.set_bind_group(0, &bind, &[]);
        p.draw(0..3, 0..1);
        drop(p);
        Ok(into)
    }

    /// `texture` blurred by standard deviations `s` (pixels), reduced: with how far.
    fn blurred(
        &mut self,
        texture: &wgpu::Texture,
        s: (f64, f64),
        take: Take,
        threshold: f64,
    ) -> Result<(wgpu::Texture, [u32; 2])> {
        let plans = [plan(s.0), plan(s.1)];
        Ok((self.filtered(texture, plans, take, [threshold, 0.0], None)?, plans.map(|p| p.0)))
    }

    /// `texture` reduced and then blurred as `plans` say, across and up ([`plan`]). `edges`: the
    /// threshold, or from where to where `matte` takes a pixel ([`Take::Taken`]).
    fn filtered(
        &mut self,
        texture: &wgpu::Texture,
        plans: [(u32, f64); 2],
        take: Take,
        edges: [f64; 2],
        matte: Option<Matte<'_>>,
    ) -> Result<wgpu::Texture> {
        let mut take = take;
        let mut now: Option<wgpu::Texture> = None;
        let mut steps: Vec<(usize, bool)> = Vec::new();
        for (axis, (f, _)) in plans.iter().enumerate() {
            steps.extend(std::iter::repeat_n((axis, true), f.trailing_zeros() as usize));
        }
        // (All the halving first: the Gaussians then run over the smallest picture.)
        steps.extend((0..2).filter(|i| plans[*i].1 > 0.0).map(|i| (i, false)));
        if steps.is_empty() {
            steps.push((0, false));
        }
        let mut margin = [0i32; 2];
        for (axis, halve) in steps {
            let from = now.take();
            let src = from.as_ref().unwrap_or(texture);
            let mut size = [src.width(), src.height()];
            let mut p: Params = bytemuck::Zeroable::zeroed();
            let weights: Vec<f64> = if halve {
                // (The picture goes on with its own last pixel, not with the mean of its last few:
                // beyond two reduced pixels of it, however often it is halved, there is no other.)
                size[axis] = (size[axis] - 2 * margin[axis] as u32).div_ceil(2) + 2 * MARGIN as u32;
                p.a = [2, margin[axis] - 1 - 2 * MARGIN, 4, axis as i32];
                margin[axis] = MARGIN;
                vec![0.125, 0.375, 0.375, 0.125]
            } else {
                let half = gaussian(plans[axis].1.max(0.0));
                let r = half.len() as i32 - 1;
                p.a = [1, -r, 2 * r + 1, axis as i32];
                (-r..=r).map(|i| half[i.unsigned_abs() as usize]).collect()
            };
            p.b = [edges[0] as f32, edges[1] as f32, 0.0, 0.0];
            p.b[2] = matte.map_or(0.0, |m| m.1 as f32);
            for (i, w) in weights.iter().enumerate() {
                p.w[i / 4][i % 4] = *w as f32;
            }
            let made = self.pass(Pass::Sum(take), (size[0], size[1]), [src, src, matte.map_or(src, |m| m.0)], &p)?;
            take = Take::Plain;
            if let Some(t) = from {
                self.of.give(t);
            }
            now = Some(made);
        }
        Ok(now.expect("at least one step"))
    }

    /// A picture drawn `times` times twice as large as it is needed, at its size.
    fn halved(&mut self, picture: wgpu::Texture, times: u32) -> Result<wgpu::Texture> {
        let mut now = picture;
        for i in 0..2 * times {
            let axis = (i % 2) as usize;
            let mut size = [now.width(), now.height()];
            size[axis] = (size[axis] / 2).max(1);
            let mut p: Params = bytemuck::Zeroable::zeroed();
            p.a = [2, -1, 4, axis as i32];
            p.w[0] = [0.125, 0.375, 0.375, 0.125];
            let take = if i == 0 { Take::Light } else { Take::Plain };
            let made = self.pass(Pass::Sum(take), (size[0], size[1]), [&now; 3], &p)?;
            self.of.give(now);
            now = made;
        }
        // As code values again, like the picture it goes with.
        let mut p: Params = bytemuck::Zeroable::zeroed();
        p.b = [1.0, 1.0, 0.0, 0.0];
        let whole = Pass::Mix { cells: false, matte: false };
        let made = self.pass(whole, (now.width(), now.height()), [&now; 3], &p)?;
        self.of.give(now);
        Ok(made)
    }

    /// `all`, which is `picture` blurred by `s` pixels, with the colours of what a selection takes
    /// near its edge: what is left out does not bleed into what is hidden. `all` is given back.
    fn joined(
        &mut self,
        all: wgpu::Texture,
        picture: &wgpu::Texture,
        s: (f64, f64),
        (matte, ByMap { range: [none, most], ground }): Taken<'_>,
    ) -> Result<wgpu::Texture> {
        let edges = CLEAR.map(|c| none + (most - none).max(1e-3) * c);
        if ground {
            let mean = self.filtered(picture, [plan(s.0), plan(s.1)], Take::Taken, edges, Some(matte))?;
            let mut p: Params = bytemuck::Zeroable::zeroed();
            (p.b, p.w[0]) = ([1.0, 1.0, 0.0, 0.0], FEW_OF_GROUND);
            let made = self.pass(Pass::Join, (all.width(), all.height()), [&mean, &all, &mean], &p)?;
            [all, mean].into_iter().for_each(|t| self.of.give(t));
            return Ok(made);
        }
        let wide = [plan(s.0 * WIDER[0]), plan(s.1 * WIDER[0])];
        let factor = wide.map(|p| p.0);
        let taken = self.filtered(picture, factor.map(|f| (f, 0.0)), Take::Taken, edges, Some(matte))?;
        // How near the edge is, on the same reduced picture (it has a part of the spread already).
        let near = [(factor[0], s.0), (factor[1], s.1)].map(|(f, s)| {
            let k = f64::from(f);
            (1, (((s * WIDER[1]).powi(2) - (k * k - 1.0) / 4.0) / (k * k)).max(0.0))
        });
        let near = self.filtered(&taken, near, Take::Plain, [0.0; 2], None)?;
        let size = (taken.width(), taken.height());
        let mut p: Params = bytemuck::Zeroable::zeroed();
        p.c = margins(factor);
        let weighed = self.pass(Pass::Weigh, size, [&taken, &near, &taken], &p)?;
        let mean = self.filtered(&weighed, wide.map(|p| (1, p.1)), Take::Plain, [0.0; 2], None)?;
        let own = [plan(s.0).0, plan(s.1).0];
        for i in 0..2 {
            p.b[i] = (factor[i] / own[i]) as f32;
        }
        let (from, to) = (margins(own), margins(factor));
        p.c = [to[0], to[1], from[0], from[1]];
        p.w[0] = FEW;
        let made = self.pass(Pass::Join, (all.width(), all.height()), [&mean, &all, &near], &p)?;
        [all, taken, near, weighed, mean].into_iter().for_each(|t| self.of.give(t));
        Ok(made)
    }

    /// `picture` blurred by `s` pixels (`None`: too little to see); `taken`: near the edge of what
    /// this takes, of that only.
    fn softened(&mut self, picture: &wgpu::Texture, s: (f64, f64), taken: Option<Taken<'_>>) -> Result<Option<Soft>> {
        if s.0 <= LEAST && s.1 <= LEAST {
            return Ok(None);
        }
        let (mut texture, factor) = self.blurred(picture, s, Take::Light, 0.0)?;
        if let Some(taken) = taken {
            texture = self.joined(texture, picture, s, taken)?;
        }
        let mut p: Params = bytemuck::Zeroable::zeroed();
        p.b = [factor[0] as f32, factor[1] as f32, 0.0, 0.0];
        p.c = margins(factor);
        Ok(Some(Soft { texture, cells: false, p }))
    }

    /// `picture` as squares of `size` heights about its middle.
    fn cells(&mut self, picture: &wgpu::Texture, size: f64, unit: (f64, f64), middle: (f64, f64)) -> Result<Soft> {
        let axis = |n: u32, unit: f64, middle: f64| {
            let cell = (size * unit).max(1.0);
            // (Cells lie about the picture's middle; the first one may begin outside.)
            let first = middle + ((0.0 - middle) / cell).floor() * cell;
            let count = ((f64::from(n) - first) / cell - 1e-6).ceil().max(1.0);
            (cell, first, count)
        };
        let (cw, x, nx) = axis(picture.width(), unit.0, middle.0);
        let (ch, y, ny) = axis(picture.height(), unit.1, middle.1);
        let mut p: Params = bytemuck::Zeroable::zeroed();
        p.b = [cw as f32, x as f32, 0.0, 0.0];
        let columns = self.pass(Pass::Cells(Take::Light), (nx as u32, picture.height()), [picture; 3], &p)?;
        p.a[3] = 1;
        p.b = [ch as f32, y as f32, 0.0, 0.0];
        let texture = self.pass(Pass::Cells(Take::Plain), (nx as u32, ny as u32), [&columns; 3], &p)?;
        self.of.give(columns);
        p.b = [cw as f32, ch as f32, 0.0, 0.0];
        p.c = [x as f32, y as f32, 0.0, 0.0];
        Ok(Soft { texture, cells: true, p })
    }

    /// `t` if it is needed later; else given back.
    fn kept(&mut self, t: Option<wgpu::Texture>, needed: bool) -> Option<wgpu::Texture> {
        if needed {
            return t;
        }
        t.into_iter().for_each(|t| self.of.give(t));
        None
    }

    /// `soft` over the picture, by a selection or everywhere; over the calm one too, if there is
    /// one, which the next correction is made from.
    fn over(
        &mut self,
        now: wgpu::Texture,
        calm: Option<wgpu::Texture>,
        soft: Soft,
        matte: Option<Matte<'_>>,
    ) -> Result<(wgpu::Texture, Option<wgpu::Texture>)> {
        let mut p = soft.p;
        p.b[2] = matte.map_or(0.0, |m| m.1 as f32);
        let pass = Pass::Mix { cells: soft.cells, matte: matte.is_some() };
        let mut one = |t: wgpu::Texture| -> Result<wgpu::Texture> {
            let made = self.pass(pass, (t.width(), t.height()), [&soft.texture, &t, matte.map_or(&t, |m| m.0)], &p)?;
            self.of.give(t);
            Ok(made)
        };
        let done = (one(now)?, calm.map(&mut one).transpose()?);
        self.of.give(soft.texture);
        Ok(done)
    }

    /// What is bright in `from` (else in the picture itself), blurred and added to the picture.
    fn glow(
        &mut self,
        now: wgpu::Texture,
        from: Option<&wgpu::Texture>,
        g: &Glow,
        unit: (f64, f64),
    ) -> Result<wgpu::Texture> {
        let s = (g.size.min(MAX_BLUR) * unit.0, g.size.min(MAX_BLUR) * unit.1);
        if s.0 <= LEAST && s.1 <= LEAST {
            return Ok(now);
        }
        let (light, factor) = self.blurred(from.unwrap_or(&now), s, Take::Bright, g.threshold)?;
        let mut p: Params = bytemuck::Zeroable::zeroed();
        p.b = [factor[0] as f32, factor[1] as f32, g.amount as f32, 0.0];
        p.c = margins(factor);
        let made = self.pass(Pass::Glow, (now.width(), now.height()), [&light, &now, &now], &p)?;
        self.of.give(light);
        self.of.give(now);
        Ok(made)
    }

    /// (`None`: too small to see.)
    fn sharpen(&mut self, picture: &wgpu::Texture, s: &Sharpen, unit: (f64, f64)) -> Result<Option<wgpu::Texture>> {
        let r = s.radius.clamp(0.0, MAX_BLUR);
        let r = (r * unit.0, r * unit.1);
        if r.0 <= LEAST && r.1 <= LEAST {
            return Ok(None);
        }
        let (soft, factor) = self.blurred(picture, r, Take::Luma, 0.0)?;
        let mut p: Params = bytemuck::Zeroable::zeroed();
        p.b = [factor[0] as f32, factor[1] as f32, s.amount as f32, s.threshold.max(0.0) as f32];
        p.c = margins(factor);
        let made = self.pass(Pass::Sharpen, (picture.width(), picture.height()), [&soft, picture, picture], &p)?;
        self.of.give(soft);
        Ok(Some(made))
    }
}

/// Where a picture reduced by `factor` begins in its texture.
fn margins(factor: [u32; 2]) -> [f32; 4] {
    let of = |f: u32| if f > 1 { MARGIN as f32 } else { 0.0 };
    [of(factor[0]), of(factor[1]), 0.0, 0.0]
}

/// The reduced picture (`src`) at a place of the full one: a cubic B-spline along each reduced axis.
const UP: &str = r#"
fn fin_up(at: vec2<f32>) -> vec4<f32> {
    let n = vec2<i32>(textureDimensions(src));
    let u = at / p.b.xy - vec2<f32>(0.5) + p.c.xy;
    let i = floor(u);
    let f = u - i;
    let g = vec2<f32>(1.0) - f;
    // Weights of the pixels at -1, 0, 1 and 2.
    var wx = array<f32, 4>(g.x * g.x * g.x / 6.0, (4.0 - 6.0 * f.x * f.x + 3.0 * f.x * f.x * f.x) / 6.0,
        (4.0 - 6.0 * g.x * g.x + 3.0 * g.x * g.x * g.x) / 6.0, f.x * f.x * f.x / 6.0);
    var wy = array<f32, 4>(g.y * g.y * g.y / 6.0, (4.0 - 6.0 * f.y * f.y + 3.0 * f.y * f.y * f.y) / 6.0,
        (4.0 - 6.0 * g.y * g.y + 3.0 * g.y * g.y * g.y) / 6.0, f.y * f.y * f.y / 6.0);
    // (An axis that is not reduced is read as it is.)
    if (p.b.x < 1.5) { wx = array<f32, 4>(0.0, 1.0, 0.0, 0.0); }
    if (p.b.y < 1.5) { wy = array<f32, 4>(0.0, 1.0, 0.0, 0.0); }
    let c = vec2<i32>(round(select(i, u, p.b.xy < vec2<f32>(1.5))));
    var sum = vec4<f32>(0.0);
    for (var y = 0; y < 4; y = y + 1) {
        if (wy[y] == 0.0) { continue; }
        for (var x = 0; x < 4; x = x + 1) {
            if (wx[x] == 0.0) { continue; }
            let q = clamp(c + vec2<i32>(x - 1, y - 1), vec2<i32>(0), n - vec2<i32>(1));
            sum = sum + textureLoad(src, q, 0) * (wx[x] * wy[y]);
        }
    }
    return sum;
}
"#;

pub(crate) fn shader(pass: Pass, code: Code) -> String {
    let mut s = String::from(crate::composite::TRANSFER_FNS);
    s.push_str(&code.wgsl());
    let _ = write!(
        s,
        r#"
struct P {{ a: vec4<i32>, b: vec4<f32>, c: vec4<f32>, w: array<vec4<f32>, {}> }}
@group(0) @binding(0) var<uniform> p: P;
@group(0) @binding(1) var src: texture_2d<f32>;
@group(0) @binding(2) var full: texture_2d<f32>;
@group(0) @binding(3) var matte: texture_2d<f32>;
@vertex
fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {{
    let v = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    return vec4<f32>(v * 2.0 - 1.0, 0.0, 1.0);
}}
// The pass's axis, and a pixel's place on the other one. (Not `at[p.a.w] = x`: Direct3D's shader
// compiler refuses to write, in a loop, to a part of a vector that is chosen while it runs.)
fn along() -> vec2<i32> {{ return vec2<i32>(1 - p.a.w, p.a.w); }}
fn beside(at: vec2<f32>) -> vec2<i32> {{ return vec2<i32>(at) * vec2<i32>(p.a.w, 1 - p.a.w); }}
"#,
        TAPS / 4
    );
    let much =
        "clamp(dot(textureLoad(matte, at, 0), vec4<f32>(vec4<f32>(p.b.z) == vec4<f32>(0.0, 1.0, 2.0, 3.0))), 0.0, 1.0)";
    let take = |t: Take| {
        let body = match t {
            Take::Plain => "return v;",
            Take::Light | Take::Taken => {
                "if (v.a <= 0.0) { return vec4<f32>(0.0); } return vec4<f32>(fin_light(v.rgb / v.a) * v.a, v.a);"
            }
            Take::Bright => {
                "if (v.a <= 0.0) { return vec4<f32>(0.0); } let c = v.rgb / v.a; let much = smoothstep(p.b.x, p.b.x + 0.1, fin_luma(fin_sig(c))) * v.a; return vec4<f32>(max(fin_light(c), vec3<f32>(0.0)) * much, much);"
            }
            Take::Luma => {
                "if (v.a <= 0.0) { return vec4<f32>(0.0); } return vec4<f32>(fin_luma(fin_sig(v.rgb / v.a)) * v.a, 0.0, 0.0, v.a);"
            }
        };
        let share = if t == Take::Taken { format!(" * smoothstep(p.b.x, p.b.y, {much})") } else { String::new() };
        format!(
            "fn fin_take(v: vec4<f32>) -> vec4<f32> {{ {body} }}\nfn fin_at(at: vec2<i32>) -> vec4<f32> {{ return fin_take(textureLoad(src, at, 0)){share}; }}\n"
        )
    };
    match pass {
        Pass::Sum(t) => {
            s.push_str(&take(t));
            s.push_str(
                r#"
@fragment
fn fs(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let first = dot(vec2<i32>(pos.xy), along()) * p.a.x + p.a.y;
    let last = dot(vec2<i32>(textureDimensions(src)), along()) - 1;
    var sum = vec4<f32>(0.0);
    for (var i = 0; i < p.a.z; i = i + 1) {
        sum = sum + fin_at(beside(pos.xy) + along() * clamp(first + i, 0, last)) * p.w[i / 4][i % 4];
    }
    return sum;
}
"#,
            );
        }
        Pass::Cells(t) => {
            s.push_str(&take(t));
            s.push_str(
                r#"
@fragment
fn fs(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let cell = dot(vec2<i32>(pos.xy), along());
    let n = dot(vec2<i32>(textureDimensions(src)), along());
    let from_ = max(p.b.y + f32(cell) * p.b.x, 0.0);
    let to = min(p.b.y + f32(cell + 1) * p.b.x, f32(n));
    var sum = vec4<f32>(0.0);
    var all = 0.0;
    for (var i = i32(floor(from_)); i < min(i32(ceil(to)), n); i = i + 1) {
        let part = min(to, f32(i + 1)) - max(from_, f32(i));
        if (part > 0.0) {
            sum = sum + fin_at(beside(pos.xy) + along() * i) * part;
            all = all + part;
        }
    }
    if (all <= 0.0) {
        return fin_at(beside(pos.xy) + along() * clamp(i32(from_), 0, n - 1));
    }
    return sum / all;
}
"#,
            );
        }
        Pass::Mix { cells, matte } => {
            if !cells {
                s.push_str(UP);
            }
            let soft = if cells {
                "textureLoad(src, clamp(vec2<i32>(floor((pos.xy - p.c.xy) / p.b.xy)), vec2<i32>(0), vec2<i32>(textureDimensions(src)) - vec2<i32>(1)), 0)"
            } else {
                "fin_up(pos.xy)"
            };
            let much = if matte {
                format!("    let m = {much};\n    if (m <= 0.0) {{ return was; }}\n")
            } else {
                "    let m = 1.0;\n".to_string()
            };
            let _ = write!(
                s,
                r#"
@fragment
fn fs(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {{
    let at = vec2<i32>(pos.xy);
    let was = textureLoad(full, at, 0);
{much}    var soft = {soft};
    // (What was opaque stays so: a thousandth of rounding would let the layer below through.)
    if (soft.a > 0.998) {{ soft = soft / soft.a; }}
    var now = vec4<f32>(0.0);
    if (soft.a > 0.0) {{ now = vec4<f32>(fin_dark(soft.rgb / soft.a) * soft.a, soft.a); }}
    if (m >= 1.0) {{ return now; }}
    return was + (now - was) * m;
}}
"#
            );
        }
        // (Half of what is round a pixel on the edge is taken.)
        Pass::Weigh => s.push_str(
            r#"
@fragment
fn fs(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let at = vec2<i32>(pos.xy);
    // (The picture's last pixels, which it goes on with past its end, are not to count more than
    // the others: where few are taken they would be its colour.)
    let inner = vec2<i32>(p.c.xy);
    if (any(at < inner) || any(at >= vec2<i32>(textureDimensions(src)) - inner)) { return vec4<f32>(0.0); }
    return textureLoad(src, at, 0) * clamp(2.0 * textureLoad(full, at, 0).a - 1.0, 0.0, 1.0);
}
"#,
        ),
        Pass::Join => {
            s.push_str(UP);
            s.push_str(&UP.replace("fin_up", "fin_near").replace("src", "matte"));
            s.push_str(
                r#"
@fragment
fn fs(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let all = textureLoad(full, vec2<i32>(pos.xy), 0);
    if (all.a <= 0.0) { return all; }
    let taken = fin_up(pos.xy - p.c.zw);
    // Too little of it would be a few pixels' own colour, which is what is to be hidden.
    let enough = smoothstep(p.w[0].x, p.w[0].y, taken.a / all.a);
    let edge = 1.0 - smoothstep(p.w[0].z, p.w[0].w, fin_near(pos.xy - p.c.zw).a / all.a);
    let t = enough * edge;
    if (t <= 0.0) { return all; }
    return vec4<f32>(mix(all.rgb / all.a, taken.rgb / taken.a, t) * all.a, all.a);
}
"#,
            );
        }
        Pass::Glow => {
            s.push_str(UP);
            s.push_str(crate::looks::GLOW);
        }
        Pass::Shade { own } => {
            s.push_str(UP);
            s.push_str(&crate::looks::shade(own));
        }
        Pass::Sharpen => {
            s.push_str(UP);
            s.push_str(
                r#"
@fragment
fn fs(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let was = textureLoad(full, vec2<i32>(pos.xy), 0);
    if (was.a <= 0.0) { return was; }
    let v = fin_sig(was.rgb / was.a);
    let round_ = fin_up(pos.xy);
    let d = fin_luma(v) - round_.r / max(round_.a, 1e-6);
    let over = d - clamp(d, -p.b.w, p.b.w);
    if (over == 0.0) { return was; }
    return vec4<f32>(fin_unsig(v + vec3<f32>(over * p.b.z)) * was.a, was.a);
}
"#,
            );
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The weights sum to 1 and spread by what was asked (less below a pixel's half).
    #[test]
    fn a_kernels_spread_is_the_one_asked_for() {
        for t in [1e-6, 0.01, 0.3, 1.0, 2.5, 7.0, 10.2] {
            let k = gaussian(t);
            let sum = k[0] + 2.0 * k[1..].iter().sum::<f64>();
            let var = 2.0 * k.iter().enumerate().map(|(i, w)| (i * i) as f64 * w).sum::<f64>();
            assert!((sum - 1.0).abs() < 1e-12, "{t}: {sum}");
            assert!(var < t + 1e-9 && (t < 0.5 || var > t * 0.985), "{t}: {var}");
            assert!(2 * k.len() - 1 <= TAPS, "{t}: {}", k.len());
        }
        assert_eq!(gaussian(0.0), vec![1.0]);
    }

    /// Every way in which a map's selection can be asked for, and whether its blur is for the look.
    #[test]
    fn only_what_plainly_is_a_background_is_blurred_for_its_look() {
        use crate::maps::{Coverage, Taken};
        let ground = |taken: Option<Taken>, turned: bool, invert: bool, colours: bool| {
            let map = Coverage::new(1, 1, &[1.0]).unwrap();
            let map = match taken {
                Some(t) => map.taking(t),
                None => map,
            };
            let shape = MaskShape::Map(Some(std::sync::Arc::new(map)));
            let (x, y, w, h, angle, feather, expansion) = (0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
            let window = crate::Mask { shape, x, y, w, h, angle, feather, expansion, opacity: 0.6, invert: turned };
            let some = crate::secondary::Qualifier { hue: None, saturation: None, luma: None, black: 0.0, white: 1.0 };
            let one = Secondary {
                qualifier: colours.then_some(some),
                window: Some(window),
                invert,
                correction: Correction::NEUTRAL,
                mosaic: 0.0,
                blur: 0.02,
            };
            let list = Secondaries { list: vec![one], ..Default::default() };
            let colour =
                LayerColour { chain: Default::default(), mix: 0.0, secondaries: Some(std::sync::Arc::new(list)) };
            let map = hides(Some(&colour))[0].map.unwrap();
            assert_eq!(map.range, if invert { [0.4, 1.0] } else { [0.0, 0.6] });
            map.ground
        };
        let depth = |near_open, far_open| Some(Taken::Depth { near_open, far_open });
        // The window's invert and the correction's: neither, the one, the other, both.
        const WAYS: [(bool, bool); 4] = [(false, false), (true, false), (false, true), (true, true)];
        for (taken, want) in [
            (Some(Taken::Subject), [false, true, true, false]),
            // Farther than something; nearer than something; between two distances; everything.
            (depth(false, true), [true, false, false, true]),
            (depth(true, false), [false, true, true, false]),
            (depth(false, false), [false; 4]),
            (depth(true, true), [false; 4]),
            (None, [false; 4]),
        ] {
            let is = |colours| WAYS.map(|(turned, invert)| ground(taken, turned, invert, colours));
            assert_eq!(is(false), want, "{taken:?}");
            assert_eq!(is(true), [false; 4], "some colours of {taken:?}");
        }
    }

    /// Every size is made of parts that add up to it, on a picture small enough to be quick.
    #[test]
    fn a_large_blur_is_planned_on_a_smaller_picture() {
        let mut s = 0.01;
        while s < 1100.0 {
            let (f, t) = plan(s);
            assert!(t > 0.0 && t < 10.3, "{s}: {t}");
            let k = f64::from(f);
            let up = if f == 1 { 0.0 } else { k * k / 3.0 + (k * k - 1.0) / 4.0 };
            assert!((t * k * k + up - s * s).abs() < 1e-6 * s * s, "{s}");
            s *= 1.07;
        }
        assert_eq!(plan(3.0).0, 1);
        assert_eq!(plan(3.3).0, 2);
    }

    #[test]
    fn a_grid_lies_on_the_outputs_pixels_unless_the_picture_is_turned_or_enlarged() {
        let part = Rect { x0: 0.0, y0: 0.0, x1: 400.0, y1: 200.0 };
        let none = |_: f64, _: f64| (0.0, 0.0);
        let t = Affine::scale(0.5, 0.5).then(Affine::translate(10.25, 7.0));
        let g = Grid::of(&t, part, none, 8192);
        assert!(g.exact);
        // From 10.25 to 210.25: the middles of 200 pixels, from the tenth on.
        assert_eq!((g.w, g.h, g.to.c, g.to.f), (200, 100, 0.25, 0.0));
        // Mirrored, the same.
        let m = Grid::of(&Affine::scale(-0.5, 0.5).then(Affine::translate(210.25, 7.0)), part, none, 8192);
        assert_eq!((m.w, m.h, m.exact, m.to.apply(400.0, 0.0).0), (200, 100, true, 0.25));
        let turned = Affine::scale(0.5, 0.5).then(Affine::rotate(30.0));
        let g = Grid::of(&turned, part, none, 8192);
        assert_eq!((g.w, g.h, g.exact), (200, 100, false));
        let g = Grid::of(&Affine::scale(3.0, 3.0), part, none, 8192);
        assert_eq!((g.w, g.h, g.exact, g.to), (400, 200, false, Affine::IDENTITY));
        // Text has room round it.
        let g = Grid::of(&Affine::scale(3.0, 3.0), part, |_, _| (12.0, 5.0), 8192);
        assert_eq!((g.w, g.h, g.to.c, g.to.f), (424, 210, 12.0, 5.0));
    }

    #[test]
    fn a_frames_seed_is_its_own_and_always_the_same() {
        let s = Grain::seed(7, "clip-1", 12);
        assert_eq!(s, Grain::seed(7, "clip-1", 12));
        // (Written down: another machine and a later version make the same grain.)
        assert_eq!(s, [2828909851, 413038315]);
        for other in [Grain::seed(8, "clip-1", 12), Grain::seed(7, "clip-2", 12), Grain::seed(7, "clip-1", 13)] {
            assert_ne!(s, other);
        }
    }
}
