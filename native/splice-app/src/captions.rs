//! The captions panel (`captions.js` `render`): it adds a caption at the playhead, imports SubRip and
//! writes the captions out as SubRip (or WebVTT for a `.vtt` name); each caption shows its times
//! (click: go there), its text, its start and length, and Remove. Every change is one edit
//! through [`splice_model::edit::captions`]. The program monitor shows the captions on screen at
//! the playhead as an export with them burned in has them ([`crate::caption_look`]: how they
//! look).

use std::path::{Path, PathBuf};

use egui::{RichText, Ui};
use splice_model::Time;
use splice_model::edit::captions::{self, CaptionFile, CaptionPatch};

use crate::app::SpliceApp;
use crate::commands::Command;
use crate::number::ByHand as _;
use crate::system_clipboard::{Limited, field_limit};
use crate::theme;

/// The panel's state: a caption's text or time being typed (committed when let go).
#[derive(Default)]
pub struct CaptionsView {
    /// The caption whose text is being typed, and the text so far.
    pub text: Option<(String, String)>,
    /// A caption's start (`true`) or length being dragged or typed, and the seconds so far.
    pub time: Option<(String, bool, f64)>,
    /// A number or colour of their look being dragged, typed or picked.
    pub look: crate::title_ui::TitleBuffer,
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
        self.caption_look_ui(ui);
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
                                    .by_hand(ui, " s"),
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
                            // (Milliseconds must not take a length under one frame, which is refused: at
                            // 29.97 fps one frame is 33.367 ms.)
                            let t = if start { t } else { t.max(p.frame_rate.frames(1)) };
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
}
