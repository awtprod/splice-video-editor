//! The lines of a title that have a size, a weight and a name of their own (`lines` of its
//! style): the inspector's rows for them, and for a title whose lines are named (a template:
//! name and role, title and subtitle) a field for each instead of one for the whole text.

use egui::Ui;
use splice_engine::fonts::FaceStyle;
use splice_model::edit::titles::{
    FIELD_NAME, LINE_SIZE, LineStyle, MOTIONS, StyleOf, TITLE_LINES, TitlePatch, lines_value,
};
use splice_model::validate::text_length;

use crate::app::SpliceApp;
use crate::number::ByHand as _;
use crate::system_clipboard::{Limited, field_limit};
use crate::title_fonts::FontPicker;

/// `text` in `n` fields: a line each, and the last has the rest.
fn fields(text: &str, n: usize) -> Vec<String> {
    let mut out: Vec<String> = text.splitn(n.max(1), '\n').map(String::from).collect();
    out.resize(n, String::new());
    out
}

/// The text of `fields` (without the lines of the empty ones at the end).
fn joined(mut fields: Vec<String>) -> String {
    while fields.last().is_some_and(String::is_empty) {
        fields.pop();
    }
    fields.join("\n")
}

/// What a field without a name is called.
fn numbered(i: usize) -> String {
    format!("Line {}", i + 1)
}

impl SpliceApp {
    /// A title's named fields; `false` when its lines have no names (its text is one field).
    pub(crate) fn field_rows(
        &mut self,
        ui: &mut Ui,
        saved: &str,
        style: StyleOf<'_>,
        limit: usize,
        patches: &mut Vec<TitlePatch>,
    ) -> bool {
        let lines = style.lines();
        if style.choice("motion") != MOTIONS[0] || lines.iter().all(|l| l.name.is_empty()) {
            return false;
        }
        for (i, line) in lines.iter().enumerate() {
            let name = if line.name.is_empty() { numbered(i) } else { line.name.clone() };
            let l = ui.label(name);
            let text = self.inspector.title.text.clone().unwrap_or_else(|| saved.to_string());
            let mut parts = fields(&text, lines.len());
            // What the others leave of it, and the ends of the lines.
            let others: usize = parts.iter().enumerate().filter(|p| p.0 != i).map(|p| text_length(p.1) + 1).sum();
            let limit = limit.saturating_sub(others);
            let mut typed = Limited(&mut parts[i], limit);
            let edit = if i + 1 == lines.len() {
                egui::TextEdit::multiline(&mut typed).desired_rows(1)
            } else {
                egui::TextEdit::singleline(&mut typed)
            };
            let r = ui.add(edit.desired_width(ui.available_width().clamp(80.0, 220.0))).labelled_by(l.id);
            field_limit(ui.ctx(), r.id, limit);
            if r.changed() {
                self.inspector.title.text = Some(joined(parts));
            }
            if r.lost_focus()
                && let Some(t) = self.inspector.title.text.take()
                && t != saved
            {
                patches.push(TitlePatch { text: Some(t), ..Default::default() });
            }
            ui.end_row();
        }
        true
    }

