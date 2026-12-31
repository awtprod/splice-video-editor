//! What Splice and its bridge programs say to each other, over the bridge's standard input and
//! output. Every message is
//!
//! ```text
//! "SBR1"   head length (u32, little-endian)   body length (u64, little-endian)   head (JSON)   body
//! ```
//!
//! Splice asks ([`Ask`]), the bridge answers ([`Answer`]) in any order, by `id`. The body of `open`
//! is the clip's path in the system's own characters ([`path_bytes`]); the body of a frame is its
//! picture, 16-bit RGBA, little-endian, opaque, rows without gaps. Neither side trusts the other's
//! numbers: a head is at most [`MAX_HEAD`] bytes, and a body no more than the reader expects.

use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use crate::settings::RawSettings;

pub const MAGIC: [u8; 4] = *b"SBR1";
/// Raised when a message changes its meaning; both sides refuse any other number.
pub const PROTOCOL: u32 = 2;
pub const MAX_HEAD: usize = 64 << 10;
/// The longest path sent with `open`.
pub const MAX_PATH: u64 = 64 << 10;
/// The widest and highest picture (what the engine draws on one texture).
pub const MAX_SIDE: u32 = 16384;

/// How a refusal ends when only a newer Splice helps (installing the library again does not).
pub const UPDATE_SPLICE: &str = "Look for a newer Splice.";

/// What Splice asks.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "ask", rename_all = "camelCase")]
pub enum Ask {
    /// Open the clip whose path is the body. Once, before any frame.
    Open {
        id: u64,
    },
    Frame {
        id: u64,
        index: u64,
        scale: u32,
        look: Look,
    },
}

/// What the bridge answers.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "answer", rename_all = "camelCase")]
pub enum Answer {
    /// First of all, unasked: the library is loaded and understood.
    Ready {
        protocol: u32,
        library: LibraryInfo,
    },
    Clip {
        id: u64,
        clip: ClipInfo,
    },
    /// The body is the picture.
    #[serde(rename_all = "camelCase")]
    Frame {
        id: u64,
        index: u64,
        width: u32,
        height: u32,
        /// Settings the library did not take ([`Look`]'s keys, as `vendor::unapplied`).
        #[serde(default)]
        unapplied: Vec<String>,
    },
    /// The library says that the camera dropped this frame while it recorded: there is no picture,
    /// and nothing has failed.
    Dropped {
        id: u64,
    },
    /// `id` 0: nothing can be done with this library (the bridge ends after saying so).
    Error {
        id: u64,
        why: String,
    },
}

/// The vendor library a bridge loaded.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryInfo {
    /// The release it names itself; empty when it names none.
    pub version: String,
    /// The generation of its interface.
    pub interface: String,
    /// The same as a number that grows: the first release with this interface.
    #[serde(default)]
    pub generation: u32,
    /// It is later than the releases Splice knows, and did not answer the question that would show
    /// whether it calls back as they do: the bridge need not wait for that again (`--silent`).
    #[serde(default)]
    pub silent: bool,
}

impl LibraryInfo {
    /// The library for people: "6.0.1", or what is known when it names no release.
    pub fn release(&self) -> String {
        if self.version.is_empty() {
            format!("(version unknown, interface {})", self.interface)
        } else {
            self.version.clone()
        }
    }
}

/// The numbers of a release's name; `None` for one that says nothing ("", "0.0").
pub fn release_number(version: &str) -> Option<Vec<u32>> {
    let n: Vec<u32> = version
        .split(|c: char| !c.is_ascii_digit())
        .skip_while(|n| n.is_empty())
        .take_while(|n| !n.is_empty())
        .map(|n| n.parse().unwrap_or(u32::MAX))
        .take(4)
        .collect();
    n.first().is_some_and(|major| *major > 0).then_some(n)
}

