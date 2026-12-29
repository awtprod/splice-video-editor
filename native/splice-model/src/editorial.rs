//! Multicam clips as the plain clips they play (`render_movie._expand_editorial_clips`, step 1).
//!
//! A multicam media item holds up to nine angles, each a media item placed at an `offset` in the
//! multicam clip's own time, from its `in` point, for its `duration` (absent: its media's). A
//! timeline clip of a multicam item shows angle `multicamAngle` and is heard according to the
//! multicam's `audioMode` (or the clip's `multicamAudioAngle`). Both the render engine and the
//! mixer play such a clip as the reference export does: as plain clips of the angles' media,
//! cut to the part of each angle the clip covers, with the clip's keyframes, retimed fades and
//! transitions carried over to that part.
//!
//! What this gives, for each multicam clip:
//!
//! - **Picture**: one clip of the angle on screen, on the clip's track, with the clip's id.
//!   It keeps its camera sound when the multicam follows the picture (`follow`, no override);
//!   otherwise its embedded sound is off and the sound comes from the next item.
//! - **Sound**: one sound clip per heard angle (`camera1`: angle 1; `fixed`: `audioAngle`;
//!   `follow`: the angle on screen; `all`: every angle; a clip's `multicamAudioAngle` wins), on
//!   sound track 64, id `<clip>-mca<angle>`. A sound clip of a multicam item becomes the heard
//!   angles' sound on its own track. These clips are *optional*: an angle without a sound stream
//!   is silence, not an error ([`Expanded::optional_audio`]).
//! - Where an angle does not cover the clip (it starts later or ends earlier), the clip is
//!   shorter or absent: black and silence there. The timeline's length is the original's.
//!
//! Subclips are not expanded here: the engine and the mixer follow subclip parents themselves.

use std::collections::HashSet;
use std::sync::Arc;

use crate::edit::curves::clip_keyframe_window;
use crate::ids::ClipId;
use crate::schema::{AudioMode, Clip, ClipKind, Clock, Media, Project, TrackRef, Transition};
use crate::time::{TICKS_PER_SECOND, Time};

/// The reference's float tolerance (`1e-6` seconds).
const E6: Time = Time::from_ticks(TICKS_PER_SECOND / 1_000_000);
/// A transition's default length.
const DEFAULT_TRANSITION: Time = Time::from_ticks(TICKS_PER_SECOND / 2);
/// The sound track multicam camera sound plays on (the reference's `-64`).
pub const MULTICAM_SOUND_TRACK: i64 = 64;

/// The refusal for a speed ramp on a multicam clip (the reference's `MULTICAM_RAMP`).
pub const MULTICAM_RAMP: &str = crate::validate::features::MULTICAM_RAMP;

/// A sequence's clips with every multicam clip replaced by the clips it plays.
#[derive(Debug, Clone)]
pub struct Expanded {
    /// The clips, in the original order (a multicam clip's made clips where it was).
    pub clips: Vec<Arc<Clip>>,
    /// Sound clips made from angles: silence, not an error, when the angle's media has no sound.
    pub optional_audio: HashSet<ClipId>,
    /// For each made clip, the multicam clip it came from (made id → original id).
    pub origin: Vec<(ClipId, ClipId)>,
}

impl Expanded {
    /// The multicam clip a made clip came from.
    pub fn original_of(&self, id: &str) -> Option<&ClipId> {
        self.origin.iter().find(|(made, _)| &**made == id).map(|(_, o)| o)
    }
}

/// Whether a media item is a multicam clip.
pub fn is_multicam(media: &Media) -> bool {
    media.multicam.as_ref().is_some_and(|m| !m.angles.is_empty())
}

/// Whether any clip of `project` plays a multicam item.
pub fn has_multicam(project: &Project) -> bool {
    project.media.iter().any(|m| m.multicam.is_some())
        && project
            .clips
            .iter()
            .any(|c| c.kind != ClipKind::Title && project.media_of(c).is_some_and(|m| m.multicam.is_some()))
}

