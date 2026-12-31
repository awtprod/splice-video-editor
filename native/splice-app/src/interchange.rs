//! Other applications' projects and turnovers, on worker threads:
//!
//! * **Open a Premiere project** (`.prproj`) or **a Resolve project** (`.drp`, or a library's
//!   `Project.db`) through `splice-nleprojects`, read only: the file is inspected first (its
//!   sequences or timelines, to choose one, and what will not carry over), then the chosen one is
//!   imported through `splice-model`'s migration. What the file holds that Splice does not map
//!   (`compatibilityWarnings`) is shown, never dropped silently. The opened project is unsaved;
//!   the file it came from is never written by Save.
//! * **Save back to Premiere**: a project opened from a `.prproj` carries the original
//!   (`premiereOriginal`); `splice-nleprojects` edits that original object graph in place with
//!   the current state, checks the result reads back, and it replaces the `.prproj` in one
//!   rename (the first save back keeps a copy of the file as it was). What Premiere cannot be
//!   given is refused with the reason, and nothing is written.
//! * **AAF turnover** to sound post through `splice-aaf`: linked (pointing at the original files)
//!   or consolidated (mono Broadcast WAVs with handles beside the AAF, published all or nothing),
//!   fades as transitions or in the gain envelope, 48 or 96 kHz; its report is shown at the end.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::mpsc::{Receiver, channel};

use serde_json::Value as Json;
use splice_model::{Time, ValidProject};

use crate::guard::Dest;

/// Which application a project came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Premiere,
    Resolve,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Premiere => "Premiere",
            Kind::Resolve => "Resolve",
        }
    }
}

/// What File → Open does with a file, told from its name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenAs {
    /// A Splice project (`.splice`, or the reference application's `.json`).
    Splice,
    /// A Premiere project (`.prproj`), a Resolve export (`.drp`) or a Resolve library's
    /// `Project.db`: inspected, then a sequence or timeline is chosen.
    Foreign,
    /// A timeline interchange file (FCPXML, FCP 7 XML, EDL, OTIO): imported as a new project.
    Timeline,
}

impl OpenAs {
    /// Whether a file of this kind is offered by File → Open.
    pub fn of(path: &Path) -> Option<OpenAs> {
        let ext = path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
        let is_library = path.file_name().is_some_and(|n| n.eq_ignore_ascii_case("project.db"));
        match ext.as_str() {
            _ if is_library => Some(OpenAs::Foreign),
            "prproj" | "drp" => Some(OpenAs::Foreign),
            "fcpxml" | "xml" | "edl" | "otio" => Some(OpenAs::Timeline),
            e if e == crate::document::EXTENSION || e == "json" => Some(OpenAs::Splice),
            _ => None,
        }
    }

    /// What opening `path` does (a file of no known kind is tried as a Splice project, which
    /// says why it cannot be read).
    pub fn for_path(path: &Path) -> OpenAs {
        OpenAs::of(path).unwrap_or(OpenAs::Splice)
    }
}

/// The project a document was opened from.
#[derive(Clone, Debug, PartialEq)]
pub struct Foreign {
    pub kind: Kind,
    pub path: PathBuf,
    /// The sequence or timeline opened.
    pub index: i64,
    /// What the Premiere project's file held when Splice last read or wrote it.
    pub disk: Option<OnDisk>,
}

/// What a Premiere project's file held when Splice last read or wrote it: a save back replaces
/// only that, never a version another program saved since.
#[derive(Clone, Debug, PartialEq)]
pub struct OnDisk {
    /// The SHA-256 of the file's bytes (lower-case hex).
    pub sha256: String,
    /// Whether this document wrote those bytes itself: replacing them needs no new copy.
    pub ours: bool,
    /// The copy that holds the file as it was when it was opened, once one is kept.
    pub backup: Option<PathBuf>,
}

/// What a save back wrote.
#[derive(Clone, Debug, PartialEq)]
pub struct Saved {
    pub path: PathBuf,
    /// What the file holds now (and the copy of the version it replaced).
    pub disk: OnDisk,
}

/// What a foreign project holds, to choose from.
#[derive(Clone, Debug, PartialEq)]
pub struct Inspected {
    pub path: PathBuf,
    pub kind: Kind,
    pub name: String,
    /// Sequence (Premiere) or timeline (Resolve) names, in index order.
    pub sequences: Vec<String>,
    /// What will not carry over.
    pub warnings: Vec<String>,
}

/// A project opened from another application.
pub struct Opened {
    pub foreign: Foreign,
    pub project: ValidProject,
    /// Compatibility warnings and migration notes.
    pub notes: Vec<String>,
}

/// What a finished job produced.
pub enum Outcome {
    Inspected(Result<Inspected, String>),
    Opened(Result<Opened, String>),
    /// With what the file has of the clips that follow a track.
    PremiereSaved(Result<Saved, String>, Vec<String>),
    Turnover(Result<TurnoverReport, String>),
    /// A timeline export made in memory (written once checked).
    TimelineExported(Result<Box<crate::timeline_io::Made>, String>),
    /// A timeline file read as a project.
    TimelineImported(Result<Box<crate::timeline_io::Imported>, String>),
    /// A Resolve save's report (`true`: saved; `false`: checked), with the check request it was
    /// run for (what a check approves is exactly that request, not the settings shown when it
    /// finished).
    ResolveSaved(Result<serde_json::Value, String>, bool, serde_json::Value),
    /// The worker stopped without a result (it could not start, or it failed).
    Failed(String),
}

