//! The `splice-nleprojects` commands, as library functions the binary (and later the general
//! `splice` command) call.
//!
//! ```text
//! splice-nleprojects inspect <file>                       what a project holds, as JSON
//! splice-nleprojects import <file> <out.splice.json> [--replace]   the native project (versioned) and warnings;
//!                                                         out must not exist (--replace: it may be a Splice project)
//! splice-nleprojects premiere-open [--index N] [roots]    stdin .prproj -> reference project JSON
//! splice-nleprojects premiere-save [roots]                stdin reference JSON -> .prproj bytes
//! splice-nleprojects drp-open [--index N | --timeline-id ID]   stdin .drp -> reference JSON
//! splice-nleprojects library-open <Project.db> [--index N | --timeline-id ID]
//! splice-nleprojects library-list <folder>
//! splice-nleprojects resolve-save                        stdin request JSON -> a new project in a Resolve library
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

fn hex_digit(b: u8) -> Option<u8> {
    (b as char).to_digit(16).map(|d| d as u8)
}

fn unquote(path: &str) -> String {
    let b = path.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        // The two digits are read as bytes: a `%` before a multi-byte letter is not a cut in it.
        if b[i] == b'%'
            && i + 3 <= b.len()
            && let (Some(hi), Some(lo)) = (hex_digit(b[i + 1]), hex_digit(b[i + 2]))
        {
            out.push(hi << 4 | lo);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// How the desktop editor saves a Premiere project: a media item's own file path is the file
/// (the web server and the command line instead take only `/media/` and `/assets/` URLs inside
/// their roots, see [`Roots`]). A name is never decoded or cut at `?`, `#` or `%`: those are
/// legal in file names, and a Linux path that begins `/media/` (where USB drives are mounted) is
/// an ordinary one.
#[derive(Debug, Clone, Default)]
pub struct LocalFiles {
    /// The folder relative media paths are under: the project's.
    pub base: Option<PathBuf>,
    /// The folder of the Premiere project written: new media gets its path relative to it.
    pub project_dir: Option<PathBuf>,
}

impl LocalFiles {
    /// The name a media item gives its own file: the original's when `src` is a proxy it came
    /// with, else `path`, else `src`. An attached proxy is never the file written.
    pub fn own_name(m: &serde_json::Map<String, Json>) -> Option<String> {
        let text = |k: &str| m.get(k).and_then(Json::as_str).filter(|s| !s.is_empty());
        let src = text("src");
        let original = text("originalSrc").filter(|o| Some(*o) != src);
        original.or(text("path")).or(src).map(str::to_string)
    }

    /// `name` as a path: `file://` and the `\\?\` of Windows verbatim paths go, a relative one is
    /// under the project's folder. `None` when it is relative and no folder is known.
    pub fn path_of(&self, name: &str) -> Option<PathBuf> {
        let name = name.strip_prefix("file://").unwrap_or(name);
        let p = PathBuf::from(splice_model::paths::plain_text(name));
        if p.is_absolute() { Some(p) } else { self.base.as_ref().map(|b| b.join(p)) }
    }

    /// The file media item `m` stands for, refused by name when it has none or it is missing.
    pub fn file(&self, m: &serde_json::Map<String, Json>) -> Result<PathBuf> {
        let name = m.get("name").and_then(Json::as_str).filter(|n| !n.is_empty()).unwrap_or("A media item");
        let own = Self::own_name(m).ok_or_else(|| Error::invalid(format!("\"{name}\" has no file to save")))?;
        let path = self.path_of(&own).ok_or_else(|| {
            Error::invalid(format!(
                "\"{name}\": the file is named {own}, relative to a project folder that is not known; save the \
                 project first or relink it"
            ))
        })?;
        if !path.is_file() {
            return Err(Error::invalid(format!("\"{name}\": the file {} is missing", path.display())));
        }
        Ok(path)
    }
}

impl Roots {
    /// The reference's `_playback_url`: a path inside a root as its URL, else "".
    pub fn playback_url(&self, path: &str) -> String {
        let Ok(resolved) = std::fs::canonicalize(path) else { return String::new() };
        for (prefix, base) in [("/assets/", &self.assets), ("/media/", &self.media)] {
            let Some(base) = base else { continue };
            let Ok(base) = std::fs::canonicalize(base) else { continue };
            if let Ok(rel) = resolved.strip_prefix(&base)
                && resolved.is_file()
            {
                return format!("{prefix}{}", quote(&rel.to_string_lossy().replace('\\', "/")));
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
        let resolved =
            std::fs::canonicalize(base.join(&rest)).map_err(|_| Error::invalid("Media file is unavailable"))?;
        if !resolved.is_file() || !resolved.starts_with(&base) {
            return Err(Error::invalid("Media file is unavailable"));
        }
        Ok(splice_model::paths::plain(&resolved))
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
    /// Reading-limit overrides (`--limit NAME=VALUE`).
    pub limits: std::collections::HashMap<String, i64>,
    /// Positional arguments.
    pub positional: Vec<String>,
}

/// Parse `--index`, `--timeline-id`, `--media-root`, `--assets-root` and positionals.
pub fn parse_options(args: &[String]) -> Result<Options> {
    let mut o = Options::default();
    let mut i = 0;
    while i < args.len() {
        let value =
            |i: usize| args.get(i + 1).cloned().ok_or_else(|| Error::invalid(format!("{} needs a value", args[i])));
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
            "--limit" => {
                let v = value(i)?;
                let (name, n) = v.split_once('=').ok_or_else(|| Error::invalid("--limit takes NAME=VALUE"))?;
                let n: f64 = n.parse().map_err(|_| Error::invalid("--limit value must be a number"))?;
                o.limits.insert(name.to_string(), n as i64);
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
    if !o.limits.is_empty() {
        crate::resolve::limits::set(o.limits.clone()).map_err(Error::invalid)?;
    }
    Ok(o)
}

/// Open a Premiere project's sequence as reference JSON.
pub fn premiere_open(data: &[u8], o: &Options) -> Result<Json> {
    let url = |p: &str| o.roots.playback_url(p);
    crate::premiere::open_project(data, o.index, &crate::premiere::OpenOptions { playback_url: &url })
}

/// Opens `path` for reading, only if it is a regular file (a link to one is followed). Looked at
/// before it is opened, and opened without waiting (Unix: `O_NONBLOCK`) and looked at again once
/// open, so a pipe, a device or a socket, also one put in the place of the file meanwhile, is
/// refused and never waited for.
pub fn open_regular(path: &Path) -> std::io::Result<std::fs::File> {
    let not_regular = || std::io::Error::other("it is not a regular file (a pipe, a device or a folder?)");
    if !std::fs::metadata(path)?.is_file() {
        return Err(not_regular());
    }
    let mut o = std::fs::OpenOptions::new();
    o.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32);
    }
    let f = o.open(path)?;
    if !f.metadata()?.is_file() {
        return Err(not_regular());
    }
    Ok(f)
}

/// Read a whole file, bounded.
pub fn read_file(path: &Path, limit: u64) -> Result<Vec<u8>> {
    use std::io::Read;
    let f = open_regular(path).map_err(|e| Error::invalid(format!("cannot read {}: {e}", path.display())))?;
    let mut out = Vec::new();
    f.take(limit + 1)
        .read_to_end(&mut out)
        .map_err(|e| Error::invalid(format!("cannot read {}: {e}", path.display())))?;
    if out.len() as u64 > limit {
        return Err(Error::invalid("The project file is larger than Splice opens."));
    }
    Ok(out)
}

/// How a Resolve open links media.
#[derive(Debug, Clone, Default)]
pub enum Linking {
    /// No linking (every file stays offline, with the reference's note).
    #[default]
    None,
    /// Report the paths that would be linked instead of the project.
    Pending,
    /// The caller's results, one per pending path, in order.
    Results(Vec<Json>),
}

/// Parse `--pending-media` / `--link-results FILE` from positionals.
pub fn linking(o: &mut Options) -> Result<Linking> {
    let mut out = Linking::None;
    let mut rest = Vec::new();
    let mut i = 0;
    while i < o.positional.len() {
        match o.positional[i].as_str() {
            "--pending-media" => out = Linking::Pending,
            "--link-results" => {
                let file = o.positional.get(i + 1).ok_or_else(|| Error::invalid("--link-results needs a file"))?;
                let text =
                    std::fs::read_to_string(file).map_err(|e| Error::invalid(format!("cannot read {file}: {e}")))?;
                let v: Json =
                    serde_json::from_str(&text).map_err(|e| Error::invalid(format!("{file} is not JSON: {e}")))?;
                out = Linking::Results(
                    v.as_array().cloned().ok_or_else(|| Error::invalid("--link-results must hold a list"))?,
                );
                i += 1;
            }
            other => rest.push(other.to_string()),
        }
        i += 1;
    }
    o.positional = rest;
    Ok(out)
}

fn resolve_open(
    link: &Linking,
    open: &dyn Fn(Option<crate::resolve::importer::LinkMedia>) -> Result<Json>,
) -> Result<Json> {
    match link {
        Linking::None => open(None),
        Linking::Results(results) => {
            let r = results.clone();
            open(Some(&move |_paths: &[String]| r.clone()))
        }
        Linking::Pending => {
            let seen = std::cell::RefCell::new(Vec::<String>::new());
            let record = |paths: &[String]| {
                seen.borrow_mut().extend(paths.iter().cloned());
                paths.iter().map(|_| serde_json::json!({"offline": "missing"})).collect()
            };
            open(Some(&record))?;
            Ok(Json::Array(seen.into_inner().into_iter().map(Json::from).collect()))
        }
    }
}

fn pick(o: &Options) -> crate::resolve::Pick<'_> {
    match &o.timeline_id {
        Some(id) => crate::resolve::Pick::Id(id),
        None => crate::resolve::Pick::Index(o.index),
    }
}

/// `drp-open`: a `.drp` timeline as reference JSON (or the paths it would link).
pub fn drp_open(data: &[u8], o: &Options, link: &Linking) -> Result<Json> {
    resolve_open(link, &|l| crate::resolve::open_drp(data, pick(o), l))
}

/// `library-open`: a library project's timeline as reference JSON.
pub fn library_open(path: &Path, o: &Options, link: &Linking, scratch: Option<&Path>) -> Result<Json> {
    resolve_open(link, &|l| crate::resolve::open_library_project(path, pick(o), l, scratch))
}

/// `library-list`.
pub fn library_list(root: &Path) -> Result<Json> {
    let (projects, truncated) = crate::resolve::list_library(root)?;
    Ok(serde_json::json!({"projects": projects, "truncated": truncated}))
}

/// The kind of project a file holds, from its first bytes.
pub fn sniff(data: &[u8]) -> &'static str {
    if data.starts_with(crate::resolve::source::SQLITE_MAGIC) {
        "library"
    } else if data.starts_with(b"PK") {
        "drp"
    } else {
        "premiere"
    }
}

/// At most `limit` bytes of a file (a reader past them refuses it in its own words).
fn read_up_to(path: &Path, limit: u64) -> Result<Vec<u8>> {
    use std::io::Read;
    let f = open_regular(path).map_err(|e| Error::invalid(format!("cannot read {}: {e}", path.display())))?;
    let mut out = Vec::new();
    f.take(limit).read_to_end(&mut out).map_err(|e| Error::invalid(format!("cannot read {}: {e}", path.display())))?;
    Ok(out)
}

/// The first bytes of a file, enough to tell its kind ([`sniff`]).
fn head_of(path: &Path) -> Result<Vec<u8>> {
    read_up_to(path, 4096)
}

/// Open any supported file as reference JSON (sequence/timeline `o.index`). The kind is told
/// from the file's first bytes; a file over that kind's limit is refused by its size, in the
/// kind's own words, without being read, and any other is read only up to the limit (a library
/// database is not read whole at all).
pub fn open_any(path: &Path, o: &Options) -> Result<Json> {
    let meta = std::fs::metadata(path).map_err(|e| Error::invalid(format!("cannot read {}: {e}", path.display())))?;
    if !meta.is_file() {
        return Err(Error::invalid(format!(
            "cannot read {}: it is not a regular file (a pipe, a device or a folder?)",
            path.display()
        )));
    }
    let size = meta.len();
    match sniff(&head_of(path)?) {
        "library" => library_open(path, o, &Linking::None, None),
        "drp" => {
            let limit = crate::resolve::source::drp_limit() as u64;
            if size > limit {
                return Err(crate::resolve::source::drp_too_large());
            }
            // (One byte past the limit: a file that grew since is refused by the reader.)
            drp_open(&read_up_to(path, limit + 1)?, o, &Linking::None)
        }
        _ => {
            let limit = crate::premiere::document::MAX_PROJECT_BYTES as u64;
            if size > limit {
                return Err(crate::premiere::document::too_large());
            }
            premiere_open(&read_up_to(path, limit + 1)?, o)
        }
    }
}

/// `inspect`: what a project holds and what Splice will warn about.
pub fn inspect(path: &Path, o: &Options) -> Result<Json> {
    let project = open_any(path, o)?;
    let kind = sniff(&head_of(path)?);
    let count = |k: &str| project.get(k).and_then(Json::as_array).map(Vec::len).unwrap_or(0);
    let names =
        project.get("premiereSequences").or_else(|| project.get("resolveTimelines")).cloned().unwrap_or(Json::Null);
    Ok(serde_json::json!({
        "format": kind, "name": project.get("name"), "sequences": names,
        "width": project.get("width"), "height": project.get("height"), "fps": project.get("fps"),
        "clips": count("clips"), "media": count("media"), "markers": count("markers"), "captions": count("captions"),
        "warnings": project.get("compatibilityWarnings").cloned().unwrap_or(Json::Array(vec![])),
    }))
}

/// `import`: the native, versioned project (`splice-model`) and the migration report.
pub fn import(path: &Path, o: &Options) -> Result<(String, Vec<String>)> {
    let project = open_any(path, o)?;
    let mut notes: Vec<String> = project
        .get("compatibilityWarnings")
        .and_then(Json::as_array)
        .map(|a| a.iter().filter_map(Json::as_str).map(|s| format!("warning: {s}")).collect())
        .unwrap_or_default();
    let imported = splice_model::migrate::import_reference(&project, splice_model::migrate::ImportOptions::default())
        .map_err(|e| Error::invalid(format!("{} [{}]", e.message, e.code.as_str())))?;
    for off in &imported.report.off_grid {
        notes.push(format!("off-grid: {} was {} s; now {} s", off.path, off.seconds, off.snapped));
    }
    for n in &imported.report.notes {
        notes.push(format!("note: {n}"));
    }
    Ok((splice_model::migrate::save_native(&imported.project), notes))
}

/// `premiere-save`: a reference-shaped project (JSON) back to `.prproj` bytes.
pub fn premiere_save(json: &[u8], o: &Options) -> Result<Vec<u8>> {
    let value: Json = serde_json::from_slice(json).map_err(|e| Error::invalid(format!("Invalid project ({e})")))?;
    crate::premiere::save_project(&value, &o.roots)
}

/// What a project saved by [`premiere_save`] leaves behind, a line for each media item with an
/// input colour.
pub fn premiere_not_carried(json: &[u8]) -> Vec<String> {
    let value: Json = serde_json::from_slice(json).unwrap_or_default();
    let media = value.get("media").and_then(Json::as_array).map(Vec::as_slice).unwrap_or_default();
    let find = |id: &str| media.iter().find(|m| m.get("id").and_then(Json::as_str) == Some(id));
    let mut out = Vec::new();
    for m in media {
        if let Some(input) = splice_model::input_color::not_carried(m, find) {
            let name = m.get("name").and_then(Json::as_str).unwrap_or("A media item");
            out.push(format!("{name}: its {input} is not carried; set it where you open this."));
        }
    }
    out
}

/// The SHA-256 of `bytes`, in lower-case hex.
pub fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

/// What a command writes, to check the destination against.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Output {
    /// A new Splice project (JSON): nothing is replaced, and a file that appears at the name
    /// while it is written is not replaced either.
    SpliceJson,
    /// A Splice project (JSON) that may replace an existing Splice project (and nothing else).
    SpliceJsonReplacing,
    /// A Premiere project.
    Premiere,
}

fn is_library_name(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n == "project.db" || n.ends_with("-wal") || n.ends_with("-shm") || n.ends_with("-journal")
}

/// Write `bytes` to `dest` safely: a [`Output::SpliceJson`] file is new (an existing one is
/// refused); refused when `dest` is (or resolves to, through a symbolic
/// link, a hard link, `..` or letter case) any of `inputs`; refused for anything a Resolve library
/// is made of (this crate never writes libraries) and for an existing file of another kind;
/// `validate` runs first; the bytes go to a new file beside `dest`, flushed, and replace it with
/// one rename, so a refusal or a failure leaves an existing `dest` exactly as it was. A replaced
/// file keeps its mode (and owner and group where permitted).
pub fn write_output(
    dest: &Path,
    bytes: &[u8],
    inputs: &[&Path],
    kind: Output,
    validate: &dyn Fn(&[u8]) -> Result<()>,
) -> Result<()> {
    write_output_checked(dest, bytes, inputs, kind, validate, &|| Ok(()))
}

/// [`write_output`], and `before_replace` runs once the new file is complete, right before it is
/// renamed over `dest`: a refusal there leaves `dest` as it is (the last look at what is about
/// to be replaced).
pub fn write_output_checked(
    dest: &Path,
    bytes: &[u8],
    inputs: &[&Path],
    kind: Output,
    validate: &dyn Fn(&[u8]) -> Result<()>,
    before_replace: &dyn Fn() -> Result<()>,
) -> Result<()> {
    use std::io::Write;
    let shown = dest.display();
    if dest.is_dir() {
        return Err(Error::invalid(format!("{shown} is a folder, not a file to write")));
    }
    let name = dest
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .ok_or_else(|| Error::invalid(format!("{shown} names no file")))?;
    // A file that cannot even be looked at is not known to be Splice's to replace.
    let exists = dest
        .try_exists()
        .map_err(|e| Error::invalid(format!("{shown} cannot be inspected ({e}); Splice will not replace it")))?;
    // Looked at, never opened, before it is known to be a plain file: opening a pipe waits for
    // the other end.
    if exists && !std::fs::metadata(dest).is_ok_and(|m| m.is_file()) {
        return Err(Error::invalid(format!(
            "{shown} is not a regular file (a pipe, a device or a folder); Splice will not replace it"
        )));
    }
    if exists {
        for input in inputs.iter().filter(|i| std::fs::metadata(i).is_ok_and(|m| m.is_file())) {
            if same_file::is_same_file(dest, input).unwrap_or(true) {
                return Err(Error::invalid(format!(
                    "{shown} is the input file ({}); choose another output",
                    input.display()
                )));
            }
        }
    }
    if is_library_name(&name) {
        return Err(Error::invalid(format!("{shown} is part of a Resolve library, which Splice does not write")));
    }
    if exists {
        let mut head = [0u8; 16];
        let n = open_regular(dest)
            .and_then(|mut f| std::io::Read::read(&mut f, &mut head))
            .map_err(|e| Error::invalid(format!("{shown} cannot be read ({e}); Splice will not replace it")))?;
        let head = &head[..n];
        let refused = head.starts_with(crate::resolve::source::SQLITE_MAGIC)
            || head.starts_with(b"PK")
            || (kind != Output::Premiere && head.starts_with(&[0x1f, 0x8b]))
            || (kind == Output::Premiere
                && !head.is_empty()
                && !head.starts_with(&[0x1f, 0x8b])
                && !head.starts_with(b"<?xml"));
        if refused {
            return Err(Error::invalid(format!(
                "{shown} already holds another kind of file; Splice will not replace it"
            )));
        }
        match kind {
            Output::SpliceJson => {
                return Err(Error::invalid(format!(
                    "{shown} already exists; Splice will not replace it. Choose a name that is not used (or give \
                     --replace to replace a Splice project)"
                )));
            }
            Output::SpliceJsonReplacing if !is_splice_project(dest) => {
                return Err(Error::invalid(format!(
                    "{shown} is not a Splice project; --replace only replaces one. Choose another name"
                )));
            }
            _ => {}
        }
    }
    validate(bytes)?;
    let dir = match dest.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => PathBuf::from("."),
    };
    clean_stale_temps(&dir, &name);
    let previous = std::fs::metadata(dest).ok();
    let (mut f, temp) = create_temp(&dir, &name)
        .map_err(|e| Error::invalid(format!("cannot write {shown}: {e}; nothing was changed")))?;
    let mut refused: Option<Error> = None;
    let result = (|| -> std::io::Result<()> {
        f.write_all(bytes)?;
        f.sync_all()?;
        // Until here the copy is readable by this user only (0600 on Unix, whatever the umask).
        // The final mode: a replaced file's (and its owner and group where this user may set
        // them; set first, since a change of owner clears set-id bits), else a new file's.
        #[cfg(unix)]
        {
            use std::os::unix::fs::{MetadataExt, PermissionsExt};
            let mode = match &previous {
                Some(old) => {
                    if std::os::unix::fs::fchown(&f, Some(old.uid()), Some(old.gid())).is_err() {
                        let _ = std::os::unix::fs::fchown(&f, None, Some(old.gid()));
                    }
                    old.mode() & 0o7777
                }
                None => 0o666 & !umask(),
            };
            f.set_permissions(std::fs::Permissions::from_mode(mode))?;
            f.sync_all()?;
        }
        #[cfg(not(unix))]
        if let Some(old) = &previous {
            f.set_permissions(old.permissions())?;
        }
        drop(f);
        if let Err(e) = before_replace() {
            refused = Some(e);
            return Ok(());
        }
        // A new file takes its name only if nothing has it (not one that appeared meanwhile).
        if kind == Output::SpliceJson || !exists {
            return match crate::resolve::place::move_file_no_replace(&temp, dest) {
                Ok(()) => Ok(()),
                Err(crate::resolve::place::MoveError::Exists) => {
                    refused = Some(Error::invalid(format!(
                        "{shown} appeared while it was being written; Splice did not replace it. Choose another name"
                    )));
                    Ok(())
                }
                Err(crate::resolve::place::MoveError::Os(e)) => Err(e),
            };
        }
        std::fs::rename(&temp, dest)
    })();
    if let Some(e) = refused {
        let _ = std::fs::remove_file(&temp);
        return Err(e);
    }
    if let Err(e) = result {
        let _ = std::fs::remove_file(&temp);
        return Err(Error::invalid(format!("cannot write {shown}: {e}; nothing was changed")));
    }
    Ok(())
}

/// Whether `path` holds a Splice project: a JSON object with a schema version and its clips.
fn is_splice_project(path: &Path) -> bool {
    let Ok(bytes) = read_file(path, 1 << 30) else { return false };
    serde_json::from_slice::<Json>(&bytes).is_ok_and(|v| {
        v.get("schemaVersion").is_some_and(Json::is_number) && v.get("clips").is_some_and(Json::is_array)
    })
}

const TEMP_TAG: &str = ".splice-";

/// The private sibling an output is written to before it is renamed into place
/// (`.<name>.splice-<pid>-<time>.tmp`, created new, mode 0600 on Unix).
pub fn create_temp(dir: &Path, name: &str) -> std::io::Result<(std::fs::File, PathBuf)> {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let temp = dir.join(format!(".{name}{TEMP_TAG}{}-{nanos:x}.tmp", std::process::id()));
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    Ok((o.open(&temp)?, temp))
}

/// Remove the temporary siblings an interrupted write of `name` left in `dir`: those of a
/// process that no longer runs (Unix), or older than an hour (elsewhere).
pub fn clean_stale_temps(dir: &Path, name: &str) {
    let prefix = format!(".{name}{TEMP_TAG}");
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let file = e.file_name().to_string_lossy().into_owned();
        let Some(rest) = file.strip_prefix(&prefix).and_then(|r| r.strip_suffix(".tmp")) else { continue };
        let Some((pid, stamp)) = rest.split_once('-') else { continue };
        let (Ok(pid), true) = (pid.parse::<u32>(), stamp.bytes().all(|b| b.is_ascii_hexdigit())) else { continue };
        let Ok(meta) = std::fs::symlink_metadata(e.path()) else { continue };
        if !meta.is_file() || pid == std::process::id() {
            continue;
        }
        if !process_gone(pid, &meta) {
            continue;
        }
        let _ = std::fs::remove_file(e.path());
    }
}

