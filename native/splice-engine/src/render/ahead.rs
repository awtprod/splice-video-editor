//! Pipelines made before the playhead needs them.
//!
//! A pipeline can take most of a second to make (`splice_render`'s `pipelines` module). Which ones
//! a frame takes is known without drawing it: [`Engine::ahead`] plans it, puts a tiny picture of
//! the right kind in place of each file's, and asks the compositor. What a file's pictures are
//! like ([`Shape`]) comes from whoever has read it ([`Engine::know`]: the application reads every
//! file of a project when it opens), or from the first picture the engine draws of it.
//!
//! A [`Walk`] goes through a project this way, one frame at a time, from the playhead outwards.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;
use std::sync::Arc;

use splice_media::{AlphaMode, ColorInfo, Pixel, Plane, Time, VideoFrame, frame::layout_of};
use splice_model::{ClipId, Project, ValidProject, schema::ClipKind};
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
        }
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
        }
    }

    /// Of the proxy of a file whose pictures are like this (`splice_media::proxy`).
    fn proxy(&self) -> Option<Shape> {
        let layout = layout_of(Pixel::YUV422P10LE)?;
        Some(Shape { layout, size: splice_media::proxy::size(self.full, 1), ..self.clone() })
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
        Some(Shape { layout, color, alpha: AlphaMode::Premultiplied, size, full, aspect: None })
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
        let f = Arc::new(f);
        if engine.ahead.stand_ins.len() >= KINDS {
            engine.ahead.stand_ins.clear();
        }
        engine.ahead.stand_ins.insert(key, f.clone());
        Ok(f)
    }
}

/// Stand-ins kept.
const KINDS: usize = 64;

/// What the engine knows of its files, for pipelines ahead.
#[derive(Default)]
pub(super) struct Known {
    shapes: HashMap<std::path::PathBuf, Arc<Shape>>,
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

    /// A picture of a file as it was read.
    pub(super) fn read(&mut self, path: &Path, frame: &VideoFrame) {
        if !self.shapes.get(path).is_some_and(|s| s.is_of(frame)) {
            self.shapes.insert(path.to_path_buf(), Arc::new(Shape::of(frame)));
        }
    }

    /// One developed from a camera's RAW file.
    pub(super) fn developed(&mut self, path: &Path, frame: &GpuFrame) {
        if !self.shapes.contains_key(path) {
            self.shapes.insert(path.to_path_buf(), Arc::new(Shape::made(frame)));
        }
    }
}

impl Engine {
    /// Tells the engine what a file's pictures are like, before it opens it.
    pub fn know(&mut self, path: &Path, shape: Shape) {
        self.ahead.shapes.insert(path.to_path_buf(), Arc::new(shape));
    }

    /// Adds the pipelines that frame `frame` of a sequence takes on a target of `size` to `into`,
    /// for `Gpu::prepare`; with `likely` those of a first grade, a first correction and a first
    /// hidden part of the clips on it instead. Nothing is decoded and nothing drawn. False if what
    /// some file's pictures are like is not known yet: their layers are left out.
    pub fn ahead(
        &mut self,
        gpu: &Gpu,
        seq: &Project,
        frame: i64,
        size: (u32, u32),
        likely: bool,
        into: &mut Ahead,
    ) -> Result<bool> {
        let mut plan = plan::plan_frame(seq, frame, Strictness::Monitor)?;
        if self.captions {
            plan.ops.extend(crate::captions::layers(seq, plan.time).map(Op::Layer));
        }
        std::mem::swap(&mut self.chains, &mut self.ahead.chains);
        let known = self.ahead_plan(gpu, seq, &plan, size, likely, into);
        std::mem::swap(&mut self.chains, &mut self.ahead.chains);
        known
    }

