//! Camera RAW sources: CinemaDNG (and single DNG stills) decoded here and developed on the GPU
//! with the clip's own settings; other RAW formats decoded by the vendor's program in a
//! separate process (`splice_raw::vendor`), exactly where and how the reference does it.
//!
//! * **Frames and time.** A DNG sequence's frame `n` is at `n / rate` (the DNG FrameRate tag,
//!   else the media item's rate, else 24); a missing frame number holds the previous picture
//!   (`splice_raw::Sequence`), so later frames keep their time. A single DNG is a still.
//! * **Caches.** Developed frames are kept on the GPU under a key of the sequence fingerprint
//!   (every member's name, size and time), the settings and the debayer scale: a changed
//!   setting or a repaired frame never shows a stale picture. Each frame's file is checked
//!   (one `stat`) before its cached picture is used, and the folder before a source is reused.
//! * **Decode-ahead.** Reading and unpacking a frame runs on worker threads ahead of the
//!   playhead (and of the export), into a byte-bounded cache of Bayer planes; the GPU develops
//!   when the frame is drawn.
//! * **Quality.** The monitor develops at the clip's debayer setting (half by default, as the
//!   reference's preview); the export always at full resolution.
//! * **Blackmagic RAW** is developed by the library the user has installed, in a process of
//!   Splice's own (`splice_raw::bridge`), which keeps the clip open and works on the next frames
//!   while one is drawn. What goes wrong there is a notice and the slate in the monitor, and
//!   stops an export; only a frame the camera dropped, by the library's own word, is held over from
//!   the one before it, and said.
//! * **Vendor formats.** No decoder: the export refuses with the reference's message, unless
//!   the media item has an attached proxy, which then plays instead; the monitor shows the
//!   reference's dark slate and says why.

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use splice_media::{SourceId, Time, VideoFrame, frame::Plane as MediaPlane};
use splice_model::FrameRate;
use splice_model::schema::Media;
use splice_raw::bridge::{self, wire::Look};
use splice_raw::develop::{Develop, Plane, Sensor};
use splice_raw::dng::{self, DngMeta};
use splice_raw::sequence::{Sequence, stamp};
use splice_raw::settings::{Debayer as Quality, RawFormat, RawSettings, RawSettingsInput};
use splice_raw::vendor::{self, Tool};

use crate::{EngineError, Result};

type Stamp = Option<splice_raw::sequence::Stamp>;

/// One frame's file, read and unpacked.
pub(crate) struct Decoded {
    pub meta: DngMeta,
    pub plane: Plane,
}

// -------------------------------------------------------------------------------------------
// Decode-ahead of Bayer planes
// -------------------------------------------------------------------------------------------

#[derive(Default)]
struct Planes {
    /// By file: its stamp when read, and the result.
    done: HashMap<PathBuf, (Stamp, Arc<std::result::Result<Decoded, String>>)>,
    order: VecDeque<PathBuf>,
    bytes: usize,
    in_flight: HashSet<PathBuf>,
    queue: VecDeque<PathBuf>,
    stop: bool,
}

struct Shared {
    planes: Mutex<Planes>,
    ready: Condvar,
    work: Condvar,
    budget: usize,
}

/// Reads and unpacks DNG frames on worker threads.
pub(crate) struct Ahead {
    shared: Arc<Shared>,
    workers: Vec<std::thread::JoinHandle<()>>,
}

pub(crate) fn decode_file(path: &Path) -> std::result::Result<Decoded, String> {
    let (bytes, meta) = dng::read(path).map_err(|e| e.to_string())?;
    let data = dng::bayer_plane(&bytes, &meta).map_err(|e| {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        format!("{name}: {e}")
    })?;
    Ok(Decoded { plane: Plane { width: meta.width, height: meta.height, data }, meta })
}

impl Ahead {
    fn new(budget: usize) -> Ahead {
        let shared = Arc::new(Shared {
            planes: Mutex::new(Planes::default()),
            ready: Condvar::new(),
            work: Condvar::new(),
            budget: budget.max(64 << 20),
        });
        let threads = std::thread::available_parallelism().map_or(2, |n| (n.get() / 2).clamp(1, 4));
        let workers = (0..threads)
            .map(|i| {
                let s = shared.clone();
                std::thread::Builder::new()
                    .name(format!("splice-raw-{i}"))
                    .spawn(move || worker(&s))
                    .expect("RAW decode thread")
            })
            .collect();
        Ahead { shared, workers }
    }

    /// Queues files to read (those not cached or being read).
    fn prefetch(&self, paths: impl IntoIterator<Item = PathBuf>) {
        let mut p = self.shared.planes.lock().unwrap_or_else(|e| e.into_inner());
        for path in paths {
            if p.done.contains_key(&path) || p.in_flight.contains(&path) || p.queue.contains(&path) {
                continue;
            }
            p.queue.push_back(path);
        }
        // Keep only the nearest requests.
        while p.queue.len() > 32 {
            p.queue.pop_front();
        }
        self.shared.work.notify_all();
    }

