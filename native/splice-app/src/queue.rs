//! The render queue: every export, one at a time, while editing goes on.
//!
//! * A job keeps the project as it was when it was added (with the marks, the selection and the
//!   folder its relative paths are against): later edits, or another project opened, change
//!   nothing in it. The Export button's export is a job too, started at once.
//! * One job runs at a time ([`SpliceApp::take_export`], each frame); the others wait in order.
//! * The write rule ([`crate::guard`]) is applied when a job is added and again when it starts,
//!   with the files its own project reads, the open project's and the waiting jobs'. Leave to
//!   replace a file is for that file ([`Leave`]): another at the destination, or one that
//!   appeared there meanwhile, stops the job, which then offers to replace it; one
//!   that appears while the job runs is left alone, as is one the open project has come to read,
//!   and the finished export goes beside it. Two jobs never write one file.
//! * A job that draws clips whose noise is still to be measured waits for them, and says so
//!   ([`SpliceApp::noise_awaited`]); its copy of the project is told what was found.
//! * What it would hear as it was recorded, because its separated sound is not worked out, is said before a
//!   job is started again, of its own project ([`SpliceApp::names_not_ready`]).
//! * What a magic mask was to hide and has lost is asked about before a file is begun, also of a job that is
//!   started again: its row has the answer then ([`Job::asks`]).
//! * A job that has rendered nothing new for [`STALL`] says so (it may still be working).
//! * What is not finished is kept over a crash, the system ending the session, and Quit unless the
//!   user drops it there ([`crate::kept_queue`]): it is listed at the next start, and starts when
//!   the user says so. One that failed is not finished either, whatever stopped it: it stays, with
//!   the reason, until it is made or the user takes it off.

use std::cell::OnceCell;
use std::path::{Path, PathBuf};
use std::time::Duration;

use egui::{RichText, Ui};
use splice_audio::parts::Heard;
use splice_engine::subject::LIKE_THIS;
use splice_model::edit::session;
use splice_model::schema::{Clip, Project};
use splice_model::{ClipId, ValidProject};

use crate::app::{SpliceApp, Tab};
use crate::commands::Command;
use crate::dialogs::Dialog;
use crate::export::{CaptionTarget, ExportSettings};
use crate::guard::{Guard, Leave, Reads, same_file};
use crate::separate::Do;
use crate::theme;

/// The most jobs listed (each keeps its project).
pub const MAX_JOBS: usize = 100;

/// How long without a new frame before a job says so.
pub const STALL: Duration = Duration::from_secs(60);

/// How long the question before quitting is shown before it can be answered with "Quit".
const QUIT_PAUSE: f64 = 0.6;

/// Where a job is.
#[derive(Clone, Debug, PartialEq)]
pub enum State {
    /// Left over from an earlier run: it starts when the user says so.
    Kept,
    Waiting,
    Running,
    /// The report and the warnings.
    Done(String, Vec<String>),
    /// Why, and the existing files it would replace when that is what stopped it.
    Failed(String, Vec<Leave>),
    Cancelled,
}

/// One export.
pub struct Job {
    pub id: u64,
    pub settings: ExportSettings,
    pub state: State,
    project: ValidProject,
    base: Option<PathBuf>,
    selection: Vec<ClipId>,
    /// The files its project reads.
    guard: Guard,
    /// Why it was not made when it was last tried, before it was put in line again or kept.
    earlier: Option<String>,
    heard: OnceCell<Vec<Heard>>,
}

impl Job {
    /// The files it writes.
    fn writes(&self) -> impl Iterator<Item = &Path> {
        std::iter::once(self.settings.path.as_path())
            .chain(self.settings.caption_targets.iter().map(|t| t.path.as_path()))
    }

    /// The project it exports.
    pub(crate) fn project(&self) -> &ValidProject {
        &self.project
    }

    /// The user said of the clips `yes` that they are right as they stand ([`crate::upright::agreed`]).
    pub(crate) fn right_upright(&mut self, yes: &dyn Fn(&Project, &Clip) -> bool) {
        self.project = crate::upright::agreed(&self.project, yes);
    }

