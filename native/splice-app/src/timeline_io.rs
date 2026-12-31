//! Timeline interchange from the File menu, on worker threads:
//!
//! * **Import timeline** (FCPXML, FCP 7 XML, EDL, OTIO) through `splice-interchange`: the
//!   timeline opens as a new, unsaved project, and what it could not carry is listed.
//! * **Export timeline** to any of those formats: the files are made in memory, then each is
//!   checked by the write rule ([`crate::guard`]): refused over anything the project reads,
//!   an existing file replaced only once the user agrees. The loss report is shown and written
//!   beside them (`<name>-REPORT.txt`).
//! * **Save to Resolve library** through `splice-nleprojects`: a new project beside the
//!   library's others (nothing existing is changed). It is checked first (the same save, in
//!   Splice's private folder); "Save new project" is offered only for the settings that check
//!   passed. The report says what was written, what needs the user's permission and what was
//!   not written; a refusal names its reason.

use std::path::{Path, PathBuf};

use egui::{RichText, Ui};
use serde_json::{Value as Json, json};
use splice_model::{Time, ValidProject};

use crate::app::SpliceApp;
use crate::dialogs::Dialog;
use crate::interchange::Outcome;
use crate::theme;

/// The timeline formats: (option name, label, file extension).
pub const FORMATS: [(&str, &str, &str); 4] = [
    ("fcpxml", "FCPXML 1.10", "fcpxml"),
    ("xmeml", "FCP 7 XML", "xml"),
    ("edl", "EDL (CMX 3600)", "edl"),
    ("otio", "OTIO", "otio"),
];

/// Export timeline settings.
#[derive(Clone, Debug, PartialEq)]
pub struct TimelineExport {
    pub name: String,
    pub folder: PathBuf,
    /// Chosen formats (option names).
    pub formats: Vec<String>,
    /// Sound EDLs too.
    pub audio_edl: bool,
    /// Only between the In and Out marks.
    pub in_out: bool,
    /// The files the user agreed to replace (as the system resolves them).
    pub replace: Vec<PathBuf>,
    /// Only the nested sequence open, chosen in the dialog (else the whole project, every open
    /// nest written back).
    pub this_sequence: bool,
}

/// The timeline between the In and Out marks, for shading: from the In mark (or the start) to the
/// end of the frame the Out mark is on (or the end of the sequence). The Out mark is stored as
/// that end already (see `set_mark`). `None` with neither mark.
pub fn marked_span(p: &splice_model::Project) -> Option<(Time, Time)> {
    let m = p.marks.as_ref().filter(|m| m.mark_in.is_some() || m.mark_out.is_some())?;
    Some((m.mark_in.unwrap_or(Time::ZERO), m.mark_out.unwrap_or_else(|| p.timeline_end())))
}

impl TimelineExport {
    pub fn new(name: &str, folder: &Path) -> TimelineExport {
        TimelineExport {
            name: name.to_string(),
            folder: folder.to_path_buf(),
            formats: vec!["fcpxml".into()],
            audio_edl: false,
            in_out: false,
            replace: Vec::new(),
            this_sequence: false,
        }
    }
}

/// An export made in memory, waiting to be written.
pub struct Made {
    pub settings: TimelineExport,
    pub files: Vec<(String, Vec<u8>)>,
    pub report: String,
    pub issues: usize,
}

/// A timeline read from a file.
pub struct Imported {
    pub path: PathBuf,
    pub project: ValidProject,
    pub warnings: Vec<String>,
}

/// Save to Resolve library settings.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct ResolveSave {
    /// The folder holding `Resolve Projects`.
    pub library: String,
    pub name: String,
    /// The Resolve user (empty: the library's only or default one).
    pub user: String,
    /// A template project's `Project.db` (for a project not opened from Resolve).
    pub template: String,
    /// `from => to` lines: this computer's paths as the Resolve computer sees them.
    pub path_map: String,
    pub allow_unverified: bool,
    pub allow_unproven: bool,
    /// The last check: the request it checked, and its report or refusal.
    pub checked: Option<(Json, Result<Json, String>)>,
    /// The save's result.
    pub saved: Option<Result<Json, String>>,
    pub running: bool,
}

/// An export's name: one file name (no folder in it).
fn check_name(name: &str) -> Result<&str, String> {
    let n = name.trim();
    if n.is_empty() {
        return Err("Name the export.".into());
    }
    if n.contains(['/', '\\']) || n == "." || n == ".." || n.contains('\0') {
        return Err(format!("\"{n}\" is not a file name: name the export without a folder (choose the folder above)."));
    }
    Ok(n)
}

