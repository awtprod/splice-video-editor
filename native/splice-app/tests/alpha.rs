//! What alpha testers rely on around the editor: a crash leaves a report that the next launch
//! offers; Help → Report a bug… opens the logs folder and a pre-filled issue without sending
//! anything; failed operations are shown in a dialog with the reason; the file browser has places,
//! recent folders and each dialog's own last folder; a CinemaDNG folder imports as one sequence;
//! autosave every 30 s by default.

mod common;

use std::path::{Path, PathBuf};
use std::time::Duration;

use common::gui::{browser_listed, harness, shoot};
use egui_kittest::kittest::Queryable as _;
use splice_app::commands::Command;
use splice_app::dialogs::{Dialog, Purpose};

fn settle_modal(h: &mut egui_kittest::Harness<'_, splice_app::SpliceApp>) {
    // A new modal's first frames are sizing passes, not yet in the accessibility tree.
    for _ in 0..4 {
        h.step();
    }
}

fn copied(h: &egui_kittest::Harness<'_, splice_app::SpliceApp>) -> Option<String> {
    h.output().platform_output.commands.iter().find_map(|c| match c {
        egui::OutputCommand::CopyText(t) => Some(t.clone()),
        _ => None,
    })
}

/// The real program crashes (`--crash-test`, the same panic hook as any panic): it writes a
/// report and marks it; the next launch offers it once, opens its folder or copies it.
#[test]
fn a_crash_leaves_a_report_that_the_next_launch_offers_once() {
    let dir = common::scratch("alpha-crash");
    let logs = dir.join("logs");
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_splice-app"))
        .arg("--crash-test")
        .env("SPLICE_LOG_DIR", &logs)
        .output()
        .unwrap();
    assert!(!out.status.success(), "the crash test exits with the panic");
    let report = splice_app::crashlog::pending_report(&logs).expect("the crash report is marked for the next launch");
    let text = std::fs::read_to_string(&report).unwrap();
    for needle in [
        "Splice crash report",
        &format!("Version: {}", splice_app::about::build_info().line()),
        "Panic: crash test (--crash-test)",
        "Last command: CrashTest",
        "Backtrace:",
        "--crash-test: panicking now",
        "no project contents",
    ] {
        assert!(text.contains(needle), "{needle:?} in the report:\n{text}");
    }
    assert!(std::fs::read_to_string(logs.join("splice.log")).unwrap().contains("crash report"));

    let mut app = common::app(&dir);
    app.log_dir = logs.clone();
    app.record_opens = Some(Vec::new());
    app.offer_crash_report();
    let mut h = harness(app, None, [1400.0, 900.0]);
    settle_modal(&mut h);
    assert!(matches!(&h.state().dialog, Some(Dialog::Crashed(p, t)) if *p == report && *t == text));
    h.get_by_label("Splice closed unexpectedly");
    shoot(&mut h, "alpha-crash-offer");
    h.get_by_label("Copy report").click();
    h.step();
    assert_eq!(copied(&h).as_deref(), Some(text.as_str()), "the whole report is copied");
    h.get_by_label("Open the report folder").click();
    h.step();
    assert_eq!(h.state().record_opens.as_deref(), Some(&[logs.display().to_string()][..]));
    h.get_by_label("Close").click();
    h.step();
    h.step();
    assert!(h.state().dialog.is_none());
    // Offered once: the next launch does not offer it again, and the report stays.
    assert_eq!(splice_app::crashlog::pending_report(&logs), None);
    assert!(report.is_file());
    let mut again = common::app(&dir);
    again.log_dir = logs;
    again.offer_crash_report();
    assert!(again.dialog.is_none());
}

/// A report an older version wrote, naming folders, is shown and copied redacted.
#[test]
fn an_older_report_is_shown_redacted() {
    let dir = common::scratch("alpha-legacy");
    let logs = dir.join("logs");
    std::fs::create_dir_all(&logs).unwrap();
    std::fs::write(logs.join("crash-20261201000000-1.txt"), "old report: /vault/ReviewUser/SecretClient/Cut.splice\nffmpeg: file:///vault/SecretClient/ReviewCut.mov: No such file\n")
        .unwrap();
    std::fs::write(logs.join(splice_app::crashlog::PENDING), "crash-20261201000000-1.txt\n").unwrap();
    let mut app = common::app(&dir);
    app.log_dir = logs;
    app.offer_crash_report();
    let Some(Dialog::Crashed(_, text)) = &app.dialog else { panic!("the report is offered") };
    assert_eq!(text, "old report: Cut.splice\nffmpeg: ReviewCut.mov: No such file\n");
}

