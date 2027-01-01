//! The tools that open projects and hand them over to other programs. What other programs' files
//! hold is read and written on a worker ([`crate::interchange`]), as when the user does it from
//! the File menu; for a tool the outcome is the call's answer instead of a dialog ([`Asked`]).
//!
//! Unsaved work is never given up here: in the window the program's own question is asked
//! ([`SpliceApp::leave_for`]), and another program is told to save first.

use std::path::Path;

use serde_json::{Value, json};
use splice_model::{FrameRate, Time};

use super::change::short;
use super::eyes::Seen;
use super::files::{new_file, path_of, shown};
use super::schema::{choice, flag, list, number, object, text, whole};
use super::tools::{Did, Kind, Tool, cut, without_folders};
use crate::app::SpliceApp;
use crate::commands::Command;
use crate::dialogs::{Dialog, Then};
use crate::interchange::{AafSettings, Fades, Inspected, OpenAs, Outcome};
use crate::timeline_io::{ResolveSave, TimelineExport};
use crate::turnovers::sound_folder;

/// What is asked of a worker or of the program's own question, and what its answer is to become.
#[derive(Default)]
pub struct Asked {
    /// The project that was open ([`SpliceApp::generation`]), where another is to be.
    leaves: Option<u64>,
    /// The caller said that unsaved work may go.
    discard: bool,
    /// The sequence or timeline to open of a project that holds several.
    sequence: Option<String>,
    /// A save to Resolve that is being checked, and of which project: it is saved when that is well.
    resolve: Option<(Box<ResolveSave>, u64)>,
    /// What is opened once nothing of the user's is in the way.
    next: Option<Then>,
    /// What the user is asked about: whether unsaved work goes for this.
    question: Option<Then>,
    /// What there is to tell so far.
    told: String,
}

impl Asked {
    /// The job that was just begun is waited for.
    fn work(app: &mut SpliceApp) -> Did {
        app.its_job();
        Did::Converting(Box::default())
    }

    /// Whether it is to open something once nothing of the user's is in the way.
    pub(super) fn waits(&self) -> bool {
        self.next.is_some()
    }

    pub(super) fn question(&self) -> Option<&Then> {
        self.question.as_ref()
    }
}

/// What is told where the user was quicker.
const OTHER: &str = "The user opened another project meanwhile, so nothing else was opened.";

/// What another program is told that would have unsaved work given up.
const UNSAVED: &str = "The open project has changes that are not saved, so it stays open: save_project first.";

/// Timeline formats by the names a model knows them by, and [`crate::timeline_io::FORMATS`]'.
const FORMATS: [(&str, &str); 4] = [("fcpxml", "fcpxml"), ("fcp7_xml", "xmeml"), ("edl", "edl"), ("otio", "otio")];