/// A job running on a worker.
pub struct Job {
    /// What it is doing, for the status line.
    pub what: String,
    rx: Receiver<Outcome>,
    turn: Turn,
    /// It was begun for the assistant or another program: what comes of it is the answer there.
    pub for_tool: bool,
}

/// Whether a job can still be stopped: until it begins to put files in their places.
#[derive(Clone, Default)]
pub struct Turn(Arc<AtomicU8>);

const GOING: u8 = 0;
const STOPPED: u8 = 1;
const PLACING: u8 = 2;

impl Turn {
    /// Asked by the job before it changes anything outside its own scratch files.
    pub fn place(&self) -> Result<(), String> {
        match self.0.compare_exchange(GOING, PLACING, Ordering::AcqRel, Ordering::Acquire) {
            Err(STOPPED) => Err("It was stopped before anything was written.".into()),
            _ => Ok(()),
        }
    }

    pub fn stopped(&self) -> bool {
        self.0.load(Ordering::Acquire) == STOPPED
    }

    /// Whether nothing will be written any more.
    fn stop(&self) -> bool {
        !matches!(self.0.compare_exchange(GOING, STOPPED, Ordering::AcqRel, Ordering::Acquire), Err(PLACING))
    }
}

impl Job {
    /// Runs `f` on a worker.
    pub fn spawn(what: impl Into<String>, f: impl FnOnce() -> Outcome + Send + 'static) -> Job {
        Job::stoppable(what, |_| f())
    }

    /// The same for work that asks its [`Turn`] before it writes.
    pub fn stoppable(what: impl Into<String>, f: impl FnOnce(&Turn) -> Outcome + Send + 'static) -> Job {
        let (tx, rx) = channel();
        let turn = Turn::default();
        let own = turn.clone();
        let what = what.into();
        // If the thread cannot start, `tx` goes with the closure and the job reports failure.
        if let Err(e) = std::thread::Builder::new().name("splice-interchange".into()).spawn(move || {
            let _ = tx.send(f(&own));
        }) {
            log::error!("could not start a worker: {e}");
        }
        Job { what, rx, turn, for_tool: false }
    }

    /// Stops it: nothing will be written. Not (`false`) where it is already writing, which it
    /// finishes.
    pub fn stop(&self) -> bool {
        self.turn.stop()
    }

    /// The outcome, once finished (a worker that stopped without one is reported as failed).
    pub fn take(&self) -> Option<Outcome> {
        match self.rx.try_recv() {
            Ok(o) => Some(o),
            Err(std::sync::mpsc::TryRecvError::Empty) => None,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => Some(self.failed()),
        }
    }

    /// Waits for the outcome (tests).
    pub fn wait(&self, timeout: std::time::Duration) -> Option<Outcome> {
        match self.rx.recv_timeout(timeout) {
            Ok(o) => Some(o),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => None,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Some(self.failed()),
        }
    }

    fn failed(&self) -> Outcome {
        Outcome::Failed(format!("{}: the work stopped without finishing (see the log).", self.what))
    }
}

/// The kind of project a file holds, from its first bytes and name.
pub fn kind_of(path: &Path) -> Result<Kind, String> {
    use std::io::Read;
    let mut head = [0u8; 16];
    // (A pipe or a device is refused, never waited for.)
    let n = splice_nleprojects::cli::open_regular(path)
        .and_then(|mut f| f.read(&mut head))
        .map_err(|e| format!("Could not read {}: {e}", path.display()))?;
    Ok(match splice_nleprojects::cli::sniff(&head[..n]) {
        "premiere" => Kind::Premiere,
        _ => Kind::Resolve,
    })
}

fn options(index: i64) -> splice_nleprojects::cli::Options {
    splice_nleprojects::cli::Options { index, ..Default::default() }
}

