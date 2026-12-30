//! Magic mask: click a person or a thing in the monitor, and a mask of it is followed through the clip.
//!
//! While the click tool is in hand the monitor shows the clip without that mask or correction, with
//! what it takes laid over it in colour; a click adds to it and Alt with a click leaves out. A click is an
//! edit (the clicks are in the project, and name the map), and the outline in its frame is found at once
//! by a thread of its own ([`splice_engine::subject::Finder`]): the picture is looked at ahead, as soon as
//! the playhead rests on it. Following is an analysis as every other ([`crate::maps_ui`]).
//!
//! From the mask: the background blurred, hidden or graded, as a correction with the mask turned round;
//! and a title behind the thing ([`splice_model::edit::behind`]).

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use egui::{Color32, ColorImage, Pos2, Rect, RichText, Sense, Stroke, TextureHandle, Ui, vec2};
use splice_engine::maps::{About, Data, Map, Record, click_time};
use splice_engine::subject::{self as engine, Finder, Finding, Outlined};
use splice_model::edit::behind;
use splice_model::maps::{Click, MapRef, SUBJECT};
use splice_model::schema::{ClipKind, Mask};
use splice_model::secondary::{self, Correction, Secondary};
use splice_model::track::Target;
use splice_model::{ClipId, MediaId, Project, Time, ValidProject};
use splice_models::subject::Subject;
use splice_models::subject::shot::OBJECTS;

use crate::app::{SpliceApp, Tab};
use crate::clip_menu::MenuTarget;
use crate::commands::{Command, SelectMode};
use crate::effects::PictureMap;
use crate::maps_ui::{Asked, MapEdit, Work};
use crate::theme;

/// The model pack.
pub const PACK: &str = "subject";

/// What the magic mask's controls do.
#[derive(Clone, Debug, PartialEq)]
pub enum SubjectEdit {
    /// Takes the click tool for a clip's magic mask, and makes the mask if it has none.
    Mask(ClipId),
    /// Takes the click tool for this mask or window, or puts it away.
    Tool(Option<(ClipId, Target)>),
    /// What was clicked on at a time of the file (µs): percent of its picture.
    Click(ClipId, Target, Vec<Click>),
    /// Forgets the last click, or all of them.
    TakeBack(ClipId, Target),
    StartOver(ClipId, Target),
    /// Follows it through the clip.
    Follow(ClipId, Target),
    /// The mask becomes a correction's window.
    Use(ClipId, usize, Use),
    /// A title behind the thing, with this text.
    TextBehind(ClipId, String),
}

/// What is done with a mask.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Use {
    Blur,
    Hide,
    /// Nothing yet: the correction of what is round it is opened.
    Background,
    /// The same of the thing itself.
    Itself,
}

impl Use {
    pub const ALL: [(Use, &'static str, &'static str); 4] = [
        (Use::Blur, "Blur background", "The clip is whole again, and what is round the mask is blurred"),
        (Use::Hide, "Hide background", "The clip is whole again, and what is round the mask is a mosaic"),
        (Use::Background, "Grade background", "A correction in the Color panel for what is round the mask"),
        (Use::Itself, "Grade this", "A correction in the Color panel for what the mask takes"),
    ];

    fn correction(self) -> (&'static str, Correction) {
        match self {
            Use::Blur => ("Background blur", Correction { blur: Some(2.0), ..Default::default() }),
            Use::Hide => ("Background hidden", Correction { mosaic: Some(6.0), ..Default::default() }),
            Use::Background => ("Background", Correction::default()),
            Use::Itself => ("Magic mask", Correction::default()),
        }
    }
}

/// The colour a selection is shown in, and how strongly.
const TINT: [u8; 3] = [255, 64, 64];
const STRENGTH: u16 = 120;
/// The most samples across the selection is shown with.
const SHOWN: usize = 960;
/// The playhead has to rest so long on a frame before it is looked at ahead of a click.
const RESTS: Duration = Duration::from_millis(250);
/// How often the monitor goes along while a thing is followed.
const SHOWS: Duration = Duration::from_millis(400);
/// What is to be known of a clip and its copy.
pub(crate) const COPY_TOO: &str = "The copy above the title shows only the thing: what you change on the clip, change on the copy as well. The copy goes with the clip, the title does not: it is yours to move, trim or delete.";
/// A new title's text behind something.
pub const TEXT: &str = "YOUR TITLE";

/// A click as it is kept, where the file's picture lies as `map` says: percent of that. `None`: beside it.
pub(crate) fn click_on(map: &PictureMap, at: Pos2, time: i64, keep: bool, object: u8) -> Option<Click> {
    let fine = |v: f64| (v * 100_000.0).round() / 1000.0;
    map.seen(at).map(|(u, v)| Click { time, x: fine(u), y: fine(v), keep, object, ..Default::default() })
}

/// The frames the assistant was shown last, and where the clips were in them.
pub type Seen = Arc<Mutex<Vec<InFrame>>>;

/// A clip in a frame of the timeline as it was drawn.
#[derive(Clone)]
pub struct InFrame {
    pub clip: ClipId,
    pub frame: i64,
    /// Which of the file's pictures that is ([`click_time`]).
    pub time: i64,
    /// And of which file.
    of: MediaId,
    map: PictureMap,
}

/// So many are remembered.
const SEEN: usize = 256;

/// Remembers where the clips of `p` were in its frame `frame`, for clicks in percent of that.
pub(crate) fn remember(seen: &Seen, p: &ValidProject, frame: i64, placed: &[splice_engine::Placement]) {
    let whole = Rect::from_min_size(Pos2::ZERO, vec2(100.0, 100.0));
    let mut seen = seen.lock().unwrap_or_else(|e| e.into_inner());
    for pl in placed {
        if let (Some((of, time)), Some(map)) = (picture_of(p, &pl.clip, frame), PictureMap::of_file(pl, whole)) {
            seen.retain(|s| s.clip != pl.clip || s.frame != frame);
            seen.push(InFrame { clip: pl.clip.clone(), frame, time, of, map });
        }
    }
    let over = seen.len().saturating_sub(SEEN);
    seen.drain(..over);
}

