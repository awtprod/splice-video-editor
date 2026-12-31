//! Upload of decoded planes into plane textures **in the source's own format** (8/10/12/16-bit
//! samples, subsampled chroma), without intermediate copies.
//!
//! The path is: the decoder's `AVFrame` rows → a staging buffer from a small ring of mapped
//! buffers (the only CPU copy) → per-plane textures (a GPU copy, recorded and submitted at once
//! so it runs ahead of the composite that reads it). Nothing is converted here: conversion to
//! linear RGB happens per layer in the compositor, at output resolution. The cached unit of the
//! player's GPU frame cache is the resulting [`GpuFrame`].
//!
//! **Ring.** Each staging buffer is created mapped. After its copy is submitted it is unmapped
//! and `map_async` is requested at once; the mapping completes when the GPU has finished the
//! copy, and the buffer is free again. With [`RING`] buffers, up to that many uploads are in
//! flight before an upload has to wait for the GPU. wgpu keeps host-visible memory mapped
//! underneath, so a map/unmap cycle is bookkeeping, not a copy.
//!
//! **Textures** come from a pool keyed by format and size and go back to it when the last
//! [`GpuFrame`] using them is dropped, so steady-state playback creates no textures. Reusing a
//! texture while an earlier composite still reads it is safe: wgpu orders the new copy after
//! that read on the queue.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use splice_media::{AlphaMode, ColorInfo, PixelLayout, VideoFrame};

use crate::convert::check_size;
use crate::{Error, Gpu, Result};

/// Staging buffers in the ring.
pub const RING: usize = 4;

/// wgpu's required alignment of `bytes_per_row` in buffer-to-texture copies.
const ROW_ALIGN: usize = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT as usize;

/// The texture format of a plane and how many consecutive samples share a texel.
///
/// Samples narrower than four bytes are packed side by side, so every texel is at least four
/// bytes: an 8-bit plane becomes `Rgba8Uint` holding four samples, a 16-bit plane `Rg16Uint`
/// holding two, 8-bit CbCr pairs `Rgba8Uint` holding two pairs. The samples themselves are the
/// decoder's, unconverted (the compositor's shaders unpack them). This is purely for the copy:
/// on the UHD 630 a buffer-to-texture copy of 16.6 MB took 4.4 ms into `R16Uint` and 1.1 ms
/// into `Rg16Uint` (the same bytes).
pub(crate) fn plane_format(bytes: u8, channels: u8) -> Result<(wgpu::TextureFormat, u8)> {
    use wgpu::TextureFormat as F;
    Ok(match (bytes, channels) {
        (1, 1) => (F::Rgba8Uint, 4),
        (1, 2) => (F::Rgba8Uint, 2),
        (1, 4) => (F::Rgba8Uint, 1),
        (2, 1) => (F::Rg16Uint, 2),
        (2, 2) => (F::Rg16Uint, 1),
        (2, 4) => (F::Rgba16Uint, 1),
        _ => return Err(Error::Unsupported(format!("{bytes}-byte {channels}-channel plane"))),
    })
}

/// Channels of an integer texture format.
fn format_channels(f: wgpu::TextureFormat) -> u8 {
    use wgpu::TextureFormat as F;
    match f {
        F::R8Uint | F::R16Uint | F::R32Uint => 1,
        F::Rg8Uint | F::Rg16Uint | F::Rg32Uint => 2,
        _ => 4,
    }
}

type TextureKey = (wgpu::TextureFormat, u32, u32);

/// Spare texture memory a pool may hold before it lets go of sizes it has not used lately.
const SPARE_CAP: u64 = 512 << 20;
/// The sizes used last are never let go of (a frame's own planes), whatever the cap: of each, those
/// of one frame stay ([`planes`]).
const KEEP_KEYS: usize = 8;

