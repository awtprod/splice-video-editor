//! The open project: its file, the editing session (undo history) from `splice-model`, whether
//! it has unsaved changes, autosave and crash recovery.
//!
//! Projects are saved in the native format (`splice_model::migrate::save_native`). A project
//! from the reference application is migrated on open (`open_any`) and saved in the native
//! format under a new name, never over the original. Its look is kept by the colour rule in
//! `docs/native/architecture.md`: once each source has been probed, a source with no matrix tag
//! and no `colorMatrix` (or one tagged SMPTE 240M or FCC) gets `colorMatrix: bt601`.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use splice_model::edit::session::{Editor, renamed_files};
use splice_model::migrate::{open_any, save_native};
use splice_model::schema::{MediaKind, Project};
use splice_model::{FrameRate, MediaId, ValidProject};
use splice_nleprojects::cli::sha256_hex;

/// The extension of native projects.
pub const EXTENSION: &str = "splice";

/// Where a document came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Origin {
    /// Made in this session.
    New,
    /// A native project file.
    Native,
    /// A reference-application project, migrated on open (saving asks for a new name).
    Reference,
    /// Recovered from an autosave after a crash.
    Recovered,
}

/// The open project.
pub struct Document {
    /// The project file (`None` until saved).
    pub path: Option<PathBuf>,
    /// The session: project, playhead, selection, undo history.
    pub editor: Editor,
    /// Where it came from.
    pub origin: Origin,
    /// Notes from migration (off-grid values snapped, a literal rate read exactly).
    pub notes: Vec<String>,
    /// The reference project this was migrated from (never written to).
    pub source_path: Option<PathBuf>,
    saved: ValidProject,
    /// What the project file held when this document last read or wrote it (the SHA-256 of its
    /// bytes): a save replaces only that. `None`: no file yet, or not known.
    pub disk: Option<String>,
    /// Media whose colour rule is still to be applied (reference imports, until probed).
    pub colour_pending: HashSet<MediaId>,
    autosave_key: String,
    /// Where autosaves go (the settings folder's `autosave`).
    pub autosave_dir: PathBuf,
    autosaved: Option<ValidProject>,
    /// The levels last autosaved one file each (open nests that did not write back).
    autosaved_levels: Vec<ValidProject>,
    /// The generation of level writes sent to the writer and not yet answered.
    levels_pending: Option<u64>,
    last_autosave: Instant,
    /// When the recovery files were last looked for on disk (see [`Document::autosave_due`]).
    looked: std::cell::Cell<Option<Instant>>,
    /// The last generation handed out (each snapshot for a write gets a new, higher one).
    next_generation: u64,
    /// The generation of the state on disk in the project file.
    pub saved_generation: u64,
    /// The generation of the last autosave asked for.
    pub autosaved_generation: u64,
    /// Every recovery file this document has written (all named for this run).
    recovery_files: Vec<PathBuf>,
    /// Recovery files of another run whose work this document recovered: deleted only once
    /// that work has been saved.
    adopted: Vec<PathBuf>,
    /// The state of a save under way, and its generation: an autosave of that same state would only
    /// duplicate it.
    saving: Option<(u64, ValidProject)>,
    /// The Premiere or Resolve project this was opened from (read only; a Premiere project can
    /// be saved back into, see [`crate::interchange`]).
    pub foreign: Option<crate::interchange::Foreign>,
    /// The nested sequences stepped into, outermost first: the editor holds the innermost one's
    /// sequence, and each frame the sequence around it (`nested.js`'s stack).
    pub nests: Vec<NestFrame>,
    /// It is somebody else's, who shares it ([`crate::together`]) and keeps it: nothing in it is
    /// unsaved here.
    shared: bool,
    /// Where it is a copy of what somebody else shares: the names of files that saving it has
    /// changed, each with what it is there.
    shared_names: Option<HashMap<String, String>>,
    /// The whole project with every open nest written back, for the levels it was made from.
    root_cache: std::cell::RefCell<Option<RootCache>>,
}

/// The levels a merged project was made from, and what merging them gave.
type RootCache = (Vec<ValidProject>, Result<ValidProject, String>);

/// A nested sequence stepped into: the sequence around it as it was left.
pub struct NestFrame {
    /// The sequence around the nest: its project, undo history, playhead and selection.
    pub parent: Editor,
    /// The media item holding the nest.
    pub media: MediaId,
    /// The nest's name.
    pub name: String,
    /// The nest's sequence when it was opened (unchanged: nothing to write back).
    pub entered: ValidProject,
    /// The clips selected around it.
    pub selection: Vec<splice_model::ClipId>,
    /// The nest's sequence id (`nestedSequence`).
    pub sequence: Option<String>,
}

/// What [`Document::apply_colour_rule`] needs to know about a probed source: the engine's
/// reading of its first picture.
pub use splice_engine::reference::ProbedColour;

impl Document {
    /// Every editor that is open: those around the open sequence, and its own.
    pub(crate) fn editors(&mut self) -> impl Iterator<Item = &mut Editor> {
        self.nests.iter_mut().map(|f| &mut f.parent).chain([&mut self.editor])
    }

    /// [`Editor::join`] for the open sequence and those around it.
    pub(crate) fn join(&mut self, on: bool) {
        self.editors().for_each(|e| e.join(on));
    }

    /// [`Editor::end_joined`] for all of them.
    pub(crate) fn end_joined(&mut self) {
        self.editors().for_each(|e| e.end_joined());
    }

    /// A new, empty project.
    pub fn new(name: &str, width: u32, height: u32, rate: FrameRate) -> Document {
        let project = ValidProject::check(Project::new(name, width, height, rate)).expect("a new project is valid");
        Document::from_project(project, None, Origin::New, Vec::new())
    }

    /// A document for a project made elsewhere (generated sequences, tests); unsaved.
    pub fn from_valid(project: ValidProject) -> Document {
        Document::from_project(project, None, Origin::New, Vec::new())
    }

    fn from_project(project: ValidProject, path: Option<PathBuf>, origin: Origin, notes: Vec<String>) -> Document {
        let key = autosave_key(path.as_deref());
        let mut editor = Editor::new(project.clone());
        editor.selected = None;
        Document {
            path,
            editor,
            origin,
            notes,
            source_path: None,
            saved: project,
            disk: None,
            colour_pending: HashSet::new(),
            autosave_key: key,
            autosave_dir: autosave_dir(),
            autosaved: None,
            autosaved_levels: Vec::new(),
            levels_pending: None,
            last_autosave: Instant::now(),
            looked: Default::default(),
            next_generation: 0,
            saved_generation: 0,
            autosaved_generation: 0,
            recovery_files: Vec::new(),
            adopted: Vec::new(),
            saving: None,
            foreign: None,
            nests: Vec::new(),
            shared: false,
            shared_names: None,
            root_cache: Default::default(),
        }
    }

