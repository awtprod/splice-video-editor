//! An editing session: the current project, the playhead, the selection, linked selection and
//! the undo history (`Editor`'s state in `engine.js`).
//!
//! Undo keeps whole states, as the reference does: each is a [`ValidProject`] whose unchanged
//! clips and media are shared with its neighbours, so fifty steps of a large timeline hold one
//! copy of each clip. Undo then redo returns the identical state (the same `Arc`).
//!
//! What others do to the same project ([`Editor::absorb`]) is no step here: undo takes back only
//! what was done in this session, and leaves theirs alone.

use std::collections::HashMap;
use std::sync::Arc;

use super::Ids;
use super::ops::{Ctx, Outcome};
use super::project_ops::takes_input;
use crate::change::{Change, Clash};
use crate::denoise::{Denoise, Noise};
use crate::error::{Code, Result, fail};
use crate::ids::ClipId;
use crate::input_color::{InputColor, asks, set_ask, space_name};
use crate::schema::{Clip, Media, Project};
use crate::time::Time;
use crate::valid::ValidProject;

/// The reference keeps fifty undo steps.
pub const HISTORY_LIMIT: usize = 50;

/// Where undo or redo leads.
#[derive(Debug, Clone)]
struct Step {
    to: ValidProject,
    /// The state it leads there from, once that is not the current one any more: others have
    /// changed the project since, and only what differs between these two is taken back.
    from: Option<ValidProject>,
}

impl Step {
    fn to(to: ValidProject) -> Step {
        Step { to, from: None }
    }
}

/// `was` is no longer the state that the next step of `steps` leads from.
fn moved_on(steps: &mut [Step], was: &ValidProject) {
    if let Some(next) = steps.last_mut() {
        next.from.get_or_insert_with(|| was.clone());
    }
}

