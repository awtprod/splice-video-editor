//! Recovery files left by another (crashed) run are never deleted by this run except when (a)
//! the user chose Recover and the recovered state was saved, (b) the user chose Discard, or (c)
//! the file is byte-identical to its saved project. The first three tests are the merge
//! check's probes (round 4): one per path that used to delete such a file unasked.

mod common;

use std::path::{Path, PathBuf};

use splice_app::app::{SpliceApp, Startup};
use splice_app::commands::Command;
use splice_model::schema::TrackKind;

/// A run that crashed with unsaved work on `p`: its recovery file, marked as another run's.
fn crashed_session(dir: &Path, p: &Path) -> PathBuf {
    let autosaves = dir.join("config").join("autosave");
    let mut app = common::app(dir);
    app.doc.save(Some(p)).unwrap();
    app.run(Command::AddTrack(TrackKind::Video)).unwrap();
    app.run(Command::AddTrack(TrackKind::Video)).unwrap();
    assert!(app.doc.autosave_now().is_some());
    std::mem::forget(app);
    let f = splice_app::document::find_recoveries(&autosaves);
    assert_eq!(f.len(), 1);
    // As if written by a process that has since died: its marker names that run, and so does
    // the file name where names carry the run.
    let mut m = f[0].info.clone();
    m.session = "dead-session".into();
    std::fs::write(f[0].file.with_extension("json"), serde_json::to_string(&m).unwrap()).unwrap();
    let stem = f[0].file.file_stem().unwrap().to_string_lossy().into_owned();
    let tag = splice_app::document::session_tag();
    match stem.strip_suffix(&tag) {
        Some(base) => {
            let file = autosaves.join(format!("{base}deadsession.splice"));
            for ext in ["splice", "json", "saved.json"] {
                let _ = std::fs::rename(
                    autosaves.join(format!("{stem}.{ext}")),
                    autosaves.join(format!("{base}deadsession.{ext}")),
                );
            }
            file
        }
        None => f[0].file.clone(),
    }
}

#[test]
fn a_clean_quit_keeps_another_runs_recovery() {
    let dir = common::scratch("rc-quit");
    let p = dir.join("p.splice");
    let rec = crashed_session(&dir, &p);
    let mut app = SpliceApp::new(
        Startup {
            project: Some(p.clone()),
            config_dir: Some(dir.join("config")),
            no_recovery: false,
            ..Default::default()
        },
        None,
    );
    assert_eq!(app.recoveries.len(), 1, "offered");
    // "Decide later", then quit with nothing changed.
    app.dialog = None;
    app.request_quit();
    app.on_exit();
    assert!(rec.exists(), "the crashed run's recovery survives a clean quit");
}

#[test]
fn saving_the_same_project_keeps_another_runs_recovery() {
    let dir = common::scratch("rc-save");
    let p = dir.join("p.splice");
    let rec = crashed_session(&dir, &p);
    let before = std::fs::read(&rec).unwrap();
    let mut app = common::app(&dir);
    app.run(Command::Open(p.clone())).unwrap();
    app.run(Command::AddTrack(TrackKind::Audio)).unwrap();
    app.run(Command::Save).unwrap();
    common::settle(&mut app);
    assert!(rec.exists(), "a Save of the same project leaves it alone");
    app.run(Command::AddTrack(TrackKind::Audio)).unwrap();
    assert!(app.doc.autosave_now().is_some());
    common::settle(&mut app);
    assert_eq!(std::fs::read(&rec).ok(), Some(before), "and an autosave does not write over it");
}

#[test]
fn replacing_the_document_keeps_another_runs_recovery() {
    let dir = common::scratch("rc-replace");
    let p = dir.join("p.splice");
    let q = dir.join("q.splice");
    let rec = crashed_session(&dir, &p);
    splice_app::document::Document::new("Q", 1280, 720, splice_model::FrameRate::whole(25).unwrap())
        .save(Some(&q))
        .unwrap();
    let mut app = common::app(&dir);
    app.run(Command::Open(p.clone())).unwrap();
    app.run(Command::Open(q.clone())).unwrap();
    app.run(Command::NewProject {
        name: "N".into(),
        width: 1920,
        height: 1080,
        rate: splice_model::FrameRate::whole(25).unwrap(),
    })
    .unwrap();
    assert!(rec.exists(), "opening another project or a new one leaves it alone");
}

