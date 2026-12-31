//! 3D camera tracking in the panels and on the monitor ([`splice_model::camera`]): the effect
//! controls' group that tracks a clip's camera and lays a floor, the inspector's row that puts a
//! title, a picture or a clip in the scene, and the points and handles on the program monitor.
//!
//! The work is [`splice_engine::camera`]'s, in its own thread and on the original's pictures. As with
//! [`crate::tracking`], the interface asks how far it is each frame ([`SpliceApp::take_camera`]) and
//! forgets it when the clip shows another part of its file or another file; the result is one edit.
//!
//! What stands in a scene is moved by hand on its own plane: a press on it and a drag, or a corner for
//! its size. Its position on the frame, its size and its rotation there are still the clip's own.

use std::sync::Arc;

use egui::{Color32, Pos2, Rect, RichText, Sense, Stroke, Ui, vec2};
use splice_engine::camera::{self as engine, FILM, Movement, OTHER_FILE, Options, Solving};
use splice_engine::scene::{Maps, footage_maps, rests};
use splice_engine::track::Shown;
use splice_model::camera::{self as model, Camera, Lens, Placed, SIZES, Stands, footage, set_floor};
use splice_model::edit::ops::Ctx;
use splice_model::schema::{Clip, ClipKind, Media};
use splice_model::space::{V3, add, dot, length, sub, times, transposed, turned};
use splice_model::{ClipId, Project, Time, ValidProject};

use crate::agent::tools::clip_name;
use crate::app::SpliceApp;
use crate::commands::{Command, SelectMode};
use crate::effects::PictureMap;
use crate::number::ByHand as _;
use crate::theme;
use crate::title_drag::{corners, inside};

/// What the camera's group, the scene's row and the monitor do.
#[derive(Clone, Debug, PartialEq)]
pub enum CameraEdit {
    /// Find out how the clip's camera moved. `marked`: only between the In and Out points.
    Track {
        clip: ClipId,
        options: Options,
        marked: bool,
    },
    /// Stop that; nothing is kept.
    Stop,
    /// The clip's camera moved, as was found: it did not stand on a tripod ([`Camera::tripod`]).
    Moved(ClipId),
    Delete(ClipId),
    /// The floor through these points of the clip's camera (none: it stays), and its middle.
    Floor {
        clip: ClipId,
        picks: Vec<usize>,
        origin: Option<usize>,
    },
    /// Put a clip in the scene of the camera with this name, where the footage's picture shows `at`
    /// (fractions) at the playhead (`None`: where the clip is now).
    Place {
        clip: ClipId,
        camera: String,
        at: Option<[f64; 2]>,
        stands: Stands,
    },
    /// Another place, rotation or size there.
    Set(ClipId, Box<Placed>),
    /// Out of the scene: flat on the frame again.
    Take(ClipId),
}

/// How far from the floor a point lies off it: a part of how far away it is.
const OFF: f64 = 0.015;
/// Points on a floor are nearly in a line if they are this much of its length wide.
const LINE: f64 = 0.15;
/// How near (points) a click is to what it is meant for.
const NEAR: f32 = 12.0;
const GRAB: f32 = 9.0;
/// The accent of what is picked, and of the points.
const PICKED: Color32 = Color32::from_rgb(0xff, 0xb0, 0x3a);
const POINT: Color32 = Color32::from_rgb(0x7f, 0xe0, 0xff);

/// How a thing can stand, in the order and words of the lists.
pub(crate) const STANDS: [(Stands, &str, &str); 4] = [
    (Stands::Faces, "Facing the camera", "At the depth of the nearest point, turned to the camera of this frame"),
    (Stands::Upright, "Upright on the floor", "Its lower edge on the floor. Needs a floor"),
    (Stands::Lies, "Flat on the floor", "Lying on the floor, to be read from where the camera is. Needs a floor"),
    (Stands::Surface, "On the surface there", "On the wall or the table that the points round it make"),
];

fn words(s: Stands) -> &'static str {
    STANDS.iter().find(|o| o.0 == s).map_or("", |o| o.1)
}

/// The panels' state.
#[derive(Default)]
pub struct CameraPanel {
    running: Option<Running>,
    said: Option<Said>,
    /// When Stop was clicked ([`crate::tracking::AFTER_STOP`]).
    stopped: Option<std::time::Instant>,
    options: Options,
    marked: bool,
    /// The group is open: its points are on the monitor.
    pub(crate) open: bool,
    /// The points that are picked, of the camera with this name, and where a box round some began.
    pub(crate) picks: Vec<usize>,
    of: String,
    from: Option<Pos2>,
    /// The next click on the monitor puts this clip in the scene of that camera.
    placing: Option<(ClipId, String)>,
    pub(crate) stands: Option<Stands>,
    drag: Option<Drag>,
    /// What stands somewhere else for now (a drag that goes on).
    preview: Option<(ClipId, Placed)>,
    cache: Option<(ValidProject, (ClipId, Placed), ValidProject)>,
}

/// A point of a scene, for a tool: where on the frame it is, how far ahead of the camera, and where in
/// the scene.
pub(crate) struct Spot {
    pub index: usize,
    pub at: [f64; 2],
    pub away: f64,
    pub scene: V3,
}

impl CameraPanel {
    /// Ends the tracking that goes on.
    pub(crate) fn stop(&mut self) {
        self.running = None;
    }

    /// Nothing of the document that was open.
    pub fn forget(&mut self) {
        *self = CameraPanel { options: self.options, stands: self.stands, ..Default::default() };
    }

    /// Whether the monitor's next click is for this, and no more: Escape.
    pub(crate) fn let_go(&mut self) -> bool {
        self.placing.take().is_some()
    }

    /// Whether Escape would put something away.
    pub(crate) fn in_hand(&self) -> bool {
        self.placing.is_some()
    }
}

/// What is being tracked, and what it was asked for.
struct Running {
    work: Arc<Solving>,
    clip: ClipId,
    name: String,
    names: [Option<String>; 3],
    range: (Time, Time),
    seen: ValidProject,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.work.cancel();
    }
}

struct Said {
    clip: ClipId,
    text: String,
    warn: bool,
}

/// What stands in a scene, being dragged: the point of its plane under the pointer then.
#[derive(Clone, Debug)]
struct Drag {
    clip: ClipId,
    from: V3,
    was: Placed,
    /// A corner: its size changes, not its place.
    size: bool,
}

/// A camera that something can be put in the scene of.
#[derive(Clone, Debug, PartialEq)]
pub struct Choice {
    pub camera: String,
    pub clip: ClipId,
    pub name: String,
}

