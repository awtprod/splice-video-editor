//! Camera RAW formats other than CinemaDNG, as the reference handles them today
//! (`raw_decode.py`): detected by extension and container, decoded by the vendor's own program
//! in a separate process — REDline, ARRI Reference Tool's `art-cmd`, LibRaw's `dcraw_emu`, or
//! any bridge speaking the Splice RAW decoder contract — never by vendor code linked into
//! Splice. Discovery (saved path, environment, `PATH`, the vendors' install folders),
//! validation, arguments, capabilities and messages are the reference's.
//!
//! The contract (any program not named like a vendor tool):
//!
//! ```text
//! DECODER --input FILE --pix-fmt rgb48le --width W --height H --start-frame N --frames N
//!         --decode-using camera|clip --iso ISO --exposure EV --kelvin K --tint T
//!         --colorspace NAME --gamma NAME --highlight-recovery 0|1
//!         --quality full|half|quarter|eighth --output -
//! ```
//!
//! writing exactly `--frames` frames of W × H 16-bit little-endian RGB to standard output.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::bridge::{self, Bridge, wire::UPDATE_SPLICE};
use crate::settings::{RawFormat, RawSettings};
use crate::{Error, Result};

pub const RAW_EXTENSIONS: [&str; 14] =
    [".dng", ".braw", ".r3d", ".ari", ".arx", ".crm", ".nev", ".cr3", ".cr2", ".nef", ".arw", ".raf", ".orf", ".rw2"];
pub const STILL_RAW_EXTENSIONS: [&str; 7] = [".cr3", ".cr2", ".nef", ".arw", ".raf", ".orf", ".rw2"];
pub const PRORES_RAW_TAGS: [&str; 2] = ["aprn", "aprh"];
pub const BRAW_CODEC_TAGS: [&str; 9] = ["brhq", "brq0", "brq1", "brq2", "brq3", "brq4", "brq5", "br51", "braw"];
pub const XOCN_MARKERS: [&str; 5] = ["x-ocn", "xocn", "sony raw", "f65raw", "f55raw"];
pub const ARRI_MXF_MARKERS: [&str; 3] = ["arriraw", "arri raw", "arri_raw"];

/// One decoder backend (`RAW_BACKEND_SPECS`).
pub struct Backend {
    pub id: &'static str,
    pub label: &'static str,
    pub configurable: bool,
    pub env_var: Option<&'static str>,
    pub cli_names: &'static [&'static str],
    pub standard_paths: &'static [&'static str],
    pub install_hint: &'static str,
}

pub const BACKENDS: [Backend; 9] = [
    Backend {
        id: "prores_raw",
        label: "Apple ProRes RAW",
        configurable: false,
        env_var: None,
        cli_names: &[],
        standard_paths: &[],
        install_hint: "Built in: FFmpeg 8 or later decodes it (prores_raw).",
    },
    Backend {
        id: "cinemadng",
        label: "CinemaDNG",
        configurable: false,
        env_var: None,
        cli_names: &[],
        standard_paths: &[],
        install_hint: "Built in: uncompressed 8-16-bit Bayer frames and sequences with a sidecar WAV; lossless-JPEG DNG through FFmpeg.",
    },
    Backend {
        id: "libraw",
        label: "LibRaw / dcraw_emu (Compressed DNG & Still RAW)",
        configurable: true,
        env_var: Some("SPLICE_LIBRAW"),
        cli_names: &["dcraw_emu"],
        standard_paths: &[
            "/usr/bin/dcraw_emu",
            "/usr/local/bin/dcraw_emu",
            "/opt/homebrew/bin/dcraw_emu",
            "/usr/lib/x86_64-linux-gnu/libraw.so",
            "/usr/lib/libraw.so",
            "/opt/homebrew/lib/libraw.dylib",
        ],
        install_hint: "Install LibRaw's dcraw_emu (apt install libraw-bin, brew install libraw) and set its path here.",
    },
    Backend {
        id: "canon_crm",
        label: "Canon Cinema RAW Light",
        configurable: true,
        env_var: Some("SPLICE_CRM_CMD"),
        cli_names: &["crm-decode", "canon-raw-cli"],
        standard_paths: &[],
        install_hint: "Canon publishes Cinema RAW Development as a desktop app, not a command-line decoder. Export the clip from it as ProRes or DNxHR and import that, or point Splice at a command-line bridge that speaks the Splice RAW decoder contract.",
    },
    Backend {
        id: "braw",
        label: "Blackmagic RAW (BRAW)",
        configurable: true,
        env_var: Some("SPLICE_BRAW_SDK"),
        cli_names: &["braw-decode"],
        standard_paths: &[],
        // (The library Splice's own bridge loads: `bridge::known_libraries`.)
        install_hint: "Install Blackmagic RAW, free from blackmagicdesign.com/support, or DaVinci Resolve: Splice finds its library by itself.",
    },
    Backend {
        id: "r3d",
        label: "RED RAW (R3D)",
        configurable: true,
        env_var: Some("SPLICE_REDLINE"),
        cli_names: &["REDline", "redline"],
        standard_paths: &[
            "/usr/local/bin/REDline",
            "/opt/red/bin/REDline",
            "/Applications/REDCINE-X PRO/REDCINE-X PRO.app/Contents/MacOS/REDline",
            r"C:\Program Files\REDCINE-X PRO 64-bit\REDline.exe",
        ],
        install_hint: "Install the free REDCINE-X PRO (red.com), which includes the REDline command-line tool, and set REDline's path here.",
    },
    Backend {
        id: "arriraw",
        label: "ARRIRAW / HDE",
        configurable: true,
        env_var: Some("SPLICE_ARRI_CMD"),
        cli_names: &["art-cmd", "arri-raw-decode"],
        standard_paths: &[
            "/usr/local/bin/art-cmd",
            "/opt/arri/bin/art-cmd",
            "/Applications/ARRI Reference Tool.app/Contents/MacOS/art-cmd",
            r"C:\Program Files\ARRI\ARRI Reference Tool\art-cmd.exe",
        ],
        install_hint: "Install the free ARRI Reference Tool (arri.com), which includes art-cmd, and set art-cmd's path here.",
    },
    Backend {
        id: "nraw",
        label: "Nikon N-RAW",
        configurable: true,
        env_var: Some("SPLICE_NRAW_CMD"),
        cli_names: &["nraw-decode", "ticoraw-decode"],
        standard_paths: &[],
        install_hint: "Nikon publishes no command-line N-RAW decoder: convert the clip to ProRes or DNxHR with software that reads it and import that, or set a bridge that speaks the Splice RAW decoder contract.",
    },
    Backend {
        id: "xocn",
        label: "Sony X-OCN",
        configurable: true,
        env_var: Some("SPLICE_XOCN_CMD"),
        cli_names: &["xocn-decode", "sony-raw-cli"],
        standard_paths: &[],
        install_hint: "Sony RAW Viewer is a desktop app: export the clip from it as ProRes or DNxHR and import that, or set a command-line bridge that speaks the Splice RAW decoder contract.",
    },
];

pub fn backend(id: &str) -> Option<&'static Backend> {
    BACKENDS.iter().find(|b| b.id == id)
}

/// The backend that decodes a format (still RAW goes to LibRaw).
pub fn backend_for(format: RawFormat) -> &'static Backend {
    let id = if format == RawFormat::StillRaw { "libraw" } else { format.id() };
    backend(id).unwrap_or(&BACKENDS[1])
}

/// The reference's `FORMAT_LABELS` (messages).
pub fn format_label(format: RawFormat) -> &'static str {
    match format {
        RawFormat::ProresRaw => "Apple ProRes RAW",
        RawFormat::Cinemadng => "CinemaDNG",
        RawFormat::StillRaw => "Camera RAW Still",
        RawFormat::CanonCrm => "Canon Cinema RAW Light",
        RawFormat::Braw => "Blackmagic RAW",
        RawFormat::R3d => "REDCODE RAW",
        RawFormat::Arriraw => "ARRIRAW",
        RawFormat::Nraw => "Nikon N-RAW",
        RawFormat::Xocn => "Sony X-OCN",
    }
}

/// "… no decoder for its picture is installed …" (`_missing_decoder_message`).
pub fn missing_decoder_message(format: RawFormat, name: &str) -> String {
    no_decoder(format_label(format), backend_for(format).install_hint, name)
}

/// The same message for a decoder chosen by backend rather than format (compressed DNG goes to
/// LibRaw with the label "Camera RAW", as the reference's `_missing_decoder_message('libraw', …)`).
pub fn missing_decoder_message_for(label: &str, backend_id: &str, name: &str) -> String {
    no_decoder(label, backend(backend_id).map_or("Install the vendor SDK or CLI.", |b| b.install_hint), name)
}

fn no_decoder(label: &str, hint: &str, name: &str) -> String {
    format!(
        "{name} is {label} (camera RAW). Its metadata and sound were imported, but no decoder for its picture is installed. {}. File > RAW Decoders… shows what was found and takes a path of your own.",
        hint.trim_end_matches('.')
    )
}

fn ext_of(path: &Path) -> String {
    path.extension().map(|e| format!(".{}", e.to_string_lossy().to_lowercase())).unwrap_or_default()
}

pub fn is_raw_extension(path: &Path) -> bool {
    RAW_EXTENSIONS.contains(&ext_of(path).as_str())
}

/// The format of a RAW file by its extension, or (`.mov`) its QuickTime video sample entry.
/// `.mxf` needs the stream's codec, which [`mxf_format`] reads from what FFmpeg reports.
pub fn detect(path: &Path) -> Option<RawFormat> {
    Some(match ext_of(path).as_str() {
        ".dng" => RawFormat::Cinemadng,
        ".braw" => RawFormat::Braw,
        ".r3d" => RawFormat::R3d,
        ".ari" | ".arx" => RawFormat::Arriraw,
        ".crm" => RawFormat::CanonCrm,
        ".nev" => RawFormat::Nraw,
        e if STILL_RAW_EXTENSIONS.contains(&e) => RawFormat::StillRaw,
        ".mov" => {
            let tag = quicktime_video_tag(path)?;
            if PRORES_RAW_TAGS.contains(&tag.as_str()) {
                RawFormat::ProresRaw
            } else if BRAW_CODEC_TAGS.contains(&tag.as_str()) {
                RawFormat::Braw
            } else {
                return None;
            }
        }
        _ => return None,
    })
}

/// An MXF video stream FFmpeg cannot decode (`codec_name` none/unknown), by the markers in its
/// codec strings and tags.
pub fn mxf_format(codec_unknown: bool, text: &str) -> Option<RawFormat> {
    if !codec_unknown {
        return None;
    }
    let t = text.to_lowercase();
    if XOCN_MARKERS.iter().any(|m| t.contains(m)) {
        Some(RawFormat::Xocn)
    } else if ARRI_MXF_MARKERS.iter().any(|m| t.contains(m)) {
        Some(RawFormat::Arriraw)
    } else {
        None
    }
}

