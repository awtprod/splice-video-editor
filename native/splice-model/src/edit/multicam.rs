//! Switching a multicam clip's angle (`multicam.js` `switchAngle`): the edit a multicam viewer
//! makes when an angle is chosen.

use std::sync::Arc;

use super::ops::{Ctx, ensure_unblocked, split_clip_at};
use super::{Ids, commit};
use crate::error::{Code, Result, fail};
use crate::ids::{ClipId, LinkGroupId};
use crate::schema::{AudioMode, Clip, ClipKind, Clock, MediaKind, Project};
use crate::time::{TICKS_PER_SECOND, Time};
use crate::valid::ValidProject;

const E6: Time = Time::from_ticks(TICKS_PER_SECOND / 1_000_000);

/// What [`switch_angle`] did.
#[derive(Debug, Clone)]
pub struct AngleSwitch {
    /// The edited project.
    pub project: ValidProject,
    /// The clip now showing the angle (the right piece after a cut), to select.
    pub clip: ClipId,
    /// Whether the clip was cut at the playhead (otherwise its angle changed in place).
    pub cut: bool,
}

fn is_multicam_video(p: &Project, c: &Clip) -> bool {
    c.kind == ClipKind::Video && c.is_enabled() && p.media_of(c).is_some_and(|m| m.multicam.is_some())
}

/// The multicam clip the playhead is on: the selected one if it covers `t`, else the highest
/// multicam picture clip there (`activeMulticamClip`).
pub fn active_multicam_clip<'a>(p: &'a Project, selected: Option<&str>, t: Time) -> Option<&'a Arc<Clip>> {
    let covers = |c: &Clip| c.start <= t + E6 && t < c.end() - E6;
    if let Some(s) = selected.and_then(|id| p.clip(id))
        && is_multicam_video(p, s)
        && covers(s)
    {
        return Some(s);
    }
    p.clips.iter().filter(|c| is_multicam_video(p, c) && covers(c)).max_by_key(|c| c.track.index())
}

/// An angle's sound fade clock before a cut: the existing one, or the clip's whole length when
/// it has fades (`audioFadeClock`), so the fade envelope keeps its timing across the cut.
fn fade_clock(c: &Clip) -> Option<Clock> {
    if let Some(c) = &c.fade_clock {
        return Some(c.clone());
    }
    let fades = c.fade_in.is_some_and(|f| f != Time::ZERO) || c.fade_out.is_some_and(|f| f != Time::ZERO);
    fades.then(|| Clock { origin: Time::ZERO, rate: 1.0, duration: c.duration, extra: Default::default() })
}

