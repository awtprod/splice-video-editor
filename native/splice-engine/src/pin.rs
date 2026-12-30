//! Corners pinned ([`splice_model::pin`]) without a renderer: where a clip's picture lies on the frame
//! at any moment, so that a corner can be put to a place that is seen there; and corners that go
//! along with something flat in the clip below ([`prepare`], [`run`], [`keys`]): a screen, a sign, a
//! wall. What is flat is followed by [`crate::camera_plane`] in the file's own pictures; the result is
//! keyframes, so nothing else has to know.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use splice_media::{VideoDecoder, VideoOptions};
use splice_model::pin::{self as model, FIELDS, MOST, onto};
use splice_model::schema::{Clip, ClipKind, Keyframe};
use splice_model::{ClipId, MediaId, Project, Time};
use splice_render::{Affine, Through};

use crate::camera::{Solving, shown_at};
use crate::camera_plane::{Lost, Plane};
use crate::camera_points::Follower;
use crate::follow::{Files, Seen, key, of_clip, on_frame, own_place, straightened};
use crate::geometry::title_affine;
use crate::plan::{self, TransformValues};
use crate::scene::{Maps, Under};
use crate::track::Shown;
use crate::tracker::Luma;

type Quad = [[f64; 2]; 4];

/// What it says when it was stopped.
pub const CANCELLED: &str = "Following the surface was stopped.";
/// Frames of a file it is followed through at most.
const FRAMES: usize = model::MAX_KEYS;
/// The pictures kept at once to go backwards, bytes and frames.
const KEPT: usize = 200 << 20;
const AT_ONCE: usize = 48;
/// How small a surface may be, pixels each way.
const SMALL: f64 = 24.0;
/// Frames that are not kept before some where it was not found: most of it was hidden there already.
/// (As many as were not found after them, at most.)
const SHAKY: usize = 4;
/// How far a corner may be from the straight line between two keyframes to need none, percent.
const STRAIGHT: f64 = 0.005;

/// How a clip's picture lies on the frame before its corners are pinned.
#[derive(Clone, Copy, Debug)]
pub struct Lies {
    /// Fractions of the picture as it is seen (a title's is the frame) to the frame's pixels.
    flat: Affine,
    back: Affine,
    /// The scene it stands in.
    scene: Option<Through>,
    size: [f64; 2],
}

impl Lies {
    /// Where a place of the picture is on the frame, fractions of both (`None`: behind the camera).
    pub fn frame(&self, [u, v]: [f64; 2]) -> Option<[f64; 2]> {
        let (x, y) = self.flat.apply(u, v);
        let (x, y) = self.scene.map_or(Some((x, y)), |t| t.apply(x, y))?;
        Some([x / self.size[0], y / self.size[1]])
    }

    /// Which place of the picture is seen at one of the frame (`None`: its plane is not seen there).
    pub fn picture(&self, [x, y]: [f64; 2]) -> Option<[f64; 2]> {
        let (x, y) = (x * self.size[0], y * self.size[1]);
        let (x, y) = self.scene.map_or(Some((x, y)), |t| t.undone(x, y))?;
        let (u, v) = self.back.apply(x, y);
        Some([u, v])
    }
}

/// Fractions of a clip's picture as it is seen (a title's is the frame) to the frame's pixels, when its
/// place is `t`. `moves`: it goes along with something.
pub(crate) fn flat(
    p: &Project,
    c: &Clip,
    t: &TransformValues,
    moves: bool,
    files: &mut Files<'_>,
) -> Result<Affine, String> {
    let (w, h) = (p.width, p.height);
    if c.kind == ClipKind::Title {
        return Ok(Affine::scale(f64::from(w), f64::from(h)).then(title_affine(w, h, t)));
    }
    let item = c.media_id.as_deref().and_then(|m| p.media_by_id(m)).ok_or("This clip shows no picture.")?;
    let (size, par) = files.shape(p, item)?;
    let seen = Seen { size, par, held: None };
    let on = on_frame(t, [false; 2], &seen, (w, h), moves);
    Ok(Affine::scale(f64::from(size.0), f64::from(size.1)).then(on))
}