    /// The decoded file, read now if nobody has it (waiting for a worker already reading it).
    fn get(&self, path: &Path, want: Stamp) -> Arc<std::result::Result<Decoded, String>> {
        let mut p = self.shared.planes.lock().unwrap_or_else(|e| e.into_inner());
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some((s, d)) = p.done.get(path)
                && *s == want
            {
                return d.clone();
            }
            if p.in_flight.contains(path) && Instant::now() < deadline {
                p = self
                    .shared
                    .ready
                    .wait_timeout(p, Duration::from_millis(50))
                    .map(|r| r.0)
                    .unwrap_or_else(|e| e.into_inner().0);
                continue;
            }
            break;
        }
        p.queue.retain(|q| q != path);
        p.in_flight.insert(path.to_path_buf());
        drop(p);
        let d = Arc::new(decode_file(path));
        let mut p = self.shared.planes.lock().unwrap_or_else(|e| e.into_inner());
        p.in_flight.remove(path);
        insert(&mut p, self.shared.budget, path.to_path_buf(), want, d.clone());
        self.shared.ready.notify_all();
        d
    }

    fn clear(&self) {
        let mut p = self.shared.planes.lock().unwrap_or_else(|e| e.into_inner());
        p.done.clear();
        p.order.clear();
        p.bytes = 0;
        p.queue.clear();
    }
}

fn insert(p: &mut Planes, budget: usize, path: PathBuf, s: Stamp, d: Arc<std::result::Result<Decoded, String>>) {
    let size = d.as_ref().as_ref().map_or(64, |d| d.plane.data.len() * 2);
    if let Some((_, old)) = p.done.remove(&path) {
        p.bytes -= old.as_ref().as_ref().map_or(64, |d| d.plane.data.len() * 2);
        p.order.retain(|q| *q != path);
    }
    p.bytes += size;
    p.order.push_back(path.clone());
    p.done.insert(path, (s, d));
    while p.bytes > budget && p.order.len() > 1 {
        if let Some(old) = p.order.pop_front()
            && let Some((_, d)) = p.done.remove(&old)
        {
            p.bytes -= d.as_ref().as_ref().map_or(64, |d| d.plane.data.len() * 2);
        }
    }
}

fn worker(s: &Shared) {
    loop {
        let path = {
            let mut p = s.planes.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if p.stop {
                    return;
                }
                if let Some(path) = p.queue.pop_front() {
                    p.in_flight.insert(path.clone());
                    break path;
                }
                p = s.work.wait(p).unwrap_or_else(|e| e.into_inner());
            }
        };
        let st = stamp(&path);
        let d = Arc::new(decode_file(&path));
        let mut p = s.planes.lock().unwrap_or_else(|e| e.into_inner());
        p.in_flight.remove(&path);
        insert(&mut p, s.budget, path, st, d);
        s.ready.notify_all();
    }
}

impl Drop for Ahead {
    fn drop(&mut self) {
        if let Ok(mut p) = self.shared.planes.lock() {
            p.stop = true;
        }
        self.shared.work.notify_all();
        for w in self.workers.drain(..) {
            let _ = w.join();
        }
    }
}

// -------------------------------------------------------------------------------------------
// Sources
// -------------------------------------------------------------------------------------------

pub(crate) enum Kind {
    /// Decoded here.
    Dng { seq: Sequence, stamps: Vec<Stamp> },
    /// A vendor program (or `dcraw_emu` for compressed DNG): its path, the frame files it
    /// develops one by one (compressed DNG), what `art-cmd` reads, the picture size.
    Vendor { exe: PathBuf, frame_paths: Option<Vec<PathBuf>>, art_input: Option<String>, size: Option<(u32, u32)> },
    /// Apple ProRes RAW through FFmpeg's `prores_raw` decoder (Bayer pictures developed here).
    Bayer,
    /// Blackmagic RAW through Splice's own bridge program and the installed library.
    Bridge(bridge::Clip),
    /// No decoder installed: the reference's message.
    Missing(String),
    /// The bridge is there and cannot read this clip: why.
    Unreadable(String),
}

pub(crate) struct Source {
    pub format: RawFormat,
    pub kind: Kind,
    pub rate: FrameRate,
    pub frames: u64,
    pub still: bool,
    /// The fingerprint of what is decoded (every member of a sequence).
    pub identity: u64,
    /// The first frame's size (a DNG sequence's frames must all have it).
    pub size: Option<(u32, u32)>,
    /// The files a frame reads, by frame (one entry for a single-file clip) and their stamps
    /// when opened: a frame whose file changed reopens the source, with a new identity.
    watch: Vec<PathBuf>,
    watch_stamps: Vec<Stamp>,
    dir_stamp: Stamp,
    /// Looked at again after this (a decoder may be installed, a library put right, meanwhile).
    again: Option<Instant>,
    /// `vendor::times_saved` when it was opened: with another decoder it is opened again.
    saved: u64,
}

/// How long the monitor shows a missing or failing decoder before it looks again.
const LOOK_AGAIN: Duration = Duration::from_secs(5);

/// The RAW side of an engine.
pub(crate) struct RawState {
    sources: HashMap<PathBuf, Source>,
    detected: HashMap<PathBuf, (Stamp, Option<RawFormat>)>,
    ahead: Option<Ahead>,
    budget: usize,
    pub(crate) debayer: Option<splice_render::Debayer>,
    /// Frames a vendor program decoded, by (file, source identity, settings, quality, frame).
    vendor_frames: HashMap<VendorKey, Arc<VideoFrame>>,
    vendor_order: VecDeque<VendorKey>,
    /// ProRes RAW pictures, by (file, frame).
    bayer_frames: HashMap<(PathBuf, u64, u64), Arc<splice_media::bayer::BayerFrame>>,
    bayer_order: VecDeque<(PathBuf, u64, u64)>,
    pub(crate) cancel: Option<Arc<AtomicBool>>,
    /// For a monitor: the settings it is developing with are no longer those wanted
    /// ([`crate::Engine::set_outdated`]).
    pub(crate) outdated: Option<Arc<AtomicBool>>,
    /// The vendor program's last picture: its file, its settings and its number.
    last_vendor: Option<(PathBuf, u64, u64)>,
    /// The bridge's clips: the frame shown last and the step to it, for the frames wanted next.
    steps: HashMap<PathBuf, (u64, i64)>,
    /// Settings the library did not take, by picture source.
    pub(crate) refused: HashMap<SourceId, Vec<&'static str>>,
    /// The frames the camera dropped, as far as the library has said so, by the clip's identity.
    dropped: HashMap<u64, BTreeSet<u64>>,
    /// The bridge's clips whose file is changing: see [`RawState::refresh_if_changed`].
    changing: HashMap<PathBuf, Changing>,
    /// Clips being opened ahead of their first frame.
    warmed: HashSet<PathBuf>,
    /// Pictures the bridge failed to give: a nest drawn with one is not kept.
    pub(crate) failures: u64,
}

