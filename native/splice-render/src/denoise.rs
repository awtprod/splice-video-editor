//! Noise reduction: a frame goes in, the same frame with less noise comes out.
//!
//! **Where.** On the source's own code values, before anything reads them: the result is a
//! [`GpuFrame`] of the same size, chroma layout and colour tags with 16-bit samples, so the key, the
//! masks, the grade and all that follows work as they do on any frame. There the noise is what the
//! camera made: brightness and colour apart, colour at its own resolution.
//!
//! **What noise is.** [`Denoise`] says how strong it is, how coarse, and how it changes with the
//! brightness. Each octave of detail has its own share of it (a codec takes the finest away and
//! leaves the coarse).
//!
//! **Over time** (when neighbours are given). Each neighbour is laid over the frame: its motion is
//! found by least squares on a pyramid (Lucas and Kanade 1981), one vector for eight by eight
//! pixels. What differs then is split into octaves, and of each only what noise can explain is
//! averaged in, pixel by pixel: where something moved otherwise, or appeared, the frame stays as it
//! is. No vector is trusted for itself. How much noise that left is known for every pixel.
//!
//! **In the frame.** What is left is averaged over places nearby that look alike (non-local means,
//! Buades, Coll and Morel 2005, over 5 x 5 places), and then each octave is shrunk towards nothing
//! where it holds no more than noise (undecimated wavelet shrinkage with the local energy: Starck
//! and Murtagh's "à trous" transform, and Mihçak and others 1999).
//!
//! What changes a sample is added to the sample as it was: a plane whose strength is 0 comes out as it
//! went in, to the bit. The result depends on the frames and the numbers alone.
//!
//! A pass reads at most some fifty samples for each it makes (the two that solve for a motion some 260,
//! but they make one for 8 x 8 pixels), and the work is handed to the GPU in parts, so that a slow one is
//! never busy with one of them for long.
//!
//! **Its shaders** are made where the compositor's are (`crate::pipelines`), and may be made before a
//! frame needs them ([`ahead`]). Which ones those are does not depend on the frame's size: that only
//! says how often they run.

pub mod measure;

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};

use splice_media::frame::{Component, PlaneLayout};
use splice_media::{AlphaMode, Family, Matrix, PixelLayout, Primaries, Range, Transfer};

use crate::pipelines::{Ahead, Held, Own, Want};
use crate::upload::{GpuFrame, TexturePool, pooled_texture};
use crate::{Error, Gpu, Result};

/// The brightnesses (of the signal, 0..1) [`Denoise::levels`] are for; between them it is mixed.
pub const LEVELS: [f64; 5] = [0.06, 0.2, 0.4, 0.6, 0.85];

/// Neighbours used at most.
pub const MAX_NEAR: usize = 4;

/// How strong noise is.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Noise {
    /// The standard deviation of its finest octave (of the signal's 0..1). 0: leave the plane alone.
    pub level: f64,
    /// The next octave's, a share of it (0.45: a camera's own pixels; 1: twice as coarse).
    pub grain: f64,
}

impl Noise {
    /// Its share of five octaves.
    fn octaves(&self) -> [f32; 5] {
        // (Measured on H.264's noise: what a codec makes coarse is coarse all the way down.)
        let (g, c) = (self.level * self.grain, self.coarse());
        let next = |share: f64, more: f64| g * share * (1.0 + more * c);
        [self.level, g, next(0.51, 0.95), next(0.26, 1.35), next(0.135, 1.4)].map(|v| v as f32)
    }

    /// As it is in the mean of a colour sample's pixels.
    fn halved(&self, (w, h): (i32, i32)) -> Noise {
        match w * h {
            1 => *self,
            2 => Noise { level: self.level * self.grain * 1.25, grain: 0.48 },
            _ => Noise { level: self.level * self.grain * 1.05, grain: 0.49 + 0.4 * self.coarse() },
        }
    }

    /// How much coarser it is than a camera's own.
    fn coarse(&self) -> f64 {
        (self.grain - 0.45).max(0.0)
    }

    /// As it is once the picture is made half as wide and high.
    fn half(&self) -> Noise {
        self.halved((2, 2))
    }

    /// Averaging alike places does less to coarse noise: more of it is left to take out.
    fn harder(&self) -> f32 {
        (1.0 + 1.5 * self.coarse()).min(1.6) as f32
    }

    /// All octaves together.
    fn whole(&self) -> f32 {
        (self.level * 1.03 * (1.0 + 1.4 * self.grain * self.grain).sqrt()) as f32
    }
}

/// What is to be taken out.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Denoise {
    pub luma: Noise,
    pub colour: Noise,
    /// How much stronger (1: as said) at each of [`LEVELS`].
    pub levels: [f64; 5],
    /// How much of it is taken out, of the brightness and of the colours: 1 is what it is said to be
    /// (more: as if there were more of it), 0 leaves the plane alone.
    pub amounts: [f64; 2],
}

impl Denoise {
    /// For a picture `times` smaller (a proxy) than the one this was measured on.
    pub fn on_smaller(&self, times: f64) -> Denoise {
        let halvings = if times.is_finite() { times.max(1.0).log2().round().min(4.0) as usize } else { 0 };
        let of = |n: Noise| (0..halvings).fold(n, |n, _| n.half());
        Denoise { luma: of(self.luma), colour: of(self.colour), ..*self }
    }
}

/// What is made.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Show {
    #[default]
    Picture,
    /// What was taken out, on grey, [`REMOVED_GAIN`] times as strong. (The frame is an opaque
    /// BT.709 one, whatever the source is.)
    Removed,
}

pub const REMOVED_GAIN: f64 = 6.0;

/// The most an octave of a difference may hold to be all noise, and from where it is none of it
/// (of the energy expected). In weak noise what moved stands out by itself. In strong noise a faint
/// edge does not, and the difference must be more like noise.
fn explained_by(luma: &Noise) -> (f32, f32) {
    let strong = ((luma.level - 0.014) / 0.008).clamp(0.0, 1.0) as f32;
    (1.6 - 0.4 * strong, 3.0 - 0.8 * strong)
}

/// Octaves a difference is split into.
const TIME_OCTAVES: usize = 3;
/// What the averaging of alike places leaves of each octave (of the share its weights say).
const LEFT: [f32; 5] = [1.25, 1.6, 2.4, 2.9, 3.2];
/// Least squares steps at each size.
const STEPS: usize = 2;
/// Halvings at which motion is found last.
const FINEST: usize = 1;

/// One pass's uniform block.
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Params {
    a: [f32; 4],
    b: [f32; 4],
    c: [f32; 4],
    d: [f32; 4],
    i: [i32; 4],
}

const NONE: Params = Params { a: [0.0; 4], b: [0.0; 4], c: [0.0; 4], d: [0.0; 4], i: [0; 4] };
const SLOT: u64 = 256;
const SLOTS: u64 = 512;

/// Where a component is in the planes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Slot {
    plane: u8,
    channel: u8,
    shift: u8,
    depth: u8,
    pack: u8,
    channels: u8,
}

/// How a frame's samples are read.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Read {
    slots: [Option<Slot>; 4],
    /// R'G'B' (turned into brightness and two colours), not Y'CbCr.
    rgb: bool,
    /// log2 of the chroma's subsampling.
    lw: u8,
    lh: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Pass {
    Luma(Read),
    Chroma(Read),
    /// Five taps `i.x` apart, across (`false`) or up.
    Blur(bool),
    /// The same upwards, then how strong noise is at that brightness.
    Strength,
    /// The mean of the luma pixels of a chroma sample.
    Down,
    /// The energy of an octave (the difference of two pictures) over five taps across.
    Energy,
    /// An octave without what noise alone explains, added to those before.
    Shrink,
    /// Alike places averaged: (colours, with the luma as a guide).
    Alike {
        colour: bool,
    },
    Half,
    Slope,
    Square,
    Step,
    Middle,
    Lay {
        colour: bool,
        /// Which channel it goes into.
        n: u8,
    },
    /// An octave of the differences, as far as noise explains it.
    Explain {
        first: bool,
    },
    Merge {
        colour: bool,
    },
    Write(Read, Plane, Show),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Plane {
    Luma,
    Chroma,
    Alpha,
    Rgb,
}

type F = wgpu::TextureFormat;
const LUMA: F = F::R32Float;
const CHROMA: F = F::Rg32Float;
const SHARE: F = F::R16Float;
const FIELD: F = F::Rg32Float;
const SLOPE: F = F::Rgba16Float;
const SQUARE: F = F::Rgba32Float;
const COLOUR_ENERGY: F = F::Rg16Float;
/// What the planes that are made are used for.
const PLANE: wgpu::TextureUsages = wgpu::TextureUsages::RENDER_ATTACHMENT
    .union(wgpu::TextureUsages::TEXTURE_BINDING)
    .union(wgpu::TextureUsages::COPY_SRC);
/// A number for each of so many neighbours.
fn near_format(near: usize) -> F {
    if near > 2 { F::Rgba16Float } else { F::Rg16Float }
}

struct Kept {
    texture: wgpu::Texture,
    used: u64,
}

/// Makes the passes; keeps their pipelines, and the working textures of the last size used.
pub struct Denoiser {
    layout: wgpu::BindGroupLayout,
    held: Held,
    /// Those of `held`, found without their shaders' text.
    pipelines: HashMap<(Pass, F), wgpu::RenderPipeline>,
    /// What was drawn.
    #[cfg(test)]
    pub(crate) drawn: HashSet<(Pass, F)>,
    params: wgpu::Buffer,
    blank: wgpu::Texture,
    free: Vec<Kept>,
    run: u64,
    /// The planes given out, of the last size made.
    made: Arc<Mutex<TexturePool>>,
    made_for: Size,
}

/// One frame being worked on.
struct Job<'a> {
    of: &'a mut Denoiser,
    gpu: &'a Gpu,
    encoder: wgpu::CommandEncoder,
    slots: Vec<u8>,
    last: Option<wgpu::SubmissionIndex>,
    /// It was to draw what [`passes`] did not name.
    lost: Option<(Pass, F)>,
}

