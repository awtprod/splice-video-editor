//! A turnover written beside its destination and published as one step.
//!
//! The media and the AAF are written into a staging folder inside the destination folder (same
//! file system), as new files only. Publishing moves each one into place; a file already there (an
//! earlier turnover's) is first moved aside into the staging folder, so that if any move fails the
//! files published so far are taken back out and every earlier file is restored. A failure at any
//! point, before or during publishing, leaves the destination exactly as it was; only the staging
//! folder this attempt made is removed.
//!
//! A crash mid-publish (the process killed, the machine down) leaves the staging folder, named
//! `.splice-aaf-staging-*`, with the earlier files moved aside in it as `previous/<n>`. The next
//! export into the folder finds such folders and reports them, with the paths of the earlier
//! files they hold and where each was (the folder's `journal`), and changes nothing: it never
//! moves, removes or restores anything outside its own staging folder. A staging folder is
//! known to be live by a lock its export holds on its `lock` file for as long as it runs (an OS
//! lock: `flock` on Unix, `LockFileEx` on Windows, released when the process ends, however it
//! ends); a folder whose lock is held is never touched or reported.

use std::path::{Path, PathBuf};

fn io(path: &Path, e: std::io::Error) -> String {
    format!("{}: {e}", path.display())
}

pub struct Staging {
    /// The owner's lock on `root/lock`, held while this lives.
    _lock: std::fs::File,
    root: PathBuf,
    media: PathBuf,
    folder: PathBuf,
    media_folder: String,
    created_folder: bool,
    published: bool,
    /// Test hook: the `n`th move into place (1-based) fails.
    pub fail_publish_at: Option<usize>,
    /// Test hook: stop as a crash would before the `n`th move into place (nothing put back, the
    /// staging folder left).
    pub crash_publish_at: Option<usize>,
    /// Earlier exports' leftovers in the folder ([`leftovers`]), for the report.
    pub leftovers: Vec<String>,
}

impl Staging {
    /// A staging folder in `folder` (made if missing) for media going to `folder/media_folder`.
    pub fn new(folder: &Path, media_folder: &str) -> Result<Staging, String> {
        let created_folder = !folder.exists();
        std::fs::create_dir_all(folder).map_err(|e| io(folder, e))?;
        let leftovers = leftovers(folder);
        let seed = crate::ids::text(&crate::ids::random_seed());
        let root = folder.join(format!(".splice-aaf-staging-{}", &seed[..13]));
        std::fs::create_dir(&root).map_err(|e| io(&root, e))?;
        // Held until this is dropped or the process ends: the folder is live while it is held.
        let lock_path = root.join(LOCK);
        let lock = std::fs::OpenOptions::new()
            .create_new(true)
            .read(true)
            .write(true)
            .open(&lock_path)
            .map_err(|e| io(&lock_path, e))?;
        lock.lock().map_err(|e| io(&lock_path, e))?;
        let media = root.join("media");
        std::fs::create_dir(&media).map_err(|e| io(&media, e))?;
        std::fs::create_dir(root.join("previous")).map_err(|e| io(&root, e))?;
        Ok(Staging {
            _lock: lock,
            root,
            media,
            folder: folder.to_path_buf(),
            media_folder: media_folder.to_string(),
            created_folder,
            published: false,
            fail_publish_at: None,
            crash_publish_at: None,
            leftovers,
        })
    }

    /// Where a consolidated file is written while staged.
    pub fn media_file(&self, name: &str) -> PathBuf {
        self.media.join(name)
    }

    /// Where a consolidated file is published.
    pub fn published_media(&self, name: &str) -> PathBuf {
        self.folder.join(&self.media_folder).join(name)
    }