pub fn tools() -> Vec<Tool> {
    let path = |about: &str| text(&format!("{about} The whole path."));
    let range = || choice(&["whole", "marks"], "All of it (unless given), or from the In to the Out mark.");
    let nest = || flag("Only the nested sequence that is open, not the project around it.");
    vec![
        open_project(false),
        Tool {
            name: "export_timeline",
            kind: Kind::Files,
            about: "Hands the edit over to another program: FCPXML (Resolve, Final Cut), FCP 7 XML (Premiere), EDL or OTIO, as new files in a folder. The answer lists what a format could not carry: tell the user.",
            schema: object(
                &[
                    ("formats", list(choice(&FORMATS.map(|f| f.0), "A format."), 1, 4, "Which.")),
                    ("folder", path("Where to.")),
                    ("name", text("The files' name without an ending (the project's if not given).")),
                    ("sound_edl", flag("EDLs of the sound tracks too.")),
                    ("range", range()),
                    ("this_sequence", nest()),
                ],
                &["formats", "folder"],
            ),
            run: export_timeline,
            says: |_, a| {
                let of = a["formats"].as_array().into_iter().flatten().filter_map(Value::as_str);
                let of = of.collect::<Vec<_>>().join(", ").replace('_', " ").to_uppercase();
                format!("Write the timeline as {of} to {}", shown(&a["folder"]))
            },
        },
        Tool {
            name: "export_aaf",
            kind: Kind::Files,
            about: "Writes an AAF turnover for a sound editor (Pro Tools). The answer is its report.",
            schema: object(
                &[
                    ("path", path("The new .aaf file.")),
                    (
                        "copy_sound",
                        flag(
                            "Write the sound as mono WAVs with handles into a new folder of its own beside it; else it points at the original files.",
                        ),
                    ),
                    ("handles", number(0.0, 60.0, "Seconds of handles (2 if not given), with copy_sound.")),
                    ("fades", choice(&["dissolves", "gain"], "Fades as dissolves (usual) or in the clip gain.")),
                    ("sample_rate", whole(48_000, 96_000, "48000 (usual) or 96000.")),
                    ("range", range()),
                    ("this_sequence", nest()),
                ],
                &["path"],
            ),
            run: export_aaf,
            says: |_, a| format!("Write an AAF turnover to {}", shown(&a["path"])),
        },
        Tool {
            name: "save_to_premiere",
            kind: Kind::Files,
            about: "Saves the edit back into the Premiere project it was opened from (get_project: openedFrom). It changes that file; a copy of it as it was is kept beside it.",
            schema: object(&[], &[]),
            run: |app, _| {
                app.run(Command::SavePremiereNow)?;
                Ok(Asked::work(app))
            },
            // ([`super::says`] says which.)
            says: |_, _| {
                "Change the Premiere project this was opened from: save this edit into it (a copy as it was is kept)"
                    .into()
            },
        },
        Tool {
            name: "save_to_resolve",
            kind: Kind::Files,
            about: "Saves the edit as a new project in a DaVinci Resolve library on this computer; nothing that is in the library is changed. It is checked first, and the answer says what stands in the way.",
            schema: object(
                &[
                    ("library", path("The folder that holds \"Resolve Projects\".")),
                    ("name", text("The new project's name.")),
                    ("user", text("The Resolve user, where there are several.")),
                    (
                        "template",
                        path(
                            "The Project.db of a project to start from; needed unless this one was opened from Resolve.",
                        ),
                    ),
                    ("path_map", text("Lines of \"from => to\": folders here as the Resolve computer sees them.")),
                    (
                        "allow_unverified_media",
                        flag("Only when the user said so: also with media that could not be checked."),
                    ),
                    (
                        "allow_unproven",
                        flag("Only when the user said so: also with changes not yet proven against Resolve."),
                    ),
                ],
                &["library", "name"],
            ),
            run: save_to_resolve,
            says: |_, a| {
                let name = short(a["name"].as_str().unwrap_or("?"));
                let mut said =
                    format!("Save as the new Resolve project “{name}” in the library {}", shown(&a["library"]));
                for (k, what) in [
                    ("user", "of the user"),
                    ("template", "beginning from the project"),
                    ("path_map", "with the folders renamed"),
                ] {
                    if a[k].as_str().is_some_and(|t| !t.trim().is_empty()) {
                        said += &format!(", {what} {}", shown(&a[k]));
                    }
                }
                for (k, what) in [
                    ("allow_unverified_media", "media that could not be checked"),
                    ("allow_unproven", "changes that are not yet proven against Resolve"),
                ] {
                    if a[k] == true {
                        said += &format!("; allowed: {what}");
                    }
                }
                said
            },
        },
    ]
}

/// The tool that opens a project. Without a window (`alone`) nobody can be asked about unsaved
/// work: there the caller says that it may go.
pub(crate) fn open_project(alone: bool) -> Tool {
    let mut fields = vec![
        (
            "path",
            text(
                "The file, its whole path: a Splice project, a Premiere project (.prproj), a Resolve .drp or a library's Project.db, or a timeline (FCPXML, XML, EDL, OTIO). None: a new, empty project.",
            ),
        ),
        (
            "sequence",
            text("Which sequence or timeline, by its name, if the file holds several. The answer lists them."),
        ),
        ("autosave", whole(0, 1000, "Instead of a path: this one of get_project's autosaves.")),
        ("name", text("A new project's name.")),
        ("width", whole(16, 16384, "A new project's width; as the open one's if not given.")),
        ("height", whole(16, 16384, "Its height.")),
        ("fps", number(1.0, 240.0, "Its frame rate, like 23.976 or 25.")),
    ];
    if alone {
        fields.push(("discard_changes", flag("Give up what was changed in the open project since it was saved.")));
    }
    Tool {
        name: "open_project",
        kind: Kind::Files,
        about: "Opens a project in place of the open one, or begins a new one. Save the open one first (save_project): unsaved work is asked about. Afterwards every id from before is gone.",
        schema: object(&fields, &[]),
        run: open,
        says: |_, a| {
            let gone = if a["discard_changes"] == true { ", without saving the open one" } else { "" };
            match a["path"].as_str() {
                Some(_) => format!("Open {}{gone}", shown(&a["path"])),
                None if a["autosave"].is_number() => format!("Open the autosave{gone}"),
                None => {
                    format!("Begin the new project “{}”{gone}", short(a["name"].as_str().unwrap_or("Untitled")))
                }
            }
        },
    }
}

