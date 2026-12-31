//! The secondary corrections on the program monitor: the open one's window with a mask's handles,
//! the eyedropper, and which selection "Show selection" shows.
//!
//! The eyedropper reads the picture the correction's ranges are compared with: the clip's own,
//! after its primary grade and the corrections before this one, without its opacity and effects.
//! An adjustment clip's is what lies below it.

use egui::{Rect, Sense, Ui};
use splice_model::schema::{Clip, ClipKind, Effects};
use splice_model::secondary::{self, Qualifier, Range};
use splice_model::track::Target;
use splice_model::{ClipId, ValidProject};
use splice_render::secondary::Reading;

use crate::app::{SpliceApp, Tab};
use crate::commands::Command;
use crate::effects::{ClipFx, MaskView};
use crate::grade;

/// What a click with the eyedropper does to the ranges.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pick {
    /// Sets them round the colour.
    Set,
    /// Widens them to hold it.
    Add,
    /// Narrows one to leave it out.
    Remove,
}

/// The clip with correction `id`'s window as its one mask: what the masks' handles work on.
fn as_mask(c: &Clip, id: u8) -> Option<Clip> {
    let window = secondary::find(c, id)?.window.clone()?;
    let mut c = c.clone();
    c.effects = Some(Effects { masks: Some(vec![window]), ..Default::default() });
    let prefix = secondary::key(id, "window.");
    let keys = c.keyframes.iter().flatten();
    let keys = keys.filter_map(|(n, k)| Some((format!("mask.0.{}", n.strip_prefix(&prefix)?), k.clone())));
    c.keyframes = Some(keys.collect());
    Some(c)
}

/// Puts a dragged mask back as correction `id`'s window.
fn from_mask(c: &mut Clip, id: u8, fx: ClipFx) {
    let window = fx.effects.and_then(|e| e.masks).and_then(|m| m.into_iter().next());
    if let Some(s) = secondary::find_mut(c, id) {
        s.window = window;
    }
    let prefix = secondary::key(id, "window.");
    let keys = c.keyframes.get_or_insert_with(Default::default);
    keys.retain(|n, _| !n.starts_with(&prefix));
    for (n, k) in fx.keyframes.into_iter().flatten() {
        if let Some(field) = n.strip_prefix("mask.0.") {
            keys.insert(format!("{prefix}{field}"), k);
        }
    }
}

/// How far round a picked colour its ranges go, and their softness: hue, saturation, luma.
const ROUND: [(f64, f64); 3] = [(12.0, 10.0), (20.0, 10.0), (25.0, 10.0)];
/// How far beyond an added or removed colour a range's end is put.
const BEYOND: f64 = 3.0;

