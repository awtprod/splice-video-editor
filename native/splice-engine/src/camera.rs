//! 3D camera tracking: how the camera of a clip moved ([`prepare`], [`Solving`]). What is kept of it
//! is [`splice_model::camera`]'s; following points is [`crate::camera_points`]'s, and making a camera
//! of them [`crate::camera_solve`]'s.
//!
//! **Which pictures.** The file's own, as decoded: before the input colour, the grade, the
//! stabilisation, the lens correction and the clip's transform, so none of those changes a camera.
//!
//! **Which frames.** Those of the file from the first to the last that the clip shows, every one: a
//! clip played faster shows only some of them, but the camera went through them all.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use splice_media::{FrameIndex, VideoDecoder, VideoOptions};
use splice_model::camera::{Camera, Lens, MAX_FRAMES, MAX_POINTS, Path as Way, Point, Points, Shot, USUAL};
use splice_model::schema::Clip;
use splice_model::space::{length, sub, times};
use splice_model::track::micros;
use splice_model::{Project, Time};

use crate::camera_points::Follower;
use crate::camera_solve::{self as solver, Refused, Solved, Wanted};
use crate::maps::{self, Maps, State};
use crate::plan::{self, Pick};
use crate::track::{Shown, print, step_back};
use crate::tracker::Luma;

/// What a tracking of a camera says when it was cancelled.
pub const CANCELLED: &str = "Camera tracking was stopped.";
/// Why what is placed in a scene is not drawn: [`splice_model::upright`].
pub const LAY: &str = "this clip's camera was tracked while the film lay on its side: track the camera again";
/// Why what is placed in a scene is not drawn.
pub const OTHER_FILE: &str = "this clip's camera was tracked in another file: track the camera again";
/// A 35 mm picture's width, millimetres: what focal lengths are said for.
pub const FILM: f64 = 36.0;
/// The share of the work that is following points.
const FOLLOWING: f32 = 0.7;
/// What a mask may cover to leave a point out.
const COVERED: f64 = 0.02;

/// What the user knows of a shot.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Movement {
    /// Nothing: the pictures say.
    #[default]
    Any,
    /// It goes somewhere.
    Moves,
    /// It only turns.
    Turns,
}

/// How a camera is to be tracked.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct Options {
    pub movement: Movement,
    /// Its focal length, millimetres for a picture 36 mm wide (`None`: the file's, else found).
    pub focal: Option<f64>,
    /// Points inside the clip's masks are left out.
    pub outside_masks: bool,
}

/// Something to track.
#[derive(Clone)]
pub struct Job {
    shown: Shown,
    clip: Arc<Clip>,
    step: f64,
    /// What the first and the last timeline frame show: a time of the file, and whether it is the frame
    /// before it.
    ends: [(Time, bool); 2],
    options: Options,
    /// Where masks that are made from the picture ([`crate::maps`]) are read.
    maps: Option<Arc<Maps>>,
}

impl Job {
    pub fn with_maps(self, maps: Arc<Maps>) -> Job {
        Job { maps: Some(maps), ..self }
    }
}

/// What a clip needs to have its camera tracked, or why it cannot be. `within`: only these timeline
/// frames, the end not included.
pub fn prepare(project: &Project, clip: &str, options: Options, within: Option<(i64, i64)>) -> Result<Job, String> {
    let (shown, _) = Shown::of(project, clip)?;
    if let Some(f) = options.focal
        && !(8.0..=2000.0).contains(&f)
    {
        return Err("A focal length is 8 to 2000 millimetres, as on a 36 mm wide picture.".into());
    }
    let mut clip = shown.clip().clone();
    if options.outside_masks && clip.effects.iter().filter_map(|e| e.masks.as_ref()).flatten().next().is_none() {
        return Err(
            "This clip has no mask: draw one round what moves first. Switched off it counts too, and does not \
             cut the picture."
                .into(),
        );
    }
    let (first, stop) = shown.frames;
    let (first, stop) = within.map_or((first, stop), |(a, b)| (first.max(a), stop.min(b)));
    if stop - first < 2 {
        return Err("There are fewer than two frames of the clip there.".into());
    }
    let ends = [shown.source(first), shown.source(stop - 1)];
    // (Those that are switched off count too: one that is only for this need not cut the picture.)
    if let Some(e) = Arc::make_mut(&mut clip).effects.as_mut().filter(|_| options.outside_masks) {
        e.bypass = None;
        e.masks.iter_mut().flatten().for_each(|m| m.enabled = None);
    }
    Ok(Job { shown, clip, step: project.frame_rate.frame().as_secs_f64(), ends, options, maps: None })
}