#[cfg(unix)]
fn process_gone(pid: u32, _meta: &std::fs::Metadata) -> bool {
    let Some(pid) = rustix::process::Pid::from_raw(pid as i32) else { return true };
    matches!(rustix::process::test_kill_process(pid), Err(e) if e == rustix::io::Errno::SRCH)
}

#[cfg(not(unix))]
fn process_gone(_pid: u32, meta: &std::fs::Metadata) -> bool {
    meta.modified().ok().and_then(|t| t.elapsed().ok()).is_some_and(|age| age.as_secs() > 3600)
}

/// This process's file-creation mask (Linux: from `/proc/self/status`; elsewhere 022).
#[cfg(unix)]
fn umask() -> u32 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| s.lines().find_map(|l| l.strip_prefix("Umask:").map(|v| v.trim().to_string())))
        .and_then(|v| u32::from_str_radix(&v, 8).ok())
        .unwrap_or(0o022)
}

/// A saved Premiere project reads back.
pub fn premiere_reads_back(bytes: &[u8]) -> Result<()> {
    let mut doc = crate::premiere::document::Document::from_bytes(bytes)?;
    crate::premiere::model::parse(&mut doc)?;
    Ok(())
}

/// Check (`confirm` false) or save Splice timelines as a new project in a Resolve disk library
/// (`resolve.save.run`). `input` holds the dialog's request (`payload`), the kept originals the
/// caller found for its seed (`originals.library`, `originals.drp`: paths or null), Splice's
/// private folder (`scratch`), the local file of each media URL in the request (`media`), whether a
/// `.drp` may seed the save (`drpSeed`) and, optionally, the time new media are stamped with
/// (`now`, seconds since 1970). A refusal names the reference's exception class.
pub fn resolve_save(input: &Json) -> std::result::Result<Json, crate::resolve::writer::SaveError> {
    resolve_save_with(input, Default::default())
}