/// The first video sample entry's FourCC of a QuickTime file (bounded box walk: 8 levels, 2048
/// boxes per level, a `moov` of at most 64 MiB).
pub fn quicktime_video_tag(path: &Path) -> Option<String> {
    use std::io::{Seek, SeekFrom};
    let mut f = std::fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    let mut pos = 0u64;
    let mut moov = None;
    for _ in 0..4096 {
        if pos + 8 > len {
            break;
        }
        f.seek(SeekFrom::Start(pos)).ok()?;
        let mut h = [0u8; 16];
        f.read_exact(&mut h[..8]).ok()?;
        let mut size = u32::from_be_bytes([h[0], h[1], h[2], h[3]]) as u64;
        let mut hdr = 8;
        if size == 1 {
            f.read_exact(&mut h[8..16]).ok()?;
            size = u64::from_be_bytes(h[8..16].try_into().ok()?);
            hdr = 16;
        } else if size == 0 {
            size = len - pos;
        }
        if size < hdr || pos.checked_add(size).is_none_or(|end| end > len) {
            break;
        }
        if &h[4..8] == b"moov" {
            moov = Some((pos + hdr, size - hdr));
            break;
        }
        pos += size;
    }
    let (start, size) = moov?;
    if size > 64 << 20 {
        return None;
    }
    let mut buf = vec![0u8; size as usize];
    f.seek(SeekFrom::Start(start)).ok()?;
    f.read_exact(&mut buf).ok()?;
    find_video_entry(&buf, 0)
}

fn boxes(buf: &[u8]) -> Vec<([u8; 4], &[u8])> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos + 8 <= buf.len() && out.len() < 2048 {
        let mut size = u32::from_be_bytes([buf[pos], buf[pos + 1], buf[pos + 2], buf[pos + 3]]) as usize;
        let kind: [u8; 4] = buf[pos + 4..pos + 8].try_into().unwrap_or_default();
        let mut hdr = 8;
        if size == 1 {
            let Some(b) = buf.get(pos + 8..pos + 16) else { break };
            size = u64::from_be_bytes(b.try_into().unwrap_or_default()).min(usize::MAX as u64) as usize;
            hdr = 16;
        } else if size == 0 {
            size = buf.len() - pos;
        }
        if size < hdr || pos.saturating_add(size) > buf.len() {
            break;
        }
        out.push((kind, &buf[pos + hdr..pos + size]));
        pos += size;
    }
    out
}

fn find_video_entry(buf: &[u8], depth: usize) -> Option<String> {
    if depth > 8 {
        return None;
    }
    for (kind, body) in boxes(buf) {
        match &kind {
            b"trak" => {
                // Only a video track's sample entry counts.
                let is_video = find_handler(body, 0).is_some_and(|h| &h == b"vide");
                if is_video && let Some(t) = find_video_entry(body, depth + 1) {
                    return Some(t);
                }
            }
            b"mdia" | b"minf" | b"stbl" => {
                if let Some(t) = find_video_entry(body, depth + 1) {
                    return Some(t);
                }
            }
            b"stsd" => {
                // version/flags (4), entry count (4), then the first entry: size (4), format (4).
                let tag = body.get(12..16)?;
                return Some(String::from_utf8_lossy(tag).to_lowercase());
            }
            _ => {}
        }
    }
    None
}

fn find_handler(buf: &[u8], depth: usize) -> Option<[u8; 4]> {
    if depth > 8 {
        return None;
    }
    for (kind, body) in boxes(buf) {
        match &kind {
            b"mdia" => {
                if let Some(h) = find_handler(body, depth + 1) {
                    return Some(h);
                }
            }
            b"hdlr" => return body.get(8..12).and_then(|b| b.try_into().ok()),
            _ => {}
        }
    }
    None
}

// ---------------------------------------------------------------------------------------------
// Decoder discovery and validation
// ---------------------------------------------------------------------------------------------

/// What the reference refuses in a decoder's path, so that a pasted command line fails loudly (no
/// path goes through a shell). A `~` is an ordinary character of a Windows path: short names have
/// one (`C:\Users\SOMEON~1\…`), and `TEMP` is often written so.
fn shell_meta(s: &str) -> bool {
    shell_meta_on(cfg!(windows), s)
}

fn shell_meta_on(windows: bool, s: &str) -> bool {
    s.chars().any(|c| ";&|$`<>{}[]*?~\r\n\0".contains(c) && !(windows && c == '~'))
}

/// General interpreters and shells, never RAW decoders (`_INTERPRETER`).
fn interpreter(name: &str) -> bool {
    let n = name.to_lowercase();
    let n = n.strip_suffix(".exe").unwrap_or(&n);
    let digits_dots = |rest: &str| rest.chars().all(|c| c.is_ascii_digit() || c == '.');
    let prefixed = |p: &str, allow_w: bool| {
        n.strip_prefix(p).is_some_and(|rest| {
            let rest = if allow_w { rest.strip_suffix('w').unwrap_or(rest) } else { rest };
            digits_dots(rest)
        })
    };
    if prefixed("python", true) {
        return true;
    }
    for p in ["pypy", "perl", "ruby", "php", "lua", "tclsh", "wish"] {
        if prefixed(p, false) {
            return true;
        }
    }
    matches!(
        n,
        "node"
            | "nodejs"
            | "deno"
            | "bun"
            | "luajit"
            | "java"
            | "javaw"
            | "osascript"
            | "bash"
            | "bsh"
            | "sh"
            | "dash"
            | "zsh"
            | "ksh"
            | "mksh"
            | "csh"
            | "tcsh"
            | "fish"
            | "busybox"
            | "env"
            | "cmd"
            | "powershell"
            | "pwsh"
            | "wscript"
            | "cscript"
            | "mshta"
            | "rundll32"
            | "gawk"
            | "mawk"
            | "awk"
            | "sed"
    )
}

/// Windows device and verbatim forms (`\\?\`, `\\.\`, `\??\`, either slash): they skip
/// the parsing every check below relies on (a verbatim path's `..` is not a parent
/// component), so they are refused on every platform.
fn device_form(s: &str) -> bool {
    let t = s.replace('/', "\\");
    t.starts_with(r"\\?\") || t.starts_with(r"\\.\") || t.starts_with(r"\??\")
}

/// A `..` segment: as a parent component of this platform's paths, or between either separator
/// (so `..\` counts on Unix too).
fn traversal(s: &str) -> bool {
    Path::new(s).components().any(|c| matches!(c, std::path::Component::ParentDir))
        || s.split(['/', '\\']).any(|x| x == "..")
}

/// The last segment of a path written with either separator.
fn file_name_any(s: &str) -> &str {
    s.rsplit(['/', '\\']).next().unwrap_or(s)
}

fn not_a_decoder(value: &str, resolved: &Path) -> bool {
    let resolved_text = resolved.display().to_string();
    for c in [value, resolved_text.as_str()] {
        if ["/proc/", "/sys/", "/dev/"].iter().any(|r| c.starts_with(r)) || device_form(c) {
            return true;
        }
    }
    interpreter(file_name_any(&resolved_text)) || interpreter(file_name_any(value))
}

fn is_library(p: &Path) -> bool {
    let n = p.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    n.ends_with(".dylib")
        || n.ends_with(".dll")
        || n.ends_with(".so")
        || n.contains(".so.")
        || p.to_string_lossy().contains(".framework/")
}

#[cfg(unix)]
fn executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
}
/// Windows: only `.exe` programs, which `Command` starts directly with ordinary argument
/// quoting (a `.bat` or `.cmd` file would run through `cmd.exe`, with its own parsing).
#[cfg(not(unix))]
fn executable(p: &Path) -> bool {
    p.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe"))
}

/// The real path of a file (symbolic links resolved). On Windows `canonicalize` answers in the
/// verbatim form, turned back into the ordinary one below.
pub(crate) fn resolve_path(p: &Path) -> PathBuf {
    let r = std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    if cfg!(windows) {
        let text = r.to_string_lossy();
        if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{rest}"));
        }
        if let Some(rest) = text.strip_prefix(r"\\?\") {
            return PathBuf::from(rest);
        }
    }
    r
}

/// Blackmagic's library in the folder the user named; every other path as it is.
fn in_folder(id: &str, p: &Path) -> PathBuf {
    let library = p.join(bridge::library_name());
    if id == "braw" && p.is_absolute() && library.is_file() { library } else { p.to_path_buf() }
}

/// Validates a decoder path the user saves (`validate_decoder_path`): `Ok(None)` clears it.
pub fn validate_decoder_path(id: &str, value: &str) -> Result<Option<PathBuf>> {
    let bad = |m: String| Error::Unsupported(m);
    if !backend(id).is_some_and(|b| b.configurable) {
        return Err(bad(format!("Unknown or built-in RAW decoder: '{id}'")));
    }
    let value = value.trim();
    if value.is_empty() {
        return Ok(None);
    }
    if value.len() > 4096 {
        return Err(bad("Decoder path is too long".into()));
    }
    // Before the metacharacters: a verbatim path's `?` would otherwise hide what it is.
    if device_form(value) {
        return Err(bad(format!("Decoder path must be an ordinary absolute path, not a device path: {value}")));
    }
    if shell_meta(value) {
        return Err(bad("Decoder path contains disallowed characters".into()));
    }
    let p = Path::new(value);
    // Windows: a drive (`C:\`) or UNC (`\\server\share`) path; `\x` and `C:x` are relative.
    if !p.is_absolute() {
        return Err(bad("Decoder path must be an absolute path".into()));
    }
    if traversal(value) {
        return Err(bad("Decoder path cannot contain parent directory traversal (..)".into()));
    }
    let resolved = resolve_path(&in_folder(id, p));
    if not_a_decoder(value, &resolved) {
        return Err(bad(format!(
            "{} is a system program or interpreter, not a RAW decoder: {value}",
            file_name_any(value)
        )));
    }
    if id == "braw" && resolved.is_dir() {
        return Err(bad(format!("{} is not in this folder: {value}", bridge::library_name())));
    }
    if !resolved.is_file() {
        return Err(bad(format!("Decoder path does not point to a regular file: {value}")));
    }
    if is_library(&resolved) {
        if std::fs::File::open(&resolved).is_err() {
            return Err(bad(format!("Decoder library is not readable: {value}")));
        }
    } else if !executable(&resolved) {
        return Err(bad(if cfg!(windows) {
            format!("Decoder program must be an .exe file: {value}")
        } else {
            format!("Decoder executable does not have execute permission: {value}")
        }));
    }
    Ok(Some(resolved))
}

/// The per-user data folder (`SPLICE_DATA_DIR`, else the platform's), as the reference's.
pub fn data_directory() -> PathBuf {
    if let Some(d) = std::env::var_os("SPLICE_DATA_DIR").filter(|d| !d.is_empty()) {
        return resolve_path(Path::new(&d));
    }
    let home =
        std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from).unwrap_or_default();
    if cfg!(windows) {
        std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join("AppData").join("Local"))
            .join("Splice")
    } else if cfg!(target_os = "macos") {
        home.join("Library").join("Application Support").join("Splice")
    } else {
        home.join(".local").join("share").join("splice")
    }
}

