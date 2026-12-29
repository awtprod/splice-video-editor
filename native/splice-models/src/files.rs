//! The files the nets are in: bringing one in, and telling a right one.
//!
//! None is part of Splice and none is fetched unasked. What reads them trusts what is in them, so it is
//! only ever given a file whose size and checksum are the ones written here or in the caller's list
//! ([`check`]); that is looked at each time before one is read.
//!
//! What is fetched is written beside its place and put there only when what is on the disk is right.
//! A fetch that was broken off goes on from where it was; of several windows only one fetches.

use std::fs::{File, OpenOptions, TryLockError};
use std::io::{Read, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use sha2::{Digest as _, Sha256};

use crate::{Error, hex};

/// A file of a model's, as its publisher gives it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ModelFile {
    /// The address it is at, without its name: a place that stays as it is.
    pub from: &'static str,
    pub name: &'static str,
    pub size: u64,
    pub sha256: &'static str,
}

/// What [`check`] has found to be one of the files it was given: what may be read.
#[derive(Debug)]
pub struct Checked {
    path: PathBuf,
    /// The file that was read, still open: what lies at its path may be another by now.
    open: Option<File>,
    /// The name it has on the list.
    pub file: &'static str,
}

impl Checked {
    /// (For tests: without looking at the file.)
    #[doc(hidden)]
    pub fn unread(path: PathBuf, file: &'static str) -> Checked {
        Checked { path, open: None, file }
    }

    /// Where the very file that was checked is read, for as long as this lives. (On Windows nobody can
    /// put another in its place, or write to it, while it is open: see [`open`].)
    pub fn path(&self) -> PathBuf {
        #[cfg(target_os = "linux")]
        if let Some(f) = &self.open {
            use std::os::fd::AsRawFd as _;
            return format!("/proc/self/fd/{}", f.as_raw_fd()).into();
        }
        self.path.clone()
    }

    /// All of it.
    pub fn bytes(&self) -> std::io::Result<Vec<u8>> {
        let Some(mut f) = self.open.as_ref() else { return std::fs::read(&self.path) };
        f.seek(SeekFrom::Start(0))?;
        let size = f.metadata()?.len();
        let mut all = Vec::with_capacity(usize::try_from(size).unwrap_or_default());
        f.take(size).read_to_end(&mut all)?;
        Ok(all)
    }
}

/// Reads all of a file and finds it among `known` by its size and checksum. `tell` is given how many
/// bytes are read.
pub fn check(known: &[ModelFile], path: &Path, stop: &AtomicBool, tell: &mut dyn FnMut(u64)) -> Result<Checked, Error> {
    let file = open(path)?;
    let size = file.metadata()?.len();
    if !known.iter().any(|k| k.size == size) {
        return Err(Error::NoModel);
    }
    let sum = sum_of(&file, stop, tell)?;
    match known.iter().find(|k| k.size == size && k.sha256 == sum) {
        Some(k) => Ok(Checked { path: path.into(), open: Some(file), file: k.name }),
        None => Err(Error::Damaged),
    }
}

/// Opens a file to be checked and read. (Windows keeps others from changing it meanwhile.)
fn open(path: &Path) -> std::io::Result<File> {
    let mut how = File::options();
    #[cfg(windows)]
    {
        const FILE_SHARE_READ: u32 = 1;
        std::os::windows::fs::OpenOptionsExt::share_mode(&mut how, FILE_SHARE_READ);
    }
    how.read(true).open(path)
}

/// The SHA-256 of what is on the disk.
fn sum_of(mut file: &File, stop: &AtomicBool, tell: &mut dyn FnMut(u64)) -> Result<String, Error> {
    let mut sum = Sha256::new();
    let (mut block, mut n) = (vec![0u8; 1 << 20], 0);
    loop {
        if stop.load(Ordering::Relaxed) {
            return Err(Error::Stopped);
        }
        match file.read(&mut block) {
            Ok(0) => return Ok(hex(&sum.finalize())),
            Ok(k) => {
                sum.update(&block[..k]);
                n += k as u64;
                tell(n);
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e.into()),
        }
    }
}

/// What a fetch that is stopped says.
pub const STOPPED: &str = "Stopped. What is there already is kept for the next time.";

