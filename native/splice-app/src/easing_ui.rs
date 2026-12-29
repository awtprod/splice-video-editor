//! The effect controls' "Keyframe easing" group (`effects-ui.js` `easingMarkup`, `curveEditor`
//! and their handlers): a property with two keys or more, one of its segments (key i to key
//! i + 1), that segment's easing, and its curve: time across, value up, drawn with the engine's
//! own easing ([`curves::segment_progress`]). A custom bezier's handles are dragged on the curve
//! or typed: the outgoing one is key i's `outHandle`, the incoming one key i + 1's `inHandle`
//! (x 0–1, y −2–3), and nothing else is written. A drag is one edit, committed when it ends
//! (the monitor follows it meanwhile); speed keys go through the speed ramp (the length
//! follows them).

use egui::{Pos2, Rect, Sense, Stroke, Ui, vec2};
use splice_model::edit::curves::{self, Point};
use splice_model::schema::Clip;

use crate::app::SpliceApp;
use crate::commands::Command;
use crate::effects::ClipFx;
use crate::number::ByHand as _;
use crate::ramp_ui::{INTERP_NAMES, interp_of, set_interp};
use crate::theme;

/// A handle's range: x (time) 0–1, y (value) −2–3 (`HANDLE_Y`).
pub const HANDLE_X: (f64, f64) = (0.0, 1.0);
pub const HANDLE_Y: (f64, f64) = (-2.0, 3.0);

/// The curve's square, points, and its inset.
const SIZE: f32 = 150.0;
const PAD: f32 = 16.0;

/// A handle being dragged or typed: which, and where it is so far.
#[derive(Clone, Debug, PartialEq)]
pub struct HandleEdit {
    pub clip: splice_model::ClipId,
    pub key: String,
    pub index: usize,
    /// The outgoing handle (key i's), else the incoming one (key i + 1's).
    pub out: bool,
    pub at: [f64; 2],
}

/// A keyframed property's name as the reference shows it (`propertyName`).
pub fn property_name(key: &str) -> String {
    let named = [
        ("opacity", "Opacity"),
        ("x", "Horizontal"),
        ("y", "Vertical"),
        ("scale", "Scale"),
        ("rotation", "Rotation"),
        ("volume", "Audio gain"),
        ("speed", "Speed"),
        ("exposure", "Exposure"),
        ("temperature", "Temperature"),
        ("tint", "Tint"),
        ("brightness", "Brightness"),
        ("contrast", "Contrast"),
        ("saturation", "Saturation"),
    ];
    if let Some((_, n)) = named.iter().find(|(k, _)| *k == key) {
        return (*n).to_string();
    }
    if let Some(rest) = key.strip_prefix("crop.") {
        return format!("Crop {rest}");
    }
    if let Some(rest) = key.strip_prefix("mask.")
        && let Some((n, field)) = rest.split_once('.')
        && let Ok(n) = n.parse::<usize>()
    {
        return format!("Mask {} {field}", n + 1);
    }
    if (splice_model::pin::parse_key(key).is_some()
        || key.starts_with(splice_model::finish::PREFIX)
        || splice_model::grade::is_key(key))
        && let Some(p) = crate::grade::prop_named(key)
    {
        return p.label.to_string();
    }
    key.to_string()
}

/// Rounds a handle coordinate as the reference's drag does (three decimals), within its range.
fn handle_value(v: f64, (low, high): (f64, f64)) -> f64 {
    ((v * 1000.0).round() / 1000.0).clamp(low, high)
}

