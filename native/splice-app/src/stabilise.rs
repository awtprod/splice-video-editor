//! Stabilisation analyses for the interface, off its thread: one shared
//! `splice_engine::stabilize::Stabilizer` (the program monitor's and the export's engines draw
//! with the same one, so a finished analysis is seen at once), and a worker that starts and
//! cancels analyses, watches the running ones, and works out what the panel shows for a clip.
//!
//! The interface never touches the disk for an analysis (not even to find the clip's file) and
//! never waits for a job: it asks the worker and reads the answer it left (a folded panel asks
//! nothing). Only the worker says which analyses run: one it started, or one the monitor shows
//! being analysed (the engine started it). Each running job's end comes from the job itself (a
//! thread waits on it), never from polling, and every one is reported (the monitor draws again)
//! whatever the worker was doing meanwhile.
//!
//! A settled answer (done, stale, failed, none) is worked out once and kept: asked again only when
//! its job ends, it is analysed again or cancelled, its file is relinked, the clip's file or range
//! changes (another question), or the Stabilization group is opened. Idle, the worker sleeps on
//! its queue and touches no file. What a clip's analysis is:
//!
//! - **Done**: the analysis of this file covers the clip's source range (the one it was made
//!   for, or one containing it: the export accepts it).
//! - **Stale**: it was made for another file at this path (replaced or relinked; the store's
//!   record no longer matches) or a range the clip has left (trimmed past it).
//! - **Failed**, **Running**, **None** (never analysed on this computer).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use splice_engine::stabilize::{self, Stabilizer, Status};

/// What the panel shows for a clip's stabilisation.
#[derive(Clone, Debug, PartialEq)]
pub enum StabiliseState {
    /// Not analysed (or never on this computer).
    None,
    /// The worker has not answered yet.
    Checking,
    Running(f64),
    Done(String),
    /// Made for another file at this path, or a range the clip has left.
    Stale(String),
    Failed(String),
    /// This clip cannot be stabilised (why).
    Ineligible(String),
}

/// One clip's analysis as asked: the analysis id it holds, its media's file names as the
/// project has them (the worker finds the file: the original when not `src`, `path`, `src`,
/// relative ones under the project's folder), the source range it shows now (bits of the
/// seconds).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Ask {
    pub id: String,
    pub names: [Option<String>; 3],
    pub base: Option<PathBuf>,
    pub range: [u64; 2],
}

impl Ask {
    pub fn new(id: &str, m: &splice_model::schema::Media, base: Option<&Path>, (a, b): (f64, f64)) -> Ask {
        let original = m.original_src.clone().filter(|o| !o.is_empty() && *o != m.src);
        Ask {
            id: id.to_string(),
            names: [original, m.path.clone(), Some(m.src.clone())],
            base: base.map(Path::to_path_buf),
            range: [a.to_bits(), b.to_bits()],
        }
    }

    /// The clip's file now (the worker's: looks on disk).
    fn file(&self) -> Option<PathBuf> {
        let [original, path, src] = &self.names;
        crate::document::resolve_names(
            original.as_deref(),
            path.as_deref(),
            src.as_deref().unwrap_or(""),
            self.base.as_deref(),
        )
        .filter(|f| !f.proxy)
        .map(|f| f.path)
    }

    fn range(&self) -> (f64, f64) {
        (f64::from_bits(self.range[0]), f64::from_bits(self.range[1]))
    }
}

enum Job {
    Status(Ask),
    Start {
        path: PathBuf,
        range: (f64, f64),
        id: String,
    },
    Cancel(String),
    /// An analysis the monitor shows running (the engine's own start): report its end.
    Await(String),
    /// A job's end (from the thread waiting on it).
    Ended(String),
    Quit,
}

#[derive(Default)]
struct Shared {
    states: Mutex<HashMap<Ask, StabiliseState>>,
    /// Analyses that could not start (by id).
    failed_starts: Mutex<HashMap<String, String>>,
    /// Analyses the worker started or saw running and has not seen end (only it writes this).
    running: Mutex<HashSet<String>>,
    /// Tests: the worker holds each status question until let go.
    held: Mutex<bool>,
    let_go: Condvar,
    /// Analyses that ended (finished, failed or cancelled) since the interface last looked.
    ended: Mutex<Vec<String>>,
    repaint: Mutex<Option<egui::Context>>,
    /// Status questions answered (the interface asks nothing while the panel is folded).
    answered: AtomicU64,
    /// Calls the worker made that may touch the disk (tests: none while idle).
    disk: AtomicU64,
}

