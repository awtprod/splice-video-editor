//! Decoded frames: one type for pictures in system memory and on the GPU, plus the layout and
//! colour information a renderer needs to interpret them.
//!
//! A [`VideoFrame`] holds its pixels as [`Pixels`]:
//!
//! * [`Pixels::Cpu`]: planes of 8- or 16-bit samples that **reference the decoder's own
//!   buffers** (the `AVFrame`, reference counted). Nothing is copied into a `Vec`; cloning a
//!   frame clones a reference. FFmpeg's decoders allocate pictures from per-decoder buffer pools,
//!   and the crate's own conversions and hardware downloads use pools too ([`picture_allocations`]),
//!   so steady-state decoding makes no per-frame picture allocation. A picture is read with
//!   [`VideoFrame::plane`] row by row (line sizes, including negative ones, are the decoder's).
//! * [`Pixels::Hardware`]: a decoder surface (a VAAPI surface on Linux, a Direct3D 11 texture on
//!   Windows), kept alive as long as the frame is. [`HwSurface::map_dmabuf`] exports it as
//!   DMA-BUFs, [`HwSurface::d3d11_texture`] gives the texture, and [`VideoFrame::to_cpu`]
//!   downloads it into a pooled buffer.

use std::sync::Arc;

use ffmpeg_next as ff;
use serde::Serialize;

use crate::color::ColorInfo;
use crate::ffi::{self, HwApi, RawPixDesc, pixflag};
use crate::time::{Rational, Timestamp};
use crate::{Error, Result};

/// What the samples mean.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum Family {
    Yuv,
    Rgb,
    Gray,
}

/// Where one colour component lives in the planes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Component {
    pub plane: u8,
    /// Channel within a texel of that plane (0 for planar formats; 0/1 for NV12's CbCr).
    pub channel: u8,
    /// Right shift that puts the value in the low bits (6 for P010).
    pub shift: u8,
    /// Bits of the value.
    pub depth: u8,
}

/// One plane's storage.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct PlaneLayout {
    /// 1 or 2.
    pub bytes_per_sample: u8,
    /// Samples per texel: 1, 2 or 4.
    pub channels: u8,
    /// 0 for full resolution, else log2 of the subsampling.
    pub log2_w: u8,
    pub log2_h: u8,
}

/// A pixel layout the GPU converter reads directly: planar or semi-planar, little-endian,
/// 8- or 16-bit sample containers. Any other FFmpeg format is converted into one of these first.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PixelLayout {
    pub family: Family,
    /// Luma (or green) bit depth.
    pub bit_depth: u8,
    pub log2_chroma_w: u8,
    pub log2_chroma_h: u8,
    /// Y/R, Cb/G, Cr/B, A in that order (RGB formats are reordered to R, G, B).
    pub components: Vec<Component>,
    pub has_alpha: bool,
    pub planes: Vec<PlaneLayout>,
    /// FFmpeg's name for the format.
    pub ffmpeg_name: String,
}

