//! Proxies: small, quickly decoded copies of clips (`splice_media::proxy`) that the monitors can
//! show in place of the originals.
//!
//! There is one rule for which file is read. [`View::find`] looks for the original as the rest of
//! the application does ([`crate::document::resolve_names`]) and for the proxy made of it as it
//! is now. A monitor shows the proxy when its switch says so, or when the original is missing.
//! Everything else reads [`MediaFile::original`]: exports, exchange files and analyses.
//!
//! A project says nothing about proxies. A proxy is found by its name, which is worked out from
//! the original's path, size and time of change, so there is nothing to undo or to save, a folder
//! that is not there means no proxies, and a changed original has none.
//!
//! [`Queue`] makes them on a thread of its own, one at a time. It waits while something plays or
//! exports, and what is left to do is kept in `proxies.json` in the settings folder for the next
//! start.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, RwLock};
use std::time::{Duration, Instant};

use egui::{RichText, Ui};
use serde::{Deserialize, Serialize};
use splice_media::proxy;
use splice_model::MediaId;
use splice_model::schema::{Media, MediaKind, Project};

use crate::app::{SpliceApp, Tab};
use crate::commands::Command;
use crate::document::MediaFile;
use crate::engine::SharedBase;
use crate::media_files::Names;
use crate::theme;

/// Where proxies are.
#[derive(Debug, Default)]
pub struct View {
    folder: RwLock<PathBuf>,
}

impl View {
    pub fn new(folder: PathBuf) -> View {
        View { folder: RwLock::new(folder) }
    }

    pub fn folder(&self) -> PathBuf {
        self.folder.read().map(|f| f.clone()).unwrap_or_default()
    }

    fn set_folder(&self, folder: PathBuf) {
        if let Ok(mut f) = self.folder.write() {
            *f = folder;
        }
    }

    /// A media item's file and its proxy (looks at the disk).
    pub fn find(&self, m: &Media, base: Option<&Path>) -> Option<MediaFile> {
        self.find_names(crate::document::original_name(m), m.path.as_deref(), &m.src, base)
    }

    /// [`View::find`] from the item's names, as [`crate::document::resolve_names`] takes them.
    pub fn find_names(
        &self,
        original: Option<&str>,
        path: Option<&str>,
        src: &str,
        base: Option<&Path>,
    ) -> Option<MediaFile> {
        let found = crate::document::resolve_names(original, path, src, base);
        let folder = self.folder();
        if folder.as_os_str().is_empty() {
            return found;
        }
        match found {
            Some(f) if !f.proxy => Some(MediaFile { made: of(&folder, &f.path), ..f }),
            // The original is missing: the last proxy made of it, else the project's own.
            other => [original.or(Some(src)), path]
                .into_iter()
                .flatten()
                .filter_map(|n| crate::document::named_path(n, base))
                .find_map(|p| last_of(&folder, &p))
                .map(|p| MediaFile { path: p.clone(), proxy: true, made: Some(p) })
                .or(other),
        }
    }

    /// What a monitor reads: proxies while `on` says so, and for missing originals.
    pub fn resolver(
        self: &Arc<View>,
        base: SharedBase,
        on: impl Fn() -> bool + Send + Sync + 'static,
    ) -> splice_engine::MediaResolver {
        let view = self.clone();
        Arc::new(move |m: &Media| {
            let base = base.read().ok().and_then(|b| b.clone());
            view.find(m, base.as_deref()).map(|f| f.seen(on()).to_path_buf())
        })
    }

    /// What the sound of a monitor reads: originals, and proxies of the missing ones.
    pub fn sound(self: &Arc<View>, base: SharedBase) -> Arc<dyn splice_audio::source::SourceProvider> {
        let resolve = self.resolver(base, || false);
        Arc::new(splice_audio::source::MediaProvider::new(move |m| resolve(m)))
    }
}

/// The proxy of `original` as it is now.
fn of(folder: &Path, original: &Path) -> Option<PathBuf> {
    let original = splice_model::paths::plain(original);
    [1, 2].into_iter().map(|h| Some(folder.join(proxy::name(&original, h)?))).find_map(|p| p.filter(|p| p.is_file()))
}