/// Which picture of which file a clip shows in a frame of `p`.
fn picture_of(p: &Project, clip: &ClipId, frame: i64) -> Option<(MediaId, i64)> {
    let (shows, media) = splice_engine::maps::Shows::of(p, clip).ok()?;
    Some((media.id.clone(), click_time(shows.times(Some((frame, frame + 1))).next()?)))
}

impl InFrame {
    /// The clip shows the same picture there still. (It may have been moved, slipped or replaced.)
    pub fn holds(&self, p: &Project) -> bool {
        picture_of(p, &self.clip, self.frame).is_some_and(|(of, time)| (&of, time) == (&self.of, self.time))
    }

    /// A click at a place of the frame, percent.
    pub fn click(&self, (x, y): (f64, f64), keep: bool, object: u8) -> Option<Click> {
        click_on(&self.map, Pos2::new(x as f32, y as f32), self.time, keep, object)
    }

    /// What of the file's picture (0 to 1) is at a place of the frame, percent.
    pub fn picture(&self, x: f64, y: f64) -> Option<(f64, f64)> {
        self.map.seen(Pos2::new(x as f32, y as f32))
    }
}

fn told(u: &engine::Uncovered) -> impl Iterator<Item = (String, String, u64, u8)> {
    u.what.iter().map(|(n, what)| (u.map.clone(), u.place.clone(), *n, *what))
}

/// A time to wait in words.
pub(crate) fn about(long: Duration) -> String {
    match (long.as_secs_f64() / 60.0).round() as u64 {
        0 => "less than a minute".into(),
        1 => "about a minute".into(),
        m @ 2..90 => format!("about {m} minutes"),
        m => format!("about {} hours", (m + 30) / 60),
    }
}

/// Opens what finds.
pub type Find = fn(&SpliceApp) -> Arc<dyn Finder>;

fn find(app: &SpliceApp) -> Arc<dyn Finder> {
    let folder = app.models.folder().to_path_buf();
    Arc::new(Finding::new(move || {
        let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
        Subject::open(&folder, cores, &AtomicBool::new(false)).map_err(|e| e.to_string())
    }))
}

/// The panel's state.
pub struct SubjectPanel {
    tool: Option<Tool>,
    finder: Option<Arc<dyn Finder>>,
    #[doc(hidden)]
    pub find: Find,
    /// When it was asked for something last, and how long after that it is kept: it holds the nets, a film
    /// and its pictures, more than a gigabyte.
    used: Instant,
    #[doc(hidden)]
    pub keeps: Duration,
    /// One is looked for at a time, and only what was asked last.
    turn: Arc<Mutex<()>>,
    newest: Arc<AtomicU64>,
    looking: Option<Looking>,
    /// Since when the playhead has been where it is, and the clip and frame that were looked at ahead.
    rests: (Time, Instant),
    ahead: Option<(ClipId, i64)>,
    look_now: bool,
    /// Where the monitor goes along while a thing is followed.
    along: Option<Along>,
    /// The outline of a frame that not all things were clicked in: its map's id, and the frame.
    part: Option<(String, u64, Map)>,
    tint: Option<Tint>,
    there: Option<There>,
    shown: Option<(ValidProject, ClipId, Target, ValidProject)>,
    pub(crate) seen: Seen,
    /// What the assistant asked for last, and why its outline could not be found.
    pub(crate) asked: Option<Wanted>,
    pub(crate) failed: Option<String>,
    /// What the user was told that an export would show of what is hidden: by map, place, the sequence's frame,
    /// and which things. A yes is to that.
    told: BTreeSet<(String, String, u64, u8)>,
}

/// The playhead goes to the newest frame a few times a second, until the user takes it elsewhere.
struct Along {
    began: Time,
    /// Where it was put last, and when.
    at: Time,
    put: Instant,
}

/// A mask the assistant wants to know of: its outline at a time of the file (µs), and the title that
/// was put behind it.
pub(crate) struct Wanted {
    pub clip: ClipId,
    pub target: Target,
    pub time: i64,
    pub title: Option<ClipId>,
    /// The frame it saw it in.
    pub seen: Option<InFrame>,
}

/// The click tool.
#[derive(Clone, Debug, PartialEq)]
struct Tool {
    clip: ClipId,
    target: Target,
    /// Which thing a click means.
    object: u8,
}

struct Looking {
    since: Instant,
    found: Receiver<Result<Outlined, String>>,
    id: String,
    /// The clip and the time of its file.
    of: (ClipId, i64),
}

struct Tint {
    /// The map, its frame, and which picture of that.
    of: (String, u64, Option<Record>),
    texture: TextureHandle,
}

/// Which frame of a map is shown, as it was looked up last: that reads the map's folder.
struct There {
    id: String,
    now: (Time, bool),
    at: Instant,
    frame: Option<u64>,
}

impl Default for SubjectPanel {
    fn default() -> Self {
        SubjectPanel {
            tool: None,
            finder: None,
            find,
            used: Instant::now(),
            keeps: Duration::from_secs(300),
            turn: Default::default(),
            newest: Default::default(),
            looking: None,
            rests: (Time::ZERO, Instant::now()),
            ahead: None,
            look_now: false,
            along: None,
            part: None,
            tint: None,
            there: None,
            shown: None,
            seen: Default::default(),
            asked: None,
            failed: None,
            told: BTreeSet::new(),
        }
    }
}

impl SubjectPanel {
    /// Nothing of the document that was open.
    pub fn forget(&mut self) {
        self.newest.fetch_add(1, Ordering::SeqCst);
        // (It may have this project's film open.)
        self.finder = None;
        (self.tool, self.looking, self.ahead) = (None, None, None);
        (self.part, self.tint, self.shown, self.there) = (None, None, None, None);
        (self.asked, self.failed, self.along) = (None, None, None);
        // (Looks that are still being drawn write into the old one.)
        self.seen = Default::default();
    }

