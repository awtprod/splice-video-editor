//! Saving back to a Premiere project through the application's own path: what an untouched
//! project does, and (below) what happens to the file and its backups.

mod common;

use std::path::{Path, PathBuf};

use splice_app::document::Document;
use splice_app::interchange::{open, save_premiere_in};

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures")
}

fn scratch(name: &str) -> PathBuf {
    let d = splice_testmedia::scratch(&format!("app-ps-{name}"));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("scratch folder");
    d
}

/// Every fixture project, with the number of sequences each has.
fn every_sequence() -> Vec<(PathBuf, i64)> {
    let mut all = Vec::new();
    let mut files: Vec<PathBuf> = std::fs::read_dir(fixtures())
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "prproj"))
        .collect();
    files.sort();
    for file in files {
        let found = splice_app::interchange::inspect(&file).expect("inspects");
        for index in 0..found.sequences.len() as i64 {
            all.push((file.clone(), index));
        }
    }
    all
}

#[test]
fn an_untouched_project_saves_back_for_every_fixture_and_sequence() {
    let work = scratch("untouched");
    let (mut saved, mut nests) = (0, 0);
    for (file, index) in every_sequence() {
        let name = file.file_name().unwrap().to_string_lossy().into_owned();
        let prproj = work.join(&name);
        std::fs::copy(&file, &prproj).unwrap();
        let opened = open(&prproj, index, None).unwrap_or_else(|e| panic!("{name} {index}: {e}"));
        let has_nest = opened.project.media.iter().any(|m| m.nested_project.is_some());
        // Straight from the open, and after a round trip through a Splice project file.
        let splice = work.join(format!("{name}-{index}.splice"));
        let mut doc = Document::migrated(opened.project.clone(), &prproj, Vec::new());
        doc.save(Some(&splice)).unwrap_or_else(|e| panic!("{name} {index}: {e}"));
        let again = Document::open(&splice).expect("opens again");
        for (what, project) in [("opened", &opened.project), ("loaded again", again.project())] {
            match save_premiere_in(project, &prproj, index, None) {
                Ok(_) => {
                    saved += 1;
                    nests += usize::from(has_nest);
                }
                // (Other refusals belong to other tests.)
                Err(e) => assert!(!e.contains("nested sequence"), "{name} {index} {what}: {e}"),
            }
            let _ = std::fs::copy(&file, &prproj);
        }
    }
    assert!(saved >= 40 && nests >= 20, "{saved} saved, {nests} with nests");
}

/// Premiere projects opened here have no subclips of Splice's, and the writer knows none: their
/// clips are written as parts of the file itself.
#[test]
fn a_subclip_made_here_saves_back_as_the_part_of_its_file() {
    use splice_model::edit::ops::{Ctx, trim_edge};
    use splice_model::edit::subclips::{Subclip, add_subclip, why_not};
    use splice_model::edit::{Edge, commit};
    use splice_model::schema::{Clip, ClipKind};
    use splice_model::{Time, ValidProject};
    let work = scratch("subclip");
    let film = |p: &ValidProject| {
        let part = |c: &&std::sync::Arc<Clip>| {
            c.kind == ClipKind::Video && p.media_of(c).is_some_and(|m| why_not(m).is_none())
        };
        p.clips.iter().find(part).cloned()
    };
    // The first fixture with a film cut in.
    let (prproj, index, opened, clip) = every_sequence()
        .into_iter()
        .find_map(|(file, index)| {
            let prproj = work.join(file.file_name().unwrap());
            std::fs::copy(&file, &prproj).unwrap();
            let opened = open(&prproj, index, None).ok()?;
            let clip = film(&opened.project)?;
            Some((prproj, index, opened, clip))
        })
        .expect("a film in a fixture");
    let p: &ValidProject = &opened.project;
    let source = p.media_of(&clip).expect("its file").clone();
    let ctx = Ctx { time: Time::ZERO, selected: None, linking: false, block: None };
    let frame = p.frame_rate.frame();
    let part = Subclip {
        of: source.id.clone(),
        range: (clip.source_in + frame, source.duration),
        name: Some("Part".into()),
        bin: None,
        restricted: true,
    };
    let made = add_subclip(p, "part".into(), &part, ctx).expect("made").expect("changed");
    let trimmed = trim_edge(&made, &clip.id, Edge::Start, clip.start + frame, false, ctx).expect("trims").unwrap();
    let mut next = trimmed.to_project();
    let i = next.clips.position(&clip.id).unwrap();
    let mut c = next.clips.make_mut(i);
    (c.media_id, c.source_in) = (Some("part".into()), Time::ZERO);
    drop(c);
    let project = commit(&trimmed, next, ctx).expect("valid").expect("changed");
    save_premiere_in(&project, &prproj, index, None).expect("saves back");
    let again = open(&prproj, index, None).expect("opens again");
    let start = p.frame_rate.frame_round(clip.start + frame);
    let c = again
        .project
        .clips
        .iter()
        .find(|c| c.kind == clip.kind && c.track == clip.track && p.frame_rate.frame_round(c.start) == start)
        .expect("the clip");
    assert!((c.source_in - clip.source_in - frame).as_secs_f64().abs() < 1e-3, "{:?}", c.source_in);
    assert_eq!(again.project.media_of(c).unwrap().name, source.name);
}