/// Path map lines (`from => to`) as the interchange's rules.
fn path_rules(text: &str) -> Result<Vec<Json>, String> {
    let mut v = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let (from, to) =
            line.split_once("=>").ok_or(format!("Path map line {}: write it as \"from => to\".", i + 1))?;
        v.push(json!({"from": from.trim(), "to": to.trim()}));
    }
    Ok(v)
}

impl SpliceApp {
    /// File > Export timeline: the settings dialog.
    pub fn open_timeline_export(&mut self) {
        let folder = self
            .doc
            .base_dir()
            .map(Path::to_path_buf)
            .or_else(|| self.prefs.last_folder.clone())
            .unwrap_or_else(|| PathBuf::from("."));
        let name = self.doc.root_project().map_or_else(|_| self.doc.project().name.clone(), |r| r.name.clone());
        let s = TimelineExport::new(&name, &folder);
        self.dialog = Some(Dialog::TimelineExport(Box::new(s), None));
    }

    /// Makes the export's files (on a worker); they are written once checked.
    pub fn start_timeline_export(&mut self, s: TimelineExport) -> Result<(), String> {
        if self.interchange.is_some() {
            return Err("A turnover or project conversion is already running.".into());
        }
        if s.formats.is_empty() {
            return Err("Choose at least one timeline format.".into());
        }
        check_name(&s.name)?;
        let p = self.exported_project(s.this_sequence)?;
        let base = self.doc.base_dir().map(Path::to_path_buf);
        let mut options = json!({"formats": s.formats, "audioEdl": s.audio_edl, "unknownTimecode": "zero"});
        if s.in_out {
            let m = p.marks.clone().unwrap_or_default();
            let (a, b) = (
                m.mark_in.ok_or("Set an In mark to export In to Out.")?,
                m.mark_out.ok_or("Set an Out mark to export In to Out.")?,
            );
            // (The Out mark is stored as the end of the frame it marks: it is the end of the range.)
            options["range"] = json!({"start": a.as_secs_f64(), "end": b.as_secs_f64()});
        }
        self.notify(format!("Exporting the timeline as {}…", s.formats.join(", ")));
        let store = self.shared_stabilizer().store().clone();
        self.interchange = Some(crate::interchange::Job::spawn("Exporting the timeline", move || {
            let (p, notes) =
                crate::camera::without_scenes(crate::following::without_tracks(&p, base.as_deref(), store));
            let mut reference = crate::interchange::reference_json(&p, base.as_deref());
            reference["name"] = Json::from(s.name.trim());
            let roots = splice_interchange::media::MediaRoots::default();
            // Source timecodes are read with ffprobe where it is installed.
            let prober = splice_interchange::media::Ffprobe::default();
            let env = splice_interchange::api::Env { roots: &roots, prober: &prober, written: None };
            let r = splice_interchange::api::export_timeline(&reference, &options, &env).map(|e| {
                let files = e
                    .files
                    .into_iter()
                    .map(|(n, c)| {
                        let bytes = match c {
                            splice_interchange::api::Content::Text(t) => t.into_bytes(),
                            splice_interchange::api::Content::Binary(b) => b,
                        };
                        (n, bytes)
                    })
                    .collect();
                let mut report = crate::interchange::in_our_words(e.report);
                if !notes.is_empty() {
                    report = format!("{}\n\nTracks:\n  - {}\n", report.trim_end(), notes.join("\n  - "));
                }
                Box::new(Made { settings: s, files, report, issues: e.issues })
            });
            Outcome::TimelineExported(r.map_err(|e| e.to_string()))
        }));
        Ok(())
    }