    /// Opens a native or reference project. A reference project is migrated: its path is not
    /// kept (saving asks where), and its sources are queued for the colour rule.
    pub fn open(path: &Path) -> Result<Document, String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("Could not read {}: {e}", path.display()))?;
        let reference =
            serde_json::from_str::<serde_json::Value>(&text).map(|v| v.get("schemaVersion").is_none()).unwrap_or(false);
        let imported = open_any(&text).map_err(|e| format!("Could not open {}: {}", path.display(), e.message))?;
        let mut notes: Vec<String> = imported.report.notes.clone();
        if !imported.report.off_grid.is_empty() {
            notes.push(format!("{} values were off the frame grid and were snapped.", imported.report.off_grid.len()));
        }
        let project = ValidProject::check(imported.project)
            .map_err(|e| format!("Could not open {}: {}", path.display(), e.message))?;
        if reference {
            Ok(Document::migrated(project, path, notes))
        } else {
            let mut d = Document::from_project(project, Some(path.to_path_buf()), Origin::Native, notes);
            d.disk = Some(sha256_hex(text.as_bytes()));
            Ok(d)
        }
    }

    /// A project migrated from another format (`path`, which is never written): unsaved, its
    /// picture sources queued for the reference colour rule.
    pub fn migrated(project: ValidProject, path: &Path, notes: Vec<String>) -> Document {
        let pending = project
            .media
            .iter()
            .filter(|m| m.kind == MediaKind::Video && m.still != Some(true))
            .map(|m| m.id.clone())
            .collect();
        let mut d = Document::from_project(project, None, Origin::Reference, notes);
        d.colour_pending = pending;
        d.source_path = Some(path.to_path_buf());
        // It has no native file yet: it counts as changed.
        d.saved = blank();
        d
    }

    /// A project that somebody else shares. `file`: its file, if that is on this computer: media is
    /// named from there, and a copy never goes over it.
    pub(crate) fn joined(project: ValidProject, file: Option<PathBuf>) -> Document {
        let mut d = Document::from_project(project, None, Origin::New, Vec::new());
        (d.source_path, d.shared, d.shared_names) = (file, true, Some(HashMap::new()));
        d
    }

    /// Whether somebody else shares it.
    pub fn is_shared(&self) -> bool {
        self.shared
    }

    /// It is a copy of the user's own from now on, which is saved nowhere.
    pub(crate) fn no_longer_shared(&mut self) {
        (self.shared, self.saved) = (false, blank());
    }

    /// It is shared again. If it was saved meanwhile, that is another file from now on: the names it
    /// has there are nobody's here.
    pub(crate) fn shared_again(&mut self) {
        let names = self.shared_names.replace(HashMap::new()).unwrap_or_default();
        if !names.is_empty() {
            self.rename_files(&|v| names.get(v).cloned());
        }
        (self.path, self.disk, self.origin, self.shared) = (None, None, Origin::New, true);
        self.autosave_key = autosave_key(None);
    }

    /// `root`, the whole project, with the names that files have where it is shared.
    pub(crate) fn as_shared(&self, root: &ValidProject) -> ValidProject {
        let names = self.shared_names.as_ref().filter(|names| !names.is_empty());
        names.and_then(|names| renamed_files(root, &|v| names.get(v).cloned())).unwrap_or_else(|| root.clone())
    }

    /// The files by other names in every state of every open sequence ([`Editor::rename_files`]).
    fn rename_files(&mut self, name: &dyn Fn(&str) -> Option<String>) {
        self.editor.rename_files(name);
        for f in &mut self.nests {
            f.parent.rename_files(name);
            f.entered = renamed_files(&f.entered, name).unwrap_or(f.entered.clone());
        }
    }

    /// The current project.
    pub fn project(&self) -> &ValidProject {
        self.editor.project()
    }

    /// The whole project: the sequence open, written back into every nest around it (what is
    /// saved, exported as a whole and checked against). Kept for the levels it was made from, so
    /// the same state is the same value. An error when the open nests do not write back: then
    /// nothing counts as saved and nothing is written (never an older state in its place).
    pub fn root_project(&self) -> Result<ValidProject, String> {
        if self.nests.is_empty() {
            return Ok(self.project().clone());
        }
        let levels: Vec<ValidProject> =
            self.nests.iter().map(|f| f.parent.project().clone()).chain([self.project().clone()]).collect();
        if let Some((key, root)) = self.root_cache.borrow().as_ref()
            && key.len() == levels.len()
            && key.iter().zip(&levels).all(|(a, b)| ValidProject::ptr_eq(a, b))
        {
            return root.clone();
        }
        // (A nest in which nothing was done is as it stands in the sequence around it, as when it is
        // left: written back all the same, its length would be worked out anew.)
        let mut root = Ok(self.project().clone());
        for f in self.nests.iter().rev() {
            let Ok(child) = &root else { break };
            root = if ValidProject::ptr_eq(child, &f.entered) || *child == f.entered {
                Ok(f.parent.project().clone())
            } else {
                ValidProject::check(splice_model::edit::nest::with_nest(f.parent.project(), &f.media, child))
            };
        }
        let root = root.map_err(|e| {
            log::warn!("the open nests do not write back: {}", e.message);
            format!("The open nested sequences cannot be written back into the project: {}.", e.message)
        });
        *self.root_cache.borrow_mut() = Some((levels, root.clone()));
        root
    }

    /// Unsaved changes (in any open nest too). Work that cannot be written back is unsaved.
    pub fn dirty(&self) -> bool {
        if self.shared {
            return false;
        }
        match self.root_project() {
            Ok(root) => !ValidProject::ptr_eq(&root, &self.saved) && root != self.saved,
            Err(_) => true,
        }
    }

    /// The window title's name.
    pub fn title(&self) -> String {
        let name = match &self.path {
            None if self.shared => {
                format!("{} (shared)", self.suggested_name().trim_end_matches(&format!(".{EXTENSION}")))
            }
            Some(p) => p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
            None if !self.project().name.is_empty() => self.project().name.clone(),
            None => "Untitled".into(),
        };
        format!("{}{name}", if self.dirty() { "• " } else { "" })
    }

    /// The folder relative media paths resolve against: the project file's, or the reference
    /// project's it was migrated from.
    pub fn base_dir(&self) -> Option<&Path> {
        self.path.as_deref().or(self.source_path.as_deref()).and_then(Path::parent)
    }

    /// Where a save would write: `path`, or the document's own file; a path without an
    /// extension gets `.splice`. Refuses the reference project the document was migrated from:
    /// Splice never writes the native format over the original.
    pub fn save_target(&self, path: Option<&Path>) -> Result<PathBuf, String> {
        let mut path = match path.or(self.path.as_deref()) {
            Some(p) => in_full(p),
            None => return Err("Choose where to save the project.".into()),
        };
        if path.extension().is_none() {
            path.set_extension(EXTENSION);
        }
        if let Some(source) = &self.source_path
            && same_file(source, &path)
        {
            let what = if self.origin == Origin::New {
                "project this is a copy of"
            } else {
                "reference project this was opened from"
            };
            return Err(format!(
                "{} is the {what}; Splice does not write over it. Choose another name.",
                path.display()
            ));
        }
        Ok(path)
    }

    /// The default file name for Save As: the project file's, or the reference project's with
    /// the native extension (never the reference file itself).
    pub fn suggested_name(&self) -> String {
        let from = self.path.as_deref().or(self.source_path.as_deref());
        let stem = from
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .map(|n| n.trim_end_matches(".json").trim_end_matches(&format!(".{EXTENSION}")).to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                if self.project().name.is_empty() { "Untitled".into() } else { self.project().name.clone() }
            });
        format!("{stem}.{EXTENSION}")
    }

    /// A snapshot of the current state with a new, higher generation.
    fn snapshot(&mut self) -> Result<(u64, ValidProject), String> {
        let project = self.root_project()?;
        let generation = crate::writer::next_generation();
        self.next_generation = generation;
        Ok((generation, project))
    }

    /// The writer job for a save of the current state to `target` (from [`Document::save_target`]):
    /// a new generation, the recovery files a successful save makes stale, and where the saved
    /// generation is recorded.
    pub fn save_job(
        &mut self,
        target: PathBuf,
        then: Option<crate::dialogs::Then>,
    ) -> Result<crate::writer::WriteJob, String> {
        let (generation, project) = self.snapshot()?;
        self.saving = Some((generation, project.clone()));
        // Saving into another folder: the copy written has its relative media paths rewritten
        // to name the same files from there. The open document changes only once the write has
        // succeeded (`saved_as`).
        let project = match target.parent() {
            Some(dir) => self.names_from(dir).and_then(|n| renamed_files(&project, &n)).unwrap_or(project),
            None => project,
        };
        let key = autosave_key(Some(&target));
        let mut recovery = self.recovery_files.clone();
        recovery.push(self.autosave_dir.join(format!("{}.{EXTENSION}", self.autosave_key)));
        recovery.push(self.autosave_dir.join(format!("{key}.{EXTENSION}")));
        recovery.sort();
        recovery.dedup();
        let record = self.autosave_dir.join(format!("{key}.saved.json"));
        // (Another file than its own was chosen just now, and what is there agreed to.)
        let over = self.disk.clone().filter(|_| self.path.as_deref().is_some_and(|own| same_file(own, &target)));
        Ok(crate::writer::WriteJob {
            kind: crate::writer::JobKind::Save { then, recovery, adopted: self.adopted.clone(), record, over },
            path: target,
            generation,
            project,
        })
    }

    /// Saves synchronously through a writer of its own (tests and tools).
    pub fn save(&mut self, path: Option<&Path>) -> Result<PathBuf, String> {
        let target = self.save_target(path)?;
        let job = self.save_job(target.clone(), None)?;
        let mut w = crate::writer::Writer::new(None);
        w.send(job);
        match w.wait(Duration::from_secs(60)) {
            Some(crate::writer::WriteDone::Saved { path, generation, project, result, .. }) => {
                self.saved_as(&path, project, generation, result?);
                Ok(path)
            }
            Some(crate::writer::WriteDone::Changed(c)) => {
                self.save_failed();
                Err(c.why())
            }
            _ => Err(format!("Could not save {}", target.display())),
        }
    }

    /// Records a finished save of `project` (the snapshot of `generation`) to `path`: the
    /// document is clean if nothing changed since and now belongs to that file. A result older
    /// than one already recorded changes nothing. `disk` is what the file holds now
    /// ([`Document::disk`]).
    pub fn saved_as(&mut self, path: &Path, project: ValidProject, generation: u64, disk: String) {
        if generation < self.saved_generation {
            return;
        }
        self.saved_generation = generation;
        self.saving.take_if(|s| s.0 <= generation);
        if self.shared {
            // (The line came back while a copy was written: that is a file of its own.)
            return;
        }
        self.disk = Some(disk);
        // Now that the copy in the new folder exists, the open document takes its folder and
        // the media paths that resolve from it: in every state that undo and redo bring back, and
        // in the sequences around an open nest. Not an undo step: it is part of the save.
        if let Some(name) = path.parent().and_then(|dir| self.names_from(dir)) {
            // (What a file is called from now on may be what another was called until now.)
            let before = self.shared_names.take();
            let names = std::cell::RefCell::new(before.clone().unwrap_or_default());
            self.rename_files(&|v| {
                let new = name(v)?;
                let there = before.as_ref().and_then(|b| b.get(v)).map_or(v, String::as_str);
                names.borrow_mut().insert(new.clone(), there.into());
                Some(new)
            });
            self.shared_names = before.map(|_| names.into_inner());
        }
        self.autosave_key = autosave_key(Some(path));
        // The recovered work is saved: the writer removed the other run's recovery files.
        self.adopted.clear();
        // The writer removed recovery files not newer than this save: an autosave of a state at
        // or before it must be written again if that state comes back (redo).
        if self.autosaved_generation <= generation {
            self.autosaved = None;
            // The writer removed the level files too: they must be written again if that state
            // comes back (redo).
            self.autosaved_levels.clear();
        }
        self.saved = project;
        self.path = Some(path.to_path_buf());
        self.origin = Origin::Native;
    }

    /// Whether an autosave is due (`every` passed with unsaved, not yet autosaved changes).
    pub fn autosave_due(&self, every: Duration) -> bool {
        if every.is_zero() || self.last_autosave.elapsed() < every {
            return false;
        }
        // (Asked on every frame: whether the files are still there is looked at now and then.)
        let look = self.looked.get().is_none_or(|t| t.elapsed() >= every.min(Duration::from_secs(5)));
        if look {
            self.looked.set(Some(Instant::now()));
        }
        self.needs_autosave_if(look)
    }

    fn needs_autosave(&self) -> bool {
        self.needs_autosave_if(true)
    }

    /// [`Document::needs_autosave`], where files already written are taken to be there unless
    /// `look` says to look on disk.
    fn needs_autosave_if(&self, look: bool) -> bool {
        match self.root_project() {
            Ok(root) => {
                let same = |s: Option<&ValidProject>| s.is_some_and(|a| ValidProject::ptr_eq(a, &root));
                // (An autosave of this state counts only while its files are there: another
                // program, or an older Splice, may have removed them since.)
                self.dirty()
                    && !same(self.saving.as_ref().map(|s| &s.1))
                    && (!same(self.autosaved.as_ref()) || look && self.recovery_gone())
            }
            // The open nests do not write back: every level is kept, unless exactly these levels
            // are in their recovery files on disk now (whatever removed or replaced them since).
            Err(_) => {
                !(same_levels(&self.autosaved_levels, &self.levels())
                    && (!look || self.levels_pending.is_some() || self.recovery_files_present()))
            }
        }
    }

    /// The state was autosaved and the write is over, but its recovery files are not on disk now.
    fn recovery_gone(&self) -> bool {
        self.levels_pending.is_none() && !self.recovery_files_present()
    }

    /// The recovery files the current state needs are all on disk.
    fn recovery_files_present(&self) -> bool {
        self.recovery_parts().iter().all(|(f, ..)| f.is_file() && f.with_extension("json").is_file())
    }

    /// The open nests do not write back and their levels are not all kept in recovery files on
    /// disk: an autosave is needed now (not on the timer).
    pub fn needs_level_recovery(&self) -> bool {
        !self.nests.is_empty() && self.root_project().is_err() && self.needs_autosave()
    }

    /// Keeps the current state in recovery now, synchronously, and returns the files it is in,
    /// each checked to be on disk (an error if any could not be written).
    pub fn keep_in_recovery_now(&mut self) -> Result<Vec<PathBuf>, String> {
        if self.needs_autosave() {
            let jobs = self.take_autosave();
            let generation = jobs.first().map_or(0, |j| j.generation);
            let n = jobs.len();
            let mut w = crate::writer::Writer::new(None);
            for job in jobs {
                w.send(job);
            }
            for _ in 0..n {
                match w.wait(Duration::from_secs(60)) {
                    Some(crate::writer::WriteDone::Autosaved { result: Ok(()), .. }) => {
                        self.autosave_answered(generation)
                    }
                    Some(crate::writer::WriteDone::Autosaved { result: Err(e), .. }) => {
                        self.autosave_failed(generation);
                        return Err(e);
                    }
                    _ => {
                        self.autosave_failed(generation);
                        return Err("the recovery write did not finish".into());
                    }
                }
            }
        }
        let files: Vec<PathBuf> = self.recovery_parts().into_iter().map(|(f, ..)| f).collect();
        match files.iter().find(|f| !f.is_file()) {
            Some(missing) => Err(format!("{} was not written", missing.display())),
            None => Ok(files),
        }
    }

    /// The sequences open, outermost (the main sequence) first, as they are now.
    pub(crate) fn levels(&self) -> Vec<ValidProject> {
        self.nests.iter().map(|f| f.parent.project().clone()).chain([self.project().clone()]).collect()
    }

    /// What the recovery files of the current state hold, one file each: the whole project; or,
    /// when the open nests do not write back, every level as it is (the main sequence as it was
    /// left, then each open nest), so nothing is lost. Each is (file, project, marker level,
    /// name).
    fn recovery_parts(&self) -> Vec<(PathBuf, ValidProject, u32, String)> {
        let main = self.autosave_dir.join(format!("{}.{EXTENSION}", self.autosave_key));
        match self.root_project() {
            Ok(root) => {
                let name = root.name.clone();
                vec![(main, root, 0, name)]
            }
            Err(_) => {
                let levels = self.levels();
                let main_name = levels[0].name.clone();
                let mut path = main_name.clone();
                let mut out = vec![(main, levels[0].clone(), 0, main_name)];
                for (i, (level, frame)) in levels.iter().skip(1).zip(&self.nests).enumerate() {
                    path = format!("{path} › {}", frame.name);
                    let name = format!("{path} (an open nested sequence that could not be written back)");
                    out.push((self.level_file(i as u32 + 1), level.clone(), i as u32 + 1, name));
                }
                out
            }
        }
    }

    /// The recovery file of open nest level `level` (named for this run, as the main one).
    fn level_file(&self, level: u32) -> PathBuf {
        let tag = format!("-{}", session_tag());
        let base = self.autosave_key.strip_suffix(&tag).unwrap_or(&self.autosave_key);
        self.autosave_dir.join(format!("{base}-nest{level}{tag}.{EXTENSION}"))
    }

    /// The writer jobs for an autosave of the current state, if one is needed: one file, or one
    /// per open level when the nests do not write back. Each marker names the project file
    /// (none for a nest level, which must never be saved over it), the protected reference
    /// original, the session and the generation.
    pub fn take_autosave(&mut self) -> Vec<crate::writer::WriteJob> {
        self.last_autosave = Instant::now();
        if !self.needs_autosave() {
            return Vec::new();
        }
        let generation = crate::writer::next_generation();
        self.next_generation = generation;
        let parts = self.recovery_parts();
        let whole = parts.len() == 1;
        if whole {
            self.autosaved = Some(parts[0].1.clone());
            self.autosaved_levels.clear();
        } else {
            self.autosaved_levels = self.levels();
        }
        // Until the writer answers, the files may not be there yet.
        self.levels_pending = Some(generation);
        // Before any file of this run is written: other copies of Splice must see it is alive.
        hold_live(&self.autosave_dir);
        self.autosaved_generation = generation;
        // This run's nest-level files go once the whole project is on disk, not before: the
        // writer deletes them after it has written the project (they stay on the list, so a
        // discard still finds one a late job wrote).
        let obsolete: Vec<PathBuf> =
            if whole { self.recovery_files.iter().filter(|f| is_level_file(f)).cloned().collect() } else { Vec::new() };
        let mut jobs = Vec::new();
        for (file, project, level, name) in parts {
            if !self.recovery_files.contains(&file) {
                self.recovery_files.push(file.clone());
            }
            let mut job = self.recovery_write(file, project, level, name, generation);
            if let crate::writer::JobKind::Autosave { obsolete: o, .. } = &mut job.kind {
                o.clone_from(&obsolete);
            }
            jobs.push(job);
        }
        jobs
    }

    fn recovery_write(
        &self,
        file: PathBuf,
        project: ValidProject,
        level: u32,
        name: String,
        generation: u64,
    ) -> crate::writer::WriteJob {
        let marker = Recovery {
            project: if level == 0 { self.path.clone() } else { None },
            saved_at: unix_now(),
            name,
            protected_original: self.source_path.clone(),
            session: session_id().to_string(),
            generation,
            level,
            base: if level == 0 { self.disk.clone() } else { None },
            level_of: (level > 0).then(|| self.nests.first().map(|f| f.parent.project().name.clone())).flatten(),
        };
        crate::writer::WriteJob {
            kind: crate::writer::JobKind::Autosave { marker, obsolete: Vec::new() },
            path: file,
            generation,
            project,
        }
    }

    /// A save failed: its state is not on disk, so autosaves of it are needed again.
    pub fn save_failed(&mut self) {
        self.saving = None;
    }

    /// Whether the project is being written to its file just now.
    pub(crate) fn is_saving(&self) -> bool {
        self.saving.is_some()
    }

    /// The recovery write for the current state when it has unsaved changes (as an autosave
    /// writes it), made without changing what the document knows of its autosaves: written at once
    /// when the Windows session ends ([`crate::session_end`]).
    pub fn recovery_job(&self) -> Vec<crate::writer::WriteJob> {
        if !self.dirty() {
            return Vec::new();
        }
        let generation = crate::writer::next_generation();
        self.recovery_parts()
            .into_iter()
            .map(|(file, project, level, name)| self.recovery_write(file, project, level, name, generation))
            .collect()
    }

    /// An autosave could not be written: try again next time.
    pub fn autosave_failed(&mut self, generation: u64) {
        if self.autosaved_generation == generation {
            self.autosaved = None;
            self.autosaved_levels.clear();
        }
        self.autosave_answered(generation);
    }

    /// The writer answered an autosave of `generation` (written or not).
    pub fn autosave_answered(&mut self, generation: u64) {
        if self.levels_pending == Some(generation) {
            self.levels_pending = None;
        }
    }

    /// Writes an autosave now, synchronously, if there are unsaved changes not yet autosaved.
    pub fn autosave_now(&mut self) -> Option<PathBuf> {
        let jobs = self.take_autosave();
        let first = jobs.first().map(|j| (j.path.clone(), j.generation))?;
        let mut w = crate::writer::Writer::new(None);
        let n = jobs.len();
        for job in jobs {
            w.send(job);
        }
        for _ in 0..n {
            match w.wait(Duration::from_secs(60)) {
                Some(crate::writer::WriteDone::Autosaved { result: Ok(()), .. }) => {}
                _ => {
                    self.autosave_failed(first.1);
                    return None;
                }
            }
        }
        self.autosave_answered(first.1);
        Some(first.0)
    }

    /// Removes this document's own autosaves (on a clean close or an explicit discard). Never
    /// touches another run's recovery files, recovered ones included: those stay until the
    /// recovered work is saved or the user discards them.
    pub fn discard_autosave(&self) {
        remove_autosave(&self.autosave_dir, &self.autosave_key);
        // The saved record only serves recovery files; with none left it is not needed.
        let _ = std::fs::remove_file(self.autosave_dir.join(format!("{}.saved.json", self.autosave_key)));
        for f in &self.recovery_files {
            let _ = std::fs::remove_file(f);
            let _ = std::fs::remove_file(f.with_extension("json"));
        }
    }

    /// Opens an autosave left by a session that did not close cleanly. The recovered project
    /// keeps its original path (if it had one) and the reference original it must never write
    /// over, and counts as unsaved.
    pub fn recover(entry: &RecoveryEntry) -> Result<Document, String> {
        let text = std::fs::read_to_string(&entry.file).map_err(|e| format!("Could not read the autosave: {e}"))?;
        let project = open_any(&text)
            .and_then(|i| ValidProject::check(i.project))
            .map_err(|e| format!("The autosave could not be opened: {}", e.message))?;
        let mut d = Document::from_project(project, entry.info.project.clone(), Origin::Recovered, Vec::new());
        if let Some(dir) = entry.file.parent() {
            d.autosave_dir = dir.to_path_buf();
        }
        d.source_path = entry.info.protected_original.clone();
        d.disk = entry.info.base.clone();
        d.saved = blank();
        // Autosaves go to a file of this run's own; the recovered file is kept as it is until
        // the recovered work has been saved.
        if !is_own(&entry.file) {
            d.adopted.push(entry.file.clone());
        }
        Ok(d)
    }

    /// Before saving into `new_dir`: what a media path stored relative to the project's current
    /// folder is called from there (relative to it when the two share a root, absolute
    /// otherwise; `None`: as before). A path is never re-resolved by file name. `None` when the
    /// folder stays the same.
    fn names_from(&self, new_dir: &Path) -> Option<impl Fn(&str) -> Option<String> + use<>> {
        let old_dir = self.base_dir().map(Path::to_path_buf)?;
        let (old_c, new_c) = (resolved(&old_dir), resolved(new_dir));
        (old_c != new_c).then_some(move |v: &str| {
            let abs = relative_file(v, &old_c)?;
            let Some(out) = relative_to(&new_c, &abs) else { return Some(abs.to_string_lossy().into_owned()) };
            // (Always with `/`: the project may be opened on another system next.)
            let parts: Vec<_> = out.iter().map(|p| p.to_string_lossy()).collect();
            Some(parts.join("/"))
        })
    }

    /// The recovery files of another run whose work this document recovered (deleted once
    /// that work is saved).
    pub fn adopted(&self) -> &[PathBuf] {
        &self.adopted
    }

    /// The original Premiere project carried in the project (`premiereOriginal`), when it was
    /// opened from one: what "Save back to Premiere" edits.
    pub fn premiere_original(&self) -> Option<&str> {
        self.foreign.as_ref().filter(|f| f.kind == crate::interchange::Kind::Premiere)?;
        self.project().extra.get("premiereOriginal").and_then(serde_json::Value::as_str).filter(|s| !s.is_empty())
    }

    /// Whether the recovery file holds the current state (an autosave of exactly this state
    /// was written, or is queued and has not failed).
    pub fn recovery_holds_current(&self) -> bool {
        let written = match self.root_project() {
            Ok(r) => self.autosaved.as_ref().is_some_and(|a| ValidProject::ptr_eq(a, &r)),
            Err(_) => same_levels(&self.autosaved_levels, &self.levels()),
        };
        written && !self.recovery_gone()
    }

    /// Applies the reference colour rule to a probed source (reference imports only), through
    /// `splice-engine`'s one rule ([`splice_engine::reference::apply_reference_colour_rule`]): an
    /// untagged Y'CbCr source without `colorMatrix` gets `colorMatrix: bt601`, a 240M- or
    /// FCC-tagged one `colorMatrixOverride: bt601`. Not an undo step: it is part of opening the
    /// project.
    pub fn apply_colour_rule(&mut self, media: &MediaId, probed: ProbedColour) -> bool {
        if !self.colour_pending.remove(media) {
            return false;
        }
        let mut next = self.project().to_project();
        let mut probe = |m: &splice_model::schema::Media| Ok(if m.id == *media { Some(probed) } else { None });
        let report = splice_engine::reference::apply_reference_colour_rule(&mut next, &mut probe);
        if report.untagged_bt601.is_empty() && report.forced_bt601.is_empty() {
            return false;
        }
        match ValidProject::check(next) {
            Ok(v) => {
                self.editor.replace_current(v);
                true
            }
            Err(e) => {
                log::warn!("colour rule: {}", e.message);
                false
            }
        }
    }
}