impl PixelLayout {
    /// The chroma subsampling as a familiar string ("4:2:0", "4:2:2", "4:4:4").
    pub fn subsampling(&self) -> &'static str {
        match (self.log2_chroma_w, self.log2_chroma_h) {
            (0, 0) => "4:4:4",
            (1, 0) => "4:2:2",
            (1, 1) => "4:2:0",
            (2, 0) => "4:1:1",
            (0, 1) => "4:4:0",
            _ => "other",
        }
    }

    /// Builds the layout of an FFmpeg pixel format, or `None` if the GPU path cannot read it
    /// as is (packed 3-byte RGB, big-endian, bitstream, palette, float, Bayer, XYZ, samples
    /// wider than 16 bits, hardware).
    pub(crate) fn from_desc(desc: &RawPixDesc) -> Option<PixelLayout> {
        let unsupported = pixflag::BE
            | pixflag::PAL
            | pixflag::BITSTREAM
            | pixflag::HWACCEL
            | pixflag::BAYER
            | pixflag::FLOAT
            | pixflag::XYZ;
        if desc.flags & unsupported != 0 || desc.nb_components == 0 {
            return None;
        }
        let n = desc.nb_components as usize;
        let rgb = desc.flags & pixflag::RGB != 0;
        let has_alpha = desc.flags & pixflag::ALPHA != 0;
        let family = if rgb {
            Family::Rgb
        } else if n <= 2 {
            Family::Gray
        } else {
            Family::Yuv
        };
        let plane_count = desc.comp[..n].iter().map(|c| c.plane as usize + 1).max()?;
        let mut planes: Vec<Option<PlaneLayout>> = vec![None; plane_count];
        let mut components = Vec::with_capacity(n);
        for (i, c) in desc.comp[..n].iter().enumerate() {
            // 8- and 16-bit sample containers only: 32-bit integer samples (gray32, gbrap32)
            // would otherwise read as two 16-bit channels.
            if c.depth as u32 + c.shift as u32 > 16 {
                return None;
            }
            let bytes = if c.depth as u32 + c.shift as u32 > 8 { 2 } else { 1 };
            if c.step % bytes != 0 || c.offset % bytes != 0 {
                return None;
            }
            let channels = c.step / bytes;
            if !matches!(channels, 1 | 2 | 4) || c.offset / bytes >= channels {
                return None;
            }
            let chroma = family == Family::Yuv && (i == 1 || i == 2);
            let layout = PlaneLayout {
                bytes_per_sample: bytes,
                channels,
                log2_w: if chroma { desc.log2_chroma_w } else { 0 },
                log2_h: if chroma { desc.log2_chroma_h } else { 0 },
            };
            let slot = &mut planes[c.plane as usize];
            match slot {
                Some(existing) if *existing != layout => return None,
                _ => *slot = Some(layout),
            }
            components.push(Component { plane: c.plane, channel: c.offset / bytes, shift: c.shift, depth: c.depth });
        }
        let planes: Option<Vec<PlaneLayout>> = planes.into_iter().collect();
        Some(PixelLayout {
            family,
            bit_depth: desc.comp[0].depth,
            log2_chroma_w: desc.log2_chroma_w,
            log2_chroma_h: desc.log2_chroma_h,
            components,
            has_alpha,
            planes: planes?,
            ffmpeg_name: desc.name.clone(),
        })
    }
}

/// The layout of an FFmpeg pixel format, or `None` if it needs converting first.
pub fn layout_of(format: ffmpeg_next::format::Pixel) -> Option<PixelLayout> {
    ffi::pix_fmt_desc(format).and_then(|d| PixelLayout::from_desc(&d))
}

/// Every FFmpeg pixel format the GPU path reads as is (those [`layout_of`] describes): the
/// layouts the shader generator must handle.
pub fn direct_formats() -> Vec<ffmpeg_next::format::Pixel> {
    ffi::all_pix_fmts().into_iter().filter(|&f| layout_of(f).is_some()).collect()
}

/// Which decoder produced a frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum DecoderKind {
    Software,
    Hardware(ffi::HwApi),
}

impl std::fmt::Display for DecoderKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DecoderKind::Software => write!(f, "software"),
            DecoderKind::Hardware(api) => write!(f, "{api:?}"),
        }
    }
}

/// One plane's samples, tightly packed rows of `row_bytes` (no padding). Used to build frames
/// by hand ([`VideoFrame::from_planes`]); decoded frames reference the decoder's buffers instead.
#[derive(Clone, Debug)]
pub struct Plane {
    pub data: Vec<u8>,
    pub width: u32,
    pub height: u32,
    /// Bytes per row in `data` (= width × channels × bytes per sample).
    pub row_bytes: usize,
}