    /// The folder its project's relative names are against.
    pub(crate) fn base(&self) -> Option<&Path> {
        self.base.as_deref()
    }

    /// The sequence it draws, and the frames of it.
    pub(crate) fn drawn(&self) -> Option<(ValidProject, (i64, i64))> {
        crate::export::drawn(&self.project, &self.selection, &self.settings)
    }

    /// What it hears of clips whose sound is taken apart. (Of one that cannot be mixed nothing: the export
    /// says why.)
    pub(crate) fn heard(&self) -> &[Heard] {
        self.heard.get_or_init(|| {
            let range = crate::export::span_range(&self.project, self.settings.span, &self.selection);
            let range = range.ok().filter(|_| self.settings.delivery().is_some());
            range.and_then(|r| splice_audio::parts::heard(&self.project, r).ok()).unwrap_or_default()
        })
    }

    /// Whether nothing holds it up but a question ([`LIKE_THIS`]), when it was last tried.
    fn asks(&self) -> bool {
        (self.failed() || self.state == State::Kept) && self.why().is_some_and(|w| w.ends_with(LIKE_THIS))
    }

    /// Whether it can be put in line (again).
    fn startable(&self) -> bool {
        self.failed() || matches!(self.state, State::Kept | State::Cancelled)
    }

    /// Gives the clips that `of` picks out what was measured ([`splice_model::edit::session::told_noise`]).
    pub(crate) fn told_noise(
        &mut self,
        of: &dyn Fn(Option<&Path>, &Project, &Clip) -> bool,
        noise: &splice_model::denoise::Noise,
    ) -> bool {
        let base = self.base.clone();
        let next = session::told_noise(&self.project, &|p, c| of(base.as_deref(), p, c), noise);
        next.map(|p| self.project = p).is_some()
    }

    fn unfinished(&self) -> bool {
        matches!(self.state, State::Waiting | State::Running)
    }

    fn failed(&self) -> bool {
        matches!(self.state, State::Failed(..))
    }

    /// Whether it was to make `path`, was tried and is not made.
    fn wanted_in_vain(&self, path: &Path) -> bool {
        (self.failed() || self.state == State::Kept && self.earlier.is_some()) && same_file(&self.settings.path, path)
    }

    /// Whether the next run is to have it when this one ends now: until it is made, or the user
    /// cancels it or takes it off.
    pub(crate) fn remains(&self) -> bool {
        self.unfinished() || self.failed() || self.state == State::Kept
    }

    /// Why it was not made when it was last tried.
    pub(crate) fn why(&self) -> Option<&str> {
        match &self.state {
            State::Failed(why, _) => Some(why),
            _ => self.earlier.as_deref(),
        }
    }

    /// What is kept of it beside its project.
    pub(crate) fn to_keep(&self) -> (ExportSettings, Option<PathBuf>, Vec<ClipId>) {
        (self.settings.clone(), self.base.clone(), self.selection.clone())
    }

    /// One that was kept, and why it was not made last time when it was tried.
    pub(crate) fn kept(
        id: u64,
        (settings, base, selection): (ExportSettings, Option<PathBuf>, Vec<ClipId>),
        project: ValidProject,
        earlier: Option<String>,
    ) -> Job {
        // (What it reads is looked up when it starts.)
        let (state, guard) = (State::Kept, Guard::default());
        Job { id, settings, state, project, base, selection, guard, earlier, heard: OnceCell::new() }
    }
}

/// The exports of this session.
pub struct Queue {
    pub jobs: Vec<Job>,
    last_id: u64,
    /// [`STALL`] (tests wait less).
    pub stall: Duration,
    /// What the open project read when the running job was last told.
    seen: Option<Reads>,
    /// The question before quitting: when it appeared or was last pressed too soon, and whether
    /// it can be answered yet.
    quit_shown: Option<f64>,
    quit_ready: bool,
    pub(crate) kept: crate::kept_queue::Kept,
}

impl Default for Queue {
    fn default() -> Queue {
        Queue {
            jobs: Vec::new(),
            last_id: 0,
            stall: STALL,
            seen: None,
            quit_shown: None,
            quit_ready: false,
            kept: Default::default(),
        }
    }
}

