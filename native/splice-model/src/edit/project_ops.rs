//! Operations the native application needs that the reference performs outside `Editor`'s edit
//! gate (the media pool, bins, track mixing and counts) or through the inspector's own writes
//! (a clip's name, opacity and transform). Each goes through [`commit`] (or the header check for
//! header-only changes), so it is validated like every other edit and is one undo step.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use super::commit;
use super::ops::{Ctx, Outcome, ensure_unblocked};
use crate::error::{Code, Result, fail};
use crate::ids::{ClipId, MediaId};
use crate::input_color::{asks, set_ask};
use crate::schema::{
    AudioFx, AudioTransition, AutomationPoint, ChannelMap, Clip, ClipKind, Media, Project, TrackAutomation,
    TrackCounts, TrackKind, TrackMix, TrackRef, Transform,
};
use crate::time::Time;
use crate::valid::ValidProject;

/// The largest track count the project format allows per kind (`trackCounts`, 1-64).
pub const MAX_TRACK_COUNT: u32 = 64;

fn header_only(before: &ValidProject, next: Project, ctx: Ctx) -> Outcome {
    ensure_unblocked(&ctx)?;
    super::checks::validate_header(&next)?;
    if super::checks::header_eq(before, &next) {
        return Ok(None);
    }
    Ok(Some(ValidProject::checked_edit(next)))
}

/// Add media items to the pool (an import). Items whose id is already in the pool are refused;
/// an empty list changes nothing.
pub fn add_media(p: &ValidProject, items: Vec<Media>, ctx: Ctx) -> Outcome {
    if items.is_empty() {
        return Ok(None);
    }
    for (i, item) in items.iter().enumerate() {
        if p.media_by_id(&item.id).is_some() || items[..i].iter().any(|o| o.id == item.id) {
            return fail(Code::InvalidMedia, format!("Media id {} is already in the project.", item.id.as_str()));
        }
    }
    ensure_unblocked(&ctx)?;
    let mut next = p.to_project();
    next.media.extend(items.into_iter().map(Arc::new));
    commit(p, next, ctx)
}

/// Remove media items that no clip of the sequence names ([`super::uses`]). A used item is refused,
/// naming it. (A nested sequence holds copies of its own: nothing of it is lost.)
pub fn remove_media(p: &ValidProject, ids: &[MediaId], ctx: Ctx) -> Outcome {
    for id in ids {
        if let Some(item) = p.media_by_id(id) {
            let users = || p.clips.iter().filter(|c| super::uses::named_by(c).any(|m| m == id));
            if users().any(|c| c.media_id.as_ref() == Some(id)) {
                return fail(Code::Refused, format!("{} is used in the timeline; delete its clips first.", item.name));
            }
            if let Some(c) = users().next() {
                let at = p.timecode().label(c.start);
                let why = format!("{} is the picture of the wipe at {at}; give that another one first.", item.name);
                return fail(Code::Refused, why);
            }
            if p.media.iter().any(|m| m.parent_media_id.as_ref() == Some(id)) {
                return fail(Code::Refused, format!("{} has subclips; delete them first.", item.name));
            }
        }
    }
    ensure_unblocked(&ctx)?;
    let mut next = p.to_project();
    let before = next.media.len();
    next.media.retain(|m| !ids.contains(&m.id));
    if next.media.len() == before {
        return Ok(None);
    }
    commit(p, next, ctx)
}

/// A change to a media item's pool fields: `Some` fields are set (`Some(None)` clears).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MediaPatch {
    /// A new file (relinking). Also clears `offline`.
    pub src: Option<String>,
    /// Offline (the file is missing).
    pub offline: Option<bool>,
    /// The bin it is filed in.
    pub bin: Option<Option<String>>,
    /// The decoder's colour-matrix override (`bt601`, `bt709`, ...).
    pub color_matrix: Option<Option<String>>,
    /// Display name.
    pub name: Option<String>,
    /// The source monitor's In and Out for this item (`sourceMarks`), source seconds; `Some(None)`
    /// clears them. In must come before Out, and neither may pass the item's length.
    pub source_marks: Option<Option<crate::schema::SourceMarks>>,
}

/// A media item's input slot as an edit sets it.
#[derive(Debug, Clone, PartialEq)]
pub enum MediaInput {
    /// Read as the file is tagged.
    Clear,
    /// What the file names, which is not known yet ([`crate::input_color::ASK`]).
    Ask,
    /// A technical LUT.
    Lut(Arc<crate::schema::Lut>),
    /// An input colour.
    Color(crate::input_color::InputColor),
}