/// The cameras there are, those nearest in time to clip `id` first; not its own.
pub fn choices(p: &ValidProject, id: &str) -> Vec<Choice> {
    let Some(own) = p.clip(id) else { return Vec::new() };
    let away = |c: &Clip| (c.start - own.end()).max(own.start - c.end()).max(Time::ZERO);
    let mine = own.camera.as_ref().map(|c| c.id.as_str());
    let has = |c: &&Arc<Clip>| c.id != *id && c.camera.as_ref().is_some_and(|k| Some(k.id.as_str()) != mine);
    let mut all: Vec<_> = p.clips.iter().filter(has).collect();
    all.sort_by_key(|c| (away(c), c.start));
    let mut out: Vec<Choice> = Vec::new();
    for c in all {
        let camera = c.camera.as_ref().map(|k| k.id.clone()).unwrap_or_default();
        if !out.iter().any(|o| o.camera == camera) {
            out.push(Choice { camera, clip: c.id.clone(), name: clip_name(p, c) });
        }
    }
    out
}

/// What it means that a shot does not show its focal length.
const UNSEEN: &str = " This shot does not show how long the lens is, so what stands on its floor may lean and depths may be \
    wrong: if you know the focal length, type it in and track again.";

/// Said of a camera that moves where a part of what was followed does not fit: a crowd, leaves, or a bus
/// close by that the camera was mistaken for. No measure tells these apart, so this is no warning. (Measured:
/// cameras mistaken for a bus or a car fit 48 to 91 %, and so do about half of the right ones in films.)
const SOME: &str = " The rest moves by itself. Small things, a crowd or leaves do no harm. If something large goes \
    past close to the lens, this camera may be wrong: look whether things stay where you put them; if not, type in \
    the lens or cover what moves with masks, and track again.";

/// Asked of a camera that moves and zooms at once: one that was mistaken for a bus does, and may fit all but
/// a few points then.
const ZOOMED: &str = " It was found to zoom while it moves. If it did not, something large went past and this camera is \
    wrong: type in the focal length and track again, or cover what moves with masks first.";

/// Asked where [`Camera::tripod`] is so.
const TRIPOD: &str = " It may also have stood on a tripod and only turned, while something large went past. If so, choose \
    “It only turns” and track again: a floor would lean. If it moved, all is well.";

/// What is known of a camera, in a sentence, and whether that is a warning.
pub fn quality(c: &Camera) -> (String, bool) {
    let shots = c.path.list();
    let mm = |f: f64| f * FILM;
    let (low, high) = shots.iter().fold((f64::MAX, 0.0f64), |(a, b), s| (a.min(s.focal), b.max(s.focal)));
    let focal = match c.zooms {
        Some(true) => format!("zooming from {:.0} to {:.0} mm", mm(low), mm(high)),
        _ => format!("{:.0} mm", mm(low)),
    };
    let focal = match c.lens {
        Some(Lens::File) => format!("{focal} (the file says so, the pictures do not show it)"),
        _ => focal,
    };
    let does = if c.moves() { "it moves" } else { "it only turns" };
    // (Pixels of the file: what shows depends on how large that is seen, so this is generous.)
    let off = c.error > 2.0;
    // Where a third moved by itself, a camera that goes may well have gone along with that. (One that only
    // turns is not taken for less than most of what is seen.)
    let few = c.fits < if c.moves() { 70.0 } else { 50.0 };
    let unseen = c.moves() && c.lens == Some(Lens::Unseen);
    let mut text = format!(
        "{} frames: {does}, {focal}. Its {} points are {:.2} pixels off on average; {:.0} % of what was followed fits.",
        shots.len(),
        c.points.list().len(),
        c.error,
        c.fits,
    );
    if few {
        text += " So much of it moves by itself that this camera may be wrong: look whether things stay where you \
            put them. Leave out what moves with masks, or mark a range where more stands still.";
    } else if off {
        text += " That is only roughly right: things may slide. Mark a range where more stands still, or leave out \
            what moves with masks.";
    } else if c.moves() && c.zooms == Some(true) {
        text += ZOOMED;
    } else if c.moves() && c.fits < 92.0 {
        text += SOME;
    }
    if unseen {
        text += UNSEEN;
    }
    if c.tripod == Some(true) {
        text += TRIPOD;
    }
    (text, few || off || unseen)
}

fn names_of(m: &Media) -> [Option<String>; 3] {
    [m.original_src.clone(), m.path.clone(), Some(m.src.clone())]
}

impl Running {
    /// Why this is no longer what was asked for, in `p`.
    fn ended_by(&self, p: &Project) -> Option<&'static str> {
        if p.clip(&self.clip).is_none() {
            return Some("its clip is gone");
        }
        let Ok((shown, media)) = Shown::of(p, &self.clip) else { return Some("its clip has no picture of a file now") };
        if names_of(media) != self.names {
            return Some("the clip shows another file now");
        }
        (shown.range() != self.range).then_some("the clip shows another part of its file now")
    }
}

/// `p` without what other programs and formats do not know: tracked cameras, things placed in their
/// scenes, and pinned corners. With it, what the report says of each.
pub fn without_scenes((p, mut notes): (ValidProject, Vec<String>)) -> (ValidProject, Vec<String>) {
    fn flat(p: &mut Project, within: &str, notes: &mut Vec<String>) {
        for i in 0..p.clips.len() {
            let c = p.clips[i].clone();
            let pinned = splice_model::pin::is_on(&c);
            if c.camera.is_none() && c.placed.is_none() && !crate::pin_ui::has(&c) {
                continue;
            }
            let name = match &c.title {
                Some(t) if !t.trim().is_empty() => t.lines().next().unwrap_or_default().trim().to_string(),
                _ => p.media_of(&c).map(|m| m.name.clone()).unwrap_or_default(),
            };
            if pinned {
                notes.push(format!(
                    "The corners of “{name}” at {}{within} are pinned: that is not carried, its picture is not bent \
                     there. Export it as a picture to keep it.",
                    p.timecode().label(c.start)
                ));
            }
            if c.placed.is_some() {
                notes.push(format!(
                    "“{name}” at {}{within} stands in a tracked scene: that is not carried, it lies flat on the frame \
                     there. Export it as a picture to keep it.",
                    p.timecode().label(c.start)
                ));
            }
            let mut c = p.clips.make_mut(i);
            (c.camera, c.placed) = (None, None);
            crate::pin_ui::unpin(&mut c);
        }
        for m in p.media.iter_mut().filter(|m| m.nested_project.is_some()) {
            let within = format!(" in {}", m.name);
            if let Some(nest) = Arc::make_mut(m).nested_project.as_deref_mut() {
                flat(nest, &within, notes);
            }
        }
    }
    fn any(p: &Project) -> bool {
        p.clips.iter().any(|c| c.camera.is_some() || c.placed.is_some() || crate::pin_ui::has(c))
            || p.media.iter().filter_map(|m| m.nested_project.as_deref()).any(any)
    }
    if !any(&p) {
        return (p, notes);
    }
    let mut next = p.to_project();
    flat(&mut next, "", &mut notes);
    match ValidProject::check(next) {
        Ok(next) => (next, notes),
        Err(_) => (p, notes),
    }
}

/// A camera as the monitor needs it: the clip it is of, and the time of its file at the playhead.
struct Now {
    clip: ClipId,
    camera: Arc<Camera>,
    time: Time,
}