    /// Writes an export's files once every one passes the write rule. Its report to show, or,
    /// where files are there that the user has not agreed to replace, the dialog that asks.
    fn write_timeline_export(&mut self, made: Made) -> Result<Dialog, String> {
        let guard = self.guard();
        let mut plan = Vec::new();
        let mut existing = Vec::new();
        let report_name = format!("{}-REPORT.txt", check_name(&made.settings.name)?);
        let all: Vec<(String, &[u8])> = made
            .files
            .iter()
            .map(|(n, b)| (n.clone(), b.as_slice()))
            .chain(std::iter::once((report_name, made.report.as_bytes())))
            .collect();
        for (name, _) in &all {
            // Every file is one name in the chosen folder.
            if Path::new(name).components().count() != 1 {
                return Err(format!("\"{name}\" is not a file name in the chosen folder."));
            }
            let dest = guard.check(&made.settings.folder.join(name), None)?;
            if let crate::guard::Dest::Replaces(p) = &dest
                && !made.settings.replace.iter().any(|r| crate::guard::same_file(r, p))
            {
                existing.push(p.clone());
            }
            plan.push(dest);
        }
        if !existing.is_empty() {
            let mut s = made.settings.clone();
            let names: Vec<String> = existing.iter().map(|p| p.display().to_string()).collect();
            s.replace = existing;
            let why = format!("These files already exist: {}. Replace them?", names.join(", "));
            return Ok(Dialog::TimelineExport(Box::new(s), Some(why)));
        }
        let mut written: Vec<PathBuf> = Vec::new();
        for (dest, (_, data)) in plan.iter().zip(&all) {
            // (One that appeared just now is never replaced.)
            written.push(crate::guard::publish(dest, data).map_err(|e| {
                let there: Vec<String> = written.iter().map(|p| p.display().to_string()).collect();
                if there.is_empty() { e } else { format!("{e} These were written before it: {}.", there.join(", ")) }
            })?);
        }
        let plan = written;
        let mut lines: Vec<String> = made.report.lines().map(str::to_string).collect();
        lines.insert(
            0,
            format!(
                "Wrote {} file{} ({} not carried).",
                plan.len(),
                if plan.len() == 1 { "" } else { "s" },
                made.issues
            ),
        );
        // (What comes to light stays above the count.)
        if lines.get(1).is_some_and(|l| l.starts_with("WARNING")) {
            lines.swap(0, 1);
        }
        self.notify(format!("Exported the timeline to {}.", made.settings.folder.display()));
        Ok(Dialog::Notes("Export report".into(), lines))
    }

    /// Reads a timeline file as a new project (on a worker).
    pub fn import_timeline(&mut self, path: PathBuf) -> Result<(), String> {
        if self.interchange.is_some() {
            return Err("A turnover or project conversion is already running.".into());
        }
        let p = self.doc.project();
        let options = json!({"fps": p.frame_rate.as_f64(), "width": p.width, "height": p.height});
        let shown = path.display().to_string();
        self.interchange = Some(crate::interchange::Job::spawn(format!("Importing {shown}"), move || {
            let r = (|| {
                let data = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
                let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let roots = splice_interchange::media::MediaRoots::default();
                let prober = splice_interchange::media::NoProbe;
                let env = splice_interchange::api::Env { roots: &roots, prober: &prober, written: None };
                let imported = splice_interchange::model::import_project(&name, &data, &options, &env)
                    .map_err(|e| e.to_string())?;
                let project = ValidProject::check(imported.project).map_err(|e| e.message)?;
                Ok(Box::new(Imported { path: path.clone(), project, warnings: imported.warnings }))
            })();
            Outcome::TimelineImported(r)
        }));
        self.stop_program();
        self.doc.editor.edit_block = Some(format!("Importing {shown}…"));
        self.dialog = Some(Dialog::Busy(format!("Importing {shown}…")));
        Ok(())
    }

    /// File > Save to Resolve library: the dialog, filled from the project opened from Resolve.
    pub fn open_resolve_save(&mut self) {
        let mut s = ResolveSave { name: format!("{} (Splice)", self.doc.project().name), ..Default::default() };
        if let Some(f) = &self.doc.foreign
            && f.kind == crate::interchange::Kind::Resolve
        {
            // A library's Project.db sits in Resolve Projects/Users/<user>/Projects/<name>/.
            let lib = f.path.ancestors().find(|a| a.join("Resolve Projects").is_dir()).map(Path::to_path_buf);
            if let Some(l) = lib {
                s.library = l.display().to_string();
            }
        }
        self.dialog = Some(Dialog::ResolveSave(Box::new(s)));
    }

    /// Where copies of Resolve library projects are kept as they were opened.
    pub fn resolve_originals(&self) -> PathBuf {
        self.config_dir.join("resolve-originals")
    }