/// A frame's brightness and colours as the passes read them.
struct Loaded {
    luma: wgpu::Texture,
    chroma: Option<wgpu::Texture>,
}

impl Read {
    /// `None`: not a layout whose samples are read here.
    pub(crate) fn of(frame: &GpuFrame) -> Result<Read> {
        let l = &frame.layout;
        let gbr = l.family == Family::Yuv && frame.color.matrix == Matrix::Rgb;
        let slot = |i: usize| -> Option<Slot> {
            let c: Component = *l.components.get(i)?;
            let p: PlaneLayout = *l.planes.get(usize::from(c.plane))?;
            let pack = *frame.pack.get(usize::from(c.plane))?;
            Some(Slot {
                plane: c.plane,
                channel: c.channel,
                shift: c.shift,
                depth: c.depth,
                pack,
                channels: p.channels,
            })
        };
        let alpha = l.has_alpha.then(|| slot(l.components.len() - 1)).flatten();
        let slots = match l.family {
            Family::Gray => [slot(0), None, None, alpha],
            _ if gbr => [slot(2), slot(0), slot(1), alpha],
            _ => [slot(0), slot(1), slot(2), alpha],
        };
        let whole = l.family == Family::Gray || slots[..3].iter().all(Option::is_some);
        if slots[0].is_none() || !whole || l.planes.len() > 4 {
            return Err(Error::Unsupported(format!("noise reduction of {}", l.ffmpeg_name)));
        }
        let rgb = gbr || l.family == Family::Rgb;
        let sub = |v: u8| if l.family == Family::Yuv { v } else { 0 };
        Ok(Read { slots, rgb, lw: sub(l.log2_chroma_w), lh: sub(l.log2_chroma_h) })
    }

    fn gray(&self) -> bool {
        self.slots[1].is_none()
    }

    /// Code values to the signal: offsets and scales of brightness, colours and alpha, or of red,
    /// blue, alpha and green (whose depths can differ).
    fn numbers(&self, frame: &GpuFrame) -> Params {
        let of = |i: usize, colour| codes(frame.color.range, colour, self.slots[i].map_or(8, |s| s.depth));
        let ((lo, ls), (co, cs)) = (of(0, false), of(if self.rgb { 2 } else { 1 }, !self.rgb));
        let (go, gs) = of(1, false);
        let alpha = 1.0 / ((1u64 << self.slots[3].map_or(8, |s| s.depth)) - 1) as f32;
        Params { a: [lo, ls, co, cs], b: [alpha, go, gs, 0.0], ..NONE }
    }
}

/// The offset and scale of a component's codes (as the compositor reads them).
pub(crate) fn codes(range: Range, chroma: bool, depth: u8) -> (f32, f32) {
    let k = 2f64.powi(i32::from(depth) - 8);
    let max = ((1u64 << depth) - 1) as f64;
    let (offset, scale) = match (range, chroma) {
        (Range::Limited, false) => (16.0 * k, 1.0 / (219.0 * k)),
        (Range::Limited, true) => (128.0 * k, 1.0 / (224.0 * k)),
        (Range::Full, false) => (0.0, 1.0 / max),
        (Range::Full, true) => (2f64.powi(i32::from(depth) - 1), 1.0 / max),
    };
    (offset as f32, scale as f32)
}

impl Denoiser {
    pub fn new(gpu: &Gpu) -> Denoiser {
        let layout = gpu.device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("denoise pass"),
            entries: bound(),
        });
        let params = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("denoise params"),
            size: SLOT * SLOTS,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let blank = texture_of(gpu, SHARE, 1, 1);
        let made = Default::default();
        Denoiser {
            layout,
            held: Held::new(),
            pipelines: HashMap::new(),
            #[cfg(test)]
            drawn: HashSet::new(),
            params,
            blank,
            free: Vec::new(),
            run: 0,
            made,
            made_for: (0, 0),
        }
    }

    /// Whether it waits for shaders that are not made yet (the default). If not, they are asked for
    /// and [`Denoiser::run`] makes nothing.
    pub fn set_waits(&mut self, waits: bool) {
        self.held.waits = waits;
    }

    /// Whether anything was missing since [`Denoiser::start_over`].
    pub fn unfinished(&self) -> bool {
        !self.held.missing.is_empty()
    }

    /// Whether what was missing is there now (or an error).
    pub fn can_go_on(&self, gpu: &Gpu) -> bool {
        self.held.arrived(gpu)
    }

    /// Whether a shader could not be made since this was asked last.
    pub fn take_refused(&mut self) -> bool {
        std::mem::take(&mut self.held.refused)
    }

    /// A picture begins: nothing is missing in it.
    pub fn start_over(&mut self) {
        self.held.missing.clear();
    }

    /// Lets the working textures go.
    pub fn rest(&mut self) {
        self.free.clear();
        // (Frames still in use give theirs back to a pool nobody has, and it goes with the last one.)
        self.made = Default::default();
    }

    /// Working textures held (tests, diagnostics).
    pub fn held(&self) -> usize {
        self.free.len()
    }

    /// Their memory.
    pub fn bytes(&self) -> u64 {
        let of = |t: &wgpu::Texture| {
            u64::from(t.width()) * u64::from(t.height()) * u64::from(t.format().block_copy_size(None).unwrap_or(0))
        };
        self.free.iter().map(|k| of(&k.texture)).sum()
    }

    /// `frame` with less noise. `near`: frames of the same kind before and after it, at most
    /// [`MAX_NEAR`] (others are left out). `None`: it does not wait, and a shader is not made yet.
    pub fn run(
        &mut self,
        gpu: &Gpu,
        frame: &GpuFrame,
        near: &[&GpuFrame],
        d: &Denoise,
        show: Show,
    ) -> Result<Option<GpuFrame>> {
        let read = Read::of(frame)?;
        crate::convert::check_size(gpu, frame.width, frame.height)?;
        let same =
            |f: &&&GpuFrame| (f.width, f.height) == (frame.width, frame.height) && Read::of(f).is_ok_and(|r| r == read);
        let near: Vec<&GpuFrame> = near.iter().filter(same).take(MAX_NEAR).copied().collect();
        // All are asked for before the first is needed.
        let (luma, colour) = d.taken();
        let mut whole = true;
        for (pass, format) in passes(&read, near.len(), luma.level > 0.0, colour.level > 0.0, show) {
            whole &= self.pipeline(gpu, pass, format)?;
        }
        if !whole {
            return Ok(None);
        }
        let scopes = crate::convert::Scopes::push(gpu);
        self.run += 1;
        if std::mem::replace(&mut self.made_for, (frame.width, frame.height)) != (frame.width, frame.height) {
            self.made = Default::default();
        }
        let encoder = gpu.device.create_command_encoder(&Default::default());
        let mut job = Job { of: self, gpu, encoder, slots: Vec::new(), last: None, lost: None };
        let made = job.frame(frame, &read, &near, d, show);
        let lost = job.lost;
        // (What this run did not use is of another size.)
        let run = self.run;
        self.free.retain(|k| k.used == run);
        scopes.pop()?;
        match lost {
            None => made.map(Some),
            Some(pass) => Err(Error::Unsupported(format!("a pass nobody made: {pass:?}"))),
        }
    }

    /// Whether the pass can be drawn.
    fn pipeline(&mut self, gpu: &Gpu, pass: Pass, format: F) -> Result<bool> {
        if !self.pipelines.contains_key(&(pass, format)) {
            let Some(made) = self.held.get(gpu, want(pass, format))? else { return Ok(false) };
            self.pipelines.insert((pass, format), made);
        }
        Ok(true)
    }
}

impl Denoise {
    /// What is taken out of the brightness and of the colours.
    fn taken(&self) -> (Noise, Noise) {
        (bounded(&self.luma, self.amounts[0]), bounded(&self.colour, self.amounts[1]))
    }
}

fn bounded(n: &Noise, amount: f64) -> Noise {
    Noise {
        level: if (n.level * amount).is_finite() { (n.level * amount).clamp(0.0, 0.5) } else { 0.0 },
        grain: if n.grain.is_finite() { n.grain.clamp(0.1, 2.0) } else { 0.45 },
    }
}

/// Adds the shaders that frames like `frame` take, whatever is taken out of them: within the frame,
/// and with up to `near` neighbours. (A film's first frames, and those beside a cut, have fewer.)
pub fn ahead(frame: &GpuFrame, near: usize, show: Show, into: &mut Ahead) -> Result<()> {
    every(&Read::of(frame)?, near, show).into_iter().for_each(|(pass, format)| into.add(want(pass, format)));
    Ok(())
}