fn open(app: &mut SpliceApp, a: &Value) -> Result<Did, String> {
    app.voice_lets_go()?;
    if app.interchange.is_some() {
        return Err("Another project is being read or written just now. Try again when that is done.".into());
    }
    app.agent.opened = None;
    let outside = app.agent.outside.acts();
    if app.doc.dirty() && outside && a["discard_changes"] != true {
        return Err(UNSAVED.into());
    }
    let mut asked = Asked {
        leaves: Some(app.generation),
        discard: a["discard_changes"] == true,
        sequence: a["sequence"].as_str().map(str::to_string),
        ..Default::default()
    };
    let then = if a["path"].is_string() {
        let path = path_of(&a["path"])?;
        if !path.is_file() {
            return Err(format!("There is no file {}.", path.display()));
        }
        splice_media::redact::remember(&path);
        if OpenAs::for_path(&path) == OpenAs::Foreign {
            // (What is in it comes first: the open project stays until one of them is chosen.)
            app.inspect_foreign(path);
            app.its_job();
            return Ok(Did::Converting(Box::new(asked)));
        }
        Then::Open(path)
    } else if let Some(i) = a["autosave"].as_u64() {
        if app.recoveries.is_empty() {
            app.find_recoveries();
        }
        Then::Recover(usize::try_from(i).map_err(|e| e.to_string())?)
    } else {
        let p = app.doc.project();
        let side = |k: &str, own: u32| a[k].as_u64().map_or(own, |n| n as u32);
        Then::New {
            name: a["name"].as_str().map(str::trim).filter(|n| !n.is_empty()).unwrap_or("Untitled").into(),
            width: side("width", p.width),
            height: side("height", p.height),
            rate: match a["fps"].as_f64() {
                None => p.frame_rate,
                Some(f) => rate_of(f).ok_or("There is no such frame rate.")?,
            },
        }
    };
    if app.dialog.is_some() {
        asked.next = Some(then);
    } else {
        app.leave_as_asked(then, &mut asked)?;
    }
    Ok(Did::Converting(Box::new(asked)))
}

/// The frame rate somebody means by `fps`: 23.976 is 24000/1001.
pub(super) fn rate_of(fps: f64) -> Option<FrameRate> {
    let near = |r: &FrameRate| (r.as_f64() - fps).abs() < 0.006;
    let known = crate::dialogs::RATES.iter().filter_map(|(_, n, d)| FrameRate::new(*n, *d)).find(near);
    // (47.952 is 48000/1001.)
    let ntsc = FrameRate::new(fps.ceil() as u32 * 1000, 1001).filter(near);
    known.or(ntsc).or_else(|| FrameRate::new((fps * 1000.0).round() as u32, 1000))
}

fn export_timeline(app: &mut SpliceApp, a: &Value) -> Result<Did, String> {
    let folder = path_of(&a["folder"])?;
    if !folder.is_dir() {
        return Err(format!("There is no folder {}.", folder.display()));
    }
    let name = match a["name"].as_str() {
        Some(n) => n.to_string(),
        None => app.doc.root_project()?.name.clone(),
    };
    let known = |f: &Value| FORMATS.iter().find(|k| *f == k.0).map(|k| k.1.to_string());
    let s = TimelineExport {
        formats: a["formats"].as_array().into_iter().flatten().filter_map(known).collect(),
        audio_edl: a["sound_edl"] == true,
        in_out: a["range"] == "marks",
        this_sequence: a["this_sequence"] == true,
        ..TimelineExport::new(&name, &folder)
    };
    app.run(Command::ExportTimeline(Box::new(s)))?;
    Ok(Asked::work(app))
}

