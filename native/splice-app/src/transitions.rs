//! Transitions on the timeline: drawn as boxes over their cut, clicked to select, dragged by an
//! edge for length or by the middle to move them over the cut, removed with Delete, and changed
//! in the inspector or from their own menu. A transition belongs to the clip that comes in with
//! it (`transition`, `transitionDuration`, `transitionBefore`), so it is named by that clip.
//!
//! A sound clip's transition is its own, or follows its linked picture's; `audioTransition`
//! overrides either (`auto`, `cut`, `crossfade`, `dip`). [`splice_audio::plan::sound_in`] says
//! what the mix plays, and that is what is drawn.
//!
//! [`menu_items`] lists what can be done at a cut: a transition's own menu, and the part of the
//! clip menu that is about transitions.

use egui::{Color32, CursorIcon, FontId, Rect, RichText, Sense, Shape, Stroke, StrokeKind, Ui, pos2, vec2};
use splice_model::edit::ops::{self, ClipPatch, Ctx, Outcome};
use splice_model::edit::project_ops::{self as po, ClipSound};
use splice_model::edit::{self, Edge};
use splice_model::error::Code;
use splice_model::schema::{AudioTransition, Clip, ClipKind, Project, TrackRef, Transition};
use splice_model::transition::TransitionStyle;
use splice_model::{ClipId, Time, ValidProject};

use crate::app::SpliceApp;
use crate::clip_menu::MenuTarget;
use crate::commands::Command;
use crate::theme;
use crate::timeline::{Drag, EDGE_PX, TimelineView};

/// The length of a new transition where the footage allows it.
pub const DEFAULT_LENGTH: Time = Time::from_secs(1);
/// The most footage looked for at a cut (the longest transition there is).
const MOST: Time = Time::from_secs(7200);

/// The transition panel's state.
#[derive(Default)]
pub struct State {
    /// The selected transition, by the clip that comes in with it.
    pub selected: Option<ClipId>,
    /// Why the last change to it was refused (shown in the inspector).
    pub note: Option<String>,
    /// The open menu's cuts: a title, and what can be done there (worked out when it opens).
    menu: Vec<(&'static str, Vec<Choice>)>,
}

/// A change to one transition.
#[allow(clippy::large_enum_variant)] // (There is one at a time.)
#[derive(Clone, Debug, PartialEq)]
pub enum TransitionEdit {
    /// A picture transition's type.
    Kind(Transition),
    /// A picture transition's type and look (added where there is none). An empty look is the
    /// plain one: a hard wipe to the right, a dip to black.
    Style(Transition, TransitionStyle),
    /// Its length in frames, keeping its alignment.
    Length(i64),
    /// `center`, `start` or `end`.
    Align(&'static str),
    /// Frames before and after the cut.
    Span(i64, i64),
    /// How the sound comes in.
    Sound(AudioTransition),
    Remove,
}

/// What a transition looks like on the timeline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Look {
    Dissolve,
    Wipe,
    Dip,
    /// Imported, played as a dissolve (picture) or a cut (sound), and not editable.
    Imported,
    Crossfade,
    SoundDip,
}

impl Look {
    /// Its name in the interface.
    pub fn name(self) -> &'static str {
        match self {
            Look::Dissolve => "Cross dissolve",
            Look::Wipe => "Wipe left to right",
            Look::Dip => "Dip to black",
            Look::Imported => "Imported transition",
            Look::Crossfade => "Crossfade",
            Look::SoundDip => "Sound dip",
        }
    }
}

/// A transition as it plays: into which clip, what it is and where it lies.
#[derive(Clone, Debug, PartialEq)]
pub struct Shown {
    pub clip: ClipId,
    pub look: Look,
    /// How a wipe or a dip looks beyond that ([`splice_model::transition`]).
    pub style: TransitionStyle,
    /// The part before the cut, and the whole length.
    pub before: Time,
    pub length: Time,
    /// A sound transition that follows its linked picture's.
    pub follows: Option<ClipId>,
}

impl Shown {
    /// Its name in the interface.
    pub fn name(&self) -> String {
        crate::transition_look::name(self.look, &self.style)
    }

    /// Its length can be changed here.
    pub fn resizable(&self) -> bool {
        self.look != Look::Imported && self.follows.is_none()
    }
}

/// The transition `c` comes in with, if any.
pub fn shown(p: &Project, c: &Clip) -> Option<Shown> {
    let own = |look| Shown {
        clip: c.id.clone(),
        look,
        style: c.transition_style.clone().and_then(|s| s.tidy(&c.transition_kind())).unwrap_or_default(),
        before: edit::transition_before(p, c),
        length: edit::transition_length(p, c),
        follows: None,
    };
    match (&c.kind, c.transition_kind()) {
        (_, Transition::Native) => return Some(own(Look::Imported)),
        (ClipKind::Audio, _) => {}
        (_, Transition::Dissolve) => return Some(own(Look::Dissolve)),
        (_, Transition::Wipe) => return Some(own(Look::Wipe)),
        (_, Transition::Fade) => return Some(own(Look::Dip)),
        _ => return None,
    }
    let s = splice_audio::plan::sound_in(p, c).ok().flatten()?;
    Some(Shown {
        clip: c.id.clone(),
        look: if s.crossfade { Look::Crossfade } else { Look::SoundDip },
        style: TransitionStyle::default(),
        before: s.before,
        length: s.duration.min(c.duration + s.before),
        follows: s.follows,
    })
}

/// The unused footage at the cut `clip` starts on, in frames: before the cut (the incoming clip's
/// own), after it (the outgoing clip's).
fn room(p: &ValidProject, clip: &Clip) -> (i64, i64) {
    ops::transition_room(p, clip, ops::clip_before(p, clip).map(|c| &**c), p.frame_rate.frame_round(MOST))
}

/// "1 frame", "12 frames".
fn frames_text(n: i64) -> String {
    format!("{n} frame{}", if n == 1 { "" } else { "s" })
}

