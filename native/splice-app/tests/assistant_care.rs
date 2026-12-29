//! What the assistant takes care of: nothing of the user's is replaced, a Stop stops, a question
//! says what the yes is to, the kept chats are each their own, and one request is one step.

mod common;

use std::path::{Path, PathBuf};
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use common::gui::{gpu_app, harness, press, step_until, type_text};
use common::stand::{Form, Says, Stand, asks, call, clips, did, talk_to, told, try_call, until_idle, with_clips};
use egui::accesskit::Role;
use egui::{Key, Modifiers};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable as _;
use serde_json::{Value, json};
use splice_app::agent::{Entry, Step};
use splice_app::app::{SpliceApp, Tab};
use splice_app::commands::Command;
use splice_app::dialogs::Dialog;
use splice_app::export::ExportSettings;
use splice_app::interchange::{Job, OnDisk, Outcome, Saved};
use splice_app::keymap::Action;
use splice_app::queue::State;
use splice_app::workspace;
use splice_model::schema::{ClipKind, TrackRef};

type App = Harness<'static, SpliceApp>;

fn window(app: SpliceApp) -> App {
    let h = harness(app, None, [1600.0, 960.0]);
    h.ctx.set_missing_glyph_policy(egui::MissingGlyphPolicy::Tofu);
    h
}

