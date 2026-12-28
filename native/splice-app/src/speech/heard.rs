//! What is said in a sequence: the words of the clips that are heard, where they are in it, taken
//! from their files' transcripts. It follows cuts, speed, mutes, nested sequences, subclips and
//! multicam clips. A clip that plays backwards, or whose ramp is silent, says nothing.

use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use splice_model::edit::{curves, ops};
use splice_model::editorial;
use splice_model::schema::{Clip, ClipKind, Media, TrackRef};
use splice_model::{ClipId, FrameRate, Project, Time};
use splice_speech::Word;
use splice_speech::find::Cut;
use splice_speech::store::Transcript;

use super::jobs::Source;

/// Nested deeper than this nothing is looked for.
const DEEPEST: usize = 16;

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
}

/// A clip that is heard.
#[derive(Clone, Debug)]
pub struct Speaker {
    pub clip: ClipId,
    pub track: TrackRef,
    pub locked: bool,
}

/// The words of a sequence in the order they are said, ms from its beginning.
#[derive(Default)]
pub struct Said {
    pub words: Vec<Word>,
    pub of: Vec<Origin>,
    /// Where something else is heard, ms.
    pub sounds: Vec<(u32, u32)>,
    pub sources: Vec<Source>,
    pub clips: Vec<Speaker>,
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
}

/// What one clip says.
struct Strand {
    clip: ClipId,
    track: TrackRef,
    from: f64,
    to: f64,
    words: Vec<Placed>,
    sounds: Vec<(f64, f64)>,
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
    nests: HashMap<*const Project, Rc<Vec<Strand>>>,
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

    fn strands(&mut self, p: &Project, depth: usize) -> Vec<Strand> {
        if depth > DEEPEST {
            return Vec::new();
        }
        let expanded = editorial::expand_multicam(p).ok().flatten();
        let clips: Vec<Arc<Clip>> = match &expanded {
            Some(e) => e.clips.clone(),
            None => p.clips.iter().cloned().collect(),
        };
        let heard = audible(p);
        let mut out = Vec::new();
        for c in clips.iter().filter(|c| heard(c) && !c.is_reverse()) {
            let Ok(c) = editorial::resolve_subclip_clip(p, c) else { continue };
            let Some(m) = p.media_of(&c) else { continue };
            if m.multicam.is_some()
                || (m.nested_project.is_none() && m.audio_channels.unwrap_or(0) == 0)
                || m.still == Some(true)
                || m.native_generator.is_some()
            {
                continue;
            }
            let map = Map::new(&c, p.frame_rate);
            if map.ramp && c.effects.as_ref().and_then(|e| e.speed_audio.as_deref()) == Some("mute") {
                continue;
            }
            let clip = expanded.as_ref().and_then(|e| e.original_of(&c.id)).unwrap_or(&c.id).clone();
            let (from, to) = (c.start.as_secs_f64(), c.end().as_secs_f64());
            let mut s = Strand { clip, track: c.track, from, to, words: Vec::new(), sounds: Vec::new() };
            let sound = |a: f64, b: f64, s: &mut Strand| {
                let (a, b) = (map.at(a), map.at(b));
                if b > a {
                    s.sounds.push((a, b));
                }
            };
            if let Some(nested) = m.nested_project.as_deref() {
                let inside = match self.nests.get(&std::ptr::from_ref(nested)) {
                    Some(known) => known.clone(),
                    None => {
                        let new = Rc::new(self.strands(nested, depth + 1));
                        self.nests.insert(nested, new.clone());
                        new
                    }
                };
                for i in inside.iter() {
                    let words = i.words.iter().filter(|w| map.has(w.from, w.to));
                    s.words.extend(words.map(|w| Placed { from: map.at(w.from), to: map.at(w.to), ..*w }));
                    i.sounds.iter().for_each(|x| sound(x.0, x.1, &mut s));
                }
                s.words.sort_by(|a, b| a.from.total_cmp(&b.from));
            } else {
                let stream = c.audio_stream.as_ref().or(m.audio_stream.as_ref());
                let stream = stream.and_then(|v| v.as_u64()).and_then(|n| usize::try_from(n).ok());
                let Some((source, t)) = self.transcript(m, stream) else { continue };
                let ms = |t: u32| f64::from(t) / 1000.0;
                let first = t.words.partition_point(|w| ms(w.to) <= map.from);
                for (i, w) in t.words.iter().enumerate().skip(first) {
                    if ms(w.from) >= map.to {
                        break;
                    }
                    if map.has(ms(w.from), ms(w.to)) {
                        let (from, to) = (map.at(ms(w.from)), map.at(ms(w.to)));
                        s.words.push(Placed { from, to, source, word: i as u32 });
                    }
                }
                t.sounds.iter().for_each(|x| sound(ms(x.0), ms(x.1), &mut s));
            }
            out.push(s);
        }
        out
    }

