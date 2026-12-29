//! Depth: how far away everything in a clip's picture is, for masks that take what is between two
//! distances ([`splice_model::maps::DEPTH`]).
//!
//! The net looks at each frame by itself, on the processor ([`splice_models::depth`]); what it says is
//! held steady from frame to frame and kept as a map ([`splice_engine::maps`]). Beside the mask's
//! sliders there are two switches: one shows the depth on the monitor, what the mask takes tinted;
//! with the other a click in the picture sets the distance.

use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use egui::{Color32, ColorImage, CursorIcon, Mesh, Rect, Sense, Shape, TextureHandle, TextureOptions, Ui};
use splice_engine::maps::{About, Control, Data, Kind, Map, Of, Record, Shows, Take, coverage, depth_of};
use splice_model::maps::DEPTH;
use splice_model::schema::Clip;
use splice_model::track::Target;
use splice_model::{ClipId, Time, ValidProject};
use splice_models::depth::{self, Depth};
use splice_models::packs::named;

use crate::app::SpliceApp;
use crate::commands::Command;
use crate::effects::PictureMap;
use crate::grade::{self, Prop};
use crate::maps_ui::{Asked, MapEdit, Work};
use crate::subject::InFrame;

mod work;

pub(crate) use work::takes;

/// What the analysis is called in a map's description.
const BY: &str = "depth-anything-v2-small";
/// So long what was looked up of a map is good, where nothing else says that it changed.
const AGAIN: Duration = Duration::from_secs(1);
const OUTSIDE: &str = "Click inside the clip's picture.";
/// How far either way a click takes, percent, where the mask has no two ends yet.
const AROUND: f64 = 10.0;

/// A change of a depth mask that is not one of its sliders.
#[derive(Clone, Debug, PartialEq)]
pub enum DepthEdit {
    /// Takes what is as far away as the clip's own picture is at this place (0..1, from the left
    /// and the top) at the playhead.
    Distance { clip: ClipId, target: Target, at: [f64; 2] },
}

/// The switches beside the sliders.
#[derive(Default)]
pub struct DepthPanel {
    /// The monitor shows the depth.
    pub show: bool,
    /// The next click in the monitor sets the distance.
    pub picking: bool,
    /// What they were chosen for.
    held: Option<(ClipId, Target)>,
    /// What the monitor shows, and what of.
    view: Option<(View, TextureHandle)>,
    /// The next one, which is being made.
    next: Option<mpsc::Receiver<(View, Option<ColorImage>)>>,
    /// The frame of the map at the playhead, as far as nothing has changed.
    here: Option<Here>,
    /// How often that was looked up (tests).
    #[doc(hidden)]
    pub looked: usize,
    /// What the assistant's tool waits for.
    pub(crate) asked: Option<Wanted>,
}

/// Which frame of its map a mask reads.
struct Here {
    project: ValidProject,
    of: (ClipId, Target, i64),
    looked: Instant,
    found: Option<(String, u64)>,
}

/// A frame of a map, and what of it is taken.
#[derive(Clone, PartialEq)]
struct View {
    id: String,
    frame: u64,
    /// Which picture of the frame.
    record: Option<Record>,
    take: [f32; 3],
    invert: bool,
}

/// What a tool wants done once the depth is there.
pub(crate) struct Wanted {
    pub clip: ClipId,
    pub target: Target,
    pub time: Time,
    /// The place of the file's picture (0..1) whose distance is taken.
    pub at: Option<[f64; 2]>,
    /// The frame the assistant was shown there.
    pub seen: Option<InFrame>,
    /// Near, far and softness, as far as given.
    pub ends: [Option<f64>; 3],
}

impl DepthPanel {
    pub fn forget(&mut self) {
        *self = DepthPanel::default();
    }

    /// The monitor's picture of the depth is being made.
    pub fn busy(&self) -> bool {
        self.next.is_some()
    }

    /// Something of the maps has changed.
    pub(crate) fn look_again(&mut self) {
        self.here = None;
    }
}

/// The ends of a depth mask: near, far, softness.
const ENDS: [&str; 3] = ["near", "far", "softness"];

pub(crate) fn prop(target: Target, field: &str) -> Option<&'static Prop> {
    match target {
        Target::Mask(n) => grade::mask_prop(n, field),
        Target::Window(id) => grade::secondary_prop(id, &format!("window.{field}")),
    }
}

/// A mask's near, far and softness at a time of its clip, percent.
fn ends(c: &Clip, target: Target, local: Time) -> [f64; 3] {
    ENDS.map(|f| prop(target, f).map_or(0.0, |p| grade::value_at(c, p, local)))
}