/// The angles of a multicam item a clip shows (`multicamAngle`, default 0) and hears.
pub struct AngleChoice {
    /// The angle on screen.
    pub picture: usize,
    /// The angles heard.
    pub sound: Vec<usize>,
    /// The picture clip carries its camera sound itself (`follow`, no override).
    pub picture_has_sound: bool,
}

/// Which angles a clip of a multicam item shows and hears, with the reference's refusals.
pub fn angles_of(clip: &Clip, media: &Media) -> Result<AngleChoice, String> {
    let Some(mc) = media.multicam.as_ref() else { return Err("Not a multicam clip".into()) };
    let count = mc.angles.len();
    if !(1..=9).contains(&count) {
        return Err("Invalid multicam clip: must have between 1 and 9 angles".into());
    }
    let picture = clip.multicam_angle.map_or(0, usize::from);
    if picture >= count {
        return Err(format!("Invalid multicam angle index: {picture}"));
    }
    let mode = mc.audio_mode.clone().unwrap_or(AudioMode::Camera1);
    let fixed = mc.audio_angle.map_or(0, usize::from);
    if fixed >= count {
        return Err(format!("Invalid multicam audio angle index: {fixed}"));
    }
    let sound = if let Some(o) = clip.multicam_audio_angle {
        let o = usize::from(o);
        if o >= count {
            return Err(format!("Invalid multicam clip audio angle index: {o}"));
        }
        vec![o]
    } else {
        match mode {
            AudioMode::Follow => vec![picture],
            AudioMode::Camera1 => vec![0],
            AudioMode::Fixed => vec![fixed],
            AudioMode::All => (0..count).collect(),
            AudioMode::Other(other) => return Err(format!("Invalid multicam audio mode: {other}")),
        }
    };
    let picture_has_sound = mode == AudioMode::Follow && clip.multicam_audio_angle.is_none();
    Ok(AngleChoice { picture, sound, picture_has_sound })
}

/// Where one angle of a multicam item lies in the multicam's time.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AngleSpan {
    /// The angle's start in multicam time.
    pub offset: Time,
    /// The angle's first source time.
    pub source_in: Time,
    /// Its length (`None`: unlimited).
    pub duration: Option<Time>,
}

impl AngleSpan {
    /// The angle's source time at multicam time `t`, if the angle covers it.
    pub fn source_at(&self, t: Time) -> Option<Time> {
        let inside = t >= self.offset - E6 && self.duration.is_none_or(|d| t < self.offset + d - E6);
        inside.then(|| (t - self.offset + self.source_in).max(Time::ZERO))
    }
}

/// Angle `index` of a multicam item: its media and span.
pub fn angle<'a>(project: &'a Project, media: &Media, index: usize) -> Result<(&'a Arc<Media>, AngleSpan), String> {
    let mc = media.multicam.as_ref().ok_or("Not a multicam clip")?;
    let a = mc.angles.get(index).ok_or_else(|| format!("Invalid multicam angle index: {index}"))?;
    let item = project.media_by_id(&a.media_id).ok_or("Multicam angle references missing media")?;
    if item.multicam.is_some() {
        return Err("Nested multicam clips inside multicam angles are unsupported".into());
    }
    let offset = a.offset.unwrap_or(Time::ZERO);
    let source_in = a.source_in.unwrap_or(Time::ZERO);
    if offset < Time::ZERO || source_in < Time::ZERO {
        return Err("Invalid multicam angle entry".into());
    }
    let duration = a.duration.filter(|d| *d != Time::ZERO).or((item.duration > Time::ZERO).then_some(item.duration));
    Ok((item, AngleSpan { offset, source_in, duration }))
}

fn scale(t: Time, factor: f64) -> Time {
    if factor == 1.0 { t } else { t.mul_f64(factor).unwrap_or(Time::MAX) }
}

