//! A member's side: what the hub has, what of their own is on its way there, and how the project
//! they have open keeps up with both.
//!
//! The project that is open is always what the hub has with one's own latest steps laid on top.
//! Each step is sent by itself, without waiting for the word on the last: if one is in somebody's
//! way, only that one goes, and what rests on it. While the line is lost the steps wait, and each is
//! still one when it is back.

use std::collections::VecDeque;

use splice_model::change::{Change, Clash, Does, Thing, Why};
use splice_model::schema::Project;
use splice_model::{Code, ModelError, ValidProject};

use crate::words::{Ask, Tell, Welcome, Who};

/// The most steps on their way at once. The others wait.
pub const ON_THEIR_WAY: usize = 32;
/// The most steps there are, with those that wait. What is done beyond that goes as one with the next.
const STEPS: usize = 200;

/// A step that the hub has not taken yet, as far as it is known here.
struct Step {
    /// Its number once it is on its way, and none while it waits.
    n: Option<u64>,
    change: Box<Change>,
    said: String,
    /// Something came in that is in its way: it is not in the open project any more, and the user
    /// has been told. (The hub is about to say the same.)
    out: bool,
}

pub struct Seat {
    pub me: Who,
    /// What the hub has, as far as it is known here.
    settled: ValidProject,
    /// Those on their way come first.
    steps: VecDeque<Step>,
    /// The hub's project with those steps.
    seen: ValidProject,
    /// The same without the last of them, if that is known.
    before: Option<ValidProject>,
    /// How many have been sent.
    n: u64,
    /// The whole project has been asked for: what comes before it is about nothing.
    astray: bool,
}

/// What the open project has to take in.
#[derive(Debug, Default, PartialEq)]
pub struct Moved {
    pub change: Change,
    /// What of one's own latest work could not stay, if so.
    pub lost: Option<Lost>,
}

#[derive(Debug, PartialEq)]
pub struct Lost {
    pub why: String,
    /// Leads from the project that was open to what it would have been without that work: undo and
    /// redo are to know nothing of it ([`splice_model::edit::session::Editor::forget_lost`]).
    pub back: Change,
}

/// It cannot be followed any more: [`Ask::Again`] is to be sent.
#[derive(Debug, PartialEq, Eq)]
pub struct Astray;

/// In plain words what of `p` stands in a change's way.
pub fn in_the_way(clash: &Clash, p: &Project) -> String {
    let name = clash.clip().and_then(|id| p.clip(id)).and_then(|c| {
        let title = c.title.clone().filter(|t| !t.trim().is_empty());
        title.or_else(|| p.media_of(c).map(|m| m.name.clone()))
    });
    let clip = |id: &str| match &name {
        Some(n) => format!("“{}” (clip {id})", crate::words::name(n)),
        None => format!("clip {id}"),
    };
    let what = match (clash.clip(), clash.media()) {
        (Some(id), _) => clip(id),
        (_, Some(id)) => format!("media item {id}"),
        _ => "the same thing".into(),
    };
    match clash.why {
        Why::Changed => format!("Somebody else changed {what} at the same moment."),
        Why::Gone => format!("Somebody else has just removed {what}."),
        Why::There => format!("Somebody else has just made {what}."),
        Why::Impossible => {
            let e = clash.error.as_ref().map(|e| format!(" ({})", e.message)).unwrap_or_default();
            format!("It does not go together with what somebody else has just done{e}.")
        }
    }
}

impl Seat {
    /// `project`: as the hub has it, and as it is open here.
    pub fn new(me: Who, project: ValidProject) -> Seat {
        let seen = project.clone();
        Seat { me, settled: project, steps: VecDeque::new(), seen, before: None, n: 0, astray: false }
    }

    /// What the hub has, as far as it is known here.
    pub fn settled(&self) -> &ValidProject {
        &self.settled
    }

    /// That with one's own steps: the project as it was after the last of them.
    pub fn seen(&self) -> &ValidProject {
        &self.seen
    }

    /// Whether the hub has all of `root`, the project that is open, and has said so.
    pub fn level(&self, root: &ValidProject) -> bool {
        self.steps.is_empty() && !self.astray && ValidProject::ptr_eq(&self.settled, root)
    }

    /// What was done in `root`, the project that is open, since the last step is one from here on, also
    /// where it cannot be sent yet. `said`: what it is, if that is known better than by looking at it.
    pub fn note(&mut self, root: &ValidProject, said: &str) {
        if ValidProject::ptr_eq(&self.seen, root) || self.steps.len() >= STEPS {
            return;
        }
        let mut change = Box::new(Change::between(&self.seen, root));
        // (The same with other things in it is this one from now on, and not looked at again.)
        let mut before = std::mem::replace(&mut self.seen, root.clone());
        let mut said = said.to_owned();
        // (A number that is drawn along is set again and again: as long as it waits, that is one step.)
        let goes_on = |s: &Step| s.n.is_none() && about(&s.change) == about(&change);
        if self.before.is_some() && self.steps.back().is_some_and(goes_on) {
            before = self.before.take().unwrap_or(before);
            *change = Change::between(&before, root);
            let last = self.steps.pop_back().map(|s| s.said).unwrap_or_default();
            said = if said.is_empty() { last } else { said };
        }
        if !change.is_empty() {
            self.before = Some(before);
            self.steps.push_back(Step { n: None, change, said, out: false });
        }
    }

