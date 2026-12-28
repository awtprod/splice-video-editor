//! A clip's noise reduction ([`splice_render::denoise`]): what a frame needs for it, and how strong
//! its noise is.
//!
//! It is done first of all, on the source's frame before anything reads it, so that the key, the
//! windows, the grade and the grain work on the clean picture. What is measured from a file
//! (stabilising) is measured from the file.
//!
//! **Over time** a frame's neighbours are the *file's*, whatever the clip's ends, its speed or its
//! direction: a paused frame, an export and a reversed clip see the same ones, and the same bits come
//! out. They stop at a cut in the file. Stills, camera RAW and compound clips have none (a compound
//! clip's own clips do).
//!
//! **Playing** it is done within the frame only, on pictures up to HD, and not at all on larger ones
//! or without a graphics card. As soon as playback stops, the picture is the exported one.
//!
//! **Its shaders** are the engine's like all others: a monitor's frame that lacks one is unfinished
//! ([`EngineError::Preparing`]) and nothing of it is kept, and those for playing, for standing still
//! and for the view of what is taken out are made before a frame needs them (`render::ahead`).

use std::collections::VecDeque;
use std::hash::{Hash, Hasher};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use splice_media::{ColorInfo, SourceId, VideoDecoder, VideoFrame, VideoOptions};
use splice_model::denoise::{Denoise as Model, Noise as Measurement};
use splice_model::schema::{Clip, ClipKind, Project, Transition};
use splice_model::{ClipId, Time};
use splice_render::denoise::measure::{Measure, usual_levels};
use splice_render::denoise::{MAX_NEAR, Show};
use splice_render::{Denoise, Denoiser, GpuFrame, Noise};

use crate::plan::{self, Content, FramePlan, LayerPlan, Pick, Strictness};
use crate::render::{Engine, GpuCache, Picture};
use crate::{EngineError, FrameReport, Notice, NoticeKind, Result};

/// Pictures up to this many samples are cleaned while playing (HD, and a phone's 1920 x 1088).
const LIVE: u64 = 1920 * 1200;
/// Frames made that are kept (a paused monitor draws the same one again and again).
const KEPT: usize = 4;
/// Going backwards, so many frames more are decoded at once.
const RUN: u64 = 12;
/// Looks of frames kept (for finding cuts).
const LOOKS: usize = 64;
/// Places in a clip that are measured, and the frames there.
const PLACES: u64 = 8;

/// A usual camera's noise, for a clip that was not measured: percent of the signal's range.
pub fn usual() -> Measurement {
    Measurement {
        luma: 1.5,
        luma_grain: 45.0,
        color: 1.0,
        color_grain: 40.0,
        levels: usual_levels().map(|v| (v * 100.0).round() / 100.0),
        width: None,
        unsure: None,
        extra: Default::default(),
    }
}

/// A layer's noise reduction. (Its `Debug` form is part of a nested sequence's cache key, through
/// the frame plan.)
#[derive(Clone, Debug, PartialEq)]
pub struct DenoisePlan {
    pub with: Denoise,
    /// Frames before and after.
    pub each_side: u8,
    /// How wide the pictures were that were measured.
    pub width: Option<f64>,
    /// What is taken out is shown, not the picture.
    pub show: Show,
}

/// How many files [`said`] names.
const NAMED: usize = 8;

/// A clip's noise reduction (`None`: none).
pub(crate) fn at(clip: &Clip) -> Option<Box<DenoisePlan>> {
    let d: &Model = clip.denoise.as_ref().filter(|d| d.is_on())?;
    if clip.effects.as_ref().is_some_and(|e| e.bypass == Some(true)) {
        return None;
    }
    let usual = usual();
    let n = d.noise.as_ref().unwrap_or(&usual);
    let of = |level: f64, grain: f64| Noise { level: level / 100.0, grain: grain / 100.0 };
    let with = Denoise {
        luma: of(n.luma, n.luma_grain),
        colour: of(n.color, n.color_grain),
        levels: n.levels,
        amounts: d.amounts(),
    };
    Some(Box::new(DenoisePlan { with, each_side: d.each_side(), width: n.width, show: Show::Picture }))
}