/// Help → Report a bug… opens the logs folder and a GitHub issue with the details filled in.
#[test]
fn report_a_bug_opens_the_logs_folder_and_a_prefilled_issue() {
    let dir = common::scratch("alpha-bug");
    let mut app = common::app(&dir);
    app.record_opens = Some(Vec::new());
    let logs = app.log_dir.clone();
    assert!(logs.starts_with(&dir), "tests keep their logs in their own folder: {}", logs.display());
    let mut h = harness(app, None, [1400.0, 900.0]);
    h.get_by_label("Help").click();
    h.step();
    h.step();
    shoot(&mut h, "alpha-help-menu");
    h.get_by_label("Report a bug…").click();
    h.step();
    let opened = h.state().record_opens.clone().unwrap();
    assert_eq!(opened.len(), 2, "{opened:?}");
    assert_eq!(opened[0], logs.display().to_string());
    assert!(logs.is_dir(), "the folder is made if missing");
    assert!(opened[1].starts_with(splice_app::crashlog::ISSUES_URL), "{}", opened[1]);
    // The address carries nothing about this machine; the details are on the clipboard.
    assert!(!opened[1].contains(env!("CARGO_PKG_VERSION")), "nothing about this machine is sent: {}", opened[1]);
    let details = copied(&h).expect("the details are copied for the person to paste");
    assert!(details.contains(&splice_app::about::build_info().line()), "{details}");
    // About lists where the logs are, and copies it with the details.
    h.get_by_label("Help").click();
    h.step();
    h.step();
    h.get_by_label("About Splice").click();
    settle_modal(&mut h);
    h.get_by_label(&logs.display().to_string());
    h.get_by_label("Copy details").click();
    h.step();
    let details = copied(&h).unwrap();
    assert!(details.contains("Logs and crash reports") && details.contains("System"), "{details}");
}

/// A refused project open (a truncated file) is a dialog with the reason, not only a status
/// line; so is one given at launch. An edit's refusal stays in the status bar.
#[test]
fn a_failed_open_is_a_dialog_with_the_reason() {
    let dir = common::scratch("alpha-error");
    let bad = dir.join("cut.splice");
    std::fs::write(&bad, b"{\"format\": \"splice-project\", \"proj").unwrap();
    let mut h = harness(common::app(&dir), None, [1400.0, 900.0]);
    h.state_mut().pending.push(Command::Open(bad.clone()));
    h.step();
    settle_modal(&mut h);
    let (title, reason) = match &h.state().dialog {
        Some(Dialog::Error(t, r)) => (t.clone(), r.clone()),
        other => panic!("an error dialog, not {}", if other.is_some() { "another dialog" } else { "none" }),
    };
    assert_eq!(title, "Could not open the project");
    assert!(reason.contains(&bad.display().to_string()), "{reason}");
    h.get_by_label(&title);
    shoot(&mut h, "alpha-open-error");
    h.get_by_label("OK").click();
    h.step();
    h.step();
    assert!(h.state().dialog.is_none());
    assert!(h.state().status.as_ref().is_some_and(|s| s.error), "the status bar says it too");

    // Two failures at once: the second waits for the first to be read.
    let other = dir.join("missing.splice");
    h.state_mut().pending.push(Command::Open(bad.clone()));
    h.state_mut().pending.push(Command::Open(other.clone()));
    h.step();
    settle_modal(&mut h);
    assert!(matches!(&h.state().dialog, Some(Dialog::Error(_, r)) if r.contains("cut.splice")));
    h.get_by_label("OK").click();
    h.step();
    settle_modal(&mut h);
    assert!(
        matches!(&h.state().dialog, Some(Dialog::Error(_, r)) if r.contains("missing.splice")),
        "the second failure follows"
    );
    h.get_by_label("OK").click();
    h.step();
    h.step();
    assert!(h.state().dialog.is_none());

    // A very long reason (a batch import, every file failing) in a small window: it scrolls
    // and OK stays on screen.
    let mut small = harness(common::app(&dir), None, [1024.0, 700.0]);
    let long: Vec<String> = (0..100).map(|i| format!("/media/card/clip-{i:03}.mov: not a media file")).collect();
    small.state_mut().show_error("Some media could not be imported", long.join("\n"));
    settle_modal(&mut small);
    let ok = small.get_by_label("OK").rect();
    assert!(ok.max.y <= 700.0, "OK is on screen: {ok:?}");
    shoot(&mut small, "alpha-long-error");
    small.get_by_label("OK").click();
    small.step();
    small.step();
    assert!(small.state().dialog.is_none());

    // An edit refused: the status bar only.
    h.state_mut().pending.push(Command::RenameMedia(splice_model::MediaId::from("none"), "x".into()));
    h.step();
    h.step();
    assert!(h.state().dialog.is_none(), "an edit refusal is not a dialog");

    // Given at launch.
    let app = splice_app::SpliceApp::new(
        splice_app::Startup {
            project: Some(bad),
            config_dir: Some(dir.join("config2")),
            no_recovery: true,
            audio: Some(splice_app::sound::null_opener(48_000, 2)),
            log_dir: None,
            alone: None,
        },
        None,
    );
    assert!(matches!(&app.dialog, Some(Dialog::Error(t, _)) if t == "Could not open the project"));
}