/// Why the folder the models are in cannot be used.
fn unwritten(e: std::io::Error) -> String {
    format!("The settings folder cannot be written: {e}")
}

/// Takes what `name` stands for in `folder` for this process alone.
pub(crate) fn hold(folder: &Path, name: &str) -> Result<Held, String> {
    std::fs::create_dir_all(folder).map_err(unwritten)?;
    let lock = folder.join(format!("{name}.lock"));
    let lock = File::options().write(true).create(true).truncate(false).open(lock).map_err(unwritten)?;
    match lock.try_lock() {
        Ok(()) => Ok(Held(lock)),
        Err(TryLockError::WouldBlock) => Err(
            "Another window of Splice is fetching this model, or a fetch that was stopped is just ending. Try again in a moment.".into(),
        ),
        Err(TryLockError::Error(e)) => Err(unwritten(e)),
    }
}

impl ModelFile {
    pub fn address(&self) -> String {
        format!("{}/{}", self.from, self.name)
    }

    pub fn path(&self, folder: &Path) -> PathBuf {
        folder.join(self.name)
    }

    /// Whether it is there, by its size. (It is checked before it is used.)
    pub fn is_in(&self, folder: &Path) -> bool {
        std::fs::metadata(self.path(folder)).is_ok_and(|m| m.is_file() && m.len() == self.size)
    }

    /// Takes the file's place in `folder` for this process alone, to fetch it or to throw it away.
    pub fn alone(&self, folder: &Path) -> Result<Alone, String> {
        Ok(Alone { file: *self, folder: folder.into(), _lock: hold(folder, self.name)? })
    }

    /// Reads the file in `folder`, one of Splice's own, and checks it. A damaged one is deleted, and the
    /// error says so. `called`: the name of what it belongs to.
    pub fn checked_in(&self, folder: &Path, called: &str, stop: &AtomicBool) -> Result<Checked, Error> {
        let path = self.path(folder);
        match check(std::slice::from_ref(self), &path, stop, &mut |_| ()) {
            Err(Error::Damaged | Error::NoModel) => {
                self.throw_away(folder, called, stop)?;
                check(std::slice::from_ref(self), &path, stop, &mut |_| ())
            }
            checked => checked,
        }
    }

    /// Deletes the file, which was found damaged, and says so; what a newer fetch has begun stays. Not when
    /// it is right after all: another window may just have put it there.
    pub fn throw_away(&self, folder: &Path, called: &str, stop: &AtomicBool) -> Result<(), Error> {
        let e = format!("the file of “{called}” was damaged");
        let alone = self.alone(folder).map_err(|why| Error::Model(format!("{e}. {}", why.trim_end_matches('.'))))?;
        if alone.is_right(stop)? {
            return Ok(());
        }
        // (What is not gone is found damaged again the next time.)
        let _ = gone(&self.path(folder));
        Err(Error::Model(format!("{e} and is deleted. Fetch it again")))
    }
}