/// The ends that take what is `depth` percent away: as far apart as they are, or a little either way.
fn round_a(depth: f64, [near, far, _]: [f64; 3]) -> [f64; 2] {
    let half = if near > 0.0 && far < 100.0 && far > near { (far - near) / 2.0 } else { AROUND };
    let end = |v: f64| (v.clamp(0.0, 100.0) * 10.0).round() / 10.0;
    [end((depth - half).min(100.0 - half)), end((depth + half).max(half))]
}

/// The depth of a map at a place (0..1), percent: the middle one of those around it.
pub(crate) fn there(map: &Map, [u, v]: [f64; 2]) -> Option<f64> {
    let Data::Depth(d) = &map.data else { return None };
    let (w, h) = (map.width as i64, map.height as i64);
    let (x, y) = ((u * w as f64).floor() as i64, (v * h as f64).floor() as i64);
    if !(0..w).contains(&x) || !(0..h).contains(&y) {
        return None;
    }
    let around = (-2..=2).flat_map(|b| (-2..=2).map(move |a| (x + a, y + b)));
    let inside = around.filter(|(x, y)| (0..w).contains(x) && (0..h).contains(y));
    let mut some: Vec<u16> = inside.map(|(x, y)| d[(y * w + x) as usize]).collect();
    some.sort_unstable();
    Some(f64::from(depth_of(some[some.len() / 2])))
}

// --------------------------------------------------------------------------------- the work

/// Who makes the maps of depth.
pub(crate) fn maker(app: &mut SpliceApp, a: Asked) -> Result<(About, Work), String> {
    if !app.has_pack(depth::PACK, Command::Map(MapEdit::Make(a.clip.clone(), a.target))) {
        let mb = named(depth::PACK).map_or(0, |p| p.megabytes());
        return Err(format!("The depth model ({mb} MB) is needed first: press Fetch, and the analysis then starts."));
    }
    let folder = app.models.folder().to_path_buf();
    let about = about(&a);
    let of = about.clone();
    let work = move |c: &Control| {
        // (Opened for the first picture: there may be none left to do.)
        let mut net = None;
        work::analyze(c, &a.path, &a.shows, &a.maps, &of, |p| {
            let net = match &mut net {
                Some(net) => net,
                none => none.insert(open(&folder)?),
            };
            net.of(&p.data, p.width, p.height).map_err(|e| e.to_string())
        })
    };
    Ok((about, Box::new(work)))
}

fn about(a: &Asked) -> About {
    About::new(Of::Depth, BY, Kind::Depth.version(), &a.file)
}

fn open(folder: &Path) -> Result<Depth, String> {
    let pack = named(depth::PACK).ok_or("There is no such model.")?;
    let file = pack.checked(folder, depth::FILE, &AtomicBool::new(false)).map_err(|e| e.to_string())?;
    Depth::open(&file, splice_models::net::threads()).map_err(|e| e.to_string())
}

// --------------------------------------------------------------------------------- the panel

impl SpliceApp {
    /// The depth mask in hand on the monitor: the open one of the effect controls, or the open
    /// correction's window.
    fn depth_in_hand(&self) -> Option<(Arc<Clip>, Target)> {
        let mask = self.mask_in_hand().map(|(c, n)| (c, Target::Mask(n)));
        let (c, t) = mask.or_else(|| self.secondary_in_hand().map(|(c, id)| (c, Target::Window(id))))?;
        (self.playhead_over(&c) && t.of(&c)?.shape == DEPTH).then_some((c, t))
    }

    /// Whether a click in the monitor sets a distance.
    pub(crate) fn depth_picking(&self) -> bool {
        self.depth.picking && self.depth_in_hand().is_some()
    }

    /// The switches of a depth mask, once there is a depth.
    pub(crate) fn depth_row(&mut self, ui: &mut Ui, clip: &Clip, target: Target) {
        if self.depth_map(clip, target).is_none() {
            return;
        }
        ui.horizontal_wrapped(|ui| {
            let tip = "The picture's depth in the monitor: near is light, far is dark. What the mask takes is tinted.";
            ui.toggle_value(&mut self.depth.show, "Show depth").on_hover_text(tip);
            let tip = "Click in the monitor on what the mask should take: near and far go round it.";
            ui.toggle_value(&mut self.depth.picking, "Set distance").on_hover_text(tip);
        });
    }

