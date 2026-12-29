//! What was worked out of a file's pictures, frame by frame: how far away each place is (`depth`),
//! what belongs to a thing the user clicked on (`subject`). Masks read it
//! ([`splice_model::maps`]); whoever works it out ([`Making`]) knows the arithmetic, not this.
//!
//! **Store** ([`Maps`]): one folder a map, named by its id: 32 hex digits of what the file is
//! ([`Content`]), the model, its version and the settings ([`About`]). So a map belongs to a file
//! and not to a clip: every clip of the file reads the same one, a split or trimmed clip has it
//! already, and one that is made longer needs only the frames that are not there. In the folder
//! `about.json` says what it is, and every run of an analysis has written its frames, one after
//! the other, into a file of its own. A frame is there once all of it is: one that a crash cut off
//! is not read, nor is one that is damaged. Nothing of it is in the project but the id.
//!
//! **A frame** is a picture of one channel, 8 or 16 bits, on the file's own picture as it is
//! stored: before the stabilisation, the lens correction and the transform. It is packed (each
//! value as its difference from the one before it, then zlib).
//!
//! **Depth** is in percent of the depth of the shot, 0 the nearest and 100 the farthest, and may go
//! over either end, where a thing comes nearer than any was when the shot began ([`depth_value`]).

mod coverage;
mod frames;

use std::collections::{BTreeMap, HashMap};
use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use serde::{Deserialize, Serialize};
use sha2::Digest as _;
use splice_model::maps as model;
use splice_model::schema::{Clip, ClipKind, Media};
use splice_model::track::{Target, micros};
use splice_model::{Project, Time};
pub use splice_models::Content;

pub use coverage::{Take, coverage};
pub use frames::{Frames, Rgb};

use crate::plan::{self, Pick};

/// The format's version.
const VERSION: u32 = 1;
/// Where maps are kept beside the stabiliser's store, or under a media root.
pub const STORE_DIR: &str = ".effects/maps";
const ABOUT: &str = "about.json";
/// What a file of frames ends with in its name.
const FRAMES: &str = "frames";
/// The widest and highest a map is.
pub const LARGEST: u32 = splice_render::maps::LARGEST;
/// What a frame's record begins with.
const MARK: u32 = 0x4d_41_50_31;
/// Bytes of a record before its picture.
const HEAD: usize = 40;
/// Files of frames in one map that are read at most.
const RUNS: usize = 10_000;

/// A clip has a mask that needs what is not there.
pub const MISSING: &str = "the depth or subject its mask uses is not worked out for all of it: press Analyze in the \
    mask's settings. Until then the mask selects nothing there";
/// It is of another file.
pub const OTHER_FILE: &str = "the depth or subject its mask uses was worked out from another file: press Analyze in \
    the mask's settings. Until then the mask selects nothing";
/// It can have none.
pub const NO_PICTURE: &str = "a depth or subject mask works on a clip of a video or picture file only: here it \
    selects nothing";

const RAW: &str = "This does not work on camera RAW yet: export a copy of the clip, and use that.";

/// What a map's pictures are.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// 16 bits: [`depth_value`].
    Depth,
    /// 8 bits: how much a place belongs to it.
    Subject,
}

impl Kind {
    /// The kind a mask of `shape` reads.
    pub fn of(shape: &str) -> Option<Kind> {
        match shape {
            model::DEPTH => Some(Kind::Depth),
            model::SUBJECT => Some(Kind::Subject),
            _ => None,
        }
    }

    fn bytes(self) -> usize {
        match self {
            Kind::Depth => 2,
            Kind::Subject => 1,
        }
    }
}

/// How far under 0 and over 100 percent a stored depth goes.
const BEYOND: f32 = 50.0;

/// A depth in percent of the shot's (0: the nearest) as it is stored.
pub fn depth_value(percent: f32) -> u16 {
    ((percent + BEYOND) / (100.0 + 2.0 * BEYOND) * 65535.0).round().clamp(0.0, 65535.0) as u16
}

/// A stored depth in percent.
pub fn depth_of(value: u16) -> f32 {
    f32::from(value) / 65535.0 * (100.0 + 2.0 * BEYOND) - BEYOND
}

/// What a map is: everything it depends on. Its id is made of it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct About {
    version: u32,
    pub kind: Kind,
    /// What worked it out, and that thing's version.
    pub by: String,
    pub by_version: u32,
    /// Its settings (a subject's: where was clicked).
    pub settings: String,
    /// The file it was worked out from ([`Content::name`]).
    file: String,
}

impl About {
    pub fn new(kind: Kind, by: &str, by_version: u32, settings: &str, file: &Content) -> About {
        let (by, settings, file) = (by.into(), settings.into(), file.name());
        About { version: VERSION, kind, by, by_version, settings, file }
    }

