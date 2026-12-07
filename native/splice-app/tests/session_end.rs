//! The session ending (the Windows shutdown, an installer's Restart Manager) quits as the
//! editor's own quit does: at once with no unsaved work; with it, the session is refused and the
//! save prompt shows, quitting once saved or discarded and staying if cancelled.

mod common;

use egui_kittest::kittest::Queryable as _;
use splice_app::commands::Command;
use splice_app::session_end::SessionEnd;
use std::sync::atomic::Ordering;

fn steps(h: &mut egui_kittest::Harness<'_, splice_app::app::SpliceApp>, n: usize) {
    for _ in 0..n {
        h.step();
    }
}

#[test]
fn the_session_ending_quits_at_once_or_asks_to_save_unsaved_work() {
    let dir = common::scratch("session-end");
    let app = common::app(&dir);
    let mut h = common::gui::harness(app, None, [1400.0, 900.0]);
    steps(&mut h, 3);
    let end = SessionEnd::get();
    // No unsaved work: the session may end, and when it does the editor closes.
    assert!(!h.state().doc.dirty());
    assert!(end.may_end(), "nothing to save: the session may end");
    end.ending();
    steps(&mut h, 3);
    assert!(h.state().allow_close, "the editor quit");
    // Unsaved work: refused, the save prompt shows; cancelled, the editor stays (and still
    // refuses); then saved, it quits.
    let dir = common::scratch("session-end-dirty");
    let mut app = common::app(&dir);
    app.run(Command::AddTrack(splice_model::schema::TrackKind::Video)).unwrap();
    let mut h = common::gui::harness(app, None, [1400.0, 900.0]);
    steps(&mut h, 3);
    assert!(h.state().doc.dirty());
    assert!(end.dirty.load(Ordering::Acquire), "the window procedure knows of the unsaved work");
    assert!(!end.may_end(), "unsaved work: the session is refused");
    steps(&mut h, 4);
    assert!(h.query_by_label_contains("Cancel").is_some(), "the save prompt shows");
    h.get_by_label("Cancel").click();
    steps(&mut h, 3);
    assert!(!h.state().allow_close, "cancelled: the editor stays");
    assert!(!end.may_end(), "still refused");
    steps(&mut h, 4);
    h.state_mut().run(Command::SaveAs(dir.join("saved.splice"))).unwrap();
    common::settle(h.state_mut());
    steps(&mut h, 3);
    assert!(!h.state().doc.dirty());
    assert!(end.may_end(), "saved: the session may end");
}
