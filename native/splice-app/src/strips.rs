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

use crate::input_colour::Reading;
use crate::probe::Sampled;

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

    /// Queues a job, newest first. Jobs pushed off the end of a full queue are forgotten
    /// (their keys can be asked for again the next time they are drawn).
    fn push(&mut self, job: Job) {
        let dropped: Vec<Job> = {
            let Ok(mut q) = self.queue.jobs.lock() else { return };
            q.0.push_front(job);
            let keep = q.0.len().min(QUEUE_LIMIT);
            q.0.drain(keep..).collect()
        };
        self.queue.ready.notify_one();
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
        ThumbKey { path: path.to_path_buf(), ms, reading: reading.clone(), hidden }
    }

    /// Every thumbnail asked for (made or waiting), for tests.
    pub fn keys(&self) -> Vec<ThumbKey> {
        self.thumbs.keys().chain(self.pending.iter()).cloned().collect()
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
        let key = Strips::key(path, reading, at, step, hidden);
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

    /// The picture `path` was probed with (the bins' thumbnail) as `reading` shows it; made off
    /// the interface thread like the others (`None` until it is).
    pub fn probed(&mut self, path: &Path, reading: &Reading, picture: &Arc<Sampled>) -> Option<egui::TextureHandle> {
        let key = ThumbKey { path: path.to_path_buf(), ms: PROBED, reading: reading.clone(), hidden: false };
        self.tick += 1;
        if let Some((tex, used)) = self.thumbs.get_mut(&key) {
            *used = self.tick;
            return tex.clone();
        }
        if self.pending.insert(key.clone()) {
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
            Job::Probed(key, picture) => {
                let thumb = picture.show(&key.reading);
                Done::Thumb(key, Some(thumb))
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

#[cfg(test)]
mod tests {
    use super::*;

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