fn strings(v: Option<&Json>) -> Vec<String> {
    v.and_then(Json::as_array)
        .map(|a| {
            a.iter()
                .map(|x| match x {
                    Json::String(s) => s.clone(),
                    other => other
                        .get("name")
                        .and_then(Json::as_str)
                        .map(str::to_string)
                        .unwrap_or_else(|| other.to_string()),
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Reads what a project holds (blocking; run it on a worker).
pub fn inspect(path: &Path) -> Result<Inspected, String> {
    let kind = kind_of(path)?;
    let v = splice_nleprojects::cli::inspect(path, &options(0)).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(Inspected {
        path: path.to_path_buf(),
        kind,
        name: v.get("name").and_then(Json::as_str).unwrap_or_default().to_string(),
        sequences: strings(v.get("sequences")),
        warnings: strings(v.get("warnings")),
    })
}

/// Where the copy of a Resolve library project kept when it was opened goes: named by the
/// SHA-256 it was opened with (the Resolve save seeds from it, wherever it saves).
pub fn kept_original(folder: &Path, sha256: &str) -> Option<PathBuf> {
    let ok = sha256.len() == 64 && sha256.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase());
    ok.then(|| folder.join(format!("{sha256}.db")))
}

/// Whether the kept library project `kept` is, byte for byte, the version opened (`sha256`).
fn is_original(kept: &Path, sha256: &str) -> bool {
    splice_nleprojects::resolve::source::file_sha256(kept).is_ok_and(|d| d == sha256)
}

/// Keeps a copy of the library project `db` as it was opened (`sha256`), in `folder`. A copy
/// already there is checked, and made again when it is damaged.
pub fn keep_original(db: &Path, sha256: &str, folder: &Path) -> Result<(), String> {
    let dest = kept_original(folder, sha256).ok_or("not a SHA-256")?;
    if dest.is_file() && is_original(&dest, sha256) {
        return Ok(());
    }
    // The user's own project: a folder only the user can enter, files only the user can read.
    crate::kept::private_folder(folder).map_err(|e| e.to_string())?;
    let (copy, digest) =
        splice_nleprojects::resolve::source::snapshot(db, folder, 6, std::time::Duration::from_millis(200))
            .map_err(|e| e.to_string())?;
    if digest != sha256 {
        // Resolve wrote the project since it was read: no copy of what was opened is kept.
        let _ = std::fs::remove_file(&copy);
        return Err("the project changed since it was read".into());
    }
    // Private and on disk before it takes its name.
    let settled = crate::kept::private_file(&copy)
        .and_then(|_| std::fs::OpenOptions::new().read(true).write(true).open(&copy))
        .and_then(|f| f.sync_all());
    if let Err(e) = settled {
        let _ = std::fs::remove_file(&copy);
        return Err(e.to_string());
    }
    std::fs::rename(&copy, &dest).map_err(|e| {
        let _ = std::fs::remove_file(&copy);
        e.to_string()
    })
}

/// Where the copy of an opened `.drp` goes: named by the SHA-256 it was opened with, beside the
/// copies of library projects (the same folder, bounds and clean-up: see [`crate::kept`]).
pub fn kept_drp(folder: &Path, sha256: &str) -> Option<PathBuf> {
    kept_original(folder, sha256).map(|p| p.with_extension("drp"))
}

/// The SHA-256 of the `.drp` at `path`, as opening it reports it.
fn drp_sha256(path: &Path) -> Result<String, String> {
    let v = splice_nleprojects::cli::open_any(path, &options(0)).map_err(|e| e.to_string())?;
    v.pointer("/resolveSource/sha256").and_then(Json::as_str).map(str::to_string).ok_or("not a Resolve project".into())
}

/// Keeps a copy of the `.drp` `drp` as it was opened (`sha256`), in `folder`, for the Resolve save
/// to seed from. Like [`keep_original`]: private to the user, made again only when it is
/// damaged, and not kept when the file is not the version that was opened.
pub fn keep_drp(drp: &Path, sha256: &str, folder: &Path) -> Result<(), String> {
    let dest = kept_drp(folder, sha256).ok_or("not a SHA-256")?;
    if dest.is_file() && verify_kept_drp(&dest, sha256).is_ok() {
        return Ok(());
    }
    let limit = splice_nleprojects::resolve::source::drp_limit() as u64;
    let meta = std::fs::metadata(drp).map_err(|e| e.to_string())?;
    if !meta.is_file() || meta.len() > limit {
        return Err("not a project file of a size Splice opens".into());
    }
    crate::kept::private_folder(folder).map_err(|e| e.to_string())?;
    // `resolve-<pid>-<n>.drp` until it is checked and named: a leftover is cleaned up with the rest.
    let copy = folder.join(format!("resolve-{}-drp.drp", std::process::id()));
    let _ = std::fs::remove_file(&copy);
    let made = (|| -> Result<(), String> {
        let mut from = splice_nleprojects::cli::open_regular(drp).map_err(|e| e.to_string())?;
        let mut to = std::fs::File::create(&copy).map_err(|e| e.to_string())?;
        crate::kept::private_file(&copy).map_err(|e| e.to_string())?;
        // Bounded: the file may be growing while it is read.
        let copied =
            std::io::copy(&mut std::io::Read::take(&mut from, limit + 1), &mut to).map_err(|e| e.to_string())?;
        if copied > limit {
            return Err("the project file grew past the size Splice opens".into());
        }
        to.sync_all().map_err(|e| e.to_string())?;
        if drp_sha256(&copy)? != sha256 {
            return Err("the project changed since it was read".into());
        }
        std::fs::rename(&copy, &dest).map_err(|e| e.to_string())
    })();
    if made.is_err() {
        let _ = std::fs::remove_file(&copy);
    }
    made
}

/// Checks the kept `.drp` `kept` is the version the project carries (`sha256`).
pub fn verify_kept_drp(kept: &Path, sha256: &str) -> Result<(), String> {
    let same = drp_sha256(kept).is_ok_and(|d| d == sha256);
    if same {
        Ok(())
    } else {
        Err("Splice's copy of the .drp this project was opened from is damaged or is not the version that was \
             opened. Open the .drp again."
            .into())
    }
}

/// Opens sequence or timeline `index` of a project (blocking). A library project, or a `.drp`, is
/// kept as it was opened in `keep` (see [`kept_original`], [`kept_drp`]).
pub fn open(path: &Path, index: i64, keep: Option<&Path>) -> Result<Opened, String> {
    let kind = kind_of(path)?;
    let mut value =
        splice_nleprojects::resolve::importer::for_native(|| splice_nleprojects::cli::open_any(path, &options(index)))
            .map_err(|e| format!("{}: {e}", path.display()))?;
    // The file as it was read (the project carries those very bytes).
    let disk = (kind == Kind::Premiere)
        .then(|| splice_nleprojects::premiere::original_sha256(&value))
        .flatten()
        .map(|sha256| OnDisk { sha256, ours: false, backup: None });
    if kind == Kind::Premiere {
        splice_nleprojects::premiere::mark_cuts(&mut value);
    }
    if let (Kind::Resolve, Some(folder)) = (kind, keep)
        && let Some(sha) = value.pointer("/resolveSource/sha256").and_then(Json::as_str)
    {
        let name_is = |n: &str| path.file_name().is_some_and(|f| f.eq_ignore_ascii_case(n));
        let kept = if name_is("project.db") {
            Some(keep_original(path, sha, folder))
        } else if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("drp")) {
            Some(keep_drp(path, sha, folder))
        } else {
            None
        };
        if let Some(Err(e)) = kept {
            log::warn!("no copy of {} kept for a Resolve save: {e}", splice_media::redact::Redacted(path));
        }
    }
    let mut notes = strings(value.get("compatibilityWarnings"));
    if kind == Kind::Premiere {
        notes.extend(splice_nleprojects::premiere::unseen_transitions(&value));
    }
    let mut imported = splice_model::migrate::import_reference(&value, splice_model::migrate::ImportOptions::default())
        .map_err(|e| format!("{}: {}", path.display(), e.message))?;
    if kind == Kind::Resolve {
        notes.extend(resolve_luts(&mut imported.project, &resolve_lut_folders()));
    }
    if !imported.report.off_grid.is_empty() {
        notes.push(format!("{} values were off the frame grid and were snapped.", imported.report.off_grid.len()));
    }
    notes.extend(imported.report.notes.iter().cloned());
    let project = imported.valid().map_err(|e| format!("{}: {}", path.display(), e.message))?;
    Ok(Opened { foreign: Foreign { kind, path: path.to_path_buf(), index, disk }, project, notes })
}

/// Where Resolve keeps its LUTs on this computer.
fn resolve_lut_folders() -> Vec<PathBuf> {
    let folders: &[&str] = if cfg!(windows) {
        &[r"C:\ProgramData\Blackmagic Design\DaVinci Resolve\Support\LUT"]
    } else if cfg!(target_os = "macos") {
        &["/Library/Application Support/Blackmagic Design/DaVinci Resolve/LUT"]
    } else {
        &["/opt/resolve/LUT", "/home/resolve/LUT"]
    };
    folders.iter().map(PathBuf::from).collect()
}

/// The LUTs that grades from Resolve end in (`resolveLut`, a file below its LUT folder), each read
/// once for all its clips. Returns what to say of those that are not here.
fn resolve_luts(project: &mut splice_model::schema::Project, folders: &[PathBuf]) -> Vec<String> {
    let mut wanted: std::collections::BTreeMap<String, Vec<usize>> = Default::default();
    for (i, c) in project.clips.iter().enumerate() {
        if let Some(name) = c.extra.get("resolveLut").and_then(Json::as_str) {
            wanted.entry(name.to_string()).or_default().push(i);
        }
    }
    let mut notes = Vec::new();
    // (Two names may be one file.)
    let mut read: std::collections::HashMap<PathBuf, Option<_>> = Default::default();
    for (name, clips) in wanted {
        let below = PathBuf::from(name.replace('\\', "/"));
        let inside = below.components().all(|c| matches!(c, std::path::Component::Normal(_)))
            && below.extension().is_some_and(|e| e.eq_ignore_ascii_case("cube"));
        let file = folders.iter().filter(|_| inside).map(|f| f.join(&below)).find(|f| f.is_file());
        let lut = file.map(|f| {
            let load = |f: &Path| crate::grade::read_cube(f).ok().map(crate::grade::shared);
            read.entry(f.canonicalize().unwrap_or(f)).or_insert_with_key(|f| load(f)).clone()
        });
        let lut = match lut {
            Some(Some(lut)) => lut,
            other => {
                let title = splice_nleprojects::resolve::grade::lut_name(&name);
                let title: String = title.chars().filter(|c| !c.is_control()).take(120).collect();
                let why = match other {
                    Some(_) => "could not be read",
                    _ => "is not in Resolve’s LUT folder on this computer",
                };
                notes.push(format!(
                    "{} clip(s) have the LUT “{title}” in their Color page grade. It {why}, so they open without it; load the .cube file on them to see it.",
                    clips.len()
                ));
                continue;
            }
        };
        for i in clips {
            let mut clip = project.clips.make_mut(i);
            clip.color.get_or_insert_default().lut = Some(lut.clone());
            // (By its name a save back knows it, and once it is taken off, that it was there.)
            clip.extra.insert("resolveLutLoaded".into(), crate::grade::lut_title(&lut).into());
        }
    }
    notes
}

/// The reference-shaped project the interchange crates read, with every media item's file
/// resolved as the application resolves it (relative paths against the project folder).
pub fn reference_json(project: &ValidProject, base: Option<&Path>) -> Json {
    let mut v = splice_model::migrate::export_reference(project);
    if let Some(media) = v.get_mut("media").and_then(Json::as_array_mut) {
        for m in media.iter_mut() {
            let id = m.get("id").and_then(Json::as_str).unwrap_or_default().to_string();
            let Some(item) = project.media.iter().find(|x| x.id.as_str() == id) else { continue };
            // The original's, also when it is missing (a proxy is never handed over).
            let found = crate::document::resolve_media(item, base).filter(|f| !f.proxy).map(|f| f.path);
            let original = || crate::document::named_path(crate::document::original_name(item)?, base);
            if let Some(path) = found.or_else(original) {
                // Ordinary, also when a project has it as Windows resolves it (`\\?\C:\x`): the
                // writers would take that for a file on a server.
                m["path"] = Json::from(crate::guard::plain(&path).to_string_lossy().into_owned());
            }
        }
    }
    v
}

/// A whole regular file (a pipe or a device is refused, never waited for), as far as 1 GiB.
fn read_plain(path: &Path) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let mut out = Vec::new();
    splice_nleprojects::cli::open_regular(path)?.take(1 << 30).read_to_end(&mut out)?;
    Ok(out)
}

/// How many copies of earlier versions are kept beside a Premiere project, the first one named
/// by [`premiere_backup`].
pub const BACKUP_COPIES: u32 = 99;

/// Holds `current`, the bytes of `dest` about to be replaced, in a copy beside it, and returns
/// that copy: the first `<name>.before-splice.prproj`, `-2`, `-3`... that already holds exactly
/// these bytes, or else the first that is free (written synced, renamed into place, for the same
/// users as `dest`, and read back equal). Never overwrites or deletes a copy; one that is not a
/// readable Premiere project (a folder, an incomplete copy) refuses the save, `dest` untouched.
fn keep_replaced(dest: &Path, current: &[u8]) -> Result<PathBuf, String> {
    for n in 1..=BACKUP_COPIES {
        let backup = premiere_backup_numbered(dest, n);
        let shown = backup.display();
        if backup.symlink_metadata().is_ok() {
            let held = if backup.is_file() { read_plain(&backup).ok() } else { None };
            match held {
                Some(b) if b == current => return Ok(backup),
                Some(b) if splice_nleprojects::premiere::open_project(&b, 0, &Default::default()).is_ok() => continue,
                _ => {
                    return Err(format!(
                        "{shown} is in the way of the backup and is not a readable Premiere project (a folder, or \
                         an incomplete copy): move it away and save back again. {} was not changed.",
                        dest.display()
                    ));
                }
            }
        }
        let name = backup.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let temp = backup.with_file_name(format!(".{name}.{}.partial", std::process::id()));
        let written = (|| -> std::io::Result<()> {
            use std::io::Write;
            let mut f = splice_media::place::create(&temp, dest)?;
            f.write_all(current)?;
            f.sync_all()?;
            drop(f);
            splice_media::place::like(&temp, dest);
            // A copy that appeared meanwhile is never replaced.
            splice_media::place::place_new(&temp, &backup)
        })();
        if let Err(e) = written {
            let _ = std::fs::remove_file(&temp);
            if backup.symlink_metadata().is_ok() {
                // Taken by another program since it was looked at: look again from this one.
                return keep_replaced(dest, current);
            }
            return Err(format!("Could not keep a copy of {} first ({e}); it was not changed.", dest.display()));
        }
        if read_plain(&backup).ok().as_deref() != Some(current) {
            return Err(format!("The copy {shown} does not read back as written; {} was not changed.", dest.display()));
        }
        return Ok(backup);
    }
    Err(format!(
        "{} already has {BACKUP_COPIES} copies of earlier versions beside it: move some away and save back again. It \
         was not changed.",
        dest.display()
    ))
}

/// The copy a first save back keeps of the Premiere project as it was.
pub fn premiere_backup(path: &Path) -> PathBuf {
    premiere_backup_numbered(path, 1)
}

/// Copy `n` of the earlier versions kept beside a Premiere project: `<name>.before-splice.prproj`,
/// then `<name>.before-splice-2.prproj`, `-3`...
pub fn premiere_backup_numbered(path: &Path, n: u32) -> PathBuf {
    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    if n <= 1 {
        path.with_file_name(format!("{stem}.before-splice.prproj"))
    } else {
        path.with_file_name(format!("{stem}.before-splice-{n}.prproj"))
    }
}

/// Saves `project` back into the Premiere project `dest` it was opened from (blocking): the
/// original carried in the project is edited, checked to read back, and replaces `dest` in one
/// rename; the version replaced is kept beside it first ([`premiere_backup`]). A refusal writes
/// nothing. The file must still be as the project was opened from it.
pub fn save_premiere(project: &ValidProject, dest: &Path, index: i64) -> Result<PathBuf, String> {
    save_premiere_in(project, dest, index, None)
}

/// [`save_premiere`] for a project whose folder is `base` (relative media paths are under it;
/// else the Premiere project's own folder). A media item's own file is the file written, as the
/// desktop editor holds it (nothing is written beside it: the project only names the file).
pub fn save_premiere_in(
    project: &ValidProject,
    dest: &Path,
    index: i64,
    base: Option<&Path>,
) -> Result<PathBuf, String> {
    save_premiere_checked(project, dest, index, base, None).map(|s| s.path)
}

/// [`save_premiere_in`] for a document that remembers what the file held when it last read or
/// wrote it (`disk`; none: the file the project carries). The save is refused, nothing changed,
/// when `dest` holds anything else (another program saved it since); a `dest` that is gone is
/// written; the version replaced is held by a copy beside it first, unless this document wrote it.
pub fn save_premiere_checked(
    project: &ValidProject,
    dest: &Path,
    index: i64,
    base: Option<&Path>,
    disk: Option<&OnDisk>,
) -> Result<Saved, String> {
    save_premiere_in_turn(project, dest, index, base, disk, &Turn::default())
}

/// The same, unless it is stopped before it writes (the copy of the file as it was included).
pub fn save_premiere_in_turn(
    project: &ValidProject,
    dest: &Path,
    index: i64,
    base: Option<&Path>,
    disk: Option<&OnDisk>,
    turn: &Turn,
) -> Result<Saved, String> {
    // (Premiere's subclips are not written: their clips are the original's.)
    let project = &splice_model::edit::subclips::flattened(project).0;
    let value = splice_model::migrate::export_reference(project);
    let folder = std::path::absolute(dest).ok().and_then(|d| d.parent().map(Path::to_path_buf));
    let local = splice_nleprojects::cli::LocalFiles {
        base: base.map(Path::to_path_buf).or_else(|| folder.clone()),
        project_dir: folder,
    };
    let bytes =
        splice_nleprojects::premiere::save_project_in(&value, &splice_nleprojects::cli::Roots::default(), Some(&local))
            .map_err(|e| format!("Premiere cannot take this project: {e}"))?;
    let expected = match disk {
        Some(d) => Some(d.sha256.clone()),
        None => splice_nleprojects::premiere::original_sha256(&value),
    };
    // What is there now: nothing (written fresh), or the very bytes Splice last saw.
    let shown = dest.display();
    let exists = dest.try_exists().map_err(|e| format!("Could not look at {shown}: {e}; it was not changed."))?;
    let (current, backup) = if exists {
        if !dest.metadata().is_ok_and(|m| m.is_file()) {
            return Err(format!("{shown} is not a file; it was not changed."));
        }
        let current = read_plain(dest).map_err(|e| format!("Could not read {shown}: {e}"))?;
        let digest = splice_nleprojects::cli::sha256_hex(&current);
        if expected.as_ref().is_some_and(|e| *e != digest) {
            return Err(format!(
                "{shown} was changed by another program since Splice opened it, so saving back would lose that \
                 work. Nothing was written. Open the project again, or move that file away and save back."
            ));
        }
        turn.place()?;
        let ours = disk.is_some_and(|d| d.ours && Some(&d.sha256) == Some(&digest));
        let backup = if ours { disk.and_then(|d| d.backup.clone()) } else { Some(keep_replaced(dest, &current)?) };
        (Some(digest), backup)
    } else {
        turn.place()?;
        (None, disk.and_then(|d| d.backup.clone()))
    };
    let check = |b: &[u8]| splice_nleprojects::premiere::open_project(b, index, &Default::default()).map(|_| ());
    // Once more, right before the rename: nothing else wrote the file meanwhile.
    let unchanged = || -> splice_nleprojects::Result<()> {
        let same = match &current {
            Some(was) => read_plain(dest).is_ok_and(|b| splice_nleprojects::cli::sha256_hex(&b) == *was),
            // (Not: anything that cannot be read.)
            None => dest.symlink_metadata().is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound),
        };
        if same {
            Ok(())
        } else {
            Err(splice_nleprojects::Error::invalid(format!(
                "{shown} was changed by another program just now. Nothing was written. Open the project again, or \
                 move that file away and save back."
            )))
        }
    };
    splice_nleprojects::cli::write_output_checked(
        dest,
        &bytes,
        &[],
        splice_nleprojects::cli::Output::Premiere,
        &check,
        &unchanged,
    )
    .map_err(|e| format!("Could not save {shown}: {e}"))?;
    let sha256 = splice_nleprojects::cli::sha256_hex(&bytes);
    Ok(Saved { path: dest.to_path_buf(), disk: OnDisk { sha256, ours: true, backup } })
}

/// How fades travel in an AAF.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fades {
    /// A dissolve to silence, as Media Composer and Premiere write them.
    Transition,
    /// In the clip-gain envelope.
    Gain,
}