/// How much farther than what a mask made from the picture takes nothing is followed, of the picture's
/// height: a point is as wide, and half on what moves goes along with it. (One drawn by hand goes round.)
const ROUND: f32 = 0.015;

/// The masks of a clip at a frame of its file (number `n`, shown at `time`), to leave points out by.
fn masks_at(job: &Job, n: usize, time: Time, aspect: f64) -> Result<Vec<splice_render::Mask>, String> {
    let c = &job.clip;
    let local = (job.shown.rate().frames(job.shown.frame_at(time)) - c.start).as_secs_f64();
    let list = c.effects.iter().filter_map(|e| e.masks.as_ref()).flatten().enumerate();
    let mut drawn: Vec<_> = list
        .map(|(n, m)| {
            let mut drawn = crate::effects::render_mask(&crate::effects::mask_at(c, n, m, local, job.step));
            if let Some(t) = &m.track {
                let pose = t.place(time, false).pose(aspect).only(t.scale == Some(true), t.rotation == Some(true));
                crate::track::move_mask(&mut drawn, &pose, aspect);
            }
            splice_render::Mask { opacity: 1.0, ..drawn }
        })
        .collect();
    for mut plan in maps::plans(c, local, job.step) {
        let Some(mask) = plan.nth.and_then(|i| drawn.get_mut(i)) else { continue };
        let map = job.maps.as_ref().zip(plan.id.as_deref()).and_then(|(maps, id)| maps.frame(id, n as u64));
        let map = map.ok_or_else(|| lacks(State::Lacking(1), plan.of().kind()))?;
        plan.take.expansion += if mask.invert { -ROUND } else { ROUND };
        mask.shape = splice_render::MaskShape::Map(Some(Arc::new(maps::coverage(&map, &plan.take, aspect))));
    }
    Ok(drawn)
}

fn lacks(state: State, kind: maps::Kind) -> String {
    let why = state.says(kind).unwrap_or_default();
    format!("What is in the clip's masks cannot be left out: {why}.")
}

/// Whether the masks that are made from the picture can say for frames `within` of `path` what is in
/// them, before anything is worked out.
fn maps_ready(job: &Job, path: &Path, within: std::ops::RangeInclusive<usize>) -> Result<(), String> {
    let plans = maps::plans(&job.clip, 0.0, job.step);
    let mut file = None;
    for plan in plans.iter().filter(|p| p.nth.is_some()) {
        let kind = plan.of().kind();
        let (Some(maps), Some(id)) = (&job.maps, plan.id.as_deref()) else { return Err(lacks(State::Missing, kind)) };
        if file.is_none() {
            file = Some(maps::Content::of(path).map_err(|e| format!("{}: {e}", path.display()))?);
        }
        maps::whose(maps, Some(id), plan.of(), file.as_ref()).map_err(|why| lacks(why, kind))?;
        let there = maps.frames(id, *within.start() as u64..=*within.end() as u64).len();
        let lacking = within.clone().count().saturating_sub(there);
        if lacking > 0 {
            return Err(lacks(State::Lacking(lacking), kind));
        }
    }
    Ok(())
}

/// The number of the frame that is shown at `t` of its file, or `before` it ([`Shown::source`]).
pub(crate) fn shown_at(index: &FrameIndex, start: Time, t: Time, before: bool) -> usize {
    let pick = if before { Pick::Before } else { Pick::AtOrBefore };
    plan::frame_shown(index, start, t, pick).min(index.len() - 1)
}

