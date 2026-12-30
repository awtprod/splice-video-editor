//! The markers panel: the sequence's markers and its clips' markers in timeline order, with a
//! colour and kind filter and an "N of M" count; each row's colour, name, timecode (a click
//! goes there), kind, length in frames and note can be changed, and the row removed. Markers
//! are exported as a CSV or text list (through the write guard).

use std::path::{Path, PathBuf};

use egui::{Color32, RichText, Ui};
use splice_model::edit::ops::{MarkerPatch, marker_frame};
use splice_model::schema::{MARKER_COLORS, Project};
use splice_model::validate::{MARKER_NAME_LIMIT, MARKER_NOTE_LIMIT};
use splice_model::{ClipId, Time};

use crate::app::SpliceApp;
use crate::commands::Command;
use crate::number::ByHand as _;
use crate::system_clipboard::{Limited, field_limit};
use crate::theme;

/// The colour a marker colour name is drawn in.
pub fn swatch(name: Option<&str>) -> Color32 {
    match name.unwrap_or("green") {
        "red" => Color32::from_rgb(220, 70, 70),
        "purple" => Color32::from_rgb(160, 100, 220),
        "orange" => Color32::from_rgb(235, 140, 50),
        "yellow" => Color32::from_rgb(235, 210, 60),
        "white" => Color32::from_gray(235),
        "blue" => Color32::from_rgb(80, 130, 235),
        "cyan" => Color32::from_rgb(70, 210, 220),
        _ => Color32::from_rgb(90, 200, 100),
    }
}

/// One marker as the panel lists it.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub id: String,
    /// Where it is on the timeline.
    pub at: Time,
    pub name: String,
    pub color: Option<String>,
    pub note: Option<String>,
    pub duration: Option<Time>,
    /// The clip a clip marker is on.
    pub clip: Option<ClipId>,
}

/// Every marker with an id, in timeline order: sequence markers, and clip markers at the
/// frame their source time shows on (none when outside the clip).
pub fn rows(p: &Project) -> Vec<Row> {
    let mut v: Vec<Row> = p
        .markers
        .iter()
        .flatten()
        .filter_map(|m| {
            Some(Row {
                id: m.id.clone()?.to_string(),
                at: m.time,
                name: m.name.clone(),
                color: m.color.clone(),
                note: m.note.clone(),
                duration: m.duration,
                clip: None,
            })
        })
        .collect();
    for c in p.clips.iter() {
        for m in c.markers.iter().flatten() {
            let Some(id) = m.id.clone() else { continue };
            let Some(frame) = marker_frame(c, p.frame_rate, m.time) else { continue };
            v.push(Row {
                id: id.to_string(),
                at: p.frame_rate.frames(frame),
                name: m.name.clone(),
                color: m.color.clone(),
                note: m.note.clone(),
                duration: m.duration,
                clip: Some(c.id.clone()),
            });
        }
    }
    v.sort_by(|a, b| a.at.cmp(&b.at).then_with(|| a.name.cmp(&b.name)));
    v
}

/// Where Previous and Next marker stop: on the frames of the sequence's markers, the ends of those
/// that have a length, and the markers the `selected` clip shows.
pub fn stops(p: &Project, selected: Option<&ClipId>) -> Vec<Time> {
    let sequence = p.markers.iter().flatten().flat_map(|m| {
        let end = m.duration.filter(|d| *d > Time::ZERO).map(|d| m.time + d);
        std::iter::once(m.time).chain(end)
    });
    let clip = selected.and_then(|id| p.clip(id)).into_iter().flat_map(|c| {
        c.markers.iter().flatten().filter_map(|m| marker_frame(c, p.frame_rate, m.time)).map(|f| p.frame_rate.frames(f))
    });
    // (The playhead goes to the frame: compared with it, a time between two would be ahead again.)
    sequence.chain(clip).map(|t| p.frame_rate.snap(t)).collect()
}

/// Which markers the panel lists.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Scope {
    #[default]
    All,
    Sequence,
    Clips,
}

/// The panel's state.
#[derive(Default)]
pub struct MarkersView {
    /// Only this colour (`None`: every colour).
    pub color: Option<String>,
    pub scope: Scope,
    /// A row being edited: (marker id, name, note) as typed.
    pub editing: Option<(String, String, String)>,
    /// The same marker as its fields last had it from the project: what differs has been typed.
    from: Option<(String, String, String)>,
}

