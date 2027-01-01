//! Nested sequences in the editor (`nested.js`): Nest… makes one from the selected clips (named
//! in a dialog), double-clicking a nest's clip on the timeline or its item in the bins steps into
//! it, and the breadcrumb over the timeline steps back out (Back, or a level's name). Inside a
//! nest the editor edits the nest's own sequence with its own undo history; stepping out writes
//! it back into its media item as one edit of the sequence around it (none when nothing
//! changed). Saving writes the whole project, every open nest included
//! ([`crate::document::Document::root_project`]).

use egui::{RichText, Ui};
use splice_model::edit::nest;
use splice_model::edit::session::Editor;
use splice_model::validate::MAX_NEST_DEPTH;
use splice_model::{ClipId, MediaId, ValidProject};

use crate::app::SpliceApp;
use crate::commands::{Command, SelectMode};
use crate::document::NestFrame;
use crate::theme;

impl SpliceApp {
    /// Nests the selected clips as a sequence named `name` (blank: the next free name). One
    /// edit; the nest's clip is selected.
    pub fn nest_selection(&mut self, name: &str) -> Result<(), String> {
        let mut ids: Vec<ClipId> = self.selection.iter().cloned().collect();
        if ids.is_empty()
            && let Some(id) = self.doc.editor.selected.clone()
        {
            ids.push(id);
        }
        let linked = self.prefs.linked_selection;
        let open = self.doc.nests.len();
        // Every id of the whole project, the sequences around this one included.
        let mut taken = std::collections::HashSet::new();
        for f in &self.doc.nests {
            nest::all_ids(f.parent.project(), &mut taken);
            taken.extend(f.sequence.clone());
        }
        let mut made = None;
        self.edit(|p, ctx, fresh| nest::nest_selection(p, &ids, linked, name, open, &taken, fresh, &mut made, ctx))?;
        if let Some(n) = made {
            self.run(Command::Select(n.clips.iter().take(1).cloned().collect(), SelectMode::Replace))?;
            self.notify(format!("Created nested sequence \"{}\".", n.name));
        }
        Ok(())
    }

    /// Steps into nest `media` (`enter`): its sequence is edited from its start, with its own
    /// undo history.
    pub fn enter_nest(&mut self, media: &MediaId) -> Result<(), String> {
        self.voice_lets_go()?;
        let p = self.doc.project().clone();
        let Some(item) = p.media.iter().find(|m| &m.id == media).filter(|m| nest::is_nest(m)) else {
            return Err("This media item is not an editable nested sequence.".into());
        };
        if let Some(why) = &self.doc.editor.edit_block {
            return Err(why.clone());
        }
        if self.doc.nests.len() >= MAX_NEST_DEPTH {
            return Err(format!("Maximum nesting depth is {MAX_NEST_DEPTH} levels."));
        }
        let sequence = item.nested_sequence.as_ref().and_then(|v| v.as_str()).map(str::to_string);
        if self.doc.nests.iter().any(|f| f.sequence.is_some() && f.sequence == sequence) {
            return Err("Circular nested sequence reference.".into());
        }
        let child = item.nested_project.as_deref().cloned().expect("a nest");
        let child =
            ValidProject::check(child).map_err(|e| format!("This nested sequence cannot be opened: {}", e.message))?;
        self.stop_program();
        let mut editor = Editor::new(child.clone());
        editor.ids = self.doc.editor.ids.clone();
        editor.linked_selection = self.doc.editor.linked_selection;
        editor.selected = child.clips.first().map(|c| c.id.clone());
        let parent = std::mem::replace(&mut self.doc.editor, editor);
        self.doc.nests.push(NestFrame {
            parent,
            media: media.clone(),
            name: item.name.clone(),
            entered: child,
            selection: self.selection.iter().cloned().collect(),
            sequence,
        });
        self.selection = self.doc.editor.selected.iter().cloned().collect();
        self.sequence_swapped();
        self.probe_moved(&p);
        Ok(())
    }