/// What nobody's work is equal to: a project of which nothing is saved.
fn blank() -> ValidProject {
    ValidProject::check(Project::new("", 16, 16, FrameRate::whole(25).expect("25"))).expect("valid")
}

/// Serialises and writes a project to `path` through its own temporary file (tools and tests;
/// the application writes through the document's [`crate::writer::Writer`]).
pub fn write_project(path: &Path, project: &ValidProject) -> Result<(), String> {
    crate::writer::write_file(path, save_native(project).as_bytes(), 0, None)
        .map_err(|e| format!("Could not save {}: {e}", path.display()))
}

/// `p` from the root (one given by name in a terminal is in the folder that is current now; a
/// drive's letter alone, on Windows, stands for that drive's).
pub(crate) fn in_full(p: &Path) -> PathBuf {
    std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf())
}

/// Folder `d` with its links followed: what `..` in a name in it goes out of. An ordinary path (not
/// Windows' verbatim `\\?\` form): what is worked out from it is stored.
pub(crate) fn resolved(d: &Path) -> PathBuf {
    std::fs::canonicalize(d).map(|c| crate::guard::plain(&c)).unwrap_or_else(|_| lexical(d))
}

/// `p` with `.` and `..` folded away (without touching the filesystem).
pub(crate) fn lexical(p: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// The file a media path stored relative to the project's folder `base` names (`None`: the path
/// is not relative to it).
pub(crate) fn relative_file(v: &str, base: &Path) -> Option<PathBuf> {
    let plain = v.strip_prefix("file://").unwrap_or(v);
    let elsewhere =
        plain.is_empty() || plain.starts_with("/media/") || Path::new(plain).is_absolute() || plain.contains("://");
    (!elsewhere).then(|| lexical(&base.join(plain)))
}

/// `target` relative to the folder `from`, when both are absolute and share more than their
/// root (else `None`: use the absolute path).
pub fn relative_to(from: &Path, target: &Path) -> Option<PathBuf> {
    use std::path::Component;
    let a: Vec<Component> = from.components().collect();
    let b: Vec<Component> = target.components().collect();
    let common = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let roots = a.iter().take_while(|c| matches!(c, Component::Prefix(_) | Component::RootDir)).count();
    if !from.is_absolute() || !target.is_absolute() || common <= roots {
        return None;
    }
    let mut out = PathBuf::new();
    for _ in common..a.len() {
        out.push("..");
    }
    for c in &b[common..] {
        out.push(c.as_os_str());
    }
    Some(out)
}

/// This run of the application (recovery markers and saved records name it, so generations
/// from different runs are never compared).
pub fn session_id() -> &'static str {
    static ID: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    ID.get_or_init(|| {
        let nanos =
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        format!("{}-{nanos:x}", std::process::id())
    })
}

