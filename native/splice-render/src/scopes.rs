//! Scopes computed on the GPU from a composite: waveform, RGB parade, vectorscope and
//! histograms, counted from the **signal** the export writes (the composite's R'G'B' before
//! quantisation, in 16-bit float), not from what a display shows.
//!
//! The binning is the reference's (`scopes.js` `analyze`), so the app can draw the same
//! traces: Rec. 709 luma weights on the R'G'B' values, a waveform column per
//! `width / columns` pixels, a 128-cell vectorscope over ±0.55 of (B'−Y')/1.8556 and
//! (R'−Y')/1.5748. Where the reference counted 8-bit codes, `levels` sets the resolution
//! (256 matches it; 1024 shows 10-bit detail); values beyond 0..1 land in the end bins, and are
//! also counted on their own (`over`, `under`) so super-whites are visible.

use crate::canvas::Encoding;
use crate::{Error, Gpu, Result};

/// What to measure.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScopeSettings {
    /// Waveform and parade columns (at most the picture's width).
    pub columns: u32,
    /// Bins per channel (256: 8-bit codes, as the reference).
    pub levels: u32,
    /// Vectorscope cells per side.
    pub vector_cells: u32,
    /// The picture is sampled on a grid of at most this many columns and rows (the reference
    /// reads at most 960 × 540).
    pub max_samples: (u32, u32),
    /// An [`Encoding::Linear`] picture is display light (a monitor target drawn for a BT.1886
    /// display, γ 2.4) rather than scene light: its signal is `light^(1/2.4)`.
    pub display_light: bool,
}

impl Default for ScopeSettings {
    fn default() -> Self {
        ScopeSettings { columns: 480, levels: 256, vector_cells: 128, max_samples: (960, 540), display_light: false }
    }
}

/// Counts, row-major as described per field.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ScopeData {
    /// Waveform and parade columns used (`min(columns, width)`).
    pub columns: u32,
    pub levels: u32,
    pub vector_cells: u32,
    /// Pixels counted.
    pub samples: u32,
    /// `columns × levels`: luma level counts per column (`waveform[column * levels + level]`).
    pub waveform: Vec<u32>,
    /// R', G', B' level counts per column, as `waveform`.
    pub parade: [Vec<u32>; 3],
    /// R', G', B', luma: `levels` counts each.
    pub histogram: [Vec<u32>; 4],
    /// `vector_cells²`: Cr up (row 0 is the top), Cb right.
    pub vector: Vec<u32>,
    /// Samples with a channel above 1 / below 0 (R', G', B').
    pub over: [u32; 3],
    pub under: [u32; 3],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, bytemuck::Pod, bytemuck::Zeroable)]
struct Params {
    /// columns, levels, cells, mode (0 linear, 1 signal, 2 signal display, 3 display light)
    a: [u32; 4],
    /// width, height, step x, step y
    b: [u32; 4],
    /// grid columns, grid rows
    c: [u32; 4],
}

const SHADER: &str = r#"
struct P { a: vec4<u32>, b: vec4<u32>, c: vec4<u32> }
@group(0) @binding(0) var src: texture_2d<f32>;
@group(0) @binding(1) var<uniform> p: P;
@group(0) @binding(2) var<storage, read_write> counts: array<atomic<u32>>;

fn bt709_oetf(l: f32) -> f32 {
    let a = abs(l);
    if (a < 0.018) { return l * 4.5; }
    return sign(l) * (1.099 * pow(a, 0.45) - 0.099);
}
fn level(v: f32, levels: u32) -> u32 {
    return u32(clamp(floor(v * f32(levels - 1u) + 0.5), 0.0, f32(levels - 1u)));
}

@compute @workgroup_size(16, 16)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    if (id.x >= p.c.x || id.y >= p.c.y) { return; }
    let x = min(id.x * p.b.z, p.b.x - 1u);
    let y = min(id.y * p.b.w, p.b.y - 1u);
    let t = textureLoad(src, vec2<i32>(i32(x), i32(y)), 0);
    var rgb = t.rgb;
    if (p.a.w == 0u) { rgb = vec3<f32>(bt709_oetf(rgb.r), bt709_oetf(rgb.g), bt709_oetf(rgb.b)); }
    if (p.a.w == 3u) { rgb = sign(rgb) * pow(abs(rgb), vec3<f32>(1.0 / 2.4)); }
    // Signal and display-referred signal already hold the R'G'B' signal: counted as they are.
    let columns = p.a.x;
    let levels = p.a.y;
    let cells = p.a.z;
    let col = x * columns / p.b.x;
    let luma = dot(vec3<f32>(0.2126, 0.7152, 0.0722), rgb);
    let ly = level(luma, levels);
    let lr = level(rgb.r, levels);
    let lg = level(rgb.g, levels);
    let lb = level(rgb.b, levels);
    let plane = columns * levels;
    // Layout: waveform, parade R, G, B, histogram R, G, B, Y, vector, over[3], under[3], samples.
    atomicAdd(&counts[col * levels + ly], 1u);
    atomicAdd(&counts[plane + col * levels + lr], 1u);
    atomicAdd(&counts[2u * plane + col * levels + lg], 1u);
    atomicAdd(&counts[3u * plane + col * levels + lb], 1u);
    let h = 4u * plane;
    atomicAdd(&counts[h + lr], 1u);
    atomicAdd(&counts[h + levels + lg], 1u);
    atomicAdd(&counts[h + 2u * levels + lb], 1u);
    atomicAdd(&counts[h + 3u * levels + ly], 1u);
    let v0 = h + 4u * levels;
    let scale = f32(cells) / (2.0 * 0.55);
    let cb = (rgb.b - luma) / 1.8556;
    let cr = (rgb.r - luma) / 1.5748;
    let vx = i32(floor(cb * scale + f32(cells) / 2.0));
    let vy = i32(floor(cr * scale + f32(cells) / 2.0));
    if (vx >= 0 && vy >= 0 && vx < i32(cells) && vy < i32(cells)) {
        atomicAdd(&counts[v0 + (cells - 1u - u32(vy)) * cells + u32(vx)], 1u);
    }
    let o = v0 + cells * cells;
    if (rgb.r > 1.0) { atomicAdd(&counts[o], 1u); }
    if (rgb.g > 1.0) { atomicAdd(&counts[o + 1u], 1u); }
    if (rgb.b > 1.0) { atomicAdd(&counts[o + 2u], 1u); }
    if (rgb.r < 0.0) { atomicAdd(&counts[o + 3u], 1u); }
    if (rgb.g < 0.0) { atomicAdd(&counts[o + 4u], 1u); }
    if (rgb.b < 0.0) { atomicAdd(&counts[o + 5u], 1u); }
    atomicAdd(&counts[o + 6u], 1u);
}
"#;

