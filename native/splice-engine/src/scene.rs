//! Things placed in the scene of a tracked camera ([`splice_model::camera`]): where the sheet a clip
//! is drawn on is seen at a frame. [`plan`] finds the clip whose camera it is and where that is in its
//! file; the renderer adds how that clip lies on the frame (its own place, what it follows, its
//! stabilisation, its lens correction), so the thing stays put however the footage is shown.
//!
//! The sheet is the frame: a clip's position, size, rotation, crop, masks and effects are done on it
//! as ever, and then all of it is seen in perspective ([`splice_render::Through`]).

use std::sync::Arc;

use splice_model::camera::{Camera, Placed, Shot, bent, footage_of, moments, pieces, through_lens};
use splice_model::schema::{Clip, ClipKind, Media};
use splice_model::space::{M3, apply, product};
use splice_model::{ClipId, MediaId, Project, Time};
use splice_render::looks::Lens;
use splice_render::{Affine, Bent, Rect, Through};

use crate::follow::{Files, FollowPlan, Footage};
use crate::plan::{self, Pick, TransformValues};
use crate::track::Shown;

/// Why something that was placed is drawn flat.
pub const GONE: &str = "the scene this stands in is gone (its clip, or the camera tracked in it): it lies flat on the \
    picture. Place it in another scene, or take it out of the scene";
/// Why it stands still for a while.
pub const AWAY: &str = "the clip whose scene this stands in is not on the timeline at this time: the camera stands \
    still where it was nearest to now";
/// The same, where the camera was not tracked.
pub const UNKNOWN: &str = "the camera of the scene this stands in was not tracked at this time: it stands still here. \
    Track the whole clip";
/// Why it is beside its place.
pub const BENT: &str = "the clip whose scene this stands in has its corners pinned or stands in a scene itself: this \
    does not go along with that";
/// Why a clip with pinned corners is not seen.
pub const FOLDED: &str = "its corners cross each other, fold over or lie in a line at this time: it shows nothing, and \
    what it covers is seen. Move its corners";

/// Why pinned corners stand still for a while.
pub const STILL: &str = "its corners do not go along at this time: the surface they are on was not found there. Set \
    them by hand at a few frames there";

/// How a clip of a file lies on the frame, at one of its frames.
#[derive(Clone, Debug, PartialEq)]
pub struct Under {
    /// The clip, and the frame of its file.
    pub clip: ClipId,
    pub media: MediaId,
    pub time: Time,
    pub pick: Pick,
    /// How that clip lies on the frame.
    pub transform: TransformValues,
    pub follow: Option<Box<FollowPlan>>,
    pub flip: [bool; 2],
    pub lens: Option<Lens>,
    pub stabilize: Option<crate::effects::StabilizePlan>,
}

/// What a clip stands in, at one frame.
#[derive(Clone, Debug, PartialEq)]
pub struct ScenePlan {
    /// The clip whose camera it is.
    pub under: Under,
    /// The file the camera was tracked in.
    pub file: String,
    /// The camera at that frame, how its lens bends, and its picture's shape.
    pub shot: Shot,
    pub bend: f64,
    pub aspect: f64,
    pub placed: Placed,
    /// Where it is seen, once the renderer knows the footage's picture.
    pub now: Seen,
    /// How far a push or a slide has moved the footage, in frames.
    pub shift: [f64; 2],
}

/// Where a sheet is seen.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Seen {
    /// That cannot be said: it lies flat on the frame.
    Flat,
    /// All of it is behind the camera.
    Behind,
    /// The frame's fractions to its pixels, in three rows (the third above 0 before the camera), as a
    /// straight lens would show them; and the lens (from the frame's pixels), if it is another.
    At(M3, Option<Bent>),
}

/// The clip whose scene it is at a time, and where that is in its file.
struct Whose<'a> {
    clip: &'a Arc<Clip>,
    camera: &'a Camera,
    shown: Shown,
    media: &'a Media,
    /// The timeline frame it is asked for, and the time of its file then ([`Shown::source`]).
    at: i64,
    time: (Time, bool),
}

