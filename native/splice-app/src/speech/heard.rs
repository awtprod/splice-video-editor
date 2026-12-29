//! What is said in a sequence: the words of the clips that are heard, where they are in it, taken
//! from their files' transcripts. It follows cuts, speed, mutes, nested sequences, subclips and
//! multicam clips. A clip that plays backwards, or whose ramp is silent, says nothing.
//!
//! And where words can be cut out. A cut takes the words, and beside them only what is known to be
//! quiet: from the transcript of the very clip they are in, as long as nothing else is heard or
//! shown there and no other clip begins or ends ([`Room`]). A gap, or a clip nobody has
//! transcribed, is a wall.

use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use splice_model::edit::{curves, is_blend, ops, transition_before, transition_length};
use splice_model::editorial;
use splice_model::schema::{Clip, ClipKind, Media, TrackRef};
use splice_model::{ClipId, FrameRate, Project, Time, ValidProject};
use splice_speech::Word;
use splice_speech::find::{self, Cut, Found, Pause, Quiet};
use splice_speech::store::Transcript;

use super::jobs::Source;

/// What is known of a source when it is asked for.
pub enum Have {
    Words(Arc<Transcript>),
    Nothing,
    /// It is being looked for.
    Looking,
}

/// Where a word comes from: its number in the transcript of one of the sources, and the clip.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Origin {
    pub source: u32,
    pub word: u32,
    pub clip: u32,
    /// Which of [`Said::rooms`].
    pub room: u32,
}

/// A clip that is heard.
#[derive(Clone, Debug)]
pub struct Speaker {
    pub clip: ClipId,
    pub track: TrackRef,
    pub locked: bool,
    /// Its track goes along with every ripple.
    synced: bool,
    /// The tracks of the clip and of those linked to it: an edit of its words is about them.
    lanes: Vec<TrackRef>,
}

/// Where the words of a clip may be cut without harm to anything else. (`T`: seconds while it is put
/// together, then ms.)
#[derive(Clone, Debug)]
struct Room<T> {
    /// The clip.
    from: T,
    to: T,
    /// The clips that go together with it, by number: linked ones, the same moment of the same
    /// file, another recording of the same voice.
    own: Vec<u32>,
    /// What of it has a transcript, and nothing beside it is heard that has none.
    known: Vec<(T, T)>,
    /// Where another clip's picture or title is on, and whose.
    shown: Vec<(T, T, u32)>,
    /// Where other clips begin and end.
    edges: Vec<(T, u32)>,
}

/// A clip that is heard and that nobody can say the words of: it has no transcript, or can have none.
#[derive(Clone, Debug)]
struct Unknown<T> {
    from: T,
    to: T,
    name: String,
    /// The clip of the open sequence that it is, or is in.
    by: usize,
}

/// Words that go, and the stretch that goes with them.
#[derive(Clone, Debug, PartialEq)]
pub struct Gone {
    pub words: Range<usize>,
    pub from: Time,
    pub to: Time,
}

/// Why something is not ticked by itself.
#[derive(Clone, Debug, PartialEq)]
pub enum Doubt {
    /// This word of somebody else, on another track, would lose a part.
    Over(usize),
    /// This is heard meanwhile and would be cut, and nobody has transcribed it: its name and track.
    Unheard(String),
    /// A clip that is not the words' own is removed with them.
    Removes(String),
    Meant,
    Sound,
    Shown,
    Edge,
    Long,
}

impl Doubt {
    pub fn why(&self, said: &Said) -> String {
        match self {
            Doubt::Over(i) => {
                format!("“{}” is said on {} meanwhile and would be cut", said.words[*i].text, said.track(*i))
            }
            Doubt::Unheard(name) => format!("{name} is heard meanwhile, has no transcript, and would be cut"),
            Doubt::Removes(name) => format!("{name} lies in it and would be removed"),
            Doubt::Meant => "may be meant so".into(),
            Doubt::Sound => "something is heard in it".into(),
            Doubt::Shown => "something else is shown in it".into(),
            Doubt::Edge => "a clip begins or ends in it".into(),
            Doubt::Long => "long: something may happen in it".into(),
        }
    }
}

/// The words of a sequence in the order they are said, ms from its beginning.
#[derive(Default)]
pub struct Said {
    pub words: Vec<Word>,
    pub of: Vec<Origin>,
    /// Where something else is heard, ms.
    pub sounds: Vec<(u32, u32)>,
    rooms: Vec<Room<u32>>,
    /// Until when the words up to each one last, and the sounds.
    ends: Vec<u32>,
    sound_ends: Vec<u32>,
    pub sources: Vec<Source>,
    pub clips: Vec<Speaker>,
    /// What is heard and not known, by when it begins; `by` is one of [`Self::clips`].
    unknown: Vec<Unknown<u32>>,
    /// What is heard in it and has a transcript, and what has none.
    pub media: Vec<(Source, Arc<Media>)>,
    pub missing: Vec<(Source, Arc<Media>)>,
    /// Some of it is still being looked for.
    pub looking: bool,
}

/// A word on its way through nests and speeds, seconds.
#[derive(Clone, Copy)]
struct Placed {
    from: f64,
    to: f64,
    source: u32,
    word: u32,
    /// Which of its strand's rooms.
    room: u32,
}

/// What one clip says.
struct Strand {
    clip: ClipId,
    track: TrackRef,
    from: f64,
    to: f64,
    words: Vec<Placed>,
    sounds: Vec<(f64, f64)>,
    /// (A nest has those of what is in it.)
    rooms: Vec<Room<f64>>,
    /// Which of the clips beside it.
    at: usize,
}

/// What is said in a sequence, and where something is heard that nobody has transcribed.
#[derive(Default)]
struct Level {
    strands: Vec<Strand>,
    unknown: Vec<Unknown<f64>>,
    /// The clips (and their tracks) that the unknown is of.
    clips: Vec<(ClipId, TrackRef)>,
}

