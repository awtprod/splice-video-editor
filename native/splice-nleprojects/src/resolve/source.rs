//! Read a Resolve project into element trees: a `.drp` archive or a disk-library `Project.db`
//! (`resolve/source.py`). Both come out in the `.drp` layout; a library's binary columns keep
//! their bytes (`Element::raw`) where a `.drp` holds hex. A library database is never opened in
//! place: it is copied to a private snapshot once it holds still, and SQLite reads the copy
//! read-only and immutable.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rusqlite::types::ValueRef;
use rusqlite::{Connection, OpenFlags};
use sha2::{Digest, Sha256};

use crate::xml::{self, Element, Limits};
use crate::{Error, Result, zip};

/// Largest `.drp` accepted.
pub const MAX_DRP_BYTES: usize = 256 * 1024 * 1024;
/// Most archive members.
pub const MAX_MEMBERS: usize = 20_000;
/// Largest XML member.
pub const MAX_MEMBER_BYTES: usize = 128 * 1024 * 1024;
/// Most XML in one archive.
pub const MAX_XML_BYTES: usize = 384 * 1024 * 1024;
/// Most elements in one project.
pub const MAX_ELEMENTS: usize = 3_000_000;
/// Largest library database.
pub const MAX_DB_BYTES: u64 = 512 * 1024 * 1024;
/// Most rows read.
pub const MAX_ROWS: i64 = 600_000;
/// Most bytes loaded from rows.
pub const MAX_LOAD_BYTES: i64 = 384 * 1024 * 1024;
/// Largest single value.
pub const MAX_VALUE_BYTES: i32 = 32 * 1024 * 1024;
/// Read deadline for one library.
pub const MAX_READ_SECONDS: u64 = 120;
/// Largest grade or Fusion composition read from a library: a clip's grade is far smaller unless it
/// holds the masks and tracks Splice does not show.
pub const MAX_WORK_BYTES: i64 = 16 * 1024 * 1024;
/// Largest total of them. What is past either limit is named as not read; the project opens.
pub const MAX_ALL_WORK_BYTES: i64 = 128 * 1024 * 1024;
/// SQLite's header.
pub const SQLITE_MAGIC: &[u8; 16] = b"SQLite format 3\x00";

/// A project read into the `.drp` layout.
#[derive(Debug, Clone)]
pub struct Source {
    /// `drp` or `library`.
    pub kind: &'static str,
    /// `SM_Project`.
    pub project: Element,
    /// `Sm2MpFolder` trees.
    pub bins: Vec<Element>,
    /// `Sm2SequenceContainer` trees.
    pub containers: Vec<Element>,
    /// SHA-256 of the bytes read.
    pub sha256: String,
    /// Archive members not imported.
    pub members: Vec<String>,
}

pub(crate) fn lim(name: &str, default: usize) -> usize {
    super::limits::size(name, default)
}

fn dbmax() -> u64 {
    super::limits::get("MAX_DB_BYTES", MAX_DB_BYTES as i64).max(0) as u64
}

fn sha_hex(data: &[u8]) -> String {
    let d = Sha256::digest(data);
    d.iter().map(|b| format!("{b:02x}")).collect()
}

fn utf8_declared(raw: &[u8]) -> Option<Vec<u8>> {
    // \A(?:BOM)?\s*<\?xml[^>]*?\bencoding\s*=\s*["']([^"']*)["']
    let mut s = raw.strip_prefix(b"\xef\xbb\xbf").unwrap_or(raw);
    while let Some((&c, rest)) = s.split_first() {
        if c.is_ascii_whitespace() {
            s = rest;
        } else {
            break;
        }
    }
    let s = s.strip_prefix(b"<?xml")?;
    let end = s.iter().position(|&b| b == b'>').unwrap_or(s.len());
    let decl = &s[..end];
    let mut i = 0;
    while i + 8 <= decl.len() {
        if &decl[i..i + 8] == b"encoding" && (i == 0 || !(decl[i - 1].is_ascii_alphanumeric() || decl[i - 1] == b'_')) {
            let mut j = i + 8;
            while j < decl.len() && decl[j].is_ascii_whitespace() {
                j += 1;
            }
            if decl.get(j) != Some(&b'=') {
                i += 1;
                continue;
            }
            j += 1;
            while j < decl.len() && decl[j].is_ascii_whitespace() {
                j += 1;
            }
            let q = *decl.get(j)?;
            if q != b'"' && q != b'\'' {
                return None;
            }
            let rest = &decl[j + 1..];
            let close = rest.iter().position(|&b| b == b'"' || b == b'\'')?;
            return Some(rest[..close].to_vec());
        }
        i += 1;
    }
    None
}

fn replace_tag_colons(raw: &[u8]) -> (Vec<u8>, bool) {
    // (</?[A-Za-z_][\w.\-]*):+  ->  \1__
    let mut out = Vec::with_capacity(raw.len());
    let mut changed = false;
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'<' {
            let mut j = i + 1;
            if raw.get(j) == Some(&b'/') {
                j += 1;
            }
            if raw.get(j).is_some_and(|&c| c.is_ascii_alphabetic() || c == b'_') {
                let mut k = j + 1;
                while k < raw.len()
                    && (raw[k].is_ascii_alphanumeric() || raw[k] == b'_' || raw[k] == b'.' || raw[k] == b'-')
                {
                    k += 1;
                }
                if raw.get(k) == Some(&b':') {
                    let mut m = k;
                    while raw.get(m) == Some(&b':') {
                        m += 1;
                    }
                    out.extend_from_slice(&raw[i..k]);
                    out.extend_from_slice(b"__");
                    changed = true;
                    i = m;
                    continue;
                }
                out.extend_from_slice(&raw[i..k]);
                i = k;
                continue;
            }
        }
        out.push(raw[i]);
        i += 1;
    }
    (out, changed)
}

