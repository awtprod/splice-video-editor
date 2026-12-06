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
    h.get_by_label_contains("Recover Untitled").click();
    for _ in 0..3 {
        h.step();
    }
    assert!(
        matches!(h.state().dialog, Some(splice_app::dialogs::Dialog::Unsaved(splice_app::dialogs::Then::Recover(0)))),
        "the open document has unsaved changes: asked first"
    );
    assert!(rec.exists());
}
