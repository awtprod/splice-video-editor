//! Thumbnails on picture clips and waveforms on sound clips, made off the interface thread and
//! kept in bounded caches.
//!
//! * The timeline asks for what it is about to draw ([`Strips::thumb`], [`Strips::wave`]); what
//!   is not cached yet is queued, newest first. The queue holds at most [`QUEUE_LIMIT`] jobs:
//!   requests the timeline has scrolled past fall off its end.
//! * Two worker threads decode: a thumbnail is one picture decoded at a source time (each worker
//!   keeps a few decoders open, so a filmstrip along one clip does not reopen its file); a
//!   waveform is the peak level of every 1/100 s of a file's sound (sound files and the sound of
//!   picture files, on the picture's clock).
//! * Results wake the interface once ([`egui::Context::request_repaint`]); nothing polls, so an
//!   idle timeline costs nothing.
//! * Memory is bounded: at most [`THUMB_LIMIT`] thumbnail textures and [`WAVE_BYTES`] of
//!   waveforms; the least recently drawn go first.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex};

use splice_media::{AudioDecoder, HwPreference, VideoDecoder, VideoOptions};
use splice_model::Time;

use crate::input_colour::Reading;
use crate::probe::Sampled;

mod raw;

pub use raw::RawOf;

/// Jobs waiting at most; older requests are dropped.
pub const QUEUE_LIMIT: usize = 96;
/// Thumbnail textures kept.
pub const THUMB_LIMIT: usize = 600;
/// Bytes of waveform kept (4 bytes per 1/100 s: about 45 hours of sound).
pub const WAVE_BYTES: usize = 64 << 20;
/// Thumbnail height in pixels (the width follows the picture's shape).
pub const THUMB_HEIGHT: u32 = 54;
/// Peaks per second in a waveform.
pub const PEAKS_PER_SECOND: u32 = crate::probe::PEAKS_PER_SECOND;

/// A waveform: peak level (0-1) per 1/100 s.
pub type Peaks = Arc<Vec<f32>>;

/// A thumbnail: a file at a source time (milliseconds, on the grid the timeline asked for), read
/// as its media item is.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ThumbKey {
    pub path: PathBuf,
    pub ms: i64,
    pub reading: Reading,
    /// The clip hides a part of its picture: so few squares of it that nothing can be made out.
    pub hidden: bool,
    /// Of a camera RAW clip.
    pub raw: Option<Arc<RawOf>>,
}

/// The `ms` of a [`ThumbKey`] that stands for the picture a file was probed with.
pub const PROBED: i64 = -1;

enum Job {
    Thumb(ThumbKey),
    /// A picture sampled already, to be shown as the key reads it.
    Probed(ThumbKey, Arc<Sampled>),
    Wave(PathBuf),
}

enum Done {
    Thumb(ThumbKey, Option<crate::probe::Thumb>),
    Wave(PathBuf, Option<Arc<Vec<f32>>>),
}

/// A result and the [`Forgotten`] generation its job began in; one that is not of the file any
/// more is not shown ([`u64::MAX`]: nothing a forgotten file can change).
type Sent = (Done, u64);

/// The most files [`Forgotten`] remembers; a worker that missed more drops every decoder.
const FORGOTTEN_KEPT: usize = 256;

/// Files that changed or were let go, for the workers that keep decoders open: each worker looks
/// at it before every job and drops the decoders that are out of date.
#[derive(Default)]
struct Forgotten {
    /// Counts the changes.
    generation: u64,
    /// The files, each with the generation it brought.
    files: VecDeque<(u64, PathBuf)>,
    /// The generation that let every file go (the project was closed), and the oldest one that
    /// [`Forgotten::files`] still tells of.
    all: u64,
    floor: u64,
}

/// What a worker is to drop.
enum Release {
    Nothing,
    Some(Vec<PathBuf>),
    All,
}

impl Forgotten {
    fn file(&mut self, path: &Path) {
        self.generation += 1;
        self.files.push_back((self.generation, path.to_path_buf()));
        while self.files.len() > FORGOTTEN_KEPT {
            if let Some((g, _)) = self.files.pop_front() {
                self.floor = g;
            }
        }
    }

    fn everything(&mut self) {
        self.generation += 1;
        self.all = self.generation;
        self.files.clear();
        self.floor = self.generation;
    }

