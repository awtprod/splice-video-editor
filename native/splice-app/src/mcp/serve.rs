//! The door for other programs on this computer: one address that takes requests of HTTP/1.1 with
//! the user's token, each answered on a connection of its own. No page in a browser gets in: a
//! request that says it comes from a website, or that was sent to another name than this
//! computer's, is turned away before anything else is read.

use std::io::{Read as _, Write as _};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::time::{Duration, Instant};

use serde_json::Value;

use super::protocol::{self, Pending, Reaction, Server};

pub const PATH: &str = "/mcp";
/// Where a window shows that it is the one that has the token, before anyone sends it.
const PROOF: &str = "/mcp/proof";

/// The most connections at once, and the most of a request.
const MOST: usize = 32;
const HEAD: usize = 16 << 10;
const BODY: usize = 8 << 20;
/// How long a client may take over all its words.
const PATIENCE: Duration = Duration::from_secs(10);
/// How often it is looked at whether a client that waits is still there.
const LOOK: Duration = Duration::from_millis(250);

/// Listens until it is dropped.
pub struct Listening {
    pub port: u16,
    shut: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for Listening {
    fn drop(&mut self) {
        self.shut.store(true, Ordering::Release);
        // (Wakes the thread that waits for the next connection, which then lets the port go.)
        let here = SocketAddr::from((Ipv4Addr::LOCALHOST, self.port));
        if TcpStream::connect_timeout(&here, Duration::from_millis(500)).is_ok()
            && let Some(t) = self.thread.take()
        {
            let _ = t.join();
        }
    }
}

/// Listens on `port` of this computer (0 for any).
pub fn listen(port: u16, token: &str, server: Arc<Server>) -> std::io::Result<Listening> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))?;
    let port = listener.local_addr()?.port();
    let shut = server.shut.clone();
    let (stop, open, token) = (shut.clone(), Arc::new(AtomicUsize::new(0)), Arc::<str>::from(token));
    let thread = std::thread::Builder::new().name("splice-mcp".into()).spawn(move || {
        for s in listener.incoming() {
            if stop.load(Ordering::Acquire) {
                return;
            }
            let Ok(s) = s else {
                std::thread::sleep(Duration::from_millis(50));
                continue;
            };
            if open.fetch_add(1, Ordering::AcqRel) >= MOST {
                open.fetch_sub(1, Ordering::AcqRel);
                continue;
            }
            let (server, token, count, shut) = (server.clone(), token.clone(), open.clone(), stop.clone());
            let work = move || {
                attend(s, port, &token, &server, &shut);
                count.fetch_sub(1, Ordering::AcqRel);
            };
            if std::thread::Builder::new().name("splice-mcp-client".into()).spawn(work).is_err() {
                open.fetch_sub(1, Ordering::AcqRel);
            }
        }
    })?;
    Ok(Listening { port, shut, thread: Some(thread) })
}

/// What goes back: a status, and what is said with it.
struct Reply(u16, Option<Value>);

struct Request {
    method: String,
    path: String,
    /// Their names in small letters.
    headers: Vec<(String, String)>,
}

impl Request {
    /// A header that is there once; one that is there twice could be read in two ways.
    fn header(&self, name: &str) -> Result<Option<&str>, Reply> {
        let mut all = self.headers.iter().filter(|h| h.0 == name).map(|h| h.1.as_str());
        let first = all.next();
        if all.next().is_some() { Err(Reply(400, None)) } else { Ok(first) }
    }
}

