//! The GPU side of the monitors.
//!
//! * [`GpuContext`]: one `wgpu` device shared by `splice-render` (upload, compositor) and egui's
//!   renderer, so a monitor's picture is sampled by the interface without a copy.
//! * [`MonitorView`]: a monitor's composite target (16-bit float, linear light) and its display
//!   texture (8-bit, sRGB-encoded, what egui samples), with the encode pass between them.
//! * [`Streams`]: decoders with decode-ahead (`splice-media`'s `ReadAhead` and frame cache),
//!   opened on a background thread so a new source never stalls the interface.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use splice_media::{
    ColorOverride, Direction, FrameCache, FrameIndex, HwPreference, IndexCache, Matrix, ReadAhead, VideoDecoder,
    VideoFrame, VideoInfo, VideoOptions,
};
use splice_render::{Compositor, Gpu, GpuFrame, Layer, Linearize, Uploader, wgpu};

/// The device shared by the renderer and the interface.
#[derive(Clone)]
pub struct GpuContext {
    pub gpu: Arc<Gpu>,
    pub render_state: egui_wgpu::RenderState,
    encoder: Arc<DisplayEncoder>,
    uploader: Arc<Mutex<Uploader>>,
}

impl GpuContext {
    /// Wraps a device and egui's render state made on it.
    pub fn new(gpu: Arc<Gpu>, render_state: egui_wgpu::RenderState) -> GpuContext {
        let encoder = Arc::new(DisplayEncoder::new(&gpu.device));
        GpuContext { gpu, render_state, encoder, uploader: Arc::new(Mutex::new(Uploader::new())) }
    }

    /// Uploads a decoded frame (one ring of staging buffers for the whole application).
    pub fn upload(&self, frame: &VideoFrame) -> Result<GpuFrame, String> {
        let mut up = self.uploader.lock().map_err(|_| "uploader poisoned".to_string())?;
        splice_render::catch_panic(|| up.upload(&self.gpu, frame)).map_err(|e| e.to_string())
    }

    /// A compositor for display (BT.1886 display light, as the player's monitor).
    pub fn compositor(&self) -> Compositor {
        let mut c = Compositor::new(&self.gpu);
        c.settings.linearize = Linearize::Display;
        c
    }

    /// The device and egui's setup made from it, for eframe or a test harness.
    pub fn wgpu_setup(gpu: &Gpu) -> egui_wgpu::WgpuSetup {
        egui_wgpu::WgpuSetup::Existing(egui_wgpu::WgpuSetupExisting {
            instance: gpu.instance.clone(),
            adapter: gpu.adapter.clone(),
            device: gpu.device.clone(),
            queue: gpu.queue.clone(),
        })
    }
}

/// Linear float → sRGB-encoded 8-bit, the form egui samples ("gamma" textures).
struct DisplayEncoder {
    pipeline: wgpu::RenderPipeline,
    /// The same with the picture's alpha kept (colour unpremultiplied): a picture read back
    /// for its colours where the source is transparent matters (the eyedropper).
    alpha_pipeline: wgpu::RenderPipeline,
    /// For a picture of another size than the display texture.
    scaled_pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
}

