//! Moving a title on the program monitor: a press on its letters (or its box) selects it and a
//! drag moves it, the monitor following. What it changes is the clip's position, the
//! inspector's Horizontal and Vertical: a keyframe at the playhead once those are animated. One
//! drag is one edit. The title's middle snaps to the middle of the frame and its edges to the
//! title safe area, with a line where it does; Alt lets go of them.

use egui::{Color32, Pos2, Rect, Sense, Stroke, Ui, Vec2, pos2, vec2};
use splice_engine::Placement;
use splice_model::schema::{Clip, ClipKind};
use splice_model::valid::ValidProject;
use splice_model::{ClipId, Time};

use crate::app::SpliceApp;
use crate::commands::{Command, SelectMode};
use crate::grade;
use crate::theme;

/// How near (points) an edge or the middle snaps.
const SNAP: f32 = 7.0;
/// The title safe area's share of the frame.
pub const TITLE_SAFE: f32 = 0.8;

/// A title being dragged.
#[derive(Clone, Debug)]
struct Drag {
    clip: ClipId,
    /// Where the pointer was pressed, the title's box then, and its position then, percent.
    from: Pos2,
    bounds: Rect,
    at: (f64, f64),
}

/// A title moved to a position, percent of the frame.
type Moved = (ClipId, (f64, f64));

/// The state of titles in the interface (not of one title: that is the inspector's).
#[derive(Default)]
pub struct TitlesView {
    pub fonts: crate::title_fonts::FontPicker,
    /// The name being typed for a look to save, and whether its field has been given the keyboard.
    pub naming: Option<(String, bool)>,
    pub measured: crate::roll_ui::Measured,
    drag: Option<Drag>,
    /// A dragged title's position so far (on the monitor, not an edit yet).
    preview: Option<Moved>,
    cache: Option<(ValidProject, Moved, ValidProject)>,
}

/// Puts a picture at a position, percent of the frame from its middle: a keyframe at `local`
/// for a coordinate that is animated.
pub fn put_at(c: &mut Clip, (x, y): (f64, f64), local: Time, frame: Time) {
    for (name, v) in [("x", x), ("y", y)] {
        let p = grade::prop_named(name).expect("a property of every picture");
        let v = v.clamp(p.min, p.max);
        if (grade::value_at(c, p, local) - v).abs() > 1e-9 {
            grade::set_value(c, p, local, v, frame);
        }
    }
}

/// The corners of a title's box on the monitor's `rect`.
/// (`None`: a part of it is behind the camera of the scene it stands in.)
pub(crate) fn corners(pl: &Placement, rect: Rect) -> Option<[Pos2; 4]> {
    let k = vec2(rect.width() / pl.output.0.max(1) as f32, rect.height() / pl.output.1.max(1) as f32);
    let [x0, y0, x1, y1] = pl.ink;
    let mut q = [Pos2::ZERO; 4];
    for (q, (x, y)) in q.iter_mut().zip([(x0, y0), (x1, y0), (x1, y1), (x0, y1)]) {
        let (x, y) = pl.to_output.apply(x, y);
        let (x, y) = pl.through.map_or(Some((x, y)), |t| t.apply(x, y))?;
        *q = rect.min + vec2(x as f32, y as f32) * k;
    }
    Some(q)
}

/// Whether `p` is in the convex box `q`, or within a few points of it.
pub(crate) fn inside(q: &[Pos2; 4], p: Pos2) -> bool {
    let sides = [0, 1, 2, 3].map(|i| {
        let (a, b) = (q[i], q[(i + 1) % 4]);
        let d = (b - a).normalized();
        d.x * (p.y - a.y) - d.y * (p.x - a.x)
    });
    sides.iter().all(|s| *s >= -4.0) || sides.iter().all(|s| *s <= 4.0)
}

