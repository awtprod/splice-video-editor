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

/// A project that only some may read is not opened to others by a save, nor by the temporary file
/// it is written to; a new one is a file like any other.
#[cfg(unix)]
#[test]
fn a_private_project_stays_private_when_it_is_saved() {
    use std::os::unix::fs::PermissionsExt;
    // (The writer's thread has a umask of its own.)
    let dir = common::scratch("sv-private");
    let (path, plain) = (dir.join("p.splice"), dir.join("plain"));
    let mode = |p: &Path| p.metadata().unwrap().permissions().mode() & 0o777;
    let mut app = common::app(&dir);
    app.run(Command::SaveAs(path.clone())).unwrap();
    common::settle(&mut app);
    std::fs::write(&plain, "").unwrap();
    assert_eq!(mode(&path), mode(&plain));
    for shared in [false, true] {
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        #[cfg(target_os = "linux")]
        if shared && !splice_testmedia::share(&path) {
            println!("no access lists on this file system: not tested");
            break;
        }
        let before = (mode(&path), access_list(&path), video_tracks(&reopen(&path)));
        let target = path.clone();
        let (gate, hook) = common::Gate::new(WriteStage::Write, move |p| p == target);
        app.set_write_hook(hook);
        app.run(Command::AddTrack(TrackKind::Video)).unwrap();
        app.run(Command::Save).unwrap();
        gate.wait_held();
        let written = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().path());
        let written: Vec<_> = written.filter(|p| p.extension().is_some_and(|e| e == "tmp")).collect();
        assert_eq!(written.iter().map(|p| mode(p)).collect::<Vec<_>>(), [0o600]);
        gate.release();
        common::settle(&mut app);
        assert_eq!((mode(&path), access_list(&path), video_tracks(&reopen(&path)) - 1), before);
    }
}