impl Shared {
    fn repaint(&self) {
        if let Ok(r) = self.repaint.lock()
            && let Some(ctx) = r.as_ref()
        {
            ctx.request_repaint();
        }
    }
}

/// The application's analyses and their worker.
pub struct Analyses {
    stabilizer: Arc<Stabilizer>,
    tx: Sender<Job>,
    shared: Arc<Shared>,
    worker: Option<std::thread::JoinHandle<()>>,
    /// When each question was last asked (a running one is asked again now and then).
    asked: HashMap<Ask, std::time::Instant>,
    /// The analyses the monitor shows being analysed, whose ends the worker awaits.
    awaited: HashSet<String>,
}

impl Analyses {
    /// The analyses kept in `store` (a folder made if missing; abandoned partial files a
    /// crash or a full disk left are removed).
    pub fn new(store: PathBuf) -> Analyses {
        let stabilizer = Stabilizer::new(stabilize::Store::new(store.clone()));
        let (tx, rx) = channel();
        let shared = Arc::new(Shared::default());
        let worker = {
            let (st, sh, me) = (stabilizer.clone(), shared.clone(), tx.clone());
            std::thread::Builder::new()
                .name(WORKER.into())
                .spawn(move || {
                    clean_partials(&store, std::time::SystemTime::now());
                    work(&st, &sh, &rx, &me)
                })
                .ok()
        };
        Analyses { stabilizer, tx, shared, worker, asked: HashMap::new(), awaited: HashSet::new() }
    }

    /// The analyses the monitor shows being analysed now: the worker reports each one's end
    /// (asked once per showing).
    pub fn await_ends(&mut self, showing: HashSet<String>) {
        for id in showing.difference(&self.awaited) {
            let _ = self.tx.send(Job::Await(id.clone()));
        }
        self.awaited = showing;
    }

    /// Every settled answer is asked again once (the Stabilization group opened, or a file
    /// relinked); the last answers show until then.
    pub fn refresh(&mut self) {
        self.asked.clear();
    }

    /// How many calls that may touch the disk the worker has made (tests).
    pub fn disk_calls(&self) -> u64 {
        self.shared.disk.load(Ordering::Relaxed)
    }

    /// Tests: hold every status question in the worker until `false` (a start queued behind
    /// one).
    #[doc(hidden)]
    pub fn hold_status(&self, on: bool) {
        if let Ok(mut h) = self.shared.held.lock() {
            *h = on;
        }
        self.shared.let_go.notify_all();
    }

    /// The stabiliser the program monitor's and the export's engines use.
    pub fn stabilizer(&self) -> Arc<Stabilizer> {
        self.stabilizer.clone()
    }

    /// Where the analyses are kept.
    pub fn store(&self) -> &Path {
        self.stabilizer.store().root()
    }

    pub fn set_repaint(&self, ctx: &egui::Context) {
        if let Ok(mut r) = self.shared.repaint.lock()
            && r.is_none()
        {
            *r = Some(ctx.clone());
        }
    }

    /// What the worker last found for `ask`: asked once, and again only while it runs (its
    /// progress, from memory) or after [`Analyses::refresh`]. Never touches the disk.
    pub fn state(&mut self, ask: &Ask) -> StabiliseState {
        if let Some(e) = self.shared.failed_starts.lock().ok().and_then(|f| f.get(&ask.id).cloned()) {
            return StabiliseState::Failed(e);
        }
        let known = self.shared.states.lock().ok().and_then(|s| s.get(ask).cloned());
        let again = match known {
            Some(StabiliseState::Running(_)) => {
                self.asked.get(ask).is_none_or(|t| t.elapsed() >= Duration::from_millis(250))
            }
            _ => !self.asked.contains_key(ask),
        };
        if again {
            self.asked.insert(ask.clone(), std::time::Instant::now());
            let _ = self.tx.send(Job::Status(ask.clone()));
        }
        known.unwrap_or(StabiliseState::Checking)
    }

    /// Starts analysing `path` over `range` as `id` (the worker runs it; the store's checks too).
    pub fn start(&mut self, path: &Path, range: (f64, f64), id: &str) {
        if let Ok(mut f) = self.shared.failed_starts.lock() {
            f.remove(id);
        }
        self.forget(id);
        let _ = self.tx.send(Job::Start { path: path.to_path_buf(), range, id: id.to_string() });
    }

