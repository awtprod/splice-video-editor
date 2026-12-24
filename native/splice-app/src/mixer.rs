//! The mixer panel: a strip per sound track (fader, pan, mute, solo, its meter) and the master's
//! meters. A fader or pan drag is heard at once as a realtime trim on the track (no new mix is
//! built while dragging) and becomes one edit on release; mute and solo are edits.
//!
//! The project has no master level of its own (its master section is the EQ and compressor of
//! the export's mix), so the master strip meters what the device plays. FX opens the effects of a
//! track or the master ([`crate::sound_fx`]).
//!
//! The loudness meter measures the program as it was played at normal speed, with the
//! measurement the export normalises by (`splice_audio::loudness`, BS.1770), until it is reset.

use egui::{Align, Color32, Layout, Rect, RichText, Sense, Stroke, Ui, pos2, vec2};
use splice_audio::loudness::TARGETS;
use splice_model::edit::project_ops::{MixPatch, track_count};
use splice_model::schema::TrackKind;

use crate::app::SpliceApp;
use crate::automation::Curve;
use crate::commands::Command;
use crate::sound_fx::FxTarget;
use crate::theme;

/// Gain in percent as decibels.
pub fn gain_db(percent: f64) -> String {
    if percent <= 0.0 { "-inf dB".into() } else { format!("{:+.1} dB", 20.0 * (percent / 100.0).log10()) }
}

/// A gain in percent typed as a percentage or in dB; a bare number is dB when `db`, else percent.
pub fn parse_gain(text: &str, db: bool) -> Option<f64> {
    let t = text.trim().to_lowercase().replace('\u{2212}', "-");
    // ("50 % (-6.0 dB)", as a field shows it, is its percentage.)
    let (number, db) = match t.split_once('%') {
        Some((n, _)) => (n, false),
        None => t.strip_suffix("db").map_or((t.as_str(), db), |n| (n, true)),
    };
    let number = number.trim();
    let v: f64 = if number == "-inf" { f64::NEG_INFINITY } else { number.parse().ok()? };
    let v = if db { 100.0 * 10f64.powf(v / 20.0) } else { v };
    v.is_finite().then_some(v)
}

/// A volume field: "50 % (-6.0 dB)", typed as either.
pub fn percent_db(d: egui::DragValue<'_>) -> egui::DragValue<'_> {
    d.range(0.0..=200.0)
        .speed(0.5)
        .custom_formatter(|v, _| format!("{v:.0} % ({})", gain_db(v)))
        .custom_parser(|t| parse_gain(t, false))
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

/// The room one figure of the loudness meter takes ("-14.2 LUFS").
const FIGURE_WIDTH: f32 = 78.0;

impl SpliceApp {
    /// The mixer panel.
    pub fn mixer_ui(&mut self, ui: &mut Ui) {
        let p = self.doc.project().clone();
        let n = track_count(&p, TrackKind::Audio) as u16;
        // (In view whatever the tracks: they scroll sideways, under it.)
        self.loudness_ui(ui);
        ui.separator();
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
                    let pan_free = Curve::Pan.points(&p, t).is_empty();
                    let pr = ui
                        .add_enabled(
                            pan_free,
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
                        .on_hover_text(format!("A{t} pan"))
                        .on_disabled_hover_text(automated_text(t, Curve::Pan));
                    pr.widget_info(|| egui::WidgetInfo::labeled(egui::Role::SpinButton, true, format!("A{t} pan")));
                    if pr.changed() {
                        self.preview_mix(t, MixPatch { pan: Some(pan), ..Default::default() });
                    }
                    if pr.drag_stopped() || (pr.changed() && !pr.dragged()) {
                        self.pending.push(Command::TrackPan(t, pan));
                    }
                    // Fader and meter side by side.
                    let fader_h = (height - 140.0).max(70.0);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().slider_width = fader_h;
                        let gr = ui
                            .add_enabled(
                                !automated,
                                egui::Slider::new(&mut gain, 0.0..=200.0).vertical().show_value(false),
                            )
                            .on_hover_text(format!("A{t} volume {gain:.0}% ({})", gain_db(gain)))
                            .on_disabled_hover_text(automated_text(t, Curve::Volume));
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
                    ui.add_enabled_ui(!automated, |ui| {
                        let f = crate::sound_fx::field(ui, ui.scope_id().with(("fader-db", t)), gain, |v| {
                            v.range(0.0..=200.0)
                                .speed(0.5)
                                .custom_formatter(|v, _| gain_db(v))
                                .custom_parser(|t| parse_gain(t, true))
                        });
                        f.response.widget_info(|| {
                            egui::WidgetInfo::labeled(egui::Role::SpinButton, true, format!("A{t} volume in dB"))
                        });
                        if f.response.dragged() && f.live != gain {
                            self.preview_mix(t, MixPatch { gain: Some(f.live), ..Default::default() });
                        }
                        if let Some(v) = f.set {
                            self.pending.push(Command::TrackGain(t, v));
                        }
                    });
                    let text = if automated { "automated".into() } else { format!("{gain:.0} %") };
                    ui.label(RichText::new(text).small().monospace());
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
                        self.fx_button(ui, FxTarget::Track(t), mix.fx.is_some(), &format!("A{t}"));
                    });
                });
                ui.separator();
            }
            // The master: what the device plays, per channel.
            ui.allocate_ui_with_layout(vec2(90.0, height), Layout::top_down(Align::Center), |ui| {
                ui.label(RichText::new("Master").strong());
                ui.add_space(ui.spacing().interact_size.y + 4.0);
                let fader_h = (height - 140.0).max(70.0);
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
                self.fx_button(ui, FxTarget::Master, p.master_fx.is_some(), "the master");
            });
        });
    }
}

