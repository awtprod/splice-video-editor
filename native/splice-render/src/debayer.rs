//! Camera RAW develop on the GPU: a Bayer plane in, 16-bit R'G'B' out, as a [`GpuFrame`] the
//! compositor draws like any other source.
//!
//! Two fragment passes per frame (one below full resolution) do the whole reference pipeline (`splice_raw::develop`) in
//! 32-bit float: black and white levels per CFA position, white balance × exposure gains,
//! clamp, demosaic — **Malvar-He-Cutler (2004)** 5×5 gradient-corrected linear filters at full
//! resolution (bilinear on the two-pixel border), or one 2×2 superpixel per output pixel at
//! half, quarter and eighth resolution — highlight recovery, the camera → working-gamut matrix,
//! and the output curve through the same 65,536-entry table the reference uses. Malvar-He-Cutler
//! is the reference's own full-resolution algorithm, so the GPU result is the reference's to
//! float rounding (tested against the CPU developer, itself tested against the reference).
//!
//! The output is `Rgba16Uint` holding the encoded signal (alpha opaque), tagged as full-range
//! RGB with BT.709 primaries and transfer: exactly what the reference's developer hands its
//! encoder (`rgb48le` in a BT.709-tagged intermediate), so the composite after it — and the
//! colour chain that follows — treats a developed RAW frame as the reference does.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use splice_media::{ColorInfo, Pixel, frame::layout_of};
use splice_raw::develop::{Develop, Plane};

use crate::upload::{GpuFrame, PlaneTexture, TexturePool};
use crate::{Error, Gpu, Result};

const SHADER: &str = r#"
struct P {
    black: vec4<f32>,
    scale: vec4<f32>,
    m0: vec4<f32>,
    m1: vec4<f32>,
    m2: vec4<f32>,
    clip: vec4<f32>,
    kinds: vec4<u32>,
    pos: vec4<u32>,
    size: vec4<u32>,
};
@group(0) @binding(0) var bayer: texture_2d<u32>;
@group(0) @binding(1) var lut: texture_2d<u32>;
@group(0) @binding(2) var<uniform> p: P;
@group(0) @binding(3) var linear: texture_2d<f32>;

@vertex
fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let x = f32(i32(i) / 2) * 4.0 - 1.0;
    let y = f32(i32(i) % 2) * 4.0 - 1.0;
    return vec4<f32>(x, y, 0.0, 1.0);
}

fn raw(x: i32, y: i32) -> f32 {
    return f32(textureLoad(bayer, vec2<i32>(x, y), 0).r);
}

fn site(k: u32, x0: i32, y0: i32) -> f32 {
    return raw(x0 + i32(k & 1u), y0 + i32(k >> 1u)) - p.black[k];
}

fn encode(v_in: vec3<f32>) -> vec4<u32> {
    var v = max(v_in, vec3<f32>(0.0));
    if (p.clip.w > 0.5) {
        let c = vec3<bool>(v.r >= p.clip.r, v.g >= p.clip.g, v.b >= p.clip.b);
        let n = u32(c.r) + u32(c.g) + u32(c.b);
        if (n == 3u) {
            v = vec3<f32>(max(max(v.r, v.g), v.b));
        } else if (n > 0u) {
            let un = select(v.r, 0.0, c.r) + select(v.g, 0.0, c.g) + select(v.b, 0.0, c.b);
            let avg = un / f32(3u - n);
            let goal = max(max(max(v.r, v.g), v.b), avg);
            let mixv = select(0.85, 0.65, n == 1u);
            v = v + (vec3<f32>(goal) - v) * mixv;
        }
    }
    let o = vec3<f32>(dot(p.m0.xyz, v), dot(p.m1.xyz, v), dot(p.m2.xyz, v));
    let i = vec3<u32>(floor(clamp(o, vec3<f32>(0.0), vec3<f32>(1.0)) * 65535.0 + 0.5));
    let r = textureLoad(lut, vec2<u32>(i.r & 255u, i.r >> 8u), 0).r;
    let g = textureLoad(lut, vec2<u32>(i.g & 255u, i.g >> 8u), 0).r;
    let b = textureLoad(lut, vec2<u32>(i.b & 255u, i.b >> 8u), 0).r;
    return vec4<u32>(r, g, b, 65535u);
}