/// The scene that clip `c` stands in at timeline `time` (its camera is that of `pieces`), and what is to be
/// said of that; or that it is gone.
fn whose<'a>(
    p: &'a Project,
    pieces: &[&'a Arc<Clip>],
    c: &Clip,
    time: Time,
) -> Result<(Whose<'a>, Option<&'static str>), &'static str> {
    let frame = p.frame_rate.frame_round(time);
    let clip = footage_of(p, pieces, Some(c), p.frame_rate.frames(frame)).ok_or(GONE)?;
    let (Some(camera), Ok((shown, media))) = (&clip.camera, Shown::of(p, &clip.id)) else { return Err(GONE) };
    let (first, stop) = shown.frames;
    let at = frame.clamp(first, (stop - 1).max(first));
    let time = shown.source(at);
    let says = if at != frame {
        Some(AWAY)
    } else if !camera.knows(time.0) {
        Some(UNKNOWN)
    } else {
        bent(clip).then_some(BENT)
    };
    Ok((Whose { clip, camera, shown, media, at, time }, says))
}

/// The scene clip `c` stands in at timeline `time`, and what is to be said of it.
pub(crate) fn plan(p: &Project, c: &Clip, time: Time) -> (Option<ScenePlan>, Option<&'static str>) {
    let Some(placed) = &c.placed else { return (None, None) };
    let (w, says) = match whose(p, &pieces(p, &placed.camera), c, time) {
        Ok(found) => found,
        Err(why) => return (None, Some(why)),
    };
    let plan = ScenePlan {
        under: Under::of(p, w.clip, &w.shown, &w.media.id, w.at),
        file: w.camera.file.clone(),
        shot: *w.camera.shot(w.time.0, w.time.1),
        bend: w.camera.bend,
        aspect: w.camera.aspect,
        placed: placed.clone(),
        now: Seen::Flat,
        shift: [0.0; 2],
    };
    (Some(plan), says)
}

/// What is to be said of clip `c`'s place in a scene, over all the time it is on the timeline: the
/// first of [`GONE`], [`BENT`], [`AWAY`] and [`UNKNOWN`] that is so at one of its frames.
pub fn lost(p: &Project, c: &Clip) -> Option<&'static str> {
    lost_within(p, c, (Time::ZERO, Time::MAX))
}

/// The same for what is shown of it from one time of the timeline up to another.
pub fn lost_within(p: &Project, c: &Clip, (from, to): (Time, Time)) -> Option<&'static str> {
    let pieces = pieces(p, &c.placed.as_ref()?.camera);
    let last = p.frame_rate.frame();
    let (from, to) = (from.max(c.start), to.min(c.end()));
    if from >= to {
        return None;
    }
    // (What a camera knows is one stretch: known at both ends, it is known between them.)
    let ends = [from, (to - last).max(from)];
    let inside = moments(p, c, &pieces).into_iter().filter(|t| ends[0] < *t && *t < ends[1]);
    let says = |t| whose(p, &pieces, c, t).map_or_else(Some, |w| w.1);
    let all: Vec<_> = ends.into_iter().chain(inside).filter_map(says).collect();
    [GONE, BENT, AWAY, UNKNOWN].into_iter().find(|w| all.contains(w))
}

/// When clip `c`'s corners give no picture ([`FOLDED`]): from and to, in its own time.
pub fn folded(p: &Project, c: &Clip) -> Vec<(Time, Time)> {
    use splice_model::edit::curves::{Point, curve_value_ordered, ordered};
    use splice_model::pin::{self, FIELDS};
    if c.kind == ClipKind::Audio || !pin::is_on(c) {
        return Vec::new();
    }
    let still = c.corner_pin.as_ref().map(|p| p.values()).unwrap_or_default();
    let keys: [Vec<Point>; 8] = FIELDS.map(|f| {
        let list = c.keyframes.as_ref().and_then(|k| k.get(&pin::key(f)));
        ordered(&list.into_iter().flatten().map(Point::of).collect::<Vec<_>>())
    });
    let rate = p.frame_rate;
    let (first, stop) = (rate.frame_ceil(c.start), rate.frame_ceil(c.end()));
    let moves = keys.iter().any(|k| !k.is_empty());
    let mut next = [0usize; 8];
    let mut out: Vec<(Time, Time)> = Vec::new();
    // (There can be a keyframe for each frame: each curve is gone along once.)
    for frame in first..stop {
        let local = rate.frames(frame) - c.start;
        let t = local.as_secs_f64();
        let values: [f64; 8] = std::array::from_fn(|i| {
            let (k, n) = (&keys[i], &mut next[i]);
            while *n + 1 < k.len() && k[*n + 1].time <= t {
                *n += 1;
            }
            curve_value_ordered(&k[*n..k.len().min(*n + 2)], t, still[i])
        });
        let gives = pin::onto(&pin::corners(&values)).is_some();
        let end = if moves { local + rate.frame() } else { c.duration };
        match out.last_mut() {
            _ if gives => {}
            Some(l) if l.1 == local => l.1 = end,
            _ => out.push((local, end)),
        }
        if !moves {
            break;
        }
    }
    out
}

