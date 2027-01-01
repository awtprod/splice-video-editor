//! Working on one project with others at the same time, people and AI agents: sharing the open
//! project, joining somebody else's, and what goes to and fro then. (How that works is
//! [`splice_together`]'s.)
//!
//! What is done here goes out after every command, so that each is a step of its own to the
//! others, and what they do comes in between two frames, never under a pointer that is held down.
//! Everybody undoes only what they did themselves. The window that shares a project keeps it: a
//! save by anybody else is done there.

pub mod find;
mod hidden;
pub mod marks;
pub mod nests;
pub mod news;
pub mod panel;
pub mod tools;

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use splice_model::ValidProject;
use splice_model::change::{Change, Clash};
use splice_model::edit::Ids;
use splice_together::line::Invitation;
use splice_together::seat::{self, Astray, Moved, Seat};
use splice_together::session::{Ended, Sharing, Way, join, share};
use splice_together::words::{Ask, Claim, Did, HOST, Member, Place, Tell, Welcome, Who};

use crate::app::SpliceApp;
use crate::commands::Command;
use crate::dialogs::Then;
use crate::document::{Document, NestFrame};

/// How often the others are told where somebody is.
const PLACES: Duration = Duration::from_millis(100);
/// How long it is tried to get back to a project after the line was lost, and how often.
const TRIES: Duration = Duration::from_secs(60);
const AGAIN: Duration = Duration::from_secs(2);
/// The longest one frame takes in what others did.
const A_WHILE: Duration = Duration::from_millis(12);
/// How long is waited, when it ends here, for what is still on its way.
const LAST_WORDS: Duration = Duration::from_secs(3);
/// How many changes are listed.
const LISTED: usize = 60;
/// The most selected clips the others are told of.
const CLIPS: usize = 500;

/// What is remembered of it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// What the others call the user (empty: as they are called on this computer).
    pub name: String,
    /// AI agents on this computer may join a project shared here.
    pub agents: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings { name: String::new(), agents: true }
    }
}

/// The settings in a preferences file; the usual ones when they cannot be read.
pub fn read<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Settings, D::Error> {
    let v = <serde_json::Value as Deserialize>::deserialize(d)?;
    Ok(serde_json::from_value(v).unwrap_or_default())
}

/// The commands.
#[derive(Clone, Debug, PartialEq)]
pub enum Do {
    Show,
    Close,
    /// Share the open project.
    Share,
    /// Share it no more, or leave the one that somebody else shares.
    Leave,
    /// Let people on other computers in, or nobody new from there.
    Others(bool),
    /// Let AI agents in, or send them away.
    Agents(bool),
    /// What the user is called.
    Name(String),
    /// Join a project (after the question about unsaved work).
    Join(Box<Invitation>),
    /// Have somebody leave.
    Remove(Who),
    /// Go where somebody is.
    GoTo(Who),
}

/// Somebody else's project that is being reached.
struct Joining {
    to: Invitation,
    from: Reached,
    /// The document that is given up for it.
    generation: u64,
}

type Reached = Receiver<Result<(Way, Box<Welcome>), String>>;

/// The line was lost: since when, when it is tried again, and the try under way.
struct Lost {
    since: Instant,
    next: Instant,
    trying: Option<Reached>,
    /// The project as it was when it was last looked at for what the user has done since.
    seen: Option<ValidProject>,
}

/// The project that is open is one that others work in too, or can.
pub struct Shared {
    way: Way,
    seat: Seat,
    /// This window shares it.
    host: Option<Host>,
    /// How to come back to it: where it is, and what lets this member in again.
    to: Option<Invitation>,
    pass: String,
    lost: Option<Lost>,
    pub members: Vec<Member>,
    pub claims: Vec<Claim>,
    /// What was done last, the oldest first.
    pub did: VecDeque<Did>,
    /// Where the others were told the user is, and when.
    place: Place,
    placed: Instant,
    /// What an agent works on, which it has no playhead or selection for.
    works: Option<Place>,
    /// Why the last thing done here did not stay.
    refused: Option<String>,
    news: news::News,
    /// Who waits for the project to be saved, or for an answer about a claim.
    saving: Vec<Sender<Result<(), String>>>,
    claiming: VecDeque<Sender<Result<(), String>>>,
    claimed: Option<u32>,
    /// The claims of its own that an agent has been told of.
    mine: Vec<u32>,
}

struct Host {
    sharing: Sharing,
    /// How others on this computer find it.
    posted: find::Posted,
    /// The project's file, as the others were told.
    file: Option<PathBuf>,
    /// Who wants it saved once the save under way is done, or once it is not left after all.
    save_next: Option<Who>,
    /// The others are held up ([`Ask::Hold`]): the project is about to be left.
    holds: bool,
}

/// What the open project is like: how each open sequence was edited last ([`Editor::state`]), and how
/// often others had changed something.
type Mark = (Vec<Arc<()>>, u64);