    /// The map's name in the store.
    pub fn id(&self) -> String {
        let sum = sha2::Sha256::digest(serde_json::to_string(self).expect("text and numbers"));
        sum[..16].iter().map(|b| format!("{b:02x}")).collect()
    }

    /// Whether it was worked out from the file that `of` is.
    pub fn is_of(&self, of: &Content) -> bool {
        Content::named(&self.file).is_some_and(|c| c.is(of))
    }
}

/// One frame's.
#[derive(Clone, Debug, PartialEq)]
pub struct Map {
    pub width: u32,
    pub height: u32,
    pub data: Data,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Data {
    Depth(Vec<u16>),
    Subject(Vec<u8>),
}

impl Map {
    pub fn kind(&self) -> Kind {
        match self.data {
            Data::Depth(_) => Kind::Depth,
            Data::Subject(_) => Kind::Subject,
        }
    }

    fn check(&self) -> Result<(), String> {
        let n = match &self.data {
            Data::Depth(d) => d.len(),
            Data::Subject(d) => d.len(),
        };
        let fair = |n: u32| (1..=LARGEST).contains(&n);
        if fair(self.width) && fair(self.height) && n == self.width as usize * self.height as usize {
            return Ok(());
        }
        Err(format!("a map of {}×{} with {n} values", self.width, self.height))
    }

    /// Each value as its difference from the one to its left (the first of a row: above), the high
    /// bytes before the low ones; zlib.
    fn pack(&self) -> std::io::Result<Vec<u8>> {
        let w = self.width as usize;
        let mut bytes = match &self.data {
            Data::Subject(d) => {
                let mut out = Vec::with_capacity(d.len());
                for (i, v) in d.iter().enumerate() {
                    out.push(v.wrapping_sub(before(d, i, w)));
                }
                out
            }
            Data::Depth(d) => {
                let mut out = vec![0; 2 * d.len()];
                let (high, low) = out.split_at_mut(d.len());
                for (i, v) in d.iter().enumerate() {
                    // (Small differences either way are small numbers: the sign last.)
                    let by = v.wrapping_sub(before(d, i, w)) as i16;
                    [high[i], low[i]] = (((by << 1) ^ (by >> 15)) as u16).to_be_bytes();
                }
                out
            }
        };
        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::new(4));
        z.write_all(&bytes)?;
        bytes.clear();
        z.finish()
    }

    fn unpack(kind: Kind, (width, height): (u32, u32), packed: &[u8]) -> Option<Map> {
        let (w, n) = (width as usize, width as usize * height as usize);
        let size = n * kind.bytes();
        let mut bytes = Vec::with_capacity(size + 1);
        // (No more than there can be, whatever the file says.)
        flate2::read::ZlibDecoder::new(packed).take(size as u64 + 1).read_to_end(&mut bytes).ok()?;
        if bytes.len() != size {
            return None;
        }
        let data = match kind {
            Kind::Subject => {
                for i in 0..n {
                    bytes[i] = bytes[i].wrapping_add(before(&bytes, i, w));
                }
                Data::Subject(bytes)
            }
            Kind::Depth => {
                let (high, low) = bytes.split_at(n);
                let mut d = Vec::with_capacity(n);
                for (h, l) in high.iter().zip(low) {
                    let v = u16::from_be_bytes([*h, *l]);
                    let by = (v >> 1) ^ (v & 1).wrapping_neg();
                    let at = d.len();
                    d.push(by.wrapping_add(before(&d, at, w)));
                }
                Data::Depth(d)
            }
        };
        Some(Map { width, height, data })
    }
}

/// The value a value is stored as its difference from.
fn before<T: Copy + Default>(d: &[T], i: usize, w: usize) -> T {
    let at = if !i.is_multiple_of(w) { i.checked_sub(1) } else { i.checked_sub(w) };
    at.map_or_else(T::default, |a| d[a])
}

/// The times of a file at which one of its frames is shown, microseconds: from, and up to where the
/// next begins (`i64::MIN` and `i64::MAX`: the file's first and last frame, however far beyond).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    pub from: i64,
    pub to: i64,
}

/// Where a frame is on the disk.
#[derive(Clone, Copy)]
struct Place {
    run: usize,
    at: u64,
    len: u32,
    size: (u32, u32),
    sum: u32,
    span: Span,
}

/// What is known of a map on the disk.
struct Known {
    about: About,
    /// The files of frames, and how far each was read.
    runs: Vec<(std::ffi::OsString, u64)>,
    frames: BTreeMap<u64, Place>,
    /// Counts up when more frames are found.
    grown: u64,
}

