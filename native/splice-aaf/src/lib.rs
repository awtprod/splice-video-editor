//! # splice-aaf
//!
//! AAF turnover to sound post (Pro Tools, Fairlight, Nuendo), ported from the reference's
//! `interchange/aaf` (phase 6 of `docs/native/architecture.md`), and AAF read back.
//!
//! - [`cfb`]: the Microsoft Compound File Binary container (writer, and a reader hardened for
//!   untrusted files).
//! - [`objects`]: the AAF stored format and object model (writing); [`reader`]: reading any AAF's
//!   objects back through its own MetaDictionary.
//! - [`cut`], [`flatten`], [`plan`]: a reference-shaped project as mono tracks of sample-exact
//!   clips, with clip gain, fades, crossfades and pan.
//! - [`writer`]: the Edit Protocol mob chains; [`consolidate`] and [`bwf`]: Broadcast WAVs with
//!   handles, read through `splice-audio`'s offline source readers.
//! - [`turnover`]: the linked and consolidated deliveries and their report.
//! - [`import`]: an AAF's composition as a `splice-model` project.
//! - [`cli`]: the `splice-aaf` command (export, inspect, import), callable from other binaries.

// `json!` with many keys (the inspect output) needs a deeper macro recursion.
#![recursion_limit = "256"]

// The generated baseline tables (see `tools/generate_baseline.py`).
#[rustfmt::skip]
mod baseline;

pub mod bwf;
pub mod cfb;
pub mod cli;
pub mod consolidate;
pub mod cut;
pub mod flatten;
pub mod ids;
pub mod import;
pub mod inspect;
pub mod media;
pub mod model;
pub mod objects;
pub mod plan;
pub mod probe;
pub mod q;
pub mod reader;
pub mod staging;
pub mod timecode;
pub mod turnover;
pub mod writer;

pub use cut::InterchangeError;
pub use turnover::{Export, consolidated, linked, options_from};
