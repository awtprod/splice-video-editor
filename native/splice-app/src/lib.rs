//! # splice-app
//!
//! The Splice editor (phase 5 of `docs/native/architecture.md`): docked bins, source and program
//! monitors, a GPU-drawn timeline and an inspector, in egui on the `wgpu` device that
//! `splice-render` composites with. Projects, edits and undo are `splice-model`'s; decoding is
//! `splice-media`'s; the monitors draw through `splice-render`.
//!
//! Everything the interface changes goes through [`commands::Command`], which the interface
//! tests and the edit fuzzer drive directly.

pub mod about;
pub mod agent;
pub mod app;
pub mod automation;
pub mod background;
pub mod balance_ui;
pub mod camera;
pub mod caption_look;
pub mod captions;
pub mod clip_menu;
pub mod clipboard;
pub mod colour;
pub mod commands;
pub mod crashlog;
pub mod denoise_ui;
pub mod dialogs;
pub mod document;
pub mod drops;
pub mod easing_ui;
pub mod effects;
pub mod encoders;
pub mod engine;
pub mod export;
pub mod export_ui;
pub mod finish_ui;
pub mod flows;
pub mod following;
pub mod full_screen;
pub mod grade;
pub mod grade_looks;
pub mod guard;
pub mod hear;
pub mod held;
pub mod icons;
pub mod input_colour;
pub mod interchange;
pub mod kept;
pub mod kept_queue;
pub mod keymap;
pub mod long_lines;
pub mod loudness;
pub mod maps_ui;
pub mod markers;
pub mod mcp;
pub mod media_files;
pub mod mixer;
pub mod models_ui;
pub mod monitor;
pub mod multicam;
pub mod nest_ui;
pub mod notices;
pub mod number;
pub mod panels;
pub mod pin_ui;
pub mod places;
pub mod prefs;
pub mod probe;
pub mod program;
pub mod proxies;
pub mod queue;
pub mod ramp_ui;
pub mod raw_again;
pub mod raw_attached;
pub mod raw_decoders;
pub mod raw_proxies;
pub mod raw_ui;
pub mod recipe;
pub mod resolution;
pub mod roll_text;
pub mod roll_ui;
pub mod scopes;
pub mod secondaries;
pub mod secondary_monitor;
pub mod separate;
pub mod separate_ui;
pub mod sequence_ui;
pub mod session_end;
pub mod sound;
pub mod sound_fx;
pub mod sound_jobs;
pub mod source;
pub mod speech;
pub mod stabilise;
pub mod standing;
pub mod strips;
pub mod subclips;
pub mod subject;
pub mod system_clipboard;
pub mod theme;
pub mod timeline;
pub mod timeline_io;
pub mod title_drag;
pub mod title_fonts;
pub mod title_lines;
pub mod title_looks;
pub mod title_ui;
pub mod tracking;
pub mod transition_gallery;
mod transition_look;
pub mod transitions;
pub mod trim;
pub mod turnovers;
pub mod typing;
pub mod voice;
pub mod workspace;
pub mod writer;

pub use app::{SpliceApp, Startup};
pub use commands::Command;
