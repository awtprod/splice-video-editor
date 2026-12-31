//! The assistant's panel: the chat, what it asks leave for, the field to write in, and the
//! settings of the model it talks to.

use std::sync::mpsc::{Receiver, TryRecvError};

use egui::{Align, Button, Key, KeyboardShortcut, Layout, Modifiers, RichText, TextEdit, Ui};

use super::folders::Touches;
use super::http::{Address, Failure, list_models};
use super::ideas::Pointed;
use super::keys::{Key as ApiKey, Known};
use super::service::Service;
use super::{Entry, Step, dollars, wire};
use crate::app::{SpliceApp, Tab};
use crate::icons::{self, Icon};
use crate::theme;

/// The models a service has, for the address and key they were asked with.
#[derive(Default)]
enum Models {
    #[default]
    None,
    Coming(Receiver<Result<Vec<String>, Failure>>),
    Here(Vec<String>),
    Failed(String),
}

/// The field's name, and that of what is in its place while the key is looked for.
const DRAFT: &str = "assistant-draft";

/// What the panel keeps between frames.
#[derive(Default)]
pub struct View {
    /// What is being written.
    pub draft: String,
    pub(super) attach: bool,
    /// What the user points at with it.
    pub about: Vec<Pointed>,
    /// What was written while it worked, to be sent when that is done.
    pub(super) next: Vec<Next>,
    settings: bool,
    /// What was missing when the settings last opened by themselves.
    missed: Option<String>,
    /// The key being typed, and the address and model being changed.
    key: String,
    address: Option<String>,
    /// What is wrong with the address last given, which is not kept.
    bad_address: Option<String>,
    model: Option<String>,
    models: Models,
    /// What `models` was asked of.
    asked_of: String,
    /// The field takes the keyboard next frame.
    focus: bool,
    /// Its panel has a place of its own, and is to be taken away.
    pub(crate) alone: bool,
    pub(crate) hide: bool,
    /// How long the chat was when the changes asked about were last brought into view.
    shown: usize,
    /// Whether every kept chat goes is being asked.
    clearing: bool,
    /// Why the last message was not sent.
    pub(super) trouble: Option<String>,
}

/// A message that waits its turn.
pub(super) struct Next {
    pub text: String,
    pub attach: bool,
    pub about: Vec<Pointed>,
}

impl View {
    pub(super) fn take_models(&mut self) {
        if let Models::Coming(rx) = &self.models {
            self.models = match rx.try_recv() {
                Ok(Ok(m)) => Models::Here(m),
                Ok(Err(f)) => Models::Failed(f.text),
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => Models::Failed("The models could not be listed.".into()),
            };
        }
    }
}

impl SpliceApp {
    /// Brings the assistant to the front, ready to be written to.
    pub fn show_assistant(&mut self) {
        self.show_tab(Tab::Assistant);
        self.agent.view.focus = true;
    }

    /// The assistant's panel.
    pub fn assistant_ui(&mut self, ui: &mut Ui) {
        let missing = self.assistant_missing();
        // (Whether there is a chat to write in, or a key to ask for first, is not known yet.)
        let waits = missing.as_deref().is_some_and(|m| [super::LOOKING, super::SILENT].contains(&m));
        // (They open once for what is missing, and stay until "Done": where a key went is said there.)
        if !waits && self.agent.view.missed != missing {
            self.agent.view.settings |= missing.is_some();
            self.agent.view.missed = missing.clone();
        }
        let settings = self.agent.view.settings;
        egui::Panel::top("assistant-head").show_separator_line(false).show(ui, |ui| {
            self.assistant_head(ui, settings, missing.as_deref());
        });
        if settings {
            egui::ScrollArea::vertical().id_salt("assistant-settings").auto_shrink([false, true]).show(ui, |ui| {
                self.assistant_settings(ui, missing.as_deref().filter(|m| *m != super::LOOKING));
            });
            return;
        }
        egui::Panel::bottom("assistant-field").show(ui, |ui| match &missing {
            Some(m) => self.assistant_lacks(ui, m),
            None => self.assistant_field(ui),
        });
        egui::CentralPanel::no_frame().show(ui, |ui| {
            egui::ScrollArea::vertical()
                .id_salt("assistant-log")
                .auto_shrink([false, false])
                .stick_to_bottom(true)
                .show(ui, |ui| {
                    ui.add_space(4.0);
                    // (Clear of the bar that comes up at the side.)
                    ui.set_max_width(ui.available_width() - 8.0);
                    if missing.is_none() || self.agent.log().iter().any(|e| matches!(e, Entry::You { .. })) {
                        self.assistant_log(ui);
                    }
                    ui.add_space(6.0);
                });
        });
    }

