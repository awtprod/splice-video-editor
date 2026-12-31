//! The compositor: N layers (a frame's plane textures plus a transform, opacity and crop) drawn
//! into one 16-bit float target at output resolution, blended in linear light.
//!
//! **Deferred conversion.** Y'CbCr → R'G'B' → linear happens inside each layer's own draw, per
//! *output* pixel: there is no full-size float intermediate per frame, and a UHD source shown
//! in a 1080p monitor only converts the 2 million pixels it covers. The target is premultiplied
//! linear light (`Rgba16Float`); [`crate::Presenter`] encodes it for the surface.
//!
//! **One shader per pixel layout.** The fragment shader is generated for each combination of
//! layout (planar / semi-planar / packed, bit depth and shift, chroma subsampling, alpha), how
//! it is sampled (1:1, or bilinear when the layer is scaled or rotated), transfer function and
//! output, and cached. Plane, channel, shift and mask are constants in the code, not uniforms,
//! so there is no per-pixel indirection or `switch`. Integer samples are read exactly
//! (`textureLoad`, or `textureGather` for the 2×2 footprint of a bilinear tap: one fetch for
//! four chroma samples) and normalised and interpolated in f32, honouring chroma siting.

use std::fmt::Write as _;

use splice_media::{AlphaMode, Family, Matrix, Primaries, Range, Transfer};

use crate::colour::{BlendMode, ColourCache, LayerColour, ToneMap};
use crate::convert::Linearize;
use crate::finish::{Code, Finish, Finisher, Grid, Pass, Take, Work};
use crate::looks::Shadow;
use crate::pipelines::{Ahead, Layouts, Want};
use crate::through::{Sheet, Through};
use crate::upload::GpuFrame;
use crate::{Error, Gpu, Result};

/// The target format of every composite.
pub const TARGET_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;

/// Bind group 0 of every pipeline: four plane textures (unused slots repeat plane 0) and the
/// nearest sampler used for gathers.
pub(crate) fn frame_bind_layout(device: &wgpu::Device) -> wgpu::BindGroupLayout {
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("frame planes"),
        entries: &frame_bind_entries(),
    })
}

/// What [`frame_bind_layout`] binds.
pub(crate) fn frame_bind_entries() -> [wgpu::BindGroupLayoutEntry; 5] {
    let tex = |binding| wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Uint,
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        },
        count: None,
    };
    [
        tex(0),
        tex(1),
        tex(2),
        tex(3),
        wgpu::BindGroupLayoutEntry {
            binding: 4,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::NonFiltering),
            count: None,
        },
    ]
}

/// A 2-D affine map from source luma pixels to output pixels:
/// `x' = a·x + b·y + c`, `y' = d·x + e·y + f` (pixel edges at integers, centres at +0.5).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Affine {
    pub a: f64,
    pub b: f64,
    pub c: f64,
    pub d: f64,
    pub e: f64,
    pub f: f64,
}

impl Affine {
    pub const IDENTITY: Affine = Affine { a: 1.0, b: 0.0, c: 0.0, d: 0.0, e: 1.0, f: 0.0 };

    pub fn translate(x: f64, y: f64) -> Affine {
        Affine { c: x, f: y, ..Self::IDENTITY }
    }

    pub fn scale(sx: f64, sy: f64) -> Affine {
        Affine { a: sx, e: sy, ..Self::IDENTITY }
    }

    /// Rotation by `degrees` counter-clockwise on screen (y down) about the origin.
    pub fn rotate(degrees: f64) -> Affine {
        let (s, c) = degrees.to_radians().sin_cos();
        Affine { a: c, b: s, c: 0.0, d: -s, e: c, f: 0.0 }
    }

    /// `self` after `first`: applies `first`, then `self`.
    pub fn then(self, after: Affine) -> Affine {
        let m = after;
        Affine {
            a: m.a * self.a + m.b * self.d,
            b: m.a * self.b + m.b * self.e,
            c: m.a * self.c + m.b * self.f + m.c,
            d: m.d * self.a + m.e * self.d,
            e: m.d * self.b + m.e * self.e,
            f: m.d * self.c + m.e * self.f + m.f,
        }
    }

    /// Scales a `w`×`h` picture (with pixel aspect `par`) to fit inside `out_w`×`out_h`,
    /// centred (letterbox or pillarbox).
    pub fn fit(w: u32, h: u32, par: f64, out_w: u32, out_h: u32) -> Affine {
        Self::fit_into(w, h, par, 0.0, 0.0, out_w as f64, out_h as f64)
    }

    /// Fits a frame to an `out_w`×`out_h` monitor with its pixel aspect ratio (a 720×576 frame
    /// with 16:15 pixels shows 4:3).
    pub fn fit_frame(frame: &GpuFrame, out_w: u32, out_h: u32) -> Affine {
        let par = frame.sample_aspect_ratio.map_or(1.0, |r| r.to_f64()).clamp(0.01, 100.0);
        Self::fit(frame.width, frame.height, par, out_w, out_h)
    }

    /// As [`Affine::fit`], into the rectangle at (`x`, `y`) of `rw`×`rh` output pixels.
    pub fn fit_into(w: u32, h: u32, par: f64, x: f64, y: f64, rw: f64, rh: f64) -> Affine {
        let dw = w as f64 * par.max(1e-6);
        let s = (rw / dw).min(rh / h as f64);
        let (ow, oh) = (dw * s, h as f64 * s);
        Affine { a: s * par.max(1e-6), b: 0.0, c: x + (rw - ow) / 2.0, d: 0.0, e: s, f: y + (rh - oh) / 2.0 }
    }

    pub fn apply(&self, x: f64, y: f64) -> (f64, f64) {
        (self.a * x + self.b * y + self.c, self.d * x + self.e * y + self.f)
    }

    pub fn inverse(&self) -> Option<Affine> {
        let det = self.a * self.e - self.b * self.d;
        if det.abs() < 1e-12 || !det.is_finite() {
            return None;
        }
        let (a, b, d, e) = (self.e / det, -self.b / det, -self.d / det, self.a / det);
        Some(Affine { a, b, c: -(a * self.c + b * self.f), d, e, f: -(d * self.c + e * self.f) })
    }

    /// Identity scale with a whole-pixel offset: every output pixel is exactly one source pixel.
    pub fn is_pixel_exact(&self) -> bool {
        self.a == 1.0
            && self.e == 1.0
            && self.b == 0.0
            && self.d == 0.0
            && self.c.fract() == 0.0
            && self.f.fract() == 0.0
    }
}

/// How a layer combines with what is below it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Blend {
    /// Premultiplied "over" in linear light (the normal case).
    Over,
    /// Write the layer's straight colour and alpha, ignoring what is below (tests and the
    /// single-frame [`crate::Converter`]).
    Replace,
}

/// Where layers are blended (opacity, "over", dissolves).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum BlendSpace {
    /// In linear light, in the target's primaries ([`WORKING_SPACE`]). The target holds
    /// premultiplied linear light.
    #[default]
    Linear,
    /// On the gamma-encoded signal (R'G'B' with the target's transfer: the inverse of the curve
    /// each layer was linearised with, so an SDR BT.709 layer is blended on its own R'G'B'
    /// values). This is how the reference application, and most editors' Rec.709 timelines,
    /// mix: a 50 % dissolve of black and white is code 50 %, not 50 % light. The target then
    /// holds premultiplied **signal**, not linear light; see `splice-engine`, which converts it
    /// for presentation.
    Signal,
}

/// A hard or soft straight edge, in output pixels: the layer is kept where
/// `normal · centre < offset` (pixel centres at +0.5), faded over `softness` pixels when that is
/// positive. A wipe is one moving edge.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EdgeMask {
    pub normal: [f64; 2],
    pub offset: f64,
    pub softness: f64,
}

/// What a composite writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum OutputMode {
    /// Linear light (`Linearize` decides scene or display referred).
    Linear,
    /// The R'G'B'A signal before the transfer function (tests, headless PNGs). Use with one
    /// `Replace` layer.
    Signal,
}

/// A rectangle in source pixels: `x0 ≤ x < x1`, `y0 ≤ y < y1`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub x0: f64,
    pub y0: f64,
    pub x1: f64,
    pub y1: f64,
}

/// One layer of a composite.
pub struct Layer<'a> {
    pub frame: &'a GpuFrame,
    /// Source pixels → output pixels.
    pub transform: Affine,
    /// 0..1, multiplies alpha.
    pub opacity: f32,
    /// The part of the source shown; `None` for all of it.
    pub crop: Option<Rect>,
    /// Softens the crop: alpha ramps from 0 at the crop line to 1 at this distance inside it,
    /// in units of the picture's height (horizontal edges scaled by the display aspect, so the
    /// ramp is the same number of pixels on every side). 0: a hard crop.
    pub crop_feather: f32,
    /// Multiplies the layer's R'G'B' signal before it is linearised: 1 leaves it, 0 is black. A
    /// dip to black is a gain on the layer's own picture (it does not reveal what is below).
    pub gain: f32,
    /// A dip through another colour than black: its R'G'B' codes (sRGB, 0..1), and how much of the
    /// layer's own picture is that colour (0..1). Over all of the layer's effects.
    pub dip: Option<([f32; 3], f32)>,
    /// Keeps only one side of a straight edge (wipes).
    pub edge: Option<EdgeMask>,
    pub blend: Blend,
    /// The layer's colour nodes (grade, LUTs), run on the working signal.
    pub colour: Option<LayerColour>,
    /// How the layer combines with what is below (in the blend space).
    pub mode: BlendMode,
    /// A picture file whose transfer the file does not tag (PNG, TIFF, JPEG), read as the
    /// reference and most editors read pictures: on an SDR timeline its code values are the
    /// working signal; in an HDR program it is sRGB light with 203 cd/m² as white
    /// (`render_movie._hdr_still_filter`). A tagged transfer is read as tagged.
    pub graphic: bool,
    /// Masks, the chroma key, the stabilised picture, the matte view ([`crate::fx`]).
    pub fx: Option<crate::fx::LayerFx>,
    /// Sharpen, blur and grain, and what the hidden selections need ([`crate::finish`]).
    pub finish: Option<Finish>,
    /// The shadow under it ([`crate::looks`]).
    pub shadow: Option<Shadow>,
    /// Drawn flat, it is seen in perspective ([`crate::through`]; a wipe's edge stays the output's).
    pub through: Option<Through>,
}

impl<'a> Layer<'a> {
    pub fn new(frame: &'a GpuFrame, transform: Affine) -> Layer<'a> {
        Layer {
            frame,
            transform,
            opacity: 1.0,
            crop: None,
            crop_feather: 0.0,
            gain: 1.0,
            dip: None,
            edge: None,
            blend: Blend::Over,
            colour: None,
            mode: BlendMode::Normal,
            graphic: false,
            fx: None,
            finish: None,
            shadow: None,
            through: None,
        }
    }

    /// The layer as it is drawn flat on `sheet`, and what of it is left for the picture.
    fn flat(&self, sheet: &Sheet) -> (Layer<'a>, Layer<'a>) {
        let matte = self.fx.as_ref().is_some_and(|f| f.matte_view);
        let k = sheet.fine;
        let to = Affine { c: -sheet.from[0] * k, f: -sheet.from[1] * k, ..Affine::scale(k, k) };
        let shadow = self.shadow.map(|s| Shadow { offset: s.offset.map(|v| v * k), blur: s.blur * k, ..s });
        let flat = Layer {
            crop: self.crop,
            crop_feather: self.crop_feather,
            gain: self.gain,
            dip: self.dip,
            colour: self.colour.clone(),
            graphic: self.graphic,
            fx: self.fx.clone(),
            finish: self.finish.clone(),
            shadow,
            opacity: if matte { self.opacity } else { 1.0 },
            ..Layer::new(self.frame, self.transform.then(to))
        };
        let seen = Layer {
            opacity: if matte { 1.0 } else { self.opacity },
            mode: if matte { BlendMode::Normal } else { self.mode },
            edge: self.edge,
            ..Layer::new(self.frame, Affine::IDENTITY)
        };
        (flat, seen)
    }

    /// The shadow it has, if any of it shows.
    fn shadowed(&self) -> Option<&Shadow> {
        let matte = self.fx.as_ref().is_some_and(|f| f.matte_view);
        self.shadow.as_ref().filter(|s| s.opacity > 0.0 && self.opacity > 0.0 && !matte)
    }

    /// What gives its shape: all of it that covers anything, at full opacity, placed by `after`.
    fn shape(&self, after: Affine) -> Layer<'a> {
        let finish = self.finish.as_ref();
        let finish = finish.map(|f| Finish { height: f.height, alone: f.alone, ..Default::default() });
        Layer {
            crop: self.crop,
            crop_feather: self.crop_feather,
            fx: self.fx.clone().map(|f| crate::fx::LayerFx { matte_view: false, ..f }),
            finish,
            ..Layer::new(self.frame, self.transform.then(after))
        }
    }

    /// What its shadow is drawn as, from a picture of the target. (A wipe cuts both, and they dip as
    /// one.)
    fn under(&self) -> Layer<'a> {
        let finish = Some(Finish { alone: true, ..Default::default() });
        let whole = Layer::new(self.frame, Affine::IDENTITY);
        Layer { edge: self.edge, gain: self.gain, dip: self.dip, finish, ..whole }
    }
}

/// What a layer is drawn for.
#[derive(Clone, Copy)]
enum Stage<'a> {
    /// The composite.
    Layer,
    /// Its picture for the passes of [`crate::finish`], over the whole target (else: its own edges
    /// are the picture's).
    Develop { whole: bool },
    /// How much of it is selected, to be hidden.
    Mattes,
    /// The composite, from what the passes made.
    Finished(&'a Finished),
    /// The composite, from the flat layer, in perspective.
    Through(&'a Finished, &'a Sheet),
}

/// A layer's picture as the passes made it.
struct Finished {
    texture: wgpu::Texture,
    bind: wgpu::BindGroup,
    grid: Grid,
}

/// Settings shared by every layer of a composite.
#[derive(Clone, Copy, Debug)]
pub struct ComposeSettings {
    pub linearize: Linearize,
    /// cd/m² that maps to 1.0 for display-referred and PQ output.
    pub ref_white: f32,
    /// HLG display peak for the OOTF, cd/m².
    pub hlg_peak: f32,
    /// Premultiplied linear background.
    pub background: [f64; 4],
    pub output: OutputMode,
    /// The target's primaries: every layer is converted into them in linear light before it is
    /// blended (see [`WORKING_SPACE`]).
    pub target_primaries: Primaries,
    /// Where layers blend: linear light (default) or the gamma-encoded signal.
    pub blend_space: BlendSpace,
    /// PQ and HLG layers are tone mapped to SDR (an SDR timeline), as the reference does; `None`
    /// passes their light through (HDR output, and the player).
    pub tone_map: Option<ToneMap>,
    /// The curve of the working signal: SDR (the BT.709 family, as [`Linearize`] says), or an
    /// HDR program's PQ or HLG (every layer is brought into it with 203 cd/m² as reference
    /// white, and blends on it). HDR programs need [`BlendSpace::Signal`].
    pub signal: SignalCurve,
}

/// The working signal's curve (see [`ComposeSettings::signal`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SignalCurve {
    #[default]
    Sdr,
    Pq,
    Hlg,
}

/// Where the compositor does what, in one place:
///
/// * **Scaling** (resampling a layer to the output) happens on the layer's own samples, in its
///   signal domain (Y'CbCr or R'G'B' before the transfer function), premultiplied by alpha.
/// * **Blending** (opacity, over, dissolves) happens in **linear light, in the target's
///   primaries** (`ComposeSettings::target_primaries`, BT.709 by default): each layer is
///   linearised with its own transfer function and converted from its own primaries with a
///   3×3 matrix (Bradford-adapted when the white points differ).
/// * **Colour** (tone mapping of HDR sources on SDR timelines, input LUT, grade, look LUT) runs on
///   the **working signal** between reading and blending: see [`crate::colour`].
pub const WORKING_SPACE: &str =
    "scaling: source signal domain, premultiplied; blending: linear light in the target's primaries";

impl Default for ComposeSettings {
    fn default() -> Self {
        ComposeSettings {
            linearize: Linearize::Scene,
            ref_white: 100.0,
            hlg_peak: 1000.0,
            background: [0.0, 0.0, 0.0, 1.0],
            output: OutputMode::Linear,
            target_primaries: Primaries::Bt709,
            blend_space: BlendSpace::Linear,
            tone_map: None,
            signal: SignalCurve::Sdr,
        }
    }
}

/// A component's place in the planes, as compiled into a shader.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Slot {
    plane: u8,
    channel: u8,
    shift: u8,
    depth: u8,
}

/// How one plane is stored in its texture.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct PlaneKey {
    /// log2 of the horizontal and vertical subsampling.
    lw: u8,
    lh: u8,
    /// Consecutive samples per texel (1, 2 or 4; see [`crate::upload`]).
    pack: u8,
    /// Channels per sample (1 for planar, 2 for semi-planar chroma, 4 for packed RGBA).
    channels: u8,
}

