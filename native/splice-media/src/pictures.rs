//! Image sequences: an export whose every frame is a file of its own, in a new folder.
//!
//! | Kind | Samples | Alpha |
//! |---|---|---|
//! | PNG | R'G'B', 8 bits | when asked for |
//! | TIFF | R'G'B', 16 bits, not compressed | no |
//! | DPX | R'G'B', 10 bits | no |
//! | OpenEXR | linear light, half floats, 1.0 = white | no |
//!
//! A sequence is asked for by the name one picture of it would have (`shots/cut.png`), and is
//! the folder of that name (`shots/cut/cut_000001.png`, and on). It is written under another name
//! and gets its own when it is complete. It never replaces anything: when there is a folder of that
//! name already, it is `cut 2`. The pictures carry no sound and no frame rate.

use std::io::{ErrorKind, Result};
use std::path::{Path, PathBuf};

use ffmpeg_next::format::Pixel;

/// A kind of picture file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize)]
pub enum Picture {
    Png { alpha: bool },
    Tiff,
    Dpx,
    Exr,
}

impl Picture {
    /// By its preset's name.
    pub fn parse(name: &str) -> Option<Picture> {
        Some(match name {
            "png" => Picture::Png { alpha: false },
            "png_alpha" => Picture::Png { alpha: true },
            "tiff" => Picture::Tiff,
            "dpx" => Picture::Dpx,
            "exr" => Picture::Exr,
            _ => return None,
        })
    }

    /// The extension of its files.
    pub fn extension(self) -> &'static str {
        match self {
            Picture::Png { .. } => "png",
            Picture::Tiff => "tif",
            Picture::Dpx => "dpx",
            Picture::Exr => "exr",
        }
    }

    /// Whether a file name's extension is one of a picture that can be written.
    pub fn is_extension(e: &str) -> bool {
        ["png", "tif", "tiff", "dpx", "exr"].iter().any(|k| e.eq_ignore_ascii_case(k))
    }

    pub(crate) fn encoder(self) -> &'static str {
        match self {
            Picture::Png { .. } => "png",
            Picture::Tiff => "tiff",
            Picture::Dpx => "dpx",
            Picture::Exr => "exr",
        }
    }

    pub(crate) fn options(self) -> &'static [(&'static str, &'static str)] {
        match self {
            Picture::Png { .. } => &[("pred", "paeth")],
            Picture::Tiff => &[("compression_algo", "raw")],
            Picture::Dpx => &[],
            Picture::Exr => &[("format", "half"), ("compression", "zip1")],
        }
    }

    /// What its encoder takes.
    pub(crate) fn wants(self) -> Pixel {
        match self {
            Picture::Png { alpha: false } => Pixel::RGB24,
            Picture::Png { alpha: true } => Pixel::RGBA,
            Picture::Tiff => Pixel::RGB48LE,
            Picture::Dpx => Pixel::GBRP10LE,
            Picture::Exr => Pixel::GBRPF32LE,
        }
    }

    /// Whether its samples say what colour they are. Viewers read a PNG or a TIFF without a label as
    /// they do every other; with the camera's curve named in it, some would change the picture.
    pub(crate) fn labelled(self) -> bool {
        matches!(self, Picture::Dpx | Picture::Exr)
    }
}

/// The folder a sequence asked for as `path` is to be: that name without the picture's extension.
pub fn folder_of(path: &Path) -> PathBuf {
    match path.extension().and_then(|e| e.to_str()) {
        Some(e) if Picture::is_extension(e) => path.with_extension(""),
        _ => path.to_path_buf(),
    }
}

/// The files of the sequence `path` while it is in `temp`, as FFmpeg's `image2` writes them (a `%`
/// of the names' own is two).
pub(crate) fn pattern(temp: &Path, path: &Path, kind: Picture) -> PathBuf {
    let folder = folder_of(path);
    let name = folder.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "picture".into());
    let mut out = temp.as_os_str().to_string_lossy().replace('%', "%%");
    out.push(std::path::MAIN_SEPARATOR);
    out.push_str(&name.replace('%', "%%"));
    out.push_str(&format!("_%06d.{}", kind.extension()));
    PathBuf::from(out)
}

/// Gives the folder `temp` the name `folder`, or the first free one beside it (`cut 2`): the name
/// it got.
pub(crate) fn place(temp: &Path, folder: &Path) -> Result<PathBuf> {
    for n in 1..1000 {
        let mut to = folder.as_os_str().to_os_string();
        if n > 1 {
            to.push(format!(" {n}"));
        }
        let to = PathBuf::from(to);
        // (There is no hard link to a folder that would look and place in one step. What a name
        // taken in between can lose is an empty folder: one with files in it is never replaced.)
        if to.symlink_metadata().is_ok() {
            continue;
        }
        match std::fs::rename(temp, &to) {
            Err(_) if to.symlink_metadata().is_ok() => continue,
            done => return done.map(|()| to),
        }
    }
    Err(ErrorKind::AlreadyExists.into())
}

/// The bytes of the files in a sequence's folder.
pub(crate) fn bytes(folder: &Path) -> u64 {
    let files = std::fs::read_dir(folder).into_iter().flatten().flatten();
    files.filter_map(|f| f.metadata().ok()).map(|m| m.len()).sum()
}
