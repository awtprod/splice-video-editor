//! The exports that are not finished, kept over a quit or a crash.
//!
//! * Each has a file in the settings folder's `queue` (its choices, then the project as it was when
//!   it was added), written on a thread of its own when it joins the queue and removed when it is
//!   made, cancelled or taken off ([`SpliceApp::keep_exports`], each frame). One that failed stays,
//!   and the file says why.
//! * At the next start they are in the render queue again, and wait for the user: nothing is
//!   written without being asked for ([`crate::queue::State::Kept`]). One that was under way begins again.
//!   They are read on a thread of their own ([`SpliceApp::take_kept_exports`]): each holds a project.
//! * A file that cannot be read is put aside and named; the last [`ASIDE`] of those are kept. One of a
//!   newer Splice is left for it, as it is.
//! * The exports of another copy of Splice that is running are its own, as autosaves are.
//! * Leave to replace a file is not kept: a file at the destination is asked about again.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};

use serde::{Deserialize, Serialize};
use splice_model::{ClipId, ValidProject};

use crate::app::SpliceApp;
use crate::document::{hold_live, is_live, session_tag, tag_of};
use crate::export::ExportSettings;
use crate::queue::{Job, MAX_JOBS};

/// The largest file read back (a project of the largest size the model takes is a fraction of it).
const LARGEST: u64 = 512 << 20;

/// How many files that could not be read are kept (each may hold a whole project).
const ASIDE: usize = 3;

/// What stands on a file's first line; the project is on those after it.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Head {
    settings: ExportSettings,
    base: Option<PathBuf>,
    selection: Vec<ClipId>,
    /// Why it was not made when it was tried.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    why: Option<String>,
    /// The Splice that wrote this.
    #[serde(default)]
    version: String,
}

/// What earlier runs left.
#[derive(Default)]
struct Found {
    jobs: Vec<(PathBuf, Head, ValidProject)>,
    /// The names of those put aside, and why.
    damaged: Vec<(String, String)>,
    /// How many a newer Splice wrote.
    newer: usize,
}

enum Write {
    Job(PathBuf, Box<Head>, ValidProject),
    Gone(PathBuf),
}

/// The files of the exports in this run's queue.
#[derive(Default)]
pub struct Kept {
    /// By export: its file, and what that says about why it was not made.
    files: HashMap<u64, (PathBuf, Option<String>)>,
    /// What earlier runs left, while it is read.
    found: Option<Receiver<Found>>,
    writer: Option<(Sender<Write>, std::thread::JoinHandle<()>)>,
    /// The application is closing: what there is stays.
    closed: bool,
}

impl Kept {
    /// Whether what earlier runs left is still being read.
    pub(crate) fn reading(&self) -> bool {
        self.found.is_some()
    }

    fn ask(&mut self, what: Write) {
        if self.writer.is_none() {
            let (tx, rx) = channel::<Write>();
            let thread = std::thread::Builder::new().name("splice-queue-files".into()).spawn(move || {
                for w in rx {
                    if let Err(e) = write(w) {
                        log::warn!("the render queue could not be kept: {e}");
                    }
                }
            });
            self.writer = thread.map(|t| (tx, t)).map_err(|e| log::warn!("{e}")).ok();
        }
        if let Some((tx, _)) = &self.writer {
            let _ = tx.send(what);
        }
    }
}

fn write(w: Write) -> std::io::Result<()> {
    match w {
        Write::Gone(file) => match std::fs::remove_file(file) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        },
        Write::Job(file, head, project) => {
            if let Some(dir) = file.parent() {
                hold_live(dir);
            }
            let mut text = serde_json::to_string(&head)?;
            text.push('\n');
            text.push_str(&splice_model::migrate::save_native(&project));
            crate::prefs::write_private(&file, text.as_bytes())
        }
    }
}

/// Why the file of an export cannot be taken in.
enum Unread {
    Newer,
    Damaged(String),
}