    /// Stops analysis `id` (the worker waits for it).
    pub fn cancel(&mut self, id: &str) {
        self.forget(id);
        let _ = self.tx.send(Job::Cancel(id.to_string()));
    }

    /// Drops the answers about `id` (it is starting again or stopping): asked afresh.
    fn forget(&mut self, id: &str) {
        self.asked.retain(|a, _| a.id != id);
        if let Ok(mut s) = self.shared.states.lock() {
            s.retain(|a, _| a.id != id);
        }
    }

    /// The analyses running now (as the worker last saw them).
    pub fn running(&self) -> Vec<String> {
        self.shared.running.lock().map(|r| r.iter().cloned().collect()).unwrap_or_default()
    }

    /// Analyses that ended since the last call (the monitor draws its frame again).
    pub fn take_ended(&mut self) -> Vec<String> {
        let ended = self.shared.ended.lock().map(|mut e| std::mem::take(&mut *e)).unwrap_or_default();
        // Asked again at once; the last answer shows until then (no flicker to "checking").
        self.asked.retain(|a, _| !ended.contains(&a.id));
        ended
    }

    /// How many status questions the worker has answered (tests).
    pub fn answered(&self) -> u64 {
        self.shared.answered.load(Ordering::Relaxed)
    }
}

impl Drop for Analyses {
    /// Stops every running analysis and waits for the worker (nothing half-written is left).
    fn drop(&mut self) {
        let _ = self.tx.send(Job::Quit);
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
    }
}

/// A partial file whose writer is gone is left alone this long after its last write (the
/// writer's process id may be another computer's on a shared folder, or reused).
const DEAD_WRITER_AFTER: Duration = Duration::from_secs(10 * 60);
/// Where a writer's liveness cannot be checked, a partial file this old is abandoned.
const ABANDONED_AFTER: Duration = Duration::from_secs(24 * 60 * 60);

/// Removes partial analysis files (`<id>/<file>.<pid>-<thread>.part`) that an interrupted
/// write left, and only those: another editor on the same store may be writing one now. One is
/// abandoned when its writer's process is gone (and it was last written a while ago), or, where
/// a process cannot be checked, when it is a day old. Never one a live process owns.
pub(crate) fn clean_partials(store: &Path, now: std::time::SystemTime) {
    let Ok(dirs) = std::fs::read_dir(store) else { return };
    for d in dirs.flatten() {
        let Ok(files) = std::fs::read_dir(d.path()) else { continue };
        for f in files.flatten() {
            let path = f.path();
            if path.extension().is_some_and(|e| e == "part") && abandoned(&path, now) {
                let _ = std::fs::remove_file(&path);
            }
        }
    }
}

/// Whether a partial file is provably abandoned (see [`clean_partials`]).
fn abandoned(path: &Path, now: std::time::SystemTime) -> bool {
    let Some(age) = std::fs::metadata(path).and_then(|m| m.modified()).ok().and_then(|t| now.duration_since(t).ok())
    else {
        return false;
    };
    match writer_pid(path).map(process_alive) {
        Some(Some(true)) => false,
        Some(Some(false)) => age >= DEAD_WRITER_AFTER,
        _ => age >= ABANDONED_AFTER,
    }
}

/// The writer's process id in a partial file's name (`…json.<pid>-ThreadId<n>.part`).
fn writer_pid(path: &Path) -> Option<u32> {
    let name = path.file_name()?.to_str()?.strip_suffix(".part")?;
    let (_, writer) = name.rsplit_once('.')?;
    writer.split('-').next()?.parse().ok()
}

