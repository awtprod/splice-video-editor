//! Encoding and muxing: rendered pictures (and sound) into a file, through the encoders the
//! LGPL 2.1 FFmpeg build has (`native/ffmpeg/build.sh`).
//!
//! | Codec | FFmpeg encoder | Picture handed in | Containers |
//! |---|---|---|---|
//! | ProRes 422 Proxy / LT / 422 / HQ | `prores_ks` profiles 0–3 | 4:2:2 10-bit | MOV, MXF |
//! | ProRes 4444 / 4444 XQ | `prores_ks` profiles 4–5 | 4:4:4 10-bit (+ alpha) | MOV, MXF |
//! | DNxHR LB / SQ / HQ | `dnxhd` (`dnxhr_lb`/`sq`/`hq`) | 4:2:2 8-bit | MOV, MXF |
//! | DNxHR HQX | `dnxhd` (`dnxhr_hqx`) | 4:2:2 10-bit | MOV, MXF |
//! | DNxHR 444 | `dnxhd` (`dnxhr_444`) | 4:4:4 10-bit | MOV, MXF |
//! | FFV1 | `ffv1` (level 3, slice CRCs) | 4:2:2 or 4:4:4 10-bit (+ alpha) | MOV, MKV |
//! | H.264 | `h264_vaapi` (Linux), `h264_nvenc`, `h264_amf`, `h264_mf` (Windows); the user's `libx264` | 4:2:0 8-bit | MP4, MOV |
//! | HEVC | `hevc_vaapi`, `hevc_nvenc`, `hevc_amf`, `hevc_mf`; the user's `libx265` | 4:2:0 8- or 10-bit | MP4, MOV |
//! | AV1 | `av1_vaapi`, `av1_nvenc`, `av1_amf`, `av1_mf`; the user's `libsvtav1` or `libaom-av1` | 4:2:0 8- or 10-bit | MP4, MKV |
//! | PNG, TIFF, DPX, OpenEXR | `png`, `tiff`, `dpx`, `exr` | R'G'B' or linear light ([`crate::pictures`]) | a folder of files |
//!
//! The shipped build has no software H.264 or HEVC encoder of its own: x264 and x265 are GPL. A
//! hardware encoder that is compiled in but has no device or driver fails to open, and the next
//! one is tried ([`HwEncoder::Auto`]). On Windows the last one is Media Foundation: for H.264
//! that is Microsoft's software encoder, which comes with Windows; for HEVC, the graphics
//! hardware's. After those, when [`EncodeSettings::external`] names one, the user's own `ffmpeg`
//! encodes in a separate process ([`crate::external`]). The report says which one ran.
//!
//! The encoder takes **planar** Y'CbCr (or R'G'B') samples in the format [`VideoCodec::planar`]
//! names; the caller (the render engine) writes them into an [`EncoderFrame`]. Formats a
//! hardware encoder needs (NV12, P010, a VAAPI surface) are made from it here, without filtering
//! (interleaving and upload only).
//!
//! Sound comes from an [`AudioSource`]: interleaved `f32` at a rate and channel count, read by
//! sample position (`splice-audio`'s `deliver` makes it from a sequence's mix). Sound is written
//! as 24-bit PCM in MOV and MXF and as AAC in MP4.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use ffmpeg_next as ff;

use crate::external::{self, ExternalFfmpeg};
use crate::ffi;
use crate::pictures::{self, Picture};
use crate::place::Leave;
use crate::time::{FrameRate, Rational};
use crate::{Error, Result};

/// ProRes flavours (`prores_ks` `profile`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize)]
pub enum ProRes {
    Proxy,
    Lt,
    Standard,
    Hq,
    P4444,
    P4444Xq,
}

/// DNxHR flavours (`dnxhd` `profile`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize)]
pub enum DnxHr {
    Lb,
    Sq,
    Hq,
    Hqx,
    R444,
}

/// Which hardware encoder family to use for H.264, HEVC and AV1.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize)]
pub enum HwEncoder {
    /// The first that opens: VAAPI then NVENC on Linux; NVENC, AMF, then Media Foundation on
    /// Windows; then the user's own FFmpeg, when there is one.
    Auto,
    Vaapi,
    Nvenc,
    Amf,
    MediaFoundation,
    /// The user's own `ffmpeg` program (libx264, libx265), in a separate process.
    External,
}

impl HwEncoder {
    fn suffix(self) -> &'static str {
        match self {
            HwEncoder::Vaapi => "vaapi",
            HwEncoder::Nvenc => "nvenc",
            HwEncoder::Amf => "amf",
            HwEncoder::MediaFoundation => "mf",
            HwEncoder::Auto | HwEncoder::External => "",
        }
    }

    fn candidates(self) -> Vec<HwEncoder> {
        match self {
            HwEncoder::Auto if cfg!(windows) => vec![HwEncoder::Nvenc, HwEncoder::Amf, HwEncoder::MediaFoundation],
            HwEncoder::Auto => vec![HwEncoder::Vaapi, HwEncoder::Nvenc],
            HwEncoder::External => Vec::new(),
            one => vec![one],
        }
    }

    pub fn parse(text: &str) -> Option<HwEncoder> {
        Some(match text {
            "auto" => HwEncoder::Auto,
            "vaapi" => HwEncoder::Vaapi,
            "nvenc" => HwEncoder::Nvenc,
            "amf" => HwEncoder::Amf,
            "mf" | "mediafoundation" => HwEncoder::MediaFoundation,
            "ffmpeg" => HwEncoder::External,
            _ => return None,
        })
    }
}

/// A video codec and its flavour.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize)]
pub enum VideoCodec {
    ProRes(ProRes),
    DnxHr(DnxHr),
    /// FFV1 at 10 bits; `chroma444` keeps full-resolution chroma, `alpha` an alpha plane.
    Ffv1 {
        chroma444: bool,
        alpha: bool,
    },
    H264(HwEncoder),
    /// HEVC Main (8-bit) or Main 10.
    Hevc {
        hw: HwEncoder,
        ten_bit: bool,
    },
    /// AV1 Main at 8 or 10 bits.
    Av1 {
        hw: HwEncoder,
        ten_bit: bool,
    },
    /// An image sequence: a file for each frame.
    Pictures(Picture),
}

/// What the planes hold.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize)]
pub enum Samples {
    /// Y'CbCr.
    Ycc,
    /// R'G'B', full range: planes G, B, R.
    Rgb,
    /// Linear light as `f32` (`depth` 16: a half float is what is kept), planes G, B, R.
    Light,
}

/// A planar sample layout: chroma subsampling (log2), bits per sample, alpha.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize)]
pub struct Planar {
    pub log2_chroma_w: u8,
    pub log2_chroma_h: u8,
    pub depth: u8,
    pub alpha: bool,
    pub samples: Samples,
}

impl Planar {
    /// The FFmpeg pixel format (little-endian planar).
    pub fn pixel(self) -> Option<ff::format::Pixel> {
        use ff::format::Pixel as P;
        match (self.samples, self.depth, self.alpha) {
            (Samples::Ycc, ..) => {}
            (Samples::Rgb, 8, false) => return Some(P::GBRP),
            (Samples::Rgb, 8, true) => return Some(P::GBRAP),
            (Samples::Rgb, 10, false) => return Some(P::GBRP10LE),
            (Samples::Rgb, 16, false) => return Some(P::GBRP16LE),
            (Samples::Light, _, false) => return Some(P::GBRPF32LE),
            _ => return None,
        }
        Some(match (self.log2_chroma_w, self.log2_chroma_h, self.depth, self.alpha) {
            (1, 1, 8, false) => P::YUV420P,
            (1, 0, 8, false) => P::YUV422P,
            (0, 0, 8, false) => P::YUV444P,
            (1, 1, 10, false) => P::YUV420P10LE,
            (1, 0, 10, false) => P::YUV422P10LE,
            (0, 0, 10, false) => P::YUV444P10LE,
            (1, 0, 10, true) => P::YUVA422P10LE,
            (0, 0, 10, true) => P::YUVA444P10LE,
            (0, 0, 12, false) => P::YUV444P12LE,
            (1, 0, 12, false) => P::YUV422P12LE,
            _ => return None,
        })
    }

