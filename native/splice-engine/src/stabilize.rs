//! Stabilisation: a motion analysis of a source range, kept on disk, and the per-frame transform
//! that holds the picture steady.
//!
//! The reference analyses with libvidstab (`vidstabdetect`, then `vidstabtransform` into an
//! intermediate file). libvidstab is GPL, which Splice's LGPL FFmpeg build leaves out, so this is
//! Splice's own analysis with the same settings (smoothing, largest shift, zoom, automatic zoom,
//! tripod) and the same contract: the analysis covers the frames of a source range (from the frame
//! on screen at the In point to the last one starting before the Out point), every frame of the
//! stabilised clip is the source frame the plain clip shows at that time, and the picture outside
//! the corrected frame is black. Nothing is rendered into an intermediate: the engine draws each
//! source frame through its transform ([`splice_render::Stabilised`]), on the GPU, the same for
//! the monitor and the export.
//!
//! **Analysis** ([`analyze`]): every frame's luma is reduced to at most 960 pixels across; the
//! global shift from the previous frame is found coarse to fine on a pyramid (exhaustive search at
//! the top, ±2 pixels per finer level); a grid of textured blocks is then matched around that
//! shift (sum of absolute differences, sub-pixel by a parabola through the best cost and its
//! neighbours), and a translation plus rotation about the picture's centre is fitted to the blocks'
//! motion by least squares, dropping blocks that disagree with the fit. The result is one step per
//! frame (`dx`, `dy` in source pixels, `angle` in radians: where the previous frame's content
//! moved to).
//!
//! **Transform** ([`transforms`]): the steps add up to the camera's path; the path is smoothed with
//! a Gaussian over `smoothing` frames on each side (σ = smoothing / 2), or held at the first frame
//! (tripod); each frame is moved from its path onto the smoothed one, the correction's shift
//! limited to `maxShift` pixels when that is not −1; then zoomed: `autoZoom` 1 by one zoom for the
//! whole clip, the 90th percentile of what each frame needs to show no black (so only the
//! strongest movements show borders, as vidstab's static zoom), 2 by each frame's own need (its
//! neighbourhood's largest, smoothed), 0 not at all; and `zoom` percent more (negative zooms out).
//!
//! **Store** ([`Store`]): `<media root>/.effects/stabilize/<analysis id>/` (the reference's store).
//! An analysis made here is `native-motion.json` there, keyed by the analysis id (a 128-bit FNV-1a
//! of the file's path, size, modification time and the range) and checked against the file's
//! identity when read. A reference project's analysis (`analysis.json` from the reference's
//! analyser) names its file and range; the engine analyses that range itself the first time it
//! is drawn (the export waits for it; the monitor draws the clip unstabilised meanwhile) and keeps
//! the result beside the reference's.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use splice_media::{Rational, VideoDecoder, VideoFrame, VideoOptions};
use splice_render::Affine;

/// The native analysis format's version.
pub const VERSION: u32 = 5;
/// The reference analyser's format version (`effects_engine.STABILIZE_VERSION`): older records
/// are outdated there too.
pub const REFERENCE_VERSION: &str = "vidstab-4";
/// Where analyses live under the media root (the reference's `.effects/stabilize`).
pub const STORE_DIR: &str = ".effects/stabilize";
const MOTION_FILE: &str = "native-motion.json";
const REFERENCE_META: &str = "analysis.json";
/// The longest range analysed at once (the reference's).
pub const MAX_RANGE_SECONDS: f64 = 3.0 * 3600.0;
/// Analysis images are at most this wide.
const ANALYSIS_WIDTH: u32 = 960;

pub const MISSING: &str = "This clip's stabilization analysis is missing: analyze the clip again";
pub const TRIMMED: &str = "A stabilized clip was trimmed past its analyzed range: analyze it again";
pub const TOO_SHORT: &str = "The stabilized range holds fewer than two frames";
pub const TOO_LONG: &str = "Stabilize a range of up to three hours";
pub const CANCELLED: &str = "Analysis cancelled: analyze the clip again";
pub const MOSTLY_OUT: &str =
    "stabilization moves this clip's picture mostly out of the frame: check its analysis and settings";
pub const UNREADABLE: &str =
    "This clip's file cannot be checked against its stabilization analysis: analyze the clip again";
pub const OUTDATED: &str = "This clip's stabilization analysis is outdated: analyze the clip again";
pub const OTHER_FILE: &str = "This clip's stabilization analysis was made from another file: analyze the clip again";

/// A clip's stabilisation settings (`effects_engine.STABILIZE_PROPS`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Settings {
    /// Frames on each side of the smoothing window, 1..120.
    pub smoothing: f64,
    /// Largest correction in pixels; −1: no limit.
    pub max_shift: f64,
    /// Percent of zoom added (−50..100).
    pub zoom: f64,
    /// 0 none, 1 one zoom for the clip, 2 a zoom per frame.
    pub auto_zoom: i64,
    /// Lock the picture to the first analysed frame.
    pub tripod: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings { smoothing: 15.0, max_shift: -1.0, zoom: 0.0, auto_zoom: 1, tripod: false }
    }
}

impl Settings {
    /// The settings as the transform uses them, quantised as the reference passes them to
    /// vidstab (`stabilize_transform_args`: whole frames of smoothing and pixels of shift, zoom to
    /// a thousandth of a percent), so equal keys always mean equal transforms.
    pub fn of(s: &splice_model::schema::Stabilize) -> Settings {
        let d = Settings::default();
        let v = |x: Option<f64>, d: f64| x.filter(|v| v.is_finite()).unwrap_or(d);
        Settings {
            smoothing: v(s.smoothing, d.smoothing).clamp(1.0, 120.0).round(),
            max_shift: v(s.max_shift, d.max_shift).clamp(-1.0, 500.0).round(),
            zoom: (v(s.zoom, d.zoom).clamp(-50.0, 100.0) * 1000.0).round() / 1000.0,
            auto_zoom: s.auto_zoom.unwrap_or(d.auto_zoom).clamp(0, 2),
            tripod: s.tripod == Some(true),
        }
    }

    /// Every value the transform reads, as it reads them.
    pub fn key(&self) -> String {
        format!("{}-{}-{:.3}-{}-{}", self.smoothing, self.max_shift, self.zoom, self.auto_zoom, u8::from(self.tripod))
    }
}

/// The file an analysis was made from: its real path (links resolved), size, modification time
/// and the file system's own identity of it with its change time (`splice_raw::sequence::stamp`,
/// shared with camera RAW: device, inode and ctime on Unix; volume serial number, 64-bit file
/// index and `ChangeTime` on Windows, read through a handle opened with backup semantics), so a
/// relinked clip, or a file overwritten in place even with its size and time put back, is never
/// drawn with another picture's motion.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FileIdentity {
    pub path: String,
    pub size: u64,
    pub modified_ns: i128,
    pub node: u64,
}

impl FileIdentity {
    /// The identity of the file at `path`; an error when its stamp cannot be read (which callers
    /// treat as a changed file).
    pub fn of(path: &Path) -> std::io::Result<FileIdentity> {
        let real = std::fs::canonicalize(path)?;
        let stamp = splice_raw::sequence::stamp(&real)
            .ok_or_else(|| std::io::Error::other(format!("{}: the file's identity cannot be read", real.display())))?;
        Ok(FileIdentity {
            path: real.display().to_string(),
            size: stamp.len,
            modified_ns: stamp.modified_ns,
            node: stamp.node,
        })
    }
}

