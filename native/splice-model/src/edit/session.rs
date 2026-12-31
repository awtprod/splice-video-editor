//! An editing session: the current project, the playhead, the selection, linked selection and
//! the undo history (`Editor`'s state in `engine.js`).
//!
//! Undo keeps whole states, as the reference does: each is a [`ValidProject`] whose unchanged
//! clips and media are shared with its neighbours, so fifty steps of a large timeline hold one
//! copy of each clip. Undo then redo returns the identical state (the same `Arc`).

use std::collections::HashMap;
use std::sync::Arc;

use super::Ids;
use super::ops::{Ctx, Outcome};
use super::project_ops::takes_input;
use crate::denoise::{Denoise, Noise};
use crate::error::Result;
use crate::ids::ClipId;
use crate::input_color::{InputColor, asks, set_ask, space_name};
use crate::schema::{Clip, Media, Project};
use crate::time::Time;
use crate::valid::ValidProject;

/// The reference keeps fifty undo steps.
pub const HISTORY_LIMIT: usize = 50;

/// An editing session.
#[derive(Debug, Clone)]
pub struct Editor {
    project: ValidProject,
    history: Vec<ValidProject>,
    future: Vec<ValidProject>,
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
    /// While set, edits that follow one another are one undo step ([`Editor::join`]).
    joining: bool,
    /// What the last joined edit left.
    joined: Option<ValidProject>,
    /// The field that is typed in ([`Editor::typing`]).
    typing: Option<String>,
    /// The field last typed in, and what that left.
    typed: Option<(String, ValidProject)>,
    /// What could be redone when that step began: it can again if the step is taken back.
    undone: Vec<ValidProject>,
    /// The oldest step, gone for that one: it is back if the step is taken back.
    dropped: Option<ValidProject>,
    /// How many of the oldest steps are gone for good.
    forgotten: usize,
    state: Arc<()>,
}

fn asked(p: &Project, plays: &dyn Fn(&Media) -> bool) -> bool {
    p.media.iter().any(|m| asks(m) && plays(m) || m.nested_project.as_deref().is_some_and(|n| asked(n, plays)))
}

fn answer(p: &mut Project, plays: &dyn Fn(&Media) -> bool, color: Option<&InputColor>) {
    for item in &mut p.media {
        if asks(item) && plays(item) {
            let m = Arc::make_mut(item);
            set_ask(m, false);
            if takes_input(m) && m.input_color.is_none() && m.input_lut.is_none() {
                m.input_color = color.cloned();
            }
        }
        if item.nested_project.as_deref().is_some_and(|n| asked(n, plays))
            && let Some(n) = Arc::make_mut(item).nested_project.as_deref_mut()
        {
            answer(n, plays, color);
        }
    }
}

/// Whether a clip of `p` or of a sequence nested in it has its noise still to be measured, and is one
/// that `of` picks out.
fn noisy(p: &Project, of: &dyn Fn(&Project, &Clip) -> bool) -> bool {
    let here = |c: &Arc<Clip>| c.denoise.as_ref().is_some_and(Denoise::unmeasured) && of(p, c);
    p.clips.iter().any(here) || p.media.iter().any(|m| m.nested_project.as_deref().is_some_and(|n| noisy(n, of)))
}

fn tell_noise(p: &mut Project, of: &dyn Fn(&Project, &Clip) -> bool, noise: &Noise) {
    let here = |c: &Arc<Clip>| c.denoise.as_ref().is_some_and(Denoise::unmeasured) && of(p, c);
    let which: Vec<usize> = p.clips.iter().enumerate().filter(|(_, c)| here(c)).map(|(i, _)| i).collect();
    for i in which {
        if let Some(d) = &mut p.clips.make_mut(i).denoise {
            d.noise = Some(noise.clone());
        }
    }
    for item in &mut p.media {
        if item.nested_project.as_deref().is_some_and(|n| noisy(n, of))
            && let Some(n) = Arc::make_mut(item).nested_project.as_deref_mut()
        {
            tell_noise(n, of, noise);
        }
    }
}