/// The finished proxies of a file at `original`, whichever version of it they were made from.
fn all_of(folder: &Path, original: &Path) -> Vec<std::fs::DirEntry> {
    let prefix = proxy::prefix(&splice_model::paths::plain(original));
    let ours = |n: &str| n.starts_with(&prefix) && proxy::is_ours(n) && proxy::writer(n).is_none();
    let Ok(list) = std::fs::read_dir(folder) else { return Vec::new() };
    list.flatten().filter(|e| ours(&e.file_name().to_string_lossy())).collect()
}

fn last_of(folder: &Path, original: &Path) -> Option<PathBuf> {
    let made = |e: &std::fs::DirEntry| e.metadata().and_then(|m| m.modified()).ok();
    all_of(folder, original).into_iter().max_by_key(made).map(|e| e.path())
}

/// How many proxies a folder holds, and the bytes they take (unfinished ones too).
fn usage(folder: &Path) -> (usize, u64) {
    let Ok(list) = std::fs::read_dir(folder) else { return (0, 0) };
    let mut all = (0, 0);
    for e in list.flatten() {
        let name = e.file_name();
        let name = name.to_string_lossy();
        if proxy::is_ours(&name)
            && let Ok(m) = e.metadata()
        {
            all.0 += usize::from(proxy::writer(&name).is_none());
            all.1 += m.len();
        }
    }
    all
}

/// Deletes the unfinished proxies earlier runs left in a folder, and with `all` the finished
/// ones; nothing else in it.
fn sweep(folder: &Path, all: bool) {
    let Ok(list) = std::fs::read_dir(folder) else { return };
    for e in list.flatten() {
        let name = e.file_name();
        let name = name.to_string_lossy();
        let old = || {
            e.metadata()
                .and_then(|m| m.modified())
                .is_ok_and(|t| t.elapsed().is_ok_and(|a| a > Duration::from_secs(600)))
        };
        let goes = match proxy::writer(&name) {
            // (Another copy of the program may be at work on it.)
            Some(pid) => pid != std::process::id() && old(),
            None => all && proxy::is_ours(&name),
        };
        if goes && let Err(why) = std::fs::remove_file(e.path()) {
            log::warn!("a proxy could not be deleted: {why}");
        }
    }
}

/// How a proxy's making went.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum State {
    #[default]
    Waiting,
    Working,
    Done,
    Failed(String),
    Cancelled,
}

/// A proxy to make.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Job {
    #[serde(skip)]
    pub id: u64,
    /// The media item's name.
    pub name: String,
    media: Names,
    halvings: u8,
    #[serde(skip)]
    pub state: State,
    /// Pictures made, of how many.
    #[serde(skip)]
    pub progress: (u64, u64),
}

impl Job {
    fn unfinished(&self) -> bool {
        matches!(self.state, State::Waiting | State::Working)
    }
}

/// What `proxies.json` holds.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Left {
    paused: bool,
    jobs: Vec<Job>,
}

/// A file with more to do than this is not one Splice wrote.
const MOST: usize = 100_000;

#[derive(Default)]
struct Inner {
    jobs: Vec<Job>,
    last_id: u64,
    paused: bool,
    /// Something plays or exports: proxies wait.
    held: bool,
    stop: bool,
    /// `proxies.json` is behind.
    unsaved: bool,
    /// Counts proxies made and deleted.
    changes: u64,
    usage: Option<(usize, u64)>,
}

#[derive(Default)]
struct Shared {
    inner: Mutex<Inner>,
    wake: Condvar,
    view: Arc<View>,
    file: PathBuf,
    /// Held while the file is written.
    saving: Mutex<()>,
    repaint: Mutex<Option<egui::Context>>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn repaint(&self) {
        if let Ok(r) = self.repaint.lock()
            && let Some(ctx) = r.as_ref()
        {
            ctx.request_repaint();
        }
    }

