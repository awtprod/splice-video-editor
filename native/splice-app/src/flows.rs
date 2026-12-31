//! The delivery and interchange flows: export, AAF turnover, opening Premiere and Resolve
//! projects and saving back to Premiere. Each runs on a worker ([`crate::export`],
//! [`crate::interchange`]); these methods start them, take in their results and draw their
//! dialogs.

use std::path::{Path, PathBuf};

use egui::{Id, RichText};

use crate::app::SpliceApp;
use crate::commands::Command;
use crate::dialogs::Dialog;
use crate::export::{Colour, ExportSettings, Mixdown, PRESETS, Span};
use crate::guard::Leave;
use crate::interchange::{AafSettings, Fades, Outcome};
use crate::theme;

/// How the questions before a turnover end.
const REPLACE_IT: &str = "already exists. Replace it?";
const GO_ON: &str = "Go on?";

/// Why an export has not begun, each line by itself; what is asked at the end is no warning.
fn question(ui: &mut egui::Ui, why: &str) {
    let (first, last) = why.rsplit_once('\n').filter(|w| w.1 == splice_engine::subject::LIKE_THIS).unwrap_or((why, ""));
    let lines = |ui: &mut egui::Ui| {
        for line in first.lines() {
            ui.colored_label(theme::WARN, line);
        }
    };
    // (Only a long list scrolls: with it the dialog takes some frames to find its size.)
    match first.lines().count() > 10 {
        true => _ = egui::ScrollArea::vertical().id_salt("why").max_height(300.0).show(ui, lines),
        false => lines(ui),
    }
    if !last.is_empty() {
        ui.label(RichText::new(last).strong());
    }
}