/// The passes of a frame with any number of neighbours up to `near`.
fn every(read: &Read, near: usize, show: Show) -> Vec<(Pass, F)> {
    let mut seen = HashSet::new();
    let all = (0..=near.min(MAX_NEAR)).rev().flat_map(|near| passes(read, near, true, true, show));
    all.filter(|p| seen.insert(*p)).collect()
}

/// A tiny picture like the one [`Denoiser::run`] makes of `frame`, and says it has its size: what is
/// drawn with that one takes the shaders this one takes.
pub fn stand_in(gpu: &Gpu, frame: &GpuFrame, show: Show) -> Result<GpuFrame> {
    let read = Read::of(frame)?;
    let small = Arc::default();
    let planes = planes_made(&read).into_iter();
    let planes = planes.map(|(_, format, _)| pooled_texture(&small, gpu, (format, 16, 16), PLANE)).collect();
    let mut f = as_was(
        GpuFrame::from_planes(gpu, planes, layout_made(&read, &frame.layout), frame.color, 16, 16, 0)?,
        frame,
        show,
    );
    (f.width, f.height) = (frame.width, frame.height);
    Ok(f)
}

/// What is known of `was` is known of what was made of it.
fn as_was(mut made: GpuFrame, was: &GpuFrame, show: Show) -> GpuFrame {
    made.color = was.color;
    if show == Show::Removed {
        (made.color.primaries, made.color.transfer) = (Primaries::Bt709, Transfer::Bt709);
    }
    made.alpha = was.alpha;
    made.full = was.full;
    made.sample_aspect_ratio = was.sample_aspect_ratio;
    made
}

/// What group 0 of every pass binds.
fn bound() -> &'static [wgpu::BindGroupLayoutEntry] {
    static BOUND: OnceLock<Vec<wgpu::BindGroupLayoutEntry>> = OnceLock::new();
    BOUND.get_or_init(|| {
        let entry = |binding, ty| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty,
            count: None,
        };
        let uniform = wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: true,
            min_binding_size: wgpu::BufferSize::new(std::mem::size_of::<Params>() as u64),
        };
        let texture = wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: false },
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        };
        let sampler = wgpu::BindingType::Sampler(wgpu::SamplerBindingType::NonFiltering);
        let textures = (1..=5).map(|i| entry(i, texture));
        [entry(0, uniform)].into_iter().chain(textures).chain([entry(6, sampler)]).collect()
    })
}

/// The pipeline of a pass that draws into `format`. (Written once: a project's frames are gone
/// through by the thousand.)
pub(crate) fn want(pass: Pass, format: F) -> Want {
    static KEPT: OnceLock<Mutex<HashMap<(Pass, F), Want>>> = OnceLock::new();
    let mut kept = KEPT.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
    kept.entry((pass, format)).or_insert_with(|| described(pass, format)).clone()
}

fn described(pass: Pass, format: F) -> Want {
    let all = wgpu::ColorWrites::ALL;
    let targets = match pass {
        Pass::Lay { colour, n } => {
            vec![(format, wgpu::ColorWrites::from_bits_truncate(1 << n)); if colour { 2 } else { 1 }]
        }
        Pass::Alike { .. } | Pass::Explain { first: true } => vec![(format, all), (SHARE, all)],
        _ => vec![(format, all)],
    };
    let mut groups = vec![bound().to_vec()];
    if matches!(pass, Pass::Luma(_) | Pass::Chroma(_) | Pass::Write(..)) {
        groups.push(crate::composite::frame_bind_entries().to_vec());
    }
    Want::Own(Box::new(Own { label: "denoise", source: shader(pass).into(), targets, groups }))
}

/// Every pass that [`Job::frame`] draws, and what it draws into. `near`: how many neighbours there
/// are; `luma`, `colour`: whether anything is taken out of the brightness and of the colours.
pub(crate) fn passes(read: &Read, near: usize, luma: bool, colour: bool, show: Show) -> Vec<(Pass, F)> {
    let colour = colour && !read.gray();
    let mut all = vec![(Pass::Luma(*read), LUMA)];
    let blur = |format| [false, true].map(|up| (Pass::Blur(up), format));
    let still = |format, energy| {
        let own = [(Pass::Alike { colour: format == CHROMA }, format), (Pass::Energy, energy), (Pass::Shrink, format)];
        blur(format).into_iter().chain(own)
    };
    if luma || colour {
        all.extend([(Pass::Blur(false), LUMA), (Pass::Strength, SHARE)]);
    }
    if luma {
        all.extend(still(LUMA, SHARE));
    }
    if colour {
        all.extend([(Pass::Chroma(*read), CHROMA), (Pass::Down, SHARE)]);
        all.extend(still(CHROMA, COLOUR_ENERGY));
    }
    if near > 0 && (luma || colour) {
        all.extend([(Pass::Half, SHARE), (Pass::Slope, SLOPE), (Pass::Square, SQUARE)]);
        all.extend([(Pass::Step, FIELD), (Pass::Middle, FIELD)]);
        let format = near_format(near);
        all.extend(blur(format));
        all.extend([
            (Pass::Energy, format),
            (Pass::Explain { first: true }, format),
            (Pass::Explain { first: false }, format),
        ]);
        let lay = |colour| (0..near as u8).map(move |n| (Pass::Lay { colour, n }, format));
        all.extend(lay(false));
        if luma {
            all.push((Pass::Merge { colour: false }, LUMA));
        }
        if colour {
            all.push((Pass::Down, format));
            all.extend(lay(true));
            all.push((Pass::Merge { colour: true }, CHROMA));
        }
    }
    all.extend(planes_made(read).into_iter().map(|(plane, format, _)| (Pass::Write(*read, plane, show), format)));
    let mut seen = HashSet::new();
    all.retain(|p| seen.insert(*p));
    all
}

/// The planes that are made of a frame, and whether they have the colours' size.
fn planes_made(read: &Read) -> Vec<(Plane, F, bool)> {
    if read.rgb {
        return vec![(Plane::Rgb, F::Rgba16Uint, false)];
    }
    let mut planes = vec![(Plane::Luma, F::R16Uint, false)];
    if !read.gray() {
        planes.push((Plane::Chroma, F::Rg16Uint, true));
    }
    if read.slots[3].is_some() {
        planes.push((Plane::Alpha, F::R16Uint, false));
    }
    planes
}

/// The samples of a frame made here, plane by plane without padding (tests, measurements). Waits for
/// the GPU.
pub fn read_planes(gpu: &Gpu, frame: &GpuFrame) -> Result<Vec<Vec<u16>>> {
    let mut planes = Vec::new();
    for t in frame.textures() {
        if !t.usage().contains(wgpu::TextureUsages::COPY_SRC) || !matches!(frame.layout.bit_depth, 16) {
            return Err(Error::Unsupported("only frames of the noise reduction are read back".into()));
        }
        let texel = t.format().block_copy_size(None).unwrap_or(2);
        let (line, row) = (t.width() * texel, (t.width() * texel).next_multiple_of(256));
        gpu.check_buffer(u64::from(row) * u64::from(t.height()), "reading this picture back")?;
        let buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("readback"),
            size: u64::from(row) * u64::from(t.height()),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        let layout = wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: None };
        encoder.copy_texture_to_buffer(
            t.as_image_copy(),
            wgpu::TexelCopyBufferInfo { buffer: &buffer, layout },
            t.size(),
        );
        gpu.submit([encoder.finish()]);
        let (tx, rx) = std::sync::mpsc::channel();
        buffer.slice(..).map_async(wgpu::MapMode::Read, move |r| drop(tx.send(r)));
        gpu.wait();
        rx.recv().map_err(|e| Error::Map(e.to_string()))?.map_err(|e| Error::Map(e.to_string()))?;
        let data = buffer.slice(..).get_mapped_range().map_err(|e| Error::Map(format!("{e:?}")))?;
        let lines = data.chunks(row as usize).flat_map(|r| r[..line as usize].as_chunks::<2>().0);
        planes.push(lines.map(|b| u16::from_le_bytes(*b)).collect());
    }
    Ok(planes)
}

/// Every pipeline that frames like this one can take, with a name.
#[cfg(test)]
pub(crate) fn wants(frame: &GpuFrame) -> Vec<(String, Want)> {
    let read = Read::of(frame).unwrap();
    let mut all = every(&read, MAX_NEAR, Show::Picture);
    all.extend(planes_made(&read).into_iter().map(|(plane, f, _)| (Pass::Write(read, plane, Show::Removed), f)));
    all.into_iter().map(|(pass, format)| (format!("{pass:?} into {format:?}"), want(pass, format))).collect()
}

fn texture_of(gpu: &Gpu, format: F, w: u32, h: u32) -> wgpu::Texture {
    gpu.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("denoise"),
        size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    })
}

type Size = (u32, u32);

fn size(t: &wgpu::Texture) -> Size {
    (t.width(), t.height())
}

