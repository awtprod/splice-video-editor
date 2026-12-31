//! Tracking in the panels: the row under an open mask (effect controls) and under a
//! correction's window (colour page), and the one thing that is being followed.
//!
//! The work is [`splice_engine::track`]'s, in its own thread and on the original's pictures. The
//! interface asks how far it is each frame ([`SpliceApp::take_tracking`]), forgets it when the
//! clip shows another part of its file, another file, or the mask is not what it was, and makes
//! the result one edit (one undo step), never in the middle of a drag: what a drag holds is the
//! clip's effects or grade as they were when it began, and letting go would lose the track.
//!
//! The user's own place, size and keyframes of a mask stay as they are: the track moves the
//! mask from there ([`SpliceApp::mask_map`] does the same to its handles). One dragged back on the
//! thing at a frame and tracked on from there is another matter: what was tracked beyond that
//! frame stays where it was drawn before the drag. The project remembers it
//! ([`splice_model::track::Moved`]).
//!
//! The monitor goes along while it works: the playhead, and the mask on the thing, a few times a
//! second, until the user goes elsewhere.

use std::sync::Arc;
use std::time::{Duration, Instant};

use egui::{RichText, Ui};
use splice_engine::track::{self as engine, Ended, OTHER_FILE, Shown, Tracking, Way};
use splice_model::schema::{Clip, Marks, Media};
use splice_model::track::{Target, Track};
use splice_model::{ClipId, Project, Time, ValidProject};

use crate::app::SpliceApp;
use crate::commands::Command;
use crate::effects::PictureMap;
use crate::icons::{self, Icon};
use crate::theme;

/// What the track row does.
#[derive(Clone, Debug, PartialEq)]
pub enum TrackEdit {
    /// Follow what a mask is on, from the playhead.
    Start(ClipId, Target, Way),
    /// Stop, and keep what was followed so far.
    Stop,
    Delete(ClipId, Target),
    /// Whether the mask grows and turns with the thing.
    Use {
        clip: ClipId,
        target: Target,
        scale: bool,
        rotation: bool,
    },
}

/// How often the monitor goes along.
const SHOWS: Duration = Duration::from_millis(200);
/// How long after a click on Stop the row takes no other: it stands where Stop was, and the second
/// click of a double click is not meant for it.
pub(crate) const AFTER_STOP: Duration = Duration::from_millis(500);

/// The panels' state.
pub struct TrackingPanel {
    running: Option<Running>,
    said: Option<Said>,
    look: Option<Look>,
    /// When Stop was clicked.
    stop: Option<Instant>,
    /// What a mask without a track is to follow besides the place.
    scale: bool,
    rotation: bool,
    /// Not past the sequence's In and Out points.
    marked: bool,
}

impl Default for TrackingPanel {
    fn default() -> Self {
        let (running, said, look, stop) = (None, None, None, None);
        TrackingPanel { running, said, look, stop, scale: true, rotation: true, marked: false }
    }
}

impl TrackingPanel {
    /// Nothing of the document that was open.
    pub fn forget(&mut self) {
        (self.running, self.said, self.look) = (None, None, None);
    }
}

/// What is being followed, and what it was asked for.
struct Running {
    work: Arc<Tracking>,
    clip: ClipId,
    target: Target,
    name: String,
    way: Way,
    /// The playhead when it began.
    time: Time,
    names: [Option<String>; 3],
    range: (Time, Time),
    /// The clip's masks, and this one's shape and track.
    mask: (usize, String, Option<Track>),
    seen: ValidProject,
    /// The frame the playhead was last taken to (`None`: the user went elsewhere), and when.
    along: Option<Time>,
    last: Instant,
    /// The mask there, and the project with it.
    now: Option<Track>,
    cache: Option<(ValidProject, ValidProject)>,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.work.cancel();
    }
}