impl SpliceApp {
    /// The "Keyframe easing" group for `clip` (as shown: with a drag in progress applied).
    pub(crate) fn easing_ui(&mut self, ui: &mut Ui, clip: &Clip) {
        let keyed: Vec<String> = clip
            .keyframes
            .as_ref()
            .map(|k| k.iter().filter(|(_, v)| v.len() > 1).map(|(k, _)| k.clone()).collect())
            .unwrap_or_default();
        Self::fx_group(ui, "Keyframe easing", None, false, |ui| {
            if keyed.is_empty() {
                ui.add(
                    egui::Label::new(
                        egui::RichText::new("Animate a property (its stopwatch button) to shape its curve here.")
                            .color(theme::MUTED),
                    )
                    .wrap(),
                );
                return;
            }
            let key = self.effects.easing_key.clone().filter(|k| keyed.contains(k)).unwrap_or_else(|| keyed[0].clone());
            let Some(list) = clip.keyframes.as_ref().and_then(|k| k.get(&key)) else { return };
            let mut points = curves::ordered(&list.iter().map(Point::of).collect::<Vec<_>>());
            let index = self.effects.easing_index.min(points.len().saturating_sub(2));
            // A handle being dragged or typed shows where it is so far.
            let editing =
                self.effects.handle_edit.clone().filter(|e| e.clip == clip.id && e.key == key && e.index == index);
            if let Some(e) = &editing {
                if e.out {
                    points[index].out_handle = Some(e.at);
                } else {
                    points[index + 1].in_handle = Some(e.at);
                }
            }
            ui.horizontal_wrapped(|ui| {
                let name = |k: &str| crate::secondaries::key_name(clip, k).unwrap_or_else(|| property_name(k));
                egui::ComboBox::from_label("Property").selected_text(name(&key)).show_ui(ui, |ui| {
                    for k in &keyed {
                        if ui.selectable_label(*k == key, name(k)).clicked() {
                            self.effects.easing_key = Some(k.clone());
                            self.effects.easing_index = 0;
                        }
                    }
                });
            });
            ui.horizontal_wrapped(|ui| {
                for i in 0..points.len() - 1 {
                    let label = format!("{:.2}–{:.2}s", points[i].time, points[i + 1].time);
                    if ui.selectable_label(i == index, label).clicked() {
                        self.effects.easing_key = Some(key.clone());
                        self.effects.easing_index = i;
                    }
                }
            });
            let current = interp_of(&points[index]).to_string();
            let name = INTERP_NAMES.iter().find(|(k, _)| *k == current).map_or("Linear", |(_, n)| *n);
            ui.horizontal_wrapped(|ui| {
                egui::ComboBox::from_label("Easing").selected_text(name).show_ui(ui, |ui| {
                    for (k, n) in INTERP_NAMES {
                        if ui.selectable_label(current == k, n).clicked() && current != k {
                            let mut next = points.clone();
                            set_interp(&mut next, index, k);
                            self.commit_keys(clip, &key, next, true);
                        }
                    }
                });
            });
            let editable = current == "bezier";
            self.curve_editor(ui, clip, &key, &points, index, editable);
            if editable {
                self.handle_numbers(ui, clip, &key, &points, index);
            } else {
                ui.label(egui::RichText::new("Choose Custom bezier to drag the handles.").color(theme::MUTED));
            }
        });
    }

    /// The segment's curve, its handles (draggable on a custom bezier).
    fn curve_editor(&mut self, ui: &mut Ui, clip: &Clip, key: &str, points: &[Point], index: usize, editable: bool) {
        let (a, b) = (&points[index], &points[index + 1]);
        let (rect, _) = ui.allocate_exact_size(vec2(SIZE, SIZE), Sense::hover());
        let inner = Rect::from_min_max(rect.min + vec2(PAD, PAD), rect.max - vec2(PAD, PAD));
        let to_screen =
            |u: f64, v: f64| Pos2::new(inner.min.x + u as f32 * inner.width(), inner.max.y - v as f32 * inner.height());
        let painter = ui.painter_at(rect.expand(SIZE));
        painter.rect_filled(rect, 2.0, theme::PANEL2);
        painter.rect_stroke(inner, 0.0, Stroke::new(1.0, theme::LINE), egui::StrokeKind::Inside);
        let curve: Vec<Pos2> =
            (0..=48).map(|i| f64::from(i) / 48.0).map(|u| to_screen(u, curves::segment_progress(a, b, u))).collect();
        painter.add(egui::Shape::line(curve, Stroke::new(1.8, theme::ACCENT)));
        self.effects.easing_square = Some(inner);
        self.effects.easing_handles.clear();
        let (shape, [x1, y1, x2, y2]) = curves::segment_shape(a, b);
        if shape != "bezier" && shape != "linear" {
            return;
        }
        let arm = Stroke::new(1.0, theme::MUTED);
        let (out, inn) = (to_screen(x1, y1), to_screen(x2, y2));
        painter.line_segment([to_screen(0.0, 0.0), out], arm);
        painter.line_segment([to_screen(1.0, 1.0), inn], arm);
        self.effects.easing_handles = vec![(true, out), (false, inn)];
        for (which, at) in [(true, out), (false, inn)] {
            let fill = if editable { theme::ACCENT } else { theme::PANEL };
            painter.circle(at, 6.0, fill, Stroke::new(1.4, theme::TEXT));
            if !editable {
                continue;
            }
            let id = egui::Id::unique(("easing-handle", clip.id.as_str(), key, index, which));
            let r = ui.interact(Rect::from_center_size(at, vec2(16.0, 16.0)), id, Sense::drag());
            let r = r.on_hover_text(if which {
                "Outgoing handle: drag to shape the curve"
            } else {
                "Incoming handle: drag to shape the curve"
            });
            if r.dragged()
                && let Some(p) = ui.ctx().pointer_latest_pos()
            {
                let u = handle_value(f64::from((p.x - inner.min.x) / inner.width()), HANDLE_X);
                let v = handle_value(f64::from((inner.max.y - p.y) / inner.height()), HANDLE_Y);
                self.effects.handle_edit =
                    Some(HandleEdit { clip: clip.id.clone(), key: key.to_string(), index, out: which, at: [u, v] });
                let mut next = points.to_vec();
                if which {
                    next[index].out_handle = Some([u, v]);
                } else {
                    next[index + 1].in_handle = Some([u, v]);
                }
                self.commit_keys(clip, key, next, false);
            }
            if r.drag_stopped()
                && let Some(e) = self.effects.handle_edit.take()
            {
                let mut next = points.to_vec();
                if e.out {
                    next[index].out_handle = Some(e.at);
                } else {
                    next[index + 1].in_handle = Some(e.at);
                }
                self.commit_keys(clip, key, next, true);
            }
        }
    }

