//! The inspector's Title section (`inspector.js`, a title clip): its text, look
//! ([`crate::title_looks`]), typeface ([`crate::title_fonts`]), size, spacing, anchor, alignment,
//! outline, shadow, box and colours, each change one edit through
//! [`splice_model::edit::titles::set_title`]; its opacity and transform are the inspector's own
//! rows. A number is committed when its drag or typing ends, a colour when the pointer is let
//! go. The title and action safe areas can be shown on the program monitor.

use egui::{Color32, Rect, RichText, Stroke, Ui};
use splice_model::edit::titles::{self, Rule, StyleOf, TitlePatch};
use splice_model::schema::Clip;

use crate::app::SpliceApp;
use crate::commands::Command;
use crate::number::ByHand as _;
use crate::system_clipboard::{Limited, field_limit};

/// The Title section's edit buffer (one title's; reset with the inspector's).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TitleBuffer {
    /// The text being typed.
    pub text: Option<String>,
    /// A number being dragged or typed: its field and value so far.
    pub number: Option<(&'static str, f64)>,
    /// A colour being picked: its key of the style, and the colour so far.
    pub colour: Option<(&'static str, [u8; 3])>,
    /// The lines' own styles, one of them being dragged or typed.
    pub lines: Option<Vec<titles::LineStyle>>,
}

fn hex(c: [u8; 3]) -> String {
    format!("#{:02x}{:02x}{:02x}", c[0], c[1], c[2])
}

fn rgb(s: &str) -> [u8; 3] {
    Color32::from_hex(s).map_or([0; 3], |c| [c.r(), c.g(), c.b()])
}

/// What the safe areas' switches say.
pub const SAFE_AREAS: &str = "Show title and action safe areas";

/// The reference's shadow offset, pixels.
const SHADOW: f64 = 3.0;

/// A row of the style: its key, label, a number's step and suffix.
pub(crate) type Field = (&'static str, &'static str, f64, &'static str);

pub(crate) const TYPE: [Field; 5] = [
    ("fontSize", "Size", 0.5, " %"),
    ("letterSpacing", "Letter spacing", 0.5, " %"),
    ("lineSpacing", "Line spacing", 1.0, " %"),
    ("x", "Horizontal anchor", 1.0, " %"),
    ("y", "Vertical anchor", 1.0, " %"),
];
const FILL: [Field; 3] = [
    ("color", "Text color", 0.0, ""),
    ("strokeWidth", "Outline", 0.5, " px"),
    ("strokeColor", "Outline color", 0.0, ""),
];
const SHADOWS: [Field; 5] = [
    ("shadowColor", "Shadow color", 0.0, ""),
    ("shadowOpacity", "Shadow opacity", 1.0, " %"),
    ("shadowX", "Shadow right", 0.1, " %"),
    ("shadowY", "Shadow down", 0.1, " %"),
    ("shadowBlur", "Shadow softness", 0.1, " %"),
];
const BOX: [Field; 4] = [
    ("boxColor", "Box color", 0.0, ""),
    ("boxOpacity", "Box opacity", 1.0, " %"),
    ("boxPadding", "Box padding", 0.1, " %"),
    ("boxRadius", "Box corners", 0.1, " %"),
];

impl SpliceApp {
    /// The Title section for title `clip`.
    pub(crate) fn title_ui(&mut self, ui: &mut Ui, clip: &Clip) {
        let style = StyleOf::clip(clip);
        let mut patches: Vec<TitlePatch> = Vec::new();
        ui.add_space(6.0);
        ui.label(RichText::new("Title").strong());
        ui.checkbox(&mut self.safe_areas, SAFE_AREAS);
        self.looks_row(ui, clip);
        egui::Grid::new("title-style").num_columns(2).spacing([10.0, 6.0]).show(ui, |ui| {
            let saved = clip.title.clone().unwrap_or_default();
            let limit = crate::roll_ui::text_limit(style);
            if !self.field_rows(ui, &saved, style, limit, &mut patches) {
                let l = ui.label("Text");
                let mut text = self.inspector.title.text.clone().unwrap_or_else(|| saved.clone());
                let id = ui.make_persistent_id("title-text-field");
                let tabs = style.choice("motion") == "roll";
                if style.choice("motion") != titles::MOTIONS[0] {
                    self.roll_keys(ui, id);
                }
                let r = ui.vertical(|ui| {
                    let area = egui::ScrollArea::vertical().id_salt("title-text").max_height(170.0);
                    let r = area.show(ui, |ui| {
                        ui.add(
                            egui::TextEdit::multiline(&mut Limited(&mut text, limit))
                                .id(id)
                                .lock_focus(tabs)
                                .desired_rows(2)
                                .desired_width(ui.available_width().clamp(80.0, 220.0)),
                        )
                    });
                    self.title_text_file(ui, clip, style);
                    r.inner
                });
                let r = r.inner.labelled_by(l.id);
                field_limit(ui.ctx(), r.id, limit);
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
            }

            self.motion_rows(ui, clip, style, &mut patches);
            self.titles.fonts.rows(ui, style, &mut patches);
            // (A roll has no height of its own, a crawl no place across.)
            let idle = match style.choice("motion") {
                "none" => "",
                "roll" => "y",
                _ => "x",
            };
            let rows: Vec<Field> = TYPE.into_iter().filter(|f| f.0 != idle).collect();
            self.style_rows(ui, style, &rows, &mut patches);
            self.line_rows(ui, &saved, style, &mut patches);
            self.look_rows(ui, style, &mut patches);
        });
        for p in patches {
            self.pending.push(Command::SetTitle(clip.id.clone(), Box::new(p)));
        }
    }

    /// The rows for the alignment, the fill, the outline, the shadow and the box.
    pub(crate) fn look_rows(&mut self, ui: &mut Ui, style: StyleOf<'_>, patches: &mut Vec<TitlePatch>) {
        let l = ui.label("Text alignment");
        let align = style.choice("align");
        let r = egui::ComboBox::from_id_salt("title-align").selected_text(align).show_ui(ui, |ui| {
            for a in titles::TITLE_ALIGNS {
                if ui.selectable_label(a == align, a).clicked() && a != align {
                    patches.push(TitlePatch::one("align", a));
                }
            }
        });
        r.response.labelled_by(l.id);
        ui.end_row();
        self.style_rows(ui, style, &FILL, patches);
        for (key, label, rows) in [("shadow", "Shadow", &SHADOWS[..]), ("box", "Box", &BOX[..])] {
            let l = ui.label(label);
            let mut on = style.flag(key);
            if ui.checkbox(&mut on, "").labelled_by(l.id).changed() {
                patches.push(TitlePatch::one(key, on));
            }
            ui.end_row();
            if on {
                self.style_rows(ui, style, rows, patches);
            }
        }
    }

    /// Rows for numbers and colours of the style.
    pub(crate) fn style_rows(
        &mut self,
        ui: &mut Ui,
        style: StyleOf<'_>,
        rows: &[Field],
        patches: &mut Vec<TitlePatch>,
    ) {
        let height = f64::from(self.doc.project().height.max(1));
        for &(key, label, step, suffix) in rows {
            let l = ui.label(label);
            match titles::rule(key) {
                Some(Rule::Number(low, high, _)) => {
                    let saved = style.number_or_none(key).unwrap_or(SHADOW * 100.0 / height);
                    let mut v = self.inspector.title.number.filter(|(k, _)| *k == key).map_or(saved, |(_, v)| v);
                    let r = ui
                        .add(
                            egui::DragValue::new(&mut v)
                                .range(low..=high)
                                .speed(step)
                                .max_decimals(2)
                                .by_hand(ui, suffix),
                        )
                        .labelled_by(l.id);
                    if r.changed() {
                        self.inspector.title.number = Some((key, v));
                    }
                    if (r.drag_stopped() || r.lost_focus() || (r.changed() && !r.dragged() && !r.has_focus()))
                        && let Some((_, v)) = self.inspector.title.number.take_if(|(k, _)| *k == key)
                        && (v - saved).abs() > 1e-9
                    {
                        patches.push(TitlePatch::one(key, v));
                    }
                }
                _ => {
                    let saved = rgb(style.colour(key));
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
                        patches.push(TitlePatch::one(key, hex(c)));
                    }
                }
            }
            ui.end_row();
        }
    }

    /// The title (80 %) and action (90 %) safe areas over the program picture `rect`.
    pub(crate) fn safe_area_overlay(&self, ui: &Ui, rect: Rect) {
        if !self.safe_areas {
            return;
        }
        let painter = ui.painter().with_clip_rect(rect);
        for (share, alpha) in [(0.9, 150), (crate::title_drag::TITLE_SAFE, 110)] {
            let r = Rect::from_center_size(rect.center(), rect.size() * share);
            painter.rect_stroke(r, 0.0, Stroke::new(1.0, Color32::from_white_alpha(alpha)), egui::StrokeKind::Inside);
        }
    }
}