    /// The Resolve save request (`confirm`: save, else check).
    pub fn resolve_request(&self, s: &ResolveSave, confirm: bool) -> Result<Json, String> {
        let library = s.library.trim();
        if library.is_empty() {
            return Err("Choose the Resolve library (the folder holding \"Resolve Projects\").".into());
        }
        // The library is written into only by adding a new project; the rule still applies to
        // the folder itself (never a media file's folder, never inside a project).
        self.guard().check_library(Path::new(library))?;
        // A project is saved whole, whatever nest is open.
        let p = self.doc.root_project()?;
        // (What follows a track is worked out when it runs: this is asked for every frame.)
        let timeline = resolve_timeline(&p, self.doc.base_dir());
        let source = timeline.get("resolveSource").cloned();
        let seed = match &source {
            Some(src) if src.get("sha256").is_some() => json!({
                "kind": src.get("kind").cloned().unwrap_or(json!("library")),
                "sha256": src["sha256"],
                "path": src.get("path").cloned().unwrap_or_else(|| json!(self.doc.foreign.as_ref().map(|f| f.path.display().to_string()))),
                "project": src.get("project").cloned().unwrap_or(Json::Null),
            }),
            _ => {
                if s.template.trim().is_empty() {
                    return Err("This project was not opened from Resolve: choose a template project (its Project.db) of the library to start from.".into());
                }
                json!({"kind": "template", "path": s.template.trim()})
            }
        };
        let mut media = serde_json::Map::new();
        for m in timeline.get("media").and_then(Json::as_array).cloned().unwrap_or_default() {
            if let (Some(src), Some(path)) = (m.get("src").and_then(Json::as_str), m.get("path").and_then(Json::as_str))
            {
                media.insert(src.to_string(), Json::from(path));
            }
        }
        let mut payload = json!({
            "library": library,
            "name": s.name.trim(),
            "seed": seed,
            "timelines": [timeline],
            "pathMap": path_rules(&s.path_map)?,
            "allow": {"unverifiedMedia": s.allow_unverified, "unproven": s.allow_unproven},
            "confirm": confirm,
        });
        if !s.user.trim().is_empty() {
            payload["user"] = Json::from(s.user.trim());
        }
        let scratch = self.config_dir.join("resolve-scratch");
        let drp = source.as_ref().and_then(|s| s.get("kind")).and_then(Json::as_str) == Some("drp");
        // The library project as it was opened, kept then (the save seeds from it, in this
        // library or another).
        let kept = source
            .as_ref()
            .filter(|s| s.get("kind").and_then(Json::as_str) == Some("library"))
            .and_then(|s| s.get("sha256").and_then(Json::as_str))
            .and_then(|sha| crate::interchange::kept_original(&self.resolve_originals(), sha))
            .filter(|p| p.is_file());
        // The same for a `.drp`: its copy, which the save seeds from.
        let kept_drp = source
            .as_ref()
            .filter(|_| drp)
            .and_then(|s| s.get("sha256").and_then(Json::as_str))
            .and_then(|sha| crate::interchange::kept_drp(&self.resolve_originals(), sha))
            .filter(|p| p.is_file());
        if drp && !s.allow_unproven {
            return Err("A project opened from a .drp can be saved to Resolve only with \"Allow changes not yet \
                        proven against Resolve\" ticked: that way of saving is not proven against Resolve yet."
                .into());
        }
        if drp && kept_drp.is_none() {
            return Err("Splice no longer holds the .drp this project was opened from (its copy was removed); open \
                        the .drp again."
                .into());
        }
        Ok(json!({
            "payload": payload,
            "originals": {"library": kept.map(|p| Json::from(p.display().to_string())).unwrap_or(Json::Null), "drp": kept_drp.map(|p| Json::from(p.display().to_string())).unwrap_or(Json::Null)},
            "scratch": scratch.display().to_string(),
            "media": media,
            "drpSeed": drp && s.allow_unproven,
        }))
    }