const ENCODE_WGSL: &str = r#"
@group(0) @binding(0) var src: texture_2d<f32>;
struct VOut { @builtin(position) pos: vec4<f32> };
@vertex fn vs(@builtin(vertex_index) i: u32) -> VOut {
    var p = array<vec2<f32>, 3>(vec2(-1.0, -1.0), vec2(3.0, -1.0), vec2(-1.0, 3.0));
    var o: VOut;
    o.pos = vec4<f32>(p[i], 0.0, 1.0);
    return o;
}
struct Scaled { @builtin(position) pos: vec4<f32>, @location(0) at: vec2<f32> };
@vertex fn vs_scaled(@builtin(vertex_index) i: u32) -> Scaled {
    var p = array<vec2<f32>, 3>(vec2(-1.0, -1.0), vec2(3.0, -1.0), vec2(-1.0, 3.0));
    var o: Scaled;
    o.pos = vec4<f32>(p[i], 0.0, 1.0);
    o.at = vec2(p[i].x + 1.0, 1.0 - p[i].y) * 0.5;
    return o;
}
fn encode(c: f32) -> f32 {
    let x = clamp(c, 0.0, 1.0);
    return select(1.055 * pow(x, 1.0 / 2.4) - 0.055, 12.92 * x, x <= 0.0031308);
}
@fragment fn fs(v: VOut) -> @location(0) vec4<f32> {
    let c = textureLoad(src, vec2<i32>(v.pos.xy), 0);
    return vec4<f32>(encode(c.r), encode(c.g), encode(c.b), 1.0);
}
// A picture drawn at a reduced resolution, scaled to the monitor (between its encoded values).
fn encoded(p: vec2<i32>) -> vec3<f32> {
    let c = textureLoad(src, clamp(p, vec2(0), vec2<i32>(textureDimensions(src)) - 1), 0);
    return vec3<f32>(encode(c.r), encode(c.g), encode(c.b));
}
@fragment fn fs_scaled(v: Scaled) -> @location(0) vec4<f32> {
    let p = v.at * vec2<f32>(textureDimensions(src)) - 0.5;
    let q = vec2<i32>(floor(p));
    let f = p - floor(p);
    let top = mix(encoded(q), encoded(q + vec2(1, 0)), f.x);
    let bottom = mix(encoded(q + vec2(0, 1)), encoded(q + vec2(1, 1)), f.x);
    return vec4<f32>(mix(top, bottom, f.y), 1.0);
}
@fragment fn fs_alpha(v: VOut) -> @location(0) vec4<f32> {
    let c = textureLoad(src, vec2<i32>(v.pos.xy), 0);
    let a = clamp(c.a, 0.0, 1.0);
    let rgb = select(vec3<f32>(0.0), c.rgb / a, a > 0.0);
    return vec4<f32>(encode(rgb.r), encode(rgb.g), encode(rgb.b), a);
}
"#;