/// The clips drawn in frames `[first, stop)` of `seq`, and in the sequences they show, whose noise is
/// reduced by a usual camera's: their own is not measured. Each with the sequence it is in.
/// (As [`crate::export::check_footage`] has it: with the lead and the tail of a transition, and a
/// nested sequence whole.)
pub fn unmeasured(seq: &Project, first: i64, stop: i64) -> Vec<(&Project, &Arc<Clip>)> {
    let mut out = Vec::new();
    let mut seen = Vec::new();
    add_unmeasured(seq, (first, stop), &mut seen, &mut out);
    out
}

fn add_unmeasured<'p>(
    seq: &'p Project,
    (first, stop): (i64, i64),
    seen: &mut Vec<*const Project>,
    out: &mut Vec<(&'p Project, &'p Arc<Clip>)>,
) {
    let rate = seq.frame_rate;
    let (from, to) = (rate.frames(first), rate.frames(stop));
    let shown = |c: &Clip| c.kind == ClipKind::Video && c.is_enabled() && !seq.track_hidden(&c.kind, c.track);
    let mixes = |c: &Clip| matches!(c.transition_kind(), Transition::Dissolve | Transition::Wipe | Transition::Native);
    let mixed: Vec<_> = seq.clips.iter().filter(|c| shown(c) && mixes(c)).collect();
    for c in seq.clips.iter().filter(|c| shown(c)) {
        let end = rate.frame_round(c.end());
        let next = mixed.iter().filter(|n| n.track == c.track && rate.frame_round(n.start) == end && n.id != c.id);
        let tail = next.map(|n| n.transition_duration.unwrap_or(plan::DEFAULT_TRANSITION)).max().unwrap_or(Time::ZERO);
        let lead = c.transition_before.filter(|_| mixes(c)).unwrap_or(Time::ZERO).max(Time::ZERO);
        if c.start - lead >= to || c.end() + tail <= from {
            continue;
        }
        let Some((root, _)) = seq.media_of(c).and_then(|m| plan::root_media(seq, m).ok()) else { continue };
        if root.adjustment == Some(true) || root.native_generator.is_some() {
            continue;
        }
        if at(c).is_some() && c.denoise.as_ref().is_some_and(Model::unmeasured) {
            out.push((seq, c));
        }
        if let Some(child) = root.nested_project.as_deref().filter(|n| !seen.contains(&std::ptr::from_ref(*n))) {
            seen.push(child);
            add_unmeasured(child, (0, crate::nest::nested_frames(root, child)), seen, out);
        }
    }
}

/// What an export says of the clips it drew with a usual camera's noise (`None`: none), on one line.
pub(crate) fn said(seq: &Project, first: i64, stop: i64) -> Option<Notice> {
    let mut names: Vec<String> = Vec::new();
    for (p, c) in unmeasured(seq, first, stop) {
        let name = p.media_of(c).map_or_else(|| c.id.to_string(), |m| m.name.clone());
        if !names.contains(&name) {
            names.push(name);
        }
    }
    let more = names.len().saturating_sub(NAMED);
    names.truncate(NAMED);
    let last = if more > 0 { Some(format!("{more} more")) } else { names.pop() };
    let list = match (names.join(", "), last?) {
        (list, last) if list.is_empty() => last,
        (list, last) => format!("{list} and {last}"),
    };
    let text = format!("The noise of {list} is not measured: a usual camera's was taken out");
    Some(Notice { clip: None, kind: NoticeKind::Warning(text) })
}

/// Whether a layer of `plan` has some, in the sequences inside it too.
pub(crate) fn inside(plan: &FramePlan) -> bool {
    plan.layers().any(|l| l.denoise.is_some() || matches!(&l.content, Content::Nested { plan, .. } if inside(plan)))
}

