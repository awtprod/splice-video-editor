//! Dragging several clips to the left past the start of the sequence: the earliest stops at the
//! start and the others stop with it, spacing kept, in the drawn preview and in the edit.

mod common;

use common::gui::harness;
use egui::{Event, Modifiers, PointerButton, Pos2};
use splice_app::commands::SelectMode;
use splice_model::{ClipId, Time};

fn clip(id: &str, kind: &str, track: i64, start: f64) -> serde_json::Value {
    serde_json::json!({"id": id, "mediaId": "m", "type": kind, "track": track, "start": start,
        "duration": 4.0, "in": 0.0, "linkGroup": format!("g-{}", &id[1..])})
}

#[test]
fn a_group_dragged_past_the_start_stops_together() {
    let dir = common::scratch("group-move");
    let mut app = common::app(&dir);
    let v = serde_json::json!({"name": "Group", "width": 1920, "height": 1080, "fps": 24,
        "trackCounts": {"video": 2, "audio": 2},
        "media": [{"id": "m", "name": "Generated", "src": "/offline/g.mov", "path": "/offline/g.mov",
                   "type": "video", "duration": 4000, "audioChannels": 2}],
        "clips": [clip("vA", "video", 1, 6.0), clip("aA", "audio", -1, 6.0),
                  clip("vB", "video", 2, 8.0), clip("aB", "audio", -2, 8.0)]});
    let p = splice_model::migrate::import_reference(&v, Default::default()).and_then(|i| i.valid()).unwrap();
    app.replace_document(splice_app::document::Document::from_valid(p));
    app.prefs.snapping = false;
    let mut h = harness(app, None, [1400.0, 900.0]);
    for _ in 0..3 {
        h.step();
    }
    h.state_mut().timeline.pps = 30.0;
    h.state_mut().timeline.left = 0.0;
    let (a, b): (ClipId, ClipId) = ("vA".into(), "vB".into());
    h.state_mut().run(splice_app::Command::Select(vec![a.clone(), b.clone()], SelectMode::Replace)).unwrap();
    h.step();
    let p = h.state().doc.project().clone();
    let from = h.state().timeline.clip_center(&p, &b).unwrap();
    // Seven seconds earlier: past the start for the clip at 6 s.
    let to = from - egui::vec2(30.0 * 7.0, 0.0);
    let mods = Modifiers::NONE;
    h.event_modifiers(Event::PointerMoved(from), mods);
    h.step();
    h.event_modifiers(
        Event::PointerButton { pos: from, button: PointerButton::Primary, pressed: true, modifiers: mods },
        mods,
    );
    h.step();
    for i in 1..=8 {
        let at: Pos2 = from + (to - from) * (i as f32 / 8.0);
        h.event_modifiers(Event::PointerMoved(at), mods);
        h.step();
    }
    let Some(splice_app::timeline::Drag::Move { delta, .. }) = h.state().timeline.drag.clone() else {
        panic!("a move is going on");
    };
    assert_eq!(delta, -Time::from_secs(6), "the drawn preview stops with the earliest clip");
    h.event_modifiers(
        Event::PointerButton { pos: to, button: PointerButton::Primary, pressed: false, modifiers: mods },
        mods,
    );
    h.step();
    h.step();
    let now = h.state().doc.project().clone();
    let start = |id: &str| now.clip(&ClipId::from(id)).unwrap().start;
    assert_eq!(start("vA"), Time::ZERO, "the earliest clip stopped at the start");
    assert_eq!(start("aA"), Time::ZERO, "its linked sound with it");
    assert_eq!(start("vB"), Time::from_secs(2), "{:?}", h.state().status.as_ref().map(|s| s.text.clone()));
    assert_eq!(start("aB"), Time::from_secs(2), "the spacing of 2 s is kept");
}
