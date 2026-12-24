//! Putting a finished file at its name without replacing one that appeared there meanwhile.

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
}