/// Whether an item can have an input colour or LUT of its own: a picture file. Sound has no
/// picture, camera RAW has its own settings, a sequence or multicam clip takes its sources'.
pub fn takes_input(m: &Media) -> bool {
    m.kind == crate::schema::MediaKind::Video
        && m.nested_project.is_none()
        && m.multicam.is_none()
        && m.adjustment != Some(true)
        && m.native_generator.is_none()
        && m.raw != Some(true)
}

/// Change media items' pool fields (relink, file into a bin, colour override, rename).
pub fn update_media(p: &ValidProject, ids: &[MediaId], patch: &MediaPatch, ctx: Ctx) -> Outcome {
    if let Some(Some(bin)) = &patch.bin
        && !p.bins.iter().flatten().any(|b| b == bin)
    {
        return fail(Code::InvalidBins, format!("There is no bin named {bin}."));
    }
    if let Some(Some(marks)) = &patch.source_marks {
        for item in p.media.iter().filter(|m| ids.contains(&m.id)) {
            let limit = (item.duration > crate::time::Time::ZERO && item.still != Some(true)).then_some(item.duration);
            let bad = |t: Option<crate::time::Time>| {
                t.is_some_and(|t| t < crate::time::Time::ZERO || limit.is_some_and(|l| t > l))
            };
            if bad(marks.mark_in) || bad(marks.mark_out) {
                return fail(Code::InvalidMedia, format!("The marks of {} must lie inside its length.", item.name));
            }
            if let (Some(i), Some(o)) = (marks.mark_in, marks.mark_out)
                && o <= i
            {
                return fail(Code::InvalidMedia, format!("The Out mark of {} must come after its In mark.", item.name));
            }
        }
    }
    if patch.name.as_deref().is_some_and(|n| n.trim().is_empty()) {
        return fail(Code::InvalidMedia, "A media item needs a name.");
    }
    ensure_unblocked(&ctx)?;
    let mut next = p.to_project();
    let mut changed = false;
    // The old file of each item relinked: the copies in nests that name it are relinked too.
    let relinks: Vec<Relink> = match &patch.src {
        Some(src) => ids.iter().filter_map(|id| Some((id.clone(), source_of(&next, id)?, src.clone()))).collect(),
        None => Vec::new(),
    };
    for item in next.media.iter_mut().filter(|m| ids.contains(&m.id)) {
        let mut m = (**item).clone();
        if let Some(src) = &patch.src {
            relink(&mut m, src);
        }
        if let Some(offline) = patch.offline {
            m.offline = offline.then_some(true);
        }
        if let Some(bin) = &patch.bin {
            m.bin = bin.clone();
        }
        if let Some(matrix) = &patch.color_matrix {
            m.color_matrix = matrix.clone();
        }
        if let Some(marks) = &patch.source_marks {
            m.source_marks =
                marks.clone().filter(|k| k.mark_in.is_some() || k.mark_out.is_some() || !k.extra.is_empty());
        }
        if let Some(name) = &patch.name {
            m.name = name.trim().to_owned();
        }
        if m != **item {
            *item = Arc::new(m);
            changed = true;
        }
    }
    for item in next.media.iter_mut() {
        changed |= relink_nested(item, &relinks);
    }
    if !changed {
        return Ok(None);
    }
    commit(p, next, ctx)
}

/// What a media item names now: `src` is the file chosen, and what the old file said of itself
/// goes (the new one is to be asked; a chosen colour stays, with the new file's own range).
fn relink(m: &mut Media, src: &str) {
    if m.input_color.as_ref().is_some_and(|c| c.detected) {
        m.input_color = None;
        set_ask(m, true);
    }
    if let Some(c) = &mut m.input_color {
        c.full_range = false;
    }
    m.src = src.to_owned();
    // The chosen file is the original now: a lost one still named would make it that
    // one's proxy, and be played instead of it once found again.
    if let Some(original) = &mut m.original_src {
        original.clone_from(&m.src);
    }
    m.path = None;
    m.offline = None;
}

/// The file item `id` names: the pool's, else that of its first copy inside a nest (an item made
/// while a nest was open lives only there).
fn source_of(p: &Project, id: &MediaId) -> Option<String> {
    fn find(p: &Project, id: &MediaId) -> Option<String> {
        p.media
            .iter()
            .find(|m| m.id == *id)
            .map(|m| m.src.clone())
            .or_else(|| p.media.iter().filter_map(|m| m.nested_project.as_deref()).find_map(|n| find(n, id)))
    }
    find(p, id)
}

