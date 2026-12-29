//! Following a track of another clip in the panels ([`splice_model::follow`]): the row in the
//! inspector for a title or a picture and in the effect controls and the colour page for a mask or
//! a window, the clip menu's entry, and what a save for a program without it gets instead.
//!
//! What follows stays where the user has it at the playhead when it is joined; its own position,
//! size and rotation are its offset from then on, and dragging it on the monitor changes them.

use std::path::Path;

use egui::{RichText, Ui};
use splice_engine::follow::{Baked, Files, baked, thing_at};
use splice_engine::stabilize::Store;
use splice_model::edit::ops::Ctx;
use splice_model::follow::{self as model, Follow, Thing};
use splice_model::schema::{Clip, ClipKind};
use splice_model::track::Target;
use splice_model::{ClipId, Project, Time, ValidProject};

use crate::app::SpliceApp;
use crate::commands::Command;
use crate::theme;

/// What a row does; `what`: the clip itself (`None`), or its mask or window.
#[derive(Clone, Debug, PartialEq)]
pub enum FollowEdit {
    /// Follow the track of `target` on clip `to`, from where the two are at the playhead.
    Join { clip: ClipId, what: Option<Target>, to: ClipId, target: Target, scale: bool, rotation: bool },
    /// Whether it grows and turns with the thing.
    Use { clip: ClipId, what: Option<Target>, scale: bool, rotation: bool },
    /// Puts a title or a picture in the middle of the thing.
    Centre(ClipId),
    /// Writes what it does as keyframes, and stops following.
    Bake(ClipId, Option<Target>),
    /// Stops following: it is where the user put it.
    Stop(ClipId, Option<Target>),
}

/// A track there is to follow.
#[derive(Clone, Debug, PartialEq)]
pub struct Choice {
    pub clip: ClipId,
    pub target: Target,
    pub name: String,
}

/// What a new follower does besides going along.
#[derive(Clone, Copy, Default)]
pub struct FollowPanel {
    pub scale: bool,
    pub rotation: bool,
}

/// The mask or window of a track, as the lists call it.
pub fn name_of(p: &ValidProject, c: &Clip, target: Target) -> String {
    let what = match target {
        Target::Mask(n) => format!("mask {}", n + 1),
        Target::Window(id) => {
            let name = splice_model::secondary::find(c, id).map(crate::secondaries::name_of);
            format!("{} window", name.unwrap_or_default())
        }
    };
    format!("{}, {what}", crate::agent::tools::clip_name(p, c))
}

/// What the timeline says of a clip that follows what is not there.
pub fn lost(p: &ValidProject, c: &Clip) -> Option<String> {
    let gone = |f: &Follow| model::track_of(p, f).is_none();
    if c.kind == ClipKind::Audio || !model::any(c) {
        return None;
    }
    if model::all_of(c).iter().any(|(_, f)| gone(f)) {
        return Some(splice_engine::follow::GONE.to_string());
    }
    model::all_of(c).iter().find_map(|(_, f)| still(p, c, f))
}

/// What an edit has left behind: the clips that went along with a track and now do not, or stand
/// still where they did not before, each with when.
pub fn left_behind(before: &ValidProject, now: &ValidProject) -> Vec<String> {
    let gone =
        |p: &ValidProject, c: &Clip| model::all_of(c).iter().filter(|(_, f)| model::track_of(p, f).is_none()).count();
    // (Where one stood still already, in its place on the timeline or in the clip that has moved,
    // is nothing new.)
    let new = |c: &Clip, was: Option<&Clip>, what: Option<Target>, f: &Follow| {
        let is = splice_engine::follow::still(now, c, f);
        let old = was.and_then(|b| Some((b, model::get_of(b, what)?)));
        let old = old.map(|(b, f)| splice_engine::follow::still(before, b, f)).unwrap_or_default();
        let since = |by: Time| -> Vec<(Time, Time)> {
            let known = |s: &&(Time, Time)| old.iter().any(|w| w.0 + by <= s.0 && s.1 <= w.1 + by);
            is.iter().filter(|s| !known(s)).copied().collect()
        };
        let (here, moved) = (since(Time::ZERO), since(was.map_or(Time::ZERO, |b| c.start - b.start)));
        if moved.len() < here.len() { moved } else { here }
    };
    let left = |c: &std::sync::Arc<Clip>| {
        let was = before.clip(&c.id).map(|b| &**b);
        let other = crate::standing::new(before, now, c);
        if c.kind == ClipKind::Audio || !(model::any(c) || other.is_some()) {
            return None;
        }
        let why = if let Some(other) = other {
            other
        } else if gone(now, c) > was.map_or(0, |b| gone(before, b)) {
            splice_engine::follow::GONE.to_string()
        } else {
            let mut all: Vec<_> = model::all_of(c).into_iter().flat_map(|(what, f)| new(c, was, what, f)).collect();
            all.sort();
            all.dedup();
            stands_still(now, &all)?
        };
        Some(format!("“{}” on {}: {why}.", crate::agent::tools::clip_name(now, c), c.track))
    };
    now.clips.iter().filter_map(left).collect()
}

