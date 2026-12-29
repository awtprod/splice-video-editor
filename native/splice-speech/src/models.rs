//! The files Whisper needs: which there are, bringing one in, and telling a right one.
//!
//! None is part of Splice and none is fetched unasked. whisper.cpp trusts what is in a model's
//! file: a damaged one ends the program, or worse. So it is only ever given a file whose size and
//! checksum are on the list of its publisher's own ([`KNOWN`]), which is looked at each time before
//! one is read ([`check`]), also when the user has chosen the file.
//!
//! How a file is fetched, checked and thrown away is [`splice_models`]'s.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use splice_models::ModelFile;
pub use splice_models::files::{Alone, STOPPED};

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

/// One of [`KNOWN`] as a file to fetch and check.
const fn known(k: (&'static str, u64, &'static str)) -> ModelFile {
    ModelFile { from: FROM, name: k.0, size: k.1, sha256: k.2 }
}

/// What [`check`] has found to be one of [`KNOWN`]: what whisper.cpp may read.
#[derive(Debug)]
pub struct Checked(splice_models::Checked);

impl Checked {
    /// (For tests: without looking at the file.)
    #[doc(hidden)]
    pub fn of_list(path: PathBuf, file: &str) -> Option<Checked> {
        KNOWN.iter().find(|k| k.0 == file).map(|k| Checked(splice_models::Checked::unread(path, k.0)))
    }

    /// Where the very file that was checked is read, for as long as this lives.
    pub fn path(&self) -> PathBuf {
        self.0.path()
    }

    /// It knows other languages than English.
    pub fn many(&self) -> bool {
        !self.0.file.contains(".en")
    }

    /// "small", "large-v3-turbo".
    pub fn kind(&self) -> &'static str {
        let name = self.0.file.trim_start_matches("ggml-").trim_end_matches(".bin");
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
    Ok(Checked(splice_models::check(&KNOWN.map(known), path, stop, tell)?))
}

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
    /// The file it is in, where it comes from and what is in it.
    pub const fn known(&self) -> ModelFile {
        known((self.file, self.size, self.sha256))
    }

    pub fn address(&self) -> String {
        self.known().address()
    }

    /// Its size as it is told to people.
    pub fn megabytes(&self) -> u64 {
        splice_models::megabytes(self.size)
    }

    pub fn path(&self, folder: &Path) -> PathBuf {
        self.known().path(folder)
    }

    /// Whether it is there, by its size. (It is checked before it is used.)
    pub fn is_in(&self, folder: &Path) -> bool {
        self.known().is_in(folder)
    }

    /// Takes the model's place in `folder` for this process alone, to fetch it or to throw it away.
    pub fn alone(&self, folder: &Path) -> Result<Alone, String> {
        self.known().alone(folder)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("splice-models-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn every_model_is_pinned() {
        for (file, size, sum) in &KNOWN {
            assert!(sum.len() == 64 && sum.bytes().all(|b| b.is_ascii_hexdigit()) && *size > 30_000_000, "{file}");
        }
        for m in &MODELS {
            assert!(KNOWN.contains(&(m.file, m.size, m.sha256)), "{}", m.id);
            let c = Checked::of_list(PathBuf::new(), m.file).unwrap();
            assert_eq!(c.many(), m.many);
            assert!(m.address().starts_with("https://") && !m.address().contains("/main/"), "{}", m.id);
            assert_eq!(named(m.id), Some(m));
        }
        let kind = |file| Checked::of_list(PathBuf::new(), file).unwrap().kind();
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
        std::fs::File::create(&f).unwrap().set_len(32_152_673).unwrap();
        assert!(matches!(look(&f), Error::Damaged));
        std::fs::remove_dir_all(&d).unwrap();
    }
}
