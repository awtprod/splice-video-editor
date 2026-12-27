//! Relinking reaches the copies of an item that nested sequences hold (and, with a nest open,
//! the sequences around it): the folder search finds items that are offline only inside a nest,
//! and the file read after a relink answers for every copy. Copies that name another file stay.

mod common;

use std::path::Path;

use splice_app::app::SpliceApp;
use splice_app::commands::Command;
use splice_model::{MediaId, Project};
use splice_testmedia as tm;

fn clip(path: &Path) {
    let name = path.to_string_lossy().into_owned();
    tm::ffmpeg(&["-f", "lavfi", "-i", "color=c=0x666666:s=320x180:r=24:d=1", "-c:v", "libx264", &name]);
}

/// Where each copy of item `id` points, from the main sequence inwards.
fn srcs(p: &Project, id: &str) -> Vec<String> {
    let mut out = Vec::new();
    for m in &p.media {
        if m.id.as_str() == id {
            out.push(m.src.clone());
        }
        if let Some(n) = m.nested_project.as_deref() {
            out.extend(srcs(n, id));
        }
    }
    out
}

fn open(dir: &Path) -> SpliceApp {
    let item =
        |id: &str, src: &str| serde_json::json!({"id": id, "name": id, "src": src, "type": "video", "duration": 1});
    let mut nest = serde_json::json!({"id": "n", "name": "N", "src": "", "type": "video", "duration": 1,
        "nestedSequence": "seq"});
    nest["nestedProject"] = serde_json::json!({"name": "N", "width": 320, "height": 180, "fps": 24,
        "media": [item("m", "lost/m.mp4"), item("only", "lost/only.mp4"), item("x", "lost/x.mp4")],
        "clips": []});
    let project = serde_json::json!({"name": "p", "width": 320, "height": 180, "fps": 24,
        "media": [item("m", "lost/m.mp4"), item("x", "lost/other.mp4"), nest], "clips": []});
    let file = dir.join("p.json");
    std::fs::write(&file, project.to_string()).unwrap();
    let mut app = common::app(dir);
    app.run(Command::Open(file)).unwrap();
    common::settle(&mut app);
    app
}

/// "Relink from folder" finds an item that is offline only inside a nest, and every copy of the
/// items it relinks follows, in the one undo step.
#[test]
fn a_folder_relink_reaches_the_items_inside_nests() {
    let dir = common::scratch("relink-folder-nests");
    let found = dir.join("found");
    std::fs::create_dir(&found).unwrap();
    for name in ["m.mp4", "only.mp4"] {
        clip(&found.join(name));
    }
    let mut app = open(&dir);
    let before = app.doc.project().clone();
    app.run(Command::RelinkFolder(found.clone())).unwrap();
    common::settle(&mut app);
    let at = |name: &str| found.join(name).to_string_lossy().into_owned();
    let p = app.doc.project().project();
    assert_eq!(srcs(p, "m"), [at("m.mp4"), at("m.mp4")], "the pool's item and the nest's copy");
    assert_eq!(srcs(p, "only"), [at("only.mp4")], "an item only the nest holds");
    assert_eq!(srcs(p, "x"), ["lost/other.mp4", "lost/x.mp4"].map(String::from), "files that were not found stay");
    assert!(app.status.as_ref().unwrap().text.contains("Relinked 2 items"), "{:?}", app.status);
    // One step for each item relinked.
    for _ in 0..2 {
        app.run(Command::Action(splice_app::keymap::Action::Undo)).unwrap();
    }
    assert_eq!(srcs(app.doc.project().project(), "m"), srcs(before.project(), "m"));
    assert_eq!(srcs(app.doc.project().project(), "only"), srcs(before.project(), "only"));
}

/// Relinked with a nest open, the copies in the sequence around it follow; a copy that names
/// another file does not; the file's colour is read for the copies.
#[test]
fn a_relink_inside_a_nest_reaches_the_sequence_around_it() {
    let dir = common::scratch("relink-open-nest");
    let found = dir.join("found");
    std::fs::create_dir(&found).unwrap();
    clip(&found.join("m.mp4"));
    clip(&found.join("x.mp4"));
    let mut app = open(&dir);
    app.run(Command::EnterNest(MediaId::from("n"))).unwrap();
    app.run(Command::Relink("m".into(), found.join("m.mp4"))).unwrap();
    app.run(Command::Relink("x".into(), found.join("x.mp4"))).unwrap();
    common::wait_probes(&mut app);
    let at = |name: &str| found.join(name).to_string_lossy().into_owned();
    // What would be saved now has them.
    let whole = app.doc.root_project().unwrap();
    assert_eq!(srcs(whole.project(), "m"), [at("m.mp4"), at("m.mp4")], "the pool's copy and the one in the nest");
    assert_eq!(srcs(whole.project(), "x"), ["lost/other.mp4".to_string(), at("x.mp4")], "another file stays");
    app.run(Command::ExitNest(0)).unwrap();
    let p = app.doc.project().project();
    assert_eq!(srcs(p, "m"), [at("m.mp4"), at("m.mp4")]);
    assert_eq!(srcs(p, "x"), ["lost/other.mp4".to_string(), at("x.mp4")]);
}

/// A relink made and undone inside a nest is undone everywhere; one kept is one step outside.
#[test]
fn a_relink_undone_inside_a_nest_leaves_nothing_outside() {
    let dir = common::scratch("relink-nest-undo");
    clip(&dir.join("m.mp4"));
    let mut app = open(&dir);
    let before = srcs(app.doc.project().project(), "m");
    app.run(Command::EnterNest(MediaId::from("n"))).unwrap();
    app.run(Command::Relink("m".into(), dir.join("m.mp4"))).unwrap();
    common::wait_probes(&mut app);
    app.run(Command::Action(splice_app::keymap::Action::Undo)).unwrap();
    app.run(Command::ExitNest(0)).unwrap();
    assert_eq!(srcs(app.doc.project().project(), "m"), before);

    app.run(Command::EnterNest(MediaId::from("n"))).unwrap();
    app.run(Command::Relink("m".into(), dir.join("m.mp4"))).unwrap();
    app.run(Command::ExitNest(0)).unwrap();
    common::wait_probes(&mut app);
    assert_ne!(srcs(app.doc.project().project(), "m"), before);
    app.run(Command::Action(splice_app::keymap::Action::Undo)).unwrap();
    assert_eq!(srcs(app.doc.project().project(), "m"), before);
}