impl Queue {
    /// Exports running or waiting.
    pub fn unfinished(&self) -> usize {
        self.jobs.iter().filter(|j| j.unfinished()).count()
    }

    pub fn waiting(&self) -> usize {
        self.jobs.iter().filter(|j| j.state == State::Waiting).count()
    }

    /// How many are left over from an earlier run.
    pub fn from_before(&self) -> usize {
        self.jobs.iter().filter(|j| j.state == State::Kept).count()
    }

    pub(crate) fn next_id(&mut self) -> u64 {
        self.last_id += 1;
        self.last_id
    }

    /// Drops the unfinished jobs (quitting): the next run does not list them.
    pub fn drop_unfinished(&mut self) {
        self.jobs.retain(|j| !j.unfinished());
    }
}

/// Why an export may not start, and the existing files it would replace when that is all.
struct Refusal {
    reason: String,
    exists: Vec<Leave>,
}

impl From<String> for Refusal {
    fn from(reason: String) -> Refusal {
        Refusal { reason, exists: Vec::new() }
    }
}

/// The files `settings` writes, checked by the write rule: each existing one is replaced only
/// if that was confirmed.
fn destinations(
    guard: &Guard,
    project: &ValidProject,
    selection: &[ClipId],
    s: &ExportSettings,
) -> Result<(PathBuf, Vec<CaptionTarget>), Refusal> {
    if let Some(dir) = s.path.parent().filter(|d| !d.as_os_str().is_empty() && !d.exists()) {
        return Err(format!(
            "The folder {} is not there. If it is on another drive, connect that first.",
            dir.display()
        )
        .into());
    }
    // (An image sequence gets a folder of its own, and replaces nothing.)
    let pictures = crate::export::pictures(&s.preset).is_some();
    let agreed = |p: &Path| pictures || s.replace.as_ref().is_some_and(|l| l.covers(p));
    let path = guard.confirmed(&s.path, agreed).map_err(|reason| {
        let exists = match guard.check(&s.path, None) {
            Ok(crate::guard::Dest::Replaces(p)) => vec![Leave::of(&p)],
            _ => Vec::new(),
        };
        Refusal { reason, exists }
    })?;
    // The caption files beside it get the same rule: an existing one is replaced only once
    // confirmed, and one the user keeps is not written.
    let resolved = ExportSettings { path: path.clone(), ..s.clone() };
    let (targets, asked) = crate::export::caption_plan(guard, project, selection, &resolved)?;
    if !asked.is_empty() {
        let names: Vec<String> = asked.iter().map(|l| l.path.display().to_string()).collect();
        let reason = format!("{} already exists. Replace the caption files?", names.join(" and "));
        return Err(Refusal { reason, exists: asked });
    }
    Ok((path, targets))
}

impl SpliceApp {
    /// A job for the open sequence as it is now, checked; not yet in the queue.
    fn new_job(&mut self, mut settings: ExportSettings) -> Result<Job, String> {
        if self.queue.jobs.len() >= MAX_JOBS {
            return Err("The render queue is full: remove some exports from it first.".into());
        }
        if crate::encoders::known_missing(&settings.preset, self.prefs.ffmpeg.as_deref()) {
            return Err("No encoder here can write this format: the Encoder line says how to get one.".into());
        }
        let project = self.doc.project().clone();
        let selection: Vec<_> = self.selection.iter().cloned().collect();
        let guard = self.guard();
        let (path, targets) = destinations(&guard, &project, &selection, &settings).map_err(|r| r.reason)?;
        settings.path = path;
        settings.caption_targets = targets;
        crate::export::check(&project, &selection, &settings)?;
        self.export_maps_ready(&settings)?;
        splice_media::redact::remember(&settings.path);
        // (What stands upright now is agreed to if it was asked about. The rest the export asks about itself.)
        let project = match settings.lost {
            true => crate::upright::agreed(&project, &self.told_upright(&project, self.doc.base_dir())),
            false => project,
        };
        let job = Job {
            id: self.queue.next_id(),
            settings,
            state: State::Waiting,
            project,
            base: self.doc.base_dir().map(Path::to_path_buf),
            selection,
            guard,
            earlier: None,
            heard: OnceCell::new(),
        };
        for other in self.queue.jobs.iter().filter(|j| j.unfinished()) {
            if let Some(p) = job.writes().find(|p| other.writes().any(|o| same_file(p, o))) {
                return Err(format!(
                    "An export in the queue already writes {}: choose another file name.",
                    p.display()
                ));
            }
        }
        // Kept for the next export: the folder, and the format or preset.
        if let Some(dir) = job.settings.path.parent() {
            self.prefs.last_folders.insert(crate::dialogs::Purpose::ExportFile.key().into(), dir.to_path_buf());
        }
        self.prefs.last_export = crate::recipe::Last::of(&job.settings, &job.project);
        self.save_prefs();
        Ok(job)
    }

