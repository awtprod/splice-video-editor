//! Media probing off the interface thread: what a file is (picture, sound, still), how long, its
//! frame rate, size, codec and colour tag, a thumbnail, and a waveform for sound files. Two
//! worker threads take jobs from a queue; results come back through a channel the interface
//! drains every frame.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};

use splice_media::{
    AudioDecoder, ColorInfo, Family, HwPreference, Range, Transfer, VideoDecoder, VideoFrame, VideoOptions,
};
use splice_model::{MediaId, Time};

use crate::document::ProbedColour;
use crate::input_colour::Reading;

/// A small RGBA picture.
#[derive(Clone, Debug, PartialEq)]
pub struct Thumb {
    pub width: u32,
    pub height: u32,
    /// sRGB-encoded RGBA, row-major.
    pub rgba: Vec<u8>,
}

/// A picture point-sampled for a thumbnail, its code values and colour as decoded: it is drawn
/// again without its file when the media item's input colour changes.
#[derive(Clone, Debug)]
pub struct Sampled {
    pub width: u32,
    pub height: u32,
    /// Y'CbCr, R'G'B' or grey code values, row-major.
    samples: Vec<[u16; 3]>,
    family: Family,
    depth: u8,
    pub(crate) color: ColorInfo,
}

/// What a probe found.
#[derive(Clone, Debug)]
pub struct ProbeInfo {
    pub path: PathBuf,
    /// The file name without its folder.
    pub name: String,
    /// Has a picture (else it is a sound file).
    pub video: bool,
    /// A single picture (a still image).
    pub still: bool,
    /// Length (zero for stills: any length can be cut from them).
    pub duration: Time,
    /// Frames per second as `(num, den)`.
    pub frame_rate: Option<(i64, i64)>,
    pub width: u32,
    pub height: u32,
    /// The picture's size as it is shown, with square pixels.
    pub display: (u32, u32),
    pub codec: String,
    pub audio_channels: u32,
    pub audio_rate: u32,
    pub timecode: Option<String>,
    /// The first picture's colour reading (for the reference colour rule); `None` for sound.
    pub colour: Option<ProbedColour>,
    pub thumb: Option<Arc<Sampled>>,
    /// What its pictures are like (for what it takes to draw them; `None` for camera RAW).
    pub shape: Option<splice_engine::Shape>,
    /// The input colour the file's own metadata names for certain (an id of
    /// `splice_model::input_color::SPACES`).
    pub recorded_as: Option<&'static str>,
    /// The picture is full-range video.
    pub full_range: bool,
    /// Peak level per 1/100 s (sound files), 0-1.
    pub peaks: Option<Arc<Vec<f32>>>,
    /// A camera RAW original (`splice-raw`): its format id and what the file recorded (the
    /// clip's RAW settings default to these).
    pub raw: Option<(String, serde_json::Value)>,
    /// Why its picture cannot be shown, though it can be imported (camera RAW with no decoder here,
    /// or one its decoder cannot open).
    pub no_picture: Option<String>,
    /// What reading it hung on, where it has no picture: it is read again when that has changed.
    pub seen: Option<crate::raw_again::Seen>,
}

/// What the message after an import adds for clips without a picture: the reason, of the first.
pub fn without_picture<'a>(items: impl IntoIterator<Item = &'a ProbeInfo>) -> Option<String> {
    let mut why = items.into_iter().filter_map(|i| i.no_picture.as_deref());
    let first = why.next()?;
    Some(match why.count() {
        0 => first.to_owned(),
        n => format!("{first} (So with {n} more.)"),
    })
}

impl ProbeInfo {
    pub fn rate(&self) -> Option<splice_model::FrameRate> {
        let (n, d) = self.frame_rate?;
        splice_model::FrameRate::new(u32::try_from(n).ok()?, u32::try_from(d).ok()?)
    }

    /// "HLG" or "PQ" when the file is tagged so.
    pub fn tagged_hdr(&self) -> Option<&'static str> {
        match self.thumb.as_ref()?.color.transfer {
            Transfer::Hlg => Some("HLG"),
            Transfer::Pq => Some("PQ"),
            _ => None,
        }
    }

    /// Frames per second as a float (for display and the model's `fps` field).
    pub fn fps(&self) -> Option<f64> {
        self.frame_rate.map(|(n, d)| n as f64 / d as f64)
    }
}

