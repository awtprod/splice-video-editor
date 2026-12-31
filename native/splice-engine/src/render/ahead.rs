//! Pipelines made before the playhead needs them.
//!
//! A pipeline can take most of a second to make (`splice_render`'s `pipelines` module). Which ones
//! a frame takes is known without drawing it: [`Engine::ahead`] plans it, puts a tiny picture of
//! the right kind in place of each file's, and asks the compositor. What a file's pictures are
//! like ([`Shape`]) comes from whoever has read it ([`Engine::know`]: the application reads every
//! file of a project when it opens), or from the first picture the engine draws of it.
//!
//! A [`Walk`] goes through a project this way, one frame at a time, from the playhead outwards: the
//! frames at which what a clip takes can change ([`turns`]). While playing it also looks at each
//! frame that comes in the next seconds: whatever changes in between is found there. Last of all it
//! has made what someone may do next to the clips at the playhead.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use splice_media::{AlphaMode, ColorInfo, Pixel, Plane, SourceId, Time, VideoFrame, frame::layout_of};
use splice_model::{ClipId, Project, ValidProject, schema::ClipKind};
use splice_render::denoise::MAX_NEAR;
use splice_render::{Affine, Ahead, Gpu, GpuFrame, Layer, LayerColour};

use super::{Engine, Picture, rgba_frame, solid};
use crate::plan::{self, Content, FramePlan, LayerPlan, Op, Strictness};
use crate::{EngineError, Result};

/// What a file's pictures are like, but for the pictures themselves.
#[derive(Clone, Debug, PartialEq)]
pub struct Shape {
    layout: splice_media::PixelLayout,
    color: ColorInfo,
    alpha: AlphaMode,
    /// The size of its samples when it is not halved for a reduced playback resolution, and of
    /// what it shows (a proxy's: the original's).
    size: (u32, u32),
    full: (u32, u32),
    aspect: Option<splice_media::Rational>,
    /// Of a camera RAW clip that is developed to the clip's settings: the size is the clip's whole
    /// one, and how large its pictures come and how they are read is each clip's
    /// ([`super::bridge_reading`]).
    by_clip: bool,
}

impl Shape {
    pub fn of(f: &VideoFrame) -> Shape {
        Shape {
            layout: f.layout.clone(),
            color: f.color,
            alpha: f.alpha,
            size: if f.halvings > 0 { f.full } else { (f.width, f.height) },
            full: f.full,
            aspect: f.sample_aspect_ratio,
            by_clip: false,
        }
    }

    /// Of a Blackmagic RAW clip of this size, developed by the installed library.
    pub fn of_braw(size: (u32, u32)) -> Option<Shape> {
        let color = splice_render::debayer::developed_color();
        let layout = layout_of(Pixel::RGBA64LE)?;
        Some(Shape { layout, color, alpha: AlphaMode::None, size, full: size, aspect: None, by_clip: true })
    }

    /// Whether the frame's picture is of this kind.
    fn is_of(&self, f: &VideoFrame) -> bool {
        let size = f.halvings > 0 || self.size == (f.width, f.height);
        size && (self.color, self.alpha, self.full) == (f.color, f.alpha, f.full) && self.layout == f.layout
    }

    /// Of a picture made on the graphics processor (a developed one).
    fn made(f: &GpuFrame) -> Shape {
        Shape {
            layout: f.layout.clone(),
            color: f.color,
            alpha: f.alpha,
            size: (f.width, f.height),
            full: f.full,
            aspect: f.sample_aspect_ratio,
            by_clip: false,
        }
    }

    /// Of the proxy of a file whose pictures are like this (`splice_media::proxy`).
    fn proxy(&self) -> Option<Shape> {
        let layout = layout_of(Pixel::YUV422P10LE)?;
        Some(Shape { layout, size: splice_media::proxy::size(self.full, 1), by_clip: false, ..self.clone() })
    }

