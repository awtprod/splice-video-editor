//! A member's side: what the hub has, what of their own is on its way there, and how the project
//! they have open keeps up with both.
//!
//! The project that is open is always what the hub has with one's own latest steps laid on top.
//! Each step is sent by itself, without waiting for the word on the last: if one is in somebody's
//! way, only that one goes. What was done while the line was lost is sent as one when it is back, and
//! only what is in somebody's way of it goes.

use std::collections::VecDeque;

use splice_model::change::{Change, Clash, Why};
use splice_model::schema::Project;
use splice_model::{Code, ModelError, ValidProject};

use crate::words::{Ask, Tell, Welcome, Who};

/// The most steps on their way at once. What is done beyond that goes as one with the next.
pub const ON_THEIR_WAY: usize = 32;

/// A step on its way.
struct Sent {
    n: u64,
    change: Box<Change>,
    /// See [`lay`].
    apart: bool,
    /// How much came in that is in its way: that is not in the open project any more, and the user
    /// has been told. (The hub is about to say the same.)
    out: usize,
    /// What is in the open project of it, where that is not all.
    part: Option<Change>,
}

pub struct Seat {
    pub me: Who,
    /// What the hub has, as far as it is known here.
    settled: ValidProject,
    sent: VecDeque<Sent>,
    /// The hub's project with what is on its way.
    seen: ValidProject,
    /// How many have been sent.
    n: u64,
    /// What was done since then may be more than one step: the line was lost.
    apart: bool,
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

/// A change laid onto `p`: all of it or nothing, for half a gesture is nobody's. Or, where it is more than
/// one step (`apart`), as much as is in nobody's way. And what was.
pub fn lay(change: &Change, apart: bool, p: &ValidProject) -> (ValidProject, Vec<Clash>) {
    if apart {
        return change.as_far_as_free(p);
    }
    change.on(p).map_or_else(|clash| (p.clone(), vec![clash]), |next| (next, Vec::new()))
}

impl Seat {
    /// `project`: as the hub has it, and as it is open here.
    pub fn new(me: Who, project: ValidProject) -> Seat {
        Seat { me, seen: project.clone(), settled: project, sent: VecDeque::new(), n: 0, apart: false, astray: false }
    }

    /// What the hub has, as far as it is known here.
    pub fn settled(&self) -> &ValidProject {
        &self.settled
    }

    /// That with what is on its way there: the project as it was when something was sent last.
    pub fn seen(&self) -> &ValidProject {
        &self.seen
    }

    /// Whether the hub has all of `root`, the project that is open, and has said so.
    pub fn level(&self, root: &ValidProject) -> bool {
        self.sent.is_empty() && !self.astray && ValidProject::ptr_eq(&self.settled, root)
    }

    /// What is to be sent of `root`, the project that is open. `said`: what it is, if that is known
    /// better than by looking at it.
    pub fn send(&mut self, root: &ValidProject, said: &str) -> Option<Ask> {
        if self.astray || self.sent.len() >= ON_THEIR_WAY {
            return None;
        }
        if !ValidProject::ptr_eq(&self.seen, root) {
            let change = Box::new(Change::between(&self.seen, root));
            // (The same with other things in it is this one from now on, and not looked at again.)
            self.seen = root.clone();
            let apart = std::mem::take(&mut self.apart);
            if !change.is_empty() {
                self.n += 1;
                self.sent.push_back(Sent { n: self.n, change: change.clone(), apart, out: 0, part: None });
                return Some(Ask::Change { n: self.n, change, said: said.into(), apart });
            }
        }
        if self.sent.is_empty() {
            self.settled = root.clone();
        }
        None
    }

    /// Lays what is on its way onto what the hub has. Says why something of it does not go on it, of
    /// the first that did until now.
    fn see(&mut self) -> Option<String> {
        let (mut lost, mut seen) = (None, self.settled.clone());
        for s in &mut self.sent {
            let (next, clashes) = lay(&s.change, s.apart, &seen);
            if let Some(clash) = clashes.first().filter(|_| clashes.len() > s.out && lost.is_none()) {
                lost = Some(in_the_way(clash, &seen));
            }
            s.out = clashes.len();
            s.part = (s.out > 0).then(|| Change::between(&seen, &next));
            seen = next;
        }
        self.seen = seen;
        lost
    }