/// Who else may use a file, by its access list (Linux).
#[cfg(unix)]
fn access_list(_path: &Path) -> Option<Vec<u8>> {
    #[cfg(target_os = "linux")]
    return splice_testmedia::access_list(_path);
    #[cfg(not(target_os = "linux"))]
    None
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

/// Undo and redo past a Save As into another folder, nested sequences, clips copied before it and
/// the recovery file after it: every one names the files it named before.
#[test]
fn undo_past_a_save_as_elsewhere_finds_every_file() {
    let dir = common::scratch("sv-relative-undo");
    let m = common::media(&dir);
    let (a, b) = (dir.join("A"), dir.join("B"));
    std::fs::create_dir_all(&a).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    // Same names, different footage.
    for name in ["shot.mov", "inside.mov"] {
        std::fs::copy(&m.prores, a.join(name)).unwrap();
        std::fs::copy(&m.h264, b.join(name)).unwrap();
    }
    let item = |id: &str, src: &str| serde_json::json!({"id": id, "name": id, "src": src, "path": src, "type": "video", "duration": 2});
    let clip = |id: &str, media: &str, start: u32| serde_json::json!({"id": id, "mediaId": media, "type": "video", "track": 1, "start": start, "duration": 2, "in": 0});
    let v = serde_json::json!({"name": "First", "width": 1920, "height": 1080, "fps": 25, "media": [item("shot", "shot.mov"),
        {"id": "nest", "name": "nest", "type": "video", "src": "", "nestedSequence": "n1", "audioChannels": 0, "duration": 2, "nestedProject":
            {"name": "nest", "width": 1920, "height": 1080, "fps": 25, "duration": 2, "media": [item("inside", "inside.mov")], "clips": [clip("c", "inside", 0)]}}],
        "clips": [clip("x", "shot", 0), clip("y", "nest", 2)]});
    let first = a.join("first.splice.json");
    std::fs::write(&first, serde_json::to_string(&v).unwrap()).unwrap();
    let real = |p: &Path| std::fs::canonicalize(p).unwrap();
    let right = |app: &splice_app::app::SpliceApp, when: &str| {
        let p = app.doc.root_project().unwrap();
        let nest = p.media_by_id("nest").unwrap().nested_project.as_deref().unwrap().clone();
        for (m, file) in p
            .media
            .iter()
            .filter(|m| m.id.as_str() != "nest")
            .map(|m| (m, "shot.mov"))
            .chain(nest.media.iter().map(|m| (m, "inside.mov")))
        {
            assert!(!Path::new(&m.src).is_absolute() || m.id.as_str() != "shot", "{when}: {}", m.src);
            let found = app.resolve_media(m).unwrap_or_else(|| panic!("{when}: {} is offline", m.src)).path;
            assert_eq!(real(&found), real(&a.join(file)), "{when}: {}", m.src);
        }
    };
    let mut app = common::app(&dir);
    app.run(Command::Open(first)).unwrap();
    app.run(Command::AddTrack(TrackKind::Video)).unwrap();
    app.run(Command::AddTrack(TrackKind::Video)).unwrap();
    assert!(app.doc.editor.undo());
    app.run(splice_app::clipboard::ClipEdit::Copy(vec!["x".into()]).into()).unwrap();
    right(&app, "opened");

    // Saved in B, and stepped into the nest before the file is written.
    let copy = b.join("copy.splice");
    app.run(Command::SaveAs(copy.clone())).unwrap();
    app.run(Command::EnterNest("nest".into())).unwrap();
    common::settle(&mut app);
    assert_eq!(app.doc.path.as_deref(), Some(copy.as_path()));
    right(&app, "saved");
    assert!(!app.doc.dirty(), "what is open is what was saved");
    app.run(Command::ExitNest(0)).unwrap();
    assert!(!app.doc.dirty(), "looked at and left: no change");
    assert!(app.doc.editor.undo());
    right(&app, "undone");
    assert!(app.doc.editor.redo());
    assert!(!app.doc.dirty());
    assert!(app.doc.editor.redo());
    right(&app, "redone");
    app.run(Command::Seek(app.doc.project().timeline_end())).unwrap();
    app.run(splice_app::clipboard::ClipEdit::Paste(splice_model::edit::clipboard::PasteMode::Overwrite).into())
        .unwrap();
    assert_eq!(app.doc.project().media.len(), 2, "the same item");
    right(&app, "pasted");

    // Saved in A again, and undone to before both.
    app.run(Command::SaveAs(a.join("back.splice"))).unwrap();
    common::settle(&mut app);
    while app.doc.editor.undo_depth() > 0 {
        assert!(app.doc.editor.undo());
        right(&app, "undone to the beginning");
    }
    // What a crash leaves now, recovered.
    let file = app.doc.autosave_now().expect("changed");
    let found = splice_app::document::find_recoveries(file.parent().unwrap());
    let mut again = common::app(&dir);
    again.recoveries = found;
    again.run(Command::Recover(0)).unwrap();
    right(&again, "recovered");
    // And the file in B opened from there.
    let mut other = common::app(&dir);
    other.run(Command::Open(copy)).unwrap();
    right(&other, "the copy");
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

// ---------------------------------------------------------------- round 3

#[test]
fn a_reopened_project_keeps_its_recovery_across_a_crash() {
    let dir = common::scratch("sv-reopen");
    let autosaves = dir.join("config").join("autosave");
    let path = dir.join("p.splice");
    {
        let mut app = common::app(&dir);
        app.doc.save(Some(&path)).unwrap();
        for _ in 0..3 {
            app.run(Command::AddTrack(TrackKind::Video)).unwrap();
            app.start_autosave();
            common::settle(&mut app);
            app.run(Command::Save).unwrap();
            common::settle(&mut app);
        }
        // The same file opened again in this run (File > Open, Recent): a new document.
        app.run(Command::Open(path.clone())).unwrap();
        app.run(Command::AddTrack(TrackKind::Video)).unwrap();
        app.start_autosave();
        common::settle(&mut app);
        std::mem::forget(app); // the process dies
    }
    let offered = splice_app::document::find_recoveries(&autosaves);
    assert_eq!(offered.len(), 1, "the unsaved edit of the reopened project is offered");
    let d = splice_app::document::Document::recover(&offered[0]).unwrap();
    assert_eq!(video_tracks(d.project()), 8);
}

#[test]
fn startup_only_cleans_a_recovery_identical_to_the_saved_file() {
    let dir = common::scratch("sv-identical");
    let autosaves = dir.join("config").join("autosave");
    let path = dir.join("p.splice");
    {
        let mut app = common::app(&dir);
        app.doc.save(Some(&path)).unwrap();
        app.run(Command::AddTrack(TrackKind::Video)).unwrap();
        app.start_autosave();
        common::settle(&mut app);
        std::mem::forget(app);
    }
    // The project file is then saved elsewhere with exactly the recovered content.
    let found = splice_app::document::find_recoveries(&autosaves);
    assert_eq!(found.len(), 1);
    std::fs::copy(&found[0].file, &path).unwrap();
    assert!(splice_app::document::find_recoveries(&autosaves).is_empty(), "identical content is not offered");
    assert!(!found[0].file.exists(), "and is cleaned");
}

#[cfg(unix)]
#[test]
fn a_failed_save_as_leaves_the_open_document_unchanged() {
    use std::os::unix::fs::PermissionsExt;
    let dir = common::scratch("sv-failed-saveas");
    let m = common::media(&dir);
    let a = dir.join("A");
    std::fs::create_dir_all(a.join("sub")).unwrap();
    std::fs::copy(&m.prores, a.join("shot.mov")).unwrap();
    let first = a.join("first.splice.json");
    let v = serde_json::json!({"name": "First", "width": 1920, "height": 1080, "fps": 25,
        "media": [{"id": "s", "name": "Shot", "src": "shot.mov", "type": "video", "duration": 2}], "clips": []});
    std::fs::write(&first, serde_json::to_string(&v).unwrap()).unwrap();
    let mut app = common::app(&dir);
    app.run(Command::Open(first)).unwrap();
    let native = a.join("first.splice");
    app.run(Command::SaveAs(native.clone())).unwrap();
    common::settle(&mut app);
    let before = app.doc.project().clone();
    let sub = a.join("sub");
    std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o555)).unwrap();
    let _ = app.run(Command::SaveAs(sub.join("copy.splice")));
    common::settle(&mut app);
    std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(app.doc.path.as_deref(), Some(native.as_path()), "still the same file");
    assert_eq!(app.doc.project(), &before, "the failed Save As changed nothing in the document");
    let live = app.resolve_media(app.doc.project().media_by_id("s").unwrap()).map(|f| f.path);
    assert_eq!(live, Some(a.join("shot.mov")));
    app.run(Command::AddTrack(TrackKind::Video)).unwrap();
    app.run(Command::Save).unwrap();
    common::settle(&mut app);
    let on_disk = reopen(&native);
    assert_eq!(on_disk.media[0].src, "shot.mov", "Ctrl+S writes the original paths");
}