/// Why a track's fader or pan does nothing.
pub(crate) fn automated_text(track: u16, curve: Curve) -> String {
    let what = if curve.is_pan() { "pan" } else { "volume" };
    format!("A{track} {what} is automated: the stopwatch in the track's header shows it")
}

impl SpliceApp {
    fn fx_button(&mut self, ui: &mut Ui, target: FxTarget, on: bool, of: &str) {
        let text = format!("Sound effects of {of}");
        let r = ui.selectable_label(on, "FX").on_hover_text(&text);
        r.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, on, &text));
        if r.clicked() {
            self.pending.push(Command::OpenSoundFx(Some(target)));
        }
    }

    /// The loudness meter (`audio-meter.js`).
    fn loudness_ui(&mut self, ui: &mut Ui) {
        let l = self.sound_fx.loudness;
        ui.horizontal(|ui| {
            let label = ui.label(RichText::new("Loudness").strong());
            // (Reset keeps its place in a narrow panel; the target's name is what gives way.)
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let r = ui.button("Reset").on_hover_text("Measure from here on");
                r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "Reset the loudness meter"));
                if r.clicked() {
                    self.program.audio.reset_loudness();
                    self.sound_fx.loudness = None;
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    let name = target_name(self.sound_fx.loudness_target);
                    egui::ComboBox::from_id_salt("loudness-target")
                        .selected_text(&name)
                        .width(ui.available_width().min(180.0))
                        .truncate()
                        .show_ui(ui, |ui| {
                            for i in 0..TARGETS.len() {
                                ui.selectable_value(&mut self.sound_fx.loudness_target, i, target_name(i));
                            }
                        })
                        .response
                        .labelled_by(label.id)
                        .on_hover_text(format!("{name}: the target the integrated loudness is compared with"));
                });
            });
        });
        let (_, target) = TARGETS[self.sound_fx.loudness_target.min(TARGETS.len() - 1)];
        let whole = l.map(|l| l.whole);
        let over = whole.is_some_and(|w| w.integrated > target + 1.0);
        let hot = whole.is_some_and(|w| w.true_peak > -1.0);
        // Side by side where they fit, else three to a line.
        let across = ((ui.available_width() / FIGURE_WIDTH) as usize).clamp(3, 5);
        egui::Grid::new("loudness-figures").min_col_width(FIGURE_WIDTH - 8.0).spacing([8.0, 2.0]).show(ui, |ui| {
            for (i, (name, v, unit, warn, hint)) in [
                ("Momentary", l.map(|l| l.momentary), "LUFS", false, "The last 400 ms"),
                ("Short-term", l.map(|l| l.short_term), "LUFS", false, "The last 3 s"),
                ("Integrated", whole.map(|w| w.integrated), "LUFS", over, "Everything played since Reset"),
                ("Range", whole.map(|w| w.range), "LU", false, "The spread between quiet and loud passages"),
                ("True peak", whole.map(|w| w.true_peak), "dBTP", hot, "Above -1 dBTP a compressed copy may clip"),
            ]
            .into_iter()
            .enumerate()
            {
                if i > 0 && i % across == 0 {
                    ui.end_row();
                }
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing = vec2(3.0, 0.0);
                    ui.label(RichText::new(name).small().color(theme::MUTED));
                    let text = v.filter(|v| v.is_finite()).map_or("–".to_string(), |v| format!("{v:.1}"));
                    let colour = if warn { theme::WARN } else { theme::TEXT };
                    ui.horizontal(|ui| {
                        let r = ui.label(RichText::new(&text).monospace().strong().color(colour));
                        r.widget_info(|| {
                            egui::WidgetInfo::labeled(egui::Role::Label, true, format!("{name} loudness {text} {unit}"))
                        });
                        r.on_hover_text(hint);
                        ui.label(RichText::new(unit).small().color(theme::MUTED));
                    });
                });
            }
        });
        let against = whole.filter(|w| w.integrated.is_finite()).map(|w| match w.integrated - target {
            d if d > 1.0 => format!("{d:.1} LU over the target; "),
            d if d < -1.0 => format!("{:.1} LU under the target; ", -d),
            _ => "on target, within 1 LU; ".into(),
        });
        let text = match l {
            Some(l) if l.missed > 0.0 => format!("{:.1} s measured, {:.1} s missed", l.seconds, l.missed),
            Some(l) => format!("{:.1} s measured", l.seconds),
            None => "Play the sequence at normal speed to measure it.".into(),
        };
        let text = RichText::new(against.unwrap_or_default() + &text).small();
        ui.add(egui::Label::new(text.color(if over { theme::WARN } else { theme::MUTED })).truncate());
    }
}

/// A loudness target with its level.
fn target_name(i: usize) -> String {
    let (key, lufs) = TARGETS[i.min(TARGETS.len() - 1)];
    let name = match key {
        "streaming" => "Streaming",
        "podcast" => "Podcast",
        "ebu-r128" => "EBU R 128",
        "atsc-a85" => "ATSC A/85",
        "cinema-dialogue" => "Cinema dialogue",
        other => other,
    };
    // (The level first: a narrow mixer cuts the end off.)
    format!("{lufs:.0} LUFS {name}")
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
        let near = |t: &str, db: bool, v: f64| (parse_gain(t, db).unwrap() - v).abs() < 0.01;
        assert!(near("-6 dB", false, 50.12) && near("-6", true, 50.12) && near("-6", false, -6.0));
        assert!(near("50 % (-6.0 dB)", true, 50.0) && near("+6dB", false, 199.53) && near("-inf dB", true, 0.0));
        assert_eq!(parse_gain("loud", true), None);
        assert_eq!(parse_gain("9999 dB", true), None);
    }
}
