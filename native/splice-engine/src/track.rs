//! Tracking: windows and masks that follow a thing in a clip's picture. What a track is and how
//! it is stored is [`splice_model::track`]'s; the arithmetic between two pictures is
//! `crate::tracker`'s. Here a clip's part of its file is found ([`Shown`]), its frames are read
//! and followed in the background ([`prepare`], [`Tracking`]), and a track is applied to what a
//! layer draws.
//!
//! **Which pictures.** The file's own, as decoded: before the input colour, the grade, the
//! stabilisation and the clip's transform, so none of those changes a track. The masks of a
//! stabilised clip are on the stabilised picture; a track says where the thing is in the file's,
//! and is taken through the stabilisation of each frame when it is drawn ([`TrackPlan::drawn`]).
//!
//! **Which frames.** Those of the file that the clip shows, its transitions' included, one by
//! one with their own times; a clip played faster shows some of them only.
//!
//! **Backwards** the frames are read in groups that begin at a keyframe, each decoded forward and
//! followed from its end.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use splice_media::{FrameIndex, VideoDecoder, VideoOptions};
use splice_model::edit::curves;
use splice_model::schema::{Clip, ClipKind, Media};
use splice_model::track::{self as model, Place, Pose, Run, Sample, Samples, Target, Track, micros};
use splice_model::{FrameRate, Project, Time};
use splice_render::{Affine, Mask};

use crate::plan::{self, Pick};
use crate::tracker::{Luma, Rect, Region, Similar, Tracker};

pub use crate::tracker::Lost;

/// Why a track is not drawn.
pub const OTHER_FILE: &str = "what this clip's mask or window follows was tracked in another file: \
    track it again, or delete the track";
/// Pictures held to go backwards, bytes at most.
const HELD: usize = 384 << 20;
/// A new track goes on with the old one's point when the mask's middle is this near to it
/// (fractions of the picture).
const SAME: f64 = 0.02;

// ---------------------------------------------------------------------------------- drawing

/// What one mask or window of a layer follows, at one frame. (Its `Debug` form is part of a nested
/// sequence's cache key, through the frame plan.)
#[derive(Clone, Debug, PartialEq)]
pub struct TrackPlan {
    pub target: Target,
    /// Which of the masks that are drawn it is (`None`: a window, or one that is switched off).
    pub nth: Option<usize>,
    /// The file it was tracked in ([`print()`]).
    pub file: String,
    pub place: Place,
    /// What is followed besides the place.
    pub scale: bool,
    pub rotation: bool,
}

impl TrackPlan {
    /// How the mask is moved in a picture `aspect` times as wide as high, whose stabilisation
    /// (`held`, [`pose_of`]) is undone for it.
    pub fn drawn(&self, held: Option<&Pose>, aspect: f64) -> Pose {
        let mut pose = self.place.pose(aspect);
        if let Some(held) = held {
            pose = pose.then(&held.undone(), aspect);
        }
        pose.only(self.scale, self.rotation)
    }

    fn of(target: Target, nth: Option<usize>, t: &Track, time: Time, pick: Pick) -> TrackPlan {
        TrackPlan {
            target,
            nth,
            file: t.file.clone(),
            place: t.place(time, pick == Pick::Before),
            scale: t.scale == Some(true),
            rotation: t.rotation == Some(true),
        }
    }
}

/// Every track of a clip that shows its file at `time`.
pub(crate) fn plans(clip: &Clip, time: Time, pick: Pick) -> Vec<TrackPlan> {
    let (mut out, mut drawn) = (Vec::new(), 0);
    for (n, m) in clip.effects.iter().filter_map(|e| e.masks.as_ref()).flatten().enumerate() {
        let on = m.enabled != Some(false);
        if let Some(t) = &m.track {
            out.push(TrackPlan::of(Target::Mask(n), on.then_some(drawn), t, time, pick));
        }
        drawn += usize::from(on);
    }
    for s in splice_model::secondary::list(clip) {
        if let Some(t) = s.window.as_ref().and_then(|w| w.track.as_ref()) {
            out.push(TrackPlan::of(Target::Window(s.id), None, t, time, pick));
        }
    }
    out
}