/// Whether process `pid` is running here (`None`: cannot tell on this system).
fn process_alive(pid: u32) -> Option<bool> {
    if pid == std::process::id() {
        return Some(true);
    }
    #[cfg(target_os = "linux")]
    {
        Some(Path::new("/proc").join(pid.to_string()).exists())
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

/// The status worker's thread name (tests find it).
pub const WORKER: &str = "fx-status";

/// Counts a call that may touch the disk (see [`Analyses::disk_calls`]).
fn disk<T>(sh: &Shared, f: impl FnOnce() -> T) -> T {
    sh.disk.fetch_add(1, Ordering::Relaxed);
    f()
}

/// A thread that waits on job `id` itself and reports its end to the worker.
fn await_end(st: &Arc<Stabilizer>, me: &Sender<Job>, id: &str) {
    let (st, me, id) = (st.clone(), me.clone(), id.to_string());
    let spawned = std::thread::Builder::new().name("fx-await".into()).spawn(move || {
        let _ = st.wait(&id);
        let _ = me.send(Job::Ended(id));
    });
    if spawned.is_err() {
        log::warn!("no thread to wait for a stabilisation analysis");
    }
}

fn work(st: &Arc<Stabilizer>, sh: &Shared, rx: &Receiver<Job>, me: &Sender<Job>) {
    // Idle, this sleeps on the queue: nothing is polled.
    while let Ok(job) = rx.recv() {
        match job {
            Job::Status(ask) => {
                if let Ok(mut h) = sh.held.lock() {
                    while *h {
                        h = match sh.let_go.wait(h) {
                            Ok(h) => h,
                            Err(_) => return,
                        };
                    }
                }
                let state = state_of(st, sh, &ask);
                sh.answered.fetch_add(1, Ordering::Relaxed);
                let changed =
                    sh.states.lock().map(|mut s| s.insert(ask, state.clone()) != Some(state)).unwrap_or(false);
                if changed {
                    sh.repaint();
                }
            }
            Job::Start { path, range, id } => match disk(sh, || st.start(&path, range.0, range.1)) {
                Ok(started) if started == id => {
                    // Running from here; its end comes from the job (however soon).
                    let new = sh.running.lock().map(|mut r| r.insert(id.clone())).unwrap_or(false);
                    if new {
                        await_end(st, me, &id);
                    }
                }
                Ok(other) => {
                    // The file changed between the interface naming the analysis and the start.
                    st.cancel(&other);
                    fail_start(sh, &id, stabilize::OTHER_FILE.into());
                }
                Err(e) => fail_start(sh, &id, e),
            },
            Job::Cancel(id) => {
                disk(sh, || st.cancel(&id));
            }
            Job::Await(id) => {
                let new = sh.running.lock().map(|mut r| r.insert(id.clone())).unwrap_or(false);
                if new {
                    await_end(st, me, &id);
                }
            }
            Job::Ended(id) => {
                if let Ok(mut r) = sh.running.lock() {
                    r.remove(&id);
                }
                if let Ok(mut e) = sh.ended.lock() {
                    e.push(id);
                }
                sh.repaint();
            }
            Job::Quit => {
                let running: Vec<String> = sh.running.lock().map(|r| r.iter().cloned().collect()).unwrap_or_default();
                for id in running {
                    st.cancel(&id);
                }
                return;
            }
        }
    }
}

fn fail_start(sh: &Shared, id: &str, e: String) {
    if let Ok(mut f) = sh.failed_starts.lock() {
        f.insert(id.to_string(), e);
    }
    if let Ok(mut e) = sh.ended.lock() {
        e.push(id.to_string());
    }
    sh.repaint();
}

/// How close an analysed range's ends must be to count as covering a clip's (the engine's
/// tolerance).
const RANGE_SLACK: f64 = 0.02;

/// What a clip's analysis is now (the worker's: reads the store and the file).
fn state_of(st: &Stabilizer, sh: &Shared, ask: &Ask) -> StabiliseState {
    let (a, b) = ask.range();
    // A job the worker knows is running answers from memory (its progress); anything else
    // reads the store and finds the file, once (the answer is kept).
    let running = sh.running.lock().is_ok_and(|r| r.contains(&ask.id));
    if running && let Status::Running { progress } = st.status(&ask.id) {
        return StabiliseState::Running(progress);
    }
    sh.disk.fetch_add(1, Ordering::Relaxed);
    let status = st.status(&ask.id);
    let Some(path) = ask.file() else {
        return StabiliseState::Failed("This clip's media is offline.".into());
    };
    match status {
        Status::Running { progress } => StabiliseState::Running(progress),
        Status::Done { frames, source, shake, .. } => {
            // The record's file is the file at its path (the store checked); is it the clip's
            // file, and does its range cover the clip's?
            let now = stabilize::FileIdentity::of(&path).ok().map(|f| stabilize::analysis_id(&f, a, b));
            let covers = source[0] <= a + RANGE_SLACK && source[1] >= b - RANGE_SLACK;
            if now.as_deref() == Some(ask.id.as_str()) || (covers && same_file(st, &ask.id, &path)) {
                let mut t = format!("Analyzed {frames} frames");
                if shake.is_finite() {
                    t.push_str(&format!(" · measured shake {shake:.1} px/frame"));
                }
                t.push('.');
                StabiliseState::Done(t)
            } else if covers {
                StabiliseState::Stale("The clip's file changed since it was analyzed: analyze it again.".into())
            } else {
                StabiliseState::Stale("The clip was trimmed past what was analyzed: analyze it again.".into())
            }
        }
        Status::Failed(e) if e == stabilize::OTHER_FILE => StabiliseState::Stale(source_changed()),
        Status::Failed(e) => StabiliseState::Failed(e),
        Status::Cancelled => StabiliseState::Failed(stabilize::CANCELLED.to_string() + "."),
        Status::Unknown => {
            // A record is there but the store refused it: its file is not the one at its path
            // any more (replaced or edited in place).
            let record = st.store().root().join(&ask.id);
            if record.is_dir() && std::fs::read_dir(&record).is_ok_and(|mut d| d.next().is_some()) {
                StabiliseState::Stale(source_changed())
            } else {
                StabiliseState::None
            }
        }
    }
}

fn source_changed() -> String {
    "The clip's source changed since it was analyzed: analyze it again.".into()
}

/// Whether the analysis `id` was made from the file at `path` now (its record's identity).
fn same_file(st: &Stabilizer, id: &str, path: &Path) -> bool {
    let Ok(Some(m)) = st.store().load(id) else { return false };
    stabilize::FileIdentity::of(path).is_ok_and(|now| now == m.file)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::SystemTime;

    fn store(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("splice-parts-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("0123456789abcdef0123456789abcdef")).unwrap();
        d
    }

    fn part(store: &Path, name: &str) -> PathBuf {
        let p = store.join("0123456789abcdef0123456789abcdef").join(name);
        std::fs::write(&p, b"{").unwrap();
        p
    }

    /// The engine's motion file (`splice_engine::stabilize`'s name for it).
    const MOTION: &str = "native-motion.json";

    fn written_by(pid: u32) -> String {
        // `splice_engine::stabilize::Store::save`'s name for it.
        format!("{MOTION}.{pid}-ThreadId7.part")
    }

    const HOUR: Duration = Duration::from_secs(3600);

    #[test]
    fn startup_cleanup_never_removes_a_part_a_live_writer_owns() {
        // Another editor on the same store was writing one when this one opened: it once lost
        // its file (its rename then failed). Here: this process's own part, days old.
        let s = store("live");
        let mine = part(&s, &written_by(std::process::id()));
        let other = s.join("0123456789abcdef0123456789abcdef").join(MOTION);
        std::fs::write(&other, b"{}").unwrap();
        clean_partials(&s, SystemTime::now() + 72 * HOUR);
        assert!(mine.exists(), "a live writer's part was removed");
        assert!(other.exists(), "a finished file was removed");
        let _ = std::fs::remove_dir_all(&s);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn startup_cleanup_removes_a_part_once_its_writing_process_is_gone_and_a_while_after() {
        // Another live process writing (a second editor): kept however old; gone: kept for ten
        // minutes after its last write, then removed.
        let s = store("other");
        let mut child = std::process::Command::new("sleep").arg("30").spawn().unwrap();
        let theirs = part(&s, &written_by(child.id()));
        clean_partials(&s, SystemTime::now() + 72 * HOUR);
        assert!(theirs.exists(), "another live editor's part was removed");
        child.kill().unwrap();
        child.wait().unwrap();
        clean_partials(&s, SystemTime::now() + Duration::from_secs(60));
        assert!(theirs.exists(), "removed a minute after its last write");
        clean_partials(&s, SystemTime::now() + HOUR);
        assert!(!theirs.exists(), "an abandoned part stays");
        let _ = std::fs::remove_dir_all(&s);
    }

    #[test]
    fn startup_cleanup_keeps_a_part_it_cannot_place_until_it_is_a_day_old() {
        let s = store("unnamed");
        let odd = part(&s, "something.part");
        clean_partials(&s, SystemTime::now() + 2 * HOUR);
        assert!(odd.exists());
        clean_partials(&s, SystemTime::now() + 25 * HOUR);
        assert!(!odd.exists());
        let _ = std::fs::remove_dir_all(&s);
    }

    #[test]
    fn a_writer_s_process_id_is_read_from_its_part_s_name() {
        let p = Path::new("/x").join(written_by(4242));
        assert_eq!(writer_pid(&p), Some(4242));
        assert_eq!(writer_pid(Path::new("/x/native-motion.json.part")), None);
        // The engine's names before it dropped the brackets.
        assert_eq!(writer_pid(Path::new("/x/native-motion.json.99-ThreadId(3).part")), Some(99));
    }
}