/// The spare footage at a cut in words.
fn room_text(p: &ValidProject, clip: &Clip) -> String {
    let (head, tail) = room(p, clip);
    let most = p.frame_rate.frame_round(MOST);
    let say = |n: i64| if n >= most { "plenty".to_string() } else { frames_text(n) };
    match ops::clip_before(p, clip) {
        Some(_) => format!("Unused footage at the cut: outgoing clip {}, incoming clip {}.", say(tail), say(head)),
        None => "No clip ends here: it comes in from nothing.".into(),
    }
}

/// Adds a transition of `kind` at the cut nearest `at` on `track`: [`DEFAULT_LENGTH`] long and
/// centred, or what the unused footage allows. Returns its length in frames.
fn add(p: &ValidProject, ctx: Ctx, at: (TrackRef, Time), kind: &Transition, frames: &mut i64) -> Outcome {
    add_styled(p, ctx, at, (kind, None), frames)
}

/// The same with a look.
fn add_styled(
    p: &ValidProject,
    ctx: Ctx,
    (track, at): (TrackRef, Time),
    (kind, style): (&Transition, Option<&TransitionStyle>),
    frames: &mut i64,
) -> Outcome {
    let audio = track.is_audio();
    let made;
    let next = if *kind == Transition::Fade {
        // A dip needs no footage beyond the cut; the part before it is where the sound or picture
        // before goes out.
        let kinds = if audio { ClipKind::Audio } else { ClipKind::Video };
        let clip = p
            .clips
            .in_lane(track)
            .filter(|c| c.kind == kinds)
            .min_by_key(|c| (c.start - at).abs())
            .ok_or_else(|| refuse("There is no clip here to add a transition to."))?;
        let n = p.frame_rate.frame_round(DEFAULT_LENGTH.min(clip.duration)).max(1);
        let lead = if ops::clip_before(p, clip).is_some() { (n / 2).min(room(p, clip).0) } else { 0 };
        let patch = ClipPatch {
            transition: Some(Transition::Fade),
            transition_style: style.cloned(),
            transition_duration: Some(p.frame_rate.frames(n)),
            transition_before: Some(p.frame_rate.frames(lead)),
            ..Default::default()
        };
        made = clip.id.clone();
        *frames = n;
        ops::update_clip(p, &made, &patch, ctx)?
    } else {
        let r = ops::add_default_transition(p, audio, DEFAULT_LENGTH, track, at, ctx).map_err(|mut e| {
            if e.code == Code::TransitionHandles {
                e.message.push_str(" A dip needs none.");
            }
            e
        })?;
        let Some((next, info)) = r else { return Ok(None) };
        made = info.id;
        *frames = info.frames;
        if *kind == Transition::Dissolve && style.is_none() {
            Some(next)
        } else {
            let patch =
                ClipPatch { transition: Some(kind.clone()), transition_style: style.cloned(), ..Default::default() };
            ops::update_clip(&next, &made, &patch, ctx)?.or(Some(next))
        }
    };
    // A sound clip told to cut would not be heard to cross.
    let base = next.as_ref().unwrap_or(p);
    if audio && base.clip(&made).is_some_and(|c| c.audio_transition.is_some()) {
        let auto = ClipSound { transition: Some(AudioTransition::Auto), ..Default::default() };
        return Ok(po::set_clip_sound(base, &made, &auto, ctx)?.or(next));
    }
    Ok(next)
}

fn refuse(message: impl Into<String>) -> splice_model::ModelError {
    splice_model::ModelError::new(Code::Refused, message)
}

/// The most frames of a transition aligned as `align` that play: it ends with its clip, so what
/// lies after the cut is at most the clip (`before` frames lie before it).
fn longest(p: &ValidProject, clip: &Clip, align: &str, before: i64) -> i64 {
    let own = p.frame_rate.frame_round(clip.duration).max(1);
    match align {
        "start" => own,
        "center" => 2 * own,
        "end" => i64::MAX,
        _ => own + before,
    }
}