/// The maps on the disk. One is shared by everything in the program that reads or writes them.
pub struct Maps {
    root: PathBuf,
    known: Mutex<HashMap<String, Known>>,
}

/// How many maps are kept, and how many bytes they are.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Kept {
    pub maps: usize,
    pub bytes: u64,
}

fn valid(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

impl Maps {
    pub fn new(root: impl Into<PathBuf>) -> Arc<Maps> {
        Arc::new(Maps { root: root.into(), known: Mutex::default() })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<String, Known>> {
        self.known.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn folder(&self, id: &str) -> Option<PathBuf> {
        valid(id).then(|| self.root.join(id))
    }

    /// Reads what is new in a map's folder. `None`: there is no such map.
    fn look<R>(&self, id: &str, fresh: bool, with: impl FnOnce(&Path, &mut Known) -> R) -> Option<R> {
        let folder = self.folder(id)?;
        let mut known = self.lock();
        if !known.contains_key(id) {
            let about = read_about(&folder).filter(|a| a.id() == id)?;
            known.insert(id.into(), Known { about, runs: Vec::new(), frames: BTreeMap::new(), grown: 0 });
            known.get_mut(id).expect("put there").read(&folder);
        } else if fresh {
            known.get_mut(id).expect("there").read(&folder);
        }
        Some(with(&folder, known.get_mut(id).expect("there")))
    }

    /// What a map is.
    pub fn about(&self, id: &str) -> Option<About> {
        self.look(id, false, |_, k| k.about.clone())
    }

    /// Whether a map has anything, and what changes when it gets more (what was drawn with it is
    /// drawn again then).
    pub fn state(&self, id: &str) -> Option<u64> {
        self.look(id, true, |_, k| k.grown)
    }

    /// The numbers of the frames that are there.
    pub fn frames(&self, id: &str) -> Vec<u64> {
        self.look(id, true, |_, k| k.frames.keys().copied().collect()).unwrap_or_default()
    }

    /// The map of frame `n` of the file (`None`: it is not there, or damaged).
    pub fn frame(&self, id: &str, n: u64) -> Option<Map> {
        let find = |fresh| {
            self.look(id, fresh, |folder, k| {
                let p = *k.frames.get(&n)?;
                Some((k.about.kind, p, folder.join(&k.runs[p.run].0)))
            })?
        };
        let (kind, p, path) = find(false).or_else(|| find(true))?;
        let read = || -> std::io::Result<Vec<u8>> {
            let mut f = std::fs::File::open(&path)?;
            f.seek(SeekFrom::Start(p.at + HEAD as u64))?;
            let mut bytes = vec![0; p.len as usize];
            f.read_exact(&mut bytes)?;
            Ok(bytes)
        };
        let map = read().ok().filter(|b| crc(b) == p.sum).and_then(|b| Map::unpack(kind, p.size, &b));
        if map.is_none() {
            // It was deleted or changed behind our back: what is there is found again.
            log::warn!("frame {n} of the map {id} cannot be read");
            self.lock().remove(id);
        }
        map
    }

    /// Whether what a file shows at each of `times` (and, of a clip that plays backwards, just
    /// before it) is there: how many are not.
    pub fn lacking(&self, id: &str, times: impl Iterator<Item = (Time, bool)>) -> usize {
        self.look(id, true, |_, k| {
            // (As `plan::frame_shown` picks a frame: a microsecond and a half either way.)
            let mut spans: Vec<Span> = k.frames.values().map(|p| p.span).collect();
            spans.sort_unstable_by_key(|s| s.from);
            let there = |(t, back): (Time, bool)| {
                let t = if back { micros(t).saturating_sub(2) } else { micros(t).saturating_add(2) };
                let at = spans.partition_point(|s| s.from <= t);
                at > 0 && t < spans[at - 1].to
            };
            times.filter(|t| !there(*t)).count()
        })
        .unwrap_or(usize::MAX)
    }

    /// The number of the frame that is there for what a file shows at a time (as [`Shows::times`] says it).
    pub fn at(&self, id: &str, (t, back): (Time, bool)) -> Option<u64> {
        let t = if back { micros(t).saturating_sub(2) } else { micros(t).saturating_add(2) };
        self.look(id, true, |_, k| k.frames.iter().find(|(_, p)| p.span.from <= t && t < p.span.to).map(|(n, _)| *n))?
    }

    /// Where in the file the frame is that was put there last.
    pub fn newest(&self, id: &str) -> Option<Span> {
        self.look(id, true, |_, k| k.frames.values().max_by_key(|p| (p.run, p.at)).map(|p| p.span))?
    }

    /// Begins or goes on with a map: its frames are put there one by one. (Two at once do no harm:
    /// each has a file of its own.)
    pub fn write(self: &Arc<Self>, about: &About) -> Result<Writer, String> {
        let failed = |e: std::io::Error| format!("What was worked out could not be kept: {e}");
        let id = about.id();
        let folder = self.folder(&id).expect("an id");
        create_private(&folder).map_err(failed)?;
        if read_about(&folder).as_ref() != Some(about) {
            let part = folder.join(format!("{ABOUT}.{}.part", unique()));
            let text = serde_json::to_string_pretty(about).expect("text and numbers");
            let written = std::fs::write(&part, text).and_then(|()| std::fs::rename(&part, folder.join(ABOUT)));
            written.map_err(|e| {
                let _ = std::fs::remove_file(&part);
                failed(e)
            })?;
        }
        let name = format!("{}.{FRAMES}", unique());
        let path = folder.join(name);
        let file = std::fs::File::options().append(true).create_new(true).open(&path).map_err(failed)?;
        Ok(Writer { maps: self.clone(), about: about.clone(), id, file, path, written: 0 })
    }

    /// What all of them take on the disk.
    pub fn kept(&self) -> Kept {
        let mut kept = Kept::default();
        for (_, folder) in self.folders() {
            kept.maps += 1;
            kept.bytes += files(&folder).filter_map(|f| f.metadata().ok()).map(|m| m.len()).sum::<u64>();
        }
        kept
    }

    /// The maps that are there, by id. (Nothing else that may be in the folder.)
    fn folders(&self) -> Vec<(String, PathBuf)> {
        let all = std::fs::read_dir(&self.root).into_iter().flatten().flatten();
        let ours = all.filter(|f| f.file_type().is_ok_and(|t| t.is_dir()));
        ours.filter_map(|f| Some((f.file_name().into_string().ok().filter(|n| valid(n))?, f.path()))).collect()
    }

    /// Deletes a map: only what this store has written there.
    pub fn delete(&self, id: &str) -> Result<(), String> {
        let Some(folder) = self.folder(id) else { return Ok(()) };
        self.lock().remove(id);
        for f in files(&folder) {
            let name = f.file_name();
            let name = name.to_string_lossy();
            if name == ABOUT || name.ends_with(".part") || name.ends_with(FRAMES) {
                std::fs::remove_file(f.path()).map_err(|e| format!("{}: {e}", f.path().display()))?;
            }
        }
        match std::fs::remove_dir(&folder) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("{}: {e}", folder.display())),
            _ => Ok(()),
        }
    }

    /// Deletes all of them.
    pub fn delete_all(&self) -> Result<(), String> {
        self.folders().iter().try_for_each(|(id, _)| self.delete(id))
    }
}

fn files(folder: &Path) -> impl Iterator<Item = std::fs::DirEntry> {
    let all = std::fs::read_dir(folder).into_iter().flatten().flatten();
    all.filter(|f| f.file_type().is_ok_and(|t| t.is_file()))
}

/// Made so that nobody else on this computer looks into it: it shows what is in a film. (On
/// Windows a user's own folder is theirs.)
fn create_private(folder: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(folder)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

fn unique() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    format!("{:x}-{}-{}", now.as_nanos(), std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed))
}