    /// Starts an export at once and shows its progress (the dialog's Export button, and tests).
    /// With clips whose noise is still to be measured, that comes first.
    pub fn start_export(&mut self, settings: ExportSettings) -> Result<(), String> {
        self.look_for_noise();
        if self.export.is_some() || self.next_export().is_some_and(|i| self.noise_before(i) > 0) {
            return Err("An export is already running: add this one to the queue.".into());
        }
        let job = self.new_job(settings)?;
        self.queue.jobs.push(job);
        let i = self.queue.jobs.len() - 1;
        self.look_for_noise();
        if self.noise_before(i) == 0
            && let Err(r) = self.launch(i)
        {
            self.queue.jobs.remove(i);
            return Err(r.reason);
        }
        self.dialog = Some(Dialog::ExportRunning);
        Ok(())
    }

    /// The next job in line.
    pub(crate) fn next_export(&self) -> Option<usize> {
        self.queue.jobs.iter().position(|j| j.state == State::Waiting)
    }

    /// How many clips are measured before job `i` starts.
    pub(crate) fn noise_before(&self, i: usize) -> usize {
        self.noise_awaited(self.queue.jobs[i].id)
    }

    /// Adds an export to the queue; it starts when those before it are done.
    pub fn queue_export(&mut self, settings: ExportSettings) -> Result<(), String> {
        let job = self.new_job(settings)?;
        self.notify(format!("Added to the render queue: {}", job.settings.makes().display()));
        self.queue.jobs.push(job);
        self.show_tab(Tab::Queue);
        Ok(())
    }

    /// Starts job `i`, checking its files once more (it may have waited for hours).
    fn launch(&mut self, i: usize) -> Result<(), Refusal> {
        let gpu = self
            .gpu
            .as_ref()
            .map(|g| g.gpu.clone())
            .ok_or_else(|| "Exporting needs a GPU (none was found).".to_string())?;
        // Nothing the open project, this job or a waiting one reads is written over.
        let reads = self.reads();
        let mut guard = reads.guard(None);
        for j in self.queue.jobs.iter().filter(|j| j.state == State::Waiting) {
            guard.add(&j.guard);
        }
        let worked_out = (Some(self.shared_stabilizer()), Some(self.shared_maps()));
        let (ffmpeg, parts) = (self.prefs.ffmpeg.clone(), self.proxies.view().parts.clone());
        let job = &mut self.queue.jobs[i];
        let (path, targets) = destinations(&guard, &job.project, &job.selection, &job.settings)?;
        job.settings.path = path;
        job.settings.caption_targets = targets;
        let running = crate::export::start(
            gpu,
            &job.project,
            (job.base.clone(), worked_out, ffmpeg, parts),
            &job.selection,
            job.settings.clone(),
        )?;
        job.state = State::Running;
        let shown = job.settings.makes().display().to_string();
        self.notify(format!("Exporting {shown}…"));
        running.reads_now(reads.clone());
        self.queue.seen = Some(reads);
        self.export = Some(running);
        Ok(())
    }

