//! What saves, opens or closes the project, asked for while something is typed: the field is left
//! first, so that what was typed in it is taken; then it is done, and after a save the field has
//! the keyboard again.

use egui::{Event, Id};

use crate::app::SpliceApp;
use crate::commands::Command;
use crate::dialogs::Dialog;
use crate::keymap::Action;

#[derive(Default)]
pub struct Typing {
    /// Whether anything had the keyboard when the last frame ended.
    pub(crate) keyboard: bool,
    /// Whether that was a text field (or one whose text is still to be taken).
    pub(crate) text: bool,
    /// What waits for the fields to be left.
    pub(crate) after: Vec<Command>,
    /// The field that was left for it in the last frame: it takes what was typed in this one.
    left: Option<Id>,
    /// The keys pressed in this frame, for the next: meanwhile they are nobody's.
    held: Vec<Event>,
    /// The field that is typed in, and how many there have been: a field that is left and entered
    /// again is another.
    field: Option<Id>,
    fields: u64,
    /// Something but that field was clicked in this frame, or chosen by a screen reader: what changes
    /// now need not come from the field.
    elsewhere: bool,
}

impl Typing {
    /// Which visit to a field this is, while nothing but it is used.
    pub(crate) fn visit(&self) -> Option<u64> {
        self.field.filter(|_| !self.elsewhere).map(|_| self.fields)
    }
}

/// Whether the project can be saved with this dialog open: it stays as it is then.
fn saves_under(dialog: &Dialog) -> bool {
    matches!(
        dialog,
        Dialog::Clip(_)
            | Dialog::Subclip(_)
            | Dialog::Nest { .. }
            | Dialog::Sequence(_)
            | Dialog::Multicam(_)
            | Dialog::Export(..)
            | Dialog::Aaf(..)
            | Dialog::TimelineExport(..)
            | Dialog::ResolveSave(_)
            | Dialog::Preferences(_)
    )
}

impl SpliceApp {
    /// Whether the keymap's `action` works with the dialog that is open.
    pub(crate) fn dialog_allows(&self, action: Action) -> bool {
        self.dialog.as_ref().is_none_or(|d| action == Action::SaveProject && self.doc.path.is_some() && saves_under(d))
    }

    /// At the start of a frame. False while a field has just been left for what waits: the keys
    /// of this frame come back in the next one.
    pub(crate) fn hold_keys(&mut self, ctx: &egui::Context) -> bool {
        let t = &mut self.typing;
        let field = t.field.and_then(|f| ctx.read_response(f));
        // (Not what lies over it, a list for one.)
        let in_field = |at: egui::Pos2| {
            field.as_ref().is_some_and(|f| f.interact_rect.contains(at) && ctx.layer_id_at(at) == Some(f.layer_id))
        };
        let clicked: Vec<Option<egui::Pos2>> = ctx.input(|i| {
            let at = |e: &Event| match e {
                Event::PointerButton { pos, .. } => Some(Some(*pos)),
                Event::AccessKitActionRequest(_) => Some(None),
                _ => None,
            };
            i.events.iter().filter_map(at).collect()
        });
        t.elsewhere = !clicked.into_iter().all(|at| at.is_some_and(in_field));
        let key = |e: &Event| {
            matches!(e, Event::Key { .. } | Event::Text(_) | Event::Paste(_) | Event::Copy | Event::Cut | Event::Ime(_))
        };
        ctx.input_mut(|i| {
            if t.left.is_some() {
                t.held.extend(i.events.extract_if(.., |e| key(e)));
            } else {
                i.events.splice(0..0, t.held.drain(..));
            }
        });
        t.left.is_none()
    }

    /// Does what waits: the field that has the keyboard is left, once; in the next frame it has
    /// taken what was typed, and it goes on, whatever has asked for the keyboard by then.
    pub(crate) fn leave_fields(&mut self, ctx: &egui::Context) {
        if self.typing.after.is_empty() {
            return;
        }
        let Some(left) = self.typing.left.take() else {
            if let Some(field) = ctx.memory(egui::Memory::focused) {
                ctx.memory_mut(|m| m.surrender_focus(field));
                self.typing.left = Some(field);
                ctx.request_repaint();
            } else {
                self.do_after_typing();
            }
            return;
        };
        let saves = self.typing.after.iter().all(|c| matches!(c, Command::Action(Action::SaveProject)));
        let dialog = self.dialog.as_ref().map(std::mem::discriminant);
        let marker = self.markers.editing.clone();
        self.do_after_typing();
        if saves && self.dialog.as_ref().map(std::mem::discriminant) == dialog {
            self.markers.edit_on(marker);
            // (Unless something has it already.)
            ctx.memory_mut(|m| {
                if m.focused().is_none() {
                    m.request_focus(left);
                }
            });
        }
        ctx.request_repaint();
    }

    fn do_after_typing(&mut self) {
        self.take_marker_texts();
        self.pending.append(&mut self.typing.after);
        self.run_pending();
    }

    /// At the end of a frame.
    pub(crate) fn note_typing(&mut self, ctx: &egui::Context) {
        let left = self.typing.left.is_some();
        self.typing.keyboard = left || ctx.egui_wants_keyboard_input();
        self.typing.text = left || ctx.text_edit_focused();
        let field = ctx.memory(egui::Memory::focused).filter(|_| ctx.text_edit_focused());
        if field != self.typing.field {
            self.typing.field = field;
            self.typing.fields += 1;
        }
        crate::number::note_escape(ctx);
    }
}