fn attend(mut s: TcpStream, port: u16, token: &str, server: &Server, shut: &AtomicBool) {
    let _ = s.set_write_timeout(Some(PATIENCE));
    let _ = s.set_nodelay(true);
    let Reply(status, body) = match asked(&mut s, port, token) {
        Err(reply) => reply,
        // (Switched off, or given a new token, while it was still speaking.)
        Ok(_) if shut.load(Ordering::Acquire) => Reply(401, None),
        Ok((request, message)) => match answered(&request, &message, server, &s, shut) {
            Some(reply) => reply,
            // (It went away.)
            None => return,
        },
    };
    let name = match status {
        200 => "OK",
        202 => "Accepted",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        411 => "Length Required",
        413 => "Content Too Large",
        _ => "Unsupported Media Type",
    };
    let more = match status {
        401 => "WWW-Authenticate: Bearer\r\n",
        405 => "Allow: POST\r\n",
        _ => "",
    };
    let body = body.map_or_else(String::new, |b| b.to_string());
    let kind = if body.is_empty() { "" } else { "Content-Type: application/json\r\n" };
    let head = format!(
        "HTTP/1.1 {status} {name}\r\n{kind}{more}Content-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = s.write_all(head.as_bytes()).and_then(|()| s.write_all(body.as_bytes())).and_then(|()| s.flush());
    // (What the client still says is read, or the system may throw the answer away with it.)
    let _ = s.shutdown(Shutdown::Write);
    let _ = s.set_read_timeout(Some(Duration::from_millis(200)));
    let (until, mut rest) = (Instant::now() + Duration::from_secs(1), [0u8; 16 << 10]);
    while Instant::now() < until && matches!(s.read(&mut rest), Ok(n) if n > 0) {}
}

/// Reads a request, as far as it may be.
fn asked(s: &mut TcpStream, port: u16, token: &str) -> Result<(Request, Value), Reply> {
    let bad = || Reply(400, None);
    // (Until then: one that sends a letter now and then must not keep others out.)
    let until = Instant::now() + PATIENCE;
    let hear = |s: &mut TcpStream, all: &mut Vec<u8>| -> Result<(), Reply> {
        let left = until.saturating_duration_since(Instant::now());
        let mut buffer = [0u8; 16 << 10];
        if left.is_zero() || s.set_read_timeout(Some(left)).is_err() {
            return Err(Reply(400, None));
        }
        match s.read(&mut buffer) {
            Ok(n) if n > 0 => all.extend_from_slice(&buffer[..n]),
            _ => return Err(Reply(400, None)),
        }
        Ok(())
    };
    let mut all = Vec::new();
    let end = loop {
        if let Some(at) = all.windows(4).position(|w| w == b"\r\n\r\n") {
            break at;
        }
        if all.len() > HEAD {
            return Err(Reply(413, None));
        }
        hear(s, &mut all)?;
    };
    let head = std::str::from_utf8(&all[..end]).map_err(|_| bad())?;
    let mut lines = head.split("\r\n");
    let mut first = lines.next().unwrap_or_default().split(' ');
    let (method, path) = (first.next().unwrap_or_default().into(), first.next().unwrap_or_default().into());
    let headers = lines.map(|l| {
        let (name, value) = l.split_once(':').ok_or_else(bad)?;
        Ok((name.to_ascii_lowercase(), value.trim().to_string()))
    });
    let r = Request { method, path, headers: headers.collect::<Result<_, Reply>>()? };

    let host = r.header("host")?.unwrap_or_default().to_ascii_lowercase();
    if ![format!("127.0.0.1:{port}"), format!("localhost:{port}")].contains(&host) || r.header("origin")?.is_some() {
        return Err(Reply(403, None));
    }
    if r.path == PROOF {
        let nonce = r.header("splice-nonce")?.filter(|n| (32..=128).contains(&n.len())).ok_or_else(bad)?;
        return Err(Reply(200, Some(super::hex(proof(token, port, nonce).as_ref()).into())));
    }
    if r.path.split('?').next() != Some(PATH) {
        return Err(Reply(404, None));
    }
    if r.method != "POST" {
        return Err(Reply(405, None));
    }
    let given = r.header("authorization")?.and_then(|a| a.split_once(' '));
    let given = given.filter(|g| g.0.eq_ignore_ascii_case("bearer")).map_or("", |g| g.1.trim());
    if !same(given, token) {
        return Err(Reply(401, None));
    }
    let kind = r.header("content-type")?.unwrap_or_default();
    if !kind.split(';').next().unwrap_or_default().trim().eq_ignore_ascii_case("application/json") {
        return Err(Reply(415, None));
    }
    let Some(long) = r.header("content-length")? else { return Err(Reply(411, None)) };
    let long: usize = long.parse().map_err(|_| bad())?;
    if long > BODY {
        return Err(Reply(413, None));
    }
    if r.header("expect")?.is_some_and(|e| e.eq_ignore_ascii_case("100-continue")) {
        s.write_all(b"HTTP/1.1 100 Continue\r\n\r\n").map_err(|_| bad())?;
    }
    let mut body = all.split_off(end + 4);
    while body.len() < long {
        hear(s, &mut body)?;
    }
    body.truncate(long);
    let message = serde_json::from_slice(&body)
        .map_err(|_| Reply(400, Some(protocol::refuse(&Value::Null, -32700, "This is not valid JSON."))))?;
    Ok((r, message))
}

/// What only one who has the token can say to `nonce`, and only at this port.
fn proof(token: &str, port: u16, nonce: &str) -> ring::hmac::Tag {
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, token.as_bytes());
    ring::hmac::sign(&key, format!("splice-mcp-window {port} {nonce}").as_bytes())
}