/// Saved decoder paths (`raw-decoders.json`).
pub fn load_config() -> BTreeMap<String, String> {
    let path = data_directory().join("raw-decoders.json");
    let Ok(text) = std::fs::read_to_string(path) else { return BTreeMap::new() };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else { return BTreeMap::new() };
    let map = v.get("decoders").filter(|d| d.is_object()).unwrap_or(&v);
    map.as_object()
        .map(|o| {
            o.iter()
                .filter(|(k, _)| backend(k).is_some())
                .filter_map(|(k, v)| {
                    v.as_str().map(str::trim).filter(|s| !s.is_empty()).map(|s| (k.clone(), s.to_owned()))
                })
                .collect()
        })
        .unwrap_or_default()
}

static SAVED: AtomicU64 = AtomicU64::new(0);

/// How often a decoder path was saved by this process: what was found before is looked for again.
pub fn times_saved() -> u64 {
    SAVED.load(Ordering::Relaxed)
}

/// Checks and saves one decoder's path (empty: the saved one is forgotten), as the reference does.
pub fn save_decoder_path(id: &str, value: &str) -> Result<()> {
    static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let checked = validate_decoder_path(id, value)?;
    let mut all = load_config();
    match checked {
        Some(p) => all.insert(id.to_owned(), p.display().to_string()),
        None => all.remove(id),
    };
    let dir = data_directory();
    let text = serde_json::json!({ "version": 1, "decoders": all });
    let text = serde_json::to_string_pretty(&text).unwrap_or_default();
    let (to, part) = (dir.join("raw-decoders.json"), dir.join(format!(".raw-decoders-{}.json", std::process::id())));
    let write = || {
        use std::io::Write;
        std::fs::create_dir_all(&dir)?;
        let mut options = std::fs::File::options();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut f = options.open(&part)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&part, &to)
    };
    write().map_err(|e: std::io::Error| {
        let _ = std::fs::remove_file(&part);
        Error::Io(to.clone(), e.kind())
    })?;
    SAVED.fetch_add(1, Ordering::Relaxed);
    Ok(())
}

/// Decoder paths from `SPLICE_RAW_DECODERS` (JSON) and the per-decoder variables.
pub fn env_decoders() -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    if let Ok(blob) = std::env::var("SPLICE_RAW_DECODERS")
        && let Ok(serde_json::Value::Object(o)) = serde_json::from_str::<serde_json::Value>(&blob)
    {
        for (k, v) in o {
            if backend(&k).is_some()
                && let Some(s) = v.as_str().map(str::trim).filter(|s| !s.is_empty())
            {
                out.insert(k, s.to_owned());
            }
        }
    }
    for b in &BACKENDS {
        if let Some(var) = b.env_var
            && let Ok(v) = std::env::var(var)
            && !v.trim().is_empty()
        {
            out.insert(b.id.to_owned(), v.trim().to_owned());
        }
    }
    out
}

fn which(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    let exts: Vec<String> = if cfg!(windows) { vec![".exe".into()] } else { vec![String::new()] };
    for dir in std::env::split_paths(&path) {
        for e in &exts {
            let p = dir.join(format!("{name}{e}"));
            if p.is_file() && executable(&p) {
                return Some(p);
            }
        }
    }
    None
}

/// `(usable, is a library)` for one candidate (`_is_usable_candidate`).
fn usable(candidate: &str) -> Option<(PathBuf, bool)> {
    if candidate.is_empty() || shell_meta(candidate) || device_form(candidate) {
        return None;
    }
    let p = Path::new(candidate);
    if p.is_absolute() {
        if traversal(candidate) {
            return None;
        }
        let r = resolve_path(p);
        if not_a_decoder(candidate, &r) || !r.is_file() {
            return None;
        }
        if is_library(&r) {
            return std::fs::File::open(&r).is_ok().then_some((r, true));
        }
        return executable(&r).then_some((r, false));
    }
    let found = which(candidate)?;
    let r = resolve_path(&found);
    (!not_a_decoder(&found.display().to_string(), &r)).then_some((r, false))
}

/// Where this machine's decoder for a backend is.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Resolved {
    pub id: String,
    pub label: String,
    pub available: bool,
    /// `builtin`, `ffmpeg`, `cli`, or `bridge` (Splice's own program with the vendor's library).
    pub active_backend: Option<String>,
    pub path: Option<PathBuf>,
    pub configured_path: Option<String>,
    /// A vendor SDK library: the one in use (`bridge`), or one found on its own (reported, not used).
    pub sdk_path: Option<PathBuf>,
    /// The library's release (`bridge`).
    pub version: Option<String>,
    pub guidance: Option<String>,
    /// The user's own path, when there is nothing there any more (what is used, if anything, was
    /// then found by itself).
    pub chosen_gone: bool,
}

/// Resolves a backend: saved path, environment, `PATH`, then the vendor's install folders. A
/// library alone is reported but not available (Splice drives command-line programs), except
/// Blackmagic's, which Splice's own program loads ([`bridge`]).
pub fn resolve(id: &str) -> Resolved {
    let b = backend(id).unwrap_or(&BACKENDS[1]);
    let base = |available: bool, active: Option<&str>| Resolved {
        id: b.id.into(),
        label: b.label.into(),
        available,
        active_backend: active.map(str::to_owned),
        path: None,
        configured_path: None,
        sdk_path: None,
        version: None,
        guidance: None,
        chosen_gone: false,
    };
    if b.id == "cinemadng" {
        return base(true, Some("builtin"));
    }
    if b.id == "prores_raw" {
        // Splice's own FFmpeg build includes the prores_raw decoder.
        return base(true, Some("ffmpeg"));
    }
    let configured = load_config().get(b.id).cloned();
    let env = env_decoders().get(b.id).cloned();
    let chosen_gone = configured.as_deref().map(Path::new).is_some_and(|c| {
        // (Blackmagic's may be a folder.)
        c.is_absolute() && !(c.is_file() || b.id == "braw" && c.exists())
    });
    if b.id == "braw" {
        return Resolved {
            chosen_gone,
            configured_path: configured.clone(),
            ..resolve_braw(b, configured, env, base(false, None))
        };
    }
    let mut candidates: Vec<String> = configured.iter().chain(env.iter()).cloned().collect();
    candidates.extend(b.cli_names.iter().filter_map(|c| which(c)).map(|p| resolve_path(&p).display().to_string()));
    candidates.extend(b.standard_paths.iter().map(|s| s.to_string()));
    let (mut cli, mut sdk) = (None, None);
    for c in &candidates {
        match usable(c) {
            Some((p, false)) if cli.is_none() => cli = Some(p),
            Some((p, true)) if sdk.is_none() => sdk = Some(p),
            _ => {}
        }
    }
    let guidance = cli.is_none().then(|| match &sdk {
        Some(s) => format!(
            "{} is installed, but Splice decodes through a command-line bridge. {}",
            s.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
            b.install_hint
        ),
        None => b.install_hint.to_owned(),
    });
    Resolved {
        available: cli.is_some(),
        active_backend: cli.as_ref().map(|_| "cli".into()),
        path: cli,
        configured_path: configured,
        sdk_path: sdk,
        guidance,
        chosen_gone,
        ..base(false, None)
    }
}

/// Blackmagic RAW: what the user named (a program that speaks the contract, or the library), then a
/// `braw-decode` on `PATH`, then the installed library with Splice's own bridge. A library the user
/// named is the one used, or the words say why not: another is not taken in its place.
fn resolve_braw(b: &Backend, configured: Option<String>, env: Option<String>, none: Resolved) -> Resolved {
    let cli =
        |p: PathBuf| Resolved { available: true, active_backend: Some("cli".into()), path: Some(p), ..none.clone() };
    let mut named = None;
    for c in configured.iter().chain(&env) {
        let p = Path::new(c);
        // (A device path is never looked at.)
        let there = p.is_absolute() && (device_form(c) || p.exists());
        match if device_form(c) { None } else { usable(&in_folder(b.id, p).to_string_lossy()) } {
            Some((p, false)) => return cli(p),
            Some((p, true)) => {
                named = Some(p);
                break;
            }
            None if there => {
                let why = validate_decoder_path(b.id, c).err().map(|e| e.to_string());
                let why = why.unwrap_or_else(|| format!("Splice cannot use it: {c}"));
                let guidance = Some(format!("The decoder you chose cannot be used. {why}"));
                return Resolved { guidance, ..none };
            }
            None => {}
        }
    }
    if named.is_none()
        && let Some(p) = b.cli_names.iter().find_map(|c| which(c))
    {
        return cli(resolve_path(&p));
    }
    let f = bridge::find(named.as_deref());
    let guidance = match (&f.bridge, &f.why) {
        (Some(_), _) => None,
        (None, Some(why)) => {
            // (Installing it again would not help where Splice is what is too old, or not whole.)
            let hint = if why.ends_with(UPDATE_SPLICE) || why.ends_with("install Splice again.") {
                String::new()
            } else {
                format!(" {}", b.install_hint)
            };
            // (The system's own words for why a library does not load end anyhow.)
            let stop = if why.ends_with(['.', '!', '?']) { "" } else { "." };
            Some(format!("Blackmagic's library is installed, but Splice cannot use it. {why}{stop}{hint}"))
        }
        (None, None) => Some(b.install_hint.to_owned()),
    };
    Resolved {
        available: f.bridge.is_some(),
        active_backend: f.bridge.as_ref().map(|_| "bridge".into()),
        path: f.bridge.map(|b| b.program),
        sdk_path: f.library,
        version: f.info.map(|i| i.version),
        guidance,
        ..none
    }
}

impl Resolved {
    /// The bridge and library to use, when that is how this format is decoded.
    pub fn bridge(&self) -> Option<Bridge> {
        (self.active_backend.as_deref() == Some("bridge"))
            .then(|| Some(Bridge { program: self.path.clone()?, library: self.sdk_path.clone()? }))?
    }
}

/// [`missing_decoder_message`] with what was found on this machine.
pub fn missing_message(r: &Resolved, format: RawFormat, name: &str) -> String {
    match (&r.guidance, format) {
        // (What to do comes first: the line under the monitor shows as much as there is room for.)
        (Some(g), RawFormat::Braw) => {
            format!("{name} has no picture. {g} File > RAW Decoders… shows what was found. Its sound plays.")
        }
        _ => missing_decoder_message(format, name),
    }
}

// ---------------------------------------------------------------------------------------------
// Tools, capabilities, arguments
// ---------------------------------------------------------------------------------------------

/// How a decoder program is driven.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    RedLine,
    ArtCmd,
    DcrawEmu,
    /// The Splice RAW decoder contract.
    Contract,
}

