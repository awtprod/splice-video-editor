//! The multi-angle viewer: every angle of a multicam clip, live, in a grid (the reference's
//! multicam monitor, `multicam.js` and `multicam.css`).
//!
//! Up to four angles show 2 × 2, more 3 × 3, in angle order, each fitted inside its tile. The
//! angle on screen has a yellow border (red while playing); an angle that does not cover the
//! multicam's time at the playhead shows its nearest frame dimmed to 15 %. Tiles read their
//! frames at the multicam's own time (`MulticamPosition::time`), so they stay in sync with the
//! program. [`GridReport::tiles`] gives each tile's rectangle, so the application can draw
//! labels and take clicks (an angle switch is `splice_model::edit::multicam::switch_angle`).

use std::sync::Arc;
use std::time::Instant;

use splice_model::Project;
use splice_render::{Affine, BlendSpace, Gpu, GpuFrame, Layer};

use crate::nest::{MulticamPosition, Nesting};
use crate::plan::{self, Content, FramePlan, LayerPlan, Pick, SequenceId, Strictness, TransformValues};
use crate::render::Engine;
use crate::{EngineError, Notice, NoticeKind, Result};

/// Grid background (`.multicam-grid`).
const BACKGROUND: [u8; 4] = [0x0c, 0x0e, 0x0d, 255];
/// A tile's border (white at 14 % over the tile), the active angle's, and while playing.
const BORDER: [u8; 4] = [0x33, 0x36, 0x35, 255];
const ACTIVE: [u8; 4] = [0xf0, 0xc4, 0x3c, 255];
const RECORDING: [u8; 4] = [0xe8, 0x48, 0x48, 255];
const TILE: [u8; 4] = [0, 0, 0, 255];
/// Gap and padding (4 CSS pixels) and border (2) at a 540-line monitor, scaled with the target.
const GAP: f64 = 4.0;
const EDGE: f64 = 2.0;

/// One tile of the grid.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct GridTile {
    /// The angle (0-based).
    pub angle: usize,
    /// The tile's rectangle in target pixels: x, y, width, height (border included).
    pub rect: [f64; 4],
    /// The angle is on screen.
    pub active: bool,
    /// The angle covers the multicam's time at the playhead.
    pub in_range: bool,
    /// The angle's name (`name`, else its media's).
    pub name: String,
    /// The file and frame shown, if any.
    pub source: Option<(String, u64)>,
}

/// What [`Engine::render_multicam`] drew.
#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct GridReport {
    pub columns: u32,
    pub rows: u32,
    pub tiles: Vec<GridTile>,
    pub notices: Vec<Notice>,
    pub timings: crate::FrameTimings,
}

/// The grid's tile rectangles for `angles` angles in a `w`×`h` target.
pub fn grid_layout(angles: usize, w: u32, h: u32) -> (u32, u32, Vec<[f64; 4]>) {
    let (cols, rows) = if angles <= 4 { (2, 2) } else { (3, 3) };
    let unit = (h as f64 / 540.0).max(1.0);
    let gap = (GAP * unit).round();
    let tw = (w as f64 - gap * (cols as f64 + 1.0)) / cols as f64;
    let th = (h as f64 - gap * (rows as f64 + 1.0)) / rows as f64;
    let rects = (0..angles.min(9))
        .map(|i| {
            let (c, r) = ((i % cols as usize) as f64, (i / cols as usize) as f64);
            [gap + c * (tw + gap), gap + r * (th + gap), tw.max(1.0), th.max(1.0)]
        })
        .collect();
    (cols, rows, rects)
}

