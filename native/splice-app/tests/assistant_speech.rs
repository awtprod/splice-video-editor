//! What is said, worked on through the chat: its rules hold for these tools as for the others. What a
//! yes is to, one step for Undo, a Stop and another project while Splice still listens, and what is
//! said stays out of the kept chats.

mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use common::gui::{gpu_app, harness, shoot, step_until};
use common::speech::{Tones, film, hears_tones};
use common::stand::{Form, Says, Stand, asks, did, talk_to, told, try_call};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable as _;
use serde_json::{Value, json};
use splice_app::agent::{Entry, Step};
use splice_app::app::{SpliceApp, Tab};
use splice_app::commands::{Command, SelectMode};
use splice_app::speech::{Do, Window};
use splice_app::workspace;
use splice_model::edit::ops::PlaceMode;
use splice_model::{FrameRate, MediaId, Time};
use splice_speech::{Error, Heard, Recogniser};

type App = Harness<'static, SpliceApp>;

fn new_project(app: &mut SpliceApp, name: &str) {
    let rate = FrameRate::new(25, 1).unwrap();
    app.run(Command::NewProject { name: name.into(), width: 640, height: 360, rate }).unwrap();
}

/// These films one after another on V1 and A1.
fn lay(app: &mut SpliceApp, dir: &Path, films: &[(&str, &str)]) -> Vec<MediaId> {
    new_project(app, "Talk");
    let mut ids = Vec::new();
    for (name, text) in films {
        let f = film(dir, name, text);
        app.run(Command::Import(vec![f.clone()])).unwrap();
        common::wait_probes(app);
        ids.push(common::media_id(app, &f));
        app.run(Command::OpenSource(ids.last().unwrap().clone())).unwrap();
        app.run(Command::Place(PlaceMode::Append)).unwrap();
    }
    ids
}

fn window(app: SpliceApp) -> App {
    let h = harness(app, None, [1600.0, 960.0]);
    h.ctx.set_missing_glyph_policy(egui::MissingGlyphPolicy::Tofu);
    h
}

fn script(calls: Vec<(&'static str, Value)>) -> Vec<Says> {
    let mut all: Vec<Says> = calls.into_iter().map(|c| Says::Answer("", vec![c])).collect();
    all.push(Says::Answer("Done.", vec![]));
    all
}

/// The kept chats, as they are on the disk.
fn kept(dir: &Path) -> Vec<(PathBuf, String)> {
    let within = |d: &Path| std::fs::read_dir(d).into_iter().flatten().flatten().map(|f| f.path()).collect::<Vec<_>>();
    let all: Vec<PathBuf> = within(&dir.join("config/chats")).iter().flat_map(|d| within(d)).collect();
    all.into_iter().filter_map(|f| std::fs::read_to_string(&f).ok().map(|t| (f, t))).collect()
}

fn log(h: &App) -> String {
    format!("{:?}", h.state().agent.log())
}

/// Hears the first file; at the next one it listens until it is told to stop.
struct Slow(Tones, bool);

impl Recogniser for Slow {
    fn hear(&mut self, sound: &[f32], language: Option<&str>, stop: &AtomicBool) -> Result<Heard, Error> {
        if std::mem::replace(&mut self.1, true) {
            while !stop.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(5));
            }
            return Err(Error::Stopped);
        }
        self.0.hear(sound, language, stop)
    }
}

/// Listens for ever from the second file on, or from the first.
fn hears_slowly(app: &mut SpliceApp, at_once: bool) {
    app.speech.hears = Some(Arc::new(move |_: &Path, _: &AtomicBool| {
        Ok(Box::new(Slow(Tones(Arc::new(AtomicUsize::new(0))), at_once)) as Box<dyn Recogniser>)
    }));
}

/// Asks for a transcription in the chat, and gives the time back while it listens to the last file.
fn listening(h: &mut App, last: &str) {
    h.state_mut().tell_assistant("transcribe it", false).unwrap();
    step_until(h, "the question", |a| !a.agent.asked().is_empty());
    h.state_mut().answer_assistant(true, false);
    let last = format!("Transcribing {last}");
    step_until(h, "the listening", |a| a.speech.progress().is_some_and(|p| p.what.starts_with(&last)));
}