/// A clip as the others beside it see it.
struct Beside {
    from: f64,
    to: f64,
    /// Its picture is on, and from when to when: also in the transitions at its ends.
    shown: Option<(f64, f64)>,
    group: u32,
}

/// Whether each clip of a project can be heard, as the mixer has it.
fn audible(p: &Project) -> impl Fn(&Clip) -> bool + '_ {
    let muted = p.extra.get("renderOptions").and_then(|o| o.get("mutedTracks")).and_then(|m| m.get("audio"));
    let muted = muted.and_then(|v| v.as_bool()) == Some(true);
    let solo = p.track_mix.as_ref().is_some_and(|m| m.values().any(|t| t.solo == Some(true)));
    move |c| {
        let mix = p.track_mix.as_ref().and_then(|m| m.get(&c.track.signed().to_string()));
        let keyed = c.keyframes.as_ref().and_then(|k| k.get("volume")).is_some_and(|k| !k.is_empty());
        !muted
            && c.kind != ClipKind::Title
            && c.is_enabled()
            && !(c.kind == ClipKind::Video && c.embedded_audio == Some(false))
            && mix.is_none_or(|t| t.mute != Some(true))
            && (!solo || mix.is_some_and(|t| t.solo == Some(true)))
            && (keyed || c.volume != Some(0.0))
    }
}

struct Walk<'a> {
    names: &'a dyn Fn(&Media, Option<usize>) -> Source,
    have: &'a mut dyn FnMut(&Source) -> Have,
    said: Said,
    /// The sources that were asked about, with their number in [`Said::sources`].
    asked: HashMap<Source, Option<(u32, Arc<Transcript>)>>,
    /// Nested sequences that were gone through.
    nests: HashMap<*const Project, Rc<Level>>,
    /// How many groups of clips have a number.
    groups: u32,
}

/// Where a clip's source times are in its sequence.
struct Map<'a> {
    clip: &'a Clip,
    rate: FrameRate,
    ramp: bool,
    /// The source it plays, seconds.
    from: f64,
    to: f64,
}

impl<'a> Map<'a> {
    fn new(clip: &'a Clip, rate: FrameRate) -> Map<'a> {
        let ramp = curves::ramp_points(clip).is_some();
        let from = clip.source_in.as_secs_f64();
        let long = if ramp {
            curves::source_delta(clip, Time::ZERO, clip.duration).as_secs_f64()
        } else {
            clip.duration.as_secs_f64() * clip.speed()
        };
        Map { clip, rate, ramp, from, to: from + long }
    }

    fn at(&self, source: f64) -> f64 {
        let start = self.clip.start.as_secs_f64();
        let long = self.clip.duration.as_secs_f64();
        let local = if source <= self.from {
            0.0
        } else if source >= self.to {
            long
        } else if self.ramp {
            let t = Time::from_secs_f64(source).unwrap_or(Time::ZERO);
            ops::local_for(self.clip, self.rate, t).map_or(long, Time::as_secs_f64)
        } else {
            (source - self.from) / self.clip.speed()
        };
        start + local.clamp(0.0, long)
    }

    /// A word is the clip's if its middle is.
    fn has(&self, from: f64, to: f64) -> bool {
        (self.from..self.to).contains(&((from + to) / 2.0))
    }
}

impl Walk<'_> {
    fn transcript(&mut self, m: &Arc<Media>, stream: Option<usize>) -> Option<(u32, Arc<Transcript>)> {
        let source = (self.names)(m, stream);
        if let Some(known) = self.asked.get(&source) {
            return known.clone();
        }
        let got = match (self.have)(&source) {
            Have::Words(t) => {
                self.said.sources.push(source.clone());
                self.said.media.push((source.clone(), m.clone()));
                Some((self.said.sources.len() as u32 - 1, t))
            }
            Have::Nothing => {
                self.said.missing.push((source.clone(), m.clone()));
                None
            }
            Have::Looking => {
                self.said.looking = true;
                None
            }
        };
        self.asked.insert(source, got.clone());
        got
    }