impl DisplayEncoder {
    fn new(device: &wgpu::Device) -> DisplayEncoder {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("monitor encode"),
            source: wgpu::ShaderSource::Wgsl(ENCODE_WGSL.into()),
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("monitor encode"),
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
        let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("monitor encode"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let make = |vertex: &str, entry: &str| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("monitor encode"),
                layout: Some(&pl),
                vertex: wgpu::VertexState {
                    module: &module,
                    entry_point: Some(vertex),
                    compilation_options: Default::default(),
                    buffers: &[],
                },
                fragment: Some(wgpu::FragmentState {
                    module: &module,
                    entry_point: Some(entry),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: wgpu::TextureFormat::Rgba8Unorm,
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
        let pipeline = make("vs", "fs");
        let alpha_pipeline = make("vs", "fs_alpha");
        let scaled_pipeline = make("vs_scaled", "fs_scaled");
        DisplayEncoder { pipeline, alpha_pipeline, scaled_pipeline, layout }
    }
}

/// Encodes the texture bound in `bind` into `display` (sRGB-encoded 8-bit for egui).
fn encode_pass(ctx: &GpuContext, display: &wgpu::Texture, bind: &wgpu::BindGroup, alpha: bool, scaled: bool) {
    let e = &ctx.encoder;
    let view = display.create_view(&Default::default());
    let mut enc = ctx.gpu.device.create_command_encoder(&Default::default());
    {
        let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("monitor encode"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(match (scaled, alpha) {
            (true, _) => &e.scaled_pipeline,
            (false, true) => &e.alpha_pipeline,
            (false, false) => &e.pipeline,
        });
        pass.set_bind_group(0, bind, &[]);
        pass.draw(0..3, 0..1);
    }
    ctx.gpu.submit([enc.finish()]);
}

/// A monitor's textures.
pub struct MonitorView {
    /// The composite target: `Rgba16Float`, linear display light.
    pub target: Option<wgpu::Texture>,
    display: Option<wgpu::Texture>,
    bind: Option<wgpu::BindGroup>,
    /// What egui draws.
    pub texture_id: Option<egui::TextureId>,
    /// Pictures shown.
    pub presented: u64,
    /// Time spent composing and encoding the last picture, ms.
    pub last_ms: f64,
    /// The size the last picture presented was composed at (reduced: less than [`Self::size`]).
    pub composed: (u32, u32),
    /// Keep the picture's alpha in the display texture (unpremultiplied colour; a picture read
    /// back, not shown).
    pub keep_alpha: bool,
}

impl Default for MonitorView {
    fn default() -> MonitorView {
        MonitorView {
            target: None,
            display: None,
            bind: None,
            texture_id: None,
            presented: 0,
            last_ms: 0.0,
            composed: (0, 0),
            keep_alpha: false,
        }
    }
}

impl MonitorView {
    /// The target's size.
    pub fn size(&self) -> Option<(u32, u32)> {
        self.target.as_ref().map(|t| (t.width(), t.height()))
    }

    /// Makes (or remakes) the textures for `w`×`h`. Returns whether they changed.
    pub fn ensure(&mut self, ctx: &GpuContext, w: u32, h: u32) -> Result<bool, String> {
        let (w, h) = (w.clamp(16, 4096), h.clamp(16, 4096));
        if self.size() == Some((w, h)) {
            return Ok(false);
        }
        let device = &ctx.gpu.device;
        let target = Compositor::target(&ctx.gpu, w, h).map_err(|e| e.to_string())?;
        let display = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("monitor display"),
            size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("monitor encode"),
            layout: &ctx.encoder.layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&target.create_view(&Default::default())),
            }],
        });
        let view = display.create_view(&Default::default());
        let mut renderer = ctx.render_state.renderer.write();
        match self.texture_id {
            Some(id) => renderer.update_egui_texture_from_wgpu_texture(device, &view, wgpu::FilterMode::Linear, id),
            None => self.texture_id = Some(renderer.register_native_texture(device, &view, wgpu::FilterMode::Linear)),
        }
        drop(renderer);
        self.target = Some(target);
        self.display = Some(display);
        self.bind = Some(bind);
        self.clear(ctx);
        Ok(true)
    }

    /// Composes `layers` into the target and encodes it for display.
    pub fn show(&mut self, ctx: &GpuContext, comp: &mut Compositor, layers: &[Layer<'_>]) -> Result<(), String> {
        let started = Instant::now();
        let Some(target) = &self.target else { return Ok(()) };
        splice_render::catch_panic(|| comp.compose(&ctx.gpu, target, layers).map(|_| ())).map_err(|e| e.to_string())?;
        self.encode(ctx);
        self.presented += 1;
        self.last_ms = started.elapsed().as_secs_f64() * 1e3;
        Ok(())
    }

    /// Encodes `source` (a linear-light texture of the target's size, drawn elsewhere: the
    /// render engine's thread) for display, counting the picture.
    pub fn present_from(&mut self, ctx: &GpuContext, source: &wgpu::Texture, ms: f64) {
        let Some(display) = &self.display else { return };
        self.composed = (source.width(), source.height());
        let scaled = Some(self.composed) != self.size();
        let bind = ctx.gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("monitor encode (engine frame)"),
            layout: &ctx.encoder.layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&source.create_view(&Default::default())),
            }],
        });
        encode_pass(ctx, display, &bind, self.keep_alpha, scaled);
        self.presented += 1;
        self.last_ms = ms;
    }

    /// Encodes the target for display after something else drew into it (the render engine),
    /// counting the picture and the time since `started`.
    pub fn present(&mut self, ctx: &GpuContext, started: Instant) {
        self.encode(ctx);
        self.presented += 1;
        self.last_ms = started.elapsed().as_secs_f64() * 1e3;
    }

    /// Black.
    pub fn clear(&mut self, ctx: &GpuContext) {
        let Some(target) = &self.target else { return };
        let mut enc = ctx.gpu.device.create_command_encoder(&Default::default());
        {
            let view = target.create_view(&Default::default());
            let _pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("monitor clear"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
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
        }
        ctx.gpu.submit([enc.finish()]);
        self.encode(ctx);
    }

    fn encode(&self, ctx: &GpuContext) {
        let (Some(display), Some(bind)) = (&self.display, &self.bind) else { return };
        encode_pass(ctx, display, bind, self.keep_alpha, false);
    }

    /// Reads the display texture back (tests): RGBA8, row-major.
    pub fn read_display(&self, ctx: &GpuContext) -> Option<(u32, u32, Vec<u8>)> {
        let display = self.display.as_ref()?;
        let (w, h) = (display.width(), display.height());
        let row = (w * 4).div_ceil(256) * 256;
        let buf = ctx.gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("monitor readback"),
            size: u64::from(row * h),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut enc = ctx.gpu.device.create_command_encoder(&Default::default());
        enc.copy_texture_to_buffer(
            display.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buf,
                layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: Some(h) },
            },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
        ctx.gpu.submit([enc.finish()]);
        let slice = buf.slice(..);
        slice.map_async(wgpu::MapMode::Read, |_| {});
        ctx.gpu.wait();
        let Ok(data) = slice.get_mapped_range() else { return None };
        let mut out = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            let at = (y * row) as usize;
            out.extend_from_slice(&data[at..at + (w * 4) as usize]);
        }
        drop(data);
        buf.unmap();
        Some((w, h, out))
    }
}

