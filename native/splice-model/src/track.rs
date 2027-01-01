//! A track: where the thing a mask was put on goes, frame by frame of its source. It is what a
//! clip's masks and the windows of its secondary corrections follow, kept with them
//! ([`Mask::track`]); anything else that is to follow a thing in a picture can hold one too.
//!
//! The reference application has none, and leaves a mask's fields it does not know alone.
//!
//! **It belongs to the source.** Its samples are at the times of the file's own frames (seconds on
//! the container's clock, what [`Clip::source_in`] counts in for a clip of the whole file), so
//! splitting, trimming, reversing and retiming a clip change nothing in it. It says which file it
//! was measured in ([`Track::file`]).
//!
//! **It is apart from the mask's own values.** A mask's position, size, rotation and their
//! keyframes are what the user set; the track moves, scales and turns the mask they make. A mask
//! moved by hand goes on following. Where it was before the user moved it, and at which frame, is
//! kept in the track ([`Moved`]) until something is tracked again: from that frame on the user has
//! put it right, and what was tracked on the other side of it stays where it was drawn. It is in
//! the project, not beside it, so undoing and redoing, copying and saving take it along.
//!
//! **Runs.** Each is one unbroken stretch of frames, measured from one start. A run's `anchor` is
//! the point of the user's mask (fractions of the picture) that its samples say the place of; the
//! rest of the mask goes with it, scaled and turned about it. Between two runs with frames between
//! them the mask goes straight from the one to the other, and outside all of them it stands still.
//!
//! **In the file** a run's samples are one text (`path`): for each sample the time in
//! microseconds, the anchor's place (1/100,000 of the picture's width and height), the scale and
//! the rotation in radians (1/10,000), each as its change from the sample before (the time as the
//! change of that change), in base-64 digits of five bits with a sixth that says whether more
//! follow, the sign in the lowest bit (the numbers of a source map). An hour's 86,400 frames take
//! about half a megabyte.

use std::sync::Arc;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;
use serde_with::skip_serializing_none;

use crate::js::{self, array, finite, get, has, plain_object, string};
use crate::schema::{Clip, ClipColor, Extra, Mask, Media, Project};
use crate::time::Time;
use crate::validate::features::MASK_PROPS;

/// Samples a track has at most, in all its runs: three hours at 60 a second.
pub const MAX_SAMPLES: usize = 648_000;
/// Runs a track has at most.
pub const MAX_RUNS: usize = 1000;
/// The longest name of the file it was measured in.
const MAX_FILE: usize = 64;
/// The largest [`Track::id`] (what every JSON reader keeps exactly).
pub(crate) const MAX_ID: u64 = (1 << 53) - 1;

/// Samples a second of the times, and steps to one of a place, of a scale or a rotation.
const TIME: f64 = 1e6;
const PLACE: f64 = 1e5;
const TURN: f64 = 1e4;
/// How far a place (pictures), a scale and a rotation (radians) may go.
const FAR: f64 = 100.0;
const SCALES: (f64, f64) = (0.001, 1000.0);
const TURNS: f64 = 1000.0;
/// The latest time (seconds).
const LATEST: f64 = 48.0 * 3600.0;
/// Two samples this much further apart than those before them have frames between them.
const GAP: f64 = 1.5;
/// What a lone sample's frame lasts at most, microseconds.
const LONE: i64 = 100_000;
/// How far apart times that mean the same frame may be, microseconds (they are rounded, and a
/// sample time is taken a microsecond into its frame).
const NEAR: i64 = 2;

/// Where a mask goes in its clip's source.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Track {
    /// The file it was measured in: its size and the hash of its ends (the same for a copy).
    pub file: String,
    /// The mask grows and shrinks with the thing (absent: only its place follows).
    pub scale: Option<bool>,
    /// The mask turns with it.
    pub rotation: Option<bool>,
    /// The measured stretches, in the order of their times.
    pub runs: Vec<Run>,
    /// The user has moved the mask since.
    pub moved: Option<Moved>,
    /// Which thing it is on, among those of the sequence: every piece of a clip that was cut has
    /// the same, whatever became of its track since; a copy has another. (Given by the edits;
    /// absent: made before there were any.)
    pub id: Option<u64>,
    /// Unknown fields.
    #[serde(flatten)]
    pub extra: Extra,
}

/// Where the user moved a mask by hand, once it had a track.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Moved {
    /// The time of the source at the frame it was done at, microseconds.
    pub time: i64,
    /// The mask's own x, y, width, height and rotation before (the first time at this frame).
    pub from: [Option<f64>; 5],
    /// The same after. A mask that is not there any more was moved by something else since.
    pub to: [Option<f64>; 5],
}

/// An unbroken stretch of frames.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Run {
    /// The point of the mask, as the user set it, whose place the samples are.
    pub anchor: [f64; 2],
    /// Its samples.
    pub path: Samples,
}

/// One source frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sample {
    /// The frame's time in the source, microseconds.
    pub time: i64,
    /// Where the anchor is, fractions of the picture's width and height.
    pub at: [f64; 2],
    /// The thing's size, of what it had where tracking began.
    pub scale: f64,
    /// How far it has turned since, radians, clockwise.
    pub rotation: f64,
}

/// A run's samples, shared by every copy of the clip.
#[derive(Clone)]
pub struct Samples(Arc<(String, Vec<Sample>)>);

impl Samples {
    /// These samples as the file has them (rounded to its steps); an error when they are none, or
    /// not in the order of their times, or out of bounds.
    pub fn new(list: &[Sample]) -> Result<Samples, String> {
        Samples::read(encode(list))
    }

    fn read(text: String) -> Result<Samples, String> {
        let list = decode(&text)?;
        Ok(Samples(Arc::new((text, list))))
    }

    /// The samples.
    pub fn list(&self) -> &[Sample] {
        &self.0.1
    }

    fn first(&self) -> &Sample {
        &self.0.1[0]
    }

    fn last(&self) -> &Sample {
        &self.0.1[self.0.1.len() - 1]
    }
}

impl std::fmt::Debug for Samples {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} samples from {} µs", self.0.1.len(), self.first().time)
    }
}

impl PartialEq for Samples {
    fn eq(&self, other: &Samples) -> bool {
        Arc::ptr_eq(&self.0, &other.0) || self.0.0 == other.0.0
    }
}

impl Serialize for Samples {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.0.0)
    }
}

impl<'de> Deserialize<'de> for Samples {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Samples, D::Error> {
        Samples::read(String::deserialize(d)?).map_err(serde::de::Error::custom)
    }
}

