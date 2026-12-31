//! The writer: one thread for the whole process that performs every project write, manual saves
//! and autosaves alike, of every document, in the order they were asked for (two documents
//! saving the same file are ordered too).
//!
//! * Every job carries the *generation* of its snapshot, from one counter for the whole process
//!   ([`next_generation`]), so a higher generation is always a newer state of a file, whichever
//!   document (new, opened, reopened) wrote it.
//! * One document's jobs queued for the same destination are coalesced; jobs of different
//!   documents are only ordered. A job older than the last one written to its destination is
//!   dropped: newest wins, an older state is never published over a newer one.
//! * Each write goes to its own temporary file in the destination's folder (unique per job),
//!   is synced, then renamed over the destination; on Unix the folder is synced after the
//!   rename. Two writes can never share a temporary file.
//! * After a manual save is renamed into place, the writer records the saved generation next to
//!   the document's recovery files (before deleting any) and then deletes this run's recovery
//!   files that are not newer, and the other run's files whose work the user recovered. A
//!   recovery file of another run is never deleted otherwise. Because the
//!   same thread writes autosaves, an autosave queued before a save has been published (and is
//!   then removed) by the time the save completes; one queued after it is newer and is kept.
//! * A save replaces only what its document last read from the file or wrote to it: when another
//!   window or program has saved something else there since, nothing is written and the document
//!   is told ([`WriteDone::Changed`]).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use splice_model::ValidProject;
use splice_model::migrate::save_native;
use splice_nleprojects::cli::sha256_hex;

use crate::dialogs::Then;
use crate::document::Recovery;
use crate::prefs::{WriteHook, WriteStage};

/// What a job writes.
pub enum JobKind {
    /// The project file; `then` continues an unsaved-changes prompt once it is written.
    Save {
        then: Option<Then>,
        /// This run's recovery files (autosaves and their markers) to delete when no newer than
        /// this save. Files of other runs in the list are left alone.
        recovery: Vec<PathBuf>,
        /// Another run's recovery files whose work this save holds (the user recovered it):
        /// deleted once it is written.
        adopted: Vec<PathBuf>,
        /// Where to record the saved generation (read at startup to ignore stale recoveries).
        record: PathBuf,
        /// What the file must hold to be replaced, by the SHA-256 of its bytes: what the document
        /// last read from it or wrote to it. (`None`: whatever is there. The user chose the file
        /// and agreed to replace it.)
        over: Option<String>,
    },
    /// The recovery file, with its marker. `obsolete` are this run's recovery files that the
    /// project written here replaces: deleted once it is on disk, never before.
    Autosave { marker: Recovery, obsolete: Vec<PathBuf> },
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
        /// What the file holds now (the SHA-256 of its bytes), or why it was not written.
        result: Result<String, String>,
        then: Option<Then>,
    },
    /// The file held something else than the document last saw there: nothing was written.
    Changed(ChangedFile),
    Autosaved {
        generation: u64,
        result: Result<(), String>,
    },
    /// A newer job for the same destination made this one unnecessary.
    Superseded {
        generation: u64,
    },
}

/// A project file that somebody else saved since the document last read or wrote it.
#[derive(Clone, Debug, PartialEq)]
pub struct ChangedFile {
    pub path: PathBuf,
    /// What it holds (the SHA-256 of its bytes).
    pub found: String,
    /// What was to follow the save.
    pub then: Option<Then>,
}

impl ChangedFile {
    /// Why it was not written.
    pub fn why(&self) -> String {
        format!(
            "{} was changed by another window or program since it was opened here. It was left as it is, and \
             this version is not saved.",
            self.path.display()
        )
    }
}

/// A document's connection to the process-wide writer: its jobs go into the one queue, and its
/// results come back on its own channel.
pub struct Writer {
    id: u64,
    reply: Sender<WriteDone>,
    rx: Receiver<WriteDone>,
    hook: Option<WriteHook>,
    /// Jobs sent and not yet reported back.
    pub pending: usize,
}

/// The saved generation of a project file, recorded beside its recovery files.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct SavedRecord {
    pub session: String,
    pub generation: u64,
}

/// A job in the shared queue, with where its result goes.
struct Envelope {
    writer: u64,
    reply: Sender<WriteDone>,
    hook: Option<WriteHook>,
    job: WriteJob,
}

impl Envelope {
    /// Answers a write that nobody will do: it failed.
    fn refuse(self) {
        let why = "The part of Splice that writes projects is not running: start Splice again.";
        let WriteJob { kind, path, generation, project } = self.job;
        let _ = self.reply.send(match kind {
            JobKind::Save { then, .. } => {
                let result = Err(format!("Could not save {}: {why}", path.display()));
                WriteDone::Saved { path, generation, project, result, then }
            }
            JobKind::Autosave { .. } => WriteDone::Autosaved { generation, result: Err(why.into()) },
        });
    }
}

/// The next generation: one counter for the whole process, so generations only ever increase
/// for a path, whichever document (New, Open, reopened) writes it.
pub fn next_generation() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    NEXT.fetch_add(1, Ordering::AcqRel) + 1
}

