//! The captions panel (`captions.js` `render`) and the program monitor's caption overlay
//! (`paint`, `#monitor-caption`). The panel adds a caption at the playhead, imports SubRip and
//! writes the captions out as SubRip (or WebVTT for a `.vtt` name); each caption shows its times
//! (click: go there), its text, its start and length, and Remove. Every change is one edit
//! through [`splice_model::edit::captions`]. The overlay shows the captions on screen at the
//! playhead as the reference does: centred, 5 % above the picture's bottom, white on #000b, in
//! DM Sans.

use std::path::{Path, PathBuf};

use egui::{Color32, Rect, RichText, Ui, vec2};
use splice_model::Time;
use splice_model::edit::captions::{self, CaptionFile, CaptionPatch};

use crate::app::SpliceApp;
use crate::commands::Command;
use crate::system_clipboard::{Limited, field_limit};
use crate::theme;

/// The panel's state: a caption's text or time being typed (committed when let go).
#[derive(Default)]
pub struct CaptionsView {
    /// The caption whose text is being typed, and the text so far.
    pub text: Option<(String, String)>,
    /// A caption's start (`true`) or length being dragged or typed, and the seconds so far.
    pub time: Option<(String, bool, f64)>,
    /// What the monitor overlay showed last frame, and where (tests).
    pub shown: Option<(String, Rect)>,
}

/// `hh:mm:ss,mmm`.
fn stamp(t: Time) -> String {
    captions::srt_timecode(t)
}

impl SpliceApp {
    /// Reads a SubRip file and adds its cues after the sequence's own (one edit).
    pub fn import_captions(&mut self, path: &Path) -> Result<usize, String> {
        let size = std::fs::metadata(path).map_err(|e| format!("Could not read {}: {e}", path.display()))?.len();
        if size > captions::SRT_FILE_LIMIT {
            return Err("The subtitle file exceeds 4 MiB.".into());
        }
        let bytes = std::fs::read(path).map_err(|e| format!("Could not read {}: {e}", path.display()))?;
        let text = String::from_utf8(bytes).map_err(|_| "The subtitle file is not UTF-8 text.".to_string())?;
        let mut count = 0;
        self.edit(|p, ctx, ids| {
            let cues = captions::parse_srt(&text, || ids.fresh())?;
            count = cues.len();
            captions::import_captions(p, cues, ctx)
        })?;
        self.notify(format!("Imported {count} caption{}.", if count == 1 { "" } else { "s" }));
        Ok(count)
    }

    /// Writes every caption to `path`: WebVTT for a `.vtt` name, else SubRip. `replace` names the
    /// existing file the user agreed to replace.
    pub fn export_captions(&mut self, path: &Path, replace: Option<&Path>) -> Result<PathBuf, String> {
        let dest = match self.guard().check(path, None)? {
            crate::guard::Dest::Replaces(p) if !replace.is_some_and(|r| crate::guard::same_file(r, &p)) => {
                return Err(format!("{} already exists: confirm to replace it.", p.display()));
            }
            d => d,
        };
        let target = match &dest {
            crate::guard::Dest::New(p) | crate::guard::Dest::Replaces(p) => p.clone(),
        };
        let p = self.doc.project().clone();
        let text = if target.extension().is_some_and(|e| e.eq_ignore_ascii_case("vtt")) {
            let end = p.captions.iter().flatten().map(|c| c.start + c.duration).max().unwrap_or(Time::ZERO);
            captions::sidecar_text(&captions::cues_in(&p, Time::ZERO, end), CaptionFile::Vtt)
        } else {
            captions::to_srt(&p)
        };
        let dest = crate::guard::publish(&dest, text.as_bytes())?;
        self.notify(format!("Wrote the captions to {}.", dest.display()));
        Ok(dest)
    }

