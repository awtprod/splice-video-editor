//! A turnover written beside its destination and published as one step.
//!
//! The media and the AAF are written into a staging folder inside the destination folder (same
//! file system), as new files only. Publishing moves each one into place; a file already there (an
//! earlier turnover's) is first moved aside into the staging folder (or, when its folder is on
//! another file system, to a hidden `.<name>.*.splice-aaf-previous` file beside it, where a move
//! reaches it), so that if any move fails the files published so far are taken back out
//! and every earlier file is restored. A failure at any
//! point, before or during publishing, leaves the destination exactly as it was; only the staging
//! folder this attempt made is removed.
//!
//! A crash mid-publish (the process killed, the machine down) leaves the staging folder, named
//! `.splice-aaf-staging-*`, with the earlier files moved aside in it as `previous/<n>` (or named
//! in its `journal`, if they wait beside their destinations). The next
//! export into the folder finds such folders and reports them, with the paths of the earlier
//! files they hold and where each was (the folder's `journal`), and changes nothing: it never
//! moves, removes or restores anything outside its own staging folder. A staging folder is
//! known to be live by a lock its export holds on its `lock` file for as long as it runs (an OS
//! lock: `flock` on Unix, `LockFileEx` on Windows, released when the process ends, however it
//! ends); a folder whose lock is held is never touched or reported, and one whose lock cannot be
//! tested is reported as possibly in use, never as safe to delete (as is one just made, in the
//! moment before its export takes the lock). The folder is made under its final, unique name
//! (`create_dir`, which fails if it exists) and locked before anything else is written in it; it
//! is never renamed (Windows refuses to rename a folder while a file in it is open). Every lock
//! handle is opened with the standard library's default sharing (read, write and delete on
//! Windows), so other exports can open the file to test the lock.
//!
//! Publishing is serialised per destination folder on this machine: from the first move to the
//! end of any rollback, an export holds an OS lock on a file in the user's own lock folder
//! ([`lock_folder`]), named by a hash of the canonical path of each folder it publishes into, so a
//! folder reached through `alias/..` or a symbolic link is the same lock. Nothing but the
//! deliverables lands in a destination. The locks are taken in one order, so two exports cannot
//! deadlock; the lock files are kept (removing one would let two exports hold "the" lock at
//! once). Two exports into one folder therefore publish one after the other, and a rollback undoes
//! only the moves its own export made. Across file systems a file is copied beside its destination under a new, unique
//! name (created new, never one already there) and renamed into place.

use std::path::{Path, PathBuf};

fn io(path: &Path, e: std::io::Error) -> String {
    format!("{}: {e}", path.display())
}

/// What a publish leaves as it is: there, or appearing while it runs, it stops the publish.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum OnlyNew {
    /// An earlier turnover's files are replaced.
    #[default]
    No,
    /// Only these are replaced; `folder`: the media folder is made new.
    But { files: Vec<PathBuf>, folder: bool },
}