/// Everything that changes the generated code.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct ShaderKey {
    /// 0 Y'CbCr, 1 R'G'B', 2 gray.
    family: u8,
    /// Y/R, Cb/G, Cr/B, A.
    slots: [Option<Slot>; 4],
    /// Per plane: subsampling, packing and channels.
    planes: Vec<PlaneKey>,
    pixel_exact: bool,
    premultiplied: bool,
    transfer: Transfer,
    display: bool,
    output: OutputMode,
    blend: Blend,
    blend_space: BlendSpace,
    /// The layer has a colour chain.
    colour: bool,
    /// It has secondary corrections ([`crate::secondary`]).
    secondaries: bool,
    /// It has colour work besides them.
    graded: bool,
    /// That work goes from keyframe to keyframe.
    next: bool,
    /// It has tone, vibrance or hue curves.
    more: bool,
    /// PQ/HLG tone mapped to SDR.
    tone_map: bool,
    /// A camera's log curve ([`crate::input`]).
    camera: bool,
    mode: BlendMode,
    signal: SignalCurve,
    /// See [`Layer::graphic`].
    graphic: bool,
    /// The layer's primaries are the target's (tagged).
    target_primaries: bool,
    /// Blending on the signal, a BT.709-curve layer already in the target's primaries: linearising
    /// and encoding again is the identity, so the layer's R'G'B' is used as it is (exactly, not
    /// through two `pow`s, so a picture drawn twice, as a nested sequence is, lands on the same
    /// 16-bit float values as drawn once).
    passthrough: bool,
    /// The chroma key: 0 none, 1 on the Y'CbCr samples, 2 on R'G'B' (converted to Cb/Cr).
    fx_key: u8,
    fx_masks: bool,
    /// One of the masks is one of [`crate::maps`]; one of the corrections' windows is.
    maps: (bool, bool),
    /// Its pixels are placed by the stabilisation already: only its maps are still to be.
    map_stab: bool,
    /// Reads through a stabilised picture's per-frame transform.
    fx_stab: bool,
    /// Reads through a lens correction (a finished layer: places its masks through it).
    fx_lens: bool,
    fx_luma: bool,
    /// Draws the alpha as opaque grey.
    fx_matte: bool,
    /// Draws what the hiding corrections select.
    mattes: bool,
    /// Read from what [`crate::finish`] made of it, in the blend space.
    finished: bool,
    grain: bool,
    vignette: bool,
    /// See [`Layer::dip`].
    dip: bool,
    /// What a finished layer, grain and a dip are computed in.
    code: Option<Code>,
    /// A finished layer seen in perspective.
    through: bool,
}

impl ShaderKey {
    /// Takes the working-signal path (colour, tone map or a blend mode).
    fn working(&self) -> bool {
        self.output == OutputMode::Linear
            && (self.finished
                || self.colour
                || self.tone_map
                || self.camera
                || self.mode != BlendMode::Normal
                || self.signal != SignalCurve::Sdr
                || self.graphic)
    }

    fn has_maps(&self) -> bool {
        self.maps.0 || self.maps.1
    }

    fn of(layer: &Layer<'_>, stage: Stage<'_>, settings: &ComposeSettings) -> Result<ShaderKey> {
        let key = ShaderKey::plain(layer, settings)?;
        Ok(match stage {
            Stage::Layer => key,
            Stage::Develop { .. } => ShaderKey { grain: false, vignette: false, dip: false, code: None, ..key },
            Stage::Mattes => ShaderKey { mattes: true, grain: false, vignette: false, dip: false, code: None, ..key },
            Stage::Finished(f) => key.finished(f.grid.exact, settings),
            Stage::Through(..) => ShaderKey { through: true, ..key.finished(false, settings) },
        })
    }

    /// A layer's key as it is drawn from its passes.
    fn finished(self, exact: bool, settings: &ComposeSettings) -> ShaderKey {
        ShaderKey {
            finished: true,
            code: (self.grain || self.vignette || self.dip || self.blend_space == BlendSpace::Linear)
                .then_some(Code::of(settings)),
            family: 3,
            slots: [None; 4],
            planes: Vec::new(),
            pixel_exact: exact,
            premultiplied: false,
            transfer: Transfer::Bt709,
            colour: false,
            secondaries: false,
            graded: false,
            next: false,
            more: false,
            tone_map: false,
            camera: false,
            graphic: false,
            target_primaries: false,
            passthrough: false,
            fx_key: 0,
            fx_stab: false,
            maps: (self.maps.0, false),
            map_stab: self.maps.0 && self.fx_stab,
            // (Its pixels are where the correction put them; its masks are still to be placed.)
            fx_lens: self.fx_lens && self.fx_masks,
            fx_luma: false,
            ..self
        }
    }

    pub(crate) fn source(&self) -> String {
        generate(self)
    }

    /// What of its pipeline is not in the shader: the layout and the blending.
    pub(crate) fn fixed<'a>(&self, layouts: &'a Layouts) -> (&'a wgpu::PipelineLayout, Option<wgpu::BlendState>) {
        let layout = match self {
            _ if self.finished => &layouts.finished,
            _ if self.working() || self.has_maps() => &layouts.full,
            _ => &layouts.layer,
        };
        let over = !(self.working() && self.mode != BlendMode::Normal) && self.blend == Blend::Over;
        (layout, over.then_some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING))
    }

    fn plain(layer: &Layer<'_>, settings: &ComposeSettings) -> Result<ShaderKey> {
        let (frame, transform, blend) = (layer.frame, &layer.transform, layer.blend);
        let layout = &frame.layout;
        let color = &frame.color;
        // Y'CbCr-layout samples tagged with the identity matrix (H.273 0, "GBR") are R'G'B'
        // stored in the Y, Cb and Cr planes as G, B and R: read them as RGB.
        let gbr = layout.family == Family::Yuv && color.matrix == Matrix::Rgb;
        if gbr && (layout.log2_chroma_w != 0 || layout.log2_chroma_h != 0) {
            return Err(Error::Unsupported(format!("identity (RGB) matrix on subsampled {}", layout.ffmpeg_name)));
        }
        if layout.planes.len() > 4 || layout.components.len() > 4 || layout.components.is_empty() {
            return Err(Error::Unsupported(format!("{} planes", layout.planes.len())));
        }
        let family = match layout.family {
            _ if gbr => 1,
            Family::Yuv => 0,
            Family::Rgb => 1,
            Family::Gray => 2,
        };
        let slot =
            |c: &splice_media::Component| Slot { plane: c.plane, channel: c.channel, shift: c.shift, depth: c.depth };
        let comps: Vec<Slot> = layout.components.iter().map(slot).collect();
        let mut slots = [None; 4];
        match (layout.family, comps.len()) {
            (Family::Gray, 1) => slots[0] = Some(comps[0]),
            (Family::Gray, 2) => {
                slots[0] = Some(comps[0]);
                slots[3] = Some(comps[1]);
            }
            (_, n) if gbr && n < 3 => {
                return Err(Error::Unsupported(format!("{} has too few components for GBR", layout.ffmpeg_name)));
            }
            _ if gbr => {
                // (Y, Cb, Cr) = (G, B, R): R from Cr, G from Y, B from Cb.
                slots[0] = Some(comps[2]);
                slots[1] = Some(comps[0]);
                slots[2] = Some(comps[1]);
                slots[3] = comps.get(3).copied();
            }
            _ => {
                for (i, c) in comps.iter().enumerate() {
                    slots[i] = Some(*c);
                }
            }
        }
        if !layout.has_alpha {
            slots[3] = None;
        }
        if family != 2 && slots[..3].iter().any(Option::is_none) {
            return Err(Error::Unsupported(format!("{} has too few components", layout.ffmpeg_name)));
        }
        if family == 0 && color.matrix.coefficients().is_none() {
            return Err(Error::Unsupported(format!("{:?} matrix", color.matrix)));
        }
        let fx = layer.fx.as_ref();
        let fx_matte = fx.is_some_and(|f| f.matte_view) && settings.output == OutputMode::Linear;
        let fx_stab = fx.is_some_and(|f| f.stabilised.is_some());
        let grain = !fx_matte
            && settings.output == OutputMode::Linear
            && layer.finish.as_ref().is_some_and(|f| f.grain().is_some());
        let fx_lens = fx.is_some_and(|f| f.lens.is_some_and(|l| l.amount != 0.0));
        let vignette = !fx_matte
            && settings.output == OutputMode::Linear
            && layer.finish.as_ref().is_some_and(|f| f.vignette().is_some());
        let dip = !fx_matte && settings.output == OutputMode::Linear && layer.dip.is_some_and(|d| d.1 > 0.0);
        let stab_exact = fx.and_then(|f| f.stabilised).is_none_or(|s| s.inner.is_pixel_exact());
        Ok(ShaderKey {
            family,
            slots,
            planes: layout
                .planes
                .iter()
                .zip(&frame.pack)
                .map(|(p, &pack)| PlaneKey { lw: p.log2_w, lh: p.log2_h, pack, channels: p.channels })
                .collect(),
            pixel_exact: transform.is_pixel_exact() && stab_exact && !fx_lens,
            premultiplied: frame.alpha == AlphaMode::Premultiplied,
            transfer: color.transfer,
            display: settings.linearize == Linearize::Display,
            output: settings.output,
            blend,
            blend_space: settings.blend_space,
            colour: !fx_matte && layer.colour.as_ref().is_some_and(|c| !c.is_identity()),
            secondaries: !fx_matte && layer.colour.as_ref().is_some_and(|c| c.secondaries.is_some()),
            graded: !fx_matte && layer.colour.as_ref().is_some_and(|c| !c.chain.is_identity()),
            next: !fx_matte && layer.colour.as_ref().is_some_and(LayerColour::moves),
            more: !fx_matte && layer.colour.as_ref().is_some_and(|c| c.chain.has_more()),
            camera: !fx_matte && settings.output == OutputMode::Linear && color.transfer.is_camera(),
            tone_map: !fx_matte
                && settings.signal == SignalCurve::Sdr
                && settings.tone_map.is_some()
                && matches!(color.transfer, Transfer::Pq | Transfer::Hlg),
            mode: if fx_matte { BlendMode::Normal } else { layer.mode },
            signal: settings.signal,
            graphic: !fx_matte
                && layer.graphic
                && !matches!(color.transfer, Transfer::Pq | Transfer::Hlg | Transfer::Camera(..)),
            target_primaries: !color.guessed.primaries && color.primaries == settings.target_primaries,
            passthrough: settings.blend_space == BlendSpace::Signal
                && settings.signal == SignalCurve::Sdr
                && settings.output == OutputMode::Linear
                && color.transfer == Transfer::Bt709
                && (color.guessed.primaries || color.primaries == settings.target_primaries),
            fx_key: match fx.and_then(|f| f.key.as_ref()) {
                None => 0,
                Some(_) if family == 0 => 1,
                Some(_) => 2,
            },
            fx_masks: fx.is_some_and(|f| !f.masks.is_empty()),
            maps: (
                fx.is_some_and(|f| f.masks.iter().any(crate::maps::is)),
                !fx_matte && layer.colour.as_ref().is_some_and(crate::maps::in_windows),
            ),
            map_stab: false,
            fx_stab,
            fx_lens,
            fx_luma: fx.is_some_and(|f| f.luma.is_some()),
            fx_matte,
            mattes: false,
            finished: false,
            grain,
            vignette,
            dip,
            code: (grain || vignette || dip).then(|| Code::of(settings)),
            through: false,
        })
    }
}

/// The per-layer uniform block (matches `L` in the generated WGSL).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, bytemuck::Pod, bytemuck::Zeroable)]
struct LayerParams {
    /// Output pixel → source pixel: x = inv0 · (x', y', 1), y = inv1 · (x', y', 1).
    inv0: [f32; 4],
    inv1: [f32; 4],
    crop: [f32; 4],
    /// The four corners of the layer in NDC: (c0, c1), (c2, c3).
    quad: [[f32; 4]; 2],
    offset: [f32; 4],
    scale: [f32; 4],
    m_r: [f32; 4],
    m_g: [f32; 4],
    m_b: [f32; 4],
    /// Per plane: texture width, texture height, width and height in samples.
    plane_size: [[f32; 4]; 4],
    /// Per plane: 1 / texture width, 1 / texture height.
    plane_inv: [[f32; 4]; 4],
    /// Rows of the linear-light matrix from the layer's primaries to the target's.
    prim: [[f32; 4]; 3],
    siting: [f32; 2],
    opacity: f32,
    hlg_lw: f32,
    ref_white: f32,
    gain: f32,
    /// The picture's display width / height.
    aspect: f32,
    _pad: f32,
    /// Edge mask: normal x, normal y, offset, softness (normal (0, 0): none).
    edge: [f32; 4],
    /// Soft crop: feather (0: none), display aspect of the picture.
    soft: [f32; 4],
    /// Tone map: reference white, Möbius parameter, peak; the colour chain's keyframe mix.
    tm: [f32; 4],
    /// HDR programs: rows of BT.709 → the target's primaries (a graded HDR layer is graded in
    /// BT.709 linear light, as the reference grades it; `prim` then goes to BT.709).
    prim2: [[f32; 4]; 3],
    /// `prim` as it is without colour work.
    plain: [[f32; 4]; 3],
    /// Grain ([`crate::finish::grain_params`]) and heights per pixel of the layer.
    grain: [f32; 4],
    grain_seed: [u32; 4],
    grain_at: [f32; 4],
    /// A dip's colour (the blend's signal; an HDR program: light in the target's primaries), and
    /// how much of it there is.
    dip: [f32; 4],
    vignette: [f32; 4],
    /// Perspective: the third row of output pixel → sheet pixel, what there is of the sheet, and the
    /// lens it is seen through ([`crate::through::FNS`]).
    persp: [[f32; 4]; 4],
    /// Masks, key and stabilisation ([`crate::fx`]).
    fx: crate::fx::FxParams,
}

const PARAM_STRIDE: u64 = 2304;
const _: () = assert!(std::mem::size_of::<LayerParams>() as u64 <= PARAM_STRIDE);

/// A picture's display width / height.
fn picture_aspect(frame: &GpuFrame) -> f64 {
    let par = frame.sample_aspect_ratio.map_or(1.0, |r| r.to_f64()).clamp(0.01, 100.0);
    frame.width as f64 * par / frame.height as f64
}

/// A dip's colour as [`LayerParams::dip`] has it.
pub(crate) fn dip_colour(codes: [f32; 3], settings: &ComposeSettings, much: f32) -> [f32; 4] {
    let codes = codes.map(|c| f64::from(c.clamp(0.0, 1.0)));
    let [r, g, b] = if settings.signal == SignalCurve::Sdr {
        codes
    } else {
        // sRGB light, as a title's colour is read.
        let light = codes.map(|c| if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) });
        Primaries::Bt709.conversion_to(settings.target_primaries).map(|m| (0..3).map(|i| m[i] * light[i]).sum())
    };
    [r as f32, g as f32, b as f32, much]
}

