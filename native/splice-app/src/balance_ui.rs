//! Auto balance and shot match on the colour page ([`splice_engine::balance`]): one search at a time,
//! on a thread with an engine of its own, with its progress and a way to stop it. What it finds is
//! ordinary values of the Basic controls, written in one undo step.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{Receiver, TryRecvError, channel};

use egui::{RichText, Ui};
use splice_engine::balance::{self, Control, Found, Refusal};
use splice_engine::{Engine, EngineOptions};
use splice_model::schema::{Clip, ClipKind, Project};
use splice_model::{ClipId, ValidProject};

use crate::app::SpliceApp;
use crate::commands::{Command, SelectMode};
use crate::input_colour::{Reading, file_of};
use crate::theme;

/// What a search is for.
#[derive(Clone, Debug, PartialEq)]
enum For {
    Auto,
    Match(ClipId),
}

struct Job {
    /// The clip as it was measured, and the one it is matched to, in the project they were in.
    clip: Arc<Clip>,
    like: Option<Arc<Clip>>,
    project: ValidProject,
    what: For,
    control: Arc<Control>,
    found: Receiver<Result<Found, Refusal>>,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.control.cancel.store(true, Ordering::Relaxed);
    }
}

/// The search that goes on, and the clip for which another is being chosen on the timeline.
#[derive(Default)]
pub struct Balance {
    job: Option<Job>,
    choosing: Option<ClipId>,
}

impl Balance {
    /// Whether a search goes on.
    pub fn busy(&self) -> bool {
        self.job.is_some()
    }

    /// Ends it, without a word.
    pub(crate) fn stop(&mut self) {
        self.job = None;
    }
}

/// Whether the clip `a` has the same picture and grade in two states of a project (it may have
/// been moved).
fn same(a: &Clip, was: &Project, now: &Project) -> bool {
    let still = |c: &Clip| Clip { start: Default::default(), track: a.track, title: None, ..c.clone() };
    // (What the item is read as and the file or sequence it plays; not its name or its bin.)
    let shows = |p: &Project, c: &Clip| {
        let file = file_of(p, c).map(|m| (m.src.clone(), m.nested_project.clone()));
        (Reading::of_clip(p, c), file)
    };
    now.clip(&a.id).is_some_and(|b| still(a) == still(b) && shows(was, a) == shows(now, b))
}

fn signed(name: &str, v: f64) -> String {
    match name {
        "contrast" => format!("contrast {v:.0}"),
        "exposure" => format!("exposure {v:+.2}"),
        _ => format!("{name} {v:+.0}"),
    }
}

impl SpliceApp {
    fn clip_name(&self, id: &str) -> String {
        let p = self.doc.project();
        let name = p.clip(id).and_then(|c| p.media_of(c)).map(|m| m.name.clone());
        name.unwrap_or_else(|| "the clip".into())
    }

    /// Finds values that balance a clip.
    pub(crate) fn auto_colour(&mut self, id: &ClipId) -> Result<(), String> {
        balance::check_free(self.doc.project(), id, false)?;
        self.search(id, For::Auto)
    }

    /// Finds values that bring a clip near to another one.
    pub(crate) fn match_colour(&mut self, id: &ClipId, to: &ClipId) -> Result<(), String> {
        let p = self.doc.project();
        if id == to {
            return Err("Choose another clip to match this one to.".into());
        }
        balance::check_free(p, id, true)?;
        balance::check(p, to)?;
        self.search(id, For::Match(to.clone()))
    }

    pub(crate) fn stop_balance(&mut self) {
        self.colour.balance.choosing = None;
        if self.colour.balance.job.take().is_some() {
            self.notify("Stopped. The grade is as it was.");
        }
    }