const DIGITS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
/// The digit each byte is (255: none).
const VALUES: [u8; 256] = {
    let (mut out, mut i) = ([255; 256], 0);
    while i < DIGITS.len() {
        out[DIGITS[i] as usize] = i as u8;
        i += 1;
    }
    out
};

/// Adds a number to a text of digits.
pub(crate) fn put(out: &mut String, v: i64) {
    let mut v = v.wrapping_shl(1) as u64 ^ (v >> 63) as u64;
    loop {
        let more = v >> 5 != 0;
        out.push(DIGITS[(v & 31) as usize | usize::from(more) << 5] as char);
        v >>= 5;
        if !more {
            break;
        }
    }
}

/// The numbers of a text of digits.
pub(crate) struct Numbers<'a>(std::str::Bytes<'a>);

impl<'a> Numbers<'a> {
    pub(crate) fn of(text: &'a str) -> Numbers<'a> {
        Numbers(text.bytes())
    }

    /// The next (55 bits at most); `None` when there is none left, which only the `first` of a
    /// sample may find.
    pub(crate) fn next(&mut self, first: bool) -> Result<Option<i64>, String> {
        let bad = |what: &str| Err(format!("its path {what}"));
        let (mut v, mut shift) = (0u64, 0);
        loop {
            let digit = match self.0.next() {
                None if first && shift == 0 => return Ok(None),
                None => return bad("ends in the middle of a sample"),
                Some(b) => match VALUES[b as usize] {
                    255 => return bad("is not one"),
                    v => u64::from(v),
                },
            };
            // (Eleven digits hold any number there is.)
            if shift > 50 {
                return bad("has a number that is too large");
            }
            v |= (digit & 31) << shift;
            shift += 5;
            if digit & 32 == 0 {
                return Ok(Some((v >> 1) as i64 ^ -((v & 1) as i64)));
            }
        }
    }
}

fn encode(list: &[Sample]) -> String {
    let mut out = String::with_capacity(list.len() * 7);
    let (mut before, mut step) = ([0i64; 5], 0);
    for s in list {
        let now = [
            s.time,
            (s.at[0] * PLACE).round() as i64,
            (s.at[1] * PLACE).round() as i64,
            (s.scale * TURN).round() as i64,
            (s.rotation * TURN).round() as i64,
        ];
        let by: [i64; 5] = std::array::from_fn(|i| now[i].wrapping_sub(before[i]));
        put(&mut out, by[0].wrapping_sub(step));
        by[1..].iter().for_each(|v| put(&mut out, *v));
        (before, step) = (now, by[0]);
    }
    out
}

fn decode(text: &str) -> Result<Vec<Sample>, String> {
    let bad = |what: &str| format!("its path {what}");
    let (mut list, mut before, mut step) = (Vec::new(), [0i64; 5], 0i64);
    let mut numbers = Numbers::of(text);
    while let Some(more) = numbers.next(true)? {
        if list.len() == MAX_SAMPLES {
            return Err(bad(&format!("has more than {MAX_SAMPLES} samples")));
        }
        // (Numbers of 55 bits: these sums cannot overflow before a bound stops them.)
        step += more;
        let mut now = before;
        now[0] += step;
        for v in &mut now[1..] {
            *v += numbers.next(false)?.unwrap_or(0);
        }
        let s = Sample {
            time: now[0],
            at: [now[1] as f64 / PLACE, now[2] as f64 / PLACE],
            scale: now[3] as f64 / TURN,
            rotation: now[4] as f64 / TURN,
        };
        if !(list.is_empty() || now[0] > before[0]) {
            return Err(bad("goes back in time"));
        }
        if !(0.0..=LATEST * TIME).contains(&(s.time as f64))
            || s.at.iter().any(|v| v.abs() > FAR)
            || !(SCALES.0..=SCALES.1).contains(&s.scale)
            || s.rotation.abs() > TURNS
        {
            return Err(bad("goes too far"));
        }
        list.push(s);
        before = now;
    }
    if list.is_empty() { Err(bad("is empty")) } else { Ok(list) }
}

/// What a track does to a mask at one frame: the mask's `anchor` goes to `at`, and the rest of it
/// goes along, scaled and turned about it (radians, clockwise).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pose {
    /// A point of the mask as the user set it, fractions of the picture's width and height.
    pub anchor: [f64; 2],
    /// Where that is.
    pub at: [f64; 2],
    /// How many times its size the mask is.
    pub scale: f64,
    /// How far it is turned.
    pub rotation: f64,
}

/// Where a track puts a mask at one frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Place {
    from: Pose,
    /// Between two runs: where the next one begins, and how far on the way there it is.
    to: Option<(Pose, f64)>,
}

impl Place {
    /// It in a picture `aspect` times as wide as high; its size and rotation as measured, whether
    /// they are followed or not ([`Pose::only`]).
    pub fn pose(&self, aspect: f64) -> Pose {
        let Some((to, part)) = self.to else { return self.from };
        // (Straight on.)
        let from = self.from.about(to.anchor, aspect);
        let mix = |x: f64, y: f64| x + (y - x) * part;
        Pose {
            anchor: to.anchor,
            at: [mix(from.at[0], to.at[0]), mix(from.at[1], to.at[1])],
            scale: mix(from.scale, to.scale),
            rotation: mix(from.rotation, to.rotation),
        }
    }
}

/// `v` turned by `a` and scaled by `s`, in a picture `aspect` times as wide as high (`v` in
/// fractions of its width and height).
fn turned(v: [f64; 2], a: f64, s: f64, aspect: f64) -> [f64; 2] {
    let (sin, cos) = a.sin_cos();
    let (x, y) = (v[0] * aspect, v[1]);
    [s * (cos * x - sin * y) / aspect, s * (sin * x + cos * y)]
}

impl Pose {
    /// It changes nothing.
    pub const IDENTITY: Pose = Pose { anchor: [0.5; 2], at: [0.5; 2], scale: 1.0, rotation: 0.0 };

    /// Where a point of the mask as the user set it goes (fractions of the picture, `aspect` times
    /// as wide as high).
    pub fn map(&self, p: [f64; 2], aspect: f64) -> [f64; 2] {
        let d = turned([p[0] - self.anchor[0], p[1] - self.anchor[1]], self.rotation, self.scale, aspect);
        [self.at[0] + d[0], self.at[1] + d[1]]
    }

    /// The point that goes to `p`.
    pub fn unmap(&self, p: [f64; 2], aspect: f64) -> [f64; 2] {
        let d = turned([p[0] - self.at[0], p[1] - self.at[1]], -self.rotation, 1.0 / self.scale, aspect);
        [self.anchor[0] + d[0], self.anchor[1] + d[1]]
    }

