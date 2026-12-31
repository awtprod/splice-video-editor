//! The small windows that stay open over the panels (models, proxies, sound, speech, the voice-over
//! recorder): Escape closes the one in front. The dialogs, which hold everything else up, see to
//! it themselves.

use egui::{Context, Id, Key, LayerId, Order};

use crate::app::{SpliceApp, Tab};
use crate::commands::Command;

impl SpliceApp {
    /// At the start of a frame: whether Escape was pressed for the window in front, which is then
    /// closed as by its own button. Not while something is typed (that is left first), dragged or
    /// chosen from a list; nor in trim mode, with words selected in the Text panel or with a tool in
    /// hand, which Escape ends first.
    pub(crate) fn escape_closes(&mut self, ctx: &Context) -> bool {
        let escape = ctx.input(|i| {
            let plain = |e: &egui::Event| {
                matches!(e, egui::Event::Key { key: Key::Escape, pressed: true, repeat: false, modifiers, .. }
                    if modifiers.is_none())
            };
            i.events.iter().any(plain)
        });
        let busy = self.dialog.is_some()
            || self.typing.text
            || self.full_screen.is_open()
            || egui::Popup::is_any_open(ctx)
            || ctx.dragged_id().is_some()
            || ctx.drag_stopped_id().is_some()
            || self.trim.is_some()
            || self.words_selected()
            // (Its tab may be behind another: nothing can be picked then.)
            || self.effects.picking && self.visible_before.contains(&Tab::Effects)
            || self.depth_picking()
            || self.subject.in_hand().is_some()
            || self.secondary_picking().is_some()
            || self.raw_picking().is_some()
            || self.camera.in_hand();
        if !escape || busy {
            return false;
        }
        let open = [
            self.models.open.then(|| ("Models", Some(Command::Models(crate::models_ui::Do::Close)))),
            self.together.open.then(|| ("Work together", Some(Command::Together(crate::together::Do::Close)))),
            self.proxies.open.then_some(("Proxies", None)),
            self.sound_jobs.title().map(|t| (t, Some(Command::Sound(crate::sound_jobs::Do::Close)))),
            self.speech.title().map(|t| (t, Some(Command::Speech(crate::speech::Do::Close)))),
            // (A recording is stopped by its own button, not in passing.)
            self.voice.open().then(|| (crate::voice::TITLE, Some(Command::Voice(crate::voice::Do::Show(false))))),
        ];
        let layers: Vec<LayerId> = ctx.memory(|m| m.layer_ids().collect());
        let height = |title: &str| {
            // (As egui names it: by the text a title may have.)
            let layer = LayerId::new(Order::Middle, Id::unique(Some(title)));
            layers.iter().position(|l| *l == layer)
        };
        let Some((_, close)) = open.into_iter().flatten().max_by_key(|(title, _)| height(title)) else { return false };
        match close {
            Some(close) => self.pending.push(close),
            None => self.proxies.open = false,
        }
        true
    }
}
