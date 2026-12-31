//! Hearing a sound control while it is dragged.
//!
//! A panel whose control is held calls [`SpliceApp::hear`] each frame with the command it would run
//! if it were let go now. While the program plays, the sound is given the project as that command
//! would leave it; the document is not touched, so the drag is still one edit, made when the
//! control is let go. The engine takes such a project up in place
//! (`splice_audio::realtime::Engine::set_live`): no gap, no click, and every effect goes on from
//! where it is. A frame in which nothing is held gives the sound the document's own project again
//! (the edit just made, or, after Escape, the project as it was).

use splice_audio::dsp::fx::FxSettings;
use splice_model::ValidProject;
use splice_model::edit::ops::{Ctx, Outcome};
use splice_model::edit::project_ops as po;

use crate::app::SpliceApp;
use crate::commands::{Command, KeyEdit};
use crate::sound_fx::FxTarget;

/// What is heard in place of the document's project.
pub struct Hearing {
    /// The command it is, in words, and the project it was made from: the same again is not made
    /// again.
    of: (String, ValidProject),
    project: ValidProject,
    /// Asked for since the sound was last given a project.
    held: bool,
}

/// Stores the sound effects of a clip, a track or the master bus.
pub(crate) fn store_fx(
    p: &ValidProject,
    target: &FxTarget,
    fx: Option<splice_model::schema::AudioFx>,
    c: Ctx,
) -> Outcome {
    match target {
        FxTarget::Clip(id) => po::set_clip_sound(p, id, &po::ClipSound { fx: Some(fx), ..Default::default() }, c),
        FxTarget::Track(n) => po::set_track_fx(p, *n, fx, c),
        FxTarget::Master => po::set_master_fx(p, fx, c),
    }
}

impl SpliceApp {
    /// While playing, sounds the project as `command` (one of the sound's) would leave it, until a
    /// frame passes without this.
    pub(crate) fn hear(&mut self, command: &Command) {
        if self.transport.rate == 0.0 {
            return;
        }
        let p = self.doc.project().clone();
        let of = format!("{command:?}");
        if let Some(h) = &mut self.hearing
            && h.of.0 == of
            && ValidProject::ptr_eq(&h.of.1, &p)
        {
            h.held = true;
            return;
        }
        let ctx = Ctx { time: self.doc.editor.time, selected: None, linking: false, block: None };
        let out = match command {
            Command::SetSound(id, sound) => po::set_clip_sound(&p, id, sound, ctx),
            Command::SetAutomation(track, curve, points) => {
                po::set_track_automation(&p, *track, curve.is_pan(), points.clone(), ctx)
            }
            Command::SoundFx(target, fx) => {
                let fx = fx.as_deref().cloned();
                if FxSettings::from_model(fx.as_ref(), *target == FxTarget::Master).is_err() {
                    return;
                }
                store_fx(&p, target, fx, ctx)
            }
            Command::Key { clip, prop, edit: KeyEdit::Value(v) } => {
                let (Some(prop), Some(c)) = (crate::grade::prop_named(prop), p.clip(clip)) else { return };
                // (Off the clip an animated value is not changed: no key to hear.)
                if crate::grade::animated(c, prop) && !self.playhead_over(c) {
                    return;
                }
                let (local, frame) = (self.clip_local(c), p.frame_rate.frame());
                crate::grade::edit_clip(&p, clip, ctx, |c| crate::grade::set_value(c, prop, local, *v, frame))
            }
            _ => return,
        };
        // Refused, or nothing changed: the document's project is what is heard.
        if let Ok(Some(project)) = out {
            self.hearing = Some(Hearing { of: (of, p), project, held: true });
        }
    }

    /// The project the sound plays in this frame.
    pub(crate) fn heard_project(&mut self) -> ValidProject {
        let held = self.hearing.as_mut().is_some_and(|h| std::mem::take(&mut h.held));
        self.hearing.take_if(|_| !held);
        self.hearing.as_ref().map_or_else(|| self.doc.project().clone(), |h| h.project.clone())
    }
}