/// A clip's file that has changed, maybe not for the last time (it is being copied).
struct Changing {
    /// When it was opened again because of that.
    opened: VecDeque<Instant>,
    /// What it was when looked at last, and since when.
    stamps: Vec<Stamp>,
    since: Instant,
}

/// A clip that changed is opened again at once on the monitor, but no more often than this in
/// `CHANGES_IN`: then only once its file has been left alone for `STILL`.
const CHANGES: usize = 3;
const CHANGES_IN: Duration = Duration::from_secs(5);
const STILL: Duration = Duration::from_secs(1);

const VENDOR_FRAMES: usize = 48;

type VendorKey = (PathBuf, u64, u64, u32, u64);

impl RawState {
    pub fn new(budget: usize) -> RawState {
        RawState {
            sources: HashMap::new(),
            detected: HashMap::new(),
            ahead: None,
            budget,
            debayer: None,
            vendor_frames: HashMap::new(),
            vendor_order: VecDeque::new(),
            bayer_frames: HashMap::new(),
            bayer_order: VecDeque::new(),
            cancel: None,
            outdated: None,
            last_vendor: None,
            steps: HashMap::new(),
            refused: HashMap::new(),
            dropped: HashMap::new(),
            changing: HashMap::new(),
            warmed: HashSet::new(),
            failures: 0,
        }
    }

    pub fn release(&mut self) {
        self.sources.clear();
        self.detected.clear();
        self.steps.clear();
        self.refused.clear();
        self.dropped.clear();
        self.changing.clear();
        self.warmed.clear();
        self.vendor_frames.clear();
        self.vendor_order.clear();
        self.bayer_frames.clear();
        self.bayer_order.clear();
        if let Some(a) = &self.ahead {
            a.clear();
        }
    }

    fn ahead(&mut self) -> &Ahead {
        let budget = self.budget;
        self.ahead.get_or_insert_with(|| Ahead::new(budget))
    }

    /// The RAW format of a media item's file, or `None` for ordinary media (the reference's
    /// `_is_raw_media_item`: `raw: true`, a RAW extension, or a RAW QuickTime codec).
    pub fn format(&mut self, media: &Media, path: &Path) -> Option<RawFormat> {
        let st = stamp(path);
        if let Some((s, f)) = self.detected.get(path)
            && *s == st
        {
            return *f;
        }
        let from_record = media.extra.get("rawFormat").and_then(|v| v.as_str()).and_then(RawFormat::from_id);
        let f = vendor::detect(path).or(if media.raw == Some(true) { from_record } else { None }).or_else(|| {
            // `raw: true` without a format the extension or container shows.
            (media.raw == Some(true))
                .then_some(RawFormat::Cinemadng)
                .filter(|_| path.extension().is_some_and(|e| e.eq_ignore_ascii_case("dng")))
        });
        self.detected.insert(path.to_path_buf(), (st, f));
        f
    }

    /// The open source for a file, reopened when its folder or (for `member`) a frame changed.
    pub fn open(&mut self, media: &Media, path: &Path, format: RawFormat) -> Result<&Source> {
        let dir = path.parent().map(stamp).unwrap_or(None);
        // A folder whose stamp cannot be read counts as changed, never as unchanged.
        let stale = match self.sources.get(path) {
            None => true,
            Some(s) => {
                // (A clip that could not be opened is tried again at its time: files being copied into
                // its folder change that all the time.)
                let folder = dir.is_none() || s.dir_stamp != dir;
                folder && !matches!(s.kind, Kind::Unreadable(_))
                    || s.again.is_some_and(|t| Instant::now() > t)
                    || s.saved != vendor::times_saved()
            }
        };
        if stale {
            let s = open_source(media, path, format, dir, self.cancel.as_deref())?;
            self.sources.insert(path.to_path_buf(), s);
        }
        Ok(self.sources.get(path).expect("opened"))
    }

    /// Reopens a source whose frame `n` changed on disk; true when it did.
    ///
    /// Opening a clip of the bridge's starts a process, and a file that is being copied changes with
    /// every picture: the monitor (not an export) goes on with the clip as it was opened until the
    /// file is left alone ([`RawState::still_changing`] says so).
    pub fn refresh_if_changed(&mut self, media: &Media, path: &Path, n: u64, export: bool) -> Result<bool> {
        let Some(src) = self.sources.get(path) else { return Ok(false) };
        if src.watch.is_empty() {
            return Ok(false);
        }
        if let Kind::Bridge(_) | Kind::Unreadable(_) = src.kind {
            // The clip, and its settings file (which may not be there).
            let now: Vec<Stamp> = src.watch.iter().map(|f| stamp(f)).collect();
            if now == src.watch_stamps && now[0].is_some() {
                self.changing.retain(|p, c| p != path || c.opened.back().is_some_and(|t| t.elapsed() < CHANGES_IN));
                return Ok(false);
            }
            let fresh = || Changing { opened: VecDeque::new(), stamps: Vec::new(), since: Instant::now() };
            let c = self.changing.entry(path.to_path_buf()).or_insert_with(fresh);
            c.opened.retain(|t| t.elapsed() < CHANGES_IN);
            if c.stamps != now {
                (c.stamps, c.since) = (now, Instant::now());
            }
            // (Its settings file is small, and written in one go.)
            if c.stamps[0] != src.watch_stamps[0] {
                if !export && c.opened.len() >= CHANGES && c.since.elapsed() < STILL {
                    return Ok(false);
                }
                c.opened.push_back(Instant::now());
            }
        } else {
            let i = (n as usize).min(src.watch.len() - 1);
            // An unreadable stamp (then or now) counts as changed, never as unchanged.
            let now = stamp(&src.watch[i]);
            if now.is_some() && now == src.watch_stamps[i] {
                return Ok(false);
            }
        }
        let (format, dir) = (src.format, src.dir_stamp);
        let s = open_source(media, path, format, dir, self.cancel.as_deref())?;
        self.sources.insert(path.to_path_buf(), s);
        Ok(true)
    }