    fn level(&mut self, p: &Project) -> Level {
        let mut out = Level::default();
        let expanded = editorial::expand_multicam(p).ok().flatten();
        let clips: Vec<Arc<Clip>> = match &expanded {
            Some(e) => e.clips.clone(),
            None => p.clips.iter().cloned().collect(),
        };
        let original = |c: &Clip| expanded.as_ref().and_then(|e| e.original_of(&c.id)).unwrap_or(&c.id).clone();
        let mut beside = self.beside(p, &clips, &original);
        let heard = audible(p);
        for (at, c) in clips.iter().enumerate().filter(|(_, c)| heard(c)) {
            let (from, to) = (c.start.as_secs_f64(), c.end().as_secs_f64());
            let name = p.media_of(c).map(|m| m.name.clone()).unwrap_or_default();
            let by = out.clips.len();
            let unknown = Unknown { from, to, name, by };
            out.clips.push((original(c), c.track));
            let Ok(c) = editorial::resolve_subclip_clip(p, c) else {
                out.unknown.push(unknown);
                continue;
            };
            let Some(m) = p.media_of(&c) else { continue };
            if (m.nested_project.is_none() && m.multicam.is_none() && m.audio_channels.unwrap_or(0) == 0)
                || m.still == Some(true)
            {
                continue;
            }
            let map = Map::new(&c, p.frame_rate);
            if map.ramp && c.effects.as_ref().and_then(|e| e.speed_audio.as_deref()) == Some("mute") {
                continue;
            }
            // (Heard, and nobody can say what it is.)
            if m.multicam.is_some() || m.native_generator.is_some() || c.is_reverse() {
                out.unknown.push(unknown);
                continue;
            }
            let own = vec![beside[at].group];
            let room = Room { from, to, own, known: vec![(from, to)], shown: Vec::new(), edges: Vec::new() };
            let clip = original(&c);
            let mut s =
                Strand { clip, track: c.track, from, to, words: Vec::new(), sounds: Vec::new(), rooms: vec![room], at };
            let part = |a: f64, b: f64| Some((map.at(a), map.at(b))).filter(|(a, b)| b > a);
            if let Some(nested) = m.nested_project.as_deref() {
                let inside = match self.nests.get(&std::ptr::from_ref(nested)) {
                    Some(known) => known.clone(),
                    None => {
                        let new = Rc::new(self.level(nested));
                        self.nests.insert(nested, new.clone());
                        new
                    }
                };
                out.unknown.extend(inside.unknown.iter().filter_map(|u| {
                    let (from, to) = part(u.from, u.to)?;
                    Some(Unknown { from, to, name: u.name.clone(), by })
                }));
                let own = std::mem::take(&mut s.rooms).remove(0).own;
                for i in &inside.strands {
                    let first = s.rooms.len() as u32;
                    s.rooms.extend(i.rooms.iter().map(|r| r.through(&map, &own)));
                    let words = i.words.iter().filter(|w| map.has(w.from, w.to));
                    s.words.extend(words.map(|w| Placed {
                        from: map.at(w.from),
                        to: map.at(w.to),
                        room: first + w.room,
                        ..*w
                    }));
                    s.sounds.extend(i.sounds.iter().filter_map(|x| part(x.0, x.1)));
                }
                s.words.sort_by(|a, b| a.from.total_cmp(&b.from));
            } else {
                let stream = c.audio_stream.as_ref().or(m.audio_stream.as_ref());
                let stream = stream.and_then(|v| v.as_u64()).and_then(|n| usize::try_from(n).ok());
                let Some((source, t)) = self.transcript(m, stream) else {
                    out.unknown.push(unknown);
                    continue;
                };
                let ms = |t: u32| f64::from(t) / 1000.0;
                let first = t.words.partition_point(|w| ms(w.to) <= map.from);
                for (i, w) in t.words.iter().enumerate().skip(first) {
                    if ms(w.from) >= map.to {
                        break;
                    }
                    if map.has(ms(w.from), ms(w.to)) {
                        let (from, to) = (map.at(ms(w.from)), map.at(ms(w.to)));
                        s.words.push(Placed { from, to, source, word: i as u32, room: 0 });
                    }
                }
                s.sounds.extend(t.sounds.iter().filter_map(|x| part(ms(x.0), ms(x.1))));
            }
            out.strands.push(s);
        }
        out.strands.sort_by(|a, b| a.from.total_cmp(&b.from).then(a.track.cmp(&b.track)));
        // Recordings of one voice go together.
        for (a, b) in self.once(&mut out.strands) {
            let (a, b) = (beside[out.strands[a].at].group, beside[out.strands[b].at].group);
            beside.iter_mut().filter(|c| c.group == b).for_each(|c| c.group = a);
        }
        for s in &mut out.strands {
            let own = beside[s.at].group;
            for r in &mut s.rooms {
                if !r.own.contains(&own) {
                    r.own.push(own);
                }
                r.among(own, &beside, &out.unknown);
            }
        }
        out
    }

    /// The clips of a sequence, those that go together with one number.
    fn beside(&mut self, p: &Project, clips: &[Arc<Clip>], original: &dyn Fn(&Clip) -> ClipId) -> Vec<Beside> {
        let mut numbers: HashMap<String, u32> = HashMap::new();
        let mut groups: Vec<u32> = Vec::with_capacity(clips.len());
        let frame = p.frame_rate.frame().as_secs_f64();
        for c in clips {
            let from = original(c);
            // (A subclip is a part of its file.)
            let c = &editorial::resolve_subclip_clip(p, c).unwrap_or_else(|_| c.clone());
            let link = p.clip(&from).and_then(|c| c.link_group.as_ref()).map(|g| format!("link {g}"));
            // The same moment of the same file (a clip whose sound was taken off it).
            let same = c.media_id.as_ref().map(|m| {
                let at = c.source_in.as_secs_f64() - c.start.as_secs_f64() * c.speed();
                format!("file {m} {:.0} {} {}", at / frame, c.speed(), c.is_reverse())
            });
            let same = same.filter(|_| curves::ramp_points(c).is_none());
            let names: Vec<String> = [Some(format!("clip {from}")), link, same].into_iter().flatten().collect();
            let known: Vec<u32> = names.iter().filter_map(|n| numbers.get(n).copied()).collect();
            let group = known.first().copied().unwrap_or_else(|| {
                self.groups += 1;
                self.groups
            });
            if known.iter().any(|k| *k != group) {
                numbers.values_mut().chain(&mut groups).filter(|g| known.contains(g)).for_each(|g| *g = group);
            }
            groups.push(group);
            numbers.extend(names.into_iter().map(|n| (n, group)));
        }
        let shown = |c: &Clip| {
            c.kind != ClipKind::Audio && c.is_enabled() && p.media_of(c).is_none_or(|m| m.adjustment != Some(true))
        };
        let of = |(c, group): (&Arc<Clip>, u32)| {
            let (from, to) = (c.start.as_secs_f64(), c.end().as_secs_f64());
            Beside { from, to, shown: shown(c).then_some((from, to)), group }
        };
        let mut out: Vec<Beside> = clips.iter().zip(groups).map(of).collect();
        // In a transition both pictures are on, each past its own end.
        let at = |c: &Clip, t: Time| (c.lane(), p.frame_rate.frame_round(t));
        let ends: HashMap<_, usize> = clips.iter().enumerate().map(|(i, c)| (at(c, c.end()), i)).collect();
        for (i, c) in clips.iter().enumerate().filter(|(_, c)| is_blend(&c.transition_kind())) {
            let head = (c.start - transition_before(p, c)).as_secs_f64();
            let tail = head + transition_length(p, c).as_secs_f64();
            if let Some(s) = &mut out[i].shown {
                s.0 = s.0.min(head);
            }
            if let Some(s) = ends.get(&at(c, c.start)).and_then(|before| out[*before].shown.as_mut()) {
                s.1 = s.1.max(tail);
            }
        }
        out
    }