// ---- the file changing underneath, and the copies kept of what was replaced

use splice_app::interchange::{
    OnDisk, Opened, Saved, premiere_backup, premiere_backup_numbered, save_premiere_checked,
};

const FIXTURE: &str = "13_track_mute.prproj";

fn project_in(dir: &Path, name: &str, from: &str) -> PathBuf {
    let prproj = dir.join(name);
    std::fs::copy(fixtures().join(from), &prproj).unwrap();
    prproj
}

/// The project as an editing session has it, with one edit (a muted track) so a save is a change.
fn session(prproj: &Path) -> Opened {
    open(prproj, 0, None).expect("opens")
}

fn save(opened: &Opened, prproj: &Path, disk: Option<&OnDisk>) -> Result<Saved, String> {
    save_premiere_checked(&opened.project, prproj, 0, None, disk)
}

fn copies(dir: &Path) -> Vec<String> {
    let mut found: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains("before-splice") || n.contains(".partial") || n.contains(".tmp"))
        .collect();
    found.sort();
    found
}

#[test]
fn a_version_saved_by_another_program_is_not_overwritten() {
    let dir = scratch("two-writers");
    let prproj = project_in(&dir, "cut.prproj", FIXTURE);
    let first = fs_bytes(&prproj);
    let opened = session(&prproj);
    let saved = save(&opened, &prproj, opened.foreign.disk.as_ref()).expect("saves");
    assert_eq!(std::fs::read(premiere_backup(&prproj)).unwrap(), first, "the version replaced is kept");
    // Premiere saves a newer version (here: another project's bytes) to the same path.
    let theirs = std::fs::read(fixtures().join("07_transitions.prproj")).unwrap();
    std::fs::write(&prproj, &theirs).unwrap();
    let e = save(&opened, &prproj, Some(&saved.disk)).expect_err("refused");
    assert!(e.contains("changed by another program") && e.contains("Open the project again"), "{e}");
    assert!(!e.contains('`'), "{e}");
    assert_eq!(std::fs::read(&prproj).unwrap(), theirs, "their version is untouched");
    assert_eq!(copies(&dir), ["cut.before-splice.prproj"], "nothing was written beside it either");
    // Moving that file away is the way out: the save writes the project again.
    std::fs::rename(&prproj, dir.join("theirs.prproj")).unwrap();
    let again = save(&opened, &prproj, Some(&saved.disk)).expect("written where there is nothing");
    assert!(prproj.is_file());
    assert_eq!(copies(&dir), ["cut.before-splice.prproj"], "nothing to copy");
    assert_eq!(again.disk.backup, saved.disk.backup, "the notice still names the copy of the opened version");
}

