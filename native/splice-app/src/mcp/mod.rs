//! Other programs at work in the editor: the assistant's tools ([`crate::agent::tools`]) over the
//! Model Context Protocol, for programs such as Claude Code and Claude Desktop.
//!
//! * In the open window ([`serve`]): off until the user switches it on. Only this computer can
//!   reach it, and only with the token. Programs that start their servers themselves go through
//!   `splice-app --mcp-window` ([`stdio`]), which finds the window and the token by itself.
//! * Without a window ([`alone`]): `splice-app --mcp`, a project of its own.
//!
//! Every change is one step for Undo. Splice asks nothing before one: the program at the other
//! end does, and is told of each tool whether it changes anything. Pictures only where the user
//! allowed them.

pub mod alone;
pub mod panel;
pub mod protocol;
pub mod serve;
pub mod stdio;

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Instant;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use splice_model::edit::session::Editor;

use crate::agent::deliver;
use crate::agent::http::Wake;
use crate::agent::tools::{self, Did, Kind, Measure, Tool};
use crate::agent::{A_WHILE, Later};
use crate::app::SpliceApp;
use protocol::Server;

/// The port, unless another program has it.
const PORT: u16 = 24873;

/// How long until it is tried again to listen on a port that was taken, and until it is looked at
/// what other windows have written.
const AGAIN: std::time::Duration = std::time::Duration::from_secs(3);

/// How often it is looked how far things are while nothing is drawn.
const UNSEEN: std::time::Duration = std::time::Duration::from_millis(50);

/// The most letters the user is told of a call.
const SAYS: usize = 200;

/// How many steps an `undo` is about.
fn steps(job: &Job) -> u64 {
    job.args["steps"].as_u64().unwrap_or(1)
}

/// A call of a tool, its arguments checked, and where its answer goes.
pub struct Job {
    pub tool: &'static Tool,
    pub args: Value,
    /// What the user is told of it, once it is done.
    pub says: String,
    /// When it was sent.
    pub came: Instant,
    pub answer: Sender<Value>,
    /// Nobody waits for it any more.
    pub gone: Arc<AtomicBool>,
    /// The door it came in by has been shut.
    pub shut: Arc<AtomicBool>,
}

/// How other programs get in: kept in the settings folder in a file only the user can read.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Access {
    pub port: u16,
    pub token: String,
    /// A window is listening.
    #[serde(default)]
    pub open: bool,
}

impl Access {
    fn file(folder: &Path) -> std::path::PathBuf {
        folder.join("mcp.json")
    }

    pub fn load(folder: &Path) -> Option<Access> {
        let text = std::fs::read(Access::file(folder)).ok()?;
        serde_json::from_slice(&text).ok().filter(|a: &Access| a.token.len() >= 32)
    }

    fn save(&self, folder: &Path) -> Result<(), String> {
        let text = serde_json::to_vec(self).map_err(|e| e.to_string())?;
        crate::prefs::write_private(&Access::file(folder), &text)
            .map_err(|e| format!("The token could not be kept in the settings folder: {e}."))
    }

    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}{}", self.port, serve::PATH)
    }
}

