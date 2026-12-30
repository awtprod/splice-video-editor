//! A project that an earlier Splice saved, which showed a phone's film on its side: the clip that stands
//! now says so on the timeline, an export asks, also one that was left in the render queue then, and the
//! user can say that it is right.

mod common;

use std::path::Path;

use common::gui::{gpu_app, gpu_app_started, harness, shoot, step_until};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable as _;
use splice_app::app::SpliceApp;
use splice_app::commands::Command;
use splice_app::export::ExportSettings;
use splice_app::queue::State;
use splice_engine::upright::STANDS;

type App<'a> = Harness<'a, SpliceApp>;

fn before(file: &Path) {
    let text = std::fs::read_to_string(file).unwrap();
    // (An export that is kept has a line of its own before its project.)
    let (head, project) = match text.split_once('\n') {
        Some((head, project)) if file.extension().is_some_and(|e| e == "job") => (format!("{head}\n"), project),
        _ => (String::new(), text.as_str()),
    };
    let mut p: serde_json::Value = serde_json::from_str(project).unwrap();
    assert!(p["writtenBy"].as_str().unwrap().ends_with("+upright"));
    p["writtenBy"] = "0.2.0-alpha.3".into();
    std::fs::write(file, format!("{head}{p}")).unwrap();
}

fn settings(dir: &Path, name: &str) -> ExportSettings {
    let mut s = ExportSettings::new(name, dir);
    s.preset = "prores_proxy".into();
    s
}

/// What the only clip says on the timeline.
fn says(h: &mut App) -> Vec<String> {
    let p = h.state().doc.project().clone();
    h.state_mut().timeline.marks.get(&p, &p.clips[0]).to_vec()
}

fn steps(h: &mut App, n: usize) {
    (0..n).for_each(|_| h.step());
}

/// How export `i` in the queue ends.
fn end_of(h: &mut App, i: usize) -> String {
    steps(h, 3);
    step_until(h, "it is tried", |a| a.queue.unfinished() == 0 && a.export.is_none());
    match &h.state().queue.jobs[i].state {
        State::Failed(why, _) => why.clone(),
        State::Done(..) => "done".into(),
        _ => "neither".into(),
    }
}

fn tried(h: &mut App) -> String {
    end_of(h, 0)
}

/// A project of an earlier Splice with these items and clips, open.
fn opened(dir: &Path, media: serde_json::Value, clips: serde_json::Value) -> Option<App<'static>> {
    let p = serde_json::json!({"name": "p", "width": 160, "height": 90, "fps": 25, "clips": clips, "media": media});
    let p = splice_model::migrate::open_any(&p.to_string()).unwrap().project;
    let file = dir.join("p.splice");
    std::fs::write(&file, splice_model::migrate::save_native(&p)).unwrap();
    before(&file);
    let (mut app, rs) = gpu_app(dir)?;
    app.run(Command::Open(file)).unwrap();
    common::settle(&mut app);
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    steps(&mut h, 5);
    Some(h)
}