    /// Its size when it is asked to be halved `reduce` times.
    fn reduced(&self, reduce: u8) -> (u32, u32) {
        let (w, h) = self.size;
        let n = if self.layout.has_alpha { 0 } else { splice_media::reduce::halvings(w, h, reduce) };
        (w.div_ceil(1 << n), h.div_ceil(1 << n))
    }

    /// A nested sequence's frame, as `splice_render::Canvas::to_frame` gives it, drawn at
    /// `size`.
    fn nested(size: (u32, u32), full: (u32, u32)) -> Option<Shape> {
        let color = ColorInfo { range: splice_media::Range::Limited, ..rgba_frame(1, 1, vec![0; 4]).color };
        let layout = layout_of(Pixel::RGBA64LE)?;
        Some(Shape { layout, color, alpha: AlphaMode::Premultiplied, size, full, aspect: None, by_clip: false })
    }

    /// A picture of 16 by 16 of this kind that says it has this size, halved `reduce` times.
    fn stand_in(&self, engine: &mut Engine, gpu: &Gpu, reduce: u8) -> Result<Arc<GpuFrame>> {
        let (width, height) = self.reduced(reduce);
        let key = format!("{width} {height} {self:?}");
        if let Some(f) = engine.ahead.stand_ins.get(&key) {
            return Ok(f.clone());
        }
        let planes = self.layout.planes.iter().map(|p| {
            let (w, h) = (16u32 >> p.log2_w, 16u32 >> p.log2_h);
            let row_bytes = w as usize * usize::from(p.channels) * usize::from(p.bytes_per_sample);
            Plane { data: vec![0; row_bytes * h as usize], width: w, height: h, row_bytes }
        });
        let frame = VideoFrame::from_planes(16, 16, self.layout.clone(), planes.collect(), self.color);
        let mut f = engine.uploader.upload(gpu, &frame)?;
        (f.alpha, f.width, f.height, f.full) = (self.alpha, width, height, self.full);
        f.sample_aspect_ratio = self.aspect;
        Ok(engine.ahead.keep(key, f))
    }
}

/// Stand-ins kept.
const KINDS: usize = 64;

/// What is done next to the clips of a frame that is looked at.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Next {
    /// They are drawn as they are.
    Nothing,
    /// A first grade, a first correction, a first hidden part.
    Colour,
    /// Their noise is reduced, or over more frames than it is.
    Noise,
}

/// What the engine knows of its files, for pipelines ahead.
#[derive(Default)]
pub(super) struct Known {
    shapes: HashMap<PathBuf, Arc<Shape>>,
    /// Those that a [`Walk`] has not heard of.
    news: HashSet<PathBuf>,
    stand_ins: HashMap<String, Arc<GpuFrame>>,
    /// Grades of clips far from the playhead, not to push out those that are drawn.
    chains: crate::colour::ChainCache,
}

impl Known {
    /// Forgets the pictures and tables made (what the files are like is still likely true).
    pub(super) fn clear(&mut self) {
        self.stand_ins.clear();
        self.chains.clear();
    }

    fn keep(&mut self, key: String, f: GpuFrame) -> Arc<GpuFrame> {
        let f = Arc::new(f);
        if self.stand_ins.len() >= KINDS {
            self.stand_ins.clear();
        }
        self.stand_ins.insert(key, f.clone());
        f
    }

    fn learn(&mut self, path: &Path, shape: Shape) {
        if self.shapes.insert(path.to_path_buf(), Arc::new(shape)).is_none() {
            self.news.insert(path.to_path_buf());
        }
    }

    /// A picture of a file as it was read.
    pub(super) fn read(&mut self, path: &Path, frame: &VideoFrame) {
        if !self.shapes.get(path).is_some_and(|s| s.is_of(frame)) {
            self.learn(path, Shape::of(frame));
        }
    }

    /// One developed from a camera's RAW file.
    pub(super) fn developed(&mut self, path: &Path, frame: &GpuFrame) {
        if !self.shapes.contains_key(path) {
            self.learn(path, Shape::made(frame));
        }
    }

