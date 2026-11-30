//! Presents a composite (or a converted frame) to a window surface, letterboxed, with a text
//! overlay, encoding linear light for the surface. An off-screen presenter runs the same pass
//! into an 8-bit sRGB texture.

use std::time::Instant;

use crate::{Error, Gpu, Result};

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, bytemuck::Pod, bytemuck::Zeroable)]
struct PresentUniform {
    rect: [f32; 4],
    encode_srgb: u32,
    exposure: f32,
    overlay: u32,
    premultiplied: u32,
    text_rect: [f32; 4],
}

#[derive(Clone, Copy, Debug, Default, serde::Serialize)]
pub struct PresentStats {
    /// Acquire, draw and present, CPU wall time.
    pub present_ms: f64,
}

pub struct Presenter {
    /// The window surface, or `None` for an off-screen presenter ([`Presenter::offscreen`]).
    pub surface: Option<wgpu::Surface<'static>>,
    /// The off-screen target (an 8-bit sRGB texture of the window's size).
    offscreen: Option<wgpu::Texture>,
    pub config: wgpu::SurfaceConfiguration,
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    uniform: wgpu::Buffer,
    sampler: wgpu::Sampler,
    text: wgpu::Texture,
    text_size: (u32, u32),
    encode_srgb: bool,
}