impl MarkersView {
    /// Goes on with the editor `editing`, or ends it: at another project or sequence, whose
    /// markers may have the same ids.
    pub(crate) fn edit_on(&mut self, editing: Option<(String, String, String)>) {
        if editing.is_none() {
            self.from = None;
        }
        self.editing = editing;
    }

    /// What the fields of marker `row` last had from the project.
    fn from(&self, row: &Row) -> (String, String, String) {
        let from = self.from.clone().filter(|f| f.0 == row.id);
        from.unwrap_or_else(|| (row.id.clone(), row.name.clone(), row.note.clone().unwrap_or_default()))
    }

    /// A field nothing was typed in shows what the project has by now (after an undo).
    fn follow(&mut self, rows: &[Row]) {
        let Some(row) = self.editing.as_ref().and_then(|e| rows.iter().find(|r| r.id == e.0)) else { return };
        let mut from = self.from(row);
        let (_, name, note) = self.editing.as_mut().expect("editing");
        for (text, from, now) in
            [(name, &mut from.1, row.name.as_str()), (note, &mut from.2, row.note.as_deref().unwrap_or_default())]
        {
            let typed = text.trim() != from.trim();
            if !typed && from != now {
                *text = now.to_string();
            }
            if !typed || text.trim() == now.trim() {
                *from = now.to_string();
            }
        }
        self.from = Some(from);
    }
}

/// A marker list for other applications: `csv` (Name, In, Out, Duration, Colour, Kind, Note)
/// or a text list.
pub fn export_text(p: &Project, rows: &[Row], csv: bool) -> String {
    let tc = p.timecode();
    let rate = p.frame_rate;
    let quote = |s: &str| {
        if s.contains([',', '"', '\n']) { format!("\"{}\"", s.replace('"', "\"\"")) } else { s.to_string() }
    };
    let mut out = String::new();
    if csv {
        out.push_str("Name,In,Out,Duration (frames),Colour,Kind,Note\n");
    } else {
        out.push_str(&format!("Markers of {}\n\n", p.name));
    }
    for r in rows {
        let frames = r.duration.map_or(0, |d| rate.frame_round(d));
        let out_tc = tc.label(r.at + r.duration.unwrap_or(Time::ZERO));
        let kind = if r.clip.is_some() { "clip" } else { "sequence" };
        let colour = r.color.clone().unwrap_or_else(|| "green".into());
        let note = r.note.clone().unwrap_or_default();
        if csv {
            out.push_str(&format!(
                "{},{},{},{},{},{},{}\n",
                quote(&r.name),
                tc.label(r.at),
                out_tc,
                frames,
                colour,
                kind,
                quote(&note)
            ));
        } else {
            out.push_str(&format!("{}  {:<8} {:<8} {}", tc.label(r.at), colour, kind, r.name));
            if frames > 0 {
                out.push_str(&format!("  ({frames} frames)"));
            }
            if !note.is_empty() {
                out.push_str(&format!("\n    {}", note.replace('\n', "\n    ")));
            }
            out.push('\n');
        }
    }
    out
}

impl SpliceApp {
    /// Writes the markers list (the file must pass the write guard; replacing one needs `replace`
    /// to name it).
    pub fn export_markers(&mut self, path: &Path, replace: Option<&Path>) -> Result<PathBuf, String> {
        let dest = match self.guard().check(path, None)? {
            crate::guard::Dest::New(p) => crate::guard::Dest::New(p),
            crate::guard::Dest::Replaces(p) if replace.is_some_and(|r| crate::guard::same_file(r, &p)) => {
                crate::guard::Dest::Replaces(p)
            }
            crate::guard::Dest::Replaces(p) => {
                return Err(format!("{} already exists: confirm to replace it.", p.display()));
            }
        };
        let path = match &dest {
            crate::guard::Dest::New(p) | crate::guard::Dest::Replaces(p) => p.clone(),
        };
        let csv = !path.extension().is_some_and(|e| e.eq_ignore_ascii_case("txt"));
        let p = self.doc.project().clone();
        let text = export_text(&p, &rows(&p), csv);
        let dest = crate::guard::publish(&dest, text.as_bytes())?;
        self.notify(format!("Wrote the markers to {}.", dest.display()));
        Ok(dest)
    }

