//! Help → About and Help → Licences through the menus: the version, the settings and recovery
//! folders, and the licence files read from a packaged `licenses` folder (SPLICE_LICENSES_DIR;
//! in its own test binary because the variable is process-wide).

mod common;

use common::gui::{harness, shoot};

use egui_kittest::kittest::Queryable as _;
use splice_app::dialogs::Dialog;

#[test]
fn about_shows_version_and_folders_and_licences_lists_the_packaged_files() {
    let dir = common::scratch("about");
    let licences = dir.join("licenses");
    std::fs::create_dir_all(licences.join("ffmpeg")).unwrap();
    std::fs::write(licences.join("README.txt"), "Licences and notices for Splice\n").unwrap();
    std::fs::write(licences.join("SPLICE-LICENSE.txt"), "PLACEHOLDER\n").unwrap();
    std::fs::write(licences.join("ffmpeg/COPYING.LGPLv2.1"), "GNU LESSER GENERAL PUBLIC LICENSE\n").unwrap();
    // SAFETY: set before the application starts and read only by it; nothing else in this test
    // binary touches the environment.
    unsafe { std::env::set_var("SPLICE_LICENSES_DIR", &licences) };

    let app = common::app(&dir);
    let config = app.config_dir.clone();
    let mut h = harness(app, None, [1400.0, 900.0]);

    h.get_by_label("Help").click();
    h.step();
    h.step();
    h.get_by_label("About Splice").click();
    h.step();
    h.step();
    assert!(matches!(h.state().dialog, Some(Dialog::About)));
    // A new modal sizes itself over its first frames (wider rows take one more).
    for _ in 0..4 {
        h.step();
    }
    let version = splice_app::about::build_info().line();
    assert!(version.starts_with(env!("CARGO_PKG_VERSION")));
    h.get_by_label(&version);
    h.get_by_label(&config.display().to_string());
    h.get_by_label(&config.join("autosave").display().to_string());
    h.get_by_label(&config.join("logs").display().to_string());
    h.get_by_label(&licences.display().to_string());
    shoot(&mut h, "about");

    h.get_by_label("Licences…").click();
    h.step();
    h.step();
    let Some(Dialog::Licences(v)) = &h.state().dialog else { panic!("the licences dialog is up") };
    let names: Vec<_> = v.files.iter().map(|f| f.name.clone()).collect();
    assert_eq!(names, ["README.txt", "SPLICE-LICENSE.txt", "ffmpeg/COPYING.LGPLv2.1"]);
    // A new modal's first frames are sizing passes, not yet in the accessibility tree.
    for _ in 0..4 {
        h.step();
    }
    h.get_by_label("ffmpeg/COPYING.LGPLv2.1").click();
    h.step();
    h.step();
    h.get_by_label("GNU LESSER GENERAL PUBLIC LICENSE");
    shoot(&mut h, "licences");
    h.get_by_label("Close").click();
    h.step();
    h.step();
    assert!(h.state().dialog.is_none());
}