/// The first `most` of `all`, and how many more there are.
pub(crate) fn first_of(mut all: Vec<String>, most: usize) -> Vec<String> {
    let more = all.len().saturating_sub(most);
    if more > 0 {
        all.truncate(most);
        all.push(format!("And {more} more."));
    }
    all
}

/// When what of clip `c` goes along by `f` stands still although the track is there, in words.
fn still(p: &ValidProject, c: &Clip, f: &Follow) -> Option<String> {
    stands_still(p, &splice_engine::follow::still(p, c, f))
}

/// That something stands still at these times, if there are any.
pub(crate) fn stands_still(p: &Project, all: &[(Time, Time)]) -> Option<String> {
    let when = times(p, all)?;
    Some(format!("It stands still {when}: what it follows is not on the timeline then"))
}

/// When something is so, in words: the first two times and how many more there are.
pub(crate) fn times(p: &Project, all: &[(Time, Time)]) -> Option<String> {
    let tc = |t| p.timecode().label(t);
    let when = |(from, to): &(Time, Time)| format!("from {} to {}", tc(*from), tc(*to));
    let more = match all.len() {
        0 => return None,
        1 | 2 => String::new(),
        3 => " and once more".into(),
        n => format!(" and {} times more", n - 2),
    };
    let when = all.iter().take(2).map(when).collect::<Vec<_>>().join(if all.len() == 2 { " and " } else { ", " });
    Some(format!("{when}{more}"))
}

/// A sentence under the row, all of it in sight (the panel's rows may be wider than the panel).
fn warning(ui: &mut Ui, text: &str) {
    ui.scope(|ui| {
        ui.set_max_width((ui.clip_rect().max.x - ui.cursor().min.x - 8.0).clamp(80.0, ui.available_width().max(80.0)));
        ui.add(egui::Label::new(RichText::new(text).small().color(theme::WARN)).wrap());
    });
}

/// The tracks that clip `id` can follow, those of clips on the timeline with it first.
pub fn choices(p: &ValidProject, id: &str) -> Vec<Choice> {
    let Some(own) = p.clip(id) else { return Vec::new() };
    let away = |c: &Clip| (c.start - own.end()).max(own.start - c.end()).max(Time::ZERO);
    let mut all: Vec<_> = p
        .clips
        .iter()
        .filter(|c| c.id != *id)
        .flat_map(|c| model::tracked(c).into_iter().map(move |t| (away(c), c.start, c, t)))
        .collect();
    all.sort_by_key(|a| (a.0, a.1));
    all.into_iter()
        .map(|(_, _, c, target)| Choice { clip: c.id.clone(), target, name: name_of(p, c, target) })
        .collect()
}

fn edit(p: &ValidProject, id: &ClipId, ctx: Ctx, f: impl FnOnce(&mut Clip)) -> splice_model::edit::ops::Outcome {
    crate::grade::edit_clip(p, id, ctx, f)
}

fn bake_into(c: &mut Clip, what: Option<Target>, keys: Vec<(String, Vec<splice_model::schema::Keyframe>)>) {
    let all = c.keyframes.get_or_insert_default();
    for (name, list) in keys {
        all.insert(name, list);
    }
    model::set_of(c, what, None);
}

