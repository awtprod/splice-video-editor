//! Paste attributes: how a copied clip looks and sounds, put on other clips. The reference
//! copies and pastes a grade only; this does the same for the rest of what a clip carries, in
//! the groups an editor chooses from.

use std::sync::Arc;

use super::clipboard::ClipSet;
use super::curves::{Point, float_time, ramp_points, ramp_source, source_delta};
use super::ops::{ClipPatch, Ctx, Outcome, ensure_unblocked, set_clip_speed, update_clip};
use super::ramp::set_speed_ramp;
use super::{PRIMARY_COLOR_KEYS, commit, is_still, linked_clips};
use crate::denoise::Denoise;
use crate::error::{Code, Result, fail};
use crate::finish;
use crate::ids::ClipId;
use crate::schema::{Clip, ClipKind, Effects, Keyframe};
use crate::time::Time;
use crate::track;
use crate::valid::ValidProject;

/// Which attributes to paste.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Attributes {
    /// A title's look (all of its style but where its lines are anchored, which is motion), on
    /// titles.
    pub title: bool,
    /// Position, scale and rotation.
    pub motion: bool,
    /// Opacity.
    pub opacity: bool,
    /// Crop, masks, chroma key, blend mode, blur, sharpening, grain and noise reduction. (Not stabilisation: it is measured on one shot.)
    pub effects: bool,
    /// The grade and look.
    pub colour: bool,
    /// Camera RAW settings (ISO, exposure, white balance, …), of a RAW clip on RAW clips.
    pub raw: bool,
    /// Speed, reverse or speed ramp (the clip keeps its source In and Out, so its length changes).
    pub speed: bool,
    /// Volume, pan and sound effects.
    pub sound: bool,
}

impl Attributes {
    /// Whether nothing is chosen.
    pub fn none(self) -> bool {
        self == Attributes::default()
    }
    fn picture(self) -> bool {
        self.title || self.motion || self.opacity || self.effects || self.colour || self.raw
    }
    /// Whether the keyframes of property `name` are among these.
    fn has_key(self, name: &str) -> bool {
        match name {
            "x" | "y" | "scale" | "rotation" => self.motion,
            "opacity" => self.opacity,
            "volume" | "pan" => self.sound,
            n if n.starts_with(crate::pin::PREFIX) => self.motion,
            n if PRIMARY_COLOR_KEYS.contains(&n) || n.starts_with(crate::secondary::PREFIX) => self.colour,
            n => {
                self.effects
                    && (n.starts_with("crop.") || n.starts_with("mask.") || n.starts_with(crate::finish::PREFIX))
            }
        }
    }
}

/// The clips of `set` the attributes come from: its first picture (or title) and first sound.
pub fn sources(set: &ClipSet) -> (Option<&Arc<Clip>>, Option<&Arc<Clip>>) {
    (
        set.clips.iter().find(|c| c.kind != ClipKind::Audio),
        // A picture with its own camera sound has the sound's attributes itself.
        set.clips
            .iter()
            .find(|c| c.kind == ClipKind::Audio)
            .or_else(|| set.clips.iter().find(|c| c.kind == ClipKind::Video && c.embedded_audio != Some(false))),
    )
}

/// Puts the chosen attributes of `set` on clips `to`: the picture's on pictures and titles, the
/// sound's on sound clips and on pictures that play their own sound. An attribute the copied
/// clip does not have is reset. Keyframes come along, their times stretched to each clip's
/// length. One edit.
pub fn paste_attributes(p: &ValidProject, set: &ClipSet, to: &[ClipId], what: Attributes, ctx: Ctx) -> Outcome {
    paste_what_fits(p, set, to, what, ctx, &mut 0)
}