/// Applies `edit` to the transition into clip `id`.
fn change(p: &ValidProject, ctx: Ctx, id: &ClipId, edit: &TransitionEdit) -> Outcome {
    let clip = p.clip(id).ok_or_else(|| refuse("That clip is gone."))?;
    let now = shown(p, clip);
    let audio = clip.kind == ClipKind::Audio;
    if now.as_ref().is_some_and(|s| s.look == Look::Imported) && *edit != TransitionEdit::Remove {
        return Err(refuse("An imported transition cannot be changed here. Remove it to put another in its place."));
    }
    let follows = now.as_ref().is_some_and(|s| s.follows.is_some());
    if follows && matches!(edit, TransitionEdit::Length(_) | TransitionEdit::Align(_) | TransitionEdit::Span(..)) {
        return Err(refuse("This sound follows its picture's transition: change the length there."));
    }
    let rate = p.frame_rate;
    let handles = |mut e: splice_model::ModelError| {
        if e.code == Code::TransitionHandles {
            e.message = format!("{} {}", e.message, room_text(p, clip));
        }
        e
    };
    match edit {
        TransitionEdit::Kind(k) => {
            ops::update_clip(p, id, &ClipPatch { transition: Some(k.clone()), ..Default::default() }, ctx)
                .map_err(handles)
        }
        TransitionEdit::Style(k, style) => {
            if audio || !matches!(k, Transition::Wipe | Transition::Fade | Transition::Dissolve) {
                return Err(refuse("A sound has no wipe: choose a crossfade or a dip."));
            }
            crate::transition_look::allowed(style).map_err(refuse)?;
            crate::transition_look::has_picture(p, k, style).map_err(refuse)?;
            let made = match now {
                Some(_) => None,
                None => add(p, ctx, (clip.track, clip.start), k, &mut 0)?,
            };
            let base = made.as_ref().unwrap_or(p);
            let patch =
                ClipPatch { transition: Some(k.clone()), transition_style: Some(style.clone()), ..Default::default() };
            Ok(ops::update_clip(base, id, &patch, ctx).map_err(handles)?.or(made))
        }
        TransitionEdit::Length(n) => {
            // (Longer than plays, it is stored as long as it is shown.)
            let before = rate.frame_round(edit::transition_before(p, clip));
            let n = (*n).max(1).min(longest(p, clip, ops::transition_align(p, clip), before));
            ops::set_transition_timing(p, id, Some(rate.frames(n)), None, ctx).map_err(handles)
        }
        TransitionEdit::Align(a) => {
            let n = rate.frame_round(edit::transition_length(p, clip)).min(longest(p, clip, a, 0));
            ops::set_transition_timing(p, id, Some(rate.frames(n)), Some(a), ctx).map_err(handles)
        }
        TransitionEdit::Span(before, after) => {
            let (before, after) = ((*before).max(0), (*after).max(0).min(longest(p, clip, "start", 0)));
            let patch = ClipPatch {
                transition_duration: Some(rate.frames((before + after).max(1))),
                transition_before: Some(rate.frames(before)),
                ..Default::default()
            };
            ops::update_clip(p, id, &patch, ctx).map_err(handles)
        }
        TransitionEdit::Sound(t) => {
            // A crossfade or dip where there is none yet needs a length of its own.
            let bare = audio && !clip.transition.as_ref().is_some_and(edit::is_blend) && !follows_picture(p, clip);
            match t {
                AudioTransition::Crossfade if bare => {
                    add(p, ctx, (clip.track, clip.start), &Transition::Dissolve, &mut 0)
                }
                AudioTransition::Dip if bare => add(p, ctx, (clip.track, clip.start), &Transition::Fade, &mut 0),
                _ => po::set_clip_sound(p, id, &ClipSound { transition: Some(t.clone()), ..Default::default() }, ctx),
            }
        }
        TransitionEdit::Remove => {
            let none = ClipPatch { transition: Some(Transition::None), ..Default::default() };
            let next =
                if clip.transition_kind() == Transition::None { None } else { ops::update_clip(p, id, &none, ctx)? };
            if !audio {
                return Ok(next);
            }
            // Its own is gone; what would still play is the picture's, or an override.
            let base = next.as_ref().unwrap_or(p);
            let left = base.clip(id).expect("still there");
            let to = if follows_picture(base, left) { AudioTransition::Cut } else { AudioTransition::Auto };
            Ok(po::set_clip_sound(base, id, &ClipSound { transition: Some(to), ..Default::default() }, ctx)?.or(next))
        }
    }
}

/// Whether a sound clip with no transition of its own has a linked picture with one.
fn follows_picture(p: &Project, clip: &Clip) -> bool {
    let mut auto = clip.clone();
    auto.audio_transition = None;
    splice_audio::plan::sound_in(p, &auto).ok().flatten().is_some_and(|s| s.follows.is_some())
}

/// One entry of a cut's transition menu.
#[derive(Clone, Debug)]
pub struct MenuItem {
    pub label: String,
    /// It is what the cut has now.
    pub current: bool,
    pub command: Command,
}

/// A menu entry, and why it is not possible now.
type Choice = (MenuItem, Option<String>);

/// What can be done about the transition at a cut: the cut at the start or end of `clip`. Empty
/// where there is no clip to come in (the end of the last clip).
pub fn menu_items(p: &ValidProject, clip: &ClipId, edge: Edge) -> Vec<MenuItem> {
    let Some(c) = p.clip(clip) else { return Vec::new() };
    let incoming = match edge {
        Edge::Start => c,
        Edge::End => match p.clips.in_lane(c.lane()).find(|n| ops::clip_before(p, n).is_some_and(|b| b.id == c.id)) {
            Some(n) => n,
            None => return Vec::new(),
        },
    };
    if incoming.kind == ClipKind::Title && incoming.transition_kind() == Transition::None {
        return Vec::new();
    }
    let id = incoming.id.clone();
    let now = shown(p, incoming);
    let imported = now.as_ref().is_some_and(|s| s.look == Look::Imported);
    let mut out = Vec::new();
    if incoming.kind == ClipKind::Audio {
        if !imported {
            for (look, over) in [(Look::Crossfade, AudioTransition::Crossfade), (Look::SoundDip, AudioTransition::Dip)]
            {
                out.push(MenuItem {
                    label: look.name().into(),
                    current: now.as_ref().is_some_and(|s| s.look == look),
                    command: Command::EditTransition(id.clone(), TransitionEdit::Sound(over)),
                });
            }
        }
    } else if !imported {
        for (label, kind, style) in crate::transition_look::menu() {
            out.push(MenuItem {
                label: label.into(),
                current: now.as_ref().is_some_and(|s| s.is(&kind, &style)),
                command: if style != TransitionStyle::default() {
                    Command::EditTransition(id.clone(), TransitionEdit::Style(kind, style))
                } else if now.is_some() {
                    Command::EditTransition(id.clone(), TransitionEdit::Kind(kind))
                } else {
                    Command::AddTransition(id.clone(), kind)
                },
            });
        }
    }
    if now.is_some() {
        out.push(MenuItem {
            label: "Remove transition".into(),
            current: false,
            command: Command::EditTransition(id, TransitionEdit::Remove),
        });
    }
    out
}

/// A transition being dragged (frames).
#[derive(Clone, Debug)]
pub struct TransitionDrag {
    pub clip: ClipId,
    /// The edge held, or the middle.
    pub edge: Option<Edge>,
    from_x: f32,
    from: (i64, i64),
    most: (i64, i64),
    centred: bool,
    /// Frames before and after the cut now.
    pub before: i64,
    pub after: i64,
    /// The footage ran out: which side.
    limited: Option<&'static str>,
}