impl SpliceApp {
    /// The camera with this name at the playhead, as clip `on` that stands in its scene (or is to) has it.
    /// (Off its clip: at the clip's nearest frame.)
    fn camera_now(&self, id: &str, on: &ClipId) -> Option<Now> {
        let p = self.doc.project();
        let frame = p.frame_rate.frame_floor(self.doc.editor.time);
        self.now_of(footage(p, id, p.clip(on).map(|c| &**c), p.frame_rate.frames(frame))?)
    }

    /// Clip `c`'s own camera at the playhead.
    fn now_of(&self, c: &Clip) -> Option<Now> {
        let p = self.doc.project();
        let frame = p.frame_rate.frame_floor(self.doc.editor.time);
        let (shown, _) = Shown::of(p, &c.id).ok()?;
        let (first, stop) = shown.frames;
        let (time, before) = shown.source(frame.clamp(first, (stop - 1).max(first)));
        // (Played backwards, the frame before that time is shown.)
        let time = if before { time - Time::from_micros_approx(4) } else { time };
        Some(Now { clip: c.id.clone(), camera: c.camera.clone()?, time })
    }

    /// Fractions of clip `id`'s picture as the camera took it, on the monitor's `rect`.
    fn footage_map(&self, id: &ClipId, rect: Rect) -> Option<PictureMap> {
        PictureMap::of_file(&self.program.renderer.placement(id)?, rect)
    }

    /// Where a clip is on the frame while it lies flat, fractions: its middle, or the middle of its
    /// lower edge. (Worked out for the playhead's time: a tool moves that with nothing drawn.)
    fn flat_at(&mut self, id: &ClipId, low: bool) -> Result<[f64; 2], String> {
        let time = self.doc.editor.time;
        self.with_pictures(|p, files| rests(p, id, time, files)).map(|[middle, lower]| if low { lower } else { middle })
    }

    /// How the footage lies on the frame at the playhead, with nothing drawn.
    fn footage_now(&mut self, now: &Now) -> Result<Maps, String> {
        let (time, id) = (self.doc.editor.time, now.clip.clone());
        self.with_pictures(|p, files| footage_maps(p, &id, time, files))
    }

    /// The points of clip `id`'s camera at the playhead, for a tool.
    pub(crate) fn scene_points(&mut self, id: &ClipId) -> Result<Vec<Spot>, String> {
        let p = self.doc.project().clone();
        let c = p.clip(id).ok_or("That clip is gone.")?;
        let camera = c.camera.clone().ok_or("The camera of this clip is not tracked: use track_camera first.")?;
        // (Not another copy of the shot.)
        let now = self.now_of(c).ok_or("The clip has no picture of a file now.")?;
        let (on, _) = self.footage_now(&now)?;
        let shot = camera.shot(now.time, false);
        let of = |(index, q): (usize, [f64; 2])| {
            let scene = camera.points.list()[index].at;
            Spot { index, at: on(q), away: dot(sub(scene, shot.at), shot.ahead()), scene }
        };
        Ok(camera.seen(now.time).into_iter().map(of).collect())
    }

    /// A place of the frame in the picture of the footage with this camera, at the playhead, for clip `on`.
    pub(crate) fn footage_place(&mut self, camera: &str, on: &ClipId, at: [f64; 2]) -> Result<[f64; 2], String> {
        let now = self.camera_now(camera, on).ok_or("That scene is gone.")?;
        Ok(self.footage_now(&now)?.1(at))
    }

    /// How something stands there if nobody says.
    pub(crate) fn usual_stands(&self, camera: &str, on: &ClipId) -> Stands {
        let floor = self.camera_now(camera, on).is_some_and(|n| n.camera.floor == Some(true));
        if floor { Stands::Upright } else { Stands::Faces }
    }

    /// Runs one of the commands.
    pub(crate) fn camera_edit(&mut self, e: CameraEdit) -> Result<(), String> {
        let edit = |app: &mut SpliceApp, id: &ClipId, f: &dyn Fn(&mut Clip)| {
            app.edit(|p, ctx, _| crate::grade::edit_clip(p, id, ctx, f)).map(|_| ())
        };
        match e {
            CameraEdit::Track { clip, options, marked } => self.camera_start(clip, options, marked)?,
            CameraEdit::Stop => {
                self.camera.stopped = Some(std::time::Instant::now());
                if let Some(r) = self.camera.running.take() {
                    self.notify(format!("Stopped tracking the camera of {}: nothing was changed.", r.name));
                }
            }
            CameraEdit::Moved(clip) => edit(self, &clip, &|c| {
                if let Some(k) = c.camera.as_mut() {
                    Arc::make_mut(k).tripod = None;
                }
            })?,
            CameraEdit::Delete(clip) => {
                let had = self.doc.project().clip(&clip).and_then(|c| c.camera.as_ref()).map(|c| c.id.clone());
                let had = had.ok_or("This clip's camera is not tracked.")?;
                edit(self, &clip, &|c| c.camera = None)?;
                self.camera.said = None;
                self.say_flat(&had);
            }
            CameraEdit::Floor { clip, picks, origin } => {
                self.edit(|p, ctx: Ctx, _| set_floor(p, &clip, &picks, origin, ctx))?;
                self.camera.picks.clear();
                self.notify(match picks.is_empty() {
                    true => "The scene's middle is at that point.".to_string(),
                    false => self.said_of_floor(&clip, &picks),
                });
            }
            CameraEdit::Place { clip, camera, at, stands } => self.stand_there(&clip, &camera, at, stands)?,
            CameraEdit::Set(clip, placed) => edit(self, &clip, &|c| c.placed = Some((*placed).clone()))?,
            CameraEdit::Take(clip) => edit(self, &clip, &|c| c.placed = None)?,
        }
        self.inspector.clip = None;
        Ok(())
    }

    /// Through how many points the floor just chosen goes, and how many of the picks lie off it.
    fn said_of_floor(&self, clip: &ClipId, picks: &[usize]) -> String {
        let camera = self.doc.project().clip(clip).and_then(|c| c.camera.as_ref());
        let unseen = camera.filter(|c| c.lens == Some(Lens::Unseen)).map_or("", |_| UNSEEN);
        let tripod = camera.filter(|c| c.tripod == Some(true)).map_or("", |_| TRIPOD);
        self.floor_said(clip, picks) + unseen + tripod
    }