/// One call after another, each in a round of its own, and a last word.
fn script(calls: Vec<(&'static str, Value)>) -> Vec<Says> {
    let mut all: Vec<Says> = calls.into_iter().map(|c| Says::Answer("", vec![c])).collect();
    all.push(Says::Answer("Done.", vec![]));
    all
}

fn words(n: usize) -> Vec<Says> {
    (0..n).map(|_| Says::Answer("Said.", vec![])).collect()
}

/// A copy of a Premiere project, in `dir`.
fn premiere(dir: &Path) -> PathBuf {
    let to = dir.join("m.prproj");
    let from = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/13_track_mute.prproj");
    std::fs::copy(from, &to).unwrap();
    to
}

fn saved(app: &mut SpliceApp, path: &Path) {
    app.run(Command::SaveAs(path.to_path_buf())).expect("saved");
    common::settle(app);
}

fn steps(h: &mut App) {
    (0..4).for_each(|_| h.step());
}

fn click(h: &mut App, label: &str) {
    h.get_by_role_and_label(Role::Button, label).scroll_to_me();
    steps(h);
    h.get_by_role_and_label(Role::Button, label).click();
    steps(h);
}

/// Opens the assistant's settings, and waits until the service has answered which models it has (this
/// one says nothing to that): it moves what is below, and a click meanwhile meets something else.
fn settings(h: &mut App) {
    let model = h.state().prefs.assistant.model().to_string();
    click(h, &model);
    let by = Instant::now() + Duration::from_secs(60);
    while h.query_by_role_and_label(Role::Button, "Try again").is_none() {
        assert!(Instant::now() < by, "the service is asked for its models");
        h.step();
        std::thread::sleep(Duration::from_millis(5));
    }
    steps(h);
}

/// Sends `words`, says yes to the first question, and gives the time back while what was asked
/// for is under way.
fn under_way(h: &mut App, words: &str) {
    h.state_mut().tell_assistant(words, false).unwrap();
    step_until(h, "the question", |a| !a.agent.asked().is_empty());
    h.state_mut().answer_assistant(true, false);
    for _ in 0..10_000 {
        h.state_mut().take_assistant(None, false);
        if h.state().interchange.is_some() {
            return;
        }
    }
    panic!("nothing was begun");
}

fn quiet(h: &mut App) {
    step_until(h, "the work", |a| a.interchange.is_none());
    std::thread::sleep(Duration::from_millis(300));
    steps(h);
}

/// The kept chats' files, with what is in them.
fn kept(dir: &Path) -> Vec<(PathBuf, String)> {
    let within = |d: &Path| std::fs::read_dir(d).into_iter().flatten().flatten().map(|f| f.path()).collect::<Vec<_>>();
    let mut all: Vec<_> = within(&dir.join("config/chats")).iter().flat_map(|d| within(d)).collect();
    // (Not one that is just being written.)
    all.retain(|f| f.extension().is_some_and(|e| e == "json"));
    all.sort();
    all.into_iter().map(|f| (f.clone(), std::fs::read_to_string(f).unwrap_or_default())).collect()
}

/// Waits until the kept chats are so.
fn kept_so(h: &mut App, dir: &Path, what: &str, so: impl Fn(&[(PathBuf, String)]) -> bool) {
    step_until(h, what, |_| so(&kept(dir)));
}

fn has(h: &App, text: &str) -> bool {
    format!("{:?}", h.state().agent.log()).contains(text)
}

/// Stopped while the edit is handed over, nothing is written afterwards; stopped while another
/// project is read, the open one stays, and so does the chat.
#[test]
fn after_a_stop_nothing_is_written_and_no_project_opens() {
    let dir = common::scratch("care-stop");
    let prproj = premiere(&dir);
    let mut app = with_clips(&dir);
    saved(&mut app, &dir.join("film.splice"));
    let export = json!({ "formats": ["fcpxml"], "folder": dir, "name": "cut" });
    let mut said: Vec<Says> = vec![Says::Answer("", vec![("export_timeline", export)])];
    said.push(Says::Answer("", vec![("open_project", json!({ "path": prproj, "sequence": "Seq A" }))]));
    said.push(Says::Answer("Well.", vec![]));
    let stand = Stand::start(Form::Claude, said);
    talk_to(&mut app, &stand, Form::Claude);
    let mut h = window(app);
    let before = h.state().doc.project().name.clone();

    under_way(&mut h, "hand it over");
    // (At the very moment a job is begun it has written nothing.)
    h.state_mut().stop_assistant();
    let written = dir.join("cut.fcpxml").exists();
    assert_eq!(written, has(&h, "already being written"), "{:?}", h.state().agent.log());
    quiet(&mut h);
    assert_eq!(dir.join("cut.fcpxml").exists(), written);
    assert!(h.state().dialog.is_none(), "no report of it either");

    under_way(&mut h, "open the other one");
    h.state_mut().stop_assistant();
    quiet(&mut h);
    let a = h.state();
    assert_eq!((a.doc.project().name.as_str(), a.doc.foreign.is_none()), (before.as_str(), true));
    assert!(a.dialog.is_none() && has(&h, "hand it over") && has(&h, "open the other one"), "the chat stays");
    asks(&mut h, "and now?");
    let last = stand.asked().last().unwrap().1["messages"].to_string();
    assert!(last.contains("stopped the request before this ran"), "{last}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// At whatever moment it is stopped, what is said is what is so: it was skipped, and nothing comes
/// of it; or it was being written, and what came of that is said once it is known.
#[test]
fn a_stop_says_truthfully_what_was_written() {
    let dir = common::scratch("care-stop-when");
    let mut app = with_clips(&dir);
    saved(&mut app, &dir.join("film.splice"));
    let when = [0, 5, 20, 60, 200];
    let aaf = |n: usize| dir.join(format!("{n}.aaf"));
    let calls =
        (0..when.len()).map(|n| Says::Answer("", vec![("export_aaf", json!({ "path": aaf(n), "copy_sound": true }))]));
    let stand = Stand::start(Form::Claude, calls.collect());
    talk_to(&mut app, &stand, Form::Claude);
    let mut h = window(app);
    for (n, ms) in when.into_iter().enumerate() {
        under_way(&mut h, &format!("turnover {n}"));
        std::thread::sleep(Duration::from_millis(ms));
        h.state_mut().stop_assistant();
        let step = did_steps(&h)[n].clone();
        assert!(step == Step::Skipped || has(&h, "already being written"), "{step:?}");
        quiet(&mut h);
        let there = step != Step::Skipped;
        assert_eq!(did_steps(&h)[n], if there { Step::Done } else { Step::Skipped }, "after {ms} ms");
        assert_eq!((aaf(n).exists(), dir.join(format!("{n} Audio Files")).exists()), (there, there), "after {ms} ms");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// What the steps in the log have come to.
fn did_steps(h: &App) -> Vec<Step> {
    let all = h.state().agent.log().iter();
    all.filter_map(|e| if let Entry::Did { step, .. } = e { Some(step.clone()) } else { None }).collect()
}

fn notes(h: &App) -> String {
    let all = h.state().agent.log().iter();
    all.filter_map(|e| if let Entry::Note { text, .. } = e { Some(format!("{text}\n")) } else { None }).collect()
}

/// A slow disk: what is being written when it is stopped is waited for by nobody. It is said to be
/// still at it, then what came of it, in the panel and to the model, and the document knows it.
#[test]
fn a_stop_does_not_wait_for_what_is_being_written() {
    let dir = common::scratch("care-stop-slow");
    let prproj = premiere(&dir);
    let mut app = common::app(&dir);
    app.run(Command::OpenForeign(prproj.clone(), 0)).unwrap();
    app.wait_background(Duration::from_secs(60));
    app.dialog = None;
    let stand = Stand::start(
        Form::Claude,
        vec![Says::Answer("", vec![("save_to_premiere", json!({}))]), Says::Answer("I see.", vec![])],
    );
    talk_to(&mut app, &stand, Form::Claude);
    app.prefs.assistant.at_once = true;
    let mut h = window(app);
    under_way(&mut h, "save it back");
    let a = h.state_mut();
    a.interchange.as_ref().unwrap().wait(Duration::from_secs(20)).expect("the real one is written");
    let (path, sha256) = (prproj.clone(), splice_nleprojects::cli::sha256_hex(&std::fs::read(&prproj).unwrap()));
    let ((begun, begins), (end, ends)) = (channel(), channel());
    let mut j = Job::stoppable("Saving m.prproj", move |turn| {
        turn.place().unwrap();
        begun.send(()).unwrap();
        ends.recv().unwrap();
        Outcome::PremiereSaved(Ok(Saved { path, disk: OnDisk { sha256, ours: true, backup: None } }), Vec::new())
    });
    j.for_tool = true;
    begins.recv().unwrap();
    a.interchange = Some(j);
    let t = std::time::Instant::now();
    a.stop_assistant();
    assert!(t.elapsed() < Duration::from_millis(500), "{:?}", t.elapsed());
    steps(&mut h);
    assert!(!h.state().agent.busy());
    assert_eq!(did_steps(&h), [Step::Running]);
    assert!(notes(&h).contains("still being finished") && !notes(&h).contains("Saved"), "{}", notes(&h));
    assert!(h.state_mut().run(Command::SavePremiereNow).is_err(), "one after the other");
    end.send(()).unwrap();
    step_until(&mut h, "the end of it", |a| a.interchange.is_none());
    steps(&mut h);
    assert_eq!(did_steps(&h), [Step::Done]);
    assert!(notes(&h).contains("It was already being written: Saved") && !notes(&h).contains("still"), "{}", notes(&h));
    // The file on the disk is known to be this program's: the next save goes into it.
    h.state_mut().run(Command::SavePremiereNow).unwrap();
    step_until(&mut h, "the user's save", |a| a.interchange.is_none());
    assert!(!matches!(h.state().dialog, Some(Dialog::Error(..))), "changed by nobody else");
    asks(&mut h, "well?");
    assert!(did(&stand, 0, 0).contains("while this was being written: Saved"), "{:?}", told(&stand, 0, 0));
    let _ = std::fs::remove_dir_all(&dir);
}

/// What the user opens while a call takes its time drops the rest of the request, which was meant
/// for what was open; what the call came to is still told.
#[test]
fn what_the_user_opens_meanwhile_is_not_what_was_meant() {
    let dir = common::scratch("care-meanwhile");
    let prproj = premiere(&dir);
    std::fs::create_dir_all(dir.join("lib")).unwrap();
    let resolve = common::resolve_library(&dir.join("lib"));
    let drp = resolve.as_ref().map(|made| PathBuf::from(made["drp"].as_str().unwrap()));
    let out = |name: &str| dir.join(name).display().to_string();
    let calls = [
        ("export_timeline", None, json!({ "formats": ["fcpxml"], "folder": dir, "name": "NAME" })),
        ("export_aaf", None, json!({ "path": out("NAME.aaf"), "copy_sound": true })),
        ("save_to_premiere", Some(prproj.clone()), json!({})),
        ("save_to_resolve", drp, json!({ "library": out("lib/library"), "name": "NAME", "allow_unproven": true })),
        ("open_project", None, json!({ "path": prproj, "sequence": "Seq A" })),
    ];
    for (tool, foreign, args) in calls {
        if tool == "save_to_resolve" && foreign.is_none() {
            continue;
        }
        for user in ["project", "nest", "around"] {
            if foreign.is_some() && user == "around" {
                // (From within a nest it does not begin.)
                continue;
            }
            let of = format!("{tool}, {user}");
            let config = dir.join("config");
            let _ = std::fs::remove_dir_all(&config);
            let mut app = with_clips(&dir);
            saved(&mut app, &dir.join("b.splice"));
            if let Some(f) = &foreign {
                app.run(Command::OpenForeign(f.clone(), 0)).unwrap();
                app.wait_background(Duration::from_secs(60));
                app.dialog = None;
            }
            let nest =
                |app: &SpliceApp| Some(app.doc.project().media.iter().find(|m| m.nested_project.is_some())?.id.clone());
            // (A nest of Splice's own cannot be saved back into a Premiere project: that is what is told
            // then.)
            if user != "project" && nest(&app).is_none() {
                let clips = clips(&app, "V1");
                // (Not every clip can be: one has a transition that needs its neighbour.)
                let mut nested =
                    |id: &String| try_call(&mut app, "nest_clips", &json!({ "clips": [id], "name": "Scene" })).is_ok();
                assert!(clips.iter().any(&mut nested), "{of}: {clips:?}");
                app.doc.editor.end_joined();
            }
            let nest = nest(&app);
            saved(&mut app, &dir.join("a.splice"));
            if user == "around" {
                app.run(Command::EnterNest(nest.clone().unwrap())).unwrap();
            }
            let args: Value = serde_json::from_str(&args.to_string().replace("NAME", &of.replace(", ", "-"))).unwrap();
            let mark = ("add_marker", json!({ "at": 0.5, "name": "meant for A" }));
            let one = vec![(tool, args), mark];
            let stand = Stand::start(Form::Claude, vec![Says::Answer("", one), Says::Answer("Done.", vec![])]);
            talk_to(&mut app, &stand, Form::Claude);
            app.prefs.assistant.at_once = true;
            app.dock = workspace::with_assistant();
            let mut h = window(app);
            h.state_mut().tell_assistant("both of them", false).unwrap();
            for _ in 0..20_000 {
                h.state_mut().take_assistant(None, false);
                if !h.state().agent.asked().is_empty() {
                    h.state_mut().answer_assistant(true, false);
                }
                if h.state().interchange.is_some() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            assert!(h.state().interchange.is_some(), "{of}: {:?}", h.state().agent.log());
            let a = h.state_mut();
            match user {
                "project" => a.run(Command::Open(dir.join("b.splice"))).unwrap(),
                "nest" => a.run(Command::EnterNest(nest.unwrap())).unwrap(),
                _ => a.run(Command::ExitNest(0)).unwrap(),
            }
            step_until(&mut h, "the end of it", |a| !a.agent.busy());
            steps(&mut h);
            let a = h.state();
            let everything = format!("{:?}", a.doc.project());
            let log = format!("{:?}", a.agent.log());
            if tool == "open_project" && user != "project" {
                // It opened what it was to open: the request goes on there, and the model is told.
                assert!(a.doc.foreign.is_some() && did_steps(&h)[0] == Step::Done, "{of}: {log}");
                assert_eq!(stand.asked().len(), 2, "{of}");
                continue;
            }
            assert!(!everything.contains("meant for A"), "{of}: {log}");
            assert_eq!(stand.asked().len(), 1, "{of}: the model is not asked to go on");
            if user == "project" {
                assert_eq!(a.doc.path.as_deref(), Some(&*dir.join("b.splice")), "{of}");
                // (Into the library it goes in a second step, which does not begin.)
                let done = !["open_project", "save_to_resolve"].contains(&tool);
                let came = if done { ": done." } else { ": not done." };
                let note = notes(&h);
                assert!(note.contains("in the other one ended with this") && note.contains(came), "{of}: {note}");
                assert!(note.contains("The rest was not done."), "{of}: {note}");
                let why = "opened another project before this was saved to Resolve";
                assert_eq!(note.contains(why), tool == "save_to_resolve", "{of}: {note}");
                // The chat stays with the project it was about.
                kept_so(&mut h, &dir, "it to be kept", |k| k.iter().any(|k| k.1.contains("both of them")));
                let names: Vec<_> =
                    kept(&dir).into_iter().filter(|k| k.1.contains("both of them")).map(|k| k.0).collect();
                assert_eq!(names.len(), 1, "{of}: {names:?}");
                assert!(!has(&h, "both of them"), "{of}");
                h.state_mut().run(Command::Open(dir.join("a.splice"))).unwrap();
                step_until(&mut h, "its chat", |a| format!("{:?}", a.agent.log()).contains("both of them"));
                let steps = did_steps(&h);
                assert_eq!((steps.len(), &steps[1]), (2, &Step::Skipped), "{of}: {steps:?}");
                assert_eq!(steps[0] == Step::Done, done, "{of}: {steps:?}");
            } else {
                assert!(notes(&h).contains("Another sequence is open: the rest was not done."), "{of}: {log}");
                let steps = did_steps(&h);
                let done = tool != "save_to_premiere";
                assert_eq!((steps[0] == Step::Done, &steps[1]), (done, &Step::Skipped), "{of}: {log}");
                assert!(done || matches!(&steps[0], Step::Failed(why) if why.contains("nest")), "{of}: {log}");
                asks(&mut h, "and?");
                assert!(
                    told(&stand, 0, 0).1 != done && told(&stand, 0, 1).0.contains("opened another sequence"),
                    "{of}"
                );
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The same in a project that the chat has opened itself, earlier: a step out of a nest is the user's.
#[test]
fn a_step_out_of_a_nest_is_the_users_also_where_the_chat_opened_the_project() {
    let dir = common::scratch("care-out-of-a-nest");
    let mut app = with_clips(&dir);
    let v1 = clips(&app, "V1");
    call(&mut app, "nest_clips", json!({ "clips": [v1[2]], "name": "Scene" }));
    app.doc.editor.end_joined();
    saved(&mut app, &dir.join("film.splice"));
    saved(&mut app, &dir.join("start.splice"));
    let mut said = script(vec![("open_project", json!({ "path": dir.join("film.splice") }))]);
    let cut = ("remove_ranges", json!({ "ranges": [{ "from": 0.0, "to": 1.0 }], "ripple": true }));
    said.extend(script(vec![("export_aaf", json!({ "path": dir.join("a.aaf"), "copy_sound": true })), cut]));
    let stand = Stand::start(Form::Claude, said);
    talk_to(&mut app, &stand, Form::Claude);
    app.prefs.assistant.at_once = true;
    let mut h = window(app);
    asks(&mut h, "open the film");
    assert_eq!(h.state().doc.path.as_deref(), Some(&*dir.join("film.splice")));
    let nest = h.state().doc.project().media.iter().find(|m| m.nested_project.is_some()).unwrap().id.clone();
    h.state_mut().run(Command::EnterNest(nest)).unwrap();
    steps(&mut h);
    h.state_mut().tell_assistant("hand over, then cut the first second out of this scene", false).unwrap();
    for _ in 0..20_000 {
        h.state_mut().take_assistant(None, false);
        if !h.state().agent.asked().is_empty() {
            h.state_mut().answer_assistant(true, false);
        }
        if h.state().interchange.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(h.state().interchange.is_some(), "{:?}", h.state().agent.log());
    h.state_mut().run(Command::ExitNest(0)).unwrap();
    let film = h.state().doc.project().timeline_end();
    step_until(&mut h, "the end of it", |a| !a.agent.busy());
    assert_eq!(h.state().doc.project().timeline_end(), film, "the film around it is as it was");
    assert!(dir.join("a.aaf").exists() && notes(&h).contains("Another sequence is open: the rest was not done."));
    let _ = std::fs::remove_dir_all(&dir);
}

/// The chat that opened another project goes on there, and is still with the one it was about.
#[test]
fn a_chat_that_opens_another_project_stays_with_the_first_as_well() {
    let dir = common::scratch("care-both");
    let other = dir.join("other.splice");
    let film = dir.join("film.splice");
    let mut said = words(1);
    said.extend(script(vec![("open_project", json!({ "path": other }))]));
    said.extend(words(1));
    said.extend(script(vec![("open_project", json!({ "path": film }))]));
    let stand = Stand::start(Form::Claude, said);
    let mut app = with_clips(&dir);
    saved(&mut app, &other);
    saved(&mut app, &dir.join("film.splice"));
    talk_to(&mut app, &stand, Form::Claude);
    app.prefs.assistant.at_once = true;
    let mut h = window(app);
    steps(&mut h);
    asks(&mut h, "words about the film");
    asks(&mut h, "now open the other one");
    assert_eq!(h.state().doc.path.as_ref(), Some(&other));
    assert!(has(&h, "words about the film"), "it goes on there");
    kept_so(&mut h, &dir, "both", |k| k.len() == 2 && k.iter().all(|k| k.1.contains("now open the other one")));
    // (It comes back a few frames after the project.)
    let back_to = |h: &mut App, project: &Path| {
        h.state_mut().run(Command::Open(project.to_path_buf())).unwrap();
        steps(h);
        step_until(h, "its chat", |a| {
            let log = format!("{:?}", a.agent.log());
            log.contains("words about the film") && log.contains("This chat is from before")
        });
    };
    back_to(&mut h, &film);
    // What is said there from now on is not in the other one's way, whichever comes back to it.
    asks(&mut h, "only said in the film");
    kept_so(&mut h, &dir, "that", |k| k.iter().filter(|k| k.1.contains("only said in the film")).count() == 1);
    back_to(&mut h, &other);
    assert!(!has(&h, "only said in the film"));
    asks(&mut h, "and back to the film");
    assert_eq!(h.state().doc.path.as_ref(), Some(&film));
    // (With the one it came from, and here.)
    kept_so(&mut h, &dir, "both", |k| k.iter().filter(|k| k.1.contains("and back to the film")).count() == 2);
    assert!(kept(&dir).iter().any(|k| k.1.contains("only said in the film")), "{:?}", kept(&dir));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Closing waits for what is being written for the chat as long as that takes, and no longer; by
/// then the exports that are not made are written down for the next start.
#[test]
fn closing_waits_for_the_chats_work_only_as_long_as_it_takes() {
    let dir = common::scratch("care-close");
    let mut app = with_clips(&dir);
    saved(&mut app, &dir.join("film.splice"));
    let export = splice_app::export::ExportSettings::new("film", &dir);
    app.queue_export(export).unwrap();
    let kept = {
        let queue = dir.join("config/queue");
        move || std::fs::read_dir(&queue).into_iter().flatten().flatten().count()
    };
    let (began, begins) = std::sync::mpsc::channel();
    let (say, said) = std::sync::mpsc::channel();
    let mut job = splice_app::interchange::Job::stoppable("Writing", move |turn| {
        turn.place().unwrap();
        began.send(()).unwrap();
        let since = std::time::Instant::now();
        while kept() == 0 && since.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(20));
        }
        say.send(kept() > 0).unwrap();
        splice_app::interchange::Outcome::Turnover(Err("the disk is full".into()))
    });
    job.for_tool = true;
    begins.recv().unwrap();
    app.interchange = Some(job);
    let since = std::time::Instant::now();
    app.on_exit();
    let took = since.elapsed();
    assert!(app.interchange.is_none() && took < Duration::from_secs(10), "{took:?}");
    assert!(said.recv().unwrap(), "the queue is written down first");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Of two looks whose names differ in their capitals each is found by its own; a sound clip has no
/// picture to take noise out of.
#[test]
fn a_title_look_is_found_by_its_exact_name_first() {
    let dir = common::scratch("care-look-names");
    let mut app = with_clips(&dir);
    let title = |app: &mut SpliceApp, color: &str, at: f64| {
        let made = call(app, "add_title", json!({ "text": "Somebody", "at": at }));
        let id = made["clips"][0]["id"].as_str().unwrap().to_string();
        call(app, "set_title", json!({ "clip": id, "style": { "color": color } }));
        id
    };
    let (one, two) = (title(&mut app, "#ff0000", 0.0), title(&mut app, "#00ff00", 3.0));
    call(&mut app, "save_look", json!({ "clip": one, "name": "Mine" }));
    call(&mut app, "save_look", json!({ "clip": two, "name": "mine" }));
    let color = |app: &SpliceApp| {
        format!("{:?}", app.doc.project().clips.iter().find(|c| c.id.as_str() == one).unwrap().title_style)
    };
    for (name, is) in [("mine", "#00ff00"), ("Mine", "#ff0000"), ("MINE", "#ff0000")] {
        call(&mut app, "set_title", json!({ "clip": one, "look": name }));
        assert!(color(&app).contains(is), "{name}: {}", color(&app));
    }
    let sound = clips(&app, "A1")[0].clone();
    let e = try_call(&mut app, "reduce_noise", &json!({ "clip": sound, "on": true })).unwrap_err();
    assert!(e.contains("sound clip"), "{e}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A dialog the user has open while the chat reads a project is not touched: what is wrong in it
/// is no answer to the chat, and the project is opened when it is closed.
#[test]
fn a_dialog_of_the_users_is_not_taken_for_the_answer() {
    let dir = common::scratch("care-dialog");
    let prproj = premiere(&dir);
    let mut app = with_clips(&dir);
    saved(&mut app, &dir.join("film.splice"));
    let stand = Stand::start(
        Form::Claude,
        script(vec![
            ("export_aaf", json!({ "path": dir.join("a.aaf"), "copy_sound": true })),
            ("open_project", json!({ "path": prproj, "sequence": "Seq A" })),
        ]),
    );
    talk_to(&mut app, &stand, Form::Claude);
    let mut h = window(app);
    // Something of the user's fails meanwhile.
    under_way(&mut h, "hand it over and open the other one");
    h.state_mut().show_error("Export failed", "disk full");
    step_until(&mut h, "the next question", |a| !a.agent.asked().is_empty());
    assert!(matches!(&h.state().dialog, Some(Dialog::Error(_, e)) if e == "disk full"), "it is still to be read");
    let report = did(&stand, 0, 0);
    assert!(report.contains("a.aaf") && !report.contains("disk full"), "{report}");
    h.state_mut().dialog = None;

    h.state_mut().answer_assistant(true, false);
    for _ in 0..10_000 {
        h.state_mut().take_assistant(None, false);
        if h.state().interchange.is_some() {
            break;
        }
    }
    let a = h.state_mut();
    a.open_timeline_export();
    let Some(Dialog::TimelineExport(s, _)) = a.dialog.take() else { panic!("the user's own dialog") };
    let e = a.start_timeline_export((*s).clone()).expect_err("one after the other");
    a.dialog = Some(Dialog::TimelineExport(s, Some(e.clone())));
    step_until(&mut h, "the file to be read", |a| a.interchange.is_none());
    steps(&mut h);
    let a = h.state();
    assert!(matches!(&a.dialog, Some(Dialog::TimelineExport(_, Some(t))) if *t == e), "as the user left it");
    assert!(a.agent.busy() && a.doc.foreign.is_none(), "it waits for the user");
    assert_eq!(a.agent.doing(), Some("Waiting until the open dialog is closed…"));
    h.state_mut().dialog = None;
    until_idle(&mut h);
    assert!(did(&stand, 1, 0).contains("is open"));
    assert!(h.state().doc.foreign.is_some());
    let _ = std::fs::remove_dir_all(&dir);
}

/// The sound of a turnover goes into a new folder of its own, which the question names: no
/// recording of the user's is replaced, nor an earlier turnover's.
#[test]
fn a_turnover_replaces_nothing() {
    let dir = common::scratch("care-aaf");
    let mut app = with_clips(&dir);
    saved(&mut app, &dir.join("film.splice"));
    let theirs = [dir.join("Audio Files/camera-a.wav"), dir.join("b Audio Files/camera-a.wav")];
    for f in &theirs {
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(f, b"the user's own").unwrap();
    }
    let turnover = |f: &str| ("export_aaf", json!({ "path": dir.join(f), "copy_sound": true }));
    let stand = Stand::start(Form::Claude, script(vec![turnover("a.aaf"), turnover("b.aaf")]));
    talk_to(&mut app, &stand, Form::Claude);
    let mut h = window(app);
    let asked = asks(&mut h, "two of them");
    let folder = dir.join("a Audio Files");
    assert!(asked[0].contains(&folder.display().to_string()), "{asked:?}");
    did(&stand, 0, 0);
    assert!(dir.join("a.aaf").is_file() && std::fs::read_dir(&folder).unwrap().count() > 0);
    let (no, failed) = told(&stand, 1, 0);
    assert!(failed && no.contains("b Audio Files") && no.contains("nothing is replaced"), "{no}");
    assert!(!dir.join("b.aaf").exists());
    for f in &theirs {
        assert_eq!(std::fs::read(f).unwrap(), b"the user's own", "{f:?}");
        assert_eq!(std::fs::read_dir(f.parent().unwrap()).unwrap().count(), 1);
    }

    // One that appears while it works stays as well, and nothing else is left lying about.
    for copy in [false, true] {
        let to = dir.join(format!("late {copy}.aaf"));
        let a = h.state_mut();
        let mut s = splice_app::interchange::AafSettings::new("x", Path::new(""), a.doc.project().frame_rate);
        (s.path, s.consolidate, s.only_new) = (to.clone(), copy, true);
        s.media_folder = format!("late {copy} Audio Files");
        let sound = dir.join(&s.media_folder);
        a.start_turnover(s).unwrap();
        std::fs::write(&to, b"it came meanwhile").unwrap();
        step_until(&mut h, "the turnover", |a| a.interchange.is_none());
        h.state_mut().dialog = None;
        assert_eq!(std::fs::read(&to).unwrap(), b"it came meanwhile", "copy_sound {copy}");
        assert!(!sound.exists());
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Another service that goes on with a chat is told what was done, and not where the files are:
/// not in a step that was done, nor in why one failed.
#[test]
fn another_service_is_not_told_where_the_files_are() {
    let dir = common::scratch("care-paths");
    let secret = dir.join("Client Acme divorce");
    std::fs::create_dir_all(&secret).unwrap();
    let prproj = premiere(&secret);
    let opened = || {
        let mut app = common::app(&dir);
        app.run(Command::OpenForeign(prproj.clone(), 0)).unwrap();
        app.wait_background(Duration::from_secs(60));
        app.dialog = None;
        app
    };
    let mut app = opened();
    let gone = ("import_captions", json!({ "path": secret.join("not there.srt") }));
    let stand = Stand::start(Form::Claude, script(vec![("save_to_premiere", json!({})), gone]));
    talk_to(&mut app, &stand, Form::Claude);
    let mut h = window(app);
    asks(&mut h, "save it back");
    did(&stand, 0, 0);
    assert!(told(&stand, 1, 0).1, "there is no such file");
    drop(h);

    let other = Stand::start(Form::Chat, words(1));
    let mut app = opened();
    talk_to(&mut app, &other, Form::Chat);
    let mut h = window(app);
    step_until(&mut h, "the chat", |a| a.agent.log().iter().any(|e| matches!(e, Entry::You { .. })));
    asks(&mut h, "thanks");
    let hears = other.asked()[0].1["messages"].to_string();
    assert!(hears.contains("save it back") && hears.contains("[done: ") && hears.contains("m.prproj"), "{hears}");
    assert!(hears.contains("[refused: ") && hears.contains("not there.srt"), "{hears}");
    assert!(!hears.contains("Client Acme"), "{hears}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// "Ask before changes" switched off is no leave to keep the work less safe or to put the panels
/// elsewhere; and the panels can be had back as they were.
#[test]
fn autosave_and_the_panels_are_always_asked_about() {
    let dir = common::scratch("care-asked");
    let mut app = with_clips(&dir);
    let every = app.prefs.autosave_seconds;
    assert!(every > 1);
    let stand = Stand::start(
        Form::Claude,
        script(vec![
            ("set_preferences", json!({ "autosave_seconds": 0 })),
            ("set_preferences", json!({ "autosave_seconds": every + 1 })),
            ("set_preferences", json!({ "autosave_seconds": every - 1 })),
            ("show", json!({ "workspace": "classic" })),
            ("show", json!({ "panel": "mixer" })),
        ]),
    );
    talk_to(&mut app, &stand, Form::Claude);
    app.prefs.assistant.at_once = true;
    app.dock = workspace::with_assistant();
    let mut h = window(app);
    h.state_mut().tell_assistant("tidy up", false).unwrap();
    let mut asked = Vec::new();
    loop {
        step_until(&mut h, "a question", |a| !a.agent.busy() || !a.agent.asked().is_empty());
        let Some(q) = h.state().agent.asked().first().map(|q| q.0.to_string()) else { break };
        let yes = q.contains("panels");
        asked.push(q);
        h.state_mut().answer_assistant(yes, false);
    }
    assert_eq!(asked.len(), 3, "{asked:?}");
    assert!(
        asked[0].contains("no autosaving any more") && asked[1].contains(&format!("every {} s", every + 1)),
        "{asked:?}"
    );
    assert_eq!(h.state().prefs.autosave_seconds, every - 1, "more often is no danger");
    assert!(h.state().prefs.classic && !h.state().assistant_alone());
    // (The chat it is asked in stays to be seen.)
    let front = |a: &SpliceApp, t: Tab| {
        let at = a.dock.find_tab(&t).expect("there");
        a.dock.leaf(at.node_path()).expect("a leaf").active == at.tab
    };
    assert!(front(h.state(), Tab::Mixer) || front(h.state(), Tab::Assistant));

    h.get_by_label("Window").click();
    steps(&mut h);
    click(&mut h, "Workspace: as it was before");
    assert!(h.state().assistant_alone() && !h.state().prefs.classic);
    let _ = std::fs::remove_dir_all(&dir);
}

/// With another layout asked for in the chat, the chat is in front afterwards.
#[test]
fn the_chat_is_in_front_after_the_panels_were_laid_out() {
    let dir = common::scratch("care-front");
    let stand = Stand::start(Form::Claude, script(vec![("show", json!({ "workspace": "classic" }))]));
    let mut app = with_clips(&dir);
    app.dock = workspace::with_assistant();
    talk_to(&mut app, &stand, Form::Claude);
    let mut h = window(app);
    asks(&mut h, "without the column");
    let dock = &h.state().dock;
    let at = dock.find_tab(&Tab::Assistant).expect("there");
    assert_eq!(dock.leaf(at.node_path()).expect("a leaf").active, at.tab);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A question says every file and folder that is written, by the names they get, and every leave
/// that is given with it. (All of them are answered with no.)
#[test]
fn a_question_says_all_that_the_yes_is_to() {
    let dir = common::scratch("care-questions");
    let mut app = with_clips(&dir);
    app.run(Command::AddCaption).unwrap();
    app.doc.editor.end_joined();
    let film = dir.join("film.splice");
    saved(&mut app, &film);
    let at = |f: &str| dir.join(f).display().to_string();
    std::fs::create_dir_all(dir.join("stills")).unwrap();
    let cases = [
        (
            "export_video",
            json!({ "preset": "prores_master", "path": at("show.v2"), "caption_files": ["srt", "vtt"] }),
            vec![at("show.v2.mov"), "show.v2.srt".into(), "show.v2.vtt".into()],
        ),
        // (Pictures get a folder of their own, by the name it will have.)
        (
            "export_video",
            json!({ "format": "png", "path": dir.join("stills").join("") }),
            vec![format!("into the new folder {}", at("stills 2"))],
        ),
        (
            "export_timeline",
            json!({ "formats": ["edl", "fcp7_xml"], "folder": at(""), "name": "x", "sound_edl": true }),
            vec!["x.xml".into(), "x-V1.edl".into(), "x-A1.edl".into(), "x-REPORT.txt".into()],
        ),
        ("export_aaf", json!({ "path": at("m.aaf"), "copy_sound": true }), vec![at("m.aaf"), at("m Audio Files")]),
        ("save_project", json!({}), vec![at("film.splice")]),
        (
            "save_to_resolve",
            json!({ "library": at(""), "name": "n", "allow_unverified_media": true, "allow_unproven": true,
                "template": at("Project.db"), "user": "bob", "path_map": "/a => /b" }),
            vec![
                "“n”".into(),
                at("Project.db"),
                "bob".into(),
                "/a => /b".into(),
                "could not be checked".into(),
                "not yet proven".into(),
            ],
        ),
        ("save_to_resolve", json!({ "library": at(""), "name": "n" }), vec!["“n”".into()]),
        ("proxies", json!({ "action": "make" }), vec![at("config")]),
    ];
    let stand = Stand::start(Form::Claude, script(cases.iter().map(|c| (c.0, c.1.clone())).collect()));
    talk_to(&mut app, &stand, Form::Claude);
    let mut h = window(app);
    h.state_mut().tell_assistant("all of it", false).unwrap();
    for (tool, args, says) in &cases {
        step_until(&mut h, tool, |a| !a.agent.asked().is_empty());
        let q = h.state().agent.asked()[0].0.to_string();
        for part in says {
            assert!(q.contains(part.as_str()), "{tool} {args}: {part} is not in: {q}");
        }
        assert_eq!(q.contains("allowed"), args["allow_unproven"] == true, "{q}");
        h.state_mut().answer_assistant(false, false);
        step_until(&mut h, "the answer to be taken", |a| a.agent.asked().is_empty());
    }
    step_until(&mut h, "the end", |a| !a.agent.busy());
    let _ = std::fs::remove_dir_all(&dir);
}

/// What an export shows that is not where it was put is said by the program, whatever the model says or
/// leaves out: for a movie, for pictures, and for one in the queue.
#[test]
fn a_question_names_what_lost_its_place() {
    let dir = common::scratch("care-lost");
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    let media = common::media(&dir);
    app.run(Command::Import(vec![media.prores.clone()])).expect("import");
    common::wait_probes(&mut app);
    let id = common::media_id(&app, &media.prores);
    call(&mut app, "add_clip", json!({ "media": id.as_str(), "mode": "append" }));
    let clip = clips(&app, "V1")[0].clone();
    // Its corners crossed, as an older file may have them.
    let pin = splice_model::pin::Pin { x1: Some(150.0), y1: Some(150.0), ..Default::default() };
    app.edit(|p, ctx, _| splice_app::grade::edit_clip(p, &clip, ctx, |c| c.corner_pin = Some(pin.clone()))).unwrap();
    saved(&mut app, &dir.join("film.splice"));
    let movie = |f: &str, agreed: bool| {
        let mut a = json!({ "preset": "prores_master", "path": dir.join(f), "width": 320 });
        if agreed {
            a["lost_agreed"] = json!(true);
        }
        ("export_video", a)
    };
    let pictures = json!({ "format": "png", "path": dir.join("stills"), "width": 320, "lost_agreed": true });
    // Without a word of it; then with the flag; then pictures, with the flag at once.
    let mut said = script(vec![movie("one.mov", false)]);
    said.push(Says::Answer("", vec![movie("one.mov", true), ("render_queue", json!({ "action": "cancel" }))]));
    said.push(Says::Answer("Done.", vec![]));
    said.extend(script(vec![("render_queue", json!({ "action": "retry" }))]));
    said.extend(script(vec![("export_video", pictures)]));
    said.extend(script(vec![movie("in-folder.mov", true)]));
    said.extend(script(vec![movie("again.mov", true)]));
    said.extend(script(vec![movie("two.mov", true)]));
    said.extend(script(vec![("render_queue", json!({ "action": "start" }))]));
    let stand = Stand::start(Form::Claude, said);
    talk_to(&mut app, &stand, Form::Claude);
    // (Whatever else is done at once: to this only the user can agree.)
    app.prefs.assistant.at_once = true;
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    let names = |q: &str| q.contains("on V1: Its corners cross each other") && q.contains("not where it was put");
    let asked = asks(&mut h, "export it");
    assert!(!asked.iter().any(|q| names(q)), "{asked:?}");
    let (why, failed) = told(&stand, 0, 0);
    assert!(failed && why.ends_with("Export it like this?"), "{why}");
    let asked = asks(&mut h, "yes, and stop it");
    assert!(names(&asked[0]), "{asked:?}");
    step_until(&mut h, "the cancelled one", |a| a.queue.unfinished() == 0);
    h.state_mut().prefs.assistant.at_once = false;
    let asked = asks(&mut h, "after all");
    assert!(names(&asked[0]) && asked[0].contains("one.mov"), "{asked:?}");
    step_until(&mut h, "the export", |a| a.queue.unfinished() == 0);
    h.state_mut().prefs.assistant.at_once = true;
    let asked = asks(&mut h, "and pictures");
    assert!(names(&asked[0]) && asked[0].contains("stills"), "{asked:?}");
    step_until(&mut h, "the pictures", |a| a.queue.unfinished() == 0);
    assert!(dir.join("one.mov").is_file() && dir.join("stills").is_dir());
    // Also in a folder where new files are not asked about any more.
    h.state_mut().tell_assistant("into this folder, always", false).expect("sent");
    step_until(&mut h, "the question", |a| !a.agent.asked().is_empty());
    h.state_mut().answer_assistant(true, true);
    step_until(&mut h, "the end", |a| !a.agent.busy() && a.queue.unfinished() == 0);
    let asked = asks(&mut h, "again");
    assert!(asked.len() == 1 && names(&asked[0]), "{asked:?}");
    step_until(&mut h, "the export", |a| a.queue.unfinished() == 0);
    // Nothing is lost any more: nothing is said of it.
    let off = |c: &mut splice_model::schema::Clip| c.corner_pin = None;
    h.state_mut().edit(|p, ctx, _| splice_app::grade::edit_clip(p, &clip, ctx, off)).unwrap();
    let asked = asks(&mut h, "once more");
    assert!(!asked.is_empty() && !asked[0].contains("where it was put"), "{asked:?}");
    step_until(&mut h, "the last", |a| a.queue.unfinished() == 0);
    // One that was left from last time is of the project as it was then: what is lost in it is said.
    let kept = h.state().queue.jobs.iter().position(|j| j.settings.path.ends_with("again.mov")).unwrap();
    h.state_mut().queue.jobs[kept].state = splice_app::queue::State::Kept;
    let asked = asks(&mut h, "and what is left from last time");
    assert!(names(&asked[0]) && asked[0].contains("again.mov"), "{asked:?}");
    step_until(&mut h, "what was left", |a| a.queue.unfinished() == 0);
    let _ = std::fs::remove_dir_all(&dir);
}

/// What is asked for of an export and its queue is done: the captions beside it, and no second
/// try where a file has come in the way.
#[test]
fn captions_go_beside_an_export_and_a_retry_replaces_nothing() {
    let dir = common::scratch("care-export");
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    let media = common::media(&dir);
    app.run(Command::Import(vec![media.prores.clone()])).expect("import");
    common::wait_probes(&mut app);
    let id = common::media_id(&app, &media.prores);
    call(&mut app, "add_clip", json!({ "media": id.as_str(), "mode": "append" }));
    app.run(Command::AddCaption).unwrap();
    saved(&mut app, &dir.join("film.splice"));
    let to = |f: &str| {
        (
            "export_video",
            json!({ "preset": "prores_master", "path": dir.join(f), "width": 320, "caption_files": ["vtt"] }),
        )
    };
    let mut said = script(vec![to("one.mov")]);
    // (Cancelled in the same breath: it cannot be done by then.)
    said.push(Says::Answer("", vec![to("two.mov"), ("render_queue", json!({ "action": "cancel" }))]));
    said.push(Says::Answer("Done.", vec![]));
    said.extend(script(vec![("render_queue", json!({ "action": "retry" }))]));
    said.extend(script(vec![("render_queue", json!({ "action": "retry" }))]));
    let stand = Stand::start(Form::Claude, said);
    talk_to(&mut app, &stand, Form::Claude);
    app.prefs.assistant.at_once = true;
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    let asked = asks(&mut h, "export it");
    assert!(asked[0].contains("one.vtt"), "{asked:?}");
    step_until(&mut h, "the export", |a| a.queue.unfinished() == 0);
    assert!(dir.join("one.mov").is_file() && dir.join("one.vtt").is_file());
    asks(&mut h, "another, and stop it");
    step_until(&mut h, "the cancelled one", |a| a.queue.unfinished() == 0);
    assert_eq!(h.state().queue.jobs[1].state, State::Cancelled);
    assert!(!dir.join("two.mov").exists());
    std::fs::write(dir.join("two.mov"), b"the user's own").unwrap();
    asks(&mut h, "do it after all");
    step_until(&mut h, "the end", |a| a.queue.unfinished() == 0);
    assert!(matches!(h.state().queue.jobs[1].state, State::Failed(..)), "{:?}", h.state().queue.jobs[1].state);
    asks(&mut h, "and again");
    let (why, failed) = told(&stand, 6, 0);
    assert!(failed && why.contains("Files are there that it would replace"), "{why}");
    assert_eq!(h.state().queue.unfinished(), 0);
    assert_eq!(std::fs::read(dir.join("two.mov")).unwrap(), b"the user's own");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A saved look is renamed and deleted by its name, and a file's text goes into a title.
#[test]
fn looks_are_tidied_and_a_title_takes_a_files_text() {
    let dir = common::scratch("care-looks");
    let mut app = with_clips(&dir);
    let clip = clips(&app, "V1")[0].clone();
    call(&mut app, "set_color", json!({ "clips": [clip], "changes": { "exposure": 0.2 } }));
    let title = call(&mut app, "add_title", json!({ "text": "x", "at": 0.0 }))["clips"][0]["id"].clone();
    app.doc.editor.end_joined();
    std::fs::write(dir.join("credits.txt"), "Directed by\nNobody").unwrap();
    let look = |a: Value| ("manage_look", a);
    let stand = Stand::start(
        Form::Claude,
        script(vec![
            ("save_look", json!({ "clip": clip, "name": "Warm" })),
            ("save_look", json!({ "clip": clip, "name": "Cold" })),
            look(json!({ "name": "Warm", "rename_to": "Evening" })),
            look(json!({ "name": "Cold", "delete": true })),
            look(json!({ "name": "Warm", "delete": true })),
            ("load_title_text", json!({ "clip": title, "path": dir.join("credits.txt") })),
        ]),
    );
    talk_to(&mut app, &stand, Form::Claude);
    let mut h = window(app);
    let asked = asks(&mut h, "tidy my looks, and the credits");
    assert!(asked.iter().any(|q| q.contains("Delete the saved look “Cold” for good")), "{asked:?}");
    let looks = splice_app::grade_looks::list(&dir.join("config/looks"));
    assert_eq!(looks.iter().map(|l| l.name.as_str()).collect::<Vec<_>>(), ["Evening"]);
    let (gone, failed) = told(&stand, 4, 0);
    assert!(failed && gone.contains("no saved look “Warm”"), "{gone}");
    did(&stand, 5, 0);
    assert!(serde_json::to_string(&h.state().doc.project().clips).unwrap().contains("Directed by"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A title's whole look is put on by its name, kept for later, and deleted when the user says so.
#[test]
fn title_looks_are_put_on_kept_and_deleted() {
    let dir = common::scratch("care-title-looks");
    let mut app = with_clips(&dir);
    let title = |app: &mut SpliceApp, at: f64| {
        let made = call(app, "add_title", json!({ "text": "Somebody", "at": at }));
        made["clips"][0]["id"].as_str().unwrap().to_string()
    };
    let (one, two) = (title(&mut app, 0.0), title(&mut app, 3.0));
    app.doc.editor.end_joined();
    let mine = json!({ "clip": one, "look": "lower third", "style": { "color": "#ffcc00" } });
    let delete = json!({ "name": "Mine", "delete": true, "title": true });
    let stand = Stand::start(
        Form::Claude,
        script(vec![
            ("set_title", mine),
            ("save_look", json!({ "clip": one, "name": " Mine " })),
            ("save_look", json!({ "clip": two, "name": "Mine" })),
            ("get_project", json!({})),
            ("set_title", json!({ "clip": two, "look": "Mine" })),
            ("set_title", json!({ "clip": two, "look": "Nobody's" })),
            ("manage_look", delete.clone()),
            ("manage_look", delete),
        ]),
    );
    talk_to(&mut app, &stand, Form::Claude);
    app.prefs.assistant.at_once = true;
    let mut h = window(app);
    let depth = h.state().doc.editor.undo_depth();
    let asked = asks(&mut h, "all my names the same");
    // Only what outlasts the project is asked about here.
    assert_eq!(asked.len(), 4, "{asked:?}");
    assert!(asked[0].contains("Keep the look of") && asked[2].contains("Delete the saved title look “Mine” for good"));
    for (n, why) in [(2, "already"), (5, "no title look “Nobody's”"), (7, "no saved title look “Mine”")] {
        let (e, failed) = told(&stand, n, 0);
        assert!(failed && e.contains(why), "{n}: {e}");
    }
    assert!(did(&stand, 3, 0).contains("\"savedTitleLooks\":[\"Mine\"]"), "{}", did(&stand, 3, 0));
    let a = h.state();
    let style = |id: &str| a.doc.project().clip(id).unwrap().title_style.clone().unwrap();
    assert_eq!(style(&one), style(&two), "all of it");
    let lower = splice_app::title_looks::built_in().into_iter().find(|l| l.0 == "Lower third").unwrap().1;
    assert_eq!((&style(&two)["y"], &style(&two)["color"]), (&lower["y"], &json!("#ffcc00")));
    assert!(a.prefs.title_looks.is_empty());
    assert_eq!(a.doc.editor.undo_depth(), depth + 1);
    // Where there is no window the user's preferences are left alone.
    let a = h.state_mut();
    a.agent.outside.alone = Some(false);
    let e = try_call(a, "save_look", &json!({ "clip": two, "name": "Another" })).unwrap_err();
    assert!(e.contains("only in Splice's window") && a.prefs.title_looks.is_empty(), "{e}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The File menu's turnover replaces only what an earlier one of that name has made, once the user
/// has said so; where something else is in its folder, that stays and it takes another.
#[test]
fn the_dialogs_turnover_replaces_only_an_earlier_ones_sound() {
    let dir = common::scratch("care-dialog-aaf");
    let mut app = with_clips(&dir);
    saved(&mut app, &dir.join("film.splice"));
    let out = dir.join("out");
    let theirs = [out.join("Audio Files/camera-a.wav"), out.join("mix Audio Files/camera-a.wav")];
    for f in &theirs {
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(f, b"the user's own").unwrap();
    }
    // (A folder that is reached through a link is the same one.)
    let to = dir.join("link");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&out, &to).unwrap();
    let to = if to.exists() { to } else { out.clone() };
    let mut s = splice_app::interchange::AafSettings::new("mix", &to, app.doc.project().frame_rate);
    s.consolidate = true;
    let mut h = window(app);
    let there = |h: &App, label: &str| h.query_by_role_and_label(Role::Button, label).is_some();
    let write = |h: &mut App, asks: &[&str], yes: &str| {
        h.state_mut().dialog = Some(Dialog::Aaf(Box::new(s.clone()), None));
        steps(h);
        click(h, "Write AAF");
        if !asks.is_empty() {
            common::gui::shoot(h, "aaf-asks");
        }
        for a in asks {
            assert!(h.query_by_label_contains(a).is_some(), "{a}");
        }
        assert_eq!((there(h, "Replace"), there(h, "Go on")), (yes == "Replace", yes == "Go on"), "{asks:?}");
        if !yes.is_empty() {
            assert!(h.state().interchange.is_none(), "not before the yes");
            click(h, yes);
        }
        step_until(h, "the turnover", |a| a.interchange.is_none());
        assert!(matches!(h.state().dialog, Some(Dialog::TurnoverDone(_))), "{asks:?}");
        h.state_mut().dialog = None;
        steps(h);
    };
    let sound = out.join("mix Audio Files 2/camera-a.wav");
    write(&mut h, &["The folder “mix Audio Files” is there already", "the new folder “mix Audio Files 2”"], "Go on");
    // (Not each byte: when it was written is in it.)
    let long = |f: &Path| std::fs::metadata(f).unwrap().len();
    let first = long(&sound);
    // Once more: its own sound is replaced, the .aaf as well, with one yes.
    write(
        &mut h,
        &["the earlier turnover's folder “mix Audio Files 2”", "mix.aaf already exists. Replace it?"],
        "Replace",
    );
    assert_eq!(long(&sound), first);
    assert!(!out.join("mix Audio Files 3").exists());
    // The user's own way with one of them makes it the user's, also after the yes.
    let mut late = s.clone();
    late.place = Some(splice_app::turnovers::place(&dir.join("config"), &out, "mix Audio Files").unwrap());
    late.path = out.join("mix.aaf");
    late.replace = Some(late.path.clone());
    std::fs::write(&sound, b"cleaned up").unwrap();
    let e = splice_app::interchange::turnover(h.state().doc.project(), Some(&dir), &late).map(|_| ()).unwrap_err();
    assert!(e.contains("camera-a.wav was changed") && std::fs::read(&sound).unwrap() == b"cleaned up", "{e}");
    std::fs::remove_file(out.join("mix.aaf")).unwrap();
    write(&mut h, &["the new folder “mix Audio Files 3”"], "Go on");
    assert_eq!(std::fs::read(&sound).unwrap(), b"cleaned up");
    for f in &theirs {
        assert_eq!(std::fs::read(f).unwrap(), b"the user's own", "{f:?}");
        assert_eq!(std::fs::read_dir(f.parent().unwrap()).unwrap().count(), 1);
    }
    // Where nothing is in the way nothing is asked.
    std::fs::remove_dir_all(out.join("mix Audio Files")).unwrap();
    std::fs::remove_file(out.join("mix.aaf")).unwrap();
    write(&mut h, &[], "");
    assert_eq!(long(&out.join("mix Audio Files/camera-a.wav")), first);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A chat window over a saved project.
fn chatting(dir: &Path, stand: &Stand, first: bool) -> App {
    let film = dir.join("film.splice");
    let mut app = if first { with_clips(dir) } else { common::app(dir) };
    if first {
        saved(&mut app, &film);
    } else {
        app.run(Command::Open(film)).unwrap();
    }
    talk_to(&mut app, stand, Form::Claude);
    app.dock = workspace::with_assistant();
    let mut h = window(app);
    steps(&mut h);
    h
}

/// Deleted chats stay deleted, the one that goes on as well: what is said after that is a chat
/// that begins there.
#[test]
fn deleted_chats_do_not_come_back() {
    let dir = common::scratch("care-delete");
    let stand = Stand::start(Form::Claude, words(9));
    let mut h = chatting(&dir, &stand, true);
    asks(&mut h, "alpha");
    kept_so(&mut h, &dir, "it to be kept", |k| k.len() == 1);
    settings(&mut h);
    click(&mut h, "Delete all kept chats…");
    click(&mut h, "Delete them");
    kept_so(&mut h, &dir, "it to be deleted", |k| k.is_empty());
    click(&mut h, "Done");
    assert!(has(&h, "alpha"), "it is still to be read here");
    asks(&mut h, "beta");
    kept_so(&mut h, &dir, "what is new", |k| k.len() == 1 && k[0].1.contains("beta"));
    assert!(!kept(&dir)[0].1.contains("alpha"), "{:?}", kept(&dir));
    click(&mut h, "New chat");
    drop(h);
    let k = kept(&dir);
    assert!(k.len() == 1 && !k[0].1.contains("alpha"), "{k:?}");

    // Nor one that was deleted with nothing said after it.
    let mut h = chatting(&dir, &stand, false);
    asks(&mut h, "gamma");
    settings(&mut h);
    click(&mut h, "Delete all kept chats…");
    click(&mut h, "Delete them");
    click(&mut h, "Done");
    click(&mut h, "New chat");
    drop(h);
    assert!(kept(&dir).is_empty(), "{:?}", kept(&dir));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Each chat has a file of its own, also when for a while none were to be kept.
#[test]
fn a_later_chat_does_not_take_an_earlier_ones_place() {
    let dir = common::scratch("care-none");
    let stand = Stand::start(Form::Claude, words(3));
    let mut h = chatting(&dir, &stand, true);
    asks(&mut h, "the first");
    h.state_mut().prefs.assistant.keep_none = true;
    click(&mut h, "New chat");
    asks(&mut h, "a secret");
    h.state_mut().prefs.assistant.keep_none = false;
    click(&mut h, "New chat");
    asks(&mut h, "a later one");
    drop(h);
    let k = kept(&dir);
    assert_eq!(k.len(), 2, "{k:?}");
    assert!(k[0].1.contains("the first") && k[1].1.contains("a later one"), "{k:?}");
    assert!(!k.iter().any(|k| k.1.contains("a secret")));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Two windows on one project: a chat goes on in one of them, the other can go on with a copy,
/// and nothing that was said in either is lost.
#[test]
fn two_windows_never_write_the_same_chat() {
    let dir = common::scratch("care-two");
    let stand = Stand::start(Form::Claude, words(9));
    let mut h = chatting(&dir, &stand, true);
    asks(&mut h, "the start");
    kept_so(&mut h, &dir, "it to be kept", |k| k.len() == 1);
    let mut k = chatting(&dir, &stand, false);
    step_until(&mut k, "the list", |a| a.agent.shelf.chats.len() == 1);
    steps(&mut k);
    assert!(k.state().agent.log().is_empty(), "it goes on in the other window");
    k.get_by_label("Chats").click();
    steps(&mut k);
    click(&mut k, "the start");
    assert!(has(&k, "the start") && has(&k, "open in another window"), "{:?}", k.state().agent.log());
    asks(&mut k, "from the second");
    asks(&mut h, "from the first");
    kept_so(&mut h, &dir, "both", |k| k.len() == 2 && k.iter().any(|k| k.1.contains("from the first")));
    let files = kept(&dir);
    let of = |w: &str| files.iter().position(|k| k.1.contains(w)).expect("kept");
    assert_ne!(of("from the first"), of("from the second"), "{files:?}");

    // Deleted in one of them it does not come back out of the other; what is said there then does.
    let first = files[of("from the first")].0.clone();
    std::fs::remove_file(&first).unwrap();
    asks(&mut h, "after that");
    asks(&mut h, "and that");
    drop((h, k));
    let files = kept(&dir);
    assert!(!files.iter().any(|k| k.1.contains("from the first")) && !first.exists(), "{files:?}");
    assert!(files.iter().any(|k| k.1.contains("and that")), "{files:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// What was written and waits its turn is the user's: another chat gives it back.
#[test]
fn a_new_chat_gives_the_waiting_message_back() {
    let dir = common::scratch("care-waiting");
    let stand = Stand::start(Form::Claude, vec![Says::Hangs("Well")]);
    let mut h = chatting(&dir, &stand, true);
    h.state_mut().tell_assistant("go", false).unwrap();
    step_until(&mut h, "it to write", |a| a.agent.doing() == Some("Writing…"));
    h.state_mut().show_assistant();
    steps(&mut h);
    type_text(&mut h, "a long careful message");
    press(&mut h, Modifiers::NONE, Key::Enter);
    steps(&mut h);
    assert_eq!(h.state().agent.view.draft, "", "it waits");
    click(&mut h, "New chat");
    assert_eq!(h.state().agent.view.draft, "a long careful message");
    assert!(!h.state().agent.busy() && h.state().agent.log().is_empty() && stand.asked().len() == 1);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Another model is told what was said in words, not in the form of the one before.
#[test]
fn another_model_gets_the_chat_in_words() {
    let dir = common::scratch("care-model");
    let mut said = script(vec![("get_project", json!({}))]);
    said.extend(words(1));
    let stand = Stand::start(Form::Claude, said);
    let mut h = chatting(&dir, &stand, true);
    asks(&mut h, "how long is it?");
    settings(&mut h);
    h.ctx.memory_mut(|m| m.request_focus(egui::Id::unique("assistant-model")));
    steps(&mut h);
    let other = format!("{}-b", h.state().prefs.assistant.model());
    type_text(&mut h, "-b");
    press(&mut h, Modifiers::NONE, Key::Enter);
    steps(&mut h);
    assert_eq!(h.state().prefs.assistant.model(), other.as_str());
    click(&mut h, "Done");
    asks(&mut h, "and now?");
    let body = stand.asked().pop().unwrap().1;
    assert_eq!(body["model"], other.as_str());
    let hears = body["messages"].to_string();
    assert!(hears.contains("earlier_chat") && hears.contains("how long is it?"), "{hears}");
    assert!(!hears.contains("tool_use") && !hears.contains("tool_result"), "{hears}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A click on Apply leaves the keyboard with the field: letters are no shortcuts then.
#[test]
fn after_apply_letters_go_into_the_field() {
    let dir = common::scratch("care-focus");
    let mark = |at: f64| Says::Answer("", vec![("add_marker", json!({ "at": at, "name": "a" }))]);
    let last = || Says::Answer("Well.", vec![]);
    let stand = Stand::start(Form::Claude, vec![mark(1.0), last(), mark(1.5), last()]);
    let mut h = chatting(&dir, &stand, true);
    for (button, letters) in [("Apply", "m one"), ("Skip", "m two")] {
        h.state_mut().tell_assistant("mark it", false).unwrap();
        step_until(&mut h, "the question", |a| !a.agent.asked().is_empty());
        steps(&mut h);
        click(&mut h, button);
        step_until(&mut h, "the end", |a| !a.agent.busy());
        steps(&mut h);
        let depth = h.state().doc.editor.undo_depth();
        press(&mut h, Modifiers::NONE, Key::M);
        type_text(&mut h, letters);
        steps(&mut h);
        assert_eq!(
            (h.state().agent.view.draft.as_str(), h.state().doc.editor.undo_depth()),
            (letters, depth),
            "{button}"
        );
        h.state_mut().agent.view.draft.clear();
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// One request in and out of a nest is one step of the sequence around it, and the button says
/// so; the next request, which only changes the nest, is a step of its own.
#[test]
fn a_request_in_and_out_of_a_nest_is_one_step() {
    let dir = common::scratch("care-nest");
    let mut app = with_clips(&dir);
    let v1 = clips(&app, "V1");
    call(&mut app, "nest_clips", json!({ "clips": [v1[2]], "name": "Scene" }));
    app.doc.editor.end_joined();
    app.run(Command::Action(Action::AddMarker)).unwrap();
    app.doc.editor.end_joined();
    let nest = app.doc.project().media.iter().find(|m| m.nested_project.is_some()).unwrap().id.to_string();
    let mark = |at: f64, name: &str| ("add_marker", json!({ "at": at, "name": name }));
    let (enter, leave) = (("open_sequence", json!({ "nested": nest })), ("open_sequence", json!({})));
    let mut said = script(vec![mark(1.0, "a"), enter.clone(), mark(0.5, "b"), leave.clone(), mark(2.0, "c")]);
    said.extend(script(vec![enter, mark(0.9, "d"), leave]));
    let stand = Stand::start(Form::Claude, said);
    talk_to(&mut app, &stand, Form::Claude);
    app.prefs.assistant.at_once = true;
    app.dock = workspace::with_assistant();
    let mut h = window(app);
    let state = |h: &App| {
        let p = h.state().doc.project();
        let inside = p.media.iter().find(|m| m.id.as_str() == nest).and_then(|m| m.nested_project.as_ref());
        let inside = inside.unwrap_or_else(|| panic!("still in the nest: {:#?}", h.state().agent.log()));
        (p.markers.iter().flatten().count(), inside.markers.iter().flatten().count())
    };
    let depth = |h: &App| h.state().doc.editor.undo_depth();
    let (d, before) = (depth(&h), state(&h));
    asks(&mut h, "mark them");
    steps(&mut h);
    assert_eq!((depth(&h), state(&h)), (d + 1, (before.0 + 2, before.1 + 1)));
    assert!(h.query_by_label_contains("Undo these changes").is_some(), "all of them, with one click");
    let after = state(&h);
    asks(&mut h, "one more in there");
    steps(&mut h);
    assert_eq!((depth(&h), state(&h)), (d + 2, (after.0, after.1 + 1)), "a step of its own");
    let undo = h.get_by_label_contains("Undo these changes");
    undo.scroll_to_me();
    steps(&mut h);
    h.get_by_label_contains("Undo these changes").click();
    steps(&mut h);
    assert_eq!(state(&h), after, "only the second request");
    h.state_mut().run(Command::Action(Action::Undo)).unwrap();
    assert_eq!(state(&h), before, "the whole of the first, and not the user's marker");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Into a Resolve library with changes that are not proven yet only when that was said.
#[test]
fn an_unproven_save_to_resolve_is_only_made_when_it_was_allowed() {
    let dir = common::scratch("care-resolve");
    let Some(made) = common::resolve_library(&dir) else { return };
    let library = dir.join("library");
    let save = |name: &str, more: bool| {
        let mut a = json!({ "library": library, "name": name });
        if more {
            a["allow_unproven"] = json!(true);
        }
        ("save_to_resolve", a)
    };
    let mut app = common::app(&dir);
    app.run(Command::OpenForeign(PathBuf::from(made["drp"].as_str().unwrap()), 0)).unwrap();
    app.wait_background(Duration::from_secs(120));
    app.dialog = None;
    let stand = Stand::start(Form::Claude, script(vec![save("One", false), save("Two", true)]));
    talk_to(&mut app, &stand, Form::Claude);
    let mut h = window(app);
    let asked = asks(&mut h, "into the library");
    assert!(!asked[0].contains("allowed") && asked[1].contains("allowed"), "{asked:?}");
    let (no, failed) = told(&stand, 0, 0);
    assert!(failed && no.contains("not yet proven"), "{no}");
    assert!(did(&stand, 1, 0).contains("Saved as a new Resolve project"));
    let mut found = Vec::new();
    let mut folders = vec![library.clone()];
    while let Some(d) = folders.pop() {
        for e in std::fs::read_dir(d).unwrap().flatten() {
            if e.file_type().unwrap().is_dir() {
                found.push(e.file_name().to_string_lossy().into_owned());
                folders.push(e.path());
            }
        }
    }
    assert!(found.iter().any(|n| n == "Two") && !found.iter().any(|n| n == "One"), "{found:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// What outlasts a request, or changes what the user's next key does to the film, is always asked
/// about, also where nothing else is; so is a redo of what the user took back.
#[test]
fn what_the_next_key_does_is_always_asked_about() {
    let dir = common::scratch("care-always");
    let mut app = with_clips(&dir);
    let all = app.doc.project().clips.len();
    let (ripple, snap, linked) = (app.prefs.ripple, app.prefs.snapping, app.prefs.linked_selection);
    let asked_about = [
        ("set_preferences", json!({ "shortcut_for": "save-project", "keys": "" })),
        ("set_preferences", json!({ "default_transition": "iris" })),
        ("show", json!({ "ripple": !ripple })),
        ("show", json!({ "snapping": !snap })),
        ("show", json!({ "linked_selection": !linked })),
        ("show", json!({ "tool": "razor" })),
        ("set_track", json!({ "track": "V1", "ripples": false })),
    ];
    let not = [
        ("set_preferences", json!({ "shortcut_for": "save-project" })),
        ("set_preferences", json!({ "play_sound": false, "default_transition": "iris" })),
        ("show", json!({ "ripple": !ripple, "snapping": !snap, "linked_selection": !linked, "tool": "razor" })),
        ("set_track", json!({ "track": "V1", "ripples": false })),
        // Its own step, taken back and brought back.
        ("add_marker", json!({ "at": 1.0, "name": "mine" })),
        ("undo", json!({ "what": "undo" })),
        ("undo", json!({ "what": "redo" })),
    ];
    let mut said = script(asked_about.to_vec());
    said.extend(script(not.to_vec()));
    said.extend(script(vec![("undo", json!({ "what": "redo" }))]));
    said.extend(script(vec![("undo", json!({ "what": "redo" }))]));
    let stand = Stand::start(Form::Claude, said);
    talk_to(&mut app, &stand, Form::Claude);
    app.prefs.assistant.at_once = true;
    let mut h = window(app);
    let asked = asks(&mut h, "read me the captions");
    assert_eq!(asked.len(), asked_about.len(), "{asked:?}");
    (0..asked.len()).for_each(|n| drop(did(&stand, n, 0)));
    let a = h.state();
    assert_eq!((a.prefs.ripple, a.prefs.snapping, a.prefs.linked_selection), (!ripple, !snap, !linked));
    assert_eq!(a.keymap.keys_of(Action::SaveProject), "");
    assert_eq!(a.prefs.default_transition.style.motion(), "iris");
    assert_eq!(a.doc.project().track_state_of(&ClipKind::Video, TrackRef::video(1).unwrap()).sync_locked, Some(false));

    let asked = asks(&mut h, "and these");
    assert!(asked.is_empty(), "{asked:?}");
    let first = asked_about.len() + 1;
    (0..not.len()).for_each(|n| drop(did(&stand, first + n, 0)));
    assert!(format!("{:?}", h.state().doc.project().markers).contains("mine"));

    // The user takes back a step of their own: that is not the chat's to bring back unasked.
    let ids = h.state().doc.project().clips.iter().map(|c| c.id.clone()).collect();
    h.state_mut().run(Command::Delete { ids, ripple: false }).unwrap();
    h.state_mut().run(Command::Action(Action::Undo)).unwrap();
    h.state_mut().tell_assistant("how long is it?", false).unwrap();
    step_until(&mut h, "the question", |a| !a.agent.asked().is_empty());
    assert_eq!(h.state().doc.project().clips.len(), all);
    h.state_mut().answer_assistant(false, false);
    until_idle(&mut h);
    assert_eq!(h.state().doc.project().clips.len(), all);
    // With nothing to bring back there is nothing to ask.
    h.state_mut().run(Command::Action(Action::AddMarker)).unwrap();
    assert!(asks(&mut h, "again").is_empty());
    let last = stand.asked().last().unwrap().1["messages"].to_string();
    assert!(last.contains("There is nothing to redo"), "{last}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// One sentence says what the yes to several folders is, and it is so for every one of them.
#[test]
fn a_yes_to_several_folders_is_the_same_for_all_of_them() {
    let dir = common::scratch("care-folders");
    let home = PathBuf::from(std::env::var_os("HOME").or(std::env::var_os("USERPROFILE")).unwrap());
    let mut app = with_clips(&dir);
    std::fs::create_dir_all(dir.join("small/deep")).unwrap();
    std::fs::copy(common::media(&dir).tone, dir.join("small/deep/c.wav")).unwrap();
    let both = json!({ "paths": [home.join("not there.wav"), dir.join("small/a.wav")] });
    let deep = json!({ "paths": [dir.join("small/deep/c.wav")] });
    let stand = Stand::start(Form::Claude, script(vec![("import_files", both), ("import_files", deep)]));
    talk_to(&mut app, &stand, Form::Claude);
    app.dock = workspace::with_assistant();
    let mut h = window(app);
    h.state_mut().tell_assistant("bring them in", false).unwrap();
    step_until(&mut h, "the question", |a| !a.agent.asked().is_empty());
    steps(&mut h);
    assert!(h.query_by_label_contains("in those folders in this chat, but not in the folders in them").is_some());
    let later = until_idle(&mut h);
    assert!(later.len() == 2 && later[1].contains("deep"), "a folder in the small one is asked about: {later:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// With Save As the chat goes along with the project: there is one of it, and "Delete" leaves none.
#[test]
fn a_chat_goes_along_with_save_as() {
    let dir = common::scratch("care-save-as");
    let stand = Stand::start(Form::Claude, words(9));
    let mut h = chatting(&dir, &stand, true);
    asks(&mut h, "private words");
    kept_so(&mut h, &dir, "it to be kept", |k| k.len() == 1);
    let was = kept(&dir)[0].0.clone();
    h.state_mut().run(Command::SaveAs(dir.join("two.splice"))).unwrap();
    common::settle(h.state_mut());
    steps(&mut h);
    kept_so(&mut h, &dir, "it to go along", |k| k.len() == 1 && k[0].0 != was);
    asks(&mut h, "more words");
    kept_so(&mut h, &dir, "one file", |k| k.len() == 1 && k[0].1.contains("private") && k[0].1.contains("more"));
    let now = kept(&dir)[0].0.clone();
    // The project under its old name has nothing of it.
    h.state_mut().run(Command::Open(dir.join("film.splice"))).unwrap();
    common::settle(h.state_mut());
    (0..20).for_each(|_| {
        h.step();
        std::thread::sleep(Duration::from_millis(10));
    });
    assert!(!has(&h, "private words") && h.state().agent.shelf.chats.is_empty());
    h.state_mut().run(Command::Open(dir.join("two.splice"))).unwrap();
    step_until(&mut h, "its chat", |a| format!("{:?}", a.agent.log()).contains("private words"));
    // (An earlier version left a copy under the old name.)
    drop(h);
    std::fs::create_dir_all(was.parent().unwrap()).unwrap();
    std::fs::copy(&now, &was).unwrap();
    let mut app = common::app(&dir);
    app.run(Command::Open(dir.join("two.splice"))).unwrap();
    talk_to(&mut app, &stand, Form::Claude);
    app.dock = workspace::with_assistant();
    let mut h = window(app);
    step_until(&mut h, "its chat", |a| format!("{:?}", a.agent.log()).contains("private words"));
    assert_eq!(kept(&dir).len(), 2);
    h.get_by_label("Chats").click();
    steps(&mut h);
    click(&mut h, "Delete the chat that is open");
    kept_so(&mut h, &dir, "all of it to be gone", |k| k.is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

/// A call of several settings that is refused for one of them has changed none.
#[test]
fn settings_are_all_looked_at_before_any_is_changed() {
    let dir = common::scratch("care-settings");
    let mut app = with_clips(&dir);
    let (prefs, keys) = (app.prefs.clone(), app.keymap_text.clone());
    let (tool, snapping) = (app.tool, app.prefs.snapping);
    let all = json!({ "autosave_seconds": 7, "cache_mb": 999, "play_sound": !prefs.audio, "bin_thumbnails": !prefs.bin_thumbnails,
        "default_transition": "iris", "shortcut_for": "save-project", "keys": "F9" });
    let with = |k: &str, v: Value| {
        let mut a = all.clone();
        a[k] = v;
        a
    };
    let calls = [
        ("set_preferences", with("sound_device", json!("No such device")), "no sound output"),
        ("set_preferences", with("keys", json!("Ctrl+NoSuchKey")), ""),
        ("set_preferences", with("shortcut_for", json!("no-such-action")), "no action"),
        ("show", json!({ "snapping": !snapping, "tool": "razor", "source": "no-such" }), "no media item"),
        ("show", json!({ "snapping": !snapping, "tool": "razor", "match_frame": "no-such" }), "no clip"),
    ];
    let title = try_call(&mut app, "add_title", &json!({ "text": "Hello", "at": 0, "length": 1 })).unwrap();
    let title = &title["clips"][0]["id"];
    app.source.media = None;
    let shown = [
        ("show", json!({ "tool": "razor", "ripple": !prefs.ripple, "match_frame": title }), "Titles have no source"),
        (
            "show",
            json!({ "source": app.doc.project().media[1].id.as_str(), "match_frame": title }),
            "Titles have no source",
        ),
        ("show", json!({ "tool": "razor", "ripple": !prefs.ripple, "source_in": 1.0 }), "none is open"),
    ];
    for (name, args, says) in calls.into_iter().chain(shown) {
        let e = try_call(&mut app, name, &args).unwrap_err();
        assert!(e.contains(says), "{args}: {e}");
        assert!(app.prefs == prefs && app.keymap_text == keys && app.tool == tool, "{args}");
        let kept = splice_app::prefs::Prefs::load(&dir.join("config"));
        assert_eq!(kept.default_transition, prefs.default_transition, "{args}");
    }
    try_call(&mut app, "set_preferences", &all).unwrap();
    assert_eq!(
        (app.prefs.default_transition.style.motion(), app.keymap.keys_of(Action::SaveProject)),
        ("iris", "F9".into())
    );
    assert_eq!((app.prefs.autosave_seconds, app.prefs.cache_mib), (7, 999));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Two exports of which the second is cancelled or made while the question names the first.
fn queue_changes_after_the_question(action: &'static str) {
    let dir = common::scratch(&format!("care-queue-{action}"));
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    let media = common::media(&dir);
    app.run(Command::Import(vec![media.prores.clone()])).unwrap();
    common::wait_probes(&mut app);
    let id = common::media_id(&app, &media.prores);
    // (Long enough to be at work still when the answer comes.)
    for _ in 0..16 {
        try_call(&mut app, "add_clip", &json!({ "media": id.as_str(), "mode": "append" })).unwrap();
    }
    app.run(Command::SaveAs(dir.join("film.splice"))).unwrap();
    common::settle(&mut app);
    let stand = Stand::start(Form::Claude, script(vec![("render_queue", json!({ "action": action }))]));
    talk_to(&mut app, &stand, Form::Claude);
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    let cancelled = action == "retry";
    let mine = |h: &mut Harness<'_, SpliceApp>, name: &str| {
        let a = h.state_mut();
        a.queue_export(ExportSettings::new(name, &dir)).unwrap();
        if cancelled {
            a.queue.jobs.last_mut().unwrap().state = State::Cancelled;
        }
    };
    mine(&mut h, "one");
    h.state_mut().tell_assistant("that export, please", false).unwrap();
    step_until(&mut h, "the question", |a| !a.agent.asked().is_empty());
    let asked = format!("{:?}", h.state().agent.asked());
    assert!(asked.contains("one.mov") && !asked.contains("two.mov"), "{asked}");
    mine(&mut h, "two");
    h.state_mut().answer_assistant(true, false);
    until_idle(&mut h);
    let said = told(&stand, 0, 0).0;
    assert!(said.contains("The render queue changed"), "{said}");
    let two = &h.state().queue.jobs.iter().find(|j| j.settings.path.ends_with("two.mov")).unwrap().state;
    assert_eq!(matches!(two, State::Cancelled), cancelled, "{two:?}: nobody was asked about it");
    h.state_mut().queue.jobs.iter_mut().for_each(|j| j.state = State::Cancelled);
    drop(h);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_yes_to_cancelling_one_export_cancels_no_other() {
    queue_changes_after_the_question("cancel");
}

#[test]
fn a_yes_to_making_one_export_makes_no_other() {
    queue_changes_after_the_question("retry");
}

/// One yes to two calls: while the first is at work the user adds an export, which the second, to
/// cancel, was not asked about. One that was named and has ended meanwhile is no reason to ask again.
#[test]
fn a_yes_holds_for_what_it_named_until_the_call_has_its_turn() {
    let dir = common::scratch("care-queue-later");
    let Some((mut app, rs)) = gpu_app(&dir) else { return };
    let media = common::media(&dir);
    app.run(Command::Import(vec![media.prores.clone()])).unwrap();
    common::wait_probes(&mut app);
    let id = common::media_id(&app, &media.prores);
    for _ in 0..16 {
        try_call(&mut app, "add_clip", &json!({ "media": id.as_str(), "mode": "append" })).unwrap();
    }
    saved(&mut app, &dir.join("film.splice"));
    let sound = clips(&app, "A1");
    let louder = || ("normalize_sound", json!({ "clips": sound, "loudness": -16 }));
    let cancel = || ("render_queue", json!({ "action": "cancel" }));
    let mut said = vec![Says::Answer("", vec![louder(), cancel()]), Says::Answer("Done.", vec![])];
    said.extend(vec![Says::Answer("", vec![louder(), cancel()]), Says::Answer("Done.", vec![])]);
    let stand = Stand::start(Form::Claude, said);
    talk_to(&mut app, &stand, Form::Claude);
    let mut h = harness(app, Some(rs), [1600.0, 960.0]);
    let export = |h: &mut App, name: &str| h.state_mut().queue_export(ExportSettings::new(name, &dir)).unwrap();
    let is = |a: &SpliceApp, name: &str| {
        let job = a.queue.jobs.iter().find(|j| j.settings.path.ends_with(format!("{name}.mov")));
        job.is_some_and(|j| matches!(j.state, State::Cancelled))
    };
    // (Two that wait behind one that works.)
    for name in ["one", "two"] {
        export(&mut h, name);
    }
    let begin = |h: &mut App| {
        h.state_mut().tell_assistant("louder, and stop the exports", false).unwrap();
        step_until(h, "the question", |a| !a.agent.asked().is_empty());
    };
    let at_work = |a: &SpliceApp| a.agent.log().iter().any(|e| matches!(e, Entry::Did { step: Step::Running, .. }));
    begin(&mut h);
    h.state_mut().answer_assistant(true, false);
    step_until(&mut h, "the first call", at_work);
    export(&mut h, "three");
    until_idle(&mut h);
    let (text, failed) = told(&stand, 0, 1);
    assert!(failed && text.contains("The render queue changed"), "{text}");
    assert!(!["one", "two", "three"].iter().any(|n| is(h.state(), n)), "nothing was stopped");

    begin(&mut h);
    let two = h.state().queue.jobs.iter().position(|j| j.settings.path.ends_with("two.mov")).unwrap();
    h.state_mut().queue.jobs[two].state = State::Cancelled;
    h.state_mut().answer_assistant(true, false);
    until_idle(&mut h);
    let (text, failed) = told(&stand, 2, 1);
    assert!(!failed && text.contains("\"done\":2"), "{text}");
    h.state_mut().queue.jobs.iter_mut().for_each(|j| j.state = State::Cancelled);
    drop(h);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Of several exports one is refused: the others are made, and both are told.
#[test]
fn an_export_that_is_refused_does_not_hide_the_one_that_is_made() {
    let dir = common::scratch("care-queue-some");
    let Some((mut app, _)) = gpu_app(&dir) else { return };
    let media = common::media(&dir);
    app.run(Command::Import(vec![media.prores.clone()])).unwrap();
    common::wait_probes(&mut app);
    let id = common::media_id(&app, &media.prores);
    try_call(&mut app, "add_clip", &json!({ "media": id.as_str(), "mode": "append" })).unwrap();
    for _ in 0..2 {
        app.queue_export(ExportSettings::new("mine", &dir)).unwrap();
        app.queue.jobs.iter_mut().for_each(|j| j.state = State::Cancelled);
    }
    let said = try_call(&mut app, "render_queue", &json!({ "action": "retry" })).unwrap();
    assert_eq!((&said["done"], said["notDone"].as_array().map(Vec::len)), (&json!(1), Some(1)), "{said}");
    assert!(said["notDone"][0]["why"].as_str().unwrap().contains("writes this file"), "{said}");
    assert!(app.queue.jobs[0].state != State::Cancelled && app.queue.jobs[1].state == State::Cancelled);
    // With none made it is an error as before.
    let e = try_call(&mut app, "render_queue", &json!({ "action": "retry" })).unwrap_err();
    assert!(e.contains("writes this file"), "{e}");
    let _ = std::fs::remove_dir_all(&dir);
}