/// How much of a picture's edges a file says is not part of it, in pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct Border {
    pub left: u32,
    pub top: u32,
    pub right: u32,
    pub bottom: u32,
}

impl Border {
    /// What is left of a picture of this size, if anything is.
    pub fn inside(&self, (w, h): (u32, u32)) -> Option<(u32, u32)> {
        let left = |all: u32, a: u32, b: u32| all.checked_sub(a.checked_add(b)?).filter(|n| *n > 0);
        Some((left(w, self.left, self.right)?, left(h, self.top, self.bottom)?))
    }
}

/// Size of one plane of a picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PlaneGeom {
    width: u32,
    height: u32,
    /// Bytes of samples per row (width × channels × bytes per sample).
    row_bytes: usize,
    /// Distance between rows in the backing buffer (negative for bottom-up images).
    stride: isize,
}

enum Storage {
    /// The decoder's (or a pool's) reference-counted frame.
    Av(ff::frame::Video),
    /// Planes built by hand.
    Owned(Vec<Plane>),
}

struct CpuInner {
    storage: Storage,
    planes: Vec<PlaneGeom>,
}

/// A picture in system memory: the decoder's reference-counted buffers, never a copy.
#[derive(Clone)]
pub struct CpuPicture(Arc<CpuInner>);

impl CpuPicture {
    /// Wraps a decoded software frame whose layout is `layout`. Fails if a plane the layout needs
    /// is missing or narrower than its rows.
    pub(crate) fn wrap(frame: ff::frame::Video, layout: &PixelLayout) -> Result<CpuPicture> {
        let (w, h) = (frame.width(), frame.height());
        let mut planes = Vec::with_capacity(layout.planes.len());
        for (i, pl) in layout.planes.iter().enumerate() {
            let width = w.div_ceil(1 << pl.log2_w);
            let height = h.div_ceil(1 << pl.log2_h);
            let row_bytes = width as usize * pl.channels as usize * pl.bytes_per_sample as usize;
            let stride = ffi::plane_geometry(&frame, i, row_bytes)
                .ok_or_else(|| Error::Unsupported(format!("plane {i} of a {w}×{h} frame is missing or short")))?;
            planes.push(PlaneGeom { width, height, row_bytes, stride });
        }
        Ok(CpuPicture(Arc::new(CpuInner { storage: Storage::Av(frame), planes })))
    }

    /// This picture without `b`, whose sizes divide by the layout's subsampling.
    fn without(&self, b: &Border, layout: &PixelLayout) -> Result<CpuPicture> {
        let planes = match &self.0.storage {
            Storage::Av(f) => {
                let f = ffi::without(f, b).ok_or_else(|| Error::Unsupported("a picture's border".into()))?;
                return CpuPicture::wrap(f, layout);
            }
            Storage::Owned(p) => p,
        };
        let part = |(p, l): (&Plane, &crate::frame::PlaneLayout)| {
            let sample = l.channels as usize * l.bytes_per_sample as usize;
            let (width, height) =
                (p.width - ((b.left + b.right) >> l.log2_w), p.height - ((b.top + b.bottom) >> l.log2_h));
            let (from, row_bytes) = ((b.left >> l.log2_w) as usize * sample, width as usize * sample);
            let rows = p.data.chunks_exact(p.row_bytes).skip((b.top >> l.log2_h) as usize).take(height as usize);
            let data = rows.flat_map(|r| &r[from..from + row_bytes]).copied().collect();
            Plane { data, width, height, row_bytes }
        };
        Ok(CpuPicture::owned(planes.iter().zip(&layout.planes).map(part).collect()))
    }

    fn owned(planes: Vec<Plane>) -> CpuPicture {
        let geoms = planes
            .iter()
            .map(|p| PlaneGeom {
                width: p.width,
                height: p.height,
                row_bytes: p.row_bytes,
                stride: p.row_bytes as isize,
            })
            .collect();
        CpuPicture(Arc::new(CpuInner { storage: Storage::Owned(planes), planes: geoms }))
    }

