//! The inspector's rows for a title that rolls or crawls: which way, whether it starts and ends
//! on the frame, its rest and ease, a roll's columns and headings; how fast it goes, which
//! follows the clip's length, with the lengths that give a whole number of pixels a frame; and
//! its text from a file.

use std::path::Path;
use std::time::Duration;

use egui::{RichText, Ui};
use splice_engine::plan::{RollPlan, Toward, title_roll};
use splice_engine::roll::{Extent, FontsWaiting};
use splice_model::ClipId;
use splice_model::edit::Edge;
use splice_model::edit::titles::{MOTIONS, ROLL_TEXT_LIMIT, StyleOf, TITLE_TEXT_LIMIT, TitlePatch, first_line};
use splice_model::schema::{Clip, ClipKind};

use crate::app::SpliceApp;
use crate::commands::Command;
use crate::number::ByHand as _;
use crate::roll_text;
use crate::theme;
use crate::title_ui::Field;

/// What the motions are called, in the order of [`MOTIONS`].
const NAMES: [&str; 4] = ["None", "Roll up", "Crawl left", "Crawl right"];
/// The characters of a title's first line that name it.
const NAME: usize = 200;
const HOLD: Field = ("motionHold", "Hold at the end", 0.1, " s");
const EASE: Field = ("motionEase", "Ease", 0.1, " s");
const ROLL: [Field; 3] = [
    ("motionGap", "Column gap", 0.5, " %"),
    ("motionHeadSize", "Heading size", 1.0, " %"),
    ("motionHeadWeight", "Heading weight", 10.0, ""),
];

/// How long the text of the title in the inspector is (it is laid out for that once, not every
/// frame).
#[derive(Default)]
pub struct Measured(Option<(RollPlan, (u32, u32), Option<Extent>)>);

impl Measured {
    fn of(&mut self, plan: &RollPlan, size: (u32, u32)) -> Result<Option<Extent>, FontsWaiting> {
        // (The clip's length and what goes with it do not make the text longer.)
        let text =
            |p: &RollPlan| RollPlan { frames: 0, hold: 0, ease: 0, starts_on: false, ends_on: false, ..p.clone() };
        let plan = text(plan);
        match &self.0 {
            Some((p, s, e)) if *p == plan && *s == size => Ok(*e),
            _ => {
                let extent = plan.extent(size.0, size.1)?;
                self.0 = Some((plan, size, extent));
                Ok(extent)
            }
        }
    }
}

/// What a clip with a name of its own, or a title, is called where there is one line for it: the
/// first with any text of a title's, which can be a whole roll of credits.
pub(crate) fn short_name(clip: &Clip) -> Option<&str> {
    let line = first_line(clip.title.as_deref()?, StyleOf::clip(clip))?;
    Some(line.char_indices().nth(NAME).map_or(line, |(end, _)| &line[..end]))
}

/// How many characters the text field of a title with this style takes.
pub(crate) fn text_limit(style: StyleOf<'_>) -> usize {
    if style.choice("motion") == MOTIONS[0] { TITLE_TEXT_LIMIT } else { ROLL_TEXT_LIMIT }
}

impl SpliceApp {
    /// Puts the text of a file in title `id` (one edit).
    pub fn load_title_text(&mut self, id: &ClipId, path: &Path) -> Result<(), String> {
        let (text, guessed) = roll_text::read(path)?;
        if text.trim().is_empty() {
            return Err("There is no text in the file.".into());
        }
        self.run(Command::SetTitle(id.clone(), Box::new(TitlePatch { text: Some(text), ..Default::default() })))?;
        self.inspector.title.text = None;
        if guessed {
            self.notify(roll_text::GUESSED);
        }
        Ok(())
    }

    /// Before the text field `id` of a title that moves: Ctrl+Tab goes on to the next control (Tab
    /// is a tab in a roll), and what is pasted has a spreadsheet's cells unquoted.
    pub(crate) fn roll_keys(&self, ui: &Ui, id: egui::Id) {
        if !ui.memory(|m| m.has_focus(id)) {
            return;
        }
        let leave = ui.input_mut(|i| {
            for e in &mut i.events {
                if let egui::Event::Paste(text) = e {
                    *text = roll_text::unquoted(text);
                }
            }
            i.consume_key(egui::Modifiers::CTRL, egui::Key::Tab)
        });
        if leave {
            ui.memory_mut(|m| m.move_focus(egui::FocusDirection::Next));
        }
    }

    /// The button that puts a file's text in title `clip`, and how a roll reads its text.
    pub(crate) fn title_text_file(&mut self, ui: &mut Ui, clip: &Clip, style: StyleOf<'_>) {
        let moves = style.choice("motion") != MOTIONS[0];
        let hint = "Take the text from a text file, or from a spreadsheet saved as text";
        if moves && ui.button("Load text…").on_hover_text(hint).clicked() {
            self.open_file_dialog(crate::dialogs::Purpose::TitleText(clip.id.clone()));
        }
        if style.choice("motion") == "roll" {
            let how =
                "Role, tab, name: two columns.\n# and a space before a line: a heading.\nCtrl+Tab leaves the text.";
            ui.label(RichText::new(how).small().color(theme::MUTED));
        }
    }

