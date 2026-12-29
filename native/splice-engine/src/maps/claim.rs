//! One at a time works out a map whose frames hang together (a depth: two at once would begin the same
//! shot on two scales).

use std::collections::BTreeSet;
use std::fs::{File, TryLockError};
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};

use super::{Maps, files};

/// The maps that this process works on.
static HERE: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());

fn here() -> MutexGuard<'static, BTreeSet<PathBuf>> {
    HERE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Held while a map is worked out ([`Maps::claim`]).
pub struct Claim {
    path: PathBuf,
    /// Locked, where the disk can do that. (The system unlocks it however the process ends.)
    lock: Option<File>,
}

impl Drop for Claim {
    fn drop(&mut self) {
        // Before anybody here may ask again: they would be told of another window. And not by closing it: a
        // program that is just being started has the file as well.
        if let Some(Err(e)) = self.lock.as_ref().map(File::unlock) {
            log::warn!("a map stays taken: {e}");
        }
        here().remove(&self.path);
    }
}

/// Who else works on a map.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Other {
    /// This process: one that was just told to stop, and soon does.
    Here,
    /// Another window of Splice.
    Elsewhere,
}

impl Maps {
    /// Takes a map to work it out. What one that was killed has left half done is deleted.
    pub fn claim(&self, id: &str) -> Result<Claim, Other> {
        let path = self.lock_file(id);
        if !here().insert(path.clone()) {
            return Err(Other::Here);
        }
        let mut claim = Claim { path, lock: None };
        let file = std::fs::create_dir_all(self.root())
            .and_then(|()| File::options().create(true).truncate(false).write(true).open(&claim.path));
        // (Where there are no locks two windows are not kept apart.)
        match file.map_err(TryLockError::Error).and_then(|f| f.try_lock().map(|()| f)) {
            Ok(f) => claim.lock = Some(f),
            Err(TryLockError::WouldBlock) => return Err(Other::Elsewhere),
            Err(TryLockError::Error(e)) => log::warn!("a map cannot be kept from other windows: {e}"),
        }
        let half = self.folder(id).into_iter().flat_map(|f| files(&f).collect::<Vec<_>>());
        for f in half.filter(|f| f.file_name().to_string_lossy().ends_with(".part")) {
            let _ = std::fs::remove_file(f.path());
        }
        Ok(claim)
    }

    /// Beside the map's folder: that may go while it is worked out.
    pub(super) fn lock_file(&self, id: &str) -> PathBuf {
        self.root().join(format!("{id}.lock"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("splice-{name}-{}", std::process::id()))
    }

    /// Another run of this window that waits is never told of another window.
    #[test]
    fn who_waits_here_is_not_told_of_another_window() {
        let root = folder("claim-turns");
        let maps = Maps::new(&root);
        std::thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(|| {
                    for _ in 0..5000 {
                        assert_ne!(maps.claim("a").err(), Some(Other::Elsewhere));
                    }
                });
            }
        });
        std::fs::remove_dir_all(root).unwrap();
    }

    /// It ends though a program that was started meanwhile still has the file.
    #[test]
    fn it_ends_whoever_else_has_the_file() {
        let root = folder("claim-child");
        let maps = Maps::new(&root);
        let mine = maps.claim("a").unwrap();
        let child = mine.lock.as_ref().unwrap().try_clone().unwrap();
        drop(mine);
        assert!(maps.claim("a").is_ok());
        drop(child);
        std::fs::remove_dir_all(root).unwrap();
    }
}