fn read_about(folder: &Path) -> Option<About> {
    let mut text = String::new();
    std::fs::File::open(folder.join(ABOUT)).ok()?.take(1 << 20).read_to_string(&mut text).ok()?;
    serde_json::from_str(&text).ok().filter(|a: &About| a.version == VERSION)
}

fn crc(bytes: &[u8]) -> u32 {
    let mut c = flate2::Crc::new();
    c.update(bytes);
    c.sum()
}

/// A record's head: mark, number, times, size, length and checksum of the picture; all little endian.
/// The mark is written over these with their own checksum, so that a torn head is known for one.
fn head(n: u64, span: Span, size: (u32, u32), packed: &[u8]) -> [u8; HEAD] {
    let mut out = [0; HEAD];
    out[4..12].copy_from_slice(&n.to_le_bytes());
    out[12..20].copy_from_slice(&span.from.to_le_bytes());
    out[20..28].copy_from_slice(&span.to.to_le_bytes());
    out[28..30].copy_from_slice(&(size.0 as u16).to_le_bytes());
    out[30..32].copy_from_slice(&(size.1 as u16).to_le_bytes());
    out[32..36].copy_from_slice(&(packed.len() as u32).to_le_bytes());
    out[36..40].copy_from_slice(&crc(packed).to_le_bytes());
    let mark = MARK ^ crc(&out[4..]);
    out[..4].copy_from_slice(&mark.to_le_bytes());
    out
}