    pub fn source(&self, path: &Path) -> Option<&Source> {
        self.sources.get(path)
    }

    /// Whether an open clip's pictures cannot be had here.
    pub fn unreadable(&self, path: &Path) -> bool {
        self.sources.get(path).is_some_and(|s| matches!(s.kind, Kind::Missing(_) | Kind::Unreadable(_)))
    }

    /// Whether a clip's file is changing all the time, and the pictures are of what it was.
    pub fn still_changing(&self, path: &Path) -> bool {
        let of = |s: &Source| self.changing.get(path).is_some_and(|c| c.stamps != s.watch_stamps);
        self.sources.get(path).is_some_and(of)
    }

    /// The frame shown for frame `n` of a clip some frames of which the camera dropped: itself, else
    /// the nearest before it, else the nearest after it. `None`: all of them are gone.
    pub fn stand_in(&self, path: &Path, n: u64) -> Option<u64> {
        let src = self.sources.get(path)?;
        let Some(gone) = self.dropped.get(&src.identity) else { return Some(n) };
        (0..=n).rev().chain(n + 1..src.frames).find(|k| !gone.contains(k))
    }

    pub fn note_dropped(&mut self, path: &Path, n: u64) {
        let Some(id) = self.sources.get(path).map(|s| s.identity) else { return };
        if self.dropped.len() > 256 {
            self.dropped.clear();
        }
        self.dropped.entry(id).or_default().insert(n);
    }

    /// Frame `n`'s plane (waiting for the decode-ahead when it is already reading it), and the
    /// next frames queued.
    pub fn plane(&mut self, path: &Path, n: u64, ahead: &[u64]) -> Result<Arc<std::result::Result<Decoded, String>>> {
        let (file, want, next) = {
            let src = self.sources.get(path).ok_or_else(|| EngineError::Plan("RAW source is not open".into()))?;
            let Kind::Dng { seq, stamps } = &src.kind else {
                return Err(EngineError::Plan("not a CinemaDNG source".into()));
            };
            let i = (n as usize).min(seq.frames.len() - 1);
            let next: Vec<PathBuf> = ahead
                .iter()
                .filter(|&&k| (k as usize) < seq.frames.len())
                .map(|&k| seq.frames[k as usize].clone())
                .filter(|p| *p != seq.frames[i])
                .collect();
            (seq.frames[i].clone(), stamps[i], next)
        };
        let a = self.ahead();
        a.prefetch(next);
        Ok(a.get(&file, want))
    }

    /// Queues frames of a DNG source for decode-ahead (playback).
    pub fn prefetch(&mut self, path: &Path, frames: &[u64]) {
        let files: Vec<PathBuf> = match self.sources.get(path).map(|s| &s.kind) {
            Some(Kind::Dng { seq, .. }) => frames
                .iter()
                .filter(|&&k| (k as usize) < seq.frames.len())
                .map(|&k| seq.frames[k as usize].clone())
                .collect(),
            _ => return,
        };
        self.ahead().prefetch(files);
    }

    /// Frame `n` of a ProRes RAW source, decoding a window of pictures when needed.
    pub fn bayer_frame(&mut self, path: &Path, n: u64, chunk: u64) -> Result<Arc<splice_media::bayer::BayerFrame>> {
        let identity = self.sources.get(path).map_or(0, |s| s.identity);
        if let Some(f) = self.bayer_frames.get(&(path.to_path_buf(), identity, n)) {
            return Ok(f.clone());
        }
        let name = path.display().to_string();
        let frames =
            splice_media::bayer::decode(path, n, chunk.max(1)).map_err(|e| EngineError::Media(name.clone(), e))?;
        let mut wanted = None;
        for f in frames {
            let k = (path.to_path_buf(), identity, f.frame_number);
            let f = Arc::new(f);
            if f.frame_number == n {
                wanted = Some(f.clone());
            }
            self.bayer_frames.insert(k.clone(), f);
            self.bayer_order.push_back(k);
        }
        while self.bayer_order.len() > 2 * chunk.max(1) as usize {
            if let Some(old) = self.bayer_order.pop_front() {
                self.bayer_frames.remove(&old);
            }
        }
        wanted.ok_or_else(|| EngineError::Plan(format!("{name}: FFmpeg did not deliver ProRes RAW frame {n}")))
    }

    /// The whole size of a clip the bridge has open.
    pub fn bridge_size(&self, path: &Path) -> Option<(u32, u32)> {
        self.sources.get(path).filter(|s| matches!(s.kind, Kind::Bridge(_)))?.size
    }

