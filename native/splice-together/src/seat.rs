//! A member's side: what the hub has, what of their own is on its way there, and how the project
//! they have open keeps up with both.
//!
//! The project that is open is always what the hub has with one's own latest steps laid on top.
//! Each step is sent by itself, without waiting for the word on the last: if one is in somebody's
//! way, only that one goes, and what rests on it. While the line is lost the steps wait, and go like
//! that when it is back.

use std::collections::VecDeque;

use splice_model::change::{Change, Clash, Why};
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
    /// The hub's project with those before it, if that is known.
    before: Option<ValidProject>,
    /// Something came in that is in its way: it is not in the open project any more, and the user
    /// has been told. (The hub is about to say the same.)
    out: bool,
}

impl Step {
    /// What takes it back, right after it was done.
    fn back(&self) -> Option<Change> {
        let was = self.before.as_ref()?;
        let now = self.change.on(was).ok()?;
        Some(Change::between(&now, was))
    }
}

pub struct Seat {
    pub me: Who,
    /// What the hub has, as far as it is known here.
    settled: ValidProject,
    /// Those on their way come first.
    steps: VecDeque<Step>,
    /// The hub's project with those steps.
    seen: ValidProject,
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

/// The sequence of `p` that a clash is in: `p`, or one nested in it.
fn sequence<'p>(clash: &Clash, p: &'p Project) -> Option<&'p Project> {
    let (mut p, mut at) = (p, &clash.at[..]);
    while let [list, id, field, within @ ..] = at
        && list == "media"
        && field == "nestedProject"
    {
        (p, at) = (p.media_by_id(id)?.nested_project.as_deref()?, within);
    }
    Some(p)
}

