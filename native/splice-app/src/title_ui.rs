//! The inspector's Title section (`inspector.js`, a title clip): its text, typeface, size,
//! anchor, alignment, outline and colours, each change one edit through
//! [`splice_model::edit::titles::set_title`]; its opacity is the inspector's own row. A number is
//! committed when its drag or typing ends, a colour when the pointer is let go. The title and
//! action safe areas can be shown on the program monitor.

use egui::{Color32, Rect, RichText, Stroke, Ui};
use splice_model::edit::titles::{self, TitlePatch};
use splice_model::schema::Clip;

use crate::app::SpliceApp;
use crate::commands::Command;
use crate::system_clipboard::{Limited, field_limit};
use crate::theme;

/// The Title section's edit buffer (one title's; reset with the inspector's).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TitleBuffer {
    /// The text being typed.
    pub text: Option<String>,
    /// A number being dragged or typed: its field and value so far.
    pub number: Option<(&'static str, f64)>,
    /// A colour being picked: `strokeColor` or `color`, and the colour so far.
    pub colour: Option<(&'static str, [u8; 3])>,
}

fn hex(c: [u8; 3]) -> String {
    format!("#{:02x}{:02x}{:02x}", c[0], c[1], c[2])
}

fn rgb(s: Option<&str>, default: [u8; 3]) -> [u8; 3] {
    s.and_then(|s| Color32::from_hex(s).ok()).map_or(default, |c| [c.r(), c.g(), c.b()])
}

/// A number field of the title style: key, label, default, range, step, suffix.
type Field = (&'static str, &'static str, f64, (f64, f64), f64, &'static str);

const NUMBERS: [Field; 4] = [
    ("fontSize", "Size", 8.0, titles::TITLE_SIZE, 0.5, " %"),
    ("x", "Horizontal anchor", 50.0, titles::TITLE_ANCHOR, 1.0, " %"),
    ("y", "Vertical", 78.0, titles::TITLE_ANCHOR, 1.0, " %"),
    ("strokeWidth", "Outline", 0.0, titles::TITLE_OUTLINE, 0.5, " px"),
];

fn patch_number(key: &str, v: f64) -> TitlePatch {
    let mut p = TitlePatch::default();
    match key {
        "fontSize" => p.size = Some(v),
        "x" => p.x = Some(v),
        "y" => p.y = Some(v),
        _ => p.stroke_width = Some(v),
    }
    p
}

impl SpliceApp {
    /// The Title section for title `clip`.
    pub(crate) fn title_ui(&mut self, ui: &mut Ui, clip: &Clip) {
        let style = clip.title_style.as_ref().and_then(|v| v.as_object()).cloned().unwrap_or_default();
        let text_of = |k: &str| style.get(k).and_then(|v| v.as_str()).map(str::to_string);
        let num_of = |k: &str, d: f64| style.get(k).and_then(|v| v.as_f64()).filter(|v| v.is_finite()).unwrap_or(d);
        let mut patches: Vec<TitlePatch> = Vec::new();
        ui.add_space(6.0);
        ui.label(RichText::new("Title").strong());
        ui.checkbox(&mut self.safe_areas, "Show title and action safe areas");
        egui::Grid::new("title-style").num_columns(2).spacing([10.0, 6.0]).show(ui, |ui| {
            let l = ui.label("Text");
            let saved = clip.title.clone().unwrap_or_default();
            let mut text = self.inspector.title.text.clone().unwrap_or_else(|| saved.clone());
            let r = ui
                .add(
                    egui::TextEdit::multiline(&mut Limited(&mut text, titles::TITLE_TEXT_LIMIT))
                        .desired_rows(2)
                        .desired_width(220.0),
                )
                .labelled_by(l.id);
            field_limit(ui.ctx(), r.id, titles::TITLE_TEXT_LIMIT);
            if r.changed() {
                self.inspector.title.text = Some(text.clone());
            }
            if r.lost_focus()
                && let Some(t) = self.inspector.title.text.take()
                && t != saved
            {
                patches.push(TitlePatch { text: Some(t), ..Default::default() });
            }
            ui.end_row();

            let l = ui.label("Typeface");
            let font = text_of("fontFamily").unwrap_or_else(|| titles::TITLE_FONTS[0].to_string());
            let mut fonts: Vec<String> = titles::TITLE_FONTS.iter().map(|f| f.to_string()).collect();
            if !fonts.contains(&font) {
                fonts.insert(0, font.clone());
            }
            let r = egui::ComboBox::from_id_salt("title-font").selected_text(&font).show_ui(ui, |ui| {
                for f in &fonts {
                    if ui.selectable_label(*f == font, f).clicked() && *f != font {
                        patches.push(TitlePatch { font: Some(f.clone()), ..Default::default() });
                    }
                }
            });
            r.response.labelled_by(l.id);
            ui.end_row();
            if !splice_engine::title::has_font(&font) {
                ui.label("");
                ui.add(
                    egui::Label::new(
                        RichText::new(format!("{font} is not bundled: the picture draws it in DM Sans."))
                            .small()
                            .color(theme::WARN),
                    )
                    .wrap(),
                );
                ui.end_row();
            }

            for (key, label, default, (low, high), step, suffix) in NUMBERS {
                let l = ui.label(label);
                let saved = num_of(key, default);
                let mut v = self.inspector.title.number.filter(|(k, _)| *k == key).map_or(saved, |(_, v)| v);
                let r = ui
                    .add(egui::DragValue::new(&mut v).range(low..=high).speed(step).max_decimals(2).suffix(suffix))
                    .labelled_by(l.id);
                if r.changed() {
                    self.inspector.title.number = Some((key, v));
                }
                if (r.drag_stopped() || r.lost_focus() || (r.changed() && !r.dragged() && !r.has_focus()))
                    && let Some((_, v)) = self.inspector.title.number.take_if(|(k, _)| *k == key)
                    && (v - saved).abs() > 1e-9
                {
                    patches.push(patch_number(key, v));
                }
                ui.end_row();
                if key == "y" {
                    let l = ui.label("Text alignment");
                    let align = text_of("align").unwrap_or_else(|| "center".into());
                    let r = egui::ComboBox::from_id_salt("title-align").selected_text(&align).show_ui(ui, |ui| {
                        for a in titles::TITLE_ALIGNS {
                            if ui.selectable_label(a == align, a).clicked() && a != align {
                                patches.push(TitlePatch { align: Some(a.to_string()), ..Default::default() });
                            }
                        }
                    });
                    r.response.labelled_by(l.id);
                    ui.end_row();
                }
            }

            for (key, label, default) in
                [("strokeColor", "Outline color", [0, 0, 0]), ("color", "Text color", [255, 255, 255])]
            {
                let l = ui.label(label);
                let saved = rgb(text_of(key).as_deref(), default);
                let mut c = self.inspector.title.colour.filter(|(k, _)| *k == key).map_or(saved, |(_, c)| c);
                let r = egui::color_picker::color_edit_button_srgb(ui, &mut c).labelled_by(l.id);
                let r = r.on_hover_text(hex(c));
                if r.changed() || c != saved {
                    self.inspector.title.colour = Some((key, c));
                }
                // Committed when the pointer is let go (a drag in the picker is one edit).
                if self.inspector.title.colour.is_some_and(|(k, c)| k == key && c != saved)
                    && !ui.input(|i| i.pointer.any_down())
                    && let Some((_, c)) = self.inspector.title.colour.take()
                {
                    let mut p = TitlePatch::default();
                    if key == "color" {
                        p.color = Some(hex(c));
                    } else {
                        p.stroke_color = Some(hex(c));
                    }
                    patches.push(p);
                }
                ui.end_row();
            }
        });
        for p in patches {
            self.pending.push(Command::SetTitle(clip.id.clone(), Box::new(p)));
        }
    }

    /// The title (80 %) and action (90 %) safe areas over the program picture `rect`.
    pub(crate) fn safe_area_overlay(&self, ui: &Ui, rect: Rect) {
        if !self.safe_areas {
            return;
        }
        let painter = ui.painter().with_clip_rect(rect);
        for (share, alpha) in [(0.9, 150), (0.8, 110)] {
            let r = Rect::from_center_size(rect.center(), rect.size() * share);
            painter.rect_stroke(r, 0.0, Stroke::new(1.0, Color32::from_white_alpha(alpha)), egui::StrokeKind::Inside);
        }
    }
}
