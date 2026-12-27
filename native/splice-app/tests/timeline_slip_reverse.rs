//! Slipping a reversed clip, by dragging or by the keys, moves its picture the way the pointer or
//! the key says, as it does for a forward clip.

mod common;

use common::gui::harness;
use egui::{Event, Modifiers, PointerButton};
use egui_kittest::Harness;
use splice_app::app::SpliceApp;
use splice_app::commands::SelectMode;
use splice_model::edit::ops::source_at;
use splice_model::schema::Clip;
use splice_model::{ClipId, Time};

type App = Harness<'static, SpliceApp>;

/// A forward clip on V1 and a reversed one on V2, both 6 s long from 100 s into their source.
fn app(name: &str) -> App {
    let dir = common::scratch(name);
    let mut app = common::app(&dir);
    let clip = |id: &str, track: i64, reverse: bool| {
        serde_json::json!({"id": id, "mediaId": "m", "type": "video", "track": track, "start": 2.0,
            "duration": 6.0, "in": 100.0, "reverse": reverse})
    };
    let v = serde_json::json!({"name": "Slip", "width": 1920, "height": 1080, "fps": 24,
        "trackCounts": {"video": 2, "audio": 1},
        "media": [{"id": "m", "name": "Generated", "src": "/offline/g.mov", "path": "/offline/g.mov",
                   "type": "video", "duration": 4000, "audioChannels": 2}],
        "clips": [clip("fwd", 1, false), clip("rev", 2, true)]});
    let p = splice_model::migrate::import_reference(&v, Default::default()).and_then(|i| i.valid()).unwrap();
    app.replace_document(splice_app::document::Document::from_valid(p));
    app.prefs.snapping = false;
    let mut h = harness(app, None, [1400.0, 900.0]);
    for _ in 0..3 {
        h.step();
    }
    h.state_mut().timeline.pps = 30.0;
    h.state_mut().timeline.left = 0.0;
    h.step();
    h
}

fn clip(h: &App, id: &str) -> Clip {
    h.state().doc.project().clip(&ClipId::from(id)).unwrap().as_ref().clone()
}

/// Whether the picture at local time `t` before the slip is at `t + moved` after it.
fn moved_right(before: &Clip, after: &Clip, moved: f64) -> bool {
    let t = Time::from_secs(2);
    let there = Time::from_secs_f64(2.0 + moved).unwrap();
    source_at(after, there) == source_at(before, t)
}

#[test]
fn dragging_a_reversed_clip_slips_it_the_way_of_the_pointer() {
    let mut h = app("slip-reverse-drag");
    for id in ["fwd", "rev"] {
        let before = clip(&h, id);
        h.state_mut().run(splice_app::Command::Select(vec![id.into()], SelectMode::Replace)).unwrap();
        h.step();
        let p = h.state().doc.project().clone();
        let from = h.state().timeline.clip_center(&p, id).unwrap();
        let to = from + egui::vec2(30.0, 0.0);
        let mods = Modifiers::ALT;
        h.event_modifiers(Event::PointerMoved(from), mods);
        h.step();
        h.event_modifiers(
            Event::PointerButton { pos: from, button: PointerButton::Primary, pressed: true, modifiers: mods },
            mods,
        );
        h.step();
        for i in 1..=6 {
            h.event_modifiers(Event::PointerMoved(from + (to - from) * (i as f32 / 6.0)), mods);
            h.step();
        }
        h.event_modifiers(
            Event::PointerButton { pos: to, button: PointerButton::Primary, pressed: false, modifiers: mods },
            mods,
        );
        h.step();
        h.step();
        let after = clip(&h, id);
        assert_ne!(after.source_in, before.source_in, "{id} slipped");
        assert!(moved_right(&before, &after, 1.0), "{id}: the picture follows the pointer one second to the right");
    }
}

#[test]
fn the_slip_keys_go_the_same_way_for_a_reversed_clip() {
    let mut h = app("slip-reverse-keys");
    let mut moved = Vec::new();
    for id in ["fwd", "rev"] {
        let before = clip(&h, id);
        h.state_mut().run(splice_app::Command::Select(vec![id.into()], SelectMode::Replace)).unwrap();
        h.step();
        h.state_mut().run(splice_app::Command::Action(splice_app::keymap::Action::SlipForward)).unwrap();
        let after = clip(&h, id);
        // One frame (1/24 s) of the picture, the same way on both: the picture's move is the
        // opposite of the source In's for a forward clip, and the same for a reversed one.
        let frame = 1.0 / 24.0;
        let right = moved_right(&before, &after, frame);
        let left = moved_right(&before, &after, -frame);
        moved.push((right, left));
    }
    assert!(moved[0].0 != moved[0].1, "a forward clip's picture moved by a frame: {moved:?}");
    assert_eq!(
        moved[0], moved[1],
        "Slip forward moves a forward and a reversed clip's picture the same way: {moved:?}"
    );
}
