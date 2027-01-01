//! The projects shared on this computer: each window that shares one says so in a file only the
//! user can read, in the settings folder, so that nobody has to copy an invitation about here.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use serde::{Deserialize, Serialize};
use splice_together::line::Invitation;

use crate::document::{hold_live, is_live, session_id, session_tag, sweep_locks};

/// The most files looked at, and the largest.
const MOST: usize = 64;
const LARGEST: u64 = 64 << 10;

fn folder(config: &Path) -> PathBuf {
    config.join("together")
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Note {
    /// The run of Splice that shares it.
    session: String,
    name: String,
    project: Option<PathBuf>,
    agents: bool,
    invitation: String,
}

/// A project that another window on this computer shares.
#[derive(Clone, Debug)]
pub struct Found {
    pub name: String,
    pub file: Option<PathBuf>,
    /// Whether AI agents may join it.
    pub agents: bool,
    pub invitation: Invitation,
}

/// This window's word that it shares a project: there until it is dropped.
pub struct Posted {
    at: PathBuf,
    pub name: String,
    pub file: Option<PathBuf>,
    pub agents: bool,
}

impl Drop for Posted {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.at);
    }
}

impl Posted {
    pub fn new(config: &Path, name: String, file: Option<PathBuf>, agents: bool) -> Posted {
        static MADE: AtomicU32 = AtomicU32::new(0);
        let n = MADE.fetch_add(1, Ordering::Relaxed);
        // (Each run that shares something leaves the mark that it was alive.)
        sweep_locks(&folder(config));
        Posted { at: folder(config).join(format!("{}-{n}.json", session_tag())), name, file, agents }
    }

    /// (That others here do not find it is no reason not to share it: they can be given the invitation.)
    pub fn write(&mut self, to: &Invitation) {
        if let Some(dir) = self.at.parent() {
            // (First: a file of a run that is over is taken away by whoever looks.)
            hold_live(dir);
        }
        let note = Note {
            session: session_id().into(),
            name: self.name.clone(),
            project: self.file.clone(),
            agents: self.agents,
            invitation: to.to_string(),
        };
        let written = serde_json::to_vec(&note).map_err(std::io::Error::from);
        if let Err(e) = written.and_then(|t| crate::prefs::write_private(&self.at, &t)) {
            log::warn!("others on this computer cannot find the shared project: {e}");
        }
    }
}

/// The projects shared on this computer, by name. Files left by a Splice that is over go.
pub fn here(config: &Path) -> Vec<Found> {
    let dir = folder(config);
    let mut all = Vec::new();
    let files = std::fs::read_dir(&dir).into_iter().flatten().flatten().map(|e| e.path());
    for f in files.filter(|f| f.extension().is_some_and(|e| e == "json")).take(MOST * 2) {
        if std::fs::metadata(&f).map_or(true, |m| m.len() > LARGEST) {
            continue;
        }
        let Some(note) = std::fs::read(&f).ok().and_then(|t| serde_json::from_slice::<Note>(&t).ok()) else { continue };
        if note.session != session_id() && !is_live(&dir, &note.session) {
            let _ = std::fs::remove_file(&f);
            continue;
        }
        if let Ok(invitation) = note.invitation.parse() {
            let name = splice_together::words::line(&note.name);
            all.push(Found { name, file: note.project, agents: note.agents, invitation });
        }
    }
    all.sort_by_key(|f| f.name.to_lowercase());
    all.truncate(MOST);
    all
}