    /// Notes what was done ([`Seat::note`]), and gives the next step that is to be sent, if there is one.
    pub fn send(&mut self, root: &ValidProject, said: &str) -> Option<Ask> {
        self.note(root, said);
        if self.astray {
            return None;
        }
        if self.steps.is_empty() {
            self.settled = root.clone();
        }
        let on_their_way = self.steps.iter().take_while(|s| s.n.is_some()).count();
        let next = self.steps.get_mut(on_their_way).filter(|_| on_their_way < ON_THEIR_WAY)?;
        self.n += 1;
        next.n = Some(self.n);
        Some(Ask::Change { n: self.n, change: next.change.clone(), said: next.said.clone() })
    }

    /// Lays one's own steps onto what the hub has now, and what was done in `root`, the project that is
    /// open, since the last of them. `had`: what the hub had of `root`. `refused`: why it did not take
    /// a step that was there until now.
    fn catch_up(&mut self, had: ValidProject, refused: Option<String>, root: &ValidProject) -> Moved {
        let since = Change::between(&self.seen, root);
        let mut lost: Vec<String> = refused.into_iter().collect();
        let mut kept: Vec<usize> = Vec::new();
        self.seen = self.settled.clone();
        for mut s in std::mem::take(&mut self.steps) {
            let was_out = s.out;
            match s.change.on(&self.seen) {
                Ok(next) => {
                    self.before = Some(std::mem::replace(&mut self.seen, next));
                    s.out = false;
                    // (What comes back was not open.)
                    kept.extend((!was_out).then_some(self.steps.len()));
                }
                Err(clash) => {
                    s.out = true;
                    lost.extend((!was_out).then(|| in_the_way(&clash, &self.seen)));
                    // (The hub need not hear of it then.)
                    if s.n.is_none() {
                        continue;
                    }
                }
            }
            self.steps.push_back(s);
        }
        // What was done since then goes on top. (Not a part of it: half a gesture is nobody's.)
        let (next, since) = match since.on(&self.seen) {
            Ok(next) => (next, Some(&since)),
            Err(clash) => {
                lost.push(in_the_way(&clash, &self.seen));
                (self.seen.clone(), None)
            }
        };
        let more = if lost.len() > 1 { format!(" ({} more like it)", lost.len() - 1) } else { String::new() };
        let lost = lost.first().map(|why| {
            // What the hub had, with what was open here and stays. (With something that was taken
            // nothing is lost: it goes on what it went on before.)
            let kept = kept.iter().map(|i| &*self.steps[*i].change).chain(since);
            let without = kept.fold(had, |p, c| c.as_far_as_free(&p).0);
            Lost { why: format!("{why}{more}"), back: Change::between(root, &without) }
        });
        Moved { change: Change::between(root, &next), lost }
    }

    /// Takes what the hub says of the project, `root` being the one that is open.
    pub fn take(&mut self, tell: &Tell, root: &ValidProject) -> Result<Moved, Astray> {
        if self.astray {
            return Ok(Moved::default());
        }
        let had = self.settled.clone();
        let refused = match tell {
            Tell::Changed { change, .. } => {
                self.settled = change.on(&self.settled).map_err(|c| self.astray(&c))?;
                None
            }
            Tell::Taken { n, .. } | Tell::Refused { n, .. } => {
                let Some(s) = self.steps.front().filter(|s| s.n == Some(*n)) else {
                    return Err(self.astray(&"its number"));
                };
                if matches!(tell, Tell::Taken { .. }) {
                    match s.change.on(&self.settled) {
                        Ok(next) => self.settled = next,
                        Err(clash) => return Err(self.astray(&clash)),
                    }
                }
                let out = s.out;
                self.steps.pop_front();
                match tell {
                    Tell::Refused { why, .. } if !out => Some(why.clone()),
                    // (What is open is what it was: that was in it, or the user has been told that it is not.)
                    _ => return Ok(Moved::default()),
                }
            }
            _ => return Ok(Moved::default()),
        };
        Ok(self.catch_up(had, refused, root))
    }

    fn astray(&mut self, why: &dyn std::fmt::Display) -> Astray {
        log::warn!("the shared project cannot be followed ({why}): it is asked for again");
        self.astray = true;
        Astray
    }

    /// `root`, the open project, did not take in what it was told to: [`Ask::Again`] is to be sent.
    pub fn lose(&mut self, root: &ValidProject) {
        self.astray(&"the open project is another one");
        // (What others did is not in it, and that is no step.)
        self.seen = root.clone();
    }

    /// The whole project as the hub has it now ([`Tell::Welcome`]), also after the line was lost.
    /// Of one's own steps that it did not get, those that go on it stay.
    pub fn again(&mut self, w: &Welcome, root: &ValidProject) -> Result<Moved, ModelError> {
        self.note(root, "");
        let now = w.project.clone().open()?;
        // (What it did get, though the word of it has not come here, is in it as far as nobody has
        // changed or removed it since.)
        let mut had = std::mem::replace(&mut self.settled, now);
        self.steps.retain_mut(|s| {
            let taken = s.n.take().is_some_and(|n| w.taken.contains(&n));
            if taken {
                had = s.change.as_far_as_free(&had).0;
            }
            !taken && !s.out
        });
        (self.me, self.astray) = (w.you, false);
        let moved = self.catch_up(had, None, root);
        // (Or the open project could not take it in.)
        moved.change.on(root).map_err(|c| ModelError::new(Code::Refused, c.to_string()))?;
        Ok(moved)
    }
}

/// What a change is about: the same for two that only set other values.
fn about(change: &Change) -> Vec<(Vec<&str>, Thing<'_>, Does<'_>)> {
    let mut all = Vec::new();
    change.each(&mut |nests, thing, does| all.push((nests.to_vec(), thing, does)));
    all
}