    /// One the installed library developed: its clip is of this size, whatever was thought before
    /// (a slate may have stood for it).
    pub(super) fn braw(&mut self, path: &Path, size: (u32, u32)) {
        if !self.shapes.get(path).is_some_and(|s| s.by_clip && s.size == size)
            && let Some(shape) = Shape::of_braw(size)
        {
            self.learn(path, shape);
        }
    }
}

impl Engine {
    /// Tells the engine what a file's pictures are like, before it opens it.
    pub fn know(&mut self, path: &Path, shape: Shape) {
        self.ahead.learn(path, shape);
    }

    /// Adds the pipelines that frame `frame` of a sequence takes on a target of `size` to `into`,
    /// for `Gpu::prepare`, or those that what someone does next to the clips on it will take.
    /// Nothing is decoded and nothing drawn. The files whose pictures are not known yet: their
    /// layers are left out.
    fn ahead(
        &mut self,
        gpu: &Gpu,
        seq: &Project,
        frame: i64,
        size: (u32, u32),
        next: Next,
        into: &mut Ahead,
    ) -> Result<HashSet<PathBuf>> {
        let mut plan = plan::plan_frame(seq, frame, Strictness::Monitor)?;
        if self.captions {
            plan.ops.extend(crate::captions::layers(seq, plan.time).map(Op::Layer));
        }
        std::mem::swap(&mut self.chains, &mut self.ahead.chains);
        let known = self.ahead_plan(gpu, seq, &plan, size, next, into);
        std::mem::swap(&mut self.chains, &mut self.ahead.chains);
        known
    }

    fn ahead_plan(
        &mut self,
        gpu: &Gpu,
        seq: &Project,
        plan: &FramePlan,
        (ow, oh): (u32, u32),
        next: Next,
        into: &mut Ahead,
    ) -> Result<HashSet<PathBuf>> {
        let mut lacks = HashSet::new();
        let mut all = Vec::new();
        for l in plan.layers() {
            if let Some(p) = self.stand_in(gpu, seq, plan, l, next, into, &mut lacks)? {
                self.with_noise_reduced(gpu, l, p, next, into, &mut all)?;
            }
        }
        let likely = next == Next::Colour;
        for (l, p) in &all {
            let mut colour = self.colour(seq, l, &p.frame)?;
            if l.content == Content::Adjustment {
                if !likely && l.opacity > 0.0 && (colour.is_some() || l.is_finished()) {
                    let finish = match l.is_finished() {
                        true => Some(self.finish(seq, l, p, plan.height)?.unwrap_or_default()),
                        false => None,
                    };
                    let windowed = l.adjusts_in_a_window(colour.as_ref());
                    self.compositor.ahead_adjust(colour.as_ref(), windowed, finish.as_ref(), plan.height, into);
                }
                continue;
            }
            let mut finish = self.finish(seq, l, p, plan.height)?;
            if likely && (l.content == Content::Black || p.title.is_some()) {
                continue;
            }
            let mut fx = self.layer_masks(seq, l, p, false);
            if let Some(s) = l.fx.as_ref().and_then(|x| x.stabilize.as_ref()).filter(|_| !p.raw)
                && (self.stab_ready.contains(&s.analysis)
                    || self.stabilizer.as_ref().is_some_and(|z| z.finished(&s.analysis)))
            {
                let inner = Affine::scale(1.01, 1.01);
                fx.get_or_insert_default().stabilised = Some(splice_render::Stabilised { inner });
            }
            let mut drawn = Layer { fx, ..self.layer(plan, l, p, ow, oh) };
            // (Where its scene shows it is known when it is drawn; that it does is enough here.)
            if l.scene.is_some() {
                drawn.through.get_or_insert(splice_render::Through::none(ow, oh));
            }
            for (colour, blurred) in match likely {
                false => vec![(colour.take(), None)],
                true => likely_colours(),
            } {
                drawn.colour = colour;
                drawn.finish = finish.take().or(blurred);
                self.compositor.ahead(gpu, &drawn, into)?;
            }
        }
        Ok(lacks)
    }

