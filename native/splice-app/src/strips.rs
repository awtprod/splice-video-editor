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
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex};

use splice_media::{AudioDecoder, HwPreference, VideoDecoder, VideoOptions};
use splice_model::Time;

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

/// A thumbnail: a file at a source time (milliseconds, on the grid the timeline asked for).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ThumbKey {
    pub path: PathBuf,
    pub ms: i64,
}

enum Job {
    Thumb(ThumbKey),
    Wave(PathBuf),
}

enum Done {
    Thumb(ThumbKey, Option<crate::probe::Thumb>),
    Wave(PathBuf, Option<Arc<Vec<f32>>>),
}

struct Queue {
    jobs: Mutex<(VecDeque<Job>, bool)>,
    ready: Condvar,
    repaint: Mutex<Option<egui::Context>>,
}

/// The caches and their workers (see the module documentation).
pub struct Strips {
    queue: Arc<Queue>,
    rx: Receiver<Done>,
    /// Asked for and not back yet.
    pending: HashSet<ThumbKey>,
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
        if let Ok(mut q) = self.queue.jobs.lock() {
            q.0.clear();
            q.1 = true;
        }
        self.queue.ready.notify_all();
    }
}

impl Strips {
    /// Caches with `workers` decoding threads.
    pub fn new(workers: usize) -> Strips {
        let queue = Arc::new(Queue {
            jobs: Mutex::new((VecDeque::new(), false)),
            ready: Condvar::new(),
            repaint: Mutex::new(None),
        });
        let (tx, rx) = channel();
        for i in 0..workers.max(1) {
            let (q, tx) = (queue.clone(), tx.clone());
            let _ = std::thread::Builder::new().name(format!("splice-strips-{i}")).spawn(move || work(q, tx));
        }
        Strips {
            queue,
            rx,
            pending: HashSet::new(),
            pending_waves: HashSet::new(),
            thumbs: HashMap::new(),
            waves: HashMap::new(),
            wave_bytes: 0,
            tick: 0,
            results: 0,
        }
    }

    /// Jobs waiting or running.
    pub fn pending(&self) -> usize {
        self.pending.len() + self.pending_waves.len()
    }

    /// Thumbnails and waveforms held.
    pub fn held(&self) -> (usize, usize) {
        (self.thumbs.len(), self.wave_bytes)
    }

    fn push(&self, job: Job) {
        let Ok(mut q) = self.queue.jobs.lock() else { return };
        q.0.push_front(job);
        q.0.truncate(QUEUE_LIMIT);
        drop(q);
        self.queue.ready.notify_one();
    }

    /// Takes in finished work (call once per frame, before drawing); true when something new
    /// arrived.
    pub fn take(&mut self, ctx: &egui::Context) -> bool {
        if let Ok(mut r) = self.queue.repaint.lock()
            && r.is_none()
        {
            *r = Some(ctx.clone());
        }
        let mut any = false;
        while let Ok(done) = self.rx.try_recv() {
            any = true;
            self.results += 1;
            self.tick += 1;
            match done {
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
        // Requests dropped from the queue are asked again when drawn: forget them.
        if let Ok(q) = self.queue.jobs.lock()
            && q.0.is_empty()
            && self.pending.len() + self.pending_waves.len() > 2 * QUEUE_LIMIT
        {
            self.pending.clear();
            self.pending_waves.clear();
        }
        any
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

    /// The thumbnail of `path` at source time `at` on a grid of `step` (asks for it if it is
    /// not made yet; `None` until it is, or when the file has no picture there).
    pub fn thumb(&mut self, path: &Path, at: Time, step: Time) -> Option<egui::TextureHandle> {
        let step_ms = (step.as_secs_f64() * 1000.0).round().max(1.0) as i64;
        let ms = (at.as_secs_f64() * 1000.0 / step_ms as f64).floor() as i64 * step_ms;
        let key = ThumbKey { path: path.to_path_buf(), ms: ms.max(0) };
        self.tick += 1;
        if let Some((tex, used)) = self.thumbs.get_mut(&key) {
            *used = self.tick;
            return tex.clone();
        }
        if self.pending.insert(key.clone()) {
            self.push(Job::Thumb(key));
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
        self.thumbs.retain(|k, _| k.path != path);
        if let Some((Some(p), _)) = self.waves.remove(path) {
            self.wave_bytes -= p.len() * 4;
        }
    }
}

/// Decoders a worker keeps open.
const OPEN_DECODERS: usize = 3;

fn work(q: Arc<Queue>, tx: Sender<Done>) {
    let mut decoders: Vec<(PathBuf, VideoDecoder)> = Vec::new();
    loop {
        let job = {
            let Ok(mut jobs) = q.jobs.lock() else { return };
            loop {
                if jobs.1 {
                    return;
                }
                if let Some(j) = jobs.0.pop_front() {
                    break j;
                }
                jobs = match q.ready.wait(jobs) {
                    Ok(j) => j,
                    Err(_) => return,
                };
            }
        };
        let done = match job {
            Job::Thumb(key) => {
                let thumb = thumbnail(&mut decoders, &key);
                Done::Thumb(key, thumb)
            }
            Job::Wave(path) => {
                let peaks = waveform(&path).map(Arc::new);
                Done::Wave(path, peaks)
            }
        };
        if tx.send(done).is_err() {
            return;
        }
        if let Ok(r) = q.repaint.lock()
            && let Some(ctx) = r.as_ref()
        {
            ctx.request_repaint();
        }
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
    let frame = dec.seek_model_time(at).or_else(|_| dec.seek_frame(0)).ok();
    decoders.push((path, dec));
    let f = frame?;
    let aspect = f.width.max(1) as f64 / f.height.max(1) as f64;
    let width = ((THUMB_HEIGHT as f64 * aspect).round() as u32).clamp(8, 4 * THUMB_HEIGHT);
    crate::probe::thumbnail(&f, width)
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
                    let at = b.first_sample + i as i64;
                    if at < 0 {
                        continue;
                    }
                    let slot = (at / per_peak) as usize;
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
