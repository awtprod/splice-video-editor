//! Titles, pictures and masks that go along with another clip's track
//! ([`splice_model::follow`]). [`plans`] finds what a layer follows and where that clip is in its
//! file; [`thing`] says where the tracked mask lies on the frame. The renderer moves the layer
//! before anything of it is drawn ([`crate::Engine`], monitor and export alike), and [`baked`]
//! asks the same of every frame for keyframes that say it without the track.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use splice_media::{FrameIndex, VideoDecoder, VideoOptions};
use splice_model::follow::{self as model, Follow, Moved, Thing};
use splice_model::schema::{Clip, ClipKind, Keyframe, Media};
use splice_model::track::{Pose, Target};
use splice_model::{ClipId, MediaId, Project, Time};
use splice_render::Affine;
use splice_render::looks::Lens;

use crate::geometry::{moved_affine, title_affine};
use crate::plan::{self, LayerPlan, Pick, TransformValues};
use crate::track::{Shown, TrackPlan, affine, pose_of};

/// Why something that follows stands still.
pub const GONE: &str = "what this follows is gone (its clip, the mask or the track): \
    it is where you set it. Choose something else to follow, or stop following";
/// Why it stands still for a while.
pub const AWAY: &str = "what this follows is not on the timeline at this time (its clip begins later, has ended, or \
    shows another camera or file here): it stands still where the thing was nearest to now";
/// How many clips may follow one another.
const DEEP: usize = 8;

/// Where the clip whose track is followed is in its file, and how it lies on the frame.
#[derive(Clone, Debug, PartialEq)]
pub struct ThingPlan {
    pub clip: ClipId,
    pub media: MediaId,
    pub time: Time,
    pub pick: Pick,
    /// The clip's own place, and what it follows itself.
    pub transform: TransformValues,
    pub follow: Option<Box<FollowPlan>>,
    pub flip: [bool; 2],
    pub lens: Option<Lens>,
    /// The mask as the user set it: middle, size and angle (as [`splice_render::Mask`] has them).
    pub mask: [f64; 5],
    pub track: TrackPlan,
    pub stabilize: Option<crate::effects::StabilizePlan>,
    /// The clip is not on the timeline at the frame that was asked for: this is its nearest.
    pub away: bool,
}

/// What a layer, or a mask or window of it, follows at one frame.
#[derive(Clone, Debug, PartialEq)]
pub struct FollowPlan {
    /// `None`: the layer itself. Else the mask or window, and which of the drawn masks it is.
    pub what: Option<(Target, Option<usize>)>,
    pub follow: Follow,
    pub thing: ThingPlan,
    /// What the thing did, once the renderer has seen its picture.
    pub now: Option<Moved>,
}

/// The clip that says where the thing is at a frame.
struct Piece {
    clip: Arc<Clip>,
    media: MediaId,
    shown: Shown,
    /// Which of its masks or windows is on the thing.
    target: Target,
    /// The frame to ask it for.
    frame: i64,
    /// It is not there at the frame that was meant: this one is the nearest.
    away: bool,
}

/// Clip `c` with its mask or window `target`, where it is in its file (`None`: that has no track, or
/// the clip shows no file).
fn piece_with(p: &Project, c: &Arc<Clip>, target: Target, frame: i64) -> Option<Piece> {
    target.of(c)?.track.as_ref()?;
    let (shown, media) = Shown::of(p, &c.id).ok()?;
    let (first, stop) = shown.frames;
    let at = frame.clamp(first, (stop - 1).max(first));
    Some(Piece { clip: c.clone(), media: media.id.clone(), shown, target, frame: at, away: at != frame })
}

/// The other pieces of the clip that `f` names (it may have been cut: [`model::piece`]) that `near`
/// lets through.
fn others<'a>(
    p: &'a Project,
    f: &'a Follow,
    own: &'a Clip,
    near: impl Fn(&Clip) -> bool + 'a,
) -> impl Iterator<Item = (&'a Arc<Clip>, Target)> {
    let near = move |c: &&Arc<Clip>| c.id != own.id && near(c);
    p.clips.iter().filter(near).filter_map(move |c| Some((c, model::piece((p, own), f.target(), (p, c))?)))
}