    /// The marker being edited and what was typed in its fields, when that is not in the project.
    pub(crate) fn marker_typed(&self) -> Option<(String, MarkerPatch)> {
        let (id, name, note) = self.markers.editing.as_ref()?;
        let row = rows(self.doc.project()).into_iter().find(|r| r.id == *id)?;
        let from = self.markers.from(&row);
        let note_now = row.note.as_deref().unwrap_or_default();
        let patch = MarkerPatch {
            name: Some(name.trim()).filter(|n| *n != from.1.trim() && *n != row.name).map(str::to_string),
            note: Some(note).filter(|n| **n != from.2 && *n != note_now).cloned(),
            ..Default::default()
        };
        (patch.name.is_some() || patch.note.is_some()).then(|| (id.clone(), patch))
    }

    /// Takes the name and note typed for a marker, as its Save does.
    pub(crate) fn take_marker_texts(&mut self) {
        if let Some((id, patch)) = self.marker_typed() {
            self.pending.push(Command::EditMarker(id, Some(Box::new(patch))));
        }
    }

    /// The markers panel.
    pub fn markers_ui(&mut self, ui: &mut Ui) {
        // A press beside the panel leaves what is typed in it. (In the panel the rows stay where
        // they are: another marker's name takes a double click.)
        let panel = ui.clip_rect();
        if ui.input(|i| i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(|at| !panel.contains(at))) {
            self.take_marker_texts();
        }
        let p = self.doc.project().clone();
        let all = rows(&p);
        self.markers.follow(&all);
        let shown: Vec<&Row> = all
            .iter()
            .filter(|r| self.markers.color.as_ref().is_none_or(|c| r.color.as_deref().unwrap_or("green") == c))
            .filter(|r| match self.markers.scope {
                Scope::All => true,
                Scope::Sequence => r.clip.is_none(),
                Scope::Clips => r.clip.is_some(),
            })
            .collect();
        ui.horizontal_wrapped(|ui| {
            if ui.button("Add marker").on_hover_text("A sequence marker at the playhead (M)").clicked() {
                self.pending.push(Command::Action(crate::keymap::Action::AddMarker));
            }
            if ui
                .button("Add clip marker")
                .on_hover_text("A marker on the selected clip at the playhead (Alt+M)")
                .clicked()
            {
                self.pending.push(Command::Action(crate::keymap::Action::AddClipMarker));
            }
            if ui.button("Previous").on_hover_text("Go to the previous marker ([)").clicked() {
                self.pending.push(Command::Action(crate::keymap::Action::PrevMarker));
            }
            if ui.button("Next").on_hover_text("Go to the next marker (])").clicked() {
                self.pending.push(Command::Action(crate::keymap::Action::NextMarker));
            }
            if ui
                .add_enabled(!all.is_empty(), egui::Button::new("Export…"))
                .on_hover_text("Write the markers as a CSV or text list")
                .clicked()
            {
                self.open_file_dialog(crate::dialogs::Purpose::ExportMarkers);
            }
        });
        ui.horizontal_wrapped(|ui| {
            let label = self.markers.color.clone().unwrap_or_else(|| "Every colour".into());
            egui::ComboBox::from_id_salt("marker-colour-filter").selected_text(label).show_ui(ui, |ui| {
                if ui.selectable_label(self.markers.color.is_none(), "Every colour").clicked() {
                    self.markers.color = None;
                }
                for c in MARKER_COLORS {
                    if ui
                        .selectable_label(
                            self.markers.color.as_deref() == Some(c),
                            RichText::new(c).color(swatch(Some(c))),
                        )
                        .clicked()
                    {
                        self.markers.color = Some(c.to_string());
                    }
                }
            });
            ui.selectable_value(&mut self.markers.scope, Scope::All, "All");
            ui.selectable_value(&mut self.markers.scope, Scope::Sequence, "Sequence");
            ui.selectable_value(&mut self.markers.scope, Scope::Clips, "Clips");
            ui.label(RichText::new(format!("{} of {}", shown.len(), all.len())).small().color(theme::MUTED));
        });
        ui.separator();
        if all.is_empty() {
            ui.label(RichText::new("No markers. M adds one at the playhead.").color(theme::MUTED));
            return;
        }
        let tc = p.timecode();
        let rate = p.frame_rate;
        egui::Grid::new("markers").num_columns(6).striped(true).spacing([8.0, 4.0]).show(ui, |ui| {
            for r in shown {
                let colour = r.color.clone().unwrap_or_else(|| "green".into());
                egui::ComboBox::from_id_salt(("marker-colour", r.id.as_str()))
                    .selected_text(RichText::new(&colour).color(swatch(Some(&colour))))
                    .width(64.0)
                    .show_ui(ui, |ui| {
                        for c in MARKER_COLORS {
                            if ui.selectable_label(c == colour, RichText::new(c).color(swatch(Some(c)))).clicked() {
                                let patch = MarkerPatch { color: Some(c.to_string()), ..Default::default() };
                                self.pending.push(Command::EditMarker(r.id.clone(), Some(Box::new(patch))));
                            }
                        }
                    });
                let editing = self.markers.editing.as_ref().is_some_and(|e| e.0 == r.id);
                if editing {
                    let mut save = false;
                    let mut cancel = false;
                    ui.vertical(|ui| {
                        let (_, name, note) = self.markers.editing.as_mut().expect("editing");
                        let l = ui.label(RichText::new("Name").small());
                        let mut name = Limited(name, MARKER_NAME_LIMIT);
                        let field = egui::TextEdit::singleline(&mut name).desired_width(140.0);
                        let r = ui.add(field).labelled_by(l.id);
                        field_limit(ui.ctx(), r.id, MARKER_NAME_LIMIT);
                        save |= r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                        let l = ui.label(RichText::new("Note").small());
                        let mut note = Limited(note, MARKER_NOTE_LIMIT);
                        let field = egui::TextEdit::multiline(&mut note).desired_rows(2).desired_width(140.0);
                        let r = ui.add(field).labelled_by(l.id);
                        field_limit(ui.ctx(), r.id, MARKER_NOTE_LIMIT);
                        ui.horizontal(|ui| {
                            save |= ui.small_button("Save").clicked();
                            cancel |= ui.small_button("Cancel").clicked();
                        });
                    });
                    if save {
                        // (The fields stay until it is saved.)
                        self.take_marker_texts();
                        if self.marker_typed().is_none() {
                            self.markers.edit_on(None);
                        }
                    } else if cancel {
                        self.markers.edit_on(None);
                    }
                } else {
                    let resp = ui.add(
                        egui::Label::new(if r.name.is_empty() { "(unnamed)" } else { r.name.as_str() })
                            .sense(egui::Sense::click()),
                    );
                    if resp.on_hover_text("Double-click to rename or add a note").double_clicked() {
                        self.take_marker_texts();
                        let row = (r.id.clone(), r.name.clone(), r.note.clone().unwrap_or_default());
                        self.markers.from = Some(row.clone());
                        self.markers.edit_on(Some(row));
                    }
                }
                if ui.link(RichText::new(tc.label(r.at)).monospace()).on_hover_text("Go to the marker").clicked() {
                    self.pending.push(Command::Seek(r.at));
                }
                ui.label(RichText::new(if r.clip.is_some() { "clip" } else { "sequence" }).small().color(theme::MUTED));
                let mut frames = r.duration.map_or(0, |d| rate.frame_round(d));
                let resp = ui.add(egui::DragValue::new(&mut frames).range(0..=86_400).by_hand(ui, " fr").speed(0.2));
                if resp.drag_stopped() || (resp.changed() && !resp.dragged()) {
                    let patch = MarkerPatch { duration: Some(rate.frames(frames)), ..Default::default() };
                    self.pending.push(Command::EditMarker(r.id.clone(), Some(Box::new(patch))));
                }
                if ui.small_button("x").on_hover_text("Remove the marker").clicked() {
                    self.pending.push(Command::EditMarker(r.id.clone(), None));
                }
                ui.end_row();
                if let Some(note) = &r.note
                    && !note.is_empty()
                {
                    ui.label("");
                    ui.label(RichText::new(note).small().color(theme::MUTED));
                    ui.end_row();
                }
            }
        });
    }
}
