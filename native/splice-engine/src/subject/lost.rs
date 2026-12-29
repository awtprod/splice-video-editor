//! Where a thing was not found: it may have left the picture or be hidden, and it may be there and have
//! been lost. Nobody but the user can tell, so it is said; and where it would be seen though it was to be
//! hidden, an export asks.

use std::collections::{BTreeMap, BTreeSet};

use sha2::Digest as _;
use splice_model::Project;
use splice_model::maps::SUBJECT;
use splice_model::schema::{Clip, ClipKind, Mask, Media};
use splice_model::secondary::{self, Secondary};

use crate::maps::{Maps, Of, Shows, named_in, needed, whose};
use crate::plan;

/// The timeline frames of a clip in which something of its mask was not found.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Lost {
    /// Ascending; bit n: the clicks' object n.
    pub frames: Vec<(i64, u8)>,
}

impl Lost {
    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    /// The runs of frames, each its first and its last.
    pub fn stretches(&self) -> Vec<(i64, i64)> {
        let mut out: Vec<(i64, i64)> = Vec::new();
        for (f, _) in &self.frames {
            match out.last_mut() {
                Some(s) if s.1 + 1 >= *f => s.1 = *f,
                _ => out.push((*f, *f)),
            }
        }
        out
    }

    /// In how many frames each of the things that were lost was.
    pub fn things(&self) -> BTreeMap<u8, usize> {
        let mut out = BTreeMap::new();
        for (_, what) in &self.frames {
            (0..8).filter(|n| what >> n & 1 == 1).for_each(|n| *out.entry(n).or_default() += 1);
        }
        out
    }

    /// The first few stretches in words, each frame as `label` says it.
    pub fn said(&self, label: impl Fn(i64) -> String) -> String {
        const FEW: usize = 3;
        let all = self.stretches();
        let one = |s: &(i64, i64)| match s.0 == s.1 {
            true => label(s.0),
            false => format!("{} to {}", label(s.0), label(s.1)),
        };
        let more = all.len().saturating_sub(FEW);
        let few: Vec<String> = all.iter().take(FEW).map(one).collect();
        let rest = if more > 0 { format!(" and {more} more times") } else { String::new() };
        format!("{}{rest}", few.join(", "))
    }
}

/// Where `mask` of `clip` has lost something (between these timeline frames).
pub fn lost(project: &Project, clip: &str, mask: &Mask, maps: &Maps, within: Option<(i64, i64)>) -> Lost {
    Lost { frames: missed(project, clip, mask, maps, within).into_iter().map(|(f, _, what)| (f, what)).collect() }
}

/// The same with the file's frame of each (in the middle).
fn missed(project: &Project, clip: &str, mask: &Mask, maps: &Maps, within: Option<(i64, i64)>) -> Vec<(i64, u64, u8)> {
    let (Ok((shows, _)), Some(of)) = (Shows::of(project, clip), Of::asked(mask)) else { return Vec::new() };
    match mask.map.as_ref() {
        Some(m) if mask.shape == SUBJECT && whose(maps, Some(&m.id), of, None).is_ok() => {
            maps.lost_at(&m.id, shows.frames(within))
        }
        _ => Vec::new(),
    }
}

/// Where something that is hidden may be seen, as a magic mask did not find its thing.
#[derive(Clone, Debug, PartialEq)]
pub struct Uncovered {
    /// The map of its mask, the clip and its sequence, and which things in which of the file's frames: what
    /// [`Maps::agree`] is told.
    pub map: String,
    pub place: String,
    pub what: Vec<(u64, u8)>,
    /// The clip, as the user knows it, and where that is lost (labels of its sequence).
    pub clip: String,
    pub frames: usize,
    pub at: String,
}