#[test]
fn a_clip_that_stands_since_is_asked_about_until_somebody_has_looked() {
    let dir = common::scratch("upright-before");
    let (flat, phone, file) = (dir.join("flat.mov"), dir.join("phone.mov"), dir.join("p.splice"));
    let of = ["-f", "lavfi", "-i", "testsrc2=s=160x90:r=25:d=1", "-c:v", "libx264", "-pix_fmt", "yuv420p"];
    splice_testmedia::ffmpeg(&[&of[..], &[flat.to_str().unwrap()]].concat());
    let turn = ["-display_rotation", "-90", "-i", flat.to_str().unwrap(), "-c", "copy", phone.to_str().unwrap()];
    splice_testmedia::ffmpeg(&turn);
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    let rate = splice_model::FrameRate::whole(25).unwrap();
    app.run(Command::NewProject { name: "Phone".into(), width: 160, height: 90, rate }).unwrap();
    app.run(Command::Import(vec![phone.clone()])).unwrap();
    common::wait_probes(&mut app);
    let media = common::media_id(&app, &phone);
    app.run(Command::OpenSource(media)).unwrap();
    app.run(Command::Action(splice_app::keymap::Action::Append)).unwrap();
    app.run(Command::SaveAs(file.clone())).unwrap();
    common::settle(&mut app);
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    steps(&mut h, 5);
    assert_eq!(says(&mut h), [""; 0], "it is made now");
    // One export stays in the queue.
    h.state_mut().queue_export(ExportSettings { size: Some((3840, 2160)), ..settings(&dir, "kept") }).unwrap();
    let kept = || std::fs::read_dir(dir.join("config/queue")).into_iter().flatten().flatten().map(|e| e.path());
    let job = || kept().find(|p| p.extension().is_some_and(|e| e == "job"));
    step_until(&mut h, "it is written down", |_| job().is_some());
    if let Some(e) = h.state_mut().export.take() {
        e.cancel();
        let _ = e.wait(std::time::Duration::from_secs(60));
        std::mem::forget(e);
    }
    drop(h);
    let _ = std::fs::remove_file(dir.join("kept.mov"));
    before(&file);
    before(&job().unwrap());

    let (mut app, rs) = gpu_app_started(&dir, false).unwrap();
    app.run(Command::Open(file.clone())).unwrap();
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    step_until(&mut h, "it is known", |a| {
        a.status.as_ref().is_some_and(|s| s.text.contains("1 clip stands upright now"))
    });
    let said = says(&mut h);
    assert!(said.len() == 1 && said[0].starts_with(STANDS) && said[0].contains("“Right as it stands”"), "{said:?}");
    assert!(!h.state().doc.dirty(), "nobody has changed it");

    // An export asks, once, and a yes is to that.
    let why = h.state_mut().queue_export(settings(&dir, "one")).unwrap_err();
    assert!(why.contains(STANDS) && why.ends_with("Export it like this?"), "{why}");
    h.state_mut().queue_export(ExportSettings { lost: true, ..settings(&dir, "one") }).unwrap();

    // The one from last time asks in its row.
    step_until(&mut h, "both are there", |a| a.queue.jobs.len() == 2);
    let at = h.state().queue.jobs.iter().position(|j| j.settings.path.ends_with("kept.mov")).unwrap();
    h.state_mut().queue.jobs[at].settings.size = None;
    h.get_by_label("Start").click();
    step_until(&mut h, "both are tried", |a| a.queue.unfinished() == 0 && a.export.is_none());
    let State::Failed(why, _) = &h.state().queue.jobs[at].state else { panic!("made without asking") };
    assert!(why.contains(STANDS) && why.ends_with("Export it like this?"), "{why}");
    assert!(matches!(h.state().queue.jobs[1 - at].state, State::Done(..)), "it was agreed to");
    steps(&mut h, 3);
    shoot(&mut h, "upright-1-asks");
    h.get_by_label("Export like this").click();
    steps(&mut h, 2);
    step_until(&mut h, "it is made", |a| a.queue.unfinished() == 0 && a.export.is_none());
    assert!(matches!(h.state().queue.jobs[at].state, State::Done(..)));

    // The user has looked: one edit, which can be undone, and nothing asks any more.
    let at = egui::pos2(700.0, 745.0);
    h.event(egui::Event::PointerMoved(at));
    h.step();
    for pressed in [true, false] {
        let button = egui::PointerButton::Secondary;
        h.event(egui::Event::PointerButton { pos: at, button, pressed, modifiers: Default::default() });
        h.step();
    }
    steps(&mut h, 3);
    shoot(&mut h, "upright-2-menu");
    h.get_by_label("Right as it stands").click();
    steps(&mut h, 3);
    assert_eq!(says(&mut h), [""; 0]);
    h.state_mut().queue_export(settings(&dir, "two")).unwrap();
    h.state_mut().run(Command::Action(splice_app::keymap::Action::Undo)).unwrap();
    assert_eq!(says(&mut h).len(), 1);
    h.state_mut().run(Command::Action(splice_app::keymap::Action::Redo)).unwrap();
    h.state_mut().run(Command::Save).unwrap();
    common::settle(h.state_mut());
    h.state_mut().run(Command::Open(file)).unwrap();
    steps(&mut h, 5);
    assert_eq!(says(&mut h), [""; 0], "it stays so when it is saved");
    step_until(&mut h, "the last is made", |a| a.queue.unfinished() == 0 && a.export.is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

/// Seven clips of a film that is not there when the export is put in the queue: when it is there again it is
/// asked about, though nobody could be then, and one yes is to all seven, of which the row names some.
#[test]
fn an_export_whose_file_was_away_asks_when_it_is_there_again() {
    let dir = common::scratch("upright-away");
    let (flat, phone, file) = (dir.join("flat.mov"), dir.join("phone.mov"), dir.join("p.splice"));
    let of = ["-f", "lavfi", "-i", "testsrc2=s=160x90:r=25:d=2", "-c:v", "libx264", "-pix_fmt", "yuv420p"];
    splice_testmedia::ffmpeg(&[&of[..], &[flat.to_str().unwrap()]].concat());
    let clips: Vec<_> = (0..7)
        .map(|i| {
            serde_json::json!({"id": format!("c{i}"), "mediaId": "m", "type": "video", "track": 1,
                "start": f64::from(i) * 0.2, "duration": 0.2, "in": 0})
        })
        .collect();
    let p = serde_json::json!({"name": "p", "width": 160, "height": 90, "fps": 25, "clips": clips,
        "media": [{"id": "m", "name": "m", "src": phone.to_str(), "type": "video", "duration": 2}]});
    let p = splice_model::migrate::open_any(&p.to_string()).unwrap().project;
    std::fs::write(&file, splice_model::migrate::save_native(&p)).unwrap();
    before(&file);
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    app.run(Command::Open(file)).unwrap();
    common::settle(&mut app);
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    steps(&mut h, 5);
    h.state_mut().queue_export(ExportSettings { size: Some((320, 180)), ..settings(&dir, "one") }).unwrap();
    assert!(!tried(&mut h).contains(STANDS), "it is not known yet");
    let turn = ["-display_rotation", "-90", "-i", flat.to_str().unwrap(), "-c", "copy", phone.to_str().unwrap()];
    splice_testmedia::ffmpeg(&turn);
    steps(&mut h, 3);
    h.get_by_label("Retry").click();
    let why = tried(&mut h);
    assert!(why.contains(STANDS) && why.contains("And 1 more") && why.ends_with("Export it like this?"), "{why}");
    steps(&mut h, 3);
    h.get_by_label("Export like this").click();
    assert_eq!(tried(&mut h), "done");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A multicam clip whose angle's film comes only after the export was put in the queue: the row calls it as the film
/// is called, and one yes is to it all the same. It can be given in the window that says how the export ended.
#[test]
fn a_yes_to_a_multicam_clip_takes_also_in_the_export_s_own_window() {
    let dir = common::scratch("upright-multicam");
    let (flat, phone) = (dir.join("flat.mov"), dir.join("phone.mov"));
    let of = ["-f", "lavfi", "-i", "testsrc2=s=160x90:r=25:d=1", "-c:v", "libx264", "-pix_fmt", "yuv420p"];
    splice_testmedia::ffmpeg(&[&of[..], &[flat.to_str().unwrap()]].concat());
    let film = |id: &str, at: &Path| serde_json::json!({"id": id, "name": id, "src": at.to_str(), "type": "video", "duration": 1});
    let cam = serde_json::json!({"id": "cam", "name": "cam", "src": "", "type": "video", "duration": 1,
        "multicam": {"angles": [{"mediaId": "flat"}, {"mediaId": "phone"}]}});
    let clip = serde_json::json!({"id": "c", "mediaId": "cam", "type": "video", "track": 1, "start": 0, "duration": 1,
        "in": 0, "multicamAngle": 1});
    let media = serde_json::json!([film("flat", &flat), film("phone", &phone), cam]);
    let Some(mut h) = opened(&dir, media, serde_json::json!([clip])) else { return };
    for name in ["before", "one"] {
        h.state_mut().queue_export(settings(&dir, name)).unwrap();
    }
    assert!(!end_of(&mut h, 1).contains(STANDS), "it is not known yet");
    let turn = ["-display_rotation", "-90", "-i", flat.to_str().unwrap(), "-c", "copy", phone.to_str().unwrap()];
    splice_testmedia::ffmpeg(&turn);
    let asks = |why: &str| why.contains(STANDS) && why.ends_with("Export it like this?");
    let first = h.get_all_by_label("Retry").next().unwrap();
    first.click();
    let why = end_of(&mut h, 0);
    assert!(asks(&why), "{why}");
    // The other asks the same in the same words, in its window. (As it is when the export was started there and
    // the files were not known at once.)
    h.get_by_label("Retry").click();
    steps(&mut h, 1);
    h.state_mut().dialog = Some(splice_app::dialogs::Dialog::ExportRunning);
    assert_eq!(end_of(&mut h, 1), why);
    steps(&mut h, 3);
    shoot(&mut h, "upright-3-window-asks");
    let yes: Vec<_> = h.get_all_by_label("Export like this").collect();
    // (Two are in the queue, behind the window.)
    assert_eq!(yes.len(), 3);
    yes[2].click();
    drop(yes);
    assert_eq!((end_of(&mut h, 1), tried(&mut h)), ("done".into(), why), "the yes is to that one");
    assert!(h.state().dialog.is_none() && !dir.join("before.mov").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

/// A photo that is still being copied: nobody knows how it lies, and the export does not begin.
#[test]
fn an_export_does_not_begin_with_a_photo_that_cannot_be_read_yet() {
    let dir = common::scratch("upright-photo");
    let photo = dir.join("photo.jpg");
    splice_testmedia::ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=s=160x90:d=1",
        "-frames:v",
        "1",
        photo.to_str().unwrap(),
    ]);
    let whole = std::fs::read(&photo).unwrap();
    std::fs::write(&photo, &whole[..60]).unwrap();
    let media = serde_json::json!([{"id": "m", "name": "photo", "src": photo.to_str(), "type": "video", "still": true,
        "duration": 5}]);
    let clip = serde_json::json!([{"id": "c", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 1,
        "in": 0}]);
    let Some(mut h) = opened(&dir, media, clip) else { return };
    h.state_mut().queue_export(settings(&dir, "one")).unwrap();
    let why = tried(&mut h);
    assert!(why.contains("Splice cannot read its file") && !dir.join("one.mov").exists(), "{why}");
    std::fs::write(&photo, &whole).unwrap();
    h.get_by_label("Retry").click();
    assert_eq!(tried(&mut h), "done");
    let _ = std::fs::remove_dir_all(&dir);
}
