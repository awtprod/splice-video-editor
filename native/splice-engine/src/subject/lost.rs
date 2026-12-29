//! Where a thing was not found: it may have left the picture or be hidden, and it may be there and have
//! been lost. Nobody but the user can tell, so it is said; and where it would be seen though it was to be
//! hidden, an export asks.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};
use sha2::Digest as _;
use splice_model::Project;
use splice_model::finish;
use splice_model::maps::SUBJECT;
use splice_model::schema::{Clip, Mask, Media};
use splice_model::secondary::{self, Correction, Secondary};

use crate::maps::{ALL, Content, Drawn, Maps, Of, Plays, Shows, drawn, named_in, needed, planned, spans, whose};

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
    let none = Lost::default();
    let (Ok((shows, _)), Some(of), Some(map)) = (Shows::of(project, clip), Of::asked(mask), &mask.map) else {
        return none;
    };
    if mask.shape != SUBJECT || whose(maps, Some(&map.id), of, None).is_err() {
        return none;
    }
    let mut frames: Vec<(i64, u8)> =
        maps.lost_at(&map.id, shows.frames(within)).into_iter().map(|(f, _, what)| (f, what)).collect();
    // (A picture file has one, which all of the clip shows.)
    if shows.is_still()
        && let (Some((_, what)), Some(c)) = (frames.pop(), project.clips.iter().find(|c| c.id == *clip))
    {
        let ((from, to), (first, stop)) = (spans(project, c), within.unwrap_or(ALL));
        frames = (from.max(first)..to.min(stop)).map(|f| (f, what)).collect();
    }
    Lost { frames }
}

/// Where something that is hidden may be seen, as a magic mask did not find its thing.
#[derive(Clone, Debug, PartialEq)]
pub struct Uncovered {
    /// The map of its mask, the clip and all that is drawn with it, and which things in which of its sequence's
    /// frames: what [`Maps::agree`] is told.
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
/// It asks of every such frame, unless [`Sequence::harmless`] can show that nothing hidden appears.
pub fn uncovered(project: &Project, maps: &Maps, frames: (i64, i64)) -> Vec<Uncovered> {
    let mut all = Vec::new();
    inside(project, maps, frames, None, &mut all);
    all
}

/// `around`: the sequence that this one is nested in, and the clip there.
fn inside(project: &Project, maps: &Maps, within: (i64, i64), around: Around<'_>, out: &mut Vec<Uncovered>) {
    let planned = planned(project);
    let seq = Sequence { planned: &planned, around };
    for d in drawn(&planned, within) {
        let c = d.clip;
        if let Plays::Nest(child) = d.plays {
            inside(child, maps, ALL, Some((&seq, &d)), out);
        }
        // (Two masks may read the same map.)
        let mut all: BTreeMap<&str, BTreeMap<i64, u8>> = BTreeMap::new();
        for m in needed(c).filter(|m| m.shape == SUBJECT) {
            let mut lost = lost(project, &c.id, m, maps, Some(within)).frames;
            let (Some(map), false) = (&m.map, lost.is_empty()) else { continue };
            match seq.harmless(&d, m) {
                Some(Harmless::Always) => continue,
                Some(Harmless::Without) => {
                    let shown = seq.same_film(&d);
                    lost.retain(|(f, _)| shown.iter().any(|(from, to)| (*from..*to).contains(f)));
                }
                None => {}
            }
            all.entry(&map.id).or_default().extend(lost);
        }
        if all.values().all(BTreeMap::is_empty) {
            continue;
        }
        let place = seq.place(&d);
        for (map, mut lost) in all {
            let agreed = maps.agreed(map, &place);
            lost.retain(|f, what| agreed.get(&(*f as u64)).is_none_or(|a| a & *what != *what));
            if lost.is_empty() {
                continue;
            }
            let what = lost.iter().map(|(f, what)| (*f as u64, *what)).collect();
            let lost = Lost { frames: lost.into_iter().collect() };
            let tc = project.timecode();
            let at = lost.said(|f| tc.label(project.frame_rate.frames(f)));
            let (map, clip) = (map.into(), named_in(project, &c.id));
            out.push(Uncovered { map, place: place.clone(), what, clip, frames: lost.frames.len(), at });
        }
    }
}

/// A sequence, and what it is seen in.
struct Sequence<'a> {
    planned: &'a Project,
    around: Around<'a>,
}