    /// The decoder's own frame, when the picture is one.
    pub(crate) fn frame(&self) -> Option<&ff::frame::Video> {
        match &self.0.storage {
            Storage::Av(f) => Some(f),
            Storage::Owned(_) => None,
        }
    }

    pub fn plane_count(&self) -> usize {
        self.0.planes.len()
    }

    pub fn plane(&self, i: usize) -> Option<PlaneRef<'_>> {
        let g = *self.0.planes.get(i)?;
        let src = match &self.0.storage {
            Storage::Av(f) => PlaneSrc::Av(f, i),
            Storage::Owned(p) => PlaneSrc::Owned(&p[i].data),
        };
        Some(PlaneRef { width: g.width, height: g.height, row_bytes: g.row_bytes, stride: g.stride, src })
    }

    /// Bytes of sample data (rows only, without line padding).
    pub fn byte_size(&self) -> usize {
        self.0.planes.iter().map(|p| p.row_bytes * p.height as usize).sum()
    }

    /// Identity of the backing buffer (diagnostics: pooled decoding recycles a few addresses).
    pub fn buffer_id(&self) -> Option<usize> {
        match &self.0.storage {
            Storage::Av(f) => ffi::frame_buffer_id(f),
            Storage::Owned(p) => p.first().map(|p| p.data.as_ptr() as usize),
        }
    }

    /// The planes of a picture built by hand, for their memory to be used again: `None` for a
    /// decoder's, and while anybody else has it.
    fn into_planes(self) -> Option<Vec<Plane>> {
        match Arc::into_inner(self.0)?.storage {
            Storage::Owned(p) => Some(p),
            Storage::Av(_) => None,
        }
    }

    /// How many references to this picture exist (frames, caches, queues).
    pub fn references(&self) -> usize {
        Arc::strong_count(&self.0)
    }
}

#[derive(Clone, Copy)]
enum PlaneSrc<'a> {
    Av(&'a ff::frame::Video, usize),
    Owned(&'a [u8]),
}

/// One plane of a [`CpuPicture`], read row by row.
///
/// Its geometry is private and fixed when the picture is wrapped: [`CpuPicture::wrap`] checks
/// that the decoder's plane holds `height` rows of at least `row_bytes` bytes, and the raw row
/// access in `ffi::plane_row` relies on exactly these values. Safe code can read them, never
/// change them.
///
/// ```compile_fail
/// # fn f(p: &mut splice_media::PlaneRef<'_>) {
/// p.height = 1 << 20; // the geometry the raw row access relies on cannot be changed
/// # }
/// ```
pub struct PlaneRef<'a> {
    width: u32,
    height: u32,
    row_bytes: usize,
    stride: isize,
    src: PlaneSrc<'a>,
}

impl<'a> PlaneRef<'a> {
    /// Samples per row.
    pub fn width(&self) -> u32 {
        self.width
    }

    /// Rows.
    pub fn height(&self) -> u32 {
        self.height
    }

    /// Bytes of samples per row.
    pub fn row_bytes(&self) -> usize {
        self.row_bytes
    }

    /// Distance between rows in the backing buffer (negative for bottom-up images).
    pub fn stride(&self) -> isize {
        self.stride
    }

    /// Another reference to the same plane (for splitting a copy across threads).
    pub fn clone_ref(&self) -> PlaneRef<'a> {
        PlaneRef {
            width: self.width,
            height: self.height,
            row_bytes: self.row_bytes,
            stride: self.stride,
            src: self.src,
        }
    }

    /// Row `y` (`row_bytes` bytes), or an empty slice past the last row.
    pub fn row(&self, y: u32) -> &'a [u8] {
        if y >= self.height {
            return &[];
        }
        match self.src {
            PlaneSrc::Av(f, i) => ffi::plane_row(f, i, self.row_bytes, self.height as usize, y as usize),
            PlaneSrc::Owned(d) => {
                let at = y as usize * self.row_bytes;
                d.get(at..at + self.row_bytes).unwrap_or(&[])
            }
        }
    }

    /// The rows as one tightly packed vector (tests and tools; playback never copies).
    pub fn to_vec(&self) -> Vec<u8> {
        let mut v = Vec::with_capacity(self.row_bytes * self.height as usize);
        for y in 0..self.height {
            v.extend_from_slice(self.row(y));
        }
        v
    }
}