    /// Writes `data` as a new staged file (the AAF) and returns its path.
    pub fn stage_bytes(&self, name: &str, data: &[u8]) -> Result<PathBuf, String> {
        use std::io::Write;
        let path = self.root.join(name);
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).open(&path).map_err(|e| io(&path, e))?;
        f.write_all(data).and_then(|_| f.sync_all()).map_err(|e| io(&path, e))?;
        Ok(path)
    }

    /// Moves every `(staged, destination)` into place, all or none.
    pub fn publish(mut self, files: &[(PathBuf, PathBuf)]) -> Result<(), String> {
        // (destination, the earlier file moved aside, the folder made for it)
        let mut done: Vec<(PathBuf, Option<PathBuf>)> = Vec::new();
        let mut made_dirs: Vec<PathBuf> = Vec::new();
        let result = (|| -> Result<(), String> {
            for (n, (staged, destination)) in files.iter().enumerate() {
                if let Some(parent) = destination.parent()
                    && !parent.exists()
                {
                    std::fs::create_dir_all(parent).map_err(|e| io(parent, e))?;
                    made_dirs.push(parent.to_path_buf());
                }
                let existing = std::fs::symlink_metadata(destination).ok();
                if existing.as_ref().is_some_and(|m| !m.is_file()) {
                    return Err(format!("{} is in the way: it is not a file", destination.display()));
                }
                if self.crash_publish_at == Some(n + 1) {
                    return Err(CRASHED.to_string());
                }
                let previous = if existing.is_some() {
                    let aside = self.root.join("previous").join(n.to_string());
                    note(&self.root, n, destination);
                    std::fs::rename(destination, &aside).map_err(|e| io(destination, e))?;
                    Some(aside)
                } else {
                    None
                };
                done.push((destination.clone(), previous));
                if self.fail_publish_at == Some(n + 1) {
                    return Err(format!("simulated failure publishing {}", destination.display()));
                }
                place(staged, destination)?;
            }
            Ok(())
        })();
        if let Err(e) = result {
            if e == CRASHED {
                // The test hook's crash: nothing put back, the staging folder left (and no longer
                // locked, as after a real one).
                self.published = true;
                self.root = PathBuf::new();
                return Err(e);
            }
            for (destination, previous) in done.iter().rev() {
                let _ = std::fs::remove_file(destination);
                if let Some(p) = previous {
                    let _ = std::fs::rename(p, destination);
                }
            }
            for d in made_dirs.iter().rev() {
                let _ = std::fs::remove_dir(d);
            }
            return Err(e);
        }
        self.published = true;
        Ok(())
    }
}

/// Marks the test hook's crash ([`Staging::crash_publish_at`]).
const CRASHED: &str = "simulated crash while publishing";
/// The file in a staging folder its export holds locked while it runs.
const LOCK: &str = "lock";
/// The file in a staging folder noting where each earlier file moved aside came from, one
/// `<n>\t<destination>` line each (for the report only).
const JOURNAL: &str = "journal";

/// Notes, before the move, that the earlier file at `destination` goes to `previous/<n>` (best
/// effort: it only makes a later report clearer).
fn note(root: &Path, n: usize, destination: &Path) {
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(root.join(JOURNAL)) {
        let _ = writeln!(f, "{n}\t{}", destination.display()).and_then(|_| f.sync_all());
    }
}