impl Job<'_> {
    fn take(&mut self, format: F, (w, h): Size) -> wgpu::Texture {
        let free = &mut self.of.free;
        let fits = |k: &Kept| k.texture.format() == format && size(&k.texture) == (w, h);
        match free.iter().position(fits) {
            Some(i) => free.swap_remove(i).texture,
            None => texture_of(self.gpu, format, w, h),
        }
    }

    /// (The commands that use it are recorded: later ones wait for them.)
    fn give(&mut self, textures: impl IntoIterator<Item = wgpu::Texture>) {
        let used = self.of.run;
        self.of.free.extend(textures.into_iter().map(|texture| Kept { texture, used }));
    }

    /// One pass into `into`; `fresh`: what was in them does not matter.
    fn draw(
        &mut self,
        pass: Pass,
        into: &[&wgpu::Texture],
        from: &[&wgpu::Texture],
        frame: Option<&GpuFrame>,
        params: Params,
        fresh: bool,
    ) {
        let gpu = self.gpu;
        if self.slots.len() as u64 >= SLOT * SLOTS {
            self.submit();
        }
        let at = self.slots.len();
        self.slots.extend_from_slice(bytemuck::bytes_of(&params));
        self.slots.resize(at + SLOT as usize, 0);
        let views: Vec<_> =
            (0..5).map(|i| from.get(i).unwrap_or(&&self.of.blank).create_view(&Default::default())).collect();
        let mut entries = vec![wgpu::BindGroupEntry {
            binding: 0,
            resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                buffer: &self.of.params,
                offset: 0,
                size: wgpu::BufferSize::new(std::mem::size_of::<Params>() as u64),
            }),
        }];
        for (i, v) in views.iter().enumerate() {
            entries
                .push(wgpu::BindGroupEntry { binding: i as u32 + 1, resource: wgpu::BindingResource::TextureView(v) });
        }
        entries.push(wgpu::BindGroupEntry { binding: 6, resource: wgpu::BindingResource::Sampler(&self.gpu.nearest) });
        let bind = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("denoise pass"),
            layout: &self.of.layout,
            entries: &entries,
        });
        let Some(pipeline) = self.of.pipelines.get(&(pass, into[0].format())) else {
            debug_assert!(false, "`passes` does not name {pass:?}");
            self.lost = Some((pass, into[0].format()));
            return;
        };
        #[cfg(test)]
        self.of.drawn.insert((pass, into[0].format()));
        let targets: Vec<_> = into.iter().map(|t| t.create_view(&Default::default())).collect();
        let load = if fresh { wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT) } else { wgpu::LoadOp::Load };
        let attach = |view| {
            let ops = wgpu::Operations { load, store: wgpu::StoreOp::Store };
            Some(wgpu::RenderPassColorAttachment { view, depth_slice: None, resolve_target: None, ops })
        };
        let attachments: Vec<_> = targets.iter().map(attach).collect();
        let mut p = self.encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("denoise"),
            color_attachments: &attachments,
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        p.set_pipeline(pipeline);
        p.set_bind_group(0, &bind, &[at as u32]);
        if let Some(f) = frame {
            p.set_bind_group(1, &f.bind, &[]);
        }
        p.draw(0..3, 0..1);
    }

    /// One pass into a new texture.
    fn pass(&mut self, pass: Pass, format: F, size: Size, from: &[&wgpu::Texture], params: Params) -> wgpu::Texture {
        let into = self.take(format, size);
        self.draw(pass, &[&into], from, None, params, true);
        into
    }

    /// Hands over what is recorded.
    fn submit(&mut self) {
        if self.slots.is_empty() {
            return;
        }
        self.gpu.queue.write_buffer(&self.of.params, 0, &self.slots);
        self.slots.clear();
        let next = self.gpu.device.create_command_encoder(&Default::default());
        let done = std::mem::replace(&mut self.encoder, next);
        self.last = Some(self.gpu.submit([done.finish()]));
    }

    fn load(&mut self, f: &GpuFrame, read: &Read, colours: bool) -> Loaded {
        let numbers = read.numbers(f);
        let whole = (f.width, f.height);
        let luma = self.take(LUMA, whole);
        self.draw(Pass::Luma(*read), &[&luma], &[], Some(f), numbers, true);
        let part = (f.width.div_ceil(1 << read.lw), f.height.div_ceil(1 << read.lh));
        let chroma = (colours && !read.gray()).then(|| {
            let c = self.take(CHROMA, part);
            self.draw(Pass::Chroma(*read), &[&c], &[], Some(f), numbers, true);
            c
        });
        Loaded { luma, chroma }
    }

    fn frame(
        &mut self,
        frame: &GpuFrame,
        read: &Read,
        near: &[&GpuFrame],
        d: &Denoise,
        show: Show,
    ) -> Result<GpuFrame> {
        let (luma, colour) = d.taken();
        let (on_luma, on_colour) = (luma.level > 0.0, colour.level > 0.0 && !read.gray());
        let was = self.load(frame, read, on_colour);
        let (mut y, mut c) = (None, None);
        if on_luma || on_colour {
            // How strong noise is, from the brightness round each pixel.
            let strength = {
                let across = self.pass(Pass::Blur(false), LUMA, size(&was.luma), &[&was.luma], step(2));
                let l = d.levels.map(|v| if v.is_finite() { v.clamp(0.1, 10.0) as f32 } else { 1.0 });
                let k = LEVELS.map(|v| v as f32);
                let p = Params {
                    a: [l[0], l[1], l[2], l[3]],
                    b: [l[4], k[4], 0.0, 0.0],
                    c: [k[0], k[1], k[2], k[3]],
                    ..step(2)
                };
                let s = self.pass(Pass::Strength, SHARE, size(&was.luma), &[&across], p);
                self.give([across]);
                s
            };
            let sub = (1i32 << read.lw, 1i32 << read.lh);
            let down = Params { i: [sub.0, sub.1, 0, 0], ..NONE };
            let small = was.chroma.as_ref().map(|c| {
                let part = size(c);
                self.pass(Pass::Down, SHARE, part, &[&strength], down)
            });
            let format = near_format(near.len());
            let (mut ny, mut nc) = (None, None);
            if !near.is_empty() {
                // (Motion is found on the brightness, and the colours are judged with it, whatever is
                // asked for it.)
                let known = if d.luma.level > 0.0 { d.luma.level } else { colour.level };
                let seen = if on_luma { luma } else { bounded(&Noise { level: known, ..d.luma }, 1.0) };
                let mut laid = self.laid(&was, read, near, seen.whole()).into_iter();
                let first = laid.next().expect("brightness is always laid");
                let under = small.as_ref().map(|s| self.pass(Pass::Down, format, size(s), &[&first], down));
                if on_luma {
                    let (e, left) = self.explained(vec![(first, luma)], 1, &strength, near.len(), explained_by(&seen));
                    let p = used(near.len());
                    y = Some(self.pass(Pass::Merge { colour: false }, LUMA, size(&was.luma), &[&was.luma, &e[0]], p));
                    self.give(e);
                    ny = Some(left);
                } else {
                    self.give([first]);
                }
                if let (Some(was), Some(small), Some(under)) = (&was.chroma, &small, under) {
                    let mut all: Vec<_> = laid.map(|l| (l, colour)).collect();
                    all.push((under, seen.halved(sub)));
                    let (e, left) = self.explained(all, 2, small, near.len(), explained_by(&seen));
                    let p = used(near.len());
                    c = Some(self.pass(Pass::Merge { colour: true }, CHROMA, size(was), &[was, &e[0], &e[1]], p));
                    self.give(e);
                    nc = Some(left);
                }
            }
            self.submit();
            if on_luma {
                let from = y.take();
                let done = self.still(from.as_ref().unwrap_or(&was.luma), &strength, ny.as_ref(), None, &luma, &luma);
                self.give(from.into_iter().chain(ny));
                y = Some(done);
            }
            if let (Some(was_c), Some(small)) = (&was.chroma, &small) {
                let guide = self.pass(Pass::Down, SHARE, size(was_c), &[y.as_ref().unwrap_or(&was.luma)], down);
                let from = c.take();
                let guided = Some(&guide);
                let done = self.still(from.as_ref().unwrap_or(was_c), small, nc.as_ref(), guided, &colour, &luma);
                self.give(from.into_iter().chain(nc).chain([guide]));
                c = Some(done);
            }
            self.give([strength].into_iter().chain(small));
        }
        let planes = self.write(frame, read, &was, y.as_ref(), c.as_ref(), show);
        self.give([was.luma].into_iter().chain(was.chroma).chain(y).chain(c));
        self.submit();
        let made = GpuFrame::from_planes(
            self.gpu,
            planes,
            layout_made(read, &frame.layout),
            frame.color,
            frame.width,
            frame.height,
            frame.frame_number,
        )?;
        let mut made = as_was(made, frame, show);
        made.written_by = self.last.clone();
        if let Some(s) = &self.last {
            frame.mark_used(s);
            near.iter().for_each(|n| n.mark_used(s));
        }
        Ok(made)
    }

    fn write(
        &mut self,
        frame: &GpuFrame,
        read: &Read,
        was: &Loaded,
        y: Option<&wgpu::Texture>,
        c: Option<&wgpu::Texture>,
        show: Show,
    ) -> Vec<crate::upload::PlaneTexture> {
        let mut numbers = read.numbers(frame);
        let range = frame.color.range;
        let ((lo, ls), (co, cs)) = (codes(range, false, 16), codes(range, !read.rgb, 16));
        numbers.c = [lo, 1.0 / ls, co, 1.0 / cs];
        numbers.d = [REMOVED_GAIN as f32, 0.0, 0.0, 0.0];
        let part = (frame.width.div_ceil(1 << read.lw), frame.height.div_ceil(1 << read.lh));
        let whole = (frame.width, frame.height);
        let mut planes = Vec::new();
        let made = self.of.made.clone();
        for (plane, format, of_colour) in planes_made(read) {
            let (w, h) = if of_colour { part } else { whole };
            let texture = pooled_texture(&made, self.gpu, (format, w, h), PLANE);
            let old_c = was.chroma.as_ref();
            // (`p.i`: whether there is a new brightness, and new colours; and colours that hold no more
            // than their alpha.)
            let within = i32::from(frame.alpha == AlphaMode::Premultiplied);
            numbers.i = [i32::from(y.is_some()), i32::from(c.is_some() && old_c.is_some()), within, 0];
            let old = &was.luma;
            let from = [old, y.unwrap_or(old), old_c.unwrap_or(old), c.unwrap_or(old)];
            self.draw(Pass::Write(*read, plane, show), &[&texture.texture], &from, Some(frame), numbers, true);
            planes.push(texture);
        }
        planes
    }

    /// `picture` with its alike places averaged and its octaves shrunk.
    fn still(
        &mut self,
        picture: &wgpu::Texture,
        strength: &wgpu::Texture,
        left: Option<&wgpu::Texture>,
        guide: Option<&wgpu::Texture>,
        noise: &Noise,
        luma: &Noise,
    ) -> wgpu::Texture {
        let (at, format) = (size(picture), picture.format());
        let (alike, share) = (self.take(format, at), self.take(SHARE, at));
        let harder = noise.harder();
        let own = noise.whole() * harder;
        // (The guide has been cleaned and halved already.)
        let guided = if luma.level > 0.0 { luma.whole() * 0.7 } else { own * 2.0 };
        let p = Params { a: [own, guided, 0.0, 0.0], i: [i32::from(left.is_some()), 0, 0, 0], ..NONE };
        let from = [picture, strength, left.unwrap_or(strength), guide.unwrap_or(strength)];
        self.draw(Pass::Alike { colour: guide.is_some() }, &[&alike, &share], &from, None, p, true);
        self.submit();
        let mut now = alike;
        let mut sum: Option<wgpu::Texture> = None;
        let octaves = noise.octaves();
        let energies = if format == LUMA { SHARE } else { COLOUR_ENERGY };
        for (j, (sd, left)) in octaves.iter().zip(LEFT).enumerate() {
            let next = self.blurred(&now, 1 << j);
            let p = Params { a: [1.0 / (sd * left * harder).powi(2).max(1e-12), 0.0, 0.0, 0.0], ..step(1 << j) };
            let e = self.pass(Pass::Energy, energies, at, &[&now, &next], p);
            let last = j + 1 == octaves.len();
            let p = Params { i: [1 << j, i32::from(j > 0), i32::from(last), 0], ..NONE };
            let from = [&now, &next, &e, &share, sum.as_ref().unwrap_or(&now)];
            let more = self.pass(Pass::Shrink, format, at, &from, p);
            let old = std::mem::replace(&mut now, next);
            let sums = sum.replace(more);
            self.give(sums.into_iter().chain([old, e]));
            if j % 2 == 1 {
                self.submit();
            }
        }
        self.give([now, share]);
        sum.expect("five octaves")
    }

    fn blurred(&mut self, t: &wgpu::Texture, apart: i32) -> wgpu::Texture {
        let across = self.pass(Pass::Blur(false), t.format(), size(t), &[t], step(apart));
        let both = self.pass(Pass::Blur(true), t.format(), size(t), &[&across], step(apart));
        self.give([across]);
        both
    }

    /// Each neighbour laid over the frame, less the frame: brightness, and the two colours, a
    /// neighbour to a channel.
    fn laid(&mut self, was: &Loaded, read: &Read, near: &[&GpuFrame], noise: f32) -> Vec<wgpu::Texture> {
        let whole = size(&was.luma);
        let format = near_format(near.len());
        let mut out = vec![self.take(format, whole)];
        if let Some(c) = &was.chroma {
            out.extend([self.take(format, size(c)), self.take(format, size(c))]);
        }
        let mine = self.pyramid(&was.luma);
        let mut slopes = Vec::new();
        for (l, t) in mine.iter().enumerate().skip(FINEST) {
            let slope = self.pass(Pass::Slope, SLOPE, size(t), &[t], NONE);
            // Noise of a halved picture is less; it holds the vector where there is nothing to see.
            let left = noise / (1.0 + 1.5 * l as f32);
            let p = Params { a: [115.0 * left * left + 1e-6, 0.0, 0.0, 0.0], ..NONE };
            let square = self.pass(Pass::Square, SQUARE, cells(size(t)), &[&slope], p);
            slopes.push((l, slope, square));
        }
        self.give(mine);
        for (n, f) in near.iter().enumerate() {
            let other = self.load(f, read, was.chroma.is_some());
            let theirs = self.pyramid(&other.luma);
            let mut field: Option<wgpu::Texture> = None;
            for (l, slope, square) in slopes.iter().rev() {
                for s in 0..STEPS {
                    // (`i.x`: 0 none yet, 1 a smaller picture's, 2 this one's.)
                    let from = if field.is_none() { 0 } else { 1 + (s > 0) as i32 };
                    let p = Params { i: [from, 0, 0, 0], ..NONE };
                    let at = size(square);
                    let t = [slope, &theirs[*l], square, field.as_ref().unwrap_or(square)];
                    let next = self.pass(Pass::Step, FIELD, at, &t, p);
                    let old = field.replace(next);
                    self.give(old);
                }
                let found = field.take().expect("a step was made");
                field = Some(self.pass(Pass::Middle, FIELD, size(&found), &[&found], NONE));
                self.give([found]);
            }
            let field = field.expect("a pyramid has a level");
            self.give(theirs);
            let cell = (8 << FINEST) as f32;
            let lay = |sub: (i32, i32)| Params {
                a: [
                    sub.0 as f32 / cell,
                    sub.1 as f32 / cell,
                    (1 << FINEST) as f32 / sub.0 as f32,
                    (1 << FINEST) as f32 / sub.1 as f32,
                ],
                ..NONE
            };
            let n8 = n as u8;
            let from = [&other.luma, &was.luma, &field];
            self.draw(Pass::Lay { colour: false, n: n8 }, &[&out[0]], &from, None, lay((1, 1)), n == 0);
            if let (Some(theirs), Some(c), [b, r]) = (&other.chroma, &was.chroma, &out[1..]) {
                let p = lay((1 << read.lw, 1 << read.lh));
                self.draw(Pass::Lay { colour: true, n: n8 }, &[b, r], &[theirs, c, &field], None, p, n == 0);
            }
            self.give([other.luma, field].into_iter().chain(other.chroma));
            self.submit();
        }
        self.give(slopes.into_iter().flat_map(|(_, a, b)| [a, b]));
        out
    }

    /// The brightness, and it halved until it is some twenty pixels.
    fn pyramid(&mut self, luma: &wgpu::Texture) -> Vec<wgpu::Texture> {
        // (Its first level stands for the picture itself, which is not read again.)
        let mut all = vec![self.of.blank.clone()];
        let mut now = size(luma);
        loop {
            now = (now.0.div_ceil(2), now.1.div_ceil(2));
            let from = if all.len() == 1 { luma.clone() } else { all[all.len() - 1].clone() };
            let t = self.pass(Pass::Half, SHARE, now, &[&from], NONE);
            all.push(t);
            if now.0.min(now.1) <= 24 || all.len() > 12 {
                return all;
            }
        }
    }

    /// What of the differences noise explains (each of `laid` with its noise, the first `out` of them
    /// wanted), and how much noise the average of it leaves. They are judged as one: what moved in the
    /// brightness has moved in the colours.
    fn explained(
        &mut self,
        laid: Vec<(wgpu::Texture, Noise)>,
        out: usize,
        strength: &wgpu::Texture,
        near: usize,
        explained: (f32, f32),
    ) -> (Vec<wgpu::Texture>, wgpu::Texture) {
        let at = size(strength);
        let share = self.take(SHARE, at);
        let format = near_format(near);
        let (mut now, noises): (Vec<wgpu::Texture>, Vec<Noise>) = laid.into_iter().unzip();
        let mut sums: Vec<wgpu::Texture> = Vec::new();
        for j in 0..=TIME_OCTAVES {
            // (What is under the octaves is tested as well.)
            let rest = j == TIME_OCTAVES;
            let apart = 1 << j.min(TIME_OCTAVES - 1);
            let next: Vec<_> = if rest { Vec::new() } else { now.iter().map(|t| self.blurred(t, apart)).collect() };
            let mut energy: Option<wgpu::Texture> = None;
            for (i, noise) in noises.iter().enumerate() {
                let octaves = noise.octaves();
                let sd = if rest { octaves[TIME_OCTAVES - 1] * 0.6 } else { octaves[j] };
                // (Two frames' noise is in a difference.)
                let of_all = 0.5 / ((sd * sd).max(1e-12) * noises.len() as f32);
                let p = Params { a: [of_all, 0.0, 0.0, 0.0], i: [apart, i32::from(rest), i32::from(i > 0), 0], ..NONE };
                let from = [&now[i], next.get(i).unwrap_or(&now[i]), energy.as_ref().unwrap_or(&now[i])];
                let e = self.pass(Pass::Energy, format, at, &from, p);
                self.give(energy.replace(e));
            }
            let e = energy.expect("something is judged");
            let (lo, hi) = explained;
            let (lo, hi) = if rest { (lo * 1.3, hi * 1.5) } else { (lo, hi) };
            let p = Params { b: [lo, hi, 0.0, 0.0], i: [apart, i32::from(rest), i32::from(j > 0), 0], ..used(near) };
            for i in 0..out {
                let more = self.take(format, at);
                let t = [&now[i], next.get(i).unwrap_or(&now[i]), &e, strength, sums.get(i).unwrap_or(&now[i])];
                if (i, j) == (0, 0) {
                    self.draw(Pass::Explain { first: true }, &[&more, &share], &t, None, p, true);
                } else {
                    self.draw(Pass::Explain { first: false }, &[&more], &t, None, p, true);
                }
                if j == 0 {
                    sums.push(more);
                } else {
                    let old = std::mem::replace(&mut sums[i], more);
                    self.give([old]);
                }
            }
            let old = std::mem::replace(&mut now, next);
            self.give(old.into_iter().chain([e]));
            self.submit();
        }
        (sums, share)
    }
}