    fn ahead_plan(
        &mut self,
        gpu: &Gpu,
        seq: &Project,
        plan: &FramePlan,
        (ow, oh): (u32, u32),
        likely: bool,
        into: &mut Ahead,
    ) -> Result<bool> {
        let mut all = true;
        for l in plan.layers() {
            let Some(p) = self.stand_in(gpu, seq, plan, l, likely, into, &mut all)? else { continue };
            let mut colour = self.colour(seq, l, &p.frame)?;
            if l.content == Content::Adjustment {
                if !likely && l.opacity > 0.0 && (colour.is_some() || l.is_finished()) {
                    let finish = match l.is_finished() {
                        true => Some(self.finish(seq, l, &p, plan.height)?.unwrap_or_default()),
                        false => None,
                    };
                    let windowed = l.adjusts_in_a_window(colour.as_ref());
                    self.compositor.ahead_adjust(colour.as_ref(), windowed, finish.as_ref(), plan.height, into);
                }
                continue;
            }
            let mut finish = self.finish(seq, l, &p, plan.height)?;
            if likely && (l.content == Content::Black || p.title.is_some()) {
                continue;
            }
            let mut fx = self.layer_masks(seq, l, &p, false);
            if let Some(s) = l.fx.as_ref().and_then(|x| x.stabilize.as_ref()).filter(|_| !p.raw)
                && (self.stab_ready.contains(&s.analysis)
                    || self.stabilizer.as_ref().is_some_and(|z| z.finished(&s.analysis)))
            {
                let inner = Affine::scale(1.01, 1.01);
                fx.get_or_insert_default().stabilised = Some(splice_render::Stabilised { inner });
            }
            let mut drawn = Layer { fx, ..self.layer(plan, l, &p, ow, oh) };
            for (colour, blurred) in match likely {
                false => vec![(colour.take(), None)],
                true => likely_colours(),
            } {
                drawn.colour = colour;
                drawn.finish = finish.take().or(blurred);
                self.compositor.ahead(gpu, &drawn, into)?;
            }
        }
        Ok(all)
    }

    /// A picture like the layer's (`None`: it has none, or what it is like is not known).
    #[allow(clippy::too_many_arguments)]
    fn stand_in(
        &mut self,
        gpu: &Gpu,
        seq: &Project,
        plan: &FramePlan,
        l: &LayerPlan,
        likely: bool,
        into: &mut Ahead,
        all: &mut bool,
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
                    && !likely
                {
                    *all &= self.ahead_plan(gpu, child, plan, size, false, into)?;
                }
                let Some(shape) = Shape::nested(size, (plan.width, plan.height)) else { return Ok(None) };
                return Ok(Some(Picture::at(shape.stand_in(self, gpu, 0)?)));
            }
        };
        let m = seq.media_by_id(media).ok_or_else(|| missing(media))?;
        let Some(path) = self.resolve(m) else { return Ok(None) };
        let shape = match self.ahead.shapes.get(&path) {
            Some(s) => s.clone(),
            None => {
                *all = false;
                // A proxy nobody has read yet: what its original says of it.
                let original = self.original_of(m).filter(|o| *o != path);
                let like = original.and_then(|o| self.ahead.shapes.get(&o)?.proxy());
                let Some(like) = like else { return Ok(None) };
                Arc::new(like)
            }
        };
        // (A developed picture has its colour already.)
        if self.raw.format(m, &path).is_some() {
            return Ok(Some(Picture::developed(shape.stand_in(self, gpu, 0)?)));
        }
        let (color, _) = self.reading(m, l, shape.color);
        let shape = Shape { color, ..(*shape).clone() };
        Ok(Some(Picture::at(shape.stand_in(self, gpu, self.reduce)?)))
    }
}