/// An editing session.
#[derive(Debug, Clone)]
pub struct Editor {
    project: ValidProject,
    history: Vec<Step>,
    future: Vec<Step>,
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
    /// What [`Editor::absorb`] left when a step was still being added to; and from where to where that had led
    /// without what came then.
    came_into: Option<[ValidProject; 3]>,
    /// What could be redone when that step began: it can again if the step is taken back.
    undone: Vec<Step>,
    /// The oldest step, gone for that one: it is back if the step is taken back.
    dropped: Option<Step>,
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
            came_into: None,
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
    /// history (a change of several edits of which one was refused). Not across an
    /// [`Editor::absorb`]: what others did since would go with them.
    pub fn take_back(&mut self, before: &ValidProject) {
        if ValidProject::ptr_eq(before, &self.project) {
            return;
        }
        let began = self.history.last().is_some_and(|s| ValidProject::ptr_eq(&s.to, before));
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
        self.history.push(Step::to(self.project.clone()));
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
        for state in std::iter::once(&mut self.project).chain(
            (self.history.iter_mut())
                .chain(&mut self.future)
                .chain(&mut self.undone)
                .chain(&mut self.dropped)
                .flat_map(|s| std::iter::once(&mut s.to).chain(&mut s.from)),
        ) {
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
            Some(m) => fail(Code::Refused, m.clone()),
            None => Ok(()),
        }
    }
    /// Add an undo step for `previous` without changing the current project (to follow a
    /// recorded trace where the reference made an undo step and splice-model, on purpose, did not).
    #[doc(hidden)]
    pub fn push_history(&mut self, previous: ValidProject) {
        self.history.push(Step::to(previous));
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
    /// What others did to the same project, from here on in this session too. It is no step: undo
    /// and redo leave it alone.
    pub fn absorb(&mut self, change: &Change) -> std::result::Result<(), Clash> {
        self.absorb_all(&[change])
    }
    /// [`Editor::absorb`] of several at once, each laid onto what the one before it made. (Taken in one
    /// after the other, only the last would be known to [`Editor::forget_lost`].)
    pub fn absorb_all(&mut self, all: &[&Change]) -> std::result::Result<(), Clash> {
        let on = |p: &ValidProject| all.iter().try_fold(p.clone(), |p, change| change.on(&p));
        let next = on(&self.project)?;
        if ValidProject::ptr_eq(&next, &self.project) {
            return Ok(());
        }
        // (What is made here from now on is called something else than what they made.)
        all.iter().for_each(|change| change.names(&mut |id| self.ids.reserve(id)));
        let was = std::mem::replace(&mut self.project, next);
        let is_now = |p: &ValidProject| ValidProject::ptr_eq(p, &was);
        let joined = self.joined.as_ref().is_some_and(is_now);
        let typed = self.typed.take().filter(|(_, left)| is_now(left));
        // A step that is still being added to goes on, begun from a state with theirs in it: as long as
        // it is still the same that it does there. (They took away what it had made, say: then it ends.)
        let open = (joined || typed.is_some()) && self.history.last().is_some_and(|s| s.from.is_none());
        let begun = self.history.last().filter(|_| open).and_then(|s| {
            let begun = on(&s.to).ok()?;
            (Change::between(&begun, &self.project) == Change::between(&s.to, &was)).then_some(begun)
        });
        if let Some(begun) = begun {
            let old = self.history.pop().map_or_else(|| was.clone(), |s| s.to);
            for steps in [&mut self.undone, &mut self.history] {
                moved_on(steps, &old);
            }
            self.came_into = Some([self.project.clone(), old, was.clone()]);
            self.history.push(Step::to(begun));
            self.joined = joined.then(|| self.project.clone());
            self.typed = typed.map(|(field, _)| (field, self.project.clone()));
        } else {
            self.joined = None;
            moved_on(&mut self.history, &was);
        }
        moved_on(&mut self.future, &was);
        // (Not another clip in place of a selected one that they took away: the next edit would be on it.)
        self.selected.take_if(|id| self.project.clip(id).is_none());
        self.clamp_time();
        Ok(())
    }
    /// Forgets in the steps, done or undone, what did not hold among what others did. `back` leads from
    /// the project as it was with that to what it would have been without, and [`Editor::absorb`] has
    /// taken it out of the open one. A step of which nothing is left is none any more.
    pub fn forget_lost(&mut self, back: &Change) {
        // A step that is still being added to has what they did on both of its sides, those before it do not have
        // it: and they may have done a part of what was lost as well. So those are followed from that step as it
        // was before. (Unless more has been added to it since.)
        let left = |[left, _, _]: &[ValidProject; 3]| ValidProject::ptr_eq(left, &self.project);
        let mut open = self.came_into.take().filter(left);
        for steps in [&mut self.history, &mut self.future] {
            // Followed from the latest state to the one before it was done: one of them, and what it would
            // have been.
            let mut known: Option<(ValidProject, Project)> = None;
            let (mut i, mut after) = (steps.len(), self.project.clone());
            while i > 0 && !back.is_empty() {
                i -= 1;
                let Step { to, from } = steps[i].clone();
                let from = from.unwrap_or(after);
                after = to.clone();
                let without = match &known {
                    Some((p, without)) if ValidProject::ptr_eq(p, &from) => Some(without.clone()),
                    Some((p, without)) => Change::between(p, without).part_on(&from),
                    None => back.part_on(&from),
                };
                // What is alike on both sides of the step is nothing that it does. What had been done of
                // it before the step is looked for in the ones before it.
                let before: Vec<&Project> = steps[..i].iter().rev().map(|s| &*s.to).collect();
                let as_it_was = open.take().and_then(|[_, began, came_to]| {
                    let earlier = Change::also_without(&came_to, &back.part_on(&came_to)?, &began, &before);
                    Some((began, earlier))
                });
                if let Some(without) = without {
                    let earlier = Change::also_without(&from, &without, &to, &before);
                    moved_on(&mut steps[..i], &to);
                    if Change::none_between(&without, &earlier) {
                        steps.remove(i);
                    } else {
                        // (Only what differs between the two is looked at: neither need be a project that can be.)
                        steps[i] = Step {
                            to: ValidProject::checked_edit(earlier.clone()),
                            from: Some(ValidProject::checked_edit(without)),
                        };
                    }
                    known = Some((to, earlier));
                }
                known = as_it_was.or(known);
                if known.as_ref().is_some_and(|(was, without)| Change::none_between(was, without)) {
                    break;
                }
            }
        }
        // (The next edit is a step of its own.)
        (self.joined, self.typed) = (None, None);
    }
    /// Undo, refused while edits are blocked, and where somebody else has changed since what the
    /// step had changed: that step is given up, and the one before it is the next.
    pub fn try_undo(&mut self) -> Result<bool> {
        self.unblocked()?;
        self.go(false)
    }
    /// Redo, refused as undo is.
    pub fn try_redo(&mut self) -> Result<bool> {
        self.unblocked()?;
        self.go(true)
    }
    /// Undo; false when there is nothing to undo.
    pub fn undo(&mut self) -> bool {
        self.go(false).unwrap_or(false)
    }
    /// Redo; false when there is nothing to redo.
    pub fn redo(&mut self) -> bool {
        self.go(true).unwrap_or(false)
    }
    fn go(&mut self, forward: bool) -> Result<bool> {
        let (ahead, back) =
            if forward { (&mut self.future, &mut self.history) } else { (&mut self.history, &mut self.future) };
        let next = loop {
            let Some(step) = ahead.pop() else { return Ok(false) };
            let Some(from) = &step.from else { break step.to };
            // (The step after this one leads from where this one would have come to alone.)
            moved_on(ahead, &step.to);
            match Change::between(from, &step.to).on(&self.project) {
                // (What it did has gone already: a step that did not hold among others. The next one, then.)
                Ok(next) if next == self.project => {}
                Ok(next) => break next,
                Err(e) => return fail(Code::Overtaken, overtaken(&self.project, &e, forward)),
            }
        };
        back.push(Step::to(std::mem::replace(&mut self.project, next)));
        self.state = Arc::default();
        self.clamp_time();
        Ok(true)
    }
}

/// Why a step cannot be taken back (or done again) any more.
fn overtaken(p: &Project, clash: &Clash, again: bool) -> String {
    let what = if again { "done again" } else { "undone" };
    let name = clash.clip().and_then(|id| p.clip(id)).and_then(|c| {
        let title = c.title.clone().filter(|t| !t.trim().is_empty());
        title.or_else(|| p.media_of(c).map(|m| m.name.clone()))
    });
    let of = name.map(|n| format!(" (\u{201c}{n}\u{201d})")).unwrap_or_default();
    format!("Your last step cannot be {what}: somebody else has changed the same thing since{of}.")
}