    /// What a worker that has seen generation `seen` is to drop, and the generation it has seen then.
    fn since(&self, seen: u64) -> (u64, Release) {
        let what = if seen >= self.generation {
            Release::Nothing
        } else if seen < self.all.max(self.floor) {
            Release::All
        } else {
            Release::Some(self.files.iter().filter(|(g, _)| *g > seen).map(|(_, p)| p.clone()).collect())
        };
        (self.generation, what)
    }

    /// Whether `path` was forgotten after a job began in generation `began`.
    fn after(&self, path: &Path, began: u64) -> bool {
        self.all > began || self.floor > began || self.files.iter().any(|(g, p)| *g > began && p == path)
    }
}

struct Queue {
    jobs: Mutex<(VecDeque<Job>, bool)>,
    /// RAW: what is being made, while somebody wants it. (Locked under `jobs`.)
    now: Mutex<Option<ThumbKey>>,
    ready: Condvar,
    forgotten: Mutex<Forgotten>,
    repaint: Mutex<Option<egui::Context>>,
    /// Its jobs wait (RAW: while something plays or is exported), and what is made is given up.
    held: AtomicBool,
    cancel: raw::Cancel,
}

impl Queue {
    fn new() -> Arc<Queue> {
        Arc::new(Queue {
            jobs: Mutex::new((VecDeque::new(), false)),
            now: Mutex::new(None),
            ready: Condvar::new(),
            forgotten: Mutex::new(Forgotten::default()),
            repaint: Mutex::new(None),
            held: AtomicBool::new(false),
            cancel: Default::default(),
        })
    }

    fn repaint(&self) {
        if let Ok(r) = self.repaint.lock()
            && let Some(ctx) = r.as_ref()
        {
            ctx.request_repaint();
        }
    }
}

/// The caches and their workers (see the module documentation).
pub struct Strips {
    queue: Arc<Queue>,
    /// Those of camera RAW clips, for a worker of their own ([`Strips::raw_with`] starts it).
    raw: Option<Arc<Queue>>,
    tx: Sender<Sent>,
    rx: Receiver<Sent>,
    /// Asked for and not back yet, and in which frame last.
    pending: HashMap<ThumbKey, u64>,
    /// Frames drawn.
    frame: u64,
    pending_waves: HashSet<PathBuf>,
    thumbs: HashMap<ThumbKey, (Option<egui::TextureHandle>, u64)>,
    waves: HashMap<PathBuf, (Option<Peaks>, u64)>,
    wave_bytes: usize,
    /// Use counter (least recently drawn goes first).
    tick: u64,
    /// Results taken in so far (tests).
    pub results: u64,
}

impl Default for Strips {
    fn default() -> Strips {
        Strips::new(2)
    }
}

impl Drop for Strips {
    fn drop(&mut self) {
        for queue in std::iter::once(&self.queue).chain(&self.raw) {
            if let Ok(mut q) = queue.jobs.lock() {
                q.0.clear();
                q.1 = true;
            }
            queue.cancel.store(true, Ordering::Release);
            queue.ready.notify_all();
        }
    }
}

impl Strips {
    /// Caches with `workers` decoding threads.
    pub fn new(workers: usize) -> Strips {
        let queue = Queue::new();
        let (tx, rx) = channel();
        for i in 0..workers.max(1) {
            let (q, tx) = (queue.clone(), tx.clone());
            let _ = std::thread::Builder::new().name(format!("splice-strips-{i}")).spawn(move || work(q, tx));
        }
        Strips {
            queue,
            raw: None,
            tx,
            rx,
            pending: HashMap::new(),
            frame: 0,
            pending_waves: HashSet::new(),
            thumbs: HashMap::new(),
            waves: HashMap::new(),
            wave_bytes: 0,
            tick: 0,
            results: 0,
        }
    }

    /// Makes thumbnails of camera RAW clips too, kept in `dir`; `view` knows their files.
    pub fn raw_with(&mut self, view: Arc<crate::proxies::View>, dir: PathBuf) {
        let queue = Queue::new();
        let (q, tx) = (queue.clone(), self.tx.clone());
        let started =
            std::thread::Builder::new().name("splice-raw-strips".into()).spawn(move || raw::work(&q, &tx, &view, dir));
        self.raw = started.ok().map(|_| queue);
    }