/// Whether clip `c` may show something from `from` to `to`. (Its transitions show a little more than the
/// clip has: a second's margin; who asks looks exactly then.)
fn about(c: &Clip, from: Time, to: Time) -> bool {
    let more = Time::from_secs(1).max(c.transition_before.unwrap_or(Time::ZERO));
    c.start - more <= to && from < c.end() + more
}

/// The tracked clip, or another piece of it where that one is at `frame`, each with its own track;
/// else the nearest frame of the clip itself, as a stranger's track says nothing.
fn piece(p: &Project, f: &Follow, frame: i64) -> Option<Piece> {
    let own = p.clip(&f.clip)?;
    let first = piece_with(p, own, f.target(), frame);
    if first.as_ref().is_some_and(|p| !p.away) {
        return first;
    }
    let time = p.frame_rate.frames(frame);
    let near = move |c: &Clip| about(c, time, time);
    let there = others(p, f, own, near).filter_map(|(c, t)| piece_with(p, c, t, frame)).find(|p| !p.away);
    there.or(first)
}

/// When what of clip `c` goes along by `f` stands still, as no piece of what it follows is on the
/// timeline then: from and to, in order. (Empty too when that is gone for good.)
pub fn still(p: &Project, c: &Clip, f: &Follow) -> Vec<(Time, Time)> {
    let rate = p.frame_rate;
    let (first, stop) = crate::maps::spans(p, c);
    let (from, to) = (rate.frames(first).min(c.start), rate.frames(stop).max(c.end()));
    let Some(own) = p.clip(&f.clip) else { return Vec::new() };
    // (Nearly always it is there all along.)
    if own.start <= from && to <= own.end() {
        return Vec::new();
    }
    let Some(named) = piece_with(p, own, f.target(), first) else { return Vec::new() };
    let other = others(p, f, own, |o| about(o, from, to)).filter_map(|(c, t)| piece_with(p, c, t, first));
    let mut there: Vec<(i64, i64)> = std::iter::once(named).chain(other).map(|p| p.shown.frames).collect();
    there.sort_unstable();
    let mut out = Vec::new();
    let mut at = first;
    for (from, to) in there.into_iter().chain([(stop, stop)]) {
        if at < from.min(stop) {
            out.push((rate.frames(at), rate.frames(from.min(stop))));
        }
        at = at.max(to);
    }
    out
}

/// The thing `f` follows, at timeline `frame`; `None` when it is gone.
pub(crate) fn thing_plan(p: &Project, f: &Follow, frame: i64, deep: usize) -> Option<ThingPlan> {
    let Piece { clip: c, media, shown, target, frame, away } = piece(p, f, frame)?;
    let mask = target.of(&c)?;
    let (time, before) = shown.source(frame);
    let pick = if before { Pick::Before } else { Pick::AtOrBefore };
    let step = p.frame_rate.frame().as_secs_f64();
    let local = (p.frame_rate.frames(frame) - c.start).as_secs_f64();
    let drawn = match target {
        Target::Mask(n) => crate::effects::render_mask(&crate::effects::mask_at(&c, n, mask, local, step)),
        Target::Window(id) => crate::secondary::window_at(&c, id, mask, local),
    };
    let item = c.media_id.as_deref().and_then(|m| p.media_by_id(m));
    let chain = item.map(|m| plan::media_chain(p, m)).unwrap_or_default();
    let finish = crate::finish::at(&c, &chain, local, 0);
    let follow = if deep < DEEP { follow_plan(p, &c, frame, deep + 1) } else { None };
    Some(ThingPlan {
        media,
        time,
        pick,
        transform: plan::transform_at(&c, local),
        follow,
        flip: finish.as_ref().map_or([false; 2], |f| f.flip),
        lens: finish.and_then(|f| f.lens),
        mask: [drawn.x, drawn.y, drawn.w, drawn.h, drawn.angle],
        track: TrackPlan::of(target, None, mask.track.as_ref()?, time, pick),
        stabilize: crate::effects::effects_at(&c, local, step).and_then(|e| e.stabilize),
        away,
        clip: c.id.clone(),
    })
}

/// What clip `c` itself follows at a timeline frame.
fn follow_plan(p: &Project, c: &Clip, frame: i64, deep: usize) -> Option<Box<FollowPlan>> {
    let f = c.follow.as_ref()?;
    let thing = thing_plan(p, f, frame, deep)?;
    Some(Box::new(FollowPlan { what: None, follow: f.clone(), thing, now: None }))
}

