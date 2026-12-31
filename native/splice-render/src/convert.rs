//! One frame converted to linear-light `Rgba16Float` at its own size: the compositor with a
//! single layer at 1:1. Tests, headless rendering and tools use it; playback composites layers
//! into the monitor's size directly ([`crate::Compositor`]).

use std::time::Instant;

use serde::Serialize;
use splice_media::{ColorInfo, PixelLayout, VideoFrame};

use crate::composite::{Affine, Blend, ComposeSettings, Compositor, Layer, OutputMode};
use crate::upload::{GpuFrame, Uploader};
use crate::{Error, Gpu, Result};

/// The largest frame accepted, in pixels: 8192 × 4352 (DCI 8K and UHD-2 8K fit). A
/// 16384 × 16384 source (2 GiB of float target at its own size) is refused with
/// [`Error::TooLarge`] before anything is allocated. Each side must also fit the device's
/// `max_texture_dimension_2d`.
pub const MAX_PIXELS: u64 = 8192 * 4352;

/// How the transfer function is undone.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub enum Linearize {
    /// Scene-referred: the inverse of the camera curve (BT.709 OETF⁻¹ for SDR, the HLG OETF⁻¹
    /// for HLG). PQ is display light by definition and gives cd/m² ÷ `ref_white`.
    #[default]
    Scene,
    /// Display-referred: what a reference display emits, 1.0 = `ref_white` cd/m². SDR uses the
    /// BT.1886 EOTF (γ 2.4, black 0); HLG adds the BT.2100 OOTF for `hlg_peak` cd/m².
    Display,
}

/// Which converted image to read back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Output {
    /// Linear light.
    Linear,
    /// The R'G'B' signal (after the matrix and range, before the transfer function).
    Signal,
}

#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct ConvertTimings {
    /// CPU time to hand the planes to the GPU (the copy into the staging ring and the submit).
    pub upload_ms: f64,
    /// From the submit to the GPU finishing the upload and conversion.
    pub gpu_ms: f64,
    /// Bytes uploaded.
    pub bytes: usize,
}

/// Conversion settings beyond what the frame says about itself.
#[derive(Clone, Copy, Debug)]
pub struct ConvertSettings {
    pub linearize: Linearize,
    /// cd/m² that maps to 1.0 for display-referred and PQ output.
    pub ref_white: f32,
    /// HLG display peak for the OOTF, cd/m².
    pub hlg_peak: f32,
    /// Also store the R'G'B'A signal image (for [`Output::Signal`] read-back). Off for playback.
    pub write_signal: bool,
}

impl Default for ConvertSettings {
    fn default() -> Self {
        ConvertSettings { linearize: Linearize::Scene, ref_white: 100.0, hlg_peak: 1000.0, write_signal: true }
    }
}

/// Refuses frames the device cannot hold or that would need an unreasonable allocation.
pub(crate) fn check_size(gpu: &Gpu, w: u32, h: u32) -> Result<()> {
    let max_side = gpu.device.limits().max_texture_dimension_2d;
    if w == 0 || h == 0 {
        return Err(Error::Unsupported(format!("empty {w}×{h} frame")));
    }
    if w > max_side || h > max_side {
        return Err(Error::TooLarge(format!("{w}×{h}: the GPU's largest texture side is {max_side}")));
    }
    if w as u64 * h as u64 > MAX_PIXELS {
        return Err(Error::TooLarge(format!("{w}×{h}: more than {MAX_PIXELS} pixels")));
    }
    Ok(())
}

struct Targets {
    size: (u32, u32),
    linear: wgpu::Texture,
    /// Only allocated when the signal image is kept ([`ConvertSettings::write_signal`]).
    signal: Option<wgpu::Texture>,
}

/// Converts decoded frames on the GPU through the compositor (one layer, 1:1, no blending).
/// Keeps its targets between frames of the same size.
pub struct Converter {
    uploader: Uploader,
    compositor: Compositor,
    targets: Option<Targets>,
    /// The frame last converted (its plane textures).
    current: Option<GpuFrame>,
    pub settings: ConvertSettings,
}