/// How clip `id` lies at `time` of the timeline, or why that cannot be said.
pub fn lies(p: &Project, id: &str, time: Time, files: &mut Files<'_>) -> Result<Lies, String> {
    let c = p.clip(id).ok_or("That clip is gone.")?;
    let rate = p.frame_rate;
    let frame = rate.frame_round(time);
    let time = rate.frames(frame);
    let (w, h) = (p.width, p.height);
    let own = own_place(p, c, (time - c.start).as_secs_f64());
    let follow = of_clip(p, c, frame);
    let t = files.taken(p, &own, follow.as_deref())?;
    let flat = flat(p, c, &t, follow.is_some(), files)?;
    let mut scene = None;
    if let Some(s) = crate::scene::plan(p, c, time).0 {
        let at = files.taken(p, &s.under.transform, s.under.follow.as_deref())?;
        let seen = s.is_of(files.seen(p, &s.under.footage(&s.file), crate::camera::OTHER_FILE)?)?;
        scene = s.seen(&seen, &at, (w, h)).through((w, h), &Affine::IDENTITY);
    }
    let back = flat.inverse().ok_or("This clip is too small here to have corners.")?;
    Ok(Lies { flat, back, scene, size: [w, h].map(|v| f64::from(v.max(1))) })
}

// ---------------------------------------------------------------- along with what is flat below

/// A clip's corners to go along with something flat in another clip.
#[derive(Clone, Debug)]
pub struct Job {
    clip: ClipId,
    under: Arc<Clip>,
    media: MediaId,
    shown: Shown,
    /// The timeline frames that both are there for, the end not included, and the one to begin with.
    frames: (i64, i64),
    at: i64,
    /// Where the corners are in the picture of the clip below then, fractions as the file has it.
    quad: Quad,
}

/// Where the corners went.
#[derive(Clone, Debug)]
pub struct Found {
    /// By the frame of the file: where they are in its picture, fractions.
    corners: HashMap<usize, Quad>,
    /// How far off the points on it are, pixels of the file's picture.
    pub error: f64,
    /// The surface is plain: what is round it was followed.
    pub by_its_frame: bool,
}

/// The keyframes that make corners go along with something.
#[derive(Clone, Debug, PartialEq)]
pub struct Keys {
    pub keys: Vec<(String, Vec<Keyframe>)>,
    /// The timeline frames that they are for (the last one included), and those that there were.
    pub frames: (i64, i64),
    pub all: (i64, i64),
    /// Those between the first and the last that they are not for (the ends not included): it was not
    /// found there, and the corners go evenly over them.
    pub gaps: Vec<(i64, i64)>,
    /// The clip's own, all of them.
    pub clip: (i64, i64),
}

impl Job {
    /// The timeline frame the corners were put on the surface at.
    pub fn at(&self) -> i64 {
        self.at
    }

    /// The footage at a timeline frame.
    fn maps(&self, p: &Project, frame: i64, files: &mut Files<'_>) -> Result<Maps, String> {
        crate::scene::maps(p, &Under::of(p, &self.under, &self.shown, &self.media, frame), files)
    }
}