    /// Those of RAW clips wait while `held` (something plays or is exported).
    pub fn hold(&self, held: bool) {
        let Some(q) = &self.raw else { return };
        if q.held.swap(held, Ordering::AcqRel) != held {
            q.cancel.store(held, Ordering::Release);
            // (Under the lock: the worker looks at `held` and then waits.)
            drop(q.jobs.lock());
            q.ready.notify_all();
        }
    }

    /// Asks again for the RAW pictures there were none of: a proxy or a decoder is here now.
    pub fn raw_again(&mut self) {
        self.thumbs.retain(|k, (t, _)| k.raw.is_none() || t.is_some());
    }

    /// Jobs waiting or running.
    pub fn pending(&self) -> usize {
        self.pending.len() + self.pending_waves.len()
    }

    /// Thumbnails and waveforms held.
    pub fn held(&self) -> (usize, usize) {
        (self.thumbs.len(), self.wave_bytes)
    }

    /// Queues a job, newest first. Jobs pushed off the end of a full queue are forgotten
    /// (their keys can be asked for again the next time they are drawn).
    fn push(&mut self, job: Job) {
        let raw = matches!(&job, Job::Thumb(k) if k.raw.is_some());
        let Some(queue) = (if raw { self.raw.as_ref() } else { Some(&self.queue) }) else { return };
        let dropped: Vec<Job> = {
            let Ok(mut q) = queue.jobs.lock() else { return };
            q.0.push_front(job);
            let keep = q.0.len().min(QUEUE_LIMIT);
            q.0.drain(keep..).collect()
        };
        queue.ready.notify_one();
        if raw {
            // (The next frame gives up what this one no longer asks for.)
            queue.repaint();
        }
        for j in dropped {
            match j {
                Job::Thumb(k) | Job::Probed(k, _) => {
                    self.pending.remove(&k);
                }
                Job::Wave(p) => {
                    self.pending_waves.remove(&p);
                }
            }
        }
    }

    /// Takes in finished work (call once per frame, before drawing); true when something new
    /// arrived.
    pub fn take(&mut self, ctx: &egui::Context) -> bool {
        for q in std::iter::once(&self.queue).chain(&self.raw) {
            if let Ok(mut r) = q.repaint.lock()
                && r.is_none()
            {
                *r = Some(ctx.clone());
            }
        }
        self.give_up();
        let mut any = false;
        let queue = self.queue.clone();
        while let Ok((done, began)) = self.rx.try_recv() {
            any = true;
            self.results += 1;
            self.tick += 1;
            // What was decoded from a file that was forgotten meanwhile is not shown: asked again.
            let old = |path: &Path| queue.forgotten.lock().is_ok_and(|f| f.after(path, began));
            match done {
                Done::Thumb(key, _) if old(&key.path) => {
                    self.pending.remove(&key);
                }
                Done::Wave(path, _) if old(&path) => {
                    self.pending_waves.remove(&path);
                }
                Done::Thumb(key, thumb) => {
                    self.pending.remove(&key);
                    let tex = thumb.map(|t| {
                        let img =
                            egui::ColorImage::from_rgba_unmultiplied([t.width as usize, t.height as usize], &t.rgba);
                        ctx.load_texture(
                            format!("strip-{}-{}", key.path.display(), key.ms),
                            img,
                            egui::TextureOptions::LINEAR,
                        )
                    });
                    self.thumbs.insert(key, (tex, self.tick));
                }
                Done::Wave(path, peaks) => {
                    self.pending_waves.remove(&path);
                    self.wave_bytes += peaks.as_ref().map_or(0, |p| p.len() * 4);
                    self.waves.insert(path, (peaks, self.tick));
                }
            }
        }
        if any {
            self.evict();
        }
        any
    }

    /// Gives up the RAW pictures the last frame did not draw: of settings changed since, or scrolled
    /// past. Each may be a run of a maker's program.
    fn give_up(&mut self) {
        self.frame += 1;
        self.give_up_asked_before(self.frame - 1);
    }

    /// The project was closed: no RAW picture of it is made any more.
    pub fn closed(&mut self) {
        self.give_up_asked_before(u64::MAX);
        self.let_go(None);
    }

    /// Tells the workers that `path` (`None`: every file) is not to be read from open decoders
    /// any more: each drops them before its next picture.
    fn let_go(&self, path: Option<&Path>) {
        if let Ok(mut f) = self.queue.forgotten.lock() {
            match path {
                Some(p) => f.file(p),
                None => f.everything(),
            }
        }
        // (Idle workers wake and let go.)
        drop(self.queue.jobs.lock());
        self.queue.ready.notify_all();
    }