fn unscale(t: Time, factor: f64) -> Time {
    if factor == 1.0 { t } else { t.div_f64(factor).unwrap_or(Time::MAX) }
}

/// `angle_clip`: the part of `base` (a clip of a multicam item) that angle `span` covers, as a
/// plain clip of `angle_media`. `None` when the angle does not cover the clip.
#[allow(clippy::too_many_arguments)]
fn angle_clip(
    base: &Clip,
    angle_media: &Media,
    span: AngleSpan,
    kind: ClipKind,
    track: TrackRef,
    embedded_audio: Option<bool>,
    suffix: &str,
    rate: crate::FrameRate,
) -> Result<Option<Clip>, String> {
    if base.ramp().is_some() {
        return Err(MULTICAM_RAMP.into());
    }
    let speed = base.speed();
    let mc_in = base.source_in;
    let mc_dur = base.duration;
    let mc_start = base.start;
    let mc_span = scale(mc_dur, speed);
    let ov_start = mc_in.max(span.offset);
    let ov_end = match span.duration {
        Some(d) => (mc_in + mc_span).min(span.offset + d),
        None => mc_in + mc_span,
    };
    if ov_end <= ov_start + E6 {
        return Ok(None);
    }
    let mut out = base.clone();
    out.id = ClipId::from(format!("{}{suffix}", base.id));
    out.kind = kind.clone();
    out.track = track;
    out.media_id = Some(angle_media.id.clone());
    out.start = if base.is_reverse() {
        mc_start + unscale(mc_in + mc_span - ov_end, speed)
    } else {
        mc_start + unscale(ov_start - mc_in, speed)
    };
    out.duration = unscale(ov_end - ov_start, speed);
    let head = out.start - mc_start;
    if head > E6 || out.duration < mc_dur - E6 {
        if let Some(keys) = &base.keyframes {
            out.keyframes = Some(clip_keyframe_window(keys, head, head + out.duration, rate));
        }
        let advance = |c: &Clock| Clock { origin: c.origin + scale(head, c.rate), ..c.clone() };
        out.picture_dip = base.picture_dip.as_ref().map(advance);
        out.fade_clock = match &base.fade_clock {
            Some(c) => Some(advance(c)),
            None if base.fade_in.is_some_and(|f| f != Time::ZERO) || base.fade_out.is_some_and(|f| f != Time::ZERO) => {
                Some(Clock { origin: head, rate: 1.0, duration: mc_dur, extra: Default::default() })
            }
            None => None,
        };
        let transition = base.transition_kind();
        if matches!(transition, Transition::Fade | Transition::Wipe | Transition::Dissolve) {
            let before = base.transition_before.unwrap_or(Time::ZERO);
            let span_t = (mc_dur + before).min(base.transition_duration.unwrap_or(DEFAULT_TRANSITION));
            let dip = transition == Transition::Fade;
            if head >= span_t - before || (dip && (head > Time::ZERO || out.duration < span_t - before)) {
                if dip && head < span_t - before && out.picture_dip.is_none() {
                    out.picture_dip = Some(if kind == ClipKind::Audio {
                        Clock { origin: head + before, rate: 1.0, duration: span_t, extra: Default::default() }
                    } else {
                        Clock { origin: head, rate: 1.0, duration: span_t - before, extra: Default::default() }
                    });
                }
                out.transition = Some(Transition::None);
                out.transition_before = None;
                out.transition_duration = None;
                out.transition_clock = None;
                crate::transition::clear(&mut out);
            } else if head > Time::ZERO || out.duration < span_t - before {
                let lead = if head > Time::ZERO { Time::ZERO } else { before };
                let (origin, duration) = match &base.transition_clock {
                    Some(c) => (c.origin, c.duration),
                    None => (Time::ZERO, span_t),
                };
                out.transition_before = Some(lead);
                out.transition_duration = Some((span_t - before - head).min(out.duration) + lead);
                out.transition_clock = Some(Clock {
                    origin: origin + before + head - lead,
                    rate: 1.0,
                    duration,
                    extra: Default::default(),
                });
            }
        }
    }
    out.source_in = span.source_in + (ov_start - span.offset);
    out.multicam_angle = None;
    out.multicam_audio_angle = None;
    if embedded_audio.is_some() {
        out.embedded_audio = embedded_audio;
    }
    Ok(Some(out))
}