/// The AAF turnover dialog's choices.
#[derive(Clone, Debug, PartialEq)]
pub struct AafSettings {
    /// The AAF file.
    pub path: PathBuf,
    /// Mono Broadcast WAVs with handles beside the AAF (else it links the original files).
    pub consolidate: bool,
    /// Handles in frames (consolidated).
    pub handle_frames: i64,
    pub fades: Fades,
    /// 48000 or 96000.
    pub sample_rate: i64,
    /// The media folder's name, beside the AAF (consolidated).
    pub media_folder: String,
    /// Only `[start, end)` of the timeline.
    pub range: Option<(Time, Time)>,
    /// The existing file the user confirmed replacing (it must be `path`'s file).
    pub replace: Option<PathBuf>,
    /// The existing file the dialog last asked about: its Replace button confirms that one.
    pub asked: Option<PathBuf>,
    /// Only the nested sequence open, chosen in the dialog (else the whole project, every open
    /// nest written back).
    pub this_sequence: bool,
    /// Nothing is replaced, the sound's folder is made new, and no question is asked (a tool's).
    pub only_new: bool,
    /// The sound's folder where `media_folder` is taken, and what may be replaced in it.
    pub place: Option<crate::turnovers::Place>,
    /// The folder the dialog last asked about, and the one the user said yes to.
    pub asked_folder: Option<String>,
    pub agreed_folder: Option<String>,
}

