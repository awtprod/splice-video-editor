//! What a person can do in the window, asked for in the chat: other projects, handing over,
//! exporting, tracking, camera RAW, proxies, the window itself. Through the running application,
//! with recorded answers in place of a model.

mod common;

use std::path::{Path, PathBuf};

use common::gui::{gpu_app, harness, step_until};
use common::stand::{Form, Says, Stand, asks, clips, did, talk_to, told, until_idle, with_clips};
use egui::accesskit::Role;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable as _;
use serde_json::{Value, json};
use splice_app::app::SpliceApp;
use splice_app::commands::Command;
use splice_app::dialogs::Dialog;
use splice_app::keymap::Action;
use splice_app::queue::State;
use splice_model::ClipId;
use splice_model::track::Target;

type App = Harness<'static, SpliceApp>;

const SIZE: [f32; 2] = [1600.0, 960.0];

/// A window over an application whose chat gets these answers.
fn window(app: SpliceApp) -> App {
    let h = harness(app, None, SIZE);
    // (Names out of other programs' files may hold what the font has not.)
    h.ctx.set_missing_glyph_policy(egui::MissingGlyphPolicy::Tofu);
    h
}

/// One call after another, each in a round of its own, and a last word.
fn script(calls: Vec<(&'static str, Value)>) -> Vec<Says> {
    let mut all: Vec<Says> = calls.into_iter().map(|c| Says::Answer("", vec![c])).collect();
    all.push(Says::Answer("Done.", vec![]));
    all
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures").join(name)
}

fn saved(app: &mut SpliceApp, path: &Path) {
    app.run(Command::SaveAs(path.to_path_buf())).expect("saved");
    common::settle(app);
}

/// The chat opens another project and goes on in it; what it had planned with the ids of the last
/// one is not done to this one.
#[test]
fn the_chat_goes_on_in_the_project_it_opened() {
    let dir = common::scratch("all-open");
    let mut app = with_clips(&dir);
    let (first, second) = (dir.join("first.splice"), dir.join("second.splice"));
    saved(&mut app, &second);
    saved(&mut app, &first);
    let stand = Stand::start(
        Form::Claude,
        vec![
            Says::Answer("", vec![("new_marker", json!({})), ("open_project", json!({ "path": second }))]),
            Says::Answer(
                "",
                vec![
                    ("open_project", json!({ "name": "Fresh", "width": 1080, "height": 1920, "fps": 23.976 })),
                    ("add_marker", json!({ "at": 1.0, "name": "Late" })),
                ],
            ),
            Says::Answer("", vec![("add_marker", json!({ "at": 0.0, "name": "New" }))]),
            Says::Answer("All there.", vec![]),
        ],
    );
    talk_to(&mut app, &stand, Form::Claude);
    app.prefs.assistant.at_once = true;
    let mut h = window(app);
    let asked = asks(&mut h, "open the second one, then make a new vertical one");
    // Files and what replaces the open project are the user's to allow, "at once" or not.
    assert_eq!(asked.len(), 2, "{asked:?}");
    assert!(did(&stand, 0, 1).contains("Every id from before is gone"), "{}", did(&stand, 0, 1));
    assert!(did(&stand, 1, 0).contains("“Fresh” is open"));
    let (late, failed) = told(&stand, 1, 1);
    assert!(failed && late.contains("another project"), "{late}");
    did(&stand, 2, 0);
    let p = h.state().doc.project();
    assert_eq!((p.name.as_str(), p.width, p.height, p.clips.len()), ("Fresh", 1080, 1920, 0));
    assert_eq!(p.markers.as_ref().map(|m| m.len()), Some(1), "only the marker that was meant for it");
    assert_eq!(h.state().agent.log().iter().filter(|e| matches!(e, splice_app::agent::Entry::You { .. })).count(), 1);
    // The project it left is on the disk as it was.
    assert!(!std::fs::read_to_string(&first).unwrap().contains("Late"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Unsaved work is never lost: the program's own question comes, and "Cancel" keeps the project.
#[test]
fn unsaved_work_is_asked_about_before_another_project_opens() {
    let dir = common::scratch("all-unsaved");
    let other = dir.join("other.splice");
    let mut app = with_clips(&dir);
    saved(&mut app, &other);
    app.run(Command::Action(splice_app::keymap::Action::AddMarker)).expect("a change");
    let open = || ("open_project", json!({ "path": other }));
    let stand = Stand::start(
        Form::Claude,
        vec![
            Says::Answer("", vec![open()]),
            Says::Answer("Kept.", vec![]),
            Says::Answer("", vec![open()]),
            Says::Answer("Opened.", vec![]),
        ],
    );
    talk_to(&mut app, &stand, Form::Claude);
    let mut h = window(app);
    asks(&mut h, "open the other one");
    assert!(matches!(h.state().dialog, Some(Dialog::Unsaved(..))), "the program asks");
    assert!(h.state().doc.dirty() && h.state().doc.project().markers.is_some());
    h.get_by_role_and_label(Role::Button, "Cancel").click();
    h.step();
    until_idle(&mut h);
    let (text, failed) = told(&stand, 0, 0);
    assert!(failed && text.contains("kept the project"), "{text}");
    assert!(h.state().doc.dirty(), "nothing was lost");
    asks(&mut h, "again");
    h.get_by_role_and_label(Role::Button, "Don't save").click();
    h.step();
    until_idle(&mut h);
    did(&stand, 2, 0);
    assert!(!h.state().doc.dirty() && h.state().doc.project().markers.as_ref().is_none_or(|m| m.is_empty()));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Stopped while the save it waits for is being written: the other project does not open later either,
/// when that save found another version in the file and the user has replaced it.
#[test]
fn a_project_called_off_does_not_open_after_a_later_save() {
    let dir = common::scratch("all-called-off");
    let (first, other) = (dir.join("first.splice"), dir.join("other.splice"));
    let mut app = with_clips(&dir);
    saved(&mut app, &other);
    saved(&mut app, &first);
    let target = first.clone();
    let (gate, hook) = common::Gate::new(splice_app::prefs::WriteStage::Write, move |p| p == target);
    app.set_write_hook(hook);
    app.run(Command::Action(splice_app::keymap::Action::AddMarker)).expect("a change");
    let open = ("open_project", json!({ "path": other }));
    let stand = Stand::start(Form::Claude, vec![Says::Answer("", vec![open])]);
    talk_to(&mut app, &stand, Form::Claude);
    let mut h = window(app);
    asks(&mut h, "open the other one");
    h.get_by_role_and_label(Role::Button, "Save").click();
    h.step();
    gate.wait_held();
    std::fs::write(&first, "another version").unwrap();
    h.state_mut().stop_assistant();
    gate.release();
    step_until(&mut h, "the question", |a| matches!(a.dialog, Some(Dialog::Changed(_))));
    (0..3).for_each(|_| h.step());
    h.get_by_role_and_label(Role::Button, "Replace it").click();
    step_until(&mut h, "the save", |a| !a.doc.dirty() && a.writer.pending == 0);
    (0..10).for_each(|_| h.step());
    let app = h.state();
    assert_eq!(app.doc.path.as_deref().and_then(Path::file_name), first.file_name());
    assert!(app.doc.project().markers.is_some() && app.dialog.is_none() && app.doc.editor.edit_block.is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

/// A Premiere project: opened, changed, saved back, which is always asked about and names the
/// file; and a Resolve one.
#[test]
fn premiere_and_resolve_projects_open_and_premieres_is_saved_back() {
    let dir = common::scratch("all-premiere");
    let (prproj, drp) = (dir.join("muting.prproj"), dir.join("sample.drp"));
    std::fs::copy(fixture("13_track_mute.prproj"), &prproj).unwrap();
    std::fs::copy(Path::new(env!("CARGO_MANIFEST_DIR")).join("../splice-nleprojects/tests/data/sample.drp"), &drp)
        .unwrap();
    let before = std::fs::read(&prproj).unwrap();
    let stand = Stand::start(
        Form::Claude,
        script(vec![
            ("open_project", json!({ "path": prproj })),
            ("open_project", json!({ "path": prproj, "sequence": "Seq A" })),
            ("set_track", json!({ "track": "A2", "mute": true, "gain": 50 })),
            ("save_to_premiere", json!({})),
            ("open_project", json!({ "path": drp, "sequence": "Harbor cut" })),
        ]),
    );
    let mut app = common::app(&dir);
    talk_to(&mut app, &stand, Form::Claude);
    app.prefs.assistant.at_once = true;
    let mut h = window(app);
    let asked = asks(&mut h, "open it, mute the second sound track and save it back");
    let (several, failed) = told(&stand, 0, 0);
    assert!(failed && several.contains("Seq A") && several.contains("Seq B"), "it is asked which: {several}");
    did(&stand, 1, 0);
    let back = asked.iter().find(|a| a.contains("into the Premiere project")).expect("asked");
    let copy = splice_app::interchange::premiere_backup(&prproj);
    let copy = copy.file_name().unwrap().to_str().unwrap();
    assert!(back.contains(prproj.to_str().unwrap()) && back.contains(copy), "it names the files: {back}");
    did(&stand, 2, 0);
    assert!(did(&stand, 3, 0).contains("Saved back"), "{}", did(&stand, 3, 0));
    assert_ne!(std::fs::read(&prproj).unwrap(), before);
    assert_eq!(std::fs::read(splice_app::interchange::premiere_backup(&prproj)).unwrap(), before, "a copy is kept");
    // The save back leaves the project without a Splice file: leaving it is the user's to say.
    if matches!(h.state().dialog, Some(Dialog::Unsaved(..))) {
        h.get_by_role_and_label(Role::Button, "Don't save").click();
        h.step();
        until_idle(&mut h);
    }
    did(&stand, 4, 0);
    assert_eq!(h.state().doc.foreign.as_ref().map(|f| f.kind), Some(splice_app::interchange::Kind::Resolve));
    let _ = std::fs::remove_dir_all(&dir);
}

/// The edit goes to other programs' files with a report, comes back from them, and a file that is
/// there is not replaced.
#[test]
fn the_edit_is_handed_over_and_comes_back() {
    let dir = common::scratch("all-hand-over");
    let mut app = with_clips(&dir);
    saved(&mut app, &dir.join("film.splice"));
    let all =
        json!({ "formats": ["fcpxml", "edl", "otio", "fcp7_xml"], "folder": dir, "name": "cut", "sound_edl": true });
    let plain = json!({ "formats": ["edl"], "folder": dir, "name": "plain" });
    let stand = Stand::start(
        Form::Claude,
        script(vec![
            ("export_timeline", all.clone()),
            ("export_timeline", all),
            ("export_aaf", json!({ "path": dir.join("mix.aaf"), "copy_sound": true, "handles": 1.0 })),
            ("open_project", json!({ "path": dir.join("cut.fcpxml") })),
            ("export_timeline", plain),
        ]),
    );
    talk_to(&mut app, &stand, Form::Claude);
    let mut h = window(app);
    asks(&mut h, "hand it over");
    let report = did(&stand, 0, 0);
    assert!(dir.join("cut.fcpxml").is_file() && dir.join("cut.otio").is_file(), "{report}");
    assert!(dir.join("cut-V1.edl").is_file() && dir.join("cut-A1.edl").is_file(), "{report}");
    assert!(dir.join("plain-V1.edl").is_file() && !dir.join("plain-A1.edl").exists(), "only when asked for");
    assert!(report.contains("cut.fcpxml") || report.contains("EDL"), "it says what was written: {report}");
    let (again, failed) = told(&stand, 1, 0);
    assert!(failed && again.contains("already exist") && again.contains("another name"), "{again}");
    assert!(dir.join("mix.aaf").is_file(), "{}", did(&stand, 2, 0));
    let open = did(&stand, 3, 0);
    assert!(open.contains("3 clips") || open.contains("6 clips"), "{open}");
    assert_eq!(clips(h.state(), "V1").len(), 3);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Everything the export dialog sets goes into the file as it was asked for; and the queue does
/// what it is told.
#[test]
fn an_export_is_as_it_was_asked_for() {
    let dir = common::scratch("all-export");
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    app.prefs.ffmpeg = common::users_ffmpeg();
    // (Not every computer has an encoder for H.264, and one always has for ProRes, which only has
    // a rate of its own.)
    let h264 = splice_app::encoders::find("h264", app.prefs.ffmpeg.as_deref());
    let _ = h264.as_ref().inspect_err(|why| println!("with ProRes: {why}"));
    let (preset, name, rate) = match h264 {
        Ok(_) => ("youtube_1080p", "small.mp4", "7.5 Mbit/s"),
        Err(_) => ("prores_master", "small.mov", ""),
    };
    let file = dir.join(name);
    let media = common::media(&dir);
    app.run(Command::Import(vec![media.prores.clone()])).expect("import");
    common::wait_probes(&mut app);
    let id = common::media_id(&app, &media.prores);
    common::stand::call(&mut app, "add_clip", json!({ "media": id.as_str(), "mode": "append" }));
    saved(&mut app, &dir.join("film.splice"));
    let mut asked_for = json!({ "preset": preset, "path": file, "width": 640, "sound": "mono", "fps": 47.952,
        "range": "marks", "loudness": -14.0, "burn_captions": true });
    if !rate.is_empty() {
        (asked_for["mbit"], asked_for["sound_kbit"]) = (json!(7.5), json!(192));
    }
    // (Cancelled in the same breath: it cannot be done by then.)
    let cancel = ("render_queue", json!({ "action": "cancel" }));
    let mut calls = vec![
        Says::Answer("", vec![("set_marks", json!({ "in": 1.0, "out": 2.0 }))]),
        Says::Answer("", vec![("export_video", asked_for), cancel]),
    ];
    calls.extend(script(vec![("export_video", json!({ "format": "prores", "mbit": 20.0 }))]));
    calls.extend(script(vec![("render_queue", json!({ "action": "retry" }))]));
    calls.extend(script(vec![("render_queue", json!({ "action": "remove" }))]));
    let stand = Stand::start(Form::Claude, calls);
    talk_to(&mut app, &stand, Form::Claude);
    app.prefs.assistant.at_once = true;
    let mut h = harness(app, Some(rs), SIZE);
    let asked = asks(&mut h, "export");
    let question = asked.iter().find(|a| a.contains("Export the marked part")).expect("asked");
    for part in ["640 wide", rate, "mono", "-14", "captions in the picture", name] {
        assert!(question.contains(part), "{part}: {question}");
    }
    let made: Value = serde_json::from_str(&did(&stand, 1, 0)).expect("facts");
    assert_eq!((made["size"].as_str(), made["fps"].as_f64()), (Some("640x360"), Some(47.952)), "{made}");
    did(&stand, 1, 1);
    let (rate, failed) = told(&stand, 2, 0);
    assert!(failed && rate.contains("rate of its own"), "{rate}");
    step_until(&mut h, "the cancelled export", |a| a.queue.unfinished() == 0);
    assert_eq!(h.state().queue.jobs[0].state, State::Cancelled);
    asks(&mut h, "do it after all");
    step_until(&mut h, "the export", |a| a.queue.unfinished() == 0);
    assert!(matches!(h.state().queue.jobs[0].state, State::Done(..)), "{:?}", h.state().queue.jobs[0].state);
    let probe = ["-v", "error", "-show_streams", "-of", "default", file.to_str().unwrap()];
    let is = splice_testmedia::ffprobe_json(&probe);
    assert!(is.contains("width=640") && is.contains("height=360") && is.contains("48000/1001"), "{is}");
    assert!(is.contains("channels=1"), "{is}");
    asks(&mut h, "clear the list");
    assert!(h.state().queue.jobs.is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

/// A mask follows a thing that moves, and the answer says how far.
#[test]
fn a_mask_is_made_to_follow_a_thing() {
    let dir = common::scratch("all-track");
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    let rate = splice_model::FrameRate::new(24, 1).unwrap();
    app.run(Command::NewProject { name: "Tracking".into(), width: 640, height: 360, rate }).unwrap();
    let film = dir.join("moving.mp4");
    let scene = splice_testmedia::Moving { thing: &|t| [120.0 + 7.0 * t, 150.0 + t, 1.0, 0.0], ..Default::default() };
    splice_testmedia::moving(&film, &scene, &["-c:v", "libx264", "-crf", "12", "-pix_fmt", "yuv420p"]);
    app.run(Command::Import(vec![film.clone()])).unwrap();
    common::wait_probes(&mut app);
    let media = common::media_id(&app, &film);
    common::stand::call(&mut app, "add_clip", json!({ "media": media.as_str(), "mode": "append" }));
    let clip = clips(&app, "V1")[0].clone();
    let mask = json!([{ "shape": "ellipse", "x": 18.8, "y": 41.8, "width": 16.0, "height": 28.0 }]);
    let stand = Stand::start(
        Form::Claude,
        script(vec![
            ("track_motion", json!({ "clip": clip, "mask": 0 })),
            ("set_effects", json!({ "clips": [clip], "changes": { "effects": { "masks": mask } } })),
            ("track_motion", json!({ "clip": clip, "mask": 0, "at": 0.0, "way": "forward" })),
        ]),
    );
    talk_to(&mut app, &stand, Form::Claude);
    app.prefs.assistant.at_once = true;
    let mut h = harness(app, Some(rs), SIZE);
    asks(&mut h, "blur the face");
    let (none, failed) = told(&stand, 0, 0);
    assert!(failed && none.contains("Place one on the thing"), "{none}");
    did(&stand, 1, 0);
    let held = did(&stand, 2, 0);
    let p = h.state().doc.project();
    let c = p.clip(&ClipId::from(clip.as_str())).expect("there");
    let track = splice_model::track::Target::Mask(0).of(c).and_then(|m| m.track.clone()).expect("a track");
    let (from, to) = track.spans()[0];
    assert!((to - from).as_secs_f64() > 1.0, "{held}");
    assert!(held.contains("Tracked mask 1 over 48 frames"), "{held}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A title goes along with a thing: a mask that is off is tracked on it, which hides nothing, and the
/// title follows that. All of it is one step.
#[test]
fn a_title_goes_along_with_a_thing_and_nothing_is_hidden() {
    let dir = common::scratch("all-follow");
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    let rate = splice_model::FrameRate::new(24, 1).unwrap();
    app.run(Command::NewProject { name: "Following".into(), width: 640, height: 360, rate }).unwrap();
    let film = dir.join("moving.mp4");
    let scene = splice_testmedia::Moving { thing: &|t| [120.0 + 7.0 * t, 150.0 + t, 1.0, 0.0], ..Default::default() };
    splice_testmedia::moving(&film, &scene, &["-c:v", "libx264", "-crf", "12", "-pix_fmt", "yuv420p"]);
    app.run(Command::Import(vec![film.clone()])).unwrap();
    common::wait_probes(&mut app);
    let media = common::media_id(&app, &film);
    common::stand::call(&mut app, "add_clip", json!({ "media": media.as_str(), "mode": "append" }));
    let clip = clips(&app, "V1")[0].clone();
    let title = common::stand::call(&mut app, "add_title", json!({ "text": "Balloon", "at": 0.0, "length": 2.0 }));
    let title = title["clips"][0]["id"].as_str().unwrap().to_string();
    app.run(Command::Seek(splice_model::Time::ZERO)).unwrap();
    app.doc.editor.end_joined();
    let before = app.doc.project().clone();
    let mask = json!([{ "shape": "ellipse", "x": 18.8, "y": 41.8, "width": 16.0, "height": 28.0, "enabled": false }]);
    let stand = Stand::start(
        Form::Claude,
        script(vec![
            ("follow_track", json!({ "clip": title, "to": clip })),
            ("set_effects", json!({ "clips": [clip], "changes": { "effects": { "masks": mask } } })),
            ("track_motion", json!({ "clip": clip, "mask": 0, "at": 0.0, "way": "forward" })),
            ("follow_track", json!({ "clip": title, "to": clip, "to_mask": 0, "size": true, "turn": false })),
        ]),
    );
    talk_to(&mut app, &stand, Form::Claude);
    let mut h = harness(app, Some(rs), SIZE);
    let asked = asks(&mut h, "let the title follow the balloon");
    assert!(asked.iter().any(|q| q.contains("Let “Balloon” follow the track of mask 1 of “moving.mp4”")), "{asked:?}");
    let (none, failed) = told(&stand, 0, 0);
    assert!(failed && none.contains("use track_motion first"), "{none}");
    (1..4).for_each(|n| drop(did(&stand, n, 0)));
    let p = h.state().doc.project();
    let f = p.clip(&ClipId::from(title.as_str())).unwrap().follow.clone().expect("it follows");
    assert_eq!((f.clip.as_str(), f.target(), f.scale == Some(true)), (clip.as_str(), Target::Mask(0), true));
    let c = p.clip(&ClipId::from(clip.as_str())).unwrap();
    assert_eq!(Target::Mask(0).of(c).unwrap().enabled, Some(false), "nothing of the film is hidden");
    h.state_mut().run(Command::Action(Action::Undo)).unwrap();
    assert_eq!(*h.state().doc.project(), before, "one step");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Pictures go into a folder of their own, with the sequence's timecode in them; what is left in
/// the queue from last time is made or taken off when the user says so to that, also where other
/// changes are made at once.
#[test]
fn pictures_are_made_and_what_was_left_in_the_queue_is_asked_about() {
    let dir = common::scratch("all-pictures");
    let Some((mut app, _)) = gpu_app(&dir) else { return };
    let media = common::media(&dir);
    let cut = |app: &mut SpliceApp| {
        app.run(Command::Import(vec![media.prores.clone()])).expect("import");
        common::wait_probes(app);
        let id = common::media_id(app, &media.prores);
        common::stand::call(app, "add_clip", json!({ "media": id.as_str(), "mode": "append" }));
    };
    let rate = splice_model::FrameRate::new(24, 1).unwrap();
    app.run(Command::NewProject { name: "last week".into(), width: 640, height: 360, rate }).unwrap();
    cut(&mut app);
    saved(&mut app, &dir.join("last week.splice"));
    for name in ["one", "two", "three"] {
        app.queue_export(splice_app::export::ExportSettings::new(name, &dir)).unwrap();
    }
    app.on_exit();
    drop(app);

    let Some((mut app, rs)) = common::gui::gpu_app_started(&dir, false) else { return };
    app.run(Command::NewProject { name: "x".into(), width: 640, height: 360, rate }).unwrap();
    cut(&mut app);
    saved(&mut app, &dir.join("film.splice"));
    std::fs::create_dir_all(dir.join("frames")).unwrap();
    let queue = |a: Value| ("render_queue", a);
    let pictures = json!({ "format": "dpx", "path": dir.join("frames").join(""), "range": "marks" });
    let mut said = script(vec![
        ("get_project", json!({})),
        ("set_sequence", json!({ "start_timecode": "10:00:00:00" })),
        ("set_marks", json!({ "in": 0.5, "out": 0.75 })),
        ("export_video", json!({ "format": "png", "path": dir.join("x"), "loudness": -14.0 })),
        ("export_video", json!({ "format": "exr", "path": dir.join("x"), "color": "hdr_pq" })),
        ("export_video", pictures),
    ]);
    let after = said.len();
    said.extend(script(vec![
        queue(json!({ "action": "remove" })),
        queue(json!({ "action": "remove", "export": 2 })),
        queue(json!({ "action": "start" })),
    ]));
    let stand = Stand::start(Form::Claude, said);
    talk_to(&mut app, &stand, Form::Claude);
    app.prefs.assistant.at_once = true;
    let mut h = harness(app, Some(rs), SIZE);
    step_until(&mut h, "what was left", |a| a.queue.jobs.len() == 3);
    let asked = asks(&mut h, "as DPX pictures, please");
    let folder = dir.join("frames 2");
    let question =
        format!("Export the marked part as {} into the new folder {}", "DPX 10-bit pictures", folder.display());
    assert!(asked.contains(&question), "{asked:?}");
    let left = did(&stand, 0, 0);
    assert_eq!(left.matches("left from last time, not started").count(), 3, "{left}");
    assert!(told(&stand, 3, 0).0.contains("Pictures have no sound"), "{:?}", told(&stand, 3, 0));
    assert!(told(&stand, 4, 0).0.contains("Rec. 709"), "{:?}", told(&stand, 4, 0));
    assert!(did(&stand, 5, 0).contains("newFolderInTheRenderQueue"), "{}", did(&stand, 5, 0));
    step_until(&mut h, "the pictures", |a| a.queue.unfinished() == 0);
    let mut files: Vec<_> = std::fs::read_dir(&folder).unwrap().flatten().map(|e| e.path()).collect();
    files.sort();
    assert_eq!(files.len(), 6, "{files:?}");
    // (In the television's header: 10:00:00:12, two digits to a byte.)
    let first = std::fs::read(&files[0]).unwrap();
    let big = first.starts_with(b"SDPX");
    let code: [u8; 4] = first[1920..1924].try_into().unwrap();
    assert_eq!(if big { u32::from_be_bytes(code) } else { u32::from_le_bytes(code) }, 0x1000_0012);

    let asked = asks(&mut h, "tidy the queue: not the second, and make the others");
    let at = |n: &str| dir.join(format!("{n}.mov")).display().to_string();
    let was = "(left from last time, of “last week” as it was then)";
    assert_eq!(
        asked,
        [
            format!("Take off the render queue, not made: {} {was}", at("two")),
            format!("Export {} {was}, {} {was}", at("one"), at("three")),
        ]
    );
    let gone = did(&stand, after, 0);
    assert_eq!(gone.matches("left from last time").count(), 3, "only what is made: {gone}");
    assert!(!gone.contains("frames"), "{gone}");
    step_until(&mut h, "the two", |a| a.queue.unfinished() == 0);
    assert!(dir.join("one.mov").is_file() && dir.join("three.mov").is_file() && !dir.join("two.mov").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

/// What a camera recorded: its RAW settings are read and set, a log colour space is said, and
/// stand-in files are made and shown.
#[test]
fn the_cameras_own_settings_and_proxies_are_within_reach() {
    let dir = common::scratch("all-camera");
    let spec = splice_raw::fixtures::DngSpec { width: 480, height: 320, iso: Some(800), ..Default::default() };
    let frames = dir.join("A001");
    std::fs::create_dir_all(&frames).unwrap();
    let dng = splice_raw::fixtures::write_sequence(&frames, "A001", 12, &spec).unwrap()[0].clone();
    let mut app = with_clips(&dir);
    app.run(Command::Import(vec![dng.clone()])).unwrap();
    common::wait_probes(&mut app);
    let raw = app.doc.project().media.iter().find(|m| m.raw == Some(true)).expect("a RAW item").id.clone();
    common::stand::call(&mut app, "add_clip", json!({ "media": raw.as_str(), "mode": "append" }));
    let v1 = clips(&app, "V1");
    let (first, clip) = (v1[0].clone(), v1[3].clone());
    let camera = app.doc.project().media[0].id.to_string();
    let stand = Stand::start(
        Form::Claude,
        script(vec![
            ("get_camera_raw", json!({ "clips": [clip] })),
            ("get_camera_raw", json!({ "clips": [first] })),
            ("set_camera_raw", json!({ "clips": [clip], "exposure": 1.0, "kelvin": 4300 })),
            ("set_input_color", json!({ "media": [camera], "color": "sony-slog3-cine" })),
            ("proxies", json!({ "action": "make", "media": [camera], "size": "quarter" })),
            ("proxies", json!({ "action": "show" })),
        ]),
    );
    talk_to(&mut app, &stand, Form::Claude);
    app.prefs.assistant.at_once = true;
    let mut h = window(app);
    asks(&mut h, "set the camera up");
    let facts: Value = serde_json::from_str(&did(&stand, 0, 0)).expect("facts");
    assert_eq!(facts[0]["readBy"], "Splice", "{facts}");
    let (no, failed) = told(&stand, 1, 0);
    assert!(failed && no.contains("no camera RAW"), "{no}");
    did(&stand, 2, 0);
    let p = h.state().doc.project().clone();
    let c = p.clip(&ClipId::from(clip.as_str())).expect("there");
    let set = serde_json::to_value(&c.raw_settings).unwrap();
    assert_eq!((set["exposure"].as_f64(), set["kelvin"].as_f64()), (Some(1.0), Some(4300.0)), "{set}");
    did(&stand, 3, 0);
    assert!(serde_json::to_string(&p.media[0]).unwrap().contains("sony-slog3-cine"));
    did(&stand, 4, 0);
    let on: Value = serde_json::from_str(&did(&stand, 5, 0)).expect("facts");
    assert_eq!(on["monitorsShow"], "proxies where there are some");
    assert!(h.state().prefs.use_proxies);
    step_until(&mut h, "the proxy", |a| a.resolve_media(&a.doc.project().media[0]).is_some_and(|f| f.made.is_some()));
    // One request, one undo step.
    h.state_mut().run(Command::Action(splice_app::keymap::Action::Undo)).unwrap();
    let c = h.state().doc.project().clip(&ClipId::from(clip.as_str())).cloned().expect("there");
    assert!(serde_json::to_value(&c.raw_settings).unwrap()["exposure"].as_f64().unwrap_or(0.0) == 0.0);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Attributes, another clip in a clip's place, the clipboard across a nest, and stepping in and
/// out of it with the chat going on.
#[test]
fn clips_are_replaced_copied_and_carried_into_a_nest() {
    let dir = common::scratch("all-clips");
    let mut app = with_clips(&dir);
    let v1 = clips(&app, "V1");
    let other = common::media_id(&app, &common::media(&dir).h264).to_string();
    let nested = common::stand::call(&mut app, "nest_clips", json!({ "clips": [v1[2]], "name": "Scene" }));
    let nest = app.doc.project().media.iter().find(|m| m.nested_project.is_some()).expect("a nest").id.to_string();
    let _ = nested;
    let stand = Stand::start(
        Form::Claude,
        script(vec![
            ("set_picture", json!({ "clips": [v1[0]], "opacity": 40 })),
            ("set_color", json!({ "clips": [v1[0]], "changes": { "exposure": 0.5 } })),
            ("copy_attributes", json!({ "from": v1[0], "to": [v1[1]], "what": ["color", "opacity"] })),
            ("replace_clip", json!({ "clip": v1[1], "media": other })),
            ("clipboard", json!({ "action": "copy", "clips": [v1[0]] })),
            ("open_sequence", json!({ "nested": nest })),
            ("clipboard", json!({ "action": "paste", "at": 5.0 })),
            ("open_sequence", json!({})),
        ]),
    );
    talk_to(&mut app, &stand, Form::Claude);
    app.prefs.assistant.at_once = true;
    let mut h = window(app);
    assert_eq!(asks(&mut h, "go"), Vec::<String>::new(), "none of it touches files");
    (0..8).for_each(|n| {
        did(&stand, n, 0);
    });
    let p = h.state().doc.project().clone();
    let c = p.clip(&ClipId::from(v1[1].as_str())).expect("kept its place");
    assert_eq!(c.media_id.as_ref().map(|m| m.to_string()), Some(other), "another source");
    let v = serde_json::to_string(&**c).unwrap();
    assert!(v.contains("\"opacity\":40") && v.contains("\"exposure\":0.5"), "with what it had: {v}");
    assert!(h.state().doc.nests.is_empty(), "and out again");
    let inside = p.media.iter().find(|m| m.id.as_str() == nest).and_then(|m| m.nested_project.clone()).unwrap();
    assert!(serde_json::to_value(&inside).unwrap()["clips"].as_array().unwrap().len() > 1, "pasted into it");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The window is set, and the preferences: nothing of the edit changes, and there is no undo step.
#[test]
fn the_window_and_the_preferences_are_set() {
    let dir = common::scratch("all-window");
    let mut app = with_clips(&dir);
    let item = app.doc.project().media[1].id.to_string();
    let (snap, before) = (app.prefs.snapping, app.doc.project().clone());
    let stand = Stand::start(
        Form::Claude,
        script(vec![
            (
                "show",
                json!({ "panel": "mixer", "source": item, "source_in": 0.5, "source_out": 1.5, "snapping": !snap,
                    "zoom": "fit", "playback": "half", "safe_areas": true, "workspace": "assistant" }),
            ),
            ("set_preferences", json!({ "autosave_seconds": 30, "shortcut_for": "Zoom in", "keys": "Ctrl+B" })),
            ("set_preferences", json!({ "shortcut_for": "nothing of the kind" })),
        ]),
    );
    talk_to(&mut app, &stand, Form::Claude);
    app.prefs.assistant.at_once = true;
    let mut h = window(app);
    let asked = asks(&mut h, "set it up");
    assert_eq!(asked.len(), 2, "a panel, snapping and a shortcut, whatever was said of changes: {asked:?}");
    did(&stand, 0, 0);
    assert!(h.state().assistant_alone(), "in a column of its own");
    let (list, failed) = told(&stand, 2, 0);
    assert!(failed && list.contains("There are: "), "{list}");
    let a = h.state();
    assert_eq!((a.prefs.snapping, a.safe_areas, a.prefs.autosave_seconds), (!snap, true, 30));
    assert_eq!(a.source.media.as_ref().map(|m| m.to_string()), Some(item));
    let marks = [a.source.mark_in, a.source.mark_out].map(|t| t.map(|t| (t.as_secs_f64() * 10.0).round()));
    assert_eq!(marks, [Some(5.0), Some(15.0)]);
    assert!(a.keymap_text.contains("= Ctrl+B"), "{}", a.keymap_text);
    assert_eq!(a.doc.project().clips, before.clips);
    assert!(!a.agent.log().contains(&splice_app::agent::Entry::Changed), "no step to undo");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A folder is asked about once in a chat; new files each time, until the user says otherwise with
/// the button; and a new chat begins with nothing allowed.
#[test]
fn a_folder_is_asked_about_once_in_a_chat() {
    let dir = common::scratch("all-folders");
    let media = common::media(&dir);
    let out = dir.join("out");
    std::fs::create_dir_all(&out).unwrap();
    let mut app = common::app(&dir);
    let list = |f: &str| ("export_markers", json!({ "path": out.join(f) }));
    let mut calls = script(vec![
        ("import_files", json!({ "paths": [media.prores] })),
        ("import_files", json!({ "paths": [media.h264] })),
        ("find_files", json!({ "folder": dir })),
        ("add_marker", json!({ "at": 0.0, "name": "One" })),
        list("1.csv"),
        list("2.csv"),
    ]);
    calls.extend(script(vec![list("3.csv"), list("4.csv"), list("4.csv")]));
    calls.extend(script(vec![list("5.csv")]));
    let stand = Stand::start(Form::Claude, calls);
    talk_to(&mut app, &stand, Form::Claude);
    app.prefs.assistant.at_once = true;
    app.show_assistant();
    let mut h = window(app);
    let asked = asks(&mut h, "bring them in");
    assert_eq!(asked.len(), 3, "the folder once, each new file: {asked:?}");
    assert!(asked[0].starts_with("Import camera-a.mov") && asked[1].contains("1.csv") && asked[2].contains("2.csv"));
    h.state_mut().tell_assistant("more lists", false).unwrap();
    step_until(&mut h, "the question", |a| !a.agent.asked().is_empty());
    (0..3).for_each(|_| h.step());
    h.get_by_role_and_label(Role::Button, "Allow for this chat").click();
    h.step();
    assert_eq!(until_idle(&mut h), Vec::<String>::new());
    assert!(out.join("3.csv").is_file() && out.join("4.csv").is_file());
    let (again, failed) = told(&stand, 9, 0);
    assert!(failed, "nothing is written over: {again}");
    h.state_mut().agent.new_chat();
    assert_eq!(asks(&mut h, "one more").len(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

/// What was said is there again when the project is opened the next time, as are earlier chats; the
/// model is told of it; and with the preference for none, nothing is kept.
#[test]
fn a_chat_comes_back_with_its_project() {
    let dir = common::scratch("all-kept");
    let (film, other) = (dir.join("film.splice"), dir.join("other.splice"));
    let chats = dir.join("config/chats");
    let mark = |at: f64| Says::Answer("Marking.", vec![("add_marker", json!({ "at": at, "name": "Joke" }))]);
    let stand = Stand::start(
        Form::Claude,
        vec![
            mark(0.0),
            Says::Answer("The joke is marked.", vec![]),
            Says::Answer("Yes.", vec![]),
            Says::Answer("Another one.", vec![]),
        ],
    );
    let texts = |a: &SpliceApp| format!("{:?}", a.agent.log());
    let mut app = common::app(&dir);
    talk_to(&mut app, &stand, Form::Claude);
    app.prefs.assistant.at_once = true;
    app.show_assistant();
    let mut h = window(app);
    // Said before the project had a file: kept once it has one.
    asks(&mut h, "mark the joke");
    assert!(!chats.exists());
    saved(h.state_mut(), &other);
    saved(h.state_mut(), &film);
    (0..3).for_each(|_| h.step());
    drop(h);

    let mut app = common::app(&dir);
    talk_to(&mut app, &stand, Form::Claude);
    app.show_assistant();
    app.run(Command::Open(film.clone())).expect("opened");
    let mut h = window(app);
    step_until(&mut h, "the chat", |a| texts(a).contains("The joke is marked."));
    asks(&mut h, "is it there?");
    let body = stand.asked()[2].1["messages"].to_string();
    assert!(body.contains("earlier_chat") && body.contains("[done: ") && body.contains("mark the joke"), "{body}");
    // It is on the list, and another begins.
    h.state_mut().prefs.assistant.keep_none = true;
    h.get_by_role_and_label(Role::Button, "New chat").click();
    (0..3).for_each(|_| h.step());
    asks(&mut h, "secret");
    drop(h);
    let kept = |dir: &Path| -> String {
        let folders = std::fs::read_dir(dir).unwrap().flatten().map(|d| d.path());
        let files = folders.flat_map(|d| std::fs::read_dir(d).unwrap().flatten().map(|f| f.path()));
        files.map(|f| std::fs::read_to_string(f).unwrap()).collect()
    };
    assert!(kept(&chats).contains("is it there?") && !kept(&chats).contains("secret"), "{}", kept(&chats));

    // From the list, and off it.
    let mut app = common::app(&dir);
    talk_to(&mut app, &stand, Form::Claude);
    app.show_assistant();
    app.run(Command::Open(film)).expect("opened");
    let mut h = window(app);
    step_until(&mut h, "the chats", |a| a.agent.shelf.chats.len() == 1);
    (0..3).for_each(|_| h.step());
    assert!(h.state().agent.log().is_empty(), "it was ended with New chat: it does not come back by itself");
    h.get_by_label("Chats").click();
    (0..3).for_each(|_| h.step());
    h.get_by_role_and_label(Role::Button, "mark the joke").click();
    (0..3).for_each(|_| h.step());
    assert!(texts(h.state()).contains("The joke is marked."));
    h.get_by_label("Chats").click();
    (0..3).for_each(|_| h.step());
    h.get_by_label("Delete the chat that is open").click();
    (0..3).for_each(|_| h.step());
    drop(h);
    assert!(kept(&chats).matches("mark the joke").count() <= 1, "only the other project's is left: {}", kept(&chats));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Whether something hidden came to light is judged over the whole request: hidden again by a
/// later step it is no news, and left in sight it is.
#[test]
fn what_a_step_uncovered_and_a_later_one_hid_again_is_no_warning() {
    let dir = common::scratch("all-uncovered");
    let mut app = with_clips(&dir);
    let v1 = clips(&app, "V1");
    let window = json!({ "shape": "rectangle", "x": 25, "y": 50, "width": 40, "height": 40 });
    let plate = json!([{ "id": 1, "window": window, "correction": { "mosaic": 12 } }]);
    let hide = json!({ "clips": [v1[0]], "changes": { "secondaries": plate } });
    common::stand::call(&mut app, "set_color", hide.clone());
    let bare = json!({ "from": v1[1], "to": [v1[0]], "what": ["color"] });
    let mut calls = script(vec![("copy_attributes", bare.clone()), ("set_color", hide)]);
    calls.extend(script(vec![("copy_attributes", bare)]));
    let stand = Stand::start(Form::Claude, calls);
    talk_to(&mut app, &stand, Form::Claude);
    app.prefs.assistant.at_once = true;
    let mut h = self::window(app);
    let warned = |h: &App| h.state().status.as_ref().is_some_and(|s| s.error && s.text.contains("visible now"));
    asks(&mut h, "give it the other one's colour, and keep the plate hidden");
    assert!(did(&stand, 0, 0).contains("visible now"), "the model is told: {}", did(&stand, 0, 0));
    did(&stand, 1, 0);
    assert!(!warned(&h), "{:?}", h.state().status.as_ref().map(|s| s.text.clone()));
    asks(&mut h, "and now without");
    assert!(warned(&h), "it is in sight now");
    let _ = std::fs::remove_dir_all(&dir);
}