/// What it takes for the pinned corners of clip `id` to go along with what they are on at `time`, in
/// the picture of clip `under`; or why they cannot.
pub fn prepare(p: &Project, id: &str, under: &str, time: Time, files: &mut Files<'_>) -> Result<Job, String> {
    let c = p.clip(id).ok_or("That clip is gone.")?;
    if id == under {
        return Err("The corners go along with something in another clip: the one below.".into());
    }
    let below = p.clip(under).ok_or("The clip below is gone.")?;
    let rate = p.frame_rate;
    let bent = |c: &Clip| c.placed.is_some() || plan::pin_at(c, (time - c.start).as_secs_f64()).is_some();
    if bent(below) {
        return Err("The clip below stands in a scene or has its own corners pinned: follow something in a clip that \
                    lies flat."
            .into());
    }
    let (shown, media) = Shown::of(p, under)?;
    let own = (rate.frame_ceil(c.start), rate.frame_ceil(c.end()));
    let frames = (own.0.max(shown.frames.0), own.1.min(shown.frames.1));
    let at = rate.frame_round(time);
    if at < frames.0 || at >= frames.1 {
        return Err("Put the playhead where both clips are to be seen, and the corners are on the surface.".into());
    }
    let local = (rate.frames(at) - c.start).as_secs_f64();
    let pinned = plan::pin_at(c, local).ok_or("Put the four corners on the surface first.")?;
    let on = lies(p, id, rate.frames(at), files)?;
    let mut job = Job {
        clip: c.id.clone(),
        media: media.id.clone(),
        under: shown.clip().clone(),
        shown,
        frames,
        at,
        quad: pinned,
    };
    let (_, back) = job.maps(p, at, files)?;
    for q in &mut job.quad {
        *q = back(on.frame(*q).ok_or("One of the corners is behind the camera of the scene it stands in.")?);
    }
    onto(&job.quad).ok_or("The corners cross each other or lie in a line.")?;
    Ok(job)
}

/// What was found going one way.
#[derive(Default)]
struct Way {
    found: Vec<usize>,
    /// Frames not found since.
    missed: usize,
    /// Those that are not kept.
    shaky: Vec<usize>,
}
impl Way {
    /// It is found again, or that was all.
    fn gap(&mut self) {
        self.shaky.extend(self.found.iter().rev().take(SHAKY.min(self.missed)));
        self.missed = 0;
    }
}