/// The colour override for a media item's `colorMatrix`.
/// The matrix a media item asks for: the forced reading (`colorMatrixOverride`, which the colour
/// rule writes for 240M/FCC-tagged sources) before `colorMatrix`.
pub fn media_matrix(m: &splice_model::schema::Media) -> Option<&str> {
    m.extra
        .get(splice_engine::reference::MATRIX_OVERRIDE_FIELD)
        .and_then(serde_json::Value::as_str)
        .or(m.color_matrix.as_deref())
}

pub fn color_override(matrix: Option<&str>) -> ColorOverride {
    ColorOverride {
        matrix: match matrix {
            Some("bt601") => Some(Matrix::Bt601),
            Some("bt709") => Some(Matrix::Bt709),
            _ => None,
        },
        ..Default::default()
    }
}

/// One source being played: a decoder with decode-ahead.
pub struct Stream {
    pub path: PathBuf,
    pub info: VideoInfo,
    pub index: Arc<FrameIndex>,
    ra: ReadAhead,
    generation: u64,
    /// Where playback started (frame, instant, rate in frames per frame-period).
    playing: Option<(u64, Instant, f64)>,
    /// A frame requested while paused.
    wanted: Option<u64>,
    /// The frame most recently handed out.
    pub shown: Option<u64>,
    /// Frames skipped because they were not decoded in time.
    pub dropped: u64,
}

impl Stream {
    /// The number of frames.
    pub fn frame_count(&self) -> u64 {
        self.info.frame_count as u64
    }

    /// The frame shown at a source time (seconds from the first frame).
    pub fn frame_at(&self, t: splice_model::Time) -> u64 {
        let (num, den) = t.as_ratio();
        let r = splice_media::Rational::new(num, den).unwrap_or(splice_media::Rational::ZERO);
        (self.index.frame_at(r) as u64).min(self.frame_count().saturating_sub(1))
    }

    /// The source time of a frame.
    pub fn time_of(&self, n: u64) -> splice_model::Time {
        let pts = self.index.pts.get(n as usize).copied().unwrap_or(0);
        let r = self.index.time_of(pts);
        splice_model::Time::from_ratio_round(i128::from(r.num), i128::from(r.den)).unwrap_or(splice_model::Time::ZERO)
    }

    /// Asks for frame `n` alone (paused): a seek or a step.
    pub fn seek(&mut self, n: u64) {
        let n = n.min(self.frame_count().saturating_sub(1));
        if self.playing.is_none() && (self.wanted == Some(n) || (self.wanted.is_none() && self.shown == Some(n))) {
            return;
        }
        self.playing = None;
        self.generation = self.ra.seek(n);
        self.wanted = Some(n);
    }

