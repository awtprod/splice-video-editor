//! Trim mode, as the reference's `trim-mode.js`: `T` (or Shift+T) enters it on the cut nearest
//! the playhead on the selected clip's track; `T` cycles the trim type (roll, ripple out,
//! ripple in, trim out, trim in, skipping those the cut cannot take); `,` and `.` trim a frame
//! (Shift: ten); Up and Down go to the previous and next cut on the track; Escape or Shift+T
//! leave. Each trim is one edit through the model (refusals say why); the playhead follows the
//! cut (a frame before it for the out types).

use egui::{Key, Modifiers, RichText, Ui};
use splice_model::Time;
use splice_model::edit::Edge;
use splice_model::schema::{Clip, ClipKind, Project, TrackRef};

use crate::app::SpliceApp;
use crate::commands::Command;
use crate::theme;

/// What a trim moves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrimKind {
    /// Both sides of the cut (A's end and B's start together).
    Roll,
    /// A's end, later clips follow.
    RippleOut,
    /// B's start, later clips follow.
    RippleIn,
    /// A's end, leaving a gap or covering one.
    TrimOut,
    /// B's start, leaving a gap or covering one.
    TrimIn,
}

impl TrimKind {
    pub const ALL: [TrimKind; 5] =
        [TrimKind::Roll, TrimKind::RippleOut, TrimKind::RippleIn, TrimKind::TrimOut, TrimKind::TrimIn];
    pub fn label(self) -> &'static str {
        match self {
            TrimKind::Roll => "Roll",
            TrimKind::RippleOut => "Ripple out",
            TrimKind::RippleIn => "Ripple in",
            TrimKind::TrimOut => "Trim out",
            TrimKind::TrimIn => "Trim in",
        }
    }
    fn out(self) -> bool {
        matches!(self, TrimKind::RippleOut | TrimKind::TrimOut)
    }
    /// Whether a cut with these sides can take this trim.
    fn usable(self, a: bool, b: bool) -> bool {
        match self {
            TrimKind::Roll => a && b,
            TrimKind::RippleOut | TrimKind::TrimOut => a,
            TrimKind::RippleIn | TrimKind::TrimIn => b,
        }
    }
}

/// Trim mode's state: the cut and what a trim moves.
#[derive(Clone, Debug, PartialEq)]
pub struct TrimMode {
    pub track: TrackRef,
    pub kind_of_track: ClipKind,
    /// The cut's time.
    pub at: Time,
    pub kind: TrimKind,
}

/// The clips either side of a cut on a track: A ends there, B starts there.
pub fn sides(p: &Project, track: TrackRef, kind: &ClipKind, at: Time) -> (Option<Clip>, Option<Clip>) {
    let half = p.frame_rate.frame().as_secs_f64() / 2.0;
    let near = |t: Time| (t.as_secs_f64() - at.as_secs_f64()).abs() < half;
    let on = |c: &&std::sync::Arc<Clip>| {
        c.track == track && (c.kind == *kind || (*kind != ClipKind::Audio && c.kind != ClipKind::Audio))
    };
    let a = p.clips.iter().filter(on).find(|c| near(c.start + c.duration)).map(|c| (**c).clone());
    let b = p.clips.iter().filter(on).find(|c| near(c.start)).map(|c| (**c).clone());
    (a, b)
}

/// The cuts on a track (every clip start and end), in order.
pub fn cuts(p: &Project, track: TrackRef, kind: &ClipKind) -> Vec<Time> {
    let mut v: Vec<Time> = p
        .clips
        .iter()
        .filter(|c| c.track == track && (c.kind == *kind || (*kind != ClipKind::Audio && c.kind != ClipKind::Audio)))
        .flat_map(|c| [c.start, c.start + c.duration])
        .collect();
    v.sort();
    v.dedup();
    v
}