fn export_aaf(app: &mut SpliceApp, a: &Value) -> Result<Did, String> {
    let path = new_file(&a["path"], &["aaf"])?;
    let this_sequence = a["this_sequence"] == true;
    let p = app.exported_project(this_sequence)?;
    let mut s = AafSettings::new(&p.name, Path::new(""), p.frame_rate);
    (s.path, s.this_sequence, s.consolidate) = (path, this_sequence, a["copy_sound"] == true);
    (s.media_folder, s.only_new) = (sound_folder(&s.path), true);
    let folder = s.path.with_file_name(&s.media_folder);
    if s.consolidate && folder.symlink_metadata().is_ok() {
        return Err(format!(
            "The sound would go into the folder {}, and that is there already: nothing is replaced from here. Take another name or folder.",
            folder.display()
        ));
    }
    if let Some(h) = a["handles"].as_f64().and_then(Time::from_secs_f64) {
        s.handle_frames = p.frame_rate.frame_round(h);
    }
    if a["fades"] == "gain" {
        s.fades = Fades::Gain;
    }
    match a["sample_rate"].as_i64() {
        None => {}
        Some(r @ (48_000 | 96_000)) => s.sample_rate = r,
        Some(_) => return Err("The sample rate is 48000 or 96000.".into()),
    }
    if a["range"] == "marks" {
        s.range = Some(crate::timeline_io::marked_span(&p).ok_or("There is no In or Out mark: set_marks first.")?);
    }
    app.run(Command::Turnover(Box::new(s)))?;
    Ok(Asked::work(app))
}

fn save_to_resolve(app: &mut SpliceApp, a: &Value) -> Result<Did, String> {
    let said = |k: &str| a[k].as_str().unwrap_or_default().trim().to_string();
    path_of(&a["library"])?;
    if a["template"].is_string() {
        path_of(&a["template"])?;
    }
    let s = ResolveSave {
        library: said("library"),
        name: said("name"),
        user: said("user"),
        template: said("template"),
        path_map: said("path_map"),
        allow_unverified: a["allow_unverified_media"] == true,
        allow_unproven: a["allow_unproven"] == true,
        ..Default::default()
    };
    app.start_resolve_save(&s, false)?;
    app.its_job();
    Ok(Did::Converting(Box::new(Asked { resolve: Some((Box::new(s), app.generation)), ..Default::default() })))
}

/// Which of a project's sequences is meant, or what the model is told of them.
fn chosen(found: &Inspected, wanted: Option<&str>) -> Result<i64, String> {
    let same = |s: &&String, w: &str| s.trim().eq_ignore_ascii_case(w.trim());
    let list = || {
        let names: Vec<&String> = found.sequences.iter().take(200).collect();
        json!({ "sequences": names, "willNotCarryOver": found.warnings }).to_string()
    };
    match (wanted, found.sequences.as_slice()) {
        (_, []) => Err("There is no sequence in that project.".into()),
        (None, [_]) => Ok(0),
        (None, _) => {
            Err(format!("It holds several: call open_project again with the sequence the user wants. {}", list()))
        }
        (Some(w), all) => match all.iter().position(|s| same(&s, w)) {
            Some(i) => Ok(i as i64),
            None => Err(format!("There is no sequence “{w}” in it. {}", list())),
        },
    }
}

impl SpliceApp {
    /// Leaves the open project for another: at once where nothing is lost, else through the
    /// program's own question. (Another program that was refused, or said that the work may go,
    /// is not asked here.)
    fn leave_as_asked(&mut self, then: Then, asked: &mut Asked) -> Result<(), String> {
        // (What has not reached somebody else's project is unsaved work from here on.)
        self.work_stays_behind(&then);
        if self.doc.dirty() && !self.agent.outside.acts() {
            asked.told = "The user was asked about unsaved work.".into();
            asked.question = Some(then.clone());
            self.agent.refused = None;
            self.leave_for(then);
            return Ok(());
        }
        // (Changed by the user while the other file was read.)
        if self.doc.dirty() && !asked.discard {
            return Err(UNSAVED.into());
        }
        if asked.discard {
            // (That was said of all of it, also of what others have done until now.)
            self.together_waits(&then);
            self.together_settled();
        }
        if !self.together_lets_go(&then) && !asked.discard {
            return Err(UNSAVED.into());
        }
        let was = self.generation;
        let ran = self.run(then.command().ok_or("That cannot be opened.")?);
        self.it_opened(was);
        ran?;
        self.its_job();
        Ok(())
    }