/// How many spares of this size stay whatever the cap: a frame's four planes at most, or two whole
/// frames where it is one texture. (Other formats can be a plane with its samples packed.)
fn planes(key: &TextureKey) -> usize {
    if key.0 == wgpu::TextureFormat::Rgba16Uint { 2 } else { 4 }
}

/// Plane textures by format and size, waiting to be reused. The spares are bounded: when their
/// bytes pass a cap, the sizes used longest ago go first (a session with many photo and title
/// sizes would otherwise keep a texture of every size until the app closes).
pub(crate) struct TexturePool {
    free: HashMap<TextureKey, Vec<wgpu::Texture>>,
    /// Textures created so far (diagnostics: flat in steady state).
    created: u64,
    /// Bytes of the spares in `free`.
    spare_bytes: u64,
    spare_cap: u64,
    /// When each size was last taken or returned (a counter, not a time).
    used: HashMap<TextureKey, u64>,
    clock: u64,
}

impl Default for TexturePool {
    fn default() -> Self {
        TexturePool {
            free: HashMap::new(),
            created: 0,
            spare_bytes: 0,
            spare_cap: SPARE_CAP,
            used: HashMap::new(),
            clock: 0,
        }
    }
}

fn texture_bytes(t: &wgpu::Texture) -> u64 {
    let texel = t.format().block_copy_size(None).unwrap_or(16) as u64;
    texel * t.width() as u64 * t.height() as u64
}

impl TexturePool {
    fn touch(&mut self, key: TextureKey) {
        self.clock += 1;
        self.used.insert(key, self.clock);
    }

    /// A spare of this size, if there is one. (Taking or missing counts as using the size.)
    fn take(&mut self, key: TextureKey) -> Option<wgpu::Texture> {
        self.touch(key);
        let t = self.free.get_mut(&key).and_then(|v| v.pop())?;
        self.spare_bytes -= texture_bytes(&t);
        Some(t)
    }

    /// Keeps a returned texture as a spare, then lets go of the oldest sizes if over the cap.
    fn give(&mut self, texture: wgpu::Texture) {
        let key = (texture.format(), texture.width(), texture.height());
        self.touch(key);
        let list = self.free.entry(key).or_default();
        // Keep a bounded number of spares per size.
        if list.len() < 2 * RING + 8 {
            self.spare_bytes += texture_bytes(&texture);
            list.push(texture);
        }
        self.trim();
    }

    fn trim(&mut self) {
        if self.spare_bytes <= self.spare_cap && self.used.len() <= 4 * KEEP_KEYS {
            return;
        }
        // The newest sizes are safe.
        let mut by_age: Vec<(u64, TextureKey)> = self.used.iter().map(|(k, t)| (*t, *k)).collect();
        by_age.sort_unstable_by_key(|a| std::cmp::Reverse(a.0));
        let old = by_age.split_off(KEEP_KEYS.min(by_age.len()));
        // Oldest first.
        for (_, key) in old.into_iter().rev() {
            if self.spare_bytes > self.spare_cap
                && let Some(list) = self.free.remove(&key)
            {
                self.spare_bytes -= list.iter().map(texture_bytes).sum::<u64>();
            }
            // A size with nothing spare needs no entry (it is added again when used).
            if self.free.get(&key).is_none_or(|l| l.is_empty()) {
                self.free.remove(&key);
                self.used.remove(&key);
            }
        }
        for (_, key) in by_age.iter().rev() {
            let Some(list) = self.free.get_mut(key) else { continue };
            while self.spare_bytes > self.spare_cap && list.len() > planes(key) {
                self.spare_bytes -= list.pop().map_or(0, |t| texture_bytes(&t));
            }
        }
    }
}

/// A plane texture that goes back to its pool when dropped (or an imported texture that does
/// not).
pub(crate) struct PlaneTexture {
    pub texture: wgpu::Texture,
    pool: Option<Arc<Mutex<TexturePool>>>,
}

impl Drop for PlaneTexture {
    fn drop(&mut self) {
        if let Some(pool) = &self.pool
            && let Ok(mut p) = pool.lock()
        {
            p.give(self.texture.clone());
        }
    }
}