/// Whether two paths name the same file (by canonical path when both exist).
pub fn same_file(a: &Path, b: &Path) -> bool {
    // (By name first: a file that cannot be read now is still the one it was. The guard also knows one that is
    // gone, through a linked folder.)
    a == b
        || matches!((std::fs::canonicalize(a), std::fs::canonicalize(b)), (Ok(x), Ok(y)) if x == y)
        || crate::guard::same_file(a, b)
}

/// What an autosave's marker file records.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize, PartialEq)]
#[serde(default)]
pub struct Recovery {
    /// The project's own file, if it had one.
    pub project: Option<PathBuf>,
    /// When (seconds since 1970).
    pub saved_at: u64,
    /// The project's name.
    pub name: String,
    /// The reference project the document was migrated from, which must never be written.
    pub protected_original: Option<PathBuf>,
    /// The run that wrote it.
    pub session: String,
    /// The document generation it holds.
    pub generation: u64,
    /// 0: the whole project. Otherwise the open nest at this depth, kept as a sequence of its own
    /// because the open nests could not be written back into the project.
    pub level: u32,
    /// For a nest level: the project it belongs to (its name).
    pub level_of: Option<String>,
    /// What the project's own file held when the work was begun ([`Document::disk`]): saved since
    /// by another window, it is not replaced unasked.
    pub base: Option<String>,
}

