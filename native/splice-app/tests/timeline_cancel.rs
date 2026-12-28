//! Escape (or the window losing the keyboard) during a drag on the timeline gives the drag up:
//! nothing is committed when the button is let go, the selection stays, and no undo step is made.

mod common;

use common::gui::harness;
use egui::{Event, Key, Modifiers, PointerButton, Pos2};
use egui_kittest::Harness;
use splice_app::app::SpliceApp;
use splice_model::Time;
use splice_model::schema::ClipKind;

type App = Harness<'static, SpliceApp>;

fn app(name: &str) -> (App, splice_model::Project) {
    let dir = common::scratch(name);
    let mut app = common::app(&dir);
    app.replace_document(splice_app::document::Document::from_valid(splice_app::document::bench_project(60, None)));
    app.prefs.snapping = false;
    let mut h = harness(app, None, [1400.0, 900.0]);
    for _ in 0..3 {
        h.step();
    }
    {
        let a = h.state_mut();
        a.timeline.pps = 30.0;
        a.timeline.left = 0.0;
        let p = a.doc.project().clone();
        a.timeline.scroll_to_track(&p, splice_model::schema::TrackRef::video(1).unwrap());
    }
    h.step();
    let p = h.state().doc.project().to_project();
    (h, p)
}

fn first(p: &splice_model::Project) -> splice_model::schema::Clip {
    p.clips
        .iter()
        .filter(|c| c.kind == ClipKind::Video && c.track.index() == 1)
        .min_by_key(|c| c.start)
        .unwrap()
        .as_ref()
        .clone()
}

/// How a drag is given up.
#[derive(Clone, Copy, Debug)]
enum Way {
    Escape,
    Blur,
    /// Not at all.
    Never,
}

/// A drag from `from` to `to` that is given up half way, and let go at `to`.
fn drag_and_give_up(h: &mut App, from: Pos2, to: Pos2, mods: Modifiers, way: Way) {
    h.event_modifiers(Event::PointerMoved(from), mods);
    h.step();
    h.event_modifiers(
        Event::PointerButton { pos: from, button: PointerButton::Primary, pressed: true, modifiers: mods },
        mods,
    );
    h.step();
    for i in 1..=8 {
        let p = from + (to - from) * (i as f32 / 8.0);
        h.event_modifiers(Event::PointerMoved(p), mods);
        h.step();
        if i == 4 {
            match way {
                Way::Escape => {
                    h.input_mut().events.push(Event::Key {
                        key: Key::Escape,
                        physical_key: None,
                        pressed: true,
                        repeat: false,
                        modifiers: Modifiers::NONE,
                    });
                    h.step();
                    h.input_mut().events.push(Event::Key {
                        key: Key::Escape,
                        physical_key: None,
                        pressed: false,
                        repeat: false,
                        modifiers: Modifiers::NONE,
                    });
                    h.step();
                }
                Way::Never => {}
                Way::Blur => {
                    h.input_mut().events.push(Event::WindowFocused(false));
                    h.step();
                    h.input_mut().events.push(Event::WindowFocused(true));
                    h.step();
                }
            }
        }
    }
    h.event_modifiers(
        Event::PointerButton { pos: to, button: PointerButton::Primary, pressed: false, modifiers: mods },
        mods,
    );
    h.step();
    h.step();
}

struct Spot {
    h: App,
    p: splice_model::Project,
    c: splice_model::schema::Clip,
    y: f32,
    pps: f32,
    depth: usize,
}

fn spot(name: &str) -> Spot {
    let (h, p) = app(name);
    let c = first(&p);
    let y = h.state().timeline.clip_center(&h.state().doc.project().clone(), &c.id).unwrap().y;
    let pps = h.state().timeline.pps as f32;
    let depth = h.state().doc.editor.undo_depth();
    Spot { h, p, c, y, pps, depth }
}

impl Spot {
    fn x_of(&self, t: Time) -> f32 {
        self.h.state().timeline.rect.min.x + self.h.state().timeline.x_of(t)
    }
    fn mid(&self) -> Pos2 {
        self.h.state().timeline.clip_center(&self.h.state().doc.project().clone(), &self.c.id).unwrap()
    }
    /// Nothing was committed, and the clip is still selected.
    fn unchanged(&self, what: &str) {
        let s = self.h.state();
        assert_eq!(s.doc.project().to_project(), self.p, "{what}: the project is as it was");
        assert!(s.selection.contains(&self.c.id), "{what}: the selection stays: {:?}", s.selection);
        assert_eq!(s.doc.editor.undo_depth(), self.depth, "{what}: no undo step");
    }
}