    /// The ways a layer whose picture is `p` is drawn, for what noise reduction does to it: as it is
    /// and cleaned (while playing it may be either, `crate::denoise`), and as what is taken out. Adds
    /// what the cleaning takes to `into`.
    fn with_noise_reduced(
        &mut self,
        gpu: &Gpu,
        l: &LayerPlan,
        p: Picture,
        next: Next,
        into: &mut Ahead,
        all: &mut Vec<(LayerPlan, Picture)>,
    ) -> Result<()> {
        use splice_render::denoise::{self, Show};
        let video = matches!(l.content, Content::Video { .. });
        let filmed = video || matches!(l.content, Content::Still { .. } | Content::Nested { .. });
        let on = l.denoise.is_some() && l.content != Content::Black;
        let sides = match next {
            Next::Noise if !filmed => return Ok(()),
            // (As it is when it is switched on, and then as many as there may be.)
            Next::Noise if video && on => MAX_NEAR / 2,
            Next::Noise if video => splice_model::denoise::FRAMES.into(),
            _ => crate::denoise::sides_at_rest(l).into(),
        };
        if !on && next != Next::Noise {
            all.push((l.clone(), p));
            return Ok(());
        }
        let near = if p.raw { 0 } else { 2 * sides };
        for show in [Show::Picture, Show::Removed] {
            // (A picture that cannot be cleaned says so when it is drawn.)
            if denoise::ahead(&p.frame, near, show, into).is_err() {
                all.push((l.clone(), p));
                return Ok(());
            }
            let f = &p.frame;
            let key = format!(
                "{show:?} {} {} {:?} {:?} {:?} {:?} {:?}",
                f.width, f.height, f.full, f.alpha, f.sample_aspect_ratio, f.color, f.layout
            );
            let made = match self.ahead.stand_ins.get(&key) {
                Some(made) => made.clone(),
                None => self.ahead.keep(key, denoise::stand_in(gpu, f, show)?),
            };
            let mut l = l.clone();
            if show == Show::Removed {
                // (Nobody grades it.)
                if next == Next::Colour {
                    continue;
                }
                crate::denoise::only_noise(&mut l);
            }
            if on && self.denoise.too_large(f) {
                all.push((l.clone(), p.clone()));
            }
            all.push((l, Picture { frame: made, ..p.clone() }));
        }
        Ok(())
    }