/// Follows the surface in `path`: the file itself, never a proxy of it. `progress` gets the share that
/// is done and says whether to go on. An error is a sentence for the user.
pub fn run(job: &Job, path: &Path, progress: &(dyn Fn(f32) -> bool + Sync)) -> Result<Found, String> {
    let failed = |e: String| format!("{}: {e}", path.display());
    if splice_raw::vendor::detect(path).is_some() {
        return Err("A surface cannot be followed in camera RAW.".into());
    }
    let options = VideoOptions { threads: Some(VideoOptions::threads_for(2)), ..Default::default() };
    let mut decoder = VideoDecoder::open(path, &options).map_err(|e| failed(e.to_string()))?;
    let index = decoder.index().clone();
    if index.is_empty() {
        return Err(failed("it has no pictures".into()));
    }
    let start = decoder.info().start_offset.to_time_nearest().unwrap_or(Time::ZERO);
    let of = |frame: i64| {
        let (t, before) = job.shown.source(frame);
        shown_at(&index, start, t, before)
    };
    let (a, b, first) = (of(job.frames.0), of(job.frames.1 - 1), of(job.at));
    let (low, high) = (a.min(b).min(first), a.max(b).max(first));
    let count = high - low + 1;
    if count > FRAMES {
        return Err(format!("These are {count} frames, and {FRAMES} at most can be followed: cut the clip."));
    }
    let mut last = None;
    let mut size = (0, 0);
    let mut read = |n: usize| -> Result<(Luma, f64, (f64, f64)), String> {
        let next = if last.is_some_and(|l| l + 1 == n) { decoder.next_frame().ok().flatten() } else { None };
        let frame = match next.filter(|f| f.frame_number == n as u64) {
            Some(f) => f,
            None => decoder.seek_frame(n as u64).map_err(|e| failed(e.to_string()))?,
        };
        last = Some(n);
        if size == (0, 0) {
            size = (frame.width, frame.height);
        } else if size != (frame.width, frame.height) {
            return Err("The picture changes size part-way: cut the clip there.".into());
        }
        let (w, h) = (f64::from(size.0), f64::from(size.1));
        let q = job.quad.map(|[u, v]| [u * w, v * h]);
        let area = (0..4).map(|i| q[i][0] * q[(i + 1) % 4][1] - q[(i + 1) % 4][0] * q[i][1]).sum::<f64>().abs() / 2.0;
        let by = Follower::factor(size.0).min(Luma::factor(size.0, area));
        let par = frame.sample_aspect_ratio.map_or(1.0, |r| r.to_f64()).clamp(0.01, 100.0);
        Ok((Luma::of(&frame, by)?, par, (area, w)))
    };
    let (luma, par, (area, wide)) = read(first)?;
    if area < SMALL * SMALL {
        return Err("That surface is too small in the picture to be followed.".into());
    }
    let (w, h) = (luma.w as f64, luma.h as f64);
    let quad = job.quad.map(|[u, v]| [u * w - 0.5, v * h - 0.5]);
    let begin = || {
        Plane::new(&luma, quad, par).map_err(|_| {
            "There is too little to hold on to at these corners: the surface is plain and so is what is round it. Go \
             to a frame that shows more of it, or set the corners by hand at a few frames."
                .to_string()
        })
    };
    let mut plane = begin()?;
    let by_its_frame = plane.by_its_frame();
    let mut corners = HashMap::from([(first, job.quad)]);
    let (mut error, mut sure) = (0.0, 0.0);
    let mut take = |plane: &mut Plane, n: usize, luma: &Luma, way: &mut Way| -> bool {
        match plane.step(luma) {
            Ok(None) => {
                way.missed += 1;
                true
            }
            Ok(Some(q)) => {
                corners.insert(n, q.map(|[x, y]| [(x + 0.5) / w, (y + 0.5) / h]));
                (error, sure) = (error + plane.error * plane.error, sure + 1.0);
                way.gap();
                way.found.push(n);
                true
            }
            Err(Lost::Few | Lost::Plain) => {
                way.missed = SHAKY;
                false
            }
        }
    };
    let mut done = 0;
    let mut goes = |more: usize| {
        done += more;
        if progress(done as f32 / count as f32) { Ok(()) } else { Err(CANCELLED.to_string()) }
    };
    let mut way = Way::default();
    for n in first + 1..=high {
        goes(1)?;
        if !take(&mut plane, n, &read(n)?.0, &mut way) {
            break;
        }
    }
    way.gap();
    let mut hidden = std::mem::take(&mut way.shaky);
    if low < first {
        plane = begin()?;
        way = Way::default();
        let kept = (KEPT / luma.bytes().max(1)).clamp(4, AT_ONCE);
        let mut end = first;
        'back: while end > low {
            let from = end.saturating_sub(kept).max(low);
            let mut some = Vec::with_capacity(end - from);
            for n in from..end {
                goes(1)?;
                some.push((n, read(n)?.0));
            }
            for (n, luma) in some.iter().rev() {
                if !take(&mut plane, *n, luma, &mut way) {
                    break 'back;
                }
            }
            end = from;
        }
        way.gap();
        hidden.extend(way.shaky);
    }
    corners.retain(|n, _| !hidden.contains(n));
    let error = if sure > 0.0 { f64::sqrt(error / sure) * wide / w } else { 0.0 };
    Ok(Found { corners, error, by_its_frame })
}

/// The same in the background.
pub fn start(job: Job, path: PathBuf) -> Result<Arc<Solving<Found>>, String> {
    Solving::begin("Following the surface", move |progress| run(&job, &path, progress))
}

