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

use crate::agent::http::Wake;
use crate::agent::tools::{self, Did, Kind, Measure, Tool};
use crate::agent::{A_WHILE, Later};
use crate::app::SpliceApp;
use protocol::Server;

/// The port, unless another program has it.
const PORT: u16 = 24873;

/// How long until it is tried again to listen on a port that was taken.
const AGAIN: std::time::Duration = std::time::Duration::from_secs(5);

/// A call of a tool, its arguments checked, and where its answer goes.
pub struct Job {
    pub tool: &'static Tool,
    pub args: Value,
    /// What the user is told of it, once it is done.
    pub says: String,
    pub answer: Sender<Value>,
    /// Nobody waits for it any more.
    pub gone: Arc<AtomicBool>,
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
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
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
    /// When it was last tried.
    tried: Option<Instant>,
    /// There is no window ([`alone`]): whether pictures may be shown.
    pub alone: Option<bool>,
}

impl Default for Outside {
    fn default() -> Self {
        let (ask, asked) = channel();
        Outside { ask, asked, now: None, listening: None, access: None, trouble: None, tried: None, alone: None }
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
        Server { send: Box::new(send), alone: self.alone.is_some() }
    }

    /// Something is under way: what the interface does by itself goes on for it.
    pub(crate) fn busy(&self) -> bool {
        self.now.is_some()
    }

    pub(crate) fn importing(&self) -> bool {
        matches!(self.now, Some((_, Later::Importing(_))))
    }

    pub(crate) fn measuring(&self, what: Measure) -> bool {
        matches!(self.now, Some((_, Later::Measuring(w, _))) if w == what)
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
        if !self.prefs.assistant.outside {
            (o.trouble, o.tried) = (None, None);
            self.shut_outside();
        } else if o.listening.is_none()
            // (Again and again: the window that has the port may have closed.)
            && o.tried.is_none_or(|t| t.elapsed() > AGAIN)
            && let Err(e) = self.open_outside(false)
        {
            self.agent.outside.trouble = Some(e);
        }
    }

    /// Listens, on any free port if `elsewhere`.
    pub(crate) fn open_outside(&mut self, elsewhere: bool) -> Result<(), String> {
        self.shut_outside();
        self.agent.outside.tried = Some(Instant::now());
        let kept = Access::load(&self.config_dir);
        let mut access = match kept {
            Some(a) => a,
            None => Access { port: PORT, token: new_token()?, open: false },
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
        if let Some(mut a) = o.access.take() {
            a.open = false;
            if let Err(e) = a.save(&self.config_dir) {
                log::warn!("{e}");
            }
        }
    }

    /// Another token: programs that have the old one are kept out.
    pub fn renew_outside(&mut self) -> Result<(), String> {
        let Some(mut a) = self.agent.outside.access.clone() else { return Ok(()) };
        a.token = new_token()?;
        // (Which writes down the old one.)
        self.shut_outside();
        a.save(&self.config_dir)?;
        self.open_outside(false)
    }

    /// Does what other programs ask for, one call after another. `hands_off` as for the
    /// assistant: nothing while the user is in the middle of a drag.
    pub fn take_outside(&mut self, hands_off: bool) {
        self.attend_outside();
        if hands_off {
            return;
        }
        let began = Instant::now();
        while began.elapsed() < A_WHILE {
            if let Some((job, later)) = self.agent.outside.now.take() {
                if job.gone.load(Ordering::Acquire) {
                    match later {
                        Later::Measuring(what, _) => self.stop_measuring(what),
                        Later::Seen(_) | Later::Exporting(_) => continue,
                        Later::Importing(_) => {}
                    }
                }
                match self.come(later) {
                    Ok(got) => self.outside_did(&job, got),
                    Err(later) => {
                        self.agent.outside.now = Some((job, later));
                        return;
                    }
                }
                continue;
            }
            let Ok(job) = self.agent.outside.asked.try_recv() else { return };
            if !job.gone.load(Ordering::Acquire) {
                self.do_outside(job);
            }
        }
        self.agent.wake()();
    }

    fn do_outside(&mut self, mut job: Job) {
        let kind = job.tool.kind;
        if !matches!(kind, Kind::Look | Kind::Picture) && self.agent.busy() {
            let e =
                "The user is working with the assistant in Splice's own panel just now. Try again when that is done.";
            return self.outside_did(&job, Err(e.into()));
        }
        let may_see = self.agent.outside.alone.unwrap_or(self.prefs.assistant.outside_pictures);
        if kind == Kind::Picture && !may_see {
            let how = if self.agent.outside.alone.is_some() {
                "Splice was started without --mcp-pictures."
            } else {
                "They can allow it in Splice: Assistant, the model's name, Other programs."
            };
            let e = format!("The user has not allowed pictures to be shown. {how} Work with measure_picture.");
            return self.outside_did(&job, Err(e));
        }
        let changes = matches!(kind, Kind::Change | Kind::Files);
        if changes {
            // (Each call is a step of its own.)
            self.doc.editor.end_joined();
        }
        // (Of the project as it still is: what a call deletes has no name afterwards.)
        job.says = (job.tool.says)(self.doc.project(), &job.args);
        match tools::run(self, job.tool, &job.args) {
            Ok(Did::Said(text)) => self.outside_did(&job, Ok(crate::agent::eyes::Seen { text, picture: None })),
            Ok(Did::Soon(rx)) => self.agent.outside.now = Some((job, Later::Seen(rx))),
            Ok(Did::Importing(before)) => self.agent.outside.now = Some((job, Later::Importing(before))),
            Ok(Did::Measuring(what, before)) => self.agent.outside.now = Some((job, Later::Measuring(what, before))),
            Ok(Did::Exporting(until)) => self.agent.outside.now = Some((job, Later::Exporting(until))),
            Err(e) => self.outside_did(&job, Err(e)),
        }
    }

    fn outside_did(&mut self, job: &Job, got: Result<crate::agent::eyes::Seen, String>) {
        if matches!(job.tool.kind, Kind::Change | Kind::Files) {
            self.doc.editor.end_joined();
            if got.is_ok() && self.agent.outside.alone.is_none() {
                self.notify(format!("Another program: {}", job.says));
            }
        }
        let _ = job.answer.send(protocol::answer(got));
    }

    /// What goes on when no frame is drawn, as while the window is hidden or minimised: other
    /// programs work in it all the same.
    pub fn unseen_frame(&mut self, hands_off: bool) {
        if self.agent.outside.listening.is_none() {
            return;
        }
        self.take_probes(None);
        self.take_background();
        self.take_writes();
        self.take_export();
        self.take_outside(hands_off);
        let writing = self.writer.pending > 0 || self.queue.unfinished() > 0;
        if self.agent.outside.busy() || writing {
            self.agent.wake()();
        }
    }
}
