//! The effect controls' "Speed ramp" group (`effects-ui.js` `speedMarkup`, `speedCurve` and its
//! handlers): presets, the speed over the clip, a row per speed key (go to it, its speed, its
//! easing, delete it), a key at the playhead, removing the ramp, and the ramp's sound. Every
//! change goes through [`splice_model::edit::ramp::set_speed_ramp`]: the clip keeps its source
//! In and Out and its length follows the curve, on its whole link group.

use egui::{Color32, Pos2, Sense, Stroke, Ui, vec2};
use splice_model::Time;
use splice_model::edit::curves::{self, Point};
use splice_model::edit::ramp;
use splice_model::schema::{Clip, ClipKind};

use crate::app::SpliceApp;
use crate::commands::Command;
use crate::number::ByHand as _;
use crate::theme;

/// Easings a speed key may have, with the reference's names (`INTERP_NAMES`).
pub const INTERP_NAMES: [(&str, &str); 6] = [
    ("linear", "Linear"),
    ("hold", "Hold"),
    ("easeIn", "Ease in"),
    ("easeOut", "Ease out"),
    ("easeInOut", "Ease in and out"),
    ("bezier", "Custom bezier"),
];

/// A key's easing as the reference names it (no `interp`: linear, or the old smooth `ease`).
pub fn interp_of(p: &Point) -> &str {
    p.interp.as_deref().unwrap_or(if p.ease == Some(true) { "easeInOut" } else { "linear" })
}

/// A speed key's value being dragged or typed (committed when let go).
#[derive(Clone, Debug, PartialEq)]
pub struct KnotEdit {
    pub clip: splice_model::ClipId,
    pub index: usize,
    pub value: f64,
}