    /// Lets go of the nets some time after they were used last.
    fn rest(&mut self, ctx: &egui::Context) {
        if self.finder.is_none() || self.busy() {
            return;
        }
        match self.keeps.checked_sub(self.used.elapsed()) {
            Some(left) => ctx.request_repaint_after(left),
            None => self.finder = None,
        }
    }

    /// Lets go of them at once: their files are to be removed.
    pub fn let_go(&mut self) {
        self.finder = None;
    }

    /// The nets are open, or a film (tests).
    #[doc(hidden)]
    pub fn holds(&self) -> bool {
        self.finder.is_some()
    }

    /// An outline is being looked for.
    pub fn busy(&self) -> bool {
        self.looking.is_some()
    }

    /// The outline of a frame that not all things were clicked in, if it is that map's.
    pub(crate) fn outlined(&self, id: &str) -> Option<Map> {
        self.part.as_ref().filter(|p| p.0 == id).map(|p| p.2.clone())
    }

    /// The mask or window the monitor's clicks go to.
    pub fn in_hand(&self) -> Option<(&ClipId, Target)> {
        self.tool.as_ref().map(|t| (&t.clip, t.target))
    }
}

fn clicks_of(m: &Mask) -> &[Click] {
    m.clicks.as_deref().unwrap_or_default()
}

/// Sets a mask's clicks, and which map they make (of what the clip shows: `source`).
fn set_clicks(m: &mut Mask, clicks: Vec<Click>, about: Option<(About, [f64; 2])>) {
    m.map = about.map(|(a, source)| MapRef { id: a.id(), source, extra: Default::default() });
    m.clicks = (!clicks.is_empty()).then_some(clicks);
}

/// What makes the map of a magic mask ([`crate::maps_ui::Maker`]).
pub(crate) fn maker(app: &mut SpliceApp, asked: Asked) -> Result<(About, Work), String> {
    let asked = given(asked);
    engine::check(&asked.clicks)?;
    app.needs_subject()?;
    let (about, finder) = (engine::about(&asked.clicks, &asked.file), app.finder());
    Ok((about, Box::new(move |c| finder.follow(&asked, c))))
}

fn given(a: Asked) -> engine::Asked {
    let clicks = clicks_of(&a.mask).to_vec();
    engine::Asked { path: a.path, file: a.file, shows: a.shows, clicks, maps: a.maps }
}

impl SpliceApp {
    fn finder(&mut self) -> Arc<dyn Finder> {
        self.subject.used = Instant::now();
        if self.subject.finder.is_none() {
            self.subject.finder = Some((self.subject.find)(self));
        }
        self.subject.finder.clone().expect("just made")
    }

    /// Why nothing can be found without the model.
    pub(crate) fn needs_subject(&self) -> Result<(), String> {
        // (A test's finder needs none.)
        if self.subject.find as usize != find as Find as usize { Ok(()) } else { self.needs_pack(PACK) }
    }

    /// Whether the model is there; if not, its window opens, and `then` is run when it has come.
    fn has_subject(&mut self, then: SubjectEdit) -> bool {
        self.needs_subject().is_ok() || self.has_pack(PACK, Command::Subject(then))
    }

    /// Runs one of the controls' commands.
    pub(crate) fn subject_edit(&mut self, e: SubjectEdit) -> Result<(), String> {
        match e {
            SubjectEdit::Mask(clip) => {
                if self.has_subject(SubjectEdit::Mask(clip.clone())) {
                    return self.magic_mask(clip);
                }
            }
            SubjectEdit::Tool(None) => self.put_away(),
            SubjectEdit::Tool(Some((clip, target))) => {
                if self.has_subject(SubjectEdit::Tool(Some((clip.clone(), target)))) {
                    return self.take_tool(clip, target);
                }
            }
            SubjectEdit::Click(clip, target, new) => {
                let time = new.last().map(|c| c.time);
                self.set_subject(&clip, target, |clicks| clicks.extend(new))?;
                if let Some(time) = time {
                    self.outline(&clip, target, time)?;
                }
            }
            SubjectEdit::TakeBack(clip, target) => {
                self.set_subject(&clip, target, |clicks| drop(clicks.pop()))?;
                let last = self.mask_at(&clip, target).and_then(|m| Some(clicks_of(&m).last()?.time));
                if let Some(time) = last {
                    self.outline(&clip, target, time)?;
                }
            }
            SubjectEdit::StartOver(clip, target) => self.set_subject(&clip, target, Vec::clear)?,
            SubjectEdit::Follow(clip, target) => {
                if self.has_subject(SubjectEdit::Follow(clip.clone(), target)) {
                    self.map_edit(MapEdit::Make(clip, target))?;
                    // (Not for the assistant: the user may be looking at something else.)
                    let at = self.doc.editor.time;
                    self.subject.along =
                        self.subject.in_hand().is_some().then(|| Along { began: at, at, put: Instant::now() });
                }
            }
            SubjectEdit::Use(clip, n, how) => self.use_mask(&clip, n, how)?,
            SubjectEdit::TextBehind(clip, text) => drop(self.text_behind(&clip, &text)?),
        }
        Ok(())
    }

    /// Where an export of these frames may show something hidden, which the user has not agreed to.
    /// They are told of it now.
    pub(crate) fn tell_lost(&mut self, p: &Project, frames: (i64, i64)) -> Vec<engine::Uncovered> {
        let lost = engine::uncovered(p, &self.shared_maps(), frames);
        self.subject.told.extend(lost.iter().flat_map(told));
        lost
    }

