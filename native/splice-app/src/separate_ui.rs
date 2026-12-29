//! Separated sound ([`crate::separate`]) in the inspector, the clip menu and the Export dialog.

use egui::{RichText, Ui};
use splice_audio::parts::{self, Heard};
use splice_model::ClipId;
use splice_model::edit::project_ops::ClipSound;
use splice_model::schema::{Clip, Media};
use splice_model::separate::{LOUDEST, SILENT, Separate, SeparateInto};

use crate::app::SpliceApp;
use crate::clip_menu::MenuTarget;
use crate::commands::Command;
use crate::export::ExportSettings;
use crate::separate::{Do, Look};
use crate::sound_fx::field;
use crate::theme;

/// The ways to take a sound apart, as the interface calls them.
const WAYS: [(SeparateInto, &str, &str); 2] = [
    (SeparateInto::Voice, "Isolate voice", "Takes the noise, music and room out from behind a voice"),
    (SeparateInto::Music, "Separate music", "Voice, drums, bass and the other instruments, each at its own level"),
];

/// A part of a separated sound as the user reads it.
pub(crate) fn part_name(into: SeparateInto, part: &str) -> &'static str {
    match (part, into) {
        ("voice", _) => "Voice",
        ("drums", _) => "Drums",
        ("bass", _) => "Bass",
        (_, SeparateInto::Voice) => "Everything else",
        _ => "Other instruments",
    }
}

fn megabytes(bytes: u64) -> String {
    match bytes as f64 / 1e6 {
        mb if mb < 10.0 => format!("{mb:.1} MB"),
        mb => format!("{mb:.0} MB"),
    }
}

impl SpliceApp {
    /// The clip menu's items.
    pub(crate) fn separate_section(&mut self, ui: &mut Ui, target: &MenuTarget) {
        let p = self.doc.project().clone();
        if target.clip.as_ref().and_then(|id| p.clip(id)).is_none_or(|c| !self.sounds(c)) {
            return;
        }
        let sounds = |id: &&ClipId| p.clip(id).is_some_and(|c| self.sounds(c));
        let clips: Vec<ClipId> = self.selection.iter().filter(sounds).cloned().collect();
        let can = clips.iter().filter_map(|id| p.clip(id)).map(|c| self.why_not_separate(c)).collect::<Vec<_>>();
        let why = can.iter().all(Option::is_some).then(|| can.first().copied().flatten()).flatten();
        for (into, name, tip) in WAYS {
            let r = ui.add_enabled(why.is_none(), egui::Button::new(name)).on_hover_text(tip);
            if r.on_disabled_hover_text(why.unwrap_or_default()).clicked() {
                self.pending.push(Command::Separate(Do::Into(clips.clone(), into)));
                ui.close();
            }
        }
        let separated = |id: &&ClipId| p.clip(id).is_some_and(|c| c.separate.is_some());
        if clips.iter().any(|id| separated(&id)) && ui.button("Do not separate the sound").clicked() {
            let set = clips.iter().filter(separated).map(|id| (id.clone(), None)).collect();
            self.pending.push(Command::Separate(Do::Set(set)));
            ui.close();
        }
    }

    /// The inspector's part of a clip's sound. A level that is held is put into `heard`, one that is let
    /// go into `sound`.
    pub(crate) fn separate_ui(&mut self, ui: &mut Ui, clip: &Clip, sound: &mut ClipSound, heard: &mut ClipSound) {
        let mut ask = None;
        let Some(now) = &clip.separate else {
            let why = self.why_not_separate(clip);
            ui.horizontal_wrapped(|ui| {
                for (into, name, tip) in WAYS {
                    let r = ui.add_enabled(why.is_none(), egui::Button::new(name)).on_hover_text(tip);
                    if r.on_disabled_hover_text(why.unwrap_or_default()).clicked() {
                        ask = Some(Do::Into(vec![clip.id.clone()], into));
                    }
                }
            });
            self.pending.extend(ask.map(Command::Separate));
            return;
        };
        ui.group(|ui| {
            ui.set_max_width(270.0);
            ui.strong(match now.into {
                SeparateInto::Voice => "Isolated voice",
                SeparateInto::Music => "Separated music",
            });
            egui::Grid::new(("separate", clip.id.as_str())).num_columns(2).spacing([10.0, 6.0]).show(ui, |ui| {
                for part in now.into.parts() {
                    let l = ui.label(part_name(now.into, part));
                    let f = field(ui, ui.scope_id().with(part), now.level(part), |v| {
                        crate::number::level_or_silent(v.range(SILENT..=LOUDEST).speed(0.2), SILENT)
                    });
                    f.response.labelled_by(l.id);
                    for (to, v) in [(&mut *sound, f.set), (&mut *heard, f.held)] {
                        if let Some(db) = v {
                            let mut s: Separate = now.clone();
                            s.set_level(part, (db * 10.0).round() / 10.0);
                            to.separate = Some(Some(s));
                        }
                    }
                    ui.end_row();
                }
            });
            ask = self.separate_state(ui, clip);
            if ui.button("Do not separate").on_hover_text("The clip is heard as it was recorded").clicked() {
                ask = Some(Do::Set(vec![(clip.id.clone(), None)]));
            }
        });
        self.pending.extend(ask.map(Command::Separate));
    }

