//! What a media file is, whatever it is called and wherever it is: what Splice works out of a file
//! once (its words, its depth) is kept under this.

use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::Path;

use sha2::{Digest as _, Sha256};

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// 32 hex digits made of `text`: the name of what is worked out with these settings.
pub fn id_of(text: &str) -> String {
    hex(&Sha256::digest(text)[..16])
}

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

    /// It as text: a file's name is made of it.
    pub fn name(&self) -> String {
        format!("{}-{}", self.parts, self.written)
    }

    /// [`Content::name`], read again (`None`: no such name).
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

    /// Whether it is as long and has the same in it, whenever it was written.
    pub fn same_parts(&self, o: &Content) -> bool {
        self.parts == o.parts
    }

    /// When it was written, nanoseconds since 1970.
    pub fn written(&self) -> u64 {
        self.written
    }
}
