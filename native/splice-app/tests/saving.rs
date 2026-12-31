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

/// A project saved elsewhere, opened in ways its folder's name does not say: by a bare name, and
/// through a linked folder, whose `..` is not where the link is. Every file is the one it was, the
/// original of a proxy too, though each folder has others of the same names.
#[test]
fn save_as_elsewhere_from_a_bare_name_and_a_linked_folder_finds_every_file() {
    let dir = common::scratch("sv-named");
    let m = common::media(&dir);
    let (a, b) = (dir.join("x").join("A"), dir.join("y").join("B"));
    // (Where `..` leads if the link is not followed.)
    let q = dir.join("q");
    for d in [&a, &b, &q] {
        std::fs::create_dir_all(d).unwrap();
        for name in ["shot.mov", "proxy.mov", "orig.mov"] {
            std::fs::copy(if d == &a { &m.prores } else { &m.h264 }, d.join(name)).unwrap();
        }
    }
    for (d, from) in [("x", &m.prores), ("y", &m.h264), ("q", &m.h264)] {
        std::fs::copy(from, dir.join(d).join("deep.mov")).unwrap();
    }
    let item =
        |id: &str, src: &str| serde_json::json!({"id": id, "name": id, "src": src, "type": "video", "duration": 2});
    let clip = |id: &str, media: &str, start: u32| serde_json::json!({"id": id, "mediaId": media, "type": "video", "track": 1, "start": start, "duration": 2, "in": 0});
    let mut proxied = item("proxied", "proxy.mov");
    proxied["originalSrc"] = "orig.mov".into();
    let mut nest = item("nest", "");
    nest["nestedSequence"] = "n1".into();
    nest["nestedProject"] = serde_json::json!({"name": "nest", "width": 1920, "height": 1080, "fps": 25, "duration": 2,
        "media": [item("deep", "../deep.mov")], "clips": [clip("c", "deep", 0)]});
    let v = serde_json::json!({"name": "First", "width": 1920, "height": 1080, "fps": 25,
        "media": [item("shot", "shot.mov"), proxied, nest],
        "clips": [clip("k1", "shot", 0), clip("k2", "proxied", 2), clip("k3", "nest", 4)]});
    std::fs::write(a.join("first.splice.json"), serde_json::to_string(&v).unwrap()).unwrap();
    let real = |p: &Path| std::fs::canonicalize(p).unwrap();
    // Every state that undo brings back, and what is saved.
    let right = |app: &splice_app::app::SpliceApp, when: &str| {
        let p = app.doc.root_project().unwrap();
        let nests = p.media.iter().filter_map(|m| m.nested_project.as_deref()).flat_map(|n| &n.media);
        let mut seen = 0;
        for m in p.media.iter().filter(|m| m.nested_project.is_none()).chain(nests) {
            let want = match m.id.as_str() {
                "proxied" => a.join("orig.mov"),
                "deep" => dir.join("x").join("deep.mov"),
                _ => a.join("shot.mov"),
            };
            let found = app.resolve_media(m).unwrap_or_else(|| panic!("{when}: {} is offline", m.name)).path;
            assert_eq!(real(&found), real(&want), "{when}: {} {:?}", m.src, m.original_src);
            seen += 1;
        }
        assert_eq!(seen, 3, "{when}");
    };
    let journey = |first: &Path, when: &str| {
        let mut app = common::app(&dir);
        app.run(Command::Open(first.to_path_buf())).unwrap();
        assert!(app.doc.path.as_deref().or(app.doc.source_path.as_deref()).unwrap().is_absolute(), "{when}");
        assert!(app.prefs.recent.iter().all(|r| r.is_absolute()), "{when}");
        common::wait_probes(&mut app);
        right(&app, when);
        app.run(Command::AddTrack(TrackKind::Video)).unwrap();
        // Copied, for another project.
        let copy = splice_app::clipboard::ClipEdit::Copy(vec!["k1".into(), "k2".into(), "k3".into()]);
        app.run(copy.into()).unwrap();
        app.run(Command::SaveAs(b.join("copy.splice"))).unwrap();
        common::settle(&mut app);
        assert!(!app.doc.dirty(), "{when}");
        right(&app, &format!("{when}, saved"));
        assert!(app.doc.editor.undo());
        right(&app, &format!("{when}, undone"));
        let mut again = common::app(&dir);
        again.run(Command::Open(b.join("copy.splice"))).unwrap();
        right(&again, &format!("{when}, the copy"));
        let mut other = common::app(&dir);
        let rate = splice_model::FrameRate::whole(25).unwrap();
        other.run(Command::NewProject { name: "Other".into(), width: 1920, height: 1080, rate }).unwrap();
        other.clips = std::mem::take(&mut app.clips);
        let paste = splice_app::clipboard::ClipEdit::Paste(splice_model::edit::clipboard::PasteMode::Overwrite);
        other.run(paste.into()).unwrap();
        right(&other, &format!("{when}, pasted into another"));
        // Into the project they are from, opened the same way: its own items.
        let mut same = common::app(&dir);
        for _ in 0..2 {
            // (Twice: the first document of each run counts as the same one.)
            same.run(Command::Open(first.to_path_buf())).unwrap();
        }
        same.clips = std::mem::take(&mut other.clips);
        let paste = splice_app::clipboard::ClipEdit::Paste(splice_model::edit::clipboard::PasteMode::Overwrite);
        same.run(Command::Seek(same.doc.project().timeline_end())).unwrap();
        same.run(paste.into()).unwrap();
        let shots = same.doc.project().media.iter().filter(|m| m.name == "shot").count();
        assert_eq!((shots, same.doc.project().clips.len()), (1, 6), "{when}");
    };
    // (A path from the folder the tests run in: they share it, and it stays what it is.)
    let here = std::env::current_dir().unwrap();
    let up: std::path::PathBuf = here.components().skip(1).map(|_| "..").collect();
    let given = up.join(a.strip_prefix("/").unwrap_or(&a)).join("first.splice.json");
    if cfg!(unix) {
        assert!(given.is_relative() && given.is_file());
        journey(&given, "by a relative name");
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&a, q.join("link")).unwrap();
        journey(&q.join("link").join("first.splice.json"), "through a linked folder");
    }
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
    assert_eq!(video_tracks(&reopen(&path)), 5, "the first document's: the second had not seen it");
    let asked = second.changed_file.take().expect("the second is told");
    second.replace_changed(asked).unwrap();
    common::settle(&mut second);
    assert_eq!(video_tracks(&reopen(&path)), 7, "the later save, from the other document, is what is on disk");
}