impl Tool {
    pub fn of(exe: &Path) -> Tool {
        let n = exe.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
        match n.strip_suffix(".exe").unwrap_or(&n) {
            "redline" => Tool::RedLine,
            "art-cmd" => Tool::ArtCmd,
            "dcraw_emu" => Tool::DcrawEmu,
            _ => Tool::Contract,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Tool::RedLine => "REDline",
            Tool::ArtCmd => "art-cmd",
            Tool::DcrawEmu => "dcraw_emu",
            Tool::Contract => "The decoder",
        }
    }
}

const REDLINE_COLOR_SPACES: [(&str, &str); 4] =
    [("linear", "1"), ("rec2020", "24"), ("rec709", "1"), ("red_wide_gamut", "25")];
const REDLINE_GAMMAS: [(&str, &str); 3] = [("linear", "-1"), ("log3g10", "34"), ("rec709", "1")];
const ARTCMD_TARGETS: [((&str, &str), &str); 5] = [
    (("arri_wide_gamut_4", "arri_logc4"), "AWG4/D65/LogC4"),
    (("arri_wide_gamut_3", "arri_logc3"), "AWG3/D65/LogC3"),
    (("rec709", "rec709"), "Rec.709/D65/BT.1886"),
    (("linear", "rec709"), "Rec.709/D65/BT.1886"),
    (("rec2020", "rec709"), "Rec.2020/D65/BT.1886"),
];
const DCRAW_COLOR_SPACES: [(&str, &str); 3] = [("linear", "1"), ("rec2020", "8"), ("rec709", "1")];

fn lookup<'a>(table: &[(&str, &'a str)], key: &str) -> Option<&'a str> {
    table.iter().find(|(k, _)| *k == key).map(|(_, v)| *v)
}

/// The settings a clip asked for that its tool cannot apply (`unapplied_settings`), by the
/// reference's key names. `clip`: the clip's own (raw) settings keys that are present.
pub fn unapplied(tool: Tool, s: &RawSettings, present: &[&str]) -> Vec<&'static str> {
    let (allowed, spaces, gammas): (&[&str], Vec<&str>, Vec<&str>) = match tool {
        Tool::Contract => return Vec::new(),
        Tool::RedLine => (
            &["iso", "exposure", "kelvin", "tint", "colorSpace", "gamma", "debayer"],
            REDLINE_COLOR_SPACES.iter().map(|x| x.0).collect(),
            REDLINE_GAMMAS.iter().map(|x| x.0).collect(),
        ),
        Tool::ArtCmd => (
            &["iso", "kelvin", "tint", "colorSpace", "gamma", "debayer"],
            ARTCMD_TARGETS.iter().map(|x| x.0.0).collect(),
            ARTCMD_TARGETS.iter().map(|x| x.0.1).collect(),
        ),
        Tool::DcrawEmu => (
            &["iso", "exposure", "colorSpace", "gamma", "highlightRecovery", "debayer"],
            DCRAW_COLOR_SPACES.iter().map(|x| x.0).collect(),
            vec!["linear", "rec709"],
        ),
    };
    let mut out = Vec::new();
    for key in ["iso", "exposure", "kelvin", "tint", "colorSpace", "gamma", "highlightRecovery", "debayer"] {
        if !present.contains(&key) {
            continue;
        }
        if !allowed.contains(&key)
            || (key == "colorSpace" && !spaces.contains(&s.color_space.as_str()))
            || (key == "gamma" && !gammas.contains(&s.gamma.as_str()))
        {
            out.push(key);
        }
    }
    if tool == Tool::ArtCmd
        && !out.contains(&"colorSpace")
        && !out.contains(&"gamma")
        && !ARTCMD_TARGETS.iter().any(|((c, g), _)| *c == s.color_space && *g == s.gamma)
    {
        out.extend(["colorSpace", "gamma"]);
    }
    out
}

/// One decode job: a window of a source's frames.
#[derive(Clone, Debug)]
pub struct Job {
    pub exe: PathBuf,
    pub source: PathBuf,
    /// What `art-cmd` reads (a printf pattern for an `.ari` sequence); defaults to `source`.
    pub art_input: Option<String>,
    pub settings: RawSettings,
    /// `full` for export; the clip's debayer otherwise.
    pub quality: crate::settings::Debayer,
    pub start: u64,
    pub count: u64,
    /// Output size (the source size, or scaled for previews).
    pub width: u32,
    pub height: u32,
}

/// The documented command line of a tool (`vendor_argv`, and the contract's argv).
pub fn argv(tool: Tool, job: &Job, staging: &Path) -> Vec<String> {
    let s = &job.settings;
    let clip = s.decode_using_clip;
    let exe = job.exe.display().to_string();
    let source = job.source.display().to_string();
    let q = job.quality.name();
    match tool {
        Tool::RedLine => {
            let res = match q {
                "full" => "1",
                "quarter" => "4",
                "eighth" => "8",
                _ => "2",
            };
            let mut a = vec![
                exe,
                "--i".into(),
                source,
                "--outDir".into(),
                staging.display().to_string(),
                "--o".into(),
                "frame".into(),
            ];
            a.extend(["--format".into(), "1".into(), "--res".into(), res.into()]);
            a.extend(["--start".into(), job.start.to_string(), "--frameCount".into(), job.count.to_string()]);
            if let Some(v) = lookup(&REDLINE_COLOR_SPACES, &s.color_space) {
                a.extend(["--colorSpace".into(), v.into()]);
            }
            if let Some(v) = lookup(&REDLINE_GAMMAS, &s.gamma) {
                a.extend(["--gammaCurve".into(), v.into()]);
            }
            if clip {
                a.extend(["--iso".into(), s.iso.to_string(), "--kelvin".into(), s.kelvin.to_string()]);
                a.extend([
                    "--tint".into(),
                    format!("{:.2}", s.tint),
                    "--exposure".into(),
                    format!("{:.3}", s.exposure),
                ]);
            }
            a
        }
        Tool::ArtCmd => {
            let input = job.art_input.clone().unwrap_or(source);
            let mut a = vec![exe, "process".into(), "--input".into(), input, "--output".into()];
            a.push(staging.join("frame.%07d.tif").display().to_string());
            a.extend(["--start".into(), job.start.to_string(), "--duration".into(), job.count.to_string()]);
            if let Some((_, t)) = ARTCMD_TARGETS.iter().find(|((c, g), _)| *c == s.color_space && *g == s.gamma) {
                a.extend(["--target-colorspace".into(), (*t).into()]);
            }
            if q != "full" {
                a.extend([
                    "--output-width".into(),
                    job.width.to_string(),
                    "--output-height".into(),
                    job.height.to_string(),
                ]);
            }
            if clip {
                let params = staging.join("splice-parameters.json");
                let body = serde_json::json!({
                    "exposureIndexOverride": s.iso,
                    "colorTemperatureOverride": s.kelvin,
                    "tintOverride": s.tint,
                });
                let _ = std::fs::write(&params, body.to_string());
                a.extend(["--parameters".into(), params.display().to_string()]);
            }
            a
        }
        Tool::DcrawEmu => {
            let gain = if clip { 2f64.powf(s.exposure) * ((s.iso as f64).max(50.0) / 800.0) } else { 1.0 };
            let (g0, g1) = if s.gamma == "linear" { ("1", "1") } else { ("2.222", "4.5") };
            let mut a =
                vec![exe, "-6".into(), "-T".into(), "-W".into(), "-w".into(), "-b".into(), format!("{gain:.6}")];
            a.extend(["-o".into(), lookup(&DCRAW_COLOR_SPACES, &s.color_space).unwrap_or("1").into()]);
            a.extend([
                "-g".into(),
                g0.into(),
                g1.into(),
                "-H".into(),
                if s.highlight_recovery { "2" } else { "0" }.into(),
            ]);
            if q != "full" {
                a.push("-h".into());
            }
            a.extend(["-Z".into(), staging.join("frame.tiff").display().to_string(), source]);
            a
        }
        Tool::Contract => vec![
            exe,
            "--input".into(),
            source,
            "--pix-fmt".into(),
            "rgb48le".into(),
            "--width".into(),
            job.width.to_string(),
            "--height".into(),
            job.height.to_string(),
            "--start-frame".into(),
            job.start.to_string(),
            "--frames".into(),
            job.count.to_string(),
            "--decode-using".into(),
            if clip { "clip" } else { "camera" }.into(),
            "--iso".into(),
            s.iso.to_string(),
            "--exposure".into(),
            format!("{:.4}", s.exposure),
            "--kelvin".into(),
            s.kelvin.to_string(),
            "--tint".into(),
            format!("{:.2}", s.tint),
            "--colorspace".into(),
            s.color_space.clone(),
            "--gamma".into(),
            s.gamma.clone(),
            "--highlight-recovery".into(),
            if s.highlight_recovery { "1" } else { "0" }.into(),
            "--quality".into(),
            q.into(),
            "--output".into(),
            "-".into(),
        ],
    }
}

/// A frame of 16-bit RGB.
#[derive(Clone, Debug)]
pub struct RgbFrame {
    pub width: u32,
    pub height: u32,
    /// `width × height × 3` samples.
    pub rgb: Vec<u16>,
}

/// Cancels a running decoder.
pub type Cancel = Arc<AtomicBool>;

fn failure(label: &str, status: std::process::ExitStatus, detail: &str) -> Error {
    let code = status.code().map(|c| c.to_string()).unwrap_or_else(|| "a signal".into());
    let detail = detail.trim();
    if detail.is_empty() {
        Error::Decoder(format!("{label} failed (exit {code})"))
    } else {
        Error::Decoder(format!("{label} failed (exit {code}): {detail}"))
    }
}

/// Everything a decoder started: its Unix process group, or a Windows job object that kills
/// every process in it when closed (so a descendant holding the output pipe cannot outlive a
/// cancel). Killing it is idempotent; dropping it kills what is left.
pub(crate) struct ProcessTree {
    #[cfg(windows)]
    job: windows_sys::Win32::Foundation::HANDLE,
    #[cfg(unix)]
    group: i32,
    /// The decoder's supervisor ([`supervisor`]), pinned while it is our unreaped child (Linux).
    #[cfg(target_os = "linux")]
    root: Option<linux_tree::Pidfd>,
    /// Our end of the supervisor's cancel pipe (Linux): closing it ends the decoder's tree.
    #[cfg(target_os = "linux")]
    cancel: std::sync::Mutex<Option<std::os::fd::OwnedFd>>,
}

