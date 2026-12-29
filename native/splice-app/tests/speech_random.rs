//! Random timelines, each cut in every way there is: what the answer lists is what is gone, frame by
//! frame on every track; clips that are linked stay in sync; what is refused changes nothing; and one
//! undo gives back the project. With nests, multicam clips, speeds, ramps, clips that play backwards or
//! are off, titles, gaps, locked and muted tracks and tracks without sync lock.
//!
//! `SPLICE_SEED` and `SPLICE_ROUNDS` look at others.

mod common;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use splice_app::agent::tools::{self, Did};
use splice_app::app::SpliceApp;
use splice_app::commands::Command;
use splice_app::document::Document;
use splice_app::keymap::Action;
use splice_model::edit::curves;
use splice_model::migrate::{ImportOptions, import_reference};
use splice_model::schema::{Clip, ClipKind, Project, TrackRef, Transition};
use splice_model::{Time, ValidProject};
use splice_speech::Word;
use splice_speech::store::{Content, Store, Transcript};

/// How long each file is, seconds.
const LONG: f64 = 30.0;
/// The files: four with a transcript, one with sound that nobody has transcribed, a sound file
/// without one, and a picture without sound.
const FILES: [&str; 7] = ["m0.mov", "m1.mov", "m2.mov", "m3.mov", "m4.mov", "m5.wav", "m6.mov"];
const TRANSCRIBED: usize = 4;
const TITLE: usize = 100;
const NEST: usize = 101;
const MULTICAM: usize = 102;
/// What a word may lose at a cut without a word about it, and rounding, seconds.
const SLIGHTLY: f64 = 0.062;

/// What an answer says was cut, without what it says was not.
fn went(answer: &str) -> &str {
    answer.split("Not cut").next().unwrap_or_default()
}

/// Always the same numbers for a seed.
struct Dice(u64);

impl Dice {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        ((self.0 >> 11) % n as u64) as usize
    }

    fn percent(&mut self, p: usize) -> bool {
        self.below(100) < p
    }

    fn from(&mut self, a: f64, b: f64) -> f64 {
        a + (b - a) * self.below(10_000) as f64 / 10_000.0
    }
}

fn transcript(d: &mut Dice) -> Transcript {
    const WORDS: [&str; 10] = ["water", "the", "plants", "every", "morning", "zara", "likes", "good", "soil", "blue"];
    let ms = |t: f64| (t * 1000.0).round() as u32;
    let mut t = Transcript::default();
    let mut at = d.from(0.0, 1.5);
    while at < LONG - 1.0 {
        let long = d.from(0.09, 0.55);
        // (Now and then two hesitations with a noise in a short pause between them.)
        let laughs = d.percent(8);
        if laughs {
            t.words.push(Word { from: ms(at), to: ms(at + 0.2), text: "um,".into(), confidence: 0.9, glued: false });
            t.sounds.push((ms(at + 0.25), ms(at + 0.6)));
            at += 0.65;
        }
        let text = if laughs || d.percent(25) { ["um,", "uh,"][d.below(2)] } else { WORDS[d.below(10)] };
        t.words.push(Word { from: ms(at), to: ms(at + long), text: text.into(), confidence: 0.9, glued: false });
        at += long;
        let pause = match d.below(10) {
            0..5 => 0.0,
            5..8 => d.from(0.05, 0.5),
            _ => d.from(0.5, 3.0),
        };
        if pause > 0.4 && d.percent(30) {
            t.sounds.push((ms(at + 0.1), ms(at + pause - 0.1)));
        }
        at += pause;
    }
    t
}

const TRANSITIONS: [(&str, Option<&str>); 7] = [
    ("dissolve", None),
    ("fade", None),
    ("wipe", Some("iris")),
    ("wipe", Some("clock")),
    ("wipe", Some("push")),
    ("dissolve", Some("whip")),
    ("dissolve", Some("zoom")),
];

struct Make<'a> {
    d: &'a mut Dice,
    fps: f64,
    ids: usize,
}