/// The engine's part of it.
pub(crate) struct State {
    denoiser: Option<Denoiser>,
    pub(crate) made: GpuCache,
    looks: VecDeque<((SourceId, u64), Look)>,
    /// The engine frame it was last used in.
    used: u64,
    /// See [`LIVE`].
    pub(crate) live: u64,
    /// The clip whose noise the monitor shows.
    view: Option<ClipId>,
    /// See [`Engine::set_quick_denoise`].
    quick: bool,
    /// See [`Engine::set_waits`].
    waits: bool,
    /// Noise that should have gone is in the frame being drawn: it could not be reduced.
    pub(crate) failed: bool,
}

impl State {
    pub(crate) fn new(software: bool) -> State {
        let live = if software { 0 } else { LIVE };
        State {
            denoiser: None,
            made: GpuCache::new(KEPT, u64::MAX),
            looks: VecDeque::new(),
            used: u64::MAX,
            live,
            view: None,
            quick: false,
            waits: true,
            failed: false,
        }
    }

    pub(crate) fn set_waits(&mut self, waits: bool) {
        self.waits = waits;
        if let Some(d) = &mut self.denoiser {
            d.set_waits(waits);
        }
    }

    /// Whether a shader was missing for the frame being drawn.
    pub(crate) fn unfinished(&self) -> bool {
        self.denoiser.as_ref().is_some_and(Denoiser::unfinished)
    }

    pub(crate) fn can_go_on(&self, gpu: &splice_render::Gpu) -> bool {
        self.denoiser.as_ref().is_none_or(|d| d.can_go_on(gpu))
    }

    pub(crate) fn take_refused(&mut self) -> bool {
        self.denoiser.as_mut().is_some_and(Denoiser::take_refused)
    }

    /// A frame begins.
    pub(crate) fn start_over(&mut self) {
        self.failed = false;
        if let Some(d) = &mut self.denoiser {
            d.start_over();
        }
    }

    /// Whether a picture of this size is too large to be cleaned while playing.
    pub(crate) fn too_large(&self, frame: &GpuFrame) -> bool {
        u64::from(frame.width) * u64::from(frame.height) > self.live
    }

    /// Lets everything go but the shaders, which take a moment to make.
    pub(crate) fn clear(&mut self) {
        self.looks.clear();
        self.rest();
    }

    fn rest(&mut self) {
        self.used = u64::MAX;
        self.made.clear();
        if let Some(d) = &mut self.denoiser {
            d.rest();
        }
    }

    /// On the monitor, the layer whose noise is looked at is drawn as that and nothing else. Whether
    /// one is.
    pub(crate) fn look_at(&self, plan: &mut FramePlan, strict: Strictness) -> bool {
        let Some(clip) = self.view.as_ref().filter(|_| strict == Strictness::Monitor) else { return false };
        let mut found = false;
        for l in plan.layers_mut().filter(|l| l.clip == *clip) {
            if l.denoise.is_some() {
                only_noise(l);
                found = true;
            }
        }
        found
    }

    /// Lets the textures go when two frames have not needed them.
    pub(crate) fn tick(&mut self, frame: u64) {
        if frame > self.used.saturating_add(2) {
            self.rest();
        }
    }
}

/// The layer is drawn as the noise that is taken out of it and nothing else.
pub(crate) fn only_noise(l: &mut LayerPlan) {
    if let Some(d) = &mut l.denoise {
        d.show = Show::Removed;
    }
    (l.colour, l.secondaries, l.input, l.finish) = (None, Vec::new(), None, None);
    if let Some(fx) = &mut l.fx {
        (fx.key, fx.masks) = (None, Vec::new());
    }
}

/// How many frames before and after a layer's are looked at, when it does not play.
pub(crate) fn sides_at_rest(l: &LayerPlan) -> u8 {
    let video = matches!(l.content, Content::Video { .. });
    l.denoise.as_ref().filter(|_| video).map_or(0, |d| d.each_side)
}

/// A frame as sixteen by nine patches of brightness, and the colour the file says it has.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Look([f32; 144], ColorInfo);

