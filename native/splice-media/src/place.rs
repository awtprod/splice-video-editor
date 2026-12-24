//! Putting a finished file at its name without replacing one that appeared there meanwhile, and
//! the leave to replace one file ([`Leave`]).

use std::io::{Error, ErrorKind, Result};
use std::path::{Path, PathBuf};

/// Gives the file `temp` the name `dest` only if nothing has it, else fails with `AlreadyExists`
/// (`temp` stays).
pub fn place_new(temp: &Path, dest: &Path) -> Result<()> {
    // A hard link fails when the name is taken: no moment between looking and placing.
    match std::fs::hard_link(temp, dest) {
        Ok(()) => {
            let _ = std::fs::remove_file(temp);
            Ok(())
        }
        Err(_) if dest.symlink_metadata().is_ok() => Err(Error::from(ErrorKind::AlreadyExists)),
        // A file system without hard links: the name was free just now.
        Err(_) => std::fs::rename(temp, dest),
    }
}

/// [`place_new`], under the first free name beside `dest` when it is taken (`cut 2.mov`): the
/// name it got.
pub fn place_beside(temp: &Path, dest: &Path) -> Result<PathBuf> {
    for n in 1..1000 {
        let path = if n == 1 {
            dest.to_path_buf()
        } else {
            let mut name = dest.file_stem().unwrap_or_default().to_os_string();
            name.push(format!(" {n}"));
            if let Some(e) = dest.extension() {
                name.push(".");
                name.push(e);
            }
            dest.with_file_name(name)
        };
        match place_new(temp, &path) {
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            done => return done.map(|()| path),
        }
    }
    Err(Error::from(ErrorKind::AlreadyExists))
}

/// Leave to replace the file that was at `path` when it was given: that file, not its name.
/// Another one that has taken its place since, or new content written into it, is not covered.
#[derive(Clone, Debug, PartialEq)]
pub struct Leave {
    pub path: PathBuf,
    file: Option<FileId>,
}

/// A file's identity: device and inode (Windows: volume and file index) where the system says
/// them, with its size and time, which tell a new file that was given a freed inode.
#[derive(Clone, Debug, PartialEq)]
struct FileId {
    node: Option<(u64, u64)>,
    len: u64,
    modified: Option<std::time::SystemTime>,
}

impl FileId {
    fn of(path: &Path) -> Option<FileId> {
        let m = std::fs::metadata(path).ok()?;
        #[cfg(unix)]
        let node = {
            use std::os::unix::fs::MetadataExt;
            Some((m.dev(), m.ino()))
        };
        #[cfg(windows)]
        let node =
            std::fs::File::open(path).and_then(|f| crate::index_cache::windows_change(&f)).ok().map(|c| (0, c.1));
        #[cfg(not(any(unix, windows)))]
        let node = None;
        Some(FileId { node, len: m.len(), modified: m.modified().ok() })
    }
}

impl Leave {
    /// For the file at `path` now.
    pub fn of(path: &Path) -> Leave {
        Leave { path: path.to_path_buf(), file: FileId::of(path) }
    }

    /// Whether the file at `path` is the one it was given for.
    pub fn covers(&self, path: &Path) -> bool {
        self.file.is_some() && FileId::of(path) == self.file
    }
}

/// Creates `temp`, where a file is written before it gets the name `dest`. With a file there
/// already, which may be private, it is its owner's alone until [`replace`] or [`place_if`] gives
/// it the permissions of the one it replaces, or the usual ones.
pub fn create(temp: &Path, dest: &Path) -> Result<std::fs::File> {
    let mut new = std::fs::OpenOptions::new();
    new.write(true).create_new(true);
    #[cfg(unix)]
    if dest.try_exists().unwrap_or(true) {
        std::os::unix::fs::OpenOptionsExt::mode(&mut new, PRIVATE);
    }
    #[cfg(not(unix))]
    let _ = dest;
    new.open(temp)
}

#[cfg(unix)]
const PRIVATE: u32 = 0o600;

/// Gives `temp` the group and the permissions of the file at `dest`, as far as the file system and
/// the user's groups allow: neither is a reason to fail. Whether there is one.
fn like_the_old(temp: &Path, dest: &Path) -> bool {
    #[cfg(unix)]
    if let Ok(old) = std::fs::metadata(dest) {
        use std::os::unix::fs::MetadataExt;
        let group = std::os::unix::fs::chown(temp, None, Some(old.gid()));
        set_mode(temp, mode_kept(old.mode(), group.is_ok()));
        return true;
    }
    #[cfg(not(unix))]
    let _ = temp;
    dest.exists()
}

/// The permissions of a file that replaces one of `mode`. When it could not get that one's group,
/// neither its own group nor the others, whom the old group's members have joined, are given what
/// they did not both have.
#[cfg(unix)]
fn mode_kept(mode: u32, group: bool) -> u32 {
    let mode = mode & 0o777;
    if group {
        return mode;
    }
    let both = (mode >> 3) & mode & 0o7;
    mode & 0o700 | both << 3 | both
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) {
    let _ = std::fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(mode));
}

