//! A clip's noise reduction in the effect controls ([`splice_engine::denoise`]).
//!
//! Switched on, it works with a usual camera's noise at once, and the clip's own is measured beside
//! the interface (a second or so: a thread with its own decoder). That a clip is still to be measured is
//! in the project: it is on and has no number ([`Denoise::unmeasured`]). So it does not matter how it
//! came to that: switched on, pasted on, cut from one, its file replaced, or saved before it was
//! through. What was found joins the step that did it, in every state of the undo history.
//!
//! An export waits for the clips it draws, and goes on by itself ([`SpliceApp::noise_awaited`]): its own
//! copy of the project is looked through as the open one is, and told what was found.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};

use egui::{RichText, Ui};
use splice_engine::EngineError;
use splice_model::denoise::{Denoise, Noise};
use splice_model::edit::session::told_noise;
use splice_model::schema::{Clip, ClipKind, Media, Project};
use splice_model::{ClipId, Time, ValidProject};

use crate::app::SpliceApp;
use crate::commands::Command;
use crate::effects::{ClipFx, Part, clip_source_range, labelled};
use crate::number::ByHand as _;
use crate::theme;

/// A part of a file, in seconds: what a clip shows of it.
#[derive(Clone, Debug, PartialEq)]
struct Shot {
    file: PathBuf,
    from: f64,
    to: f64,
}

impl Shot {
    /// Whether `other` is all of this, or a piece of it.
    fn holds(&self, other: &Shot) -> bool {
        self.file == other.file && self.holds_time((other.from, other.to))
    }

    /// (Cutting a clip puts its ends on frames of the sequence.)
    fn holds_time(&self, (from, to): (f64, f64)) -> bool {
        from > self.from - 0.1 && to < self.to + 0.1
    }
}

/// Where a clip is.
#[derive(Clone, Copy, PartialEq)]
enum Of {
    /// In the open sequence.
    Here,
    /// In one around it, or nested in one.
    Elsewhere,
    /// Drawn by a waiting export, by its number.
    Export(u64),
}

/// A clip whose noise is still to be measured.
struct Open {
    clip: ClipId,
    of: Of,
    shot: Shot,
}

/// A media item that has such clips, and the folder its names are against.
struct Watched {
    media: Arc<Media>,
    base: Option<PathBuf>,
    /// Its file, when the clips were looked for.
    file: Option<PathBuf>,
    /// Whether the bins' worker last found it.
    seen: Option<bool>,
}

/// The clips still to be measured, those first that go first, and the files they play.
#[derive(Default)]
struct Waiting {
    open: Vec<Open>,
    media: Vec<Watched>,
}

/// What measures ([`splice_engine::denoise::measure`]; tests: another).
pub type Measure = fn(&Path, (Time, Time), &AtomicBool) -> Found;

/// What a measurement found; `None`: nothing to measure.
pub type Found = Result<Option<Noise>, EngineError>;

/// The part of a file being measured.
struct Job {
    shot: Shot,
    cancel: Arc<AtomicBool>,
    found: Receiver<Found>,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// The group's state.
pub struct DenoisePanel {
    /// What is taken out of the selected clip is shown on the monitor.
    pub removed: bool,
    /// The clips still to be measured in the sequences `seen`, as they are in time.
    waiting: Waiting,
    seen: Vec<ValidProject>,
    /// What was asked for by name, the first first: it goes first, and has an answer of its own.
    asked: Vec<Shot>,
    /// What could not be measured: not tried again until it is asked for.
    failed: Vec<Shot>,
    /// The files of which that was said.
    said: Vec<PathBuf>,
    /// (One at a time: one decoder.)
    job: Option<Job>,
    #[doc(hidden)]
    pub measure: Measure,
}

impl Default for DenoisePanel {
    fn default() -> Self {
        DenoisePanel {
            removed: false,
            waiting: Waiting::default(),
            seen: Vec::new(),
            asked: Vec::new(),
            failed: Vec::new(),
            said: Vec::new(),
            job: None,
            measure: splice_engine::denoise::measure,
        }
    }
}

impl DenoisePanel {
    /// Another project is open.
    pub(crate) fn forget(&mut self) {
        *self = DenoisePanel { job: self.job.take(), measure: self.measure, ..Default::default() };
        self.stop();
    }