    fn assistant_head(&mut self, ui: &mut Ui, settings: bool, missing: Option<&str>) {
        let ready = missing.is_none();
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let looks = missing == Some(super::LOOKING);
                if self.agent.view.alone && !ready && !looks && (settings || missing == Some(super::SILENT)) {
                    let tip = "No assistant: its column goes away. Window > Show Assistant brings it back.";
                    if ui.button("Hide").on_hover_text(tip).clicked() {
                        self.agent.view.hide = true;
                    }
                }
                if settings {
                    let done = match ready {
                        true => Button::new(RichText::new("Done").strong()).fill(theme::ACCENT_DARK),
                        false => Button::new("Done"),
                    };
                    // (A key that was pasted and not saved yet is one they want.)
                    if ui.add(done).clicked() && self.keep_typed_key() {
                        self.agent.view.settings = false;
                        self.agent.view.focus = true;
                    }
                } else if ui.add_enabled(!self.agent.log().is_empty(), Button::new("New chat")).clicked() {
                    self.begin_chat();
                    self.agent.view.focus = true;
                }
                if !settings {
                    self.earlier_chats(ui);
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    if settings {
                        if ready {
                            ui.strong("Settings");
                        }
                        return;
                    }
                    let s = &self.prefs.assistant;
                    let model = Button::new(s.model()).truncate();
                    let r = ui.add_enabled(!self.agent.busy(), model);
                    if r.on_hover_text(format!("{}: the model and its settings", s.service.name())).clicked() {
                        self.agent.view.settings = true;
                    }
                });
            });
        });
        ui.add_space(2.0);
    }

    /// The project's kept chats.
    fn earlier_chats(&mut self, ui: &mut Ui) {
        let going = self.agent.shelf.going().map(str::to_string);
        if self.agent.shelf.chats.is_empty() && going.is_none() {
            return;
        }
        let (mut open, mut delete) = (None, None);
        ui.menu_button("Chats", |ui| {
            ui.set_max_width(300.0);
            if !self.agent.shelf.chats.is_empty() {
                ui.label(muted("Earlier chats about this project"));
            }
            for c in &self.agent.shelf.chats {
                ui.push_id(c.id(), |ui| {
                    ui.horizontal(|ui| {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if icons::button(ui, Icon::Remove, "Delete this chat", false).clicked() {
                                delete = Some(c.id().to_string());
                            }
                            let title =
                                Button::new(c.title()).truncate().min_size(egui::vec2(ui.available_width(), 0.0));
                            if ui.add(title).on_hover_text(c.when()).clicked() {
                                open = Some(c.id().to_string());
                                ui.close();
                            }
                        });
                    });
                });
            }
            if let Some(id) = going {
                if !self.agent.shelf.chats.is_empty() {
                    ui.separator();
                }
                if ui.button("Delete the chat that is open").clicked() {
                    delete = Some(id);
                    ui.close();
                }
            }
        });
        if let Some(id) = open {
            self.open_chat(&id);
        }
        if let Some(id) = delete {
            if self.agent.shelf.going() == Some(id.as_str()) {
                self.stop_assistant();
                self.agent.new_chat();
            }
            self.agent.shelf.delete(&id, 0);
        }
    }

    // The chat.

    fn assistant_log(&mut self, ui: &mut Ui) {
        if !self.agent.log().iter().any(|e| matches!(e, Entry::You { .. })) {
            self.assistant_welcome(ui);
        }
        let mut undo = false;
        let mut go = None;
        let mut settings = false;
        let last_change = self.agent.log().iter().rposition(|e| *e == Entry::Changed);
        let undoes = self.assistant_undoes();
        let log = self.agent.log();
        // How many of the same step in a row are behind this one.
        let mut same = 0;
        for (i, e) in log.iter().enumerate() {
            if let Entry::Did { step, .. } = e {
                // (What waits for a word is in the question below.)
                if *step == Step::Waiting {
                    continue;
                }
                if *step == Step::Done && log.get(i + 1) == Some(e) {
                    same += 1;
                    continue;
                }
            }
            let times = std::mem::take(&mut same) + 1;
            ui.push_id(i, |ui| match e {
                Entry::You { text, about, picture } => {
                    ui.add_space(8.0);
                    egui::Frame::new().fill(theme::PANEL2).corner_radius(6).inner_margin(8).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        for a in about {
                            ui.add(egui::Label::new(RichText::new(a).small().color(theme::ACCENT)).wrap());
                        }
                        ui.add(egui::Label::new(RichText::new(text).color(theme::TEXT)).wrap());
                        if *picture {
                            ui.label(RichText::new("With the frame at the playhead").small().color(theme::MUTED));
                        }
                    });
                    ui.add_space(4.0);
                }
                Entry::Said(text) => {
                    ui.add_space(4.0);
                    go = super::words::show(ui, text, self.doc.project()).or(go);
                    ui.add_space(2.0);
                }
                Entry::Did { says, step } if times > 1 => step_line(ui, &format!("{says} ({times} times)"), step),
                Entry::Did { says, step } => step_line(ui, says, step),
                Entry::Note { text, error, settings: go } => {
                    ui.add_space(4.0);
                    let color = if *error { theme::WARN } else { theme::MUTED };
                    ui.add(egui::Label::new(RichText::new(text).color(color)).wrap());
                    settings |= *go && ui.button("Settings").clicked();
                }
                Entry::Changed if Some(i) == last_change => {
                    ui.add_space(4.0);
                    ui.horizontal_wrapped(|ui| {
                        let keys = self.keymap.keys_of(crate::keymap::Action::Undo);
                        let (steps, around) = self.agent.steps_here();
                        let parts = steps > 1;
                        let text = match (parts, around) {
                            (true, _) => "Undo the last of these changes",
                            (false, true) => "Undo the changes in this sequence",
                            (false, false) => "Undo these changes",
                        };
                        let mut r = ui.add_enabled(undoes, Button::new(text).shortcut_text(keys));
                        if parts {
                            r = r.on_hover_text(
                                "You changed something in between. Undo again for what was before that.",
                            );
                        } else if around {
                            r = r.on_hover_text("What was changed in the sequence around it is undone there.");
                        }
                        undo |= r.on_disabled_hover_text("The project has changed since.").clicked();
                    });
                }
                Entry::Changed => {}
            });
        }
        if let Some(doing) = self.agent.doing() {
            let doing = match self.map_progress() {
                Some((done, of)) if of > 0 => format!("{doing} {done} of {of} frames"),
                _ => doing.to_string(),
            };
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.spinner();
                ui.add(egui::Label::new(RichText::new(doing).color(theme::MUTED)).wrap());
            });
        }
        self.assistant_asks(ui);
        if let Some(t) = go {
            self.pending.push(crate::commands::Command::Seek(t));
        }
        if undo {
            self.pending.push(crate::commands::Command::Action(crate::keymap::Action::Undo));
        }
        self.agent.view.settings |= settings;
    }

    fn assistant_welcome(&mut self, ui: &mut Ui) {
        ui.add_space(8.0);
        ui.label(RichText::new("What should be done?").strong());
        ui.add(
            egui::Label::new(muted(
                "It edits the open project with you: cuts, colour, effects, sound, titles, export.",
            ))
            .wrap(),
        );
        ui.add_space(6.0);
        for idea in self.ideas() {
            if ui.add(Button::new(idea).wrap().min_size(egui::vec2(ui.available_width(), 0.0))).clicked() {
                self.agent.view.draft = idea.into();
                self.agent.view.focus = true;
            }
        }
        ui.add_space(6.0);
    }

    /// The changes that wait for the user's word.
    fn assistant_asks(&mut self, ui: &mut Ui) {
        let asked: Vec<(String, bool)> = self.agent.asked().into_iter().map(|(s, f)| (s.to_string(), f)).collect();
        if asked.is_empty() {
            return;
        }
        let files = asked.iter().any(|a| a.1);
        let touched = self.agent.asked_files();
        let mut reads = self.agent.asked_reads();
        reads.dedup();
        let writes = touched.iter().any(|t| matches!(t, Touches::Writes(_)));
        let mut word = None;
        ui.add_space(6.0);
        let frame = egui::Frame::new().stroke(egui::Stroke::new(1.0, theme::ACCENT)).corner_radius(6).inner_margin(8);
        let shown = frame.show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.strong(match (files, asked.len()) {
                (true, _) if !reads.is_empty() || writes => "Is this all right with your files?",
                (true, _) => "Is this all right?",
                (_, 1) => "Make this change?",
                _ => "Make these changes?",
            });
            for (says, _) in &asked {
                ui.add(egui::Label::new(format!("• {says}")).wrap());
            }
            for then in reads {
                ui.add(egui::Label::new(muted(then)).wrap());
            }
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add(
                        Button::new(RichText::new(if files { "Allow" } else { "Apply" }).strong())
                            .fill(theme::ACCENT_DARK),
                    )
                    .clicked()
                {
                    word = Some((true, false));
                }
                let all = "Apply all";
                if !files && ui.button(all).on_hover_text("And do not ask again until this request is done.").clicked()
                {
                    word = Some((true, true));
                }
                let r = files && writes && {
                    let r = ui.button("Allow for this chat");
                    r.on_hover_text("And do not ask again about new files in that folder. A file that is there is never written over.").clicked()
                };
                if r {
                    word = Some((true, true));
                }
                if ui.button("Skip").clicked() {
                    word = Some((false, false));
                }
            });
        });
        // (Brought into view once, when it appears.)
        let now = self.agent.log().len();
        if self.agent.view.shown != now {
            self.agent.view.shown = now;
            shown.response.scroll_to_me(Some(Align::BOTTOM));
        }
        if let Some((make, all)) = word {
            self.answer_assistant(make, all);
            // (What is typed next is meant for the chat, not for the timeline's keys.)
            self.agent.view.focus = true;
        }
    }

    // The field.

    /// In the field's place while something is missing: nothing can be written there, and what is
    /// typed all the same does not reach the timeline.
    fn assistant_lacks(&mut self, ui: &mut Ui, missing: &str) {
        ui.add_space(6.0);
        let line = if missing == super::LOOKING {
            let line = ui.horizontal(|ui| {
                ui.spinner();
                ui.label(muted(missing));
            });
            line.response
        } else {
            ui.add(egui::Label::new(RichText::new(missing).color(theme::WARN)).wrap())
        };
        let r = ui.interact(line.rect, egui::Id::unique(DRAFT), egui::Sense::focusable_noninteractive());
        if missing != super::LOOKING {
            ui.horizontal(|ui| {
                if missing == super::SILENT && ui.button("Try again").clicked() {
                    self.agent.keys.ask_again();
                }
                self.agent.view.settings |= ui.button("Settings").clicked();
            });
        }
        if std::mem::take(&mut self.agent.view.focus) {
            r.request_focus();
        }
        ui.add_space(6.0);
    }

    fn assistant_field(&mut self, ui: &mut Ui) {
        ui.add_space(6.0);
        let busy = self.agent.busy();
        self.assistant_waiting(ui);
        self.assistant_about(ui);
        let newline = KeyboardShortcut::new(Modifiers::SHIFT, Key::Enter);
        let hint = if busy { "What comes next…" } else { "Ask for an edit…" };
        let field = TextEdit::multiline(&mut self.agent.view.draft)
            .id(egui::Id::unique(DRAFT))
            .hint_text(hint)
            .desired_width(f32::INFINITY)
            .desired_rows(2)
            .return_key(newline);
        let r = egui::ScrollArea::vertical()
            .id_salt("assistant-draft-scroll")
            .max_height(140.0)
            .auto_shrink([false, true])
            .show(ui, |ui| ui.add(field))
            .inner;
        if std::mem::take(&mut self.agent.view.focus) {
            r.request_focus();
        }
        let mut send = r.has_focus() && ui.input(|i| i.key_pressed(Key::Enter) && i.modifiers.is_none());
        ui.horizontal(|ui| {
            ui.checkbox(&mut self.agent.view.attach, "Attach frame").on_hover_text(format!(
                "Sends the frame at the playhead with your message to {}.",
                self.assistant_host()
            ));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let some = !self.agent.view.draft.trim().is_empty();
                let (label, about) = match busy {
                    true => ("Send next", "Enter. It is sent when this is done."),
                    false => ("Send", "Enter. Shift+Enter starts a new line."),
                };
                if !busy || some {
                    let b = Button::new(RichText::new(label).strong()).fill(theme::ACCENT_DARK);
                    send |= ui.add_enabled(some, b).on_hover_text(about).clicked();
                }
                if busy && ui.button("Stop").on_hover_text("What is done stays, as one undo step.").clicked() {
                    self.stop_assistant();
                }
            });
        });
        ui.horizontal_wrapped(|ui| {
            let mut ask = !self.prefs.assistant.at_once;
            let r = ui.checkbox(&mut ask, "Ask before changes");
            if r.on_hover_text("Shows each change before it is made. Files are always asked about.").changed() {
                self.prefs.assistant.at_once = !ask;
                self.save_prefs();
            }
            let mut see = self.prefs.assistant.may_see();
            let r = ui.checkbox(&mut see, "May see pictures");
            let about = format!(
                "Lets it look at frames of your project whenever it needs to. They are sent to {}.",
                self.assistant_host()
            );
            if r.on_hover_text(about).changed() {
                self.prefs.assistant.let_see(see);
                self.save_prefs();
            }
        });
        if let Some(t) = &self.agent.view.trouble {
            ui.add(egui::Label::new(RichText::new(t).color(theme::WARN)).wrap());
        }
        let (usage, cost) = self.agent.usage();
        if usage.total() > 0 {
            // (What is read again from the service's cache costs a fraction, and is most of it.)
            let tokens = format!("{} tokens", thousands(usage.total() - usage.cached));
            let text = cost.map_or(tokens.clone(), |c| format!("{tokens}, {}", dollars(c)));
            ui.label(muted(&format!("This chat: {text}"))).on_hover_text(format!(
                "{} read, {} written, and {} read again from the service's cache. An answer that was stopped is not counted.",
                thousands(usage.input + usage.stored),
                thousands(usage.output),
                thousands(usage.cached)
            ));
        }
        ui.add_space(2.0);
        if send && busy {
            let v = &mut self.agent.view;
            let text = std::mem::take(&mut v.draft).trim().to_string();
            if !text.is_empty() {
                v.next.push(Next { text, attach: std::mem::take(&mut v.attach), about: std::mem::take(&mut v.about) });
            }
            v.focus = true;
        } else if send {
            let (text, attach) = (self.agent.view.draft.trim().to_string(), self.agent.view.attach);
            self.agent.view.trouble = self.tell_assistant(&text, attach).err();
            if self.agent.view.trouble.is_none() {
                self.agent.view.draft.clear();
                self.agent.view.attach = false;
            }
            self.agent.view.focus = true;
        }
    }

    /// The messages that wait their turn.
    fn assistant_waiting(&mut self, ui: &mut Ui) {
        let mut back = None;
        for (i, n) in self.agent.view.next.iter().enumerate() {
            ui.push_id(("next", i), |ui| {
                let r = chip(
                    ui,
                    &format!("Next: {}", n.text.split_whitespace().collect::<Vec<_>>().join(" ")),
                    "Take it back",
                );
                if r {
                    back = Some(i);
                }
            });
        }
        if let Some(i) = back {
            let n = self.agent.view.next.remove(i);
            let v = &mut self.agent.view;
            if v.draft.trim().is_empty() {
                (v.draft, v.attach, v.about, v.focus) = (n.text, n.attach, n.about, true);
            }
        }
    }

    /// What the user points at with the message.
    fn assistant_about(&mut self, ui: &mut Ui) {
        let mut off = None;
        for (i, a) in self.agent.view.about.iter().enumerate() {
            ui.push_id(("about", i), |ui| {
                if chip(ui, &a.label, "Leave it out") {
                    off = Some(i);
                }
            });
        }
        if let Some(i) = off {
            self.agent.view.about.remove(i);
        }
    }

    fn assistant_host(&self) -> String {
        self.prefs.assistant.at().map_or("the service".into(), |a| a.host().to_string())
    }

    // The settings.

    fn assistant_settings(&mut self, ui: &mut Ui, missing: Option<&str>) {
        // (Clear of the bar that comes up at the side.)
        ui.set_max_width(ui.available_width() - 8.0);
        let before = self.prefs.assistant.clone();
        let words = |ui: &mut Ui, t: &str| ui.add(egui::Label::new(t).wrap());
        if missing.is_some() && self.agent.log().is_empty() {
            ui.label(RichText::new("Edit by asking").strong().size(16.0));
            words(
                ui,
                "Say what you want in your own words. You see each change on the timeline, and one undo takes all of a request back.",
            );
            ui.add_space(4.0);
            for example in ["Cut the long pauses.", "Blur the number plate and follow it.", "Export it for YouTube."] {
                ui.add(egui::Label::new(RichText::new(format!("“{example}”")).italics().color(theme::ACCENT)).wrap());
            }
            ui.add_space(8.0);
            ui.add(egui::Label::new(muted("It works with a model of your choice: with your own key for a service, or with one that runs on this computer.")).wrap());
        } else {
            ui.add(egui::Label::new(muted("The model that answers, and what it may do.")).wrap());
        }
        ui.add_space(8.0);

        ui.label("Service");
        egui::ComboBox::from_id_salt("assistant-service")
            .selected_text(self.prefs.assistant.service.name())
            .width(ui.available_width())
            .show_ui(ui, |ui| {
                for s in Service::ALL {
                    ui.selectable_value(&mut self.prefs.assistant.service, s, s.name());
                }
            });
        if self.prefs.assistant.service != before.service {
            let v = &mut self.agent.view;
            (v.address, v.model, v.models, v.bad_address) = (None, None, Models::None, None);
            v.key.clear();
        }
        ui.add_space(6.0);

        let at = &self.prefs.assistant;
        let usual = at.service != Service::Other && at.address() == at.service.address();
        if !usual {
            self.assistant_address(ui);
        }
        self.assistant_key(ui);
        if let Some(m) = missing {
            ui.add(egui::Label::new(RichText::new(m).color(theme::ACCENT)).wrap());
            ui.add_space(6.0);
        }
        // (What few change is out of the way of the others.)
        if missing.is_none() || self.prefs.assistant.model().is_empty() {
            self.assistant_model(ui);
        } else {
            ui.collapsing("Another model", |ui| self.assistant_model(ui));
        }
        if usual {
            ui.collapsing("Another address", |ui| self.assistant_address(ui));
        }

        ui.separator();
        let host = self.assistant_host();
        ui.add(egui::Label::new(muted(&format!("What you write goes to {host}, with what the assistant looks up in your project: names, times, settings, captions, what is said once it is transcribed. Pictures only when you attach a frame or allow it. Sound never."))).wrap());
        ui.add_space(6.0);
        if missing.is_none() {
            self.assistant_more(ui);
        } else {
            ui.collapsing("More", |ui| self.assistant_more(ui));
        }
        ui.add_space(8.0);
        if self.prefs.assistant != before {
            let a = &self.prefs.assistant;
            let other = a.service != before.service || a.model() != before.model() || a.address() != before.address();
            if other && !self.agent.log().is_empty() {
                // (The other one is told what was said, and not in the first one's own form.)
                self.stop_assistant();
                self.agent.talk.clear();
            }
            self.save_prefs();
        }
    }

    /// The kept chats, and other programs.
    fn assistant_more(&mut self, ui: &mut Ui) {
        let mut keep = !self.prefs.assistant.keep_none;
        let r = ui.checkbox(&mut keep, "Keep chats on this computer");
        if r.on_hover_text(
            "What was said and done, for each project, in Splice's settings folder: only you can read it. No pictures.",
        )
        .changed()
        {
            self.prefs.assistant.keep_none = !keep;
        }
        ui.horizontal_wrapped(|ui| {
            if !self.agent.view.clearing {
                self.agent.view.clearing = ui.button("Delete all kept chats…").clicked();
                return;
            }
            ui.label("Those of every project?");
            let yes = ui.button("Delete them").clicked();
            if yes {
                self.agent.shelf.clear(self.agent.log.len());
            }
            self.agent.view.clearing = !(yes || ui.button("Keep them").clicked());
        });
        ui.add_space(8.0);
        self.outside_settings(ui);
    }

    fn assistant_address(&mut self, ui: &mut Ui) {
        let service = self.prefs.assistant.service;
        let mut text = self.agent.view.address.clone().unwrap_or_else(|| self.prefs.assistant.address().to_string());
        ui.label("Address");
        let r = ui.add(
            TextEdit::singleline(&mut text)
                .id(egui::Id::unique("assistant-address"))
                .hint_text("https://example.com/v1")
                .desired_width(f32::INFINITY),
        );
        if r.changed() {
            self.agent.view.address = Some(text);
        }
        if r.lost_focus()
            && let Some(t) = self.agent.view.address.take()
        {
            // (What is no address is not kept: there may be a name and a password in it.)
            self.agent.view.bad_address = Address::parse(&t).err().filter(|_| !t.trim().is_empty());
            if self.agent.view.bad_address.is_none() {
                self.prefs.assistant.set_address(&t);
                self.agent.view.models = Models::None;
            }
        }
        if let Some(e) = &self.agent.view.bad_address {
            ui.add(egui::Label::new(RichText::new(e).color(theme::WARN)).wrap());
        }
        let own = service != Service::Other && self.prefs.assistant.address() != service.address();
        if own && ui.link("Back to the usual address").clicked() {
            self.prefs.assistant.set_address("");
            self.agent.view.bad_address = None;
            self.agent.view.models = Models::None;
        }
        ui.add_space(6.0);
    }

    /// Keeps the key in the field, if there is one; whether nothing was wrong with it.
    fn keep_typed_key(&mut self) -> bool {
        // (Out of the field in any case: a key is not to stay on a screen's memory.)
        let text = std::mem::take(&mut self.agent.view.key);
        let Ok(address) = self.prefs.assistant.at() else { return true };
        if text.trim().is_empty() {
            return true;
        }
        let Some(key) = ApiKey::new(&text) else {
            self.agent.keys.trouble = Some("That is no key: it has a space or a line break in it.".into());
            return false;
        };
        let wake = self.agent.wake();
        self.agent.keys.set(&address.origin, Some(key), &wake);
        self.agent.view.models = Models::None;
        true
    }

    fn assistant_key(&mut self, ui: &mut Ui) {
        let service = self.prefs.assistant.service;
        let Ok(address) = self.prefs.assistant.at() else { return };
        if service == Service::Ollama && address.is_here() {
            return;
        }
        let wake = self.agent.wake();
        let known = self.agent.keys.of(&address.origin, &wake);
        ui.label(if service.needs_key() { "Key" } else { "Key, if it asks for one" });
        let mut typed = false;
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let some = !self.agent.view.key.trim().is_empty();
                typed = some && ui.button("Save").clicked();
                let hint = if known.key().is_some() { "Another key" } else { "Paste it here" };
                let r = ui.add(
                    TextEdit::singleline(&mut self.agent.view.key)
                        .id(egui::Id::unique("assistant-key"))
                        .password(true)
                        .hint_text(hint)
                        .desired_width(f32::INFINITY),
                );
                typed |= some && r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            });
        });
        if typed {
            self.keep_typed_key();
        }
        match &known {
            Known::Kept(_) => ui.label(muted("Kept in this computer's keychain.")),
            Known::Session(_) if self.agent.keys.busy() && !self.agent.keys.silent() => ui.label(muted("Saving it…")),
            Known::Session(_) => {
                let why = self.agent.keys.trouble.as_ref().map_or(String::new(), |w| format!("{w} "));
                let text = format!("{why}The key is not saved: it is good until Splice is closed.");
                ui.add(egui::Label::new(RichText::new(text).color(theme::WARN)).wrap())
            }
            Known::Given(_, from) => ui.label(muted(&format!("From {from}."))),
            _ => ui.scope(|_| ()).response,
        };
        if let Some(t) = self.agent.keys.trouble.clone().filter(|_| !matches!(known, Known::Session(_))) {
            ui.add(egui::Label::new(RichText::new(t).color(theme::WARN)).wrap());
        }
        ui.horizontal(|ui| {
            if matches!(known, Known::Kept(_) | Known::Session(_)) && ui.button("Forget the key").clicked() {
                self.agent.keys.set(&address.origin, None, &wake);
            }
            let own = self.prefs.assistant.address() == service.address();
            if let Some(page) = service.key_page().filter(|_| own && known.key().is_none())
                && ui.link("Get a key").on_hover_text(page).clicked()
            {
                self.open_external(page);
            }
        });
        ui.add_space(6.0);
    }

    fn assistant_model(&mut self, ui: &mut Ui) {
        ui.label("Model");
        self.want_models();
        let now = self.prefs.assistant.model().to_string();
        let mut text = self.agent.view.model.clone().unwrap_or_else(|| now.clone());
        let r = ui.add(
            TextEdit::singleline(&mut text)
                .id(egui::Id::unique("assistant-model"))
                .hint_text("Its name")
                .desired_width(f32::INFINITY),
        );
        if r.changed() {
            self.agent.view.model = Some(text.clone());
        }
        if r.lost_focus()
            && let Some(t) = self.agent.view.model.take()
        {
            self.prefs.assistant.set_model(&t);
        }
        match &self.agent.view.models {
            Models::None => {}
            Models::Coming(_) => {
                ui.label(muted("Asking which there are…"));
            }
            Models::Failed(e) => {
                let again = ui.horizontal_wrapped(|ui| {
                    ui.add(egui::Label::new(muted(&format!("The models could not be listed. {e}"))).wrap());
                    ui.button("Try again").clicked()
                });
                if again.inner {
                    self.agent.view.models = Models::None;
                }
            }
            Models::Here(all) => {
                let mut picked = None;
                egui::ScrollArea::vertical().id_salt("assistant-models").max_height(150.0).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    for m in all {
                        if ui.selectable_label(*m == now, m).clicked() {
                            picked = Some(m.clone());
                        }
                    }
                });
                if let Some(m) = picked {
                    self.agent.view.model = None;
                    self.prefs.assistant.set_model(&m);
                }
            }
        }
        ui.add_space(6.0);
    }

    /// Asks the service which models it has, once for an address and a key.
    fn want_models(&mut self) {
        let s = &self.prefs.assistant;
        let Ok(address) = s.at() else { return };
        let (form, needs, wake) = (s.service.form(), s.service.needs_key(), self.agent.wake());
        let known = self.agent.keys.of(&address.origin, &wake);
        if matches!(known, Known::Unread | Known::Reading) || (needs && known.key().is_none()) {
            return;
        }
        if self.agent.view.asked_of == address.origin && !matches!(self.agent.view.models, Models::None) {
            return;
        }
        let key = known.key().map(|k| k.text().to_string());
        self.agent.view.asked_of = address.origin.clone();
        let headers = wire::headers(form, key.as_deref());
        self.agent.view.models = Models::Coming(list_models(address, headers, key, form, wake));
    }
}

