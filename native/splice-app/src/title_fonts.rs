//! Choosing a title's typeface: every font family on the computer (and the bundled ones, first),
//! searched by name, each name drawn in its own face once a thread of its own has drawn it; the
//! styles the family has; and which families a project names that are not here.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

use egui::{RichText, TextureHandle, Ui, vec2};
use splice_engine::fonts::{self, FaceStyle, Library};
use splice_engine::plan::{Align, TitleLook, TitlePlan, TitleStyle};
use splice_model::Project;
use splice_model::edit::caption_style::caption_style;
use splice_model::edit::titles::{StyleOf, TITLE_FONTS, TitlePatch};
use splice_model::schema::ClipKind;

use crate::system_clipboard::{Limited, field_limit};
use crate::theme;

/// A sample's height in points, and the widest shown.
const SAMPLE: f32 = 18.0;
const SAMPLE_W: f32 = 170.0;
/// Samples kept.
const SAMPLES: usize = 400;
/// The letters of a family's name shown (a font can call itself anything).
const NAME: usize = 40;

/// What is said until the computer's fonts have been read.
const READING: &str = "Reading this computer's fonts…";

/// A menu's width: in a narrow panel no more than there is.
fn width(ui: &Ui) -> f32 {
    ui.available_width().clamp(60.0, 160.0)
}

/// A family and the interface's scale to draw it for.
type Asked = (String, f32);
type Drawn = (String, Option<egui::ColorImage>);

/// Family names drawn in their own faces.
#[derive(Default)]
struct Samples {
    /// `None`: asked for, or there is nothing to show.
    made: HashMap<String, Option<TextureHandle>>,
    worker: Option<(Sender<Asked>, Receiver<Drawn>)>,
}

impl Samples {
    fn get(&mut self, ctx: &egui::Context, family: &str) -> Option<&TextureHandle> {
        let (ask, _) = self.worker.get_or_insert_with(|| {
            let (ask, asked) = channel::<Asked>();
            let (give, given) = channel();
            let ctx = ctx.clone();
            // It ends with the picker, whose sender it reads.
            let run = move || {
                for (family, scale) in asked {
                    let image = sample(&family, scale);
                    if give.send((family, image)).is_err() {
                        return;
                    }
                    ctx.request_repaint();
                }
            };
            if let Err(e) = std::thread::Builder::new().name("splice-samples".into()).spawn(run) {
                log::warn!("typefaces are listed without samples: {e}");
            }
            (ask, given)
        });
        if !self.made.contains_key(family) {
            if self.made.len() >= SAMPLES {
                self.made.clear();
            }
            let _ = ask.send((family.to_string(), ctx.pixels_per_point()));
            self.made.insert(family.to_string(), None);
        }
        self.made.get(family).and_then(Option::as_ref)
    }

    fn take(&mut self, ctx: &egui::Context) {
        let Some((_, given)) = &self.worker else { return };
        for (family, image) in given.try_iter() {
            let made = image.map(|i| ctx.load_texture("typeface", i, egui::TextureOptions::LINEAR));
            self.made.insert(family, made);
        }
    }
}

/// A family's name in its own face, white, `scale` pixels to the point.
fn sample(family: &str, scale: f32) -> Option<egui::ColorImage> {
    let h = (SAMPLE * scale).round().max(1.0) as u32;
    let style = TitleStyle {
        text: family.chars().take(NAME).collect(),
        font: family.to_string(),
        size: 72.0,
        color: [255; 3],
        x: 0.0,
        y: 50.0,
        align: Align::Left,
        stroke_width: 0.0,
        stroke_color: [0; 3],
    };
    let look = TitleLook { shadow: None, ..Default::default() };
    let plan = TitlePlan { style, look, detail: 1, framed: false, caption: None };
    let i = splice_engine::title::render_plan(&plan, h, h, Duration::ZERO)?;
    if i.faults.unreadable.is_some() || i.faults.waiting {
        return None;
    }
    let (w, h) = ((i.width as usize).min((SAMPLE_W * scale) as usize), i.height as usize);
    let row = |y: usize| &i.rgba[y * i.width as usize * 4..][..w * 4];
    let cut: Vec<u8> = (0..h).flat_map(row).copied().collect();
    Some(egui::ColorImage::from_rgba_unmultiplied([w, h], &cut))
}

/// The typeface list's state.
#[derive(Default)]
pub struct FontPicker {
    pub search: String,
    samples: Samples,
}

impl FontPicker {
    /// The computer's fonts, or until they are read the bundled ones.
    fn library() -> Arc<Library> {
        fonts::fonts().ready().unwrap_or_else(fonts::bundled)
    }