/// Fractions of a clip's picture, as the camera took it, to the frame's, and back.
pub type Maps = (Box<dyn Fn([f64; 2]) -> [f64; 2]>, Box<dyn Fn([f64; 2]) -> [f64; 2]>);

/// How the picture of `u` lies on the frame, worked out from the project and the file.
pub(crate) fn maps(p: &Project, u: &Under, files: &mut Files<'_>) -> Result<Maps, String> {
    let seen = files.seen(p, &u.footage(""), "")?;
    let t = files.taken(p, &u.transform, u.follow.as_deref())?;
    let (w, h) = (p.width, p.height);
    let (fw, fh) = (f64::from(w.max(1)), f64::from(h.max(1)));
    let on = u.on_frame(&seen, &t, (w, h));
    let off = u.off_frame(&seen, &t, (w, h)).ok_or("The clip below is too small there.")?;
    let on = move |q| {
        let [x, y] = on(q);
        [x / fw, y / fh]
    };
    Ok((Box::new(on), Box::new(move |[x, y]| off([x * fw, y * fh]))))
}

/// The same for clip `id` at timeline `time`, or at the clip's nearest to it: for what is asked of
/// another time than the monitor shows.
pub fn footage_maps(p: &Project, id: &str, time: Time, files: &mut Files<'_>) -> Result<Maps, String> {
    let c = p.clip(id).ok_or("That clip is gone.")?;
    let (shown, media) = Shown::of(p, &c.id)?;
    let (first, stop) = shown.frames;
    let frame = p.frame_rate.frame_round(time).clamp(first, (stop - 1).max(first));
    maps(p, &Under::of(p, c, &shown, &media.id, frame), files)
}

/// Where a clip is on the frame while it lies flat and follows nothing, at timeline `time` or at its
/// nearest to that: the middle of its picture (a title's letters), and of its lower edge, fractions.
pub fn rests(p: &Project, id: &str, time: Time, files: &mut Files<'_>) -> Result<[[f64; 2]; 2], String> {
    let c = p.clip(id).ok_or("That clip is gone.")?;
    let rate = p.frame_rate;
    if c.kind == ClipKind::Title {
        return Ok(letters(p, id, time).unwrap_or([[0.5; 2]; 2]));
    }
    let first = rate.frame_ceil(c.start);
    let frame = rate.frame_round(time).clamp(first, (rate.frame_ceil(c.end()) - 1).max(first));
    let t = plan::transform_at(c, (rate.frames(frame) - c.start).as_secs_f64());
    let flat = crate::pin::flat(p, c, &t, false, files)?;
    let on = |v: f64| {
        let (x, y) = flat.apply(0.5, v);
        [x / f64::from(p.width.max(1)), y / f64::from(p.height.max(1))]
    };
    Ok([on(0.5), on(1.0)])
}

impl Under {
    /// Clip `c` (it is `shown`, a file that is `media`'s) at a timeline frame it has.
    pub(crate) fn of(p: &Project, c: &Arc<Clip>, shown: &Shown, media: &MediaId, frame: i64) -> Under {
        let (time, before) = shown.source(frame);
        let step = p.frame_rate.frame().as_secs_f64();
        let local = (p.frame_rate.frames(frame) - c.start).as_secs_f64();
        let item = c.media_id.as_deref().and_then(|m| p.media_by_id(m));
        let chain = item.map(|m| plan::media_chain(p, m)).unwrap_or_default();
        let finish = crate::finish::at(c, &chain, local, 0);
        Under {
            clip: c.id.clone(),
            media: media.clone(),
            time,
            pick: if before { Pick::Before } else { Pick::AtOrBefore },
            transform: plan::transform_at(c, local),
            follow: crate::follow::of_clip(p, c, frame),
            flip: finish.as_ref().map_or([false; 2], |f| f.flip),
            lens: finish.and_then(|f| f.lens),
            stabilize: crate::effects::effects_at(c, local, step).and_then(|e| e.stabilize),
        }
    }