fn job(path: &Path, generation: u64, extra_tracks: u32) -> splice_app::writer::WriteJob {
    let mut p = splice_model::Project::new("Order", 1920, 1080, splice_model::FrameRate::whole(25).unwrap());
    p.track_counts.as_mut().unwrap().video += extra_tracks;
    let project = splice_model::ValidProject::check(p).unwrap();
    let record = path.with_extension("saved.json");
    splice_app::writer::WriteJob {
        kind: splice_app::writer::JobKind::Save {
            then: None,
            recovery: Vec::new(),
            adopted: Vec::new(),
            record,
            over: None,
        },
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

/// Two windows with one project open: `first` has saved a fifth picture track since the `second`
/// opened it, and the second has two more of its own.
fn two_windows(dir: &Path) -> (splice_app::app::SpliceApp, splice_app::app::SpliceApp, std::path::PathBuf) {
    two_windows_by(dir, dir)
}

/// The second window opens the file in `dir` by the name it has in `seen`.
fn two_windows_by(
    dir: &Path,
    seen: &Path,
) -> (splice_app::app::SpliceApp, splice_app::app::SpliceApp, std::path::PathBuf) {
    let path = dir.join("p.splice");
    let mut first = common::app(dir);
    first.doc.save(Some(&path)).unwrap();
    let mut second = common::app(dir);
    second.run(Command::Open(seen.join("p.splice"))).unwrap();
    first.run(Command::AddTrack(TrackKind::Video)).unwrap();
    first.run(Command::Save).unwrap();
    common::settle(&mut first);
    assert!(first.changed_file.is_none() && !first.doc.dirty());
    for _ in 0..2 {
        second.run(Command::AddTrack(TrackKind::Video)).unwrap();
    }
    (first, second, path)
}

fn save(app: &mut splice_app::app::SpliceApp) {
    app.run(Command::Save).unwrap();
    common::settle(app);
}

/// What another window saved is not written over unasked; once the user agrees it is, and only
/// what they were asked about.
#[test]
fn a_save_does_not_replace_what_another_window_saved() {
    let dir = common::scratch("sv-two-windows");
    let (mut first, mut second, path) = two_windows(&dir);
    save(&mut second);
    assert_eq!(video_tracks(&reopen(&path)), 5, "the first window's work is still there");
    assert!(second.doc.dirty() && second.errors.is_empty());
    let told = second.status.as_ref().map(|s| s.text.clone()).unwrap_or_default();
    assert!(told.contains("changed by another window"), "{told}");
    let asked = second.changed_file.take().expect("it asks");
    assert!(!second.doc.recovery_holds_current(), "its work is not taken for saved");
    assert!(second.doc.autosave_now().is_some());

    // The first saves once more while the question is open: that is another version again.
    for _ in 0..3 {
        first.run(Command::AddTrack(TrackKind::Video)).unwrap();
    }
    save(&mut first);
    second.replace_changed(asked).unwrap();
    common::settle(&mut second);
    assert_eq!(video_tracks(&reopen(&path)), 8, "the first window's, still");
    let asked = second.changed_file.take().expect("it asks again");
    second.replace_changed(asked).unwrap();
    common::settle(&mut second);
    assert_eq!(video_tracks(&reopen(&path)), 6, "two of its own on four");
    assert!(second.changed_file.is_none() && !second.doc.dirty());
    second.run(Command::AddTrack(TrackKind::Video)).unwrap();
    save(&mut second);
    assert_eq!(video_tracks(&reopen(&path)), 7, "its own file again: nothing is asked");
    // And now the first is the one that is behind.
    first.run(Command::AddTrack(TrackKind::Audio)).unwrap();
    save(&mut first);
    assert!(first.changed_file.is_some());
    assert_eq!(video_tracks(&reopen(&path)), 7);
}

/// The version that another window saves while this one's save is being written counts too.
#[test]
fn a_file_changed_while_it_is_being_saved_is_not_replaced() {
    let dir = common::scratch("sv-changed-meanwhile");
    let path = dir.join("p.splice");
    let mut app = common::app(&dir);
    app.doc.save(Some(&path)).unwrap();
    let target = path.clone();
    let (gate, hook) = common::Gate::new(WriteStage::Rename, move |p| p == target);
    app.set_write_hook(hook);
    app.run(Command::AddTrack(TrackKind::Video)).unwrap();
    app.run(Command::Save).unwrap();
    gate.wait_held();
    std::fs::write(&path, "another program's").unwrap();
    gate.release();
    common::settle(&mut app);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "another program's");
    assert!(app.changed_file.is_some() && app.doc.dirty());
    let left: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "tmp"))
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