    /// Bytes per sample.
    pub fn bytes(self) -> usize {
        match self.samples {
            Samples::Light => 4,
            _ if self.depth > 8 => 2,
            _ => 1,
        }
    }
}

impl VideoCodec {
    /// Parses a preset name: `prores_proxy`, `prores_lt`, `prores` / `prores_422`, `prores_hq`,
    /// `prores_4444`, `prores_4444xq`, `dnxhr_lb`, `dnxhr_sq`, `dnxhr_hq`, `dnxhr_hqx`,
    /// `dnxhr_444`, `ffv1`, `ffv1_444`, `ffv1_alpha`, `h264`, `h264_<hw>`, `hevc`, `hevc_10bit`,
    /// `hevc_<hw>`, `av1`, `av1_10bit`, `av1_<hw>`; `png`, `png_alpha`, `tiff`, `dpx`,
    /// `exr` (image sequences).
    pub fn parse(name: &str) -> Option<VideoCodec> {
        use VideoCodec as V;
        let name = name.to_ascii_lowercase().replace('-', "_");
        Some(match name.as_str() {
            "prores_proxy" => V::ProRes(ProRes::Proxy),
            "prores_lt" => V::ProRes(ProRes::Lt),
            "prores" | "prores_422" | "prores_standard" => V::ProRes(ProRes::Standard),
            "prores_hq" | "prores_422_hq" => V::ProRes(ProRes::Hq),
            "prores_4444" => V::ProRes(ProRes::P4444),
            "prores_4444xq" | "prores_4444_xq" => V::ProRes(ProRes::P4444Xq),
            "dnxhr_lb" => V::DnxHr(DnxHr::Lb),
            "dnxhr_sq" => V::DnxHr(DnxHr::Sq),
            "dnxhr_hq" | "dnxhr" => V::DnxHr(DnxHr::Hq),
            "dnxhr_hqx" => V::DnxHr(DnxHr::Hqx),
            "dnxhr_444" => V::DnxHr(DnxHr::R444),
            "ffv1" => V::Ffv1 { chroma444: false, alpha: false },
            "ffv1_444" => V::Ffv1 { chroma444: true, alpha: false },
            "ffv1_alpha" => V::Ffv1 { chroma444: true, alpha: true },
            "h264" => V::H264(HwEncoder::Auto),
            "hevc" | "h265" => V::Hevc { hw: HwEncoder::Auto, ten_bit: false },
            "hevc_10bit" | "hevc_main10" => V::Hevc { hw: HwEncoder::Auto, ten_bit: true },
            "av1" => V::Av1 { hw: HwEncoder::Auto, ten_bit: false },
            "av1_10bit" => V::Av1 { hw: HwEncoder::Auto, ten_bit: true },
            other if Picture::parse(other).is_some() => V::Pictures(Picture::parse(other)?),
            other => match (other.split_once('_')).and_then(|(c, hw)| Some((c, HwEncoder::parse(hw)?))) {
                Some(("h264", hw)) => V::H264(hw),
                Some(("av1", hw)) => V::Av1 { hw, ten_bit: false },
                _ => V::Hevc { hw: other.strip_prefix("hevc_").and_then(HwEncoder::parse)?, ten_bit: false },
            },
        })
    }

    /// Every preset name [`VideoCodec::parse`] knows.
    pub const PRESETS: &'static [&'static str] = &[
        "prores_proxy",
        "prores_lt",
        "prores",
        "prores_hq",
        "prores_4444",
        "prores_4444xq",
        "dnxhr_lb",
        "dnxhr_sq",
        "dnxhr_hq",
        "dnxhr_hqx",
        "dnxhr_444",
        "ffv1",
        "ffv1_444",
        "ffv1_alpha",
        "h264",
        "h264_vaapi",
        "h264_nvenc",
        "h264_amf",
        "h264_mf",
        "h264_ffmpeg",
        "hevc",
        "hevc_10bit",
        "hevc_vaapi",
        "hevc_nvenc",
        "hevc_amf",
        "hevc_mf",
        "hevc_ffmpeg",
        "av1",
        "av1_10bit",
        "av1_vaapi",
        "av1_nvenc",
        "av1_amf",
        "av1_mf",
        "av1_ffmpeg",
        "png",
        "png_alpha",
        "tiff",
        "dpx",
        "exr",
    ];

    /// The planar layout the caller hands in.
    pub fn planar(self) -> Planar {
        let p = |w, h, depth, alpha| Planar { log2_chroma_w: w, log2_chroma_h: h, depth, alpha, samples: Samples::Ycc };
        match self {
            VideoCodec::ProRes(ProRes::P4444 | ProRes::P4444Xq) => p(0, 0, 10, true),
            VideoCodec::ProRes(_) => p(1, 0, 10, false),
            VideoCodec::DnxHr(DnxHr::Lb | DnxHr::Sq | DnxHr::Hq) => p(1, 0, 8, false),
            VideoCodec::DnxHr(DnxHr::Hqx) => p(1, 0, 10, false),
            VideoCodec::DnxHr(DnxHr::R444) => p(0, 0, 10, false),
            VideoCodec::Ffv1 { chroma444, alpha } => p(if chroma444 { 0 } else { 1 }, 0, 10, alpha),
            VideoCodec::H264(_) => p(1, 1, 8, false),
            VideoCodec::Hevc { ten_bit, .. } | VideoCodec::Av1 { ten_bit, .. } => {
                p(1, 1, if ten_bit { 10 } else { 8 }, false)
            }
            VideoCodec::Pictures(kind) => {
                let (depth, alpha) = match kind {
                    Picture::Png { alpha } => (8, alpha),
                    Picture::Dpx => (10, false),
                    Picture::Tiff | Picture::Exr => (16, false),
                };
                let samples = if kind == Picture::Exr { Samples::Light } else { Samples::Rgb };
                Planar { samples, ..p(0, 0, depth, alpha) }
            }
        }
    }

    /// The colour an image sequence's samples are in.
    pub fn picture_color(self) -> Option<OutputColor> {
        let VideoCodec::Pictures(kind) = self else { return None };
        Some(OutputColor {
            matrix: crate::Matrix::Rgb,
            range: crate::Range::Full,
            transfer: if kind == Picture::Exr { crate::Transfer::Linear } else { crate::Transfer::Bt709 },
            ..OutputColor::default()
        })
    }

    /// What it is called.
    pub fn name(self) -> &'static str {
        match self {
            VideoCodec::ProRes(ProRes::Proxy) => "ProRes 422 Proxy",
            VideoCodec::ProRes(ProRes::Lt) => "ProRes 422 LT",
            VideoCodec::ProRes(ProRes::Standard) => "ProRes 422",
            VideoCodec::ProRes(ProRes::Hq) => "ProRes 422 HQ",
            VideoCodec::ProRes(ProRes::P4444) => "ProRes 4444",
            VideoCodec::ProRes(ProRes::P4444Xq) => "ProRes 4444 XQ",
            VideoCodec::DnxHr(DnxHr::Lb) => "DNxHR LB",
            VideoCodec::DnxHr(DnxHr::Sq) => "DNxHR SQ",
            VideoCodec::DnxHr(DnxHr::Hq) => "DNxHR HQ",
            VideoCodec::DnxHr(DnxHr::Hqx) => "DNxHR HQX",
            VideoCodec::DnxHr(DnxHr::R444) => "DNxHR 444",
            VideoCodec::Ffv1 { alpha: true, .. } => "FFV1 with alpha",
            VideoCodec::Ffv1 { .. } => "FFV1",
            VideoCodec::H264(_) => "H.264",
            VideoCodec::Hevc { ten_bit: false, .. } => "8-bit HEVC",
            VideoCodec::Hevc { .. } => "10-bit HEVC",
            VideoCodec::Av1 { ten_bit: false, .. } => "8-bit AV1",
            VideoCodec::Av1 { .. } => "10-bit AV1",
            VideoCodec::Pictures(Picture::Png { alpha: false }) => "A sequence of PNG pictures",
            VideoCodec::Pictures(Picture::Png { alpha: true }) => "A sequence of PNG pictures with alpha",
            VideoCodec::Pictures(Picture::Tiff) => "A sequence of TIFF pictures",
            VideoCodec::Pictures(Picture::Dpx) => "A sequence of DPX pictures",
            VideoCodec::Pictures(Picture::Exr) => "A sequence of OpenEXR pictures",
        }
    }

    /// Whether an export in it says its timecode: every video format, and DPX pictures at rates
    /// they have digits for.
    pub fn keeps_timecode(self, rate: FrameRate) -> bool {
        match self {
            VideoCodec::Pictures(kind) => kind == Picture::Dpx && pictures::dpx_counts(rate),
            _ => true,
        }
    }

    /// Long-GOP codecs (H.264, HEVC, AV1) as opposed to intra-only.
    pub fn is_long_gop(self) -> bool {
        self.family().is_some()
    }

    /// A long-GOP codec's name as its encoders have it, and for a person.
    pub fn family(self) -> Option<(&'static str, &'static str)> {
        match self {
            VideoCodec::H264(_) => Some(("h264", "H.264")),
            VideoCodec::Hevc { .. } => Some(("hevc", "HEVC")),
            VideoCodec::Av1 { .. } => Some(("av1", "AV1")),
            _ => None,
        }
    }

    /// Whether `container` can hold this codec.
    pub fn fits(self, container: Container) -> bool {
        matches!(
            (self, container),
            (VideoCodec::ProRes(_) | VideoCodec::DnxHr(_), Container::Mov | Container::Mxf)
                | (VideoCodec::Ffv1 { .. }, Container::Mov | Container::Mkv)
                | (VideoCodec::H264(_) | VideoCodec::Hevc { .. }, Container::Mp4 | Container::Mov | Container::Mkv)
                | (VideoCodec::Av1 { .. }, Container::Mp4 | Container::Mkv)
                | (VideoCodec::Pictures(_), Container::Pictures)
        )
    }
}