    fn search(&mut self, id: &ClipId, what: For) -> Result<(), String> {
        self.colour.balance.choosing = None;
        let gpu = self.gpu.as_ref().ok_or("There is no graphics processor to measure the picture with.")?.gpu.clone();
        let project = self.doc.project().clone();
        let clip = project.clip(id).cloned().ok_or("That clip is gone.")?;
        let like = if let For::Match(to) = &what { project.clip(to).cloned() } else { None };
        let base: crate::engine::SharedBase =
            Arc::new(std::sync::RwLock::new(self.doc.base_dir().map(std::path::Path::to_path_buf)));
        // (Never a proxy, not even of a missing original: its colours are not the ones that are exported.)
        let resolver = crate::engine::resolver(base);
        let control = Arc::new(Control::default());
        let (tx, found) = channel();
        let (stop, id, of) = (control.clone(), id.clone(), what.clone());
        let measured = project.clone();
        let work = move || {
            let mut engine = Engine::new(&gpu, EngineOptions { resolver: Some(resolver), ..Default::default() });
            let _ = tx.send(match &of {
                For::Auto => balance::auto(&mut engine, &gpu, &project, &id, &stop),
                For::Match(to) => balance::near(&mut engine, &gpu, &project, (&id, to), &stop),
            });
        };
        // (One at a time: the one before is stopped.)
        self.colour.balance.job = Some(Job { clip, like, project: measured, what, control, found });
        std::thread::Builder::new()
            .name("splice-balance".into())
            .spawn(work)
            .map(|_| ())
            .map_err(|e| format!("Could not start measuring: {e}"))
    }

    /// Each frame: takes what was found, and the clip chosen on the timeline.
    pub(crate) fn balance_housekeeping(&mut self, ctx: &egui::Context) {
        self.take_chosen();
        // (What the assistant asked for, it takes: it is part of its undo step.)
        if !self.agent.measuring(crate::agent::tools::Measure::Colour) {
            match self.take_balance() {
                // (Else a warning stands there.)
                Some(Ok((said, good))) => {
                    if good {
                        self.notify(said);
                    }
                }
                Some(Err(why)) => self.notify_failure(why),
                None => {}
            }
        }
        if self.colour.balance.busy() {
            // (The bar moves.)
            ctx.request_repaint_after(std::time::Duration::from_millis(60));
        }
    }

    /// What a search came to, once it is done: put on the clip, and said, and whether nothing was
    /// uncovered by it (that is in the status bar then); or why not.
    pub(crate) fn take_balance(&mut self) -> Option<Result<(String, bool), String>> {
        // A grade that is being dragged would be put over what is found, and a dialog may be about to
        // leave a project that had nothing to save.
        if self.colour.preview.is_some() || self.secondaries.preview.is_some() || self.dialog.is_some() {
            return None;
        }
        let found = match self.colour.balance.job.as_ref()?.found.try_recv() {
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => Err(Refusal::Cannot("Measuring stopped (see the log).".into())),
            Ok(f) => f,
        };
        let job = self.colour.balance.job.take()?;
        match found {
            Ok(found) => Some(self.balanced(&job, &found)),
            Err(Refusal::Cannot(why)) => Some(Err(why)),
            Err(Refusal::Cancelled) => None,
        }
    }

    fn balanced(&mut self, job: &Job, found: &Found) -> Result<(String, bool), String> {
        let id = &job.clip.id;
        if !same(&job.clip, &job.project, self.doc.project()) {
            return Err("The clip was changed while it was measured. Ask again.".into());
        }
        if let Some(like) = &job.like
            && !same(like, &job.project, self.doc.project())
        {
            return Err("The clip to match to was changed while it was measured. Ask again.".into());
        }
        let before = self.doc.project().clone();
        self.edit(|p, ctx, _| {
            crate::grade::edit_clip(p, id, ctx, |c| {
                let mut color = c.color.clone().unwrap_or_default();
                found.put(&mut color);
                c.color = crate::grade::tidy(Some(color));
            })
        })?;
        let name = self.clip_name(id);
        let changed = !ValidProject::ptr_eq(&before, self.doc.project());
        let set: Vec<String> = (found.values.iter())
            .filter(|(n, v)| *v != crate::grade::prop_named(n).map_or(0.0, |p| p.neutral))
            .map(|(n, v)| signed(n, *v))
            .collect();
        let values = if set.is_empty() { "its Basic controls are back at their middle".into() } else { set.join(", ") };
        let mut said = match &job.what {
            _ if !changed => format!("{name} is as near as it gets: nothing to change."),
            For::Auto => format!("Balanced {name}: {values}."),
            For::Match(to) => format!("Matched {name} to {}: {values}.", self.clip_name(to)),
        };
        if found.no_grey {
            said.push_str(" Nothing in it is nearly grey, so its colours were left as they are.");
        }
        if matches!(job.what, For::Match(_)) && found.left > 0.06 {
            said.push_str(" They still differ: check by eye.");
        }
        // (What came out of hiding is what has to be seen.)
        let uncovered = self.note_uncovered(&before);
        if let Some(warning) = self.status.as_ref().filter(|_| uncovered) {
            said = format!("{said} {}", warning.text);
        }
        Ok((said, !uncovered))
    }