/// Tracks `job` in `path`: the file itself, never a proxy of it. `progress` gets the share that is
/// done and says whether to go on. An error is a sentence for the user.
pub fn run(job: &Job, path: &Path, progress: &(dyn Fn(f32) -> bool + Sync)) -> Result<Camera, String> {
    let failed = |e: String| format!("{}: {e}", path.display());
    if splice_raw::vendor::detect(path).is_some() {
        return Err("Camera RAW cannot be tracked.".into());
    }
    let file = print(path).map_err(|e| failed(e.to_string()))?;
    let options = VideoOptions { threads: Some(VideoOptions::threads_for(2)), ..Default::default() };
    let mut decoder = VideoDecoder::open(path, &options).map_err(|e| failed(e.to_string()))?;
    let index = decoder.index().clone();
    if index.is_empty() {
        return Err(failed("it has no pictures".into()));
    }
    let start = decoder.info().start_offset.to_time_nearest().unwrap_or(Time::ZERO);
    let [a, b] = job.ends.map(|(t, before)| shown_at(&index, start, t, before));
    let (first, last) = (a.min(b), a.max(b));
    let count = last + 1 - first;
    if count < 6 {
        return Err("The clip shows fewer than 6 frames of its file here: too few to see how the camera moved.".into());
    }
    if count > MAX_FRAMES {
        return Err(format!(
            "These are {count} frames, and a camera is tracked over {MAX_FRAMES} at most: mark a range, or cut the clip."
        ));
    }
    if job.options.outside_masks {
        maps_ready(job, path, first..=last)?;
    }
    let tagged = decoder.info().focal_35mm.map(|f| f / FILM);
    let time = |n: usize| {
        let t = index.time_of_model(index.pts[n]);
        start + t.unwrap_or_else(|e| e.nearest.unwrap_or(Time::ZERO))
    };

    let mut size = (0, 0);
    let mut aspect = 1.0;
    let mut follower: Option<Follower> = None;
    let mut read = |n: usize| -> Result<_, String> {
        let next = if n == first { None } else { decoder.next_frame().map_err(|e| e.to_string())? };
        match next.filter(|f| f.frame_number == n as u64) {
            Some(f) => Ok(f),
            None => decoder.seek_frame(n as u64).map_err(|e| e.to_string()),
        }
    };
    let mut used = count;
    for n in first..=last {
        if !progress(FOLLOWING * (n - first) as f32 / count as f32) {
            return Err(CANCELLED.into());
        }
        let frame = match read(n) {
            Ok(f) => f,
            // (A file that ends before its index says so: what there is.)
            Err(_) if n + 1 >= last && n - first >= 6 => {
                used = n - first;
                break;
            }
            Err(e) => return Err(failed(e)),
        };
        let par = frame.sample_aspect_ratio.map_or(1.0, |r| r.to_f64()).clamp(0.01, 100.0);
        if n == first {
            size = (frame.width, frame.height);
            aspect = f64::from(size.0) * par / f64::from(size.1);
        } else if size != (frame.width, frame.height) {
            return Err("The picture changes size part-way: cut the clip there.".into());
        }
        let luma = Luma::of(&frame, Follower::factor(frame.width))?;
        let t = time(n);
        let masks = if job.options.outside_masks { masks_at(job, n, t, aspect)? } else { Vec::new() };
        let free = |p: [f64; 2]| masks.iter().all(|m| m.coverage(p[0], p[1], aspect) < COVERED);
        let f = follower.get_or_insert_with(|| Follower::new(par));
        f.step(&luma, &free);
    }
    let trails = follower.map(Follower::end).unwrap_or_default();

    // (How far the solver is cannot be known: it nears the end.)
    let asked = AtomicU32::new(0);
    let goes = || {
        let n = asked.fetch_add(1, Ordering::Relaxed) as f32;
        progress(FOLLOWING + (1.0 - FOLLOWING) * n / (n + 40.0))
    };
    let wanted = Wanted {
        focal: job.options.focal.map(|f| f / FILM),
        // (Said for the longer side.)
        about: tagged.map(|f| f * (1.0 / aspect).max(1.0)),
        moves: match job.options.movement {
            Movement::Any => None,
            Movement::Moves => Some(true),
            Movement::Turns => Some(false),
        },
    };
    let solved = solver::solve(&trails, used, wanted, &goes).map_err(|why| {
        let at = |f: usize| {
            let t = job.shown.frame_at(time(first + f)) - job.shown.frames.0;
            format!("{:.1} s into the clip", job.shown.rate().frames(t.max(0)).as_secs_f64())
        };
        said(why, &at, f64::from(size.0), job.options.outside_masks)
    })?;
    camera(&solved, &trails, file, size.0, aspect, &|f| micros(time(first + f)))
        .map_err(|e| format!("This camera cannot be kept: {e}."))
}