/// `p` with everything that follows a track doing the same by keyframes, for a program or a format
/// that knows no tracks; with it, what the report says of each. `base`: the project's folder.
pub fn without_tracks(p: &ValidProject, base: Option<&Path>, store: Store) -> (ValidProject, Vec<String>) {
    fn flat(p: &mut Project, within: &str, files: &mut Files<'_>, notes: &mut Vec<String>) {
        let was = p.clone();
        for c in was.clips.iter() {
            for (what, _) in model::all_of(c) {
                let name = match &c.title {
                    Some(t) if !t.trim().is_empty() => t.lines().next().unwrap_or_default().trim().to_string(),
                    _ => was.media_of(c).map(|m| m.name.clone()).unwrap_or_default(),
                };
                let tc = format!("{}{within}", was.timecode().label(c.start));
                let part = if what.is_some() { "A mask of " } else { "" };
                let Some(i) = p.clips.position(&c.id) else { continue };
                let limits = match baked(&was, &c.id, what, files) {
                    Ok(b) => {
                        let limits = limited(&was, &b).map(|l| format!(" {l}.")).unwrap_or_default();
                        bake_into(&mut p.clips.make_mut(i), what, b.keys);
                        limits
                    }
                    Err(e) => {
                        model::set_of(&mut p.clips.make_mut(i), what, None);
                        notes.push(format!("{part}“{name}” at {tc} follows a track; it stands still there: {e}"));
                        continue;
                    }
                };
                notes.push(format!(
                    "{part}“{name}” at {tc} follows a track: that is written as keyframes, where the format has them; \
                        they do not change with the track there.{limits}"
                ));
            }
        }
        for m in p.media.iter_mut().filter(|m| m.nested_project.is_some()) {
            let within = format!(" in {}", m.name);
            if let Some(nest) = std::sync::Arc::make_mut(m).nested_project.as_deref_mut() {
                flat(nest, &within, files, notes);
            }
        }
    }
    let any = |p: &Project| {
        fn any(p: &Project) -> bool {
            p.clips.iter().any(|c| !model::all_of(c).is_empty())
                || p.media.iter().filter_map(|m| m.nested_project.as_deref()).any(any)
        }
        any(p)
    };
    if !any(p) {
        return (p.clone(), Vec::new());
    }
    let find =
        |m: &splice_model::schema::Media| crate::document::resolve_media(m, base).filter(|f| !f.proxy).map(|f| f.path);
    let (mut next, mut notes) = (p.to_project(), Vec::new());
    flat(&mut next, "", &mut Files::new(&find, Some(store)), &mut notes);
    match ValidProject::check(next) {
        Ok(next) => (next, notes),
        Err(e) => {
            (p.clone(), vec![format!("What follows a track stands still there: its keyframes do not fit ({e}).")])
        }
    }
}

/// The clips of `was` with something that followed a track, and does not `now`, by their names.
pub(crate) fn let_go(was: &ValidProject, now: &ValidProject) -> Vec<String> {
    if ValidProject::ptr_eq(was, now) {
        return Vec::new();
    }
    let found =
        |p: &Project, c: &Clip| model::all_of(c).into_iter().filter(|(_, f)| model::track_of(p, f).is_some()).count();
    let of = |c: &std::sync::Arc<Clip>| {
        let n = now.clip(&c.id)?;
        (found(now, n) < found(was, c)).then(|| crate::agent::tools::clip_name(now, n))
    };
    was.clips.iter().filter(|c| model::any(c)).filter_map(of).collect()
}

/// That clips (by their names) follow nothing any more, in a sentence.
pub(crate) fn said_let_go(names: &[String], why: &str) -> Option<String> {
    Some(match names {
        [] => return None,
        [one] => format!("“{one}” no longer follows a track: {why}."),
        more => format!("{} clips no longer follow a track: {why}.", more.len()),
    })
}

/// How many keyframes were limited, and from when.
fn limited(p: &Project, b: &Baked) -> Option<String> {
    let (n, all, from) = (b.limited, b.count(), p.timecode().label(b.from?));
    Some(format!(
        "{n} of the {all} are at the limit of what keyframes can say, from {from} on: there it does not go as far"
    ))
}

impl SpliceApp {
    /// Where the thing of a track is at the playhead, or at the frame nearest to it that clip `id`
    /// shows.
    fn thing_now(&mut self, id: &ClipId, f: &Follow) -> Result<Thing, String> {
        let store = self.shared_stabilizer().store().clone();
        let p = self.doc.project();
        let c = p.clip(id).ok_or("That clip is gone.")?;
        let rate = p.frame_rate;
        let (first, stop) = (rate.frame_ceil(c.start), rate.frame_ceil(c.end()));
        let frame = rate.frame_floor(self.doc.editor.time).clamp(first, (stop - 1).max(first));
        let base = self.doc.base_dir();
        let find = |m: &splice_model::schema::Media| {
            crate::document::resolve_media(m, base).filter(|f| !f.proxy).map(|f| f.path)
        };
        thing_at(p, f, frame, &mut Files::new(&find, Some(store)))
    }

