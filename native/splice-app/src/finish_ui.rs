//! A clip's blur, sharpening and grain in the effect controls, and what a secondary correction
//! hides (a face, a number plate) on the colour page.
//!
//! What is hidden stays hidden wherever the program shows a clip: with the grade bypassed, on the
//! "before" side of the split, and in the timeline's thumbnails, which are the source's pictures
//! ([`Hidden`]). The bins and the source monitor show the source as it is.

use std::collections::HashSet;

use egui::{RichText, Ui};
use splice_model::schema::Clip;
use splice_model::secondary::{self, Secondary};
use splice_model::{ClipId, ValidProject, finish};

use crate::app::SpliceApp;
use crate::effects::ClipFx;
use crate::grade;
use crate::theme;

/// A keyframeable value of the effect controls: its name in the model, what it is called, its
/// slider's range and step.
type Row = (&'static str, &'static str, (f64, f64), f64);

/// Every value, in the panel's order. (The numbers beside the sliders take the model's full range.)
const ROWS: [Row; 6] = [
    ("blur.amount", "Blur", (0.0, 10.0), 0.05),
    ("sharpen.amount", "Sharpen", (0.0, 300.0), 1.0),
    ("sharpen.radius", "Detail size", (0.02, 0.5), 0.01),
    ("sharpen.threshold", "Threshold", (0.0, 10.0), 0.1),
    ("grain.amount", "Grain", (0.0, 100.0), 1.0),
    ("grain.size", "Grain size", (0.05, 1.0), 0.01),
];

/// Each group's title, the model's name of it, and what its numbers mean.
const GROUPS: [(&str, &str, &str); 3] = [
    ("Blur", "blur", "The size is a part of the picture's height: it looks the same in HD and in UHD."),
    (
        "Sharpen",
        "sharpen",
        "Detail size: how fine the detail is that is sharpened. Threshold: differences up to this are left alone, so \
         that noise is not sharpened.",
    ),
    ("Grain", "grain", "Film grain, new on every frame and the same in every export."),
];

/// The keyframeable values, as the interface's properties.
pub(crate) fn props() -> impl Iterator<Item = (&'static str, &'static str, (f64, f64, f64))> {
    ROWS.iter().filter_map(|(field, label, ..)| Some((*field, *label, finish::field(field)?)))
}

/// The field a property's name says.
pub(crate) fn field_of(prop: &str) -> Option<&'static str> {
    finish::parse_key(prop)
}

/// Takes off a clip what a colour picked from it must not have in it: its blur, sharpening and
/// grain, and what its corrections hide (they select on the picture under it).
pub(crate) fn unfinished(c: &mut Clip) {
    finish::PARTS.iter().for_each(|p| finish::remove(c, p));
    for s in c.color.iter_mut().flat_map(|c| &mut c.secondaries).flatten() {
        s.set("blur", None);
        s.set("mosaic", None);
    }
    if let Some(k) = c.keyframes.as_mut() {
        k.retain(|n, _| !secondary::parse_key(n).is_some_and(|(_, f)| hides(f)));
        if k.is_empty() {
            c.keyframes = None;
        }
    }
}

/// Whether a correction's field hides the selection (and does not correct its colour).
pub(crate) fn hides(field: &str) -> bool {
    matches!(field, "blur" | "mosaic")
}

/// Shows a clip without its grade: with none, or a bypassed one if the clip hides something.
pub(crate) fn without_grade(c: &mut Clip) {
    if !splice_engine::secondary::hides(c) {
        grade::paste_grade(c, &grade::GradeCopy { color: None, keys: Vec::new() });
    } else if let Some(color) = c.color.as_mut() {
        color.grade.get_or_insert_with(Default::default).bypass = Some(true);
    }
}

/// The clips whose thumbnails are covered: those that hide a part of their picture, and those under
/// an adjustment clip that does. Worked out again only when the project has changed.
#[derive(Default)]
pub struct Hidden {
    of: Option<ValidProject>,
    clips: HashSet<ClipId>,
}

