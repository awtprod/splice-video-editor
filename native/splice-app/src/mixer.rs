//! The mixer panel: a strip per sound track (fader, pan, mute, solo, its meter) and the master's
//! meters. A fader or pan drag is heard at once as a realtime trim on the track (no new mix is
//! built while dragging) and becomes one edit on release; mute and solo are edits.
//!
//! The project has no master level of its own (its master section is the EQ and compressor of
//! the export's mix), so the master strip meters what the device plays.

use egui::{Align, Color32, Layout, Rect, RichText, Sense, Stroke, Ui, pos2, vec2};
use splice_model::edit::project_ops::{MixPatch, track_count};
use splice_model::schema::TrackKind;

use crate::app::SpliceApp;
use crate::commands::Command;
use crate::theme;

/// Gain in percent as decibels.
pub fn gain_db(percent: f64) -> String {
    if percent <= 0.0 { "-inf dB".into() } else { format!("{:+.1} dB", 20.0 * (percent / 100.0).log10()) }
}

/// A level as a meter fraction: -60 dB to 0 dB.
fn meter_fraction(level: f32) -> f32 {
    if level <= 0.0 { 0.0 } else { ((20.0 * level.log10() + 60.0) / 60.0).clamp(0.0, 1.0) }
}

fn meter(p: &egui::Painter, r: Rect, level: f32) {
    p.rect_filled(r, 1.0, Color32::from_gray(18));
    let f = meter_fraction(level);
    let top = r.max.y - r.height() * f;
    let colour = if level >= 1.0 {
        Color32::from_rgb(230, 70, 60)
    } else if level > 0.5 {
        Color32::from_rgb(230, 200, 60)
    } else {
        Color32::from_rgb(90, 200, 110)
    };
    p.rect_filled(Rect::from_min_max(pos2(r.min.x, top), r.max), 1.0, colour);
    // -6, -12, -24 dB ticks.
    for db in [-6.0f32, -12.0, -24.0, -48.0] {
        let y = r.max.y - r.height() * ((db + 60.0) / 60.0);
        p.line_segment([pos2(r.min.x, y), pos2(r.max.x, y)], Stroke::new(1.0, Color32::from_black_alpha(140)));
    }
}