/// The memory of pictures that are done with, used again for the next ones: handing out fresh memory
/// is half the time of moving a large picture. At most `most` pieces are kept.
pub struct Spare {
    most: usize,
    pieces: Mutex<Vec<Vec<u8>>>,
}

/// Pieces kept together are no larger than this.
const SPARE_BYTES: usize = 256 << 20;

impl Spare {
    pub const fn new(most: usize) -> Spare {
        Spare { most, pieces: Mutex::new(Vec::new()) }
    }

    fn pieces(&self) -> MutexGuard<'_, Vec<Vec<u8>>> {
        self.pieces.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Memory of exactly `len` bytes; what is in it is of no account.
    pub fn take(&self, len: usize) -> Vec<u8> {
        let mut pieces = self.pieces();
        // (Not a full-size picture's for a small one: it would be held for nothing.)
        let fits = pieces.iter().position(|p| p.capacity() >= len && p.capacity() / 2 <= len);
        let Some(mut v) = fits.map(|i| pieces.swap_remove(i)) else { return vec![0; len] };
        drop(pieces);
        v.resize(len, 0);
        v
    }

    pub fn give(&self, v: Vec<u8>) {
        if v.capacity() < 1 << 20 {
            return;
        }
        let mut pieces = self.pieces();
        pieces.push(v);
        while pieces.len() > self.most || pieces.iter().map(Vec::capacity).sum::<usize>() > SPARE_BYTES {
            pieces.remove(0);
        }
    }

    /// The bytes kept.
    pub fn held(&self) -> usize {
        self.pieces().iter().map(Vec::capacity).sum()
    }

    /// Gives everything back to the system.
    pub fn clear(&self) {
        let gone = std::mem::take(&mut *self.pieces());
        drop(gone);
    }
}

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClipInfo {
    pub width: u32,
    pub height: u32,
    pub rate: f32,
    pub frames: u64,
    pub timecode: Option<String>,
    pub camera: Option<String>,
    /// A settings file beside the clip is in force.
    pub sidecar: bool,
    /// What the first frame is developed with when nothing is chosen (the sidecar's values included).
    pub iso: Option<u32>,
    pub kelvin: Option<u32>,
    pub tint: Option<i32>,
    pub exposure: Option<f32>,
}

/// How a frame is developed: a clip's [`RawSettings`] without the quality.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Look {
    /// The clip's own values (`false`: the camera's; only the colour space and gamma apply).
    pub clip: bool,
    pub iso: i64,
    pub exposure: f64,
    pub kelvin: i64,
    pub tint: f64,
    pub color_space: String,
    pub gamma: String,
    pub highlight_recovery: bool,
}

impl From<&RawSettings> for Look {
    fn from(s: &RawSettings) -> Look {
        Look {
            clip: s.decode_using_clip,
            iso: s.iso,
            exposure: s.exposure,
            kelvin: s.kelvin,
            tint: s.tint,
            color_space: s.color_space.clone(),
            gamma: s.gamma.clone(),
            highlight_recovery: s.highlight_recovery,
        }
    }
}

fn bad(why: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, why.into())
}

pub fn write<T: serde::Serialize>(out: &mut impl Write, head: &T, body: &[u8]) -> io::Result<()> {
    let head = serde_json::to_vec(head)?;
    if head.len() > MAX_HEAD {
        return Err(bad("a message head is too long"));
    }
    let mut first = Vec::with_capacity(16 + head.len());
    first.extend_from_slice(&MAGIC);
    first.extend_from_slice(&(head.len() as u32).to_le_bytes());
    first.extend_from_slice(&(body.len() as u64).to_le_bytes());
    first.extend_from_slice(&head);
    out.write_all(&first)?;
    out.write_all(body)?;
    out.flush()
}

/// The next message (`None`: the other side closed the stream between two). `room` says how long a
/// body may be for its head; nothing is read or reserved for a longer one.
pub fn read<T: serde::de::DeserializeOwned>(
    input: &mut impl Read,
    room: impl FnOnce(&T) -> u64,
) -> io::Result<Option<(T, Vec<u8>)>> {
    read_with(input, room, |len| vec![0; len])
}