/// Linux: each decoder runs under a supervisor of its own, a process that makes itself a child
/// subreaper (`PR_SET_CHILD_SUBREAPER`) and then starts the tool. Whatever the tool starts stays
/// in the supervisor's tree even after its parent exits: a helper double-forked away (a daemon,
/// in a new session, with a clean environment) is re-parented to the supervisor, not to init, so
/// the tree walk from it ([`linux_tree::kill`]) finds it. When the tool exits, or when our end of
/// its cancel pipe closes (a cancel, or this process ending, however it ends), the supervisor
/// kills everything left in its tree, then exits as the tool did. It never touches a process
/// outside its own tree: the app's other children are not its.
///
/// It is made in `pre_exec`: the child `Command` forks becomes the supervisor and forks once
/// more; the grandchild returns and goes on to exec the tool with the standard input and output
/// already set up. Only async-signal-safe system calls run after the fork.
#[cfg(target_os = "linux")]
mod supervisor {
    /// In the forked child: becomes the supervisor (never returns there), or, in its child,
    /// returns to exec the tool.
    pub fn split(cancel: i32) -> std::io::Result<()> {
        // SAFETY: prctl/fork/close in a freshly forked child, as `pre_exec` allows.
        unsafe {
            if libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            let tool = libc::fork();
            if tool < 0 {
                return Err(std::io::Error::last_os_error());
            }
            if tool == 0 {
                libc::close(cancel);
                return Ok(());
            }
            supervise(tool, cancel)
        }
    }

    /// Waits for the tool to exit or the cancel pipe to close, ends the tree, exits as the tool.
    unsafe fn supervise(tool: i32, cancel: i32) -> ! {
        // SAFETY: raw system calls on our own descriptors and children.
        unsafe {
            // Only the cancel pipe stays open (a pipe of the app's held here would keep it waiting).
            for fd in 0..cancel {
                libc::close(fd);
            }
            if libc::syscall(libc::SYS_close_range, cancel as u32 + 1, u32::MAX, 0) != 0 {
                for fd in cancel + 1..4096 {
                    libc::close(fd);
                }
            }
            // Woken at once by the tool's exit (its pidfd) or the pipe closing, and every 20 ms
            // to reap whatever else of its tree has exited (a helper re-parented here that ends
            // while the tool runs is not left a zombie).
            let tool_fd = libc::syscall(libc::SYS_pidfd_open, tool, 0) as i32;
            let mut tool_status: Option<i32> = None;
            loop {
                reap(tool, &mut tool_status);
                if tool_status.is_some() {
                    break;
                }
                let mut p = [
                    libc::pollfd { fd: cancel, events: libc::POLLIN, revents: 0 },
                    libc::pollfd { fd: tool_fd, events: libc::POLLIN, revents: 0 },
                ];
                if libc::poll(p.as_mut_ptr(), 2, 20) > 0 && p[0].revents != 0 {
                    break;
                }
            }
            end_tree(tool, &mut tool_status);
            match tool_status {
                Some(st) if libc::WIFEXITED(st) => libc::_exit(libc::WEXITSTATUS(st)),
                Some(st) if libc::WIFSIGNALED(st) => {
                    let sig = libc::WTERMSIG(st);
                    libc::signal(sig, libc::SIG_DFL);
                    libc::kill(libc::getpid(), sig);
                    libc::_exit(128 + sig)
                }
                _ => libc::_exit(125),
            }
        }
    }

    /// Reaps every exited child, noting the tool's status.
    unsafe fn reap(tool: i32, tool_status: &mut Option<i32>) -> bool {
        let mut any = false;
        loop {
            let mut st = 0;
            // SAFETY: waitpid on our own children.
            let r = unsafe { libc::waitpid(-1, &mut st, libc::WNOHANG) };
            if r <= 0 {
                return any;
            }
            any = true;
            if r == tool {
                *tool_status = Some(st);
            }
        }
    }

    /// Kills every process in our tree: our children (the tool, and orphans re-parented to us),
    /// round after round, as killing a parent hands its children to us, until none is left.
    unsafe fn end_tree(tool: i32, tool_status: &mut Option<i32>) {
        let mut path = [0u8; 64];
        let mut n = 0;
        for &b in b"/proc/self/task/" {
            path[n] = b;
            n += 1;
        }
        // SAFETY: getpid has no preconditions; one thread here, so the task id is the pid.
        let mut pid = unsafe { libc::getpid() } as u32;
        let mut digits = [0u8; 10];
        let mut d = 0;
        loop {
            digits[d] = b'0' + (pid % 10) as u8;
            d += 1;
            pid /= 10;
            if pid == 0 {
                break;
            }
        }
        while d > 0 {
            d -= 1;
            path[n] = digits[d];
            n += 1;
        }
        for &b in b"/children\0" {
            path[n] = b;
            n += 1;
        }
        for _ in 0..2000 {
            let mut buf = [0u8; 4096];
            // SAFETY: open/read/close on a NUL-terminated path in a local buffer.
            let got = unsafe {
                let fd = libc::open(path.as_ptr().cast(), libc::O_RDONLY | libc::O_CLOEXEC);
                if fd < 0 {
                    0
                } else {
                    let r = libc::read(fd, buf.as_mut_ptr().cast(), buf.len());
                    libc::close(fd);
                    r.max(0) as usize
                }
            };
            let mut killed = false;
            let mut value: i32 = 0;
            let mut in_number = false;
            for &b in &buf[..got] {
                if b.is_ascii_digit() {
                    value = value * 10 + (b - b'0') as i32;
                    in_number = true;
                } else if in_number {
                    // SAFETY: kill(2) on our own child.
                    unsafe { libc::kill(value, libc::SIGKILL) };
                    killed = true;
                    value = 0;
                    in_number = false;
                }
            }
            // SAFETY: as above.
            let reaped = unsafe { reap(tool, tool_status) };
            if !killed && !reaped {
                let mut st = 0;
                // SAFETY: waitpid on our own children.
                let r = unsafe { libc::waitpid(-1, &mut st, libc::WNOHANG) };
                if r < 0 {
                    return; // no child left
                }
            }
            let mut none = libc::pollfd { fd: -1, events: 0, revents: 0 };
            // SAFETY: a 2 ms sleep.
            unsafe { libc::poll(&mut none, 1, 2) };
        }
    }
}

/// Linux: a decoder's whole tree, followed through `/proc/<pid>/task/*/children`, so a
/// descendant that left the decoder's process group or session (`setsid`, `setpgid`) is found
/// and killed too, and waited for.
#[cfg(target_os = "linux")]
mod linux_tree {
    use std::time::{Duration, Instant};

    /// A process, pinned: signals and the exit check reach it, never a process that later got
    /// its pid.
    pub struct Pidfd(i32);

    impl Pidfd {
        pub fn open(pid: i32) -> Option<Pidfd> {
            // SAFETY: pidfd_open(2) takes a pid and flags and returns a new descriptor or -1.
            let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
            (fd >= 0).then_some(Pidfd(fd as i32))
        }

        pub fn signal(&self, signal: i32) {
            // SAFETY: pidfd_send_signal(2) on our descriptor, no siginfo, no flags.
            unsafe {
                libc::syscall(libc::SYS_pidfd_send_signal, self.0, signal, std::ptr::null::<libc::siginfo_t>(), 0)
            };
        }

        /// Whether it has exited (a zombie counts), waiting at most `wait`.
        pub fn exited(&self, wait: Duration) -> bool {
            let mut p = libc::pollfd { fd: self.0, events: libc::POLLIN, revents: 0 };
            let ms = wait.as_millis().min(i32::MAX as u128) as i32;
            // SAFETY: poll(2) on one valid descriptor in a local structure.
            unsafe { libc::poll(&mut p, 1, ms) > 0 }
        }
    }

    impl Drop for Pidfd {
        fn drop(&mut self) {
            // SAFETY: closing our own descriptor once.
            unsafe { libc::close(self.0) };
        }
    }

    fn children(pid: i32) -> Vec<i32> {
        let mut out = Vec::new();
        let Ok(tasks) = std::fs::read_dir(format!("/proc/{pid}/task")) else { return out };
        for t in tasks.flatten() {
            if let Ok(text) = std::fs::read_to_string(t.path().join("children")) {
                out.extend(text.split_whitespace().filter_map(|c| c.parse::<i32>().ok()));
            }
        }
        out
    }

    fn parent_of(pid: i32) -> Option<i32> {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        // pid (comm) state ppid ...: the name may hold spaces and parentheses.
        stat.rsplit_once(')')?.1.split_whitespace().nth(1)?.parse().ok()
    }

    /// Stops the tree under `root` (each parent before its children are read, so their pids
    /// stay theirs: a stopped parent reaps nothing), kills every process in it and the process
    /// group, and waits at most `limit` until each has exited.
    /// Waits until every thread of `pid` has taken its stop (SIGSTOP only queues it: a `fork`
    /// already under way finishes first, and its child must be in the list read after), or the
    /// walk's shared `deadline` passes.
    fn wait_stopped(pid: i32, deadline: Instant) {
        loop {
            let Ok(tasks) = std::fs::read_dir(format!("/proc/{pid}/task")) else { return };
            let all = tasks.flatten().all(|t| {
                std::fs::read_to_string(t.path().join("stat")).ok().is_none_or(|s| {
                    s.rsplit_once(')')
                        .is_some_and(|(_, r)| matches!(r.trim_start().chars().next(), Some('T' | 't' | 'Z' | 'X')))
                })
            });
            if all || Instant::now() >= deadline {
                return;
            }
            std::thread::sleep(Duration::from_micros(100));
        }
    }

    /// Stops the tree under `root` (each parent stopped, and seen to be stopped, before its
    /// children are read, so their pids stay theirs and no fork under way is missed), kills
    /// every process in it and the process group, and waits at most `limit` until each has
    /// exited. A last pass over every stopped process before the kill finds a child a fork
    /// completed as its stop landed.
    pub fn kill(root: &Pidfd, root_pid: i32, group: i32, limit: Duration) {
        let mut pinned: Vec<(i32, Pidfd)> = Vec::new();
        if !root.exited(Duration::ZERO) {
            root.signal(libc::SIGSTOP);
            // One deadline for waiting on stops across the whole walk.
            let deadline = Instant::now() + Duration::from_millis(500);
            let mut frontier = vec![root_pid];
            let mut verified = false;
            // Rounds until a pass over every process finds nothing new (bounded: a fork bomb).
            for _ in 0..64 {
                let mut next = Vec::new();
                for parent in &frontier {
                    wait_stopped(*parent, deadline);
                    for c in children(*parent) {
                        if c == root_pid || pinned.iter().any(|(p, _)| *p == c) {
                            continue;
                        }
                        let Some(fd) = Pidfd::open(c) else { continue };
                        // Pinned now; still the child we read (not a reused pid)?
                        if parent_of(c) != Some(*parent) {
                            continue;
                        }
                        fd.signal(libc::SIGSTOP);
                        pinned.push((c, fd));
                        next.push(c);
                    }
                }
                if !next.is_empty() {
                    frontier = next;
                    verified = false;
                } else if verified {
                    break;
                } else {
                    // Once more over everything stopped so far.
                    frontier = std::iter::once(root_pid).chain(pinned.iter().map(|(p, _)| *p)).collect();
                    verified = true;
                }
            }
        }
        if group > 0 {
            // SAFETY: kill(2) on the decoder's own process group (made with `process_group(0)`).
            unsafe { libc::kill(-group, libc::SIGKILL) };
        }
        root.signal(libc::SIGKILL);
        for (_, fd) in &pinned {
            fd.signal(libc::SIGKILL);
        }
        let until = Instant::now() + limit;
        for (_, fd) in &pinned {
            fd.exited(until.saturating_duration_since(Instant::now()));
        }
    }
}

