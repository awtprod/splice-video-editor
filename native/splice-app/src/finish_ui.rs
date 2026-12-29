//! A clip's flip, lens correction, luma key, blur, sharpening, mosaic, glow, vignette, grain and drop
//! shadow in the effect controls, and what a secondary correction
//! hides (a face, a number plate) on the colour page.
//!
//! What is hidden stays hidden wherever the program shows a clip: with the grade bypassed, on the
//! "before" side of the split, and in the timeline's thumbnails, which are the source's pictures
//! ([`Hidden`]). The bins and the source monitor show the source as it is.

use std::collections::HashSet;

use egui::{RichText, Ui};
use splice_model::schema::{Clip, ClipKind};
use splice_model::secondary::{self, Secondary};
use splice_model::{ClipId, ValidProject, finish};

use crate::app::SpliceApp;
use crate::effects::ClipFx;
use crate::grade;
use crate::theme;

/// A keyframeable value of the effect controls: its name in the model, what it is called, its
/// slider's range and step.
type Row = (&'static str, &'static str, (f64, f64), f64);

/// Every value, in the model's order. (The numbers beside the sliders take the model's full range.)
const ROWS: [Row; 22] = [
    ("lens.amount", "Lens correction", (-100.0, 100.0), 1.0),
    ("lumaKey.low", "Darkest kept", (0.0, 100.0), 0.5),
    ("lumaKey.high", "Brightest kept", (0.0, 100.0), 0.5),
    ("lumaKey.softness", "Key softness", (0.0, 100.0), 0.5),
    ("blur.amount", "Blur", (0.0, 10.0), 0.05),
    ("sharpen.amount", "Sharpen", (0.0, 300.0), 1.0),
    ("sharpen.radius", "Detail size", (0.02, 0.5), 0.01),
    ("sharpen.threshold", "Threshold", (0.0, 10.0), 0.1),
    ("mosaic.amount", "Mosaic", (0.0, 25.0), 0.1),
    ("glow.amount", "Glow", (0.0, 200.0), 1.0),
    ("glow.size", "Glow size", (0.1, 25.0), 0.1),
    ("glow.threshold", "Glow threshold", (0.0, 100.0), 1.0),
    ("vignette.amount", "Vignette", (-100.0, 100.0), 1.0),
    ("vignette.size", "Vignette size", (0.0, 150.0), 1.0),
    ("vignette.softness", "Vignette softness", (0.0, 100.0), 1.0),
    ("vignette.roundness", "Vignette roundness", (-100.0, 100.0), 1.0),
    ("grain.amount", "Grain", (0.0, 100.0), 1.0),
    ("grain.size", "Grain size", (0.05, 1.0), 0.01),
    ("shadow.opacity", "Shadow opacity", (0.0, 100.0), 1.0),
    ("shadow.distance", "Shadow distance", (0.0, 25.0), 0.1),
    ("shadow.angle", "Shadow angle", (0.0, 360.0), 1.0),
    ("shadow.blur", "Shadow blur", (0.0, 10.0), 0.05),
];

/// Each group's title, the model's name of it, and what its numbers mean, in the panel's order: the
/// first is beside the key on colour, and the stabiliser is between [`MIDDLE`] and the rest.
const GROUPS: [(&str, &str, &str); 10] = [
    (
        "Luma key",
        "lumaKey",
        "Keeps what is as bright as these say and makes the rest transparent. Raise the darkest to take out a black \
         background, lower the brightest to take out a white one.",
    ),
    ("Blur", "blur", "The size is a part of the picture's height: it looks the same in HD and in UHD."),
    (
        "Sharpen",
        "sharpen",
        "Detail size: how fine the detail is that is sharpened. Threshold: differences up to this are left alone, so \
         that noise is not sharpened.",
    ),
    ("Grain", "grain", "Film grain, new on every frame and the same in every export."),
    ("Flip", "flip", "Masks, windows and the crop turn over with the picture: what they cover stays covered."),
    (
        "Lens correction",
        "lens",
        "Over 0 straightens lines that bulge outwards (a wide lens). Under 0 straightens lines that bend inwards.",
    ),
    (
        "Mosaic",
        "mosaic",
        "Squares over the whole picture. To hide a face or a number plate only, use a correction with a window on the \
         colour page.",
    ),
    (
        "Glow",
        "glow",
        "What is brighter than the threshold shines over what is round it. The size is a part of the picture's height.",
    ),
    (
        "Vignette",
        "vignette",
        "Under 0 darkens the edges, over 0 lightens them. Size 100 is the corners. Roundness 100 is a circle, -100 \
         nearly a rectangle.",
    ),
    (
        "Drop shadow",
        "shadow",
        "Shows where the clip is transparent or smaller than the frame. 0\u{b0} is up and 90\u{b0} to the right.",
    ),
];