/// [`read`], with the memory for the body from `memory` (asked only once the length is accepted).
pub fn read_with<T: serde::de::DeserializeOwned>(
    input: &mut impl Read,
    room: impl FnOnce(&T) -> u64,
    memory: impl FnOnce(usize) -> Vec<u8>,
) -> io::Result<Option<(T, Vec<u8>)>> {
    let mut first = [0u8; 16];
    let mut got = 0;
    while got < first.len() {
        match input.read(&mut first[got..]) {
            Ok(0) if got == 0 => return Ok(None),
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => got += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    if first[..4] != MAGIC {
        return Err(bad("not a message"));
    }
    let head_len = u32::from_le_bytes([first[4], first[5], first[6], first[7]]) as usize;
    let mut eight = [0u8; 8];
    eight.copy_from_slice(&first[8..]);
    let body_len = u64::from_le_bytes(eight);
    if head_len > MAX_HEAD {
        return Err(bad(format!("a message head of {head_len} bytes")));
    }
    let mut head = vec![0u8; head_len];
    input.read_exact(&mut head)?;
    let head: T = serde_json::from_slice(&head).map_err(|e| bad(format!("a message head: {e}")))?;
    let most = room(&head);
    if body_len > most {
        return Err(bad(format!("a message body of {body_len} bytes where at most {most} fit")));
    }
    let mut body = memory(usize::try_from(body_len).map_err(|_| bad("a message body is too long"))?);
    input.read_exact(&mut body)?;
    Ok(Some((head, body)))
}

/// A path in the system's own characters: its bytes on Unix, UTF-16 (little-endian) on Windows.
pub fn path_bytes(p: &Path) -> Vec<u8> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        p.as_os_str().encode_wide().flat_map(u16::to_le_bytes).collect()
    }
    #[cfg(not(windows))]
    {
        p.as_os_str().as_encoded_bytes().to_vec()
    }
}

pub fn path_from(bytes: &[u8]) -> Option<PathBuf> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStringExt;
        let (pairs, rest) = bytes.as_chunks::<2>();
        let wide: Vec<u16> = pairs.iter().map(|c| u16::from_le_bytes(*c)).collect();
        (rest.is_empty() && !wide.contains(&0)).then(|| std::ffi::OsString::from_wide(&wide).into())
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        (!bytes.contains(&0)).then(|| std::ffi::OsStr::from_bytes(bytes).into())
    }
    #[cfg(not(any(windows, unix)))]
    {
        std::str::from_utf8(bytes).ok().map(Into::into)
    }
}

/// How large a picture is at a fraction of its size. A library may round a side up or down, or to a
/// few pixels its own way: [`fits`] takes any of these.
pub fn scaled(side: u32, scale: u32) -> u32 {
    side.div_ceil(scale.max(1)).max(1)
}

/// Whether `width` × `height` is `clip`'s picture at `scale`: exactly at full size, within 8 pixels
/// a side below it.
pub fn fits(clip: &ClipInfo, scale: u32, width: u32, height: u32) -> bool {
    let near = |got: u32, side: u32| {
        let want = scaled(side, scale);
        if scale == 1 { got == want } else { got > 0 && got.abs_diff(want) <= 8 }
    };
    near(width, clip.width) && near(height, clip.height)
}

