//! Masks made from the picture (`depth`, `subject`) in the panels: the row under an open one that
//! says whether what it reads is worked out for the clip and starts, stops and deletes that; and
//! the one analysis that runs.
//!
//! The store and the job are [`splice_engine::maps`]'. What an analysis does is its maker's
//! ([`maker`]: one for each shape), which is given the file, what of it the clip shows and the
//! mask. The mask names its map as soon as the work starts (one undo step): what is there is drawn
//! while the rest is made, and what was stopped or lost goes on from there.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use egui::{RichText, Ui};
use splice_engine::maps::{self, About, Content, Control, Kept, Kind, Made, Making, Maps, Shows, State};
use splice_model::maps::MapRef;
use splice_model::schema::{Clip, Mask, Media};
use splice_model::track::Target;
use splice_model::{ClipId, Project, ValidProject};

use crate::app::SpliceApp;
use crate::commands::Command;
use crate::export::ExportSettings;
use crate::theme;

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
}

/// What a maker is asked for.
pub struct Asked {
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
        Kind::Depth => |_, _| Err("This version of Splice cannot work out a picture's depth yet.".into()),
        Kind::Subject => |_, _| Err("This version of Splice cannot find a subject in the picture yet.".into()),
    }
}

const EXPORTING: &str = "An export is running or waiting, and may need the analyses: try again when it is done.";

/// How often a paused monitor is drawn again while an analysis runs, and what is kept looked at.
const LOOKS: Duration = Duration::from_secs(1);

/// The panels' state.
pub struct MapsPanel {
    store: Option<Arc<Maps>>,
    running: Option<Running>,
    /// How the last one ended, for this mask; whether that is a failure.
    said: Option<(ClipId, Target, String, bool)>,
    /// One for each mask whose row is open.
    looks: Vec<Look>,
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
        let (store, running, said, kept) = (None, None, None, None);
        MapsPanel { store, running, said, looks: Vec::new(), kept, confirm: false, maker, looked: 0 }
    }
}

impl MapsPanel {
    /// Nothing of the document that was open. (What was worked out is kept.)
    pub fn forget(&mut self) {
        (self.running, self.said) = (None, None);
        self.looks.clear();
    }
}