    /// Its picture. `file`: the one it is to be, as tracks name it.
    pub(crate) fn footage<'a>(&'a self, file: &'a str) -> Footage<'a> {
        Footage {
            clip: &self.clip,
            media: &self.media,
            time: self.time,
            pick: self.pick,
            stabilize: self.stabilize.as_ref(),
            file,
        }
    }

    /// Where a place of the footage's picture (fractions, as the camera took it) is on a frame of
    /// `frame` pixels.
    pub(crate) fn on_frame(
        &self,
        seen: &crate::follow::Seen,
        t: &TransformValues,
        frame: (u32, u32),
    ) -> impl Fn([f64; 2]) -> [f64; 2] + use<> {
        let (w, h) = (f64::from(seen.size.0.max(1)), f64::from(seen.size.1.max(1)));
        let held = seen.held.and_then(|a| a.inverse()).unwrap_or(Affine::IDENTITY);
        let map = crate::follow::on_frame(t, self.flip, seen, frame, self.follow.is_some());
        let (lens, aspect) = (self.lens, w * seen.par / h);
        move |[u, v]| {
            let (x, y) = held.apply(u * w, v * h);
            let (u, v) = lens.map_or((x / w, y / h), |l| l.result(x / w, y / h, aspect));
            let (x, y) = map.apply(u * w, v * h);
            [x, y]
        }
    }

    /// The same the other way.
    pub(crate) fn off_frame(
        &self,
        seen: &crate::follow::Seen,
        t: &TransformValues,
        frame: (u32, u32),
    ) -> Option<impl Fn([f64; 2]) -> [f64; 2] + use<>> {
        let (w, h) = (f64::from(seen.size.0.max(1)), f64::from(seen.size.1.max(1)));
        let held = seen.held.unwrap_or(Affine::IDENTITY);
        let back = crate::follow::on_frame(t, self.flip, seen, frame, self.follow.is_some()).inverse()?;
        let (lens, aspect) = (self.lens, w * seen.par / h);
        Some(move |[x, y]: [f64; 2]| {
            let (x, y) = back.apply(x, y);
            let (u, v) = lens.map_or((x / w, y / h), |l| l.source(x / w, y / h, aspect));
            let (x, y) = held.apply(u * w, v * h);
            [x / w, y / h]
        })
    }
}

impl ScenePlan {
    /// Where it is seen on a frame of `frame` pixels. `t`: where the footage's clip is on it.
    pub(crate) fn seen(&self, seen: &crate::follow::Seen, t: &TransformValues, frame: (u32, u32)) -> Seen {
        let sheet = f64::from(frame.0.max(1)) / f64::from(frame.1.max(1));
        let Some(m) = self.placed.sheet(&self.shot, sheet) else { return Seen::Behind };
        let on = self.under.on_frame(seen, t, frame);
        // Straight lines stay straight from the picture to the frame, but for a lens correction: that
        // is followed where the anchor is seen, and round it.
        let [u, v] = self.placed.anchor;
        let [x, y, z] = apply(&m, [u, v, 1.0]);
        let at = if z > 1e-6 { through_lens([x / z, y / z], self.bend, self.aspect) } else { [0.5; 2] };
        let p = at.map(|v| v.clamp(0.0, 1.0));
        let d = 1e-3;
        let (o, x, y) = (on(p), on([p[0] + d, p[1]]), on([p[0], p[1] + d]));
        let part = |i: usize| {
            let (a, b) = ((x[i] - o[i]) / d, (y[i] - o[i]) / d);
            (a, b * self.aspect, o[i] + a * (0.5 - p[0]) + b * (0.5 - p[1]))
        };
        // From picture widths off its middle, as the camera has them.
        let ((a, b, c), (d, e, f)) = (part(0), part(1));
        let to = Affine { a, b, c, d, e, f };
        let Some(back) = to.inverse() else { return Seen::Behind };
        Seen::At(product(&rows(&to), &m), (self.bend != 0.0).then_some(Bent { to: back, by: self.bend }))
    }
}