fn nearest(v: &[Time], t: Time) -> Option<Time> {
    v.iter().copied().min_by(|a, b| {
        let da = (a.as_secs_f64() - t.as_secs_f64()).abs();
        let db = (b.as_secs_f64() - t.as_secs_f64()).abs();
        da.total_cmp(&db)
    })
}

impl SpliceApp {
    /// Enters trim mode on the cut nearest the playhead (the selected clip's track, else V1).
    pub fn enter_trim(&mut self) -> Result<(), String> {
        let p = self.doc.project().clone();
        let sel = self.primary_clip().and_then(|id| p.clip(&id).cloned());
        let (track, kind) = match &sel {
            Some(c) => (c.track, c.kind.clone()),
            None => {
                let c = p.clips.iter().filter(|c| c.kind != ClipKind::Audio).min_by_key(|c| c.track.index());
                let c = c.ok_or("Trim mode needs a clip on the timeline.")?;
                (c.track, c.kind.clone())
            }
        };
        let at =
            nearest(&cuts(&p, track, &kind), self.doc.editor.time).ok_or("There is no cut on this track to trim.")?;
        let (a, b) = sides(&p, track, &kind, at);
        let first = TrimKind::ALL.into_iter().find(|k| k.usable(a.is_some(), b.is_some())).unwrap_or(TrimKind::Roll);
        self.trim = Some(TrimMode { track, kind_of_track: kind, at, kind: first });
        self.seek(at);
        self.notify(format!("Trim mode: {}. T changes the type, comma and period trim, Escape leaves.", first.label()));
        Ok(())
    }

    /// Trim mode's next usable type.
    pub fn cycle_trim(&mut self) {
        let p = self.doc.project().clone();
        let Some(t) = self.trim.as_mut() else { return };
        let (a, b) = sides(&p, t.track, &t.kind_of_track, t.at);
        let i = TrimKind::ALL.iter().position(|k| *k == t.kind).unwrap_or(0);
        for n in 1..=5 {
            let k = TrimKind::ALL[(i + n) % 5];
            if k.usable(a.is_some(), b.is_some()) {
                t.kind = k;
                break;
            }
        }
    }

    /// Goes to the previous or next cut on the trimmed track.
    pub fn trim_move(&mut self, forward: bool) {
        let p = self.doc.project().clone();
        let Some(t) = self.trim.clone() else { return };
        let all = cuts(&p, t.track, &t.kind_of_track);
        let next =
            if forward { all.into_iter().find(|c| *c > t.at) } else { all.into_iter().rev().find(|c| *c < t.at) };
        if let Some(at) = next {
            let (a, b) = sides(&p, t.track, &t.kind_of_track, at);
            let kind = if t.kind.usable(a.is_some(), b.is_some()) {
                t.kind
            } else {
                TrimKind::ALL.into_iter().find(|k| k.usable(a.is_some(), b.is_some())).unwrap_or(t.kind)
            };
            self.trim = Some(TrimMode { at, kind, ..t });
            self.seek(at);
        }
    }

