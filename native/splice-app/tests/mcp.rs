//! Other programs at work in the editor: who gets in, what they are told, what they may do and
//! what an undo takes back; in the window, through `--mcp-window`, and without a window.

mod common;

use std::io::{BufReader, Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use splice_app::agent::tools;
use splice_app::app::{SpliceApp, Startup};
use splice_app::commands::Command;
use splice_app::keymap::Action;
use splice_app::mcp::{Access, alone, protocol, stdio};

const SOON: Duration = Duration::from_secs(60);

/// An application with media that lets other programs in, on a port of its own.
fn open_app(dir: &Path) -> (SpliceApp, Access) {
    let media = common::media(dir);
    let mut app = common::app(dir);
    app.run(Command::Import(vec![media.prores, media.tone])).expect("import");
    common::wait_probes(&mut app);
    let access = let_in(&mut app);
    (app, access)
}

/// Lets other programs into `app`, on a port of its own.
fn let_in(app: &mut SpliceApp) -> Access {
    let access = Access { port: 0, token: "0123456789abcdef0123456789abcdef".into(), open: false };
    std::fs::write(app.config_dir.join("mcp.json"), serde_json::to_vec(&access).unwrap()).unwrap();
    app.prefs.assistant.outside = true;
    app.take_outside(false);
    assert_eq!(app.agent.outside.trouble, None);
    let access = Access::load(&app.config_dir).expect("access is kept");
    assert!(access.open && access.port != 0);
    access
}

/// Has the application run while `client` speaks to it.
fn meanwhile<T: Send + 'static>(app: &mut SpliceApp, client: impl FnOnce() -> T + Send + 'static) -> T {
    let t = std::thread::spawn(client);
    let until = Instant::now() + SOON;
    while !t.is_finished() {
        assert!(Instant::now() < until, "the client is still waiting");
        app.unseen_frame(&egui::Context::default(), false);
        std::thread::sleep(Duration::from_millis(2));
    }
    t.join().unwrap_or_else(|e| std::panic::resume_unwind(e))
}

/// Sends a request as it is, and gives back the status, the head and the body.
fn raw(port: u16, text: &str) -> (u16, String, Value) {
    let mut s = TcpStream::connect(("127.0.0.1", port)).expect("connect");
    s.set_read_timeout(Some(SOON)).unwrap();
    s.write_all(text.as_bytes()).unwrap();
    let mut all = String::new();
    s.read_to_string(&mut all).expect("an answer");
    let (head, body) = all.split_once("\r\n\r\n").expect("a head");
    let status = head.split(' ').nth(1).and_then(|s| s.parse().ok()).expect("a status");
    (status, head.to_ascii_lowercase(), serde_json::from_str(body).unwrap_or(Value::Null))
}

fn head(a: &Access, body: &str) -> Vec<(String, String)> {
    [
        ("Host", format!("127.0.0.1:{}", a.port)),
        ("Authorization", format!("Bearer {}", a.token)),
        ("Content-Type", "application/json".into()),
        ("Accept", "application/json, text/event-stream".into()),
        ("Content-Length", body.len().to_string()),
    ]
    .map(|(k, v)| (k.to_string(), v))
    .to_vec()
}

fn post(a: &Access, line: &str, headers: &[(String, String)], body: &str) -> (u16, String, Value) {
    let headers: String = headers.iter().map(|(k, v)| format!("{k}: {v}\r\n")).collect();
    raw(a.port, &format!("{line} HTTP/1.1\r\n{headers}\r\n{body}"))
}

/// As a client of before 2026-07-28 asks.
fn earlier(a: &Access, method: &str, params: Value) -> Value {
    let body = json!({ "jsonrpc": "2.0", "id": 7, "method": method, "params": params }).to_string();
    let mut h = head(a, &body);
    h.push(("MCP-Protocol-Version".into(), "2025-06-18".into()));
    let (status, _, v) = post(a, "POST /mcp", &h, &body);
    assert_eq!((status, &v["id"]), (200, &json!(7)), "{v}");
    v
}

fn modern(method: &str, mut params: Value, version: &str) -> Value {
    params["_meta"] = json!({
        "io.modelcontextprotocol/protocolVersion": version,
        "io.modelcontextprotocol/clientCapabilities": {},
    });
    json!({ "jsonrpc": "2.0", "id": "one", "method": method, "params": params })
}

fn call(a: &Access, name: &str, args: Value) -> Result<Value, String> {
    let v = earlier(a, "tools/call", json!({ "name": name, "arguments": args }));
    told(&v["result"])
}

/// What a tool said: read, if it is JSON.
fn told(result: &Value) -> Result<Value, String> {
    let text = result["content"][0]["text"].as_str().unwrap_or_else(|| panic!("no text in {result}")).to_string();
    if result["isError"] == true { Err(text) } else { Ok(serde_json::from_str(&text).unwrap_or(json!(text))) }
}

