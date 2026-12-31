//! The window about working with others: sharing, joining, who is here and what was done; and the
//! members at the end of the menu bar.

use std::time::{Duration, Instant};

use egui::{Label, RichText, Sense, Ui, vec2};
use splice_together::words::{HOST, Member, inside};

use super::marks::colour;
use super::{Do, State, find, who};
use crate::app::SpliceApp;
use crate::commands::Command;
use crate::theme;

const TITLE: &str = "Work together";
const WIDTH: f32 = 460.0;
/// How often it is looked which projects are shared on this computer.
const LOOKS: Duration = Duration::from_secs(2);
/// The longest invitation taken.
const LONGEST: usize = 4096;

/// What is typed in the window, and what it lists.
#[derive(Default)]
pub(super) struct Form {
    name: Option<String>,
    invitation: String,
    wrong: Option<String>,
    here: Vec<find::Found>,
    looked: Option<Instant>,
}

fn muted(ui: &mut Ui, text: impl Into<String>) {
    ui.add(Label::new(RichText::new(text).small().color(theme::MUTED)).wrap());
}

/// A button whose name says what it is about, for who hears the screen.
fn button(ui: &mut Ui, what: &str, about: &str) -> bool {
    let b = ui.button(what);
    let name = format!("{what} {about}");
    b.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &name));
    b.clicked()
}

/// A member's colour, as on the timeline.
fn dot(ui: &mut Ui, m: &Member) {
    let (r, _) = ui.allocate_exact_size(vec2(12.0, 12.0), Sense::hover());
    ui.painter().circle_filled(r.center(), 5.0, colour(m.id));
}

impl SpliceApp {
    pub(crate) fn together_window(&mut self, ctx: &egui::Context) {
        if !self.together.open {
            return;
        }
        let mut open = true;
        let mut asked = Vec::new();
        let mut form = std::mem::take(&mut self.together.form);
        egui::Window::new(TITLE)
            .collapsible(false)
            .resizable(false)
            .pivot(egui::Align2::CENTER_CENTER)
            .default_pos(ctx.content_rect().center())
            .open(&mut open)
            .show(ctx, |ui| {
                ui.set_width(WIDTH);
                match self.together.at.is_some() {
                    true => self.those_here(ui, &mut asked),
                    false => self.alone_yet(ui, &mut form, &mut asked),
                }
                ui.separator();
                ui.horizontal(|ui| {
                    if ui.button("Close").clicked() {
                        asked.push(Do::Close);
                    }
                    let Some(at) = &self.together.at else { return };
                    let what = if at.is_host() { "Stop sharing" } else { "Leave the project" };
                    let why = if at.is_host() {
                        "The others keep a copy of the project as it is now."
                    } else {
                        "What is open stays as a copy of your own."
                    };
                    if ui.button(what).on_hover_text(why).clicked() {
                        asked.push(Do::Leave);
                    }
                });
            });
        self.together.form = form;
        if !open {
            asked.push(Do::Close);
        }
        self.pending.extend(asked.into_iter().map(Command::Together));
    }