fn params(
    layer: &Layer<'_>,
    stage: Stage<'_>,
    out_w: u32,
    out_h: u32,
    settings: &ComposeSettings,
) -> Result<LayerParams> {
    let frame = layer.frame;
    let layout = &frame.layout;
    let color = &frame.color;
    let inv = layer.transform.inverse().ok_or(Error::Unsupported("the layer's transform is singular".into()))?;
    let (w, h) = (frame.width as f64, frame.height as f64);
    let crop = layer.crop.unwrap_or(Rect { x0: 0.0, y0: 0.0, x1: w, y1: h });
    let mut crop = Rect { x0: crop.x0.max(0.0), y0: crop.y0.max(0.0), x1: crop.x1.min(w), y1: crop.y1.min(h) };
    if let Stage::Finished(f) = stage
        && layer.finish.as_ref().is_some_and(|f| f.alone)
    {
        // The blur of text goes on past the text's picture, up to where the layer is cropped.
        let (g, to) = (&f.grid, &f.grid.to);
        let x = [-to.c / to.a, (f64::from(g.w) - to.c) / to.a];
        let y = [-to.f / to.e, (f64::from(g.h) - to.f) / to.e];
        let all = Rect { x0: x[0].min(x[1]), y0: y[0].min(y[1]), x1: x[0].max(x[1]), y1: y[0].max(y[1]) };
        crop = layer.crop.map_or(all, |c| Rect {
            x0: c.x0.max(all.x0),
            y0: c.y0.max(all.y0),
            x1: c.x1.min(all.x1),
            y1: c.y1.min(all.y1),
        });
    }
    let ndc = |(x, y): (f64, f64)| [(2.0 * x / out_w as f64 - 1.0) as f32, (1.0 - 2.0 * y / out_h as f64) as f32];
    let t = &layer.transform;
    // The matte view draws the whole picture: what the crop removes is opaque black there (as
    // `gl-preview.js`), not the layers below.
    let matte = layer.fx.as_ref().is_some_and(|f| f.matte_view) && settings.output == OutputMode::Linear;
    let quad = if matte { Rect { x0: 0.0, y0: 0.0, x1: w, y1: h } } else { crop };
    let c0 = ndc(t.apply(quad.x0, quad.y0));
    let c1 = ndc(t.apply(quad.x1, quad.y0));
    let c2 = ndc(t.apply(quad.x0, quad.y1));
    let c3 = ndc(t.apply(quad.x1, quad.y1));
    let gbr = layout.family == Family::Yuv && color.matrix == Matrix::Rgb;
    let as_rgb = layout.family == Family::Rgb || gbr;
    let mut p = LayerParams {
        inv0: [inv.a as f32, inv.b as f32, inv.c as f32, 0.0],
        inv1: [inv.d as f32, inv.e as f32, inv.f as f32, 0.0],
        crop: [crop.x0 as f32, crop.y0 as f32, crop.x1 as f32, crop.y1 as f32],
        quad: [[c0[0], c0[1], c1[0], c1[1]], [c2[0], c2[1], c3[0], c3[1]]],
        opacity: layer.opacity.clamp(0.0, 1.0),
        hlg_lw: settings.hlg_peak,
        ref_white: settings.ref_white,
        aspect: picture_aspect(frame) as f32,
        gain: if layer.gain.is_finite() { layer.gain.max(0.0) } else { 1.0 },
        ..Default::default()
    };
    if matches!(stage, Stage::Develop { whole: true } | Stage::Mattes) {
        p.quad = [[-1.0, 1.0, 1.0, 1.0], [-1.0, -1.0, 1.0, -1.0]];
        p.crop = [-1e9, -1e9, 1e9, 1e9];
    }
    if let Some((colour, much)) = layer.dip {
        p.dip = dip_colour(colour, settings, much.clamp(0.0, 1.0));
    }
    if let Some(e) = layer.edge {
        p.edge = [e.normal[0] as f32, e.normal[1] as f32, e.offset as f32, e.softness.max(0.0) as f32];
    }
    let par = frame.sample_aspect_ratio.map_or(1.0, |r| r.to_f64()).clamp(0.01, 100.0);
    if layer.crop_feather > 0.0 && layer.crop_feather.is_finite() {
        p.soft = [layer.crop_feather, (w * par / h) as f32, 0.0, 0.0];
    }
    if let Some(fx) = &layer.fx {
        p.fx.masks(&fx.masks, &crate::maps::of(layer), picture_aspect(frame));
        if let Some(k) = &fx.key {
            p.fx.key(k, layout.family != Family::Yuv || gbr);
        }
        if let Some(s) = &fx.stabilised {
            p.fx.stabilised(s);
        }
        if let Some(l) = &fx.lens {
            p.fx.lens = l.params(picture_aspect(frame));
        }
        if let Some(k) = &fx.luma {
            p.fx.luma = k.params();
        }
    }
    let hdr_graded = settings.signal != SignalCurve::Sdr && layer.colour.as_ref().is_some_and(|c| !c.is_identity());
    // A log source comes in through Rec. 709 light too, graded or not.
    let hdr_graded = hdr_graded || (settings.signal != SignalCurve::Sdr && color.transfer.is_camera());
    let m2 = if hdr_graded {
        Primaries::Bt709.conversion_to(settings.target_primaries)
    } else {
        Primaries::Bt709.conversion_to(Primaries::Bt709)
    };
    p.prim2 = m2.map(|r| [r[0] as f32, r[1] as f32, r[2] as f32, 0.0]);
    let tm = settings.tone_map.unwrap_or_default();
    let (knee, peak) = crate::input::roll_off(color.transfer).unwrap_or((tm.param, tm.peak));
    p.tm = [tm.ref_white, knee, peak, layer.colour.as_ref().map_or(0.0, |c| c.mix.clamp(0.0, 1.0))];
    for (i, (pl, tex)) in layout.planes.iter().zip(&frame.planes).enumerate().take(4) {
        let pw = frame.width.div_ceil(1 << pl.log2_w) as f32;
        let ph = frame.height.div_ceil(1 << pl.log2_h) as f32;
        let (tw, th) = (tex.texture.width() as f32, tex.texture.height() as f32);
        p.plane_size[i] = [tw, th, pw, ph];
        p.plane_inv[i] = [1.0 / tw, 1.0 / th, 0.0, 0.0];
    }
    // Normalisation per slot, in the order the key uses (Y/R, Cb/G, Cr/B, A).
    let mut comps: Vec<Option<splice_media::Component>> = layout.components.iter().copied().map(Some).collect();
    if layout.family == Family::Gray {
        let a = if layout.has_alpha { comps.get(1).copied().flatten() } else { None };
        comps = vec![comps[0], None, None, a];
    } else if gbr {
        comps = vec![comps[2], comps[0], comps[1], comps.get(3).copied().flatten()];
    }
    for (i, c) in comps.iter().enumerate().take(4) {
        let Some(c) = c else { continue };
        let d = c.depth as i32;
        let max = ((1u64 << d) - 1) as f64;
        let k = 2f64.powi(d - 8);
        let chroma = !as_rgb && layout.family == Family::Yuv && (i == 1 || i == 2);
        let alpha = i == 3;
        // Limited range scales by a bit shift (H.273), not by 1023/255.
        let (offset, scale) = match (color.range, chroma, alpha) {
            (_, _, true) => (0.0, 1.0 / max),
            (Range::Limited, false, _) => (16.0 * k, 1.0 / (219.0 * k)),
            (Range::Limited, true, _) => (128.0 * k, 1.0 / (224.0 * k)),
            (Range::Full, false, _) => (0.0, 1.0 / max),
            (Range::Full, true, _) => (2f64.powi(d - 1), 1.0 / max),
        };
        p.offset[i] = offset as f32;
        p.scale[i] = scale as f32;
    }
    if layout.family == Family::Yuv
        && !gbr
        && let Some((kr, kb)) = color.matrix.coefficients()
    {
        let kg = 1.0 - kr - kb;
        // R' = Y' + 2(1-Kr) Cr;  B' = Y' + 2(1-Kb) Cb;  G' = (Y' - Kr R' - Kb B') / Kg.
        let rv = 2.0 * (1.0 - kr);
        let bu = 2.0 * (1.0 - kb);
        p.m_r = [1.0, 0.0, rv as f32, 0.0];
        p.m_b = [1.0, bu as f32, 0.0, 0.0];
        p.m_g = [1.0, (-kb * bu / kg) as f32, (-kr * rv / kg) as f32, 0.0];
    }
    let (sx, sy) = color.chroma_location.offsets();
    p.siting = [sx, sy];
    // Primaries the stream does not tag are not converted: a guess (BT.601 for SD) is the
    // working space's own primaries, as in the reference and most editors; tagged primaries
    // (BT.2020, P3, a tagged BT.601 source) are converted.
    // In an HDR program a guess is BT.709, the SDR material it conforms (the reference's).
    let source_primaries = match (color.guessed.primaries, settings.signal) {
        (true, SignalCurve::Sdr) => settings.target_primaries,
        (true, _) => Primaries::Bt709,
        (false, _) => color.primaries,
    };
    let m = source_primaries.conversion_to(settings.target_primaries);
    p.prim = m.map(|r| [r[0] as f32, r[1] as f32, r[2] as f32, 0.0]);
    p.plain = p.prim;
    if let Some(v) = layer.finish.as_ref().and_then(Finish::vignette) {
        p.vignette = v.params();
    }
    if let Some((finish, g)) = layer.finish.as_ref().and_then(|f| Some((f, f.grain()?))) {
        let height = if finish.height > 0.0 { finish.height } else { h };
        (p.grain, p.grain_seed) = crate::finish::grain_params(g);
        p.grain_at = [(par / height) as f32, (1.0 / height) as f32, 0.0, 0.0];
    }
    if let Stage::Finished(f) = stage {
        // (It has no planes: their places say where the layer's pixels are in it.)
        let to = &f.grid.to;
        p.plane_inv[0] = [to.a as f32, to.e as f32, to.c as f32, to.f as f32];
    }
    if let Stage::Through(_, sheet) = stage {
        let (r, b) = (sheet.seen, sheet.part);
        let (a, z) = (ndc((r.x0, r.y0)), ndc((r.x1, r.y1)));
        p.quad = [[a[0], a[1], z[0], a[1]], [a[0], z[1], z[0], z[1]]];
        p.crop = [-1e9, -1e9, 1e9, 1e9];
        let row = |r: [f64; 3]| [r[0] as f32, r[1] as f32, r[2] as f32, 0.0];
        (p.inv0, p.inv1) = (row(sheet.back[0]), row(sheet.back[1]));
        p.persp[0] = row(sheet.back[2]);
        p.persp[1] = [b.x0 as f32, b.y0 as f32, b.x1 as f32, b.y1 as f32];
        if let Some(l) = &sheet.lens {
            p.persp[2] = [l.to.a as f32, l.to.b as f32, l.to.c as f32, l.by as f32];
            p.persp[3] = [l.to.d as f32, l.to.e as f32, l.to.f as f32, 1.0];
        }
    }
    if hdr_graded {
        // Graded in BT.709 linear light (`prim2` goes on to the target's primaries).
        p.prim = source_primaries.conversion_to(Primaries::Bt709).map(|r| [r[0] as f32, r[1] as f32, r[2] as f32, 0.0]);
    }
    Ok(p)
}

pub(crate) const TRANSFER_FNS: &str = r#"
fn bt709_inverse_oetf(e: f32) -> f32 {
    if (e < 0.081) { return e / 4.5; }
    return pow((e + 0.099) / 1.099, 1.0 / 0.45);
}
fn srgb_eotf(e: f32) -> f32 {
    if (e <= 0.04045) { return e / 12.92; }
    return pow((e + 0.055) / 1.055, 2.4);
}
fn smpte240_inverse_oetf(e: f32) -> f32 {
    if (e < 0.0913) { return e / 4.0; }
    return pow((e + 0.1115) / 1.1115, 1.0 / 0.45);
}
// SMPTE ST 2084: signal -> absolute luminance in cd/m^2.
fn pq_eotf(e: f32) -> f32 {
    let m1 = 2610.0 / 16384.0;
    let m2 = 2523.0 / 4096.0 * 128.0;
    let c1 = 3424.0 / 4096.0;
    let c2 = 2413.0 / 4096.0 * 32.0;
    let c3 = 2392.0 / 4096.0 * 32.0;
    let ep = pow(max(e, 0.0), 1.0 / m2);
    return 10000.0 * pow(max(ep - c1, 0.0) / (c2 - c3 * ep), 1.0 / m1);
}
// ARIB STD-B67 inverse OETF: signal -> normalised scene light [0, 1].
fn hlg_inverse_oetf(e: f32) -> f32 {
    let a = 0.17883277;
    let b = 1.0 - 4.0 * a;
    let c = 0.5 - a * log(4.0 * a);
    if (e <= 0.5) { return e * e / 3.0; }
    return (exp((e - c) / a) + b) / 12.0;
}
fn sgn(x: f32) -> f32 { return select(1.0, -1.0, x < 0.0); }
// H.273 9 and 10: logarithmic curves, V = 1 + log10(L) / k (k = 2 or 2.5), 0 below the range.
fn log_inverse(e: f32, k: f32) -> f32 {
    if (e <= 0.0) { return 0.0; }
    return pow(10.0, (e - 1.0) * k);
}
"#;

/// The body of `linearize(e)` for one transfer and mode.
fn linearize_body(t: Transfer, display: bool) -> &'static str {
    match (t, display) {
        // BT.709/601/2020 camera curve: scene light (inverse OETF), or BT.1886 display light.
        (Transfer::Bt709, false) => "return sgn(e) * bt709_inverse_oetf(abs(e));",
        (Transfer::Bt709 | Transfer::Smpte240m, true) => "return sgn(e) * pow(abs(e), 2.4);",
        (Transfer::Gamma22, _) => "return sgn(e) * pow(abs(e), 2.2);",
        (Transfer::Gamma28, _) => "return sgn(e) * pow(abs(e), 2.8);",
        (Transfer::Smpte240m, false) => "return sgn(e) * smpte240_inverse_oetf(abs(e));",
        (Transfer::Linear, _) => "return e;",
        (Transfer::Srgb, _) => "return sgn(e) * srgb_eotf(abs(e));",
        // PQ is display-referred by definition: 1.0 = ref_white cd/m^2 in both modes.
        (Transfer::Pq, _) => "return pq_eotf(e) / l.ref_white;",
        // HLG scene light; the OOTF is applied per pixel in display mode.
        (Transfer::Hlg, _) => "return hlg_inverse_oetf(max(e, 0.0));",
        (Transfer::Log100, _) => "return log_inverse(e, 2.0);",
        (Transfer::Log316, _) => "return log_inverse(e, 2.5);",
        // SMPTE ST 428-1: L = 52.37 / 48 × E'^2.6.
        // A camera's curve is read on the working path; the matte view shows no colour.
        (Transfer::Camera(..), _) => "return e;",
        (Transfer::Smpte428, _) => "return sgn(e) * (52.37 / 48.0) * pow(abs(e), 2.6);",
    }
}

const CHANNEL: [char; 4] = ['x', 'y', 'z', 'w'];