/// The browser lists places (home and the volumes) and recent folders; each kind of browser
/// opens where it was last.
#[test]
fn the_file_browser_has_places_recent_folders_and_each_dialogs_own_folder() {
    let dir = common::scratch("alpha-browser");
    let cards = dir.join("cards");
    let music = dir.join("music");
    std::fs::create_dir_all(cards.join("A001")).unwrap();
    std::fs::create_dir_all(&music).unwrap();
    let m = common::media(&dir);
    std::fs::copy(&m.tone, music.join("tone.wav")).unwrap();
    let mut app = common::app(&dir);
    app.prefs.recent_folders = vec![music.clone(), cards.clone(), dir.join("gone")];
    app.prefs.last_folders.insert("import".into(), dir.clone());
    app.open_file_dialog(Purpose::Import);
    let mut h = harness(app, None, [1400.0, 900.0]);
    settle_modal(&mut h);
    browser_listed(&mut h);
    {
        let Some(Dialog::File(b)) = &h.state().dialog else { panic!("the browser is open") };
        assert!(b.places.iter().any(|p| p.label == "Home"), "{:?}", b.places);
        assert_eq!(b.dir, dir, "it opens where Import was last");
        assert_eq!(b.recent, [music.clone(), cards.clone()], "folders that are gone are not offered");
    }
    // This machine's places stand in for a tester's (the screenshot shows no real folders).
    if let Some(Dialog::File(b)) = h.state_mut().dialog.as_mut() {
        b.places = vec![
            splice_app::places::Place { label: "Home".into(), path: dir.clone() },
            splice_app::places::Place { label: "Videos".into(), path: dir.join("Videos") },
            splice_app::places::Place { label: "Computer (/)".into(), path: "/".into() },
            splice_app::places::Place { label: "CARD_A".into(), path: cards.clone() },
        ];
    }
    settle_modal(&mut h);
    h.get_by_label("Places");
    h.get_by_label("Recent folders");
    shoot(&mut h, "alpha-file-browser");
    // A place, one click.
    h.get_by_label("CARD_A").click();
    h.step();
    browser_listed(&mut h);
    let Some(Dialog::File(b)) = &h.state().dialog else { panic!("the browser is open") };
    assert_eq!(b.dir, cards);
    // A recent folder, one click.
    h.get_by_label("music").click();
    h.step();
    browser_listed(&mut h);
    let Some(Dialog::File(b)) = &h.state().dialog else { panic!("the browser is open") };
    assert_eq!(b.dir, music);
    h.get_by_label("tone.wav").click();
    h.step();
    h.get_by_label("Import").click();
    h.step();
    h.step();
    assert!(h.state().dialog.is_none());
    let prefs = splice_app::prefs::Prefs::load(&h.state().config_dir);
    assert_eq!(prefs.last_folders.get("import"), Some(&music), "saved at once");
    assert_eq!(prefs.recent_folders.first(), Some(&music));

    // A folder browser chooses the card folder; each kind opens in its own last folder.
    h.state_mut().open_file_dialog(Purpose::ImportFolder);
    settle_modal(&mut h);
    browser_listed(&mut h);
    h.get_by_label("cards").click();
    h.step();
    browser_listed(&mut h);
    h.get_by_label("Import this folder").click();
    h.step();
    h.step();
    h.state_mut().open_file_dialog(Purpose::Import);
    browser_listed(&mut h);
    let Some(Dialog::File(b)) = &h.state().dialog else { panic!() };
    assert_eq!(b.dir, music, "Import opens where Import was");
    h.state_mut().dialog = None;
    h.state_mut().open_file_dialog(Purpose::ImportFolder);
    browser_listed(&mut h);
    let Some(Dialog::File(b)) = &h.state().dialog else { panic!() };
    assert_eq!(b.dir, cards, "Import folder opens where it was");
    assert_eq!(h.state().prefs.recent_folders.first(), Some(&cards), "the chosen folder is the recent one");

    // A small window: the browser still fits, and Esc leaves it.
    let mut small = common::app(&dir);
    small.prefs.last_folders.insert("import".into(), dir.clone());
    small.prefs.recent_folders = vec![music.clone(), cards.clone()];
    small.open_file_dialog(Purpose::Import);
    let mut h = harness(small, None, [1024.0, 700.0]);
    browser_listed(&mut h);
    if let Some(Dialog::File(b)) = h.state_mut().dialog.as_mut() {
        b.places = vec![
            splice_app::places::Place { label: "Home".into(), path: dir.clone() },
            splice_app::places::Place { label: "C:".into(), path: "C:\\".into() },
            splice_app::places::Place { label: "D:".into(), path: "D:\\".into() },
        ];
    }
    settle_modal(&mut h);
    shoot(&mut h, "alpha-file-browser-small");
    h.get_by_label("Cancel").click();
    h.step();
    h.step();
    assert!(h.state().dialog.is_none());
}