impl TransitionDrag {
    /// The transition after a drag of `d` frames; `one_side` moves only the held edge of a
    /// centred transition.
    fn to(&mut self, d: i64, one_side: bool) {
        let (b0, a0) = self.from;
        let (mut b, mut a) = match self.edge {
            Some(Edge::Start) => (b0 - d, a0),
            Some(Edge::End) => (b0, a0 + d),
            None => (b0 - d, a0 + d),
        };
        let (mb, ma) = self.most;
        if self.centred && !one_side && self.edge.is_some() {
            let total = (b0 + a0 + if self.edge == Some(Edge::End) { 2 * d } else { -2 * d }).max(1);
            b = total / 2;
            a = total - b;
            self.limited = (b > mb).then_some("incoming").or((a > ma).then_some("outgoing"));
            // Still centred at what the shorter side allows.
            let total = total.min(2 * mb + 1).min(2 * ma).max(1);
            b = total / 2;
            a = total - b;
        } else {
            self.limited = (b > mb).then_some("incoming").or((a > ma).then_some("outgoing"));
        }
        if self.edge.is_none() {
            let total = b0 + a0;
            b = b.clamp((total - ma).max(0), mb.min(total));
            a = total - b;
        }
        self.before = b.clamp(0, mb);
        self.after = a.clamp(0, ma);
        if self.before + self.after < 1 {
            match self.edge {
                Some(Edge::Start) if mb > 0 => self.before = 1,
                _ => self.after = 1,
            }
        }
    }
}

/// Where a transition's box is, in panel coordinates: the lower part of its row, over the cut, so
/// the clips' edges stay free to trim above it.
fn box_of(view: &TimelineView, start: Time, before: Time, length: Time, top: f32, h: f32) -> Rect {
    let x0 = view.x_of((start - before).max(Time::ZERO));
    let x1 = view.x_of((start - before + length).max(Time::ZERO));
    // Never too small to hit.
    let (x0, x1) = if x1 - x0 < 10.0 { ((x0 + x1) / 2.0 - 5.0, (x0 + x1) / 2.0 + 5.0) } else { (x0, x1) };
    Rect::from_min_max(pos2(x0, top + 1.0 + (h - 3.0) * 0.45), pos2(x1, top + h - 3.0))
}

/// The clips of `lane` whose transitions may show between two times: those in it and the next.
fn around(view: &TimelineView, lane: TrackRef, from: Time, to: Time) -> impl Iterator<Item = usize> + '_ {
    let v = view.index.lanes.get(&lane).map(Vec::as_slice).unwrap_or_default();
    let first = v.partition_point(|e| e.end <= from);
    let last = (v.partition_point(|e| e.start < to) + 1).min(v.len());
    v.get(first.min(last)..last).unwrap_or_default().iter().map(|e| e.index)
}

impl SpliceApp {
    /// The transition whose box is under panel position `l`, with its box.
    pub fn transition_at(
        &self,
        l: egui::Vec2,
        project: &Project,
        rows: &[TrackRef],
        tops: &[f32],
    ) -> Option<(Shown, Rect)> {
        let r = rows.iter().zip(tops).position(|(r, t)| l.y >= *t && l.y < t + self.timeline.height(*r))?;
        let near = |dx: f32| self.timeline.time_at(l.x + dx);
        around(&self.timeline, rows[r], near(-6.0), near(6.0))
            .filter_map(|i| {
                let c = project.clips.get(i)?;
                if self.timeline.x_of(c.end()) - self.timeline.x_of(c.start) < 8.0 {
                    return None;
                }
                let s = shown(project, c)?;
                let b = box_of(&self.timeline, c.start, s.before, s.length, tops[r], self.timeline.height(rows[r]));
                b.contains(l.to_pos2()).then_some((s, b))
            })
            .last()
    }

    /// The panel position of the middle of the transition into a clip (tests drive the pointer
    /// with it), and its box's half width.
    pub fn transition_center(&self, id: &str) -> Option<(egui::Pos2, f32)> {
        let p = self.doc.project();
        let c = p.clip(id)?;
        let s = shown(p, c)?;
        let rows = crate::timeline::rows(p);
        let tops = self.timeline.row_tops(&rows);
        let r = rows.iter().position(|l| *l == c.track)?;
        let b = box_of(&self.timeline, c.start, s.before, s.length, tops[r], self.timeline.height(c.track));
        Some((self.timeline.rect.min + b.center().to_vec2(), b.width() / 2.0))
    }

    /// A press on the timeline: takes it when it is on a transition.
    pub(crate) fn transition_press(
        &mut self,
        l: egui::Vec2,
        project: &ValidProject,
        rows: &[TrackRef],
        tops: &[f32],
    ) -> bool {
        if self.tool != crate::app::Tool::Select {
            return false;
        }
        let Some((s, b)) = self.transition_at(l, project, rows, tops) else { return false };
        self.pending.push(Command::SelectTransition(Some(s.clip.clone())));
        if s.resizable()
            && let Some(c) = project.clip(&s.clip)
        {
            let rate = project.frame_rate;
            let before = rate.frame_round(s.before);
            let from = (before, (rate.frame_round(s.length) - before).max(0));
            let zone = EDGE_PX.min(b.width() / 3.0);
            let edge = if l.x < b.min.x + zone {
                Some(Edge::Start)
            } else if l.x > b.max.x - zone {
                Some(Edge::End)
            } else {
                None
            };
            let (head, tail) = room(project, c);
            let out = ops::clip_before(project, c).map(|o| rate.frame_round(o.duration)).unwrap_or(0);
            let tail = if matches!(s.look, Look::Dip) { i64::MAX } else { tail };
            // (Never less than it has: an imported one may lack footage already.)
            let most = (head.min(out).max(from.0), tail.min(rate.frame_round(c.duration)).max(from.1));
            self.timeline.drag = Some(Drag::Transition(TransitionDrag {
                clip: s.clip.clone(),
                edge,
                from_x: l.x,
                from,
                most,
                centred: ops::transition_align(project, c) == "center",
                before: from.0,
                after: from.1,
                limited: None,
            }));
        }
        true
    }