/// The same for who only wants to know where the clip is.
pub(crate) fn of_clip(p: &Project, c: &Clip, frame: i64) -> Option<Box<FollowPlan>> {
    follow_plan(p, c, frame, 0)
}

/// What clip `c` and its masks and windows follow at timeline `time`; `says` is told when something
/// follows what is gone ([`GONE`]) or not there at that time ([`AWAY`]).
pub(crate) fn plans(p: &Project, c: &Clip, time: Time, says: &mut dyn FnMut(&'static str)) -> Vec<FollowPlan> {
    let all = model::all_of(c);
    if all.is_empty() {
        return Vec::new();
    }
    let frame = p.frame_rate.frame_round(time);
    let masks = c.effects.as_ref().and_then(|e| e.masks.as_ref());
    let on = |n: usize| masks.and_then(|m| m.get(n)).is_some_and(|m| m.enabled != Some(false));
    let mut out = Vec::new();
    for (what, f) in all {
        let Some(thing) = thing_plan(p, f, frame, 0) else {
            says(GONE);
            continue;
        };
        if thing.away {
            says(AWAY);
        }
        let what = what.map(|t| match t {
            Target::Mask(n) => (t, on(n).then(|| (0..n).filter(|n| on(*n)).count())),
            Target::Window(_) => (t, None),
        });
        out.push(FollowPlan { what, follow: f.clone(), thing, now: None });
    }
    out
}

/// Which picture of which file something was tracked in.
pub(crate) struct Footage<'a> {
    pub clip: &'a ClipId,
    pub media: &'a MediaId,
    pub time: Time,
    pub pick: Pick,
    pub stabilize: Option<&'a crate::effects::StabilizePlan>,
    /// The file as the track names it (nothing: any).
    pub file: &'a str,
}

impl ThingPlan {
    pub(crate) fn footage(&self) -> Footage<'_> {
        Footage {
            clip: &self.clip,
            media: &self.media,
            time: self.time,
            pick: self.pick,
            stabilize: self.stabilize.as_ref(),
            file: &self.track.file,
        }
    }
}

/// What of a file says where a mask in its picture is: the picture's size, how wide its samples
/// are, and how it is stabilised at the frame.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Seen {
    pub size: (u32, u32),
    pub par: f64,
    pub held: Option<Affine>,
}

/// A picture's pixels, on the frame's.
/// (`moves`: it goes along with something; else it is put to whole pixels, as it is drawn.)
pub(crate) fn on_frame(t: &TransformValues, flip: [bool; 2], seen: &Seen, (w, h): (u32, u32), moves: bool) -> Affine {
    let (iw, ih) = seen.size;
    let map = if moves {
        moved_affine(iw, ih, seen.par, w, h, t)
    } else {
        crate::geometry::layer_affine(iw, ih, seen.par, w, h, t, w, h)
    };
    crate::render::mirror(flip, iw, ih).then(map)
}

/// The size a map gives, and how far it turns (degrees, clockwise) what it does not mirror.
fn size_and_turn(m: &Affine) -> (f64, f64) {
    ((m.a * m.e - m.b * m.d).abs().sqrt(), m.d.atan2(m.a).to_degrees())
}

/// Where the thing is on a frame of `frame` pixels. `transform`: where its clip is.
pub(crate) fn thing(t: &ThingPlan, seen: &Seen, transform: &TransformValues, frame: (u32, u32)) -> Thing {
    let (w, h) = (f64::from(seen.size.0.max(1)), f64::from(seen.size.1.max(1)));
    let aspect = w * seen.par / h;
    let held = seen.held.map(|a| pose_of(&a, seen.size.0, seen.size.1));
    let [x, y, mw, mh, angle] = t.mask;
    let middle = t.track.drawn(held.as_ref(), aspect).map([x, y], aspect);
    // (How large it is and how it is turned, whether the mask itself follows that or not.)
    let whole = TrackPlan { scale: true, rotation: true, ..t.track.clone() }.drawn(held.as_ref(), aspect);
    let [u, v] = t.lens.map_or(middle, |l| {
        let (u, v) = l.result(middle[0], middle[1], aspect);
        [u, v]
    });
    // (In square samples, so that the map only scales, turns and mirrors.)
    let map = Affine::scale(1.0 / seen.par, 1.0).then(on_frame(transform, t.flip, seen, frame, true));
    let (px, py) = map.apply(u * w * seen.par, v * h);
    let (large, _) = size_and_turn(&map);
    let side = (mw * aspect * mh).max(1e-12).sqrt() * whole.scale;
    let mirrored = t.flip[0] != t.flip[1];
    let own = (angle + whole.rotation).to_degrees();
    let turned = if mirrored { -own } else { own } + if t.flip[1] { 180.0 } else { 0.0 };
    let (fw, fh) = (f64::from(frame.0.max(1)), f64::from(frame.1.max(1)));
    Thing { at: [px / fw, py / fh], size: side * h * large / fh, turn: turned + transform.rotation }
}