/// Whether who listens there is the window whose token this is. (After a crash another program
/// may have its port, and would be handed the token.)
pub fn is_window(access: &super::Access) -> std::io::Result<bool> {
    let nonce = super::new_token().map_err(std::io::Error::other)?;
    let mut s = connect(access.port)?;
    s.set_read_timeout(Some(PATIENCE))?;
    write!(s, "GET {PROOF} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nSplice-Nonce: {nonce}\r\n\r\n", access.port)?;
    let mut all = String::new();
    s.take(HEAD as u64).read_to_string(&mut all)?;
    let said = all.split_once("\r\n\r\n").map_or("", |a| a.1.trim_matches('"'));
    Ok(same(said, &super::hex(proof(&access.token, access.port, &nonce).as_ref())))
}

fn connect(port: u16) -> std::io::Result<TcpStream> {
    let s = TcpStream::connect_timeout(&SocketAddr::from((Ipv4Addr::LOCALHOST, port)), Duration::from_secs(5))?;
    let _ = s.set_nodelay(true);
    Ok(s)
}

/// Compares all of it, so that how long it takes tells nothing.
fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0, |d, (a, b)| d | (a ^ b)) == 0
}

fn answered(r: &Request, message: &Value, server: &Server, s: &TcpStream, shut: &AtomicBool) -> Option<Reply> {
    let came = Instant::now();
    // (Several at once: only version 2025-03-26 has them.)
    if let Value::Array(all) = message {
        if all.is_empty() || all.len() > 100 {
            return Some(Reply(400, Some(protocol::refuse(&Value::Null, -32600, "Give 1 to 100 messages at once."))));
        }
        let taken: Vec<Reaction> = all.iter().map(|m| server.take(m, came)).collect();
        let mut said = Vec::new();
        for t in taken {
            match t {
                Reaction::Nothing => {}
                Reaction::Say(v) => said.push(v),
                Reaction::Later(p) => said.push(wait(&p, s, shut)?),
            }
        }
        return Some(if said.is_empty() { Reply(202, None) } else { Reply(200, Some(said.into())) });
    }
    if let Err(e) = headers_agree(r, message) {
        return Some(Reply(400, Some(e)));
    }
    let modern = protocol::version_of(message).is_some();
    Some(match server.take(message, came) {
        Reaction::Nothing => Reply(202, None),
        Reaction::Later(p) => Reply(200, Some(wait(&p, s, shut)?)),
        Reaction::Say(v) => {
            // (Before 2026-07-28 another status than 200 meant that the session was over.)
            let status = if modern && protocol::no_method(&v) { 404 } else { 200 };
            Reply(status, Some(v))
        }
    })
}

