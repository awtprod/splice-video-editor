//! The open project: its file, the editing session (undo history) from `splice-model`, whether
//! it has unsaved changes, autosave and crash recovery.
//!
//! Projects are saved in the native format (`splice_model::migrate::save_native`). A project
//! from the reference application is migrated on open (`open_any`) and saved in the native
//! format under a new name, never over the original. Its look is kept by the colour rule in
//! `docs/native/architecture.md`: once each source has been probed, a source with no matrix tag
//! and no `colorMatrix` (or one tagged SMPTE 240M or FCC) gets `colorMatrix: bt601`.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use splice_model::edit::project_ops::{self, MediaPatch};
use splice_model::edit::session::Editor;
use splice_model::migrate::{open_any, save_native};
use splice_model::schema::{MediaKind, Project};
use splice_model::{FrameRate, MediaId, ValidProject};

use crate::prefs::write_atomic;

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
    /// Media whose colour rule is still to be applied (reference imports, until probed).
    pub colour_pending: HashSet<MediaId>,
    autosave_key: String,
    /// Where autosaves go (the settings folder's `autosave`).
    pub autosave_dir: PathBuf,
    autosaved: Option<ValidProject>,
    last_autosave: Instant,
}

/// What [`Document::apply_colour_rule`] needs to know about a probed source.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MatrixTag {
    /// The stream names no matrix.
    Untagged,
    /// SMPTE 240M or FCC (the reference reads these as BT.601).
    Legacy,
    /// Any other tag.
    Tagged,
}