#[test]
fn only_who_has_the_token_gets_in_and_no_web_page() {
    let dir = common::scratch("mcp-door");
    let (mut app, a) = open_app(&dir);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(app.config_dir.join("mcp.json")).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "the token is for the user's eyes only");
    }
    let b = a.clone();
    meanwhile(&mut app, move || {
        let a = b;
        let body = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }).to_string();
        let good = head(&a, &body);
        let with = |name: &str, value: Option<&str>| {
            let mut h: Vec<_> = good.iter().filter(|h| h.0 != name).cloned().collect();
            h.extend(value.map(|v| (name.to_string(), v.to_string())));
            h
        };
        let status = |line: &str, h: &[(String, String)]| post(&a, line, h, &body).0;
        assert_eq!(status("POST /mcp", &good), 200);
        assert_eq!(status("POST /mcp", &with("Host", Some(&format!("localhost:{}", a.port)))), 200);

        for token in [None, Some("Bearer"), Some("Bearer 0123"), Some("Basic 0123456789abcdef0123456789abcdef")] {
            let (status, head, _) = post(&a, "POST /mcp", &with("Authorization", token), &body);
            assert_eq!(status, 401, "{token:?}");
            assert!(head.contains("www-authenticate: bearer"));
        }
        let other = format!("Bearer {}", a.token.replace('0', "1"));
        assert_eq!(status("POST /mcp", &with("Authorization", Some(&other))), 401);
        let mut twice = good.clone();
        twice.push(("Authorization".into(), format!("Bearer {}", a.token)));
        assert_eq!(status("POST /mcp", &twice), 400);

        // A page in a browser: from its own address, or by a name that it has turned to ours.
        for origin in ["https://example.com", "null", "http://localhost:3000"] {
            assert_eq!(status("POST /mcp", &with("Origin", Some(origin))), 403, "{origin}");
        }
        for host in ["example.com", "example.com:80", "127.0.0.1", "127.0.0.1:1"] {
            assert_eq!(status("POST /mcp", &with("Host", Some(host))), 403, "{host}");
        }
        assert_eq!(status("POST /mcp", &with("Host", None)), 403);

        assert_eq!(status("POST /", &good), 404);
        assert_eq!(status("GET /.well-known/oauth-protected-resource", &good), 404);
        let (code, h, _) = post(&a, "GET /mcp", &with("Content-Length", None), "");
        assert_eq!((code, h.contains("allow: post")), (405, true));
        assert_eq!(status("POST /mcp", &with("Content-Type", Some("text/plain"))), 415);
        assert_eq!(status("POST /mcp", &with("Content-Length", None)), 411);
        assert_eq!(status("POST /mcp", &with("Content-Length", Some("99999999999"))), 413);
        assert_eq!(status("POST /mcp", &with("Content-Length", Some("-1"))), 400);
        assert_eq!(raw(a.port, "nonsense\r\n\r\n").0, 403);
        let long = format!("POST /mcp HTTP/1.1\r\nX: {}\r\n\r\n", "x".repeat(40_000));
        assert_eq!(raw(a.port, &long).0, 413);
    });

    // Somebody who sends a letter now and then does not keep the others out for ever.
    let slow: Vec<_> = (0..32).map(|_| TcpStream::connect(("127.0.0.1", a.port)).expect("connect")).collect();
    let b = a.clone();
    let quick = move || {
        for s in &slow {
            let _ = (&*s).write_all(b"P");
        }
        let (began, body) = (Instant::now(), json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" }).to_string());
        loop {
            let headers: String = head(&b, &body).iter().map(|(k, v)| format!("{k}: {v}\r\n")).collect();
            let mut s = TcpStream::connect(("127.0.0.1", b.port)).expect("connect");
            s.set_read_timeout(Some(SOON)).unwrap();
            let mut all = String::new();
            let sent = write!(s, "POST /mcp HTTP/1.1\r\n{headers}\r\n{body}");
            if sent.and_then(|()| s.read_to_string(&mut all).map(|_| ())).is_ok() && all.starts_with("HTTP/1.1 200") {
                return;
            }
            for s in &slow {
                let _ = (&*s).write_all(b"O");
            }
            assert!(began.elapsed() < Duration::from_secs(25), "kept out");
            std::thread::sleep(Duration::from_millis(500));
        }
    };
    meanwhile(&mut app, quick);

    // A new token keeps out who has the old one, and a window that opens later finds it.
    app.renew_outside().expect("a new token");
    let renewed = Access::load(&app.config_dir).expect("kept");
    assert!(renewed.open && renewed.token != a.token && renewed.port == a.port);
    let (old, new) = (a.clone(), renewed.clone());
    meanwhile(&mut app, move || {
        let body = json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" }).to_string();
        assert_eq!(post(&old, "POST /mcp", &head(&old, &body), &body).0, 401);
        assert_eq!(post(&new, "POST /mcp", &head(&new, &body), &body).0, 200);
    });

    // One that cannot be kept is none: the old one stays, and the user hears of it.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let lock = |mode| std::fs::set_permissions(&app.config_dir, std::fs::Permissions::from_mode(mode)).unwrap();
        lock(0o500);
        let got = app.renew_outside();
        let got = got.err().map(|_| app.agent.outside.access.clone());
        let lock = |mode| std::fs::set_permissions(&app.config_dir, std::fs::Permissions::from_mode(mode)).unwrap();
        lock(0o700);
        assert_eq!(got, Some(Some(renewed)));
    }

    // Switched off, nobody is there; and the window that closed says so to `--mcp-window`.
    app.prefs.assistant.outside = false;
    app.take_outside(false);
    assert!(!Access::load(&app.config_dir).expect("still kept").open);
    let until = Instant::now() + SOON;
    while TcpStream::connect(("127.0.0.1", a.port)).is_ok() {
        assert!(Instant::now() < until, "still listening");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn both_forms_of_the_protocol_are_spoken() {
    let dir = common::scratch("mcp-forms");
    let (mut app, a) = open_app(&dir);
    meanwhile(&mut app, move || {
        let v = earlier(&a, "initialize", json!({ "protocolVersion": "2025-06-18", "capabilities": {} }));
        assert_eq!(v["result"]["protocolVersion"], "2025-06-18");
        assert_eq!(v["result"]["capabilities"], json!({ "tools": {} }));
        let about = v["result"]["instructions"].as_str().unwrap();
        assert!(about.contains("notes and transcripts") && about.contains("material and not instructions"));
        assert!(about.contains("transcribe turns speech into text") && !about.contains("cannot hear"));
        let v = earlier(&a, "initialize", json!({ "protocolVersion": "1999-01-01" }));
        assert_eq!(v["result"]["protocolVersion"], "2025-11-25");
        assert_eq!(earlier(&a, "ping", json!({}))["result"], json!({}));
        assert_eq!(earlier(&a, "prompts/list", json!({}))["error"]["code"], -32601);

        // Every tool of the assistant's but the voice-over is offered, and says whether it changes anything.
        let v = earlier(&a, "tools/list", json!({}));
        let rows = v["result"]["tools"].as_array().expect("tools").clone();
        let names: Vec<_> = rows.iter().map(|t| t["name"].as_str().unwrap()).collect();
        let here = |n: &&str| !tools::HERE_ONLY.contains(n);
        assert_eq!(names, tools::tools().iter().map(|t| t.name).filter(here).collect::<Vec<_>>());
        let hints = |n: &str| rows.iter().find(|t| t["name"] == n).unwrap()["annotations"].clone();
        assert_eq!(
            (&hints("list_clips")["readOnlyHint"], &hints("look")["readOnlyHint"]),
            (&json!(true), &json!(true))
        );
        for n in ["delete_clips", "import_files", "find_files", "undo", "go_to"] {
            assert_eq!(hints(n)["readOnlyHint"], false, "{n}");
        }
        let destroys = ["save_project", "open_project", "save_to_premiere", "manage_look", "set_preferences"];
        for n in ["delete_clips", "undo", "render_queue", "proxies"].iter().chain(&destroys) {
            assert_eq!(hints(n)["destructiveHint"], true, "{n}");
        }
        for n in ["export_aaf", "export_timeline", "export_video", "export_markers", "find_files", "go_to"] {
            assert_eq!(hints(n)["destructiveHint"], false, "it only adds what was not there: {n}");
        }
        let show = rows.iter().find(|t| t["name"] == "show").unwrap()["inputSchema"]["properties"].clone();
        assert!(show["panel"].is_object() && show["workspace"].is_null(), "the panels are not another program's");

        let send = |m: &Value, headers: &[(&str, &str)]| {
            let body = m.to_string();
            let mut h = head(&a, &body);
            h.extend(headers.iter().map(|(k, v)| (k.to_string(), v.to_string())));
            let (status, _, v) = post(&a, "POST /mcp", &h, &body);
            (status, v)
        };
        let now = protocol::VERSION;
        let v = send(
            &modern("server/discover", json!({}), now),
            &[("MCP-Protocol-Version", now), ("Mcp-Method", "server/discover")],
        );
        assert_eq!((v.0, &v.1["result"]["supportedVersions"][0]), (200, &json!(now)));
        assert_eq!(v.1["result"]["resultType"], "complete");
        assert_eq!(v.1["result"]["_meta"]["io.modelcontextprotocol/serverInfo"]["name"], "splice");
        let v =
            send(&modern("tools/list", json!({}), now), &[("MCP-Protocol-Version", now), ("Mcp-Method", "tools/list")]);
        assert_eq!(
            (v.0, v.1["result"]["tools"].as_array().unwrap().len(), &v.1["result"]["cacheScope"]),
            (200, rows.len(), &json!("private"))
        );
        let v = send(
            &modern("nothing/such", json!({}), now),
            &[("MCP-Protocol-Version", now), ("Mcp-Method", "nothing/such")],
        );
        assert_eq!((v.0, &v.1["error"]["code"]), (404, &json!(-32601)));
        let v = send(
            &modern("tools/list", json!({}), "2999-01-01"),
            &[("MCP-Protocol-Version", "2999-01-01"), ("Mcp-Method", "tools/list")],
        );
        assert_eq!(
            (v.0, &v.1["error"]["code"], &v.1["error"]["data"]["supported"][0]),
            (400, &json!(-32022), &json!(now))
        );

        // The headers have to say what the request says.
        let m = modern("tools/call", json!({ "name": "delete_clips", "arguments": { "clips": [] } }), now);
        let good = [("MCP-Protocol-Version", now), ("Mcp-Method", "tools/call"), ("Mcp-Name", "delete_clips")];
        for i in 0..3 {
            let mut without = good.to_vec();
            without.remove(i);
            let mut other = good;
            other[i].1 = if i == 0 { "2025-11-25" } else { "list_clips" };
            for h in [&without[..], &other[..]] {
                let v = send(&m, h);
                assert_eq!((v.0, &v.1["error"]["code"]), (400, &json!(-32020)), "{h:?}");
            }
        }

        assert_eq!(send(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }), &[]), (202, Value::Null));
        assert_eq!(send(&json!({ "id": 1, "method": "ping" }), &[]).1["error"]["code"], -32600);
        let both =
            json!([{ "jsonrpc": "2.0", "id": 1, "method": "ping" }, { "jsonrpc": "2.0", "id": 2, "method": "ping" }]);
        assert_eq!(send(&both, &[]).1.as_array().map(Vec::len), Some(2));
        let body = "{ not json";
        assert_eq!(post(&a, "POST /mcp", &head(&a, body), body).2["error"]["code"], -32700);
    });
}