/// A finished probe.
#[derive(Debug)]
pub struct ProbeResult {
    /// The media item the probe was for (`None`: a new import).
    pub media: Option<MediaId>,
    pub path: PathBuf,
    /// The document generation the probe was queued for (see [`Prober::cancel_all`]).
    pub generation: u64,
    pub result: Result<ProbeInfo, String>,
}

struct Job {
    media: Option<MediaId>,
    path: PathBuf,
    generation: u64,
}

/// The probe workers. Every job carries the generation of the document it was queued for;
/// [`Prober::cancel_all`] starts a new generation, so queued jobs of the old one are skipped and
/// results of the old one are dropped.
pub struct Prober {
    jobs: Sender<Job>,
    results: Receiver<ProbeResult>,
    pending: Arc<AtomicUsize>,
    generation: Arc<AtomicU64>,
}

/// Peaks per second of sound.
pub const PEAKS_PER_SECOND: u32 = 100;

/// The most peaks kept for a file: a day of sound. A time stamp far past the end of a damaged or
/// hostile file would otherwise make room for every second before it.
pub const MOST_PEAKS: usize = 24 * 3600 * PEAKS_PER_SECOND as usize;

/// The peak slot of sample `at` (`per_peak` samples to a slot): none before the start or past
/// [`MOST_PEAKS`].
pub(crate) fn peak_slot(at: i64, per_peak: i64) -> Option<usize> {
    if at < 0 {
        return None;
    }
    let slot = usize::try_from(at / per_peak.max(1)).ok()?;
    (slot < MOST_PEAKS).then_some(slot)
}

impl Prober {
    /// Starts `workers` probe threads.
    pub fn new(workers: usize) -> Prober {
        let (jobs, job_rx) = channel::<Job>();
        let (result_tx, results) = channel::<ProbeResult>();
        let job_rx = Arc::new(Mutex::new(job_rx));
        let pending = Arc::new(AtomicUsize::new(0));
        let generation = Arc::new(AtomicU64::new(0));
        for i in 0..workers.max(1) {
            let rx = job_rx.clone();
            let tx = result_tx.clone();
            let (pending, current) = (pending.clone(), generation.clone());
            let _ = std::thread::Builder::new().name(format!("splice-probe-{i}")).spawn(move || {
                loop {
                    let job = match rx.lock() {
                        Ok(r) => r.recv(),
                        Err(_) => return,
                    };
                    let Ok(job) = job else { return };
                    // (Before the look at the generation: closing changes that first.)
                    let over = splice_raw::bridge::pool().until_ended();
                    if job.generation != current.load(Ordering::Acquire) {
                        // Queued for a document that has since been closed.
                        pending.fetch_sub(1, Ordering::AcqRel);
                        continue;
                    }
                    let result = std::panic::catch_unwind(|| probe_until(&job.path, &over))
                        .unwrap_or_else(|_| Err("the probe failed unexpectedly".into()));
                    let r = ProbeResult { media: job.media, path: job.path, generation: job.generation, result };
                    if tx.send(r).is_err() {
                        return;
                    }
                }
            });
        }
        Prober { jobs, results, pending, generation }
    }

    /// Queues a file for the current document.
    pub fn probe(&mut self, path: PathBuf, media: Option<MediaId>) {
        let generation = self.generation.load(Ordering::Acquire);
        self.pending.fetch_add(1, Ordering::AcqRel);
        if self.jobs.send(Job { media, path, generation }).is_err() {
            self.pending.fetch_sub(1, Ordering::AcqRel);
        }
    }

    /// Jobs queued and not yet taken in.
    pub fn pending(&self) -> usize {
        self.pending.load(Ordering::Acquire)
    }

    /// The document changed: skip every queued job and drop every result still to come.
    pub fn cancel_all(&mut self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
    }