#[derive(Default)]
pub struct State {
    /// The window about it is open.
    pub open: bool,
    pub at: Option<Box<Shared>>,
    joining: Option<Joining>,
    form: panel::Form,
    /// This Splice is an AI agent's, and works only in a project that is shared.
    pub(crate) agent: Option<tools::AsAgent>,
    /// How often others have changed something, and how often when the user was to give up the open
    /// project last.
    came: u64,
    asked: u64,
    /// The project whose unsaved work may go: the user has said so, or it is being saved for that.
    settled: Option<Mark>,
}

impl State {
    /// Something may come in at any time.
    pub(crate) fn busy(&self) -> bool {
        self.at.is_some() || self.joining.is_some()
    }
}

impl Shared {
    fn new(way: Way, seat: Seat) -> Shared {
        Shared {
            way,
            seat,
            host: None,
            to: None,
            pass: String::new(),
            lost: None,
            members: Vec::new(),
            claims: Vec::new(),
            did: VecDeque::new(),
            place: Place::default(),
            placed: Instant::now(),
            works: None,
            refused: None,
            news: Default::default(),
            saving: Vec::new(),
            claiming: VecDeque::new(),
            claimed: None,
            mine: Vec::new(),
        }
    }

    /// This one's number.
    pub fn me(&self) -> Who {
        self.seat.me
    }

    pub fn is_host(&self) -> bool {
        self.host.is_some()
    }

    /// Whether the line to it is lost for now.
    pub fn is_lost(&self) -> bool {
        self.lost.is_some()
    }

    pub fn others(&self) -> impl Iterator<Item = &Member> {
        self.members.iter().filter(|m| m.id != self.seat.me)
    }

    /// Whether the sequence inside the nests `theirs` is the one that is open here.
    fn is_in(theirs: &[String], nests: &[NestFrame]) -> bool {
        theirs.len() == nests.len() && theirs.iter().zip(nests).all(|(id, f)| f.media == **id)
    }

    /// Whether people on other computers can join.
    pub fn to_others(&self) -> bool {
        self.host.as_ref().is_some_and(|h| h.sharing.to_others())
    }

    /// What somebody needs to join.
    pub fn invitation(&self) -> Option<Invitation> {
        self.host.as_ref().map(|h| h.sharing.invitation())
    }

    /// An agent hears what others did while it could not: `moved` brought it into `root`.
    fn missed(&mut self, moved: &Moved, root: &ValidProject) {
        if moved.change.is_empty() {
            return;
        }
        let now = self.seat.settled();
        let what = splice_together::words::told(&moved.change, root, now);
        let did = Did { who: HOST, name: "While the connection was lost".into(), agent: false, what };
        self.news.add(&moved.change, &did, root, now);
    }

    /// What was done, for the list.
    fn note(&mut self, did: &Did) {
        self.did.push_back(did.clone());
        if self.did.len() > LISTED {
            self.did.pop_front();
        }
    }

    fn welcomed(&mut self, w: Welcome) {
        (self.members, self.claims, self.did) = (w.members, w.claims, w.did.into());
        if !w.pass.is_empty() {
            self.pass = w.pass;
        }
    }
}

/// Who has done something, as it is written.
pub(crate) fn who(did: &Did) -> String {
    if did.agent { format!("{} (AI)", did.name) } else { did.name.clone() }
}

impl SpliceApp {
    /// What the others call the user.
    pub fn together_name(&self) -> String {
        let system = || ["USER", "USERNAME"].iter().find_map(|v| std::env::var(v).ok()).unwrap_or_default();
        let own = self.prefs.together.name.trim();
        splice_together::words::name(&if own.is_empty() { system() } else { own.into() })
    }

    pub(crate) fn together_do(&mut self, what: Do) -> Result<(), String> {
        match what {
            Do::Show => self.together.open = true,
            Do::Close => self.together.open = false,
            Do::Share => self.share_project()?,
            Do::Leave => {
                if self.together.joining.take().is_some() {
                    self.doc.editor.edit_block = None;
                }
                self.leave_shared()?;
            }
            Do::Others(on) => {
                let at = self.together.at.as_deref_mut().ok_or(NOT_SHARED)?;
                let host = at.host.as_mut().ok_or(NOT_THE_HOST)?;
                let opened = host.sharing.open(on);
                host.posted.write(&host.sharing.invitation().here());
                opened?;
            }
            Do::Agents(on) => {
                self.prefs.together.agents = on;
                self.save_prefs();
                if let Some(h) = self.together.at.as_deref_mut().and_then(|at| at.host.as_mut()) {
                    h.sharing.agents(on);
                    h.posted.agents = on;
                    h.posted.write(&h.sharing.invitation().here());
                }
            }
            Do::Name(name) => {
                self.prefs.together.name = name.trim().to_string();
                self.save_prefs();
                let name = self.together_name();
                if let Some(at) = &self.together.at {
                    at.way.say(Ask::Name(name));
                }
            }
            Do::Join(to) => {
                if self.together.joining.is_some() {
                    return Err("Another project is being joined already.".into());
                }
                if self.together.at.is_some() {
                    return Err("Leave the project you are in first.".into());
                }
                self.leave_for(Then::Join(to));
            }
            Do::Remove(who) => {
                let at = self.together.at.as_deref_mut().ok_or(NOT_SHARED)?;
                let host = at.host.as_mut().ok_or(NOT_THE_HOST)?;
                host.sharing.remove(who)?;
                // (The invitation is another one now.)
                host.posted.write(&host.sharing.invitation().here());
            }
            Do::GoTo(who) => self.go_to(who)?,
        }
        Ok(())
    }

