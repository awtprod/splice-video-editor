//! Camera RAW for Splice.
//!
//! * [`dng`]: TIFF/DNG parsing (bounded: hostile headers cannot loop, allocate without limit or
//!   panic) and unpacking of the Bayer plane: uncompressed 8/10/12/14/16-bit samples in strips
//!   or tiles, lossless JPEG ([`ljpeg`], DNG compression 7), and the linearisation table.
//! * [`color`]: the reference's colour science, number for number (`raw_bayer.py`): Kelvin and
//!   tint to CIE XYZ, ColorMatrix interpolation by illuminant, AsShotNeutral, white balance
//!   gains, the camera → working-gamut matrix and the output transfer curves.
//! * [`develop`]: one clip's settings applied to one frame's metadata — the parameters the GPU
//!   debayer (`splice-render`) consumes — and a CPU developer that is the reference algorithm
//!   (Malvar-He-Cutler at full resolution, 2×2 superpixels below), used as the tests' oracle.
//! * [`sequence`]: CinemaDNG sequences (missing frame numbers hold the previous picture, so
//!   later frames keep their time) and their fingerprint (every member, so any change shows).
//! * [`settings`]: the clip's RAW settings, validated and filled in as the reference does.
//! * [`vendor`]: the other RAW formats, detected by extension and container, decoded by the
//!   vendor's own program in a separate process (no vendor code is linked), with the reference's
//!   discovery, validation, arguments and messages.
//! * [`bridge`]: Blackmagic RAW, whose vendor publishes a library: Splice's own program loads the
//!   installed one in another process, kept running for each open clip.
//! * [`probe`]: what a RAW file says about itself, for media records.
//! * [`fixtures`]: synthetic DNG writers for tests and benchmarks.

pub mod bridge;
pub mod color;
pub mod develop;
pub mod dng;
pub mod fixtures;
pub mod ljpeg;
pub mod neutral;
pub mod probe;
pub mod sequence;
pub mod settings;
pub mod tiff;
pub mod vendor;

use std::path::PathBuf;

pub use develop::{Develop, Plane};
pub use dng::DngMeta;
pub use sequence::Sequence;
pub use settings::{RawFormat, RawSettings};

/// RAW errors. Every message is meant for the editor's user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// The file is not a RAW file Splice can read (bad header, out-of-range values, limits).
    Malformed(String),
    /// A file could not be read.
    Io(PathBuf, std::io::ErrorKind),
    /// A valid file Splice does not decode (a compression, layout or setting).
    Unsupported(String),
    /// A vendor decoder is not installed or not usable (the message says what to install).
    Missing(String),
    /// A vendor decoder ran and failed.
    Decoder(String),
    /// The camera dropped this frame while it recorded: there is no picture, and nothing failed.
    Dropped(u64),
    /// The caller cancelled.
    Cancelled,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Malformed(s) | Error::Unsupported(s) | Error::Missing(s) | Error::Decoder(s) => f.write_str(s),
            Error::Io(p, k) => write!(f, "Cannot read {}: {k}", p.display()),
            Error::Dropped(n) => write!(f, "The camera dropped frame {n} while it recorded."),
            Error::Cancelled => f.write_str("Cancelled"),
        }
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

pub(crate) fn malformed(msg: impl Into<String>) -> Error {
    Error::Malformed(msg.into())
}

/// FNV-1a, 64-bit: stable across builds and platforms (fingerprints, settings keys).
pub(crate) fn fnv1a(mut h: u64, bytes: &[u8]) -> u64 {
    if h == 0 {
        h = 0xcbf2_9ce4_8422_2325;
    }
    for b in bytes {
        h ^= *b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}