/// A line in a frame of its own with a button that takes it away; whether that was pressed.
fn chip(ui: &mut Ui, text: &str, off: &str) -> bool {
    let frame = egui::Frame::new().fill(theme::PANEL2).corner_radius(4).inner_margin(egui::Margin::symmetric(6, 1));
    let r = frame.show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let off = icons::button(ui, Icon::Remove, off, false).clicked();
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    ui.add(egui::Label::new(RichText::new(text).color(theme::ACCENT)).truncate());
                });
                off
            })
            .inner
        })
        .inner
    });
    r.inner
}

fn step_line(ui: &mut Ui, says: &str, step: &Step) {
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        step_mark(ui, step);
        let text = match step {
            Step::Skipped => RichText::new(format!("{says} (not done)")).color(theme::MUTED),
            _ => RichText::new(says).color(theme::MUTED),
        };
        let r = ui.add(egui::Label::new(text).wrap());
        if let Step::Failed(why) = step {
            r.on_hover_text(why);
        }
    });
}

/// A tick, a cross, a dash or a dot. (Drawn: the interface's font has none of the first two.)
fn step_mark(ui: &mut Ui, step: &Step) {
    let side = ui.text_style_height(&egui::TextStyle::Body);
    let (r, _) = ui.allocate_exact_size(egui::vec2(10.0, side), egui::Sense::hover());
    let (c, p) = (r.center(), ui.painter());
    let line = |a: (f32, f32), b: (f32, f32), color| {
        p.line_segment([c + egui::vec2(a.0, a.1), c + egui::vec2(b.0, b.1)], egui::Stroke::new(1.5, color));
    };
    match step {
        Step::Waiting | Step::Running => {
            p.circle_filled(c, 1.5, theme::MUTED);
        }
        Step::Done => {
            line((-4.0, 0.0), (-1.0, 3.5), theme::ACCENT);
            line((-1.0, 3.5), (4.5, -3.5), theme::ACCENT);
        }
        Step::Failed(_) => {
            line((-3.5, -3.5), (3.5, 3.5), theme::WARN);
            line((-3.5, 3.5), (3.5, -3.5), theme::WARN);
        }
        Step::Skipped => line((-3.5, 0.0), (3.5, 0.0), theme::MUTED),
    }
}

fn muted(text: &str) -> RichText {
    RichText::new(text).small().color(theme::MUTED)
}

fn thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_numbers_are_grouped() {
        for (n, t) in [(0, "0"), (999, "999"), (1000, "1,000"), (1_234_567, "1,234,567")] {
            assert_eq!(thousands(n), t);
        }
    }
}
