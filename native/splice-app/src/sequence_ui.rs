//! File → Sequence settings, and the offer to match an empty sequence to the first clip placed
//! in it.
//!
//! The settings dialog says what a new frame rate would do before it is applied: which clips
//! move and by how much, or why it is not possible.

use egui::{Button, Id, RichText};
use splice_model::edit::sequence::{HEIGHT, Moved, SequenceSettings, WIDTH};
use splice_model::{FrameRate, Time, timecode};

use crate::app::SpliceApp;
use crate::clipboard::{ClipEdit, also_changed};
use crate::commands::Command;
use crate::dialogs::{Dialog, RATES};
use crate::keymap::Action;
use crate::theme;

/// Clips listed in the dialog; the rest are counted.
const LISTED: usize = 200;

/// What settings would do: a line for each clip that moves, and one for the rest.
type Changes = (Vec<String>, Option<String>);

/// The sequence settings being edited.
pub struct SequenceForm {
    settings: SequenceSettings,
    /// The start timecode as typed.
    start: String,
    /// What the settings would do, for the settings they were asked for.
    checked: Option<(SequenceSettings, Result<Changes, String>)>,
}

/// The first clip's format, offered to an empty sequence.
pub struct MatchOffer {
    name: String,
    settings: SequenceSettings,
    /// The placement that waits for the answer.
    then: Box<Command>,
}

/// A rate as editors write it: `23.976`, `25`.
pub fn rate_name(r: FrameRate) -> String {
    RATES
        .iter()
        .find(|(_, n, d)| FrameRate::new(*n, *d) == Some(r))
        .map_or_else(|| format!("{:.3}", r.as_f64()), |(name, _, _)| (*name).to_string())
}

fn describe(s: &SequenceSettings) -> String {
    format!("{} × {} at {} fps", s.width, s.height, rate_name(s.rate))
}

impl SpliceApp {
    /// Opens the settings of the sequence being edited.
    pub(crate) fn ask_sequence_settings(&mut self) {
        let settings = SequenceSettings::of(self.doc.project());
        let start = timecode::format(settings.start_timecode, settings.rate, settings.drop_frame);
        self.dialog = Some(Dialog::Sequence(Box::new(SequenceForm { settings, start, checked: None })));
    }

    /// One line per clip a new rate moves.
    fn moved_lines(&self, moved: &[Moved]) -> Vec<String> {
        let p = self.doc.project();
        let by = |t: Time, what: &str| {
            let ms = t.as_secs_f64() * 1000.0;
            (ms.abs() >= 0.05)
                .then(|| format!("{what} {:.1} ms {}", ms.abs(), if ms > 0.0 { "later" } else { "earlier" }))
        };
        let mut lines: Vec<String> = moved
            .iter()
            .take(LISTED)
            .filter_map(|m| {
                let c = p.clip(&m.id)?;
                let name = crate::roll_ui::short_name(c).map(str::to_owned).or(p.media_of(c).map(|m| m.name.clone()));
                let how: Vec<String> = [by(m.start, "starts"), by(m.end, "ends")].into_iter().flatten().collect();
                Some(format!(
                    "{} · {} · {}: {}",
                    c.track,
                    p.timecode().label(c.start),
                    name.unwrap_or_default(),
                    how.join(", ")
                ))
            })
            .collect();
        if moved.len() > LISTED {
            lines.push(format!("and {} more", moved.len() - LISTED));
        }
        lines
    }