    /// Frame `n` of a clip the bridge has open, at a fraction of its size; the frames after `at` (the
    /// one it is shown for; the way the clip has been going) are developed meanwhile, but for those
    /// the caller has. `None`: the camera dropped it.
    #[allow(clippy::too_many_arguments)]
    pub fn bridge_frame(
        &mut self,
        path: &Path,
        settings: &RawSettings,
        scale: u32,
        n: u64,
        at: u64,
        export: bool,
        have: impl Fn(u64) -> bool,
    ) -> Result<Option<bridge::Picture>> {
        let src = self.sources.get(path).ok_or_else(|| EngineError::Plan("RAW source is not open".into()))?;
        let Kind::Bridge(clip) = &src.kind else {
            return Err(EngineError::Plan("not a source of the bridge".into()));
        };
        // The frame on the monitor again, in another look (a setting is being dragged): no more than it.
        let again = !export && self.steps.get(path).is_some_and(|(last, _)| *last == at);
        let mut ahead = if again { Vec::new() } else { ahead_of(&mut self.steps, path, at, src.frames) };
        let gone = self.dropped.get(&src.identity);
        ahead.retain(|&k| !have(k) && !gone.is_some_and(|g| g.contains(&k)));
        let shot = bridge::Shot { index: n, scale, look: Look::from(settings) };
        let cancel = self.cancel.clone().unwrap_or_default();
        bridge::pool().frame(clip, &shot, &ahead, export, &cancel).map(Some).or_else(|e| {
            match e {
                splice_raw::Error::Cancelled => return Err(EngineError::Cancelled),
                splice_raw::Error::Dropped(_) => {
                    self.note_dropped(path, n);
                    return Ok(None);
                }
                _ => {}
            }
            // What is wrong may be put right while Splice runs.
            if let Some(s) = self.sources.get_mut(path) {
                s.again = Some(Instant::now() + LOOK_AGAIN);
            }
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            Err(EngineError::Plan(format!("{name}: {e}")))
        })
    }

    /// The clip's picture is there without asking for it: the next ones are asked for all the same.
    pub fn bridge_ahead(
        &mut self,
        path: &Path,
        settings: &RawSettings,
        scale: u32,
        n: u64,
        have: impl Fn(u64) -> bool,
    ) {
        let Some(src) = self.sources.get(path) else { return };
        let Kind::Bridge(clip) = &src.kind else { return };
        if self.steps.get(path).is_some_and(|(last, _)| *last == n) {
            // Standing still: nothing more is wanted, and the process may end.
            return;
        }
        let mut ahead = ahead_of(&mut self.steps, path, n, src.frames);
        let gone = self.dropped.get(&src.identity);
        ahead.retain(|&k| !have(k) && !gone.is_some_and(|g| g.contains(&k)));
        if let Some((&index, rest)) = ahead.split_first() {
            let shot = bridge::Shot { index, scale, look: Look::from(settings) };
            let cancel = self.cancel.clone().unwrap_or_default();
            bridge::pool().prefetch(clip, &shot, rest, &cancel);
        }
    }

    /// Opens a clip of the bridge's that is about to be shown, on another thread.
    pub fn warm(&mut self, path: &Path, format: RawFormat) -> bool {
        if format != RawFormat::Braw || self.sources.contains_key(path) {
            return false;
        }
        if self.warmed.insert(path.to_path_buf()) {
            let (path, over) = (path.to_path_buf(), bridge::pool().until_ended());
            let _ = std::thread::Builder::new().name("splice-raw-open".into()).spawn(move || {
                if let Some(b) = vendor::resolve("braw").bridge() {
                    let _ = bridge::pool().info(&bridge::Clip::of(b, &path), &over);
                }
            });
        }
        true
    }

    /// Frame `n` of a vendor source, decoding a window of frames from it when needed.
    #[allow(clippy::too_many_arguments)]
    pub fn vendor_frame(
        &mut self,
        path: &Path,
        settings: &RawSettings,
        quality: Quality,
        n: u64,
        chunk: u64,
    ) -> Result<Arc<VideoFrame>> {
        let src = self.sources.get(path).ok_or_else(|| EngineError::Plan("RAW source is not open".into()))?;
        let identity = src.identity;
        let key = (path.to_path_buf(), identity, settings.key(), quality.scale(), n);
        if let Some(f) = self.vendor_frames.get(&key) {
            return Ok(f.clone());
        }
        let Kind::Vendor { exe, frame_paths, art_input, size } = &src.kind else {
            return Err(EngineError::Plan("not a vendor RAW source".into()));
        };
        // The same frame with other settings (one is being dragged): that frame alone, at once.
        let now = (path.to_path_buf(), settings.key(), n);
        let again = self.last_vendor.replace(now.clone()).is_some_and(|l| (&l.0, l.2) == (&now.0, n) && l.1 != now.1);
        let chunk = if again { 1 } else { chunk };
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let (w, h) = size.ok_or_else(|| {
            EngineError::Plan(format!("{name}: the picture size is unknown, so the decoder output cannot be read"))
        })?;
        let scale = quality.scale();
        let (ow, oh) = if scale > 1 { (((w / scale) & !1).max(2), ((h / scale) & !1).max(2)) } else { (w, h) };
        let (start, count) = if src.still {
            (0, 1)
        } else {
            (n.min(src.frames - 1), chunk.min(src.frames - n.min(src.frames - 1)).max(1))
        };
        let window: Option<Vec<PathBuf>> =
            frame_paths.as_ref().map(|f| f.iter().skip(start as usize).take(count as usize).cloned().collect());
        let job = vendor::Job {
            exe: exe.clone(),
            source: std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf()),
            art_input: art_input.clone(),
            settings: settings.clone(),
            quality,
            start,
            count,
            width: ow,
            height: oh,
        };
        // Each decode gets its own new folder under this one (`vendor::staging_dir`).
        let staging = std::env::temp_dir().join("splice-raw");
        let cancel: Vec<_> = [&self.cancel, &self.outdated].into_iter().flatten().cloned().collect();
        let still = src.still;
        let total = src.frames;
        let limits = vendor::Limits::default();
        let frames =
            vendor::decode(&job, &staging, total, still, window.as_deref(), &cancel, &limits).map_err(|e| match e {
                splice_raw::Error::Cancelled => EngineError::Cancelled,
                e => EngineError::Plan(e.to_string()),
            })?;
        let mut wanted = None;
        for (i, f) in frames.into_iter().enumerate() {
            let k = (path.to_path_buf(), identity, settings.key(), scale, start + i as u64);
            let frame = Arc::new(rgb_frame(f.width, f.height, &f.rgb));
            if start + i as u64 == n || still {
                wanted = Some(frame.clone());
            }
            self.vendor_frames.insert(k.clone(), frame);
            self.vendor_order.push_back(k);
        }
        while self.vendor_order.len() > VENDOR_FRAMES {
            if let Some(old) = self.vendor_order.pop_front() {
                self.vendor_frames.remove(&old);
            }
        }
        wanted.ok_or_else(|| EngineError::Plan(format!("{name}: the decoder did not deliver frame {n}")))
    }
}