/// "Take out the ums and caption it" is asked about as any change is, one step for Undo, and leaves
/// none of what is said in the kept chat, nor in what another service is told of it.
#[test]
fn a_request_by_what_is_said_is_one_step_and_its_words_are_not_kept() {
    let dir = common::scratch("chat-speech");
    let mut app = common::app(&dir);
    lay(&mut app, &dir, &[("a.mov", "Water Um, the plants every morning. Zara likes good soil.")]);
    hears_tones(&mut app);
    // Somebody whom nobody has transcribed, meanwhile.
    let b = film(&dir, "b.wav", "3.2 every");
    app.run(Command::Import(vec![b.clone()])).unwrap();
    common::wait_probes(&mut app);
    let mut said = script(vec![
        ("transcribe", json!({ "media": [common::media_id(&app, &dir.join("a.mov")).as_str()] })),
        ("read_transcript", json!({})),
        ("find_words", json!({ "words": "likes good" })),
        ("remove_fillers", json!({})),
        (
            "add_clip",
            json!({ "media": common::media_id(&app, &b).as_str(), "track": "A2", "mode": "overwrite", "at": 0 }),
        ),
        ("cut_words", json!({ "cuts": [{ "from": 3.6, "to": 4.2 }] })),
        ("captions_from_speech", json!({})),
    ]);
    said.push(Says::Answer("Again.", vec![]));
    let stand = Stand::start(Form::Claude, said);
    talk_to(&mut app, &stand, Form::Claude);
    app.run(Command::SaveAs(dir.join("talk.splice"))).unwrap();
    common::settle(&mut app);
    let before = app.doc.project().to_project();
    let mut h = window(app);
    let asked = asks(&mut h, "take out the ums and caption it");
    let want = [
        "Transcribe what is said in “a.mov”",
        "Cut out “um” and “uh”",
        "",
        "Cut out what is said from 01:00:03:15 to 01:00:04:05",
        "Write captions of what is said",
    ];
    assert_eq!(asked.len(), want.len(), "{asked:?}");
    assert!(asked.iter().zip(want).all(|(a, w)| w.is_empty() || a == w), "{asked:?}");
    assert!(did(&stand, 1, 0).contains("Zara likes good soil."));
    did(&stand, 2, 0);
    let (refused, failed) = told(&stand, 5, 0);
    assert!(failed && refused.contains("“b.wav” on A2 is heard meanwhile, has no transcript"), "{refused}");
    let p = h.state().doc.project().clone();
    assert!(p.captions.iter().flatten().any(|c| c.text.contains("Zara")), "{:?}", p.captions);

    // Of what it read nothing is in what is kept of the chat (but what it looked for itself).
    let secret = |t: &str| ["Zara", "plants every", "soil."].iter().any(|w| t.contains(w));
    step_until(&mut h, "the kept chat", |_| kept(&dir).iter().any(|k| k.1.contains("Done.")));
    let now = kept(&dir);
    assert!(now.len() == 1 && !secret(&now[0].1) && !secret(&log(&h)), "{now:?}");
    // Nor in what is told of it with the next message, once it goes on from what was kept.
    let id = kept(&dir)[0].0.file_stem().unwrap().to_string_lossy().into_owned();
    h.state_mut().open_chat(&id);
    asks(&mut h, "go on");
    let last = stand.asked().last().unwrap().1["messages"].to_string();
    assert!(last.contains("earlier_chat") && last.contains("take out the ums") && !secret(&last), "{last}");

    let a = h.state_mut();
    a.run(Command::Action(splice_app::keymap::Action::Undo)).unwrap();
    assert_eq!(a.doc.project().to_project(), before, "one step for all of it");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A model is fetched only after a yes of its own, whatever the user said about changes, and the
/// question says what comes from where to where.
#[test]
fn a_model_is_always_asked_about_and_the_question_says_it_all() {
    let dir = common::scratch("chat-speech-model");
    let mut app = common::app(&dir);
    lay(&mut app, &dir, &[("a.mov", "Water the plants")]);
    let file = dir.join("not a model.bin");
    std::fs::write(&file, b"no").unwrap();
    app.speech.fetches_from = Some("http://127.0.0.1:9/model".into());
    app.prefs.assistant.at_once = true;
    let calls = [json!({ "model": "english" }), json!({ "file": file })].map(|a| ("get_speech_model", a));
    let mut calls = calls.to_vec();
    calls.push(("transcribe", json!({ "language": "de", "again": true })));
    let stand = Stand::start(Form::Claude, script(calls));
    talk_to(&mut app, &stand, Form::Claude);
    let mut h = window(app);
    let asked = asks(&mut h, "transcribe it");
    let folder = dir.join("config").join("speech");
    let want = [
        format!(
            "Fetch the speech model “English”, 190 MB from huggingface.co/ggerganov/whisper.cpp, into {}, and use it from now on",
            folder.display()
        ),
        format!("Check the speech model in {} and use it", file.display()),
    ];
    assert_eq!(asked, want, "and not about the transcribing");
    for round in [0, 1, 2] {
        assert!(told(&stand, round, 0).1, "{:?}", told(&stand, round, 0));
    }
    assert!(told(&stand, 2, 0).0.contains("Call get_speech_model"));
    assert!(log(&h).contains("(your corrections stay); German is taken for the language from now on"), "{}", log(&h));
    let s = &h.state().prefs.speech;
    assert_eq!((s.file.as_deref(), s.language.as_deref()), (None, Some("de")));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Stopped while it listens to the second file, the first one's text is kept, and that is what the
/// chat says and the model is told.
#[test]
fn a_stop_while_it_listens_says_what_is_kept() {
    let dir = common::scratch("chat-speech-stop");
    let mut app = common::app(&dir);
    let ids = lay(&mut app, &dir, &[("a.mov", "Water the plants"), ("b.mov", "Zara likes good soil.")]);
    hears_slowly(&mut app, false);
    let calls = vec![("transcribe", json!({ "media": [ids[0].as_str(), ids[1].as_str()] }))];
    let mut said = script(calls);
    said[1] = Says::Answer("Well.", vec![]);
    let stand = Stand::start(Form::Claude, said);
    talk_to(&mut app, &stand, Form::Claude);
    let mut h = window(app);
    listening(&mut h, "b.mov");
    h.state_mut().stop_assistant();
    let a = h.state_mut();
    assert!(!a.speech.busy() && !a.agent.busy());
    let failed = a.agent.log().iter().find_map(|e| match e {
        Entry::Did { step: Step::Failed(why), .. } => Some(why.clone()),
        _ => None,
    });
    let came = "Stopped. 1 file of 2 was transcribed until then, and is kept.";
    assert_eq!(failed.as_deref(), Some(came), "{:?}", a.agent.log());
    let heard = splice_speech::find::text(&a.said_when_found().words);
    assert_eq!(heard, "Water the plants");
    asks(&mut h, "and now?");
    let last = stand.asked().last().unwrap().1["messages"].to_string();
    assert!(last.contains(came), "{last}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The user goes elsewhere while it listens for the chat: the rest of the request is dropped with
/// the listening, and nothing of it reaches what is open then.
#[test]
fn another_project_or_sequence_meanwhile_ends_it_and_is_not_touched() {
    for nest in [false, true] {
        let dir = common::scratch(&format!("chat-speech-elsewhere-{nest}"));
        let mut app = common::app(&dir);
        lay(&mut app, &dir, &[("a.mov", "Water Um, the plants"), ("b.mov", "Zara likes good soil.")]);
        hears_slowly(&mut app, false);
        let inside = nest.then(|| {
            let all: Vec<_> = app.doc.project().clips.iter().map(|c| c.id.clone()).collect();
            app.run(Command::Select(all, SelectMode::Replace)).unwrap();
            app.run(Command::Nest("Scene".into())).unwrap();
            app.doc.project().media.iter().find(|m| m.nested_project.is_some()).unwrap().id.clone()
        });
        let stand = Stand::start(
            Form::Claude,
            script(vec![("transcribe", json!({})), ("remove_fillers", json!({})), ("captions_from_speech", json!({}))]),
        );
        talk_to(&mut app, &stand, Form::Claude);
        let mut h = window(app);
        listening(&mut h, "b.mov");
        let a = h.state_mut();
        match &inside {
            Some(id) => a.run(Command::EnterNest(id.clone())).unwrap(),
            None => new_project(a, "Other"),
        }
        let there = a.doc.project().clone();
        for _ in 0..20 {
            h.step();
            std::thread::sleep(Duration::from_millis(5));
        }
        let a = h.state();
        assert!(!a.speech.busy() && !a.agent.busy(), "{nest}");
        assert!(splice_model::ValidProject::ptr_eq(&there, a.doc.project()), "{nest}");
        assert_eq!(stand.asked().len(), 1, "{nest}: nothing more is asked of the model");
        let said = log(&h);
        let kept = "1 file of 2 was transcribed until then, and is kept.";
        assert!(said.contains(kept) && !said.contains("Cut out"), "{nest}: {said}");
        assert!(said.contains(if nest { "Another sequence is open" } else { "Another project is open" }), "{said}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// What the user began by hand goes on for its file, whatever is open; what only waits for a model
/// would be done to another project's items, and is not.
#[test]
fn what_the_user_transcribes_goes_on_and_what_waits_for_a_model_does_not() {
    let dir = common::scratch("chat-speech-own");
    let mut app = common::app(&dir);
    lay(&mut app, &dir, &[("a.mov", "Water the plants")]);
    app.run(Command::SaveAs(dir.join("talk.splice"))).unwrap();
    common::settle(&mut app);
    app.run(Command::Speech(Do::Transcribe { media: vec![], again: false })).unwrap();
    assert_eq!(app.speech.open_window(), Some(Window::Model), "which one it is to be");
    new_project(&mut app, "Other");
    assert_eq!(app.speech.open_window(), None);

    app.run(Command::Open(dir.join("talk.splice"))).unwrap();
    hears_tones(&mut app);
    app.run(Command::Speech(Do::Transcribe { media: vec![], again: false })).unwrap();
    new_project(&mut app, "Other");
    let other = app.doc.project().clone();
    app.wait_speech(Duration::from_secs(60));
    assert!(splice_model::ValidProject::ptr_eq(&other, app.doc.project()));
    app.run(Command::Open(dir.join("talk.splice"))).unwrap();
    assert_eq!(splice_speech::find::text(&app.said_when_found().words), "Water the plants");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The panel offers work with what is said where somebody may be talking, and the Text panel is one
/// click away and can be read in both layouts on a small screen.
#[test]
fn it_is_offered_and_the_text_can_be_read_beside_the_chat() {
    for classic in [false, true] {
        let dir = common::scratch(&format!("chat-speech-panel-{classic}"));
        let Some((mut app, rs)) = gpu_app(&dir) else { return };
        lay(&mut app, &dir, &[("a.mov", "Water the plants every morning. Zara likes good soil.")]);
        hears_tones(&mut app);
        app.run(Command::Speech(Do::Transcribe { media: vec![], again: false })).unwrap();
        app.wait_speech(Duration::from_secs(60));
        app.dock = workspace::layout(classic);
        let stand = Stand::start(Form::Claude, script(vec![]));
        talk_to(&mut app, &stand, Form::Claude);
        app.run(Command::Select(vec![], SelectMode::Replace)).unwrap();
        app.run(Command::Seek(Time::ZERO)).unwrap();
        let mut h = harness(app, Some(rs), [1280.0, 720.0]);
        (0..4).for_each(|_| h.step());
        if !classic {
            assert!(h.query_by_label("Take out the ums.").is_some());
            // (Its tab can be seen, without a scroll of the others.)
            let tab = h.get_by_label("Text").rect();
            assert!(tab.left() >= 0.0 && tab.right() < 480.0, "{tab:?}");
        }
        h.state_mut().show_tab(Tab::Text);
        (0..4).for_each(|_| h.step());
        shoot(&mut h, &format!("text-1280-{}", if classic { "classic" } else { "assistant" }));
        let dock = &h.state().dock;
        let area = dock.leaf(dock.find_tab(&Tab::Text).unwrap().node_path()).unwrap().viewport;
        assert!(area.width() >= 230.0 && area.height() >= 280.0, "{classic}: {area:?}");
        assert_eq!(h.state().assistant_alone(), !classic, "the chat stays beside it");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// The question names what decides: the file and not a model that is not fetched, what goes along with
/// the pauses, which of two words, and which captions are replaced.
#[test]
fn the_questions_name_what_decides() {
    let dir = common::scratch("chat-speech-questions");
    let mut app = common::app(&dir);
    lay(&mut app, &dir, &[("a.mov", "Water 3 the plants Water 5 Zara")]);
    hears_tones(&mut app);
    app.run(Command::Speech(Do::Transcribe { media: vec![], again: false })).unwrap();
    app.wait_speech(Duration::from_secs(60));
    let file = dir.join("private.bin");
    std::fs::write(&file, b"no").unwrap();
    let stand = Stand::start(
        Form::Claude,
        script(vec![
            ("get_speech_model", json!({ "model": "english", "file": file })),
            ("shorten_pauses", json!({ "longer_than": 1.0, "to": 0.3, "with_sounds": true })),
            ("cut_words", json!({ "cuts": [{ "words": "Water", "near": 2.0 }] })),
            ("correct_word", json!({ "word": "Zara", "write": "Sara", "near": 0.0 })),
            ("captions_from_speech", json!({ "from": 0.0, "to": 0.0 })),
            ("captions_from_speech", json!({ "from": 0.0, "to": 2.0 })),
            ("captions_from_speech", json!({})),
            ("cut_words", json!({ "cuts": [{ "words": "Zara", "from": 3.0, "to": 30.0 }] })),
            ("cut_words", json!({ "cuts": [{ "words": "plants", "near": 0.0, "from": 1.0, "to": 30.0 }] })),
        ]),
    );
    talk_to(&mut app, &stand, Form::Claude);
    let mut h = window(app);
    let asked = asks(&mut h, "do it").join("\n");
    let model = format!("Check the speech model in {} and use it", file.display());
    for part in [
        model.as_str(),
        "to 0.3 s, also those over 10 s and those with a title, another clip or a sound in them",
        "Cut out “Water” nearest to 01:00:02:00",
        "where it is said nearest to 01:00:00:00",
        "Write captions of what is said from 01:00:00:00 to 01:00:02:00",
        "said, in place of those that are there from the first new one to the last",
        "Cut out “Zara” from 01:00:03:00 to 01:00:30:00",
        "Cut out “plants” nearest to 01:00:00:00 from 01:00:01:00 to 01:00:30:00",
    ] {
        assert!(asked.contains(part), "{part:?} in {asked}");
    }
    assert!(!asked.contains("Fetch"), "{asked}");
}

/// What the user wrote for a word is not written over by the way.
#[test]
fn a_word_the_user_corrected_stays_unless_it_is_said() {
    let dir = common::scratch("chat-speech-corrected");
    let mut app = common::app(&dir);
    lay(&mut app, &dir, &[("a.mov", "Water the plants Water Zara")]);
    hears_tones(&mut app);
    app.run(Command::Speech(Do::Transcribe { media: vec![], again: false })).unwrap();
    app.wait_speech(Duration::from_secs(60));
    let source = app.said_when_found().sources[0].clone();
    let by_hand = Do::Correct { source, word: 1, text: "Water".into() };
    app.run(Command::Speech(by_hand)).unwrap();
    let words = |app: &mut SpliceApp| -> Vec<String> {
        app.said_when_found().words.iter().map(|w| w.text.to_string()).collect()
    };
    let write = |word: &str, text: &str| json!({ "word": word, "write": text });
    let answer = try_call(&mut app, "correct_word", &write("Water", "Walter")).unwrap().to_string();
    assert!(answer.contains("Written so 2 times. Left as it is at") && answer.contains("say over"), "{answer}");
    assert_eq!(words(&mut app), ["Walter", "Water", "plants", "Walter", "Zara"]);
    let why = try_call(&mut app, "correct_word", &write("Water", "Walter")).unwrap_err();
    assert!(why.starts_with("Left as it is"), "{why}");
    let mut over = write("Water", "Walter");
    over["over"] = true.into();
    try_call(&mut app, "correct_word", &over).unwrap();
    assert_eq!(words(&mut app)[1], "Walter");
}

/// The window in which the user is asked for a model, with what they want done after it, is theirs.
#[test]
fn the_users_own_window_for_a_model_stays_open() {
    let dir = common::scratch("chat-speech-window");
    let mut app = common::app(&dir);
    lay(&mut app, &dir, &[("a.mov", "Water")]);
    app.run(Command::Speech(Do::Transcribe { media: vec![], again: false })).unwrap();
    assert_eq!(app.speech.open_window(), Some(Window::Model));
    let why = try_call(&mut app, "transcribe", &json!({})).unwrap_err();
    assert!(why.contains("no speech model yet"), "{why}");
    assert_eq!(app.speech.open_window(), Some(Window::Model), "it is not closed for the assistant");
    // What is waiting there still opens nothing else, and closing it is the user's.
    app.run(Command::Speech(Do::Close)).unwrap();
    let why = try_call(&mut app, "transcribe", &json!({})).unwrap_err();
    assert!(why.contains("no speech model yet") && app.speech.open_window().is_none(), "{why}");
    // A call that can do nothing leaves the language as it was.
    new_project(&mut app, "Empty");
    let why = try_call(&mut app, "transcribe", &json!({ "language": "de" })).unwrap_err();
    assert!(why.contains("Nothing is heard") && app.prefs.speech.language.is_none(), "{why}");
}

/// The user has asked for a transcription and is asked for a model, which the assistant then brings,
/// or begins to: that is its job, and what waits for the model is the user's.
#[test]
fn what_the_user_waits_for_is_not_the_assistants() {
    waits_for_a_model("chat-speech-waits", false);
}

/// The same when the request is stopped just as the model comes.
#[test]
fn a_stop_as_the_model_comes_leaves_what_the_user_waits_for() {
    waits_for_a_model("chat-speech-waits-stop", true);
}

fn waits_for_a_model(name: &str, stopped: bool) {
    let dir = common::scratch(name);
    let mut app = common::app(&dir);
    lay(&mut app, &dir, &[("a.mov", "Water")]);
    // (Nobody answers there.)
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    app.speech.fetches_from = Some(format!("http://{}/model", l.local_addr().unwrap()));
    let fetch = |id: &str| Says::Answer("", vec![("get_speech_model", json!({ "model": id }))]);
    // (Two models: the thread of a fetch that was stopped may hold its model's place a while.)
    let stand = Stand::start(Form::Claude, vec![fetch("languages"), fetch("english"), Says::Answer("Done.", vec![])]);
    talk_to(&mut app, &stand, Form::Claude);
    app.run(Command::Speech(Do::Transcribe { media: vec![], again: false })).unwrap();
    hears_slowly(&mut app, true);
    let mut h = window(app);
    let brings = |h: &mut App| {
        h.state_mut().tell_assistant("get a model", false).unwrap();
        step_until(h, "the question", |a| !a.agent.asked().is_empty());
        h.state_mut().answer_assistant(true, false);
        step_until(h, "the fetch", |a| a.speech.busy());
    };
    // Stopped: the user's window and what waits there stay.
    brings(&mut h);
    h.state_mut().stop_assistant();
    assert!(!h.state().speech.busy() && h.state().speech.open_window() == Some(Window::Model));
    // It comes: the assistant is done, and what the user wanted begins and is theirs.
    brings(&mut h);
    let model = splice_speech::models::named("english").unwrap();
    std::fs::create_dir_all(dir.join("config/speech")).unwrap();
    std::fs::File::create(model.path(&dir.join("config/speech"))).unwrap().set_len(model.size).unwrap();
    h.state_mut().speech.has_fetched();
    if stopped {
        h.state_mut().stop_assistant();
        assert!(!h.state().agent.busy());
    } else {
        step_until(&mut h, "the end of the request", |a| !a.agent.busy());
        let told = stand.asked().pop().unwrap().1.to_string();
        assert!(log(&h).contains("Done.") && told.contains("“English” is there"), "{told}");
    }
    let hears = |h: &App| h.state().speech.progress().is_some_and(|p| p.what.starts_with("Transcribing"));
    step_until(&mut h, "the listening", |a| a.speech.progress().is_some_and(|p| p.what.starts_with("Transcribing")));
    assert!(h.state().speech.open_window().is_none());
    h.state_mut().stop_assistant();
    h.step();
    assert!(hears(&h), "nobody but the user ends it");
    h.state_mut().run(Command::Speech(Do::Cancel)).unwrap();
}