/// Gives `temp` the group and permissions of any new file in its folder. The umask and the folder
/// decide them, so one is made to see.
fn like_a_new_one(temp: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let sample = temp.with_file_name(format!(".splice-{}-{n}.new", std::process::id()));
        let Ok(file) = std::fs::OpenOptions::new().write(true).create_new(true).open(&sample) else { return };
        let made = file.metadata();
        let _ = std::fs::remove_file(&sample);
        if let Ok(made) = made {
            let _ = std::os::unix::fs::chown(temp, None, Some(made.gid()));
            set_mode(temp, made.mode() & 0o777);
        }
    }
    #[cfg(not(unix))]
    let _ = temp;
}

/// The file [`create`] found there is gone.
fn like_a_new_one_if_private(temp: &Path) {
    #[cfg(unix)]
    if std::fs::metadata(temp).is_ok_and(|m| std::os::unix::fs::MetadataExt::mode(&m) & 0o777 != PRIVATE) {
        return;
    }
    like_a_new_one(temp);
}

/// Gives `temp` (from [`create`]) the name `dest`, and the permissions and group of the file it
/// replaces there.
pub fn replace(temp: &Path, dest: &Path) -> Result<()> {
    if !like_the_old(temp, dest) {
        like_a_new_one_if_private(temp);
    }
    std::fs::rename(temp, dest)
}

/// Gives `temp` (from [`create`]) the name `dest`, replacing the file there only if `leave` covers
/// it; otherwise [`place_beside`]: the name it got.
pub fn place_with(temp: &Path, dest: &Path, leave: Option<&Leave>) -> Result<PathBuf> {
    place_if(temp, dest, || leave.cloned())
}