/// An autosave found at startup.
#[derive(Clone, Debug, PartialEq)]
pub struct RecoveryEntry {
    /// The autosaved project.
    pub file: PathBuf,
    /// Its marker.
    pub info: Recovery,
    /// The project file was saved from a newer state in the same run (a crash fell between
    /// that save and the clean-up of this file): offered, but said so.
    pub older_than_saved: bool,
}

/// Where autosaves go by default.
pub fn autosave_dir() -> PathBuf {
    crate::prefs::config_dir().join("autosave")
}

/// Autosaves left behind by sessions that did not close cleanly, newest first.
pub fn find_recoveries(dir: &Path) -> Vec<RecoveryEntry> {
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    let out: Vec<RecoveryEntry> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == EXTENSION))
        .map(|file| {
            let mut info = std::fs::read_to_string(file.with_extension("json"))
                .ok()
                .and_then(|t| serde_json::from_str::<Recovery>(&t).ok())
                .unwrap_or_default();
            // (Another copy of Splice writes its marker just after the file: until then the
            // file's own name says whose it is.)
            if info.session.is_empty() {
                info.session = tag_of(&file);
            }
            let record = std::fs::read_to_string(file.with_extension("saved.json"))
                .ok()
                .and_then(|t| serde_json::from_str::<crate::writer::SavedRecord>(&t).ok());
            let older_than_saved = record.is_some_and(|r| r.session == info.session && r.generation >= info.generation);
            RecoveryEntry { file, info, older_than_saved }
        })
        .collect::<Vec<_>>();
    sweep_locks(dir);
    // Another copy of Splice that is running still owns its autosaves: they are not crashed work.
    let out: Vec<RecoveryEntry> = out.into_iter().filter(|e| !is_live(dir, &e.info.session)).collect();
    // A main project kept with open nest levels (a set that could not be written back) is
    // offered with them even when the project file holds the same: they belong together.
    let sets: std::collections::HashSet<String> =
        out.iter().filter(|e| e.info.level > 0).map(|e| e.info.session.clone()).collect();
    let mut out: Vec<RecoveryEntry> = out
        .into_iter()
        // Nothing is deleted without asking unless it holds exactly what the project file on
        // disk holds (byte for byte): then it offers nothing.
        .filter(|e| {
            if e.info.level == 0 && sets.contains(&e.info.session) {
                return true;
            }
            let same = e.info.project.as_ref().is_some_and(|p| match (std::fs::read(p), std::fs::read(&e.file)) {
                (Ok(a), Ok(b)) => a == b,
                _ => false,
            });
            if same {
                remove_recovery(e);
            }
            !same
        })
        .collect();
    // Saved records whose recovery files are gone are not needed any more.
    if let Ok(rd) = std::fs::read_dir(dir) {
        for record in rd.flatten().map(|e| e.path()) {
            let name = record.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            if let Some(stem) = name.strip_suffix(".saved.json")
                && !dir.join(format!("{stem}.{EXTENSION}")).exists()
            {
                let _ = std::fs::remove_file(&record);
            }
        }
    }
    out.sort_by_key(|e| std::cmp::Reverse(e.info.saved_at));
    out
}

