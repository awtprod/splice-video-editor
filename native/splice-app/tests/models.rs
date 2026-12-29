//! The models that nets are in: their window, a fetch that is stopped or brings something else, and the
//! assistant's tool. Nothing here goes to the internet: files come from a server in the test. With the
//! real files in the folder `SPLICE_MODELS` names, a whole fetch is made as well.

mod common;

use std::io::{BufRead as _, BufReader, Write as _};
use std::net::TcpListener;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use common::gui::{harness, shoot, step_until};
use common::stand::{Form, Says, Stand, talk_to, told};
use egui_kittest::kittest::Queryable as _;
use serde_json::json;
use splice_app::commands::Command;
use splice_app::models_ui::Do;
use splice_models::packs::named;

/// Serves `data` to everyone who asks, from where they ask on: half of it, and the rest once `go` is true.
fn serve(data: Vec<u8>, go: &Arc<AtomicBool>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let at = format!("http://{}/model", listener.local_addr().unwrap());
    let go = go.clone();
    std::thread::spawn(move || {
        for s in listener.incoming() {
            let mut s = s.unwrap();
            let lines = BufReader::new(s.try_clone().unwrap()).lines().map_while(Result::ok);
            let asked: Vec<String> = lines.take_while(|l| !l.is_empty()).map(|l| l.to_lowercase()).collect();
            let from = asked.iter().find_map(|l| l.strip_prefix("range: bytes=")?.trim_end_matches('-').parse().ok());
            let (from, all) = (from.unwrap_or(0usize), data.len());
            let (how, range) = match from {
                0 => ("200 OK", String::new()),
                n => ("206 Partial Content", format!("content-range: bytes {n}-{}/{all}\r\n", all - 1)),
            };
            let long = all - from;
            let head = format!("HTTP/1.1 {how}\r\ncontent-length: {long}\r\n{range}connection: close\r\n\r\n");
            let (now, later) = data[from..].split_at(long / 2);
            // (Whoever has gone away is served no more.)
            if s.write_all(head.as_bytes()).and_then(|()| s.write_all(now)).is_err() {
                continue;
            }
            while !go.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(5));
            }
            let _ = s.write_all(later);
        }
    });
    at
}

/// A file of the size of a pack's, with nothing in it: there, as far as anybody can tell without reading.
fn put(config: &Path, pack: &str) {
    let p = named(pack).unwrap();
    let folder = p.folder(&config.join("models"));
    std::fs::create_dir_all(&folder).unwrap();
    for f in p.files {
        std::fs::File::create(f.path(&folder)).unwrap().set_len(f.size).unwrap();
    }
}

