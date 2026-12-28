//! The files Whisper needs: which there are, and bringing one in.
//!
//! None is part of Splice and none is fetched unasked. What is fetched has its address, size and
//! checksum pinned here; it is written beside its place and put there only when it is right. A
//! fetch that was broken off goes on from where it was.

use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use sha2::{Digest as _, Sha256};

/// Where all of them are from, at one state of it.
const FROM: &str = "https://huggingface.co/ggerganov/whisper.cpp/resolve/5359861c739e955e79d9a303bcbc70fb988958b1";
/// That place, for people.
pub const PLACE: &str = "huggingface.co/ggerganov/whisper.cpp";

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
        about: "For speech in English. Hears the most hesitations and has the best word times.",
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
        about: "The fewest mistakes, for 99 languages. Slow without a quick processor.",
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

    /// Whether it is there. (It was checked before it was put there.)
    pub fn is_in(&self, folder: &Path) -> bool {
        std::fs::metadata(self.path(folder)).is_ok_and(|m| m.is_file() && m.len() == self.size)
    }

    fn part(&self, folder: &Path) -> PathBuf {
        folder.join(format!("{}.part", self.file))
    }

    /// How much of it an earlier fetch has left.
    pub fn begun(&self, folder: &Path) -> u64 {
        let there = std::fs::metadata(self.part(folder)).map_or(0, |m| m.len());
        if there < self.size { there } else { 0 }
    }

    /// Takes the model from `body`, which goes on at byte `from` of it (0, or [`Self::begun`]), and
    /// puts it into `folder`. `tell` is given the bytes that are there.
    pub fn receive(
        &self,
        folder: &Path,
        from: u64,
        body: &mut dyn Read,
        stop: &AtomicBool,
        tell: &mut dyn FnMut(u64),
    ) -> Result<PathBuf, String> {
        std::fs::create_dir_all(folder).map_err(|e| format!("The settings folder cannot be written: {e}"))?;
        let part = self.part(folder);
        let unwritten = |e: std::io::Error| format!("The model could not be written: {e}");
        let mut sum = Sha256::new();
        let mut file = if from > 0 {
            let mut f = OpenOptions::new().read(true).write(true).open(&part).map_err(unwritten)?;
            f.set_len(from).map_err(unwritten)?;
            // (To its end, where the writing goes on.)
            if copy(&mut f, &mut sum, from, stop)? != from {
                return Err("What was fetched before is not there any more. Fetch it again.".into());
            }
            f
        } else {
            File::create(&part).map_err(unwritten)?
        };
        let mut there = from;
        let mut block = vec![0u8; 1 << 16];
        loop {
            if stop.load(Ordering::Relaxed) {
                return Err("Stopped. What is there already is kept for the next time.".into());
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
            if there > self.size {
                break;
            }
            file.write_all(&block[..n]).map_err(unwritten)?;
            sum.update(&block[..n]);
            tell(there);
        }
        if there < self.size {
            return Err("The connection broke off. Fetch it again: it goes on from there.".into());
        }
        let right = there == self.size && hex(&sum.finalize()) == self.sha256;
        if !right {
            drop(file);
            let _ = std::fs::remove_file(&part);
            return Err("What came is not the model that was asked for, and was thrown away.".into());
        }
        file.sync_all().map_err(unwritten)?;
        drop(file);
        let to = self.path(folder);
        std::fs::rename(&part, &to).map_err(unwritten)?;
        Ok(to)
    }
}

fn copy(from: &mut File, sum: &mut Sha256, most: u64, stop: &AtomicBool) -> Result<u64, String> {
    let mut block = vec![0u8; 1 << 16];
    let mut n = 0;
    while n < most {
        if stop.load(Ordering::Relaxed) {
            return Err("Stopped.".into());
        }
        let want = block.len().min((most - n) as usize);
        match from.read(&mut block[..want]).map_err(|e| e.to_string())? {
            0 => break,
            k => {
                sum.update(&block[..k]);
                n += k as u64;
            }
        }
    }
    Ok(n)
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const DATA: &[u8] = b"a model of its own";

    fn model() -> Model {
        let sum: &'static str = Box::leak(hex(&Sha256::digest(DATA)).into_boxed_str());
        Model { id: "t", name: "T", about: "", file: "t.bin", size: DATA.len() as u64, sha256: sum, many: true }
    }

    fn folder(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("splice-models-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    fn take(m: &Model, d: &Path, from: u64, mut body: &[u8]) -> Result<PathBuf, String> {
        m.receive(d, from, &mut body, &AtomicBool::new(false), &mut |_| ())
    }

    #[test]
    fn a_fetch_that_breaks_off_goes_on_and_a_wrong_file_is_thrown_away() {
        let (m, d) = (model(), folder("resume"));
        assert!(take(&m, &d, 0, &DATA[..7]).unwrap_err().contains("goes on"));
        assert_eq!((m.begun(&d), m.is_in(&d)), (7, false));
        let at = take(&m, &d, 7, &DATA[7..]).unwrap();
        assert_eq!(std::fs::read(at).unwrap(), DATA);
        assert_eq!((m.begun(&d), m.is_in(&d)), (0, true));
        std::fs::remove_file(m.path(&d)).unwrap();
        // Another file of its size, and one that does not end.
        for wrong in [vec![0; DATA.len()], vec![0; DATA.len() + 9]] {
            assert!(take(&m, &d, 0, &wrong).unwrap_err().contains("thrown away"));
            assert_eq!((m.begun(&d), m.is_in(&d)), (0, false));
        }
        // A beginning that is not the model's own.
        assert!(take(&m, &d, 0, &[9; 5]).is_err());
        assert!(take(&m, &d, 5, &DATA[5..]).unwrap_err().contains("thrown away"));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_fetch_stops_when_it_is_told_to() {
        let (m, d) = (model(), folder("stop"));
        let e = m.receive(&d, 0, &mut &DATA[..], &AtomicBool::new(true), &mut |_| ()).unwrap_err();
        assert!(e.starts_with("Stopped") && !m.is_in(&d));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn every_model_is_pinned() {
        for m in &MODELS {
            assert!(m.sha256.len() == 64 && m.sha256.bytes().all(|b| b.is_ascii_hexdigit()), "{}", m.id);
            assert!(m.address().starts_with("https://") && !m.address().contains("/main/"), "{}", m.id);
            assert_eq!(named(m.id), Some(m));
        }
    }
}
