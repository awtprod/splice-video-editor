//! The neural nets Splice runs, on the user's own computer.
//!
//! * [`files`]: the files they are in. None is part of Splice; one is fetched ([`fetch`]) only when the
//!   user says so, and checked by size and SHA-256 before every use.
//! * [`packs`]: which there are, where they come from and under what licence.
//! * [`net`]: running one, on the processor. Everything goes through [`Net`], so that something else can
//!   run them one day.
//! * One module for each net, with what comes before and after it: plain samples or pixels in, plain
//!   samples or maps out. Nothing here knows a project.
//! * [`sound`]: taking a sound apart in blocks: a [`voice`] out of what is around it, music into [`stems`].
//! * [`content`]: what tells a media file from others.

pub mod content;
#[cfg(feature = "net")]
pub mod depth;
pub mod fetch;
pub mod files;
#[cfg(feature = "net")]
pub mod net;
pub mod packs;
pub mod sound;
#[cfg(feature = "net")]
pub mod stems;
pub mod subject;
#[cfg(feature = "net")]
pub mod voice;

pub use content::Content;
pub use files::{Checked, ModelFile, check};
#[cfg(feature = "net")]
pub use net::{Data, In, Net, Out};
pub use packs::{PACKS, Pack};

/// Why a model cannot be used.
#[derive(Debug)]
pub enum Error {
    Io(std::io::Error),
    /// The file is none of those that may be used.
    NoModel,
    /// It is as long as one of them, and is not that.
    Damaged,
    /// It did not work, and why.
    Model(String),
    /// The caller stopped it.
    Stopped,
    /// What was kept of a run is damaged, or another run has thrown it away: it can go on from what is
    /// still there.
    Gone,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Io(e) => write!(f, "{e}"),
            Error::NoModel => write!(f, "that file is not one of Splice's models"),
            Error::Damaged => {
                write!(f, "the model's file is damaged or was changed: its checksum is not its publisher's")
            }
            Error::Model(e) => write!(f, "the model did not work: {e}"),
            Error::Stopped => write!(f, "it was stopped"),
            Error::Gone => write!(f, "what was kept of it is damaged or gone. Follow it again"),
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Error {
        Error::Io(e)
    }
}

/// A size in bytes as it is told to people.
pub fn megabytes(bytes: u64) -> u64 {
    (bytes + 500_000) / 1_000_000
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