/// An item relinked: its id, the file it named and the one it names now.
type Relink = (MediaId, String, String);

/// `m` relinked when it is a copy of one of the `relinks` items that names the old file.
fn relinked_copy(m: &Media, relinks: &[Relink]) -> Option<Media> {
    let (_, _, src) = relinks.iter().find(|(id, old, _)| m.id == *id && m.src == *old)?;
    let mut m = m.clone();
    relink(&mut m, src);
    Some(m)
}

/// The items relinked between two states of a nest are relinked in `around`, the sequence that
/// holds it, too: stepping out of a nest is the edit that takes its relinks along (and undoing
/// one inside, before that, leaves nothing behind outside).
pub(super) fn carry_relinks(around: &mut Project, before: &Project, now: &Project) {
    fn files<'a>(p: &'a Project, out: &mut HashMap<&'a MediaId, &'a str>) {
        for m in &p.media {
            if !m.src.is_empty() {
                out.entry(&m.id).or_insert(&m.src);
            }
            if let Some(n) = m.nested_project.as_deref() {
                files(n, out);
            }
        }
    }
    let (mut old, mut new) = (HashMap::new(), HashMap::new());
    files(before, &mut old);
    files(now, &mut new);
    let relinks: Vec<Relink> = old
        .into_iter()
        .filter_map(|(id, was)| Some((id, was, *new.get(id)?)))
        .filter(|(_, was, is)| was != is)
        .map(|(id, was, is)| (id.clone(), was.to_owned(), is.to_owned()))
        .collect();
    if relinks.is_empty() {
        return;
    }
    for item in around.media.iter_mut() {
        if let Some(m) = relinked_copy(item, &relinks) {
            *item = Arc::new(m);
        }
        relink_nested(item, &relinks);
    }
}

/// [`relink`] on the copies, in the sequence nested in `item` and in those inside it, of the
/// `relinks` items: a copy that names another file is left alone.
fn relink_nested(item: &mut Arc<Media>, relinks: &[Relink]) -> bool {
    if relinks.is_empty() || item.nested_project.is_none() {
        return false;
    }
    let mut copy = item.clone();
    let mut changed = false;
    for m in Arc::make_mut(&mut copy).nested_project.iter_mut().flat_map(|n| &mut n.media) {
        if let Some(new) = relinked_copy(m, relinks) {
            *m = Arc::new(new);
            changed = true;
        }
        changed |= relink_nested(m, relinks);
    }
    if changed {
        *item = copy;
    }
    changed
}

/// Sets what sits in the input slot of media items, all in one step. An item holds an input
/// colour or a LUT, never both: setting one takes the other's place. The copies of an item that
/// nested sequences hold are set with it: a file's colour is the file's, wherever it is cut.
pub fn set_media_inputs(p: &ValidProject, inputs: &[(MediaId, MediaInput)], ctx: Ctx) -> Outcome {
    ensure_unblocked(&ctx)?;
    let mut next = p.to_project();
    let mut changed = false;
    for item in next.media.iter_mut() {
        let Some((_, input)) = inputs.iter().find(|(id, _)| *id == item.id) else { continue };
        if *input != MediaInput::Clear && !takes_input(item) {
            let why = format!("{} is not a picture file with a colour of its own.", item.name);
            return fail(Code::InvalidMedia, why);
        }
        changed |= put_input(item, input);
    }
    let chosen: Vec<(&Media, &MediaInput)> =
        p.media.iter().filter_map(|m| Some((&**m, &inputs.iter().find(|(id, _)| *id == m.id)?.1))).collect();
    for item in next.media.iter_mut() {
        changed |= put_nested_inputs(item, &chosen);
    }
    if !changed {
        return Ok(None);
    }
    commit(p, next, ctx)
}

/// Puts `input` in the item's slot; whether that changed it.
fn put_input(item: &mut Arc<Media>, input: &MediaInput) -> bool {
    let ask = *input == MediaInput::Ask;
    let (lut, color) = match input {
        MediaInput::Clear | MediaInput::Ask => (None, None),
        MediaInput::Lut(l) => (Some(l.clone()), None),
        MediaInput::Color(c) => (None, Some(c.clone())),
    };
    let changes = (&item.input_lut, &item.input_color, asks(item)) != (&lut, &color, ask);
    if changes {
        let m = Arc::make_mut(item);
        (m.input_lut, m.input_color) = (lut, color);
        set_ask(m, ask);
    }
    changes
}