    /// Takes what the hub says of the project, `root` being the one that is open.
    pub fn take(&mut self, tell: &Tell, root: &ValidProject) -> Result<Moved, Astray> {
        if self.astray {
            return Ok(Moved::default());
        }
        let mut first = |n: &u64| match self.sent.front() {
            Some(s) if s.n == *n => self.sent.pop_front(),
            _ => None,
        };
        let was = self.settled.clone();
        let refused = match tell {
            Tell::Changed { change, .. } => {
                self.settled = change.on(&self.settled).map_err(|c| self.astray(&c))?;
                None
            }
            Tell::Taken { n, .. } => {
                let Some(s) = first(n) else { return Err(self.astray(&"its number")) };
                let (next, clashes) = lay(&s.change, s.apart, &self.settled);
                if let Some(c) = clashes.first().filter(|_| !s.apart) {
                    return Err(self.astray(c));
                }
                self.settled = next;
                None
            }
            Tell::Refused { n, why } => {
                let Some(s) = first(n) else { return Err(self.astray(&"its number")) };
                s.part.is_none_or(|p| !p.is_empty()).then(|| why.clone())
            }
            _ => return Ok(Moved::default()),
        };
        let before = self.seen.clone();
        let out: Vec<bool> = self.sent.iter().map(|s| s.out > 0 && !s.apart).collect();
        let lost = refused.or(self.see());
        // What was done since it was last sent, if anything, goes on top.
        let mut since = Change::between(&before, root);
        let (next, clashes) = lay(&since, self.apart, &self.seen);
        let why = clashes.first().map(|clash| in_the_way(clash, &self.seen));
        if why.is_some() {
            since = Change::between(&self.seen, &next);
        }
        let lost = lost.or(why).map(|why| {
            // What the hub had, with what was open here and stays. (With something that was taken
            // nothing is lost: it goes on what it went on before.)
            let still = self.sent.iter().zip(out).filter(|(_, out)| !out).map(|(s, _)| s);
            let kept = still.map(|s| s.part.as_ref().unwrap_or(&s.change)).chain([&since]);
            let without = kept.fold(was, |p, c| c.as_far_as_free(&p).0);
            Lost { why, back: Change::between(root, &without) }
        });
        Ok(Moved { change: Change::between(root, &next), lost })
    }

    fn astray(&mut self, why: &dyn std::fmt::Display) -> Astray {
        log::warn!("the shared project cannot be followed ({why}): it is asked for again");
        self.astray = true;
        Astray
    }

    /// The open project did not take in what it was told to: [`Ask::Again`] is to be sent.
    pub fn lose(&mut self) {
        self.astray(&"the open project is another one");
    }

    /// The whole project as the hub has it now ([`Tell::Welcome`]), also after the line was lost.
    /// Of one's own work that it did not get, what goes on it stays.
    pub fn again(&mut self, w: &Welcome, root: &ValidProject) -> Result<Moved, ModelError> {
        let now = w.project.clone().open()?;
        // (What it did get, though the word of it has not come here, is in it as far as nobody has
        // changed or removed it since.)
        let had = self.sent.iter().filter(|s| w.taken.contains(&s.n));
        let had = had.fold(self.settled.clone(), |p, s| s.change.as_far_as_free(&p).0);
        let mine = Change::between(&had, root);
        let (next, clashes) = mine.as_far_as_free(&now);
        let lost = clashes.first().map(|c| {
            let more = if clashes.len() > 1 { format!(" ({} more like it)", clashes.len() - 1) } else { String::new() };
            let (without, _) = Change::between(&now, &next).as_far_as_free(&had);
            Lost { why: format!("{}{more}", in_the_way(c, &next)), back: Change::between(root, &without) }
        });
        *self = Seat { n: self.n, apart: true, ..Seat::new(w.you, now) };
        let change = Change::between(root, &next);
        // (Or the open project could not take it in.)
        change.on(root).map_err(|c| ModelError::new(Code::Refused, c.to_string()))?;
        Ok(Moved { change, lost })
    }
}
