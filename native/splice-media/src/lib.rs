//! Media decoding for Splice: demux, frame-exact seek, decoded video and audio, through
//! FFmpeg's libraries linked into the process (no `ffmpeg` subprocess, no proxies).
//!
//! * [`VideoDecoder`] decodes video in software or with VAAPI (Linux) / D3D11VA or D3D12VA
//!   (Windows), falling back to software when the hardware cannot decode the stream.
//! * [`VideoDecoder::seek_frame`] returns exactly frame N, numbered in presentation order from
//!   a demux-pass [`FrameIndex`].
//! * [`VideoFrame`] carries planes of 8/16-bit samples with their [`PixelLayout`] and
//!   [`ColorInfo`] so the renderer can convert them without guessing.
//! * [`AudioDecoder`] decodes to interleaved f32, placed on the same timeline by sample index.

pub mod audio;
pub mod color;
mod ffi;
pub mod frame;
pub mod index;
pub mod video;

pub use audio::{AudioDecoder, AudioInfo};
pub use color::{ChromaLocation, ColorInfo, Matrix, Primaries, Range, Transfer};
#[cfg(target_os = "linux")]
pub use ffi::{DmabufFrame, DmabufPlane};
pub use ffi::{HwApi, LibraryInfo, library_info};
pub use frame::{AudioBlock, Component, DecoderKind, Family, PixelLayout, Plane, PlaneLayout, VideoFrame};
pub use index::{FrameIndex, IndexSource, Keyframe, Numbering};
pub use video::{HwPreference, HwStatus, SeekStats, VideoDecoder, VideoInfo, VideoOptions};

/// FFmpeg's pixel-format enum, for building frames by hand (tests, tools).
pub use ffmpeg_next::format::Pixel;

use std::sync::Once;

/// Errors from opening or decoding media.
#[derive(Debug)]
pub enum Error {
    Ffmpeg(ffmpeg_next::Error),
    NoVideo,
    NoAudio,
    Unsupported(String),
    OutOfRange(u64),
    SeekFailed(u64),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Ffmpeg(e) => write!(f, "FFmpeg: {e}"),
            Error::NoVideo => write!(f, "no video stream"),
            Error::NoAudio => write!(f, "no audio stream"),
            Error::Unsupported(s) => write!(f, "unsupported: {s}"),
            Error::OutOfRange(n) => write!(f, "frame {n} is past the end"),
            Error::SeekFailed(n) => write!(f, "could not decode frame {n} from any keyframe"),
        }
    }
}

impl std::error::Error for Error {}

impl From<ffmpeg_next::Error> for Error {
    fn from(e: ffmpeg_next::Error) -> Self {
        Error::Ffmpeg(e)
    }
}

pub type Result<T> = std::result::Result<T, Error>;

static INIT: Once = Once::new();

/// Initialises FFmpeg once per process (log level from `SPLICE_FFMPEG_LOG`, default errors).
pub fn init() {
    INIT.call_once(|| {
        let _ = ffmpeg_next::init();
        use ffmpeg_next::util::log::Level;
        let level = match std::env::var("SPLICE_FFMPEG_LOG").as_deref() {
            Ok("quiet") => Level::Quiet,
            Ok("warning") => Level::Warning,
            Ok("info") => Level::Info,
            Ok("debug") => Level::Debug,
            _ => Level::Error,
        };
        ffmpeg_next::util::log::set_level(level);
    });
}