/// [`put_input`] on the copies of the `chosen` items in the sequence nested in `item`, and in
/// those inside it: what plays the same file (and the same part of it, for a subclip).
fn put_nested_inputs(item: &mut Arc<Media>, chosen: &[(&Media, &MediaInput)]) -> bool {
    fn plays(m: &Media) -> impl PartialEq + '_ {
        (&m.src, &m.original_src, m.parent_media_id.is_some(), m.subclip_in, m.subclip_out)
    }
    if item.nested_project.is_none() {
        return false;
    }
    let mut copy = item.clone();
    let mut changed = false;
    for m in Arc::make_mut(&mut copy).nested_project.iter_mut().flat_map(|n| &mut n.media) {
        if takes_input(m)
            && let Some((_, input)) = chosen.iter().find(|(c, _)| plays(c) == plays(m))
        {
            changed |= put_input(m, input);
        }
        changed |= put_nested_inputs(m, chosen);
    }
    if changed {
        *item = copy;
    }
    changed
}

/// Add a bin (a folder in the media pool). Names are unique; a nested bin is written
/// `Parent/Child`.
pub fn add_bin(p: &ValidProject, name: &str, ctx: Ctx) -> Outcome {
    let name = name.trim();
    if name.is_empty() || name.split('/').any(|part| part.trim().is_empty()) {
        return fail(Code::InvalidBins, "Name the bin.");
    }
    // `A/B` where `A` is missing makes `A` too: a bin without its parent is not listed anywhere.
    let parts: Vec<&str> = name.split('/').collect();
    let wanted: Vec<String> = (1..=parts.len()).map(|n| parts[..n].join("/")).collect();
    let missing: Vec<String> = wanted.into_iter().filter(|w| !p.bins.iter().flatten().any(|b| b == w)).collect();
    if missing.is_empty() {
        return Ok(None);
    }
    let mut next = p.to_project();
    next.bins.get_or_insert_with(Vec::new).extend(missing);
    commit_media_header(p, next, ctx)
}

/// Remove a bin; its media (and its nested bins' media) go back to the top of the pool.
pub fn remove_bin(p: &ValidProject, name: &str, ctx: Ctx) -> Outcome {
    let inside = |b: &str| b == name || b.starts_with(&format!("{name}/"));
    if !p.bins.iter().flatten().any(|b| inside(b)) {
        return Ok(None);
    }
    let mut next = p.to_project();
    if let Some(bins) = next.bins.as_mut() {
        bins.retain(|b| !inside(b));
    }
    for item in next.media.iter_mut() {
        if item.bin.as_deref().is_some_and(inside) {
            let mut m = (**item).clone();
            m.bin = None;
            *item = Arc::new(m);
        }
    }
    commit_media_header(p, next, ctx)
}

fn commit_media_header(p: &ValidProject, next: Project, ctx: Ctx) -> Outcome {
    // Bins are validated with the project header; media changes go through the full check.
    ensure_unblocked(&ctx)?;
    commit(p, next, ctx)
}

/// What the inspector changes on a clip: its name, opacity and transform. `Some` fields are set;
/// a transform field set to its default (scale 100, x/y/rotation 0) is written as absent.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ClipLook {
    /// The clip's own name (`title`); an empty name shows the media's name.
    pub name: Option<String>,
    /// Opacity, 0-100 percent.
    pub opacity: Option<f64>,
    /// Scale, 10-400 percent.
    pub scale: Option<f64>,
    /// Horizontal position, -100 to 100 percent of the width.
    pub x: Option<f64>,
    /// Vertical position, -100 to 100 percent of the height.
    pub y: Option<f64>,
    /// Rotation, -180 to 180 degrees.
    pub rotation: Option<f64>,
}

