//! The viewer's test source: an animated 3840x2160 pattern in 16-bit float, drawn by its own
//! `wgpu` render pass, standing in for a decoded and composited frame.
//!
//! egui samples the result directly (same device, no copy). GPUI has no way to draw a
//! foreign texture on Windows or Linux, so its spike uses `Readback`: a GPU downscale to the
//! panel size, then a copy to the CPU and back up through GPUI's image atlas.

use std::time::Instant;

pub use wgpu;

pub const WIDTH: u32 = 3840;
pub const HEIGHT: u32 = 2160;
pub const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;

const SHADER: &str = r#"
struct U { frame: f32, w: f32, h: f32, pad: f32 };
@group(0) @binding(0) var<uniform> u: U;

struct VOut { @builtin(position) pos: vec4<f32>, @location(0) uv: vec2<f32> };

@vertex fn vs(@builtin(vertex_index) i: u32) -> VOut {
    let p = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    var o: VOut;
    o.pos = vec4<f32>(p * 2.0 - 1.0, 0.0, 1.0);
    o.uv = vec2<f32>(p.x, 1.0 - p.y);
    return o;
}

fn bars(x: f32) -> vec3<f32> {
    let i = u32(clamp(x * 7.0, 0.0, 6.999));
    switch i {
        case 0u: { return vec3<f32>(0.75, 0.75, 0.75); }
        case 1u: { return vec3<f32>(0.75, 0.75, 0.0); }
        case 2u: { return vec3<f32>(0.0, 0.75, 0.75); }
        case 3u: { return vec3<f32>(0.0, 0.75, 0.0); }
        case 4u: { return vec3<f32>(0.75, 0.0, 0.75); }
        case 5u: { return vec3<f32>(0.75, 0.0, 0.0); }
        default: { return vec3<f32>(0.0, 0.0, 0.75); }
    }
}

@fragment fn fs(v: VOut) -> @location(0) vec4<f32> {
    let t = u.frame / 59.94;
    var c: vec3<f32>;
    if v.uv.y < 0.6 {
        c = bars(v.uv.x);
    } else if v.uv.y < 0.7 {
        // A ramp that runs past 1.0: the float target keeps the overshoot.
        c = vec3<f32>(v.uv.x * 2.0);
    } else {
        // Zone plate, so scaling and aliasing are visible.
        let p = (v.uv - vec2<f32>(0.5, 0.85)) * vec2<f32>(u.w / u.h, 1.0) * 40.0;
        let z = 0.5 + 0.5 * cos(dot(p, p) + t * 6.0);
        c = vec3<f32>(z);
    }
    // A bar sweeping once per second, and a box that moves one step per frame.
    let sweep = abs(v.uv.x - fract(t));
    if sweep < 0.004 { c = vec3<f32>(4.0, 4.0, 4.0); }
    let bx = fract(u.frame / 240.0);
    if abs(v.uv.x - bx) < 0.02 && abs(v.uv.y - 0.65) < 0.03 { c = vec3<f32>(1.0, 0.2, 0.1); }
    // The frame number in binary along the bottom edge (white = 1), for checking a readback.
    let bit = u32(v.uv.x * 16.0);
    if v.uv.y > 0.985 {
        let on = (u32(u.frame) >> (15u - bit)) & 1u;
        c = vec3<f32>(f32(on));
    }
    return vec4<f32>(c, 1.0);
}

// Downscale and convert to 8-bit sRGB for a CPU readback (GPUI's path).
@group(0) @binding(1) var src: texture_2d<f32>;
@group(0) @binding(2) var smp: sampler;
@fragment fn fs_down(v: VOut) -> @location(0) vec4<f32> {
    let c = textureSample(src, smp, v.uv).rgb;
    return vec4<f32>(min(c, vec3<f32>(1.0)), 1.0);
}
"#;

pub struct Pattern {
    pub texture: wgpu::Texture,
    pub view: wgpu::TextureView,
    pipeline: wgpu::RenderPipeline,
    uniforms: wgpu::Buffer,
    bind: wgpu::BindGroup,
    pub frame: u64,
}

impl Pattern {
    pub fn new(device: &wgpu::Device) -> Pattern {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("viewer 4K f16"),
            size: wgpu::Extent3d {
                width: WIDTH,
                height: HEIGHT,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&Default::default());
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("pattern"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: None,
            entries: &[uniform_entry()],
        });
        let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipeline = pipeline(device, &pl, &module, "fs", FORMAT);
        let uniforms = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: uniforms.as_entire_binding(),
            }],
        });
        Pattern {
            texture,
            view,
            pipeline,
            uniforms,
            bind,
            frame: 0,
        }
    }

    /// Draw frame `frame` into the 4K texture. Returns the time spent recording and submitting.
    pub fn render(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, frame: u64) {
        self.frame = frame;
        queue.write_buffer(
            &self.uniforms,
            0,
            bytemuck::cast_slice(&[frame as f32, WIDTH as f32, HEIGHT as f32, 0.0]),
        );
        let mut enc = device.create_command_encoder(&Default::default());
        {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("pattern"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &self.view,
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
            pass.set_bind_group(0, &self.bind, &[]);
            pass.draw(0..3, 0..1);
        }
        queue.submit([enc.finish()]);
    }
}

fn uniform_entry() -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding: 0,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }
}