    /// Runs the Resolve check or save on a worker.
    pub fn start_resolve_save(&mut self, s: &ResolveSave, confirm: bool) -> Result<(), String> {
        if self.interchange.is_some() {
            return Err("A turnover or project conversion is already running.".into());
        }
        let mut request = self.resolve_request(s, confirm)?;
        // The inputs this run is for (library, name, seed, timeline, options), as a check asks.
        let asked = self.resolve_request(s, false)?;
        if confirm {
            match &s.checked {
                Some((checked, Ok(r))) if *checked == asked && r.get("ok") == Some(&Json::Bool(true)) => {}
                _ => return Err("Check the save first: the settings changed since the last check.".into()),
            }
        }
        if let Some(scratch) = request.get("scratch").and_then(Json::as_str) {
            std::fs::create_dir_all(scratch).map_err(|e| format!("{scratch}: {e}"))?;
        }
        let what = if confirm { "Saving to the Resolve library" } else { "Checking the Resolve save" };
        self.notify(format!("{what}…"));
        let (p, base) = (self.doc.root_project()?, self.doc.base_dir().map(Path::to_path_buf));
        let store = splice_engine::stabilize::Store::new(self.stabilize_store());
        self.interchange = Some(crate::interchange::Job::stoppable(what, move |turn| {
            let (flat, notes) =
                crate::camera::without_scenes(crate::following::without_tracks(&p, base.as_deref(), store));
            if !notes.is_empty() {
                request["payload"]["timelines"] = json!([resolve_timeline(&flat, base.as_deref())]);
            }
            // The kept .drp is the version the project carries, before anything is made from it.
            let sha = request.pointer("/payload/seed/sha256").and_then(Json::as_str).unwrap_or_default();
            if let Some(kept) = request.pointer("/originals/drp").and_then(Json::as_str)
                && let Err(e) = crate::interchange::verify_kept_drp(Path::new(kept), sha)
            {
                return Outcome::ResolveSaved(Err(e), confirm, asked);
            }
            // (Nothing is in the library until its last step, the rename.)
            let at = |step, _: &Path, _: Option<&_>| {
                match step {
                    splice_nleprojects::resolve::writer::Step::Rename => turn.place(),
                    _ if turn.stopped() => Err("It was stopped before anything was written.".to_string()),
                    _ => Ok(()),
                }
                .map_err(splice_nleprojects::resolve::writer::SaveError::resolve)
            };
            let hooks = splice_nleprojects::resolve::writer::Hooks { at: Some(&at), ..Default::default() };
            let r = splice_nleprojects::cli::resolve_save_with(&request, hooks).map_err(|e| e.message.clone());
            let r = r.map(|mut v| {
                v["following"] = json!(notes);
                v
            });
            Outcome::ResolveSaved(r, confirm, asked)
        }));
        Ok(())
    }

    /// Takes in the outcome of a timeline export or import or a Resolve save, as
    /// [`SpliceApp::interchange_done`] does.
    pub(crate) fn take_timeline_outcome(&mut self, outcome: Outcome) -> Result<Option<Dialog>, (&'static str, String)> {
        let mut shown = None;
        match outcome {
            Outcome::TimelineExported(made) => {
                let written = made.and_then(|made| self.write_timeline_export(*made));
                shown = Some(written.map_err(|e| ("Could not export the timeline", e))?);
            }
            Outcome::TimelineImported(r) => {
                self.no_longer_opening();
                match r {
                    Ok(imp) => {
                        let mut d = crate::document::Document::migrated(imp.project, &imp.path, imp.warnings.clone());
                        d.path = None;
                        self.replace_document(d);
                        self.notify(format!("Imported {} as a new project (save it to keep it).", imp.path.display()));
                        if !imp.warnings.is_empty() {
                            shown = Some(Dialog::Notes(
                                format!("What did not carry over from {}", imp.path.display()),
                                imp.warnings,
                            ));
                        }
                    }
                    Err(e) => return Err(("Could not import the timeline", e)),
                }
            }
            Outcome::ResolveSaved(r, confirm, asked) => {
                if let Some(Dialog::ResolveSave(s)) = self.dialog.as_mut() {
                    s.running = false;
                    if confirm {
                        s.saved = Some(r.clone());
                    } else {
                        // Bound to the request the check ran: a setting changed meanwhile
                        // leaves the shown settings unchecked.
                        s.checked = Some((asked, r.clone()));
                    }
                }
                match (&r, confirm) {
                    (Ok(v), true) => {
                        let path = v.pointer("/project/path").and_then(Json::as_str).unwrap_or_default();
                        self.notify(format!("Saved a new Resolve project: {path}"));
                    }
                    (Ok(_), false) => self.notify("The Resolve save checks out."),
                    (Err(e), _) => self.notify_failure(format!("Resolve save: {e}")),
                }
            }
            _ => {}
        }
        Ok(shown)
    }