// SAFETY: a job object handle may be used and closed from any thread.
#[cfg(windows)]
unsafe impl Send for ProcessTree {}

impl ProcessTree {
    /// Takes ownership of `child` and what it starts. On Windows the child was created
    /// suspended (see [`run`]): it is put in a new kill-on-close job object and only then
    /// resumed, so nothing it starts can escape the job; any failure on the way kills it and
    /// fails the decode.
    fn adopt(child: &mut std::process::Child, label: &str) -> Result<ProcessTree> {
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;
            use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, INVALID_HANDLE_VALUE};
            use windows_sys::Win32::System::Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
            };
            use windows_sys::Win32::System::JobObjects::{
                AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
                JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation, SetInformationJobObject,
            };
            use windows_sys::Win32::System::Threading::{OpenThread, ResumeThread, THREAD_SUSPEND_RESUME};
            let fail = |child: &mut std::process::Child, what: &str| {
                // SAFETY: GetLastError has no preconditions.
                let code = unsafe { GetLastError() };
                let _ = child.kill();
                let _ = child.wait();
                Error::Decoder(format!("Could not contain {label} in a job object ({what} failed, error {code})"))
            };
            // SAFETY: plain Win32 calls on a fresh job, the child's own process handle (valid
            // while `child` lives) and thread handles we open and close here; every structure
            // is zeroed and sized; every result is checked.
            unsafe {
                let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
                if job.is_null() {
                    return Err(fail(child, "CreateJobObjectW"));
                }
                let tree = ProcessTree { job };
                let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
                info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                if SetInformationJobObject(
                    job,
                    JobObjectExtendedLimitInformation,
                    &info as *const _ as *const core::ffi::c_void,
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                ) == 0
                {
                    return Err(fail(child, "SetInformationJobObject"));
                }
                if AssignProcessToJobObject(job, child.as_raw_handle() as windows_sys::Win32::Foundation::HANDLE) == 0 {
                    return Err(fail(child, "AssignProcessToJobObject"));
                }
                // Resume the (only) thread of the suspended process.
                let snap = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
                if snap == INVALID_HANDLE_VALUE {
                    return Err(fail(child, "CreateToolhelp32Snapshot"));
                }
                let mut entry: THREADENTRY32 = std::mem::zeroed();
                entry.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;
                let mut resumed = 0;
                let mut more = Thread32First(snap, &mut entry) != 0;
                while more {
                    if entry.th32OwnerProcessID == child.id() {
                        let t = OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID);
                        if !t.is_null() {
                            if ResumeThread(t) != u32::MAX {
                                resumed += 1;
                            }
                            CloseHandle(t);
                        }
                    }
                    more = Thread32Next(snap, &mut entry) != 0;
                }
                CloseHandle(snap);
                if resumed == 0 {
                    return Err(fail(child, "ResumeThread"));
                }
                Ok(tree)
            }
        }
        #[cfg(unix)]
        {
            let _ = label;
            Ok(ProcessTree {
                group: child.id() as i32,
                #[cfg(target_os = "linux")]
                root: linux_tree::Pidfd::open(child.id() as i32),
                #[cfg(target_os = "linux")]
                cancel: std::sync::Mutex::new(None),
            })
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = (child, label);
            Ok(ProcessTree {})
        }
    }

    pub(crate) fn kill(&self) {
        #[cfg(windows)]
        if !self.job.is_null() {
            // SAFETY: the job handle is ours and open until `drop`.
            unsafe { windows_sys::Win32::System::JobObjects::TerminateJobObject(self.job, 1) };
        }
        #[cfg(target_os = "linux")]
        {
            // The supervisor ends its tree once the pipe closes, then exits as the tool did (its
            // status is the decoder's). Given a moment for that; if it is stuck, the walk from it
            // (everything the tool started is in its tree) ends the lot.
            let closed = self.cancel.lock().unwrap_or_else(|e| e.into_inner()).take();
            if let Some(root) = &self.root {
                if closed.is_some() {
                    drop(closed);
                    root.exited(Duration::from_secs(2));
                }
                linux_tree::kill(root, self.group, self.group, Duration::from_secs(2));
                return;
            }
            if closed.is_some() {
                // No pidfd (an old kernel): the same moment for the supervisor, watched without
                // reaping it (it stays our child for `Child::wait`), before the group kill.
                drop(closed);
                let until = Instant::now() + Duration::from_secs(2);
                while Instant::now() < until {
                    // SAFETY: waitid(2) on our own child, WNOWAIT (left to be reaped).
                    let exited = unsafe {
                        let mut info: libc::siginfo_t = std::mem::zeroed();
                        libc::waitid(
                            libc::P_PID,
                            self.group as libc::id_t,
                            &mut info,
                            libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
                        ) == 0
                            && info.si_pid() != 0
                    };
                    if exited {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        }
        #[cfg(unix)]
        if self.group > 0 {
            // SAFETY: kill(2) on our child's process group (made with `process_group(0)`).
            unsafe { libc::kill(-self.group, libc::SIGKILL) };
        }
    }
}

impl Drop for ProcessTree {
    fn drop(&mut self) {
        self.kill();
        #[cfg(windows)]
        if !self.job.is_null() {
            // SAFETY: closing our own handle once (kill-on-close ends anything left).
            unsafe { windows_sys::Win32::Foundation::CloseHandle(self.job) };
        }
    }
}

/// The last bytes of a decoder's standard error (it may write any amount; only the end is
/// kept, in a fixed buffer).
const STDERR_TAIL: usize = 4096;

pub(crate) fn drain_tail(mut r: impl Read) -> Vec<u8> {
    let mut tail: std::collections::VecDeque<u8> = std::collections::VecDeque::with_capacity(STDERR_TAIL);
    let mut buf = [0u8; 8192];
    loop {
        match r.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                for &b in &buf[..n] {
                    if tail.len() == STDERR_TAIL {
                        tail.pop_front();
                    }
                    tail.push_back(b);
                }
            }
        }
    }
    tail.into_iter().collect()
}

/// Waits for a helper thread at most `limit`; a thread still blocked then is left behind
/// (its process tree is already dead, so it ends on its own).
fn join_within<T>(h: std::thread::JoinHandle<T>, limit: Duration) -> Option<T> {
    let until = Instant::now() + limit;
    while !h.is_finished() {
        if Instant::now() > until {
            return None;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    h.join().ok()
}

/// Bytes in a folder, all levels (staging watch).
fn dir_bytes(dir: &Path) -> u64 {
    let mut total = 0u64;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            match e.file_type() {
                Ok(t) if t.is_dir() => stack.push(e.path()),
                Ok(_) => total = total.saturating_add(e.metadata().map_or(0, |m| m.len())),
                Err(_) => {}
            }
        }
    }
    total
}

/// Free bytes on the volume holding `dir`, or `None` when it cannot be asked.
pub fn free_bytes(dir: &Path) -> Option<u64> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let c = std::ffi::CString::new(dir.as_os_str().as_bytes()).ok()?;
        // SAFETY: statvfs(3) fills the zeroed structure for a NUL-terminated path.
        let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
        // SAFETY: as above; `st` outlives the call.
        if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
            return None;
        }
        Some((st.f_bavail as u64).saturating_mul(st.f_frsize as u64))
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        let wide: Vec<u16> = dir.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
        let mut free = 0u64;
        // SAFETY: a NUL-terminated wide path and an out pointer to a u64; the others may be null.
        let ok = unsafe {
            windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(
                wide.as_ptr(),
                &mut free,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        (ok != 0).then_some(free)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = dir;
        None
    }
}

/// What one decode may use on disk.
#[derive(Clone, Debug, Default)]
pub struct Limits {
    /// The most bytes a tool may put in its staging folder during a run; it is stopped past
    /// this (`None`: the frames it may write, as [`staging_budget`]).
    pub staging_bytes: Option<u64>,
    /// Free space to assume instead of asking the system (tests).
    pub free_bytes: Option<u64>,
}

/// Bytes a 16-bit RGB TIFF of `w × h` takes, with the reference's 1 MiB allowance for headers.
fn tiff_bytes(w: u32, h: u32) -> u64 {
    w as u64 * h as u64 * 6 + (1 << 20)
}

/// What a tool may write into staging: its frames, or the whole clip for tools that write it
/// regardless of the range (REDline), with an eighth more for headers and rounding.
pub fn staging_budget(job: &Job, total: u64) -> u64 {
    let frames = job.count.max(total).max(1);
    let b = tiff_bytes(job.width, job.height).saturating_mul(frames);
    b.saturating_add(b / 8)
}

/// The reference's check before staging (`_require_free_space`): the frames plus 512 MiB.
fn require_free_space(dir: &Path, needed: u64, what: &str, free: Option<u64>) -> Result<()> {
    let Some(free) = free.or_else(|| free_bytes(dir)) else { return Ok(()) };
    let margin = 512u64 << 20;
    if free < needed.saturating_add(margin) {
        let gib = (1u64 << 30) as f64;
        return Err(Error::Decoder(format!(
            "Not enough free disk space for {what}: it needs about {:.1} GB in {}, and {:.1} GB is free. Free some space, or shorten the export range.",
            needed.saturating_add(margin) as f64 / gib,
            dir.display(),
            free as f64 / gib
        )));
    }
    Ok(())
}

/// A new private folder under `parent` (never one that exists: two decodes, in any engine or
/// process, never share one).
pub fn staging_dir(parent: &Path) -> Result<PathBuf> {
    static SERIAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    std::fs::create_dir_all(parent).map_err(|e| Error::Decoder(format!("Cannot make {}: {e}", parent.display())))?;
    for _ in 0..1000 {
        let n = SERIAL.fetch_add(1, Ordering::Relaxed);
        let d = parent.join(format!(".splice-raw-{}-{n}", std::process::id()));
        match std::fs::create_dir(&d) {
            Ok(()) => return Ok(d),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(Error::Decoder(format!("Cannot make {}: {e}", d.display()))),
        }
    }
    Err(Error::Decoder(format!("Cannot make a staging folder in {}", parent.display())))
}