    /// Says in a list of styles that it is not all of them yet.
    pub fn still_reading(ui: &mut Ui) {
        if fonts::fonts().ready().is_none() {
            ui.label(RichText::new(READING).small().color(theme::MUTED));
            ui.ctx().request_repaint_after(Duration::from_millis(100));
        }
    }

    /// The weights a family has.
    pub fn weights(family: &str) -> Vec<u16> {
        let library = FontPicker::library();
        let own = library.family(family);
        let mut all: Vec<u16> = own.map_or(&[][..], |f| &f.styles).iter().map(|s| s.weight).collect();
        all.dedup();
        all
    }

    /// The rows that choose a title's family and style, and what is drawn instead of a family
    /// that is not here.
    pub fn rows(&mut self, ui: &mut Ui, style: StyleOf<'_>, patches: &mut Vec<TitlePatch>) {
        fonts::fonts().start();
        let library = fonts::fonts().ready();
        self.samples.take(ui.ctx());
        let family = style.family();
        let l = ui.label("Typeface");
        let r = egui::ComboBox::from_id_salt("title-font")
            .selected_text(short(family))
            .width(width(ui))
            .truncate()
            .height(360.0)
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .show_ui(ui, |ui| {
                if let Some(f) = self.list(ui, library.as_deref(), family) {
                    patches.push(TitlePatch { font: Some(f), ..Default::default() });
                    ui.close();
                }
            });
        if r.response.clicked() {
            self.search.clear();
        }
        r.response.labelled_by(l.id);
        ui.end_row();

        let want = FaceStyle {
            weight: style.number("fontWeight").round() as u16,
            italic: style.choice("fontStyle") == "italic",
        };
        let here = library.as_deref().and_then(|l| l.family(family));
        let bundled = fonts::bundled();
        let l = ui.label("Style");
        let face = egui::ComboBox::from_id_salt("title-face").selected_text(want.name()).width(width(ui)).truncate();
        let r = face.show_ui(ui, |ui| {
            FontPicker::still_reading(ui);
            for s in here.or(bundled.family(family)).map_or(&[][..], |f| &f.styles) {
                if ui.selectable_label(*s == want, s.name()).clicked() && *s != want {
                    let more = vec![
                        ("fontWeight", s.weight.into()),
                        ("fontStyle", if s.italic { "italic" } else { "normal" }.into()),
                    ];
                    patches.push(TitlePatch { more, ..Default::default() });
                }
            }
        });
        r.response.labelled_by(l.id);
        ui.end_row();

        let own = TITLE_FONTS.contains(&family);
        let said = match (&library, here) {
            (None, _) if !own => {
                ui.ctx().request_repaint_after(Duration::from_millis(100));
                Some(READING.to_string())
            }
            (Some(_), None) => Some(format!(
                "{} is not on this computer: the picture draws it in {}. The project keeps the name.",
                short(family),
                TITLE_FONTS[0]
            )),
            (Some(l), Some(_)) => l
                .drawn(family, want)
                .filter(|d| *d != want)
                .map(|d| format!("{} has no {}: its {} is drawn.", short(family), want.name(), d.name())),
            _ => None,
        };
        if let Some(said) = said {
            ui.label("");
            ui.add(egui::Label::new(RichText::new(said).small().color(theme::WARN)).wrap());
            ui.end_row();
        }
    }

