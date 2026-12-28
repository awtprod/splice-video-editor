//! The exports that are not finished, kept over a quit or a crash.
//!
//! * Each has a file in the settings folder's `queue` (its choices, then the project as it was when
//!   it was added), written on a thread of its own when it joins the queue and removed when it is
//!   finished, cancelled or taken off ([`SpliceApp::keep_exports`], each frame).
//! * At the next start they are in the render queue again, and wait for the user: nothing is
//!   written without being asked for ([`crate::queue::State::Kept`]). One that was under way begins again.
//! * The exports of another copy of Splice that is running are its own, as autosaves are.
//! * Leave to replace a file is not kept: a file at the destination is asked about again.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Sender, channel};

use serde::{Deserialize, Serialize};
use splice_model::{ClipId, ValidProject};

use crate::app::SpliceApp;
use crate::document::{hold_live, is_live, session_tag, tag_of};
use crate::export::ExportSettings;
use crate::queue::{Job, MAX_JOBS};

/// The largest file read back (a project of the largest size the model takes is a fraction of it).
const LARGEST: u64 = 512 << 20;

/// What stands on a file's first line; the project is on those after it.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Head {
    settings: ExportSettings,
    base: Option<PathBuf>,
    selection: Vec<ClipId>,
}

enum Write {
    Job(PathBuf, Box<Head>, ValidProject),
    Gone(PathBuf),
}

/// The files of the exports in this run's queue.
#[derive(Default)]
pub struct Kept {
    files: HashMap<u64, PathBuf>,
    writer: Option<(Sender<Write>, std::thread::JoinHandle<()>)>,
    /// The application is closing: what there is stays.
    closed: bool,
}

impl Kept {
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

/// An export of an earlier run, and why it cannot be made when that is so.
fn read(file: &Path) -> Result<(Head, ValidProject), String> {
    let long = std::fs::metadata(file).map_err(|e| e.to_string())?.len();
    if long > LARGEST {
        return Err("it is too large".into());
    }
    let text = std::fs::read_to_string(file).map_err(|e| e.to_string())?;
    let (head, project) = text.split_once('\n').ok_or("it is cut short")?;
    let mut head: Head = serde_json::from_str(head).map_err(|e| e.to_string())?;
    head.settings.allowed()?;
    let project = splice_model::migrate::open_any(project).and_then(|i| ValidProject::check(i.project));
    Ok((head, project.map_err(|e| e.message)?))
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
            let file = files.remove(&job.id).unwrap_or_else(|| {
                // (By name in the order they were added.)
                let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
                let file = folder.join(format!("export-{:020x}{:04x}-{}.job", since.as_nanos(), job.id, session_tag()));
                let (settings, base, selection) = job.to_keep();
                kept.ask(Write::Job(file.clone(), Box::new(Head { settings, base, selection }), job.project().clone()));
                file
            });
            now.insert(job.id, file);
        }
        files.into_values().for_each(|file| kept.ask(Write::Gone(file)));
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

    /// Puts the exports earlier runs did not finish in the queue, to be started by the user.
    pub(crate) fn find_kept_exports(&mut self) {
        let folder = self.queue_folder();
        let mut files: Vec<PathBuf> =
            std::fs::read_dir(&folder).into_iter().flatten().flatten().map(|e| e.path()).collect();
        files.retain(|f| f.extension().is_some_and(|e| e == "job"));
        files.sort();
        let ours = session_tag();
        // (Asked once for each run: its lock is taken away when it is over.)
        let mut others: HashMap<String, bool> = HashMap::new();
        for file in files.into_iter() {
            let tag = tag_of(&file);
            if tag.is_empty()
                || *others.entry(tag.clone()).or_insert_with_key(|t| is_live(&folder, t))
                || self.queue.jobs.len() >= MAX_JOBS
            {
                continue;
            }
            // It is this run's from now on: another copy that starts meanwhile finds it gone.
            hold_live(&folder);
            let name = file.file_name().unwrap_or_default().to_string_lossy().replace(&tag, &ours);
            let mine = folder.join(name);
            if mine != file && std::fs::rename(&file, &mine).is_err() {
                continue;
            }
            match read(&mine) {
                Ok((head, project)) => {
                    splice_media::redact::remember(&head.settings.path);
                    let id = self.queue.next_id();
                    self.queue.jobs.push(Job::kept(id, (head.settings, head.base, head.selection), project));
                    self.queue.kept.files.insert(id, mine);
                }
                Err(why) => {
                    let shown = splice_media::redact::Redacted(&mine);
                    log::warn!("{shown}: an export of an earlier run is given up: {why}");
                    let _ = std::fs::rename(&mine, mine.with_extension("damaged"));
                }
            }
        }
        let n = self.queue.from_before();
        if n > 0 {
            let what = if n == 1 { "An export".into() } else { format!("{n} exports") };
            self.notify(format!("{what} from last time not finished: see the render queue."));
            self.show_tab(crate::app::Tab::Queue);
        }
    }
}
