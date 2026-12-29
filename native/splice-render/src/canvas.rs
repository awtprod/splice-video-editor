//! Whole-frame operations on composites (`Rgba16Float` targets): a weighted mix of two
//! composites (dissolves), the change from a signal-domain composite to linear light (for
//! presentation), and the conversion of a composite into integer Y'CbCr planes at an encoder's
//! bit depth and chroma subsampling (exports).

use std::fmt::Write as _;

use splice_media::{Matrix, Range};

use crate::composite::TARGET_FORMAT;
use crate::{Error, Gpu, Result};

/// What a composite holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Encoding {
    /// Premultiplied linear light.
    Linear,
    /// Premultiplied BT.709 R'G'B' signal (scene-referred: BT.709 OETF).
    Signal,
    /// Premultiplied signal of a display-referred composite (BT.1886, γ 2.4).
    SignalDisplay,
}

/// The integer planes an encoder takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PlaneFormat {
    pub log2_chroma_w: u8,
    pub log2_chroma_h: u8,
    pub depth: u8,
    pub alpha: bool,
    /// Linear light as half floats (R'G'B' only: the light a composite holds, premultiplied).
    pub float: bool,
}

/// Integer Y'CbCr(A) planes, or G, B, R(, A) ones ([`Matrix::Rgb`]), read back from the GPU: each sample a `u16` code (the low `depth`
/// bits), row-major without padding.
pub struct Planes {
    pub width: u32,
    pub height: u32,
    pub format: PlaneFormat,
    pub y: Vec<u16>,
    pub cb: Vec<u16>,
    pub cr: Vec<u16>,
    pub a: Vec<u16>,
}

impl Planes {
    pub fn chroma_size(&self) -> (u32, u32) {
        (self.width.div_ceil(1 << self.format.log2_chroma_w), self.height.div_ceil(1 << self.format.log2_chroma_h))
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, bytemuck::Pod, bytemuck::Zeroable)]
struct EncodeParams {
    /// Y' row of the matrix (Kr, Kg, Kb), 1/(2(1−Kb)), 1/(2(1−Kr)).
    k: [f32; 4],
    k2: [f32; 4],
    /// Luma offset, luma scale, chroma offset, chroma scale (codes).
    q: [f32; 4],
    /// Max code, source width, source height, mode (0 linear, 1 signal, 2 signal display).
    m: [f32; 4],
}

const DECODE: &str = r#"
fn bt709_oetf(l: f32) -> f32 {
    let a = abs(l);
    if (a < 0.018) { return l * 4.5; }
    return sign(l) * (1.099 * pow(a, 0.45) - 0.099);
}
fn bt709_inverse_oetf(e: f32) -> f32 {
    let a = abs(e);
    if (a < 0.081) { return e / 4.5; }
    return sign(e) * pow((a + 0.099) / 1.099, 1.0 / 0.45);
}
"#;

/// Mixes, re-encodes and quantizes composites.
pub struct Canvas {
    mix: wgpu::RenderPipeline,
    linear: [wgpu::RenderPipeline; 2],
    tex_layout: wgpu::BindGroupLayout,
    enc_layout: wgpu::BindGroupLayout,
    /// Y'(A) and C'bC'r pipelines per (alpha, chroma subsampling) key.
    encode: std::collections::HashMap<(bool, u8, u8, bool, Option<bool>), wgpu::RenderPipeline>,
    enc_pipeline_layout: wgpu::PipelineLayout,
    /// A moving edge between two composites.
    sweep: crate::sweep::Sweep,
    /// The other ways from one composite to another.
    pub(crate) passage: crate::passage::Passage,
    /// Composite → 16-bit R'G'B'A frame, [from linear light, from the signal].
    to_frame: [wgpu::RenderPipeline; 2],
    /// Textures of frames made by [`Canvas::to_frame`], reused once those frames drop.
    frames: std::sync::Arc<std::sync::Mutex<crate::upload::TexturePool>>,
}