/// A frame's planes on the GPU, in the source's format, with what the compositor needs to
/// convert them.
///
/// The frame owns its textures: they go back to the uploader's pool (or, imported, are
/// released to their external owner) only when the frame is dropped, so a frame that is still
/// referenced never changes. To keep a frame in a cache and show it, share it in an `Arc`.
pub struct GpuFrame {
    // Field order is drop order: the bind group and textures go before anything that keeps
    // their memory alive (an imported DMA-BUF mapping).
    pub(crate) bind: wgpu::BindGroup,
    pub(crate) planes: Vec<PlaneTexture>,
    /// Samples per texel, per plane.
    pub(crate) pack: Vec<u8>,
    pub layout: PixelLayout,
    pub color: ColorInfo,
    pub width: u32,
    pub height: u32,
    /// The size of the picture it shows: larger than `width`×`height` when that picture was
    /// decoded (or a nest drawn) at a fraction of its size for a monitor. Placing a frame goes
    /// by this size, so it lands where the whole picture would.
    pub full: (u32, u32),
    pub alpha: AlphaMode,
    /// Pixel aspect ratio (width / height of one sample), from the frame; `None` is square.
    pub sample_aspect_ratio: Option<splice_media::Rational>,
    pub frame_number: u64,
    /// The submission that wrote the planes.
    pub written_by: Option<wgpu::SubmissionIndex>,
    /// Bytes of sample data uploaded.
    pub bytes: usize,
    /// The last submission that read the planes (set by the compositor).
    pub(crate) last_use: Mutex<Option<wgpu::SubmissionIndex>>,
    /// Waits for `last_use` on drop (imported textures whose memory the keep-alive owns).
    pub(crate) wait_device: Option<wgpu::Device>,
    pub(crate) keepalive: Option<Box<dyn std::any::Any + Send + Sync>>,
}

impl GpuFrame {
    /// The plane textures. Crate-private: a pooled texture goes back to the pool when this
    /// frame drops, so no handle to it may outlive the frame (share the frame itself, in an
    /// `Arc`, instead).
    ///
    /// ```compile_fail
    /// # fn f(g: &splice_render::GpuFrame) {
    /// let escaped = g.textures()[0].clone(); // a pooled texture cannot be taken out of its frame
    /// # }
    /// ```
    #[allow(dead_code)]
    pub(crate) fn textures(&self) -> Vec<&wgpu::Texture> {
        self.planes.iter().map(|p| &p.texture).collect()
    }

    /// Wraps textures made elsewhere (imported DMA-BUF planes, tests). `keepalive` is dropped
    /// after the last composite that reads the textures has finished.
    #[allow(clippy::too_many_arguments)]
    pub fn from_textures(
        gpu: &Gpu,
        textures: Vec<wgpu::Texture>,
        layout: PixelLayout,
        color: ColorInfo,
        width: u32,
        height: u32,
        frame_number: u64,
        keepalive: Option<Box<dyn std::any::Any + Send + Sync>>,
    ) -> Result<GpuFrame> {
        check_size(gpu, width, height)?;
        if textures.len() != layout.planes.len() || textures.is_empty() || textures.len() > 4 {
            return Err(Error::Unsupported("textures do not match the layout's planes".into()));
        }
        let bind = frame_bind_group(gpu, &textures);
        let alpha = if layout.has_alpha { AlphaMode::Straight } else { AlphaMode::None };
        let pack = textures
            .iter()
            .zip(&layout.planes)
            .map(|(t, p)| (format_channels(t.format()) / p.channels.max(1)).max(1))
            .collect();
        Ok(GpuFrame {
            bind,
            pack,
            planes: textures.into_iter().map(|texture| PlaneTexture { texture, pool: None }).collect(),
            layout,
            color,
            width,
            height,
            full: (width, height),
            alpha,
            sample_aspect_ratio: None,
            frame_number,
            written_by: None,
            bytes: 0,
            last_use: Mutex::new(None),
            wait_device: keepalive.as_ref().map(|_| gpu.device.clone()),
            keepalive,
        })
    }