    /// The next [`Stream::seek`] hands out its frame even if it was the last one shown.
    pub fn show_again(&mut self) {
        self.shown = None;
    }

    /// Plays from `from` at `rate` (frames of source per frame of its own rate; negative is
    /// reverse). Whole-number rates above 1 skip frames (shuttle).
    pub fn play(&mut self, from: u64, rate: f64) {
        let direction = if rate < 0.0 { Direction::Reverse } else { Direction::Forward };
        let step = rate.abs().max(1.0) as u64;
        self.generation = self.ra.play(from.min(self.frame_count().saturating_sub(1)), direction, step);
        self.playing = Some((from, Instant::now(), rate));
        self.wanted = None;
    }

    /// Whether a picture has been asked for and not handed out yet, or it is playing.
    pub fn is_waiting(&self) -> bool {
        self.wanted.is_some() || self.playing.is_some()
    }

    /// Whether it is playing.
    pub fn is_playing(&self) -> bool {
        self.playing.is_some()
    }

    /// Stops producing frames.
    pub fn pause(&mut self) {
        if self.playing.take().is_some() {
            self.generation = self.ra.pause();
        }
    }

    /// The frame due now (while playing), from the wall clock.
    pub fn due(&self) -> Option<u64> {
        let (from, at, rate) = self.playing?;
        Some(self.index.frame_due(from, at.elapsed().as_secs_f64(), rate).min(self.frame_count().saturating_sub(1)))
    }

    /// Takes the frame to show now, if a new one is ready: the requested frame when paused, the
    /// frame due when playing.
    pub fn take(&mut self) -> Option<VideoFrame> {
        if let Some(n) = self.wanted {
            let f = self.ra.take(self.generation, n);
            if let Some(f) = &f {
                self.wanted = None;
                self.shown = Some(f.frame_number);
            }
            return f;
        }
        let (_, _, rate) = self.playing?;
        let due = self.due()?;
        let dir = if rate < 0.0 { Direction::Reverse } else { Direction::Forward };
        let (f, skipped) = self.ra.take_due(self.generation, due, dir);
        self.dropped += skipped;
        if let Some(f) = &f {
            self.shown = Some(f.frame_number);
        }
        f
    }

    /// Waits up to `timeout` for the requested frame (tests and still exports).
    pub fn wait(&mut self, timeout: std::time::Duration) -> Option<VideoFrame> {
        let n = self.wanted?;
        let f = self.ra.wait(self.generation, n, timeout);
        if let Some(f) = &f {
            self.wanted = None;
            self.shown = Some(f.frame_number);
        }
        f
    }

    /// The decoder's last error, if any.
    pub fn last_error(&self) -> Option<String> {
        self.ra.last_error()
    }

    /// Decode-ahead counters (for status lines and debugging).
    pub fn debug(&self) -> String {
        format!(
            "gen {} wanted {:?} shown {:?} playing {} queued {} {:?}",
            self.generation,
            self.wanted,
            self.shown,
            self.playing.is_some(),
            self.ra.queued(),
            self.ra.stats()
        )
    }
}

enum Slot {
    Opening(Receiver<Result<Stream, String>>),
    Ready(Box<Stream>),
    Failed(String),
}

/// Open streams by file and colour override, opened in the background.
pub struct Streams {
    cache: Arc<FrameCache>,
    index_cache: Option<Arc<IndexCache>>,
    slots: HashMap<(PathBuf, ColorOverride), (Slot, Instant)>,
    /// Most streams kept open (least recently used ones close).
    pub limit: usize,
}

