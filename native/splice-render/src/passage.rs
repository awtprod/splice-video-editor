//! One composite turning into another in other ways than a straight edge ([`crate::sweep`]) or a
//! weighted mix ([`crate::Canvas::mix`]): by a field that says when each pixel changes over (an iris,
//! a clock, the brightness of a picture), soft and with a border; mixed as light, with light leaking
//! in; and the smear of a whip pan, a zoom or a blur.
//!
//! **Light.** Composites hold a signal. What is mixed or smeared here as light is taken out of its
//! curve first: SDR's display curve (2.4), PQ and HLG with reference white at 1.

use wgpu::util::DeviceExt;

use crate::composite::{SignalCurve, TARGET_FORMAT};
use crate::{BlendSpace, ComposeSettings, Gpu, Result};

/// When each pixel changes over: 0 first, 1 last.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Field {
    /// Along the way (±1, 0) or (0, ±1).
    Straight([f64; 2]),
    /// By its distance from the middle, round.
    Iris,
    /// The same, of the frame's own shape.
    Box,
    /// By its angle at the middle, clockwise from the top.
    Clock,
    /// By how bright another composite is there.
    Map,
}

/// An edge that goes by a field: how it is drawn at one moment.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FieldEdge {
    pub field: Field,
    /// The last first.
    pub back: bool,
    /// How far it is, 0..1: at 0 nothing has changed over, at 1 everything.
    pub progress: f64,
    /// How wide its soft edge is and how wide its border: fractions of the frame's height; of a
    /// clock's and a map's way the softness, and of a map's the border.
    pub softness: f64,
    pub border: f64,
    /// The border's colour, sRGB codes.
    pub colour: [f64; 3],
}

/// Two composites mixed as light, and what shines in.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LightMix {
    pub progress: f64,
    /// The way the light goes, its colour (sRGB codes) and how strong it is (0: none).
    pub way: [f64; 2],
    pub colour: [f64; 3],
    pub light: f64,
}

/// A composite moved and smeared: a pan, a zoom or half of a blur.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Smear {
    /// How large it is, about the middle of the frame, and how far it has moved (frames).
    pub scale: f64,
    pub shift: [f64; 2],
    /// How far each pixel is smeared, all in all: frame heights across and down, and a part of its
    /// distance from the middle.
    pub along: [f64; 2],
    pub outward: f64,
    /// As a lens out of focus does (the smear is five standard deviations long), not evenly.
    pub bell: bool,
    /// Beyond the frame's edge there is more of the edge, not nothing.
    pub edge_goes_on: bool,
    /// How much of it there is, 0..1.
    pub weight: f64,
}

const COMMON: &str = r#"
struct P {
    frame: vec4<f32>,
    a: vec4<f32>,
    b: vec4<f32>,
    c: vec4<f32>,
    colour: vec4<f32>,
}
@group(0) @binding(0) var one: texture_2d<f32>;
@group(0) @binding(1) var two: texture_2d<f32>;
@group(0) @binding(2) var map: texture_2d<f32>;
@group(0) @binding(3) var<uniform> p: P;
@group(0) @binding(4) var lin: sampler;
@vertex
fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let q = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    return vec4<f32>(q * 2.0 - 1.0, 0.0, 1.0);
}
fn light1(e: f32) -> f32 { return light_of(e, p.colour.w); }
fn light_of(e: f32, mode: f32) -> f32 {
    let a = abs(e);
    if (mode == 1.0) { return e; }
    if (mode == 2.0) {
        let ep = pow(a, 1.0 / 78.84375);
        return sign(e) * pow(max(ep - 0.8359375, 0.0) / (18.8515625 - 18.6875 * ep), 1.0 / 0.1593017578125) * 10000.0 / 203.0;
    }
    if (mode == 3.0) {
        var s = a * a / 3.0;
        if (a > 0.5) { s = (exp((a - 0.55991073) / 0.17883277) + 0.28466892) / 12.0; }
        return sign(e) * s / 0.26496256;
    }
    return sign(e) * pow(a, 2.4);
}
fn signal1(l: f32) -> f32 {
    let a = abs(l);
    let mode = p.colour.w;
    if (mode == 1.0) { return l; }
    if (mode == 2.0) {
        let y = pow(min(a * 203.0 / 10000.0, 1.0), 0.1593017578125);
        return sign(l) * pow((0.8359375 + 18.8515625 * y) / (1.0 + 18.6875 * y), 78.84375);
    }
    if (mode == 3.0) {
        let s = a * 0.26496256;
        if (s <= 1.0 / 12.0) { return sign(l) * sqrt(3.0 * s); }
        return sign(l) * (0.17883277 * log(12.0 * s - 0.28466892) + 0.55991073);
    }
    return sign(l) * pow(a, 1.0 / 2.4);
}
// Premultiplied signal to premultiplied light, and back.
fn to_light(v: vec4<f32>) -> vec4<f32> {
    if (v.a <= 0.0) { return vec4<f32>(0.0); }
    let c = v.rgb / v.a;
    return vec4<f32>(vec3<f32>(light1(c.r), light1(c.g), light1(c.b)) * v.a, v.a);
}
fn to_signal(v: vec4<f32>) -> vec4<f32> {
    if (v.a <= 0.0) { return vec4<f32>(0.0); }
    let c = v.rgb / v.a;
    return vec4<f32>(vec3<f32>(signal1(c.r), signal1(c.g), signal1(c.b)) * v.a, v.a);
}
"#;