/// A head read again: the frame's number, where it is (at `at` of file `run`) and how long it is.
fn unhead(b: &[u8; HEAD], run: usize, at: u64) -> Option<(u64, Place)> {
    let word = |i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
    let long = |i: usize| i64::from_le_bytes(b[i..i + 8].try_into().expect("eight"));
    if word(0) != MARK ^ crc(&b[4..]) {
        return None;
    }
    let size = (word(28) & 0xffff, word(28) >> 16);
    let fair = |n: u32| (1..=LARGEST).contains(&n);
    let most = 2 * u64::from(size.0) * u64::from(size.1) + 100_000;
    let span = Span { from: long(12), to: long(20) };
    let place = Place { run, at, len: word(32), size, sum: word(36), span };
    (fair(size.0) && fair(size.1) && u64::from(place.len) <= most && span.from < span.to)
        .then_some((long(4) as u64, place))
}

impl Known {
    /// Looks for frames that were written since.
    fn read(&mut self, folder: &Path) {
        for f in files(folder) {
            let name = f.file_name();
            let ours = name.to_string_lossy().ends_with(FRAMES) && self.runs.len() < RUNS;
            if ours && !self.runs.iter().any(|(n, _)| *n == name) {
                self.runs.push((name, 0));
            }
        }
        let before = self.frames.len();
        for (run, (name, done)) in self.runs.iter_mut().enumerate() {
            let path = folder.join(&*name);
            let long = std::fs::metadata(&path).map_or(0, |m| m.len());
            if long < *done + HEAD as u64 {
                continue;
            }
            let Ok(mut file) = std::fs::File::open(&path) else { continue };
            while *done + HEAD as u64 <= long {
                let mut b = [0; HEAD];
                if file.seek(SeekFrom::Start(*done)).and_then(|_| file.read_exact(&mut b)).is_err() {
                    break;
                }
                // (One that is being written, or was cut off: what is before it is there.)
                let Some((n, place)) = unhead(&b, run, *done) else { break };
                let end = *done + HEAD as u64 + u64::from(place.len);
                if end > long {
                    break;
                }
                self.frames.insert(n, place);
                *done = end;
            }
        }
        self.grown += (self.frames.len() - before) as u64;
    }
}

/// Puts frames into a map.
pub struct Writer {
    maps: Arc<Maps>,
    about: About,
    id: String,
    file: std::fs::File,
    path: PathBuf,
    written: usize,
}

impl Writer {
    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn written(&self) -> usize {
        self.written
    }

    /// Puts frame `n` there, which the file shows at the times `span`.
    pub fn put(&mut self, n: u64, span: Span, map: &Map) -> Result<(), String> {
        map.check()?;
        if map.kind() != self.about.kind {
            return Err("a map of another kind".into());
        }
        let failed = |e: std::io::Error| format!("What was worked out could not be kept: {e}");
        let packed = map.pack().map_err(failed)?;
        let mut record = head(n, span, (map.width, map.height), &packed).to_vec();
        record.extend_from_slice(&packed);
        // (Whole, or at the end of the file and not read: then nothing may come after it.)
        self.file.write_all(&record).map_err(failed)?;
        self.written += 1;
        Ok(())
    }