/// Measures composites. Keep one per device.
pub struct Scopes {
    pipeline: wgpu::ComputePipeline,
    layout: wgpu::BindGroupLayout,
}

impl Scopes {
    pub fn new(gpu: &Gpu) -> Scopes {
        let device = &gpu.device;
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("scopes"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: false },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("scopes"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("scopes"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("scopes"),
            layout: Some(&pl),
            module: &module,
            entry_point: Some("main"),
            compilation_options: Default::default(),
            cache: None,
        });
        Scopes { pipeline, layout }
    }

    /// Counts a composite (`Rgba16Float`, what [`Encoding`] says it holds) and waits for the
    /// result.
    pub fn measure(
        &self,
        gpu: &Gpu,
        texture: &wgpu::Texture,
        encoding: Encoding,
        settings: ScopeSettings,
    ) -> Result<ScopeData> {
        let (w, h) = (texture.width(), texture.height());
        if w == 0 || h == 0 {
            return Err(Error::Unsupported("an empty picture".into()));
        }
        let columns = settings.columns.clamp(1, w);
        let levels = settings.levels.clamp(2, 65536);
        let cells = settings.vector_cells.clamp(2, 1024);
        let step_x = w.div_ceil(settings.max_samples.0.max(1));
        let step_y = h.div_ceil(settings.max_samples.1.max(1));
        let grid = (w.div_ceil(step_x), h.div_ceil(step_y));
        let plane = (columns * levels) as u64;
        let total = 4 * plane + 4 * levels as u64 + (cells * cells) as u64 + 7;
        let bytes = total * 4;
        if bytes > gpu.device.limits().max_storage_buffer_binding_size {
            return Err(Error::TooLarge(format!("scopes of {columns} columns × {levels} levels")));
        }
        let mode = match encoding {
            Encoding::Linear if settings.display_light => 3,
            Encoding::Linear => 0,
            Encoding::Signal => 1,
            Encoding::SignalDisplay => 2,
        };
        let params = Params { a: [columns, levels, cells, mode], b: [w, h, step_x, step_y], c: [grid.0, grid.1, 0, 0] };
        let device = &gpu.device;
        let uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("scopes params"),
            size: std::mem::size_of::<Params>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        gpu.queue.write_buffer(&uniform, 0, bytemuck::bytes_of(&params));
        let counts = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("scope counts"),
            size: bytes,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let read = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("scope read-back"),
            size: bytes,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("scopes"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&texture.create_view(&Default::default())),
                },
                wgpu::BindGroupEntry { binding: 1, resource: uniform.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: counts.as_entire_binding() },
            ],
        });
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("scopes") });
        encoder.clear_buffer(&counts, 0, None);
        {
            let mut pass = encoder
                .begin_compute_pass(&wgpu::ComputePassDescriptor { label: Some("scopes"), timestamp_writes: None });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &bind, &[]);
            pass.dispatch_workgroups(grid.0.div_ceil(16), grid.1.div_ceil(16), 1);
        }
        encoder.copy_buffer_to_buffer(&counts, 0, &read, 0, bytes);
        gpu.queue.submit([encoder.finish()]);
        let slice = read.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        gpu.wait();
        rx.recv().map_err(|e| Error::Map(e.to_string()))?.map_err(|e| Error::Map(e.to_string()))?;
        let mapped = slice.get_mapped_range().map_err(|e| Error::Map(format!("{e:?}")))?;
        let data: Vec<u32> = bytemuck::cast_slice(&mapped).to_vec();
        drop(mapped);
        read.unmap();
        let p = plane as usize;
        let l = levels as usize;
        let h0 = 4 * p;
        let v0 = h0 + 4 * l;
        let o = v0 + (cells * cells) as usize;
        Ok(ScopeData {
            columns,
            levels,
            vector_cells: cells,
            samples: data[o + 6],
            waveform: data[..p].to_vec(),
            parade: [data[p..2 * p].to_vec(), data[2 * p..3 * p].to_vec(), data[3 * p..4 * p].to_vec()],
            histogram: [
                data[h0..h0 + l].to_vec(),
                data[h0 + l..h0 + 2 * l].to_vec(),
                data[h0 + 2 * l..h0 + 3 * l].to_vec(),
                data[h0 + 3 * l..h0 + 4 * l].to_vec(),
            ],
            vector: data[v0..o].to_vec(),
            over: [data[o], data[o + 1], data[o + 2]],
            under: [data[o + 3], data[o + 4], data[o + 5]],
        })
    }
}
