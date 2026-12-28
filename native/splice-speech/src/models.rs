//! The files Whisper needs: which there are, bringing one in, and telling a right one.
//!
//! None is part of Splice and none is fetched unasked. whisper.cpp trusts what is in a model's
//! file: a damaged one ends the program, or worse. So it is only ever given a file whose size and
//! checksum are on the list of its publisher's own ([`KNOWN`]), which is looked at each time before
//! one is read ([`check`]), also when the user has chosen the file.
//!
//! What is fetched is written beside its place and put there only when what is on the disk is right.
//! A fetch that was broken off goes on from where it was; of several windows only one fetches.

use std::fs::{File, OpenOptions, TryLockError};
use std::io::{Read, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use sha2::{Digest as _, Sha256};

use crate::Error;

/// Where all of them are from, at one state of it.
const FROM: &str = "https://huggingface.co/ggerganov/whisper.cpp/resolve/5359861c739e955e79d9a303bcbc70fb988958b1";
/// That place, for people.
pub const PLACE: &str = "huggingface.co/ggerganov/whisper.cpp";

/// Whisper's models as the publisher of whisper.cpp gives them, at that state: the file's name, its
/// size and its SHA-256.
#[rustfmt::skip]
pub static KNOWN: [(&str, u64, &str); 33] = [
    ("ggml-tiny.bin", 77_691_713, "be07e048e1e599ad46341c8d2a135645097a538221678b7acdd1b1919c6e1b21"),
    ("ggml-tiny-q5_1.bin", 32_152_673, "818710568da3ca15689e31a743197b520007872ff9576237bda97bd1b469c3d7"),
    ("ggml-tiny-q8_0.bin", 43_537_433, "c2085835d3f50733e2ff6e4b41ae8a2b8d8110461e18821b09a15c40c42d1cca"),
    ("ggml-tiny.en.bin", 77_704_715, "921e4cf8686fdd993dcd081a5da5b6c365bfde1162e72b08d75ac75289920b1f"),
    ("ggml-tiny.en-q5_1.bin", 32_166_155, "c77c5766f1cef09b6b7d47f21b546cbddd4157886b3b5d6d4f709e91e66c7c2b"),
    ("ggml-tiny.en-q8_0.bin", 43_550_795, "5bc2b3860aa151a4c6e7bb095e1fcce7cf12c7b020ca08dcec0c6d018bb7dd94"),
    ("ggml-base.bin", 147_951_465, "60ed5bc3dd14eea856493d334349b405782ddcaf0028d4b5df4088345fba2efe"),
    ("ggml-base-q5_1.bin", 59_707_625, "422f1ae452ade6f30a004d7e5c6a43195e4433bc370bf23fac9cc591f01a8898"),
    ("ggml-base-q8_0.bin", 81_768_585, "c577b9a86e7e048a0b7eada054f4dd79a56bbfa911fbdacf900ac5b567cbb7d9"),
    ("ggml-base.en.bin", 147_964_211, "a03779c86df3323075f5e796cb2ce5029f00ec8869eee3fdfb897afe36c6d002"),
    ("ggml-base.en-q5_1.bin", 59_721_011, "4baf70dd0d7c4247ba2b81fafd9c01005ac77c2f9ef064e00dcf195d0e2fdd2f"),
    ("ggml-base.en-q8_0.bin", 81_781_811, "a4d4a0768075e13cfd7e19df3ae2dbc4a68d37d36a7dad45e8410c9a34f8c87e"),
    ("ggml-small.bin", 487_601_967, "1be3a9b2063867b937e64e2ec7483364a79917e157fa98c5d94b5c1fffea987b"),
    ("ggml-small-q5_1.bin", 190_085_487, "ae85e4a935d7a567bd102fe55afc16bb595bdb618e11b2fc7591bc08120411bb"),
    ("ggml-small-q8_0.bin", 264_464_607, "49c8fb02b65e6049d5fa6c04f81f53b867b5ec9540406812c643f177317f779f"),
    ("ggml-small.en.bin", 487_614_201, "c6138d6d58ecc8322097e0f987c32f1be8bb0a18532a3f88f734d1bbf9c41e5d"),
    ("ggml-small.en-q5_1.bin", 190_098_681, "bfdff4894dcb76bbf647d56263ea2a96645423f1669176f4844a1bf8e478ad30"),
    ("ggml-small.en-q8_0.bin", 264_477_561, "67a179f608ea6114bd3fdb9060e762b588a3fb3bd00c4387971be4d177958067"),
    ("ggml-medium.bin", 1_533_763_059, "6c14d5adee5f86394037b4e4e8b59f1673b6cee10e3cf0b11bbdbee79c156208"),
    ("ggml-medium-q5_0.bin", 539_212_467, "19fea4b380c3a618ec4723c3eef2eb785ffba0d0538cf43f8f235e7b3b34220f"),
    ("ggml-medium-q8_0.bin", 823_369_779, "42a1ffcbe4167d224232443396968db4d02d4e8e87e213d3ee2e03095dea6502"),
    ("ggml-medium.en.bin", 1_533_774_781, "cc37e93478338ec7700281a7ac30a10128929eb8f427dda2e865faa8f6da4356"),
    ("ggml-medium.en-q5_0.bin", 539_225_533, "76733e26ad8fe1c7a5bf7531a9d41917b2adc0f20f2e4f5531688a8c6cd88eb0"),
    ("ggml-medium.en-q8_0.bin", 823_382_461, "43fa2cd084de5a04399a896a9a7a786064e221365c01700cea4666005218f11c"),
    ("ggml-large-v1.bin", 3_094_623_691, "7d99f41a10525d0206bddadd86760181fa920438b6b33237e3118ff6c83bb53d"),
    ("ggml-large-v2.bin", 3_094_623_691, "9a423fe4d40c82774b6af34115b8b935f34152246eb19e80e376071d3f999487"),
    ("ggml-large-v2-q5_0.bin", 1_080_732_091, "3a214837221e4530dbc1fe8d734f302af393eb30bd0ed046042ebf4baf70f6f2"),
    ("ggml-large-v2-q8_0.bin", 1_656_129_691, "fef54e6d898246a65c8285bfa83bd1807e27fadf54d5d4e81754c47634737e8c"),
    ("ggml-large-v3.bin", 3_095_033_483, "64d182b440b98d5203c4f9bd541544d84c605196c4f7b845dfa11fb23594d1e2"),
    ("ggml-large-v3-q5_0.bin", 1_081_140_203, "d75795ecff3f83b5faa89d1900604ad8c780abd5739fae406de19f23ecd98ad1"),
    ("ggml-large-v3-turbo.bin", 1_624_555_275, "1fc70f774d38eb169993ac391eea357ef47c88757ef72ee5943879b7e8e2bc69"),
    ("ggml-large-v3-turbo-q5_0.bin", 574_041_195, "394221709cd5ad1f40c46e6031ca61bce88931e6e088c188294c6d5a55ffa7e2"),
    ("ggml-large-v3-turbo-q8_0.bin", 874_188_075, "317eb69c11673c9de1e1f0d459b253999804ec71ac4c23c17ecf5fbe24e259a1"),
];

/// What [`check`] has found to be one of [`KNOWN`]: what whisper.cpp may read.
#[derive(Debug)]
pub struct Checked {
    path: PathBuf,
    /// The file that was read, still open: what lies at its path may be another by now.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code, reason = "it is only held"))]
    open: Option<File>,
    /// The name it has on the list.
    pub file: &'static str,
}

impl Checked {
    /// (For tests: without looking at the file.)
    #[doc(hidden)]
    pub fn of_list(path: PathBuf, file: &str) -> Option<Checked> {
        KNOWN.iter().find(|k| k.0 == file).map(|k| Checked { path, open: None, file: k.0 })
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

    /// It knows other languages than English.
    pub fn many(&self) -> bool {
        !self.file.contains(".en")
    }

    /// "small", "large-v3-turbo".
    pub fn kind(&self) -> &'static str {
        let name = self.file.trim_start_matches("ggml-").trim_end_matches(".bin");
        let name = name.split_once("-q").map_or(name, |n| n.0);
        name.trim_end_matches(".en")
    }
}

/// Whether a file has the size of one of [`KNOWN`]: whether it is worth checking.
pub fn may_be(path: &Path) -> Result<u64, Error> {
    let m = std::fs::metadata(path)?;
    if m.is_file() && KNOWN.iter().any(|k| k.1 == m.len()) { Ok(m.len()) } else { Err(Error::NoModel) }
}

/// Reads all of a file and finds it among [`KNOWN`]. `tell` is given how many bytes are read.
pub fn check(path: &Path, stop: &AtomicBool, tell: &mut dyn FnMut(u64)) -> Result<Checked, Error> {
    may_be(path)?;
    check_among(&KNOWN, path, stop, tell)
}

fn check_among(
    known: &[(&'static str, u64, &str)],
    path: &Path,
    stop: &AtomicBool,
    tell: &mut dyn FnMut(u64),
) -> Result<Checked, Error> {
    let file = open(path)?;
    let size = file.metadata()?.len();
    let sum = sum_of(&file, stop, tell)?;
    match known.iter().find(|k| k.1 == size && k.2 == sum) {
        Some(k) => Ok(Checked { path: path.into(), open: Some(file), file: k.0 }),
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

/// A model that can be fetched.
#[derive(Debug, PartialEq, Eq)]
pub struct Model {
    /// How it is called in the preferences and by the assistant.
    pub id: &'static str,
    pub name: &'static str,
    pub about: &'static str,
    pub file: &'static str,
    pub size: u64,
    pub sha256: &'static str,
    /// It knows other languages than English.
    pub many: bool,
}

/// They are, with the usual one first.
pub static MODELS: [Model; 4] = [
    Model {
        id: "english",
        name: "English",
        about: "For speech in English. Good, with the best word times.",
        file: "ggml-small.en-q5_1.bin",
        size: 190_098_681,
        sha256: "bfdff4894dcb76bbf647d56263ea2a96645423f1669176f4844a1bf8e478ad30",
        many: false,
    },
    Model {
        id: "languages",
        name: "Many languages",
        about: "For 99 languages; it finds out which is spoken.",
        file: "ggml-small-q5_1.bin",
        size: 190_085_487,
        sha256: "ae85e4a935d7a567bd102fe55afc16bb595bdb618e11b2fc7591bc08120411bb",
        many: true,
    },
    Model {
        id: "quick",
        name: "Quick",
        about: "Three times as fast, for 99 languages, with more mistakes.",
        file: "ggml-base.bin",
        size: 147_951_465,
        sha256: "60ed5bc3dd14eea856493d334349b405782ddcaf0028d4b5df4088345fba2efe",
        many: true,
    },
    Model {
        id: "best",
        name: "Best",
        about: "For 99 languages. Hears halting speech best. Five times as slow, with 1 GB of memory.",
        file: "ggml-large-v3-turbo-q5_0.bin",
        size: 574_041_195,
        sha256: "394221709cd5ad1f40c46e6031ca61bce88931e6e088c188294c6d5a55ffa7e2",
        many: true,
    },
];

pub fn named(id: &str) -> Option<&'static Model> {
    MODELS.iter().find(|m| m.id == id)
}

impl Model {
    pub fn address(&self) -> String {
        format!("{FROM}/{}", self.file)
    }

    /// Its size as it is told to people.
    pub fn megabytes(&self) -> u64 {
        (self.size + 500_000) / 1_000_000
    }

    pub fn path(&self, folder: &Path) -> PathBuf {
        folder.join(self.file)
    }

    /// Whether it is there, by its size. (It is checked before it is used.)
    pub fn is_in(&self, folder: &Path) -> bool {
        std::fs::metadata(self.path(folder)).is_ok_and(|m| m.is_file() && m.len() == self.size)
    }

    /// Takes the model's place in `folder` for this process alone, to fetch it or to throw it away.
    pub fn alone<'a>(&'a self, folder: &'a Path) -> Result<Alone<'a>, String> {
        let unwritten = |e: std::io::Error| format!("The settings folder cannot be written: {e}");
        std::fs::create_dir_all(folder).map_err(unwritten)?;
        let lock = folder.join(format!("{}.lock", self.file));
        let lock = File::options().write(true).create(true).truncate(false).open(lock).map_err(unwritten)?;
        match lock.try_lock() {
            Ok(()) => Ok(Alone { model: self, folder, _lock: Held(lock) }),
            Err(TryLockError::WouldBlock) => {
                Err("Another window of Splice is fetching this model. Wait until it is there.".into())
            }
            Err(TryLockError::Error(e)) => Err(unwritten(e)),
        }
    }
}

/// A lock on a file that ends with this. (Closing the file is not enough: a program that is just being
/// started has all our files open for a moment, and would go on holding it.)
pub(crate) struct Held(pub File);

impl Drop for Held {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

/// A model's place in a folder, which no other window writes to meanwhile.
pub struct Alone<'a> {
    model: &'a Model,
    folder: &'a Path,
    _lock: Held,
}

impl Alone<'_> {
    fn part(&self) -> PathBuf {
        self.folder.join(format!("{}.part", self.model.file))
    }

    /// How much of it an earlier fetch has left.
    pub fn begun(&self) -> u64 {
        let there = std::fs::metadata(self.part()).map_or(0, |m| m.len());
        if there < self.model.size { there } else { 0 }
    }

    /// Whether the right file is there already; an error when that could not be found out.
    pub fn is_right(&self, stop: &AtomicBool) -> Result<bool, Error> {
        Ok(self.model.is_in(self.folder)
            && sum_of(&open(&self.model.path(self.folder))?, stop, &mut |_| ())? == self.model.sha256)
    }

    /// Throws a damaged file away.
    pub fn remove(&self) {
        let _ = std::fs::remove_file(self.model.path(self.folder));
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
        let (m, part) = (self.model, self.part());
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
        let to = m.path(self.folder);
        std::fs::rename(&part, &to).map_err(unwritten)?;
        Ok(to)
    }
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const DATA: &[u8] = b"a model of its own";

    fn model(data: &[u8]) -> Model {
        let sum: &'static str = Box::leak(hex(&Sha256::digest(data)).into_boxed_str());
        Model { id: "t", name: "T", about: "", file: "t.bin", size: data.len() as u64, sha256: sum, many: true }
    }

    fn folder(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("splice-models-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    fn take(m: &Model, d: &Path, from: u64, mut body: &[u8]) -> Result<PathBuf, String> {
        m.alone(d).unwrap().receive(from, &mut body, &AtomicBool::new(false), &mut |_| ())
    }

    fn begun(m: &Model, d: &Path) -> u64 {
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
        let known = [("a.bin", m.size, m.sha256)];
        let c = check_among(&known, &f, &AtomicBool::new(false), &mut |_| ()).unwrap();
        // (On Windows that fails, as long as the file is open.)
        let _ = std::fs::rename(&other, &f);
        assert_eq!(std::fs::read(c.path()).unwrap(), DATA);
        drop(c);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn every_model_is_pinned() {
        for (file, size, sum) in &KNOWN {
            assert!(sum.len() == 64 && sum.bytes().all(|b| b.is_ascii_hexdigit()) && *size > 30_000_000, "{file}");
        }
        for m in &MODELS {
            assert!(KNOWN.contains(&(m.file, m.size, m.sha256)), "{}", m.id);
            let c = Checked { path: PathBuf::new(), open: None, file: m.file };
            assert_eq!(c.many(), m.many);
            assert!(m.address().starts_with("https://") && !m.address().contains("/main/"), "{}", m.id);
            assert_eq!(named(m.id), Some(m));
        }
        let kind = |file| Checked { path: PathBuf::new(), open: None, file }.kind();
        assert_eq!(["ggml-small.en-q5_1.bin", "ggml-large-v3-turbo-q5_0.bin"].map(kind), ["small", "large-v3-turbo"]);
    }

    #[test]
    fn a_file_that_is_not_on_the_list_is_refused_before_anything_reads_it() {
        let d = folder("check");
        std::fs::create_dir_all(&d).unwrap();
        let f = d.join("ggml-tiny-q5_1.bin");
        std::fs::write(&f, b"ggml, or so it says").unwrap();
        let no = || (AtomicBool::new(false), |_: u64| ());
        let look = |f: &Path| {
            let (stop, mut tell) = no();
            check(f, &stop, &mut tell).unwrap_err()
        };
        let e = look(&f).to_string();
        assert!(e.contains("not one of the speech models Splice accepts") && e.contains("ggml-tiny.bin"), "{e}");
        assert!(matches!(look(&d), Error::NoModel));
        // It has the size of one, and is another: a broken copy.
        File::create(&f).unwrap().set_len(32_152_673).unwrap();
        assert!(matches!(look(&f), Error::Damaged));
        std::fs::remove_dir_all(&d).unwrap();
    }
}