/// Set a clip's name, opacity and transform (the inspector's writes). A picture or title
/// property on a sound clip is refused; values outside the inspector's ranges are refused with
/// the range.
pub fn set_clip_look(p: &ValidProject, id: &str, look: &ClipLook, ctx: Ctx) -> Outcome {
    let Some(clip) = p.clip(id) else { return Ok(None) };
    let picture = look.opacity.is_some()
        || look.scale.is_some()
        || look.x.is_some()
        || look.y.is_some()
        || look.rotation.is_some();
    if picture && clip.kind == ClipKind::Audio {
        return fail(Code::InvalidArgument, "Sound clips have no picture to position.");
    }
    let check = |v: Option<f64>, lo: f64, hi: f64, what: &str| -> Result<()> {
        match v {
            Some(x) if !x.is_finite() || x < lo || x > hi => {
                fail(Code::InvalidArgument, format!("Choose {what} between {lo} and {hi}."))
            }
            _ => Ok(()),
        }
    };
    check(look.opacity, 0.0, 100.0, "an opacity")?;
    check(look.scale, 10.0, 400.0, "a scale")?;
    check(look.x, -100.0, 100.0, "a horizontal position")?;
    check(look.y, -100.0, 100.0, "a vertical position")?;
    check(look.rotation, -180.0, 180.0, "a rotation")?;
    if p.track_locked(&clip.kind, clip.track) {
        return fail(
            Code::TrackLocked,
            format!("Unlock {} track {} before editing.", clip.kind.as_str(), clip.track.index()),
        );
    }
    ensure_unblocked(&ctx)?;
    let mut next = p.to_project();
    let i = next.clips.position(id).expect("found above");
    {
        let mut c = next.clips.make_mut(i);
        if let Some(name) = &look.name {
            c.title = Some(name.trim().to_owned());
        }
        if let Some(o) = look.opacity {
            c.opacity = if (o - 100.0).abs() < 1e-9 && c.opacity.is_none() { None } else { Some(o) };
        }
        if look.scale.is_some() || look.x.is_some() || look.y.is_some() || look.rotation.is_some() {
            let mut t = c.transform.clone().unwrap_or(Transform {
                scale: None,
                x: None,
                y: None,
                rotation: None,
                extra: Default::default(),
            });
            let keep = |v: Option<f64>, default: f64, old: Option<f64>| match v {
                Some(x) if (x - default).abs() < 1e-9 && old.is_none() => None,
                Some(x) => Some(x),
                None => old,
            };
            t.scale = keep(look.scale, 100.0, t.scale);
            t.x = keep(look.x, 0.0, t.x);
            t.y = keep(look.y, 0.0, t.y);
            t.rotation = keep(look.rotation, 0.0, t.rotation);
            let empty =
                t.scale.is_none() && t.x.is_none() && t.y.is_none() && t.rotation.is_none() && t.extra.is_empty();
            c.transform = (!empty).then_some(t);
        }
    }
    commit(p, next, ctx)
}

/// A change to a clip's sound (`Editor.updateClip` with the inspector's Audio fields). `Some`
/// fields are set; a field set to its default is written as absent.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ClipSound {
    /// Volume in percent, 0 to 200.
    pub volume: Option<f64>,
    /// Pan, -100 (left) to 100 (right).
    pub pan: Option<f64>,
    /// Fade in, from 0 to the clip's length.
    pub fade_in: Option<Time>,
    /// Fade out, from 0 to the clip's length.
    pub fade_out: Option<Time>,
    /// How the source's channels are used.
    pub channel_map: Option<ChannelMap>,
    /// The sound's transition at the clip's start.
    pub transition: Option<AudioTransition>,
    /// The clip's effects (`Some(None)`: none).
    pub fx: Option<Option<AudioFx>>,
    /// Its sound taken apart, and the parts' levels (`Some(None)`: not).
    pub separate: Option<Option<crate::separate::Separate>>,
}