    /// A clip selected while another is chosen is the one to match to; the selection goes back.
    fn take_chosen(&mut self) {
        let Some(id) = self.colour.balance.choosing.clone() else { return };
        let p = self.doc.project();
        if p.clip(&id).is_none() || self.selection.is_empty() {
            self.colour.balance.choosing = None;
            return;
        }
        if self.selection.contains(&id) {
            return;
        }
        let picture = |i: &&ClipId| p.clip(i).is_some_and(|c| c.kind != ClipKind::Audio);
        let to = self.primary_clip().filter(|i| picture(&i)).or_else(|| self.selection.iter().find(picture).cloned());
        self.colour.balance.choosing = None;
        let back = self.run(Command::Select(vec![id.clone()], SelectMode::Replace));
        let done = back.and_then(|()| match to {
            Some(to) => self.run(Command::MatchColour { clip: id, to }),
            None => Err("A sound clip has no picture to match to.".into()),
        });
        if let Err(e) = done {
            self.notify_error(e);
        }
    }

    /// The picture clip before or after `clip` on its track.
    fn neighbour(&self, clip: &Clip, after: bool) -> Option<ClipId> {
        let on = self.doc.project().clips.iter().filter(|c| c.track == clip.track && c.kind == ClipKind::Video);
        let found = if after {
            on.filter(|c| c.start > clip.start).min_by_key(|c| c.start)
        } else {
            on.filter(|c| c.start < clip.start).max_by_key(|c| c.start)
        };
        found.map(|c| c.id.clone())
    }

    /// The row over the Basic controls.
    pub(crate) fn balance_ui(&mut self, ui: &mut Ui, clip: &Clip) {
        if let Some(job) = &self.colour.balance.job {
            let of = self.clip_name(&job.clip.id);
            let share = job.control.done.load(Ordering::Relaxed) as f32 / 1000.0;
            let what = if job.what == For::Auto { "Balancing" } else { "Matching" };
            ui.horizontal(|ui| {
                let width = (ui.available_width() - 70.0).clamp(60.0, 320.0);
                let bar = egui::ProgressBar::new(share).desired_width(width);
                ui.add(bar.text(format!("{what} {of}… {:.0} %", share * 100.0)));
                if ui.button("Stop").clicked() {
                    self.pending.push(Command::StopBalance);
                }
            });
            return;
        }
        if self.colour.balance.choosing.as_ref() == Some(&clip.id) {
            ui.horizontal(|ui| {
                ui.label(RichText::new("Click the clip to match to on the timeline.").color(theme::ACCENT));
                if ui.button("Cancel").clicked() {
                    self.colour.balance.choosing = None;
                }
            });
            return;
        }
        ui.horizontal_wrapped(|ui| {
            let auto = ui.button("Auto balance").on_hover_text(
                "Sets exposure, contrast, whites, blacks, temperature and tint so that the picture reaches from black \
                 to white and greys are grey. Wheels, curves, secondaries and the look stay",
            );
            if auto.clicked() {
                self.pending.push(Command::AutoColour(clip.id.clone()));
            }
            ui.menu_button("Match to", |ui| {
                for (label, after) in [("The clip before", false), ("The clip after", true)] {
                    let to = self.neighbour(clip, after);
                    if ui.add_enabled(to.is_some(), egui::Button::new(label)).clicked()
                        && let Some(to) = to
                    {
                        self.pending.push(Command::MatchColour { clip: clip.id.clone(), to });
                        ui.close();
                    }
                }
                if ui.button("Choose on the timeline…").clicked() {
                    self.colour.balance.choosing = Some(clip.id.clone());
                    ui.close();
                }
            })
            .response
            .on_hover_text(
                "Brings this clip's brightness and colour cast near to another clip's, as that one is shown",
            );
        });
    }
}
