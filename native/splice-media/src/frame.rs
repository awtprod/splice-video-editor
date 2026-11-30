//! Decoded frames as plain data: planes of 8- or 16-bit samples plus the layout and colour
//! information a renderer needs to interpret them.

use serde::Serialize;

use crate::color::ColorInfo;
use crate::ffi::{self, RawPixDesc, pixflag};
use crate::time::{Rational, Timestamp};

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
            _ => "other",
        }
    }

    /// Builds the layout of an FFmpeg pixel format, or `None` if the GPU path cannot read it
    /// as is (packed 3-byte RGB, big-endian, bitstream, palette, float, Bayer, XYZ, hardware).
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

/// One plane's samples, tightly packed rows of `row_bytes` (no padding).
#[derive(Clone, Debug)]
pub struct Plane {
    pub data: Vec<u8>,
    pub width: u32,
    pub height: u32,
    /// Bytes per row in `data` (= width × channels × bytes per sample).
    pub row_bytes: usize,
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

/// How to show the picture upright, from the container or stream display matrix.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
pub struct Orientation {
    /// Degrees to rotate the decoded picture counter-clockwise for display (FFmpeg's
    /// `av_display_rotation_get`; a phone's portrait clip is typically −90). 0 when there is no
    /// display matrix.
    pub rotation_ccw: f64,
    /// The matrix also mirrors the picture horizontally (applied before the rotation).
    pub hflip: bool,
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

/// A decoded picture in system memory.
///
/// Each frame carries its own format (size, layout, colour): a stream may change resolution
/// or pixel format mid-way, and [`crate::VideoInfo`] follows the last frame decoded.
#[derive(Clone, Debug)]
pub struct VideoFrame {
    pub width: u32,
    pub height: u32,
    pub layout: PixelLayout,
    pub planes: Vec<Plane>,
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
    pub orientation: Orientation,
    pub scan: ScanType,
    pub alpha: AlphaMode,
    pub mastering_display: Option<MasteringDisplay>,
    pub content_light: Option<ContentLight>,
}

impl VideoFrame {
    /// Reads one sample (already shifted down to its `depth` bits) — for tests and tools.
    pub fn sample(&self, component: usize, x: u32, y: u32) -> u32 {
        let c = self.layout.components[component];
        let pl = self.layout.planes[c.plane as usize];
        let plane = &self.planes[c.plane as usize];
        let (px, py) = ((x >> pl.log2_w) as usize, (y >> pl.log2_h) as usize);
        let bytes = pl.bytes_per_sample as usize;
        let at = py * plane.row_bytes + (px * pl.channels as usize + c.channel as usize) * bytes;
        let raw = if bytes == 2 {
            u16::from_le_bytes([plane.data[at], plane.data[at + 1]]) as u32
        } else {
            plane.data[at] as u32
        };
        (raw >> c.shift) & ((1u32 << c.depth) - 1)
    }

    /// Total bytes of sample data.
    pub fn byte_size(&self) -> usize {
        self.planes.iter().map(|p| p.data.len()).sum()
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
            layout,
            planes,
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