/// One analysed range.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Motion {
    pub version: u32,
    pub file: FileIdentity,
    /// The decoded picture's size (the steps are in its pixels).
    pub width: u32,
    pub height: u32,
    /// The first analysed frame (the decoder's numbering, from the first shown frame).
    pub first: u64,
    /// The source range asked for, seconds on the container's clock.
    pub source: [f64; 2],
    /// The first analysed frame's source time.
    pub offset: f64,
    /// Per analysed frame: where the previous frame's content moved (dx, dy pixels; angle
    /// radians, clockwise on screen); the first is 0.
    pub steps: Vec<[f64; 3]>,
    /// Per analysed frame: where the first frame's content is, measured against the first frame
    /// itself (tripod mode: no error adds up along the clip).
    pub tripod: Vec<[f64; 3]>,
    /// Mean frame-to-frame motion, pixels at 160 across (the reference's shake measure).
    pub shake: f64,
    /// Per analysed frame, which estimate was taken, for the step then for the pose against the
    /// first frame (diagnostics): `f` the tracked features, `b` the blocks, `n` neither (no
    /// motion for a step; for a pose, where the steps put the frame), `-` the first frame.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub estimator: String,
}

impl Motion {
    pub fn frames(&self) -> usize {
        self.steps.len()
    }

    /// Whether the record is whole: at least two frames, one tripod measurement per frame, a
    /// picture size, a range, and finite numbers throughout (a damaged or hand-edited file is
    /// treated as missing, never drawn).
    pub fn is_whole(&self) -> bool {
        let finite = |v: &[f64; 3]| v.iter().all(|x| x.is_finite());
        self.steps.len() >= 2
            && self.tripod.len() == self.steps.len()
            && self.width > 0
            && self.height > 0
            && self.source.iter().all(|x| x.is_finite())
            && self.source[0] < self.source[1]
            && self.offset.is_finite()
            && self.steps.iter().all(finite)
            && self.tripod.iter().all(finite)
    }
}

/// A reference analysis (`analysis.json`): its format, file and range.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct ReferenceMeta {
    #[serde(default)]
    pub version: Option<String>,
    pub path: String,
    pub source: [f64; 2],
    pub frames: u64,
    pub offset: f64,
}

/// A 32-hex-digit analysis id for a file and range (FNV-1a, 128 bits).
pub fn analysis_id(file: &FileIdentity, source_in: f64, source_out: f64) -> String {
    let text = format!(
        "splice-stabilize-{VERSION}|{}|{}|{}|{}|{source_in:.6}|{source_out:.6}",
        file.path, file.size, file.modified_ns, file.node
    );
    let mut h: u128 = 0x6c62272e07bb014262b821756295c58d;
    for b in text.bytes() {
        h ^= b as u128;
        h = h.wrapping_mul(0x0000000001000000000000000000013b);
    }
    format!("{h:032x}")
}

fn valid_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Analyses on disk.
#[derive(Clone, Debug)]
pub struct Store {
    root: PathBuf,
}

impl Store {
    pub fn new(root: impl Into<PathBuf>) -> Store {
        Store { root: root.into() }
    }

    /// The reference's store under a media root.
    pub fn under_media_root(root: &Path) -> Store {
        Store::new(root.join(STORE_DIR))
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn dir(&self, id: &str) -> Result<PathBuf, String> {
        if !valid_id(id) {
            return Err("Invalid stabilization analysis".into());
        }
        Ok(self.root.join(id))
    }

    /// The native analysis of `id`, if it exists and its file is unchanged.
    pub fn load(&self, id: &str) -> Result<Option<Motion>, String> {
        let path = self.dir(id)?.join(MOTION_FILE);
        let Ok(text) = std::fs::read_to_string(&path) else { return Ok(None) };
        let motion: Motion = match serde_json::from_str(&text) {
            Ok(m) => m,
            Err(_) => return Ok(None),
        };
        if motion.version != VERSION || !motion.is_whole() {
            return Ok(None);
        }
        match FileIdentity::of(Path::new(&motion.file.path)) {
            Ok(now) if now == motion.file => Ok(Some(motion)),
            _ => Ok(None),
        }
    }

    /// The reference analyser's record of `id`.
    pub fn reference(&self, id: &str) -> Result<Option<ReferenceMeta>, String> {
        let path = self.dir(id)?.join(REFERENCE_META);
        let Ok(text) = std::fs::read_to_string(&path) else { return Ok(None) };
        Ok(serde_json::from_str(&text).ok())
    }

    /// Removes the native analysis of `id` (one made from a file the clip no longer reads).
    pub fn forget(&self, id: &str) -> Result<(), String> {
        let path = self.dir(id)?.join(MOTION_FILE);
        match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("{}: {e}", path.display())),
            _ => Ok(()),
        }
    }

    /// Writes an analysis (atomically: a partial file never replaces a finished one).
    pub fn save(&self, id: &str, motion: &Motion) -> Result<(), String> {
        let dir = self.dir(id)?;
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let unique = format!("{MOTION_FILE}.{}-{:?}.part", std::process::id(), std::thread::current().id());
        let partial = dir.join(unique.replace(['(', ')'], ""));
        let text = serde_json::to_string(motion).map_err(|e| e.to_string())?;
        std::fs::write(&partial, text).map_err(|e| format!("{}: {e}", partial.display()))?;
        std::fs::rename(&partial, dir.join(MOTION_FILE)).map_err(|e| {
            let _ = std::fs::remove_file(&partial);
            format!("{}: {e}", dir.display())
        })
    }
}

// ------------------------------------------------------------------------------- analysis

/// A grey picture, 0..1.
#[derive(Clone)]
struct Grey {
    w: usize,
    h: usize,
    v: Vec<f32>,
}

impl Grey {
    fn at(&self, x: usize, y: usize) -> f32 {
        self.v[y * self.w + x]
    }

    /// Twice the size (bilinear, sample centres kept): small pictures are analysed enlarged, so
    /// that enough blocks fit.
    fn double(&self) -> Grey {
        let (w, h) = (self.w * 2, self.h * 2);
        let mut v = Vec::with_capacity(w * h);
        for y in 0..h {
            let sy = ((y as f64 + 0.5) / 2.0 - 0.5).clamp(0.0, (self.h - 1) as f64);
            let (y0, fy) = (sy.floor() as usize, (sy - sy.floor()) as f32);
            let y1 = (y0 + 1).min(self.h - 1);
            for x in 0..w {
                let sx = ((x as f64 + 0.5) / 2.0 - 0.5).clamp(0.0, (self.w - 1) as f64);
                let (x0, fx) = (sx.floor() as usize, (sx - sx.floor()) as f32);
                let x1 = (x0 + 1).min(self.w - 1);
                let top = self.at(x0, y0) * (1.0 - fx) + self.at(x1, y0) * fx;
                let bottom = self.at(x0, y1) * (1.0 - fx) + self.at(x1, y1) * fx;
                v.push(top * (1.0 - fy) + bottom * fy);
            }
        }
        Grey { w, h, v }
    }

    fn half(&self) -> Grey {
        let (w, h) = (self.w / 2, self.h / 2);
        let mut v = Vec::with_capacity(w * h);
        for y in 0..h {
            for x in 0..w {
                let s = self.at(2 * x, 2 * y)
                    + self.at(2 * x + 1, 2 * y)
                    + self.at(2 * x, 2 * y + 1)
                    + self.at(2 * x + 1, 2 * y + 1);
                v.push(s * 0.25);
            }
        }
        Grey { w, h, v }
    }
}