/// File → Open project lists Resolve and Premiere projects and timelines beside Splice's own,
/// and a folder in a Resolve library is offered as the project it is; choosing one reads it and
/// offers its timelines. Files of other kinds are counted, and listed dimmed on request.
#[test]
fn open_project_finds_and_opens_resolve_projects() {
    let scratch = common::scratch("alpha-open-resolve");
    let dir = scratch.join("projects");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("../splice-nleprojects/tests/data");
    std::fs::copy(data.join("sample.drp"), dir.join("sample.drp")).unwrap();
    let show = dir.join("Resolve Projects").join("My Show");
    std::fs::create_dir_all(&show).unwrap();
    std::fs::copy(data.join("sample-library.db"), show.join("Project.db")).unwrap();
    std::fs::create_dir_all(dir.join("Resolve Projects").join("Not a project")).unwrap();
    std::fs::write(dir.join("notes.txt"), "not a project").unwrap();
    let mut d = splice_app::document::Document::new("Mine", 1280, 720, splice_model::FrameRate::whole(25).unwrap());
    d.save(Some(&dir.join("edit.splice"))).unwrap();
    let mut app = common::app(&scratch);
    app.prefs.last_folders.insert("open".into(), dir.clone());
    app.open_file_dialog(Purpose::Open);
    let mut h = harness(app, None, [1400.0, 900.0]);
    settle_modal(&mut h);
    browser_listed(&mut h);
    {
        let Some(Dialog::File(b)) = h.state_mut().dialog.as_mut() else { panic!("the browser is open") };
        let shown: Vec<String> = b.visible().iter().map(|&i| b.entries[i].name.clone()).collect();
        assert_eq!(shown, ["Resolve Projects", "edit.splice", "sample.drp"], "folders first, then what Open takes");
        assert_eq!(b.hidden(), 1, "notes.txt is counted, not listed");
        b.show_all = true;
        let shown: Vec<String> = b.visible().iter().map(|&i| b.entries[i].name.clone()).collect();
        assert!(shown.contains(&"notes.txt".to_string()), "{shown:?}");
        let notes = b.entries.iter().find(|e| e.name == "notes.txt").unwrap();
        assert!(!notes.usable, "listed on request, but it cannot be chosen");
        b.show_all = false;
        b.filter = "DRP".into();
        let shown: Vec<String> = b.visible().iter().map(|&i| b.entries[i].name.clone()).collect();
        assert_eq!(shown, ["sample.drp"], "the filter ignores case");
        b.filter.clear();
    }
    settle_modal(&mut h);
    shoot(&mut h, "alpha-open-resolve");
    // A .drp: chosen in Open project, read, its timelines offered.
    h.get_by_label("sample.drp").click();
    h.step();
    h.get_by_label("Open").click();
    h.step();
    h.state_mut().wait_background(Duration::from_secs(120));
    h.step();
    h.step();
    let Some(Dialog::ForeignPick(found, _)) = &h.state().dialog else {
        panic!("its timelines are offered: {:?}", h.state().errors)
    };
    assert_eq!(found.kind, splice_app::interchange::Kind::Resolve);
    assert!(!found.sequences.is_empty());
    h.state_mut().dialog = None;
    h.state_mut().open_settled = None;

    // A library project: the folder holding Project.db is offered as the project.
    h.state_mut().open_file_dialog(Purpose::Open);
    settle_modal(&mut h);
    browser_listed(&mut h);
    h.get_by_label("Resolve Projects").click();
    h.step();
    h.get_by_label("Open").click();
    h.step();
    browser_listed(&mut h);
    {
        let Some(Dialog::File(b)) = &h.state().dialog else { panic!("the browser is open") };
        assert_eq!(b.dir, dir.join("Resolve Projects"), "Open on a folder goes into it");
        let mine = b.entries.iter().find(|e| e.name == "My Show").unwrap();
        assert_eq!(mine.opens.as_deref(), Some(show.join("Project.db").as_path()));
        assert_eq!(mine.kind, "Resolve library project");
        assert!(b.entries.iter().find(|e| e.name == "Not a project").unwrap().opens.is_none());
    }
    h.get_by_label("My Show").click();
    h.step();
    h.get_by_label("Open").click();
    h.step();
    h.state_mut().wait_background(Duration::from_secs(120));
    h.step();
    h.step();
    let Some(Dialog::ForeignPick(found, _)) = &h.state().dialog else {
        panic!("the library project's timelines are offered: {:?}", h.state().errors)
    };
    assert_eq!(found.path, show.join("Project.db"));
    assert!(!found.sequences.is_empty());
}