/// No question where nothing would be lost: the file is gone, or holds this very version.
#[test]
fn a_file_that_is_gone_or_the_same_is_saved_without_a_question() {
    let dir = common::scratch("sv-gone-or-same");
    let (_first, mut second, path) = two_windows(&dir);
    std::fs::remove_file(&path).unwrap();
    save(&mut second);
    assert_eq!(video_tracks(&reopen(&path)), 6);
    second.run(Command::AddTrack(TrackKind::Video)).unwrap();
    splice_app::document::write_project(&path, second.doc.project()).unwrap();
    save(&mut second);
    assert!(second.changed_file.is_none() && !second.doc.dirty());
    assert_eq!(video_tracks(&reopen(&path)), 7);
}

/// A file that is there and cannot be read may hold anybody's work.
#[cfg(unix)]
#[test]
fn a_file_that_cannot_be_read_is_not_replaced() {
    use std::os::unix::fs::PermissionsExt;
    let dir = common::scratch("sv-unreadable");
    let (real, link) = (dir.join("real"), dir.join("link"));
    std::fs::create_dir(&real).unwrap();
    std::os::unix::fs::symlink(&real, &link).unwrap();
    // (Opened by its own name, and through a linked folder.)
    for opened in [&real, &link] {
        let (_first, mut second, path) = two_windows_by(&real, opened);
        let may = |mode| std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        may(0o000);
        if std::fs::read(&path).is_ok() {
            println!("everything can be read here (root): not tested");
            return;
        }
        save(&mut second);
        may(0o644);
        assert_eq!(video_tracks(&reopen(&path)), 5, "the first window's work is still there");
        let told = second.status.as_ref().map(|s| s.text.clone()).unwrap_or_default();
        assert!(told.contains("cannot be read") && second.doc.dirty(), "{told}");
    }
}