/// `_parse_xml`: refuse non-UTF-8 and document types, map `a:b` tags to `a__b`, parse bounded.
pub fn parse_xml(raw: &[u8], name: &str, budget: &mut usize) -> Result<Element> {
    let declared = utf8_declared(raw);
    let utf8_names: [&[u8]; 4] = [b"utf-8", b"utf8", b"us-ascii", b"ascii"];
    if raw.starts_with(b"\xff\xfe")
        || raw.starts_with(b"\xfe\xff")
        || raw[..raw.len().min(256)].contains(&0)
        || declared
            .is_some_and(|d| !utf8_names.contains(&String::from_utf8_lossy(&d).trim().to_ascii_lowercase().as_bytes()))
    {
        return Err(Error::invalid(format!("{name} is not UTF-8 XML, which Resolve always writes")));
    }
    if contains(raw, b"<!DOCTYPE") || contains(raw, b"<!ENTITY") {
        return Err(Error::invalid(format!("{name} declares a document type, which Resolve projects never do")));
    }
    let mut data = raw.to_vec();
    for _ in 0..8 {
        let (next, changed) = replace_tag_colons(&data);
        data = next;
        if !changed {
            break;
        }
    }
    let limits = Limits { max_depth: 512, max_elements: *budget, max_attributes: 256 };
    match xml::parse(&data, limits) {
        Ok(p) => {
            *budget -= p.elements;
            Ok(p.root)
        }
        Err(e) if e.0.contains("more than") && e.0.contains("elements") => Err(Error::invalid(format!(
            "The project has more elements than Splice reads ({}); it may be damaged.",
            lim("MAX_ELEMENTS", MAX_ELEMENTS)
        ))),
        Err(e) => Err(Error::invalid(format!(
            "{name} is not well-formed XML ({}).",
            e.0.trim_start_matches("not well-formed XML: ")
        ))),
    }
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

fn is_bin_member(name: &str) -> bool {
    // ^MediaPool/(.+/)?MpFolder\.xml$
    name.starts_with("MediaPool/")
        && (name == "MediaPool/MpFolder.xml"
            || (name.ends_with("/MpFolder.xml") && name.len() > "MediaPool/".len() + "/MpFolder.xml".len()))
}

fn is_seq_member(name: &str) -> bool {
    // (^|/)SeqContainer(\d*\.xml|/[^/]+\.xml)$
    let Some(pos) = name.rfind("SeqContainer") else { return false };
    let mut candidates = vec![pos];
    let mut search = &name[..pos];
    while let Some(p) = search.rfind("SeqContainer") {
        candidates.push(p);
        search = &name[..p];
    }
    candidates.into_iter().any(|p| {
        if p > 0 && name.as_bytes()[p - 1] != b'/' {
            return false;
        }
        let rest = &name[p + "SeqContainer".len()..];
        if let Some(r) = rest.strip_suffix(".xml") {
            if r.bytes().all(|b| b.is_ascii_digit()) {
                return true;
            }
            if let Some(inner) = r.strip_prefix('/') {
                return !inner.is_empty() && !inner.contains('/');
            }
        }
        false
    })
}

/// The refusal of a `.drp` larger than [`MAX_DRP_BYTES`] (or the `--limit` value), and that limit.
pub fn drp_limit() -> usize {
    lim("MAX_DRP_BYTES", MAX_DRP_BYTES)
}

/// The words a `.drp` over [`drp_limit`] is refused with.
pub fn drp_too_large() -> Error {
    Error::invalid(format!("The project file is larger than Splice opens ({} MB).", drp_limit() / (1024 * 1024)))
}

/// Read a `.drp` archive.
pub fn load_drp(data: &[u8]) -> Result<Source> {
    if data.is_empty() {
        return Err(Error::invalid("The file is empty."));
    }
    if data.len() > drp_limit() {
        return Err(drp_too_large());
    }
    if data.starts_with(SQLITE_MAGIC) {
        return Err(Error::invalid("This is a Resolve library database. Use File → Open from Resolve library."));
    }
    let members = match zip::members(data, lim("MAX_MEMBERS", MAX_MEMBERS)) {
        Ok(m) => m,
        Err(e) if e.0 == zip::TOO_MANY => return Err(Error::invalid("The project archive has too many members.")),
        Err(_) => return Err(Error::invalid("This is not a DaVinci Resolve project (.drp) file.")),
    };
    if !members.iter().any(|m| m.name == "project.xml") {
        return Err(Error::invalid("This archive has no project.xml, so it is not a Resolve project."));
    }
    let mut budget = lim("MAX_ELEMENTS", MAX_ELEMENTS);
    let mut xml_left = lim("MAX_XML_BYTES", MAX_XML_BYTES);
    let mut docs: BTreeMap<String, Element> = BTreeMap::new();
    let mut others = Vec::new();
    for m in &members {
        if m.is_dir() {
            continue;
        }
        let name = &m.name;
        if !(name == "project.xml" || is_bin_member(name) || is_seq_member(name)) {
            others.push(name.clone());
            continue;
        }
        if m.flags & 1 != 0 {
            return Err(Error::invalid("The project archive is encrypted."));
        }
        let limit = lim("MAX_MEMBER_BYTES", MAX_MEMBER_BYTES).min(xml_left);
        let raw = zip::read(data, m, limit)
            .map_err(|e| Error::invalid(format!("{name} cannot be read from the archive ({}).", e.0)))?;
        if raw.len() > limit {
            return Err(Error::invalid(
                "The project holds more XML than Splice reads; it may be damaged or not a Resolve project.",
            ));
        }
        xml_left -= raw.len();
        let root = parse_xml(&raw, name, &mut budget)?;
        docs.insert(name.clone(), root);
    }
    let project = match docs.get("project.xml") {
        Some(p) if p.tag == "SM_Project" => p.clone(),
        _ => return Err(Error::invalid("project.xml is not a Resolve project description.")),
    };
    let bins = docs.iter().filter(|(n, _)| is_bin_member(n)).map(|(_, r)| r.clone()).collect();
    let containers = docs
        .iter()
        .filter(|(n, r)| is_seq_member(n) && r.tag == "Sm2SequenceContainer")
        .map(|(_, r)| r.clone())
        .collect();
    Ok(Source { kind: "drp", project, bins, containers, sha256: sha_hex(data), members: others })
}

// ------------------------------------------------------------------------- library snapshot

fn sidecar(path: &Path) -> bool {
    ["-journal", "-wal"].iter().any(|s| {
        let mut p = path.as_os_str().to_owned();
        p.push(s);
        std::fs::symlink_metadata(PathBuf::from(p)).is_ok()
    })
}

fn file_name(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

fn mtime_ns(m: &std::fs::Metadata) -> i128 {
    m.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos() as i128)
        .unwrap_or(0)
}

/// Copy `path` into `folder` once it holds still; returns the copy and its SHA-256.
pub fn snapshot(path: &Path, folder: &Path, attempts: usize, pause: Duration) -> Result<(PathBuf, String)> {
    use std::io::{Read, Write};
    let meta = std::fs::metadata(path)
        .map_err(|e| Error::invalid(format!("Cannot read {}: {}.", file_name(path), io_text(&e))))?;
    if !meta.is_file() {
        return Err(Error::invalid(format!("{} is not a regular file.", file_name(path))));
    }
    for attempt in 0..attempts {
        if attempt > 0 {
            std::thread::sleep(pause);
        }
        if sidecar(path) {
            continue;
        }
        let before = std::fs::metadata(path)
            .map_err(|e| Error::invalid(format!("Cannot read {}: {}.", file_name(path), io_text(&e))))?;
        if before.len() > dbmax() {
            return Err(Error::invalid(format!(
                "This project database is larger than Splice opens ({} MB).",
                dbmax() / (1024 * 1024)
            )));
        }
        let copy = folder.join(format!("resolve-{}-{attempt}.db", std::process::id()));
        let mut digest = Sha256::new();
        let mut copied: u64 = 0;
        {
            let mut sink =
                std::fs::File::create(&copy).map_err(|e| Error::invalid(format!("Cannot copy the project: {e}")))?;
            let mut source = std::fs::File::open(path)
                .map_err(|e| Error::invalid(format!("Cannot read {}: {}.", file_name(path), io_text(&e))))?;
            let mut buf = vec![0u8; 1 << 20];
            loop {
                let n = source
                    .read(&mut buf)
                    .map_err(|e| Error::invalid(format!("Cannot read {}: {e}", file_name(path))))?;
                if n == 0 {
                    break;
                }
                copied += n as u64;
                if copied > dbmax() {
                    let _ = std::fs::remove_file(&copy);
                    return Err(Error::invalid("This project database grew past the size Splice opens."));
                }
                digest.update(&buf[..n]);
                sink.write_all(&buf[..n]).map_err(|e| Error::invalid(format!("Cannot copy the project: {e}")))?;
            }
        }
        let after = std::fs::metadata(path)
            .map_err(|e| Error::invalid(format!("Cannot read {}: {}.", file_name(path), io_text(&e))))?;
        let unchanged = before.len() == after.len() && mtime_ns(&before) == mtime_ns(&after);
        if unchanged && copied == after.len() && !sidecar(path) {
            return Ok((copy, digest.finalize().iter().map(|b| format!("{b:02x}")).collect()));
        }
        let _ = std::fs::remove_file(&copy);
    }
    Err(Error::invalid("Resolve is saving this project right now. Wait for the save to finish, then open it again."))
}

/// The SHA-256 of a file's bytes, as [`snapshot`] gives it.
pub fn file_sha256(path: &Path) -> std::io::Result<String> {
    let mut digest = Sha256::new();
    std::io::copy(&mut std::fs::File::open(path)?, &mut digest)?;
    Ok(digest.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

pub fn io_text(e: &std::io::Error) -> String {
    match e.kind() {
        std::io::ErrorKind::NotFound => "No such file or directory".into(),
        std::io::ErrorKind::PermissionDenied => "Permission denied".into(),
        _ => e.to_string(),
    }
}

/// The SQLite URI (`file:`, empty authority, no query) of a database file: absolute, with a
/// Windows verbatim prefix removed (`\\?\C:\` is `C:/`, `\\?\UNC\server\share\` and
/// `\\server\share\` are `//server/share/`), and every byte but unreserved characters, `/` and
/// a drive's `:` percent-encoded (so `?`, `#`, `%`, spaces and non-ASCII names survive).
pub fn file_uri(path: &Path) -> String {
    let abs = std::fs::canonicalize(path)
        .unwrap_or_else(|_| std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf()));
    #[cfg(unix)]
    let bytes = {
        use std::os::unix::ffi::OsStrExt;
        abs.as_os_str().as_bytes().to_vec()
    };
    #[cfg(not(unix))]
    let bytes = abs.to_string_lossy().into_owned().into_bytes();
    sqlite_uri(&bytes, cfg!(windows))
}

/// [`file_uri`] of a path's bytes; `windows` reads `\` as a separator and handles drives,
/// verbatim prefixes and UNC shares (elsewhere `\` is an ordinary file-name byte).
pub fn sqlite_uri(path: &[u8], windows: bool) -> String {
    let mut p: Vec<u8> = path.to_vec();
    if windows {
        for b in p.iter_mut() {
            if *b == b'\\' {
                *b = b'/';
            }
        }
        // Verbatim and device prefixes: //?/UNC/server/share, //?/C:/, //./C:/.
        let lower: Vec<u8> = p.iter().map(u8::to_ascii_lowercase).collect();
        if lower.starts_with(b"//?/unc/") || lower.starts_with(b"//./unc/") {
            p = [b"//".as_slice(), &p[8..]].concat();
        } else if lower.starts_with(b"//?/") || lower.starts_with(b"//./") {
            p = p[4..].to_vec();
        }
    }
    let mut out = String::from("file://");
    // The path after the (empty) authority starts with `/`: `/home/x`, `/C:/x`, `//server/share/x`.
    if !p.starts_with(b"/") {
        out.push('/');
    }
    let drive = windows && p.len() >= 2 && p[0].is_ascii_alphabetic() && p[1] == b':';
    for (i, &b) in p.iter().enumerate() {
        let keep = b.is_ascii_alphanumeric() || b"/-_.~".contains(&b) || (drive && i == 1);
        if keep {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// A read-only, immutable connection with a deadline (SQLite creates no journal, WAL or lock).
pub fn connect(path: &Path, deadline: Instant) -> Result<Connection> {
    let uri = format!("{}?mode=ro&immutable=1", file_uri(path));
    let mut conn = Connection::open_with_flags(
        uri,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| Error::invalid(format!("The project database cannot be opened ({e}).")))?;
    conn.set_limit(
        rusqlite::limits::Limit::SQLITE_LIMIT_LENGTH,
        super::limits::get("MAX_VALUE_BYTES", MAX_VALUE_BYTES as i64) as i32,
    )
    .map_err(|e| Error::invalid(format!("The project database cannot be read ({e}).")))?;
    conn.progress_handler(10_000, Some(move || Instant::now() > deadline))
        .map_err(|e| Error::invalid(format!("The project database cannot be read ({e}).")))?;
    conn.execute_batch("PRAGMA trusted_schema = OFF; PRAGMA query_only = ON;")
        .map_err(|e| Error::invalid(format!("The project database cannot be read ({e}).")))?;
    Ok(conn)
}

/// A column value as the reference holds it.
#[derive(Debug, Clone, PartialEq)]
pub enum Cell {
    /// NULL.
    Null,
    /// INTEGER.
    Int(i64),
    /// REAL.
    Real(f64),
    /// TEXT.
    Text(String),
    /// BLOB.
    Blob(Vec<u8>),
}

impl Cell {
    fn text(&self) -> Option<String> {
        match self {
            Cell::Null => None,
            Cell::Int(i) => Some(i.to_string()),
            Cell::Real(f) => Some(crate::py::repr_f64(*f)),
            Cell::Text(s) => Some(s.clone()),
            Cell::Blob(b) => Some(String::from_utf8_lossy(b).into_owned()),
        }
    }
}

/// `_key`: stripped text or `None`.
pub fn key(c: Option<&Cell>) -> Option<String> {
    let t = c?.text()?;
    let t = t.trim();
    if t.is_empty() { None } else { Some(t.to_string()) }
}

type Row = Vec<(String, Cell)>;

fn get<'a>(row: &'a Row, col: &str) -> Option<&'a Cell> {
    row.iter().find(|(k, _)| k == col).map(|(_, v)| v)
}

/// Bounded table reads.
pub struct Rows<'c> {
    conn: &'c Connection,
    rows_left: i64,
    bytes_left: i64,
    tables: HashSet<String>,
}

fn q(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn sql_err(e: rusqlite::Error) -> Error {
    Error::invalid(format!("The project database cannot be read ({e})."))
}

impl<'c> Rows<'c> {
    /// Start reading.
    pub fn new(conn: &'c Connection) -> Result<Rows<'c>> {
        let mut stmt = conn.prepare("SELECT name FROM sqlite_master WHERE type='table'").map_err(sql_err)?;
        let tables = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(sql_err)?
            .collect::<std::result::Result<_, _>>()
            .map_err(sql_err)?;
        Ok(Rows {
            conn,
            rows_left: super::limits::get("MAX_ROWS", MAX_ROWS),
            bytes_left: super::limits::get("MAX_LOAD_BYTES", MAX_LOAD_BYTES),
            tables,
        })
    }

    /// Every row of a table.
    pub fn read(&mut self, table: &str, required: bool) -> Result<Vec<Row>> {
        if !self.tables.contains(table) {
            if required {
                return Err(Error::invalid(format!(
                    "This database has no {table} table, so it is not a Resolve project."
                )));
            }
            return Ok(vec![]);
        }
        let count: i64 =
            self.conn.query_row(&format!("SELECT count(*) FROM {}", q(table)), [], |r| r.get(0)).map_err(sql_err)?;
        if count > self.rows_left {
            return Err(Error::invalid("The project has more rows than Splice reads; it may be damaged."));
        }
        let mut stmt = self.conn.prepare(&format!("SELECT * FROM {}", q(table))).map_err(sql_err)?;
        let columns: Vec<String> = stmt.column_names().map(|s| s.to_string()).collect();
        let mut rows = stmt.query([]).map_err(sql_err)?;
        let mut out = Vec::new();
        while let Some(r) = rows.next().map_err(sql_err)? {
            self.rows_left -= 1;
            let mut row = Vec::with_capacity(columns.len());
            for (i, c) in columns.iter().enumerate() {
                let cell = match r.get_ref(i).map_err(sql_err)? {
                    ValueRef::Null => Cell::Null,
                    ValueRef::Integer(v) => Cell::Int(v),
                    ValueRef::Real(v) => Cell::Real(v),
                    ValueRef::Text(t) => Cell::Text(String::from_utf8_lossy(t).into_owned()),
                    ValueRef::Blob(b) => Cell::Blob(b.to_vec()),
                };
                self.bytes_left -= match &cell {
                    Cell::Text(s) => s.len() as i64 + 16,
                    Cell::Blob(b) => b.len() as i64 + 16,
                    _ => 16,
                };
                row.push((c.clone(), cell));
            }
            if self.rows_left < 0 || self.bytes_left < 0 {
                return Err(Error::invalid("The project holds more data than Splice reads; it may be damaged."));
            }
            out.push(row);
        }
        Ok(out)
    }
}

fn is_tag(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && (b[0].is_ascii_alphabetic() || b[0] == b'_')
        && b[1..].iter().all(|&c| c.is_ascii_alphanumeric() || c == b'_' || c == b'.' || c == b'-')
}

/// A join table: owner -> property -> ordered children.
type Joins = HashMap<String, BTreeMap<String, Vec<(i64, String)>>>;

/// Called with a library snapshot and its SHA-256 once it has been read.
pub type Keep<'a> = &'a dyn Fn(&Path, &str);

/// Lays library rows out as the `.drp` trees.
pub struct Layout<'c> {
    rows: Rows<'c>,
    index: HashMap<String, Vec<(String, Row)>>,
    joins: HashMap<String, Joins>,
    placed: HashSet<(&'static str, String)>,
    elements: usize,
    /// What the expanded tree may still hold: a row that many rows refer to is copied into the tree
    /// once for each of them.
    tree_left: i64,
    work: Option<Work>,
    /// What grades and compositions may still hold.
    work_left: i64,
}

/// The grades and Fusion compositions of a library's clips and timelines, by the id of their table.
#[derive(Default)]
struct Work {
    /// A version table's version in use, and whether it corrects anything, with its body (`None`:
    /// over [`MAX_WORK_BYTES`]).
    grades: HashMap<String, (String, bool, Option<Vec<u8>>)>,
    /// A composition table's compositions and the one in use.
    compositions: HashMap<String, (i64, Option<Vec<u8>>)>,
}

impl Work {
    /// Reads them. A table that cannot be read has none: its clips say so, and the project opens.
    fn read(rows: &Rows) -> Work {
        let mut out = Work::default();
        if rows.tables.contains("ListMgt::LmVersionTable") && rows.tables.contains("ListMgt::LmVersion") {
            let _ = out.read_grades(rows.conn);
        }
        if rows.tables.contains("Sm2TiCompositionTable") {
            let _ = out.read_compositions(rows.conn);
        }
        out
    }

    fn read_grades(&mut self, conn: &Connection) -> rusqlite::Result<()> {
        // (The length of a value is read without the value.)
        let mut stmt = conn.prepare(
            "SELECT t.\"ListMgt::LmVersionTable_id\", t.\"pActive\", v.\"HasCorrection\", \
             CASE WHEN v.\"HasCorrection\" AND length(v.\"Body\") <= ?1 THEN v.\"Body\" END \
             FROM \"ListMgt::LmVersionTable\" t JOIN \"ListMgt::LmVersion\" v \
             ON v.\"ListMgt::LmVersion_id\" = t.\"pActive\" LIMIT ?2",
        )?;
        let mut rows = stmt.query([MAX_WORK_BYTES, MAX_ROWS])?;
        let mut left = MAX_ALL_WORK_BYTES;
        while let Some(r) = rows.next()? {
            let (Some(table), Some(version)) = (text_at(r, 0), text_at(r, 1)) else { continue };
            let corrects = matches!(r.get_ref(2)?, ValueRef::Integer(n) if n != 0);
            let body = blob_at(r, 3, &mut left);
            self.grades.insert(table, (version, corrects, body));
        }
        Ok(())
    }

    fn read_compositions(&mut self, conn: &Connection) -> rusqlite::Result<()> {
        let mut stmt = conn.prepare(
            "SELECT \"Sm2TiCompositionTable_id\", \"ActiveCompositionIdx\", \
             CASE WHEN coalesce(length(\"CompositionBA\"), 0) <= ?1 THEN coalesce(\"CompositionBA\", x'') END \
             FROM \"Sm2TiCompositionTable\" LIMIT ?2",
        )?;
        let mut rows = stmt.query([MAX_WORK_BYTES, MAX_ROWS])?;
        let mut left = MAX_ALL_WORK_BYTES;
        while let Some(r) = rows.next()? {
            let Some(table) = text_at(r, 0) else { continue };
            let active = if let ValueRef::Integer(n) = r.get_ref(1)? { n } else { 0 };
            let data = blob_at(r, 2, &mut left);
            self.compositions.insert(table, (active, data));
        }
        Ok(())
    }
}

fn text_at(r: &rusqlite::Row, i: usize) -> Option<String> {
    let t = r.get_ref(i).ok()?.as_str().ok()?.trim();
    (!t.is_empty()).then(|| t.to_string())
}

fn blob_at(r: &rusqlite::Row, i: usize, left: &mut i64) -> Option<Vec<u8>> {
    let b = r.get_ref(i).ok()?.as_blob().ok()?;
    *left -= b.len() as i64;
    (*left >= 0).then(|| b.to_vec())
}

impl<'c> Layout<'c> {
    /// Over a connection's rows.
    pub fn new(rows: Rows<'c>) -> Layout<'c> {
        Layout {
            rows,
            index: HashMap::new(),
            joins: HashMap::new(),
            placed: HashSet::new(),
            elements: 0,
            tree_left: super::limits::get("MAX_LOAD_BYTES", MAX_LOAD_BYTES),
            work: None,
            work_left: MAX_ALL_WORK_BYTES,
        }
    }

    /// Puts the grade and the Fusion composition a clip or a timeline names under it, as a `.drp`
    /// holds them. One that cannot be had is there without its data.
    fn hold_work(&mut self, node: &mut Element) {
        let work = self.work.get_or_insert_with(|| Work::read(&self.rows));
        let mut hold = |data: &Option<Vec<u8>>, tag: &str| {
            let b = data.as_ref().filter(|b| b.len() as i64 <= self.work_left)?;
            self.work_left -= b.len() as i64;
            let mut e = Element::new(tag);
            e.raw = Some(b.clone());
            Some(e)
        };
        if let Some(column) = node.find_mut("pLmVerTable")
            && let Some(id) = column.text.as_deref().map(|t| t.trim().to_string())
            && let Some((active, corrects, body)) = work.grades.get(&id)
        {
            let mut version = Element::new("ListMgt__LmVersion");
            version.set("DbId", active);
            version.children.push(Element::leaf("HasCorrection", if *corrects { "true" } else { "false" }));
            version.children.extend(hold(body, "Body"));
            let mut element = Element::new("Element");
            element.children.push(version);
            let mut locals = Element::new("Locals");
            locals.children.push(element);
            let mut table = Element::new("ListMgt__LmVersionTable");
            table.set("DbId", &id);
            table.children.push(Element::leaf("pActive", active));
            table.children.push(locals);
            column.children.push(table);
        }
        if let Some(column) = node.find_mut("CompositionTable")
            && let Some(id) = column.text.as_deref().map(|t| t.trim().to_string())
            && let Some((active, data)) = work.compositions.get(&id)
        {
            let mut table = Element::new("Sm2TiCompositionTable");
            table.set("DbId", &id);
            table.children.push(Element::leaf("ActiveCompositionIdx", &active.to_string()));
            table.children.extend(hold(data, "CompositionBA"));
            column.children.push(table);
        }
    }

    fn table(&mut self, name: &str, required: bool) -> Result<&Vec<(String, Row)>> {
        if !self.index.contains_key(name) {
            let mut out: Vec<(String, Row)> = Vec::new();
            let mut seen = HashSet::new();
            for row in self.rows.read(name, required)? {
                if let Some(id) = key(get(&row, &format!("{name}_id")))
                    && seen.insert(id.clone())
                {
                    out.push((id, row));
                }
            }
            self.index.insert(name.to_string(), out);
        }
        Ok(&self.index[name])
    }

    fn has(&mut self, table: &str, id: &str) -> Result<bool> {
        Ok(self.table(table, false)?.iter().any(|(k, _)| k == id))
    }

    fn row(&mut self, table: &str, id: &str) -> Result<Row> {
        self.table(table, true)?
            .iter()
            .find(|(k, _)| k == id)
            .map(|(_, r)| r.clone())
            .ok_or_else(|| Error::invalid("missing row"))
    }

    fn ids(&mut self, table: &str, required: bool) -> Result<Vec<String>> {
        Ok(self.table(table, required)?.iter().map(|(k, _)| k.clone()).collect())
    }

    fn vector(&mut self, join: &str, owner: &str, prop: &str) -> Result<Vec<String>> {
        if !self.joins.contains_key(join) {
            let mut out: Joins = HashMap::new();
            for row in self.rows.read(join, false)? {
                let (Some(o), Some(c)) = (key(get(&row, "DbOwner")), key(get(&row, "DbAssociate"))) else { continue };
                let index = match get(&row, "DbIndex") {
                    Some(Cell::Int(i)) => *i,
                    _ => 1 << 62,
                };
                out.entry(o)
                    .or_default()
                    .entry(key(get(&row, "DbPropertyName")).unwrap_or_default())
                    .or_default()
                    .push((index, c));
            }
            for props in out.values_mut() {
                for children in props.values_mut() {
                    children.sort();
                }
            }
            self.joins.insert(join.to_string(), out);
        }
        Ok(self.joins[join]
            .get(owner)
            .and_then(|p| p.get(prop))
            .map(|v| v.iter().map(|(_, c)| c.clone()).collect())
            .unwrap_or_default())
    }

    fn element(&mut self, table: &str, rid: &str, tag: Option<&str>, nested: &[&str]) -> Result<Element> {
        let row = self.row(table, rid)?;
        let mut tag = tag.map(str::to_string).or_else(|| key(get(&row, "DbType"))).unwrap_or_else(|| table.to_string());
        if !is_tag(&tag) {
            tag = table.to_string();
        }
        self.elements += 1;
        if self.elements > lim("MAX_ELEMENTS", MAX_ELEMENTS) / 8 {
            return Err(Error::invalid("The project has more objects than Splice reads; it may be damaged."));
        }
        let mut node = Element::new(&tag.replace("::", "__"));
        node.set("DbId", rid);
        let id_col = format!("{table}_id");
        for (column, value) in &row {
            if column == "DbType"
                || column == "DbSavedTime"
                || *column == id_col
                || nested.contains(&column.as_str())
                || !is_tag(column)
            {
                continue;
            }
            let mut child = Element::new(column);
            match value {
                Cell::Blob(b) => child.raw = Some(b.clone()),
                Cell::Null => {}
                other => child.text = other.text(),
            }
            self.tree_left -=
                child.raw.as_ref().map_or(0, Vec::len) as i64 + child.text.as_ref().map_or(0, String::len) as i64 + 16;
            if self.tree_left < 0 {
                return Err(Error::invalid(
                    "The project refers to the same data so often that Splice would hold more of it than it reads; it may be damaged.",
                ));
            }
            node.children.push(child);
        }
        Ok(node)
    }

    /// `SM_Project`.
    pub fn project(&mut self) -> Result<Element> {
        let ids = self.ids("SM_Project", true)?;
        if ids.len() != 1 {
            return Err(Error::invalid("The database does not hold exactly one Resolve project."));
        }
        let pid = ids[0].clone();
        let mut root = self.element("SM_Project", &pid, Some("SM_Project"), &["CommonConfig", "LockableBlobMap"])?;
        let mut handles = Element::new("TimelineHandleVec");
        for child in self.vector("SM_Project_Sm2Timeline", &pid, "TimelineHandleVec")? {
            handles.children.push(Element::leaf("Element", &child));
        }
        root.children.push(handles);
        let config = key(get(&self.row("SM_Project", &pid)?, "CommonConfig"));
        if let Some(config) = config
            && self.has("SM_Config", &config)?
        {
            let mut holder = Element::new("CommonConfig");
            holder.children.push(self.element("SM_Config", &config, Some("SM_Config"), &[])?);
            root.children.push(holder);
        }
        let mut holder = Element::new("LockableBlobMap");
        for bid in self.ids("BtLockableBlob", false)? {
            let mut e = Element::new("Element");
            e.children.push(self.element("BtLockableBlob", &bid, None, &[])?);
            holder.children.push(e);
        }
        root.children.push(holder);
        Ok(root)
    }

    fn info(&mut self, parent: &mut Element, column: &str, info_id: &str) -> Result<()> {
        for table in ["BtVideoInfo", "BtAudioInfo"] {
            if self.has(table, info_id)? {
                let mut holder = Element::new(column);
                holder.children.push(self.element(table, info_id, Some(table), &[])?);
                parent.children.push(holder);
                return Ok(());
            }
        }
        Ok(())
    }

    fn sequence(&mut self, parent: &mut Element, seq_id: Option<String>) -> Result<()> {
        if let Some(seq_id) = seq_id
            && self.has("Sm2Sequence", &seq_id)?
        {
            let mut holder = Element::new("Sequence");
            let mut sequence = self.element("Sm2Sequence", &seq_id, Some("Sm2Sequence"), &[])?;
            self.hold_work(&mut sequence);
            holder.children.push(sequence);
            parent.children.push(holder);
        }
        Ok(())
    }

    fn media(&mut self, mid: &str) -> Result<Element> {
        let row = self.row("Sm2MpMedia", mid)?;
        let nested =
            ["Video", "Left", "Right", "LeftEye", "RightEye", "Sequence", "TimelineSharedHandle", "EmbeddedAudio"];
        let mut node = self.element("Sm2MpMedia", mid, None, &nested)?;
        for column in ["Video", "Left", "Right", "LeftEye", "RightEye"] {
            if let Some(info) = key(get(&row, column)) {
                self.info(&mut node, column, &info)?;
            }
        }
        let audio = self.vector("BtAudioInfo_Sm2MpMedia", mid, "EmbeddedAudioVec")?;
        if !audio.is_empty() {
            let mut vec = Element::new("EmbeddedAudioVec");
            for aid in audio {
                if self.has("BtAudioInfo", &aid)? {
                    let mut e = Element::new("Element");
                    e.children.push(self.element("BtAudioInfo", &aid, Some("BtAudioInfo"), &[])?);
                    vec.children.push(e);
                }
            }
            node.children.push(vec);
        }
        self.sequence(&mut node, key(get(&row, "Sequence")))?;
        if let Some(tl) = key(get(&row, "TimelineSharedHandle"))
            && self.has("Sm2Timeline", &tl)?
        {
            let mut handle = Element::new("TimelineSharedHandle");
            let mut timeline = self.element("Sm2Timeline", &tl, Some("Sm2Timeline"), &["Sequence"])?;
            let seq = key(get(&self.row("Sm2Timeline", &tl)?, "Sequence"));
            self.sequence(&mut timeline, seq)?;
            handle.children.push(timeline);
            node.children.push(handle);
        }
        Ok(node)
    }

    /// The media pool folders.
    pub fn bins(&mut self) -> Result<Vec<Element>> {
        let mut out = Vec::new();
        for fid in self.ids("Sm2MpFolder", true)? {
            let mut folder = self.element("Sm2MpFolder", &fid, Some("Sm2MpFolder"), &[])?;
            let mut vec = Element::new("MediaVec");
            for mid in self.vector("Sm2MpFolder_Sm2MpMedia", &fid, "MediaVec")? {
                if self.has("Sm2MpMedia", &mid)? && !self.placed.contains(&("media", mid.clone())) {
                    self.placed.insert(("media", mid.clone()));
                    let mut e = Element::new("Element");
                    e.children.push(self.media(&mid)?);
                    vec.children.push(e);
                }
            }
            folder.children.push(vec);
            out.push(folder);
        }
        Ok(out)
    }

    /// The timelines' sequence containers.
    pub fn containers(&mut self) -> Result<Vec<Element>> {
        let mut out = Vec::new();
        for cid in self.ids("Sm2SequenceContainer", true)? {
            let mut root = self.element("Sm2SequenceContainer", &cid, Some("Sm2SequenceContainer"), &[])?;
            for prop in ["VideoTrackVec", "AudioTrackVec", "SubtitleTrackVec"] {
                let mut vec = Element::new(prop);
                for tid in self.vector("Sm2SequenceContainer_Sm2TiTrack", &cid, prop)? {
                    if !self.has("Sm2TiTrack", &tid)? || self.placed.contains(&("track", tid.clone())) {
                        continue;
                    }
                    self.placed.insert(("track", tid.clone()));
                    let mut track = self.element("Sm2TiTrack", &tid, Some("Sm2TiTrack"), &["Items"])?;
                    let mut items = Element::new("Items");
                    for iid in self.vector("Sm2TiItem_Sm2TiTrack", &tid, "Items")? {
                        if self.has("Sm2TiItem", &iid)? && !self.placed.contains(&("item", iid.clone())) {
                            self.placed.insert(("item", iid.clone()));
                            let mut e = Element::new("Element");
                            let mut item = self.element("Sm2TiItem", &iid, None, &[])?;
                            self.hold_work(&mut item);
                            e.children.push(item);
                            items.children.push(e);
                        }
                    }
                    track.children.push(items);
                    let mut e = Element::new("Element");
                    e.children.push(track);
                    vec.children.push(e);
                }
                root.children.push(vec);
            }
            out.push(root);
        }
        Ok(out)
    }
}

/// A private scratch folder for snapshots, removed when dropped.
pub struct Scratch(pub PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn scratch_dir(parent: Option<&Path>) -> Result<Scratch> {
    let base = parent.map(Path::to_path_buf).unwrap_or_else(std::env::temp_dir);
    for n in 0..1000u32 {
        let nanos =
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.subsec_nanos()).unwrap_or(0);
        let p = base.join(format!("splice-resolve-{}-{nanos:x}-{n}", std::process::id()));
        if std::fs::create_dir(&p).is_ok() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o700));
            }
            return Ok(Scratch(p));
        }
    }
    Err(Error::invalid("Cannot make a scratch folder for the project snapshot."))
}

/// Read a library `Project.db` (or its folder) through a private snapshot.
pub fn load_library(path: &Path, scratch: Option<&Path>, keep: Option<Keep>) -> Result<Source> {
    let path = if path.is_dir() { path.join("Project.db") } else { path.to_path_buf() };
    let folder = scratch_dir(scratch)?;
    let (copy, digest) = snapshot(&path, &folder.0, 6, Duration::from_millis(500))?;
    // The header only (the snapshot may be hundreds of megabytes).
    let head = {
        use std::io::Read;
        let mut head = [0u8; 16];
        std::fs::File::open(&copy).and_then(|mut f| f.read_exact(&mut head)).map(|()| head.to_vec()).unwrap_or_default()
    };
    if head != SQLITE_MAGIC {
        return Err(Error::invalid(format!("{} is not a Resolve project database.", file_name(&path))));
    }
    let source = {
        let conn = connect(&copy, Instant::now() + Duration::from_secs(MAX_READ_SECONDS))?;
        let check: String = conn.query_row("PRAGMA quick_check(1)", [], |r| r.get(0)).map_err(sql_err)?;
        if check != "ok" {
            return Err(Error::invalid("The project database is damaged (SQLite integrity check failed)."));
        }
        let mut layout = Layout::new(Rows::new(&conn)?);
        let project = layout.project()?;
        let bins = layout.bins()?;
        let containers = layout.containers()?;
        Source { kind: "library", project, bins, containers, sha256: digest.clone(), members: vec![] }
    };
    if let Some(keep) = keep {
        keep(&copy, &digest);
    }
    Ok(source)
}

// ------------------------------------------------------------------------- listing

/// Most projects listed.
pub const MAX_LISTED: usize = 500;
/// Most directory entries scanned.
pub const MAX_SCANNED: usize = 20_000;

/// `Project.db` files under a library folder, and whether the scan was cut short.
pub fn project_files(root: &Path) -> (Vec<PathBuf>, bool) {
    let mut found = Vec::new();
    let mut scanned = 0usize;
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    while let Some((folder, depth)) = stack.pop() {
        let Ok(read) = std::fs::read_dir(&folder) else { continue };
        let mut entries: Vec<_> = read.filter_map(|e| e.ok()).collect();
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            scanned += 1;
            if scanned > lim("MAX_SCANNED", MAX_SCANNED) || found.len() >= lim("MAX_LISTED", MAX_LISTED) {
                return (found, true);
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            let path = entry.path();
            let Ok(link_meta) = std::fs::symlink_metadata(&path) else { continue };
            if name == "Project.db" && std::fs::metadata(&path).map(|m| m.is_file()).unwrap_or(false) {
                found.push(path);
            } else if link_meta.is_dir() && depth < 8 && !name.starts_with('.') {
                stack.push((path, depth + 1));
            }
        }
    }
    (found, false)
}

/// `list_library`: each project's name, save time and timeline count, read in place.
pub fn list_library(root: &Path) -> Result<(Vec<serde_json::Value>, bool)> {
    if !root.is_dir() {
        return Err(Error::invalid("Choose the library folder (the folder that holds “Resolve Projects”)."));
    }
    let (mut files, truncated) = project_files(root);
    if files.is_empty() {
        return Err(Error::invalid(
            "No Resolve projects were found in this folder. Choose the library folder that holds “Resolve Projects”.",
        ));
    }
    files.sort();
    let deadline = Instant::now()
        .checked_add(Duration::from_secs(super::limits::get("MAX_LIST_SECONDS", 60).max(0) as u64))
        .unwrap_or_else(Instant::now);
    let expired = super::limits::get("MAX_LIST_SECONDS", 60) < 0;
    Ok((files.iter().map(|p| list_entry(p, deadline, expired)).collect(), truncated))
}

fn list_entry(path: &Path, deadline: Instant, expired: bool) -> serde_json::Value {
    use serde_json::{Value, json};
    let folder =
        path.parent().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let mut entry = json!({"path": path.to_string_lossy(), "folder": folder, "name": folder, "saved": null, "timelines": null, "error": null});
    let result: Result<()> = (|| {
        let info = std::fs::metadata(path)
            .map_err(|e| Error::invalid(format!("[Errno] {}: '{}'", io_text(&e), path.display())))?;
        entry["saved"] = crate::py::num(
            info.modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs_f64())
                .unwrap_or(0.0),
        );
        if !info.is_file() {
            entry["error"] = Value::from("Not a regular file");
        } else if info.len() > dbmax() {
            entry["error"] = Value::from(format!("Larger than Splice opens ({} MB)", dbmax() / (1024 * 1024)));
        } else if sidecar(path) {
            entry["error"] = Value::from("Resolve is saving this project");
        } else if expired || Instant::now() > deadline {
            entry["error"] = Value::from("Not read: the library took too long to list");
        } else {
            use std::io::Read;
            let mut head = [0u8; 16];
            let n = std::fs::File::open(path).and_then(|mut f| f.read(&mut head)).unwrap_or(0);
            if n < 16 || &head != SQLITE_MAGIC {
                entry["error"] = Value::from("Not a Resolve project database");
                return Ok(());
            }
            let conn = connect(path, deadline.min(Instant::now() + Duration::from_secs(5)))?;
            let row: Option<(Option<String>, rusqlite::types::Value)> = conn
                .query_row("SELECT ProjectName, LastModTimeInSecs FROM SM_Project LIMIT 2", [], |r| {
                    Ok((r.get::<_, Option<String>>(0).ok().flatten(), r.get::<_, rusqlite::types::Value>(1)?))
                })
                .map(Some)
                .or_else(|e| if matches!(e, rusqlite::Error::QueryReturnedNoRows) { Ok(None) } else { Err(e) })
                .map_err(|e| Error::invalid(e.to_string()))?;
            if let Some((name, saved)) = row {
                let n = name.map(|n| n.trim().to_string()).filter(|n| !n.is_empty()).unwrap_or(folder.clone());
                entry["name"] = Value::from(n.chars().take(256).collect::<String>());
                if let rusqlite::types::Value::Integer(s) = saved
                    && s > 0
                {
                    entry["saved"] = Value::from(s);
                }
            }
            let count: i64 = conn
                .query_row(
                    "SELECT count(*) FROM SM_Project_Sm2Timeline WHERE DbPropertyName='TimelineHandleVec'",
                    [],
                    |r| r.get(0),
                )
                .map_err(|e| Error::invalid(e.to_string()))?;
            entry["timelines"] = Value::from(count);
        }
        Ok(())
    })();
    if let Err(e) = result {
        entry["error"] = Value::from(format!(
            "Cannot read this project ({})",
            e.message.trim_start_matches("The project database cannot be opened (").trim_end_matches(").")
        ));
    }
    entry
}