/// Where an export between timeline frames `first` and `stop` may show something that is hidden, because a
/// magic mask lost its thing, and the user has not agreed to that. (Nested sequences' too.)
///
/// It asks of every such frame, unless [`harmless`] can show that nothing hidden appears.
pub fn uncovered(project: &Project, maps: &Maps, frames: (i64, i64)) -> Vec<Uncovered> {
    // (A sequence may be nested twice.)
    let mut once: Vec<Uncovered> = Vec::new();
    for u in inside(project, maps, frames, &Films::default()) {
        if !once.contains(&u) {
            once.push(u);
        }
    }
    once
}

/// `under`: the films below the clip that this sequence is nested in.
fn inside(project: &Project, maps: &Maps, (first, stop): (i64, i64), under: &Films) -> Vec<Uncovered> {
    let mut out = Vec::new();
    for c in &project.clips {
        let Some((from, to)) = on(project, c).filter(|s| s.0 < stop && s.1 > first) else { continue };
        // (Below it at some time, with when that is.)
        let below = || {
            let all = project.clips.iter().filter(|b| b.track.index() < c.track.index());
            let there = all.filter_map(|b| Some((b, on(project, b)?))).filter(|(_, s)| s.0 < to && s.1 > from);
            there.map(|(b, s)| (films(project, b), s)).collect::<Vec<_>>()
        };
        let media = c.media_id.as_deref().and_then(|m| project.media_by_id(m));
        let root = media.and_then(|m| plan::root_media(project, m).ok()).map(|r| r.0);
        if let Some(child) = root.and_then(|r| r.nested_project.as_deref()) {
            let under = below().into_iter().fold(under.clone(), |all, (f, _)| all.and(f));
            out.extend(inside(child, maps, (0, i64::MAX), &under));
        }
        // (Two masks may read the same map.)
        let mut all: BTreeMap<&str, BTreeMap<i64, (u64, u8)>> = BTreeMap::new();
        for m in needed(c).filter(|m| m.shape == SUBJECT) {
            let mut lost = missed(project, &c.id, m, maps, Some((first, stop)));
            let (Some(map), false) = (&m.map, lost.is_empty()) else { continue };
            match harmless(c, m) {
                Some(Harmless::Always) => continue,
                Some(Harmless::Without) => {
                    let own = films(project, c);
                    let mut below = below();
                    below.retain(|(f, _)| f.meets(&own));
                    let shown = |f: i64| under.meets(&own) || below.iter().any(|(_, s)| (s.0..s.1).contains(&f));
                    lost.retain(|(f, ..)| shown(*f));
                }
                None => {}
            }
            all.entry(&map.id).or_default().extend(lost.into_iter().map(|(f, n, what)| (f, (n, what))));
        }
        let place = place(project, c);
        for (map, mut lost) in all {
            let agreed = maps.agreed(map, &place);
            lost.retain(|_, (n, what)| agreed.get(n).is_none_or(|a| a & *what != *what));
            if lost.is_empty() {
                continue;
            }
            let what: BTreeMap<u64, u8> = lost.values().copied().collect();
            let lost = Lost { frames: lost.into_iter().map(|(f, (_, what))| (f, what)).collect() };
            let tc = project.timecode();
            let at = lost.said(|f| tc.label(project.frame_rate.frames(f)));
            let (map, what, clip) = (map.into(), what.into_iter().collect(), named_in(project, &c.id));
            out.push(Uncovered { map, place: place.clone(), what, clip, frames: lost.frames.len(), at });
        }
    }
    out
}

/// The timeline frames in which a clip is drawn, with its transitions (`None`: never).
fn on(project: &Project, c: &Clip) -> Option<(i64, i64)> {
    let (rate, (lead, tail)) = (project.frame_rate, plan::lead_and_tail(project, c));
    let drawn = c.kind == ClipKind::Video && c.enabled != Some(false) && !project.track_hidden(&c.kind, c.track);
    drawn.then(|| (rate.frame_ceil(c.start - lead), rate.frame_ceil(c.end() + tail)))
}

/// The files whose pictures a clip can show.
#[derive(Clone, Debug, Default)]
struct Films {
    files: BTreeSet<String>,
    /// Others that nobody knows of as well: it may be any.
    any: bool,
}

