//! Masks made from the picture (`depth`, `subject`) in the panels: the row under an open one that
//! says whether what it reads is worked out for the clip and starts, stops and deletes that; and
//! the one analysis that runs.
//!
//! The store and the job are [`splice_engine::maps`]'. What an analysis does is its maker's
//! ([`maker`]: one for each shape), which is given the file, what of it the clip shows and the
//! mask. The mask names its map as soon as the work starts (one undo step): what is there is drawn
//! while the rest is made, and what was stopped or lost goes on from there.

use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use egui::{RichText, Ui};
use splice_engine::maps::{self, About, Content, Control, Kept, Kind, Made, Making, Maps, Shows, State};
use splice_engine::subject::Lost;
use splice_model::maps::MapRef;
use splice_model::schema::{Clip, Mask, Media};
use splice_model::track::Target;
use splice_model::{ClipId, Project, ValidProject};

use crate::app::SpliceApp;
use crate::commands::Command;
use crate::export::ExportSettings;
use crate::theme;

/// Said where a blur is a background's ([`splice_engine::secondary::blurs_a_ground`]).
pub(crate) const FOR_ITS_LOOK: &str =
    "Blurred as a background, for its look. To hide something, use Mosaic or draw a window over it.";

mod fitted;

pub(crate) use fitted::FITTED;
use fitted::Fitted;

/// What the row does.
#[derive(Clone, Debug, PartialEq)]
pub enum MapEdit {
    /// Work out what a mask reads, as far as it is not there.
    Make(ClipId, Target),
    /// Stop, and keep what was worked out so far.
    Stop,
    /// Stop, and keep nothing of this run.
    Cancel,
    /// Delete every map on this computer.
    DeleteAll,
    /// Near and Far of a depth mask are right on the scale its map has now.
    Right(ClipId, Target),
}

/// What a maker is asked for.
pub struct Asked {
    pub clip: ClipId,
    pub target: Target,
    /// The original of the clip's media item, and what it is.
    pub path: PathBuf,
    pub file: Content,
    pub shows: Shows,
    pub mask: Mask,
    pub maps: Arc<Maps>,
}

/// The work, in a thread of its own.
pub type Work = Box<dyn FnOnce(&Control) -> Result<Made, String> + Send>;

/// What is made (its id goes into the mask at once), and the work; or why it cannot be.
pub type Maker = fn(&mut SpliceApp, Asked) -> Result<(About, Work), String>;

/// Who makes what a mask of `kind` reads.
fn maker(kind: Kind) -> Maker {
    match kind {
        Kind::Depth => crate::depth::maker,
        Kind::Subject => crate::subject::maker,
    }
}

const EXPORTING: &str = "An export is running or waiting, and may need the analyses: try again when it is done.";

/// How often a paused monitor is drawn again while an analysis runs, and what is kept looked at.
const LOOKS: Duration = Duration::from_secs(1);
/// How long the interface looks through analyses before an export is put in the queue.
const AT_ONCE: Duration = Duration::from_millis(200);

/// Of depths that were worked out for two parts of a film which do not touch.
pub(crate) const APART: &str = "Another part of this film was worked out apart, on a scale of its own: the same Near and \
                                Far are other distances there.";

/// The panels' state.
pub struct MapsPanel {
    store: Option<Arc<Maps>>,
    running: Option<Running>,
    /// How the last one ended.
    said: Option<Said>,
    /// What was put on another scale while this project was open.
    fitted: Vec<Fitted>,
    /// One for each mask whose row is open, and those that are being taken.
    looks: Vec<Look>,
    looking: Vec<(ValidProject, ClipId, Target, mpsc::Receiver<Look>)>,
    /// How long a row waits for its first look before it is drawn without (tests wait for all of it).
    #[doc(hidden)]
    pub patience: Duration,
    kept: Option<(Instant, Kept)>,
    /// "Delete analyses" was clicked once.
    confirm: bool,
    #[doc(hidden)]
    pub maker: fn(Kind) -> Maker,
    /// How often it was looked up how a mask stands (tests).
    #[doc(hidden)]
    pub looked: usize,
}