    /// A picture like the layer's (`None`: it has none, or what it is like is not known).
    #[allow(clippy::too_many_arguments)]
    fn stand_in(
        &mut self,
        gpu: &Gpu,
        seq: &Project,
        plan: &FramePlan,
        l: &LayerPlan,
        next: Next,
        into: &mut Ahead,
        lacks: &mut HashSet<PathBuf>,
    ) -> Result<Option<Picture>> {
        let missing = |media: &splice_model::MediaId| EngineError::Plan(format!("missing media {media:?}"));
        let text = |engine: &mut Engine, detail: f64, rolls| {
            let mut f = engine.uploader.upload(gpu, &solid(2, 2, [255; 4]))?;
            f.width = (f64::from(plan.width) * detail) as u32;
            f.height = (f64::from(plan.height) * detail) as u32;
            f.full = (f.width, f.height);
            let ink = [0.0, 0.0, f64::from(plan.width), f64::from(plan.height)];
            Ok(Some(Picture { title: Some((detail, ink)), rolls, ..Picture::at(Arc::new(f)) }))
        };
        let media = match &l.content {
            Content::Black | Content::Adjustment => return Ok(Some(Picture::at(self.black(gpu)?))),
            Content::Title(t) => return text(self, f64::from(t.detail.max(1)), false),
            Content::Roll(r, _) => return text(self, f64::from(r.title.detail.max(1)), true),
            Content::Video { media, .. } | Content::Still { media, .. } => media,
            Content::Nested { media, plan } => {
                let m = seq.media_by_id(media).ok_or_else(|| missing(media))?;
                let by = 1 << self.reduce;
                let size = (plan.width.div_ceil(by), plan.height.div_ceil(by));
                if let Some(child) = m.nested_project.as_deref()
                    && next == Next::Nothing
                {
                    lacks.extend(self.ahead_plan(gpu, child, plan, size, next, into)?);
                }
                let Some(shape) = Shape::nested(size, (plan.width, plan.height)) else { return Ok(None) };
                return Ok(Some(Picture::at(shape.stand_in(self, gpu, 0)?)));
            }
        };
        let m = seq.media_by_id(media).ok_or_else(|| missing(media))?;
        let clip = seq.clip(&l.clip).map(|c| c.as_ref());
        let Some((path, is_raw)) = self.shown_file(clip, m) else { return Ok(None) };
        let shape = match self.ahead.shapes.get(&path) {
            Some(s) => s.clone(),
            None => {
                // A proxy nobody has read yet: what its original says of it.
                let original = self.original_of(m).filter(|o| *o != path);
                let like = original.as_ref().and_then(|o| self.ahead.shapes.get(o)?.proxy());
                lacks.insert(path.clone());
                let Some(like) = like else {
                    lacks.extend(original);
                    return Ok(None);
                };
                Arc::new(like)
            }
        };
        if !is_raw && m.raw == Some(true) && self.options.raw_stand_ins.is_some() {
            // A proxy of it: read as it is once opened, until then as its settings say.
            let s = crate::camera_raw::effective(clip, m, crate::camera_raw::format_of(m));
            let developed = self.sources.get(&path).map(|s| s.developed.clone()).unwrap_or_else(|| {
                let library = m.extra.get("rawFormat").and_then(|v| v.as_str()) == Some("braw");
                Some(splice_media::proxy::Developed { space: s.color_space.clone(), gamma: s.gamma.clone(), library })
            });
            let read = developed.map(|d| self.developed_reading(&d, clip, m, l)).unwrap_or_default();
            let shape = Shape { color: shape.color.with_override(&read), ..(*shape).clone() };
            return Ok(Some(Picture::developed(shape.stand_in(self, gpu, self.reduce)?, (SourceId(0), 0))));
        }
        // (A developed picture has the colour its settings give it.)
        if let Some(format) = self.raw.format(m, &path) {
            if let Ok(settings) = crate::raw::settings_for(clip, m, format) {
                let turned = crate::camera_raw::turned(clip, m, shape.by_clip, &settings);
                let shape = if shape.by_clip {
                    let size = super::bridge_size(shape.size, super::bridge_scale(&settings, self.reduce));
                    let color = super::bridge_reading(&settings, turned, &[], l, self.program.is_some());
                    Shape { color, size, full: size, ..(*shape).clone() }
                } else {
                    let (lut, hdr) = (super::has_input_lut(l), self.program.is_some());
                    let color = crate::camera_raw::read_as(format, &settings, turned, &[], lut, hdr);
                    Shape { color, ..(*shape).clone() }
                };
                return Ok(Some(Picture::developed(shape.stand_in(self, gpu, 0)?, (SourceId(0), 0))));
            }
            return Ok(Some(Picture::developed(shape.stand_in(self, gpu, 0)?, (SourceId(0), 0))));
        }
        let (color, _) = self.reading(m, l, shape.color);
        let shape = Shape { color, ..(*shape).clone() };
        Ok(Some(Picture::at(shape.stand_in(self, gpu, self.reduce)?)))
    }
}