#[test]
fn a_second_save_in_one_session_needs_no_new_copy() {
    let dir = scratch("second-save");
    let prproj = project_in(&dir, "cut.prproj", FIXTURE);
    let first = fs_bytes(&prproj);
    let opened = session(&prproj);
    let one = save(&opened, &prproj, opened.foreign.disk.as_ref()).expect("saves");
    let two = save(&opened, &prproj, Some(&one.disk)).expect("saves again");
    assert_eq!(copies(&dir), ["cut.before-splice.prproj"]);
    assert_eq!(two.disk.backup, Some(premiere_backup(&prproj)));
    assert_eq!(std::fs::read(premiere_backup(&prproj)).unwrap(), first, "still the version that was opened");
    assert_eq!(two.disk.sha256, splice_nleprojects::cli::sha256_hex(&std::fs::read(&prproj).unwrap()));
}

#[test]
fn a_second_session_over_a_changed_project_keeps_a_numbered_copy() {
    let dir = scratch("second-session");
    let prproj = project_in(&dir, "cut.prproj", FIXTURE);
    let first = fs_bytes(&prproj);
    let opened = session(&prproj);
    save(&opened, &prproj, opened.foreign.disk.as_ref()).expect("saves");
    // Premiere saves something else; a new session opens that and saves back.
    let theirs = std::fs::read(fixtures().join("07_transitions.prproj")).unwrap();
    std::fs::write(&prproj, &theirs).unwrap();
    let later = session(&prproj);
    let saved = save(&later, &prproj, later.foreign.disk.as_ref()).expect("saves");
    assert_eq!(std::fs::read(premiere_backup(&prproj)).unwrap(), first, "the older copy is never overwritten");
    let numbered = premiere_backup_numbered(&prproj, 2);
    assert_eq!(std::fs::read(&numbered).unwrap(), theirs, "the version replaced is held by the next copy");
    assert_eq!(saved.disk.backup, Some(numbered.clone()), "the notice names the copy that holds it");
    // A third time: the copy that already holds the version is used, not a third.
    std::fs::write(&prproj, &theirs).unwrap();
    let third = session(&prproj);
    let saved = save(&third, &prproj, third.foreign.disk.as_ref()).expect("saves");
    assert_eq!(saved.disk.backup, Some(numbered));
    assert_eq!(copies(&dir), ["cut.before-splice-2.prproj", "cut.before-splice.prproj"]);
}

#[test]
fn an_unreadable_thing_in_the_next_backups_place_refuses_the_save() {
    let dir = scratch("backup-in-the-way");
    let prproj = project_in(&dir, "cut.prproj", FIXTURE);
    let opened = session(&prproj);
    // The first copy holds another version, and the next place is a folder.
    std::fs::copy(fixtures().join("07_transitions.prproj"), premiere_backup(&prproj)).unwrap();
    std::fs::create_dir(premiere_backup_numbered(&prproj, 2)).unwrap();
    let before = fs_bytes(&prproj);
    let e = save(&opened, &prproj, opened.foreign.disk.as_ref()).expect_err("refused");
    assert!(e.contains("in the way of the backup"), "{e}");
    assert_eq!(std::fs::read(&prproj).unwrap(), before);
}

fn fs_bytes(p: &Path) -> Vec<u8> {
    std::fs::read(p).unwrap()
}

