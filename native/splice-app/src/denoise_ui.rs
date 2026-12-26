//! A clip's noise reduction in the effect controls ([`splice_engine::denoise`]).
//!
//! Switched on, it works with a usual camera's noise at once, and the clip's own is measured beside
//! the interface (a second or so: a thread with its own decoder). That a clip is still to be measured is
//! in the project: it is on and has no number ([`Denoise::unmeasured`]). So it does not matter how it
//! came to that: switched on, pasted on, cut from one, its file replaced, or saved before it was
//! through. What was found joins the step that did it, in every state of the undo history.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};

use egui::{RichText, Ui};
use splice_engine::EngineError;
use splice_model::denoise::{Denoise, Noise};
use splice_model::schema::{Clip, ClipKind, Media, Project};
use splice_model::{ClipId, Time, ValidProject};

use crate::app::SpliceApp;
use crate::commands::Command;
use crate::effects::{ClipFx, Part, clip_source_range, labelled};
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

/// A clip whose noise is still to be measured.
struct Open {
    clip: ClipId,
    /// It is in the open sequence (not in one around it or nested in it).
    here: bool,
    shot: Shot,
}

/// What a measurement found; `None`: nothing to measure.
type Found = Result<Option<Noise>, EngineError>;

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
#[derive(Default)]
pub struct DenoisePanel {
    /// What is taken out of the selected clip is shown on the monitor.
    pub removed: bool,
    /// The clips still to be measured in the sequences `seen`, as they are in time.
    open: Vec<Open>,
    seen: Vec<ValidProject>,
    /// What was asked for by name, the first first: it goes first, and has an answer of its own.
    asked: Vec<Shot>,
    /// What could not be measured: not tried again until it is asked for.
    failed: Vec<Shot>,
    /// (One at a time: one decoder.)
    job: Option<Job>,
}

impl DenoisePanel {
    /// Another project is open.
    pub(crate) fn forget(&mut self) {
        *self = DenoisePanel { job: self.job.take(), ..Default::default() };
        self.stop();
    }

