//! The copies of Resolve library projects kept as they were opened (the Resolve save seeds from
//! them: [`crate::interchange::kept_original`]), bounded: at startup a copy no project refers to
//! any more (a recent project, an autosave, the open document) goes once it is older than
//! [`KEEP_DAYS`], and the folder is held under [`KEEP_CAP`] bytes by removing the oldest copies
//! no project refers to. A copy a project refers to is never removed, and nothing is removed by
//! age or size while a recent project or an autosave cannot be read (a project on a drive that
//! is not plugged in may still need its copy). Help > About shows the folder and its size.
//!
//! The copies are the user's own projects: on Unix the folder is 0700 and each copy 0600
//! whatever the umask; on Windows the folder lives in the user's `%APPDATA%`, whose inherited
//! access list admits only that user (with SYSTEM and Administrators).

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// Unreferenced copies older than this go at startup.
pub const KEEP_DAYS: u64 = 30;
/// The folder is held under this many bytes (oldest unreferenced copies go first).
pub const KEEP_CAP: u64 = 2 << 30;

/// What the folder holds.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Usage {
    pub files: usize,
    pub bytes: u64,
    /// Copies a project refers to (never removed).
    pub referenced: usize,
}

/// Makes the kept-copies folder (and its parents), readable by the user alone.
pub fn private_folder(folder: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(folder)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Makes a kept copy readable and writable by the user alone.
pub fn private_file(file: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(not(unix))]
    let _ = file;
    Ok(())
}

/// What a prune did.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Pruned {
    pub removed: Vec<PathBuf>,
    pub left: Usage,
}

fn is_sha(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

/// A kept copy: its SHA-256, file, size and modification time.
type KeptCopy = (String, PathBuf, u64, SystemTime);

/// The kept copies (`<sha256>.db`) with size and age, and leftovers of an interrupted copy.
fn listing(folder: &Path) -> (Vec<KeptCopy>, Vec<(PathBuf, SystemTime)>) {
    let mut kept = Vec::new();
    let mut stray = Vec::new();
    let Ok(rd) = std::fs::read_dir(folder) else { return (kept, stray) };
    for e in rd.flatten() {
        let p = e.path();
        let Ok(m) = e.metadata() else { continue };
        if !m.is_file() {
            continue;
        }
        let modified = m.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        // `<sha256>.db` (a library project) or `<sha256>.drp` (a Resolve archive).
        match name.strip_suffix(".db").or_else(|| name.strip_suffix(".drp")) {
            Some(stem) if is_sha(stem) => kept.push((stem.to_string(), p, m.len(), modified)),
            // `resolve-<pid>-<n>.db`: a snapshot that was never renamed into place.
            Some(stem) if stem.starts_with("resolve-") => stray.push((p, modified)),
            _ => {}
        }
    }
    (kept, stray)
}

/// The folder's usage.
pub fn usage(folder: &Path, referenced: &HashSet<String>) -> Usage {
    let (kept, _) = listing(folder);
    Usage {
        files: kept.len(),
        bytes: kept.iter().map(|k| k.2).sum(),
        referenced: kept.iter().filter(|k| referenced.contains(&k.0)).count(),
    }
}

/// Removes copies no project refers to that are older than `max_age`, then the oldest of the
/// rest until the folder holds at most `cap` bytes (copies a project refers to stay, even over
/// the cap). With `unknown` (some project that may refer to a copy could not be read) no copy is
/// removed by age or size. Leftovers of an interrupted copy older than a day go either way;
/// copies made readable by others (an earlier version) are made the user's alone.
pub fn prune(
    folder: &Path,
    referenced: &HashSet<String>,
    unknown: bool,
    now: SystemTime,
    max_age: Duration,
    cap: u64,
) -> Pruned {
    let (mut kept, stray) = listing(folder);
    if folder.is_dir() {
        let _ = private_folder(folder);
        for k in &kept {
            let _ = private_file(&k.1);
        }
    }
    let mut removed = Vec::new();
    let age = |t: SystemTime| now.duration_since(t).unwrap_or_default();
    for (p, t) in stray {
        if age(t) > Duration::from_secs(86_400) && std::fs::remove_file(&p).is_ok() {
            removed.push(p);
        }
    }
    if unknown {
        return Pruned { left: usage(folder, referenced), removed };
    }
    kept.retain(|(sha, p, _, t)| {
        let gone = !referenced.contains(sha) && age(*t) > max_age && std::fs::remove_file(p).is_ok();
        if gone {
            removed.push(p.clone());
        }
        !gone
    });
    let mut total: u64 = kept.iter().map(|k| k.2).sum();
    if total > cap {
        let mut candidates: Vec<_> = kept.iter().filter(|k| !referenced.contains(&k.0)).cloned().collect();
        candidates.sort_by_key(|k| k.3);
        for (_, p, len, _) in candidates {
            if total <= cap {
                break;
            }
            if std::fs::remove_file(&p).is_ok() {
                total -= len;
                removed.push(p);
            }
        }
    }
    Pruned { left: usage(folder, referenced), removed }
}

/// The Resolve projects a project file was opened from (`resolveSource.sha256`, at any depth:
/// nested sequences too).
pub fn references_in(v: &serde_json::Value, out: &mut HashSet<String>) {
    match v {
        serde_json::Value::Object(m) => {
            if let Some(sha) = m.get("resolveSource").and_then(|s| s.get("sha256")).and_then(|s| s.as_str())
                && is_sha(sha)
            {
                out.insert(sha.to_string());
            }
            for x in m.values() {
                references_in(x, out);
            }
        }
        serde_json::Value::Array(a) => {
            for x in a {
                references_in(x, out);
            }
        }
        _ => {}
    }
}

/// What some projects refer to: the Resolve projects they name, and the files that could not be
/// read (missing, on a drive not plugged in, unreadable, not a project): those may refer to any.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct References {
    pub shas: HashSet<String>,
    pub unreadable: Vec<PathBuf>,
}