/// Changes a clip's sound. One fade set alone leaves the other sounding as it did, also on a
/// piece of a clip cut at a camera switch (`fades`). Values outside the ranges, a locked track and a clip that makes no
/// sound are refused; the settings of `fx` are the caller's to check (`splice-audio` reads them).
pub fn set_clip_sound(p: &ValidProject, id: &str, sound: &ClipSound, ctx: Ctx) -> Outcome {
    let Some(clip) = p.clip(id) else { return Ok(None) };
    if clip.kind == ClipKind::Title || (clip.kind == ClipKind::Video && clip.embedded_audio == Some(false)) {
        return fail(Code::InvalidArgument, "This clip has no sound of its own.");
    }
    if p.track_locked(&clip.kind, clip.track) {
        return fail(
            Code::TrackLocked,
            format!("Unlock {} track {} before editing.", clip.kind.as_str(), clip.track.index()),
        );
    }
    if sound.volume.is_some_and(|v| !(0.0..=200.0).contains(&v)) {
        return fail(Code::InvalidArgument, "Clip volume is 0 to 200 %.");
    }
    if sound.pan.is_some_and(|v| !(-100.0..=100.0).contains(&v)) {
        return fail(Code::InvalidArgument, "Clip pan is -100 to 100.");
    }
    for (name, fade) in [("in", sound.fade_in), ("out", sound.fade_out)] {
        if fade.is_some_and(|t| t < Time::ZERO || t > clip.duration) {
            return fail(Code::InvalidArgument, format!("A fade {name} is at most as long as its clip."));
        }
    }
    if matches!(sound.channel_map, Some(ChannelMap::Other(_)))
        || matches!(sound.transition, Some(AudioTransition::Other(_)))
    {
        return fail(Code::InvalidArgument, "Unknown channel map or sound transition.");
    }
    ensure_unblocked(&ctx)?;
    let mut next = p.to_project();
    let i = next.clips.position(id).expect("found above");
    {
        let mut c = next.clips.make_mut(i);
        if let Some(v) = sound.volume {
            c.volume = Some(v);
        }
        if let Some(v) = sound.pan {
            c.pan = (v != 0.0).then_some(v);
        }
        if sound.fade_in.is_some() || sound.fade_out.is_some() {
            super::fades::set_fades(&mut c, sound.fade_in, sound.fade_out)?;
        }
        if let Some(m) = &sound.channel_map {
            c.channel_map = (*m != ChannelMap::Stereo).then(|| m.clone());
        }
        if let Some(t) = &sound.transition {
            c.audio_transition = (*t != AudioTransition::Auto).then(|| t.clone());
        }
        if let Some(fx) = &sound.fx {
            c.audio_fx = fx.clone().filter(|f| *f != AudioFx::default());
        }
        if let Some(s) = &sound.separate {
            c.separate = s.clone();
        }
    }
    commit(p, next, ctx)
}

/// `Editor.updateTrackMix(track, {fx})`: an audio track's insert effects (`None`: none). The
/// settings are the caller's to check, as in [`set_clip_sound`].
pub fn set_track_fx(p: &ValidProject, track: u16, fx: Option<AudioFx>, ctx: Ctx) -> Outcome {
    change_mix(p, track, ctx, |mix| {
        mix.fx = fx.filter(|f| *f != AudioFx::default());
        Ok(())
    })
}

/// The most points a track's volume or pan automation has.
pub const MAX_AUTOMATION_POINTS: usize = 2000;

/// `Editor.setTrackAutomation(track, key, points)`: an audio track's volume (percent, 0 to 200) or
/// pan (-100 to 100) points, in any order (none: the fader or pan applies again).
pub fn set_track_automation(
    p: &ValidProject,
    track: u16,
    pan: bool,
    mut points: Vec<AutomationPoint>,
    ctx: Ctx,
) -> Outcome {
    let (name, low, high) = if pan { ("Pan", -100.0, 100.0) } else { ("Volume", 0.0, 200.0) };
    if points.len() > MAX_AUTOMATION_POINTS {
        return fail(Code::InvalidArgument, format!("A track has at most {MAX_AUTOMATION_POINTS} automation points."));
    }
    if points.iter().any(|k| !(low..=high).contains(&k.value) || k.time < Time::ZERO) {
        return fail(Code::InvalidArgument, format!("{name} automation is {low} to {high}."));
    }
    points.sort_by_key(|k| k.time);
    if points.windows(2).any(|w| w[0].time == w[1].time) {
        return fail(Code::InvalidArgument, "There is an automation point at that time already.");
    }
    change_mix(p, track, ctx, |mix| {
        let mut all = mix.keyframes.take().unwrap_or_default();
        let slot = if pan { &mut all.pan } else { &mut all.volume };
        *slot = (!points.is_empty()).then_some(points);
        mix.keyframes = (all != TrackAutomation::default()).then_some(all);
        Ok(())
    })
}

/// `Editor.setMasterFx(fx)`: the master bus's EQ and compressor (`None`: none).
pub fn set_master_fx(p: &ValidProject, fx: Option<AudioFx>, ctx: Ctx) -> Outcome {
    let mut next = p.to_project();
    next.master_fx = fx.filter(|f| *f != AudioFx::default());
    header_only(p, next, ctx)
}