    fn give_up_asked_before(&mut self, frame: u64) {
        let Some(q) = &self.raw else { return };
        let gone = |k: &ThumbKey, asked: u64| k.raw.is_some() && asked < frame;
        if !self.pending.iter().any(|(k, f)| gone(k, *f)) {
            return;
        }
        let (Ok(mut jobs), Ok(mut now)) = (q.jobs.lock(), q.now.lock()) else { return };
        self.pending.retain(|k, f| !gone(k, *f));
        jobs.0.retain(|j| !matches!(j, Job::Thumb(k) if !self.pending.contains_key(k)));
        if now.as_ref().is_some_and(|k| !self.pending.contains_key(k)) {
            *now = None;
            q.cancel.store(true, Ordering::Release);
        }
    }

    fn evict(&mut self) {
        while self.thumbs.len() > THUMB_LIMIT {
            let Some(oldest) = self.thumbs.iter().min_by_key(|(_, (_, t))| *t).map(|(k, _)| k.clone()) else { break };
            self.thumbs.remove(&oldest);
        }
        while self.wave_bytes > WAVE_BYTES {
            let Some(oldest) = self.waves.iter().min_by_key(|(_, (_, t))| *t).map(|(k, _)| k.clone()) else { break };
            if let Some((Some(p), _)) = self.waves.remove(&oldest) {
                self.wave_bytes -= p.len() * 4;
            }
        }
    }

    /// The key of the thumbnail of `path` at source time `at`: on a grid of `step` (so nearby
    /// times share one), or exactly `at` when `step` is `None`.
    pub fn key(path: &Path, reading: &Reading, at: Time, step: Option<Time>, hidden: bool) -> ThumbKey {
        let at_ms = (at.as_secs_f64() * 1000.0).round().max(0.0) as i64;
        let ms = match step {
            Some(step) => {
                let step_ms = (step.as_secs_f64() * 1000.0).round().max(1.0) as i64;
                (at_ms / step_ms) * step_ms
            }
            None => at_ms,
        };
        ThumbKey { path: path.to_path_buf(), ms, reading: reading.clone(), hidden, raw: None }
    }

    /// Every thumbnail asked for (made or waiting), for tests.
    pub fn keys(&self) -> Vec<ThumbKey> {
        self.thumbs.keys().chain(self.pending.keys()).cloned().collect()
    }

    /// The thumbnail of `path` at source time `at` (on a grid of `step`, see
    /// [`Strips::key`]); asks for it if it is not made yet (`None` until it is, or when the
    /// file has no picture there).
    pub fn thumb(
        &mut self,
        path: &Path,
        reading: &Reading,
        at: Time,
        step: Option<Time>,
        hidden: bool,
    ) -> Option<egui::TextureHandle> {
        self.made(Strips::key(path, reading, at, step, hidden))
    }

    /// [`Strips::thumb`] of a camera RAW clip, whose pictures take longer: the grid is of whole
    /// steps that are twice one another, so that zooming asks for few new ones.
    pub fn raw_thumb(
        &mut self,
        of: &Arc<RawOf>,
        path: &Path,
        reading: &Reading,
        at: Time,
        step: Option<Time>,
        hidden: bool,
    ) -> Option<egui::TextureHandle> {
        self.raw.as_ref()?;
        let step = step.map(|s| {
            let mut whole = 250;
            while whole < 1 << 24 && f64::from(whole) < s.as_secs_f64() * 1000.0 {
                whole *= 2;
            }
            Time::from_ratio_round(whole.into(), 1000).unwrap_or(s)
        });
        self.made(ThumbKey { raw: Some(of.clone()), ..Strips::key(path, reading, at, step, hidden) })
    }

    fn made(&mut self, key: ThumbKey) -> Option<egui::TextureHandle> {
        self.tick += 1;
        if let Some((tex, used)) = self.thumbs.get_mut(&key) {
            *used = self.tick;
            return tex.clone();
        }
        if self.pending.insert(key.clone(), self.frame).is_none() {
            self.push(Job::Thumb(key));
        }
        None
    }