#[test]
fn escape_gives_up_a_trim_a_move_and_a_slip() {
    for way in [Way::Escape, Way::Blur] {
        let mut s = spot("cancel-edits");
        let end = Pos2::new(s.x_of(s.c.end()) - 2.0, s.y);
        let to = end - egui::vec2(s.pps, 0.0);
        drag_and_give_up(&mut s.h, end, to, Modifiers::NONE, way);
        s.unchanged(&format!("trim, {way:?}"));
        let mid = s.mid();
        drag_and_give_up(&mut s.h, mid, mid + egui::vec2(s.pps * 2.0, 0.0), Modifiers::NONE, way);
        s.unchanged(&format!("move, {way:?}"));
        drag_and_give_up(&mut s.h, mid, mid + egui::vec2(s.pps * 0.5, 0.0), Modifiers::ALT, way);
        s.unchanged(&format!("slip, {way:?}"));
        // And a drag after it is the ordinary one again.
        drag_and_give_up(&mut s.h, end, end, Modifiers::NONE, Way::Blur);
    }
}

#[test]
fn escape_gives_up_a_roll_and_a_marquee() {
    let mut s = spot("cancel-roll");
    let mut v1: Vec<_> =
        s.p.clips.iter().filter(|c| c.kind == ClipKind::Video && c.track.index() == 1).cloned().collect();
    v1.sort_by_key(|c| c.start);
    let (left, _) = v1
        .windows(2)
        .map(|w| (w[0].clone(), w[1].clone()))
        .find(|(a, b)| a.end() == b.start)
        .expect("two adjacent clips");
    let cut = Pos2::new(s.x_of(left.end()) - 2.0, s.y);
    let to = Pos2::new(s.x_of(left.end() - s.p.frame_rate.frames(6)), s.y);
    drag_and_give_up(&mut s.h, cut, to, Modifiers::SHIFT, Way::Escape);
    assert_eq!(s.h.state().doc.project().to_project(), s.p, "the roll was given up");
    // A marquee over the clips does not select them.
    s.h.state_mut().select(vec![s.c.id.clone()], splice_app::commands::SelectMode::Replace);
    let kept = s.h.state().selection.clone();
    let last_end = s.p.timeline_end();
    let from = Pos2::new(s.x_of(last_end) + 30.0, s.y + 8.0);
    let to = Pos2::new(s.x_of(s.c.start) + 4.0, s.y - 8.0);
    drag_and_give_up(&mut s.h, from, to, Modifiers::SHIFT, Way::Escape);
    assert_eq!(s.h.state().selection, kept, "the marquee selected nothing");
}

#[test]
fn escape_during_a_drag_does_not_deselect() {
    let mut s = spot("cancel-keeps-selection");
    let mid = s.mid();
    s.h.state_mut().select(vec![s.c.id.clone()], splice_app::commands::SelectMode::Replace);
    s.h.step();
    drag_and_give_up(&mut s.h, mid, mid + egui::vec2(s.pps * 2.0, 0.0), Modifiers::NONE, Way::Escape);
    assert!(s.h.state().selection.contains(&s.c.id), "Escape that gave up the drag did not deselect");
    // Escape with no drag still deselects.
    common::gui::press(&mut s.h, Modifiers::NONE, Key::Escape);
    assert!(s.h.state().selection.is_empty());
}

#[test]
fn escape_puts_a_track_height_back() {
    let mut s = spot("cancel-height");
    let tl = s.h.state().timeline.rect;
    let p = s.h.state().doc.project().clone();
    let lane = splice_model::schema::TrackRef::video(1).unwrap();
    let tops = s.h.state().timeline.row_tops(&splice_app::timeline::rows(&p));
    let rows = splice_app::timeline::rows(&p);
    let r = rows.iter().position(|l| *l == lane).unwrap();
    let before = s.h.state().timeline.height(lane);
    let edge = Pos2::new(tl.min.x + 20.0, tl.min.y + tops[r] + before);
    drag_and_give_up(&mut s.h, edge, edge + egui::vec2(0.0, 40.0), Modifiers::NONE, Way::Escape);
    assert_eq!(s.h.state().timeline.height(lane), before);
}

#[test]
fn a_scrub_just_ends() {
    let mut s = spot("cancel-scrub");
    let tl = s.h.state().timeline.rect;
    let from = Pos2::new(s.x_of(Time::from_secs(2)), tl.min.y + 8.0);
    drag_and_give_up(&mut s.h, from, from + egui::vec2(s.pps * 3.0, 0.0), Modifiers::NONE, Way::Escape);
    assert!(s.h.state().timeline.drag.is_none());
}

/// Without a window manager nothing ever tells the window that it has the keyboard: a drag is
/// carried out there as anywhere.
#[test]
fn a_window_never_told_that_it_has_the_keyboard_still_drags() {
    let mut s = spot("cancel-no-manager");
    s.h.input_mut().focused = false;
    let end = Pos2::new(s.x_of(s.c.end()) - 2.0, s.y);
    drag_and_give_up(&mut s.h, end, end - egui::vec2(s.pps, 0.0), Modifiers::NONE, Way::Never);
    assert!(!s.h.input_mut().focused);
    assert_eq!(s.h.state().doc.editor.undo_depth(), s.depth + 1, "the trim was made");
}