    /// The same, said of another point of the mask.
    pub fn about(&self, anchor: [f64; 2], aspect: f64) -> Pose {
        Pose { anchor, at: self.map(anchor, aspect), ..*self }
    }

    /// This, and then `next` done to where it went.
    pub fn then(&self, next: &Pose, aspect: f64) -> Pose {
        Pose {
            anchor: self.anchor,
            at: next.map(self.at, aspect),
            scale: self.scale * next.scale,
            rotation: self.rotation + next.rotation,
        }
    }

    /// What undoes it.
    pub fn undone(&self) -> Pose {
        Pose { anchor: self.at, at: self.anchor, scale: 1.0 / self.scale, rotation: -self.rotation }
    }

    /// Without the parts that are not followed.
    pub fn only(self, scale: bool, rotation: bool) -> Pose {
        Pose {
            scale: if scale { self.scale } else { 1.0 },
            rotation: if rotation { self.rotation } else { 0.0 },
            ..self
        }
    }
}

/// A time as the samples have it.
pub fn micros(t: Time) -> i64 {
    (t.as_secs_f64() * TIME).round() as i64
}

/// A sample's time.
pub fn time_of(micros: i64) -> Time {
    Time::from_micros_approx(micros)
}

impl Run {
    fn pose(&self, i: usize) -> Pose {
        let s = &self.path.list()[i];
        Pose { anchor: self.anchor, at: s.at, scale: s.scale, rotation: s.rotation }
    }

    /// Whether `next` goes on at the frame after this run's last.
    fn goes_on_in(&self, next: &Run) -> bool {
        let list = self.path.list();
        let theirs = next.path.list();
        let length = |l: &[Sample], at: usize| (at + 1 < l.len()).then(|| l[at + 1].time - l[at].time);
        let frame = list.len().checked_sub(2).and_then(|i| length(list, i)).or_else(|| length(theirs, 0));
        let gap = next.path.first().time - self.path.last().time;
        frame.map_or(gap <= LONE, |f| gap as f64 <= f as f64 * GAP)
    }
}

/// What a new run's first or last frame is, for the old track beyond it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum End {
    /// Where the user had it begin: what is beyond stays where it is.
    Start,
    /// It got to where it was to go, or was stopped. The old run it ends in goes on from there
    /// (it was measured from frame to frame, and still says how the thing moves) as far as this
    /// time; what is beyond that, or has a gap between, stays where it is.
    Reached(i64),
    /// The thing was lost. What the old track said of the frames that go on from there is no
    /// truer than what it said of those that were measured again: it is taken away as far as this
    /// time. A part that was tracked for itself, a gap between, stays.
    Lost(i64),
}

fn placed(m: &Mask) -> [Option<f64>; 5] {
    [m.x, m.y, m.width, m.height, m.rotation]
}

/// Whether keyframes say where a mask is: they say for themselves where it was before.
fn keyed(c: &Clip, target: Target) -> bool {
    let list = |f: &str| c.keyframes.as_ref().and_then(|k| k.get(&target.key(f))).is_some_and(|k| !k.is_empty());
    ["x", "y", "width", "height", "rotation"].into_iter().any(list)
}

/// After an edit by hand of a clip's masks or grade, the playhead at `time` of its source (`was`:
/// the clip before): keeps in the track of a mask that was moved where it was.
pub fn note_moved(was: &Clip, now: &mut Clip, time: Option<Time>) {
    let masks = now.effects.as_ref().and_then(|e| e.masks.as_ref()).map_or(0, Vec::len);
    let windows = crate::secondary::list(now).iter().map(|s| Target::Window(s.id));
    for target in (0..masks).map(Target::Mask).chain(windows).collect::<Vec<_>>() {
        let (Some(old), Some(new)) = (target.of(was), target.of(now)) else { continue };
        let (from, to) = (placed(old), placed(new));
        let (Some(t), Some(u)) = (&old.track, &new.track) else { continue };
        if from == to || !t.same(u) || keyed(now, target) {
            continue;
        }
        let moved = time.map(micros).map(|time| {
            let first = t.moved.as_ref().filter(|m| (m.time - time).abs() <= NEAR && m.to == from);
            Moved { time, from: first.map_or(from, |m| m.from), to }
        });
        if let Some(t) = target.of_mut(now).and_then(|m| m.track.as_mut()) {
            t.moved = moved;
        }
    }
}

/// A mask of a clip as it was before the user put it right at the frame that shows `time` of the
/// source; `None`: that was not the last thing that moved it.
pub fn before_moved(c: &Clip, target: Target, time: Time) -> Option<Mask> {
    let mask = target.of(c)?;
    let m = mask.track.as_ref()?.moved.as_ref()?;
    if (m.time - micros(time)).abs() > NEAR || m.to != placed(mask) || keyed(c, target) {
        return None;
    }
    let [x, y, width, height, rotation] = m.from;
    Some(Mask { x, y, width, height, rotation, ..mask.clone() })
}

impl Track {
    /// Whether it is the same track, wherever the user has moved its mask since.
    pub fn same(&self, other: &Track) -> bool {
        let of = |t: &Track| (t.scale, t.rotation);
        self.file == other.file && of(self) == of(other) && self.runs == other.runs
    }

    fn count(&self) -> usize {
        self.runs.iter().map(|r| r.path.list().len()).sum()
    }

    /// The run and sample of the frame shown at `time` of the source: the last that starts at or
    /// before it (`before`: before it, as a clip played backwards shows them).
    fn sample(&self, time: Time, before: bool) -> Option<(usize, usize)> {
        let t = micros(time) + if before { -NEAR } else { NEAR };
        let run = self.runs.partition_point(|r| r.path.first().time <= t).checked_sub(1)?;
        let at = self.runs[run].path.list().partition_point(|s| s.time <= t);
        Some((run, at - 1))
    }

    /// Where the mask goes at `time` of the source ([`Track::sample`]'s `before`).
    pub fn place(&self, time: Time, before: bool) -> Place {
        let Some((r, i)) = self.sample(time, before) else {
            return Place { from: self.runs.first().map_or(Pose::IDENTITY, |r| r.pose(0)), to: None };
        };
        let run = &self.runs[r];
        let last = run.path.list().len() - 1;
        let next = self.runs.get(r + 1).filter(|n| i == last && !run.goes_on_in(n));
        let to = next.map(|next| {
            let (a, b) = (run.path.last().time, next.path.first().time);
            (next.pose(0), ((micros(time) - a) as f64 / (b - a) as f64).clamp(0.0, 1.0))
        });
        Place { from: run.pose(i), to }
    }