/// The file format.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize)]
pub enum Container {
    Mov,
    Mp4,
    Mxf,
    Mkv,
    /// A folder with a file for each frame ([`crate::pictures`]).
    Pictures,
}

impl Container {
    /// From a file name's extension.
    pub fn of_path(path: &Path) -> Option<Container> {
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        Some(match ext.as_str() {
            "mov" | "qt" => Container::Mov,
            "mp4" | "m4v" => Container::Mp4,
            "mxf" => Container::Mxf,
            "mkv" => Container::Mkv,
            e if Picture::is_extension(e) => Container::Pictures,
            _ => return None,
        })
    }

    fn name(self) -> &'static str {
        match self {
            Container::Mov => "MOV",
            Container::Mp4 => "MP4",
            Container::Mxf => "MXF",
            Container::Mkv => "MKV",
            Container::Pictures => "picture",
        }
    }

    fn muxer(self) -> &'static str {
        match self {
            Container::Mov => "mov",
            Container::Mp4 => "mp4",
            Container::Mxf => "mxf",
            Container::Mkv => "matroska",
            Container::Pictures => "image2",
        }
    }
}

/// The colour the picture is encoded in, written to the stream's tags. The caller converts to
/// it; the encoder only labels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub struct OutputColor {
    pub matrix: crate::Matrix,
    pub range: crate::Range,
    pub primaries: crate::Primaries,
    pub transfer: crate::Transfer,
}

impl Default for OutputColor {
    /// BT.709, limited range.
    fn default() -> Self {
        OutputColor {
            matrix: crate::Matrix::Bt709,
            range: crate::Range::Limited,
            primaries: crate::Primaries::Bt709,
            transfer: crate::Transfer::Bt709,
        }
    }
}

/// How sound is written.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub enum AudioCodec {
    /// 24-bit little-endian PCM (MOV, MXF, MKV).
    Pcm24,
    /// 16-bit little-endian PCM.
    Pcm16,
    /// AAC-LC at the given bits per second (MP4).
    Aac(u32),
}

/// A sound source for an export: interleaved `f32` samples at [`AudioSource::rate`], read by
/// position. `splice-audio`'s `deliver` implements it with the mix.
pub trait AudioSource: Send {
    fn rate(&self) -> u32;
    fn channels(&self) -> u16;
    /// Fills `out` (`out.len() / channels` sample frames) with the samples starting at sample
    /// `start` (0 = the export's first frame).
    fn read(&mut self, start: i64, out: &mut [f32]) -> Result<()>;
}

/// Digital silence (tests).
#[derive(Clone, Copy, Debug)]
pub struct Silence {
    pub rate: u32,
    pub channels: u16,
}

impl Default for Silence {
    fn default() -> Self {
        Silence { rate: 48_000, channels: 2 }
    }
}

impl AudioSource for Silence {
    fn rate(&self) -> u32 {
        self.rate
    }
    fn channels(&self) -> u16 {
        self.channels
    }
    fn read(&mut self, _start: i64, out: &mut [f32]) -> Result<()> {
        out.fill(0.0);
        Ok(())
    }
}

/// An encoder ([`EncodeReport::encoder`]) in words for a person.
pub fn describe_encoder(name: &str) -> String {
    let hardware = |what: &str| format!("this computer's graphics hardware ({what})");
    match name.rsplit('_').next() {
        Some("vaapi") => hardware("VAAPI"),
        Some("nvenc") => hardware("NVIDIA NVENC"),
        Some("amf") => hardware("AMD AMF"),
        Some("mf") if name == "h264_mf" => "Microsoft's software encoder, which comes with Windows".into(),
        Some("mf") => hardware("Media Foundation"),
        _ if ["libx26", "libsvtav1", "libaom"].iter().any(|l| name.starts_with(l)) => {
            format!("your own FFmpeg, {name}")
        }
        _ => name.into(),
    }
}

/// Everything an export file needs.
#[derive(Clone, Debug)]
pub struct EncodeSettings {
    pub codec: VideoCodec,
    pub container: Container,
    pub width: u32,
    pub height: u32,
    pub rate: FrameRate,
    pub color: OutputColor,
    /// Pixel aspect ratio written to the stream (`None`: square).
    pub sample_aspect_ratio: Option<Rational>,
    /// Bits per second for H.264 / HEVC. `None`: constant quality (see `quality`).
    pub bitrate: Option<u64>,
    /// Constant quality for H.264 / HEVC instead of a bit rate: a quantizer like x264's CRF
    /// (lower is better; 14–23 typical). VAAPI and NVENC use it as a constant QP, AMF as CQP,
    /// Media Foundation as its 0–100 quality. With neither this nor a bit rate, 20 (H.264) or
    /// 22 (HEVC), the reference's defaults; AV1's goes from 0 to 63, and 30 looks like those.
    pub quality: Option<u32>,
    /// Start timecode written to the file (`"01:00:00:00"`, `;` for drop-frame).
    pub timecode: Option<String>,
    /// Sound, or `None` for a picture-only file.
    pub audio: Option<AudioCodec>,
    /// A VAAPI render node (`/dev/dri/renderD128`) for VAAPI encoders; `None` for the default.
    pub hw_device: Option<String>,
    /// Encoder threads (`None`: one per core).
    pub threads: Option<usize>,
    /// The user's own FFmpeg, for H.264, HEVC and AV1 when nothing else opens (or when asked for:
    /// [`HwEncoder::External`]).
    pub external: Option<ExternalFfmpeg>,
    /// Set to cancel: an external program is killed at once, even while it is not reading (the
    /// caller stops writing for the encoders in this process).
    pub cancel: Option<Arc<AtomicBool>>,
    /// Asked, at the moment the finished file is put there, for the one file it may replace
    /// (`None`: any file at its destination). When another is there, the file gets a free name beside it
    /// ([`EncodeReport::path`]).
    pub replace: Option<Replace>,
}