pub struct Staging {
    /// The owner's lock on `root/lock`, held while this lives (released last when it is dropped).
    lock: Option<std::fs::File>,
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
    /// Test hook: publish as across file systems (copy beside the destination, then rename).
    pub copy_publish: bool,
    /// What is never replaced.
    pub only_new: OnlyNew,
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
        // Its final name, made new (fails if it exists), then locked before anything else is
        // written in it. A scan in between finds no lock file: "possibly in use", never "safe".
        let root = folder.join(format!("{STAGING}{}", &seed[..13]));
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut private = std::fs::DirBuilder::new();
        // What is staged may replace a file others cannot read.
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut private, 0o700);
        private.create(&root).map_err(|e| io(&root, e))?;
        // Held until this is dropped or the process ends: the folder is live while it is held.
        let lock_path = root.join(LOCK);
        let locked = std::fs::OpenOptions::new()
            .create_new(true)
            .read(true)
            .write(true)
            .open(&lock_path)
            .and_then(|f| f.lock().map(|_| f));
        let lock = match locked {
            Ok(f) => f,
            Err(e) => {
                // Only the folder this made, with at most its lock file.
                let _ = std::fs::remove_file(&lock_path);
                let _ = std::fs::remove_dir(&root);
                return Err(io(&lock_path, e));
            }
        };
        let media = root.join("media");
        std::fs::create_dir(&media).map_err(|e| io(&media, e))?;
        std::fs::create_dir(root.join("previous")).map_err(|e| io(&root, e))?;
        Ok(Staging {
            lock: Some(lock),
            root,
            media,
            folder: folder.to_path_buf(),
            media_folder: media_folder.to_string(),
            created_folder,
            published: false,
            fail_publish_at: None,
            crash_publish_at: None,
            copy_publish: false,
            only_new: OnlyNew::default(),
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

    /// Moves every `(staged, destination)` into place, all or none, holding the publish lock of
    /// every destination folder from the first move to the end of any rollback.
    pub fn publish(mut self, files: &[(PathBuf, PathBuf)]) -> Result<(), String> {
        // (destination, the earlier file moved aside, whether this export's file was put there)
        let mut done: Vec<(PathBuf, Option<PathBuf>, bool)> = Vec::new();
        let mut made_dirs: Vec<PathBuf> = Vec::new();
        let mut locks = Vec::new();
        let result = (|| -> Result<(), String> {
            let mut folders = Vec::new();
            if matches!(self.only_new, OnlyNew::But { folder: true, .. })
                && files.iter().any(|(s, _)| s.starts_with(&self.media))
            {
                let own = self.folder.join(&self.media_folder);
                std::fs::create_dir(&own).map_err(|e| match e.kind() {
                    std::io::ErrorKind::AlreadyExists => taken(&own),
                    _ => io(&own, e),
                })?;
                made_dirs.push(own);
            }
            for (_, destination) in files {
                // Resolved against the current folder first: a relative path's ancestors end in an
                // empty path, which no folder can be made at.
                let parent = match destination.parent() {
                    Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
                    _ => PathBuf::from("."),
                };
                let parent = if parent.is_absolute() {
                    parent
                } else {
                    std::env::current_dir().map_err(|e| io(&parent, e))?.join(parent)
                };
                if !parent.exists() {
                    // Outermost first, so a rollback can take back each folder this made.
                    let mut missing: Vec<PathBuf> =
                        parent.ancestors().take_while(|a| !a.exists()).map(Path::to_path_buf).collect();
                    missing.reverse();
                    for d in missing {
                        match std::fs::create_dir(&d) {
                            Ok(()) => made_dirs.push(d),
                            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                            Err(e) => return Err(io(&d, e)),
                        }
                    }
                }
                folders.push(std::fs::canonicalize(&parent).map_err(|e| io(&parent, e))?);
            }
            let locks_in = lock_folder()?;
            // One order for every export (the lock files' names, sorted), so none waits in a cycle.
            let mut paths: Vec<PathBuf> = folders.iter().map(|f| publish_lock(&locks_in, f)).collect();
            paths.sort();
            paths.dedup();
            for path in paths {
                let f = std::fs::OpenOptions::new()
                    .create(true)
                    .truncate(false)
                    .read(true)
                    .write(true)
                    .open(&path)
                    .map_err(|e| io(&path, e))?;
                f.lock().map_err(|e| io(&path, e))?;
                locks.push(f);
            }
            for (n, (staged, destination)) in files.iter().enumerate() {
                let existing = std::fs::symlink_metadata(destination).ok();
                if existing.as_ref().is_some_and(|m| !m.is_file()) {
                    return Err(format!("{} is in the way: it is not a file", destination.display()));
                }
                let kept = match &self.only_new {
                    OnlyNew::No => false,
                    OnlyNew::But { files, .. } => !files.contains(destination),
                };
                if kept && existing.is_some() {
                    return Err(taken(destination));
                }
                if self.crash_publish_at == Some(n + 1) {
                    return Err(CRASHED.to_string());
                }
                let previous = if existing.is_some() { Some(self.move_aside(n, destination)?) } else { None };
                done.push((destination.clone(), previous, false));
                if self.fail_publish_at == Some(n + 1) {
                    return Err(format!("simulated failure publishing {}", destination.display()));
                }
                let previous = done.last().and_then(|d| d.1.as_deref());
                place(staged, destination, previous, self.copy_publish, kept)?;
                if let Some(last) = done.last_mut() {
                    last.2 = true;
                }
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
            // Still holding the publish locks: only this export's own moves are undone.
            let mut kept = Vec::new();
            for (destination, previous, placed) in done.iter().rev() {
                if *placed {
                    let _ = std::fs::remove_file(destination);
                }
                if let Some(p) = previous
                    && std::fs::rename(p, destination).is_err()
                {
                    kept.push(format!("{} (was {})", p.display(), destination.display()));
                }
            }
            for d in made_dirs.iter().rev() {
                let _ = std::fs::remove_dir(d);
            }
            drop(locks);
            if !kept.is_empty() {
                // An earlier file that could not be put back stays where it is, and so does the
                // staging folder that may hold it.
                self.published = true;
                self.root = PathBuf::new();
                return Err(format!("{e}; could not put back the earlier file(s): {}", kept.join("; ")));
            }
            return Err(e);
        }
        // Published: the earlier files that waited beside their destinations are no longer needed
        // (those in the staging folder go with it).
        for (_, previous, _) in &done {
            if let Some(p) = previous.as_ref().filter(|p| !p.starts_with(&self.root)) {
                let _ = std::fs::remove_file(p);
            }
        }
        drop(locks);
        self.published = true;
        Ok(())
    }
}

impl Staging {
    /// Moves the earlier file at `destination` out of the way and returns where it is. It goes to
    /// `previous/<n>` in the staging folder, or, when that is on another file system than the
    /// destination (a move cannot cross), under a new, unique name beside the destination.
    fn move_aside(&self, n: usize, destination: &Path) -> Result<PathBuf, String> {
        let inside = self.root.join("previous").join(n.to_string());
        note(&self.root, n, destination, None);
        if !self.copy_publish && std::fs::rename(destination, &inside).is_ok() {
            return Ok(inside);
        }
        let name = destination.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        for _ in 0..16 {
            let seed = crate::ids::text(&crate::ids::random_seed());
            let beside = destination.with_file_name(format!(".{name}.{}.splice-aaf-previous", &seed[..13]));
            if std::fs::symlink_metadata(&beside).is_ok() {
                continue;
            }
            // Written before the move: a crash after it still tells where the earlier file is.
            note(&self.root, n, destination, Some(&beside));
            std::fs::rename(destination, &beside).map_err(|e| io(destination, e))?;
            return Ok(beside);
        }
        Err(format!("{}: no free name beside it for the earlier file", destination.display()))
    }
}

/// Marks the test hook's crash ([`Staging::crash_publish_at`]).
const CRASHED: &str = "simulated crash while publishing";
/// The file in a staging folder its export holds locked while it runs.
const LOCK: &str = "lock";
/// A staging folder's name.
const STAGING: &str = ".splice-aaf-staging-";
/// The user's folder for publish locks, made if missing: `$XDG_RUNTIME_DIR/splice/locks` on
/// Linux and other Unix systems (else the cache folder, `$XDG_CACHE_HOME` or `~/.cache`, then
/// the temporary folder), `%LOCALAPPDATA%\\Splice\\locks` on Windows (else the temporary folder).
pub fn lock_folder() -> Result<PathBuf, String> {
    let env = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    #[cfg(windows)]
    let base = env("LOCALAPPDATA").map(|d| d.join("Splice"));
    #[cfg(not(windows))]
    let base = env("XDG_RUNTIME_DIR")
        .or_else(|| env("XDG_CACHE_HOME"))
        .or_else(|| env("HOME").map(|h| h.join(".cache")))
        .map(|d| d.join("splice"));
    let folder = base.unwrap_or_else(|| std::env::temp_dir().join("splice")).join("locks");
    std::fs::create_dir_all(&folder).map_err(|e| io(&folder, e))?;
    Ok(folder)
}

/// The lock file in `locks` for publishing into `folder` (a canonical path): its name is a hash
/// of the path (FNV-1a, 64 bits; two folders sharing a hash only wait for each other).
pub fn publish_lock(locks: &Path, folder: &Path) -> PathBuf {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut eat = |b: u8| {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    };
    #[cfg(unix)]
    for &b in std::os::unix::ffi::OsStrExt::as_bytes(folder.as_os_str()) {
        eat(b);
    }
    #[cfg(windows)]
    for w in std::os::windows::ffi::OsStrExt::encode_wide(folder.as_os_str()) {
        eat(w as u8);
        eat((w >> 8) as u8);
    }
    #[cfg(not(any(unix, windows)))]
    for b in folder.to_string_lossy().bytes() {
        eat(b);
    }
    locks.join(format!("publish-{h:016x}.lock"))
}
/// The file in a staging folder noting where each earlier file moved aside came from, one
/// `<n>\t<destination>` line each, or `<n>\t<destination>\t<where it waits>` when it waits beside
/// the destination, not in `previous` (for the report only).
const JOURNAL: &str = "journal";

/// Notes, before the move, that the earlier file at `destination` goes to `previous/<n>`, or
/// to `beside` (best effort: it only makes a later report clearer).
fn note(root: &Path, n: usize, destination: &Path, beside: Option<&Path>) {
    use std::io::Write;
    // (From the root: the export that reads this may run in another folder.)
    let full = |p: &Path| std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf()).display().to_string();
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(root.join(JOURNAL)) {
        let line = match beside {
            Some(b) => format!("{n}\t{}\t{}", full(destination), full(b)),
            None => format!("{n}\t{}", full(destination)),
        };
        let _ = writeln!(f, "{line}").and_then(|_| f.sync_all());
    }
}

/// Earlier exports' leftovers in `folder`, described for the report, changing nothing: each
/// staging folder (`.splice-aaf-staging-*`, a real folder, not a link) whose lock no export holds, with the earlier files it holds
/// (`previous/<n>`) and, where its journal says, where each was. A folder whose lock is held
/// belongs to an export still running (this process's or another's, whatever path it was opened
/// by) and is left out. A folder whose lock cannot be tested (no lock file, or one that cannot be
/// opened or locked) may belong to a running export: it is reported as such, never as safe to
/// delete.
pub fn leftovers(folder: &Path) -> Vec<String> {
    let mut notes = Vec::new();
    let Ok(entries) = std::fs::read_dir(folder) else { return notes };
    let mut found: Vec<PathBuf> = entries
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(STAGING))
        .map(|e| e.path())
        .filter(|p| std::fs::symlink_metadata(p).is_ok_and(|m| m.is_dir()))
        .collect();
    found.sort();
    for root in found {
        let lock = root.join(LOCK);
        // None: free (the export that made it has ended); Some(why): it could not be tested.
        let unknown = match std::fs::OpenOptions::new().read(true).write(true).open(&lock) {
            Ok(f) => match f.try_lock() {
                // Released at once (nothing is done).
                Ok(()) => None,
                // Held: an export is using it.
                Err(std::fs::TryLockError::WouldBlock) => continue,
                Err(std::fs::TryLockError::Error(e)) => Some(format!("its lock could not be tested: {e}")),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some("it has no lock file".to_string()),
            Err(e) => Some(format!("its lock file could not be opened: {e}")),
        };
        let journal = std::fs::read_to_string(root.join(JOURNAL)).unwrap_or_default();
        let from = |n: &str| {
            journal.lines().find_map(|l| {
                let mut parts = l.split('\t');
                (parts.next() == Some(n)).then(|| parts.next().map(str::to_string)).flatten()
            })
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
        // Earlier files that wait beside their destinations, on another file system.
        for line in journal.lines() {
            let parts: Vec<&str> = line.split('\t').collect();
            if let [_, destination, beside] = parts[..]
                && std::fs::symlink_metadata(beside).is_ok()
            {
                kept.push(format!("{beside} (was {destination})"));
            }
        }
        kept.sort();
        let holding = if kept.is_empty() {
            String::new()
        } else {
            format!(", holding {} earlier file(s) it had moved aside: {}", kept.len(), kept.join("; "))
        };
        notes.push(match unknown {
            Some(why) => format!(
                "A staging folder of an AAF export is in this folder and could not be checked ({why}): {}{holding}. An export may still be using it. Nothing was changed: leave it while any AAF export into this folder runs{}.",
                root.display(),
                if kept.is_empty() { "" } else { "; once none does, put back what is needed" }
            ),
            None if kept.is_empty() => format!(
                "An earlier AAF export into this folder did not finish and left its staging folder {}. Nothing was changed; it can be deleted.",
                root.display()
            ),
            None => format!(
                "An earlier AAF export into this folder did not finish and left its staging folder {}{holding}. Nothing was changed: put back what is needed, then delete the folder.",
                root.display()
            ),
        });
    }
    notes
}

#[cfg(feature = "media")]
pub(crate) use splice_media::place::{create, like, place_new};

/// Without `media` a file is made and replaced with the usual permissions.
#[cfg(not(feature = "media"))]
pub(crate) fn create(temp: &Path, _: &Path) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new().write(true).create_new(true).open(temp)
}

#[cfg(not(feature = "media"))]
pub(crate) fn like(_: &Path, _: &Path) -> bool {
    false
}

/// Gives `from` the name `dest` only where nothing has it.
#[cfg(not(feature = "media"))]
fn place_new(from: &Path, dest: &Path) -> std::io::Result<()> {
    match std::fs::hard_link(from, dest) {
        Ok(()) => std::fs::remove_file(from),
        Err(_) if dest.symlink_metadata().is_ok() => Err(std::io::ErrorKind::AlreadyExists.into()),
        // (A file system without hard links.)
        Err(_) => std::fs::rename(from, dest),
    }
}

fn taken(path: &Path) -> String {
    format!("{} is there already: nothing is replaced, and nothing was written", path.display())
}

/// Moves `staged` to `destination` (`destination` is free: any earlier file was moved aside, to
/// `previous`, whose permissions the new one gets).
/// Across file systems (or with `copy`, the test hook), copies it into a new file beside the
/// destination, under a unique name created new (never a name already there), and renames that
/// into place; on a failure only that file is removed.
/// With `kept`, only where nothing has the name.
fn place(staged: &Path, destination: &Path, previous: Option<&Path>, copy: bool, kept: bool) -> Result<(), String> {
    if let Some(p) = previous {
        like(staged, p);
    }
    let named = |from: &Path| if kept { place_new(from, destination) } else { std::fs::rename(from, destination) };
    let is_taken = |e: &std::io::Error| kept && e.kind() == std::io::ErrorKind::AlreadyExists;
    if !copy {
        match named(staged) {
            Ok(()) => return Ok(()),
            Err(e) if is_taken(&e) => return Err(taken(destination)),
            Err(_) => {}
        }
    }
    let name = destination.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    for _ in 0..16 {
        let seed = crate::ids::text(&crate::ids::random_seed());
        let beside = destination.with_file_name(format!(".{name}.{}.splice-aaf-partial", &seed[..13]));
        let mut out = match create(&beside, previous.unwrap_or(destination)) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(io(&beside, e)),
        };
        let copied = std::fs::File::open(staged)
            .and_then(|mut input| std::io::copy(&mut input, &mut out))
            .and_then(|_| out.sync_all())
            .and_then(|_| {
                drop(out);
                if let Some(p) = previous {
                    like(&beside, p);
                }
                named(&beside)
            });
        return match copied {
            Ok(()) => Ok(()),
            Err(e) => {
                let _ = std::fs::remove_file(&beside);
                Err(if is_taken(&e) { taken(destination) } else { io(destination, e) })
            }
        };
    }
    Err(format!("{}: no free name beside it for the copy", destination.display()))
}

impl Drop for Staging {
    fn drop(&mut self) {
        if self.root.as_os_str().is_empty() {
            // The test hook's crash: left as a crash leaves it.
            return;
        }
        // Published or not, the staging folder goes: it holds only this attempt's files and,
        // after a successful publish, the earlier files that were replaced. Its lock is released
        // last, once nothing but the lock file is left (a scan in between finds an abandoned,
        // empty staging folder, which it is).
        if let Ok(entries) = std::fs::read_dir(&self.root) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.file_name().is_some_and(|n| n == LOCK) {
                    continue;
                }
                let _ = if entry.file_type().is_ok_and(|t| t.is_dir()) {
                    std::fs::remove_dir_all(&p)
                } else {
                    std::fs::remove_file(&p)
                };
            }
        }
        drop(self.lock.take());
        let _ = std::fs::remove_file(self.root.join(LOCK));
        let _ = std::fs::remove_dir(&self.root);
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

    /// The review's reproduction: export A publishes many files and fails on its last; while it
    /// runs, export B publishes into the same folder and succeeds. A's rollback must not undo B's
    /// publish (it put the original back over B's file). With the publish lock B waits for A.
    #[test]
    fn two_exports_into_one_folder_publish_one_after_the_other() {
        let d = scratch("overlap");
        let dst = d.join("mix.aaf");
        fs::write(&dst, "original").unwrap();
        fs::create_dir(d.join("alias")).unwrap();
        let mut first = Staging::new(&d, "media").unwrap();
        let mut files = vec![(first.stage_bytes("first", b"first export").unwrap(), dst.clone())];
        for i in 0..500 {
            let n = i.to_string();
            files.push((first.stage_bytes(&n, b"x").unwrap(), d.join(n)));
        }
        first.fail_publish_at = Some(files.len());
        let (second_result, first_result) = std::thread::scope(|s| {
            let t = s.spawn(|| first.publish(&files));
            let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
            while fs::read(&dst).ok().as_deref() != Some(b"first export".as_slice()) && !t.is_finished() {
                assert!(std::time::Instant::now() < until);
                std::thread::yield_now();
            }
            // Through another path to the same folder: the same lock.
            let second = Staging::new(&d, "media").unwrap();
            let staged = second.stage_bytes("second", b"second export").unwrap();
            (second.publish(&[(staged, d.join("alias").join("..").join("mix.aaf"))]), t.join().unwrap())
        });
        assert!(first_result.is_err());
        assert!(second_result.is_ok(), "{second_result:?}");
        assert_eq!(fs::read_to_string(&dst).unwrap(), "second export", "the successful export's file stays");
        assert!(!d.join("0").exists(), "the failed export's own files were taken back");
        let _ = fs::remove_dir_all(d);
    }

    /// A folder on another file system when there is one (Linux: `/dev/shm`), else the test
    /// hook that publishes as across file systems.
    fn elsewhere(name: &str) -> (PathBuf, bool) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let shm = Path::new("/dev/shm");
            let here = fs::metadata(std::env::temp_dir()).map(|m| m.dev()).ok();
            if shm.is_dir() && fs::metadata(shm).map(|m| m.dev()).ok() != here {
                let d = shm.join(format!("splice-aaf-across-{name}-{}", std::process::id()));
                let _ = fs::remove_dir_all(&d);
                if fs::create_dir_all(&d).is_ok() {
                    return (d, false);
                }
            }
        }
        (scratch(&format!("across-{name}")), true)
    }

    /// The review's reproduction: publishing across file systems copied into the fixed name
    /// `.notes.splice-aaf-partial` beside the destination, then renamed it away, taking a user's
    /// file of that name. The copy now goes to a new, unique name, and nothing else beside the
    /// destination is touched.
    #[test]
    fn a_copy_across_file_systems_never_takes_a_name_already_there() {
        let folder = scratch("across-src");
        let (out, hook) = elsewhere("dst");
        let dst = out.join("notes");
        let partial = out.join(".notes.splice-aaf-partial");
        fs::write(&partial, "user file").unwrap();
        let mut s = Staging::new(&folder, "media").unwrap();
        s.copy_publish = hook;
        let staged = s.stage_bytes("mix", b"export").unwrap();
        s.publish(&[(staged, dst.clone())]).unwrap();
        assert_eq!(fs::read_to_string(&dst).unwrap(), "export");
        assert_eq!(fs::read_to_string(&partial).unwrap(), "user file", "the user's file is untouched");
        let mut names: Vec<String> =
            fs::read_dir(&out).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        assert_eq!(names, [".notes.splice-aaf-partial", "notes"], "nothing but the deliverable lands beside it");
        let _ = fs::remove_dir_all(folder);
        let _ = fs::remove_dir_all(out);
    }

    /// An earlier AAF on another file system than the staging folder: a move into the staging
    /// folder cannot cross, so the earlier file waits beside its destination instead. Published,
    /// failed (put back) and crashed (found and named by the next export).
    #[test]
    fn replacing_a_file_on_another_file_system_keeps_the_earlier_one_safe() {
        let names = |d: &Path| -> Vec<String> {
            let mut n: Vec<String> =
                fs::read_dir(d).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
            n.sort();
            n
        };
        let folder = scratch("replace-src");
        let (out, hook) = elsewhere("replace-dst");
        let dst = out.join("mix.aaf");
        let other = out.join("other.wav");
        fs::write(&dst, "old").unwrap();
        // Published over the earlier file; nothing is left beside it.
        let mut s = Staging::new(&folder, "media").unwrap();
        s.copy_publish = hook;
        let staged = s.stage_bytes("mix", b"new").unwrap();
        s.publish(&[(staged, dst.clone())]).unwrap();
        assert_eq!(fs::read_to_string(&dst).unwrap(), "new");
        assert_eq!(names(&out), ["mix.aaf"]);
        // A later move fails: the earlier file is back, and nothing else is left.
        let mut s = Staging::new(&folder, "media").unwrap();
        s.copy_publish = hook;
        s.fail_publish_at = Some(2);
        let files = [("a", dst.clone()), ("b", other.clone())].map(|(n, to)| (s.stage_bytes(n, b"newer").unwrap(), to));
        assert!(s.publish(&files).is_err());
        assert_eq!(fs::read_to_string(&dst).unwrap(), "new");
        assert_eq!(names(&out), ["mix.aaf"]);
        // A crash after the earlier file was moved aside: the next export names where it is.
        let mut s = Staging::new(&folder, "media").unwrap();
        s.copy_publish = hook;
        s.crash_publish_at = Some(2);
        let files = [("a", dst.clone()), ("b", other.clone())].map(|(n, to)| (s.stage_bytes(n, b"newer").unwrap(), to));
        assert!(s.publish(&files).is_err());
        let aside: Vec<String> = names(&out).into_iter().filter(|n| n.ends_with(".splice-aaf-previous")).collect();
        assert_eq!(aside.len(), 1, "{:?}", names(&out));
        assert_eq!(fs::read_to_string(out.join(&aside[0])).unwrap(), "new");
        let next = Staging::new(&folder, "media").unwrap();
        assert_eq!(next.leftovers.len(), 1, "{:?}", next.leftovers);
        let note = &next.leftovers[0];
        assert!(note.contains(&out.join(&aside[0]).display().to_string()), "{note}");
        assert!(note.contains(&format!("was {}", dst.display())), "{note}");
        drop(next);
        assert_eq!(fs::read_to_string(out.join(&aside[0])).unwrap(), "new", "left where the crash left it");
        let _ = fs::remove_dir_all(folder);
        let _ = fs::remove_dir_all(out);
    }

    /// A file not everybody can read stays so when it is replaced, and nobody else can read the new
    /// one while it is staged.
    #[cfg(all(unix, feature = "media"))]
    #[test]
    fn a_replaced_file_keeps_its_permissions() {
        use std::os::unix::fs::PermissionsExt;
        splice_testmedia::usual_umask();
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        for copy in [false, true] {
            let d = scratch("private");
            let dst = d.join("mix.aaf");
            fs::write(&dst, "old").unwrap();
            fs::set_permissions(&dst, fs::Permissions::from_mode(0o640)).unwrap();
            let mut s = Staging::new(&d, "media").unwrap();
            s.copy_publish = copy;
            assert_eq!(mode(&s.root), 0o700);
            let files =
                [("a", dst.clone()), ("b", d.join("new.wav"))].map(|(n, to)| (s.stage_bytes(n, b"new").unwrap(), to));
            s.publish(&files).unwrap();
            assert_eq!((mode(&dst), mode(&d.join("new.wav"))), (0o640, 0o644), "copied: {copy}");
            assert_eq!(fs::read(&dst).unwrap(), b"new");
            let _ = fs::remove_dir_all(d);
        }
    }

    /// The review's reproduction: a live export's lock file made unreadable (read-only, so a
    /// second export cannot open it to test the lock) was reported as safe to delete. A lock that
    /// cannot be tested, or a staging folder with no lock file, is never called safe.
    #[test]
    fn a_lock_that_cannot_be_tested_is_never_called_safe() {
        let dir = scratch("untestable");
        let live = Staging::new(&dir, "media").unwrap();
        let lock = live.root.join(LOCK);
        let mut p = fs::metadata(&lock).unwrap().permissions();
        p.set_readonly(true);
        fs::set_permissions(&lock, p).unwrap();
        let other = Staging::new(&dir, "media").unwrap();
        // (As root the file still opens and the held lock leaves it out.)
        for note in &other.leftovers {
            assert!(!note.contains("can be deleted"), "{note}");
            assert!(note.contains("could not be checked") && note.contains("may still be using it"), "{note}");
        }
        drop(other);
        // No lock file at all (an older version's folder, or one whose lock was lost).
        let bare = dir.join(".splice-aaf-staging-fedcba9876543");
        fs::create_dir(&bare).unwrap();
        let third = Staging::new(&dir, "media").unwrap();
        let notes: Vec<&String> = third.leftovers.iter().filter(|n| n.contains(&bare.display().to_string())).collect();
        assert_eq!(notes.len(), 1, "{:?}", third.leftovers);
        assert!(!notes[0].contains("can be deleted") && notes[0].contains("no lock file"), "{}", notes[0]);
        drop(third);
        let mut p = fs::metadata(&lock).unwrap().permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        p.set_readonly(false);
        let _ = fs::set_permissions(&lock, p);
        drop(live);
        let _ = fs::remove_dir_all(dir);
    }

    /// One folder is one publish lock however its path is written (`alias/..`, a symbolic link),
    /// and the lock is in the user's lock folder, never in the folder published into.
    #[test]
    fn the_publish_lock_is_one_per_folder_however_it_is_reached() {
        let d = scratch("lockname");
        fs::create_dir_all(d.join("alias")).unwrap();
        fs::create_dir_all(d.join("other")).unwrap();
        let locks = lock_folder().unwrap();
        let of = |p: &Path| publish_lock(&locks, &fs::canonicalize(p).unwrap());
        assert_eq!(of(&d), of(&d.join("alias").join("..")));
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&d, d.join("other").join("link")).unwrap();
            assert_eq!(of(&d), of(&d.join("other").join("link")));
        }
        assert_ne!(of(&d), of(&d.join("other")));
        assert!(!of(&d).starts_with(&d), "the lock is outside the destination");
        let _ = fs::remove_dir_all(d);
    }
}