fn full_screen(body: &str, uniforms: &str) -> String {
    format!(
        r#"{uniforms}
@group(0) @binding(0) var src: texture_2d<f32>;
@vertex
fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {{
    let p = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    return vec4<f32>(p * 2.0 - 1.0, 0.0, 1.0);
}}
{DECODE}
{body}
"#
    )
}

impl Canvas {
    pub fn new(gpu: &Gpu) -> Canvas {
        let device = &gpu.device;
        let tex_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("canvas source"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: false },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            }],
        });
        let enc_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("canvas encode"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: wgpu::BufferSize::new(std::mem::size_of::<EncodeParams>() as u64),
                },
                count: None,
            }],
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("canvas"),
            bind_group_layouts: &[Some(&tex_layout)],
            immediate_size: 0,
        });
        let enc_pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("canvas encode"),
            bind_group_layouts: &[Some(&tex_layout), Some(&enc_layout)],
            immediate_size: 0,
        });
        let pipeline = |label: &str, code: String, blend: Option<wgpu::BlendState>| {
            let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some(label),
                source: wgpu::ShaderSource::Wgsl(code.into()),
            });
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&layout),
                vertex: wgpu::VertexState {
                    module: &module,
                    entry_point: Some("vs"),
                    buffers: &[],
                    compilation_options: Default::default(),
                },
                fragment: Some(wgpu::FragmentState {
                    module: &module,
                    entry_point: Some("fs"),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: TARGET_FORMAT,
                        blend,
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
        // dst = src · c + dst · (1 − c), every channel (premultiplied values mix linearly).
        let mix_blend = wgpu::BlendComponent {
            src_factor: wgpu::BlendFactor::Constant,
            dst_factor: wgpu::BlendFactor::OneMinusConstant,
            operation: wgpu::BlendOperation::Add,
        };
        let mix = pipeline(
            "canvas mix",
            full_screen(
                "@fragment fn fs(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> { return textureLoad(src, vec2<i32>(pos.xy), 0); }",
                "",
            ),
            Some(wgpu::BlendState { color: mix_blend, alpha: mix_blend }),
        );
        let to_linear = |display: bool| {
            let decode = if display {
                "sign(c) * pow(abs(c), vec3<f32>(2.4))"
            } else {
                "vec3<f32>(bt709_inverse_oetf(c.r), bt709_inverse_oetf(c.g), bt709_inverse_oetf(c.b))"
            };
            pipeline(
                "canvas to linear",
                full_screen(
                    &format!(
                        "@fragment fn fs(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {{
    let v = textureLoad(src, vec2<i32>(pos.xy), 0);
    if (v.a <= 0.0) {{ return vec4<f32>(0.0); }}
    let c = v.rgb / v.a;
    return vec4<f32>({decode} * v.a, v.a);
}}"
                    ),
                    "",
                ),
                None,
            )
        };
        let to_frame = |from_linear: bool| {
            let code = full_screen(
                &format!(
                    "fn q(v: f32) -> u32 {{ return u32(clamp(ceil(4096.0 + v * 56064.0 + select(-0.001, 0.01, v > 0.0)), 0.0, 65535.0)); }}\nfn qa(v: f32) -> u32 {{ return u32(clamp(round(v * 65535.0), 0.0, 65535.0)); }}
@fragment fn fs(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<u32> {{
    let v = textureLoad(src, vec2<i32>(pos.xy), 0);
    let a = clamp(v.a, 0.0, 1.0);
    var c = v.rgb;
    if ({from_linear}) {{
        let s = select(v.rgb / v.a, vec3<f32>(0.0), v.a <= 0.0);
        c = vec3<f32>(bt709_oetf(s.r), bt709_oetf(s.g), bt709_oetf(s.b)) * a;
    }}
    return vec4<u32>(q(c.r), q(c.g), q(c.b), qa(a));
}}"
                ),
                "",
            );
            let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("canvas to frame"),
                source: wgpu::ShaderSource::Wgsl(code.into()),
            });
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("canvas to frame"),
                layout: Some(&layout),
                vertex: wgpu::VertexState {
                    module: &module,
                    entry_point: Some("vs"),
                    buffers: &[],
                    compilation_options: Default::default(),
                },
                fragment: Some(wgpu::FragmentState {
                    module: &module,
                    entry_point: Some("fs"),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: wgpu::TextureFormat::Rgba16Uint,
                        blend: None,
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
        Canvas {
            sweep: crate::sweep::Sweep::new(gpu),
            passage: crate::passage::Passage::new(gpu),
            to_frame: [to_frame(true), to_frame(false)],
            frames: Default::default(),
            mix,
            linear: [to_linear(false), to_linear(true)],
            tex_layout,
            enc_layout,
            encode: Default::default(),
            enc_pipeline_layout,
        }
    }

    fn source(&self, gpu: &Gpu, tex: &wgpu::Texture) -> wgpu::BindGroup {
        let view = tex.create_view(&Default::default());
        gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("canvas source"),
            layout: &self.tex_layout,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view) }],
        })
    }

    fn pass(
        gpu: &Gpu,
        target: &wgpu::Texture,
        pipeline: &wgpu::RenderPipeline,
        binds: &[&wgpu::BindGroup],
        constant: Option<f64>,
        load: bool,
    ) -> wgpu::SubmissionIndex {
        let view = target.create_view(&Default::default());
        let mut encoder = gpu.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("canvas") });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("canvas"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: if load { wgpu::LoadOp::Load } else { wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT) },
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(pipeline);
            for (i, b) in binds.iter().enumerate() {
                pass.set_bind_group(i as u32, *b, &[]);
            }
            if let Some(c) = constant {
                pass.set_blend_constant(wgpu::Color { r: c, g: c, b: c, a: c });
            }
            pass.draw(0..3, 0..1);
        }
        gpu.submit([encoder.finish()])
    }

    /// `dst = src · weight + dst · (1 − weight)`: a dissolve between two composites of the same
    /// size (`dst` holds the incoming picture, `src` the outgoing one at `weight = 1 − p`).
    pub fn mix(
        &self,
        gpu: &Gpu,
        dst: &wgpu::Texture,
        src: &wgpu::Texture,
        weight: f64,
    ) -> Result<wgpu::SubmissionIndex> {
        same_size(dst, src)?;
        let scopes = crate::convert::Scopes::push(gpu);
        let bind = self.source(gpu, src);
        let s = Self::pass(gpu, dst, &self.mix, &[&bind], Some(weight.clamp(0.0, 1.0)), true);
        scopes.pop()?;
        Ok(s)
    }

    /// Replaces `dst` by `src` where `edge` keeps it (behind a moving edge): a wipe, a push or a
    /// slide between two composites. Where the edge does not reach, nothing changes, to the bit.
    pub fn sweep(
        &self,
        gpu: &Gpu,
        dst: &wgpu::Texture,
        src: &wgpu::Texture,
        edge: &crate::composite::EdgeMask,
    ) -> Result<()> {
        same_size(dst, src)?;
        self.sweep.run(gpu, dst, src, edge)
    }

    /// Copies `src` into `dst` (same size and format).
    pub fn copy(&self, gpu: &Gpu, dst: &wgpu::Texture, src: &wgpu::Texture) -> Result<wgpu::SubmissionIndex> {
        same_size(dst, src)?;
        let scopes = crate::convert::Scopes::push(gpu);
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        encoder.copy_texture_to_texture(src.as_image_copy(), dst.as_image_copy(), src.size());
        let s = gpu.submit([encoder.finish()]);
        scopes.pop()?;
        Ok(s)
    }

    /// Writes `src` (a signal-domain composite) into `dst` as premultiplied linear light.
    pub fn to_linear(
        &self,
        gpu: &Gpu,
        src: &wgpu::Texture,
        dst: &wgpu::Texture,
        encoding: Encoding,
    ) -> Result<wgpu::SubmissionIndex> {
        same_size(dst, src)?;
        if encoding == Encoding::Linear {
            return self.copy(gpu, dst, src);
        }
        let scopes = crate::convert::Scopes::push(gpu);
        let bind = self.source(gpu, src);
        let pipeline = &self.linear[(encoding == Encoding::SignalDisplay) as usize];
        let s = Self::pass(gpu, dst, pipeline, &[&bind], None, false);
        scopes.pop()?;
        Ok(s)
    }

    /// Turns a composite back into a frame the compositor draws like any source: 16-bit
    /// premultiplied R'G'B'A, BT.709 (a nested sequence's picture placed in its parent). R'G'B'
    /// use the 16-bit "limited" scale (0 at code 4096, 1 at 60160), so values below black and
    /// above white (to −7 % and +109 %) pass through as they would drawn directly; alpha is full
    /// range. A signal composite is stored as it is; a linear one is encoded with the BT.709
    /// OETF. Codes above black are rounded strictly up (by at least 0.01 and at most 1.01 of a
    /// code: the reader's f32 `1/56064` scale must not land a whole code, such as white's 60160,
    /// just below its value); black and below are rounded up as they are (0 stays exactly 0),
    /// so a frame drawn back on the signal lands on the same 16-bit float values as the composite
    /// held (a float target keeps the value at or below what is written). The frame's texture comes
    /// from a pool and goes back to it when the frame drops. Does not wait for the GPU.
    pub fn to_frame(&self, gpu: &Gpu, src: &wgpu::Texture, encoding: Encoding) -> Result<crate::GpuFrame> {
        self.to_frame_in(gpu, src, encoding, splice_media::Primaries::Bt709, splice_media::Transfer::Bt709)
    }

    /// As [`Canvas::to_frame`], for a signal composite in other primaries and with another
    /// curve (an HDR programme's PQ or HLG in BT.2020): the frame is tagged with them, so drawn
    /// back into that programme it passes through unchanged.
    pub fn to_frame_in(
        &self,
        gpu: &Gpu,
        src: &wgpu::Texture,
        encoding: Encoding,
        primaries: splice_media::Primaries,
        transfer: splice_media::Transfer,
    ) -> Result<crate::GpuFrame> {
        if src.format() != TARGET_FORMAT {
            return Err(Error::Unsupported("a composite must be Rgba16Float".into()));
        }
        let scopes = crate::convert::Scopes::push(gpu);
        let plane = crate::upload::render_texture(
            gpu,
            &self.frames,
            wgpu::TextureFormat::Rgba16Uint,
            src.width(),
            src.height(),
        );
        let bind = self.source(gpu, src);
        let pipeline = &self.to_frame[(encoding != Encoding::Linear) as usize];
        let submission = Self::pass_uint(gpu, &plane.texture, pipeline, &bind);
        scopes.pop()?;
        let layout = splice_media::frame::layout_of(splice_media::Pixel::RGBA64LE)
            .ok_or_else(|| Error::Unsupported("no RGBA64 layout".into()))?;
        let color = splice_media::ColorInfo {
            matrix: Matrix::Rgb,
            range: Range::Limited,
            primaries,
            transfer,
            chroma_location: splice_media::ChromaLocation::Left,
            guessed: Default::default(),
            overridden: Default::default(),
        };
        Ok(crate::GpuFrame::rendered(gpu, plane, layout, color, splice_media::AlphaMode::Premultiplied, submission))
    }

    fn pass_uint(
        gpu: &Gpu,
        target: &wgpu::Texture,
        pipeline: &wgpu::RenderPipeline,
        bind: &wgpu::BindGroup,
    ) -> wgpu::SubmissionIndex {
        let view = target.create_view(&Default::default());
        let mut encoder = gpu.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("canvas") });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("canvas to frame"),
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
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, bind, &[]);
            pass.draw(0..3, 0..1);
        }
        gpu.submit([encoder.finish()])
    }

    fn encode_pipeline(
        &mut self,
        gpu: &Gpu,
        (alpha, lw, lh, chroma): (bool, u8, u8, bool),
        rgb: Option<bool>,
    ) -> &wgpu::RenderPipeline {
        let key = (alpha, lw, lh, chroma, rgb);
        if !self.encode.contains_key(&key) {
            let mut body = String::new();
            let _ = writeln!(
                body,
                "fn rgb_at(p: vec2<i32>) -> vec4<f32> {{
    let size = vec2<i32>(i32(e.m.y), i32(e.m.z));
    let v = textureLoad(src, clamp(p, vec2<i32>(0), size - vec2<i32>(1)), 0);
    var c = select(v.rgb / v.a, vec3<f32>(0.0), v.a <= 0.0);
    if (e.m.w == 0.0) {{ c = vec3<f32>(bt709_oetf(c.r), bt709_oetf(c.g), bt709_oetf(c.b)); }}
    if (e.m.w == 2.0) {{ c = sign(c) * pow(abs(c), vec3<f32>(1.0 / 2.4)); }}
    return vec4<f32>(c, clamp(v.a, 0.0, 1.0));
}}
fn q(v: f32) -> u32 {{ return u32(clamp(round(v), 0.0, e.m.x)); }}"
            );
            if let Some(float) = rgb {
                // G and A, then B and R.
                let take = if chroma { "vec2<f32>(c.b, c.r)" } else { "vec2<f32>(c.g, c.a)" };
                let value = if float {
                    "let p = textureLoad(src, vec2<i32>(pos.xy), 0);
    var c = p;
    if (e.m.w != 0.0 && p.a > 0.0) {
        let s = p.rgb / p.a;
        let bt709 = vec3<f32>(bt709_inverse_oetf(s.r), bt709_inverse_oetf(s.g), bt709_inverse_oetf(s.b));
        c = vec4<f32>(select(bt709, sign(s) * pow(abs(s), vec3<f32>(2.4)), e.m.w == 2.0) * p.a, p.a);
    }"
                } else {
                    "let c = rgb_at(vec2<i32>(pos.xy));"
                };
                let code = if float {
                    "let w = pack2x16float(v); return vec2<u32>(w & 0xffffu, w >> 16u);"
                } else {
                    "return vec2<u32>(q(v.x * e.m.x), q(v.y * e.m.x));"
                };
                let _ = writeln!(
                    body,
                    "@fragment fn fs(@builtin(position) pos: vec4<f32>) -> @location(0) vec2<u32> {{
    {value}
    let v = {take};
    {code}
}}"
                );
            } else if chroma {
                // One chroma sample from its luma footprint: [1 2 1] / 4 across, centred on the
                // co-sited (left) luma column, and the two rows' mean down for 4:2:0.
                let fx = 1i32 << lw;
                let fy = 1i32 << lh;
                let _ = writeln!(
                    body,
                    "@fragment fn fs(@builtin(position) pos: vec4<f32>) -> @location(0) vec2<u32> {{
    let base = vec2<i32>(pos.xy) * vec2<i32>({fx}, {fy});
    var acc = vec3<f32>(0.0);
    var wsum = 0.0;
    for (var j = 0; j < {fy}; j++) {{"
                );
                if fx > 1 {
                    let _ = writeln!(
                        body,
                        "        for (var i = -1; i <= 1; i++) {{
            let w = select(1.0, 2.0, i == 0);
            acc += rgb_at(base + vec2<i32>(i, j)).rgb * w;
            wsum += w;
        }}"
                    );
                } else {
                    let _ = writeln!(body, "        acc += rgb_at(base + vec2<i32>(0, j)).rgb; wsum += 1.0;");
                }
                let _ = writeln!(
                    body,
                    "    }}
    let c = acc / wsum;
    let y = dot(e.k.xyz, c);
    let cb = (c.b - y) * e.k.w;
    let cr = (c.r - y) * e.k2.x;
    return vec2<u32>(q(e.q.z + cb * e.q.w), q(e.q.z + cr * e.q.w));
}}"
                );
            } else {
                let _ = writeln!(
                    body,
                    "@fragment fn fs(@builtin(position) pos: vec4<f32>) -> @location(0) vec2<u32> {{
    let v = rgb_at(vec2<i32>(pos.xy));
    let y = dot(e.k.xyz, v.rgb);
    return vec2<u32>(q(e.q.x + y * e.q.y), q(v.a * e.m.x));
}}"
                );
            }
            let uniforms = "struct E { k: vec4<f32>, k2: vec4<f32>, q: vec4<f32>, m: vec4<f32> }\n@group(1) @binding(0) var<uniform> e: E;";
            let code = full_screen(&body, uniforms);
            let module = gpu.device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("canvas encode"),
                source: wgpu::ShaderSource::Wgsl(code.into()),
            });
            let pipeline = gpu.device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("canvas encode"),
                layout: Some(&self.enc_pipeline_layout),
                vertex: wgpu::VertexState {
                    module: &module,
                    entry_point: Some("vs"),
                    buffers: &[],
                    compilation_options: Default::default(),
                },
                fragment: Some(wgpu::FragmentState {
                    module: &module,
                    entry_point: Some("fs"),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: wgpu::TextureFormat::Rg16Uint,
                        blend: None,
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                    compilation_options: Default::default(),
                }),
                primitive: Default::default(),
                depth_stencil: None,
                multisample: Default::default(),
                multiview_mask: None,
                cache: None,
            });
            self.encode.insert(key, pipeline);
        }
        &self.encode[&key]
    }

    /// Converts a composite into integer Y'CbCr(A) planes with `matrix` and `range` at
    /// `format`'s depth and subsampling, and reads them back (waits for the GPU). Colour is
    /// unpremultiplied first; a linear composite is encoded with the BT.709 OETF. Chroma is
    /// filtered [1 2 1]/4 across (co-sited left, as BT.709 and MPEG-2 site 4:2:2 and 4:2:0) and
    /// averaged over the two rows of 4:2:0.
    ///
    /// [`Matrix::Rgb`] (full range, 4:4:4): the R'G'B' signal itself, G in the first plane, B and R
    /// in the next two; or the light ([`PlaneFormat::float`]).
    pub fn to_planes(
        &mut self,
        gpu: &Gpu,
        src: &wgpu::Texture,
        encoding: Encoding,
        matrix: Matrix,
        range: Range,
        format: PlaneFormat,
    ) -> Result<Planes> {
        self.to_planes_submit(gpu, src, encoding, matrix, range, format)?.wait(gpu)
    }

    /// As [`Canvas::to_planes`], without waiting: the conversion and the copy into a read-back
    /// buffer are submitted, and [`PendingPlanes::wait`] collects the planes later. An export
    /// submits frame N's planes, renders frame N + 1, and only then waits for N, so the GPU's
    /// conversion and the copy overlap the CPU's work on the next frame. `src` may be drawn
    /// into again straight away: the GPU runs submissions in order.
    pub fn to_planes_submit(
        &mut self,
        gpu: &Gpu,
        src: &wgpu::Texture,
        encoding: Encoding,
        matrix: Matrix,
        range: Range,
        format: PlaneFormat,
    ) -> Result<PendingPlanes> {
        let whole = (range, format.log2_chroma_w, format.log2_chroma_h) == (Range::Full, 0, 0);
        let rgb = (matrix == Matrix::Rgb && whole).then_some(format.float);
        let (kr, kb) = match rgb {
            Some(_) => (0.0, 0.0),
            None if format.float => return Err(Error::Unsupported("light in a Y'CbCr matrix".into())),
            None => {
                matrix.coefficients().ok_or_else(|| Error::Unsupported(format!("encoding to the {matrix:?} matrix")))?
            }
        };
        let kg = 1.0 - kr - kb;
        let d = format.depth as i32;
        if !(8..=16).contains(&d) {
            return Err(Error::Unsupported(format!("{d}-bit planes")));
        }
        let k = 2f64.powi(d - 8);
        let max = ((1u32 << d) - 1) as f64;
        let (yo, ys, co, cs) = match range {
            Range::Limited => (16.0 * k, 219.0 * k, 128.0 * k, 224.0 * k),
            Range::Full => (0.0, max, 2f64.powi(d - 1), max),
        };
        let (w, h) = (src.width(), src.height());
        let mode = match encoding {
            Encoding::Linear => 0.0,
            Encoding::Signal => 1.0,
            Encoding::SignalDisplay => 2.0,
        };
        let params = EncodeParams {
            k: [kr as f32, kg as f32, kb as f32, (1.0 / (2.0 * (1.0 - kb))) as f32],
            k2: [(1.0 / (2.0 * (1.0 - kr))) as f32, 0.0, 0.0, 0.0],
            q: [yo as f32, ys as f32, co as f32, cs as f32],
            m: [max as f32, w as f32, h as f32, mode],
        };
        // Both planes are read back into one buffer: say so now if the card cannot make it.
        let rows = |tw: u32| (u64::from(tw) * 4).div_ceil(256) * 256;
        let (cw, ch) = (w.div_ceil(1 << format.log2_chroma_w), h.div_ceil(1 << format.log2_chroma_h));
        gpu.check_buffer(rows(w) * u64::from(h) + rows(cw) * u64::from(ch), "reading these planes back")?;
        let scopes = crate::convert::Scopes::push(gpu);
        let result = {
            let uniform = gpu.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("canvas encode"),
                size: std::mem::size_of::<EncodeParams>() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            gpu.queue.write_buffer(&uniform, 0, bytemuck::bytes_of(&params));
            let ubind = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("canvas encode"),
                layout: &self.enc_layout,
                entries: &[wgpu::BindGroupEntry { binding: 0, resource: uniform.as_entire_binding() }],
            });
            let sbind = self.source(gpu, src);
            let target = |tw, th| {
                gpu.device.create_texture(&wgpu::TextureDescriptor {
                    label: Some("planes"),
                    size: wgpu::Extent3d { width: tw, height: th, depth_or_array_layers: 1 },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: wgpu::TextureFormat::Rg16Uint,
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                    view_formats: &[],
                })
            };
            let ya = target(w, h);
            let cc = target(cw, ch);
            let p = self.encode_pipeline(gpu, (format.alpha, 0, 0, false), rgb).clone();
            Self::pass(gpu, &ya, &p, &[&sbind, &ubind], None, false);
            let p = self
                .encode_pipeline(gpu, (format.alpha, format.log2_chroma_w, format.log2_chroma_h, true), rgb)
                .clone();
            Self::pass(gpu, &cc, &p, &[&sbind, &ubind], None, false);
            // Both read back with one copy submission and one wait.
            let read = submit_rg16_pair(gpu, &ya, &cc);
            PendingPlanes { read, width: w, height: h, format }
        };
        scopes.pop()?;
        Ok(result)
    }
}