/// A decoder surface on the GPU, alive as long as any frame referencing it.
#[derive(Clone)]
pub struct HwSurface(Arc<HwInner>);

struct HwInner {
    frame: ff::frame::Video,
    api: HwApi,
    sw_format: ff::format::Pixel,
}

impl HwSurface {
    pub(crate) fn wrap(frame: ff::frame::Video, api: HwApi) -> Result<HwSurface> {
        let sw_format = ffi::hw_sw_format(&frame).ok_or(Error::Unsupported("not a hardware frame".into()))?;
        Ok(HwSurface(Arc::new(HwInner { frame, api, sw_format })))
    }

    pub fn api(&self) -> HwApi {
        self.0.api
    }

    /// The software format the surface holds (NV12, P010, ...).
    pub fn sw_format(&self) -> ff::format::Pixel {
        self.0.sw_format
    }

    /// The surface's allocated size (the frames context's; larger than the picture when the
    /// stream is cropped, e.g. 1920×1088 for 1080p H.264).
    pub fn allocated_size(&self) -> Option<(u32, u32)> {
        ffi::hw_frames_geometry(&self.0.frame).map(|(_, w, h)| (w, h))
    }

    /// Copies the surface into a pooled system-memory picture.
    pub fn download(&self) -> Result<CpuPicture> {
        let layout = layout_of(self.0.sw_format)
            .ok_or_else(|| Error::Unsupported(format!("surface format {:?}", self.0.sw_format)))?;
        let frame = ffi::download_hw_frame(&self.0.frame).map_err(Error::Decode)?;
        CpuPicture::wrap(frame, &layout)
    }

    /// Exports the surface as DMA-BUF planes (VAAPI). The mapping holds a reference to the
    /// surface, so the decoder cannot reuse it while the mapping lives.
    #[cfg(target_os = "linux")]
    pub fn map_dmabuf(&self) -> Result<ffi::DmabufFrame> {
        ffi::map_dmabuf(&self.0.frame).map_err(Error::Decode)
    }

    /// The `ID3D11Texture2D*` and array slice of a D3D11VA surface, as raw values valid while
    /// this surface (or a clone) is alive. `None` for other APIs.
    pub fn d3d11_texture(&self) -> Option<D3d11Texture> {
        (self.0.api == HwApi::D3d11va).then(|| {
            let (texture, slice) = ffi::hw_d3d11_texture(&self.0.frame);
            D3d11Texture { texture, slice: slice as u32 }
        })
    }

    pub fn references(&self) -> usize {
        Arc::strong_count(&self.0)
    }
}

/// A Direct3D 11 decoder surface: an array texture and the slice holding this picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct D3d11Texture {
    /// `ID3D11Texture2D*` (not reference counted here: valid while the [`HwSurface`] lives).
    pub texture: usize,
    pub slice: u32,
}

/// Where a frame's pixels are.
#[derive(Clone)]
pub enum Pixels {
    Cpu(CpuPicture),
    Hardware(HwSurface),
}

impl std::fmt::Debug for Pixels {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Pixels::Cpu(p) => write!(f, "Cpu({} planes, {} bytes)", p.plane_count(), p.byte_size()),
            Pixels::Hardware(h) => write!(f, "Hardware({:?}, {:?})", h.api(), h.sw_format()),
        }
    }
}