    /// The rows for the lines' own sizes, weights and names.
    pub(crate) fn line_rows(&mut self, ui: &mut Ui, text: &str, style: StyleOf<'_>, patches: &mut Vec<TitlePatch>) {
        // (A roll has its headings.)
        if style.choice("motion") != MOTIONS[0] {
            return;
        }
        let saved = style.lines();
        let written = text.split('\n').count().min(TITLE_LINES);
        let l = ui.label("Line styles");
        let mut on = !saved.is_empty();
        let r = ui.checkbox(&mut on, "").labelled_by(l.id);
        if r.on_hover_text("A size and weight for each line, and a name that makes it a field").changed() {
            let lines = if on { vec![LineStyle::default(); written] } else { Vec::new() };
            patches.push(TitlePatch::one("lines", lines_value(&lines)));
        }
        ui.end_row();
        let Some(last) = saved.last() else { return };
        let mut lines = self.inspector.title.lines.clone().unwrap_or_else(|| saved.clone());
        let named = saved.iter().any(|l| !l.name.is_empty());
        if !named {
            // (Those of the text that have none yet: they are as the last.)
            lines.resize(written.max(lines.len()), last.clone());
        }
        let (mut changed, mut done, mut gone, count) = (false, false, None, lines.len());
        for (i, line) in lines.iter_mut().enumerate() {
            let l = ui.label(numbered(i));
            ui.horizontal(|ui| {
                let size = egui::DragValue::new(&mut line.size).range(LINE_SIZE.0..=LINE_SIZE.1).speed(1.0);
                let r = ui.add(size.max_decimals(1).by_hand(ui, " %")).labelled_by(l.id);
                let r = r.on_hover_text("Its size, of the title's");
                changed |= r.changed();
                done |= r.drag_stopped() || r.lost_focus() || (r.changed() && !r.dragged() && !r.has_focus());
                let name = |w: Option<f64>| match w {
                    Some(w) => FaceStyle { weight: w.round() as u16, italic: false }.name(),
                    None => "Title's weight".into(),
                };
                let weights = FontPicker::weights(style.family()).into_iter().map(|w| Some(f64::from(w)));
                let r = egui::ComboBox::from_id_salt(("line-weight", i)).selected_text(name(line.weight)).show_ui(
                    ui,
                    |ui| {
                        FontPicker::still_reading(ui);
                        for w in std::iter::once(None).chain(weights) {
                            if ui.selectable_label(w == line.weight, name(w)).clicked() && w != line.weight {
                                line.weight = w;
                                (changed, done) = (true, true);
                            }
                        }
                    },
                );
                r.response.labelled_by(l.id);
            });
            ui.end_row();
            let l = ui.label(format!("Name of line {}", i + 1));
            ui.horizontal(|ui| {
                // (The same field when a first name puts more rows above it.)
                let id = egui::Id::unique(("title-line-name", i));
                let mut typed = Limited(&mut line.name, FIELD_NAME);
                let r = ui.add(egui::TextEdit::singleline(&mut typed).id(id).hint_text("None").desired_width(140.0));
                let r = r.labelled_by(l.id).on_hover_text("With a name, the line is a field of its own");
                field_limit(ui.ctx(), r.id, FIELD_NAME);
                changed |= r.changed();
                done |= r.lost_focus();
                if named && count > 1 {
                    let what = format!("Remove line {}", i + 1);
                    let r = ui.small_button("×").on_hover_text(format!("{what} and its text"));
                    r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &what));
                    if r.clicked() {
                        gone = Some(i);
                    }
                }
            });
            ui.end_row();
        }
        // (A title whose lines have no names has a row for every line of its text.)
        if named {
            ui.label("");
            let more = ui.add_enabled(count < TITLE_LINES, egui::Button::new("Add line"));
            if more.on_hover_text("One more field, for a line that looks as the last").clicked() {
                lines.push(LineStyle { name: String::new(), ..last.clone() });
                (changed, done) = (true, true);
            }
            ui.end_row();
        }
        let mut left = None;
        if let Some(i) = gone {
            // (What was being typed in a field was put in a change of its own above.)
            let typed = patches.iter().rev().find_map(|p| p.text.clone());
            let now = typed.as_deref().unwrap_or(text);
            let mut parts = fields(now, count);
            parts.remove(i);
            lines.remove(i);
            left = Some(joined(parts)).filter(|t| t != now);
            (changed, done) = (true, true);
        }
        if changed {
            self.inspector.title.lines = Some(lines);
        }
        if done && let Some(mut lines) = self.inspector.title.lines.take() {
            lines.iter_mut().for_each(|l| l.name = l.name.trim().to_string());
            if lines != saved {
                patches.push(TitlePatch { text: left, ..TitlePatch::one("lines", lines_value(&lines)) });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_text_is_filled_in_field_by_field() {
        assert_eq!(fields("Ada", 2), ["Ada", ""]);
        assert_eq!(fields("Ada\nEngineer\nLondon", 2), ["Ada", "Engineer\nLondon"], "the last has the rest");
        assert_eq!(joined(fields("Ada", 3)), "Ada", "no empty lines at the end");
        assert_eq!(joined(vec!["".into(), "Engineer".into()]), "\nEngineer", "but one before it stays");
        assert_eq!(joined(vec!["Ada".into(), "Engineer\n".into()]), "Ada\nEngineer\n", "a line being begun");
    }
}