/// A frame's luma (R'G'B': ¼R + ½G + ¼B) reduced by `k` in each direction (box mean).
fn grey(frame: &VideoFrame, k: u32) -> Result<Grey, String> {
    let frame = frame.to_cpu().map_err(|e| e.to_string())?;
    let layout = &frame.layout;
    let max = |c: usize| ((1u64 << layout.components[c].depth) - 1) as f32;
    let (w, h) = ((frame.width / k) as usize, (frame.height / k) as usize);
    if w < 8 || h < 8 {
        return Err("The picture is too small to stabilize".into());
    }
    let rgb = layout.family == splice_media::Family::Rgb;
    let luma0 = layout.components[0];
    let fast = !rgb && luma0.shift == 0 && layout.planes[luma0.plane as usize].channels == 1;
    let bytes = layout.planes[luma0.plane as usize].bytes_per_sample as usize;
    let mut v = vec![0.0f32; w * h];
    let scale = 1.0 / (k * k) as f32;
    if fast {
        let plane = frame.plane(luma0.plane as usize).ok_or("no luma plane")?;
        let m = max(0);
        for y in 0..h {
            for yy in 0..k {
                let row = plane.row(y as u32 * k + yy);
                for x in 0..w {
                    let mut s = 0u32;
                    for xx in 0..k as usize {
                        let i = x * k as usize + xx;
                        s += if bytes == 2 {
                            u16::from_le_bytes([row[2 * i], row[2 * i + 1]]) as u32
                        } else {
                            row[i] as u32
                        };
                    }
                    v[y * w + x] += s as f32 / m * scale;
                }
            }
        }
    } else {
        for y in 0..h {
            for x in 0..w {
                let mut s = 0.0f32;
                for yy in 0..k {
                    for xx in 0..k {
                        let (px, py) = (x as u32 * k + xx, y as u32 * k + yy);
                        s += if rgb {
                            0.25 * frame.sample(0, px, py) as f32 / max(0)
                                + 0.5 * frame.sample(1, px, py) as f32 / max(1)
                                + 0.25 * frame.sample(2, px, py) as f32 / max(2)
                        } else {
                            frame.sample(0, px, py) as f32 / max(0)
                        };
                    }
                }
                v[y * w + x] = s * scale;
            }
        }
    }
    Ok(Grey { w, h, v })
}

fn pyramid(g: Grey) -> Vec<Grey> {
    let mut levels = vec![g];
    while levels.len() < 6 {
        let last = levels.last().expect("one");
        if last.w < 128 || last.h < 72 {
            break;
        }
        let next = last.half();
        levels.push(next);
    }
    levels
}

/// Mean absolute difference of `a` and `b` shifted by (dx, dy) (b at x + dx), on every `step`-th
/// pixel of the overlap inside the rectangle; `None` when the overlap is under a quarter of it.
#[allow(clippy::too_many_arguments)]
fn cost(a: &Grey, b: &Grey, dx: i32, dy: i32, x0: i32, y0: i32, x1: i32, y1: i32, step: usize) -> Option<f32> {
    let lx = x0.max(-dx).max(0);
    let ly = y0.max(-dy).max(0);
    let hx = x1.min(b.w as i32 - dx).min(a.w as i32);
    let hy = y1.min(b.h as i32 - dy).min(a.h as i32);
    if hx <= lx || hy <= ly || ((hx - lx) * (hy - ly)) * 4 < (x1 - x0) * (y1 - y0) {
        return None;
    }
    let mut s = 0.0f32;
    let mut n = 0u32;
    let mut y = ly;
    while y < hy {
        let ra = y as usize * a.w;
        let rb = (y + dy) as usize * b.w;
        let mut x = lx;
        while x < hx {
            s += (a.v[ra + x as usize] - b.v[rb + (x + dx) as usize]).abs();
            n += 1;
            x += step as i32;
        }
        y += step as i32;
    }
    (n > 0).then(|| s / n as f32)
}

/// The best whole-pixel shift in `[c − r, c + r]²` for the rectangle, with the costs around it.
#[allow(clippy::too_many_arguments)]
fn search(
    a: &Grey,
    b: &Grey,
    cx: i32,
    cy: i32,
    r: i32,
    rect: (i32, i32, i32, i32),
    step: usize,
) -> Option<((i32, i32), f32)> {
    let mut best: Option<((i32, i32), f32)> = None;
    for dy in cy - r..=cy + r {
        for dx in cx - r..=cx + r {
            if let Some(c) = cost(a, b, dx, dy, rect.0, rect.1, rect.2, rect.3, step)
                && best.is_none_or(|(_, bc)| c < bc)
            {
                best = Some(((dx, dy), c));
            }
        }
    }
    best
}

/// One step: where `a`'s content moved in `b` (dx, dy in pixels of level 0, angle), searched
/// around `guess` when one is given (the tripod pass), else from scratch.
///
/// The camera's motion is what most of the picture agrees on. The whole-pixel shift is found
/// first (mean absolute difference over a fixed central region, coarse to fine); then blocks on a
/// grid are matched around it. A block whose match is unique in both directions (a corner,
/// texture) says where it went; a block on a straight edge (vertical bars) says only how far it
/// went across the edge. The motion most blocks agree with (within a pixel, each in the
/// direction it can tell) wins, so objects moving on their own are outliers, and a translation
/// plus rotation is fitted to the blocks that agree.
fn step(a: &[Grey], b: &[Grey], guesses: &[(f64, f64)]) -> ([f64; 3], bool, bool) {
    let (m, sure, spread, _) = step_votes(a, b, guesses);
    (m, sure, spread)
}

/// [`step`], and the share of all blocks that agree with the answer.
fn step_votes(a: &[Grey], b: &[Grey], guesses: &[(f64, f64)]) -> ([f64; 3], bool, bool, f64) {
    // Where to look: the guesses (the tripod pass: where the steps put the frame, and where the
    // last frame was), and a search from scratch.
    let mut starts: Vec<(i32, i32)> = guesses.iter().map(|g| (g.0.round() as i32, g.1.round() as i32)).collect();
    starts.dedup();
    let reach_extra = if guesses.is_empty() { 0 } else { 4 };
    let mut best: Option<([f64; 3], usize, bool, f64)> = None;
    let mut searched = false;
    let mut i = 0;
    loop {
        if i == starts.len() {
            // From scratch, unless a start already has a clear majority of the blocks.
            if searched || best.is_some_and(|(_, v, _, _)| v >= 50) {
                break;
            }
            searched = true;
            match coarse(a, b) {
                Some(c) if !starts.contains(&c) => starts.push(c),
                _ => break,
            }
        }
        if let Some((p, votes, spread, share)) = attempt(a, b, starts[i], reach_extra)
            && best.is_none_or(|(_, v, _, _)| votes > v)
        {
            best = Some((p, votes, spread, share));
        }
        i += 1;
    }
    let Some(&fallback) = starts.last() else { return ([0.0; 3], false, false, 0.0) };
    match best {
        Some((p, _, spread, share)) => (p, true, spread, share),
        None => ([fallback.0 as f64, fallback.1 as f64, 0.0], false, false, 0.0),
    }
}

/// Blocks matched around `(x, y)`, and the motion most of them agree with (and how many do).
/// And whether the blocks that agree spread over the picture ([`spread_over`]).
fn attempt(a: &[Grey], b: &[Grey], (x, y): (i32, i32), reach_extra: i32) -> Option<([f64; 3], usize, bool, f64)> {
    let (a0, b0) = (&a[0], &b[0]);
    let half_size = a.get(1).zip(b.get(1));
    let (w, h) = (a0.w as i32, a0.h as i32);
    let half = (w.min(h) / 22).max(6);
    let reach = (w.min(h) / 24).max(6) + reach_extra;
    let (nx, ny) = (14, 9);
    let margin = half + reach + x.abs().max(y.abs()) + 2;
    let mut fields: Vec<Field> = Vec::new();
    if w - 2 * margin >= 16 && h - 2 * margin >= 16 {
        for j in 0..ny {
            for i in 0..nx {
                let cx = margin + (w - 2 * margin) * (2 * i + 1) / (2 * nx);
                let cy = margin + (h - 2 * margin) * (2 * j + 1) / (2 * ny);
                if let Some(f) = field(a0, b0, half_size, (cx, cy), half, (x, y), reach) {
                    fields.push(f);
                }
            }
        }
    }
    let centre = (w as f64 / 2.0, h as f64 / 2.0);
    let (p, votes) = consensus(&fields, centre)?;
    let agree: Vec<(f64, f64)> = fields.iter().filter(|f| disagreement(f, &p, centre) <= 1.0).map(|f| f.at).collect();
    let share = votes as f64 / (nx * ny) as f64;
    Some((p, votes, crate::track::spread_over(&agree, w as f64, h as f64), share))
}