    /// Shares the open project: with others on this computer to begin with.
    fn share_project(&mut self) -> Result<(), String> {
        if self.together.at.is_some() || self.together.joining.is_some() {
            return Err("You work in a shared project already.".into());
        }
        let root = self.doc.root_project()?;
        let file = self.doc.path.clone();
        let told = file.as_ref().map(|p| p.to_string_lossy().into_owned());
        let (sharing, way, seat) = share(&root, &self.together_name(), told, self.agent.wake())?;
        let agents = self.prefs.together.agents;
        sharing.agents(agents);
        let mut posted = find::Posted::new(&self.config_dir, self.shared_title(), file.clone(), agents);
        posted.write(&sharing.invitation().here());
        let mut at = Shared::new(way, seat);
        at.members = vec![Member { id: HOST, name: self.together_name(), agent: false, place: Place::default() }];
        at.host = Some(Host { sharing, posted, file, save_next: None, holds: false });
        self.together.at = Some(Box::new(at));
        self.notify("This project is shared now: others on this computer can join it.");
        Ok(())
    }

    /// What the project is called where it is offered to others.
    fn shared_title(&self) -> String {
        let name = self.doc.suggested_name();
        name.trim_end_matches(&format!(".{}", crate::document::EXTENSION)).to_string()
    }

    /// Reaches for a shared project, on a thread of its own.
    fn reach(&self, to: &Invitation, pass: Option<String>, name: String, agent: bool) -> Reached {
        let (tx, rx) = channel();
        let (to, wake) = (to.clone(), self.agent.wake());
        let work = move || {
            let _ = tx.send(join(&to, pass.as_deref(), &name, agent, wake.clone()));
            wake();
        };
        if let Err(e) = std::thread::Builder::new().name("splice-together-joins".into()).spawn(work) {
            log::warn!("the thread that joins a project: {e}");
        }
        rx
    }

    /// Joins a project in place of the open one, whose unsaved work has been asked about.
    pub(crate) fn start_joining(&mut self, to: Invitation) {
        let (name, agent) = match &self.together.agent {
            Some(a) => (a.name(), true),
            None => (self.together_name(), false),
        };
        let from = self.reach(&to, None, name, agent);
        if !agent {
            // (What was done meanwhile would be gone when it opens.)
            self.doc.editor.edit_block = Some("A shared project is being joined…".into());
            self.notify("Joining the shared project…");
        }
        self.together.joining = Some(Joining { to, from, generation: self.generation });
    }

    fn take_joining(&mut self) {
        let Some(j) = self.together.joining.take() else { return };
        let got = match j.from.try_recv() {
            Err(TryRecvError::Empty) if j.generation == self.generation => {
                self.together.joining = Some(j);
                return;
            }
            got => got.unwrap_or_else(|_| Err("It could not be joined.".into())),
        };
        self.doc.editor.edit_block = None;
        if j.generation != self.generation {
            // (Another project has been opened meanwhile. That line ends here.)
            return;
        }
        let joined = got.and_then(|(way, w)| {
            let p = w.project.clone().open();
            Ok((way, w, p.map_err(|e| format!("The shared project cannot be opened: {}", e.message))?))
        });
        match joined {
            Ok((way, w, project)) => self.come_in(j.to, way, *w, project),
            Err(why) => match &mut self.together.agent {
                Some(a) => a.failed = Some(why),
                None => self.show_error("Could not join the shared project", why),
            },
        }
    }

    fn come_in(&mut self, to: Invitation, way: Way, w: Welcome, project: ValidProject) {
        let mut d = Document::joined(project.clone(), file_of(w.file.as_deref()));
        d.editor.ids = ids_of(&w, &project);
        self.replace_document(d);
        let mut at = Shared::new(way, Seat::new(w.you, project));
        at.to = Some(to);
        let host = w.members.iter().find(|m| m.id == HOST).map(|m| m.name.clone()).unwrap_or_default();
        at.welcomed(w);
        self.together.at = Some(Box::new(at));
        self.notify(format!("You are in a project that {host} shares. Everybody sees what you do, as you do it."));
    }

    /// Ends the sharing, or leaves somebody else's project: what is open stays as a copy.
    fn leave_shared(&mut self) -> Result<(), String> {
        if self.shares() {
            self.end_sharing()?;
            self.notify("The project is not shared any more.");
        } else if let Some(at) = self.together.at.take() {
            at.way.say(Ask::Bye);
            self.keep_a_copy();
            self.notify("You have left the shared project. What is open is a copy of your own: save it to keep it.");
        }
        Ok(())
    }

