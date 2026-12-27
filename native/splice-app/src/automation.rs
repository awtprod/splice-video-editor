//! Track automation (`audio-automation.js`): a sound track's volume or pan over time, drawn over
//! its lane when shown. Pressing the curve adds a point, which can be dragged at once; a point is
//! dragged in time and value, removed with Delete, and typed exactly or eased in the inspector.
//! While a track has points they stand in for its fader or pan.
//!
//! The points are the project's (`trackMix[n].keyframes`), played by `splice-audio`; the curve
//! is drawn from the mix's own reading of them ([`splice_audio::plan::automation`]).

use std::collections::BTreeMap;

use egui::{Color32, FontId, Pos2, Rect, RichText, Sense, Shape, Stroke, Ui, pos2, vec2};
use splice_model::edit::curves;
use splice_model::schema::{AutomationPoint, Project, TrackRef};
use splice_model::{Time, ValidProject};

use crate::app::{SpliceApp, Tool};
use crate::commands::Command;
use crate::mixer::{gain_db, percent_db};
use crate::theme;
use crate::timeline::{Drag, HEADER_W, RULER_H};

/// Which curve of a track.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Curve {
    Volume,
    Pan,
}

impl Curve {
    pub fn is_pan(self) -> bool {
        self == Curve::Pan
    }
    fn name(self) -> &'static str {
        if self.is_pan() { "Pan" } else { "Volume" }
    }
    fn range(self) -> (f64, f64) {
        if self.is_pan() { (-100.0, 100.0) } else { (0.0, 200.0) }
    }
    /// A value in words.
    fn text(self, v: f64) -> String {
        match self {
            Curve::Volume => format!("{v:.0} % ({})", gain_db(v)),
            Curve::Pan if v.abs() < 0.5 => "centre".into(),
            Curve::Pan => format!("{:.0} {}", v.abs(), if v < 0.0 { "left" } else { "right" }),
        }
    }
    /// The points of sound track `track`.
    pub fn points(self, p: &Project, track: u16) -> &[AutomationPoint] {
        let keys = p.track_mix.as_ref().and_then(|m| m.get(&format!("-{track}"))).and_then(|m| m.keyframes.as_ref());
        keys.and_then(|k| if self.is_pan() { k.pan.as_deref() } else { k.volume.as_deref() }).unwrap_or_default()
    }
    /// The track's fader or pan, which holds while there are no points.
    fn fixed(self, p: &Project, track: u16) -> f64 {
        let mix = p.track_mix.as_ref().and_then(|m| m.get(&format!("-{track}")));
        if self.is_pan() { mix.and_then(|m| m.pan).unwrap_or(0.0) } else { mix.and_then(|m| m.gain).unwrap_or(100.0) }
    }
}

/// The panel's state.
#[derive(Default)]
pub struct State {
    /// The curve shown on each sound track.
    pub shown: BTreeMap<u16, Curve>,
    /// The selected point: its track, curve and time.
    pub selected: Option<(u16, Curve, Time)>,
}

/// A point being dragged.
#[derive(Clone, Debug)]
pub struct PointDrag {
    pub track: u16,
    pub curve: Curve,
    /// Where it was; `None` for one just added.
    from: Option<Time>,
    /// Between its neighbours.
    low: Time,
    high: Time,
    point: AutomationPoint,
    grabbed: f32,
    value: f64,
    moved: bool,
}

/// The value of `points` at `t`, by the mix's interpolation; `fixed` without points.
fn value_at(points: &[AutomationPoint], curve: Curve, t: Time, fixed: f64) -> f64 {
    let (low, high) = curve.range();
    let Ok(keys) = splice_audio::plan::automation(Some(points), curve.name(), low, high) else { return fixed };
    curves::curve_value(&keys, t.as_secs_f64(), fixed)
}

/// Switch `i` between the curves, at the left edge of a lane at `top`.
fn tag(i: usize, top: f32) -> Rect {
    Rect::from_min_size(pos2(HEADER_W + 4.0 + 48.0 * i as f32, top + 3.0), vec2(46.0, 15.0))
}

/// The y of a value in a lane at `top`, `h` tall.
fn y_of(curve: Curve, v: f64, top: f32, h: f32) -> f32 {
    let (low, high) = curve.range();
    top + 5.0 + (h - 10.0) * (1.0 - ((v - low) / (high - low)) as f32)
}

fn value_of(curve: Curve, y: f32, top: f32, h: f32) -> f64 {
    let (low, high) = curve.range();
    (low + (1.0 - f64::from((y - top - 5.0) / (h - 10.0))) * (high - low)).clamp(low, high).round()
}