/// How many frames beyond the one shown are asked for.
const AHEAD: i64 = 6;

/// The frames after `n` in the direction and speed the clip has been shown at.
fn ahead_of(steps: &mut HashMap<PathBuf, (u64, i64)>, path: &Path, n: u64, frames: u64) -> Vec<u64> {
    let step = match steps.get(path) {
        // A jump says nothing about where it goes on: forwards, most likely.
        Some(&(last, step)) => match n as i64 - last as i64 {
            0 => step,
            d if d.abs() <= 16 => d,
            _ => 1,
        },
        None => 1,
    };
    if steps.len() > 256 {
        steps.clear();
    }
    steps.insert(path.to_path_buf(), (n, step));
    (1..=AHEAD).map(|k| n as i64 + k * step).filter(|&k| k >= 0 && (k as u64) < frames).map(|k| k as u64).collect()
}

/// The bridge's picture as a frame.
pub(crate) fn bridge_video(p: bridge::Picture, color: splice_media::ColorInfo) -> VideoFrame {
    let layout = splice_media::frame::layout_of(splice_media::Pixel::RGBA64LE).expect("RGBA64 layout");
    // (`bridge_done` takes it out again.)
    let plane = MediaPlane { data: p.rgba, width: p.width, height: p.height, row_bytes: p.width as usize * 8 };
    VideoFrame::from_planes(p.width, p.height, layout, vec![plane], color)
}

/// The frame is on the graphics processor: its memory is for the next one.
pub(crate) fn bridge_done(f: VideoFrame) {
    f.into_planes().into_iter().flatten().for_each(|p| bridge::Picture::done(p.data));
}

/// 16-bit RGB as an opaque RGBA64 frame tagged as a developed RAW picture.
pub(crate) fn rgb_frame(w: u32, h: u32, rgb: &[u16]) -> VideoFrame {
    let layout = splice_media::frame::layout_of(splice_media::Pixel::RGBA64LE).expect("RGBA64 layout");
    let mut data = Vec::with_capacity(w as usize * h as usize * 8);
    for px in rgb.as_chunks::<3>().0.iter().take(w as usize * h as usize) {
        for v in [px[0], px[1], px[2], 65535] {
            data.extend_from_slice(&v.to_le_bytes());
        }
    }
    VideoFrame::from_planes(
        w,
        h,
        layout,
        vec![MediaPlane { data, width: w, height: h, row_bytes: w as usize * 8 }],
        splice_render::debayer::developed_color(),
    )
}

pub(crate) fn media_rate(media: &Media) -> Option<FrameRate> {
    if let Some(r) = media.extra.get("rate").and_then(|v| v.as_str())
        && let Ok(fr) = r.parse::<FrameRate>()
    {
        return Some(fr);
    }
    media.fps.and_then(FrameRate::from_fps)
}

pub(crate) fn media_size(media: &Media) -> Option<(u32, u32)> {
    let w = media.extra.get("width").and_then(|v| v.as_u64())?;
    let h = media.extra.get("height").and_then(|v| v.as_u64())?;
    ((2..=16384).contains(&w) && (2..=16384).contains(&h)).then_some((w as u32, h as u32))
}