    /// Whether the frame shown at `time` was tracked ([`Track::sample`]'s `before`).
    pub fn knows(&self, time: Time, before: bool) -> bool {
        self.sample(time, before).is_some_and(|(r, i)| {
            let list = self.runs[r].path.list();
            let frame = |i: usize| (i + 1 < list.len()).then(|| list[i + 1].time - list[i].time);
            let length = frame(i).or_else(|| i.checked_sub(1).and_then(frame)).unwrap_or(LONE);
            let end = list[i].time as f64 + length as f64 * GAP;
            let next = self.runs.get(r + 1).map_or(f64::MAX, |n| n.path.first().time as f64);
            i + 1 < list.len() || (micros(time) as f64) < end.min(next)
        })
    }

    /// The stretches of frames that were tracked, first and last frame's time, in order; runs that
    /// go on from one another are one.
    pub fn spans(&self) -> Vec<(Time, Time)> {
        let mut out: Vec<(i64, i64)> = Vec::new();
        for (i, r) in self.runs.iter().enumerate() {
            let (a, b) = (r.path.first().time, r.path.last().time);
            match out.last_mut() {
                Some(s) if self.runs[i - 1].goes_on_in(r) => s.1 = b,
                _ => out.push((a, b)),
            }
        }
        out.into_iter().map(|(a, b)| (time_of(a), time_of(b))).collect()
    }

    /// The run a new one that begins at `time` goes on with, if the frame there is one of it: its
    /// anchor, for a mask that has hardly moved since.
    pub fn anchor_at(&self, time: Time) -> Option<[f64; 2]> {
        let (r, i) = self.sample(time, false)?;
        ((self.runs[r].path.list()[i].time - micros(time)).abs() <= NEAR).then_some(self.runs[r].anchor)
    }

    /// The same track for a mask whose user moved it by `by` (where the points of the mask as it is
    /// now were before that, in a picture `aspect` times as wide as high): it is drawn where it
    /// was before.
    pub fn as_before(&self, by: &Pose, aspect: f64) -> Result<Track, String> {
        let by = by.only(self.scale == Some(true), self.rotation == Some(true));
        let of = |s: &Sample| Sample { scale: s.scale * by.scale, rotation: s.rotation + by.rotation, ..*s };
        let run = |r: &Run| {
            let path = Samples::new(&r.path.list().iter().map(of).collect::<Vec<_>>())?;
            Ok::<_, String>(Run { anchor: by.unmap(r.anchor, aspect), path })
        };
        Ok(Track { runs: self.runs.iter().map(run).collect::<Result<_, _>>()?, ..self.clone() })
    }

    /// `old` (as it is drawn: a mask that was moved is [`Track::as_before`] first) with `run` put in, whose first and last frames are such `ends`: the frames it
    /// measured are replaced, all others stay but those an end says otherwise of. `aspect` is the
    /// picture's. With it, how many frames of the old track were taken away.
    pub fn joined(
        old: Option<&Track>,
        file: &str,
        run: Run,
        ends: [End; 2],
        aspect: f64,
    ) -> Result<(Track, usize), String> {
        let same: &[Run] = old.filter(|t| t.file == file).map_or(&[], |t| &t.runs);
        let flag = |of: fn(&Track) -> Option<bool>| old.and_then(of) == Some(true);
        let drawn = |p: Pose| p.only(flag(|t| t.scale), flag(|t| t.rotation));
        let (first, last) = (run.path.first().time, run.path.last().time);
        // The new run's sample `i` where `r` goes past it, and `r`'s there.
        let met = |i: usize, r: &Run, s: usize| {
            let there = r.path.list()[s].time == run.path.list()[i].time;
            let (new, old) = (run.pose(i), r.pose(s));
            there.then(|| [new, old, drawn(new), drawn(old)])
        };
        let mut gone = 0;
        // Those before it, from its first frame back.
        let mut runs: Vec<Run> = Vec::new();
        let mut on = true;
        for (n, r) in same.iter().enumerate().rev() {
            let list = r.path.list();
            let a = list.partition_point(|s| s.time < first);
            if a == 0 {
                continue;
            }
            on &= a < list.len() || r.goes_on_in(&run) || same.get(n + 1).is_some_and(|next| r.goes_on_in(next));
            // (From `keep` on it is this end's to say; what is before that stays.)
            let keep = match ends[0] {
                End::Start => a,
                End::Reached(limit) => list[..a].partition_point(|s| s.time < limit),
                End::Lost(limit) if on => list[..a].partition_point(|s| s.time < limit),
                End::Lost(_) => a,
            };
            match ends[0] {
                End::Lost(_) => gone += a - keep,
                _ if keep < a => {
                    let meets = (a < list.len()).then(|| met(0, r, a)).flatten();
                    runs.push(moved(r, &list[keep..a], meets, aspect)?);
                }
                _ => {}
            }
            if keep > 0 {
                runs.push(moved(r, &list[..keep], None, aspect)?);
            }
        }
        runs.reverse();
        // Those after it, from its last frame on.
        let mut after: Vec<Run> = Vec::new();
        let mut on = true;
        for (n, r) in same.iter().enumerate() {
            let list = r.path.list();
            let b = list.partition_point(|s| s.time <= last);
            if b == list.len() {
                continue;
            }
            on &= b > 0 || run.goes_on_in(r) || n.checked_sub(1).is_some_and(|n| same[n].goes_on_in(r));
            let from = match ends[1] {
                End::Start => b,
                End::Reached(limit) => b.max(list.partition_point(|s| s.time <= limit)),
                End::Lost(limit) if on => b.max(list.partition_point(|s| s.time <= limit)),
                End::Lost(_) => b,
            };
            match ends[1] {
                End::Lost(_) => gone += from - b,
                _ if b < from => {
                    let meets = b.checked_sub(1).and_then(|s| met(run.path.list().len() - 1, r, s));
                    after.push(moved(r, &list[b..from], meets, aspect)?);
                }
                _ => {}
            }
            if from < list.len() {
                after.push(moved(r, &list[from..], None, aspect)?);
            }
        }
        runs.push(run);
        runs.extend(after);
        // Runs of one anchor that go on from one another are one.
        let mut joined: Vec<Run> = Vec::new();
        for r in runs {
            match joined.last_mut() {
                Some(l) if l.anchor == r.anchor && l.goes_on_in(&r) => {
                    l.path = Samples::new(&[l.path.list(), r.path.list()].concat())?;
                }
                _ => joined.push(r),
            }
        }
        let track = Track {
            file: file.into(),
            scale: old.and_then(|t| t.scale),
            rotation: old.and_then(|t| t.rotation),
            runs: joined,
            moved: None,
            id: old.and_then(|t| t.id),
            extra: old.map(|t| t.extra.clone()).unwrap_or_default(),
        };
        if track.count() > MAX_SAMPLES || track.runs.len() > MAX_RUNS {
            return Err("This track has too many pieces. Delete it and track again.".into());
        }
        Ok((track, gone))
    }
}

