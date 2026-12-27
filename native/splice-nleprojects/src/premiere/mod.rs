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
pub mod sounds;

pub use read::{OpenOptions, open_project, titles_with_unseen_transitions};
pub use save::{original_sha256, save_project, save_project_in};
pub use sounds::mark_cuts;

/// The refusal of something this writer does not write, named as the application shows it.
pub fn not_saved(what: &str) -> crate::Error {
    crate::Error::unwritten(format!("{what} cannot be saved to Premiere yet. Save a Splice project instead."))
}