/// How the last one ended.
struct Said {
    clip: ClipId,
    target: Target,
    text: String,
    /// It did not get to the end: the last frames it is known at.
    stopped: Vec<Time>,
    warn: bool,
    /// What it left (a later change of the track has nothing to do with this).
    track: Option<Track>,
}

/// What the row shows, worked out again when the project changes.
struct Look {
    project: ValidProject,
    clip: ClipId,
    target: Target,
    shown: Result<Shown, String>,
    /// The timeline frames that were tracked, first and last.
    spans: Vec<(i64, i64)>,
}

fn names_of(m: &Media) -> [Option<String>; 3] {
    [m.original_src.clone(), m.path.clone(), Some(m.src.clone())]
}

/// Whether two masks follow the same track.
fn same(a: &Option<Track>, b: &Option<Track>) -> bool {
    a == b || matches!((a, b), (Some(a), Some(b)) if a.same(b))
}

fn masks_of(c: &Clip) -> usize {
    c.effects.as_ref().and_then(|e| e.masks.as_ref()).map_or(0, Vec::len)
}

/// The timeline frames between the In and Out points (the Out's not included).
pub(crate) fn marked(p: &Project, marks: &Marks) -> (i64, i64) {
    let of = |t: Option<Time>, none: i64| t.map_or(none, |t| p.frame_rate.frame_round(t));
    (of(marks.mark_in, 0), of(marks.mark_out, i64::MAX))
}

impl Look {
    fn of(project: &ValidProject, clip: &Clip, target: Target) -> Look {
        let shown = Shown::of(project, &clip.id).map(|(s, _)| s);
        let mut spans = Vec::new();
        if let (Ok(s), Some(t)) = (&shown, target.of(clip).and_then(|m| m.track.as_ref())) {
            let (first, last) = s.range();
            for (a, b) in t.spans().into_iter().filter(|(a, b)| *b >= first && *a <= last) {
                let (a, b) = (s.frame_at(a), s.frame_at(b));
                spans.push((a.min(b), a.max(b)));
            }
            spans.sort();
        }
        Look { project: project.clone(), clip: clip.id.clone(), target, shown, spans }
    }
}

impl Running {
    /// Why this is no longer what was asked for, in `p`.
    fn ended_by(&self, p: &Project) -> Option<&'static str> {
        let Some(clip) = p.clip(&self.clip) else { return Some("its clip is gone") };
        let Ok((shown, media)) = Shown::of(p, &self.clip) else { return Some("its clip has no picture of a file now") };
        if names_of(media) != self.names {
            return Some("the clip shows another file now");
        }
        if shown.range() != self.range {
            return Some("the clip shows another part of its file now");
        }
        let Some(mask) = self.target.of(clip) else { return Some("the mask is gone") };
        let (count, shape, track) = &self.mask;
        if masks_of(clip) != *count || mask.shape != *shape || !same(&mask.track, track) {
            return Some("the mask was changed");
        }
        None
    }
}

impl SpliceApp {
    /// Runs one of the track row's commands.
    pub(crate) fn track_edit(&mut self, e: TrackEdit) -> Result<(), String> {
        let (clip, target, flags) = match e {
            TrackEdit::Start(clip, target, way) => return self.track_start(clip, target, way),
            TrackEdit::Stop => {
                self.tracking.stop = Some(Instant::now());
                if let Some(r) = &self.tracking.running {
                    r.work.stop();
                }
                return Ok(());
            }
            TrackEdit::Delete(clip, target) => (clip, target, None),
            TrackEdit::Use { clip, target, scale, rotation } => (clip, target, Some((scale, rotation))),
        };
        self.edit(|p, ctx, _| {
            crate::grade::edit_clip(p, &clip, ctx, |c| {
                let Some(m) = target.of_mut(c) else { return };
                match (flags, m.track.as_mut()) {
                    (None, _) => m.track = None,
                    (Some((scale, rotation)), Some(t)) => {
                        (t.scale, t.rotation) = (scale.then_some(true), rotation.then_some(true));
                    }
                    _ => {}
                }
            })
        })?;
        Ok(())
    }