/// `list` (samples of `run`) as a run of its own; moved, when it `meets` a new run's end in
/// another place (the new run's pose there and its own, as they are drawn), so that it goes on from
/// there.
fn moved(run: &Run, list: &[Sample], meets: Option<[Pose; 4]>, aspect: f64) -> Result<Run, String> {
    let as_it_is = || Ok(Run { anchor: run.anchor, path: Samples::new(list)? });
    let Some([new, old, new_drawn, old_drawn]) = meets else { return as_it_is() };
    let goes = |p: [f64; 2]| new_drawn.map(old_drawn.unmap(p, aspect), aspect);
    let (to, turn) = (goes(old.at), new.rotation - old.rotation);
    let off = (to[0] - old.at[0]).abs().max((to[1] - old.at[1]).abs());
    if off <= 2.0 / PLACE && (new.scale - old.scale).abs().max(turn.abs()) <= 2.0 / TURN {
        return as_it_is();
    }
    let of = |s: &Sample| Sample {
        at: goes(s.at),
        scale: s.scale * new.scale / old.scale,
        rotation: s.rotation + turn,
        ..*s
    };
    Ok(Run { anchor: run.anchor, path: Samples::new(&list.iter().map(of).collect::<Vec<_>>())? })
}

/// Checks a track in a project file.
pub(crate) fn validate(track: &Value, what: &str) -> Result<(), String> {
    let bad = |m: String| Err(format!("Invalid {what}track: {m}"));
    if plain_object(Some(track)).is_none() {
        return bad("not an object".into());
    }
    if !string(get(track, "file")).is_some_and(|f| !f.is_empty() && f.len() <= MAX_FILE) {
        return bad("it does not say which file it is of".into());
    }
    for flag in ["scale", "rotation"] {
        if has(track, flag) && js::boolean(get(track, flag)).is_none() {
            return bad(format!("{flag} must be true or false"));
        }
    }
    if has(track, "id") && !get(track, "id").and_then(|v| v.as_u64()).is_some_and(|v| (1..=MAX_ID).contains(&v)) {
        return bad("its id is a number from 1".into());
    }
    if has(track, "moved") {
        let moved = get(track, "moved");
        let time = moved.and_then(|m| get(m, "time")).and_then(|t| t.as_i64());
        let place = |f: &str| {
            let list = moved.and_then(|m| array(get(m, f)));
            list.is_some_and(|l| {
                l.len() == 5
                    && l.iter().zip(MASK_PROPS).all(|(v, (_, least, most))| {
                        v.is_null() || finite(Some(v)).is_some_and(|v| (least..=most).contains(&v))
                    })
            })
        };
        if !time.is_some_and(|t| (0..=(LATEST * TIME) as i64).contains(&t)) || !place("from") || !place("to") {
            return bad("where its mask was moved from is not one".into());
        }
    }
    let Some(runs) = array(get(track, "runs")).filter(|r| (1..=MAX_RUNS).contains(&r.len())) else {
        return bad(format!("it has 1 to {MAX_RUNS} runs"));
    };
    let (mut count, mut end) = (0, i64::MIN);
    for run in runs {
        let anchor = array(get(run, "anchor"));
        if !anchor.is_some_and(|a| a.len() == 2 && a.iter().all(|v| finite(Some(v)).is_some_and(|v| v.abs() <= FAR))) {
            return bad("a run needs an anchor".into());
        }
        let Some(path) = string(get(run, "path")) else { return bad("a run needs a path".into()) };
        let list = match decode(path) {
            Ok(list) => list,
            Err(e) => return bad(e),
        };
        if list[0].time <= end {
            return bad("its runs are not in order".into());
        }
        end = list[list.len() - 1].time;
        count += list.len();
        if count > MAX_SAMPLES {
            return bad(format!("it has more than {MAX_SAMPLES} samples"));
        }
    }
    Ok(())
}

/// What on a clip can follow a track.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Target {
    /// The clip's mask at this place of its list.
    Mask(usize),
    /// The window of the secondary correction with this id.
    Window(u8),
}

impl Track {
    /// The same measurements of the same file, wherever the user moved the mask since.
    pub fn measured_as(&self, other: &Track) -> bool {
        self.file == other.file && self.runs == other.runs
    }

    /// On the same thing: the same [`Track::id`], or, where one has none, the same measurements.
    pub fn same_thing(&self, other: &Track) -> bool {
        match (self.id, other.id) {
            (Some(a), Some(b)) => a == b,
            _ => self.measured_as(other),
        }
    }
}

impl Target {
    /// The mask it is of a clip.
    pub fn of(self, c: &Clip) -> Option<&Mask> {
        match self {
            Target::Mask(n) => c.effects.as_ref()?.masks.as_ref()?.get(n),
            Target::Window(id) => crate::secondary::find(c, id)?.window.as_ref(),
        }
    }

    /// The same, to change.
    pub fn of_mut(self, c: &mut Clip) -> Option<&mut Mask> {
        match self {
            Target::Mask(n) => c.effects.as_mut()?.masks.as_mut()?.get_mut(n),
            Target::Window(id) => crate::secondary::find_mut(c, id)?.window.as_mut(),
        }
    }

    /// The keyframe list of one of its values.
    pub fn key(self, field: &str) -> String {
        match self {
            Target::Mask(n) => format!("mask.{n}.{field}"),
            Target::Window(id) => crate::secondary::key(id, &format!("window.{field}")),
        }
    }
}

/// Takes the tracks, and what was worked out of the picture ([`crate::maps`]), off everything of a
/// clip that has one.
pub fn drop_all(c: &mut Clip) {
    let masks = c.effects.iter_mut().filter_map(|e| e.masks.as_mut()).flatten();
    masks.for_each(leave);
    c.color.iter_mut().for_each(drop_windows);
}

/// The same for the windows of a grade.
pub fn drop_windows(c: &mut ClipColor) {
    let windows = c.secondaries.iter_mut().flatten();
    windows.filter_map(|s| s.window.as_mut()).for_each(leave);
}

/// What a mask knows of its own footage.
fn leave(m: &mut Mask) {
    (m.track, m.map, m.clicks) = (None, None, None);
}