impl Default for MapsPanel {
    fn default() -> Self {
        let (store, running, said, fitted, kept) = (None, None, None, Vec::new(), None);
        let (looks, looking, patience) = (Vec::new(), Vec::new(), Duration::from_millis(5));
        MapsPanel { store, running, said, fitted, looks, looking, patience, kept, confirm: false, maker, looked: 0 }
    }
}

impl MapsPanel {
    fn look(&self, clip: &ClipId, target: Target) -> Option<&Look> {
        self.looks.iter().find(|l| (&l.clip, l.target) == (clip, target))
    }

    /// Whether what the monitor shows was made from another state of the map.
    fn keep(&mut self, look: Look) -> bool {
        let old = self.look(&look.clip, look.target);
        let other = old.is_some_and(|l| l.grown != look.grown);
        self.looks.retain(|l| (&l.clip, l.target) != (&look.clip, look.target));
        // (Of the rows that are not open any more.)
        let old = self.looks.len().saturating_sub(3);
        self.looks.drain(..old);
        self.looks.push(look);
        other
    }

    /// Nothing of the document that was open. (What was worked out is kept.)
    pub fn forget(&mut self) {
        (self.running, self.said) = (None, None);
        self.fitted.clear();
        self.look_again();
    }

    /// Looks at once at what there is of a map: something was just written.
    pub(crate) fn look_again(&mut self) {
        self.looks.clear();
        self.looking.clear();
    }

    /// Forgets how the last analysis of a mask ended.
    pub(crate) fn unsay(&mut self, clip: &ClipId, target: Target) {
        self.said = self.said.take().filter(|s| !s.is_of(clip, target));
    }
}

/// How the analysis for a mask ended.
struct Said {
    clip: ClipId,
    target: Target,
    text: String,
    /// It is a failure.
    bad: bool,
    /// It has put depths that were there on another scale: that, and which clips have to be looked at.
    fitted: Option<String>,
}

impl Said {
    fn is_of(&self, clip: &ClipId, target: Target) -> bool {
        (&self.clip, self.target) == (clip, target)
    }
}

struct Running {
    job: Making,
    map: String,
    fitted: Vec<Fitted>,
    clip: ClipId,
    target: Target,
    name: String,
    /// What it depends on: the file and the mask, without what may change meanwhile.
    media: [Option<String>; 3],
    of: (String, Option<Vec<splice_model::maps::Click>>),
    seen: ValidProject,
    drawn: Instant,
}

/// What the row shows, looked up again when the project or the map changes.
struct Look {
    project: ValidProject,
    clip: ClipId,
    target: Target,
    grown: Option<u64>,
    at: Instant,
    state: State,
    /// Why there can be none.
    never: Option<String>,
    /// Where what was clicked on was not found.
    lost: Lost,
    /// How long the rest takes, if that is known.
    takes: Option<Duration>,
    /// Another part of the file was worked out too, and does not touch this one.
    others: bool,
}

fn names_of(m: &Media) -> [Option<String>; 3] {
    [m.original_src.clone(), m.path.clone(), Some(m.src.clone())]
}

fn depends(m: &Mask) -> (String, Option<Vec<splice_model::maps::Click>>) {
    (m.shape.clone(), m.clicks.clone())
}

/// A mask as the panels call it.
fn name_of(clip: &Clip, target: Target) -> String {
    match target {
        Target::Mask(n) => format!("mask {}", n + 1),
        Target::Window(id) => {
            let name = splice_model::secondary::find(clip, id).map(crate::secondaries::name_of);
            format!("{} window", name.unwrap_or_default())
        }
    }
}

impl Running {
    /// What is done and for which mask, as the row of another one says it; `here`: of the same clip.
    fn says(&self, p: &Project, here: bool) -> String {
        let does = match Kind::of(&self.of.0) {
            Some(Kind::Subject) => "following the subject",
            _ => "working out the depth",
        };
        let clip = p.clip(&self.clip).filter(|_| !here).map(|c| splice_engine::maps::named(p, c));
        format!("{does} in {} ({})", clip.as_deref().unwrap_or("this clip"), self.name)
    }

    /// Why this is no longer what was asked for, in `p`.
    fn ended_by(&self, p: &Project) -> Option<&'static str> {
        let Some(clip) = p.clip(&self.clip) else { return Some("its clip is gone") };
        let Ok((_, media)) = Shows::of(p, &self.clip) else { return Some("its clip has no picture of a file now") };
        if names_of(media) != self.media {
            return Some("the clip shows another file now");
        }
        let Some(mask) = self.target.of(clip) else { return Some("the mask is gone") };
        (depends(mask) != self.of).then_some("the mask was changed")
    }
}