    /// Takes back what this one has put there.
    pub fn forget(self) -> Result<(), String> {
        drop(self.file);
        std::fs::remove_file(&self.path).map_err(|e| format!("{}: {e}", self.path.display()))?;
        self.maps.lock().remove(&self.id);
        if self.maps.frames(&self.id).is_empty() {
            self.maps.delete(&self.id)?;
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------------- a clip's

/// Which of a file's pictures a clip shows (its transitions' included), and that file's item. A
/// picture file has one.
#[derive(Clone, Debug, PartialEq)]
pub struct Shows {
    /// `None`: a picture file.
    film: Option<crate::track::Shown>,
}

impl Shows {
    /// `clip`'s (a multicam clip: its angle's); or why nothing can be worked out of it.
    pub fn of<'a>(project: &'a Project, clip: &str) -> Result<(Shows, &'a Media), String> {
        if let Some(m) = still_of(project, clip) {
            return Ok((Shows { film: None }, m));
        }
        let own = project.clips.iter().find(|c| c.id == *clip).and_then(|c| c.media_id.as_deref());
        let root = own.and_then(|m| plan::root_media(project, project.media_by_id(m)?).ok()).map(|r| r.0);
        if root.is_some_and(|r| r.nested_project.is_some()) {
            return Err(
                "A nested sequence has no depth or subject of its own: open it, and work on the clips in it.".into()
            );
        }
        if root.is_some_and(|r| r.raw == Some(true)) {
            return Err(RAW.into());
        }
        if let Some(r) = root.filter(|r| r.offline == Some(true)) {
            return Err(format!("{} is offline: relink it first.", r.name));
        }
        let none = |_| "This works on a clip of a video or picture file only.".to_string();
        let (shown, media) = crate::track::Shown::of(project, clip).map_err(none)?;
        Ok((Shows { film: Some(shown) }, media))
    }

    /// The time of the file each timeline frame shows (`within`: only of these, the last not
    /// included), and whether the frame before it is meant.
    pub fn times(&self, within: Option<(i64, i64)>) -> impl Iterator<Item = (Time, bool)> {
        let mut frames = self.film.as_ref().map_or((0, 1), |s| s.frames);
        if let (Some((a, b)), Some(_)) = (within, &self.film) {
            frames = (frames.0.max(a), frames.1.min(b));
        }
        (frames.0..frames.1).map(|f| self.film.as_ref().map_or((Time::ZERO, false), |s| s.source(f)))
    }

    /// The first and last times, seconds.
    pub fn range(&self) -> [f64; 2] {
        let (a, b) = self.film.as_ref().map_or((Time::ZERO, Time::ZERO), |s| s.range());
        [a.as_secs_f64(), b.as_secs_f64()]
    }
}

/// The picture file a clip shows, if it does.
fn still_of<'a>(project: &'a Project, clip: &str) -> Option<&'a Media> {
    let c = project.clips.iter().find(|c| c.id == *clip && c.kind == ClipKind::Video)?;
    let (root, _) = plan::root_media(project, project.media_by_id(c.media_id.as_deref()?)?).ok()?;
    let odd = root.nested_project.is_some() || root.native_generator.is_some() || root.multicam.is_some();
    (!odd && root.adjustment != Some(true) && root.offline != Some(true) && plan::is_still(root)).then_some(root)
}

/// What one mask of a clip reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// Every frame the clip shows is there.
    Whole,
    /// So many are not.
    Lacking(usize),
    /// None is: it was never made, was deleted, or is on another computer.
    Missing,
    /// It is of another file.
    OtherFile,
    /// There is no picture to work on.
    Never,
}

/// How `mask` of `clip` stands. `file`: what the clip's file is (`None`: it is not there to ask).
/// `within`: only these timeline frames are asked for.
pub fn state(
    project: &Project,
    clip: &str,
    mask: &splice_model::schema::Mask,
    maps: &Maps,
    file: Option<&Content>,
    within: Option<(i64, i64)>,
) -> State {
    let Ok((shows, _)) = Shows::of(project, clip) else { return State::Never };
    let there = mask.map.as_ref().and_then(|m| Some((&m.id, maps.about(&m.id)?)));
    let Some((id, about)) = there.filter(|(_, a)| Some(a.kind) == Kind::of(&mask.shape)) else { return State::Missing };
    if file.is_some_and(|f| !about.is_of(f)) {
        return State::OtherFile;
    }
    match maps.lacking(id, shows.times(within)) {
        0 => State::Whole,
        n if n == shows.times(within).count() => State::Missing,
        n => State::Lacking(n),
    }
}

/// Finds what an export cannot draw: the clips (nested sequences' too) with a mask that needs what
/// is not there, named, before anything is written. `find` gives an item's own file. Between timeline
/// frames `first` and `stop` of the sequence.
pub fn check(
    project: &Project,
    maps: Option<&Maps>,
    find: &dyn Fn(&Media) -> Option<PathBuf>,
    (first, stop): (i64, i64),
) -> Result<(), String> {
    for c in &project.clips {
        let rate = project.frame_rate;
        let (lead, tail) = plan::lead_and_tail(project, c);
        let outside = rate.frame_ceil(c.start - lead) >= stop || rate.frame_ceil(c.end() + tail) <= first;
        if c.kind != ClipKind::Video || c.enabled == Some(false) || project.track_hidden(&c.kind, c.track) || outside {
            continue;
        }
        let media = c.media_id.as_deref().and_then(|m| project.media_by_id(m));
        let root = media.and_then(|m| plan::root_media(project, m).ok()).map(|r| r.0);
        if let Some(child) = root.and_then(|r| r.nested_project.as_deref()) {
            check(child, maps, find, (0, i64::MAX))?;
        }
        if needed(c).next().is_none() {
            continue;
        }
        let name = named(project, c);
        let Ok((_, item)) = Shows::of(project, &c.id) else {
            return Err(format!("{name}: {NO_PICTURE}. Remove the mask, or put it on the clips inside."));
        };
        let file = find(item).and_then(|p| Content::of(&p).ok());
        for m in needed(c) {
            let s =
                maps.map_or(State::Missing, |maps| state(project, &c.id, m, maps, file.as_ref(), Some((first, stop))));
            match s {
                State::Whole => {}
                State::OtherFile => return Err(format!("{name}: {OTHER_FILE}.")),
                _ => return Err(format!("{name}: {MISSING}.")),
            }
        }
    }
    Ok(())
}

