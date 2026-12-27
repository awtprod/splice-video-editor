//! Media added in the editor reaches a Premiere project saved back (the desktop takes a media
//! item's own file path as the file), and a relink of media Premiere has is refused by name;
//! and a project opened from a `.drp` is checked and saved to a Resolve library from the copy
//! kept when it was opened.

mod common;

use std::path::{Path, PathBuf};
use std::time::Duration;

use splice_app::app::SpliceApp;
use splice_app::commands::Command;
use splice_model::edit::ops::PlaceMode;

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures").join(name)
}

/// A 2 s 720p H.264 movie at 23.976 fps in `folder` (made by the shared helper, then copied).
fn movie_in(folder: &Path, name: &str, work: &Path) -> PathBuf {
    let made = common::media(work).h264;
    std::fs::create_dir_all(folder).unwrap();
    let to = folder.join(name);
    std::fs::copy(made, &to).unwrap();
    to
}

/// The application with Premiere project `fixture` (copied to `dir`) open on sequence `index`.
fn opened(dir: &Path, fixture_name: &str, index: i64) -> (SpliceApp, PathBuf) {
    let prproj = dir.join(fixture_name);
    std::fs::copy(fixture(fixture_name), &prproj).unwrap();
    let mut app = common::app(dir);
    app.run(Command::OpenForeign(prproj.clone(), index)).unwrap();
    app.wait_background(Duration::from_secs(120));
    assert!(app.doc.foreign.is_some(), "opened from Premiere");
    app.dialog = None;
    (app, prproj)
}

fn save_and_wait(app: &mut SpliceApp) -> Option<(String, bool)> {
    app.save_premiere_now().unwrap();
    app.wait_background(Duration::from_secs(120));
    app.status.as_ref().map(|s| (s.text.clone(), s.error))
}

fn same_file(a: &str, b: &Path) -> bool {
    std::fs::canonicalize(a).ok() == std::fs::canonicalize(b).ok()
}

/// Imports `file` and places it at the end of the picture track.
fn place(app: &mut SpliceApp, file: &Path) {
    app.run(Command::Import(vec![file.to_path_buf()])).unwrap();
    common::wait_probes(app);
    let id = common::media_id(app, file);
    app.run(Command::OpenSource(id)).unwrap();
    app.run(Command::Place(PlaceMode::Append)).unwrap();
}

#[test]
fn a_movie_added_in_the_editor_is_in_the_premiere_project_saved_back() {
    let work = common::scratch("pm-added");
    // Folders whose names hold what a URL would take for something else.
    for (n, folder) in [
        "plain",
        "with spaces",
        "pct %41 x",
        "hash # tag",
        "ünïcödé 日本",
        if cfg!(windows) { "a%2Fb q" } else { "a%2Fb ?q" },
    ]
    .iter()
    .enumerate()
    {
        let dir = work.join(format!("case{n}"));
        std::fs::create_dir_all(&dir).unwrap();
        let (mut app, prproj) = opened(&dir, "13_track_mute.prproj", 1);
        let before = app.doc.project().clips.len();
        let file = movie_in(&dir.join(folder), "new clip 100%.mp4", &work);
        place(&mut app, &file);
        assert_eq!(app.doc.project().clips.len(), before + 1, "{folder}: placed");
        let status = save_and_wait(&mut app);
        assert!(status.as_ref().is_some_and(|s| !s.1), "{folder}: saved back: {status:?}");
        let again = splice_app::interchange::open(&prproj, 1, None).unwrap().project;
        let item = again
            .media
            .iter()
            .find(|m| m.path.as_deref().is_some_and(|p| same_file(p, &file)))
            .unwrap_or_else(|| panic!("{folder}: the file is in the project: {:?}", again.media));
        assert!(again.clips.iter().any(|c| c.media_id.as_ref() == Some(&item.id)), "{folder}: the clip is placed");
        assert_eq!(again.clips.len(), before + 1, "{folder}");
        // The project holds the path as it is (never as a URL), and beside nothing new: only the
        // project, its copy before the save, and what was there.
        let mut names: Vec<String> =
            std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        names.retain(|n| !n.starts_with("config") && n != *folder);
        names.sort();
        assert_eq!(names.len(), 2, "{folder}: {names:?}");
        assert!(names.iter().all(|n| n.ends_with(".prproj")), "{folder}: {names:?}");
    }
}