impl AafSettings {
    /// A linked turnover of the whole timeline, written as `name.aaf` in `folder`.
    pub fn new(name: &str, folder: &Path, rate: splice_model::FrameRate) -> AafSettings {
        let stem: String =
            name.chars().map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
        let path = folder.join(format!("{}.aaf", if stem.is_empty() { "turnover" } else { &stem }));
        AafSettings {
            media_folder: crate::turnovers::sound_folder(&path),
            path,
            consolidate: false,
            handle_frames: rate.frame_round(Time::from_secs(2)),
            fades: Fades::Transition,
            sample_rate: 48_000,
            range: None,
            replace: None,
            asked: None,
            this_sequence: false,
            only_new: false,
            place: None,
            asked_folder: None,
            agreed_folder: None,
        }
    }
}

/// What a turnover wrote.
#[derive(Clone, Debug, PartialEq)]
pub struct TurnoverReport {
    pub aaf: PathBuf,
    pub wavs: Vec<PathBuf>,
    /// The turnover report (the reference's text).
    pub text: String,
}

/// Writes an AAF turnover (blocking; run it on a worker).
pub fn turnover(project: &ValidProject, base: Option<&Path>, s: &AafSettings) -> Result<TurnoverReport, String> {
    turnover_in_turn(project, base, s, &Turn::default())
}