/// Deletes a file, if it is there.
fn gone(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// A lock on a file that ends with this. (Closing the file is not enough: a program that is just being
/// started has all our files open for a moment, and would go on holding it.)
pub struct Held(pub File);

impl Drop for Held {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

/// A file's place in a folder, which no other window writes to meanwhile.
pub struct Alone {
    file: ModelFile,
    folder: PathBuf,
    _lock: Held,
}

impl Alone {
    fn part(&self) -> PathBuf {
        self.folder.join(format!("{}.part", self.file.name))
    }

    /// How much of it an earlier fetch has left.
    pub fn begun(&self) -> u64 {
        let there = std::fs::metadata(self.part()).map_or(0, |m| m.len());
        if there < self.file.size { there } else { 0 }
    }

    /// Whether the right file is there already; an error when that could not be found out.
    pub fn is_right(&self, stop: &AtomicBool) -> Result<bool, Error> {
        Ok(self.file.is_in(&self.folder)
            && sum_of(&open(&self.file.path(&self.folder))?, stop, &mut |_| ())? == self.file.sha256)
    }

    /// Deletes the file, and what an earlier fetch has left of it.
    pub fn remove(&self) -> std::io::Result<()> {
        gone(&self.part())?;
        gone(&self.file.path(&self.folder))
    }

    /// Takes the model from `body`, which goes on at byte `from` of it (0, or [`Self::begun`]), and
    /// puts it in its place. `tell` is given the bytes that are there.
    pub fn receive(
        &self,
        from: u64,
        body: &mut dyn Read,
        stop: &AtomicBool,
        tell: &mut dyn FnMut(u64),
    ) -> Result<PathBuf, String> {
        let (m, part) = (self.file, self.part());
        let unwritten = |e: std::io::Error| format!("The model could not be written: {e}");
        let mut file = if from > 0 {
            let mut f = OpenOptions::new().write(true).open(&part).map_err(unwritten)?;
            if f.metadata().map_err(unwritten)?.len() < from {
                return Err("What was fetched before is not there any more. Fetch it again.".into());
            }
            f.set_len(from).map_err(unwritten)?;
            f.seek(SeekFrom::End(0)).map_err(unwritten)?;
            f
        } else {
            File::create(&part).map_err(unwritten)?
        };
        let mut there = from;
        let mut block = vec![0u8; 1 << 16];
        loop {
            if stop.load(Ordering::Relaxed) {
                return Err(STOPPED.into());
            }
            let n = match body.read(&mut block) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    return Err(format!("The connection broke off: {e}. Fetch it again: it goes on from there."));
                }
            };
            there += n as u64;
            if there > m.size {
                break;
            }
            file.write_all(&block[..n]).map_err(unwritten)?;
            tell(there);
        }
        if there < m.size {
            return Err("The connection broke off. Fetch it again: it goes on from there.".into());
        }
        file.sync_all().map_err(unwritten)?;
        drop(file);
        // What counts is what is on the disk, not what came.
        let right = there == m.size
            && match open(&part).map_err(Error::Io).and_then(|f| sum_of(&f, stop, &mut |_| ())) {
                Ok(sum) => sum == m.sha256,
                Err(Error::Stopped) => return Err(STOPPED.into()),
                Err(e) => return Err(format!("The model could not be read again: {e}")),
            };
        if !right {
            let _ = std::fs::remove_file(&part);
            return Err("What came is not the model that was asked for, and was thrown away.".into());
        }
        let to = m.path(&self.folder);
        std::fs::rename(&part, &to).map_err(unwritten)?;
        Ok(to)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DATA: &[u8] = b"a model of its own";

    fn model(data: &[u8]) -> ModelFile {
        let sum: &'static str = Box::leak(hex(&Sha256::digest(data)).into_boxed_str());
        ModelFile { from: "https://example.com", name: "t.bin", size: data.len() as u64, sha256: sum }
    }

    fn folder(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("splice-models-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    fn take(m: &ModelFile, d: &Path, from: u64, mut body: &[u8]) -> Result<PathBuf, String> {
        m.alone(d).unwrap().receive(from, &mut body, &AtomicBool::new(false), &mut |_| ())
    }

    fn begun(m: &ModelFile, d: &Path) -> u64 {
        m.alone(d).unwrap().begun()
    }

    #[test]
    fn a_fetch_that_breaks_off_goes_on_and_a_wrong_file_is_thrown_away() {
        let (m, d) = (model(DATA), folder("resume"));
        assert!(take(&m, &d, 0, &DATA[..7]).unwrap_err().contains("goes on"));
        assert_eq!((begun(&m, &d), m.is_in(&d)), (7, false));
        let at = take(&m, &d, 7, &DATA[7..]).unwrap();
        assert_eq!(std::fs::read(at).unwrap(), DATA);
        assert_eq!((begun(&m, &d), m.is_in(&d)), (0, true));
        assert!(m.alone(&d).unwrap().is_right(&AtomicBool::new(false)).unwrap());
        // (Stopped, it does not know.)
        assert!(m.alone(&d).unwrap().is_right(&AtomicBool::new(true)).is_err());
        std::fs::remove_file(m.path(&d)).unwrap();
        // Another file of its size, and one that does not end.
        for wrong in [vec![0; DATA.len()], vec![0; DATA.len() + 9]] {
            assert!(take(&m, &d, 0, &wrong).unwrap_err().contains("thrown away"));
            assert_eq!((begun(&m, &d), m.is_in(&d)), (0, false));
        }
        // A beginning that is not the model's own.
        assert!(take(&m, &d, 0, &[9; 5]).is_err());
        assert!(take(&m, &d, 5, &DATA[5..]).unwrap_err().contains("thrown away"));
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// Gives its data in two parts; between them something happens.
    struct Meanwhile<'a>(&'a [u8], Option<Box<dyn FnOnce() + 'a>>, &'a [u8]);

    impl Read for Meanwhile<'_> {
        fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
            if self.0.is_empty()
                && let Some(f) = self.1.take()
            {
                f();
                self.0 = self.2;
            }
            let n = self.0.len().min(b.len());
            b[..n].copy_from_slice(&self.0[..n]);
            self.0 = &self.0[n..];
            Ok(n)
        }
    }

    /// (On Windows a program that is started gets none of our files.)
    #[cfg(unix)]
    #[test]
    fn a_program_that_is_being_started_does_not_go_on_holding_the_place() {
        let (m, d) = (model(b"any"), folder("held"));
        let mine = m.alone(&d).unwrap();
        let _starting = mine._lock.0.try_clone().unwrap();
        drop(mine);
        assert_eq!(m.alone(&d).err(), None);
    }

    #[test]
    fn two_windows_do_not_spoil_each_other_s_model() {
        let data: Vec<u8> = (0..40_000u32).map(|i| (i % 251) as u8 + 1).collect();
        let (m, d) = (model(&data), folder("two"));
        let refused = std::cell::RefCell::new(None);
        let other = || *refused.borrow_mut() = Some(m.alone(&d).err());
        let mut body = Meanwhile(&data[..20_000], Some(Box::new(other)), &data[20_000..]);
        let stop = AtomicBool::new(false);
        let at = m.alone(&d).unwrap().receive(0, &mut body, &stop, &mut |_| ()).unwrap();
        drop(body);
        assert!(refused.into_inner().flatten().is_some_and(|e| e.contains("Another window")));
        assert!(std::fs::read(at).unwrap() == data);
        // Something else that writes to the file meanwhile is noticed: it is the file that is checked.
        let part = d.join("t.bin.part");
        let spoil = || {
            let mut f = OpenOptions::new().write(true).open(&part).unwrap();
            f.write_all(&[0; 9]).unwrap();
        };
        let mut body = Meanwhile(&data[..20_000], Some(Box::new(spoil)), &data[20_000..]);
        let e = m.alone(&d).unwrap().receive(0, &mut body, &stop, &mut |_| ()).unwrap_err();
        assert!(e.contains("thrown away"), "{e}");
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_damaged_file_goes_and_what_a_new_fetch_has_begun_stays() {
        let (m, d) = (model(DATA), folder("damaged"));
        assert!(take(&m, &d, 0, &DATA[..7]).is_err());
        std::fs::write(m.path(&d), vec![0; DATA.len()]).unwrap();
        let e = m.checked_in(&d, "Any", &AtomicBool::new(false)).unwrap_err().to_string();
        assert!(e.contains("“Any” was damaged and is deleted"), "{e}");
        assert_eq!((begun(&m, &d), m.path(&d).exists()), (7, false));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_fetch_stops_when_it_is_told_to() {
        let (m, d) = (model(DATA), folder("stop"));
        let stop = AtomicBool::new(true);
        let e = m.alone(&d).unwrap().receive(0, &mut &DATA[..], &stop, &mut |_| ()).unwrap_err();
        assert!(e.starts_with("Stopped") && !m.is_in(&d));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn what_is_read_is_the_file_that_was_checked() {
        let (m, d) = (model(DATA), folder("swap"));
        std::fs::create_dir_all(&d).unwrap();
        let (f, other) = (d.join("a.bin"), d.join("b.bin"));
        std::fs::write(&f, DATA).unwrap();
        std::fs::write(&other, b"hostile").unwrap();
        let c = check(&[m], &f, &AtomicBool::new(false), &mut |_| ()).unwrap();
        // (On Windows that fails, as long as the file is open.)
        let _ = std::fs::rename(&other, &f);
        assert_eq!(std::fs::read(c.path()).unwrap(), DATA);
        assert_eq!(c.bytes().unwrap(), DATA);
        drop(c);
        std::fs::remove_dir_all(&d).unwrap();
    }
}