    /// Runs one of the row's commands.
    pub(crate) fn follow_edit(&mut self, e: FollowEdit) -> Result<(), String> {
        let p = self.doc.project().clone();
        let follow_of = |id: &ClipId, what| {
            let c = p.clip(id).ok_or("That clip is gone.")?;
            model::get_of(c, what).cloned().ok_or("It follows nothing.")
        };
        match e {
            FollowEdit::Join { clip, what, to, target, scale, rotation } => {
                let c = p.clip(&clip).ok_or("That clip is gone.")?;
                if let Some(why) = model::why_not(&p, c, what) {
                    return Err(why.into());
                }
                if clip == to {
                    return Err("A clip cannot follow a track of its own: it would run away from it.".into());
                }
                if model::comes_back(&p, &clip, &to) {
                    return Err("That clip goes along with this one: it would follow itself.".into());
                }
                let none = Thing { at: [0.5; 2], size: 1.0, turn: 0.0 };
                let mut f = Follow::of(to, target, none, scale, rotation);
                if model::track_of(&p, &f).is_none() {
                    return Err("That mask has no track: put it on something and track it first.".into());
                }
                f.join(self.thing_now(&clip, &f)?);
                self.edit(|p, ctx, _| {
                    edit(p, &clip, ctx, |c| {
                        model::set_of(c, what, Some(f));
                        if what.is_none() {
                            // (One or the other takes it along.)
                            c.placed = None;
                        }
                    })
                })?;
            }
            FollowEdit::Use { clip, what, scale, rotation } => {
                let mut f = follow_of(&clip, what)?;
                (f.scale, f.rotation) = (scale.then_some(true), rotation.then_some(true));
                self.edit(|p, ctx, _| edit(p, &clip, ctx, |c| model::set_of(c, what, Some(f))))?;
            }
            FollowEdit::Stop(clip, what) => {
                follow_of(&clip, what)?;
                self.edit(|p, ctx, _| edit(p, &clip, ctx, |c| model::set_of(c, what, None)))?;
            }
            FollowEdit::Centre(id) => {
                let f = follow_of(&id, None)?;
                let c = p.clip(&id).ok_or("That clip is gone.")?;
                let local = self.clip_local(c);
                let of = |n| crate::grade::prop_named(n).map_or(0.0, |p| crate::grade::value_at(c, p, local));
                // (A title's letters need not be in the middle of its frame.)
                let ink = self.program.renderer.placement(&id).map(|pl| {
                    let ([x0, y0, x1, y1], (w, h)) = (pl.ink, pl.picture);
                    [(x0 + x1) / 2.0 - f64::from(w) / 2.0, (y0 + y1) / 2.0 - f64::from(h) / 2.0, f64::from(h)]
                });
                let title = c.kind == ClipKind::Title;
                let [dx, dy, h] = ink.filter(|_| title).unwrap_or([0.0, 0.0, 1.0]);
                let (sin, cos) = of("rotation").to_radians().sin_cos();
                let (s, aspect) = (of("scale") / 100.0 / h, f64::from(p.width) / f64::from(p.height.max(1)));
                let by = [s * (cos * dx - sin * dy) / aspect, s * (sin * dx + cos * dy)];
                let at = [0, 1].map(|i| (f.home[i] - by[i] - 0.5) * 100.0);
                self.run(Command::MovePicture(id, (at[0], at[1])))?;
            }
            FollowEdit::Bake(clip, what) => {
                follow_of(&clip, what)?;
                let store = self.shared_stabilizer().store().clone();
                let base = self.doc.base_dir();
                let find = |m: &splice_model::schema::Media| {
                    crate::document::resolve_media(m, base).filter(|f| !f.proxy).map(|f| f.path)
                };
                let b = baked(&p, &clip, what, &mut Files::new(&find, Some(store)))?;
                let (count, limits) = (b.count(), limited(&p, &b).map(|l| format!(" {l}.")).unwrap_or_default());
                self.edit(|p, ctx, _| edit(p, &clip, ctx, |c| bake_into(c, what, b.keys)))?;
                self.notify(format!("Wrote {count} keyframes: it no longer follows the track.{limits}"));
            }
        }
        self.inspector.clip = None;
        Ok(())
    }