/// Text from the other side, made fit to show: one line, no control characters, a bounded length.
pub fn plain(text: &str) -> String {
    let mut out: String = text.chars().map(|c| if c.is_control() { ' ' } else { c }).take(400).collect();
    out.truncate(out.trim_end().len());
    out.trim_start().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_keep_their_lengths_and_hostile_ones_are_refused() {
        let ask = Ask::Frame { id: 3, index: 9, scale: 2, look: Look { iso: 800, ..Look::default() } };
        let mut wire = Vec::new();
        write(&mut wire, &ask, b"body").unwrap();
        write(&mut wire, &ask, b"").unwrap();
        let mut from = wire.as_slice();
        assert_eq!(read::<Ask>(&mut from, |_| 4).unwrap().unwrap(), (ask.clone(), b"body".to_vec()));
        assert_eq!(read::<Ask>(&mut from, |_| 4).unwrap().unwrap(), (ask.clone(), vec![]));
        assert!(read::<Ask>(&mut from, |_| 4).unwrap().is_none(), "closed between two messages");
        // Cut anywhere inside a message: an error, never a shorter message.
        for cut in 1..wire.len() / 2 {
            assert!(read::<Ask>(&mut &wire[..cut], |_| 4).is_err(), "cut at {cut}");
        }
        assert!(read::<Ask>(&mut wire.as_slice(), |_| 3).is_err(), "a body longer than there is room for");
        // Lengths no memory holds are refused before anything is reserved.
        let mut huge = wire.clone();
        huge[8..16].copy_from_slice(&u64::MAX.to_le_bytes());
        assert!(read::<Ask>(&mut huge.as_slice(), |_| 1 << 30).is_err());
        let mut huge = wire.clone();
        huge[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(read::<Ask>(&mut huge.as_slice(), |_| 1 << 30).is_err());
        assert!(read::<Ask>(&mut &b"hello, I am a log line\n"[..], |_| 4).is_err());
    }

    #[test]
    fn a_release_that_says_nothing_has_no_number() {
        for (v, want) in [
            ("6.0.1", Some(vec![6, 0, 1])),
            ("5.1", Some(vec![5, 1])),
            ("v4.3 beta2", Some(vec![4, 3])),
            ("0.0", None),
            ("0.0.0", None),
            ("", None),
            ("unknown", None),
        ] {
            assert_eq!(release_number(v), want, "{v:?}");
        }
        let l = LibraryInfo { version: String::new(), interface: "6.0".into(), generation: 6, silent: false };
        assert_eq!(l.release(), "(version unknown, interface 6.0)");
    }

    #[test]
    fn memory_is_used_again_but_never_much_of_it_kept() {
        let s = Spare::new(2);
        let v = s.take(3 << 20);
        let at = v.as_ptr();
        s.give(v);
        let v = s.take(2 << 20);
        assert_eq!((v.as_ptr(), v.len()), (at, 2 << 20), "the same memory, of the length asked");
        s.give(v);
        assert_eq!(s.take(1 << 20).capacity(), 1 << 20, "a small one does not hold a large one's");
        for n in 0..5 {
            s.give(vec![0; (n + 1) << 20]);
        }
        assert_eq!(s.pieces().len(), 2);
        s.give(vec![0; 300 << 20]);
        assert_eq!(s.pieces().len(), 0, "none that is larger than all may be together");
        s.give(vec![0; 1 << 20]);
        s.clear();
        assert!(s.pieces().is_empty());
    }

    #[test]
    fn a_path_travels_whole_and_a_picture_must_be_the_clips() {
        let p = std::env::temp_dir().join("Müller día 1").join("A001 (2).braw");
        assert_eq!(path_from(&path_bytes(&p)).unwrap(), p);
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            let odd = Path::new(std::ffi::OsStr::from_bytes(b"/tmp/\xff\xfe.braw"));
            assert_eq!(path_from(&path_bytes(odd)).unwrap(), odd);
        }
        assert!(path_from(b"/tmp/a\0b\0").is_none());
        let c = ClipInfo { width: 1920, height: 1080, ..ClipInfo::default() };
        assert!(fits(&c, 1, 1920, 1080) && fits(&c, 8, 240, 135) && fits(&c, 8, 240, 136));
        assert!(!fits(&c, 1, 1920, 1088) && !fits(&c, 2, 1920, 1080) && !fits(&c, 8, 0, 135));
        assert_eq!(plain(" a\nb\u{1b}[31m "), "a b [31m");
    }
}