struct Running {
    job: Making,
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
                self.maps.looks.clear();
                self.map_redraw();
                deleted.map_err(|e| format!("Not all analyses could be deleted: {e}"))?;
                self.notify("The analyses are deleted. Masks that used one select nothing until it is made again.");
            }
        }
        Ok(())
    }

    fn map_redraw(&mut self) {
        self.program.renderer.redraw();
        self.program_force = true;
    }

    fn map_start(&mut self, id: ClipId, target: Target) -> Result<(), String> {
        if self.maps.running.is_some() {
            return Err("Another analysis is running: stop it first.".into());
        }
        let p = self.doc.project().clone();
        let clip = p.clip(&id).cloned().ok_or("That clip is gone.")?;
        if p.track_locked(&clip.kind, clip.track) {
            return Err(format!("Unlock {} track {} before editing.", clip.kind.as_str(), clip.track.index()));
        }
        let mask = target.of(&clip).cloned().ok_or("This mask or window is not there any more.")?;
        let kind = Kind::of(&mask.shape).ok_or("This mask is not made from the picture.")?;
        let (shows, media) = Shows::of(&p, &id)?;
        let file = self.resolve_media(media);
        let path = file.and_then(|f| f.original().map(Path::to_path_buf));
        let path = path.ok_or_else(|| format!("The original of {} is not here: relink it first.", media.name))?;
        let content = Content::of(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let maps = self.shared_maps();
        let source = shows.range();
        let asked = Asked { path, file: content, shows, mask: mask.clone(), maps };
        let (about, work) = (self.maps.maker)(kind)(self, asked)?;
        let map = Some(MapRef { id: about.id(), source, extra: Default::default() });
        if mask.map != map {
            self.edit(|p, ctx, _| {
                crate::grade::edit_clip(p, &id, ctx, |c| {
                    target.of_mut(c).into_iter().for_each(|m| m.map = map.clone());
                })
            })?;
        }
        self.maps.running = Some(Running {
            job: Making::start(work)?,
            name: name_of(&clip, target),
            media: names_of(media),
            of: depends(&mask),
            seen: self.doc.project().clone(),
            drawn: Instant::now(),
            clip: id,
            target,
        });
        self.maps.said = None;
        self.maps.looks.clear();
        Ok(())
    }

    /// Whether something is being worked out, and how far it is.
    pub fn map_progress(&self) -> Option<(usize, usize)> {
        self.maps.running.as_ref().map(|r| r.job.progress())
    }

    /// Each frame: takes in what has ended, and shows the monitor's frame when it may be there.
    pub(crate) fn take_map(&mut self, ctx: &egui::Context) {
        let Some(r) = self.maps.running.as_mut() else { return };
        ctx.request_repaint_after(Duration::from_millis(100));
        let p = self.doc.project();
        if !ValidProject::ptr_eq(&r.seen, p) {
            r.seen = p.clone();
            if let Some(why) = r.ended_by(p) {
                let text = format!("The analysis for {} was stopped: {why}. What it had done is kept.", r.name);
                self.maps.running = None;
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

    /// The end of the one that ran, in words; or why it failed.
    fn map_ended(&mut self, result: Result<Made, String>) -> Option<Result<String, String>> {
        let r = self.maps.running.take()?;
        self.maps.kept = None;
        self.maps.looks.clear();
        self.map_redraw();
        let said = match result {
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
        match bad {
            true => self.notify_failure(text.clone()),
            false => self.notify(format!("{}: {text}", sentence(&r.name))),
        }
        self.maps.said = Some((r.clip, r.target, text, bad));
        Some(said)
    }

    /// Why an export of what is drawn at `frames` of `p`, a project in the folder `base`, cannot be made: a
    /// mask has nothing to read.
    fn maps_ready(&mut self, p: &Project, base: Option<&Path>, frames: (i64, i64)) -> Result<(), String> {
        let maps = self.shared_maps();
        let find = |m: &Media| self.proxies.view().find(m, base)?.original().map(Path::to_path_buf);
        maps::check_known(p, Some(&maps), &find, frames)
    }

    /// The same for an export of the open sequence with these settings.
    pub(crate) fn export_maps_ready(&mut self, s: &ExportSettings) -> Result<(), String> {
        let selection: Vec<ClipId> = self.selection.iter().cloned().collect();
        let Some((p, frames)) = crate::export::drawn(self.doc.project(), &selection, s) else { return Ok(()) };
        let base = self.doc.base_dir().map(Path::to_path_buf);
        self.maps_ready(&p, base.as_deref(), frames)
    }

    /// The same for the one at `i` in the render queue, of its own project.
    pub(crate) fn job_maps_ready(&mut self, i: usize) -> Result<(), String> {
        let job = &self.queue.jobs[i];
        let Some((p, frames)) = job.drawn() else { return Ok(()) };
        let base = job.base().map(Path::to_path_buf);
        self.maps_ready(&p, base.as_deref(), frames)
    }

    /// How what a mask or window of a clip reads stands.
    pub fn map_stands(&mut self, clip: &ClipId, target: Target) -> Option<State> {
        let p = self.doc.project().clone();
        self.map_look(&p, p.clip(clip)?, target).map(|l| l.state)
    }

    /// The same for a row. Two rows may be open, a mask's and a window's.
    fn map_look(&mut self, p: &ValidProject, clip: &Clip, target: Target) -> Option<&Look> {
        let mask = target.of(clip)?;
        let maps = self.shared_maps();
        let busy = self.maps.running.is_some();
        let grown = || mask.map.as_ref().and_then(|m| maps.state(&m.id));
        self.maps.looks.retain(|l| ValidProject::ptr_eq(&l.project, p));
        if let Some(n) = self.maps.looks.iter().position(|l| (&l.clip, l.target) == (&clip.id, target)) {
            let l = &mut self.maps.looks[n];
            let new = !busy && l.at.elapsed() >= LOOKS && {
                l.at = Instant::now();
                grown() != l.grown
            };
            if !new {
                return self.maps.looks.get(n);
            }
            self.maps.looks.remove(n);
        }
        self.maps.looked += 1;
        let shows = Shows::of(p, &clip.id);
        let file = shows.as_ref().ok().and_then(|(_, m)| self.resolve_media(m)?.original().map(PathBuf::from));
        let file = file.and_then(|f| Content::of(&f).ok());
        let state = maps::state(p, &clip.id, mask, &maps, file.as_ref(), None);
        let (project, id, grown) = (p.clone(), clip.id.clone(), grown());
        let never = shows.err();
        self.maps.looks.push(Look { project, clip: id, target, grown, at: Instant::now(), state, never });
        self.maps.looks.last()
    }

    /// The row of a mask or window (`id`'s, as the project has it) that is made from the picture.
    pub(crate) fn map_ui(&mut self, ui: &mut Ui, id: &ClipId, target: Target) {
        let p = self.doc.project().clone();
        let Some(clip) = p.clip(id).cloned() else { return };
        let Some(mask) = target.of(&clip) else { return };
        let Some(kind) = Kind::of(&mask.shape) else { return };
        let look = self.map_look(&p, &clip, target).map(|l| (l.state, l.never.clone()));
        let name = name_of(&clip, target);
        let small = |t: String| egui::Label::new(RichText::new(t).small().color(theme::MUTED)).wrap();
        let warn = |t: String| egui::Label::new(RichText::new(t).small().color(theme::WARN)).wrap();
        let mut edits = Vec::new();
        if let Some(r) = &self.maps.running {
            let (done, of) = r.job.progress();
            let whose = if r.clip == *id && r.target == target { String::new() } else { format!(" for {}", r.name) };
            let text = match r.job.waits() {
                true => "It goes on when the export is done".to_string(),
                false => format!("Analyzing{whose}… {done} of {of} frames"),
            };
            ui.add(egui::ProgressBar::new(done as f32 / of as f32).text(text));
            ui.horizontal(|ui| {
                if ui.button("Stop").on_hover_text("What was worked out so far is kept").clicked() {
                    edits.push(MapEdit::Stop);
                }
                if ui.button("Cancel").on_hover_text("Nothing of this run is kept").clicked() {
                    edits.push(MapEdit::Cancel);
                }
            });
        } else if let Some((state, never)) = look {
            let what = kind.name();
            let nothing = "the mask selects nothing";
            let text = match state {
                State::Never => never.unwrap_or_default(),
                State::Whole => String::new(),
                State::Lacking(n) => {
                    format!("The {what} is not worked out for {n} frames of the clip: {nothing} there.")
                }
                State::Missing => {
                    format!("The {what} is not worked out yet on this computer: until then {nothing}.")
                }
                State::OutOfDate => format!(
                    "The {what} was worked out before the mask was changed: the monitor shows the old one, and an \
                     export waits for the new one."
                ),
                State::OtherFile => {
                    format!("The clip shows another file than the {what} was worked out from: {nothing}.")
                }
            };
            let label = (!matches!(state, State::Whole | State::Never)).then_some(kind.button());
            if !text.is_empty() {
                ui.add(warn(text));
            }
            if let Some(label) = label {
                let b = ui.button(label);
                b.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, format!("{label} for {name}")));
                let tip = "Works on the processor, beside your other work. It can be stopped and goes on later.";
                if b.on_hover_text(tip).clicked() {
                    edits.push(MapEdit::Make(id.clone(), target));
                }
            }
        }
        if let Some((.., text, bad)) = self.maps.said.as_ref().filter(|s| (&s.0, s.1) == (id, target)) {
            ui.add(if *bad { warn(text.clone()) } else { small(text.clone()) });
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