    /// Two clips that say the same at the same time are one voice in two recordings (a camera's own
    /// sound beside the recorder's, one microphone that hears the other): it is written once, from
    /// the one that says more. Which are such, by their numbers.
    fn once(&self, all: &mut [Strand]) -> Vec<(usize, usize)> {
        const SAME: f64 = 0.5;
        let text = |w: &Placed| {
            let t = &self.asked.get(&self.said.sources[w.source as usize]).and_then(Option::as_ref).expect("known").1;
            splice_speech::words::plain(&t.words[w.word as usize].text)
        };
        let mut pairs = Vec::new();
        for i in 0..all.len() {
            // (They are in the order they begin.)
            for j in i + 1..all.len() {
                if all[j].from >= all[i].to {
                    break;
                }
                if all[i].words.is_empty() || all[j].words.is_empty() {
                    continue;
                }
                let (few, many) = if all[j].words.len() > all[i].words.len() { (i, j) } else { (j, i) };
                let (mut beside, mut at) = (Vec::new(), 0);
                for (n, w) in all[few].words.iter().enumerate() {
                    let other = &all[many].words;
                    while other.get(at).is_some_and(|o| o.to <= w.from) {
                        at += 1;
                    }
                    let over: Vec<&Placed> = other[at..].iter().take_while(|o| o.from < w.to).collect();
                    if !over.is_empty() {
                        beside.push((n, over.iter().any(|o| text(o) == text(w))));
                    }
                }
                let same = beside.iter().filter(|b| b.1).count();
                let one = same as f64 >= beside.len() as f64 * SAME;
                if one && same > 0 {
                    pairs.push((i, j));
                }
                let gone: std::collections::HashSet<usize> =
                    beside.iter().filter(|b| one || b.1).map(|b| b.0).collect();
                let mut n = 0;
                all[few].words.retain(|_| {
                    n += 1;
                    !gone.contains(&(n - 1))
                });
            }
        }
        pairs
    }
}

impl Room<f64> {
    /// The room as it is where a clip plays the sequence it is in.
    fn through(&self, map: &Map, own: &[u32]) -> Room<f64> {
        let part = |a: f64, b: f64| Some((map.at(a), map.at(b))).filter(|(a, b)| b > a);
        Room {
            from: map.at(self.from),
            to: map.at(self.to),
            own: self.own.iter().chain(own).copied().collect(),
            known: self.known.iter().filter_map(|k| part(k.0, k.1)).collect(),
            shown: self.shown.iter().filter_map(|k| part(k.0, k.1).map(|(a, b)| (a, b, k.2))).collect(),
            edges: self.edges.iter().filter(|e| map.from < e.0 && e.0 < map.to).map(|e| (map.at(e.0), e.1)).collect(),
        }
    }

    /// Among other clips, those of its `group` aside, and where something unknown is heard.
    fn among(&mut self, group: u32, clips: &[Beside], unknown: &[Unknown<f64>]) {
        for c in clips.iter().filter(|c| c.group != group) {
            if c.from < self.to && c.to > self.from {
                self.edges.extend([c.from, c.to].map(|t| (t, c.group)));
            }
            if let Some((from, to)) = c.shown.filter(|s| s.0 < self.to && s.1 > self.from) {
                self.shown.push((from, to, c.group));
            }
        }
        for u in unknown.iter().filter(|u| u.from < self.to && u.to > self.from) {
            let left =
                |k: &(f64, f64)| [(k.0, k.1.min(u.from)), (k.0.max(u.to), k.1)].into_iter().filter(|k| k.1 > k.0);
            self.known = self.known.iter().flat_map(left).collect();
        }
    }

    fn in_ms(&self) -> Room<u32> {
        let mut edges: Vec<(u32, u32)> = self.edges.iter().map(|e| (ms(e.0), e.1)).collect();
        edges.sort_unstable();
        Room {
            from: ms(self.from),
            to: ms(self.to),
            own: self.own.clone(),
            known: self.known.iter().map(|k| (ms(k.0), ms(k.1))).collect(),
            shown: self.shown.iter().map(|k| (ms(k.0), ms(k.1), k.2)).collect(),
            edges,
        }
    }
}

impl Room<u32> {
    /// Since when it is quiet before `at`, as far as this clip's transcript and the clips beside it go.
    fn before(&self, at: u32) -> u32 {
        let Some(known) = self.known.iter().find(|k| k.0 < at && at <= k.1) else { return at };
        let edge = self.edges.partition_point(|e| e.0 <= at).checked_sub(1).map_or(0, |i| self.edges[i].0);
        self.shown.iter().filter(|s| s.0 < at).map(|s| s.1.min(at)).fold(known.0.max(edge), u32::max)
    }

    /// Until when it is quiet after `at`.
    fn after(&self, at: u32) -> u32 {
        let Some(known) = self.known.iter().find(|k| k.0 <= at && at < k.1) else { return at };
        let edge = self.edges.get(self.edges.partition_point(|e| e.0 < at)).map_or(u32::MAX, |e| e.0);
        self.shown.iter().filter(|s| s.1 > at).map(|s| s.0.max(at)).fold(known.1.min(edge), u32::min)
    }
}

/// How the time between two words is known.
struct Between {
    /// All of it from transcripts.
    known: bool,
    /// Another clip's picture is on in it.
    shown: bool,
    /// One begins or ends in it.
    turns: bool,
    /// Another clip begins or ends in it.
    edge: bool,
    /// The words' own clip does.
    end: bool,
}