impl SpliceApp {
    /// The mixer panel.
    pub fn mixer_ui(&mut self, ui: &mut Ui) {
        let p = self.doc.project().clone();
        let n = track_count(&p, TrackKind::Audio) as u16;
        let height = ui.available_height().clamp(180.0, 420.0);
        ui.horizontal_top(|ui| {
            for t in 1..=n {
                let mix = p.track_mix.as_ref().and_then(|m| m.get(&format!("-{t}"))).cloned().unwrap_or_default();
                let preview = self.mix_preview.as_ref().filter(|(k, _)| *k == t).map(|(_, patch)| *patch);
                let mut gain = preview.and_then(|x| x.gain).unwrap_or(mix.gain.unwrap_or(100.0));
                let mut pan = preview.and_then(|x| x.pan).unwrap_or(mix.pan.unwrap_or(0.0));
                let level = self.levels.tracks.get(&-i32::from(t)).copied().unwrap_or(0.0);
                let automated =
                    mix.keyframes.as_ref().is_some_and(|k| k.volume.as_ref().is_some_and(|v| !v.is_empty()));
                ui.allocate_ui_with_layout(vec2(78.0, height), Layout::top_down(Align::Center), |ui| {
                    ui.set_width(78.0);
                    ui.label(RichText::new(format!("A{t}")).strong());
                    // Pan.
                    let pr = ui
                        .add(
                            egui::DragValue::new(&mut pan)
                                .range(-100.0..=100.0)
                                .speed(0.5)
                                .max_decimals(0)
                                .custom_formatter(|v, _| match v {
                                    v if v < -0.5 => format!("L{:.0}", -v),
                                    v if v > 0.5 => format!("R{v:.0}"),
                                    _ => "C".into(),
                                }),
                        )
                        .on_hover_text(format!("A{t} pan"));
                    pr.widget_info(|| egui::WidgetInfo::labeled(egui::Role::SpinButton, true, format!("A{t} pan")));
                    if pr.changed() {
                        self.preview_mix(t, MixPatch { pan: Some(pan), ..Default::default() });
                    }
                    if pr.drag_stopped() || (pr.changed() && !pr.dragged()) {
                        self.pending.push(Command::TrackPan(t, pan));
                    }
                    // Fader and meter side by side.
                    let fader_h = (height - 120.0).max(80.0);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().slider_width = fader_h;
                        let gr = ui
                            .add_enabled(
                                !automated,
                                egui::Slider::new(&mut gain, 0.0..=200.0).vertical().show_value(false),
                            )
                            .on_hover_text(if automated {
                                format!("A{t} volume is automated")
                            } else {
                                format!("A{t} volume {gain:.0}% ({})", gain_db(gain))
                            });
                        gr.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Slider, true, format!("A{t} fader")));
                        if gr.double_clicked() {
                            gain = 100.0;
                            self.pending.push(Command::TrackGain(t, 100.0));
                        } else {
                            if gr.changed() {
                                self.preview_mix(t, MixPatch { gain: Some(gain), ..Default::default() });
                            }
                            if gr.drag_stopped() || (gr.changed() && !gr.dragged()) {
                                self.pending.push(Command::TrackGain(t, gain));
                            }
                        }
                        let (mr, resp) = ui.allocate_exact_size(vec2(10.0, fader_h), Sense::hover());
                        meter(ui.painter(), mr, level);
                        resp.on_hover_text(format!(
                            "A{t} level {}",
                            if level > 0.0 { format!("{:.1} dB", 20.0 * level.log10()) } else { "silent".into() }
                        ));
                    });
                    ui.label(RichText::new(gain_db(gain)).small().monospace());
                    ui.horizontal(|ui| {
                        let muted = mix.mute == Some(true);
                        let soloed = mix.solo == Some(true);
                        let m = ui.selectable_label(muted, "M").on_hover_text(format!("Mute A{t}"));
                        m.widget_info(|| {
                            egui::WidgetInfo::selected(egui::Role::CheckBox, true, muted, format!("Mixer: mute A{t}"))
                        });
                        if m.clicked() {
                            self.pending.push(Command::TrackMute(t, !muted));
                        }
                        let s = ui.selectable_label(soloed, "S").on_hover_text(format!("Solo A{t}"));
                        s.widget_info(|| {
                            egui::WidgetInfo::selected(egui::Role::CheckBox, true, soloed, format!("Mixer: solo A{t}"))
                        });
                        if s.clicked() {
                            self.pending.push(Command::TrackSolo(t, !soloed));
                        }
                    });
                });
                ui.separator();
            }
            // The master: what the device plays, per channel.
            ui.allocate_ui_with_layout(vec2(90.0, height), Layout::top_down(Align::Center), |ui| {
                ui.label(RichText::new("Master").strong());
                ui.add_space(ui.spacing().interact_size.y + 4.0);
                let fader_h = (height - 120.0).max(80.0);
                let chans = self.levels.master.clone();
                let chans = if chans.is_empty() { vec![0.0, 0.0] } else { chans };
                let w = (14.0 * chans.len() as f32).min(80.0);
                let (r, resp) = ui.allocate_exact_size(vec2(w, fader_h), Sense::hover());
                let each = r.width() / chans.len() as f32;
                for (i, l) in chans.iter().enumerate() {
                    let cr =
                        Rect::from_min_size(pos2(r.min.x + each * i as f32, r.min.y), vec2(each - 2.0, r.height()));
                    meter(ui.painter(), cr, *l);
                }
                let peak = chans.iter().copied().fold(0.0f32, f32::max);
                resp.on_hover_text("What the device plays");
                ui.label(
                    RichText::new(if peak > 0.0 { format!("{:.1} dB", 20.0 * peak.log10()) } else { "silent".into() })
                        .small()
                        .monospace()
                        .color(if peak >= 1.0 { theme::WARN } else { theme::MUTED }),
                );
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decibels() {
        assert_eq!(gain_db(100.0), "+0.0 dB");
        assert_eq!(gain_db(200.0), "+6.0 dB");
        assert_eq!(gain_db(0.0), "-inf dB");
        assert_eq!(meter_fraction(1.0), 1.0);
        assert_eq!(meter_fraction(0.0), 0.0);
    }
}