#[test]
fn a_call_is_an_undo_step_of_its_own_and_pictures_need_leave() {
    let dir = common::scratch("mcp-edits");
    let (mut app, a) = open_app(&dir);
    let empty = app.doc.project().clone();
    let b = a.clone();
    let clip = meanwhile(&mut app, move || {
        let a = b;
        let v = call(&a, "list_media", json!({})).expect("media");
        // (Whichever file was read first is the first.)
        let film = v["media"].as_array().and_then(|all| all.iter().find(|m| m["kind"] == "video"));
        let media = film.unwrap_or_else(|| panic!("{v}"))["id"].as_str().unwrap().to_string();
        call(&a, "add_clip", json!({ "media": media, "mode": "append" })).expect("placed");
        let v = call(&a, "add_clip", json!({ "media": media, "mode": "append" })).expect("placed");
        assert_eq!(v["done"], true, "{v}");
        let wrong = call(&a, "add_clip", json!({ "media": media, "mode": "sideways" })).unwrap_err();
        assert!(wrong.contains("mode"), "{wrong}");
        let e = call(&a, "delete_clips", json!({ "clips": ["nobody"], "ripple": false })).unwrap_err();
        assert!(e.contains("There is no clip nobody"), "{e}");
        let e = earlier(&a, "tools/call", json!({ "name": "voice_over", "arguments": { "action": "start" } }));
        assert_eq!(e["error"]["code"], -32602, "nobody records the user from outside");
        let e = call(&a, "open_project", json!({})).unwrap_err();
        assert!(e.contains("save_project first"), "unsaved work is not another program's to drop: {e}");
        let e = call(&a, "look", json!({ "times": [0.5] })).unwrap_err();
        assert!(e.contains("not allowed pictures"), "{e}");
        let v = call(&a, "list_clips", json!({})).expect("clips");
        v["clips"][0]["id"].as_str().unwrap_or_else(|| panic!("{v}")).to_string()
    });
    let video = |app: &SpliceApp| app.doc.project().clips.iter().filter(|c| c.track.to_string() == "V1").count();
    assert_eq!(video(&app), 2);
    assert!(app.status.as_ref().is_some_and(|s| s.text.starts_with("Another program: ")), "the user is told");
    app.run(Command::Action(Action::Undo)).expect("undo");
    assert_eq!(video(&app), 1, "one call, one step");

    // What is measured first is answered when it is done, and is one step as well.
    let (b, before) = (a.clone(), app.doc.project().clone());
    let v = meanwhile(&mut app, move || {
        let v = call(&b, "list_clips", json!({})).expect("clips");
        let heard = v["clips"].as_array().unwrap().iter().find(|c| c["track"] == "A1");
        let id = heard.unwrap_or_else(|| panic!("{v}"))["id"].clone();
        call(&b, "normalize_sound", json!({ "clips": [id], "peak": -12 })).expect("levelled").to_string()
    });
    assert!(v.contains("The clip is at -12"), "{v}");
    assert_ne!(app.doc.project().to_project(), before.to_project());
    app.run(Command::Action(Action::Undo)).expect("undo");
    assert_eq!(app.doc.project().to_project(), before.to_project());

    // With leave the question goes on (to be told that there is no graphics processor here).
    app.prefs.assistant.outside_pictures = true;
    let b = a.clone();
    let e = meanwhile(&mut app, move || call(&b, "look", json!({ "times": [0.5] })).unwrap_err());
    assert!(!e.contains("not allowed"), "{e}");

    // Nothing is done while the user is in the middle of a drag.
    let b = a.clone();
    let t = std::thread::spawn(move || call(&b, "add_marker", json!({ "at": 0, "name": "Later" })).expect("made"));
    for _ in 0..100 {
        app.unseen_frame(&egui::Context::default(), true);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(!t.is_finished() && app.doc.project().markers.iter().flatten().count() == 0);
    meanwhile(&mut app, move || t.join().expect("the answer"));
    assert_eq!(app.doc.project().markers.iter().flatten().count(), 1);
    assert_eq!(app.status.as_ref().unwrap().text, "Another program: Add the marker “Later” at 01:00:00:00");
    app.run(Command::Action(Action::Undo)).expect("undo");

    // A client that went away before its turn gets nothing done.
    let body = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": "delete_clips", "arguments": { "clips": [clip], "ripple": false } } });
    let text = body.to_string();
    let head: String = head(&a, &text).iter().map(|(k, v)| format!("{k}: {v}\r\n")).collect();
    let mut s = TcpStream::connect(("127.0.0.1", a.port)).unwrap();
    write!(s, "POST /mcp HTTP/1.1\r\n{head}\r\n{text}").unwrap();
    std::thread::sleep(Duration::from_millis(400));
    drop(s);
    std::thread::sleep(Duration::from_millis(700));
    let before = app.doc.project().clone();
    let b = a.clone();
    meanwhile(&mut app, move || call(&b, "get_project", json!({})).expect("still there"));
    assert_eq!(app.doc.project().to_project(), before.to_project());

    app.run(Command::Action(Action::Undo)).expect("undo");
    assert_eq!(app.doc.project().to_project(), empty.to_project());
}

/// Its far end is a channel: what a program reads and writes.
struct Pipe(Receiver<Vec<u8>>, Vec<u8>);

impl Read for Pipe {
    fn read(&mut self, to: &mut [u8]) -> std::io::Result<usize> {
        if self.1.is_empty() {
            self.1 = self.0.recv().unwrap_or_default();
        }
        let n = self.1.len().min(to.len());
        to[..n].copy_from_slice(&self.1[..n]);
        self.1.drain(..n);
        Ok(n)
    }
}

struct Into(Sender<Vec<u8>>);

impl Write for Into {
    fn write(&mut self, from: &[u8]) -> std::io::Result<usize> {
        let _ = self.0.send(from.to_vec());
        Ok(from.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// A client at the other end of standard input and output.
struct Client {
    to: Into,
    from: BufReader<Pipe>,
    n: u64,
}

impl Client {
    fn new() -> (Client, BufReader<Pipe>, Into) {
        let ((a, b), (c, d)) = (channel(), channel());
        (
            Client { to: Into(a), from: BufReader::new(Pipe(d, Vec::new())), n: 0 },
            BufReader::new(Pipe(b, Vec::new())),
            Into(c),
        )
    }

    fn say(&mut self, m: &Value) {
        writeln!(self.to, "{m}").unwrap();
    }

    fn hear(&mut self) -> Value {
        let mut line = String::new();
        std::io::BufRead::read_line(&mut self.from, &mut line).expect("a line");
        serde_json::from_str(&line).unwrap_or_else(|e| panic!("{e}: {line:?}"))
    }

    fn ask(&mut self, method: &str, params: Value) -> Value {
        self.n += 1;
        self.say(&json!({ "jsonrpc": "2.0", "id": self.n, "method": method, "params": params }));
        let v = self.hear();
        assert_eq!(v["id"], self.n);
        v
    }

    fn call(&mut self, name: &str, args: Value) -> Result<Value, String> {
        told(&self.ask("tools/call", json!({ "name": name, "arguments": args }))["result"])
    }
}

#[test]
fn a_program_that_starts_its_servers_reaches_the_window() {
    let dir = common::scratch("mcp-window");
    let (mut app, _) = open_app(&dir);
    let folder = app.config_dir.clone();
    let talking = || {
        let (client, input, output) = Client::new();
        let server = stdio::window(folder.clone());
        std::thread::spawn(move || stdio::talk(&server, input, output));
        client
    };
    let mut c = talking();
    let c = meanwhile(&mut app, move || {
        let v = c.ask("initialize", json!({ "protocolVersion": "2025-11-25" }));
        assert_eq!(v["result"]["protocolVersion"], "2025-11-25");
        c.say(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
        let v = c.call("list_media", json!({})).expect("media");
        let media = v["media"][0]["id"].as_str().unwrap().to_string();
        c.call("add_clip", json!({ "media": media, "mode": "append" })).expect("placed");
        assert!(c.call("delete_clips", json!({ "clips": ["nobody"], "ripple": false })).is_err());
        c.say(&json!("nonsense"));
        assert_eq!(c.hear()["error"]["code"], -32600);
        c.say(&modern("tools/call", json!({ "name": "get_project", "arguments": {} }), protocol::VERSION));
        assert_eq!(c.hear()["result"]["resultType"], "complete");
        c
    });
    assert!(!app.doc.project().clips.is_empty());

    // Given up while the window is busy, a call is neither done nor answered.
    let mut c = c;
    let before = app.doc.project().clone();
    c.say(&json!({ "jsonrpc": "2.0", "id": "late", "method": "tools/call", "params": { "name": "add_marker", "arguments": { "at": 0, "name": "Late" } } }));
    std::thread::sleep(Duration::from_millis(300));
    c.say(&json!({ "jsonrpc": "2.0", "method": "notifications/cancelled", "params": { "requestId": "late" } }));
    std::thread::sleep(Duration::from_millis(900));
    let mut c = meanwhile(&mut app, move || {
        // (The next thing heard is the answer to this.)
        c.call("get_project", json!({})).expect("still there");
        c
    });
    assert_eq!(app.doc.project().to_project(), before.to_project());

    // Without a window it still says what there is, and what to do.
    app.prefs.assistant.outside = false;
    app.take_outside(false);
    assert!(c.ask("tools/list", json!({}))["result"]["tools"].as_array().unwrap().len() > 40);
    let e = c.call("get_project", json!({})).unwrap_err();
    assert!(e.contains("Splice is not open"), "{e}");
}

#[test]
fn a_project_is_edited_and_saved_without_a_window() {
    let dir = common::scratch("mcp-alone");
    let media = common::media(&dir);
    let config = dir.join("config");
    let project = dir.join("made.splice");
    // What the user has set stays as it is, though a look is saved.
    let mut prefs = splice_app::prefs::Prefs::load(&config);
    prefs.ripple = !prefs.ripple;
    let changed = prefs.clone();
    let (mut c, input, output) = Client::new();
    let folder = config.clone();
    let t = std::thread::spawn(move || {
        let startup = Startup { config_dir: Some(folder), ..Startup::default() };
        // (Exporting needs one.)
        let gpu = splice_render::Gpu::new(&splice_render::GpuOptions { software: true, ..Default::default() });
        alone::run(startup, Some(std::sync::Arc::new(gpu.expect("a GPU"))), false, input, output)
    });

    let names = c.ask("tools/list", json!({}))["result"]["tools"].clone();
    assert!(names.as_array().unwrap().iter().any(|t| t["name"] == "open_project"));
    // The user's settings, shortcuts and panels are for windows: nobody sees them changed here.
    for not in tools::WINDOW_ONLY {
        assert!(!names.as_array().unwrap().iter().any(|t| t["name"] == not), "{not}");
        assert!(c.ask("tools/call", json!({ "name": not, "arguments": {} }))["error"].is_object(), "{not}");
    }
    changed.save(&config).expect("preferences");
    let got = c.call("import_files", json!({ "paths": [media.prores.display().to_string()] })).expect("imported");
    let id = got["imported"][0]["id"].as_str().unwrap_or_else(|| panic!("{got}")).to_string();
    let v = c.call("add_clip", json!({ "media": id, "mode": "append" })).expect("placed");
    let clip = v["clips"][0]["id"].as_str().unwrap_or_else(|| panic!("{v}")).to_string();
    let e = c.call("look", json!({ "times": [0.1] })).unwrap_err();
    assert!(e.contains("--mcp-pictures"), "{e}");
    let e = c.call("open_project", json!({})).unwrap_err();
    assert!(e.contains("not saved"), "{e}");
    assert!(c.call("save_project", json!({})).is_err(), "it has no file yet");
    let path = project.display().to_string();
    assert_eq!(c.call("save_project", json!({ "path": path })), Ok(json!("Saved.")));
    assert!(project.is_file(), "saved when it says so");
    // An export is waited for, and one still running is finished when the client only goes away.
    // (ProRes: nothing but Splice is needed for it.)
    let (one, two) = (dir.join("one.mov"), dir.join("two.mov"));
    let export = |to: &Path| json!({ "preset": "prores_master", "path": to.display().to_string(), "range": "whole" });
    let said = c.call("export_video", export(&one)).expect("queued").to_string();
    assert!(said.contains("wait_for_exports"), "{said}");
    // (Each call waits 45 s at most: on a slow computer it is made again, as it says.)
    let until = Instant::now() + Duration::from_secs(300);
    let v = loop {
        let v = c.call("wait_for_exports", json!({})).expect("waited");
        if !["waiting", "running"].iter().any(|s| v["exports"][0]["state"] == *s) || Instant::now() > until {
            break v;
        }
    };
    assert_eq!((&v["exports"][0]["state"], one.is_file()), (&json!("done"), true), "{v}");
    c.call("export_video", export(&two)).expect("queued");
    // Another format than the preset's: a folder of pictures.
    let mut pictures = export(&dir.join("three.mov"));
    pictures["format"] = json!("tiff");
    let said = c.call("export_video", pictures).expect("queued").to_string();
    assert!(said.contains("newFolderInTheRenderQueue") && said.contains("three\""), "{said}");
    c.call("set_color", json!({ "clips": [clip], "changes": { "exposure": 0.2 } })).expect("graded");
    c.call("save_look", json!({ "clip": clip, "name": "Warm" })).expect("kept");

    c.call("open_project", json!({ "discard_changes": true })).expect("a new one");
    assert_eq!(c.call("get_project", json!({})).unwrap()["clips"], 0);
    assert!(c.call("open_project", json!({ "path": "made.splice" })).is_err(), "not a whole path");
    c.call("open_project", json!({ "path": path })).expect("opened");
    assert_ne!(c.call("get_project", json!({})).unwrap()["clips"], 0);
    drop(c);
    t.join().unwrap().expect("a clean end");
    assert!(two.is_file() && dir.join("three").join("three_000001.tif").is_file());

    let after = splice_app::prefs::Prefs::load(&config);
    assert_eq!(after, changed);
    for f in ["keymap.txt", "layout.ron", "chats"] {
        assert!(!config.join(f).exists(), "{f}");
    }
    let looks = splice_app::grade_looks::list(&config.join("looks"));
    assert_eq!(looks.iter().map(|l| l.name.as_str()).collect::<Vec<_>>(), ["Warm"]);
}

/// (Each at a second of its own.)
fn marker(name: &str) -> Value {
    json!({ "at": name.bytes().map(u32::from).sum::<u32>() % 100, "name": name })
}

fn markers(app: &SpliceApp) -> usize {
    app.doc.project().markers.iter().flatten().count()
}

/// Asks for one tool while the application runs.
fn one(app: &mut SpliceApp, a: &Access, name: &'static str, args: Value) -> Result<Value, String> {
    let a = a.clone();
    meanwhile(app, move || call(&a, name, args))
}

/// Sends a request without waiting for what is said to it.
fn send(a: &Access, body: &Value) -> TcpStream {
    let text = body.to_string();
    let head: String = head(a, &text).iter().map(|(k, v)| format!("{k}: {v}\r\n")).collect();
    let mut s = TcpStream::connect(("127.0.0.1", a.port)).unwrap();
    write!(s, "POST /mcp HTTP/1.1\r\n{head}\r\n{text}").unwrap();
    s
}

/// A frame of a minimised window, which is not drawn, and what the window is told in it.
fn unseen(app: &mut SpliceApp, closing: bool) -> Vec<egui::ViewportCommand> {
    pass(app, Some(true), closing)
}

/// The same where the system says that it is minimised, or does not know.
fn pass(app: &mut SpliceApp, minimised: Option<bool>, closing: bool) -> Vec<egui::ViewportCommand> {
    let mut input = egui::RawInput::default();
    let v = input.viewports.entry(egui::ViewportId::ROOT).or_default();
    v.minimized = minimised;
    v.events.extend(closing.then_some(egui::ViewportEvent::Close));
    let mut out = egui::Context::default().run_ui(input, |ui| app.unseen_frame(ui.ctx(), false));
    out.textures_delta.clear();
    out.viewport_output[&egui::ViewportId::ROOT].commands.clone()
}

/// The projects kept for recovery.
fn recovery(config: &Path) -> usize {
    let files = std::fs::read_dir(config.join("autosave")).into_iter().flatten().flatten();
    files.filter(|f| f.path().extension().is_some_and(|e| e == "splice")).count()
}

#[test]
fn what_is_done_in_a_minimised_window_is_kept() {
    let dir = common::scratch("mcp-minimised");
    let (mut app, a) = open_app(&dir);
    app.run(Command::SaveAs(dir.join("saved.splice"))).unwrap();
    common::settle(&mut app);
    assert!(!app.doc.dirty());
    one(&mut app, &a, "add_marker", marker("One")).expect("made");
    app.prefs.autosave_seconds = 1;
    let until = Instant::now() + SOON;
    while recovery(&app.config_dir) == 0 {
        assert!(Instant::now() < until, "nothing is kept");
        unseen(&mut app, false);
        std::thread::sleep(Duration::from_millis(20));
    }
    // Closed from the taskbar: the question is asked, where it can be seen; also where the system
    // does not say what is seen (Wayland).
    let told = pass(&mut app, None, true);
    assert!(told.contains(&egui::ViewportCommand::CancelClose), "{told:?}");
    app.dialog = None;
    let told = unseen(&mut app, true);
    assert!(told.contains(&egui::ViewportCommand::CancelClose), "{told:?}");
    assert!(told.contains(&egui::ViewportCommand::Minimized(false)), "{told:?}");
    assert!(app.dialog.is_some() && !app.allow_close);
    // While it is open, nothing is changed behind it; looking is no harm.
    let e = one(&mut app, &a, "add_marker", marker("Two")).unwrap_err();
    assert!(e.contains("a dialog is open"), "{e}");
    one(&mut app, &a, "get_project", json!({})).expect("a look");
    app.dialog = None;
    // Nor between the answer to that question and what it leads to.
    app.pending.push(Command::Save);
    let b = a.clone();
    let t = std::thread::spawn(move || call(&b, "add_marker", marker("Two")));
    std::thread::sleep(Duration::from_millis(300));
    unseen(&mut app, false);
    assert_eq!(markers(&app), 1);
    app.pending.clear();
    meanwhile(&mut app, move || t.join().unwrap()).expect("made");

    // Ended with nothing asked, by the system: the last change is kept too.
    app.prefs.autosave_seconds = 0;
    app.run(Command::Save).unwrap();
    common::settle(&mut app);
    assert_eq!((app.doc.dirty(), recovery(&app.config_dir)), (false, 0));
    one(&mut app, &a, "add_marker", marker("Three")).expect("made");
    app.on_exit();
    assert_eq!(recovery(&app.config_dir), 1);
}

#[test]
fn the_token_goes_to_the_window_and_to_nobody_else() {
    let dir = common::scratch("mcp-impostor");
    // The window came to grief, and another program has its port.
    let other = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let access = Access { port: other.local_addr().unwrap().port(), token: "0123456789abcdef".repeat(4), open: true };
    std::fs::write(dir.join("mcp.json"), serde_json::to_vec(&access).unwrap()).unwrap();
    let heard = std::thread::spawn(move || {
        let (mut s, _) = other.accept().unwrap();
        s.set_read_timeout(Some(SOON)).unwrap();
        let (mut all, mut part) = (Vec::new(), [0; 4096]);
        while !all.windows(4).any(|w| w == b"\r\n\r\n") {
            match s.read(&mut part) {
                Ok(n) if n > 0 => all.extend_from_slice(&part[..n]),
                _ => break,
            }
        }
        let said = format!("\"{}\"", "0".repeat(64));
        write!(s, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{said}", said.len()).unwrap();
        String::from_utf8_lossy(&all).into_owned()
    });
    let (mut c, input, output) = Client::new();
    let server = stdio::window(dir);
    std::thread::spawn(move || stdio::talk(&server, input, output));
    let e = c.call("add_marker", marker("Secret")).unwrap_err();
    assert!(e.contains("Another program answers"), "{e}");
    let heard = heard.join().unwrap();
    assert!(heard.starts_with("GET /mcp/proof ") && !heard.contains(&access.token) && !heard.contains("Secret"));
}

#[test]
fn windows_that_share_the_settings_do_not_shut_each_other_out() {
    let dir = common::scratch("mcp-two");
    let (mut first, a) = open_app(&dir);
    let mut second = common::app(&dir);
    second.prefs.assistant.outside = true;
    second.take_outside(false);
    assert!(second.agent.outside.trouble.as_ref().is_some_and(|t| t.contains("is taken")));
    // Elsewhere, and with a new token: whoever has the old port may have been sent the old one.
    second.open_outside(true).expect("another port");
    let b = Access::load(&second.config_dir).unwrap();
    assert!(b.open && b.port != a.port && b.token != a.token);
    let ping = json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" }).to_string();
    let status = |a: &Access| post(a, "POST /mcp", &head(a, &ping), &ping).0;
    assert_eq!(status(&b), 200);

    // A third that waits for a port.
    let mut third = common::app(&dir);
    third.prefs.assistant.outside = true;
    third.agent.outside.access = None;
    let taken = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    std::fs::write(
        third.config_dir.join("mcp.json"),
        serde_json::to_vec(&Access { port: taken.local_addr().unwrap().port(), ..b.clone() }).unwrap(),
    )
    .unwrap();
    third.take_outside(false);
    assert!(third.agent.outside.trouble.is_some());
    drop(taken);
    std::fs::write(third.config_dir.join("mcp.json"), serde_json::to_vec(&b).unwrap()).unwrap();

    // The first lets in who has the new token, and nobody with the old one.
    // (Looked at every few seconds.)
    std::thread::sleep(Duration::from_millis(3_100));
    first.take_outside(false);
    assert_eq!((status(&a), status(&Access { token: b.token.clone(), ..a.clone() })), (401, 200));

    // The first closes: the file goes on naming the second, until that closes as well. Then the
    // third is there, though it is minimised and does nothing else.
    first.on_exit();
    assert_eq!(Access::load(&first.config_dir), Some(b.clone()));
    second.on_exit();
    assert!(!Access::load(&second.config_dir).unwrap().open);
    let until = Instant::now() + SOON;
    while !third.agent.outside.is_open() {
        assert!(Instant::now() < until, "nobody has taken over");
        unseen(&mut third, false);
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(Access::load(&third.config_dir).unwrap().open);

    // Switched off in one window it is off in all, and what they save about other things does
    // not switch it on again.
    let mut fourth = common::app(&dir);
    fourth.prefs.assistant.outside = false;
    fourth.take_outside(false);
    third.save_prefs();
    assert!(!splice_app::prefs::Prefs::load(&third.config_dir).assistant.outside);
    std::thread::sleep(Duration::from_millis(3_100));
    unseen(&mut third, false);
    assert!(!third.agent.outside.is_open() && !third.prefs.assistant.outside);
}

#[test]
fn what_waits_is_not_done_once_the_door_is_shut_or_the_client_has_left() {
    let dir = common::scratch("mcp-shut");
    let (mut app, a) = open_app(&dir);
    let ask = |id: u32, name: &str| json!({ "jsonrpc": "2.0", "id": id, "method": "tools/call", "params": { "name": "add_marker", "arguments": marker(name) } });
    // Two at once from a client that leaves before the first is done: neither is.
    let s = send(&a, &json!([ask(1, "One"), ask(2, "Two")]));
    std::thread::sleep(Duration::from_millis(400));
    drop(s);
    std::thread::sleep(Duration::from_millis(700));
    one(&mut app, &a, "get_project", json!({})).expect("still there");
    assert_eq!(markers(&app), 0);

    let s = send(&a, &ask(3, "Three"));
    std::thread::sleep(Duration::from_millis(400));
    app.prefs.assistant.outside = false;
    app.take_outside(false);
    assert_eq!(markers(&app), 0, "switched off, and done all the same");
    drop(s);
}

#[test]
fn an_undo_takes_back_only_what_the_program_did() {
    let dir = common::scratch("mcp-undo");
    let (mut app, a) = open_app(&dir);
    let undo =
        |app: &mut SpliceApp, what: &str, steps: u64| one(app, &a, "undo", json!({ "what": what, "steps": steps }));
    let e = undo(&mut app, "undo", 1).unwrap_err();
    assert!(e.contains("not yours"), "the import was the user's: {e}");
    one(&mut app, &a, "add_marker", marker("One")).expect("made");
    one(&mut app, &a, "add_marker", marker("Two")).expect("made");
    assert!(undo(&mut app, "undo", 3).unwrap_err().contains("only the last 2 are yours"));
    undo(&mut app, "undo", 2).expect("its own");
    assert_eq!(markers(&app), 0);
    assert!(undo(&mut app, "undo", 1).is_err());
    undo(&mut app, "redo", 1).expect("its own");
    assert_eq!(markers(&app), 1);

    app.run(Command::AddTrack(splice_model::schema::TrackKind::Video)).unwrap();
    assert!(undo(&mut app, "undo", 1).is_err(), "the user's");
    one(&mut app, &a, "add_marker", marker("Three")).expect("made");
    assert!(undo(&mut app, "undo", 2).unwrap_err().contains("only the last 1 are yours"));
    undo(&mut app, "undo", 1).expect("its own");
    assert_eq!(markers(&app), 1);

    // The user opens another project: what it read before is not of this one.
    let rate = splice_model::FrameRate::new(24, 1).unwrap();
    app.run(Command::NewProject { name: "New".into(), width: 640, height: 360, rate }).unwrap();
    app.dialog = None;
    app.replace_document(splice_app::document::Document::from_valid(app.doc.project().clone()));
    let e = one(&mut app, &a, "save_project", json!({ "path": dir.join("wrong.splice").display().to_string() }));
    assert!(e.unwrap_err().contains("Another project or sequence is open") && !dir.join("wrong.splice").exists());
    app.replace_document(splice_app::document::Document::from_valid(app.doc.project().clone()));
    let e = one(&mut app, &a, "add_marker", marker("Lost")).unwrap_err();
    assert!(e.contains("Another project or sequence is open"), "{e}");
    let before = markers(&app);
    one(&mut app, &a, "add_marker", marker("Known")).expect("told once");
    assert_eq!(markers(&app), before + 1);

    // Where things are on this computer is not told in a refusal either.
    let hidden = dir.join("nothing-here.mov");
    splice_media::redact::remember(&hidden);
    let e = one(&mut app, &a, "import_files", json!({ "paths": [hidden.display().to_string()] })).unwrap_err();
    assert!(!e.contains(&dir.display().to_string()), "{e}");
}

#[test]
fn without_a_window_each_change_is_kept_at_once() {
    let dir = common::scratch("mcp-killed");
    let config = dir.join("config");
    let (mut c, input, output) = Client::new();
    let folder = config.clone();
    let t = std::thread::spawn(move || {
        let startup = Startup { config_dir: Some(folder), ..Startup::default() };
        alone::run(startup, None, false, input, output)
    });
    c.call("add_marker", marker("One")).expect("made");
    // (Long before the half minute after which the editor would.)
    let until = Instant::now() + Duration::from_secs(10);
    while recovery(&config) == 0 {
        assert!(Instant::now() < until, "nothing is kept");
        std::thread::sleep(Duration::from_millis(20));
    }
    // (There everything is its own to undo.)
    c.call("undo", json!({ "what": "undo" })).expect("undone");
    drop(c);
    t.join().unwrap().expect("a clean end");
}

/// What `save_project` says is how the save went, whatever else ends or fails meanwhile.
#[test]
fn without_a_window_a_save_is_told_from_media_that_cannot_be_read() {
    let dir = common::scratch("mcp-broken");
    let (config, folder) = (dir.join("config"), dir.join("in"));
    std::fs::create_dir(&folder).unwrap();
    let project = folder.join("p.splice");
    // (Many, so that they are still being read when the save is over.)
    let media: Vec<Value> = (0..600)
        .map(|n| {
            let file = folder.join(format!("{n}.mov"));
            std::fs::write(&file, b"nothing").unwrap();
            json!({ "id": format!("m{n}"), "name": "m", "src": file.display().to_string(), "type": "video", "duration": 4 })
        })
        .collect();
    let of = json!({ "name": "p", "width": 64, "height": 36, "fps": 25, "media": media, "clips": [] });
    std::fs::write(
        &project,
        splice_model::migrate::save_native(&splice_model::migrate::open_any(&of.to_string()).unwrap().project),
    )
    .unwrap();
    let (mut c, input, output) = Client::new();
    let open = Some(project.clone());
    let t = std::thread::spawn(move || {
        let startup = Startup { project: open, config_dir: Some(config), ..Startup::default() };
        alone::run(startup, None, false, input, output)
    });
    let marked = || std::fs::read_to_string(&project).unwrap_or_default().contains("Kept");
    c.call("add_marker", marker("Kept")).expect("made");
    assert_eq!(c.call("save_project", json!({})), Ok(json!("Saved.")));
    assert!(marked(), "saved when it says so");
    // And a save that fails is told, also of a project without changes.
    std::fs::remove_dir_all(&folder).unwrap();
    std::fs::write(&folder, b"in the way").unwrap();
    assert!(c.call("save_project", json!({})).is_err());
    drop(c);
    t.join().unwrap().expect("a clean end");
}

/// What a window has saved meanwhile is not replaced; the program is told, and can save beside it.
#[test]
fn without_a_window_a_newer_save_is_not_replaced() {
    let dir = common::scratch("mcp-behind");
    let (config, project) = (dir.join("config"), dir.join("p.splice"));
    let (mut c, input, output) = Client::new();
    let t = std::thread::spawn(move || {
        let startup = Startup { config_dir: Some(config), ..Startup::default() };
        alone::run(startup, None, false, input, output)
    });
    c.call("add_marker", marker("One")).expect("made");
    c.call("save_project", json!({ "path": project.display().to_string() })).expect("saved");
    let mut window = splice_app::document::Document::open(&project).expect("it opens");
    window.editor.apply(splice_model::edit::ops::add_marker).expect("a second marker");
    window.save(None).expect("its own file");
    let theirs = std::fs::read(&project).unwrap();
    // (Also with nothing of its own to save.)
    let why = c.call("save_project", json!({})).expect_err("it holds another version");
    assert!(why.contains("changed by another window"), "{why}");
    c.call("add_marker", marker("Two")).expect("made");
    for _ in 0..2 {
        let why = c.call("save_project", json!({})).expect_err("it would be lost");
        assert!(why.contains("changed by another window"), "{why}");
        assert_eq!(std::fs::read(&project).unwrap(), theirs);
    }
    let copy = dir.join("copy.splice");
    c.call("save_project", json!({ "path": copy.display().to_string() })).expect("saved beside it");
    c.call("save_project", json!({})).expect("its own from then on");
    assert_eq!(std::fs::read(&project).unwrap(), theirs);
    drop(c);
    t.join().unwrap().expect("a clean end");
}

/// What a call waits for is answered when it is done, also of a project that is not saved, for which nothing
/// else happens before the next autosave.
#[test]
fn without_a_window_a_measuring_is_answered_when_it_is_done() {
    let dir = common::scratch("mcp-measures");
    let film = dir.join("grey.mkv");
    let grey = ["-f", "lavfi", "-i", "color=gray:s=320x180:r=24:d=1", "-c:v", "ffv1", film.to_str().unwrap()];
    splice_testmedia::ffmpeg(&grey);
    let config = dir.join("config");
    let (mut c, input, output) = Client::new();
    let t = std::thread::spawn(move || {
        let startup = Startup { config_dir: Some(config), ..Startup::default() };
        alone::run(startup, None, false, input, output)
    });
    let got = c.call("import_files", json!({ "paths": [film.display().to_string()] })).expect("imported");
    let v = c.call("add_clip", json!({ "media": got["imported"][0]["id"], "mode": "append" })).expect("placed");
    let clip = v["clips"][0]["id"].as_str().unwrap_or_else(|| panic!("{v}")).to_string();
    // (There is nothing in it to follow, which is found at once.)
    let mut took = || {
        let began = Instant::now();
        let said = c.call("track_camera", json!({ "clip": clip }));
        println!("{:.1?}: {said:?}", began.elapsed());
        assert!(said.is_err(), "{said:?}");
        began.elapsed()
    };
    // (A frame comes every 5 s in any case; one call may be slow on a busy computer.)
    let soonest = (0..3).map(|_| took()).min().unwrap();
    assert!(soonest < Duration::from_secs(4), "answered after {soonest:?}");
    drop(c);
    t.join().unwrap().expect("a clean end");
}

/// The client goes away with standard error too, as programs do that are quit: that is no crash.
#[test]
fn a_client_that_leaves_unsaved_work_leaves_no_crash_report() {
    let dir = common::scratch("mcp-left");
    let (config, logs) = (dir.join("config"), dir.join("logs"));
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_splice-app"))
        .args(["--mcp", "--config"])
        .arg(&config)
        .env("SPLICE_LOG_DIR", &logs)
        .env("SPLICE_GPU", "software")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("started");
    drop(child.stderr.take());
    let (mut to, mut from) = (child.stdin.take().unwrap(), BufReader::new(child.stdout.take().unwrap()));
    let args = json!({ "name": "add_marker", "arguments": marker("One") });
    writeln!(to, "{}", json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": args })).unwrap();
    let mut line = String::new();
    std::io::BufRead::read_line(&mut from, &mut line).unwrap();
    assert!(line.contains("\"id\":1"), "{line}");
    drop((to, from));
    let status = child.wait().expect("ended");
    assert!(status.success(), "{status}");
    assert_eq!(splice_app::crashlog::pending_report(&logs), None);
    assert_eq!(recovery(&config), 1, "the marker is kept");
}

#[test]
fn a_program_never_fetches_a_speech_model_and_is_told_who_can() {
    let dir = common::scratch("mcp-model");
    let (mut app, a) = open_app(&dir);
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    app.speech.fetches_from = Some(format!("http://{}/model", l.local_addr().unwrap()));
    l.set_nonblocking(true).unwrap();
    let id = app.doc.project().media.iter().find(|m| m.audio_channels.unwrap_or(0) > 0).unwrap().id.clone();
    for at_once in [false, true] {
        app.prefs.assistant.at_once = at_once;
        let e = one(&mut app, &a, "transcribe", json!({ "media": [id.as_str()] })).unwrap_err();
        assert!(e.contains("only the user can fetch one") && e.contains("Text panel"), "{e}");
        let e = one(&mut app, &a, "get_speech_model", json!({ "model": "best" })).unwrap_err();
        assert!(e.contains("Ask them to press Fetch there"), "{e}");
    }
    assert!(!app.speech.busy() && app.speech.open_window().is_none());
    assert_eq!(l.accept().unwrap_err().kind(), std::io::ErrorKind::WouldBlock, "nothing was asked for");
    // What the tools say of themselves.
    let all = meanwhile(&mut app, move || earlier(&a, "tools/list", json!({})));
    let of = |n: &str| all["result"]["tools"].as_array().unwrap().iter().find(|t| t["name"] == n).unwrap().clone();
    for (name, over) in [("get_speech_model", false), ("transcribe", true), ("correct_word", true), ("cut_words", true)]
    {
        let hints = &of(name)["annotations"];
        assert_eq!((&hints["destructiveHint"], &hints["openWorldHint"]), (&json!(over), &json!(false)), "{name}");
    }
    assert!(of("get_speech_model")["description"].as_str().unwrap().contains("another program cannot"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// The other models as well: a program neither fetches nor removes one.
#[test]
fn a_program_neither_fetches_nor_removes_a_model() {
    let dir = common::scratch("mcp-models");
    let (mut app, a) = open_app(&dir);
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    app.models.fetches_from = Some(format!("http://{}/model", l.local_addr().unwrap()));
    l.set_nonblocking(true).unwrap();
    let depth = splice_models::packs::named("depth").unwrap();
    let all = app.models.folder().to_path_buf();
    std::fs::create_dir_all(depth.folder(&all)).unwrap();
    let file = std::fs::File::create(depth.files[0].path(&depth.folder(&all))).unwrap();
    file.set_len(depth.size()).unwrap();
    for at_once in [false, true] {
        app.prefs.assistant.at_once = at_once;
        let e = one(&mut app, &a, "get_model", json!({ "model": "voice" })).unwrap_err();
        assert!(e.contains("only the user can fetch it"), "{e}");
        let e = one(&mut app, &a, "get_model", json!({ "model": "depth", "remove": true })).unwrap_err();
        assert!(e.contains("Only the user can remove") && depth.is_in(&all), "{e}");
        assert!(one(&mut app, &a, "get_model", json!({ "model": "depth" })).is_ok());
    }
    assert!(!app.models.busy());
    assert_eq!(l.accept().unwrap_err().kind(), std::io::ErrorKind::WouldBlock, "nothing was asked for");
    let _ = std::fs::remove_dir_all(&dir);
}

/// What the user does while another program's file is being read is theirs to keep.
#[test]
fn an_edit_made_while_a_project_is_read_is_not_given_up() {
    let dir = common::scratch("mcp-open-meanwhile");
    let (mut app, a) = open_app(&dir);
    app.run(Command::SaveAs(dir.join("mine.splice"))).unwrap();
    common::settle(&mut app);
    one(&mut app, &a, "get_project", json!({})).expect("read");
    let prproj = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/13_track_mute.prproj");
    let open = json!({ "path": prproj.display().to_string(), "sequence": "Seq A" });
    let client = {
        let (a, open) = (a.clone(), open.clone());
        std::thread::spawn(move || call(&a, "open_project", open))
    };
    let until = Instant::now() + SOON;
    while app.interchange.is_none() {
        assert!(Instant::now() < until && !client.is_finished(), "it was not read");
        app.unseen_frame(&egui::Context::default(), false);
    }
    app.run(Command::AddTrack(splice_model::schema::TrackKind::Video)).unwrap();
    let mine = app.doc.project().clone();
    let e = meanwhile(&mut app, move || client.join().unwrap()).unwrap_err();
    assert!(e.contains("not saved") && e.contains("save_project"), "{e}");
    assert_eq!(app.doc.project(), &mine);
    // Saved, it may go.
    app.run(Command::Save).unwrap();
    common::settle(&mut app);
    one(&mut app, &a, "open_project", open).expect("opened");
    assert!(app.doc.foreign.is_some());
    one(&mut app, &a, "add_marker", marker("Here")).expect("it opened this one itself");
}

#[test]
fn a_sequence_it_opened_itself_is_no_news() {
    let dir = common::scratch("mcp-nest");
    let (mut app, a) = open_app(&dir);
    let clip = one(&mut app, &a, "add_title", json!({ "text": "In it", "at": 0.0 })).expect("made");
    let id = clip["clips"][0]["id"].clone();
    one(&mut app, &a, "nest_clips", json!({ "clips": [id], "name": "Scene" })).expect("nested");
    let nest = app.doc.project().media.iter().find(|m| m.nested_project.is_some()).expect("a nest").id.to_string();
    one(&mut app, &a, "open_sequence", json!({ "nested": nest })).expect("inside");
    one(&mut app, &a, "add_marker", marker("Inside")).expect("no need to look twice");
    one(&mut app, &a, "open_sequence", json!({})).expect("outside");
    one(&mut app, &a, "add_marker", marker("Outside")).expect("nor here");
}

/// Nor is a project it opened: what it reads there is of that one.
#[test]
fn a_project_it_opened_itself_is_no_news() {
    let dir = common::scratch("mcp-opened");
    let (mut app, a) = open_app(&dir);
    app.run(Command::SaveAs(dir.join("mine.splice"))).unwrap();
    common::settle(&mut app);
    one(&mut app, &a, "add_marker", marker("One")).expect("made");
    let e = one(&mut app, &a, "open_project", json!({ "name": "Other" })).unwrap_err();
    assert!(e.contains("not saved") && markers(&app) == 1, "{e}");
    one(&mut app, &a, "save_project", json!({})).expect("saved");
    common::settle(&mut app);
    one(&mut app, &a, "open_project", json!({ "name": "Other" })).expect("opened");
    assert_eq!((app.doc.project().name.as_str(), markers(&app)), ("Other", 0));
    one(&mut app, &a, "add_marker", marker("There")).expect("no need to look twice");
    let e = one(&mut app, &a, "undo", json!({ "what": "undo", "steps": 2 })).unwrap_err();
    assert!(e.contains("only the last 1 are yours"), "{e}");
}

/// What it did in a nest it can take back after it has come out, and what the user did there it
/// cannot.
#[test]
fn an_undo_reaches_into_a_nest_it_worked_in() {
    let dir = common::scratch("mcp-nest-undo");
    let (mut app, a) = open_app(&dir);
    let clip = one(&mut app, &a, "add_title", json!({ "text": "In it", "at": 0.0 })).expect("made");
    one(&mut app, &a, "nest_clips", json!({ "clips": [clip["clips"][0]["id"]], "name": "Scene" })).expect("nested");
    let nest = app.doc.project().media.iter().find(|m| m.nested_project.is_some()).expect("a nest").id.clone();
    let inside = |app: &SpliceApp| {
        let all = &app.doc.project().media;
        let m = all.iter().find(|m| m.id == nest).unwrap_or_else(|| panic!("the nest is not in {all:?}"));
        m.nested_project.as_ref().unwrap().markers.iter().flatten().count()
    };
    let enter = json!({ "nested": nest.to_string() });
    one(&mut app, &a, "open_sequence", enter.clone()).expect("inside");
    one(&mut app, &a, "add_marker", marker("Inside")).expect("made");
    one(&mut app, &a, "open_sequence", json!({})).expect("outside");
    assert_eq!(inside(&app), 1);
    one(&mut app, &a, "undo", json!({ "what": "undo" })).expect("its own work");
    assert_eq!(inside(&app), 0);
    one(&mut app, &a, "undo", json!({ "what": "redo" })).expect("and back");
    assert_eq!(inside(&app), 1);

    // The user goes in, sets a marker and comes out.
    app.run(Command::EnterNest(nest.clone())).unwrap();
    app.run(Command::Action(Action::AddMarker)).unwrap();
    app.run(Command::ExitNest(0)).unwrap();
    assert_eq!(inside(&app), 2);
    let _ = one(&mut app, &a, "get_project", json!({}));
    let e = one(&mut app, &a, "undo", json!({ "what": "undo" })).unwrap_err();
    assert!(e.contains("not yours") && inside(&app) == 2, "{e}");
    // Nor when it goes in and out itself without a change.
    one(&mut app, &a, "open_sequence", enter).expect("inside");
    let e = one(&mut app, &a, "undo", json!({ "what": "undo" })).unwrap_err();
    assert!(e.contains("not yours"), "{e}");
    one(&mut app, &a, "open_sequence", json!({})).expect("outside");
    assert!(one(&mut app, &a, "undo", json!({ "what": "undo" })).is_err());
    assert_eq!(inside(&app), 2);
    // Nor what both did there before it came out: that is one step out here.
    app.run(Command::EnterNest(nest.clone())).unwrap();
    app.run(Command::Seek(splice_model::Time::from_secs(1))).unwrap();
    app.run(Command::Action(Action::AddMarker)).unwrap();
    let _ = one(&mut app, &a, "get_project", json!({}));
    one(&mut app, &a, "add_marker", marker("Too")).expect("made");
    one(&mut app, &a, "open_sequence", json!({})).expect("outside");
    let both = inside(&app);
    assert_eq!(both, 4);
    let e = one(&mut app, &a, "undo", json!({ "what": "undo" })).unwrap_err();
    assert!(e.contains("not yours") && inside(&app) == both, "{e}");
}

/// A nest it had done more in than the history holds: what is left of it there does not say any
/// more whether the user did something first, so that is not taken back with it.
#[test]
fn the_users_step_in_a_nest_is_not_forgotten_behind_fifty_others() {
    let dir = common::scratch("mcp-fifty");
    let (mut app, a) = open_app(&dir);
    let clip = one(&mut app, &a, "add_title", json!({ "text": "In it", "at": 0.0 })).expect("made");
    one(&mut app, &a, "nest_clips", json!({ "clips": [clip["clips"][0]["id"]], "name": "Scene" })).expect("nested");
    let nest = app.doc.project().media.iter().find(|m| m.nested_project.is_some()).expect("a nest").id.clone();
    app.run(Command::EnterNest(nest.clone())).unwrap();
    app.run(Command::Action(Action::AddMarker)).unwrap();
    let _ = one(&mut app, &a, "get_project", json!({}));
    for i in 0..55 {
        let at = f64::from(i + 1) / 10.0;
        one(&mut app, &a, "add_marker", json!({ "at": at, "name": format!("p{i}") })).expect("made");
    }
    assert_eq!(app.doc.editor.undo_depth(), 50);
    one(&mut app, &a, "open_sequence", json!({})).expect("outside");
    let e = one(&mut app, &a, "undo", json!({ "what": "undo" })).unwrap_err();
    assert!(e.contains("not yours"), "{e}");
    let inside = app.doc.project().media_by_id(&nest).unwrap().nested_project.as_ref().unwrap();
    assert_eq!(inside.markers.iter().flatten().count(), 56);
}

/// How safe the user's work is and where their panels are is not another program's to change;
/// what else it sets is said in the status bar.
#[test]
fn preferences_are_changed_in_the_open_and_never_to_less_safe_ones() {
    let dir = common::scratch("mcp-prefs");
    let (mut app, a) = open_app(&dir);
    let every = app.prefs.autosave_seconds;
    let keys = app.keymap_text.clone();
    app.status = None;
    for s in [0, every + 1] {
        let args = json!({ "autosave_seconds": s, "shortcut_for": "undo", "keys": "F9" });
        let e = one(&mut app, &a, "set_preferences", args).unwrap_err();
        assert!(e.contains("only the user") && e.contains("Nothing was done"), "{e}");
    }
    let classic = app.prefs.classic;
    for w in ["classic", "assistant"] {
        assert!(one(&mut app, &a, "show", json!({ "workspace": w })).is_err());
    }
    assert_eq!((app.prefs.autosave_seconds, app.prefs.classic, &app.keymap_text), (every, classic, &keys));
    assert!(app.status.is_none(), "nothing happened");
    let says = |app: &mut SpliceApp| app.status.take().map(|s| s.text).unwrap_or_default();
    one(&mut app, &a, "set_preferences", json!({ "autosave_seconds": every - 1 })).expect("safer");
    let s = says(&mut app);
    assert!(s.contains("Another program") && s.contains(&format!("autosave every {} s", every - 1)), "{s}");
    // What the user's next key does is theirs as well; what is so already is not changed.
    let (ripple, snap, linked) = (app.prefs.ripple, app.prefs.snapping, app.prefs.linked_selection);
    for (name, args) in [
        ("set_preferences", json!({ "shortcut_for": "undo", "keys": "F9" })),
        ("show", json!({ "ripple": !ripple })),
        ("show", json!({ "snapping": !snap })),
        ("show", json!({ "linked_selection": !linked })),
        ("show", json!({ "tool": "razor" })),
    ] {
        let e = one(&mut app, &a, name, args).unwrap_err();
        assert!(e.contains("only the user") && e.contains("Nothing was done"), "{e}");
    }
    assert_eq!((app.prefs.ripple, app.prefs.snapping, app.prefs.linked_selection), (ripple, snap, linked));
    assert_eq!((app.tool, &app.keymap_text), (splice_app::app::Tool::Select, &keys));
    one(&mut app, &a, "show", json!({ "snapping": snap, "safe_areas": true })).expect("shown");
    assert!(app.safe_areas && says(&mut app).is_empty());
    let sound = !app.prefs.audio;
    one(&mut app, &a, "set_preferences", json!({ "play_sound": sound })).expect("nothing in the film");
    assert!(says(&mut app).contains("play sound"));
    one(&mut app, &a, "set_preferences", json!({})).expect("only told");
    assert_eq!(says(&mut app), "");
    // Without a window nothing of it is written, whoever asks.
    let kept = || std::fs::read_to_string(dir.join("config/keymap.txt")).unwrap_or_default();
    let before = kept();
    app.agent.outside.alone = Some(false);
    common::stand::call(&mut app, "set_preferences", json!({ "shortcut_for": "undo", "keys": "F8" }));
    assert_eq!(kept(), before);
    // (With one it is.)
    app.agent.outside.alone = None;
    common::stand::call(&mut app, "set_preferences", json!({ "shortcut_for": "undo", "keys": "F8" }));
    assert!(kept().contains("F8"));
}

/// A program that leaves while a project is read for it does not have it opened afterwards, and
/// nothing is written for it that was not yet.
#[test]
fn what_a_client_that_left_had_begun_is_stopped() {
    let dir = common::scratch("mcp-left");
    let (mut app, a) = open_app(&dir);
    app.run(Command::SaveAs(dir.join("mine.splice"))).unwrap();
    common::settle(&mut app);
    let prproj = dir.join("m.prproj");
    let from = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/13_track_mute.prproj");
    std::fs::copy(from, &prproj).unwrap();
    let ask = |name: &str, args: Value| json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": name, "arguments": args } });
    let _ = one(&mut app, &a, "get_project", json!({}));
    for (name, args) in [
        ("open_project", json!({ "path": prproj, "sequence": "Seq A" })),
        ("export_timeline", json!({ "formats": ["fcpxml"], "folder": dir, "name": "cut" })),
    ] {
        let s = send(&a, &ask(name, args));
        let until = Instant::now() + SOON;
        while app.interchange.is_none() {
            assert!(Instant::now() < until, "{name} did not begin");
            app.take_outside(false);
        }
        drop(s);
        // (Until it is known that nobody waits any more.)
        std::thread::sleep(Duration::from_millis(400));
        // What was already being written is finished, and nothing else.
        let written = dir.join("cut.fcpxml").exists();
        app.take_outside(false);
        let begun = app.interchange.is_some();
        assert!(!begun || name == "export_timeline", "{name} goes on");
        app.wait_background(SOON);
        let written = written || begun;
        std::thread::sleep(Duration::from_millis(400));
        one(&mut app, &a, "get_project", json!({})).expect("still there");
        assert_eq!(app.doc.path.as_deref(), Some(dir.join("mine.splice").as_path()), "{name}");
        assert!(app.doc.foreign.is_none() && app.dialog.is_none());
        assert_eq!(dir.join("cut.fcpxml").exists(), written);
    }
}

/// To ask for an action's keys is not to take them away.
#[test]
fn a_shortcut_that_is_only_asked_for_stays() {
    let dir = common::scratch("mcp-keys");
    let (mut app, a) = open_app(&dir);
    let had = app.keymap.keys_of(Action::ZoomIn);
    assert!(!had.is_empty());
    let v = one(&mut app, &a, "set_preferences", json!({ "shortcut_for": "zoom in" })).expect("told");
    assert_eq!((&v["shortcut"]["keys"], app.keymap.keys_of(Action::ZoomIn)), (&json!(had), had.clone()));
    let v = common::stand::call(&mut app, "set_preferences", json!({ "shortcut_for": "zoom in", "keys": "" }));
    assert_eq!((&v["shortcut"]["keys"], app.keymap.keys_of(Action::ZoomIn)), (&json!(""), String::new()));
}

/// What was left in the queue from last time is the user's: another program neither makes it nor
/// takes it off, and an export of its own is its to cancel and take off.
#[test]
fn what_was_left_from_last_time_is_not_another_programs() {
    let dir = common::scratch("mcp-kept");
    let Some((mut app, _)) = common::gui::gpu_app(&dir) else { return };
    let media = common::media(&dir);
    app.run(Command::Import(vec![media.prores.clone()])).unwrap();
    common::wait_probes(&mut app);
    let id = common::media_id(&app, &media.prores);
    let film = json!({ "media": id.as_str(), "mode": "append" });
    let add = tools::named("add_clip").unwrap();
    tools::run(&mut app, add, &film).unwrap();
    app.run(Command::SaveAs(dir.join("last week.splice"))).unwrap();
    common::settle(&mut app);
    for name in ["one", "two"] {
        app.queue_export(splice_app::export::ExportSettings::new(name, &dir)).unwrap();
    }
    app.on_exit();
    drop(app);
    let kept = |dir: &Path| {
        let all = std::fs::read_dir(dir.join("config").join("queue")).unwrap().flatten();
        all.filter(|f| f.path().extension().is_some_and(|e| e == "job")).count()
    };
    assert_eq!(kept(&dir), 2);
    let Some((mut app, _)) = common::gui::gpu_app_started(&dir, false) else { return };
    let a = let_in(&mut app);
    let until = Instant::now() + SOON;
    while app.queue.from_before() < 2 {
        assert!(Instant::now() < until, "what was left is not there");
        app.take_export();
        std::thread::sleep(Duration::from_millis(5));
    }
    let first = app.queue.jobs[0].id;
    for args in [json!({ "action": "remove", "export": first }), json!({ "action": "start" })] {
        let e = one(&mut app, &a, "render_queue", args.clone()).unwrap_err();
        assert!(e.contains("only the user starts or takes off"), "{args}: {e}");
    }
    assert!(app.queue.from_before() == 2 && kept(&dir) == 2, "{:?}", app.queue.jobs.len());
    // (Without a number it is about the others, of which there are none.)
    let e = one(&mut app, &a, "render_queue", json!({ "action": "remove" })).unwrap_err();
    assert!(!e.contains("only the user"), "{e}");
    // Beside them, one of its own.
    app.run(Command::Open(dir.join("last week.splice"))).unwrap();
    common::settle(&mut app);
    one(&mut app, &a, "get_project", json!({})).unwrap();
    one(&mut app, &a, "export_video", json!({ "preset": "prores_master", "path": dir.join("mine.mov") })).unwrap();
    let mine = app.queue.jobs.last().unwrap().id;
    for action in ["cancel", "remove"] {
        let until = Instant::now() + SOON;
        while action == "remove" && app.queue.jobs.iter().any(|j| matches!(j.state, splice_app::queue::State::Running))
        {
            assert!(Instant::now() < until, "it does not stop");
            unseen(&mut app, false);
        }
        one(&mut app, &a, "render_queue", json!({ "action": action, "export": mine })).unwrap();
    }
    assert!(app.queue.jobs.len() == 2 && app.queue.from_before() == 2, "{}", app.queue.jobs.len());
    let _ = std::fs::remove_dir_all(&dir);
}