impl Document {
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
            colour_pending: HashSet::new(),
            autosave_key: key,
            autosave_dir: autosave_dir(),
            autosaved: None,
            last_autosave: Instant::now(),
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
            let pending = project
                .media
                .iter()
                .filter(|m| m.kind == MediaKind::Video && m.color_matrix.is_none() && m.still != Some(true))
                .map(|m| m.id.clone())
                .collect();
            let mut d = Document::from_project(project, None, Origin::Reference, notes);
            d.colour_pending = pending;
            d.source_path = Some(path.to_path_buf());
            // A reference project has no native file yet: it counts as changed.
            d.saved = ValidProject::check(Project::new("", 16, 16, FrameRate::whole(25).expect("25"))).expect("valid");
            Ok(d)
        } else {
            Ok(Document::from_project(project, Some(path.to_path_buf()), Origin::Native, notes))
        }
    }

    /// The current project.
    pub fn project(&self) -> &ValidProject {
        self.editor.project()
    }

    /// Unsaved changes.
    pub fn dirty(&self) -> bool {
        !ValidProject::ptr_eq(self.project(), &self.saved) && self.project() != &self.saved
    }

    /// The window title's name.
    pub fn title(&self) -> String {
        let name = match &self.path {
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
            Some(p) => p.to_path_buf(),
            None => return Err("Choose where to save the project.".into()),
        };
        if path.extension().is_none() {
            path.set_extension(EXTENSION);
        }
        if let Some(source) = &self.source_path
            && same_file(source, &path)
        {
            return Err(format!(
                "{} is the reference project this was opened from; Splice does not write over it. Choose another name.",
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

    /// Saves synchronously (tests and tools; the application saves on a worker with
    /// [`write_project`] and [`Document::saved_as`]).
    pub fn save(&mut self, path: Option<&Path>) -> Result<PathBuf, String> {
        let path = self.save_target(path)?;
        let project = self.project().clone();
        write_project(&path, &project)?;
        self.saved_as(&path, project);
        Ok(path)
    }

    /// Records a finished save of `project` (a snapshot taken when the save started) to `path`:
    /// the document is clean if nothing changed since, its autosave goes, and it now belongs to
    /// that file.
    pub fn saved_as(&mut self, path: &Path, project: ValidProject) {
        let old_key = std::mem::replace(&mut self.autosave_key, autosave_key(Some(path)));
        remove_autosave(&self.autosave_dir, &old_key);
        remove_autosave(&self.autosave_dir, &self.autosave_key);
        // The autosave files are gone: whatever state they held must be written again.
        self.autosaved = None;
        self.saved = project;
        self.path = Some(path.to_path_buf());
        self.origin = Origin::Native;
    }

    /// Whether an autosave is due (`every` passed with unsaved, not yet autosaved changes).
    pub fn autosave_due(&self, every: Duration) -> bool {
        !every.is_zero() && self.last_autosave.elapsed() >= every && self.needs_autosave()
    }

    fn needs_autosave(&self) -> bool {
        self.dirty() && !self.autosaved.as_ref().is_some_and(|a| ValidProject::ptr_eq(a, self.project()))
    }

    /// The autosave to write now, if one is needed: its file, the project snapshot and the
    /// recovery marker. Marks it as written ([`Document::autosave_failed`] undoes that).
    pub fn take_autosave(&mut self) -> Option<AutosaveJob> {
        self.last_autosave = Instant::now();
        if !self.needs_autosave() {
            return None;
        }
        let file = self.autosave_dir.join(format!("{}.{EXTENSION}", self.autosave_key));
        let marker = Recovery { project: self.path.clone(), saved_at: unix_now(), name: self.project().name.clone() };
        self.autosaved = Some(self.project().clone());
        Some(AutosaveJob { file, project: self.project().clone(), marker })
    }

    /// An autosave could not be written: try again next time.
    pub fn autosave_failed(&mut self, project: &ValidProject) {
        if self.autosaved.as_ref().is_some_and(|a| ValidProject::ptr_eq(a, project)) {
            self.autosaved = None;
        }
    }

    /// Writes an autosave now, synchronously, if there are unsaved changes not yet autosaved.
    pub fn autosave_now(&mut self) -> Option<PathBuf> {
        let job = self.take_autosave()?;
        match job.write() {
            Ok(()) => Some(job.file),
            Err(e) => {
                log::warn!("autosave: {e}");
                self.autosave_failed(&job.project);
                None
            }
        }
    }

    /// Removes this document's autosave (on a clean close).
    pub fn discard_autosave(&self) {
        remove_autosave(&self.autosave_dir, &self.autosave_key);
    }

    /// Opens an autosave left by a session that did not close cleanly. The recovered project
    /// keeps its original path (if it had one) and counts as unsaved.
    pub fn recover(entry: &RecoveryEntry) -> Result<Document, String> {
        let text = std::fs::read_to_string(&entry.file).map_err(|e| format!("Could not read the autosave: {e}"))?;
        let project = open_any(&text)
            .and_then(|i| ValidProject::check(i.project))
            .map_err(|e| format!("The autosave could not be opened: {}", e.message))?;
        let mut d = Document::from_project(project, entry.info.project.clone(), Origin::Recovered, Vec::new());
        if let Some(dir) = entry.file.parent() {
            d.autosave_dir = dir.to_path_buf();
        }
        d.saved = ValidProject::check(Project::new("", 16, 16, FrameRate::whole(25).expect("25"))).expect("valid");
        d.autosave_key = entry.file.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or(d.autosave_key);
        Ok(d)
    }

    /// Applies the reference colour rule to a probed source (reference imports only): sets
    /// `colorMatrix: bt601` when the stream has no matrix tag or a 240M/FCC tag. Not an undo
    /// step: it is part of opening the project.
    pub fn apply_colour_rule(&mut self, media: &MediaId, tag: MatrixTag) -> bool {
        if !self.colour_pending.remove(media) || tag == MatrixTag::Tagged {
            return false;
        }
        let patch = MediaPatch { color_matrix: Some(Some("bt601".into())), ..Default::default() };
        let ctx = splice_model::edit::ops::Ctx { time: self.editor.time, selected: None, linking: true, block: None };
        match project_ops::update_media(self.project(), std::slice::from_ref(media), &patch, ctx) {
            Ok(Some(next)) => {
                self.editor.replace_current(next);
                true
            }
            _ => false,
        }
    }
}

/// An autosave to write (on a worker).
pub struct AutosaveJob {
    pub file: PathBuf,
    pub project: ValidProject,
    pub marker: Recovery,
}

impl AutosaveJob {
    /// Writes the project and its marker.
    pub fn write(&self) -> Result<(), String> {
        write_atomic(&self.file, save_native(&self.project).as_bytes())
            .and_then(|()| {
                write_atomic(
                    &self.file.with_extension("json"),
                    serde_json::to_string(&self.marker).unwrap_or_default().as_bytes(),
                )
            })
            .map_err(|e| format!("autosave to {}: {e}", self.file.display()))
    }
}

/// Serialises and writes a project atomically (run on a worker thread).
pub fn write_project(path: &Path, project: &ValidProject) -> Result<(), String> {
    let text = save_native(project);
    write_atomic(path, text.as_bytes()).map_err(|e| format!("Could not save {}: {e}", path.display()))
}

/// Whether two paths name the same file (by canonical path when both exist).
pub fn same_file(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => a == b,
    }
}

/// What an autosave's marker file records.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct Recovery {
    /// The project's own file, if it had one.
    pub project: Option<PathBuf>,
    /// When (seconds since 1970).
    pub saved_at: u64,
    /// The project's name.
    pub name: String,
}

/// An autosave found at startup.
#[derive(Clone, Debug, PartialEq)]
pub struct RecoveryEntry {
    /// The autosaved project.
    pub file: PathBuf,
    /// Its marker.
    pub info: Recovery,
}

/// Where autosaves go by default.
pub fn autosave_dir() -> PathBuf {
    crate::prefs::config_dir().join("autosave")
}

/// Autosaves left behind by sessions that did not close cleanly, newest first.
pub fn find_recoveries(dir: &Path) -> Vec<RecoveryEntry> {
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut out: Vec<RecoveryEntry> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == EXTENSION))
        .map(|file| {
            let info = std::fs::read_to_string(file.with_extension("json"))
                .ok()
                .and_then(|t| serde_json::from_str::<Recovery>(&t).ok())
                .unwrap_or(Recovery { project: None, saved_at: 0, name: String::new() });
            RecoveryEntry { file, info }
        })
        .collect();
    out.sort_by_key(|e| std::cmp::Reverse(e.info.saved_at));
    out
}