fn pipeline(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    module: &wgpu::ShaderModule,
    fs: &str,
    format: wgpu::TextureFormat,
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(fs),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module,
            entry_point: Some("vs"),
            compilation_options: Default::default(),
            buffers: &[],
        },
        primitive: Default::default(),
        depth_stencil: None,
        multisample: Default::default(),
        fragment: Some(wgpu::FragmentState {
            module,
            entry_point: Some(fs),
            compilation_options: Default::default(),
            targets: &[Some(format.into())],
        }),
        multiview_mask: None,
        cache: None,
    })
}

/// Its own device: for a toolkit that does not share one (GPUI).
pub fn standalone_device() -> Result<(wgpu::Adapter, wgpu::Device, wgpu::Queue), String> {
    let instance =
        wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference:
            wgpu::PowerPreference::from_env().unwrap_or(wgpu::PowerPreference::HighPerformance),
        force_fallback_adapter: false,
        compatible_surface: None,
        apply_limit_buckets: false,
    }))
    .map_err(|e| e.to_string())?;
    let (device, queue) =
        pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))
            .map_err(|e| e.to_string())?;
    Ok((adapter, device, queue))
}

/// GPU downscale to `w x h` RGBA8, then copy to the CPU.
pub struct Readback {
    pub w: u32,
    pub h: u32,
    target: wgpu::Texture,
    target_view: wgpu::TextureView,
    buffer: wgpu::Buffer,
    padded_row: u32,
    pipeline: wgpu::RenderPipeline,
    bind: wgpu::BindGroup,
    /// Full-resolution float copy (`--viewer-copy full`): the cost of reading back the 4K frame itself.
    full: Option<(wgpu::Buffer, u32)>,
}

impl Readback {
    pub fn new(device: &wgpu::Device, pattern: &Pattern, w: u32, h: u32, full: bool) -> Readback {
        let (w, h) = (w.max(16), h.max(16));
        let target = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("viewer readback"),
            size: wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8UnormSrgb,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let target_view = target.create_view(&Default::default());
        let padded_row = (w * 4).div_ceil(256) * 256;
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: (padded_row * h) as u64,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("downscale"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: None,
            entries: &[
                uniform_entry(),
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
            ],
        });
        let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipeline = pipeline(
            device,
            &pl,
            &module,
            "fs_down",
            wgpu::TextureFormat::Rgba8UnormSrgb,
        );
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: pattern.uniforms.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&pattern.view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Sampler(&sampler),
                },
            ],
        });
        let full = full.then(|| {
            let row = (WIDTH * 8).div_ceil(256) * 256;
            let b = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("full 4K f16 readback"),
                size: (row * HEIGHT) as u64,
                usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            (b, row)
        });
        Readback {
            w,
            h,
            target,
            target_view,
            buffer,
            padded_row,
            pipeline,
            bind,
            full,
        }
    }

    /// Downscale the pattern's current frame and read it back as tightly packed BGRA8
    /// (GPUI's image format). Blocks until the GPU is done. Returns (pixels, copy ms).
    pub fn read_bgra(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        pattern: &Pattern,
    ) -> (Vec<u8>, f64) {
        let t0 = Instant::now();
        let mut enc = device.create_command_encoder(&Default::default());
        {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("downscale"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &self.target_view,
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
            pass.set_bind_group(0, &self.bind, &[]);
            pass.draw(0..3, 0..1);
        }
        enc.copy_texture_to_buffer(
            self.target.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &self.buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(self.padded_row),
                    rows_per_image: None,
                },
            },
            wgpu::Extent3d {
                width: self.w,
                height: self.h,
                depth_or_array_layers: 1,
            },
        );
        if let Some((b, row)) = &self.full {
            enc.copy_texture_to_buffer(
                pattern.texture.as_image_copy(),
                wgpu::TexelCopyBufferInfo {
                    buffer: b,
                    layout: wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(*row),
                        rows_per_image: None,
                    },
                },
                wgpu::Extent3d {
                    width: WIDTH,
                    height: HEIGHT,
                    depth_or_array_layers: 1,
                },
            );
        }
        queue.submit([enc.finish()]);
        let slice = self.buffer.slice(..);
        slice.map_async(wgpu::MapMode::Read, |_| {});
        if let Some((b, _)) = &self.full {
            b.slice(..).map_async(wgpu::MapMode::Read, |_| {});
        }
        let _ = device.poll(wgpu::PollType::wait_indefinitely());
        let mut out = vec![0u8; (self.w * self.h * 4) as usize];
        {
            let data = slice.get_mapped_range().expect("mapped");
            for y in 0..self.h as usize {
                let src = &data[y * self.padded_row as usize..][..self.w as usize * 4];
                let dst = &mut out[y * self.w as usize * 4..][..self.w as usize * 4];
                for (d, s) in dst.chunks_exact_mut(4).zip(src.chunks_exact(4)) {
                    d.copy_from_slice(&[s[2], s[1], s[0], s[3]]);
                }
            }
        }
        self.buffer.unmap();
        if let Some((b, _)) = &self.full {
            // Touch the data as a consumer would (sum one channel of one row).
            let data = b.slice(..).get_mapped_range().expect("mapped");
            std::hint::black_box(data.iter().step_by(4096).map(|&x| x as u64).sum::<u64>());
            drop(data);
            b.unmap();
        }
        (out, t0.elapsed().as_secs_f64() * 1000.0)
    }
}