/// The whole-pixel shift from scratch: coarse to fine over the pyramid.
fn coarse(a: &[Grey], b: &[Grey]) -> Option<(i32, i32)> {
    let top = a.len() - 1;
    let (tw, th) = (a[top].w as i32, a[top].h as i32);
    let r = (tw.min(th) / 4).max(4);
    // Every candidate is compared over the same central region (a region that shrank with the
    // shift favoured shifts that pushed changing parts, a timecode, off the edge).
    let ((mut x, mut y), _) = search(&a[top], &b[top], 0, 0, r, (r, r, tw - r, th - r), 1)?;
    for level in (0..top).rev() {
        let (w, h) = (a[level].w as i32, a[level].h as i32);
        let step = if w > 480 { 2 } else { 1 };
        let m = (2 * x).abs().max((2 * y).abs()) + 3;
        if w - 2 * m < 16 || h - 2 * m < 16 {
            (x, y) = (x * 2, y * 2);
            continue;
        }
        (x, y) = match search(&a[level], &b[level], x * 2, y * 2, 3, (m, m, w - m, h - m), step) {
            Some((best, _)) => best,
            None => (x * 2, y * 2),
        };
    }
    Some((x, y))
}

/// A block's motion.
struct Field {
    at: (f64, f64),
    v: (f64, f64),
    /// `None`: sure in both directions; `Some(n)`: sure only along the unit vector `n` (an edge).
    normal: Option<(f64, f64)>,
}

/// Matches the block of half-size `half` at `c` within `reach` of `around`.
/// The search runs at half size first (when there is a half-size level) and is refined by ±2
/// pixels at full size.
fn field(
    a: &Grey,
    b: &Grey,
    half_size: Option<(&Grey, &Grey)>,
    c: (i32, i32),
    half: i32,
    around: (i32, i32),
    reach: i32,
) -> Option<Field> {
    let rect = (c.0 - half, c.1 - half, c.0 + half, c.1 + half);
    let ((bx, by), _) = match half_size {
        Some((a1, b1)) => {
            let r1 = (rect.0 / 2, rect.1 / 2, rect.2 / 2, rect.3 / 2);
            let ((hx, hy), _) = search(a1, b1, around.0 / 2, around.1 / 2, reach / 2 + 1, r1, 1)?;
            search(a, b, hx * 2, hy * 2, 2, rect, 2)?
        }
        None => search(a, b, around.0, around.1, reach, rect, 2)?,
    };
    let ((fx, fy), c0) = search(a, b, bx, by, 1, rect, 1)?;
    let cost_at =
        |dx: i32, dy: i32| cost(a, b, fx + dx, fy + dy, rect.0, rect.1, rect.2, rect.3, 1).unwrap_or(c0) as f64;
    let c0 = c0 as f64;
    let (cxx, cyy) = (cost_at(1, 0) + cost_at(-1, 0) - 2.0 * c0, cost_at(0, 1) + cost_at(0, -1) - 2.0 * c0);
    let cxy = (cost_at(1, 1) + cost_at(-1, -1) - cost_at(1, -1) - cost_at(-1, 1)) / 4.0;
    // The curvatures of the cost around its minimum, and the direction of the stronger one.
    let root = ((cxx - cyy).powi(2) + 4.0 * cxy * cxy).sqrt();
    let (least, most) = (0.5 * (cxx + cyy - root), 0.5 * (cxx + cyy + root));
    if most <= 1e-4 {
        return None;
    }
    let sub = |l: f64, r: f64, k: f64| if k > 1e-12 { (0.5 * (l - r) / k).clamp(-0.5, 0.5) } else { 0.0 };
    let v = (fx as f64 + sub(cost_at(-1, 0), cost_at(1, 0), cxx), fy as f64 + sub(cost_at(0, -1), cost_at(0, 1), cyy));
    let normal = if least >= 0.15 * most {
        None
    } else {
        // The eigenvector of the larger curvature.
        let (nx, ny) = if cxy.abs() > 1e-12 {
            (most - cyy, cxy)
        } else if cxx >= cyy {
            (1.0, 0.0)
        } else {
            (0.0, 1.0)
        };
        let l = nx.hypot(ny);
        Some((nx / l, ny / l))
    };
    Some(Field { at: (c.0 as f64, c.1 as f64), v, normal })
}

/// How far `p` (tx, ty, angle about `c`) is from what a block saw, in the directions it can tell.
fn disagreement(f: &Field, p: &[f64; 3], c: (f64, f64)) -> f64 {
    let (px, py) = (-(f.at.1 - c.1), f.at.0 - c.0);
    let (ex, ey) = (f.v.0 - p[0] - p[2] * px, f.v.1 - p[1] - p[2] * py);
    match f.normal {
        None => ex.hypot(ey),
        Some((nx, ny)) => (ex * nx + ey * ny).abs(),
    }
}

/// The motion most blocks agree with (within a pixel), refitted to them as translation and
/// rotation about `c` (v ≈ t + a·(−(y − cy), x − cx)), with the number of blocks that agree;
/// `None` without three sure blocks.
fn consensus(fields: &[Field], c: (f64, f64)) -> Option<([f64; 3], usize)> {
    if fields.iter().filter(|f| f.normal.is_none()).count() < 3 {
        return None;
    }
    let votes = |p: &[f64; 3]| fields.iter().filter(|f| disagreement(f, p, c) <= 1.0).count();
    let mut best: Option<(usize, [f64; 3])> = None;
    for f in fields.iter().filter(|f| f.normal.is_none()) {
        let p = [f.v.0, f.v.1, 0.0];
        let n = votes(&p);
        if best.is_none_or(|(m, _)| n > m) {
            best = Some((n, p));
        }
    }
    let (_, mut p) = best?;
    for _ in 0..3 {
        let used: Vec<&Field> = fields.iter().filter(|f| disagreement(f, &p, c) <= 1.0).collect();
        if used.iter().filter(|f| f.normal.is_none()).count() < 2 {
            break;
        }
        let mut m = [[0.0f64; 3]; 3];
        let mut r = [0.0f64; 3];
        for f in &used {
            let (px, py) = (-(f.at.1 - c.1), f.at.0 - c.0);
            let rows: Vec<([f64; 3], f64)> = match f.normal {
                None => vec![([1.0, 0.0, px], f.v.0), ([0.0, 1.0, py], f.v.1)],
                Some((nx, ny)) => vec![([nx, ny, nx * px + ny * py], nx * f.v.0 + ny * f.v.1)],
            };
            for (row, v) in rows {
                for i in 0..3 {
                    for j in 0..3 {
                        m[i][j] += row[i] * row[j];
                    }
                    r[i] += row[i] * v;
                }
            }
        }
        // Blocks all in a line say little about rotation: a little damping keeps it near 0.
        m[2][2] += 1e-6 * (c.0 * c.0 + c.1 * c.1) * used.len() as f64;
        match solve3(m, r) {
            Some(q) => p = q,
            None => break,
        }
    }
    Some((p, votes(&p)))
}

fn solve3(m: [[f64; 3]; 3], r: [f64; 3]) -> Option<[f64; 3]> {
    let det = |m: &[[f64; 3]; 3]| {
        m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1]) - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
            + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0])
    };
    let d = det(&m);
    if d.abs() < 1e-9 {
        return None;
    }
    let mut out = [0.0; 3];
    for (k, o) in out.iter_mut().enumerate() {
        let mut mk = m;
        for i in 0..3 {
            mk[i][k] = r[i];
        }
        *o = det(&mk) / d;
    }
    Some(out)
}

/// Tracks that must be followed into a frame for the features to be taken over the blocks.
const MIN_TRACKED: usize = 30;
/// The share of all blocks that must agree, spread over the picture, for the blocks to be taken.
const BLOCK_SHARE: f64 = 0.1;

/// How far an analysis has got; returning `false` from it stops the analysis.
pub type Progress<'a> = &'a mut dyn FnMut(usize, usize) -> bool;