type Around<'a> = Option<(&'a Sequence<'a>, &'a Drawn<'a>)>;

impl<'a> Sequence<'a> {
    /// What else is drawn while a clip is.
    fn others(&self, d: &Drawn<'_>) -> impl Iterator<Item = Drawn<'a>> {
        let id = d.clip.id.clone();
        drawn(self.planned, d.frames).filter(move |o| o.clip.id != id)
    }

    /// When something that has the same film in it is seen where a clip is not: below it, on its own track (a
    /// wipe's other side), or above and mixed with what it is over. Around its sequence: always.
    fn same_film(&self, d: &Drawn<'_>) -> Vec<(i64, i64)> {
        let own = films(d.plays);
        let meets = |s: &Sequence<'a>, d: &Drawn<'_>| -> Vec<(i64, i64)> {
            let mixed = |c: &Clip| c.effects.as_ref().is_some_and(|e| e.blend.as_ref().is_some_and(|b| b != "normal"));
            let there = s.others(d).filter(|o| o.clip.track.index() <= d.clip.track.index() || mixed(o.clip));
            there.filter(|o| films(o.plays).meets(&own)).map(|o| o.frames).collect()
        };
        let mut around = self.around;
        while let Some((s, nest)) = around {
            if !meets(s, nest).is_empty() {
                return vec![(i64::MIN, i64::MAX)];
            }
            around = s.around;
        }
        meets(self, d)
    }

    /// Whether anything that is done to what a clip shows can hide it: on the clip, by an adjustment layer above
    /// it, or in the sequences around it.
    fn is_hidden(&self, d: &Drawn<'_>) -> bool {
        let above = |o: &Drawn<'_>| matches!(o.plays, Plays::Adjusts) && o.clip.track.index() > d.clip.track.index();
        can_hide(d.clip)
            || self.others(d).any(|o| above(&o) && can_hide(o.clip))
            || self.around.is_some_and(|(s, nest)| s.is_hidden(nest))
    }

    /// Why nothing hidden can appear in the frames in which a mask lost its thing. This is the whole list of what
    /// is known to be harmless: what is not here is asked about. So asking once too often is possible (a blurred
    /// background is blurred all over when the thing is lost), and not asking is not. A switched-off clip, mask or
    /// correction is not drawn and does not come here ([`needed`]).
    fn harmless(&self, d: &Drawn<'_>, m: &Mask) -> Option<Harmless> {
        let c = d.clip;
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
            // With another colour or without, the thing is seen. (Unless something else hides: that may go by
            // the colour, and take only what has the one or the other.)
            (_, Some(_)) if !self.is_hidden(d) => Some(Harmless::Always),
            _ => None,
        }
    }

    /// A clip as an agreement names it: with everything that is drawn while it is, here and in the sequences
    /// around. Whatever is changed of that, the agreement is to something else.
    fn place(&self, d: &Drawn<'_>) -> String {
        let around = self.around.map(|(s, nest)| s.place(nest));
        let others: Vec<Value> = self.others(d).map(|o| look(&o)).collect();
        let sum = sha2::Sha256::digest(json!([around, self.planned.name, look(d), others]).to_string());
        sum[..8].iter().map(|b| format!("{b:02x}")).collect()
    }
}

/// All that is known of how a clip looks, but its media's own colour.
fn look(d: &Drawn<'_>) -> Value {
    let plays = match d.plays {
        Plays::Nest(child) => drawn(&planned(child), ALL).map(|c| look(&c)).collect(),
        Plays::File(m) => json!([m.path, m.src, m.original_src]),
        Plays::Adjusts | Plays::Made | Plays::Unknown => Value::Null,
    };
    json!([d.clip, plays])
}

