//! Saving under contention (second review round). Writes are held at a chosen point with the
//! test write hook (a controlled filesystem delay), so the orderings that broke the first
//! background save path are reproduced exactly: overlapping saves, an autosave racing a save,
//! recovery of a migrated project, and Save As into another folder with relative media paths.
//! Save and Quit with an edit made during the save is in `tests/ui.rs`.

mod common;

use std::path::Path;
use std::time::Duration;

use splice_app::commands::Command;
use splice_app::prefs::WriteStage;
use splice_model::edit::project_ops::track_count;
use splice_model::schema::TrackKind;

fn video_tracks(p: &splice_model::Project) -> u32 {
    track_count(p, TrackKind::Video)
}

fn reopen(path: &Path) -> splice_model::Project {
    let text = std::fs::read_to_string(path).unwrap();
    splice_model::migrate::open_native(&text)
        .unwrap_or_else(|e| panic!("{} does not open: {}", path.display(), e.message))
}

#[test]
fn overlapping_saves_leave_the_newest_complete_project() {
    let dir = common::scratch("sv-overlap");
    let path = dir.join("p.splice");
    let mut app = common::app(&dir);
    app.doc.save(Some(&path)).unwrap();
    let target = path.clone();
    let (gate, hook) = common::Gate::new(WriteStage::Write, move |p| p == target);
    app.set_write_hook(hook);
    app.run(Command::AddTrack(TrackKind::Video)).unwrap();
    app.run(Command::Save).unwrap();
    gate.wait_held();
    // A second edit and save while the first is still writing.
    app.run(Command::AddTrack(TrackKind::Video)).unwrap();
    app.run(Command::Save).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    gate.release();
    common::settle(&mut app);
    let on_disk = reopen(&path);
    assert_eq!(video_tracks(&on_disk), 6, "the newest save is on disk, whole");
    assert!(!app.doc.dirty());
}

#[test]
fn a_stale_autosave_is_not_offered_after_a_newer_save() {
    let dir = common::scratch("sv-stale-autosave");
    let autosaves = dir.join("config").join("autosave");
    let path = dir.join("p.splice");
    {
        let mut app = common::app(&dir);
        app.doc.save(Some(&path)).unwrap();
        app.run(Command::AddTrack(TrackKind::Video)).unwrap();
        let dir2 = autosaves.clone();
        let (gate, hook) = common::Gate::new(WriteStage::Rename, move |p| p.starts_with(&dir2));
        app.set_write_hook(hook);
        app.start_autosave();
        gate.wait_held();
        // A newer state, saved by hand while the older autosave is still unpublished.
        app.run(Command::AddTrack(TrackKind::Video)).unwrap();
        app.run(Command::Save).unwrap();
        std::thread::sleep(Duration::from_millis(300));
        gate.release();
        common::settle(&mut app);
        assert_eq!(video_tracks(&reopen(&path)), 6);
        assert!(!app.doc.dirty());
        // The process dies here.
        std::mem::forget(app);
    }
    let offered = splice_app::document::find_recoveries(&autosaves);
    assert!(offered.is_empty(), "an autosave older than the saved project is not offered: {offered:?}");
    assert_eq!(video_tracks(&reopen(&path)), 6);
}

#[test]
fn a_recovered_migrated_project_still_protects_its_original() {
    let dir = common::scratch("sv-recover-guard");
    let m = common::media(&dir);
    let orig = dir.join("old.splice.json");
    let v = serde_json::json!({"name": "Old", "width": 1920, "height": 1080, "fps": 25,
        "media": [{"id": "a", "name": "A", "src": m.prores, "type": "video", "duration": 2.002}], "clips": []});
    std::fs::write(&orig, serde_json::to_string(&v).unwrap()).unwrap();
    let bytes = std::fs::read(&orig).unwrap();
    let autosaves = dir.join("config").join("autosave");
    {
        let mut app = common::app(&dir);
        app.run(Command::Open(orig.clone())).unwrap();
        app.run(Command::AddTrack(TrackKind::Video)).unwrap();
        assert!(app.doc.autosave_now().is_some());
        common::settle(&mut app);
        std::mem::forget(app);
    }
    let found = splice_app::document::find_recoveries(&autosaves);
    assert_eq!(found.len(), 1);
    let mut app = common::app(&dir);
    app.recoveries = found;
    app.run(Command::Recover(0)).unwrap();
    let e = app.run(Command::SaveAs(orig.clone())).unwrap_err();
    assert!(e.contains("reference"), "{e}");
    common::settle(&mut app);
    assert_eq!(std::fs::read(&orig).unwrap(), bytes, "the original is untouched after recovery");
}

#[test]
fn save_as_elsewhere_keeps_relative_media_pointing_at_the_same_files() {
    let dir = common::scratch("sv-relative");
    let m = common::media(&dir);
    let (a, b) = (dir.join("A"), dir.join("B"));
    std::fs::create_dir_all(&a).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    // Same name, different footage.
    std::fs::copy(&m.prores, a.join("shot.mov")).unwrap();
    std::fs::copy(&m.h264, b.join("shot.mov")).unwrap();
    let first = a.join("first.splice.json");
    let v = serde_json::json!({"name": "First", "width": 1920, "height": 1080, "fps": 25,
        "media": [{"id": "s", "name": "Shot", "src": "shot.mov", "type": "video", "duration": 2}], "clips": []});
    std::fs::write(&first, serde_json::to_string(&v).unwrap()).unwrap();
    let mut app = common::app(&dir);
    app.run(Command::Open(first)).unwrap();
    let before = app.resolve_media(app.doc.project().media_by_id("s").unwrap()).unwrap().path;
    assert_eq!(before, a.join("shot.mov"));
    let copy = b.join("copy.splice");
    app.run(Command::SaveAs(copy.clone())).unwrap();
    common::settle(&mut app);
    // The saved copy, opened fresh from its new folder, plays the same file.
    let mut again = common::app(&dir);
    again.run(Command::Open(copy)).unwrap();
    let after = again.resolve_media(again.doc.project().media_by_id("s").unwrap()).expect("still found").path;
    assert_eq!(std::fs::canonicalize(after).unwrap(), std::fs::canonicalize(a.join("shot.mov")).unwrap());
    // And the open document, now based in B, still plays it too.
    let live = app.resolve_media(app.doc.project().media_by_id("s").unwrap()).unwrap().path;
    assert_eq!(std::fs::canonicalize(live).unwrap(), std::fs::canonicalize(a.join("shot.mov")).unwrap());
}

#[test]
fn an_autosave_of_the_state_being_saved_is_not_offered_afterwards() {
    let dir = common::scratch("sv-same-state");
    let autosaves = dir.join("config").join("autosave");
    let path = dir.join("p.splice");
    {
        let mut app = common::app(&dir);
        app.doc.save(Some(&path)).unwrap();
        app.run(Command::AddTrack(TrackKind::Video)).unwrap();
        let dir2 = autosaves.clone();
        let (gate, hook) = common::Gate::new(WriteStage::Rename, move |p| p.starts_with(&dir2));
        app.set_write_hook(hook);
        app.start_autosave();
        gate.wait_held();
        app.run(Command::AddTrack(TrackKind::Video)).unwrap();
        app.run(Command::Save).unwrap();
        // The autosave timer fires again while that save is still queued.
        app.start_autosave();
        gate.release();
        common::settle(&mut app);
        assert_eq!(video_tracks(&reopen(&path)), 6);
        std::mem::forget(app);
    }
    let offered = splice_app::document::find_recoveries(&autosaves);
    assert!(offered.is_empty(), "nothing newer than the saved project: {offered:?}");
}