    /// The handles as numbers (Out x, Out y, In x, In y), committed when let go.
    fn handle_numbers(&mut self, ui: &mut Ui, clip: &Clip, key: &str, points: &[Point], index: usize) {
        let (_, [x1, y1, x2, y2]) = curves::segment_shape(&points[index], &points[index + 1]);
        ui.horizontal_wrapped(|ui| {
            for (out, axis, value, label) in
                [(true, 0, x1, "Out x"), (true, 1, y1, "Out y"), (false, 0, x2, "In x"), (false, 1, y2, "In y")]
            {
                let range = if axis == 0 { HANDLE_X } else { HANDLE_Y };
                let typed = self.effects.handle_edit.as_ref();
                let typed = typed.filter(|e| e.clip == clip.id && e.key == key && e.index == index && e.out == out);
                let mut v = typed.map_or(value, |e| e.at[axis]);
                ui.label(label);
                let r = ui.add(
                    egui::DragValue::new(&mut v).range(range.0..=range.1).speed(0.01).max_decimals(3).by_hand(ui, ""),
                );
                if r.changed() {
                    let mut at = if out { [x1, y1] } else { [x2, y2] };
                    // Typed: clamped only (the reference keeps 0.1234); a drag rounds.
                    at[axis] = v.clamp(range.0, range.1);
                    self.effects.handle_edit =
                        Some(HandleEdit { clip: clip.id.clone(), key: key.to_string(), index, out, at });
                }
                if (r.drag_stopped() || r.lost_focus() || (r.changed() && !r.dragged() && !r.has_focus()))
                    && let Some(e) = self.effects.handle_edit.take()
                {
                    let mut next = points.to_vec();
                    if e.out {
                        next[index].out_handle = Some(e.at);
                    } else {
                        next[index + 1].in_handle = Some(e.at);
                    }
                    self.commit_keys(clip, key, next, true);
                }
            }
        });
    }

    /// Writes property `key`'s keys (`done`: one edit; else shown on the monitor only). Speed keys
    /// go through the speed ramp, when done.
    fn commit_keys(&mut self, clip: &Clip, key: &str, points: Vec<Point>, done: bool) {
        if key == "speed" {
            if done {
                self.pending.push(Command::SetRamp(clip.id.clone(), Some(points)));
            }
            return;
        }
        let rate = self.doc.project().frame_rate;
        let base = self.doc.project().clip(&clip.id).cloned().map_or_else(|| clip.clone(), |c| (*c).clone());
        let mut fx = ClipFx::of(&base);
        // Every key keeps its exact time: only easing fields change.
        let old = base.keyframes.as_ref().and_then(|k| k.get(key)).cloned().unwrap_or_default();
        let keys = curves::keys_keeping_times(&points, &old, rate);
        fx.keyframes.get_or_insert_with(Default::default).insert(key.to_string(), keys);
        self.fx_change(&clip.id, fx, done);
    }
}