// Pass 1 at full resolution: each photosite linearised and white balanced (clamped at 0).
@fragment
fn fs_lin(@builtin(position) frag: vec4<f32>) -> @location(0) f32 {
    let x = i32(frag.x);
    let y = i32(frag.y);
    let k = u32((y & 1) * 2 + (x & 1));
    return max((raw(x, y) - p.black[k]) * p.scale[k], 0.0);
}

fn lin(x: i32, y: i32) -> f32 {
    return textureLoad(linear, vec2<i32>(x, y), 0).r;
}

// Pass 2: Malvar-He-Cutler on the linear plane, then highlights, matrix and curve.
@fragment
fn fs_mhc(@builtin(position) frag: vec4<f32>) -> @location(0) vec4<u32> {
    let x = i32(frag.x);
    let y = i32(frag.y);
    let w = i32(p.size.x);
    let h = i32(p.size.y);
    let kind = p.kinds[u32((y & 1) * 2 + (x & 1))];
    let c = lin(x, y);
    var rgb: vec3<f32>;
    if (x >= 2 && y >= 2 && x + 3 <= w && y + 3 <= h) {
        let l1 = lin(x - 1, y); let r1 = lin(x + 1, y); let u1 = lin(x, y - 1); let d1 = lin(x, y + 1);
        let l2 = lin(x - 2, y); let r2 = lin(x + 2, y); let u2 = lin(x, y - 2); let d2 = lin(x, y + 2);
        let ul = lin(x - 1, y - 1); let ur = lin(x + 1, y - 1); let dl = lin(x - 1, y + 1); let dr = lin(x + 1, y + 1);
        let cross = (4.0 * c + 2.0 * (u1 + d1 + l1 + r1) - (u2 + d2 + l2 + r2)) * 0.125;
        let diag = (6.0 * c + 2.0 * (ul + ur + dl + dr) - 1.5 * (u2 + d2 + l2 + r2)) * 0.125;
        let horiz = (5.0 * c + 4.0 * (l1 + r1) - (ul + ur + dl + dr + l2 + r2) + 0.5 * (u2 + d2)) * 0.125;
        let vert = (5.0 * c + 4.0 * (u1 + d1) - (ul + ur + dl + dr + u2 + d2) + 0.5 * (l2 + r2)) * 0.125;
        if (kind == 0u) { rgb = vec3<f32>(c, cross, diag); }
        else if (kind == 3u) { rgb = vec3<f32>(diag, cross, c); }
        else if (kind == 1u) { rgb = vec3<f32>(horiz, c, vert); }
        else { rgb = vec3<f32>(vert, c, horiz); }
    } else {
        let xm = select(x + 1, x - 1, x > 0);
        let xp = select(x - 1, x + 1, x + 1 < w);
        let ym = select(y + 1, y - 1, y > 0);
        let yp = select(y - 1, y + 1, y + 1 < h);
        let plus = 0.25 * (lin(xm, y) + lin(xp, y) + lin(x, ym) + lin(x, yp));
        let crossv = 0.25 * (lin(xm, ym) + lin(xp, ym) + lin(xm, yp) + lin(xp, yp));
        let horiz = 0.5 * (lin(xm, y) + lin(xp, y));
        let vert = 0.5 * (lin(x, ym) + lin(x, yp));
        if (kind == 0u) { rgb = vec3<f32>(c, plus, crossv); }
        else if (kind == 3u) { rgb = vec3<f32>(crossv, plus, c); }
        else if (kind == 1u) { rgb = vec3<f32>(horiz, c, vert); }
        else { rgb = vec3<f32>(vert, c, horiz); }
    }
    return encode(rgb);
}