/// Generates the WGSL for one key.
pub(crate) fn generate(key: &ShaderKey) -> String {
    let mut s = String::new();
    s.push_str(crate::fx::FX_STRUCT);
    s.push_str(
        r#"struct L {
    inv0: vec4<f32>,
    inv1: vec4<f32>,
    crop: vec4<f32>,
    quad: array<vec4<f32>, 2>,
    offset: vec4<f32>,
    scale: vec4<f32>,
    m_r: vec4<f32>,
    m_g: vec4<f32>,
    m_b: vec4<f32>,
    plane_size: array<vec4<f32>, 4>,
    plane_inv: array<vec4<f32>, 4>,
    prim: array<vec4<f32>, 3>,
    siting: vec2<f32>,
    opacity: f32,
    hlg_lw: f32,
    ref_white: f32,
    gain: f32,
    aspect: f32,
    edge: vec4<f32>,
    soft: vec4<f32>,
    tm: vec4<f32>,
    prim2: array<vec4<f32>, 3>,
    plain: array<vec4<f32>, 3>,
    grain: vec4<f32>,
    grain_seed: vec4<u32>,
    grain_at: vec4<f32>,
    dip: vec4<f32>,
    vignette: vec4<f32>,
    persp: array<vec4<f32>, 4>,
    fx: F,
}
@group(0) @binding(0) var p0: texture_2d<u32>;
@group(0) @binding(1) var p1: texture_2d<u32>;
@group(0) @binding(2) var p2: texture_2d<u32>;
@group(0) @binding(3) var p3: texture_2d<u32>;
@group(0) @binding(4) var samp: sampler;
@group(0) @binding(5) var fin: texture_2d<f32>;
@group(1) @binding(0) var<uniform> l: L;

@vertex
fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    // Two triangles over the layer's four corners: (0, 1, 2), (2, 1, 3).
    var order = array<u32, 6>(0u, 1u, 2u, 2u, 1u, 3u);
    let c = order[i];
    let pair = l.quad[c / 2u];
    let xy = select(pair.xy, pair.zw, (c % 2u) == 1u);
    return vec4<f32>(xy, 0.0, 1.0);
}
"#,
    );
    if key.fx_key != 0 || key.fx_masks {
        s.push_str(&crate::fx::fx_fns("l.fx", key.maps.0));
    }
    if key.has_maps() {
        s.push_str(crate::maps::FNS);
    }
    if key.output == OutputMode::Linear {
        s.push_str(TRANSFER_FNS);
        let _ = writeln!(s, "fn linearize(e: f32) -> f32 {{ {} }}", linearize_body(key.transfer, key.display));
        if key.blend_space == BlendSpace::Signal {
            // Back to the signal with the curve SDR layers were linearised with: BT.709's OETF
            // (scene-referred) or BT.1886's inverse (display-referred).
            s.push_str(if key.display {
                "fn encode(l: f32) -> f32 { return sgn(l) * pow(abs(l), 1.0 / 2.4); }\n"
            } else {
                "fn encode(l: f32) -> f32 { let a = abs(l); if (a < 0.018) { return l * 4.5; } return sgn(l) * (1.099 * pow(a, 0.45) - 0.099); }\n"
            });
        }
        if key.working() && key.signal != SignalCurve::Sdr {
            s.push_str(HDR_SIGNAL_FNS);
            s.push_str(match key.signal {
                SignalCurve::Pq => "fn encode_w(l: f32) -> f32 { return pq_oetf(l * l_tm_x() / 10000.0); }\n",
                _ => {
                    "fn encode_w(l: f32) -> f32 { return hlg_oetf(pow(max(l, 0.0) * l_tm_x() / 1000.0, 1.0 / 1.2)); }\n"
                }
            });
            // SDR material into HLG: BT.2100's inverse OOTF on luminance (the reference's
            // graphics conversion, `render_movie._hdr_still_filter`).
            s.push_str(
                "fn encode_hlg_sdr(lin: vec3<f32>) -> vec3<f32> {\n    let d = max(lin, vec3<f32>(0.0)) * (l_tm_x() / 1000.0);\n    let y = max(1e-6, dot(vec3<f32>(0.2627, 0.6780, 0.0593), d));\n    let sc = d * pow(y, -1.0 / 6.0);\n    return vec3<f32>(hlg_oetf(sc.r), hlg_oetf(sc.g), hlg_oetf(sc.b));\n}\n",
            );
            chain_fns(&mut s, key);
            s.push_str(TONE_MAP_FNS);
            s.push_str(&crate::input::wgsl(key.transfer, true));
            if key.mode != BlendMode::Normal {
                s.push_str("@group(3) @binding(0) var backdrop: texture_2d<f32>;\n");
                s.push_str(&crate::colour::blend_wgsl(key.mode));
            }
        } else if key.working() {
            // The working signal's curve (the one signal blending uses) both ways.
            s.push_str(if key.display {
                "fn encode_w(l: f32) -> f32 { return sgn(l) * pow(abs(l), 1.0 / 2.4); }\nfn decode_w(e: f32) -> f32 { return sgn(e) * pow(abs(e), 2.4); }\n"
            } else {
                "fn encode_w(l: f32) -> f32 { let a = abs(l); if (a < 0.018) { return l * 4.5; } return sgn(l) * (1.099 * pow(a, 0.45) - 0.099); }\nfn decode_w(e: f32) -> f32 { return sgn(e) * bt709_inverse_oetf(abs(e)); }\n"
            });
            if key.colour || key.tone_map || key.camera {
                chain_fns(&mut s, key);
            }
            if key.tone_map || key.camera {
                s.push_str(TONE_MAP_FNS);
                s.push_str(&crate::input::wgsl(key.transfer, false));
            }
            if key.mode != BlendMode::Normal {
                s.push_str("@group(3) @binding(0) var backdrop: texture_2d<f32>;\n");
                s.push_str(&crate::colour::blend_wgsl(key.mode));
            }
        }
    }
    if let Some(code) = &key.code {
        s.push_str(&code.wgsl());
        s.push_str(crate::finish::GRAIN_FNS);
        s.push_str(crate::looks::VIGNETTE_FN);
    }
    if key.fx_lens {
        s.push_str(crate::looks::LENS_FN);
    }
    if key.fx_luma {
        s.push_str(crate::looks::LUMA_FN);
    }
    if key.through {
        s.push_str(crate::through::FNS);
    }
    let _ = writeln!(s, "const MATTE_VIEW: bool = {};", key.fx_matte);
    s.push_str(
        r#"
@fragment
fn fs(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let o = vec3<f32>(pos.xy, 1.0);
    // The picture's pixel position (centres at +0.5): the source's, or a stabilised picture's.
    let sp = vec2<f32>(dot(l.inv0.xyz, o), dot(l.inv1.xyz, o));
    let cropped = sp.x < l.crop.x || sp.y < l.crop.y || sp.x >= l.crop.z || sp.y >= l.crop.w;
    if (cropped && !MATTE_VIEW) { discard; }
    // Coverage: the edge mask (wipes) and the soft crop.
    var cov = select(1.0, 0.0, cropped);
    if (l.edge.x != 0.0 || l.edge.y != 0.0) {
        let e = dot(l.edge.xy, pos.xy);
        if (l.edge.w > 0.0) {
            cov = clamp((l.edge.z - e) / l.edge.w + 0.5, 0.0, 1.0);
        } else {
            cov = select(0.0, 1.0, e < l.edge.z);
        }
    }
    if (l.soft.x > 0.0) {
        let fw = l.plane_size[0].z;
        let fh = l.plane_size[0].w;
        let d = min(min((sp.x - l.crop.x) / fw * l.soft.y, (l.crop.z - sp.x) / fw * l.soft.y),
                    min((sp.y - l.crop.y) / fh, (l.crop.w - sp.y) / fh));
        cov = cov * clamp(d / l.soft.x, 0.0, 1.0);
    }
"#,
    );
    // Where the picture is read, and its masks and windows lie: through the lens correction.
    s.push_str(if key.fx_lens {
        "    let whole = vec2<f32>(l.plane_size[0].z, l.plane_size[0].w);\n    let lp = fx_lens(sp / whole, l.fx.lens) * whole;\n"
    } else {
        "    let lp = sp;\n"
    });
    if key.fx_stab {
        // Through the frame's stabilising transform into the source; outside it, opaque black.
        s.push_str(
            "    let s = vec2<f32>(dot(l.fx.stab0.xyz, vec3<f32>(lp, 1.0)), dot(l.fx.stab1.xyz, vec3<f32>(lp, 1.0)));\n    let outside = s.x < 0.0 || s.y < 0.0 || s.x > l.plane_size[0].z || s.y > l.plane_size[0].w;\n",
        );
    } else {
        s.push_str("    let s = lp;\n");
    }
    if key.has_maps() {
        // Where the pixel is in the source's picture (0..1): there the maps lie.
        s.push_str(if key.map_stab {
            "    let ms = vec2<f32>(dot(l.fx.stab0.xyz, vec3<f32>(lp, 1.0)), dot(l.fx.stab1.xyz, vec3<f32>(lp, 1.0)));\n"
        } else {
            "    let ms = s;\n"
        });
        s.push_str("    map_uv = ms / vec2<f32>(l.plane_size[0].z, l.plane_size[0].w);\n");
    }
    s.push_str("    // Sample-index coordinates: sample i sits at q = i.\n    let q = s - vec2<f32>(0.5);\n");
    // Per plane: either a direct load (1:1 and not subsampled) or the coordinates of a 2×2
    // footprint for gathers.
    let used_planes: Vec<u8> = {
        let mut v: Vec<u8> = key.slots.iter().flatten().map(|c| c.plane).collect();
        v.sort_unstable();
        v.dedup();
        v
    };
    let plane =
        |pl: u8| key.planes.get(pl as usize).copied().unwrap_or(PlaneKey { lw: 0, lh: 0, pack: 1, channels: 1 });
    let direct = |pl: u8| {
        let k = plane(pl);
        key.pixel_exact && k.lw == 0 && k.lh == 0
    };
    for &pl in &used_planes {
        let k = plane(pl);
        let pack = k.pack.max(1) as i32;
        if direct(pl) {
            // One texel load; with packing, the sample's channels sit at (x % pack) · channels.
            let _ = writeln!(
                s,
                "    let x{pl} = clamp(vec2<i32>(round(q)), vec2<i32>(0), vec2<i32>(l.plane_size[{pl}].zw) - vec2<i32>(1));"
            );
            if pack > 1 {
                let _ = writeln!(s, "    let l{pl} = textureLoad(p{pl}, vec2<i32>(x{pl}.x / {pack}, x{pl}.y), 0);");
                let _ = writeln!(s, "    let r{pl} = (x{pl}.x % {pack}) * {};", k.channels);
            } else {
                let _ = writeln!(s, "    let l{pl} = textureLoad(p{pl}, x{pl}, 0);");
            }
        } else {
            let fx = (1u32 << k.lw) as f32;
            let fy = (1u32 << k.lh) as f32;
            let sx = if k.lw > 0 { "l.siting.x" } else { "0.0" };
            let sy = if k.lh > 0 { "l.siting.y" } else { "0.0" };
            // u = (q − siting·(f − 1)) / f: the position in this plane's sample grid.
            let _ = writeln!(
                s,
                "    let u{pl} = (q - vec2<f32>({sx}, {sy}) * vec2<f32>({fm1x:.1}, {fm1y:.1})) / vec2<f32>({fx:.1}, {fy:.1});",
                fm1x = fx - 1.0,
                fm1y = fy - 1.0
            );
            let _ = writeln!(s, "    let i{pl} = floor(u{pl});");
            let _ = writeln!(s, "    let w{pl} = u{pl} - i{pl};");
            // Bilinear weights of the 2×2 taps in canonical order: (i0,j0), (i1,j0), (i0,j1), (i1,j1).
            let _ = writeln!(
                s,
                "    let W{pl} = vec4<f32>((1.0 - w{pl}.x) * (1.0 - w{pl}.y), w{pl}.x * (1.0 - w{pl}.y), (1.0 - w{pl}.x) * w{pl}.y, w{pl}.x * w{pl}.y);"
            );
            if pack > 1 {
                // Samples a = i and b = i + 1, clamped to the plane; a's texel and its right
                // neighbour are gathered, and b is in one of them.
                let _ = writeln!(s, "    let sw{pl} = i32(l.plane_size[{pl}].z);");
                let _ = writeln!(s, "    let sa{pl} = clamp(i32(i{pl}.x), 0, sw{pl} - 1);");
                let _ = writeln!(s, "    let sb{pl} = clamp(i32(i{pl}.x) + 1, 0, sw{pl} - 1);");
                let _ = writeln!(s, "    let ka{pl} = sa{pl} / {pack};");
                let _ = writeln!(s, "    let same{pl} = (sb{pl} / {pack}) == ka{pl};");
                let _ = writeln!(s, "    let qa{pl} = sa{pl} % {pack};");
                let _ = writeln!(s, "    let qb{pl} = sb{pl} % {pack};");
                let _ =
                    writeln!(s, "    let g{pl} = vec2<f32>(f32(ka{pl}) + 1.0, i{pl}.y + 1.0) * l.plane_inv[{pl}].xy;");
            } else {
                // Gather at the shared corner of texels i and i+1: the footprint is exactly those.
                let _ = writeln!(s, "    let g{pl} = (i{pl} + vec2<f32>(1.0)) * l.plane_inv[{pl}].xy;");
            }
        }
    }
    // Taps per component (`t{k}`, canonical order, normalised) or the value itself (`c{k}`, 1:1).
    // (A plane's own texel is `l{pl}`: a component may have another plane's number.)
    for (k, slot) in key.slots.iter().enumerate() {
        let Some(c) = slot else { continue };
        let mask = (1u32 << c.depth) - 1;
        let pl = c.plane;
        let pk = plane(pl);
        let pack = pk.pack.max(1);
        let (sh, kc) = (c.shift, CHANNEL[k]);
        if direct(pl) {
            let texel = if pack > 1 {
                format!("l{pl}[r{pl} + {}]", c.channel)
            } else {
                format!("l{pl}.{}", CHANNEL[c.channel as usize])
            };
            let _ = writeln!(s, "    let c{k} = (f32(({texel} >> {sh}u) & {mask}u) - l.offset.{kc}) * l.scale.{kc};");
            continue;
        }
        if pack > 1 {
            // One gather per packed position; pick the sample's position for a and b.
            for q in 0..pack {
                let _ = writeln!(
                    s,
                    "    let h{k}_{q} = textureGather({}, p{pl}, samp, g{pl});",
                    q as u32 * pk.channels as u32 + c.channel as u32
                );
            }
            let pick = |var: &str| {
                let mut e = format!("h{k}_0");
                for q in 1..pack {
                    e = format!("select({e}, h{k}_{q}, {var}{pl} == {q})");
                }
                e
            };
            let _ = writeln!(s, "    let va{k} = {};", pick("qa"));
            let _ = writeln!(s, "    let vb{k} = {};", pick("qb"));
            // Gather order: x (i0,j1), y (i1,j1), z (i1,j0), w (i0,j0). a is in the left
            // texel; b in the left one too when `same`, else in the right one.
            let _ = writeln!(
                s,
                "    let m{k} = vec4<u32>(va{k}.w, select(vb{k}.z, vb{k}.w, same{pl}), va{k}.x, select(vb{k}.y, vb{k}.x, same{pl}));"
            );
            let _ = writeln!(
                s,
                "    let t{k} = (vec4<f32>((m{k} >> vec4<u32>({sh}u)) & vec4<u32>({mask}u)) - vec4<f32>(l.offset.{kc})) * l.scale.{kc};"
            );
        } else {
            // textureGather returns (i0,j1), (i1,j1), (i1,j0), (i0,j0) in x, y, z, w.
            let _ = writeln!(
                s,
                "    let n{k} = (vec4<f32>((textureGather({ch}, p{pl}, samp, g{pl}) >> vec4<u32>({sh}u)) & vec4<u32>({mask}u)) - vec4<f32>(l.offset.{kc})) * l.scale.{kc};",
                ch = c.channel
            );
            let _ = writeln!(s, "    let t{k} = vec4<f32>(n{k}.w, n{k}.z, n{k}.x, n{k}.y);");
        }
    }
    // Filtering with alpha is premultiplied: taps on the alpha's own sample grid are averaged
    // weighted by their alpha, so the colour of a transparent sample never bleeds into its
    // neighbours (opaque red beside transparent blue, half way: red at half alpha). A source
    // that is already premultiplied is filtered as it is and divided by alpha below. Chroma
    // subsampled below the alpha's resolution (4:2:0 with alpha) has no alpha of its own and
    // is filtered plainly.
    let alpha_plane = key.slots[3].map(|a| a.plane);
    let weighted = |pl: u8| {
        alpha_plane.is_some_and(|ap| {
            let (a, b) = (plane(ap), plane(pl));
            !key.premultiplied && !direct(ap) && !direct(pl) && (a.lw, a.lh) == (b.lw, b.lh)
        })
    };
    if let Some(ap) = alpha_plane
        && !direct(ap)
    {
        let _ = writeln!(s, "    let c3 = dot(t3, W{ap});");
    }
    for (k, slot) in key.slots.iter().enumerate().take(3) {
        let Some(c) = slot else { continue };
        let pl = c.plane;
        if direct(pl) {
            continue;
        }
        if weighted(pl) {
            let _ = writeln!(s, "    let c{k} = select(dot(t{k}, W{pl}), dot(t{k} * t3, W{pl}) / c3, c3 > 1e-6);");
        } else {
            let _ = writeln!(s, "    let c{k} = dot(t{k}, W{pl});");
        }
    }
    // The key's matte (1 without a key).
    s.push_str("    var keyed = 1.0;\n");
    let a3 = if key.finished {
        "fin_t.a"
    } else if key.slots[3].is_some() {
        "c3"
    } else {
        "1.0"
    };
    match key.family {
        0 => {
            s.push_str("    var ycc = vec3<f32>(c0, c1, c2);\n");
            if key.fx_stab {
                s.push_str("    if (outside) { ycc = vec3<f32>(0.0); }\n");
            }
            if key.fx_key == 1 {
                // On the chroma as 8-bit video-range codes / 255 (the reference's units).
                s.push_str(
                    "    let kk = fx_key(vec2<f32>(128.0 / 255.0) + ycc.yz * (224.0 / 255.0));\n    keyed = kk.x;\n    ycc = vec3<f32>(ycc.x, (kk.yz - vec2<f32>(128.0 / 255.0)) * (255.0 / 224.0));\n",
                );
            }
            s.push_str("    var rgb = vec3<f32>(dot(l.m_r.xyz, ycc), dot(l.m_g.xyz, ycc), dot(l.m_b.xyz, ycc));\n");
        }
        3 if key.through => {
            s.push_str("    let fin_t = through(pos.xy);\n    if (fin_t.a <= 0.0) { discard; }\n    var rgb = fin_t.rgb / fin_t.a;\n");
        }
        3 => {
            s.push_str("    let fin_q = sp * l.plane_inv[0].xy + l.plane_inv[0].zw;\n    let fin_n = vec2<i32>(textureDimensions(fin)) - vec2<i32>(1);\n");
            s.push_str(if key.pixel_exact {
                "    let fin_t = textureLoad(fin, clamp(vec2<i32>(floor(fin_q)), vec2<i32>(0), fin_n), 0);\n"
            } else {
                r#"    let fin_i = floor(fin_q - vec2<f32>(0.5));
    let fin_f = fin_q - vec2<f32>(0.5) - fin_i;
    let fin_a = clamp(vec2<i32>(fin_i), vec2<i32>(0), fin_n);
    let fin_b = clamp(vec2<i32>(fin_i) + vec2<i32>(1), vec2<i32>(0), fin_n);
    let fin_t = mix(
        mix(textureLoad(fin, fin_a, 0), textureLoad(fin, vec2<i32>(fin_b.x, fin_a.y), 0), fin_f.x),
        mix(textureLoad(fin, vec2<i32>(fin_a.x, fin_b.y), 0), textureLoad(fin, fin_b, 0), fin_f.x), fin_f.y);
"#
            });
            s.push_str("    var rgb = fin_t.rgb;\n    if (fin_t.a > 0.0) { rgb = rgb / fin_t.a; }\n");
        }
        1 => {
            s.push_str("    var rgb = vec3<f32>(c0, c1, c2);\n");
            if key.fx_stab {
                s.push_str("    if (outside) { rgb = vec3<f32>(0.0); }\n");
            }
        }
        _ => {
            s.push_str("    var rgb = vec3<f32>(c0, c0, c0);\n");
            if key.fx_stab {
                s.push_str("    if (outside) { rgb = vec3<f32>(0.0); }\n");
            }
        }
    }
    if key.fx_key == 2 {
        // R'G'B' (or grey): keyed through Cb/Cr under the key's matrix; a premultiplied source
        // is keyed on its straight colour.
        if key.premultiplied && key.slots[3].is_some() {
            s.push_str(&format!(
                "    let ka = {a3};\n    let kr = fx_key_rgb(select(rgb, rgb / ka, ka > 0.0));\n    keyed = kr.w;\n    rgb = kr.xyz * ka;\n"
            ));
        } else {
            s.push_str("    let kr = fx_key_rgb(rgb);\n    keyed = kr.w;\n    rgb = kr.xyz;\n");
        }
    }
    if key.fx_luma {
        // On the source's own signal, as the key on colour.
        s.push_str(match (key.family, key.premultiplied && key.slots[3].is_some()) {
            (0, _) => "    keyed = keyed * fx_luma(ycc.x, l.fx.luma);\n",
            (_, true) => {
                "    keyed = keyed * fx_luma(dot(rgb, vec3<f32>(0.2126, 0.7152, 0.0722)) / max(c3, 1e-6), l.fx.luma);\n"
            }
            _ => "    keyed = keyed * fx_luma(dot(rgb, vec3<f32>(0.2126, 0.7152, 0.0722)), l.fx.luma);\n",
        });
    }
    let base = if key.fx_stab { format!("select({a3}, 1.0, outside)") } else { a3.to_owned() };
    // The source's own alpha: a premultiplied source's colour is divided by it (not by the
    // coverage, crop feather, masks or key, which multiply the alpha only).
    s.push_str(&format!("    let src_a = {base};\n"));
    if key.fx_masks {
        s.push_str("    let uv = lp / vec2<f32>(l.plane_size[0].z, l.plane_size[0].w);\n");
        s.push_str(&format!("    let alpha = {base} * cov * keyed * fx_masks(uv);\n"));
    } else {
        s.push_str(&format!("    let alpha = {base} * cov * keyed;\n"));
    }
    if key.fx_matte {
        // The matte view: the layer's alpha (crop, masks, key, opacity) as opaque grey, on the
        // signal (linearised when the target holds linear light).
        s.push_str("    let mv = alpha * l.opacity;\n");
        // (It reads no colour; an HDR program's functions are there all the same.)
        s = s.replace("HDR_IS_PQ", "false");
        match (key.output, key.blend_space, key.display) {
            (OutputMode::Signal, _, _) | (_, BlendSpace::Signal, _) => {
                s.push_str("    return vec4<f32>(vec3<f32>(mv), 1.0);\n}\n")
            }
            (_, _, true) => s.push_str("    return vec4<f32>(vec3<f32>(pow(mv, 2.4)), 1.0);\n}\n"),
            _ => s.push_str("    return vec4<f32>(vec3<f32>(bt709_inverse_oetf(mv)), 1.0);\n}\n"),
        }
        return s;
    }
    if key.output == OutputMode::Signal {
        s.push_str("    rgb = rgb * l.gain;\n");
        if key.premultiplied {
            s.push_str("    if (src_a > 0.0) { rgb = rgb / src_a; }\n");
        }
        s.push_str("    return vec4<f32>(rgb, alpha);\n}\n");
        return s;
    }
    if key.secondaries && !key.graded && key.signal != SignalCurve::Sdr {
        // What is drawn where no correction selects anything: the layer without them, to the bit.
        // (A layer of an SDR program goes the same way with them as without.)
        s.push_str("    let source = rgb;\n    var plain: vec3<f32>;\n    {\n");
        let without = ShaderKey { colour: false, secondaries: false, ..key.clone() };
        let mut body = String::new();
        layer_out(&mut body, &without);
        if !key.camera {
            body = body.replace("l.prim[", "l.plain[");
        }
        s.push_str(&body);
        s.push_str("    plain = out;\n    }\n    rgb = source;\n");
    }
    if key.finished {
        // (The layer's own curves are in the picture already.)
        s = s.replace("HDR_IS_PQ", "false");
        s.push_str(if key.blend_space == BlendSpace::Signal {
            "    let out = rgb * l.gain;\n"
        } else {
            "    let out = select(fin_unsig(fin_sig(rgb) * l.gain), rgb, l.gain == 1.0);\n"
        });
    } else {
        layer_out(&mut s, key);
    }
    if key.mattes {
        s.push_str("    return sec_hidden;\n}\n");
        return s;
    }
    if key.grain || key.vignette {
        let uv = "sp / vec2<f32>(l.plane_size[0].z, l.plane_size[0].w)";
        let shaded = match key.vignette {
            true => format!("fin_vignette(inner, {uv}, l.aspect, l.vignette)"),
            false => "inner".into(),
        };
        let _ = write!(s, "    let inner = out;\n    {{\n    let shaded = {shaded};\n");
        s.push_str(match key.grain {
            true => "    let out = fin_grain(shaded, sp * l.grain_at.xy, l.grain, l.grain_seed.xy);\n",
            false => "    let out = shaded;\n",
        });
        blend_out(&mut s, key);
        s.push_str("}\n");
        return s;
    }
    blend_out(&mut s, key);
    s
}