    fn track_start(&mut self, id: ClipId, target: Target, way: Way) -> Result<(), String> {
        if self.tracking.running.is_some() {
            return Err("Something is being tracked already: stop that first.".into());
        }
        let p = self.doc.project().clone();
        let clip = p.clip(&id).cloned().ok_or("That clip is gone.")?;
        // (Said now, not when it is done.)
        if p.track_locked(&clip.kind, clip.track) {
            return Err(format!("Unlock {} track {} before editing.", clip.kind.as_str(), clip.track.index()));
        }
        let (shown, media) = Shown::of(&p, &id)?;
        let time = self.doc.editor.time;
        let within = p.marks.as_ref().filter(|_| self.tracking.marked).map(|m| marked(&p, m));
        let frame = p.frame_rate.frame_floor(time);
        let mask = target.of(&clip).ok_or("This mask or window is not there any more.")?;
        let job = engine::prepare(&p, &id, target, frame, way, within)?;
        let file = self.resolve_media(media).ok_or_else(|| format!("{} is offline: relink it first.", media.name))?;
        if file.proxy {
            return Err(format!(
                "The original of {} is not here, only its proxy: tracking needs the original's pictures.",
                media.name
            ));
        }
        let store = self.shared_stabilizer().store().clone();
        self.tracking.running = Some(Running {
            work: Tracking::start(job, file.path, Some(store))?,
            target,
            name: name_of(&clip, target),
            way,
            time,
            names: names_of(media),
            range: shown.range(),
            mask: (masks_of(&clip), mask.shape.clone(), mask.track.clone()),
            seen: p.clone(),
            clip: id,
            along: (!matches!(way, Way::Step(_))).then_some(time),
            last: Instant::now(),
            now: None,
            cache: None,
        });
        self.tracking.said = None;
        Ok(())
    }

    /// Whether something is being tracked.
    pub fn tracking_now(&self) -> bool {
        self.tracking.running.is_some()
    }

    /// How far it is, 0 to 1.
    pub fn tracking_progress(&self) -> Option<f32> {
        self.tracking.running.as_ref().map(|r| r.work.progress())
    }

    /// Each frame, before the panels: ends what the project no longer wants, and takes a
    /// result in.
    pub(crate) fn take_tracking(&mut self, ctx: &egui::Context) {
        if self.agent.measuring(crate::agent::tools::Measure::Track) {
            return;
        }
        let Some(r) = self.tracking.running.as_mut() else { return };
        ctx.request_repaint_after(std::time::Duration::from_millis(100));
        let p = self.doc.project();
        if !ValidProject::ptr_eq(&r.seen, p) {
            r.seen = p.clone();
            if let Some(why) = r.ended_by(p) {
                let text = format!("Tracking {} was stopped: {why}.", r.name);
                self.tracking.running = None;
                self.notify_failure(text);
                return;
            }
        }
        // (A drag holds the clip as it was.)
        let held = self.colour.preview.is_some()
            || self.secondaries.preview.is_some()
            || self.secondaries.drag.is_some()
            || self.effects.preview.is_some()
            || self.effects.drag.is_some();
        if held || !self.pending.is_empty() {
            return;
        }
        let Some(result) = r.work.take() else { return self.go_along() };
        let Some(r) = self.tracking.running.take() else { return };
        let along = r.along == Some(self.doc.editor.time);
        match result.and_then(|found| self.tracked(&r, found)) {
            // (Where it ended is where the user looks next.)
            Ok(end) if along => self.seek(end),
            Ok(_) => {}
            Err(mut e) => {
                if along {
                    self.seek(r.time);
                }
                if r.mask.2.is_some() {
                    e += " What was tracked before is as it was.";
                }
                self.say(&r, e.clone(), Vec::new(), true);
                self.notify_error(e);
            }
        }
    }