/// The time from the end of a word in the room `a` to a word in `b`.
fn between(a: &Room<u32>, b: &Room<u32>, from: u32, to: u32) -> Between {
    let mut at = from;
    // (Sound is known in ms and clips end on frames.)
    const SLACK: u32 = 1;
    while at < to {
        let all = a.known.iter().chain(&b.known);
        match all.filter(|k| k.0 <= at + SLACK && k.1 > at + SLACK).map(|k| k.1).max() {
            Some(end) => at = end,
            None if at + SLACK >= to => break,
            None => return Between { known: false, shown: false, turns: false, edge: false, end: false },
        }
    }
    let others = |r: &Room<u32>, g: u32| !r.own.contains(&g);
    let shown = |r: &Room<u32>, o: &Room<u32>| {
        r.shown.iter().any(|s| s.0.max(r.from) < to && s.1.min(r.to) > from && others(o, s.2))
    };
    let turns = |r: &Room<u32>, o: &Room<u32>| {
        r.shown.iter().any(|s| [s.0, s.1].iter().any(|t| from < *t && *t < to) && others(o, s.2))
    };
    let edge = |r: &Room<u32>, o: &Room<u32>| r.edges.iter().any(|e| from < e.0 && e.0 < to && others(o, e.1));
    let ends = |r: &Room<u32>| [r.from, r.to].iter().any(|e| from < *e && *e < to);
    Between {
        known: true,
        shown: shown(a, b) || shown(b, a),
        turns: turns(a, b) || turns(b, a),
        edge: edge(a, b) || edge(b, a),
        end: ends(a) || ends(b),
    }
}

/// What is said in `p`. `names` says what a media item's sound is called, `have` what is known of it.
pub fn said(
    p: &Project,
    names: &dyn Fn(&Media, Option<usize>) -> Source,
    have: &mut dyn FnMut(&Source) -> Have,
) -> Said {
    let mut walk = Walk { names, have, said: Said::default(), asked: HashMap::new(), nests: HashMap::new(), groups: 0 };
    let Level { strands: all, unknown, clips } = walk.level(p);
    let Walk { mut said, asked, .. } = walk;
    let transcripts: Vec<Arc<Transcript>> =
        said.sources.iter().map(|s| asked[s].as_ref().expect("it has words").1.clone()).collect();
    let speaker = |id: &ClipId, track: TrackRef| {
        // (Of a multicam clip its sound.)
        let clip = p.clip(id);
        let locked = clip.is_some_and(|c| p.track_locked(&c.kind, c.track));
        let synced = clip.is_some_and(|c| p.sync_locked(&c.kind, c.track));
        let partners = clip.map(|c| splice_model::edit::partners_within(p, c, true)).unwrap_or_default();
        let lanes = clip.into_iter().chain(partners).map(|c| c.track).collect();
        Speaker { clip: id.clone(), track, locked, synced, lanes }
    };
    let mut words: Vec<(Placed, u32)> = Vec::new();
    for s in all {
        let (n, room) = (said.clips.len() as u32, said.rooms.len() as u32);
        words.extend(s.words.iter().map(|w| (Placed { room: room + w.room, ..*w }, n)));
        said.rooms.extend(s.rooms.iter().map(Room::in_ms));
        said.sounds.extend(s.sounds.iter().map(|x| (ms(x.0), ms(x.1))));
        said.clips.push(speaker(&s.clip, s.track));
    }
    for u in unknown {
        let (id, track) = &clips[u.by];
        let by = said.clips.len();
        said.unknown.push(Unknown { from: ms(u.from), to: ms(u.to), name: u.name, by });
        said.clips.push(speaker(id, *track));
    }
    said.unknown.sort_by_key(|u| u.from);
    said.sounds.sort_unstable();
    words.sort_by(|a, b| a.0.from.total_cmp(&b.0.from));
    let mut last: Option<Origin> = None;
    for (w, clip) in words {
        let of = Origin { source: w.source, word: w.word, clip, room: w.room };
        let heard = &transcripts[w.source as usize].words[w.word as usize];
        let follows = last.is_some_and(|l| l.source == of.source && l.word + 1 == of.word);
        let (from, to) = (ms(w.from), ms(w.to));
        said.words.push(Word { from, to: to.max(from), glued: heard.glued && follows, ..heard.clone() });
        said.of.push(of);
        last = Some(of);
    }
    let until = |end: &mut u32, to: u32| {
        *end = to.max(*end);
        Some(*end)
    };
    said.ends = said.words.iter().map(|w| w.to).scan(0, until).collect();
    said.sound_ends = said.sounds.iter().map(|s| s.1).scan(0, until).collect();
    said
}

fn ms(t: f64) -> u32 {
    (t * 1000.0).round().clamp(0.0, f64::from(u32::MAX)) as u32
}

/// A time in ms as the model has it.
pub fn time(ms: u32) -> Time {
    Time::from_secs_f64(f64::from(ms) / 1000.0).unwrap_or(Time::ZERO)
}

/// The cut on frames: each end on the nearest one that leaves its neighbours whole, if there is one.
pub fn on_frames(c: &Cut, rate: FrameRate) -> Option<(Time, Time)> {
    // (A clip's end is on a frame, and here in whole ms.)
    let half = Time::from_secs_f64(0.0005).unwrap_or(Time::ZERO);
    let near = |at: u32, within: (u32, u32)| {
        let n = rate.frame_round(time(at));
        let low = rate.frame_ceil((time(within.0) - half).max(Time::ZERO));
        let high = rate.frame_floor(time(within.1) + half);
        rate.frames(if low <= high { n.clamp(low, high) } else { n })
    };
    let (from, to) = (near(c.from, c.from_within), near(c.to, c.to_within));
    (to > from).then_some((from, to))
}

/// A word may lose so much at a cut, ms: it is not heard.
const SLIGHTLY: u32 = 60;
/// Walls between words that are nearer than this do not part them, ms: nothing could be left there.
const NEAR: u32 = 150;
/// A pause longer than this is not shortened unasked, ms: something is likely done meanwhile.
const LONG: u32 = 10_000;

impl Said {
    fn room(&self, word: usize) -> &Room<u32> {
        &self.rooms[self.of[word].room as usize]
    }

    pub fn track(&self, word: usize) -> TrackRef {
        self.clips[self.of[word].clip as usize].track
    }