    /// Finished probes of the current document, without waiting (stale ones are dropped).
    pub fn drain(&mut self) -> Vec<ProbeResult> {
        let current = self.generation.load(Ordering::Acquire);
        let out: Vec<ProbeResult> = self.results.try_iter().collect();
        self.pending.fetch_sub(out.len(), Ordering::AcqRel);
        out.into_iter().filter(|r| r.generation == current).collect()
    }
}

/// File types offered by import (others are tried too when chosen directly).
pub const MEDIA_EXTENSIONS: &[&str] = &[
    "mov", "mp4", "m4v", "mxf", "mkv", "avi", "mts", "m2ts", "ts", "webm", "mpg", "mpeg", "wav", "aif", "aiff", "mp3",
    "m4a", "aac", "flac", "ogg", "opus", "png", "jpg", "jpeg", "tif", "tiff", "bmp", "dpx", "exr",
    // Camera RAW (`splice_raw::vendor::RAW_EXTENSIONS`).
    "dng", "braw", "r3d", "ari", "arx", "crm", "nev", "cr3", "cr2", "nef", "arw", "raf", "orf", "rw2",
];

/// Whether a file name looks like media.
pub fn is_media_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| MEDIA_EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()))
}

/// Camera RAW formats stored one file per frame: a numbered run of them is one clip.
const SEQUENCE_RAW: &[&str] = &[".dng", ".ari", ".arx"];