fn step(apart: i32) -> Params {
    Params { i: [apart, 0, 0, 0], ..NONE }
}

/// Which channels hold a neighbour, and one over the frames averaged.
fn used(near: usize) -> Params {
    Params {
        a: std::array::from_fn(|i| f32::from(u8::from(i < near))),
        c: [1.0 / (near as f32 + 1.0), 1.0 / near.max(1) as f32, 0.0, 0.0],
        ..NONE
    }
}

fn cells((w, h): Size) -> Size {
    (w.div_ceil(8), h.div_ceil(8))
}

/// The layout of what is written: Y'CbCr in a plane of brightness and one of both colours, alpha
/// beside them; R'G'B'A in one.
fn layout_made(read: &Read, from: &PixelLayout) -> PixelLayout {
    let c = |plane, channel| Component { plane, channel, shift: 0, depth: 16 };
    let p = |channels, log2_w, log2_h| PlaneLayout { bytes_per_sample: 2, channels, log2_w, log2_h };
    let alpha = read.slots[3].is_some();
    let (family, mut components, mut planes) = if read.rgb {
        (Family::Rgb, vec![c(0, 0), c(0, 1), c(0, 2)], vec![p(4, 0, 0)])
    } else if read.gray() {
        (Family::Gray, vec![c(0, 0)], vec![p(1, 0, 0)])
    } else {
        (Family::Yuv, vec![c(0, 0), c(1, 0), c(1, 1)], vec![p(1, 0, 0), p(2, read.lw, read.lh)])
    };
    if alpha {
        if read.rgb {
            components.push(c(0, 3));
        } else {
            components.push(c(planes.len() as u8, 0));
            planes.push(p(1, 0, 0));
        }
    }
    PixelLayout {
        family,
        bit_depth: 16,
        log2_chroma_w: read.lw,
        log2_chroma_h: read.lh,
        components,
        has_alpha: alpha,
        planes,
        ffmpeg_name: format!("{} (16 bits, noise reduced)", from.ffmpeg_name),
    }
}

