//! Decoded frames as plain data: planes of 8- or 16-bit samples plus the layout and colour
//! information a renderer needs to interpret them.

use serde::Serialize;

use crate::color::ColorInfo;
use crate::ffi::{self, RawPixDesc, pixflag};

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

/// A decoded picture in system memory.
#[derive(Clone, Debug)]
pub struct VideoFrame {
    pub width: u32,
    pub height: u32,
    pub layout: PixelLayout,
    pub planes: Vec<Plane>,
    pub color: ColorInfo,
    /// Presentation timestamp in the stream time base.
    pub pts: i64,
    /// Seconds from the start of the stream's first frame.
    pub time: f64,
    /// Position in presentation order, counted from the first shown frame.
    pub frame_number: u64,
    pub decoder: DecoderKind,
    /// The FFmpeg format the decoder produced, before any conversion to `layout`.
    pub decoded_format: String,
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
}

/// Decoded audio as interleaved 32-bit float samples.
#[derive(Clone, Debug)]
pub struct AudioBlock {
    pub samples: Vec<f32>,
    pub channels: u16,
    pub rate: u32,
    /// Index of the first sample, counted from the audio stream's first sample at time zero of
    /// the media (see [`crate::MediaInfo::start`]). Negative if audio starts before video.
    pub first_sample: i64,
}

impl AudioBlock {
    pub fn frames(&self) -> usize {
        self.samples.len() / self.channels.max(1) as usize
    }
}