// p.a: field, back, progress, softness; p.b: border, way; p.c: the border's signal, and the map's curve.
const FIELD: &str = r#"
// How much of the outgoing side is gone and of the incoming one is there.
fn ramps(gone: f32, f: f32, soft: f32, border: f32) -> vec2<f32> {
    return clamp((vec2<f32>(gone, gone - border) - f) / max(soft, 1e-7) + 0.5, vec2<f32>(0.0), vec2<f32>(1.0));
}
// The same of a field of which a pixel is `px`.
fn turn(f: f32, px: f32) -> vec2<f32> {
    let soft = max(p.a.w * p.frame.w * px, px);
    let border = p.b.x * p.frame.w * px;
    let gone = p.a.z * (1.0 + soft + border) - soft * 0.5;
    return ramps(gone, select(f, 1.0 - f, p.a.y > 0.0), soft, border);
}
fn shown(at: vec2<i32>, r: vec2<f32>) -> vec4<f32> {
    let a = textureLoad(one, at, 0);
    let b = textureLoad(two, at, 0);
    let line = vec4<f32>(p.c.rgb, 1.0) * max(a.a, b.a);
    return a * (1.0 - r.x) + line * (r.x - r.y) + b * r.y;
}
@fragment
fn fs(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let at = vec2<i32>(pos.xy);
    let half = p.frame.zw * 0.5;
    let d = pos.xy - p.frame.xy - half;
    let kind = p.a.x;
    var f = 0.0;
    // What a pixel and what the frame's height is in the field.
    var px = 0.0;
    var high = 1.0;
    if (kind == 0.0) {
        let size = abs(dot(p.b.yz, p.frame.zw));
        f = dot(d, p.b.yz) / size + 0.5;
        px = 1.0 / size;
        high = p.frame.w / size;
    } else if (kind == 1.0) {
        px = 1.0 / length(half);
        f = length(d) * px;
        high = p.frame.w * px;
    } else if (kind == 2.0) {
        // (Two edges, across and down, each as wide as it says: they meet at the corners.)
        let e = abs(d) / half;
        let across = turn(e.x, 1.0 / half.x);
        let down = turn(e.y, 1.0 / half.y);
        return shown(at, select(min(across, down), max(across, down), p.a.y > 0.0));
    } else if (kind == 3.0) {
        f = fract(atan2(d.x, -d.y) / 6.283185307179586 + 1.0);
        px = 1.0 / (6.283185307179586 * max(length(d), 1.0));
    } else {
        let v = textureLoad(map, at, 0);
        // (Drawn as its codes, whatever the two sides are mixed as: how bright it is steers, and is not seen.)
        let c = v.rgb / max(v.a, 1e-6);
        let l = vec3<f32>(light_of(c.r, p.c.w), light_of(c.g, p.c.w), light_of(c.b, p.c.w));
        f = clamp(pow(max(dot(l, vec3<f32>(0.2126, 0.7152, 0.0722)), 0.0), 1.0 / 2.4), 0.0, 1.0);
        px = 1.0 / 255.0;
    }
    if (p.a.y > 0.0) { f = 1.0 - f; }
    var soft = max(p.a.w * high, px);
    var border = p.b.x * high;
    var gone = p.a.z * (1.0 + soft + border) - soft * 0.5;
    if (kind == 3.0) {
        // The hand stays straight: its border has one width all along, on both sides of it.
        let near = clamp(min(p.a.z, 1.0 - p.a.z) * 8.0, 0.0, 1.0);
        border = min(p.b.x * p.frame.w * px, 0.25) * near;
        soft = max(p.a.w * near, px * near);
        gone = p.a.z + border * 0.5;
    }
    return shown(at, ramps(gone, f, soft, border));
}
"#;

