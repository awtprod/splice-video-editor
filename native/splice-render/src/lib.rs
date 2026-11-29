//! The minimal GPU pipeline for the player proof of concept: decoded planes go up as integer
//! textures, a compute shader converts them to 16-bit float linear-light RGBA with the
//! frame's own matrix, range and transfer, and the result is presented or read back.
//!
//! Nothing here rounds through 8 bits: samples are uploaded as `R8Uint`/`R16Uint` (or their
//! two- and four-channel forms), converted in 32-bit float, and stored as `Rgba16Float`.

mod convert;
#[cfg(target_os = "linux")]
pub mod dmabuf;
mod gpu;
mod present;
pub mod text;

pub use convert::{ConvertTimings, Converter, Linearize, Output};
pub use gpu::{AdapterSummary, Gpu, GpuOptions};
pub use present::{PresentStats, Presenter};

pub use wgpu;

#[derive(Debug)]
pub enum Error {
    NoAdapter(String),
    Device(String),
    Surface(String),
    Unsupported(String),
    Map(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::NoAdapter(s) => write!(f, "no GPU adapter: {s}"),
            Error::Device(s) => write!(f, "GPU device: {s}"),
            Error::Surface(s) => write!(f, "surface: {s}"),
            Error::Unsupported(s) => write!(f, "unsupported: {s}"),
            Error::Map(s) => write!(f, "readback: {s}"),
        }
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;