/// The masks of a clip that something is drawn with and that read a map.
fn needed(c: &Clip) -> impl Iterator<Item = &splice_model::schema::Mask> {
    let bypassed = c.color.as_ref().is_some_and(|c| c.grade.as_ref().is_some_and(|g| g.bypass == Some(true)));
    let looks = !bypassed || crate::secondary::hides(c);
    let windows = splice_model::secondary::list(c).iter().filter(move |s| looks && s.is_on());
    let windows = windows.filter_map(|s| s.window.as_ref()).filter(|w| w.enabled != Some(false) && w.is_map());
    let own = c.effects.iter().filter(|e| e.bypass != Some(true)).filter_map(|e| e.masks.as_ref()).flatten();
    own.filter(|m| m.enabled != Some(false) && m.is_map()).chain(windows)
}

pub(crate) fn named_in(project: &Project, clip: &str) -> String {
    project.clips.iter().find(|c| c.id == *clip).map_or_else(|| clip.into(), |c| named(project, c))
}

/// Every map in a plan, nests inside included.
pub(crate) fn inside(plan: &plan::FramePlan, f: &mut dyn FnMut(&str)) {
    for l in plan.layers() {
        l.maps.iter().filter_map(|m| m.id.as_deref()).for_each(&mut *f);
        if let plan::Content::Nested { plan, .. } = &l.content {
            inside(plan, f);
        }
    }
}

fn named(project: &Project, c: &Clip) -> String {
    let media = c.media_id.as_deref().and_then(|m| project.media_by_id(m));
    let at = c.start.as_secs_f64();
    let name = media.map_or_else(|| c.id.to_string(), |m| m.name.clone());
    format!("{name} at {}:{:04.1}", (at / 60.0) as u64, at % 60.0)
}

/// What one mask or window of a layer takes from a map at one frame. (Its `Debug` form is part of a
/// nested sequence's cache key, through the frame plan.)
#[derive(Clone, Debug, PartialEq)]
pub struct MapPlan {
    pub target: Target,
    /// Which of the masks that are drawn it is (`None`: a window).
    pub nth: Option<usize>,
    pub kind: Kind,
    /// `None`: nothing was worked out yet.
    pub id: Option<String>,
    pub take: Take,
}

/// Every mask and window of a clip that reads a map and is switched on.
pub(crate) fn plans(clip: &Clip, local: f64, step: f64) -> Vec<MapPlan> {
    let mut out = Vec::new();
    // (A value's name, what it is without keyframes, its bounds.)
    type Value<'a> = &'a dyn Fn(&str, f64, (f64, f64)) -> f64;
    let of = |target, nth, m: &splice_model::schema::Mask, value: Value| {
        let v = |name: &str, own: Option<f64>, default: f64, low: f64, high: f64| {
            (value(name, own.filter(|v| v.is_finite()).unwrap_or(default), (low, high)) / 100.0) as f32
        };
        let kind = Kind::of(&m.shape)?;
        let take = Take {
            depth: (kind == Kind::Depth).then(|| {
                [
                    v("near", m.near, 0.0, 0.0, 100.0),
                    v("far", m.far, 100.0, 0.0, 100.0),
                    v("softness", m.softness, 0.0, 0.0, 100.0),
                ]
            }),
            feather: v("feather", m.feather, 0.0, 0.0, 100.0),
            expansion: v("expansion", m.expansion, 0.0, -100.0, 100.0),
        };
        Some(MapPlan { target, nth, kind, id: m.map.as_ref().map(|m| m.id.clone()), take })
    };
    let effects = clip.effects.as_ref().filter(|e| e.bypass != Some(true));
    let masks = effects.and_then(|e| e.masks.as_ref()).into_iter().flatten().enumerate();
    for (nth, (n, m)) in masks.filter(|(_, m)| m.enabled != Some(false)).enumerate() {
        out.extend(of(Target::Mask(n), Some(nth), m, &|name, base, bounds| {
            crate::effects::animated(clip, &format!("mask.{n}.{name}"), local, base, step, bounds)
        }));
    }
    for s in splice_model::secondary::list(clip) {
        if let Some(w) = s.window.as_ref().filter(|w| w.enabled != Some(false)) {
            out.extend(of(Target::Window(s.id), None, w, &|name, base, bounds| {
                crate::secondary::animated(clip, s.id, &format!("window.{name}"), local, base, bounds)
            }));
        }
    }
    out
}