/// Deletes an autosave and its marker.
pub fn remove_recovery(entry: &RecoveryEntry) {
    let _ = std::fs::remove_file(&entry.file);
    let _ = std::fs::remove_file(entry.file.with_extension("json"));
}

fn remove_autosave(dir: &Path, key: &str) {
    let file = dir.join(format!("{key}.{EXTENSION}"));
    let _ = std::fs::remove_file(&file);
    let _ = std::fs::remove_file(file.with_extension("json"));
}

fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// A file name for a document's autosave: from its path when it has one (so reopening finds
/// it), else unique to this session.
fn autosave_key(path: Option<&Path>) -> String {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    match path {
        Some(p) => std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf()).hash(&mut h),
        None => (std::process::id(), unix_now(), Instant::now()).hash(&mut h),
    }
    format!("autosave-{:016x}", h.finish())
}

/// A resolved media file.
#[derive(Clone, Debug, PartialEq)]
pub struct MediaFile {
    pub path: PathBuf,
    /// A proxy is playing because the original is missing.
    pub proxy: bool,
}

/// The file a media item plays from. The original comes first: the reference application
/// keeps the original in `originalSrc` and a playback proxy in `src` (`ingest.js`), and native
/// imports keep it in `src` and `path`. Relative paths resolve against `base` (the project's
/// folder); `file://` URLs are read as paths. When only the proxy exists it is used and marked
/// as a fallback. `None` when no candidate is a file here (offline).
pub fn resolve_media(m: &splice_model::schema::Media, base: Option<&Path>) -> Option<MediaFile> {
    let as_file = |s: &str| -> Option<PathBuf> {
        let s = s.strip_prefix("file://").unwrap_or(s);
        if s.is_empty() || s.starts_with("/media/") && !Path::new(s).is_file() {
            return None;
        }
        let p = PathBuf::from(s);
        let p = if p.is_absolute() { p } else { base?.join(p) };
        p.is_file().then_some(p)
    };
    let original = m.original_src.as_deref().filter(|o| !o.is_empty() && *o != m.src);
    if let Some(p) = original.and_then(as_file) {
        return Some(MediaFile { path: p, proxy: false });
    }
    if let Some(p) = m.path.as_deref().and_then(as_file) {
        return Some(MediaFile { path: p, proxy: false });
    }
    as_file(&m.src).map(|path| MediaFile { path, proxy: original.is_some() })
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
            .apply(|p, c, _| project_ops::set_track_count(p, splice_model::schema::TrackKind::Video, 5, c))
            .unwrap();
        assert!(changed && d.dirty());
        assert!(d.title().starts_with('•'));
        d.editor.undo();
        assert!(!d.dirty(), "undoing back to the saved state is clean");
    }
}