    /// The same for a tool, whose edit it is: what came of it, once it is done. (The playhead stays.)
    pub(crate) fn take_track(&mut self) -> Option<Result<String, String>> {
        let r = self.tracking.running.as_mut()?;
        if let Some(why) = r.ended_by(self.doc.project()) {
            let text = format!("Tracking {} was stopped: {why}.", r.name);
            self.tracking.running = None;
            return Some(Err(text));
        }
        let result = r.work.take()?;
        let r = self.tracking.running.take()?;
        let done = result.and_then(|found| self.tracked(&r, found));
        Some(done.map(|_| {
            let said = self.tracking.said.as_ref();
            let at: Vec<f64> = said.iter().flat_map(|s| &s.stopped).map(|t| crate::agent::tools::secs(*t)).collect();
            let at = if at.is_empty() { String::new() } else { format!(" (It stopped at {at:?} seconds.)") };
            said.map_or_else(String::new, |s| s.text.clone()) + &at
        }))
    }

    /// What a mask without a track is to follow besides the place.
    pub(crate) fn track_along(&mut self, scale: bool, rotation: bool) {
        (self.tracking.scale, self.tracking.rotation) = (scale, rotation);
    }

    /// Takes the playhead to the frame the tracking is at.
    fn go_along(&mut self) {
        let Some(r) = self.tracking.running.as_mut().filter(|r| r.last.elapsed() >= SHOWS) else { return };
        let time = self.doc.editor.time;
        if r.along != Some(time) || self.transport.rate != 0.0 {
            // (Wherever the user went, that is theirs.)
            (r.along, r.now) = (None, None);
            return;
        }
        // (A slow file: first the frame that was asked for.)
        if self.program.renderer.shown() != Some((time, false)) {
            return;
        }
        let p = self.doc.project();
        let Some(track) = r.work.now() else { return };
        let (Ok((shown, _)), Some(at)) = (Shown::of(p, &r.clip), track.spans().first().map(|s| s.0)) else { return };
        let to = p.frame_rate.frames(shown.frame_at(at));
        (r.now, r.cache, r.last) = (Some(track), None, Instant::now());
        self.seek(to);
        if let Some(r) = self.tracking.running.as_mut() {
            r.along = Some(self.doc.editor.time);
        }
    }

    /// `shown` with the mask that is being tracked on the thing, where the monitor goes along.
    pub(crate) fn tracking_shown(&mut self, shown: ValidProject) -> ValidProject {
        let flags = (self.tracking.scale, self.tracking.rotation);
        let Some(r) = self.tracking.running.as_mut() else { return shown };
        let Some(now) = r.now.as_ref().filter(|_| r.along == Some(self.doc.editor.time)) else { return shown };
        if let Some((base, made)) = &r.cache
            && ValidProject::ptr_eq(base, &shown)
        {
            return made.clone();
        }
        let ctx =
            splice_model::edit::ops::Ctx { time: self.doc.editor.time, selected: None, linking: false, block: None };
        let track = with_flags(now.clone(), r.mask.2.as_ref(), flags);
        let made = crate::grade::edit_clip(&shown, &r.clip, ctx, |c| {
            if let Some(m) = r.target.of_mut(c) {
                m.track = Some(track);
            }
        });
        let made = made.ok().flatten().unwrap_or_else(|| shown.clone());
        r.cache = Some((shown, made.clone()));
        made
    }

    /// The time of its file that clip `id` shows at the playhead, for what is moved by hand there
    /// ([`splice_model::track::note_moved`]).
    pub(crate) fn moving_at(&self, id: &ClipId) -> Option<Time> {
        let p = self.doc.project();
        let frame = p.frame_rate.frame_floor(self.doc.editor.time);
        let (shown, _) = Shown::of(p, id).ok()?;
        (shown.frames.0..shown.frames.1).contains(&frame).then(|| shown.source(frame).0)
    }