/// Every clip of `project` with its multicam clips expanded; `None` when there are none.
/// Errors carry the reference's messages (an angle index out of range, a speed ramp, ...).
pub fn expand_multicam(project: &Project) -> Result<Option<Expanded>, String> {
    if !has_multicam(project) {
        return Ok(None);
    }
    let rate = project.frame_rate;
    let sound_track = TrackRef::audio(MULTICAM_SOUND_TRACK).expect("track 64 exists");
    let mut out =
        Expanded { clips: Vec::with_capacity(project.clips.len()), optional_audio: HashSet::new(), origin: Vec::new() };
    for clip in project.clips.iter() {
        let media = if clip.kind == ClipKind::Title { None } else { project.media_of(clip) };
        let Some(media) = media.filter(|m| m.multicam.is_some()) else {
            out.clips.push(clip.clone());
            continue;
        };
        let choice = angles_of(clip, media)?;
        let mut push = |made: Clip, optional: bool| {
            if optional {
                out.optional_audio.insert(made.id.clone());
            }
            out.origin.push((made.id.clone(), clip.id.clone()));
            out.clips.push(Arc::new(made));
        };
        match clip.kind {
            ClipKind::Video => {
                let (item, span) = angle(project, media, choice.picture)?;
                let sound_here = clip.embedded_audio != Some(false) && choice.picture_has_sound;
                let embedded = if sound_here { None } else { Some(false) };
                if let Some(v) = angle_clip(clip, item, span, ClipKind::Video, clip.track, embedded, "", rate)? {
                    push(v, false);
                }
                if clip.embedded_audio != Some(false) && !choice.picture_has_sound {
                    for &i in &choice.sound {
                        let (item, span) = angle(project, media, i)?;
                        let suffix = format!("-mca{i}");
                        if let Some(a) =
                            angle_clip(clip, item, span, ClipKind::Audio, sound_track, None, &suffix, rate)?
                        {
                            push(a, true);
                        }
                    }
                }
            }
            ClipKind::Audio => {
                let many = choice.sound.len() > 1;
                for &i in &choice.sound {
                    let (item, span) = angle(project, media, i)?;
                    let suffix = if many { format!("-mca{i}") } else { String::new() };
                    if let Some(a) = angle_clip(clip, item, span, ClipKind::Audio, clip.track, None, &suffix, rate)? {
                        push(a, true);
                    }
                }
            }
            _ => out.clips.push(clip.clone()),
        }
    }
    Ok(Some(out))
}

/// `project` with its multicam clips expanded (a copy), and the optional sound clips; `None`
/// when it has none.
pub fn expanded_project(project: &Project) -> Result<Option<(Project, HashSet<ClipId>)>, String> {
    let Some(e) = expand_multicam(project)? else { return Ok(None) };
    let mut p = project.clone();
    p.clips = crate::clips::Clips::from_vec(e.clips);
    Ok(Some((p, e.optional_audio)))
}