#[test]
fn decide_later_offers_it_again_and_the_menu_reaches_it() {
    let dir = common::scratch("rc-later");
    let p = dir.join("p.splice");
    let rec = crashed_session(&dir, &p);
    let mut app = SpliceApp::new(
        Startup { project: None, config_dir: Some(dir.join("config")), no_recovery: false, ..Default::default() },
        None,
    );
    assert_eq!(app.recoveries.len(), 1);
    app.dialog = None; // Decide later
    app.on_exit();
    let mut again = SpliceApp::new(
        Startup { project: None, config_dir: Some(dir.join("config")), no_recovery: false, ..Default::default() },
        None,
    );
    assert_eq!(again.recoveries.len(), 1, "offered again at the next start");
    again.dialog = None;
    again.recoveries.clear();
    again.offer_recoveries();
    assert_eq!(again.recoveries.len(), 1, "File > Recover unsaved work… finds it");
    assert!(matches!(again.dialog, Some(splice_app::dialogs::Dialog::Recover)));
    assert!(rec.exists());
}

#[test]
fn recover_then_save_removes_it_and_discard_removes_it() {
    let dir = common::scratch("rc-recover");
    let p = dir.join("p.splice");
    let rec = crashed_session(&dir, &p);
    let mut app = SpliceApp::new(
        Startup { project: None, config_dir: Some(dir.join("config")), no_recovery: false, ..Default::default() },
        None,
    );
    app.run(Command::Recover(0)).unwrap();
    assert_eq!(splice_model::edit::project_ops::track_count(app.doc.project(), TrackKind::Video), 6);
    // Its own autosave does not write over the crashed run's file.
    let before = std::fs::read(&rec).unwrap();
    app.run(Command::AddTrack(TrackKind::Video)).unwrap();
    assert!(app.doc.autosave_now().is_some());
    common::settle(&mut app);
    assert_eq!(std::fs::read(&rec).unwrap(), before, "the recovered file is not overwritten");
    assert!(rec.exists(), "kept until the recovered work is saved");
    app.run(Command::Save).unwrap();
    common::settle(&mut app);
    assert!(!rec.exists(), "Recover + a successful Save removes it");
    // (b) An explicit Discard removes it.
    let dir2 = common::scratch("rc-discard");
    let p2 = dir2.join("p.splice");
    let rec2 = crashed_session(&dir2, &p2);
    let mut app2 = SpliceApp::new(
        Startup { project: None, config_dir: Some(dir2.join("config")), no_recovery: false, ..Default::default() },
        None,
    );
    app2.run(Command::DiscardRecoveries).unwrap();
    assert!(!rec2.exists(), "Discard removes it");
}

#[test]
fn a_missing_or_unreadable_saved_file_still_offers_it() {
    let dir = common::scratch("rc-missing");
    let p = dir.join("p.splice");
    let rec = crashed_session(&dir, &p);
    std::fs::remove_file(&p).unwrap();
    assert_eq!(splice_app::document::find_recoveries(&dir.join("config").join("autosave")).len(), 1);
    std::fs::write(&p, b"\0garbage").unwrap();
    assert_eq!(splice_app::document::find_recoveries(&dir.join("config").join("autosave")).len(), 1);
    assert!(rec.exists());
}

#[test]
fn the_file_menu_offers_it_and_asks_before_replacing_unsaved_work() {
    use egui_kittest::Harness;
    use egui_kittest::kittest::Queryable as _;
    let dir = common::scratch("rc-menu");
    let p = dir.join("p.splice");
    let rec = crashed_session(&dir, &p);
    let mut app = common::app(&dir);
    app.run(Command::AddTrack(TrackKind::Audio)).unwrap();
    let mut h = Harness::builder()
        .with_size([1400.0, 900.0])
        .with_accessibility_check(false)
        .build_ui_state(|ui, app: &mut SpliceApp| app.frame(ui), app);
    h.step();
    h.get_by_label("File").click();
    h.step();
    h.step();
    h.get_by_label("Recover unsaved work…").click();
    for _ in 0..3 {
        h.step();
    }
    assert!(matches!(h.state().dialog, Some(splice_app::dialogs::Dialog::Recover)));
    // (Several without a name are told apart by it.)
    h.get_by_label_contains(", kept just now").click();
    for _ in 0..3 {
        h.step();
    }
    assert!(
        matches!(h.state().dialog, Some(splice_app::dialogs::Dialog::Unsaved(splice_app::dialogs::Then::Recover(0)))),
        "the open document has unsaved changes: asked first"
    );
    assert!(rec.exists());
}