/// A change to an audio track's mixer controls.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct MixPatch {
    /// Mute.
    pub mute: Option<bool>,
    /// Solo.
    pub solo: Option<bool>,
    /// Fader gain in percent, 0 to 200 (100 is unity and is stored as absent).
    pub gain: Option<f64>,
    /// Pan, -100 (left) to 100 (right) (0 is stored as absent).
    pub pan: Option<f64>,
}

/// `Editor.updateTrackMix(track, patch)` for mute, solo, fader gain and pan: `track` is the
/// audio track number (1 for A1). Stored under the reference's key (`"-1"` for A1). A gain
/// outside 0-200 % or a pan outside -100 to 100 is refused.
pub fn set_track_mix(p: &ValidProject, track: u16, patch: MixPatch, ctx: Ctx) -> Outcome {
    change_mix(p, track, ctx, |mix| {
        if let Some(m) = patch.mute {
            mix.mute = m.then_some(true);
        }
        if let Some(s) = patch.solo {
            mix.solo = s.then_some(true);
        }
        if let Some(g) = patch.gain {
            if !(g.is_finite() && (0.0..=200.0).contains(&g)) {
                return fail(Code::InvalidArgument, "Track gain is 0 to 200 %.");
            }
            mix.gain = (g != 100.0).then_some(g);
        }
        if let Some(x) = patch.pan {
            if !(x.is_finite() && (-100.0..=100.0).contains(&x)) {
                return fail(Code::InvalidArgument, "Track pan is -100 to 100.");
            }
            mix.pan = (x != 0.0).then_some(x);
        }
        Ok(())
    })
}

/// Changes an audio track's stored mix with `f` (a mix left at its defaults is not stored).
fn change_mix(p: &ValidProject, track: u16, ctx: Ctx, f: impl FnOnce(&mut TrackMix) -> Result<()>) -> Outcome {
    if track == 0 || u32::from(track) > MAX_TRACK_COUNT {
        return fail(Code::InvalidArgument, "Choose a valid timeline track.");
    }
    let key = format!("-{track}");
    let current = p.track_mix.as_ref().and_then(|m| m.get(&key)).cloned().unwrap_or_default();
    let mut mix: TrackMix = current.clone();
    f(&mut mix)?;
    if mix == current {
        return Ok(None);
    }
    let mut next = p.to_project();
    let map = next.track_mix.get_or_insert_with(BTreeMap::new);
    if mix == TrackMix::default() {
        map.remove(&key);
    } else {
        map.insert(key, mix);
    }
    if map.is_empty() {
        next.track_mix = None;
    }
    header_only(p, next, ctx)
}

/// The number of tracks of a kind shown (`trackCounts`), at least every track a clip uses.
pub fn track_count(p: &Project, kind: TrackKind) -> u32 {
    let stored = p.track_counts.as_ref().map(|c| if kind == TrackKind::Audio { c.audio } else { c.video });
    let used = p.clips.iter().filter(|c| c.track.kind() == kind).map(|c| u32::from(c.track.index())).max().unwrap_or(0);
    stored.unwrap_or(if kind == TrackKind::Audio { 3 } else { 4 }).max(used).max(1)
}

/// Show `count` tracks of a kind (add or remove tracks at the top of the stack). Removing a
/// track a clip is on is refused, naming it; a removed track's lock, sync and mix settings go
/// with it.
pub fn set_track_count(p: &ValidProject, kind: TrackKind, count: u32, ctx: Ctx) -> Outcome {
    if !(1..=MAX_TRACK_COUNT).contains(&count) {
        return fail(Code::InvalidTrackCounts, format!("A sequence has 1 to {MAX_TRACK_COUNT} tracks of each kind."));
    }
    if let Some(c) = p.clips.iter().find(|c| c.track.kind() == kind && u32::from(c.track.index()) > count) {
        let letter = if kind == TrackKind::Audio { "A" } else { "V" };
        return fail(Code::Refused, format!("Track {letter}{} has clips; move or delete them first.", c.track.index()));
    }
    let (video, audio) = (track_count(p, TrackKind::Video), track_count(p, TrackKind::Audio));
    let (video, audio) = if kind == TrackKind::Audio { (video, count) } else { (count, audio) };
    let mut next = p.to_project();
    let extra = next.track_counts.as_ref().map(|c| c.extra.clone()).unwrap_or_default();
    next.track_counts = Some(TrackCounts { video, audio, extra });
    let gone = |signed: i64| match kind {
        TrackKind::Audio => signed < 0 && signed.unsigned_abs() > u64::from(count),
        TrackKind::Video => signed > 0 && signed as u64 > u64::from(count),
    };
    if let Some(states) = next.track_state.as_mut() {
        states.retain(|key, _| key.rsplit(':').next().and_then(|n| n.parse::<i64>().ok()).is_none_or(|n| !gone(n)));
        if states.is_empty() {
            next.track_state = None;
        }
    }
    if kind == TrackKind::Audio
        && let Some(mix) = next.track_mix.as_mut()
    {
        mix.retain(|key, _| key.parse::<i64>().ok().is_none_or(|n| !gone(n)));
        if mix.is_empty() {
            next.track_mix = None;
        }
    }
    header_only(p, next, ctx)
}