    /// The file `path` is another one than it was.
    pub(crate) fn file_changed(&mut self, path: &Path) {
        self.failed.retain(|s| s.file != path);
        self.said.retain(|f| f != path);
        self.seen.clear();
        if self.job.as_ref().is_some_and(|j| j.shot.file == path) {
            self.stop();
        }
    }

    /// (The job stays until its thread is through: the next one waits for it.)
    fn stop(&self) {
        self.job.iter().for_each(|j| j.cancel.store(true, Ordering::Relaxed));
    }

    fn ask(&mut self, shot: Shot) {
        self.failed.retain(|s| *s != shot);
        self.said.retain(|f| *f != shot.file);
        self.asked.retain(|s| *s != shot);
        self.asked.push(shot);
        self.seen.clear();
    }
}

/// Why the noise of what plays `m` cannot be measured (`None`: it can).
fn unmeasurable(m: &Media) -> Option<&'static str> {
    if m.raw == Some(true) {
        return Some("Camera RAW is not measured: a usual camera's noise is taken, within each frame.");
    }
    let nest = m.nested_project.is_some() || m.multicam.is_some();
    nest.then_some(
        "A compound clip is not measured: a usual camera's noise is taken, within each frame. Better: the clips in it.",
    )
}

/// The part of its file that `c` shows, in seconds.
fn shown(c: &Clip) -> (f64, f64) {
    let (a, b) = clip_source_range(c);
    (a.min(b).max(0.0), a.max(b).max(0.0))
}

fn unmeasured(c: &Clip) -> bool {
    c.kind == ClipKind::Video && c.denoise.as_ref().is_some_and(Denoise::unmeasured)
}

/// Whether anything in `p` is still to be measured.
fn any_unmeasured(p: &Project) -> bool {
    let nested = |m: &Arc<Media>| m.nested_project.as_deref().is_some_and(any_unmeasured);
    p.clips.iter().any(|c| unmeasured(c)) || p.media.iter().any(nested)
}

impl SpliceApp {
    /// The clip whose noise the monitor shows.
    pub(crate) fn noise_shown(&self) -> Option<ClipId> {
        let on = |c: &Arc<Clip>| c.denoise.as_ref().is_some_and(Denoise::is_on) && !self.is_adjustment(c);
        self.effects_clip().filter(|_| self.effects.denoise.removed).filter(on).map(|c| c.id.clone())
    }

    /// The part of its file that clip `c` of `p` shows (`None`: it is not measured, or offline). `base`: the
    /// folder the project's names are against; `files`: the items looked up so far, by their place in `media`.
    fn shot(
        &self,
        (p, c): (&Project, &Clip),
        base: Option<&Path>,
        files: &mut HashMap<*const Media, usize>,
        media: &mut Vec<Watched>,
    ) -> Option<Shot> {
        let m = p.media_of(c).filter(|m| m.adjustment != Some(true) && unmeasurable(m).is_none())?;
        let i = *files.entry(Arc::as_ptr(m)).or_insert_with(|| {
            let file = self.proxies.view().find(m, base).and_then(|f| f.original().map(Path::to_path_buf));
            let seen = self.media_files.peek(m, base).map(|f| f.is_some_and(|f| f.original().is_some()));
            media.push(Watched { media: m.clone(), base: base.map(Path::to_path_buf), file, seen });
            media.len() - 1
        });
        let (from, to) = shown(c);
        Some(Shot { file: media[i].file.clone()?, from, to })
    }

    /// The part of its file that clip `c` of the open sequence shows.
    fn own_shot(&self, c: &Clip) -> Option<Shot> {
        self.shot((self.doc.project(), c), self.doc.base_dir(), &mut HashMap::new(), &mut Vec::new())
    }

