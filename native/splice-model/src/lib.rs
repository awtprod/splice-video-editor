//! # splice-model
//!
//! Splice's project model, the first crate of the native rewrite (`docs/native/architecture.md`,
//! phase 1): a typed, versioned project format with exact time, the reference application's
//! validation, its edit operations and undo.
//!
//! - [`time`]: exact time in ticks (1/70,560,000 s) and rational frame rates.
//! - [`timecode`]: SMPTE timecode, drop-frame and non-drop.
//! - [`validate`]: `validateProject` and the feature validators, over reference project JSON.
//! - [`schema`]: the typed project, with unknown fields kept.
//! - [`migrate`]: open a reference `.splice.json` (float seconds), snap it to exact time with a
//!   report of anything off-grid, save the versioned format, export the reference shape again.
//! - [`edit`]: edit operations as pure functions, the checks every edit passes, and undo.
//! - [`change`]: what differs between two states, laid onto a third (several people at once).
//! - [`editorial`]: multicam clips as the plain clips they play (shared by picture and sound).
//!
//! This crate is pure data and logic: no media I/O, no interface, no `unsafe`.

pub mod camera;
pub mod camera_raw;
mod chain;
pub mod change;
pub mod clips;
pub mod denoise;
pub mod edit;
pub mod editorial;
pub mod error;
pub mod finish;
pub mod follow;
pub mod grade;
mod identity;
pub mod ids;
pub mod input_color;
pub mod js;
mod luts;
pub mod maps;
pub mod migrate;
pub mod paths;
pub mod pin;
pub mod schema;
pub mod secondary;
pub mod separate;
pub mod space;
pub mod time;
pub mod timecode;
pub mod track;
pub mod transition;
pub mod upright;
pub mod valid;
pub mod validate;

pub use error::{Code, ModelError, Result};
pub use ids::{ClipId, LinkGroupId, MarkerId, MediaId};
pub use schema::Project;
pub use time::{FrameRate, Time};
pub use valid::ValidProject;