pub(crate) fn same_size(a: &wgpu::Texture, b: &wgpu::Texture) -> Result<()> {
    if a.size() != b.size() || a.format() != TARGET_FORMAT || b.format() != TARGET_FORMAT {
        return Err(Error::Unsupported("canvas textures must be Rgba16Float of the same size".into()));
    }
    Ok(())
}

/// De-interleaves a texture's rows of (first, second) codes into `first` and, when asked, `second`:
/// both without padding, from the memory the graphics card wrote.
fn split(rows: &[u8], row: usize, w: usize, first: &mut [u16], second: Option<&mut [u16]>) {
    let code = |b: [u8; 2]| u16::from_le_bytes(b);
    let rows = rows.chunks(row).map(|r| r[..w * 4].as_chunks::<4>().0);
    match second {
        Some(second) => {
            for ((r, a), b) in rows.zip(first.chunks_exact_mut(w)).zip(second.chunks_exact_mut(w)) {
                for ((p, a), b) in r.iter().zip(a).zip(b) {
                    (*a, *b) = (code([p[0], p[1]]), code([p[2], p[3]]));
                }
            }
        }
        None => {
            for (r, a) in rows.zip(first.chunks_exact_mut(w)) {
                for (p, a) in r.iter().zip(a) {
                    *a = code([p[0], p[1]]);
                }
            }
        }
    }
}