    /// The rows that say how title `clip`'s text moves.
    pub(crate) fn motion_rows(&mut self, ui: &mut Ui, clip: &Clip, style: StyleOf<'_>, patches: &mut Vec<TitlePatch>) {
        let l = ui.label("Motion");
        let now = style.choice("motion");
        let name = |m: &str| MOTIONS.iter().position(|x| *x == m).map_or(NAMES[0], |i| NAMES[i]);
        let r = egui::ComboBox::from_id_salt("title-motion").selected_text(name(now)).show_ui(ui, |ui| {
            for m in MOTIONS {
                if ui.selectable_label(m == now, name(m)).clicked() && m != now {
                    patches.push(TitlePatch::one("motion", m));
                }
            }
        });
        r.response.labelled_by(l.id);
        ui.end_row();
        let project = self.doc.project().clone();
        let Some(plan) = title_roll(&project, clip) else { return };
        for (key, label) in [("motionStart", "Starts on the frame"), ("motionEnd", "Ends on the frame")] {
            let l = ui.label(label);
            let mut on = style.flag(key);
            if ui.checkbox(&mut on, "").labelled_by(l.id).changed() {
                patches.push(TitlePatch::one(key, on));
            }
            ui.end_row();
        }
        if plan.ends_on {
            self.style_rows(ui, style, &[HOLD], patches);
        }
        if plan.ends_on || plan.starts_on {
            self.style_rows(ui, style, &[EASE], patches);
        }
        if plan.toward == Toward::Up {
            self.style_rows(ui, style, &ROLL, patches);
        }
        self.speed_row(ui, clip, &plan);
    }

    /// How fast it goes, which can be asked for, and the lengths of the clip that make that a whole
    /// number of pixels.
    fn speed_row(&mut self, ui: &mut Ui, clip: &Clip, plan: &RollPlan) {
        let project = self.doc.project().clone();
        let (w, h) = (project.width, project.height);
        let l = ui.label("Text speed");
        let extent = match self.titles.measured.of(plan, (w, h)) {
            Ok(Some(e)) => e,
            Ok(None) => {
                ui.label("There is no text to move.");
                ui.end_row();
                return;
            }
            Err(FontsWaiting) => {
                ui.label("This computer's fonts are still being read.");
                ui.ctx().request_repaint_after(Duration::from_millis(100));
                ui.end_row();
                return;
            }
        };
        let travel = plan.travel(extent, w, h);
        let rate = project.frame_rate;
        ui.vertical(|ui| {
            const KEY: &str = "speed";
            let saved = travel.speed;
            let mut v = self.inspector.title.number.filter(|(k, _)| *k == KEY).map_or(saved, |(_, v)| v);
            // (The arrow keys go by whole numbers, the only ones that are kept.)
            let step = if ui.memory(|m| m.has_focus(ui.next_auto_id())) { 1.0 } else { 0.1 };
            let field = egui::DragValue::new(&mut v).range(1.0..=9999.0).by_hand(ui, " pixels a frame");
            let r = ui.add(field.speed(step).max_decimals(2)).labelled_by(l.id);
            let r = r.on_hover_text(
                "Whole numbers move evenly. The clip is made as long as the speed takes; no other clip is moved.",
            );
            if r.changed() {
                self.inspector.title.number = Some((KEY, v));
            }
            if (r.drag_stopped() || r.lost_focus() || (r.changed() && !r.dragged() && !r.has_focus()))
                && let Some((_, v)) = self.inspector.title.number.take_if(|(k, _)| *k == KEY)
                && (v - saved).abs() > 0.005
            {
                let frames = plan.length_at(v.round() as i64, extent, w, h);
                self.pending.push(Command::TitleLength(clip.id.clone(), frames));
            }
            if plan.toward == Toward::Up {
                let line = f64::from(h) * plan.title.style.size / 100.0 * plan.title.look.line_spacing / 100.0;
                ui.label(format!("{:.1} lines a second", travel.speed * rate.as_f64() / line.max(1.0)));
            }
            if travel.speed > 0.0 && !travel.is_whole() {
                let why = "Not a whole number of pixels: slow text can look uneven. These lengths are even:";
                ui.label(RichText::new(why).small().color(theme::MUTED));
            }
            for whole in plan.whole_lengths(extent, w, h) {
                let set = format!("{} at {} px a frame", self.title_time(whole.frames), whole.speed);
                let hint = "Make the clip this long. Every step is then a whole number of pixels.";
                if ui.button(set).on_hover_text(hint).clicked() {
                    self.pending.push(Command::TitleLength(clip.id.clone(), whole.frames));
                }
            }
        });
        ui.end_row();
    }

    /// `frames` as a length on the sequence's clock, without the hours a title does not have.
    fn title_time(&self, frames: i64) -> String {
        let p = self.doc.project();
        let long = splice_model::timecode::format(frames, p.frame_rate, p.uses_drop_frame());
        long.strip_prefix("00:").unwrap_or(&long).to_owned()
    }

    /// Makes title `id` `frames` long (its end is trimmed; no other clip is moved).
    pub(crate) fn title_length(&mut self, id: &ClipId, frames: i64) -> Result<(), String> {
        let project = self.doc.project().clone();
        let clip = project.clip(id).ok_or("That clip is gone.")?;
        let rate = project.frame_rate;
        let start = rate.frame_ceil(clip.start);
        let end = rate.frames(start + frames);
        let on = |c: &&std::sync::Arc<Clip>| {
            c.id != *id && c.track == clip.track && c.kind != ClipKind::Audio && c.start >= clip.end() && c.start < end
        };
        if let Some(next) = project.clips.iter().filter(on).map(|c| c.start).min() {
            let (needs, room) = (self.title_time(frames), self.title_time(rate.frame_floor(next) - start));
            return Err(format!(
                "There is no room: the title would be {needs} long, and the next clip on its track begins after {room}. \
                 Move that clip, or put the title on a track of its own."
            ));
        }
        self.run(Command::Trim { id: id.clone(), edge: Edge::End, at: end, ripple: false, linked: false })
    }
}