#[test]
fn two_documents_saving_one_file_publish_in_order() {
    let dir = common::scratch("sv-two-docs");
    let path = dir.join("p.splice");
    let mut first = common::app(&dir);
    first.doc.save(Some(&path)).unwrap();
    let mut second = common::app(&dir);
    second.run(Command::Open(path.clone())).unwrap();
    // The first document's save is slow; the second saves a newer state meanwhile.
    let target = path.clone();
    let (gate, hook) = common::Gate::new(WriteStage::Write, move |p| p == target);
    first.set_write_hook(hook);
    first.run(Command::AddTrack(TrackKind::Video)).unwrap();
    first.run(Command::Save).unwrap();
    gate.wait_held();
    for _ in 0..3 {
        second.run(Command::AddTrack(TrackKind::Video)).unwrap();
    }
    second.run(Command::Save).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    gate.release();
    common::settle(&mut first);
    common::settle(&mut second);
    assert_eq!(video_tracks(&reopen(&path)), 7, "the later save, from the other document, is what is on disk");
}

fn job(path: &Path, generation: u64, extra_tracks: u32) -> splice_app::writer::WriteJob {
    let mut p = splice_model::Project::new("Order", 1920, 1080, splice_model::FrameRate::whole(25).unwrap());
    p.track_counts.as_mut().unwrap().video += extra_tracks;
    let project = splice_model::ValidProject::check(p).unwrap();
    let record = path.with_extension("saved.json");
    splice_app::writer::WriteJob {
        kind: splice_app::writer::JobKind::Save { then: None, recovery: Vec::new(), adopted: Vec::new(), record },
        path: path.to_path_buf(),
        generation,
        project,
    }
}

fn wait_all(w: &mut splice_app::writer::Writer) {
    while w.pending > 0 {
        assert!(w.wait(Duration::from_secs(30)).is_some(), "the writer stopped answering");
    }
}

#[test]
fn the_writer_publishes_in_order_and_never_older_over_newer() {
    let dir = common::scratch("sv-writer-order");
    let path = dir.join("o.splice");
    // A slow first write, a newer one queued behind it: the newer one is on disk at the end.
    let target = path.clone();
    let (gate, hook) = common::Gate::new(WriteStage::Write, move |p| p == target);
    let mut w = splice_app::writer::Writer::new(Some(hook));
    w.send(job(&path, 1, 1));
    gate.wait_held();
    w.send(job(&path, 2, 2));
    std::thread::sleep(Duration::from_millis(200));
    gate.release();
    wait_all(&mut w);
    assert_eq!(video_tracks(&reopen(&path)), 6, "the newer write published last");
    // A job older than what is already on disk is dropped, not published.
    w.send(job(&path, 5, 5));
    wait_all(&mut w);
    w.send(job(&path, 4, 4));
    wait_all(&mut w);
    assert_eq!(video_tracks(&reopen(&path)), 9, "generation 5 stays; generation 4 is older");
}