// p.a: progress, light; p.b: way; p.c: the light's colour.
const LIGHT: &str = r#"
@fragment
fn fs(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let at = vec2<i32>(pos.xy);
    let t = p.a.x;
    let v = to_light(textureLoad(one, at, 0)) * (1.0 - p.a.z) + to_light(textureLoad(two, at, 0)) * p.a.z;
    if (p.a.y <= 0.0) { return to_signal(v); }
    let uv = (pos.xy - p.frame.xy) / p.frame.zw - 0.5;
    let way = p.b.xy;
    // Along the way, and across it.
    let u = dot(uv, way);
    let w = dot(uv, vec2<f32>(-way.y, way.x));
    let strength = p.a.y * pow(sin(3.14159265 * t), 2.0);
    let main = (u - mix(-0.75, 0.75, t) - 0.10 * sin(w * 4.0 + t * 5.0)) / 0.34;
    let second = vec2<f32>(u - mix(-0.95, 0.35, t), w - mix(0.45, -0.25, t)) / vec2<f32>(0.45, 0.35);
    let third = vec2<f32>(u - mix(-0.35, 0.95, t), w + 0.35) / vec2<f32>(0.30, 0.55);
    let glow = exp(-main * main) + 0.7 * exp(-dot(second, second)) + 0.45 * exp(-dot(third, third));
    let hot = pow(clamp(glow - 0.35, 0.0, 2.0), 3.0);
    let shine = (p.c.rgb * glow * 0.9 + vec3<f32>(1.0, 0.86, 0.66) * hot * 0.8) * strength;
    var lit = v.rgb + shine * v.a;
    // (An SDR programme ends at white: no light goes on beyond it into a nest.)
    if (p.colour.w == 0.0) { lit = max(v.rgb, min(lit, vec3<f32>(v.a))); }
    return to_signal(vec4<f32>(lit, v.a));
}
"#;

// p.a: shift, scale, weight; p.b: along, outward, samples; p.c: bell, the edge goes on.
const SMEAR: &str = r#"
fn seen(q: vec2<f32>) -> vec4<f32> {
    let size = vec2<f32>(textureDimensions(one));
    let low = p.frame.xy;
    let high = p.frame.xy + p.frame.zw;
    let s = clamp(q, low + 0.5, high - 0.5);
    let v = to_light(textureSampleLevel(one, lin, s / size, 0.0));
    if (p.c.y > 0.0) { return v; }
    let near = min(q - low, high - q) + 0.5;
    return v * clamp(near.x, 0.0, 1.0) * clamp(near.y, 0.0, 1.0);
}
@fragment
fn fs(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let middle = p.frame.xy + p.frame.zw * 0.5;
    let q = (pos.xy - middle - p.a.xy) / p.a.z + middle;
    let n = i32(p.b.w);
    var sum = vec4<f32>(0.0);
    var all = 0.0;
    for (var i = 0; i < n; i++) {
        let t = (f32(i) + 0.5) / f32(n) - 0.5;
        let w = select(1.0, exp(-12.5 * t * t), p.c.x > 0.0);
        sum += seen(q + p.b.xy * t + (q - middle) * (p.b.z * t)) * w;
        all += w;
    }
    return to_signal(sum / all) * p.a.w;
}
"#;