    /// Trims the cut by `frames` (negative: earlier).
    pub fn trim_by(&mut self, frames: i64) -> Result<(), String> {
        let p = self.doc.project().clone();
        let t = self.trim.clone().ok_or("Trim mode is off.")?;
        let (a, b) = sides(&p, t.track, &t.kind_of_track, t.at);
        let frame = p.frame_rate.frame();
        let delta = p.frame_rate.frames(frames.abs());
        let shift = |x: Time| if frames < 0 { if x > delta { x - delta } else { Time::ZERO } } else { x + delta };
        let missing = || format!("This cut has no clip for {}.", t.kind.label().to_lowercase());
        let id = |c: &Option<Clip>| c.as_ref().map(|c| c.id.clone()).ok_or_else(missing);
        let cmd = match t.kind {
            TrimKind::Roll => Command::Roll { left: id(&a)?, right: id(&b)?, at: shift(t.at) },
            TrimKind::RippleOut | TrimKind::TrimOut => Command::Trim {
                id: id(&a)?,
                edge: Edge::End,
                at: shift(t.at),
                ripple: t.kind == TrimKind::RippleOut,
                linked: true,
            },
            TrimKind::RippleIn | TrimKind::TrimIn => Command::Trim {
                id: id(&b)?,
                edge: Edge::Start,
                at: shift(t.at),
                ripple: t.kind == TrimKind::RippleIn,
                linked: true,
            },
        };
        let before = self.doc.editor.undo_depth();
        self.run(cmd)?;
        if self.doc.editor.undo_depth() == before {
            return Err("That trim changes nothing.".into());
        }
        // Where the cut is now: a ripple in keeps A's end where it was (B's start moves out
        // of the way and later clips follow); every other trim moves the cut.
        let new_at = match t.kind {
            TrimKind::RippleIn => t.at,
            _ => shift(t.at),
        };
        self.trim = Some(TrimMode { at: new_at, ..t.clone() });
        let head = if t.kind.out() && new_at >= frame { new_at - frame } else { new_at };
        self.seek(head);
        Ok(())
    }

    /// The keys trim mode takes (see the module documentation).
    pub fn trim_key(&mut self, key: Key, mods: Modifiers) -> Option<Command> {
        if mods.command || mods.ctrl || mods.alt {
            return None;
        }
        if self.trim.is_none() {
            return (key == Key::T).then_some(Command::TrimMode(true));
        }
        let ten = if mods.shift { 10 } else { 1 };
        Some(match key {
            Key::T if mods.shift => Command::TrimMode(false),
            Key::T => Command::TrimCycle,
            Key::Escape => Command::TrimMode(false),
            Key::Comma => Command::TrimBy(-ten),
            Key::Period => Command::TrimBy(ten),
            Key::ArrowUp => Command::TrimNext(false),
            Key::ArrowDown => Command::TrimNext(true),
            _ => return None,
        })
    }

    /// Trim mode's bar over the program monitor: the cut, the type, and the trim buttons.
    pub fn trim_bar(&mut self, ui: &mut Ui) {
        let Some(t) = self.trim.clone() else { return };
        let p = self.doc.project().clone();
        let (a, b) = sides(&p, t.track, &t.kind_of_track, t.at);
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("TRIM").strong().color(theme::ACCENT));
            let name = |c: &Option<Clip>| {
                c.as_ref()
                    .map(|c| {
                        c.title
                            .clone()
                            .filter(|t| !t.is_empty())
                            .or_else(|| p.media_of(c).map(|m| m.name.clone()))
                            .unwrap_or_default()
                    })
                    .unwrap_or_else(|| "gap".into())
            };
            ui.label(RichText::new(format!("A {} | B {} at {}", name(&a), name(&b), p.timecode().label(t.at))).small());
            for k in TrimKind::ALL {
                let usable = k.usable(a.is_some(), b.is_some());
                if ui.add_enabled(usable, egui::RadioButton::new(t.kind == k, k.label())).clicked()
                    && let Some(m) = self.trim.as_mut()
                {
                    m.kind = k;
                }
            }
            for (label, n) in [("-10", -10), ("-1", -1), ("+1", 1), ("+10", 10)] {
                if ui.small_button(label).on_hover_text(format!("Trim {n:+} frames")).clicked() {
                    self.pending.push(Command::TrimBy(n));
                }
            }
            if ui.small_button("Done").on_hover_text("Leave trim mode (Escape)").clicked() {
                self.pending.push(Command::TrimMode(false));
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_a_cut_can_take() {
        assert!(TrimKind::Roll.usable(true, true));
        assert!(!TrimKind::Roll.usable(true, false));
        assert!(TrimKind::RippleOut.usable(true, false) && !TrimKind::RippleIn.usable(true, false));
        assert!(TrimKind::TrimIn.usable(false, true));
    }
}