impl SpliceApp {
    /// Shows a sound track's volume or pan curve on its lane, or (`None`) hides it.
    pub fn show_automation(&mut self, track: u16, curve: Option<Curve>) {
        self.automation.selected = None;
        match curve {
            Some(c) => {
                self.automation.shown.insert(track, c);
            }
            None => {
                self.automation.shown.remove(&track);
            }
        }
    }

    /// The selected point, while it is there.
    pub(crate) fn automation_point(&self) -> Option<(u16, Curve, Time)> {
        let (track, curve, t) = self.automation.selected?;
        let points = curve.points(self.doc.project(), track);
        points.iter().any(|k| k.time == t).then_some((track, curve, t))
    }

    /// Removes the selected point (one edit).
    pub(crate) fn delete_automation(&mut self) -> Result<(), String> {
        let Some((track, curve, t)) = self.automation_point() else { return Ok(()) };
        let points = curve.points(self.doc.project(), track).iter().filter(|k| k.time != t).cloned().collect();
        self.run(Command::SetAutomation(track, curve, points))
    }

    /// The shown curve under panel position `l`: (track, curve, its lane's top and height).
    fn curve_at(&self, l: egui::Vec2, rows: &[TrackRef], tops: &[f32]) -> Option<(u16, Curve, f32, f32)> {
        if self.tool != Tool::Select || l.x < HEADER_W || l.y < RULER_H {
            return None;
        }
        let (lane, top) = rows.iter().zip(tops).find(|(r, t)| l.y >= **t && l.y < **t + self.timeline.height(**r))?;
        let curve = *self.automation.shown.get(&lane.index()).filter(|_| lane.is_audio())?;
        // (The switch between the curves is not the curve.)
        if (0..2).any(|i| tag(i, *top).contains(l.to_pos2())) {
            return None;
        }
        Some((lane.index(), curve, *top, self.timeline.height(*lane)))
    }

    fn point_near(&self, l: egui::Vec2, p: &Project, at: (u16, Curve, f32, f32)) -> Option<AutomationPoint> {
        let (track, curve, top, h) = at;
        let far =
            |k: &AutomationPoint| pos2(self.timeline.x_of(k.time), y_of(curve, k.value, top, h)).distance(l.to_pos2());
        let near = curve.points(p, track).iter().min_by(|a, b| far(a).total_cmp(&far(b)))?;
        (far(near) <= 7.0).then(|| near.clone())
    }

    /// The panel position of a time and value on a shown curve (tests drive the pointer with it).
    pub fn automation_pos(&self, track: u16, t: Time, value: f64) -> Option<Pos2> {
        let curve = *self.automation.shown.get(&track)?;
        let rows = crate::timeline::rows(self.doc.project());
        let r = rows.iter().position(|l| l.is_audio() && l.index() == track)?;
        let top = self.timeline.row_tops(&rows)[r];
        let y = y_of(curve, value, top, self.timeline.height(rows[r]));
        Some(self.timeline.rect.min + vec2(self.timeline.x_of(t), y))
    }

    /// A press on the timeline: takes it on a lane whose automation is shown.
    pub(crate) fn automation_press(
        &mut self,
        l: egui::Vec2,
        project: &ValidProject,
        rows: &[TrackRef],
        tops: &[f32],
    ) -> bool {
        let Some(at) = self.curve_at(l, rows, tops) else { return false };
        let (track, curve, ..) = at;
        let rate = project.frame_rate;
        let points = curve.points(project, track);
        let near = self.point_near(l, project, at);
        let point = near.clone().unwrap_or_else(|| {
            let time = rate.snap(self.timeline.time_at(l.x));
            // On the curve, so that adding a point alone changes nothing that is heard.
            let value = value_at(points, curve, time, curve.fixed(project, track)).round();
            AutomationPoint { time, value, ease: None, duck: None, extra: Default::default() }
        });
        if near.is_none() && points.iter().any(|k| k.time == point.time) {
            return true;
        }
        let i = points.partition_point(|k| k.time < point.time);
        let after = points.get(i + usize::from(near.is_some()));
        self.select(Vec::new(), crate::commands::SelectMode::Replace);
        self.automation.selected = near.as_ref().map(|k| (track, curve, k.time));
        self.timeline.drag = Some(Drag::Automation(PointDrag {
            track,
            curve,
            from: near.is_some().then_some(point.time),
            low: i.checked_sub(1).map_or(Time::ZERO, |i| points[i].time + rate.frame()),
            high: after.map_or(Time::MAX, |k| k.time - rate.frame()),
            value: point.value,
            point,
            grabbed: l.y,
            moved: false,
        }));
        true
    }