impl SpliceApp {
    /// Where exports and turnovers go by default: the project's folder, the last folder, home.
    pub(crate) fn delivery_folder(&self) -> PathBuf {
        self.doc
            .base_dir()
            .map(Path::to_path_buf)
            .filter(|d| d.is_dir())
            .or_else(|| self.prefs.last_folder.clone().filter(|d| d.is_dir()))
            .or_else(|| std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from))
            .unwrap_or_else(|| PathBuf::from("."))
    }

    /// File > AAF turnover for sound…
    pub fn open_aaf_dialog(&mut self) {
        // Named for the whole project (what it turns over unless told otherwise).
        let p = self.doc.root_project().unwrap_or_else(|_| self.doc.project().clone());
        let s = AafSettings::new(&p.name.clone(), &self.delivery_folder(), p.frame_rate);
        self.dialog = Some(Dialog::Aaf(Box::new(s), None));
    }

    /// File > Open Premiere project… / Open Resolve project or library…
    pub fn request_foreign_open(&mut self, purpose: crate::dialogs::Purpose) {
        self.open_file_dialog(purpose);
    }

    /// Reads what a Premiere or Resolve project holds (on a worker), then offers its sequences.
    pub fn inspect_foreign(&mut self, path: PathBuf) {
        self.notify(format!("Reading {}…", path.display()));
        let shown = path.display().to_string();
        self.interchange = Some(crate::interchange::Job::spawn(format!("Reading {shown}"), move || {
            Outcome::Inspected(crate::interchange::inspect(&path))
        }));
    }

    /// The write rule ([`crate::guard`]) for a delivery to `path`: refused over anything the
    /// project reads or was opened from; another existing file only once `replace` confirms it.
    /// Returns the file to write: the destination as the system resolves it.
    pub fn confirmed_destination(&self, path: &Path, replace: Option<&Path>) -> Result<PathBuf, String> {
        self.guard().confirmed(path, |p| replace.is_some_and(|r| crate::guard::same_file(r, p)))
    }

    /// What an interchange export writes: the whole project with every open nest written back,
    /// unless the user chose the nested sequence open alone (`this_sequence`).
    pub fn exported_project(&self, this_sequence: bool) -> Result<splice_model::ValidProject, String> {
        if this_sequence && !self.doc.nests.is_empty() {
            Ok(self.doc.project().clone())
        } else {
            self.doc.root_project()
        }
    }

    /// [`crate::export::caption_plan`] for the open sequence and selection.
    pub fn caption_plan(&self, s: &ExportSettings) -> Result<(Vec<crate::export::CaptionTarget>, Vec<Leave>), String> {
        let selection: Vec<_> = self.selection.iter().cloned().collect();
        crate::export::caption_plan(&self.guard(), self.doc.project(), &selection, s)
    }

    /// Starts an AAF turnover (the dialog's button, and tests).
    pub fn start_turnover(&mut self, settings: AafSettings) -> Result<(), String> {
        if self.interchange.is_some() {
            return Err("A turnover or project conversion is already running.".into());
        }
        if settings.path.as_os_str().is_empty() {
            return Err("Choose where to write the AAF.".into());
        }
        let mut settings = settings;
        let to = self.confirmed_destination(&settings.path, settings.replace.as_deref());
        settings.place = None;
        if settings.consolidate {
            // A folder beside the AAF, by name: the AAF names its files relative to it.
            let name = Path::new(&settings.media_folder);
            let plain = matches!(name.components().collect::<Vec<_>>().as_slice(), [std::path::Component::Normal(_)]);
            if !plain {
                return Err(format!(
                    "The media folder is a folder name beside the AAF (not a path): \"{}\".",
                    settings.media_folder
                ));
            }
            let path = to.clone().or_else(|_| crate::guard::resolve(&settings.path));
            let path = path.unwrap_or_else(|_| settings.path.clone());
            let beside = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
            self.guard().check_folder(&beside.join(name))?;
            if !settings.only_new {
                let place = crate::turnovers::place(&self.config_dir, beside, &settings.media_folder)?;
                self.guard().check_folder(&beside.join(&place.folder))?;
                let agreed = settings.agreed_folder.as_ref() == Some(&place.folder);
                if let Some(asks) = place.asks.as_ref().filter(|_| !agreed) {
                    // (With the question about the .aaf, if there is one: a yes is to both.)
                    return Err(match &to {
                        Err(e) if !e.ends_with(REPLACE_IT) => e.clone(),
                        Err(e) => format!("{asks} {e}"),
                        Ok(_) => format!("{asks} {GO_ON}"),
                    });
                }
                settings.place = Some(place);
            }
        }
        settings.path = to?;
        let project = self.exported_project(settings.this_sequence)?;
        let base = self.doc.base_dir().map(Path::to_path_buf);
        let shown = settings.path.display().to_string();
        self.interchange = Some(crate::interchange::Job::stoppable(format!("Writing {shown}"), move |turn| {
            Outcome::Turnover(crate::interchange::turnover_in_turn(&project, base.as_deref(), &settings, turn))
        }));
        self.notify(format!("Writing {shown}…"));
        Ok(())
    }

    /// What the user is asked before a turnover replaces something or takes another folder, and which
    /// folder that is about: [`SpliceApp::start_turnover`] said `why` it did not begin.
    fn aaf_question(&self, s: &mut AafSettings, why: &str) {
        let asks = why.ends_with(REPLACE_IT) || why.ends_with(GO_ON);
        s.asked = asks.then(|| s.path.clone());
        let path = crate::guard::resolve(&s.path).unwrap_or_else(|_| s.path.clone());
        let place = path.parent().map(|p| crate::turnovers::place(&self.config_dir, p, &s.media_folder));
        s.asked_folder = place.filter(|_| asks && s.consolidate).and_then(Result::ok).map(|p| p.folder);
    }

    /// Opens sequence or timeline `index` of a Premiere or Resolve project (on a worker).
    pub fn open_foreign(&mut self, path: PathBuf, index: i64) -> Result<(), String> {
        if self.interchange.is_some() {
            return Err("A turnover or project conversion is already running.".into());
        }
        let shown = path.display().to_string();
        let keep = self.resolve_originals();
        self.interchange = Some(crate::interchange::Job::spawn(format!("Opening {shown}"), move || {
            Outcome::Opened(crate::interchange::open(&path, index, Some(&keep)))
        }));
        // The user has chosen to replace this document: it takes no more edits until the new
        // one is in (or the open fails and it is given back).
        self.stop_program();
        self.doc.editor.edit_block = Some(format!("Opening {shown}…"));
        self.dialog = Some(Dialog::Busy(format!("Opening {shown}…")));
        self.notify(format!("Opening {shown}…"));
        Ok(())
    }

    /// Saves the project back into the Premiere project it was opened from (on a worker).
    pub fn save_premiere_now(&mut self) -> Result<(), String> {
        let foreign = self.doc.foreign.clone().ok_or("This project was not opened from a Premiere project.")?;
        if self.doc.premiere_original().is_none() {
            return Err("This project was not opened from a Premiere project.".into());
        }
        if self.interchange.is_some() {
            return Err("A turnover or project conversion is already running.".into());
        }
        // The .prproj is this operation's own file; nothing else the project reads may be.
        let guard = self.guard();
        guard.check(&foreign.path, Some(&foreign.path))?;
        // Every copy of an earlier version it may keep beside the file.
        for n in 1..=crate::interchange::BACKUP_COPIES {
            guard.check(&crate::interchange::premiere_backup_numbered(&foreign.path, n), None)?;
        }
        // A project is saved whole, whatever nest is open.
        let project = self.doc.root_project()?;
        let base = self.doc.base_dir().map(Path::to_path_buf);
        let shown = foreign.path.display().to_string();
        let store = self.shared_stabilizer().store().clone();
        self.interchange = Some(crate::interchange::Job::stoppable(format!("Saving {shown}"), move |turn| {
            let (project, notes) =
                crate::camera::without_scenes(crate::following::without_tracks(&project, base.as_deref(), store));
            let saved = crate::interchange::save_premiere_in_turn(
                &project,
                &foreign.path,
                foreign.index,
                base.as_deref(),
                foreign.disk.as_ref(),
                turn,
            );
            Outcome::PremiereSaved(saved, notes)
        }));
        self.notify(format!("Saving back to {shown}…"));
        Ok(())
    }

    /// Takes in a finished interchange job.
    pub fn take_interchange(&mut self) {
        // (What was asked for in the chat, or by another program, is the answer there.)
        let Some(outcome) = self.interchange.as_ref().filter(|j| !j.for_tool).and_then(|j| j.take()) else { return };
        self.interchange = None;
        match self.interchange_done(outcome) {
            Ok(None) => {}
            Ok(shown) => self.dialog = shown,
            Err((title, why)) => self.show_error(title, why),
        }
    }

    /// The open project takes edits again: no other one takes its place now.
    pub(crate) fn no_longer_opening(&mut self) {
        self.doc.editor.edit_block = None;
        if matches!(self.dialog, Some(Dialog::Busy(_))) {
            self.dialog = None;
        }
    }

    /// Takes in what a job produced. What there is to read or to answer is handed back, not
    /// shown: the user may have a dialog open, and a tool's caller is told instead.
    pub(crate) fn interchange_done(&mut self, outcome: Outcome) -> Result<Option<Dialog>, (&'static str, String)> {
        if matches!(outcome, Outcome::TimelineExported(_) | Outcome::TimelineImported(_) | Outcome::ResolveSaved(..)) {
            return self.take_timeline_outcome(outcome);
        }
        if matches!(outcome, Outcome::Opened(_) | Outcome::Failed(_)) {
            self.no_longer_opening();
        }
        let mut shown = None;
        match outcome {
            Outcome::Inspected(Ok(found)) => {
                self.notify(format!(
                    "{}: {} {}",
                    found.path.display(),
                    found.sequences.len(),
                    if found.kind == crate::interchange::Kind::Premiere { "sequences" } else { "timelines" }
                ));
                shown = Some(Dialog::ForeignPick(Box::new(found), 0));
            }
            Outcome::Opened(Ok(opened)) => {
                let mut d =
                    crate::document::Document::migrated(opened.project, &opened.foreign.path, opened.notes.clone());
                let name = opened.foreign.path.display().to_string();
                let kind = opened.foreign.kind;
                d.foreign = Some(opened.foreign);
                self.replace_document(d);
                self.notify(format!("Opened {name} ({}, read only: save to keep it as a Splice project)", kind.name()));
                if !opened.notes.is_empty() {
                    shown = Some(Dialog::Notes(format!("What did not carry over from {}", kind.name()), opened.notes));
                }
            }
            Outcome::PremiereSaved(Ok(saved), notes) => {
                let kept = match &saved.disk.backup {
                    Some(b) => format!(" (the project as it was is kept as {})", b.display()),
                    None => String::new(),
                };
                self.notify(format!("Saved back to {}{kept}", saved.path.display()));
                // What the file holds now is what the next save back may replace.
                if let Some(f) = self.doc.foreign.as_mut().filter(|f| f.path == saved.path) {
                    f.disk = Some(saved.disk);
                }
                let mut lost = self.inputs_not_carried();
                lost.extend(notes);
                if !lost.is_empty() {
                    shown = Some(Dialog::Notes("What Premiere does not get".into(), lost));
                }
            }
            Outcome::Turnover(Ok(report)) => {
                crate::turnovers::remember(&self.config_dir, &report.wavs);
                self.notify(format!("Wrote {}", report.aaf.display()));
                shown = Some(Dialog::TurnoverDone(report.text));
            }
            Outcome::Inspected(Err(e)) | Outcome::Opened(Err(e)) => return Err(("Could not open the project", e)),
            Outcome::PremiereSaved(Err(e), _) => return Err(("Could not save the Premiere project", e)),
            Outcome::Failed(e) => return Err(("The operation failed", e)),
            Outcome::TimelineExported(_) | Outcome::TimelineImported(_) | Outcome::ResolveSaved(..) => {}
            Outcome::Turnover(Err(e)) => {
                self.notify_failure(format!("AAF turnover: {e}"));
                shown = Some(Dialog::TurnoverDone(format!("The turnover was not written.\n\n{e}")));
            }
        }
        Ok(shown)
    }

    /// Draws the delivery and interchange dialogs (from [`SpliceApp::show_dialog`]).
    pub fn delivery_dialog(&mut self, ctx: &egui::Context, dialog: Dialog, keep: &mut bool) -> Dialog {
        match dialog {
            Dialog::ForeignPick(found, mut chosen) => {
                egui::Modal::new(Id::unique("foreign-pick")).show(ctx, |ui| {
                    ui.set_width(560.0);
                    let what = if found.kind == crate::interchange::Kind::Premiere { "sequence" } else { "timeline" };
                    ui.heading(format!("Open from {}", found.kind.name()));
                    ui.label(found.path.display().to_string());
                    ui.label(format!("Choose the {what} to open (the file is only read):"));
                    egui::ScrollArea::vertical().max_height(220.0).show(ui, |ui| {
                        for (i, name) in found.sequences.iter().enumerate() {
                            ui.radio_value(&mut chosen, i, name);
                        }
                        if found.sequences.is_empty() {
                            ui.label(RichText::new(format!("No {what} names found; the first will open.")).small());
                        }
                    });
                    if !found.warnings.is_empty() {
                        ui.collapsing(format!("{} things will not carry over", found.warnings.len()), |ui| {
                            egui::ScrollArea::vertical().max_height(160.0).show(ui, |ui| {
                                for w in &found.warnings {
                                    ui.label(RichText::new(w).small());
                                }
                            });
                        });
                    }
                    ui.horizontal(|ui| {
                        if ui.button("Open").clicked() {
                            let then = crate::dialogs::Then::OpenForeign(found.path.clone(), chosen as i64);
                            let settled = self.open_settled.take().is_some_and(|p| p == found.path) && !self.shares();
                            if settled {
                                self.continue_with(then);
                            } else {
                                self.leave_for(then);
                            }
                            *keep = false;
                        }
                        if ui.button("Cancel").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                            self.open_settled = None;
                            *keep = false;
                        }
                    });
                });
                Dialog::ForeignPick(found, chosen)
            }
            Dialog::Notes(title, lines) => {
                egui::Modal::new(Id::unique("notes")).show(ctx, |ui| {
                    ui.set_width(620.0);
                    ui.heading(&title);
                    egui::ScrollArea::vertical().max_height(360.0).show(ui, |ui| {
                        for l in &lines {
                            // (What comes to light in the other program: not a line among others.)
                            if l.starts_with("WARNING") {
                                ui.colored_label(crate::theme::WARN, RichText::new(crate::theme::shown(l)).strong());
                                continue;
                            }
                            ui.label(RichText::new(crate::theme::shown(l)).small());
                        }
                    });
                    if ui.button("Close").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                        *keep = false;
                    }
                });
                Dialog::Notes(title, lines)
            }
            Dialog::Export(mut s, mut error) => {
                egui::Modal::new(Id::unique("export")).show(ctx, |ui| {
                    ui.set_width(620.0);
                    ui.heading("Export");
                    let mut browse = false;
                    egui::Grid::new("export-grid").num_columns(2).show(ui, |ui| {
                        self.export_preset_row(ui, &mut s);
                        ui.label("Format");
                        let label = crate::export::label(&s.preset).to_string();
                        egui::ComboBox::from_id_salt("export-preset")
                            .selected_text(label)
                            .width(320.0)
                            .height(520.0)
                            .show_ui(ui, |ui| {
                                for (p, l) in PRESETS {
                                    if ui.selectable_label(s.preset == *p, *l).clicked() {
                                        s.preset = (*p).to_string();
                                        s.with_extension();
                                        s.asked = None;
                                    }
                                }
                            });
                        ui.end_row();
                        self.export_encoder_row(ui, &s);
                        self.export_quality_rows(ui, &mut s);
                        ui.label("File");
                        ui.horizontal(|ui| {
                            let mut text = s.path.display().to_string();
                            if ui.add(egui::TextEdit::singleline(&mut text).desired_width(400.0)).changed() {
                                s.path = PathBuf::from(text);
                                // A question about another file no longer applies.
                                s.asked = None;
                                error = None;
                            }
                            browse = ui.button("Browse…").clicked();
                        });
                        ui.end_row();
                        // A long path runs out of its field: the name is what tells exports apart.
                        ui.label("");
                        let name = s.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                        ui.label(RichText::new(named(&s, &name)).small().color(theme::MUTED));
                        ui.end_row();
                        let pictures = crate::export::pictures(&s.preset).is_some();
                        ui.label("Range");
                        ui.horizontal(|ui| {
                            ui.radio_value(&mut s.span, Span::Whole, "Whole sequence");
                            ui.radio_value(&mut s.span, Span::InOut, "In to Out");
                            ui.radio_value(&mut s.span, Span::Selection, "Selected clips");
                        });
                        ui.end_row();
                        let p = self.doc.project();
                        let (mut w, mut h) = s.size.unwrap_or((p.width, p.height));
                        let mut own_size = s.size.is_some();
                        ui.label("Size");
                        ui.horizontal(|ui| {
                            ui.checkbox(&mut own_size, "Other than the sequence's");
                            ui.add_enabled(own_size, egui::DragValue::new(&mut w).range(16..=8192));
                            ui.label("×");
                            ui.add_enabled(own_size, egui::DragValue::new(&mut h).range(16..=8192));
                        });
                        s.size = own_size.then_some((w & !1, h & !1));
                        ui.end_row();
                        ui.label("Frame rate");
                        let shown = s.rate.map_or_else(
                            || format!("{:.3} (the sequence's)", p.frame_rate.as_f64()),
                            |r| format!("{:.3}", r.as_f64()),
                        );
                        egui::ComboBox::from_id_salt("export-rate").selected_text(shown).show_ui(ui, |ui| {
                            ui.selectable_value(&mut s.rate, None, "The sequence's");
                            for (name, n, d) in crate::dialogs::RATES {
                                if let Some(r) = splice_model::FrameRate::new(*n, *d) {
                                    ui.selectable_value(&mut s.rate, Some(r), *name);
                                }
                            }
                        });
                        ui.end_row();
                        if !pictures {
                            ui.label("Colour");
                            egui::ComboBox::from_id_salt("export-colour")
                                .selected_text(Colour::ALL.iter().find(|(c, _)| *c == s.colour).map_or("", |(_, l)| l))
                                .show_ui(ui, |ui| {
                                    for (c, l) in Colour::ALL {
                                        ui.selectable_value(&mut s.colour, c, l);
                                    }
                                });
                            ui.end_row();
                            ui.label("Sound");
                            egui::ComboBox::from_id_salt("export-mixdown")
                                .selected_text(
                                    Mixdown::ALL.iter().find(|(m, _)| *m == s.mixdown).map_or("", |(_, l)| l),
                                )
                                .show_ui(ui, |ui| {
                                    for (m, l) in Mixdown::ALL {
                                        ui.selectable_value(&mut s.mixdown, m, l);
                                    }
                                });
                            ui.end_row();
                            ui.label("Loudness");
                            ui.horizontal(|ui| {
                                let mut on = s.loudness.is_some();
                                let mut v = s.loudness.unwrap_or(-23.0);
                                ui.checkbox(&mut on, "Normalize to");
                                ui.add_enabled(
                                    on,
                                    egui::DragValue::new(&mut v).range(-36.0..=-8.0).speed(0.1).suffix(" LUFS"),
                                );
                                s.loudness = on.then_some(v);
                                let mut cap = s.ceiling.is_some();
                                let mut c = s.ceiling.unwrap_or(-1.0);
                                ui.checkbox(&mut cap, "True-peak ceiling");
                                ui.add_enabled(
                                    cap,
                                    egui::DragValue::new(&mut c).range(-24.0..=0.0).speed(0.1).suffix(" dBTP"),
                                );
                                s.ceiling = cap.then_some(c);
                            });
                            ui.end_row();
                        }
                        self.export_captions_row(ui, &mut s);
                        ui.label("Caption files");
                        ui.horizontal(|ui| {
                            use splice_model::edit::captions::CaptionFile;
                            for (kind, label) in
                                [(CaptionFile::Srt, "SubRip (.srt)"), (CaptionFile::Vtt, "WebVTT (.vtt)")]
                            {
                                let mut on = s.caption_files.contains(&kind);
                                if ui.checkbox(&mut on, label).changed() {
                                    s.caption_files.retain(|k| *k != kind);
                                    if on {
                                        s.caption_files.push(kind);
                                    }
                                }
                            }
                        });
                        ui.end_row();
                    });
                    crate::title_fonts::export_warning(ui, self.doc.project(), s.burn_captions);
                    // (It starts once the user can have read what it says.)
                    let known = self.separate_export_ui(ui, &s);
                    if browse {
                        self.browse_export_file(&s);
                        *keep = false;
                    }
                    if let Some(e) = &error {
                        question(ui, e);
                    }
                    let mut retry = false;
                    if !s.caption_asked.is_empty() {
                        ui.horizontal_wrapped(|ui| {
                            if ui.add_enabled(known, egui::Button::new("Replace the caption files")).clicked() {
                                s.caption_replace.append(&mut s.caption_asked);
                                retry = true;
                            }
                            if ui.add_enabled(known, egui::Button::new("Keep them (no caption files)")).clicked() {
                                s.caption_keep.extend(s.caption_asked.drain(..).map(|a| a.path));
                                retry = true;
                            }
                        });
                    }
                    ui.horizontal(|ui| {
                        // One export runs at a time: while one does, the next goes in the queue.
                        let looking = "Looking whether the separated sound is there…";
                        let why = if known { "An export is running: add this one to the queue." } else { looking };
                        let now = ui
                            .add_enabled(known && self.export.is_none(), egui::Button::new("Export"))
                            .on_disabled_hover_text(why)
                            .clicked();
                        let later = ui
                            .add_enabled(known, egui::Button::new("Add to queue"))
                            .on_disabled_hover_text(looking)
                            .on_hover_text("Exports it as it is now, after those before it, while you keep editing")
                            .clicked();
                        if now || later {
                            s.queue = later;
                            s.lost = false;
                            self.timeline.marks.told.clear();
                            s.replace = None;
                            s.caption_replace.clear();
                            s.caption_keep.clear();
                            retry = true;
                        }
                        if s.asked.as_ref().is_some_and(|a| a.path == s.path)
                            && ui.add_enabled(known, egui::Button::new("Replace")).clicked()
                        {
                            s.replace = s.asked.clone();
                            retry = true;
                        }
                        let lost = error.as_ref().is_some_and(|e| e.ends_with(splice_engine::subject::LIKE_THIS));
                        if lost && ui.add_enabled(known, egui::Button::new("Export like this")).clicked() {
                            s.lost = true;
                            retry = true;
                        }
                        if retry {
                            let started =
                                if s.queue { self.queue_export((*s).clone()) } else { self.start_export((*s).clone()) };
                            match started {
                                Ok(()) => *keep = false,
                                Err(e) => {
                                    // Remember which files were asked about: Replace confirms them.
                                    s.asked = if e.ends_with("already exists. Replace it?") {
                                        Some(Leave::of(&s.path))
                                    } else {
                                        s.asked.take().filter(|a| s.replace.as_ref() == Some(a))
                                    };
                                    s.caption_asked = if e.ends_with("Replace the caption files?") {
                                        self.caption_plan(&s).map(|(_, a)| a).unwrap_or_default()
                                    } else {
                                        Vec::new()
                                    };
                                    error = Some(e);
                                }
                            }
                        }
                        if ui.button("Cancel").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                            *keep = false;
                        }
                    });
                });
                if !*keep && matches!(self.dialog, Some(Dialog::ExportRunning)) {
                    // The export started: its progress dialog replaces this one.
                }
                Dialog::Export(s, error)
            }
            Dialog::ExportRunning => {
                let mut to_queue = false;
                egui::Modal::new(Id::unique("export-running")).show(ctx, |ui| {
                    ui.set_width(480.0);
                    match &self.export {
                        Some(job) => {
                            let (done, total) = job.progress();
                            ui.heading("Exporting");
                            ui.label(job.settings.makes().display().to_string());
                            ui.label(job.stage());
                            let f = if total > 0 { done as f32 / total as f32 } else { 0.0 };
                            ui.add(egui::ProgressBar::new(f).text(format!("{done} of {total} frames")));
                            crate::queue::stall_note(ui, job, self.queue.stall);
                            let cancel = ui.add_enabled(!job.cancelled(), egui::Button::new("Cancel"));
                            if cancel.clicked() {
                                job.cancel();
                            }
                            ui.label(RichText::new("Keep editing: the export goes on in the render queue.").small());
                            if ui.button("Keep editing").clicked() {
                                to_queue = true;
                                *keep = false;
                            }
                        }
                        // The noise of its clips is measured first.
                        None => match self.next_export() {
                            Some(i) => {
                                ui.heading("Exporting");
                                ui.label(self.queue.jobs[i].settings.makes().display().to_string());
                                ui.horizontal(|ui| {
                                    ui.spinner();
                                    ui.label(crate::queue::waits_for(self.noise_before(i)));
                                });
                                if ui.button("Cancel").clicked() {
                                    self.queue.jobs[i].state = crate::queue::State::Cancelled;
                                    self.notify("Export cancelled; nothing was written.");
                                    *keep = false;
                                }
                                ui.label(
                                    RichText::new("Keep editing: the export goes on in the render queue.").small(),
                                );
                                if ui.button("Keep editing").clicked() {
                                    to_queue = true;
                                    *keep = false;
                                }
                            }
                            None => *keep = false,
                        },
                    }
                });
                if to_queue {
                    self.show_tab(crate::app::Tab::Queue);
                }
                ctx.request_repaint_after(std::time::Duration::from_millis(100));
                Dialog::ExportRunning
            }
            Dialog::QueueQuit => {
                self.queue_quit_dialog(ctx, keep);
                Dialog::QueueQuit
            }
            Dialog::ExportDone(summary, warnings, ok) => {
                egui::Modal::new(Id::unique("export-done")).show(ctx, |ui| {
                    ui.set_width(560.0);
                    ui.heading(if ok { "Export finished" } else { "Export did not finish" });
                    ui.label(&summary);
                    if !warnings.is_empty() {
                        ui.label(RichText::new(format!("{} warnings:", warnings.len())).color(theme::WARN));
                        egui::ScrollArea::vertical().max_height(200.0).show(ui, |ui| {
                            for w in &warnings {
                                ui.label(RichText::new(w).small());
                            }
                        });
                    }
                    if ui.button("Close").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                        *keep = false;
                    }
                });
                Dialog::ExportDone(summary, warnings, ok)
            }
            Dialog::ExportAsks(id, why) => {
                // (Answered in the queue meanwhile, or taken off it: nothing is left to say yes to.)
                let asks = self.is_asking(id, &why);
                let mut yes = false;
                egui::Modal::new(Id::unique("export-asks")).show(ctx, |ui| {
                    ui.set_width(560.0);
                    ui.heading("Export did not finish");
                    ui.label(&why);
                    ui.horizontal(|ui| {
                        yes = asks && ui.button("Export like this").clicked();
                        if yes || ui.button("Close").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                            *keep = false;
                        }
                    });
                });
                if yes {
                    self.like_this_from_window(id);
                }
                Dialog::ExportAsks(id, why)
            }
            Dialog::Aaf(mut s, mut error) => {
                egui::Modal::new(Id::unique("aaf")).show(ctx, |ui| {
                    ui.set_width(600.0);
                    ui.heading("AAF turnover for sound");
                    egui::Grid::new("aaf-grid").num_columns(2).show(ui, |ui| {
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
                        ui.label("AAF file");
                        let mut text = s.path.display().to_string();
                        if ui.add(egui::TextEdit::singleline(&mut text).desired_width(420.0)).changed() {
                            s.path = PathBuf::from(text);
                            s.media_folder = crate::turnovers::sound_folder(&s.path);
                            s.asked = None;
                            error = None;
                        }
                        ui.end_row();
                        ui.label("Media");
                        ui.vertical(|ui| {
                            ui.radio_value(&mut s.consolidate, false, "Linked: point at the original files");
                            ui.radio_value(&mut s.consolidate, true, "Consolidated: mono Broadcast WAVs with handles");
                        });
                        ui.end_row();
                        ui.label("Handles");
                        ui.add_enabled(
                            s.consolidate,
                            egui::DragValue::new(&mut s.handle_frames).range(0..=3600).suffix(" frames"),
                        );
                        ui.end_row();
                        ui.label("Media folder");
                        ui.label(RichText::new(&s.media_folder).color(theme::MUTED));
                        ui.end_row();
                        ui.label("Fades");
                        ui.horizontal(|ui| {
                            ui.radio_value(&mut s.fades, Fades::Transition, "As transitions");
                            ui.radio_value(&mut s.fades, Fades::Gain, "In the clip gain");
                        });
                        ui.end_row();
                        ui.label("Sample rate");
                        ui.horizontal(|ui| {
                            ui.radio_value(&mut s.sample_rate, 48_000, "48 kHz");
                            ui.radio_value(&mut s.sample_rate, 96_000, "96 kHz");
                        });
                        ui.end_row();
                    });
                    ui.label(RichText::new(splice_aaf::turnover::TESTED_IN).small().color(theme::MUTED));
                    if let Some(e) = &error {
                        ui.colored_label(theme::WARN, e);
                    }
                    ui.horizontal(|ui| {
                        if ui.button("Write AAF").clicked() {
                            (s.replace, s.agreed_folder) = (None, None);
                            match self.start_turnover((*s).clone()) {
                                Ok(()) => *keep = false,
                                Err(e) => {
                                    // Remember what was asked about: Replace confirms that.
                                    self.aaf_question(&mut s, &e);
                                    error = Some(e);
                                }
                            }
                        }
                        let replaces = error.as_ref().is_some_and(|e| e.ends_with(REPLACE_IT));
                        let yes = if replaces { "Replace" } else { "Go on" };
                        if s.asked.as_ref() == Some(&s.path) && ui.button(yes).clicked() {
                            s.replace = s.asked.clone().filter(|_| replaces);
                            s.agreed_folder = s.asked_folder.clone();
                            match self.start_turnover((*s).clone()) {
                                Ok(()) => *keep = false,
                                Err(e) => {
                                    self.aaf_question(&mut s, &e);
                                    error = Some(e);
                                }
                            }
                        }
                        if ui.button("Cancel").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                            *keep = false;
                        }
                    });
                });
                Dialog::Aaf(s, error)
            }
            Dialog::TurnoverDone(text) => {
                egui::Modal::new(Id::unique("turnover-done")).show(ctx, |ui| {
                    ui.set_width(640.0);
                    ui.heading("AAF turnover");
                    egui::ScrollArea::vertical().max_height(380.0).show(ui, |ui| {
                        ui.label(RichText::new(&text).monospace().small());
                    });
                    if ui.button("Close").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                        *keep = false;
                    }
                });
                Dialog::TurnoverDone(text)
            }
            Dialog::ConfirmPremiereSave(path) => {
                egui::Modal::new(Id::unique("premiere-save")).show(ctx, |ui| {
                    ui.set_width(520.0);
                    ui.heading("Save back to Premiere?");
                    ui.label(format!("This replaces {} with the project as it is now.", path.display()));
                    ui.label(format!(
                        "The file as it is now is kept first as {} (or beside it under another number, when that \
                         name already holds a different version). If another program saved the project since you \
                         opened it, nothing is replaced.",
                        crate::interchange::premiere_backup(&path).display()
                    ));
                    ui.horizontal(|ui| {
                        if ui.button("Save back").clicked() {
                            self.pending.push(Command::SavePremiereNow);
                            *keep = false;
                        }
                        if ui.button("Cancel").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                            *keep = false;
                        }
                    });
                });
                Dialog::ConfirmPremiereSave(path)
            }
            Dialog::Busy(text) => {
                egui::Modal::new(Id::unique("busy")).show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(&text);
                    });
                });
                ctx.request_repaint_after(std::time::Duration::from_millis(100));
                if self.interchange.is_none() {
                    *keep = false;
                }
                Dialog::Busy(text)
            }
            other => other,
        }
    }
}

/// What the file is called, or what an image sequence is.
fn named(s: &ExportSettings, name: &str) -> String {
    let Some(kind) = crate::export::pictures(&s.preset) else { return format!("Named {name}") };
    let folder = splice_media::pictures::folder_of(std::path::Path::new(name));
    let light = if kind == splice_media::pictures::Picture::Exr { "Linear light, Rec. 709" } else { "Rec. 709" };
    format!("A new folder {}, with a file for each frame. {light}, no sound.", folder.display())
}
