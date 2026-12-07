//! Stabilisation analyses for the interface, off its thread: one shared
//! `splice_engine::stabilize::Stabilizer` (the program monitor's and the export's engines draw
//! with the same one, so a finished analysis is seen at once), and a worker that starts and
//! cancels analyses, watches the running ones, and works out what the panel shows for a clip.
//!
//! The interface never reads an analysis from disk or waits for a job: it asks the worker and
//! reads the answer it left (a folded panel asks nothing). What a clip's analysis is:
//!
//! - **Done**: the analysis of this file covers the clip's source range (the one it was made
//!   for, or one containing it: the export accepts it).
//! - **Stale**: it was made for another file at this path (replaced or relinked; the store's
//!   record no longer matches) or a range the clip has left (trimmed past it).
//! - **Failed**, **Running**, **None** (never analysed on this computer).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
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

/// One clip's analysis as asked: the analysis id it holds, the file it reads now, the source
/// range it shows now (bits of the seconds).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Ask {
    pub id: String,
    pub path: PathBuf,
    pub range: [u64; 2],
}

impl Ask {
    pub fn new(id: &str, path: &Path, (a, b): (f64, f64)) -> Ask {
        Ask { id: id.to_string(), path: path.to_path_buf(), range: [a.to_bits(), b.to_bits()] }
    }

    fn range(&self) -> (f64, f64) {
        (f64::from_bits(self.range[0]), f64::from_bits(self.range[1]))
    }
}

enum Job {
    Status(Ask),
    Start { path: PathBuf, range: (f64, f64), id: String },
    Cancel(String),
    Quit,
}

#[derive(Default)]
struct Shared {
    states: Mutex<HashMap<Ask, StabiliseState>>,
    /// Analyses that could not start (by id).
    failed_starts: Mutex<HashMap<String, String>>,
    /// Analyses started here and not yet ended.
    running: Mutex<HashSet<String>>,
    /// Analyses that ended (finished, failed or cancelled) since the interface last looked.
    ended: Mutex<Vec<String>>,
    repaint: Mutex<Option<egui::Context>>,
    /// Status questions answered (the interface asks nothing while the panel is folded).
    answered: AtomicU64,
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
    /// When each question was last asked (the interface asks again now and then).
    asked: HashMap<Ask, std::time::Instant>,
}

impl Analyses {
    /// The analyses kept in `store` (a folder made if missing; abandoned partial files a
    /// crash or a full disk left are removed).
    pub fn new(store: PathBuf) -> Analyses {
        clean_partials(&store);
        let stabilizer = Stabilizer::new(stabilize::Store::new(store));
        let (tx, rx) = channel();
        let shared = Arc::new(Shared::default());
        let worker = {
            let (st, sh) = (stabilizer.clone(), shared.clone());
            std::thread::Builder::new().name("splice-stabilize-status".into()).spawn(move || work(&st, &sh, &rx)).ok()
        };
        Analyses { stabilizer, tx, shared, worker, asked: HashMap::new() }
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

    /// What the worker last found for `ask` (asking again when the answer is old). Never
    /// touches the disk.
    pub fn state(&mut self, ask: &Ask) -> StabiliseState {
        if let Some(e) = self.shared.failed_starts.lock().ok().and_then(|f| f.get(&ask.id).cloned()) {
            return StabiliseState::Failed(e);
        }
        let known = self.shared.states.lock().ok().and_then(|s| s.get(ask).cloned());
        let every = match known {
            Some(StabiliseState::Running(_)) | None => Duration::from_millis(250),
            _ => Duration::from_secs(2),
        };
        if self.asked.get(ask).is_none_or(|t| t.elapsed() >= every) {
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
        if let Ok(mut r) = self.shared.running.lock() {
            r.insert(id.to_string());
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

    /// The analyses running now.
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

/// Removes partial analysis files left by an interrupted write (`<id>/*.part`).
fn clean_partials(store: &Path) {
    let Ok(dirs) = std::fs::read_dir(store) else { return };
    for d in dirs.flatten() {
        let Ok(files) = std::fs::read_dir(d.path()) else { continue };
        for f in files.flatten() {
            if f.path().extension().is_some_and(|e| e == "part") {
                let _ = std::fs::remove_file(f.path());
            }
        }
    }
}

fn work(st: &Arc<Stabilizer>, sh: &Shared, rx: &Receiver<Job>) {
    loop {
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(Job::Status(ask)) => {
                let state = state_of(st, &ask);
                sh.answered.fetch_add(1, Ordering::Relaxed);
                let changed =
                    sh.states.lock().map(|mut s| s.insert(ask, state.clone()) != Some(state)).unwrap_or(false);
                if changed {
                    sh.repaint();
                }
            }
            Ok(Job::Start { path, range, id }) => match st.start(&path, range.0, range.1) {
                Ok(started) if started == id => {}
                Ok(other) => {
                    // The file changed between the interface naming the analysis and the start.
                    st.cancel(&other);
                    fail_start(sh, &id, stabilize::OTHER_FILE.into());
                }
                Err(e) => fail_start(sh, &id, e),
            },
            Ok(Job::Cancel(id)) => {
                st.cancel(&id);
            }
            Ok(Job::Quit) | Err(RecvTimeoutError::Disconnected) => {
                let running: Vec<String> = sh.running.lock().map(|r| r.iter().cloned().collect()).unwrap_or_default();
                for id in running {
                    st.cancel(&id);
                }
                return;
            }
            Err(RecvTimeoutError::Timeout) => {}
        }
        // The running analyses that ended (a running one costs nothing to ask).
        let running: Vec<String> = sh.running.lock().map(|r| r.iter().cloned().collect()).unwrap_or_default();
        let mut ended = Vec::new();
        for id in running {
            if !matches!(st.status(&id), Status::Running { .. }) {
                ended.push(id);
            }
        }
        if !ended.is_empty() {
            if let Ok(mut r) = sh.running.lock() {
                for id in &ended {
                    r.remove(id);
                }
            }
            if let Ok(mut e) = sh.ended.lock() {
                e.extend(ended);
            }
            sh.repaint();
        }
    }
}

fn fail_start(sh: &Shared, id: &str, e: String) {
    if let Ok(mut f) = sh.failed_starts.lock() {
        f.insert(id.to_string(), e);
    }
    if let Ok(mut r) = sh.running.lock() {
        r.remove(id);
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
fn state_of(st: &Stabilizer, ask: &Ask) -> StabiliseState {
    let (a, b) = ask.range();
    match st.status(&ask.id) {
        Status::Running { progress } => StabiliseState::Running(progress),
        Status::Done { frames, source, shake, .. } => {
            // The record's file is the file at its path (the store checked); is it the clip's
            // file, and does its range cover the clip's?
            let now = stabilize::FileIdentity::of(&ask.path).ok().map(|f| stabilize::analysis_id(&f, a, b));
            let covers = source[0] <= a + RANGE_SLACK && source[1] >= b - RANGE_SLACK;
            if now.as_deref() == Some(ask.id.as_str()) || (covers && same_file(st, &ask.id, &ask.path)) {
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