    /// The pointer moved with a point held.
    pub(crate) fn automation_drag(&mut self, l: egui::Vec2, project: &Project, rows: &[TrackRef]) {
        let tops = self.timeline.row_tops(rows);
        let Some(Drag::Automation(mut d)) = self.timeline.drag.clone() else { return };
        let Some(r) = rows.iter().position(|r| r.is_audio() && r.index() == d.track) else { return };
        let was = (d.point.time, d.point.value);
        let t = self.snap_time(self.timeline.time_at(l.x), project, &[]);
        d.point.time = t.clamp_to(d.low, d.high.max(d.low));
        if (l.y - d.grabbed).abs() > 2.0 {
            d.point.value = value_of(d.curve, l.y, tops[r], self.timeline.height(rows[r]));
        } else {
            d.point.value = d.value;
        }
        d.moved |= was != (d.point.time, d.point.value);
        if d.moved || d.from.is_none() {
            let points = with_point(d.curve.points(project, d.track), d.from, &d.point);
            self.hear(&Command::SetAutomation(d.track, d.curve, points));
        }
        self.timeline.drag = Some(Drag::Automation(d));
    }

    /// A held point let go: one edit when it was added or moved.
    pub(crate) fn automation_release(&mut self, d: PointDrag, project: &Project) {
        self.automation.selected = Some((d.track, d.curve, d.point.time));
        if d.from.is_some() && !d.moved {
            return;
        }
        let points = with_point(d.curve.points(project, d.track), d.from, &d.point);
        self.pending.push(Command::SetAutomation(d.track, d.curve, points));
    }

    /// Draws the shown curves over their lanes.
    pub(crate) fn draw_automation(
        &mut self,
        ui: &mut Ui,
        painter: &egui::Painter,
        project: &ValidProject,
        rows: &[TrackRef],
        tops: &[f32],
        pointer: Option<egui::Vec2>,
    ) {
        let o = self.timeline.rect.min.to_vec2();
        let view = painter.clip_rect();
        for (lane, top) in rows.iter().zip(tops).filter(|(l, _)| l.is_audio()) {
            let n = lane.index();
            let Some(curve) = self.automation.shown.get(&n).copied() else { continue };
            let h = self.timeline.height(*lane);
            let row = Rect::from_min_max(pos2(view.min.x, top + o.y), pos2(view.max.x, top + h + o.y));
            if !row.intersects(view) {
                continue;
            }
            let held = match &self.timeline.drag {
                Some(Drag::Automation(d)) if d.track == n => Some(d),
                _ => None,
            };
            let mut points = curve.points(project, n).to_vec();
            if let Some(d) = held {
                points = with_point(&points, d.from, &d.point);
                points.sort_by_key(|k| k.time);
            }
            let fixed = curve.fixed(project, n);
            painter.rect_filled(row, 0.0, Color32::from_black_alpha(90));
            let y = |v| y_of(curve, v, *top, h) + o.y;
            let rest = y(if curve.is_pan() { 0.0 } else { 100.0 });
            painter.line_segment([pos2(row.min.x, rest), pos2(row.max.x, rest)], Stroke::new(1.0, theme::LINE));
            let (low, high) = curve.range();
            let keys = splice_audio::plan::automation(Some(&points), curve.name(), low, high).unwrap_or_default();
            // The ends of each segment, and eased ones every few pixels.
            let x = |s: f64| HEADER_W + ((s - self.timeline.left) * self.timeline.pps) as f32 + o.x;
            let mut line = vec![pos2(row.min.x, y(keys.first().map_or(fixed, |k| k.value)))];
            for w in keys.windows(2) {
                let (x0, x1) = (x(w[0].time), x(w[1].time));
                line.push(pos2(x0, y(w[0].value)));
                let (from, to) = (x0.max(row.min.x), x1.min(row.max.x));
                let mut at = from;
                while at < to {
                    let u = f64::from((at - x0) / (x1 - x0));
                    let v = w[0].value + (w[1].value - w[0].value) * curves::segment_progress(&w[0], &w[1], u);
                    line.push(pos2(at, y(v)));
                    at += 4.0;
                }
            }
            if let Some(k) = keys.last() {
                line.push(pos2(x(k.time), y(k.value)));
            }
            line.push(pos2(row.max.x, line.last().expect("started").y));
            painter.add(Shape::line(line, Stroke::new(1.8, theme::ACCENT)));
            for k in &points {
                let at = pos2(x(k.time.as_secs_f64()), y(k.value));
                if at.x < row.min.x - 6.0 || at.x > row.max.x + 6.0 {
                    continue;
                }
                let lit = self.automation.selected == Some((n, curve, k.time))
                    || held.is_some_and(|d| d.point.time == k.time);
                let fill = if lit { theme::ACCENT } else { theme::BG };
                painter.circle(at, 4.5, fill, Stroke::new(1.8, theme::ACCENT));
            }
            if let Some(d) = held {
                let at = pos2(x(d.point.time.as_secs_f64()) + 10.0, y(d.point.value));
                let text = curve.text(d.point.value);
                let g = painter.layout_no_wrap(text, FontId::proportional(11.0), theme::TEXT);
                let tag = Rect::from_min_size(at - vec2(0.0, g.size().y / 2.0 + 2.0), g.size() + vec2(8.0, 4.0));
                painter.rect_filled(tag, 3.0, theme::BG);
                painter.galley(tag.min + vec2(4.0, 2.0), g, theme::TEXT);
            }
            // Which curve: the switch at the lane's left edge.
            for (i, c) in [Curve::Volume, Curve::Pan].into_iter().enumerate() {
                let tag = tag(i, *top).translate(o);
                let r = ui.interact(tag.intersect(view), egui::Id::unique(("automation", n, c.name())), Sense::click());
                let label = format!("A{n} {} automation", c.name().to_lowercase());
                r.widget_info(|| egui::WidgetInfo::selected(egui::Role::RadioButton, true, c == curve, &label));
                painter.rect_filled(tag, 2.0, if c == curve { theme::ACCENT_DARK } else { theme::PANEL });
                let colour = if c == curve { theme::ACCENT } else { theme::MUTED };
                let font = FontId::proportional(10.0);
                painter.text(tag.center(), egui::Align2::CENTER_CENTER, c.name(), font, colour);
                if r.on_hover_text(label).clicked() {
                    self.pending.push(Command::ShowAutomation(n, Some(c)));
                }
            }
        }
        if let Some(l) = pointer.filter(|l| view.contains((*l + o).to_pos2()) && self.timeline.drag.is_none())
            && let Some(at) = self.curve_at(l, rows, tops)
        {
            let near = self.point_near(l, project, at).is_some();
            ui.ctx().set_cursor_icon(if near { egui::CursorIcon::Grab } else { egui::CursorIcon::Copy });
        }
    }