/// [`paste_attributes`]; `left`: how many masks made from the picture, and corrections with such a
/// window, were left out on clips that have no picture of their own.
pub fn paste_what_fits(
    p: &ValidProject,
    set: &ClipSet,
    to: &[ClipId],
    what: Attributes,
    ctx: Ctx,
    left: &mut usize,
) -> Outcome {
    ensure_unblocked(&ctx)?;
    let targets: Vec<&Arc<Clip>> = p.clips.iter().filter(|c| to.contains(&c.id)).collect();
    if targets.is_empty() {
        return fail(Code::InvalidArgument, "Select the clips to paste attributes on.");
    }
    if what.none() {
        return fail(Code::InvalidArgument, "Choose what to paste.");
    }
    let (picture, sound) = sources(set);
    let mut now = p.clone();
    if what.speed
        && let Some(from) = picture.or(sound)
    {
        let mut done: Vec<ClipId> = Vec::new();
        for c in &targets {
            if done.contains(&c.id) || c.kind == ClipKind::Title || is_still(p, c) {
                continue;
            }
            now = paste_speed(now, from, &c.id, ctx)?;
            done.push(c.id.clone());
            done.extend(linked_clips(p, c, ctx.linking).into_iter().map(|o| o.id.clone()));
        }
    }
    let rate = p.frame_rate;
    let mut next = now.to_project();
    for t in &targets {
        let Some(i) = next.clips.position(&t.id) else { continue };
        let mut c = next.clips.make_mut(i);
        let own_sound = c.kind == ClipKind::Audio || (c.kind == ClipKind::Video && c.embedded_audio != Some(false));
        let from_picture = picture.filter(|_| c.kind != ClipKind::Audio && what.picture());
        let from_sound = sound.filter(|_| own_sound && what.sound);
        // (A track is of one file's picture.)
        let foreign = from_picture.filter(|f| track::footage_in(&set.media, f) != track::footage(p, t)).map(|f| {
            let mut f = (**f).clone();
            track::drop_all(&mut f);
            Arc::new(f)
        });
        let from_picture = foreign.as_ref().or(from_picture);
        if let Some(f) = from_picture {
            if what.motion {
                c.transform = f.transform.clone();
                c.placed = f.placed.clone();
                c.corner_pin = f.corner_pin.clone();
                c.follow = f.follow.clone();
            }
            if f.kind == ClipKind::Title && c.kind == ClipKind::Title {
                paste_style(&mut c, f, what);
            }
            if what.opacity {
                c.opacity = f.opacity;
            }
            if what.colour {
                c.color = f.color.clone();
            }
            if what.raw
                && let Some(of) =
                    crate::camera_raw::of_clip(f, |id| set.media.iter().find(|m| m.id == *id).map(|m| &**m))
                && let Some(m) = crate::camera_raw::of_clip(t, |id| p.media_by_id(id).map(|m| &**m))
            {
                crate::camera_raw::paste(&mut c, m, f, of);
            }
            if what.effects {
                let theirs = f.effects.clone().unwrap_or_default();
                let mine = c.effects.take().unwrap_or_default();
                let fx = Effects {
                    crop: theirs.crop,
                    masks: theirs.masks,
                    // (Titles have no chroma key.)
                    key: theirs.key.filter(|_| c.kind != ClipKind::Title),
                    blend: theirs.blend,
                    bypass: theirs.bypass,
                    ..mine
                };
                c.effects = (fx != Effects::default()).then_some(fx);
                c.finish = f.finish.clone();
                // (A title has no noise. What was measured is one file's: another clip keeps its own, or
                // has it still to be measured.)
                let own = c.denoise.take().and_then(|d| d.noise);
                c.denoise = f.denoise.clone().filter(|_| c.kind != ClipKind::Title).map(|d| {
                    let noise = if foreign.is_some() { own } else { d.noise.or(own) };
                    Denoise { noise, ..d }
                });
            }
        }
        if let Some(f) = from_sound {
            c.volume = f.volume;
            c.pan = f.pan;
            c.audio_fx = f.audio_fx.clone();
            // (A nested sequence has none: the clips in it have.)
            if f.separate.is_none() || !crate::editorial::plays_sequence(p, t) {
                c.separate = f.separate.clone();
            }
        }
        let length = c.duration;
        let mut keys = c.keyframes.clone().unwrap_or_default();
        for (f, sound_keys) in [(from_picture, false), (from_sound, true)] {
            let Some(f) = f else { continue };
            let mine = |n: &str| what.has_key(n) && matches!(n, "volume" | "pan") == sound_keys;
            keys.retain(|n, _| !mine(n));
            let ratio = length.as_secs_f64() / f.duration.as_secs_f64();
            for (n, list) in f.keyframes.iter().flatten().filter(|(n, l)| mine(n) && !l.is_empty()) {
                let fitted =
                    list.iter().map(|k| Keyframe { time: float_time(k.time.as_secs_f64() * ratio, rate), ..k.clone() });
                keys.insert(n.clone(), fitted.collect());
            }
        }
        c.keyframes = (!keys.is_empty()).then_some(keys);
        if what.effects && from_picture.is_some() {
            // What this kind of clip does not show would stay on it unseen.
            let none: &[&str] = match c.kind {
                ClipKind::Title => &finish::NOT_ON_TITLES,
                _ if p.media_of(t).is_some_and(|m| m.adjustment == Some(true)) => &finish::NOT_ON_ADJUSTMENTS,
                _ => &[],
            };
            none.iter().for_each(|part| finish::remove(&mut c, part));
        }
        if from_picture.is_some() && !crate::maps::has_picture(p, t) {
            *left += crate::maps::take_off(&mut c);
        }
    }
    // What came along follows what is there, never itself; what followed a mask that was replaced
    // does not take up the one in its place.
    for t in targets.iter().filter(|_| what.motion || what.effects || what.colour) {
        let Some(c) = next.clips.find(&t.id).cloned() else { continue };
        let bad = |g: &ClipId| p.clip(g).is_none() || crate::follow::comes_back(&next, &t.id, g);
        let bad: Vec<ClipId> = crate::follow::all_of(&c).iter().map(|f| f.1.clip.clone()).filter(bad).collect();
        if !bad.is_empty()
            && let Some(i) = next.clips.position(&t.id)
        {
            let mut c = next.clips.make_mut(i);
            crate::follow::rename(&mut c, |id| (!bad.contains(id)).then(|| id.clone()));
        }
        crate::follow::replaced(p, &mut next, &t.id);
    }
    commit(p, next, ctx)
}