/// A recovery file written by a copy of Splice that is still running (its lock is held), as the
/// second window sees it.
fn live_session(dir: &Path) -> (PathBuf, std::fs::File) {
    let autosaves = dir.join("config").join("autosave");
    let mut app = common::app(dir);
    app.doc.save(Some(&dir.join("show.splice"))).unwrap();
    app.run(Command::AddTrack(TrackKind::Video)).unwrap();
    let file = app.doc.autosave_now().expect("written");
    std::mem::forget(app);
    // Made to look like another process's: its marker, and the lock that process holds.
    let mut m = splice_app::document::find_recoveries(&autosaves).remove(0).info;
    m.session = "4242-abc123".into();
    std::fs::write(file.with_extension("json"), serde_json::to_string(&m).unwrap()).unwrap();
    let lock = std::fs::File::options()
        .write(true)
        .create(true)
        .truncate(false)
        .open(autosaves.join("live-4242abc123.lock"))
        .unwrap();
    lock.try_lock().unwrap();
    (file, lock)
}

#[test]
fn a_second_window_neither_offers_nor_deletes_a_running_windows_autosave() {
    let dir = common::scratch("rec-live-other");
    let (file, lock) = live_session(&dir);
    let startup = || Startup { config_dir: Some(dir.join("config")), ..Default::default() };
    let app = SpliceApp::new(startup(), None);
    assert!(app.recoveries.is_empty(), "work of a running window is not crashed work");
    assert!(app.dialog.is_none());
    // Not even when a list made earlier is acted on.
    let entry = splice_app::document::find_recoveries(&dir.join("config").join("autosave"));
    assert!(entry.is_empty());
    // The window dies (its lock goes with it, whatever the way): now it is crashed work.
    drop(lock);
    let app = SpliceApp::new(startup(), None);
    assert_eq!(app.recoveries.len(), 1, "a stale mark does not hide real crashed work");
    assert_eq!(app.recoveries[0].file, file);
}

/// A running window writes its autosave, then the marker beside it: in between, the file's name
/// says whose it is.
#[test]
fn a_running_windows_first_autosave_is_its_own_before_the_marker_is_there() {
    let dir = common::scratch("rec-live-first");
    let (written, lock) = live_session(&dir);
    let autosaves = dir.join("config").join("autosave");
    let file = autosaves.join("autosave-00000000000000aa-4242abc123.splice");
    std::fs::rename(&written, &file).unwrap();
    std::fs::remove_file(written.with_extension("json")).unwrap();
    assert!(splice_app::document::find_recoveries(&autosaves).is_empty(), "the running window's work was offered");
    drop(lock);
    // That window is gone, its marker never written: crashed work, offered.
    let found = splice_app::document::find_recoveries(&autosaves);
    assert_eq!(found.iter().map(|e| &e.file).collect::<Vec<_>>(), [&file]);
}

#[test]
fn discarding_never_deletes_a_running_windows_autosave() {
    let dir = common::scratch("rec-live-discard");
    let (file, lock) = live_session(&dir);
    // The list as an older Splice, or a window that started before the other, would have made it.
    let mut app = common::app(&dir);
    let info = serde_json::from_str(&std::fs::read_to_string(file.with_extension("json")).unwrap()).unwrap();
    app.recoveries = vec![splice_app::document::RecoveryEntry { file: file.clone(), info, older_than_saved: false }];
    app.run(Command::DiscardRecoveries).unwrap();
    assert!(file.is_file() && file.with_extension("json").is_file(), "the running window's autosave stays");
    drop(lock);
}

#[test]
fn a_window_whose_autosave_went_writes_it_again() {
    let dir = common::scratch("rec-gone");
    let mut app = common::app(&dir);
    app.doc.save(Some(&dir.join("show.splice"))).unwrap();
    app.run(Command::AddTrack(TrackKind::Video)).unwrap();
    let file = app.doc.autosave_now().expect("written");
    assert!(app.doc.recovery_holds_current());
    std::fs::remove_file(&file).unwrap();
    assert!(!app.doc.recovery_holds_current(), "it does not believe its work is safe any more");
    assert_eq!(app.doc.autosave_now().as_deref(), Some(file.as_path()), "it writes the autosave again");
    assert!(file.is_file() && app.doc.recovery_holds_current());
}