/// The files whose pictures a clip can show.
#[derive(Clone, Debug, Default)]
struct Films {
    /// The name of each, and what it is if it is there.
    files: BTreeSet<(String, Option<Content>)>,
    /// Others that nobody knows of as well: it may be any.
    any: bool,
}

impl Films {
    /// Whether they can show the same. (That two files are of the same scene is not known.)
    fn meets(&self, other: &Films) -> bool {
        let none = |f: &Films| !f.any && f.files.is_empty();
        // (A path can be written in many ways: where the file is not there, its name is enough.)
        let same = |(a, is): &(String, Option<Content>), (b, was): &(String, Option<Content>)| match (is, was) {
            (Some(is), Some(was)) => is.is(was),
            _ => a == b,
        };
        !none(self)
            && !none(other)
            && (self.any || other.any || self.files.iter().any(|a| other.files.iter().any(|b| same(a, b))))
    }
}

/// (All that a nested sequence ever shows.)
fn films(plays: Plays<'_>) -> Films {
    match plays {
        Plays::Nest(child) => drawn(&planned(child), ALL).fold(Films::default(), |mut all, c| {
            let of = films(c.plays);
            all.files.extend(of.files);
            Films { any: all.any || of.any, ..all }
        }),
        Plays::File(m) => files(m),
        Plays::Adjusts | Plays::Made => Films::default(),
        Plays::Unknown => Films { any: true, ..Default::default() },
    }
}

fn files(m: &Media) -> Films {
    let all = [m.path.as_ref(), Some(&m.src), m.original_src.as_ref()].into_iter().flatten().filter(|n| !n.is_empty());
    let name = |p: &str| p.rsplit(['/', '\\']).next().unwrap_or(p).to_lowercase();
    let files: BTreeSet<_> = all.map(|p| (name(p), Content::known(p.as_ref()).ok())).collect();
    Films { any: files.is_empty(), files }
}

/// What of it the user is told, a line for each clip: in which frames. (What the mask is for may be the other way
/// round, a blurred background or a title behind the thing: it is said that something may be seen.)
pub fn told(all: &[Uncovered]) -> String {
    let one = |u: &Uncovered| {
        let n = if u.frames == 1 { "one frame".into() } else { format!("{} frames", u.frames) };
        format!(
            "{}: what the magic mask is on was not found in {n} ({}). Something that is hidden may be seen there.",
            u.clip, u.at
        )
    };
    // (A sequence that is nested twice is said once.)
    let mut said: Vec<String> = Vec::new();
    all.iter().map(one).for_each(|s| {
        if !said.contains(&s) {
            said.push(s)
        }
    });
    said.join("\n")
}

/// How an export's question ends, when that is all that holds it up.
pub const LIKE_THIS: &str = "Export it like this?";
/// What a refusal says before what is asked when its reason is gone.
pub const ASKED_THEN: &str = "When that is there, this will be asked about:";

/// An export that lacks nothing else asks whether what is uncovered may be seen; one that is refused for
/// `why` says that as well, so that both are known at once. (The answer is [`Maps::agree`].)
pub(crate) fn asked(why: Result<(), String>, project: &Project, maps: &Maps, frames: (i64, i64)) -> Result<(), String> {
    match (why, told(&uncovered(project, maps, frames))) {
        (why, said) if said.is_empty() => why,
        (Ok(()), said) => Err(format!("{said}\n{LIKE_THIS}")),
        (Err(why), said) => Err(format!("{why}\n{ASKED_THEN}\n{said}")),
    }
}

enum Harmless {
    /// Whatever else there is.
    Always,
    /// As long as nothing else shows the same film.
    Without,
}

/// Whether a value is 0 at every time. (Between keys that are all 0 it is 0, whatever their curves.)
fn is_nought(c: &Clip, key: &str, own: Option<f64>, default: f64) -> bool {
    match c.keyframes.as_ref().and_then(|k| k.get(key)).filter(|k| !k.is_empty()) {
        Some(keys) => keys.iter().all(|k| k.value == 0.0),
        None => own.unwrap_or(default) == 0.0,
    }
}