/// The same, unless it is stopped before it puts its files in place.
pub fn turnover_in_turn(
    project: &ValidProject,
    base: Option<&Path>,
    s: &AafSettings,
    turn: &Turn,
) -> Result<TurnoverReport, String> {
    use splice_aaf::{staging::OnlyNew, turnover};
    let json = reference_json(project, base);
    let mut options = serde_json::Map::new();
    options.insert(
        "aaf".into(),
        serde_json::json!({
            "sampleRate": s.sample_rate,
            "handleFrames": s.handle_frames,
            "fades": match s.fades { Fades::Transition => "transition", Fades::Gain => "gain" },
        }),
    );
    if let Some((a, b)) = s.range {
        options.insert("range".into(), serde_json::json!({"start": a.as_secs_f64(), "end": b.as_secs_f64()}));
    }
    // A file that appeared since the user chose the name is never replaced unasked.
    let agreed = s.replace.as_ref().is_some_and(|r| crate::guard::same_file(r, &s.path));
    let agreed = agreed && !s.only_new;
    let earlier = s.place.as_ref().and_then(|p| p.earlier.as_ref());
    let media_folder = s.place.as_ref().map_or(&s.media_folder, |p| &p.folder);
    let (cancelled, ready) =
        (|| turn.stopped(), || s.place.as_ref().map_or(Ok(()), |p| p.check()).and_then(|()| turn.place()));
    let hooks = splice_aaf::consolidate::Hooks {
        cancelled: Some(&cancelled),
        before_publish: Some(&ready),
        only_new: OnlyNew::But {
            files: earlier.into_iter().flatten().chain(agreed.then_some(&s.path)).cloned().collect(),
            folder: earlier.is_none(),
        },
        ..Default::default()
    };
    let export = turnover::Export { options, hooks, ..Default::default() };
    let name = s.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    if s.consolidate {
        let folder = s.path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
        let (_data, plan, wavs) = turnover::consolidated(
            &json,
            &export,
            folder,
            media_folder,
            Some(&s.path),
            &splice_aaf::consolidate::AudioSource,
        )
        .map_err(|e| e.0)?;
        let mut files = vec![name];
        files.extend(
            wavs.iter()
                .map(|w| format!("{media_folder}/{}", w.file_name().map(|n| n.to_string_lossy()).unwrap_or_default())),
        );
        Ok(TurnoverReport { aaf: s.path.clone(), wavs, text: in_our_words(turnover::report_text(&plan, &files)) })
    } else {
        let (data, plan) = turnover::linked(&json, &export).map_err(|e| e.0)?;
        let failed = |e: &dyn std::fmt::Display| format!("Could not write the AAF: {e}");
        if let Some(folder) = s.path.parent() {
            std::fs::create_dir_all(folder).map_err(|e| failed(&e))?;
        }
        turn.place()?;
        let dest = if agreed { Dest::Replaces(s.path.clone()) } else { Dest::New(s.path.clone()) };
        crate::guard::publish(&dest, &data).map_err(|e| failed(&e))?;
        Ok(TurnoverReport {
            aaf: s.path.clone(),
            wavs: Vec::new(),
            text: in_our_words(turnover::report_text(&plan, &[name])),
        })
    }
}