/// The one writer thread of the process: every write of every document, in the order asked.
fn queue() -> Option<&'static Sender<Envelope>> {
    static QUEUE: OnceLock<Option<Sender<Envelope>>> = OnceLock::new();
    QUEUE
        .get_or_init(|| {
            let (tx, rx) = channel::<Envelope>();
            match std::thread::Builder::new().name("splice-writer".into()).spawn(move || run(rx)) {
                Ok(_) => Some(tx),
                Err(e) => {
                    log::error!("could not start the project writer: {e}");
                    None
                }
            }
        })
        .as_ref()
}

impl Writer {
    /// A connection to the writer. `hook` holds this connection's writes at chosen points
    /// (tests).
    pub fn new(hook: Option<WriteHook>) -> Writer {
        static IDS: AtomicU64 = AtomicU64::new(0);
        let (reply, rx) = channel::<WriteDone>();
        Writer { id: IDS.fetch_add(1, Ordering::AcqRel) + 1, reply, rx, hook, pending: 0 }
    }

    /// Queues a write.
    pub fn send(&mut self, job: WriteJob) {
        let env = Envelope { writer: self.id, reply: self.reply.clone(), hook: self.hook.clone(), job };
        self.pending += 1;
        let refused = match queue() {
            Some(q) => q.send(env).err().map(|e| e.0),
            None => Some(env),
        };
        if let Some(env) = refused {
            log::error!("the project writer has stopped");
            env.refuse();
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

fn run(jobs: Receiver<Envelope>) {
    // The newest generation published to each destination, by any document.
    let mut last: HashMap<PathBuf, u64> = HashMap::new();
    // What each document's last save left in the file: its next one may be on its way before it
    // has heard of that.
    let mut left: HashMap<(PathBuf, u64), String> = HashMap::new();
    while let Ok(first) = jobs.recv() {
        // Take everything queued now. Within one document, keep only its newest job per
        // destination (carrying a superseded save's continuation forward); jobs of different
        // documents are never merged, only ordered.
        let mut batch = vec![first];
        batch.extend(jobs.try_iter());
        batch.sort_by_key(|e| e.job.generation);
        let mut newest: HashMap<(PathBuf, u64), u64> = HashMap::new();
        for e in &batch {
            newest.insert((e.job.path.clone(), e.writer), e.job.generation);
        }
        let mut carried: HashMap<(PathBuf, u64), Then> = HashMap::new();
        for Envelope { writer, reply, hook, job } in batch {
            let key = (job.path.clone(), writer);
            let superseded = newest.get(&key).is_some_and(|g| *g > job.generation);
            let older_than_disk = last.get(&job.path).is_some_and(|g| *g >= job.generation);
            if superseded || older_than_disk {
                if let JobKind::Save { then: Some(t), .. } = job.kind {
                    if superseded {
                        carried.insert(key, t);
                    } else {
                        // A newer state of this file is already on disk: this one must not
                        // replace it, and its continuation must not run as if it had saved.
                        let _ = reply.send(WriteDone::Saved {
                            path: job.path.clone(),
                            generation: job.generation,
                            project: job.project,
                            result: Err(format!("A newer version of {} was saved first.", job.path.display())),
                            then: Some(t),
                        });
                        continue;
                    }
                }
                let _ = reply.send(WriteDone::Superseded { generation: job.generation });
                continue;
            }
            let bytes = save_native(&job.project);
            let digest = sha256_hex(bytes.as_bytes());
            let over = match &job.kind {
                JobKind::Save { over, .. } => over.as_deref(),
                JobKind::Autosave { .. } => None,
            };
            let last_left = left.get(&key);
            let known = |found: &str| over == Some(found) || found == digest || last_left.is_some_and(|l| l == found);
            let known = over.is_some().then_some(&known as &dyn Fn(&str) -> bool);
            let result = write_over(&job.path, bytes.as_bytes(), job.generation, hook.as_ref(), known);
            match job.kind {
                JobKind::Save { then, recovery, adopted, record, over: _ } => {
                    let then = then.or_else(|| carried.remove(&key));
                    let result = match result {
                        Err(Unwritten::Changed(found)) => {
                            let _ = reply.send(WriteDone::Changed(ChangedFile { path: job.path, found, then }));
                            continue;
                        }
                        Err(Unwritten::Failed(e)) => Err(e),
                        Ok(()) => Ok(digest),
                    };
                    if let Ok(digest) = &result {
                        left.insert(key, digest.clone());
                        last.insert(job.path.clone(), job.generation);
                        // The record first, then the clean-up: a crash between them leaves
                        // recovery files that startup can label as older than the save.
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
                        for file in adopted {
                            let _ = std::fs::remove_file(&file);
                            let _ = std::fs::remove_file(file.with_extension("json"));
                        }
                    }
                    let result = result.map_err(|e| format!("Could not save {}: {e}", job.path.display()));
                    let _ = reply.send(WriteDone::Saved {
                        path: job.path,
                        generation: job.generation,
                        project: job.project,
                        result,
                        then,
                    });
                }
                JobKind::Autosave { mut marker, obsolete } => {
                    // (Work done on top of a save that was still being written.)
                    let own = marker.project.as_ref().and_then(|p| left.get(&(p.clone(), writer)));
                    marker.base = marker.base.take().map(|b| own.cloned().unwrap_or(b));
                    let result = result.map_err(String::from).and_then(|()| {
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
                        for file in obsolete {
                            remove_recovery_if_not_newer(&file, job.generation);
                        }
                    }
                    let result = result.map_err(|e| format!("autosave to {}: {e}", job.path.display()));
                    let _ = reply.send(WriteDone::Autosaved { generation: job.generation, result });
                }
            }
        }
    }
}

/// Writes `job` now, on this thread (the Windows session ending: there is no time to queue it).
/// An autosave job writes its marker too.
pub fn write_now(job: &WriteJob) -> Result<(), String> {
    let bytes = save_native(&job.project);
    write_file(&job.path, bytes.as_bytes(), job.generation, None)?;
    if let JobKind::Autosave { marker, .. } = &job.kind {
        let marker_path = job.path.with_extension("json");
        write_file(&marker_path, serde_json::to_string(marker).unwrap_or_default().as_bytes(), job.generation, None)?;
    }
    Ok(())
}

/// Deletes one of this run's recovery files and its marker unless the marker says it holds a
/// newer generation. Another run's file (by name or by marker) is never deleted here.
fn remove_recovery_if_not_newer(file: &Path, saved: u64) {
    if !crate::document::is_own(file) {
        return;
    }
    let marker = file.with_extension("json");
    let keep = std::fs::read_to_string(&marker)
        .ok()
        .and_then(|t| serde_json::from_str::<Recovery>(&t).ok())
        .is_some_and(|m| m.session != crate::document::session_id() || m.generation > saved);
    if !keep {
        let _ = std::fs::remove_file(file);
        let _ = std::fs::remove_file(marker);
    }
}

/// Writes `bytes` to `path` through a temporary file unique to this write, synced, then renamed
/// into place (and the folder synced on Unix). A file already there keeps its permissions
/// ([`splice_media::place`]).
pub fn write_file(path: &Path, bytes: &[u8], generation: u64, hook: Option<&WriteHook>) -> Result<(), String> {
    write_over(path, bytes, generation, hook, None).map_err(String::from)
}

/// Why a file was not written.
enum Unwritten {
    Failed(String),
    /// It holds something the caller does not know (the SHA-256 of its bytes).
    Changed(String),
}

impl From<Unwritten> for String {
    fn from(why: Unwritten) -> String {
        match why {
            Unwritten::Failed(e) => e,
            Unwritten::Changed(_) => "another program changed the file".into(),
        }
    }
}

/// [`write_file`], unless the file there holds something that is not `known` (by the SHA-256 of its
/// bytes): looked at last, when the new one only has to take its place. A file that is there and cannot
/// be read is not replaced either.
fn write_over(
    path: &Path,
    bytes: &[u8],
    generation: u64,
    hook: Option<&WriteHook>,
    known: Option<&dyn Fn(&str) -> bool>,
) -> Result<(), Unwritten> {
    use std::io::Write;
    let err = |e: std::io::Error| Unwritten::Failed(e.to_string());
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
        let mut f = splice_media::place::create(&tmp, path).map_err(err)?;
        if let Some(h) = hook {
            h(WriteStage::Write, path);
        }
        f.write_all(bytes).map_err(err)?;
        f.sync_all().map_err(err)?;
        drop(f);
        if let Some(h) = hook {
            h(WriteStage::Rename, path);
        }
        if let Some(known) = known {
            match std::fs::read(path).map(|b| sha256_hex(&b)) {
                Ok(found) if !known(&found) => return Err(Unwritten::Changed(found)),
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    let why = format!("what the file holds now cannot be read, so it was not replaced ({e})");
                    return Err(Unwritten::Failed(why));
                }
            }
        }
        splice_media::place::replace(&tmp, path).map_err(err)?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_write_that_nobody_will_do_is_answered_as_failed() {
        let project = splice_model::Project::new("P", 64, 36, splice_model::FrameRate::whole(25).unwrap());
        let project = ValidProject::check(project).unwrap();
        let mut w = Writer::new(None);
        let save = JobKind::Save {
            then: Some(Then::Quit),
            recovery: Vec::new(),
            adopted: Vec::new(),
            record: PathBuf::new(),
            over: None,
        };
        let autosave = JobKind::Autosave { marker: Recovery::default(), obsolete: Vec::new() };
        for kind in [save, autosave] {
            let job = WriteJob { kind, path: "p.splice".into(), generation: 7, project: project.clone() };
            w.pending += 1;
            Envelope { writer: w.id, reply: w.reply.clone(), hook: None, job }.refuse();
        }
        let said = w.drain();
        assert!(matches!(&said[0], WriteDone::Saved { result: Err(_), then: Some(Then::Quit), generation: 7, .. }));
        assert!(matches!(&said[1], WriteDone::Autosaved { result: Err(_), generation: 7 }));
        assert_eq!((said.len(), w.pending), (2, 0));
    }
}