    fn load(&self) {
        let small = std::fs::metadata(&self.file).is_ok_and(|m| m.len() < 64 << 20);
        let text = small.then(|| std::fs::read(&self.file).ok()).flatten();
        let Some(text) = text else { return };
        let left: Left = match serde_json::from_slice(&text) {
            Ok(l) => l,
            Err(e) => {
                log::warn!("the list of proxies still to make cannot be read: {e}");
                return;
            }
        };
        let mut g = self.lock();
        g.paused |= left.paused;
        for mut j in left.jobs.into_iter().take(MOST) {
            j.halvings = j.halvings.clamp(1, 2);
            add(&mut g, j);
        }
        g.unsaved = false;
    }

    /// Writes what is left to do, if that changed.
    fn save(&self) {
        let _one = self.saving.lock();
        let left = {
            let mut g = self.lock();
            if !std::mem::take(&mut g.unsaved) {
                return;
            }
            Left { paused: g.paused, jobs: g.jobs.iter().filter(|j| j.unfinished()).cloned().collect() }
        };
        let done = if left.jobs.is_empty() {
            match std::fs::remove_file(&self.file) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            }
        } else {
            serde_json::to_vec(&left)
                .map_err(std::io::Error::other)
                .and_then(|t| crate::prefs::write_atomic(&self.file, &t))
        };
        if let Err(e) = done {
            log::warn!("the list of proxies still to make was not written: {e}");
        }
    }

    /// Before each picture: waits while proxies are to wait; `false`: this one is given up.
    fn step(&self, id: u64, folder: &Path, progress: (u64, u64), told: &mut Instant) -> bool {
        loop {
            let mut g = self.lock();
            let wanted = g.jobs.iter_mut().find(|j| j.id == id).filter(|j| j.state == State::Working);
            let Some(j) = wanted else { return false };
            j.progress = progress;
            if g.stop || self.view.folder() != folder {
                return false;
            }
            if g.unsaved {
                drop(g);
                self.save();
                continue;
            }
            if !(g.paused || g.held) {
                break;
            }
            drop(self.wake.wait(g));
        }
        if told.elapsed() > Duration::from_millis(250) {
            *told = Instant::now();
            self.repaint();
        }
        true
    }

    /// Makes one proxy; `false` when it was given up.
    fn make(&self, job: &Job) -> Result<bool, String> {
        let original = job.media.resolve(&View::default()).filter(|f| !f.proxy).ok_or("The original is missing.")?;
        let original = splice_model::paths::plain(&original.path);
        let folder = self.view.folder();
        let name = proxy::name(&original, job.halvings).ok_or("The original cannot be read.")?;
        let dest = folder.join(name);
        if !dest.is_file() {
            std::fs::create_dir_all(&folder)
                .map_err(|e| format!("The proxy folder cannot be used ({}: {e}).", folder.display()))?;
            let threads = std::thread::available_parallelism().map_or(1, |n| n.get() / 4).clamp(1, 4);
            let mut told = Instant::now();
            let made = proxy::make(&original, &dest, job.halvings, threads, &mut |done, all| {
                self.step(job.id, &folder, (done, all), &mut told)
            });
            if !made.map_err(|e| e.to_string())? {
                return Ok(false);
            }
        }
        // Those of the other size, or of an earlier version of the file, are of no more use.
        for e in all_of(&folder, &original) {
            if e.path() != dest {
                let _ = std::fs::remove_file(e.path());
            }
        }
        Ok(true)
    }

    fn work(&self) {
        proxy::give_way();
        self.load();
        sweep(&self.view.folder(), false);
        loop {
            self.save();
            let job = {
                let mut g = self.lock();
                loop {
                    if g.stop {
                        return;
                    }
                    if g.unsaved {
                        break None;
                    }
                    let held = g.paused || g.held;
                    if let Some(j) = g.jobs.iter_mut().find(|j| !held && j.state == State::Waiting) {
                        j.state = State::Working;
                        break Some(j.clone());
                    }
                    g = self.wake.wait(g).unwrap_or_else(std::sync::PoisonError::into_inner);
                }
            };
            let Some(job) = job else { continue };
            let made = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.make(&job)))
                .unwrap_or_else(|_| Err("Making it failed unexpectedly.".into()));
            let mut g = self.lock();
            if g.stop {
                return;
            }
            if let Some(j) = g.jobs.iter_mut().find(|j| j.id == job.id)
                && j.state == State::Working
            {
                j.state = match &made {
                    Ok(true) => State::Done,
                    // The folder was changed meanwhile: again, there.
                    Ok(false) => State::Waiting,
                    Err(why) => State::Failed(why.clone()),
                };
            }
            g.changes += u64::from(made == Ok(true));
            g.unsaved = true;
            drop(g);
            self.repaint();
        }
    }
}