impl Films {
    fn and(mut self, other: Films) -> Films {
        self.files.extend(other.files);
        self.any |= other.any;
        self
    }

    /// Whether they can show the same. (That two files are of the same scene is not known.)
    fn meets(&self, other: &Films) -> bool {
        let none = |f: &Films| !f.any && f.files.is_empty();
        !none(self) && !none(other) && (self.any || other.any || !self.files.is_disjoint(&other.files))
    }
}

fn films(project: &Project, c: &Clip) -> Films {
    let media = c.media_id.as_deref().and_then(|m| project.media_by_id(m));
    media.map_or(Films { any: true, ..Default::default() }, |m| films_of(project, m, 0))
}

/// (Every angle of a multicam clip and all that a nested sequence ever shows.)
fn films_of(project: &Project, media: &Media, deep: usize) -> Films {
    let unknown = Films { any: true, ..Default::default() };
    let Ok((root, _)) = plan::root_media(project, media) else { return unknown };
    if deep > 64 {
        return unknown;
    }
    if let Some(child) = root.nested_project.as_deref() {
        let drawn = child.clips.iter().filter(|c| on(child, c).is_some());
        let of = |c: &Clip| match c.media_id.as_deref().and_then(|m| child.media_by_id(m)) {
            Some(m) => films_of(child, m, deep + 1),
            None => unknown.clone(),
        };
        return drawn.fold(Films::default(), |all, c| all.and(of(c)));
    }
    if let Some(m) = &root.multicam {
        let of = |id: &str| project.media_by_id(id).map_or(unknown.clone(), |m| films_of(project, m, deep + 1));
        return m.angles.iter().fold(Films::default(), |all, a| all.and(of(&a.media_id)));
    }
    // (Neither has a picture of its own that a thing could be in.)
    if root.adjustment == Some(true) || root.native_generator.is_some() {
        return Films::default();
    }
    let names = [root.path.as_ref(), Some(&root.src), root.original_src.as_ref()];
    let files: BTreeSet<String> = names.into_iter().flatten().filter(|n| !n.is_empty()).cloned().collect();
    Films { any: files.is_empty(), files }
}

/// A clip of a sequence, as an agreement names it.
fn place(project: &Project, c: &Clip) -> String {
    let sum = sha2::Sha256::digest(serde_json::json!([project.name, c.id]).to_string());
    sum[..8].iter().map(|b| format!("{b:02x}")).collect()
}

/// What of it the user is told: the clips and in which frames. (What the mask is for may be the other way
/// round, a blurred background or a title behind the thing: it is said that something may be seen.)
pub fn told(all: &[Uncovered]) -> String {
    let one = |u: &Uncovered| {
        let n = if u.frames == 1 { "one frame".into() } else { format!("{} frames", u.frames) };
        format!(
            "{}: what the magic mask is on was not found in {n} ({}). Something that is hidden may be seen there.",
            u.clip, u.at
        )
    };
    all.iter().map(one).collect::<Vec<_>>().join(" ")
}

/// How an export's question ends, when that is all that holds it up.
pub const LIKE_THIS: &str = "Export it like this?";

/// An export that lacks nothing else asks whether what is uncovered may be seen; one that is refused for
/// `why` says that as well, so that both are known at once. (The answer is [`Maps::agree`].)
pub(crate) fn asked(why: Result<(), String>, project: &Project, maps: &Maps, frames: (i64, i64)) -> Result<(), String> {
    match (why, told(&uncovered(project, maps, frames))) {
        (why, said) if said.is_empty() => why,
        (Ok(()), said) => Err(format!("{said} {LIKE_THIS}")),
        (Err(why), said) => Err(format!("{why} When that is there, this will be asked about: {said}")),
    }
}

/// Why nothing hidden can appear in a frame in which a mask lost its thing.
enum Harmless {
    /// Whatever else there is.
    Always,
    /// As long as nothing below shows the same film.
    Without,
}

