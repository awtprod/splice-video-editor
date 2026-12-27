//! A shortcuts file that cannot be read is told once at the start and kept as it is until new
//! shortcuts are applied; Apply tells when it could not save them.

mod common;

use common::gui::harness;
use egui_kittest::kittest::Queryable as _;
use splice_app::app::SpliceApp;
use splice_app::dialogs::Dialog;
use splice_app::keymap::Action;

fn app_with_keymap(name: &str, text: &str) -> (SpliceApp, std::path::PathBuf) {
    let dir = common::scratch(name);
    let config = dir.join("config");
    std::fs::create_dir_all(&config).unwrap();
    let file = config.join("keymap.txt");
    std::fs::write(&file, text).unwrap();
    (common::app(&dir), file)
}

#[test]
fn a_bad_keymap_file_is_told_once_and_kept() {
    let text = "play-pause = Space\nno-such-action = Q\n";
    let (app, file) = app_with_keymap("keymap-bad", text);
    let status = app.status.as_ref().expect("it says so at the start");
    assert!(status.error && status.text.contains("keyboard shortcuts could not be read"), "{}", status.text);
    assert!(status.text.contains("no-such-action"), "it says which line: {}", status.text);
    let told = matches!(&app.dialog, Some(Dialog::Error(t, _)) if t.contains("keyboard shortcuts"));
    assert!(told, "and in a dialog: {:?}", app.dialog.as_ref().map(std::mem::discriminant));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), text, "the file is left as it is");
    assert_eq!(app.keymap.keys_of(Action::ToggleRipple), "R", "the standard shortcuts are used meanwhile");
    // Leaving the application does not replace it either.
    let mut app = app;
    app.save_layout();
    app.save_prefs();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), text);
}

#[test]
fn a_good_or_missing_keymap_file_says_nothing() {
    let (app, _) = app_with_keymap("keymap-good", "toggle-ripple = Q\n");
    assert!(app.status.is_none() && app.dialog.is_none());
    let dir = common::scratch("keymap-none");
    let app = common::app(&dir);
    assert!(app.status.is_none() && app.dialog.is_none());
}

#[test]
fn apply_tells_when_the_shortcuts_could_not_be_saved() {
    let dir = common::scratch("keymap-unwritable");
    let app = common::app(&dir);
    // Where the file goes is a folder: the write cannot replace it.
    let file = dir.join("config").join("keymap.txt");
    std::fs::create_dir_all(&file).unwrap();
    let mut app = app;
    app.dialog = Some(Dialog::Keymap("toggle-ripple = Q\n".into(), None));
    let mut h = harness(app, None, [1200.0, 800.0]);
    h.step();
    h.step();
    h.get_by_label("Apply").click();
    h.step();
    h.step();
    let status = h.state().status.as_ref().expect("it says so");
    assert!(status.error && status.text.contains("could not be saved"), "{}", status.text);
    let Some(Dialog::Keymap(_, Some(why))) = &h.state().dialog else { panic!("the dialog stays, with the reason") };
    assert!(why.contains("could not be saved"), "{why}");
}