/// Puts a job in the list, unless it is there and not finished; replaces a finished one.
fn add(g: &mut Inner, mut job: Job) -> bool {
    let same = |j: &Job| j.media == job.media;
    if g.jobs.iter().any(|j| same(j) && j.halvings == job.halvings && j.unfinished()) {
        return false;
    }
    g.jobs.retain(|j| !same(j) || j.unfinished());
    g.last_id += 1;
    job.id = g.last_id;
    g.jobs.push(job);
    g.unsaved = true;
    true
}

/// The proxies being made, and the folder's size.
pub struct Queue {
    shared: Arc<Shared>,
    /// The window is open.
    pub open: bool,
    /// Asked to delete every proxy: the window asks again.
    confirm: bool,
    /// The changes taken note of.
    seen: u64,
    /// The changed files taken note of ([`crate::media_files::MediaFiles::swaps`]).
    swaps: u64,
}

impl Drop for Queue {
    fn drop(&mut self) {
        self.shared.lock().stop = true;
        self.shared.wake.notify_all();
        self.shared.save();
    }
}

impl Queue {
    pub fn new(view: Arc<View>, config_dir: &Path) -> Queue {
        let shared = Arc::new(Shared { view, file: config_dir.join("proxies.json"), ..Default::default() });
        let sh = shared.clone();
        // Not waited for at the end: it gives up at its next picture, and leaves no proxy.
        if let Err(e) = std::thread::Builder::new().name("splice-proxies".into()).spawn(move || sh.work()) {
            log::error!("proxies cannot be made: {e}");
        }
        Queue { shared, open: false, confirm: false, seen: 0, swaps: 0 }
    }

    pub fn view(&self) -> &Arc<View> {
        &self.shared.view
    }

    /// The proxies in the folder and the bytes they take, as last looked at.
    pub fn usage(&self) -> Option<(usize, u64)> {
        self.shared.lock().usage
    }

    pub fn jobs(&self) -> Vec<Job> {
        self.shared.lock().jobs.clone()
    }

    /// Changes what is to be done, and wakes the worker.
    fn set(&self, f: impl FnOnce(&mut Inner)) {
        f(&mut self.shared.lock());
        self.shared.wake.notify_all();
    }

    /// Proxies wait while `held` (something plays or exports).
    fn hold(&self, held: bool) {
        if self.shared.lock().held != held {
            self.set(|g| g.held = held);
        }
    }

    /// Looks at the folder's size again, on a thread; with `clear` deletes the proxies first.
    fn measure(&self, clear: bool) {
        let sh = self.shared.clone();
        let _ = std::thread::Builder::new().name("splice-proxy-folder".into()).spawn(move || {
            let folder = sh.view.folder();
            if clear {
                sweep(&folder, true);
            }
            let u = usage(&folder);
            let mut g = sh.lock();
            g.usage = Some(u);
            g.changes += u64::from(clear);
            drop(g);
            sh.repaint();
        });
    }
}

/// Which imported clips proxies are made of without asking.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum OnImport {
    AboveHd,
    From4k,
    #[default]
    #[serde(other)]
    Never,
}

impl OnImport {
    pub const ALL: [OnImport; 3] = [OnImport::Never, OnImport::AboveHd, OnImport::From4k];

    pub fn label(self) -> &'static str {
        match self {
            OnImport::Never => "Never",
            OnImport::AboveHd => "Larger than HD (1920 × 1080)",
            OnImport::From4k => "4K and larger",
        }
    }

    /// Whether it means a picture of this size, wide or tall.
    pub fn wants(self, (w, h): (u32, u32)) -> bool {
        let (long, short) = (w.max(h), w.min(h));
        match self {
            OnImport::Never => false,
            OnImport::AboveHd => long > 1920 || short > 1088,
            OnImport::From4k => long >= 3840,
        }
    }
}

