//! The inspector's rows for a title that rolls or crawls: which way, whether it starts and ends
//! on the frame, its rest and ease, a roll's columns and headings; how fast it goes, which
//! follows the clip's length, with the lengths that give a whole number of pixels a frame; and
//! its text from a file.

use std::path::Path;
use std::time::Duration;

use egui::{RichText, Ui};
use splice_engine::plan::{RollPlan, Toward, title_roll};
use splice_engine::roll::Extent;
use splice_model::ClipId;
use splice_model::edit::Edge;
use splice_model::edit::titles::{MOTIONS, ROLL_TEXT_LIMIT, StyleOf, TITLE_TEXT_LIMIT, TitlePatch};
use splice_model::schema::Clip;

use crate::app::SpliceApp;
use crate::commands::Command;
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
    /// `Err`: the computer's fonts are still being read.
    fn of(&mut self, plan: &RollPlan, size: (u32, u32)) -> Result<Option<Extent>, ()> {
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
    let line = clip.title.as_deref()?.lines().find(|l| !l.trim().is_empty())?.trim();
    let heading =
        line.strip_prefix(splice_engine::roll::HEADING).filter(|_| StyleOf::clip(clip).choice("motion") == "roll");
    let line = heading.unwrap_or(line);
    Some(line.char_indices().nth(NAME).map_or(line, |(end, _)| &line[..end]))
}

/// How many characters the text field of a title with this style takes.
pub(crate) fn text_limit(style: StyleOf<'_>) -> usize {
    if style.choice("motion") == MOTIONS[0] { TITLE_TEXT_LIMIT } else { ROLL_TEXT_LIMIT }
}

/// The text of a file of credits: UTF-8, or the UTF-16 a spreadsheet writes "Unicode text" in.
pub fn read_text(path: &Path) -> Result<String, String> {
    use std::io::Read as _;
    let fail = |e: std::io::Error| format!("Could not read {}: {e}", path.display());
    // (A character is at most two bytes there and one here.)
    let most = ROLL_TEXT_LIMIT * 2 + 2;
    let mut bytes = Vec::new();
    std::fs::File::open(path).map_err(fail)?.take(most as u64 + 1).read_to_end(&mut bytes).map_err(fail)?;
    let wide = |of: fn([u8; 2]) -> u16| {
        let (pairs, rest) = bytes[2..].as_chunks::<2>();
        let units: Vec<u16> = pairs.iter().map(|p| of(*p)).collect();
        String::from_utf16(&units).ok().filter(|_| rest.is_empty())
    };
    let text = match bytes.as_slice() {
        _ if bytes.len() > most => None,
        [0xff, 0xfe, ..] => wide(u16::from_le_bytes),
        [0xfe, 0xff, ..] => wide(u16::from_be_bytes),
        [0xef, 0xbb, 0xbf, rest @ ..] => std::str::from_utf8(rest).ok().map(str::to_owned),
        all => std::str::from_utf8(all).ok().map(str::to_owned),
    };
    let text = match text {
        _ if bytes.len() > most => return Err("The file is too long for a title.".into()),
        Some(t) if !t.contains('\0') => t,
        _ => return Err("The file is not text.".into()),
    };
    // (A line at the end of the file is not one more line.)
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    Ok(text.strip_suffix('\n').unwrap_or(&text).to_owned())
}

impl SpliceApp {
    /// Puts the text of a file in title `id` (one edit).
    pub fn load_title_text(&mut self, id: &ClipId, path: &Path) -> Result<(), String> {
        let text = read_text(path)?;
        if text.trim().is_empty() {
            return Err("There is no text in the file.".into());
        }
        self.run(Command::SetTitle(id.clone(), Box::new(TitlePatch { text: Some(text), ..Default::default() })))?;
        self.inspector.title.text = None;
        Ok(())
    }

