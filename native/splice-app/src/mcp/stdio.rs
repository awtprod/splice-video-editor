//! The protocol over a program's standard input and output, a message to a line: how programs
//! that start their servers themselves speak to one. [`window`] hands what they ask for on to
//! the open window.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, sync_channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::protocol::{self, Reaction, Server};
use super::{Access, Job, serve};

/// How long calls under way are waited for after the client has said its last word.
const LAST: Duration = Duration::from_secs(5);
/// The most lines read ahead of the one that is being answered.
const WAITING: usize = 100;

/// The calls under way, by their ids.
type Under = Arc<Mutex<HashMap<String, Arc<AtomicBool>>>>;

/// What comes in, and when the last of it did. Calls that are sent at once are taken one after another:
/// none of them was thought of with the answer to another.
struct Heard<R>(R, Instant);

impl<R: Read> Read for Heard<R> {
    fn read(&mut self, to: &mut [u8]) -> std::io::Result<usize> {
        let n = self.0.read(to);
        self.1 = Instant::now();
        n
    }
}

/// The lines that come in, each with when it did: also while one before it is still being answered.
fn lines(input: impl Read + Send + 'static) -> Receiver<(Vec<u8>, Instant)> {
    let (tx, rx) = sync_channel(WAITING);
    std::thread::spawn(move || {
        let mut input = BufReader::new(Heard(input, Instant::now()));
        let mut line = Vec::new();
        while matches!(input.read_until(b'\n', &mut line), Ok(n) if n > 0) {
            if tx.send((std::mem::take(&mut line), input.get_ref().1)).is_err() {
                break;
            }
        }
    });
    rx
}

/// Answers what comes in until there is no more.
pub fn talk(server: &Server, input: impl Read + Send + 'static, output: impl Write + Send + 'static) {
    let output = Arc::new(Mutex::new(output));
    let say = move |v: &Value| {
        let mut o = output.lock().unwrap_or_else(|e| e.into_inner());
        // (A client that no longer reads has gone: the end of its words comes next.)
        let _ = writeln!(o, "{v}").and_then(|()| o.flush());
    };
    let under = Under::default();
    for (line, came) in lines(input) {
        if line.trim_ascii().is_empty() {
            continue;
        }
        let Ok(message) = serde_json::from_slice::<Value>(&line) else {
            say(&protocol::refuse(&Value::Null, -32700, "This is not valid JSON."));
            continue;
        };
        let (batch, all) = match message {
            Value::Array(all) => (true, all),
            one => (false, vec![one]),
        };
        // (Answers to several at once come one by one but for this: they are one line.)
        let mut said = Vec::new();
        for m in &all {
            if m["method"] == "notifications/cancelled" {
                let id = m["params"]["requestId"].to_string();
                if let Some(gone) = under.lock().unwrap_or_else(|e| e.into_inner()).get(&id) {
                    gone.store(true, Ordering::Release);
                }
                continue;
            }
            match server.take(m, came) {
                Reaction::Nothing => {}
                Reaction::Say(v) => said.push(v),
                Reaction::Later(p) if batch => said.push(p.response(p.answer.recv().ok())),
                Reaction::Later(p) => {
                    let id = p.id.to_string();
                    under.lock().unwrap_or_else(|e| e.into_inner()).insert(id.clone(), p.gone.clone());
                    let (say, under) = (say.clone(), under.clone());
                    std::thread::spawn(move || {
                        let v = p.response(p.answer.recv().ok());
                        if !p.gone.load(Ordering::Acquire) {
                            say(&v);
                        }
                        under.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
                    });
                }
            }
        }
        match said.pop() {
            Some(v) if !batch => say(&v),
            Some(v) => {
                said.push(v);
                say(&said.into());
            }
            None => {}
        }
    }
    let until = Instant::now() + LAST;
    while !under.lock().unwrap_or_else(|e| e.into_inner()).is_empty() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// A server whose calls are done by the window that is open, found by its settings folder.
pub fn window(folder: PathBuf) -> Server {
    Server { send: Box::new(move |job| hand_on(job, folder.clone())), alone: false, joined: None, shut: Arc::default() }
}

fn hand_on(job: Job, folder: PathBuf) {
    std::thread::spawn(move || {
        let result = ask(&job, &folder).unwrap_or_else(|e| protocol::answer(Err(e)));
        let _ = job.answer.send(result);
    });
}

fn ask(job: &Job, folder: &Path) -> Result<Value, String> {
    let closed = "Splice is not open, or it does not let other programs in: ask the user to open Splice and to switch on \"Let other programs edit here\" (Assistant, the model's name, Other programs).";
    let access = Access::load(folder).filter(|a| a.open).ok_or(closed)?;
    let lost = |e: std::io::Error| match e.kind() {
        std::io::ErrorKind::ConnectionRefused => closed.to_string(),
        _ => format!("The connection to Splice was lost: {e}."),
    };
    if !serve::is_window(&access).map_err(lost)? {
        return Err("Another program answers at Splice's address, so nothing was sent to it: ask the user to open Splice and to choose \"Use another port\" (Assistant, the model's name, Other programs).".into());
    }
    let message = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {
            "name": job.tool.name,
            "arguments": job.args,
            "_meta": {
                "io.modelcontextprotocol/protocolVersion": protocol::VERSION,
                "io.modelcontextprotocol/clientInfo": { "name": "splice-mcp-window", "version": env!("CARGO_PKG_VERSION") },
                "io.modelcontextprotocol/clientCapabilities": {},
            },
        },
    });
    let (gone, done) = (job.gone.clone(), Arc::new(AtomicBool::new(false)));
    let over = done.clone();
    let got = serve::send(&access, &message, move |s| {
        // (Given up here, it is given up there: the window looks whether we are still on the line.)
        std::thread::spawn(move || {
            while !over.load(Ordering::Acquire) {
                if gone.load(Ordering::Acquire) {
                    let _ = s.shutdown(std::net::Shutdown::Both);
                    return;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        });
    });
    done.store(true, Ordering::Release);
    let mut response = match got {
        Err(e) => return Err(lost(e)),
        Ok(None) => return Err("Splice did not accept the call: its access may have been renewed. Try again.".into()),
        Ok(Some(v)) => v,
    };
    if let Some(e) = response["error"]["message"].as_str() {
        return Err(e.into());
    }
    let mut result = response["result"].take();
    if let Some(r) = result.as_object_mut() {
        r.retain(|k, _| k == "content" || k == "isError");
    }
    Ok(result)
}