    /// The picture `path` was probed with (the bins' thumbnail) as `reading` shows it; made off
    /// the interface thread like the others (`None` until it is).
    pub fn probed(&mut self, path: &Path, reading: &Reading, picture: &Arc<Sampled>) -> Option<egui::TextureHandle> {
        let key = ThumbKey { path: path.to_path_buf(), ms: PROBED, reading: reading.clone(), hidden: false, raw: None };
        self.tick += 1;
        if let Some((tex, used)) = self.thumbs.get_mut(&key) {
            *used = self.tick;
            return tex.clone();
        }
        if self.pending.insert(key.clone(), self.frame).is_none() {
            self.push(Job::Probed(key, picture.clone()));
        }
        None
    }

    /// The waveform of `path`: peak level per 1/100 s from the picture's first frame (or the
    /// sound's start). Asks for it if needed.
    pub fn wave(&mut self, path: &Path) -> Option<Arc<Vec<f32>>> {
        self.tick += 1;
        if let Some((peaks, used)) = self.waves.get_mut(path) {
            *used = self.tick;
            return peaks.clone();
        }
        if self.pending_waves.insert(path.to_path_buf()) {
            self.push(Job::Wave(path.to_path_buf()));
        }
        None
    }

    /// Forgets a file (relinked or changed).
    pub fn forget(&mut self, path: &Path) {
        self.let_go(Some(path));
        self.thumbs.retain(|k, _| k.path != path);
        if let Some((Some(p), _)) = self.waves.remove(path) {
            self.wave_bytes -= p.len() * 4;
        }
    }
}

/// Decoders a worker keeps open.
const OPEN_DECODERS: usize = 3;

/// How long an idle worker keeps its decoders (a file stays open while they are).
const KEEP: std::time::Duration = std::time::Duration::from_secs(3);

/// What a worker does next.
enum Step {
    Job(Job, u64),
    Release(Release),
    Idle,
}

fn work(q: Arc<Queue>, tx: Sender<Sent>) {
    let mut decoders: Vec<(PathBuf, VideoDecoder)> = Vec::new();
    // The [`Forgotten`] generation this worker has acted on.
    let mut seen = 0;
    loop {
        let step = {
            let Ok(mut jobs) = q.jobs.lock() else { return };
            loop {
                if jobs.1 {
                    return;
                }
                let (now, what) = q.forgotten.lock().map_or((seen, Release::Nothing), |f| f.since(seen));
                seen = now;
                if !matches!(what, Release::Nothing) {
                    break Step::Release(what);
                }
                if let Some(j) = jobs.0.pop_front() {
                    break Step::Job(j, now);
                }
                if decoders.is_empty() {
                    jobs = match q.ready.wait(jobs) {
                        Ok(j) => j,
                        Err(_) => return,
                    };
                } else {
                    let Ok((j, waited)) = q.ready.wait_timeout(jobs, KEEP) else { return };
                    jobs = j;
                    if waited.timed_out() && jobs.0.is_empty() {
                        break Step::Idle;
                    }
                }
            }
        };
        let (job, began) = match step {
            Step::Release(Release::All) | Step::Idle => {
                decoders.clear();
                continue;
            }
            Step::Release(Release::Some(files)) => {
                decoders.retain(|(p, _)| !files.contains(p));
                continue;
            }
            Step::Release(Release::Nothing) => continue,
            Step::Job(job, began) => (job, began),
        };
        let done = match job {
            Job::Thumb(key) => {
                let thumb = thumbnail(&mut decoders, &key);
                Done::Thumb(key, thumb)
            }
            Job::Probed(key, picture) => {
                let thumb = picture.show(&key.reading);
                Done::Thumb(key, Some(thumb))
            }
            Job::Wave(path) => {
                let peaks = waveform(&path).map(Arc::new);
                Done::Wave(path, peaks)
            }
        };
        if tx.send((done, began)).is_err() {
            return;
        }
        q.repaint();
    }
}

