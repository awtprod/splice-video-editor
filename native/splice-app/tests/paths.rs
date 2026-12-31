//! Paths the application stores or writes into files are ordinary paths, never Windows'
//! verbatim form (`\\?\C:\...`, which resolving a path through the file system returns there):
//! a project's own path and media paths, an AAF's media locators, an export's report. These run
//! on every system; on Windows (CI) they check the real thing.

mod common;

use std::path::Path;
use std::time::Duration;

use common::gui::gpu_app;
use splice_app::app::SpliceApp;
use splice_app::commands::Command;
use splice_app::guard::{plain_text, resolve};
use splice_model::edit::ops::PlaceMode;
use splice_model::{FrameRate, Time};

#[test]
fn verbatim_paths_become_ordinary_ones() {
    assert_eq!(plain_text(r"\\?\C:\Users\a\clip.mov"), r"C:\Users\a\clip.mov");
    assert_eq!(plain_text(r"\\?\d:\x"), r"d:\x");
    assert_eq!(plain_text(r"\\?\UNC\server\share\cut.aaf"), r"\\server\share\cut.aaf");
    // No ordinary spelling: kept as is.
    assert_eq!(plain_text(r"\\?\Volume{1234}\x"), r"\\?\Volume{1234}\x");
    for ordinary in [r"C:\x\y.mov", r"\\server\share\x", "/home/a/clip.mov", "relative/clip.mov"] {
        assert_eq!(plain_text(ordinary), ordinary);
    }
}

fn verbatim(text: &str) -> bool {
    text.contains(r"\\?\") || text.contains("%3F")
}

/// The text of a file, both as bytes and as UTF-16 (AAF strings are UTF-16).
fn texts(bytes: &[u8]) -> String {
    let utf16: Vec<u16> = bytes.as_chunks::<2>().0.iter().map(|b| u16::from_le_bytes(*b)).collect();
    format!("{}\n{}", String::from_utf8_lossy(bytes), String::from_utf16_lossy(&utf16))
}

fn cut(app: &mut SpliceApp, clip: &Path) {
    let r = FrameRate::new(24000, 1001).unwrap();
    app.run(Command::NewProject { name: "Paths".into(), width: 1920, height: 1080, rate: r }).unwrap();
    app.run(Command::Import(vec![clip.to_path_buf()])).unwrap();
    common::wait_probes(app);
    let id = common::media_id(app, clip);
    app.run(Command::OpenSource(id)).unwrap();
    app.run(Command::Place(PlaceMode::Overwrite)).unwrap();
    app.run(Command::Seek(Time::ZERO)).unwrap();
}

#[test]
fn stored_and_written_paths_are_ordinary() {
    let dir = common::scratch("paths");
    let m = common::media(&dir);
    let Some((mut app, _rs)) = gpu_app(&dir) else { return };
    cut(&mut app, &m.prores);
    // Resolved destinations.
    let r = resolve(&dir.join("x.mov")).unwrap();
    assert!(!verbatim(&r.to_string_lossy()), "{}", r.display());
    // The project saved into another folder: its own path and its (rewritten) media paths.
    let sub = dir.join("projects");
    std::fs::create_dir_all(&sub).unwrap();
    app.run(Command::SaveAs(sub.join("cut.splice"))).unwrap();
    app.wait_background(Duration::from_secs(30));
    let path = app.doc.path.clone().expect("saved");
    assert!(!verbatim(&path.to_string_lossy()), "{}", path.display());
    let saved = std::fs::read(&path).unwrap();
    assert!(!verbatim(&String::from_utf8_lossy(&saved)), "media paths in the project file");
    // A linked AAF: its media locators.
    let mut s = splice_app::interchange::AafSettings::new("t", &dir, FrameRate::new(24000, 1001).unwrap());
    s.path = dir.join("linked.aaf");
    app.run(Command::Turnover(Box::new(s))).unwrap();
    app.wait_background(Duration::from_secs(60));
    let aaf = std::fs::read(dir.join("linked.aaf")).expect("the AAF");
    assert!(!verbatim(&texts(&aaf)), "the AAF names its media with a verbatim path or %3F");
    // An export's report.
    let mut e = splice_app::export::ExportSettings::new("x", &dir);
    e.path = dir.join("x.mov");
    e.preset = "prores_proxy".into();
    e.mixdown = splice_app::export::Mixdown::None;
    app.run(Command::Export(Box::new(e))).unwrap();
    let job = app.export.take().unwrap();
    let outcome = job.wait(Duration::from_secs(120)).unwrap().unwrap();
    assert!(!verbatim(&outcome.path.to_string_lossy()) && !verbatim(&outcome.summary()), "{}", outcome.summary());
}

/// A project from a Splice that wrote a media path as Windows resolves it still turns over.
#[test]
fn a_media_path_kept_as_the_system_resolves_it_is_read_and_written_as_an_ordinary_one() {
    let dir = common::scratch("paths-kept");
    let m = common::media(&dir);
    let Some((mut app, _rs)) = gpu_app(&dir) else { return };
    cut(&mut app, &m.prores);
    let mut project = app.doc.project().to_project();
    let resolved = std::fs::canonicalize(&m.prores).unwrap().to_string_lossy().into_owned();
    assert_eq!(cfg!(windows), verbatim(&resolved));
    for item in &mut project.media {
        let item = std::sync::Arc::make_mut(item);
        (item.src, item.path) = (resolved.clone(), Some(resolved.clone()));
    }
    let project = splice_model::ValidProject::check(project).unwrap();
    let mut s = splice_app::interchange::AafSettings::new("t", &dir, FrameRate::new(24000, 1001).unwrap());
    s.path = dir.join("kept.aaf");
    splice_app::interchange::turnover(&project, None, &s).unwrap();
    assert!(!verbatim(&texts(&std::fs::read(&s.path).unwrap())));
}