    /// How far a clip's parts are, and what can be done about it.
    fn separate_state(&mut self, ui: &mut Ui, clip: &Clip) -> Option<Do> {
        let mut ask = None;
        let heard = parts::heard_by(self.doc.project(), clip, parts::NEAR);
        let looks: Vec<Option<Option<Look>>> = heard.iter().map(|h| self.look_at(h, ui.ctx())).collect();
        let small = |ui: &mut Ui, text: String, colour| {
            ui.add(egui::Label::new(RichText::new(text).small().color(colour)).wrap());
        };
        if let Some((what, done)) = self.separate.progress() {
            small(ui, format!("{what}: {:.0} %.", done * 100.0), theme::MUTED);
            if ui.small_button("Stop").clicked() {
                ask = Some(Do::Stop);
            }
        }
        if looks.contains(&None) {
            small(ui, "Looking for what is worked out…".into(), theme::MUTED);
            return ask;
        }
        if looks.iter().any(|l| *l == Some(None)) {
            small(ui, "Its file cannot be read.".into(), theme::WARN);
            return ask;
        }
        let looks: Vec<Look> = looks.into_iter().flatten().flatten().collect();
        let (missing, of) = looks.iter().fold((0, 0), |a, l| (a.0 + l.missing, a.1 + l.of));
        if missing > 0 {
            let what = match missing == of {
                true => "Not worked out yet: the clip is heard as it was recorded.".into(),
                false => {
                    format!("{} % is worked out: the rest is heard as it was recorded.", (of - missing) * 100 / of)
                }
            };
            small(ui, what, theme::WARN);
            if ask.is_none() && !self.separate.busy() && ui.button("Work it out").clicked() {
                ask = Some(Do::Work(vec![clip.id.clone()]));
            }
        }
        let (bytes, all) = looks.iter().fold((0, 0), |a, l| (a.0 + l.bytes, a.1.max(l.all)));
        if bytes > 0 {
            let button = egui::Button::new(RichText::new(format!("{} on the disk", megabytes(bytes))).small());
            egui::containers::menu::MenuButton::from_button(button).ui(ui, |ui| {
                if ui.button("Delete the parts of this clip's file").clicked() {
                    ask = Some(Do::Clear(clip.id.clone()));
                    ui.close();
                }
                if ui.button(format!("Delete those of all files ({})", megabytes(all))).clicked() {
                    ask = Some(Do::ClearAll);
                    ui.close();
                }
                small(ui, "The levels stay. The parts can be worked out again.".into(), theme::MUTED);
            });
        }
        ask
    }

    /// What an export is told of clips that would be heard as they are (looks at the disk).
    pub(crate) fn separated_not_ready(&self, s: &ExportSettings) -> Option<String> {
        s.mixdown.delivery()?;
        let p = self.doc.project();
        let selection: Vec<ClipId> = self.selection.iter().cloned().collect();
        let range = crate::export::span_range(p, s.span, &selection).ok()?;
        let find = |m: &Media| self.proxies.view().find(m, self.doc.base_dir()).map(|f| f.path);
        parts::said_not_ready(&parts::not_ready(self.proxies.view().parts.as_ref()?, p, range, &find))
    }

    /// In the Export dialog: which clips would be heard as they are.
    pub(crate) fn separate_export_ui(&mut self, ui: &mut Ui, s: &ExportSettings) {
        if s.mixdown.delivery().is_none() {
            return;
        }
        let p = self.doc.project().clone();
        let selection: Vec<ClipId> = self.selection.iter().cloned().collect();
        let Ok(range) = crate::export::span_range(&p, s.span, &selection) else { return };
        let heard: Vec<Heard> =
            parts::heard(&p, range, parts::NEAR).into_iter().filter(|h| h.separate.is_heard()).collect();
        let mut names: Vec<String> = Vec::new();
        let mut unknown = false;
        for h in &heard {
            match self.look_at(h, ui.ctx()) {
                None => unknown = true,
                Some(Some(l)) if l.missing > 0 && !names.contains(&h.media.name) => names.push(h.media.name.clone()),
                // (A file that is not here is said by the export itself.)
                _ => {}
            }
        }
        if let Some((what, done)) = self.separate.progress() {
            ui.label(RichText::new(format!("{what}: {:.0} %", done * 100.0)).color(theme::MUTED));
        }
        if let Some(what) = parts::said_not_ready(&names) {
            ui.horizontal_wrapped(|ui| {
                ui.colored_label(theme::WARN, what);
                if !self.separate.busy() && ui.button("Work it out").clicked() {
                    self.pending.push(Command::Separate(Do::WorkAll));
                }
            });
        } else if unknown {
            ui.label(RichText::new("Looking whether the separated sound is there…").color(theme::MUTED));
        }
    }
}