// Half, quarter, eighth: one 2×2 superpixel per output pixel, straight from the plane.
@fragment
fn fs_super(@builtin(position) frag: vec4<f32>) -> @location(0) vec4<u32> {
    let step = i32(p.size.z);
    let x0 = i32(frag.x) * step;
    let y0 = i32(frag.y) * step;
    let rv = site(p.pos.x, x0, y0) * p.scale[p.pos.x];
    let gv = site(p.pos.y, x0, y0) * p.scale[p.pos.y] + site(p.pos.z, x0, y0) * p.scale[p.pos.z];
    let bv = site(p.pos.w, x0, y0) * p.scale[p.pos.w];
    return encode(vec3<f32>(rv, gv, bv));
}
"#;

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Params {
    black: [f32; 4],
    scale: [f32; 4],
    m0: [f32; 4],
    m1: [f32; 4],
    m2: [f32; 4],
    clip: [f32; 4],
    kinds: [u32; 4],
    pos: [u32; 4],
    size: [u32; 4],
}

fn params(d: &Develop) -> Params {
    let (r, g1, g2, b) = d.positions();
    let mut scale = [0f32; 4];
    for (k, s) in scale.iter_mut().enumerate() {
        let gain = if d.step > 1 {
            // Superpixels sum the two greens at half weight each.
            if k == g1 || k == g2 { d.gains[1] * 0.5 } else { d.gains[d.cfa[k] as usize] }
        } else {
            d.gains[d.cfa[k] as usize]
        };
        *s = (d.inv_span[k] * gain) as f32;
    }
    let row = |i: usize| [d.matrix[i][0] as f32, d.matrix[i][1] as f32, d.matrix[i][2] as f32, 0.0];
    let clip = match d.highlight {
        Some(c) => [c[0] as f32, c[1] as f32, c[2] as f32, 1.0],
        None => [0.0; 4],
    };
    let k = d.kinds();
    Params {
        black: d.black.map(|v| v as f32),
        scale,
        m0: row(0),
        m1: row(1),
        m2: row(2),
        clip,
        kinds: [k[0] as u32, k[1] as u32, k[2] as u32, k[3] as u32],
        pos: [r as u32, g1 as u32, g2 as u32, b as u32],
        size: [d.width, d.height, d.step, d.out_width],
    }
}

/// How long the last develop took on the CPU side.
#[derive(Clone, Copy, Debug, Default, serde::Serialize)]
pub struct DebayerTimings {
    /// Copying the Bayer plane to the GPU (queue write).
    pub upload_ms: f64,
    /// Recording and submitting the develop pass.
    pub submit_ms: f64,
}

/// The GPU developer. One per device.
pub struct Debayer {
    /// Full resolution: linearise, then Malvar-He-Cutler.
    lin: wgpu::RenderPipeline,
    mhc: wgpu::RenderPipeline,
    /// Below full resolution: superpixels.
    sup: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    /// Bound as the linear plane where a pass does not read it.
    dummy: wgpu::Texture,
    luts: HashMap<String, wgpu::Texture>,
    pool: Arc<Mutex<TexturePool>>,
    pub last: DebayerTimings,
}

