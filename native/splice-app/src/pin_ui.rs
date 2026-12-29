//! Corner pin in the effect controls ([`splice_model::pin`]): the four corners as numbers and as
//! handles on the monitor, so that a picture lies on a screen or a sign; and corners that go along
//! with that ([`splice_engine::pin`]), found in the background and written as keyframes.

use std::sync::Arc;

use egui::{Color32, Pos2, Rect, Sense, Stroke, Ui, vec2};
use splice_engine::camera::Solving;
use splice_engine::follow::Files;
use splice_engine::pin::{Found, Job, keys, lies, prepare, start};
use splice_engine::track::Shown;
use splice_model::pin::{self, FIELDS, Pin};
use splice_model::schema::{Clip, ClipKind, Media};
use splice_model::{ClipId, Time, ValidProject};

use crate::app::{SpliceApp, Tab};
use crate::commands::Command;
use crate::effects::{ClipFx, PictureMap};
use crate::grade;
use crate::number::ByHand as _;
use crate::theme;

/// How near (points) the pointer must be to take a corner.
const GRAB: f32 = 10.0;
const LINE: Color32 = Color32::from_rgb(0xff, 0xb0, 0x3a);
/// The corners' names, in the order of [`pin::CORNERS`].
pub(crate) const CORNERS: [&str; 4] = ["Upper left", "Upper right", "Lower right", "Lower left"];

/// What is done to a clip's corners but by their numbers.
#[derive(Clone, Debug, PartialEq)]
pub enum PinEdit {
    /// The corners go where these places of the frame (fractions, clockwise from the upper left) are
    /// at the playhead. `key`: from now on they have keyframes.
    Put { clip: ClipId, corners: [[f64; 2]; 4], key: bool },
    /// They go along with what they are on at the playhead, in the picture of the clip `under` it.
    Follow { clip: ClipId, under: ClipId },
    /// Stop finding out how; nothing is changed.
    Stop,
}

/// The group's state.
#[derive(Default)]
pub struct PinPanel {
    /// The group is open: the corners show on the monitor.
    pub(crate) open: bool,
    drag: Option<Drag>,
    running: Option<Running>,
    /// What came of it, and whether that is a warning.
    said: Option<(ClipId, String, bool)>,
    stopped: Option<std::time::Instant>,
    /// The clip chosen to go along with.
    under: Option<ClipId>,
}

impl PinPanel {
    /// Ends the following that goes on.
    pub(crate) fn stop(&mut self) {
        self.running = None;
    }

    /// Nothing of the document that was open.
    pub fn forget(&mut self) {
        *self = PinPanel::default();
    }
}

/// What is being followed, and by what as they were then.
struct Running {
    work: Arc<Solving<Found>>,
    job: Job,
    clips: [Arc<Clip>; 2],
    name: String,
    seen: ValidProject,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.work.cancel();
    }
}

/// A corner in the hand.
struct Drag {
    clip: ClipId,
    corner: usize,
    /// From the pointer to the corner, when it was taken.
    off: egui::Vec2,
}

