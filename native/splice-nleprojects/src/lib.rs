//! # splice-nleprojects
//!
//! Premiere Pro (`.prproj`) and DaVinci Resolve (`.drp`, disk-library `Project.db`) project
//! files for Splice, ported from the reference application (`premiere.py`,
//! `premiere_effects.py`, the vendored py-premiere, `resolve/`).
//!
//! Every format is read into the reference's project shape (a `.splice.json` value), which
//! [`splice_model::migrate::import_reference`] turns into the native model; what a format holds
//! that the reference does not map is listed as a warning, never dropped silently. Files are
//! untrusted: sizes, expansion (gzip, zip, zstd), element counts, nesting and database rows are
//! bounded, XML entities are never defined or expanded, and malformed input is an error, not a
//! panic.
//!
//! The command logic the `splice-nleprojects` binary runs lives in [`cli`], so the general
//! `splice` command can take it over.

pub mod cli;
pub mod premiere;
pub mod py;
pub mod resolve;
pub mod xml;
pub mod zip;

use std::fmt;

/// Why a project could not be read or written. `message` is meant for the person opening the
/// file (the reference's `ValueError` text where one exists).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    /// What went wrong.
    pub message: String,
    /// The project holds something this writer does not write (nothing is wrong with it).
    pub unwritten: bool,
}

impl Error {
    /// A refusal with a message.
    pub fn invalid(message: impl Into<String>) -> Error {
        Error { message: message.into(), unwritten: false }
    }

    /// A save refused because it would drop something.
    pub fn unwritten(message: impl Into<String>) -> Error {
        Error { message: message.into(), unwritten: true }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Error {}

impl From<xml::XmlError> for Error {
    fn from(e: xml::XmlError) -> Error {
        Error::invalid(e.0)
    }
}

/// Result alias.
pub type Result<T> = std::result::Result<T, Error>;