/// Media files in a folder and its subfolders (to a depth of 8), sorted. A numbered run of
/// CinemaDNG or ARRIRAW frames in one folder is one item, its first frame (which stands for the
/// whole sequence when probed), as the reference's `media_links.folder_files` does.
pub fn media_in_folder(dir: &Path) -> Vec<PathBuf> {
    fn walk(dir: &Path, depth: u32, out: &mut Vec<PathBuf>) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        let mut entries: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
        entries.sort();
        // (prefix, extension) of the sequences already listed from this folder.
        let mut sequences = std::collections::HashSet::new();
        for p in entries {
            // (A proxy is not footage, wherever its folder is.)
            if p.file_name().is_some_and(|n| {
                let n = n.to_string_lossy();
                n.starts_with('.') || splice_media::proxy::is_ours(&n)
            }) {
                continue;
            }
            // A linked folder is not followed (a link back up would list its media again), as the
            // reference's `os.walk` does not.
            let linked = std::fs::symlink_metadata(&p).is_ok_and(|m| m.file_type().is_symlink());
            if p.is_dir() {
                if depth < 8 && !linked {
                    walk(&p, depth + 1, out);
                }
            } else if is_media_file(&p) {
                let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                if let Some((prefix, _, ext)) = splice_raw::sequence::sequence_pattern(&name)
                    && SEQUENCE_RAW.contains(&ext.as_str())
                    && !sequences.insert((prefix.to_string(), ext))
                {
                    continue;
                }
                out.push(p);
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, 0, &mut out);
    out
}

/// How long a file's sound is (it is read through).
fn length_of(a: &mut AudioDecoder) -> Time {
    let (rate, mut end) = (a.info().rate, 0i64);
    while let Ok(Some(b)) = a.next_block() {
        end = end.max(b.first_sample.saturating_add(b.frames() as i64));
    }
    Time::from_ratio_round(i128::from(end), i128::from(rate.max(1))).unwrap_or(Time::ZERO)
}

/// Probes a camera RAW original (a CinemaDNG frame stands for its whole sequence).
fn probe_raw(path: &Path, name: String, cancel: &AtomicBool) -> Result<ProbeInfo, String> {
    let seen = crate::raw_again::Seen::of(path);
    let p = splice_raw::probe::probe_until(path, None, cancel).map_err(|e| format!("{name}: {e}"))?;
    let frame_rate = p.rate.as_deref().and_then(|r| {
        let (n, d) = r.split_once('/')?;
        Some((n.trim().parse::<i64>().ok()?, d.trim().parse::<i64>().ok()?))
    });
    let frames = p.frame_count.unwrap_or(1);
    // A .braw holds its own sound, which FFmpeg reads.
    let mut sound = (p.raw_format == "braw").then(|| AudioDecoder::open(path, None).ok()).flatten();
    let (audio_channels, audio_rate) = sound.as_ref().map_or((0, 0), |a| (u32::from(a.info().channels), a.info().rate));
    let duration = match frame_rate {
        _ if p.still => Time::ZERO,
        // Nothing here reads its picture yet: as long as its sound, so that it can be cut already.
        None if sound.is_some() => sound.as_mut().map_or(Time::ZERO, length_of),
        Some((n, d)) if n > 0 && d > 0 => {
            Time::from_ratio_round(frames as i128 * d as i128, n as i128).unwrap_or(Time::ZERO)
        }
        _ => Time::ZERO,
    };
    // (Of a .braw the bridge reads, its size is known; what another decoder gives shows when it does.)
    let shape = match (p.raw_format.as_str(), p.width, p.height) {
        ("braw", Some(w), Some(h)) => splice_engine::Shape::of_braw((w, h)),
        _ => None,
    };
    Ok(ProbeInfo {
        path: path.to_path_buf(),
        name,
        video: true,
        still: p.still,
        duration,
        frame_rate,
        width: p.width.unwrap_or(0),
        height: p.height.unwrap_or(0),
        display: (p.width.unwrap_or(0), p.height.unwrap_or(0)),
        codec: p.raw_format_label.clone(),
        audio_channels,
        audio_rate,
        timecode: p.timecode.clone(),
        colour: None,
        thumb: None,
        shape,
        recorded_as: None,
        full_range: false,
        peaks: None,
        raw: Some((p.raw_format.clone(), p.raw_defaults.clone())),
        seen: (!p.raw_decoder_available).then_some(seen),
        no_picture: p.raw_decoder_message.filter(|_| !p.raw_decoder_available),
    })
}

/// Probes one file (blocking).
pub fn probe(path: &Path) -> Result<ProbeInfo, String> {
    probe_until(path, &AtomicBool::new(false))
}

/// [`probe`]; what takes a process of its own is given up when `cancel` is set.
fn probe_until(path: &Path, cancel: &AtomicBool) -> Result<ProbeInfo, String> {
    splice_media::init();
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    if splice_raw::vendor::detect(path).is_some() {
        return probe_raw(path, name, cancel);
    }
    let options = VideoOptions { hw: HwPreference::Software, threads: Some(2), ..Default::default() };
    match VideoDecoder::open(path, &options) {
        Ok(mut dec) => {
            let mut info = dec.info().clone();
            let still = info.frame_count <= 1;
            let frame_rate = info.frame_rate.map(|r| (r.num, r.den));
            let duration = match frame_rate {
                _ if still => Time::ZERO,
                Some((n, d)) if n > 0 => {
                    Time::from_ratio_round(info.frame_count as i128 * d as i128, n as i128).unwrap_or(Time::ZERO)
                }
                _ => Time::ZERO,
            };
            let pick = if still { 0 } else { (info.frame_count as u64 / 10).min(240) };
            let frame = dec.seek_frame(pick).or_else(|_| dec.seek_frame(0)).ok();
            // (A photo says only in its picture how it is to be turned.)
            (info.width, info.height) = (dec.info().width, dec.info().height);
            let colour = frame.as_ref().map(probed_colour);
            let thumb = frame.as_ref().and_then(|f| Sampled::of(f, 160));
            let full_range = thumb.as_ref().is_some_and(|t| t.family == Family::Yuv && t.color.range == Range::Full);
            let square = frame.as_ref().and_then(|f| f.sample_aspect_ratio).map(|r| r.to_f64());
            let square = square.filter(|r| r.is_finite() && *r > 0.0).unwrap_or(1.0);
            let wide = (f64::from(info.width) * square).round() as u32;
            drop(dec);
            let (audio_channels, audio_rate) = if still {
                (0, 0)
            } else {
                AudioDecoder::open(path, Some(info.start))
                    .map(|a| (u32::from(a.info().channels), a.info().rate))
                    .unwrap_or((0, 0))
            };
            Ok(ProbeInfo {
                path: path.to_path_buf(),
                name,
                video: true,
                still,
                duration,
                frame_rate,
                width: info.width,
                height: info.height,
                display: (wide, info.height),
                codec: info.codec.clone(),
                audio_channels,
                audio_rate,
                timecode: info.timecode.as_ref().map(|t| t.text.clone()),
                colour,
                thumb: thumb.map(Arc::new),
                shape: frame.as_ref().map(splice_engine::Shape::of),
                recorded_as: splice_media::camera::recorded_as(path, &info),
                full_range,
                peaks: None,
                raw: None,
                no_picture: None,
                seen: None,
            })
        }
        Err(video_error) => {
            let mut a = AudioDecoder::open(path, None)
                .map_err(|e| format!("{name}: not a picture or sound file this build can read ({video_error}; {e})"))?;
            let (channels, rate) = (a.info().channels, a.info().rate);
            let per_peak = (rate / PEAKS_PER_SECOND).max(1) as i64;
            let mut peaks: Vec<f32> = Vec::new();
            let mut end = 0i64;
            let mut errors = 0;
            loop {
                match a.next_block() {
                    Ok(Some(b)) => {
                        errors = 0;
                        let ch = b.channels.max(1) as usize;
                        for (i, frame) in b.samples.chunks_exact(ch).enumerate() {
                            let at = b.first_sample.saturating_add(i as i64);
                            let Some(slot) = peak_slot(at, per_peak) else { continue };
                            if slot >= peaks.len() {
                                peaks.resize(slot + 1, 0.0);
                            }
                            let v = frame.iter().fold(0f32, |m, s| m.max(s.abs()));
                            if v > peaks[slot] {
                                peaks[slot] = v.min(1.0);
                            }
                        }
                        end = end.max(b.first_sample.saturating_add(b.frames() as i64));
                    }
                    Ok(None) => break,
                    Err(e) if !e.is_fatal() && errors < 64 => errors += 1,
                    Err(e) => return Err(format!("{name}: {e}")),
                }
            }
            let duration = Time::from_samples(end.max(0), rate);
            Ok(ProbeInfo {
                path: path.to_path_buf(),
                name,
                video: false,
                still: false,
                duration,
                frame_rate: None,
                width: 0,
                height: 0,
                display: (0, 0),
                codec: a.info().codec.clone(),
                audio_channels: u32::from(channels),
                audio_rate: rate,
                timecode: None,
                colour: None,
                thumb: None,
                shape: None,
                recorded_as: None,
                full_range: false,
                peaks: Some(Arc::new(peaks)),
                raw: None,
                no_picture: None,
                seen: None,
            })
        }
    }
}

/// A frame's colour reading for the reference colour rule, as `splice-engine` reads it
/// (`reference::probe_colour`): Y'CbCr or not, and the matrix the stream tags, if any.
pub fn probed_colour(f: &VideoFrame) -> ProbedColour {
    ProbedColour { ycbcr: f.layout.family == Family::Yuv, tagged: (!f.color.guessed.matrix).then_some(f.color.matrix) }
}

impl Sampled {
    /// The frame at `width` pixels wide. Hardware frames are downloaded first.
    pub fn of(f: &VideoFrame, width: u32) -> Option<Sampled> {
        let f = f.to_cpu().ok()?;
        if f.width == 0 || f.height == 0 {
            return None;
        }
        let par = f.sample_aspect_ratio.map(|r| r.to_f64()).filter(|r| r.is_finite() && *r > 0.0).unwrap_or(1.0);
        let aspect = f.width as f64 * par / f.height as f64;
        let w = width.max(8);
        let h = ((w as f64 / aspect).round() as u32).clamp(4, w * 4);
        let gray = f.layout.family == Family::Gray;
        let mut samples = Vec::with_capacity((w * h) as usize);
        for y in 0..h {
            let sy = ((y as f64 + 0.5) * f.height as f64 / h as f64) as u32;
            for x in 0..w {
                let sx = ((x as f64 + 0.5) * f.width as f64 / w as f64) as u32;
                samples.push([0, 1, 2].map(|c| f.sample(if gray { 0 } else { c }, sx, sy) as u16));
            }
        }
        Some(Sampled {
            width: w,
            height: h,
            samples,
            family: f.layout.family,
            depth: f.layout.bit_depth,
            color: f.color,
        })
    }

    /// R'G'B' of 16 bit (a RAW clip's, as developed).
    pub(crate) fn of_rgb(width: u32, height: u32, samples: Vec<[u16; 3]>) -> Sampled {
        let color = splice_render::debayer::developed_color();
        Sampled { width, height, samples, family: Family::Rgb, depth: 16, color }
    }

    /// The same as [`Sampled::of_rgb`] makes them.
    pub(crate) fn to_rgb(&self) -> Sampled {
        let code = |v: f32| (v.clamp(0.0, 1.0) * 65_535.0).round() as u16;
        let s = Sampled::of_rgb(self.width, self.height, self.rgb(&self.color).map(|v| v.map(code)).collect());
        // (What its numbers are stays.)
        let color = ColorInfo { transfer: self.color.transfer, primaries: self.color.primaries, ..s.color };
        Sampled { color, ..s }
    }

    pub(crate) fn codes(&self) -> &[[u16; 3]] {
        &self.samples
    }

    /// The thumbnail as the monitors show the item: read through its input colour or LUT, in
    /// the monitors' display encoding (BT.1886 light as sRGB).
    pub fn show(&self, reading: &Reading) -> Thumb {
        let color = reading.color(self.color);
        let lut = reading.lut.as_deref().map(splice_engine::colour::render_lut).filter(|l| l.valid());
        let mut rgba = Vec::with_capacity(self.samples.len() * 4);
        for rgb in self.rgb(&color) {
            let rgb = splice_render::input::to_signal(&color, rgb);
            let rgb = lut.as_ref().map_or(rgb, |l| splice_render::colour::apply_lut(l, 1.0, rgb));
            let [r, g, b] = rgb.map(display);
            rgba.extend_from_slice(&[r, g, b, 255]);
        }
        Thumb { width: self.width, height: self.height, rgba }
    }

    /// Its R'G'B' numbers, with the matrix and range of `color`.
    fn rgb(&self, color: &ColorInfo) -> impl Iterator<Item = [f32; 3]> {
        let depth = u32::from(self.depth.max(1));
        let max = ((1u32 << depth) - 1) as f32;
        let full = color.range == Range::Full;
        let of_709 = (0.2126, 0.0722);
        let (kr, kb) = color.matrix.coefficients().unwrap_or(of_709);
        let (kr, kb) = (kr as f32, kb as f32);
        let s = (1u32 << depth.saturating_sub(8)) as f32;
        self.samples.iter().map(move |v| {
            let v = v.map(f32::from);
            if self.family == Family::Yuv {
                let (y, cb, cr) = if full {
                    (v[0] / max, v[1] / max - 0.5, v[2] / max - 0.5)
                } else {
                    let chroma = |c: f32| (c - 128.0 * s) / (224.0 * s);
                    ((v[0] - 16.0 * s) / (219.0 * s), chroma(v[1]), chroma(v[2]))
                };
                let (r, b) = (y + 2.0 * (1.0 - kr) * cr, y + 2.0 * (1.0 - kb) * cb);
                [r, (y - kr * r - kb * b) / (1.0 - kr - kb), b]
            } else {
                v.map(|v| v / max)
            }
        })
    }
}

/// A Rec. 709 signal value as the monitors' 8-bit sRGB display texture holds it.
fn display(v: f32) -> u8 {
    let light = v.clamp(0.0, 1.0).powf(2.4);
    let e = if light <= 0.003_130_8 { 12.92 * light } else { 1.055 * light.powf(1.0 / 2.4) - 0.055 };
    (e * 255.0 + 0.5) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A phone's film is as large as it is shown, and its small picture stands.
    #[test]
    fn a_phone_s_film_is_upright_in_the_bins() {
        use splice_testmedia as tm;
        let dir = tm::scratch("probe-phone");
        let (flat, phone) = (dir.join("flat.mov"), dir.join("phone.mov"));
        let name = |p: &Path| p.display().to_string();
        // (Red on the left, blue on the right: red is above once it is turned by the clock.)
        let halves = "color=red:s=160x180:d=0.5,pad=320:180:0:0:blue";
        tm::ffmpeg(&["-f", "lavfi", "-i", halves, "-c:v", "libx264", "-pix_fmt", "yuv420p", &name(&flat)]);
        tm::ffmpeg(&["-display_rotation", "-90", "-i", &name(&flat), "-c", "copy", &name(&phone)]);
        let is = |p: &Path| probe(p).map(|i| ((i.width, i.height), i.display)).unwrap();
        assert_eq!((is(&flat), is(&phone)), (((320, 180), (320, 180)), ((180, 320), (180, 320))));
        let picture = probe(&phone).unwrap().thumb.unwrap().to_rgb();
        let (w, h) = (picture.width as usize, picture.height as usize);
        assert!(h > w, "{w}×{h}");
        let [above, below] = [w / 2, (h - 1) * w + w / 2].map(|i| picture.codes()[i].map(|v| v >> 8));
        assert!(above[0] > 200 && above[2] < 50 && below[2] > 200 && below[0] < 50, "{above:?} over {below:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A time stamp far past the end of a sound file does not make room for every second before
    /// it: peaks are kept for a day at most.
    #[test]
    fn peaks_are_bounded_whatever_the_time_stamps_say() {
        let (rate, per_peak) = (48_000_i64, 480_i64);
        assert_eq!(peak_slot(0, per_peak), Some(0));
        assert_eq!(peak_slot(-1, per_peak), None);
        assert_eq!(peak_slot(10 * rate, per_peak), Some(1000));
        assert_eq!(peak_slot(3600 * rate, per_peak), Some(360_000));
        for at in [24 * 3600 * rate, 1_000_000 * rate, i64::MAX] {
            assert_eq!(peak_slot(at, per_peak), None, "at sample {at}");
        }
        assert_eq!(peak_slot(24 * 3600 * rate - 1, per_peak), Some(MOST_PEAKS - 1));
    }

    /// A CinemaDNG folder is one item per sequence (it was one per frame, each the whole
    /// sequence); other media, single DNG stills and sequences in other folders stay separate.
    #[test]
    fn a_dng_sequence_folder_lists_one_item_per_sequence() {
        let dir = std::env::temp_dir().join(format!("splice-app-dngfolder-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("B002")).unwrap();
        let files = [
            "A001_C001_0001.dng",
            "A001_C001_0002.dng",
            "A001_C001_0003.DNG",
            "A001_C001.wav",
            "A001_C002_0001.dng",
            "A001_C002_0002.dng",
            "still.dng",
            "clip.mov",
            "B002/A001_C001_0001.dng",
            "B002/A001_C001_0002.dng",
            "R1_000010.ari",
            "R1_000011.ari",
        ];
        for f in files {
            std::fs::write(dir.join(f), b"x").unwrap();
        }
        let found: Vec<String> = media_in_folder(&dir)
            .iter()
            .map(|p| p.strip_prefix(&dir).unwrap().to_string_lossy().replace('\\', "/"))
            .collect();
        assert_eq!(
            found,
            [
                "A001_C001.wav",
                "A001_C001_0001.dng",
                "A001_C002_0001.dng",
                "B002/A001_C001_0001.dng",
                "R1_000010.ari",
                "clip.mov",
                "still.dng",
            ]
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A link back to a folder already listed is not followed (it listed the same sequences
    /// again, up to the depth limit: 18 items for 2).
    #[cfg(unix)]
    #[test]
    fn a_folder_link_is_not_followed() {
        let dir = std::env::temp_dir().join(format!("splice-app-dnglink-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("A")).unwrap();
        for f in ["A/C1_0001.dng", "A/C1_0002.dng", "A/C2_0001.dng", "A/C2_0002.dng"] {
            std::fs::write(dir.join(f), b"x").unwrap();
        }
        std::os::unix::fs::symlink(&dir, dir.join("A").join("loop")).unwrap();
        assert_eq!(media_in_folder(&dir).len(), 2);
        let _ = std::fs::remove_dir_all(dir);
    }
}