/// Shows angle `angle` (0-based) from the playhead on: with `cut`, the multicam clip under the
/// playhead is cut there and the right piece shows the angle (its linked sound is cut too, and
/// follows the angle when the multicam's sound follows the picture); without `cut`, or with the
/// playhead within a frame of the clip's edges, the whole clip changes angle.
pub fn switch_angle(p: &ValidProject, angle: usize, cut: bool, ctx: Ctx, ids: &mut Ids) -> Result<Option<AngleSwitch>> {
    let Some(clip) = active_multicam_clip(p, ctx.selected, ctx.time) else {
        return fail(Code::Refused, "Park the playhead on a multicam clip to switch angles.");
    };
    let media = p.media_of(clip).expect("a multicam clip's media");
    let mc = media.multicam.as_ref().expect("multicam");
    let count = mc.angles.len();
    if angle >= count {
        return fail(
            Code::InvalidClipAngle,
            format!("Angle {} does not exist (this multicam has {count} angles).", angle + 1),
        );
    }
    let picture = p.media_by_id(&mc.angles[angle].media_id).is_some_and(|m| m.kind == MediaKind::Video);
    if !picture {
        return fail(Code::Refused, "Select a video angle to switch picture.");
    }
    if p.track_locked(&clip.kind, clip.track) {
        return fail(Code::TrackLocked, format!("Unlock video track {} before switching angles.", clip.track.index()));
    }
    let frame = p.frame_rate.frame();
    let snapped = p.frame_rate.frames(p.frame_rate.frame_round(ctx.time));
    let follow = mc.audio_mode == Some(AudioMode::Follow);
    let inside = snapped >= clip.start + frame - E6 && snapped <= clip.end() - frame + E6;
    let should_cut = cut && inside;
    let partner = clip.link_group.as_ref().and_then(|g| {
        p.clips.iter().find(|c| {
            c.id != clip.id
                && c.link_group.as_ref() == Some(g)
                && c.kind == ClipKind::Audio
                && c.media_id == clip.media_id
        })
    });
    if let Some(a) = partner
        && p.track_locked(&a.kind, a.track)
    {
        return fail(Code::TrackLocked, format!("Unlock audio track {} before switching angles.", a.track.index()));
    }
    ensure_unblocked(&ctx)?;
    let angle_u8 = angle as u8;
    let mut next = p.to_project();
    let index = |next: &Project, id: &ClipId| next.clips.position(id).expect("clip exists");
    let mut selected = clip.id.clone();
    if !should_cut {
        let i = index(&next, &clip.id);
        let mut now = next.clips.make_mut(i);
        now.multicam_angle = Some(angle_u8);
        crate::maps::let_go(p, clip, &mut now);
        drop(now);
        if let Some(a) = partner
            && follow
        {
            let i = index(&next, &a.id);
            next.clips.make_mut(i).multicam_angle = Some(angle_u8);
        }
    } else {
        let split = |next: &Project, original: &Clip, ids: &mut Ids| -> Result<(Clip, Clip)> {
            let mut left = original.clone();
            if let Some(c) = fade_clock(&left) {
                left.fade_clock = Some(c);
            }
            let Some(right) = split_clip_at(p, &mut left, snapped, next, ids)? else {
                return fail(Code::Refused, "The playhead is at the clip's edge.");
            };
            Ok((left, right))
        };
        let (left, mut right) = split(&next, clip, ids)?;
        right.multicam_angle = Some(angle_u8);
        crate::maps::let_go(p, clip, &mut right);
        let half = Time::from_ticks(frame.ticks() / 2);
        let spans = partner.filter(|a| a.start < snapped - half && a.end() > snapped + half);
        let i = index(&next, &clip.id);
        if let Some(a) = spans {
            let (mut a_left, mut a_right) = split(&next, a, ids)?;
            if follow {
                a_right.multicam_angle = Some(angle_u8);
            }
            let (lg, rg): (LinkGroupId, LinkGroupId) = (ids.fresh(), ids.fresh());
            let mut left = left;
            left.link_group = Some(lg.clone());
            a_left.link_group = Some(lg);
            right.link_group = Some(rg.clone());
            a_right.link_group = Some(rg);
            next.clips.set(i, Arc::new(left));
            let ai = index(&next, &a.id);
            next.clips.set(ai, Arc::new(a_left));
            selected = right.id.clone();
            next.clips.push(Arc::new(right));
            next.clips.push(Arc::new(a_right));
        } else {
            right.link_group = None;
            next.clips.set(i, Arc::new(left));
            selected = right.id.clone();
            next.clips.push(Arc::new(right));
        }
    }
    Ok(commit(p, next, ctx)?.map(|project| AngleSwitch { project, clip: selected, cut: should_cut }))
}