const HEAD: &str = r#"
struct P { a: vec4<f32>, b: vec4<f32>, c: vec4<f32>, d: vec4<f32>, i: vec4<i32> }
@group(0) @binding(0) var<uniform> p: P;
@group(0) @binding(1) var t1: texture_2d<f32>;
@group(0) @binding(2) var t2: texture_2d<f32>;
@group(0) @binding(3) var t3: texture_2d<f32>;
@group(0) @binding(4) var t4: texture_2d<f32>;
@group(0) @binding(5) var t5: texture_2d<f32>;
@group(0) @binding(6) var near: sampler;
@vertex
fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let v = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    return vec4<f32>(v * 2.0 - 1.0, 0.0, 1.0);
}
// Past its edge a picture goes on as its mirror image.
fn inside(q: vec2<i32>, n: vec2<i32>) -> vec2<i32> {
    let m = abs(q);
    return clamp(select(m, 2 * n - vec2<i32>(2) - m, m >= n), vec2<i32>(0), n - vec2<i32>(1));
}
fn weight3(i: i32) -> f32 { return select(select(0.0625, 0.25, abs(i) == 1), 0.375, i == 0); }
fn three(v: vec3<f32>) -> f32 { return dot(v * v, vec3<f32>(0.25, 0.5, 0.25)); }
fn window(i: i32) -> f32 { return select(select(0.1, 0.24, abs(i) == 1), 0.32, i == 0); }
"#;

/// Reads component `slot` of the frame at a sample of its plane.
fn reader(name: &str, s: &Slot) -> String {
    let (pack, channels, channel) = (s.pack, s.channels, s.channel);
    let mask = (1u32 << s.depth) - 1;
    format!(
        "fn {name}(q: vec2<i32>) -> f32 {{ let t = textureLoad(f{}, vec2<i32>(q.x / {pack}, q.y), 0); return f32((t[(q.x % {pack}) * {channels} + {channel}] >> {}u) & {mask}u); }}\n",
        s.plane, s.shift
    )
}

/// The frame's own planes, and `luma(q)`, `rgb(q)` or `chroma(q)`, `alpha(q)` as the signal.
fn readers(r: &Read) -> String {
    let mut s = String::new();
    for i in 0..4 {
        s.push_str(&format!("@group(1) @binding({i}) var f{i}: texture_2d<u32>;\n"));
    }
    for (name, slot) in ["c0", "c1", "c2", "c3"].iter().zip(&r.slots) {
        if let Some(slot) = slot {
            s.push_str(&reader(name, slot));
        }
    }
    if r.rgb {
        s.push_str(
            r#"fn rgb(q: vec2<i32>) -> vec3<f32> { return (vec3<f32>(c0(q), c1(q), c2(q)) - vec3<f32>(p.a.x, p.b.y, p.a.z)) * vec3<f32>(p.a.y, p.b.z, p.a.w); }
fn luma(q: vec2<i32>) -> f32 { return dot(rgb(q), vec3<f32>(0.2126, 0.7152, 0.0722)); }
fn chroma(q: vec2<i32>) -> vec2<f32> { let v = rgb(q); let y = dot(v, vec3<f32>(0.2126, 0.7152, 0.0722)); return vec2<f32>((v.b - y) / 1.8556, (v.r - y) / 1.5748); }
"#,
        );
    } else {
        s.push_str("fn luma(q: vec2<i32>) -> f32 { return (c0(q) - p.a.x) * p.a.y; }\n");
        if r.slots[1].is_some() {
            s.push_str("fn chroma(q: vec2<i32>) -> vec2<f32> { return (vec2<f32>(c1(q), c2(q)) - vec2<f32>(p.a.z)) * p.a.w; }\n");
        }
    }
    s.push_str(if r.slots[3].is_some() {
        "fn alpha(q: vec2<i32>) -> f32 { return c3(q) * p.b.x; }\n"
    } else {
        "fn alpha(q: vec2<i32>) -> f32 { return 1.0; }\n"
    });
    s
}

/// A pass whose result is one value.
fn one(body: &str) -> String {
    format!(
        "@fragment\nfn fs(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {{\n    let at = vec2<i32>(pos.xy);\n{body}}}\n"
    )
}

/// A pass with two results.
fn two(body: &str) -> String {
    format!(
        "struct Two {{ @location(0) a: vec4<f32>, @location(1) b: vec4<f32> }}\n@fragment\nfn fs(@builtin(position) pos: vec4<f32>) -> Two {{\n    let at = vec2<i32>(pos.xy);\n    var out: Two;\n{body}    return out;\n}}\n"
    )
}

/// Bilinear of a field of vectors at a place in cells.
const FIELD_AT: &str = r#"
fn field_at(t: texture_2d<f32>, u: vec2<f32>) -> vec2<f32> {
    let n = vec2<i32>(textureDimensions(t)) - vec2<i32>(1);
    let i = floor(u);
    let f = u - i;
    let a = clamp(vec2<i32>(i), vec2<i32>(0), n);
    let b = clamp(vec2<i32>(i) + vec2<i32>(1), vec2<i32>(0), n);
    return mix(mix(textureLoad(t, a, 0).xy, textureLoad(t, vec2<i32>(b.x, a.y), 0).xy, f.x),
        mix(textureLoad(t, vec2<i32>(a.x, b.y), 0).xy, textureLoad(t, b, 0).xy, f.x), f.y);
}
"#;

/// Five taps along the pass's axis.
fn taps(up: bool, body: &str) -> String {
    let axis = if up { "vec2<i32>(0, 1)" } else { "vec2<i32>(1, 0)" };
    format!(
        "    let n = vec2<i32>(textureDimensions(t1));\n    var sum = vec4<f32>(0.0);\n    for (var k = -2; k <= 2; k = k + 1) {{\n        let q = inside(at + {axis} * (k * p.i.x), n);\n        sum = sum + {body};\n    }}\n"
    )
}