/// Gives the leave to replace a file, or `None` when the caller has taken it back since.
#[derive(Clone)]
pub struct Replace(pub Arc<dyn Fn() -> Option<Leave> + Send + Sync>);

impl std::fmt::Debug for Replace {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Replace")
    }
}

/// How an H.264 or HEVC encoder spends its bits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RateControl {
    /// Constant quality (a quantizer, 0 to 51; AV1: to 63), else the bit rate.
    pub quality: Option<u32>,
    pub bitrate: u64,
    pub max_bitrate: u64,
}

impl EncodeSettings {
    pub fn new(codec: VideoCodec, container: Container, width: u32, height: u32, rate: FrameRate) -> EncodeSettings {
        EncodeSettings {
            codec,
            container,
            width,
            height,
            rate,
            color: codec.picture_color().unwrap_or_default(),
            sample_aspect_ratio: None,
            bitrate: None,
            quality: None,
            timecode: None,
            audio: match container {
                Container::Mp4 => Some(AudioCodec::Aac(256_000)),
                Container::Pictures => None,
                _ => Some(AudioCodec::Pcm24),
            },
            hw_device: None,
            threads: None,
            external: None,
            cancel: None,
            replace: None,
        }
    }

    /// The rate control for every H.264, HEVC and AV1 encoder. Without a bit rate, constant quality
    /// at the reference's defaults (CRF 20 for H.264, 22 for HEVC): a bit-rate default quantised
    /// small pictures coarsely enough on VAAPI to change burned-in frame codes
    /// (`native/README.md`, "Render engine").
    pub(crate) fn rate_control(&self) -> RateControl {
        let (default_quality, most) = match self.codec {
            VideoCodec::H264(_) => (20, 51),
            VideoCodec::Av1 { .. } => (30, 63),
            _ => (22, 51),
        };
        let quality = self.quality.or(self.bitrate.is_none().then_some(default_quality)).map(|q| q.min(most));
        let pixels = self.width as u64 * self.height as u64;
        let bitrate = self
            .bitrate
            .unwrap_or(((pixels as f64 * self.rate.as_f64() * 0.12) as u64).clamp(2_000_000, 200_000_000))
            .clamp(100_000, i32::MAX as u64);
        RateControl { quality, bitrate, max_bitrate: (bitrate * 3 / 2).min(i32::MAX as u64) }
    }
}

/// What an export did.
#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct EncodeReport {
    /// The FFmpeg encoder that ran (`prores_ks`, `h264_vaapi`, ...).
    pub encoder: String,
    /// Encoders tried before it and why they did not open.
    pub tried: Vec<String>,
    pub frames: u64,
    pub audio_samples: i64,
    pub bytes: u64,
    /// The file written: the destination, or a free name beside it ([`EncodeSettings::replace`]).
    /// An image sequence's folder.
    #[serde(skip)]
    pub path: PathBuf,
}

/// A picture to fill and hand to [`Encoder::write`]: planar samples in [`VideoCodec::planar`]'s
/// format, little-endian, `depth` bits in the low bits of each 16-bit sample.
pub struct EncoderFrame {
    frame: ff::frame::Video,
    planar: Planar,
}

impl EncoderFrame {
    /// Plane `i` (Y, Cb, Cr, A): its bytes and the stride between rows.
    pub fn plane_mut(&mut self, i: usize) -> (&mut [u8], usize) {
        let stride = self.frame.stride(i);
        (self.frame.data_mut(i), stride)
    }

    /// The planar layout of the samples.
    pub fn planar(&self) -> Planar {
        self.planar
    }

    pub fn width(&self) -> u32 {
        self.frame.width()
    }

    pub fn height(&self) -> u32 {
        self.frame.height()
    }

    /// Plane `i`'s size in samples.
    pub fn plane_size(&self, i: usize) -> (u32, u32) {
        let (w, h) = (self.frame.width(), self.frame.height());
        if i == 1 || i == 2 {
            let (sw, sh) = (self.planar.log2_chroma_w, self.planar.log2_chroma_h);
            (w.div_ceil(1 << sw), h.div_ceil(1 << sh))
        } else {
            (w, h)
        }
    }
}

struct AudioOut {
    encoder: ff::encoder::Audio,
    stream: usize,
    source: Box<dyn AudioSource>,
    /// Samples per encoder frame (0: any size).
    frame_size: usize,
    channels: usize,
    rate: u32,
    /// Samples handed to the encoder so far.
    written: i64,
    /// Samples read from the source but not yet handed over (a partial AAC frame).
    pending: Vec<f32>,
    codec: AudioCodec,
}

/// Where the pictures are encoded.
enum VideoOut {
    Linked(ff::encoder::Video),
    External(external::Process),
}

/// Writes one export file.
pub struct Encoder {
    output: ff::format::context::Output,
    video: VideoOut,
    /// The streams are declared and the header is written (at once, except for an external
    /// program: only its first packets say what the stream is).
    started: bool,
    video_stream: usize,
    video_time_base: ff::Rational,
    settings: EncodeSettings,
    planar: Planar,
    /// What the encoder wants when it is not the planar format (NV12, P010).
    convert_to: Option<(ff::format::Pixel, ffi::Scaler)>,
    hw_frames: Option<ffi::HwFrames>,
    _hw_device: Option<ffi::HwDevice>,
    audio: Option<AudioOut>,
    frames: u64,
    /// Pictures an external program has returned encoded.
    returned: u64,
    report: EncodeReport,
    /// The file being written; after `output` so it is removed only once the file is closed.
    partial: Partial,
}

/// The temporary file an export writes before it is complete. The destination is only replaced
/// when [`Encoder::finish`] has written the trailer and closed the file; dropping an unfinished
/// encoder (an error, a cancelled export, a panic unwinding) removes the temporary file and
/// leaves whatever was at the destination untouched.
struct Partial {
    temp: PathBuf,
    dest: PathBuf,
    published: bool,
    /// An image sequence: `temp` is a folder.
    folder: bool,
}

impl Partial {
    /// Reserves a temporary file beside `dest` that no other export (in this process or any
    /// other) is using: the name carries the process, a per-process counter and the clock, and
    /// the file is created exclusively (`create_new`), so two exports to one destination never
    /// share a file. Each guard removes only its own file.
    fn new(dest: &Path, folder: bool) -> Result<Partial> {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let name = dest.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "export".into());
        for _ in 0..64 {
            let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let nanos =
                std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos());
            let temp = dest.with_file_name(format!(".{name}.{}-{n}-{nanos:08x}.splice-partial", std::process::id()));
            let made = if folder { std::fs::create_dir(&temp) } else { crate::place::create(&temp, dest).map(|_| ()) };
            match made {
                Ok(()) => return Ok(Partial { temp, dest: dest.to_path_buf(), published: false, folder }),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(Error::Io(temp, e.kind())),
            }
        }
        Err(Error::Unsupported(format!("no free temporary name beside {}", dest.display())))
    }

    /// Puts the file in place (`replace`: of that file, or `None` of whatever is there), or
    /// beside it: where it is.
    fn publish(&mut self, replace: Option<&Replace>) -> Result<PathBuf> {
        let placed = match replace {
            _ if self.folder => pictures::place(&self.temp, &pictures::folder_of(&self.dest)),
            None => crate::place::replace(&self.temp, &self.dest).map(|()| self.dest.clone()),
            Some(r) => crate::place::place_if(&self.temp, &self.dest, || r.0()),
        };
        let path = placed.map_err(|e| Error::Io(self.dest.clone(), e.kind()))?;
        self.published = true;
        Ok(path)
    }
}