/// Clips whose ids are in `ids`, in timeline order (a convenience for callers holding a
/// selection).
pub fn clips_in<'a>(p: &'a Project, ids: &[ClipId]) -> Vec<&'a Arc<crate::schema::Clip>> {
    let positions = p.clips.positions_of(&ids.iter().map(|i| i.as_str()).collect::<Vec<_>>());
    positions.into_iter().filter_map(|i| p.clips.get(i)).collect()
}

/// The generator code an adjustment clip's media carries (`nativeGenerator`, as the reference's).
pub const ADJUSTMENT_GENERATOR: i64 = 1_414_680_150;
/// An adjustment clip's length when it is made (`color-wheels.js` `addAdjustmentClip`).
pub const ADJUSTMENT_SECONDS: f64 = 5.0;

/// A new adjustment clip (`color-wheels.js` `addAdjustmentClip`): a media item of its own (an
/// adjustment generator, 48 hours long, no file) and a 5-second clip of it at `at` (the frame
/// it falls in), with a neutral grade. On `lane` (a video track, dropped there) when that track
/// is free over the clip's span; else on the first video track above every picture clip it
/// overlaps, so it grades all of them. One undo step.
pub fn add_adjustment_clip(
    p: &ValidProject,
    (clip_id, media_id): (ClipId, MediaId),
    at: Time,
    lane: Option<TrackRef>,
    ctx: Ctx,
) -> Outcome {
    ensure_unblocked(&ctx)?;
    let rate = p.frame_rate;
    let start = rate.frames(rate.frame_floor(at).max(0));
    let duration = rate.frames((ADJUSTMENT_SECONDS * rate.as_f64()).round().max(1.0) as i64);
    let end = start + duration;
    let overlaps = |c: &Clip| c.kind != ClipKind::Audio && c.start < end && c.start + c.duration > start;
    let track = match lane {
        Some(t) if t.kind() == TrackKind::Video => {
            if p.clips.iter().any(|c| c.track == t && overlaps(c)) {
                return fail(Code::Refused, format!("Track V{} has a clip there.", t.index()));
            }
            t
        }
        Some(_) => return fail(Code::Refused, "An adjustment clip goes on a video track.".to_string()),
        None => {
            let above =
                p.clips.iter().filter(|c| overlaps(c)).map(|c| u32::from(c.track.index())).max().unwrap_or(0) + 1;
            if above > MAX_TRACK_COUNT {
                return fail(Code::Refused, "No free video track above this point.".to_string());
            }
            TrackRef::video(i64::from(above)).expect("in range")
        }
    };
    let hours = Time::from_secs_f64(48.0 * 3600.0).expect("finite");
    let media: Media = serde_json::from_value(serde_json::json!({
        "id": media_id, "name": "Adjustment clip", "src": "", "type": "video", "duration": hours,
        "nativeGenerator": ADJUSTMENT_GENERATOR, "adjustment": true
    }))
    .map_err(|e| crate::error::ModelError::new(Code::InvalidMedia, e.to_string()))?;
    let clip: Clip = serde_json::from_value(serde_json::json!({
        "id": clip_id, "type": "video", "mediaId": media_id, "track": track, "start": start,
        "duration": duration, "in": Time::ZERO, "title": "Adjustment", "embeddedAudio": false,
        "volume": 100, "transition": "none", "color": {"brightness": 100, "contrast": 100, "saturation": 100}
    }))
    .map_err(|e| crate::error::ModelError::new(Code::Refused, e.to_string()))?;
    let mut next = p.to_project();
    next.media.push(Arc::new(media));
    next.clips.push(Arc::new(clip));
    commit(p, next, ctx)
}