    /// Wraps pooled plane textures written on the GPU (the debayer's output).
    pub(crate) fn from_planes(
        gpu: &Gpu,
        planes: Vec<PlaneTexture>,
        layout: PixelLayout,
        color: ColorInfo,
        width: u32,
        height: u32,
        frame_number: u64,
    ) -> Result<GpuFrame> {
        check_size(gpu, width, height)?;
        if planes.len() != layout.planes.len() || planes.is_empty() || planes.len() > 4 {
            return Err(Error::Unsupported("textures do not match the layout's planes".into()));
        }
        let textures: Vec<wgpu::Texture> = planes.iter().map(|p| p.texture.clone()).collect();
        let bind = frame_bind_group(gpu, &textures);
        let pack = textures
            .iter()
            .zip(&layout.planes)
            .map(|(t, p)| (format_channels(t.format()) / p.channels.max(1)).max(1))
            .collect();
        Ok(GpuFrame {
            bind,
            pack,
            planes,
            alpha: if layout.has_alpha { AlphaMode::Straight } else { AlphaMode::None },
            layout,
            color,
            width,
            height,
            full: (width, height),
            sample_aspect_ratio: None,
            frame_number,
            written_by: None,
            bytes: 0,
            last_use: Mutex::new(None),
            wait_device: None,
            keepalive: None,
        })
    }

    pub(crate) fn mark_used(&self, submission: &wgpu::SubmissionIndex) {
        if let Ok(mut l) = self.last_use.lock() {
            *l = Some(submission.clone());
        }
    }
}

impl Drop for GpuFrame {
    fn drop(&mut self) {
        // Imported memory must outlive the GPU's last read of it.
        if let (Some(device), Some(keep)) = (&self.wait_device, self.keepalive.take()) {
            let last = self.last_use.lock().ok().and_then(|mut l| l.take());
            if let Some(index) = last {
                let _ = device.poll(wgpu::PollType::Wait { submission_index: Some(index), timeout: None });
            }
            self.planes.clear();
            drop(keep);
        }
    }
}

/// A texture from `pool` (or a new one with `usage`), going back to it when dropped. A pool
/// holds textures of one usage (the debayer keeps its own).
pub(crate) fn pooled_texture(
    pool: &Arc<Mutex<TexturePool>>,
    gpu: &Gpu,
    key: TextureKey,
    usage: wgpu::TextureUsages,
) -> PlaneTexture {
    let mut p = pool.lock().unwrap_or_else(|e| e.into_inner());
    let texture = match p.take(key) {
        Some(t) => t,
        None => {
            p.created += 1;
            gpu.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("pooled"),
                size: wgpu::Extent3d { width: key.1, height: key.2, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: key.0,
                usage,
                view_formats: &[],
            })
        }
    };
    PlaneTexture { texture, pool: Some(pool.clone()) }
}

/// A pooled texture that can be drawn into and read as a frame plane (frames the GPU renders:
/// a composite turned back into a layer, [`crate::Canvas::to_frame`]). It goes back to `pool`
/// when the frame holding it drops.
pub(crate) fn render_texture(
    gpu: &Gpu,
    pool: &Arc<Mutex<TexturePool>>,
    format: wgpu::TextureFormat,
    width: u32,
    height: u32,
) -> PlaneTexture {
    let key = (format, width, height);
    let texture = {
        let mut p = pool.lock().unwrap_or_else(|e| e.into_inner());
        match p.take(key) {
            Some(t) => t,
            None => {
                p.created += 1;
                gpu.device.create_texture(&wgpu::TextureDescriptor {
                    label: Some("rendered plane"),
                    size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format,
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                })
            }
        }
    };
    PlaneTexture { texture, pool: Some(pool.clone()) }
}