impl Engine {
    /// Draws every angle of the multicam clip at `position` (see [`crate::multicam_at`]) into
    /// `target` (an `Rgba16Float` texture of any size, receiving premultiplied linear light, as
    /// [`Engine::render`]). `playing` turns the active angle's border red. Call it once per
    /// displayed frame for a live grid.
    pub fn render_multicam(
        &mut self,
        gpu: &Gpu,
        project: &Project,
        sequence: &SequenceId,
        position: &MulticamPosition,
        playing: bool,
        target: &wgpu::Texture,
    ) -> Result<GridReport> {
        let started = Instant::now();
        if !self.in_session {
            self.begin_frame();
        }
        self.start_over();
        // (Not as the engine's last picture was drawn, which may have been an export's.)
        self.drawing = crate::Strictness::Monitor;
        let seq = plan::sequence(project, sequence)?;
        let media = seq
            .media_by_id(&position.media)
            .filter(|m| m.multicam.is_some())
            .ok_or_else(|| EngineError::Plan(format!("no multicam clip with media id {:?}", position.media)))?;
        let count = media.multicam.as_ref().map_or(0, |m| m.angles.len());
        let (w, h) = (target.width(), target.height());
        let (columns, rows, rects) = grid_layout(count, w, h);
        let unit = (h as f64 / 540.0).max(1.0);
        let edge = (EDGE * unit).round();
        let mut report = GridReport { columns, rows, ..Default::default() };
        let mut notices = Vec::new();
        // Each angle's content at the multicam's time.
        let frame_plan = FramePlan {
            frame: 0,
            time: position.time,
            width: seq.width,
            height: seq.height,
            rate: seq.frame_rate,
            ops: Vec::new(),
            notices: Vec::new(),
        };
        let mut frame_report = crate::FrameReport::default();
        let mut pictures: Vec<(Option<Arc<GpuFrame>>, bool, Option<splice_render::LayerColour>)> = Vec::new();
        for (i, rect) in rects.iter().enumerate() {
            let (item, span) = splice_model::editorial::angle(seq, media, i).map_err(EngineError::Plan)?;
            let in_range = span.source_at(position.time).is_some();
            let (t, pick) = angle_time(&span, position);
            let name = media.multicam.as_ref().and_then(|m| m.angles[i].extra.get("name")).and_then(|v| v.as_str());
            let mut tile = GridTile {
                angle: i,
                rect: *rect,
                active: i == position.active,
                in_range,
                name: name.unwrap_or(&item.name).to_owned(),
                source: None,
            };
            let content = angle_content(seq, item, t, pick, &position.clip, &mut notices)?;
            let mut colour = None;
            let picture = match content {
                Some(content) => {
                    let chain = plan::media_chain(seq, item);
                    let layer = LayerPlan {
                        clip: position.clip.clone(),
                        track: 0,
                        content,
                        transform: TransformValues::IDENTITY,
                        opacity: 1.0,
                        gain: 1.0,
                        dip: None,
                        shift: [0.0; 2],
                        crop: None,
                        wipe: None,
                        // The viewer shows each angle's source, read as the program reads it
                        // (its input colour or LUT); the multicam clip's grade is the program's
                        // (its angle clips carry it, see `plan`).
                        input: plan::input_color(&chain),
                        colour: seq
                            .clip(&position.clip)
                            .and_then(|c| crate::colour::plan_input(c, &chain))
                            .map(Box::new),
                        secondaries: Vec::new(),
                        tracks: Vec::new(),
                        maps: Vec::new(),
                        follows: Vec::new(),
                        scene: None,
                        pin: None,
                        mode: splice_render::BlendMode::Normal,
                        // The viewer shows the angles' own pictures (no masks, key or
                        // stabilisation of the multicam clip).
                        fx: None,
                        finish: None,
                        denoise: None,
                    };
                    let before = frame_report.sources.len();
                    let p = self.picture_for(gpu, seq, &frame_plan, &layer, &mut frame_report)?;
                    tile.source = frame_report.sources.get(before).map(|(_, f, n)| (f.clone(), *n));
                    if let Some(f) = &p {
                        colour = self.colour(seq, &layer, f)?;
                    }
                    p
                }
                None => None,
            };
            pictures.push((picture, in_range, colour));
            report.tiles.push(tile);
        }
        notices.append(&mut frame_report.notices);
        report.timings = frame_report.timings;
        // Compose: background, each tile's border and black field, its picture fitted inside.
        let solid = |engine: &mut Engine, c: [u8; 4]| engine.solid_frame(gpu, c);
        let background = solid(self, BACKGROUND)?;
        let border = solid(self, BORDER)?;
        let active = solid(self, if playing { RECORDING } else { ACTIVE })?;
        let field = solid(self, TILE)?;
        let rect_of = |f: &GpuFrame, x: f64, y: f64, rw: f64, rh: f64| {
            Affine::scale(rw / f.width as f64, rh / f.height as f64).then(Affine::translate(x, y))
        };
        let t2 = Instant::now();
        let mut layers: Vec<Layer<'_>> =
            vec![Layer::new(&background, rect_of(&background, 0.0, 0.0, w as f64, h as f64))];
        for (tile, (picture, in_range, colour)) in report.tiles.iter().zip(&pictures) {
            let [x, y, rw, rh] = tile.rect;
            let frame = if tile.active { &active } else { &border };
            layers.push(Layer::new(frame, rect_of(frame, x, y, rw, rh)));
            let (ix, iy, iw, ih) = (x + edge, y + edge, (rw - 2.0 * edge).max(1.0), (rh - 2.0 * edge).max(1.0));
            layers.push(Layer::new(&field, rect_of(&field, ix, iy, iw, ih)));
            if let Some(p) = picture {
                let par = p.sample_aspect_ratio.map_or(1.0, |r| r.to_f64()).clamp(0.01, 100.0);
                let mut l = Layer::new(p, Affine::fit_into(p.width, p.height, par, ix, iy, iw, ih));
                l.colour = colour.clone();
                if !in_range {
                    l.opacity = 0.15;
                }
                layers.push(l);
            }
        }
        match self.options.blend {
            BlendSpace::Linear => {
                self.compositor_mut().compose(gpu, target, &layers)?;
            }
            BlendSpace::Signal => {
                let work = self.working_texture(gpu, w, h)?;
                self.compositor_mut().compose(gpu, &work, &layers)?;
                drop(layers);
                let encoding = self.monitor_encoding();
                self.to_linear(gpu, &work, target, encoding)?;
            }
        }
        self.finished()?;
        report.timings.composite_ms = t2.elapsed().as_secs_f64() * 1e3;
        report.timings.plan_ms = (started.elapsed().as_secs_f64() * 1e3
            - report.timings.composite_ms
            - report.timings.decode_ms
            - report.timings.upload_ms)
            .max(0.0);
        notices.sort_by(|a, b| format!("{a:?}").cmp(&format!("{b:?}")));
        notices.dedup();
        report.notices = notices;
        Ok(report)
    }
}