    /// Before anything is shared.
    fn alone_yet(&mut self, ui: &mut Ui, form: &mut Form, asked: &mut Vec<Do>) {
        ui.add(Label::new("Other people and AI agents can work in this project with you, all at the same time. Everybody sees a change as soon as it is made, and undo takes back only your own.").wrap());
        ui.add_space(6.0);
        let own = self.together_name();
        ui.horizontal(|ui| {
            let label = ui.label("Your name");
            let mut name = form.name.clone().unwrap_or_else(|| own.clone());
            let field = egui::TextEdit::singleline(&mut name).char_limit(40).desired_width(200.0);
            let field = ui.add(field).labelled_by(label.id).on_hover_text("What the others see you as.");
            if field.changed() {
                form.name = Some(name);
            }
            if field.lost_focus()
                && let Some(name) = form.name.take().filter(|n| *n != own)
            {
                asked.push(Do::Name(name));
            }
        });
        self.agents_switch(ui, asked);
        ui.add_space(4.0);
        let joining = self.together.joining.is_some();
        if ui.add_enabled(!joining, egui::Button::new("Share this project")).clicked() {
            asked.push(Do::Share);
        }
        ui.separator();
        ui.strong("Join somebody else's project");
        if joining {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Joining…");
                if button(ui, "Cancel", "joining") {
                    asked.push(Do::Leave);
                }
            });
            return;
        }
        if form.looked.is_none_or(|t| t.elapsed() > LOOKS) {
            (form.here, form.looked) = (find::here(&self.config_dir), Some(Instant::now()));
        }
        ui.ctx().request_repaint_after(LOOKS);
        if form.here.is_empty() {
            muted(ui, "No other window on this computer shares a project just now.");
        }
        for f in &form.here {
            ui.horizontal(|ui| {
                ui.label(&f.name);
                muted(ui, "on this computer");
                if button(ui, "Join", &f.name) {
                    asked.push(Do::Join(Box::new(f.invitation.clone())));
                }
            });
        }
        ui.horizontal(|ui| {
            let field = egui::TextEdit::singleline(&mut form.invitation).char_limit(LONGEST).desired_width(330.0);
            let field = ui.add(field.hint_text("Paste an invitation: splice://…"));
            if field.changed() {
                form.wrong = None;
            }
            let entered = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            let there = !form.invitation.trim().is_empty();
            if ui.add_enabled(there, egui::Button::new("Join")).clicked() || entered && there {
                match form.invitation.parse() {
                    Ok(to) => {
                        form.invitation.clear();
                        asked.push(Do::Join(Box::new(to)));
                    }
                    Err(why) => form.wrong = Some(why),
                }
            }
        });
        if let Some(why) = &form.wrong {
            ui.add(Label::new(RichText::new(why).color(theme::WARN)).wrap());
        }
    }

    fn agents_switch(&self, ui: &mut Ui, asked: &mut Vec<Do>) {
        let mut on = self.prefs.together.agents;
        let about = "Programs such as Claude Code that you have set up to work in shared projects. Pictures of the project go to the service they use only if you let them see pictures.";
        if ui.checkbox(&mut on, "AI agents may join").on_hover_text(about).changed() {
            asked.push(Do::Agents(on));
        }
    }

    /// Who is in the project, and what was done.
    fn those_here(&mut self, ui: &mut Ui, asked: &mut Vec<Do>) {
        let Some(at) = self.together.at.as_deref() else { return };
        let host = at.members.iter().find(|m| m.id == HOST).map(|m| m.name.clone()).unwrap_or_default();
        if at.is_lost() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.add(Label::new("The connection is lost. Splice is trying to get back in…").wrap());
            });
        } else if at.is_host() {
            ui.add(Label::new("You share this project. It is saved in this window.").wrap());
        } else {
            ui.add(Label::new(format!("This project is shared by {host}. Save has it saved there.")).wrap());
        }
        ui.add_space(4.0);
        let p = self.doc.root_project().ok();
        for m in &at.members {
            ui.horizontal(|ui| {
                dot(ui, m);
                let me = m.id == at.me();
                ui.label(if me { format!("{} (you)", m.name) } else { m.name.clone() });
                if m.agent {
                    muted(ui, "AI agent");
                }
                if me {
                    return;
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if at.is_host() && button(ui, "Remove", &m.name) {
                        asked.push(Do::Remove(m.id));
                    }
                    if button(ui, "Go to", &m.name) {
                        asked.push(Do::GoTo(m.id));
                    }
                    let here = p.as_ref().and_then(|p| inside(p, &m.place.nests));
                    let time = here.map(|s| s.timecode().label(m.place.time)).unwrap_or_default();
                    let doing = if m.place.doing.is_empty() { time } else { m.place.doing.clone() };
                    ui.add(Label::new(RichText::new(doing).small().color(theme::MUTED)).truncate());
                });
            });
        }
        if at.others().next().is_none() {
            muted(ui, "Nobody else is here yet.");
        }
        for c in &at.claims {
            let by = at.members.iter().find(|m| m.id == c.who).map_or("Somebody", |m| m.name.as_str());
            muted(ui, format!("{by} has taken on: {}", c.what));
        }
        if at.is_host() {
            ui.separator();
            self.let_in(ui, asked);
        }
        let Some(at) = self.together.at.as_deref() else { return };
        if !at.did.is_empty() {
            ui.separator();
            ui.strong("What was done last");
            egui::ScrollArea::vertical().max_height(150.0).stick_to_bottom(true).auto_shrink([false, true]).show(
                ui,
                |ui| {
                    for d in &at.did {
                        ui.horizontal(|ui| {
                            ui.colored_label(colour(d.who), who(d));
                            ui.add(Label::new(&d.what).truncate()).on_hover_text(&d.what);
                        });
                    }
                },
            );
        }
    }

    /// How others get in: the host's to say.
    fn let_in(&mut self, ui: &mut Ui, asked: &mut Vec<Do>) {
        self.agents_switch(ui, asked);
        let Some(at) = self.together.at.as_deref() else { return };
        let mut others = at.to_others();
        let about = "Splice then listens on your network, and only who has the invitation gets in. Over the internet both computers need the same private network, such as a VPN. The others need the media files too. Once this is off, who is in stays in, but cannot get back in from another computer after losing the connection.";
        if ui.checkbox(&mut others, "People on other computers may join").on_hover_text(about).changed() {
            asked.push(Do::Others(others));
        }
        let invitation = at.invitation();
        if others && invitation.as_ref().is_some_and(|i| i.is_here()) {
            let why =
                "This computer is in no network just now, so nobody can reach it. Copy the invitation once it is.";
            ui.add(Label::new(RichText::new(why).color(theme::WARN)).wrap());
        }
        let invitation = invitation.map(|i| i.to_string()).unwrap_or_default();
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            let about = if others {
                "For somebody on another computer: they paste it under Window, “Work together…”. Whoever has it can change this project."
            } else {
                "For another Splice window on this computer. (It is also listed there under “Work together…”.)"
            };
            self.copies(ui, "Copy the invitation", about, invitation);
            if self.prefs.together.agents {
                let (line, settings) = self.set_up("--mcp-join");
                let claude = format!("claude mcp add splice-together -- {line}");
                let about = "To run once in a terminal. Each Claude Code session is then a member of its own in the project you share.";
                self.copies(ui, "Copy the command for Claude Code", about, claude);
                let settings = serde_json::to_string_pretty(&settings).unwrap_or_default();
                self.copies(ui, "Copy the settings for another agent", "For its list of MCP servers.", settings);
            }
        });
    }

    /// The members at the end of the menu bar: a click opens the window.
    pub(crate) fn together_chips(&mut self, ui: &mut Ui) {
        let State { at: Some(at), .. } = &*self.together else { return };
        let mut clicked = false;
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            // (Who does not fit is counted.)
            let most = ((ui.available_width() / 26.0) as usize).clamp(1, 8);
            let all: Vec<&Member> = at.members.iter().collect();
            let shown = if all.len() > most { most.saturating_sub(1) } else { all.len() };
            let what = |m: &Member| {
                let me = if m.id == at.me() { " (you)" } else { "" };
                format!("{}{me}{}", m.name, if m.agent { ", AI agent" } else { "" })
            };
            if shown < all.len() {
                let more = all[shown..].iter().map(|m| what(m)).collect::<Vec<_>>().join("\n");
                clicked |= ui.small_button(format!("+{}", all.len() - shown)).on_hover_text(more).clicked();
            }
            for m in all[..shown].iter().rev() {
                let (r, chip) = ui.allocate_exact_size(vec2(20.0, 18.0), Sense::click());
                chip.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, what(m)));
                let fill = colour(m.id).gamma_multiply(if at.is_lost() { 0.4 } else { 1.0 });
                ui.painter().rect_filled(r, if m.agent { 4.0 } else { 9.0 }, fill);
                let first: String = m.name.chars().take(1).flat_map(char::to_uppercase).collect();
                let font = egui::FontId::proportional(11.0);
                ui.painter().text(r.center(), egui::Align2::CENTER_CENTER, first, font, theme::BG);
                clicked |= chip.on_hover_text(what(m)).clicked();
            }
            if at.is_lost() {
                ui.spinner();
            }
        });
        if clicked {
            self.pending.push(Command::Together(Do::Show));
        }
    }
}