pub(crate) fn open_source(
    media: &Media,
    path: &Path,
    format: RawFormat,
    dir_stamp: Stamp,
    cancel: Option<&AtomicBool>,
) -> Result<Source> {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let raw_err = |e: splice_raw::Error| EngineError::Plan(e.to_string());
    let default_rate = FrameRate::whole(24).expect("24");
    if format == RawFormat::Cinemadng {
        let seq = Sequence::detect(path).map_err(raw_err)?;
        let (_, meta) = dng::read(seq.first_frame()).map_err(raw_err)?;
        let rate = meta
            .fps
            .and_then(|(n, d)| FrameRate::new(u32::try_from(n).ok()?, u32::try_from(d).ok()?))
            .or_else(|| media_rate(media))
            .unwrap_or(default_rate);
        let identity = seq.fingerprint().ok_or_else(|| EngineError::Plan(format!("Cannot read {name}")))?;
        let still = !seq.is_sequence;
        let frames = seq.frames.len() as u64;
        let watch = seq.frames.clone();
        let watch_stamps: Vec<Stamp> = watch.iter().map(|f| stamp(f)).collect();
        let kind = if meta.builtin_decodable {
            Kind::Dng { seq, stamps: watch_stamps.clone() }
        } else {
            let r = vendor::resolve("libraw");
            match r.path {
                Some(exe) if r.available => Kind::Vendor {
                    exe,
                    frame_paths: seq.is_sequence.then(|| seq.frames.clone()),
                    art_input: None,
                    size: Some((meta.width, meta.height)),
                },
                _ => Kind::Missing(vendor::missing_decoder_message_for("Camera RAW", "libraw", &name)),
            }
        };
        let size = Some((meta.width, meta.height));
        return Ok(Source {
            format,
            kind,
            rate,
            frames,
            still,
            identity,
            size,
            watch,
            watch_stamps,
            dir_stamp,
            again: None,
            saved: vendor::times_saved(),
        });
    }
    let mut missing = None;
    if format == RawFormat::Braw {
        let r = vendor::resolve("braw");
        if let Some(b) = r.bridge() {
            return bridge_source(media, path, format, dir_stamp, b, cancel);
        }
        if !r.available {
            missing = Some(vendor::missing_message(&r, format, &name));
        }
    }
    // Vendor formats: the container's facts come from the media record the reference's ingest
    // wrote (and the ARRIRAW header).
    let probe = splice_raw::probe::probe(path, Some(format)).ok();
    let rate = media_rate(media)
        .or_else(|| probe.as_ref().and_then(|p| p.rate.as_deref()).and_then(|r| r.parse().ok()))
        .unwrap_or(default_rate);
    let still = media.still == Some(true) || probe.as_ref().is_some_and(|p| p.still && format != RawFormat::Arriraw);
    let frames = media
        .extra
        .get("frameCount")
        .and_then(|v| v.as_u64())
        .or_else(|| probe.as_ref().and_then(|p| p.frame_count))
        .unwrap_or_else(|| rate.frame_round(media.duration).max(1) as u64)
        .max(1);
    let size = media_size(media).or_else(|| Some((probe.as_ref()?.width?, probe.as_ref()?.height?)));
    // The real path and the file's own identity (not just its name, size and time: two cards'
    // `A001C002.R3D` are two sources). An `.ari` sequence watches every frame.
    let watch = match path.extension().map(|e| e.to_string_lossy().to_lowercase()).as_deref() {
        Some("ari" | "arx") => Sequence::detect(path).map(|s| s.frames).unwrap_or_else(|_| vec![path.to_path_buf()]),
        _ => vec![path.to_path_buf()],
    };
    let watch_stamps: Vec<Stamp> = watch.iter().map(|f| stamp(f)).collect();
    let identity =
        watch.iter().fold(0u64, |h, f| h.rotate_left(7) ^ splice_raw::sequence::file_identity(f).unwrap_or(0));
    if format == RawFormat::ProresRaw {
        let info = splice_media::bayer::info(path).map_err(|e| EngineError::Media(name.clone(), e))?;
        let rate = media_rate(media)
            .or_else(|| FrameRate::new(u32::try_from(info.rate.0).ok()?, u32::try_from(info.rate.1).ok()?))
            .unwrap_or(default_rate);
        let frames = rate.frame_round(media.duration).max(1) as u64;
        let frames = if media.duration > Time::ZERO { frames } else { info.frames.max(1) };
        return Ok(Source {
            format,
            kind: Kind::Bayer,
            rate,
            frames,
            still: false,
            identity,
            size: Some((info.width, info.height)),
            watch,
            watch_stamps,
            dir_stamp,
            again: None,
            saved: vendor::times_saved(),
        });
    }
    let kind = if let Some(message) = missing {
        Kind::Missing(message)
    } else {
        let r = vendor::resolve(vendor::backend_for(format).id);
        match r.path {
            Some(exe) if r.available => {
                let art_input = (Tool::of(&exe) == Tool::ArtCmd).then(|| art_input(path, probe.as_ref())).flatten();
                Kind::Vendor { exe, frame_paths: None, art_input, size }
            }
            _ => Kind::Missing(vendor::missing_decoder_message(format, &name)),
        }
    };
    let again = matches!(kind, Kind::Missing(_)).then(|| Instant::now() + LOOK_AGAIN);
    Ok(Source {
        format,
        kind,
        rate,
        frames,
        still,
        identity,
        size: None,
        watch,
        watch_stamps,
        dir_stamp,
        again,
        saved: vendor::times_saved(),
    })
}

/// A clip the bridge reads. What the clip itself says of its size and length counts; its rate is the
/// media item's where that has one (footage may be read at another).
fn bridge_source(
    media: &Media,
    path: &Path,
    format: RawFormat,
    dir_stamp: Stamp,
    b: bridge::Bridge,
    cancel: Option<&AtomicBool>,
) -> Result<Source> {
    let watch = vec![path.to_path_buf(), bridge::settings_file(path)];
    let watch_stamps: Vec<Stamp> = watch.iter().map(|f| stamp(f)).collect();
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    std::hash::Hash::hash(&b, &mut hasher);
    let clip = bridge::Clip::of(b, path);
    // (Another library is another picture.)
    let identity = clip.identity ^ std::hash::Hasher::finish(&hasher);
    let never = AtomicBool::new(false);
    let (kind, rate, frames, size) = match bridge::pool().info(&clip, cancel.unwrap_or(&never)) {
        Ok((c, _)) => {
            let (n, d) = bridge::fraction(c.rate);
            let rate = media_rate(media).or_else(|| FrameRate::new(n, d));
            (Kind::Bridge(clip), rate, c.frames, Some((c.width, c.height)))
        }
        Err(splice_raw::Error::Cancelled) => return Err(EngineError::Cancelled),
        Err(e) => {
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let rate = media_rate(media);
            let frames = rate.map_or(1, |r| r.frame_round(media.duration).max(1) as u64);
            (Kind::Unreadable(format!("{name}: {e}")), rate, frames, None)
        }
    };
    let rate = rate.unwrap_or(FrameRate::whole(24).expect("24"));
    let again = matches!(kind, Kind::Unreadable(_)).then(|| Instant::now() + LOOK_AGAIN);
    Ok(Source {
        format,
        kind,
        rate,
        frames,
        still: false,
        identity,
        size,
        watch,
        watch_stamps,
        dir_stamp,
        again,
        saved: vendor::times_saved(),
    })
}

