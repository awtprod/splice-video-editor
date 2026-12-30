//! The timeline panel: GPU-drawn tracks through egui's painter, only what is in view.
//!
//! Clips are found per track by binary search in a [`LaneIndex`] built once per project state
//! (clips on a track never overlap, so start order is also end order), so the cost of a frame
//! follows what is on screen, not the length of the sequence. Sub-pixel clips are merged when
//! zoomed out.
//!
//! Mouse (as the reference): click selects (Shift/Ctrl adds), drag moves (to other tracks too),
//! dragging an edge trims (Alt: this side of a linked pair only; Shift: roll the cut), Alt+drag
//! slips, Alt+Shift+drag slides, dragging empty space draws a selection rectangle, the ruler
//! scrubs, the razor tool cuts. Ctrl/Alt+wheel zooms around the pointer, the wheel scrolls
//! tracks, Shift+wheel scrolls time. Edits are sent as [`Command`]s.

use std::collections::BTreeMap;

use egui::{Align2, Color32, CursorIcon, FontId, Pos2, Rect, Sense, Stroke, StrokeKind, Ui, pos2, vec2};
use splice_model::edit::Edge;
use splice_model::edit::project_ops::track_count;
use splice_model::schema::{Clip, ClipKind, Media, Project, TrackKind, TrackRef};
use splice_model::{ClipId, Time};

use crate::app::{SpliceApp, Tool};
use crate::commands::Command;
use crate::theme;

/// Width of the track headers.
pub const HEADER_W: f32 = 150.0;
/// Height of the ruler.
pub const RULER_H: f32 = 26.0;
/// Smallest track height.
pub const MIN_TRACK_H: f32 = 22.0;
/// Pointer distance that counts as a clip edge.
pub const EDGE_PX: f32 = 6.0;
/// Pointer distance that snaps.
pub const SNAP_PX: f32 = 8.0;

/// One clip's span on its track.
#[derive(Clone, Copy, Debug)]
pub struct Entry {
    pub start: Time,
    pub end: Time,
    /// Position in the project's clip list.
    pub index: usize,
}

/// Clips by track, in time order, for culling and hit tests.
#[derive(Default)]
pub struct LaneIndex {
    pub lanes: BTreeMap<TrackRef, Vec<Entry>>,
    /// Every clip start and end, sorted, without duplicates.
    pub edits: Vec<Time>,
}

impl LaneIndex {
    /// Builds the index of a project.
    pub fn build(p: &Project) -> LaneIndex {
        let mut lanes: BTreeMap<TrackRef, Vec<Entry>> = BTreeMap::new();
        let mut edits = Vec::with_capacity(p.clips.len() * 2);
        for (index, c) in p.clips.iter().enumerate() {
            lanes.entry(c.track).or_default().push(Entry { start: c.start, end: c.end(), index });
            edits.push(c.start);
            edits.push(c.end());
        }
        for v in lanes.values_mut() {
            v.sort_by_key(|e| (e.start, e.end));
        }
        edits.sort_unstable();
        edits.dedup();
        LaneIndex { lanes, edits }
    }

    /// The clips of a track that overlap `[from, to)`.
    pub fn visible(&self, lane: TrackRef, from: Time, to: Time) -> &[Entry] {
        let Some(v) = self.lanes.get(&lane) else { return &[] };
        let first = v.partition_point(|e| e.end <= from);
        let last = v.partition_point(|e| e.start < to);
        if first >= last { &[] } else { &v[first..last] }
    }

    /// The clip of a track at a time.
    pub fn at(&self, lane: TrackRef, t: Time) -> Option<&Entry> {
        let v = self.lanes.get(&lane)?;
        let i = v.partition_point(|e| e.end <= t);
        v.get(i).filter(|e| e.start <= t)
    }

    /// The previous / next edit point from `t`.
    pub fn edit_from(&self, t: Time, forward: bool) -> Option<Time> {
        if forward {
            let i = self.edits.partition_point(|e| *e <= t);
            self.edits.get(i).copied()
        } else {
            let i = self.edits.partition_point(|e| *e < t);
            i.checked_sub(1).map(|i| self.edits[i])
        }
    }
}

/// The source monitor's picture being dragged (an egui drag-and-drop payload).
#[derive(Clone, Debug)]
pub struct SourceDrag(pub splice_model::MediaId);

/// A new adjustment clip being dragged from the bins (an egui drag-and-drop payload).
#[derive(Clone, Copy, Debug)]
pub struct AdjustmentDrag;

/// Finds the row and clip under a panel position.
type HitTest<'a> = dyn Fn(&TimelineView, egui::Vec2) -> Option<(usize, Option<Entry>)> + 'a;

/// What a drag in the timeline is doing.
#[derive(Clone, Debug)]
pub enum Drag {
    Scrub,
    Marquee { from: Pos2, additive: bool },
    Move { grab: ClipId, from_x: f32, from_row: usize, delta: Time, rows: i32 },
    Trim { id: ClipId, edge: Edge, at: Time, linked: bool },
    Roll { left: ClipId, right: ClipId, at: Time },
    Slip { id: ClipId, from_x: f32, delta: Time },
    Slide { id: ClipId, from_x: f32, delta: Time },
    Height { lane: TrackRef, from_y: f32, from_h: f32, was: Option<f32> },
    Transition(crate::transitions::TransitionDrag),
    Fade(crate::sound_fx::FadeDrag),
    Automation(crate::automation::PointDrag),
}

/// The timeline's view state.
pub struct TimelineView {
    /// Pixels per second.
    pub pps: f64,
    /// Seconds at the left edge of the clip area.
    pub left: f64,
    /// Vertical scroll, pixels.
    pub top: f32,
    /// Track heights that differ from the default.
    pub heights: BTreeMap<TrackRef, f32>,
    pub drag: Option<Drag>,
    /// The lane index and the project state it was built for.
    pub index: LaneIndex,
    index_for: Option<splice_model::ValidProject>,
    /// The panel rectangle last frame (tests drive the pointer through it).
    pub rect: Rect,
    /// A snap line to draw.
    snap_x: Option<f32>,
    /// Clips drawn last frame (a measure of culling).
    pub drawn: usize,
    /// Follow the playhead during playback.
    pub follow: bool,
    /// Media with no playable original (missing, or only a proxy), checked when the project
    /// changes rather than on every frame.
    pub offline: std::collections::HashSet<splice_model::MediaId>,
    /// The file each media item plays from (checked when the project changes).
    pub paths: std::collections::HashMap<splice_model::MediaId, std::path::PathBuf>,
    /// What the render engine cannot draw as asked, of the clips that were in view.
    pub notices: Notices,
    /// What follows, stands or shows something that is not there.
    pub marks: crate::standing::Marks,
}

impl Default for TimelineView {
    fn default() -> TimelineView {
        TimelineView {
            pps: 40.0,
            left: 0.0,
            top: 0.0,
            heights: BTreeMap::new(),
            drag: None,
            index: LaneIndex::default(),
            index_for: None,
            rect: Rect::from_min_size(Pos2::ZERO, vec2(800.0, 300.0)),
            snap_x: None,
            drawn: 0,
            follow: true,
            offline: Default::default(),
            paths: Default::default(),
            notices: Default::default(),
            marks: Default::default(),
        }
    }
}

/// The rows from top to bottom: picture tracks highest first, then sound tracks from A1.
pub fn rows(p: &Project) -> Vec<TrackRef> {
    let v = track_count(p, TrackKind::Video);
    let a = track_count(p, TrackKind::Audio);
    let mut out: Vec<TrackRef> = (1..=v as i64).rev().filter_map(TrackRef::video).collect();
    out.extend((1..=a as i64).filter_map(TrackRef::audio));
    out
}

impl TimelineView {
    /// Rebuilds the lane index if the project changed.
    pub fn refresh(&mut self, p: &splice_model::ValidProject, base: Option<&std::path::Path>) {
        if self.index_for.as_ref().is_some_and(|q| splice_model::ValidProject::ptr_eq(q, p)) {
            return;
        }
        self.index = LaneIndex::build(p);
        self.offline = p
            .media
            .iter()
            .filter(|m| {
                m.nested_project.is_none() && m.multicam.is_none() && !m.src.is_empty() || m.offline == Some(true)
            })
            .filter(|m| crate::document::resolve_media(m, base).is_none_or(|f| f.proxy))
            .map(|m| m.id.clone())
            .collect();
        self.paths = p
            .media
            .iter()
            .filter_map(|m| crate::document::resolve_media(m, base).map(|f| (m.id.clone(), f.path)))
            .collect();
        self.notices.refresh(p);
        self.index_for = Some(p.clone());
    }

    /// A track's height.
    pub fn height(&self, lane: TrackRef) -> f32 {
        self.heights.get(&lane).copied().unwrap_or(if lane.is_audio() { 40.0 } else { 46.0 })
    }

    /// The x of a time, in panel coordinates.
    pub fn x_of(&self, t: Time) -> f32 {
        HEADER_W + ((t.as_secs_f64() - self.left) * self.pps) as f32
    }

    /// The time at an x, in panel coordinates.
    pub fn time_at(&self, x: f32) -> Time {
        Time::from_secs_f64(self.left + (x - HEADER_W) as f64 / self.pps).unwrap_or(Time::ZERO).max(Time::ZERO)
    }

    /// The visible time range for a panel width.
    pub fn span(&self, width: f32) -> (Time, Time) {
        let from = Time::from_secs_f64(self.left.max(0.0)).unwrap_or(Time::ZERO);
        let to = Time::from_secs_f64(self.left + (width - HEADER_W).max(0.0) as f64 / self.pps).unwrap_or(Time::MAX);
        (from, to)
    }

    /// The top y of each row, in panel coordinates.
    pub fn row_tops(&self, rows: &[TrackRef]) -> Vec<f32> {
        let mut y = RULER_H - self.top;
        rows.iter()
            .map(|r| {
                let at = y;
                y += self.height(*r);
                at
            })
            .collect()
    }

    /// Zooms by `factor` keeping the time under `x` in place.
    pub fn zoom_around(&mut self, x: f32, factor: f64) {
        let t = self.left + (x - HEADER_W) as f64 / self.pps;
        self.pps = (self.pps * factor).clamp(0.005, 4000.0);
        self.left = (t - (x - HEADER_W) as f64 / self.pps).max(0.0);
    }

    /// Fits `duration` into the clip area.
    pub fn zoom_to_fit(&mut self, duration: Time) {
        let w = (self.rect.width() - HEADER_W - 20.0).max(50.0) as f64;
        let d = duration.as_secs_f64().max(1.0);
        self.pps = (w / d).clamp(0.005, 4000.0);
        self.left = 0.0;
    }

    /// Scrolls so `t` is in view (playback follows the playhead a page at a time).
    pub fn reveal(&mut self, t: Time) {
        let w = (self.rect.width() - HEADER_W).max(50.0) as f64;
        let s = t.as_secs_f64();
        let right = self.left + w / self.pps;
        if s < self.left || s > right - 10.0 / self.pps {
            self.left = (s - w * 0.1 / self.pps).max(0.0);
        }
    }

    /// Scrolls the tracks so `lane` is in view, a little below the ruler.
    pub fn scroll_to_track(&mut self, p: &Project, lane: TrackRef) {
        let rows = rows(p);
        let Some(r) = rows.iter().position(|l| *l == lane) else { return };
        let above: f32 = rows[..r].iter().map(|l| self.height(*l)).sum();
        self.top = (above - 40.0).max(0.0);
    }