fn with_noise(p: &Project, of: &dyn Fn(&Project, &Clip) -> bool, noise: &Noise) -> Option<Project> {
    noisy(p, of).then(|| {
        let mut next = p.clone();
        tell_noise(&mut next, of, noise);
        next
    })
}

/// `p` told as [`Editor::clip_noise`] tells an editor's states (`None`: it has no such clip).
pub fn told_noise(p: &ValidProject, of: &dyn Fn(&Project, &Clip) -> bool, noise: &Noise) -> Option<ValidProject> {
    with_noise(p, of, noise).map(ValidProject::checked_edit)
}

/// Items changed by what is no edit. States share their media, and share the changed ones.
struct Revised<'a> {
    /// An item (its nested sequence aside) as it is from now on; `None`: as it was.
    new: &'a dyn Fn(&Media) -> Option<Media>,
    /// By the item's address; the item is kept, so that no other gets it.
    seen: HashMap<*const Media, (Arc<Media>, Arc<Media>)>,
}

impl Revised<'_> {
    fn project(&mut self, p: &Project) -> Option<Project> {
        let media: Vec<Arc<Media>> = p.media.iter().map(|m| self.item(m)).collect();
        let changed = media.iter().zip(&p.media).any(|(a, b)| !Arc::ptr_eq(a, b));
        changed.then(|| Project { media, ..p.clone() })
    }

    fn item(&mut self, m: &Arc<Media>) -> Arc<Media> {
        if let Some((_, new)) = self.seen.get(&Arc::as_ptr(m)) {
            return new.clone();
        }
        let nested = m.nested_project.as_deref().and_then(|n| self.project(n));
        let mut new = (self.new)(m).map_or_else(|| m.clone(), Arc::new);
        if let Some(n) = nested {
            Arc::make_mut(&mut new).nested_project = Some(Box::new(n));
        }
        self.seen.insert(Arc::as_ptr(m), (m.clone(), new.clone()));
        new
    }
}

/// An item (its nested sequence aside) with its files by other names (`None` from `name`: as it is),
/// also where its attached proxy names them. `None` when no name is another.
pub fn renamed(m: &Media, name: &dyn Fn(&str) -> Option<String>) -> Option<Media> {
    let (src, path, original) =
        (name(&m.src), m.path.as_deref().and_then(name), m.original_src.as_deref().and_then(name));
    let attached = m.extra.get(crate::camera_raw::ATTACHED).and_then(|a| {
        let mut a = a.clone();
        let mut any = false;
        for field in ["of", "path"] {
            let v = a.get_mut(field);
            if let (Some(v), Some(new)) = (v.as_deref().and_then(|v| name(v.as_str()?)), v) {
                *new = v.into();
                any = true;
            }
        }
        any.then_some(a)
    });
    (src.is_some() || path.is_some() || original.is_some() || attached.is_some()).then(|| {
        let mut r = m.clone();
        if let Some(a) = attached {
            r.extra.insert(crate::camera_raw::ATTACHED.into(), a);
        }
        r.src = src.unwrap_or(r.src);
        r.path = path.or(r.path);
        r.original_src = original.or(r.original_src);
        r
    })
}

/// `p` with its files, and those of the sequences nested in it, by other names (`None` from
/// `name`: as it is). `None` when no name is another.
pub fn renamed_files(p: &ValidProject, name: &dyn Fn(&str) -> Option<String>) -> Option<ValidProject> {
    Revised { new: &|m| renamed(m, name), seen: HashMap::new() }.project(p).map(ValidProject::checked_edit)
}

