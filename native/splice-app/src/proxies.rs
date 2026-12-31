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
//! start. Of several copies of Splice one at a time makes proxies and has that list (it holds
//! `proxies.lock` meanwhile); the others wait their turn, with what they are asked in lists of
//! their own, which whoever is next takes over. A copy with nothing to do looks once a minute for
//! what closed and killed ones left.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, RwLock};
use std::time::{Duration, Instant};

use egui::{RichText, Ui};
use serde::{Deserialize, Serialize};
use splice_media::proxy;
use splice_model::MediaId;
use splice_model::schema::{Clip, ClipKind, Media, MediaKind, Project};

use crate::app::SpliceApp;
use crate::commands::Command;
use crate::document::MediaFile;
use crate::engine::SharedBase;
use crate::media_files::Names;
use crate::raw_proxies::{RawJob, is_raw, looks_used};
use crate::theme;

/// Where proxies are.
#[derive(Debug, Default)]
pub struct View {
    folder: RwLock<PathBuf>,
    /// The parts of separated sound ([`crate::separate`]).
    pub(crate) parts: Option<splice_audio::parts::Store>,
    pub(crate) raw: Arc<Mutex<crate::raw_proxies::Found>>,
    pub(crate) attached: Arc<Mutex<crate::raw_attached::Known>>,
}

impl View {
    pub fn new(folder: PathBuf) -> View {
        View { folder: RwLock::new(folder), ..Default::default() }
    }

    /// The same, and clips' separated sound is in `parts`.
    pub(crate) fn with_parts(self, parts: splice_audio::parts::Store) -> View {
        View { parts: Some(parts), ..self }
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
        self.find_names(&Names::of(m, base))
    }

    /// [`View::find`] from the item's names.
    pub fn find_names(&self, names: &Names) -> Option<MediaFile> {
        let found = names.file();
        if names.raw() {
            return crate::raw_proxies::find(self, names, found);
        }
        let folder = self.folder();
        if folder.as_os_str().is_empty() {
            return found;
        }
        match found {
            Some(f) if !f.proxy => Some(MediaFile { made: of(&folder, &f.path), ..f }),
            // The original is missing: the last proxy made of it, else the project's own.
            other => names
                .originals()
                .filter_map(|n| crate::document::named_path(n, names.base()))
                .find_map(|p| last_of(&folder, &p))
                .map(|p| MediaFile { path: p.clone(), proxy: true, made: Some(p), raw: None })
                .or(other),
        }
    }

    /// What a monitor reads: proxies while `on` says so, and for missing originals. (Camera RAW: the
    /// original, or what the project came with; the engine asks for a clip's proxy itself.)
    pub fn resolver(
        self: &Arc<View>,
        base: SharedBase,
        on: impl Fn() -> bool + Send + Sync + 'static,
    ) -> splice_engine::MediaResolver {
        let view = self.clone();
        Arc::new(move |m: &Media| {
            let base = base.read().ok().and_then(|b| b.clone());
            view.find(m, base.as_deref()).filter(MediaFile::own).map(|f| f.seen(on()).to_path_buf())
        })
    }

    /// What the sound of a monitor reads: originals, and proxies of the missing ones.
    pub fn sound(self: &Arc<View>, base: SharedBase) -> Arc<dyn splice_audio::source::SourceProvider> {
        let view = self.clone();
        let media = media_provider(self.parts.clone(), move |m: &Media| {
            let base = base.read().ok().and_then(|b| b.clone());
            view.find(m, base.as_deref()).map(|f| f.path)
        });
        Arc::new(media.live())
    }
}

/// The sound of the files `resolve` finds, with the separated parts.
pub(crate) fn provider(
    parts: Option<splice_audio::parts::Store>,
    resolve: impl Fn(&Media) -> Option<PathBuf> + Send + Sync + 'static,
) -> Arc<dyn splice_audio::source::SourceProvider> {
    Arc::new(media_provider(parts, resolve))
}