/// Saved under another name while the question is still open: it is answered, and an answer that comes
/// late writes nothing.
#[test]
fn the_question_goes_with_a_save_elsewhere() {
    use splice_app::dialogs::Dialog;
    let dir = common::scratch("sv-answered");
    let (_first, mut second, path) = two_windows(&dir);
    let copy = dir.join("copy.splice");
    save(&mut second);
    let asked = second.changed_file.clone().expect("it asks");
    second.dialog = Some(Dialog::Changed(Box::new(asked.clone())));
    second.run(Command::SaveAs(copy.clone())).unwrap();
    common::settle(&mut second);
    assert!(second.changed_file.is_none() && second.dialog.is_none());
    let before = std::fs::read(&copy).unwrap();
    second.run(Command::AddTrack(TrackKind::Video)).unwrap();
    assert!(second.replace_changed(asked).unwrap_err().contains("not this project's file any more"));
    common::settle(&mut second);
    assert_eq!((video_tracks(&reopen(&path)), std::fs::read(&copy).unwrap()), (5, before));
}

/// The file asked about is still the project's own when it is gone by then, also through a linked folder.
#[cfg(unix)]
#[test]
fn a_file_that_went_away_while_it_was_asked_about_is_saved() {
    use splice_app::dialogs::Then;
    let dir = common::scratch("sv-gone-linked");
    let (real, link) = (dir.join("real"), dir.join("link"));
    std::fs::create_dir(&real).unwrap();
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let (_first, mut second, path) = two_windows_by(&real, &link);
    second.start_save(None, Some(Then::Quit)).unwrap();
    common::settle(&mut second);
    let asked = second.changed_file.take().expect("it asks");
    std::fs::remove_file(&path).unwrap();
    second.replace_changed(asked).unwrap();
    common::settle(&mut second);
    assert_eq!(video_tracks(&reopen(&path)), 6);
    assert!(second.close_now, "and it goes on with quitting");
}

/// Under another name both versions are kept, and the new file is the document's own from then on.
#[test]
fn save_as_keeps_both_versions() {
    let dir = common::scratch("sv-both");
    let (_first, mut second, path) = two_windows(&dir);
    save(&mut second);
    second.changed_file = None;
    let copy = dir.join("p copy.splice");
    second.run(Command::SaveAs(copy.clone())).unwrap();
    common::settle(&mut second);
    second.run(Command::AddTrack(TrackKind::Video)).unwrap();
    save(&mut second);
    assert!(second.changed_file.is_none());
    assert_eq!((video_tracks(&reopen(&path)), video_tracks(&reopen(&copy))), (5, 7));
}

