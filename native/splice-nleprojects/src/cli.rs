//! The `splice-nleprojects` commands, as library functions the binary (and later the general
//! `splice` command) call.
//!
//! ```text
//! splice-nleprojects inspect <file>                       what a project holds, as JSON
//! splice-nleprojects import <file> <out.splice.json>      the native project (versioned) and warnings
//! splice-nleprojects premiere-open [--index N] [roots]    stdin .prproj -> reference project JSON
//! splice-nleprojects premiere-save [roots]                stdin reference JSON -> .prproj bytes
//! splice-nleprojects drp-open [--index N | --timeline-id ID]   stdin .drp -> reference JSON
//! splice-nleprojects library-open <Project.db> [--index N | --timeline-id ID]
//! splice-nleprojects library-list <folder>
//! ```
//!
//! `roots` are `--media-root DIR` and `--assets-root DIR`: Splice's managed-media and bundled
//! asset folders, which map file paths to playback URLs and back (`/media/...`, `/assets/...`).

use std::path::{Path, PathBuf};

use serde_json::Value as Json;

use crate::{Error, Result};

/// Splice's media folders.
#[derive(Debug, Clone, Default)]
pub struct Roots {
    /// `/media/...` URLs live here.
    pub media: Option<PathBuf>,
    /// `/assets/...` URLs live here.
    pub assets: Option<PathBuf>,
}

fn quote(path: &str) -> String {
    let mut out = String::new();
    for b in path.bytes() {
        if b.is_ascii_alphanumeric() || b"_.-~/".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn unquote(path: &str) -> String {
    let b = path.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 3 <= b.len() {
            if let Ok(v) = u8::from_str_radix(&path[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

impl Roots {
    /// The reference's `_playback_url`: a path inside a root as its URL, else "".
    pub fn playback_url(&self, path: &str) -> String {
        let Ok(resolved) = std::fs::canonicalize(path) else { return String::new() };
        for (prefix, base) in [("/assets/", &self.assets), ("/media/", &self.media)] {
            let Some(base) = base else { continue };
            let Ok(base) = std::fs::canonicalize(base) else { continue };
            if let Ok(rel) = resolved.strip_prefix(&base) {
                if resolved.is_file() {
                    return format!("{prefix}{}", quote(&rel.to_string_lossy().replace('\\', "/")));
                }
            }
        }
        String::new()
    }

    /// The reference's `managed_media_path`/`resolve_media` for Splice URLs: `/media/<id>/<name>`
    /// or `/assets/...` as a local file inside its root.
    pub fn media_path(&self, src: &str) -> Result<PathBuf> {
        let without_query = src.split(['?', '#']).next().unwrap_or("");
        let path_part = match without_query.find("://") {
            Some(i) => without_query[i + 3..].find('/').map(|j| &without_query[i + 3 + j..]).unwrap_or(""),
            None => without_query,
        };
        let mut path = unquote(path_part);
        if path.starts_with("assets/") {
            path = format!("/{path}");
        }
        let (base, rest) = if let Some(rest) = path.strip_prefix("/media/") {
            (self.media.as_ref(), rest.to_string())
        } else if let Some(rest) = path.strip_prefix("/assets/") {
            (self.assets.as_ref(), rest.to_string())
        } else {
            return Err(Error::invalid("Media must be an uploaded file or bundled asset"));
        };
        let base = base.ok_or_else(|| Error::invalid("Media file is unavailable"))?;
        let base = std::fs::canonicalize(base).map_err(|_| Error::invalid("Media file is unavailable"))?;
        let resolved = std::fs::canonicalize(base.join(&rest)).map_err(|_| Error::invalid("Media file is unavailable"))?;
        if !resolved.is_file() || !resolved.starts_with(&base) {
            return Err(Error::invalid("Media file is unavailable"));
        }
        Ok(resolved)
    }
}

/// Parsed common options.
#[derive(Debug, Default)]
pub struct Options {
    /// Sequence or timeline index.
    pub index: i64,
    /// Resolve timeline id.
    pub timeline_id: Option<String>,
    /// Media roots.
    pub roots: Roots,
    /// Positional arguments.
    pub positional: Vec<String>,
}

/// Parse `--index`, `--timeline-id`, `--media-root`, `--assets-root` and positionals.
pub fn parse_options(args: &[String]) -> Result<Options> {
    let mut o = Options::default();
    let mut i = 0;
    while i < args.len() {
        let value = |i: usize| args.get(i + 1).cloned().ok_or_else(|| Error::invalid(format!("{} needs a value", args[i])));
        match args[i].as_str() {
            "--index" => {
                o.index = value(i)?.parse().map_err(|_| Error::invalid("--index must be an integer"))?;
                i += 1;
            }
            "--timeline-id" => {
                o.timeline_id = Some(value(i)?);
                i += 1;
            }
            "--media-root" => {
                o.roots.media = Some(PathBuf::from(value(i)?));
                i += 1;
            }
            "--assets-root" => {
                o.roots.assets = Some(PathBuf::from(value(i)?));
                i += 1;
            }
            other => o.positional.push(other.to_string()),
        }
        i += 1;
    }
    Ok(o)
}

/// Open a Premiere project's sequence as reference JSON.
pub fn premiere_open(data: &[u8], o: &Options) -> Result<Json> {
    let url = |p: &str| o.roots.playback_url(p);
    crate::premiere::open_project(data, o.index, &crate::premiere::OpenOptions { playback_url: &url })
}

/// Read a whole file, bounded.
pub fn read_file(path: &Path, limit: u64) -> Result<Vec<u8>> {
    use std::io::Read;
    let f = std::fs::File::open(path).map_err(|e| Error::invalid(format!("cannot read {}: {e}", path.display())))?;
    let mut out = Vec::new();
    f.take(limit + 1).read_to_end(&mut out).map_err(|e| Error::invalid(format!("cannot read {}: {e}", path.display())))?;
    if out.len() as u64 > limit {
        return Err(Error::invalid("The project file is larger than Splice opens."));
    }
    Ok(out)
}