/// Why there is no camera, and what to do.
fn said(why: Refused, at: &dyn Fn(usize) -> String, width: f64, masked: bool) -> String {
    let hide = if masked { "" } else { ", put a mask over what moves by itself and leave out what is inside it" };
    match why {
        Refused::Still => "The camera does not move in this clip: what you put over it stays where it is without \
            tracking."
            .into(),
        Refused::Lost(f) => format!(
            "The points cannot be followed past {}: the picture changes there at once (a cut, a flash, a blur), or \
             there is nothing to hold on to. Mark a range that ends before it, or one that begins after it.",
            at(f)
        ),
        Refused::Cut(f) => format!(
            "The picture cannot be followed past {}: another shot begins there, or the camera swings too fast. Mark a \
             range that ends before it, or one that begins after it.",
            at(f)
        ),
        Refused::Apart(f) => format!(
            "Too little that stands still can be followed past {}: something may go past close to the lens there. \
             Mark a range that ends before it, or one that begins after it{hide}.",
            at(f)
        ),
        Refused::Long => "The picture changes too soon for a take this long to be tracked at once: mark a shorter \
            range, or cut the clip."
            .into(),
        Refused::Unclear(error, fits) => format!(
            "No movement of a camera explains these pictures: at best {:.0} % of the points fit{}. Mark a range where \
             the camera moves sideways and more of the scene stands still{hide}, or say how the camera moves.",
            100.0 * fits,
            if error.is_finite() && error < 1.0 { format!(", {:.1} pixels off", error * width) } else { String::new() }
        ),
        Refused::Cancelled => CANCELLED.into(),
    }
}

/// A solved camera as it is kept: its first frame's is where the scene begins, and half of the
/// points are nearer than [`USUAL`].
fn camera(
    s: &Solved,
    trails: &[solver::Trail],
    file: String,
    width: u32,
    aspect: f64,
    time: &dyn Fn(usize) -> i64,
) -> Result<Camera, String> {
    let by = s.views[0].turn;
    let from = s.views[0].at;
    let back = splice_model::space::transposed(&by);
    let scale = if s.does.moves {
        let middle = &s.views[s.views.len() / 2];
        let mut far: Vec<f64> = s.points.iter().map(|p| length(sub(p.at, middle.at))).collect();
        far.sort_by(f64::total_cmp);
        USUAL / far.get(far.len() / 2).copied().unwrap_or(1.0).max(1e-12)
    } else {
        USUAL
    };
    let to = |x| times(splice_model::space::apply(&by, sub(x, from)), scale);
    let shots: Vec<Shot> = s
        .views
        .iter()
        .enumerate()
        .map(|(f, v)| Shot {
            time: time(f),
            turn: splice_model::space::product(&v.turn, &back),
            at: to(v.at),
            focal: v.focal(),
        })
        .collect();
    // The points that are seen longest and best, from all over the clip.
    let mut best: Vec<(f64, Point)> = s
        .points
        .iter()
        .filter_map(|p| {
            let t = &trails[p.trail];
            let last = (t.first + t.at.len()).min(s.views.len()).checked_sub(1)?;
            let at = to(p.at);
            let near = at.iter().all(|v| v.abs() < 100.0 * USUAL);
            let worth = (last - t.first) as f64 / (1.0 + p.error / solver::PIXEL);
            near.then_some((worth, Point { at, seen: (time(t.first), time(last)) }))
        })
        .collect();
    best.sort_by(|a, b| b.0.total_cmp(&a.0));
    best.truncate(MAX_POINTS);
    let points: Vec<Point> = best.into_iter().map(|p| p.1).collect();
    let path = Way::new(&shots)?;
    let points = Points::new(&points)?;
    let mut id = 0xcbf2_9ce4_8422_2325u64;
    let text = serde_json::to_string(&(&file, &path, &points)).map_err(|e| e.to_string())?;
    text.bytes().for_each(|b| id = (id ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3));
    Ok(Camera {
        id: format!("{id:016x}"),
        file,
        turns: (!s.does.moves).then_some(true),
        zooms: s.does.zooms.then_some(true),
        tripod: s.tripod.then_some(true),
        lens: match s.lens {
            solver::Lens::Sure => None,
            solver::Lens::File => Some(Lens::File),
            solver::Lens::Unsure => Some(Lens::Unseen),
        },
        aspect,
        bend: s.bend,
        error: s.error * f64::from(width),
        fits: 100.0 * s.fits,
        floor: None,
        path,
        points,
        extra: Default::default(),
    })
}

