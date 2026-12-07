//! The copies of Resolve library projects kept as they were opened (the Resolve save seeds from
//! them: [`crate::interchange::kept_original`]), bounded: at startup a copy no project refers to
//! any more (a recent project, an autosave, the open document) goes once it is older than
//! [`KEEP_DAYS`], and the folder is held under [`KEEP_CAP`] bytes by removing the oldest copies
//! no project refers to. A copy a project refers to is never removed. Help > About shows the
//! folder and its size.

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
        match name.strip_suffix(".db") {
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
/// the cap). Leftovers of an interrupted copy older than a day go too.
pub fn prune(folder: &Path, referenced: &HashSet<String>, now: SystemTime, max_age: Duration, cap: u64) -> Pruned {
    let (mut kept, stray) = listing(folder);
    let mut removed = Vec::new();
    let age = |t: SystemTime| now.duration_since(t).unwrap_or_default();
    for (p, t) in stray {
        if age(t) > Duration::from_secs(86_400) && std::fs::remove_file(&p).is_ok() {
            removed.push(p);
        }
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

/// The Resolve projects these project files refer to (unreadable files refer to none).
pub fn references_of(files: &[PathBuf]) -> HashSet<String> {
    let mut out = HashSet::new();
    for f in files {
        // A project file is JSON; anything far larger is not one Splice reads.
        if std::fs::metadata(f).is_ok_and(|m| m.len() < 256 << 20)
            && let Ok(text) = std::fs::read_to_string(f)
            && let Ok(v) = serde_json::from_str::<serde_json::Value>(&text)
        {
            references_in(&v, &mut out);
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
    /// The Resolve projects referred to now: recent projects, autosaves and the open document.
    pub fn kept_references(&self) -> HashSet<String> {
        let mut files: Vec<PathBuf> = self.prefs.recent.clone();
        if let Ok(rd) = std::fs::read_dir(&self.doc.autosave_dir) {
            files.extend(rd.flatten().map(|e| e.path()).filter(|p| p.is_file()));
        }
        let mut refs = references_of(&files);
        let doc = splice_model::migrate::export_reference(self.doc.project());
        references_in(&doc, &mut refs);
        refs
    }

    /// The startup prune of the kept Resolve projects (see the module documentation).
    pub fn prune_kept(&mut self) -> Pruned {
        let refs = self.kept_references();
        let p = prune(
            &self.resolve_originals(),
            &refs,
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
        let p = prune(&dir, &refs, SystemTime::now(), Duration::from_secs(30 * 86_400), 10_000);
        assert!(referenced_old.exists() && !unreferenced_old.exists() && !stray.exists() && other.exists());
        assert_eq!(p.removed.len(), 2);
        assert_eq!(p.left, Usage { files: 3, bytes: 700, referenced: 1 });
        // Over the cap: the oldest unreferenced copy goes first; a referenced one never does.
        let p = prune(&dir, &refs, SystemTime::now(), Duration::from_secs(30 * 86_400), 450);
        assert!(!unreferenced_new.exists() && unreferenced_newer.exists() && referenced_old.exists());
        assert_eq!(p.left.bytes, 400);
        let p = prune(&dir, &refs, SystemTime::now(), Duration::from_secs(30 * 86_400), 10);
        assert!(referenced_old.exists() && !unreferenced_newer.exists());
        assert_eq!(p.left, Usage { files: 1, bytes: 100, referenced: 1 });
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