impl SpliceApp {
    /// The maps the monitor, the exports and the panels share.
    pub fn shared_maps(&mut self) -> Arc<Maps> {
        let root = self.config_dir.join("maps");
        self.maps.store.get_or_insert_with(|| Maps::new(root)).clone()
    }

    /// Runs one of the row's commands.
    pub(crate) fn map_edit(&mut self, e: MapEdit) -> Result<(), String> {
        match e {
            MapEdit::Make(clip, target) => return self.map_start(clip, target),
            MapEdit::Stop => self.maps.running.iter().for_each(|r| r.job.stop()),
            // (What this run has made may be just what an export is drawing with.)
            MapEdit::Cancel if self.queue.unfinished() > 0 => return Err(format!("{EXPORTING} Stop keeps them.")),
            MapEdit::Cancel => self.maps.running.iter().for_each(|r| r.job.cancel()),
            MapEdit::Right(clip, target) => {
                self.maps.fitted.iter_mut().for_each(|f| f.right.push((clip.clone(), target)));
            }
            MapEdit::DeleteAll => {
                if self.maps.running.is_some() {
                    return Err("An analysis is running: stop it first.".into());
                }
                if self.queue.unfinished() > 0 {
                    return Err(EXPORTING.into());
                }
                let maps = self.shared_maps();
                let deleted = maps.delete_all();
                (self.maps.kept, self.maps.confirm) = (None, false);
                self.maps.look_again();
                self.map_redraw();
                self.maps.fitted.clear();
                deleted.map_err(|e| format!("Not all analyses could be deleted: {e}"))?;
                self.notify("The analyses are deleted. Masks that used one select nothing until it is made again.");
            }
        }
        Ok(())
    }

    fn map_redraw(&mut self) {
        self.depth.look_again();
        self.program.renderer.redraw();
        self.program_force = true;
    }