    /// The timeline export and Resolve save dialogs.
    pub fn timeline_dialog(&mut self, ctx: &egui::Context, dialog: Dialog, keep: &mut bool) -> Dialog {
        match dialog {
            Dialog::TimelineExport(mut s, mut why) => {
                egui::Modal::new(egui::Id::unique("timeline-export")).show(ctx, |ui| {
                    ui.set_width(560.0);
                    ui.heading("Export timeline");
                    egui::Grid::new("timeline-export-grid").num_columns(2).show(ui, |ui| {
                        let l = ui.label("Name");
                        if ui.text_edit_singleline(&mut s.name).labelled_by(l.id).changed() {
                            s.replace.clear();
                        }
                        ui.end_row();
                        let l = ui.label("Folder");
                        let mut f = s.folder.display().to_string();
                        if ui.add(egui::TextEdit::singleline(&mut f).desired_width(380.0)).labelled_by(l.id).changed() {
                            s.folder = PathBuf::from(f);
                            s.replace.clear();
                        }
                        ui.end_row();
                        if !self.doc.nests.is_empty() {
                            ui.label("Sequence");
                            ui.vertical(|ui| {
                                ui.radio_value(&mut s.this_sequence, false, "The whole project (main sequence)");
                                let open = self.doc.nests.last().map(|f| f.name.clone()).unwrap_or_default();
                                ui.radio_value(
                                    &mut s.this_sequence,
                                    true,
                                    format!("Only this nested sequence ({open})"),
                                );
                            });
                            ui.end_row();
                        }
                        ui.label("Formats");
                        ui.vertical(|ui| {
                            for (key, label, _) in FORMATS {
                                let mut on = s.formats.iter().any(|f| f == key);
                                if ui.checkbox(&mut on, label).changed() {
                                    s.formats.retain(|f| f != key);
                                    if on {
                                        s.formats.push(key.to_string());
                                    }
                                }
                            }
                            ui.checkbox(&mut s.audio_edl, "Sound EDLs too");
                        });
                        ui.end_row();
                        ui.label("Range");
                        ui.horizontal(|ui| {
                            ui.radio_value(&mut s.in_out, false, "Whole timeline");
                            ui.radio_value(&mut s.in_out, true, "In to Out");
                        });
                        ui.end_row();
                    });
                    ui.label(
                        RichText::new("What a format cannot carry is listed in the report, written beside the files.")
                            .small()
                            .color(theme::MUTED),
                    );
                    if let Some(w) = &why {
                        ui.colored_label(theme::WARN, theme::shown(w));
                    }
                    ui.horizontal(|ui| {
                        let label = if s.replace.is_empty() { "Export" } else { "Replace and export" };
                        if ui.button(label).clicked() {
                            match self.start_timeline_export((*s).clone()) {
                                Ok(()) => *keep = false,
                                Err(e) => why = Some(e),
                            }
                        }
                        if ui.button("Cancel").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                            *keep = false;
                        }
                    });
                });
                Dialog::TimelineExport(s, why)
            }
            Dialog::ResolveSave(mut s) => {
                egui::Modal::new(egui::Id::unique("resolve-save")).show(ctx, |ui| {
                    ui.set_width(640.0);
                    ui.heading("Save to Resolve library");
                    ui.label(RichText::new("Adds a new project to the library; no project already there is changed.").small().color(theme::MUTED));
                    let opened = self.doc.foreign.as_ref().is_some_and(|f| f.kind == crate::interchange::Kind::Resolve);
                    egui::Grid::new("resolve-save-grid").num_columns(2).show(ui, |ui| {
                        let l = ui.label("Library");
                        ui.add(egui::TextEdit::singleline(&mut s.library).desired_width(440.0)).labelled_by(l.id);
                        ui.end_row();
                        let l = ui.label("New project name");
                        ui.text_edit_singleline(&mut s.name).labelled_by(l.id);
                        ui.end_row();
                        let l = ui.label("Resolve user");
                        ui.add(egui::TextEdit::singleline(&mut s.user).hint_text("the library's user")).labelled_by(l.id);
                        ui.end_row();
                        if !opened {
                            let l = ui.label("Template project");
                            ui.add(egui::TextEdit::singleline(&mut s.template).hint_text(".../Projects/<name>/Project.db").desired_width(440.0))
                                .labelled_by(l.id);
                            ui.end_row();
                        }
                        let l = ui.label("Path map");
                        ui.add(egui::TextEdit::multiline(&mut s.path_map).hint_text("/this/computer/media => E:\\Media").desired_rows(2).desired_width(440.0))
                            .labelled_by(l.id);
                        ui.end_row();
                    });
                    ui.checkbox(&mut s.allow_unverified, "Allow media kinds Resolve has not been verified to take");
                    ui.checkbox(&mut s.allow_unproven, "Allow changes not yet proven against Resolve (track flags, position X, a .drp seed)");
                    // The check is for these settings only.
                    let current = self.resolve_request(&s, false);
                    let passed = matches!(&s.checked, Some((asked, Ok(r))) if current.as_ref().ok() == Some(asked) && r.get("ok") == Some(&Json::Bool(true)));
                    let stale = s.checked.as_ref().is_some_and(|(asked, _)| current.as_ref().ok() != Some(asked));
                    ui.horizontal(|ui| {
                        if ui.add_enabled(!s.running, egui::Button::new("Check")).clicked() {
                            match self.start_resolve_save(&s, false) {
                                Ok(()) => s.running = true,
                                Err(e) => s.checked = Some((current.clone().unwrap_or(Json::Null), Err(e))),
                            }
                        }
                        let save = ui.add_enabled(passed && !s.running && s.saved.is_none(), egui::Button::new("Save new project"));
                        if save.clicked() {
                            match self.start_resolve_save(&s, true) {
                                Ok(()) => s.running = true,
                                Err(e) => s.saved = Some(Err(e)),
                            }
                        }
                        if ui.button("Close").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                            *keep = false;
                        }
                        if s.running {
                            ui.spinner();
                        }
                    });
                    if stale {
                        ui.colored_label(theme::WARN, "The settings changed since the last check: check again to save.");
                    }
                    if let Err(e) = &current {
                        ui.colored_label(theme::WARN, theme::shown(e));
                    }
                    let shown = s.saved.clone().or_else(|| s.checked.as_ref().map(|c| c.1.clone()));
                    if let Some(r) = shown {
                        egui::ScrollArea::vertical().max_height(300.0).show(ui, |ui| resolve_report(ui, &r, s.saved.is_some()));
                    }
                });
                Dialog::ResolveSave(s)
            }
            other => other,
        }
    }
}

