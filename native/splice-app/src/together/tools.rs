//! What an AI agent works with that has joined a shared project (`splice-app --mcp-join`): a Splice
//! of its own without a window ([`crate::mcp::alone`]), its project the shared one. It is told what
//! the others did, can say what it takes on, and its call is answered once its change has reached
//! the project that all work in.

use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use splice_model::change::Change;
use splice_model::{Time, ValidProject};
use splice_together::line::Invitation;
use splice_together::seat::{Lost, Moved};
use splice_together::words::{Ask, Claim, HOST};

use super::{find, news, who};
use crate::agent::eyes::Seen;
use crate::agent::schema::{list, object, seconds, text, whole};
use crate::agent::tools::{Did, Kind, Tool, secs};
use crate::app::SpliceApp;
use crate::mcp::{Job, protocol};

/// The longest an agent waits for the project to be saved.
const SAVES: Duration = Duration::from_secs(40);

/// The tools that are about nothing an agent could have read wrongly.
const NOT_READ: [&str; 3] = ["undo", "release_work", "save_project"];

/// Whether what a call does is about nothing the agent could have read wrongly. (What it does again can by now
/// be about more than it was.)
fn needs_no_reading(job: &Job) -> bool {
    NOT_READ.contains(&job.tool.name) && job.args["what"] != "redo"
}

/// The answer to a call that is not done, as something `it` is about was changed: `what`, `how` that is read
/// again, and what comes `then`.
fn unread(it: &str, (what, how): (String, String), then: &str) -> String {
    format!(
        "Nothing was done, because {it} has changed since you last read it. {what}. Read it again with {how}, then {then}."
    )
}

const ONCE_MORE: &str = "call this once more for how it is now";

/// Which project an agent joins.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Want {
    /// The one that is shared on this computer.
    #[default]
    Here,
    /// Of those the one with this name.
    Named(String),
    By(Box<Invitation>),
}

impl std::str::FromStr for Want {
    type Err = String;

    fn from_str(s: &str) -> Result<Want, String> {
        let s = s.trim();
        Ok(match s {
            "" => Want::Here,
            _ if s.contains("://") => Want::By(Box::new(s.parse()?)),
            _ => Want::Named(s.into()),
        })
    }
}

/// This Splice as an AI agent's.
#[derive(Default)]
pub struct AsAgent {
    want: Want,
    /// What the user has it called.
    called: Option<String>,
    /// What its program calls itself, once it has said so.
    pub client: Arc<Mutex<Option<String>>>,
    /// The name the others know.
    told: Option<String>,
    /// It has tried to join once by itself.
    tried: bool,
    /// The call that waits until it is in.
    held: Option<Job>,
    /// Why it could not join.
    pub(super) failed: Option<String>,
    /// Why it is not in the project any more.
    pub(super) over: Option<String>,
    /// It was sent away, and does not come back by itself.
    pub(super) removed: bool,
    /// What it is at.
    pub(super) doing: String,
    /// The project that its call began with, or goes on with, and how much had been done in it by then. (None
    /// while an open nested sequence does not write back.)
    knew: Option<(ValidProject, u64)>,
}

impl AsAgent {
    /// `called`: what the others see it as, instead of what its program calls itself.
    pub fn new(want: Want, called: Option<String>) -> AsAgent {
        AsAgent { want, called, ..Default::default() }
    }

    pub(super) fn name(&self) -> String {
        let client = || self.client.lock().unwrap_or_else(|e| e.into_inner()).clone();
        self.called.clone().or_else(client).unwrap_or_else(|| "AI agent".into())
    }
}