/// What can be asked about proxies ([`Command::Proxies`]).
#[derive(Clone, Debug)]
pub enum Do {
    /// The monitors show proxies where there are some, or originals.
    Show(bool),
    /// Make proxies of these media items.
    Make(Vec<MediaId>),
    Pause(bool),
    Cancel(u64),
    Retry(u64),
    /// Take the finished, failed and cancelled ones off the list.
    Tidy,
    /// Where proxies go (`None`: with the settings).
    Folder(Option<PathBuf>),
    /// How often a proxy's width and height are halved.
    Size(u8),
    OnImport(OnImport),
    /// Delete every proxy in the folder.
    Clear,
}

/// The media items whose files `m` plays that can have proxies; the others are counted.
fn plays<'a>(p: &'a Project, m: &'a Media, out: &mut Vec<&'a Media>, others: &mut usize) {
    if let Some(nest) = m.nested_project.as_deref() {
        nest.media.iter().for_each(|m| plays(nest, m, out, others));
    } else if let Some(angles) = &m.multicam {
        let angles = angles.angles.iter().filter_map(|a| p.media_by_id(&a.media_id));
        angles.filter(|a| a.multicam.is_none()).for_each(|a| plays(p, a, out, others));
    } else {
        let m = splice_model::edit::resolve_subclip(p, Some(m)).0.unwrap_or(m);
        let made = m.native_generator.is_some() || m.adjustment == Some(true);
        if m.kind == MediaKind::Video && m.still != Some(true) && m.raw != Some(true) && !made {
            out.push(m);
        } else {
            *others += 1;
        }
    }
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

impl SpliceApp {
    /// The proxies' folder these preferences mean.
    pub(crate) fn proxy_folder(prefs: &crate::prefs::Prefs, config_dir: &Path) -> PathBuf {
        prefs.proxy_folder.clone().unwrap_or_else(|| config_dir.join("proxies"))
    }

    /// Whether the program monitor shows proxies now: a paused one shows the originals while
    /// something reads the picture.
    pub fn proxies_shown(&self) -> bool {
        let read = self.effects.picking || self.visible.contains(&Tab::Scopes);
        self.prefs.use_proxies && (self.transport.rate != 0.0 || !read)
    }

    pub(crate) fn proxies_do(&mut self, what: Do) {
        match what {
            Do::Show(on) => {
                self.prefs.use_proxies = on;
                self.program_rerender();
                self.reopen_source();
            }
            Do::Make(ids) => return self.make_proxies(&ids),
            Do::Pause(p) => {
                return self.proxies.set(|g| {
                    g.paused = p;
                    g.unsaved = true;
                });
            }
            Do::Cancel(id) => {
                return self.proxies.set(|g| {
                    if let Some(j) = g.jobs.iter_mut().find(|j| j.id == id && j.unfinished()) {
                        j.state = State::Cancelled;
                        g.unsaved = true;
                    }
                });
            }
            Do::Retry(id) => {
                return self.proxies.set(|g| {
                    if let Some(j) = g.jobs.iter().find(|j| j.id == id && !j.unfinished()).cloned() {
                        add(g, Job { state: State::Waiting, progress: (0, 0), ..j });
                    }
                });
            }
            Do::Tidy => return self.proxies.set(|g| g.jobs.retain(Job::unfinished)),
            Do::Folder(f) => {
                self.prefs.proxy_folder = f.map(|f| splice_model::paths::plain(&f));
                self.proxies.view().set_folder(Self::proxy_folder(&self.prefs, &self.config_dir));
                // Proxies made before stay in the folder they were made in.
                self.proxies.set(|g| {
                    g.usage = None;
                    g.changes += 1;
                });
            }
            Do::Size(h) => self.prefs.proxy_halvings = h.clamp(1, 2),
            Do::OnImport(w) => self.prefs.proxies_on_import = w,
            Do::Clear => return self.proxies.measure(true),
        }
        self.save_prefs();
    }

    fn make_proxies(&mut self, ids: &[MediaId]) {
        let p = self.doc.project().clone();
        let (mut media, mut others) = (Vec::new(), 0);
        ids.iter().filter_map(|id| p.media_by_id(id)).for_each(|m| plays(&p, m, &mut media, &mut others));
        let (base, halvings) = (self.doc.base_dir(), self.prefs.proxy_halvings.clamp(1, 2));
        let mut queued = 0;
        self.proxies.set(|g| {
            for m in media {
                let job = Job {
                    id: 0,
                    name: m.name.clone(),
                    media: Names::of(m, base),
                    halvings,
                    state: State::Waiting,
                    progress: (0, 0),
                };
                queued += usize::from(add(g, job));
            }
        });
        let mut text = match queued {
            0 => "No proxies to make.".into(),
            n => format!("Queued {} (Window > Proxies shows them).", plural(n, "proxy", "proxies")),
        };
        if others > 0 {
            let some = plural(others, "item has", "items have");
            text.push_str(&format!(" {some} none: stills, sound, camera RAW and generated clips play as they are."));
        }
        self.notify(text);
    }

    /// Makes proxies of the newly imported items the preferences ask them for.
    pub(crate) fn proxies_on_import(&mut self, ids: &[MediaId]) {
        let when = self.prefs.proxies_on_import;
        let large = |id: &&MediaId| self.probed.get(*id).is_some_and(|i| i.video && when.wants((i.width, i.height)));
        let ids: Vec<MediaId> = ids.iter().filter(large).cloned().collect();
        if !ids.is_empty() {
            self.pending.push(Command::Proxies(Do::Make(ids)));
        }
    }

    /// The media items filed in a bin and the bins inside it.
    pub(crate) fn media_in_bin(&self, bin: &str) -> Vec<MediaId> {
        let inside = |b: &str| b.strip_prefix(bin).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'));
        let p = self.doc.project();
        p.media.iter().filter(|m| m.bin.as_deref().is_some_and(inside)).map(|m| m.id.clone()).collect()
    }

    /// The source monitor shows what its clip's file is now.
    fn reopen_source(&mut self) {
        if let Some(id) = self.source.media.clone().filter(|_| self.source.engine.is_none()) {
            let _ = self.open_source(&id, None);
        }
    }

    /// The file the source monitor's clip plays from now, as last found.
    fn source_file_now(&self) -> Option<PathBuf> {
        let p = self.doc.project();
        let item = splice_model::edit::resolve_subclip(p, p.media_by_id(self.source.media.as_ref()?).map(|m| &**m)).0?;
        let file = self.media_files.file(item, self.doc.base_dir())??;
        Some(file.seen(self.prefs.use_proxies).to_path_buf())
    }

    /// Each frame: what the queue may do, and what it has done.
    pub(crate) fn proxies_frame(&mut self, ctx: &egui::Context) {
        if let Ok(mut r) = self.proxies.shared.repaint.lock()
            && r.is_none()
        {
            *r = Some(ctx.clone());
        }
        self.proxies.hold(self.transport.rate != 0.0 || self.source.rate != 0.0 || self.export.is_some());
        let source = self.source_file_now();
        let (changes, swaps) = (self.proxies.shared.lock().changes, self.media_files.swaps());
        if changes != self.proxies.seen || swaps != self.proxies.swaps {
            if changes != self.proxies.seen {
                self.media_files.refresh();
            }
            (self.proxies.seen, self.proxies.swaps) = (changes, swaps);
            self.program.renderer.redraw();
            self.program_rerender();
            // (Opening looks at the disk: only for another file.)
            if self.source.rate == 0.0 && source.is_some() && source != self.source.file {
                self.reopen_source();
            }
            if self.proxies.open {
                self.proxies.measure(false);
            }
        }
        self.media_files.end_frame();
        self.proxies_window(ctx);
    }

    /// The monitor's switch: originals or proxies.
    pub(crate) fn proxies_switch(&mut self, ui: &mut Ui) {
        for (on, name, tip) in [
            (false, "Originals", "Show the original files"),
            (true, "Proxies", "Show proxies where there are some. Exports always use the originals."),
        ] {
            let r = ui.selectable_label(self.prefs.use_proxies == on, RichText::new(name).small()).on_hover_text(tip);
            if r.clicked() {
                self.pending.push(Command::Proxies(Do::Show(on)));
            }
        }
    }

    /// Whether the monitor shows a timeline clip of `m` from a proxy (`known`: asked before this
    /// frame), as last found.
    pub fn plays_proxy(&self, m: &Media, offline: bool, known: &mut HashMap<MediaId, bool>) -> bool {
        let on = self.proxies_shown();
        if !(on || offline) {
            return false;
        }
        if let Some(k) = known.get(&m.id) {
            return *k;
        }
        let item = splice_model::edit::resolve_subclip(self.doc.project(), Some(m)).0.unwrap_or(m);
        let base = self.doc.base_dir().map(Path::to_path_buf);
        let file = self.media_files.file(item, base.as_deref()).flatten();
        let proxy = file.is_some_and(|f| f.proxy || on && f.made.is_some());
        known.insert(m.id.clone(), proxy);
        proxy
    }

    /// What is being made, in the status bar.
    pub(crate) fn proxies_status(&mut self, ui: &mut Ui) {
        let g = self.proxies.shared.lock();
        let left = g.jobs.iter().filter(|j| j.unfinished()).count();
        if left == 0 {
            return;
        }
        let waits = if g.paused { " (paused)" } else { "" };
        let now = g.jobs.iter().find(|j| j.state == State::Working).map_or(0, percent);
        drop(g);
        let text = format!("{} to make{waits}, {now}%", plural(left, "proxy", "proxies"));
        if ui.small_button(text).on_hover_text("Open the Proxies window").clicked() {
            self.open_proxies();
        }
    }

    pub fn open_proxies(&mut self) {
        self.proxies.open = true;
        self.proxies.confirm = false;
        self.proxies.measure(false);
    }

    fn proxies_window(&mut self, ctx: &egui::Context) {
        if !self.proxies.open {
            return;
        }
        let mut open = true;
        let mut ask = Vec::new();
        egui::Window::new("Proxies").open(&mut open).default_width(440.0).pivot(egui::Align2::CENTER_CENTER).default_pos(ctx.content_rect().center()).show(ctx, |ui| {
            ui.label(
                RichText::new(
                    "A proxy is a small copy of a clip that plays easily. The monitors can show it in place of the original; exports, exchange files and analyses never do.",
                )
                .small()
                .color(theme::MUTED),
            );
            self.proxy_settings(ui, &mut ask);
            ui.separator();
            self.proxy_jobs(ui, &mut ask);
        });
        self.proxies.open = open;
        self.pending.extend(ask.into_iter().map(Command::Proxies));
    }

    fn proxy_settings(&mut self, ui: &mut Ui, ask: &mut Vec<Do>) {
        ui.horizontal(|ui| {
            ui.label("Size");
            for (h, label) in [(1, "Half"), (2, "Quarter")] {
                if ui.radio(self.prefs.proxy_halvings == h, label).clicked() {
                    ask.push(Do::Size(h));
                }
            }
            ui.label(RichText::new("of the original's width and height").small().color(theme::MUTED));
        });
        ui.horizontal(|ui| {
            let now = self.prefs.proxies_on_import;
            let l = ui.label("Make them on import");
            egui::ComboBox::from_id_salt("proxies-on-import")
                .selected_text(now.label())
                .show_ui(ui, |ui| {
                    for w in OnImport::ALL {
                        if ui.selectable_label(now == w, w.label()).clicked() {
                            ask.push(Do::OnImport(w));
                        }
                    }
                })
                .response
                .labelled_by(l.id);
        });
        let folder = self.proxies.view().folder().display().to_string();
        ui.horizontal(|ui| {
            ui.label("Kept in");
            if ui.button("Change…").on_hover_text("Proxies already made stay where they are").clicked() {
                self.open_folder_dialog(crate::dialogs::Purpose::ProxyFolder);
            }
            if self.prefs.proxy_folder.is_some() && ui.button("Use the usual one").clicked() {
                ask.push(Do::Folder(None));
            }
            ui.add(egui::Label::new(RichText::new(&folder).small()).truncate()).on_hover_text(&folder);
        });
        let used = self.proxies.usage();
        ui.horizontal(|ui| {
            let Some((n, bytes)) = used else {
                ui.label(RichText::new("Looking at the folder…").color(theme::MUTED));
                return;
            };
            ui.label(format!("{}, {}", plural(n, "proxy", "proxies"), crate::dialogs::size_text(bytes)));
            if self.proxies.confirm {
                ui.label("Delete them all?");
                if ui.button("Delete the proxies").clicked() {
                    self.proxies.confirm = false;
                    ask.push(Do::Clear);
                }
                if ui.button("Keep them").clicked() {
                    self.proxies.confirm = false;
                }
            } else if ui
                .add_enabled(bytes > 0, egui::Button::new("Clear…"))
                .on_hover_text("Deletes every proxy in the folder, and nothing else in it")
                .clicked()
            {
                self.proxies.confirm = true;
            }
        });
    }

    fn proxy_jobs(&mut self, ui: &mut Ui, ask: &mut Vec<Do>) {
        let (jobs, paused, held) = {
            let g = self.proxies.shared.lock();
            (g.jobs.clone(), g.paused, g.held)
        };
        let working = jobs.iter().any(Job::unfinished);
        ui.horizontal(|ui| {
            if paused && ui.button("Resume").clicked() {
                ask.push(Do::Pause(false));
            } else if !paused && ui.add_enabled(working, egui::Button::new("Pause")).clicked() {
                ask.push(Do::Pause(true));
            }
            if ui.add_enabled(jobs.iter().any(|j| !j.unfinished()), egui::Button::new("Clear finished")).clicked() {
                ask.push(Do::Tidy);
            }
            if working && held && !paused {
                ui.label(RichText::new("Waiting for playback or an export to end").small().color(theme::MUTED));
            }
        });
        if jobs.is_empty() {
            ui.label(RichText::new("Right-click clips or a bin, then Create proxies.").color(theme::MUTED));
        }
        egui::ScrollArea::vertical().max_height(260.0).auto_shrink([false, true]).show_rows(
            ui,
            ui.spacing().interact_size.y,
            jobs.len(),
            |ui, rows| {
                for j in &jobs[rows] {
                    ui.push_id(j.id, |ui| ui.horizontal(|ui| job_row(ui, j, ask)));
                }
            },
        );
    }
}

fn percent(j: &Job) -> u64 {
    j.progress.0 * 100 / j.progress.1.max(1)
}

fn job_row(ui: &mut Ui, j: &Job, ask: &mut Vec<Do>) {
    let size = egui::vec2(180.0, ui.spacing().interact_size.y);
    ui.allocate_ui_with_layout(size, egui::Layout::left_to_right(egui::Align::Center), |ui| {
        ui.set_min_width(size.x);
        ui.add(egui::Label::new(&j.name).truncate()).on_hover_text(&j.name);
    });
    match &j.state {
        State::Waiting => {
            ui.label("Waiting");
        }
        State::Working => {
            let f = j.progress.0 as f32 / j.progress.1.max(1) as f32;
            ui.add(egui::ProgressBar::new(f).desired_width(140.0).text(format!("{}%", percent(j))));
        }
        State::Done => {
            ui.label("Ready");
        }
        State::Failed(why) => {
            if ui.small_button("Try again").clicked() {
                ask.push(Do::Retry(j.id));
            }
            ui.add(egui::Label::new(RichText::new(format!("Not made: {why}")).color(theme::WARN)).truncate())
                .on_hover_text(why);
        }
        State::Cancelled => {
            ui.label("Cancelled");
            if ui.small_button("Make it").clicked() {
                ask.push(Do::Retry(j.id));
            }
        }
    }
    if j.unfinished() && ui.small_button("Cancel").clicked() {
        ask.push(Do::Cancel(j.id));
    }
}