impl GpuFrame {
    /// A frame of one packed plane drawn on the GPU (see [`render_texture`]).
    pub(crate) fn rendered(
        gpu: &Gpu,
        plane: PlaneTexture,
        layout: PixelLayout,
        color: ColorInfo,
        alpha: AlphaMode,
        written_by: wgpu::SubmissionIndex,
    ) -> GpuFrame {
        let (width, height) = (plane.texture.width(), plane.texture.height());
        let bind = frame_bind_group(gpu, std::slice::from_ref(&plane.texture));
        GpuFrame {
            bind,
            pack: vec![1],
            planes: vec![plane],
            layout,
            color,
            width,
            height,
            full: (width, height),
            alpha,
            sample_aspect_ratio: None,
            frame_number: 0,
            written_by: Some(written_by),
            bytes: width as usize * height as usize * 8,
            last_use: Mutex::new(None),
            wait_device: None,
            keepalive: None,
        }
    }
}

pub(crate) fn frame_bind_group(gpu: &Gpu, textures: &[wgpu::Texture]) -> wgpu::BindGroup {
    let views: Vec<wgpu::TextureView> =
        (0..4).map(|i| textures.get(i).unwrap_or(&textures[0]).create_view(&Default::default())).collect();
    gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("frame planes"),
        layout: &gpu.frame_layout,
        entries: &[
            wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&views[0]) },
            wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&views[1]) },
            wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&views[2]) },
            wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(&views[3]) },
            wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::Sampler(&gpu.nearest) },
        ],
    })
}

const FREE: u8 = 0;
const PENDING: u8 = 1;
const FAILED: u8 = 2;

struct Staging {
    buffer: wgpu::Buffer,
    /// FREE: mapped and writable; PENDING: waiting for the GPU to finish its copy.
    state: Arc<AtomicU8>,
    submission: Option<wgpu::SubmissionIndex>,
}

#[derive(Clone, Copy, Debug, Default, serde::Serialize)]
pub struct UploadTimings {
    /// CPU time copying rows from the decoder's buffers into the staging buffer.
    pub copy_ms: f64,
    /// CPU time of the whole upload call (finding a buffer, copying, recording, submitting).
    pub cpu_ms: f64,
    /// Time spent waiting for a staging buffer to come back from the GPU.
    pub wait_ms: f64,
    pub bytes: usize,
}

/// Counters for the allocation report.
#[derive(Clone, Copy, Debug, Default, serde::Serialize)]
pub struct UploadCounters {
    pub uploads: u64,
    pub staging_buffers_created: u64,
    pub textures_created: u64,
    /// Bytes of plane textures waiting to be reused.
    pub spare_texture_bytes: u64,
}

/// Uploads frames into plane textures through a ring of staging buffers.
pub struct Uploader {
    ring: Vec<Staging>,
    next: usize,
    textures: Arc<Mutex<TexturePool>>,
    counters: UploadCounters,
    /// Threads that copy a large frame into the staging buffer.
    pub copy_threads: usize,
    pub last: UploadTimings,
}

impl Default for Uploader {
    fn default() -> Self {
        Self::new()
    }
}

/// A band of rows to copy: plane, first and last row, staging pitch, row bytes, destination.
type Band<'a> = (splice_media::PlaneRef<'a>, usize, usize, usize, usize, wgpu::WriteOnly<'a, [u8]>);

/// A band handed to a copy thread.
struct SendBand<'a>(Band<'a>);

// SAFETY: a `WriteOnly<'a, [u8]>` is a unique, write-only view of a range of mapped memory, the
// write-only counterpart of `&'a mut [u8]` (which is `Send`, since `u8` is). wgpu-types implements
// `Send` only for sized `T` (`unsafe impl<T: Send> Send for WriteOnly<'_, T>` carries the implicit
// `Sized` bound), which leaves slices out; nothing about a slice makes it thread-bound. The bands
// are carved from one mapped range with `split_at`, so they never overlap; nothing else touches
// the mapping until every copy thread has been joined (`std::thread::scope`), and only then is
// the buffer unmapped. `PlaneRef` is `Send` itself (it borrows a `Sync` decoded frame).
unsafe impl Send for SendBand<'_> {}