    /// Takes a result in: the frame it ended at.
    fn tracked(&mut self, r: &Running, found: engine::Found) -> Result<Time, String> {
        let track = with_flags(found.track, r.mask.2.as_ref(), (self.tracking.scale, self.tracking.rotation));
        let spans = track.spans();
        self.edit(|p, ctx, _| {
            crate::grade::edit_clip(p, &r.clip, ctx, |c| {
                if let Some(m) = r.target.of_mut(c) {
                    m.track = Some(track);
                }
            })
        })?;
        let p = self.doc.project().clone();
        let (shown, _) = Shown::of(&p, &r.clip)?;
        let tc = p.timecode();
        let at = |t: Time| p.frame_rate.frames(shown.frame_at(t));
        let (first, last) = found.range;
        // (Whether the old track goes on past an end.)
        let more = |t: Time, on: bool| spans.iter().any(|s| s.0 <= t && t <= s.1 && if on { t < s.1 } else { s.0 < t });
        let mut ends: Vec<(Time, Ended, bool)> = [(first, found.back, false), (last, found.on, true)]
            .into_iter()
            .filter_map(|(t, e, on)| Some((at(t), e?, more(t, on))))
            .collect();
        ends.sort_by_key(|l| l.0);
        let mut text = match found.frames {
            1 => format!("Tracked {} at 1 frame.", r.name),
            n => format!("Tracked {} over {n} frames.", r.name),
        };
        for (t, why, more) in &ends {
            let t = tc.label(*t);
            text += &match why {
                Ended::Lost(why @ engine::Lost::Covered) => {
                    format!(" Stopped at {t}: {}. The last frames before that are often off.", why.says())
                }
                Ended::Lost(why) => format!(" Stopped at {t}: {}.", why.says()),
                Ended::Unread(_) => {
                    format!(" Stopped at {t}: the file is damaged there, its next picture cannot be read.")
                }
                Ended::Stopped if *more => format!(" You stopped it at {t}: from there the old track goes on."),
                Ended::Stopped => format!(" You stopped it at {t}: from there it stands still."),
            };
        }
        if found.gone > 0 {
            text += &format!(
                " What the old track had beyond that is removed ({} frames). Undo brings them back.",
                found.gone
            );
        }
        let warn = ends.iter().any(|e| e.1 != Ended::Stopped);
        self.say(r, text.clone(), ends.iter().map(|l| l.0).collect(), warn);
        self.notify(text);
        Ok(match r.way {
            Way::Both => r.time,
            Way::Forward => at(first).max(at(last)),
            Way::Backward => at(first).min(at(last)),
            Way::Step(on) => {
                let frame = p.frame_rate.frame_floor(r.time) + if on { 1 } else { -1 };
                if ends.is_empty() && self.doc.editor.time == r.time {
                    self.run(Command::Seek(p.frame_rate.frames(frame)))?;
                }
                self.doc.editor.time
            }
        })
    }

    fn say(&mut self, r: &Running, text: String, stopped: Vec<Time>, warn: bool) {
        let clip = self.doc.project().clip(&r.clip);
        let track = clip.and_then(|c| r.target.of(c)).and_then(|m| m.track.clone());
        self.tracking.said = Some(Said { clip: r.clip.clone(), target: r.target, text, stopped, warn, track });
    }

    /// [`SpliceApp::picture_map`] for a mask or window as the user set it: what it follows moves
    /// it on the monitor.
    pub(crate) fn mask_map(&self, id: &ClipId, target: Target, rect: egui::Rect) -> Option<PictureMap> {
        let map = self.picture_map(id, rect)?;
        let placed = self.program.renderer.placement(id)?;
        match placed.tracks.iter().find(|t| t.0 == target) {
            Some((_, moved)) => map.moved(moved),
            None => Some(map),
        }
    }