impl Hidden {
    /// The clips of `p`.
    pub fn of(&mut self, p: &ValidProject) -> &HashSet<ClipId> {
        if !self.of.as_ref().is_some_and(|o| ValidProject::ptr_eq(o, p)) {
            self.clips = covered(p);
            self.of = Some(p.clone());
        }
        &self.clips
    }
}

fn covered(p: &ValidProject) -> HashSet<ClipId> {
    let hiding: Vec<_> = p.clips.iter().filter(|c| c.is_enabled() && splice_engine::secondary::hides(c)).collect();
    let mut out: HashSet<ClipId> = hiding.iter().map(|c| c.id.clone()).collect();
    let above = hiding.iter().filter(|c| p.media_of(c).is_some_and(|m| m.adjustment == Some(true)));
    for a in above {
        let under = |c: &Clip| {
            c.track.index() < a.track.index() && c.start < a.start + a.duration && a.start < c.start + c.duration
        };
        out.extend(p.clips.iter().filter(|c| under(c)).map(|c| c.id.clone()));
    }
    out
}

/// Whether a clip's group of these is in use.
fn used(c: &Clip, part: &str) -> bool {
    let amount = format!("{part}.amount");
    finish::is_keyed(c.keyframes.as_ref(), part)
        || c.finish.as_ref().and_then(|f| f.value(&amount)).is_some_and(|v| v > 0.0)
}

impl SpliceApp {
    /// The effect controls' groups "Blur", "Sharpen" and "Grain".
    pub(crate) fn finish_ui(&mut self, ui: &mut Ui, clip: &Clip, fx: &ClipFx) {
        for (title, part, about) in GROUPS {
            let there = clip.finish.as_ref().is_some_and(|f| match part {
                "blur" => f.blur.is_some(),
                "sharpen" => f.sharpen.is_some(),
                _ => f.grain.is_some(),
            });
            let badge = used(clip, part).then(|| "on".to_string());
            Self::fx_group(ui, title, badge, false, |ui| {
                for (field, _, range, step) in ROWS.iter().filter(|r| r.0.split('.').next() == Some(part)) {
                    let Some(prop) = grade::prop_named(&format!("{}{field}", finish::PREFIX)) else { continue };
                    self.fx_value_row(ui, clip, fx, prop, *range, *step);
                }
                let mut change = |f: &dyn Fn(&mut Clip)| {
                    let mut c = clip.clone();
                    f(&mut c);
                    self.fx_change(&clip.id, ClipFx::of(&c), true);
                };
                ui.horizontal_wrapped(|ui| {
                    let own = clip.finish.clone().unwrap_or_default();
                    if part == "blur" {
                        let now = own.blur.as_ref().and_then(|b| b.direction.clone()).unwrap_or_else(|| "both".into());
                        for (way, label) in
                            [("both", "All ways"), ("across", "Only across"), ("up", "Only up and down")]
                        {
                            if ui.radio(now == way, label).clicked() && now != way {
                                let to = (way != "both").then(|| way.to_string());
                                change(&|c| {
                                    finish::edit(c, |f| {
                                        f.blur.get_or_insert_with(Default::default).direction = to.clone()
                                    });
                                });
                            }
                        }
                    }
                    if part == "grain" {
                        let grain = own.grain.clone().unwrap_or_default();
                        let mut colour = grain.color == Some(true);
                        let tip = "Grain in red, green and blue by themselves (off: in the brightness only)";
                        if ui.checkbox(&mut colour, "Coloured grain").on_hover_text(tip).changed() {
                            change(&|c| {
                                finish::edit(c, |f| {
                                    f.grain.get_or_insert_with(Default::default).color = colour.then_some(true);
                                });
                            });
                        }
                        let tip = "Other grain of the same strength and size";
                        if ui.button("New pattern").on_hover_text(tip).clicked() {
                            let next = (grain.seed.unwrap_or(0.0) + 1.0) % f64::from(u32::MAX);
                            change(&|c| {
                                finish::edit(c, |f| f.grain.get_or_insert_with(Default::default).seed = Some(next));
                            });
                        }
                    }
                    let reset = egui::Button::new(format!("Reset {}", title.to_lowercase()));
                    let keyed = finish::is_keyed(clip.keyframes.as_ref(), part);
                    if ui.add_enabled(there || keyed, reset).clicked() {
                        change(&|c| finish::remove(c, part));
                    }
                });
                ui.add(egui::Label::new(RichText::new(about).color(theme::MUTED)).wrap());
            });
        }
    }

