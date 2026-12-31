//! Looks for titles: a few that come with Splice and the ones the user has saved (in the
//! preferences, so that every project has them). A look is a `titleStyle`: the typeface, colours,
//! outline, shadow, box, spacing, alignment and anchor, without the text. Putting one on a title
//! is one edit through [`splice_model::edit::titles::set_title`]. A template is a look whose
//! lines have sizes, weights and names of their own ([`crate::title_lines`]).

use egui::{RichText, Ui};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value, json};
use splice_model::ClipId;
use splice_model::edit::titles::{TitlePatch, clean_style, is_motion};
use splice_model::schema::Clip;

use crate::app::SpliceApp;
use crate::commands::Command;
use crate::system_clipboard::{Limited, field_limit};

/// Saved looks at the most, and a name's letters.
pub const MAX_LOOKS: usize = 100;
pub const MAX_NAME: usize = 60;

/// A look the user has saved.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Look {
    pub name: String,
    pub style: Map<String, Value>,
}

/// The saved looks of a preferences file: the good ones, with their good values (one bad entry
/// must not cost the user the rest of the preferences).
pub fn read<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<Look>, D::Error> {
    let Value::Array(list) = Value::deserialize(d)? else { return Ok(Vec::new()) };
    let mut out: Vec<Look> = Vec::new();
    for look in list.into_iter().filter_map(|v| serde_json::from_value::<Look>(v).ok()) {
        let name = tidy(&look.name);
        if out.len() < MAX_LOOKS && !name.is_empty() && !out.iter().any(|l| l.name == name) {
            out.push(Look { name, style: clean_style(&look.style) });
        }
    }
    Ok(out)
}

pub(crate) fn tidy(name: &str) -> String {
    let name: String = name.trim().chars().filter(|c| !c.is_control()).take(MAX_NAME).collect();
    name.trim_end().to_string()
}

