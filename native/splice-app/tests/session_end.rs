//! The session ending (the Windows shutdown, an installer's Restart Manager) as the editor's own
//! quit: at once with no unsaved work; with it, refused and the save prompt shown, quitting once
//! saved or discarded and staying if cancelled. A committed end never prompts: the unsaved work is
//! written to its recovery file first and the editor quits, any open prompt closed. The reason
//! not to end is withdrawn once the work is saved, or the prompt dismissed.

mod common;

use egui_kittest::kittest::Queryable as _;
use splice_app::app::SpliceApp;
use splice_app::commands::Command;
use splice_app::session_end::SessionEnd;
use std::sync::atomic::Ordering;

fn steps(h: &mut egui_kittest::Harness<'_, SpliceApp>, n: usize) {
    for _ in 0..n {
        h.step();
    }
}

/// An editor with unsaved work (a track added).
fn dirty(name: &str) -> (egui_kittest::Harness<'static, SpliceApp>, std::path::PathBuf) {
    let dir = common::scratch(name);
    let mut app = common::app(&dir);
    app.run(Command::AddTrack(splice_model::schema::TrackKind::Video)).unwrap();
    let mut h = common::gui::harness(app, None, [1400.0, 900.0]);
    steps(&mut h, 3);
    assert!(h.state().doc.dirty());
    (h, dir)
}

/// The recovery files in the editor's autosave folder.
fn recovery_files(h: &egui_kittest::Harness<'_, SpliceApp>) -> Vec<std::path::PathBuf> {
    let dir = h.state().doc.autosave_dir.clone();
    std::fs::read_dir(dir)
        .map(|d| d.flatten().map(|f| f.path()).filter(|p| p.extension().is_some_and(|e| e == "splice")).collect())
        .unwrap_or_default()
}

#[test]
fn the_session_ending_quits_as_the_editor_does_and_never_loses_unsaved_work() {
    let end = SessionEnd::get();

    // No unsaved work: the session may end, and when it does the editor closes.
    let dir = common::scratch("session-end-clean");
    let mut h = common::gui::harness(common::app(&dir), None, [1400.0, 900.0]);
    steps(&mut h, 3);
    assert!(end.may_end(), "nothing to save: the session may end");
    end.ending();
    steps(&mut h, 3);
    assert!(h.state().allow_close, "the editor quit");

    // Unsaved work: refused (a reason registered), the save prompt shows; cancelled, the editor
    // stays and the reason is withdrawn (the veto is over); asked again and saved, the reason
    // is withdrawn and the session may end.
    let (mut h, dir) = dirty("session-end-dirty");
    assert!(end.dirty.load(Ordering::Acquire), "the window procedure knows of the unsaved work");
    assert!(!end.may_end(), "unsaved work: the session is refused");
    assert!(end.blocked(), "a reason not to end is registered");
    steps(&mut h, 4);
    assert!(h.query_by_label("Don't save").is_some(), "the save prompt shows");
    h.get_by_label("Cancel").click();
    steps(&mut h, 3);
    assert!(!h.state().allow_close, "cancelled: the editor stays");
    assert!(!end.blocked(), "the veto is over: the reason is withdrawn");
    assert!(!end.may_end(), "still refused while the work is unsaved");
    steps(&mut h, 4);
    h.get_by_label("Cancel").click();
    steps(&mut h, 2);
    assert!(!end.may_end());
    assert!(end.blocked());
    h.state_mut().run(Command::SaveAs(dir.join("saved.splice"))).unwrap();
    common::settle(h.state_mut());
    steps(&mut h, 3);
    assert!(!h.state().doc.dirty());
    assert!(!end.blocked(), "saved: the reason is withdrawn without another question");
    assert!(end.may_end(), "saved: the session may end");
    drop(h);

    // A committed end with unsaved work: no prompt, the work in its recovery file before the
    // window procedure returns, and the editor quits (the recovery file kept).
    let (mut h, _) = dirty("session-end-committed");
    assert!(recovery_files(&h).is_empty());
    end.ending();
    assert_eq!(recovery_files(&h).len(), 1, "written before the end returns");
    steps(&mut h, 3);
    assert!(h.query_by_label("Don't save").is_none(), "no prompt");
    assert!(h.state().allow_close, "the editor quit");
    assert_eq!(recovery_files(&h).len(), 1, "the unsaved work stays recoverable after the quit");
    drop(h);

    // Asked while clean, then edited, then the committed end: still no prompt.
    let dir = common::scratch("session-end-clean-then-dirty");
    let mut h = common::gui::harness(common::app(&dir), None, [1400.0, 900.0]);
    steps(&mut h, 3);
    assert!(end.may_end());
    h.state_mut().run(Command::AddTrack(splice_model::schema::TrackKind::Video)).unwrap();
    steps(&mut h, 2);
    end.ending();
    steps(&mut h, 3);
    assert!(h.query_by_label("Don't save").is_none(), "no prompt for a committed end");
    assert!(h.state().allow_close);
    assert_eq!(recovery_files(&h).len(), 1);
    drop(h);

    // The committed end while the save prompt is open: it closes and the editor quits.
    let (mut h, _) = dirty("session-end-prompt-open");
    assert!(!end.may_end());
    steps(&mut h, 4);
    assert!(h.query_by_label("Don't save").is_some(), "the save prompt shows");
    end.ending();
    steps(&mut h, 3);
    assert!(h.query_by_label("Don't save").is_none(), "the prompt closed");
    assert!(h.state().allow_close, "the editor quit");
    assert_eq!(recovery_files(&h).len(), 1);
    drop(h);

    // The committed end while a failure is shown and another waits behind it (the error
    // dialogs): neither holds up the end, and nothing is shown after it.
    let (mut h, _) = dirty("session-end-error-open");
    h.state_mut().show_error("Could not import", "first");
    h.state_mut().show_error("Could not export", "second");
    steps(&mut h, 4);
    assert!(h.query_by_label("OK").is_some(), "the first failure shows");
    assert_eq!(h.state().errors.len(), 1, "the second waits");
    end.ending();
    steps(&mut h, 3);
    assert!(h.query_by_label("OK").is_none(), "no failure dialog after a committed end");
    assert!(h.state().errors.is_empty(), "nothing left to show");
    assert!(h.state().allow_close, "the editor quit");
    assert_eq!(recovery_files(&h).len(), 1, "the unsaved work in its recovery file");
}
