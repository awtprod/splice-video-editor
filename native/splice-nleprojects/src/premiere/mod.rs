//! Premiere Pro projects (`.prproj`): gzip-framed XML object graphs.

pub mod audit;
pub mod build;
pub mod document;
pub mod effects;
pub mod effects_write;
pub mod flatbuf;
pub mod model;
pub mod params;
pub mod params_write;
pub mod read;
pub mod save;

pub use read::{OpenOptions, open_project};
pub use save::save_project;

/// The refusal tail for edits the native writer does not make yet.
pub fn save_not_ported() -> &'static str {
    "is not ported to the native Premiere writer yet; save from the reference application"
}