/// A stabilisation's transform (the picture's pixels to the file's) as a pose of the picture.
pub(crate) fn pose_of(inner: &Affine, w: u32, h: u32) -> Pose {
    let (w, h) = (f64::from(w), f64::from(h));
    let (x, y) = inner.apply(w / 2.0, h / 2.0);
    let scale = (inner.a * inner.e - inner.b * inner.d).abs().sqrt().max(1e-6);
    Pose { anchor: [0.5; 2], at: [x / w, y / h], scale, rotation: inner.d.atan2(inner.a) }
}

pub(crate) fn move_mask(m: &mut Mask, pose: &Pose, aspect: f64) {
    [m.x, m.y] = pose.map([m.x, m.y], aspect);
    for size in [&mut m.w, &mut m.h, &mut m.feather, &mut m.expansion] {
        *size *= pose.scale;
    }
    m.angle += pose.rotation;
}

/// A pose as a map of the picture's fractions.
pub(crate) fn affine(pose: &Pose, aspect: f64) -> Affine {
    let [c, f] = pose.map([0.0, 0.0], aspect);
    let ([ax, dy], [bx, ey]) = (pose.map([1.0, 0.0], aspect), pose.map([0.0, 1.0], aspect));
    Affine { a: ax - c, b: bx - c, c, d: dy - f, e: ey - f, f }
}

/// What a track names its file by: its size and the hashes of its ends, the same for a copy of it
/// and for one that was renamed.
pub fn print(path: &Path) -> std::io::Result<String> {
    let id = splice_media::index_cache::FileIdentity::of(path)?;
    Ok(format!("{:x}-{:016x}-{:016x}", id.size, id.head_hash, id.tail_hash))
}

// -------------------------------------------------------------------- a clip's part of its file

/// What a clip shows of its file: its frames on the timeline (its transitions' included) and the
/// times of the file they show.
#[derive(Clone, Debug, PartialEq)]
pub struct Shown {
    clip: Arc<Clip>,
    before: Time,
    offset: Time,
    rate: FrameRate,
    /// The first frame, and the one after the last.
    pub frames: (i64, i64),
}

impl Shown {
    /// `clip`'s, as it is planned (a multicam clip: its angle's), and the item it plays; or why
    /// nothing in it can be tracked.
    pub fn of<'a>(project: &'a Project, clip: &str) -> Result<(Shown, &'a Media), String> {
        let expanded = splice_model::editorial::expand_multicam(project)?;
        let clips: Box<dyn Iterator<Item = &Arc<Clip>>> = match &expanded {
            Some(e) => Box::new(e.clips.iter()),
            None => Box::new(project.clips.iter()),
        };
        let c = clips.into_iter().find(|c| c.id == *clip && c.kind == ClipKind::Video);
        let none = || "Only a clip of a video file has something to follow.".to_string();
        let c = c.ok_or_else(none)?;
        let media = c.media_id.as_deref().and_then(|m| project.media_by_id(m)).ok_or_else(none)?;
        let (root, offset) = plan::root_media(project, media).map_err(|e| e.to_string())?;
        if root.nested_project.is_some() {
            return Err("A nested sequence cannot be tracked: open it and track in the clip itself.".into());
        }
        if root.native_generator.is_some()
            || root.adjustment == Some(true)
            || root.multicam.is_some()
            || plan::is_still(root)
        {
            return Err(none());
        }
        if root.raw == Some(true) {
            return Err("Camera RAW cannot be tracked.".into());
        }
        if root.offline == Some(true) {
            return Err(format!("{} is offline: relink it first.", root.name));
        }
        let (before, tail) = plan::lead_and_tail(project, c);
        let rate = project.frame_rate;
        let frames = (rate.frame_ceil(c.start - before), rate.frame_ceil(c.end() + tail));
        Ok((Shown { clip: c.clone(), before, offset, rate, frames }, root))
    }

    /// The time of the file that timeline frame `frame` shows, and whether it is the frame before
    /// that time that is shown (a clip played backwards).
    pub fn source(&self, frame: i64) -> (Time, bool) {
        let (t, pick) = plan::source_at(&self.clip, self.before, self.rate.frames(frame));
        (t + self.offset, pick == Pick::Before)
    }

    /// Whether the clip plays its file backwards.
    pub fn backwards(&self) -> bool {
        self.clip.is_reverse() && curves::ramp_points(&self.clip).is_none()
    }

    /// The timeline frame that shows the file's frame at `time`, or the nearest to it.
    pub fn frame_at(&self, time: Time) -> i64 {
        let (first, stop) = self.frames;
        // The frames that have not got there yet, going the way the clip plays.
        let short = |f: i64| {
            let t = micros(self.source(f).0);
            if self.backwards() { t > micros(time) + 2 } else { t + 2 < micros(time) }
        };
        let (mut low, mut high) = (first, stop);
        while low < high {
            let middle = low + (high - low) / 2;
            if short(middle) { low = middle + 1 } else { high = middle }
        }
        // (Backwards, the last that had not is the one that shows it.)
        (if self.backwards() { low - 1 } else { low }).clamp(first, (stop - 1).max(first))
    }

    /// The first and last times of the file it shows.
    pub fn range(&self) -> (Time, Time) {
        let (a, b) = (self.source(self.frames.0).0, self.source((self.frames.1 - 1).max(self.frames.0)).0);
        (a.min(b), a.max(b))
    }
}

