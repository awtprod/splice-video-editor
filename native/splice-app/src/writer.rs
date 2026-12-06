//! The document's writer: one thread per open document that performs every write of it,
//! manual saves and autosaves alike, in the order they were asked for.
//!
//! * Every job carries the document *generation* of its snapshot: a number that increases
//!   with each snapshot the interface takes, so a higher generation is always a newer state.
//! * Jobs queued for the same destination are coalesced, and a job older than the last one
//!   written to its destination is dropped: newest wins, an older state is never published
//!   over a newer one.
//! * Each write goes to its own temporary file in the destination's folder (unique per job),
//!   is synced, then renamed over the destination; on Unix the folder is synced after the
//!   rename. Two writes can never share a temporary file.
//! * After a manual save is renamed into place, the writer records the saved generation next to
//!   the document's recovery files and deletes recovery files that are not newer. Because the
//!   same thread writes autosaves, an autosave queued before a save has been published (and is
//!   then removed) by the time the save completes; one queued after it is newer and is kept.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use splice_model::ValidProject;
use splice_model::migrate::save_native;

use crate::dialogs::Then;
use crate::document::Recovery;
use crate::prefs::{WriteHook, WriteStage};

/// What a job writes.
pub enum JobKind {
    /// The project file; `then` continues an unsaved-changes prompt once it is written.
    Save {
        then: Option<Then>,
        /// Recovery files (autosaves and their markers) to delete when no newer than this save.
        recovery: Vec<PathBuf>,
        /// Where to record the saved generation (read at startup to ignore stale recoveries).
        record: PathBuf,
    },
    /// The recovery file, with its marker.
    Autosave { marker: Recovery },
}

/// One write.
pub struct WriteJob {
    pub kind: JobKind,
    pub path: PathBuf,
    pub generation: u64,
    pub project: ValidProject,
}

/// A finished (or superseded) write.
pub enum WriteDone {
    Saved {
        path: PathBuf,
        generation: u64,
        project: ValidProject,
        result: Result<(), String>,
        then: Option<Then>,
    },
    Autosaved {
        generation: u64,
        result: Result<(), String>,
    },
    /// A newer job for the same destination made this one unnecessary.
    Superseded {
        generation: u64,
    },
}

/// The writer thread of one document.
pub struct Writer {
    tx: Option<Sender<WriteJob>>,
    rx: Receiver<WriteDone>,
    /// Jobs sent and not yet reported back.
    pub pending: usize,
}

/// The saved generation of a document, recorded beside its recovery files.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct SavedRecord {
    pub session: String,
    pub generation: u64,
}

impl Writer {
    /// Starts the thread. `hook` holds writes at chosen points (tests).
    pub fn new(hook: Option<WriteHook>) -> Writer {
        let (tx, jobs) = channel::<WriteJob>();
        let (done_tx, rx) = channel::<WriteDone>();
        let spawned = std::thread::Builder::new().name("splice-writer".into()).spawn(move || run(jobs, done_tx, hook));
        if let Err(e) = spawned {
            log::error!("could not start the project writer: {e}");
        }
        Writer { tx: Some(tx), rx, pending: 0 }
    }

    /// Queues a write.
    pub fn send(&mut self, job: WriteJob) {
        let sent = self.tx.as_ref().is_some_and(|tx| tx.send(job).is_ok());
        if sent {
            self.pending += 1;
        } else {
            log::error!("the project writer has stopped");
        }
    }

    /// Finished writes, without waiting.
    pub fn drain(&mut self) -> Vec<WriteDone> {
        let out: Vec<WriteDone> = self.rx.try_iter().collect();
        self.pending = self.pending.saturating_sub(out.len());
        out
    }

    /// Waits up to `timeout` for one finished write.
    pub fn wait(&mut self, timeout: Duration) -> Option<WriteDone> {
        let r = self.rx.recv_timeout(timeout).ok();
        if r.is_some() {
            self.pending = self.pending.saturating_sub(1);
        }
        r
    }
}

impl Drop for Writer {
    /// Closing the queue lets the thread finish what was asked of it, then end: a document
    /// replaced while a save is being written still gets that save.
    fn drop(&mut self) {
        self.tx = None;
    }
}