const OVER: &str = r#"
@fragment
fn fs(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> { return textureLoad(one, vec2<i32>(pos.xy), 0); }
"#;

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Params([[f32; 4]; 5]);

/// The most samples a smear takes, and how far apart they are at the least (pixels).
const SAMPLES: f64 = 128.0;
const APART: f64 = 1.5;

/// How a pass goes on what is there.
#[derive(Clone, Copy, PartialEq)]
enum Onto {
    /// Nothing of it is left.
    New,
    Add,
}

pub(crate) struct Passage {
    layout: wgpu::BindGroupLayout,
    field: wgpu::RenderPipeline,
    light: wgpu::RenderPipeline,
    smear: wgpu::RenderPipeline,
    over: wgpu::RenderPipeline,
    sampler: wgpu::Sampler,
}

impl Passage {
    pub(crate) fn new(gpu: &Gpu) -> Passage {
        let device = &gpu.device;
        let entry = |binding, ty| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty,
            count: None,
        };
        let texture = |binding| {
            entry(
                binding,
                wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
            )
        };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("passage"),
            entries: &[
                texture(0),
                texture(1),
                texture(2),
                entry(
                    3,
                    wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: wgpu::BufferSize::new(size_of::<Params>() as u64),
                    },
                ),
                entry(4, wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering)),
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("passage"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipeline = |body: &str, dst_factor| {
            let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("passage"),
                source: wgpu::ShaderSource::Wgsl(format!("{COMMON}{body}").into()),
            });
            let part = wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::One,
                dst_factor,
                operation: wgpu::BlendOperation::Add,
            };
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("passage"),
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
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("passage"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        Passage {
            field: pipeline(FIELD, wgpu::BlendFactor::Zero),
            light: pipeline(LIGHT, wgpu::BlendFactor::Zero),
            // (Added to a target that was cleared, the first is the only one there.)
            smear: pipeline(SMEAR, wgpu::BlendFactor::One),
            over: pipeline(OVER, wgpu::BlendFactor::OneMinusSrcAlpha),
            layout,
            sampler,
        }
    }

    fn run(
        &self,
        gpu: &Gpu,
        pipeline: &wgpu::RenderPipeline,
        onto: Onto,
        dst: &wgpu::Texture,
        [one, two, map]: [&wgpu::Texture; 3],
        params: Params,
    ) -> Result<()> {
        for t in [one, two, map] {
            crate::canvas::same_size(dst, t)?;
        }
        let scopes = crate::convert::Scopes::push(gpu);
        let buffer = gpu.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("passage"),
            contents: bytemuck::bytes_of(&params),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let views = [one, two, map].map(|t| t.create_view(&Default::default()));
        let texture = |i: usize| wgpu::BindGroupEntry {
            binding: i as u32,
            resource: wgpu::BindingResource::TextureView(&views[i]),
        };
        let bind = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("passage"),
            layout: &self.layout,
            entries: &[
                texture(0),
                texture(1),
                texture(2),
                wgpu::BindGroupEntry { binding: 3, resource: buffer.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::Sampler(&self.sampler) },
            ],
        });
        let view = dst.create_view(&Default::default());
        let mut encoder = gpu.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("passage") });
        {
            let load = match onto {
                Onto::New => wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                Onto::Add => wgpu::LoadOp::Load,
            };
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("passage"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load, store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, &bind, &[]);
            pass.draw(0..3, 0..1);
        }
        gpu.submit([encoder.finish()]);
        scopes.pop()
    }
}

/// Where the frame lies on the composites (x, y, width, height), and what they hold.
#[derive(Clone, Copy, Debug)]
pub struct Lies {
    pub frame: [f64; 4],
    /// The number of the curve in the shaders.
    curve: f32,
    /// That of a composite that is drawn to be read, not seen: always the signal's.
    map: f32,
    settings: ComposeSettings,
}

impl Lies {
    pub fn new(frame: [f64; 4], settings: &ComposeSettings) -> Lies {
        let map = match settings.signal {
            SignalCurve::Sdr => 0.0,
            SignalCurve::Pq => 2.0,
            SignalCurve::Hlg => 3.0,
        };
        let curve = if settings.blend_space == BlendSpace::Linear { 1.0 } else { map };
        Lies { frame, curve, map, settings: *settings }
    }

    /// A colour (sRGB codes) as light, reference white at 1.
    fn light(&self, codes: [f64; 3]) -> [f64; 3] {
        let [r, g, b, _] = crate::composite::dip_colour(codes.map(|c| c as f32), &self.settings, 1.0).map(f64::from);
        // (An SDR composite's codes are its signal's.)
        if self.settings.signal == SignalCurve::Sdr { [r, g, b].map(|c| c.powf(2.4)) } else { [r, g, b] }
    }