// --------------------------------------------------------------------------------- tracking

/// Which way to go from a frame, on the timeline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Way {
    Forward,
    Backward,
    Both,
    /// To the next timeline frame, or the one before.
    Step(bool),
}

/// Something to track: [`prepare`] makes it, [`run`] and [`Tracking::start`] do it.
#[derive(Clone, Debug)]
pub struct Job {
    /// The frame to begin at: its time in the file, and whether the frame before it is meant.
    here: (Time, bool),
    /// How far to go in the file, back and on.
    back: Option<(Time, bool)>,
    on: Option<(Time, bool)>,
    /// The mask as the user set it, at this frame.
    mask: Mask,
    old: Option<Track>,
    stabilised: Option<crate::effects::StabilizePlan>,
    /// One timeline frame only.
    step: bool,
}

/// Follows what `target` of a clip is on, from timeline frame `frame` on (`within`: not past these
/// timeline frames, the end not included).
pub fn prepare(
    project: &Project,
    clip: &str,
    target: Target,
    frame: i64,
    way: Way,
    within: Option<(i64, i64)>,
) -> Result<Job, String> {
    let (shown, _) = Shown::of(project, clip)?;
    let (mut first, mut stop) = shown.frames;
    if !(first..stop).contains(&frame) {
        return Err("Move the playhead onto the clip, to a frame where the mask is on what it is to follow.".into());
    }
    let mut end = "clip's";
    if let Some((a, b)) = within {
        (first, stop, end) = (first.max(a), stop.min(b), "marked range's");
        if !(first..stop).contains(&frame) {
            return Err("Move the playhead between the In and Out points.".into());
        }
    }
    let c = &shown.clip;
    let mask = target.of(c).ok_or("This mask or window is not there any more.")?;
    let local = (project.frame_rate.frames(frame) - c.start).as_secs_f64();
    let step = project.frame_rate.frame().as_secs_f64();
    let drawn = match target {
        Target::Mask(n) => crate::effects::render_mask(&crate::effects::mask_at(c, n, mask, local, step)),
        Target::Window(id) => crate::secondary::window_at(c, id, mask, local),
    };
    let last = (way != Way::Backward && way != Way::Step(false)).then(|| match way {
        Way::Step(_) => frame + 1,
        _ => stop - 1,
    });
    let start = (way != Way::Forward && way != Way::Step(true)).then(|| match way {
        Way::Step(_) => frame - 1,
        _ => first,
    });
    let inside = |f: Option<i64>| f.filter(|f| (first..stop).contains(f) && *f != frame).map(|f| shown.source(f));
    let (mut back, mut on) = (inside(start), inside(last));
    if back.is_none() && on.is_none() {
        let which = if matches!(way, Way::Backward | Way::Step(false)) { "first" } else { "last" };
        return Err(format!("This is the {end} {which} frame."));
    }
    if shown.backwards() {
        std::mem::swap(&mut back, &mut on);
    }
    let stabilised = crate::effects::effects_at(c, local, step).and_then(|e| e.stabilize);
    Ok(Job {
        here: shown.source(frame),
        back,
        on,
        mask: drawn,
        old: mask.track.clone(),
        stabilised,
        step: matches!(way, Way::Step(_)),
    })
}

