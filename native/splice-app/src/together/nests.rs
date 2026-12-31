//! What others did to the whole project, taken into the sequences that are open here.

use splice_model::change::{Change, Clash};
use splice_model::edit::nest::with_nest;
use splice_model::schema::Project;
use splice_model::{ClipId, ValidProject};

use crate::document::{Document, NestFrame};

/// An open nest that had to be left.
pub(crate) struct Left {
    pub name: String,
    /// What was selected around it.
    pub selection: Vec<ClipId>,
}

fn nested(p: &Project, frame: &NestFrame) -> Option<Project> {
    p.media_by_id(&frame.media)?.nested_project.as_deref().cloned()
}

/// `around` with what others did in the nest of `frame`, as far as it is about something that is
/// there: of what is done in the open nest nothing is written back yet.
fn beneath(around: &ValidProject, frame: &NestFrame, inner: &Change) -> Option<ValidProject> {
    let was = ValidProject::check(nested(around, frame)?).ok()?;
    let (now, _) = inner.as_far_as_free(&was);
    if ValidProject::ptr_eq(&was, &now) {
        return Some(around.clone());
    }
    ValidProject::check(with_nest(around, &frame.media, &now)).ok()
}

impl Document {
    /// Takes in what others did to the whole project ([`Document::root_project`]): it is no step of
    /// the user's in any of the sequences that are open. A nest it takes away, or that cannot stay
    /// open with it, is left.
    pub(crate) fn absorb(&mut self, change: &Change) -> Result<Option<Left>, Clash> {
        let stay = self.stay(change);
        let left = if stay < self.nests.len() { self.leave_to(stay) } else { None };
        let mut rest = change.clone();
        for f in &mut self.nests {
            let inner = rest.take_nested(&f.media);
            f.parent.absorb(&rest)?;
            // (So that what is written back when the nest is left holds what was done here alone.)
            let around = f.parent.project().clone();
            if let Some(with) = beneath(&around, f, &inner) {
                f.parent.absorb(&Change::between(&around, &with))?;
            }
            let entered = nested(f.parent.project(), f).and_then(|p| ValidProject::check(p).ok());
            f.entered = entered.unwrap_or_else(|| f.entered.clone());
            rest = inner;
        }
        self.editor.absorb(&rest)?;
        Ok(left)
    }

    /// Nothing is left to undo or redo, in any of the sequences that are open, of what is lost. `back`
    /// leads from the whole project to what it would have been without that.
    pub(crate) fn forget_lost(&mut self, mut back: Change) {
        for f in &mut self.nests {
            // (Also of what was done in the nest when it was open before.)
            f.parent.forget_lost(&back);
            back = back.take_nested(&f.media);
        }
        self.editor.forget_lost(&back);
    }

    /// How many of the open nests can stay open with `change`.
    fn stay(&self, change: &Change) -> usize {
        let mut rest = change.clone();
        for (i, f) in self.nests.iter().enumerate() {
            let ends = rest.ends_nest(&f.media);
            let inner = rest.take_nested(&f.media);
            if ends || rest.on(f.parent.project()).is_err() {
                return i;
            }
            rest = inner;
        }
        let all = self.nests.len();
        if rest.on(self.project()).is_ok() { all } else { all.saturating_sub(1) }
    }

    /// Leaves the nests after the first `depth`. What was done in them is in the sequences around
    /// them from then on, and no step there: this is not the user's doing.
    fn leave_to(&mut self, depth: usize) -> Option<Left> {
        let mut left = None;
        while self.nests.len() > depth
            && let Some(NestFrame { parent, media, name, selection, .. }) = self.nests.pop()
        {
            let child = std::mem::replace(&mut self.editor, parent);
            // (Ids made inside stay taken.)
            self.editor.ids = child.ids.clone();
            let around = self.editor.project().clone();
            let written = ValidProject::check(with_nest(&around, &media, child.project()));
            // (That it can be written back has been looked at: nothing comes in while it cannot.)
            if let Some(why) = written
                .map_err(|e| e.message)
                .and_then(|w| self.editor.absorb(&Change::between(&around, &w)).map_err(|c| c.to_string()))
                .err()
            {
                log::warn!("a nest that had to be left was not written back: {why}");
            }
            left = Some(Left { name, selection });
        }
        left
    }
}