    /// The searchable list; the family chosen.
    fn list(&mut self, ui: &mut Ui, library: Option<&Library>, now: &str) -> Option<String> {
        ui.set_min_width(360.0);
        let mut search = Limited(&mut self.search, NAME);
        let field = egui::TextEdit::singleline(&mut search).hint_text("Search typefaces");
        let r = ui.add(field.desired_width(f32::INFINITY));
        field_limit(ui.ctx(), r.id, NAME);
        r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::TextInput, true, "Search typefaces"));
        if ui.memory(|m| m.focused().is_none()) {
            r.request_focus();
        }
        let names: Vec<&str> = match library {
            Some(l) => l.families().iter().map(|f| f.name.as_str()).collect(),
            None => TITLE_FONTS.to_vec(),
        };
        let words = self.search.to_lowercase();
        let found: Vec<&str> = names
            .into_iter()
            .filter(|n| {
                let n = n.to_lowercase();
                words.split_whitespace().all(|w| n.contains(w))
            })
            .collect();
        if library.is_none() {
            ui.label(RichText::new(READING).small().color(theme::MUTED));
            ui.ctx().request_repaint_after(Duration::from_millis(100));
        } else if found.is_empty() {
            ui.label(RichText::new("No typeface of that name is on this computer.").small().color(theme::MUTED));
        }
        let mut chosen = None;
        let height = ui.spacing().interact_size.y;
        egui::ScrollArea::vertical().max_height(300.0).auto_shrink([false, true]).show_rows(
            ui,
            height,
            found.len(),
            |ui, rows| {
                for name in &found[rows] {
                    ui.horizontal(|ui| {
                        let r = ui
                            .allocate_ui_with_layout(
                                vec2(170.0, height),
                                egui::Layout::left_to_right(egui::Align::Center),
                                |ui| {
                                    ui.set_min_width(170.0);
                                    ui.add(egui::Button::selectable(*name == now, short(name)).truncate())
                                },
                            )
                            .inner;
                        if r.clicked() {
                            chosen = Some(name.to_string());
                        }
                        if let Some(t) = self.samples.get(ui.ctx(), name) {
                            let size = t.size_vec2() / ui.ctx().pixels_per_point();
                            ui.add(egui::Image::new((t.id(), size)).tint(ui.visuals().text_color()));
                        }
                    });
                }
            },
        );
        chosen.filter(|c| c != now)
    }
}

/// A family's name, short enough to show.
fn short(name: &str) -> String {
    let mut s: String = name.chars().take(NAME).collect();
    if s.len() < name.len() {
        s.push('…');
    }
    s
}

/// The typefaces a project's titles name (its nested sequences' too), and with `captions` its
/// captions, that are not on this computer. `None`: it names some, and the computer's are still
/// being read.
pub fn missing(p: &Project, captions: bool) -> Option<BTreeSet<String>> {
    let mut named = BTreeSet::new();
    names(p, &mut named);
    if captions && p.captions.iter().flatten().next().is_some() {
        named.insert(StyleOf::map(&caption_style(p)).family().to_string());
    }
    named.retain(|n| !TITLE_FONTS.contains(&n.as_str()));
    if !named.is_empty() {
        fonts::fonts().start();
        let l = fonts::fonts().ready()?;
        named.retain(|n| l.family(n).is_none());
    }
    Some(named)
}

fn names(p: &Project, out: &mut BTreeSet<String>) {
    out.extend(p.clips.iter().filter(|c| c.kind == ClipKind::Title).map(|c| StyleOf::clip(c).family().to_string()));
    for m in &p.media {
        if let Some(n) = &m.nested_project {
            names(n, out);
        }
    }
}

/// Says in the export dialog which titles, and burned captions, will not be drawn in their own
/// typeface.
pub(crate) fn export_warning(ui: &mut Ui, p: &Project, captions: bool) {
    let Some(missing) = missing(p, captions) else {
        ui.ctx().request_repaint_after(Duration::from_millis(100));
        ui.colored_label(
            theme::WARN,
            "Reading this computer's fonts: whether it has the typefaces of the titles is not known yet. \
             An export waits for them.",
        );
        return;
    };
    if missing.is_empty() {
        return;
    }
    let shown: Vec<String> = missing.iter().take(5).map(|n| short(n)).collect();
    let more = if missing.len() > 5 { format!(" and {} more", missing.len() - 5) } else { String::new() };
    ui.colored_label(
        theme::WARN,
        format!(
            "Titles{} use typefaces that are not on this computer: {}{more}. They are drawn in {}.",
            if captions { " or captions" } else { "" },
            shown.join(", "),
            TITLE_FONTS[0]
        ),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typefaces_of_titles_in_nested_sequences_are_named_too() {
        let of = |font: &str, media: serde_json::Value| {
            serde_json::json!({"name": "p", "width": 320, "height": 180, "fps": 25, "media": media, "clips": [
                {"id": "t", "mediaId": null, "type": "title", "track": 1, "start": 0, "duration": 1, "in": 0, "title": "A",
                    "titleStyle": {"fontFamily": font}}]})
        };
        let nest = |inner| serde_json::json!([{"id": "n", "name": "Nest", "src": "", "type": "video", "duration": 1, "nestedProject": inner}]);
        let p = of("Outer Face", nest(of("Middle Face", nest(of("Inner Face", serde_json::json!([]))))));
        let p = splice_model::migrate::open_any(&p.to_string()).unwrap().project;
        let mut found = BTreeSet::new();
        names(&p, &mut found);
        assert_eq!(found.into_iter().collect::<Vec<_>>(), ["Inner Face", "Middle Face", "Outer Face"]);
    }
}