#[cfg(test)]
mod tests {
    use super::sqlite_uri;

    #[test]
    fn uris_for_windows_drives_unc_shares_and_verbatim_paths() {
        let cases: [(&str, &str); 7] = [
            (r"C:\Resolve Projects\Project.db", "file:///C:/Resolve%20Projects/Project.db"),
            (r"\\?\C:\Resolve Projects\Project.db", "file:///C:/Resolve%20Projects/Project.db"),
            (r"\\?\UNC\nas\media\Resolve Projects\Project.db", "file:////nas/media/Resolve%20Projects/Project.db"),
            (r"\\nas\media\Project.db", "file:////nas/media/Project.db"),
            (r"\\.\D:\x.db", "file:///D:/x.db"),
            (r"C:\a#b\100% c\Project.db", "file:///C:/a%23b/100%25%20c/Project.db"),
            ("C:\\Pr\u{f6}jekte\\\u{5f71}\\Project.db", "file:///C:/Pr%C3%B6jekte/%E5%BD%B1/Project.db"),
        ];
        for (path, uri) in cases {
            assert_eq!(sqlite_uri(path.as_bytes(), true), uri, "{path}");
        }
    }

    #[test]
    fn uris_for_posix_paths() {
        assert_eq!(sqlite_uri(b"/srv/Resolve Projects/Project.db", false), "file:///srv/Resolve%20Projects/Project.db");
        assert_eq!(sqlite_uri(b"/a?b/c#d/100%/x.db", false), "file:///a%3Fb/c%23d/100%25/x.db");
        assert_eq!(sqlite_uri("/m\u{e9}dia/\u{5f71}.db".as_bytes(), false), "file:///m%C3%A9dia/%E5%BD%B1.db");
        // A backslash and a colon are ordinary name bytes outside Windows.
        assert_eq!(sqlite_uri(b"/x\\y:z.db", false), "file:///x%5Cy%3Az.db");
        // Not UTF-8: the bytes as they are.
        assert_eq!(sqlite_uri(b"/x/\xff.db", false), "file:///x/%FF.db");
    }
}