impl Make<'_> {
    fn on_frame(&self, t: f64) -> f64 {
        (t * self.fps).round() / self.fps
    }

    /// Clips one after another on V`track` and A`track`, mostly picture and sound linked.
    fn row(&mut self, out: &mut Vec<Value>, track: i64, end: f64, of: &[usize], plain: bool) {
        let mut at = if self.d.percent(30) { self.d.from(0.0, 4.0) } else { 0.0 };
        let mut close = false;
        while at < end {
            let (start, long) = (self.on_frame(at), self.d.from(0.6, 9.0));
            let long = self.on_frame(long);
            let what = of[self.d.below(of.len())];
            let speed = if !plain && self.d.percent(20) { [0.5, 1.25, 2.0][self.d.below(3)] } else { 1.0 };
            let source = self.d.from(0.0, (LONG - long * speed - 0.2).max(0.0));
            let source = self.on_frame(source);
            self.ids += 1;
            let n = self.ids;
            let media = match what {
                NEST => "nest".to_string(),
                MULTICAM => "multi".into(),
                n => format!("m{n}"),
            };
            let clip = |kind: &str, track: i64| {
                json!({ "id": format!("{kind}{n}"), "mediaId": media, "type": kind, "track": track, "start": start,
                    "duration": long, "in": source, "speed": speed })
            };
            let mut both = Vec::new();
            if what == TITLE {
                both.push(json!({ "id": format!("title{n}"), "type": "title", "track": track, "start": start,
                    "duration": long, "in": 0, "title": format!("T{n}") }));
            } else {
                if what != 5 {
                    both.push(clip("video", track));
                    both[0]["embeddedAudio"] = json!(false);
                }
                if what != 6 {
                    both.push(clip("audio", -track));
                }
                let back = !plain && speed == 1.0 && self.d.percent(6);
                let ramp = !plain && speed == 1.0 && !back && what < TITLE && self.d.percent(10);
                for c in &mut both {
                    if back {
                        c["reverse"] = json!(true);
                    }
                    if ramp {
                        let keys = json!([{ "time": 0, "value": 0.6 }, { "time": long, "value": 1.1 }]);
                        c["keyframes"] = json!({ "speed": keys });
                        // (As an edit writes it: the keys have the speed.)
                        c["speed"] = json!(0.1);
                    }
                    if what == NEST {
                        c["nestedSequence"] = json!("s-nest");
                    }
                    if what == MULTICAM {
                        c["multicamAngle"] = json!(self.d.below(2));
                    }
                }
            }
            if close && both[0]["type"] == "video" && self.d.percent(45) {
                let (kind, motion) = TRANSITIONS[self.d.below(TRANSITIONS.len())];
                let drawn = self.d.from(0.2, 1.4);
                let whole = self.on_frame(drawn).max(2.0 / self.fps);
                let part = [0.0, 0.5, 1.0][self.d.below(3)];
                let before = self.on_frame(whole * part);
                both[0]["transition"] = json!(kind);
                both[0]["transitionDuration"] = json!(whole);
                both[0]["transitionBefore"] = json!(before);
                if let Some(motion) = motion {
                    both[0]["transitionStyle"] = json!({ "motion": motion });
                }
            }
            if both.len() == 2 && self.d.percent(85) {
                both.iter_mut().for_each(|c| c["linkGroup"] = json!(format!("g{n}")));
            }
            if !plain && self.d.percent(8) {
                both.iter_mut().for_each(|c| c["enabled"] = json!(false));
            }
            out.extend(both);
            close = !self.d.percent(25);
            at = start + long + if close { 0.0 } else { self.d.from(0.1, 3.0) };
        }
    }
}

fn media(dir: &Path) -> Vec<Value> {
    let one = |(i, name): (usize, &&str)| {
        let kind = if name.ends_with("wav") { "audio" } else { "video" };
        let mut v = json!({ "id": format!("m{i}"), "name": name, "src": dir.join(name).to_str().unwrap(),
            "type": kind, "duration": LONG });
        if kind == "video" {
            v["fps"] = json!(25);
        }
        if i != 6 {
            v["audioChannels"] = json!(2);
        }
        v
    };
    FILES.iter().enumerate().map(one).collect()
}

