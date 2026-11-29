//! Upload of decoded planes and their conversion to linear-light `Rgba16Float`.

use std::time::Instant;

use serde::Serialize;
use splice_media::{ColorInfo, Family, Matrix, PixelLayout, Range, Transfer, VideoFrame};

use crate::{Error, Gpu, Result};

/// The largest frame the converter accepts, in pixels: 8192 × 4352 (DCI 8K and UHD-2 8K fit).
/// The linear-light target alone is 8 bytes per pixel (285 MiB at this size), and the signal
/// target doubles that when it is kept, so a 16384 × 16384 source (two 2 GiB targets) is
/// refused with [`Error::TooLarge`] before anything is allocated. Each side must also fit the
/// device's `max_texture_dimension_2d`.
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
    /// CPU time to hand the planes to the GPU (write_texture).
    pub upload_ms: f64,
    /// From the submit to the GPU finishing the upload and conversion.
    pub gpu_ms: f64,
    /// Bytes uploaded.
    pub bytes: usize,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, bytemuck::Pod, bytemuck::Zeroable)]
struct Params {
    size: [u32; 2],
    family: u32,
    has_alpha: u32,
    comp_plane: [u32; 4],
    comp_channel: [u32; 4],
    comp_shift: [u32; 4],
    comp_mask: [u32; 4],
    plane_log2_w: [u32; 4],
    plane_log2_h: [u32; 4],
    offset: [f32; 4],
    scale: [f32; 4],
    m_r: [f32; 4],
    m_g: [f32; 4],
    m_b: [f32; 4],
    chroma_siting: [f32; 2],
    transfer: u32,
    mode: u32,
    hlg_lw: f32,
    ref_white: f32,
    write_signal: u32,
    _pad: f32,
    plane_size: [[i32; 4]; 4],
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

fn transfer_code(t: Transfer) -> u32 {
    match t {
        Transfer::Bt709 => 0,
        Transfer::Gamma22 => 1,
        Transfer::Gamma28 => 2,
        Transfer::Smpte240m => 3,
        Transfer::Linear => 4,
        Transfer::Srgb => 5,
        Transfer::Pq => 6,
        Transfer::Hlg => 7,
        Transfer::Log100 => 8,
        Transfer::Log316 => 9,
        Transfer::Smpte428 => 10,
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

/// The per-frame shader parameters: where each component lives and how to normalise it.
fn params(layout: &PixelLayout, color: &ColorInfo, w: u32, h: u32, settings: &ConvertSettings) -> Result<Params> {
    // Y'CbCr-layout samples tagged with the identity matrix (H.273 0, "GBR") are R'G'B' stored
    // in the Y, Cb and Cr planes as G, B and R (H.264/HEVC 4:4:4 RGB coding): read them as RGB.
    let gbr = layout.family == Family::Yuv && color.matrix == Matrix::Rgb;
    if gbr && (layout.log2_chroma_w != 0 || layout.log2_chroma_h != 0) {
        return Err(Error::Unsupported(format!("identity (RGB) matrix on subsampled {}", layout.ffmpeg_name)));
    }
    let as_rgb = layout.family == Family::Rgb || gbr;
    let family = match layout.family {
        _ if as_rgb => 1,
        Family::Yuv => 0,
        Family::Rgb => 1,
        Family::Gray => 2,
    };
    let mut p = Params {
        size: [w, h],
        family,
        has_alpha: layout.has_alpha as u32,
        transfer: transfer_code(color.transfer),
        mode: matches!(settings.linearize, Linearize::Display) as u32,
        hlg_lw: settings.hlg_peak,
        ref_white: settings.ref_white,
        ..Default::default()
    };
    if layout.planes.len() > 4 || layout.components.len() > 4 {
        return Err(Error::Unsupported(format!("{} planes", layout.planes.len())));
    }
    for (i, pl) in layout.planes.iter().enumerate() {
        p.plane_log2_w[i] = pl.log2_w as u32;
        p.plane_log2_h[i] = pl.log2_h as u32;
        p.plane_size[i] = [w.div_ceil(1 << pl.log2_w) as i32, h.div_ceil(1 << pl.log2_h) as i32, 0, 0];
    }
    p.write_signal = settings.write_signal as u32;
    // Gray+alpha formats put alpha second; move it to the alpha slot.
    let mut comps = layout.components.clone();
    if layout.family == Family::Gray && layout.has_alpha && comps.len() == 2 {
        let a = comps.pop().unwrap_or(comps[0]);
        comps.extend([comps[0], comps[0], a]);
    }
    if gbr {
        // (Y, Cb, Cr) = (G, B, R): reorder to R, G, B.
        comps.swap(0, 2); // Cr, Cb, Y
        comps.swap(1, 2); // Cr, Y, Cb
    }
    for (i, c) in comps.iter().enumerate() {
        p.comp_plane[i] = c.plane as u32;
        p.comp_channel[i] = c.channel as u32;
        p.comp_shift[i] = c.shift as u32;
        p.comp_mask[i] = ((1u64 << c.depth) - 1) as u32;
        let d = c.depth as i32;
        let max = ((1u64 << d) - 1) as f64;
        let k = 2f64.powi(d - 8);
        let chroma = !as_rgb && layout.family == Family::Yuv && (i == 1 || i == 2);
        let alpha = i == 3;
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
    if layout.family == Family::Yuv && !gbr {
        let (kr, kb) = match color.matrix.coefficients() {
            Some(k) => k,
            None => return Err(Error::Unsupported(format!("{:?} matrix", color.matrix))),
        };
        let kg = 1.0 - kr - kb;
        // R' = Y' + 2(1-Kr) Cr;  B' = Y' + 2(1-Kb) Cb;  G' = (Y' - Kr R' - Kb B') / Kg.
        let rv = 2.0 * (1.0 - kr);
        let bu = 2.0 * (1.0 - kb);
        p.m_r = [1.0, 0.0, rv as f32, 0.0];
        p.m_b = [1.0, bu as f32, 0.0, 0.0];
        p.m_g = [1.0, (-kb * bu / kg) as f32, (-kr * rv / kg) as f32, 0.0];
    }
    let (sx, sy) = color.chroma_location.offsets();
    p.chroma_siting = [sx, sy];
    Ok(p)
}

fn plane_format(bytes: u8, channels: u8) -> Result<wgpu::TextureFormat> {
    use wgpu::TextureFormat as F;
    Ok(match (bytes, channels) {
        (1, 1) => F::R8Uint,
        (1, 2) => F::Rg8Uint,
        (1, 4) => F::Rgba8Uint,
        (2, 1) => F::R16Uint,
        (2, 2) => F::Rg16Uint,
        (2, 4) => F::Rgba16Uint,
        _ => return Err(Error::Unsupported(format!("{bytes}-byte {channels}-channel plane"))),
    })
}

struct Targets {
    size: (u32, u32),
    linear: wgpu::Texture,
    /// Only allocated when the signal image is kept ([`ConvertSettings::write_signal`]).
    signal: Option<wgpu::Texture>,
}

struct Planes {
    key: Vec<(u32, u32, wgpu::TextureFormat)>,
    textures: Vec<wgpu::Texture>,
}

/// Converts decoded frames on the GPU. Keeps its textures between frames of the same size.
pub struct Converter {
    pipeline: wgpu::ComputePipeline,
    layout: wgpu::BindGroupLayout,
    uniform: wgpu::Buffer,
    dummy: wgpu::Texture,
    /// Bound as the signal target when the signal image is not kept.
    dummy_storage: wgpu::Texture,
    planes: Option<Planes>,
    targets: Option<Targets>,
    pub settings: ConvertSettings,
}

impl Converter {
    pub fn new(gpu: &Gpu) -> Converter {
        let device = &gpu.device;
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("convert"),
            source: wgpu::ShaderSource::Wgsl(include_str!("convert.wgsl").into()),
        });
        let tex = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Uint,
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let storage = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty: wgpu::BindingType::StorageTexture {
                access: wgpu::StorageTextureAccess::WriteOnly,
                format: wgpu::TextureFormat::Rgba16Float,
                view_dimension: wgpu::TextureViewDimension::D2,
            },
            count: None,
        };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("convert"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                tex(1),
                tex(2),
                tex(3),
                tex(4),
                storage(5),
                storage(6),
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("convert"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("convert"),
            layout: Some(&pipeline_layout),
            module: &module,
            entry_point: Some("main"),
            compilation_options: Default::default(),
            cache: None,
        });
        let uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("convert params"),
            size: std::mem::size_of::<Params>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let dummy = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("unused plane"),
            size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::R8Uint,
            usage: wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let dummy_storage = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("unused signal"),
            size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba16Float,
            usage: wgpu::TextureUsages::STORAGE_BINDING,
            view_formats: &[],
        });
        Converter {
            pipeline,
            layout,
            uniform,
            dummy,
            dummy_storage,
            planes: None,
            targets: None,
            settings: Default::default(),
        }
    }

    /// The linear-light output of the last conversion (`Rgba16Float`).
    pub fn linear(&self) -> Option<&wgpu::Texture> {
        self.targets.as_ref().map(|t| &t.linear)
    }

    pub fn signal(&self) -> Option<&wgpu::Texture> {
        self.targets.as_ref().and_then(|t| t.signal.as_ref())
    }

    fn ensure_targets(&mut self, gpu: &Gpu, w: u32, h: u32) {
        let want_signal = self.settings.write_signal;
        if self.targets.as_ref().is_some_and(|t| t.size == (w, h) && t.signal.is_some() == want_signal) {
            return;
        }
        // Release the old targets before allocating new ones.
        self.targets = None;
        let make = |label| {
            gpu.device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba16Float,
                usage: wgpu::TextureUsages::STORAGE_BINDING
                    | wgpu::TextureUsages::TEXTURE_BINDING
                    | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            })
        };
        self.targets =
            Some(Targets { size: (w, h), linear: make("linear"), signal: want_signal.then(|| make("signal")) });
    }

    fn ensure_planes(&mut self, gpu: &Gpu, frame: &VideoFrame) -> Result<()> {
        let mut key = Vec::new();
        for (pl, data) in frame.layout.planes.iter().zip(&frame.planes) {
            key.push((data.width, data.height, plane_format(pl.bytes_per_sample, pl.channels)?));
        }
        if self.planes.as_ref().is_some_and(|p| p.key == key) {
            return Ok(());
        }
        let textures = key
            .iter()
            .map(|&(w, h, format)| {
                gpu.device.create_texture(&wgpu::TextureDescriptor {
                    label: Some("plane"),
                    size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                    view_formats: &[],
                })
            })
            .collect();
        self.planes = Some(Planes { key, textures });
        Ok(())
    }

    /// Uploads a frame's planes and converts it. Waits for the GPU when `wait` is set (for
    /// timing); otherwise returns after submitting.
    ///
    /// Frames larger than the device allows or than [`MAX_PIXELS`] are refused, and any wgpu
    /// validation or out-of-memory error during the upload and dispatch comes back as
    /// [`Error::Device`] instead of reaching wgpu's default (panicking) handler.
    pub fn convert(&mut self, gpu: &Gpu, frame: &VideoFrame, wait: bool) -> Result<ConvertTimings> {
        check_size(gpu, frame.width, frame.height)?;
        if frame.planes.len() != frame.layout.planes.len() {
            return Err(Error::Unsupported("frame planes do not match its layout".into()));
        }
        let started = Instant::now();
        let params = params(&frame.layout, &frame.color, frame.width, frame.height, &self.settings)?;
        let scopes = Scopes::push(gpu);
        let result = (|| {
            self.ensure_planes(gpu, frame)?;
            self.ensure_targets(gpu, frame.width, frame.height);
            let mut bytes = 0;
            if let Some(planes) = &self.planes {
                for (tex, plane) in planes.textures.iter().zip(&frame.planes) {
                    if plane.data.len() < plane.row_bytes * plane.height as usize {
                        return Err(Error::Unsupported("plane data shorter than its size".into()));
                    }
                    gpu.queue.write_texture(
                        tex.as_image_copy(),
                        &plane.data,
                        wgpu::TexelCopyBufferLayout {
                            offset: 0,
                            bytes_per_row: Some(plane.row_bytes as u32),
                            rows_per_image: Some(plane.height),
                        },
                        wgpu::Extent3d { width: plane.width, height: plane.height, depth_or_array_layers: 1 },
                    );
                    bytes += plane.data.len();
                }
            }
            gpu.queue.write_buffer(&self.uniform, 0, bytemuck::bytes_of(&params));
            Ok(bytes)
        })();
        let upload_ms = started.elapsed().as_secs_f64() * 1e3;
        let submitted = Instant::now();
        let result = result.and_then(|bytes| self.dispatch(gpu, frame.width, frame.height).map(|_| bytes));
        scopes.pop()?;
        let bytes = result?;
        if wait {
            gpu.wait();
        }
        Ok(ConvertTimings { upload_ms, gpu_ms: submitted.elapsed().as_secs_f64() * 1e3, bytes })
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
        check_size(gpu, width, height)?;
        let params = params(layout, color, width, height, &self.settings)?;
        let scopes = Scopes::push(gpu);
        self.ensure_targets(gpu, width, height);
        gpu.queue.write_buffer(&self.uniform, 0, bytemuck::bytes_of(&params));
        let result = self.dispatch_with(gpu, planes, width, height);
        scopes.pop()?;
        result
    }

    fn dispatch(&self, gpu: &Gpu, w: u32, h: u32) -> Result<wgpu::SubmissionIndex> {
        let planes = self.planes.as_ref().ok_or(Error::Unsupported("no planes".into()))?;
        let refs: Vec<&wgpu::Texture> = planes.textures.iter().collect();
        self.dispatch_with(gpu, &refs, w, h)
    }

    fn dispatch_with(&self, gpu: &Gpu, planes: &[&wgpu::Texture], w: u32, h: u32) -> Result<wgpu::SubmissionIndex> {
        let targets = self.targets.as_ref().ok_or(Error::Unsupported("no targets".into()))?;
        let views: Vec<wgpu::TextureView> =
            (0..4).map(|i| planes.get(i).copied().unwrap_or(&self.dummy).create_view(&Default::default())).collect();
        let linear = targets.linear.create_view(&Default::default());
        let signal = targets.signal.as_ref().unwrap_or(&self.dummy_storage).create_view(&Default::default());
        let bind = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("convert"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: self.uniform.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&views[0]) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&views[1]) },
                wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(&views[2]) },
                wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::TextureView(&views[3]) },
                wgpu::BindGroupEntry { binding: 5, resource: wgpu::BindingResource::TextureView(&linear) },
                wgpu::BindGroupEntry { binding: 6, resource: wgpu::BindingResource::TextureView(&signal) },
            ],
        });
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_compute_pass(&Default::default());
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &bind, &[]);
            pass.dispatch_workgroups(w.div_ceil(8), h.div_ceil(8), 1);
        }
        Ok(gpu.queue.submit([encoder.finish()]))
    }

    /// Reads an output back as RGBA f32 (row-major, no padding). Waits for the GPU.
    pub fn read_back(&self, gpu: &Gpu, which: Output) -> Result<(u32, u32, Vec<f32>)> {
        let t = self.targets.as_ref().ok_or(Error::Unsupported("nothing converted".into()))?;
        let tex = match which {
            Output::Linear => &t.linear,
            Output::Signal => t.signal.as_ref().ok_or(Error::Unsupported("the signal image is not kept".into()))?,
        };
        let (w, h) = t.size;
        let row = (w as u64 * 8).div_ceil(256) * 256;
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
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(row as u32),
                    rows_per_image: Some(h),
                },
            },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
        gpu.queue.submit([encoder.finish()]);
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
}

/// Validation and out-of-memory error scopes around a block of GPU calls, so their errors
/// come back as `Err` instead of reaching the device's uncaptured-error handler.
pub(crate) struct Scopes {
    validation: wgpu::ErrorScopeGuard,
    oom: wgpu::ErrorScopeGuard,
}

impl Scopes {
    pub(crate) fn push(gpu: &Gpu) -> Scopes {
        let validation = gpu.device.push_error_scope(wgpu::ErrorFilter::Validation);
        let oom = gpu.device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        Scopes { validation, oom }
    }

    /// Pops both scopes (innermost first) and reports the first error caught.
    pub(crate) fn pop(self) -> Result<()> {
        let oom = pollster::block_on(self.oom.pop());
        let validation = pollster::block_on(self.validation.pop());
        match oom.or(validation) {
            Some(e) => Err(Error::Device(e.to_string())),
            None => Ok(()),
        }
    }
}