    /// While a job that replaces a file runs: what the open project reads may have changed (that
    /// very file imported, another project opened), and then the file stays. The job looks the
    /// files up itself: this runs on the interface thread, after every edit.
    fn protect_replaced(&mut self) {
        let Some(running) = self.export.as_ref().filter(|j| j.settings.replace.is_some()) else { return };
        let reads = self.reads();
        if !self.queue.seen.as_ref().is_some_and(|s| reads.same(s)) {
            running.reads_now(reads.clone());
            self.queue.seen = Some(reads);
        }
    }

    /// Takes in a finished export and starts the next one waiting.
    pub fn take_export(&mut self) {
        self.take_kept_exports();
        self.protect_replaced();
        if let Some((cancelled, result)) = self.export.as_ref().and_then(|j| Some((j.cancelled(), j.result()?))) {
            self.export = None;
            let mut written = None;
            let (state, done) = match result {
                Ok(o) => {
                    splice_media::redact::remember(&o.path);
                    written = Some(o.path.clone());
                    let path = o.path.display();
                    if o.unwritten.is_empty() {
                        self.notify(format!("Exported {path}"));
                    } else {
                        // First what is wrong: a long path is cut short here.
                        let why = o.unwritten.join(" ");
                        let which = if o.captions == 0 { "without its captions" } else { "but not all its captions" };
                        self.notify_failure(format!("Exported, {which}: {path}. {why}"));
                    }
                    let summary = o.summary();
                    (State::Done(summary.clone(), o.warnings.clone()), Dialog::ExportDone(summary, o.warnings, true))
                }
                Err(e) => {
                    self.notify_failure(format!("Export: {e}"));
                    let state = if cancelled { State::Cancelled } else { State::Failed(e.clone(), Vec::new()) };
                    let asks = self.queue.jobs.iter().find(|j| j.state == State::Running && e.ends_with(LIKE_THIS));
                    let done = match asks {
                        Some(job) => Dialog::ExportAsks(job.id, e),
                        None => Dialog::ExportDone(e, Vec::new(), false),
                    };
                    (state, done)
                }
            };
            if let Some(path) = &written {
                // One that failed to make this very file, now or last time, has nothing left to do.
                self.queue.jobs.retain(|j| !j.wanted_in_vain(path));
            }
            if let Some(job) = self.queue.jobs.iter_mut().find(|j| j.state == State::Running) {
                job.state = state;
                if let Some(path) = written {
                    job.settings.path = path;
                }
            }
            // Its own progress was being watched: the end is shown there. Otherwise the queue
            // panel and the status bar say so, and nothing covers the work.
            if matches!(self.dialog, Some(Dialog::ExportRunning)) {
                self.dialog = Some(done);
            }
        }
        self.look_for_noise();
        if self.export.is_none()
            && let Some(i) = self.next_export()
            && self.noise_before(i) == 0
            && let Err(r) = self.launch(i)
        {
            self.notify_failure(format!("Export: {}", r.reason));
            if matches!(self.dialog, Some(Dialog::ExportRunning)) {
                self.dialog = Some(Dialog::ExportDone(r.reason.clone(), Vec::new(), false));
            }
            self.queue.jobs[i].state = State::Failed(r.reason, r.exists);
        }
        self.keep_exports();
    }

    /// Puts a failed, cancelled or kept job back in line, replacing the files that stopped it when
    /// `replace` says so.
    pub(crate) fn retry(&mut self, i: usize, replace: bool) -> Result<(), String> {
        // An encoder installed since is found, and one gone or changed since is noticed.
        crate::encoders::forget_stale();
        let writes: Vec<PathBuf> = self.queue.jobs[i].writes().map(Path::to_path_buf).collect();
        let taken = self.queue.jobs.iter().enumerate().any(|(k, other)| {
            k != i && other.unfinished() && other.writes().any(|o| writes.iter().any(|p| same_file(p, o)))
        });
        if taken {
            return Err("Another export in the queue writes this file.".into());
        }
        let job = &mut self.queue.jobs[i];
        if job.state == State::Kept {
            job.guard = Reads::of(&job.project, job.base.clone()).guard(None);
        }
        if let State::Failed(why, exists) = std::mem::replace(&mut job.state, State::Waiting) {
            job.earlier = Some(why);
            for l in exists.into_iter().filter(|_| replace) {
                if same_file(&l.path, &job.settings.path) {
                    job.settings.replace = Some(l);
                } else {
                    job.settings.caption_replace.push(l);
                }
            }
        }
        Ok(())
    }