    /// The same as the composites hold it.
    fn signal(&self, codes: [f64; 3]) -> [f64; 3] {
        self.light(codes).map(|l| match self.curve {
            1.0 => l,
            2.0 => {
                let y = (l.max(0.0) * 203.0 / 10000.0).powf(0.1593017578125);
                ((0.8359375 + 18.8515625 * y) / (1.0 + 18.6875 * y)).powf(78.84375)
            }
            3.0 => {
                let s = l.max(0.0) * 0.26496256;
                if s <= 1.0 / 12.0 { (3.0 * s).sqrt() } else { 0.17883277 * (12.0 * s - 0.28466892).ln() + 0.55991073 }
            }
            _ => l.max(0.0).powf(1.0 / 2.4),
        })
    }

    fn params(&self, rows: [[f64; 4]; 3]) -> Params {
        let row = |r: [f64; 4]| r.map(|v| v as f32);
        Params([row(self.frame), row(rows[0]), row(rows[1]), row(rows[2]), [0.0, 0.0, 0.0, self.curve]])
    }
}

impl crate::Canvas {
    /// Draws `one` turning into `two` along an edge into `dst`, a third composite. `map`: the picture
    /// a [`Field::Map`] goes by, composited in [`BlendSpace::Signal`].
    pub fn field(
        &self,
        gpu: &Gpu,
        dst: &wgpu::Texture,
        [one, two]: [&wgpu::Texture; 2],
        map: Option<&wgpu::Texture>,
        e: &FieldEdge,
        lies: &Lies,
    ) -> Result<()> {
        let (kind, way) = match e.field {
            Field::Straight(way) => (0.0, way),
            Field::Iris => (1.0, [0.0; 2]),
            Field::Box => (2.0, [0.0; 2]),
            Field::Clock => (3.0, [0.0; 2]),
            Field::Map => (4.0, [0.0; 2]),
        };
        let [r, g, b] = lies.signal(e.colour);
        let params = lies.params([
            [kind, f64::from(u8::from(e.back)), e.progress, e.softness],
            [e.border, way[0], way[1], 0.0],
            [r, g, b, f64::from(lies.map)],
        ]);
        let p = &self.passage;
        p.run(gpu, &p.field, Onto::New, dst, [one, two, map.unwrap_or(one)], params)
    }

    /// Mixes `one` and `two` as light into `dst`, a third composite.
    pub fn light_mix(
        &self,
        gpu: &Gpu,
        dst: &wgpu::Texture,
        [one, two]: [&wgpu::Texture; 2],
        m: &LightMix,
        lies: &Lies,
    ) -> Result<()> {
        // (Under a light the pictures change over in the middle of it.)
        let t = m.progress;
        let mixed = if m.light > 0.0 {
            let t = ((t - 0.25) * 2.0).clamp(0.0, 1.0);
            t * t * (3.0 - 2.0 * t)
        } else {
            t
        };
        let [r, g, b] = lies.light(m.colour);
        let params = lies.params([[t, m.light, mixed, 0.0], [m.way[0], m.way[1], 0.0, 0.0], [r, g, b, 0.0]]);
        let p = &self.passage;
        p.run(gpu, &p.light, Onto::New, dst, [one, two, one], params)
    }

    /// Draws `src` smeared into `dst`, another composite: alone, or added to what is there.
    pub fn smear(
        &self,
        gpu: &Gpu,
        dst: &wgpu::Texture,
        src: &wgpu::Texture,
        s: &Smear,
        add: bool,
        lies: &Lies,
    ) -> Result<()> {
        let [_, _, w, h] = lies.frame;
        let along = s.along.map(|a| a * h);
        let long = along[0].hypot(along[1]) + s.outward.abs() * w.hypot(h) / 2.0;
        let n = (long / APART).ceil().clamp(1.0, SAMPLES);
        let flag = |on: bool| f64::from(u8::from(on));
        let params = lies.params([
            [s.shift[0] * w, s.shift[1] * h, s.scale, s.weight],
            [along[0], along[1], s.outward, n],
            [flag(s.bell), flag(s.edge_goes_on), 0.0, 0.0],
        ]);
        let p = &self.passage;
        p.run(gpu, &p.smear, if add { Onto::Add } else { Onto::New }, dst, [src; 3], params)
    }

    /// Lays `src`, a premultiplied composite, over `dst`.
    pub fn over(&self, gpu: &Gpu, dst: &wgpu::Texture, src: &wgpu::Texture, lies: &Lies) -> Result<()> {
        let p = &self.passage;
        p.run(gpu, &p.over, Onto::Add, dst, [src; 3], lies.params([[0.0; 4]; 3]))
    }
}