/// Starts `cmd` so that nothing of it outlives its [`ProcessTree`], nor this process.
pub(crate) fn spawn_contained(cmd: &mut Command, label: &str) -> Result<(std::process::Child, ProcessTree)> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    // Linux: the tool runs under a supervisor of its own ([`supervisor`]), told to end the tree
    // when our end of this pipe closes.
    #[cfg(target_os = "linux")]
    let cancel_pipe = {
        use std::os::fd::FromRawFd;
        use std::os::unix::process::CommandExt;
        let mut fds = [0i32; 2];
        // SAFETY: pipe2(2) into a local array.
        if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
            return Err(Error::Decoder(format!("Could not start {label}: {}", std::io::Error::last_os_error())));
        }
        // SAFETY: both descriptors are new and ours.
        let (read, write) =
            unsafe { (std::os::fd::OwnedFd::from_raw_fd(fds[0]), std::os::fd::OwnedFd::from_raw_fd(fds[1])) };
        let read_fd = fds[0];
        // SAFETY: `split` makes only async-signal-safe system calls (see `supervisor`).
        unsafe {
            cmd.pre_exec(move || supervisor::split(read_fd));
        }
        (read, write)
    };
    #[cfg(windows)]
    {
        // Suspended until it is in its job object (`ProcessTree::adopt`).
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::{CREATE_NO_WINDOW, CREATE_SUSPENDED};
        cmd.creation_flags(CREATE_SUSPENDED | CREATE_NO_WINDOW);
    }
    let mut child = cmd.spawn().map_err(|e| Error::Decoder(format!("Could not start {label}: {e}")))?;
    #[allow(unused_mut)]
    let mut tree = ProcessTree::adopt(&mut child, label)?;
    #[cfg(target_os = "linux")]
    {
        let (read, write) = cancel_pipe;
        drop(read);
        tree.cancel = std::sync::Mutex::new(Some(write));
    }
    Ok((child, tree))
}

/// Whether one of the flags is set.
fn stopped(cancel: &[Cancel]) -> bool {
    cancel.iter().any(|c| c.load(Ordering::Relaxed))
}

/// Runs a decoder to completion, polling `cancel`; with `stdout_frames`, reads that many
/// frames of that many bytes from its standard output. With `watch`, the staging folder is
/// measured while it runs and the tool is stopped once it holds more than the budget.
fn run(
    argv: &[String],
    label: &str,
    timeout: Duration,
    cancel: &[Cancel],
    stdout_frames: Option<(usize, u64)>,
    watch: Option<(&Path, u64)>,
) -> Result<Vec<RgbFrame>> {
    let Some((exe, args)) = argv.split_first() else { return Err(Error::Decoder("no decoder".into())) };
    let mut cmd = Command::new(exe);
    cmd.args(args).stdin(Stdio::null()).stderr(Stdio::piped()).stdout(if stdout_frames.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    });
    let (mut child, tree) = spawn_contained(&mut cmd, label)?;
    let stderr = child.stderr.take().map(|e| std::thread::spawn(move || drain_tail(e)));
    let deadline = Instant::now() + timeout;
    let mut frames = Vec::new();
    let mut outcome: Result<()> = Ok(());
    let mut reader = None;
    if let Some((frame_bytes, count)) = stdout_frames {
        // Read on another thread so cancelling and the deadline are checked while it blocks.
        let mut out = child.stdout.take().expect("piped");
        let (tx, rx) = std::sync::mpsc::sync_channel::<std::io::Result<Vec<u8>>>(2);
        reader = Some(std::thread::spawn(move || {
            for _ in 0..count {
                let mut buf = vec![0u8; frame_bytes];
                let mut got = 0;
                while got < frame_bytes {
                    match out.read(&mut buf[got..]) {
                        Ok(0) => break,
                        Ok(n) => got += n,
                        Err(e) => {
                            let _ = tx.send(Err(e));
                            return;
                        }
                    }
                }
                buf.truncate(got);
                let short = got < frame_bytes;
                if tx.send(Ok(buf)).is_err() || short {
                    return;
                }
            }
        }));
        let mut i = 0u64;
        while i < count {
            if stopped(cancel) {
                outcome = Err(Error::Cancelled);
                break;
            }
            if Instant::now() > deadline {
                outcome = Err(Error::Decoder(format!("{label} did not finish within {} s", timeout.as_secs())));
                break;
            }
            match rx.recv_timeout(Duration::from_millis(50)) {
                Ok(Ok(buf)) if buf.len() == frame_bytes => {
                    let rgb = buf.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
                    frames.push(rgb);
                    i += 1;
                }
                Ok(Ok(buf)) => {
                    outcome = Err(Error::Decoder(format!(
                        "{label} delivered {i} of {count} frames (frame {i} was {} of {frame_bytes} bytes)",
                        buf.len()
                    )));
                    break;
                }
                Ok(Err(e)) => {
                    outcome = Err(Error::Decoder(format!("{label}: {e}")));
                    break;
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    outcome = Err(Error::Decoder(format!(
                        "{label} delivered {i} of {count} frames (frame {i} was 0 of {frame_bytes} bytes)"
                    )));
                    break;
                }
            }
        }
        // Kill the tree before the reader goes: once the channel closes, the reader closes the
        // pipe and the decoder may die of it first, orphaning its helpers before the walk.
        if outcome.is_err() {
            tree.kill();
        }
        drop(rx);
    }
    let mut last_watch = Instant::now();
    let status = loop {
        if outcome.is_err() {
            tree.kill();
            let _ = child.kill();
            break child.wait().ok();
        }
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) => {}
            Err(_) => break None,
        }
        if stopped(cancel) {
            outcome = Err(Error::Cancelled);
            continue;
        }
        if Instant::now() > deadline {
            outcome = Err(Error::Decoder(format!("{label} did not finish within {} s", timeout.as_secs())));
            continue;
        }
        if let Some((dir, budget)) = watch
            && last_watch.elapsed() >= Duration::from_millis(100)
        {
            last_watch = Instant::now();
            let used = dir_bytes(dir);
            if used > budget {
                outcome = Err(Error::Decoder(format!(
                    "{label} wrote {} MB into its staging folder, more than the {} MB its frames need; it was stopped",
                    used >> 20,
                    budget >> 20
                )));
                continue;
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    // Anything the tool left running goes too (a descendant holding a pipe included).
    drop(tree);
    if let Some(r) = reader {
        let _ = join_within(r, Duration::from_secs(5));
    }
    let detail = stderr.and_then(|h| join_within(h, Duration::from_secs(5))).unwrap_or_default();
    let detail = String::from_utf8_lossy(&detail[detail.len().saturating_sub(400)..]).into_owned();
    // A tool that failed says why on standard error: that beats "delivered 0 of N frames".
    if let (Err(Error::Decoder(m)), Some(st)) = (&outcome, status)
        && m.contains(" delivered ")
        && !st.success()
        && st.code().is_some()
    {
        return Err(failure(label, st, &detail));
    }
    outcome?;
    if let Some(s) = status
        && !s.success()
    {
        return Err(failure(label, s, &detail));
    }
    Ok(frames.into_iter().map(|rgb| RgbFrame { width: 0, height: 0, rgb }).collect())
}

/// Decodes a job's frames (`count` of them; a still is decoded once and held by the caller).
/// `frame_paths`: the files of a compressed-DNG sequence's window, which `dcraw_emu` develops
/// one by one. The tool's TIFFs go to a new private folder under `staging_parent`, removed
/// afterwards; before it starts, the volume must have room for them (the reference's check),
/// and while it runs the folder may not grow past [`staging_budget`]. Any flag of `cancel` ends it.
pub fn decode(
    job: &Job,
    staging_parent: &Path,
    total: u64,
    still: bool,
    frame_paths: Option<&[PathBuf]>,
    cancel: &[Cancel],
    limits: &Limits,
) -> Result<Vec<RgbFrame>> {
    let tool = Tool::of(&job.exe);
    let label = match tool {
        Tool::Contract => {
            format!("RAW decoder {}", job.exe.file_name().map(|n| n.to_string_lossy()).unwrap_or_default())
        }
        _ => job.exe.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
    };
    let timeout = Duration::from_secs(600.max(job.count / 24 * 60));
    if tool == Tool::Contract {
        let frame_bytes = job.width as usize * job.height as usize * 6;
        let frames =
            run(&argv(tool, job, staging_parent), &label, timeout, cancel, Some((frame_bytes, job.count)), None)?;
        return Ok(frames.into_iter().map(|f| RgbFrame { width: job.width, height: job.height, rgb: f.rgb }).collect());
    }
    let dcraw_paths = frame_paths.filter(|_| tool == Tool::DcrawEmu);
    let hold = (tool == Tool::DcrawEmu && frame_paths.is_none()) || (still && frame_paths.is_none());
    let written = match dcraw_paths {
        Some(p) => p.len() as u64,
        None if hold => 1,
        None => job.count,
    };
    std::fs::create_dir_all(staging_parent)
        .map_err(|e| Error::Decoder(format!("Cannot make {}: {e}", staging_parent.display())))?;
    let what = format!("{}'s 16-bit TIFF frames", tool.name());
    require_free_space(
        staging_parent,
        tiff_bytes(job.width, job.height).saturating_mul(written),
        &what,
        limits.free_bytes,
    )?;
    let staging = staging_dir(staging_parent)?;
    let budget = limits.staging_bytes.unwrap_or_else(|| staging_budget(job, total));
    let result = (|| {
        if let Some(paths) = dcraw_paths {
            for (i, frame) in paths.iter().enumerate() {
                if stopped(cancel) {
                    return Err(Error::Cancelled);
                }
                let one = Job { source: resolve_path(frame), start: 0, count: 1, ..job.clone() };
                let mut a = argv(tool, &one, &staging);
                if let Some(z) = a.iter().position(|x| x == "-Z") {
                    a[z + 1] = staging.join(format!("frame.{i:07}.tiff")).display().to_string();
                }
                run(&a, &label, timeout, cancel, None, Some((&staging, budget)))?;
            }
        } else {
            let (start, count) = if hold { (0, 1) } else { (job.start, job.count) };
            let a = argv(tool, &Job { start, count, ..job.clone() }, &staging);
            run(&a, &label, timeout, cancel, None, Some((&staging, budget)))?;
        }
        let mut files = staged_frames(&staging);
        let exe = job.exe.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if let Some(paths) = dcraw_paths
            && files.len() != paths.len()
        {
            return Err(Error::Decoder(format!("{exe} developed {} of {} frames", files.len(), paths.len())));
        }
        if hold {
            files.truncate(1);
        } else if dcraw_paths.is_none() {
            let (start, count) = (job.start as usize, job.count as usize);
            if files.len() == count {
            } else if files.len() as u64 >= total && start + count <= files.len() {
                files = files[start..start + count].to_vec();
            } else {
                return Err(Error::Decoder(format!(
                    "{exe} wrote {} frames; the export needs source frames {}-{} of {total}",
                    files.len(),
                    start,
                    start + count - 1
                )));
            }
        }
        if files.is_empty() {
            return Err(Error::Decoder("The RAW decoder produced no frames".into()));
        }
        files.iter().map(|f| read_rgb_tiff(f)).collect()
    })();
    let _ = std::fs::remove_dir_all(&staging);
    result
}

/// The frame files a tool wrote, in name order (`_staged_frames`).
pub fn staged_frames(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.is_file() && [".tif", ".tiff", ".dpx", ".png"].contains(&ext_of(&p).as_str()) {
                out.push(p);
            }
        }
    }
    out.sort();
    out
}

