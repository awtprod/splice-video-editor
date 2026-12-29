//! Depth: how far away everything in a clip's picture is, for masks that take what is between two
//! distances ([`splice_model::maps::DEPTH`]).
//!
//! The net looks at each frame by itself, on the processor ([`splice_models::depth`]); what it says is
//! held steady from frame to frame and kept as a map ([`splice_engine::maps`]). Beside the mask's
//! sliders there are two switches: one shows the depth on the monitor, what the mask takes tinted;
//! with the other a click in the picture sets the distance.

use std::collections::HashSet;
use std::ops::RangeInclusive;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use egui::{Color32, ColorImage, CursorIcon, Mesh, Rect, Sense, Shape, TextureHandle, TextureOptions, Ui};
use splice_engine::maps::{
    About, CANCELLED, Control, Data, Frames, Go, Kind, Made, Map, Maps, Of, Rgb, Shows, Take, Writer, coverage,
    depth_of, depth_value,
};
use splice_model::maps::DEPTH;
use splice_model::schema::Clip;
use splice_model::track::Target;
use splice_model::{ClipId, Time};
use splice_models::depth::{self, Depth, Steady, crisp, range};
use splice_models::packs::named;

use crate::app::SpliceApp;
use crate::commands::Command;
use crate::effects::PictureMap;
use crate::grade::{self, Prop};
use crate::maps_ui::{Asked, MapEdit, Work};

/// What the analysis is called in a map's description.
const BY: &str = "depth-anything-v2-small";
/// Frames looked at to see how deep a shot is, before its first is written.
const AHEAD: usize = 4;
/// Frames that are looked for between two questions whether to go on.
const PART: usize = 64;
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
    /// What the assistant's tool waits for.
    pub(crate) asked: Option<Wanted>,
}

/// A frame of a map, and what of it is taken.
#[derive(PartialEq)]
struct View {
    id: String,
    frame: u64,
    take: [f32; 3],
    invert: bool,
}

/// What a tool wants done once the depth is there.
pub(crate) struct Wanted {
    pub clip: ClipId,
    pub target: Target,
    pub time: Time,
    pub at: Option<[f64; 2]>,
    /// Near, far and softness, as far as given.
    pub ends: [Option<f64>; 3],
}

impl DepthPanel {
    pub fn forget(&mut self) {
        *self = DepthPanel::default();
    }
}

/// The ends of a depth mask: near, far, softness.
const ENDS: [&str; 3] = ["near", "far", "softness"];