/// A subclip's root media and the offset of its source times in the root
/// (`render_movie._resolve_subclip`): the subclip in points of every generation added up.
pub fn subclip_root<'a>(project: &'a Project, media: &'a Arc<Media>) -> Result<(&'a Arc<Media>, Time), String> {
    let mut current = media;
    let mut offset = Time::ZERO;
    let mut seen: Vec<&str> = Vec::new();
    while let Some(parent) = current.parent_media_id.as_deref().filter(|p| !p.is_empty()) {
        if seen.contains(&current.id.as_str()) {
            return Err("Circular subclip reference".into());
        }
        seen.push(&current.id);
        let sub_in = current.subclip_in.unwrap_or(Time::ZERO);
        if let Some(out) = current.subclip_out
            && out <= sub_in
        {
            return Err("Subclip out point must be after its in point".into());
        }
        offset += sub_in;
        current = project.media_by_id(parent).ok_or("Subclip references missing parent media")?;
    }
    Ok((current, offset))
}

/// Whether what `clip` plays is a nested sequence: itself, as a subclip of one, or as the angles it hears.
pub fn plays_sequence(project: &Project, clip: &Clip) -> bool {
    let nested = |m: &Arc<Media>| subclip_root(project, m).is_ok_and(|(root, _)| root.nested_project.is_some());
    let Some(media) = project.media_of(clip) else { return false };
    if !is_multicam(media) {
        return nested(media);
    }
    let hears = angles_of(clip, media).map(|a| a.sound).unwrap_or_default();
    !hears.is_empty() && hears.iter().all(|i| angle(project, media, *i).is_ok_and(|(m, _)| nested(m)))
}