impl super::session::Editor {
    /// [`switch_angle`] at the playhead, as one undo step; the clip now showing the angle becomes
    /// the selection. Returns whether the clip was cut (`None`: nothing changed).
    pub fn switch_angle(&mut self, angle: usize, cut: bool) -> Result<Option<bool>> {
        let mut made = None;
        let changed = self.apply(|p, ctx, ids| {
            Ok(switch_angle(p, angle, cut, ctx, ids)?.map(|s| {
                made = Some((s.clip, s.cut));
                s.project
            }))
        })?;
        match made {
            Some((clip, was_cut)) if changed => {
                self.selected = Some(clip);
                Ok(Some(was_cut))
            }
            _ => Ok(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project() -> ValidProject {
        let json = serde_json::json!({"name": "s", "width": 64, "height": 36, "fps": 25,
            "media": [
                {"id": "a", "name": "a", "src": "/media/a.mov", "type": "video", "duration": 8, "audioChannels": 2},
                {"id": "b", "name": "b", "src": "/media/b.mov", "type": "video", "duration": 8, "audioChannels": 2},
                {"id": "s", "name": "s", "src": "/media/s.wav", "type": "audio", "duration": 8, "audioChannels": 2},
                {"id": "mc", "name": "MC", "src": "", "type": "video", "duration": 8,
                 "multicam": {"angles": [{"mediaId": "a"}, {"mediaId": "b"}, {"mediaId": "s"}], "audioMode": "follow"}}],
            "clips": [
                {"id": "v", "type": "video", "mediaId": "mc", "track": 1, "start": 0, "duration": 4, "in": 0, "linkGroup": "g", "embeddedAudio": false},
                {"id": "x", "type": "audio", "mediaId": "mc", "track": -1, "start": 0, "duration": 4, "in": 0, "linkGroup": "g"}]});
        crate::migrate::open_any(&json.to_string()).unwrap().valid().unwrap()
    }

    fn ctx(t: f64) -> Ctx<'static> {
        Ctx { time: Time::from_secs_f64(t).unwrap(), selected: None, linking: true, block: None }
    }

    #[test]
    fn a_cut_splits_picture_and_following_sound() {
        let p = project();
        let mut ids = Ids::counter("n");
        let s = switch_angle(&p, 1, true, ctx(1.0), &mut ids).unwrap().unwrap();
        assert!(s.cut);
        let clips: Vec<_> = s.project.clips.iter().collect();
        assert_eq!(clips.len(), 4);
        let right = s.project.clip(&s.clip).unwrap();
        assert_eq!((right.start.as_secs_f64(), right.multicam_angle), (1.0, Some(1)));
        assert!((right.source_in.as_secs_f64() - 1.0).abs() < 1e-9);
        let sound: Vec<_> = clips.iter().filter(|c| c.kind == ClipKind::Audio).collect();
        assert_eq!(sound.len(), 2);
        let later = sound.iter().find(|c| c.start.as_secs_f64() == 1.0).unwrap();
        assert_eq!(later.multicam_angle, Some(1));
        assert_eq!(later.link_group, right.link_group);
        let v = s.project.clip("v").unwrap();
        assert_eq!((v.duration.as_secs_f64(), v.multicam_angle), (1.0, None));
    }

    #[test]
    fn at_an_edge_or_without_a_cut_the_whole_clip_switches() {
        let p = project();
        let mut ids = Ids::counter("n");
        let s = switch_angle(&p, 1, true, ctx(0.0), &mut ids).unwrap().unwrap();
        assert!(!s.cut);
        assert_eq!(s.project.clips.len(), 2);
        assert!(s.project.clips.iter().all(|c| c.multicam_angle == Some(1)));
        let err = switch_angle(&p, 2, false, ctx(1.0), &mut ids).unwrap_err();
        assert!(err.to_string().contains("video angle"), "{err}");
        let err = switch_angle(&p, 5, false, ctx(1.0), &mut ids).unwrap_err();
        assert!(err.to_string().contains("does not exist"), "{err}");
        let err = switch_angle(&p, 1, false, ctx(6.0), &mut ids).unwrap_err();
        assert!(err.to_string().contains("Park the playhead"), "{err}");
    }

    #[test]
    fn a_switch_with_linked_automation_fades_and_a_transition_undoes_and_redoes_exactly() {
        let json = serde_json::json!({"name": "s", "width": 64, "height": 36, "fps": 25,
            "media": [
                {"id": "a", "name": "a", "src": "/media/a.mov", "type": "video", "duration": 8, "audioChannels": 2},
                {"id": "b", "name": "b", "src": "/media/b.mov", "type": "video", "duration": 8, "audioChannels": 2},
                {"id": "mc", "name": "MC", "src": "", "type": "video", "duration": 8,
                 "multicam": {"angles": [{"mediaId": "a"}, {"mediaId": "b"}], "audioMode": "follow"}}],
            "clips": [
                {"id": "pre", "type": "video", "mediaId": "a", "track": 1, "start": 0, "duration": 1, "in": 0},
                {"id": "v", "type": "video", "mediaId": "mc", "track": 1, "start": 1, "duration": 4, "in": 1, "linkGroup": "g",
                 "embeddedAudio": false, "transition": "dissolve", "transitionDuration": 0.4, "transitionBefore": 0.2,
                 "keyframes": {"opacity": [{"time": 0, "value": 100}, {"time": 4, "value": 20}]}},
                {"id": "x", "type": "audio", "mediaId": "mc", "track": -1, "start": 1, "duration": 4, "in": 1, "linkGroup": "g",
                 "fadeIn": 0.5, "fadeOut": 1, "keyframes": {"volume": [{"time": 0, "value": 100}, {"time": 4, "value": 50}]}}]});
        let p = crate::migrate::open_any(&json.to_string()).unwrap().valid().unwrap();
        let mut ed = super::super::session::Editor::new(p.clone());
        ed.time = Time::from_secs(3);
        assert_eq!(ed.switch_angle(1, true).unwrap(), Some(true));
        let switched = ed.project().clone();
        assert_eq!(switched.clips.len(), 5);
        let right = switched.clip(ed.selected.as_deref().unwrap()).unwrap();
        assert_eq!((right.start, right.multicam_angle), (Time::from_secs(3), Some(1)));
        // The sound's fades keep their timing across the cut (a fade clock on both pieces).
        let sound: Vec<_> = switched.clips.iter().filter(|c| c.kind == ClipKind::Audio).collect();
        assert!(sound.iter().all(|c| c.fade_clock.is_some()), "{sound:?}");
        assert_eq!(sound.iter().filter(|c| c.multicam_angle == Some(1)).count(), 1);
        // The left piece keeps the dissolve from the clip before; the right piece starts on a cut.
        let left = switched.clip("v").unwrap();
        assert_eq!(left.transition_kind(), crate::schema::Transition::Dissolve);
        assert_eq!(right.transition_kind(), crate::schema::Transition::None);
        assert!(ed.undo());
        assert_eq!(**ed.project(), *p, "undo restores the project exactly");
        assert!(ed.redo());
        assert_eq!(**ed.project(), *switched, "redo restores the switch exactly");
    }
}