    /// Whether quitting now would stop exports: then the question is asked ([`Dialog::QueueQuit`])
    /// and nothing closes yet.
    pub fn queue_holds_quit(&mut self) -> bool {
        if self.queue.unfinished() == 0 {
            return false;
        }
        self.dialog = Some(Dialog::QueueQuit);
        (self.queue.quit_shown, self.queue.quit_ready) = (None, false);
        true
    }

    /// The question asked before quitting stops exports. It appears where the pointer has just
    /// clicked ("Don't save"), so the second press of a double click must not answer it: its Quit
    /// buttons work only from a frame that starts after the question was up for [`QUIT_PAUSE`]
    /// without a press.
    pub fn queue_quit_dialog(&mut self, ctx: &egui::Context, keep: &mut bool) {
        let ready = self.queue.quit_ready;
        let (now, pressed) = ctx.input(|i| (i.time, i.pointer.any_pressed()));
        let shown = *self.queue.quit_shown.get_or_insert(now);
        if !ready {
            if pressed {
                self.queue.quit_shown = Some(now);
            } else {
                self.queue.quit_ready = now - shown >= QUIT_PAUSE;
            }
        }
        egui::Modal::new(egui::Id::unique("queue-quit")).show(ctx, |ui| {
            ui.set_width(480.0);
            let waiting = self.queue.waiting();
            let running = self.queue.unfinished() - waiting;
            let mut parts = Vec::new();
            if running > 0 {
                parts.push("one is running".to_string());
            }
            if waiting > 0 {
                parts.push(if waiting == 1 { "one is waiting".into() } else { format!("{waiting} are waiting") });
            }
            ui.heading(if parts.is_empty() { "Exports finished" } else { "Exports are not finished" });
            ui.label(if parts.is_empty() {
                "Every export finished or stopped meanwhile: the render queue says how each ended.".to_string()
            } else {
                format!(
                    "In the render queue, {}. Quitting stops this. What you keep is in the render queue next time, \
                     and is made from the beginning when you start it there. No half-written file is left behind.",
                    parts.join(" and ")
                )
            });
            ui.horizontal(|ui| {
                if ui.button("Keep working").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    self.discard_on_exit = false;
                    *keep = false;
                }
                let quit = |ui: &mut Ui, text: &str| ui.add_enabled(ready, egui::Button::new(text)).clicked();
                let kept = quit(ui, if parts.is_empty() { "Quit" } else { "Quit and keep them" });
                let dropped = !parts.is_empty() && quit(ui, "Quit and drop them");
                if kept || dropped {
                    *keep = false;
                    // (Others may have worked on while this was asked.)
                    if self.together_lets_go(&crate::dialogs::Then::Quit) {
                        if dropped {
                            self.queue.drop_unfinished();
                        }
                        self.close_now = true;
                    } else {
                        self.leave_for(crate::dialogs::Then::Quit);
                    }
                }
            });
        });
        ctx.request_repaint_after(std::time::Duration::from_millis(200));
    }

    /// Puts every export of an earlier run in line.
    fn start_kept(&mut self) {
        for i in 0..self.queue.jobs.len() {
            if self.queue.jobs[i].state == State::Kept
                && let Err(e) = self.retry(i, false)
            {
                self.notify_error(format!("Export: {e}"));
            }
        }
    }

    /// The user says yes to what the row of export `i` asks, and it is made.
    fn like_this(&mut self, i: usize) {
        // The yes is to what the row says; if that has changed, the row says what it is now.
        match self.agree_row(i).and_then(|()| self.job_maps_ready(i, false)) {
            Ok(()) => {
                if let Err(e) = self.retry(i, false) {
                    self.notify_error(format!("Export: {e}"));
                }
            }
            Err(why) => match &mut self.queue.jobs[i] {
                Job { state: State::Failed(said, _), .. } => *said = why,
                job => job.earlier = Some(why),
            },
        }
    }

    /// Whether export `id` still asks `why`.
    pub(crate) fn is_asking(&self, id: u64, why: &str) -> bool {
        self.queue.jobs.iter().any(|j| j.id == id && j.asks() && j.why() == Some(why))
    }

    /// The same yes, given in the window that says how an export ended: it goes on in the queue.
    pub(crate) fn like_this_from_window(&mut self, id: u64) {
        if let Some(i) = self.queue.jobs.iter().position(|j| j.id == id) {
            self.like_this(i);
            self.show_tab(Tab::Queue);
        }
    }

    /// The render queue's panel.
    pub fn queue_ui(&mut self, ui: &mut Ui) {
        enum Act {
            Cancel,
            /// One that waits.
            Stop,
            Remove,
            Retry(bool),
            /// Once more, and what was to be hidden and was lost is seen.
            LikeThis,
            Reveal,
            Separate,
        }
        let mut act = None;
        // What one that is started now would hear as it was recorded, of its own project.
        let of = |j: &Job| if j.startable() { (j.heard().to_vec(), j.base.clone()) } else { Default::default() };
        let heard: Vec<_> = self.queue.jobs.iter().map(of).collect();
        let not_ready: Vec<_> =
            heard.iter().map(|(h, base)| self.names_not_ready(h, base.as_deref(), ui.ctx())).collect();
        ui.horizontal(|ui| {
            if ui.button("Add an export…").clicked() {
                self.open_export_dialog();
            }
            let finished = self.queue.jobs.iter().any(|j| !j.remains());
            if ui.add_enabled(finished, egui::Button::new("Clear finished")).clicked() {
                self.queue.jobs.retain(Job::remains);
            }
            if self.queue.jobs.iter().any(Job::failed) && ui.button("Remove failed").clicked() {
                self.queue.jobs.retain(|j| !j.failed());
            }
        });
        let before = self.queue.from_before();
        if before > 0 {
            ui.horizontal_wrapped(|ui| {
                let what = if before == 1 { "1 export is".into() } else { format!("{before} exports are") };
                ui.label(format!("{what} left from last time."));
                let known = self.queue.jobs.iter().zip(&not_ready).all(|(j, n)| n.1 || j.state != State::Kept);
                if before > 1 && ui.add_enabled(known, egui::Button::new("Start them all")).clicked() {
                    self.start_kept();
                }
            });
        }
        if self.queue.jobs.is_empty() {
            ui.label(RichText::new("No exports yet. They run here one at a time while you keep editing.").weak());
        }
        for (i, job) in self.queue.jobs.iter().enumerate() {
            ui.separator();
            ui.push_id(job.id, |ui| {
                let name =
                    job.settings.makes().file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let label = crate::export::label(&job.settings.preset);
                ui.horizontal(|ui| {
                    ui.add(egui::Label::new(RichText::new(name).strong()).truncate())
                        .on_hover_text(job.settings.makes().display().to_string());
                });
                ui.label(RichText::new(format!("{} · {label}", job.project.name)).small().color(theme::MUTED));
                match &job.state {
                    State::Kept => match job.why() {
                        Some(why) => drop(ui.colored_label(theme::WARN, format!("From last time, not made: {why}"))),
                        None => drop(ui.label("From last time, not started")),
                    },
                    State::Waiting => {
                        ui.label(waits_for(self.noise_before(i)));
                    }
                    State::Running => {
                        if let Some(j) = &self.export {
                            let (done, total) = j.progress();
                            let stage = if j.cancelled() { "Stopping…".into() } else { j.stage() };
                            ui.label(stage);
                            let f = if total > 0 { done as f32 / total as f32 } else { 0.0 };
                            ui.add(egui::ProgressBar::new(f).text(format!("{done} of {total} frames")));
                            stall_note(ui, j, self.queue.stall);
                        }
                    }
                    State::Done(summary, warnings) => {
                        ui.label(if warnings.is_empty() {
                            RichText::new("Finished")
                        } else {
                            RichText::new(format!("Finished, {} to read", warnings.len())).color(theme::WARN)
                        })
                        .on_hover_text(summary);
                        for w in warnings {
                            ui.label(RichText::new(w).small());
                        }
                    }
                    State::Failed(why, _) => {
                        ui.colored_label(theme::WARN, format!("Not exported: {why}"));
                    }
                    State::Cancelled => {
                        ui.label("Cancelled");
                    }
                }
                if crate::separate_ui::not_ready_ui(ui, &not_ready[i], self.separate.busy()) {
                    act = Some((i, Act::Separate));
                }
                ui.horizontal(|ui| {
                    let mut button = |ui: &mut Ui, text: &str, a: Act| {
                        let on = not_ready[i].1 || !matches!(a, Act::Retry(_) | Act::LikeThis);
                        if ui.add_enabled(on, egui::Button::new(text)).clicked() {
                            act = Some((i, a));
                        }
                    };
                    match &job.state {
                        _ if job.asks() => {
                            button(ui, "Export like this", Act::LikeThis);
                            button(ui, "Remove", Act::Remove);
                        }
                        State::Kept => {
                            button(ui, "Start", Act::Retry(false));
                            button(ui, "Remove", Act::Remove);
                        }
                        State::Waiting if self.noise_before(i) > 0 => button(ui, "Cancel export", Act::Stop),
                        State::Waiting => button(ui, "Remove", Act::Remove),
                        State::Running => button(ui, "Cancel export", Act::Cancel),
                        State::Done(..) => {
                            button(ui, "Show in folder", Act::Reveal);
                            button(ui, "Remove", Act::Remove);
                        }
                        State::Failed(_, exists) if !exists.is_empty() => {
                            button(ui, "Replace and retry", Act::Retry(true));
                            button(ui, "Remove", Act::Remove);
                        }
                        State::Failed(..) | State::Cancelled => {
                            button(ui, "Retry", Act::Retry(false));
                            button(ui, "Remove", Act::Remove);
                        }
                    }
                });
            });
        }
        let Some((i, act)) = act else { return };
        match act {
            Act::Cancel => {
                if let Some(j) = &self.export {
                    j.cancel();
                }
            }
            Act::Stop => self.queue.jobs[i].state = State::Cancelled,
            Act::Remove => {
                self.queue.jobs.remove(i);
            }
            Act::Retry(replace) => {
                if let Err(e) = self.retry(i, replace) {
                    self.notify_error(format!("Export: {e}"));
                }
            }
            Act::LikeThis => self.like_this(i),
            Act::Separate => self.pending.push(Command::Separate(Do::WorkQueued(self.queue.jobs[i].id))),
            Act::Reveal => {
                if let Some(dir) = self.queue.jobs[i].settings.path.parent() {
                    let dir = dir.display().to_string();
                    self.open_external(&dir);
                }
            }
        }
    }
}