impl Look {
    fn of(frame: &VideoFrame) -> Option<Look> {
        let there;
        let frame = if frame.cpu().is_some() {
            frame
        } else {
            there = frame.to_cpu().ok()?;
            &there
        };
        // (Green stands for the brightness of R'G'B'; planar ones begin with it.)
        let rgb = frame.layout.family == splice_media::Family::Rgb;
        let which = usize::from(rgb);
        let most = ((1u64 << frame.layout.components.get(which)?.depth) - 1) as f32;
        let (w, h) = (frame.width, frame.height);
        Some(Look(
            std::array::from_fn(|i| {
                let (x, y) = (i as u32 % 16, i as u32 / 16);
                let sum: u32 = (0..64)
                    .map(|k| {
                        let at = |cell: u32, k: u32, cells: u32, size: u32| {
                            let i = u64::from(cell * 8 + k) * 2 + 1;
                            (i * u64::from(size) / u64::from(cells * 16)) as u32
                        };
                        frame.sample(which, at(x, k % 8, 16, w), at(y, k / 8, 9, h))
                    })
                    .sum();
                sum as f32 / 64.0 / most
            }),
            frame.color,
        ))
    }

    /// How much its patches differ from one another.
    fn spread(&self) -> f32 {
        let mean = self.0.iter().sum::<f32>() / 144.0;
        self.0.iter().map(|v| (v - mean).abs()).sum::<f32>() / 144.0
    }

    /// Whether another shot (or a flash) lies between the two. (Taking a fast pan for one costs
    /// nothing but what that neighbour could have added.)
    pub(crate) fn is_cut(&self, other: &Look) -> bool {
        let apart = self.0.iter().zip(&other.0).map(|(a, b)| (a - b).abs()).sum::<f32>() / 144.0;
        apart > 0.02 && apart > 0.6 * self.spread().max(other.spread())
    }
}

impl Engine {
    /// Shows what a clip's noise reduction takes out (on grey, stronger than it is) instead of its
    /// picture, on the monitor (`None`: off). Exports never draw it.
    pub fn set_noise_view(&mut self, clip: Option<ClipId>) {
        self.denoise.view = clip;
    }

    /// Pictures of up to so many samples are cleaned while playing (0: none).
    pub fn set_live_denoise(&mut self, samples: u64) {
        self.denoise.live = samples;
    }

    /// Draws as while playing (within the frame only, or not at all), until it is said otherwise: for
    /// what is drawn beside a playing picture. Exports are not drawn so.
    pub fn set_quick_denoise(&mut self, on: bool) {
        self.denoise.quick = on;
    }

    /// Whether noise is reduced as while playing.
    pub(crate) fn quick_denoise(&self) -> bool {
        self.in_session || (self.denoise.quick && self.drawing == Strictness::Monitor)
    }

    /// Working textures of the noise reduction, and cleaned frames, held (tests and diagnostics).
    pub fn denoise_held(&self) -> (usize, usize) {
        (self.denoise.denoiser.as_ref().map_or(0, Denoiser::held), self.denoise.made.len())
    }

    /// How many frames before and after a layer's are asked for now.
    fn sides(&self, layer: &LayerPlan) -> u64 {
        if self.quick_denoise() { 0 } else { u64::from(sides_at_rest(layer)) }
    }

    /// Before the frame at `time` is decoded: the ones before it that are missing, forwards. (Asked
    /// for afterwards, each would be a jump back for the decoder.)
    pub(crate) fn run_up(&mut self, layer: &LayerPlan, path: &Path, time: Time, pick: Pick) {
        let each_side = self.sides(layer);
        if each_side == 0 {
            return;
        }
        let Ok((_, n)) = self.locate(path, time, pick) else { return };
        let Ok((id, _)) = self.frames_of(path) else { return };
        let first = n.saturating_sub(each_side);
        if (first..n).all(|k| self.cache.contains(id, k)) {
            return;
        }
        // Later ones are there: it goes backwards, and the next frames will want the ones before.
        let back = (n..=n + each_side).any(|k| self.cache.contains(id, k));
        let from = if back { first.saturating_sub(self.run_of(id, n)) } else { first };
        for k in from..n {
            if !self.cache.contains(id, k) && self.decoded(path, id, k).is_err() {
                return;
            }
        }
    }