/// The looks that come with Splice.
pub fn built_in() -> [(&'static str, Map<String, Value>); 4] {
    let map = |v: Value| v.as_object().cloned().unwrap_or_default();
    [
        ("Plain", Map::new()),
        (
            "Lower third",
            map(json!({"fontWeight": 600, "fontSize": 5.5, "x": 10, "y": 84, "align": "left", "shadow": false,
                "box": true, "boxColor": "#101418", "boxOpacity": 80, "boxPadding": 1.6, "boxRadius": 0.6})),
        ),
        (
            "Centre title",
            map(json!({"fontWeight": 700, "fontSize": 12, "y": 50, "letterSpacing": -1, "shadowX": 0.2,
                "shadowY": 0.3, "shadowBlur": 1.2, "shadowOpacity": 60})),
        ),
        (
            "Caption",
            map(json!({"fontWeight": 500, "fontSize": 5, "y": 87, "shadow": false, "box": true,
                "boxOpacity": 65, "boxPadding": 1, "boxRadius": 0.8})),
        ),
    ]
}

/// The templates that come with Splice.
pub fn templates() -> [(&'static str, Map<String, Value>); 3] {
    let map = |v: Value| v.as_object().cloned().unwrap_or_default();
    [
        (
            "Name and role",
            map(json!({"fontWeight": 700, "fontSize": 5.5, "x": 10, "y": 82, "align": "left", "shadow": false,
                "box": true, "boxColor": "#101418", "boxOpacity": 80, "boxPadding": 1.6, "boxRadius": 0.6,
                "lines": [{"name": "Name"}, {"name": "Role", "size": 65, "weight": 400}]})),
        ),
        (
            "Title and subtitle",
            map(json!({"fontWeight": 700, "fontSize": 12, "y": 50, "letterSpacing": -1, "shadowX": 0.2,
                "shadowY": 0.3, "shadowBlur": 1.2, "shadowOpacity": 60,
                "lines": [{"name": "Title"}, {"name": "Subtitle", "size": 45, "weight": 400}]})),
        ),
        (
            "Place and date",
            map(json!({"fontWeight": 600, "fontSize": 5, "x": 10, "y": 16, "align": "left", "shadowX": 0.15,
                "shadowY": 0.2, "shadowBlur": 0.8, "shadowOpacity": 70,
                "lines": [{"name": "Place"}, {"name": "Date", "size": 70, "weight": 400}]})),
        ),
    ]
}

impl SpliceApp {
    /// Saves title `clip`'s look as `name` (over the look of that name), in the preferences.
    pub fn save_title_look(&mut self, clip: &Clip, name: &str) -> Result<(), String> {
        let name = tidy(name);
        if name.is_empty() {
            return Err("Name the look first.".into());
        }
        let mut style = clip.title_style.as_ref().and_then(Value::as_object).map(clean_style).unwrap_or_default();
        // (How a credit roll moves is no part of its look.)
        style.retain(|k, _| !is_motion(k));
        let looks = &mut self.prefs.title_looks;
        let full = looks.len() >= MAX_LOOKS;
        match looks.iter_mut().find(|l| l.name == name) {
            Some(l) => l.style = style,
            None if full => {
                return Err(format!("There are {MAX_LOOKS} saved looks: remove one first."));
            }
            None => looks.push(Look { name, style }),
        }
        self.save_prefs();
        Ok(())
    }

    /// The looks there are for a title, by name: those of the user's first.
    pub(crate) fn title_look(&self, name: &str) -> Option<Map<String, Value>> {
        let own = self.prefs.title_looks.iter().map(|l| (l.name.as_str(), l.style.clone()));
        let all: Vec<_> = own.chain(built_in()).chain(templates()).collect();
        let name = tidy(name);
        // (“Mine” and “mine” may both have been saved.)
        let exact = all.iter().find(|(n, _)| *n == name);
        exact.or_else(|| all.iter().find(|(n, _)| n.eq_ignore_ascii_case(&name))).map(|l| l.1.clone())
    }

    pub(crate) fn put_title_look(&mut self, clip: ClipId, name: &str) -> Result<(), String> {
        let style = self.title_look(name).ok_or_else(|| format!("There is no title look “{name}”."))?;
        self.run(Command::SetTitle(clip, Box::new(TitlePatch::look(&style))))
    }

    pub(crate) fn delete_title_look(&mut self, name: &str) -> Result<(), String> {
        let i = self.prefs.title_looks.iter().position(|l| l.name == name);
        self.prefs.title_looks.remove(i.ok_or_else(|| format!("There is no saved title look “{name}”."))?);
        self.save_prefs();
        Ok(())
    }

    /// The Looks menu: a look chosen, with the `more` ones that are only for some.
    pub(crate) fn looks_menu(
        &mut self,
        ui: &mut Ui,
        more: &[(&str, Map<String, Value>)],
        hint: &str,
    ) -> Option<Map<String, Value>> {
        let mut put = None;
        let mut remove = None;
        ui.menu_button("Looks", |ui| {
            for (i, (name, style)) in built_in().iter().chain(more).enumerate() {
                if i == built_in().len() {
                    ui.separator();
                }
                if ui.button(*name).clicked() {
                    put = Some(style.clone());
                    ui.close();
                }
            }
            if !self.prefs.title_looks.is_empty() {
                ui.separator();
            }
            egui::ScrollArea::vertical().max_height(300.0).show(ui, |ui| {
                for l in &self.prefs.title_looks {
                    ui.horizontal(|ui| {
                        if ui.button(&l.name).clicked() {
                            put = Some(l.style.clone());
                            ui.close();
                        }
                        let r = ui.small_button("×").on_hover_text(format!("Remove the look {}", l.name));
                        if r.clicked() {
                            remove = Some(l.name.clone());
                        }
                    });
                }
            });
        })
        .response
        .on_hover_text(hint);
        self.pending.extend(remove.map(Command::DeleteTitleLook));
        put
    }

    /// The Looks menu of title `clip` and the field that names a new one.
    pub(crate) fn looks_row(&mut self, ui: &mut Ui, clip: &Clip) {
        ui.horizontal(|ui| {
            let hint = "Put a whole look on this title, its anchor in the frame included; the text stays";
            if let Some(style) = self.looks_menu(ui, &templates(), hint) {
                self.pending.push(Command::SetTitle(clip.id.clone(), Box::new(TitlePatch::look(&style))));
            }
            match self.titles.naming.take() {
                None => {
                    if ui
                        .button("Save look…")
                        .on_hover_text(
                            "Keep this look, its anchor in the frame included, for other titles and projects",
                        )
                        .clicked()
                    {
                        self.titles.naming = Some((String::new(), false));
                    }
                }
                Some((mut name, given)) => {
                    let mut typed = Limited(&mut name, MAX_NAME);
                    let field = egui::TextEdit::singleline(&mut typed).hint_text("Name of the look");
                    // Escape is the field's, not the shortcut that deselects the title.
                    let keys = egui::EventFilter { escape: true, ..field.get_event_filter() };
                    let field = field.event_filter(keys);
                    let r = ui.add(field.desired_width(110.0));
                    field_limit(ui.ctx(), r.id, MAX_NAME);
                    r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::TextInput, true, "Name of the look"));
                    if !given {
                        // (Typed anywhere else, a name would be a row of shortcuts.)
                        r.request_focus();
                    }
                    let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    let save = ui.button("Save").clicked() || enter;
                    if save {
                        match self.run(Command::SaveTitleLook(clip.id.clone(), name.clone())) {
                            Ok(()) => self.notify(format!("Saved the look {}.", tidy(&name))),
                            Err(e) => {
                                self.notify_error(e);
                                self.titles.naming = Some((name, false));
                            }
                        }
                    } else if !ui.button(RichText::new("Cancel")).clicked()
                        && !ui.input(|i| i.key_pressed(egui::Key::Escape))
                    {
                        self.titles.naming = Some((name, true));
                    }
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use splice_model::edit::titles::STYLE;

    #[test]
    fn the_looks_that_come_with_splice_hold_only_good_values() {
        for (name, style) in built_in().into_iter().chain(templates()) {
            assert_eq!(clean_style(&style), style, "{name}");
            assert!(style.keys().all(|k| STYLE.iter().any(|s| s.0 == k)), "{name}");
        }
    }

    #[test]
    fn damaged_looks_are_left_out_and_the_other_preferences_stay() {
        let bad: Vec<Value> = (0..300).map(|i| json!({"name": format!("n{i}"), "style": {}})).collect();
        let text = json!({"autosaveSeconds": 7, "titleLooks": [
            {"name": "Good", "style": {"fontSize": 12, "boxOpacity": 1e9, "color": 5, "other": true}},
            {"name": "Good", "style": {}}, {"name": " \n "}, 7, {"style": {}}, null
        ]});
        let p: crate::prefs::Prefs = serde_json::from_value(text).unwrap();
        assert_eq!(p.autosave_seconds, 7);
        assert_eq!(p.title_looks.len(), 1);
        assert_eq!(Value::Object(p.title_looks[0].style.clone()), json!({"fontSize": 12}));
        let p: crate::prefs::Prefs = serde_json::from_value(json!({"titleLooks": bad})).unwrap();
        assert_eq!(p.title_looks.len(), MAX_LOOKS);
        let p: crate::prefs::Prefs = serde_json::from_value(json!({"titleLooks": "x", "autosaveSeconds": 7})).unwrap();
        assert!(p.title_looks.is_empty() && p.autosave_seconds == 7);
    }
}