/// Letters nobody can guess.
fn new_token() -> Result<String, String> {
    let mut bytes = [0u8; 32];
    let random = crate::agent::http::provider().secure_random;
    random.fill(&mut bytes).map_err(|_| "This computer gives no random numbers for a token.".to_string())?;
    Ok(hex(&bytes))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// What other programs did last with nobody's edit in between: theirs to undo and to redo.
#[derive(Default)]
pub(crate) struct Own {
    /// In each sequence they worked in, the last one last.
    left: Vec<Left>,
    /// One of their calls is under way.
    acting: bool,
}

#[derive(Default)]
struct Left {
    /// The sequence as they left it.
    at: Arc<()>,
    steps: u64,
    undone: u64,
}

/// In how many sequences it is known what is theirs: more than can be open in one another.
const SEQUENCES: usize = 32;

impl Own {
    pub(crate) fn acting(&self) -> bool {
        self.acting
    }

    /// They took a sequence from `before` to `now`, which may have made a new step.
    pub(crate) fn did(&mut self, before: &Arc<()>, now: &Arc<()>, step: bool) {
        let was = self.take(before);
        self.leave(Left { at: now.clone(), steps: was.steps + u64::from(step), undone: 0 });
    }

    /// Whether all that was done in a sequence since it was opened is theirs. (Of steps that can
    /// no longer be undone nobody knows.)
    pub(crate) fn made_all(&self, sequence: &Editor) -> bool {
        let steps = sequence.undo_depth();
        let theirs = || self.at(sequence.state()).is_some_and(|l| l.steps >= steps as u64);
        !sequence.has_forgotten() && (steps == 0 || theirs())
    }

    fn at(&self, state: &Arc<()>) -> Option<&Left> {
        self.left.iter().find(|l| Arc::ptr_eq(&l.at, state))
    }

    fn take(&mut self, state: &Arc<()>) -> Left {
        let at = self.left.iter().position(|l| Arc::ptr_eq(&l.at, state));
        at.map(|i| self.left.remove(i)).unwrap_or_default()
    }

    fn leave(&mut self, l: Left) {
        self.left.push(l);
        if self.left.len() > SEQUENCES {
            self.left.remove(0);
        }
    }
}

/// What other programs want of the open project.
pub struct Outside {
    ask: Sender<Job>,
    asked: Receiver<Job>,
    /// The call whose answer takes a while.
    now: Option<(Job, Later)>,
    listening: Option<serve::Listening>,
    pub access: Option<Access>,
    /// Why nobody can get in, though they should.
    pub trouble: Option<String>,
    /// The switch as it is in the preferences file, as far as this window knows.
    pub(crate) switch: bool,
    /// When it was last tried.
    tried: Option<Instant>,
    /// There is no window ([`alone`]): whether pictures may be shown.
    pub alone: Option<bool>,
    pub(crate) own: Own,
    /// A tool runs that another program has called.
    calls: bool,
    /// The project and the sequence that were open at the last call.
    open: Option<(u64, crate::drops::Sequence)>,
}

impl Default for Outside {
    fn default() -> Self {
        let (ask, asked) = channel();
        Outside {
            ask,
            asked,
            now: None,
            listening: None,
            access: None,
            trouble: None,
            tried: None,
            switch: false,
            alone: None,
            calls: false,
            own: Own::default(),
            open: None,
        }
    }
}

impl Outside {
    /// A server that asks this application.
    pub fn server(&self, wake: Wake) -> Server {
        let ask = self.ask.clone();
        let send = move |job: Job| {
            // (A job that cannot be sent is dropped with its sender: the caller hears of it.)
            let _ = ask.send(job);
            wake();
        };
        Server { send: Box::new(send), alone: self.alone.is_some(), joined: None, shut: Arc::default() }
    }

    /// The next call that somebody wants done.
    pub(crate) fn next(&self) -> Option<Job> {
        self.asked.try_recv().ok()
    }

    /// Something is under way: what the interface does by itself goes on for it.
    pub(crate) fn busy(&self) -> bool {
        self.now.is_some()
    }

    pub(crate) fn measuring(&self, what: Measure) -> bool {
        matches!(self.now, Some((_, Later::Measuring(w))) if w == what)
    }

    /// Whether what is done just now is done for another program.
    pub(crate) fn acts(&self) -> bool {
        self.own.acting
    }

    pub fn is_open(&self) -> bool {
        self.listening.is_some()
    }
}

impl SpliceApp {
    /// Lets other programs in or keeps them out, as the user has it.
    fn attend_outside(&mut self) {
        let o = &mut self.agent.outside;
        if o.alone.is_some() {
            return;
        }
        if self.prefs.assistant.outside != o.switch {
            // (For the other windows, too.)
            self.save_prefs();
        }
        let o = &mut self.agent.outside;
        if !self.prefs.assistant.outside {
            (o.trouble, o.tried) = (None, None);
            self.shut_outside();
            return;
        }
        if o.tried.is_some_and(|t| t.elapsed() <= AGAIN) {
            return;
        }
        let listens = o.listening.is_some();
        // (Switched off in another window, it is off in all.)
        if !crate::prefs::Prefs::load(&self.config_dir).assistant.outside {
            (o.switch, self.prefs.assistant.outside) = (false, false);
            self.shut_outside();
        } else if listens {
            o.tried = Some(Instant::now());
            self.look_at_access();
        // (Again and again: the window that has the port may have closed.)
        } else if let Err(e) = self.open_outside(false) {
            self.agent.outside.trouble = Some(e);
        }
    }

    /// Another window writes the same file: a new token made there is this one's as well, and
    /// when that one has closed, `--mcp-window` finds this one.
    fn look_at_access(&mut self) {
        let Some(mine) = self.agent.outside.access.clone() else { return };
        let Some(kept) = Access::load(&self.config_dir).filter(|k| *k != mine) else { return };
        if kept.token != mine.token {
            let server = Arc::new(self.agent.outside.server(self.agent.wake()));
            // (Which lets the port go first.)
            self.agent.outside.listening = None;
            match serve::listen(mine.port, &kept.token, server) {
                Ok(l) => {
                    self.agent.outside.listening = Some(l);
                    self.agent.outside.access = Some(Access { token: kept.token, ..mine });
                }
                Err(e) => self.agent.outside.trouble = Some(format!("Splice cannot listen any more: {e}.")),
            }
        } else if !kept.open
            && let Err(e) = mine.save(&self.config_dir)
        {
            log::warn!("{e}");
        }
    }

    /// Listens, on any free port and with a new token if `elsewhere`: whoever has the port may
    /// have been sent the old one.
    pub fn open_outside(&mut self, elsewhere: bool) -> Result<(), String> {
        self.shut_outside();
        self.agent.outside.tried = Some(Instant::now());
        let kept = Access::load(&self.config_dir);
        let mut access = match kept {
            Some(a) if !elsewhere => a,
            _ => Access { port: PORT, token: new_token()?, open: false },
        };
        let server = Arc::new(self.agent.outside.server(self.agent.wake()));
        let port = if elsewhere { 0 } else { access.port };
        let listening = serve::listen(port, &access.token, server).map_err(|e| match e.kind() {
            std::io::ErrorKind::AddrInUse => {
                format!("Port {port} is taken, perhaps by another Splice window: that one has the other programs.")
            }
            _ => format!("Splice cannot listen on port {port}: {e}."),
        })?;
        (access.port, access.open) = (listening.port, true);
        access.save(&self.config_dir)?;
        let o = &mut self.agent.outside;
        (o.listening, o.access, o.trouble) = (Some(listening), Some(access), None);
        Ok(())
    }

    /// Stops listening.
    pub(crate) fn shut_outside(&mut self) {
        let o = &mut self.agent.outside;
        if o.listening.take().is_none() {
            return;
        }
        // (Unless the file speaks of another window by now.)
        if let Some(a) = o.access.take().filter(|a| Access::load(&self.config_dir).as_ref() == Some(a))
            && let Err(e) = (Access { open: false, ..a }).save(&self.config_dir)
        {
            log::warn!("{e}");
        }
    }

    /// Another token: programs that have the old one are kept out.
    pub fn renew_outside(&mut self) -> Result<(), String> {
        let Some(mut a) = self.agent.outside.access.clone() else { return Ok(()) };
        a.token = new_token()?;
        // (First: if it cannot be kept, the old one stays, and the user is told.)
        a.save(&self.config_dir)?;
        self.shut_outside();
        self.open_outside(false)
    }

    /// Does what other programs ask for, one call after another. `hands_off` as for the
    /// assistant: nothing while the user is in the middle of a drag.
    pub fn take_outside(&mut self, hands_off: bool) {
        self.attend_outside();
        if hands_off || (self.leaving() && self.agent.outside.alone.is_none()) {
            return;
        }
        if self.together.agent.is_some() {
            // (What the files say that others brought in is no part of what a call does.)
            self.together_send("");
        }
        let began = Instant::now();
        while began.elapsed() < A_WHILE {
            if let Some((job, later)) = self.agent.outside.now.take() {
                if job.gone.load(Ordering::Acquire) {
                    match later {
                        Later::Measuring(what) => self.stop_measuring(what),
                        Later::Seen(_)
                        | Later::Exporting(_)
                        | Later::Once(..)
                        | Later::Converting(_)
                        | Later::Shared(_) => {
                            if let Later::Converting(asked) = &later
                                && self.stop_converting(asked)
                            {
                                self.agent.finishing = Some(None);
                            }
                            self.agent.outside.own.acting = false;
                            continue;
                        }
                        Later::Importing => {}
                    }
                } else if matches!(later, Later::Measuring(_)) && self.hands_full().is_some() {
                    // (What it found would go into a project that may be left.)
                    self.agent.outside.now = Some((job, later));
                    return;
                }
                match self.come(later) {
                    Ok(got) => {
                        let got = self.unread_together(&job).map_or(got, Err);
                        self.outside_did(job, got);
                    }
                    Err(later) => {
                        self.agent.outside.now = Some((job, later));
                        return;
                    }
                }
                continue;
            }
            let Some(job) = self.next_job() else { return };
            if !job.gone.load(Ordering::Acquire) {
                self.do_outside(job);
            }
        }
        self.agent.wake()();
    }

    /// Why a call is not done now, if so.
    fn not_now(&mut self, job: &Job) -> Option<String> {
        if job.shut.load(Ordering::Acquire) {
            return Some("The user no longer lets other programs in, or made a new token.".into());
        }
        let kind = job.tool.kind;
        if let Some(e) = self.not_now_together(job) {
            return Some(e);
        }
        let here = (self.generation, self.open_sequence());
        if matches!(kind, Kind::Look | Kind::Picture) || self.agent.outside.alone.is_some() {
            self.agent.outside.open = Some(here);
            return None;
        }
        if self.agent.busy() || (self.agent.arriving && kind == Kind::Files) {
            let e =
                "The user is working with the assistant in Splice's own panel just now. Try again when that is done.";
            return Some(e.into());
        }
        if self.hands_full().is_some() {
            let e = "The user is in the middle of something in Splice: a dialog is open, or a voice-over is being recorded. Try again when that is done.";
            return Some(e.into());
        }
        // (A file saved or brought in is as much for that project as a cut is.)
        if self.agent.outside.open.replace(here.clone()).is_some_and(|b| b != here) {
            let e = "Another project or sequence is open than at your last call, so nothing was done. Look at this one first (get_project, list_clips): what you read before may not be in it.";
            return Some(e.into());
        }
        if job.tool.name == "undo" {
            let own = self.agent.outside.own.at(self.doc.editor.state());
            let all = own.map_or(0, |o| if job.args["what"] == "redo" { o.undone } else { o.steps });
            if steps(job) > all {
                let whose = "the user, or the assistant in Splice, made";
                return Some(match all {
                    0 => format!("The last step is not yours: {whose} it. The user can undo it in Splice."),
                    _ => format!("Of these steps only the last {all} are yours: {whose} the others."),
                });
            }
        }
        None
    }

    fn do_outside(&mut self, mut job: Job) {
        let kind = job.tool.kind;
        // (A click of the user's that waits to become an edit is a step of theirs.)
        self.raw_settle();
        // (Of the project as it still is: what a call deletes has no name afterwards.)
        job.says = tools::one_line(&(job.tool.says)(self.doc.project(), &job.args)).chars().take(SAYS).collect();
        if let Some(e) = self.not_now(&job) {
            return self.outside_did(job, Err(e));
        }
        let may_see = self.agent.outside.alone.unwrap_or(self.prefs.assistant.outside_pictures);
        if kind == Kind::Picture && !may_see {
            let how = if self.agent.outside.alone.is_some() {
                "Splice was started without --mcp-pictures."
            } else {
                "They can allow it in Splice: Assistant, the model's name, Other programs."
            };
            let e = format!("The user has not allowed pictures to be shown. {how} Work with measure_picture.");
            return self.outside_did(job, Err(e));
        }
        if tools::users_own(self, job.tool, &job.args) {
            let e = "Nothing was done: only the user changes the shortcuts, the default transition, ripple mode, snapping, linked selection, the razor and how the panels are laid out, and has work kept less often. They do that in Splice: the timeline's buttons, the transitions' window, Preferences, the Window menu.";
            return self.outside_did(job, Err(e.into()));
        }
        if job.tool.name == "render_queue" && deliver::about_kept(self, &job.args) {
            let e = "Nothing was done: only the user starts or takes off an export that was left from last time. They do that in Splice, in the Render queue panel. An export of yours can be named by its number.";
            return self.outside_did(job, Err(e.into()));
        }
        let changes = matches!(kind, Kind::Change | Kind::Files);
        // (To step out of a nest writes it back, which is an edit of the sequence around it.)
        let edits = changes || job.tool.name == "open_sequence";
        if edits {
            // (Each call is a step of its own.)
            self.doc.end_joined();
        }
        self.agent.outside.own.acting = edits;
        let before = self.doc.editor.state().clone();
        let had = (self.prefs.clone(), self.keymap_text.clone());
        self.agent.outside.calls = true;
        let did = self.as_assistant(|app| tools::run(app, job.tool, &job.args));
        self.agent.outside.calls = false;
        if !changes && had != (self.prefs.clone(), self.keymap_text.clone()) {
            // (Also where something else of the call was refused.)
            self.notify(format!("Another program: {}", job.says));
        }
        if job.tool.name == "undo" && did.is_ok() {
            let state = self.doc.editor.state().clone();
            let (mut own, n) = (self.agent.outside.own.take(&before), steps(&job));
            let (from, to) = if job.args["what"] == "redo" {
                (&mut own.undone, &mut own.steps)
            } else {
                (&mut own.steps, &mut own.undone)
            };
            (*from, *to) = (from.saturating_sub(n), *to + n);
            own.at = state;
            self.agent.outside.own.leave(own);
            self.agent.theirs = true;
        }
        if let Some(e) = self.unread_together(&job) {
            if let Ok(Did::Measuring(what)) = did {
                self.stop_measuring(what);
            }
            return self.outside_did(job, Err(e));
        }
        match did {
            Ok(Did::Said(text)) => self.outside_did(job, Ok(crate::agent::eyes::Seen { text, picture: None })),
            Ok(Did::Soon(rx)) => self.agent.outside.now = Some((job, Later::Seen(rx))),
            Ok(Did::Importing) => self.agent.outside.now = Some((job, Later::Importing)),
            Ok(Did::Measuring(what)) => self.agent.outside.now = Some((job, Later::Measuring(what))),
            Ok(Did::Exporting(until)) => self.agent.outside.now = Some((job, Later::Exporting(until))),
            Ok(Did::Once(rx, then)) => self.agent.outside.now = Some((job, Later::Once(rx, then))),
            Ok(Did::Converting(asked)) => self.agent.outside.now = Some((job, Later::Converting(asked))),
            Err(e) => self.outside_did(job, Err(e)),
        }
    }

    /// Whether the tool that runs was called by another program: nobody is asked about it here.
    pub(crate) fn outside(&self) -> bool {
        self.agent.outside.calls
    }

    fn outside_did(&mut self, job: Job, got: Result<crate::agent::eyes::Seen, String>) {
        // (Where others work too, a change counts once it is in the project that all have.)
        self.together_send(&job.says);
        if self.waits_for_word() {
            self.agent.outside.now = Some((job, Later::Shared(got)));
            return;
        }
        let got = self.told_together(got);
        if got.is_ok() && ["open_project", "open_sequence"].contains(&job.tool.name) {
            // (Its own doing: no news to it.)
            self.agent.outside.open = Some((self.generation, self.open_sequence()));
        }
        self.agent.outside.own.acting = false;
        if matches!(job.tool.kind, Kind::Change | Kind::Files) {
            self.doc.end_joined();
            if got.is_ok() && self.agent.outside.alone.is_some() {
                // (The client may end this program at any time.)
                self.start_autosave();
            } else if got.is_ok() {
                self.notify(format!("Another program: {}", job.says));
            }
        }
        let _ = job.answer.send(protocol::answer(got.map_err(|e| tools::without_folders(&e))));
    }

    /// What goes on also when no frame is drawn, as while the window is hidden or minimised:
    /// other programs work in it all the same, exports go on, and the work is kept.
    pub fn unseen_frame(&mut self, ctx: &egui::Context, hands_off: bool) {
        let on = self.prefs.assistant.outside && self.agent.outside.alone.is_none();
        if on {
            ctx.request_repaint_after(AGAIN);
        }
        let shared = self.together.busy();
        if on || shared || self.agent.outside.listening.is_some() || self.queue.unfinished() > 0 {
            self.together_frame(Some(ctx), hands_off);
            self.take_probes(None);
            self.take_background();
            self.take_writes();
            self.take_export();
            self.take_outside(hands_off);
            if self.holds_others() {
                // (They wait to hear whether another project really opens here, also where it is the
                // assistant that opens it.)
                self.take_interchange();
                self.take_assistant(None, hands_off);
                self.run_pending();
            }
            // (An export waits for the noise of its clips to be measured.)
            self.denoise_housekeeping(ctx);
            let waited_for = self.agent.outside.busy() || self.writer.pending > 0 || self.queue.unfinished() > 0;
            // (No worker wakes a window that is not drawn when it is done.)
            if waited_for || self.holds_others() {
                ctx.request_repaint_after(UNSEEN);
            }
        }
        // (A frame that is drawn does it itself. Not every system says whether this one will be:
        // Wayland never does.)
        self.close_heard = ctx.input(|i| i.viewport().visible()) != Some(true);
        if self.close_heard {
            let closing = ctx.input(|i| i.viewport().close_requested());
            self.keep_work(ctx, true);
            if closing && !self.allow_close && (self.dialog.is_some() || !self.typing.after.is_empty()) {
                // There is a question to answer first.
                ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            }
        }
    }
}