    /// The clips still to be measured: those the waiting exports draw, then those in the open sequence, in
    /// those around it and nested in them.
    fn clips_to_measure(&self) -> Waiting {
        let mut out = Waiting::default();
        for job in self.queue.jobs.iter().filter(|j| j.state == crate::queue::State::Waiting) {
            let Some((seq, (first, stop))) = job.drawn() else { continue };
            // (Shared items are known by their place in memory: `seq` stays until all are looked up.)
            let mut files = HashMap::new();
            for (p, c) in splice_engine::denoise::unmeasured(&seq, first, stop) {
                let shot = self.shot((p, c), job.base(), &mut files, &mut out.media);
                out.open.extend(shot.map(|shot| Open { clip: c.id.clone(), of: Of::Export(job.id), shot }));
            }
        }
        let (mut files, base) = (HashMap::new(), self.doc.base_dir());
        let around = self.doc.nests.iter().map(|n| (&**n.parent.project(), Some(&n.media)));
        // (What an open one was before it was opened is not asked.)
        let mut left: Vec<(&Project, Option<_>, bool)> = vec![(&**self.doc.project(), None, true)];
        left.extend(around.map(|(p, opened)| (p, opened, false)));
        while let Some((p, opened, here)) = left.pop() {
            for c in p.clips.iter().filter(|c| unmeasured(c)) {
                let shot = self.shot((p, c), base, &mut files, &mut out.media);
                let of = if here { Of::Here } else { Of::Elsewhere };
                out.open.extend(shot.map(|shot| Open { clip: c.id.clone(), of, shot }));
            }
            let nested = p.media.iter().filter(|m| opened != Some(&m.id));
            let nested = nested.filter_map(|m| m.nested_project.as_deref()).filter(|n| any_unmeasured(n));
            left.extend(nested.map(|n| (n, None, false)));
        }
        out
    }

    /// The sequences whose clips are measured: the waiting exports', and the open one with those around it.
    fn noise_in(&self) -> impl Iterator<Item = &ValidProject> {
        let jobs = self.queue.jobs.iter().filter(|j| j.state == crate::queue::State::Waiting).map(|j| j.project());
        jobs.chain(self.doc.nests.iter().map(|n| n.parent.project())).chain([self.doc.project()])
    }

    /// Whether the clips in [`DenoisePanel::waiting`] are of the projects as they are.
    fn noise_known(&self) -> bool {
        let seen = &self.effects.denoise.seen;
        seen.len() == self.noise_in().count()
            && seen.iter().zip(self.noise_in()).all(|(a, b)| ValidProject::ptr_eq(a, b))
    }

    /// Whether clip `id`'s noise is being measured, or waits for it.
    pub fn measuring_noise(&self, id: &ClipId) -> bool {
        let of = |open: &[Open]| {
            open.iter().any(|o| o.of == Of::Here && o.clip == *id && !self.effects.denoise.failed.contains(&o.shot))
        };
        if self.noise_known() { of(&self.effects.denoise.waiting.open) } else { of(&self.clips_to_measure().open) }
    }

    /// How many clips the waiting export number `job` draws whose noise is measured first (after
    /// [`SpliceApp::look_for_noise`]). One that cannot be measured is none of them.
    pub fn noise_awaited(&self, job: u64) -> usize {
        let d = &self.effects.denoise;
        d.waiting.open.iter().filter(|o| o.of == Of::Export(job) && !d.failed.contains(&o.shot)).count()
    }

    /// Switches clip `id`'s noise reduction on or off. (A clip that is on and has no number is
    /// measured: [`SpliceApp::denoise_housekeeping`].)
    pub(crate) fn switch_denoise(&mut self, id: &ClipId, on: bool) -> Result<(), String> {
        self.edit(|p, ctx, _| {
            crate::grade::edit_clip(p, id, ctx, |c| {
                c.denoise.get_or_insert_with(Default::default).enabled = (!on).then_some(false);
            })
        })?;
        self.ask_for_noise(id);
        Ok(())
    }