/// A Resolve save's report: written, needs permission, not written; or the refusal.
fn resolve_report(ui: &mut Ui, r: &Result<Json, String>, saved: bool) {
    match r {
        Err(e) => {
            ui.colored_label(theme::WARN, RichText::new(theme::shown(&format!("Refused: {e}"))).strong());
        }
        Ok(v) => {
            if saved {
                let path = v.pointer("/project/path").and_then(Json::as_str).unwrap_or_default();
                ui.label(RichText::new(format!("Saved: {path}")).strong().color(theme::ACCENT));
            } else {
                ui.label(
                    RichText::new(format!(
                        "Check passed (self-check {}).",
                        v.get("selfCheck").and_then(Json::as_str).unwrap_or("?")
                    ))
                    .strong(),
                );
            }
            if let Some(warning) = v.get("warning").and_then(Json::as_str) {
                ui.colored_label(theme::WARN, RichText::new(theme::shown(warning)).strong());
            }
            let lines = v.get("lines").and_then(Json::as_array).cloned().unwrap_or_default();
            // `splice_nleprojects::resolve::writer`: "written" (exactly), "not written", and the others.
            let status = |l: &Json| l.get("status").and_then(Json::as_str).unwrap_or_default().to_string();
            let (written, not): (Vec<_>, Vec<_>) =
                lines.iter().partition(|l| status(l) == splice_nleprojects::resolve::writer::EXACT);
            let line_text = |l: &Json| {
                let what = l.get("what").and_then(Json::as_str).unwrap_or_default();
                let n = l.get("count").and_then(Json::as_u64).unwrap_or(0);
                let ex: Vec<String> = l
                    .get("examples")
                    .and_then(Json::as_array)
                    .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
                    .unwrap_or_default();
                theme::shown(&if ex.is_empty() {
                    format!("{what} ({n})")
                } else {
                    format!("{what} ({n}): {}", ex.join(", "))
                })
            };
            ui.label(RichText::new("Written").strong());
            for l in &written {
                ui.label(RichText::new(line_text(l)).small());
                every_place(ui, l);
            }
            let following = v.get("following").and_then(Json::as_array).cloned().unwrap_or_default();
            if !following.is_empty() {
                ui.label(RichText::new("What follows a track").strong());
                for n in &following {
                    let line = theme::shown(n.as_str().unwrap_or_default());
                    ui.label(RichText::new(line).small().color(theme::WARN));
                }
            }
            let needs = v.get("needs").and_then(Json::as_array).cloned().unwrap_or_default();
            if !needs.is_empty() {
                ui.label(RichText::new("Needs your permission").strong());
                for n in &needs {
                    ui.label(RichText::new(theme::shown(n.as_str().unwrap_or_default())).small());
                }
            }
            if !not.is_empty() {
                ui.label(RichText::new("Not written").strong());
                for l in &not {
                    let s = status(l);
                    let text = if s == splice_nleprojects::resolve::writer::NOT_WRITTEN {
                        line_text(l)
                    } else {
                        format!("{s}: {}", line_text(l))
                    };
                    ui.label(RichText::new(text).small().color(theme::WARN));
                    every_place(ui, l);
                }
            }
            for n in v.get("notes").and_then(Json::as_array).cloned().unwrap_or_default() {
                ui.label(RichText::new(theme::shown(n.as_str().unwrap_or_default())).small().color(theme::MUTED));
            }
        }
    }
}