/// Which frame of its file a layer that shows `content` needs (nothing here: for tests and tools).
pub fn number(index: &splice_media::FrameIndex, start: Time, (t, back): (Time, bool)) -> usize {
    plan::frame_shown(index, start, t, if back { Pick::Before } else { Pick::AtOrBefore }).min(index.len() - 1)
}

// ------------------------------------------------------------------------------------ the work

/// Exports that are running: what works in the background waits for them.
static EXPORTS: AtomicUsize = AtomicUsize::new(0);

/// Held while an export runs.
pub(crate) struct Exporting(());

impl Exporting {
    pub(crate) fn begin() -> Exporting {
        EXPORTS.fetch_add(1, Ordering::SeqCst);
        Exporting(())
    }
}

impl Drop for Exporting {
    fn drop(&mut self) {
        EXPORTS.fetch_sub(1, Ordering::SeqCst);
    }
}

pub use crate::track::Go;

/// What a worker says to, and asks of, whoever started it.
pub struct Control {
    done: AtomicUsize,
    of: AtomicUsize,
    /// 0: go on; 1: stop; 2: cancel.
    word: AtomicU8,
    waits: AtomicBool,
}

impl Control {
    /// So many frames of so many are done: whether to go on. While an export runs it does not come
    /// back (unless it is stopped).
    pub fn step(&self, done: usize, of: usize) -> Go {
        self.done.store(done, Ordering::Relaxed);
        self.of.store(of.max(1), Ordering::Relaxed);
        loop {
            match self.word.load(Ordering::Relaxed) {
                0 => {}
                1 => return Go::Stop,
                _ => return Go::Cancel,
            }
            let waits = EXPORTS.load(Ordering::SeqCst) > 0;
            self.waits.store(waits, Ordering::Relaxed);
            if !waits {
                return Go::On;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }
}

/// What came of it.
#[derive(Clone, Debug, PartialEq)]
pub struct Made {
    /// The map's id and the part of the file it was asked for, seconds: what the mask keeps.
    pub id: String,
    pub source: [f64; 2],
    /// Frames worked out now.
    pub frames: usize,
    /// It was stopped before all of them were (what is done is kept).
    pub stopped: bool,
}

/// What a worker says when it was cancelled.
pub const CANCELLED: &str = "The analysis was cancelled.";

/// An analysis in the background.
pub struct Making {
    control: Arc<Control>,
    result: Arc<Mutex<Option<Result<Made, String>>>>,
}

impl Making {
    /// Runs `work` on a thread that lets everything else have the processor first (and so do those
    /// it starts).
    pub fn start(work: impl FnOnce(&Control) -> Result<Made, String> + Send + 'static) -> Result<Making, String> {
        let control = Arc::new(Control {
            done: AtomicUsize::new(0),
            of: AtomicUsize::new(1),
            word: AtomicU8::new(0),
            waits: AtomicBool::new(false),
        });
        let result = Arc::new(Mutex::new(None));
        let (own, to) = (control.clone(), result.clone());
        let work = move || {
            crate::track::step_back();
            // (A panic still ends it: the panel would otherwise wait for ever.)
            let made = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| work(&own)))
                .unwrap_or_else(|_| Err("The analysis failed unexpectedly.".into()));
            *to.lock().unwrap_or_else(|e| e.into_inner()) = Some(made);
        };
        let spawned = std::thread::Builder::new().name("splice-maps".into()).spawn(work);
        spawned.map(|_| Making { control, result }).map_err(|e| format!("The analysis could not start: {e}"))
    }

    /// Frames done, and of how many.
    pub fn progress(&self) -> (usize, usize) {
        (self.control.done.load(Ordering::Relaxed), self.control.of.load(Ordering::Relaxed))
    }

    /// It waits for an export to end.
    pub fn waits(&self) -> bool {
        self.control.waits.load(Ordering::Relaxed)
    }

    /// Stops it; what was worked out is kept.
    pub fn stop(&self) {
        let _ = self.control.word.compare_exchange(0, 1, Ordering::Relaxed, Ordering::Relaxed);
    }

    /// Stops it; nothing of this run is kept.
    pub fn cancel(&self) {
        self.control.word.store(2, Ordering::Relaxed);
    }

    /// Its result, once it has ended.
    pub fn take(&self) -> Option<Result<Made, String>> {
        self.result.lock().unwrap_or_else(|e| e.into_inner()).take()
    }
}

impl Drop for Making {
    /// Nobody waits for it any more. (What it has worked out stays.)
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests;