impl Debayer {
    pub fn new(gpu: &Gpu) -> Result<Debayer> {
        let scopes = crate::convert::Scopes::push(gpu);
        let module = gpu.device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("debayer"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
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
        let layout = gpu.device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("debayer"),
            entries: &[
                tex(0),
                tex(1),
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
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
        let pl = gpu.device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("debayer"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipeline = |entry: &str, format: wgpu::TextureFormat| {
            gpu.device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(entry),
                layout: Some(&pl),
                vertex: wgpu::VertexState {
                    module: &module,
                    entry_point: Some("vs"),
                    compilation_options: Default::default(),
                    buffers: &[],
                },
                fragment: Some(wgpu::FragmentState {
                    module: &module,
                    entry_point: Some(entry),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format,
                        blend: None,
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                primitive: Default::default(),
                depth_stencil: None,
                multisample: Default::default(),
                multiview_mask: None,
                cache: None,
            })
        };
        let lin = pipeline("fs_lin", wgpu::TextureFormat::R32Float);
        let mhc = pipeline("fs_mhc", wgpu::TextureFormat::Rgba16Uint);
        let sup = pipeline("fs_super", wgpu::TextureFormat::Rgba16Uint);
        let dummy = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("debayer dummy"),
            size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::R32Float,
            usage: wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        scopes.pop()?;
        Ok(Debayer {
            lin,
            mhc,
            sup,
            layout,
            dummy,
            luts: HashMap::new(),
            pool: Arc::default(),
            last: DebayerTimings::default(),
        })
    }

    fn lut(&mut self, gpu: &Gpu, d: &Develop) -> wgpu::Texture {
        if let Some(t) = self.luts.get(&d.gamma) {
            return t.clone();
        }
        let t = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("raw curve"),
            size: wgpu::Extent3d { width: 256, height: 256, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::R16Uint,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        gpu.queue.write_texture(
            t.as_image_copy(),
            bytemuck::cast_slice(d.lut.as_slice()),
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(512), rows_per_image: Some(256) },
            wgpu::Extent3d { width: 256, height: 256, depth_or_array_layers: 1 },
        );
        self.luts.insert(d.gamma.clone(), t.clone());
        t
    }

    fn texture(
        &self,
        gpu: &Gpu,
        format: wgpu::TextureFormat,
        w: u32,
        h: u32,
        usage: wgpu::TextureUsages,
    ) -> PlaneTexture {
        crate::upload::pooled_texture(&self.pool, gpu, (format, w, h), usage)
    }

    /// Develops `plane` with `d` into a new frame (submitted, not waited for).
    pub fn develop(&mut self, gpu: &Gpu, plane: &Plane, d: &Develop, frame_number: u64) -> Result<GpuFrame> {
        let (w, h) = (d.width, d.height);
        if plane.width != w || plane.height != h || plane.data.len() < (w * h) as usize {
            return Err(Error::Unsupported(format!(
                "a {}x{} Bayer plane for a {w}x{h} develop",
                plane.width, plane.height
            )));
        }
        crate::convert::check_size(gpu, w, h)?;
        crate::convert::check_size(gpu, d.out_width, d.out_height)?;
        let scopes = crate::convert::Scopes::push(gpu);
        let t0 = std::time::Instant::now();
        let input = self.texture(
            gpu,
            wgpu::TextureFormat::R16Uint,
            w,
            h,
            wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        );
        gpu.queue.write_texture(
            input.texture.as_image_copy(),
            bytemuck::cast_slice(&plane.data[..(w * h) as usize]),
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(w * 2), rows_per_image: Some(h) },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
        let upload_ms = t0.elapsed().as_secs_f64() * 1e3;
        let t1 = std::time::Instant::now();
        let lut = self.lut(gpu, d);
        let output = self.texture(
            gpu,
            wgpu::TextureFormat::Rgba16Uint,
            d.out_width,
            d.out_height,
            wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::COPY_SRC,
        );
        let uniform = wgpu::util::DeviceExt::create_buffer_init(
            &gpu.device,
            &wgpu::util::BufferInitDescriptor {
                label: Some("debayer params"),
                contents: bytemuck::bytes_of(&params(d)),
                usage: wgpu::BufferUsages::UNIFORM,
            },
        );
        let in_view = input.texture.create_view(&Default::default());
        let lut_view = lut.create_view(&Default::default());
        let bind = |linear: &wgpu::TextureView| {
            gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("debayer"),
                layout: &self.layout,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&in_view) },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&lut_view) },
                    wgpu::BindGroupEntry { binding: 2, resource: uniform.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(linear) },
                ],
            })
        };
        let dummy_view = self.dummy.create_view(&Default::default());
        let out_view = output.texture.create_view(&Default::default());
        let mut encoder = gpu.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("debayer") });
        let draw = |encoder: &mut wgpu::CommandEncoder,
                    view: &wgpu::TextureView,
                    pipeline: &wgpu::RenderPipeline,
                    group: &wgpu::BindGroup| {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("debayer"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view,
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
            pass.set_bind_group(0, group, &[]);
            pass.draw(0..3, 0..1);
        };
        // The linear plane lives as long as this develop (pooled).
        let mut linear_plane = None;
        if d.step > 1 {
            draw(&mut encoder, &out_view, &self.sup, &bind(&dummy_view));
        } else {
            let plane_tex = self.texture(
                gpu,
                wgpu::TextureFormat::R32Float,
                w,
                h,
                wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::RENDER_ATTACHMENT,
            );
            let lin_view = plane_tex.texture.create_view(&Default::default());
            draw(&mut encoder, &lin_view, &self.lin, &bind(&dummy_view));
            draw(&mut encoder, &out_view, &self.mhc, &bind(&lin_view));
            linear_plane = Some(plane_tex);
        }
        let submission = gpu.submit([encoder.finish()]);
        scopes.pop()?;
        self.last = DebayerTimings { upload_ms, submit_ms: t1.elapsed().as_secs_f64() * 1e3 };
        // The input goes back to the pool when dropped here; the queue orders a later reuse
        // after this pass.
        drop(input);
        drop(linear_plane);
        let layout = layout_of(Pixel::RGBA64LE).ok_or(Error::Unsupported("RGBA64 layout".into()))?;
        let mut frame = GpuFrame::from_planes(
            gpu,
            vec![output],
            layout,
            developed_color(),
            d.out_width,
            d.out_height,
            frame_number,
        )?;
        frame.written_by = Some(submission);
        frame.bytes = plane.data.len() * 2;
        Ok(frame)
    }
}

