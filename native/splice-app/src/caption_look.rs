//! How the captions look in the picture: the Captions panel's rows for the project's caption
//! style ([`splice_model::edit::caption_style`]), which are a title's (typeface, size, colours,
//! outline, shadow, box, the built-in and saved looks) and the captions' own (the edge they
//! stand at, how far from it, and the characters of a line). Every change is one edit.

use egui::Ui;
use splice_model::edit::caption_style::{CAPTION_STYLE, PLACES, caption_style};
use splice_model::edit::titles::{StyleOf, TitlePatch};

use crate::app::SpliceApp;
use crate::commands::Command;
use crate::title_ui::{Field, TYPE};

const OWN: [Field; 2] =
    [("captionMargin", "From the edge", 0.5, " %"), ("captionChars", "Characters a line, at most", 1.0, "")];

impl SpliceApp {
    /// The captions' look, folded away until it is wanted.
    pub(crate) fn caption_look_ui(&mut self, ui: &mut Ui) {
        egui::CollapsingHeader::new("Look of the captions").id_salt("caption-look").show(ui, |ui| {
            // (The rows are the inspector's, which can be on screen beside them.)
            std::mem::swap(&mut self.inspector.title, &mut self.captions.look);
            self.caption_look_rows(ui);
            std::mem::swap(&mut self.inspector.title, &mut self.captions.look);
        });
    }

    fn caption_look_rows(&mut self, ui: &mut Ui) {
        let project = self.doc.project().clone();
        let stored = caption_style(&project);
        let style = StyleOf::map(&stored);
        let mut patches: Vec<TitlePatch> = Vec::new();
        ui.horizontal(|ui| {
            let hint = "Put a whole look on the captions; where they stand and their line length stay";
            if let Some(look) = self.looks_menu(ui, &[], hint) {
                patches.push(TitlePatch::look(&look));
            }
            let own = project.extra.contains_key(CAPTION_STYLE);
            let reset = ui.add_enabled(own, egui::Button::new("Reset look"));
            if reset.on_hover_text("White in a dark box at the bottom").clicked() {
                self.pending.push(Command::CaptionStyle(None));
            }
        });
        egui::Grid::new("caption-look").num_columns(2).spacing([10.0, 6.0]).show(ui, |ui| {
            let l = ui.label("Place");
            let name = |p: &str| if p == PLACES[0] { "Bottom" } else { "Top" };
            let now = style.choice("captionPlace");
            let r = egui::ComboBox::from_id_salt("caption-place").selected_text(name(now)).show_ui(ui, |ui| {
                for p in PLACES {
                    if ui.selectable_label(p == now, name(p)).clicked() && p != now {
                        patches.push(TitlePatch::one("captionPlace", p));
                    }
                }
            });
            r.response.labelled_by(l.id);
            ui.end_row();
            self.style_rows(ui, style, &OWN, &mut patches);
            self.titles.fonts.rows(ui, style, &mut patches);
            let rows: Vec<Field> = TYPE.into_iter().filter(|f| !matches!(f.0, "x" | "y")).collect();
            self.style_rows(ui, style, &rows, &mut patches);
            self.look_rows(ui, style, &mut patches);
        });
        for p in patches {
            self.pending.push(Command::CaptionStyle(Some(Box::new(p))));
        }
    }
}