impl Drop for Partial {
    fn drop(&mut self) {
        if !self.published {
            let _ = if self.folder { std::fs::remove_dir_all(&self.temp) } else { std::fs::remove_file(&self.temp) };
        }
    }
}

/// What a stream and its pictures say of their colour.
fn labels(
    s: &EncodeSettings,
) -> (ff::color::Space, ff::color::Range, ff::color::Primaries, ff::color::TransferCharacteristic) {
    let (space, range, primaries, transfer) = color_tags(s.color);
    match s.codec {
        VideoCodec::Pictures(kind) if !kind.labelled() => {
            (space, range, ff::color::Primaries::Unspecified, ff::color::TransferCharacteristic::Unspecified)
        }
        _ => (space, range, primaries, transfer),
    }
}

pub(crate) fn color_tags(
    c: OutputColor,
) -> (ff::color::Space, ff::color::Range, ff::color::Primaries, ff::color::TransferCharacteristic) {
    use crate::{Matrix, Primaries, Range, Transfer};
    use ff::color::{Primaries as FP, Range as FR, Space as FS, TransferCharacteristic as FT};
    let space = match c.matrix {
        Matrix::Bt601 => FS::BT470BG,
        Matrix::Bt2020Ncl => FS::BT2020NCL,
        Matrix::Rgb => FS::RGB,
        _ => FS::BT709,
    };
    let range = match c.range {
        Range::Full => FR::JPEG,
        Range::Limited => FR::MPEG,
    };
    let primaries = match c.primaries {
        Primaries::Bt470bg => FP::BT470BG,
        Primaries::Smpte170m => FP::SMPTE170M,
        Primaries::Bt2020 => FP::BT2020,
        Primaries::DciP3 => FP::SMPTE431,
        Primaries::DisplayP3 => FP::SMPTE432,
        _ => FP::BT709,
    };
    let transfer = match c.transfer {
        Transfer::Pq => FT::SMPTE2084,
        Transfer::Hlg => FT::ARIB_STD_B67,
        Transfer::Srgb => FT::IEC61966_2_1,
        Transfer::Linear => FT::Linear,
        Transfer::Gamma22 => FT::GAMMA22,
        Transfer::Gamma28 => FT::GAMMA28,
        _ => FT::BT709,
    };
    (space, range, primaries, transfer)
}

fn opened_video(
    name: &str,
    settings: &EncodeSettings,
    format: ff::format::Pixel,
    global_header: bool,
    hw_frames: Option<&ffi::HwFrames>,
) -> std::result::Result<ff::encoder::Video, String> {
    let codec = ff::encoder::find_by_name(name).ok_or_else(|| format!("{name}: not in this FFmpeg build"))?;
    let mut ctx = ff::codec::Context::new_with_codec(codec).encoder().video().map_err(|e| format!("{name}: {e}"))?;
    ctx.set_width(settings.width);
    ctx.set_height(settings.height);
    ctx.set_format(format);
    let tb = ff::Rational::new(settings.rate.den() as i32, settings.rate.num() as i32);
    ctx.set_time_base(tb);
    ctx.set_frame_rate(Some(ff::Rational::new(settings.rate.num() as i32, settings.rate.den() as i32)));
    let (space, range, primaries, transfer) = labels(settings);
    ctx.set_colorspace(space);
    ctx.set_color_range(range);
    ctx.set_color_primaries(primaries);
    ctx.set_color_transfer_characteristic(transfer);
    if let Some(sar) = settings.sample_aspect_ratio {
        ctx.set_aspect_ratio(ff::Rational::new(sar.num as i32, sar.den as i32));
    }
    if global_header {
        ctx.set_flags(ff::codec::Flags::GLOBAL_HEADER);
    }
    // FFmpeg encoders run on one thread unless asked; 0 lets FFmpeg use one per core (ProRes and
    // DNxHR encode slices of a frame in parallel, FFV1 its slices).
    let threads = settings.threads.unwrap_or(0);
    let whole = matches!(settings.codec, VideoCodec::ProRes(_) | VideoCodec::DnxHr(_) | VideoCodec::Pictures(_));
    let kind = if whole { ff::threading::Type::Frame } else { ff::threading::Type::Slice };
    ctx.set_threading(ff::threading::Config { kind, count: threads });
    let mut opts = ff::Dictionary::new();
    match settings.codec {
        VideoCodec::ProRes(p) => {
            let profile = match p {
                ProRes::Proxy => "0",
                ProRes::Lt => "1",
                ProRes::Standard => "2",
                ProRes::Hq => "3",
                ProRes::P4444 => "4",
                ProRes::P4444Xq => "5",
            };
            opts.set("profile", profile);
            opts.set("vendor", "apl0");
            if matches!(p, ProRes::P4444 | ProRes::P4444Xq) {
                opts.set("alpha_bits", "16");
            }
        }
        VideoCodec::DnxHr(d) => {
            let profile = match d {
                DnxHr::Lb => "dnxhr_lb",
                DnxHr::Sq => "dnxhr_sq",
                DnxHr::Hq => "dnxhr_hq",
                DnxHr::Hqx => "dnxhr_hqx",
                DnxHr::R444 => "dnxhr_444",
            };
            opts.set("profile", profile);
        }
        VideoCodec::Pictures(kind) => kind.options().iter().for_each(|(k, v)| opts.set(k, v)),
        VideoCodec::Ffv1 { .. } => {
            opts.set("level", "3");
            opts.set("slicecrc", "1");
            opts.set("slices", "16");
            opts.set("g", "1");
        }
        VideoCodec::H264(_) | VideoCodec::Hevc { .. } | VideoCodec::Av1 { .. } => {
            let av1 = matches!(settings.codec, VideoCodec::Av1 { .. });
            let rate = settings.rate_control();
            let mut enc = ctx;
            enc.set_bit_rate(rate.bitrate as usize);
            enc.set_max_bit_rate(rate.max_bitrate as usize);
            // One second GOP, no more than two B-frames.
            enc.set_gop(settings.rate.nominal().max(1));
            enc.set_max_b_frames(if name.ends_with("_mf") { 0 } else { 2 });
            if let Some(frames) = hw_frames {
                ffi::attach_hw_frames(&mut enc, frames).map_err(|e| format!("{name}: {e}"))?;
            }
            if let VideoCodec::Hevc { ten_bit: true, .. } = settings.codec {
                opts.set("profile", "main10");
            }
            if name == "h264_mf" {
                // Microsoft's encoder writes Baseline unless told: High (AV_PROFILE_H264_HIGH).
                opts.set("profile", "100");
            }
            if matches!(name, "hevc_mf" | "av1_mf") {
                // Windows has no software HEVC or AV1 encoder: only the graphics hardware's.
                opts.set("hw_encoding", "1");
            }
            match rate.quality {
                Some(q) => {
                    // (AV1's hardware counts to 255.)
                    let qp = if av1 { q * 4 } else { q }.to_string();
                    if name.ends_with("_vaapi") {
                        opts.set("rc_mode", "CQP");
                        opts.set("qp", &qp);
                    } else if name.ends_with("_nvenc") {
                        opts.set("rc", "constqp");
                        opts.set("qp", &qp);
                    } else if name.ends_with("_amf") {
                        opts.set("rc", "cqp");
                        opts.set("qp_i", &qp);
                        opts.set("qp_p", &qp);
                        opts.set("qp_b", &qp);
                    } else if name.ends_with("_mf") {
                        opts.set("rate_control", "quality");
                        let mf = 100u32.saturating_sub(if av1 { q * 3 / 2 } else { q * 2 }).to_string();
                        opts.set("quality", &mf);
                    }
                }
                None if name.ends_with("_nvenc") => opts.set("rc", "vbr"),
                None => {}
            }
            return enc.open_as_with(codec, opts).map_err(|e| format!("{name}: {e}"));
        }
    }
    ctx.open_as_with(codec, opts).map_err(|e| format!("{name}: {e}"))
}