/// Earlier exports' leftovers in `folder`, described for the report, changing nothing: each
/// `.splice-aaf-staging-*` folder (a real folder, not a link) whose lock no export holds, with the
/// earlier files it holds (`previous/<n>`) and, where its journal says, where each was. A folder
/// whose lock is held belongs to an export still running (this process's or another's, whatever
/// path it was opened by) and is left out.
pub fn leftovers(folder: &Path) -> Vec<String> {
    let mut notes = Vec::new();
    let Ok(entries) = std::fs::read_dir(folder) else { return notes };
    let mut found: Vec<PathBuf> = entries
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(".splice-aaf-staging-"))
        .map(|e| e.path())
        .filter(|p| std::fs::symlink_metadata(p).is_ok_and(|m| m.is_dir()))
        .collect();
    found.sort();
    for root in found {
        let lock = root.join(LOCK);
        if let Ok(f) = std::fs::OpenOptions::new().read(true).write(true).open(&lock) {
            match f.try_lock() {
                // Free: the export that made it has ended. Released at once (nothing is done).
                Ok(()) => drop(f),
                // Held: an export is using it.
                Err(std::fs::TryLockError::WouldBlock) => continue,
                Err(std::fs::TryLockError::Error(_)) => {}
            }
        }
        let journal = std::fs::read_to_string(root.join(JOURNAL)).unwrap_or_default();
        let from = |n: &str| {
            journal.lines().find_map(|l| l.split_once('\t').filter(|(k, _)| *k == n).map(|(_, d)| d.to_string()))
        };
        let mut kept: Vec<String> = std::fs::read_dir(root.join("previous"))
            .map(|d| {
                d.flatten()
                    .map(|e| {
                        let name = e.file_name().to_string_lossy().into_owned();
                        match from(&name) {
                            Some(d) => format!("{} (was {d})", e.path().display()),
                            None => e.path().display().to_string(),
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        kept.sort();
        notes.push(if kept.is_empty() {
            format!(
                "An earlier AAF export into this folder did not finish and left its staging folder {}. Nothing was changed; it can be deleted.",
                root.display()
            )
        } else {
            format!(
                "An earlier AAF export into this folder did not finish and left its staging folder {}, holding {} earlier file(s) it had moved aside: {}. Nothing was changed: put back what is needed, then delete the folder.",
                root.display(),
                kept.len(),
                kept.join("; ")
            )
        });
    }
    notes
}

/// Moves `staged` to `destination`; across file systems, copies beside it and renames.
fn place(staged: &Path, destination: &Path) -> Result<(), String> {
    if std::fs::rename(staged, destination).is_ok() {
        return Ok(());
    }
    let name = destination.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let beside = destination.with_file_name(format!(".{name}.splice-aaf-partial"));
    let copied = std::fs::copy(staged, &beside).and_then(|_| std::fs::rename(&beside, destination));
    if let Err(e) = copied {
        let _ = std::fs::remove_file(&beside);
        return Err(io(destination, e));
    }
    Ok(())
}

impl Drop for Staging {
    fn drop(&mut self) {
        if self.root.as_os_str().is_empty() {
            // The test hook's crash: left as a crash leaves it.
            return;
        }
        // Published or not, the staging folder goes: it holds only this attempt's files and,
        // after a successful publish, the earlier files that were replaced.
        let _ = std::fs::remove_dir_all(&self.root);
        if !self.published && self.created_folder {
            let _ = std::fs::remove_dir(&self.folder);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("splice-aaf-staging-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn stagings(folder: &Path) -> Vec<PathBuf> {
        fs::read_dir(folder)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with(".splice-aaf-staging-"))
            .map(|e| e.path())
            .collect()
    }

    /// The review's reproduction: a publish crashes after moving the earlier AAF aside; the user
    /// then puts their own file at the destination and keeps a file of theirs named like a
    /// partial copy. The next export changes none of it, and reports the crashed export's
    /// staging folder with the earlier file's path (recovery put the old AAF over the user's
    /// file and deleted the user's `.notes.splice-aaf-partial`).
    #[test]
    fn the_next_export_reports_a_crashed_one_and_changes_nothing() {
        let folder = scratch("crashed");
        let dst = folder.join("mix.aaf");
        fs::write(&dst, "old").unwrap();
        let mut a = Staging::new(&folder, "media").unwrap();
        let first = a.stage_bytes("first", b"export").unwrap();
        let second = a.stage_bytes("second", b"other").unwrap();
        a.crash_publish_at = Some(2);
        assert!(a.publish(&[(first, dst.clone()), (second, folder.join("other"))]).is_err());
        let crashed = stagings(&folder);
        assert_eq!(crashed.len(), 1);
        fs::write(&dst, "user replacement").unwrap();
        let partial = folder.join(".notes.splice-aaf-partial");
        fs::write(&partial, "user file").unwrap();
        let next = Staging::new(&folder, "media").unwrap();
        assert_eq!(fs::read_to_string(&dst).unwrap(), "user replacement");
        assert_eq!(fs::read_to_string(&partial).unwrap(), "user file");
        let kept = crashed[0].join("previous").join("0");
        assert_eq!(fs::read_to_string(&kept).unwrap(), "old", "the earlier file stays where the crash left it");
        assert_eq!(next.leftovers.len(), 1, "{:?}", next.leftovers);
        let note = &next.leftovers[0];
        assert!(
            note.contains(&crashed[0].display().to_string()) && note.contains(&kept.display().to_string()),
            "{note}"
        );
        assert!(note.contains(&format!("was {}", dst.display())), "{note}");
        drop(next);
        assert!(crashed[0].exists(), "the leftover folder is left in place");
        let _ = fs::remove_dir_all(folder);
    }

    /// The review's reproduction: an export's staging folder is live while the export runs,
    /// whatever path a second export opens the same folder by (it was taken as abandoned and
    /// removed, with the first export's staged AAF).
    #[test]
    fn a_live_export_is_never_reported_or_touched() {
        let dir = scratch("live");
        fs::create_dir_all(dir.join("alias")).unwrap();
        let a = Staging::new(&dir, "media").unwrap();
        let file = a.stage_bytes("mix.aaf", b"live").unwrap();
        let b = Staging::new(&dir.join("alias/.."), "media").unwrap();
        assert!(b.leftovers.is_empty(), "{:?}", b.leftovers);
        assert_eq!(fs::read(&file).unwrap(), b"live");
        drop(b);
        drop(a);
        let _ = fs::remove_dir_all(dir);
    }

    /// A staging folder from an older version (no lock file, no journal) is reported, not removed.
    #[test]
    fn an_older_versions_staging_folder_is_reported_not_removed() {
        let dir = scratch("older");
        let old = dir.join(".splice-aaf-staging-0123456789abc");
        fs::create_dir_all(old.join("previous")).unwrap();
        fs::write(old.join("previous").join("0"), "earlier").unwrap();
        let s = Staging::new(&dir, "media").unwrap();
        assert_eq!(s.leftovers.len(), 1, "{:?}", s.leftovers);
        assert!(s.leftovers[0].contains("previous"), "{:?}", s.leftovers);
        drop(s);
        assert_eq!(fs::read_to_string(old.join("previous").join("0")).unwrap(), "earlier");
        let _ = fs::remove_dir_all(dir);
    }
}