#[test]
fn a_clip_whose_file_is_missing_is_refused_by_name() {
    let work = common::scratch("pm-missing");
    let (mut app, prproj) = opened(&work, "13_track_mute.prproj", 1);
    let file = movie_in(&work.join("gone soon"), "vanishing.mp4", &work);
    place(&mut app, &file);
    std::fs::remove_file(&file).unwrap();
    let before = std::fs::read(&prproj).unwrap();
    let project = app.doc.root_project().unwrap();
    let e = splice_app::interchange::save_premiere_in(&project, &prproj, 1, None).unwrap_err();
    assert!(e.contains("vanishing.mp4") && e.contains("is missing"), "{e}");
    assert_eq!(std::fs::read(&prproj).unwrap(), before, "nothing was written");
    // A sound file (not a movie) is named, too.
    let (mut app, prproj) = opened(&work, "13_track_mute.prproj", 1);
    let tone = common::media(&work).tone;
    app.run(Command::Import(vec![tone.clone()])).unwrap();
    common::wait_probes(&mut app);
    let id = common::media_id(&app, &tone);
    app.run(Command::OpenSource(id)).unwrap();
    app.run(Command::Place(PlaceMode::Append)).unwrap();
    let project = app.doc.root_project().unwrap();
    let e = splice_app::interchange::save_premiere_in(&project, &prproj, 1, None).unwrap_err();
    assert!(e.contains("tone.wav") && e.contains(".wav"), "{e}");
}

#[test]
fn media_relinked_to_another_file_is_refused_by_name() {
    let work = common::scratch("pm-relink");
    let other = movie_in(&work.join("elsewhere"), "other.mp4", &work);
    // The media of a clip, and media no clip uses: both are refused, each by its name.
    for (name, index, unused) in [("13_track_mute.prproj", 0, false), ("68_rate_override.prproj", 0, true)] {
        let (mut app, prproj) = opened(&work, name, index);
        let project = app.doc.project().clone();
        let used: Vec<_> = project.clips.iter().filter_map(|c| c.media_id.clone()).collect();
        let item = project
            .media
            .iter()
            .find(|m| m.path.is_some() && used.contains(&m.id) != unused)
            .unwrap_or_else(|| panic!("{name}: media {:?} {:?}", project.media, used))
            .clone();
        let before = std::fs::read(&prproj).unwrap();
        // Saved as it came, though its files are offline here.
        let status = save_and_wait(&mut app);
        assert!(status.as_ref().is_some_and(|s| !s.1), "{name}: untouched: {status:?}");
        std::fs::write(&prproj, &before).unwrap();
        app.run(Command::Relink(item.id.clone(), other.clone())).unwrap();
        common::settle(&mut app);
        let project = app.doc.root_project().unwrap();
        let moved = project.media.iter().find(|m| m.id == item.id).unwrap();
        assert!(same_file(&moved.src, &other), "{name}: relinked: {moved:?}");
        let e = splice_app::interchange::save_premiere_in(&project, &prproj, index, None).unwrap_err();
        assert!(e.contains(&item.name) || e.contains("another"), "{name}: {e}");
        assert!(!e.contains("uploaded file"), "{name}: {e}");
        assert_eq!(std::fs::read(&prproj).unwrap(), before, "{name}: nothing was written");
        println!("{name}: {e}");
    }
}

/// The reference's synthetic Resolve library (Python 3 and FFmpeg), or `None` (skipped unless
/// the fixtures are required).
fn resolve_library(dir: &Path) -> Option<serde_json::Value> {
    let out = std::process::Command::new(if cfg!(windows) { "python" } else { "python3" })
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/resolve_fixtures.py"))
        .arg("show")
        .arg(dir.join("library"))
        .arg(dir.join("media"))
        .output();
    match out {
        Ok(o) if o.status.success() => Some(serde_json::from_slice(&o.stdout).unwrap()),
        other => {
            assert!(
                std::env::var_os("SPLICE_REQUIRE_FIXTURES").is_none(),
                "the Resolve fixture could not be made: {other:?}"
            );
            eprintln!("skipped: the Resolve fixture needs Python 3 and FFmpeg");
            None
        }
    }
}

fn sha_of(drp: &Path) -> String {
    let v = splice_nleprojects::cli::open_any(drp, &Default::default()).unwrap();
    v["resolveSource"]["sha256"].as_str().unwrap().to_string()
}

