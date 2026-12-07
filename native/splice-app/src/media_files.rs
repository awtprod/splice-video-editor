//! Where each media item's file is, found off the interface thread. The bins draw every visible
//! row each frame, and finding a file is a look at the disk (slow on a share, or a drive that is
//! asleep), so they read this cache instead: a worker finds the files and keeps the answers, keyed
//! by the item's file names and the project's folder. A row asked about is looked at again every
//! few seconds while it shows (a drive unplugged turns its rows offline), and every answer is
//! asked again when a file is relinked. The interface thread never touches the disk here.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::document::MediaFile;

/// How often a row that shows is looked at again.
pub const RECHECK: Duration = Duration::from_secs(3);

/// A media item's file names (its original when not `src`, `path`, `src`) and the project's
/// folder: what finding its file depends on.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Names {
    names: [Option<String>; 3],
    base: Option<PathBuf>,
}

impl Names {
    pub fn of(m: &splice_model::schema::Media, base: Option<&Path>) -> Names {
        let original = m.original_src.clone().filter(|o| !o.is_empty() && *o != m.src);
        Names { names: [original, m.path.clone(), Some(m.src.clone())], base: base.map(Path::to_path_buf) }
    }

    /// The file now (looks at the disk).
    pub fn resolve(&self) -> Option<MediaFile> {
        let [original, path, src] = &self.names;
        crate::document::resolve_names(
            original.as_deref(),
            path.as_deref(),
            src.as_deref().unwrap_or(""),
            self.base.as_deref(),
        )
    }
}

#[derive(Default)]
struct Shared {
    found: Mutex<HashMap<Names, Option<MediaFile>>>,
    repaint: Mutex<Option<egui::Context>>,
}

/// The cache and its worker.
pub struct MediaFiles {
    tx: Sender<Option<Names>>,
    shared: Arc<Shared>,
    worker: Option<std::thread::JoinHandle<()>>,
    /// When each item was last asked about.
    asked: HashMap<Names, Instant>,
}

impl Default for MediaFiles {
    fn default() -> Self {
        Self::new()
    }
}

impl MediaFiles {
    pub fn new() -> MediaFiles {
        let (tx, rx) = channel();
        let shared = Arc::new(Shared::default());
        let sh = shared.clone();
        let worker = std::thread::Builder::new().name("media-files".into()).spawn(move || work(&sh, &rx)).ok();
        MediaFiles { tx, shared, worker, asked: HashMap::new() }
    }

    pub fn set_repaint(&self, ctx: &egui::Context) {
        if let Ok(mut r) = self.shared.repaint.lock()
            && r.is_none()
        {
            *r = Some(ctx.clone());
        }
    }

    /// Where `m`'s file is, as last found: `None` while not known yet. Asks the worker the first
    /// time and every [`RECHECK`] after. Never touches the disk.
    pub fn file(&mut self, m: &splice_model::schema::Media, base: Option<&Path>) -> Option<Option<MediaFile>> {
        let key = Names::of(m, base);
        let known = self.shared.found.lock().ok().and_then(|f| f.get(&key).cloned());
        if self.asked.get(&key).is_none_or(|t| t.elapsed() >= RECHECK) {
            self.asked.insert(key.clone(), Instant::now());
            let _ = self.tx.send(Some(key));
        }
        known
    }

    /// Every answer is asked again (a file relinked); the last ones show until then.
    pub fn refresh(&mut self) {
        self.asked.clear();
    }
}

impl Drop for MediaFiles {
    fn drop(&mut self) {
        let _ = self.tx.send(None);
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
    }
}

fn work(sh: &Shared, rx: &Receiver<Option<Names>>) {
    while let Ok(Some(key)) = rx.recv() {
        let file = key.resolve();
        let changed = sh.found.lock().map(|mut f| f.insert(key, file.clone()) != Some(file)).unwrap_or(false);
        if changed
            && let Ok(r) = sh.repaint.lock()
            && let Some(ctx) = r.as_ref()
        {
            ctx.request_repaint();
        }
    }
}