    /// The row that says what clip `id` (or its mask or window) follows.
    pub(crate) fn follow_ui(&mut self, ui: &mut Ui, id: &ClipId, what: Option<Target>) {
        let p = self.doc.project().clone();
        let Some(c) = p.clip(id) else { return };
        if model::why_not(&p, c, what).is_some() {
            return;
        }
        let now = model::get_of(c, what).cloned();
        let list = choices(&p, id);
        // (Nothing to follow and nothing followed: a mask's own row says how to track.)
        if list.is_empty() && now.is_none() {
            if what.is_none() {
                let tip = "Put a mask on the thing in another clip (Effect controls) and track it there; \
                    then this can go along with it";
                let none = RichText::new("Follow: nothing on the timeline is tracked").small().color(theme::MUTED);
                ui.label(none).on_hover_text(tip);
            }
            return;
        }
        let mut edits = Vec::new();
        ui.push_id(("follow", what.map(|t| t.key(""))), |ui| {
            let gone = now.as_ref().is_some_and(|f| model::track_of(&p, f).is_none());
            let text = match &now {
                None => "Nothing".to_string(),
                Some(_) if gone => "A track that is gone".into(),
                Some(f) => p.clip(&f.clip).map_or(String::new(), |c| name_of(&p, c, f.target())),
            };
            ui.horizontal_wrapped(|ui| {
                let l = ui.label("Follow");
                let r = egui::ComboBox::from_id_salt("follow-what").selected_text(text).width(170.0).truncate().show_ui(
                    ui,
                    |ui| {
                        if ui.selectable_label(now.is_none(), "Nothing").clicked() && now.is_some() {
                            edits.push(FollowEdit::Stop(id.clone(), what));
                        }
                        for o in &list {
                            let on = now.as_ref().is_some_and(|f| f.clip == o.clip && f.target() == o.target);
                            if ui.selectable_label(on, &o.name).clicked() && !on {
                                edits.push(self.join(id, what, o));
                            }
                        }
                    },
                );
                r.response.labelled_by(l.id).on_hover_text(
                    "Go along with what a mask of another clip is tracked on. It stays where it is at the playhead, and moves with the thing from there",
                );
            });
            let Some(f) = &now else { return };
            if gone {
                let why = "It stands where you set it: the clip, the mask or the track it followed is gone.";
                warning(ui, why);
                return;
            }
            if let Some(why) = still(&p, c, f) {
                warning(ui, &format!("{why}."));
            }
            ui.horizontal_wrapped(|ui| {
                let was = (f.scale == Some(true), f.rotation == Some(true));
                let (mut scale, mut rotation) = was;
                ui.checkbox(&mut scale, "Grow with it").on_hover_text("Its size follows the size of the thing");
                ui.checkbox(&mut rotation, "Turn with it").on_hover_text("Its rotation follows the rotation of the thing");
                if (scale, rotation) != was {
                    self.following = FollowPanel { scale, rotation };
                    edits.push(FollowEdit::Use { clip: id.clone(), what, scale, rotation });
                }
            });
            ui.horizontal_wrapped(|ui| {
                if what.is_none()
                    && ui.button("Put on the thing").on_hover_text("Its middle on the middle of the tracked mask").clicked()
                {
                    edits.push(FollowEdit::Centre(id.clone()));
                }
                let tip = "Write what it does as keyframes and stop following: then you can change them one by one";
                if ui.button("Make keyframes").on_hover_text(tip).clicked() {
                    edits.push(FollowEdit::Bake(id.clone(), what));
                }
            });
        });
        self.pending.extend(edits.into_iter().map(Command::Follow));
    }

    fn join(&self, id: &ClipId, what: Option<Target>, to: &Choice) -> FollowEdit {
        let FollowPanel { scale, rotation } = self.following;
        FollowEdit::Join { clip: id.clone(), what, to: to.clip.clone(), target: to.target, scale, rotation }
    }

    /// The timeline menu's entry: the tracks to follow.
    pub(crate) fn follow_section(&mut self, ui: &mut Ui, target: &crate::clip_menu::MenuTarget) {
        let Some(id) = &target.clip else { return };
        let p = self.doc.project().clone();
        let Some(c) = p.clip(id).filter(|c| model::why_not(&p, c, None).is_none()) else { return };
        let list = choices(&p, id);
        if list.is_empty() && c.follow.is_none() {
            return;
        }
        ui.menu_button("Follow a track", |ui| {
            for o in &list {
                let on = c.follow.as_ref().is_some_and(|f| f.clip == o.clip && f.target() == o.target);
                if ui.selectable_label(on, &o.name).clicked() {
                    ui.close();
                    self.pending.push(Command::Follow(self.join(id, None, o)));
                }
            }
            if c.follow.is_some() {
                ui.separator();
                if ui.button("Make keyframes").clicked() {
                    ui.close();
                    self.pending.push(Command::Follow(FollowEdit::Bake(id.clone(), None)));
                }
                if ui.button("Stop following").clicked() {
                    ui.close();
                    self.pending.push(Command::Follow(FollowEdit::Stop(id.clone(), None)));
                }
            }
        });
    }
}