/// A timeline, unless the dice make one that is none (a ramp past its source).
fn project(d: &mut Dice, dir: &Path) -> Option<ValidProject> {
    let (fps, rate) =
        [(25.0, json!(25)), (24000.0 / 1001.0, json!("24000/1001")), (30.0, json!(30))][d.below(3)].clone();
    let mut m = Make { d, fps, ids: 0 };
    let mut inside = Vec::new();
    m.row(&mut inside, 1, 24.0, &[0, 1, 1, 4, 6], true);
    if m.d.percent(50) {
        m.row(&mut inside, 2, 12.0, &[6, TITLE, 2], true);
    }
    let mut clips = Vec::new();
    m.row(&mut clips, 1, 26.0, &[0, 0, 1, 2, 3, 4, NEST, MULTICAM, 6], false);
    if m.d.percent(60) {
        m.row(&mut clips, 2, 14.0, &[1, 3, 4, 6, 6, TITLE, TITLE], false);
    }
    if m.d.percent(35) {
        m.row(&mut clips, 3, 20.0, &[5, TITLE, 6, 2], false);
    }
    let whole = |id: &str| json!({ "id": id, "name": id, "src": "", "type": "video", "duration": LONG, "fps": 25, "audioChannels": 2 });
    let (mut nest, mut multi) = (whole("nest"), whole("multi"));
    nest["nestedSequence"] = json!("s-nest");
    nest["nestedProject"] =
        json!({ "name": "N", "width": 640, "height": 360, "fps": rate, "media": media(dir), "clips": inside });
    multi["multicam"] = json!({ "audioMode": "camera1", "angles": [{ "mediaId": "m0" }, { "mediaId": "m2" }] });
    let mut all = media(dir);
    all.extend([nest, multi]);
    let (mut state, mut mix) = (json!({}), json!({}));
    for t in 1..=3 {
        for key in [format!("video:{t}"), format!("audio:-{t}")] {
            match d.below(100) {
                0..5 => state[key]["locked"] = json!(true),
                5..25 => state[key]["syncLocked"] = json!(false),
                _ => {}
            }
        }
        if d.percent(8) {
            mix[format!("-{t}")] = json!({ "mute": true });
        }
    }
    let mut captions = Vec::new();
    let mut at = d.from(0.0, 3.0);
    while at < 24.0 {
        let long = d.from(0.5, 2.5);
        captions.push(json!({ "id": format!("k{}", captions.len()), "text": "line", "start": at, "duration": long }));
        at += long + d.from(0.0, 1.0);
    }
    let v = json!({ "name": "P", "width": 640, "height": 360, "fps": rate, "media": all, "clips": clips,
        "captions": captions, "trackState": state, "trackMix": mix });
    import_reference(&v, ImportOptions::default()).and_then(|i| i.valid()).ok()
}

fn call(app: &mut SpliceApp, name: &str, args: &Value) -> Result<String, String> {
    let tool = tools::named(name).unwrap();
    let args = tools::checked(tool, args)?;
    app.doc.editor.end_joined();
    match tools::run(app, tool, &args)? {
        Did::Said(t) => {
            let v: Value = serde_json::from_str(&t).unwrap_or_default();
            Ok(v["about"].as_str().map_or(t, str::to_string))
        }
        _ => panic!("{name}"),
    }
}

/// What is on a track at a time: which clip's, and where in its source, seconds.
fn on(p: &Project, track: TrackRef, t: f64) -> Option<(String, f64)> {
    let on = |c: &&std::sync::Arc<Clip>| c.track == track && c.start.as_secs_f64() <= t && t < c.end().as_secs_f64();
    let c = p.clips.iter().find(on)?;
    let local = t - c.start.as_secs_f64();
    let went = if c.is_reverse() {
        (c.duration.as_secs_f64() - local) * c.speed()
    } else {
        curves::source_delta(c, Time::ZERO, Time::from_secs_f64(local).unwrap()).as_secs_f64()
    };
    let what = format!("{:?} {:?} {:?} {:?}", c.media_id, c.title, c.multicam_angle, c.is_enabled());
    Some((what, c.source_in.as_secs_f64() + went))
}