/// Planes being converted and copied for read-back ([`Canvas::to_planes_submit`]).
pub struct PendingPlanes {
    read: PendingPair,
    width: u32,
    height: u32,
    format: PlaneFormat,
}

impl PendingPlanes {
    /// Waits for the GPU and returns the planes.
    pub fn wait(self, gpu: &Gpu) -> Result<Planes> {
        let (w, h, format) = (self.width, self.height, self.format);
        let (cw, ch) = (w.div_ceil(1 << format.log2_chroma_w), h.div_ceil(1 << format.log2_chroma_h));
        let n = (w * h) as usize;
        let (mut y, mut a) = (vec![0u16; n], vec![0u16; if format.alpha { n } else { 0 }]);
        let (mut cb, mut cr) = (vec![0u16; (cw * ch) as usize], vec![0u16; (cw * ch) as usize]);
        self.read.wait(gpu, |luma, chroma| {
            split(luma.0, luma.1, w as usize, &mut y, format.alpha.then_some(&mut a[..]));
            split(chroma.0, chroma.1, cw as usize, &mut cb, Some(&mut cr[..]));
        })?;
        Ok(Planes { width: w, height: h, format, y, cb, cr, a })
    }
}

/// Two `Rg16Uint` textures being copied into one mapped buffer.
struct PendingPair {
    buffer: wgpu::Buffer,
    submission: wgpu::SubmissionIndex,
    rx: std::sync::mpsc::Receiver<std::result::Result<(), wgpu::BufferAsyncError>>,
    /// (height, offset, bytes per row) of each texture in the buffer.
    parts: [(u32, u64, u64); 2],
}