    /// The map of a depth mask at the playhead, its name and frame.
    fn depth_map(&mut self, clip: &Clip, target: Target) -> Option<(String, u64)> {
        let p = self.doc.project().clone();
        let frame = p.frame_rate.frame_floor(self.doc.editor.time);
        let of = (clip.id.clone(), target, frame);
        let same = |h: &&Here| ValidProject::ptr_eq(&h.project, &p) && h.of == of && h.looked.elapsed() < AGAIN;
        if let Some(h) = self.depth.here.as_ref().filter(same) {
            return h.found.clone();
        }
        self.depth.looked += 1;
        let maps = self.shared_maps();
        let found = || {
            let id = target.of(clip)?.map.as_ref()?.id.clone();
            let time = Shows::of(&p, &clip.id).ok()?.0.times(Some((frame, frame + 1))).next()?;
            let n = maps.at(&id, time)?;
            Some((id, n))
        };
        let found = found();
        self.depth.here = Some(Here { project: p, of, looked: Instant::now(), found: found.clone() });
        found
    }

    /// What the monitor shows of the depth in hand, and the click that sets a distance; whether that
    /// has the monitor to itself. `rect` is where the program picture is.
    pub(crate) fn depth_overlay(&mut self, ui: &mut Ui, rect: Rect) -> bool {
        let hand = self.depth_in_hand();
        let held = hand.as_ref().map(|(c, t)| (c.id.clone(), *t));
        if held != self.depth.held {
            // (Another mask is in hand than the one they were chosen for.)
            if self.depth.held.is_some() && held.is_some() {
                (self.depth.show, self.depth.picking) = (false, false);
                (self.depth.view, self.depth.next) = (None, None);
            }
            self.depth.held = held.or(self.depth.held.take());
        }
        let Some((clip, target)) = hand else { return false };
        if !self.depth.show && !self.depth.picking {
            (self.depth.view, self.depth.next) = (None, None);
            return false;
        }
        // (The map is of the file's picture, which the stabilisation moves.)
        let Some(map) = self.file_map(&clip.id, rect) else { return false };
        if self.depth.show {
            self.show_depth(ui, rect, &map, &clip, target);
        }
        if !self.depth.picking {
            return false;
        }
        let resp = ui.interact(rect, egui::Id::unique("depth-overlay"), Sense::click());
        if resp.hovered() {
            ui.ctx().set_cursor_icon(CursorIcon::Crosshair);
        }
        if resp.clicked()
            && let Some(p) = resp.interact_pointer_pos()
        {
            match map.seen(p) {
                Some((u, v)) => {
                    let edit = DepthEdit::Distance { clip: clip.id.clone(), target, at: [u, v] };
                    self.pending.push(Command::Depth(edit));
                }
                None => self.notify_failure(OUTSIDE),
            }
        }
        true
    }

    fn show_depth(&mut self, ui: &Ui, rect: Rect, map: &PictureMap, clip: &Clip, target: Target) {
        let Some((id, frame)) = self.depth_map(clip, target) else { return };
        let now = self.masked_clip(clip, target);
        let take = ends(&now, target, self.clip_local(clip)).map(|v| (v / 100.0) as f32);
        let invert = target.of(&now).is_some_and(|m| m.invert == Some(true));
        let record = self.shared_maps().record(&id, frame);
        let view = View { id, frame, record, take, invert };
        if let Some(Ok((view, picture))) = self.depth.next.as_ref().map(mpsc::Receiver::try_recv) {
            self.depth.next = None;
            // (Of a damaged one: nothing.)
            let picture = picture.unwrap_or_else(|| ColorImage::filled([1, 1], Color32::TRANSPARENT));
            self.depth.view = Some((view, ui.ctx().load_texture("depth", picture, TextureOptions::LINEAR)));
        }
        // (Until it is there the one before is shown: a moment.)
        if self.depth.next.is_none() && self.depth.view.as_ref().is_none_or(|(v, _)| *v != view) {
            let (maps, ctx, aspect) = (self.shared_maps(), ui.ctx().clone(), map.aspect);
            let (to, next) = mpsc::channel();
            let work = move || {
                let picture = maps.frame(&view.id, view.frame).and_then(|m| picture_of(&halved(&m)?, &view, aspect));
                let _ = to.send((view, picture));
                ctx.request_repaint();
            };
            if std::thread::Builder::new().name("splice-depth-view".into()).spawn(work).is_ok() {
                self.depth.next = Some(next);
            }
        }
        let Some((_, texture)) = &self.depth.view else { return };
        // (In squares: a lens correction bends it.)
        const N: u32 = 16;
        let mut mesh = Mesh::with_texture(texture.id());
        for j in 0..=N {
            for i in 0..=N {
                let (u, v) = (f64::from(i) / f64::from(N), f64::from(j) / f64::from(N));
                let uv = egui::pos2(u as f32, v as f32);
                mesh.vertices.push(egui::epaint::Vertex { pos: map.screen(u, v), uv, color: Color32::WHITE });
            }
        }
        for j in 0..N {
            for i in 0..N {
                let a = j * (N + 1) + i;
                mesh.add_triangle(a, a + 1, a + N + 1);
                mesh.add_triangle(a + 1, a + N + 1, a + N + 2);
            }
        }
        ui.painter_at(rect).add(Shape::mesh(mesh));
    }