    /// Whether this window shares its project.
    pub(crate) fn shares(&self) -> bool {
        self.together.at.as_ref().is_some_and(|at| at.is_host())
    }

    /// Shares the project no more. What the others have done until then comes in first: they were
    /// told that it counts. An error while nothing can come in; it goes on being shared then.
    fn end_sharing(&mut self) -> Result<(), String> {
        self.voice_lets_go()?;
        self.doc.root_project()?;
        self.together_send("");
        // (The hub hears of it after everything that was said until now, and ends the way to here.)
        drop(self.together.at.as_deref_mut().and_then(|at| at.host.take()));
        self.hear_out();
        self.together.at = None;
        Ok(())
    }

    /// Takes in what the others have done until the hub says that this was all.
    fn hear_out(&mut self) {
        let mut until = Instant::now() + LAST_WORDS;
        while let Some(at) = self.together.at.as_deref_mut() {
            match at.way.next() {
                Ok(Some(Tell::Held)) | Err(Ended) => return,
                Ok(Some(Tell::Save(who))) => at.host.iter_mut().for_each(|h| h.save_next = Some(who)),
                Ok(Some(tell)) => {
                    self.hear_together(tell);
                    until = Instant::now() + LAST_WORDS;
                }
                Ok(None) if Instant::now() < until => std::thread::sleep(Duration::from_millis(1)),
                Ok(None) => {
                    log::warn!("the shared project did not answer: something others did last may be missing");
                    return;
                }
            }
        }
    }

    /// Whether `then` only asks what is to be opened: the open project stays until that is chosen.
    fn chooses(then: &Then) -> bool {
        match then {
            Then::OpenDialog | Then::NewProject => true,
            Then::Open(p) => crate::interchange::OpenAs::for_path(p) == crate::interchange::OpenAs::Foreign,
            _ => false,
        }
    }

    /// The open project is about to be given up for `then`: if it is shared here, what the others
    /// have done comes in now, and what they do from now on waits, uncounted, until it is known
    /// whether it really goes. (It may not: the other project may not open.)
    pub(crate) fn together_waits(&mut self, then: &Then) {
        if Self::chooses(then) || self.holds_others() || !self.shares() {
            return;
        }
        if let Err(why) = self.voice_lets_go().and_then(|()| self.doc.root_project().map(drop)) {
            log::warn!("what others did last is not in the project that is left: {why}");
            return;
        }
        self.together_send("");
        let Some(at) = self.together.at.as_deref_mut() else { return };
        at.way.say(Ask::Hold(true));
        at.host.iter_mut().for_each(|h| h.holds = true);
        self.hear_out();
    }

    /// Whether the others wait to hear whether the project that is shared here stays.
    pub(crate) fn holds_others(&self) -> bool {
        self.together.at.as_ref().and_then(|at| at.host.as_ref()).is_some_and(|h| h.holds)
    }

    /// The project stays: what the others have done meanwhile counts, and they go on.
    fn together_goes_on(&mut self) {
        let Some(at) = self.together.at.as_deref_mut() else { return };
        let Some(h) = at.host.as_mut().filter(|h| h.holds) else { return };
        h.holds = false;
        let save = h.save_next.take_if(|_| !self.doc.is_saving());
        at.way.say(Ask::Hold(false));
        if let Some(who) = save {
            self.save_for(who);
        }
    }

    fn mark(&mut self) -> Mark {
        (self.doc.editors().map(|e| e.state().clone()).collect(), self.together.came)
    }

    /// It is clear what becomes of all unsaved work that is there now, also the others'.
    pub(crate) fn together_settled(&mut self) {
        self.together.settled = Some(self.mark());
    }

    /// Whether there is unsaved work of which that is not clear: somebody has done something since, or
    /// the project was somebody else's until now, who had it.
    fn unsettled(&mut self) -> bool {
        let now = self.mark();
        let alike = |a: &Mark| a.1 == now.1 && a.0.iter().map(Arc::as_ptr).eq(now.0.iter().map(Arc::as_ptr));
        self.doc.dirty() && !self.together.settled.as_ref().is_some_and(alike)
    }

    /// How often others have changed something that is not saved since the user was to give it up.
    pub(crate) fn others_since_asked(&self) -> u64 {
        if self.doc.dirty() { self.together.came - self.together.asked } else { 0 }
    }

    /// The user goes for something for which the open project is given up: whatever they were asked, and
    /// said, about unsaved work was before.
    pub(crate) fn together_asks(&mut self) {
        // (While there is none, what the files say meanwhile is no work of anybody's.)
        let settled = (!self.doc.dirty()).then(|| self.mark());
        (self.together.asked, self.together.settled) = (self.together.came, settled);
    }