/// What someone may well do next to a clip: grade it (with tone or hue curves too), correct a part of it, hide a part.
fn likely_colours() -> Vec<(Option<LayerColour>, Option<splice_render::Finish>)> {
    use splice_render::secondary::{Correction, Secondaries, Secondary};
    let some = Secondary {
        qualifier: None,
        window: None,
        invert: false,
        correction: Correction { gains: [1.1; 3], ..Correction::NEUTRAL },
        mosaic: 0.0,
        blur: 0.0,
    };
    let hides = Secondary { correction: Correction::NEUTRAL, mosaic: 0.02, blur: 0.02, ..some.clone() };
    let of = |graded: bool, one: Option<Secondary>| {
        let chain = Arc::new(splice_render::ColourChain { clamp: graded, ..Default::default() });
        let secondaries = one.map(|s| Arc::new(Secondaries { list: vec![s], ..Default::default() }));
        (Some(LayerColour { chain, mix: 0.0, secondaries }), None)
    };
    let more = Arc::new(splice_render::ColourChain { clamp: true, more: true, ..Default::default() });
    vec![
        of(true, None),
        (Some(LayerColour { chain: more, mix: 0.0, secondaries: None }), None),
        of(false, Some(some.clone())),
        of(true, Some(some)),
        of(false, Some(hides.clone())),
        of(true, Some(hides)),
    ]
}

/// The frames of a sequence at which what one of its clips takes can change: where it (or the
/// transition to it, which itself takes nothing) begins and where it ends, at its keyframes, right
/// after them and on the way from one to the next, and, for a nested sequence, where that is so
/// inside it. `nests`: those of the nested
/// sequences looked at already.
fn turns(p: &Project, c: &splice_model::schema::Clip, nests: &mut Nests) -> Vec<i64> {
    let rate = p.frame_rate;
    let lead = plan::lead(c);
    let start = rate.frame_ceil(c.start);
    let (first, last) = (rate.frame_ceil(c.start - lead), (rate.frame_ceil(c.end()) - 1).max(0));
    let mut at = vec![first, start, (start + last) / 2, last];
    let mut on_the_way = |a: i64, b: i64| at.extend([a, a + 1, (a + b) / 2, b, b + 1]);
    for (name, keys) in c.keyframes.iter().flatten() {
        // (These move something that is there anyway, or are heard.)
        if name.starts_with("mask.") || name.contains(".window.") || name == "volume" || name == "pan" {
            continue;
        }
        let mut keys: Vec<i64> = keys.iter().map(|k| rate.frame_floor(c.start + k.time)).collect();
        keys.sort_unstable();
        match keys[..] {
            [one] => on_the_way(one, one),
            _ => keys.windows(2).for_each(|k| on_the_way(k[0], k[1])),
        }
    }
    let nested = c.media_id.as_deref().and_then(|id| p.media_by_id(id)).and_then(|m| plan::root_media(p, m).ok());
    if let Some((root, inside)) = nested
        && let Some(child) = root.nested_project.as_deref()
    {
        // The frame of the nested sequence at one of this: they run the same way, or the other.
        let shown = |f: i64| {
            let (t, pick) = plan::source_at(c, lead, rate.frames(f));
            crate::nest::nested_frame(root, child, t + inside, pick)
        };
        let (a, b) = (shown(first), shown(last));
        let inner = all_turns(child, nests);
        for &f in inner.iter().filter(|f| (a.min(b)..=a.max(b)).contains(f)) {
            // (The first that shows it, or what is after it.)
            let (mut low, mut high) = (first, last);
            while low < high {
                let middle = (low + high) / 2;
                let there = if a <= b { shown(middle) >= f } else { shown(middle) <= f };
                if there { high = middle } else { low = middle + 1 }
            }
            at.push(low);
        }
    }
    at.retain(|f| (first..=last).contains(f));
    at.sort_unstable();
    at.dedup();
    // (Playing finds what is left out.)
    let step = at.len().div_ceil(TURNS).max(1);
    at.into_iter().step_by(step).collect()
}

/// [`turns`] of one clip, at most.
const TURNS: usize = 2000;

type Nests = HashMap<*const Project, Arc<Vec<i64>>>;

/// [`turns`] of all of a nested sequence's clips.
fn all_turns(p: &Project, nests: &mut Nests) -> Arc<Vec<i64>> {
    if let Some(t) = nests.get(&std::ptr::from_ref(p)) {
        return t.clone();
    }
    let mut all: Vec<i64> =
        p.clips.iter().filter(|c| c.kind != ClipKind::Audio).flat_map(|c| turns(p, c, nests)).collect();
    all.sort_unstable();
    all.dedup();
    let all = Arc::new(all);
    nests.insert(p, all.clone());
    all
}