    fn floor_said(&self, clip: &ClipId, picks: &[usize]) -> String {
        let said = format!("The floor goes through {} points.", picks.len());
        let camera = self.doc.project().clip(clip).and_then(|c| c.camera.clone());
        let Some((camera, first)) = camera.as_ref().and_then(|c| Some((c, c.path.list().first()?))) else {
            return said;
        };
        let on: Vec<V3> = picks.iter().filter_map(|i| Some(camera.points.list().get(*i)?.at)).collect();
        if on.len() < 3 {
            return said;
        }
        // (By how far away they are: that is what is seen of it.)
        let off = on.iter().filter(|p| p[1].abs() > OFF * length(sub(**p, first.at))).count();
        // How wide they are spread the way they are spread least on it, beside the other way.
        let middle = times(on.iter().copied().fold([0.0; 3], add), 1.0 / on.len() as f64);
        let sum = |f: &dyn Fn(V3) -> f64| on.iter().map(|p| f(sub(*p, middle))).sum::<f64>();
        let (xx, zz, xz) = (sum(&|d| d[0] * d[0]), sum(&|d| d[2] * d[2]), sum(&|d| d[0] * d[2]));
        let root = ((xx - zz).powi(2) / 4.0 + xz * xz).sqrt();
        let narrow = ((xx + zz) / 2.0 - root).max(0.0) < (LINE * LINE) * ((xx + zz) / 2.0 + root);
        if narrow {
            return format!(
                "{said} They are nearly in a line, so how it slopes is not sure: add some beside that line."
            );
        }
        match off {
            0 => said,
            n => format!(
                "The floor goes through {} points, but {n} of them {} above or below it. If what stands on it leans, \
                 choose others, spread over the floor.",
                picks.len(),
                if n == 1 { "lies" } else { "lie" }
            ),
        }
    }

    /// Says how many things stand in a scene that is gone.
    fn say_flat(&mut self, camera: &str) -> Option<String> {
        let p = self.doc.project();
        if footage(p, camera, None, Time::ZERO).is_some() {
            return None;
        }
        let n = p.clips.iter().filter(|c| c.placed.as_ref().is_some_and(|s| s.camera == camera)).count();
        let text = match n {
            0 => return None,
            1 => "What stood in its old scene lies flat now: place it again.".to_string(),
            n => format!("The {n} clips that stood in its old scene lie flat now: place them again."),
        };
        self.notify(text.clone());
        Some(text)
    }

    fn stand_there(&mut self, id: &ClipId, camera: &str, at: Option<[f64; 2]>, stands: Stands) -> Result<(), String> {
        let p = self.doc.project().clone();
        let c = p.clip(id).ok_or("That clip is gone.")?;
        if let Some(why) = model::why_not(&p, c) {
            return Err(why.into());
        }
        let gone = "That scene is gone: its clip, or the camera tracked in it.";
        let now = self.camera_now(camera, id).ok_or(gone)?;
        let shows = c.camera.as_ref().is_some_and(|k| k.id == camera);
        if shows {
            return Err("This clip shows that scene itself: it cannot stand in it.".into());
        }
        let own = |k: &str| p.clips.iter().any(|o| o.placed.as_ref().is_some_and(|s| s.camera == k));
        let on = p.clip(&now.clip);
        if on.is_some_and(|f| splice_model::pin::is_on(f)) {
            return Err("The corners of that footage are pinned: what stood in its scene would not go along with \
                        that. Take the corner pin off it first."
                .into());
        }
        if on.is_some_and(|f| f.placed.is_some()) || c.camera.as_ref().is_some_and(|k| own(&k.id)) {
            return Err("A scene cannot stand in another scene.".into());
        }
        let was = c.placed.as_ref().filter(|s| s.camera == camera);
        let anchor = self.flat_at(id, stands == Stands::Upright)?;
        let at = match (at, was) {
            (Some(at), _) => at,
            (None, Some(s)) => {
                let seen = now.camera.shot(now.time, false).sees(s.position, now.camera.bend, now.camera.aspect);
                seen.ok_or("It is behind the camera at this frame: go to one where it is seen.")?.0
            }
            (None, None) => self.footage_now(&now)?.1(anchor),
        };
        let mut placed = now.camera.place(now.time, at, stands, anchor)?;
        if let Some(s) = was {
            // (It keeps the size it was given there.)
            placed.size = s.size;
        }
        self.camera.placing = None;
        self.edit(|p, ctx, _| {
            crate::grade::edit_clip(p, id, ctx, |c| {
                c.placed = Some(placed);
                // (One or the other takes it along.)
                c.follow = None;
            })
        })?;
        self.notify("It stands in the scene: drag it, or one of its corners, on the program monitor.");
        Ok(())
    }

    fn camera_start(&mut self, id: ClipId, options: Options, marked: bool) -> Result<(), String> {
        if self.camera.running.is_some() {
            return Err("A camera is being tracked already: stop that first.".into());
        }
        let p = self.doc.project().clone();
        let clip = p.clip(&id).cloned().ok_or("That clip is gone.")?;
        if p.track_locked(&clip.kind, clip.track) {
            return Err(format!("Unlock {} track {} before editing.", clip.kind.as_str(), clip.track.index()));
        }
        let (shown, media) = Shown::of(&p, &id)?;
        let within = p.marks.as_ref().filter(|_| marked).map(|m| crate::tracking::marked(&p, m));
        let job = engine::prepare(&p, &id, options, within)?.with_maps(self.shared_maps());
        let file = self.resolve_media(media).ok_or_else(|| format!("{} is offline: relink it first.", media.name))?;
        if file.proxy {
            return Err(format!(
                "The original of {} is not here, only its proxy: tracking needs the original's pictures.",
                media.name
            ));
        }
        self.camera.running = Some(Running {
            work: Solving::start(job, file.path)?,
            name: clip_name(&p, &clip),
            names: names_of(media),
            range: shown.range(),
            seen: p.clone(),
            clip: id,
        });
        self.camera.said = None;
        Ok(())
    }

    /// Whether a camera is being tracked, and how far that is (0 to 1).
    pub fn camera_progress(&self) -> Option<f32> {
        self.camera.running.as_ref().map(|r| r.work.progress())
    }

    /// Each frame, before the panels: ends what the project no longer wants, and takes a result in.
    pub(crate) fn take_camera(&mut self, ctx: &egui::Context) {
        if self.camera.running.is_none() || self.agent.measuring(crate::agent::tools::Measure::Camera) {
            return;
        }
        ctx.request_repaint_after(std::time::Duration::from_millis(100));
        // (A drag holds a clip as it was.)
        if ctx.input(|i| i.pointer.any_down()) || !self.pending.is_empty() {
            return;
        }
        match self.take_camera_track() {
            Some(Ok(said)) => self.notify(said),
            Some(Err(e)) => self.notify_failure(e),
            None => {}
        }
    }

    /// What came of it, once it is done.
    pub(crate) fn take_camera_track(&mut self) -> Option<Result<String, String>> {
        let r = self.camera.running.as_mut()?;
        let p = self.doc.project();
        if !ValidProject::ptr_eq(&r.seen, p) {
            r.seen = p.clone();
            if let Some(why) = r.ended_by(p) {
                let text = format!("Tracking the camera of {} was stopped: {why}.", r.name);
                self.camera.running = None;
                return Some(Err(text));
            }
        }
        let result = r.work.take()?;
        let r = self.camera.running.take()?;
        let done = result.and_then(|camera| {
            let (mut text, warn) = quality(&camera);
            let camera = Arc::new(camera);
            let had = self.doc.project().clip(&r.clip).and_then(|c| c.camera.as_ref()).map(|c| c.id.clone());
            self.edit(|p, ctx, _| crate::grade::edit_clip(p, &r.clip, ctx, |c| c.camera = Some(camera)))?;
            if let Some(more) = had.and_then(|had| self.say_flat(&had)) {
                text = format!("{text} {more}");
            }
            Ok((text, warn))
        });
        let (text, warn) = match &done {
            Ok((text, warn)) => (text.clone(), *warn),
            Err(e) => (e.clone(), true),
        };
        self.camera.said = Some(Said { clip: r.clip.clone(), text, warn });
        Some(done.map(|(text, _)| format!("Camera tracked, {text}")))
    }