/// The lock file a run keeps held while it is alive (named for its session).
fn live_file(dir: &Path, session: &str) -> PathBuf {
    let tag: String = session.chars().filter(char::is_ascii_alphanumeric).collect();
    dir.join(format!("live-{tag}.lock"))
}

/// Locks held by this process for as long as it runs (the system lets go of them when it ends,
/// however it ends, so a crash or a reused process number never leaves a run looking alive).
static LIVE: std::sync::Mutex<Vec<(PathBuf, std::fs::File)>> = std::sync::Mutex::new(Vec::new());

/// Marks this run as alive in `dir`: other copies of Splice then leave its autosaves alone.
pub(crate) fn hold_live(dir: &Path) {
    let file = live_file(dir, session_id());
    let mut held = LIVE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if held.iter().any(|(f, _)| *f == file) {
        return;
    }
    let _ = std::fs::create_dir_all(dir);
    let mut options = std::fs::File::options();
    let opened = crate::prefs::private(options.write(true).create(true).truncate(false)).open(&file);
    match opened.map_err(std::fs::TryLockError::Error).and_then(|f| f.try_lock().map(|()| f)) {
        Ok(f) => held.push((file, f)),
        // (Without a lock this run looks like a crashed one: offered, never hidden.)
        Err(_) => log::warn!("this copy of Splice cannot be marked as running here"),
    }
}