/// A project opened from a `.drp` keeps a private copy of it (as a library's Project.db is
/// kept), and can then be checked and saved to a Resolve library with the unproven changes
/// allowed; without that, the refusal says what to tick. Only the repo's synthetic library.
#[test]
fn a_project_opened_from_a_drp_is_checked_and_saved_to_a_resolve_library() {
    use splice_app::dialogs::Dialog;
    use splice_app::timeline_io::ResolveSave;
    let dir = common::scratch("pm-drp");
    let Some(made) = resolve_library(&dir) else { return };
    let drp = PathBuf::from(made["drp"].as_str().unwrap());
    let library = dir.join("library");
    let mut app = common::app(&dir);
    app.run(Command::OpenForeign(drp.clone(), 0)).unwrap();
    app.wait_background(Duration::from_secs(120));
    assert!(app.doc.foreign.is_some(), "opened");
    app.dialog = None;
    // The copy: named by the sha the project carries, the user's alone, the bytes opened.
    let sha = sha_of(&drp);
    let kept = splice_app::interchange::kept_drp(&app.resolve_originals(), &sha).unwrap();
    assert_eq!(std::fs::read(&kept).unwrap(), std::fs::read(&drp).unwrap());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&kept).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(std::fs::metadata(kept.parent().unwrap()).unwrap().permissions().mode() & 0o777, 0o700);
    }
    // It is bounded as the others are: pruned when nothing refers to it any more.
    let pruned = splice_app::kept::prune(
        &app.resolve_originals(),
        &Default::default(),
        false,
        std::time::SystemTime::now() + Duration::from_secs(90 * 86_400),
        Duration::from_secs(30 * 86_400),
        u64::MAX,
    );
    assert_eq!(pruned.removed, vec![kept.clone()], "an old copy no project refers to goes");
    app.run(Command::OpenForeign(drp.clone(), 0)).unwrap();
    app.wait_background(Duration::from_secs(120));
    app.dialog = None;
    assert!(kept.is_file(), "kept again when opened again");

    let mut s = ResolveSave { library: library.display().to_string(), name: "From drp".into(), ..Default::default() };
    // Without the tick: in words, naming what to tick.
    let e = app.resolve_request(&s, false).unwrap_err();
    assert!(e.contains("Allow changes not yet proven against Resolve") && !e.contains("on the server"), "{e}");
    s.allow_unproven = true;
    app.dialog = Some(Dialog::ResolveSave(Box::new(s.clone())));
    app.start_resolve_save(&s, false).unwrap();
    app.wait_background(Duration::from_secs(120));
    let checked = match &app.dialog {
        Some(Dialog::ResolveSave(d)) => (**d).clone(),
        _ => panic!("the dialog stays"),
    };
    let report = checked.checked.clone().expect("checked").1.unwrap_or_else(|e| panic!("the check was refused: {e}"));
    assert_eq!(report["written"], serde_json::json!(false));
    app.start_resolve_save(&checked, true).unwrap();
    app.wait_background(Duration::from_secs(120));
    let saved = match &app.dialog {
        Some(Dialog::ResolveSave(d)) => d.saved.clone().expect("saved"),
        _ => panic!("the dialog stays"),
    };
    let report = saved.unwrap_or_else(|e| panic!("the save was refused: {e}"));
    assert_eq!(report["written"], serde_json::json!(true));
    let path = PathBuf::from(report["project"]["path"].as_str().unwrap());
    assert!(path.ends_with("From drp/Project.db") && path.is_file(), "{path:?}");

    // A copy that is not the version opened is refused, in words, before anything is made.
    std::fs::write(&kept, b"not the project").unwrap();
    let mut again = checked.clone();
    again.name = "Other".into();
    again.checked = None;
    app.dialog = Some(Dialog::ResolveSave(Box::new(again.clone())));
    app.start_resolve_save(&again, false).unwrap();
    app.wait_background(Duration::from_secs(120));
    let e = match &app.dialog {
        Some(Dialog::ResolveSave(d)) => d.checked.clone().expect("answered").1.unwrap_err(),
        _ => panic!("the dialog stays"),
    };
    assert!(e.contains("damaged") && e.contains("Open the .drp again"), "{e}");
    // Doing as it says mends the copy.
    app.dialog = None;
    app.run(Command::OpenForeign(drp.clone(), 0)).unwrap();
    app.wait_background(Duration::from_secs(120));
    assert_eq!(std::fs::read(&kept).unwrap(), std::fs::read(&drp).unwrap(), "the damaged copy was made again");
    // A copy that is gone: asked to open it again.
    std::fs::remove_file(&kept).unwrap();
    let e = app.resolve_request(&again, false).unwrap_err();
    assert!(e.contains("open the .drp again") && !e.contains("on the server"), "{e}");
}