/// What became of a track: it is as it was, or it is cut at just these places and closed up. (Both, if
/// nothing was there.) Nothing else may be.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Became {
    same: bool,
    cut: bool,
}

fn became(before: &Project, after: &Project, track: TrackRef, cuts: &[(usize, usize)]) -> Became {
    let frame = before.frame_rate.frame().as_secs_f64();
    let at = |p: &Project, i: usize| on(p, track, (i as f64 + 0.5) * frame);
    let same = |a: Option<(String, f64)>, b: Option<(String, f64)>| match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => a.0 == b.0 && (a.1 - b.1).abs() < 0.004,
        _ => false,
    };
    let end = (before.timeline_end().as_secs_f64() / frame).round() as usize + 2;
    let mut left = (0..end).filter(|i| !cuts.iter().any(|c| (c.0..c.1).contains(i))).enumerate();
    Became {
        same: (0..end).all(|i| same(at(before, i), at(after, i))),
        cut: left.all(|(n, i)| same(at(before, i), at(after, n))),
    }
}

/// The cuts an answer tells of, seconds.
fn told(answer: &str) -> Vec<(f64, f64)> {
    let head = answer.split(" Left for you").next().unwrap().split(" Not cut").next().unwrap();
    let head = head.split(" stay, at").next().unwrap();
    let times = |w: &str| {
        let (a, b) = w.trim_end_matches([';', '.']).split_once('-')?;
        a.contains('.').then_some((a.parse().ok()?, b.parse().ok()?))
    };
    head.split_whitespace().filter_map(times).collect()
}

/// Where a clip's source would begin on the timeline, if it can be said in one number.
fn anchor(c: &Clip) -> Option<f64> {
    let even = !c.is_reverse() && curves::ramp_points(c).is_none();
    even.then(|| c.start.as_secs_f64() - c.source_in.as_secs_f64() / c.speed())
}

/// Into which clips that stay a transition went, by their tracks.
fn transitions_gone(before: &Project, after: &Project) -> Vec<TrackRef> {
    let has = |c: &Clip| c.transition_kind() != Transition::None;
    let gone = |c: &&std::sync::Arc<Clip>| has(c) && after.clip(&c.id).is_some_and(|c| !has(c));
    before.clips.iter().filter(gone).map(|c| c.track).collect()
}

/// Picture and sound that are linked.
fn pairs(p: &Project) -> Vec<(&Clip, &Clip)> {
    let of = |kind| p.clips.iter().map(|c| &**c).filter(move |c| c.kind == kind && c.link_group.is_some());
    of(ClipKind::Video)
        .filter_map(|v| Some((v, of(ClipKind::Audio).find(|a| a.link_group == v.link_group)?)))
        .filter(|(v, a)| v.media_id == a.media_id)
        .collect()
}

/// A word that was said: on which track, from when to when, and its text.
type Heard = (TrackRef, f64, f64, String);

/// All that was heard, and from when to when something was that is no word.
struct Known {
    words: Vec<Heard>,
    sounds: Vec<(f64, f64)>,
}

/// What a cut is allowed to do.
struct Asked {
    /// The words that may go, by their text and the answer.
    words: fn(&str, &str) -> bool,
    /// The most that goes with each of them, seconds: half a second, and a rest of the clip that would
    /// only flash by.
    beside: f64,
    /// Also what somebody else says, or what nobody has transcribed.
    others: bool,
}