/// Which of [`GROUPS`] are where in the panel.
pub(crate) const KEY: std::ops::Range<usize> = 0..1;
pub(crate) const MIDDLE: std::ops::Range<usize> = 1..4;
pub(crate) const LAST: std::ops::Range<usize> = 4..10;

/// The keyframeable values, as the interface's properties.
pub(crate) fn props() -> impl Iterator<Item = (&'static str, &'static str, (f64, f64, f64))> {
    ROWS.iter().filter_map(|(field, label, ..)| Some((*field, *label, finish::field(field)?)))
}

/// The field a property's name says.
pub(crate) fn field_of(prop: &str) -> Option<&'static str> {
    finish::parse_key(prop)
}

/// Takes off a clip what a colour picked from it must not have in it: its blur, glow, grain and so
/// on, and what its corrections hide (they select on the picture under it). Where its picture is
/// stays: its flip and its lens correction.
pub(crate) fn unfinished(c: &mut Clip) {
    let bypassed = c.effects.as_ref().is_some_and(|e| e.bypass == Some(true));
    let stays = |part: &str| part == "flip" || (part == "lens" && !bypassed);
    finish::PARTS.iter().filter(|p| !stays(p.0)).for_each(|p| finish::remove(c, p.0));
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
    // (A clip that is switched off has its thumbnails too; an adjustment clip that is covers nothing.)
    let hiding: Vec<_> = p.clips.iter().filter(|c| splice_engine::secondary::hides(c)).collect();
    let mut out: HashSet<ClipId> = hiding.iter().map(|c| c.id.clone()).collect();
    let above = hiding.iter().filter(|c| c.is_enabled() && p.media_of(c).is_some_and(|m| m.adjustment == Some(true)));
    for a in above {
        let under = |c: &Clip| {
            c.track.index() < a.track.index() && c.start < a.start + a.duration && a.start < c.start + c.duration
        };
        out.extend(p.clips.iter().filter(|c| under(c)).map(|c| c.id.clone()));
    }
    out
}

/// Whether an adjustment clip over `c` hides what it finds by its colour: it reads the picture with
/// `c`'s grade.
pub(crate) fn hidden_by_colour(p: &ValidProject, c: &Clip) -> bool {
    p.clips.iter().any(|a| {
        a.track.index() > c.track.index()
            && a.start < c.start + c.duration
            && c.start < a.start + a.duration
            && a.is_enabled()
            && p.media_of(a).is_some_and(|m| m.adjustment == Some(true))
            && secondary::list(a).iter().any(|s| s.qualifier.is_some() && covers_some(a, s))
    })
}

fn keys_of(c: &Clip, s: &Secondary, field: &str) -> Option<Vec<splice_model::schema::Keyframe>> {
    let list = c.keyframes.as_ref().and_then(|k| k.get(&secondary::key(s.id, field)));
    list.filter(|k| !k.is_empty()).cloned()
}

/// Whether a correction of `c` hides its selection at some time.
fn covers_some(c: &Clip, s: &Secondary) -> bool {
    let some = |f: &str| match keys_of(c, s, f) {
        Some(k) => k.iter().any(|k| k.value > 0.0),
        None => s.value(f).is_some_and(|v| v > 0.0),
    };
    s.is_on() && (some("blur") || some("mosaic"))
}