/// The tools only an agent in a shared project has. (`save_project` is in place of the usual one.)
pub fn tools() -> Vec<Tool> {
    let clips = || list(text("A clip's id."), 1, 500, "Clips that others are to leave alone.");
    vec![
        Tool {
            name: "work_together",
            kind: Kind::Look,
            about: "Who works in this shared project (people and other AI agents), where they are and what they have selected, which work is taken on by whom, and what was done last. Look before you begin and whenever something was refused.",
            schema: object(&[], &[]),
            run: |app, _| look(app),
            says: |_, _| "See who works here".into(),
        },
        Tool {
            name: "claim_work",
            kind: Kind::Place,
            about: "Takes on a part of the work, so that other AI agents leave it alone until you release it: clips, a stretch of the open sequence, or both. Changes that other agents make to these clips, or to what is in the stretch, are refused; people can still change everything. The sequence's settings, its tracks' switches and faders, captions and markers are nobody's. Fails if another agent has any of it. Take only what you are about to work on.",
            schema: object(
                &[
                    ("what", text("What you will do there, in a few words: the others read it.")),
                    ("clips", clips()),
                    ("from", seconds("Where the stretch begins, seconds.")),
                    ("to", seconds("Where it ends.")),
                ],
                &["what"],
            ),
            run: claim,
            says: |_, a| format!("Take on: {}", a["what"].as_str().unwrap_or_default()),
        },
        Tool {
            name: "release_work",
            kind: Kind::Place,
            about: "Lets others at what you have taken on, once you are done with it.",
            schema: object(&[("claim", whole(1, i64::from(u32::MAX), "Its number; all of yours if not given."))], &[]),
            run: |app, a| {
                let at = app.together.at.as_deref().ok_or(NOT_IN)?;
                let which = a["claim"].as_u64().and_then(|n| u32::try_from(n).ok());
                if which.is_some_and(|n| !at.claims.iter().any(|c| c.id == n && c.who == at.me())) {
                    return Err("You have no such claim: work_together lists them.".into());
                }
                at.way.say(Ask::Release(which));
                Ok(Did::Said("Others can work there again.".into()))
            },
            says: |_, _| "Release what was taken on".into(),
        },
        Tool {
            name: "save_project",
            kind: Kind::Files,
            about: "Has the project saved in its own file, by the Splice that shares it.",
            schema: object(&[], &[]),
            run: |app, _| save(app),
            says: |_, _| "Save the project".into(),
        },
    ]
}

/// The usual tools that an agent in somebody else's project does not have.
pub const NOT_THERE: [&str; 2] = ["open_project", "save_to_premiere"];

const NOT_IN: &str = "This Splice is in no shared project just now.";
const SENT_AWAY: &str = "The person who shares the project has sent you away from it, so this Splice does nothing more. Do not try to get back in: tell your user.";
const JOINS_AGAIN: &str = "Your next call tries to join again: read the project anew then.";

fn look(app: &mut SpliceApp) -> Result<Did, String> {
    let at = app.together.at.as_deref().ok_or(NOT_IN)?;
    let p = app.doc.root_project()?;
    let sequence = |nests: &[String]| news::sequence(&p, nests).unwrap_or_else(|| "the main sequence".into());
    let member = |m: &splice_together::words::Member| {
        let mut v = json!({
            "name": m.name,
            "is": if m.agent { "AI agent" } else { "person" },
            "in": sequence(&m.place.nests),
            "at": secs(m.place.time),
            "clips": m.place.clips.iter().take(20).collect::<Vec<_>>(),
        });
        if m.id == at.me() {
            v["you"] = true.into();
        }
        if m.id == HOST {
            v["sharesTheProject"] = true.into();
        }
        if !m.place.doing.is_empty() {
            v["doing"] = m.place.doing.clone().into();
        }
        v
    };
    let claim = |c: &Claim| {
        let by = at.members.iter().find(|m| m.id == c.who).map(|m| m.name.clone());
        let by = by.unwrap_or_else(|| "somebody whose connection was lost, and who may be back in a moment".into());
        json!({
            "claim": c.id,
            "by": by,
            "yours": c.who == at.me(),
            "what": c.what,
            "in": sequence(&c.nests),
            "clips": c.clips.iter().take(50).collect::<Vec<_>>(),
            "stretch": c.span.map(|(a, b)| json!({ "from": secs(a), "to": secs(b) })),
        })
    };
    let done: Vec<String> = at.did.iter().rev().take(30).rev().map(|d| format!("{}: {}", who(d), d.what)).collect();
    let v = json!({
        "members": at.members.iter().map(member).collect::<Vec<_>>(),
        "takenOn": at.claims.iter().map(claim).collect::<Vec<_>>(),
        "doneLast": done,
    });
    Ok(Did::Said(v.to_string()))
}