fn prop(target: Target, field: &str) -> Option<&'static Prop> {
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
        analyze(c, &a.path, &a.shows, &a.maps, &of, |p| {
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
    About::new(Of::Depth, BY, depth::VERSION, &a.file)
}

fn open(folder: &Path) -> Result<Depth, String> {
    let pack = named(depth::PACK).ok_or("There is no such model.")?;
    let file = pack.checked(folder, depth::FILE, &AtomicBool::new(false)).map_err(|e| e.to_string())?;
    Depth::open(&file, splice_models::net::threads()).map_err(|e| e.to_string())
}

/// Works out the depth of what a clip shows, as far as it is not there: `net` gives the disparities of
/// a picture.
fn analyze(
    c: &Control,
    path: &Path,
    shows: &Shows,
    maps: &Arc<Maps>,
    of: &About,
    net: impl FnMut(&Rgb) -> Result<Vec<f32>, String>,
) -> Result<Made, String> {
    let mut frames = Frames::open(path, depth::size(16.0 / 9.0).0)?;
    let (first, last) = frames.shown(shows);
    // (And the ones beside them, to go on from. Each is read, which takes a while for a long clip.)
    let near = first.saturating_sub(1) as u64..=last as u64 + 1;
    let mut have: HashSet<usize> = HashSet::new();
    for n in near.clone().step_by(PART) {
        match c.step(0, last - first + 1) {
            Go::On => {}
            Go::Stop => return Ok(Made { id: of.id(), source: shows.range(), frames: 0, stopped: true }),
            Go::Cancel => return Err(CANCELLED.into()),
        }
        let part = n..=(n + PART as u64 - 1).min(*near.end());
        have.extend(maps.frames(&of.id(), part).into_iter().map(|n| n as usize));
    }
    if (first..=last).all(|n| have.contains(&n)) {
        return Ok(Made { id: of.id(), source: shows.range(), frames: 0, stopped: false });
    }
    let mut to = maps.write(of)?;
    match fill(c, &mut frames, first..=last, &have, maps, &mut to, net) {
        Ok(stopped) => Ok(Made { id: of.id(), source: shows.range(), frames: to.written(), stopped }),
        Err(e) => {
            if e == CANCELLED {
                to.forget()?;
            }
            Err(e)
        }
    }
}

/// Puts what is missing there; whether it was stopped. A part beside one that is there goes on from
/// that, forwards or backwards.
fn fill(
    c: &Control,
    frames: &mut Frames,
    shown: RangeInclusive<usize>,
    have: &HashSet<usize>,
    maps: &Maps,
    to: &mut Writer,
    mut net: impl FnMut(&Rgb) -> Result<Vec<f32>, String>,
) -> Result<bool, String> {
    // (The net sees them upright; what it says is held steady and kept as they are stored.)
    let upright = frames.upright;
    let on_its_side = upright.quarters % 2 == 1;
    let seen = depth::size(if on_its_side { 1.0 / frames.aspect } else { frames.aspect });
    let (w, h) = upright.size(seen);
    let mut net = |p: &Rgb| Ok::<_, String>(upright.back_values(&net(&upright.turned(p))?, seen));
    let left = shown.clone().filter(|n| !have.contains(n)).count();
    let go = |done| match c.step(done, left) {
        Go::On => Ok(true),
        Go::Stop => Ok(false),
        Go::Cancel => Err(CANCELLED.to_string()),
    };
    for (order, beside) in parts(shown, have) {
        let mut steady = Steady::default();
        if let Some(n) = beside
            && let Some(Map { width, height, data: Data::Depth(d) }) = maps.frame(to.id(), n as u64)
            && (width, height) == (w, h)
        {
            let picture = frames.read(n, w, h)?;
            steady = Steady::after(d.into_iter().map(depth_of).collect(), &picture.data, w, h);
        }
        for (k, n) in order.iter().enumerate() {
            if !go(to.written())? {
                return Ok(true);
            }
            let picture = frames.read(*n, w, h)?;
            let disparity = net(&picture)?;
            let mut percent = match steady.next(&disparity, &picture.data, w, h) {
                Some(p) => p,
                None => {
                    // How deep the shot is: a little of what comes counts too, but not a thing that comes
                    // so near that all there is now would lie at the far end.
                    let [mut far, near] = range(&disparity);
                    let mut nearest = near;
                    for i in ahead(k, order.len()) {
                        if !go(to.written())? {
                            return Ok(true);
                        }
                        let [a, b] = range(&net(&frames.read(order[i], w, h)?)?);
                        (far, nearest) = (far.min(a), nearest.max(b));
                    }
                    steady.begin(&disparity, &picture.data, w, h, [far, nearest.min(2.0 * near)])
                }
            };
            crisp(&mut percent, w);
            let data = Data::Depth(percent.into_iter().map(stored).collect());
            to.put(*n as u64, frames.span(*n), &Map { width: w, height: h, data })?;
        }
    }
    Ok(false)
}

/// A depth in steps of a twentieth of a percent, a tenth of what the net is off from one picture to the
/// next: that packs to less than half.
fn stored(percent: f32) -> u16 {
    depth_value(percent).saturating_add(8) & !15
}

/// The frames of `of` that are not there, in unbroken parts, each in the order it is worked out in: on
/// from the frame before it, or back from the one after it, which is the second of each.
fn parts(of: RangeInclusive<usize>, have: &HashSet<usize>) -> Vec<(Vec<usize>, Option<usize>)> {
    let mut out: Vec<(Vec<usize>, Option<usize>)> = Vec::new();
    for n in of.filter(|n| !have.contains(n)) {
        match out.last_mut() {
            Some((part, _)) if part.last() == Some(&(n - 1)) => part.push(n),
            _ => out.push((vec![n], None)),
        }
    }
    for (part, beside) in &mut out {
        let (first, last) = (part[0], part[part.len() - 1]);
        *beside = first.checked_sub(1).filter(|n| have.contains(n));
        if beside.is_none() && have.contains(&(last + 1)) {
            *beside = Some(last + 1);
            part.reverse();
        }
    }
    out
}

/// Which of `n` frames are looked at when a shot begins with frame `k`: spread over what is left (of a
/// few frames, fewer).
fn ahead(k: usize, n: usize) -> impl Iterator<Item = usize> {
    let left = n - k - 1;
    let some = AHEAD.min(left / 6);
    (1..=some).map(move |i| k + left * i / some)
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
        let id = target.of(clip)?.map.as_ref()?.id.clone();
        let p = self.doc.project().clone();
        let (shows, _) = Shows::of(&p, &clip.id).ok()?;
        let frame = p.frame_rate.frame_floor(self.doc.editor.time);
        let time = shows.times(Some((frame, frame + 1))).next()?;
        let n = self.shared_maps().at(&id, time)?;
        Some((id, n))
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
            }
            self.depth.held = held.or(self.depth.held.take());
        }
        let Some((clip, target)) = hand else { return false };
        if !self.depth.show && !self.depth.picking {
            self.depth.view = None;
            return false;
        }
        let Some(map) = self.picture_map(&clip.id, rect) else { return false };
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
            let (u, v) = map.picture(p);
            self.pending.push(Command::Depth(DepthEdit::Distance { clip: clip.id.clone(), target, at: [u, v] }));
        }
        true
    }

    fn show_depth(&mut self, ui: &Ui, rect: Rect, map: &PictureMap, clip: &Clip, target: Target) {
        let Some((id, frame)) = self.depth_map(clip, target) else { return };
        let now = self.masked_clip(clip, target);
        let take = ends(&now, target, self.clip_local(clip)).map(|v| (v / 100.0) as f32);
        let invert = target.of(&now).is_some_and(|m| m.invert == Some(true));
        let view = View { id, frame, take, invert };
        if self.depth.view.as_ref().is_none_or(|(v, _)| *v != view) {
            let Some(m) = self.shared_maps().frame(&view.id, view.frame) else { return };
            let picture = picture_of(&m, &view, map.aspect);
            let texture = ui.ctx().load_texture("depth", picture, TextureOptions::LINEAR);
            self.depth.view = Some((view, texture));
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
        there(&map, at).ok_or_else(|| "Click inside the clip's picture.".into())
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

/// A map as the monitor shows it: near light, far dark, and tinted where `view` takes it.
fn picture_of(map: &Map, view: &View, aspect: f64) -> ColorImage {
    const TINT: [f32; 3] = [255.0, 176.0, 32.0];
    let taken = coverage(map, &Take { depth: Some(view.take), feather: 0.0, expansion: 0.0 }, aspect);
    let (w, h) = (map.width as usize, map.height as usize);
    let Data::Depth(d) = &map.data else { return ColorImage::filled([1, 1], Color32::BLACK) };
    let mut pixels = Vec::with_capacity(w * h);
    for (i, v) in d.iter().enumerate() {
        let light = 235.0 - 2.15 * depth_of(*v).clamp(0.0, 100.0);
        let at = [i % w, i / w].map(|v| v as f64 + 0.5);
        let t = taken.at(at[0] / w as f64, at[1] / h as f64) as f32;
        let t = 0.55 * if view.invert { 1.0 - t } else { t };
        let [r, g, b] = TINT.map(|c| (light * (1.0 - t) + c * (0.35 + light / 390.0) * t) as u8);
        pixels.push(Color32::from_rgb(r, g, b));
    }
    ColorImage::new([w, h], pixels)
}

#[cfg(test)]
mod tests;