/// Whether another running copy of Splice wrote the autosaves of `session`: its lock is held.
/// When in doubt (no lock, or it cannot be tried) it is not: the work is offered.
pub(crate) fn is_live(dir: &Path, session: &str) -> bool {
    let file = live_file(dir, session);
    if session.is_empty() || file == live_file(dir, session_id()) {
        return false;
    }
    let Ok(f) = std::fs::File::options().write(true).open(&file) else { return false };
    match f.try_lock() {
        Err(std::fs::TryLockError::WouldBlock) => true,
        Ok(()) => {
            // Nobody holds it: that run is over. Its lock file is not needed any more.
            drop(f);
            let _ = std::fs::remove_file(&file);
            false
        }
        Err(_) => false,
    }
}

/// Marks the project at `path` as open here for as long as the file returned is kept, and says
/// whether another window has it open. (The mark is the first one's: a window that comes second has
/// none until it saves, and is not seen by a third once the first is gone. It is for a notice; saving looks at the
/// file itself.)
pub(crate) fn hold_open(dir: &Path, path: &Path) -> (Option<std::fs::File>, bool) {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf()).hash(&mut h);
    let _ = std::fs::create_dir_all(dir);
    let mut options = std::fs::File::options();
    let file = live_file(dir, &format!("open{:016x}", h.finish()));
    let Ok(f) = crate::prefs::private(options.write(true).create(true).truncate(false)).open(file) else {
        return (None, false);
    };
    match f.try_lock() {
        Ok(()) => (Some(f), false),
        Err(e) => (None, matches!(e, std::fs::TryLockError::WouldBlock)),
    }
}

/// Removes the lock files of runs that are over. (Only day-old ones: a copy that starts this moment
/// may have made its file and not hold it yet.)
pub(crate) fn sweep_locks(dir: &Path) {
    let day = std::time::Duration::from_secs(24 * 3600);
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let old = || e.metadata().ok()?.modified().ok()?.elapsed().ok().map(|t| t > day);
        if name.starts_with("live-") && name.ends_with(".lock") && old() == Some(true) {
            let free = std::fs::File::options().write(true).open(e.path()).is_ok_and(|f| f.try_lock().is_ok());
            if free {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
}

/// The same levels, one for one (the same states).
fn same_levels(a: &[ValidProject], b: &[ValidProject]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| ValidProject::ptr_eq(x, y))
}

/// A recovery file of an open nest level (see [`Document::level_file`]).
fn is_level_file(f: &Path) -> bool {
    f.file_stem().is_some_and(|s| {
        let s = s.to_string_lossy();
        s.split('-').any(|part| {
            part.strip_prefix("nest").is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
        })
    })
}

/// Whether a recovery file was written by this run (its name carries this run's tag).
pub fn is_own(file: &Path) -> bool {
    file.file_stem().is_some_and(|s| s.to_string_lossy().ends_with(&format!("-{}", session_tag())))
}

/// The tag of the run that wrote a recovery file, from its name (see [`autosave_key`]).
pub(crate) fn tag_of(file: &Path) -> String {
    let stem = file.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    stem.rsplit_once('-').map(|(_, tag)| tag.to_owned()).unwrap_or_default()
}

/// Deletes an autosave and its marker.
pub fn remove_recovery(entry: &RecoveryEntry) {
    // (A copy of Splice that is running keeps its autosave, whatever list this came from.)
    if entry.file.parent().is_some_and(|dir| is_live(dir, &entry.info.session)) {
        return;
    }
    let _ = std::fs::remove_file(&entry.file);
    let _ = std::fs::remove_file(entry.file.with_extension("json"));
}

fn remove_autosave(dir: &Path, key: &str) {
    let file = dir.join(format!("{key}.{EXTENSION}"));
    let _ = std::fs::remove_file(&file);
    let _ = std::fs::remove_file(file.with_extension("json"));
}

pub(crate) fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// How long before `now` something was (both seconds since 1970), in words.
pub fn ago(now: u64, then: u64) -> String {
    let past = now.saturating_sub(then);
    let (n, what) = match past {
        0..60 => return "just now".into(),
        60..3600 => (past / 60, "minute"),
        3600..86_400 => (past / 3600, "hour"),
        _ => (past / 86_400, "day"),
    };
    format!("{n} {what}{} ago", if n == 1 { "" } else { "s" })
}

/// This run's tag in recovery file names (file-name safe).
pub fn session_tag() -> String {
    session_id().chars().filter(char::is_ascii_alphanumeric).collect()
}

/// A file name for a document's autosave, always ending in this run's tag so that this run's
/// autosave, clean-up and discard can only ever touch its own files: from the project's path
/// when it has one (reopening it in this run finds it), else unique.
fn autosave_key(path: Option<&Path>) -> String {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    match path {
        Some(p) => std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf()).hash(&mut h),
        None => (std::process::id(), unix_now(), Instant::now()).hash(&mut h),
    }
    format!("autosave-{:016x}-{}", h.finish(), session_tag())
}

/// A resolved media file.
#[derive(Clone, Debug, PartialEq)]
pub struct MediaFile {
    pub path: PathBuf,
    /// A proxy is playing because the original is missing.
    pub proxy: bool,
    /// The proxy Splice made of it, if there is one ([`crate::proxies::View::find`]).
    pub made: Option<PathBuf>,
    /// Camera RAW: what can stand for it, which is another for each clip ([`crate::raw_proxies`]).
    pub raw: Option<crate::raw_proxies::StandIns>,
}

impl MediaFile {
    /// The original, when it is here: what exports, exchange files and analyses read.
    pub fn original(&self) -> Option<&Path> {
        (!self.proxy).then_some(&self.path)
    }

    /// What a monitor shows, with proxies on or off.
    pub fn seen(&self, proxies: bool) -> &Path {
        self.made.as_deref().filter(|_| proxies).unwrap_or(&self.path)
    }
}

/// The file a media item plays from. The original comes first: the reference application
/// keeps the original in `originalSrc` and a playback proxy in `src` (`ingest.js`), and native
/// imports keep it in `src` and `path`. Relative paths resolve against `base` (the project's
/// folder); `file://` URLs are read as paths. When only the proxy exists it is used and marked
/// as a fallback. `None` when no candidate is a file here (offline).
pub fn resolve_media(m: &splice_model::schema::Media, base: Option<&Path>) -> Option<MediaFile> {
    resolve_names(original_name(m), m.path.as_deref(), &m.src, base)
}