#[test]
fn a_model_is_fetched_only_when_asked_stopped_and_gone_on_with() {
    let dir = common::scratch("models-window");
    let mut app = common::app(&dir);
    let voice = named("voice").unwrap();
    let go = Arc::new(AtomicBool::new(false));
    app.models.fetches_from = Some(serve(vec![7; voice.size() as usize], &go));
    let mut h = harness(app, None, [1280.0, 800.0]);
    h.state_mut().run(Command::Models(Do::Show)).unwrap();
    h.run_steps(3);
    shoot(&mut h, "models");
    assert!(!h.state().models.busy() && !dir.join("config/models").exists(), "nothing by itself");
    let status =
        |h: &egui_kittest::Harness<'_, splice_app::app::SpliceApp>| h.state().status.as_ref().unwrap().text.clone();

    h.get_by_label("Fetch “Voice”").click();
    step_until(&mut h, "some of it", |a| a.models.progress().is_some_and(|p| p.1 > 0.1));
    h.run_steps(2);
    shoot(&mut h, "models-fetching");
    let e = h.state_mut().run(Command::Models(Do::Fetch("depth"))).unwrap_err();
    assert!(e.contains("fetching “Voice” already"), "{e}");
    h.get_by_label("Stop “Voice”").click();
    step_until(&mut h, "the stop", |a| !a.models.busy());
    h.run_steps(2);
    assert!(status(&h).contains("is kept for the next time"), "{}", status(&h));
    let part = dir.join("config/models/voice/deepfilter.onnx.part");
    let begun = std::fs::metadata(&part).unwrap().len();
    assert!(begun > 0 && begun < voice.size());

    // It goes on from there. What comes is not the model, and does not stay.
    go.store(true, Ordering::Relaxed);
    step_until(&mut h, "the other fetch's end", |_| voice.files[0].alone(part.parent().unwrap()).is_ok());
    // (One that went on behind the stop would have come to the end, and deleted it as the wrong model.)
    let left = std::fs::metadata(&part).expect("it stopped").len();
    assert!((begun..voice.size()).contains(&left), "{left}");
    h.get_by_label("Fetch “Voice”").click();
    let said = |a: &splice_app::app::SpliceApp, what| a.status.as_ref().is_some_and(|s| s.text.contains(what));
    step_until(&mut h, "its end", |a| said(a, "not the model that was asked for") && !a.models.busy());
    assert!(!part.exists() && !part.with_extension("").exists());

    // One that is there can go.
    put(&dir.join("config"), "subject");
    h.state_mut().run(Command::Models(Do::Show)).unwrap();
    h.run_steps(2);
    assert!(h.query_by_label("Fetch “Subject”").is_none());
    h.get_by_label("Remove “Subject”").click();
    h.run_steps(3);
    assert!(h.query_by_label("Fetch “Subject”").is_some() && status(&h).contains("removed"), "{}", status(&h));
    assert_eq!(named("subject").unwrap().there(&dir.join("config/models")), 0);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The assistant's tool asks however freely it may work, says what comes from where, and a request that
/// is stopped stops the fetch.
#[test]
fn the_assistant_fetches_a_model_only_after_a_yes_of_its_own() {
    let dir = common::scratch("models-chat");
    let mut app = common::app(&dir);
    put(&dir.join("config"), "depth");
    let voice = named("voice").unwrap();
    let go = Arc::new(AtomicBool::new(false));
    app.models.fetches_from = Some(serve(vec![7; voice.size() as usize], &go));
    app.prefs.assistant.at_once = true;
    let get = |what| Says::Answer("", vec![("get_model", what)]);
    let stand = Stand::start(
        Form::Claude,
        vec![
            get(json!({ "model": "depth" })),
            get(json!({ "model": "depth", "remove": true })),
            get(json!({ "model": "voice" })),
            Says::Answer("Done.", vec![]),
        ],
    );
    talk_to(&mut app, &stand, Form::Claude);
    let mut h = harness(app, None, [1280.0, 800.0]);
    h.state_mut().tell_assistant("fetch what is needed", false).unwrap();
    let mut asked = Vec::new();
    for _ in 0..3 {
        step_until(&mut h, "a question", |a| !a.agent.asked().is_empty());
        asked.extend(h.state().agent.asked().iter().map(|a| a.0.to_string()));
        h.state_mut().answer_assistant(true, false);
        h.step();
    }
    // (Joined one by one: Windows shows a slash that is in a name as it is.)
    let to = dir.join("config").join("models").join("voice");
    assert_eq!(
        asked,
        [
            "Look whether the model “Depth” is there (it is)".to_string(),
            "Remove the model “Depth” from this computer".into(),
            format!(
                "Fetch the model “Voice”, 9 MB from huggingface.co/soniqo/DeepFilterNet3-ONNX, into {}. Its licence: MIT or Apache-2.0 (DeepFilterNet3, Hendrik Schröter)",
                to.display()
            ),
        ]
    );
    step_until(&mut h, "some of it", |a| a.models.progress().is_some_and(|p| p.1 > 0.0));
    assert!(told(&stand, 0, 0).0.contains("there already") && told(&stand, 1, 0).0.contains("removed"));
    assert!(!named("depth").unwrap().is_in(&dir.join("config/models")));
    // (The server holds the rest back: nothing but the stop ends it.)
    h.state_mut().stop_assistant();
    step_until(&mut h, "the fetch's end", |a| !a.models.busy());
    let begun = std::fs::metadata(to.join("deepfilter.onnx.part")).unwrap().len();
    assert!(begun > 0 && begun < voice.size());
    go.store(true, Ordering::Relaxed);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Several calls at once, which one yes covers: a model that goes meanwhile is not fetched, for that was
/// not asked; and a second fetch begins when the first has ended.
#[test]
fn a_yes_is_for_what_was_asked_and_two_fetches_follow_each_other() {
    let dir = common::scratch("models-round");
    let mut app = common::app(&dir);
    put(&dir.join("config"), "depth");
    let nobody = TcpListener::bind("127.0.0.1:0").unwrap();
    nobody.set_nonblocking(true).unwrap();
    app.models.fetches_from = Some(format!("http://{}/model", nobody.local_addr().unwrap()));
    let get = |what| ("get_model", what);
    let stand = Stand::start(
        Form::Claude,
        vec![
            Says::Answer("", vec![get(json!({ "model": "depth", "remove": true })), get(json!({ "model": "depth" }))]),
            Says::Answer("Done.", vec![]),
            Says::Answer("", vec![get(json!({ "model": "voice" })), get(json!({ "model": "depth" }))]),
            Says::Answer("Done.", vec![]),
        ],
    );
    talk_to(&mut app, &stand, Form::Claude);
    let mut h = harness(app, None, [1280.0, 800.0]);
    h.state_mut().tell_assistant("make room, then look", false).unwrap();
    step_until(&mut h, "the question", |a| !a.agent.asked().is_empty());
    let asked: Vec<String> = h.state().agent.asked().iter().map(|a| a.0.to_string()).collect();
    assert_eq!(asked[1..], ["Look whether the model “Depth” is there (it is)"], "{asked:?}");
    h.state_mut().answer_assistant(true, false);
    step_until(&mut h, "the end", |a| !a.agent.busy());
    assert!(told(&stand, 0, 0).0.contains("removed"));
    let second = told(&stand, 0, 1).0;
    assert!(second.contains("not there any more") && second.contains("Call this again"), "{second}");
    assert!(!h.state().models.busy());
    // (Others may knock: there are programs that ask every open port for its first page. A fetch wants the model.)
    while let Ok((s, _)) = nobody.accept() {
        s.set_nonblocking(false).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let mut asked = String::new();
        let _ = BufReader::new(s).read_line(&mut asked);
        assert!(!asked.starts_with("GET /model"), "nothing was asked for: {asked}");
    }

    let size = named("voice").unwrap().size() as usize;
    h.state_mut().models.fetches_from = Some(serve(vec![7; size], &Arc::new(AtomicBool::new(true))));
    h.state_mut().tell_assistant("fetch both", false).unwrap();
    step_until(&mut h, "the question", |a| !a.agent.asked().is_empty());
    assert!(h.state().agent.asked().iter().all(|a| a.0.starts_with("Fetch the model")));
    h.state_mut().answer_assistant(true, false);
    step_until(&mut h, "the end", |a| !a.agent.busy());
    // (What comes is neither.)
    assert!(told(&stand, 2, 0).0.contains("not the model that was asked for"), "{}", told(&stand, 2, 0).0);
    assert!(told(&stand, 2, 1).0.contains("The connection broke off"), "{}", told(&stand, 2, 1).0);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A model that something waits for is waited for until it comes, whatever becomes of another's fetch; and one
/// whose fetch has just ended can be removed at once.
#[test]
fn what_waits_for_a_model_waits_on_when_another_does_not_come() {
    let dir = common::scratch("models-waits");
    let mut app = common::app(&dir);
    // (Nobody is at that address any more.)
    let gone = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
    app.models.fetches_from = Some(format!("http://{gone}/model"));
    let mut h = harness(app, None, [1280.0, 800.0]);
    let waits = "This needs the model “Subject”. It goes on once that is there.";
    assert!(!h.state_mut().has_pack("subject", Command::Models(Do::Close)));
    h.run_steps(2);
    assert!(h.query_by_label(waits).is_some());
    // One that fails, and one that is stopped.
    h.state_mut().run(Command::Models(Do::Fetch("voice"))).unwrap();
    step_until(&mut h, "its end", |a| !a.models.busy());
    h.run_steps(2);
    assert!(h.query_by_label(waits).is_some(), "it failed");
    let go = Arc::new(AtomicBool::new(false));
    h.state_mut().models.fetches_from = Some(serve(vec![7; named("voice").unwrap().size() as usize], &go));
    h.state_mut().run(Command::Models(Do::Fetch("voice"))).unwrap();
    h.state_mut().run(Command::Models(Do::Stop)).unwrap();
    h.run_steps(2);
    assert!(h.query_by_label(waits).is_some(), "it was stopped");
    go.store(true, Ordering::Relaxed);
    // What it waits for is stopped: it waits no more.
    h.state_mut().run(Command::Models(Do::Fetch("subject"))).unwrap();
    h.state_mut().run(Command::Models(Do::Stop)).unwrap();
    h.run_steps(2);
    assert!(h.query_by_label(waits).is_none());

    // (Without a frame between the end and the removal.)
    h.state_mut().models.fetches_from = Some(format!("http://{gone}/model"));
    h.state_mut().run(Command::Models(Do::Fetch("depth"))).unwrap();
    let end = std::time::Instant::now() + Duration::from_secs(20);
    while let Err(e) = h.state_mut().run(Command::Models(Do::Remove("depth"))) {
        assert!(std::time::Instant::now() < end, "{e}");
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// With the real files: a fetch to its end, and the net it brings opens.
#[test]
fn a_real_model_comes_and_can_be_opened() {
    let Some(real) = std::env::var_os("SPLICE_MODELS") else {
        eprintln!("SPLICE_MODELS is not set, skipped");
        return;
    };
    let dir = common::scratch("models-real");
    let mut app = common::app(&dir);
    let voice = named("voice").unwrap();
    let data = std::fs::read(voice.files[0].path(&voice.folder(Path::new(&real)))).unwrap();
    app.models.fetches_from = Some(serve(data, &Arc::new(AtomicBool::new(true))));
    let mut h = harness(app, None, [1280.0, 800.0]);
    h.state_mut().run(Command::Models(Do::Fetch("voice"))).unwrap();
    step_until(&mut h, "the model", |a| !a.models.busy());
    let folder = dir.join("config/models");
    let file = voice.checked(&folder, "deepfilter.onnx", &false.into()).unwrap();
    splice_models::Net::open(&file, 2).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}