/// A DPX picture that also says its rate and its timecode.
fn dated(settings: &EncodeSettings, packet: &ff::Packet) -> ff::Packet {
    use splice_model::timecode;
    let rate = settings.rate;
    // (Pictures are encoded with the frame's number for a time.)
    let label = settings.timecode.as_deref().and_then(|start| {
        let drop = start.contains(';');
        let first = timecode::parse_smpte(start, rate, Some(drop)).ok()?;
        let at = timecode::wrap_day(first + packet.pts()?, rate, drop);
        let fields = timecode::fields(at, rate, drop);
        Some(fields.map(|n| n as u8)).filter(|_| pictures::dpx_counts(rate))
    });
    let Some(bytes) = packet.data().and_then(|d| pictures::stamped(d, rate, label)) else { return packet.clone() };
    let mut out = ff::Packet::copy(&bytes);
    out.set_pts(packet.pts());
    out.set_dts(packet.dts());
    out.set_duration(packet.duration());
    out.set_flags(packet.flags());
    out
}

impl Encoder {
    /// Creates `path` and opens the encoders. `audio` supplies the sound when the settings ask
    /// for it (its rate and channel count are used as they are).
    pub fn create(
        path: impl AsRef<Path>,
        settings: EncodeSettings,
        audio: Option<Box<dyn AudioSource>>,
    ) -> Result<Encoder> {
        crate::init();
        let path = path.as_ref().to_path_buf();
        if !settings.codec.fits(settings.container) {
            return Err(Error::Unsupported(format!(
                "{} cannot be written to {} files",
                settings.codec.name(),
                settings.container.name()
            )));
        }
        if settings.width == 0 || settings.height == 0 || settings.width % 2 == 1 || settings.height % 2 == 1 {
            return Err(Error::Unsupported(format!(
                "{}x{}: export sizes must be even and not zero",
                settings.width, settings.height
            )));
        }
        let planar = settings.codec.planar();
        let planar_pixel =
            planar.pixel().ok_or_else(|| Error::Unsupported(format!("no pixel format for {planar:?}")))?;
        // Declared before `output`, so on an early return the file is closed before it is removed.
        let kind = if let VideoCodec::Pictures(k) = settings.codec { Some(k) } else { None };
        let partial = Partial::new(&path, kind.is_some())?;
        let output = match kind {
            Some(k) => ffi::output_of_files(&pictures::pattern(&partial.temp, &path, k), settings.container.muxer()),
            None => ff::format::output_as(&partial.temp, settings.container.muxer()),
        }
        .map_err(Error::Ffmpeg)?;
        let global_header = output.format().flags().contains(ff::format::Flags::GLOBAL_HEADER);

        let mut report = EncodeReport::default();
        let (mut convert_to, mut hw_frames, mut hw_device) = (None, None, None);
        let linked = match settings.codec {
            VideoCodec::ProRes(_) => opened_video("prores_ks", &settings, planar_pixel, global_header, None),
            VideoCodec::DnxHr(_) => opened_video("dnxhd", &settings, planar_pixel, global_header, None),
            VideoCodec::Ffv1 { .. } => opened_video("ffv1", &settings, planar_pixel, global_header, None),
            VideoCodec::Pictures(kind) => {
                convert_to = Some(kind.wants());
                opened_video(kind.encoder(), &settings, kind.wants(), global_header, None)
            }
            VideoCodec::H264(hw) | VideoCodec::Hevc { hw, .. } | VideoCodec::Av1 { hw, .. } => {
                let family = settings.codec.family().map_or("", |f| f.0);
                let ten = planar.depth > 8;
                let semi = if ten { ff::format::Pixel::P010LE } else { ff::format::Pixel::NV12 };
                let mut opened = Err(String::new());
                for candidate in hw.candidates() {
                    let name = format!("{family}_{}", candidate.suffix());
                    let attempt = if candidate == HwEncoder::Vaapi {
                        ffi::HwDevice::open(ffi::HwApi::Vaapi, settings.hw_device.as_deref())
                            .map_err(|e| format!("{name}: VAAPI device: {e}"))
                            .and_then(|dev| {
                                let frames = ffi::HwFrames::new(&dev, semi, settings.width, settings.height, 16)?;
                                Ok((dev, frames))
                            })
                            .and_then(|(dev, frames)| {
                                let enc =
                                    opened_video(&name, &settings, ffi::vaapi_pixel(), global_header, Some(&frames))?;
                                Ok((enc, Some((dev, frames))))
                            })
                    } else {
                        opened_video(&name, &settings, semi, global_header, None).map(|e| (e, None))
                    };
                    match attempt {
                        Ok((enc, hw)) => {
                            if let Some((dev, frames)) = hw {
                                hw_device = Some(dev);
                                hw_frames = Some(frames);
                            }
                            convert_to = Some(semi);
                            opened = Ok(enc);
                            break;
                        }
                        Err(e) => {
                            log::info!("encoder {name} did not open: {e}");
                            report.tried.push(e);
                        }
                    }
                }
                opened.map_err(|_| {
                    format!(
                        "no {family} encoder could be opened (tried: {})",
                        if report.tried.is_empty() { "none".into() } else { report.tried.join("; ") }
                    )
                })
            }
        };
        let video = match (linked, settings.codec, &settings.external) {
            (Ok(v), ..) => VideoOut::Linked(v),
            (
                Err(why),
                VideoCodec::H264(HwEncoder::Auto | HwEncoder::External)
                | VideoCodec::Hevc { hw: HwEncoder::Auto | HwEncoder::External, .. }
                | VideoCodec::Av1 { hw: HwEncoder::Auto | HwEncoder::External, .. },
                Some(program),
            ) => match external::Process::start(program, &settings) {
                Ok(p) => VideoOut::External(p),
                Err(e) => return Err(Error::Unsupported(format!("{why}; {e}"))),
            },
            (Err(why), ..) => return Err(Error::Unsupported(why)),
        };
        report.encoder = match &video {
            VideoOut::Linked(v) => v.codec().map(|c| c.name().to_owned()).unwrap_or_default(),
            VideoOut::External(p) => p.describe(),
        };

        let audio = match (settings.audio, audio) {
            (Some(codec), Some(source)) => {
                let rate = source.rate();
                let channels = source.channels().max(1) as usize;
                let (name, format) = match codec {
                    AudioCodec::Pcm24 => ("pcm_s24le", ff::format::Sample::I32(ff::format::sample::Type::Packed)),
                    AudioCodec::Pcm16 => ("pcm_s16le", ff::format::Sample::I16(ff::format::sample::Type::Packed)),
                    AudioCodec::Aac(_) => ("aac", ff::format::Sample::F32(ff::format::sample::Type::Planar)),
                };
                let c = ff::encoder::find_by_name(name)
                    .ok_or_else(|| Error::Unsupported(format!("{name}: not in this FFmpeg build")))?;
                let mut ctx = ff::codec::Context::new_with_codec(c).encoder().audio().map_err(Error::Ffmpeg)?;
                ctx.set_rate(rate as i32);
                ctx.set_format(format);
                ctx.set_channel_layout(ff::ChannelLayout::default(channels as i32));
                ctx.set_time_base(ff::Rational::new(1, rate as i32));
                if let AudioCodec::Aac(bps) = codec {
                    ctx.set_bit_rate(bps as usize);
                }
                if global_header {
                    ctx.set_flags(ff::codec::Flags::GLOBAL_HEADER);
                }
                let encoder = ctx.open_as(c).map_err(Error::Ffmpeg)?;
                let frame_size = encoder.frame_size() as usize;
                Some(AudioOut {
                    encoder,
                    stream: 0,
                    source,
                    frame_size,
                    channels,
                    rate,
                    written: 0,
                    pending: Vec::new(),
                    codec,
                })
            }
            _ => None,
        };

        let convert_to = match convert_to {
            Some(f) if f != planar_pixel => {
                Some((f, ffi::Scaler::new(planar_pixel, f, settings.width, settings.height).map_err(Error::Ffmpeg)?))
            }
            _ => None,
        };
        let first = match &video {
            VideoOut::Linked(v) => Some((v.codec(), v.into(), v.time_base())),
            VideoOut::External(_) => None,
        };
        let mut encoder = Encoder {
            output,
            video,
            started: false,
            video_stream: 0,
            video_time_base: ff::Rational::new(settings.rate.den() as i32, settings.rate.num() as i32),
            planar,
            convert_to,
            hw_frames,
            _hw_device: hw_device,
            audio,
            frames: 0,
            returned: 0,
            report,
            settings,
            partial,
        };
        if let Some((codec, parameters, time_base)) = first {
            encoder.begin(codec, parameters, time_base)?;
        }
        Ok(encoder)
    }