    /// Clip `id` is asked for by name, if it is to be measured.
    fn ask_for_noise(&mut self, id: &ClipId) {
        let shot = self.doc.project().clip(id).filter(|c| unmeasured(c)).and_then(|c| self.own_shot(c));
        shot.into_iter().for_each(|s| self.effects.denoise.ask(s));
    }

    /// Measures clip `id`'s noise (again).
    pub(crate) fn measure_noise(&mut self, id: &ClipId) -> Result<(), String> {
        let p = self.doc.project();
        let c = p.clip(id).cloned().ok_or("That clip is gone.")?;
        if let Some(why) = p.media_of(&c).and_then(|m| unmeasurable(m)) {
            return Err(why.into());
        }
        if self.own_shot(&c).is_none() {
            return Err("This clip's media is offline.".into());
        }
        if c.denoise.as_ref().is_some_and(|d| d.noise.is_some()) {
            let forget = |c: &mut Clip| c.denoise.iter_mut().for_each(|d| d.noise = None);
            self.edit(|p, ctx, _| crate::grade::edit_clip(p, id, ctx, forget))?;
        }
        self.ask_for_noise(id);
        Ok(())
    }

    /// Each frame: measures the clips that are switched on and have no number yet, one part of a file
    /// after the other, and gives what was found to every clip it is for.
    pub(crate) fn denoise_housekeeping(&mut self, ctx: &egui::Context) {
        self.watch_noisy_files();
        self.look_for_noise();
        if let Some(job) = &self.effects.denoise.job {
            // (Switched off, removed, undone, or another file.)
            if !self.effects.denoise.waiting.open.iter().any(|o| job.shot.holds(&o.shot)) {
                self.effects.denoise.stop();
            }
            let found = match job.found.try_recv() {
                Err(TryRecvError::Empty) => return,
                // (Its thread came to grief.)
                Err(TryRecvError::Disconnected) => Err(EngineError::Plan("measuring it stopped (see the log)".into())),
                Ok(f) => f,
            };
            // What was stopped is not for anyone, whatever it found; all else has failed or not.
            if let Some(job) = self.effects.denoise.job.take()
                && !job.cancel.load(Ordering::Relaxed)
            {
                self.noise_found(&job.shot, found);
                self.look_for_noise();
            }
        }
        let d = &self.effects.denoise;
        let open = &d.waiting.open;
        let next = |s: &&Shot| !d.failed.contains(s) && open.iter().any(|o| o.shot == **s);
        let shot = d.asked.iter().find(next).or_else(|| open.iter().map(|o| &o.shot).find(next)).cloned();
        shot.into_iter().for_each(|s| self.start_measuring(s, ctx));
    }

    /// Notices when the file of a clip still to be measured is there again: it is looked at anew.
    fn watch_noisy_files(&mut self) {
        let mut back = Vec::new();
        for w in &mut self.effects.denoise.waiting.media {
            // (Asking counts the item as shown: the worker goes on looking.)
            let Some(file) = self.media_files.file(&w.media, w.base.as_deref()) else { continue };
            let file = file.filter(|f| f.original().is_some());
            let before = w.seen.replace(file.is_some());
            // (Found for the first time is no news of a file that was there.)
            if let Some(f) = file.filter(|_| before == Some(false) || (before.is_none() && w.file.is_none())) {
                back.push(f.path);
            }
        }
        back.iter().for_each(|f| self.effects.denoise.file_changed(f));
    }

    /// Looks for clips to measure when the project has changed, or an export came to the queue.
    pub(crate) fn look_for_noise(&mut self) {
        if self.noise_known() {
            return;
        }
        let waiting = self.clips_to_measure();
        self.effects.denoise.seen = self.noise_in().cloned().collect();
        self.effects.denoise.asked.retain(|s| waiting.open.iter().any(|o| o.shot == *s));
        self.effects.denoise.waiting = waiting;
    }

