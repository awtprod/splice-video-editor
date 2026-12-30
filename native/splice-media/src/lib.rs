//! Media decoding for Splice: demux, frame-exact seek, decoded video and audio, through
//! FFmpeg's libraries linked into the process (no `ffmpeg` subprocess, no proxies).
//!
//! * [`VideoDecoder`] decodes video in software or with VAAPI (Linux) / D3D11VA or D3D12VA
//!   (Windows), falling back to software when the hardware cannot decode the stream.
//! * [`VideoDecoder::seek_frame`] returns exactly frame N, numbered in presentation order from
//!   a demux-pass [`FrameIndex`].
//! * [`VideoFrame`] is one type for pictures in system memory (the decoder's reference-counted
//!   buffers, never copied) and hardware surfaces, with their [`PixelLayout`] and [`ColorInfo`]
//!   so the renderer can convert them without guessing.
//! * [`AudioDecoder`] decodes to interleaved f32, placed on the same timeline by sample index;
//!   [`AudioReader`] reads it as a continuous signal at the output device's rate (exact
//!   pass-through at the source rate, `rubato` otherwise), honouring each stream's start time.
//! * Time is exact: [`Timestamp`]s in the stream time base and [`Rational`] seconds, never `f64`.
//! * Inputs are local regular files read through the `file` protocol only, with a deadline on
//!   every blocking FFmpeg call ([`InputOptions`]).
//!
//! # Error model
//!
//! * **Fatal** ([`Error::is_fatal`] is true): the input could not be opened, a seek could not
//!   reach its frame, the I/O deadline expired, or too many frames in a row failed. The
//!   decoder's position is unknown afterwards; seek again or reopen.
//! * **Per frame** ([`Error::Decode`], [`Error::UnsupportedPixelFormat`]): one packet or picture
//!   could not be decoded or converted. [`VideoDecoder::next_frame`] returns the error once and
//!   the next call continues with the following frame (frame numbers stay correct: they come
//!   from the index, not from a counter). Players log it and keep going.

pub mod audio;
pub mod audio_reader;
pub mod bayer;
pub mod cache;
pub mod camera;
pub mod color;
pub mod encode;
pub mod external;
mod ffi;
pub mod frame;
pub mod index;
pub mod index_cache;
mod input;
mod mov;
mod mxf;
pub mod pictures;
pub mod place;
pub mod pool;
pub mod proxy;
pub mod readahead;
pub mod redact;
pub mod reduce;
pub mod time;
mod upright;
pub mod video;

pub use audio::{AudioDecoder, AudioInfo};
pub use audio_reader::AudioReader;
pub use cache::{CacheStats, FrameCache, SourceId};
pub use color::{ChromaLocation, ColorInfo, ColorOverride, Matrix, Primaries, Range, Transfer};
#[cfg(target_os = "linux")]
pub use ffi::{DmabufFrame, DmabufPlane};
pub use ffi::{HwApi, LibraryInfo, LibraryLicence, library_info};
pub use frame::{
    AlphaMode, AudioBlock, Border, Component, ContentLight, CpuPicture, D3d11Texture, DecoderKind, Family, FieldOrder,
    HwSurface, MasteringDisplay, Orientation, PixelLayout, Pixels, Plane, PlaneLayout, PlaneRef, ScanType, VideoFrame,
    picture_allocations,
};
pub use index::{FrameIndex, IndexSource, Keyframe, Numbering};
pub use index_cache::{FileIdentity, IndexCache, IndexCacheStats};
pub use input::{InputOptions, Interrupter};
pub use pool::{DecoderPool, PoolConfig, PoolStats, PooledDecoder};
pub use readahead::{Decoded, Direction, ReadAhead, ReadAheadStats};
pub use time::{FrameRate, InexactTime, Rational, Time, Timestamp};
pub use video::{
    HwPreference, HwStatus, SeekStats, ThreadKind, Timecode, VideoDecoder, VideoInfo, VideoOptions, known_start,
};

/// FFmpeg's pixel-format enum, for building frames by hand (tests, tools).
pub use ffmpeg_next::format::Pixel;