/// Recovered work was done on what the file held then: saved since by another window, it is not
/// replaced unasked.
#[test]
fn recovered_work_does_not_replace_a_newer_save() {
    let dir = common::scratch("sv-recovered-behind");
    let (_first, mut second, path) = two_windows(&dir);
    let file = second.doc.autosave_now().expect("kept");
    let marker = std::fs::read_to_string(file.with_extension("json")).unwrap();
    let entry = splice_app::document::RecoveryEntry {
        file,
        info: serde_json::from_str(&marker).unwrap(),
        older_than_saved: false,
    };
    let mut recovered = splice_app::document::Document::recover(&entry).unwrap();
    let refused = recovered.save(None).unwrap_err();
    assert!(refused.contains("changed by another window"), "{refused}");
    assert_eq!(video_tracks(&reopen(&path)), 5);
    // A marker of an older Splice does not say what it was: saved as before.
    let mut old = entry.clone();
    old.info.base = None;
    splice_app::document::Document::recover(&old).unwrap().save(None).unwrap();
    assert_eq!(video_tracks(&reopen(&path)), 6);
}

/// Opening what another window has open says so; opened again in the same window, or once the
/// other is closed, it does not.
#[test]
fn a_project_open_in_another_window_is_named_when_it_opens() {
    let dir = common::scratch("sv-open-twice");
    let path = dir.join("p.splice");
    let mut first = common::app(&dir);
    let open = |app: &mut splice_app::app::SpliceApp| {
        app.run(Command::Open(path.clone())).unwrap();
        app.status.as_ref().is_some_and(|s| s.text.contains("open in another window"))
    };
    first.doc.save(Some(&path)).unwrap();
    assert!(!open(&mut first) && !open(&mut first), "only here");
    let mut second = common::app(&dir);
    assert!(open(&mut second));
    first
        .run(Command::NewProject {
            name: "N".into(),
            width: 640,
            height: 360,
            rate: splice_model::FrameRate::whole(25).unwrap(),
        })
        .unwrap();
    assert!(!open(&mut second), "the first has gone on to another");
    assert!(open(&mut first));
    // The one that came second is seen once it has saved, when the other has gone on.
    let rate = splice_model::FrameRate::whole(25).unwrap();
    second.run(Command::NewProject { name: "N".into(), width: 640, height: 360, rate }).unwrap();
    first.run(Command::AddTrack(TrackKind::Video)).unwrap();
    save(&mut first);
    assert!(open(&mut second));
}

/// Leaving with a save that finds another version there: the project stays, the question is asked,
/// and what was to follow does once the user has answered.
#[test]
fn leaving_waits_for_the_answer_about_the_other_version() {
    use egui_kittest::kittest::Queryable;
    use splice_app::dialogs::{Dialog, Then};
    let dir = common::scratch("sv-leave");
    let (_first, second, path) = two_windows(&dir);
    let mut h = common::gui::harness(second, None, [1280.0, 800.0]);
    h.state_mut().start_save(None, Some(Then::Quit)).unwrap();
    // (Drawn, too: a window is measured in its first frame.)
    let asked = |h: &mut egui_kittest::Harness<'_, splice_app::app::SpliceApp>| {
        common::gui::step_until(h, "the question", |a| matches!(a.dialog, Some(Dialog::Changed(_))));
        h.run_steps(3);
    };
    asked(&mut h);
    common::gui::shoot(&mut h, "changed-file");
    assert!(!h.state().allow_close && h.state().doc.editor.edit_block.is_none());
    h.get_by_label("Cancel").click();
    h.step();
    h.step();
    assert!(h.state().dialog.is_none() && !h.state().allow_close && h.state().doc.dirty());
    assert_eq!(video_tracks(&reopen(&path)), 5);

    h.state_mut().start_save(None, Some(Then::Quit)).unwrap();
    asked(&mut h);
    h.get_by_label("Save under another name…").click();
    h.step();
    let Some(Dialog::File(b)) = &h.state().dialog else { panic!("a name is asked for") };
    assert_eq!((b.name.as_str(), &b.then), ("p copy.splice", &Some(Then::Quit)));
    h.state_mut().dialog = None;

    h.state_mut().start_save(None, Some(Then::Quit)).unwrap();
    asked(&mut h);
    h.get_by_label("Replace it").click();
    common::gui::step_until(&mut h, "the save and the quit", |a| a.close_now || a.allow_close);
    assert_eq!(video_tracks(&reopen(&path)), 6);
}