/// New picture buffers this crate's pools have allocated so far (conversions and hardware
/// downloads; decoders use FFmpeg's internal pools). Flat in steady state.
pub fn picture_allocations() -> u64 {
    ffi::POOL_ALLOCATIONS.load(std::sync::atomic::Ordering::Relaxed)
}

/// Which field of an interlaced picture comes first in time.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum FieldOrder {
    TopFirst,
    BottomFirst,
}

/// How a decoded picture samples time.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum ScanType {
    /// One instant per picture.
    Progressive,
    /// Both fields woven into this picture, taken half a frame period apart (H.264 MBAFF or
    /// PAFF field pairs, interlaced ProRes/DNx/MPEG-2). Deinterlacing or field-dominance
    /// handling is downstream's job.
    Interlaced(FieldOrder),
    /// This picture is a single field: half the frame height, shown at twice the frame rate
    /// (field-coded HEVC, which FFmpeg outputs one field per picture). `top` says which field.
    /// The index numbers fields, so frame N is field N.
    Field { top: bool },
}

/// How a picture is to be turned to stand upright, from the container's, the stream's or its own
/// display matrix. The decoder does it for quarter turns.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
pub struct Orientation {
    /// Degrees to rotate the decoded picture counter-clockwise for display (FFmpeg's
    /// `av_display_rotation_get`; a phone's portrait clip is typically −90). 0 when there is no
    /// display matrix.
    pub rotation_ccw: f64,
    /// The matrix also mirrors the picture horizontally (applied before the rotation).
    pub hflip: bool,
}

impl Orientation {
    /// Whether the decoder turns such a picture.
    pub fn is_turned(self) -> bool {
        crate::upright::Turn::of(self).is_some()
    }

    /// Where a place of the picture as it lies in the file is in the one that the decoder gives (fractions of
    /// its width and height).
    pub fn place(self, at: (f32, f32)) -> (f32, f32) {
        crate::upright::Turn::of(self).map_or(at, |t| t.place(at))
    }
}

/// What the alpha channel means.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum AlphaMode {
    /// The format has no alpha: the picture is opaque.
    None,
    /// Colour is not multiplied by alpha. FFmpeg's convention for decoded alpha unless a decoder
    /// says otherwise, and what ProRes 4444, DNxHR 444 with alpha, PNG and QuickTime Animation
    /// carry.
    Straight,
    /// Colour has been multiplied by alpha (the decoder said so; FFmpeg ≥ 8.1 `alpha_mode`).
    Premultiplied,
}

/// SMPTE ST 2086 mastering display colour volume (HDR10 static metadata).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct MasteringDisplay {
    /// CIE 1931 xy of the red, green and blue primaries, if present.
    pub primaries: Option<[[Rational; 2]; 3]>,
    pub white_point: Option<[Rational; 2]>,
    /// cd/m², if present.
    pub min_luminance: Option<Rational>,
    pub max_luminance: Option<Rational>,
}

/// CTA-861.3 content light level (HDR10 static metadata), cd/m².
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct ContentLight {
    pub max_cll: u32,
    pub max_fall: u32,
}