    /// The first word that lies after `at` ms, or in which it is.
    pub fn word_at(&self, at: u32) -> usize {
        self.words.partition_point(|w| w.to <= at)
    }

    /// The words between two times, those whose middle is.
    pub fn between(&self, from: Time, to: Time) -> Range<usize> {
        let (from, to) = (ms(from.as_secs_f64()), ms(to.as_secs_f64()));
        let first = self.words.partition_point(|w| (w.from + w.to) / 2 < from);
        first..self.words.partition_point(|w| (w.from + w.to) / 2 < to).max(first)
    }

    /// The word that ends last among some.
    fn last(&self, r: Range<usize>) -> usize {
        r.max_by_key(|i| self.words[*i].to).unwrap_or(0)
    }

    /// What is known to be quiet beside words that are said in one go.
    fn quiet(&self, r: &Range<usize>) -> Quiet {
        let last = self.last(r.clone());
        let (from, to) = (self.words[r.start].from, self.words[last].to);
        let (a, b) = (self.room(r.start), self.room(last));
        // Whatever is said or heard before and after them.
        let mut low = r.start.checked_sub(1).map_or(0, |i| self.ends[i]);
        let mut high = self.words.get(r.end).map_or(u32::MAX, |w| w.from);
        if low > to {
            high = to;
        }
        let n = self.sounds.partition_point(|s| s.0 < from);
        low = low.max(n.checked_sub(1).map_or(0, |i| self.sound_ends[i]));
        let n = self.sounds.partition_point(|s| s.0 < to);
        if n.checked_sub(1).is_some_and(|i| self.sound_ends[i] > to) {
            high = to;
        }
        high = high.min(self.sounds.get(n).map_or(u32::MAX, |s| s.0));
        let (low, high) = (a.before(from).max(low.min(from)), b.after(to).min(high.max(to)));
        Quiet { from: low, to: high, begins: low == a.from, ends: high == b.to }
    }

    /// Whether something is heard between two times, ms, that is no word.
    fn sounds(&self, from: u32, to: u32) -> bool {
        let n = self.sounds.partition_point(|s| s.0 < to);
        n.checked_sub(1).is_some_and(|n| self.sound_ends[n] > from)
    }

    /// The time between two words, and whether it goes along when both do: it is quiet, no more of it
    /// than each may take with it anyway, and nothing begins, ends or is heard in it.
    fn gap(&self, a: usize, b: usize) -> (u32, u32, Between, bool) {
        let from = self.words[a].to;
        let to = self.words[b].from.max(from);
        let how = between(self.room(a), self.room(b), from, to);
        let wall = !how.known || how.turns || how.edge && to - from > NEAR;
        let joins = !wall && to - from <= find::BEYOND && !self.sounds(from, to);
        (from, to, how, joins)
    }

    /// The stretches to take out so that these words go, each by itself: two that follow each other
    /// go in one cut only when no pause is between them ([`Self::gap`]).
    pub fn cuts(&self, words: &[Range<usize>], rate: FrameRate) -> Vec<Gone> {
        self.cuts_of(words, rate, false)
    }

    /// The same for words that somebody has chosen as one passage each: the pauses in it go too, as far
    /// as it is known what is in them. What lies between is told by [`Self::pauses_in`].
    pub fn cuts_whole(&self, passages: &[Range<usize>], rate: FrameRate) -> Vec<Gone> {
        self.cuts_of(passages, rate, true)
    }

    fn cuts_of(&self, words: &[Range<usize>], rate: FrameRate, whole: bool) -> Vec<Gone> {
        let mut all: Vec<Range<usize>> =
            words.iter().filter(|r| r.start < r.end && r.end <= self.words.len()).cloned().collect();
        all.sort_by_key(|r| (r.start, r.end));
        let mut one: Vec<Range<usize>> = Vec::with_capacity(all.len());
        for r in all {
            match one.last_mut() {
                Some(l) if r.start <= l.end => l.end = l.end.max(r.end),
                _ => one.push(r),
            }
        }
        let mut out: Vec<Gone> = Vec::with_capacity(one.len());
        for r in one {
            let mut from = r.start;
            let mut last = r.start;
            for i in r.start + 1..=r.end {
                if i < r.end {
                    let (end, next, how, joins) = self.gap(last, i);
                    let passage = || whole && words.iter().any(|r| r.start < i && i < r.end);
                    if joins || how.known && !(how.edge && next - end > NEAR) && passage() {
                        last = if self.words[i].to > end { i } else { last };
                        continue;
                    }
                }
                let words = from..i;
                let cut = find::cut(self.words[from].from, self.words[last].to, self.quiet(&words));
                if let Some((a, b)) = on_frames(&cut, rate) {
                    match out.last_mut() {
                        Some(l) if a <= l.to => (l.to, l.words.end) = (l.to.max(b), i),
                        _ => out.push(Gone { words, from: a, to: b }),
                    }
                }
                (from, last) = (i, i);
            }
        }
        out
    }

    /// The pauses that go with a cut of a passage, and what is in them that is to be known.
    pub fn pauses_in(&self, g: &Gone) -> Vec<(u32, u32, Option<Doubt>)> {
        let mut out = Vec::new();
        let mut last = g.words.start;
        for i in g.words.clone().skip(1) {
            let (from, to, how, joins) = self.gap(last, i);
            if !joins {
                let what = [
                    (self.sounds(from, to), Doubt::Sound),
                    (how.shown, Doubt::Shown),
                    (how.edge || how.end, Doubt::Edge),
                ];
                out.push((from, to, what.into_iter().find(|d| d.0).map(|d| d.1)));
            }
            last = if self.words[i].to > self.words[last].to { i } else { last };
        }
        out
    }

    /// Whether a cut of words on `lanes` goes through a clip.
    fn moves(&self, clip: usize, lanes: &[TrackRef]) -> bool {
        let c = &self.clips[clip];
        !c.locked && (c.synced || c.lanes.iter().any(|l| lanes.contains(l)))
    }

