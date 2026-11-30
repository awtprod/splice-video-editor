//! An editing session: the current project, the playhead, the selection, linked selection and
//! the undo history (`Editor`'s state in `engine.js`).
//!
//! Undo keeps whole states, as the reference does: each is an `Arc<Project>` whose unchanged
//! clips and media are shared with its neighbours, so fifty steps of a large timeline hold one
//! copy of each clip. Undo then redo returns the identical state (the same `Arc`).

use std::sync::Arc;

use super::Ids;
use super::ops::{Ctx, Outcome};
use crate::error::Result;
use crate::ids::ClipId;
use crate::schema::Project;
use crate::time::Time;

/// The reference keeps fifty undo steps.
pub const HISTORY_LIMIT: usize = 50;

/// An editing session.
#[derive(Debug, Clone)]
pub struct Editor {
    project: Arc<Project>,
    history: Vec<Arc<Project>>,
    future: Vec<Arc<Project>>,
    /// The playhead.
    pub time: Time,
    /// The selected clip.
    pub selected: Option<ClipId>,
    /// Linked selection (Premiere's toggle).
    pub linked_selection: bool,
    /// Where new ids come from.
    pub ids: Ids,
    /// While set (the engine stopped), every edit, undo and redo is refused with this message.
    pub edit_block: Option<String>,
}

impl Editor {
    /// A session on a project.
    pub fn new(project: Project) -> Editor {
        Editor {
            project: Arc::new(project),
            history: Vec::new(),
            future: Vec::new(),
            time: Time::ZERO,
            selected: None,
            linked_selection: true,
            ids: Ids::default(),
            edit_block: None,
        }
    }
    /// The current project.
    pub fn project(&self) -> &Arc<Project> {
        &self.project
    }
    /// Undo steps available.
    pub fn undo_depth(&self) -> usize {
        self.history.len()
    }
    /// Redo steps available.
    pub fn redo_depth(&self) -> usize {
        self.future.len()
    }
    /// Run an operation: `f` gets the project, the editor context and the id source. A new state
    /// becomes the current one and an undo step; returns whether anything changed.
    pub fn apply(&mut self, f: impl FnOnce(&Project, Ctx, &mut Ids) -> Outcome) -> Result<bool> {
        let ctx = Ctx {
            time: self.time,
            selected: self.selected.as_deref(),
            linking: self.linked_selection,
            block: self.edit_block.as_deref(),
        };
        let mut ids = self.ids.clone();
        let next = f(&self.project, ctx, &mut ids)?;
        self.ids = ids;
        match next {
            None => Ok(false),
            Some(next) => {
                self.remember();
                self.project = Arc::new(next);
                self.clamp_time();
                Ok(true)
            }
        }
    }
    fn remember(&mut self) {
        self.history.push(self.project.clone());
        if self.history.len() > HISTORY_LIMIT {
            self.history.remove(0);
        }
        self.future.clear();
    }
    fn clamp_time(&mut self) {
        self.time = self.time.clamp_to(Time::ZERO, self.project.timeline_end());
        if self.selected.as_deref().is_some_and(|id| self.project.clip(id).is_none()) {
            self.selected = self.project.clips.first().map(|c| c.id.clone());
        }
    }
    /// Put a project in place of the current one without an undo step (to follow a recorded
    /// trace, or to load a project into a running session).
    pub fn replace_current(&mut self, project: Project) {
        self.project = Arc::new(project);
        self.clamp_time();
    }
    fn unblocked(&self) -> Result<()> {
        match &self.edit_block {
            Some(m) => crate::error::fail(crate::error::Code::Refused, m.clone()),
            None => Ok(()),
        }
    }
    /// Add an undo step for `previous` without changing the current project (to follow a
    /// recorded trace where the reference made an undo step and splice-model, on purpose, did not).
    #[doc(hidden)]
    pub fn push_history(&mut self, previous: Arc<Project>) {
        self.history.push(previous);
        if self.history.len() > HISTORY_LIMIT {
            self.history.remove(0);
        }
        self.future.clear();
    }
    /// Drop the latest undo step without changing the current project (the converse of
    /// [`Editor::push_history`]).
    #[doc(hidden)]
    pub fn pop_history(&mut self) {
        self.history.pop();
    }
    /// Undo, refused while edits are blocked.
    pub fn try_undo(&mut self) -> Result<bool> {
        self.unblocked()?;
        Ok(self.undo())
    }
    /// Redo, refused while edits are blocked.
    pub fn try_redo(&mut self) -> Result<bool> {
        self.unblocked()?;
        Ok(self.redo())
    }
    /// Undo; false when there is nothing to undo.
    pub fn undo(&mut self) -> bool {
        let Some(previous) = self.history.pop() else { return false };
        self.future.push(std::mem::replace(&mut self.project, previous));
        self.clamp_time();
        true
    }
    /// Redo; false when there is nothing to redo.
    pub fn redo(&mut self) -> bool {
        let Some(next) = self.future.pop() else { return false };
        self.history.push(std::mem::replace(&mut self.project, next));
        self.clamp_time();
        true
    }
}
