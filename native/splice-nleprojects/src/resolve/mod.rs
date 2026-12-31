//! DaVinci Resolve projects: `.drp` archives and disk-library `Project.db` files
//! (`resolve/__init__.py`).

pub mod blobs;
pub mod codec;
pub mod drp_seed;
pub mod effects;
pub mod facts;
pub mod fairlight;
pub mod fusion;
pub mod grade;
pub mod importer;
pub mod items;
pub mod json;
pub mod limits;
pub mod mediapool;
pub mod place;
pub mod rows;
pub mod save;
pub mod source;
#[cfg(windows)]
mod win;
pub mod writer;
pub mod zstd;

use std::path::Path;

use serde_json::{Map, Value as Json};

use crate::Result;

pub use source::{Source, list_library};

/// The start of a text, at most `units` UTF-16 units of it (what the model's limits count).
fn start_of(text: &str, mut units: usize) -> String {
    text.chars()
        .take_while(|c| {
            let fits = c.len_utf16() <= units;
            units = units.saturating_sub(c.len_utf16());
            fits
        })
        .collect()
}

/// A random (version 4) uuid in lower-case text.
pub fn uuid4() -> String {
    crate::premiere::save::uuid4()
}

/// Which timeline to open.
#[derive(Debug, Clone, Copy)]
pub enum Pick<'a> {
    /// By position.
    Index(i64),
    /// By Resolve id.
    Id(&'a str),
}

fn open(
    model: &mut importer::Model,
    pick: Pick,
    link: Option<importer::LinkMedia>,
    source_ref: Map<String, Json>,
) -> Result<Json> {
    let index = match pick {
        Pick::Index(i) => i,
        Pick::Id(id) => importer::timeline_index(model, id)? as i64,
    };
    importer::to_splice(model, index, link, source_ref)
}

/// Splice's project for one timeline of a `.drp`.
pub fn open_drp(data: &[u8], pick: Pick, link: Option<importer::LinkMedia>) -> Result<Json> {
    let src = source::load_drp(data)?;
    let mut model = importer::read(&src)?;
    let mut r = Map::new();
    r.insert("format".into(), Json::from("drp"));
    open(&mut model, pick, link, r)
}

/// Splice's project for one timeline of a library `Project.db` (read via a private snapshot).
pub fn open_library_project(
    path: &Path,
    pick: Pick,
    link: Option<importer::LinkMedia>,
    scratch: Option<&Path>,
) -> Result<Json> {
    let src = source::load_library(path, scratch, None)?;
    let mut model = importer::read(&src)?;
    let mut r = Map::new();
    r.insert("format".into(), Json::from("library"));
    r.insert("path".into(), Json::from(path.to_string_lossy().into_owned()));
    open(&mut model, pick, link, r)
}