/// The source time an angle shows at the multicam's time, and how its frame is picked: inside
/// the angle, exactly the program's choice (the multicam time less the angle's offset plus its
/// `in`, picked forward, or as a reversed clip picks when the clip plays backwards); before the
/// angle starts, its first frame; after it ends, its last (dimmed by the caller).
pub(crate) fn angle_time(
    span: &splice_model::editorial::AngleSpan,
    position: &MulticamPosition,
) -> (splice_model::Time, Pick) {
    if span.source_at(position.time).is_some() {
        let t = position.time - span.offset + span.source_in;
        return (t, if position.reverse { Pick::Before } else { Pick::AtOrBefore });
    }
    match span.duration {
        Some(d) if position.time >= span.offset => (span.source_in + d, Pick::Before),
        _ => (span.source_in, Pick::AtOrBefore),
    }
}

/// What an angle's media shows at its source time `t`: a source frame, a still, a nested
/// sequence's frame or a black generator; `None` (with a notice) for what has no picture.
fn angle_content(
    seq: &Project,
    item: &splice_model::schema::Media,
    t: splice_model::Time,
    pick: Pick,
    clip: &splice_model::ClipId,
    notices: &mut Vec<Notice>,
) -> Result<Option<Content>> {
    let (root, sub_in) = plan::root_media(seq, item)?;
    if root.kind == splice_model::schema::MediaKind::Audio {
        return Ok(None);
    }
    if let Some(child) = root.nested_project.as_deref() {
        return crate::nest::nested_content(
            root,
            child,
            t + sub_in,
            pick,
            Strictness::Monitor,
            &Nesting::ROOT,
            clip,
            notices,
        )
        .map(Some);
    }
    if root.native_generator == Some(plan::GENERATOR_BLACK) {
        return Ok(Some(Content::Black));
    }
    if root.native_generator.is_some() || root.adjustment == Some(true) {
        notices.push(Notice { clip: Some(clip.clone()), kind: NoticeKind::NotRenderedYet("a generated angle".into()) });
        return Ok(None);
    }
    if root.offline == Some(true) {
        notices
            .push(Notice { clip: Some(clip.clone()), kind: NoticeKind::Warning(format!("{} is offline", root.name)) });
        return Ok(None);
    }
    if plan::is_still(root) {
        return Ok(Some(Content::Still { media: root.id.clone(), path: root.path.clone() }));
    }
    Ok(Some(Content::Video { media: root.id.clone(), path: root.path.clone(), time: t + sub_in, pick }))
}