struct PlanePlan {
    format: wgpu::TextureFormat,
    pack: u8,
    /// Texture width (texels).
    width: u32,
    height: u32,
    row_bytes: usize,
    pitch: usize,
    offset: usize,
}

impl GpuFrame {
    /// The graphics memory its planes take.
    pub fn texture_bytes(&self) -> u64 {
        self.planes.iter().map(|p| texture_bytes(&p.texture)).sum()
    }
}

impl Uploader {
    pub fn new() -> Uploader {
        Uploader {
            ring: Vec::new(),
            next: 0,
            textures: Arc::default(),
            counters: UploadCounters::default(),
            copy_threads: std::thread::available_parallelism().map_or(2, |n| (n.get() / 4).clamp(1, 4)),
            last: UploadTimings::default(),
        }
    }

    /// Lets the pool of spare plane textures hold at most `bytes` (the default is 512 MiB; the
    /// sizes used last keep a frame's worth whatever the cap).
    pub fn with_spare_limit(self, bytes: u64) -> Uploader {
        self.textures.lock().unwrap_or_else(|e| e.into_inner()).spare_cap = bytes;
        self
    }

    pub fn counters(&self) -> UploadCounters {
        let mut c = self.counters;
        if let Ok(p) = self.textures.lock() {
            c.textures_created = p.created;
            c.spare_texture_bytes = p.spare_bytes;
        }
        c
    }

    fn texture(&self, gpu: &Gpu, key: TextureKey) -> PlaneTexture {
        let mut pool = self.textures.lock().unwrap_or_else(|e| e.into_inner());
        let texture = match pool.take(key) {
            Some(t) => t,
            None => {
                pool.created += 1;
                gpu.device.create_texture(&wgpu::TextureDescriptor {
                    label: Some("plane"),
                    size: wgpu::Extent3d { width: key.1, height: key.2, depth_or_array_layers: 1 },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: key.0,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                    view_formats: &[],
                })
            }
        };
        PlaneTexture { texture, pool: Some(self.textures.clone()) }
    }

    /// A free staging buffer of at least `size` bytes, waiting for the GPU if all are in use.
    fn staging(&mut self, gpu: &Gpu, size: u64) -> Result<usize> {
        let _ = gpu.device.poll(wgpu::PollType::Poll);
        if let Some(i) = (0..self.ring.len())
            .map(|k| (self.next + k) % self.ring.len())
            .find(|&i| self.ring[i].state.load(Ordering::Acquire) == FREE && self.ring[i].buffer.size() >= size)
        {
            return Ok(i);
        }
        gpu.check_buffer(size.next_multiple_of(1 << 20), "this picture")?;
        if self.ring.len() < RING {
            let staging = self.new_staging(gpu, size);
            self.ring.push(staging);
            return Ok(self.ring.len() - 1);
        }
        // All in flight: wait for the oldest (next in ring order), replacing it if too small.
        let i = self.next % self.ring.len();
        if let Some(index) = self.ring[i].submission.clone() {
            let _ = gpu.device.poll(wgpu::PollType::Wait { submission_index: Some(index), timeout: None });
        }
        let _ = gpu.device.poll(wgpu::PollType::Poll);
        let state = self.ring[i].state.load(Ordering::Acquire);
        if state != FREE || self.ring[i].buffer.size() < size {
            let staging = self.new_staging(gpu, size);
            self.ring[i] = staging;
        }
        Ok(i)
    }