fn thumbnail(decoders: &mut Vec<(PathBuf, VideoDecoder)>, key: &ThumbKey) -> Option<crate::probe::Thumb> {
    splice_media::init();
    let i = match decoders.iter().position(|(p, _)| *p == key.path) {
        Some(i) => i,
        None => {
            let options = VideoOptions { hw: HwPreference::Software, threads: Some(2), ..Default::default() };
            let dec = VideoDecoder::open(&key.path, &options).ok()?;
            if decoders.len() >= OPEN_DECODERS {
                decoders.remove(0);
            }
            decoders.push((key.path.clone(), dec));
            decoders.len() - 1
        }
    };
    let entry = decoders.remove(i);
    let (path, mut dec) = entry;
    let still = dec.info().frame_count <= 1;
    let at = if still { Time::ZERO } else { Time::from_ratio_round(i128::from(key.ms), 1000).unwrap_or(Time::ZERO) };
    // A time the file cannot show gives no thumbnail (not its first picture).
    let frame = if still { dec.seek_frame(0).ok() } else { dec.seek_model_time(at).ok() };
    decoders.push((path, dec));
    let f = frame?;
    let aspect = f.width.max(1) as f64 / f.height.max(1) as f64;
    let width = ((THUMB_HEIGHT as f64 * aspect).round() as u32).clamp(8, 4 * THUMB_HEIGHT);
    let mut thumb = crate::probe::Sampled::of(&f, width)?.show(&key.reading);
    if key.hidden {
        cover(&mut thumb);
    }
    Some(thumb)
}

/// Squares of a covered thumbnail, from its top to its bottom.
const SQUARES: u32 = 3;

/// Makes a thumbnail a few large squares.
fn cover(t: &mut crate::probe::Thumb) {
    let (width, height) = (t.width, t.height);
    let side = height.div_ceil(SQUARES).max(1);
    for top in (0..height).step_by(side as usize) {
        for left in (0..width).step_by(side as usize) {
            let inside = || {
                let rows = top..(top + side).min(height);
                rows.flat_map(move |y| (left..(left + side).min(width)).map(move |x| ((y * width + x) * 4) as usize))
            };
            let mut mean = [0u32; 4];
            for i in inside() {
                (0..4).for_each(|k| mean[k] += u32::from(t.rgba[i + k]));
            }
            let n = inside().count() as u32;
            for i in inside() {
                (0..4).for_each(|k| t.rgba[i + k] = (mean[k] / n) as u8);
            }
        }
    }
}