    /// In somebody else's project that is given up for `then`: whether what was done here last did not
    /// get there, also not in a moment more. Then it is left, and what is open is a copy of the user's
    /// own, which they are to be asked about. (Whoever quits finds it again at the next start.)
    pub(crate) fn work_stays_behind(&mut self, then: &Then) -> bool {
        if !self.doc.is_shared() || *then == Then::Quit || Self::chooses(then) {
            return false;
        }
        self.last_words(Duration::from_secs(1));
        if !self.on_its_way() {
            return false;
        }
        self.together_ends();
        self.keep_a_copy();
        self.notify_failure(
            "What you did last had not reached the shared project. You have left it, and what is open is a copy of your own.",
        );
        true
    }

    /// Whether the open project can be given up for `then`. (Whether its unsaved work may go has
    /// been asked, if there was any.) Not if there is more now: it is to be asked again
    /// ([`SpliceApp::ask_again`]), while the others go on.
    pub(crate) fn together_lets_go(&mut self, then: &Then) -> bool {
        if self.work_stays_behind(then) {
            return false;
        }
        self.together_waits(then);
        let asks = self.unsettled();
        if asks {
            self.together_goes_on();
        }
        !asks
    }

    /// Goes on with `then`, for which unsaved work was asked about before something else was
    /// chosen. If there is more by now, it is asked again.
    pub(crate) fn chosen_for(&mut self, then: Then) {
        if self.together_lets_go(&then) {
            self.pending.extend(then.command());
        } else {
            self.ask_again(then);
        }
    }

    /// What is open is the user's own from now on. (An agent's never is: nobody would look for it.)
    fn keep_a_copy(&mut self) {
        if self.doc.is_shared() && self.together.agent.is_none() {
            self.doc.no_longer_shared();
            self.together.settled = None;
        }
    }

    /// Another project takes the place of the open one.
    pub(crate) fn together_ends(&mut self) {
        if let Some(at) = self.together.at.take() {
            at.way.say(Ask::Bye);
        }
    }

    /// Splice closes: what is still on its way goes out first.
    pub(crate) fn together_exit(&mut self) {
        self.together.joining = None;
        self.together_waits(&Then::Quit);
        if self.shares() && self.unsettled() {
            // (Nobody was asked about that: it is kept for the next start.)
            self.discard_on_exit = false;
        }
        if self.shares()
            && let Err(why) = self.end_sharing()
        {
            log::warn!("what others did last is not in the project: {why}");
        }
        self.last_words(LAST_WORDS);
        if self.on_its_way() {
            // (It is offered at the next start.)
            self.keep_a_copy();
        }
        self.together_ends();
    }