/// A report as the user reads it. The writers word it as the reference application does, where media
/// are linked or uploaded; here every file is used where it is, and none of those is "not linked".
pub(crate) fn in_our_words(report: String) -> String {
    report.replace("path recorded in the project (not linked in Splice)", "file at")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// Clips whose grades end in the same LUT of Resolve have one copy of it; a LUT that is not
    /// below its folder, or is none, is named.
    #[test]
    fn a_grades_lut_is_read_once_from_resolves_folder() {
        let dir = std::env::temp_dir().join(format!("splice-resolve-luts-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("LUT/Film Looks")).unwrap();
        let cube = "LUT_3D_SIZE 2\n0 0 0\n1 0 0\n0 1 0\n1 1 0\n0 0 1\n1 0 1\n0 1 1\n1 1 1\n";
        std::fs::write(dir.join("LUT/Film Looks/Warm.cube"), cube).unwrap();
        std::fs::write(dir.join("LUT/Bad.cube"), "no table").unwrap();
        std::fs::write(dir.join("Outside.cube"), cube).unwrap();
        let outside = dir.join("Outside.cube").to_string_lossy().into_owned();
        let luts = [
            r"Film Looks\Warm.cube",
            "Film Looks/Warm.cube",
            r"..\Outside.cube",
            &outside,
            "Bad.cube",
            "Gone.cube",
            "Bad.dat",
        ];
        let clips: Vec<Json> = (0..9)
            .map(|i| {
                let mut c = serde_json::json!({"id": format!("c{i}"), "type": "title", "mediaId": null, "title": "a", "track": 1,
                    "start": i, "duration": 1, "in": 0, "color": {"saturation": 80}});
                if i > 0 {
                    c["resolveLut"] = luts[if i < 3 { 0 } else { i - 2 }].into();
                }
                c
            })
            .collect();
        let project =
            serde_json::json!({"name": "a", "width": 1920, "height": 1080, "fps": 24, "media": [], "clips": clips});
        let mut p = splice_model::migrate::import_reference(&project, Default::default()).unwrap().project;
        let notes = resolve_luts(&mut p, &[dir.join("nowhere"), dir.join("LUT")]);
        let of = |i: usize| p.clips[i].color.as_ref().and_then(|c| c.lut.clone());
        assert!(of(0).is_none());
        let first = of(1).expect("read");
        assert!(std::sync::Arc::ptr_eq(&first, &of(2).unwrap()));
        assert_eq!(crate::grade::lut_title(&first), "Warm");
        assert_eq!(p.clips[1].color.as_ref().unwrap().saturation, Some(80.0));
        // Written with the other slash it is the same file.
        assert!(std::sync::Arc::ptr_eq(&first, &of(3).unwrap()));
        assert_eq!(
            (p.clips[1].extra.get("resolveLutLoaded"), p.clips[4].extra.get("resolveLutLoaded")),
            (Some(&Json::from("Warm")), None)
        );
        assert!((4..9).all(|i| of(i).is_none()));
        assert_eq!(notes.len(), 5, "{notes:?}");
        assert!(notes.iter().any(|n| n.starts_with("1 clip(s) have the LUT “Bad”") && n.contains("could not be read")));
        assert!(notes.iter().any(|n| n.contains("“Gone”") && n.contains("is not in Resolve’s LUT folder")));
        ValidProject::check(p).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Stopped before it writes, a job writes nothing; one that writes is not stopped, and what
    /// came of it is there.
    #[test]
    fn a_job_is_stopped_until_it_begins_to_write() {
        let long = Duration::from_secs(20);
        let (go, wait) = channel::<()>();
        let (tell, wrote) = channel();
        let job = Job::stoppable("a", move |turn| {
            let _ = wait.recv();
            let may = turn.place();
            let _ = tell.send((may.is_ok(), turn.stopped()));
            Outcome::Failed("never seen".into())
        });
        assert!(job.stop());
        go.send(()).unwrap();
        assert_eq!(wrote.recv_timeout(long), Ok((false, true)));

        let (tell, writes) = channel();
        let job = Job::stoppable("b", move |turn| {
            turn.place().unwrap();
            let _ = tell.send(());
            std::thread::sleep(Duration::from_millis(100));
            turn.place().unwrap();
            Outcome::Failed("written".into())
        });
        writes.recv_timeout(long).unwrap();
        assert!(!job.stop() && !job.stop());
        assert!(matches!(job.wait(long), Some(Outcome::Failed(e)) if e == "written"));
    }
}