impl Converter {
    pub fn new(gpu: &Gpu) -> Converter {
        Converter {
            uploader: Uploader::new(),
            compositor: Compositor::new(gpu),
            targets: None,
            current: None,
            settings: Default::default(),
        }
    }

    /// The linear-light output of the last conversion (`Rgba16Float`, straight alpha).
    pub fn linear(&self) -> Option<&wgpu::Texture> {
        self.targets.as_ref().map(|t| &t.linear)
    }

    pub fn signal(&self) -> Option<&wgpu::Texture> {
        self.targets.as_ref().and_then(|t| t.signal.as_ref())
    }

    /// The plane textures of the last frame converted.
    pub fn current(&self) -> Option<&GpuFrame> {
        self.current.as_ref()
    }

    fn ensure_targets(&mut self, gpu: &Gpu, w: u32, h: u32) -> Result<()> {
        let want_signal = self.settings.write_signal;
        if self.targets.as_ref().is_some_and(|t| t.size == (w, h) && t.signal.is_some() == want_signal) {
            return Ok(());
        }
        // Release the old targets before allocating new ones.
        self.targets = None;
        let linear = Compositor::target(gpu, w, h)?;
        let signal = if want_signal { Some(Compositor::target(gpu, w, h)?) } else { None };
        self.targets = Some(Targets { size: (w, h), linear, signal });
        Ok(())
    }

    /// Uploads a frame's planes and converts it. Waits for the GPU when `wait` is set (for
    /// timing); otherwise returns after submitting.
    ///
    /// Frames larger than the device allows or than [`MAX_PIXELS`] are refused, and any wgpu
    /// validation or out-of-memory error during the upload and draw comes back as
    /// [`Error::Device`] instead of reaching wgpu's default (panicking) handler.
    pub fn convert(&mut self, gpu: &Gpu, frame: &VideoFrame, wait: bool) -> Result<ConvertTimings> {
        check_size(gpu, frame.width, frame.height)?;
        let started = Instant::now();
        let uploaded = self.uploader.upload(gpu, frame)?;
        let upload_ms = started.elapsed().as_secs_f64() * 1e3;
        let submitted = Instant::now();
        self.draw(gpu, &uploaded)?;
        let bytes = uploaded.bytes;
        self.current = Some(uploaded);
        if wait {
            gpu.wait();
        }
        Ok(ConvertTimings { upload_ms, gpu_ms: submitted.elapsed().as_secs_f64() * 1e3, bytes })
    }

    fn draw(&mut self, gpu: &Gpu, frame: &GpuFrame) -> Result<wgpu::SubmissionIndex> {
        self.ensure_targets(gpu, frame.width, frame.height)?;
        let targets = self.targets.as_ref().ok_or(Error::Unsupported("no targets".into()))?;
        let layer = Layer { blend: Blend::Replace, ..Layer::new(frame, Affine::IDENTITY) };
        let base = ComposeSettings {
            linearize: self.settings.linearize,
            ref_white: self.settings.ref_white,
            hlg_peak: self.settings.hlg_peak,
            background: [0.0; 4],
            output: OutputMode::Linear,
            // One frame on its own, read back as it is: no change of primaries.
            target_primaries: frame.color.primaries,
            blend_space: crate::BlendSpace::Linear,
            tone_map: None,
            signal: crate::SignalCurve::Sdr,
        };
        self.compositor.settings = base;
        let mut last = self.compositor.compose(gpu, &targets.linear, std::slice::from_ref(&layer))?;
        if let Some(signal) = &targets.signal {
            self.compositor.settings = ComposeSettings { output: OutputMode::Signal, ..base };
            last = self.compositor.compose(gpu, signal, std::slice::from_ref(&layer))?;
        }
        Ok(last)
    }

    /// Converts already-uploaded plane textures (e.g. imported DMA-BUF planes) for a frame
    /// with this layout and colour. Returns the submission that reads them.
    pub fn convert_textures(
        &mut self,
        gpu: &Gpu,
        planes: &[&wgpu::Texture],
        layout: &PixelLayout,
        color: &ColorInfo,
        width: u32,
        height: u32,
    ) -> Result<wgpu::SubmissionIndex> {
        let textures = planes.iter().map(|t| (*t).clone()).collect();
        let frame = GpuFrame::from_textures(gpu, textures, layout.clone(), *color, width, height, 0, None)?;
        let submission = self.draw(gpu, &frame)?;
        self.current = Some(frame);
        Ok(submission)
    }

