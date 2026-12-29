//! Where a thing was not found: it may have left the picture or be hidden, and it may be there and have
//! been lost. Nobody but the user can tell, so it is said; and where it would be seen though it was to be
//! hidden, an export asks.

use std::collections::BTreeMap;

use sha2::Digest as _;
use splice_model::Project;
use splice_model::maps::SUBJECT;
use splice_model::schema::{Clip, ClipKind, Mask};
use splice_model::secondary::{self, Secondary};

use crate::maps::{Maps, Of, Shows, named_in, whose};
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

/// A thing that was to be hidden and will be seen.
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

/// What an export between timeline frames `first` and `stop` would show of what a magic mask hides, because
/// it was not found there, and the user has not agreed to. (Nested sequences' too.)
pub fn uncovered(project: &Project, maps: &Maps, (first, stop): (i64, i64)) -> Vec<Uncovered> {
    let mut out = Vec::new();
    for c in &project.clips {
        let (rate, (lead, tail)) = (project.frame_rate, plan::lead_and_tail(project, c));
        let outside = rate.frame_ceil(c.start - lead) >= stop || rate.frame_ceil(c.end() + tail) <= first;
        if c.kind != ClipKind::Video || c.enabled == Some(false) || project.track_hidden(&c.kind, c.track) || outside {
            continue;
        }
        let media = c.media_id.as_deref().and_then(|m| project.media_by_id(m));
        let root = media.and_then(|m| plan::root_media(project, m).ok()).map(|r| r.0);
        if let Some(child) = root.and_then(|r| r.nested_project.as_deref()) {
            out.extend(uncovered(child, maps, (0, i64::MAX)));
        }
        for m in hiding(c) {
            let mut lost = missed(project, &c.id, m, maps, Some((first, stop)));
            let Some(map) = &m.map else { continue };
            let place = place(project, c);
            let agreed = maps.agreed(&map.id, &place);
            lost.retain(|(_, n, what)| agreed.get(n).is_none_or(|a| a & what != *what));
            if lost.is_empty() {
                continue;
            }
            let what: BTreeMap<u64, u8> = lost.iter().map(|(_, n, what)| (*n, *what)).collect();
            let lost = Lost { frames: lost.into_iter().map(|(f, _, what)| (f, what)).collect() };
            let tc = project.timecode();
            let at = lost.said(|f| tc.label(project.frame_rate.frames(f)));
            let (map, what, clip) = (map.id.clone(), what.into_iter().collect(), named_in(project, &c.id));
            out.push(Uncovered { map, place, what, clip, frames: lost.frames.len(), at });
        }
    }
    // (A sequence that is nested twice.)
    let mut once: Vec<Uncovered> = Vec::new();
    for u in out {
        if !once.contains(&u) {
            once.push(u);
        }
    }
    once
}

/// A clip of a sequence, as an agreement names it.
fn place(project: &Project, c: &Clip) -> String {
    let sum = sha2::Sha256::digest(serde_json::json!([project.name, c.id]).to_string());
    sum[..8].iter().map(|b| format!("{b:02x}")).collect()
}

/// What of it the user is told: the clips and in which frames.
pub fn told(all: &[Uncovered]) -> String {
    let one = |u: &Uncovered| {
        let n = if u.frames == 1 { "one frame".into() } else { format!("{} frames", u.frames) };
        format!("{}: what the magic mask hides was not found in {n} ({}) and is seen if it is there.", u.clip, u.at)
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

/// The magic masks of a clip that uncover the thing when it is not found: found, it is hidden, and lost, it is
/// seen. By what is drawn at its place ([`splice_render::fx`], [`splice_render::secondary`]) from the masks
/// that read the same map. What the others and the colours a correction is for make of the place is not
/// known: then it is asked if it can be so.
fn hiding(c: &Clip) -> Vec<&Mask> {
    let own = c.effects.iter().filter(|e| e.bypass != Some(true)).filter_map(|e| e.masks.as_ref()).flatten();
    let own: Vec<&Mask> = own.filter(|m| m.enabled != Some(false)).collect();
    let covers: Vec<&Secondary> = secondary::list(c).iter().filter(|s| covers(c, s)).collect();
    let windows: Vec<&Mask> = covers.iter().filter_map(|s| window(s)).collect();
    let mut out: Vec<&Mask> = Vec::new();
    for m in own.iter().chain(&windows).filter(|m| m.shape == SUBJECT && m.map.is_some()) {
        if !out.iter().any(|o| o.map == m.map) && uncovers(&own, &covers, m) {
            out.push(m);
        }
    }
    out
}

/// Whether a correction is on and makes a mosaic or a blur, at some time.
fn covers(c: &Clip, s: &Secondary) -> bool {
    let keyed = |f: &str| {
        let keys = c.keyframes.as_ref().and_then(|k| k.get(&secondary::key(s.id, f)));
        keys.filter(|k| !k.is_empty()).map(|k| k.iter().any(|k| k.value > 0.0))
    };
    let on = |f: &str| keyed(f).unwrap_or_else(|| s.value(f).is_some_and(|v| v > 0.0));
    s.is_on() && (on("mosaic") || on("blur"))
}

fn window(s: &Secondary) -> Option<&Mask> {
    s.window.as_ref().filter(|w| w.enabled != Some(false))
}

/// What there may be of something at the thing's place, when it is found and when it is lost.
type Can = Vec<(bool, bool)>;

/// Whether what the map of `of` says uncovers its thing.
fn uncovers(own: &[&Mask], covers: &[&Secondary], of: &Mask) -> bool {
    let mask = |m: &Mask| -> Can {
        let out = m.invert == Some(true);
        match () {
            () if m.opacity == Some(0.0) => vec![(false, false)],
            () if m.shape == SUBJECT && m.map == of.map => vec![(!out, out)],
            () => vec![(false, false), (true, true)],
        }
    };
    // (The masks of a clip add up; without any, all of it is seen.)
    let mut seen: Can = if own.is_empty() { vec![(true, true)] } else { vec![(false, false)] };
    for m in own {
        let with = |s: &(bool, bool)| mask(m).into_iter().map(|m| (s.0 || m.0, s.1 || m.1)).collect::<Vec<_>>();
        seen = seen.iter().flat_map(with).collect();
        seen.sort_unstable();
        seen.dedup();
    }
    let hidden = |s: &&Secondary| -> Can {
        let colours: &[bool] = if s.qualifier.is_some() { &[false, true] } else { &[true] };
        let window = window(s).map_or(vec![(true, true)], &mask);
        let turned = |on: bool| on != (s.invert == Some(true));
        let one = |q: &bool| window.iter().map(|w| (turned(*q && w.0), turned(*q && w.1))).collect::<Vec<_>>();
        colours.iter().flat_map(one).collect()
    };
    let hidden: Vec<Can> = covers.iter().map(hidden).collect();
    // (Nothing covers it when it is lost, and something does when it is found, or it is not drawn then.)
    hidden.iter().all(|h| h.iter().any(|h| !h.1))
        && seen.iter().any(|s| s.1 && (!s.0 || hidden.iter().flatten().any(|h| h.0 && !h.1)))
}