    /// `shown` with what is dragged in a scene where it is.
    pub(crate) fn camera_shown(&mut self, shown: ValidProject) -> ValidProject {
        let Some(now) = self.camera.preview.clone() else {
            self.camera.cache = None;
            return shown;
        };
        if let Some((base, was, made)) = &self.camera.cache
            && ValidProject::ptr_eq(base, &shown)
            && *was == now
        {
            return made.clone();
        }
        let ctx = Ctx { time: self.doc.editor.time, selected: None, linking: false, block: None };
        let made = crate::grade::edit_clip(&shown, &now.0, ctx, |c| c.placed = Some(now.1.clone()));
        let made = made.ok().flatten().unwrap_or_else(|| shown.clone());
        self.camera.cache = Some((shown, now, made.clone()));
        made
    }

    // ------------------------------------------------------------------------------ panels

    /// The effect controls' group for a clip's camera.
    pub(crate) fn camera_ui(&mut self, ui: &mut Ui, clip: &Clip) {
        let p = self.doc.project().clone();
        let badge = clip.camera.as_ref().map(|_| "tracked".to_string());
        let muted = |t: String| egui::Label::new(RichText::new(t).small().color(theme::MUTED)).wrap();
        let warn = |t: String| egui::Label::new(RichText::new(t).small().color(theme::WARN)).wrap();
        let mut edits = Vec::new();
        self.camera.open = Self::group(ui, "3D camera", badge, false, |ui| {
            if let Some(r) = &self.camera.running {
                let share = r.work.progress();
                let other = if r.clip == clip.id { "" } else { " of another clip" };
                ui.add(
                    egui::ProgressBar::new(share).text(format!("Tracking the camera{other}… {:.0} %", share * 100.0)),
                );
                if ui.button("Stop").on_hover_text("Nothing is changed").clicked() {
                    edits.push(CameraEdit::Stop);
                }
            } else if let Err(why) = Shown::of(&p, &clip.id) {
                ui.add(muted(why));
                return;
            } else {
                self.camera_options(ui, &p, clip, &mut edits);
            }
            if let Some(s) =
                self.camera.said.as_ref().filter(|s| s.clip == clip.id && (s.warn || clip.camera.is_none()))
            {
                ui.add(if s.warn { warn(s.text.clone()) } else { muted(s.text.clone()) });
            }
            let Some(camera) = &clip.camera else {
                ui.add(muted(
                    "Finds out how the camera moved, so that titles and pictures can stand in the scene. The camera \
                     has to walk, drive or slide past things that stand still."
                        .into(),
                ));
                return;
            };
            let (text, rough) = quality(camera);
            if !self.camera.said.as_ref().is_some_and(|s| s.clip == clip.id && s.text == text) {
                ui.add(if rough { warn(text) } else { muted(text) });
            }
            if camera.tripod == Some(true) && self.camera.running.is_none() {
                ui.horizontal_wrapped(|ui| {
                    let tip = "It stood on a tripod: it is tracked again as one that only turns";
                    if ui.button("It only turned").on_hover_text(tip).clicked() {
                        let CameraPanel { options, marked, .. } = &mut *self.camera;
                        options.movement = Movement::Turns;
                        let (options, marked) = (*options, *marked);
                        edits.push(CameraEdit::Track { clip: clip.id.clone(), options, marked });
                    }
                    let tip = "The camera that was found stays, and this is not asked again";
                    if ui.button("It moved").on_hover_text(tip).clicked() {
                        edits.push(CameraEdit::Moved(clip.id.clone()));
                    }
                });
            }
            let mut notices = self.program.renderer.notices().iter().filter(|n| n.clip.as_ref() == Some(&clip.id));
            if notices.clone().any(|n| n.to_string().contains(splice_engine::camera::LAY)) {
                ui.add(warn("It was tracked while the film lay on its side: track it again.".into()));
            }
            if notices.any(|n| n.to_string().contains(OTHER_FILE)) {
                ui.add(warn("The clip shows another file than the one it was tracked in: track it again.".into()));
            }
            ui.separator();
            self.floor_ui(ui, clip, camera, &mut edits);
        });
        self.pending.extend(edits.into_iter().map(Command::Camera));
    }

    /// The button that tracks, and what the user knows of the shot.
    fn camera_options(&mut self, ui: &mut Ui, p: &Project, clip: &Clip, edits: &mut Vec<CameraEdit>) {
        let CameraPanel { options, marked, .. } = &mut *self.camera;
        ui.horizontal_wrapped(|ui| {
            let l = ui.label("Movement");
            let names = [
                (Movement::Any, "Find out"),
                (Movement::Moves, "It goes somewhere"),
                (Movement::Turns, "It only turns (tripod)"),
            ];
            let now = names.iter().find(|n| n.0 == options.movement).map_or("", |n| n.1);
            let r = egui::ComboBox::from_id_salt("camera-movement").selected_text(now).show_ui(ui, |ui| {
                for (m, name) in names {
                    ui.selectable_value(&mut options.movement, m, name);
                }
            });
            r.response.labelled_by(l.id);
        });
        ui.horizontal_wrapped(|ui| {
            let mut known = options.focal.is_some();
            let tip = "Of the lens, as on a camera with a 36 mm wide picture. Not needed; it helps where the camera hardly turns";
            if ui.checkbox(&mut known, "Focal length known").on_hover_text(tip).changed() {
                options.focal = known.then_some(35.0);
            }
            if let Some(f) = &mut options.focal {
                ui.add(egui::DragValue::new(f).range(8.0..=2000.0).by_hand(ui, " mm").speed(0.5));
            }
        });
        let masks = clip.effects.iter().filter_map(|e| e.masks.as_ref()).flatten();
        if masks.count() > 0 {
            ui.checkbox(&mut options.outside_masks, "Leave out what is in the masks").on_hover_text(
                "For people and cars that move by themselves. Masks that are switched off count too: one that is only \
                 for this need not cut the picture",
            );
        } else {
            options.outside_masks = false;
        }
        if p.marks.as_ref().is_some_and(|m| m.mark_in.is_some() || m.mark_out.is_some()) {
            ui.checkbox(marked, "Only between In and Out");
        } else {
            *marked = false;
        }
        let (options, marked) = (*options, *marked);
        let left = self.camera.stopped.and_then(|t| crate::tracking::AFTER_STOP.checked_sub(t.elapsed()));
        ui.horizontal_wrapped(|ui| {
            if let Some(left) = left {
                ui.ctx().request_repaint_after(left);
                ui.disable();
            }
            let again = clip.camera.is_some();
            if ui.button(if again { "Track again" } else { "Track camera" }).clicked() {
                edits.push(CameraEdit::Track { clip: clip.id.clone(), options, marked });
            }
            let tip = "What stands in its scene lies flat then";
            if again && ui.button("Delete camera").on_hover_text(tip).clicked() {
                edits.push(CameraEdit::Delete(clip.id.clone()));
            }
        });
    }

