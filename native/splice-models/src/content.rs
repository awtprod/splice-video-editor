//! What tells a media file from others: what is worked out from one is kept by this, and not by where it
//! is (transcripts, separated sound, maps of the picture).

use std::collections::HashMap;
use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::SystemTime;

use sha2::{Digest as _, Sha256};

use crate::hex;

/// What a media file is: how long it is, what is in parts all through it, and when it was written.
/// A file that is moved or renamed is still the same; one that was written again is another, also
/// where it is as long as before.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Content {
    /// Its size and parts of it.
    parts: String,
    /// Nanoseconds since 1970.
    written: u64,
}

impl Content {
    /// [`Content::of`], read once for as long as the file at `path` has the same size and time.
    pub fn known(path: &Path) -> std::io::Result<Content> {
        type Known = HashMap<PathBuf, (u64, SystemTime, Content)>;
        static KNOWN: LazyLock<Mutex<Known>> = LazyLock::new(Mutex::default);
        let known = || KNOWN.lock().unwrap_or_else(|e| e.into_inner());
        let m = std::fs::metadata(path)?;
        let (long, written) = (m.len(), m.modified()?);
        if let Some((l, w, c)) = known().get(path)
            && (*l, *w) == (long, written)
        {
            return Ok(c.clone());
        }
        let content = Content::of(path)?;
        // (Not what was written again since.)
        if std::fs::metadata(path).is_ok_and(|m| m.len() == long && m.modified().is_ok_and(|w| w == written)) {
            known().insert(path.into(), (long, written, content.clone()));
        }
        Ok(content)
    }

    /// Reads it from the file's size, the time it was written and 64 parts of 16 kB spread evenly
    /// over it (1 MB in all, however large it is).
    pub fn of(path: &Path) -> std::io::Result<Content> {
        const PART: u64 = 1 << 14;
        const PARTS: u64 = 64;
        let mut f = std::fs::File::open(path)?;
        let m = f.metadata()?;
        let since = m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).unwrap_or_default();
        let mut sum = Sha256::new();
        sum.update(m.len().to_le_bytes());
        for i in 0..PARTS {
            let last = u128::from(m.len().saturating_sub(PART));
            f.seek(SeekFrom::Start((last * u128::from(i) / u128::from(PARTS - 1)) as u64))?;
            let mut part = Vec::with_capacity(PART as usize);
            (&mut f).take(PART).read_to_end(&mut part)?;
            sum.update(&part);
        }
        let written = u64::try_from(since.as_nanos()).unwrap_or(u64::MAX);
        Ok(Content { parts: hex(&sum.finalize()[..16]), written })
    }

    /// The same file, of whose sounds another than its usual one is heard.
    pub fn stream(&self, n: usize) -> Content {
        Content { parts: format!("{}s{n}", self.parts), written: self.written }
    }

    /// It as the name of a file, and [back](Self::named).
    pub fn name(&self) -> String {
        format!("{}-{}", self.parts, self.written)
    }

    pub fn named(name: &str) -> Option<Content> {
        let (parts, written) = name.split_once('-')?;
        let (sum, stream) = parts.split_once('s').unwrap_or((parts, "0"));
        let fair = sum.len() == 32 && sum.bytes().all(|b| b.is_ascii_hexdigit()) && stream.parse::<usize>().is_ok();
        fair.then_some(Content { parts: parts.into(), written: written.parse().ok()? })
    }

    /// Whether it is this file still, on a disk that keeps times less exactly (to two seconds).
    pub fn is(&self, o: &Content) -> bool {
        const SECOND: u64 = 1_000_000_000;
        let whole = self.written.is_multiple_of(SECOND) || o.written.is_multiple_of(SECOND);
        self.parts == o.parts && (self.written == o.written || whole && self.written.abs_diff(o.written) <= 2 * SECOND)
    }

    /// Whether they are as long, and the same in the parts that are looked at, whenever written.
    pub fn same_parts(&self, o: &Content) -> bool {
        self.parts == o.parts
    }

    /// When it was written, nanoseconds since 1970.
    pub fn written(&self) -> u64 {
        self.written
    }
}
