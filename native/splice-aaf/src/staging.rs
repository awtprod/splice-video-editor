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
//! `.splice-aaf-staging-*`, with the earlier files moved aside in it as `previous/<n>`. Publishing
//! first writes each destination to the folder's `journal`, so the next export into the folder
//! puts those earlier files back (the earlier turnover, whole) before it starts, removes the
//! folder and the `.splice-aaf-partial` copies a crash can leave, and says so in its report. A
//! folder with no journal (an older version's) is reported and left as it is.

use std::path::{Path, PathBuf};

fn io(path: &Path, e: std::io::Error) -> String {
    format!("{}: {e}", path.display())
}

pub struct Staging {
    root: PathBuf,
    media: PathBuf,
    folder: PathBuf,
    media_folder: String,
    created_folder: bool,
    published: bool,
    /// Test hook: the `n`th move into place (1-based) fails.
    pub fail_publish_at: Option<usize>,
    /// Test hook: stop as a crash would before the `n`th move into place.
    pub crash_publish_at: Option<usize>,
    /// What was found of earlier exports that did not finish ([`recover`]), for the report.
    pub recovered: Vec<String>,
}

impl Staging {
    /// A staging folder in `folder` (made if missing) for media going to `folder/media_folder`.
    pub fn new(folder: &Path, media_folder: &str) -> Result<Staging, String> {
        let created_folder = !folder.exists();
        std::fs::create_dir_all(folder).map_err(|e| io(folder, e))?;
        let recovered = recover(folder, media_folder);
        let seed = crate::ids::text(&crate::ids::random_seed());
        let root = folder.join(format!(".splice-aaf-staging-{}", &seed[..13]));
        std::fs::create_dir(&root).map_err(|e| io(&root, e))?;
        let media = root.join("media");
        std::fs::create_dir(&media).map_err(|e| io(&media, e))?;
        std::fs::create_dir(root.join("previous")).map_err(|e| io(&root, e))?;
        std::fs::write(root.join(OWNER), std::process::id().to_string()).map_err(|e| io(&root, e))?;
        active().push(root.clone());
        Ok(Staging {
            root,
            media,
            folder: folder.to_path_buf(),
            media_folder: media_folder.to_string(),
            created_folder,
            published: false,
            fail_publish_at: None,
            crash_publish_at: None,
            recovered,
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
                    // As a crash: nothing is put back and nothing cleaned up.
                    return Err(CRASHED.to_string());
                }
                let previous = if existing.is_some() {
                    let aside = self.root.join("previous").join(n.to_string());
                    journal(&self.root, n, destination)?;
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
                // The test hook's crash: the staging folder stays, as after a real one, and this
                // process no longer counts it as its own.
                active().retain(|r| r != &self.root);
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
/// The file in a staging folder naming the process that made it.
const OWNER: &str = "owner";
/// The file in a staging folder listing each earlier file moved aside: `<n>\t<destination>`.
const JOURNAL: &str = "journal";

/// Notes, before the move, that the earlier file at `destination` goes to `previous/<n>`.
fn journal(root: &Path, n: usize, destination: &Path) -> Result<(), String> {
    use std::io::Write;
    let path = root.join(JOURNAL);
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(&path).map_err(|e| io(&path, e))?;
    writeln!(f, "{n}\t{}", destination.display()).and_then(|_| f.sync_all()).map_err(|e| io(&path, e))
}

/// The staging folders this process is using now.
fn active() -> std::sync::MutexGuard<'static, Vec<PathBuf>> {
    static ACTIVE: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());
    ACTIVE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Whether the export that made a staging folder may still be running: this process's own while
/// it uses it; another process's while that process runs (Linux), or, where that cannot be told,
/// while the folder is younger than an hour.
fn live(root: &Path) -> bool {
    let pid = std::fs::read_to_string(root.join(OWNER)).ok().and_then(|s| s.trim().parse::<u32>().ok());
    if pid == Some(std::process::id()) {
        return active().iter().any(|r| r == root);
    }
    #[cfg(target_os = "linux")]
    if let Some(pid) = pid {
        return Path::new(&format!("/proc/{pid}")).exists();
    }
    std::fs::symlink_metadata(root)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .is_some_and(|age| age < std::time::Duration::from_secs(3600))
}

/// Puts back what earlier exports into `folder` left when they did not finish, and says what it
/// did: each `.splice-aaf-staging-*` folder (a real folder, not a link) whose export is no longer
/// running has its earlier files moved back to where its journal says they were, and is removed;
/// `.<name>.splice-aaf-partial` copies in `folder` and its media folder are removed. A folder
/// without a journal is left and reported.
pub fn recover(folder: &Path, media_folder: &str) -> Vec<String> {
    let mut notes = Vec::new();
    let Ok(entries) = std::fs::read_dir(folder) else { return notes };
    for entry in entries.flatten() {
        let root = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        let is_dir = std::fs::symlink_metadata(&root).is_ok_and(|m| m.is_dir());
        if !name.starts_with(".splice-aaf-staging-") || !is_dir || live(&root) {
            continue;
        }
        let previous = root.join("previous");
        let kept = std::fs::read_dir(&previous).map(|d| d.flatten().count()).unwrap_or(0);
        let Ok(journal) = std::fs::read_to_string(root.join(JOURNAL)) else {
            if kept == 0 {
                let _ = std::fs::remove_dir_all(&root);
                notes.push(format!(
                    "Removed the staging folder of an earlier AAF export to this folder that did not finish ({name})."
                ));
            } else {
                notes.push(format!(
                    "An earlier AAF export to this folder did not finish: {name} keeps {kept} earlier file(s) that could not be put back automatically (no journal). Check them before deleting it."
                ));
            }
            continue;
        };
        let (mut back, mut failed) = (Vec::new(), Vec::new());
        for line in journal.lines() {
            let Some((n, destination)) = line.split_once('\t') else { continue };
            let aside = previous.join(n);
            if !aside.exists() {
                continue;
            }
            let destination = PathBuf::from(destination);
            let _ = std::fs::remove_file(&destination);
            match std::fs::rename(&aside, &destination) {
                Ok(()) => {
                    back.push(destination.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default())
                }
                Err(e) => failed.push(format!("{}: {e}", destination.display())),
            }
        }
        if failed.is_empty() {
            let _ = std::fs::remove_dir_all(&root);
            notes.push(format!(
                "An earlier AAF export to this folder did not finish: its {} earlier file(s) were put back ({}) and its staging folder removed.",
                back.len(),
                back.join(", ")
            ));
        } else {
            notes.push(format!(
                "An earlier AAF export to this folder did not finish: {} earlier file(s) were put back; {} could not be and are kept in {name}: {}",
                back.len(),
                failed.len(),
                failed.join("; ")
            ));
        }
    }
    for dir in [folder.to_path_buf(), folder.join(media_folder)] {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.')
                && name.ends_with(".splice-aaf-partial")
                && entry.path().is_file()
                && std::fs::remove_file(entry.path()).is_ok()
            {
                notes.push(format!("Removed {name}, a partial copy an earlier AAF export left."));
            }
        }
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
        active().retain(|r| r != &self.root);
        // Published or not, the staging folder goes: it holds only this attempt's files and,
        // after a successful publish, the earlier files that were replaced.
        let _ = std::fs::remove_dir_all(&self.root);
        if !self.published && self.created_folder {
            let _ = std::fs::remove_dir(&self.folder);
        }
    }
}