/// The Resolve projects these project files refer to.
pub fn references_of(files: &[PathBuf]) -> References {
    let mut out = References::default();
    for f in files {
        // A project file is JSON; anything far larger is not one Splice reads.
        let read = std::fs::metadata(f)
            .ok()
            .filter(|m| m.len() < 256 << 20)
            .and_then(|_| std::fs::read_to_string(f).ok())
            .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok());
        match read {
            Some(v) => references_in(&v, &mut out.shas),
            None => out.unreadable.push(f.clone()),
        }
    }
    out
}

/// Readable size.
pub fn size_text(bytes: u64) -> String {
    if bytes >= 1 << 30 {
        format!("{:.1} GB", bytes as f64 / (1u64 << 30) as f64)
    } else {
        format!("{:.1} MB", bytes as f64 / (1u64 << 20) as f64)
    }
}

impl crate::app::SpliceApp {
    /// The Resolve projects referred to now: recent projects, autosaves and the open document
    /// (with those that could not be read).
    pub fn kept_references(&self) -> References {
        let mut files: Vec<PathBuf> = self.prefs.recent.clone();
        let mut unlisted = None;
        match std::fs::read_dir(&self.doc.autosave_dir) {
            // (Only the autosaves: the marks and locks beside them refer to nothing.)
            Ok(rd) => files.extend(rd.flatten().map(|e| e.path()).filter(|p| {
                p.extension().is_some_and(|e| e.eq_ignore_ascii_case(crate::document::EXTENSION)) && p.is_file()
            })),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => unlisted = Some(self.doc.autosave_dir.clone()),
        }
        let mut refs = references_of(&files);
        refs.unreadable.extend(unlisted);
        // Every level of the project, the sequences around an open nest included.
        let levels: Vec<splice_model::ValidProject> = match self.doc.root_project() {
            Ok(root) => vec![root],
            Err(_) => {
                self.doc.nests.iter().map(|f| f.parent.project().clone()).chain([self.doc.project().clone()]).collect()
            }
        };
        for p in &levels {
            references_in(&splice_model::migrate::export_reference(p), &mut refs.shas);
        }
        refs
    }

