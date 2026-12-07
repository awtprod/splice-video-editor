//! Every log call in the native crates that names a file, a folder or a user's text does so
//! through `splice_media::redact::Redacted` (its file name only): what is logged ends up in
//! crash reports, which are pasted into public bug reports. This reads the sources and fails on
//! a log macro that formats a path, or a media item's or project's name, any other way.

use std::path::{Path, PathBuf};

/// What gives away a path or a user's text inside a log call.
const FORBIDDEN: &[&str] = &[
    ".display()",
    "to_string_lossy",
    "{path",
    "{dir",
    "{file",
    "{folder",
    "media.name",
    "m.name",
    "project().name",
    "{label",
];

/// The log macro calls in `src`: (line number, the call's text).
fn log_calls(src: &str) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    for mac in ["trace!(", "debug!(", "info!(", "warn!(", "error!("] {
        let mut from = 0;
        while let Some(i) = src[from..].find(mac).map(|i| from + i) {
            from = i + mac.len();
            // `log::warn!(` or a bare `warn!(` (not `eprintln!(`, `my_warn!(`).
            let before = src[..i].chars().next_back();
            if before.is_some_and(|c| c.is_alphanumeric() || c == '_') {
                continue;
            }
            // The call's text up to its closing parenthesis (strings may hold parentheses).
            let mut depth = 0i32;
            let mut in_str = false;
            let mut escaped = false;
            let mut end = src.len();
            for (k, c) in src[i + mac.len() - 1..].char_indices() {
                if in_str {
                    match (escaped, c) {
                        (true, _) => escaped = false,
                        (false, '\\') => escaped = true,
                        (false, '"') => in_str = false,
                        _ => {}
                    }
                    continue;
                }
                match c {
                    '"' => in_str = true,
                    '(' => depth += 1,
                    ')' => {
                        depth -= 1;
                        if depth == 0 {
                            end = i + mac.len() - 1 + k + 1;
                            break;
                        }
                    }
                    _ => {}
                }
            }
            let line = src[..i].matches('\n').count() + 1;
            out.push((line, src[i..end].to_string()));
        }
    }
    out
}

/// Debug formatting a log call may use: values that hold no path or user text.
const DEBUG_ALLOWED: &[&str] = &["{stream:?}", "{MAX_DRAIN:?}"];

/// The names a command or an error with a path in it goes by when formatted as an argument.
const VALUE_NAMES: &[&str] = &["c", "cmd", "command", "label", "err"];

/// Whether `call` formats a value as Debug (`{x:?}`, `{:?}`) that is not known to be harmless:
/// a command, an error with a path in it, a path.
fn debug_formatting(call: &str) -> bool {
    let mut rest = call;
    while let Some(i) = rest.find(":?}") {
        let open = rest[..i].rfind('{').unwrap_or(0);
        let arg = &rest[open..i + 3];
        if !DEBUG_ALLOWED.contains(&arg) {
            return true;
        }
        rest = &rest[i + 3..];
    }
    false
}

/// Whether `call` formats a command (or the like) by name: `{c}`, `{cmd:?}`, `"{}", command`,
/// `format!("{c:?}")`.
fn formats_a_command(call: &str) -> bool {
    VALUE_NAMES.iter().any(|n| {
        call.contains(&format!("{{{n}}}"))
            || call.contains(&format!("{{{n}:?}}"))
            || call.contains(&format!(", {n})"))
            || call.contains(&format!(", {n},"))
            || call.contains(&format!(", &{n})"))
    })
}

/// The calls in `src` that give a path or a user's text away.
fn violations(src: &str) -> Vec<(usize, String)> {
    log_calls(src)
        .into_iter()
        .filter(|(_, call)| {
            // `redacted_debug` is the redacting formatter for commands and errors.
            let redacted = call.contains("Redacted") || call.contains("redacted_debug");
            !redacted
                && (FORBIDDEN.iter().any(|f| call.contains(f)) || debug_formatting(call) || formats_a_command(call))
        })
        .collect()
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            rust_files(&p, out);
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
}

#[test]
fn the_checker_finds_what_it_should() {
    let bad = r#"
        log::warn!("no copy of {} kept: {e}", path.display());
        warn!("{}: stream", media.name);
        log::info!("refused {label}: {e}");
        log::debug!("opened {path:?}");
        log::info!("refused {c:?}: {e}");
        log::info!("refused {}: {e}", cmd);
        log::warn!("could not open: {e:?}");
    "#;
    assert_eq!(violations(bad).len(), 7, "{:?}", violations(bad));
    let good = r#"
        log::warn!("no copy of {} kept: {e}", splice_media::redact::Redacted(path));
        log::info!("refused {kind}: {e}");
        eprintln!("{}", path.display());
        log::warn!("a (parenthesis) \" in a string {}", x);
        log::info!("refused {shown}: {e}");
        log::warn!("{}: audio stream {stream:?} requested", splice_media::redact::Redacted::name(&n));
        log::info!("refused {}: {e}", splice_media::redact::redacted_debug(&format!("{c:?}")));
    "#;
    assert!(violations(good).is_empty(), "{:?}", violations(good));
}

#[test]
fn no_log_call_formats_a_path_but_through_redacted() {
    let native = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut files = Vec::new();
    for e in std::fs::read_dir(native).unwrap().flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with("splice-") && e.path().join("src").is_dir() {
            rust_files(&e.path().join("src"), &mut files);
        }
    }
    assert!(files.len() > 50, "the native crates' sources were found: {}", files.len());
    let mut found = Vec::new();
    for f in &files {
        let src = std::fs::read_to_string(f).unwrap();
        for (line, call) in violations(&src) {
            found.push(format!("{}:{line}: {}", f.strip_prefix(native).unwrap().display(), call.replace('\n', " ")));
        }
    }
    assert!(found.is_empty(), "log calls that format a path without Redacted:\n{}", found.join("\n"));
}
