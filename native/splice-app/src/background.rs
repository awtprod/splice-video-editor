//! Work the interface thread hands off besides writes (those go through [`crate::writer`]):
//! folder listings for import and relink. Each job runs on its own thread
//! with a snapshot (a `ValidProject` is a shared, immutable state, so taking one is free) and
//! reports back through a channel the interface drains every frame. Results carry the document
//! generation they were started for, so work for a closed document is ignored.

use crate::drops::{Sequence, Target};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

/// What a folder listing is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Listing {
    Import,
    Relink,
}

/// A finished job.
pub enum Done {
    /// The media files found in a folder (and its subfolders).
    Listed { generation: u64, purpose: Listing, dir: PathBuf, files: Vec<PathBuf> },
    /// The media files in what was dropped on the window, and how many files are something else.
    Dropped { generation: u64, files: Vec<PathBuf>, others: usize, target: Target, on: Sequence },
}

/// The job runner.
pub struct Background {
    tx: Sender<Done>,
    rx: Receiver<Done>,
    /// Jobs started and not yet drained.
    pub pending: usize,
}

impl Default for Background {
    fn default() -> Background {
        let (tx, rx) = channel();
        Background { tx, rx, pending: 0 }
    }
}

impl Background {
    /// Runs `job` on a new thread.
    pub fn spawn(&mut self, name: &str, job: impl FnOnce() -> Done + Send + 'static) {
        let tx = self.tx.clone();
        let started = std::thread::Builder::new().name(format!("splice-{name}")).spawn(move || {
            let _ = tx.send(job());
        });
        if started.is_ok() {
            self.pending += 1;
        } else {
            log::error!("could not start a {name} thread");
        }
    }

    /// Finished jobs, without waiting.
    pub fn drain(&mut self) -> Vec<Done> {
        let out: Vec<Done> = self.rx.try_iter().collect();
        self.pending = self.pending.saturating_sub(out.len());
        out
    }

    /// Waits up to `timeout` for one job (tests, and the final save at exit).
    pub fn wait(&mut self, timeout: Duration) -> Option<Done> {
        let deadline = Instant::now() + timeout;
        let r = self.rx.recv_timeout(deadline.saturating_duration_since(Instant::now())).ok();
        if r.is_some() {
            self.pending = self.pending.saturating_sub(1);
        }
        r
    }
}