    /// The user agrees to what the row of the render queue's export `i` says, and to nothing else that they were
    /// told of. If something else is asked by now, they agree to nothing.
    pub(crate) fn agree_row(&mut self, i: usize) -> Result<(), String> {
        self.know_job(i);
        let stands = self.job_stands(i);
        let its = self.job_standing(i);
        let job = &mut self.queue.jobs[i];
        // (As the row says it: of many it names some.)
        if !stands.is_empty() && job.why().is_some_and(|said| said.contains(&crate::standing::named(stands))) {
            job.right_upright(&|seq, c| its.contains(&(seq.name.clone(), c.id.clone())));
        }
        let (maps, job) = (self.shared_maps(), &self.queue.jobs[i]);
        let (Some((p, frames)), Some(said)) = (job.drawn(), job.why()) else { return Ok(()) };
        let lost = engine::uncovered(&p, &maps, frames);
        match said.contains(&engine::told(&lost)) {
            true => lost.iter().try_for_each(|u| maps.agree(&u.map, &u.place, &u.what)),
            false => Ok(()),
        }
    }

    /// The user agrees that an export of these frames may show what is hidden, as a thing was lost there: what they
    /// were told of, and no other frame ([`Self::tell_lost`]). It is kept with the map.
    pub(crate) fn agree_lost(&mut self, p: &Project, frames: (i64, i64)) -> Result<(), String> {
        let maps = self.shared_maps();
        let mut lost = engine::uncovered(p, &maps, frames);
        lost.retain(|u| told(u).all(|one| self.subject.told.contains(&one)));
        lost.iter().try_for_each(|u| maps.agree(&u.map, &u.place, &u.what))
    }