    fn decoded(&mut self, path: &Path, id: SourceId, n: u64) -> Result<VideoFrame> {
        self.frame_numbered(path, id, n, self.reduce_for(self.drawing))
    }

    /// How many frames more are decoded going backwards: no more than the cache holds twice.
    fn run_of(&self, id: SourceId, n: u64) -> u64 {
        let size = (n..=n + MAX_NEAR as u64).find_map(|k| self.cache.get(id, k)).map_or(0, |f| f.byte_size());
        RUN.min((self.cache.budget() / 2 / size.max(1)) as u64)
    }

    /// The frames of the file on both sides of `n`, in order, as far as no cut lies between.
    fn neighbours(
        &mut self,
        gpu: &splice_render::Gpu,
        path: &Path,
        p: &Picture,
        (id, n): (SourceId, u64),
        each_side: u64,
    ) -> Result<Vec<Arc<GpuFrame>>> {
        let (file, frames) = self.frames_of(path)?;
        let Some(mine) = self.look(path, file, n) else { return Ok(Vec::new()) };
        let mut list = Vec::new();
        for back in [true, false] {
            let mut before = mine;
            for k in 1..=each_side {
                let at = if back { n.checked_sub(k) } else { Some(n + k).filter(|m| *m < frames) };
                // (One that cannot be decoded is left out, and those behind it.)
                let Some((m, look)) = at.and_then(|m| Some((m, self.look(path, file, m)?))) else { break };
                if before.is_cut(&look) {
                    break;
                }
                before = look;
                // (Frames the file says other things of are not of one shot.)
                if Some(look.1) == p.tags {
                    list.push(m);
                }
            }
        }
        list.sort_unstable();
        let mut near = Vec::new();
        for m in list {
            if let Some(g) = self.gpu_frames.get((id, m)) {
                near.push(g);
                continue;
            }
            let Ok(mut frame) = self.decoded(path, file, m) else { continue };
            frame.color = p.frame.color;
            let g = Arc::new(self.uploader.upload(gpu, &frame)?);
            self.gpu_frames.put((id, m), g.clone());
            near.push(g);
        }
        Ok(near)
    }

    fn look(&mut self, path: &Path, file: SourceId, n: u64) -> Option<Look> {
        if let Some((_, l)) = self.denoise.looks.iter().find(|(k, _)| *k == (file, n)) {
            return Some(*l);
        }
        let look = Look::of(&self.decoded(path, file, n).ok()?)?;
        self.denoise.looks.push_back(((file, n), look));
        if self.denoise.looks.len() > LOOKS {
            self.denoise.looks.pop_front();
        }
        Some(look)
    }

    /// A layer's picture without its noise (as it is, when it asks for nothing).
    pub(crate) fn cleaned(
        &mut self,
        gpu: &splice_render::Gpu,
        layer: &LayerPlan,
        picture: Option<Picture>,
        report: &mut FrameReport,
    ) -> Result<Option<Picture>> {
        let Some(plan) = layer.denoise.as_deref() else { return Ok(picture) };
        let Some(mut p) = picture else { return Ok(None) };
        if layer.content == Content::Black || (self.quick_denoise() && self.denoise.too_large(&p.frame)) {
            return Ok(Some(p));
        }
        match self.without_noise(gpu, plan, &p, if p.raw { 0 } else { self.sides(layer) }) {
            Ok(frame) => {
                p.frame = frame;
                Ok(Some(p))
            }
            Err(e) if self.drawing == Strictness::Export => Err(e),
            Err(e) => {
                self.denoise.failed = true;
                let kind = NoticeKind::Warning(format!("Its noise could not be reduced: {e}"));
                let n = Notice { clip: Some(layer.clip.clone()), kind };
                self.note(std::slice::from_ref(&n));
                report.notices.push(n);
                Ok(Some(p))
            }
        }
    }