    /// The startup prune of the kept Resolve projects (see the module documentation).
    pub fn prune_kept(&mut self) -> Pruned {
        let refs = self.kept_references();
        if !refs.unreadable.is_empty() {
            log::info!(
                "kept Resolve projects: none removed, {} project files could not be read ({})",
                refs.unreadable.len(),
                refs.unreadable
                    .iter()
                    .map(|p| splice_media::redact::Redacted(p).to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            );
        }
        let p = prune(
            &self.resolve_originals(),
            &refs.shas,
            !refs.unreadable.is_empty(),
            SystemTime::now(),
            Duration::from_secs(KEEP_DAYS * 86_400),
            KEEP_CAP,
        );
        if !p.removed.is_empty() {
            log::info!("removed {} kept Resolve project copies", p.removed.len());
        }
        p
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set_age(p: &Path, days: u64) {
        let t = SystemTime::now() - Duration::from_secs(days * 86_400);
        let f = std::fs::File::options().write(true).open(p).unwrap();
        f.set_modified(t).unwrap();
    }

    #[test]
    fn prune_keeps_referenced_copies_and_bounds_the_rest() {
        let dir = std::env::temp_dir().join(format!("splice-kept-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let sha = |c: char| c.to_string().repeat(64);
        let mk = |c: char, len: usize, days: u64| {
            let p = dir.join(format!("{}.db", sha(c)));
            std::fs::write(&p, vec![0u8; len]).unwrap();
            set_age(&p, days);
            p
        };
        let referenced_old = mk('a', 100, 90);
        let unreferenced_old = mk('b', 100, 90);
        let unreferenced_new = mk('c', 300, 1);
        let unreferenced_newer = mk('d', 300, 0);
        let stray = dir.join("resolve-1-0.db");
        std::fs::write(&stray, b"x").unwrap();
        set_age(&stray, 3);
        let other = dir.join("notes.txt");
        std::fs::write(&other, b"x").unwrap();
        let refs: HashSet<String> = [sha('a')].into_iter().collect();
        // Over the age: the unreferenced old one goes; the referenced one stays.
        let p = prune(&dir, &refs, false, SystemTime::now(), Duration::from_secs(30 * 86_400), 10_000);
        assert!(referenced_old.exists() && !unreferenced_old.exists() && !stray.exists() && other.exists());
        assert_eq!(p.removed.len(), 2);
        assert_eq!(p.left, Usage { files: 3, bytes: 700, referenced: 1 });
        // Over the cap: the oldest unreferenced copy goes first; a referenced one never does.
        let p = prune(&dir, &refs, false, SystemTime::now(), Duration::from_secs(30 * 86_400), 450);
        assert!(!unreferenced_new.exists() && unreferenced_newer.exists() && referenced_old.exists());
        assert_eq!(p.left.bytes, 400);
        let p = prune(&dir, &refs, false, SystemTime::now(), Duration::from_secs(30 * 86_400), 10);
        assert!(referenced_old.exists() && !unreferenced_newer.exists());
        assert_eq!(p.left, Usage { files: 1, bytes: 100, referenced: 1 });
        // A project that could not be read may refer to any copy: none goes by age or size.
        let unknown_old = mk('e', 100, 90);
        let p = prune(&dir, &refs, true, SystemTime::now(), Duration::from_secs(30 * 86_400), 10);
        assert!(unknown_old.exists() && p.removed.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn references_anywhere_in_a_project() {
        let s = "1".repeat(64);
        let v = serde_json::json!({"media": [{"nestedProject": {"resolveSource": {"sha256": s}}}], "resolveSource": {"sha256": "short"}});
        let mut out = HashSet::new();
        references_in(&v, &mut out);
        assert_eq!(out, [s].into_iter().collect());
    }
}