    /// The row that says where something was not found, and goes there.
    pub(crate) fn lost_ui(&mut self, ui: &mut Ui, clicks: &[Click], lost: &engine::Lost, name: &str) {
        let several = clicks.iter().any(|c| c.object != clicks[0].object);
        let count = |n: usize| if n == 1 { "1 frame".to_string() } else { format!("{n} frames") };
        let of = |(thing, n): (u8, usize)| match several {
            true => format!("thing {} in {}", thing + 1, count(n)),
            false => count(n),
        };
        let what: Vec<String> = lost.things().into_iter().map(of).collect();
        let place = if several { "Not found: " } else { "Not found in " };
        let text = format!("{place}{}. If it can be seen there, click on it there.", what.join(", "));
        ui.add(egui::Label::new(RichText::new(text).small().color(theme::WARN)).wrap());
        let b = ui.button("Go there").on_hover_text("To the first of these frames; again: to the next stretch of them");
        b.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, format!("Go where {name} lost it")));
        if b.clicked() {
            let (p, now) = (self.doc.project(), self.doc.editor.time);
            let at = p.frame_rate.frame_floor(now);
            let all = lost.stretches();
            let next = all.iter().find(|s| s.0 > at).or(all.first()).map(|s| p.frame_rate.frames(s.0));
            self.pending.extend(next.map(Command::Seek));
        }
    }

    fn mask_at(&self, clip: &ClipId, target: Target) -> Option<Mask> {
        self.doc.project().clip(clip).and_then(|c| target.of(c)).filter(|m| m.shape == SUBJECT).cloned()
    }

    /// The clip's magic mask in the effect controls, with the click tool in hand.
    fn magic_mask(&mut self, id: ClipId) -> Result<(), String> {
        let n = self.own_magic_mask(&id)?;
        self.take_tool(id, Target::Mask(n))
    }

    /// Which of the clip's masks is a magic mask; it is made if there is none.
    pub(crate) fn own_magic_mask(&mut self, id: &ClipId) -> Result<usize, String> {
        let clip = self.doc.project().clip(id).cloned().ok_or("That clip is gone.")?;
        splice_engine::maps::Shows::of(self.doc.project(), id)?;
        let own = clip.effects.as_ref().and_then(|e| e.masks.as_deref()).unwrap_or_default();
        if let Some(n) = own.iter().position(|m| m.shape == SUBJECT) {
            return Ok(n);
        }
        if own.len() >= crate::grade::MAX_MASKS {
            return Err(format!("A clip has at most {} masks: remove one first.", crate::grade::MAX_MASKS));
        }
        self.edit(|p, ctx, _| {
            crate::grade::edit_clip(p, id, ctx, |c| {
                let effects = c.effects.get_or_insert_with(Default::default);
                effects.masks.get_or_insert_with(Vec::new).push(crate::effects::new_mask(SUBJECT));
            })
        })?;
        Ok(own.len())
    }

    fn take_tool(&mut self, clip: ClipId, target: Target) -> Result<(), String> {
        self.mask_at(&clip, target).ok_or("That mask is gone.")?;
        if !self.selection.contains(&clip) || self.doc.editor.selected.as_ref() != Some(&clip) {
            self.run(Command::Select(vec![clip.clone()], SelectMode::Replace))?;
        }
        match target {
            Target::Mask(n) => {
                (self.effects.mask, self.effects.open_masks, self.effects.picking) = (Some(n), true, false);
                self.show_tab(Tab::Effects);
            }
            Target::Window(id) => {
                (self.secondaries.open, self.secondaries.picking) = (Some(id), None);
                self.show_tab(Tab::Colour);
            }
        }
        // The playhead on the clip, or there is nothing to click on.
        let c = self.doc.project().clip(&clip).cloned().ok_or("That clip is gone.")?;
        let t = self.doc.editor.time;
        if t < c.start || t >= c.end() {
            self.run(Command::Seek(c.start))?;
        }
        self.subject.tool = Some(Tool { clip, target, object: 0 });
        // (The model is opened and the picture looked at right away: the click may come at any moment.)
        self.subject.look_now = true;
        self.redraw();
        Ok(())
    }

    fn put_away(&mut self) {
        if self.subject.tool.take().is_some() {
            (self.subject.shown, self.subject.tint, self.subject.part) = (None, None, None);
            self.redraw();
        }
    }

    fn redraw(&mut self) {
        self.program.renderer.redraw();
        self.program_force = true;
    }

    /// Changes a mask's clicks: one edit. The map they make is named with them.
    fn set_subject(&mut self, id: &ClipId, target: Target, f: impl FnOnce(&mut Vec<Click>)) -> Result<(), String> {
        let mask = self.mask_at(id, target).ok_or("That mask is gone.")?;
        let mut clicks = clicks_of(&mask).to_vec();
        f(&mut clicks);
        if !clicks.is_empty() {
            engine::check(&clicks)?;
        }
        let about = match clicks.is_empty() {
            true => None,
            false => {
                let (asked, _) = self.map_asked(id, target)?;
                Some((engine::about(&clicks, &asked.file), asked.shows.range()))
            }
        };
        self.edit(|p, ctx, _| {
            crate::grade::edit_clip(p, id, ctx, |c| {
                if let Some(m) = target.of_mut(c) {
                    set_clicks(m, clicks, about);
                }
            })
        })?;
        self.subject.part = None;
        // (What was said was of the other clicks.)
        self.maps.unsay(id, target);
        Ok(())
    }

    /// Finds the outline in the frame at `time` of the file, on a thread of its own.
    fn outline(&mut self, clip: &ClipId, target: Target, time: i64) -> Result<(), String> {
        if self.needs_subject().is_err() {
            return Ok(());
        }
        let asked = given(self.map_asked(clip, target)?.0);
        let id = engine::about(&asked.clicks, &asked.file).id();
        let (tell, found) = channel();
        self.ask(move |finder| drop(tell.send(finder.outline(&asked, time))))?;
        self.subject.looking = Some(Looking { since: Instant::now(), found, id, of: (clip.clone(), time) });
        Ok(())
    }

    /// Has the finder do something, if nothing else was asked of it since.
    fn ask(&mut self, what: impl FnOnce(&dyn Finder) + Send + 'static) -> Result<(), String> {
        let (finder, turn, newest) = (self.finder(), self.subject.turn.clone(), self.subject.newest.clone());
        let own = newest.fetch_add(1, Ordering::SeqCst) + 1;
        let work = move || {
            let _one = turn.lock().unwrap_or_else(|e| e.into_inner());
            if newest.load(Ordering::SeqCst) == own {
                what(&*finder);
            }
        };
        let spawned = std::thread::Builder::new().name("splice-subject".into()).spawn(work);
        spawned.map(drop).map_err(|e| format!("The outline could not be looked for: {e}"))
    }

    /// The file's time the clip shows at the playhead, and whether the frame before it is meant.
    fn subject_time(&self, clip: &ClipId) -> Option<(Time, bool)> {
        let (p, now) = (self.doc.project(), self.doc.editor.time);
        let c = p.clip(clip).filter(|c| now >= c.start && now < c.end())?;
        let frame = p.frame_rate.frame_floor(now);
        splice_engine::maps::Shows::of(p, &c.id).ok()?.0.times(Some((frame, frame + 1))).next()
    }

    /// Where the picture of the clip's file is on the monitor: there clicks go through, and what is laid over
    /// it, for a mask of any shape that reads a map. (A drawn one lies on the steadied picture, as its handles do:
    /// [`PictureMap::of`].)
    pub(crate) fn file_map(&self, clip: &ClipId, rect: Rect) -> Option<PictureMap> {
        PictureMap::of_file(&self.program.renderer.placement(clip)?, rect)
    }

    /// Takes in an outline that was found.
    pub(crate) fn take_outline(&mut self) {
        let Some(l) = &self.subject.looking else { return };
        let found = match l.found.try_recv() {
            Ok(r) => r,
            Err(TryRecvError::Disconnected) => Err("The outline could not be found.".into()),
            Err(TryRecvError::Empty) => return,
        };
        log::info!("magic mask: an outline {:.2} s after the click", l.since.elapsed().as_secs_f64());
        let Some(Looking { id, of, .. }) = self.subject.looking.take() else { return };
        // (Its picture was looked at for that: not once more when the playhead rests there.)
        if found.is_ok() && self.subject_time(&of.0).map(click_time) == Some(of.1) {
            self.subject.ahead = Some(of);
        }
        match found {
            Ok(one) => self.subject.part = (!one.kept).then_some((id, one.frame, one.map)),
            // (The assistant tells its own.)
            Err(e) if self.subject.asked.is_some() => self.subject.failed = Some(e),
            Err(e) => self.notify_failure(e),
        }
        (self.subject.tint, self.subject.there) = (None, None);
        self.maps.look_again();
        self.redraw();
    }

    /// Ends what the assistant waits for; what was followed is kept.
    pub(crate) fn stop_subject(&mut self) {
        self.subject.newest.fetch_add(1, Ordering::SeqCst);
        (self.subject.asked, self.subject.looking, self.subject.failed) = (None, None, None);
        let _ = self.map_edit(MapEdit::Stop);
    }

    /// Takes the playhead to the frame that was followed last; and back where it began when all are.
    fn follow_along(&mut self, clip: &ClipId, target: Target) {
        let Some(a) = &self.subject.along else { return };
        let (now, began) = (self.doc.editor.time, a.began);
        if a.at != now || self.transport.rate != 0.0 {
            // (Wherever the user went, that is theirs.)
            self.subject.along = None;
            return;
        }
        if self.map_for() != Some((clip, target)) {
            self.subject.along = None;
            return self.seek(began);
        }
        // (A slow file: first the frame that was asked for.)
        if a.put.elapsed() < SHOWS || self.program.renderer.shown() != Some((now, false)) {
            return;
        }
        let maps = self.shared_maps();
        let newest = self.mask_at(clip, target).and_then(|m| maps.newest(&m.map?.id));
        let Some((_, span)) = newest.filter(|(_, s)| s.from != Time::MIN || s.to != Time::MAX) else { return };
        let p = self.doc.project();
        let Ok((shown, _)) = splice_engine::track::Shown::of(p, clip) else { return };
        let to = p.frame_rate.frames(shown.frame_at(span.from));
        if to != now {
            self.seek(to);
        }
        self.subject.along = Some(Along { began, at: self.doc.editor.time, put: Instant::now() });
    }

    /// Each frame: takes in an outline that was found, and looks at the picture ahead of a click.
    pub(crate) fn take_subject(&mut self, ctx: &egui::Context) {
        self.take_outline();
        self.subject.rest(ctx);
        if self.subject.busy() {
            ctx.request_repaint_after(Duration::from_millis(30));
        }
        let Some(tool) = self.subject.tool.clone() else { return };
        let chosen = self.doc.editor.selected.as_ref() == Some(&tool.clip);
        if !chosen || self.mask_at(&tool.clip, tool.target).is_none() {
            return self.put_away();
        }
        self.follow_along(&tool.clip, tool.target);
        let now = self.doc.editor.time;
        if self.subject.rests.0 != now {
            self.subject.rests = (now, Instant::now());
        }
        let Some(t) = self.subject_time(&tool.clip).map(click_time) else { return };
        let one = Some((tool.clip.clone(), t));
        let busy = self.subject.looking.is_some() || self.map_progress().is_some();
        if self.subject.ahead == one {
            self.subject.look_now = false;
            return;
        }
        if self.transport.rate != 0.0 || busy {
            return;
        }
        if let Some(left) = RESTS.checked_sub(self.subject.rests.1.elapsed()).filter(|_| !self.subject.look_now) {
            return ctx.request_repaint_after(left);
        }
        self.subject.look_now = false;
        self.subject.ahead = one;
        if self.needs_subject().is_ok()
            && let Ok((asked, _)) = self.map_asked(&tool.clip, tool.target)
        {
            let asked = given(asked);
            // (Why it cannot be looked at is said when it is clicked on.)
            let _ = self.ask(move |finder| {
                let began = Instant::now();
                let looked = finder.look(&asked, t);
                let how = if looked.is_ok() { "looked at a picture" } else { "failed to look at a picture" };
                log::info!("magic mask: {how} in {:.2} s", began.elapsed().as_secs_f64());
            });
        }
    }

    /// The project the monitor shows while the tool is in hand: without the mask or the correction, so
    /// that everything can be clicked on.
    pub(crate) fn subject_shown(&mut self, p: ValidProject) -> ValidProject {
        let Some(tool) = &self.subject.tool else { return p };
        let (clip, target) = (tool.clip.clone(), tool.target);
        if let Some((base, c, t, made)) = &self.subject.shown
            && ValidProject::ptr_eq(base, &p)
            && (c, *t) == (&clip, target)
        {
            return made.clone();
        }
        let mut next = p.to_project();
        if let Some(i) = next.clip_index(&clip) {
            let mut c = next.clips.make_mut(i);
            match target {
                Target::Mask(_) => target.of_mut(&mut c).into_iter().for_each(|m| m.enabled = Some(false)),
                Target::Window(id) => {
                    secondary::find_mut(&mut c, id).into_iter().for_each(|s| s.enabled = Some(false));
                }
            }
        }
        // (Not an edit: a locked track is no reason to show it otherwise.)
        let made = ValidProject::try_from(next).unwrap_or_else(|_| p.clone());
        self.subject.shown = Some((p, clip, target, made.clone()));
        made
    }

    /// The monitor while the click tool is in hand: what is selected in colour, the clicks of this frame,
    /// and a click. `rect` is where the program picture is. Whether the monitor is this tool's now.
    pub(crate) fn subject_overlay(&mut self, ui: &mut Ui, rect: Rect) -> bool {
        let Some(tool) = self.subject.tool.clone() else { return false };
        if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.put_away();
            return true;
        }
        let resp = ui.interact(rect, egui::Id::unique("subject-overlay"), Sense::click());
        let Some(mask) = self.mask_at(&tool.clip, tool.target) else { return true };
        let (Some(now), Some(map)) = (self.subject_time(&tool.clip), self.file_map(&tool.clip, rect)) else {
            return true;
        };
        let painter = ui.painter_at(rect);
        if let Some(texture) = self.subject_tint(ui.ctx(), &mask, now) {
            painter.add(over(&map, &texture));
        }
        let near = self.doc.project().frame_rate.frame().ticks().abs() as f64 * 0.5;
        let here = |c: &&Click| ((splice_model::track::time_of(c.time) - now.0).ticks() as f64).abs() < near;
        let several = clicks_of(&mask).iter().any(|c| c.object > 0);
        let p = self.doc.project();
        let film = p.clip(&tool.clip).and_then(|c| splice_engine::upright::film(p, c));
        let stored = film.and_then(|m| splice_engine::upright::lies(m, self.doc.base_dir())).unwrap_or_default();
        for c in clicks_of(&mask).iter().filter(here) {
            let (x, y) = splice_engine::upright::click(c, stored);
            let at = map.screen(x / 100.0, y / 100.0);
            let fill = if c.keep { Color32::from_rgb(0x2e, 0xa0, 0x43) } else { Color32::from_rgb(0xd0, 0x30, 0x30) };
            painter.circle(at, 7.0, fill, Stroke::new(1.5, Color32::WHITE));
            let line = Stroke::new(1.8, Color32::WHITE);
            painter.line_segment([at - vec2(3.5, 0.0), at + vec2(3.5, 0.0)], line);
            if c.keep {
                painter.line_segment([at - vec2(0.0, 3.5), at + vec2(0.0, 3.5)], line);
            }
            if several {
                let font = egui::FontId::proportional(11.0);
                painter.text(at + vec2(9.0, -9.0), egui::Align2::LEFT_BOTTOM, c.object + 1, font, Color32::WHITE);
            }
        }
        if resp.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
        }
        if resp.clicked()
            && let Some(p) = resp.interact_pointer_pos()
        {
            let keep = !ui.input(|i| i.modifiers.alt);
            if let Some(c) = click_on(&map, p, click_time(now), keep, tool.object) {
                self.pending.push(Command::Subject(SubjectEdit::Click(tool.clip, tool.target, vec![c])));
            }
        }
        true
    }

    /// What `mask` takes at a time of its file, as a picture to lay over the clip's.
    fn subject_tint(&mut self, ctx: &egui::Context, mask: &Mask, now: (Time, bool)) -> Option<TextureHandle> {
        let id = mask.map.as_ref()?.id.clone();
        let maps = self.shared_maps();
        let fresh = |t: &&There| t.id == id && t.now == now && t.at.elapsed() < SHOWS;
        let n = match self.subject.there.as_ref().filter(fresh) {
            Some(t) => t.frame,
            None => {
                let frame = maps.at(&id, now);
                self.subject.there = Some(There { id: id.clone(), now, at: Instant::now(), frame });
                frame
            }
        };
        let part = self.subject.part.as_ref().filter(|p| p.0 == id && n.is_none());
        let n = n.or(part.map(|p| p.1))?;
        let record = maps.record(&id, n);
        let of = (id, n, record);
        if let Some(t) = self.subject.tint.as_ref().filter(|t| t.of == of) {
            return Some(t.texture.clone());
        }
        let map = match part {
            Some((.., map)) => map.clone(),
            None => maps.frame(&of.0, of.1)?,
        };
        let texture = ctx.load_texture("subject", tinted(&map)?, egui::TextureOptions::LINEAR);
        self.subject.tint = Some(Tint { of, texture: texture.clone() });
        Some(texture)
    }

    /// The mask as the window of a correction, turned round for what is round the thing; the mask is gone.
    fn use_mask(&mut self, id: &ClipId, n: usize, how: Use) -> Result<(), String> {
        let clip = self.doc.project().clip(id).cloned().ok_or("That clip is gone.")?;
        let mask = self.mask_at(id, Target::Mask(n)).ok_or("That mask is gone.")?;
        let mut c = (*clip).clone();
        let (name, correction) = how.correction();
        let turned = (mask.invert == Some(true)) != (how != Use::Itself);
        let window = Mask { invert: turned.then_some(true), enabled: None, ..mask };
        let s = Secondary {
            name: Some(crate::secondaries::free_name(&clip, name)),
            window: Some(window),
            correction: Some(correction),
            ..Default::default()
        };
        let new = secondary::add(&mut c, s)?;
        // (Its edge may be keyframed.)
        let own = format!("mask.{n}.");
        let keys: Vec<_> = clip.keyframes.iter().flatten().filter(|(k, _)| k.starts_with(&own)).collect();
        for (k, list) in keys {
            let field = format!("window.{}", &k[own.len()..]);
            c.keyframes.get_or_insert_with(Default::default).insert(secondary::key(new, &field), list.clone());
        }
        behind::take_mask(&mut c, n);
        self.edit(|p, ctx, _| crate::grade::edit_clip(p, id, ctx, |to| *to = c))?;
        self.put_away();
        (self.effects.mask, self.secondaries.open, self.secondaries.reveal) = (None, Some(new), true);
        self.show_tab(Tab::Colour);
        Ok(())
    }

    /// A title between the clip and a copy of it that shows only the thing. Where nothing was clicked on
    /// yet, the click tool is taken for that copy.
    pub(crate) fn text_behind(&mut self, id: &ClipId, text: &str) -> Result<Option<behind::Behind>, String> {
        splice_engine::maps::Shows::of(self.doc.project(), id)?;
        let mut made = None;
        self.edit(|p, ctx, ids| {
            let is = |m: &Mask| m.shape == SUBJECT;
            let done = behind::title_behind(p, id, text, is, crate::effects::new_mask(SUBJECT), ctx, ids)?;
            Ok(done.map(|(p, b)| {
                made = Some(b);
                p
            }))
        })?;
        let Some(made) = made else { return Ok(None) };
        let target = Target::Mask(made.mask);
        if self.mask_at(&made.copy, target).is_some_and(|m| m.clicks.is_none()) {
            self.notify("Click on the person or thing the text goes behind.");
            self.subject_edit(SubjectEdit::Tool(Some((made.copy.clone(), target))))?;
            return Ok(Some(made));
        }
        self.put_away();
        self.run(Command::Select(vec![made.title.clone()], SelectMode::Replace))?;
        let whole = if made.whole { "The clip is whole again. " } else { "" };
        self.notify(format!("{whole}{COPY_TOO}"));
        Ok(Some(made))
    }

    /// Says after an edit that took away a title behind something that the clip's copy is still there.
    pub(crate) fn note_untitled(&mut self, before: &ValidProject) {
        let p = self.doc.project();
        let left = behind::untitled(before, p, |m| m.shape == SUBJECT);
        let Some(copy) = left.first().and_then(|id| p.clip(id)) else { return };
        let of = crate::agent::tools::clip_name(p, copy);
        self.notify(format!(
            "The title is gone. The copy it was behind, {of}, stays with its clip and does no harm: to delete it alone, switch Linked selection off first."
        ));
    }

    /// Says after an edit that a magic mask has no clicks any more, as they were made in another film than
    /// its clip shows now: behind what the status line has.
    pub(crate) fn note_unclicked(&mut self, before: &ValidProject) {
        let p = self.doc.project();
        let had = |c: &splice_model::schema::Clip| before.clip(&c.id).map_or(0, |c| splice_model::maps::unclicked(c));
        let lost = p.clips.iter().filter(|c| splice_model::maps::unclicked(c) > had(c));
        let names: Vec<String> = lost.map(|c| crate::agent::tools::clip_name(p, c)).collect();
        let Some(first) = names.first() else { return };
        let on = if names.len() > 1 { format!("{first} and {} more", names.len() - 1) } else { first.clone() };
        let say = format!(
            "A magic mask's clicks belong to the film they were made in: click on the person or thing again on {on}."
        );
        match &mut self.status {
            Some(s) => s.text = format!("{} {say}", s.text),
            None => self.notify(say),
        }
    }

    /// The rows of a magic mask (`id`'s, as the project has it), above the analysis': the click tool, the
    /// clicks, and what can be made of it. Whether there is anything to follow.
    pub(crate) fn subject_ui(&mut self, ui: &mut Ui, id: &ClipId, target: Target, mask: &Mask) -> bool {
        let tool = self.subject.tool.clone().filter(|t| (&t.clip, t.target) == (id, target));
        let clicks = clicks_of(mask);
        let mut edits = Vec::new();
        ui.horizontal_wrapped(|ui| {
            let tip = "Click on the person or thing in the monitor to keep it, Alt-click to leave something out";
            if ui.selectable_label(tool.is_some(), "Click in the picture").on_hover_text(tip).clicked() {
                edits.push(SubjectEdit::Tool(tool.is_none().then(|| (id.clone(), target))));
            }
            if !clicks.is_empty() {
                if ui.button("Take back").on_hover_text("Forget the last click").clicked() {
                    edits.push(SubjectEdit::TakeBack(id.clone(), target));
                }
                if ui.button("Start over").on_hover_text("Forget all clicks").clicked() {
                    edits.push(SubjectEdit::StartOver(id.clone(), target));
                    edits.extend(tool.is_none().then(|| SubjectEdit::Tool(Some((id.clone(), target)))));
                }
            }
            if self.subject.busy() {
                ui.spinner();
            }
        });
        let small = |t: String| egui::Label::new(RichText::new(t).small().color(theme::MUTED)).wrap();
        if tool.is_some() {
            ui.add(small("Click what to keep, Alt-click what to leave out. Esc when done.".into()));
        }
        if let Some(tool) = tool.filter(|_| !clicks.is_empty()) {
            let used = clicks.iter().map(|c| usize::from(c.object) + 1).max().unwrap_or(1);
            ui.horizontal_wrapped(|ui| {
                ui.label("Clicks are for");
                for n in 0..(used + 1).min(OBJECTS) {
                    let label = if n < used { format!("Thing {}", n + 1) } else { "+ Another thing".into() };
                    let on = usize::from(tool.object) == n;
                    let r = ui.selectable_label(on, label);
                    if r.on_hover_text("One mask can take several things").clicked() {
                        self.subject.tool = Some(Tool { object: n as u8, ..tool.clone() });
                    }
                }
            });
        }
        if let (Target::Mask(n), false) = (target, clicks.is_empty()) {
            ui.horizontal_wrapped(|ui| {
                for (how, label, tip) in Use::ALL {
                    if ui.button(label).on_hover_text(tip).clicked() {
                        edits.push(SubjectEdit::Use(id.clone(), n, how));
                    }
                }
                let tip =
                    "A title between this clip and a copy of it that shows only the mask. The clip is whole again.";
                if ui.button("Text behind").on_hover_text(tip).clicked() {
                    edits.push(SubjectEdit::TextBehind(id.clone(), TEXT.into()));
                }
            });
        }
        self.pending.extend(edits.into_iter().map(Command::Subject));
        !clicks.is_empty()
    }

    /// The clip menu's items.
    pub(crate) fn subject_section(&mut self, ui: &mut Ui, target: &MenuTarget) {
        let clip = target.clip.as_ref().and_then(|id| self.doc.project().clip(id).cloned());
        let Some(clip) = clip.filter(|c| c.kind == ClipKind::Video) else { return };
        let why = splice_engine::maps::Shows::of(self.doc.project(), &clip.id).err();
        ui.separator();
        for (label, e) in [
            ("Magic mask…", SubjectEdit::Mask(clip.id.clone())),
            ("Text behind a person or thing…", SubjectEdit::TextBehind(clip.id.clone(), TEXT.into())),
        ] {
            let r = ui.add_enabled(why.is_none(), egui::Button::new(label));
            if r.clicked() {
                self.pending.push(Command::Subject(e));
                ui.close();
            } else if let Some(why) = &why {
                r.on_disabled_hover_text(why);
            }
        }
    }
}