/// What a caller says to each frame of progress.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Go {
    On,
    /// Stop here and keep what was followed.
    Stop,
    /// Stop and forget it.
    Cancel,
}

/// What came of it.
#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    /// The mask's track, with what was there before outside the frames that were followed.
    pub track: Track,
    /// The frames followed: the first and last one's time in the file, and how many.
    pub range: (Time, Time),
    pub frames: usize,
    /// Why it did not get to where it was to go, back and on.
    pub back: Option<Lost>,
    pub on: Option<Lost>,
}

impl Lost {
    /// It, said of the frame it happened at.
    pub fn says(self) -> &'static str {
        match self {
            Lost::Plain => "there is nothing in it to hold on to",
            Lost::Out => "it leaves the picture there",
            Lost::Covered => "it is covered there, or looks too different",
        }
    }
}

/// The mask as the part of the file's picture to follow.
struct Under {
    mask: Mask,
    /// From the mask as the user set it to the picture shown, and from there to the file's.
    shown: Pose,
    held: Pose,
    aspect: f64,
    /// The part of the picture's width and height that the tracker's has.
    part: [f64; 2],
}

impl Under {
    fn new(mask: &Mask, shown: Pose, held: Pose, aspect: f64, part: [f64; 2]) -> Under {
        // (Its hard shape, whatever it selects.)
        let mask = Mask { feather: 0.0, opacity: 1.0, invert: false, ..mask.clone() };
        Under { mask, shown, held, aspect, part }
    }
}

impl Region for Under {
    fn depth(&self, p: [f64; 2]) -> Option<f64> {
        let p = [p[0] * self.part[0], p[1] * self.part[1]];
        if p.iter().any(|v| !(0.0..=1.0).contains(v)) {
            return None;
        }
        let q = self.shown.unmap(self.held.unmap(p, self.aspect), self.aspect);
        // How far it may shrink and still have this place, in quarters.
        let small = (self.mask.w * self.aspect).min(self.mask.h) / 2.0;
        let within = |k: u32| {
            let less = small * f64::from(k) / 4.0;
            let m = Mask { expansion: self.mask.expansion - less, ..self.mask.clone() };
            m.coverage(q[0], q[1], self.aspect) >= 0.5
        };
        (0..4).rev().find(|k| within(*k)).map(|k| f64::from(k) / 3.0)
    }

    fn bounds(&self) -> Rect {
        let m = &self.mask;
        let e = m.expansion.max(0.0);
        let (hx, hy) = (m.w / 2.0 * self.aspect + e, m.h / 2.0 + e);
        let (sin, cos) = m.angle.sin_cos();
        let mut out = [f64::MAX, f64::MAX, f64::MIN, f64::MIN];
        // (A polygon's corners may be outside its box, by twice its size at most.)
        let far = if matches!(m.shape, splice_render::MaskShape::Polygon(_)) { 4.0 } else { 1.0 };
        for (x, y) in [(-hx, -hy), (hx, -hy), (-hx, hy), (hx, hy)].map(|(x, y)| (x * far, y * far)) {
            let p = [m.x + (cos * x - sin * y) / self.aspect, m.y + sin * x + cos * y];
            let q = self.held.map(self.shown.map(p, self.aspect), self.aspect);
            for c in 0..2 {
                let v = q[c] / self.part[c];
                out[c] = out[c].min(v);
                out[c + 2] = out[c + 2].max(v);
            }
        }
        out.map(|v| v.clamp(0.0, 1.0))
    }
}

/// Reads a file's luma.
struct Reader {
    decoder: VideoDecoder,
    index: Arc<FrameIndex>,
    start: Time,
    by: u32,
    /// The frame the decoder gives next.
    next: usize,
}

impl Reader {
    fn time(&self, n: usize) -> i64 {
        let t = self.index.time_of_model(self.index.pts[n]);
        micros(self.start + t.unwrap_or_else(|e| e.nearest.unwrap_or(Time::ZERO)))
    }