/// A sequence as the Resolve save takes it.
fn resolve_timeline(p: &ValidProject, base: Option<&Path>) -> Json {
    let mut timeline = crate::interchange::reference_json(p, base);
    unlink_lone(&mut timeline);
    timeline["name"] = Json::from(p.name.clone());
    timeline
}

/// Takes the link off a clip whose partners are all gone (the picture whose sound was deleted): the
/// writer then takes Resolve's link to them off too.
fn unlink_lone(timeline: &mut Json) {
    let group = |c: &Json| c.get("linkGroup").and_then(Json::as_str).filter(|g| !g.is_empty()).map(str::to_owned);
    let Some(clips) = timeline.get_mut("clips").and_then(Json::as_array_mut) else { return };
    let mut members = std::collections::HashMap::new();
    for g in clips.iter().filter_map(group) {
        *members.entry(g).or_insert(0) += 1;
    }
    for c in clips.iter_mut().filter(|c| group(c).is_some_and(|g| members[&g] == 1)) {
        if let Some(c) = c.as_object_mut() {
            c.remove("linkGroup");
        }
    }
}

/// Every place of a report line, when the line shows only its first few: the whole list, and a
/// note when the list itself was cut short. None when the line shows them all.
fn all_places(l: &Json) -> Option<(Vec<String>, Option<String>)> {
    let strings = |k: &str| -> Vec<String> {
        l.get(k)
            .and_then(Json::as_array)
            .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
            .unwrap_or_default()
    };
    let (shown, all) = (strings("examples"), strings("all"));
    if all.len() <= shown.len() {
        return None;
    }
    let count = l.get("count").and_then(Json::as_u64).unwrap_or(0) as usize;
    let capped = (count > all.len()).then(|| format!("Only the first {} of {count} are listed here.", all.len()));
    Some((all, capped))
}

/// A folded, scrolling list of every place of a report line that shows only the first few.
fn every_place(ui: &mut Ui, l: &Json) {
    let Some((all, capped)) = all_places(l) else { return };
    let what = l.get("what").and_then(Json::as_str).unwrap_or_default().to_string();
    let status = l.get("status").and_then(Json::as_str).unwrap_or_default().to_string();
    ui.push_id((status, what), |ui| {
        egui::CollapsingHeader::new(RichText::new(format!("Show all {}", all.len())).small()).show(ui, |ui| {
            egui::ScrollArea::vertical().max_height(150.0).show(ui, |ui| {
                for place in &all {
                    ui.label(RichText::new(theme::shown(place)).small());
                }
            });
            if let Some(note) = &capped {
                ui.label(RichText::new(note).small().color(theme::MUTED));
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_clip_whose_partners_are_gone_is_sent_without_its_link() {
        let mut t = json!({"clips": [{"id": "a", "linkGroup": "one"}, {"id": "b", "linkGroup": "two"},
            {"id": "c", "linkGroup": "two"}, {"id": "d"}]});
        unlink_lone(&mut t);
        assert_eq!(
            t["clips"],
            json!([{"id": "a"}, {"id": "b", "linkGroup": "two"}, {"id": "c", "linkGroup": "two"}, {"id": "d"}])
        );
    }

    #[test]
    fn every_place_of_a_report_line_can_be_reached() {
        let places: Vec<String> = (1..=8).map(|n| format!("Cut 1 · shot {n} at 0:0{n}")).collect();
        let line = json!({"status": "not written", "what": "Grades", "count": 8,
            "examples": places[..5], "all": places});
        let (all, capped) = all_places(&line).unwrap();
        assert_eq!(all.last(), places.last(), "the eighth shot is in the list");
        assert!(capped.is_none());
        // A line that shows all of them needs no list.
        let small = json!({"status": "written", "what": "x", "count": 2, "examples": ["a", "b"], "all": ["a", "b"]});
        assert!(all_places(&small).is_none());
        // A list the writer cut short says so.
        let cut = json!({"status": "not written", "what": "y", "count": 2500, "examples": places[..5], "all": places});
        assert!(all_places(&cut).unwrap().1.unwrap().contains("first 8 of 2500"));
    }

    #[test]
    fn path_map_lines() {
        let r = path_rules("/a => E:\\A\n\n /b=>F:\\B ").unwrap();
        assert_eq!(r, vec![json!({"from": "/a", "to": "E:\\A"}), json!({"from": "/b", "to": "F:\\B"})]);
        assert!(path_rules("nothing").is_err());
    }
}