fn look(
    before: &Project,
    after: &Project,
    cuts: &[(f64, f64)],
    asked: Option<(&Asked, &Known, &str)>,
) -> Result<(), String> {
    let frame = before.frame_rate.frame().as_secs_f64();
    let frames: Vec<_> =
        cuts.iter().map(|c| ((c.0 / frame).round() as usize, (c.1 / frame).round() as usize)).collect();
    // (An answer has two decimals; cuts are on frames.)
    let cuts: Vec<(f64, f64)> = frames.iter().map(|c| (c.0 as f64 * frame, c.1 as f64 * frame)).collect();
    let mut tracks: BTreeMap<TrackRef, Became> = BTreeMap::new();
    for c in &before.clips {
        let b = *tracks.entry(c.track).or_insert_with(|| became(before, after, c.track, &frames));
        if !b.same && !b.cut {
            return Err(format!("{} is neither as it was nor cut as told", c.track));
        }
    }
    if !tracks.values().any(|b| b.cut && !b.same) {
        return Err("no track was cut as told".into());
    }
    let first = cuts.iter().map(|c| c.0).fold(f64::INFINITY, f64::min);
    for (v, a) in pairs(before).into_iter().filter(|p| p.0.end().min(p.1.end()).as_secs_f64() > first + 0.001) {
        let (x, y) = (tracks[&v.track], tracks[&a.track]);
        if !(x.same && y.same || x.cut && y.cut) {
            return Err(format!("linked clips on {} and {}: one was cut and the other not", v.track, a.track));
        }
    }
    for (v, a) in pairs(after) {
        if let (Some(x), Some(y)) = (anchor(v), anchor(a))
            && (x - y).abs() > 0.002
        {
            return Err(format!("linked clips on {} and {} are {:.3} s apart", v.track, a.track, x - y));
        }
    }
    let Some((asked, heard, answer)) = asked else { return Ok(()) };
    let is_cut = |t: &TrackRef| tracks.get(t).is_some_and(|b| b.cut && !b.same);
    let middle = |w: &Heard| (w.1 + w.2) / 2.0;
    let mut goes: Vec<&Heard> = Vec::new();
    for w in heard.words.iter().filter(|w| is_cut(&w.0)) {
        let lost = cuts.iter().map(|c| w.2.min(c.1) - w.1.max(c.0)).fold(0.0, f64::max);
        if (asked.words)(&w.3, answer) && cuts.iter().any(|c| (c.0..c.1).contains(&middle(w))) {
            goes.push(w);
        } else if lost > SLIGHTLY && !asked.others {
            return Err(format!("“{}” at {:.2} on {} lost {lost:.3} s, and nobody was told", w.3, w.1, w.0));
        }
    }
    for c in cuts.iter().filter(|_| asked.beside.is_finite()) {
        let words = goes.iter().filter(|w| (c.0..c.1).contains(&middle(w)));
        let most: f64 = words.map(|w| w.2 - w.1 + asked.beside + 2.0 * frame).sum();
        if c.1 - c.0 > most {
            return Err(format!("{:.2} s went at {:.2}, {most:.2} at most for the words", c.1 - c.0, c.0));
        }
        // A noise goes only as far as a word is said over it.
        for s in &heard.sounds {
            let (from, to) = (s.0.max(c.0), s.1.min(c.1));
            let steps = (0..((to - from) / 0.01).max(0.0) as usize).map(|n| from + 0.01 * n as f64);
            let bare = steps.filter(|t| !goes.iter().any(|w| (w.1..w.2).contains(t))).count();
            if bare as f64 * 0.01 > 2.0 * frame {
                return Err(format!("a noise from {:.2} to {:.2} s was cut", s.0, s.1));
            }
        }
    }
    let muted = |c: &Clip| {
        let mix = before.track_mix.as_ref().and_then(|m| m.get(&c.track.signed().to_string()));
        mix.is_some_and(|t| t.mute == Some(true))
    };
    let unheard = |c: &Clip| {
        let media = c.media_id.as_ref().map(|m| m.as_str()).unwrap_or_default();
        c.kind == ClipKind::Audio && c.is_enabled() && !muted(c) && (["m4", "m5"].contains(&media) || c.is_reverse())
    };
    for c in before.clips.iter().filter(|c| !asked.others && unheard(c) && is_cut(&c.track)) {
        let (from, to) = (c.start.as_secs_f64() + 0.002, c.end().as_secs_f64() - 0.002);
        if cuts.iter().any(|x| x.0 < to && from < x.1) {
            return Err(format!("{} on {} ({from:.3} to {to:.3} s) has no transcript and was cut", c.id, c.track));
        }
    }
    Ok(())
}