/// From a layer's straight or premultiplied `rgb` to `out`, its colour in the blend space.
fn layer_out(s: &mut String, key: &ShaderKey) {
    if key.working() {
        working_out(s, key);
        return;
    }
    s.push_str("    rgb = rgb * l.gain;\n");
    if key.premultiplied {
        s.push_str("    if (src_a > 0.0) { rgb = rgb / src_a; }\n");
    }
    if key.passthrough {
        s.push_str("    var lin = rgb;\n");
    } else {
        s.push_str("    var lin = vec3<f32>(linearize(rgb.r), linearize(rgb.g), linearize(rgb.b));\n");
    }
    if key.transfer == Transfer::Hlg && key.display {
        s.push_str(
            r#"    // BT.2100 HLG OOTF (gamma 1.2 at 1000 cd/m^2, extended for other peaks).
    let gamma = 1.2 + 0.42 * log(l.hlg_lw / 1000.0) / log(10.0);
    let ys = dot(vec3<f32>(0.2627, 0.6780, 0.0593), lin);
    lin = lin * (l.hlg_lw * pow(max(ys, 1e-12), gamma - 1.0) / l.ref_white);
"#,
        );
    }
    // Into the target's primaries (identity when they are the same).
    s.push_str("    lin = vec3<f32>(dot(l.prim[0].xyz, lin), dot(l.prim[1].xyz, lin), dot(l.prim[2].xyz, lin));\n");
    if key.blend_space == BlendSpace::Signal && !key.passthrough {
        s.push_str("    lin = vec3<f32>(encode(lin.r), encode(lin.g), encode(lin.b));\n");
    }
    s.push_str("    let out = lin;\n");
}

/// The colour chain's functions, with the secondaries' when the layer has them.
fn chain_fns(s: &mut String, key: &ShaderKey) {
    s.push_str(&crate::colour::chain_wgsl(key.secondaries, key.graded, key.next, key.more));
    if key.secondaries {
        s.push_str(&crate::secondary::wgsl(key.fx_key != 0 || key.fx_masks, key.mattes, key.maps.1));
    }
}

/// Where a pixel is in its picture (0..1), for the secondaries' windows: where the masks are.
const SECONDARY_UV: &str = "    sec_uv = lp / vec2<f32>(l.plane_size[0].z, l.plane_size[0].w);\n";

/// The HDR working signals' curves (light with reference white at 1.0 in, code values out).
const HDR_SIGNAL_FNS: &str = r#"
fn l_tm_x() -> f32 { return l.tm.x; }
fn pq_oetf(y: f32) -> f32 {
    let m1 = 2610.0 / 16384.0;
    let m2 = 2523.0 / 4096.0 * 128.0;
    let c1 = 3424.0 / 4096.0;
    let c2 = 2413.0 / 4096.0 * 32.0;
    let c3 = 2392.0 / 4096.0 * 32.0;
    let p = pow(clamp(y, 0.0, 1.0), m1);
    return pow((c1 + c2 * p) / (1.0 + c3 * p), m2);
}
fn hlg_oetf(e: f32) -> f32 {
    let a = 0.17883277;
    let b = 1.0 - 4.0 * a;
    let c = 0.5 - a * log(4.0 * a);
    if (e <= 1.0 / 12.0) { return sqrt(3.0 * max(e, 0.0)); }
    return a * log(12.0 * e - b) + c;
}
"#;

/// HDR to SDR as the reference converts it (see [`ToneMap`]).
const TONE_MAP_FNS: &str = r#"
fn hdr_linear(e: vec3<f32>) -> vec3<f32> {
    if (HDR_IS_PQ) {
        return vec3<f32>(pq_eotf(e.r), pq_eotf(e.g), pq_eotf(e.b)) / l.tm.x;
    }
    // HLG, display-referred as zimg reads it: the BT.2100 OOTF at 1000 cd/m^2 (gamma 1.2).
    let sc = vec3<f32>(hlg_inverse_oetf(max(e.r, 0.0)), hlg_inverse_oetf(max(e.g, 0.0)), hlg_inverse_oetf(max(e.b, 0.0)));
    return pow(sc, vec3<f32>(1.2)) * (1000.0 / l.tm.x);
}
fn mobius(lin: vec3<f32>) -> vec3<f32> {
    let j = l.tm.y;
    let peak = l.tm.z;
    let sig = max(max(max(lin.r, lin.g), lin.b), 1e-6);
    if (sig <= j) { return lin; }
    let a = -j * j * (peak - 1.0) / (j * j - 2.0 * j + peak);
    let b = (j * j - 2.0 * j * peak + peak) / max(peak - 1.0, 1e-6);
    let mapped = (b * b + 2.0 * b * j + j * j) / (b - a) * (sig + a) / (sig + b);
    return lin * (mapped / sig);
}
"#;

/// A camera's log as scene light.
const CAMERA_LIGHT: &str = "    var lin = vec3<f32>(camera_light(rgb.r), camera_light(rgb.g), camera_light(rgb.b));\n";

/// [`layer_out`] on the working-signal path: into the working signal (tone mapping HDR sources on
/// SDR timelines), the colour chain, the dip gain, out to the blend space.
fn working_out(s: &mut String, key: &ShaderKey) {
    if key.premultiplied {
        s.push_str("    if (src_a > 0.0) { rgb = rgb / src_a; }\n");
    }
    if key.signal != SignalCurve::Sdr {
        // An HDR program: light with reference white (203 cd/m²) at 1.0. HDR sources as zimg
        // reads them; SDR sources as BT.1886 display light (the reference's conform).
        let hdr_source = matches!(key.transfer, Transfer::Pq | Transfer::Hlg);
        *s = s.replace("HDR_IS_PQ", if key.transfer == Transfer::Pq { "true" } else { "false" });
        if hdr_source {
            s.push_str("    var lin = hdr_linear(rgb);\n");
        } else if key.camera {
            s.push_str(CAMERA_LIGHT);
        } else if key.graphic || key.transfer == Transfer::Srgb {
            // Pictures: sRGB light (zimg's reading of the reference's still graphics).
            s.push_str("    var lin = vec3<f32>(sgn(rgb.r) * srgb_eotf(abs(rgb.r)), sgn(rgb.g) * srgb_eotf(abs(rgb.g)), sgn(rgb.b) * srgb_eotf(abs(rgb.b)));\n");
        } else if matches!(key.transfer, Transfer::Bt709 | Transfer::Smpte240m) {
            // SDR video: BT.1886 display light (zimg, display-referred).
            s.push_str("    var lin = sign(rgb) * pow(abs(rgb), vec3<f32>(2.4));\n");
        } else {
            s.push_str("    var lin = vec3<f32>(linearize(rgb.r), linearize(rgb.g), linearize(rgb.b));\n");
        }
        s.push_str("    lin = vec3<f32>(dot(l.prim[0].xyz, lin), dot(l.prim[1].xyz, lin), dot(l.prim[2].xyz, lin));\n");
        if key.colour {
            // The reference's HDR-master grade: primaries in linear light, a LUT on the
            // BT.1886-encoded light with its headroom kept (no clamp), in BT.709 primaries. The
            // wheels between them are Splice's own.
            s.push_str("    lin = hdr_primaries(lin, l.tm.w);\n");
        }
        if key.camera {
            let top = "vec3<f32>(CAMERA_PEAK)";
            let top = if key.colour { format!("hdr_primaries({top}, l.tm.w)") } else { top.into() };
            s.push_str(&format!("    lin = camera_display(lin, {top});\n"));
        }
        if key.secondaries {
            s.push_str(SECONDARY_UV);
        }
        if key.colour {
            s.push_str(
                r#"    lin = hdr_wheels(lin);
    if (hflag(1024u)) {
        let e = pow(max(lin, vec3<f32>(0.0)), vec3<f32>(1.0 / 2.4));
        lin = pow(max(colour_chain(e, 0.0), vec3<f32>(0.0)), vec3<f32>(2.4));
    }
"#,
            );
        }
        if key.secondaries {
            // Colours outside Rec. 709 are below zero in its light: they stay so.
            s.push_str(
                r#"    let uncorrected = lin;
    if (!hflag(1024u)) {
        let e = colour_chain(sign(lin) * pow(abs(lin), vec3<f32>(1.0 / 2.4)), 0.0);
        if (sec_left < 1.0) { lin = sign(e) * pow(abs(e), vec3<f32>(2.4)); }
    }
"#,
            );
        }
        if key.colour || key.camera {
            s.push_str(
                "    lin = vec3<f32>(dot(l.prim2[0].xyz, lin), dot(l.prim2[1].xyz, lin), dot(l.prim2[2].xyz, lin));\n",
            );
        }
        let same_curve =
            matches!((key.signal, key.transfer), (SignalCurve::Hlg, Transfer::Hlg) | (SignalCurve::Pq, Transfer::Pq));
        let encoded = |v: &str| match key.signal == SignalCurve::Hlg && !hdr_source {
            true => format!("encode_hlg_sdr({v})"),
            false => format!("vec3<f32>(encode_w({v}.r), encode_w({v}.g), encode_w({v}.b))"),
        };
        if same_curve && !key.colour && (key.signal == SignalCurve::Hlg || key.target_primaries) {
            // HLG into HLG, PQ in the programme's primaries into PQ (a nested sequence's frame):
            // the code values as they are.
            s.push_str("    var w = rgb;\n");
        } else {
            let _ = writeln!(s, "    var w = {};", encoded("lin"));
        }
        s.push_str("    w = w * l.gain;\n");
        if key.secondaries && !key.graded {
            // (What this way cuts and the plain one keeps, as values under black, goes as the
            // selection comes: no step in a soft edge.)
            let _ = write!(
                s,
                r#"    let cut = vec3<f32>(dot(l.prim2[0].xyz, uncorrected), dot(l.prim2[1].xyz, uncorrected), dot(l.prim2[2].xyz, uncorrected));
    w = select(w + (plain - {} * l.gain) * sec_left, plain, sec_left == 1.0);
"#,
                encoded("cut")
            );
        }
        s.push_str("    let out = w;\n");
        return;
    }
    if key.tone_map {
        let pq = if key.transfer == Transfer::Pq { "true" } else { "false" };
        let body = r#"    var lin = hdr_linear(rgb);
    lin = vec3<f32>(dot(l.prim[0].xyz, lin), dot(l.prim[1].xyz, lin), dot(l.prim[2].xyz, lin));
    lin = mobius(hdr_primaries(lin, 0.0));
    var w = pow(max(lin, vec3<f32>(0.0)), vec3<f32>(1.0 / 2.4));
"#;
        *s = s.replace("HDR_IS_PQ", pq);
        // (Of an HDR source's keyframes only the tone's are in light.)
        s.push_str(&if key.more { body.replace("(lin, 0.0)", "(lin, l.tm.w)") } else { body.into() });
    } else if key.camera {
        *s = s.replace("HDR_IS_PQ", "false");
        s.push_str(CAMERA_LIGHT);
        s.push_str(
            r#"    lin = vec3<f32>(dot(l.prim[0].xyz, lin), dot(l.prim[1].xyz, lin), dot(l.prim[2].xyz, lin));
    lin = mobius(hdr_primaries(lin, l.tm.w));
    var w = vec3<f32>(oetf709(lin.r), oetf709(lin.g), oetf709(lin.b));
"#,
        );
    } else if key.graphic || key.passthrough {
        // An untagged picture on an SDR timeline, or a BT.709-curve layer in the target's
        // primaries blended on the signal: its code values are the working signal, exactly
        // (a nested sequence's picture, drawn again, lands on the same values).
        s.push_str("    var w = rgb;\n");
    } else {
        s.push_str("    var lin = vec3<f32>(linearize(rgb.r), linearize(rgb.g), linearize(rgb.b));\n");
        if key.transfer == Transfer::Hlg && key.display {
            s.push_str(
                r#"    let gamma = 1.2 + 0.42 * log(l.hlg_lw / 1000.0) / log(10.0);
    let ys = dot(vec3<f32>(0.2627, 0.6780, 0.0593), lin);
    lin = lin * (l.hlg_lw * pow(max(ys, 1e-12), gamma - 1.0) / l.ref_white);
"#,
            );
        }
        s.push_str(
            "    lin = vec3<f32>(dot(l.prim[0].xyz, lin), dot(l.prim[1].xyz, lin), dot(l.prim[2].xyz, lin));\n    var w = vec3<f32>(encode_w(lin.r), encode_w(lin.g), encode_w(lin.b));\n",
        );
    }
    if key.colour {
        if key.secondaries {
            s.push_str(SECONDARY_UV);
        }
        s.push_str("    w = colour_chain(w, l.tm.w);\n");
    }
    s.push_str("    w = w * l.gain;\n");
    if key.blend_space == BlendSpace::Signal {
        s.push_str("    let out = w;\n");
    } else {
        s.push_str("    let out = vec3<f32>(decode_w(w.r), decode_w(w.g), decode_w(w.b));\n");
    }
}