impl SpliceApp {
    /// The "Speed ramp" group for `clip` (nothing for titles, stills, generators and Premiere
    /// speed curves).
    pub(crate) fn speed_ramp_ui(&mut self, ui: &mut Ui, clip: &Clip) {
        let project = self.doc.project().clone();
        let media = project.media_of(clip).cloned();
        let generated = media.as_ref().is_some_and(|m| m.still == Some(true) || m.native_generator.is_some());
        if clip.kind == ClipKind::Title || generated || clip.native_time_remap.is_some() {
            return;
        }
        let points = curves::ramp_points(clip);
        let badge = points.as_ref().map(|_| "on".to_string());
        let open = Self::fx_group(ui, "Speed ramp", badge, true, |ui| {
            if media.as_ref().is_some_and(|m| m.multicam.is_some()) {
                ui.add(
                    egui::Label::new(
                        egui::RichText::new("Flatten the multicam clip to ramp its speed.").color(theme::MUTED),
                    )
                    .wrap(),
                );
                return;
            }
            let fps = project.frame_rate.as_f64();
            let duration = clip.duration.as_secs_f64();
            let local = self.clip_local(clip).as_secs_f64();
            let reversed = clip.reverse == Some(true);
            ui.horizontal_wrapped(|ui| {
                for (id, name, _) in ramp::PRESETS {
                    if ui.add_enabled(!reversed, egui::Button::new(name)).clicked() {
                        let span = curves::source_delta(clip, Time::ZERO, clip.duration).as_secs_f64();
                        match ramp::preset_ramp(id, span) {
                            Ok(keys) => self.pending.push(Command::SetRamp(clip.id.clone(), Some(keys))),
                            Err(e) => self.notify_error(e.message),
                        }
                    }
                }
            });
            if reversed {
                ui.add(
                    egui::Label::new(
                        egui::RichText::new("Speed ramps play forward. Turn off Reverse to ramp this clip.")
                            .color(theme::MUTED),
                    )
                    .wrap(),
                );
                return;
            }
            match &points {
                Some(keys) => {
                    self.speed_graph(ui, keys, duration, local);
                    self.knot_rows(ui, clip, keys, fps);
                    ui.horizontal_wrapped(|ui| {
                        if ui.button("Add speed key at playhead").clicked() {
                            if self.playhead_over(clip) {
                                self.add_speed_key(clip, Some(keys), local, fps);
                            } else {
                                self.notify_error(crate::grade::KEY_OFF_CLIP);
                            }
                        }
                        if ui.button("Remove ramp").clicked() {
                            self.pending.push(Command::SetRamp(clip.id.clone(), None));
                        }
                    });
                    let now = (curves::curve_value(keys, local, 100.0).max(0.0)).round();
                    let plays = curves::ramp_source(keys, duration);
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(format!(
                                "Speed now: {now}% · plays {plays:.2} s of source in {duration:.2} s."
                            ))
                            .color(theme::MUTED),
                        )
                        .wrap(),
                    );
                }
                None => {
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(
                                "Choose a preset, or add a speed key at the playhead to start a ramp. The clip keeps its source In and Out.",
                            )
                            .color(theme::MUTED),
                        )
                        .wrap(),
                    );
                    if ui.button("Add speed key at playhead").clicked() {
                        self.add_speed_key(clip, None, local, fps);
                    }
                }
            }
            // The ramp's sound (on the link group: the linked sound clip is the one that plays).
            let current = clip.effects.as_ref().and_then(|e| e.speed_audio.clone()).unwrap_or_else(|| "pitch".into());
            let name = ramp::SPEED_AUDIO.iter().find(|(k, _)| *k == current).map_or("Keep pitch", |(_, n)| *n);
            ui.horizontal_wrapped(|ui| {
                egui::ComboBox::from_label("Ramp sound").selected_text(name).show_ui(ui, |ui| {
                    for (key, label) in ramp::SPEED_AUDIO {
                        if ui.selectable_label(current == key, label).clicked() && current != key {
                            self.pending.push(Command::SetSpeedAudio(clip.id.clone(), key.to_string()));
                        }
                    }
                });
            });
        });
        let _ = open;
    }

    /// The speed over the clip (`speedCurve`): read-only, the 100 % line dashed, the keys as
    /// dots, the playhead as a line.
    fn speed_graph(&self, ui: &mut Ui, keys: &[Point], duration: f64, local: f64) {
        let width = ui.available_width().clamp(120.0, 320.0);
        let (rect, _) = ui.allocate_exact_size(vec2(width, 64.0), Sense::hover());
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 2.0, theme::PANEL2);
        let top = keys.iter().map(|p| p.value).fold(100.0, f64::max) * 1.1;
        let span = duration.max(keys.last().map_or(0.0, |p| p.time)).max(1e-6);
        let at = |t: f64, v: f64| {
            Pos2::new(rect.min.x + (t / span) as f32 * rect.width(), rect.max.y - (v / top) as f32 * rect.height())
        };
        let unity = at(0.0, 100.0).y;
        painter.extend(egui::Shape::dashed_line(
            &[Pos2::new(rect.min.x, unity), Pos2::new(rect.max.x, unity)],
            Stroke::new(1.0, theme::MUTED),
            4.0,
            3.0,
        ));
        let line: Vec<Pos2> = (0..=96)
            .map(|i| {
                let t = span * f64::from(i) / 96.0;
                at(t, curves::curve_value(keys, t, 100.0))
            })
            .collect();
        painter.add(egui::Shape::line(line, Stroke::new(1.6, theme::ACCENT)));
        for p in keys {
            painter.circle_filled(at(p.time, p.value), 3.5, Color32::from_rgb(0xe8, 0xc5, 0x4a));
        }
        let x = at(local.clamp(0.0, span), 0.0).x;
        painter.line_segment([Pos2::new(x, rect.min.y), Pos2::new(x, rect.max.y)], Stroke::new(1.0, theme::TEXT));
    }

    /// A row per speed key: its time (goes there), its speed, its easing, delete.
    fn knot_rows(&mut self, ui: &mut Ui, clip: &Clip, keys: &[Point], fps: f64) {
        for (i, p) in keys.iter().enumerate() {
            ui.horizontal_wrapped(|ui| {
                if ui.button(format!("{:.2}s", p.time)).on_hover_text("Go to this speed keyframe").clicked()
                    && let Some(t) = Time::from_secs_f64(p.time)
                {
                    self.pending.push(Command::Seek(clip.start + t));
                }
                let editing =
                    self.effects.knot_edit.as_ref().filter(|e| e.clip == clip.id && e.index == i).map(|e| e.value);
                let mut v = editing.unwrap_or(p.value);
                let r = ui.add(
                    egui::DragValue::new(&mut v)
                        .range(ramp::SPEED_KEY_RANGE.0..=ramp::SPEED_KEY_RANGE.1)
                        .speed(1.0)
                        .max_decimals(2)
                        .by_hand(ui, " %"),
                );
                let r = r.on_hover_text(format!("Speed at {:.2} seconds", p.time));
                if r.changed() {
                    self.effects.knot_edit = Some(KnotEdit { clip: clip.id.clone(), index: i, value: v });
                }
                // Committed when the drag ends or the typing does (one edit).
                if (r.drag_stopped() || r.lost_focus() || (r.changed() && !r.dragged() && !r.has_focus()))
                    && let Some(e) = self.effects.knot_edit.take()
                    && (e.value - p.value).abs() > 1e-9
                {
                    let mut next = keys.to_vec();
                    next[e.index].value = (e.value * 100.0).round() / 100.0;
                    self.pending.push(Command::SetRamp(clip.id.clone(), Some(next)));
                }
                let current = interp_of(p).to_string();
                let label = INTERP_NAMES.iter().find(|(k, _)| *k == current).map_or("Linear", |(_, n)| *n);
                egui::ComboBox::from_id_salt(("knot-interp", clip.id.as_str(), i))
                    .selected_text(label)
                    .width(110.0)
                    .show_ui(ui, |ui| {
                        for (key, name) in INTERP_NAMES {
                            if ui.selectable_label(current == key, name).clicked() && current != key {
                                let mut next = keys.to_vec();
                                set_interp(&mut next, i, key);
                                self.pending.push(Command::SetRamp(clip.id.clone(), Some(next)));
                            }
                        }
                    });
                if ui
                    .add_enabled(keys.len() >= 3, egui::Button::new("Delete"))
                    .on_hover_text(format!("Delete the speed keyframe at {:.2} seconds", p.time))
                    .clicked()
                {
                    let mut next = keys.to_vec();
                    next.remove(i);
                    self.pending.push(Command::SetRamp(clip.id.clone(), Some(next)));
                }
            });
        }
        let _ = fps;
    }

    /// A speed key at the playhead (`data-fx-knot-add`): on the frame, at the speed playing
    /// there; a clip without a ramp gets keys at its start, the playhead and its end.
    fn add_speed_key(&mut self, clip: &Clip, keys: Option<&[Point]>, local: f64, fps: f64) {
        let t = (local * fps).round() / fps;
        let duration = clip.duration.as_secs_f64();
        let half = 0.5 / fps;
        let next = match keys {
            Some(keys) => {
                let speed = (curves::curve_value(keys, t, 100.0).max(0.0)).round();
                let mut v: Vec<Point> = keys.iter().filter(|p| (p.time - t).abs() >= half).cloned().collect();
                v.push(ramp::point(t, speed, None));
                v.sort_by(|a, b| a.time.total_cmp(&b.time));
                v
            }
            None => {
                let speed = (clip.speed() * 100.0).round();
                let mut v = vec![ramp::point(0.0, speed, None)];
                if t > half && t < duration - half {
                    v.push(ramp::point(t, speed, None));
                }
                v.push(ramp::point(duration, speed, None));
                v
            }
        };
        self.pending.push(Command::SetRamp(clip.id.clone(), Some(next)));
    }
}

/// Key `i`'s easing (to the next key) set to `key`: a custom bezier starts from the ease in and
/// out curve (`effects-ui.js`: `outHandle ||= [.42, 0]`, the next key's `inHandle ||= [.58, 1]`).
pub fn set_interp(keys: &mut [Point], i: usize, key: &str) {
    keys[i].ease = None;
    keys[i].interp = Some(key.to_string());
    if key == "bezier" {
        keys[i].out_handle.get_or_insert([0.42, 0.0]);
        if let Some(b) = keys.get_mut(i + 1) {
            b.in_handle.get_or_insert([0.58, 1.0]);
        }
    }
}