    /// Steps out of the open nest (`exitOne`): the sequence around it comes back as it was left,
    /// and the nest's changes are written into its media item (one edit there). False when no
    /// nest is open.
    pub fn exit_nest(&mut self) -> Result<bool, String> {
        if self.doc.nests.is_empty() {
            return Ok(false);
        }
        self.voice_lets_go()?;
        if let Some(why) = &self.doc.editor.edit_block {
            return Err(why.clone());
        }
        self.stop_program();
        let frame = self.doc.nests.pop().expect("one open");
        let NestFrame { parent, media, name, entered, selection, sequence } = frame;
        let child = std::mem::replace(&mut self.doc.editor, parent);
        // Ids made inside stay taken.
        self.doc.editor.ids = child.ids.clone();
        let inside = child.project().clone();
        let changed = !ValidProject::ptr_eq(child.project(), &entered) && *child.project() != entered;
        if changed {
            let written = child.project().to_project();
            if let Err(e) = self.edit(|p, ctx, _| nest::write_back(p, &media, &written, ctx)) {
                // Nothing is lost: back into the nest as it was.
                let parent = std::mem::replace(&mut self.doc.editor, child);
                self.doc.nests.push(NestFrame { parent, media, name, entered, selection, sequence });
                let note = self.recovery_note();
                return Err(format!("This nested sequence cannot be written back into the one around it: {e} {note}"));
            }
        }
        self.selection = selection.into_iter().filter(|id| self.doc.project().clip(id).is_some()).collect();
        self.doc.editor.selected = self.selection.iter().next().cloned();
        self.sequence_swapped();
        self.probe_moved(&inside);
        Ok(true)
    }

    /// Steps out until `depth` nests are open (a breadcrumb level).
    pub fn exit_to_depth(&mut self, depth: usize) -> Result<(), String> {
        while self.doc.nests.len() > depth {
            self.exit_nest()?;
        }
        Ok(())
    }

    /// The editor shows another sequence: what belonged to the last one goes.
    pub(crate) fn sequence_swapped(&mut self) {
        self.trim = None;
        self.colour.preview = None;
        self.colour.balance = Default::default();
        self.secondaries.let_go();
        self.raw.let_go();
        self.effects.preview = None;
        self.hearing = None;
        if self.sound_jobs.forget() {
            self.notify("The sound is not listened to any more: another sequence is open. Nothing was changed.");
        }
        self.inspector = Default::default();
        self.captions = Default::default();
        self.markers.edit_on(None);
        self.bins.renaming = None;
        *self.timeline = Default::default();
        self.timeline.zoom_to_fit(self.doc.project().timeline_end());
        self.program_rerender();
    }

    /// The breadcrumb over the timeline while a nest is open (`renderBreadcrumb`): Back, the
    /// levels (click one to step out to it), and the depth.
    pub(crate) fn nest_breadcrumb(&mut self, ui: &mut Ui) {
        if self.doc.nests.is_empty() {
            return;
        }
        let mut go: Option<usize> = None;
        ui.horizontal_wrapped(|ui| {
            if ui.button("Back").on_hover_text("Return to the parent sequence").clicked() {
                go = Some(self.doc.nests.len() - 1);
            }
            let mut names: Vec<String> = self
                .doc
                .nests
                .iter()
                .map(|f| {
                    let n = &f.parent.project().name;
                    if n.is_empty() { "Main sequence".to_string() } else { n.clone() }
                })
                .collect();
            names.push(self.doc.nests.last().map(|f| f.name.clone()).unwrap_or_default());
            for (depth, name) in names.iter().enumerate() {
                if depth > 0 {
                    ui.label(RichText::new("›").color(theme::MUTED));
                }
                if depth == self.doc.nests.len() {
                    ui.label(RichText::new(name).strong().color(theme::ACCENT));
                } else if ui.link(name).on_hover_text("Step out to this sequence").clicked() {
                    go = Some(depth);
                }
            }
            ui.label(
                RichText::new(format!("Depth {}/{MAX_NEST_DEPTH}", self.doc.nests.len())).small().color(theme::MUTED),
            );
        });
        if let Some(d) = go {
            self.pending.push(Command::ExitNest(d));
        }
    }
}