    pub(crate) fn sequence_dialog(&mut self, ctx: &egui::Context, mut f: Box<SequenceForm>, keep: &mut bool) -> Dialog {
        let before = f.settings.clone();
        let nest = self.doc.nests.last().map(|n| n.name.clone());
        egui::Modal::new(Id::unique("sequence-settings")).show(ctx, |ui| {
            ui.set_width(460.0);
            ui.heading("Sequence settings");
            if let Some(n) = nest {
                ui.label(RichText::new(format!("Of the nested sequence \"{n}\".")).color(theme::MUTED));
            }
            egui::Grid::new("sequence-grid").num_columns(2).spacing([12.0, 6.0]).show(ui, |ui| {
                ui.label("Frame size");
                ui.horizontal(|ui| {
                    ui.add(egui::DragValue::new(&mut f.settings.width).range(WIDTH.0..=WIDTH.1));
                    ui.label("×");
                    ui.add(egui::DragValue::new(&mut f.settings.height).range(HEIGHT.0..=HEIGHT.1));
                    for (w, h) in [(1920, 1080), (3840, 2160), (1080, 1920)] {
                        if ui.small_button(format!("{w}×{h}")).clicked() {
                            (f.settings.width, f.settings.height) = (w, h);
                        }
                    }
                });
                ui.end_row();
                let l = ui.label("Frame rate");
                let mut rate = f.settings.rate;
                let pick = egui::ComboBox::from_id_salt("sequence-rate").selected_text(rate_name(rate)).show_ui(ui, |ui| {
                    for (label, n, d) in RATES {
                        if let Some(r) = FrameRate::new(*n, *d) {
                            ui.selectable_value(&mut rate, r, *label);
                        }
                    }
                });
                pick.response.labelled_by(l.id);
                ui.end_row();
                if rate != f.settings.rate {
                    f.settings = f.settings.at_rate(rate);
                    f.start = timecode::format(f.settings.start_timecode, rate, f.settings.drop_frame);
                }
                let l = ui.label("Start timecode");
                ui.add(egui::TextEdit::singleline(&mut f.start).desired_width(110.0)).labelled_by(l.id);
                ui.end_row();
                if rate.is_drop_frame_rate() {
                    ui.label("Drop-frame");
                    let mut drop = f.settings.drop_frame;
                    if ui
                        .checkbox(&mut drop, "Timecode skips labels to keep to the clock (29.97 and 59.94)")
                        .changed()
                    {
                        // The same label, counted the other way.
                        f.settings.drop_frame = drop;
                        f.start = f.start.replace([':', ';'], ":");
                        if drop && let Some(i) = f.start.rfind(':') {
                            f.start.replace_range(i..=i, ";");
                        }
                    }
                    ui.end_row();
                }
            });
            let typed = timecode::parse(&f.start, f.settings.rate, f.settings.drop_frame);
            let mut ready = false;
            match typed {
                Err(e) => {
                    ui.colored_label(theme::WARN, e.to_string());
                }
                Ok(start) => {
                    f.settings.start_timecode = start;
                    if f.checked.as_ref().is_none_or(|(s, _)| *s != f.settings) {
                        let r = self.sequence_check(&f.settings).map(|(moved, besides)| {
                            (self.moved_lines(&moved), also_changed(&besides))
                        });
                        f.checked = Some((f.settings.clone(), r));
                    }
                    match f.checked.as_ref().map(|c| &c.1) {
                        Some(Err(why)) => {
                            ui.colored_label(theme::WARN, why);
                        }
                        Some(Ok((lines, also))) => {
                            ready = true;
                            if !lines.is_empty() {
                                ui.add(
                                    egui::Label::new(
                                        "Cuts move to the nearest frame of the new rate, by half a frame at most; a clip that uses its source to the last frame can end a frame early, leaving a gap. Sound keeps playing at the times it does now.",
                                    )
                                    .wrap(),
                                );
                                ui.collapsing(format!("Clips that move ({})", lines.len()), |ui| {
                                    egui::ScrollArea::vertical().max_height(140.0).show(ui, |ui| {
                                        for l in lines {
                                            ui.label(RichText::new(l).small());
                                        }
                                    });
                                });
                            }
                            if let Some(also) = also {
                                ui.label(also);
                            }
                        }
                        None => {}
                    }
                }
            }
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if ui.add_enabled(ready, Button::new("Apply")).clicked() {
                    match self.run(ClipEdit::Sequence(Box::new(f.settings.clone())).into()) {
                        Ok(()) => *keep = false,
                        Err(e) => f.checked = Some((f.settings.clone(), Err(e))),
                    }
                }
                if ui.button("Cancel").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    *keep = false;
                }
            });
        });
        if f.settings != before {
            ctx.request_repaint();
        }
        Dialog::Sequence(f)
    }

    /// Before the first clip goes into an empty sequence: when its size or rate is another, asks
    /// (once for each document) whether the sequence should take them. The placement waits in the
    /// dialog; `None` then.
    pub(crate) fn offer_match(&mut self, c: Command) -> Option<Command> {
        let places = matches!(
            c,
            Command::Place(_)
                | Command::PlaceAt { .. }
                | Command::Files(crate::drops::Do::Land(_))
                | Command::Action(Action::Insert | Action::Overwrite | Action::Append)
        );
        let p = self.doc.project();
        if !places || !p.clips.is_empty() || self.match_asked == Some(self.generation) || self.dialog.is_some() {
            return Some(c);
        }
        let first = match &c {
            Command::Files(crate::drops::Do::Land(l)) => l.first_picture().map(|(n, i)| (n.to_owned(), i)),
            _ => (self.source.media.as_ref())
                .and_then(|id| Some((p.media_by_id(id)?.name.clone(), self.probed.get(id)?)))
                .filter(|(_, i)| i.video && !i.still),
        };
        let Some((name, info)) = first else { return Some(c) };
        // Without a picture target only the sound is placed.
        let dropped = matches!(c, Command::Files(_));
        if self.source.picture_target.is_none() && !dropped
            || matches!(&c, Command::PlaceAt { lane, .. } if lane.is_audio())
        {
            return Some(c);
        }
        let now = SequenceSettings::of(p);
        let (w, h) = (info.display.0 & !1, info.display.1 & !1);
        let fits = (WIDTH.0..=WIDTH.1).contains(&w) && (HEIGHT.0..=HEIGHT.1).contains(&h);
        let rate = info.fps().and_then(|fps| {
            RATES.iter().filter_map(|(_, n, d)| FrameRate::new(*n, *d)).find(|r| (r.as_f64() - fps).abs() < 0.005)
        });
        let mut settings =
            rate.map_or_else(|| now.clone(), |r| if r == now.rate { now.clone() } else { now.at_rate(r) });
        if fits {
            (settings.width, settings.height) = (w, h);
        }
        if settings == now {
            return Some(c);
        }
        self.dialog = Some(Dialog::MatchSequence(Box::new(MatchOffer { name, settings, then: Box::new(c) })));
        None
    }

    pub(crate) fn match_dialog(&mut self, ctx: &egui::Context, offer: Box<MatchOffer>, keep: &mut bool) -> Dialog {
        let now = SequenceSettings::of(self.doc.project());
        egui::Modal::new(Id::unique("match-sequence")).show(ctx, |ui| {
            ui.set_width(420.0);
            ui.heading("Match the sequence to this clip?");
            egui::Grid::new("match-grid").num_columns(2).spacing([12.0, 4.0]).show(ui, |ui| {
                ui.label(&offer.name);
                ui.label(describe(&offer.settings));
                ui.end_row();
                ui.label("The sequence");
                ui.label(describe(&now));
                ui.end_row();
            });
            ui.label(
                RichText::new("You can change this later in the File menu, under Sequence settings.")
                    .color(theme::MUTED),
            );
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                let change = ui.button("Match the clip").clicked();
                let stay = ui.button("Keep the sequence").clicked();
                if change || stay {
                    self.match_asked = Some(self.generation);
                    if change {
                        self.pending.push(ClipEdit::Sequence(Box::new(offer.settings.clone())).into());
                    }
                    self.pending.push((*offer.then).clone());
                    *keep = false;
                }
                if ui.button("Cancel").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    *keep = false;
                }
            });
        });
        Dialog::MatchSequence(offer)
    }
}