    /// What a maker is asked for, for a mask of a clip; and which file the clip shows.
    pub(crate) fn map_asked(&mut self, id: &ClipId, target: Target) -> Result<(Asked, [Option<String>; 3]), String> {
        let p = self.doc.project().clone();
        let clip = p.clip(id).cloned().ok_or("That clip is gone.")?;
        if p.track_locked(&clip.kind, clip.track) {
            return Err(format!("Unlock {} track {} before editing.", clip.kind.as_str(), clip.track.index()));
        }
        let mask = target.of(&clip).cloned().ok_or("This mask or window is not there any more.")?;
        let (shows, media) = Shows::of(&p, id)?;
        let file = self.resolve_media(media);
        let path = file.and_then(|f| f.original().map(Path::to_path_buf));
        let path = path.ok_or_else(|| format!("The original of {} is not here: relink it first.", media.name))?;
        let content = Content::of(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let maps = self.shared_maps();
        let asked = Asked { clip: id.clone(), target, path, file: content, shows, mask, maps };
        Ok((asked, names_of(media)))
    }

    fn map_start(&mut self, id: ClipId, target: Target) -> Result<(), String> {
        if self.maps.running.is_some() {
            return Err("Another analysis is running: stop it first.".into());
        }
        let (asked, media) = self.map_asked(&id, target)?;
        let (mask, source) = (asked.mask.clone(), asked.shows.range());
        let kind = Kind::of(&mask.shape).ok_or("This mask is not made from the picture.")?;
        let clip = self.doc.project().clip(&id).cloned().ok_or("That clip is gone.")?;
        let (about, work) = (self.maps.maker)(kind)(self, asked)?;
        let map = Some(MapRef { id: about.id(), source, extra: Default::default() });
        if mask.map != map {
            // (Near and Far of a mask that has had no depths, or others, were not set on a scale of these.)
            let its = self.maps.fitted.iter_mut().filter(|f| mask.map.as_ref().is_none_or(|m| m.id != f.map));
            its.for_each(|f| f.right.push((id.clone(), target)));
            self.edit(|p, ctx, _| {
                crate::grade::edit_clip(p, &id, ctx, |c| {
                    target.of_mut(c).into_iter().for_each(|m| m.map = map.clone());
                })
            })?;
        }
        self.maps.running = Some(Running {
            job: Making::start(work)?,
            map: about.id(),
            fitted: Vec::new(),
            name: name_of(&clip, target),
            media,
            of: depends(&mask),
            seen: self.doc.project().clone(),
            drawn: Instant::now(),
            clip: id,
            target,
        });
        self.maps.said = None;
        self.maps.look_again();
        Ok(())
    }

    /// The clip and mask something is being worked out for.
    pub(crate) fn map_for(&self) -> Option<(&ClipId, Target)> {
        self.maps.running.as_ref().map(|r| (&r.clip, r.target))
    }

    /// Whether something is being worked out, and how far it is.
    pub fn map_progress(&self) -> Option<(usize, usize)> {
        self.maps.running.as_ref().map(|r| r.job.progress())
    }

    /// Each frame: takes in what has ended, and shows the monitor's frame when it may be there.
    pub(crate) fn take_map(&mut self, ctx: &egui::Context) {
        if self.maps.running.is_some() {
            ctx.request_repaint_after(Duration::from_millis(100));
            self.take_followed();
        }
    }

    /// The same without a window.
    pub(crate) fn take_followed(&mut self) {
        self.take_fitted();
        let Some(r) = self.maps.running.as_mut() else { return };
        let p = self.doc.project();
        if !ValidProject::ptr_eq(&r.seen, p) {
            r.seen = p.clone();
            if let Some(why) = r.ended_by(p) {
                let text = format!("The analysis for {} was stopped: {why}. What it had done is kept.", r.name);
                let ended = self.maps.running.take().map(|r| r.fitted);
                self.maps.fitted.extend(ended.into_iter().flatten());
                self.notify_failure(text);
                return;
            }
        }
        if let Some(result) = r.job.take() {
            self.map_ended(result);
        } else if r.drawn.elapsed() > LOOKS {
            r.drawn = Instant::now();
            if self.transport.rate == 0.0 {
                self.map_redraw();
            }
        }
    }

    /// What was put on another scale since the last look, with what the project is like now.
    fn take_fitted(&mut self) {
        let Some(r) = &self.maps.running else { return };
        let new = r.job.fitted().split_off(r.fitted.len());
        if new.is_empty() {
            return;
        }
        // (That is told by the clips that are open, if the whole cannot be put together.)
        let project = self.doc.root_project().unwrap_or_else(|_| self.doc.project().clone());
        if let Some(r) = &mut self.maps.running {
            let one = |times| Fitted { map: r.map.clone(), times, project: project.clone(), right: Vec::new() };
            r.fitted.extend(new.into_iter().map(one));
        }
    }

    /// Whether the depths that a clip's mask reads are on another scale than when its Near and Far were set.
    pub fn map_is_fitted(&self, p: &Project, clip: &Clip, target: Target) -> bool {
        let running = self.maps.running.iter().flat_map(|r| &r.fitted);
        self.maps.fitted.iter().chain(running).any(|f| f.is_for(p, clip, target))
    }

    /// The end of the one that ran, in words; or why it failed.
    fn map_ended(&mut self, result: Result<Made, String>) -> Option<Result<String, String>> {
        self.take_fitted();
        let mut r = self.maps.running.take()?;
        if result.as_ref().is_err_and(|e| e == maps::CANCELLED) {
            // (It has taken them back.)
            r.fitted.clear();
        }
        let fitted = (!r.fitted.is_empty()).then(|| {
            let p = self.doc.root_project().unwrap_or_else(|_| self.doc.project().clone());
            match fitted::named(&r.fitted, &p) {
                None => FITTED.to_string(),
                Some(clips) => format!("{FITTED} Look at Near and Far of {clips}."),
            }
        });
        self.maps.fitted.append(&mut r.fitted);
        self.maps.kept = None;
        self.maps.look_again();
        self.map_redraw();
        let said = match result {
            // (Of several things one may have gone all the way, and no frame has all of them.)
            Ok(made) if made.stopped && made.frames == 0 => Ok("Stopped. It goes on from there.".to_string()),
            Ok(made) if made.stopped => Ok(format!("Stopped: {} frames are kept. It goes on from there.", made.frames)),
            Ok(made) if made.frames == 0 => Ok("Everything the clip shows was there already.".to_string()),
            Ok(made) => Ok(format!("{} frames worked out.", made.frames)),
            Err(e) if e == maps::CANCELLED => Ok(e),
            Err(e) => Err(e),
        };
        let (text, bad) = match &said {
            Ok(t) => (t.clone(), false),
            Err(e) => (e.clone(), true),
        };
        let also = fitted.iter().map(|f| format!(" {f}")).collect::<String>();
        match bad {
            true => self.notify_failure(format!("{text}{also}")),
            false => self.notify(format!("{}: {text}{also}", sentence(&r.name))),
        }
        self.maps.said = Some(Said { clip: r.clip, target: r.target, text, bad, fitted });
        Some(said)
    }

    /// Why an export of what is drawn at `frames` of `p`, a project in the folder `base`, cannot be made: a
    /// mask has nothing to read, or has lost what it hides and nobody agreed to that. (As far as that is
    /// known at once: the export goes through a long analysis itself, before it begins.)
    fn maps_ready(&mut self, p: &Project, base: Option<&Path>, frames: (i64, i64)) -> Result<(), String> {
        let maps = self.shared_maps();
        let find = |m: &Media| self.proxies.view().find(m, base)?.original().map(Path::to_path_buf);
        let began = Instant::now();
        let ready = maps::check(p, Some(&maps), &find, frames, &|| began.elapsed() < AT_ONCE);
        // (A look that did not come to the end asks nothing: the export's own does.)
        if ready != Ok(false) {
            self.tell_lost(p, frames);
        }
        ready.map(|_| ())
    }

    /// Why the last analysis of a mask failed, if it did.
    pub(crate) fn map_failure(&self, clip: &ClipId, target: Target) -> Option<String> {
        let last = self.maps.said.as_ref().filter(|s| s.is_of(clip, target) && s.bad)?;
        Some(last.text.clone())
    }

    /// What the last analysis of a mask has put on another scale, in words.
    pub(crate) fn map_fitted(&self, clip: &ClipId, target: Target) -> Option<&str> {
        self.maps.said.as_ref().filter(|s| s.is_of(clip, target))?.fitted.as_deref()
    }

    /// Whether another part of the clip's file was worked out too, and does not touch what the clip shows:
    /// a depth there has another scale.
    pub(crate) fn map_others(&mut self, clip: &ClipId, target: Target) -> bool {
        let p = self.doc.project().clone();
        p.clip(clip).and_then(|c| self.map_look(&p, c, target)).is_some_and(|l| l.others)
    }

    /// The sequence that an export with these settings draws, and which frames.
    pub(crate) fn export_draws(&self, s: &ExportSettings) -> Option<(ValidProject, (i64, i64))> {
        let selection: Vec<ClipId> = self.selection.iter().cloned().collect();
        crate::export::drawn(self.doc.project(), &selection, s)
    }

    /// The same for an export of the open sequence with these settings; what lost its place is asked about in the
    /// same question ([`crate::standing`]).
    pub(crate) fn export_maps_ready(&mut self, s: &ExportSettings) -> Result<(), String> {
        let Some((p, frames)) = self.export_draws(s) else { return Ok(()) };
        let base = self.doc.base_dir().map(Path::to_path_buf);
        self.know_upright(&p, base.as_deref());
        if s.lost {
            self.agree_lost(&p, frames)?;
        }
        let ready = self.maps_ready(&p, base.as_deref(), frames);
        crate::standing::asks_too(ready, self.not_agreed(&p, base.as_deref(), frames, s.lost))
    }

    /// The same for the one at `i` in the render queue, of its own project. `agreed`: to what was lost.
    /// (What lost its place in it was agreed to when it was added, and it is as it was then.)
    pub(crate) fn job_maps_ready(&mut self, i: usize, agreed: bool) -> Result<(), String> {
        self.know_job(i);
        let job = &self.queue.jobs[i];
        let Some((p, frames)) = job.drawn() else { return Ok(()) };
        let base = job.base().map(Path::to_path_buf);
        // (To what they were told of: a file may have been there again only since.)
        if agreed && self.not_agreed(&p, base.as_deref(), frames, true).is_empty() {
            let yes = self.told_upright(&p, base.as_deref());
            self.queue.jobs[i].right_upright(&yes);
        }
        let stands = self.job_stands(i);
        if agreed {
            self.agree_lost(&p, frames)?;
        }
        crate::standing::asks_too(self.maps_ready(&p, base.as_deref(), frames), stands)
    }

    /// How what a mask or window of a clip reads stands.
    pub fn map_stands(&mut self, clip: &ClipId, target: Target) -> Option<State> {
        let p = self.doc.project().clone();
        self.map_look(&p, p.clip(clip)?, target).map(|l| l.state)
    }

    /// Where a magic mask has lost something.
    pub fn map_lost(&mut self, clip: &ClipId, target: Target) -> Lost {
        let p = self.doc.project().clone();
        let look = p.clip(clip).and_then(|c| self.map_look(&p, c, target));
        look.map(|l| l.lost.clone()).unwrap_or_default()
    }

    /// The look at a mask, which is taken now if there is none.
    fn map_look(&mut self, p: &ValidProject, clip: &Clip, target: Target) -> Option<&Look> {
        if !self.map_looked(p, clip, target) {
            let look = self.map_ask(p, clip, target)?();
            self.map_keep(look);
        }
        self.maps.look(&clip.id, target)
    }

    fn map_keep(&mut self, look: Look) {
        // (Another window of Splice may have worked on it.)
        if self.maps.keep(look) {
            self.map_redraw();
        }
    }

    /// The same for a row. It is taken beside the interface (of an hour of film it takes a while); until it is
    /// there the one before is shown. Two rows may be open, a mask's and a window's.
    fn map_row(&mut self, ctx: &egui::Context, p: &ValidProject, clip: &Clip, target: Target) -> Option<&Look> {
        let its = |l: &(ValidProject, ClipId, Target, _)| (&l.1, l.2) == (&clip.id, target);
        if !self.map_looked(p, clip, target) {
            // (One of the project as it was a moment ago is no use.)
            self.maps.looking.retain(|l| !its(l) || ValidProject::ptr_eq(&l.0, p));
            let mut wait = Duration::ZERO;
            if !self.maps.looking.iter().any(its) {
                let look = self.map_ask(p, clip, target)?;
                let (to, from) = mpsc::channel();
                let ctx = ctx.clone();
                let work = move || {
                    let _ = to.send(look());
                    ctx.request_repaint();
                };
                std::thread::Builder::new().name("splice-map-look".into()).spawn(work).ok()?;
                self.maps.looking.push((p.clone(), clip.id.clone(), target, from));
                wait = self.maps.patience;
            }
            let n = self.maps.looking.iter().position(its)?;
            if let Ok(look) = self.maps.looking[n].3.recv_timeout(wait) {
                self.maps.looking.remove(n);
                self.map_keep(look);
            }
        }
        self.maps.look(&clip.id, target)
    }

    /// Whether it is known how a mask stands.
    fn map_looked(&mut self, p: &ValidProject, clip: &Clip, target: Target) -> bool {
        let Some(mask) = target.of(clip) else { return false };
        let (maps, busy) = (self.shared_maps(), self.maps.running.is_some());
        let its = |l: &&mut Look| (&l.clip, l.target) == (&clip.id, target) && ValidProject::ptr_eq(&l.project, p);
        let Some(l) = self.maps.looks.iter_mut().find(its) else { return false };
        if busy || l.at.elapsed() < LOOKS {
            return true;
        }
        l.at = Instant::now();
        mask.map.as_ref().and_then(|m| maps.state(&m.id)) == l.grown
    }

    /// What looks how a mask stands.
    fn map_ask(
        &mut self,
        p: &ValidProject,
        clip: &Clip,
        target: Target,
    ) -> Option<impl FnOnce() -> Look + Send + 'static> {
        let mask = target.of(clip)?.clone();
        let maps = self.shared_maps();
        self.maps.looked += 1;
        let shows = Shows::of(p, &clip.id);
        let file = shows.as_ref().ok().and_then(|(_, m)| self.resolve_media(m)?.original().map(PathBuf::from));
        let shows = shows.map(|s| s.0);
        let (project, clip) = (p.clone(), clip.id.clone());
        Some(move || {
            let grown = mask.map.as_ref().and_then(|m| maps.state(&m.id));
            let file = file.and_then(|f| Content::of(&f).ok());
            let state = maps::state(&project, &clip, &mask, &maps, file.as_ref(), None);
            let lost = splice_engine::subject::lost(&project, &clip, &mask, &maps, None);
            let depth = mask.shape == splice_model::maps::DEPTH;
            let takes = shows.as_ref().ok().map(|shows| {
                let left = match state {
                    State::Whole | State::Never => 0,
                    State::Lacking(n) => n,
                    _ => shows.times(None).count(),
                };
                match depth {
                    true => crate::depth::takes(left),
                    false => splice_engine::subject::takes(shows, mask.clicks.as_deref().unwrap_or_default(), left),
                }
            });
            let map = mask.map.as_ref().filter(|_| depth && matches!(state, State::Whole | State::Lacking(_)));
            let others = map.zip(shows.as_ref().ok()).is_some_and(|(m, s)| maps.others(&m.id, s.times(None)));
            let (never, at) = (shows.err(), Instant::now());
            Look { project, clip, target, grown, at, state, never, lost, takes, others }
        })
    }