/// Whether anything a clip has can hide something of what it is done to: a blur, a mosaic, a key, a correction
/// that leaves no dark and light, and what is not known here.
fn can_hide(c: &Clip) -> bool {
    /// Two greys, and how much of the difference between them is left at least.
    const GREYS: [f32; 2] = [0.3, 0.6];
    const LEFT: f64 = 0.25;
    let effects = c.effects.as_ref().is_some_and(|e| {
        !e.extra.is_empty() || e.key.as_ref().is_some_and(|k| k.enabled != Some(false) || !k.extra.is_empty())
    });
    let own = c.finish.as_ref();
    let nought = |f: &str| is_nought(c, &format!("{}{f}", finish::PREFIX), own.and_then(|o| o.value(f)), 0.0);
    let keyed = |of: &str| c.keyframes.iter().flatten().any(|(name, k)| name.starts_with(of) && !k.is_empty());
    let finish = own.is_some_and(|f| !f.extra.is_empty() || f.luma_key.is_some())
        || keyed("finish.lumaKey.")
        || !["blur.amount", "mosaic.amount", "glow.amount"].into_iter().all(nought);
    if effects || finish {
        return true;
    }
    let on: Vec<&Secondary> = secondary::list(c).iter().filter(|s| s.is_on()).collect();
    let hides = |s: &&Secondary| {
        let known = s.extra.is_empty() && s.correction.as_ref().is_none_or(|c| c.extra.is_empty());
        let nought = |f: &str| is_nought(c, &secondary::key(s.id, f), s.value(f), 0.0);
        !known || !nought("mosaic") || !nought("blur")
    };
    if on.iter().any(hides) {
        return true;
    }
    let left = |all: &[&Correction]| {
        let after = |grey: f32| {
            let v = all.iter().fold([grey; 3], |v, c| crate::secondary::correction(c).apply(v, false));
            crate::colour::LUMA.iter().zip(v).map(|(k, v)| k * f64::from(v)).sum::<f64>()
        };
        (after(GREYS[1]) - after(GREYS[0])).abs()
    };
    // Each by itself, for one may take what another does not, where its keys make it the worst; and all of these.
    let worst = |s: &&Secondary| {
        let ways = at_its_keys(c, s);
        ways.into_iter().min_by(|a, b| left(&[a]).total_cmp(&left(&[b]))).unwrap_or_default()
    };
    let worst: Vec<Correction> = on.iter().map(worst).collect();
    let all: Vec<&Correction> = worst.iter().collect();
    let least = LEFT * f64::from(GREYS[1] - GREYS[0]);
    !all.is_empty() && (left(&all) < least || all.iter().any(|c| left(&[c]) < least))
}

/// A correction as it is, or with the lowest and the highest that the keys give each of its values.
fn at_its_keys(c: &Clip, s: &Secondary) -> Vec<Correction> {
    let mut ways = vec![s.clone()];
    for (name, low, high, _) in secondary::FIELDS.into_iter().filter(|f| !f.0.starts_with("window.")) {
        let keys = c.keyframes.as_ref().and_then(|k| k.get(&secondary::key(s.id, name)));
        let Some(keys) = keys.filter(|k| !k.is_empty()) else { continue };
        // (A curve with handles goes beyond its keys.)
        let free = keys.iter().any(|k| k.interp.as_deref() == Some("bezier") || k.in_handle.or(k.out_handle).is_some());
        let of = |from: f64, by: fn(f64, f64) -> f64| keys.iter().map(|k| k.value.clamp(low, high)).fold(from, by);
        let ends = if free { [low, high] } else { [of(high, f64::min), of(low, f64::max)] };
        let with = |w: &Secondary, v: f64| {
            let mut w = w.clone();
            w.set(name, Some(v));
            w
        };
        ways = ways.iter().flat_map(|w| ends.map(|v| with(w, v))).collect();
    }
    ways.into_iter().map(|w| w.correction.unwrap_or_default()).collect()
}