    pub(crate) fn depth_edit(&mut self, e: DepthEdit) -> Result<(), String> {
        let DepthEdit::Distance { clip, target, at } = e;
        let depth = self.depth_at(&clip, target, at)?;
        self.take_distance(&clip, target, depth)?;
        self.depth.picking = false;
        Ok(())
    }

    /// Puts a depth mask's near and far round a distance, percent.
    pub(crate) fn take_distance(&mut self, clip: &ClipId, target: Target, depth: f64) -> Result<(), String> {
        let c = self.doc.project().clip(clip).cloned().ok_or("That clip is gone.")?;
        let [near, far] = round_a(depth, self.depth_ends(&c, target));
        self.set_ends(clip, target, [Some(near), Some(far), None])
    }

    /// Its near, far and softness at the playhead, percent.
    pub(crate) fn depth_ends(&self, c: &Clip, target: Target) -> [f64; 3] {
        ends(c, target, self.clip_local(c))
    }

    /// The depth of the frame of `c` at the playhead, if it is there.
    pub(crate) fn depth_here(&mut self, c: &Clip, target: Target) -> Option<Map> {
        let (id, n) = self.depth_map(c, target)?;
        self.shared_maps().frame(&id, n)
    }

    /// Stops what the assistant had asked for; what is done is kept.
    pub(crate) fn stop_depth(&mut self) {
        if self.depth.asked.take().is_some() {
            self.agent.far = None;
            let _ = self.map_edit(MapEdit::Stop);
        }
    }

    /// How far away the clip's picture is at a place at the playhead, percent.
    pub(crate) fn depth_at(&mut self, clip: &ClipId, target: Target, at: [f64; 2]) -> Result<f64, String> {
        let c = self.doc.project().clip(clip).cloned().ok_or("That clip is gone.")?;
        if !self.playhead_over(&c) {
            return Err("Move the playhead over the clip first.".into());
        }
        let map = self.depth_here(&c, target).ok_or_else(|| {
            format!("The depth is not worked out for this frame yet: press {} first.", Kind::Depth.button())
        })?;
        there(&map, at).ok_or_else(|| OUTSIDE.into())
    }

    /// Sets a depth mask's near, far and softness (a keyframed one at the playhead).
    pub(crate) fn set_ends(&mut self, clip: &ClipId, target: Target, to: [Option<f64>; 3]) -> Result<(), String> {
        let frame = self.doc.project().frame_rate.frame();
        let c = self.doc.project().clip(clip).cloned().ok_or("That clip is gone.")?;
        let local = self.clip_local(&c);
        if to == [None; 3] {
            return Ok(());
        }
        self.edit(|p, ctx, _| {
            grade::edit_clip(p, clip, ctx, |c| {
                for (field, v) in ENDS.iter().zip(to) {
                    if let (Some(p), Some(v)) = (prop(target, field), v) {
                        grade::set_value(c, p, local, v, frame);
                    }
                }
            })
        })?;
        Ok(())
    }
}

/// Every other sample each way: enough to look at.
fn halved(map: &Map) -> Option<Map> {
    let Data::Depth(d) = &map.data else { return None };
    let lines = d.chunks(map.width as usize).step_by(2);
    let half = lines.flat_map(|l| l.iter().step_by(2).copied()).collect();
    Some(Map { width: map.width.div_ceil(2), height: map.height.div_ceil(2), data: Data::Depth(half) })
}

/// A map as the monitor shows it: near light, far dark, and tinted where `view` takes it.
fn picture_of(map: &Map, view: &View, aspect: f64) -> Option<ColorImage> {
    const TINT: [f32; 3] = [255.0, 176.0, 32.0];
    let taken = coverage(map, &Take { depth: Some(view.take), feather: 0.0, expansion: 0.0 }, aspect);
    let (w, h) = (map.width as usize, map.height as usize);
    let Data::Depth(d) = &map.data else { return None };
    let mut pixels = Vec::with_capacity(w * h);
    for (i, v) in d.iter().enumerate() {
        let light = 235.0 - 2.15 * depth_of(*v).clamp(0.0, 100.0);
        let at = [i % w, i / w].map(|v| v as f64 + 0.5);
        let t = taken.at(at[0] / w as f64, at[1] / h as f64) as f32;
        let t = 0.55 * if view.invert { 1.0 - t } else { t };
        let [r, g, b] = TINT.map(|c| (light * (1.0 - t) + c * (0.35 + light / 390.0) * t) as u8);
        pixels.push(Color32::from_rgb(r, g, b));
    }
    Some(ColorImage::new([w, h], pixels))
}

#[cfg(test)]
mod tests;