    fn floor_ui(&mut self, ui: &mut Ui, clip: &Clip, camera: &Camera, edits: &mut Vec<CameraEdit>) {
        self.keep_picks(&camera.id);
        let muted = |t: &str| egui::Label::new(RichText::new(t).small().color(theme::MUTED)).wrap();
        if !camera.moves() {
            ui.add(muted("From a turning camera nothing says how far things are: put them in facing the camera."));
            return;
        }
        let n = self.camera.picks.len();
        ui.horizontal_wrapped(|ui| {
            ui.label(if camera.floor == Some(true) { "Floor: chosen" } else { "Floor: not chosen" });
            ui.label(RichText::new(format!("{n} points picked")).small().color(theme::MUTED));
        });
        ui.horizontal_wrapped(|ui| {
            let (id, picks) = (clip.id.clone(), self.camera.picks.clone());
            let tip = "The picked points lie on it. Three or more, not in a line; more are better";
            if ui.add_enabled(n >= 3, egui::Button::new("Make floor")).on_hover_text(tip).clicked() {
                edits.push(CameraEdit::Floor { clip: id.clone(), picks: picks.clone(), origin: None });
            }
            let tip = "0, 0, 0 of the scene is at the one point that is picked";
            if ui.add_enabled(n == 1, egui::Button::new("Make middle")).on_hover_text(tip).clicked() {
                edits.push(CameraEdit::Floor { clip: id, picks: Vec::new(), origin: picks.first().copied() });
            }
            if ui.add_enabled(n > 0, egui::Button::new("Clear picks")).clicked() {
                self.camera.picks.clear();
            }
        });
        ui.add(muted("Click points on the monitor that lie on the floor, or draw a box round them."));
    }

    /// Picks are of one camera.
    fn keep_picks(&mut self, camera: &str) {
        if self.camera.of != camera {
            self.camera.of = camera.to_string();
            self.camera.picks.clear();
        }
    }

    /// The inspector's row that puts clip `id` in a scene.
    pub(crate) fn scene_ui(&mut self, ui: &mut Ui, id: &ClipId) {
        let p = self.doc.project().clone();
        let Some(c) = p.clip(id) else { return };
        if model::why_not(&p, c).is_some() {
            return;
        }
        let list = choices(&p, id);
        if list.is_empty() && c.placed.is_none() {
            if c.kind == ClipKind::Title {
                let tip = "Select the footage and choose 3D camera, Track camera in the effect controls; then this can stand in its scene";
                ui.label(RichText::new("Scene: no camera is tracked").small().color(theme::MUTED)).on_hover_text(tip);
            }
            return;
        }
        let now = c.placed.clone();
        let mut edits = Vec::new();
        ui.push_id("scene", |ui| {
            ui.horizontal_wrapped(|ui| {
                let l = ui.label("Scene");
                let going = self.camera.placing.as_ref().filter(|w| w.0 == *id).map(|w| &w.1);
                let at = going.or(now.as_ref().map(|s| &s.camera)).map(|k| list.iter().find(|o| o.camera == *k));
                let text = match at {
                    None => "Not in a scene",
                    Some(None) => "A scene that is gone",
                    Some(Some(o)) => &o.name,
                };
                let box_ = egui::ComboBox::from_id_salt("scene-of").selected_text(text).width(170.0).truncate();
                let r = box_.show_ui(ui, |ui| {
                    if ui.selectable_label(now.is_none(), "Not in a scene").clicked() && now.is_some() {
                        edits.push(CameraEdit::Take(id.clone()));
                    }
                    for o in &list {
                        let on = now.as_ref().is_some_and(|s| s.camera == o.camera);
                        if ui.selectable_label(on, &o.name).clicked() && !on {
                            self.camera.placing = Some((id.clone(), o.camera.clone()));
                        }
                    }
                });
                r.response.labelled_by(l.id).on_hover_text(
                    "Put it in the scene of a clip whose camera is tracked: it stays where it is while the camera moves",
                );
            });
            let camera = self.camera.placing.as_ref().filter(|w| w.0 == *id).map(|w| w.1.clone());
            let placing = camera.is_some();
            let Some(camera) = camera.or(now.as_ref().map(|s| s.camera.clone())) else { return };
            let on = p.clip(id).map(|c| &**c);
            let footage = footage(&p, &camera, on, self.doc.editor.time);
            let Some(footage) = footage.and_then(|f| f.camera.clone()) else {
                ui.label(RichText::new("It lies flat: the clip or its camera is gone.").small().color(theme::WARN));
                return;
            };
            let stands = self.stands_for(&footage);
            ui.horizontal_wrapped(|ui| {
                let l = ui.label("Stands");
                let mut to = stands;
                let r = egui::ComboBox::from_id_salt("scene-stands").selected_text(words(stands)).show_ui(ui, |ui| {
                    for (s, name, tip) in STANDS {
                        ui.selectable_value(&mut to, s, name).on_hover_text(tip);
                    }
                });
                r.response.labelled_by(l.id);
                if to != stands {
                    self.camera.stands = Some(to);
                    if !placing {
                        let camera = camera.clone();
                        edits.push(CameraEdit::Place { clip: id.clone(), camera, at: None, stands: to });
                    }
                }
                if placing {
                    if ui.button("Cancel").clicked() {
                        self.camera.placing = None;
                    }
                } else if ui.button("Click a place").on_hover_text("The next click on the monitor puts it there").clicked()
                {
                    self.camera.placing = Some((id.clone(), camera.clone()));
                }
            });
            if placing {
                ui.label(RichText::new("Click on the monitor where it is to stand.").small().color(theme::ACCENT));
                return;
            }
            if let Some(s) = &now {
                self.placed_rows(ui, id, s, &mut edits);
            }
        });
        self.pending.extend(edits.into_iter().map(Command::Camera));
    }

    /// How the next thing stands: as was chosen last, else upright where there is a floor.
    fn stands_for(&self, camera: &Camera) -> Stands {
        let floor = camera.floor == Some(true);
        match self.camera.stands {
            Some(s) if floor || !matches!(s, Stands::Upright | Stands::Lies) => s,
            _ if floor => Stands::Upright,
            _ => Stands::Faces,
        }
    }