/// A clip's grade as its own colour ranges read the picture (bypassed or not: that changes nothing of
/// what they hide).
fn graded(c: &Clip) -> grade::GradeCopy {
    let mut g = grade::copy_grade(c);
    if let Some(c) = g.color.as_mut() {
        c.grade.iter_mut().for_each(|g| g.bypass = None);
        c.grade = c.grade.take().filter(|g| *g != Default::default());
    }
    grade::GradeCopy { color: grade::tidy(g.color), keys: g.keys }
}

/// A clip's grade as an adjustment clip over it reads the picture: none while it is bypassed.
fn shown(c: &Clip) -> Option<grade::GradeCopy> {
    let bypassed = c.color.as_ref().and_then(|c| c.grade.as_ref()).is_some_and(|g| g.bypass == Some(true));
    (!bypassed).then(|| graded(c))
}

/// Whether everything `before` hides is certainly hidden in `after` too: each of its corrections
/// that hide has one there of the same selection that hides as much. (What only looks different is
/// taken for a difference.)
fn still_hides(before: &Clip, after: &Clip) -> bool {
    let keys = keys_of;
    let covers = |a: &Secondary, b: &Secondary| {
        let mut placed = secondary::FIELDS.iter().map(|f| f.0).filter(|f| f.starts_with("window."));
        let window = |s: &Secondary| s.window.clone().filter(|w| w.enabled != Some(false));
        let as_much = |f: &str| {
            let (one, two) = (keys(before, a, f), keys(after, b, f));
            let value = |s: &Secondary| s.value(f).unwrap_or(0.0);
            one == two && (one.is_some() || value(b) >= value(a))
        };
        b.is_on()
            && window(a) == window(b)
            && a.invert.unwrap_or(false) == b.invert.unwrap_or(false)
            && a.qualifier == b.qualifier
            && placed.all(|f| keys(before, a, f) == keys(after, b, f))
            && as_much("blur")
            && as_much("mosaic")
            // (A colour range selects on the graded picture: then the whole grade must be the same.)
            && (a.qualifier.is_none() || graded(before) == graded(after))
    };
    let mut hidden = secondary::list(before).iter().filter(|s| covers_some(before, s));
    hidden.all(|a| secondary::list(after).iter().any(|b| covers(a, b))) && still_under_squares(before, after)
}

/// Whether a mosaic over the whole of `before` is as large in `after`.
fn still_under_squares(before: &Clip, after: &Clip) -> bool {
    let squares = |c: &Clip| {
        let on = c.effects.as_ref().is_none_or(|e| e.bypass != Some(true));
        let keys = c.keyframes.as_ref().and_then(|k| k.get(&format!("{}mosaic.amount", finish::PREFIX)));
        let keys = keys.filter(|k| on && !k.is_empty()).cloned();
        let value = c.finish.as_ref().and_then(|f| f.value("mosaic.amount")).filter(|_| on).unwrap_or(0.0);
        match keys {
            Some(k) if k.iter().any(|k| k.value > 0.0) => (Some(k), value),
            Some(_) => (None, 0.0),
            None => (None, value),
        }
    };
    let ((was, much), (is, now)) = (squares(before), squares(after));
    let nothing = was.is_none() && much <= 0.0;
    nothing || (was == is && (is.is_some() || now >= much))
}

/// Whether a clip's group of these is in use.
fn used(c: &Clip, part: &str) -> bool {
    let value = |field: &str| {
        let own = c.finish.as_ref().and_then(|f| f.value(field));
        own.or(finish::field(field).map(|f| f.2)).unwrap_or(0.0)
    };
    finish::is_keyed(c.keyframes.as_ref(), part)
        || match part {
            "flip" => c.finish.as_ref().is_some_and(|f| f.flips() != [false; 2]),
            "lumaKey" => value("lumaKey.low") > 0.0 || value("lumaKey.high") < 100.0,
            "shadow" => value("shadow.opacity") > 0.0,
            _ => value(&format!("{part}.amount")) != 0.0,
        }
}