    /// The row of a mask or window (`id`'s, as the project has it) that is made from the picture.
    pub(crate) fn map_ui(&mut self, ui: &mut Ui, id: &ClipId, target: Target) {
        let p = self.doc.project().clone();
        let Some(clip) = p.clip(id).cloned() else { return };
        let Some(mask) = target.of(&clip) else { return };
        let Some(kind) = Kind::of(&mask.shape) else { return };
        if kind == Kind::Subject && !self.subject_ui(ui, id, target, mask) {
            return;
        }
        let look = self.map_row(ui.ctx(), &p, &clip, target);
        let look = look.map(|l| (l.state, l.never.clone(), l.lost.clone(), l.takes, l.others));
        let name = name_of(&clip, target);
        let small = |t: String| egui::Label::new(RichText::new(t).small().color(theme::MUTED)).wrap();
        let warn = |t: String| egui::Label::new(RichText::new(t).small().color(theme::WARN)).wrap();
        let mut edits = Vec::new();
        if let Some(r) = &self.maps.running {
            let (done, of) = r.job.progress();
            let own = r.clip == *id && r.target == target;
            let other = if own { String::new() } else { r.says(&p, *id == r.clip) };
            if !own {
                ui.add(small(format!("{}. This one can be worked out after that.", sentence(&other))));
            }
            let text = match r.job.waits() {
                true => "It goes on when the export is done".to_string(),
                false if !own => format!("{done} of {of} frames"),
                false if kind == Kind::Subject => format!("Following… {done} of {of} frames"),
                false => format!("Analyzing… {done} of {of} frames"),
            };
            ui.add(egui::ProgressBar::new(done as f32 / of as f32).text(text));
            ui.horizontal(|ui| {
                // (Beside another mask's row they say that it is that other work they end.)
                let mut end = |does: &str, tip: &str| {
                    let label = if own { does.to_string() } else { format!("{does} {other}") };
                    let b = ui.button(if own { does.to_string() } else { format!("{does} that one") });
                    b.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &label));
                    b.on_hover_text(if own { tip.to_string() } else { format!("{label}. {tip}") }).clicked()
                };
                if end("Stop", "What was worked out so far is kept.") {
                    edits.push(MapEdit::Stop);
                }
                if end("Cancel", "Nothing of this run is kept.") {
                    edits.push(MapEdit::Cancel);
                }
            });
        } else if let Some((state, never, lost, takes, others)) = look {
            let what = kind.name();
            let nothing = "the mask selects nothing";
            let text = match state {
                State::Never => never.unwrap_or_default(),
                State::Whole => String::new(),
                State::Lacking(n) if kind == Kind::Subject => {
                    let s = if n == 1 { "" } else { "s" };
                    format!("Not followed through {n} frame{s} yet: {nothing} there.")
                }
                State::Lacking(n) => {
                    format!("The {what} is not worked out for {n} frames of the clip: {nothing} there.")
                }
                State::Missing | State::Unclicked => {
                    format!("The {what} is not worked out yet on this computer: until then {nothing}.")
                }
                State::OutOfDate => format!(
                    "The {what} was worked out before the mask was changed: the monitor shows the old one, and an \
                     export waits for the new one."
                ),
                State::OtherVersion => format!(
                    "The {what} was worked out by another version of Splice: the monitor shows that one, and an \
                     export waits for the new one."
                ),
                State::OtherFile => {
                    format!("The clip shows another file than the {what} was worked out from: {nothing}.")
                }
            };
            let label = (!matches!(state, State::Whole | State::Never)).then_some(kind.button());
            if !text.is_empty() {
                let long = takes.filter(|_| label.is_some()).map(crate::subject::about);
                let work = if kind == Kind::Subject { "follow it" } else { "work it out" };
                ui.add(warn(long.map_or(text.clone(), |l| format!("{text} To {work} takes {l}."))));
            }
            if others {
                ui.add(small(APART.into()));
            }
            if !lost.is_empty() {
                self.lost_ui(ui, mask.clicks.as_deref().unwrap_or_default(), &lost, &name);
            }
            if let Some(label) = label {
                let b = ui.button(label);
                b.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, format!("{label} for {name}")));
                let tip = "Works on the processor, beside your other work. It can be stopped and goes on later.";
                if b.on_hover_text(tip).clicked() {
                    match kind {
                        // (This asks for the model first.)
                        Kind::Subject => {
                            let follow = crate::subject::SubjectEdit::Follow(id.clone(), target);
                            self.pending.push(Command::Subject(follow));
                        }
                        Kind::Depth => edits.push(MapEdit::Make(id.clone(), target)),
                    }
                }
            }
        }
        if kind == Kind::Depth {
            self.depth_row(ui, &clip, target);
        }
        if let Some(s) = self.maps.said.as_ref().filter(|s| s.is_of(id, target)) {
            ui.add(if s.bad { warn(s.text.clone()) } else { small(s.text.clone()) });
        }
        if self.map_is_fitted(&p, &clip, target) {
            ui.add(warn(fitted::HERE.into()));
            let b =
                ui.small_button(fitted::RIGHT).on_hover_text("Near and Far take what they should: say no more of it");
            if b.clicked() {
                edits.push(MapEdit::Right(id.clone(), target));
            }
        }
        // (By their own values: with keyframes they may cross somewhere all the same.)
        if kind == Kind::Depth && mask.near.unwrap_or(0.0) > mask.far.unwrap_or(100.0) {
            ui.add(warn("Near is farther away than Far: there is nothing between them to select.".into()));
        }
        self.kept_ui(ui, &mut edits);
        self.pending.extend(edits.into_iter().map(Command::Map));
    }

    /// How much of the disk all analyses take, and a way to be rid of them.
    fn kept_ui(&mut self, ui: &mut Ui, edits: &mut Vec<MapEdit>) {
        let every = if self.maps.running.is_some() { 5 * LOOKS } else { 60 * LOOKS };
        if self.maps.kept.is_none_or(|k| k.0.elapsed() > every) {
            self.maps.kept = Some((Instant::now(), self.shared_maps().kept()));
        }
        let kept = self.maps.kept.map(|k| k.1).unwrap_or_default();
        if kept.maps == 0 || self.maps.running.is_some() {
            self.maps.confirm = false;
            return;
        }
        ui.horizontal_wrapped(|ui| {
            let n = if kept.maps == 1 { "1 analysis".into() } else { format!("{} analyses", kept.maps) };
            let size = crate::dialogs::size_text(kept.bytes);
            ui.label(RichText::new(format!("{n} on this computer, {size}")).small().color(theme::MUTED));
            if !self.maps.confirm {
                let tip = "Of all projects. Masks that use one select nothing until it is made again.";
                self.maps.confirm = ui.small_button("Delete analyses…").on_hover_text(tip).clicked();
                return;
            }
            if ui.small_button("Delete them all").clicked() {
                edits.push(MapEdit::DeleteAll);
            }
            if ui.small_button("Keep them").clicked() {
                self.maps.confirm = false;
            }
        });
    }
}

/// With a capital.
fn sentence(s: &str) -> String {
    let mut c = s.chars();
    c.next().map_or_else(String::new, |f| f.to_uppercase().chain(c).collect())
}

/// What a mask keeps when it gets another shape and either is made from the picture: how its edge
/// is, not where it was.
pub(crate) fn reshaped(old: Mask, new: Mask) -> Mask {
    let Mask { feather, expansion, opacity, invert, enabled, .. } = old;
    Mask { feather, expansion, opacity, invert, enabled, ..new }
}