impl Seen {
    /// The same for a layer drawn flat on an output (`out`: the frame's pixels to its own).
    pub(crate) fn through(&self, (w, h): (u32, u32), out: &Affine) -> Option<Through> {
        let (w, h) = (f64::from(w.max(1)), f64::from(h.max(1)));
        let ((x0, y0), (x1, y1)) = (out.apply(0.0, 0.0), out.apply(w, h));
        let part = Rect { x0, y0, x1, y1 };
        match self {
            Seen::Flat => None,
            Seen::Behind => Some(Through { rows: [[0.0; 3], [0.0; 3], [0.0, 0.0, -1.0]], part, lens: None }),
            Seen::At(m, lens) => {
                let back = out.inverse()?.then(Affine::scale(1.0 / w, 1.0 / h));
                Some(then(&Through { rows: product(m, &rows(&back)), part, lens: *lens }, out))
            }
        }
    }
}

/// `through` (the scene a layer stands in, if any) for one whose corners are pinned at `pin`: `lies`
/// takes the fractions of its picture to the output, `round` is how much more of it there is on every
/// side, output pixels (its shadow). Corners that cross show nothing.
pub(crate) fn pinned(through: Option<Through>, pin: &[[f64; 2]; 4], lies: &Affine, round: f64) -> Through {
    let own = splice_model::pin::onto(pin).zip(lies.inverse());
    let at = [(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)].map(|(u, v)| lies.apply(u, v));
    let none = Rect { x0: f64::MAX, y0: f64::MAX, x1: f64::MIN, y1: f64::MIN };
    let part = at.iter().fold(none, |r, (x, y)| Rect {
        x0: r.x0.min(x - round),
        y0: r.y0.min(y - round),
        x1: r.x1.max(x + round),
        y1: r.y1.max(y + round),
    });
    let Some((own, back)) = own else {
        return Through { rows: [[0.0; 3], [0.0; 3], [0.0, 0.0, -1.0]], part, lens: None };
    };
    let flat = product(&product(&rows(lies), &own), &rows(&back));
    match through {
        None => Through { rows: flat, part, lens: None },
        Some(t) => Through { rows: product(&t.rows, &flat), part, lens: t.lens },
    }
}

/// Where the middle of a title's letters, and the middle of their lower edge, are on the frame while
/// it lies flat (fractions), at timeline `time` or at the title's nearest to it. A picture has its
/// place from [`crate::Placement`]; this is for a title that is not on the monitor.
pub fn letters(p: &Project, clip: &str, time: Time) -> Option<[[f64; 2]; 2]> {
    use crate::plan::Content;
    let c = p.clip(clip)?;
    let rate = p.frame_rate;
    let first = rate.frame_ceil(c.start);
    let frame = rate.frame_round(time).clamp(first, (rate.frame_ceil(c.end()) - 1).max(first));
    let plan = plan::plan_frame(p, frame, plan::Strictness::Monitor).ok()?;
    let l = plan.layers().find(|l| l.clip == c.id)?;
    let (w, h) = (p.width, p.height);
    let [x0, y0, x1, y1] = match &l.content {
        // (Finely, so that it is so for whatever size it is drawn at.)
        Content::Title(t) => {
            let fine = plan::TitlePlan { detail: 4, ..(**t).clone() };
            crate::title::render_plan(&fine, w, h, std::time::Duration::ZERO)?.ink
        }
        Content::Roll(..) => [0.0, 0.0, f64::from(w), f64::from(h)],
        _ => return None,
    };
    let map = crate::geometry::title_affine(w, h, &l.transform);
    let on = |x, y| {
        let (x, y) = map.apply(x, y);
        [x / f64::from(w.max(1)), y / f64::from(h.max(1))]
    };
    Some([on((x0 + x1) / 2.0, (y0 + y1) / 2.0), on((x0 + x1) / 2.0, y1)])
}

/// An affine map as three rows.
fn rows(a: &Affine) -> M3 {
    [[a.a, a.b, a.c], [a.d, a.e, a.f], [0.0, 0.0, 1.0]]
}

/// `t`, and what is seen of it moved by `by`.
pub(crate) fn then(t: &Through, by: &Affine) -> Through {
    let lens = t.lens.zip(by.inverse()).map(|(l, back)| Bent { to: back.then(l.to), ..l });
    Through { rows: product(&rows(by), &t.rows), part: t.part, lens }
}