/// A place taken along.
pub(crate) fn placed(own: &TransformValues, by: &Moved, (w, h): (u32, u32)) -> TransformValues {
    let aspect = f64::from(w.max(1)) / f64::from(h.max(1));
    let [x, y] = by.map([0.5 + own.x / 100.0, 0.5 + own.y / 100.0], aspect);
    TransformValues {
        scale: own.scale * by.scale,
        x: (x - 0.5) * 100.0,
        y: (y - 0.5) * 100.0,
        rotation: own.rotation + by.turn,
    }
}

/// How a mask is moved in its own picture, whose pixels (`size`, `par` wide) lie on the frame by
/// `map`, when it goes along on the frame. `middle`: the mask's, fractions of the picture.
pub(crate) fn in_picture(
    by: &Moved,
    middle: [f64; 2],
    map: &Affine,
    (size, par): ((u32, u32), f64),
    (w, h): (u32, u32),
) -> Option<Pose> {
    let (iw, ih) = (f64::from(size.0.max(1)), f64::from(size.1.max(1)));
    let (fw, fh) = (f64::from(w.max(1)), f64::from(h.max(1)));
    let (sin, cos) = by.turn.to_radians().sin_cos();
    let s = by.scale;
    let on = Affine::translate(-by.from[0] * fw, -by.from[1] * fh)
        .then(Affine { a: s * cos, b: -s * sin, c: 0.0, d: s * sin, e: s * cos, f: 0.0 })
        .then(Affine::translate(by.to[0] * fw, by.to[1] * fh));
    // (Square samples.)
    let map = Affine::scale(1.0 / par, 1.0).then(*map);
    let all = map.then(on).then(map.inverse()?);
    let (scale, turn) = size_and_turn(&all);
    let (x, y) = all.apply(middle[0] * iw * par, middle[1] * ih);
    Some(Pose { anchor: middle, at: [x / iw / par, y / ih], scale, rotation: turn.to_radians() })
}

/// The same for a layer's own mask or window, as it is drawn.
pub(crate) fn move_mask(m: &mut splice_render::Mask, pose: &Pose, aspect: f64) -> Affine {
    crate::track::move_mask(m, pose, aspect);
    affine(pose, aspect)
}

impl LayerPlan {
    /// What the layer itself did with what it follows (`None`: it follows nothing, or that is gone).
    pub(crate) fn went(&self) -> Option<Moved> {
        self.follows.iter().find(|f| f.what.is_none()).and_then(|f| f.now)
    }

    /// The footage that says where the layer is, or a mask or window of it: what these follow and the one
    /// whose scene it stands in, with what those follow in turn. (The one list of it.)
    pub(crate) fn goes_by(&self) -> Vec<Footage<'_>> {
        fn along<'a>(mut f: Option<&'a FollowPlan>, out: &mut Vec<Footage<'a>>) {
            while let Some(FollowPlan { thing, .. }) = f {
                out.push(thing.footage());
                f = thing.follow.as_deref();
            }
        }
        let mut out = Vec::new();
        self.follows.iter().for_each(|f| along(Some(f), &mut out));
        if let Some(s) = &self.scene {
            out.push(s.under.footage(&s.file));
            along(s.under.follow.as_deref(), &mut out);
        }
        out
    }
}

// ---------------------------------------------------------------- without a renderer: keyframes

/// The files whose tracks are followed, opened once each.
pub struct Files<'a> {
    find: Find<'a>,
    proxy: Option<Find<'a>>,
    store: Option<crate::stabilize::Store>,
    open: HashMap<PathBuf, Arc<File>>,
    /// The stabilisations read, by file, stream and settings: the first frame and what each is moved by.
    held: HashMap<(PathBuf, String, String), Held>,
}

