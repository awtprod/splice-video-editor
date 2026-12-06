//! No write the application makes (export, AAF turnover and its media, Premiere save-back,
//! project save) replaces a file the open project reads or was opened from, by any path to it;
//! any other existing file is replaced only once the user confirms.

mod common;

use std::path::{Path, PathBuf};
use std::time::Duration;

use common::gui::gpu_app;
use splice_app::app::SpliceApp;
use splice_app::commands::Command;
use splice_app::export::{ExportSettings, Mixdown};
use splice_app::interchange::AafSettings;
use splice_model::edit::ops::PlaceMode;
use splice_model::{FrameRate, Time};

fn rate() -> FrameRate {
    FrameRate::new(24000, 1001).unwrap()
}

/// A sequence of the ProRes clip (picture and sound).
fn cut(app: &mut SpliceApp, m: &common::Media) {
    app.run(Command::NewProject { name: "Safety".into(), width: 1920, height: 1080, rate: rate() }).unwrap();
    app.run(Command::Import(vec![m.prores.clone()])).unwrap();
    common::wait_probes(app);
    let a = common::media_id(app, &m.prores);
    app.run(Command::OpenSource(a)).unwrap();
    app.run(Command::Place(PlaceMode::Overwrite)).unwrap();
    app.run(Command::Seek(Time::ZERO)).unwrap();
}

fn export_to(app: &mut SpliceApp, dir: &Path, path: &Path, replace: bool) -> Result<(), String> {
    let mut s = ExportSettings::new("x", dir);
    s.path = path.to_path_buf();
    s.preset = "prores_proxy".into();
    s.mixdown = Mixdown::None;
    s.replace = replace;
    app.run(Command::Export(Box::new(s)))?;
    let deadline = std::time::Instant::now() + Duration::from_secs(120);
    while app.export.is_some() && std::time::Instant::now() < deadline {
        app.take_export();
        std::thread::sleep(Duration::from_millis(20));
    }
    Ok(())
}

fn turnover_to(app: &mut SpliceApp, dir: &Path, path: &Path, replace: bool) -> Result<(), String> {
    let mut s = AafSettings::new("t", dir, rate());
    s.path = path.to_path_buf();
    s.replace = replace;
    app.run(Command::Turnover(Box::new(s)))?;
    app.wait_background(Duration::from_secs(60));
    Ok(())
}

fn links(dir: &Path, target: &Path) -> Vec<PathBuf> {
    let mut out = vec![dir.join("sub").join("..").join(target.file_name().unwrap())];
    let hard = dir.join("hard-link.mov");
    std::fs::hard_link(target, &hard).unwrap();
    out.push(hard);
    #[cfg(unix)]
    {
        let soft = dir.join("soft-link.mov");
        std::os::unix::fs::symlink(target, &soft).unwrap();
        out.push(soft);
    }
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    out
}

#[test]
fn an_export_never_writes_over_the_media_it_reads() {
    let dir = common::scratch("safety-export");
    let m = common::media(&dir);
    let Some((mut app, _rs)) = gpu_app(&dir) else { return };
    cut(&mut app, &m);
    let before = std::fs::read(&m.prores).unwrap();
    let mut tried = vec![m.prores.clone()];
    tried.extend(links(&dir, &m.prores));
    for dest in tried {
        let r = export_to(&mut app, &dir, &dest, true);
        assert!(r.as_ref().is_err_and(|e| e.contains("media file")), "export to {}: {r:?}", dest.display());
        assert_eq!(
            std::fs::read(&m.prores).unwrap(),
            before,
            "the camera file was replaced through {}",
            dest.display()
        );
    }
}

#[test]
fn writing_over_another_existing_file_needs_confirmation() {
    let dir = common::scratch("safety-confirm");
    let m = common::media(&dir);
    let Some((mut app, _rs)) = gpu_app(&dir) else { return };
    cut(&mut app, &m);
    let other = dir.join("earlier.mov");
    std::fs::write(&other, b"an earlier export").unwrap();
    let r = export_to(&mut app, &dir, &other, false);
    assert!(r.as_ref().is_err_and(|e| e.contains("already exists")), "{r:?}");
    assert_eq!(std::fs::read(&other).unwrap(), b"an earlier export");
    export_to(&mut app, &dir, &other, true).unwrap();
    assert_ne!(std::fs::read(&other).unwrap(), b"an earlier export", "replaced once confirmed");
    let aaf = dir.join("earlier.aaf");
    std::fs::write(&aaf, b"an earlier turnover").unwrap();
    let r = turnover_to(&mut app, &dir, &aaf, false);
    assert!(r.as_ref().is_err_and(|e| e.contains("already exists")), "{r:?}");
    assert_eq!(std::fs::read(&aaf).unwrap(), b"an earlier turnover");
    turnover_to(&mut app, &dir, &aaf, true).unwrap();
    assert_ne!(std::fs::read(&aaf).unwrap(), b"an earlier turnover", "replaced once confirmed");
}