    /// Has what was done here reach the project that all work in, if that takes no longer than `most`.
    fn last_words(&mut self, most: Duration) {
        let until = Instant::now() + most;
        let waits = |a: &SpliceApp| a.waits_for_word() && a.together.at.as_ref().is_some_and(|at| !at.is_lost());
        while waits(self) && Instant::now() < until {
            self.together_frame(None, false);
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Whether something done here has not reached the project that all work in, or it is not known.
    pub(crate) fn on_its_way(&self) -> bool {
        let Some(at) = &self.together.at else { return false };
        at.is_lost() || !self.doc.root_project().is_ok_and(|root| at.seat.level(&root))
    }

    /// Whether it will be known whether what was done here stays. (While the open nests do not write
    /// back into the project, nothing of it goes out.)
    pub(crate) fn waits_for_word(&self) -> bool {
        self.on_its_way() && self.doc.root_project().is_ok()
    }

    /// Each frame, also one that is not drawn: what was done here goes out, and what others did
    /// comes in, unless the user has `hands_on` something.
    pub(crate) fn together_frame(&mut self, ctx: Option<&egui::Context>, hands_on: bool) {
        self.take_joining();
        self.join_as_agent();
        if self.together.at.is_none() {
            return;
        }
        // (Nothing can be edited while another project is on its way in, or this one is saved for that.)
        let left = self.close_now || self.doc.editor.edit_block.is_some() || !self.pending.is_empty();
        if !left {
            self.together_goes_on();
        }
        self.release_unasked();
        // (A recording goes into the sequence it was begun in.)
        if !hands_on && !self.voice.recording() {
            self.together_send("");
            let began = Instant::now();
            while let Some(at) = self.together.at.as_deref().filter(|at| !at.is_lost()) {
                // (While the open nests do not write back into the project nothing can be laid onto it.)
                if self.doc.root_project().is_err() {
                    break;
                }
                match at.way.next() {
                    Ok(Some(tell)) => self.hear_together(tell),
                    Ok(None) => break,
                    Err(_) => self.line_lost(),
                }
                if began.elapsed() > A_WHILE {
                    ctx.inspect(|c| c.request_repaint());
                    break;
                }
            }
            self.together_send("");
        }
        self.come_back(ctx, hands_on || self.voice.recording());
        self.tell_others(ctx);
    }

    /// Sends what was done here since it was last sent. `said`: what it was, if somebody knows.
    pub(crate) fn together_send(&mut self, said: &str) {
        let Some(at) = self.together.at.as_deref_mut() else { return };
        // (While the open nests do not write back, it waits.)
        let Ok(root) = self.doc.root_project() else { return };
        if let Some(lost) = &mut at.lost {
            // (Each step is one of its own when the line is back.)
            if lost.seen.as_ref().is_none_or(|p| !ValidProject::ptr_eq(p, &root)) {
                at.seat.note(&self.doc.as_shared(&root), said);
                lost.seen = Some(root);
            }
            return;
        }
        while let Some(ask) = at.seat.send(&root, said) {
            if self.together.agent.is_some()
                && let Ask::Change { change, .. } = &ask
            {
                at.works = news::place_of(change, &root);
            }
            at.way.say(ask);
        }
    }

    /// Where the user is, and where the project's file is, if the others do not know.
    fn tell_others(&mut self, ctx: Option<&egui::Context>) {
        let Some(at) = self.together.at.as_deref_mut().filter(|at| !at.is_lost()) else { return };
        if let Some(h) = &mut at.host
            && h.file != self.doc.path
        {
            h.file.clone_from(&self.doc.path);
            at.way.say(Ask::File(h.file.as_ref().map(|p| p.to_string_lossy().into_owned())));
            h.posted.file.clone_from(&h.file);
            let title = self.shared_title();
            let at = self.together.at.as_deref_mut().and_then(|at| at.host.as_mut());
            if let Some(h) = at {
                h.posted.name = title;
                h.posted.write(&h.sharing.invitation().here());
            }
        }
        let Some(at) = self.together.at.as_deref_mut() else { return };
        let mut now = at.works.clone().unwrap_or_else(|| Place {
            nests: self.doc.nests.iter().map(|f| f.media.to_string()).collect(),
            time: self.doc.editor.time,
            clips: self.selection.iter().take(CLIPS).map(|c| c.to_string()).collect(),
            doing: String::new(),
        });
        // (A call that was given up has ended without a word.)
        let at_it = self.together.agent.as_ref().filter(|_| self.agent.outside.busy());
        now.doing = at_it.map(|a| a.doing.clone()).unwrap_or_default();
        if now == at.place {
            return;
        }
        let left = PLACES.saturating_sub(at.placed.elapsed());
        if left.is_zero() {
            (at.place, at.placed) = (now.clone(), Instant::now());
            at.way.say(Ask::Place(now));
        } else {
            ctx.inspect(|c| c.request_repaint_after(left));
        }
    }

    fn hear_together(&mut self, tell: Tell) {
        let Some(at) = self.together.at.as_deref_mut() else { return };
        let Ok(root) = self.doc.root_project() else { return };
        match tell {
            Tell::Changed { .. } | Tell::Taken { .. } | Tell::Refused { .. } => {
                let was = at.seat.settled().clone();
                match at.seat.take(&tell, &root) {
                    Ok(moved) => {
                        if let Tell::Changed { change, did, .. } = &tell
                            && self.together.agent.is_some()
                        {
                            at.news.add(change, did, &was, at.seat.settled());
                        }
                        if let Tell::Changed { did, .. } | Tell::Taken { did, .. } = &tell {
                            at.note(did);
                        }
                        self.take_in(moved);
                    }
                    Err(Astray) => {
                        at.way.say(Ask::Again);
                    }
                }
            }
            Tell::Welcome(w) => match at.seat.again(&w, &root) {
                Ok(moved) => {
                    if self.together.agent.is_some() {
                        at.missed(&moved, &root);
                    }
                    at.welcomed(*w);
                    self.take_in(moved);
                }
                Err(e) => self.over(format!("What the others have cannot be opened here: {}", e.message)),
            },
            Tell::Members(now) => self.members_are(now),
            Tell::Place(who, place) => {
                if let Some(m) = at.members.iter_mut().find(|m| m.id == who) {
                    m.place = place;
                }
            }
            Tell::Claims(c) => at.claims = c,
            Tell::Claimed(got) => {
                at.claimed = got.as_ref().ok().copied();
                if let Some(tx) = at.claiming.pop_front() {
                    let _ = tx.send(got.map(|_| ()));
                }
            }
            Tell::Save(who) => self.save_for(who),
            Tell::Saved(how) => {
                at.saving.drain(..).for_each(|tx| drop(tx.send(how.clone())));
                if !at.is_host() {
                    match how {
                        Ok(()) => self.notify("The project is saved."),
                        Err(why) => self.notify_failure(format!("The project was not saved: {why}")),
                    }
                }
            }
            Tell::File(file) => self.doc.source_path = file_of(file.as_deref()),
            Tell::Held => {}
            Tell::Over(why) => self.over(why),
            Tell::Removed => {
                if let Some(a) = &mut self.together.agent {
                    a.removed = true;
                }
                self.over("You were asked to leave the project.".into());
            }
        }
    }

    /// Lays into the open sequences what the others did.
    fn take_in(&mut self, moved: Moved) {
        self.together.came += u64::from(!moved.change.is_empty());
        if !moved.change.is_empty()
            && let Err(clash) = self.absorb(&moved.change)
        {
            // (It leads from the open project to that of all: it always goes on it.)
            log::warn!("what others did does not go on the open project: {clash}");
            if let (Some(at), Ok(root)) = (self.together.at.as_deref_mut(), self.doc.root_project()) {
                at.seat.lose(&root);
                at.way.say(Ask::Again);
            }
        }
        if let Some(seat::Lost { why, back }) = moved.lost {
            self.doc.forget_lost(back);
            self.notify_failure(format!("One of your changes was not kept. {why}"));
            if let Some(at) = self.together.at.as_deref_mut() {
                at.refused = Some(why);
            }
        }
    }

    fn absorb(&mut self, change: &Change) -> Result<(), Clash> {
        let was = self.doc.project().clone();
        let left = self.doc.absorb(change)?;
        if let Some(left) = left {
            let p = self.doc.project().clone();
            self.selection = left.selection.into_iter().filter(|id| p.clip(id).is_some()).collect();
            self.doc.editor.selected = self.selection.iter().next().cloned();
            self.sequence_swapped();
            self.notify(format!(
                "Somebody else has removed or replaced the nested sequence “{}”: you are in the one around it.",
                left.name
            ));
            if let Some(at) = self.together.at.as_deref_mut().filter(|_| self.together.agent.is_some()) {
                at.news.left(&left.name);
            }
        }
        let status = self.status.take();
        self.after_change();
        self.status = status;
        self.agent.others_did(self.doc.nests.len());
        self.probe_moved(&was);
        self.probe_new(&was);
        self.keep_unmergeable_work();
        Ok(())
    }

    /// Reads the files of items that others have brought in.
    fn probe_new(&mut self, was: &ValidProject) {
        let p = self.doc.project().clone();
        for m in p.media.iter().filter(|m| was.media_by_id(&m.id).is_none() && !self.probed.contains_key(&m.id)) {
            if let Some(f) = self.resolve_media(m) {
                self.prober.probe(f.path, Some(m.id.clone()));
            }
        }
        self.ask_in_nests(&|m| was.media_by_id(&m.id).is_none());
    }

    fn members_are(&mut self, now: Vec<Member>) {
        let Some(at) = self.together.at.as_deref_mut() else { return };
        let me = at.seat.me;
        let new = |a: &[Member], b: &[Member]| -> Vec<String> {
            let there = |m: &&Member| m.id != me && !b.iter().any(|o| o.id == m.id);
            a.iter().filter(there).map(|m| if m.agent { format!("{} (AI)", m.name) } else { m.name.clone() }).collect()
        };
        let (come, gone) = (new(&now, &at.members), new(&at.members, &now));
        at.members = now;
        for (names, what) in [(come, "is here now"), (gone, "has left")] {
            if !names.is_empty() {
                self.notify(format!("{} {what}.", names.join(", ")));
            }
        }
    }

    /// Somebody else wants the project saved, which is done here.
    fn save_for(&mut self, who: Who) {
        // (What is being written may be from before their last change.)
        if self.doc.is_saving()
            && let Some(h) = self.together.at.as_mut().and_then(|at| at.host.as_mut())
        {
            h.save_next = Some(who);
            return;
        }
        let name = |at: &Shared| at.members.iter().find(|m| m.id == who).map(|m| m.name.clone()).unwrap_or_default();
        let name = self.together.at.as_deref().map(name).unwrap_or_default();
        let saved = if self.doc.path.is_none() {
            self.notify(format!("{name} wants to save the project. It has no file yet: save it once here."));
            Err("It has no file yet. The person who shares it has to save it once.".to_string())
        } else {
            self.run(Command::Save)
        };
        if let Err(why) = saved {
            self.together_saved(Err(why));
        }
    }

    /// A save of the shared project is over: everybody hears how it went.
    pub(crate) fn together_saved(&mut self, how: Result<(), String>) {
        let Some(at) = self.together.at.as_deref_mut() else { return };
        let Some(h) = &mut at.host else { return };
        match (h.save_next.take(), &how) {
            (Some(who), Ok(())) => self.save_for(who),
            _ => _ = at.way.say(Ask::Saved(how)),
        }
    }

    /// Has the project saved where it is kept.
    pub(crate) fn ask_to_save(&mut self) {
        if let Some(at) = &self.together.at {
            at.way.say(Ask::Save);
            self.notify("The project is being saved where it is shared…");
        }
    }

    /// It is over, and why.
    fn over(&mut self, why: String) {
        let Some(at) = self.together.at.take() else { return };
        if let Some(a) = &mut self.together.agent {
            a.over = Some(why.clone());
        }
        if at.is_host() {
            self.notify_failure(why);
        } else {
            self.keep_a_copy();
            self.notify_failure(format!("{why} What is open is a copy of your own: save it to keep it."));
        }
    }

    fn line_lost(&mut self) {
        let Some(at) = self.together.at.as_deref_mut() else { return };
        if at.is_host() {
            return self.over("The project is not shared any more: something went wrong in Splice.".into());
        }
        let now = Instant::now();
        at.lost = Some(Lost { since: now, next: now, trying: None, seen: None });
        // (Whoever waits for a word waits for nothing: it does not come over another line.)
        let waits = at.saving.drain(..).chain(at.claiming.drain(..));
        waits.for_each(|tx| drop(tx.send(Err(NO_WORD.into()))));
        // (Until it is back, nobody else has what is done here.)
        self.keep_a_copy();
        self.notify_failure(
            "The connection to the shared project is lost. Splice is trying to get back in: you can go on working.",
        );
    }

    /// Gets back into the project after the line was lost: when the user's hands are not on it, as
    /// what the others did meanwhile comes in with that.
    fn come_back(&mut self, ctx: Option<&egui::Context>, hands_on: bool) {
        let Some(at) = self.together.at.as_deref_mut() else { return };
        let (Some(lost), Some(to)) = (&mut at.lost, at.to.clone()) else { return };
        ctx.inspect(|c| c.request_repaint_after(Duration::from_millis(250)));
        let Some(rx) = &lost.trying else {
            if lost.since.elapsed() > TRIES {
                return self.over("The connection to the shared project is lost.".into());
            }
            if Instant::now() >= lost.next {
                let me = at.members.iter().find(|m| m.id == at.seat.me);
                let (name, agent) = me.map_or((String::new(), false), |m| (m.name.clone(), m.agent));
                let pass = Some(at.pass.clone());
                let trying = Some(self.reach(&to, pass, name, agent));
                if let Some(lost) = self.together.at.as_deref_mut().and_then(|at| at.lost.as_mut()) {
                    lost.trying = trying;
                }
            }
            return;
        };
        if hands_on {
            return;
        }
        match rx.try_recv() {
            Err(TryRecvError::Empty) => {}
            Ok(Ok((way, w))) => {
                // (Until then it may have been saved as a copy: that is a file of its own from now on.)
                self.doc.shared_again();
                let Ok(root) = self.doc.root_project() else { return self.over(NO_WAY_BACK.into()) };
                match at.seat.again(&w, &root) {
                    Ok(moved) => {
                        (at.way, at.lost) = (way, None);
                        self.doc.source_path = file_of(w.file.as_deref());
                        let ids = ids_of(&w, &root);
                        if self.together.agent.is_some() {
                            at.missed(&moved, &root);
                        }
                        at.welcomed(*w);
                        self.mark_open();
                        self.doc.editors().for_each(|e| e.ids = ids.clone());
                        self.notify("You are back in the shared project.");
                        self.take_in(moved);
                    }
                    Err(e) => self.over(format!("What the others have cannot be opened here: {}", e.message)),
                }
            }
            Ok(Err(_)) | Err(TryRecvError::Disconnected) => (lost.trying, lost.next) = (None, Instant::now() + AGAIN),
        }
    }

    /// Shows the sequence and the moment that somebody is at.
    fn go_to(&mut self, who: Who) -> Result<(), String> {
        let at = self.together.at.as_deref().ok_or(NOT_SHARED)?;
        let m = at.members.iter().find(|m| m.id == who).ok_or("They have left.")?;
        let place = m.place.clone();
        let same = self.doc.nests.iter().zip(&place.nests).take_while(|(f, id)| f.media == **id).count();
        self.exit_to_depth(same)?;
        for id in &place.nests[same..] {
            self.enter_nest(&id.as_str().into())?;
        }
        self.run(Command::Seek(place.time))
    }
}

/// What the ids of things made here begin with: nobody else's do.
fn ids_of(w: &Welcome, p: &ValidProject) -> Ids {
    let mut ids = Ids::counter(&w.ids);
    ids.reserve_project(p);
    ids
}

/// The shared project's file, as this computer has it. (Another kind of system names it otherwise.)
fn file_of(told: Option<&str>) -> Option<PathBuf> {
    told.map(PathBuf::from).filter(|p| p.is_absolute())
}

const NO_WORD: &str = "The connection was lost before there was an answer: look whether it was done (work_together), and call again if not.";
const NOT_SHARED: &str = "This project is not shared.";
const NOT_THE_HOST: &str = "Only who shares the project can do that.";
const NO_WAY_BACK: &str = "The connection to the shared project is lost, and what is open cannot be laid onto it.";

#[cfg(test)]
mod tests {
    #[test]
    fn a_path_of_another_kind_of_system_is_none_here() {
        let both = ["/home/ann/film.splice", r"C:\Films\film.splice"].map(|p| super::file_of(Some(p)).is_some());
        assert_eq!(both, [cfg!(unix), cfg!(windows)]);
        assert_eq!(super::file_of(Some("film.splice")).or(super::file_of(None)), None);
    }
}
