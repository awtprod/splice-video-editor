//! A key held down repeats only where that is natural (stepping, nudging, zoom, undo); a toggle,
//! an insert or a marker acts once for each press.

mod common;

use common::gui::harness;
use egui::{Event, Key, Modifiers};
use egui_kittest::Harness;
use splice_app::app::SpliceApp;
use splice_app::commands::Command;
use splice_app::keymap::Action;
use splice_model::{FrameRate, Time};

type App = Harness<'static, SpliceApp>;

fn app(name: &str) -> App {
    let dir = common::scratch(name);
    let mut app = common::app(&dir);
    let rate = FrameRate::whole(25).unwrap();
    app.run(Command::NewProject { name: "Held".into(), width: 640, height: 360, rate }).unwrap();
    app.run(Command::NewTitle { at: Time::ZERO }).unwrap();
    app.run(Command::Seek(Time::from_secs(1))).unwrap();
    let mut h = harness(app, None, [1400.0, 900.0]);
    h.step();
    h.step();
    h
}

/// `key` pressed once and held for `repeats` more redraws, each as the system sends it.
fn hold(h: &mut App, key: Key, repeats: usize) {
    for n in 0..=repeats {
        let events = &mut h.input_mut().events;
        events.push(Event::Key { key, physical_key: None, pressed: true, repeat: n > 0, modifiers: Modifiers::NONE });
        h.step();
    }
    h.input_mut().events.push(Event::Key {
        key,
        physical_key: None,
        pressed: false,
        repeat: false,
        modifiers: Modifiers::NONE,
    });
    h.step();
    h.step();
}

#[test]
fn a_held_toggle_flips_once() {
    let mut h = app("repeat-toggle");
    let before = h.state().prefs.ripple;
    hold(&mut h, Key::R, 3);
    assert_eq!(h.state().prefs.ripple, !before, "R held for four redraws is one press");
}

#[test]
fn a_held_shuttle_key_does_not_speed_up() {
    let mut h = app("repeat-shuttle");
    hold(&mut h, Key::L, 3);
    assert_eq!(h.state().transport.rate, 1.0, "held L plays forward at normal speed");
}

#[test]
fn a_held_step_key_goes_on_stepping() {
    let mut h = app("repeat-step");
    let frame = h.state().doc.project().frame_rate.frames(1);
    let at = h.state().doc.editor.time;
    hold(&mut h, Key::ArrowRight, 3);
    assert_eq!(h.state().doc.editor.time, at + frame.mul_int(4));
}

#[test]
fn only_stepping_nudging_zoom_and_undo_repeat() {
    let mut repeating: Vec<&str> = Action::ALL.iter().filter(|a| a.repeats()).map(|a| a.name()).collect();
    repeating.sort_unstable();
    let mut expected = vec![
        "step-back",
        "step-forward",
        "step-back-5",
        "step-forward-5",
        "previous-edit",
        "next-edit",
        "previous-marker",
        "next-marker",
        "nudge-back",
        "nudge-forward",
        "nudge-back-5",
        "nudge-forward-5",
        "slip-back",
        "slip-forward",
        "slide-back",
        "slide-forward",
        "zoom-in",
        "zoom-out",
        "undo",
        "redo",
    ];
    expected.sort_unstable();
    assert_eq!(repeating, expected);
    for a in [Action::PlayPause, Action::ShuttleForward, Action::ShuttleReverse, Action::ShuttleStop] {
        assert!(!a.repeats(), "{}", a.name());
    }
    for a in [Action::ToggleRipple, Action::AddMarker, Action::Insert, Action::Overwrite, Action::Delete] {
        assert!(!a.repeats(), "{}", a.name());
    }
    for a in [Action::AddEdit, Action::SaveProject, Action::SequenceSettings, Action::ToggleSnap, Action::Deselect] {
        assert!(!a.repeats(), "{}", a.name());
    }
}