    /// The captions panel.
    pub fn captions_ui(&mut self, ui: &mut Ui) {
        let p = self.doc.project().clone();
        let list = captions::ordered(&p);
        let fps = p.frame_rate.as_f64();
        ui.horizontal_wrapped(|ui| {
            if ui.button("Add caption").on_hover_text("Two seconds of caption at the playhead").clicked() {
                self.pending.push(Command::AddCaption);
            }
            if ui.button("Import SRT…").on_hover_text("Add the captions of a SubRip (.srt) file").clicked() {
                self.open_file_dialog(crate::dialogs::Purpose::ImportCaptions);
            }
            if ui
                .add_enabled(!list.is_empty(), egui::Button::new("Export SRT…"))
                .on_hover_text("Write the captions as SubRip (.srt), or WebVTT for a .vtt name")
                .clicked()
            {
                self.open_file_dialog(crate::dialogs::Purpose::ExportCaptions);
            }
        });
        ui.separator();
        if list.is_empty() {
            ui.label(RichText::new("Add a caption at the playhead or import timed subtitles.").color(theme::MUTED));
            return;
        }
        for c in list {
            let Some(id) = c.id.clone() else { continue };
            ui.push_id(("caption", id.as_str()), |ui| {
                if ui
                    .button(RichText::new(format!("{} → {}", stamp(c.start), stamp(c.start + c.duration))).monospace())
                    .on_hover_text("Go to the caption")
                    .clicked()
                {
                    self.pending.push(Command::Seek(c.start));
                }
                let mut text = match &self.captions.text {
                    Some((i, t)) if *i == id => t.clone(),
                    _ => c.text.clone(),
                };
                let l = ui.label(RichText::new("Caption text").small().color(theme::MUTED));
                let r = ui
                    .add(
                        egui::TextEdit::multiline(&mut Limited(&mut text, captions::CAPTION_TEXT_LIMIT))
                            .desired_rows(2)
                            .desired_width(f32::INFINITY),
                    )
                    .labelled_by(l.id);
                field_limit(ui.ctx(), r.id, captions::CAPTION_TEXT_LIMIT);
                if r.changed() {
                    self.captions.text = Some((id.clone(), text.clone()));
                }
                if r.lost_focus()
                    && let Some((_, t)) = self.captions.text.take_if(|(i, _)| *i == id)
                    && t != c.text
                    && !t.trim().is_empty()
                {
                    let patch = CaptionPatch { text: Some(t), ..Default::default() };
                    self.pending.push(Command::EditCaption(id.clone(), Some(Box::new(patch))));
                }
                ui.horizontal_wrapped(|ui| {
                    for (start, label, low, value) in [
                        (true, "Caption start", 0.0, c.start.as_secs_f64()),
                        (false, "Caption duration", 1.0 / fps, c.duration.as_secs_f64()),
                    ] {
                        let l = ui.label(label);
                        let editing =
                            self.captions.time.as_ref().filter(|(i, s, _)| *i == id && *s == start).map(|(_, _, v)| *v);
                        let mut v = editing.unwrap_or(value);
                        let r = ui
                            .add(
                                egui::DragValue::new(&mut v)
                                    .range(low..=captions::CAPTION_END_LIMIT)
                                    .speed(1.0 / fps)
                                    .max_decimals(3)
                                    .suffix(" s"),
                            )
                            .labelled_by(l.id);
                        if r.changed() {
                            self.captions.time = Some((id.clone(), start, v));
                        }
                        if (r.drag_stopped() || r.lost_focus() || (r.changed() && !r.dragged() && !r.has_focus()))
                            && let Some((_, _, v)) = self.captions.time.take_if(|(i, s, _)| *i == id && *s == start)
                            && (v - value).abs() > 1e-6
                            && let Some(t) = Time::from_secs_f64((v * 1000.0).round() / 1000.0)
                        {
                            let patch = if start {
                                CaptionPatch { start: Some(t), ..Default::default() }
                            } else {
                                CaptionPatch { duration: Some(t), ..Default::default() }
                            };
                            self.pending.push(Command::EditCaption(id.clone(), Some(Box::new(patch))));
                        }
                    }
                    if ui.button("Remove").on_hover_text("Remove this caption").clicked() {
                        self.pending.push(Command::EditCaption(id.clone(), None));
                    }
                });
                ui.separator();
            });
        }
    }

    /// The captions on screen at the playhead, over the program picture `rect`.
    pub(crate) fn captions_overlay(&mut self, ui: &Ui, rect: Rect) {
        let p = self.doc.project();
        let text = captions::showing(p, self.doc.editor.time);
        if text.is_empty() {
            self.captions.shown = None;
            return;
        }
        let fill = p
            .captions
            .iter()
            .flatten()
            .find(|c| c.start <= self.doc.editor.time && self.doc.editor.time < c.start + c.duration)
            .and_then(|c| c.extra.get("fillColor").and_then(|v| v.as_str()))
            .and_then(|s| Color32::from_hex(s).ok())
            .unwrap_or(Color32::WHITE);
        // `font-size: clamp(12px, 1.3vw, 28px)`, line height 1.2, padding .15em .45em.
        let size = (ui.ctx().content_rect().width() * 0.013).clamp(12.0, 28.0);
        let font = theme::caption_font(ui.ctx(), size);
        let mut job = egui::text::LayoutJob::simple(text.clone(), font, fill, rect.width() * 0.88 - size * 0.9);
        job.halign = egui::Align::Center;
        for s in &mut job.sections {
            s.format.line_height = Some(size * 1.2);
        }
        let galley = ui.painter().layout_job(job);
        let pad = vec2(size * 0.45, size * 0.15);
        let bottom = rect.max.y - rect.height() * 0.05;
        let back = Rect::from_min_max(
            egui::pos2(rect.center().x - galley.size().x / 2.0 - pad.x, bottom - galley.size().y - 2.0 * pad.y),
            egui::pos2(rect.center().x + galley.size().x / 2.0 + pad.x, bottom),
        );
        let painter = ui.painter().with_clip_rect(rect);
        painter.rect_filled(back, 0.0, Color32::from_black_alpha(0xbb));
        painter.galley(egui::pos2(rect.center().x, back.min.y + pad.y), galley, fill);
        self.captions.shown = Some((text, back));
    }
}
