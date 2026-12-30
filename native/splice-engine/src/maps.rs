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
//! or that is damaged is not, for anybody who asks, and is made again (the newest good one of a
//! frame is read, and whoever keeps something that was made from it keeps with it which one that was:
//! [`Record`]). With it stands what was not found in it. Nothing of it is in the project but the id.
//! Files that end in `.kept` hold what else is known ([`beside`]): what a run needs to go on where it
//! stopped, and which frames the user has said an export may show though a thing was not found there.
//!
//! **Whose it is.** A map is a mask's only while the mask still says what it was made from
//! ([`Of`]: a subject's clicks). [`About`] is made from that and compared with it here, and nowhere
//! else ([`About::is_for`]). With other clicks it is out of date: the monitor goes on showing it,
//! with a notice; for an export it is not there ([`State::OutOfDate`]).
//!
//! **Which frame** of the file is shown at a time is [`plan::frame_shown`]'s to say. A map's frames
//! have the times it would give them ([`span`]), exactly, so that all of this agrees with what is
//! drawn.
//!
//! **A frame** is a picture of one channel, 8 or 16 bits, on the file's own picture as the decoder
//! gives it (upright): before the stabilisation, the lens correction and the transform. It is packed (each
//! value as its difference from the one before it, then zlib).
//!
//! **Depth** is in percent of the depth of the shot, 0 the nearest and 100 the farthest, and may go
//! over either end, where a thing comes nearer than any was when the shot began ([`depth_value`]).

mod beside;
mod claim;
mod coverage;
mod frames;

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ffi::OsStr;
use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
use std::ops::RangeBounds;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};
use sha2::Digest as _;
use splice_model::maps as model;
use splice_model::schema::{Clip, ClipKind, Mask, Media};
use splice_model::track::Target;
use splice_model::{Project, Time};
pub use splice_models::Content;

pub use beside::Beside;
pub use claim::{Claim, Other};
pub use coverage::{Take, coverage};
pub use frames::{Frames, Rgb};

use crate::plan::{self, Pick};

/// The format's version. (2: times in ticks.)
const VERSION: u32 = 2;
/// Where maps are kept beside the stabiliser's store, or under a media root.
pub const STORE_DIR: &str = ".effects/maps";
const ABOUT: &str = "about.json";
/// What a file of frames ends with in its name.
const FRAMES: &str = "frames";
/// And a file of what lies beside them ([`Beside`]).
const KEPT: &str = "kept";
/// The widest and highest a map is.
pub const LARGEST: u32 = splice_render::maps::LARGEST;
/// What a frame's record begins with.
const MARK: u32 = 0x4d_41_50_31;
/// Bytes of a record before its picture.
const HEAD: usize = 40;
/// The bits of a frame's number in it.
const NUMBER: u32 = 56;
/// Files of frames in one map that are read at most.
const RUNS: usize = 10_000;
/// So long nobody looks again whether another window of Splice has made a frame again.
const LOOKED: Duration = Duration::from_secs(1);
/// Heads that are read between two questions whether to go on.
const ASK: usize = 256;

/// It can have none.
pub const NO_PICTURE: &str = "a depth or subject mask works on a clip of a video or picture file only: here it \
    selects nothing";

const RAW: &str = "This does not work on camera RAW yet: export a copy of the clip, and use that.";

/// The file it would be of cannot be read, so nobody can say that it is of it.
pub(crate) const UNREAD: &str =
    "its file cannot be read, so it is not known whether the depth or subject its mask uses is of it";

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

    /// As it is called in a sentence.
    pub fn name(self) -> &'static str {
        match self {
            Kind::Depth => "depth",
            Kind::Subject => "subject",
        }
    }

    /// What the button is called that makes it, in the mask's settings. (What is said when a map is
    /// lacking names it: [`State::says`].)
    pub fn button(self) -> &'static str {
        match self {
            Kind::Depth => "Analyze",
            Kind::Subject => "Follow through the clip",
        }
    }

    /// What makes it, and the version that has now. The version counts up when the same picture gives
    /// something else: a map of another version, or of another maker, is out of date.
    pub fn maker(self) -> (&'static str, u32) {
        match self {
            // (Of `splice_models::depth`, and of the application's work with it. 2: a phone's film is
            // upright; it was as it lies.)
            Kind::Depth => ("depth-anything-v2-small", 2),
            Kind::Subject => crate::subject::MAKER,
        }
    }

    fn bytes(self) -> usize {
        match self {
            Kind::Depth => 2,
            Kind::Subject => 1,
        }
    }
}

/// What a mask asks for: all it says that a map depends on. Whatever a mask gets that changes its
/// map belongs in here, and then a map made before the change is out of date everywhere.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Of<'a> {
    Depth,
    Subject(&'a [model::Click]),
}

