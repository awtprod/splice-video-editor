//! Where each media item's file is, found off the interface thread. The bins draw every visible
//! row each frame, and finding a file is a look at the disk (slow on a share, or a drive that is
//! asleep), so they read this cache instead: a worker finds the files and keeps the answers, keyed
//! by the item's file names and the project's folder.
//!
//! The worker keeps its own time: every [`RECHECK`] it looks again at the rows the bins showed
//! last, and asks for a repaint when one changes (a file removed or put back shows while the
//! editor is idle, with no input). Each file is asked about once at a time, never queued twice.
//! Closing does not wait for a look at a slow or vanished share: the worker is told to stop and
//! left to end on its own. The interface thread never touches the disk here.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::document::MediaFile;
use crate::proxies::View;

/// How often the rows shown are looked at again.
pub const RECHECK: Duration = Duration::from_secs(3);

/// A media item's file names (its original when not `src`, `path`, `src`) and the project's
/// folder: what finding its file depends on.
#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct Names {
    names: [Option<String>; 3],
    base: Option<PathBuf>,
    /// Camera RAW: its proxies are found by their look ([`crate::raw_proxies`]).
    #[serde(default)]
    raw: bool,
    /// The proxy attached to it.
    #[serde(default)]
    attached: Option<crate::raw_attached::Attachment>,
}

impl Names {
    pub fn of(m: &splice_model::schema::Media, base: Option<&Path>) -> Names {
        let original = crate::document::original_name(m).map(str::to_owned);
        Names {
            names: [original, m.path.clone(), Some(m.src.clone())],
            base: base.map(Path::to_path_buf),
            raw: crate::raw_proxies::is_raw(m),
            attached: crate::raw_attached::Attachment::of(m),
        }
    }

    /// The same whatever is attached to the item: what its file is told by.
    pub fn of_file(m: &splice_model::schema::Media, base: Option<&Path>) -> Names {
        Names { attached: None, ..Names::of(m, base) }
    }

    /// With this one attached.
    pub(crate) fn with_attached(&self, a: crate::raw_attached::Attachment) -> Names {
        Names { attached: Some(a), ..self.clone() }
    }

    pub(crate) fn raw(&self) -> bool {
        self.raw
    }

    pub(crate) fn attached(&self) -> Option<&crate::raw_attached::Attachment> {
        self.attached.as_ref()
    }

    pub(crate) fn base(&self) -> Option<&Path> {
        self.base.as_deref()
    }

    /// The names the original goes by.
    pub(crate) fn originals(&self) -> impl Iterator<Item = &str> {
        let [original, path, src] = &self.names;
        original.as_deref().or(src.as_deref()).into_iter().chain(path.as_deref())
    }

    /// The file, without a look for proxies.
    pub(crate) fn file(&self) -> Option<MediaFile> {
        let [original, path, src] = &self.names;
        let src = src.as_deref().unwrap_or("");
        crate::document::resolve_names(original.as_deref(), path.as_deref(), src, self.base())
    }

    /// The file now, and its proxy (looks at the disk).
    pub fn resolve(&self, proxies: &View) -> Option<MediaFile> {
        proxies.find_names(self)
    }
}

#[derive(Default)]
struct Shared {
    proxies: Arc<View>,
    found: Mutex<HashMap<Names, Option<MediaFile>>>,
    /// The rows the bins showed last (looked at again every [`RECHECK`]).
    shown: Mutex<HashSet<Names>>,
    repaint: Mutex<Option<egui::Context>>,
    stop: AtomicBool,
    /// Repaints asked for because a row changed (tests).
    repaints: AtomicU64,
    /// Rows whose file is another than it was (found, gone, or its proxy no longer of it).
    swaps: AtomicU64,
    /// Tests: each look at the disk takes this long first (a slow share), microseconds.
    delay_us: AtomicU64,
    /// Bumped by [`MediaFiles::refresh`]: every row shown is looked at again.
    refresh: AtomicU64,
}

/// The cache and its worker.
pub struct MediaFiles {
    /// Wakes the worker (new rows shown, or every answer to be asked again).
    tx: Sender<()>,
    shared: Arc<Shared>,
    /// The rows asked about since [`MediaFiles::end_frame`] last ran (this frame's).
    this_frame: RefCell<HashSet<Names>>,
    /// The rows published to the worker.
    published: HashSet<Names>,
}

impl Default for MediaFiles {
    fn default() -> Self {
        Self::new()
    }
}

impl MediaFiles {
    pub fn new() -> MediaFiles {
        MediaFiles::with(Default::default())
    }

    /// One that finds the items' proxies too.
    pub fn with(proxies: Arc<View>) -> MediaFiles {
        let (tx, rx) = channel();
        let shared = Arc::new(Shared { proxies, ..Default::default() });
        let sh = shared.clone();
        // Never joined: closing must not wait for a look at a slow share (see `Drop`).
        let _ = std::thread::Builder::new().name("media-files".into()).spawn(move || work(&sh, &rx));
        MediaFiles { tx, shared, this_frame: Default::default(), published: HashSet::new() }
    }

