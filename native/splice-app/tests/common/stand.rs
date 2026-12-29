//! A stand-in for a model's service: recorded answers in the service's own form, over a real
//! connection; and an application that talks to it.

use std::io::{Read as _, Write as _};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use egui_kittest::Harness;
use serde_json::{Value, json};
use splice_app::agent::Entry;
use splice_app::agent::keys::{Key, Keys, Store};
use splice_app::agent::service::Service;
use splice_app::agent::tools::{self, Did};
use splice_app::app::SpliceApp;
use splice_app::commands::Command;
use splice_app::dialogs::Dialog;

use super::gui::step_until;

pub const SOON: Duration = Duration::from_secs(60);

/// What the stand-in answers next.
pub enum Says {
    /// An answer: words, then calls of tools.
    Answer(&'static str, Vec<(&'static str, Value)>),
    /// The same, cut off by the limit on its length.
    CutOff(&'static str, Vec<(&'static str, Value)>),
    Status(u16, &'static str),
    /// The first words, and then nothing more.
    Hangs(&'static str),
}

pub struct Stand {
    pub address: String,
    /// Each request's head and body.
    asked: Arc<Mutex<Vec<(String, Value)>>>,
}

impl Stand {
    pub fn start(form: Form, script: Vec<Says>) -> Stand {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a port");
        let address = format!("http://{}", listener.local_addr().expect("its address"));
        let asked: Arc<Mutex<Vec<(String, Value)>>> = Arc::default();
        let seen = asked.clone();
        std::thread::spawn(move || {
            let mut held = Vec::new();
            for (n, says) in script.into_iter().enumerate() {
                let (mut s, head, body) = next_request(&listener);
                seen.lock().unwrap().push((head, body));
                let (status, text) = match &says {
                    Says::Status(code, body) => (*code, (*body).to_string()),
                    Says::Answer(words, calls) => (200, stream(form, n, words, calls, None)),
                    Says::CutOff(words, calls) => (200, stream(form, n, words, calls, Some("max_tokens"))),
                    Says::Hangs(words) => {
                        let all = stream(form, n, words, &[], None);
                        (200, all[..all.find("content_block_stop").expect("a block")].to_string())
                    }
                };
                let kind = if status == 200 { "text/event-stream" } else { "application/json" };
                let _ = write!(s, "HTTP/1.1 {status} X\r\ncontent-type: {kind}\r\nconnection: close\r\n\r\n{text}");
                let _ = s.flush();
                if matches!(says, Says::Hangs(_)) {
                    held.push(s);
                }
            }
            // (Anything more is a surprise to the test that reads `asked`.)
            loop {
                let (_, head, body) = next_request(&listener);
                seen.lock().unwrap().push((head, body));
            }
        });
        Stand { address, asked }
    }

    pub fn asked(&self) -> Vec<(String, Value)> {
        self.asked.lock().unwrap().clone()
    }

    /// The answers to the tools in the last request.
    pub fn answers(&self) -> Vec<Value> {
        let asked = self.asked();
        let last = asked.last().expect("asked").1["messages"].as_array().expect("messages").last().cloned();
        let content = last.expect("a message")["content"].as_array().cloned().unwrap_or_default();
        content.into_iter().filter(|c| c["type"] == "tool_result").collect()
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum Form {
    Claude,
    Chat,
}

/// The next request of the application's. (Other programs on a computer look at every port that
/// opens: what they send is nobody's here. One that says nothing is waited for only so long, less
/// than a test waits for its chat; but the application's own thread can stand still for seconds
/// between connecting and sending, and is no program to be hung up on.)
pub fn next_request(listener: &TcpListener) -> (TcpStream, String, Value) {
    loop {
        let (mut s, _) = listener.accept().expect("a connection");
        let _ = s.set_read_timeout(Some(SOON / 2));
        let (head, body) = read_request(&mut s);
        if body.is_object() {
            return (s, head, body);
        }
    }
}

pub fn read_request(s: &mut TcpStream) -> (String, Value) {
    let (mut all, mut buffer) = (Vec::new(), [0u8; 65536]);
    loop {
        let n = s.read(&mut buffer).unwrap_or(0);
        all.extend_from_slice(&buffer[..n]);
        if let Some(end) = all.windows(4).position(|w| w == b"\r\n\r\n") {
            let (head, body) = (String::from_utf8_lossy(&all[..end]).to_ascii_lowercase(), &all[end + 4..]);
            let long = head.lines().find_map(|l| l.strip_prefix("content-length: ")?.trim().parse().ok()).unwrap_or(0);
            if body.len() >= long || n == 0 {
                return (head, serde_json::from_slice(body).unwrap_or(Value::Null));
            }
        }
        if n == 0 {
            return (String::new(), Value::Null);
        }
    }
}

/// An answer as the services stream it.
pub fn stream(form: Form, n: usize, words: &str, calls: &[(&str, Value)], stop: Option<&str>) -> String {
    let mut out = String::new();
    let mut say = |v: Value| out.push_str(&format!("data: {v}\n\n"));
    if form == Form::Chat {
        say(json!({ "choices": [{ "index": 0, "delta": { "role": "assistant", "content": words } }] }));
        for (i, (name, input)) in calls.iter().enumerate() {
            let f = json!({ "name": name, "arguments": input.to_string() });
            let c = json!({ "index": i, "id": format!("call-{n}-{i}"), "type": "function", "function": f });
            say(json!({ "choices": [{ "index": 0, "delta": { "tool_calls": [c] } }] }));
        }
        let why = if calls.is_empty() { "stop" } else { "tool_calls" };
        say(json!({ "choices": [{ "index": 0, "delta": {}, "finish_reason": why }] }));
        say(json!({ "choices": [], "usage": { "prompt_tokens": 100, "completion_tokens": 10 } }));
        out.push_str("data: [DONE]\n\n");
        return out;
    }
    say(json!({ "type": "message_start", "message": { "usage": { "input_tokens": 100, "output_tokens": 1 } } }));
    say(json!({ "type": "content_block_start", "index": 0, "content_block": { "type": "text", "text": "" } }));
    say(json!({ "type": "content_block_delta", "index": 0, "delta": { "type": "text_delta", "text": words } }));
    say(json!({ "type": "content_block_stop", "index": 0 }));
    for (i, (name, input)) in calls.iter().enumerate() {
        let block = json!({ "type": "tool_use", "id": format!("call-{n}-{i}"), "name": name, "input": {} });
        say(json!({ "type": "content_block_start", "index": i + 1, "content_block": block }));
        let d = json!({ "type": "input_json_delta", "partial_json": input.to_string() });
        say(json!({ "type": "content_block_delta", "index": i + 1, "delta": d }));
        say(json!({ "type": "content_block_stop", "index": i + 1 }));
    }
    let stop = stop.unwrap_or(if calls.is_empty() { "end_turn" } else { "tool_use" });
    say(json!({ "type": "message_delta", "delta": { "stop_reason": stop }, "usage": { "output_tokens": 10 } }));
    say(json!({ "type": "message_stop" }));
    out
}

/// The application with three clips on V1 (each with its sound), talking to `service`.
pub fn app_for(dir: &Path, service: &Stand, form: Form) -> SpliceApp {
    let mut app = with_clips(dir);
    talk_to(&mut app, service, form);
    app
}

pub fn talk_to(app: &mut SpliceApp, service: &Stand, form: Form) {
    app.agent.keys = Keys::with(Store::memory());
    let s = &mut app.prefs.assistant;
    s.service = if form == Form::Claude { Service::Claude } else { Service::Other };
    s.set_address(&service.address);
    if form == Form::Chat {
        s.set_model("a-model");
    }
    let origin = s.at().expect("an address").origin;
    let wake = app.agent.wake();
    app.agent.keys.set(&origin, Key::new("secret-key"), &wake);
}

/// Three clips of two seconds one after another, with their sound.
pub fn with_clips(dir: &Path) -> SpliceApp {
    let media = super::media(dir);
    let mut app = super::app(dir);
    app.run(Command::Import(vec![media.prores.clone(), media.h264, media.tone])).expect("import");
    super::wait_probes(&mut app);
    let id = super::media_id(&app, &media.prores);
    for _ in 0..3 {
        call(&mut app, "add_clip", json!({ "media": id.as_str(), "mode": "append" }));
    }
    app.doc.editor.end_joined();
    app
}

pub fn try_call(app: &mut SpliceApp, name: &str, args: &Value) -> Result<Value, String> {
    let tool = tools::named(name).unwrap_or_else(|| panic!("no tool {name}"));
    let args = tools::checked(tool, args)?;
    let _ = (tool.says)(app.doc.project(), &args);
    match tools::run(app, tool, &args)? {
        Did::Said(t) => Ok(serde_json::from_str(&t).unwrap_or(Value::String(t))),
        Did::Soon(rx) => {
            let seen = rx.recv_timeout(SOON).expect("an answer")?;
            Ok(serde_json::from_str(&seen.text).unwrap_or(Value::String(seen.text)))
        }
        Did::Importing => {
            super::wait_probes(app);
            Ok(Value::Null)
        }
        Did::Exporting(_) => panic!("only without a window"),
        Did::Measuring(..) | Did::Once(..) | Did::Converting(_) => panic!("what takes a while is asked for in a chat"),
    }
}

pub fn call(app: &mut SpliceApp, name: &str, args: Value) -> Value {
    try_call(app, name, &args).unwrap_or_else(|e| panic!("{name} {args}: {e}"))
}

pub fn clips(app: &SpliceApp, track: &str) -> Vec<String> {
    let mut c: Vec<_> = app.doc.project().clips.iter().filter(|c| c.track.to_string() == track).collect();
    c.sort_by_key(|c| c.start);
    c.into_iter().map(|c| c.id.to_string()).collect()
}

/// Sends a message in the running window and says yes to every question, until the answer is
/// there; the questions.
pub fn asks(h: &mut Harness<'_, SpliceApp>, words: &str) -> Vec<String> {
    h.state_mut().tell_assistant(words, false).expect("sent");
    until_idle(h)
}

/// The rest of a request, with a yes to every question.
pub fn until_idle(h: &mut Harness<'_, SpliceApp>) -> Vec<String> {
    let mut asked = Vec::new();
    step_until(h, "the assistant", |a| !a.agent.busy() || !a.agent.asked().is_empty());
    while h.state().agent.busy() {
        let now = h.state().agent.asked();
        if now.is_empty() {
            h.step();
            std::thread::sleep(Duration::from_millis(5));
        } else {
            asked.extend(now.iter().map(|(s, _)| (*s).to_string()));
            h.state_mut().answer_assistant(true, false);
        }
        let leaves = |a: &SpliceApp| matches!(a.dialog, Some(Dialog::Unsaved(_)));
        step_until(h, "the assistant", |a| !a.agent.busy() || !a.agent.asked().is_empty() || leaves(a));
        if leaves(h.state()) {
            // (The program's own question: it is the test's to answer.)
            (0..3).for_each(|_| h.step());
            break;
        }
    }
    // (A chat that ended early leaves the test with half of its work done: this is why.)
    let log = h.state().agent.log();
    for e in log.iter().rev().take_while(|e| !matches!(e, Entry::You { .. })) {
        if let Entry::Note { text, error: true, .. } = e {
            eprintln!("the chat ended with: {text}");
        }
    }
    asked
}

/// The answer to a call, by the round it was in (from 0) and its place there: its text, and
/// whether it failed.
pub fn told(service: &Stand, round: usize, call: usize) -> (String, bool) {
    let asked = service.asked();
    let messages = asked.last().expect("asked").1["messages"].as_array().cloned().expect("messages");
    let id = format!("call-{round}-{call}");
    let of = |m: &Value| m["content"].as_array().into_iter().flatten().cloned().collect::<Vec<_>>();
    let all = messages.iter().flat_map(of);
    let a = all.into_iter().find(|c| c["type"] == "tool_result" && c["tool_use_id"] == id.as_str());
    let a = a.unwrap_or_else(|| panic!("no answer to {id}"));
    let text = a["content"].as_str().or(a["content"][0]["text"].as_str()).unwrap_or_default();
    (text.to_string(), a["is_error"] == true)
}

/// The same, which has to have worked.
pub fn did(service: &Stand, round: usize, call: usize) -> String {
    let (text, failed) = told(service, round, call);
    assert!(!failed, "{text}");
    text
}