/// The end of the working path: a blend mode against the backdrop, or over / replace.
fn blend_out(s: &mut String, key: &ShaderKey) {
    s.push_str(match (key.dip, key.signal) {
        (false, _) => "    let shown = out;\n",
        // (All of it is the colour itself, to the bit.)
        (true, SignalCurve::Sdr) => {
            "    let shown = select(fin_unsig(mix(fin_sig(out), l.dip.rgb, l.dip.a)), fin_unsig(l.dip.rgb), l.dip.a >= 1.0);\n"
        }
        (true, SignalCurve::Hlg) => {
            "    let shown = fin_unsig(mix(fin_sig(out), fin_sig(encode_hlg_sdr(l.dip.rgb)), l.dip.a));\n"
        }
        (true, SignalCurve::Pq) => {
            "    let shown = fin_unsig(mix(fin_sig(out), fin_root(l.dip.rgb), l.dip.a));\n"
        }
    });
    if key.mode != BlendMode::Normal {
        // W3C compositing with a blend function, premultiplied backdrop.
        s.push_str(
            r#"    let as_ = alpha * l.opacity;
    let bd = textureLoad(backdrop, vec2<i32>(pos.xy), 0);
    let ab = bd.a;
    let cb = select(vec3<f32>(0.0), bd.rgb / ab, ab > 0.0);
    let mixed = (1.0 - ab) * shown + ab * blend_mode(cb, shown);
    return vec4<f32>(as_ * mixed + (1.0 - as_) * bd.rgb, as_ + ab * (1.0 - as_));
}
"#,
        );
        return;
    }
    match key.blend {
        Blend::Over => s.push_str("    let a = alpha * l.opacity;\n    return vec4<f32>(shown * a, a);\n}\n"),
        Blend::Replace => s.push_str("    return vec4<f32>(shown, alpha * l.opacity);\n}\n"),
    }
}

/// How much of an adjustment is mixed in at a place: its window (crop and masks in frame
/// coordinates).
const ADJUST_WINDOW: &str = r#"    let fp = vec2<f32>(dot(adj.t0.xyz, vec3<f32>(pos.xy, 1.0)), dot(adj.t1.xyz, vec3<f32>(pos.xy, 1.0)));
    let uv = fp / adj.frame.xy;
    var win = fx_masks(uv);
    if (adj.fx.head.z >= 4.0) {
        let c = adj.fx.crop;
        let aspect = adj.frame.x / adj.frame.y;
        let d = min(min((uv.x - c.x) * aspect, (1.0 - c.y - uv.x) * aspect), min(uv.y - c.z, 1.0 - c.w - uv.y));
        var cw = select(0.0, 1.0, d >= 0.0);
        if (adj.fx.head.w > 0.0) { cw = clamp(d / adj.fx.head.w, 0.0, 1.0); }
        win = win * cw;
    }
"#;

/// The adjustment passes' uniform block, backdrop and vertex shader.
const ADJUST_HEAD: &str = r#"
struct A {
    v: vec4<f32>,
    t0: vec4<f32>,
    t1: vec4<f32>,
    frame: vec4<f32>,
    grain: vec4<f32>,
    grain_seed: vec4<u32>,
    grain_at: vec4<f32>,
    vignette: vec4<f32>,
    fx: F,
}
@group(1) @binding(0) var<uniform> adj: A;
@group(3) @binding(0) var backdrop: texture_2d<f32>;
@vertex
fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let p = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    return vec4<f32>(p * 2.0 - 1.0, 0.0, 1.0);
}
"#;

/// The last pass of an adjustment with [`crate::finish`]: the finished picture over the one below
/// it, by the opacity and the window.
pub(crate) fn adjust_finished_shader(code: &Code) -> String {
    let mut s = String::from(TRANSFER_FNS);
    s.push_str(&code.wgsl());
    s.push_str(crate::finish::GRAIN_FNS);
    s.push_str(crate::looks::VIGNETTE_FN);
    s.push_str(crate::fx::FX_STRUCT);
    s.push_str(&crate::fx::fx_fns("adj.fx", false));
    s.push_str(ADJUST_HEAD);
    s.push_str("@group(0) @binding(5) var fin: texture_2d<f32>;\n@fragment\nfn fs(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {\n    let bd = textureLoad(backdrop, vec2<i32>(pos.xy), 0);\n");
    s.push_str(ADJUST_WINDOW);
    s.push_str(
        r#"    let much = adj.v.x * win;
    // (Outside the frame, a monitor's bars.)
    let at = vec2<i32>(floor(pos.xy - adj.grain_at.zw));
    let n = vec2<i32>(textureDimensions(fin));
    if (much <= 0.0 || at.x < 0 || at.y < 0 || at.x >= n.x || at.y >= n.y) { return bd; }
    var now = textureLoad(fin, at, 0);
    if (adj.vignette.x != 0.0 && now.a > 0.0) {
        now = vec4<f32>(fin_vignette(now.rgb / now.a, uv, adj.frame.x / adj.frame.y, adj.vignette) * now.a, now.a);
    }
    if (adj.grain.w > 0.5 && now.a > 0.0) {
        now = vec4<f32>(fin_grain(now.rgb / now.a, fp * adj.grain_at.xy, adj.grain, adj.grain_seed.xy) * now.a, now.a);
    }
    if (much >= 1.0) { return now; }
    return bd + (now - bd) * much;
}
"#,
    );
    s
}

/// The adjustment pass: the backdrop's straight colour into the working signal, the chain, back,
/// mixed by the opacity, premultiplied again. `mattes`: how much the hiding corrections select,
/// instead.
fn adjust_shader(
    space: BlendSpace,
    display: bool,
    windowed: bool,
    secondaries: bool,
    (graded, next, more): (bool, bool, bool),
    mattes: bool,
) -> String {
    let mut s = String::from(TRANSFER_FNS);
    s.push_str(if display {
        "fn encode_w(l: f32) -> f32 { return sgn(l) * pow(abs(l), 1.0 / 2.4); }\nfn decode_w(e: f32) -> f32 { return sgn(e) * pow(abs(e), 2.4); }\n"
    } else {
        "fn encode_w(l: f32) -> f32 { let a = abs(l); if (a < 0.018) { return l * 4.5; } return sgn(l) * (1.099 * pow(a, 0.45) - 0.099); }\nfn decode_w(e: f32) -> f32 { return sgn(e) * bt709_inverse_oetf(abs(e)); }\n"
    });
    s.push_str(&crate::colour::chain_wgsl(secondaries, graded, next, more));
    if secondaries {
        s.push_str(&crate::secondary::wgsl(windowed, mattes, false));
    }
    let (to_w, from_w) = if space == BlendSpace::Signal {
        ("straight", "g")
    } else {
        (
            "vec3<f32>(encode_w(straight.r), encode_w(straight.g), encode_w(straight.b))",
            "vec3<f32>(decode_w(g.r), decode_w(g.g), decode_w(g.b))",
        )
    };
    s.push_str(crate::fx::FX_STRUCT);
    // The window (crop and masks in frame coordinates): 1 without one.
    let window = if windowed {
        s.push_str(&crate::fx::fx_fns("adj.fx", false));
        ADJUST_WINDOW
    } else {
        "    let win = 1.0;\n"
    };
    let at = match (secondaries, windowed) {
        (true, true) => "    sec_uv = uv;\n",
        (true, false) => "    sec_uv = pos.xy / adj.frame.xy;\n",
        _ => "",
    };
    // Where no correction selects anything there is nothing to draw.
    let untouched = if mattes {
        "    return sec_hidden;\n"
    } else if secondaries && !graded {
        "    if (sec_left == 1.0) { return bd; }\n"
    } else {
        ""
    };
    s.push_str(ADJUST_HEAD);
    let _ = write!(
        s,
        r#"
@fragment
fn fs(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {{
    let bd = textureLoad(backdrop, vec2<i32>(pos.xy), 0);
    if (bd.a <= 0.0) {{ return bd; }}
    let straight = bd.rgb / bd.a;
{window}{at}    let g = colour_chain({to_w}, adj.v.y);
{untouched}    let out = {from_w};
    return vec4<f32>((straight + (out - straight) * (adj.v.x * win)) * bd.a, bd.a);
}}
"#
    );
    s
}

/// [`Compositor::adjust_in`]'s uniform block.
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct AdjustParams {
    v: [f32; 4],
    t0: [f32; 4],
    t1: [f32; 4],
    frame: [f32; 4],
    grain: [f32; 4],
    grain_seed: [u32; 4],
    /// Heights per frame pixel; where the frame begins in the target.
    grain_at: [f32; 4],
    vignette: [f32; 4],
    fx: crate::fx::FxParams,
}

/// What an adjustment pass is drawn for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct AdjustKey {
    space: BlendSpace,
    /// Display-referred.
    display: bool,
    windowed: bool,
    secondaries: bool,
    /// It has colour work besides them.
    graded: bool,
    /// That work goes from keyframe to keyframe.
    next: bool,
    /// It has tone, vibrance or hue curves.
    more: bool,
    mattes: bool,
}

impl AdjustKey {
    pub(crate) fn source(&self) -> String {
        let work = (self.graded, self.next, self.more);
        adjust_shader(self.space, self.display, self.windowed, self.secondaries, work, self.mattes)
    }
}

/// Draws layers into a 16-bit float target. Pipelines are generated per pixel layout and kept.
pub struct Compositor {
    colour: ColourCache,
    no_colour: wgpu::BindGroup,
    backdrop_layout: wgpu::BindGroupLayout,
    /// A copy of the target under a blend-mode layer, and its bind group.
    backdrop: Option<(wgpu::Texture, wgpu::BindGroup)>,
    /// The maps of the layers drawn last.
    maps: crate::maps::Textures,
    /// The passes of [`crate::finish`], and the pipelines.
    finisher: Finisher,
    adjust_uniform_layout: wgpu::BindGroupLayout,
    empty_bind: wgpu::BindGroup,
    uniform_layout: wgpu::BindGroupLayout,
    uniform: wgpu::Buffer,
    uniform_bind: wgpu::BindGroup,
    capacity: u64,
    staging: Vec<u8>,
    pub settings: ComposeSettings,
}