impl SpliceApp {
    /// Some of the effect controls' groups ([`GROUPS`]).
    pub(crate) fn finish_ui(&mut self, ui: &mut Ui, clip: &Clip, fx: &ClipFx, which: std::ops::Range<usize>) {
        let none: &[&str] = match clip.kind {
            ClipKind::Title => &finish::NOT_ON_TITLES,
            _ if self.is_adjustment(clip) => &finish::NOT_ON_ADJUSTMENTS,
            _ => &[],
        };
        for (title, part, about) in GROUPS[which].iter().copied().filter(|g| !none.contains(&g.1)) {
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
                    if part == "flip" {
                        for (upright, label) in [(false, "Flip horizontally"), (true, "Flip vertically")] {
                            let mut flips = own.flips();
                            let tip =
                                if upright { "Top and bottom change places" } else { "Left and right change places" };
                            if ui.checkbox(&mut flips[usize::from(upright)], label).on_hover_text(tip).changed() {
                                change(&|c| finish::edit(c, |f| f.set_flip(flips)));
                            }
                        }
                    }
                    if part == "lumaKey" {
                        let mut on = own.luma_key.as_ref().is_some_and(|k| k.invert == Some(true));
                        let tip = "What is as bright as this goes and the rest stays";
                        if ui.checkbox(&mut on, "Reverse the key").on_hover_text(tip).changed() {
                            change(&|c| {
                                finish::edit(c, |f| {
                                    f.luma_key.get_or_insert_with(Default::default).invert = on.then_some(true);
                                });
                            });
                        }
                    }
                    if part == "shadow" {
                        let now = own.shadow.as_ref().and_then(|s| s.color.as_deref());
                        let now = now.and_then(splice_model::transition::hex).unwrap_or_default();
                        let label = ui.label("Shadow colour").id;
                        if let Some([r, g, b]) = crate::transition_look::colour_field(ui, "shadow-colour", now, label) {
                            let to = Some(format!("#{r:02x}{g:02x}{b:02x}")).filter(|c| c != "#000000");
                            change(&|c| {
                                finish::edit(c, |f| {
                                    f.shadow.get_or_insert_with(Default::default).color = to.clone();
                                });
                            });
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
                    let mut bare = clip.clone();
                    finish::remove(&mut bare, part);
                    if ui.add_enabled(bare != *clip, reset).clicked() {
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
        if splice_engine::secondary::blurs_a_ground(c, s.id) {
            say(crate::maps_ui::FOR_ITS_LOOK, false);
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
        let faint = |s: &Secondary| {
            let keys = c.keyframes.as_ref().and_then(|k| k.get(&secondary::key(s.id, "window.opacity")));
            match keys.filter(|k| !k.is_empty()) {
                Some(k) => k.iter().any(|k| k.value < 100.0),
                None => s.value("window.opacity").is_some_and(|v| v < 100.0),
            }
        };
        if s.window.as_ref().is_some_and(|w| w.enabled != Some(false)) && faint(s) {
            say("The window's Opacity is under 100 %: what is hidden shows through it.", true);
        }
        say(
            "A soft edge shows part of what is under it: make the window larger than what it hides. A small blur can \
             still be read; make it large, or use a mosaic. Small squares can be read too, when what is under them \
             moves: make them about twice as high as the letters (8 % for letters of 5 % of the picture's height), \
             and at least a fifth of a face. Play the whole clip before you hand it over.",
            false,
        );
        if c.color.as_ref().and_then(|c| c.grade.as_ref()).is_some_and(|g| g.bypass == Some(true)) {
            say("The grade is bypassed. What is hidden stays hidden.", false);
        }
    }

    /// Says so when clips that hid a part of their picture in `before` show it, or may show it,
    /// after an edit that was about something else (a pasted or a reset grade, a look, a balance). Also
    /// when an adjustment clip above hid it by a colour that this edit has changed.
    pub(crate) fn note_uncovered(&mut self, before: &ValidProject) -> bool {
        let told = self.uncovered(before);
        if told && self.agent.busy() {
            self.agent.unsure.push(before.clone());
        }
        told
    }

    /// Judges once more, over all of a request of the assistant's, what one of its steps had
    /// uncovered: a later one may have hidden it again.
    pub(crate) fn judge_uncovered(&mut self) {
        let unsure = std::mem::take(&mut self.agent.unsure);
        if unsure.is_empty() {
            return;
        }
        self.status = self.status.take().filter(|s| !(s.error && s.text.contains(" hid ")));
        // (The last word is the whole request's.)
        let _ = unsure.iter().any(|before| self.uncovered(before));
    }

    fn uncovered(&mut self, before: &ValidProject) -> bool {
        let now = self.doc.project();
        let shown = |c: &&Clip| {
            now.clip(&c.id).is_some_and(|after| {
                !still_hides(c, after) || (hidden_by_colour(before, c) && self::shown(c) != self::shown(after))
            })
        };
        let clips: Vec<&Clip> = before.clips.iter().map(|c| &**c).filter(shown).collect();
        if clips.is_empty() {
            return false;
        }
        let which = if clips.len() == 1 { "a clip".into() } else { format!("{} clips", clips.len()) };
        let hides = splice_engine::secondary::hides;
        let gone = |c: &&Clip| hides(c) && now.clip(&c.id).is_some_and(|c| !hides(c));
        self.notify_error(if clips.iter().any(gone) {
            format!("What {which} hid is visible now. Undo to have it back.")
        } else {
            format!(
                "What {which} hid may be visible now: another place is hidden, or less of it. Undo to have it back."
            )
        });
        true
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

    fn clips(finish: &serde_json::Value, more: &serde_json::Value) -> ValidProject {
        let clip = |id: &str, media: &str, track: u32| serde_json::json!({"id": id, "mediaId": media, "type": "video", "track": track, "start": 0, "duration": 4, "in": 0});
        let mut top = clip("top", "m", 2);
        top["finish"] = finish.clone();
        for (k, v) in more.as_object().unwrap() {
            top[k] = v.clone();
        }
        let p = serde_json::json!({"name": "t", "width": 1280, "height": 720, "fps": 25, "media": [
            {"id": "m", "name": "m", "src": "/m.mov", "type": "video", "duration": 30},
            {"id": "adj", "name": "adj", "src": "", "type": "video", "duration": 30, "adjustment": true}],
            "clips": [clip("low", "m", 1), top]});
        ValidProject::check(splice_model::migrate::open_any(&p.to_string()).unwrap().project).unwrap()
    }

    /// The timeline draws the thumbnails of a clip that is switched off as well.
    #[test]
    fn a_hiding_clip_that_is_switched_off_keeps_its_thumbnails_covered() {
        let mosaic = serde_json::json!({"mosaic": {"amount": 5}});
        let of = |more: serde_json::Value| {
            let mut v: Vec<_> = covered(&clips(&mosaic, &more)).into_iter().map(|c| c.to_string()).collect();
            v.sort();
            v
        };
        assert_eq!(of(serde_json::json!({})), ["top"]);
        assert_eq!(of(serde_json::json!({"enabled": false})), ["top"]);
        assert_eq!(of(serde_json::json!({"mediaId": "adj"})), ["low", "top"]);
        assert_eq!(of(serde_json::json!({"mediaId": "adj", "enabled": false})), ["top"], "it covers nothing");
    }

    /// A mosaic whose keyframes are all nothing hides nothing, and neither its going nor another's
    /// coming is a warning.
    #[test]
    fn a_mosaic_of_nothing_hides_nothing() {
        let of = |finish: serde_json::Value| {
            clips(&finish, &serde_json::json!({})).clip(&ClipId::from("top")).unwrap().clone()
        };
        let keyed = |v: f64| {
            of(serde_json::json!({"mosaic": {"amount": 5},
                "keyframes": {"finish.mosaic.amount": [{"time": 0, "value": v}, {"time": 1, "value": 0}]}}))
        };
        let (none, still) = (of(serde_json::json!({})), of(serde_json::json!({"mosaic": {"amount": 5}})));
        for (before, after, hidden) in [
            (&keyed(0.0), &none, true),
            (&none, &keyed(3.0), true),
            (&none, &still, true),
            (&still, &still, true),
            (&keyed(3.0), &keyed(3.0), true),
            (&keyed(3.0), &none, false),
            (&still, &none, false),
            (&still, &keyed(0.0), false),
        ] {
            assert_eq!(still_hides(before, after), hidden, "{:?} {:?}", before.keyframes, after.keyframes);
        }
    }
}