use std::sync::Once;

/// Errors from opening or decoding media.
/// See the crate documentation for which errors are fatal.
#[derive(Clone, Debug)]
pub enum Error {
    /// FFmpeg failed opening, demuxing or seeking.
    Ffmpeg(ffmpeg_next::Error),
    /// The file could not be read (missing, no permission, ...).
    Io(std::path::PathBuf, std::io::ErrorKind),
    /// The path is not a regular file (a FIFO, device or directory).
    NotAFile(std::path::PathBuf),
    /// A blocking FFmpeg call ran past [`InputOptions::io_timeout`].
    TimedOut,
    NoVideo,
    NoAudio,
    Unsupported(String),
    /// A decoded frame has a pixel format this build of the crate does not know (a newer
    /// FFmpeg at run time than the headers it was built against). Per frame.
    UnsupportedPixelFormat(i32),
    OutOfRange(u64),
    SeekFailed(u64),
    /// One packet or frame could not be decoded. Per frame: the next call continues.
    Decode(ffmpeg_next::Error),
    /// Decoding gave up after this many consecutive per-frame errors.
    TooManyErrors(u32),
    /// The file is not the version it was expected to be (replaced since it was indexed).
    Changed(std::path::PathBuf),
}

impl Error {
    /// Whether the decoder's state is unknown after this error (see the crate docs). A
    /// per-frame error only loses that frame.
    pub fn is_fatal(&self) -> bool {
        !matches!(self, Error::Decode(_) | Error::UnsupportedPixelFormat(_))
    }

    /// Whether the file could not be read there, which says nothing about its pictures.
    pub fn is_reading(&self) -> bool {
        matches!(self, Error::Ffmpeg(_) | Error::Io(..) | Error::TimedOut)
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Ffmpeg(e) => write!(f, "FFmpeg: {e}"),
            Error::Io(p, e) => write!(f, "{}: {e}", p.display()),
            Error::NotAFile(p) => write!(f, "{}: not a regular file", p.display()),
            Error::TimedOut => write!(f, "I/O deadline expired"),
            Error::NoVideo => write!(f, "no video stream"),
            Error::NoAudio => write!(f, "no audio stream"),
            Error::Unsupported(s) => write!(f, "unsupported: {s}"),
            Error::UnsupportedPixelFormat(v) => write!(f, "unsupported pixel format {v}"),
            Error::OutOfRange(n) => write!(f, "frame {n} is past the end"),
            Error::SeekFailed(n) => write!(f, "could not decode frame {n} from any keyframe"),
            Error::Decode(e) => write!(f, "decode: {e}"),
            Error::TooManyErrors(n) => write!(f, "{n} frames in a row failed to decode"),
            Error::Changed(p) => write!(f, "{}: the file changed", p.display()),
        }
    }
}

impl std::error::Error for Error {}

impl From<ffmpeg_next::Error> for Error {
    fn from(e: ffmpeg_next::Error) -> Self {
        input::map_err(e)
    }
}

pub type Result<T> = std::result::Result<T, Error>;

static INIT: Once = Once::new();

/// Initialises FFmpeg once per process; everything here that calls it comes through this first.
///
/// FFmpeg says nothing on its own then, but for what makes it abort: one damaged clip is hundreds of
/// thousands of lines, which fill the system's journal, and on Windows end a program whose stderr is
/// a pipe that does not keep up. What went wrong is in the [`Error`]. `SPLICE_FFMPEG_LOG` (`error`,
/// `warning`, `info`, `debug`) asks for the lines.
pub fn init() {
    INIT.call_once(|| {
        let _ = ffmpeg_next::init();
        use ffmpeg_next::util::log::Level;
        let level = match std::env::var("SPLICE_FFMPEG_LOG").as_deref() {
            Ok("quiet") => Level::Quiet,
            Ok("error") => Level::Error,
            Ok("warning") => Level::Warning,
            Ok("info") => Level::Info,
            Ok("debug") => Level::Debug,
            _ => Level::Panic,
        };
        ffmpeg_next::util::log::set_level(level);
    });
}