/// How far to move a box along one axis so that its middle is on the frame's or an edge on the
/// safe area's, and where that line is.
fn snap(lo: f32, hi: f32, frame: egui::Rangef) -> Option<(f32, f32)> {
    let margin = frame.span() * (1.0 - TITLE_SAFE) / 2.0;
    let lines = [(frame.center(), (lo + hi) / 2.0), (frame.min + margin, lo), (frame.max - margin, hi)];
    let near = lines.into_iter().map(|(line, own)| (line - own, line)).filter(|(d, _)| d.abs() <= SNAP);
    near.min_by(|a, b| a.0.abs().total_cmp(&b.0.abs()))
}

impl SpliceApp {
    /// The project the monitor shows, with a dragged title where it is.
    pub(crate) fn title_shown(&mut self, shown: ValidProject) -> ValidProject {
        let Some((id, at)) = self.titles.preview.clone() else {
            self.titles.cache = None;
            return shown;
        };
        if let Some((base, key, made)) = &self.titles.cache
            && ValidProject::ptr_eq(base, &shown)
            && *key == (id.clone(), at)
        {
            return made.clone();
        }
        let Some(local) = shown.clip(&id).map(|c| self.clip_local(c)) else { return shown };
        let ctx =
            splice_model::edit::ops::Ctx { time: self.doc.editor.time, selected: None, linking: false, block: None };
        let frame = shown.frame_rate.frame();
        let made = match grade::edit_clip(&shown, &id, ctx, |c| put_at(c, at, local, frame)) {
            Ok(Some(v)) => v,
            _ => shown.clone(),
        };
        self.titles.cache = Some((shown, (id, at), made.clone()));
        made
    }

    /// Where title `id`'s letters are on the program monitor (its box's corners).
    pub fn title_corners(&self, id: &ClipId) -> Option<[Pos2; 4]> {
        corners(&self.program.renderer.placement(id)?, self.program_rect?)
    }

    /// The title under `at`: the topmost.
    fn title_at(&self, rect: Rect, at: Pos2) -> Option<(ClipId, [Pos2; 4])> {
        let p = self.doc.project();
        let t = self.doc.editor.time;
        let under =
            p.clips.iter().filter(|c| c.kind == ClipKind::Title && c.placed.is_none() && c.start <= t && c.end() > t);
        let hit = under.filter_map(|c| {
            let q = corners(&self.program.renderer.placement(&c.id)?, rect)?;
            inside(&q, at).then_some((c.track.index(), c.id.clone(), q))
        });
        hit.max_by_key(|h| h.0).map(|(_, id, q)| (id, q))
    }