    /// The tracks that an edit of these words is about.
    pub fn lanes(&self, words: impl IntoIterator<Item = Range<usize>>) -> Vec<TrackRef> {
        let clips: std::collections::BTreeSet<u32> = words.into_iter().flatten().map(|i| self.of[i].clip).collect();
        let mut out: Vec<TrackRef> = clips.iter().flat_map(|c| self.clips[*c as usize].lanes.iter().copied()).collect();
        out.sort();
        out.dedup();
        out
    }

    /// The first word that is not to go and would lose a part to a cut.
    pub fn harmed(&self, g: &Gone, goes: &dyn Fn(usize) -> bool, lanes: &[TrackRef]) -> Option<usize> {
        let (from, to) = (ms(g.from.as_secs_f64()), ms(g.to.as_secs_f64()));
        let first = self.ends.partition_point(|e| *e <= from);
        let mut near = (first..self.words.len()).take_while(|i| self.words[*i].from < to);
        near.find(|i| {
            let w = &self.words[*i];
            let lost = w.to.min(to).saturating_sub(w.from.max(from));
            // (Of a very short word less is heard.)
            lost > SLIGHTLY.min((w.to - w.from) / 3) && !goes(*i) && self.moves(self.of[*i].clip as usize, lanes)
        })
    }

    /// What is heard in a stretch that is cut and has no transcript: names and tracks.
    pub fn unheard(&self, from: Time, to: Time, lanes: &[TrackRef]) -> Vec<String> {
        // (Clips end on frames, and here in whole ms.)
        const SLACK: u32 = 1;
        let (from, to) = (ms(from.as_secs_f64()) + SLACK, ms(to.as_secs_f64()).saturating_sub(SLACK));
        let mut out: Vec<String> = Vec::new();
        for u in self.unknown.iter().take_while(|u| u.from < to).filter(|u| u.to > from && self.moves(u.by, lanes)) {
            let name = format!("“{}” on {}", u.name, self.clips[u.by].track);
            if !out.contains(&name) {
                out.push(name);
            }
        }
        out
    }

    /// What a cut removes entirely, by name: clips other than the words' own, and transitions; and the
    /// words' own clips.
    pub fn removed(&self, p: &ValidProject, g: &Gone, lanes: &[TrackRef]) -> (Vec<String>, Vec<String>) {
        let own: Vec<&Clip> =
            g.words.clone().filter_map(|i| p.clip(&self.clips[self.of[i].clip as usize].clip).map(|c| &**c)).collect();
        let speaks =
            |c: &Clip| own.iter().any(|s| s.id == c.id || (s.link_group.is_some() && s.link_group == c.link_group));
        let (own, others): (Vec<&Arc<Clip>>, Vec<_>) = within(p, g.from, g.to, lanes).partition(|c| speaks(c));
        let mut others = names(p, others);
        others.extend(transitions(p, g.from, g.to, lanes));
        (others, names(p, own))
    }

    /// Why a cut of words is left for the user to judge, if it does more than take them out. `cuts`:
    /// what goes for them; `goes` and `lanes`: all that is to go with them, and the tracks of all.
    pub fn doubt(
        &self,
        p: &ValidProject,
        words: &Range<usize>,
        cuts: &[Gone],
        goes: &dyn Fn(usize) -> bool,
        lanes: &[TrackRef],
    ) -> Option<Doubt> {
        let over = cuts.iter().find_map(|g| self.harmed(g, goes, lanes));
        // (Words of somebody else among them.)
        let among = || words.clone().find(|i| self.of[*i].source != self.of[words.start].source);
        if let Some(i) = over.or_else(among) {
            return Some(Doubt::Over(i));
        }
        let unheard = cuts.iter().find_map(|g| self.unheard(g.from, g.to, lanes).into_iter().next());
        let removes = || cuts.iter().find_map(|g| self.removed(p, g, lanes).0.into_iter().next());
        unheard.map(Doubt::Unheard).or_else(|| removes().map(Doubt::Removes))
    }

    /// Which of these can go unseen, and why the others are left to the user. What goes decides which
    /// tracks go along, and so what else is cut: each is judged with all that goes.
    pub fn judged(&self, p: &ValidProject, found: Vec<Found>) -> Vec<(Range<usize>, Option<Doubt>)> {
        let rate = p.frame_rate;
        let mut out: Vec<_> =
            found.into_iter().map(|f| (f.words, (!f.sure).then_some(Doubt::Meant))).collect::<Vec<_>>();
        loop {
            let goes: Vec<Range<usize>> = out.iter().filter(|r| r.1.is_none()).map(|r| r.0.clone()).collect();
            let (cuts, lanes) = (self.cuts(&goes, rate), self.lanes(goes.iter().cloned()));
            let going = |i: usize| goes.iter().any(|r| r.contains(&i));
            let mut again = false;
            for (words, doubt) in out.iter_mut().filter(|r| r.1.is_none()) {
                *doubt = self.doubt(p, words, cuts_of(&cuts, words), &going, &lanes);
                again |= doubt.is_some();
            }
            if again {
                continue;
            }
            // (What a cut would do to others is worth more to know than that it may be meant.)
            for (words, doubt) in out.iter_mut().filter(|r| r.1 == Some(Doubt::Meant)) {
                let cuts = self.cuts(std::slice::from_ref(words), rate);
                let mut lanes = lanes.clone();
                lanes.extend(self.lanes([words.clone()]));
                let going = |i: usize| words.contains(&i) || going(i);
                *doubt = self.doubt(p, words, &cuts, &going, &lanes).or(Some(Doubt::Meant));
            }
            return out;
        }
    }