#[test]
fn the_application_refuses_a_save_back_over_a_newer_save_and_says_how_to_go_on() {
    let dir = scratch("app-two-writers");
    let prproj = project_in(&dir, "cut.prproj", FIXTURE);
    let mut app = common::app(&dir);
    app.run(splice_app::commands::Command::OpenForeign(prproj.clone(), 0)).unwrap();
    app.wait_background(std::time::Duration::from_secs(120));
    app.dialog = None;
    app.run(splice_app::commands::Command::TrackMute(1, true)).unwrap();
    app.save_premiere_now().unwrap();
    app.wait_background(std::time::Duration::from_secs(120));
    let status = app.status.clone().expect("a notice");
    assert!(!status.error, "{}", status.text);
    assert!(status.text.contains("cut.before-splice.prproj"), "{}", status.text);
    // A newer version appears at the path; saving back again must not replace it.
    let theirs = std::fs::read(fixtures().join("07_transitions.prproj")).unwrap();
    std::fs::write(&prproj, &theirs).unwrap();
    app.status = None;
    app.save_premiere_now().unwrap();
    app.wait_background(std::time::Duration::from_secs(120));
    assert_eq!(std::fs::read(&prproj).unwrap(), theirs);
    let shown = match &app.dialog {
        Some(splice_app::dialogs::Dialog::Error(_, text)) => text.clone(),
        _ => app.status.as_ref().map(|s| s.text.clone()).unwrap_or_default(),
    };
    assert!(shown.contains("changed by another program"), "{shown:?}");
}

/// A pipe put where the project is (or where a copy goes) is refused, never waited for.
#[cfg(unix)]
#[test]
fn a_pipe_in_place_of_the_project_or_its_copy_is_refused_not_waited_for() {
    let dir = scratch("pipe");
    let prproj = project_in(&dir, "cut.prproj", FIXTURE);
    let opened = session(&prproj);
    let pipe = |path: &Path| {
        let _ = std::fs::remove_file(path);
        assert!(std::process::Command::new("mkfifo").arg(path).status().unwrap().success());
    };
    let bounded = |opened: &Opened, prproj: &Path| {
        let (tx, rx) = std::sync::mpsc::channel();
        let (project, prproj, disk) = (opened.project.clone(), prproj.to_path_buf(), opened.foreign.disk.clone());
        std::thread::spawn(move || {
            let _ = tx.send(save_premiere_checked(&project, &prproj, 0, None, disk.as_ref()));
        });
        rx.recv_timeout(std::time::Duration::from_secs(20)).expect("the save waited for a pipe")
    };
    let original = fs_bytes(&prproj);
    // In place of the first copy.
    pipe(&premiere_backup(&prproj));
    let e = bounded(&opened, &prproj).expect_err("refused");
    assert!(e.contains("in the way of the backup"), "{e}");
    assert_eq!(std::fs::read(&prproj).unwrap(), original);
    std::fs::remove_file(premiere_backup(&prproj)).unwrap();
    // In place of the project itself.
    std::fs::remove_file(&prproj).unwrap();
    pipe(&prproj);
    let e = bounded(&opened, &prproj).expect_err("refused");
    assert!(e.contains("not a file"), "{e}");
}

/// A title with a transition into it: Splice does not show it, says so when the project opens, and
/// a save back leaves it where it is.
#[test]
fn a_titles_transition_is_announced_and_survives_a_save_back() {
    let dir = scratch("title-transition");
    let made = serde_json::json!({"name": "T", "width": 1920, "height": 1080, "fps": 25, "media": [],
        "clips": [{"id": "t", "type": "title", "mediaId": null, "title": "Hello", "start": 0.52, "duration": 1.0,
            "track": 2, "transition": "dissolve", "transitionDuration": 0.2, "transitionBefore": 0}]});
    let bytes = splice_nleprojects::premiere::save_project(&made, &splice_nleprojects::cli::Roots::default()).unwrap();
    let prproj = dir.join("title.prproj");
    std::fs::write(&prproj, bytes).unwrap();
    let opened = open(&prproj, 0, None).expect("opens");
    let told = |o: &Opened| o.notes.iter().any(|n| n.contains("\"Hello\"") && n.contains("does not show"));
    assert!(told(&opened), "{:?}", opened.notes);
    save_premiere_checked(&opened.project, &prproj, 0, None, opened.foreign.disk.as_ref()).expect("saves");
    let again = open(&prproj, 0, None).expect("opens again");
    assert!(told(&again), "the transition is still there: {:?}", again.notes);
}