/// The original's own name, when `src` is a proxy the project came with.
pub fn original_name(m: &splice_model::schema::Media) -> Option<&str> {
    m.original_src.as_deref().filter(|o| !o.is_empty() && *o != m.src)
}

/// The path a media item's file name stands for (`file://` URLs too), there or not.
pub(crate) fn named_path(s: &str, base: Option<&Path>) -> Option<PathBuf> {
    let s = s.strip_prefix("file://").unwrap_or(s);
    if s.is_empty() || s.starts_with("/media/") && !Path::new(s).is_file() {
        return None;
    }
    let p = PathBuf::from(s);
    if p.is_absolute() { Some(p) } else { Some(base?.join(p)) }
}

thread_local! {
    static RESOLVED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// How many times this thread has looked for media files on disk ([`resolve_names`]; tests
/// check the interface thread does not on a redraw).
pub fn resolved_on_this_thread() -> u64 {
    RESOLVED.with(std::cell::Cell::get)
}

/// [`resolve_media`] from a media item's names: its original (when not `src`), its `path`
/// and its `src`, relative ones under `base`.
pub fn resolve_names(original: Option<&str>, path: Option<&str>, src: &str, base: Option<&Path>) -> Option<MediaFile> {
    RESOLVED.with(|c| c.set(c.get() + 1));
    let as_file = |s: &str| named_path(s, base).filter(|p| p.is_file());
    let found = |path, proxy| MediaFile { path, proxy, made: None, raw: None };
    if let Some(p) = original.and_then(as_file).or_else(|| path.and_then(as_file)) {
        return Some(found(p, false));
    }
    as_file(src).map(|p| found(p, original.is_some()))
}

/// [`resolve_media`] without a project folder (absolute paths only).
pub fn media_file(m: &splice_model::schema::Media) -> Option<PathBuf> {
    resolve_media(m, None).map(|f| f.path)
}

/// A generated sequence for measurements and tests: `clips` clips as linked picture and sound
/// pairs over 12 video and 12 audio tracks at 24 fps, lengths and gaps from a fixed seed, all
/// from one media item (`media`, or an offline file).
pub fn bench_project(clips: usize, media: Option<&Path>) -> ValidProject {
    let mut state = 0x2545_f491_4f6c_dd1du64;
    let mut next = |n: u64| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state % n
    };
    let tracks = 12usize;
    let mut ends = vec![0u64; tracks];
    let mut out = Vec::with_capacity(clips);
    let pairs = clips.div_ceil(2);
    for i in 0..pairs {
        let t = i % tracks;
        let gap = if next(4) == 0 { next(48) } else { 0 };
        let len = 12 + next(120);
        let start = ends[t] + gap;
        ends[t] = start + len;
        let src_in = next(2000);
        let (s, d, inn) = (start as f64 / 24.0, len as f64 / 24.0, src_in as f64 / 24.0);
        out.push(serde_json::json!({"id": format!("v{i}"), "mediaId": "m", "type": "video", "track": t + 1,
            "start": s, "duration": d, "in": inn, "linkGroup": format!("g{i}")}));
        if out.len() < clips {
            out.push(
                serde_json::json!({"id": format!("a{i}"), "mediaId": "m", "type": "audio", "track": -((t + 1) as i64),
                "start": s, "duration": d, "in": inn, "linkGroup": format!("g{i}")}),
            );
        } else if let Some(last) = out.last_mut() {
            last.as_object_mut().map(|o| o.remove("linkGroup"));
        }
    }
    let src = media.map(|m| m.to_string_lossy().into_owned()).unwrap_or_else(|| "/offline/generated.mov".into());
    let v = serde_json::json!({"name": format!("{clips} clips"), "width": 1920, "height": 1080, "fps": 24,
        "trackCounts": {"video": tracks, "audio": tracks},
        "media": [{"id": "m", "name": "Generated", "src": src, "path": src, "type": "video", "duration": 4000, "audioChannels": 2}],
        "clips": out});
    splice_model::migrate::import_reference(&v, Default::default())
        .and_then(|i| i.valid())
        .expect("the generated sequence is valid")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_documents_start_clean_and_a_change_makes_them_dirty() {
        let mut d = Document::new("Cut", 1920, 1080, FrameRate::new(24000, 1001).unwrap());
        assert!(!d.dirty());
        assert_eq!(d.title(), "Cut");
        let changed = d
            .editor
            .apply(|p, c, _| {
                splice_model::edit::project_ops::set_track_count(p, splice_model::schema::TrackKind::Video, 5, c)
            })
            .unwrap();
        assert!(changed && d.dirty());
        assert!(d.title().starts_with('•'));
        d.editor.undo();
        assert!(!d.dirty(), "undoing back to the saved state is clean");
    }
    /// From another drive no name leads to the file relative to the folder: it is named in full.
    #[test]
    fn a_file_on_another_drive_is_named_in_full() {
        // (No such folders: they are taken as they are written.)
        let (a, b) = if cfg!(windows) { ("C:\\none-a\\p", "D:\\none-b") } else { ("/none-a/p", "/none-b") };
        let mut d = Document::new("Cut", 1920, 1080, FrameRate::whole(25).unwrap());
        d.path = Some(Path::new(a).join("first.splice"));
        let full = Path::new(a).join("shot.mov").to_string_lossy().into_owned();
        assert_eq!(d.names_from(Path::new(b)).unwrap()("shot.mov"), Some(full.clone()));
        assert_eq!(d.names_from(&Path::new(a).join("q")).unwrap()("shot.mov").as_deref(), Some("../shot.mov"));
        assert_eq!(d.names_from(Path::new(b)).unwrap()(&full), None, "as it is");
    }

    #[test]
    fn how_long_ago_in_words() {
        let said = |past: u64| ago(1_000_000, 1_000_000 - past);
        assert_eq!(
            [said(0), said(59), said(60), said(3599)],
            ["just now", "just now", "1 minute ago", "59 minutes ago"]
        );
        assert_eq!([said(7200), said(86_400), said(200_000)], ["2 hours ago", "1 day ago", "2 days ago"]);
        // (The clock was set back meanwhile.)
        assert_eq!(ago(5, 10), "just now");
    }

    /// A project is kept by its whole path, whatever it was opened by.
    #[test]
    fn a_project_s_path_is_made_whole() {
        let here = std::env::current_dir().unwrap();
        assert_eq!(in_full(Path::new("first.splice")), here.join("first.splice"));
        let d = Document::new("Cut", 1920, 1080, FrameRate::whole(25).unwrap());
        assert_eq!(d.save_target(Some(Path::new("first.splice"))).unwrap(), here.join("first.splice"));
        #[cfg(windows)]
        {
            // The drive's letter alone: from the folder that is current on it.
            let drive = here.to_str().unwrap().get(..2).filter(|d| d.ends_with(':')).unwrap();
            assert_eq!(in_full(Path::new(&format!("{drive}first.splice"))), here.join("first.splice"));
        }
    }
}