/// Something that is worked out in the background: a camera, or what else takes its time.
pub struct Solving<T = Camera> {
    /// The share that is done, thousandths.
    done: AtomicU32,
    /// 0: go on; 1: stop.
    word: AtomicU8,
    result: Mutex<Option<Result<T, String>>>,
}

impl Solving {
    pub fn start(job: Job, path: PathBuf) -> Result<Arc<Solving>, String> {
        Solving::begin("Camera tracking", move |progress| run(&job, &path, progress))
    }
}

impl<T: Send + 'static> Solving<T> {
    /// `what`: how it is called, to begin a sentence. `work` gets what takes the share that is done and
    /// says whether to go on.
    pub(crate) fn begin(
        what: &'static str,
        work: impl FnOnce(&(dyn Fn(f32) -> bool + Sync)) -> Result<T, String> + Send + 'static,
    ) -> Result<Arc<Solving<T>>, String> {
        let s = Arc::new(Solving { done: AtomicU32::new(0), word: AtomicU8::new(0), result: Mutex::new(None) });
        let own = s.clone();
        let run = move || {
            step_back();
            let progress = |share: f32| {
                own.done.store((share * 1000.0) as u32, Ordering::Relaxed);
                own.word.load(Ordering::Relaxed) == 0
            };
            // (A panic still ends it: the panel would otherwise wait for ever.)
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| work(&progress)))
                .unwrap_or_else(|_| Err(format!("{what} failed unexpectedly.")));
            *own.result.lock().unwrap_or_else(|e| e.into_inner()) = Some(result);
        };
        let spawned = std::thread::Builder::new().name("splice-camera".into()).spawn(run);
        spawned.map(|_| s).map_err(|e| format!("{what} could not start: {e}"))
    }

    /// The share that is done, 0 to 1.
    pub fn progress(&self) -> f32 {
        self.done.load(Ordering::Relaxed) as f32 / 1000.0
    }

    /// Stops it; nothing is kept.
    pub fn cancel(&self) {
        self.word.store(1, Ordering::Relaxed);
    }

    /// Its result, once it has ended.
    pub fn take(&self) -> Option<Result<T, String>> {
        self.result.lock().unwrap_or_else(|e| e.into_inner()).take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_asked_about_a_camera_is_kept_with_it() {
        let view = solver::View::begin(1.0);
        for (moves, zooms, tripod) in [(true, false, true), (true, true, false), (false, false, false)] {
            let does = solver::Does { moves, zooms };
            let (views, lens) = (vec![view; 3], solver::Lens::Sure);
            let s =
                Solved { does, views, bend: 0.0, points: Vec::new(), error: 0.0, fits: 1.0, lens, tripod, stands: 0.0 };
            let c = camera(&s, &[], "f".into(), 1920, 1.8, &|f| f as i64 * 40_000).unwrap();
            assert_eq!((c.moves(), c.zooms.is_some(), c.tripod.is_some()), (moves, zooms, tripod));
        }
    }
}