    /// The pointer moved with a transition held.
    pub(crate) fn transition_drag(&mut self, l: egui::Vec2, shift: bool, project: &Project) {
        let pps = self.timeline.pps;
        if let Some(Drag::Transition(d)) = &mut self.timeline.drag {
            let frames = ((l.x - d.from_x) as f64 / pps * project.frame_rate.as_f64()).round() as i64;
            d.to(frames, shift);
        }
    }

    /// A held transition let go: one edit when it changed.
    pub(crate) fn transition_release(&mut self, d: TransitionDrag) {
        if let Some(side) = d.limited {
            self.notify(format!("The {side} clip has no more unused footage for a longer transition."));
        }
        if (d.before, d.after) != d.from {
            self.pending.push(Command::EditTransition(d.clip, TransitionEdit::Span(d.before, d.after)));
        }
    }

    /// Draws the transitions in view (over the clips), with their pointer shapes and menus.
    pub(crate) fn draw_transitions(
        &mut self,
        ui: &mut Ui,
        painter: &egui::Painter,
        project: &ValidProject,
        rows: &[TrackRef],
        tops: &[f32],
        pointer: Option<egui::Vec2>,
    ) {
        let o = self.timeline.rect.min.to_vec2();
        let (from, to) = self.timeline.span(self.timeline.rect.width());
        let rate = project.frame_rate;
        let lanes = painter.clip_rect();
        let hovered = pointer
            .filter(|l| lanes.contains((*l + o).to_pos2()) && self.timeline.drag.is_none())
            .and_then(|l| self.transition_at(l, project, rows, tops).map(|(s, b)| (s, b, l)));
        for (r, lane) in rows.iter().enumerate() {
            let h = self.timeline.height(*lane);
            if tops[r] + h < crate::timeline::RULER_H || tops[r] > self.timeline.rect.height() {
                continue;
            }
            let near: Vec<usize> = around(&self.timeline, *lane, from, to).collect();
            for i in near {
                let Some(c) = project.clips.get(i) else { continue };
                let wide = self.timeline.x_of(c.end()) - self.timeline.x_of(c.start);
                if wide < 8.0 {
                    continue;
                }
                let Some(mut s) = shown(project, c) else { continue };
                let mut limited = None;
                let mut held = false;
                if let Some(Drag::Transition(d)) = &self.timeline.drag
                    && d.clip == c.id
                {
                    (s.before, s.length) = (rate.frames(d.before), rate.frames(d.before + d.after));
                    limited = d.limited;
                    held = true;
                }
                let b = box_of(&self.timeline, c.start, s.before, s.length, tops[r], h).translate(o);
                if !b.intersects(lanes) {
                    continue;
                }
                let selected = self.joins.selected.as_ref() == Some(&c.id);
                paint(painter, b, &s, selected, hovered.as_ref().is_some_and(|(x, ..)| x.clip == c.id));
                if held {
                    let n = rate.frame_round(s.length);
                    let text = match limited {
                        Some(side) => format!("{}: no more unused {side} footage", frames_text(n)),
                        None => frames_text(n),
                    };
                    let at = pos2(b.center().x, b.min.y - 2.0);
                    let g = painter.layout_no_wrap(
                        text,
                        FontId::proportional(11.0),
                        if limited.is_some() { theme::WARN } else { theme::TEXT },
                    );
                    let tag = Rect::from_center_size(at - vec2(0.0, 8.0), g.size() + vec2(8.0, 4.0));
                    painter.rect_filled(tag, 3.0, theme::BG);
                    painter.galley(tag.min + vec2(4.0, 2.0), g, theme::TEXT);
                }
                let name = match &s.follows {
                    Some(_) => format!("{} (follows the picture)", s.name()),
                    None => s.name(),
                };
                let label = format!("{name}, {}", frames_text(rate.frame_round(s.length)));
                let resp =
                    ui.interact(b.intersect(lanes), egui::Id::unique(("transition", c.id.as_str())), Sense::click());
                resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, selected, &label));
                if resp.secondary_clicked() {
                    self.pending.push(Command::SelectTransition(Some(c.id.clone())));
                    self.joins.menu = vec![("Transition", self.choices(&c.id, Edge::Start))];
                }
                resp.context_menu(|ui| {
                    for (_, choices) in self.joins.menu.clone() {
                        self.transition_choices(ui, choices);
                    }
                });
                if self.timeline.drag.is_none() {
                    resp.on_hover_text(label);
                }
            }
        }
        if self.tool != crate::app::Tool::Select {
            return;
        }
        if let Some((s, b, l)) = hovered {
            let zone = EDGE_PX.min(b.width() / 3.0);
            let edge = l.x < b.min.x + zone || l.x > b.max.x - zone;
            ui.ctx().set_cursor_icon(if s.resizable() && edge {
                CursorIcon::ResizeHorizontal
            } else {
                CursorIcon::PointingHand
            });
        }
    }

    /// The entries for a cut of `clip`, each with why it is not possible now.
    fn choices(&self, clip: &ClipId, edge: Edge) -> Vec<Choice> {
        let entries = menu_items(self.doc.project(), clip, edge).into_iter();
        let with_reason = entries.map(|item| {
            let why = match &item.command {
                _ if item.current => None,
                Command::EditTransition(id, e) => self.dry_run(|p, c, _| change(p, c, id, e)),
                Command::AddTransition(id, kind) => {
                    let place = self.doc.project().clip(id).map(|c| (c.track, c.start));
                    place.and_then(|at| self.dry_run(|p, c, _| add(p, c, at, kind, &mut 0)))
                }
                _ => None,
            };
            (item, why)
        });
        with_reason.collect()
    }

    /// The clip menu opens at `target`: what can be done at the cut there, else at the clip's two
    /// ends.
    pub(crate) fn open_transition_menu(&mut self, target: &MenuTarget) {
        let cuts = match (&target.cut, &target.clip) {
            (Some((_, incoming)), _) => vec![("Transition at this cut", incoming, Edge::Start)],
            (None, Some(clip)) => {
                vec![("Transition at its start", clip, Edge::Start), ("Transition at its end", clip, Edge::End)]
            }
            (None, None) => Vec::new(),
        };
        let menu = cuts.into_iter().map(|(title, clip, edge)| (title, self.choices(clip, edge)));
        self.joins.menu = menu.filter(|(_, choices)| !choices.is_empty()).collect();
    }

    /// The clip menu's part about transitions ([`crate::clip_menu::SECTIONS`]).
    pub(crate) fn transition_section(&mut self, ui: &mut Ui, _: &MenuTarget) {
        if !self.joins.menu.is_empty() {
            ui.separator();
        }
        for (title, choices) in self.joins.menu.clone() {
            ui.menu_button(title, |ui| self.transition_choices(ui, choices));
        }
    }

    fn transition_choices(&mut self, ui: &mut Ui, choices: Vec<Choice>) {
        let cut = choices.iter().find_map(|(item, _)| match &item.command {
            Command::EditTransition(id, TransitionEdit::Kind(_) | TransitionEdit::Style(..))
            | Command::AddTransition(id, _) => Some(id.clone()),
            _ => None,
        });
        for (item, why) in choices {
            let r = ui.add_enabled(why.is_none(), egui::Button::selectable(item.current, &item.label));
            let r = match why {
                Some(why) => r.on_disabled_hover_text(why),
                None => r,
            };
            if r.clicked() {
                self.pending.push(item.command);
                ui.close();
            }
        }
        if cut.is_some() && ui.button("More transitions…").clicked() {
            ui.close();
            if let Err(e) = self.ask_transition(cut) {
                self.notify_error(e);
            }
        }
    }

    /// Selects a transition (and no clip), or none.
    pub fn select_transition(&mut self, id: Option<ClipId>) {
        self.joins.note = None;
        if id.is_some() {
            self.select(Vec::new(), crate::commands::SelectMode::Replace);
        }
        self.joins.selected = id;
    }

    /// Drops the selection of a transition that is no longer there.
    pub(crate) fn check_transition(&mut self) {
        let p = self.doc.project();
        if self.joins.selected.as_ref().is_some_and(|id| p.clip(id).and_then(|c| shown(p, c)).is_none()) {
            self.joins.selected = None;
        }
    }

    /// Changes the transition into clip `id` (one edit).
    pub fn edit_transition(&mut self, id: &ClipId, edit: &TransitionEdit) -> Result<(), String> {
        let r = self.edit_sound(|p, c, _| change(p, c, id, edit));
        self.joins.note = r.as_ref().err().cloned();
        r.map(|_| ())
    }

    /// Adds a transition of `kind` at the cut clip `id` starts on (one edit).
    pub fn add_transition(&mut self, id: &ClipId, kind: &Transition) -> Result<(), String> {
        let (track, at) = self.doc.project().clip(id).map(|c| (c.track, c.start)).ok_or("That clip is gone.")?;
        self.add_transition_at(track, at, (kind, None))
    }

    /// Ctrl+D (picture) and Ctrl+Shift+D (sound): the default transition at the cut nearest the
    /// playhead, on the selected clip's track (the sound linked to a selected picture), else the
    /// first.
    /// It is a cross dissolve unless another was chosen in the gallery ([`crate::transition_gallery`]).
    pub fn default_transition(&mut self, audio: bool) -> Result<(), String> {
        let track = self.transition_track(audio)?;
        let chosen = if audio { Default::default() } else { self.prefs.default_transition.clone() };
        let style = Some(&chosen.style).filter(|s| **s != TransitionStyle::default());
        self.add_transition_at(track, self.doc.editor.time, (&chosen.kind, style))
    }

    /// The track the default transition goes on.
    pub(crate) fn transition_track(&self, audio: bool) -> Result<TrackRef, String> {
        let p = self.doc.project().clone();
        let mut chosen: Vec<TrackRef> = Vec::new();
        for c in self.selection.iter().filter_map(|id| p.clip(id)) {
            chosen.push(c.track);
            chosen.extend(c.link_group.iter().flat_map(|g| p.clips.in_group(g)).map(|c| c.track));
        }
        let first = if audio { TrackRef::audio(1) } else { TrackRef::video(1) };
        chosen.into_iter().find(|t| t.is_audio() == audio).or(first).ok_or_else(|| "There is no such track.".into())
    }

    fn add_transition_at(
        &mut self,
        track: TrackRef,
        at: Time,
        (kind, style): (&Transition, Option<&TransitionStyle>),
    ) -> Result<(), String> {
        let mut frames = 0;
        let changed = self.edit_sound(|p, c, _| add_styled(p, c, (track, at), (kind, style), &mut frames))?;
        let rate = self.doc.project().frame_rate;
        if changed && *kind != Transition::Fade && frames < rate.frame_round(DEFAULT_LENGTH) {
            self.notify(format!(
                "The clips here have little unused footage: the transition is {} long.",
                frames_text(frames)
            ));
        }
        Ok(())
    }

    /// The inspector for the selected transition; false when none is selected.
    pub(crate) fn transition_ui(&mut self, ui: &mut Ui) -> bool {
        let p = self.doc.project().clone();
        let Some(id) = self.joins.selected.clone() else { return false };
        let Some(clip) = p.clip(&id).cloned() else { return false };
        let Some(s) = shown(&p, &clip) else { return false };
        let audio = clip.kind == ClipKind::Audio;
        let rate = p.frame_rate;
        let mut edits: Vec<TransitionEdit> = Vec::new();
        ui.heading(if audio { "Sound transition" } else { "Transition" });
        let name = |c: &Clip| {
            c.title
                .clone()
                .filter(|t| !t.is_empty())
                .or(p.media_of(c).map(|m| m.name.clone()))
                .unwrap_or_else(|| "clip".into())
        };
        let from = ops::clip_before(&p, &clip).map_or("nothing".to_string(), |c| name(c));
        ui.label(format!("From {from} to {}", name(&clip)));
        ui.label(
            RichText::new(format!(
                "{}{}, cut at {}",
                if audio { "A" } else { "V" },
                clip.track.index(),
                p.timecode().label(clip.start)
            ))
            .color(theme::MUTED),
        );
        ui.add_space(6.0);
        let muted = |ui: &mut Ui, text: String| {
            ui.add(egui::Label::new(RichText::new(text).color(theme::MUTED)).wrap());
        };
        if s.look == Look::Imported {
            ui.label(RichText::new("Not editable").strong().color(theme::WARN));
            let what = clip.transition_match_name.as_deref().unwrap_or("A transition Splice has no equal for");
            muted(
                ui,
                format!(
                    "{what} was imported from another editor and is kept for the way back. Here it plays as a {}. \
                     Remove it to put another in its place.",
                    if audio { "cut" } else { "cross dissolve" }
                ),
            );
        }
        egui::Grid::new("transition").num_columns(2).spacing([10.0, 6.0]).show(ui, |ui| {
            if s.look != Look::Imported && !audio {
                edits.extend(crate::transition_look::rows(ui, &s, &p));
            }
            if s.look != Look::Imported && clip.kind != ClipKind::Title && (audio || self.sounds(&clip)) {
                let l = ui.label(if audio { "Type" } else { "Its sound" });
                if let Some(t) = sound_choice(ui, &p, &clip, l.id) {
                    edits.push(TransitionEdit::Sound(t));
                }
                ui.end_row();
            }
            let l = ui.label("Length");
            let frames = rate.frame_round(s.length) as f64;
            ui.horizontal(|ui| {
                let f = ui
                    .add_enabled_ui(s.resizable(), |ui| {
                        crate::sound_fx::field(ui, ui.scope_id().with("transition-length"), frames, |v| {
                            v.range(1.0..=rate.frame_round(MOST) as f64).suffix(" frames").max_decimals(0).speed(0.25)
                        })
                    })
                    .inner;
                f.response.labelled_by(l.id);
                if let Some(n) = f.set {
                    edits.push(TransitionEdit::Length(n.round() as i64));
                }
                ui.label(
                    RichText::new(format!("{:.2} s", rate.frames(f.live.round() as i64).as_secs_f64()))
                        .monospace()
                        .color(theme::MUTED),
                );
            });
            ui.end_row();
            let l = ui.label("Alignment");
            let now = ops::transition_align(&p, &clip);
            let names = [("center", "Centred on the cut"), ("start", "Starts at the cut"), ("end", "Ends at the cut")];
            let text = names.iter().find(|n| n.0 == now).map_or("Off centre", |n| n.1);
            ui.add_enabled_ui(s.resizable(), |ui| {
                egui::ComboBox::from_id_salt("transition-align")
                    .selected_text(text)
                    .show_ui(ui, |ui| {
                        for (key, label) in names {
                            if ui.selectable_label(now == key, label).clicked() && now != key {
                                edits.push(TransitionEdit::Align(key));
                            }
                        }
                    })
                    .response
                    .labelled_by(l.id);
            });
            ui.end_row();
        });
        if s.follows.is_some() {
            muted(ui, "It follows the linked picture's transition: change the length there.".into());
        } else if s.look != Look::Imported {
            muted(ui, room_text(&p, &clip));
        }
        if let Some(text) = crate::transition_look::explained(&s) {
            muted(ui, text.into());
        }
        if let Some(note) = &self.joins.note {
            ui.add(egui::Label::new(RichText::new(note).color(theme::WARN)).wrap());
        }
        ui.add_space(4.0);
        let mut more = false;
        ui.horizontal(|ui| {
            if ui.button("Remove transition").on_hover_text("Delete").clicked() {
                edits.push(TransitionEdit::Remove);
            }
            more = !audio && s.look != Look::Imported && ui.button("Gallery…").on_hover_text("See them move").clicked();
        });
        if let Some(Err(e)) = more.then(|| self.ask_transition(Some(id.clone()))) {
            self.notify_error(e);
        }
        self.pending.extend(edits.into_iter().map(|e| Command::EditTransition(id.clone(), e)));
        true
    }

    /// Whether a clip makes sound of its own (a sound clip, or a picture clip with its camera
    /// sound on).
    pub(crate) fn sounds(&self, clip: &Clip) -> bool {
        let p = self.doc.project();
        match clip.kind {
            ClipKind::Audio => true,
            ClipKind::Video => {
                clip.embedded_audio != Some(false) && p.media_of(clip).is_some_and(|m| ops::has_sound(p, m))
            }
            _ => false,
        }
    }
}

