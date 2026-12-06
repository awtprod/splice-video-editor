//! Save and Quit when the save cannot be written: the application still quits, with a non-zero
//! exit status, and the final state is kept in a recovery file. In its own test binary because
//! the exit status is process-wide. Unix only: it makes a folder read-only, which does not stop
//! file creation on Windows.
#![cfg(unix)]

mod common;

use std::time::{Duration, Instant};

use egui_kittest::Harness;
use egui_kittest::kittest::Queryable as _;
use splice_app::app::SpliceApp;

#[test]
fn a_failed_save_on_quit_exits_non_zero_and_keeps_the_recovery_file() {
    use std::os::unix::fs::PermissionsExt;
    let dir = common::scratch("quit-fail");
    let folder = dir.join("locked");
    std::fs::create_dir_all(&folder).unwrap();
    let path = folder.join("p.splice");
    let autosaves = dir.join("config").join("autosave");
    let mut app = common::app(&dir);
    app.prefs.autosave_seconds = 0;
    app.doc.save(Some(&path)).unwrap();
    app.run(splice_app::Command::AddTrack(splice_model::schema::TrackKind::Video)).unwrap();
    let want = app.doc.project().clone();
    // The project's folder becomes read-only: the save will fail.
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o555)).unwrap();
    let mut h = Harness::builder()
        .with_size([1400.0, 900.0])
        .with_accessibility_check(false)
        .build_ui_state(|ui, app: &mut SpliceApp| app.frame(ui), app);
    h.step();
    h.get_by_label("File").click();
    h.step();
    h.step();
    h.get_by_label("Quit").click();
    for _ in 0..4 {
        h.step();
    }
    h.get_by_label("Save").click();
    let deadline = Instant::now() + Duration::from_secs(30);
    while !h.state().close_now && !h.state().allow_close {
        assert!(Instant::now() < deadline, "the quit never finished");
        h.state_mut().wait_background(Duration::from_millis(50));
        h.step();
    }
    h.state_mut().on_exit();
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(splice_app::app::exit_code(), 1, "a failed save on the way out is reported");
    let found = splice_app::document::find_recoveries(&autosaves);
    assert_eq!(found.len(), 1, "the final state is kept for recovery");
    let recovered = splice_app::document::Document::recover(&found[0]).unwrap();
    assert_eq!(recovered.project(), &want);
}

#[test]
fn quit_stays_open_when_neither_the_save_nor_the_recovery_copy_can_be_written() {
    use std::os::unix::fs::PermissionsExt;
    let dir = common::scratch("quit-fail-both");
    let folder = dir.join("locked");
    std::fs::create_dir_all(&folder).unwrap();
    let path = folder.join("p.splice");
    let autosaves = dir.join("config").join("autosave");
    std::fs::create_dir_all(&autosaves).unwrap();
    let mut app = common::app(&dir);
    app.prefs.autosave_seconds = 0;
    app.doc.save(Some(&path)).unwrap();
    app.run(splice_app::Command::AddTrack(splice_model::schema::TrackKind::Video)).unwrap();
    for d in [&folder, &autosaves] {
        std::fs::set_permissions(d, std::fs::Permissions::from_mode(0o555)).unwrap();
    }
    let mut h = Harness::builder()
        .with_size([1400.0, 900.0])
        .with_accessibility_check(false)
        .build_ui_state(|ui, app: &mut SpliceApp| app.frame(ui), app);
    h.step();
    h.get_by_label("File").click();
    h.step();
    h.step();
    h.get_by_label("Quit").click();
    for _ in 0..4 {
        h.step();
    }
    h.get_by_label("Save").click();
    // Until the save has started (the click is taken in on the next frames)...
    let started = Instant::now() + Duration::from_secs(10);
    while Instant::now() < started
        && h.state().writer.pending == 0
        && h.state().status.as_ref().is_none_or(|s| !s.error)
    {
        h.step();
    }
    // ...and then until it has finished.
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline
        && (h.state().writer.pending > 0 || matches!(h.state().dialog, Some(splice_app::dialogs::Dialog::Saving(_))))
    {
        h.state_mut().wait_background(Duration::from_millis(50));
        h.step();
    }
    for _ in 0..4 {
        h.step();
    }
    for d in [&folder, &autosaves] {
        std::fs::set_permissions(d, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    assert!(!h.state().close_now && !h.state().allow_close, "the window stays open: nothing of the work is on disk");
    assert!(h.state().doc.dirty());
    assert!(h.state().status.as_ref().is_some_and(|s| s.error), "and says why");
}