    /// The inspector for the selected point; false when none is selected.
    pub(crate) fn automation_ui(&mut self, ui: &mut Ui) -> bool {
        let p = self.doc.project().clone();
        let Some((track, curve, t)) = self.automation_point() else { return false };
        let points = curve.points(&p, track);
        let Some(i) = points.iter().position(|k| k.time == t) else { return false };
        let point = &points[i];
        let mut changed: Option<AutomationPoint> = None;
        ui.heading(format!("A{track} {} automation", curve.name().to_lowercase()));
        let at = format!("Point {} of {}, at {}", i + 1, points.len(), p.timecode().label(t));
        ui.label(RichText::new(at).color(theme::MUTED));
        ui.add_space(6.0);
        egui::Grid::new("automation-point").num_columns(2).spacing([10.0, 6.0]).show(ui, |ui| {
            let l = ui.label(curve.name());
            let id = ui.scope_id().with(("automation", track, curve.name(), t.as_ratio()));
            let f = crate::sound_fx::field(ui, id, point.value, |v| {
                if curve.is_pan() { v.range(-100.0..=100.0).speed(0.5).max_decimals(0) } else { percent_db(v) }
            });
            f.response.labelled_by(l.id);
            if let Some(value) = f.held {
                let mut to = points.to_vec();
                to[i].value = value;
                self.hear(&Command::SetAutomation(track, curve, to));
            }
            if let Some(value) = f.set {
                changed = Some(AutomationPoint { value, ..point.clone() });
            }
            ui.end_row();
            let l = ui.label("Eased");
            let mut ease = point.ease == Some(true);
            let last = i + 1 == points.len();
            let r = ui.add_enabled(!last, egui::Checkbox::new(&mut ease, "")).labelled_by(l.id);
            if r.on_hover_text("Starts and stops gently on the way to the next point").changed() {
                changed = Some(AutomationPoint { ease: ease.then_some(true), ..point.clone() });
            }
            ui.end_row();
        });
        let what = if curve.is_pan() { "pan" } else { "fader" };
        let note = format!("While the track has points they stand in for its {what}.");
        ui.add(egui::Label::new(RichText::new(note).color(theme::MUTED)).wrap());
        ui.horizontal(|ui| {
            if ui.button("Remove point").on_hover_text("Delete").clicked() {
                self.pending.push(Command::Action(crate::keymap::Action::Delete));
            }
            if ui.button("Remove all points").clicked() {
                self.pending.push(Command::SetAutomation(track, curve, Vec::new()));
            }
        });
        if let Some(k) = changed {
            self.pending.push(Command::SetAutomation(track, curve, with_point(points, Some(t), &k)));
        }
        true
    }
}

/// `points` with the one at `from` replaced by `point`, or (`None`) with `point` added.
fn with_point(points: &[AutomationPoint], from: Option<Time>, point: &AutomationPoint) -> Vec<AutomationPoint> {
    let mut out: Vec<AutomationPoint> = points.iter().filter(|k| Some(k.time) != from).cloned().collect();
    out.push(point.clone());
    out
}