impl PendingPair {
    /// Waits for them, and hands over the bytes of each and how many a row has.
    fn wait(self, gpu: &Gpu, take: impl FnOnce((&[u8], usize), (&[u8], usize))) -> Result<()> {
        gpu.wait_for(&self.submission)?;
        self.rx.recv().map_err(|e| Error::Map(e.to_string()))?.map_err(|e| Error::Map(e.to_string()))?;
        let slice = self.buffer.slice(..);
        let data = slice.get_mapped_range().map_err(|e| Error::Map(format!("{e:?}")))?;
        let part = |(height, offset, row): (u32, u64, u64)| {
            (&data[offset as usize..(offset + row * u64::from(height)) as usize], row as usize)
        };
        take(part(self.parts[0]), part(self.parts[1]));
        drop(data);
        self.buffer.unmap();
        Ok(())
    }
}

/// Copies two `Rg16Uint` textures into one buffer and asks for it to be mapped.
fn submit_rg16_pair(gpu: &Gpu, a: &wgpu::Texture, b: &wgpu::Texture) -> PendingPair {
    let layout = |t: &wgpu::Texture| ((t.width() as u64 * 4).div_ceil(256) * 256, t.height() as u64);
    let (ra, ha) = layout(a);
    let (rb, hb) = layout(b);
    let buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("planes readback"),
        size: ra * ha + rb * hb,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    for (tex, offset, row) in [(a, 0, ra), (b, ra * ha, rb)] {
        encoder.copy_texture_to_buffer(
            tex.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset,
                    bytes_per_row: Some(row as u32),
                    rows_per_image: Some(tex.height()),
                },
            },
            wgpu::Extent3d { width: tex.width(), height: tex.height(), depth_or_array_layers: 1 },
        );
    }
    let submission = gpu.submit([encoder.finish()]);
    let (tx, rx) = std::sync::mpsc::channel();
    buffer.slice(..).map_async(wgpu::MapMode::Read, move |r| {
        let _ = tx.send(r);
    });
    PendingPair { buffer, submission, rx, parts: [(a.height(), 0, ra), (b.height(), ra * ha, rb)] }
}