/// The names of the values, as keyframes have them.
pub(crate) fn names() -> [&'static str; 8] {
    static NAMES: std::sync::OnceLock<[&'static str; 8]> = std::sync::OnceLock::new();
    // (Made once: they live as long as the program.)
    *NAMES.get_or_init(|| FIELDS.map(|f| &*Box::leak(pin::key(f).into_boxed_str())))
}

/// The values at clip-local `local`, percent.
pub(crate) fn values(c: &Clip, local: Time) -> [f64; 8] {
    names().map(|n| grade::prop_named(n).map_or(0.0, |p| grade::value_at(c, p, local)))
}

/// Sets the values that differ at `local`: keyframes where there are some.
pub(crate) fn set(c: &mut Clip, local: Time, to: &[f64; 8], frame: Time) {
    let was = values(c, local);
    for (i, name) in names().into_iter().enumerate() {
        if let Some(p) = grade::prop_named(name).filter(|_| to[i] != was[i]) {
            grade::set_value(c, p, local, to[i], frame);
            pin::by_hand(c, local);
        }
    }
}

/// Whether there is anything of a pin on a clip, on or off.
pub(crate) fn has(c: &Clip) -> bool {
    c.corner_pin.is_some() || pin::keyed(c)
}

/// Takes the pin and its keyframes off a clip.
pub(crate) fn unpin(c: &mut Clip) {
    let mut fx = ClipFx::of(c);
    clear(&mut fx);
    fx.apply(c);
}

/// Takes the pin and its keyframes off.
pub(crate) fn clear(fx: &mut ClipFx) {
    fx.pin = None;
    if let Some(k) = fx.keyframes.as_mut() {
        k.retain(|name, _| !name.starts_with(pin::PREFIX));
    }
}

/// Three decimals, within what a corner may be moved.
fn tidy(v: f64) -> f64 {
    ((v * 1000.0).round() / 1000.0).clamp(-pin::MOST, pin::MOST)
}

/// The clips whose picture clip `c` can go along with at `time`: those below it, the topmost first.
fn below(p: &ValidProject, c: &Clip, time: Time) -> Vec<Arc<Clip>> {
    let there = |b: &&Arc<Clip>| {
        b.id != c.id
            && b.kind == ClipKind::Video
            && b.start <= time
            && time < b.end()
            && (c.kind == ClipKind::Title || b.track.index() < c.track.index())
            && Shown::of(p, &b.id).is_ok()
    };
    let mut all: Vec<_> = p.clips.iter().filter(there).cloned().collect();
    all.sort_by_key(|b| std::cmp::Reverse(b.track.index()));
    all
}

impl SpliceApp {
    /// Does something with the originals of the project's files.
    pub(crate) fn with_files<R>(&mut self, f: impl FnOnce(&ValidProject, &mut Files<'_>) -> R) -> R {
        let store = self.shared_stabilizer().store().clone();
        let base = self.doc.base_dir();
        let find = |m: &Media| crate::document::resolve_media(m, base).filter(|f| !f.proxy).map(|f| f.path);
        f(self.doc.project(), &mut Files::new(&find, Some(store)))
    }

    /// The same where only a clip's place is asked for: a proxy tells that as well.
    pub(crate) fn with_pictures<R>(&mut self, f: impl FnOnce(&ValidProject, &mut Files<'_>) -> R) -> R {
        let store = self.shared_stabilizer().store().clone();
        let base = self.doc.base_dir();
        let find = |m: &Media| crate::document::resolve_media(m, base);
        let own = |m: &Media| find(m).filter(|f| !f.proxy).map(|f| f.path);
        let any = |m: &Media| find(m).map(|f| f.path);
        f(self.doc.project(), &mut Files::new(&own, Some(store)).or_proxies(&any))
    }

    /// Runs one of the group's commands.
    pub(crate) fn pin_edit(&mut self, e: PinEdit) -> Result<(), String> {
        match e {
            PinEdit::Put { clip, corners, key } => {
                let c = self.doc.project().clip(&clip).cloned().ok_or("That clip is gone.")?;
                if c.kind == ClipKind::Audio || self.is_adjustment(&c) {
                    return Err("Only a clip with a picture has corners to pin.".into());
                }
                if !self.playhead_over(&c) {
                    return Err("Move the playhead over the clip to put its corners somewhere.".into());
                }
                let time = self.doc.editor.time;
                let on = self.with_pictures(|p, files| lies(p, &clip, time, files))?;
                let mut to = [0.0f64; 8];
                for (i, q) in corners.iter().enumerate() {
                    let [u, v] = on.picture(*q).ok_or("Its plane in the scene is not to be seen there.")?;
                    let [u0, v0] = pin::CORNERS[i];
                    (to[2 * i], to[2 * i + 1]) = ((u - u0) * 100.0, (v - v0) * 100.0);
                }
                if to.iter().any(|v| v.abs() > pin::MOST) {
                    return Err("That is too far from where the clip is: move it there first.".into());
                }
                if pin::onto(&pin::corners(&to)).is_none() {
                    return Err("These corners cross each other or lie in a line. Give them clockwise from the \
                                upper left."
                        .into());
                }
                let (local, frame) = (self.clip_local(&c), self.doc.project().frame_rate.frame());
                self.edit(|p, ctx, _| {
                    grade::edit_clip(p, &clip, ctx, |c| {
                        if let Some(own) = c.corner_pin.as_mut() {
                            own.enabled = None;
                        }
                        for p in names().into_iter().filter_map(grade::prop_named).filter(|_| key) {
                            grade::set_animated(c, p, true, local, frame);
                        }
                        set(c, local, &to.map(tidy), frame);
                    })
                })?;
            }
            PinEdit::Follow { clip, under } => self.pin_follow(&clip, &under)?,
            PinEdit::Stop => {
                self.pin.running = None;
                self.pin.stopped = Some(std::time::Instant::now());
            }
        }
        self.inspector.clip = None;
        Ok(())
    }

    fn pin_follow(&mut self, id: &ClipId, under: &ClipId) -> Result<(), String> {
        if self.pin.running.is_some() {
            return Err("Corners are being followed already: stop that first.".into());
        }
        let p = self.doc.project().clone();
        let c = p.clip(id).cloned().ok_or("That clip is gone.")?;
        if p.track_locked(&c.kind, c.track) {
            return Err(format!("Unlock {} track {} before editing.", c.kind.as_str(), c.track.index()));
        }
        let below = p.clip(under).cloned().ok_or("The clip below is gone.")?;
        let time = self.doc.editor.time;
        let job = self.with_files(|p, files| prepare(p, id, under, time, files))?;
        let (_, media) = Shown::of(&p, under)?;
        let file = self.resolve_media(media).ok_or_else(|| format!("{} is offline: relink it first.", media.name))?;
        if file.proxy {
            return Err(format!(
                "The original of {} is not here, only its proxy: following needs the original's pictures.",
                media.name
            ));
        }
        let name = media.name.clone();
        self.pin.running =
            Some(Running { work: start(job.clone(), file.path)?, job, clips: [c, below], name, seen: p });
        self.pin.said = None;
        Ok(())
    }

    /// Whether corners are being followed, and how far that is (0 to 1).
    pub fn pin_progress(&self) -> Option<f32> {
        self.pin.running.as_ref().map(|r| r.work.progress())
    }

    /// Each frame, before the panels: ends what the project no longer wants, and takes a result in.
    pub(crate) fn take_pin(&mut self, ctx: &egui::Context) {
        if self.pin.running.is_none() || self.agent.measuring(crate::agent::tools::Measure::Pin) {
            return;
        }
        ctx.request_repaint_after(std::time::Duration::from_millis(100));
        // (A drag holds a clip as it was.)
        if ctx.input(|i| i.pointer.any_down()) || !self.pending.is_empty() {
            return;
        }
        match self.take_pin_keys() {
            Some(Ok(said)) => self.notify(said),
            Some(Err(e)) => self.notify_failure(e),
            None => {}
        }
    }

    /// What came of it, once it is done: the corners' keyframes.
    pub(crate) fn take_pin_keys(&mut self) -> Option<Result<String, String>> {
        let r = self.pin.running.as_mut()?;
        let p = self.doc.project();
        if !ValidProject::ptr_eq(&r.seen, p) {
            r.seen = p.clone();
            if r.clips.iter().any(|c| p.clip(&c.id).is_none_or(|now| now != c)) {
                self.pin.running = None;
                return Some(Err("Following the surface was stopped: one of the two clips was changed.".into()));
            }
        }
        let result = r.work.take()?;
        let r = self.pin.running.take()?;
        let id = r.clips[0].id.clone();
        let done = result.and_then(|found| {
            let k = self.with_files(|p, files| keys(p, &r.job, &found, files))?;
            let rate = self.doc.project().frame_rate;
            let start = r.clips[0].start;
            let local = |f: i64| (rate.frames(f) - start).max(Time::ZERO);
            let whole = k.frames.0 <= k.clip.0 && k.frames.1 + 1 >= k.clip.1;
            let from = if k.frames.0 <= k.clip.0 { Time::ZERO } else { local(k.frames.0) };
            let gaps: Vec<_> = k.gaps.iter().map(|g| (local(g.0), local(g.1))).collect();
            let (at, to) = (rate.frames(r.job.at()) - start, local(k.frames.1 + 1));
            let mut replaced = 0;
            self.edit(|p, ctx, _| {
                grade::edit_clip(p, &id, ctx, |c| {
                    replaced = pin::go_along(c, k.keys.clone(), (from, to), &gaps, at, rate.frame());
                })
            })?;
            let at = |f: i64| self.doc.project().timecode().label(rate.frames(f));
            let gaps: Vec<_> = k.gaps.iter().map(|g| (rate.frames(g.0), rate.frames(g.1))).collect();
            let gone = crate::following::times(self.doc.project(), &gaps);
            let mut text = format!("The corners go along with the surface in {} ", r.name);
            text += &match whole {
                true if gone.is_none() => "all the time.".to_string(),
                true => "all the time but for a part.".to_string(),
                false => format!("from {} to {}.", at(k.frames.0), at(k.frames.1)),
            };
            // (Where the footage below begins or ends there is nothing to follow; the rest was looked at.)
            let sides = [(k.clip.0, k.all.0, k.frames.0, "before"), (k.all.1, k.clip.1, k.frames.1 + 1, "after")];
            let footage = sides.iter().filter(|s| s.0 < s.1).map(|s| s.3).collect::<Vec<_>>().join(" and ");
            if !footage.is_empty() {
                text += &format!(" That clip is not under it {footage} that.");
            }
            let lost = [(k.frames.0 > k.all.0).then_some("before"), (k.frames.1 + 1 < k.all.1).then_some("after")];
            let lost = lost.into_iter().flatten().collect::<Vec<_>>().join(" and ");
            let lost = [(!lost.is_empty()).then(|| format!("{lost} that")), gone.clone()];
            let lost = lost.into_iter().flatten().collect::<Vec<_>>().join(", and ");
            if !lost.is_empty() {
                text +=
                    &format!(" Too little of it is to be seen {lost}: set the corners by hand at a few frames there.");
            }
            if replaced > 0 {
                text += &match replaced {
                    1 => " The corners' keyframes at 1 other time in there were replaced.".to_string(),
                    n => format!(" The corners' keyframes at {n} other times in there were replaced."),
                };
            }
            text += &format!(" What was followed fits to {:.1} pixels.", found.error.max(0.1));
            if found.by_its_frame {
                text += " The surface is plain, so its surroundings were followed: look whether it stays on.";
            }
            Ok((text, !whole || gone.is_some() || found.by_its_frame))
        });
        let (text, warn) = done.as_ref().map_or_else(|e| (e.clone(), true), |(t, w)| (t.clone(), *w));
        self.pin.said = Some((id, text, warn));
        Some(done.map(|d| d.0))
    }

    /// The rows that make the corners go along with something.
    fn follow_rows(&mut self, ui: &mut Ui, clip: &Clip) {
        let p = self.doc.project().clone();
        if let Some(r) = &self.pin.running {
            let share = r.work.progress();
            ui.add(egui::ProgressBar::new(share).text(format!("Following the surface… {:.0} %", share * 100.0)));
            if ui.button("Stop").on_hover_text("Nothing is changed").clicked() {
                self.pending.push(Command::Pin(PinEdit::Stop));
            }
            return;
        }
        let all = below(&p, clip, self.doc.editor.time);
        let name = |c: &Arc<Clip>| p.media_of(c).map(|m| m.name.clone()).unwrap_or_default();
        let under = all.iter().find(|c| self.pin.under.as_ref() == Some(&c.id)).or(all.first()).cloned();
        let mut chosen = None;
        ui.horizontal_wrapped(|ui| {
            if all.len() > 1 {
                ui.label("In");
                let shown = under.as_ref().map(name).unwrap_or_default();
                egui::ComboBox::from_id_salt("pin-under").selected_text(shown).show_ui(ui, |ui| {
                    for c in &all {
                        if ui.selectable_label(under.as_ref().is_some_and(|u| u.id == c.id), name(c)).clicked() {
                            chosen = Some(c.id.clone());
                        }
                    }
                });
            }
            // (Where Stop was, the second click of the same double click does nothing.)
            let left = self.pin.stopped.and_then(|t| crate::tracking::AFTER_STOP.checked_sub(t.elapsed()));
            if let Some(left) = left {
                ui.ctx().request_repaint_after(left);
            }
            let can = left.is_none() && under.is_some() && pin::is_on(clip) && self.playhead_over(clip);
            let r = ui.add_enabled(can, egui::Button::new("Follow the surface"));
            let r = r.on_hover_text(
                "Finds how what is between the corners now moves in the clip below, and gives the corners keyframes",
            );
            let why = match &under {
                None => "There is no footage below this clip here",
                _ => "Put the corners on the surface first, with the playhead on the clip",
            };
            if r.on_disabled_hover_text(why).clicked()
                && let Some(u) = &under
            {
                let (clip, under) = (clip.id.clone(), u.id.clone());
                self.pending.push(Command::Pin(PinEdit::Follow { clip, under }));
            }
        });
        if chosen.is_some() {
            self.pin.under = chosen;
        }
        if let Some((_, text, warn)) = self.pin.said.as_ref().filter(|s| s.0 == clip.id) {
            let colour = if *warn { theme::WARN } else { theme::MUTED };
            ui.add(egui::Label::new(egui::RichText::new(text).small().color(colour)).wrap());
        }
    }

    pub(crate) fn pin_ui(&mut self, ui: &mut Ui, clip: &Clip, fx: &ClipFx) {
        let badge = pin::is_on(clip).then(|| "on".to_string());
        let used = has(clip);
        self.pin.open = Self::group(ui, "Corner pin", badge, false, |ui| {
            let off = clip.corner_pin.as_ref().is_some_and(|p| p.enabled == Some(false));
            ui.horizontal(|ui| {
                let mut on = !off;
                let box_ = ui.checkbox(&mut on, "Pin the corners");
                if box_.on_hover_text("Off, the picture lies as it did; the corners are kept").changed() {
                    let mut f = fx.clone();
                    f.pin.get_or_insert_with(Pin::default).enabled = (!on).then_some(false);
                    self.fx_change(&clip.id, f, true);
                }
                let tip = "Put all four back, with their keyframes";
                if ui.add_enabled(used, egui::Button::new("Reset corners")).on_hover_text(tip).clicked() {
                    let mut f = fx.clone();
                    clear(&mut f);
                    self.fx_change(&clip.id, f, true);
                }
            });
            if off {
                return;
            }
            let how = "Drag the corners on the monitor onto the screen or the sign.";
            ui.add(egui::Label::new(egui::RichText::new(how).small().color(theme::MUTED)).wrap());
            self.corner_rows(ui, clip);
            self.follow_rows(ui, clip);
        });
    }

    fn corner_rows(&mut self, ui: &mut Ui, clip: &Clip) {
        let local = self.clip_local(clip);
        let frame = self.doc.project().frame_rate.frame();
        let was = values(clip, local);
        let mut now = was;
        let (mut live, mut done) = (false, false);
        let Some(prop) = grade::prop_named(names()[0]) else { return };
        let animated = names().iter().any(|n| grade::prop_named(n).is_some_and(|p| grade::animated(clip, p)));
        // (An animated value is set by a keyframe at the playhead: off the clip there is none.)
        let can = !animated || self.playhead_over(clip);
        egui::Grid::new("pin-numbers").num_columns(3).show(ui, |ui| {
            for (i, corner) in CORNERS.iter().enumerate() {
                ui.label(*corner);
                for (a, way) in ["right", "down"].iter().enumerate() {
                    let v = &mut now[2 * i + a];
                    let value = egui::DragValue::new(v).range(-pin::MOST..=pin::MOST).max_decimals(2);
                    let r = ui.add_enabled(can, value.by_hand(ui, " %").speed(0.1));
                    let r = r.on_disabled_hover_text(grade::KEY_OFF_CLIP);
                    r.widget_info(|| {
                        egui::WidgetInfo::labeled(egui::Role::SpinButton, can, format!("{corner} corner, {way}"))
                    });
                    live |= r.changed();
                    done |= r.drag_stopped() || (r.changed() && !r.dragged());
                }
                ui.end_row();
            }
        });
        if live || done {
            let mut c = clip.clone();
            set(&mut c, local, &now.map(tidy), frame);
            self.fx_change(&clip.id, ClipFx::of(&c), done);
        }
        if let Some(base) = self.doc.project().clip(&clip.id).cloned() {
            self.key_buttons(ui, &clip.id, &base, prop, local);
        }
        if pin::onto(&pin::corners(&now)).is_none() {
            let text = "These corners cross each other or lie in a line: nothing is shown. Move the others too.";
            ui.label(egui::RichText::new(text).color(theme::WARN));
        }
    }

    /// The clip whose corners are on the monitor: the group is open, it is on and under the playhead.
    fn pinning(&self) -> Option<Arc<Clip>> {
        let tab = Tab::Effects;
        let shown = self.visible.contains(&tab) || self.visible_before.contains(&tab);
        let c = self.effects_clip().filter(|_| self.pin.open && shown)?;
        let off = c.corner_pin.as_ref().is_some_and(|p| p.enabled == Some(false));
        (!off && self.playhead_over(&c) && !self.is_adjustment(&c)).then_some(c)
    }

    /// Whether the monitor's clicks are for the corners.
    pub(crate) fn pin_on_monitor(&self) -> bool {
        self.pinning().is_some()
    }

    /// Fractions of clip `id`'s picture as it is seen before its corners are pinned, on the monitor.
    fn pin_map(&self, id: &ClipId, rect: Rect) -> Option<PictureMap> {
        PictureMap::before_pin(&self.program.renderer.placement(id)?, rect)
    }

    /// Where the corners are on the program monitor, clockwise from the upper left.
    pub fn pin_corners(&self) -> Option<[Pos2; 4]> {
        let c = self.pinning()?;
        let shown = match &self.effects.preview {
            Some((id, fx)) if *id == c.id => fx.on(&c),
            _ => (*c).clone(),
        };
        let map = self.pin_map(&c.id, self.program_rect?)?;
        Some(pin::corners(&values(&shown, self.clip_local(&c))).map(|[u, v]| map.screen(u, v)))
    }

    /// The monitor's hook: draws the corners and lets the hand move them.
    pub(crate) fn pin_overlay(&mut self, ui: &mut Ui, rect: Rect) {
        let busy = self.transport.rate != 0.0
            || self.effects.picking
            || self.mask_handles().is_some()
            || self.secondaries_on_monitor()
            || self.raw_picking().is_some()
            || self.camera_on_monitor();
        let at = if busy { None } else { self.pinning().zip(self.pin_corners()) };
        let Some((c, q)) = at else {
            self.pin.drag = None;
            return;
        };
        let r = ui.interact(rect, egui::Id::unique("pin-corners"), Sense::click_and_drag());
        let painter = ui.painter_at(rect);
        // (Crossed they give no picture: the numbers' rows and the clip's mark say so in words.)
        let folds = pin::onto(&q.map(|p| [f64::from(p.x), f64::from(p.y)])).is_none();
        painter.add(egui::Shape::closed_line(q.to_vec(), Stroke::new(1.5, if folds { theme::WARN } else { LINE })));
        let near = |p: Pos2| {
            let far = q.iter().map(|k| k.distance(p)).enumerate().min_by(|a, b| a.1.total_cmp(&b.1));
            far.filter(|f| f.1 <= GRAB).map(|f| f.0)
        };
        let over = self.pin.drag.as_ref().map(|d| d.corner).or_else(|| near(r.hover_pos()?));
        for (i, k) in q.iter().enumerate() {
            let size = if over == Some(i) { 11.0 } else { 8.0 };
            let knob = Rect::from_center_size(*k, vec2(size, size));
            painter.rect(knob, 1.0, LINE, Stroke::new(1.0, Color32::BLACK), egui::StrokeKind::Outside);
        }
        if over.is_some() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
        }
        if r.drag_started()
            && let Some(from) = ui.input(|i| i.pointer.press_origin()).or(r.interact_pointer_pos())
            && let Some(corner) = near(from)
        {
            self.focus = crate::app::Focus::Program;
            self.pin.drag = Some(Drag { clip: c.id.clone(), corner, off: q[corner] - from });
        }
        let Some(d) = self.pin.drag.as_ref().filter(|d| d.clip == c.id) else { return };
        if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            (self.pin.drag, self.effects.preview) = (None, None);
            return;
        }
        let (corner, off) = (d.corner, d.off);
        let shown = match &self.effects.preview {
            Some((id, fx)) if *id == c.id => fx.on(&c),
            _ => (*c).clone(),
        };
        let local = self.clip_local(&c);
        let mut to = values(&shown, local);
        if let Some(p) = r.interact_pointer_pos().or_else(|| ui.ctx().pointer_latest_pos())
            && let Some(map) = self.pin_map(&c.id, rect)
        {
            let (u, v) = map.picture(p + off);
            let [u0, v0] = pin::CORNERS[corner];
            // (On the way to a small sign it may cross the others, which follow.)
            (to[2 * corner], to[2 * corner + 1]) = (tidy((u - u0) * 100.0), tidy((v - v0) * 100.0));
        }
        let mut next = shown;
        set(&mut next, local, &to, self.doc.project().frame_rate.frame());
        let over = !r.dragged();
        if over {
            self.pin.drag = None;
        }
        let (now, fx) = (ClipFx::of(&c), ClipFx::of(&next));
        if fx != now {
            self.fx_change(&c.id, fx, over);
        } else if over {
            self.effects.preview = None;
        }
    }
}