/// The file a clip shows the pictures of, as its project names it (a multicam clip: that of its
/// angle): a track goes along when what follows it is pasted on a clip of the same one. (`None`: it
/// has none of its own.)
pub fn footage(p: &Project, c: &Clip) -> Option<String> {
    footage_in(&p.media, c)
}

/// [`footage`] of a clip whose media is in `media`.
pub(crate) fn footage_in(media: &[Arc<Media>], c: &Clip) -> Option<String> {
    let find = |id: &str| media.iter().find(|m| m.id == *id);
    let mut m = find(c.media_id.as_deref()?)?;
    // (An angle can be a subclip of the multicam clip itself.)
    let mut seen = vec![&m.id];
    loop {
        let angle = |m: &Media| {
            Some(m.multicam.as_ref()?.angles.get(c.multicam_angle.map_or(0, usize::from))?.media_id.clone())
        };
        let next = m.parent_media_id.clone().filter(|p| !p.is_empty()).or_else(|| angle(m));
        let Some(next) = next.filter(|id| !seen.contains(&id)) else { break };
        m = find(&next)?;
        seen.push(&m.id);
    }
    let names = [m.original_src.as_deref(), m.path.as_deref(), Some(m.src.as_str())];
    names.into_iter().flatten().find(|n| !n.is_empty()).map(Into::into)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ASPECT: f64 = 16.0 / 9.0;
    /// 23.976 frames a second, in microseconds.
    const FRAME: f64 = 1001.0 / 24_000.0 * 1e6;

    fn samples(from: i64, to: i64, f: impl Fn(f64) -> Sample) -> Samples {
        let of = |i: i64| Sample { time: (i as f64 * FRAME).round() as i64, ..f(i as f64) };
        Samples::new(&(from..=to).map(of).collect::<Vec<_>>()).unwrap()
    }

    fn pan(i: f64) -> Sample {
        Sample { time: 0, at: [0.3 + 0.002 * i, 0.5 - 0.001 * i], scale: 1.0 + 0.01 * i, rotation: -0.005 * i }
    }

    fn track(runs: Vec<Run>) -> Track {
        Track {
            file: "f".into(),
            scale: Some(true),
            rotation: Some(true),
            runs,
            moved: None,
            id: None,
            extra: Default::default(),
        }
    }

    /// Tracked on from its first frame, to where it was to go.
    const ON: [End; 2] = [End::Start, End::Reached(i64::MAX)];

    fn joined(old: &Track, file: &str, run: Run, ends: [End; 2]) -> Track {
        Track::joined(Some(old), file, run, ends, ASPECT).unwrap().0
    }

    fn at(i: f64) -> Time {
        Time::from_secs_f64(i * FRAME / 1e6).unwrap()
    }

    fn near(a: Pose, b: Pose) -> bool {
        // (The same of any point.)
        [[0.0, 0.0], [1.0, 0.3]].iter().all(|p| {
            let (x, y) = (a.map(*p, ASPECT), b.map(*p, ASPECT));
            (x[0] - y[0]).abs() < 4e-4 && (x[1] - y[1]).abs() < 4e-4
        })
    }

    #[test]
    fn samples_come_back_as_they_were_and_are_small() {
        let s = samples(0, 86_400, |i| {
            // A hand-held shot of something that comes nearer.
            let w = |f: f64| (i * f).sin();
            let at = [0.5 + 0.1 * w(0.01) + 0.002 * w(1.3), 0.5 + 0.05 * w(0.013) + 0.002 * w(1.7)];
            Sample { time: 0, at, scale: 1.5 + 0.4 * w(0.004), rotation: 0.05 * w(0.02) }
        });
        let text = serde_json::to_string(&s).unwrap();
        let back: Samples = serde_json::from_str(&text).unwrap();
        assert_eq!(back.list(), s.list());
        println!("an hour: {} KB, {:.1} characters a sample", text.len() / 1024, text.len() as f64 / 86_401.0);
        assert!(text.len() < 9 * 86_401, "{}", text.len());
        // Rounded to half a step.
        let exact = pan(77.0);
        let kept = samples(77, 77, pan).list()[0];
        assert!((kept.at[0] - exact.at[0]).abs() <= 0.51 / PLACE && (kept.scale - exact.scale).abs() <= 0.51 / TURN);
        // A place left of the picture, a turn the other way.
        let far = Sample { time: 5, at: [-3.25, 40.5], scale: 0.001, rotation: -999.0 };
        assert_eq!(Samples::new(&[far]).unwrap().list(), [far]);
    }

    #[test]
    fn damaged_paths_are_refused() {
        let good = encode(samples(0, 3, pan).list());
        assert!(decode(&good).is_ok());
        for (text, says) in [
            (String::new(), "is empty"),
            (good[..good.len() - 1].into(), "ends in the middle"),
            (good.clone() + "A", "ends in the middle"),
            (good.replacen(&good[..1], "é", 1), "is not one"),
            (good.clone() + " ", "is not one"),
            ("////////////A".into(), "too large"),
            // Not one microsecond on.
            (encode(&[pan(0.0), pan(0.0)]), "back in time"),
            (encode(&[Sample { at: [101.0, 0.0], ..pan(0.0) }]), "too far"),
            (encode(&[Sample { scale: 0.0, ..pan(0.0) }]), "too far"),
            (encode(&[Sample { rotation: 1001.0, ..pan(0.0) }]), "too far"),
            (encode(&[Sample { time: -1, ..pan(0.0) }]), "too far"),
        ] {
            let said = decode(&text).unwrap_err();
            assert!(said.contains(says), "{text:?}: wanted {says:?}, got {said:?}");
        }
        // The largest numbers there are: refused, not overflowed.
        for n in 1..40 {
            let _ = decode(&"+".repeat(n));
            let _ = decode(&("9999999999f".repeat(n)));
        }
    }

    #[test]
    fn a_frame_has_its_own_place_all_the_time_it_is_shown() {
        let t = track(vec![Run { anchor: [0.3, 0.5], path: samples(10, 20, pan) }]);
        let of = |i: f64| Pose { anchor: [0.3, 0.5], at: pan(i).at, scale: pan(i).scale, rotation: pan(i).rotation };
        for i in 10..=20 {
            let i = f64::from(i);
            for (part, before) in [(0.0, false), (0.5, false), (0.99, false), (1.0, true), (0.01, true)] {
                let p = t.place(at(i + part), before).pose(ASPECT);
                assert!(near(p, of(i)), "{i} + {part}, {before}: {p:?}");
            }
        }
        // Outside it stands still.
        assert!(near(t.place(Time::ZERO, false).pose(ASPECT), of(10.0)));
        assert!(near(t.place(at(500.0), false).pose(ASPECT), of(20.0)));
        for (i, known) in [(9.0, false), (10.0, true), (14.5, true), (20.5, true), (22.0, false)] {
            assert_eq!(t.knows(at(i), false), known, "{i}");
        }
        assert_eq!(t.spans().len(), 1);
        assert_eq!(t.spans()[0], (at(10.0), at(20.0)).map_micros());
    }

    trait Micros {
        fn map_micros(self) -> Self;
    }
    impl Micros for (Time, Time) {
        fn map_micros(self) -> Self {
            (time_of(micros(self.0)), time_of(micros(self.1)))
        }
    }

    #[test]
    fn a_pose_goes_there_and_back() {
        let p = Pose { anchor: [0.3, 0.6], at: [0.7, 0.1], scale: 1.7, rotation: 0.9 };
        for q in [[0.0, 0.0], [0.4, 1.2]] {
            let back = p.unmap(p.map(q, ASPECT), ASPECT);
            assert!((back[0] - q[0]).abs() < 1e-12 && (back[1] - q[1]).abs() < 1e-12);
            // Said of another point it is the same.
            let other = p.about([0.9, 0.2], ASPECT).map(q, ASPECT);
            assert!((other[0] - p.map(q, ASPECT)[0]).abs() < 1e-12);
        }
        // Clockwise: from right of the anchor to below it, and a circle stays one.
        let quarter = Pose { rotation: std::f64::consts::FRAC_PI_2, scale: 1.0, at: [0.5; 2], anchor: [0.5; 2] };
        let below = quarter.map([0.6, 0.5], ASPECT);
        assert!((below[0] - 0.5).abs() < 1e-12 && (below[1] - (0.5 + 0.1 * ASPECT)).abs() < 1e-12, "{below:?}");
    }

    #[test]
    fn a_new_run_replaces_its_frames_and_the_rest_goes_on_from_it() {
        let old = track(vec![Run { anchor: [0.3, 0.5], path: samples(0, 100, pan) }]);
        // From frame 40 to 60 it now goes another way.
        let start = old.place(at(40.0), false).pose(ASPECT).about([0.4, 0.5], ASPECT);
        let other = |i: f64| Sample {
            time: 0,
            at: [start.at[0], start.at[1] + 0.004 * (i - 40.0)],
            scale: start.scale,
            rotation: start.rotation,
        };
        let new = Run { anchor: [0.4, 0.5], path: samples(40, 60, other) };
        let t = joined(&old, "f", new.clone(), ON);
        assert_eq!((t.count(), t.spans().len(), t.scale), (101, 1, Some(true)));
        for i in [0, 20, 39, 40] {
            let i = at(f64::from(i));
            assert!(near(t.place(i, false).pose(ASPECT), old.place(i, false).pose(ASPECT)), "the frames before stay");
        }
        assert!((t.place(at(50.0), false).pose(ASPECT).at[1] - (start.at[1] + 0.04)).abs() < 2e-5);
        // After it the thing moves as it was measured to: the same steps from another place.
        let step = |t: &Track, i: f64| {
            let (a, b) = (t.place(at(i), false).pose(ASPECT), t.place(at(i + 1.0), false).pose(ASPECT));
            (b.scale / a.scale, b.rotation - a.rotation, b.map([0.4, 0.5], ASPECT), a.map([0.4, 0.5], ASPECT))
        };
        for i in [60.0, 61.0, 80.0] {
            let (new, was) = (step(&t, i), step(&old, i));
            assert!((new.0 - was.0).abs() < 3e-4 && (new.1 - was.1).abs() < 3e-4, "frame {i}");
            let moved = |s: ([f64; 2], [f64; 2])| ((s.0[0] - s.1[0]) * ASPECT).hypot(s.0[1] - s.1[1]);
            let (a, b) = (moved((new.2, new.3)), moved((was.2, was.3)));
            // (The size at frame 60 is another, and distances with it.)
            let size = start.scale / old.place(at(60.0), false).pose(ASPECT).scale;
            assert!((a - b * size).abs() < 2e-4, "frame {i}: {a} against {b} at {size}");
        }
        // A mask that follows the place only stays where it was before too, and goes on without a
        // jump, though it was measured to turn.
        let place = |t: &Track, i: f64| t.place(at(i), false).pose(ASPECT).only(false, false).map([0.4, 0.5], ASPECT);
        let old = Track { scale: None, rotation: None, ..old };
        let from = place(&old, 40.0);
        let new_way = |i: f64| Sample { at: [from[0], from[1] + 0.004 * (i - 40.0)], ..other(i) };
        let t = Run { anchor: [0.4, 0.5], path: samples(40, 60, new_way) };
        let t = joined(&old, "f", t, ON);
        for i in [0.0, 20.0, 39.0, 40.0] {
            let (a, b) = (place(&t, i), place(&old, i));
            assert!((a[0] - b[0]).abs() < 2e-5 && (a[1] - b[1]).abs() < 2e-5, "frame {i}");
        }
        for i in [60.0, 80.0, 99.0] {
            for c in 0..2 {
                let (new, was) = (place(&t, i + 1.0)[c] - place(&t, i)[c], place(&old, i + 1.0)[c] - place(&old, i)[c]);
                assert!((new - was).abs() < 5e-5, "frame {i}: {new} {was}");
            }
        }
        // One frame less: only what is measured is replaced; another file's track is replaced whole.
        assert_eq!(joined(&old, "g", new, ON).count(), 21);
    }

    #[test]
    fn frame_by_frame_it_stays_one_run() {
        let anchor = [0.3, 0.5];
        let mut t = track(vec![Run { anchor, path: samples(5, 6, pan) }]);
        for i in 6..30 {
            t = joined(&t, "f", Run { anchor, path: samples(i, i + 1, pan) }, ON);
        }
        // And back before the start.
        t = joined(&t, "f", Run { anchor, path: samples(0, 5, pan) }, [End::Reached(i64::MIN), End::Start]);
        assert_eq!((t.runs.len(), t.count()), (1, 31));
        assert_eq!(t.runs[0].path, samples(0, 30, pan));
    }

    #[test]
    fn between_two_runs_with_frames_missing_it_goes_straight_on() {
        let anchor = [0.3, 0.5];
        let still = |x: f64| move |_: f64| Sample { time: 0, at: [x, 0.5], scale: 1.0, rotation: 0.0 };
        let (a, b) =
            (Run { anchor, path: samples(0, 10, still(0.3)) }, Run { anchor, path: samples(20, 30, still(0.5)) });
        let t = joined(&track(vec![a]), "f", b, ON);
        assert_eq!(t.spans().len(), 2);
        for (i, x) in [(10.0, 0.3), (12.5, 0.35), (15.0, 0.4), (20.0, 0.5)] {
            assert!((t.place(at(i), false).pose(ASPECT).at[0] - x).abs() < 1e-4, "{i}");
        }
        // Two of different points of the mask, one of them larger and turned: every point goes
        // straight from the one to the other.
        let b = Run { anchor: [0.6, 0.2], path: samples(20, 30, pan) };
        let two = track(vec![t.runs[0].clone(), b]);
        let goes = |i: f64| two.place(at(i), false).pose(ASPECT);
        assert!(near(goes(10.0), t.place(at(10.0), false).pose(ASPECT)));
        assert!(near(goes(20.0), two.runs[1].pose(0)));
        let (from, to) = (goes(10.0).map([0.6, 0.2], ASPECT), goes(20.0).map([0.6, 0.2], ASPECT));
        for c in 0..2 {
            assert!((goes(15.0).map([0.6, 0.2], ASPECT)[c] - (from[c] + to[c]) / 2.0).abs() < 1e-4);
        }
        // The first run measured again leaves the second where it was put.
        let again = Run { anchor, path: samples(0, 10, still(0.2)) };
        let t = joined(&t, "f", again, ON);
        assert_eq!(t.place(at(25.0), false).pose(ASPECT).at[0], 0.5);
    }

    #[test]
    fn where_the_thing_was_lost_nothing_old_goes_on() {
        let anchor = [0.3, 0.5];
        let part = |a: i64, b: i64| Run { anchor, path: samples(a, b, pan) };
        // One part in two runs (another anchor), and two others with gaps between.
        let other = Run { anchor: [0.4, 0.5], path: samples(51, 100, pan) };
        let old = track(vec![part(0, 20), part(30, 50), other, part(120, 150)]);
        let us = |i: i64| (i as f64 * FRAME).round() as i64;
        let spans = |t: &Track| -> Vec<(i64, i64)> {
            let n = |t: Time| (micros(t) as f64 / FRAME).round() as i64;
            t.spans().into_iter().map(|(a, b)| (n(a), n(b))).collect()
        };
        assert_eq!(spans(&old), [(0, 20), (30, 100), (120, 150)]);
        let new = || part(40, 60);
        // What it does not know of the old one is kept.
        let extra = Extra::from_iter([("later".to_string(), Value::from(7))]);
        assert_eq!(joined(&Track { extra: extra.clone(), ..old.clone() }, "f", new(), ON).extra, extra);
        for (ends, are, gone) in [
            (ON, vec![(0, 20), (30, 100), (120, 150)], 0),
            // To the end of all: the part it was in, not the one tracked after a gap.
            ([End::Start, End::Lost(i64::MAX)], vec![(0, 20), (30, 60), (120, 150)], 40),
            ([End::Lost(i64::MIN), End::Reached(i64::MAX)], vec![(0, 20), (40, 100), (120, 150)], 10),
            ([End::Lost(i64::MIN), End::Lost(i64::MAX)], vec![(0, 20), (40, 60), (120, 150)], 50),
            // To the marks: what is outside them stays.
            ([End::Start, End::Lost(us(80))], vec![(0, 20), (30, 60), (81, 100), (120, 150)], 20),
            ([End::Lost(us(35)), End::Reached(i64::MAX)], vec![(0, 20), (30, 34), (40, 100), (120, 150)], 5),
        ] {
            let (t, n) = Track::joined(Some(&old), "f", new(), ends, ASPECT).unwrap();
            assert_eq!((spans(&t), n), (are, gone), "{ends:?}");
        }
        // It ends exactly where the old part's first run does: the second goes on from it.
        let (t, n) = Track::joined(Some(&old), "f", part(40, 50), [End::Start, End::Lost(i64::MAX)], ASPECT).unwrap();
        assert_eq!((spans(&t), n), (vec![(0, 20), (30, 50), (120, 150)], 50));
        // What is outside the marks stays where it was, wherever the new one ended; within them the
        // old one goes on from there.
        let away = |i: f64| Sample { at: [0.9, 0.9], ..pan(i) };
        let new = Run { anchor, path: samples(40, 60, away) };
        for (ends, goes_on) in [
            (End::Start, false),
            (End::Lost(us(80)), false),
            (End::Reached(us(80)), true),
            (End::Reached(us(60)), false),
        ] {
            let t = joined(&old, "f", new.clone(), [End::Start, ends]);
            let is = |i: f64| (t.place(at(i), false).pose(ASPECT), old.place(at(i), false).pose(ASPECT));
            assert!(near(is(81.0).0, is(81.0).1) && near(is(100.0).0, is(100.0).1), "{ends:?}");
            assert_eq!(!near(is(80.0).0, is(80.0).1), goes_on || matches!(ends, End::Lost(_)), "{ends:?}");
            assert_eq!(t.spans().len(), if matches!(ends, End::Lost(_)) { 4 } else { 3 });
        }
    }

    #[test]
    fn put_right_by_hand_the_part_before_stays_where_it_was() {
        let anchor = [0.3, 0.5];
        let old = track(vec![Run { anchor, path: samples(0, 100, pan) }]);
        // Where the points of the mask as it is now were before it was moved, made larger and turned.
        let by = Pose { anchor: [0.45, 0.4], at: [0.35, 0.55], scale: 0.8, rotation: 0.3 };
        for flags in [(None, None), (Some(true), None), (None, Some(true)), (Some(true), Some(true))] {
            let old = Track { scale: flags.0, rotation: flags.1, ..old.clone() };
            let was = old.as_before(&by, ASPECT).unwrap();
            let only = |p: Pose| p.only(flags.0.is_some(), flags.1.is_some());
            for i in [0.0, 50.0, 100.0] {
                let drawn = |t: &Track| only(t.place(at(i), false).pose(ASPECT));
                assert!(near(drawn(&was), only(by).then(&drawn(&old), ASPECT)), "{flags:?} at {i}");
            }
            // A new run from another place at frame 40: those before it do not follow it there.
            let away = |i: f64| Sample { at: [0.9, 0.9], ..pan(i) };
            let t = joined(&was, "f", Run { anchor, path: samples(40, 100, away) }, ON);
            for i in [0.0, 39.0] {
                assert!(near(t.place(at(i), false).pose(ASPECT), was.place(at(i), false).pose(ASPECT)), "{i}");
            }
            assert_eq!(t.place(at(40.0), false).pose(ASPECT).at, [0.9, 0.9]);
        }
    }
}