/// What [`Streams::get`] found.
pub enum StreamState<'a> {
    Opening,
    Ready(&'a mut Stream),
    Failed(&'a str),
}

impl Streams {
    /// Streams sharing a frame cache of `cache_mib` MiB.
    pub fn new(cache_mib: usize) -> Streams {
        let index_cache = IndexCache::default_location().map(|d| Arc::new(IndexCache::new(d)));
        Streams { cache: FrameCache::new(cache_mib.max(64) << 20), index_cache, slots: HashMap::new(), limit: 6 }
    }

    /// The stream for a file, starting to open it if needed.
    pub fn get(&mut self, path: &Path, color: ColorOverride) -> StreamState<'_> {
        let key = (path.to_path_buf(), color);
        if !self.slots.contains_key(&key) {
            self.evict();
            let (tx, rx) = channel();
            let (p, cache, index_cache) = (path.to_path_buf(), self.cache.clone(), self.index_cache.clone());
            let _ = std::thread::Builder::new().name("splice-open".into()).spawn(move || {
                let _ = tx.send(open_stream(&p, color, cache, index_cache));
            });
            self.slots.insert(key.clone(), (Slot::Opening(rx), Instant::now()));
        }
        let entry = self.slots.get_mut(&key).expect("inserted");
        entry.1 = Instant::now();
        if let Slot::Opening(rx) = &entry.0 {
            match rx.try_recv() {
                Ok(Ok(s)) => entry.0 = Slot::Ready(Box::new(s)),
                Ok(Err(e)) => entry.0 = Slot::Failed(e),
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
                Err(std::sync::mpsc::TryRecvError::Disconnected) => entry.0 = Slot::Failed("could not open".into()),
            }
        }
        match &mut entry.0 {
            Slot::Opening(_) => StreamState::Opening,
            Slot::Ready(s) => StreamState::Ready(s),
            Slot::Failed(e) => StreamState::Failed(e),
        }
    }

    /// Blocks until the stream for a file is open or failed (tests).
    pub fn wait_open(&mut self, path: &Path, color: ColorOverride, timeout: std::time::Duration) -> Result<(), String> {
        let deadline = Instant::now() + timeout;
        loop {
            match self.get(path, color) {
                StreamState::Ready(_) => return Ok(()),
                StreamState::Failed(e) => return Err(e.to_string()),
                StreamState::Opening if Instant::now() > deadline => return Err("timed out opening".into()),
                StreamState::Opening => std::thread::sleep(std::time::Duration::from_millis(5)),
            }
        }
    }

    /// Pauses every stream but `keep`.
    pub fn pause_others(&mut self, keep: Option<&Path>) {
        for ((p, _), (slot, _)) in self.slots.iter_mut() {
            if Some(p.as_path()) != keep
                && let Slot::Ready(s) = slot
            {
                s.pause();
            }
        }
    }

    /// Forgets a file (relinked or replaced).
    pub fn forget(&mut self, path: &Path) {
        self.slots.retain(|(p, _), _| p != path);
    }

    fn evict(&mut self) {
        while self.slots.len() >= self.limit.max(1) {
            let Some(oldest) = self.slots.iter().min_by_key(|(_, (_, at))| *at).map(|(k, _)| k.clone()) else { break };
            self.slots.remove(&oldest);
        }
    }
}

fn open_stream(
    path: &Path,
    color: ColorOverride,
    cache: Arc<FrameCache>,
    index_cache: Option<Arc<IndexCache>>,
) -> Result<Stream, String> {
    splice_media::init();
    let hw = match std::env::var("SPLICE_HW").as_deref() {
        Ok("none") | Err(_) => HwPreference::Software,
        Ok(_) => HwPreference::Auto,
    };
    let options =
        VideoOptions { hw, threads: Some(VideoOptions::threads_for(2)), color, index_cache, ..Default::default() };
    let dec = VideoDecoder::open(path, &options).map_err(|e| format!("{}: {e}", path.display()))?;
    let info = dec.info().clone();
    let index = dec.index().clone();
    let ra = ReadAhead::for_decoder(splice_media::readahead::Owned(dec), cache, 6).map_err(|e| e.to_string())?;
    Ok(Stream {
        path: path.to_path_buf(),
        info,
        index,
        ra,
        generation: 0,
        playing: None,
        wanted: None,
        shown: None,
        dropped: 0,
    })
}