    pub fn set_repaint(&self, ctx: &egui::Context) {
        if let Ok(mut r) = self.shared.repaint.lock()
            && r.is_none()
        {
            *r = Some(ctx.clone());
        }
    }

    /// Where `m`'s file is, as last found: `None` while not known yet. The row counts as shown
    /// (see [`MediaFiles::end_frame`]). Never touches the disk.
    pub fn file(&self, m: &splice_model::schema::Media, base: Option<&Path>) -> Option<Option<MediaFile>> {
        let key = Names::of(m, base);
        let known = self.peek_names(&key);
        self.this_frame.borrow_mut().insert(key);
        known
    }

    /// As [`MediaFiles::file`] without counting the row as shown.
    pub fn peek(&self, m: &splice_model::schema::Media, base: Option<&Path>) -> Option<Option<MediaFile>> {
        self.peek_names(&Names::of(m, base))
    }

    fn peek_names(&self, key: &Names) -> Option<Option<MediaFile>> {
        self.shared.found.lock().ok().and_then(|f| f.get(key).cloned())
    }

    /// The bins and the timeline have drawn: when the items shown changed, the worker is told
    /// (and looks at new ones at once).
    pub fn end_frame(&mut self) {
        let now = self.this_frame.take();
        if now != self.published {
            if let Ok(mut s) = self.shared.shown.lock() {
                s.clone_from(&now);
            }
            self.published = now;
            let _ = self.tx.send(());
        }
    }

    /// Every answer is asked again (a file relinked); the last ones show until then.
    pub fn refresh(&mut self) {
        self.shared.refresh.fetch_add(1, Ordering::Relaxed);
        let _ = self.tx.send(());
    }

    /// Repaints the worker asked for because a row changed (tests).
    pub fn repaints(&self) -> u64 {
        self.shared.repaints.load(Ordering::Relaxed)
    }

    /// How often a row's file, once known, turned into another or none: the monitors draw again.
    pub fn swaps(&self) -> u64 {
        self.shared.swaps.load(Ordering::Relaxed)
    }

    /// Tests: each look at the disk first waits `delay` (a slow share).
    #[doc(hidden)]
    pub fn delay_checks(&self, delay: Duration) {
        self.shared.delay_us.store(delay.as_micros() as u64, Ordering::Relaxed);
    }
}

impl Drop for MediaFiles {
    /// Tells the worker to stop and returns at once: a look at the disk in progress (a slow or
    /// vanished share) ends on its own, and no other is started.
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        let _ = self.tx.send(());
    }
}

fn work(sh: &Shared, rx: &Receiver<()>) {
    // When each row was last looked at.
    let mut checked: HashMap<Names, Instant> = HashMap::new();
    let mut refreshed = sh.refresh.load(Ordering::Relaxed);
    loop {
        if sh.stop.load(Ordering::Acquire) {
            return;
        }
        let r = sh.refresh.load(Ordering::Relaxed);
        if r != refreshed {
            refreshed = r;
            checked.clear();
        }
        let shown: Vec<Names> = sh.shown.lock().map(|s| s.iter().cloned().collect()).unwrap_or_default();
        checked.retain(|k, _| shown.contains(k));
        let mut next = RECHECK;
        for key in shown {
            if sh.stop.load(Ordering::Acquire) {
                return;
            }
            let due = checked.get(&key).map_or(Duration::ZERO, |t| RECHECK.saturating_sub(t.elapsed()));
            if !due.is_zero() {
                next = next.min(due);
                continue;
            }
            let delay = sh.delay_us.load(Ordering::Relaxed);
            if delay > 0 {
                std::thread::sleep(Duration::from_micros(delay));
                if sh.stop.load(Ordering::Acquire) {
                    return;
                }
            }
            let mut file = key.resolve(&sh.proxies);
            if let Some(f) = file.as_mut().filter(|f| !f.proxy)
                && let Some(raw) = &mut f.raw
            {
                raw.version = sh.proxies.raw_version(&splice_model::paths::plain(&f.path));
            }
            checked.insert(key.clone(), Instant::now());
            let before = sh.found.lock().map(|mut f| f.insert(key, file.clone())).unwrap_or(None);
            if before.as_ref() != Some(&file) {
                sh.swaps.fetch_add(u64::from(before.is_some()), Ordering::Relaxed);
                sh.repaints.fetch_add(1, Ordering::Relaxed);
                if let Ok(r) = sh.repaint.lock()
                    && let Some(ctx) = r.as_ref()
                {
                    ctx.request_repaint();
                }
            }
        }
        match rx.recv_timeout(next) {
            Ok(()) | Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}
