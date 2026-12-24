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

/// Gives `temp` the name `dest`, replacing the file there only if `leave` covers it; otherwise
/// [`place_beside`]: the name it got.
pub fn place_with(temp: &Path, dest: &Path, leave: Option<&Leave>) -> Result<PathBuf> {
    if leave.is_some_and(|l| l.covers(dest)) {
        std::fs::rename(temp, dest).map(|()| dest.to_path_buf())
    } else {
        place_beside(temp, dest)
    }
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
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