    fn new_staging(&mut self, gpu: &Gpu, size: u64) -> Staging {
        self.counters.staging_buffers_created += 1;
        // Round up so small size changes do not churn buffers.
        let size = size.next_multiple_of(1 << 20);
        let buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("upload staging"),
            size,
            usage: wgpu::BufferUsages::MAP_WRITE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: true,
        });
        Staging { buffer, state: Arc::new(AtomicU8::new(FREE)), submission: None }
    }

    /// Uploads a system-memory frame's planes. Returns once the copy is submitted (not
    /// finished): composites that use the frame are ordered after it on the queue.
    ///
    /// A hardware frame is downloaded into a pooled buffer first (the zero-copy import lives in
    /// [`crate::dmabuf`] behind the `zero-copy` feature).
    pub fn upload(&mut self, gpu: &Gpu, frame: &VideoFrame) -> Result<GpuFrame> {
        let started = Instant::now();
        check_size(gpu, frame.width, frame.height)?;
        let cpu_frame;
        let frame = if frame.cpu().is_some() {
            frame
        } else {
            cpu_frame = frame.to_cpu().map_err(|e| Error::Unsupported(format!("download: {e}")))?;
            &cpu_frame
        };
        let picture = frame.cpu().ok_or(Error::Unsupported("no pixels".into()))?;
        if picture.plane_count() != frame.layout.planes.len() || picture.plane_count() == 0 || picture.plane_count() > 4
        {
            return Err(Error::Unsupported("frame planes do not match its layout".into()));
        }
        let mut plan = Vec::with_capacity(4);
        let mut total = 0usize;
        for (i, pl) in frame.layout.planes.iter().enumerate() {
            let p = picture.plane(i).ok_or(Error::Unsupported("missing plane".into()))?;
            let expected = p.width() as usize * pl.channels as usize * pl.bytes_per_sample as usize;
            if p.row_bytes() != expected || p.width() == 0 || p.height() == 0 {
                return Err(Error::Unsupported("plane data shorter than its size".into()));
            }
            let (format, pack) = plane_format(pl.bytes_per_sample, pl.channels)?;
            let texels = p.width().div_ceil(pack as u32);
            let texel_bytes = pack as usize * pl.channels as usize * pl.bytes_per_sample as usize;
            let pitch = (texels as usize * texel_bytes).next_multiple_of(ROW_ALIGN);
            plan.push(PlanePlan {
                format,
                pack,
                width: texels,
                height: p.height(),
                row_bytes: p.row_bytes(),
                pitch,
                offset: total,
            });
            total += pitch * p.height() as usize;
        }
        let waited = Instant::now();
        let slot = self.staging(gpu, total as u64)?;
        let wait_ms = waited.elapsed().as_secs_f64() * 1e3;
        let copy_started = Instant::now();
        {
            let staging = &self.ring[slot];
            let mut view = staging
                .buffer
                .slice(..total as u64)
                .get_mapped_range_mut()
                .map_err(|e| Error::Map(format!("staging buffer not mapped: {e:?}")))?;
            // wgpu hands mapped memory out write-only (it may be write-combined): rows are
            // copied straight from the decoder's buffer into their place in the staging buffer.
            // Large frames are copied in row bands on a few threads (one memcpy-bound core
            // does about 8 GB/s here; a UHD 4:2:2 10-bit frame is 33 MB).
            let mut rest = view.slice(..);
            let mut bands = Vec::new();
            let threads = if total >= 4 << 20 { self.copy_threads } else { 1 };
            let mut at = 0usize;
            for (i, pp) in plan.iter().enumerate() {
                let p = picture.plane(i).ok_or(Error::Unsupported("missing plane".into()))?;
                // Skip to the plane (planes are laid out back to back).
                let (_, tail) = rest.split_at(pp.offset - at);
                rest = tail;
                let rows = pp.height as usize;
                let per = rows.div_ceil(threads);
                let mut y0 = 0;
                while y0 < rows {
                    let y1 = (y0 + per).min(rows);
                    let (band, tail) = rest.split_at((y1 - y0) * pp.pitch);
                    rest = tail;
                    bands.push((p.clone_ref(), y0, y1, pp.pitch, pp.row_bytes, band));
                    y0 = y1;
                }
                at = pp.offset + rows * pp.pitch;
            }
            let copy = |(p, y0, y1, pitch, row_bytes, mut band): Band<'_>| -> bool {
                for y in y0..y1 {
                    let row = p.row(y as u32);
                    if row.len() != row_bytes {
                        return false;
                    }
                    let at = (y - y0) * pitch;
                    band.slice(at..at + row_bytes).copy_from_slice(row);
                }
                true
            };
            let ok = if threads <= 1 {
                bands.into_iter().all(copy)
            } else {
                // Deal the bands out round-robin: each thread gets a share of every plane.
                let mut per_thread: Vec<Vec<SendBand<'_>>> = (0..threads).map(|_| Vec::new()).collect();
                for (k, b) in bands.into_iter().enumerate() {
                    per_thread[k % threads].push(SendBand(b));
                }
                std::thread::scope(|sc| {
                    let handles: Vec<_> = per_thread
                        .into_iter()
                        .map(|work| sc.spawn(move || work.into_iter().all(|b| copy(b.0))))
                        .collect();
                    handles.into_iter().all(|h| h.join().unwrap_or(false))
                })
            };
            if !ok {
                return Err(Error::Unsupported("plane row shorter than its size".into()));
            }
        }
        let copy_ms = copy_started.elapsed().as_secs_f64() * 1e3;
        let scopes = crate::convert::Scopes::push(gpu);
        let staging = &mut self.ring[slot];
        staging.buffer.unmap();
        let planes: Vec<PlaneTexture> =
            plan.iter().map(|pp| self.texture(gpu, (pp.format, pp.width, pp.height))).collect();
        let staging = &mut self.ring[slot];
        let mut encoder = gpu.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("upload") });
        for (pp, tex) in plan.iter().zip(&planes) {
            encoder.copy_buffer_to_texture(
                wgpu::TexelCopyBufferInfo {
                    buffer: &staging.buffer,
                    layout: wgpu::TexelCopyBufferLayout {
                        offset: pp.offset as u64,
                        bytes_per_row: Some(pp.pitch as u32),
                        rows_per_image: Some(pp.height),
                    },
                },
                tex.texture.as_image_copy(),
                wgpu::Extent3d { width: pp.width, height: pp.height, depth_or_array_layers: 1 },
            );
        }
        let submission = gpu.submit([encoder.finish()]);
        staging.submission = Some(submission.clone());
        staging.state.store(PENDING, Ordering::Release);
        let state = staging.state.clone();
        staging.buffer.slice(..).map_async(wgpu::MapMode::Write, move |r| {
            state.store(if r.is_ok() { FREE } else { FAILED }, Ordering::Release);
        });
        self.next = (slot + 1) % RING.max(1);
        scopes.pop()?;
        let textures: Vec<wgpu::Texture> = planes.iter().map(|p| p.texture.clone()).collect();
        let bind = frame_bind_group(gpu, &textures);
        self.counters.uploads += 1;
        self.last = UploadTimings {
            copy_ms,
            cpu_ms: started.elapsed().as_secs_f64() * 1e3,
            wait_ms,
            bytes: plan.iter().map(|p| p.row_bytes * p.height as usize).sum(),
        };
        Ok(GpuFrame {
            bind,
            planes,
            pack: plan.iter().map(|p| p.pack).collect(),
            layout: frame.layout.clone(),
            color: frame.color,
            width: frame.width,
            height: frame.height,
            full: frame.full,
            alpha: frame.alpha,
            sample_aspect_ratio: frame.sample_aspect_ratio,
            frame_number: frame.frame_number,
            written_by: Some(submission),
            bytes: self.last.bytes,
            last_use: Mutex::new(None),
            wait_device: None,
            keepalive: None,
        })
    }
}