    /// Two clips that say the same at the same time are one voice in two recordings (a camera's own
    /// sound beside the recorder's, one microphone that hears the other): it is written once, from
    /// the one that says more.
    fn once(&self, all: &mut [Strand]) {
        const SAME: f64 = 0.5;
        let text = |w: &Placed| {
            let t = &self.asked.get(&self.said.sources[w.source as usize]).and_then(Option::as_ref).expect("known").1;
            splice_speech::words::plain(&t.words[w.word as usize].text)
        };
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
                let gone: std::collections::HashSet<usize> =
                    beside.iter().filter(|b| one || b.1).map(|b| b.0).collect();
                let mut n = 0;
                all[few].words.retain(|_| {
                    n += 1;
                    !gone.contains(&(n - 1))
                });
            }
        }
    }
}

/// What is said in `p`. `names` says what a media item's sound is called, `have` what is known of it.
pub fn said(
    p: &Project,
    names: &dyn Fn(&Media, Option<usize>) -> Source,
    have: &mut dyn FnMut(&Source) -> Have,
) -> Said {
    let mut walk = Walk { names, have, said: Said::default(), asked: HashMap::new(), nests: HashMap::new() };
    let mut all = walk.strands(p, 0);
    all.sort_by(|a, b| a.from.total_cmp(&b.from).then(a.track.cmp(&b.track)));
    walk.once(&mut all);
    let Walk { mut said, asked, .. } = walk;
    let transcripts: Vec<Arc<Transcript>> =
        said.sources.iter().map(|s| asked[s].as_ref().expect("it has words").1.clone()).collect();
    let mut words: Vec<(Placed, u32)> = Vec::new();
    for s in all {
        let n = said.clips.len() as u32;
        words.extend(s.words.iter().map(|w| (*w, n)));
        said.sounds.extend(s.sounds.iter().map(|x| (ms(x.0), ms(x.1))));
        // (Of a multicam clip its sound.)
        let locked = p.clip(&s.clip).is_some_and(|c| p.track_locked(&c.kind, c.track));
        said.clips.push(Speaker { clip: s.clip, track: s.track, locked });
    }
    said.sounds.sort_unstable();
    words.sort_by(|a, b| a.0.from.total_cmp(&b.0.from));
    let mut last: Option<Origin> = None;
    for (w, clip) in words {
        let of = Origin { source: w.source, word: w.word, clip };
        let heard = &transcripts[w.source as usize].words[w.word as usize];
        let follows = last.is_some_and(|l| l.source == of.source && l.word + 1 == of.word);
        let (from, to) = (ms(w.from), ms(w.to));
        said.words.push(Word { from, to: to.max(from), glued: heard.glued && follows, ..heard.clone() });
        said.of.push(of);
        last = Some(of);
    }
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
    let near = |at: u32, within: (u32, u32)| {
        let n = rate.frame_round(time(at));
        let (low, high) = (rate.frame_ceil(time(within.0)), rate.frame_floor(time(within.1)));
        rate.frames(if low <= high { n.clamp(low, high) } else { n })
    };
    let (from, to) = (near(c.from, c.from_within), near(c.to, c.to_within));
    (to > from).then_some((from, to))
}

impl Said {
    /// Whether somebody else speaks during these words.
    pub fn over_another(&self, r: &Range<usize>) -> bool {
        const SLIGHTLY: u32 = 60;
        let own = self.of[r.start].clip;
        let (from, to) = (self.words[r.start].from, self.words[r.end - 1].to);
        let near = r.start.saturating_sub(8)..(r.end + 8).min(self.words.len());
        near.clone()
            .any(|i| self.of[i].clip != own && self.words[i].to > from + SLIGHTLY && self.words[i].from + SLIGHTLY < to)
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

    /// The stretches of time to take out, on frames and in order.
    pub fn stretches(&self, cuts: &[Cut], rate: FrameRate) -> Vec<(Time, Time)> {
        let mut out: Vec<(Time, Time)> = Vec::with_capacity(cuts.len());
        for (from, to) in cuts.iter().filter_map(|c| on_frames(c, rate)) {
            match out.last_mut() {
                Some(l) if from <= l.1 => l.1 = l.1.max(to),
                _ => out.push((from, to)),
            }
        }
        out
    }

    /// The stretches to take out so that these words go, or why they cannot.
    pub fn without(&self, words: &[Range<usize>], rate: FrameRate) -> Result<Vec<(Time, Time)>, String> {
        let locked = words.iter().flat_map(|r| r.clone()).find_map(|i| {
            let s = &self.clips[self.of.get(i)?.clip as usize];
            s.locked.then_some(s.track)
        });
        if let Some(t) = locked {
            return Err(format!("{t} is locked. Unlock it to cut words out of it."));
        }
        Ok(self.stretches(&splice_speech::find::cuts(&self.words, words), rate))
    }
}