fn media_provider(
    parts: Option<splice_audio::parts::Store>,
    resolve: impl Fn(&Media) -> Option<PathBuf> + Send + Sync + 'static,
) -> splice_audio::source::MediaProvider {
    let media = splice_audio::source::MediaProvider::new(resolve);
    match parts {
        Some(p) => media.with_parts(p),
        None => media,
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
/// ones; nothing else in it. Whether there are unfinished ones that may be another copy's still.
fn sweep(folder: &Path, all: bool) -> bool {
    let Ok(list) = std::fs::read_dir(folder) else { return false };
    let mut young = false;
    for e in list.flatten() {
        let name = e.file_name();
        let name = name.to_string_lossy();
        let old = || {
            e.metadata()
                .and_then(|m| m.modified())
                .is_ok_and(|t| t.elapsed().is_ok_and(|a| a > Duration::from_secs(600)))
        };
        let goes = match proxy::writer(&name) {
            // (Another copy of the program may be at work on it, or have it wait: see [`TOUCH`].)
            Some(pid) if pid == std::process::id() => false,
            Some(_) => {
                let old = old();
                young |= !old;
                old
            }
            None => all && proxy::is_ours(&name),
        };
        if goes && let Err(why) = std::fs::remove_file(e.path()) {
            log::warn!("a proxy could not be deleted: {why}");
        }
    }
    young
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
    /// Of a camera RAW clip.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    raw: Option<Box<RawJob>>,
    #[serde(skip)]
    pub state: State,
    /// Pictures made, of how many.
    #[serde(skip)]
    pub progress: (u64, u64),
}

impl Job {
    pub(crate) fn new(m: &Media, base: Option<&Path>, halvings: u8, raw: Option<RawJob>) -> Job {
        let raw = raw.map(Box::new);
        Job {
            id: 0,
            name: m.name.clone(),
            media: Names::of_file(m, base),
            halvings,
            raw,
            state: State::Waiting,
            progress: (0, 0),
        }
    }

    /// Of the same file, in the same look.
    fn same(&self, o: &Job) -> bool {
        let look = |j: &Job| j.raw.as_ref().map(|r| r.look);
        look(self) == look(o) && self.media == o.media
    }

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
/// How often a waiting copy of Splice asks whether it is its turn.
const ASK_AGAIN: Duration = Duration::from_secs(1);
/// How often a proxy that waits half made is marked as still wanted (see [`sweep`]).
const TOUCH: Duration = if cfg!(test) { Duration::from_millis(20) } else { Duration::from_secs(60) };
/// How often a copy of Splice with nothing to do looks for what others left.
const LOOK_AGAIN: Duration = TOUCH;

#[derive(Default)]
struct Inner {
    jobs: Vec<Job>,
    last_id: u64,
    paused: bool,
    /// Something plays or exports: proxies wait.
    held: bool,
    /// Another copy of Splice is making its proxies: these wait for it.
    elsewhere: bool,
    stop: bool,
    /// `proxies.json` is behind.
    unsaved: bool,
    /// Files cannot be locked here.
    no_turns: bool,
    /// Counts proxies made and deleted.
    changes: u64,
    usage: Option<(usize, u64)>,
    /// Ends what the RAW decoder of the one being made is at.
    cancel: Arc<AtomicBool>,
}

/// This copy of Splice makes proxies now, and has the list of what is left to do. The file is
/// locked for as long as it is held (`None`: where files cannot be locked).
struct Turn {
    _lock: Option<splice_audio::parts::Held>,
}

#[derive(Default)]
struct Shared {
    inner: Mutex<Inner>,
    wake: Condvar,
    view: Arc<View>,
    file: PathBuf,
    /// Held while a list is written.
    turn: Mutex<Option<Turn>>,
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

    /// Whether it is this copy of Splice's turn, taking it if nobody has it. What others left to
    /// do is taken over then.
    fn take_turn(&self) -> bool {
        let mut turn = self.turn.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if turn.is_some() {
            return true;
        }
        if self.lock().stop {
            return false;
        }
        let file = self.file.with_extension("lock");
        let _ = file.parent().map(std::fs::create_dir_all);
        let mut options = std::fs::File::options();
        let lock = crate::prefs::private(options.write(true).create(true).truncate(false)).open(&file);
        let lock = lock.map_err(std::fs::TryLockError::Error).and_then(|f| f.try_lock().map(|()| f));
        *turn = Some(Turn {
            _lock: match lock {
                Ok(f) => Some(splice_audio::parts::Held(f)),
                Err(std::fs::TryLockError::WouldBlock) => return false,
                Err(std::fs::TryLockError::Error(e)) => {
                    log::warn!("copies of Splice cannot take turns at making proxies here: {e}");
                    self.lock().no_turns = true;
                    None
                }
            },
        });
        drop(turn);
        let lists = self.waiting_lists();
        std::iter::once(&self.file).chain(&lists).for_each(|f| self.load(f));
        // (One that cannot be read is not looked at again and again.)
        self.lock().unsaved = true;
        self.save();
        // (Only once the one list has them.)
        for f in lists {
            let _ = std::fs::remove_file(f);
        }
        true
    }

    fn end_turn(&self) {
        *self.turn.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }

    /// This copy of Splice's list while it is not its turn. (Not named by the process number
    /// alone: a later copy that gets the same number would write over it.)
    fn waiting_list(&self) -> PathBuf {
        self.file.with_file_name(format!("proxies-{}.json", crate::document::session_id()))
    }

    /// Whether another copy of Splice left something to do. Where copies cannot take turns
    /// nobody knows whether it is still at work on it.
    fn left_behind(&self) -> bool {
        !self.lock().no_turns && (self.file.is_file() || !self.waiting_lists().is_empty())
    }

    fn waiting_lists(&self) -> Vec<PathBuf> {
        let Some(list) = self.file.parent().and_then(|d| std::fs::read_dir(d).ok()) else { return Vec::new() };
        let ours = |n: &str| {
            let copy = n.strip_prefix("proxies-").and_then(|n| n.strip_suffix(".json"));
            let (process, run) = copy.map_or(("", ""), |c| c.split_once('-').unwrap_or((c, "0")));
            process.parse::<u32>().is_ok() && u128::from_str_radix(run, 16).is_ok()
        };
        let files = list.flatten().filter(|e| ours(&e.file_name().to_string_lossy())).map(|e| e.path());
        files.filter(|f| f.is_file()).take(100).collect()
    }

    fn load(&self, file: &Path) {
        let small = std::fs::metadata(file).is_ok_and(|m| m.len() < 64 << 20);
        let text = small.then(|| std::fs::read(file).ok()).flatten();
        let Some(text) = text else { return };
        let left: Left = match serde_json::from_slice(&text) {
            Ok(l) => l,
            Err(e) => {
                log::warn!("the list of proxies still to make cannot be read: {e}");
                return;
            }
        };
        let mut g = self.lock();
        // (Another's pause does not stop what was asked for here.)
        if !g.jobs.iter().any(Job::unfinished) {
            g.paused |= left.paused;
        }
        for mut j in left.jobs.into_iter().take(MOST) {
            j.halvings = j.halvings.clamp(1, 2);
            add(&mut g, j);
        }
    }

    /// Writes what is left to do, if that changed.
    fn save(&self) {
        let turn = self.turn.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let left = {
            let mut g = self.lock();
            if !std::mem::take(&mut g.unsaved) {
                return;
            }
            Left { paused: g.paused, jobs: g.jobs.iter().filter(|j| j.unfinished()).cloned().collect() }
        };
        let file = match &*turn {
            Some(_) => self.file.clone(),
            None => self.waiting_list(),
        };
        let done = if left.jobs.is_empty() {
            match std::fs::remove_file(&file) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            }
        } else {
            serde_json::to_vec(&left)
                .map_err(std::io::Error::other)
                .and_then(|t| crate::prefs::write_private(&file, &t))
        };
        if let Err(e) = done {
            log::warn!("the list of proxies still to make was not written: {e}");
        }
    }

    /// Before each picture: waits while proxies are to wait; `false`: this one is given up.
    fn step(&self, id: u64, dest: &Path, progress: (u64, u64), told: &mut Instant) -> bool {
        loop {
            let mut g = self.lock();
            let wanted = g.jobs.iter_mut().find(|j| j.id == id).filter(|j| j.state == State::Working);
            let Some(j) = wanted else { return false };
            j.progress = progress;
            if g.stop || Some(self.view.folder().as_path()) != dest.parent() {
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
            drop(self.wake.wait_timeout(g, TOUCH));
            let part = std::fs::File::options().write(true).open(proxy::part(dest));
            let _ = part.and_then(|f| f.set_modified(std::time::SystemTime::now()));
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
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get() / 4).clamp(1, 4);
        let mut told = Instant::now();
        if let Some(raw) = &job.raw {
            let cancel = self.lock().cancel.clone();
            let made = raw.make(&original, &folder, job.halvings, threads, cancel, &mut |dest, done, all| {
                self.step(job.id, dest, (done, all), &mut told)
            });
            self.view.look_again();
            return made;
        }
        let name = proxy::name(&original, job.halvings).ok_or("The original cannot be read.")?;
        let dest = folder.join(name);
        if !dest.is_file() {
            make_folder(&folder)?;
            let made = proxy::make(&original, &dest, job.halvings, threads, &mut |done, all| {
                self.step(job.id, &dest, (done, all), &mut told)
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
        // Whether there may be unfinished proxies left behind. (Only a copy whose turn it is
        // deletes them: after the computer slept those of the one at work look old too.)
        let mut parts = true;
        // Whether the list earlier runs left has been taken over.
        let mut loaded = false;
        // When a copy with nothing to do looks for what others left, however often it is woken.
        let mut look = Instant::now() + LOOK_AGAIN;
        loop {
            let mut wants = !loaded || self.lock().jobs.iter().any(Job::unfinished);
            let mine = wants && self.take_turn();
            // (The one before may have been killed at work.)
            parts |= mine;
            if mine && !loaded {
                loaded = true;
                parts = sweep(&self.view.folder(), false);
                wants = self.lock().jobs.iter().any(Job::unfinished);
            }
            self.save();
            if !wants {
                self.end_turn();
            }
            let job = {
                let mut g = self.lock();
                let elsewhere = wants && !mine && g.jobs.iter().any(Job::unfinished);
                if std::mem::replace(&mut g.elsewhere, elsewhere) != elsewhere {
                    self.repaint();
                }
                loop {
                    if g.stop {
                        return;
                    }
                    // (Also one asked for since `wants` was: nobody would wake this thread for it.)
                    let any = g.jobs.iter().any(Job::unfinished);
                    if g.unsaved || mine && wants && !any || !wants && any {
                        break None;
                    }
                    let held = !mine || g.paused || g.held;
                    if let Some(j) = g.jobs.iter_mut().find(|j| !held && j.state == State::Waiting) {
                        j.state = State::Working;
                        let j = j.clone();
                        g.cancel = Default::default();
                        break Some(j);
                    }
                    if wants && !mine {
                        drop(self.wake.wait_timeout(g, ASK_AGAIN));
                        break None;
                    }
                    if wants {
                        g = self.wake.wait(g).unwrap_or_else(std::sync::PoisonError::into_inner);
                        continue;
                    }
                    let left = look.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        let turns = !g.no_turns;
                        drop(g);
                        if turns && (parts || self.left_behind()) && self.take_turn() {
                            parts = parts && sweep(&self.view.folder(), false);
                        }
                        look = Instant::now() + LOOK_AGAIN;
                        break None;
                    }
                    g = self.wake.wait_timeout(g, left).unwrap_or_else(std::sync::PoisonError::into_inner).0;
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

pub(crate) fn make_folder(folder: &Path) -> Result<(), String> {
    let mut new = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut new, 0o700);
    let made = new.recursive(true).create(folder);
    made.map_err(|e| format!("The proxy folder cannot be used ({}: {e}).", folder.display()))
}

/// Puts a job in the list, unless it is there and not finished; replaces a finished one.
fn add(g: &mut Inner, mut job: Job) -> bool {
    if g.jobs.iter().any(|j| j.same(&job) && j.halvings == job.halvings && j.unfinished()) {
        return false;
    }
    g.jobs.retain(|j| !j.same(&job) || j.unfinished());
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
        {
            let mut g = self.shared.lock();
            g.stop = true;
            g.cancel.store(true, Ordering::Relaxed);
        }
        self.shared.wake.notify_all();
        self.shared.save();
        self.shared.end_turn();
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

    /// Puts jobs in the list; how many are new.
    pub(crate) fn queue(&self, jobs: Vec<Job>) -> usize {
        let mut n = 0;
        self.set(|g| n = jobs.into_iter().filter(|j| add(g, j.clone())).count());
        n
    }

    /// Whether the proxy of a RAW file in this look is still to be made.
    pub(crate) fn making(&self, media: &Names, look: u64) -> bool {
        let of = |j: &Job| j.unfinished() && j.media == *media && j.raw.as_ref().is_some_and(|r| r.look == look);
        self.shared.lock().jobs.iter().any(of)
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
                sh.view.look_again();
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
    /// Make proxies of these camera RAW clips, with their own RAW settings.
    MakeFor(Vec<splice_model::ClipId>),
    /// Attach films as proxies to camera RAW items.
    Attach(Vec<(MediaId, PathBuf)>),
    Detach(Vec<MediaId>),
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
pub(crate) fn plays<'a>(p: &'a Project, m: &'a Media, out: &mut Vec<&'a Media>, others: &mut usize) {
    if let Some(nest) = m.nested_project.as_deref() {
        nest.media.iter().for_each(|m| plays(nest, m, out, others));
    } else if let Some(angles) = &m.multicam {
        let angles = angles.angles.iter().filter_map(|a| p.media_by_id(&a.media_id));
        angles.filter(|a| a.multicam.is_none()).for_each(|a| plays(p, a, out, others));
    } else {
        let m = splice_model::edit::resolve_subclip(p, Some(m)).0.unwrap_or(m);
        let made = m.native_generator.is_some() || m.adjustment == Some(true);
        if m.kind == MediaKind::Video && m.still != Some(true) && !made {
            out.push(m);
        } else {
            *others += 1;
        }
    }
}

/// Where proxies go unless told otherwise: with the settings, but on Windows not in the part of
/// the user's profile that is copied from one computer to the next (`local`: the other part).
fn usual_folder(config_dir: &Path, local: Option<&Path>, name: &str) -> PathBuf {
    local.map_or(config_dir.to_path_buf(), |l| l.join("Splice")).join(name)
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

impl SpliceApp {
    /// The proxies' folder these preferences mean.
    pub(crate) fn proxy_folder(prefs: &crate::prefs::Prefs, config_dir: &Path) -> PathBuf {
        prefs.proxy_folder.clone().unwrap_or_else(|| SpliceApp::usual_folder(config_dir, "proxies"))
    }

    /// Where Splice keeps what it can make again, under this name.
    pub(crate) fn usual_folder(config_dir: &Path, name: &str) -> PathBuf {
        let local = std::env::var_os("LOCALAPPDATA").filter(|d| cfg!(windows) && !d.is_empty());
        let usual = local.filter(|_| config_dir == crate::prefs::config_dir()).map(PathBuf::from);
        usual_folder(config_dir, usual.as_deref(), name)
    }

    /// Whether the program monitor shows proxies now: a paused one shows the originals while
    /// something reads the picture. (Playing, the scopes measure the proxies, and say so.)
    pub fn proxies_shown(&self) -> bool {
        self.prefs.use_proxies && (self.transport.rate != 0.0 || !self.picture_read())
    }

    pub(crate) fn proxies_do(&mut self, what: Do) -> Result<(), String> {
        match what {
            Do::Show(on) => {
                self.prefs.use_proxies = on;
                self.program_rerender();
                self.reopen_source();
            }
            Do::Make(ids) => {
                self.make_proxies(&ids);
                return Ok(());
            }
            Do::MakeFor(ids) => return self.raw_proxies_for(&ids),
            Do::Attach(to) => return self.raw_attach(to),
            Do::Detach(ids) => return self.raw_detach(&ids),
            Do::Pause(p) => {
                self.proxies.set(|g| {
                    g.paused = p;
                    g.unsaved = true;
                });
                return Ok(());
            }
            Do::Cancel(id) => {
                self.proxies.set(|g| {
                    if let Some(j) = g.jobs.iter_mut().find(|j| j.id == id && j.unfinished()) {
                        let working = j.state == State::Working;
                        j.state = State::Cancelled;
                        g.unsaved = true;
                        g.cancel.fetch_or(working, Ordering::Relaxed);
                    }
                });
                return Ok(());
            }
            Do::Retry(id) => {
                self.proxies.set(|g| {
                    if let Some(j) = g.jobs.iter().find(|j| j.id == id && !j.unfinished()).cloned() {
                        add(g, Job { state: State::Waiting, progress: (0, 0), ..j });
                    }
                });
                return Ok(());
            }
            Do::Tidy => {
                self.proxies.set(|g| g.jobs.retain(Job::unfinished));
                return Ok(());
            }
            Do::Folder(f) => {
                self.prefs.proxy_folder = f.map(|f| splice_model::paths::plain(&f));
                self.proxies.view().set_folder(Self::proxy_folder(&self.prefs, &self.config_dir));
                // Proxies made before stay in the folder they were made in.
                self.proxies.set(|g| {
                    g.usage = None;
                    g.changes += 1;
                    g.cancel.store(true, Ordering::Relaxed);
                });
            }
            Do::Size(h) => self.prefs.proxy_halvings = h.clamp(1, 2),
            Do::OnImport(w) => self.prefs.proxies_on_import = w,
            Do::Clear => {
                self.proxies.measure(true);
                return Ok(());
            }
        }
        self.save_prefs();
        Ok(())
    }

    fn make_proxies(&mut self, ids: &[MediaId]) {
        let p = self.doc.project().clone();
        let (mut media, mut others) = (Vec::new(), 0);
        ids.iter().filter_map(|id| p.media_by_id(id)).for_each(|m| plays(&p, m, &mut media, &mut others));
        let (base, halvings) = (self.doc.base_dir(), self.prefs.proxy_halvings.clamp(1, 2));
        let used = if media.iter().any(|m| is_raw(m)) { looks_used(&p, base) } else { HashMap::new() };
        let mut left = 0;
        let mut jobs = Vec::new();
        for m in media {
            if is_raw(m) {
                let (raw, more) = crate::raw_proxies::jobs(m, used.get(&Names::of_file(m, base)));
                left += more;
                jobs.extend(raw.into_iter().map(|r| Job::new(m, base, halvings, Some(r))));
            } else {
                jobs.push(Job::new(m, base, halvings, None));
            }
        }
        let queued = self.proxies.queue(jobs);
        let mut text = match queued {
            0 => "No proxies to make.".into(),
            n => format!("Queued {} (Window > Proxies shows them).", plural(n, "proxy", "proxies")),
        };
        if others > 0 {
            let some = plural(others, "item has", "items have");
            text.push_str(&format!(" {some} none: stills, sound and generated clips play as they are."));
        }
        if left > 0 {
            let some = plural(left, "RAW clip has settings", "RAW clips have settings");
            text.push_str(&format!(" {some} no proxy is made with: the original is shown there."));
        }
        self.notify(text);
    }

    /// Makes proxies of the newly imported items the preferences ask them for.
    pub(crate) fn proxies_on_import(&mut self, ids: &[MediaId]) {
        let when = self.prefs.proxies_on_import;
        // (A clip nothing here reads would only be refused.)
        let large = |id: &&MediaId| {
            let large = |i: &crate::probe::ProbeInfo| i.video && when.wants((i.width, i.height));
            self.probed.get(*id).is_some_and(|i| large(i) && i.no_picture.is_none())
        };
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
        let Some(id) = self.source.media.clone() else { return };
        if self.source.engine.is_none() || self.source_file_now() != self.source.file {
            let clip = self.source.engine_clip();
            let _ = self.open_source_from(&id, None, clip.as_deref());
        } else {
            // (The engine finds a RAW clip's proxy itself.)
            self.source.redraw_engine();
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
            self.strips.raw_again();
            // (Opening looks at the disk: only for another file.)
            let engine = self.source.engine.is_some();
            if self.source.rate == 0.0 && source.is_some() && (engine || source != self.source.file) {
                self.reopen_source();
            }
            if self.proxies.open {
                self.proxies.measure(false);
            }
        }
        self.media_files.end_frame();
        self.raw_proxies_frame(ctx);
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
    pub fn plays_proxy(&self, c: &Clip, m: &Media, offline: bool, known: &mut HashMap<MediaId, bool>) -> bool {
        let on = self.proxies_shown();
        let raw = crate::raw_ui::original(self.doc.project(), c).filter(|m| is_raw(m));
        if let Some(raw) = raw.filter(|_| c.kind == ClipKind::Video) {
            // (Each clip has its own.)
            let file = self.media_files.file(raw, self.doc.base_dir()).flatten();
            let shown = |f: &MediaFile| f.proxy || self.raw_stand_in(Some(c), raw, f, on).is_some();
            return file.is_some_and(|f| shown(&f));
        }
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
        let offers = self.raw_offers();
        if !offers.is_empty() {
            ui.horizontal(|ui| {
                ui.label(format!("{} made by the camera beside its RAW files", plural(offers.len(), "proxy", "proxies")));
                let tip = "The monitors show them while proxies are on, for clips in the camera's own look. Exports use the originals.";
                if ui.button("Attach").on_hover_text(tip).clicked() {
                    ask.push(Do::Attach(offers));
                }
            });
        }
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
        let (jobs, paused, held, elsewhere) = {
            let g = self.proxies.shared.lock();
            (g.jobs.clone(), g.paused, g.held, g.elsewhere)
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
            let waits = if elsewhere {
                "Waiting for another Splice to make its proxies"
            } else if held && !paused {
                "Waiting for playback or an export to end"
            } else {
                ""
            };
            if working {
                ui.label(RichText::new(waits).small().color(theme::MUTED));
            }
        });
        if jobs.is_empty() {
            ui.label(RichText::new("Right-click clips or a bin, then Create proxies.").color(theme::MUTED));
        }
        // The rows: a proxy, and below one that was not made the lines of why.
        let mut rows: Vec<(&Job, Option<String>)> = Vec::new();
        for j in &jobs {
            rows.push((j, None));
            if let State::Failed(why) = &j.state {
                let font = egui::TextStyle::Small.resolve(ui.style());
                let width = ui.available_width() - 24.0;
                let lines = ui.painter().layout(why.clone(), font, theme::WARN, width);
                rows.extend(lines.rows.iter().map(|l| (j, Some(l.text()))));
            }
        }
        egui::ScrollArea::vertical().max_height(260.0).auto_shrink([false, true]).show_rows(
            ui,
            ui.spacing().interact_size.y,
            rows.len(),
            |ui, shown| {
                for (n, (j, why)) in rows[shown.clone()].iter().enumerate() {
                    ui.push_id((j.id, shown.start + n), |ui| {
                        ui.horizontal(|ui| match why {
                            None => {
                                let twin = |o: &&Job| o.id != j.id && o.media == j.media;
                                let look = j.raw.as_ref().filter(|_| jobs.iter().any(|o| twin(&o)));
                                job_row(ui, j, look.map(|r| r.words()), ask);
                            }
                            Some(line) => {
                                ui.add_space(8.0);
                                ui.add(egui::Label::new(RichText::new(line).small().color(theme::WARN)).extend());
                            }
                        })
                    });
                }
            },
        );
    }

    /// What the scopes say when the picture they measure is (also) of a proxy: they measure what
    /// the monitor shows, which is proxies only while it plays, or for a missing original.
    pub(crate) fn scopes_proxies(&self) -> Option<&'static str> {
        let (p, t) = (self.doc.project(), self.doc.editor.time);
        let on = self.proxies_shown();
        let (mut media, mut missing) = (Vec::new(), false);
        let mut raws = false;
        for c in p.clips.iter().filter(|c| c.kind == ClipKind::Video && c.start <= t && t < c.end()) {
            if let Some(m) = c.media_id.as_ref().and_then(|m| p.media_by_id(m)) {
                match crate::raw_ui::original(p, c).filter(|m| is_raw(m)) {
                    Some(raw) => {
                        let file = self.media_files.file(raw, self.doc.base_dir()).flatten();
                        raws |= file.as_ref().is_some_and(|f| self.raw_stand_in(Some(c), raw, f, on).is_some());
                        missing |= file.is_some_and(|f| f.proxy);
                    }
                    None => plays(p, m, &mut media, &mut 0),
                }
            }
        }
        let files = media.into_iter().filter_map(|m| self.media_files.file(m, self.doc.base_dir()).flatten());
        let any = files.filter(|f| f.proxy || on && f.has_proxy()).inspect(|f| missing |= f.proxy).count() > 0;
        (any || raws || missing).then_some(if missing {
            "Of a proxy: the original is missing"
        } else {
            "Of the proxies while it plays"
        })
    }
}

fn percent(j: &Job) -> u64 {
    j.progress.0 * 100 / j.progress.1.max(1)
}

/// (`look`: what tells it from the clip's others.)
fn job_row(ui: &mut Ui, j: &Job, look: Option<String>, ask: &mut Vec<Do>) {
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
        State::Failed(_) => {
            if ui.small_button("Try again").clicked() {
                ask.push(Do::Retry(j.id));
            }
            ui.label(RichText::new("Not made:").color(theme::WARN));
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
    if let Some(look) = look {
        ui.add(egui::Label::new(RichText::new(&look).small().color(theme::MUTED)).truncate()).on_hover_text(&look);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn on_windows_proxies_stay_on_the_computer() {
        let settings = Path::new("roaming").join("Splice");
        assert_eq!(usual_folder(&settings, None, "proxies"), settings.join("proxies"));
        assert_eq!(
            usual_folder(&settings, Some(Path::new("local")), "proxies"),
            Path::new("local").join("Splice").join("proxies")
        );
    }

    /// One that waits half made does not get old, so another Splice does not sweep it away.
    #[test]
    fn a_paused_proxy_stays_new() {
        let dir = splice_testmedia::scratch("proxy-paused");
        let original = dir.join("long.mp4");
        splice_testmedia::ffmpeg(&[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=s=1280x720:r=25:d=20",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            original.to_str().unwrap(),
        ]);
        let folder = dir.join("proxies");
        let q = Queue::new(Arc::new(View::new(folder.clone())), &dir);
        let project = crate::document::bench_project(2, Some(&original));
        let job = Job::new(&project.media[0], None, 1, None);
        q.set(|g| {
            add(g, job);
        });
        let until = |what: &str, ok: &dyn Fn() -> bool| {
            let start = Instant::now();
            while !ok() {
                assert!(start.elapsed() < Duration::from_secs(120), "{what}: {:?}", q.jobs());
                std::thread::sleep(Duration::from_millis(2));
            }
        };
        until("begun", &|| q.jobs()[0].progress.0 > 0);
        q.set(|g| g.paused = true);
        assert_eq!(q.jobs()[0].state, State::Working, "half made");
        let part = proxy::part(&folder.join(proxy::name(&original, 1).unwrap()));
        let old = std::time::SystemTime::now() - Duration::from_secs(3600);
        std::fs::File::options().write(true).open(&part).unwrap().set_modified(old).unwrap();
        let age = || std::fs::metadata(&part).unwrap().modified().unwrap().elapsed().unwrap_or_default();
        until("touched", &|| age() < Duration::from_secs(600));
    }

    /// A turn that is over is the next one's, also while a program that is being started still has
    /// the file.
    #[test]
    fn a_turn_that_is_over_is_free() {
        let dir = splice_testmedia::scratch("proxy-turn");
        let copy = || Shared { file: dir.join("proxies.json"), ..Default::default() };
        let (one, other) = (copy(), copy());
        assert!(one.take_turn() && !other.take_turn());
        let file = one.turn.lock().unwrap().as_ref().and_then(|t| Some(t._lock.as_ref()?.0.try_clone().unwrap()));
        assert!(file.is_some(), "files can be locked here");
        one.end_turn();
        assert!(other.take_turn());
    }

    /// A copy of Splice that is asked for a proxy and closes before it has begun.
    fn closing(dir: &Path, name: &str) -> Queue {
        let shared = Shared { file: dir.join("proxies.json"), ..Default::default() };
        let q = Queue { shared: Arc::new(shared), open: false, confirm: false, seen: 0, swaps: 0 };
        let mut media = crate::document::bench_project(2, None).media[0].as_ref().clone();
        media.src = format!("/not there/{name}");
        media.path = None;
        media.name = name.into();
        let job = Job::new(&media, None, 1, None);
        q.set(|g| {
            add(g, job);
        });
        q
    }

    fn until(what: &str, ok: impl Fn() -> bool) {
        let start = Instant::now();
        while !ok() {
            assert!(start.elapsed() < Duration::from_secs(60), "{what}");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn has(q: &Queue, name: &str) -> bool {
        q.jobs().iter().any(|j| j.name == name)
    }

    /// A copy that has nothing to do has started, and looked at what was there then.
    fn idle(dir: &Path) -> Queue {
        let q = Queue::new(Arc::new(View::new(dir.join("proxies"))), dir);
        q.set(|g| g.unsaved = true);
        until("it to start", || !q.shared.lock().unsaved);
        until("it to be idle", || q.shared.turn.lock().unwrap().is_none());
        q
    }

    #[test]
    fn an_idle_copy_takes_over_what_closed_and_killed_ones_left() {
        let dir = splice_testmedia::scratch("proxy-idle");
        std::fs::write(dir.join("proxies-notes.json"), "mine").unwrap();
        let q = idle(&dir);
        // One that waited for its turn.
        drop(closing(&dir, "waited.mp4"));
        until("the list of the one that waited", || has(&q, "waited.mp4"));
        // One that had the turn.
        let had = closing(&dir, "worked.mp4");
        until("the turn", || had.shared.take_turn());
        drop(had);
        until("the list of the one at work", || has(&q, "worked.mp4"));
        // Playing and stopping all the time does not keep it from looking.
        drop(closing(&dir, "later.mp4"));
        until("the list, though it is woken all the time", || {
            q.shared.wake.notify_all();
            has(&q, "later.mp4")
        });
        until("the lists to go", || !dir.join("proxies.json").exists() && q.shared.waiting_lists().is_empty());
        assert!(dir.join("proxies-notes.json").exists(), "it is no list of Splice's");
    }

    /// An unfinished proxy goes once it is old, whoever is open then.
    #[test]
    fn what_a_killed_copy_had_half_made_goes_without_a_restart() {
        let dir = splice_testmedia::scratch("proxy-part");
        let q = idle(&dir);
        let original = dir.join("long.mp4");
        std::fs::write(&original, "a film").unwrap();
        let folder = dir.join("proxies");
        std::fs::create_dir_all(&folder).unwrap();
        let part = folder.join(format!("{}.999999991.{}", proxy::name(&original, 1).unwrap(), proxy::PART));
        std::fs::write(&part, "half").unwrap();
        drop(closing(&dir, "long.mp4"));
        until("its list", || has(&q, "long.mp4"));
        until("it to be idle", || q.shared.turn.lock().unwrap().is_none());
        std::thread::sleep(LOOK_AGAIN * 10);
        assert!(part.exists(), "it may be another computer's, at work");
        let old = std::time::SystemTime::now() - Duration::from_secs(601);
        std::fs::File::options().write(true).open(&part).unwrap().set_modified(old).unwrap();
        until("it to go", || !part.exists());
    }

    /// After the computer slept the unfinished proxy of a copy at work looks old: it stays.
    #[test]
    fn an_idle_copy_deletes_nothing_while_another_is_at_work() {
        let dir = splice_testmedia::scratch("proxy-slept");
        let original = dir.join("long.mp4");
        std::fs::write(&original, "a film").unwrap();
        let folder = dir.join("proxies");
        std::fs::create_dir_all(&folder).unwrap();
        let part = folder.join(format!("{}.999999991.{}", proxy::name(&original, 1).unwrap(), proxy::PART));
        std::fs::write(&part, "half").unwrap();
        // (It has seen it, and looks again and again whether it is old.)
        let q = idle(&dir);
        let at_work = closing(&dir, "long.mp4");
        until("the turn", || at_work.shared.take_turn());
        let old = std::time::SystemTime::now() - Duration::from_secs(1200);
        std::fs::File::options().write(true).open(&part).unwrap().set_modified(old).unwrap();
        for _ in 0..20 {
            std::thread::sleep(LOOK_AGAIN);
            assert!(part.exists(), "it is still being made");
        }
        drop(at_work);
        until("it to go", || !part.exists());
        drop(q);
    }

    /// The list of a killed copy is not written over by one that gets its process number.
    #[test]
    fn a_process_number_used_again_loses_no_list() {
        let dir = splice_testmedia::scratch("proxy-number");
        let killed = closing(&dir, "killed.mp4");
        killed.shared.save();
        let list = killed.shared.waiting_list();
        std::mem::forget(killed);
        // (Another run of the same number.)
        let earlier = dir.join(format!("proxies-{}.json", std::process::id()));
        std::fs::rename(list, &earlier).unwrap();
        drop(closing(&dir, "closed.mp4"));
        assert!(std::fs::read_to_string(&earlier).unwrap().contains("killed.mp4"), "written over");
        let q = idle(&dir);
        until("both lists", || has(&q, "killed.mp4") && has(&q, "closed.mp4"));
        until("the lists to go", || !earlier.exists());
    }

    /// Where files cannot be locked an idle copy leaves the lists alone: the others are at work.
    #[test]
    fn without_locks_an_idle_copy_takes_nothing_over() {
        let dir = splice_testmedia::scratch("proxy-no-locks");
        std::fs::create_dir_all(dir.join("proxies.lock")).unwrap();
        let q = idle(&dir);
        drop(closing(&dir, "waited.mp4"));
        for _ in 0..20 {
            std::thread::sleep(LOOK_AGAIN);
            assert!(!has(&q, "waited.mp4") && q.shared.waiting_lists().len() == 1);
        }
    }
}