/// A decoded picture, in system memory or on the GPU (see the module documentation).
///
/// Each frame carries its own format (size, layout, colour): a stream may change resolution
/// or pixel format mid-way, and [`crate::VideoInfo`] follows the last frame decoded. Cloning is
/// cheap: the pixels are reference counted.
#[derive(Clone, Debug)]
pub struct VideoFrame {
    pub width: u32,
    pub height: u32,
    /// How many times the picture was halved for a reduced playback resolution
    /// ([`crate::reduce`]; 0: it is whole), and its whole size.
    pub halvings: u8,
    pub full: (u32, u32),
    /// How the samples are laid out: for a hardware surface, the layout of the software format
    /// it holds (NV12, P010), which is also how its DMA-BUF planes are read.
    pub layout: PixelLayout,
    pub pixels: Pixels,
    pub color: ColorInfo,
    /// Presentation timestamp in `time_base` units.
    pub pts: i64,
    /// The stream time base.
    pub time_base: Rational,
    /// Exact seconds from the first shown frame (`(pts - first pts) × time_base`).
    pub time: Rational,
    /// How long the frame is shown, in `time_base` units: up to the next frame's pts, else
    /// the decoder's duration, else one frame at the stream's frame rate.
    pub duration: i64,
    /// Position in presentation order, counted from the first shown frame.
    pub frame_number: u64,
    pub decoder: DecoderKind,
    /// The FFmpeg format the decoder produced, before any conversion to `layout`.
    pub decoded_format: String,
    /// Pixel aspect ratio (width / height of one sample); `None` if the stream does not say
    /// (treat as square).
    pub sample_aspect_ratio: Option<Rational>,
    /// What is left to do to show it upright: nothing, unless the file asks for an odd angle.
    pub orientation: Orientation,
    pub scan: ScanType,
    pub alpha: AlphaMode,
    pub mastering_display: Option<MasteringDisplay>,
    pub content_light: Option<ContentLight>,
}

impl VideoFrame {
    /// The system-memory picture, if the pixels are there.
    pub fn cpu(&self) -> Option<&CpuPicture> {
        match &self.pixels {
            Pixels::Cpu(p) => Some(p),
            Pixels::Hardware(_) => None,
        }
    }

    pub fn hardware(&self) -> Option<&HwSurface> {
        match &self.pixels {
            Pixels::Hardware(h) => Some(h),
            Pixels::Cpu(_) => None,
        }
    }