    /// The panel position of the middle of a clip (tests drive the pointer with it).
    pub fn clip_center(&self, p: &Project, id: &str) -> Option<Pos2> {
        let c = p.clip(id)?;
        let rows = rows(p);
        let tops = self.row_tops(&rows);
        let r = rows.iter().position(|l| *l == c.track)?;
        let x = (self.x_of(c.start) + self.x_of(c.end())) / 2.0;
        Some(self.rect.min + vec2(x, tops[r] + self.height(c.track) / 2.0))
    }
}

fn ruler_step(pps: f64, fps: f64) -> (f64, u32) {
    // (seconds per major tick, minor ticks per major)
    let frame = 1.0 / fps.max(1.0);
    let steps = [
        (frame, 1),
        (frame * 5.0, 5),
        (frame * 10.0, 2),
        (1.0, 4),
        (2.0, 2),
        (5.0, 5),
        (10.0, 2),
        (30.0, 3),
        (60.0, 4),
        (300.0, 5),
        (600.0, 2),
        (1800.0, 3),
        (3600.0, 4),
    ];
    for (s, m) in steps {
        if s * pps >= 90.0 {
            return (s, m);
        }
    }
    (7200.0, 4)
}

fn clip_color(kind: &ClipKind, label: Option<&str>) -> Color32 {
    if let Some(c) = label.and_then(theme::label_color) {
        return c;
    }
    match kind {
        ClipKind::Audio => theme::CLIP_AUDIO,
        ClipKind::Title => theme::CLIP_TITLE,
        _ => theme::CLIP_VIDEO,
    }
}

