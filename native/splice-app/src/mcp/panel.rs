//! The settings of [`super`]: the switch, and what to give the other program.

use egui::{Label, RichText, Ui};

use super::alone::{as_settings, command};
use crate::app::SpliceApp;
use crate::theme;

fn muted(text: &str) -> RichText {
    RichText::new(text).small().color(theme::MUTED)
}

/// For a command line: in quotation marks if it has a space in it.
fn quoted(text: &str) -> String {
    if text.contains(char::is_whitespace) { format!("\"{text}\"") } else { text.into() }
}

impl SpliceApp {
    /// Under the assistant's settings: other programs, such as Claude Code.
    pub(crate) fn outside_settings(&mut self, ui: &mut Ui) {
        let on = self.prefs.assistant.outside;
        egui::CollapsingHeader::new("Other programs").default_open(on).show(ui, |ui| {
            ui.add(Label::new(muted("Programs on this computer that speak MCP, such as Claude Code or Claude Desktop, can work on the open project with the assistant's tools. This needs no key here.")).wrap());
            ui.add_space(4.0);
            ui.checkbox(&mut self.prefs.assistant.outside, "Let other programs edit here");
            if !on {
                return;
            }
            ui.checkbox(&mut self.prefs.assistant.outside_pictures, "They may see pictures")
                .on_hover_text("Frames of your project go to the program that asks for them, and to the service it uses.");
            if let Some(t) = self.agent.outside.trouble.clone() {
                ui.add(Label::new(RichText::new(t).color(theme::WARN)).wrap());
                ui.horizontal(|ui| {
                    let again = ui.button("Try again").clicked();
                    let elsewhere = ui.button("Use another port").clicked();
                    if again || elsewhere {
                        self.agent.outside.trouble = self.open_outside(elsewhere).err();
                    }
                });
                return;
            }
            let Some(access) = self.agent.outside.access.clone() else { return };
            ui.add_space(4.0);
            ui.add(Label::new("Each change is a step for Undo. Splice does not ask before them: the other program does, unless you told it not to.").wrap());
            ui.add_space(6.0);

            let (line, settings) = self.set_up("--mcp-window");
            ui.label("To set it up:");
            let claude = format!("claude mcp add splice -- {line}");
            self.copies(ui, "Copy the command for Claude Code", "To run once in a terminal", claude);
            let settings = serde_json::to_string_pretty(&settings).unwrap_or_default();
            let where_to = "For its list of MCP servers. In Claude Desktop: Settings, Developer, Edit Config.";
            self.copies(ui, "Copy the settings for another program", where_to, settings);
            ui.add_space(4.0);
            ui.collapsing("By address", |ui| {
                ui.add(Label::new(muted("For programs that take an address (Streamable HTTP) and a token to send as \"Authorization: Bearer\". Only this computer can reach it.")).wrap());
                ui.add(Label::new(RichText::new(access.url()).monospace()).wrap());
                ui.horizontal_wrapped(|ui| {
                    self.copies(ui, "Copy the address", "", access.url());
                    self.copies(ui, "Copy the token", "Whoever has it can edit here", access.token.clone());
                    let renew = ui.button("New token");
                    if renew.on_hover_text("Programs that have the old one are kept out.").clicked()
                        && let Err(e) = self.renew_outside()
                    {
                        self.agent.outside.trouble = Some(e);
                    }
                });
            });
        });
    }

    /// How another program starts Splice with `mode`: as a command line, and as settings.
    pub(crate) fn set_up(&self, mode: &str) -> (String, serde_json::Value) {
        // (The other program does not have this one's environment.)
        let other = self.config_dir != crate::prefs::config_dir() || std::env::var_os("SPLICE_CONFIG_DIR").is_some();
        let own = other.then_some(self.config_dir.as_path());
        let (exe, args) = command(mode, own);
        let words: Vec<String> =
            std::iter::once(exe.display().to_string()).chain(args.iter().cloned()).map(|w| quoted(&w)).collect();
        (words.join(" "), as_settings(&exe, &args))
    }

    pub(crate) fn copies(&mut self, ui: &mut Ui, name: &str, about: &str, text: String) {
        let mut b = ui.button(name);
        if !about.is_empty() {
            b = b.on_hover_text(about);
        }
        if b.clicked() {
            ui.ctx().copy_text(text);
            self.notify("Copied.");
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_path_with_a_space_stays_one_word() {
        assert_eq!(super::quoted("/usr/bin/splice-app"), "/usr/bin/splice-app");
        assert_eq!(
            super::quoted("C:\\Program Files\\Splice\\splice-app.exe"),
            "\"C:\\Program Files\\Splice\\splice-app.exe\""
        );
    }
}