impl Editor {
    /// A session on a project.
    pub fn new(project: ValidProject) -> Editor {
        let mut ids = Ids::default();
        ids.reserve_project(&project);
        Editor {
            project,
            history: Vec::new(),
            future: Vec::new(),
            time: Time::ZERO,
            selected: None,
            linked_selection: true,
            ids,
            edit_block: None,
            joining: false,
            joined: None,
            typing: None,
            typed: None,
            undone: Vec::new(),
            dropped: None,
            forgotten: 0,
            state: Arc::default(),
        }
    }
    /// The same as long as nothing is edited, undone or redone. (What a file or a measurement
    /// says of a clip changes the project, and is no edit.)
    pub fn state(&self) -> &Arc<()> {
        &self.state
    }
    /// The current project.
    pub fn project(&self) -> &ValidProject {
        &self.project
    }
    /// Undo steps available.
    pub fn undo_depth(&self) -> usize {
        self.history.len()
    }
    /// Whether it began with more steps than can still be undone.
    pub fn has_forgotten(&self) -> bool {
        self.forgotten > 0
    }
    /// Redo steps available.
    pub fn redo_depth(&self) -> usize {
        self.future.len()
    }
    /// Run an operation: `f` gets the project, the editor context and the id source. A new state
    /// becomes the current one and an undo step; returns whether anything changed.
    pub fn apply(&mut self, f: impl FnOnce(&ValidProject, Ctx, &mut Ids) -> Outcome) -> Result<bool> {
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
                self.project = next;
                self.state = Arc::default();
                self.joined = self.joining.then(|| self.project.clone());
                self.typed = self.typing.clone().map(|field| (field, self.project.clone()));
                self.clamp_time();
                Ok(true)
            }
        }
    }
    /// Makes the edits from here on one undo step (`true`), until it is called with `false`: an
    /// edit that finds the project as the last joined one left it adds to that one's step. After
    /// anything else (another edit, an undo) a new step begins.
    pub fn join(&mut self, on: bool) {
        self.joining = on;
    }
    /// Ends the step that joined edits were added to: the next begins another.
    pub fn end_joined(&mut self) {
        self.joined = None;
    }
    /// Whether the project is still as the last joined edit left it, so that one undo takes
    /// back all of them.
    pub fn at_joined(&self) -> bool {
        self.joined.as_ref().is_some_and(|p| ValidProject::ptr_eq(p, &self.project))
    }
    /// While `field` is set, edits come from what is typed in it, key by key: those of one field that
    /// follow one another are one undo step. (They are not joined: that is for the edits of others.)
    pub fn typing(&mut self, field: Option<String>) {
        self.typing = field;
    }
    /// Whether the next edit goes on with what was typed last.
    fn types_on(&self) -> bool {
        let last = self.typed.as_ref().filter(|(field, _)| self.typing.as_ref() == Some(field));
        last.is_some_and(|(_, left)| ValidProject::ptr_eq(left, &self.project))
    }
    /// Takes back joined edits made since the project was `before`, with no trace in the undo
    /// history (a change of several edits of which one was refused).
    pub fn take_back(&mut self, before: &ValidProject) {
        if ValidProject::ptr_eq(before, &self.project) {
            return;
        }
        let began = self.history.last().is_some_and(|p| ValidProject::ptr_eq(p, before));
        if began {
            self.history.pop();
            self.future = std::mem::take(&mut self.undone);
            if let Some(oldest) = self.dropped.take() {
                self.history.insert(0, oldest);
                self.forgotten -= 1;
            }
        }
        self.joined = (!began).then(|| before.clone());
        self.project = before.clone();
        self.clamp_time();
    }
    fn remember(&mut self) {
        if self.joining && self.at_joined() || self.types_on() {
            self.future.clear();
            return;
        }
        self.history.push(self.project.clone());
        self.dropped = (self.history.len() > HISTORY_LIMIT).then(|| self.history.remove(0));
        self.forgotten += usize::from(self.dropped.is_some());
        self.undone = std::mem::take(&mut self.future);
        if !self.joining {
            self.undone.clear();
            self.dropped = None;
        }
    }
    fn clamp_time(&mut self) {
        self.time = self.time.clamp_to(Time::ZERO, self.project.timeline_end());
        if self.selected.as_deref().is_some_and(|id| self.project.clip(id).is_none()) {
            self.selected = self.project.clips.first().map(|c| c.id.clone());
        }
    }
    /// Put a project in place of the current one without an undo step (to follow a recorded
    /// trace, or to load a project into a running session).
    pub fn replace_current(&mut self, project: ValidProject) {
        self.ids.reserve_project(&project);
        self.project = project;
        self.clamp_time();
    }
    /// Gives every item whose file is still to be asked ([`crate::input_color::ASK`]) and is the
    /// one that `plays` picks out what that file names (`None`: nothing), in every state, undone
    /// and redone ones too, and in the sequences nested in them: it joins the step that asked. No
    /// other state changes. False when nothing had asked.
    pub fn file_colour(&mut self, plays: &dyn Fn(&Media) -> bool, color: Option<&InputColor>) -> bool {
        // (A colour this version knows on a picture file: all that the checks ask of one.)
        let color = color.filter(|c| space_name(&c.space).is_some());
        self.revise(&mut |state| {
            asked(state, plays).then(|| {
                let mut next = state.clone();
                answer(&mut next, plays, color);
                next
            })
        })
    }
    /// Gives every clip whose noise is still to be measured ([`Denoise::unmeasured`]) and that `of`
    /// picks out what was measured, in every state, undone and redone ones too, and in the sequences
    /// nested in them: it joins the step that switched it on. False when there was none.
    pub fn clip_noise(&mut self, of: &dyn Fn(&Project, &Clip) -> bool, noise: &Noise) -> bool {
        self.revise(&mut |state| with_noise(state, of, noise))
    }
    /// The files of every state, undone and redone ones too, by other names (`None`: as it is):
    /// what they are called is no edit. False when none has another.
    pub fn rename_files(&mut self, name: &dyn Fn(&str) -> Option<String>) -> bool {
        self.revise_media(&|m| renamed(m, name))
    }
    /// Items as they are from now on (`None`: as they were) in every state, undone and redone ones
    /// too, and in the sequences nested in them: what a file says of itself, once it can be read, is
    /// no edit. False when none changed.
    pub fn revise_media(&mut self, new: &dyn Fn(&Media) -> Option<Media>) -> bool {
        let mut items = Revised { new, seen: HashMap::new() };
        self.revise(&mut |state| items.project(state))
    }
    /// Changes something that is no edit in every state, undone and redone ones too.
    fn revise(&mut self, f: &mut dyn FnMut(&Project) -> Option<Project>) -> bool {
        let (joined, mut any) = (self.at_joined(), false);
        let typed = self.typed.take().filter(|(_, left)| ValidProject::ptr_eq(left, &self.project));
        for state in std::iter::once(&mut self.project)
            .chain(&mut self.history)
            .chain(&mut self.future)
            .chain(&mut self.undone)
            .chain(&mut self.dropped)
        {
            if let Some(next) = f(state) {
                *state = ValidProject::checked_edit(next);
                any = true;
            }
        }
        if joined {
            self.joined = Some(self.project.clone());
        }
        self.typed = typed.map(|(field, _)| (field, self.project.clone()));
        any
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
    pub fn push_history(&mut self, previous: ValidProject) {
        self.history.push(previous);
        if self.history.len() > HISTORY_LIMIT {
            self.history.remove(0);
            self.forgotten += 1;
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
        self.state = Arc::default();
        self.clamp_time();
        true
    }
    /// Redo; false when there is nothing to redo.
    pub fn redo(&mut self) -> bool {
        let Some(next) = self.future.pop() else { return false };
        self.history.push(std::mem::replace(&mut self.project, next));
        self.state = Arc::default();
        self.clamp_time();
        true
    }
}