    /// The monitor's hook: selects and moves titles.
    pub(crate) fn title_overlay(&mut self, ui: &mut Ui, rect: Rect) {
        // A mask's handles and the eyedropper have the monitor to themselves; playback too.
        if self.transport.rate != 0.0
            || self.effects.picking
            || self.mask_handles().is_some()
            || self.secondaries_on_monitor()
            || self.raw_picking().is_some()
            || self.camera_on_monitor()
            || self.pin_on_monitor()
        {
            self.titles.drag = None;
            self.titles.preview = None;
            return;
        }
        // (While the button is down, where it went down: a quick drag has left the letters by the
        // time it is seen to be one.)
        let hover = ui.input(|i| i.pointer.press_origin().or(i.pointer.latest_pos())).filter(|p| rect.contains(*p));
        let over = hover.and_then(|p| self.title_at(rect, p));
        if self.titles.drag.is_none() && over.is_none() {
            return;
        }
        let r = ui.interact(rect, egui::Id::unique("title-overlay"), Sense::click_and_drag());
        if self.titles.drag.is_none() && !r.hovered() && !r.drag_started() {
            // (A menu or a window is over the monitor.)
            return;
        }
        ui.ctx().set_cursor_icon(egui::CursorIcon::Move);
        let painter = ui.painter_at(rect);
        let frame_of = |q: [Pos2; 4], strong: bool| {
            let line = Stroke::new(1.0, theme::ACCENT.gamma_multiply(if strong { 1.0 } else { 0.6 }));
            painter.add(egui::Shape::closed_line(q.to_vec(), line));
        };
        if (r.clicked() || r.drag_started())
            && let Some(from) = ui.input(|i| i.pointer.press_origin()).or(r.interact_pointer_pos())
            && let Some((id, q)) = self.title_at(rect, from)
            && let Some(c) = self.doc.project().clip(&id).cloned()
        {
            self.focus = crate::app::Focus::Program;
            if !self.selection.contains(&id) || self.selection.len() > 1 {
                self.pending.push(Command::Select(vec![id.clone()], SelectMode::Replace));
            }
            if r.drag_started() {
                let local = self.clip_local(&c);
                let of = |n| grade::prop_named(n).map_or(0.0, |p| grade::value_at(&c, p, local));
                let bounds = Rect::from_points(&q);
                self.titles.drag = Some(Drag { clip: id, from, bounds, at: (of("x"), of("y")) });
            }
        }
        let Some(d) = self.titles.drag.clone() else {
            if let Some((_, q)) = over {
                frame_of(q, false);
            }
            return;
        };
        if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.titles.drag = None;
            self.titles.preview = None;
            return;
        }
        let Some(p) = r.interact_pointer_pos().or_else(|| ui.ctx().pointer_latest_pos()) else { return };
        let mut by: Vec2 = p - d.from;
        if !ui.input(|i| i.modifiers.alt) {
            let line = Stroke::new(1.0, Color32::from_rgb(0xff, 0x5a, 0xc8));
            let b = d.bounds.translate(by);
            if let Some((more, x)) = snap(b.left(), b.right(), rect.x_range()) {
                by.x += more;
                painter.line_segment([pos2(x, rect.top()), pos2(x, rect.bottom())], line);
            }
            if let Some((more, y)) = snap(b.top(), b.bottom(), rect.y_range()) {
                by.y += more;
                painter.line_segment([pos2(rect.left(), y), pos2(rect.right(), y)], line);
            }
        }
        let mut way = [by.x / rect.width().max(1.0), by.y / rect.height().max(1.0)].map(f64::from);
        // (One that goes along with something is moved from where it would be without.)
        if let Some(pl) = self.program.renderer.placement(&d.clip)
            && let Some(went) = &pl.went
        {
            way = went.undone(way, pl.aspect);
        }
        let at = (d.at.0 + way[0] * 100.0, d.at.1 + way[1] * 100.0);
        if let Some(q) = self.title_corners(&d.clip) {
            frame_of(q, true);
        }
        if r.drag_stopped() {
            self.titles.drag = None;
            self.titles.preview = None;
            self.pending.push(Command::MovePicture(d.clip, at));
        } else if r.dragged() {
            self.titles.preview = Some((d.clip, at));
        } else {
            // The drag ended without the monitor hearing of it (the window lost the pointer).
            self.titles.drag = None;
            self.titles.preview = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_box_snaps_to_the_middle_and_the_safe_edges_only_when_near() {
        let frame = egui::Rangef::new(100.0, 1100.0);
        assert_eq!(snap(545.0, 645.0, frame), Some((5.0, 600.0)));
        assert_eq!(snap(203.0, 330.0, frame), Some((-3.0, 200.0)));
        assert_eq!(snap(800.0, 994.0, frame), Some((6.0, 1000.0)));
        assert_eq!(snap(300.0, 400.0, frame), None);
        assert_eq!(snap(208.0, 330.0, frame), None);
    }

    #[test]
    fn a_turned_box_is_hit_where_it_is() {
        let q = [pos2(50.0, 0.0), pos2(100.0, 50.0), pos2(50.0, 100.0), pos2(0.0, 50.0)];
        assert!(inside(&q, pos2(50.0, 50.0)) && inside(&q, pos2(90.0, 50.0)));
        assert!(!inside(&q, pos2(10.0, 10.0)) && !inside(&q, pos2(120.0, 50.0)));
        let mirrored = [q[0], q[3], q[2], q[1]];
        assert!(inside(&mirrored, pos2(50.0, 50.0)) && !inside(&mirrored, pos2(10.0, 10.0)));
    }
}
