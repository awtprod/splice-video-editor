//! The models that Splice's nets are in ([`splice_models::packs`]): the window they are fetched and
//! removed in, and fetching itself, which speech to text uses for its own as well.
//!
//! None is fetched unasked. What needs one asks [`SpliceApp::has_pack`]; a tool of the assistant's asks
//! [`SpliceApp::needs_pack`].

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::sync::{Arc, Weak};
use std::time::Duration;

use egui::{ProgressBar, RichText};
use splice_models::fetch::Answer;
use splice_models::packs::named;
use splice_models::{ModelFile, PACKS, Pack};

use crate::app::SpliceApp;
use crate::commands::Command;
use crate::theme;

/// The commands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Do {
    /// Fetch a pack.
    Fetch(&'static str),
    /// Stop fetching. What is there is kept for the next time.
    Stop,
    /// Delete a pack from this computer.
    Remove(&'static str),
    Show,
    Close,
}

type Over = Result<(), String>;

/// A pack on its way.
struct Fetching {
    pack: &'static Pack,
    over: Receiver<Over>,
    stop: Arc<AtomicBool>,
    there: Arc<AtomicU64>,
    /// A tool's: it ends when nobody waits for it any more.
    waits: Option<Weak<()>>,
}

impl Drop for Fetching {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

pub struct State {
    folder: PathBuf,
    /// Which of [`PACKS`] are there, by their files' sizes, and how much of each is on the disk.
    there: [(bool, u64); PACKS.len()],
    fetching: Option<Fetching>,
    open: bool,
    /// What is done once a pack is there.
    then: Option<(&'static str, Box<Command>)>,
    /// Where the files come from instead of their own address (tests).
    pub fetches_from: Option<String>,
}

impl State {
    pub fn new(config: &Path) -> State {
        let mut s = State {
            folder: config.join("models"),
            there: Default::default(),
            fetching: None,
            open: false,
            then: None,
            fetches_from: None,
        };
        s.look();
        s
    }

    /// The folder of all packs, which [`Pack::checked`] takes.
    pub fn folder(&self) -> &Path {
        &self.folder
    }

    fn look(&mut self) {
        self.there = std::array::from_fn(|i| (PACKS[i].is_in(&self.folder), PACKS[i].there(&self.folder)));
    }

    pub fn busy(&self) -> bool {
        self.fetching.is_some()
    }

    /// What is fetched, and how much of it is there, from 0 to 1.
    pub fn progress(&self) -> Option<(String, f64)> {
        let f = self.fetching.as_ref()?;
        let done = f.there.load(Ordering::Relaxed) as f64 / f.pack.size().max(1) as f64;
        Some((format!("Fetching the model “{}” ({} MB)", f.pack.name, f.pack.megabytes()), done))
    }

    /// Another project opens: what waited for a pack was meant for the one before.
    pub(crate) fn leave(&mut self) {
        self.then = None;
    }

    fn start(&mut self, pack: &'static Pack, tool: Option<(Sender<Over>, Weak<()>)>) -> Result<(), String> {
        if let Some(f) = &self.fetching {
            return Err(format!("Splice is fetching “{}” already. Wait for it, or stop it.", f.pack.name));
        }
        let (tx, over) = channel();
        let (stop, there) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicU64::new(0)));
        let (stopped, told, from) = (stop.clone(), there.clone(), self.fetches_from.clone());
        let (all, folder) = (self.folder.clone(), pack.folder(&self.folder));
        let (tell, waits) = tool.unzip();
        let run = move || {
            let mut before = 0;
            let over = pack.fetch(&all, &mut |f| {
                let mut there = |n: u64| told.store(before + n, Ordering::Relaxed);
                fetch(f, &folder, from.clone(), &stopped, &mut there)?;
                before += f.size;
                told.store(before, Ordering::Relaxed);
                Ok(())
            });
            // (The tool last: what it calls next may be another fetch.)
            let _ = tx.send(over.clone());
            if let Some(t) = tell {
                let _ = t.send(over);
            }
        };
        std::thread::Builder::new().name("splice-model".into()).spawn(run).map_err(|e| e.to_string())?;
        self.fetching = Some(Fetching { pack, over, stop, there, waits });
        Ok(())
    }
}

/// Where a file is fetched from, and whether only through https: always, but in tests.
pub(crate) fn address(file: &ModelFile, from: Option<String>) -> (String, bool) {
    let own = from.is_none();
    (from.unwrap_or_else(|| file.address()), own)
}

/// Fetches a model's file, unless the right one is there. `from`: another address than its own (tests).
pub(crate) fn fetch(
    file: &ModelFile,
    folder: &Path,
    from: Option<String>,
    stop: &AtomicBool,
    tell: &mut dyn FnMut(u64),
) -> Result<(), String> {
    let (url, only_safe) = address(file, from);
    let host = file.from.trim_start_matches("https://").split('/').next().unwrap_or_default();
    let agent = crate::agent::http::fetcher(only_safe);
    let mut ask = |begun: u64| {
        let mut ask = agent.get(&url);
        if begun > 0 {
            ask = ask.header("range", format!("bytes={begun}-"));
        }
        let answer = ask.call().map_err(|e| crate::agent::http::trouble_at(&e, host))?;
        let range = answer.headers().get("content-range").and_then(|v| v.to_str().ok()).unwrap_or_default().into();
        Ok(Answer { status: answer.status().as_u16(), range, body: Box::new(answer.into_body().into_reader()) })
    };
    splice_models::fetch::fetch(file, folder, host, &mut ask, stop, tell)
}

impl SpliceApp {
    pub(crate) fn models_do(&mut self, what: Do) -> Result<(), String> {
        match what {
            Do::Fetch(id) => {
                let pack = named(id).ok_or("There is no such model.")?;
                self.models_take();
                self.models.start(pack, None)
            }
            Do::Stop => {
                self.models.then = None;
                if self.models.fetching.take().is_some() {
                    self.models.look();
                    self.notify(splice_models::files::STOPPED);
                }
                Ok(())
            }
            Do::Remove(id) => {
                let pack = named(id).ok_or("There is no such model.")?;
                if self.models.fetching.as_ref().is_some_and(|f| f.pack.id == id) {
                    return Err(format!("“{}” is being fetched. Stop that first.", pack.name));
                }
                self.subject.let_go();
                let gone = pack.remove(&self.models.folder);
                self.models.look();
                gone?;
                self.notify(format!("The model “{}” is removed.", pack.name));
                Ok(())
            }
            Do::Show => {
                self.models.look();
                self.models.open = true;
                Ok(())
            }
            Do::Close => {
                (self.models.open, self.models.then) = (false, None);
                Ok(())
            }
        }
    }

    /// Whether a pack is there. If not, the window opens that fetches it, and `then` is run once it has
    /// come.
    pub fn has_pack(&mut self, id: &'static str, then: Command) -> bool {
        self.models.look();
        let there = named(id).is_some_and(|p| p.is_in(&self.models.folder));
        if !there {
            (self.models.open, self.models.then) = (true, Some((id, Box::new(then))));
        }
        there
    }

    /// What a tool answers when a pack it needs is not there.
    pub(crate) fn needs_pack(&self, id: &str) -> Result<(), String> {
        let pack = named(id).ok_or("There is no such model.")?;
        if pack.is_in(&self.models.folder) {
            return Ok(());
        }
        let (name, mb) = (pack.name, pack.megabytes());
        Err(if self.outside() {
            format!(
                "This needs the model “{name}” ({mb} MB), and only the user can fetch it: in Splice's window, under Window, “Models…”. Ask them to press Fetch there, then call this again."
            )
        } else {
            format!(
                "This needs the model “{name}” ({mb} MB) first. Call get_model with {id}, which asks the user, then call this again."
            )
        })
    }

    /// Fetches a pack for a tool: how it ended comes, for as long as what it is given with is kept.
    pub(crate) fn fetch_for_tool(&mut self, pack: &'static Pack) -> Result<(Receiver<Over>, Arc<()>), String> {
        self.models_take();
        let (tx, rx) = channel();
        let waits = Arc::new(());
        self.models.start(pack, Some((tx, Arc::downgrade(&waits))))?;
        Ok((rx, waits))
    }

    /// Each frame: takes in what has come, and shows the window.
    pub(crate) fn models_frame(&mut self, ctx: &egui::Context) {
        if self.models.busy() {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        self.models_take();
        if self.models.open {
            self.models_window(ctx);
        }
    }

    /// Takes in how a fetch has ended.
    fn models_take(&mut self) {
        if let Some(f) = &self.models.fetching {
            let tools = f.waits.is_some();
            let over = match f.over.try_recv() {
                Ok(r) => Some(r),
                Err(TryRecvError::Disconnected) => {
                    Some(Err("The model could not be fetched: it stopped by itself.".into()))
                }
                Err(TryRecvError::Empty) => None,
            };
            let left = f.waits.as_ref().is_some_and(|w| w.strong_count() == 0);
            if over.is_some() || left {
                let pack = f.pack;
                self.models.fetching = None;
                self.models.look();
                let then = self.models.then.take_if(|t| t.0 == pack.id);
                match over {
                    Some(Ok(())) => {
                        if !tools {
                            self.notify(format!("The model “{}” is there.", pack.name));
                        }
                        if let Some((_, then)) = then {
                            self.models.open = false;
                            self.pending.push(*then);
                        }
                    }
                    // (A tool says it itself.)
                    Some(Err(e)) if !tools => {
                        self.models.then = then;
                        self.notify_failure(e);
                    }
                    _ => self.models.then = then,
                }
            }
        }
    }

    fn models_window(&mut self, ctx: &egui::Context) {
        let mut open = true;
        let s = &self.models;
        let mut asked = None;
        egui::Window::new("Models")
            .collapsible(false)
            .resizable(false)
            .pivot(egui::Align2::CENTER_CENTER)
            .default_pos(ctx.content_rect().center())
            .open(&mut open)
            .show(ctx, |ui| {
                ui.set_width(520.0);
                let muted = |ui: &mut egui::Ui, text: String| ui.label(RichText::new(text).small().color(theme::MUTED));
                match s.then.as_ref().and_then(|t| named(t.0)) {
                    Some(p) => ui.label(format!("This needs the model “{}”. It goes on once that is there.", p.name)),
                    None => ui.label(
                        "Some tools need a model. It is fetched once, only when you press Fetch, checked, and works on this computer: no picture and no sound leaves it.",
                    ),
                };
                for (i, p) in PACKS.iter().enumerate() {
                    ui.separator();
                    let (there, bytes) = s.there[i];
                    ui.push_id(p.id, |ui| {
                        ui.horizontal(|ui| {
                            ui.strong(format!("{} ({} MB)", p.name, p.megabytes()));
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                let mine = s.fetching.as_ref().is_some_and(|f| f.pack.id == p.id);
                                let button = |ui: &mut egui::Ui, on: bool, what: &str| {
                                    let b = ui.add_enabled(on, egui::Button::new(what));
                                    let name = format!("{what} “{}”", p.name);
                                    b.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, on, &name));
                                    b.clicked()
                                };
                                if mine {
                                    if button(ui, true, "Stop") {
                                        asked = Some(Do::Stop);
                                    }
                                    let done = s.progress().map_or(0.0, |p| p.1);
                                    ui.add(ProgressBar::new(done as f32).desired_width(200.0).show_percentage());
                                    return;
                                }
                                if (there || bytes > 0) && button(ui, true, "Remove") {
                                    asked = Some(Do::Remove(p.id));
                                }
                                if there {
                                    ui.label(RichText::new("is there").small().color(theme::ACCENT));
                                } else {
                                    if button(ui, s.fetching.is_none(), "Fetch") {
                                        asked = Some(Do::Fetch(p.id));
                                    }
                                    if bytes > 0 {
                                        let mb = splice_models::megabytes(bytes);
                                        ui.label(RichText::new(format!("{mb} MB are there")).small());
                                    }
                                }
                            });
                        });
                        ui.label(p.about);
                        muted(ui, format!("From {}. Licence: {}.", p.place, p.licence));
                    });
                }
                ui.separator();
                if ui.button("Close").clicked() {
                    asked = Some(Do::Close);
                }
            });
        if !open {
            asked = Some(Do::Close);
        }
        self.pending.extend(asked.map(Command::Models));
    }
}