    /// Notes that a tool put another project in place of that one, if it did.
    fn it_opened(&mut self, was: u64) {
        if self.generation != was {
            self.agent.opened = Some(self.generation);
        }
    }

    /// The job that was just begun is a tool's: what comes of it is the answer to the call.
    fn its_job(&mut self) {
        self.interchange.iter_mut().for_each(|j| j.for_tool = true);
    }

    /// Runs a command that waited, which may be what the user was asked about for a tool.
    pub(crate) fn run_waiting(&mut self, c: Command) -> Result<(), String> {
        let its = self.interchange.is_none() && self.agent.asked_to_leave().is_some_and(|t| t.is(&c));
        let was = self.generation;
        let ran = self.run(c);
        if its {
            self.it_opened(was);
            self.its_job();
            self.agent.refused = ran.as_ref().err().cloned();
        }
        ran
    }

    /// The save before `then` failed, so the project stays.
    pub(crate) fn save_kept_it(&mut self, then: &Then, why: &str) {
        self.agent.called_off = None;
        if self.agent.asked_to_leave() == Some(then) {
            self.agent.refused = Some(format!("The open project could not be saved, so it stays open. {why}"));
        }
    }

    /// Whether something is still to come of it: a question of the program's that waits for the
    /// user, a project being written, a file being read.
    fn still_converting(&self) -> bool {
        self.interchange.as_ref().is_some_and(|j| j.for_tool)
            || !self.pending.is_empty()
            || self.writer.pending > 0
            || self.changed_file.is_some()
            || self.dialog.as_ref().is_some_and(|d| !d.only_tells())
    }

    /// Ends what a tool began and nobody waits for any more: another project does not take the
    /// open one's place, and a file is written only where that had begun. In that case (`true`) it
    /// goes on, and what comes of it is taken in later ([`SpliceApp::finished`]).
    pub(crate) fn stop_converting(&mut self, asked: &Asked) -> bool {
        if let Some(then) = &asked.question {
            self.pending.retain(|c| !then.is(c));
            match &self.dialog {
                Some(Dialog::Unsaved(t)) if t == then => self.dialog = None,
                Some(Dialog::File(b)) if b.then.as_ref() == Some(then) => self.dialog = None,
                Some(Dialog::Changed(c)) if c.then.as_ref() == Some(then) => self.dialog = None,
                // (The project is still saved.)
                Some(Dialog::Saving(_)) => self.agent.called_off = Some(then.clone()),
                _ => {}
            }
        }
        match self.interchange.as_ref().filter(|j| j.for_tool) {
            None => false,
            Some(j) if !j.stop() => true,
            Some(_) => {
                self.interchange = None;
                self.no_longer_opening();
                false
            }
        }
    }

    /// What came of work that nobody waits for any more, once it is done: the document hears of
    /// it as of any other.
    pub(super) fn finished(&mut self) -> Option<Result<String, String>> {
        let outcome = self.interchange.as_ref().filter(|j| j.for_tool)?.take()?;
        self.interchange = None;
        let saved = match outcome {
            Outcome::ResolveSaved(Err(e), ..) => return Some(Err(format!("Not saved to Resolve. {e}"))),
            Outcome::Turnover(Err(e)) => return Some(Err(format!("The turnover was not written. {e}"))),
            Outcome::ResolveSaved(..) => "The new Resolve project was saved.",
            _ => "",
        };
        Some(match self.interchange_done(outcome) {
            Ok(_) if saved.is_empty() => Ok(self.status_now()),
            Ok(_) => Ok(saved.into()),
            Err((title, why)) => Err(format!("{title}: {why}")),
        })
    }

    fn status_now(&self) -> String {
        self.status.as_ref().map(|s| s.text.clone()).unwrap_or_default()
    }