/// Goes through a project and has made what its frames will need, the nearest to the playhead
/// first. Small steps: whoever has something to draw does that in between.
#[derive(Default)]
pub struct Walk {
    project: Option<ValidProject>,
    /// The monitor's size and how many times its pictures are halved, as they were last, and as
    /// each number of halvings had it last (playing and at rest may differ).
    view: View,
    views: Vec<View>,
    /// Frames to look at, the nearest first.
    frames: VecDeque<i64>,
    /// Frames with files nobody had read, by file.
    lacking: HashMap<PathBuf, HashSet<i64>>,
    /// The frame whose clips may be changed next.
    likely: Option<i64>,
    /// (Nobody changes a clip's noise reduction then.)
    playing: bool,
    /// While playing: frames that come soon, the next one first, and how far that goes.
    coming: VecDeque<i64>,
    reached: Option<i64>,
    /// Frames of the project as it is that need no other look, with how often they are halved.
    seen: HashSet<(i64, u8)>,
}

/// A size a monitor is drawn at, and [`Engine::set_reduce`].
type View = ((u32, u32), u8);

impl Walk {
    /// The project as it is now, the playhead's time, and the monitor's size and how many times
    /// its pictures are halved ([`Engine::set_reduce`]). What was looked at already, and has not
    /// changed, is not looked at again.
    pub fn follow(&mut self, project: &ValidProject, time: Time, view: ((u32, u32), u8)) {
        let p: &Project = project;
        let here = p.frame_rate.frame_floor(time);
        (self.likely, self.playing) = (Some(here), false);
        let before = self.project.replace(project.clone());
        let drawn = self.views.contains(&view);
        self.view = view;
        if !drawn {
            self.views.retain(|v| v.1 != view.1);
            self.views.push(view);
        }
        if before.as_ref().is_some_and(|b| ValidProject::ptr_eq(b, project)) && drawn {
            return;
        }
        self.seen.clear();
        (self.coming, self.reached) = Default::default();
        let same = before.as_deref().filter(|b| {
            drawn
                && (b.width, b.height, b.frame_rate) == (p.width, p.height, p.frame_rate)
                && b.media.len() == p.media.len()
                && b.media.iter().zip(&p.media).all(|(a, b)| Arc::ptr_eq(a, b))
        });
        let old: HashMap<&ClipId, &Arc<splice_model::schema::Clip>> =
            same.iter().flat_map(|b| b.clips.iter()).map(|c| (&c.id, c)).collect();
        let last = p.frame_rate.frame_floor(p.timeline_end());
        let mut frames: HashSet<i64> = if same.is_some() { self.frames.drain(..).collect() } else { HashSet::new() };
        if same.is_none() {
            self.lacking.clear();
        }
        let mut nests = Nests::new();
        for c in p.clips.iter().filter(|c| c.kind != ClipKind::Audio) {
            if old.get(&c.id).is_some_and(|o| Arc::ptr_eq(o, c)) {
                continue;
            }
            frames.extend(turns(p, c, &mut nests).iter().map(|f| f.clamp(&0, &last)));
        }
        // (All captions are drawn alike.)
        if same.is_none_or(|b| b.captions != p.captions)
            && let Some(c) = p.captions.iter().flatten().find(|c| !c.text.trim().is_empty())
        {
            frames.insert(p.frame_rate.frame_ceil(c.start).clamp(0, last));
        }
        let mut frames: Vec<i64> = frames.into_iter().collect();
        frames.sort_by_key(|f| ((f - here).unsigned_abs(), *f));
        self.frames = frames.into();
    }

