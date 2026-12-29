//! The GPU side of Splice: upload of decoded planes, a compositor, and presentation.
//!
//! * [`Uploader`] copies a frame's planes from the decoder's buffers through a ring of mapped
//!   staging buffers into plane textures **in the source's own format** ([`GpuFrame`]): the
//!   unit a GPU frame cache keeps. No conversion happens at upload.
//! * [`Compositor`] draws N layers (plane textures plus a transform, opacity and crop) into a
//!   16-bit float target at output resolution. Each layer converts Y'CbCr to linear RGB in its
//!   own draw with a shader generated for its pixel layout, and layers blend in linear light.
//! * [`Presenter`] encodes the composite for a window surface; [`Converter`] is the
//!   single-layer, 1:1 special case with read-back (tests, headless output).
//!
//! Nothing here rounds through 8 bits: samples are uploaded as `R8Uint`/`R16Uint` (or their
//! two- and four-channel forms), converted in 32-bit float, and stored as `Rgba16Float`.

pub mod canvas;
pub mod colour;
pub mod composite;
mod convert;
/// Camera RAW develop on the GPU (Bayer plane → 16-bit R'G'B').
pub mod debayer;
pub mod denoise;
/// Zero-copy DMA-BUF import (Linux, Vulkan). Behind the off-by-default `zero-copy` feature:
/// see the module documentation for what is not sound yet.
#[cfg(all(target_os = "linux", feature = "zero-copy"))]
pub mod dmabuf;
pub mod finish;
pub mod fx;
mod gpu;
pub mod hue_curves;
pub mod input;
pub mod looks;
pub mod maps;
pub mod passage;
mod pipelines;
mod present;
pub mod scopes;
pub mod secondary;
mod submit_gate;
mod sweep;
pub mod text;
pub mod through;
mod timer;
pub mod tone;
pub mod upload;

pub use canvas::{Canvas, Encoding, PendingPlanes, PlaneFormat, Planes};
pub use colour::{BlendMode, ColourChain, GradeTables, HdrPrimaries, HdrWheels, LayerColour, Lut, LutKind, ToneMap};
pub use composite::{
    Affine, Blend, BlendSpace, ComposeSettings, Compositor, EdgeMask, Layer, OutputMode, Rect, SignalCurve,
};
pub use convert::{ConvertSettings, ConvertTimings, Converter, Linearize, MAX_PIXELS, Output, read_texture};
pub use debayer::{Debayer, DebayerTimings};
pub use denoise::{Denoise, Denoiser, Noise};
pub use finish::{Blur, Finish, Grain, Sharpen};
pub use fx::{AdjustWindow, Key, LayerFx, Mask, MaskShape, Stabilised};
pub use gpu::{AdapterSummary, Gpu, GpuOptions};
pub use hue_curves::HueCurves;
pub use pipelines::{Ahead, PAUSE};
pub use present::{PresentStats, Presenter};
pub use scopes::{ScopeData, ScopeSettings, Scopes};
pub use submit_gate::SubmitGate;
pub use through::{Bent, Through};
pub use timer::GpuTimer;
pub use tone::Tone;
pub use upload::{GpuFrame, UploadCounters, UploadTimings, Uploader};

pub use wgpu;

#[derive(Debug)]
pub enum Error {
    NoAdapter(String),
    Device(String),
    Surface(String),
    Unsupported(String),
    /// The frame is larger than the device or [`MAX_PIXELS`] allows.
    TooLarge(String),
    Map(String),
    /// A panic inside wgpu or the driver, caught at the render boundary.
    Panic(String),
}

thread_local! {
    static CATCHING: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Whether a panic on this thread now would be caught by [`catch_panic`] (a panic hook asks: such
/// a panic does not end the program).
pub fn panic_is_caught() -> bool {
    CATCHING.with(|c| c.get() > 0)
}

/// Runs `f`, turning a panic inside it (wgpu validation in code paths without an error scope,
/// a driver bug) into [`Error::Panic`] so one bad frame cannot take the process down.
pub fn catch_panic<T>(f: impl FnOnce() -> Result<T>) -> Result<T> {
    CATCHING.with(|c| c.set(c.get() + 1));
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
    CATCHING.with(|c| c.set(c.get() - 1));
    match caught {
        Ok(r) => r,
        Err(p) => {
            let msg = p
                .downcast_ref::<String>()
                .cloned()
                .or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string()))
                .unwrap_or_else(|| "unknown panic".into());
            Err(Error::Panic(msg))
        }
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::NoAdapter(s) => write!(f, "no GPU adapter: {s}"),
            Error::Device(s) => write!(f, "GPU device: {s}"),
            Error::Surface(s) => write!(f, "surface: {s}"),
            Error::Unsupported(s) => write!(f, "unsupported: {s}"),
            Error::TooLarge(s) => write!(f, "frame too large: {s}"),
            Error::Map(s) => write!(f, "readback: {s}"),
            Error::Panic(s) => write!(f, "GPU code panicked: {s}"),
        }
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;