/// A nested sequence's recovery file goes only after the whole project's is written, and a job of
/// it that is still queued leaves nothing behind.
#[test]
fn a_nest_level_recovery_file_goes_after_the_whole_project_is_written() {
    use serde_json::json;
    use splice_model::{MediaId, ValidProject};
    let dir = common::scratch("rec-nest-order");
    let autosaves = dir.join("config").join("autosave");
    let nest = json!({"name": "Nest1", "width": 1920, "height": 1080, "fps": 24, "media": [], "clips": []});
    let root = json!({
        "name": "Show", "width": 1920, "height": 1080, "fps": 24,
        "media": [{"id": "n1", "name": "Nest1", "src": "", "type": "video", "duration": 2,
                   "nestedSequence": "Nest1", "nestedProject": nest}],
        "clips": [{"id": "c1", "mediaId": "n1", "type": "video", "track": 1, "start": 0, "duration": 2, "in": 0}]
    });
    let root = ValidProject::check(splice_model::migrate::open_any(&root.to_string()).unwrap().project).unwrap();
    let file = dir.join("show.splice");
    splice_app::document::write_project(&file, &root).unwrap();
    let mut app = common::app(&dir);
    app.run(Command::Open(file)).unwrap();
    app.run(Command::EnterNest(MediaId::from("n1"))).unwrap();
    // The open nest cannot be written back (it nests its own ancestor).
    let ancestor = app.doc.nests[0].parent.project().media[0].clone();
    let mut child = app.doc.project().to_project();
    child.media.push(ancestor);
    let child = ValidProject::check(child).unwrap();
    app.doc.editor.push_history(app.doc.project().clone());
    app.doc.editor.replace_current(child);
    assert!(app.doc.root_project().is_err());
    assert!(app.doc.autosave_now().is_some());
    // Edits go straight to the editor here (a command would also start its own autosave at
    // once, and the test needs the jobs in its hands). Another edit queues a job for the nest
    // level; the editor then undoes the blocking edit.
    let edit = |app: &mut SpliceApp| {
        let mut p = app.doc.project().to_project();
        p.name.push('x');
        app.doc.editor.push_history(app.doc.project().clone());
        app.doc.editor.replace_current(ValidProject::check(p).unwrap());
    };
    edit(&mut app);
    let mut late = app.doc.take_autosave();
    let late_nest = late.pop().unwrap();
    let nest_file = late_nest.path.clone();
    assert!(nest_file.is_file());
    app.doc.editor.undo();
    app.doc.editor.undo();
    edit(&mut app);
    assert!(app.doc.root_project().is_ok());
    let whole = app.doc.take_autosave();
    assert_eq!(whole.len(), 1);
    assert!(nest_file.is_file(), "the nest's file stays until the whole project is on disk");
    let mut w = splice_app::writer::Writer::new(None);
    w.send(late_nest);
    w.send(whole.into_iter().next().unwrap());
    for _ in 0..2 {
        w.wait(std::time::Duration::from_secs(10)).unwrap();
    }
    assert!(!nest_file.exists(), "gone once the whole project is written, a late job included");
    app.doc.discard_autosave();
    assert!(splice_app::document::find_recoveries(&autosaves).is_empty(), "nothing is left to offer");
}

/// The lock files of runs that are over do not pile up; one that is held stays, however old.
#[test]
fn old_lock_files_of_ended_runs_are_removed() {
    let dir = common::scratch("rec-locks");
    let lock = |name: &str, days: u64| {
        let path = dir.join(name);
        let f = std::fs::File::create(&path).unwrap();
        f.set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(days * 24 * 3600)).unwrap();
        (path, f)
    };
    let (ended, f) = lock("live-1a.lock", 3);
    drop(f);
    let (new, f) = lock("live-2b.lock", 0);
    drop(f);
    let (running, held) = lock("live-3c.lock", 3);
    held.try_lock().unwrap();
    assert!(splice_app::document::find_recoveries(&dir).is_empty());
    assert_eq!([ended.exists(), new.exists(), running.exists()], [false, true, true]);
}