/// Puts `from`'s look and anchor (either as chosen) on title `c`.
fn paste_style(c: &mut Clip, from: &Clip, what: Attributes) {
    let anchor = |k: &str| matches!(k, "x" | "y");
    // (A roll stays one: it has the text for it.)
    let taken = |k: &str| !super::titles::is_motion(k) && if anchor(k) { what.motion } else { what.title };
    let style = |c: &Clip| c.title_style.as_ref().and_then(|s| s.as_object()).cloned().unwrap_or_default();
    let mut next = style(c);
    next.retain(|k, _| !taken(k));
    next.extend(style(from).into_iter().filter(|(k, _)| taken(k)));
    c.title_style = (!next.is_empty()).then_some(serde_json::Value::Object(next));
}

/// `p` with `from`'s speed, direction or ramp on clip `id` (and its linked partners).
fn paste_speed(p: ValidProject, from: &Clip, id: &ClipId, ctx: Ctx) -> Result<ValidProject> {
    let mut now = p;
    let step = |now: &mut ValidProject, r: Outcome| -> Result<()> {
        if let Some(next) = r.map_err(|mut e| {
            if e.code == Code::Overlap {
                e.message = "The pasted speed makes a clip run into the one after it. Move that one away first, or leave Speed out.".into();
            }
            e
        })? {
            *now = next;
        }
        Ok(())
    };
    let ramped = now.clip(id).is_some_and(|c| c.ramp().is_some());
    match ramp_points(from) {
        Some(points) => {
            let plain = ClipPatch { reverse: Some(false), ..Default::default() };
            if now.clip(id).is_some_and(|c| c.is_reverse()) {
                let r = update_clip(&now, id, &plain, ctx);
                step(&mut now, r)?;
            }
            let Some(c) = now.clip(id) else { return Ok(now) };
            let plays = ramp_source(&points, from.duration.as_secs_f64());
            if plays <= 0.0 {
                return fail(Code::InvalidSpeed, "A freeze frame's speed cannot be pasted. Leave Speed out.");
            }
            // Stretched so that it plays this clip's source range.
            let k = source_delta(c, Time::ZERO, c.duration).as_secs_f64() / plays;
            let points: Vec<Point> = points.into_iter().map(|q| Point { time: q.time * k, ..q }).collect();
            let r = set_speed_ramp(&now, id, Some(points), false, ctx);
            step(&mut now, r)?;
        }
        None => {
            if ramped {
                let r = set_speed_ramp(&now, id, None, false, ctx);
                step(&mut now, r)?;
            }
            let r = retime(&now, id, from.speed(), from.is_reverse(), ctx);
            step(&mut now, r)?;
        }
    }
    Ok(now)
}

/// Gives clip `id` (and its linked partners) a constant speed and a direction. One edit.
pub fn retime(p: &ValidProject, id: &str, speed: f64, reverse: bool, ctx: Ctx) -> Outcome {
    let sped = set_clip_speed(p, id, speed, ctx)?;
    let now = sped.as_ref().unwrap_or(p);
    if now.clip(id).is_none_or(|c| c.is_reverse() == reverse) {
        return Ok(sped);
    }
    update_clip(now, id, &ClipPatch { reverse: Some(reverse), ..Default::default() }, ctx)
}
