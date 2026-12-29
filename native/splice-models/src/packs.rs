//! The nets that can be fetched, each with all its files, at one state of where they are published.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use crate::files::{Checked, ModelFile, hold};
use crate::{Error, megabytes};

/// What one feature needs.
#[derive(Debug, PartialEq, Eq)]
pub struct Pack {
    /// How it is called by the assistant, and its folder's name.
    pub id: &'static str,
    pub name: &'static str,
    /// What it is for.
    pub about: &'static str,
    /// The licence of what is fetched.
    pub licence: &'static str,
    /// Where it comes from, for people.
    pub place: &'static str,
    pub files: &'static [ModelFile],
}

macro_rules! file {
    ($from:literal, $name:literal, $size:literal, $sha256:literal) => {
        ModelFile { from: concat!("https://huggingface.co/", $from), name: $name, size: $size, sha256: $sha256 }
    };
}

/// All of them.
#[rustfmt::skip]
pub static PACKS: [Pack; 4] = [
    Pack {
        id: "voice",
        name: "Voice",
        about: "Isolates a voice: takes noise, hum and room out from under what is said.",
        licence: "MIT or Apache-2.0 (DeepFilterNet3, Hendrik Schröter)",
        place: "huggingface.co/soniqo/DeepFilterNet3-ONNX",
        files: &[
            file!("soniqo/DeepFilterNet3-ONNX/resolve/63d8ba442ba900143c468b798e94a04009b2f0c9", "deepfilter.onnx",
                8_608_859, "e1157049059434ae0d5857e32c812abea227b975e946b2eb64d001abbce156d3"),
        ],
    },
    Pack {
        id: "stems",
        name: "Music",
        about: "Takes music apart: voice, drums, bass, and everything else.",
        licence: "MIT (Hybrid Transformer Demucs, Meta)",
        place: "huggingface.co/smank/htdemucs-onnx",
        files: &[
            file!("smank/htdemucs-onnx/resolve/fb1fd25aa6260c253d86bbb4aa26b73aebc79f10", "htdemucs.onnx",
                304_321_552, "d2b401f322558cd57d67a752ed7be3fa55178a0626011eda8ac7bb74e17280c0"),
        ],
    },
    Pack {
        id: "subject",
        name: "Subject",
        about: "Follows a person or a thing you click on through a shot, for a mask of it.",
        licence: "Apache-2.0 (EdgeTAM, Meta)",
        place: "huggingface.co/jax-image-tools/edgetam-video-onnx",
        files: &[
            file!("jax-image-tools/edgetam-video-onnx/resolve/8ca3d3e4169938e65b552cdf14542fde25e8badb", "vision_encoder.onnx",
                19_826_101, "57fe1a2b3d500813fe4987c4209b856920f187ab0b7723d81586b607ea2cffc1"),
            file!("jax-image-tools/edgetam-video-onnx/resolve/8ca3d3e4169938e65b552cdf14542fde25e8badb", "memory_attention.onnx",
                20_914_958, "6477d775639905945949508c08a2c652d01e5933c0eb00a02225ae5f6aa1602c"),
            file!("jax-image-tools/edgetam-video-onnx/resolve/8ca3d3e4169938e65b552cdf14542fde25e8badb", "memory_encoder.onnx",
                6_692_568, "035b30f8fb1f7c99211ada6eb9d72f0819de819ef94310b14e8147dc97f120ec"),
            file!("jax-image-tools/edgetam-video-onnx/resolve/8ca3d3e4169938e65b552cdf14542fde25e8badb", "mask_decoder.onnx",
                17_800_677, "ee24ee1cae6ecc71889912c1893e08b09f645bb63875108ccd180f7218a3647d"),
        ],
    },
    Pack {
        id: "depth",
        name: "Depth",
        about: "Works out how far away everything in a shot is, for a mask by distance.",
        licence: "Apache-2.0 (Depth Anything V2 Small)",
        place: "huggingface.co/onnx-community/depth-anything-v2-small",
        files: &[
            file!("onnx-community/depth-anything-v2-small/resolve/4472b7362082ad9968fee890ca0f1e5aca36b93d/onnx", "model.onnx",
                99_060_839, "afb6a5c28f3b6bf1618c6e43f02073ef9dfdc70e937502d51603e57b0a1df10c"),
        ],
    },
];

/// What the lock of a whole pack is called.
const WHOLE: &str = "pack";

pub fn named(id: &str) -> Option<&'static Pack> {
    PACKS.iter().find(|p| p.id == id)
}

impl Pack {
    pub fn size(&self) -> u64 {
        self.files.iter().map(|f| f.size).sum()
    }

    /// Its size as it is told to people.
    pub fn megabytes(&self) -> u64 {
        megabytes(self.size())
    }

    /// Its own folder in the folder of all of them.
    pub fn folder(&self, all: &Path) -> PathBuf {
        all.join(self.id)
    }

    /// Whether it is there: all its files, by their sizes. (Each is checked before it is used.)
    pub fn is_in(&self, all: &Path) -> bool {
        let folder = self.folder(all);
        self.files.iter().all(|f| f.is_in(&folder))
    }