/// What the headers say of the message is what it says itself, and in a version there is.
fn headers_agree(r: &Request, m: &Value) -> Result<(), Value> {
    let id = m.get("id").cloned().unwrap_or_default();
    let twice = |_| protocol::refuse(&id, protocol::HEADERS_DIFFER, "Header mismatch: a header is there twice");
    let version = r.header("mcp-protocol-version").map_err(twice)?;
    if let Some(v) = version.filter(|v| !protocol::knows(v)) {
        return Err(protocol::unknown_version(&id, v));
    }
    let inside = protocol::version_of(m);
    if inside.is_none() && version != Some(protocol::VERSION) {
        return Ok(());
    }
    if let Some(v) = inside.filter(|v| !protocol::knows(v)) {
        return Err(protocol::unknown_version(&id, v));
    }
    let name = if m["method"] == "tools/call" { m["params"]["name"].as_str() } else { None };
    let pairs = [("MCP-Protocol-Version", inside), ("Mcp-Method", m["method"].as_str()), ("Mcp-Name", name)];
    for (header, body) in pairs {
        let said = r.header(&header.to_ascii_lowercase()).map_err(twice)?;
        // (A name that is not asked for is no business of ours.)
        if said != body && !(header == "Mcp-Name" && body.is_none()) {
            let text = format!("Header mismatch: {header} does not match the request");
            return Err(protocol::refuse(&id, protocol::HEADERS_DIFFER, text));
        }
    }
    Ok(())
}

/// The response to a call; nothing when the client has gone, whose call is then not begun if it
/// was still waiting its turn.
fn wait(p: &Pending, s: &TcpStream, shut: &AtomicBool) -> Option<Value> {
    loop {
        match p.answer.recv_timeout(LOOK) {
            Ok(v) => return Some(p.response(Some(v))),
            Err(RecvTimeoutError::Disconnected) => return Some(p.response(None)),
            Err(RecvTimeoutError::Timeout) if shut.load(Ordering::Acquire) => {
                p.gone.store(true, Ordering::Release);
                return Some(p.response(None));
            }
            Err(RecvTimeoutError::Timeout) => {}
        }
        let _ = s.set_nonblocking(true);
        let here = match s.peek(&mut [0u8; 1]) {
            Ok(n) => n > 0,
            Err(e) => e.kind() == std::io::ErrorKind::WouldBlock,
        };
        let _ = s.set_nonblocking(false);
        if !here {
            p.gone.store(true, Ordering::Release);
            return None;
        }
    }
}

/// Sends a message to a window that listens, and gives back its response. `reach` gets the
/// connection, so that the call can be given up.
pub fn send(access: &super::Access, message: &Value, reach: impl FnOnce(TcpStream)) -> std::io::Result<Option<Value>> {
    let mut s = connect(access.port)?;
    reach(s.try_clone()?);
    let body = message.to_string();
    let mut head = format!(
        "POST {PATH} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAuthorization: Bearer {}\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\nContent-Length: {}\r\nMCP-Protocol-Version: {}\r\nMcp-Method: {}\r\n",
        access.port,
        access.token,
        body.len(),
        protocol::VERSION,
        message["method"].as_str().unwrap_or_default(),
    );
    if let Some(name) = message["params"]["name"].as_str() {
        head.push_str(&format!("Mcp-Name: {name}\r\n"));
    }
    head.push_str("\r\n");
    s.write_all(head.as_bytes())?;
    s.write_all(body.as_bytes())?;
    let mut all = Vec::new();
    s.read_to_end(&mut all)?;
    let end = all.windows(4).position(|w| w == b"\r\n\r\n").map(|at| at + 4);
    Ok(end.and_then(|at| serde_json::from_slice(&all[at..]).ok()))
}
