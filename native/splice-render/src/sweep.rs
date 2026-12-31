//! Two composites with a moving straight edge between them: what is behind the edge comes from one,
//! what is ahead of it from the other. Wipes with a soft edge, pushes and slides.

use wgpu::util::DeviceExt;

use crate::composite::{EdgeMask, TARGET_FORMAT};
use crate::{Gpu, Result};

const SHADER: &str = r#"
@group(0) @binding(0) var src: texture_2d<f32>;
@group(0) @binding(1) var<uniform> edge: vec4<f32>;
@vertex
fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let p = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    return vec4<f32>(p * 2.0 - 1.0, 0.0, 1.0);
}
fn behind(pos: vec2<f32>) -> f32 {
    let e = dot(edge.xy, pos);
    if (edge.w > 0.0) { return clamp((edge.z - e) / edge.w + 0.5, 0.0, 1.0); }
    return select(0.0, 1.0, e < edge.z);
}
@fragment
fn clear(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> { return vec4<f32>(behind(pos.xy)); }
@fragment
fn add(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    return textureLoad(src, vec2<i32>(pos.xy), 0) * behind(pos.xy);
}
"#;

/// The two passes: what the incoming side takes away, and what it puts there. Premultiplied values
/// add up, so a soft edge between two pictures of one colour is that colour.
pub(crate) struct Sweep {
    layout: wgpu::BindGroupLayout,
    clear: wgpu::RenderPipeline,
    add: wgpu::RenderPipeline,
}

impl Sweep {
    pub(crate) fn new(gpu: &Gpu) -> Sweep {
        let device = &gpu.device;
        let entry = |binding, ty| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty,
            count: None,
        };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("sweep"),
            entries: &[
                entry(
                    0,
                    wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                ),
                entry(
                    1,
                    wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: wgpu::BufferSize::new(16),
                    },
                ),
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("sweep"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("sweep"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let pipeline = |entry: &str, src_factor, dst_factor| {
            let part = wgpu::BlendComponent { src_factor, dst_factor, operation: wgpu::BlendOperation::Add };
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("sweep"),
                layout: Some(&pipeline_layout),
                vertex: wgpu::VertexState {
                    module: &module,
                    entry_point: Some("vs"),
                    buffers: &[],
                    compilation_options: Default::default(),
                },
                fragment: Some(wgpu::FragmentState {
                    module: &module,
                    entry_point: Some(entry),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: TARGET_FORMAT,
                        blend: Some(wgpu::BlendState { color: part, alpha: part }),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                    compilation_options: Default::default(),
                }),
                primitive: Default::default(),
                depth_stencil: None,
                multisample: Default::default(),
                multiview_mask: None,
                cache: None,
            })
        };
        let clear = pipeline("clear", wgpu::BlendFactor::Zero, wgpu::BlendFactor::OneMinusSrc);
        let add = pipeline("add", wgpu::BlendFactor::One, wgpu::BlendFactor::One);
        Sweep { layout, clear, add }
    }

    /// Puts `src` into `dst` where `edge` keeps it.
    pub(crate) fn run(&self, gpu: &Gpu, dst: &wgpu::Texture, src: &wgpu::Texture, edge: &EdgeMask) -> Result<()> {
        let scopes = crate::convert::Scopes::push(gpu);
        let values = [edge.normal[0], edge.normal[1], edge.offset, edge.softness.max(0.0)].map(|v| v as f32);
        let buffer = gpu.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("sweep"),
            contents: bytemuck::cast_slice(&values),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let bind = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("sweep"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&src.create_view(&Default::default())),
                },
                wgpu::BindGroupEntry { binding: 1, resource: buffer.as_entire_binding() },
            ],
        });
        let view = dst.create_view(&Default::default());
        let mut encoder = gpu.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("sweep") });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("sweep"),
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
            pass.set_bind_group(0, &bind, &[]);
            for pipeline in [&self.clear, &self.add] {
                pass.set_pipeline(pipeline);
                pass.draw(0..3, 0..1);
            }
        }
        gpu.submit([encoder.finish()]);
        scopes.pop()
    }
}