    /// What was said again within each file: words of two files are never one said twice.
    pub fn repeats(&self) -> Vec<Found> {
        let mut out = Vec::new();
        for source in 0..self.sources.len() as u32 {
            let at: Vec<usize> = (0..self.words.len()).filter(|i| self.of[*i].source == source).collect();
            let words: Vec<Word> = at.iter().map(|i| self.words[*i].clone()).collect();
            for f in find::repeats(&words) {
                // (The same moment of the file, played twice, was not said twice.)
                let again = self.of[at[f.words.start]].word == self.of[at[f.words.end]].word;
                out.push(Found { words: at[f.words.start]..at[f.words.end], sure: f.sure && !again, ..f });
            }
        }
        out.sort_by_key(|f| (f.words.start, f.words.end));
        out
    }

    /// Why these words cannot be cut out.
    pub fn locked(&self, words: &[Range<usize>]) -> Result<(), String> {
        let locked = words.iter().flat_map(|r| r.clone()).find_map(|i| {
            let s = &self.clips[self.of.get(i)?.clip as usize];
            s.locked.then_some(s.track)
        });
        match locked {
            Some(t) => Err(format!("{t} is locked. Unlock it to cut words out of it.")),
            None => Ok(()),
        }
    }

    /// The pauses of `least` ms or more: only time that is known to be quiet, or to have a sound
    /// that is no word, from the transcripts of the clips the words beside it are in. And why one is
    /// not to be shortened without a look.
    pub fn pauses(&self, p: &ValidProject, least: u32) -> Vec<(Pause, Option<Doubt>)> {
        let mut out = Vec::new();
        let mut last = 0;
        for i in 1..self.words.len() {
            let (from, to) = (self.words[last].to, self.words[i].from);
            if to >= from.saturating_add(least.max(1)) {
                let b = between(self.room(last), self.room(i), from, to);
                let doubt = [
                    (self.sounds(from, to), Doubt::Sound),
                    (b.shown, Doubt::Shown),
                    (b.edge || b.end, Doubt::Edge),
                    (to - from > LONG, Doubt::Long),
                ];
                if b.known {
                    let doubt = doubt.into_iter().find(|d| d.0).map(|d| d.1);
                    out.push((Pause { before: i, from, to }, doubt));
                }
            }
            if self.words[i].to > self.words[last].to {
                last = i;
            }
        }
        // (A pause that begins or ends right at a cut may have the transition in it. They go in one
        // edit, on the tracks of all of them.)
        let sure = out.iter().filter(|(_, doubt)| doubt.is_none());
        let lanes = self.lanes(sure.map(|(pause, _)| pause.before - 1..pause.before + 1));
        for (pause, doubt) in out.iter_mut().filter(|(_, doubt)| doubt.is_none()) {
            // (A cut that leaves nothing is right at the edge, and in whole ms here.)
            let (from, to) = (time(pause.from.saturating_sub(1)), time(pause.to + 1));
            *doubt = transitions(p, from, to, &lanes).into_iter().next().map(Doubt::Removes);
        }
        out
    }

    /// What goes of these pauses when `keep` ms of each are left.
    pub fn shorter<'a>(&self, all: impl IntoIterator<Item = &'a Pause>, keep: u32, rate: FrameRate) -> Vec<Gone> {
        let cuts = all.into_iter().filter_map(|p| Some((p.before, on_frames(&p.cut(keep)?, rate)?)));
        cuts.map(|(i, (from, to))| Gone { words: i..i, from, to }).collect()
    }
}

/// Those of all cuts that are for these words.
pub fn cuts_of<'a>(all: &'a [Gone], words: &Range<usize>) -> &'a [Gone] {
    let first = all.partition_point(|g| g.words.end <= words.start);
    let n = all[first..].iter().take_while(|g| g.words.start < words.end).count();
    &all[first..first + n]
}

/// The clips that lie within a stretch and go with it.
fn within<'a>(p: &'a ValidProject, from: Time, to: Time, lanes: &'a [TrackRef]) -> impl Iterator<Item = &'a Arc<Clip>> {
    let slack = Time::from_secs_f64(0.0005).unwrap_or(Time::ZERO);
    let gone = p.clips.iter().filter(move |c| c.start >= from - slack && c.end() <= to + slack);
    gone.filter(move |c| ops::ripples(p, lanes, c))
}

fn names<'a>(p: &ValidProject, clips: impl IntoIterator<Item = &'a Arc<Clip>>) -> Vec<String> {
    let mut all: Vec<String> = Vec::new();
    for c in clips {
        let name = format!("the clip “{}” on {}", crate::agent::tools::clip_name(p, c), c.track);
        if !all.contains(&name) {
            all.push(name);
        }
    }
    all
}

/// The transitions that a cut takes off clips that stay, by name.
fn transitions(p: &ValidProject, from: Time, to: Time, lanes: &[TrackRef]) -> Vec<String> {
    let gone: Vec<_> = within(p, from, to, lanes).map(|c| &c.id).collect();
    let goes = |c: &&Arc<Clip>| {
        ops::ripples(p, lanes, c) && ops::transition_goes(p, c, from, to, true) && !gone.contains(&&c.id)
    };
    p.clips.iter().filter(goes).map(|c| crate::transition_look::into_clip(p, c)).collect()
}

/// The names of the clips and the transitions that these cuts remove entirely.
pub fn removed_by(p: &ValidProject, ranges: &[(Time, Time)], lanes: &[TrackRef]) -> Vec<String> {
    let mut all = names(p, ranges.iter().flat_map(|r| within(p, r.0, r.1, lanes)));
    all.extend(ranges.iter().flat_map(|r| transitions(p, r.0, r.1, lanes)));
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_clip_s_end_in_whole_ms_is_still_its_frame() {
        let rate = FrameRate::new(24000, 1001).unwrap();
        for frame in 1..200 {
            let (a, b) = (rate.frames(frame), rate.frames(frame + 40));
            // (Rounded up or down, as it happens.)
            let (from, to) = (ms(a.as_secs_f64()), ms(b.as_secs_f64()));
            let c = Cut { from, to, from_within: (from, from + 500), to_within: (to - 500, to) };
            assert_eq!(on_frames(&c, rate), Some((a, b)), "{frame}");
        }
    }
}