impl<T: Into<String>> From<T> for Unread {
    fn from(why: T) -> Unread {
        Unread::Damaged(why.into())
    }
}

/// An export of an earlier run.
fn read(file: &Path) -> Result<(Head, ValidProject), Unread> {
    let long = std::fs::metadata(file).map_err(|e| e.to_string())?.len();
    if long > LARGEST {
        return Err("it is too large".into());
    }
    let text = std::fs::read_to_string(file).map_err(|e| e.to_string())?;
    let (head, project) = text.split_once('\n').ok_or("it is cut short")?;
    // (Who wrote it first: a newer Splice may say the rest otherwise.)
    let head: serde_json::Value = serde_json::from_str(head).map_err(|e| e.to_string())?;
    if head["version"].as_str().is_some_and(splice_model::migrate::is_newer) {
        return Err(Unread::Newer);
    }
    let mut head: Head = serde_json::from_value(head).map_err(|e| e.to_string())?;
    head.settings.allowed()?;
    let project = splice_model::migrate::open_any(project).and_then(|i| ValidProject::check(i.project));
    match project {
        Ok(project) => Ok((head, project)),
        Err(e) if e.code == splice_model::Code::NewerProject => Err(Unread::Newer),
        Err(e) => Err(Unread::Damaged(e.message)),
    }
}

/// The files in `folder` that end so, in the order they were added.
fn listed(folder: &Path, ending: &str) -> Vec<PathBuf> {
    let all = std::fs::read_dir(folder).into_iter().flatten().flatten().map(|e| e.path());
    let mut files: Vec<PathBuf> = all.filter(|f| f.extension().is_some_and(|e| e == ending)).collect();
    files.sort();
    files
}

/// Reads what earlier runs left in `folder` (`files`), `most` of it, and makes it this run's.
fn find(folder: &Path, files: Vec<PathBuf>, most: usize) -> Found {
    let mut found = Found::default();
    let ours = session_tag();
    // (Asked once for each run: its lock is taken away when it is over.)
    let mut others: HashMap<String, bool> = HashMap::new();
    for file in files {
        let tag = tag_of(&file);
        if tag.is_empty()
            || *others.entry(tag.clone()).or_insert_with_key(|t| is_live(folder, t))
            || found.jobs.len() >= most
        {
            continue;
        }
        // It is this run's from now on: another copy that starts meanwhile finds it gone.
        hold_live(folder);
        let name = file.file_name().unwrap_or_default().to_string_lossy().replace(&tag, &ours);
        let mine = folder.join(name);
        if mine != file && std::fs::rename(&file, &mine).is_err() {
            continue;
        }
        match read(&mine) {
            Ok((head, project)) => found.jobs.push((mine, head, project)),
            Err(Unread::Newer) => {
                let _ = std::fs::rename(&mine, &file);
                found.newer += 1;
            }
            Err(Unread::Damaged(why)) => {
                let shown = splice_media::redact::Redacted(&mine);
                log::warn!("{shown}: an export of an earlier run is given up: {why}");
                let aside = mine.with_extension("damaged");
                let _ = std::fs::rename(&mine, &aside);
                found.damaged.push((aside.file_name().unwrap_or_default().to_string_lossy().into_owned(), why));
            }
        }
    }
    listed(folder, "damaged").iter().rev().skip(ASIDE).for_each(|old| drop(std::fs::remove_file(old)));
    found
}

impl SpliceApp {
    fn queue_folder(&self) -> PathBuf {
        self.config_dir.join("queue")
    }