pub(crate) fn shader(pass: Pass) -> String {
    let mut s = String::from(HEAD);
    let body = match pass {
        Pass::Luma(r) => {
            s.push_str(&readers(&r));
            one("    return vec4<f32>(luma(at), 0.0, 0.0, 1.0);\n")
        }
        Pass::Chroma(r) => {
            s.push_str(&readers(&r));
            one("    return vec4<f32>(chroma(at), 0.0, 1.0);\n")
        }
        Pass::Blur(up) => one(&(taps(up, "textureLoad(t1, q, 0) * weight3(k)") + "    return sum;\n")),
        Pass::Strength => one(&(taps(true, "textureLoad(t1, q, 0) * weight3(k)")
            + r#"    let y = sum.r;
    var s = mix(p.a.x, p.a.y, clamp((y - p.c.x) / (p.c.y - p.c.x), 0.0, 1.0));
    s = mix(s, p.a.z, clamp((y - p.c.y) / (p.c.z - p.c.y), 0.0, 1.0));
    s = mix(s, p.a.w, clamp((y - p.c.z) / (p.c.w - p.c.z), 0.0, 1.0));
    s = mix(s, p.b.x, clamp((y - p.c.w) / (p.b.y - p.c.w), 0.0, 1.0));
    return vec4<f32>(s, 0.0, 0.0, 1.0);
"#)),
        Pass::Down => one(r#"    let n = vec2<i32>(textureDimensions(t1)) - vec2<i32>(1);
    var sum = vec4<f32>(0.0);
    for (var y = 0; y < 2; y = y + 1) {
        for (var x = 0; x < 2; x = x + 1) {
            // (Across, 4:1:1 has four to a sample: its middle two.)
            let q = at * p.i.xy + min(vec2<i32>(x, y) + max(p.i.xy / 4, vec2<i32>(0)), p.i.xy - vec2<i32>(1));
            sum = sum + textureLoad(t1, min(q, n), 0);
        }
    }
    return sum * 0.25;
"#),
        Pass::Energy => one(&(taps(false, "square(q) * window(k)")
            + "    if (p.i.z == 1) { sum = sum + textureLoad(t3, at, 0); }\n    return min(sum, vec4<f32>(30000.0));\n")),
        Pass::Shrink => one(&(taps(true, "textureLoad(t3, q, 0) * window(k)")
            + r#"    let share = textureLoad(t4, at, 0).r;
    let now = textureLoad(t1, at, 0);
    let next = textureLoad(t2, at, 0);
    var v = (now - next) * max(vec4<f32>(1.0) - vec4<f32>(share * share) / max(sum, vec4<f32>(1e-6)), vec4<f32>(0.0));
    if (p.i.y == 1) { v = v + textureLoad(t5, at, 0); }
    if (p.i.z == 1) { v = v + next; }
    return v;
"#)),
        Pass::Alike { colour } => two(&alike(colour)),
        Pass::Half => one(r#"    let n = vec2<i32>(textureDimensions(t1));
    var sum = 0.0;
    for (var y = 0; y < 4; y = y + 1) {
        let wy = select(0.125, 0.375, y == 1 || y == 2);
        for (var x = 0; x < 4; x = x + 1) {
            let wx = select(0.125, 0.375, x == 1 || x == 2);
            sum = sum + textureLoad(t1, inside(2 * at + vec2<i32>(x - 1, y - 1), n), 0).r * (wx * wy);
        }
    }
    return vec4<f32>(sum, 0.0, 0.0, 1.0);
"#),
        Pass::Slope => one(r#"    let n = vec2<i32>(textureDimensions(t1));
    let x = textureLoad(t1, inside(at + vec2<i32>(1, 0), n), 0).r - textureLoad(t1, inside(at - vec2<i32>(1, 0), n), 0).r;
    let y = textureLoad(t1, inside(at + vec2<i32>(0, 1), n), 0).r - textureLoad(t1, inside(at - vec2<i32>(0, 1), n), 0).r;
    return vec4<f32>(textureLoad(t1, at, 0).r, 0.5 * x, 0.5 * y, 1.0);
"#),
        Pass::Square => one(&format!(
            "    let n = vec2<i32>(textureDimensions(t1));\n    var sum = vec3<f32>(0.0);\n{}        let v = textureLoad(t1, inside(at * 8 + vec2<i32>(x - 4, y - 4), n), 0).yz;\n        sum = sum + vec3<f32>(v.x * v.x, v.x * v.y, v.y * v.y) * w;\n    }} }}\n    return vec4<f32>(sum.x + p.a.x, sum.y, sum.z + p.a.x, 1.0);\n",
            CELL
        )),
        Pass::Step => {
            s.push_str(FIELD_AT);
            one(&format!(
                r#"    let n = vec2<i32>(textureDimensions(t1));
    var v = vec2<f32>(0.0);
    if (p.i.x == 1) {{ v = 2.0 * field_at(t4, (vec2<f32>(at) + vec2<f32>(0.5)) * 0.5 - vec2<f32>(0.5)); }}
    if (p.i.x == 2) {{ v = textureLoad(t4, at, 0).xy; }}
    let size = vec2<f32>(textureDimensions(t2));
    var b = vec2<f32>(0.0);
{CELL}        let q = inside(at * 8 + vec2<i32>(x - 4, y - 4), n);
        let m = textureLoad(t1, q, 0);
        let u = vec2<f32>(q) + v;
        let i = floor(u);
        let f = u - i;
        // Four pixels at once: (0,1), (1,1), (1,0), (0,0).
        let g = textureGather(0, t2, near, (i + vec2<f32>(1.0)) / size);
        let o = mix(mix(g.w, g.z, f.x), mix(g.x, g.y, f.x), f.y);
        b = b + m.yz * ((m.x - o) * w);
    }} }}
    let m = textureLoad(t3, at, 0).xyz;
    let d = vec2<f32>(m.z * b.x - m.y * b.y, m.x * b.y - m.y * b.x) / (m.x * m.z - m.y * m.y);
    // (No more than a pixel of this size at a time.)
    return vec4<f32>(v + d / max(length(d), 1.0), 0.0, 1.0);
"#
            ))
        }
        Pass::Middle => {
            s.push_str("fn lo(a: vec2<f32>, b: vec2<f32>) -> vec2<f32> { return min(a, b); }\nfn hi(a: vec2<f32>, b: vec2<f32>) -> vec2<f32> { return max(a, b); }\n");
            one(&middle())
        }
        Pass::Lay { colour, .. } => {
            s.push_str(FIELD_AT);
            let lay = r#"    let n = vec2<i32>(textureDimensions(t1));
    let u = vec2<f32>(at) + field_at(t3, (vec2<f32>(at) + vec2<f32>(0.5)) * p.a.xy - vec2<f32>(0.5)) * p.a.zw;
    let i = floor(u);
    let f = u - i;
    // Catmull and Rom's cubic.
    let w0 = ((-0.5 * f + 1.0) * f - 0.5) * f;
    let w1 = (1.5 * f - 2.5) * f * f + 1.0;
    let w2 = ((-1.5 * f + 2.0) * f + 0.5) * f;
    let w3 = (0.5 * f - 0.5) * f * f;
    var sum = vec4<f32>(0.0);
    for (var y = 0; y < 4; y = y + 1) {
        let wy = select(select(select(w3.y, w2.y, y == 2), w1.y, y == 1), w0.y, y == 0);
        for (var x = 0; x < 4; x = x + 1) {
            let wx = select(select(select(w3.x, w2.x, x == 2), w1.x, x == 1), w0.x, x == 0);
            sum = sum + textureLoad(t1, inside(vec2<i32>(i) + vec2<i32>(x - 1, y - 1), n), 0) * (wx * wy);
        }
    }
    let d = sum - textureLoad(t2, at, 0);
"#;
            if colour {
                two(&format!("{lay}    out.a = vec4<f32>(d.x);\n    out.b = vec4<f32>(d.y);\n"))
            } else {
                one(&format!("{lay}    return vec4<f32>(d.x);\n"))
            }
        }
        Pass::Explain { first } => {
            let explain = taps(true, "textureLoad(t3, q, 0) * window(k)")
                + r#"    let s = textureLoad(t4, at, 0).r;
    let much = sum / (s * s);
    let w = clamp((vec4<f32>(p.b.y) - much) / (p.b.y - p.b.x), vec4<f32>(0.0), vec4<f32>(1.0)) * p.a;
    var v = textureLoad(t1, at, 0);
    if (p.i.y == 0) { v = v - textureLoad(t2, at, 0); }
    v = v * w;
    if (p.i.z == 1) { v = v + textureLoad(t5, at, 0); }
"#;
            if first {
                // The noise that is left: that of an average with these weights, of frames as unlike one
                // another as they are seen to be (a codec repeats a still place, noise and all).
                two(&format!(
                    "{explain}    out.a = v;\n    let all = p.c.x * dot(w, vec4<f32>(1.0));\n    let alone = (1.0 - all) * (1.0 - all) + p.c.x * p.c.x * dot(w, w);\n    let same = clamp((p.c.y * dot(clamp(vec4<f32>(1.0) - much, vec4<f32>(0.0), vec4<f32>(1.0)), p.a) - 0.25) / 0.75, 0.0, 1.0);\n    out.b = vec4<f32>(sqrt(mix(alone, 1.0, same)), 0.0, 0.0, 1.0);\n"
                ))
            } else {
                one(&format!("{explain}    return v;\n"))
            }
        }
        Pass::Merge { colour: false } => one(
            "    return vec4<f32>(textureLoad(t1, at, 0).r + dot(textureLoad(t2, at, 0), p.a) * p.c.x, 0.0, 0.0, 1.0);\n",
        ),
        Pass::Merge { colour: true } => one(
            "    let more = vec2<f32>(dot(textureLoad(t2, at, 0), p.a), dot(textureLoad(t3, at, 0), p.a)) * p.c.x;\n    return vec4<f32>(textureLoad(t1, at, 0).rg + more, 0.0, 1.0);\n",
        ),
        Pass::Write(r, plane, show) => {
            s.push_str(&readers(&r));
            write(plane, show)
        }
    };
    if pass == Pass::Energy {
        s.push_str(
            "fn square(q: vec2<i32>) -> vec4<f32> { var d = textureLoad(t1, q, 0); if (p.i.y == 0) { d = d - textureLoad(t2, q, 0); } return d * d * p.a.x; }\n",
        );
    }
    s.push_str(&body);
    s
}

/// The pixels of a cell's window, sixteen each way about its middle, with their weights.
const CELL: &str = r#"    for (var y = 0; y < 16; y = y + 1) { for (var x = 0; x < 16; x = x + 1) {
        let r = (vec2<f32>(f32(x), f32(y)) - vec2<f32>(7.5)) / 8.5;
        let w = (1.0 - r.x * r.x) * (1.0 - r.y * r.y);
"#;

/// The middle one of 3 x 3 vectors, in each part (Paeth's exchanges).
fn middle() -> String {
    let mut s = String::from("    let n = vec2<i32>(textureDimensions(t1)) - vec2<i32>(1);\n");
    for i in 0..9 {
        let (x, y) = (i % 3 - 1, i / 3 - 1);
        s.push_str(&format!(
            "    let a{i} = textureLoad(t1, clamp(at + vec2<i32>({x}, {y}), vec2<i32>(0), n), 0).xy;\n"
        ));
    }
    let mut now: Vec<String> = (0..9).map(|i| format!("a{i}")).collect();
    let pairs = [
        (1, 2),
        (4, 5),
        (7, 8),
        (0, 1),
        (3, 4),
        (6, 7),
        (1, 2),
        (4, 5),
        (7, 8),
        (0, 3),
        (5, 8),
        (4, 7),
        (3, 6),
        (1, 4),
        (2, 5),
        (4, 7),
        (4, 2),
        (6, 4),
        (4, 2),
    ];
    for (k, (i, j)) in pairs.into_iter().enumerate() {
        s.push_str(&format!("    let l{k} = lo({0}, {1}); let h{k} = hi({0}, {1});\n", now[i], now[j]));
        now[i] = format!("l{k}");
        now[j] = format!("h{k}");
    }
    s.push_str(&format!("    return vec4<f32>({}, 0.0, 1.0);\n", now[4]));
    s
}

/// The average of the 5 x 5 places round a pixel whose own 3 x 3 look like its (all written out:
/// no loop, no array). The pixel itself counts half.
fn alike(colour: bool) -> String {
    let mut s = String::from(
        "    let n = vec2<f32>(textureDimensions(t1));\n    var g = textureLoad(t2, at, 0).r;\n    if (p.i.x == 1) { g = g * textureLoad(t3, at, 0).r; }\n",
    );
    // Two by two pixels at once: 8 x 8, from three before the pixel to four after it.
    let kinds: &[(&str, &str, u32)] =
        if colour { &[("b", "t1", 0), ("r", "t1", 1), ("y", "t4", 0)] } else { &[("y", "t1", 0)] };
    for (name, texture, channel) in kinds {
        for j in 0..4 {
            for i in 0..4 {
                s.push_str(&format!(
                    "    let {name}g{i}{j} = textureGather({channel}, {texture}, near, (vec2<f32>(at) + vec2<f32>({:?}, {:?})) / n);\n",
                    2.0 * f64::from(i) - 2.0,
                    2.0 * f64::from(j) - 2.0
                ));
            }
        }
    }
    // The pixel at (x, y) from the middle one.
    let at = |name: &str, x: i32, y: i32| {
        let (x, y) = (x + 3, y + 3);
        let part = match (x % 2, y % 2) {
            (0, 0) => 'w',
            (1, 0) => 'z',
            (0, _) => 'x',
            _ => 'y',
        };
        format!("{name}g{}{}.{part}", x / 2, y / 2)
    };
    s.push_str(if colour {
        "    let kc = 1.0 / (6.0 * p.a.x * p.a.x * g * g);\n    let ky = 1.0 / (6.0 * p.a.y * p.a.y * g * g);\n    var sum = 0.5 * vec2<f32>(bg11.y, rg11.y);\n"
    } else {
        "    let ky = 1.0 / (2.0 * p.a.x * p.a.x * g * g);\n    var sum = 0.5 * yg11.y;\n"
    });
    s.push_str("    var all = 0.5;\n    var squares = 0.25;\n    var d = 0.0;\n    var w = 0.0;\n");
    // The three rows of a place's difference: the same ones serve places beside each other, but not
    // in a pixel's own program; they are simply written out.
    for dy in -2..=2i32 {
        for dx in -2..=2i32 {
            if (dx, dy) == (0, 0) {
                continue;
            }
            let row = |name: &str, y: i32| {
                let one = |x: i32| format!("{} - {}", at(name, x, y), at(name, x + dx, y + dy));
                format!("vec3<f32>({}, {}, {})", one(-1), one(0), one(1))
            };
            let square = |name: &str| {
                let rows = [-1, 0, 1].map(|y| format!("three({})", row(name, y)));
                format!("0.25 * {} + 0.5 * {} + 0.25 * {}", rows[0], rows[1], rows[2])
            };
            if colour {
                s.push_str(&format!("    d = kc * ({} + {}) + ky * ({});\n", square("b"), square("r"), square("y")));
            } else {
                s.push_str(&format!("    d = ky * ({});\n", square("y")));
            }
            let value =
                if colour { format!("vec2<f32>({}, {})", at("b", dx, dy), at("r", dx, dy)) } else { at("y", dx, dy) };
            s.push_str(&format!(
                "    w = exp(-max(d - 1.0, 0.0));\n    sum = sum + w * {value};\n    all = all + w;\n    squares = squares + w * w;\n"
            ));
        }
    }
    s.push_str(if colour {
        "    out.a = vec4<f32>(sum / all, 0.0, 1.0);\n"
    } else {
        "    out.a = vec4<f32>(sum / all, 0.0, 0.0, 1.0);\n"
    });
    s.push_str("    out.b = vec4<f32>(g * sqrt(squares) / all, 0.0, 0.0, 1.0);\n");
    s
}

/// The new samples: what was there with what changed.
fn write(plane: Plane, show: Show) -> String {
    let removed = show == Show::Removed;
    let mut s = String::from(
        "fn code(v: f32) -> u32 { return u32(clamp(round(v), 0.0, 65535.0)); }\nfn new_luma(at: vec2<i32>) -> f32 { return select(0.0, textureLoad(t2, at, 0).r - textureLoad(t1, at, 0).r, p.i.x == 1); }\nfn new_chroma(at: vec2<i32>) -> vec2<f32> { return select(vec2<f32>(0.0), textureLoad(t4, at, 0).rg - textureLoad(t3, at, 0).rg, p.i.y == 1); }\n",
    );
    let value = |was: &str, now: &str, middle: &str| match removed {
        true => format!("{middle} - p.d.x * {now}"),
        false => format!("{was} + {now}"),
    };
    let alpha = if removed { "1.0" } else { "alpha(at)" };
    let body = match plane {
        Plane::Luma => {
            format!(
                "    return vec4<u32>(code(({}) * p.c.y + p.c.x), 0u, 0u, 0u);\n",
                value("luma(at)", "new_luma(at)", "0.5")
            )
        }
        Plane::Chroma => format!(
            "    let v = ({}) * p.c.w + vec2<f32>(p.c.z);\n    return vec4<u32>(code(v.x), code(v.y), 0u, 0u);\n",
            value("chroma(at)", "new_chroma(at)", "vec2<f32>(0.0)")
        ),
        Plane::Alpha => format!("    return vec4<u32>(code({alpha} * 65535.0), 0u, 0u, 0u);\n"),
        Plane::Rgb => format!(
            "    let y = new_luma(at);\n    let c = new_chroma(at);\n    let red = y + 1.5748 * c.y;\n    let blue = y + 1.8556 * c.x;\n    let more = vec3<f32>(red, (y - 0.2126 * red - 0.0722 * blue) / 0.7152, blue);\n    let a = {alpha};\n    let made = {};\n    let v = select(made, min(made, vec3<f32>(a)), p.i.z == 1 && a < 1.0) * p.c.y + vec3<f32>(p.c.x);\n    return vec4<u32>(code(v.r), code(v.g), code(v.b), code(a * 65535.0));\n",
            value("rgb(at)", "more", "vec3<f32>(0.5)")
        ),
    };
    s.push_str(&format!(
        "@fragment\nfn fs(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<u32> {{\n    let at = vec2<i32>(pos.xy);\n{body}}}\n"
    ));
    s
}