    /// The button that puts a file's text in title `clip`, and how a roll reads its text.
    pub(crate) fn title_text_file(&mut self, ui: &mut Ui, clip: &Clip, style: StyleOf<'_>) {
        let moves = style.choice("motion") != MOTIONS[0];
        let hint = "Take the text from a text file, or from a spreadsheet saved as text";
        if moves && ui.button("Load text…").on_hover_text(hint).clicked() {
            self.open_file_dialog(crate::dialogs::Purpose::TitleText(clip.id.clone()));
        }
        if style.choice("motion") == "roll" {
            let how = "Role, tab, name: two columns.\n# and a space before a line: a heading.";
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

    /// How fast it goes, and the lengths of the clip that make that a whole number of pixels.
    fn speed_row(&mut self, ui: &mut Ui, clip: &Clip, plan: &RollPlan) {
        let project = self.doc.project().clone();
        let (w, h) = (project.width, project.height);
        ui.label("Speed");
        let extent = match self.titles.measured.of(plan, (w, h)) {
            Ok(Some(e)) => e,
            Ok(None) => {
                ui.label("There is no text to move.");
                ui.end_row();
                return;
            }
            Err(()) => {
                ui.label("This computer's fonts are still being read.");
                ui.ctx().request_repaint_after(Duration::from_millis(100));
                ui.end_row();
                return;
            }
        };
        let travel = plan.travel(extent, w, h);
        let rate = project.frame_rate;
        let mut says = format!("{} pixels a frame", (travel.speed * 100.0).round() / 100.0);
        if plan.toward == Toward::Up {
            let line = f64::from(h) * plan.title.style.size / 100.0 * plan.title.look.line_spacing / 100.0;
            let lines = travel.speed * rate.as_f64() / line.max(1.0);
            says += &format!(", {lines:.1} lines a second");
        }
        ui.vertical(|ui| {
            ui.label(says);
            if travel.speed > 0.0 && !travel.is_whole() {
                let why = "Not a whole number of pixels: slow text can look uneven. These lengths are even:";
                ui.label(RichText::new(why).small().color(theme::MUTED));
            }
            for whole in plan.whole_lengths(extent, w, h) {
                // (Without the hours a title does not have.)
                let long = splice_model::timecode::format(whole.frames, rate, project.uses_drop_frame());
                let long = long.strip_prefix("00:").unwrap_or(&long);
                let set = format!("{long} at {} px a frame", whole.speed);
                let hint = "Make the clip this long. Every step is then a whole number of pixels.";
                if ui.button(set).on_hover_text(hint).clicked() {
                    self.pending.push(Command::TitleLength(clip.id.clone(), whole.frames));
                }
            }
        });
        ui.end_row();
    }

    /// Makes title `id` `frames` long (its end is trimmed).
    pub(crate) fn title_length(&mut self, id: &ClipId, frames: i64) -> Result<(), String> {
        let project = self.doc.project().clone();
        let start = project.clip(id).ok_or("That clip is gone.")?.start;
        let rate = project.frame_rate;
        let end = rate.frames(rate.frame_ceil(start) + frames);
        self.run(Command::Trim { id: id.clone(), edge: Edge::End, at: end, ripple: false, linked: false })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_of_credits_is_read_as_text_editors_and_spreadsheets_write_it() {
        let dir = std::env::temp_dir().join(format!("splice-roll-text-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let read = |bytes: &[u8]| {
            let path = dir.join("credits.txt");
            std::fs::write(&path, bytes).unwrap();
            read_text(&path)
        };
        let want = "Regie\tŽofia\n\nTon\tJürgen";
        assert_eq!(read(format!("{}\r\n", want.replace('\n', "\r\n")).as_bytes()).unwrap(), want);
        assert_eq!(read(format!("\u{feff}{want}").as_bytes()).unwrap(), want);
        let wide = |of: fn(u16) -> [u8; 2]| format!("\u{feff}{want}").encode_utf16().flat_map(of).collect::<Vec<u8>>();
        assert_eq!(read(&wide(u16::to_le_bytes)).unwrap(), want);
        assert_eq!(read(&wide(u16::to_be_bytes)).unwrap(), want);
        assert!(read(b"\x89PNG\r\n\x1a\n\0\0\0").unwrap_err().contains("not text"));
        assert!(read(&wide(u16::to_le_bytes)[..7]).unwrap_err().contains("not text"));
        assert!(read(&vec![b'a'; 200_000]).unwrap_err().contains("too long"));
        assert!(read_text(&dir.join("none.txt")).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }
}