impl<'a> Of<'a> {
    /// `None`: it is not made from the picture.
    pub fn asked(mask: &'a Mask) -> Option<Of<'a>> {
        Kind::of(&mask.shape).map(|kind| match kind {
            Kind::Depth => Of::Depth,
            Kind::Subject => Of::Subject(mask.clicks.as_deref().unwrap_or_default()),
        })
    }

    pub fn kind(self) -> Kind {
        match self {
            Of::Depth => Kind::Depth,
            Of::Subject(_) => Kind::Subject,
        }
    }

    /// In the words that a map's id is made of.
    fn settings(self) -> String {
        match self {
            Of::Depth => String::new(),
            Of::Subject(clicks) => {
                let one = |c: &model::Click| {
                    let keep = if c.keep { '+' } else { '-' };
                    let lay = if splice_model::upright::click_lay(c) { " lay" } else { "" };
                    format!("{keep}{} {:.4},{:.4} {}{lay}", c.object, c.x, c.y, c.time)
                };
                clicks.iter().map(one).collect::<Vec<_>>().join("; ")
            }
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
    /// What was asked for ([`Of`]).
    settings: String,
    /// The file it was worked out from ([`Content::name`]).
    file: String,
}

impl About {
    /// The map that is made now of `file` for a mask that asks for `of`.
    pub fn now(of: Of, file: &Content) -> About {
        let (by, version) = of.kind().maker();
        About::new(of, by, version, file)
    }

    /// The one that `by` made.
    pub fn new(of: Of, by: &str, by_version: u32, file: &Content) -> About {
        let (by, settings, file) = (by.into(), of.settings(), file.name());
        About { version: VERSION, kind: of.kind(), by, by_version, settings, file }
    }

    /// Whether it was made from what a mask asks for now.
    pub fn is_for(&self, of: Of) -> bool {
        self.kind == of.kind() && self.settings == of.settings()
    }

    /// Whether something else, or another version of it, makes such maps now.
    fn is_outdated(&self) -> bool {
        (self.by.as_str(), self.by_version) != self.kind.maker()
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

/// The times of a file at which one of its frames is shown: from, and up to where the next begins
/// (`Time::MIN` and `Time::MAX`: the file's first and last frame, however far beyond). [`span`]
/// makes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    pub from: Time,
    pub to: Time,
}

/// Where a frame is on the disk.
#[derive(Clone)]
struct Place {
    run: Arc<OsStr>,
    at: u64,
    len: u32,
    size: (u32, u32),
    sum: u32,
    span: Span,
    /// Which things were not found in it: bit n for the clicks' object n.
    lost: u8,
    read: Read,
}

/// Which of the pictures of a frame was read: another one once the frame was made again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    run: Arc<OsStr>,
    at: u64,
}

impl Place {
    fn record(&self) -> Record {
        Record { run: self.run.clone(), at: self.at }
    }
}

/// Whether a frame's picture was read.
#[derive(Clone, Copy, PartialEq)]
enum Read {
    Not,
    /// It was whole when its file had last changed then.
    Good(SystemTime),
    /// It cannot be: for everybody it is not there.
    Bad,
}

/// A file of frames, as far as it was read.
#[derive(Clone, Copy, PartialEq)]
struct Run {
    done: u64,
    changed: SystemTime,
}

/// What is known of a map on the disk.
#[derive(Clone)]
struct Known {
    about: About,
    /// The files of frames. (Their names begin with the time: the last is the newest.)
    runs: BTreeMap<Arc<OsStr>, Run>,
    /// Every one that was found of a frame.
    frames: BTreeMap<u64, Vec<Place>>,
    /// Another number whenever a frame came or went.
    state: u64,
    /// The times of the frames, and the state they are of.
    spans: Option<(u64, Spans)>,
    /// When somebody last looked into the folder.
    looked: Instant,
}

/// What a look into a map's folder has found.
struct Found {
    run: Arc<OsStr>,
    /// Where it began to read, and how far it came.
    from: u64,
    to: Run,
    frames: Vec<(u64, Place)>,
    /// It is not the file that was known.
    other: bool,
}

/// The maps on the disk. One is shared by everything in the program that reads or writes them.
pub struct Maps {
    root: PathBuf,
    known: Mutex<HashMap<String, Known>>,
    /// The store it was taken from ([`Maps::as_now`]).
    of: Option<Arc<Maps>>,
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
        Arc::new(Maps { root: root.into(), known: Mutex::default(), of: None })
    }

    /// The store as it is now: what is put there later is not seen in it. (Each map is as it is at the first
    /// look at it; a file that goes is gone.)
    pub fn as_now(self: &Arc<Maps>) -> Arc<Maps> {
        if self.of.is_some() {
            return self.clone();
        }
        Arc::new(Maps { root: self.root.clone(), known: Mutex::default(), of: Some(self.clone()) })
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

    /// What is known of a map, after a look into its folder if it is not known yet or `fresh`.
    /// `None`: there is no such map.
    fn look<R>(&self, id: &str, fresh: bool, with: impl FnOnce(&mut Known) -> R) -> Option<R> {
        if fresh || !self.lock().contains_key(id) {
            self.refresh(id, &|| true)?;
        }
        self.lock().get_mut(id).map(with)
    }

    /// Reads what is new in a map's folder. (Not under the lock: whoever draws would wait for it.)
    /// `Some(false)`: `go` said no before the end; what was read until then is known.
    fn refresh(&self, id: &str, go: &dyn Fn() -> bool) -> Option<bool> {
        if let Some(of) = &self.of {
            let has = self.lock().contains_key(id);
            if !has {
                if !of.refresh(id, go)? {
                    return Some(false);
                }
                let known = of.lock().get(id)?.clone();
                self.lock().entry(id.into()).or_insert(known);
            }
            return Some(true);
        }
        let folder = self.folder(id)?;
        let Some(about) = read_about(&folder).filter(|a| a.id() == id) else {
            self.lock().remove(id);
            return None;
        };
        let had = self.lock().get(id).map(|k| k.runs.clone()).unwrap_or_default();
        let (names, found, whole) = scan(&folder, &had, go);
        let mut known = self.lock();
        let k = known.entry(id.into()).or_insert_with(|| Known::new(about));
        // (Only those that were known before the look: one may have been written since.)
        had.keys().filter(|n| !names.contains(*n)).for_each(|n| k.drop_run(n));
        found.into_iter().for_each(|f| k.take_in(f));
        k.looked = Instant::now();
        Some(whole)
    }

    /// What a map is.
    pub fn about(&self, id: &str) -> Option<About> {
        self.look(id, false, |k| k.about.clone())
    }

    /// Whether a map has anything, and a number that is another one whenever what it has changes, also
    /// when it was deleted and made again (what was drawn with it is drawn again then).
    pub fn state(&self, id: &str) -> Option<u64> {
        self.look(id, true, |k| k.state)
    }

    /// The numbers of the frames that are there, of those in `within`. Each is read, once while its
    /// file stays as it is: not for the interface's thread.
    pub fn frames(&self, id: &str, within: impl RangeBounds<u64>) -> Vec<u64> {
        let within = (within.start_bound().cloned(), within.end_bound().cloned());
        let all = self.look(id, true, |k| k.frames.range(within).map(|f| *f.0).collect::<Vec<_>>());
        all.unwrap_or_default().into_iter().filter(|n| self.read(id, *n, false).is_some()).collect()
    }

    /// The map of frame `n` of the file (`None`: it is not there, or damaged).
    pub fn frame(&self, id: &str, n: u64) -> Option<Map> {
        self.recorded(id, n).map(|r| r.1)
    }

    /// The same, and which one it is.
    pub fn recorded(&self, id: &str, n: u64) -> Option<(Record, Map)> {
        let (record, map) = self.read(id, n, true)?;
        Some((record, map?))
    }

    /// Which picture of frame `n` would be read now. (Of another window's, a moment ago.)
    pub fn record(&self, id: &str, n: u64) -> Option<Record> {
        let old = self.look(id, false, |k| k.looked.elapsed() > LOOKED)?;
        self.look(id, old, |k| k.newest(n).map(Place::record))?
    }

    /// Reads frame `n`: the newest one that is whole. `None`: there is none. Without `unpacked` it is only
    /// seen to that there is one, which takes no reading if that was done before (then without the map).
    fn read(&self, id: &str, n: u64, unpacked: bool) -> Option<(Record, Option<Map>)> {
        let folder = self.folder(id)?;
        let mut looked = false;
        let mut bad: Option<Place> = None;
        loop {
            let find = |k: &mut Known| {
                let p = k.newest(n)?.clone();
                Some((k.about.kind, k.runs[&p.run].changed, p))
            };
            let known = self.look(id, false, find)?;
            let Some((kind, changed, p)) = known else {
                if looked {
                    return None;
                }
                (looked, _) = (true, self.refresh(id, &|| true)?);
                continue;
            };
            // (It was just found to be bad, and is given again: that has no end.)
            if bad.as_ref().is_some_and(|b| b.run == p.run && b.at == p.at) {
                return None;
            }
            if !unpacked && p.read == Read::Good(changed) {
                return Some((p.record(), None));
            }
            let packed = || -> std::io::Result<Vec<u8>> {
                let mut f = std::fs::File::open(folder.join(&*p.run))?;
                f.seek(SeekFrom::Start(p.at + HEAD as u64))?;
                let mut bytes = vec![0; p.len as usize];
                f.read_exact(&mut bytes)?;
                Ok(bytes)
            };
            let bytes = packed();
            // It was deleted behind our back?
            if bytes.is_err() && !looked {
                (looked, _) = (true, self.refresh(id, &|| true)?);
                continue;
            }
            // (Not an older one instead: it may be on another scale.)
            if bytes.is_err() && self.of.is_some() {
                return None;
            }
            let whole = bytes.ok().filter(|b| crc(b) == p.sum);
            let map = whole.as_ref().filter(|_| unpacked).and_then(|b| Map::unpack(kind, p.size, b));
            let good = if unpacked { map.is_some() } else { whole.is_some() };
            for maps in [Some(self), self.of.as_deref()].into_iter().flatten() {
                maps.look(id, false, |k| k.mark(n, &p, if good { Read::Good(changed) } else { Read::Bad }));
            }
            if good {
                return Some((p.record(), map));
            }
            log::warn!("frame {n} of the map {id} is damaged");
            bad = Some(p);
        }
    }

    /// The numbers of the frames shown at `times` (as [`Shows::times`] says them) that are there, and
    /// how many of the times show one that is not.
    fn at_all(&self, id: &str, times: impl Iterator<Item = (Time, bool)>) -> (BTreeSet<u64>, usize) {
        let Some(spans) = self.look(id, true, Known::spans) else { return (BTreeSet::new(), times.count()) };
        let (mut there, mut lacking) = (BTreeSet::new(), 0);
        for t in times {
            match at(&spans, t) {
                Some(n) => _ = there.insert(n),
                None => lacking += 1,
            }
        }
        (there, lacking)
    }

    /// At how many of `times` the frame that the file shows is not there (as far as is known: a
    /// picture that nobody has read may be damaged).
    pub fn lacking(&self, id: &str, times: impl Iterator<Item = (Time, bool)>) -> usize {
        self.at_all(id, times).1
    }

    /// The number of the frame that is there for what the file shows at a time.
    pub fn at(&self, id: &str, time: (Time, bool)) -> Option<u64> {
        self.at_all(id, [time].into_iter()).0.pop_first()
    }

    /// How many frames are there from frame `n` on, one after the other.
    pub fn row(&self, id: &str, n: u64) -> usize {
        let row = |k: &mut Known| k.frames.range(n..).zip(n..).take_while(|((there, _), n)| *there == n).count();
        self.look(id, true, row).unwrap_or(0)
    }

    /// Whether there is something that does not hang together with what a clip shows (`times`): between them
    /// is a frame that was not worked out.
    pub fn others(&self, id: &str, times: impl Iterator<Item = (Time, bool)>) -> bool {
        let shown = self.at_all(id, times).0;
        let (Some(first), Some(last)) = (shown.first(), shown.last()) else { return false };
        let all = self.look(id, true, |k| k.frames.keys().copied().collect::<Vec<_>>()).unwrap_or_default();
        let mut rows = all.chunk_by(|a, b| a + 1 == *b);
        rows.any(|r| r[r.len() - 1] < *first || r[0] > *last)
    }

    /// The frame that was put there last, and when the file shows it.
    pub fn newest(&self, id: &str) -> Option<(u64, Span)> {
        self.look(id, true, |k| {
            let all = k.frames.keys().filter_map(|n| Some((*n, k.newest(*n)?)));
            all.max_by_key(|(_, p)| (p.run.clone(), p.at)).map(|(n, p)| (n, p.span))
        })?
    }

    /// The frames in which something was not found, each with what (bit n: the clicks' object n).
    pub fn lost(&self, id: &str) -> BTreeMap<u64, u8> {
        self.look(id, true, |k| k.lost()).unwrap_or_default()
    }

    /// What was not found in the frames of `times`, each given with a number of the caller's: that, the
    /// file's frame, and which things.
    pub fn lost_at(&self, id: &str, times: impl Iterator<Item = (i64, (Time, bool))>) -> Vec<(i64, u64, u8)> {
        let (lost, spans) = self.look(id, true, |k| (k.lost(), k.spans())).unwrap_or_default();
        if lost.is_empty() {
            return Vec::new();
        }
        times.filter_map(|(f, t)| at(&spans, t).and_then(|n| Some((f, n, *lost.get(&n)?)))).collect()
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
        Ok(Writer { maps: self.clone(), about: about.clone(), id, file, path, written: 0, joined: Vec::new() })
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
        // (Not from under somebody who works on it: they find out, and end.)
        let claim = self.claim(id);
        self.lock().remove(id);
        for f in files(&folder) {
            let name = f.file_name();
            let name = name.to_string_lossy();
            if name == ABOUT || [".part", FRAMES, KEPT].iter().any(|e| name.ends_with(e)) {
                std::fs::remove_file(f.path()).map_err(|e| format!("{}: {e}", f.path().display()))?;
            }
        }
        if claim.is_ok() {
            let _ = std::fs::remove_file(self.lock_file(id));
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

/// A record's head: mark, number (its highest byte: what was not found), times, size, length and checksum of the picture; all little endian.
/// The mark is written over these with their own checksum, so that a torn head is known for one.
fn head(n: u64, span: Span, size: (u32, u32), packed: &[u8], lost: u8) -> [u8; HEAD] {
    let mut out = [0; HEAD];
    out[4..12].copy_from_slice(&(n | u64::from(lost) << NUMBER).to_le_bytes());
    out[12..20].copy_from_slice(&span.from.ticks().to_le_bytes());
    out[20..28].copy_from_slice(&span.to.ticks().to_le_bytes());
    out[28..30].copy_from_slice(&(size.0 as u16).to_le_bytes());
    out[30..32].copy_from_slice(&(size.1 as u16).to_le_bytes());
    out[32..36].copy_from_slice(&(packed.len() as u32).to_le_bytes());
    out[36..40].copy_from_slice(&crc(packed).to_le_bytes());
    let mark = MARK ^ crc(&out[4..]);
    out[..4].copy_from_slice(&mark.to_le_bytes());
    out
}

/// A head read again: the frame's number, and where it is (at `at` of file `run`).
fn unhead(b: &[u8; HEAD], run: &Arc<OsStr>, at: u64) -> Option<(u64, Place)> {
    let word = |i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
    let long = |i: usize| i64::from_le_bytes(b[i..i + 8].try_into().expect("eight"));
    if word(0) != MARK ^ crc(&b[4..]) {
        return None;
    }
    let size = (word(28) & 0xffff, word(28) >> 16);
    let fair = |n: u32| (1..=LARGEST).contains(&n);
    let most = 2 * u64::from(size.0) * u64::from(size.1) + 100_000;
    let time = |i: usize| Time::from_ticks(long(i));
    let span = Span { from: time(12), to: time(20) };
    let (n, lost) = (long(4) as u64 & ((1 << NUMBER) - 1), b[11]);
    let place = Place { run: run.clone(), at, len: word(32), size, sum: word(36), span, lost, read: Read::Not };
    (fair(size.0) && fair(size.1) && u64::from(place.len) <= most && span.from <= span.to).then_some((n, place))
}

/// Looks for frames in `folder`, behind what is known of its files: the files there are, and what is
/// new in them, and whether `go` let it come to the end.
fn scan(
    folder: &Path,
    had: &BTreeMap<Arc<OsStr>, Run>,
    go: &dyn Fn() -> bool,
) -> (BTreeSet<Arc<OsStr>>, Vec<Found>, bool) {
    let ours = files(folder).map(|f| f.file_name()).filter(|n| is_frames(n)).take(RUNS);
    let names: BTreeSet<Arc<OsStr>> = ours.map(Into::into).collect();
    let (mut all, mut whole) = (Vec::new(), true);
    for run in &names {
        if !whole {
            break;
        }
        let path = folder.join(&**run);
        let Ok(meta) = std::fs::metadata(&path) else { continue };
        let (long, changed) = (meta.len(), meta.modified().unwrap_or(SystemTime::UNIX_EPOCH));
        // (Shorter than it was: another file.)
        let other = had.get(run).is_some_and(|r| long < r.done);
        let from = had.get(run).filter(|_| !other).map_or(0, |r| r.done);
        let mut found = Found { run: run.clone(), from, to: Run { done: from, changed }, frames: Vec::new(), other };
        let done = &mut found.to.done;
        if long >= *done + HEAD as u64
            && let Ok(mut file) = std::fs::File::open(&path)
        {
            while *done + HEAD as u64 <= long {
                if found.frames.len() % ASK == ASK - 1 && !go() {
                    whole = false;
                    break;
                }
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
                found.frames.push((n, place));
                *done = end;
            }
        }
        if had.get(run) != Some(&found.to) {
            all.push(found);
        }
    }
    (names, all, whole)
}

fn is_frames(name: &OsStr) -> bool {
    name.to_string_lossy().ends_with(FRAMES)
}

/// The number of the frame that is shown at a time, if it is one of `spans` (ascending).
fn at(spans: &[(Span, u64)], (time, back): (Time, bool)) -> Option<u64> {
    let Some(t) = plan::sampled(time, pick(back)) else { return spans.first().map(|s| s.1) };
    let (span, n) = spans[..spans.partition_point(|s| s.0.from <= t)].last()?;
    (t < span.to).then_some(*n)
}

/// When which frame is shown.
type Spans = Arc<Vec<(Span, u64)>>;

impl Known {
    fn new(about: About) -> Known {
        Known {
            about,
            runs: BTreeMap::new(),
            frames: BTreeMap::new(),
            state: another(),
            spans: None,
            looked: Instant::now(),
        }
    }

    /// The one that is read of a frame.
    fn newest(&self, n: u64) -> Option<&Place> {
        let whole = self.frames.get(&n)?.iter().filter(|p| p.read != Read::Bad);
        whole.max_by(|a, b| (&a.run, a.at).cmp(&(&b.run, b.at)))
    }

    /// The times of the frames that are there, ascending.
    fn spans(&mut self) -> Spans {
        if let Some((_, all)) = self.spans.as_ref().filter(|s| s.0 == self.state) {
            return all.clone();
        }
        let mut all: Vec<_> = self.frames.keys().filter_map(|n| Some((self.newest(*n)?.span, *n))).collect();
        all.sort_unstable_by_key(|(s, n)| (s.from, *n));
        let all = Arc::new(all);
        self.spans = Some((self.state, all.clone()));
        all
    }

    fn lost(&self) -> BTreeMap<u64, u8> {
        let one = |n: &u64| Some((*n, self.newest(*n)?.lost)).filter(|(_, lost)| *lost != 0);
        self.frames.keys().filter_map(one).collect()
    }

    fn drop_run(&mut self, run: &Arc<OsStr>) {
        self.runs.remove(run);
        self.frames.values_mut().for_each(|all| all.retain(|p| p.run != *run));
        self.frames.retain(|_, all| !all.is_empty());
        self.state = another();
    }

    /// (Two may have looked at the same time, and one of them got farther.)
    fn take_in(&mut self, f: Found) {
        if f.other {
            self.drop_run(&f.run);
        }
        let done = self.runs.get(&f.run).map_or(0, |r| r.done);
        if f.from > done || f.to.done < done {
            return;
        }
        self.runs.insert(f.run, f.to);
        for (n, place) in f.frames.into_iter().filter(|(_, p)| p.at >= done) {
            self.frames.entry(n).or_default().push(place);
            self.state = another();
        }
    }

    fn mark(&mut self, n: u64, place: &Place, read: Read) {
        let same = |p: &&mut Place| p.run == place.run && p.at == place.at;
        if let Some(p) = self.frames.get_mut(&n).and_then(|all| all.iter_mut().find(same)) {
            p.read = read;
            if read == Read::Bad {
                self.state = another();
            }
        }
    }
}

/// A number that was not given yet.
fn another() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Puts frames into a map.
pub struct Writer {
    maps: Arc<Maps>,
    about: About,
    id: String,
    file: std::fs::File,
    path: PathBuf,
    written: usize,
    /// The files of what was put there at once ([`Writer::join`]).
    joined: Vec<PathBuf>,
}

/// Frames that are put into a map all at once, or not at all ([`Writer::apart`]).
pub struct Apart {
    file: std::fs::File,
    path: PathBuf,
    kind: Kind,
}

impl Apart {
    pub fn put(&mut self, n: u64, span: Span, map: &Map) -> Result<(), String> {
        put(&mut self.file, self.kind, n, span, map, 0)
    }
}

impl Drop for Apart {
    fn drop(&mut self) {
        // (Nothing is there any more once it was joined.)
        let _ = std::fs::remove_file(&self.path);
    }
}

fn put(file: &mut std::fs::File, kind: Kind, n: u64, span: Span, map: &Map, lost: u8) -> Result<(), String> {
    map.check()?;
    if map.kind() != kind {
        return Err("a map of another kind".into());
    }
    let failed = |e: std::io::Error| format!("What was worked out could not be kept: {e}");
    let packed = map.pack().map_err(failed)?;
    let mut record = head(n, span, (map.width, map.height), &packed, lost).to_vec();
    record.extend_from_slice(&packed);
    file.write_all(&record).map_err(failed)
}

const GONE: &str = "The analyses were deleted while this one was made. Start it again.";

impl Writer {
    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn written(&self) -> usize {
        self.written
    }

    /// Puts frame `n` there, which the file shows at the times `span`.
    pub fn put(&mut self, n: u64, span: Span, map: &Map) -> Result<(), String> {
        self.put_found(n, span, map, 0)
    }

    /// The same, with what was not found in it (bit n: the clicks' object n): in the frame's own record, so
    /// that nobody has the one without the other.
    pub fn put_found(&mut self, n: u64, span: Span, map: &Map, lost: u8) -> Result<(), String> {
        // (Whole, or at the end of the file and not read: then nothing may come after it.)
        put(&mut self.file, self.about.kind, n, span, map, lost)?;
        // (By another window: then nobody will ever find this one.)
        if !self.path.exists() || !self.path.with_file_name(ABOUT).exists() {
            return Err(GONE.into());
        }
        self.written += 1;
        Ok(())
    }

    /// For frames that are of use together only: nobody sees them before they are joined
    /// ([`Writer::join`]), and if they never are, they are gone.
    pub fn apart(&self) -> Result<Apart, String> {
        // (What is put there later is what counts: its name is the later one.)
        let path = self.path.with_file_name(format!("{}.{FRAMES}.part", unique()));
        let file = std::fs::File::options().append(true).create_new(true).open(&path);
        let file = file.map_err(|e| format!("What was worked out could not be kept: {e}"))?;
        Ok(Apart { file, path, kind: self.about.kind })
    }

    /// Puts all of `these` there at once.
    pub fn join(&mut self, these: Apart) -> Result<(), String> {
        let to = these.path.with_extension("");
        std::fs::rename(&these.path, &to).map_err(|_| GONE.to_string())?;
        self.joined.push(to);
        // (A frame that was there is another one now: whoever knows the old one must not go on from it.)
        self.maps.refresh(&self.id, &|| true);
        Ok(())
    }

    /// Takes back what this one has put there.
    pub fn forget(self) -> Result<(), String> {
        drop(self.file);
        for path in self.joined.iter().chain([&self.path]) {
            match std::fs::remove_file(path) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(format!("{}: {e}", path.display())),
                _ => {}
            }
        }
        self.maps.refresh(&self.id, &|| true);
        // (Another window may just have begun with the same one.)
        let folder = self.path.parent().expect("a map's folder");
        if !files(folder).any(|f| is_frames(&f.file_name())) {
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
        self.frames(within).map(|f| f.1)
    }

    /// The same with the timeline frames' numbers.
    pub fn frames(&self, within: Option<(i64, i64)>) -> impl Iterator<Item = (i64, (Time, bool))> {
        let mut frames = self.film.as_ref().map_or((0, 1), |s| s.frames);
        if let (Some((a, b)), Some(_)) = (within, &self.film) {
            frames = (frames.0.max(a), frames.1.min(b));
        }
        (frames.0..frames.1).map(|f| (f, self.film.as_ref().map_or((Time::ZERO, false), |s| s.source(f))))
    }

    /// Whether it is a picture file: every frame of the clip shows the same.
    pub fn is_still(&self) -> bool {
        self.film.is_none()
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

/// How what one mask of a clip reads stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// Every frame the clip shows is there.
    Whole,
    /// So many are not.
    Lacking(usize),
    /// None is: it was never made, was deleted, or is on another computer.
    Missing,
    /// Nobody has clicked on anything yet.
    Unclicked,
    /// It was made before the mask was changed (a subject's clicks): the monitor shows it, and
    /// nothing else takes it for the mask's.
    OutOfDate,
    /// What made it is another version now: it is shown as one that is out of date is.
    OtherVersion,
    /// It is of another file.
    OtherFile,
    /// There is no picture to work on.
    Never,
}

impl State {
    /// Why nothing can be drawn with it, after the clip's name, and what to do (`None`: it can be).
    pub fn says(self, kind: Kind) -> Option<String> {
        let (what, button) = (kind.name(), kind.button());
        let why = match self {
            State::Whole => return None,
            State::Never => return Some(NO_PICTURE.into()),
            State::Unclicked => {
                return Some("its magic mask has nothing to go by: click on the person or thing in the picture".into());
            }
            State::Missing | State::Lacking(_) => "is not worked out for all of it",
            State::OutOfDate => "was worked out before the mask was changed",
            State::OtherVersion => "was worked out by another version of Splice",
            State::OtherFile => "was worked out from another file",
        };
        Some(format!("the {what} its mask uses {why}: press {button} in the mask's settings"))
    }

    /// What the monitor shows meanwhile.
    pub(crate) fn meanwhile(self) -> &'static str {
        match self {
            State::Whole | State::Never => "",
            State::OutOfDate | State::OtherVersion => ". Until then the old one is shown",
            _ => ". Until then the mask selects nothing",
        }
    }
}

/// Whether the map `id` is for `of` and of `file`. The one place where that is decided.
pub(crate) fn whose(maps: &Maps, id: Option<&str>, of: Of, file: Option<&Content>) -> Result<(), State> {
    if id.is_none() && matches!(of, Of::Subject([])) {
        return Err(State::Unclicked);
    }
    let about = id.and_then(|id| maps.about(id)).filter(|a| a.kind == of.kind()).ok_or(State::Missing)?;
    if file.is_some_and(|f| !about.is_of(f)) {
        return Err(State::OtherFile);
    }
    match () {
        () if !about.is_for(of) => Err(State::OutOfDate),
        () if about.is_outdated() => Err(State::OtherVersion),
        () => Ok(()),
    }
}

/// How `mask` of `clip` stands. `file`: what the clip's file is (`None`: it is not there to ask).
/// `within`: only these timeline frames are asked for. (It reads no pictures: one that is damaged
/// lacks once somebody has met it.)
pub fn state(
    project: &Project,
    clip: &str,
    mask: &Mask,
    maps: &Maps,
    file: Option<&Content>,
    within: Option<(i64, i64)>,
) -> State {
    let (Ok((shows, _)), Some(of)) = (Shows::of(project, clip), Of::asked(mask)) else { return State::Never };
    let id = mask.map.as_ref().map(|m| m.id.as_str());
    if let Err(why) = whose(maps, id, of, file) {
        return why;
    }
    let id = id.expect("it has one");
    match maps.lacking(id, shows.times(within)) {
        0 => State::Whole,
        n if n == shows.times(within).count() => State::Missing,
        n => State::Lacking(n),
    }
}

/// Finds what an export cannot draw: the clips (nested sequences' too, and those a multicam clip shows)
/// with a mask that needs what is not there, named, before anything is written; and what a magic mask
/// was to hide and has lost, unless the user agreed to that ([`crate::subject::uncovered`]). `find`
/// gives an item's own file. Between timeline frames `first` and `stop` of the sequence. No picture is
/// read for it, but for a map that nobody has looked at yet the heads of its frames are: `Ok(false)` if
/// `go` says no meanwhile, and the next look goes on from there. (A picture that is damaged stops the
/// export where it is drawn, and lacks from then on.)
pub fn check(
    project: &Project,
    maps: Option<&Maps>,
    find: &dyn Fn(&Media) -> Option<PathBuf>,
    frames: (i64, i64),
    go: &dyn Fn() -> bool,
) -> Result<bool, String> {
    match (maps, lacks(project, maps, find, frames, go)) {
        // (What has to be asked is asked by the look that comes to the end.)
        (None, why) | (_, why @ Ok(false)) => why,
        (Some(maps), why) => crate::subject::asked(why.map(|_| ()), project, maps, frames).map(|()| true),
    }
}

/// Every frame there is: of a nested sequence it is not asked which are seen.
pub(crate) const ALL: (i64, i64) = (0, i64::MAX);

/// A clip that is drawn, its timeline frames with its transitions, and what it plays.
#[derive(Clone, Copy)]
pub(crate) struct Drawn<'a> {
    pub clip: &'a Clip,
    pub frames: (i64, i64),
    pub plays: Plays<'a>,
}

/// What a clip plays, at the end of its subclips.
#[derive(Clone, Copy)]
pub(crate) enum Plays<'a> {
    Nest(&'a Project),
    File(&'a Media),
    /// It is an adjustment layer.
    Adjusts,
    /// A picture that is made, with nothing filmed in it.
    Made,
    Unknown,
}

/// A sequence as it is planned: each of its multicam clips is the angle that it shows.
pub(crate) fn planned(project: &Project) -> Cow<'_, Project> {
    match splice_model::editorial::expanded_project(project) {
        Ok(Some((p, _))) => Cow::Owned(p),
        // (Of one that cannot be planned no picture is drawn, and an angle is unknown.)
        _ => Cow::Borrowed(project),
    }
}

/// The clips of a [`planned`] sequence that are drawn between these frames. Whoever looks into the sequences
/// that are nested goes by this, so that nobody forgets one that is an angle or has a subclip.
pub(crate) fn drawn(planned: &Project, frames: (i64, i64)) -> impl Iterator<Item = Drawn<'_>> {
    on_screen(planned, frames).filter(|d| d.clip.kind == ClipKind::Video)
}

/// The same with the titles.
fn on_screen(planned: &Project, (first, stop): (i64, i64)) -> impl Iterator<Item = Drawn<'_>> {
    planned.clips.iter().filter_map(move |c| {
        let shown = c.kind != ClipKind::Audio && c.is_enabled() && !planned.track_hidden(&c.kind, c.track);
        let frames = shown.then(|| spans(planned, c)).filter(|f| f.0 < stop && f.1 > first)?;
        let media = c.media_id.as_deref().and_then(|m| planned.media_by_id(m));
        let plays = match media.and_then(|m| plan::root_media(planned, m).ok()) {
            None => Plays::Unknown,
            Some((root, _)) => match root.nested_project.as_deref() {
                Some(child) => Plays::Nest(child),
                None if root.multicam.is_some() => Plays::Unknown,
                None if root.adjustment == Some(true) => Plays::Adjusts,
                None if root.native_generator == Some(plan::GENERATOR_ADJUSTMENT) => Plays::Adjusts,
                None if root.native_generator.is_some() => Plays::Made,
                None => Plays::File(root),
            },
        };
        Some(Drawn { clip: c, frames, plays })
    })
}

/// What is told of each clip that is seen: its sequence, itself, and which of its frames.
pub type Seer<'a> = &'a mut dyn FnMut(&Project, &Clip, (i64, i64));

/// Everything that is seen between these frames, the titles too, and what is seen of the sequences in it while
/// they are: `f` is given the sequence as it is [`planned`], the clip, and which of the clip's frames.
pub fn each_seen(project: &Project, (first, stop): (i64, i64), f: Seer<'_>) {
    let planned = planned(project);
    for d in on_screen(&planned, (first, stop)) {
        let within = (d.frames.0.max(first), d.frames.1.min(stop));
        f(&planned, d.clip, within);
        inside(&planned, &d, within, f);
    }
}

/// The same for what is seen inside clip `c` while it is, the clip itself not included. (How long that is, the
/// clip after it has a part in: its transition may begin with this one.)
pub fn each_inside(project: &Project, c: &Arc<Clip>, f: Seer<'_>) {
    let alone = Project { clips: [c.clone()].into_iter().collect(), ..project.clone() };
    let planned = planned(&alone);
    let frames = spans(project, c);
    on_screen(&planned, ALL).for_each(|d| inside(&planned, &d, frames, f));
}

/// What a clip of a [`planned`] sequence that plays another one shows of that between these frames.
fn inside(planned: &Project, d: &Drawn<'_>, (first, stop): (i64, i64), f: Seer<'_>) {
    let (c, media) = (d.clip, d.clip.media_id.as_deref().and_then(|m| planned.media_by_id(m)));
    let (Plays::Nest(child), Some(Ok((root, into)))) = (d.plays, media.map(|m| plan::root_media(planned, m))) else {
        return;
    };
    let at = |frame: i64| {
        let (t, pick) = plan::source_at(c, plan::lead(c), planned.frame_rate.frames(frame));
        crate::nest::nested_frame(root, child, t + into, pick)
    };
    // (A clip goes one way all along.)
    let (a, b) = (at(first), at(stop - 1));
    each_seen(child, (a.min(b), a.max(b) + 1), f);
}

/// The timeline frames of a clip, its transitions' included.
pub fn spans(project: &Project, c: &Clip) -> (i64, i64) {
    let titled = c.kind == ClipKind::Title;
    let (lead, tail) = if titled { (Time::ZERO, Time::ZERO) } else { plan::lead_and_tail(project, c) };
    let rate = project.frame_rate;
    (rate.frame_ceil(c.start - lead), rate.frame_ceil(c.end() + tail))
}

/// [`check`] without the question about what was lost.
pub(crate) fn lacks(
    project: &Project,
    maps: Option<&Maps>,
    find: &dyn Fn(&Media) -> Option<PathBuf>,
    frames: (i64, i64),
    go: &dyn Fn() -> bool,
) -> Result<bool, String> {
    let planned = planned(project);
    let mut nests: Vec<&Project> = Vec::new();
    for Drawn { clip: c, plays, .. } in drawn(&planned, frames) {
        if let Plays::Nest(child) = plays
            && !nests.iter().any(|n| std::ptr::eq(*n, child))
        {
            nests.push(child);
            if !lacks(child, maps, find, ALL, go)? {
                return Ok(false);
            }
        }
        if needed(c).next().is_none() {
            continue;
        }
        let name = named_in(project, &c.id);
        let Ok((_, item)) = Shows::of(project, &c.id) else {
            return Err(format!("{name}: {NO_PICTURE}. Remove the mask, or put it on the clips inside."));
        };
        let file = find(item).and_then(|p| Content::of(&p).ok()).ok_or_else(|| format!("{name}: {UNREAD}."))?;
        for m in needed(c) {
            let id = m.map.as_ref().map(|m| m.id.as_str());
            if !go() || maps.zip(id).is_some_and(|(maps, id)| maps.refresh(id, go) == Some(false)) {
                return Ok(false);
            }
            let within = Some(frames);
            let s = maps.map_or(State::Missing, |maps| state(project, &c.id, m, maps, Some(&file), within));
            if let Some(why) = Kind::of(&m.shape).and_then(|kind| s.says(kind)) {
                return Err(format!("{name}: {why}."));
            }
        }
    }
    Ok(true)
}

/// The masks of a clip that something is drawn with and that read a map.
pub(crate) fn needed(c: &Clip) -> impl Iterator<Item = &Mask> {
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
pub(crate) fn inside_of(plan: &plan::FramePlan, f: &mut dyn FnMut(&str)) {
    for l in plan.layers() {
        l.maps.iter().filter_map(|m| m.id.as_deref()).for_each(&mut *f);
        if let plan::Content::Nested { plan, .. } = &l.content {
            inside_of(plan, f);
        }
    }
}

/// A clip as it is called in a sentence: its file, and where it begins.
pub fn named(project: &Project, c: &Clip) -> String {
    let media = c.media_id.as_deref().and_then(|m| project.media_by_id(m));
    let at = c.start.as_secs_f64();
    let name = media.map_or("a clip", |m| &m.name);
    format!("{name} at {}:{:04.1}", (at / 60.0) as u64, at % 60.0)
}

/// What one mask or window of a layer takes from a map at one frame. (Its `Debug` form is part of a
/// nested sequence's cache key, through the frame plan.)
#[derive(Clone, Debug, PartialEq)]
pub struct MapPlan {
    pub target: Target,
    /// Which of the masks that are drawn it is (`None`: a window).
    pub nth: Option<usize>,
    /// What the mask asks for: a subject's clicks (`None`: the depth).
    pub clicks: Option<Arc<[model::Click]>>,
    /// `None`: nothing was worked out yet.
    pub id: Option<String>,
    pub take: Take,
}

impl MapPlan {
    pub fn of(&self) -> Of<'_> {
        self.clicks.as_ref().map_or(Of::Depth, |c| Of::Subject(c))
    }
}

/// Every mask and window of a clip that reads a map and is switched on.
pub(crate) fn plans(clip: &Clip, local: f64, step: f64) -> Vec<MapPlan> {
    let mut out = Vec::new();
    let effects = clip.effects.as_ref().filter(|e| e.bypass != Some(true));
    let masks = effects.and_then(|e| e.masks.as_ref()).into_iter().flatten().enumerate();
    for (nth, (n, m)) in masks.filter(|(_, m)| m.enabled != Some(false)).enumerate() {
        out.extend(reads(Target::Mask(n), Some(nth), m, &|name, base, bounds| {
            crate::effects::animated(clip, &format!("mask.{n}.{name}"), local, base, step, bounds)
        }));
    }
    out.extend(splice_model::secondary::list(clip).iter().filter_map(|s| of_window(clip, s, local)));
    out
}

/// The map that the window of a clip's correction reads, if it does and is switched on.
pub(crate) fn of_window(clip: &Clip, s: &splice_model::secondary::Secondary, local: f64) -> Option<MapPlan> {
    let w = s.window.as_ref().filter(|w| w.enabled != Some(false))?;
    reads(Target::Window(s.id), None, w, &|name, base, bounds| {
        crate::secondary::animated(clip, s.id, &format!("window.{name}"), local, base, bounds)
    })
}

/// A mask's value at some time, by its name, what it is without keyframes and its bounds.
type Value<'a> = &'a dyn Fn(&str, f64, (f64, f64)) -> f64;

/// What the mask reads.
fn reads(target: Target, nth: Option<usize>, m: &Mask, value: Value) -> Option<MapPlan> {
    let v = |name: &str, own: Option<f64>, default: f64, low: f64, high: f64| {
        (value(name, own.filter(|v| v.is_finite()).unwrap_or(default), (low, high)) / 100.0) as f32
    };
    let (kind, clicks) = match Of::asked(m)? {
        Of::Depth => (Kind::Depth, None),
        Of::Subject(c) => (Kind::Subject, Some(c.into())),
    };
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
    Some(MapPlan { target, nth, clicks, id: m.map.as_ref().map(|m| m.id.clone()), take })
}

fn pick(back: bool) -> Pick {
    if back { Pick::Before } else { Pick::AtOrBefore }
}

/// The number of the frame that a file whose pictures start at `start` shows at a time (as
/// [`Shows::times`] says it).
pub fn number(index: &splice_media::FrameIndex, start: Time, (t, back): (Time, bool)) -> usize {
    plan::frame_shown(index, start, t, pick(back)).min(index.len() - 1)
}

/// The times at which such a file shows frame `n`: exactly those for which [`number`] says so.
pub fn span(index: &splice_media::FrameIndex, start: Time, n: usize) -> Span {
    // (Rounded up: a time in ticks is at or after a frame's beginning just when it is after that.)
    let begins = |n: usize| {
        let before = splice_media::Rational::ZERO - index.time_of(index.pts[n]);
        start - Time::from_ticks(before.mul_int_floor(splice_model::time::TICKS_PER_SECOND))
    };
    let last = n + 1 >= index.len();
    Span { from: if n == 0 { Time::MIN } else { begins(n) }, to: if last { Time::MAX } else { begins(n + 1) } }
}

/// A time of a file (as [`Shows::times`] says it) as a click keeps it: microseconds at which
/// [`Frames::at`] finds the same frame.
pub fn click_time((t, back): (Time, bool)) -> i64 {
    // (A click has no direction: what is played backwards is looked for as much earlier.)
    let t = if back { t - plan::SAMPLE_TOLERANCE - plan::SAMPLE_TOLERANCE } else { t };
    splice_model::track::micros(t).max(0)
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
    fitted: Mutex<Vec<Span>>,
}

impl Control {
    /// The depths of the frames of these times, which were there, are on another scale now.
    pub fn fitted(&self, times: Span) {
        self.fitted.lock().unwrap_or_else(|e| e.into_inner()).push(times);
    }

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
            std::thread::sleep(Duration::from_millis(50));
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
            fitted: Mutex::default(),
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

    /// Which depths that were there it has put on another scale until now.
    pub fn fitted(&self) -> Vec<Span> {
        self.control.fitted.lock().unwrap_or_else(|e| e.into_inner()).clone()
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
