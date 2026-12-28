//! What the assistant takes care of: nothing of the user's is replaced, a Stop stops, a question
//! says what the yes is to, the kept chats are each their own, and one request is one step.

mod common;

use std::path::{Path, PathBuf};
use std::time::Duration;

use common::gui::{gpu_app, harness, press, step_until, type_text};
use common::stand::{Form, Says, Stand, asks, call, clips, did, talk_to, told, until_idle, with_clips};
use egui::accesskit::Role;
use egui::{Key, Modifiers};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable as _;
use serde_json::{Value, json};
use splice_app::agent::{Entry, Step};
use splice_app::app::{SpliceApp, Tab};
use splice_app::commands::Command;
use splice_app::dialogs::Dialog;
use splice_app::keymap::Action;
use splice_app::queue::State;
use splice_app::workspace;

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

/// At whatever moment it is stopped, what is said is what is so: a file is there and was
/// written, or it is not and never comes.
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
        let there = aaf(n).exists();
        let steps: Vec<_> = h
            .state()
            .agent
            .log()
            .iter()
            .filter_map(|e| match e {
                Entry::Did { step, .. } => Some(step.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(steps[n], if there { Step::Done } else { Step::Skipped }, "after {ms} ms");
        quiet(&mut h);
        assert_eq!((aaf(n).exists(), dir.join(format!("{n} Audio Files")).exists()), (there, there), "after {ms} ms");
    }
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
    let cases = [
        (
            "export_video",
            json!({ "preset": "prores_master", "path": at("show.v2"), "caption_files": ["srt", "vtt"] }),
            vec![at("show.v2.mov"), "show.v2.srt".into(), "show.v2.vtt".into()],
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
    let model = h.state().prefs.assistant.model().to_string();
    click(&mut h, &model);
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
    let model = h.state().prefs.assistant.model().to_string();
    click(&mut h, &model);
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
    let model = h.state().prefs.assistant.model().to_string();
    click(&mut h, &model);
    h.ctx.memory_mut(|m| m.request_focus(egui::Id::unique("assistant-model")));
    steps(&mut h);
    let other = format!("{model}-b");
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
        let inside = p.media.iter().find(|m| m.id.as_str() == nest).and_then(|m| m.nested_project.as_ref()).unwrap();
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