impl SpliceApp {
    /// Draws the timeline panel and turns input into commands.
    pub fn timeline_ui(&mut self, ui: &mut Ui) {
        self.nest_breadcrumb(ui);
        self.timeline_toolbar(ui);
        let project = self.doc.project().clone();
        let base = self.doc.base_dir().map(std::path::Path::to_path_buf);
        self.timeline.refresh(&project, base.as_deref());
        let (rect, resp) = ui.allocate_exact_size(ui.available_size(), Sense::click_and_drag());
        self.timeline.rect = rect;
        let rows = rows(&project);
        let tops = self.timeline.row_tops(&rows);
        let total_h: f32 = rows.iter().map(|r| self.timeline.height(*r)).sum();
        let o = rect.min.to_vec2();
        let rate = project.frame_rate;
        let fps = rate.as_f64();

        // ---------------------------------------------------------------- input
        let (pointer, scroll, zoom, mods, pressed, released, double) = ui.input(|i| {
            // The modifiers held when the button went down (not those at the end of the frame).
            let press_mods = i.events.iter().find_map(|e| match e {
                egui::Event::PointerButton { pressed: true, modifiers, .. } => Some(*modifiers),
                _ => None,
            });
            (
                i.pointer.latest_pos(),
                i.smooth_scroll_delta,
                i.zoom_delta(),
                press_mods.unwrap_or(i.modifiers),
                i.pointer.primary_pressed(),
                i.pointer.primary_released(),
                i.pointer.button_double_clicked(egui::PointerButton::Primary),
            )
        });
        let local = pointer.map(|p| (p - o).to_vec2());
        if resp.hovered() {
            if zoom != 1.0 {
                if let Some(l) = local {
                    self.timeline.zoom_around(l.x, zoom as f64);
                }
            } else if scroll != egui::Vec2::ZERO {
                if mods.alt && scroll.y != 0.0 {
                    if let Some(l) = local {
                        self.timeline.zoom_around(l.x, (1.0 + scroll.y as f64 / 300.0).clamp(0.5, 2.0));
                    }
                } else if mods.shift || scroll.x != 0.0 {
                    let dx = if scroll.x != 0.0 { scroll.x } else { scroll.y };
                    self.timeline.left = (self.timeline.left - dx as f64 / self.timeline.pps).max(0.0);
                } else {
                    let max_top = (total_h - (rect.height() - RULER_H) + 20.0).max(0.0);
                    self.timeline.top = (self.timeline.top - scroll.y).clamp(0.0, max_top);
                }
            }
        }
        let hit = |view: &TimelineView, l: egui::Vec2| -> Option<(usize, Option<Entry>)> {
            if l.y < RULER_H || l.x < HEADER_W {
                return None;
            }
            let r = tops.iter().zip(&rows).position(|(top, lane)| l.y >= *top && l.y < top + view.height(*lane))?;
            let t = view.time_at(l.x);
            Some((r, view.index.at(rows[r], t).copied()))
        };
        if let Some(l) = local {
            if pressed
                && resp.contains_pointer()
                && self.timeline.drag.is_none()
                && !self.automation_press(l, &project, &rows, &tops)
                && !self.fade_press(l, &project, &rows, &tops)
                && !self.transition_press(l, &project, &rows, &tops)
            {
                self.timeline_press(l, mods, &project, &rows, &tops, &hit);
            }
            if self.timeline.drag.is_some() {
                self.timeline_drag(l, mods, &project, &rows);
            }
            if released && self.timeline.drag.is_some() {
                self.timeline_release(l, &project, &rows, &tops);
            }
            if double
                && self.joins.selected.is_none()
                && self.automation_point().is_none()
                && resp.contains_pointer()
                && let Some((_, Some(e))) = hit(&self.timeline, l)
                && let Some(c) = project.clips.get(e.index)
                && let Some(m) = c.media_id.clone()
            {
                // A nest's clip steps into it; any other opens its source at this frame.
                if project.media.iter().any(|x| x.id == m && splice_model::edit::nest::is_nest(x)) {
                    self.pending.push(Command::EnterNest(m));
                } else {
                    self.pending.push(Command::MatchFrameOf(c.id.clone()));
                }
            }
            if resp.hovered() && self.timeline.drag.is_none() {
                let icon = match hit(&self.timeline, l) {
                    _ if self.tool == Tool::Razor => CursorIcon::Crosshair,
                    Some((_, Some(e))) => {
                        let (x0, x1) = (self.timeline.x_of(e.start), self.timeline.x_of(e.end));
                        if (l.x - x0).abs() < EDGE_PX || (l.x - x1).abs() < EDGE_PX {
                            CursorIcon::ResizeHorizontal
                        } else {
                            CursorIcon::Grab
                        }
                    }
                    _ if l.x < HEADER_W && l.y > RULER_H => {
                        let near_edge = tops
                            .iter()
                            .zip(&rows)
                            .any(|(t, lane)| (l.y - (t + self.timeline.height(*lane))).abs() < 3.0);
                        if near_edge { CursorIcon::ResizeVertical } else { CursorIcon::Default }
                    }
                    _ => CursorIcon::Default,
                };
                ui.ctx().set_cursor_icon(icon);
            }
        }
        if resp.secondary_clicked()
            && let Some(l) = local
        {
            self.open_clip_menu(crate::clip_menu::target_at(
                &self.timeline,
                l.x,
                hit(&self.timeline, l),
                &rows,
                &project,
            ));
        }
        resp.context_menu(|ui| self.clip_menu_ui(ui));
        // Repaint continuously only while dragging (egui repaints on input anyway).
        if self.timeline.drag.is_some() {
            ui.ctx().request_repaint();
        }
        // The source monitor's picture dropped here: place it on that track at that time.
        let drop_at = |view: &TimelineView, l: egui::Vec2| -> Option<(TrackRef, Time)> {
            if l.y < RULER_H || l.x < HEADER_W {
                return None;
            }
            let r = tops.iter().zip(&rows).position(|(top, lane)| l.y >= *top && l.y < top + view.height(*lane))?;
            Some((rows[r], view.time_at(l.x)))
        };
        let files = self.files_over(ui.ctx(), rect);
        let mut drop_row = None;
        if (files
            || resp.dnd_hover_payload::<SourceDrag>().is_some()
            || resp.dnd_hover_payload::<AdjustmentDrag>().is_some())
            && let Some((lane, _)) = local.and_then(|l| drop_at(&self.timeline, l))
            && let Some(r) = rows.iter().position(|x| *x == lane)
        {
            let row =
                Rect::from_min_size(pos2(HEADER_W, tops[r]), vec2(rect.width() - HEADER_W, self.timeline.height(lane)));
            drop_row = Some(row.translate(o));
        }
        // (A release takes egui's payload whatever its type: each is asked for by its own type.)
        let source_drag = egui::DragAndDrop::has_payload_of_type::<SourceDrag>(ui.ctx());
        let adjustment_drag = egui::DragAndDrop::has_payload_of_type::<AdjustmentDrag>(ui.ctx());
        if source_drag
            && resp.dnd_release_payload::<SourceDrag>().is_some()
            && let Some((lane, t)) = local.and_then(|l| drop_at(&self.timeline, l))
        {
            let at = self.snap_time(t, &project, &[]);
            self.timeline.snap_x = None;
            self.pending.push(Command::PlaceAt { lane, at, insert: mods.command || mods.ctrl });
        }
        // Files from the system's file manager: imported, and placed the same way.
        if files && let Some((lane, t)) = local.and_then(|l| drop_at(&self.timeline, l)) {
            let at = self.snap_time(t, &project, &[]);
            self.timeline.snap_x = None;
            self.drop_on_track(ui.ctx(), (lane, at), mods.command || mods.ctrl);
        }
        // A new adjustment clip dropped on a video track: there, at that time.
        if adjustment_drag
            && resp.dnd_release_payload::<AdjustmentDrag>().is_some()
            && let Some((lane, t)) = local.and_then(|l| drop_at(&self.timeline, l))
        {
            let at = self.snap_time(t, &project, &[]);
            self.timeline.snap_x = None;
            self.pending.push(Command::NewAdjustment { lane: Some(lane), at });
        }

        // Keep some of the sequence in view.
        let end = project.timeline_end().as_secs_f64();
        let page = (rect.width() - HEADER_W).max(50.0) as f64 / self.timeline.pps;
        self.timeline.left = self.timeline.left.clamp(0.0, (end - page * 0.1).max(0.0));
        let max_top = (total_h - (rect.height() - RULER_H) + 20.0).max(0.0);
        self.timeline.top = self.timeline.top.clamp(0.0, max_top);

        // ---------------------------------------------------------------- drawing
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 0.0, theme::BG);
        let (from, to) = self.timeline.span(rect.width());
        let lanes_clip = Rect::from_min_max(rect.min + vec2(HEADER_W, RULER_H), rect.max);
        let lp = painter.with_clip_rect(lanes_clip);
        let font = FontId::proportional(11.0);
        let small = FontId::proportional(10.0);
        // Track backgrounds and the In/Out range.
        for (r, lane) in rows.iter().enumerate() {
            let h = self.timeline.height(*lane);
            let row = Rect::from_min_size(pos2(HEADER_W, tops[r]), vec2(rect.width() - HEADER_W, h)).translate(o);
            if row.max.y < lanes_clip.min.y || row.min.y > lanes_clip.max.y {
                continue;
            }
            lp.rect_filled(row, 0.0, if lane.is_audio() { theme::PANEL } else { theme::PANEL2 });
            lp.line_segment([row.left_bottom(), row.right_bottom()], Stroke::new(1.0, theme::BG));
        }
        if let Some(row) = drop_row {
            lp.rect_stroke(row, 0.0, Stroke::new(2.0, theme::ACCENT), StrokeKind::Inside);
        }
        if let Some(m) = &project.marks {
            let a = m.mark_in.map_or(HEADER_W, |t| self.timeline.x_of(t));
            // The Out mark is stored as the end of its frame.
            let b = m.mark_out.map_or(rect.width(), |t| self.timeline.x_of(t));
            if m.mark_in.is_some() || m.mark_out.is_some() {
                lp.rect_filled(
                    Rect::from_x_y_ranges(a..=b, RULER_H..=rect.height()).translate(o),
                    0.0,
                    theme::MARK_RANGE,
                );
            }
        }
        // Clips.
        let mut drawn = 0usize;
        self.timeline.notices.room = PLANS_A_REDRAW;
        let mut proxies = std::collections::HashMap::new();
        let move_preview = match &self.timeline.drag {
            Some(Drag::Move { delta, rows: dr, .. }) => Some((*delta, *dr)),
            _ => None,
        };
        for (r, lane) in rows.iter().enumerate() {
            let h = self.timeline.height(*lane);
            let y0 = tops[r] + 1.0;
            if y0 + h < RULER_H || y0 > rect.height() {
                continue;
            }
            let mut merged_until = f32::NEG_INFINITY;
            for e in self.timeline.index.visible(*lane, from, to) {
                let Some(c) = project.clips.get(e.index) else { continue };
                let x0 = self.timeline.x_of(e.start);
                let x1 = self.timeline.x_of(e.end);
                if x1 - x0 < 1.5 && x1 <= merged_until + 1.0 {
                    continue;
                }
                drawn += 1;
                let selected = self.selection.contains(&c.id);
                let media = project.media_of(c);
                let label = c.color_label.as_deref().or(media.and_then(|m| m.color_label.as_deref()));
                let mut fill = clip_color(&c.kind, label);
                if !c.is_enabled() {
                    fill = fill.gamma_multiply(0.35);
                }
                let body = Rect::from_min_max(pos2(x0.max(HEADER_W - 2.0), y0), pos2(x1.max(x0 + 1.0), y0 + h - 2.0))
                    .translate(o);
                if x1 - x0 < 3.0 {
                    lp.rect_filled(body, 0.0, fill);
                    merged_until = x1;
                    continue;
                }
                lp.rect_filled(body, 2.0, fill.gamma_multiply(0.85));
                let offline = c.media_id.as_ref().is_some_and(|m| self.timeline.offline.contains(m));
                if selected {
                    lp.rect_stroke(body, 2.0, Stroke::new(2.0, theme::ACCENT), StrokeKind::Inside);
                } else {
                    lp.rect_stroke(body, 2.0, Stroke::new(1.0, Color32::from_black_alpha(90)), StrokeKind::Inside);
                }
                if body.width() > 24.0 {
                    let mut source = clip_source(&project, c, &self.timeline.paths);
                    // (A camera RAW clip's pictures are developed with its settings, or its proxy's.)
                    let item = crate::raw_ui::original(&project, c).and_then(|m| project.media_by_id(&m.id));
                    let raw = item.and_then(|m| self.raw_thumb_of(Some(c), m));
                    if let Some((path, _)) = &raw {
                        source = Some((path.clone(), splice_model::edit::resolve(&project, c).in_shift));
                    } else if item.is_some() && c.kind == ClipKind::Video {
                        // (Its file is being looked for. The workers for films would read a camera's
                        // picture as an ordinary one, and keep it open.)
                        source = None;
                    }
                    if c.kind == ClipKind::Video
                        && body.height() >= 24.0
                        && let Some((path, shift)) = &source
                    {
                        let reading = crate::input_colour::Reading::of_clip(&project, c);
                        let covered = self.hidden.of(&project).contains(&c.id);
                        let strips = &mut self.strips;
                        let raw = raw.as_ref().map(|(_, of)| of);
                        draw_filmstrip(&lp, body, c, path, raw, &reading, covered, *shift, &self.timeline, strips, o.x);
                    }
                    if c.kind == ClipKind::Audio {
                        let probed = c.media_id.as_ref().and_then(|m| self.probed.get(m)).and_then(|i| i.peaks.clone());
                        let peaks = probed.or_else(|| source.as_ref().and_then(|(path, _)| self.strips.wave(path)));
                        if let Some(peaks) = peaks {
                            let shift = source.as_ref().map_or(Time::ZERO, |s| s.1);
                            draw_waveform(&lp, body, c, shift, &peaks, &self.timeline, o.x);
                        }
                    }
                    if !self.timeline.notices.look(c) {
                        ui.ctx().request_repaint();
                    }
                    let mut notes = self.timeline.notices.get(&c.id).cloned().unwrap_or_default();
                    notes.extend(self.timeline.marks.get(&project, c).iter().cloned());
                    if !notes.is_empty() {
                        let mark = Rect::from_min_size(pos2(body.max.x - 14.0, body.min.y + 2.0), vec2(12.0, 11.0));
                        if mark.min.x > lanes_clip.min.x {
                            lp.add(egui::Shape::convex_polygon(
                                vec![pos2(mark.center().x, mark.min.y), mark.right_bottom(), mark.left_bottom()],
                                theme::WARN,
                                Stroke::NONE,
                            ));
                            lp.text(
                                mark.center() + vec2(0.0, 1.5),
                                Align2::CENTER_CENTER,
                                "!",
                                small.clone(),
                                theme::BG,
                            );
                            let text = notes.join("\n");
                            ui.interact(mark, egui::Id::unique(("clip-notice", c.id.as_str())), Sense::hover())
                                .on_hover_text(text);
                        }
                    }
                    // A ramped clip's speed keys as small yellow ticks along its foot, on every
                    // clip (`effects-ui.js` `paintKnots`).
                    if let Some(keys) = c.ramp() {
                        for k in keys.iter().filter(|k| k.time <= c.duration) {
                            let x = self.timeline.x_of(c.start + k.time) + o.x;
                            if x < body.min.x - 3.0 || x > body.max.x + 3.0 || x < lanes_clip.min.x {
                                continue;
                            }
                            let d = pos2(x, body.max.y - 3.5);
                            lp.add(egui::Shape::convex_polygon(
                                vec![d + vec2(0.0, -3.0), d + vec2(3.0, 0.0), d + vec2(0.0, 3.0), d + vec2(-3.0, 0.0)],
                                Color32::from_rgb(0xe8, 0xc5, 0x4a),
                                Stroke::NONE,
                            ));
                        }
                    }
                    // The keyframe lane: the selected clip's keyframes (every property) as
                    // diamonds along its foot; a click goes to one.
                    if selected && body.height() >= 22.0 && c.keyframes.is_some() {
                        let lane = Rect::from_min_max(pos2(body.min.x, body.max.y - 11.0), body.max);
                        lp.rect_filled(lane.intersect(lanes_clip), 0.0, Color32::from_black_alpha(110));
                        for t in crate::grade::key_times(c, None) {
                            let x = self.timeline.x_of(c.start + t) + o.x;
                            if x < lane.min.x - 4.0 || x > lane.max.x + 4.0 || x < lanes_clip.min.x {
                                continue;
                            }
                            let d = pos2(x, lane.center().y);
                            let at_head = self.doc.editor.time == c.start + t;
                            lp.add(egui::Shape::convex_polygon(
                                vec![d + vec2(0.0, -4.5), d + vec2(4.5, 0.0), d + vec2(0.0, 4.5), d + vec2(-4.5, 0.0)],
                                if at_head { theme::ACCENT } else { Color32::from_gray(225) },
                                Stroke::new(1.0, Color32::from_black_alpha(160)),
                            ));
                            let hit = Rect::from_center_size(d, vec2(10.0, 10.0));
                            let r = ui
                                .interact(
                                    hit,
                                    egui::Id::unique(("key-lane", c.id.as_str(), t.as_ratio())),
                                    Sense::click(),
                                )
                                .on_hover_text(format!("Keyframe at {}", project.timecode().label(c.start + t)));
                            if r.clicked() {
                                self.pending.push(Command::Seek(c.start + t));
                            }
                        }
                    }
                    let name = crate::roll_ui::short_name(c).or(media.map(|m| m.name.as_str())).unwrap_or("Clip");
                    let mut text = String::new();
                    if !c.is_enabled() {
                        text.push_str("OFF ");
                    }
                    if offline {
                        text.push_str("OFFLINE ");
                    }
                    // (Its own picture is there; its wipe's is not.)
                    let wiped = c.transition_kind() == splice_model::schema::Transition::Wipe;
                    let map = splice_model::edit::uses::picture_of(c).filter(|_| wiped);
                    if map.is_some_and(|m| self.timeline.offline.contains(m)) {
                        text.push_str("WIPE PICTURE OFFLINE ");
                    }
                    if (c.kind == ClipKind::Video || offline)
                        && media.is_some_and(|m| self.plays_proxy(c, m, offline, &mut proxies))
                    {
                        text.push_str("PROXY ");
                    }
                    let mut text_x = 4.0;
                    if c.link_group.is_some() {
                        let ir = Rect::from_min_size(
                            pos2(body.min.x.max(lanes_clip.min.x) + 2.0, body.min.y + 2.0),
                            vec2(14.0, 12.0),
                        );
                        crate::icons::paint(&lp, ir, crate::icons::Icon::Link, theme::TEXT);
                        text_x = 18.0;
                    }
                    if splice_model::edit::curves::is_frozen(c) {
                        text.push_str("Freeze ");
                    } else if c.speed() != 1.0 {
                        text.push_str(&format!("{:.0}% ", c.speed() * 100.0));
                    }
                    text.push_str(name);
                    let text_pos = pos2(body.min.x.max(lanes_clip.min.x) + text_x, body.min.y + 3.0);
                    lp.with_clip_rect(body.intersect(lanes_clip)).text(
                        text_pos,
                        Align2::LEFT_TOP,
                        text,
                        font.clone(),
                        if offline { theme::WARN } else { theme::TEXT },
                    );
                }
                merged_until = x1;
            }
        }
        self.timeline.drawn = drawn;
        self.draw_fades(ui, &lp, &project, &rows, &tops, local);
        self.draw_transitions(ui, &lp, &project, &rows, &tops, local);
        self.draw_automation(ui, &lp, &project, &rows, &tops, local);
        // Drag previews.
        match &self.timeline.drag {
            Some(Drag::Move { .. }) => {
                if let Some((delta, dr)) = move_preview {
                    for id in self.moving_ids(&project) {
                        let Some(c) = project.clip(&id) else { continue };
                        let Some(r) = rows.iter().position(|l| *l == c.track) else { continue };
                        let dr = if Some(c.track.is_audio()) == self.grab_audio(&project) { dr } else { 0 };
                        let Some(nr) = shift_row(&rows, r, dr, c.track.is_audio()) else { continue };
                        let x0 = self.timeline.x_of((c.start + delta).max(Time::ZERO));
                        let x1 = self.timeline.x_of((c.end() + delta).max(Time::ZERO));
                        let y = tops[nr] + 1.0;
                        let g = Rect::from_min_max(pos2(x0, y), pos2(x1, y + self.timeline.height(rows[nr]) - 2.0))
                            .translate(o);
                        lp.rect_stroke(g, 2.0, Stroke::new(2.0, Color32::WHITE), StrokeKind::Inside);
                    }
                }
            }
            Some(Drag::Trim { id, edge, at, .. }) => {
                if let Some(c) = project.clip(id)
                    && let Some(r) = rows.iter().position(|l| *l == c.track)
                {
                    let (a, b) = if *edge == Edge::Start { (*at, c.end()) } else { (c.start, *at) };
                    let g = Rect::from_min_max(
                        pos2(self.timeline.x_of(a), tops[r] + 1.0),
                        pos2(self.timeline.x_of(b), tops[r] + self.timeline.height(c.track) - 1.0),
                    )
                    .translate(o);
                    lp.rect_stroke(g, 2.0, Stroke::new(2.0, theme::ACCENT), StrokeKind::Inside);
                }
            }
            Some(Drag::Roll { at, .. }) => {
                let x = self.timeline.x_of(*at) + o.x;
                lp.line_segment([pos2(x, rect.min.y + RULER_H), pos2(x, rect.max.y)], Stroke::new(2.0, theme::ACCENT));
            }
            Some(Drag::Marquee { from, .. }) => {
                if let Some(l) = local {
                    let r = Rect::from_two_pos(*from, pos2(l.x, l.y)).translate(o);
                    lp.rect_filled(r, 0.0, Color32::from_rgba_unmultiplied(0xc3, 0xf4, 0x6a, 24));
                    lp.rect_stroke(r, 0.0, Stroke::new(1.0, theme::ACCENT), StrokeKind::Inside);
                }
            }
            _ => {}
        }
        if let Some(x) = self.timeline.snap_x {
            lp.line_segment(
                [pos2(x + o.x, rect.min.y + RULER_H), pos2(x + o.x, rect.max.y)],
                Stroke::new(1.0, Color32::WHITE),
            );
        }
        // Sequence markers.
        for m in project.markers.iter().flatten() {
            let x = self.timeline.x_of(m.time) + o.x;
            if x < rect.min.x + HEADER_W || x > rect.max.x {
                continue;
            }
            let c = m.color.as_deref().and_then(theme::label_color).unwrap_or(Color32::from_rgb(0x4c, 0xa0, 0xe0));
            painter.add(egui::Shape::convex_polygon(
                vec![pos2(x - 4.0, rect.min.y + 12.0), pos2(x + 4.0, rect.min.y + 12.0), pos2(x, rect.min.y + 20.0)],
                c,
                Stroke::NONE,
            ));
        }
        // Ruler.
        let ruler = Rect::from_min_size(rect.min + vec2(HEADER_W, 0.0), vec2(rect.width() - HEADER_W, RULER_H));
        painter.rect_filled(ruler, 0.0, theme::PANEL2);
        let rp = painter.with_clip_rect(ruler);
        let (major, minor) = ruler_step(self.timeline.pps, fps);
        let first = (self.timeline.left / major).floor() as i64;
        let tc = project.timecode();
        let mut k = first;
        loop {
            let s = k as f64 * major;
            let x = HEADER_W + ((s - self.timeline.left) * self.timeline.pps) as f32;
            if x > rect.width() {
                break;
            }
            rp.line_segment([pos2(x, 12.0) + o, pos2(x, RULER_H) + o], Stroke::new(1.0, theme::MUTED));
            if let Some(t) = Time::from_secs_f64(s) {
                rp.text(pos2(x + 3.0, 1.0) + o, Align2::LEFT_TOP, tc.label(t), small.clone(), theme::MUTED);
            }
            for m in 1..minor {
                let xm = x + (major / minor as f64 * m as f64 * self.timeline.pps) as f32;
                rp.line_segment([pos2(xm, 19.0) + o, pos2(xm, RULER_H) + o], Stroke::new(1.0, theme::LINE));
            }
            k += 1;
        }
        // Playhead.
        let px = self.timeline.x_of(self.doc.editor.time) + o.x;
        if px >= rect.min.x + HEADER_W && px <= rect.max.x {
            painter.line_segment([pos2(px, rect.min.y), pos2(px, rect.max.y)], Stroke::new(1.5, theme::ACCENT));
            painter.add(egui::Shape::convex_polygon(
                vec![pos2(px - 6.0, rect.min.y), pos2(px + 6.0, rect.min.y), pos2(px, rect.min.y + 9.0)],
                theme::ACCENT,
                Stroke::NONE,
            ));
        }
        // Track headers.
        let head_clip = Rect::from_min_max(rect.min + vec2(0.0, RULER_H), pos2(rect.min.x + HEADER_W, rect.max.y));
        painter.rect_filled(Rect::from_min_size(rect.min, vec2(HEADER_W, RULER_H)), 0.0, theme::PANEL2);
        painter.text(
            rect.min + vec2(8.0, RULER_H / 2.0),
            Align2::LEFT_CENTER,
            tc.label(self.doc.editor.time),
            FontId::monospace(12.0),
            theme::ACCENT,
        );
        // The master meter: one bar per output channel at the header's right.
        let master = self.levels.master.clone();
        let n = master.len().max(2);
        for (i, v) in (0..n).map(|i| (i, master.get(i).copied().unwrap_or(0.0))) {
            let bar = Rect::from_min_size(
                rect.min + vec2(HEADER_W - 8.0 - 5.0 * (n - i) as f32, 3.0),
                vec2(4.0, RULER_H - 6.0),
            );
            draw_meter(&painter, bar, v);
        }
        let master_rect =
            Rect::from_min_size(rect.min + vec2(HEADER_W - 8.0 - 5.0 * n as f32, 0.0), vec2(5.0 * n as f32, RULER_H));
        let peak = master.iter().fold(0f32, |m, v| m.max(*v));
        ui.interact(master_rect, egui::Id::unique("master-meter"), Sense::hover())
            .on_hover_text(format!("Master: {}", meter_text(peak)))
            .widget_info(|| egui::WidgetInfo::labeled(egui::Role::ProgressIndicator, true, "Master meter"));
        for (r, lane) in rows.iter().enumerate() {
            let h = self.timeline.height(*lane);
            let head = Rect::from_min_size(pos2(0.0, tops[r]), vec2(HEADER_W, h)).translate(o);
            if !head.intersects(head_clip) {
                continue;
            }
            self.track_header(ui, head.intersect(head_clip), head, *lane, &project);
        }
        painter.line_segment(
            [pos2(rect.min.x + HEADER_W, rect.min.y), pos2(rect.min.x + HEADER_W, rect.max.y)],
            Stroke::new(1.0, theme::LINE),
        );
    }

    fn track_header(&mut self, ui: &mut Ui, visible: Rect, head: Rect, lane: TrackRef, project: &Project) {
        let painter = ui.painter_at(visible);
        let kind = if lane.is_audio() { ClipKind::Audio } else { ClipKind::Video };
        let state = project.track_state_of(&kind, lane);
        let locked = state.locked == Some(true);
        painter.rect_filled(head, 0.0, if locked { Color32::from_rgb(0x2a, 0x22, 0x1c) } else { theme::PANEL2 });
        painter.line_segment([head.left_bottom(), head.right_bottom()], Stroke::new(1.0, theme::BG));
        let name = format!("{}{}", if lane.is_audio() { "A" } else { "V" }, lane.index());
        painter.text(
            head.left_top() + vec2(8.0, 6.0),
            Align2::LEFT_TOP,
            &name,
            FontId::proportional(12.0),
            theme::TEXT,
        );
        let mix =
            project.track_mix.as_ref().and_then(|m| m.get(&format!("-{}", lane.index()))).cloned().unwrap_or_default();
        use crate::icons::Icon;
        let mut buttons: Vec<(Result<Icon, &str>, String, bool, Command)> = vec![
            (
                Ok(Icon::Lock),
                format!("{} {name}", if locked { "Unlock" } else { "Lock" }),
                locked,
                Command::TrackLock(lane, !locked),
            ),
            (
                Ok(Icon::Sync),
                format!("Sync lock {name}"),
                state.sync_locked != Some(false),
                Command::TrackSync(lane, state.sync_locked == Some(false)),
            ),
        ];
        if lane.is_audio() {
            buttons.push((
                Err("M"),
                format!("Mute {name}"),
                mix.mute == Some(true),
                Command::TrackMute(lane.index(), mix.mute != Some(true)),
            ));
            buttons.push((
                Err("S"),
                format!("Solo {name}"),
                mix.solo == Some(true),
                Command::TrackSolo(lane.index(), mix.solo != Some(true)),
            ));
            let shown = self.automation.shown.contains_key(&lane.index());
            buttons.push((
                Ok(Icon::Animate),
                format!("{} {name} volume and pan automation", if shown { "Hide" } else { "Show" }),
                shown,
                Command::ShowAutomation(lane.index(), (!shown).then_some(crate::automation::Curve::Volume)),
            ));
        } else {
            let hidden = state.hidden == Some(true);
            let icon = if hidden { Icon::EyeOff } else { Icon::Eye };
            buttons.push((
                Ok(icon),
                format!("{} {name}", if hidden { "Show" } else { "Hide" }),
                !hidden,
                Command::TrackHide(lane, !hidden),
            ));
        }
        // This track's level (what is heard of it), at the header's right edge.
        let key = if lane.is_audio() { -i32::from(lane.index()) } else { i32::from(lane.index()) };
        let level = self.levels.tracks.get(&key).copied().unwrap_or(0.0);
        let bar =
            Rect::from_min_max(pos2(head.max.x - 7.0, head.min.y + 3.0), pos2(head.max.x - 3.0, head.max.y - 3.0));
        if bar.intersects(visible) {
            draw_meter(&painter, bar, level);
            ui.interact(bar.intersect(visible), egui::Id::unique(("track-meter", lane)), Sense::hover())
                .on_hover_text(format!("{name}: {}", meter_text(level)));
        }
        // Fader and pan of a sound track (a drag is heard at once and is one undo step).
        if lane.is_audio() && head.height() >= 38.0 {
            let n = lane.index();
            let preview = self.mix_preview.as_ref().filter(|(t, _)| *t == n).map(|(_, patch)| *patch);
            let mut gain = preview.and_then(|p| p.gain).unwrap_or(mix.gain.unwrap_or(100.0));
            let mut pan = preview.and_then(|p| p.pan).unwrap_or(mix.pan.unwrap_or(0.0));
            let gr = Rect::from_min_size(pos2(head.min.x + 36.0, head.min.y + 22.0), vec2(56.0, 16.0));
            let pr = Rect::from_min_size(pos2(head.min.x + 96.0, head.min.y + 22.0), vec2(44.0, 16.0));
            if gr.max.y <= visible.max.y && gr.min.y >= visible.min.y {
                // The same gain in dB, in the space left of the field.
                painter.text(
                    pos2(gr.min.x - 3.0, gr.center().y),
                    Align2::RIGHT_CENTER,
                    crate::mixer::gain_db(gain).trim_end_matches(" dB"),
                    FontId::proportional(10.0),
                    theme::MUTED,
                );
                // Automation stands in for the fader and the pan.
                use crate::automation::Curve;
                let free = |curve: Curve| curve.points(project, n).is_empty();
                let g = ui
                    .put(gr, |ui: &mut Ui| {
                        let v =
                            egui::DragValue::new(&mut gain).range(0.0..=200.0).speed(0.5).max_decimals(0).suffix("%");
                        let read = |t: &str| crate::mixer::parse_gain(t, false);
                        let v = crate::number::shown_as(v, |v| format!("{v:.0}"), read);
                        ui.add_enabled(free(Curve::Volume), v)
                    })
                    .on_hover_text(format!(
                        "{name} volume: {gain:.0}%, {} (type a percentage or dB)",
                        crate::mixer::gain_db(gain)
                    ))
                    .on_disabled_hover_text(crate::mixer::automated_text(n, Curve::Volume));
                let p = ui
                    .put(pr, |ui: &mut Ui| {
                        ui.add_enabled(free(Curve::Pan), crate::mixer::pan_field(egui::DragValue::new(&mut pan)))
                    })
                    .on_hover_text(format!("{name} pan"))
                    .on_disabled_hover_text(crate::mixer::automated_text(n, Curve::Pan));
                use splice_model::edit::project_ops::MixPatch;
                let escaped = crate::number::left_with_escape(ui.ctx());
                let (gained, panned) = (g.changed() && !escaped, p.changed() && !escaped);
                if gained {
                    self.preview_mix(n, MixPatch { gain: Some(gain), ..Default::default() });
                }
                if panned {
                    self.preview_mix(n, MixPatch { pan: Some(pan), ..Default::default() });
                }
                if g.drag_stopped() || (gained && !g.dragged()) {
                    self.pending.push(Command::TrackGain(n, gain));
                }
                if p.drag_stopped() || (panned && !p.dragged()) {
                    self.pending.push(Command::TrackPan(n, pan));
                }
            }
        }
        let mut x = head.min.x + 36.0;
        let y = head.min.y + 4.0;
        // (Five buttons of a sound track fit where four do.)
        let (wide, pitch) = if buttons.len() > 4 { (19.0, 21.0) } else { (22.0, 25.0) };
        for (text, label, on, cmd) in buttons {
            let r = Rect::from_min_size(pos2(x, y), vec2(wide, 18.0));
            if r.max.y <= visible.max.y && r.min.y >= visible.min.y {
                let key = match text {
                    Ok(i) => format!("{i:?}"),
                    Err(t) => t.to_string(),
                };
                let resp = ui.interact(r, egui::Id::unique(("track-btn", lane, key)), Sense::click());
                let resp = resp.on_hover_text(&label);
                resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::CheckBox, true, on, &label));
                let fill = if on { theme::ACCENT_DARK } else { theme::PANEL };
                painter.rect_filled(r, 3.0, fill);
                painter.rect_stroke(
                    r,
                    3.0,
                    Stroke::new(1.0, if on { theme::ACCENT } else { theme::LINE }),
                    StrokeKind::Inside,
                );
                let color = if on { theme::ACCENT } else { theme::MUTED };
                match text {
                    Ok(icon) => crate::icons::paint(&painter, r.shrink(2.0), icon, color),
                    Err(t) => {
                        painter.text(r.center(), Align2::CENTER_CENTER, t, FontId::proportional(11.0), color);
                    }
                }
                if resp.clicked() {
                    self.pending.push(cmd);
                }
            }
            x += pitch;
        }
    }

    fn timeline_toolbar(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            for (tool, icon, tip) in [
                (Tool::Select, crate::icons::Icon::Select, "Selection tool (V)"),
                (Tool::Razor, crate::icons::Icon::Razor, "Razor tool (C)"),
            ] {
                if crate::icons::button(ui, icon, tip, self.tool == tool).clicked() {
                    self.tool = tool;
                }
            }
            ui.separator();
            if ui.selectable_label(self.prefs.snapping, "Snap").on_hover_text("Snapping (N)").clicked() {
                self.pending.push(Command::Action(crate::keymap::Action::ToggleSnap));
            }
            if ui.selectable_label(self.prefs.ripple, "Ripple").on_hover_text("Ripple trims and deletes (R)").clicked()
            {
                self.pending.push(Command::Action(crate::keymap::Action::ToggleRipple));
            }
            if ui
                .selectable_label(self.prefs.linked_selection, "Linked")
                .on_hover_text("Linked selection (Ctrl+Shift+L)")
                .clicked()
            {
                self.pending.push(Command::Action(crate::keymap::Action::ToggleLinkedSelection));
            }
            ui.separator();
            if ui.small_button("+V").on_hover_text("Add a video track").clicked() {
                self.pending.push(Command::AddTrack(TrackKind::Video));
            }
            if ui.small_button("−V").on_hover_text("Remove the top video track").clicked() {
                self.pending.push(Command::RemoveTrack(TrackKind::Video));
            }
            if ui.small_button("+A").on_hover_text("Add an audio track").clicked() {
                self.pending.push(Command::AddTrack(TrackKind::Audio));
            }
            if ui.small_button("−A").on_hover_text("Remove the bottom audio track").clicked() {
                self.pending.push(Command::RemoveTrack(TrackKind::Audio));
            }
            ui.separator();
            if ui.small_button("−").on_hover_text("Zoom out (-)").clicked() {
                self.pending.push(Command::Action(crate::keymap::Action::ZoomOut));
            }
            if ui.small_button("+").on_hover_text("Zoom in (=)").clicked() {
                self.pending.push(Command::Action(crate::keymap::Action::ZoomIn));
            }
            if ui.small_button("Fit").on_hover_text("Zoom to fit (\\)").clicked() {
                self.pending.push(Command::Action(crate::keymap::Action::ZoomFit));
            }
            ui.label(
                egui::RichText::new(format!("{} clips", self.doc.project().clips.len())).color(theme::MUTED).small(),
            );
        });
    }

    /// `delta` for the moving clips, held so that the earliest of them stops at the start of the
    /// sequence: they all stop together and keep the spacing between them.
    fn limit_move(&self, project: &Project, delta: Time) -> Time {
        let earliest = self.moving_ids(project).iter().filter_map(|id| project.clip(id)).map(|c| c.start).min();
        earliest.map_or(delta, |first| delta.max(-first))
    }

    /// Clips that a move of the selection carries (the selection and, with linked selection,
    /// their link partners).
    pub fn moving_ids(&self, project: &Project) -> Vec<ClipId> {
        let mut ids: Vec<ClipId> = self.selection.iter().cloned().collect();
        if self.prefs.linked_selection {
            let groups: Vec<_> =
                ids.iter().filter_map(|i| project.clip(i)).filter_map(|c| c.link_group.clone()).collect();
            for g in groups {
                for c in project.clips.in_group(&g) {
                    if !ids.contains(&c.id) {
                        ids.push(c.id.clone());
                    }
                }
            }
        }
        ids
    }

    fn grab_audio(&self, project: &Project) -> Option<bool> {
        match &self.timeline.drag {
            Some(Drag::Move { grab, .. }) => project.clip(grab).map(|c| c.track.is_audio()),
            _ => self.last_grab.as_ref().and_then(|g| project.clip(g)).map(|c| c.track.is_audio()),
        }
    }

    pub(crate) fn snap_time(&mut self, t: Time, project: &Project, exclude: &[ClipId]) -> Time {
        self.timeline.snap_x = None;
        if !self.prefs.snapping {
            return project.frame_rate.snap(t);
        }
        let limit = SNAP_PX as f64 / self.timeline.pps;
        let mut best: Option<(f64, Time)> = None;
        let mut consider = |c: Time| {
            let d = (c.as_secs_f64() - t.as_secs_f64()).abs();
            if d <= limit && best.is_none_or(|(bd, _)| d < bd) {
                best = Some((d, c));
            }
        };
        consider(self.doc.editor.time);
        if let Some(m) = &project.marks {
            m.mark_in.into_iter().chain(m.mark_out).for_each(&mut consider);
        }
        for m in project.markers.iter().flatten() {
            consider(m.time);
        }
        let lo = Time::from_secs_f64(t.as_secs_f64() - limit).unwrap_or(Time::ZERO);
        let hi = Time::from_secs_f64(t.as_secs_f64() + limit).unwrap_or(Time::MAX);
        for v in self.timeline.index.lanes.values() {
            let i = v.partition_point(|e| e.end < lo);
            for e in v[i..].iter().take_while(|e| e.start <= hi) {
                if project.clips.get(e.index).is_some_and(|c| exclude.contains(&c.id)) {
                    continue;
                }
                consider(e.start);
                consider(e.end);
            }
        }
        match best {
            Some((_, c)) => {
                self.timeline.snap_x = Some(self.timeline.x_of(c));
                c
            }
            None => project.frame_rate.snap(t),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn timeline_press(
        &mut self,
        l: egui::Vec2,
        mods: egui::Modifiers,
        project: &Project,
        rows: &[TrackRef],
        tops: &[f32],
        hit: &HitTest<'_>,
    ) {
        self.focus = crate::app::Focus::Program;
        if l.y < RULER_H && l.x >= HEADER_W {
            self.timeline.drag = Some(Drag::Scrub);
            return;
        }
        if l.x < HEADER_W {
            // Resize a track from its lower edge.
            if let Some((lane, top)) =
                rows.iter().zip(tops).find(|(lane, t)| (l.y - (**t + self.timeline.height(**lane))).abs() < 3.0)
            {
                let was = self.timeline.heights.get(lane).copied();
                self.timeline.drag = Some(Drag::Height { lane: *lane, from_y: l.y, from_h: l.y - top, was });
            }
            return;
        }
        let Some((row, entry)) = hit(&self.timeline, l) else { return };
        let Some(e) = entry else {
            if !(mods.shift || mods.command || mods.ctrl) {
                self.pending.push(Command::Select(Vec::new(), crate::commands::SelectMode::Replace));
            }
            self.timeline.drag =
                Some(Drag::Marquee { from: pos2(l.x, l.y), additive: mods.shift || mods.command || mods.ctrl });
            return;
        };
        let Some(c) = project.clips.get(e.index) else { return };
        let id = c.id.clone();
        if self.tool == Tool::Razor {
            let t = self.snap_time(self.timeline.time_at(l.x), project, &[]);
            self.pending.push(Command::Razor { id, at: t, linked: !mods.alt });
            return;
        }
        let (x0, x1) = (self.timeline.x_of(e.start), self.timeline.x_of(e.end));
        let near_start = (l.x - x0).abs() < EDGE_PX && x1 - x0 > EDGE_PX * 2.0 || (l.x - x0).abs() < 2.0;
        let near_end = (l.x - x1).abs() < EDGE_PX;
        if near_start || near_end {
            let edge = if near_end { Edge::End } else { Edge::Start };
            if mods.shift {
                // Roll the cut with the neighbour on this track.
                let lane = rows[row];
                let neighbour = if edge == Edge::End {
                    self.timeline.index.lanes.get(&lane).and_then(|v| v.iter().find(|o| o.start == e.end))
                } else {
                    self.timeline.index.lanes.get(&lane).and_then(|v| v.iter().find(|o| o.end == e.start))
                };
                if let Some(nb) = neighbour.and_then(|n| project.clips.get(n.index)) {
                    let (left, right) = if edge == Edge::End { (id, nb.id.clone()) } else { (nb.id.clone(), id) };
                    let at = if edge == Edge::End { e.end } else { e.start };
                    self.timeline.drag = Some(Drag::Roll { left, right, at });
                    return;
                }
            }
            self.pending.push(Command::Select(vec![id.clone()], crate::commands::SelectMode::Replace));
            let at = if edge == Edge::End { e.end } else { e.start };
            self.timeline.drag = Some(Drag::Trim { id, edge, at, linked: !mods.alt });
            return;
        }
        if mods.alt {
            self.pending.push(Command::Select(vec![id.clone()], crate::commands::SelectMode::Replace));
            self.timeline.drag = Some(if mods.shift {
                Drag::Slide { id, from_x: l.x, delta: Time::ZERO }
            } else {
                Drag::Slip { id, from_x: l.x, delta: Time::ZERO }
            });
            return;
        }
        let mode = if mods.command || mods.ctrl {
            crate::commands::SelectMode::Toggle
        } else if mods.shift {
            crate::commands::SelectMode::Add
        } else if self.selection.contains(&id) {
            crate::commands::SelectMode::Keep
        } else {
            crate::commands::SelectMode::Replace
        };
        self.pending.push(Command::Select(vec![id.clone()], mode));
        self.timeline.drag = Some(Drag::Move { grab: id, from_x: l.x, from_row: row, delta: Time::ZERO, rows: 0 });
    }

    fn timeline_drag(&mut self, l: egui::Vec2, mods: egui::Modifiers, project: &Project, rows: &[TrackRef]) {
        let Some(drag) = self.timeline.drag.clone() else { return };
        match drag {
            Drag::Scrub => {
                let t = project.frame_rate.snap(self.timeline.time_at(l.x));
                self.pending.push(Command::Seek(t));
            }
            Drag::Height { lane, from_y, from_h, .. } => {
                let h = (from_h + l.y - from_y).clamp(MIN_TRACK_H, 240.0);
                self.timeline.heights.insert(lane, h);
            }
            Drag::Move { grab, from_x, from_row, .. } => {
                let Some(c) = project.clip(&grab) else { return };
                let raw = Time::from_secs_f64((l.x - from_x) as f64 / self.timeline.pps).unwrap_or(Time::ZERO);
                let moving = self.moving_ids(project);
                // Snap the grabbed clip's start or end.
                let start = (c.start + raw).max(Time::ZERO);
                let snapped_start = self.snap_time(start, project, &moving);
                let delta = if snapped_start != project.frame_rate.snap(start) {
                    snapped_start - c.start
                } else {
                    let end = c.end() + raw;
                    let snapped_end = self.snap_time(end, project, &moving);
                    if snapped_end != project.frame_rate.snap(end) {
                        snapped_end - c.end()
                    } else {
                        project.frame_rate.snap(raw)
                    }
                };
                let delta = self.limit_move(project, delta);
                let tops = self.timeline.row_tops(rows);
                let row = tops
                    .iter()
                    .zip(rows)
                    .position(|(t, lane)| l.y >= *t && l.y < t + self.timeline.height(*lane))
                    .unwrap_or(from_row);
                let dr = if rows.get(row).is_some_and(|r| r.is_audio() == c.track.is_audio()) {
                    row as i32 - from_row as i32
                } else {
                    0
                };
                self.timeline.drag = Some(Drag::Move { grab, from_x, from_row, delta, rows: dr });
            }
            Drag::Trim { id, edge, linked, .. } => {
                let t = self.snap_time(self.timeline.time_at(l.x), project, std::slice::from_ref(&id));
                self.timeline.drag = Some(Drag::Trim { id, edge, at: t, linked });
            }
            Drag::Roll { left, right, .. } => {
                let t = self.snap_time(self.timeline.time_at(l.x), project, &[left.clone(), right.clone()]);
                self.timeline.drag = Some(Drag::Roll { left, right, at: t });
            }
            Drag::Slip { id, from_x, .. } => {
                let d = Time::from_secs_f64((l.x - from_x) as f64 / self.timeline.pps).unwrap_or(Time::ZERO);
                self.timeline.drag = Some(Drag::Slip { id, from_x, delta: project.frame_rate.snap(d) });
            }
            Drag::Slide { id, from_x, .. } => {
                let d = Time::from_secs_f64((l.x - from_x) as f64 / self.timeline.pps).unwrap_or(Time::ZERO);
                self.timeline.drag = Some(Drag::Slide { id, from_x, delta: project.frame_rate.snap(d) });
            }
            Drag::Transition(_) => self.transition_drag(l, mods.shift, project),
            Drag::Fade(_) => self.fade_drag(l, project),
            Drag::Automation(_) => self.automation_drag(l, project, rows),
            Drag::Marquee { .. } => {}
        }
    }

    /// Escape, or the window losing the keyboard, during a drag on the timeline: the drag is given
    /// up and nothing is committed (a track's height goes back; a scrub just ends). Whether there
    /// was one; the Escape that did it is then not for anything else.
    pub(crate) fn cancel_timeline_drag(&mut self, ctx: &egui::Context) -> bool {
        if self.timeline.drag.is_none() {
            return false;
        }
        let (escape, blurred) = ctx.input(|i| {
            let escape =
                i.events.iter().any(|e| matches!(e, egui::Event::Key { key: egui::Key::Escape, pressed: true, .. }));
            // (The event, not `focused`: that is false until a window manager says otherwise, and
            // without one no drag would live.)
            let blurred = i.events.iter().any(|e| matches!(e, egui::Event::WindowFocused(false)));
            (escape, blurred)
        });
        if !(escape || blurred) {
            return false;
        }
        self.timeline.snap_x = None;
        if let Some(Drag::Height { lane, was, .. }) = self.timeline.drag.take() {
            match was {
                Some(h) => self.timeline.heights.insert(lane, h),
                None => self.timeline.heights.remove(&lane),
            };
        }
        escape
    }

    fn timeline_release(&mut self, l: egui::Vec2, project: &Project, rows: &[TrackRef], tops: &[f32]) {
        let drag = self.timeline.drag.take();
        self.timeline.snap_x = None;
        if let Some(Drag::Move { grab, .. }) = &drag {
            self.last_grab = Some(grab.clone());
        }
        match drag {
            Some(Drag::Move { delta, rows: dr, .. }) => {
                let delta = self.limit_move(project, delta);
                if delta == Time::ZERO && dr == 0 {
                    return;
                }
                let mut moves = Vec::new();
                let grab_audio = self.grab_audio(project);
                for id in self.moving_ids(project) {
                    let Some(c) = project.clip(&id) else { continue };
                    let Some(r) = rows.iter().position(|x| *x == c.track) else { continue };
                    // Rows move only clips of the grabbed clip's kind; partners keep their tracks.
                    let dr = if Some(c.track.is_audio()) == grab_audio { dr } else { 0 };
                    let track = match shift_row(rows, r, dr, c.track.is_audio()) {
                        Some(nr) => rows[nr],
                        None => {
                            // Past the last track: a new one is needed (the move makes it).
                            let n = i64::from(c.track.index()) + i64::from(if c.track.is_audio() { dr } else { -dr });
                            let Some(t) = TrackRef::new(c.track.kind(), n) else { continue };
                            t
                        }
                    };
                    moves.push(splice_model::edit::ops::Move {
                        id: c.id.clone(),
                        start: (c.start + delta).max(Time::ZERO),
                        track: track.signed(),
                    });
                }
                self.pending.push(Command::MoveClips(moves));
            }
            Some(Drag::Trim { id, edge, at, linked }) => {
                self.pending.push(Command::Trim { id, edge, at, ripple: self.prefs.ripple, linked });
            }
            Some(Drag::Roll { left, right, at }) => self.pending.push(Command::Roll { left, right, at }),
            Some(Drag::Transition(d)) => self.transition_release(d),
            Some(Drag::Fade(d)) => self.fade_release(d),
            Some(Drag::Automation(d)) => self.automation_release(d, project),
            Some(Drag::Slip { id, delta, .. }) if delta != Time::ZERO => {
                let speed = project.clip(&id).map_or(1.0, |c| slip_way(c) * c.speed());
                let source = Time::from_secs_f64(-delta.as_secs_f64() * speed).unwrap_or(Time::ZERO);
                self.pending.push(Command::Slip { id, delta: source });
            }
            Some(Drag::Slide { id, delta, .. }) if delta != Time::ZERO => {
                self.pending.push(Command::Slide { id, delta })
            }
            Some(Drag::Marquee { from, additive }) => {
                let r = Rect::from_two_pos(from, pos2(l.x, l.y));
                if r.width() < 3.0 && r.height() < 3.0 {
                    // A click on empty track space moves the playhead.
                    let t = project.frame_rate.snap(self.timeline.time_at(l.x));
                    self.pending.push(Command::Seek(t));
                    return;
                }
                let (t0, t1) = (self.timeline.time_at(r.min.x), self.timeline.time_at(r.max.x));
                let mut ids = Vec::new();
                for (lane, top) in rows.iter().zip(tops) {
                    let h = self.timeline.height(*lane);
                    if top + h < r.min.y || *top > r.max.y {
                        continue;
                    }
                    for e in self.timeline.index.visible(*lane, t0, t1.max(t0 + Time::TICK)) {
                        if let Some(c) = project.clips.get(e.index) {
                            ids.push(c.id.clone());
                        }
                    }
                }
                let mode =
                    if additive { crate::commands::SelectMode::Add } else { crate::commands::SelectMode::Replace };
                self.pending.push(Command::Select(ids, mode));
            }
            _ => {}
        }
    }
}

/// Which way a change of a clip's source In moves its picture on the timeline: later source
/// moves a forward clip's picture to the left, a reversed clip's to the right (so slipping goes
/// the other way for it).
pub(crate) fn slip_way(c: &splice_model::schema::Clip) -> f64 {
    if c.is_reverse() { -1.0 } else { 1.0 }
}

/// The row a clip lands on when the grabbed clip moved `dr` rows (picture rows count upwards
/// from V1, sound rows downwards from A1); `None` when there is no such track yet.
fn shift_row(rows: &[TrackRef], r: usize, dr: i32, audio: bool) -> Option<usize> {
    let nr = r as i64 + i64::from(dr);
    let lane = rows.get(usize::try_from(nr).ok()?)?;
    (lane.is_audio() == audio).then_some(nr as usize)
}

#[allow(clippy::too_many_arguments)]
fn draw_waveform(
    p: &egui::Painter,
    body: Rect,
    c: &splice_model::schema::Clip,
    shift: Time,
    peaks: &[f32],
    view: &TimelineView,
    ox: f32,
) {
    let clip_rect = body.shrink2(vec2(1.0, 3.0));
    let mid = clip_rect.center().y + 4.0;
    let half = (clip_rect.height() / 2.0 - 4.0).max(2.0);
    let x0 = clip_rect.min.x.max(p.clip_rect().min.x);
    let x1 = clip_rect.max.x.min(p.clip_rect().max.x);
    let per = crate::probe::PEAKS_PER_SECOND as f64;
    let mut x = x0;
    let mut shapes = Vec::new();
    let px = 2.0;
    while x < x1 {
        // Source times of this column (speed, reverse and ramps through the model).
        let at = |x: f32| {
            let t_seq = view.left + (x - ox - HEADER_W) as f64 / view.pps;
            let local = Time::from_secs_f64((t_seq - c.start.as_secs_f64()).max(0.0)).unwrap_or(Time::ZERO);
            (splice_model::edit::ops::source_at(c, local) + shift).as_secs_f64()
        };
        let (sa, sb) = (at(x), at(x + px));
        let a = (sa.min(sb) * per).max(0.0) as usize;
        let b = (sa.max(sb) * per).max(0.0) as usize;
        let v = peaks
            .get(a..=b.min(peaks.len().saturating_sub(1)).max(a))
            .map_or(0.0, |s| s.iter().fold(0f32, |m, v| m.max(*v)));
        let h = v * half;
        shapes.push(egui::Shape::line_segment(
            [pos2(x, mid - h), pos2(x, mid + h)],
            Stroke::new(1.0, Color32::from_white_alpha(110)),
        ));
        x += px;
    }
    p.extend(shapes);
}

/// The file a clip plays and the shift from the clip's source times to that file's (a
/// subclip's offset in its parent), or `None` for clips without a playable file.
fn clip_source(
    project: &splice_model::ValidProject,
    c: &splice_model::schema::Clip,
    paths: &std::collections::HashMap<splice_model::MediaId, std::path::PathBuf>,
) -> Option<(std::path::PathBuf, Time)> {
    let r = splice_model::edit::resolve(project, c);
    let item = r.item?;
    paths.get(&item.id).map(|p| (p.clone(), r.in_shift))
}

/// Thumbnails along a picture clip, one per slot of the track's height (16:9 slots), each the
/// source picture at the slot's start on a grid of the slot's length (so scrolling reuses them).
#[allow(clippy::too_many_arguments)]
fn draw_filmstrip(
    p: &egui::Painter,
    body: Rect,
    c: &splice_model::schema::Clip,
    path: &std::path::Path,
    raw: Option<&std::sync::Arc<crate::strips::RawOf>>,
    reading: &crate::input_colour::Reading,
    covered: bool,
    shift: Time,
    view: &TimelineView,
    strips: &mut crate::strips::Strips,
    ox: f32,
) {
    let inner = body.shrink2(vec2(1.0, 1.0));
    let h = inner.height() - 14.0;
    if h < 12.0 {
        return;
    }
    let slot = (h * 16.0 / 9.0).max(16.0);
    let visible = inner.intersect(p.clip_rect());
    if visible.width() <= 0.0 {
        return;
    }
    // Slots are laid from the clip's start so they do not move as it scrolls.
    let first = ((visible.min.x - inner.min.x) / slot).floor().max(0.0);
    let step = Time::from_secs_f64((slot as f64 / view.pps * c.speed()).max(1e-3)).unwrap_or(Time::from_secs(1));
    let mut x = inner.min.x + first * slot;
    while x < visible.max.x {
        let first_tile = x <= inner.min.x + 0.5;
        let t_seq = view.left + (x - ox - HEADER_W) as f64 / view.pps;
        let local = if first_tile {
            Time::ZERO
        } else {
            Time::from_secs_f64((t_seq - c.start.as_secs_f64()).max(0.0)).unwrap_or(Time::ZERO)
        };
        let src = splice_model::edit::ops::source_at(c, local) + shift;
        let r = Rect::from_min_size(pos2(x, inner.min.y + 14.0), vec2(slot - 1.0, h));
        // The clip's first tile is its In point exactly; the rest sit on a grid that scrolling
        // and zooming reuse.
        let grid = (!first_tile).then_some(step);
        let at = src.max(Time::ZERO);
        let tex = match raw {
            Some(of) => strips.raw_thumb(of, path, reading, at, grid, covered),
            None => strips.thumb(path, reading, at, grid, covered),
        };
        if let Some(tex) = tex {
            let [tw, th] = tex.size();
            let w = (h * tw as f32 / th.max(1) as f32).min(slot - 1.0);
            let img = Rect::from_min_size(r.min, vec2(w, h));
            p.with_clip_rect(inner.intersect(p.clip_rect())).image(
                tex.id(),
                img,
                Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                Color32::from_white_alpha(230),
            );
        } else {
            p.rect_filled(r.intersect(inner), 1.0, Color32::from_black_alpha(40));
        }
        x += slot;
    }
}

/// A level meter bar (bottom up): green to -18 dBFS, yellow to -6, red above.
fn draw_meter(p: &egui::Painter, bar: Rect, level: f32) {
    p.rect_filled(bar, 1.0, Color32::from_black_alpha(120));
    let db = if level > 0.0 { 20.0 * level.log10() } else { -120.0 };
    let f = ((db + 60.0) / 60.0).clamp(0.0, 1.0);
    if f <= 0.0 {
        return;
    }
    let lit = Rect::from_min_max(pos2(bar.min.x, bar.max.y - bar.height() * f), bar.max);
    let color = if db > -6.0 {
        Color32::from_rgb(0xe0, 0x50, 0x40)
    } else if db > -18.0 {
        Color32::from_rgb(0xe0, 0xc0, 0x40)
    } else {
        Color32::from_rgb(0x50, 0xc0, 0x60)
    };
    p.rect_filled(lit, 1.0, color);
}

/// A level in words for hover text.
fn meter_text(level: f32) -> String {
    if level <= 0.0 { "silent".into() } else { format!("peak {:.1} dBFS", 20.0 * level.log10()) }
}

/// What the render engine cannot draw as asked, per clip (features not rendered yet,
/// fallbacks): the notices of a frame plan of that clip alone at its first frame, and for a nest
/// of each clip inside alone at its own first frame, made when the clip comes into view and kept
/// until it or the media list changes.
#[derive(Default)]
pub struct Notices {
    held: std::collections::HashMap<ClipId, (std::sync::Arc<splice_model::schema::Clip>, Vec<String>)>,
    /// A nest that is not looked through yet, the clips left and what was found so far.
    begun: Option<(std::sync::Arc<Clip>, Vec<Inside>, Vec<String>)>,
    /// The project without its clips.
    bare: Option<Project>,
    /// Plans left to make in this redraw.
    room: usize,
    /// Plans made (shown to tests).
    pub plans: usize,
}

/// Plans made for notices in one redraw at most; the clips left over get theirs in the next.
const PLANS_A_REDRAW: usize = 100;
/// Notices kept of clips that may be gone, or twice the project's clips if that is more. (Not
/// fewer than are in view: those would be planned again without end.)
const KEPT_NOTICES: usize = 10_000;

/// A clip somewhere inside a nest that is on the timeline.
struct Inside {
    /// Its sequence, without the other clips.
    of: std::sync::Arc<Project>,
    clip: std::sync::Arc<Clip>,
    /// The nests it is in, the outermost first.
    nests: Vec<std::sync::Arc<Media>>,
}

impl Inside {
    /// Those of the nest that clip `c` of `p` plays, and of the nests in it, that begin where the
    /// timeline shows them: `up` is where that has a time of `p` (none for any other clip).
    fn all(p: &Project, c: &Clip, nests: &[std::sync::Arc<Media>], up: &dyn Fn(Time) -> Option<Time>) -> Vec<Inside> {
        let Some((nest, into)) = p.media_of(c).and_then(|m| splice_engine::plan::root_media(p, m).ok()) else {
            return Vec::new();
        };
        let Some(child) = nest.nested_project.as_deref() else { return Vec::new() };
        let nests: Vec<_> = nests.iter().chain(p.media.iter().find(|m| m.id == nest.id)).cloned().collect();
        let of = std::sync::Arc::new(Project { clips: Default::default(), ..child.clone() });
        let up = |t: Time| up(c.start + splice_model::edit::ops::local_for(c, p.frame_rate, t - into)?);
        let mut all = Vec::new();
        for i in child.clips.iter().filter(|i| i.kind != ClipKind::Audio && i.is_enabled()) {
            if up(i.start).is_some() {
                all.push(Inside { of: of.clone(), clip: i.clone(), nests: nests.clone() });
            }
            all.extend(Inside::all(child, i, &nests, &up));
        }
        all
    }

    /// What is said of it on clip `on` of the timeline.
    fn notices(&self, on: &ClipId) -> Vec<splice_engine::Notice> {
        let p = Project { clips: [self.clip.clone()].into_iter().collect(), ..Project::clone(&self.of) };
        let frame = p.frame_rate.frame_ceil(self.clip.start).max(0);
        let Ok(plan) = splice_engine::plan_frame(&p, frame, splice_engine::Strictness::Monitor) else {
            return Vec::new();
        };
        let up = |n, m: &std::sync::Arc<Media>| splice_engine::nest::from_nest(&n, m, on);
        plan.notices.into_iter().map(|n| self.nests.iter().rev().fold(n, up)).collect()
    }
}

/// Whether one is the other but for its clips, as far as these are drawn by it.
pub(crate) fn same_but_clips(a: &Project, b: &Project) -> bool {
    a.frame_rate == b.frame_rate
        && a.track_state == b.track_state
        && a.media.len() == b.media.len()
        && a.media.iter().zip(&b.media).all(|(a, b)| std::sync::Arc::ptr_eq(a, b))
}

/// Whether clip `c` is as it was in `of`, if elsewhere: the same is said of it, and of all in it.
/// (Clips of one frame rate, which begin on its frames.)
pub(crate) fn as_before(of: &std::sync::Arc<Clip>, c: &std::sync::Arc<Clip>) -> bool {
    std::sync::Arc::ptr_eq(of, c)
        || of == c
        || (of.start != c.start && Clip { start: c.start, ..Clip::clone(of) } == **c)
}

/// Adds what `notices` say to `notes`, each once.
fn tell(notices: Vec<splice_engine::Notice>, notes: &mut Vec<String>) {
    for n in notices {
        let text = match n.kind {
            // (The clip is planned without the one it follows or stands in, and at one frame, inside a nest
            // too: the [`crate::standing::Marks`] know.)
            splice_engine::NoticeKind::Adrift(_) => continue,
            splice_engine::NoticeKind::NotRenderedYet(what) => format!("{what}: not rendered yet"),
            other => other.text(),
        };
        if !notes.contains(&text) {
            notes.push(text);
        }
    }
}

impl Notices {
    /// Forgets what a changed project makes wrong for clips that did not change themselves.
    fn refresh(&mut self, p: &Project) {
        let same = self.bare.as_ref().is_some_and(|b| same_but_clips(b, p));
        if !same || self.held.len() > KEPT_NOTICES.max(2 * p.clips.len()) {
            self.held.clear();
            self.begun = None;
            self.bare = Some(Project { clips: Default::default(), ..p.clone() });
        }
    }

    /// A clip's notices, as far as they are known.
    pub fn get(&self, id: &ClipId) -> Option<&Vec<String>> {
        self.held.get(id).map(|(_, notes)| notes).filter(|n| !n.is_empty())
    }

    /// A clip's notices, planned if they are not known. False when this redraw has made its share.
    fn look(&mut self, c: &std::sync::Arc<splice_model::schema::Clip>) -> bool {
        if c.kind == ClipKind::Audio || !c.is_enabled() {
            self.held.remove(&c.id);
            return true;
        }
        let Some(bare) = self.bare.as_mut() else { return true };
        if let Some((of, _)) = self.held.get_mut(&c.id)
            && as_before(of, c)
        {
            of.clone_from(c);
            return true;
        }
        if self.room == 0 {
            return false;
        }
        let (mut inside, mut notes) = match self.begun.take() {
            Some((of, inside, notes)) if as_before(&of, c) => (inside, notes),
            _ => {
                self.room -= 1;
                self.plans += 1;
                bare.clips = [c.clone()].into_iter().collect();
                let frame = bare.frame_rate.frame_ceil(c.start).max(0);
                let plan = splice_engine::plan_frame(bare, frame, splice_engine::Strictness::Monitor);
                let mut notes = Vec::new();
                tell(plan.map(|p| p.notices).unwrap_or_default(), &mut notes);
                (Inside::all(bare, c, &[], &Some), notes)
            }
        };
        while let Some(i) = inside.pop() {
            let Some(room) = self.room.checked_sub(1) else {
                inside.push(i);
                self.begun = Some((c.clone(), inside, notes));
                return false;
            };
            self.room = room;
            self.plans += 1;
            tell(i.notices(&c.id), &mut notes);
        }
        self.held.insert(c.id.clone(), (c.clone(), notes));
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use splice_model::ValidProject;
    use splice_model::schema::Transition;

    /// The clips of a project whose notices are looked at, all in one redraw.
    fn look(n: &mut Notices, p: &ValidProject) -> usize {
        let before = n.plans;
        n.refresh(p);
        n.room = usize::MAX;
        p.clips.iter().for_each(|c| assert!(n.look(c)));
        n.plans - before
    }

    /// What the plan of the whole project says of each clip at its first frame.
    fn expected(p: &ValidProject, c: &splice_model::schema::Clip) -> Vec<String> {
        if c.kind == ClipKind::Audio || !c.is_enabled() {
            return Vec::new();
        }
        let frame = p.frame_rate.frame_ceil(c.start);
        let plan = splice_engine::plan_frame(p, frame, splice_engine::Strictness::Monitor).unwrap();
        let of = plan.notices.into_iter().filter(|n| n.clip.as_ref() == Some(&c.id));
        of.map(|n| match n.kind {
            splice_engine::NoticeKind::NotRenderedYet(what) => format!("{what}: not rendered yet"),
            other => other.text(),
        })
        .collect()
    }

    /// Clips that keep what they had are not planned again; the others say what is true now.
    #[test]
    fn notices_are_planned_again_only_for_what_changed() {
        let mut p = crate::document::bench_project(120, None).to_project();
        for i in 0..p.clips.len() {
            let mut c = p.clips[i].as_ref().clone();
            match i % 10 {
                0 => c.transition = Some(Transition::Other("starSwipe".into())),
                2 => c.transition = Some(Transition::Dissolve),
                4 => c.enabled = Some(false),
                _ => {}
            }
            if i % 6 == 0 {
                let keys = serde_json::json!({"testOnly.neverRendered": [{"time": Time::ZERO, "value": 1.0}]});
                c.keyframes = serde_json::from_value(keys).unwrap();
            }
            p.clips.set(i, std::sync::Arc::new(c));
        }
        let p = ValidProject::check(p).unwrap();
        let pictures = p.clips.iter().filter(|c| c.kind != ClipKind::Audio && c.is_enabled()).count();
        let mut n = Notices::default();
        let right = |n: &Notices, p: &ValidProject| {
            for c in p.clips.iter() {
                assert_eq!(n.get(&c.id).cloned().unwrap_or_default(), expected(p, c), "{:?}", c.id);
            }
        };
        assert_eq!(look(&mut n, &p), pictures);
        right(&n, &p);
        assert!(p.clips.iter().filter(|c| n.get(&c.id).is_some()).count() > 15, "there is something to say");
        assert_eq!(look(&mut n, &p), 0);
        // A redraw makes its share of the plans; the next goes on.
        let mut few = Notices::default();
        few.refresh(&p);
        few.room = 3;
        assert!(p.clips.iter().filter(|c| !few.look(c)).count() == pictures - 3 && few.plans == 3);

        // One clip changes: one plan.
        let mut q = p.to_project();
        let mut c = q.clips[0].as_ref().clone();
        c.transition = Some(Transition::Other("another".into()));
        q.clips.set(0, std::sync::Arc::new(c));
        let q = ValidProject::check(q).unwrap();
        assert_eq!(look(&mut n, &q), 1);
        right(&n, &q);
        assert!(n.get(&q.clips[0].id).unwrap().iter().any(|t| t.contains("another")));

        // Their file goes offline; a track is hidden.
        let mut q = q.to_project();
        std::sync::Arc::make_mut(&mut q.media[0]).offline = Some(true);
        let q = ValidProject::check(q).unwrap();
        look(&mut n, &q);
        right(&n, &q);
        assert!(n.get(&q.clips[2].id).unwrap().iter().any(|t| t.contains("offline")));
        let mut q = q.to_project();
        let hidden = splice_model::schema::TrackState { hidden: Some(true), ..Default::default() };
        q.track_state = Some([("video:1".to_owned(), hidden)].into());
        let q = ValidProject::check(q).unwrap();
        look(&mut n, &q);
        right(&n, &q);
        assert!(n.get(&q.clips[0].id).is_none(), "nothing is said of a hidden track");
    }

    /// A part of a nest, as a media item of its own, is marked for what is in that part.
    #[test]
    fn a_part_of_a_nest_is_marked_for_what_it_shows() {
        let file = |id: &str, offline: bool| {
            serde_json::json!({"id": id, "name": format!("{id}.mov"), "src": format!("/x/{id}.mov"), "type": "video",
                "duration": 100, "offline": offline})
        };
        let clip = |id: &str, media: &str, start: u32, duration: u32| {
            serde_json::json!({"id": id, "mediaId": media, "type": "video", "track": 1, "start": start,
                "duration": duration, "in": 0})
        };
        let sequence = |media: serde_json::Value, clips: serde_json::Value| serde_json::json!({"name": "s", "width": 320, "height": 180, "fps": 24, "media": media, "clips": clips});
        // Good for 10 s, then a file that is offline for 2 s, then a good one again.
        let inside = sequence(
            serde_json::json!([file("good", false), file("lost", true)]),
            serde_json::json!([clip("a", "good", 0, 10), clip("b", "lost", 10, 2), clip("c", "good", 12, 8)]),
        );
        let part = |id: &str, from: u32| {
            serde_json::json!({"id": id, "name": id, "src": "", "type": "video", "duration": 4,
                "parentMediaId": "nest", "subclipIn": from, "subclipOut": from + 4})
        };
        let nest = serde_json::json!({"id": "nest", "name": "nest", "src": "", "type": "video", "duration": 20, "nestedProject": inside});
        let j = sequence(
            serde_json::json!([nest, part("early", 0), part("with", 8), part("late", 13)]),
            serde_json::json!([clip("early", "early", 0, 4), clip("with", "with", 4, 4), clip("late", "late", 8, 4)]),
        );
        let p = splice_model::migrate::import_reference(&j, Default::default()).and_then(|i| i.valid()).unwrap();
        let mut n = Notices::default();
        look(&mut n, &p);
        let told = |id: &str| n.get(&id.into()).is_some_and(|t| t.iter().any(|t| t.contains("lost.mov is offline")));
        assert_eq!(["early", "with", "late"].map(told), [false, true, false]);
    }

    /// A nest is marked for what begins later in it, two levels down too, as far as the clip
    /// shows it; and once, over as many redraws as it takes.
    #[test]
    fn a_nest_is_marked_for_trouble_that_begins_later_in_it() {
        let sequence = |name: &str, media: serde_json::Value, clips: serde_json::Value| serde_json::json!({"name": name, "width": 320, "height": 180, "fps": 24, "media": media, "clips": clips});
        let file = |id: &str, offline: bool| {
            serde_json::json!({"id": id, "name": format!("{id}.mov"), "src": format!("/x/{id}.mov"), "type": "video",
                "duration": 100, "offline": offline})
        };
        let nest = |id: &str, inside: serde_json::Value| serde_json::json!({"id": id, "name": id, "src": "", "type": "video", "duration": 20, "nestedProject": inside});
        let clip = |id: &str, media: &str, start: f64, duration: f64, more: serde_json::Value| {
            let mut c = serde_json::json!({"id": id, "mediaId": media, "type": "video", "track": 1, "start": start,
                "duration": duration, "in": 0});
            c.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            c
        };
        let none = || serde_json::json!({});
        // Good for 4 s, then a file that is offline for 2 s, then a good one again.
        let deep = sequence(
            "deep",
            serde_json::json!([file("good", false), file("lost", true)]),
            serde_json::json!([
                clip("a", "good", 0.0, 4.0, none()),
                clip("b", "lost", 4.0, 2.0, none()),
                clip("c", "good", 6.0, 14.0, none()),
            ]),
        );
        let middle = sequence(
            "middle",
            serde_json::json!([file("good", false), nest("deep", deep)]),
            serde_json::json!([clip("d", "good", 0.0, 3.0, none()), clip("e", "deep", 3.0, 17.0, none())]),
        );
        let clips = [
            ("whole", clip("whole", "nest", 0.0, 20.0, none()), true),
            ("fast", clip("fast", "nest", 20.0, 5.0, serde_json::json!({"speed": 4.0})), true),
            ("back", clip("back", "nest", 30.0, 20.0, serde_json::json!({"reverse": true})), true),
            ("before", clip("before", "nest", 50.0, 6.5, none()), false),
            ("after", clip("after", "nest", 60.0, 5.0, serde_json::json!({"in": 10})), false),
            ("off", clip("off", "nest", 70.0, 20.0, serde_json::json!({"enabled": false})), false),
        ];
        let list: Vec<_> = clips.iter().map(|c| c.1.clone()).collect();
        let j = sequence("top", serde_json::json!([nest("nest", middle)]), serde_json::json!(list));
        let p = splice_model::migrate::import_reference(&j, Default::default()).and_then(|i| i.valid()).unwrap();
        let mut n = Notices::default();
        assert!(look(&mut n, &p) > clips.len());
        for (id, _, marked) in &clips {
            let told = n.get(&(*id).into()).cloned().unwrap_or_default();
            assert_eq!(
                told.iter().filter(|t| t.contains("lost.mov is offline")).count(),
                usize::from(*marked),
                "{id}: {told:?}"
            );
        }
        assert_eq!(look(&mut n, &p), 0, "and that is all");
        // A plan for each redraw: the same, in as many redraws.
        let mut slow = Notices::default();
        let mut redraws = 0;
        loop {
            slow.refresh(&p);
            slow.room = 1;
            let left = p.clips.iter().filter(|c| !slow.look(c)).count();
            redraws += 1;
            if left == 0 {
                break;
            }
            assert!(redraws < 100);
        }
        assert_eq!(slow.plans, n.plans);
        p.clips.iter().for_each(|c| assert_eq!(slow.get(&c.id), n.get(&c.id)));

        // Moved, they are not looked through again; half looked through, only the rest is.
        let mut q = p.to_project();
        let clips = q.clips.iter().map(|c| Clip { start: c.start + Time::from_secs(1), ..Clip::clone(c) });
        q.clips = clips.map(std::sync::Arc::new).collect();
        let q = ValidProject::check(q).unwrap();
        assert_eq!(look(&mut n, &q), 0);
        q.clips.iter().for_each(|c| assert_eq!(slow.get(&c.id), n.get(&c.id)));
        let mut half = Notices::default();
        half.refresh(&p);
        half.room = 3;
        assert!(!half.look(&p.clips[0]) && half.begun.is_some());
        look(&mut half, &q);
        assert_eq!(half.plans, n.plans);
        assert!(half.get(&"whole".into()).is_some());

        // Moved and made longer, so that it shows more: marked.
        let mut longer = q.to_project();
        let i = longer.clips.iter().position(|c| c.id == *"before").unwrap();
        let c = longer.clips[i].as_ref().clone();
        let c = Clip { start: c.start + Time::from_secs(1), duration: Time::from_secs(8), ..c };
        longer.clips.set(i, std::sync::Arc::new(c));
        look(&mut n, &ValidProject::check(longer).unwrap());
        assert!(n.get(&"before".into()).is_some());

        // The media changes half-way through one: it is looked through anew.
        let mut half = Notices::default();
        half.refresh(&p);
        half.room = 3;
        assert!(!half.look(&p.clips[0]) && half.begun.is_some());
        let mut q = p.to_project();
        let found = |m: &mut std::sync::Arc<Media>| std::sync::Arc::make_mut(m).offline = None;
        let outer = std::sync::Arc::make_mut(&mut q.media[0]).nested_project.as_mut().unwrap();
        let inner = std::sync::Arc::make_mut(&mut outer.media[1]).nested_project.as_mut().unwrap();
        inner.media.iter_mut().for_each(found);
        look(&mut half, &ValidProject::check(q).unwrap());
        assert_eq!(half.get(&"whole".into()), None, "the file is found by now");
    }
}