    fn placed_rows(&mut self, ui: &mut Ui, id: &ClipId, now: &Placed, edits: &mut Vec<CameraEdit>) {
        let mut s = self.camera.preview.as_ref().filter(|w| w.0 == *id).map_or_else(|| now.clone(), |w| w.1.clone());
        let was = s.clone();
        let (mut live, mut done) = (false, false);
        let step = now.size / 200.0;
        egui::Grid::new("scene-numbers").num_columns(4).show(ui, |ui| {
            let mut value = |ui: &mut Ui, v: &mut f64, range: (f64, f64), speed: f64, unit, name: &str| {
                let r = ui.add(
                    egui::DragValue::new(v).range(range.0..=range.1).max_decimals(3).by_hand(ui, unit).speed(speed),
                );
                r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::SpinButton, true, name));
                live |= r.changed();
                done |= r.drag_stopped() || r.lost_focus() || (r.changed() && !r.dragged() && !r.has_focus());
            };
            for (label, list, range, speed, unit) in [
                ("In the scene", &mut s.position, (-model::FAR, model::FAR), step, ""),
                ("Turned", &mut s.rotation, (-3600.0, 3600.0), 0.5, "°"),
            ] {
                ui.label(label);
                for (axis, v) in ["across", "down", "away"].iter().zip(list) {
                    value(ui, v, range, speed, unit, &format!("{label}, {axis}"));
                }
                ui.end_row();
            }
            ui.label("Width there");
            value(ui, &mut s.size, SIZES, step, "", "Width of its frame there");
            ui.end_row();
        });
        if live && s != was {
            self.camera.preview = Some((id.clone(), s.clone()));
        }
        if done {
            self.camera.preview = None;
            if s != *now {
                edits.push(CameraEdit::Set(id.clone(), Box::new(s)));
            }
        }
    }

    /// The timeline menu's entry: the scenes to stand in.
    pub(crate) fn scene_section(&mut self, ui: &mut Ui, target: &crate::clip_menu::MenuTarget) {
        let Some(id) = &target.clip else { return };
        let p = self.doc.project().clone();
        let Some(c) = p.clip(id).filter(|c| model::why_not(&p, c).is_none()) else { return };
        let list = choices(&p, id);
        if list.is_empty() && c.placed.is_none() {
            return;
        }
        ui.menu_button("Place in the scene", |ui| {
            for o in &list {
                let on = c.placed.as_ref().is_some_and(|s| s.camera == o.camera);
                if ui.selectable_label(on, &o.name).clicked() {
                    ui.close();
                    self.pending.push(Command::Select(vec![id.clone()], SelectMode::Replace));
                    self.camera.placing = Some((id.clone(), o.camera.clone()));
                    self.notify("Click on the program monitor where it is to stand.");
                }
            }
            if c.placed.is_some() {
                ui.separator();
                if ui.button("Take out of the scene").clicked() {
                    ui.close();
                    self.pending.push(Command::Camera(CameraEdit::Take(id.clone())));
                }
            }
        });
    }

    // ----------------------------------------------------------------------------- monitor

    /// Whether the monitor's clicks are for a place in a scene or a camera's points.
    pub(crate) fn camera_on_monitor(&self) -> bool {
        self.camera.placing.is_some() || self.points_clip().is_some()
    }

    /// The clip whose points are on the monitor: its group is open and the playhead is on it.
    fn points_clip(&self) -> Option<Arc<Clip>> {
        let tab = crate::app::Tab::Effects;
        if !self.camera.open || !(self.visible.contains(&tab) || self.visible_before.contains(&tab)) {
            return None;
        }
        self.effects_clip().filter(|c| c.camera.is_some() && self.playhead_over(c))
    }

    /// Where the points of the camera on the monitor are (tests, and the overlay).
    pub fn camera_points(&self) -> Vec<(usize, Pos2)> {
        let now = match &self.camera.placing {
            Some((id, camera)) => self.camera_now(camera, id),
            // (Its own, not those of another copy of the shot.)
            None => self.points_clip().and_then(|c| self.now_of(&c)),
        };
        let Some((now, rect)) = now.zip(self.program_rect) else {
            return Vec::new();
        };
        let Some(map) = self.footage_map(&now.clip, rect) else { return Vec::new() };
        now.camera.seen(now.time).into_iter().map(|(i, [u, v])| (i, map.screen(u, v))).collect()
    }

    /// Where clip `id`'s picture (a title's letters) is seen on the monitor: its corners.
    pub fn placed_corners(&self, id: &ClipId) -> Option<[Pos2; 4]> {
        corners(&self.program.renderer.placement(id)?, self.program_rect?)
    }

    /// The monitor's hook: points to pick, a place to click, and what stands in a scene to move.
    pub(crate) fn camera_overlay(&mut self, ui: &mut Ui, rect: Rect) {
        let busy = self.transport.rate != 0.0
            || self.effects.picking
            || self.mask_handles().is_some()
            || self.secondaries_on_monitor()
            || self.raw_picking().is_some()
            || (!self.camera_on_monitor() && self.pin_on_monitor());
        if busy {
            (self.camera.drag, self.camera.from) = (None, None);
            return;
        }
        if self.camera.placing.is_some() {
            self.camera.drag = None;
            self.place_by_click(ui, rect);
        } else if let Some(c) = self.points_clip() {
            self.camera.drag = None;
            if let Some(camera) = &c.camera {
                self.keep_picks(&camera.id);
            }
            self.pick_points(ui, rect);
        } else {
            self.move_placed(ui, rect);
        }
    }

    fn draw_points(&self, ui: &Ui, rect: Rect, points: &[(usize, Pos2)]) {
        let painter = ui.painter_at(rect);
        for (i, at) in points {
            let on = self.camera.picks.contains(i);
            painter.circle(
                *at,
                if on { 5.0 } else { 2.5 },
                if on { PICKED } else { POINT },
                Stroke::new(1.0, Color32::from_black_alpha(190)),
            );
        }
    }

    fn pick_points(&mut self, ui: &mut Ui, rect: Rect) {
        let r = ui.interact(rect, egui::Id::unique("camera-points"), Sense::click_and_drag());
        let points = self.camera_points();
        self.draw_points(ui, rect, &points);
        if r.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
        }
        let Some(p) = r.interact_pointer_pos().or_else(|| ui.ctx().pointer_latest_pos()) else { return };
        if r.clicked() {
            let near = points.iter().map(|(i, at)| (at.distance(p), *i)).min_by(|a, b| a.0.total_cmp(&b.0));
            if let Some((_, i)) = near.filter(|n| n.0 <= NEAR) {
                match self.camera.picks.iter().position(|k| *k == i) {
                    Some(at) => drop(self.camera.picks.remove(at)),
                    None => self.camera.picks.push(i),
                }
            }
        }
        if r.drag_started() {
            self.camera.from = ui.input(|i| i.pointer.press_origin()).or(Some(p));
        }
        let Some(from) = self.camera.from else { return };
        let area = Rect::from_two_pos(from, p);
        ui.painter_at(rect).rect_stroke(area, 0.0, Stroke::new(1.0, PICKED), egui::StrokeKind::Inside);
        if r.drag_stopped() || !r.dragged() {
            self.camera.from = None;
            for (i, at) in points {
                if area.contains(at) && !self.camera.picks.contains(&i) {
                    self.camera.picks.push(i);
                }
            }
        }
    }

    fn place_by_click(&mut self, ui: &mut Ui, rect: Rect) {
        let Some((id, camera)) = self.camera.placing.clone() else { return };
        let r = ui.interact(rect, egui::Id::unique("camera-place"), Sense::click());
        let now = self.camera_now(&camera, &id).filter(|_| self.doc.project().clip(&id).is_some());
        let Some(now) = now else {
            self.camera.placing = None;
            return;
        };
        let Some(map) = self.footage_map(&now.clip, rect) else {
            let why = "The clip with this scene is not on the monitor here: go to a frame that shows it.";
            crate::notices::over_picture(ui, rect, why);
            return;
        };
        self.draw_points(ui, rect, &self.camera_points());
        let stands = self.stands_for(&now.camera);
        let Some(p) = r.hover_pos().or(r.interact_pointer_pos()) else { return };
        ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
        let (u, v) = map.picture(p);
        // How it would stand there, before the click.
        match now.camera.place(now.time, [u, v], stands, [0.5; 2]) {
            Ok(s) => {
                let shot = now.camera.shot(now.time, false);
                let [x, y, _] = transposed(&turned(s.rotation)).map(|a| times(a, s.size * 0.06));
                let up = if stands == Stands::Upright { times(y, -1.0) } else { [0.0; 3] };
                let at = [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)].map(|(a, b)| {
                    let to = add(add(add(s.position, up), times(x, a)), times(y, b));
                    let (q, _) = shot.sees(to, now.camera.bend, now.camera.aspect)?;
                    Some(map.screen(q[0], q[1]))
                });
                if let [Some(a), Some(b), Some(c), Some(d)] = at {
                    let line = Stroke::new(1.5, PICKED);
                    ui.painter_at(rect).add(egui::Shape::convex_polygon(
                        vec![a, b, c, d],
                        PICKED.gamma_multiply(0.25),
                        line,
                    ));
                }
            }
            Err(why) => {
                r.clone().on_hover_text_at_pointer(why);
            }
        }
        if r.clicked() {
            let at = Some([u, v]);
            self.pending.push(Command::Camera(CameraEdit::Place { clip: id, camera, at, stands }));
        }
    }

    /// What stands in a scene under `at`: the topmost title, or the picture that is selected; and
    /// whether that is one of its corners.
    fn placed_at(&self, at: Pos2) -> Option<(ClipId, [Pos2; 4], bool)> {
        let p = self.doc.project();
        let own = |c: &&Arc<Clip>| {
            c.placed.is_some() && self.playhead_over(c) && (c.kind == ClipKind::Title || self.selection.contains(&c.id))
        };
        let hit = p.clips.iter().filter(own).filter_map(|c| {
            let q = self.placed_corners(&c.id)?;
            let corner = self.selection.contains(&c.id) && q.iter().any(|k| k.distance(at) <= GRAB);
            (corner || inside(&q, at)).then_some((corner, c.track.index(), c.id.clone(), q))
        });
        hit.max_by_key(|h| (h.0, h.1)).map(|(corner, _, id, q)| (id, q, corner))
    }

    fn move_placed(&mut self, ui: &mut Ui, rect: Rect) {
        let hover = ui.input(|i| i.pointer.press_origin().or(i.pointer.latest_pos())).filter(|p| rect.contains(*p));
        let over = hover.and_then(|p| self.placed_at(p));
        let line = |ui: &Ui, q: [Pos2; 4], strong: bool, knobs: bool| {
            let painter = ui.painter_at(rect);
            let line = Stroke::new(1.0, theme::ACCENT.gamma_multiply(if strong { 1.0 } else { 0.6 }));
            painter.add(egui::Shape::closed_line(q.to_vec(), line));
            for k in q.iter().filter(|_| knobs) {
                painter.rect_filled(Rect::from_center_size(*k, vec2(7.0, 7.0)), 0.0, theme::ACCENT);
            }
        };
        let own = self
            .primary_clip()
            .filter(|id| self.doc.project().clip(id).is_some_and(|c| c.placed.is_some() && self.playhead_over(c)));
        if let Some(q) = own.as_ref().and_then(|id| self.placed_corners(id)) {
            line(ui, q, true, true);
        }
        if self.camera.drag.is_none() && over.is_none() {
            return;
        }
        let r = ui.interact(rect, egui::Id::unique("camera-placed"), Sense::click_and_drag());
        if self.camera.drag.is_none() && !r.hovered() && !r.drag_started() {
            return;
        }
        let sizes = self.camera.drag.as_ref().map_or(over.as_ref().is_some_and(|o| o.2), |d| d.size);
        ui.ctx().set_cursor_icon(if sizes { egui::CursorIcon::ResizeNwSe } else { egui::CursorIcon::Move });
        if let Some((id, q, _)) = &over
            && own.as_ref() != Some(id)
        {
            line(ui, *q, false, false);
        }
        // The point of its plane that a place on the monitor shows.
        let on = |app: &SpliceApp, id: &ClipId, s: &Placed, p: Pos2| {
            let now = app.camera_now(&s.camera, id)?;
            let (u, v) = app.footage_map(&now.clip, rect)?.picture(p);
            now.camera.on_plane(now.camera.shot(now.time, false), s, [u, v])
        };
        if (r.clicked() || r.drag_started())
            && let Some(from) = ui.input(|i| i.pointer.press_origin()).or(r.interact_pointer_pos())
            && let Some((id, _, size)) = self.placed_at(from)
        {
            self.focus = crate::app::Focus::Program;
            if !self.selection.contains(&id) || self.selection.len() > 1 {
                self.pending.push(Command::Select(vec![id.clone()], SelectMode::Replace));
            }
            let was = self.doc.project().clip(&id).and_then(|c| c.placed.clone());
            if r.drag_started()
                && let Some(was) = was
                && let Some(from) = on(self, &id, &was, from)
            {
                self.camera.drag = Some(Drag { clip: id, from, was, size });
            }
        }
        let Some(d) = self.camera.drag.clone() else { return };
        let gone = self.doc.project().clip(&d.clip).and_then(|c| c.placed.as_ref()) != Some(&d.was);
        if gone || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            (self.camera.drag, self.camera.preview) = (None, None);
            return;
        }
        let p = r.interact_pointer_pos().or_else(|| ui.ctx().pointer_latest_pos());
        let mut to = self.camera.preview.as_ref().map_or_else(|| d.was.clone(), |w| w.1.clone());
        // (Past the plane's horizon it stays where it was last.)
        if let Some(x) = p.and_then(|p| on(self, &d.clip, &d.was, p)) {
            if d.size {
                let (a, b) = (sub(d.from, d.was.position), sub(x, d.was.position));
                let k = dot(a, b) / dot(a, a).max(1e-12);
                if length(a) > 1e-9 && k.is_finite() {
                    to.size = (d.was.size * k.max(0.01)).clamp(SIZES.0, SIZES.1);
                }
            } else {
                to.position = add(d.was.position, sub(x, d.from));
            }
        }
        if r.drag_stopped() {
            (self.camera.drag, self.camera.preview) = (None, None);
            self.pending.push(Command::Camera(CameraEdit::Set(d.clip, Box::new(to))));
        } else if r.dragged() {
            self.camera.preview = Some((d.clip, to));
        } else {
            (self.camera.drag, self.camera.preview) = (None, None);
        }
    }
}