#[test]
fn a_turnover_never_writes_over_the_open_library_its_project_or_media() {
    let dir = common::scratch("safety-aaf");
    let m = common::media(&dir);
    // A Resolve library project opened read only.
    let lib = dir.join("Resolve Projects").join("Show");
    std::fs::create_dir_all(&lib).unwrap();
    let db = lib.join("Project.db");
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../splice-nleprojects/tests/data/sample-library.db");
    std::fs::copy(&fixture, &db).unwrap();
    let mut app = common::app(&dir);
    app.run(Command::OpenForeign(db.clone(), 0)).unwrap();
    app.wait_background(Duration::from_secs(60));
    assert!(app.doc.foreign.is_some(), "the library opened: {:?}", app.status.as_ref().map(|s| s.text.clone()));
    let before = std::fs::read(&db).unwrap();
    for dest in [db.clone(), lib.join("other.aaf")] {
        let r = turnover_to(&mut app, &dir, &dest, true);
        assert!(r.as_ref().is_err_and(|e| e.contains("Resolve library")), "turnover to {}: {r:?}", dest.display());
    }
    assert_eq!(std::fs::read(&db).unwrap(), before, "the library is untouched");
    // A Premiere project opened, then a turnover aimed at it.
    let prproj = dir.join("cut.prproj");
    std::fs::copy(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/13_track_mute.prproj"), &prproj)
        .unwrap();
    app.run(Command::OpenForeign(prproj.clone(), 0)).unwrap();
    app.wait_background(Duration::from_secs(60));
    let before = std::fs::read(&prproj).unwrap();
    let r = turnover_to(&mut app, &dir, &prproj, true);
    assert!(r.as_ref().is_err_and(|e| e.contains("Premiere project")), "{r:?}");
    assert_eq!(std::fs::read(&prproj).unwrap(), before);
    // The sequence's own media: neither the AAF nor a consolidated media folder beside it.
    cut(&mut app, &m);
    let before = std::fs::read(&m.prores).unwrap();
    let r = turnover_to(&mut app, &dir, &m.prores, true);
    assert!(r.as_ref().is_err_and(|e| e.contains("media file")), "{r:?}");
    let mut s = AafSettings::new("t", &dir, rate());
    s.path = dir.parent().unwrap().join("consolidated.aaf");
    s.consolidate = true;
    s.media_folder = dir.file_name().unwrap().to_string_lossy().into_owned();
    let r = app.run(Command::Turnover(Box::new(s)));
    assert!(r.as_ref().is_err_and(|e| e.contains("media folder")), "{r:?}");
    app.wait_background(Duration::from_secs(60));
    assert_eq!(std::fs::read(&m.prores).unwrap(), before);
}

#[test]
fn a_project_save_never_writes_over_media() {
    let dir = common::scratch("safety-save");
    let m = common::media(&dir);
    let mut app = common::app(&dir);
    cut(&mut app, &m);
    let before = std::fs::read(&m.prores).unwrap();
    let r = app.run(Command::SaveAs(m.prores.clone()));
    app.wait_background(Duration::from_secs(30));
    assert!(r.as_ref().is_err_and(|e| e.contains("media file")), "{r:?}");
    assert_eq!(std::fs::read(&m.prores).unwrap(), before);
}

#[test]
fn premiere_save_back_needs_a_verified_backup_first() {
    let dir = common::scratch("safety-backup");
    let prproj = dir.join("cut.prproj");
    std::fs::copy(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/13_track_mute.prproj"), &prproj)
        .unwrap();
    let original = std::fs::read(&prproj).unwrap();
    let backup = splice_app::interchange::premiere_backup(&prproj);
    let mut app = common::app(&dir);
    app.run(Command::OpenForeign(prproj.clone(), 0)).unwrap();
    app.wait_background(Duration::from_secs(60));
    app.run(Command::TrackMute(1, true)).unwrap();
    // A folder where the backup goes, then a partial copy left by a failed attempt: neither is a
    // usable backup, so the original must not be touched.
    std::fs::create_dir_all(&backup).unwrap();
    let r = app.run(Command::SavePremiereNow);
    app.wait_background(Duration::from_secs(60));
    let failed = r.is_err() || app.status.as_ref().is_some_and(|s| s.error);
    assert!(failed, "refused with a folder at the backup path");
    assert_eq!(std::fs::read(&prproj).unwrap(), original, "the original changed without a backup");
    std::fs::remove_dir(&backup).unwrap();
    std::fs::write(&backup, &original[..original.len() / 3]).unwrap();
    app.status = None;
    let r = app.run(Command::SavePremiereNow);
    app.wait_background(Duration::from_secs(60));
    let failed = r.is_err() || app.status.as_ref().is_some_and(|s| s.error);
    assert!(failed, "refused with a partial backup");
    assert_eq!(std::fs::read(&prproj).unwrap(), original, "the original changed with only a partial backup");
    // With no backup in the way, one is written and checked, then the project saved.
    std::fs::remove_file(&backup).unwrap();
    app.status = None;
    app.run(Command::SavePremiereNow).unwrap();
    app.wait_background(Duration::from_secs(60));
    assert!(app.status.as_ref().is_some_and(|s| !s.error), "{:?}", app.status.as_ref().map(|s| s.text.clone()));
    assert_eq!(std::fs::read(&backup).unwrap(), original, "the backup holds the original");
    assert_ne!(std::fs::read(&prproj).unwrap(), original);
}

#[test]
fn no_edit_is_taken_while_a_confirmed_open_replaces_the_document() {
    let dir = common::scratch("safety-open");
    let prproj = dir.join("cut.prproj");
    std::fs::copy(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/13_track_mute.prproj"), &prproj)
        .unwrap();
    let mut app = common::app(&dir);
    app.run(Command::AddTrack(splice_model::schema::TrackKind::Audio)).unwrap();
    // The user confirmed Open (discarding this document); the import runs in the background.
    app.run(Command::OpenForeign(prproj.clone(), 0)).unwrap();
    let r = app.run(Command::TrackGain(1, 77.0));
    assert!(r.is_err(), "an edit to the document being replaced is refused: {r:?}");
    assert!(
        matches!(app.dialog, Some(splice_app::dialogs::Dialog::Saving(_))) || app.dialog.is_some(),
        "a modal says what is happening"
    );
    app.wait_background(Duration::from_secs(60));
    assert!(app.doc.foreign.is_some(), "the project opened");
    assert!(app.doc.editor.edit_block.is_none(), "editing is open again");
    app.run(Command::TrackGain(1, 77.0)).unwrap();
    // A failed open gives the document back, editable.
    let broken = dir.join("broken.prproj");
    std::fs::write(&broken, b"not a project").unwrap();
    app.run(Command::OpenForeign(broken, 0)).unwrap();
    app.wait_background(Duration::from_secs(60));
    assert!(app.doc.editor.edit_block.is_none());
    app.run(Command::TrackGain(1, 50.0)).unwrap();
}

#[test]
fn quitting_during_an_export_stops_it_and_leaves_no_partial_file() {
    let dir = common::scratch("safety-quit");
    let m = common::media(&dir);
    let Some((mut app, _rs)) = gpu_app(&dir) else { return };
    cut(&mut app, &m);
    for _ in 0..5 {
        app.run(Command::Place(PlaceMode::Append)).unwrap();
    }
    let out = dir.join("long.mov");
    let mut s = ExportSettings::new("long", &dir);
    s.path = out.clone();
    s.mixdown = splice_app::export::Mixdown::Stereo;
    s.loudness = Some(-23.0);
    app.run(Command::Export(Box::new(s))).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    let t = std::time::Instant::now();
    app.on_exit();
    assert!(t.elapsed() < Duration::from_secs(20), "quit waited {:?}", t.elapsed());
    assert!(app.export.is_none(), "the export was stopped and settled");
    let left: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains("partial") || n == "long.mov")
        .collect();
    assert!(left.is_empty(), "files left by the export: {left:?}");
}