/// What someone may well do next to a clip: grade it, correct a part of it, hide a part.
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
    vec![
        of(true, None),
        of(false, Some(some.clone())),
        of(true, Some(some)),
        of(false, Some(hides.clone())),
        of(true, Some(hides)),
    ]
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
    /// Frames with files nobody had read, and how many files were known then.
    lacking: Vec<i64>,
    known: usize,
    /// The frame whose clips may be changed next.
    likely: Option<i64>,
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
        self.likely = Some(here);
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
        let same = before.as_deref().filter(|b| {
            drawn
                && (b.width, b.height, b.frame_rate) == (p.width, p.height, p.frame_rate)
                && b.media.len() == p.media.len()
                && b.media.iter().zip(&p.media).all(|(a, b)| Arc::ptr_eq(a, b))
        });
        let old: HashMap<&ClipId, &Arc<splice_model::schema::Clip>> =
            same.iter().flat_map(|b| b.clips.iter()).map(|c| (&c.id, c)).collect();
        let last = p.frame_rate.frame_floor(p.timeline_end());
        let mut seen: HashSet<i64> = if same.is_some() { self.frames.drain(..).collect() } else { HashSet::new() };
        self.lacking.retain(|_| same.is_some());
        for c in p.clips.iter().filter(|c| c.kind != ClipKind::Audio) {
            if old.get(&c.id).is_some_and(|o| Arc::ptr_eq(o, c)) {
                continue;
            }
            // (Its first and its last frame may be in a transition, and a grade is on its way
            // between two of its keyframes in the middle.)
            let (a, b) = (p.frame_rate.frame_floor(c.start), p.frame_rate.frame_floor(c.end()) - 1);
            seen.extend([a, a + (b - a) / 2, b.max(a)].map(|f| f.clamp(0, last)));
        }
        let mut frames: Vec<i64> = seen.into_iter().collect();
        frames.sort_by_key(|f| ((f - here).unsigned_abs(), *f));
        self.frames = frames.into();
    }

    /// Looks at one frame. False when there is nothing left to look at.
    pub fn step(&mut self, engine: &mut Engine, gpu: &Gpu) -> bool {
        let known = engine.ahead.shapes.len();
        if known != self.known {
            self.known = known;
            self.frames.extend(self.lacking.drain(..));
        }
        let Some(project) = &self.project else { return false };
        let (frame, likely) = match self.frames.pop_front() {
            Some(f) => (f, false),
            None => match self.likely.take() {
                Some(f) => (f, true),
                None => return false,
            },
        };
        let mut into = Ahead::default();
        let mut lacks = false;
        for view in &self.views {
            match look(engine, gpu, project, frame, *view, likely, &mut into) {
                Ok(all) => lacks |= !all && !likely,
                // (A frame that cannot be planned says so when it is drawn.)
                Err(e) => log::debug!("nothing is made ahead for frame {frame}: {e}"),
            }
        }
        if lacks {
            self.lacking.push(frame);
        }
        gpu.prepare(into, false);
        true
    }

    /// While playing, looks at the frame the playhead reaches in [`LOOKAHEAD`] and puts what it
    /// takes before all else that is made ahead.
    pub fn play(&mut self, engine: &mut Engine, gpu: &Gpu, project: &ValidProject, time: Time, rate: f64) {
        if self.frames.is_empty() && gpu.pipelines().1 == 0 {
            return;
        }
        let far = (project.frame_rate.as_f64() * LOOKAHEAD * rate) as i64;
        let frame = project.frame_rate.frame_floor(time) + far;
        if frame < 0 || frame > project.frame_rate.frame_floor(project.timeline_end()) {
            return;
        }
        let mut into = Ahead::default();
        if look(engine, gpu, project, frame, self.view, false, &mut into).is_ok() {
            gpu.prepare(into, true);
        }
    }

    /// The project closes.
    pub fn stop(&mut self, gpu: &Gpu) {
        *self = Walk::default();
        gpu.prepare_none();
    }
}

/// [`Engine::ahead`] for one of the ways a monitor is drawn.
fn look(
    engine: &mut Engine,
    gpu: &Gpu,
    project: &Project,
    frame: i64,
    (size, reduce): View,
    likely: bool,
    into: &mut Ahead,
) -> Result<bool> {
    let now = std::mem::replace(&mut engine.reduce, reduce);
    let known = engine.ahead(gpu, project, frame, size, likely, into);
    engine.reduce = now;
    known
}

/// Seconds of playing at normal speed.
const LOOKAHEAD: f64 = 3.0;