/// The choice of how a clip's sound comes in (`inspector.js` `audioRouting`); the new choice when
/// one is made.
pub(crate) fn sound_choice(ui: &mut Ui, p: &Project, clip: &Clip, label: egui::Id) -> Option<AudioTransition> {
    let mut auto = clip.clone();
    auto.audio_transition = None;
    let follows = follows_picture(p, clip);
    let plain = splice_audio::plan::sound_in(p, &auto).ok().flatten();
    let auto_text = format!(
        "Automatic: {}{}",
        plain.map_or("cut", |s| if s.crossfade { "crossfade" } else { "dip" }),
        if follows || clip.kind == ClipKind::Video { ", as the picture" } else { "" }
    );
    let names = [
        (AudioTransition::Auto, auto_text.as_str()),
        (AudioTransition::Cut, "Cut"),
        (AudioTransition::Crossfade, "Crossfade"),
        (AudioTransition::Dip, "Dip (out, then in)"),
    ];
    let now = clip.audio_transition.clone().unwrap_or(AudioTransition::Auto);
    let text = names.iter().find(|n| n.0 == now).map_or("Unknown", |n| n.1).to_string();
    let mut chosen = None;
    egui::ComboBox::from_id_salt(("sound-in", clip.id.as_str()))
        .selected_text(text)
        .show_ui(ui, |ui| {
            for (t, name) in &names {
                if ui.selectable_label(now == *t, *name).clicked() && now != *t {
                    chosen = Some(t.clone());
                }
            }
        })
        .response
        .labelled_by(label);
    chosen
}