    fn read(&mut self, n: usize) -> Result<Luma, String> {
        let mut frame = None;
        if self.next == n {
            frame = self.decoder.next_frame().map_err(|e| e.to_string())?.filter(|f| f.frame_number == n as u64);
        }
        let frame = match frame {
            Some(f) => f,
            None => self.decoder.seek_frame(n as u64).map_err(|e| e.to_string())?,
        };
        self.next = n + 1;
        Luma::of(&frame, self.by)
    }
}

/// Tracks `job` in `path`: the file itself, never a proxy of it. `progress(done, of)` is asked
/// before each frame. An error is a sentence for the user; nothing is found then.
pub fn run(
    job: &Job,
    path: &Path,
    store: Option<&crate::stabilize::Store>,
    progress: &mut dyn FnMut(usize, usize) -> Go,
) -> Result<Found, String> {
    let failed = |e: String| format!("{}: {e}", path.display());
    if splice_raw::vendor::detect(path).is_some() {
        return Err("Camera RAW cannot be tracked.".into());
    }
    let file = print(path).map_err(|e| failed(e.to_string()))?;
    // (Half the machine's threads: something may be playing.)
    let options = VideoOptions { threads: Some(VideoOptions::threads_for(2)), ..Default::default() };
    let mut decoder = VideoDecoder::open(path, &options).map_err(|e| failed(e.to_string()))?;
    let index = decoder.index().clone();
    if index.is_empty() {
        return Err(failed("it has no pictures".into()));
    }
    let start = decoder.info().start_offset.to_time_nearest().unwrap_or(Time::ZERO);
    let number = |(t, before): (Time, bool)| {
        let pick = if before { Pick::Before } else { Pick::AtOrBefore };
        plan::frame_shown(&index, start, t, pick).min(index.len() - 1)
    };
    let here = number(job.here);
    let first = job.back.map_or(here, number).min(here);
    let last = job.on.map_or(here, number).max(here);

    let frame = decoder.seek_frame(here as u64).map_err(|e| failed(e.to_string()))?;
    let (w, h) = (frame.width, frame.height);
    let by = Luma::factor(w);
    let one = Luma::of(&frame, by)?;
    let par = frame.sample_aspect_ratio.map_or(1.0, |r| r.to_f64()).clamp(0.01, 100.0);
    drop(frame);
    let aspect = f64::from(w) * par / f64::from(h);
    let part = [one.w as f64 * f64::from(by) / f64::from(w), one.h as f64 * f64::from(by) / f64::from(h)];
    let mut reader = Reader { decoder, index, start, by, next: here + 1 };

    // Where the mask is drawn at this frame, and what of the file that is.
    let held = job.stabilised.as_ref().and_then(|s| held_at(s, store?, path, here, w, h)).unwrap_or(Pose::IDENTITY);
    let old = job.old.as_ref().filter(|t| t.file == file);
    let (time, before) = job.here;
    let was = old.map(|t| t.place(time, before).pose(aspect));
    let shown = old.map_or(Pose::IDENTITY, |t| {
        let pick = if before { Pick::Before } else { Pick::AtOrBefore };
        TrackPlan::of(Target::Mask(0), None, t, time, pick).drawn(Some(&held), aspect)
    });
    let middle = [job.mask.x, job.mask.y];
    let near = |a: &[f64; 2]| (a[0] - middle[0]).hypot(a[1] - middle[1]) <= SAME;
    let mine = splice_model::track::time_of(reader.time(here));
    let anchor = old.and_then(|t| t.anchor_at(mine)).filter(near).unwrap_or(middle);
    let from = held.map(shown.map(anchor, aspect), aspect);
    let (size, turn) = was.map_or((held.scale, held.rotation), |p| (p.scale, p.rotation));

    let pixels = [one.w as f64 / part[0], one.h as f64 / part[1]];
    let sample = |time: i64, s: &Similar, turned: f64| {
        // (The tracker's places are in square pixels, their middles at whole numbers.)
        let p = [(from[0] * pixels[0] - 0.5) * par, from[1] * pixels[1] - 0.5];
        let q = s.map(p);
        let at = [(q[0] / par + 0.5) / pixels[0], (q[1] + 0.5) / pixels[1]];
        Sample { time, at, scale: size * s.scale(), rotation: turn + turned }
    };
    let region = || Box::new(Under::new(&job.mask, shown, held, aspect, part));
    let mut samples = vec![sample(reader.time(here), &Similar::NONE, 0.0)];
    let of = last - first;
    let mut done = 0;
    let mut go = |samples: usize| progress(samples, of);
    let none = |why: Lost| match why {
        Lost::Plain => "There is nothing to hold on to under this mask: it needs corners or texture, such as an eye, \
            a logo or a pattern. Put it on something with more detail, or make it larger."
            .to_string(),
        _ => format!("It cannot be followed from this frame: {}.", why.says()),
    };
    let begin = Tracker::new(&one, par, region()).map_err(none)?;

    // Follows one more frame: its sample, or why not.
    let step = |t: &mut Tracker, a: &Luma, b: &Luma, time: i64, turned: &mut f64| {
        t.step(a, b)?;
        let now = t.now();
        // (Any number of turns, not only the last half one.)
        let more = now.angle() - *turned;
        *turned += more - std::f64::consts::TAU * (more / std::f64::consts::TAU).round();
        Ok::<_, Lost>(sample(time, &now, *turned))
    };

    let (mut lost_on, mut lost_back) = (None, None);
    let mut stopped = false;
    let one = Arc::new(one);
    if last > here {
        // (The next frames are read while this one is followed.)
        let (send, next) = std::sync::mpsc::sync_channel(3);
        let (mut t, mut a, mut turned) = (begin, one.clone(), 0.0);
        let reader = &mut reader;
        std::thread::scope(|s| {
            s.spawn(move || {
                for n in here + 1..=last {
                    let read = reader.read(n).map(|l| (reader.time(n), l));
                    if send.send(read).is_err() {
                        break;
                    }
                }
            });
            let next = next;
            while last - here > done {
                match go(done) {
                    Go::On => {}
                    Go::Stop => {
                        stopped = true;
                        break;
                    }
                    Go::Cancel => return Err(CANCELLED.to_string()),
                }
                let Ok(read) = next.recv() else { break };
                let (time, b) = read.map_err(failed)?;
                match step(&mut t, &a, &b, time, &mut turned) {
                    Ok(s) => samples.push(s),
                    Err(why) => {
                        lost_on = Some(why);
                        break;
                    }
                }
                a = Arc::new(b);
                done += 1;
            }
            Ok(())
        })?;
    }
    if first < here && !stopped {
        let mut t = Tracker::new(&one, par, region()).map_err(none)?;
        let (mut a, mut turned, mut behind) = (one.clone(), 0.0, Vec::new());
        done = last - here;
        let most = (HELD / one.bytes()).max(8);
        let mut end = here;
        'back: while end > first {
            // The frames before `end`: from a keyframe on, and no more than may be held. (A group
            // that is longer is decoded again for its earlier frames.)
            let low = end.saturating_sub(most).max(first);
            let next = reader.index.keyframe_before(reader.index.pts[low]).map_or(0, |k| k + 1);
            let next = reader.index.keyframes.get(next).and_then(|k| reader.index.number_of(k.pts));
            let from = if low == first { low } else { next.filter(|n| *n > low && *n < end).unwrap_or(low) };
            let mut held: Vec<Luma> = Vec::with_capacity(end - from);
            for n in from..end {
                match go(done) {
                    Go::On => held.push(reader.read(n).map_err(failed)?),
                    Go::Stop => break 'back,
                    Go::Cancel => return Err(CANCELLED.into()),
                }
            }
            for (i, b) in held.into_iter().enumerate().rev() {
                match go(done) {
                    Go::On => {}
                    Go::Stop => break 'back,
                    Go::Cancel => return Err(CANCELLED.into()),
                }
                let b = Arc::new(b);
                match step(&mut t, &a, &b, reader.time(from + i), &mut turned) {
                    Ok(s) => behind.push(s),
                    Err(why) => {
                        lost_back = Some(why);
                        break 'back;
                    }
                }
                a = b;
                done += 1;
            }
            end = from;
        }
        behind.reverse();
        behind.append(&mut samples);
        samples = behind;
    }
    if of == 0 && !job.step {
        return Err("The clip shows only one frame of its file here: there is no movement to follow.".into());
    }
    if samples.len() < 2 && of > 0 {
        return Err(match lost_on.or(lost_back) {
            Some(why) => none(why),
            None => CANCELLED.into(),
        });
    }
    let range = (model::time_of(samples[0].time), model::time_of(samples[samples.len() - 1].time));
    let frames = samples.len();
    let path = Samples::new(&samples).map_err(|e| format!("This track cannot be kept: {e}."))?;
    let track = Track::joined(job.old.as_ref(), &file, Run { anchor, path }, aspect)?;
    Ok(Found { track, range, frames, back: lost_back, on: lost_on })
}