/// art-cmd reads a `.ari`/`.arx` sequence through a printf pattern.
fn art_input(path: &Path, probe: Option<&splice_raw::probe::Probe>) -> Option<String> {
    let name = path.file_name()?.to_string_lossy().into_owned();
    let ext = path.extension()?.to_string_lossy().to_lowercase();
    let is_seq = probe.is_some_and(|p| !p.still);
    if (ext == "ari" || ext == "arx") && is_seq {
        let (prefix, digits, _) = splice_raw::sequence::sequence_pattern(&name)?;
        let dir = std::fs::canonicalize(path.parent()?).ok()?;
        return Some(
            dir.join(format!("{prefix}%0{}d.{}", digits.len(), path.extension()?.to_string_lossy()))
                .display()
                .to_string(),
        );
    }
    None
}

/// The clip's settings for a media item (the media's recorded look under them), as the
/// reference's `normalize_raw_settings(clip.rawSettings, format, media.rawDefaults)`.
pub(crate) fn settings_for(
    clip: Option<&splice_model::schema::Clip>,
    media: &Media,
    format: RawFormat,
) -> std::result::Result<RawSettings, String> {
    settings_from(clip.and_then(|c| c.raw_settings.as_ref()), media, format)
}

pub(crate) fn settings_from(
    own: Option<&splice_model::schema::RawSettings>,
    media: &Media,
    format: RawFormat,
) -> std::result::Result<RawSettings, String> {
    let input: Option<RawSettingsInput> = own
        .map(|s| serde_json::to_value(s).and_then(serde_json::from_value).map_err(|e| format!("RAW settings: {e}")))
        .transpose()?;
    let defaults: Option<RawSettingsInput> =
        media.extra.get("rawDefaults").and_then(|v| serde_json::from_value(v.clone()).ok());
    RawSettings::normalize(input.as_ref(), format, defaults.as_ref()).map_err(|e| e.to_string())
}

/// The keys of the clip's own settings present (for the "can't apply" warning).
pub(crate) fn present_keys(clip: Option<&splice_model::schema::Clip>) -> Vec<&'static str> {
    let Some(s) = clip.and_then(|c| c.raw_settings.as_ref()) else { return Vec::new() };
    let mut out = Vec::new();
    if s.iso.is_some() {
        out.push("iso");
    }
    if s.exposure.is_some_and(|v| v != 0.0) {
        out.push("exposure");
    }
    if s.kelvin.is_some() {
        out.push("kelvin");
    }
    if s.tint.is_some_and(|v| v != 0.0) {
        out.push("tint");
    }
    if s.color_space.is_some() {
        out.push("colorSpace");
    }
    if s.gamma.is_some() {
        out.push("gamma");
    }
    if s.highlight_recovery == Some(true) {
        out.push("highlightRecovery");
    }
    if s.debayer.is_some() || s.debayer_quality.is_some() {
        out.push("debayer");
    }
    out
}

/// The develop parameters of a decoded frame.
pub(crate) fn develop(d: &Decoded, s: &RawSettings, step: u32, name: &str) -> Result<Develop> {
    Develop::new(&Sensor::from(&d.meta), s, step, name).map_err(|e| EngineError::Plan(e.to_string()))
}

/// The GPU-cache identity of a developed source frame.
pub(crate) fn source_id(identity: u64, s: &RawSettings, step: u32) -> SourceId {
    let mut h = identity ^ 0x5241_5721;
    for v in [s.key(), step as u64] {
        h = (h ^ v).wrapping_mul(0x0100_0000_01b3).rotate_left(29);
    }
    SourceId(h)
}

/// The frame of a source shown at source `time`.
pub(crate) fn frame_at(src: &Source, time: Time, pick: crate::plan::Pick) -> u64 {
    if src.still {
        return 0;
    }
    let n = match pick {
        crate::plan::Pick::First => 0,
        crate::plan::Pick::Before => src.rate.frame_floor(time - crate::plan::SAMPLE_TOLERANCE),
        _ => src.rate.frame_floor(time + crate::plan::SAMPLE_TOLERANCE),
    };
    (n.max(0) as u64).min(src.frames.saturating_sub(1))
}

/// The reference's monitor picture for a RAW clip it cannot decode: a dark slate in the
/// source's shape.
pub(crate) fn slate(media: &Media) -> VideoFrame {
    let (w, h) = media_size(media).unwrap_or((1920, 1080));
    let scale = (640.0 / w as f64).min(360.0 / h as f64).min(1.0);
    let (sw, sh) =
        (((w as f64 * scale).round() as u32 / 2 * 2).max(64), ((h as f64 * scale).round() as u32 / 2 * 2).max(64));
    let px = [0x1b * 257u16, 0x22 * 257, 0x1b * 257];
    let rgb: Vec<u16> = (0..sw * sh).flat_map(|_| px).collect();
    rgb_frame(sw, sh, &rgb)
}