    /// What came of it, or itself while it is not done. (Nothing is read from a dialog, nor is
    /// one closed: those that are open are the user's.)
    pub(crate) fn converted(&mut self, mut asked: Box<Asked>) -> Result<Result<Seen, String>, Box<Asked>> {
        let left = asked.leaves.is_some_and(|was| was != self.generation);
        if let Some(outcome) = self.interchange.as_ref().filter(|j| j.for_tool).and_then(|j| j.take()) {
            self.interchange = None;
            if left {
                self.no_longer_opening();
                return Ok(Err(OTHER.into()));
            }
            let outcome = match outcome {
                Outcome::Inspected(Ok(found)) => match chosen(&found, asked.sequence.as_deref()) {
                    Ok(i) => {
                        asked.next = Some(Then::OpenForeign(found.path, i));
                        return Err(asked);
                    }
                    Err(e) => return Ok(Err(cut(e))),
                },
                Outcome::ResolveSaved(r, done, request) => return self.resolve_told(asked, r, done, request),
                Outcome::Turnover(Err(e)) => return Ok(Err(format!("The turnover was not written. {e}"))),
                other => other,
            };
            let was = self.generation;
            let done = self.interchange_done(outcome);
            self.it_opened(was);
            let told = match done {
                Err((title, why)) => return Ok(Err(format!("{title}: {why}"))),
                // (Files of that name are there: here that is an answer, no question.)
                Ok(Some(Dialog::TimelineExport(_, Some(why)))) => {
                    let other = " Take another name or folder: nothing is replaced from here.";
                    return Ok(Err(why.replace(" Replace them?", other)));
                }
                Ok(Some(Dialog::Notes(title, lines))) => format!("{title}: {}", lines.join("\n")),
                Ok(Some(Dialog::TurnoverDone(text))) => text,
                Ok(_) => String::new(),
            };
            return Ok(Ok(self.told_of(&asked, told)));
        }
        if left && self.agent.opened != Some(self.generation) {
            return Ok(Err(OTHER.into()));
        }
        if let Some(then) = &asked.next {
            // (A dialog of the user's is not put aside for the question or the notice.)
            if self.dialog.is_some() || self.interchange.is_some() || self.leaving() {
                return Err(asked);
            }
            let then = then.clone();
            asked.next = None;
            return match self.leave_as_asked(then, &mut asked) {
                Err(e) => Ok(Err(e)),
                Ok(()) => Err(asked),
            };
        }
        if left && self.interchange.as_ref().is_none_or(|j| !j.for_tool) {
            return Ok(Ok(self.told_of(&asked, String::new())));
        }
        if self.still_converting() {
            return Err(asked);
        }
        let why = self.agent.refused.take();
        Ok(Err(why.unwrap_or_else(|| "The user kept the project that was open: nothing else was opened.".into())))
    }

    /// What the caller is told once it is done; `told`: what a dialog would say.
    fn told_of(&self, asked: &Asked, told: String) -> Seen {
        let said = if asked.leaves.is_some() {
            let p = self.doc.project();
            let kept = if self.doc.path.is_some() {
                ""
            } else {
                " It has no Splice file yet: save_project with a path keeps it."
            };
            format!(
                "“{}” is open: {} clips, {} media items. Every id from before is gone: read what is there.{kept}",
                p.name,
                p.clips.len(),
                p.media.len()
            )
        } else {
            self.status_now()
        };
        let all = [said, asked.told.clone(), told];
        let text = all.into_iter().filter(|t| !t.is_empty()).collect::<Vec<_>>().join("\n");
        Seen { text: cut(without_folders(&text)), picture: None }
    }

    /// A save to Resolve that was checked is made if that was well.
    fn resolve_told(
        &mut self,
        mut asked: Box<Asked>,
        r: Result<Value, String>,
        done: bool,
        request: Value,
    ) -> Result<Result<Seen, String>, Box<Asked>> {
        let said = match r {
            Err(e) => return Ok(Err(format!("Not saved to Resolve: {e}"))),
            Ok(v) => v,
        };
        if !done
            && said["ok"] == true
            && let Some((mut s, of)) = asked.resolve.take()
        {
            if of != self.generation {
                let e = "The user opened another project before this was saved to Resolve, so it was not saved.";
                return Ok(Err(e.into()));
            }
            s.checked = Some((request, Ok(said)));
            return match self.start_resolve_save(&s, true) {
                Ok(()) => {
                    self.its_job();
                    Err(asked)
                }
                Err(e) => Ok(Err(e)),
            };
        }
        let report = cut(without_folders(&said.to_string()));
        if said["ok"] != true {
            return Ok(Err(format!("Not saved to Resolve; the check says: {report}")));
        }
        Ok(Ok(Seen { text: format!("Saved as a new Resolve project. {report}"), picture: None }))
    }
}