/// What a tracking says when it was cancelled, or stopped before it had followed a frame.
pub const CANCELLED: &str = "Tracking was stopped.";

/// How frame `n` of `path` is stabilised (`None`: it is drawn as it is).
fn held_at(
    s: &crate::effects::StabilizePlan,
    store: &crate::stabilize::Store,
    path: &Path,
    n: usize,
    w: u32,
    h: u32,
) -> Option<Pose> {
    let motion = store.load(&s.analysis).ok()??;
    if motion.file != crate::stabilize::FileIdentity::of(path).ok()? {
        return None;
    }
    let i = (n as u64).checked_sub(motion.first)? as usize;
    crate::stabilize::transforms(&motion, &s.settings, w, h).get(i).map(|t| pose_of(t, w, h))
}

/// A tracking in the background.
pub struct Tracking {
    /// Frames done and to do.
    done: AtomicUsize,
    of: AtomicUsize,
    /// 0: go on; 1: stop; 2: cancel.
    word: AtomicU8,
    result: Mutex<Option<Result<Found, String>>>,
}

impl Tracking {
    pub fn start(job: Job, path: PathBuf, store: Option<crate::stabilize::Store>) -> Result<Arc<Tracking>, String> {
        let t = Arc::new(Tracking {
            done: AtomicUsize::new(0),
            of: AtomicUsize::new(1),
            word: AtomicU8::new(0),
            result: Mutex::new(None),
        });
        let own = t.clone();
        let work = move || {
            step_back();
            let mut progress = |done: usize, of: usize| {
                own.done.store(done, Ordering::Relaxed);
                own.of.store(of.max(1), Ordering::Relaxed);
                match own.word.load(Ordering::Relaxed) {
                    0 => Go::On,
                    1 => Go::Stop,
                    _ => Go::Cancel,
                }
            };
            // (A panic still ends it: the panel would otherwise wait for ever.)
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                run(&job, &path, store.as_ref(), &mut progress)
            }))
            .unwrap_or_else(|_| Err("Tracking failed unexpectedly.".into()));
            if result.is_ok() {
                own.done.store(own.of.load(Ordering::Relaxed), Ordering::Relaxed);
            }
            *own.result.lock().unwrap_or_else(|e| e.into_inner()) = Some(result);
        };
        let spawned = std::thread::Builder::new().name("splice-track".into()).spawn(work);
        spawned.map(|_| t).map_err(|e| format!("Tracking could not start: {e}"))
    }

    /// The share that is done, 0 to 1.
    pub fn progress(&self) -> f32 {
        self.done.load(Ordering::Relaxed) as f32 / self.of.load(Ordering::Relaxed) as f32
    }

    /// Stops it where it is; what was followed is its result.
    pub fn stop(&self) {
        let _ = self.word.compare_exchange(0, 1, Ordering::Relaxed, Ordering::Relaxed);
    }

    /// Stops it; nothing is kept.
    pub fn cancel(&self) {
        self.word.store(2, Ordering::Relaxed);
    }

    /// Its result, once it has ended.
    pub fn take(&self) -> Option<Result<Found, String>> {
        self.result.lock().unwrap_or_else(|e| e.into_inner()).take()
    }
}

/// Lets everything else have the processor first (this thread, and those it starts).
fn step_back() {
    #[cfg(target_os = "linux")]
    // SAFETY: it takes three numbers; `0` is the calling thread. (It cannot fail but by leaving
    // the thread as it is.)
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS, 0, 10);
    }
}