/// The whole list of what is known to be harmless: what is not here is asked about. So asking once too often
/// is possible (a blurred background is blurred all over when the thing is lost), and not asking is not. A
/// switched-off clip, mask or correction is not drawn and does not come here ([`needed`]).
fn harmless(c: &Clip, m: &Mask) -> Option<Harmless> {
    let own = c.effects.iter().filter_map(|e| e.masks.as_ref()).flatten().position(|o| std::ptr::eq(o, m));
    let window = secondary::list(c).iter().find(|s| s.window.as_ref().is_some_and(|w| std::ptr::eq(w, m)));
    match (own, window) {
        // With no opacity it takes nothing, found or not.
        (Some(n), _) if is_nought(c, &format!("mask.{n}.opacity"), m.opacity, 100.0) => Some(Harmless::Always),
        // Of a clip that shows only the thing, nothing is drawn when it is lost: what is below is seen, and
        // if that has the thing in it, it may be what the clip was put over.
        (Some(_), _) if m.invert != Some(true) && m.extra.is_empty() => Some(Harmless::Without),
        (_, Some(s)) if is_nought(c, &secondary::key(s.id, "window.opacity"), m.opacity, 100.0) => {
            Some(Harmless::Always)
        }
        // With another colour or without, the thing is seen.
        (_, Some(s)) if only_colours(c, m) && !is_read_after(c, s) => Some(Harmless::Always),
        _ => None,
    }
}

/// Whether a correction after `s` selects by colour: it sees the ones that `s` has made, and may hide what has them.
fn is_read_after(c: &Clip, s: &Secondary) -> bool {
    let after = secondary::list(c).iter().skip_while(|o| !std::ptr::eq(*o, s)).skip(1);
    after.filter(|o| o.is_on()).any(|o| o.qualifier.is_some())
}

/// Whether a value is 0 at every time. (Between keys that are all 0 it is 0, whatever their curves.)
fn is_nought(c: &Clip, key: &str, own: Option<f64>, default: f64) -> bool {
    match c.keyframes.as_ref().and_then(|k| k.get(key)).filter(|k| !k.is_empty()) {
        Some(keys) => keys.iter().all(|k| k.value == 0.0),
        None => own.unwrap_or(default) == 0.0,
    }
}

/// Whether the corrections whose windows read the map of `of` hide nothing: they change the colours, and dark
/// and light can still be told apart.
fn only_colours(c: &Clip, of: &Mask) -> bool {
    /// Two greys, and how much of the difference between them is left at least.
    const GREYS: [f32; 2] = [0.3, 0.6];
    const LEFT: f64 = 0.25;
    let same = |s: &&Secondary| s.is_on() && s.window.as_ref().is_some_and(|w| w.map == of.map);
    let all: Vec<&Secondary> = secondary::list(c).iter().filter(same).collect();
    let colours = |s: &&Secondary| {
        let known = s.extra.is_empty() && s.correction.as_ref().is_none_or(|c| c.extra.is_empty());
        // (Exposure, contrast and what is new could hide it at a key.)
        let mut keys = c.keyframes.iter().flatten().filter(|(_, k)| !k.is_empty()).filter_map(|(name, _)| {
            let own = name.strip_prefix(&secondary::key(s.id, ""))?;
            (!own.starts_with("window.") && own != "mosaic" && own != "blur").then_some(own)
        });
        let nought = |f: &str| is_nought(c, &secondary::key(s.id, f), s.value(f), 0.0);
        known
            && nought("mosaic")
            && nought("blur")
            && keys.all(|k| ["temperature", "tint", "saturation", "hue"].contains(&k))
    };
    let after = |grey: f32| {
        let one =
            |v, s: &&Secondary| s.correction.as_ref().map_or(v, |c| crate::secondary::correction(c).apply(v, false));
        let v = all.iter().fold([grey; 3], one);
        crate::colour::LUMA.iter().zip(v).map(|(k, v)| k * f64::from(v)).sum::<f64>()
    };
    let [dark, light] = GREYS;
    all.iter().all(colours) && (after(light) - after(dark)).abs() >= LEFT * f64::from(light - dark)
}
