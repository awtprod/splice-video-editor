//! Windows and AI agents that work in one shared project, and the line between them.

use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use splice_app::app::{SpliceApp, Startup};
use splice_app::commands::Command;
use splice_app::keymap::Action;
use splice_app::mcp::alone;
use splice_app::together::tools::{AsAgent, Want};
use splice_app::together::{Do, find};
use splice_model::{Time, ValidProject};

use super::pipe::Client;
use super::stand::with_clips;

/// (On a busy computer everything takes its time.)
pub const SOON: Duration = Duration::from_secs(60);

/// Lets every window work until `done`.
#[track_caller]
pub fn until(apps: &mut [&mut SpliceApp], what: &str, mut done: impl FnMut(&mut [&mut SpliceApp]) -> bool) {
    let late = Instant::now() + SOON;
    while !done(apps) {
        let said: Vec<_> = apps.iter().map(|a| a.status.as_ref().map(|s| s.text.clone())).collect();
        assert!(Instant::now() < late, "{what} did not happen: {said:?}");
        for app in apps.iter_mut() {
            app.unseen_frame(&egui::Context::default(), false);
            app.run_pending();
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// A window that is minimised, as the system runs it: it is not drawn, and does what goes on unseen only
/// when it has asked to be called again.
pub struct Minimised {
    ctx: egui::Context,
    due: Arc<Mutex<Option<Instant>>>,
}

impl Minimised {
    pub fn new() -> Minimised {
        let (ctx, due) = (egui::Context::default(), Arc::new(Mutex::new(None)));
        splice_app::theme::apply(&ctx);
        let next: Arc<Mutex<Option<Instant>>> = due.clone();
        ctx.set_request_repaint_callback(move |asked| {
            let at = Instant::now() + asked.delay.min(SOON * 10);
            let mut next = next.lock().unwrap();
            *next = Some(next.map_or(at, |n| n.min(at)));
        });
        Minimised { ctx, due }
    }

    /// It is drawn once more, and then not.
    pub fn hide(&mut self, app: &mut SpliceApp) {
        let size = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, 800.0));
        for _ in 0..3 {
            let input = egui::RawInput { screen_rect: Some(size), ..self.input(false) };
            let mut out = self.ctx.run_ui(input, |ui| {
                app.logic(&ui.ctx().clone());
                app.frame(ui);
            });
            out.textures_delta.clear();
        }
    }

    fn input(&mut self, minimised: bool) -> egui::RawInput {
        let mut input = egui::RawInput::default();
        input.viewports.entry(egui::ViewportId::ROOT).or_default().minimized = Some(minimised);
        input
    }

    /// Calls it if it is time to.
    pub fn turn(&mut self, app: &mut SpliceApp) {
        if self.due.lock().unwrap().take_if(|at| *at <= Instant::now()).is_some() {
            let input = self.input(true);
            let _ = self.ctx.run_logic(&input, |ctx| app.logic(ctx));
        }
    }
}

/// A timeline that is no good, which is known only once much of it has been read.
pub fn broken_timeline(dir: &Path) -> PathBuf {
    let path = dir.join("cut.fcpxml");
    let much = "<format id=\"r1\" name=\"a\"/>".repeat(400_000);
    std::fs::write(&path, format!("<fcpxml><resources>{much}")).unwrap();
    path
}

/// The whole project as `app` has it.
pub fn root(app: &SpliceApp) -> ValidProject {
    app.doc.root_project().expect("it writes back")
}

/// Until all have the same project, with nothing under way.
#[track_caller]
pub fn same(apps: &mut [&mut SpliceApp]) {
    let mut still = 0;
    until(apps, "all having the same", |apps| {
        let first = root(apps[0]);
        let level = apps.iter().all(|a| splice_model::edit::same_project(&first, &root(a)));
        still = if level { still + 1 } else { 0 };
        still > 20
    });
}

pub fn together(app: &mut SpliceApp, what: Do) {
    app.run(Command::Together(what)).expect("it is done");
}

/// Another window that has joined the project `host` shares.
pub fn joined(dir: &Path, host: &mut SpliceApp) -> SpliceApp {
    let mut app = super::app(dir);
    app.prefs.together.name = "Guest".into();
    let all = find::here(&app.config_dir);
    assert_eq!(all.len(), 1, "{all:?}");
    together(&mut app, Do::Join(Box::new(all[0].invitation.clone())));
    until(&mut [host, &mut app], "joining", |apps| apps[1].together.at.is_some());
    app
}

pub fn sharing(dir: &Path) -> SpliceApp {
    let mut app = with_clips(dir);
    app.prefs.together.name = "Host".into();
    together(&mut app, Do::Share);
    app
}

pub fn start(app: &SpliceApp, clip: &str) -> f64 {
    app.doc.project().clip(clip).unwrap_or_else(|| panic!("no clip {clip}")).start.as_secs_f64()
}

pub fn said(app: &SpliceApp) -> String {
    app.status.as_ref().map(|s| s.text.clone()).unwrap_or_default()
}

pub fn split(app: &mut SpliceApp, at: f64) {
    app.doc.editor.time = app.doc.project().frame_rate.snap(Time::from_secs_f64(at).unwrap());
    app.selection.clear();
    app.run(Command::Action(Action::AddEditAll)).expect("split");
}

/// Passes on what goes between a guest and a host, until it is cut.
#[derive(Clone)]
pub struct Wire {
    pub port: u16,
    /// Nothing the host says is passed on for now.
    pub deaf: Arc<AtomicBool>,
    ends: Arc<Mutex<Vec<TcpStream>>>,
}

impl Wire {
    pub fn to(port: u16) -> Wire {
        let door = TcpListener::bind("127.0.0.1:0").unwrap();
        let wire = Wire { port: door.local_addr().unwrap().port(), ends: Arc::default(), deaf: Arc::default() };
        let (ends, deaf) = (wire.ends.clone(), wire.deaf.clone());
        std::thread::spawn(move || {
            for one in door.incoming().flatten() {
                let Ok(other) = TcpStream::connect(("127.0.0.1", port)) else { continue };
                let ways = [(one.try_clone().unwrap(), other.try_clone().unwrap(), None), (other, one, Some(&deaf))];
                for (mut from, mut to, deaf) in ways {
                    let deaf = deaf.cloned();
                    ends.lock().unwrap().push(from.try_clone().unwrap());
                    std::thread::spawn(move || {
                        let mut some = [0; 4096];
                        while let Ok(n @ 1..) = from.read(&mut some) {
                            while deaf.as_ref().is_some_and(|d| d.load(Ordering::Acquire)) {
                                std::thread::sleep(Duration::from_millis(2));
                            }
                            if to.write_all(&some[..n]).is_err() {
                                break;
                            }
                        }
                        let _ = to.shutdown(Shutdown::Both);
                    });
                }
            }
        });
        wire
    }

    pub fn cut(&self) {
        self.ends.lock().unwrap().drain(..).for_each(|s| drop(s.shutdown(Shutdown::Both)));
    }
}

/// An AI agent that has joined what is shared with these settings.
pub fn agent(config: &Path, name: &str) -> (Client, std::thread::JoinHandle<Result<(), String>>) {
    agent_in(config, name, Want::Here)
}

/// The same over a line that can be cut.
pub fn agent_by_wire(host: &SpliceApp, name: &str) -> (Client, std::thread::JoinHandle<Result<(), String>>, Wire) {
    let mut to = find::here(&host.config_dir)[0].invitation.clone();
    let wire = Wire::to(to.port);
    to.port = wire.port;
    let (c, t) = agent_in(&host.config_dir, name, Want::By(Box::new(to)));
    (c, t, wire)
}

fn agent_in(config: &Path, name: &str, want: Want) -> (Client, std::thread::JoinHandle<Result<(), String>>) {
    let (c, input, output) = Client::new();
    let config = config.to_path_buf();
    let who = AsAgent::new(want, Some(name.into()));
    let work = move || {
        let startup = Startup { config_dir: Some(config), ..Startup::default() };
        alone::join(startup, None, false, who, input, output)
    };
    (c, std::thread::spawn(work))
}

/// Has the windows run while agents work.
pub fn meanwhile<T: Send + 'static>(apps: &mut [&mut SpliceApp], work: impl FnOnce() -> T + Send + 'static) -> T {
    let t = std::thread::spawn(work);
    until(apps, "the agents' work", |_| t.is_finished());
    t.join().unwrap_or_else(|e| std::panic::resume_unwind(e))
}