/// A map as a picture in the selection's colour, each sample the mean of what it covers.
fn tinted(map: &Map) -> Option<ColorImage> {
    let Data::Subject(d) = &map.data else { return None };
    let (w, h) = (map.width as usize, map.height as usize);
    let by = w.max(h).div_ceil(SHOWN);
    let (across, down) = (w.div_ceil(by), h.div_ceil(by));
    let mut pixels = Vec::with_capacity(across * down);
    for y in 0..down {
        for x in 0..across {
            let (right, below) = (((x + 1) * by).min(w), ((y + 1) * by).min(h));
            let lines = (y * by..below).map(|l| &d[l * w + x * by..l * w + right]);
            let sum: u32 = lines.flatten().map(|v| u32::from(*v)).sum();
            let share = sum / ((right - x * by) * (below - y * by)) as u32;
            let [r, g, b] = TINT;
            pixels.push(Color32::from_rgba_unmultiplied(r, g, b, (share as u16 * STRENGTH / 255) as u8));
        }
    }
    Some(ColorImage::new([across, down], pixels))
}

/// A picture laid over the clip's, wherever that is.
fn over(map: &PictureMap, texture: &TextureHandle) -> egui::Shape {
    // (So many squares each way: a lens bends the picture.)
    const N: u32 = 16;
    let mut mesh = egui::Mesh::with_texture(texture.id());
    for i in 0..=N {
        for j in 0..=N {
            let (u, v) = (f64::from(j) / f64::from(N), f64::from(i) / f64::from(N));
            let pos: Pos2 = map.screen(u, v);
            mesh.vertices.push(egui::epaint::Vertex { pos, uv: Pos2::new(u as f32, v as f32), color: Color32::WHITE });
            if i < N && j < N {
                let a = i * (N + 1) + j;
                mesh.indices.extend([a, a + 1, a + N + 1, a + 1, a + N + 1, a + N + 2]);
            }
        }
    }
    egui::Shape::mesh(mesh)
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_wait_is_said_in_words() {
        let said = |s: u64| super::about(std::time::Duration::from_secs(s));
        let all = [20, 40, 100, 1500, 7200].map(said);
        assert_eq!(
            all,
            ["less than a minute", "about a minute", "about 2 minutes", "about 25 minutes", "about 2 hours"]
        );
    }
}