    /// Declares the streams and writes the header.
    fn begin(
        &mut self,
        codec: Option<ff::Codec>,
        parameters: ff::codec::Parameters,
        time_base: ff::Rational,
    ) -> Result<()> {
        let (output, settings) = (&mut self.output, &self.settings);
        self.video_time_base = time_base;
        self.video_stream = {
            let mut stream = output.add_stream(codec).map_err(Error::Ffmpeg)?;
            stream.set_parameters(parameters);
            stream.set_time_base(time_base);
            stream.set_avg_frame_rate(ff::Rational::new(settings.rate.num() as i32, settings.rate.den() as i32));
            stream.index()
        };
        if matches!(self.video, VideoOut::External(_)) {
            ffi::label_stream(output, self.video_stream, color_tags(settings.color), settings.sample_aspect_ratio);
        }
        if matches!(settings.codec, VideoCodec::Hevc { .. })
            && matches!(settings.container, Container::Mp4 | Container::Mov)
        {
            ffi::set_codec_tag(output, self.video_stream, *b"hvc1");
        }
        if let Some(audio) = &mut self.audio {
            let mut stream = output.add_stream(audio.encoder.codec()).map_err(Error::Ffmpeg)?;
            stream.set_parameters(&audio.encoder);
            stream.set_time_base(ff::Rational::new(1, audio.rate as i32));
            audio.stream = stream.index();
        }
        let mut meta = ff::Dictionary::new();
        if let Some(tc) = &settings.timecode {
            meta.set("timecode", tc);
        }
        meta.set("encoder", "Splice");
        output.set_metadata(meta);
        let mut opts = ff::Dictionary::new();
        if settings.container == Container::Mov || settings.container == Container::Mp4 {
            // Readable while being written is not needed; the index at the front helps players.
            opts.set("movflags", "+faststart+write_colr");
        }
        output.write_header_with(opts).map_err(Error::Ffmpeg)?;
        self.started = true;
        Ok(())
    }

    /// The planar layout [`Encoder::frame`] hands out.
    pub fn planar(&self) -> Planar {
        self.planar
    }

    pub fn settings(&self) -> &EncodeSettings {
        &self.settings
    }

    /// The encoder that opened (`prores_ks`, `h264_vaapi`, ...).
    pub fn encoder_name(&self) -> &str {
        &self.report.encoder
    }

    /// A picture to fill for the next frame.
    pub fn frame(&self) -> Result<EncoderFrame> {
        let format = self.planar.pixel().ok_or_else(|| Error::Unsupported("planar format".into()))?;
        let frame = ff::frame::Video::new(format, self.settings.width, self.settings.height);
        if frame.planes() == 0 {
            return Err(Error::Unsupported("could not allocate an encoder frame".into()));
        }
        Ok(EncoderFrame { frame, planar: self.planar })
    }

    /// Encodes the next frame (frame numbers count from 0 at the export's first frame), and the
    /// sound up to its end.
    pub fn write(&mut self, mut picture: EncoderFrame) -> Result<()> {
        if let VideoOut::External(process) = &mut self.video {
            process.send(&mut picture)?;
            self.frames += 1;
            return self.take_external(false);
        }
        let mut frame = picture.frame;
        let (space, range, primaries, transfer) = labels(&self.settings);
        frame.set_color_space(space);
        frame.set_color_range(range);
        frame.set_color_primaries(primaries);
        frame.set_color_transfer_characteristic(transfer);
        let mut frame = match &mut self.convert_to {
            Some((format, scaler)) => {
                let mut out = ff::frame::Video::new(*format, self.settings.width, self.settings.height);
                scaler.0.run(&frame, &mut out).map_err(Error::Ffmpeg)?;
                out.set_color_space(space);
                out.set_color_range(range);
                out.set_color_primaries(primaries);
                out.set_color_transfer_characteristic(transfer);
                out
            }
            None => frame,
        };
        if let Some(frames) = &self.hw_frames {
            frame = frames.upload(&frame).map_err(Error::Ffmpeg)?;
        }
        frame.set_pts(Some(self.frames as i64));
        if let VideoOut::Linked(video) = &mut self.video {
            video.send_frame(&frame).map_err(Error::Ffmpeg)?;
        }
        self.frames += 1;
        self.drain_video()?;
        self.write_audio_until(self.frames)?;
        Ok(())
    }

    /// Muxes what the external program has encoded so far, with the sound up to the end of the
    /// last picture that came back; `all`: until its stream ends, every frame accounted for.
    fn take_external(&mut self, all: bool) -> Result<()> {
        loop {
            let VideoOut::External(process) = &mut self.video else { return Ok(()) };
            match process.next(all)? {
                None => return Ok(()),
                Some(external::Encoded::Open(parameters)) => {
                    let base = self.video_time_base;
                    self.begin(None, parameters, base)?;
                }
                Some(external::Encoded::Packet(mut packet)) => {
                    packet.set_stream(self.video_stream);
                    let tb =
                        self.output.stream(self.video_stream).map(|s| s.time_base()).unwrap_or(self.video_time_base);
                    packet.rescale_ts(self.video_time_base, tb);
                    packet.write_interleaved(&mut self.output).map_err(Error::Ffmpeg)?;
                    self.returned += 1;
                    self.write_audio_until(self.returned.min(self.frames))?;
                }
                Some(external::Encoded::End) => {
                    if self.returned != self.frames || !self.started {
                        let what = format!("{} of {} pictures came back", self.returned, self.frames);
                        return Err(process.failure(&what));
                    }
                    return Ok(());
                }
            }
        }
    }

    fn drain_video(&mut self) -> Result<()> {
        let VideoOut::Linked(video) = &mut self.video else { return Ok(()) };
        let mut packet = ff::Packet::empty();
        loop {
            match video.receive_packet(&mut packet) {
                Ok(()) => {
                    if self.settings.codec == VideoCodec::Pictures(Picture::Dpx) {
                        packet = dated(&self.settings, &packet);
                    }
                    packet.set_stream(self.video_stream);
                    let tb =
                        self.output.stream(self.video_stream).map(|s| s.time_base()).unwrap_or(self.video_time_base);
                    packet.rescale_ts(self.video_time_base, tb);
                    packet.write_interleaved(&mut self.output).map_err(Error::Ffmpeg)?;
                }
                Err(ff::Error::Other { errno }) if errno == ff::util::error::EAGAIN => return Ok(()),
                Err(ff::Error::Eof) => return Ok(()),
                Err(e) => return Err(Error::Ffmpeg(e)),
            }
        }
    }

    /// Samples from the export's start to the end of video frame `frames` (exclusive): the
    /// sample at or after each frame boundary, exactly.
    fn samples_until(&self, frames: u64, rate: u32) -> i64 {
        let (num, den) = (self.settings.rate.num() as i128, self.settings.rate.den() as i128);
        // ceil(frames × den × rate / num)
        let n = frames as i128 * den * rate as i128;
        ((n + num - 1) / num) as i64
    }