    /// The file `path` is another one than it was.
    pub(crate) fn file_changed(&mut self, path: &Path) {
        self.failed.retain(|s| s.file != path);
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

    /// The part of its file that clip `c` of `p` shows (`None`: it is not measured, or offline).
    fn shot(&self, p: &Project, c: &Clip, files: &mut HashMap<*const Media, Option<PathBuf>>) -> Option<Shot> {
        let m = p.media_of(c).filter(|m| m.adjustment != Some(true) && unmeasurable(m).is_none())?;
        let file = files
            .entry(Arc::as_ptr(m))
            .or_insert_with(|| self.resolve_media(m)?.original().map(Path::to_path_buf))
            .clone()?;
        let (a, b) = clip_source_range(c);
        Some(Shot { file, from: a.min(b).max(0.0), to: a.max(b).max(0.0) })
    }

    /// The clips still to be measured, in the open sequence, those around it and those nested in them.
    fn clips_to_measure(&self) -> Vec<Open> {
        let mut files = HashMap::new();
        let mut out = Vec::new();
        let around = self.doc.nests.iter().map(|n| (&**n.parent.project(), Some(&n.media)));
        // (What an open one was before it was opened is not asked.)
        let mut left: Vec<(&Project, Option<_>, bool)> = vec![(&**self.doc.project(), None, true)];
        left.extend(around.map(|(p, opened)| (p, opened, false)));
        while let Some((p, opened, here)) = left.pop() {
            for c in p.clips.iter().filter(|c| unmeasured(c)) {
                let shot = self.shot(p, c, &mut files);
                out.extend(shot.map(|shot| Open { clip: c.id.clone(), here, shot }));
            }
            let nested = p.media.iter().filter(|m| opened != Some(&m.id));
            let nested = nested.filter_map(|m| m.nested_project.as_deref()).filter(|n| any_unmeasured(n));
            left.extend(nested.map(|n| (n, None, false)));
        }
        out
    }

    /// Whether the clips in [`DenoisePanel::open`] are of the project as it is.
    fn noise_known(&self) -> bool {
        let seen = &self.effects.denoise.seen;
        let now = self.doc.nests.iter().map(|n| n.parent.project()).chain([self.doc.project()]);
        seen.len() == self.doc.nests.len() + 1 && seen.iter().zip(now).all(|(a, b)| ValidProject::ptr_eq(a, b))
    }

    /// Whether clip `id`'s noise is being measured, or waits for it.
    pub fn measuring_noise(&self, id: &ClipId) -> bool {
        let of = |open: &[Open]| {
            open.iter().any(|o| o.here && o.clip == *id && !self.effects.denoise.failed.contains(&o.shot))
        };
        if self.noise_known() { of(&self.effects.denoise.open) } else { of(&self.clips_to_measure()) }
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
        let p = self.doc.project();
        let shot = p.clip(id).filter(|c| unmeasured(c)).and_then(|c| self.shot(p, c, &mut HashMap::new()));
        shot.into_iter().for_each(|s| self.effects.denoise.ask(s));
    }

    /// Measures clip `id`'s noise (again).
    pub(crate) fn measure_noise(&mut self, id: &ClipId) -> Result<(), String> {
        let p = self.doc.project();
        let c = p.clip(id).cloned().ok_or("That clip is gone.")?;
        if let Some(why) = p.media_of(&c).and_then(|m| unmeasurable(m)) {
            return Err(why.into());
        }
        if self.shot(p, &c, &mut HashMap::new()).is_none() {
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
        self.look_for_noise();
        if let Some(job) = &self.effects.denoise.job {
            // (Switched off, removed, undone, or another file.)
            if !self.effects.denoise.open.iter().any(|o| job.shot.holds(&o.shot)) {
                self.effects.denoise.stop();
            }
            let found = match job.found.try_recv() {
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => Err(EngineError::Cancelled),
                Ok(f) => f,
            };
            if let Some(job) = self.effects.denoise.job.take() {
                self.noise_found(&job.shot, found);
                self.look_for_noise();
            }
        }
        let d = &self.effects.denoise;
        let next = |s: &&Shot| !d.failed.contains(s) && d.open.iter().any(|o| o.shot == **s);
        let shot = d.asked.iter().find(next).or_else(|| d.open.iter().map(|o| &o.shot).find(next)).cloned();
        shot.into_iter().for_each(|s| self.start_measuring(s, ctx));
    }

    /// Looks for clips to measure when the project has changed.
    fn look_for_noise(&mut self) {
        if self.noise_known() {
            return;
        }
        let open = self.clips_to_measure();
        let levels = self.doc.nests.iter().map(|n| n.parent.project()).chain([self.doc.project()]);
        self.effects.denoise.seen = levels.cloned().collect();
        self.effects.denoise.asked.retain(|s| open.iter().any(|o| o.shot == *s));
        self.effects.denoise.open = open;
    }

    fn start_measuring(&mut self, shot: Shot, ctx: &egui::Context) {
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, found) = channel();
        let (stop, ctx, of) = (cancel.clone(), ctx.clone(), shot.clone());
        let work = move || {
            let time = |s: f64| Time::from_secs_f64(s).unwrap_or(Time::ZERO);
            let _ = tx.send(splice_engine::denoise::measure(&of.file, (time(of.from), time(of.to)), &stop));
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
            Err(EngineError::Cancelled) => return,
            Ok(None) => Some(String::new()),
            Err(e) => Some(format!(": {e}")),
        };
        if let Some(why) = failed {
            self.effects.denoise.failed.push(shot.clone());
            self.notify_failure(format!("The noise of {name} could not be measured. A usual camera's is taken{why}."));
        }
        let Ok(Some(noise)) = found else { return };
        let base = self.doc.base_dir().map(Path::to_path_buf);
        let others: Vec<Shot> = self.effects.denoise.asked.iter().filter(|s| *s != shot).cloned().collect();
        let of = |p: &Project, c: &Clip| {
            let (a, b) = clip_source_range(c);
            let range = (a.min(b).max(0.0), a.max(b).max(0.0));
            unmeasured(c)
                && shot.holds_time(range)
                && !others.iter().any(|s| s.file == shot.file && (s.from, s.to) == range)
                && p.media_of(c).is_some_and(|m| {
                    unmeasurable(m).is_none() && crate::input_colour::names(m, &shot.file, base.as_deref())
                })
        };
        let mut told = self.doc.editor.clip_noise(&of, &noise);
        for nest in &mut self.doc.nests {
            told |= nest.parent.clip_noise(&of, &noise);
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
                    let slider = egui::Slider::new(&mut v, 0.0..=200.0).trailing_fill(true).step_by(1.0).suffix(" %");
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