impl Compositor {
    pub fn new(gpu: &Gpu) -> Compositor {
        let device = &gpu.device;
        let uniform_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("layer params"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: true,
                    min_binding_size: wgpu::BufferSize::new(std::mem::size_of::<LayerParams>() as u64),
                },
                count: None,
            }],
        });
        let colour = ColourCache::new(gpu);
        let backdrop_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("backdrop"),
            entries: &[(0, wgpu::TextureViewDimension::D2), (1, wgpu::TextureViewDimension::D2Array)].map(
                |(binding, view_dimension)| wgpu::BindGroupLayoutEntry {
                    binding,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension,
                        multisampled: false,
                    },
                    count: None,
                },
            ),
        });
        let no_colour = colour.empty(gpu);
        let empty_layout =
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: Some("empty"), entries: &[] });
        let empty_bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("empty"),
            layout: &empty_layout,
            entries: &[],
        });
        let adjust_uniform_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("adjust params"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });
        let finisher = Finisher::new(gpu);
        gpu.pipelines.layouts(|| {
            let of = |label, groups: &[&wgpu::BindGroupLayout]| {
                let bind_group_layouts: Vec<_> = groups.iter().copied().map(Some).collect();
                device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                    label: Some(label),
                    bind_group_layouts: &bind_group_layouts,
                    immediate_size: 0,
                })
            };
            let (frame, drawn) = (&gpu.frame_layout, &finisher.drawn);
            let (params, adjusting, back) = (&uniform_layout, &adjust_uniform_layout, &backdrop_layout);
            Layouts {
                layer: of("composite", &[frame, params]),
                full: of("composite with colour", &[frame, params, &colour.layout, back]),
                finished: of("finished layer", &[drawn, params, &colour.layout, back]),
                adjust: of("adjust", &[&empty_layout, adjusting, &colour.layout, back]),
                adjust_finished: of("finished adjustment", &[drawn, adjusting, &colour.layout, back]),
                pass: of("finish pass", &[&finisher.layout]),
            }
        });
        let capacity = 16;
        let (uniform, uniform_bind) = Self::uniforms(device, &uniform_layout, capacity);
        Compositor {
            colour,
            no_colour,
            backdrop_layout,
            backdrop: None,
            maps: crate::maps::Textures::new(gpu),
            finisher,
            adjust_uniform_layout,
            empty_bind,
            uniform_layout,
            uniform,
            uniform_bind,
            capacity,
            staging: Vec::new(),
            settings: ComposeSettings::default(),
        }
    }

    fn uniforms(device: &wgpu::Device, layout: &wgpu::BindGroupLayout, layers: u64) -> (wgpu::Buffer, wgpu::BindGroup) {
        let uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("layer params"),
            size: layers * PARAM_STRIDE,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("layer params"),
            layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: &uniform,
                    offset: 0,
                    size: wgpu::BufferSize::new(std::mem::size_of::<LayerParams>() as u64),
                }),
            }],
        });
        (uniform, bind)
    }

    /// Pipelines drawn with so far.
    pub fn compiled(&self) -> usize {
        self.finisher.held.map.len()
    }

    /// Whether a composite waits for pipelines that are not made yet (the default). If not, they
    /// are asked for, what they draw is left out, and the picture is [`Compositor::unfinished`]:
    /// it must not be shown to anyone.
    pub fn set_waits(&mut self, waits: bool) {
        self.finisher.held.waits = waits;
    }

    /// Whether anything is missing in what was drawn since [`Compositor::start_over`].
    pub fn unfinished(&self) -> bool {
        !self.finisher.held.missing.is_empty()
    }

    /// Whether the pipelines missing then are there now: drawn again, the picture gets further.
    pub fn can_go_on(&self, gpu: &Gpu) -> bool {
        self.finisher.held.arrived(gpu)
    }

    /// Whether a pipeline could not be made since this was asked last.
    pub fn take_refused(&mut self) -> bool {
        std::mem::take(&mut self.finisher.held.refused)
    }

    /// A picture begins: nothing is missing in it.
    pub fn start_over(&mut self) {
        self.finisher.held.missing.clear();
    }

    /// Makes a target texture for composites of this size.
    pub fn target(gpu: &Gpu, width: u32, height: u32) -> Result<wgpu::Texture> {
        crate::convert::check_size(gpu, width, height)?;
        Ok(gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("composite"),
            size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: TARGET_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC
                | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        }))
    }

    /// Draws `layers` (bottom first) into `target` (an `Rgba16Float` render target), cleared to
    /// the background first. Returns the submission; does not wait for it.
    pub fn compose(
        &mut self,
        gpu: &Gpu,
        target: &wgpu::Texture,
        layers: &[Layer<'_>],
    ) -> Result<wgpu::SubmissionIndex> {
        let background = self.settings.background;
        self.draw_layers(gpu, target, layers, Some(background))
    }

    /// Draws `layers` (bottom first) over what `target` already holds (no clear).
    pub fn compose_over(
        &mut self,
        gpu: &Gpu,
        target: &wgpu::Texture,
        layers: &[Layer<'_>],
    ) -> Result<wgpu::SubmissionIndex> {
        self.draw_layers(gpu, target, layers, None)
    }

    /// A layer that is seen in perspective, drawn flat: how it is seen, its picture, and what is left
    /// to do with it (`None`: nothing of it is in the picture).
    fn sheet<'a>(
        &mut self,
        gpu: &Gpu,
        layer: &Layer<'a>,
        through: &Through,
        size: (u32, u32),
    ) -> Result<Option<(Layer<'a>, Finished, Sheet)>> {
        if self.settings.output != OutputMode::Linear {
            return Err(Error::Unsupported("perspective in a signal composite".into()));
        }
        let Some(sheet) = through.sheet(size, gpu.device.limits().max_texture_dimension_2d) else { return Ok(None) };
        let (flat, seen) = layer.flat(&sheet);
        let texture = self.finisher.take(gpu, sheet.size.0, sheet.size.1)?;
        self.draw_layers(gpu, &texture, &[flat], Some([0.0; 4]))?;
        let bind = self.finisher.bind_drawn(gpu, &texture);
        let grid = Grid { w: sheet.size.0, h: sheet.size.1, to: Affine::IDENTITY, exact: false };
        Ok(Some((seen, Finished { texture, bind, grid }, sheet)))
    }

    fn draw_layers(
        &mut self,
        gpu: &Gpu,
        target: &wgpu::Texture,
        layers: &[Layer<'_>],
        clear: Option<[f64; 4]>,
    ) -> Result<wgpu::SubmissionIndex> {
        self.finisher.tick();
        let size = (target.width(), target.height());
        if layers.iter().any(|l| l.through.is_some()) {
            // Each of those is drawn flat first, and then between the layers under and over it.
            let (mut from, mut clear, mut drawn) = (0, clear, None);
            for (i, l) in layers.iter().enumerate() {
                let Some(through) = &l.through else { continue };
                if i > from {
                    drawn = Some(self.draw_layers(gpu, target, &layers[from..i], clear.take())?);
                }
                from = i + 1;
                if let Some((seen, picture, sheet)) = self.sheet(gpu, l, through, size)? {
                    let stage = Stage::Through(&picture, &sheet);
                    drawn = Some(self.draw_stages(gpu, target, &[(&seen, stage)], clear.take())?);
                    self.finisher.give(picture.texture);
                }
            }
            return match drawn {
                Some(drawn) if from == layers.len() && clear.is_none() => Ok(drawn),
                _ => self.draw_layers(gpu, target, &layers[from..], clear),
            };
        }
        let finished: Vec<Option<Finished>> =
            layers.iter().map(|l| self.finish_layer(gpu, l)).collect::<Result<_>>()?;
        let shadows = layers.iter().zip(&finished).map(|(l, f)| self.shadow(gpu, l, f.as_ref(), size));
        let shadows: Vec<Option<(Layer<'_>, Finished)>> = shadows.collect::<Result<_>>()?;
        let mut stages: Vec<(&Layer<'_>, Stage<'_>)> = Vec::new();
        for ((l, f), s) in layers.iter().zip(&finished).zip(&shadows) {
            stages.extend(s.as_ref().map(|(l, f)| (l, Stage::Finished(f))));
            stages.push((l, f.as_ref().map_or(Stage::Layer, Stage::Finished)));
        }
        let drawn = self.draw_stages(gpu, target, &stages, clear);
        shadows.into_iter().flatten().for_each(|(_, f)| self.finisher.give(f.texture));
        finished.into_iter().flatten().for_each(|f| self.finisher.give(f.texture));
        drawn
    }

    /// The shadow of a layer on a target of `size`: what it is drawn as, and its picture.
    fn shadow<'a>(
        &mut self,
        gpu: &Gpu,
        layer: &Layer<'a>,
        finished: Option<&Finished>,
        size: (u32, u32),
    ) -> Result<Option<(Layer<'a>, Finished)>> {
        let Some(shadow) = layer.shadowed().filter(|_| self.settings.output == OutputMode::Linear).copied() else {
            return Ok(None);
        };
        let (times, pad) = shadow.plan();
        let most = gpu.device.limits().max_texture_dimension_2d;
        let side = |n: u32| (n + 2 * pad).div_ceil(times).min(most);
        let draw = |this: &mut Self, after: Affine, (w, h): (u32, u32), exact: bool| -> Result<wgpu::Texture> {
            let shape = layer.shape(after);
            let grid = finished.map(|f| Grid { exact: f.grid.exact && exact, ..f.grid });
            let from =
                finished.zip(grid).map(|(f, grid)| Finished { texture: f.texture.clone(), bind: f.bind.clone(), grid });
            let picture = this.finisher.take(gpu, w, h)?;
            let stage = from.as_ref().map_or(Stage::Layer, Stage::Finished);
            this.draw_stages(gpu, &picture, &[(&shape, stage)], Some([0.0; 4]))?;
            Ok(picture)
        };
        let shape = draw(self, shadow.shape(), (side(size.0), side(size.1)), times == 1)?;
        let own = (layer.opacity < 1.0).then(|| draw(self, Affine::IDENTITY, size, true)).transpose()?;
        let [r, g, b, _] = dip_colour(shadow.colour, &self.settings, 1.0);
        let sdr = self.settings.signal == SignalCurve::Sdr;
        let colour = [r, g, b].map(|c| if sdr { c } else { c.max(0.0).powf(1.0 / 2.4) });
        let scopes = crate::convert::Scopes::push(gpu);
        let mut encoder = gpu.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("shadow") });
        let (own, code) = (own.map(|o| (o, layer.opacity)), Code::of(&self.settings));
        let texture = self.finisher.shade(gpu, &mut encoder, shape, own, &shadow, colour, size, code);
        gpu.submit([encoder.finish()]);
        scopes.pop()?;
        let texture = texture?;
        let bind = self.finisher.bind_drawn(gpu, &texture);
        let grid = Grid { w: size.0, h: size.1, to: Affine::IDENTITY, exact: true };
        Ok(Some((layer.under(), Finished { texture, bind, grid })))
    }

    /// A layer's picture with what needs its neighbours done ([`crate::finish`]; `None`: nothing
    /// does). It is submitted, for a composite that is submitted after it.
    fn finish_layer(&mut self, gpu: &Gpu, layer: &Layer<'_>) -> Result<Option<Finished>> {
        let none = Finish::default();
        let finish = layer.finish.as_ref().unwrap_or(&none);
        let Some(work) = Work::of(finish, layer.colour.as_ref()) else { return Ok(None) };
        if self.settings.output != OutputMode::Linear {
            return Err(Error::Unsupported("a blur, a mosaic or sharpening in a signal composite".into()));
        }
        let most = gpu.device.limits().max_texture_dimension_2d;
        let (mut alone, grid, unit) = Self::alone(layer, finish, &work, most);
        let picture = self.finisher.take(gpu, grid.w, grid.h)?;
        let develop = Stage::Develop { whole: !finish.alone };
        self.draw_stages(gpu, &picture, &[(&alone, develop)], Some([0.0; 4]))?;
        let mut fine = None;
        if let Some(times) = Self::finer(&grid, &work, unit, most) {
            let k = f64::from(1u32 << times);
            alone.transform = grid.to.then(Affine::scale(k, k));
            let picture = self.finisher.take(gpu, grid.w << times, grid.h << times)?;
            self.draw_stages(gpu, &picture, &[(&alone, develop)], Some([0.0; 4]))?;
            alone.transform = grid.to;
            fine = Some((picture, times));
        }
        let mut mattes = Vec::new();
        alone.blend = Blend::Replace;
        for colour in work.mattes() {
            let matte = self.finisher.take(gpu, grid.w, grid.h)?;
            alone.colour = Some(colour);
            self.draw_stages(gpu, &matte, &[(&alone, Stage::Mattes)], Some([0.0; 4]))?;
            mattes.push(matte);
        }
        let middle = grid.to.apply(f64::from(layer.frame.width) / 2.0, f64::from(layer.frame.height) / 2.0);
        let texture = self.passes(gpu, picture, fine, mattes, &work, unit, middle)?;
        let bind = self.finisher.bind_drawn(gpu, &texture);
        Ok(Some(Finished { texture, bind, grid }))
    }

    /// A layer as it is drawn alone for its passes, the picture it is drawn into, and the pixels
    /// of a height in it, across and up. `most`: the largest texture.
    fn alone<'a>(layer: &Layer<'a>, finish: &Finish, work: &Work<'_>, most: u32) -> (Layer<'a>, Grid, (f64, f64)) {
        let (w, h) = (f64::from(layer.frame.width), f64::from(layer.frame.height));
        let par = layer.frame.sample_aspect_ratio.map_or(1.0, |r| r.to_f64()).clamp(0.01, 100.0);
        let height = if finish.height > 0.0 { finish.height } else { h };
        let all = Rect { x0: 0.0, y0: 0.0, x1: w, y1: h };
        // (What a crop takes away is not mixed into the rest; text is cropped after its blur.)
        let part = layer.crop.filter(|_| !finish.alone).map_or(all, |c| Rect {
            x0: c.x0.clamp(0.0, w),
            y0: c.y0.clamp(0.0, h),
            x1: c.x1.clamp(0.0, w),
            y1: c.y1.clamp(0.0, h),
        });
        let far = if finish.alone { work.reach() } else { (0.0, 0.0) };
        let pad = |sx: f64, sy: f64| {
            let side = |s: f64| if s > 0.0 { crate::finish::reach(s) } else { 0.0 };
            (side(far.0 * height / par * sx), side(far.1 * height * sy))
        };
        let grid = Grid::of(&layer.transform, part, pad, most);
        let unit = (height / par * grid.to.a.abs(), height * grid.to.e.abs());
        let mut alone = Layer { graphic: layer.graphic, ..Layer::new(layer.frame, grid.to) };
        alone.colour = layer.colour.as_ref().and_then(crate::finish::colour_alone);
        alone.fx = layer.fx.as_ref().map(|f| crate::fx::LayerFx {
            key: f.key,
            stabilised: f.stabilised,
            luma: f.luma,
            lens: f.lens,
            ..Default::default()
        });
        (alone, grid, unit)
    }

    /// How often the picture is to be drawn twice as large too, for what is made from all of the
    /// layer's pixels (`None`: not at all).
    fn finer(grid: &Grid, work: &Work<'_>, unit: (f64, f64), most: u32) -> Option<u32> {
        let times = crate::finish::finer(grid);
        let needed = times > 0 && (!work.hides.is_empty() || work.wants_calm(unit));
        let (w, h) = ((grid.w << times).min(most), (grid.h << times).min(most));
        (needed && (w, h) == (grid.w << times, grid.h << times)).then_some(times)
    }

    /// Adds what drawing `layer` takes to `ahead`, for [`Gpu::prepare`]. Of its frame only the
    /// kind counts (its size, its layout and its colour), of its numbers only which there are.
    pub fn ahead(&self, gpu: &Gpu, layer: &Layer<'_>, ahead: &mut Ahead) -> Result<()> {
        if let Some(sheet) = layer.through.and_then(|t| t.sheet((1920, 1080), 8192)) {
            let (flat, seen) = layer.flat(&sheet);
            let key = ShaderKey::of(&seen, Stage::Layer, &self.settings)?.finished(false, &self.settings);
            ahead.add(Want::Layer(Box::new(ShaderKey { through: true, ..key })));
            return self.ahead(gpu, &flat, ahead);
        }
        let of = |layer: &Layer<'_>, stage| ShaderKey::of(layer, stage, &self.settings);
        let code = Code::of(&self.settings);
        let none = Finish::default();
        let finish = layer.finish.as_ref().unwrap_or(&none);
        let most = gpu.device.limits().max_texture_dimension_2d;
        let work = Work::of(finish, layer.colour.as_ref()).map(|w| (Self::alone(layer, finish, &w, most), w));
        if let Some(shadow) = layer.shadowed() {
            let exact = work.as_ref().map(|((_, grid, _), _)| grid.exact);
            let key = |after, whole: bool| -> Result<ShaderKey> {
                let key = of(&layer.shape(after), Stage::Layer)?;
                Ok(exact.map_or(key.clone(), |e| key.finished(e && whole, &self.settings)))
            };
            let mut add = |key| ahead.add(Want::Layer(Box::new(key)));
            add(key(shadow.shape(), shadow.plan().0 == 1)?);
            if layer.opacity < 1.0 {
                add(key(Affine::IDENTITY, true)?);
            }
            add(of(&layer.under(), Stage::Layer)?.finished(true, &self.settings));
            ahead.add(Want::Pass(Pass::Sum(Take::Plain), code));
            ahead.add(Want::Pass(Pass::Shade { own: layer.opacity < 1.0 }, code));
        }
        let mut add = |key| ahead.add(Want::Layer(Box::new(key)));
        let Some(((mut alone, grid, unit), work)) = work else {
            add(of(layer, Stage::Layer)?);
            return Ok(());
        };
        add(of(&alone, Stage::Develop { whole: !finish.alone })?);
        alone.blend = Blend::Replace;
        for colour in work.mattes() {
            alone.colour = Some(colour);
            add(of(&alone, Stage::Mattes)?);
        }
        add(of(layer, Stage::Layer)?.finished(grid.exact, &self.settings));
        let passes = work.passes(unit, Self::finer(&grid, &work, unit, most).is_some());
        passes.into_iter().for_each(|p| ahead.add(Want::Pass(p, code)));
        Ok(())
    }

    /// As [`Compositor::ahead`], for an adjustment: `windowed` as in [`Compositor::adjust_in`],
    /// `finish` as in [`Compositor::adjust_finished`], on a frame of `height` pixels.
    pub fn ahead_adjust(
        &self,
        colour: Option<&LayerColour>,
        windowed: bool,
        finish: Option<&Finish>,
        height: u32,
        ahead: &mut Ahead,
    ) {
        let empty = LayerColour { chain: Default::default(), mix: 0.0, secondaries: None };
        let work = finish.and_then(|f| Work::of(f, colour));
        if work.is_none() && finish.is_none_or(Finish::is_bare) {
            ahead.add(Want::Adjust(self.adjust_key(colour.unwrap_or(&empty), windowed)));
            return;
        }
        let own = colour.and_then(crate::finish::colour_alone);
        ahead.add(Want::Adjust(self.adjust_key(own.as_ref().unwrap_or(&empty), true)));
        let code = Code::of(&self.settings);
        if let Some(work) = &work {
            work.mattes().iter().for_each(|c| ahead.add(Want::Adjust(self.adjust_key(c, true))));
            let unit = (f64::from(height), f64::from(height));
            work.passes(unit, false).into_iter().for_each(|p| ahead.add(Want::Pass(p, code)));
        }
        ahead.add(Want::AdjustFinished(code));
    }

    fn adjust_key(&self, colour: &LayerColour, windowed: bool) -> AdjustKey {
        AdjustKey {
            space: self.settings.blend_space,
            display: self.settings.linearize == Linearize::Display,
            windowed,
            secondaries: colour.secondaries.is_some(),
            graded: !colour.chain.is_identity(),
            next: colour.moves(),
            more: colour.chain.has_more(),
            mattes: colour.secondaries.as_ref().is_some_and(|s| s.mattes.is_some()),
        }
    }

    /// Does `work` on a developed picture and submits it.
    #[allow(clippy::too_many_arguments)]
    fn passes(
        &mut self,
        gpu: &Gpu,
        picture: wgpu::Texture,
        fine: Option<(wgpu::Texture, u32)>,
        mattes: Vec<wgpu::Texture>,
        work: &Work<'_>,
        unit: (f64, f64),
        middle: (f64, f64),
    ) -> Result<wgpu::Texture> {
        let code = Code::of(&self.settings);
        let scopes = crate::convert::Scopes::push(gpu);
        let mut encoder = gpu.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("finish") });
        let done = self.finisher.run(gpu, &mut encoder, picture, fine, &mattes, work, unit, middle, code);
        gpu.submit([encoder.finish()]);
        mattes.into_iter().for_each(|m| self.finisher.give(m));
        scopes.pop()?;
        done
    }

    /// Draws layers as their stages say, over `background` or (`None`) what is there.
    fn draw_stages(
        &mut self,
        gpu: &Gpu,
        target: &wgpu::Texture,
        layers: &[(&Layer<'_>, Stage<'_>)],
        clear: Option<[f64; 4]>,
    ) -> Result<wgpu::SubmissionIndex> {
        if target.format() != TARGET_FORMAT {
            return Err(Error::Unsupported(format!("composite target must be {TARGET_FORMAT:?}")));
        }
        let (w, h) = (target.width(), target.height());
        let settings = self.settings;
        let background = clear.unwrap_or(settings.background);
        let clear = clear.is_some();
        let scopes = crate::convert::Scopes::push(gpu);
        let result = (|| {
            let mut keys = Vec::with_capacity(layers.len());
            let mut colour_binds: Vec<Option<wgpu::BindGroup>> = Vec::with_capacity(layers.len());
            self.staging.clear();
            for &(layer, stage) in layers {
                let key = ShaderKey::of(layer, stage, &settings)?;
                let maps = crate::maps::of(layer);
                colour_binds.push(match &layer.colour {
                    Some(c) if key.colour => Some(self.colour.bind(gpu, c, &maps, picture_aspect(layer.frame))?),
                    _ => None,
                });
                keys.push(key);
                let p = params(layer, stage, w, h, &settings)?;
                let at = self.staging.len();
                self.staging.resize(at + PARAM_STRIDE as usize, 0);
                self.staging[at..at + std::mem::size_of::<LayerParams>()].copy_from_slice(bytemuck::bytes_of(&p));
            }
            let blends = keys.iter().any(|k| k.working() && k.mode != BlendMode::Normal);
            if blends {
                if !target.usage().contains(wgpu::TextureUsages::COPY_SRC) {
                    return Err(Error::Unsupported("blend modes need a target that can be copied from".into()));
                }
                self.ensure_backdrop(gpu, w, h);
            }
            if layers.len() as u64 > self.capacity {
                self.capacity = (layers.len() as u64).next_power_of_two();
                let (u, b) = Self::uniforms(&gpu.device, &self.uniform_layout, self.capacity);
                self.uniform = u;
                self.uniform_bind = b;
            }
            if !self.staging.is_empty() {
                gpu.queue.write_buffer(&self.uniform, 0, &self.staging);
            }
            let mut pipelines = Vec::with_capacity(keys.len());
            for key in &keys {
                pipelines.push(self.finisher.held.get(gpu, Want::Layer(Box::new(key.clone())))?);
            }
            if self.backdrop.is_none() && keys.iter().any(|k| k.working() || k.has_maps()) {
                self.ensure_backdrop(gpu, 1, 1);
            }
            let mut map_binds = Vec::with_capacity(layers.len());
            for ((layer, _), key) in layers.iter().zip(&keys) {
                let maps = if key.has_maps() { crate::maps::of(layer) } else { Vec::new() };
                map_binds.push((!maps.is_empty()).then(|| {
                    let maps = self.maps.get(gpu, &maps);
                    self.behind(gpu, &self.backdrop.as_ref().expect("made above").0, &maps)
                }));
            }
            let view = target.create_view(&Default::default());
            let mut encoder =
                gpu.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("composite") });
            // One pass per run of layers; a blend-mode layer starts a new run after the target
            // so far is copied to the backdrop it reads.
            let mut start = 0usize;
            let mut first = true;
            while start < layers.len() || first {
                let mut end = start;
                while end < layers.len() {
                    let k = &keys[end];
                    if end > start && k.working() && k.mode != BlendMode::Normal {
                        break;
                    }
                    end += 1;
                }
                if start < layers.len() && keys[start].working() && keys[start].mode != BlendMode::Normal {
                    if first && clear {
                        // Nothing drawn yet: the backdrop is the background.
                        self.clear_pass(&mut encoder, &view, background);
                    }
                    let (bd, _) = self.backdrop.as_ref().expect("made above");
                    encoder.copy_texture_to_texture(
                        target.as_image_copy(),
                        bd.as_image_copy(),
                        wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
                    );
                    first = false;
                }
                let [r, g, b, a] = background;
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("composite"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: if clear && first {
                                wgpu::LoadOp::Clear(wgpu::Color { r, g, b, a })
                            } else {
                                wgpu::LoadOp::Load
                            },
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                first = false;
                for i in start..end {
                    let ((layer, stage), key) = (&layers[i], &keys[i]);
                    let Some(pipeline) = &pipelines[i] else { continue };
                    pass.set_pipeline(pipeline);
                    let picture = match stage {
                        Stage::Finished(f) | Stage::Through(f, _) => &f.bind,
                        _ => &layer.frame.bind,
                    };
                    pass.set_bind_group(0, picture, &[]);
                    pass.set_bind_group(1, &self.uniform_bind, &[(i as u64 * PARAM_STRIDE) as u32]);
                    if key.working() || key.has_maps() {
                        pass.set_bind_group(2, colour_binds[i].as_ref().unwrap_or(&self.no_colour), &[]);
                        let behind = map_binds[i].as_ref().unwrap_or(&self.backdrop.as_ref().expect("made above").1);
                        pass.set_bind_group(3, behind, &[]);
                    }
                    pass.draw(0..6, 0..1);
                }
                drop(pass);
                start = end;
            }
            let submission = gpu.submit([encoder.finish()]);
            for (layer, _) in layers {
                layer.frame.mark_used(&submission);
            }
            Ok(submission)
        })();
        scopes.pop()?;
        result
    }

    fn clear_pass(&self, encoder: &mut wgpu::CommandEncoder, view: &wgpu::TextureView, background: [f64; 4]) {
        let [r, g, b, a] = background;
        let _ = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("composite clear"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color { r, g, b, a }),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
    }

    /// A backdrop texture of at least `w`×`h` (exactly that size: copies are whole-texture).
    fn ensure_backdrop(&mut self, gpu: &Gpu, w: u32, h: u32) {
        if self.backdrop.as_ref().is_some_and(|(t, _)| t.width() == w && t.height() == h) {
            return;
        }
        let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("backdrop"),
            size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: TARGET_FORMAT,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let bind = self.behind(gpu, &texture, self.maps.none());
        self.backdrop = Some((texture, bind));
    }

    /// The bind group of what is behind a layer, and of its maps.
    fn behind(&self, gpu: &Gpu, backdrop: &wgpu::Texture, maps: &wgpu::TextureView) -> wgpu::BindGroup {
        let view = backdrop.create_view(&Default::default());
        let entry =
            |binding, view| wgpu::BindGroupEntry { binding, resource: wgpu::BindingResource::TextureView(view) };
        gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("backdrop"),
            layout: &self.backdrop_layout,
            entries: &[entry(0, &view), entry(1, maps)],
        })
    }

    /// Grades what `target` holds in place (an adjustment layer): the colour chain on the
    /// composite's working signal, mixed in by `opacity`. `target` holds premultiplied signal or
    /// linear light per [`ComposeSettings::blend_space`] and needs copy-source usage.
    pub fn adjust(
        &mut self,
        gpu: &Gpu,
        target: &wgpu::Texture,
        colour: &LayerColour,
        opacity: f32,
    ) -> Result<wgpu::SubmissionIndex> {
        self.adjust_in(gpu, target, colour, opacity, None)
    }

    /// [`Compositor::adjust`] inside a window: the grade is mixed in by `opacity` times the
    /// window's crop and masks (frame coordinates), as the reference's masked adjustment clips
    /// (power windows) are.
    pub fn adjust_in(
        &mut self,
        gpu: &Gpu,
        target: &wgpu::Texture,
        colour: &LayerColour,
        opacity: f32,
        window: Option<&crate::fx::AdjustWindow>,
    ) -> Result<wgpu::SubmissionIndex> {
        self.adjust_pass(gpu, target, target, colour, opacity, window)
    }

    /// [`Compositor::adjust_in`] with sharpen, blur, grain and hidden selections
    /// ([`crate::finish`]). Sizes are fractions of the frame's height.
    pub fn adjust_finished(
        &mut self,
        gpu: &Gpu,
        target: &wgpu::Texture,
        colour: Option<&LayerColour>,
        opacity: f32,
        window: &crate::fx::AdjustWindow,
        finish: &Finish,
    ) -> Result<wgpu::SubmissionIndex> {
        let work = Work::of(finish, colour);
        if work.is_none() && finish.is_bare() {
            let empty = LayerColour { chain: Default::default(), mix: 0.0, secondaries: None };
            return self.adjust_in(gpu, target, colour.unwrap_or(&empty), opacity, Some(window));
        }
        self.finisher.tick();
        let (w, h) = (target.width(), target.height());
        // The frame's place in the target: a monitor's bars are not part of the picture.
        let (fw, fh) = (f64::from(window.frame.0.max(1)), f64::from(window.frame.1.max(1)));
        let to_target = window.to_frame.inverse().unwrap_or(Affine::IDENTITY);
        let side = |a: f64, b: f64, n: u32| {
            let first = (a.min(b) - 0.5 - 1e-3).ceil().clamp(0.0, f64::from(n - 1));
            let last = (a.max(b) - 0.5 + 1e-3).ceil().clamp(first + 1.0, f64::from(n));
            (first as u32, (last - first) as u32)
        };
        let ((x0, y0), (x1, y1)) = (to_target.apply(0.0, 0.0), to_target.apply(fw, fh));
        let ((x, pw), (y, ph)) = (side(x0, x1, w), side(y0, y1, h));
        let whole = crate::fx::AdjustWindow { crop: None, masks: Vec::new(), ..window.clone() };
        let cut = |this: &mut Self, from: wgpu::Texture| -> Result<wgpu::Texture> {
            if (pw, ph) == (w, h) {
                return Ok(from);
            }
            let to = this.finisher.take(gpu, pw, ph)?;
            let mut e = gpu.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("adjust") });
            let origin = wgpu::Origin3d { x, y, z: 0 };
            e.copy_texture_to_texture(
                wgpu::TexelCopyTextureInfo { origin, ..from.as_image_copy() },
                to.as_image_copy(),
                wgpu::Extent3d { width: pw, height: ph, depth_or_array_layers: 1 },
            );
            gpu.submit([e.finish()]);
            this.finisher.give(from);
            Ok(to)
        };
        // The picture below, graded.
        let below = self.finisher.take(gpu, w, h)?;
        let own = colour.and_then(crate::finish::colour_alone);
        let own = own.unwrap_or_else(|| LayerColour { chain: Default::default(), mix: 0.0, secondaries: None });
        self.adjust_pass(gpu, target, &below, &own, 1.0, Some(&whole))?;
        let mut done = cut(self, below)?;
        if let Some(work) = &work {
            let mut mattes = Vec::new();
            for c in work.mattes() {
                let matte = self.finisher.take(gpu, w, h)?;
                self.adjust_pass(gpu, target, &matte, &c, 1.0, Some(&whole))?;
                mattes.push(cut(self, matte)?);
            }
            let unit = (fh * to_target.a.abs(), fh * to_target.e.abs());
            let middle = to_target.apply(fw / 2.0, fh / 2.0);
            let middle = (middle.0 - f64::from(x), middle.1 - f64::from(y));
            done = self.passes(gpu, done, None, mattes, work, unit, middle)?;
        }
        let drawn = self.adjust_last(gpu, target, &done, opacity, window, finish, (x, y));
        self.finisher.give(done);
        drawn
    }

    /// The finished picture over the target, by the opacity and the window, with the grain.
    #[allow(clippy::too_many_arguments)]
    fn adjust_last(
        &mut self,
        gpu: &Gpu,
        target: &wgpu::Texture,
        done: &wgpu::Texture,
        opacity: f32,
        window: &crate::fx::AdjustWindow,
        finish: &Finish,
        at: (u32, u32),
    ) -> Result<wgpu::SubmissionIndex> {
        let mut p = AdjustParams::of(target, opacity, 0.0, Some(window));
        if let Some(g) = finish.grain() {
            (p.grain, p.grain_seed) = crate::finish::grain_params(g);
        }
        if let Some(v) = finish.vignette() {
            p.vignette = v.params();
        }
        let per = 1.0 / window.frame.1.max(1) as f32;
        p.grain_at = [per, per, at.0 as f32, at.1 as f32];
        let code = Code::of(&self.settings);
        let scopes = crate::convert::Scopes::push(gpu);
        let pipeline = self.finisher.held.get(gpu, Want::AdjustFinished(code))?;
        let bind = self.finisher.bind_drawn(gpu, done);
        let ubind = self.adjust_uniform(gpu, &p);
        self.ensure_backdrop(gpu, target.width(), target.height());
        let binds = [&bind, &ubind, &self.no_colour];
        let drawn = self.adjust_draw(gpu, target, target, pipeline.as_ref(), binds);
        scopes.pop()?;
        Ok(drawn)
    }

    fn adjust_uniform(&self, gpu: &Gpu, p: &AdjustParams) -> wgpu::BindGroup {
        let uniform = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("adjust params"),
            size: std::mem::size_of::<AdjustParams>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        gpu.queue.write_buffer(&uniform, 0, bytemuck::bytes_of(p));
        gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("adjust params"),
            layout: &self.adjust_uniform_layout,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: uniform.as_entire_binding() }],
        })
    }

    /// Copies `from` to the backdrop (made for its size already) and draws over all of `into`
    /// (without a pipeline: nothing).
    fn adjust_draw(
        &self,
        gpu: &Gpu,
        from: &wgpu::Texture,
        into: &wgpu::Texture,
        pipeline: Option<&wgpu::RenderPipeline>,
        binds: [&wgpu::BindGroup; 3],
    ) -> wgpu::SubmissionIndex {
        let Some(pipeline) = pipeline else { return gpu.submit([]) };
        let mut encoder = gpu.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("adjust") });
        let (bd, bd_bind) = self.backdrop.as_ref().expect("made before");
        encoder.copy_texture_to_texture(
            from.as_image_copy(),
            bd.as_image_copy(),
            wgpu::Extent3d { width: from.width(), height: from.height(), depth_or_array_layers: 1 },
        );
        {
            let view = into.create_view(&Default::default());
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("adjust"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(pipeline);
            for (i, b) in binds.into_iter().enumerate() {
                pass.set_bind_group(i as u32, b, &[]);
            }
            pass.set_bind_group(3, bd_bind, &[]);
            pass.draw(0..3, 0..1);
        }
        gpu.submit([encoder.finish()])
    }

    /// The adjustment pass over `target` into `into` (the same texture, or one of its size): the
    /// graded picture, or what `colour` says is to be drawn of its selections.
    fn adjust_pass(
        &mut self,
        gpu: &Gpu,
        target: &wgpu::Texture,
        into: &wgpu::Texture,
        colour: &LayerColour,
        opacity: f32,
        window: Option<&crate::fx::AdjustWindow>,
    ) -> Result<wgpu::SubmissionIndex> {
        if target.format() != TARGET_FORMAT || !target.usage().contains(wgpu::TextureUsages::COPY_SRC) {
            return Err(Error::Unsupported("an adjustment needs an Rgba16Float target that can be copied from".into()));
        }
        let (w, h) = (target.width(), target.height());
        let key = self.adjust_key(colour, window.is_some());
        let frame = window.map_or((w, h), |win| (win.frame.0.max(1), win.frame.1.max(1)));
        let scopes = crate::convert::Scopes::push(gpu);
        let result = (|| {
            let bind = self.colour.bind(gpu, colour, &[], frame.0 as f64 / frame.1 as f64)?;
            self.ensure_backdrop(gpu, w, h);
            let pipeline = self.finisher.held.get(gpu, Want::Adjust(key))?;
            let p = AdjustParams::of(target, opacity, colour.mix, window);
            let ubind = self.adjust_uniform(gpu, &p);
            Ok(self.adjust_draw(gpu, target, into, pipeline.as_ref(), [&self.empty_bind, &ubind, &bind]))
        })();
        scopes.pop()?;
        result
    }

    /// A frame begins, for a caller that makes one frame by several composites (nested sequences,
    /// adjustment layers): textures none of the last frames used are let go. Without it every
    /// composite counts as a frame.
    pub fn begin_frame(&mut self) {
        self.finisher.begin_frame();
    }

    /// Drops cached colour tables and LUTs (they are rebuilt on use).
    pub fn release_colour(&mut self) {
        self.colour.clear();
        self.finisher.clear();
    }
}

