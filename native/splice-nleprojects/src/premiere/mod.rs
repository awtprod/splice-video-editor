//! Premiere Pro projects (`.prproj`): gzip-framed XML object graphs.

pub mod document;
pub mod effects;
pub mod flatbuf;
pub mod model;
pub mod params;
pub mod read;

pub use read::{OpenOptions, open_project};
