//! The level of clips: their volume and boost, set for several at once (normalising).

use super::commit;
use super::ops::{Ctx, Outcome, ensure_unblocked};
use crate::error::{Code, fail};
use crate::ids::ClipId;
use crate::schema::{Clip, ClipKind};
use crate::valid::ValidProject;

/// The most a clip's volume is, percent.
pub const MAX_VOLUME: f64 = 200.0;
/// The most its boost is, dB.
pub const MAX_BOOST: f64 = 36.0;

/// A clip's own level: its volume in percent (with volume keyframes, the highest one: they move
/// together) and its boost in dB.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Level {
    /// 0 to 200 %.
    pub volume: f64,
    /// 0 to 36 dB.
    pub boost: f64,
}

impl Level {
    /// The level a clip has.
    pub fn of(clip: &Clip) -> Level {
        let keys = clip.keyframes.as_ref().and_then(|k| k.get("volume")).filter(|k| !k.is_empty());
        let volume = match keys {
            Some(keys) => keys.iter().map(|k| k.value).fold(0.0, f64::max),
            None => clip.volume.unwrap_or(100.0),
        };
        Level { volume, boost: clip.audio_fx.as_ref().and_then(|f| f.boost).unwrap_or(0.0) }
    }

    /// `db` louder: by the volume as far as it goes, then the boost. Quieter, a boost there is
    /// stays: it is before the effects, which would then answer otherwise.
    pub fn louder(self, db: f64) -> Level {
        let all = self.volume * 10f64.powf(db / 20.0);
        let volume = all.min(MAX_VOLUME);
        let over = self.boost + if volume > 0.0 { 20.0 * (all / volume).log10() } else { 0.0 };
        // (A thousandth of a percent, a hundredth of a decibel: what is stored reads well.)
        let boost = (over.clamp(0.0, MAX_BOOST) * 100.0).round() / 100.0;
        let rest = 10f64.powf((over - boost) / 20.0).min(1.001);
        let volume = ((volume * rest).min(MAX_VOLUME) * 1000.0).round() / 1000.0;
        // (However quiet it is to be, it is not switched off.)
        Level { volume: if all > 0.0 { volume.max(0.001) } else { volume }, boost }
    }

    /// Puts it into a clip: every volume keyframe in proportion.
    pub fn put(self, c: &mut Clip) {
        let was = Level::of(c);
        let keys = c.keyframes.as_mut().and_then(|k| k.get_mut("volume")).filter(|k| !k.is_empty());
        if self.volume != was.volume {
            match keys {
                Some(keys) if was.volume > 0.0 => {
                    keys.iter_mut().for_each(|k| k.value = (k.value * self.volume / was.volume).min(MAX_VOLUME));
                }
                Some(_) => {}
                None => c.volume = Some(self.volume),
            }
        }
        if self.boost != was.boost {
            let mut fx = c.audio_fx.take().unwrap_or_default();
            fx.boost = (self.boost != 0.0).then_some(self.boost);
            c.audio_fx = Some(fx).filter(|f| *f != Default::default());
        }
    }
}

/// Sets the levels of several clips in one edit. Values outside the ranges, a locked track and a
/// clip that makes no sound are refused, and then none is changed; a clip that is gone is left out.
pub fn set_levels(p: &ValidProject, levels: &[(ClipId, Level)], ctx: Ctx) -> Outcome {
    ensure_unblocked(&ctx)?;
    let mut next = p.to_project();
    for (id, level) in levels {
        let Some(i) = next.clips.position(id) else { continue };
        let clip = next.clips.get(i).expect("found above").clone();
        if clip.kind == ClipKind::Title || (clip.kind == ClipKind::Video && clip.embedded_audio == Some(false)) {
            return fail(Code::InvalidArgument, "This clip has no sound of its own.");
        }
        if p.track_locked(&clip.kind, clip.track) {
            return fail(
                Code::TrackLocked,
                format!("Unlock {} track {} before editing.", clip.kind.as_str(), clip.track.index()),
            );
        }
        if !(0.0..=MAX_VOLUME).contains(&level.volume) {
            return fail(Code::InvalidArgument, "Clip volume is 0 to 200 %.");
        }
        if !(0.0..=MAX_BOOST).contains(&level.boost) {
            return fail(Code::InvalidArgument, "Boost is 0 to 36 dB.");
        }
        if Level::of(&clip) != *level {
            level.put(&mut next.clips.make_mut(i));
        }
    }
    commit(p, next, ctx)
}