    fn write_audio_until(&mut self, frames: u64) -> Result<()> {
        let Some(rate) = self.audio.as_ref().map(|a| a.rate) else { return Ok(()) };
        let target = self.samples_until(frames, rate);
        let audio = self.audio.as_mut().expect("audio");
        let have = audio.written + (audio.pending.len() / audio.channels) as i64;
        if target > have {
            let n = (target - have) as usize;
            let at = audio.pending.len();
            audio.pending.resize(at + n * audio.channels, 0.0);
            audio.source.read(have, &mut audio.pending[at..])?;
        }
        self.flush_audio(false)
    }

    fn flush_audio(&mut self, last: bool) -> Result<()> {
        let Some(audio) = self.audio.as_mut() else { return Ok(()) };
        loop {
            let available = audio.pending.len() / audio.channels;
            let n = if audio.frame_size == 0 { available } else { audio.frame_size };
            if available == 0 || (available < n && !last) {
                break;
            }
            let n = n.min(available);
            let mut frame = ff::frame::Audio::new(audio.encoder.format(), n, audio.encoder.channel_layout());
            frame.set_rate(audio.rate);
            let samples: Vec<f32> = audio.pending.drain(..n * audio.channels).collect();
            match audio.codec {
                AudioCodec::Pcm24 => {
                    let data = frame.data_mut(0);
                    for (i, s) in samples.iter().enumerate() {
                        // 24-bit samples in the high bits of 32 (FFmpeg's S32 for pcm_s24le).
                        let v = ((s.clamp(-1.0, 1.0) as f64 * 8_388_607.0).round() as i32) << 8;
                        data[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
                    }
                }
                AudioCodec::Pcm16 => {
                    let data = frame.data_mut(0);
                    for (i, s) in samples.iter().enumerate() {
                        let v = (s.clamp(-1.0, 1.0) as f64 * 32_767.0).round() as i16;
                        data[i * 2..i * 2 + 2].copy_from_slice(&v.to_le_bytes());
                    }
                }
                AudioCodec::Aac(_) => {
                    for c in 0..audio.channels {
                        let data = frame.data_mut(c);
                        for i in 0..n {
                            let v = samples[i * audio.channels + c];
                            data[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
                        }
                    }
                }
            }
            frame.set_pts(Some(audio.written));
            audio.written += n as i64;
            audio.encoder.send_frame(&frame).map_err(Error::Ffmpeg)?;
            Self::drain_audio(audio, &mut self.output)?;
        }
        Ok(())
    }

    fn drain_audio(audio: &mut AudioOut, output: &mut ff::format::context::Output) -> Result<()> {
        let mut packet = ff::Packet::empty();
        let tb = ff::Rational::new(1, audio.rate as i32);
        loop {
            match audio.encoder.receive_packet(&mut packet) {
                Ok(()) => {
                    packet.set_stream(audio.stream);
                    let out_tb = output.stream(audio.stream).map(|s| s.time_base()).unwrap_or(tb);
                    packet.rescale_ts(tb, out_tb);
                    packet.write_interleaved(output).map_err(Error::Ffmpeg)?;
                }
                Err(ff::Error::Other { errno }) if errno == ff::util::error::EAGAIN => return Ok(()),
                Err(ff::Error::Eof) => return Ok(()),
                Err(e) => return Err(Error::Ffmpeg(e)),
            }
        }
    }

    /// Flushes the encoders, finishes the file and moves it to its destination (replacing what
    /// was there). Until this returns `Ok`, the destination is untouched.
    pub fn finish(self) -> Result<EncodeReport> {
        self.finish_unless(|| false).map(|r| r.expect("not stopped"))
    }

    /// [`Encoder::finish`], unless `stop` says so when the file is complete and about to be put
    /// in place (the last moment a cancellation can be honoured): then the temporary file is
    /// removed, the destination is left as it was, and `Ok(None)` is returned.
    pub fn finish_unless(mut self, stop: impl Fn() -> bool) -> Result<Option<EncodeReport>> {
        match &mut self.video {
            VideoOut::Linked(video) => {
                video.send_eof().map_err(Error::Ffmpeg)?;
                self.drain_video()?;
            }
            VideoOut::External(process) => {
                process.close();
                self.take_external(true)?;
            }
        }
        self.flush_audio(true)?;
        if let Some(audio) = self.audio.as_mut() {
            audio.encoder.send_eof().map_err(Error::Ffmpeg)?;
            Self::drain_audio(audio, &mut self.output)?;
            self.report.audio_samples = audio.written;
        }
        self.output.write_trailer().map_err(Error::Ffmpeg)?;
        let Encoder { output, mut partial, mut report, frames, settings, .. } = self;
        // Close the file, then put it in place of the destination.
        drop(output);
        if stop() {
            // `partial` removes its file when dropped.
            return Ok(None);
        }
        report.path = partial.publish(settings.replace.as_ref())?;
        report.frames = frames;
        report.bytes = match settings.codec {
            VideoCodec::Pictures(_) => pictures::bytes(&report.path),
            _ => std::fs::metadata(&report.path).map(|m| m.len()).unwrap_or(0),
        };
        Ok(Some(report))
    }
}

/// Writes one picture as an OpenEXR file (half floats, ZIP compression) through FFmpeg's `exr`
/// encoder: `rgba` is `width × height` RGBA samples, row-major.
pub fn exr(width: u32, height: u32, rgba: &[f32]) -> Result<Vec<u8>> {
    crate::init();
    if rgba.len() != (width as usize) * (height as usize) * 4 {
        return Err(Error::Unsupported("EXR samples do not match the size".into()));
    }
    let codec =
        ff::encoder::find_by_name("exr").ok_or_else(|| Error::Unsupported("exr: not in this FFmpeg build".into()))?;
    let mut ctx = ff::codec::Context::new_with_codec(codec).encoder().video().map_err(Error::Ffmpeg)?;
    let format = ff::format::Pixel::GBRAPF32LE;
    ctx.set_width(width);
    ctx.set_height(height);
    ctx.set_format(format);
    ctx.set_time_base(ff::Rational::new(1, 25));
    ctx.set_color_transfer_characteristic(ff::color::TransferCharacteristic::Linear);
    let mut opts = ff::Dictionary::new();
    opts.set("format", "half");
    opts.set("compression", "zip1");
    let mut enc = ctx.open_as_with(codec, opts).map_err(Error::Ffmpeg)?;
    let mut frame = ff::frame::Video::new(format, width, height);
    // Planes G, B, R, A.
    for (plane, channel) in [(0usize, 1usize), (1, 2), (2, 0), (3, 3)] {
        let stride = frame.stride(plane);
        let data = frame.data_mut(plane);
        for y in 0..height as usize {
            for x in 0..width as usize {
                let v = rgba[(y * width as usize + x) * 4 + channel];
                data[y * stride + x * 4..y * stride + x * 4 + 4].copy_from_slice(&v.to_le_bytes());
            }
        }
    }
    frame.set_pts(Some(0));
    enc.send_frame(&frame).map_err(Error::Ffmpeg)?;
    enc.send_eof().map_err(Error::Ffmpeg)?;
    let mut packet = ff::Packet::empty();
    let mut out = Vec::new();
    while enc.receive_packet(&mut packet).is_ok() {
        out.extend_from_slice(packet.data().unwrap_or(&[]));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_parse_and_fit_their_containers() {
        for name in VideoCodec::PRESETS {
            let codec = VideoCodec::parse(name).unwrap_or_else(|| panic!("{name}"));
            assert!(codec.planar().pixel().is_some(), "{name}");
            assert!(
                [Container::Mov, Container::Mp4, Container::Mxf, Container::Mkv, Container::Pictures]
                    .iter()
                    .any(|c| codec.fits(*c))
            );
        }
        assert_eq!(VideoCodec::parse("prores_hq"), Some(VideoCodec::ProRes(ProRes::Hq)));
        assert_eq!(VideoCodec::parse("x264"), None);
        assert!(!VideoCodec::ProRes(ProRes::Hq).fits(Container::Mp4));
        assert_eq!(Container::of_path(Path::new("a/b.MXF")), Some(Container::Mxf));
    }
}