    /// What a correction hides its selection by, over its colour controls. `c`: the clip as shown;
    /// gives the clip with everything hidden shown again when "Reset" was clicked.
    pub(crate) fn hide_ui(ui: &mut Ui, c: &Clip, s: &Secondary, name: &str) -> Option<Clip> {
        let mut reset = None;
        ui.horizontal(|ui| {
            ui.label(RichText::new("Hide").strong()).on_hover_text("Cover the selection: a face, a number plate");
            let mut bare = c.clone();
            if let Some(s) = secondary::find_mut(&mut bare, s.id) {
                s.set("blur", None);
                s.set("mosaic", None);
            }
            if let Some(k) = bare.keyframes.as_mut() {
                k.retain(|n, _| !secondary::parse_key(n).is_some_and(|(id, f)| id == s.id && hides(f)));
            }
            secondary::prune(&mut bare);
            let r = ui.add_enabled(bare != *c, egui::Button::new("Reset").small());
            r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, format!("Reset what {name} hides")));
            if r.on_hover_text("Show what is hidden again; the selection stays").clicked() {
                reset = Some(bare);
            }
        });
        reset
    }

    /// What to know about a hidden selection, under its controls.
    pub(crate) fn hide_notes(ui: &mut Ui, c: &Clip, s: &Secondary) {
        let keyed = |f: &str| c.keyframes.iter().flatten().any(|(n, l)| !l.is_empty() && *n == secondary::key(s.id, f));
        if !["blur", "mosaic"].into_iter().any(|f| keyed(f) || s.value(f).is_some_and(|v| v > 0.0)) {
            return;
        }
        let mut say = |text: &str, warn: bool| {
            let colour = if warn { theme::WARN } else { theme::MUTED };
            ui.add(egui::Label::new(RichText::new(text).color(colour)).wrap());
        };
        if !s.is_on() {
            say("This correction is switched off: nothing is hidden.", true);
            return;
        }
        if s.qualifier.is_some() {
            say(
                "Only the selected colours are hidden. For a face use a window alone: eyes and hair have other colours.",
                true,
            );
        }
        if s.window.is_none() && s.qualifier.is_none() {
            say("All of the picture is hidden. Add a window to hide a part of it.", false);
        }
        say(
            "A soft edge shows part of what is under it: make the window larger than what it hides. A small blur can \
             still be read; make it large, or use a mosaic. Play the whole clip before you hand it over.",
            false,
        );
        if c.color.as_ref().and_then(|c| c.grade.as_ref()).is_some_and(|g| g.bypass == Some(true)) {
            say("The grade is bypassed. What is hidden stays hidden.", false);
        }
    }

    /// Says so when clips that hid a part of their picture in `before` show it after an edit that
    /// was about something else (a pasted or a reset grade).
    pub(crate) fn note_uncovered(&mut self, before: &ValidProject) {
        let now = self.doc.project();
        let shows = |c: &Clip| {
            let after = now.clip(&c.id);
            splice_engine::secondary::hides(c) && after.is_some_and(|c| !splice_engine::secondary::hides(c))
        };
        let count = before.clips.iter().filter(|c| shows(c)).count();
        if count > 0 {
            let clips = if count == 1 { "a clip".into() } else { format!("{count} clips") };
            self.notify_failure(format!(
                "What {clips} hid is visible now: the hiding went with the old grade. Undo to have it back."
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_value_of_the_model_has_a_row_in_its_bounds() {
        assert_eq!(props().map(|p| p.0).collect::<Vec<_>>(), finish::FIELDS.map(|f| f.0));
        for (field, _, (low, high), _) in ROWS {
            let (min, max, neutral) = finish::field(field).unwrap();
            assert!(low >= min && high <= max && (low..=high).contains(&neutral), "{field}");
        }
    }
}