fn tenth(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

/// The ranges after a click on the signal colour `rgb` (0..1), or why there are none.
pub fn picked(q: Option<&Qualifier>, pick: Pick, rgb: [f64; 3]) -> Result<Qualifier, String> {
    let rgb = rgb.map(|v| v as f32);
    let c = Reading::of(rgb);
    // Next to grey a hue is noise.
    let hue = c.hue.filter(|_| c.colour >= 1.0 && c.saturation >= 0.06).map(|h| f64::from(h) * 360.0);
    let (sat, luma) = (f64::from(c.saturation) * 100.0, f64::from(c.luma) * 100.0);
    let mut out = q.cloned().unwrap_or_default();
    let drawn = splice_engine::secondary::qualifier(&out);
    if pick == Pick::Set {
        let round = |v: f64, (by, soft): (f64, f64)| {
            Some(Range::new(tenth((v - by).max(0.0)), tenth((v + by).min(100.0)), soft))
        };
        out.hue = hue.map(|h| {
            let (by, soft) = ROUND[0];
            Range::new(tenth((h - by).rem_euclid(360.0)), tenth((h + by).rem_euclid(360.0)), soft)
        });
        out.saturation = if hue.is_some() {
            round(sat, ROUND[1])
        } else {
            Some(Range::new(0.0, tenth((sat + 6.0).min(100.0)), 4.0))
        };
        out.luma = round(luma, ROUND[2]);
        return Ok(out);
    }
    let Some(drawn) = drawn else {
        return Err("Every colour is selected: pick one first.".into());
    };
    let m = drawn.matte(rgb);
    if pick == Pick::Add {
        if m >= 1.0 {
            return Err("That colour is selected already.".into());
        }
        if let Some(r) = out.hue.as_mut() {
            let h = hue.ok_or("That spot is nearly grey, and no hue range holds grey: switch Hue off to select it.")?;
            let (down, up) = ((r.low - h).rem_euclid(360.0), (h - r.high).rem_euclid(360.0));
            let span = (r.high - r.low).rem_euclid(360.0);
            if down + span + BEYOND >= 360.0 && up + span + BEYOND >= 360.0 && (h - r.low).rem_euclid(360.0) > span {
                (r.low, r.high) = (0.0, 360.0);
            } else if (h - r.low).rem_euclid(360.0) > span && r.high - r.low < 360.0 {
                if down < up {
                    r.low = tenth((h - BEYOND).rem_euclid(360.0));
                } else {
                    r.high = tenth((h + BEYOND).rem_euclid(360.0));
                }
            }
        }
        for (r, v) in [(out.saturation.as_mut(), sat), (out.luma.as_mut(), luma)] {
            let Some(r) = r else { continue };
            if v < r.low {
                r.low = tenth((v - BEYOND).max(0.0));
            } else if v > r.high {
                r.high = tenth((v + BEYOND).min(100.0));
            }
        }
        return Ok(out);
    }
    if m <= 0.0 {
        return Err("That colour is not selected.".into());
    }
    // The end to move is the one that takes the least of its range away. (A colour is first its
    // hue: a face is told from a red ball by that, not by how bright the spot was.)
    let mut best: Option<(f64, usize, Range)> = None;
    for (i, v) in [hue, Some(sat), Some(luma)].into_iter().enumerate() {
        let round = i == 0;
        let there = [&out.hue, &out.saturation, &out.luma][i].clone();
        // (A range that is not there is a whole one that can be cut; the hue's has no ends.)
        let r = there.or((!round).then(|| Range::new(0.0, 100.0, ROUND[i].1)));
        let (Some(r), Some(v)) = (r, v) else { continue };
        let soft = r.soft.unwrap_or(0.0) + BEYOND;
        let span = if round && r.high < r.low { r.high + 360.0 - r.low } else { r.high - r.low };
        if round && span >= 360.0 {
            continue;
        }
        // The colour's place from the range's start (a soft edge's is outside 0..span).
        let at =
            if round { (v - r.low + 180.0 - span / 2.0).rem_euclid(360.0) - 180.0 + span / 2.0 } else { v - r.low };
        for (cut, from_low) in [(at + soft, true), (span - at + soft, false)] {
            let cost = cut / span / if round { 3.0 } else { 1.0 };
            if cut >= span || cut <= 0.0 || best.as_ref().is_some_and(|b| b.0 <= cost) {
                continue;
            }
            let wrap = |v: f64| tenth(if round { v.rem_euclid(360.0) } else { v });
            let mut r = r.clone();
            if from_low {
                r.low = wrap(r.low + cut);
            } else {
                r.high = wrap(r.high - cut);
            }
            best = Some((cost, i, r));
        }
    }
    let (_, i, r) = best.ok_or("That colour is in the middle of the selection: narrow a range by hand.")?;
    *[&mut out.hue, &mut out.saturation, &mut out.luma][i] = Some(r);
    Ok(out)
}

impl SpliceApp {
    /// The clip and its open correction, while the colour page's list shows it.
    pub(crate) fn secondary_in_hand(&self) -> Option<(std::sync::Arc<Clip>, u8)> {
        let tab = Tab::Colour;
        if !(self.visible.contains(&tab) || self.visible_before.contains(&tab)) || !self.secondaries.unfolded {
            return None;
        }
        let clip = self.effects_clip()?;
        let id = self.open_secondary(&clip)?;
        Some((clip, id))
    }

    /// Ends the eyedropper and "Show selection" once another correction is in hand than the one
    /// they were chosen for (of the clip or of another; another sequence or project ends them as it
    /// comes in).
    pub(crate) fn hold_secondary(&mut self) {
        let held = self.effects_clip().and_then(|c| Some((c.id.clone(), self.open_secondary(&c)?)));
        if held != self.secondaries.held {
            self.secondaries.held = held;
            self.secondaries.let_go();
        }
    }

    /// The clip and correction the eyedropper picks for.
    pub(crate) fn secondary_picking(&self) -> Option<(ClipId, u8)> {
        self.secondaries.picking?;
        self.secondary_in_hand().map(|(c, id)| (c.id.clone(), id))
    }

    /// The clip and correction whose selection the monitor shows.
    pub(crate) fn selection_shown(&self) -> Option<(ClipId, u8)> {
        self.secondary_in_hand().filter(|_| self.secondaries.show).map(|(c, id)| (c.id.clone(), id))
    }

    /// The clip and correction whose window's handles are on the monitor.
    fn window_in_hand(&self) -> Option<(std::sync::Arc<Clip>, u8)> {
        // The effect controls' own overlay goes first where both are open.
        let fx = Tab::Effects;
        let theirs = (self.visible.contains(&fx) || self.visible_before.contains(&fx))
            && (self.effects.picking || self.effects.mask.is_some());
        let (c, id) = self.secondary_in_hand().filter(|_| !theirs)?;
        let t = self.doc.editor.time;
        let inside = t >= c.start && t < c.start + c.duration;
        (inside && secondary::find(&c, id)?.window.as_ref().is_some_and(|w| !w.is_map())).then_some((c, id))
    }

    /// The monitor's clicks are the eyedropper's or a window's.
    pub(crate) fn secondaries_on_monitor(&self) -> bool {
        self.secondary_picking().is_some() || self.window_in_hand().is_some()
    }

    /// The monitor overlay: the eyedropper's click, the open correction's window. `rect` is where
    /// the program picture is.
    pub(crate) fn secondaries_overlay(&mut self, ui: &mut Ui, rect: Rect) {
        if let (Some((clip, id)), Some(pick)) = (self.secondary_picking(), self.secondaries.picking) {
            self.secondaries.drag = None;
            let resp = ui.interact(rect, egui::Id::unique("secondary-overlay"), Sense::click());
            if resp.hovered() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
            }
            if resp.clicked()
                && let Some(p) = resp.interact_pointer_pos()
            {
                let at = [(p.x - rect.min.x) / rect.width(), (p.y - rect.min.y) / rect.height()];
                self.pending.push(Command::PickSecondary(clip, id, pick, at));
            }
            return;
        }
        let Some((clip0, id)) = self.window_in_hand() else {
            self.secondaries.drag = None;
            return;
        };
        let shown = self.secondaries_clip(&clip0);
        let Some(map) = self.mask_map(&clip0.id, Target::Window(id), rect) else { return };
        let (Some(base), Some(clip)) = (as_mask(&clip0, id), as_mask(&shown, id)) else { return };
        let resp = ui.interact(rect, egui::Id::unique("secondary-overlay"), Sense::click_and_drag());
        let local = self.clip_local(&clip0);
        let view = MaskView { rect, map, clip0: &base, clip: &clip, mask: 0, local };
        let mut drag = self.secondaries.drag.take();
        let change = self.mask_on_monitor(ui, &resp, &view, &mut drag);
        self.secondaries.drag = drag;
        if let Some((fx, done)) = change {
            let mut c = (*clip0).clone();
            from_mask(&mut c, id, fx);
            self.secondaries_change(&c, done);
        }
    }

    /// Where the open correction's window handles are on the program monitor (`None`: it has no
    /// window there).
    pub fn window_handles(&self) -> Option<Vec<(crate::effects::Handle, egui::Pos2)>> {
        let (clip0, id) = self.window_in_hand()?;
        let clip = as_mask(&self.secondaries_clip(&clip0), id)?;
        self.handles_of(&clip, 0, Target::Window(id))
    }

    /// The eyedropper's click for correction `id` of a clip, at fractions of the frame.
    pub(crate) fn pick_secondary(&mut self, clip: &ClipId, id: u8, pick: Pick, at: [f32; 2]) -> Result<(), String> {
        let c = self.doc.project().clip(clip).cloned().ok_or("That clip is gone.")?;
        let old = secondary::find(&c, id).ok_or("That correction is gone.")?.qualifier.clone();
        let rgb = self.read_sample(&c, at)?.map(|v| v / 255.0);
        let q = picked(old.as_ref(), pick, rgb)?;
        self.edit(|p, ctx, _| {
            grade::edit_clip(p, clip, ctx, |c| {
                if let Some(s) = secondary::find_mut(c, id) {
                    s.qualifier = Some(q);
                }
            })
        })?;
        if pick == Pick::Set {
            self.secondaries.picking = None;
        }
        Ok(())
    }

    /// The project the eyedropper samples for correction `id` of `clip`.
    pub(crate) fn secondary_sample(&mut self, shown: &ValidProject, clip: &ClipId, id: u8) -> Option<ValidProject> {
        if let Some((base, cid, sid, made)) = &self.secondaries.sample
            && ValidProject::ptr_eq(base, shown)
            && (cid, *sid) == (clip, id)
        {
            return Some(made.clone());
        }
        let own = shown.clip(clip)?.clone();
        let adjustment = self.is_adjustment(&own);
        let mut next = shown.to_project();
        for i in 0..next.clips.len() {
            let mut c = next.clips.make_mut(i);
            if c.kind == ClipKind::Audio {
                continue;
            }
            if c.id != own.id {
                if !adjustment || c.track.index() >= own.track.index() {
                    c.enabled = Some(false);
                }
                continue;
            }
            crate::finish_ui::unfinished(&mut c);
            c.effects = None;
            c.opacity = None;
            if let Some(color) = c.color.as_mut() {
                (color.lut, color.lut_intensity) = (None, None);
                if let Some(g) = color.grade.as_mut() {
                    // (Bypassed, the grade still says what the ranges are compared with.)
                    g.bypass = None;
                }
                if let Some(l) = color.secondaries.as_mut() {
                    let at = l.iter().position(|s| s.id == id).unwrap_or(0);
                    l.truncate(at);
                }
            }
            if let Some(k) = c.keyframes.as_mut() {
                k.retain(|n, _| n != "opacity" && !n.starts_with("crop.") && !n.starts_with("mask."));
            }
            secondary::prune(&mut c);
        }
        // Not an edit: a no-op change or a locked track must not stop the sample.
        let made = ValidProject::try_from(next).ok()?;
        self.secondaries.sample = Some((shown.clone(), clip.clone(), id, made.clone()));
        Some(made)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn matte(q: &Qualifier, rgb: [f64; 3]) -> f32 {
        splice_engine::secondary::qualifier(q).map_or(1.0, |d| d.matte(rgb.map(|v| v as f32)))
    }

    const SKIN: [f64; 3] = [0.76, 0.59, 0.51];
    const RED: [f64; 3] = [0.7, 0.12, 0.13];
    const BLUE: [f64; 3] = [0.2, 0.3, 0.7];
    const GREY: [f64; 3] = [0.5, 0.5, 0.501];

    #[test]
    fn a_picked_colour_is_selected_and_others_are_not() {
        for rgb in [SKIN, RED, BLUE, GREY] {
            let q = picked(None, Pick::Set, rgb).unwrap();
            assert_eq!(matte(&q, rgb), 1.0, "{rgb:?}: {q:?}");
            for other in [SKIN, RED, BLUE, GREY].into_iter().filter(|o| *o != rgb) {
                assert_eq!(matte(&q, other), 0.0, "{rgb:?} leaves {other:?}: {q:?}");
            }
        }
        // Red's hue range goes round through 0°, and grey has none.
        let q = picked(None, Pick::Set, RED).unwrap();
        assert!(q.hue.as_ref().is_some_and(|r| r.low > r.high), "{q:?}");
        assert!(picked(None, Pick::Set, GREY).unwrap().hue.is_none());
        // The clean-up is the user's: a new colour leaves it.
        let old = Qualifier { black: Some(10.0), ..Default::default() };
        assert_eq!(picked(Some(&old), Pick::Set, RED).unwrap().black, Some(10.0));
    }

    /// Of the darkest colours a saturation comes out over 100 %: every range stays one the project
    /// takes, and holds the colour.
    #[test]
    fn nearly_black_gives_ranges_that_are_taken() {
        let blue = picked(None, Pick::Set, BLUE).unwrap();
        for i in 0..24 * 24 * 24 {
            let rgb = [i / 576, i / 24 % 24, i % 24].map(|c| f64::from(c) / 255.0);
            for (q, pick) in [(None, Pick::Set), (Some(&blue), Pick::Add)] {
                let Ok(q) = picked(q, pick, rgb) else { continue };
                for r in [&q.saturation, &q.luma].into_iter().flatten() {
                    assert!(0.0 <= r.low && r.low <= r.high && r.high <= 100.0, "{rgb:?}: {r:?}");
                }
                assert!(matte(&q, rgb) > 0.99, "{rgb:?}: {q:?}");
            }
        }
    }

    #[test]
    fn colours_are_added_and_taken_out() {
        let q = picked(None, Pick::Set, SKIN).unwrap();
        // Added: both are whole.
        let both = picked(Some(&q), Pick::Add, RED).unwrap();
        assert_eq!((matte(&both, SKIN), matte(&both, RED)), (1.0, 1.0), "{both:?}");
        assert_eq!(matte(&both, BLUE), 0.0);
        assert_eq!(picked(Some(&both), Pick::Add, RED), Err("That colour is selected already.".into()));
        assert!(picked(Some(&q), Pick::Add, GREY).unwrap_err().contains("switch Hue off"));
        // Taken out again: gone, and the other still whole.
        let one = picked(Some(&both), Pick::Remove, RED).unwrap();
        assert_eq!((matte(&one, SKIN), matte(&one, RED)), (1.0, 0.0), "{one:?}");
        assert_eq!(picked(Some(&one), Pick::Remove, BLUE), Err("That colour is not selected.".into()));
        assert!(picked(None, Pick::Add, RED).unwrap_err().contains("pick one first"));
        assert!(picked(None, Pick::Remove, RED).unwrap_err().contains("pick one first"));
    }

    #[test]
    fn a_face_is_taken_out_by_its_hue() {
        let ball = [0.82, 0.2, 0.17];
        let faces = [[0.88, 0.71, 0.59], [0.8, 0.6, 0.48], [0.73, 0.5, 0.39]];
        let q = picked(Some(&picked(None, Pick::Set, ball).unwrap()), Pick::Add, faces[0]).unwrap();
        // One click in its brightest part takes all of it, and leaves the ball.
        let one = picked(Some(&q), Pick::Remove, faces[0]).unwrap();
        assert_eq!((&one.saturation, &one.luma), (&q.saturation, &q.luma), "{one:?}");
        assert_eq!(matte(&one, ball), 1.0);
        for f in faces {
            assert!(matte(&one, f) < 0.2, "{f:?}: {} of {one:?}", matte(&one, f));
        }
    }

    #[test]
    fn any_two_colours_add_and_part() {
        // A walk over the colours: whatever was picked, what is added is selected and what is
        // taken out is not (or it is refused with a reason).
        let steps = [0.05, 0.3, 0.55, 0.8, 0.97];
        let all: Vec<[f64; 3]> = (0..125).map(|i| [steps[i / 25], steps[i / 5 % 5], steps[i % 5]]).collect();
        let (mut added, mut parted, mut refused) = (0, 0, 0);
        for a in &all {
            let q = picked(None, Pick::Set, *a).unwrap();
            for b in &all {
                if let Ok(both) = picked(Some(&q), Pick::Add, *b) {
                    assert!(matte(&both, *b) > 0.999 && matte(&both, *a) > 0.999, "{a:?} + {b:?}: {both:?}");
                    added += 1;
                    match picked(Some(&both), Pick::Remove, *b) {
                        Ok(one) => {
                            assert!(matte(&one, *b) < 1e-3, "{a:?} - {b:?}: {one:?}");
                            parted += 1;
                        }
                        Err(_) => refused += 1,
                    }
                }
            }
        }
        println!("{added} added, {parted} taken out, {refused} refused");
        assert!(added > 10_000 && parted > refused * 10, "{added} {parted} {refused}");
    }
}