/// The same with hooks at its steps: an error of one stops the save there, with nothing placed.
pub fn resolve_save_with(
    input: &Json,
    hooks: crate::resolve::writer::Hooks,
) -> std::result::Result<Json, crate::resolve::writer::SaveError> {
    use crate::resolve::writer::SaveError;
    let path = |v: Option<&Json>| v.and_then(Json::as_str).filter(|s| !s.is_empty()).map(PathBuf::from);
    let originals = input.get("originals");
    let scratch = path(input.get("scratch")).ok_or_else(|| SaveError::value("resolve-save needs a scratch folder"))?;
    let mut media_files = std::collections::HashMap::new();
    if let Some(map) = input.get("media").and_then(Json::as_object) {
        for (src, local) in map {
            if let Some(local) = local.as_str() {
                media_files.insert(src.clone(), PathBuf::from(local));
            }
        }
    }
    let now = input.get("now").and_then(Json::as_i64).unwrap_or_else(|| {
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
    });
    let ctx = crate::resolve::save::Context {
        original_library: path(originals.and_then(|o| o.get("library"))),
        original_drp: path(originals.and_then(|o| o.get("drp"))),
        scratch,
        media_files,
        // Only an explicit `true`: the reference has no converter unless its caller passes one.
        drp_seed: input.get("drpSeed") == Some(&Json::Bool(true)),
        now,
        hooks,
    };
    crate::resolve::save::run(input.get("payload").unwrap_or(&Json::Null), &ctx)
}