/// A clip of a subclip as a clip of the subclip's root media, its In point moved by the
/// subclip's offset (`resolve_subclip_source`); other clips unchanged.
pub fn resolve_subclip_clip(project: &Project, clip: &Arc<Clip>) -> Result<Arc<Clip>, String> {
    if clip.kind == ClipKind::Title {
        return Ok(clip.clone());
    }
    let Some(media) = project.media_of(clip).filter(|m| m.parent_media_id.is_some()) else { return Ok(clip.clone()) };
    let (root, offset) = subclip_root(project, media)?;
    let mut c = (**clip).clone();
    c.media_id = Some(root.id.clone());
    c.source_in += offset;
    Ok(Arc::new(c))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(json: serde_json::Value) -> Project {
        crate::migrate::open_any(&json.to_string()).expect("opens").project
    }

    fn secs(t: Time) -> f64 {
        t.as_secs_f64()
    }

    fn cams(extra: serde_json::Value) -> serde_json::Value {
        let mut media = vec![];
        for id in ["red", "green", "blue"] {
            media.push(serde_json::json!({"id": id, "name": id, "src": format!("/media/{id}.mov"), "type": "video", "duration": 8.0, "audioChannels": 2}));
        }
        media.push(extra);
        serde_json::Value::Array(media)
    }

    #[test]
    fn follow_cuts_play_each_angle_with_its_own_sound() {
        let mc = serde_json::json!({"id": "mc", "name": "MC", "src": "", "type": "video", "duration": 8.0,
            "multicam": {"angles": [{"mediaId": "red"}, {"mediaId": "green"}, {"mediaId": "blue"}], "audioMode": "follow"}});
        let p = project(
            serde_json::json!({"name": "s", "width": 64, "height": 36, "fps": 25, "media": cams(mc), "clips": [
            {"id": "s1", "type": "video", "mediaId": "mc", "track": 1, "start": 0, "duration": 0.8, "in": 0, "multicamAngle": 0},
            {"id": "s2", "type": "video", "mediaId": "mc", "track": 1, "start": 0.8, "duration": 0.8, "in": 0.8, "multicamAngle": 1}]}),
        );
        let e = expand_multicam(&p).unwrap().unwrap();
        assert_eq!(e.clips.len(), 2);
        assert_eq!(e.clips[1].media_id.as_deref(), Some("green"));
        assert_eq!(e.clips[1].embedded_audio, None);
        assert!((secs(e.clips[1].source_in) - 0.8).abs() < 1e-9);
        assert!(e.optional_audio.is_empty());
    }

    #[test]
    fn camera1_sound_is_a_separate_optional_clip_and_late_angles_shorten() {
        let mc = serde_json::json!({"id": "mc", "name": "MC", "src": "", "type": "video", "duration": 8.0,
            "multicam": {"angles": [{"mediaId": "red", "offset": 0, "duration": 2}, {"mediaId": "blue", "offset": 0.4}], "audioMode": "camera1"}});
        let p = project(
            serde_json::json!({"name": "s", "width": 64, "height": 36, "fps": 25, "media": cams(mc), "clips": [
            {"id": "c", "type": "video", "mediaId": "mc", "track": 1, "start": 1, "duration": 3, "in": 0, "multicamAngle": 1}]}),
        );
        let e = expand_multicam(&p).unwrap().unwrap();
        let v = &e.clips[0];
        assert_eq!(v.media_id.as_deref(), Some("blue"));
        assert_eq!(v.embedded_audio, Some(false));
        assert!(
            (secs(v.start) - 1.4).abs() < 1e-9 && (secs(v.duration) - 2.6).abs() < 1e-9 && secs(v.source_in) == 0.0
        );
        let a = &e.clips[1];
        assert_eq!((&*a.id, a.kind.clone(), a.track.signed()), ("c-mca0", ClipKind::Audio, -64));
        assert!((secs(a.duration) - 2.0).abs() < 1e-9);
        assert!(e.optional_audio.contains(&a.id));
        assert_eq!(e.original_of("c-mca0").map(|c| &**c), Some("c"));
    }

    #[test]
    fn a_window_advances_the_clocks_and_slices_keyframes() {
        // The reference's test_angle_window_advances_existing_effect_clocks.
        let mc = serde_json::json!({"id": "mc", "name": "MC", "src": "", "type": "video", "duration": 4,
            "multicam": {"angles": [{"mediaId": "green", "offset": 1, "duration": 2}], "audioMode": "follow"}});
        let p = project(
            serde_json::json!({"name": "s", "width": 64, "height": 36, "fps": 25, "media": cams(mc), "clips": [
            {"id": "camera", "type": "video", "mediaId": "mc", "track": 1, "start": 0, "duration": 4, "in": 0, "reverse": true,
             "fadeOut": 3, "pictureDip": {"origin": 3, "rate": -0.5, "duration": 4},
             "fadeClock": {"origin": 1, "rate": 0.5, "duration": 5},
             "keyframes": {"x": [{"time": 0, "value": -40}, {"time": 4, "value": 40}]}}]}),
        );
        let e = expand_multicam(&p).unwrap().unwrap();
        let c = &e.clips[0];
        let dip = c.picture_dip.as_ref().unwrap();
        assert_eq!((secs(dip.origin), dip.rate, secs(dip.duration)), (2.5, -0.5, 4.0));
        let fade = c.fade_clock.as_ref().unwrap();
        assert_eq!((secs(fade.origin), fade.rate, secs(fade.duration)), (1.5, 0.5, 5.0));
        let x = &c.keyframes.as_ref().unwrap()["x"];
        let pts: Vec<(f64, f64)> = x.iter().map(|k| (secs(k.time), k.value)).collect();
        assert_eq!(pts, vec![(0.0, -20.0), (2.0, 20.0)]);
        assert_eq!(c.fade_out.map(secs), Some(3.0));
    }

    #[test]
    fn refusals_carry_the_reference_messages() {
        let mc = serde_json::json!({"id": "mc", "name": "MC", "src": "", "type": "video", "duration": 4,
            "multicam": {"angles": [{"mediaId": "green"}, {"mediaId": "red"}]}});
        let p = project(
            serde_json::json!({"name": "s", "width": 64, "height": 36, "fps": 25, "media": cams(mc), "clips": [
            {"id": "c", "type": "video", "mediaId": "mc", "track": 1, "start": 0, "duration": 1, "in": 0, "multicamAngle": 5}]}),
        );
        assert!(expand_multicam(&p).unwrap_err().contains("angle index"));
    }
}