impl Presenter {
    /// A presenter that draws into an off-screen 8-bit sRGB texture instead of a window: the
    /// same encode pass, for benchmarks and tests without a display.
    pub fn offscreen(gpu: &Gpu, width: u32, height: u32) -> Result<Presenter> {
        let format = wgpu::TextureFormat::Rgba8UnormSrgb;
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width: width.max(1),
            height: height.max(1),
            present_mode: wgpu::PresentMode::Fifo,
            desired_maximum_frame_latency: 2,
            alpha_mode: wgpu::CompositeAlphaMode::Opaque,
            view_formats: vec![],
            color_space: wgpu::SurfaceColorSpace::Auto,
        };
        let mut p = Self::build(gpu, None, config, false)?;
        p.offscreen = Some(Self::offscreen_texture(gpu, width, height));
        Ok(p)
    }

    fn offscreen_texture(gpu: &Gpu, width: u32, height: u32) -> wgpu::Texture {
        gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("offscreen present"),
            size: wgpu::Extent3d { width: width.max(1), height: height.max(1), depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8UnormSrgb,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        })
    }

    pub fn new(gpu: &Gpu, surface: wgpu::Surface<'static>, width: u32, height: u32) -> Result<Presenter> {
        let caps = surface.get_capabilities(&gpu.adapter);
        if caps.formats.is_empty() {
            return Err(Error::Surface("the adapter cannot present to this surface".into()));
        }
        // An sRGB surface encodes for us; a float one takes linear light directly; otherwise
        // the shader encodes sRGB.
        let format = caps.formats.iter().copied().find(|f| f.is_srgb()).unwrap_or(caps.formats[0]);
        let encode_srgb = !format.is_srgb() && format != wgpu::TextureFormat::Rgba16Float;
        let present_mode = if caps.present_modes.contains(&wgpu::PresentMode::Mailbox) {
            wgpu::PresentMode::Mailbox
        } else {
            wgpu::PresentMode::Fifo
        };
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width: width.max(1),
            height: height.max(1),
            present_mode,
            desired_maximum_frame_latency: 2,
            alpha_mode: caps.alpha_modes[0],
            view_formats: vec![],
            color_space: wgpu::SurfaceColorSpace::Auto,
        };
        surface.configure(&gpu.device, &config);
        Self::build(gpu, Some(surface), config, encode_srgb)
    }

    fn build(
        gpu: &Gpu,
        surface: Option<wgpu::Surface<'static>>,
        config: wgpu::SurfaceConfiguration,
        encode_srgb: bool,
    ) -> Result<Presenter> {
        let format = config.format;
        let device = &gpu.device;
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("present"),
            source: wgpu::ShaderSource::Wgsl(include_str!("present.wgsl").into()),
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("present"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("present"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("present"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("vs"),
                buffers: &[],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs"),
                targets: &[Some(wgpu::ColorTargetState { format, blend: None, write_mask: wgpu::ColorWrites::ALL })],
                compilation_options: Default::default(),
            }),
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            multiview_mask: None,
            cache: None,
        });
        let uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("present"),
            size: std::mem::size_of::<PresentUniform>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let text_size = (1, 1);
        let text = Self::text_texture(gpu, text_size);
        Ok(Presenter {
            surface,
            offscreen: None,
            config,
            pipeline,
            layout,
            uniform,
            sampler,
            text,
            text_size,
            encode_srgb,
        })
    }

    fn text_texture(gpu: &Gpu, (w, h): (u32, u32)) -> wgpu::Texture {
        gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("overlay"),
            size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::R8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        })
    }

    pub fn format(&self) -> wgpu::TextureFormat {
        self.config.format
    }

    pub fn resize(&mut self, gpu: &Gpu, width: u32, height: u32) {
        self.config.width = width.max(1);
        self.config.height = height.max(1);
        match &self.surface {
            Some(s) => s.configure(&gpu.device, &self.config),
            None => self.offscreen = Some(Self::offscreen_texture(gpu, width, height)),
        }
    }

    /// Replaces the overlay text (coverage bitmap from [`crate::text::render`]).
    pub fn set_overlay(&mut self, gpu: &Gpu, bitmap: &crate::text::Bitmap) {
        let size = (bitmap.width.max(1), bitmap.height.max(1));
        if size != self.text_size {
            self.text = Self::text_texture(gpu, size);
            self.text_size = size;
        }
        if bitmap.width == 0 {
            return;
        }
        gpu.queue.write_texture(
            self.text.as_image_copy(),
            &bitmap.pixels,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(bitmap.width), rows_per_image: None },
            wgpu::Extent3d { width: bitmap.width, height: bitmap.height, depth_or_array_layers: 1 },
        );
    }

    /// Draws `picture` (linear `Rgba16Float`, straight alpha) letterboxed into the surface.
    pub fn present(
        &mut self,
        gpu: &Gpu,
        picture: &wgpu::Texture,
        overlay: bool,
        overlay_scale: u32,
    ) -> Result<PresentStats> {
        self.present_with(gpu, picture, overlay, overlay_scale, false)
    }

    /// Draws a composite (linear `Rgba16Float`, premultiplied alpha, see [`crate::Compositor`])
    /// letterboxed into the surface, encoded for it.
    pub fn present_composite(
        &mut self,
        gpu: &Gpu,
        picture: &wgpu::Texture,
        overlay: bool,
        overlay_scale: u32,
    ) -> Result<PresentStats> {
        self.present_with(gpu, picture, overlay, overlay_scale, true)
    }

    /// Draws a composite into the off-screen target. Returns the submission (not waited).
    pub fn present_offscreen(&mut self, gpu: &Gpu, picture: &wgpu::Texture) -> Result<wgpu::SubmissionIndex> {
        let view = self
            .offscreen
            .as_ref()
            .ok_or(Error::Surface("not an off-screen presenter".into()))?
            .create_view(&Default::default());
        self.draw(gpu, picture, &view, false, 1, true)
    }

    fn present_with(
        &mut self,
        gpu: &Gpu,
        picture: &wgpu::Texture,
        overlay: bool,
        overlay_scale: u32,
        premultiplied: bool,
    ) -> Result<PresentStats> {
        let started = Instant::now();
        let Some(surface) = &self.surface else {
            self.present_offscreen(gpu, picture)?;
            return Ok(PresentStats { present_ms: started.elapsed().as_secs_f64() * 1e3 });
        };
        let frame = match surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(f) | wgpu::CurrentSurfaceTexture::Suboptimal(f) => f,
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                surface.configure(&gpu.device, &self.config);
                return Ok(PresentStats::default());
            }
            other => return Err(Error::Surface(format!("{other:?}"))),
        };
        let view = frame.texture.create_view(&Default::default());
        self.draw(gpu, picture, &view, overlay, overlay_scale, premultiplied)?;
        gpu.queue.present(frame);
        Ok(PresentStats { present_ms: started.elapsed().as_secs_f64() * 1e3 })
    }

    fn draw(
        &mut self,
        gpu: &Gpu,
        picture: &wgpu::Texture,
        view: &wgpu::TextureView,
        overlay: bool,
        overlay_scale: u32,
        premultiplied: bool,
    ) -> Result<wgpu::SubmissionIndex> {
        let (sw, sh) = (self.config.width as f32, self.config.height as f32);
        let (pw, ph) = (picture.width() as f32, picture.height() as f32);
        let scale = (sw / pw).min(sh / ph);
        let (dw, dh) = (pw * scale / sw, ph * scale / sh);
        let (tw, th) = (self.text_size.0 * overlay_scale, self.text_size.1 * overlay_scale);
        let uniform = PresentUniform {
            rect: [-dw, -dh, dw, dh],
            encode_srgb: self.encode_srgb as u32,
            exposure: 1.0,
            overlay: overlay as u32,
            premultiplied: premultiplied as u32,
            text_rect: [8.0 / sw, 8.0 / sh, (8.0 + tw as f32) / sw, (8.0 + th as f32) / sh],
        };
        gpu.queue.write_buffer(&self.uniform, 0, bytemuck::bytes_of(&uniform));
        let picture_view = picture.create_view(&Default::default());
        let text_view = self.text.create_view(&Default::default());
        let bind = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("present"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: self.uniform.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&picture_view) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(&self.sampler) },
                wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(&text_view) },
            ],
        });
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("present"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &bind, &[]);
            pass.draw(0..3, 0..1);
        }
        Ok(gpu.queue.submit([encoder.finish()]))
    }
}