impl AdjustParams {
    fn of(target: &wgpu::Texture, opacity: f32, mix: f32, window: Option<&crate::fx::AdjustWindow>) -> AdjustParams {
        let mut p = AdjustParams {
            v: [opacity.clamp(0.0, 1.0), mix.clamp(0.0, 1.0), 0.0, 0.0],
            t0: [1.0, 0.0, 0.0, 0.0],
            t1: [0.0, 1.0, 0.0, 0.0],
            frame: [target.width() as f32, target.height() as f32, 0.0, 0.0],
            grain: [0.0; 4],
            grain_seed: [0; 4],
            grain_at: [0.0; 4],
            vignette: [0.0; 4],
            fx: Default::default(),
        };
        if let Some(win) = window {
            let frame = (win.frame.0.max(1), win.frame.1.max(1));
            let t = &win.to_frame;
            p.t0 = [t.a as f32, t.b as f32, t.c as f32, 0.0];
            p.t1 = [t.d as f32, t.e as f32, t.f as f32, 0.0];
            p.frame = [frame.0 as f32, frame.1 as f32, 0.0, 0.0];
            p.fx.masks(&win.masks, &[], frame.0 as f64 / frame.1 as f64);
            if let Some([l, r, t, b, f]) = win.crop {
                p.fx.head[2] = 4.0;
                p.fx.head[3] = f as f32;
                p.fx.crop = [l as f32, r as f32, t as f32, b as f32];
            }
        }
        p
    }
}

#[cfg(test)]
mod ahead;
#[cfg(test)]
mod memory;
#[cfg(test)]
mod variants;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn affine_inverse_and_fit() {
        let t = Affine::scale(0.5, 0.5).then(Affine::translate(10.0, 20.0));
        let inv = t.inverse().unwrap();
        let (x, y) = t.apply(100.0, 40.0);
        let (bx, by) = inv.apply(x, y);
        assert!((bx - 100.0).abs() < 1e-9 && (by - 40.0).abs() < 1e-9);
        assert!(Affine::translate(3.0, -2.0).is_pixel_exact());
        assert!(!Affine::translate(0.5, 0.0).is_pixel_exact());
        let fit = Affine::fit(3840, 2160, 1.0, 1920, 1080);
        assert_eq!((fit.a, fit.e, fit.c, fit.f), (0.5, 0.5, 0.0, 0.0));
        let pillar = Affine::fit(1440, 1080, 1.0, 1920, 1080);
        assert_eq!(pillar.c, 240.0);
        assert!(Affine::scale(0.0, 1.0).inverse().is_none());
    }
}