/// Peak level per 1/100 s of a file's sound, from the picture's first frame for picture files
/// (the clock clips use) or the sound's own start.
pub fn waveform(path: &Path) -> Option<Vec<f32>> {
    splice_media::init();
    let options = VideoOptions { hw: HwPreference::Software, threads: Some(1), ..Default::default() };
    let origin = VideoDecoder::open(path, &options).ok().filter(|d| d.info().frame_count > 1).map(|d| d.info().start);
    let mut a = AudioDecoder::open(path, origin).ok()?;
    let rate = a.info().rate;
    let per_peak = (rate / PEAKS_PER_SECOND).max(1) as i64;
    let mut peaks: Vec<f32> = Vec::new();
    let mut errors = 0;
    loop {
        match a.next_block() {
            Ok(Some(b)) => {
                errors = 0;
                let ch = b.channels.max(1) as usize;
                for (i, frame) in b.samples.chunks_exact(ch).enumerate() {
                    let at = b.first_sample.saturating_add(i as i64);
                    let Some(slot) = crate::probe::peak_slot(at, per_peak) else { continue };
                    if slot >= peaks.len() {
                        peaks.resize(slot + 1, 0.0);
                    }
                    let v = frame.iter().fold(0f32, |m, s| m.max(s.abs())).min(1.0);
                    if v > peaks[slot] {
                        peaks[slot] = v;
                    }
                }
            }
            Ok(None) => break,
            Err(e) if !e.is_fatal() && errors < 64 => errors += 1,
            Err(_) => return None,
        }
    }
    Some(peaks)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A closed project's RAW pictures are not made any more, neither the one at work nor those waiting.
    #[test]
    fn nothing_is_made_for_a_closed_project() {
        let (mut s, q) = (Strips::new(0), Queue::new());
        let m = serde_json::json!({"id": "r", "name": "r", "src": "/gone/r.dng", "type": "video", "duration": "1", "raw": true});
        let m: Arc<splice_model::schema::Media> = Arc::new(serde_json::from_value(m).unwrap());
        let key = |at: i64| {
            let raw = Some(Arc::new(RawOf::new(None, m.clone(), None, true, Some(1))));
            ThumbKey { path: "/gone/r.dng".into(), ms: at, reading: Reading::default(), hidden: false, raw }
        };
        let (now, waits) = (key(1), key(2));
        q.jobs.lock().unwrap().0.push_back(Job::Thumb(waits.clone()));
        *q.now.lock().unwrap() = Some(now.clone());
        s.pending.extend([(now, 1), (waits, 1)]);
        s.raw = Some(q.clone());
        s.closed();
        assert!(q.jobs.lock().unwrap().0.is_empty() && q.now.lock().unwrap().is_none());
        assert_eq!(s.pending(), 0);
        s.raw = None;
    }

    /// A picture decoded from a file that was forgotten meanwhile (relinked, or changed) is not shown;
    /// one decoded after is.
    #[test]
    fn a_picture_of_a_forgotten_file_is_not_shown() {
        let mut s = Strips::new(0);
        let ctx = egui::Context::default();
        let thumb = || crate::probe::Thumb { width: 1, height: 1, rgba: vec![255, 0, 0, 255] };
        let key = |path: &str| Strips::key(Path::new(path), &Reading::default(), Time::ZERO, None, false);
        let (old, other) = (key("/a/old.mp4"), key("/a/other.mp4"));
        s.pending.extend([(old.clone(), 0), (other.clone(), 0)]);
        s.tx.send((Done::Thumb(old.clone(), Some(thumb())), 0)).unwrap();
        s.tx.send((Done::Thumb(other.clone(), Some(thumb())), 0)).unwrap();
        s.forget(&old.path);
        let began = s.queue.forgotten.lock().unwrap().generation;
        s.tx.send((Done::Thumb(old.clone(), Some(thumb())), began)).unwrap();
        s.pending.insert(old.clone(), 0);
        s.take(&ctx);
        assert!(s.thumbs.contains_key(&other), "another file's picture is kept");
        assert!(s.thumbs.contains_key(&old), "the one decoded after the change is shown");
        // Before the change only: dropped, and asked for again at the next draw.
        s.forget(&old.path);
        s.tx.send((Done::Thumb(old.clone(), Some(thumb())), began)).unwrap();
        s.pending.insert(old.clone(), 0);
        s.thumbs.remove(&old);
        s.take(&ctx);
        assert!(!s.thumbs.contains_key(&old) && !s.pending.contains_key(&old));
    }

    #[test]
    fn a_hiding_clips_thumbnail_is_covered_as_it_is_made() {
        let path = splice_testmedia::scratch("strips-covered").join("lines.png");
        let picture = "nullsrc=s=640x360,format=gbrp,geq=r='255*mod(X,2)':g='255*mod(floor(X/16),2)':b=0";
        splice_testmedia::ffmpeg(&["-f", "lavfi", "-i", picture, "-frames:v", "1", path.to_str().unwrap()]);
        let greens = |hidden| {
            let key = Strips::key(&path, &Reading::default(), Time::ZERO, None, hidden);
            let t = thumbnail(&mut Vec::new(), &key).expect("a thumbnail");
            let mut all: Vec<u8> = t.rgba.chunks(4).map(|c| c[1]).collect();
            all.sort_unstable();
            (all[0], all[all.len() - 1])
        };
        assert_eq!(greens(false), (0, 255));
        let (least, most) = greens(true);
        assert!(least > 60 && most < 200, "{least} to {most}");
    }

    #[test]
    fn a_covered_thumbnail_has_no_detail_and_keeps_its_light() {
        // Upright lines, black at the top half's right.
        let (width, height) = (96u32, 54u32);
        let code = |x: u32, y: u32| if y < 27 && x >= 48 || x.is_multiple_of(2) { 0 } else { 200 };
        let rgba = (0..height).flat_map(|y| (0..width).flat_map(move |x| [code(x, y), 10, 20, 255])).collect();
        let mut t = crate::probe::Thumb { width, height, rgba };
        cover(&mut t);
        let at = |x: u32, y: u32| t.rgba[((y * width + x) * 4) as usize];
        assert!((0..18).all(|x| at(x, 5) == at(0, 0)), "one square");
        assert_eq!((at(0, 0), at(95, 0), at(95, 53)), (100, 0, 100));
        let mut seen: Vec<u8> =
            (0..height).flat_map(|y| (0..width).map(move |x| (x, y))).map(|(x, y)| at(x, y)).collect();
        seen.sort_unstable();
        seen.dedup();
        assert!(seen.len() <= 18, "a few squares: {seen:?}");
        assert!(t.rgba.chunks(4).all(|c| c[1..] == [10, 20, 255]));
    }
}