/// What a job that has not started waits for: the noise of `clips` clips, or its turn.
pub fn waits_for(clips: usize) -> String {
    match clips {
        0 => "Waiting".into(),
        1 => "Measuring the noise of 1 clip first…".into(),
        n => format!("Measuring the noise of {n} clips first…"),
    }
}

/// Says that a running export has rendered nothing new for a while.
pub fn stall_note(ui: &mut Ui, job: &crate::export::ExportJob, after: Duration) {
    if let Some(d) = job.stalled(after) {
        let s = d.as_secs();
        let time = if s < 60 { format!("{s} s") } else { format!("{} min", s / 60) };
        ui.label(
            RichText::new(format!(
                "No new frame for {time}: the encoder may have stopped answering. Cancelling lets the next export start."
            ))
            .small()
            .color(theme::WARN),
        );
    }
}

/// A saved layout from before the queue had a panel: the panel is added beside the bins, and the
/// rest of the layout stays as it was.
pub fn with_panel(mut dock: egui_dock::DockState<Tab>) -> egui_dock::DockState<Tab> {
    if dock.find_tab(&Tab::Queue).is_none()
        && let Some(bins) = dock.find_tab(&Tab::Bins)
    {
        dock[bins.surface][bins.node].append_tab(Tab::Queue);
        let _ = dock.set_active_tab(bins);
    }
    dock
}