/// How a developed frame is tagged: full-range RGB, BT.709 primaries and transfer (what the
/// reference's developer writes into its BT.709-tagged intermediate).
pub fn developed_color() -> ColorInfo {
    ColorInfo {
        matrix: splice_media::Matrix::Rgb,
        range: splice_media::Range::Full,
        primaries: splice_media::Primaries::Bt709,
        transfer: splice_media::Transfer::Bt709,
        chroma_location: splice_media::ChromaLocation::Left,
        guessed: Default::default(),
        overridden: Default::default(),
    }
}

/// Reads a developed frame back as 16-bit RGB (`width × height × 3`): tests and the `splice raw`
/// command.
pub fn read_developed(gpu: &Gpu, frame: &GpuFrame) -> Result<Vec<u16>> {
    let tex = &frame.planes.first().ok_or(Error::Unsupported("no planes".into()))?.texture;
    if tex.format() != wgpu::TextureFormat::Rgba16Uint {
        return Err(Error::Unsupported(format!("read-back of {:?}", tex.format())));
    }
    let (w, h) = (tex.width(), tex.height());
    let row = (w as u64 * 8).div_ceil(256) * 256;
    gpu.check_buffer(row * h as u64, "reading this picture back")?;
    let buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("developed readback"),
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
    let mut out = Vec::with_capacity((w * h * 3) as usize);
    for y in 0..h as usize {
        let line = &data[y * row as usize..y * row as usize + w as usize * 8];
        for px in line.as_chunks::<8>().0.iter() {
            for c in 0..3 {
                out.push(u16::from_le_bytes([px[2 * c], px[2 * c + 1]]));
            }
        }
    }
    drop(data);
    buffer.unmap();
    Ok(out)
}