    /// Plane `i` of a system-memory picture (`None` for a hardware surface).
    pub fn plane(&self, i: usize) -> Option<PlaneRef<'_>> {
        self.cpu()?.plane(i)
    }

    /// Number of planes the layout has.
    pub fn plane_count(&self) -> usize {
        self.layout.planes.len()
    }

    /// The same frame in system memory: itself if it already is, else the hardware surface
    /// downloaded into a pooled buffer.
    pub fn to_cpu(&self) -> Result<VideoFrame> {
        match &self.pixels {
            Pixels::Cpu(_) => Ok(self.clone()),
            Pixels::Hardware(h) => Ok(VideoFrame { pixels: Pixels::Cpu(h.download()?), ..self.clone() }),
        }
    }

    /// The picture without its border (of the whole picture: a halved one has less of it). To whole
    /// samples of every plane, so up to a pixel more than that is taken off. As it is where nothing
    /// would be left.
    pub fn without(&self, border: &Border) -> Result<VideoFrame> {
        // (To pairs at least, and to what the planes with the fewest samples take.)
        let step = |log2: fn(&PlaneLayout) -> u8| {
            1u32.checked_shl(self.layout.planes.iter().map(|p| log2(p).into()).max().unwrap_or(0).max(1))
        };
        let whole = |n: u32, step: Option<u32>| {
            n.div_ceil(1u32.checked_shl(self.halvings.into())?).checked_next_multiple_of(step?)
        };
        let (across, down) = (step(|p| p.log2_w), step(|p| p.log2_h));
        let taken = || {
            Some(Border {
                left: whole(border.left, across)?,
                top: whole(border.top, down)?,
                right: whole(border.right, across)?,
                bottom: whole(border.bottom, down)?,
            })
        };
        let mut f = self.to_cpu()?;
        let left = || {
            let b = taken()?;
            Some((b, b.inside((f.width, f.height))?, border.inside(f.full)?))
        };
        let Some((b, (w, h), (fw, fh))) = left() else { return Ok(f) };
        if let Pixels::Cpu(p) = &f.pixels {
            f.pixels = Pixels::Cpu(p.without(&b, &f.layout)?);
            (f.width, f.height, f.full) = (w, h, (fw, fh));
        }
        Ok(f)
    }

    /// Reads one sample (already shifted down to its `depth` bits): for tests and tools. A
    /// hardware frame (or a position outside the picture) reads as 0.
    pub fn sample(&self, component: usize, x: u32, y: u32) -> u32 {
        let c = self.layout.components[component];
        let pl = self.layout.planes[c.plane as usize];
        let Some(plane) = self.plane(c.plane as usize) else { return 0 };
        let (px, py) = ((x >> pl.log2_w) as usize, y >> pl.log2_h);
        let bytes = pl.bytes_per_sample as usize;
        let row = plane.row(py);
        let at = (px * pl.channels as usize + c.channel as usize) * bytes;
        let raw = match (bytes, row.get(at..at + bytes)) {
            (2, Some(b)) => u16::from_le_bytes([b[0], b[1]]) as u32,
            (_, Some(b)) => b[0] as u32,
            (_, None) => return 0,
        };
        (raw >> c.shift) & ((1u32 << c.depth) - 1)
    }

    /// Total bytes of sample data (0 for a hardware surface).
    pub fn byte_size(&self) -> usize {
        self.cpu().map_or(0, |p| p.byte_size())
    }

    /// The planes a frame was built from by hand ([`VideoFrame::from_planes`]), when nobody else has
    /// them: their memory can be used again.
    pub fn into_planes(self) -> Option<Vec<Plane>> {
        match self.pixels {
            Pixels::Cpu(p) => p.into_planes(),
            _ => None,
        }
    }

    /// A frame built by hand (tests, tools): pts 0 in a 1/1 time base, one tick long,
    /// progressive, square pixels, straight alpha if the layout has alpha.
    pub fn from_planes(
        width: u32,
        height: u32,
        layout: PixelLayout,
        planes: Vec<Plane>,
        color: ColorInfo,
    ) -> VideoFrame {
        let alpha = if layout.has_alpha { AlphaMode::Straight } else { AlphaMode::None };
        VideoFrame {
            width,
            height,
            halvings: 0,
            full: (width, height),
            layout,
            pixels: Pixels::Cpu(CpuPicture::owned(planes)),
            color,
            pts: 0,
            time_base: Rational::ONE,
            time: Rational::ZERO,
            duration: 1,
            frame_number: 0,
            decoder: DecoderKind::Software,
            decoded_format: String::new(),
            sample_aspect_ratio: None,
            orientation: Orientation::default(),
            scan: ScanType::Progressive,
            alpha,
            mastering_display: None,
            content_light: None,
        }
    }

    /// The presentation timestamp with its time base.
    pub fn timestamp(&self) -> Timestamp {
        Timestamp::new(self.pts, self.time_base)
    }

    /// The display duration in seconds, exactly.
    pub fn duration_time(&self) -> Rational {
        Rational::from_int(self.duration) * self.time_base
    }

    /// [`VideoFrame::time`] (seconds from the first shown frame) as a project
    /// [`crate::Time`], losslessly (see [`crate::time`]).
    pub fn model_time(&self) -> std::result::Result<crate::Time, crate::InexactTime> {
        self.time.to_time()
    }

    /// [`VideoFrame::duration_time`] as a project [`crate::Time`], losslessly.
    pub fn model_duration(&self) -> std::result::Result<crate::Time, crate::InexactTime> {
        self.duration_time().to_time()
    }
}

/// Decoded audio as interleaved 32-bit float samples.
#[derive(Clone, Debug)]
pub struct AudioBlock {
    pub samples: Vec<f32>,
    pub channels: u16,
    pub rate: u32,
    /// Index of the first sample on the timeline: sample 0 is the timeline origin passed to
    /// [`crate::AudioDecoder::open`] (normally the first video frame). Negative if the audio
    /// starts before it.
    pub first_sample: i64,
}

impl AudioBlock {
    pub fn frames(&self) -> usize {
        self.samples.len() / self.channels.max(1) as usize
    }
}