/// One transition's box: its shape says what it is.
fn paint(p: &egui::Painter, b: Rect, s: &Shown, selected: bool, hovered: bool) {
    let base = match s.look {
        Look::Imported => Color32::from_rgb(0x6a, 0x6a, 0x6a),
        _ if s.follows.is_some() => Color32::from_rgb(0x55, 0x50, 0x78),
        _ => Color32::from_rgb(0x7b, 0x68, 0xc4),
    };
    p.rect_filled(b, 2.0, base.gamma_multiply(if selected || hovered { 1.0 } else { 0.88 }));
    let i = b.shrink(2.0);
    let line = Stroke::new(1.2, Color32::from_white_alpha(170));
    let dark = Color32::from_black_alpha(110);
    let inner = p.with_clip_rect(i.intersect(p.clip_rect()));
    let own = s.style.motion.as_deref().filter(|_| matches!(s.look, Look::Dissolve | Look::Wipe));
    match s.look {
        _ if crate::transition_look::mark(&inner, i, own, line, dark) => {}
        Look::Dissolve => {
            inner.add(Shape::convex_polygon(
                vec![i.left_bottom(), i.right_top(), i.right_bottom()],
                dark,
                Stroke::NONE,
            ));
            inner.line_segment([i.left_bottom(), i.right_top()], line);
        }
        Look::Wipe => {
            inner.rect_filled(Rect::from_min_max(i.min, pos2(i.center().x, i.max.y)), 0.0, dark);
            inner.line_segment([i.center_top(), i.center_bottom()], line);
        }
        Look::Dip | Look::SoundDip => {
            let foot = pos2(i.center().x, i.max.y);
            inner.add(Shape::convex_polygon(vec![i.left_top(), i.right_top(), foot], dark, Stroke::NONE));
            inner.add(Shape::line(vec![i.left_top(), foot, i.right_top()], line));
        }
        Look::Crossfade => {
            inner.line_segment([i.left_bottom(), i.right_top()], line);
            inner.line_segment([i.left_top(), i.right_bottom()], line);
        }
        Look::Imported => {
            let mut x = i.min.x - i.height();
            while x < i.max.x {
                inner.line_segment([pos2(x, i.max.y), pos2(x + i.height(), i.min.y)], Stroke::new(1.0, dark));
                x += 6.0;
            }
        }
    }
    let edge =
        if selected { Stroke::new(2.0, theme::ACCENT) } else { Stroke::new(1.0, Color32::from_white_alpha(190)) };
    p.rect_stroke(b, 2.0, edge, StrokeKind::Inside);
    if b.width() > 84.0 {
        inner.text(
            i.left_top() + vec2(3.0, 0.0),
            egui::Align2::LEFT_TOP,
            s.name(),
            FontId::proportional(10.0),
            theme::TEXT,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The box on the timeline says what the inspector says.
    #[test]
    fn a_box_on_the_timeline_says_which_way_it_goes() {
        let s = Shown {
            clip: "c".into(),
            look: Look::Wipe,
            style: TransitionStyle {
                motion: Some("push".into()),
                direction: Some("left".into()),
                ..Default::default()
            },
            before: Time::ZERO,
            length: Time::from_secs(1),
            follows: None,
        };
        let ctx = egui::Context::default();
        let b = Rect::from_min_size(pos2(10.0, 10.0), vec2(150.0, 20.0));
        let mut out = ctx.run_ui(Default::default(), |ui| paint(ui.painter(), b, &s, false, false));
        out.textures_delta.clear();
        let texts = out.shapes.iter().filter_map(|s| match &s.shape {
            Shape::Text(t) => Some(t.galley.text().to_string()),
            _ => None,
        });
        assert_eq!(texts.collect::<Vec<_>>(), ["Push to the left"]);
    }

    fn drag(edge: Option<Edge>, from: (i64, i64), most: (i64, i64), centred: bool) -> TransitionDrag {
        TransitionDrag {
            clip: "c".into(),
            edge,
            from_x: 0.0,
            from,
            most,
            centred,
            before: from.0,
            after: from.1,
            limited: None,
        }
    }

    #[test]
    fn a_drag_keeps_a_centred_transition_centred_and_stops_at_the_footage() {
        let mut d = drag(Some(Edge::End), (12, 12), (100, 20), true);
        d.to(5, false);
        assert_eq!((d.before, d.after, d.limited), (17, 17, None));
        d.to(30, false);
        assert_eq!((d.before, d.after, d.limited), (20, 20, Some("outgoing")));
        d.to(-40, false);
        assert_eq!((d.before, d.after), (0, 1), "never less than a frame");
        // One side only (Shift).
        d.to(5, true);
        assert_eq!((d.before, d.after), (12, 17));
        // The middle slides it over the cut.
        let mut d = drag(None, (12, 12), (100, 20), true);
        d.to(6, false);
        assert_eq!((d.before, d.after), (6, 18));
        d.to(20, false);
        assert_eq!((d.before, d.after), (4, 20));
        // From the start alignment, the left edge pulled out over the outgoing clip.
        let mut d = drag(Some(Edge::Start), (0, 24), (10, 24), false);
        d.to(-6, false);
        assert_eq!((d.before, d.after, d.limited), (6, 24, None));
        d.to(-16, false);
        assert_eq!((d.before, d.after, d.limited), (10, 24, Some("incoming")));
    }
}