    /// Converts a frame already on the GPU (a developed RAW frame). Returns the submission
    /// that reads it.
    pub fn convert_gpu_frame(&mut self, gpu: &Gpu, frame: &GpuFrame) -> Result<wgpu::SubmissionIndex> {
        self.draw(gpu, frame)
    }

    /// Reads an output back as RGBA f32 (row-major, no padding). Waits for the GPU.
    pub fn read_back(&self, gpu: &Gpu, which: Output) -> Result<(u32, u32, Vec<f32>)> {
        let t = self.targets.as_ref().ok_or(Error::Unsupported("nothing converted".into()))?;
        let tex = match which {
            Output::Linear => &t.linear,
            Output::Signal => t.signal.as_ref().ok_or(Error::Unsupported("the signal image is not kept".into()))?,
        };
        read_texture(gpu, tex)
    }
}

/// Reads an `Rgba16Float` texture (a composite target) back as RGBA f32, row-major, no
/// padding. Waits for the GPU.
pub fn read_texture(gpu: &Gpu, tex: &wgpu::Texture) -> Result<(u32, u32, Vec<f32>)> {
    if tex.format() != wgpu::TextureFormat::Rgba16Float {
        return Err(Error::Unsupported(format!("read-back of {:?}", tex.format())));
    }
    let (w, h) = (tex.width(), tex.height());
    let row = (w as u64 * 8).div_ceil(256) * 256;
    gpu.check_buffer(row * h as u64, "reading this picture back")?;
    let buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("readback"),
        size: row * h as u64,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    encoder.copy_texture_to_buffer(
        tex.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row as u32), rows_per_image: Some(h) },
        },
        wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
    );
    gpu.submit([encoder.finish()]);
    let slice = buffer.slice(..);
    let (tx, rx) = std::sync::mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |r| {
        let _ = tx.send(r);
    });
    gpu.wait();
    rx.recv().map_err(|e| Error::Map(e.to_string()))?.map_err(|e| Error::Map(e.to_string()))?;
    let data = slice.get_mapped_range().map_err(|e| Error::Map(format!("{e:?}")))?;
    let mut out = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h as usize {
        let line = &data[y * row as usize..y * row as usize + w as usize * 8];
        out.extend(line.as_chunks::<2>().0.iter().map(|b| half::f16::from_le_bytes(*b).to_f32()));
    }
    drop(data);
    buffer.unmap();
    Ok((w, h, out))
}

/// Error scopes of every kind around a block of GPU calls, so their errors come back as `Err`
/// instead of reaching the device's uncaptured-error handler.
pub(crate) struct Scopes {
    validation: wgpu::ErrorScopeGuard,
    /// What a driver's shader compiler refuses, among others.
    internal: wgpu::ErrorScopeGuard,
    oom: wgpu::ErrorScopeGuard,
}

impl Scopes {
    pub(crate) fn push(gpu: &Gpu) -> Scopes {
        Scopes::on(&gpu.device)
    }

    /// (A thread has scopes of its own.)
    pub(crate) fn on(device: &wgpu::Device) -> Scopes {
        let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let internal = device.push_error_scope(wgpu::ErrorFilter::Internal);
        let oom = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        Scopes { validation, internal, oom }
    }

    /// Pops the scopes (innermost first) and reports one error: a cause before the validation
    /// error that only follows from it (the use of a pipeline that could not be made).
    pub(crate) fn pop(self) -> Result<()> {
        let oom = pollster::block_on(self.oom.pop());
        let internal = pollster::block_on(self.internal.pop());
        let validation = pollster::block_on(self.validation.pop());
        match oom.or(internal).or(validation) {
            Some(e) => Err(Error::Device(e.to_string())),
            None => Ok(()),
        }
    }
}