    /// How many bytes of it are on the disk, also of a fetch that was stopped.
    pub fn there(&self, all: &Path) -> u64 {
        let folder = self.folder(all);
        let size = |f: String| std::fs::metadata(folder.join(f)).map_or(0, |m| m.len());
        self.files.iter().map(|f| size(f.name.into()) + size(format!("{}.part", f.name))).sum()
    }

    /// One of its files, read and checked: what [`crate::Net::open`] takes. A damaged one is deleted.
    pub fn checked(&self, all: &Path, file: &str, stop: &AtomicBool) -> Result<Checked, Error> {
        let f = self.files.iter().find(|f| f.name == file).ok_or(Error::NoModel)?;
        f.checked_in(&self.folder(all), self.name, stop)
    }

    /// Brings all its files in, `one` after another. Nobody removes it from the first to the last.
    pub fn fetch(&self, all: &Path, one: &mut dyn FnMut(&ModelFile) -> Result<(), String>) -> Result<(), String> {
        let _held = hold(&self.folder(all), WHOLE)?;
        self.files.iter().try_for_each(one)?;
        // (A file that was there may have been found damaged since.)
        match self.is_in(all) {
            true => Ok(()),
            false => Err(format!("A part of the model “{}” has gone meanwhile. Fetch it again.", self.name)),
        }
    }

    /// Deletes it: all of it, or nothing while it is being fetched.
    pub fn remove(&self, all: &Path) -> Result<(), String> {
        let folder = self.folder(all);
        let _held = hold(&folder, WHOLE)?;
        let files = self.files.iter().map(|f| f.alone(&folder)).collect::<Result<Vec<_>, _>>()?;
        let unremoved = |e| format!("“{}” could not be removed: {e}", self.name);
        files.iter().try_for_each(|f| f.remove().map_err(unremoved))
    }
}

#[cfg(test)]
mod tests {
    use std::fs::File;

    use super::*;

    #[test]
    fn every_file_is_pinned() {
        for p in &PACKS {
            assert_eq!(named(p.id), Some(p));
            assert!(!p.files.is_empty() && !p.licence.is_empty(), "{}", p.id);
            for f in p.files {
                assert!(f.sha256.len() == 64 && f.sha256.bytes().all(|b| b.is_ascii_hexdigit()), "{}", f.name);
                let address = f.address();
                assert!(address.starts_with(&format!("https://{}/resolve/", p.place)), "{address}");
                let state = address.split("/resolve/").nth(1).and_then(|a| a.split('/').next()).unwrap();
                assert!(state.len() == 40 && state.bytes().all(|b| b.is_ascii_hexdigit()), "{address}");
            }
        }
    }

    /// Another window's Remove, while a pack is fetched: at each file, and between two.
    #[test]
    fn a_pack_that_is_being_fetched_is_not_removed_in_part() {
        let d = std::env::temp_dir().join(format!("splice-pack-busy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let p = named("subject").unwrap();
        let put = |f: &ModelFile| File::create(f.path(&p.folder(&d))).unwrap().set_len(f.size).unwrap();
        let refused = || {
            let before = p.there(&d);
            let e = p.remove(&d).unwrap_err();
            assert!(e.contains("Another window of Splice") && p.there(&d) == before, "{e}");
        };
        let mut one = |f: &ModelFile| {
            refused();
            put(f);
            Ok(())
        };
        p.fetch(&d, &mut one).unwrap();
        // One who holds a file alone (it is found damaged, say) is enough.
        let third = p.files[2].alone(&p.folder(&d)).unwrap();
        refused();
        drop(third);
        // What has gone by the end is not said to be there.
        let mut lose = |f: &ModelFile| std::fs::remove_file(f.path(&p.folder(&d))).map_err(|e| e.to_string());
        assert!(p.fetch(&d, &mut lose).unwrap_err().contains("has gone meanwhile"));
        p.remove(&d).unwrap();
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_pack_is_there_when_all_its_files_are_and_goes_as_a_whole() {
        let d = std::env::temp_dir().join(format!("splice-pack-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let p = named("subject").unwrap();
        std::fs::create_dir_all(p.folder(&d)).unwrap();
        let put = |name: &str, size: u64| File::create(p.folder(&d).join(name)).unwrap().set_len(size).unwrap();
        for f in p.files {
            assert!(!p.is_in(&d), "{} is missing", f.name);
            put(f.name, f.size);
        }
        assert!(p.is_in(&d) && p.there(&d) == p.size());
        // One of the right size with something else in it is not given to anybody, and goes.
        let stop = AtomicBool::new(false);
        let e = p.checked(&d, "memory_encoder.onnx", &stop).unwrap_err().to_string();
        assert!(e.contains("“Subject” was damaged and is deleted") && !p.is_in(&d), "{e}");
        assert!(matches!(p.checked(&d, "../x", &stop), Err(Error::NoModel)));
        put("mask_decoder.onnx.part", 5);
        p.remove(&d).unwrap();
        assert_eq!(p.there(&d), 0);
        std::fs::remove_dir_all(&d).unwrap();
    }
}