/// The keyframes that say what was found, as the clips lie on the frame now.
pub fn keys(p: &Project, job: &Job, found: &Found, files: &mut Files<'_>) -> Result<Keys, String> {
    let c = p.clip(&job.clip).ok_or("That clip is gone.")?;
    let rate = p.frame_rate;
    let (index, start) = files.pictures(p, &job.media)?;
    let mut rows: Vec<(i64, [f64; 8])> = Vec::new();
    for frame in job.frames.0..job.frames.1 {
        let (t, before) = job.shown.source(frame);
        let n = shown_at(&index, start, t, before);
        let Some(q) = found.corners.get(&n) else { continue };
        let (on, _) = job.maps(p, frame, files)?;
        let own = lies(p, &job.clip, rate.frames(frame), files)?;
        let q = q.map(|q| own.picture(on(q)));
        let [Some(a), Some(b), Some(c), Some(d)] = q else { continue };
        let values: [f64; 8] = std::array::from_fn(|i| {
            let (corner, a) = ([a, b, c, d][i / 2], i % 2);
            (corner[a] - model::CORNERS[i / 2][a]) * 100.0
        });
        if values.iter().all(|v| v.abs() <= MOST) {
            rows.push((frame, values));
        }
    }
    let (Some(first), Some(last)) = (rows.first(), rows.last()) else {
        return Err("The corners cannot go there: the clip would have to be stretched too far.".into());
    };
    let frames = (first.0, last.0);
    let gaps = rows.windows(2).map(|w| (w[0].0 + 1, w[1].0)).filter(|g| g.0 < g.1).collect();
    let keys = FIELDS
        .iter()
        .enumerate()
        .map(|(i, f)| (model::key(f), listed(&rows, i, &|f| rate.frames(f) - c.start)))
        .collect();
    Ok(Keys { keys, frames, gaps, all: job.frames, clip: (rate.frame_ceil(c.start), rate.frame_ceil(c.end())) })
}

/// Value `i` of these frames as keyframes, without those on a line between others. (A gap has one on either
/// side: what is put into it moves nothing outside of it.)
fn listed(rows: &[(i64, [f64; 8])], i: usize, at: &dyn Fn(i64) -> Time) -> Vec<Keyframe> {
    let part = |rows: &[(i64, [f64; 8])]| {
        let all: Vec<(Time, f64)> = rows.iter().map(|(f, v)| (at(*f), v[i])).collect();
        let mut few = straightened(&all, STRAIGHT);
        // (Where they do not move, the last one says until when that is known.)
        few.extend(all.last().filter(|_| few.len() == 1 && all.len() > 1));
        few
    };
    rows.chunk_by(|a, b| a.0 + 1 == b.0).flat_map(part).map(|(t, v)| key(t, v)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_gap_has_a_keyframe_on_either_side() {
        // On one line all along, but for ten frames in which it was not found.
        let rows: Vec<_> = (0..48).filter(|f| !(20..30).contains(f)).map(|f| (f, [f as f64; 8])).collect();
        let times = |rows: &[(i64, [f64; 8])]| -> Vec<Time> {
            listed(rows, 3, &Time::from_secs).into_iter().map(|k| k.time).collect()
        };
        assert_eq!(times(&rows), [0, 19, 30, 47].map(Time::from_secs));
        let still: Vec<_> = rows.iter().map(|r| (r.0, [5.0; 8])).collect();
        assert_eq!(times(&still), [0, 19, 30, 47].map(Time::from_secs));
        assert_eq!(times(&still[..1]), [Time::ZERO]);
    }

    #[test]
    fn frames_before_every_gap_are_not_kept() {
        let mut way = Way::default();
        // Ten found, two not, ten found, seven not, ten found, one not.
        for (n, found) in [(10, true), (2, false), (10, true), (7, false), (10, true), (1, false)] {
            for _ in 0..n {
                match found {
                    true => {
                        way.gap();
                        way.found.push(way.found.len());
                    }
                    false => way.missed += 1,
                }
            }
        }
        way.gap();
        way.shaky.sort();
        assert_eq!(way.shaky, [8, 9, 16, 17, 18, 19, 29]);
    }
}