struct RgbTags;
impl crate::tiff::TagPolicy for RgbTags {
    fn limit(&self, tag: u16) -> Option<usize> {
        match tag {
            256 | 257 | 258 | 259 | 262 | 277 | 278 | 284 | 339 => Some(64),
            273 | 279 => Some(65536),
            _ => None,
        }
    }
}

/// Reads an uncompressed 8- or 16-bit RGB TIFF (what REDline, art-cmd and dcraw_emu stage).
pub fn read_rgb_tiff(path: &Path) -> Result<RgbFrame> {
    use crate::tiff::{int_list, scalar_int};
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    if crate::vendor::ext_of(path) != ".tif" && crate::vendor::ext_of(path) != ".tiff" {
        return Err(Error::Unsupported(format!(
            "{name}: Splice reads a RAW decoder's TIFF frames, not {}",
            ext_of(path)
        )));
    }
    // A 16384 × 16384 16-bit RGBA frame and its header, at most.
    const MAX_TIFF_BYTES: u64 = 2 << 30;
    let data = crate::dng::read_bounded(path, MAX_TIFF_BYTES)?
        .map_err(|_| Error::Unsupported(format!("{name} is larger than Splice reads")))?;
    let mut r = crate::tiff::Reader::new(&data, &name, RgbTags)?;
    let (ifd, _) = r.read_ifd(r.first_ifd)?;
    let w = scalar_int(&ifd, 256, &name, false)?.unwrap_or(0);
    let h = scalar_int(&ifd, 257, &name, false)?.unwrap_or(0);
    let bits = scalar_int(&ifd, 258, &name, true)?.unwrap_or(8);
    let compression = scalar_int(&ifd, 259, &name, false)?.unwrap_or(1);
    let spp = scalar_int(&ifd, 277, &name, false)?.unwrap_or(1);
    let planar = scalar_int(&ifd, 284, &name, false)?.unwrap_or(1);
    if !(1..=16384).contains(&w) || !(1..=16384).contains(&h) || w * h > 64_000_000 {
        return Err(Error::Malformed(format!("{name} has unsupported dimensions ({w}x{h})")));
    }
    if compression != 1 || !(spp == 3 || spp == 4) || !(bits == 8 || bits == 16) || planar != 1 {
        return Err(Error::Unsupported(format!(
            "{name}: Splice reads uncompressed 8- or 16-bit RGB TIFF frames (this one: compression {compression}, {spp} samples of {bits} bits)"
        )));
    }
    let offsets = int_list(&ifd, 273, &name)?;
    let counts = int_list(&ifd, 279, &name)?;
    let rps = scalar_int(&ifd, 278, &name, false)?.filter(|v| *v > 0).unwrap_or(h);
    let bps = (bits / 8) as usize;
    let row = w as usize * spp as usize * bps;
    let mut bytes = Vec::with_capacity(row * h as usize);
    let mut rows_left = h as usize;
    for (i, &off) in offsets.iter().enumerate() {
        let rows = (rps as usize).min(rows_left);
        let len = counts.get(i).copied().unwrap_or((rows * row) as i64).min((rows * row) as i64);
        let seg = data
            .get(off.max(0) as usize..(off.max(0) + len.max(0)) as usize)
            .filter(|_| off >= 0 && len >= 0)
            .ok_or_else(|| Error::Malformed(format!("{name}: strip offset out of bounds")))?;
        bytes.extend_from_slice(seg);
        rows_left -= rows;
        if rows_left == 0 {
            break;
        }
    }
    if bytes.len() < row * h as usize {
        return Err(Error::Malformed(format!("{name} holds less picture than its size")));
    }
    let little = r.endian == crate::tiff::Endian::Little;
    let mut rgb = Vec::with_capacity(w as usize * h as usize * 3);
    for px in bytes.chunks_exact(spp as usize * bps).take(w as usize * h as usize) {
        for c in 0..3 {
            rgb.push(if bps == 1 {
                px[c] as u16 * 257
            } else if little {
                u16::from_le_bytes([px[2 * c], px[2 * c + 1]])
            } else {
                u16::from_be_bytes([px[2 * c], px[2 * c + 1]])
            });
        }
    }
    Ok(RgbFrame { width: w as u32, height: h as u32, rgb })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validation_refuses_interpreters_metacharacters_and_relative_paths() {
        let err = |v: &str| validate_decoder_path("r3d", v).unwrap_err().to_string();
        // Every platform.
        assert!(err("REDline").contains("absolute"));
        assert!(err("tools/../REDline").contains("absolute"));
        assert!(err("a;b").contains("disallowed characters"));
        for device in
            [r"\\?\C:\tools\REDline.exe", r"\\.\pipe\x", "//?/C:/tools/REDline.exe", "//./C:/x.exe", r"\??\C:\x.exe"]
        {
            assert!(err(device).contains("device path"), "{device}: {}", err(device));
        }
        assert!(validate_decoder_path("cinemadng", "/x").unwrap_err().to_string().contains("Unknown or built-in"));
        assert_eq!(validate_decoder_path("r3d", "  ").unwrap(), None);
        for name in ["python3.12w", "BASH.EXE", "pwsh.exe", "PowerShell.EXE", "cmd.exe", "node", "busybox"] {
            assert!(interpreter(name), "{name}");
        }
        assert!(!interpreter("REDline") && !interpreter("art-cmd.exe") && !interpreter("dcraw_emu"));
        assert!(traversal(r"/opt/red/..\REDline") && traversal("C:/tools/../x.exe") && !traversal("/opt/..red/x"));
        assert_eq!(file_name_any(r"C:\Windows\System32\cmd.exe"), "cmd.exe");
        // A `~` is in every Windows short name; elsewhere it is refused as the reference does.
        assert!(!shell_meta_on(true, r"C:\Users\SOMEON~1\a~b\REDline.exe") && shell_meta_on(false, "~/REDline"));
        for c in ";&|$`<>{}[]*?\r\n\0".chars() {
            assert!(shell_meta_on(true, &format!("a{c}b")) && shell_meta_on(false, &format!("a{c}b")), "{c:?}");
        }
        if cfg!(windows) {
            assert!(err(r"C:\Users\SOMEON~1\REDline.exe").contains("regular file"));
            assert!(err(r"C:\TOOLS~1\python.exe").contains("not a RAW decoder"));
            // A short name does not hide an interpreter: its long one is looked at, too.
            let short = r"C:\Windows\System32\WINDOW~1\v1.0\POWERS~1.EXE";
            if Path::new(short).is_file() {
                assert!(err(short).contains("not a RAW decoder"), "{}", err(short));
                assert!(usable(short).is_none());
            }
            assert!(err(r"C:\tools\..\x.exe").contains("traversal"));
            assert!(err("C:/tools/../x.exe").contains("traversal"));
            assert!(err(r"\\server\share\..\x.exe").contains("traversal"));
            assert!(err(r"\tools\REDline.exe").contains("absolute"), "root-relative");
            assert!(err(r"C:tools\REDline.exe").contains("absolute"), "drive-relative");
            assert!(err(r"C:\Windows\System32\cmd.exe").contains("not a RAW decoder"));
            assert!(err("C:/Python312/python.exe").contains("not a RAW decoder"));
            assert!(err(r"C:\tools\a&b.exe").contains("disallowed characters"));
            // Parentheses are allowed ("Program Files (x86)"): this one fails only for not existing.
            assert!(err(r"C:\Program Files (x86)\RED\REDline.exe").contains("regular file"));
        } else {
            assert!(err("/usr/bin/../bin/x").contains("traversal"));
            assert!(err(r"/opt/red/..\REDline").contains("traversal"));
            assert!(err("/usr/bin/python3").contains("not a RAW decoder"));
            assert!(err("/proc/self/exe").contains("not a RAW decoder"));
            assert!(err("/usr/bin/a;b").contains("disallowed characters"));
            assert!(err("/opt/red~1/REDline").contains("disallowed characters"));
            assert!(err(r"C:\tools\..\x.exe").contains("absolute"), "not absolute on Unix");
            assert!(err("/opt/RED (x86)/REDline").contains("regular file"));
        }
    }

    #[test]
    fn argv_matches_the_reference() {
        let s = RawSettings::normalize(
            Some(&crate::settings::RawSettingsInput {
                decode_using: Some("clip".into()),
                iso: Some(1600.0),
                exposure: Some(1.0),
                ..Default::default()
            }),
            RawFormat::R3d,
            None,
        )
        .unwrap();
        let job = Job {
            exe: "/opt/red/bin/REDline".into(),
            source: "/clips/A001.R3D".into(),
            art_input: None,
            settings: s.clone(),
            quality: crate::settings::Debayer::Full,
            start: 12,
            count: 6,
            width: 64,
            height: 48,
        };
        let a = argv(Tool::RedLine, &job, Path::new("/stage"));
        let tail: Vec<&str> = a[1..].iter().map(String::as_str).collect();
        assert_eq!(
            tail,
            [
                "--i",
                "/clips/A001.R3D",
                "--outDir",
                "/stage",
                "--o",
                "frame",
                "--format",
                "1",
                "--res",
                "1",
                "--start",
                "12",
                "--frameCount",
                "6",
                "--colorSpace",
                "25",
                "--gammaCurve",
                "34",
                "--iso",
                "1600",
                "--kelvin",
                "5600",
                "--tint",
                "0.00",
                "--exposure",
                "1.000"
            ]
        );
        let d = argv(Tool::DcrawEmu, &Job { exe: "/usr/bin/dcraw_emu".into(), ..job.clone() }, Path::new("/s"));
        assert_eq!(&d[1..8], ["-6", "-T", "-W", "-w", "-b", "4.000000", "-o"]);
        assert_eq!(unapplied(Tool::DcrawEmu, &s, &["kelvin", "iso"]), ["kelvin"]);
    }

    /// The standard-error tail keeps exactly its cap, the last bytes, however much is written.
    #[test]
    fn standard_error_keeps_only_its_tail() {
        let mut stream = std::io::repeat(b'x').take(3 << 20).chain(&b"licence expired"[..]);
        let tail = drain_tail(&mut stream);
        assert_eq!(tail.len(), STDERR_TAIL);
        assert!(tail.ends_with(b"licence expired"));
        assert!(tail[..STDERR_TAIL - 15].iter().all(|&b| b == b'x'));
    }

    #[test]
    fn rgb_tiffs_round_trip() {
        let dir = crate::fixtures::scratch_dir("rgbtiff");
        let rgb: Vec<u16> = (0..4 * 3 * 3).map(|i| i as u16 * 1000).collect();
        let p = dir.join("frame.0000001.tif");
        std::fs::write(&p, crate::fixtures::rgb_tiff(4, 3, &rgb, 16)).unwrap();
        let f = read_rgb_tiff(&p).unwrap();
        assert_eq!((f.width, f.height), (4, 3));
        assert_eq!(f.rgb, rgb);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