/// What a tool answered, and what others did since.
pub fn parts(got: Result<Value, String>) -> (Value, String) {
    match got.expect("it is done") {
        Value::String(s) => match s.split_once("\n\nSince your last call") {
            Some((a, b)) => (serde_json::from_str(a).unwrap_or(json!(a)), b.into()),
            None => (json!(s), String::new()),
        },
        v => (v, String::new()),
    }
}

/// Another window that is in the project `host` shares over a line that can be cut.
pub fn joined_by_wire(dir: &Path, host: &mut SpliceApp) -> (SpliceApp, Wire) {
    let mut to = find::here(&host.config_dir)[0].invitation.clone();
    let wire = Wire::to(to.port);
    to.port = wire.port;
    let mut guest = super::app(dir);
    guest.prefs.together.name = "Guest".into();
    together(&mut guest, Do::Join(Box::new(to)));
    until(&mut [host, &mut guest], "joining", |a| a[1].together.at.is_some());
    (guest, wire)
}

/// Whether the line to what `app` has joined is lost.
pub fn lost(app: &SpliceApp) -> bool {
    app.together.at.as_ref().is_some_and(|at| at.is_lost())
}

/// How much was done in the shared project, as `app` knows of it.
pub fn count(app: &SpliceApp) -> usize {
    app.together.at.as_ref().map_or(0, |at| at.did.len())
}

/// Somebody does something that counts, and knows it, before the others have taken it in.
pub fn unheard(guest: &mut SpliceApp, work: impl FnOnce(&mut SpliceApp)) {
    let before = count(guest);
    work(guest);
    until(&mut [guest], "the word that it counts", |a| count(a[0]) > before);
}

/// Opens a project with a nested sequence that can be brought to where it does not write back
/// ([`get_stuck`]).
pub fn open_what_can_get_stuck(app: &mut SpliceApp, dir: &Path) {
    let film = dir.join("collision.splice");
    std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/sequence-id-collision.splice"), &film).unwrap();
    app.run(Command::Open(film)).expect("opened");
}

/// Goes into that sequence and does what cannot be written back into the project.
pub fn get_stuck(app: &mut SpliceApp) {
    app.run(Command::EnterNest("id-3".to_string().into())).expect("inside");
    let ancestor = app.doc.nests[0].parent.project().media[0].clone();
    app.edit(|p, ctx, _| {
        let mut next = p.to_project();
        next.media.push(ancestor.clone());
        splice_model::edit::commit(p, next, ctx)
    })
    .expect("done");
    assert!(app.doc.root_project().is_err(), "it writes back");
}