fn run(jobs: Receiver<WriteJob>, done: Sender<WriteDone>, hook: Option<WriteHook>) {
    let mut last: HashMap<PathBuf, u64> = HashMap::new();
    while let Ok(first) = jobs.recv() {
        // Take everything queued now; keep the newest job per destination, carrying the
        // continuation of a superseded save forward to the save that replaces it.
        let mut batch = vec![first];
        batch.extend(jobs.try_iter());
        batch.sort_by_key(|j| j.generation);
        let mut newest: HashMap<PathBuf, u64> = HashMap::new();
        for j in &batch {
            newest.insert(j.path.clone(), j.generation);
        }
        let mut carried: HashMap<PathBuf, Then> = HashMap::new();
        for job in batch {
            let superseded = newest.get(&job.path).is_some_and(|g| *g > job.generation)
                || last.get(&job.path).is_some_and(|g| *g >= job.generation);
            if superseded {
                // Report it so the interface's count stays right; its result is the newer job's.
                if let JobKind::Save { then: Some(t), .. } = job.kind {
                    carried.insert(job.path.clone(), t);
                }
                let _ = done.send(WriteDone::Superseded { generation: job.generation });
                continue;
            }
            let bytes = save_native(&job.project);
            let result = write_file(&job.path, bytes.as_bytes(), job.generation, hook.as_ref());
            match job.kind {
                JobKind::Save { then, recovery, record } => {
                    if result.is_ok() {
                        last.insert(job.path.clone(), job.generation);
                        let rec = SavedRecord {
                            session: crate::document::session_id().to_string(),
                            generation: job.generation,
                        };
                        if let Err(e) = write_file(
                            &record,
                            serde_json::to_string(&rec).unwrap_or_default().as_bytes(),
                            job.generation,
                            None,
                        ) {
                            log::warn!("{e}");
                        }
                        for file in recovery {
                            remove_recovery_if_not_newer(&file, job.generation);
                        }
                    }
                    let then = then.or_else(|| carried.remove(&job.path));
                    let result = result.map_err(|e| format!("Could not save {}: {e}", job.path.display()));
                    let _ = done.send(WriteDone::Saved {
                        path: job.path,
                        generation: job.generation,
                        project: job.project,
                        result,
                        then,
                    });
                }
                JobKind::Autosave { marker } => {
                    let result = result.and_then(|()| {
                        let marker_path = job.path.with_extension("json");
                        write_file(
                            &marker_path,
                            serde_json::to_string(&marker).unwrap_or_default().as_bytes(),
                            job.generation,
                            None,
                        )
                    });
                    if result.is_ok() {
                        last.insert(job.path.clone(), job.generation);
                    }
                    let result = result.map_err(|e| format!("autosave to {}: {e}", job.path.display()));
                    let _ = done.send(WriteDone::Autosaved { generation: job.generation, result });
                }
            }
        }
    }
}

/// Deletes a recovery file and its marker unless the marker says it holds a newer generation.
fn remove_recovery_if_not_newer(file: &Path, saved: u64) {
    let marker = file.with_extension("json");
    let newer = std::fs::read_to_string(&marker)
        .ok()
        .and_then(|t| serde_json::from_str::<Recovery>(&t).ok())
        .is_some_and(|m| m.session == crate::document::session_id() && m.generation > saved);
    if !newer {
        let _ = std::fs::remove_file(file);
        let _ = std::fs::remove_file(marker);
    }
}

/// Writes `bytes` to `path` through a temporary file unique to this write, synced, then renamed
/// into place (and the folder synced on Unix).
pub fn write_file(path: &Path, bytes: &[u8], generation: u64, hook: Option<&WriteHook>) -> Result<(), String> {
    use std::io::Write;
    let err = |e: std::io::Error| e.to_string();
    let dir = path
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    std::fs::create_dir_all(&dir).map_err(err)?;
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "file".into());
    let stamp = Instant::now().elapsed().as_nanos()
        ^ std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let tmp = dir.join(format!(".{name}.{}.{generation}.{stamp:x}.tmp", std::process::id()));
    let written = (|| {
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp).map_err(err)?;
        if let Some(h) = hook {
            h(WriteStage::Write, path);
        }
        f.write_all(bytes).map_err(err)?;
        f.sync_all().map_err(err)?;
        drop(f);
        if let Some(h) = hook {
            h(WriteStage::Rename, path);
        }
        std::fs::rename(&tmp, path).map_err(err)?;
        #[cfg(unix)]
        if let Ok(d) = std::fs::File::open(&dir) {
            let _ = d.sync_all();
        }
        Ok(())
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written
}