    /// The track row of a mask or window (`id`'s, as the project has it).
    pub(crate) fn track_ui(&mut self, ui: &mut Ui, id: &ClipId, target: Target) {
        let p = self.doc.project().clone();
        let Some(clip) = p.clip(id).cloned() else { return };
        let Some(mask) = target.of(&clip) else { return };
        self.follow_ui(ui, id, Some(target));
        if mask.follow.is_some() {
            return;
        }
        let name = name_of(&clip, target);
        let fresh = |l: &Look| ValidProject::ptr_eq(&l.project, &p) && l.clip == *id && l.target == target;
        if !self.tracking.look.as_ref().is_some_and(fresh) {
            self.tracking.look = Some(Look::of(&p, &clip, target));
            let said = |s: &Said| s.clip != *id || s.target != target || same(&s.track, &mask.track);
            self.tracking.said = self.tracking.said.take().filter(said);
        }
        let Some(look) = self.tracking.look.take() else { return };
        ui.push_id(("track", target.key("")), |ui| self.track_row(ui, &p, &look, mask.track.as_ref(), &name));
        self.tracking.look = Some(look);
    }

    fn track_row(&mut self, ui: &mut Ui, p: &Project, look: &Look, track: Option<&Track>, name: &str) {
        let (id, target) = (&look.clip, look.target);
        let small = |t: String| egui::Label::new(RichText::new(t).small().color(theme::MUTED)).wrap();
        let warn = |t: &str| egui::Label::new(RichText::new(t).small().color(theme::WARN)).wrap();
        let mut edits = Vec::new();
        let left = self.tracking.stop.and_then(|t| AFTER_STOP.checked_sub(t.elapsed()));
        if let Some(left) = left {
            ui.ctx().request_repaint_after(left);
        }
        if let Some(r) = &self.tracking.running {
            let share = r.work.progress();
            let other = if r.clip == *id { "" } else { " of another clip" };
            ui.add(egui::ProgressBar::new(share).text(format!("Tracking {}{other}… {:.0} %", r.name, share * 100.0)));
            if ui.button("Stop tracking").on_hover_text("What was followed so far is kept").clicked() {
                edits.push(TrackEdit::Stop);
            }
        } else if let Err(why) = &look.shown {
            ui.add(small(format!("Tracking: {why}")));
        } else {
            ui.horizontal_wrapped(|ui| {
                if left.is_some() {
                    ui.disable();
                }
                ui.label("Track");
                ui.spacing_mut().item_spacing.x = 2.0;
                let from = "from the playhead";
                for (icon, what, way) in [
                    (Icon::StepBack, "one frame back".to_string(), Way::Step(false)),
                    (Icon::Reverse, format!("backward {from}"), Way::Backward),
                    (Icon::Forward, format!("forward {from}"), Way::Forward),
                    (Icon::StepForward, "one frame forward".to_string(), Way::Step(true)),
                ] {
                    if icons::button(ui, icon, &format!("Track {name} {what}"), false).clicked() {
                        edits.push(TrackEdit::Start(id.clone(), target, way));
                    }
                }
                let both = ui.button("Both ways");
                both.widget_info(|| {
                    let label = format!("Track {name} both ways {from}");
                    egui::WidgetInfo::labeled(egui::Role::Button, true, label)
                });
                let tip = "Follow what it is on through the whole clip, back and forward from the playhead";
                if both.on_hover_text(tip).clicked() {
                    edits.push(TrackEdit::Start(id.clone(), target, Way::Both));
                }
            });
            if p.marks.as_ref().is_some_and(|m| m.mark_in.is_some() || m.mark_out.is_some()) {
                ui.checkbox(&mut self.tracking.marked, "Only between In and Out")
                    .on_hover_text("Leave what was tracked outside the sequence's In and Out points as it is");
            } else {
                self.tracking.marked = false;
            }
        }
        ui.horizontal_wrapped(|ui| {
            let free = self.tracking.running.is_none() && left.is_none();
            let was = track.map_or((self.tracking.scale, self.tracking.rotation), |t| {
                (t.scale == Some(true), t.rotation == Some(true))
            });
            let (mut scale, mut rotation) = was;
            for (on, what, tip) in [
                (&mut scale, "size", "It grows and shrinks with what it follows"),
                (&mut rotation, "rotation", "It turns with what it follows"),
            ] {
                let c = ui.add_enabled(free, egui::Checkbox::new(on, format!("Follow {what}")));
                let on = *on;
                c.widget_info(|| {
                    egui::WidgetInfo::selected(egui::Role::CheckBox, free, on, format!("{name} follows {what}"))
                });
                c.on_hover_text(tip);
            }
            if (scale, rotation) != was {
                (self.tracking.scale, self.tracking.rotation) = (scale, rotation);
                if track.is_some() {
                    edits.push(TrackEdit::Use { clip: id.clone(), target, scale, rotation });
                }
            }
            if track.is_some() {
                let b = ui.add_enabled(free, egui::Button::new("Delete track"));
                b.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, free, format!("Delete {name}'s track")));
                if b.on_hover_text("It stays where you set it, with your keyframes").clicked() {
                    edits.push(TrackEdit::Delete(id.clone(), target));
                }
            }
        });
        if let (Some(t), Ok(shown)) = (track, &look.shown) {
            let tc = p.timecode();
            let label = |f: i64| tc.label(p.frame_rate.frames(f));
            let mut parts: Vec<String> =
                look.spans.iter().take(3).map(|(a, b)| format!("{} – {}", label(*a), label(*b))).collect();
            if look.spans.len() > 3 {
                parts.push(format!("{} more", look.spans.len() - 3));
            }
            ui.add(small(match parts.is_empty() {
                true => "Tracked in a part of the file that this clip does not show.".into(),
                false => format!("Tracked {}", parts.join(", ")),
            }));
            let frame = p.frame_rate.frame_floor(self.doc.editor.time);
            let (first, stop) = shown.frames;
            let (time, before) = shown.source(frame);
            let foreign = self.program.renderer.notices().iter();
            let foreign = foreign.filter(|n| n.clip.as_ref() == Some(id)).any(|n| n.to_string().contains(OTHER_FILE));
            if foreign {
                ui.add(warn(
                    "The clip shows another file than the one it was tracked in, so it does not follow: track it again, or delete the track.",
                ));
            } else if self.tracking.running.is_none() && (first..stop).contains(&frame) && !t.knows(time, before) {
                ui.add(warn(
                    "Not tracked at this frame: it stands still here, or goes straight between two tracked parts.",
                ));
            }
        }
        if let Some(s) = self.tracking.said.as_ref().filter(|s| s.clip == *id && s.target == target) {
            ui.add(if s.warn { warn(&s.text) } else { small(s.text.clone()) });
            for t in &s.stopped {
                let label = format!("Go to {}", p.timecode().label(*t));
                if ui.small_button(label).on_hover_text("The last frame it was followed to").clicked() {
                    self.pending.push(Command::Seek(*t));
                }
            }
        }
        if track.is_some() {
            let help = "Wrong or lost from some frame on? Go back to where it is still right, drag it onto the thing and track on: what was tracked before that frame stays.";
            ui.add(small(help.into())).on_hover_text(
                "Dragged and not tracked again, it goes on following from where you put it, in all its frames.",
            );
        } else if look.shown.is_ok() {
            ui.add(small("A quiet face holds; one that turns needs a new start every second or two.".into()));
        }
        self.pending.extend(edits.into_iter().map(Command::Track));
    }
}

/// A new track that follows what `old` did, or what the panel says.
fn with_flags(mut track: Track, old: Option<&Track>, panel: (bool, bool)) -> Track {
    let on = |v: bool| v.then_some(true);
    (track.scale, track.rotation) = old.map_or((on(panel.0), on(panel.1)), |t| (t.scale, t.rotation));
    track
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