/// [`place_with`], with the leave asked for last: after it only the look whether the file there is
/// that one, and the rename.
pub fn place_if(temp: &Path, dest: &Path, leave: impl FnOnce() -> Option<Leave>) -> Result<PathBuf> {
    let old = like_the_old(temp, dest);
    if leave().is_some_and(|l| l.covers(dest)) {
        return std::fs::rename(temp, dest).map(|()| dest.to_path_buf());
    }
    if old {
        like_a_new_one(temp);
    } else {
        like_a_new_one_if_private(temp);
    }
    place_beside(temp, dest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_taken_name_is_left_alone() {
        let dir = std::env::temp_dir().join(format!("splice-place-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (temp, dest) = (dir.join(".temp"), dir.join("cut v1.2.mov"));
        let read = |p: &Path| std::fs::read_to_string(p).unwrap();
        for (made, name) in [("a", "cut v1.2.mov"), ("b", "cut v1.2 2.mov"), ("c", "cut v1.2 3.mov")] {
            std::fs::write(&temp, made).unwrap();
            assert_eq!(place_beside(&temp, &dest).unwrap(), dir.join(name));
            assert!(read(&dir.join(name)) == made && !temp.exists());
        }
        assert_eq!(read(&dest), "a", "nothing was replaced");
        std::fs::write(&temp, "d").unwrap();
        assert_eq!(place_new(&temp, &dest).unwrap_err().kind(), ErrorKind::AlreadyExists);
        assert_eq!(read(&temp), "d", "still there to be put elsewhere");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A replaced file's permissions are the new one's; a new name gets the usual ones.
    #[cfg(unix)]
    #[test]
    fn a_replaced_file_keeps_its_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("splice-permissions-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (temp, dest) = (dir.join(".temp"), dir.join("cut.mov"));
        let mode = |p: &Path| p.metadata().unwrap().permissions().mode() & 0o777;
        for asked in [0o666, 0o600, 0o444] {
            std::fs::write(&dest, "old").unwrap();
            std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(asked)).unwrap();
            std::fs::write(&temp, "new").unwrap();
            let usual = mode(&temp);
            assert_eq!(place_with(&temp, &dest, Some(&Leave::of(&dest))).unwrap(), dest);
            assert_eq!((mode(&dest), std::fs::read_to_string(&dest).unwrap().as_str()), (asked, "new"));
            // Beside it, none are taken over.
            std::fs::write(&temp, "new").unwrap();
            let beside = place_with(&temp, &dest, None).unwrap();
            assert_eq!(mode(&beside), usual);
            std::fs::remove_file(&beside).unwrap();
            std::fs::remove_file(&dest).unwrap();
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// While a file is written that may replace another, only its owner can read it; what it gets
    /// then is the group and the permissions of the one it replaces, and nobody gains access when
    /// the group cannot be kept.
    #[cfg(unix)]
    #[test]
    fn nobody_gains_access_to_a_replaced_file() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt, chown};
        // SAFETY: umask(2) only sets the mask. The usual one, under which a new file is readable by all.
        unsafe { libc::umask(0o022) };
        let dir = std::env::temp_dir().join(format!("splice-access-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (temp, dest, plain) = (dir.join(".temp"), dir.join("cut.mov"), dir.join("plain"));
        let mode = |p: &Path| p.metadata().unwrap().mode() & 0o777;
        std::fs::write(&plain, "").unwrap();
        drop(create(&temp, &dest).unwrap());
        assert_eq!(mode(&temp), mode(&plain), "nothing to replace: a file like any other");
        std::fs::remove_file(&temp).unwrap();
        // Another of the user's groups, where there is one.
        // SAFETY: getgroups(2) writes at most 64 ids into an array of 64.
        let groups = unsafe {
            let mut ids = [0; 64];
            let n = libc::getgroups(64, ids.as_mut_ptr());
            ids[..n.max(0) as usize].to_vec()
        };
        let own = plain.metadata().unwrap().gid();
        let other = groups.into_iter().find(|g| *g != own);
        println!("own group {own}, another: {other:?}");
        for old in [0o600, 0o660, 0o644] {
            std::fs::write(&dest, "old").unwrap();
            chown(&dest, None, other).unwrap();
            std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(old)).unwrap();
            drop(create(&temp, &dest).unwrap());
            assert_eq!(mode(&temp), 0o600, "while it is written over {old:o}");
            replace(&temp, &dest).unwrap();
            assert_eq!((mode(&dest), dest.metadata().unwrap().gid()), (old, other.unwrap_or(own)));
            // The one there went away meanwhile, or is not to be replaced after all.
            drop(create(&temp, &dest).unwrap());
            let beside = place_with(&temp, &dest, None).unwrap();
            assert_eq!((mode(&beside), beside.metadata().unwrap().gid()), (mode(&plain), own));
            std::fs::remove_file(&beside).unwrap();
            drop(create(&temp, &dest).unwrap());
            std::fs::remove_file(&dest).unwrap();
            assert_eq!(place_with(&temp, &dest, None).unwrap(), dest);
            assert_eq!(mode(&dest), mode(&plain));
            std::fs::remove_file(&dest).unwrap();
        }
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "nothing is left behind");
        for (old, kept, lost) in
            [(0o660, 0o660, 0o600), (0o664, 0o664, 0o644), (0o604, 0o604, 0o600), (0o4755, 0o755, 0o755)]
        {
            assert_eq!((mode_kept(old, true), mode_kept(old, false)), (kept, lost), "{old:o}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The last thing before the rename is the look whether the file there is the one agreed on:
    /// one that comes after the permissions were set is seen.
    #[test]
    fn a_file_that_comes_at_the_last_moment_stays() {
        let dir = std::env::temp_dir().join(format!("splice-last-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (temp, dest, late) = (dir.join(".temp"), dir.join("cut.mov"), dir.join("late.mov"));
        std::fs::write(&dest, "old").unwrap();
        #[cfg(unix)]
        std::fs::set_permissions(&dest, std::os::unix::fs::PermissionsExt::from_mode(0o640)).unwrap();
        std::fs::write(&late, "somebody's").unwrap();
        let leave = Leave::of(&dest);
        drop(create(&temp, &dest).unwrap());
        let got = place_if(&temp, &dest, || {
            #[cfg(unix)]
            assert_eq!(std::os::unix::fs::MetadataExt::mode(&temp.metadata().unwrap()) & 0o777, 0o640, "set by now");
            std::fs::rename(&late, &dest).unwrap();
            Some(leave)
        });
        assert_eq!(got.unwrap(), dir.join("cut 2.mov"));
        assert_eq!(std::fs::read_to_string(&dest).unwrap(), "somebody's");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn leave_is_for_the_file_not_its_name() {
        let dir = std::env::temp_dir().join(format!("splice-leave-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (temp, dest, other) = (dir.join(".temp"), dir.join("cut.mov"), dir.join("other.mov"));
        let write = |p: &Path, text: &str| std::fs::write(p, text).unwrap();
        let read = |p: &Path| std::fs::read_to_string(p).unwrap();
        write(&dest, "old");
        write(&other, "new");
        // The same size and time: only which file it is differs.
        let time = dest.metadata().unwrap().modified().unwrap();
        std::fs::File::options().write(true).open(&other).unwrap().set_modified(time).unwrap();
        let leave = Leave::of(&dest);
        assert!(leave.covers(&dest) && !leave.covers(&other) && !leave.covers(&dir.join("none.mov")));
        assert!(!Leave::of(&dir.join("none.mov")).covers(&dest), "given for nothing");
        // Moved away and back: still that file.
        std::fs::rename(&dest, dir.join("away.mov")).unwrap();
        std::fs::rename(&other, &dest).unwrap();
        assert!(!leave.covers(&dest));
        write(&temp, "made");
        assert_eq!(place_with(&temp, &dest, Some(&leave)).unwrap(), dir.join("cut 2.mov"));
        assert_eq!(read(&dest), "new", "another file took its place: it stays");
        std::fs::rename(dir.join("away.mov"), &dest).unwrap();
        write(&temp, "made");
        assert_eq!(place_with(&temp, &dest, Some(&leave)).unwrap(), dest);
        assert_eq!(read(&dest), "made", "replaced, as agreed");
        // The same file and size, written again since.
        let leave = Leave::of(&dest);
        write(&dest, "late");
        let later = leave.file.as_ref().unwrap().modified.unwrap() + std::time::Duration::from_secs(1);
        std::fs::File::options().write(true).open(&dest).unwrap().set_modified(later).unwrap();
        assert!(!leave.covers(&dest));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