/// The interface keeps its dark palette when the system is set to light mode (egui follows the
/// system theme unless one is fixed, and showed its stock light look).
#[test]
fn the_theme_stays_dark_on_a_light_system() {
    let ctx = egui::Context::default();
    splice_app::theme::apply(&ctx);
    let input = egui::RawInput { system_theme: Some(egui::Theme::Light), ..Default::default() };
    let mut out = ctx.run_ui(input, |_| {});
    out.textures_delta.clear();
    assert_eq!(ctx.theme(), egui::Theme::Dark);
    assert_eq!(ctx.global_style().visuals.panel_fill, splice_app::theme::PANEL);
    assert_eq!(ctx.global_style().visuals.selection.bg_fill, splice_app::theme::ACCENT_DARK);
}

/// A CinemaDNG folder is one sequence item (it was one per frame), its sound beside it.
#[test]
fn a_cinemadng_folder_imports_as_one_sequence() {
    let dir = common::scratch("alpha-dng");
    let card = dir.join("A001");
    let _ = std::fs::remove_dir_all(&card);
    let frames =
        splice_raw::fixtures::write_sequence(&card, "A001_C001_", 8, &splice_raw::fixtures::DngSpec::default())
            .unwrap();
    let mut app = common::app(&dir);
    app.run(Command::ImportFolder(card.clone())).unwrap();
    common::settle(&mut app);
    std::thread::sleep(Duration::from_millis(200));
    common::settle(&mut app);
    common::wait_probes(&mut app);
    let media = &app.doc.project().media;
    let names: Vec<&str> = media.iter().map(|m| m.name.as_str()).collect();
    assert_eq!(media.len(), 1, "one item for the sequence: {names:?}");
    let path: PathBuf = media[0].path.as_deref().map(PathBuf::from).unwrap_or_default();
    assert_eq!(path.file_name(), frames[0].file_name(), "the first frame stands for it");
    assert!(media[0].duration > splice_model::Time::ZERO, "the whole sequence's duration");
    let _ = Path::new(&card);
}

/// Autosave runs every 30 s unless the person sets otherwise (a preference).
#[test]
fn autosave_defaults_to_thirty_seconds_and_is_a_preference() {
    assert_eq!(splice_app::prefs::Prefs::default().autosave_seconds, 30);
    let dir = common::scratch("alpha-autosave");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("preferences.json"), "{\"snapping\": false}").unwrap();
    assert_eq!(splice_app::prefs::Prefs::load(&dir).autosave_seconds, 30, "a file without it gets the default");
    std::fs::write(dir.join("preferences.json"), "{\"autosaveSeconds\": 120}").unwrap();
    assert_eq!(splice_app::prefs::Prefs::load(&dir).autosave_seconds, 120, "a chosen interval is kept");
}