type Held = Arc<(u64, Vec<Affine>)>;
/// Where the file of a media item is.
type Find<'a> = &'a dyn Fn(&Media) -> Option<PathBuf>;

struct File {
    size: (u32, u32),
    par: f64,
    index: Arc<FrameIndex>,
    start: Time,
    print: String,
    /// It stands in for the original.
    proxy: bool,
}

impl<'a> Files<'a> {
    /// `find`: the original of a media item. `store`: where stabilisations are kept.
    pub fn new(find: Find<'a>, store: Option<crate::stabilize::Store>) -> Files<'a> {
        Files { find, proxy: None, store, open: HashMap::new(), held: HashMap::new() }
    }

    /// Where the original is not here, `find` gives its proxy: that has the same pictures, and what was
    /// found out about the original counts for it. (For where things are, not for what is measured.)
    pub fn or_proxies(mut self, find: Find<'a>) -> Files<'a> {
        self.proxy = Some(find);
        self
    }

    fn file(&mut self, p: &Project, media: &str) -> Result<(PathBuf, Arc<File>), String> {
        let m = p.media_by_id(media).ok_or(GONE)?;
        let own = (self.find)(m);
        let proxy = own.is_none();
        let path = own.or_else(|| self.proxy?(m)).ok_or_else(|| format!("{} is offline: relink it first.", m.name))?;
        if let Some(f) = self.open.get(&path) {
            return Ok((path, f.clone()));
        }
        let failed = |e: String| format!("{}: {e}", m.name);
        let decoder = VideoDecoder::open(&path, &VideoOptions::default()).map_err(|e| failed(e.to_string()))?;
        let info = decoder.info();
        let file = Arc::new(File {
            size: (info.width, info.height),
            par: par(info.sample_aspect_ratio.map(|r| r.to_f64())),
            index: decoder.index().clone(),
            start: info.start_offset.to_time_nearest().unwrap_or(Time::ZERO),
            print: crate::track::print(&path).map_err(|e| failed(e.to_string()))?,
            proxy,
        });
        self.open.insert(path.clone(), file.clone());
        Ok((path, file))
    }

    /// `other`: what is said when the file is another than the one `t` names.
    pub(crate) fn seen(&mut self, p: &Project, t: &Footage<'_>, other: &str) -> Result<Seen, String> {
        let (path, file) = self.file(p, t.media)?;
        if !t.file.is_empty() && file.print != t.file && !file.proxy {
            return Err(other.into());
        }
        let mut seen = Seen { size: file.size, par: file.par, held: None };
        if let Some(s) = t.stabilize {
            let key = (path.clone(), s.analysis.clone(), s.settings.key());
            if !self.held.contains_key(&key) {
                let motion = self.store.as_ref().and_then(|store| store.load(&s.analysis).ok().flatten());
                let same = |m: &crate::stabilize::Motion| {
                    file.proxy || crate::stabilize::FileIdentity::of(&path).ok().as_ref() == Some(&m.file)
                };
                let motion = motion.filter(same).ok_or(crate::stabilize::MISSING)?;
                let all = crate::stabilize::transforms(&motion, &s.settings, file.size.0, file.size.1);
                self.held.insert(key.clone(), Arc::new((motion.first, all)));
            }
            let (first, all) = &*self.held[&key];
            let n = plan::frame_shown(&file.index, file.start, t.time, t.pick).min(file.index.len().max(1) - 1);
            seen.held = (n as u64).checked_sub(*first).and_then(|i| all.get(i as usize)).copied();
        }
        Ok(seen)
    }

    /// `own` taken along by what it follows.
    pub(crate) fn taken(
        &mut self,
        p: &Project,
        own: &TransformValues,
        follow: Option<&FollowPlan>,
    ) -> Result<TransformValues, String> {
        let Some(f) = follow else { return Ok(*own) };
        let by = f.follow.moved(&self.thing(p, &f.thing)?);
        Ok(placed(own, &by, (p.width, p.height)))
    }

    fn thing(&mut self, p: &Project, t: &ThingPlan) -> Result<Thing, String> {
        let transform = self.taken(p, &t.transform, t.follow.as_deref())?;
        Ok(thing(t, &self.seen(p, &t.footage(), crate::track::OTHER_FILE)?, &transform, (p.width, p.height)))
    }

    /// The pictures of an item's file, and when the first one is.
    pub(crate) fn pictures(&mut self, p: &Project, media: &str) -> Result<(Arc<FrameIndex>, Time), String> {
        self.file(p, media).map(|(_, f)| (f.index.clone(), f.start))
    }

    /// The size of the pictures of a clip's item, and how wide their samples are.
    pub(crate) fn shape(&mut self, p: &Project, item: &Media) -> Result<((u32, u32), f64), String> {
        let (root, _) = plan::root_media(p, item).map_err(|e| e.to_string())?;
        match &root.nested_project {
            Some(n) => Ok(((n.width, n.height), 1.0)),
            None => self.file(p, &root.id).map(|(_, f)| (f.size, f.par)),
        }
    }
}

pub(crate) fn par(ratio: Option<f64>) -> f64 {
    ratio.unwrap_or(1.0).clamp(0.01, 100.0)
}

/// Where what `f` follows is at timeline `frame`, or why that cannot be said.
pub fn thing_at(p: &Project, f: &Follow, frame: i64, files: &mut Files<'_>) -> Result<Thing, String> {
    files.thing(p, &thing_plan(p, f, frame, 0).ok_or(GONE)?)
}

/// A clip's own place at clip-local `local`, before anything it follows.
pub(crate) fn own_place(p: &Project, c: &Clip, local: f64) -> TransformValues {
    if c.kind == ClipKind::Title { plan::title_transform(p, c, local) } else { plan::transform_at(c, local) }
}

/// What a clip does while it follows a track, as keyframes.
#[derive(Clone, Debug, PartialEq)]
pub struct Baked {
    /// By property.
    pub keys: Vec<(String, Vec<Keyframe>)>,
    /// How many of them were brought back to the farthest place or the largest size that a value
    /// can have: there it does not go as far as it did.
    pub limited: usize,
    /// The first moment (on the timeline) that is so.
    pub from: Option<Time>,
}

impl Baked {
    /// How many keyframes there are.
    pub fn count(&self) -> usize {
        self.keys.iter().map(|k| k.1.len()).sum()
    }
}

/// The keyframes that say without a track what clip `id` (or its mask or window `what`) does while
/// it follows one: by property, for each frame the clip shows, those left out that lie on the
/// straight line between others.
pub fn baked(p: &Project, id: &str, what: Option<Target>, files: &mut Files<'_>) -> Result<Baked, String> {
    let c = p.clip(id).ok_or("That clip is gone.")?;
    let f = model::get_of(c, what).ok_or("It follows nothing.")?;
    let rate = p.frame_rate;
    let (first, stop) = (rate.frame_ceil(c.start), rate.frame_ceil(c.end()));
    let frame = (p.width, p.height);
    let step = rate.frame().as_secs_f64();
    let mut rows: Vec<(Time, [f64; 5])> = Vec::new();
    for n in first..stop.max(first + 1) {
        let time = rate.frames(n) - c.start;
        let local = time.as_secs_f64();
        let by = f.moved(&thing_at(p, f, n, files)?);
        let row = match what {
            None => {
                let t = placed(&own_place(p, c, local), &by, frame);
                [t.x, t.y, t.scale * 100.0, t.rotation, 0.0]
            }
            Some(target) => {
                let mask = target.of(c).ok_or(GONE)?;
                let drawn = match target {
                    Target::Mask(n) => crate::effects::render_mask(&crate::effects::mask_at(c, n, mask, local, step)),
                    Target::Window(id) => crate::secondary::window_at(c, id, mask, local),
                };
                let mut own = own_place(p, c, local);
                if let Some(f) = &c.follow {
                    own = placed(&own, &f.moved(&thing_at(p, f, n, files)?), frame);
                }
                let item = c.media_id.as_deref().and_then(|m| p.media_by_id(m));
                let flat = item.is_none_or(|m| m.adjustment == Some(true));
                let (map, size) = if c.kind == ClipKind::Title {
                    (title_affine(frame.0, frame.1, &own), (frame, 1.0))
                } else if flat {
                    (Affine::IDENTITY, (frame, 1.0))
                } else {
                    let size = files.shape(p, item.ok_or(GONE)?)?;
                    let flip = c.finish.as_ref().map_or([false; 2], |f| f.flips());
                    let seen = Seen { size: size.0, par: size.1, held: None };
                    (on_frame(&own, flip, &seen, frame, true), size)
                };
                let pose = in_picture(&by, [drawn.x, drawn.y], &map, size, frame).ok_or(GONE)?;
                [
                    pose.at[0] * 100.0,
                    pose.at[1] * 100.0,
                    drawn.w * pose.scale * 100.0,
                    (drawn.angle + pose.rotation).to_degrees(),
                    drawn.h * pose.scale * 100.0,
                ]
            }
        };
        rows.push((time, row));
    }
    // (A turn goes on past half a circle; it is not taken the other way round.)
    let around = |v: f64, last: f64| v - 360.0 * ((v - last) / 360.0).round();
    let mut last = around(rows[0].1[3], 0.0);
    for (_, r) in &mut rows {
        r[3] = around(r[3], last);
        last = r[3];
    }
    let names: &[(&str, usize, f64, f64)] = match what {
        None => &[
            ("x", 0, -100.0, 100.0),
            ("y", 1, -100.0, 100.0),
            ("scale", 2, 10.0, 400.0),
            ("rotation", 3, -180.0, 180.0),
        ],
        Some(_) => &[
            ("x", 0, -100.0, 200.0),
            ("y", 1, -100.0, 200.0),
            ("width", 2, 0.0, 400.0),
            ("height", 4, 0.0, 400.0),
            ("rotation", 3, -360.0, 360.0),
        ],
    };
    let mut out = Baked { keys: Vec::new(), limited: 0, from: None };
    for &(name, i, low, high) in names {
        // (Shifted by whole turns as far as that brings it inside.)
        let shift = if i == 3 {
            let (a, b) = rows.iter().fold((f64::MAX, f64::MIN), |(a, b), (_, r)| (a.min(r[i]), b.max(r[i])));
            if b - a > high - low {
                return Err("It turns further than keyframes can say: let it follow the place only.".into());
            }
            let by = if a < low {
                360.0
            } else if b > high {
                -360.0
            } else {
                0.0
            };
            if a + by < low || b + by > high { 0.0 } else { by }
        } else {
            0.0
        };
        let list: Vec<(Time, f64)> = rows.iter().map(|(t, r)| (*t, (r[i] + shift).clamp(low, high))).collect();
        let name = what.map_or_else(|| name.to_string(), |t| t.key(name));
        let exact = if i == 3 { 0.01 } else { 0.005 };
        let kept = straightened(&list, exact);
        let past = |r: &[f64; 5]| r[i] + shift < low - exact || r[i] + shift > high + exact;
        let limited: std::collections::HashSet<Time> = rows.iter().filter(|(_, r)| past(r)).map(|(t, _)| *t).collect();
        out.limited += kept.iter().filter(|(t, _)| limited.contains(t)).count();
        out.from = limited.iter().min().map(|t| c.start + *t).into_iter().chain(out.from).min();
        out.keys.push((name, kept.into_iter().map(|(t, v)| key(t, v)).collect()));
    }
    Ok(out)
}

pub(crate) fn key(time: Time, value: f64) -> Keyframe {
    let value = (value * 1e4).round() / 1e4;
    Keyframe { time, value, interp: None, in_handle: None, out_handle: None, ease: None, extra: Default::default() }
}

/// `list` without what lies within `by` of the straight line between its neighbours.
pub(crate) fn straightened(list: &[(Time, f64)], by: f64) -> Vec<(Time, f64)> {
    let mut keep = vec![false; list.len()];
    let mut todo = vec![(0, list.len() - 1)];
    while let Some((a, b)) = todo.pop() {
        (keep[a], keep[b]) = (true, true);
        let ((t0, v0), (t1, v1)) = (list[a], list[b]);
        let span = (t1 - t0).as_secs_f64();
        let off = |i: usize| {
            let part = (list[i].0 - t0).as_secs_f64() / span;
            (list[i].1 - (v0 + (v1 - v0) * part)).abs()
        };
        let far = (a + 1..b).map(|i| (i, off(i))).max_by(|x, y| x.1.total_cmp(&y.1));
        if let Some((i, _)) = far.filter(|f| f.1 > by) {
            todo.extend([(a, i), (i, b)]);
        }
    }
    let mut out: Vec<_> = list.iter().zip(keep).filter(|(_, k)| *k).map(|(l, _)| *l).collect();
    if out.iter().all(|o| (o.1 - out[0].1).abs() <= by) {
        out.truncate(1);
    }
    out
}