/// In plain words what stands in a change's way. A clip's name is that in the first of `all` that has it.
pub fn in_the_way(clash: &Clash, all: &[&Project]) -> String {
    let there = |id| all.iter().find_map(|p| sequence(clash, p).and_then(|p| Some((p, p.clip(id)?))));
    let name = clash.clip().and_then(there).and_then(|(p, c)| {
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
    // (Something in a clip that is gone, or new, is a change of the clip.)
    let part = clash.clip().or(clash.media()).and(clash.field()).is_some();
    match clash.why {
        Why::Impossible => {
            let e = clash.error.as_ref().map(|e| format!(" ({})", e.message)).unwrap_or_default();
            format!("It does not go together with what somebody else has just done{e}.")
        }
        Why::Gone if !part => format!("Somebody else has just removed {what}."),
        Why::There if !part => format!("Somebody else has just made {what}."),
        _ => format!("Somebody else changed {what} at the same moment."),
    }
}

impl Seat {
    /// `project`: as the hub has it, and as it is open here.
    pub fn new(me: Who, project: ValidProject) -> Seat {
        let seen = project.clone();
        Seat { me, settled: project, steps: VecDeque::new(), seen, n: 0, astray: false }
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
        let mut change = Change::between(&self.seen, root);
        let mut before = self.seen.clone();
        let mut said = said.to_owned();
        // What takes back the last step that waits is none, and neither is it; and a number that is drawn
        // along is set again and again, which is one step.
        if let Some(Step { n: None, change: last, said: name, before: Some(was), .. }) = self.steps.back() {
            let both = Change::between(was, root);
            if both.is_empty() || last.sets_the_same(&change) {
                (change, before) = (both, was.clone());
                said = if said.is_empty() { name.clone() } else { said };
                self.steps.pop_back();
            }
        }
        // (The same with other things in it is this one from now on, and not looked at again.)
        self.seen = root.clone();
        if !change.is_empty() {
            let change = Box::new(change);
            self.steps.push_back(Step { n: None, change, said, before: Some(before), out: false });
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
    /// open, since the last of them. `refused`: a step that the hub did not take, and why.
    fn catch_up(&mut self, refused: Option<(Step, String)>, root: &ValidProject) -> Moved {
        let since = Change::between(&self.seen, root);
        let was = std::mem::replace(&mut self.seen, self.settled.clone());
        // Why each that is lost now is, and what takes it back.
        let mut lost: Vec<(String, Option<Change>)> = Vec::new();
        lost.extend(refused.map(|(s, why)| (why, s.back())));
        for mut s in std::mem::take(&mut self.steps) {
            match s.change.on(&self.seen) {
                Ok(next) => {
                    s.before = Some(std::mem::replace(&mut self.seen, next));
                    s.out = false;
                }
                Err(clash) => {
                    if !std::mem::replace(&mut s.out, true) {
                        lost.push((in_the_way(&clash, &[&self.seen, root]), s.back()));
                    }
                    // (The hub need not hear of it then.)
                    if s.n.is_none() {
                        continue;
                    }
                }
            }
            self.steps.push_back(s);
        }
        // What was done since then goes on top. (Not a part of it: half a gesture is nobody's.)
        let next = since.on(&self.seen).unwrap_or_else(|clash| {
            lost.push((in_the_way(&clash, &[&self.seen, root]), Some(Change::between(root, &was))));
            self.seen.clone()
        });
        let more = if lost.len() > 1 { format!(" ({} more like it)", lost.len() - 1) } else { String::new() };
        let lost = lost.first().map(|(why, _)| {
            // What was open here without that, the latest taken back first. It need not go together: what
            // stays may be where one of them had made room.
            let backs = lost.iter().rev().filter_map(|(_, back)| back.as_ref());
            let without = backs.fold(root.to_project(), |p, back| back.part_on(&p).unwrap_or(p));
            Lost { why: format!("{why}{more}"), back: Change::between(root, &without) }
        });
        Moved { change: Change::between(root, &next), lost }
    }

    /// Takes what the hub says of the project, `root` being the one that is open.
    pub fn take(&mut self, tell: &Tell, root: &ValidProject) -> Result<Moved, Astray> {
        if self.astray {
            return Ok(Moved::default());
        }
        let refused = match tell {
            Tell::Changed { change, .. } => {
                self.settled = change.on(&self.settled).map_err(|c| self.astray(&c))?;
                None
            }
            Tell::Taken { n, .. } | Tell::Refused { n, .. } => {
                let first = self.steps.front().is_some_and(|s| s.n == Some(*n));
                let Some(s) = first.then(|| self.steps.pop_front()).flatten() else {
                    return Err(self.astray(&"its number"));
                };
                match tell {
                    Tell::Refused { why, .. } if !s.out => Some((s, why.clone())),
                    // (Of that the user has been told.)
                    Tell::Refused { .. } => return Ok(Moved::default()),
                    // (What is open is what it was, with this in what the hub has.)
                    _ => {
                        self.settled = s.change.on(&self.settled).map_err(|c| self.astray(&c))?;
                        return Ok(Moved::default());
                    }
                }
            }
            _ => return Ok(Moved::default()),
        };
        Ok(self.catch_up(refused, root))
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
        self.steps.iter_mut().for_each(|s| s.before = None);
    }

    /// The whole project as the hub has it now ([`Tell::Welcome`]), also after the line was lost.
    /// Of one's own steps that it did not get, those that go on it stay.
    pub fn again(&mut self, w: &Welcome, root: &ValidProject) -> Result<Moved, ModelError> {
        self.note(root, "");
        self.settled = w.project.clone().open()?;
        // (What it did get, though the word of it has not come here, is in it as far as nobody has
        // changed or removed it since.)
        self.steps.retain_mut(|s| {
            let taken = s.n.take().is_some_and(|n| w.taken.contains(&n));
            !taken && !s.out
        });
        (self.me, self.astray) = (w.you, false);
        let moved = self.catch_up(None, root);
        // (Or the open project could not take it in.)
        moved.change.on(root).map_err(|c| ModelError::new(Code::Refused, c.to_string()))?;
        Ok(moved)
    }
}