fn claim(app: &mut SpliceApp, a: &Value) -> Result<Did, String> {
    let nests: Vec<String> = app.doc.nests.iter().map(|f| f.media.to_string()).collect();
    let at = app.together.at.as_deref_mut().ok_or(NOT_IN)?;
    let time = |v: &Value| v.as_f64().and_then(Time::from_secs_f64);
    let span = match (time(&a["from"]), time(&a["to"])) {
        (Some(from), Some(to)) => Some((from, to)),
        (None, None) => None,
        _ => return Err("A stretch needs both from and to.".into()),
    };
    let clips = a["clips"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect();
    let what = a["what"].as_str().unwrap_or_default().to_string();
    let (tx, rx) = channel();
    at.claiming.push_back(tx);
    at.way.say(Ask::Claim(Claim { id: 0, who: at.me(), nests, clips, span, what }));
    let then = |app: &mut SpliceApp| {
        let at = app.together.at.as_deref_mut().ok_or(NOT_IN)?;
        let id = at.claimed.take().ok_or(NOT_IN)?;
        at.mine.push(id);
        let said = "It is yours until you call release_work or leave, or nothing is heard of you for ten minutes.";
        Ok(json!({ "claim": id, "note": said }).to_string())
    };
    Ok(Did::Once(rx, Box::new(then)))
}

fn save(app: &mut SpliceApp) -> Result<Did, String> {
    let at = app.together.at.as_deref_mut().ok_or(NOT_IN)?;
    let (tx, rx) = channel();
    at.saving.push(tx);
    at.way.say(Ask::Save);
    Ok(Did::Once(in_time(rx), Box::new(|_| Ok("Saved.".into()))))
}

/// `rx`, or that it took too long. (The window it is saved in may have a question open.)
fn in_time(rx: Receiver<Result<(), String>>) -> Receiver<Result<(), String>> {
    let (tx, out) = channel();
    std::thread::spawn(move || {
        let late = "It was not said in time whether the project was saved: the person who shares it may have a question open in Splice.";
        let _ = tx.send(rx.recv_timeout(SAVES).unwrap_or_else(|_| Err(late.into())));
    });
    out
}

/// The project an agent wants, among those that are shared here.
fn chosen(want: &Want, all: Vec<find::Found>) -> Result<Invitation, String> {
    let how = "In Splice: Window, “Work together…”.";
    let name = match want {
        Want::By(i) => return Ok((**i).clone()),
        Want::Here => None,
        Want::Named(n) => Some(n.to_lowercase()),
    };
    let named = |f: &find::Found| name.as_ref().is_none_or(|n| f.name.to_lowercase() == *n);
    let (open, shut): (Vec<_>, Vec<_>) = all.into_iter().filter(named).partition(|f| f.agents);
    let which = name.map(|n| format!(" called “{n}”")).unwrap_or_default();
    match (open.as_slice(), shut.as_slice()) {
        ([one], _) => Ok(one.invitation.clone()),
        ([], []) => Err(format!(
            "No project{which} is shared on this computer. Ask the user to share the one they have open. {how}"
        )),
        ([], [f, ..]) => {
            Err(format!("“{}” is shared, but AI agents are not let in. The user can allow it. {how}", f.name))
        }
        (many, _) => {
            let names: Vec<String> = many.iter().map(|f| format!("“{}”", f.name)).collect();
            Err(format!(
                "Several projects are shared on this computer: {}. This Splice has to be started with the name of one: --mcp-join NAME.",
                names.join(", ")
            ))
        }
    }
}

impl SpliceApp {
    /// This Splice is an agent's from now on.
    pub fn work_as_agent(&mut self, a: AsAgent) {
        self.together.agent = Some(a);
    }

    fn joins(&mut self) -> Result<(), String> {
        let Some(a) = &self.together.agent else { return Ok(()) };
        let to = chosen(&a.want, find::here(&self.config_dir))?;
        self.start_joining(to);
        Ok(())
    }

    /// Joins as soon as it can, and has the others know its name once its program has said it.
    pub(super) fn join_as_agent(&mut self) {
        let Some(a) = &mut self.together.agent else { return };
        let name = a.name();
        if let Some(at) = &self.together.at {
            if a.told.as_ref() != Some(&name) {
                at.way.say(Ask::Name(name.clone()));
                a.told = Some(name);
            }
        } else if !std::mem::replace(&mut a.tried, true)
            && let Err(why) = self.joins()
        {
            // (Its first call tries again, and is told.)
            crate::crashlog::tell(&why);
        }
    }

    /// The next call another program wants done, once this Splice is in the project it is for.
    pub(crate) fn next_job(&mut self) -> Option<Job> {
        loop {
            let held = self.together.agent.as_mut().and_then(|a| a.held.take());
            let waited = held.is_some();
            let job = held.or_else(|| self.agent.outside.next())?;
            if job.gone.load(std::sync::atomic::Ordering::Acquire) {
                continue;
            }
            let Some(a) = &mut self.together.agent else { return Some(job) };
            if self.together.at.is_some() {
                return Some(job);
            }
            if a.removed {
                let _ = job.answer.send(protocol::answer(Err(SENT_AWAY.into())));
                continue;
            }
            // (It has been in one before: what it knows is not of the one it would join now.)
            let failed = a.failed.take().filter(|_| waited);
            let why = match a.over.take().or(failed) {
                Some(why) => Err(format!("{why} {JOINS_AGAIN}")),
                None if self.together.joining.is_some() => Ok(()),
                None => self.joins(),
            };
            match why {
                Ok(()) => {
                    if let Some(a) = &mut self.together.agent {
                        a.held = Some(job);
                    }
                    return None;
                }
                Err(why) => {
                    let _ = job.answer.send(protocol::answer(Err(why)));
                }
            }
        }
    }

    /// Gives back what was taken on for a call that nobody waited for any more: the agent does not
    /// know that it has it.
    pub(super) fn release_unasked(&mut self) {
        let Some(at) = self.together.at.as_deref_mut().filter(|at| !at.is_lost() && at.claiming.is_empty()) else {
            return;
        };
        if self.together.agent.is_none() || self.agent.outside.busy() {
            return;
        }
        let (me, mine) = (at.seat.me, &at.mine);
        for c in at.claims.extract_if(.., |c| c.who == me && !mine.contains(&c.id)) {
            at.way.say(Ask::Release(Some(c.id)));
        }
    }

    /// Something is about to be done: what was refused before is not about it.
    pub(crate) fn begins_together(&mut self) {
        if let Some(at) = self.together.at.as_deref_mut() {
            at.refused = None;
        }
    }

    /// What was done, or that it did not stay in the project that all work in.
    pub(crate) fn kept_together(&mut self, got: Result<Seen, String>) -> Result<Seen, String> {
        match self.together.at.as_deref_mut().and_then(|at| at.refused.take()) {
            Some(why) => Err(format!(
                "This was not kept, and nothing of it is in the project. {why} Read the project again before you go on."
            )),
            None => got,
        }
    }

    /// Why an agent's call is not done now, if so. Otherwise it is at it from here on.
    pub(crate) fn not_now_together(&mut self, job: &Job) -> Option<String> {
        self.begins_together();
        let nests: Vec<String> = self.doc.nests.iter().map(|f| f.media.to_string()).collect();
        let at = self.together.at.as_deref_mut()?;
        let a = self.together.agent.as_mut()?;
        if at.is_lost() {
            return Some("The connection to the shared project is lost just now, and nothing was done. Splice is trying to get back in: call again in a few seconds.".into());
        }
        let tool = job.tool;
        let looks = matches!(tool.kind, Kind::Look | Kind::Picture);
        at.news.call(job.came, tool.name, &job.args, &nests);
        let changes = tool.kind == Kind::Change;
        if !looks
            && !needs_no_reading(job)
            && let Some(what) = at.news.concerns(tool.name, &job.args, &nests, changes)
        {
            return Some(unread("what this call is about", what, ONCE_MORE));
        }
        a.doing.clone_from(&job.says);
        a.knew = self.doc.root_project().ok().map(|p| (p, at.news.all()));
        None
    }

    /// What an agent's call has done until now is taken back if it is about something that others have
    /// done and the agent has not read: why, then. (A clip that is put somewhere can be over another
    /// one that the call did not name.) What others did while it was at it, as when it listened to a clip
    /// for long, is only in its way where the two do not go together.
    pub(crate) fn unread_together(&mut self, job: &Job) -> Option<String> {
        let here: Vec<String> = self.doc.nests.iter().map(|f| f.media.to_string()).collect();
        let a = self.together.agent.as_mut()?;
        let at = self.together.at.as_deref().filter(|_| !needs_no_reading(job))?;
        // (What does not write back goes nowhere yet.)
        let (was, now) = (at.seat.seen(), self.doc.root_project().ok()?);
        let knew = a.knew.replace((now.clone(), at.news.all()));
        if at.news.is_read() {
            return None;
        }
        let change = Change::between(was, &now);
        let upto = knew.as_ref().filter(|(p, _)| change.on(p).is_ok()).map_or(u64::MAX, |(_, n)| *n);
        let what = at.news.met_by(&change, was, &now, &here, upto)?;
        let back = Change::between(&now, was);
        // (As if the others had not let it in: nothing of it stays, nor can it be done again.)
        self.take_in(Moved { change: back.clone(), lost: Some(Lost { why: what.0.clone(), back }) });
        self.begins_together();
        let more = " Nor is what you did in the nested sequence before that and that had not reached the others.";
        let again = "do it by the tools that you did it with at first, for it cannot be redone any more";
        let then = if job.tool.name == "undo" { again } else { ONCE_MORE };
        let why = unread("something that it would change or take away", what, then);
        Some(why + if knew.is_none() { more } else { "" })
    }

    /// What an agent's call came to, once what it did has reached the project that all work in:
    /// with what the others did meanwhile.
    pub(crate) fn told_together(&mut self, got: Result<Seen, String>) -> Result<Seen, String> {
        if let Some(a) = &mut self.together.agent {
            a.doing.clear();
            if self.together.at.is_none() {
                let why = a.over.take().unwrap_or_else(|| NOT_IN.into());
                return got
                    .and(Err(format!("{why} What this call did may not have reached the others. {JOINS_AGAIN}")));
            }
        }
        let got = self.kept_together(got);
        let behind = self.doc.root_project().err();
        let Some(at) = self.together.at.as_deref_mut() else { return got };
        if let Ok(seen) = &got {
            at.news.looked(&seen.text);
        }
        let got = match (got, behind) {
            (Ok(s), Some(why)) => {
                let note = "Nothing that is done in the open nested sequence reaches the others for now.";
                Ok(Seen { text: format!("{}\n\n{note} {why}", s.text), ..s })
            }
            (got, _) => got,
        };
        let Some(news) = at.news.tell() else { return got };
        match got {
            Ok(s) => Ok(Seen { text: format!("{}\n\n{news}", s.text), ..s }),
            Err(e) => Err(format!("{e}\n\n{news}")),
        }
    }
}