    fn without_noise(
        &mut self,
        gpu: &splice_render::Gpu,
        plan: &DenoisePlan,
        p: &Picture,
        each_side: u64,
    ) -> Result<Arc<GpuFrame>> {
        let key = p.key.map(|(id, n)| {
            let mut h = std::collections::hash_map::DefaultHasher::new();
            (id.0, format!("{plan:?}"), each_side).hash(&mut h);
            (SourceId(h.finish()), n)
        });
        self.denoise.used = self.frame_count();
        if let Some(g) = key.and_then(|k| self.denoise.made.get(k)) {
            return Ok(g);
        }
        let near = match (&p.path, p.key) {
            (Some(path), Some(key)) if each_side > 0 => self.neighbours(gpu, path, p, key, each_side)?,
            _ => Vec::new(),
        };
        let near: Vec<&GpuFrame> = near.iter().map(Arc::as_ref).collect();
        // (A proxy, or a picture halved for the monitor, has less noise in its larger pixels.)
        let of = plan.width.unwrap_or(f64::from(p.frame.full.0));
        let with = plan.with.on_smaller(of / f64::from(p.frame.width));
        let waits = self.denoise.waits;
        let denoiser = self.denoise.denoiser.get_or_insert_with(|| {
            let mut d = Denoiser::new(gpu);
            d.set_waits(waits);
            d
        });
        let Some(frame) = denoiser.run(gpu, &p.frame, &near, &with, plan.show)? else {
            // (One like it, so that what draws it is asked for as well. Nobody sees it.)
            return Ok(Arc::new(splice_render::denoise::stand_in(gpu, &p.frame, plan.show)?));
        };
        let frame = Arc::new(frame);
        if let Some(k) = key {
            self.denoise.made.put(k, frame.clone());
        }
        Ok(frame)
    }
}

/// What the noise of a file is, looked at in eight places of its part `from` to `to` (source time).
/// `None`: there is nothing to measure.
pub fn measure(path: &Path, (from, to): (Time, Time), cancel: &AtomicBool) -> Result<Option<Measurement>> {
    let err = |e| EngineError::Media(path.display().to_string(), e);
    let mut d = VideoDecoder::open(path, &VideoOptions::default()).map_err(err)?;
    let frames = d.info().frame_count as u64;
    let start = d.info().start_offset.to_time_nearest().unwrap_or(Time::ZERO);
    let at = |t: Time| (d.index().frame_at_time((t - start).max(Time::ZERO)) as u64).min(frames.saturating_sub(1));
    let (first, last) = (at(from), at(to).max(at(from)));
    let mut m = Measure::default();
    let mut width = 0;
    let mut done = None;
    for i in 0..PLACES {
        if cancel.load(Ordering::Relaxed) {
            return Err(EngineError::Cancelled);
        }
        let n = first + (last - first) * (2 * i + 1) / (2 * PLACES);
        if done.replace(n) == Some(n) {
            continue;
        }
        // (A place that cannot be decoded is passed over.)
        let Ok(frame) = d.seek_frame(n).and_then(|f| f.to_cpu()) else { continue };
        let next = d.next_frame().ok().flatten().and_then(|f| f.to_cpu().ok());
        width = frame.width;
        m.add(&frame, next.as_ref());
    }
    let Some(found) = m.done() else { return Ok(None) };
    let (n, round) = (found.noise, |v: f64| (v * 1000.0).round() / 1000.0);
    let noise = Measurement {
        luma: round(n.luma.level * 100.0).clamp(0.0, 50.0),
        luma_grain: round(n.luma.grain * 100.0).clamp(10.0, 200.0),
        color: round(n.colour.level * 100.0).clamp(0.0, 50.0),
        color_grain: round(n.colour.grain * 100.0).clamp(10.0, 200.0),
        levels: n.levels.map(|v| round(v).clamp(0.05, 20.0)),
        width: Some(f64::from(width)),
        unsure: (!found.sure).then_some(true),
        extra: Default::default(),
    };
    Ok(Some(noise))
}