/// Analyses `path` from the frame on screen at `source_in` to the last frame starting before
/// `source_out` (seconds on the container's clock). `progress(done, total)` is called after each
/// frame; returning `false` cancels (the error is [`CANCELLED`]).
pub fn analyze(path: &Path, source_in: f64, source_out: f64, progress: Progress<'_>) -> Result<Motion, String> {
    if !(source_in.is_finite() && source_out.is_finite()) || source_out <= source_in || source_in < 0.0 {
        return Err("Invalid stabilization source range".into());
    }
    if source_out - source_in > MAX_RANGE_SECONDS {
        return Err(TOO_LONG.into());
    }
    if splice_raw::vendor::detect(path).is_some() {
        // Motion analysis reads the file as FFmpeg decodes it, not the developed RAW picture (the
        // reference's refusal and words).
        return Err(splice_model::validate::features::STABILIZE_RAW.into());
    }
    let file = FileIdentity::of(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut dec = VideoDecoder::open(path, &VideoOptions::default()).map_err(|e| e.to_string())?;
    let start = dec.info().start_offset.to_f64();
    let index = dec.index().clone();
    let time_of = |n: usize| start + index.time_of(index.pts[n]).to_f64();
    if index.is_empty() {
        return Err(TOO_SHORT.into());
    }
    let at = |t: f64| Rational::from_f64_with_den((t - start).max(0.0), 1_000_000_000);
    // The frame on screen at the In point (or the first one after it, if the picture starts
    // later), to the last one starting before the Out point.
    let mut first = index.frame_at(at(source_in + 1e-9));
    if time_of(first) > source_in + 1e-9 && first > 0 {
        first -= 1;
    }
    let mut last = index.frame_at(at(source_out - 1e-6));
    while last > first && time_of(last) >= source_out - 1e-6 {
        last -= 1;
    }
    if last <= first {
        return Err(TOO_SHORT.into());
    }
    let total = last - first + 1;
    let (width, height) = (dec.info().width, dec.info().height);
    let k = width.div_ceil(ANALYSIS_WIDTH).max(1);
    let scale = k as f64;
    let mut steps = Vec::with_capacity(total);
    let mut tripod = Vec::with_capacity(total);
    // Two estimates each frame: tracked features (`track`) and blocks matched over the whole
    // picture. The features where their inliers cover the picture and the picture is clean; the
    // blocks where the frame has little texture or much grain (few well-matched features: a dim
    // room), when the blocks that agree spread over the picture; else no motion.
    let mut previous: Option<Vec<Grey>> = None;
    let mut reference: Option<Vec<Grey>> = None;
    let mut tracker: Option<crate::track::Tracker> = None;
    let mut estimator = String::with_capacity(2 * total);
    let mut blocks_history: Vec<bool> = Vec::new();
    let mut blocks_were_strong = true;
    let mut pose_were_strong = true;
    let mut pose_history: Vec<bool> = Vec::new();
    let mut pose = [0.0f64; 3];
    let mut pose_sure = true;
    let mut frame = dec.seek_frame(first as u64).map_err(|e| e.to_string())?;
    for n in 0..total {
        if n > 0 {
            frame = match dec.next_frame().map_err(|e| e.to_string())? {
                Some(f) => f,
                None => break,
            };
        }
        let g = grey(&frame, k)?;
        // The blocks work on pictures under 480 across at twice their size; their answers are
        // brought back to the picture's own pixels (`d`).
        let d = if width < 480 { 2.0 } else { 1.0 };
        let levels = pyramid(if width < 480 { g.double() } else { Grey { w: g.w, h: g.h, v: g.v.clone() } });
        let by_blocks = previous.as_ref().map(|p| {
            let (m, sure, spread, share) = step_votes(p, &levels, &[]);
            if std::env::var_os("SPLICE_DIAG").is_some() {
                eprintln!("BLOCKS {:?} sure {sure} spread {spread} share {share:.2}", m.map(|v| (v * 10.0).round() / 10.0));
            }
            ([m[0] / d, m[1] / d, m[2]], sure, spread && share >= BLOCK_SHARE)
        });
        // The tracks start looking where the blocks put the frame (a big shake on a small
        // picture), else where they were.
        let guess = match by_blocks {
            Some((m, true, _)) => (m[0], m[1]),
            _ => (0.0, 0.0),
        };
        let t = tracker.get_or_insert_with(|| crate::track::Tracker::new(g.w, g.h));
        let measured = t.measure(crate::track::Img { w: g.w, h: g.h, v: g.v }, guess);
        let features_strong = measured.step_sure && measured.tracked >= MIN_TRACKED;
        // The blocks are taken when they are strong this frame and were the frame before (blocks
        // spread over a plain wall by chance now and then, never for long), or when the features
        // are strong too and agree with them within a pixel (then the blocks are the finer).
        // (Hysteresis: blocks strong in two of the last three frames carry a frame where they
        // are sure but not spread.)
        let blocks_strong = matches!(by_blocks, Some((_, true, true)));
        let agree = |a: &[f64; 3], b: &[f64; 3]| (a[0] - b[0]).hypot(a[1] - b[1]) <= 1.0;
        let lately = blocks_history.iter().filter(|&&x| x).count() >= 2;
        // The features saying clearly that the camera is still outweigh blocks that disagree (a
        // person walking past: the blocks follow the person).
        let features_still = features_strong && measured.step == [0.0; 3];
        let (mut s, sure, which) = match by_blocks {
            None => ([0.0; 3], true, '-'),
            Some((m, _, _)) if features_still && !agree(&m, &measured.step) => (measured.step, true, 'f'),
            Some((m, true, true))
                if blocks_were_strong || (features_strong && agree(&m, &measured.step)) =>
            {
                (m, true, 'b')
            }
            Some(_) if features_strong => (measured.step, true, 'f'),
            Some((m, true, _)) if lately => (m, true, 'b'),
            Some(_) => ([0.0; 3], false, 'n'),
        };
        if by_blocks.is_some() {
            blocks_were_strong = blocks_strong;
            blocks_history.push(blocks_strong && which == 'b');
            if blocks_history.len() > 3 {
                blocks_history.remove(0);
            }
        }
        estimator.push(which);
        // Against the first frame, from where the steps put it.
        let (rx, ry) = rotate(s[2], pose[0], pose[1]);
        let predicted = [rx + s[0], ry + s[1], pose[2] + s[2]];
        // (`s` and `pose` are in the analysis picture's pixels until they are stored.)
        let pose_strong = measured.pose_sure && measured.tracked >= MIN_TRACKED;
        let (direct, direct_sure, which) = if reference.is_none() {
            ([0.0; 3], true, '-')
        } else {
            let r = reference.as_ref().expect("a reference after the first frame");
            let (m, sure, spread, share) =
                step_votes(r, &levels, &[(predicted[0] * d, predicted[1] * d), (pose[0] * d, pose[1] * d)]);
            let m = [m[0] / d, m[1] / d, m[2]];
            let strong = sure && spread && share >= BLOCK_SHARE;
            // Of the two, the one nearer where the steps put the frame (over a long pan the blocks
            // lose the first frame; past an object both hold); the blocks' alone only when they
            // were strong the frame before too; else where the steps put the frame.
            let off = |a: &[f64; 3]| (a[0] - predicted[0]).hypot(a[1] - predicted[1]);
            let was = pose_were_strong;
            pose_were_strong = strong;
            let lately = pose_history.iter().filter(|&&x| x).count() >= 2;
            let chosen = if pose_strong && strong && off(&m) <= off(&measured.pose) {
                (m, true, 'b')
            } else if pose_strong {
                (measured.pose, true, 'f')
            } else if (strong && was) || (sure && lately) {
                (m, true, 'b')
            } else {
                ([0.0; 3], false, 'n')
            };
            pose_history.push(strong && chosen.2 == 'b');
            if pose_history.len() > 3 {
                pose_history.remove(0);
            }
            chosen
        };
        estimator.push(which);
        if !sure && direct_sure && pose_sure {
            // The step from the two frames' places against the first frame.
            let da = direct[2] - pose[2];
            let (qx, qy) = rotate(da, pose[0], pose[1]);
            s = [direct[0] - qx, direct[1] - qy, da];
        }
        pose = if direct_sure { direct } else { predicted };
        pose_sure = direct_sure;
        t.commit(&pose);
        steps.push([s[0] * scale, s[1] * scale, s[2]]);
        tripod.push([pose[0] * scale, pose[1] * scale, pose[2]]);
        if reference.is_none() {
            reference = Some(levels.clone());
        }
        previous = Some(levels);
        if !progress(n + 1, total) {
            return Err(CANCELLED.into());
        }
    }
    if steps.len() < 2 {
        return Err(TOO_SHORT.into());
    }
    let at160 = 160.0 / width as f64;
    let shake = steps[1..].iter().map(|s| (s[0].abs() + s[1].abs()) * at160).sum::<f64>() / (steps.len() - 1) as f64;
    Ok(Motion {
        version: VERSION,
        file,
        width,
        height,
        first: first as u64,
        source: [source_in, source_out],
        offset: time_of(first),
        steps,
        tripod,
        shake,
        estimator,
    })
}

// ------------------------------------------------------------------------------- transforms

/// A camera position: rotation about the centre and the centre's displacement.
#[derive(Clone, Copy, Debug, Default)]
struct Pose {
    angle: f64,
    dx: f64,
    dy: f64,
}

fn rotate(a: f64, x: f64, y: f64) -> (f64, f64) {
    let (s, c) = a.sin_cos();
    (c * x - s * y, s * x + c * y)
}

fn gaussian(values: &[f64], s: f64) -> Vec<f64> {
    let r = s.round().max(1.0) as isize;
    let sigma = (s / 2.0).max(0.5);
    let weights: Vec<f64> = (-r..=r).map(|i| (-(i * i) as f64 / (2.0 * sigma * sigma)).exp()).collect();
    (0..values.len() as isize)
        .map(|i| {
            let (mut sum, mut total) = (0.0, 0.0);
            for (k, w) in (-r..=r).zip(&weights) {
                let j = i + k;
                if j >= 0 && (j as usize) < values.len() {
                    sum += w * values[j as usize];
                    total += w;
                }
            }
            sum / total
        })
        .collect()
}

/// The transform of each analysed frame: stabilised picture pixels → source pixels, for a
/// `width`×`height` picture (the motion's own size, or another one: a proxy, scaled).
pub fn transforms(m: &Motion, s: &Settings, width: u32, height: u32) -> Vec<Affine> {
    if m.steps.is_empty() || m.width == 0 || m.height == 0 {
        return Vec::new();
    }
    let (kx, ky) = (width as f64 / m.width.max(1) as f64, height as f64 / m.height.max(1) as f64);
    let (w, h) = (m.width as f64, m.height as f64);
    let c = (w / 2.0, h / 2.0);
    // The camera's path: frame 0's content is at `pose` in frame i.
    let mut path = Vec::with_capacity(m.steps.len());
    if s.tripod && m.tripod.len() == m.steps.len() {
        path.extend(m.tripod.iter().map(|t| Pose { angle: t[2], dx: t[0], dy: t[1] }));
    } else {
        let mut p = Pose::default();
        for (i, st) in m.steps.iter().enumerate() {
            if i > 0 {
                let (rx, ry) = rotate(st[2], p.dx, p.dy);
                p = Pose { angle: p.angle + st[2], dx: rx + st[0], dy: ry + st[1] };
            }
            path.push(p);
        }
    }
    let smooth: Vec<Pose> = if s.tripod {
        vec![Pose::default(); path.len()]
    } else {
        let a = gaussian(&path.iter().map(|p| p.angle).collect::<Vec<_>>(), s.smoothing);
        let x = gaussian(&path.iter().map(|p| p.dx).collect::<Vec<_>>(), s.smoothing);
        let y = gaussian(&path.iter().map(|p| p.dy).collect::<Vec<_>>(), s.smoothing);
        (0..path.len()).map(|i| Pose { angle: a[i], dx: x[i], dy: y[i] }).collect()
    };
    // inner(x) = R(A − Ā)(x − c − D̄) + c + D: the stabilised picture shows the source where the
    // smoothed path puts it. The correction's shift (source → picture, at the centre) is
    // R(Ā − A)(−D) + D̄; with a largest shift, D̄ is moved so that it stays inside it.
    let corrections: Vec<(f64, f64, f64)> = path
        .iter()
        .zip(&smooth)
        .map(|(p, q)| {
            let delta = p.angle - q.angle;
            let mut target = (q.dx, q.dy);
            if s.max_shift >= 0.0 {
                let (rx, ry) = rotate(-delta, -p.dx, -p.dy);
                let shift = (rx + q.dx, ry + q.dy);
                let clamped = (shift.0.clamp(-s.max_shift, s.max_shift), shift.1.clamp(-s.max_shift, s.max_shift));
                target = (clamped.0 - rx, clamped.1 - ry);
            }
            (delta, target.0, target.1)
        })
        .collect();
    let inner = |i: usize, z: f64| {
        let (delta, tx, ty) = corrections[i];
        let p = path[i];
        let (sn, cs) = delta.sin_cos();
        // x → c + (x − c) / z → R(δ)(· − c − D̄) + c + D.
        let zoom = Affine { a: 1.0 / z, b: 0.0, c: c.0 - c.0 / z, d: 0.0, e: 1.0 / z, f: c.1 - c.1 / z };
        let rot = Affine {
            a: cs,
            b: -sn,
            c: c.0 + p.dx - (cs * (c.0 + tx) - sn * (c.1 + ty)),
            d: sn,
            e: cs,
            f: c.1 + p.dy - (sn * (c.0 + tx) + cs * (c.1 + ty)),
        };
        zoom.then(rot)
    };
    // The zoom a frame needs to show no black: its picture's corners inside the source.
    let need = |i: usize| {
        let inside = |z: f64| {
            let t = inner(i, z);
            [(0.0, 0.0), (w, 0.0), (0.0, h), (w, h)].iter().all(|&(x, y)| {
                let (sx, sy) = t.apply(x, y);
                sx >= -1e-6 && sy >= -1e-6 && sx <= w + 1e-6 && sy <= h + 1e-6
            })
        };
        if inside(1.0) {
            return 1.0;
        }
        let (mut lo, mut hi) = (1.0f64, 4.0f64);
        if !inside(hi) {
            return hi;
        }
        for _ in 0..40 {
            let mid = 0.5 * (lo + hi);
            if inside(mid) { hi = mid } else { lo = mid }
        }
        hi
    };
    let n = path.len();
    // vidstab's zoom: percent added to the automatic zoom (itself a percent), the source read at
    // 1 − zoom/100 of its size about the centre: +50 % magnifies twice, −50 % to two thirds.
    let magnify = |automatic: f64| {
        let percent = 100.0 * (1.0 - 1.0 / automatic.max(1e-6)) + s.zoom;
        1.0 / (1.0 - percent / 100.0).max(0.01)
    };
    let zooms: Vec<f64> = match s.auto_zoom {
        1 => {
            let mut needs: Vec<f64> = (0..n).map(need).collect();
            needs.sort_by(f64::total_cmp);
            let z = needs[((n - 1) as f64 * 0.9).round() as usize];
            vec![z; n]
        }
        2 => {
            let needs: Vec<f64> = (0..n).map(need).collect();
            let r = s.smoothing.round().max(1.0) as usize;
            let widest: Vec<f64> = (0..n)
                .map(|i| needs[i.saturating_sub(r)..(i + r + 1).min(n)].iter().copied().fold(1.0, f64::max))
                .collect();
            gaussian(&widest, s.smoothing)
        }
        _ => vec![1.0; n],
    };
    let to = Affine::scale(1.0 / kx, 1.0 / ky);
    let back = Affine::scale(kx, ky);
    (0..n).map(|i| to.then(inner(i, magnify(zooms[i]))).then(back)).collect()
}

/// The share of a `w`×`h` stabilised picture that shows the source through `inner` (the rest is
/// black): the exact area of the picture whose source position lies inside the source (the
/// source rectangle taken back through `inner`, clipped to the picture).
pub fn shown(inner: &Affine, w: u32, h: u32) -> f64 {
    let (fw, fh) = (w as f64, h as f64);
    let Some(back) = inner.inverse() else { return 0.0 };
    let mut poly: Vec<(f64, f64)> =
        [(0.0, 0.0), (fw, 0.0), (fw, fh), (0.0, fh)].iter().map(|&(x, y)| back.apply(x, y)).collect();
    // Sutherland–Hodgman against the picture's four edges.
    // How far inside edge `e` (left, right, top, bottom) a point is.
    let inside = |e: usize, p: &(f64, f64)| match e {
        0 => p.0,
        1 => fw - p.0,
        2 => p.1,
        _ => fh - p.1,
    };
    for e in 0..4 {
        let mut out = Vec::with_capacity(poly.len() + 4);
        for k in 0..poly.len() {
            let (a, b) = (poly[k], poly[(k + 1) % poly.len()]);
            let (da, db) = (inside(e, &a), inside(e, &b));
            if da >= 0.0 {
                out.push(a);
            }
            if (da >= 0.0) != (db >= 0.0) {
                let t = da / (da - db);
                out.push((a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t));
            }
        }
        poly = out;
        if poly.is_empty() {
            return 0.0;
        }
    }
    let twice: f64 = (0..poly.len())
        .map(|k| {
            let (a, b) = (poly[k], poly[(k + 1) % poly.len()]);
            a.0 * b.1 - b.0 * a.1
        })
        .sum();
    (twice.abs() / 2.0 / (fw * fh)).clamp(0.0, 1.0)
}

// ------------------------------------------------------------------------------- jobs

/// An analysis's state.
#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    Running {
        progress: f64,
    },
    Done {
        frames: usize,
        source: [f64; 2],
        offset: f64,
        shake: f64,
    },
    Failed(String),
    Cancelled,
    /// Neither running nor on disk.
    Unknown,
}

