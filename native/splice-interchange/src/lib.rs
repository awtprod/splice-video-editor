//! # splice-interchange
//!
//! Timeline interchange for Splice (`docs/native/architecture.md`, phase 6): FCPXML, Final Cut
//! Pro 7 XML (xmeml), CMX 3600 EDL, OpenTimelineIO and markers, to and from projects. A port of
//! the reference application's `interchange/` package: every mapping it performs is kept, and
//! anything a format cannot carry is reported, never dropped silently.
//!
//! - [`api`]: export a project to timeline files with a loss report; import a timeline file into
//!   a new project with compatibility warnings. Works on the reference project shape (JSON) and,
//!   through [`model`], on `splice-model` projects.
//! - [`cut`]: the frame-exact cut list every writer shares.
//! - [`fcpxml`], [`xmeml`], [`edl`], [`otio`]: the formats.
//! - [`xml`]: the untrusted-XML parser (no DTD, no entity expansion, size and depth limits).
//!
//! Untrusted input never panics: sizes, element counts, nesting and the work an import may do
//! ([`budget`]) are bounded, and every refusal is an [`InterchangeError`] with the reference's
//! message.

pub mod api;
pub mod budget;
pub mod cut;
pub mod edl;
pub mod fcpxml;
pub mod media;
pub mod model;
pub mod otio;
pub mod project;
pub mod py;
pub mod ratio;
pub mod timecode;
pub mod xmeml;
pub mod xml;
pub mod zip;

pub use cut::{ErrorKind, InterchangeError, Result};