    /// Looks at one frame. False when there is nothing left to look at.
    pub fn step(&mut self, engine: &mut Engine, gpu: &Gpu) -> bool {
        for path in std::mem::take(&mut engine.ahead.news) {
            self.frames.extend(self.lacking.remove(&path).into_iter().flatten());
        }
        if let Some(f) = self.coming.pop_front() {
            self.look(engine, gpu, f, true);
        } else if let Some(f) = self.frames.pop_front() {
            self.look(engine, gpu, f, false);
        } else if let (Some(f), Some(project)) = (self.likely.take(), &self.project) {
            let mut into = Ahead::default();
            for next in [Next::Colour, Next::Noise] {
                if next == Next::Noise && self.playing {
                    break;
                }
                for view in &self.views {
                    // (A frame that cannot be planned says so when it is drawn.)
                    let _ = ahead(engine, gpu, project, f, *view, next, &mut into);
                }
            }
            gpu.prepare(into, false);
        } else {
            return false;
        }
        true
    }

    /// Has made what a frame takes, `soon`: before all that is made ahead for later.
    fn look(&mut self, engine: &mut Engine, gpu: &Gpu, frame: i64, soon: bool) {
        let Some(project) = &self.project else { return };
        if self.seen.len() >= SEEN {
            self.seen.clear();
        }
        let mut into = Ahead::default();
        // (What comes soon is drawn as it is now.)
        for view in self.views.iter().filter(|v| !soon || **v == self.view) {
            if self.seen.contains(&(frame, view.1)) {
                continue;
            }
            match ahead(engine, gpu, project, frame, *view, Next::Nothing, &mut into) {
                Ok(files) if files.is_empty() => drop(self.seen.insert((frame, view.1))),
                Ok(files) => files.into_iter().for_each(|f| {
                    self.lacking.entry(f).or_default().insert(frame);
                }),
                Err(e) => log::debug!("nothing is made ahead for frame {frame}: {e}"),
            }
        }
        gpu.prepare(into, soon);
    }

    /// While playing, at each of its frames after [`Walk::follow`]: what the frames up to
    /// [`LOOKAHEAD`] from here take is made before all else. It looks at the last of them now, and
    /// [`Walk::step`] at those before it that nobody has looked at.
    pub fn play(&mut self, engine: &mut Engine, gpu: &Gpu, time: Time, rate: f64) {
        self.playing = true;
        let Some(p) = self.project.as_deref() else { return };
        let (here, end) = (p.frame_rate.frame_floor(time), p.frame_rate.frame_floor(p.timeline_end()));
        let far = here + (p.frame_rate.as_f64() * LOOKAHEAD * rate) as i64;
        // (At twice the speed every second frame is shown.)
        let stride = rate.abs().round().max(1.0) as i64 * if rate < 0.0 { -1 } else { 1 };
        let to_come = |f: i64| (f - here) * stride.signum() > 0;
        let from = match self.reached {
            Some(r) if r == here || (to_come(r) && (far - r) * stride.signum() >= 0) => r,
            _ => {
                self.coming.clear();
                here
            }
        };
        let steps = ((far - from) / stride).max(0);
        self.coming.extend((1..=steps).map(|n| from + n * stride).filter(|f| (0..=end).contains(f)));
        self.reached = Some(from + steps * stride);
        self.coming.retain(|f| to_come(*f));
        if let Some(f) = self.coming.pop_back() {
            self.look(engine, gpu, f, true);
        }
    }

    /// The project closes.
    pub fn stop(&mut self, gpu: &Gpu) {
        *self = Walk::default();
        gpu.prepare_none();
    }
}

/// [`Engine::ahead`] for one of the ways a monitor is drawn.
fn ahead(
    engine: &mut Engine,
    gpu: &Gpu,
    project: &Project,
    frame: i64,
    (size, reduce): View,
    next: Next,
    into: &mut Ahead,
) -> Result<HashSet<PathBuf>> {
    let now = std::mem::replace(&mut engine.reduce, reduce);
    let lacks = engine.ahead(gpu, project, frame, size, next, into);
    engine.reduce = now;
    lacks
}

/// Seconds of playing at normal speed.
const LOOKAHEAD: f64 = 3.0;
/// Frames remembered as looked at.
const SEEN: usize = 100_000;