#[test]
fn what_is_told_is_what_goes_on_any_timeline() {
    what_is_told_is_what_goes(9);
}

/// (It begins with a pause that starts right at a cut with a transition into the next clip.)
#[test]
fn a_transition_beside_a_pause_stays_on_any_timeline() {
    what_is_told_is_what_goes(33);
}

/// (It begins with one that ends right at the cut, of which nothing is to be left.)
#[test]
fn a_transition_at_the_edge_of_a_pause_stays_on_any_timeline() {
    what_is_told_is_what_goes(123);
}

fn what_is_told_is_what_goes(seed: u64) {
    let number = |name: &str, or: u64| std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(or);
    let (seed, rounds) = (number("SPLICE_SEED", seed), number("SPLICE_ROUNDS", 60));
    let dir = common::scratch(&format!("speech-random-{seed}"));
    let mut d = Dice(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
    let files: Vec<PathBuf> = FILES.iter().map(|n| dir.join(n)).collect();
    for f in &files {
        std::fs::write(f, format!("{} {}", f.display(), "x".repeat(999))).unwrap();
    }
    let store = Store::new(dir.join("config").join("transcripts"));
    for f in &files[..TRANSCRIBED] {
        store.write(&Content::of(f).unwrap(), f, &transcript(&mut d)).unwrap();
    }
    let mut app = common::app(&dir);
    let (mut did, mut refused) = (BTreeMap::<&str, usize>::new(), BTreeMap::<&str, usize>::new());
    let (mut round, mut named) = (0, 0);
    while round < rounds {
        let Some(p) = project(&mut d, &dir) else { continue };
        round += 1;
        app.replace_document(Document::from_valid(p));
        for what in ["remove_fillers", "cut_words", "several", "shorten_pauses", "remove_ranges", "extract"] {
            let said = app.said_when_found();
            let secs = |ms: u32| f64::from(ms) / 1000.0;
            let words = said.words.iter().enumerate();
            let known = Known {
                words: words.map(|(i, w)| (said.track(i), secs(w.from), secs(w.to), w.text.to_string())).collect(),
                sounds: said.sounds.iter().map(|s| (secs(s.0), secs(s.1))).collect(),
            };
            let heard = &known.words;
            let frame = app.doc.project().frame_rate.frame().as_secs_f64();
            let from = (d.from(0.0, app.doc.project().timeline_end().as_secs_f64()) / frame).round() * frame;
            let to = from + (d.from(0.05, 3.0) / frame).ceil() * frame;
            if what == "extract" {
                for (at, mark) in [(from, Action::MarkIn), (to, Action::MarkOut)] {
                    app.run(Command::Seek(Time::from_secs_f64(at).unwrap())).unwrap();
                    app.run(Command::Action(mark)).unwrap();
                }
            }
            let (before, depth) = (app.doc.project().clone(), app.doc.editor.undo_depth());
            // (A mark is on the sequence.)
            let marks = before.marks.as_ref().filter(|_| what == "extract").and_then(|m| m.mark_in.zip(m.mark_out));
            let mut cuts = vec![marks.map_or((from, to), |m| (m.0.as_secs_f64(), m.1.as_secs_f64()))];
            let (mut asked, mut sounds) = (None, false);
            let answer = match what {
                "remove_fillers" => {
                    asked = Some(Asked { words: |w, _| ["um,", "uh,"].contains(&w), beside: 0.65, others: false });
                    call(&mut app, what, &json!({}))
                }
                "cut_words" | "several" if heard.is_empty() => continue,
                "cut_words" => {
                    let i = d.below(heard.len());
                    let (from, to) = (heard[i].1, heard[(i + d.below(4)).min(heard.len() - 1)].2);
                    let others = d.percent(25);
                    asked = Some(Asked { words: |w, answer| answer.contains(w), beside: f64::INFINITY, others });
                    call(&mut app, what, &json!({ "cuts": [{ "from": from, "to": to }], "with_others": others }))
                }
                // (Words near each other, of which some may be left for the others' sake.)
                "several" => {
                    let first = d.below(heard.len());
                    let mut cuts = Vec::new();
                    for k in 0..2 + d.below(3) {
                        let near = (first + 1 + d.below(3)).min(heard.len() - 1);
                        let i = if k == 0 { first } else { near };
                        let middle = (heard[i].1 + heard[i].2) / 2.0;
                        cuts.push(json!({ "from": middle - 0.001, "to": middle + 0.001 }));
                    }
                    let words = |w: &str, answer: &str| went(answer).contains(w);
                    asked = Some(Asked { words, beside: f64::INFINITY, others: false });
                    call(&mut app, "cut_words", &json!({ "cuts": cuts }))
                }
                "shorten_pauses" => {
                    asked = Some(Asked { words: |_, _| false, beside: f64::INFINITY, others: false });
                    sounds = d.percent(50);
                    // (With nothing left of a pause, the cut is right at the edge.)
                    let to = if round % 2 == 0 { 0.3 } else { 0.0 };
                    call(&mut app, what, &json!({ "longer_than": 0.6, "to": to, "with_sounds": sounds }))
                }
                "remove_ranges" => {
                    call(&mut app, what, &json!({ "ranges": [{ "from": from, "to": to }], "ripple": true }))
                }
                _ => app.run(Command::Action(Action::Extract)).map(|()| String::new()),
            };
            let place = || format!("seed {seed}, round {round}, {what}: {answer:?}");
            if answer.is_err() || ValidProject::ptr_eq(&before, app.doc.project()) {
                *refused.entry(what).or_default() += usize::from(answer.is_err());
                assert_eq!(before.to_project(), app.doc.project().to_project(), "{}", place());
                continue;
            }
            *did.entry(what).or_default() += 1;
            if let Some(a) = answer.as_ref().ok().filter(|_| asked.is_some()) {
                cuts = told(went(a));
            }
            let asked = asked.as_ref().map(|a| (a, &known, answer.as_deref().unwrap_or_default()));
            // (Where only the tracks that stay have clips, the captions still go along.)
            if before.clips != app.doc.project().clips
                && let Err(e) = look(&before, app.doc.project(), &cuts, asked)
            {
                panic!("{e}\n{}", place());
            }
            // A transition goes only with what was asked for, and is named.
            let gone = transitions_gone(&before, app.doc.project());
            if let Some(a) = answer.as_ref().ok().filter(|_| !["remove_ranges", "extract"].contains(&what)) {
                let unasked = what == "remove_fillers" || what == "shorten_pauses" && !sounds;
                assert!(gone.is_empty() || !unasked, "{gone:?}\n{}", place());
                let told = went(a).matches("the transition “").count();
                assert!(told >= gone.len(), "{gone:?}\n{}", place());
                named += gone.len();
            }
            assert_eq!(app.doc.editor.undo_depth(), depth + 1, "{}", place());
            app.doc.editor.end_joined();
            app.run(Command::Action(Action::Undo)).unwrap();
            assert_eq!(before.to_project(), app.doc.project().to_project(), "{}", place());
        }
    }
    println!("done {did:?}, refused {refused:?}, transitions that went: {named}");
    assert!(named as u64 >= rounds / 20, "{named}");
    // (That there was something to look at.)
    let enough = |all: &BTreeMap<&str, usize>, least: u64| all.len() == 6 && all.values().all(|n| *n as u64 >= least);
    assert!(enough(&did, rounds / 6) && enough(&refused, rounds / 20), "{did:?} {refused:?}");
    let _ = std::fs::remove_dir_all(&dir);
}