    /// Writes down the exports that joined the queue, and forgets those that are over.
    pub(crate) fn keep_exports(&mut self) {
        if self.queue.kept.closed {
            return;
        }
        let folder = self.queue_folder();
        let kept = &mut self.queue.kept;
        let mut files = std::mem::take(&mut kept.files);
        let mut now = HashMap::new();
        for job in self.queue.jobs.iter().filter(|j| j.remains()) {
            let (file, said) = files.remove(&job.id).map_or((None, None), |(f, why)| (Some(f), why));
            let why = job.why().map(str::to_owned);
            let new = file.is_none();
            let file = file.unwrap_or_else(|| {
                // (By name in the order they were added.)
                let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
                folder.join(format!("export-{:020x}{:04x}-{}.job", since.as_nanos(), job.id, session_tag()))
            });
            if new || said != why {
                let (settings, base, selection) = job.to_keep();
                let version = env!("CARGO_PKG_VERSION").into();
                let head = Head { settings, base, selection, why: why.clone(), version };
                kept.ask(Write::Job(file.clone(), Box::new(head), job.project().clone()));
            }
            now.insert(job.id, (file, why));
        }
        files.into_values().for_each(|(file, _)| kept.ask(Write::Gone(file)));
        kept.files = now;
    }

    /// The last of it when the application closes: the files are as the queue is now, and stay.
    pub(crate) fn close_queue(&mut self) {
        self.keep_exports();
        let kept = &mut self.queue.kept;
        kept.closed = true;
        if let Some((tx, thread)) = kept.writer.take() {
            drop(tx);
            let _ = thread.join();
        }
    }

    /// Has the exports earlier runs did not finish read, for [`SpliceApp::take_kept_exports`].
    pub(crate) fn find_kept_exports(&mut self) {
        let folder = self.queue_folder();
        let (tx, rx) = channel();
        let most = MAX_JOBS.saturating_sub(self.queue.jobs.len());
        // (Listed now: what this run adds meanwhile is its own already.)
        let files = listed(&folder, "job");
        if files.is_empty() {
            return;
        }
        let look = move || drop(tx.send(find(&folder, files, most)));
        match std::thread::Builder::new().name("splice-queue-read".into()).spawn(look) {
            Ok(_) => self.queue.kept.found = Some(rx),
            Err(e) => log::warn!("what the render queue kept is not read: {e}"),
        }
    }

    /// Puts them in the queue once they are read, before those of this run: the user starts them.
    pub(crate) fn take_kept_exports(&mut self) {
        let found = match self.queue.kept.found.as_ref().map(Receiver::try_recv) {
            None | Some(Err(TryRecvError::Empty)) => return,
            Some(found) => found.unwrap_or_default(),
        };
        self.queue.kept.found = None;
        let mut jobs = Vec::new();
        for (file, head, project) in found.jobs {
            splice_media::redact::remember(&head.settings.path);
            let id = self.queue.next_id();
            self.queue.kept.files.insert(id, (file, head.why.clone()));
            jobs.push(Job::kept(id, (head.settings, head.base, head.selection), project, head.why));
        }
        let mut said = Vec::new();
        match jobs.len() {
            0 => {}
            1 => said.push("An export from last time not finished: see the render queue.".to_string()),
            n => said.push(format!("{n} exports from last time not finished: see the render queue.")),
        }
        let kept = !jobs.is_empty();
        self.queue.jobs.splice(0..0, jobs);
        match found.newer {
            0 => {}
            1 => said.push("An export from last time was added by a newer Splice: it is left for that one.".into()),
            n => said
                .push(format!("{n} exports from last time were added by a newer Splice: they are left for that one.")),
        }
        if let Some((name, why)) = found.damaged.last() {
            let more = match found.damaged.len() - 1 {
                0 => String::new(),
                n => format!(" (and {n} more)"),
            };
            let folder = self.queue_folder();
            said.push(format!(
                "An export from last time cannot be read ({why}). Its file is put aside as {name}{more} in {}.",
                folder.display()
            ));
        }
        if !said.is_empty() {
            let all = said.join(" ");
            if found.damaged.is_empty() { self.notify_too(all) } else { self.notify_failure(all) }
        }
        if kept {
            self.show_tab(crate::app::Tab::Queue);
        }
    }
}
