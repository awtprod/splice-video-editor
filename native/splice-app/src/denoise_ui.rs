//! A clip's noise reduction in the effect controls ([`splice_engine::denoise`]).
//!
//! Switched on, it works with a usual camera's noise at once, and the clip's own is measured beside
//! the interface (a second or so: a thread with its own decoder). What was found takes the usual
//! one's place in the same undo step, or in one of its own if something else was edited meanwhile.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};

use egui::{RichText, Ui};
use splice_engine::EngineError;
use splice_model::denoise::{Denoise, Noise};
use splice_model::schema::Clip;
use splice_model::{ClipId, Time, ValidProject};

use crate::app::SpliceApp;
use crate::commands::Command;
use crate::effects::{ClipFx, Part, clip_source_range, labelled};
use crate::theme;

/// What a measurement found: the noise and whether that is sure; `None`: nothing to measure.
type Found = Result<Option<(Noise, bool)>, EngineError>;

/// A clip's noise being measured.
struct Job {
    clip: ClipId,
    cancel: Arc<AtomicBool>,
    found: Receiver<Found>,
    /// The project as switching it on left it (`None`: it was asked for by itself).
    switched: Option<ValidProject>,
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
    job: Option<Job>,
}

impl SpliceApp {
    /// Why clip `c`'s own noise cannot be measured (`None`: it can).
    fn no_measure(&self, c: &Clip) -> Option<&'static str> {
        let m = self.doc.project().media_of(c)?;
        if m.raw == Some(true) {
            return Some("Camera RAW is not measured: a usual camera's noise is taken, within each frame.");
        }
        let nest = m.nested_project.is_some() || m.multicam.is_some();
        nest.then_some("A compound clip is not measured: a usual camera's noise is taken, within each frame. Better: the clips in it.")
    }

    /// Whether clip `id`'s noise is being measured.
    pub fn measuring_noise(&self, id: &ClipId) -> bool {
        self.effects.denoise.job.as_ref().is_some_and(|j| j.clip == *id)
    }

    /// The clip whose noise the monitor shows.
    pub(crate) fn noise_shown(&self) -> Option<ClipId> {
        let on = |c: &Arc<Clip>| c.denoise.as_ref().is_some_and(Denoise::is_on) && !self.is_adjustment(c);
        self.effects_clip().filter(|_| self.effects.denoise.removed).filter(on).map(|c| c.id.clone())
    }

    /// Switches clip `id`'s noise reduction on or off.
    pub(crate) fn switch_denoise(&mut self, id: &ClipId, on: bool) -> Result<(), String> {
        let c = self.doc.project().clip(id).cloned().ok_or("That clip is gone.")?;
        let mut fx = ClipFx::of(&c);
        let d = fx.denoise.get_or_insert_with(Default::default);
        d.enabled = (!on).then_some(false);
        let measured = d.noise.is_some();
        self.effects.denoise.job = None;
        self.edit(|p, ctx, _| crate::grade::edit_clip(p, id, ctx, |clip| fx.apply(clip)))?;
        // (Offline, or something that is not measured: the usual noise stays.)
        if on && !measured && self.no_measure(&c).is_none() && self.start_measuring(&c).is_ok() {
            let now = self.doc.project().clone();
            self.effects.denoise.job.iter_mut().for_each(|j| j.switched = Some(now.clone()));
        }
        Ok(())
    }

    /// Measures clip `id`'s noise.
    pub(crate) fn measure_noise(&mut self, id: &ClipId) -> Result<(), String> {
        let c = self.doc.project().clip(id).cloned().ok_or("That clip is gone.")?;
        if let Some(why) = self.no_measure(&c) {
            return Err(why.into());
        }
        self.start_measuring(&c)
    }

    fn start_measuring(&mut self, c: &Clip) -> Result<(), String> {
        let path = self.clip_path(c).ok_or("This clip's media is offline.")?;
        let (a, b) = clip_source_range(c);
        let time = |s: f64| Time::from_secs_f64(s.max(0.0)).unwrap_or(Time::ZERO);
        let range = (time(a.min(b)), time(a.max(b)));
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, found) = channel();
        let (stop, ctx) = (cancel.clone(), self.effects.repaint_ctx.clone());
        let work = move || {
            let _ = tx.send(splice_engine::denoise::measure(&path, range, &stop));
            ctx.iter().for_each(egui::Context::request_repaint);
        };
        std::thread::Builder::new().name("splice-noise".into()).spawn(work).map_err(|e| e.to_string())?;
        self.effects.denoise.job = Some(Job { clip: c.id.clone(), cancel, found, switched: None });
        Ok(())
    }

    /// Each frame: puts what a measurement found on its clip.
    pub fn denoise_housekeeping(&mut self) {
        let Some(job) = &self.effects.denoise.job else { return };
        let found = match job.found.try_recv() {
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err(EngineError::Cancelled),
            Ok(f) => f,
        };
        let Some(job) = self.effects.denoise.job.take() else { return };
        let noise = match found {
            Ok(Some((noise, sure))) => {
                if noise.luma < 0.15 && noise.color < 0.15 {
                    self.notify("This clip has hardly any noise.");
                } else if !sure {
                    self.notify("The clip's noise is hard to tell from its detail. Check the strengths by eye.");
                }
                noise
            }
            Ok(None) => return self.notify("The clip's noise could not be measured. A usual camera's is taken."),
            Err(EngineError::Cancelled) => return,
            Err(e) => return self.notify_failure(format!("The clip's noise could not be measured: {e}")),
        };
        // (Undone, removed or gone meanwhile.)
        if self.doc.project().clip(&job.clip).is_none_or(|c| c.denoise.is_none()) {
            return;
        }
        let before = self.doc.project().clone();
        let last = job.switched.as_ref().is_some_and(|p| ValidProject::ptr_eq(p, &before));
        if last {
            self.doc.editor.undo();
        }
        let set = |c: &mut Clip| {
            let d = c.denoise.get_or_insert_with(Default::default);
            d.noise = Some(noise.clone());
            if last {
                d.enabled = None;
            }
        };
        if let Err(e) = self.edit(|p, ctx, _| crate::grade::edit_clip(p, &job.clip, ctx, set)) {
            if last {
                self.doc.editor.redo();
            }
            self.notify_error(e);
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
                let can = self.no_measure(clip);
                let tip = can.unwrap_or("Look at the clip again: after it was trimmed, or its file was replaced");
                let again = egui::Button::new("Measure again");
                if ui.add_enabled(can.is_none() && !measuring, again).on_hover_text(tip).clicked() {
                    self.pending.push(Command::MeasureNoise(clip.id.clone()));
                }
                if ui.button("Reset noise reduction").clicked() {
                    self.effects.denoise.job = None;
                    self.fx_change(&clip.id, ClipFx { denoise: None, ..fx.clone() }, true);
                }
                say = match (&d.noise, measuring, can) {
                    (_, true, _) => "Measuring the clip's noise…".into(),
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
            if !on {
                return;
            }
            let own = d.unwrap_or_default();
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
            if !still && self.no_measure(clip).is_none() {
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