    fn start_measuring(&mut self, shot: Shot, ctx: &egui::Context) {
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, found) = channel();
        let (stop, ctx, of, measure) = (cancel.clone(), ctx.clone(), shot.clone(), self.effects.denoise.measure);
        let work = move || {
            let time = |s: f64| Time::from_secs_f64(s).unwrap_or(Time::ZERO);
            let _ = tx.send(measure(&of.file, (time(of.from), time(of.to)), &stop));
            ctx.request_repaint();
        };
        match std::thread::Builder::new().name("splice-noise".into()).spawn(work) {
            Ok(_) => self.effects.denoise.job = Some(Job { shot, cancel, found }),
            Err(e) => self.noise_found(&shot, Err(EngineError::Plan(e.to_string()))),
        }
    }

    /// What was measured of `shot` goes to every clip it was for, the pieces of one that was cut
    /// meanwhile included, in the step that switched it on.
    fn noise_found(&mut self, shot: &Shot, found: Found) {
        let name = shot.file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let failed = match &found {
            Ok(Some(_)) => None,
            Ok(None) => Some(String::new()),
            Err(e) => Some(format!(": {e}")),
        };
        if let Some(why) = failed {
            // (Another part of it is tried, but it is said once.)
            self.effects.denoise.failed.push(shot.clone());
            if !self.effects.denoise.said.contains(&shot.file) {
                self.effects.denoise.said.push(shot.file.clone());
                self.notify_failure(format!(
                    "The noise of {name} could not be measured. A usual camera's is taken{why}."
                ));
            }
        }
        let Ok(Some(noise)) = found else { return };
        let others: Vec<Shot> = self.effects.denoise.asked.iter().filter(|s| *s != shot).cloned().collect();
        let of = |base: Option<&Path>, p: &Project, c: &Clip| {
            let range = shown(c);
            unmeasured(c)
                && shot.holds_time(range)
                && !others.iter().any(|s| s.file == shot.file && (s.from, s.to) == range)
                && p.media_of(c)
                    .is_some_and(|m| unmeasurable(m).is_none() && crate::input_colour::names(m, &shot.file, base))
        };
        let mut told = false;
        for job in &mut self.queue.jobs {
            told |= job.told_noise(&of, &noise);
        }
        let base = self.doc.base_dir().map(Path::to_path_buf);
        let of = |p: &Project, c: &Clip| of(base.as_deref(), p, c);
        told |= self.doc.editor.clip_noise(&of, &noise);
        for nest in &mut self.doc.nests {
            told |= nest.parent.clip_noise(&of, &noise);
            // (Not a change made in it.)
            nest.entered = told_noise(&nest.entered, &of, &noise).unwrap_or_else(|| nest.entered.clone());
        }
        if !told {
            return;
        }
        if noise.luma < 0.15 && noise.color < 0.15 {
            self.notify(format!("{name} has hardly any noise."));
        } else if noise.unsure == Some(true) {
            self.notify(format!("The noise of {name} is hard to tell from its detail. Check the strengths by eye."));
        }
    }

    /// The effect controls' group "Noise reduction".
    pub(crate) fn denoise_ui(&mut self, ui: &mut Ui, clip: &Clip, fx: &ClipFx) {
        let d = clip.denoise.clone();
        let on = d.as_ref().is_some_and(|d| d.enabled != Some(false));
        let measuring = self.measuring_noise(&clip.id);
        let badge = d.as_ref().is_some_and(Denoise::is_on).then(|| "on".to_string());
        Self::fx_group(ui, "Noise reduction", badge, false, |ui| {
            let mut say = String::new();
            ui.horizontal_wrapped(|ui| {
                let mut now = on;
                if ui.checkbox(&mut now, "Reduce noise").changed() {
                    self.pending.push(Command::SwitchDenoise(clip.id.clone(), now));
                }
                let Some(d) = &d else { return };
                let can = self.doc.project().media_of(clip).and_then(|m| unmeasurable(m));
                let tip = can.unwrap_or("Look at the clip again: after it was trimmed, or its file was replaced");
                let again = egui::Button::new("Measure again");
                if ui.add_enabled(on && can.is_none() && !measuring, again).on_hover_text(tip).clicked() {
                    self.pending.push(Command::MeasureNoise(clip.id.clone()));
                }
                if ui.button("Reset noise reduction").clicked() {
                    self.fx_change(&clip.id, ClipFx { denoise: None, ..fx.clone() }, true);
                }
                say = match (&d.noise, measuring, can) {
                    (_, true, _) => "Measuring the clip's noise… Until then a usual camera's is taken.".into(),
                    (Some(n), ..) => {
                        format!("Measured: {:.1} % in the brightness, {:.1} % in the colours.", n.luma, n.color)
                    }
                    (None, _, Some(why)) => why.into(),
                    (None, ..) => "Not measured: a usual camera's noise is taken.".into(),
                };
            });
            let muted = |ui: &mut Ui, text: &str| {
                ui.add(egui::Label::new(RichText::new(text).color(theme::MUTED)).wrap());
            };
            if !say.is_empty() {
                muted(ui, &say);
            }
            let own = d.unwrap_or_default();
            // (Fine detail that a camera's codec has smeared looks like faint noise.)
            if own.noise.as_ref().is_some_and(|n| n.unsure == Some(true)) {
                let text = "Hard to tell from the picture's own detail: it may do more harm than good here. Compare \
                            by eye, and turn the strengths down.";
                ui.add(egui::Label::new(RichText::new(text).color(theme::WARN)).wrap());
            }
            if !on {
                return;
            }
            let change = |s: &mut Self, done: bool, f: &dyn Fn(&mut Denoise)| {
                let mut fx = fx.clone();
                f(fx.denoise.get_or_insert_with(Default::default));
                s.fx_change(&clip.id, fx, done);
            };
            let tip = "How much is taken out: 100 % is what was measured. Less keeps more grain, more also takes \
                       faint detail.";
            for (label, colour) in [("Brightness", false), ("Colours", true)] {
                let mut v = own.amounts()[usize::from(colour)] * 100.0;
                labelled(ui, self.effects.panel_right, label, 0.0, |ui, part| {
                    if matches!(part, Part::Keys) {
                        return;
                    }
                    let slider =
                        egui::Slider::new(&mut v, 0.0..=200.0).trailing_fill(true).step_by(1.0).by_hand(ui, " %");
                    let r = ui.add(slider.clamping(egui::SliderClamping::Never)).on_hover_text(tip);
                    if r.changed() || r.drag_stopped() {
                        let to = Some(v.clamp(0.0, 300.0)).filter(|v| *v != 100.0);
                        let done = r.drag_stopped() || (r.changed() && !r.dragged());
                        change(self, done, &|d| if colour { d.color = to } else { d.luma = to });
                    }
                });
            }
            // (What has no frames before and after has no choice of them.)
            let still = self.doc.project().media_of(clip).is_none_or(|m| splice_engine::plan::is_still(m));
            if !still && self.doc.project().media_of(clip).and_then(|m| unmeasurable(m)).is_none() {
                ui.horizontal_wrapped(|ui| {
                    ui.label("Over time").on_hover_text(
                        "Also averages the frames before and after, where nothing else changed: far cleaner in what \
                     stands still or moves evenly.",
                    );
                    for (n, label) in [(0, "Off"), (1, "±1 frame"), (2, "±2 frames")] {
                        if ui.radio(own.each_side() == n, label).clicked() && own.each_side() != n {
                            change(self, true, &|d| d.frames = (n != 1).then_some(f64::from(n)));
                        }
                    }
                });
            }
            ui.checkbox(&mut self.effects.denoise.removed, "View what is taken out (monitor only)").on_hover_text(
                "On grey, six times as strong, without the grade; never exported. It should look like noise: where you \
                 see the picture's own lines, turn the strengths down.",
            );
            let software = self.gpu.as_ref().is_some_and(|g| g.gpu.summary.software);
            let playing = if software {
                "While playing without a graphics card, the clip is shown with its noise"
            } else {
                "While playing, the frames before and after are left out, and pictures larger than HD are shown with \
                 their noise"
            };
            muted(
                ui,
                &format!(
                    "It is done before everything else on the clip. {playing}; the paused picture is the exported one."
                ),
            );
        });
    }
}