struct Job {
    cancel: AtomicBool,
    /// `f64` bits of the progress, 0..1.
    progress: AtomicU64,
    /// Set once, when the analysis thread has finished everything (saved, or removed what it
    /// wrote); `ended` wakes every caller waiting for it.
    outcome: Mutex<Option<Result<(), String>>>,
    ended: std::sync::Condvar,
}

impl Job {
    /// Blocks until the analysis has ended (every caller sees the same outcome).
    fn wait(&self) {
        let mut outcome = self.outcome.lock().unwrap_or_else(|e| e.into_inner());
        while outcome.is_none() {
            outcome = self.ended.wait(outcome).unwrap_or_else(|e| e.into_inner());
        }
    }
}

/// Background analyses (one per analysis id), for the application: start, ask, cancel.
pub struct Stabilizer {
    store: Store,
    jobs: Mutex<HashMap<String, Arc<Job>>>,
}

impl Stabilizer {
    pub fn new(store: Store) -> Arc<Stabilizer> {
        Arc::new(Stabilizer { store, jobs: Mutex::new(HashMap::new()) })
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    /// Starts analysing `path` over `[source_in, source_out)` (unless it is running or done) and
    /// returns its id.
    pub fn start(self: &Arc<Self>, path: &Path, source_in: f64, source_out: f64) -> Result<String, String> {
        if !(source_in.is_finite() && source_out.is_finite()) || source_out <= source_in || source_in < 0.0 {
            return Err("Invalid stabilization source range".into());
        }
        if source_out - source_in > MAX_RANGE_SECONDS {
            return Err(TOO_LONG.into());
        }
        let file = FileIdentity::of(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let id = analysis_id(&file, source_in, source_out);
        self.spawn(&id, path.to_path_buf(), source_in, source_out)?;
        Ok(id)
    }

    /// Analyses the range a reference analysis (`analysis.json` under `id`) names, under the
    /// same id.
    pub fn start_reference(self: &Arc<Self>, id: &str) -> Result<(), String> {
        let meta = self.store.reference(id)?.ok_or_else(|| MISSING.to_owned())?;
        self.spawn(id, PathBuf::from(&meta.path), meta.source[0], meta.source[1])
    }

    fn spawn(self: &Arc<Self>, id: &str, path: PathBuf, source_in: f64, source_out: f64) -> Result<(), String> {
        let mut jobs = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(j) = jobs.get(id)
            && j.outcome.lock().unwrap_or_else(|e| e.into_inner()).is_none()
        {
            return Ok(());
        }
        // A finished analysis is used while its record is whole and its file unchanged; one
        // that has gone (deleted, the file replaced) is analysed again.
        if self.store.load(id)?.is_some() {
            return Ok(());
        }
        let job = Arc::new(Job {
            cancel: AtomicBool::new(false),
            progress: AtomicU64::new(0f64.to_bits()),
            outcome: Mutex::new(None),
            ended: std::sync::Condvar::new(),
        });
        jobs.insert(id.to_owned(), job.clone());
        let (store, id2, j) = (self.store.clone(), id.to_owned(), job.clone());
        let handle = std::thread::Builder::new().name("splice-stabilize".into()).spawn(move || {
            let mut report = |done: usize, total: usize| {
                j.progress.store((done as f64 / total.max(1) as f64).min(0.99).to_bits(), Ordering::Relaxed);
                !j.cancel.load(Ordering::Relaxed)
            };
            // A panic inside the analysis still ends the job (waiters would otherwise wait forever).
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                analyze(&path, source_in, source_out, &mut report).and_then(|m| store.save(&id2, &m))
            }))
            .unwrap_or_else(|_| Err("Motion analysis failed unexpectedly: analyze the clip again".into()));
            *j.outcome.lock().unwrap_or_else(|e| e.into_inner()) = Some(result);
            j.ended.notify_all();
        });
        if let Err(e) = handle {
            // Nothing runs: no job is left waiting for an outcome that never comes.
            jobs.remove(id);
            return Err(format!("Motion analysis could not start: {e}"));
        }
        Ok(())
    }

    /// Whether an analysis this stabiliser ran has finished and been saved (no disk access).
    pub fn finished(&self, id: &str) -> bool {
        let job = self.jobs.lock().unwrap_or_else(|e| e.into_inner()).get(id).cloned();
        job.is_some_and(|j| matches!(*j.outcome.lock().unwrap_or_else(|e| e.into_inner()), Some(Ok(()))))
    }

    pub fn status(&self, id: &str) -> Status {
        let job = self.jobs.lock().unwrap_or_else(|e| e.into_inner()).get(id).cloned();
        if let Some(j) = &job {
            match &*j.outcome.lock().unwrap_or_else(|e| e.into_inner()) {
                None => return Status::Running { progress: f64::from_bits(j.progress.load(Ordering::Relaxed)) },
                Some(Err(e)) if e == CANCELLED => return Status::Cancelled,
                Some(Err(e)) => return Status::Failed(e.clone()),
                Some(Ok(())) => {}
            }
        }
        match self.store.load(id) {
            Ok(Some(m)) => Status::Done { frames: m.frames(), source: m.source, offset: m.offset, shake: m.shake },
            Ok(None) => Status::Unknown,
            Err(e) => Status::Failed(e),
        }
    }

    /// Stops a running analysis and waits until it has ended (nothing it wrote is left). A
    /// finished analysis is kept. Every caller, cancelling or waiting, sees the same outcome.
    pub fn cancel(&self, id: &str) -> Status {
        let job = self.jobs.lock().unwrap_or_else(|e| e.into_inner()).get(id).cloned();
        if let Some(j) = job {
            j.cancel.store(true, Ordering::Relaxed);
            j.wait();
        }
        self.status(id)
    }

    /// Waits for an analysis to end (any number of callers at once).
    pub fn wait(&self, id: &str) -> Status {
        let job = self.jobs.lock().unwrap_or_else(|e| e.into_inner()).get(id).cloned();
        if let Some(j) = job {
            j.wait();
        }
        self.status(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn motion(steps: Vec<[f64; 3]>) -> Motion {
        Motion {
            version: VERSION,
            file: FileIdentity { path: String::new(), size: 0, modified_ns: 0, node: 0 },
            width: 320,
            height: 192,
            first: 0,
            source: [0.0, 1.0],
            offset: 0.0,
            tripod: Vec::new(),
            steps,
            shake: 0.0,
        }
    }

    /// The review's case: a stationary 320×192 clip with a bright stripe at x 180–195, no
    /// automatic zoom. vidstab reads the source at 1 − zoom/100 of its size about the centre:
    /// +50 % shows the stripe at 200–231 (the reference export's own measurement); the earlier
    /// 1/(1 + zoom/100) showed it at 190–213. −50 % shows it at 173–183 here and 174–183 in the
    /// reference (its bicubic at a quarter-pixel boundary).
    #[test]
    fn manual_zoom_is_vidstabs() {
        let m = Motion { tripod: vec![[0.0; 3]; 10], ..motion(vec![[0.0; 3]; 10]) };
        let stripe = |zoom: f64| {
            let t = transforms(&m, &Settings { zoom, auto_zoom: 0, ..Default::default() }, 320, 192)[5];
            let bright: Vec<u32> = (0..320)
                .filter(|&x| {
                    let (sx, _) = t.apply(x as f64 + 0.5, 96.5);
                    (180.0..196.0).contains(&sx)
                })
                .collect();
            (bright[0], *bright.last().unwrap())
        };
        assert_eq!(stripe(0.0), (180, 195));
        assert_eq!(stripe(50.0), (200, 231));
        assert_eq!(stripe(-50.0), (173, 183));
    }

    /// A record with no frames (damaged or hand-edited) is not whole, is not loaded, and the
    /// transform of one returns nothing rather than panicking.
    #[test]
    fn empty_or_damaged_motion_is_refused_not_drawn() {
        let empty = Motion { steps: Vec::new(), tripod: Vec::new(), ..motion(Vec::new()) };
        assert!(!empty.is_whole());
        for auto_zoom in 0..=2 {
            assert!(transforms(&empty, &Settings { auto_zoom, ..Default::default() }, 320, 192).is_empty());
        }
        let dir = std::env::temp_dir().join(format!("splice-stab-unit-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("clip.bin");
        std::fs::write(&file, b"frames").unwrap();
        let store = Store::new(dir.join("store"));
        let id = "00112233445566778899aabbccddeeff";
        let whole =
            Motion { file: FileIdentity::of(&file).unwrap(), tripod: vec![[0.0; 3]; 3], ..motion(vec![[0.0; 3]; 3]) };
        store.save(id, &whole).unwrap();
        assert!(store.load(id).unwrap().is_some());
        for broken in [
            Motion { steps: Vec::new(), tripod: Vec::new(), ..whole.clone() },
            Motion { tripod: vec![[0.0; 3]; 2], ..whole.clone() },
            Motion { width: 0, ..whole.clone() },
            Motion { source: [1.0, 1.0], ..whole.clone() },
        ] {
            store.save(id, &broken).unwrap();
            assert!(store.load(id).unwrap().is_none(), "{broken:?}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A file rewritten in place with its size and modification time put back has another
    /// identity (Unix: the change time; Windows: `ChangeTime` with the volume's file index, as
    /// camera RAW stamps files), so its analysis is no longer used.
    #[test]
    fn a_file_rewritten_in_place_with_its_time_put_back_is_another_file() {
        let dir = std::env::temp_dir().join(format!("splice-stab-rewrite-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("clip.bin");
        std::fs::write(&file, [1u8; 64]).unwrap();
        let before = FileIdentity::of(&file).unwrap();
        let store = Store::new(dir.join("store"));
        let id = "0123456789abcdef0123456789abcdef";
        store
            .save(id, &Motion { file: before.clone(), tripod: vec![[0.0; 3]; 3], ..motion(vec![[0.0; 3]; 3]) })
            .unwrap();
        assert!(store.load(id).unwrap().is_some());
        let t = std::fs::metadata(&file).unwrap().modified().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(30));
        std::fs::write(&file, [2u8; 64]).unwrap();
        std::fs::File::options().write(true).open(&file).unwrap().set_modified(t).unwrap();
        let after = FileIdentity::of(&file).unwrap();
        assert_eq!((after.size, after.modified_ns), (before.size, before.modified_ns));
        assert_ne!(after, before, "an in-place rewrite is another file");
        assert!(store.load(id).unwrap().is_none(), "its analysis is not used");
        // A file whose identity cannot be read is an error (callers treat it as changed).
        assert!(FileIdentity::of(&dir.join("gone.bin")).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Settings are quantised as the reference passes them to vidstab, so one key is one
    /// transform (the review: a largest shift of 0.01 and of 0.49 shared a key, not a transform).
    #[test]
    fn equal_settings_keys_mean_equal_transforms() {
        let of = |max_shift: f64, zoom: f64| {
            Settings::of(&splice_model::schema::Stabilize {
                max_shift: Some(max_shift),
                zoom: Some(zoom),
                ..Default::default()
            })
        };
        let m = Motion {
            tripod: vec![[0.0; 3]; 40],
            ..motion((0..40).map(|i| [if i % 2 == 0 { 0.4 } else { -0.4 }, 0.0, 0.0]).collect())
        };
        let (a, b) = (of(0.01, 1.0001), of(0.49, 1.0004));
        assert_eq!(a.key(), b.key());
        assert_eq!(transforms(&m, &a, 320, 192), transforms(&m, &b, 320, 192));
        assert_ne!(of(0.49, 1.0).key(), of(0.51, 1.0).key());
    }

    #[test]
    fn tripod_undoes_every_step() {
        // The content moves right 3 px per frame: frame i shows frame 0's content 3i px right.
        let m = motion((0..5).map(|i| if i == 0 { [0.0; 3] } else { [3.0, -1.0, 0.0] }).collect());
        let s = Settings { tripod: true, auto_zoom: 0, ..Default::default() };
        let t = transforms(&m, &s, 320, 192);
        for (i, a) in t.iter().enumerate() {
            let (x, y) = a.apply(100.0, 50.0);
            assert!(
                (x - (100.0 + 3.0 * i as f64)).abs() < 1e-9 && (y - (50.0 - i as f64)).abs() < 1e-9,
                "{i}: {x} {y}"
            );
        }
    }

    #[test]
    fn smoothing_keeps_a_steady_pan_and_the_shift_limit_holds() {
        let m = motion((0..40).map(|i| if i == 0 { [0.0; 3] } else { [2.0, 0.0, 0.0] }).collect());
        let s = Settings { auto_zoom: 0, ..Default::default() };
        let t = transforms(&m, &s, 320, 192);
        // In the middle a steady pan is its own smoothed path: no correction.
        let (x, _) = t[20].apply(160.0, 96.0);
        assert!((x - 160.0).abs() < 1e-6, "{x}");
        let limited = Settings { max_shift: 1.0, tripod: true, auto_zoom: 0, ..Default::default() };
        let t = transforms(&m, &limited, 320, 192);
        let (x, _) = t[30].apply(160.0, 96.0);
        assert!((x - 161.0).abs() < 1e-6, "{x}");
    }

    /// The review's boundary: a picture moved 161 of 320 pixels shows 159/320 = 49.7 % of the
    /// source (the earlier 16-column sampler said exactly half, and no warning came).
    #[test]
    fn the_shown_share_is_exact() {
        let t = Affine::translate(161.0, 0.0);
        assert!((shown(&t, 320, 192) - 159.0 / 320.0).abs() < 1e-12);
        assert!(shown(&t, 320, 192) < 0.5);
        assert_eq!(shown(&Affine::IDENTITY, 320, 192), 1.0);
        assert_eq!(shown(&Affine::translate(400.0, 0.0), 320, 192), 0.0);
        // Zoomed out by half about the centre: a quarter of the picture shows the source.
        let half = Affine { a: 2.0, b: 0.0, c: -160.0, d: 0.0, e: 2.0, f: -96.0 };
        assert!((shown(&half, 320, 192) - 0.25).abs() < 1e-12);
    }

    #[test]
    fn ids_are_stable_hex() {
        let f = FileIdentity { path: "/a/b.mov".into(), size: 10, modified_ns: 5, node: 7 };
        let id = analysis_id(&f, 1.0, 2.0);
        assert!(valid_id(&id), "{id}");
        assert_eq!(id, analysis_id(&f, 1.0, 2.0));
        assert_ne!(id, analysis_id(&f, 1.0, 2.5));
    }
}
