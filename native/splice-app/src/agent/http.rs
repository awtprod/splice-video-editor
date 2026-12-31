//! Requests to a model's service, each on a thread of its own: its address, the key, the answer
//! as it streams in, another try when the service is busy, and what went wrong in plain words.
//! Nothing said or answered, and no key, is ever logged.

use std::io::{ErrorKind, Read as _};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use serde_json::Value;
use ureq::http::Uri;

use super::wire::{Form, Reader, Reply, error_text, models};

/// How long a service may take to say anything (a local model is read from disk first).
const QUIET: Duration = Duration::from_secs(300);
/// Tries in all, and how long before the next when the service does not say.
const TRIES: u32 = 3;
const PAUSES: [u64; 2] = [2, 8];
/// The longest a service is waited for when it says how long.
const LONGEST_PAUSE: u64 = 60;

/// Where a service is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Address {
    /// Without a slash at its end.
    base: String,
    host: String,
    /// `https://host:port`: what a key and the consent to send pictures are for.
    pub origin: String,
    secure: bool,
}

impl Address {
    pub fn parse(text: &str) -> Result<Address, String> {
        let text = text.trim().trim_end_matches('/');
        let bad = || "Give the address in full, like https://example.com/v1.".to_string();
        let uri: Uri = text.parse().map_err(|_| bad())?;
        let (Some(scheme), Some(authority)) = (uri.scheme_str(), uri.authority()) else { return Err(bad()) };
        if uri.query().is_some() || authority.as_str().contains('@') || authority.host().is_empty() {
            return Err(bad());
        }
        let secure = match scheme {
            "https" => true,
            "http" => false,
            _ => return Err(bad()),
        };
        let host = authority.host().to_ascii_lowercase();
        let port = authority.port_u16().unwrap_or(if secure { 443 } else { 80 });
        Ok(Address { base: text.into(), origin: format!("{scheme}://{host}:{port}"), host, secure })
    }

    /// On this computer.
    pub fn is_here(&self) -> bool {
        let ip = self.host.trim_matches(['[', ']']).parse::<std::net::IpAddr>();
        self.host == "localhost" || ip.is_ok_and(|ip| ip.is_loopback())
    }

    /// Whether a key can be sent there without others on the network reading it.
    pub fn keeps_keys(&self) -> bool {
        self.secure || self.is_here()
    }

    pub fn host(&self) -> &str {
        &self.host
    }
}

/// A request.
pub struct Ask {
    pub address: Address,
    pub path: &'static str,
    pub headers: Vec<(&'static str, String)>,
    /// The key among them, so that a service's error is not shown with it.
    pub key: Option<String>,
    pub form: Form,
    pub body: Value,
}

/// Why there is no answer.
#[derive(Clone, Debug, PartialEq)]
pub struct Failure {
    pub text: String,
    /// The key was not accepted: the settings are the place to go.
    pub key: bool,
}

impl Failure {
    pub(super) fn new(text: impl Into<String>) -> Failure {
        Failure { text: text.into(), key: false }
    }
}

/// What an [`Asking`] says.
#[derive(Debug)]
pub enum Event {
    /// More of the answer's words.
    Text(String),
    /// It is asked again in a moment, and why.
    Again(String),
    Done(Result<Reply, Failure>),
}

/// A request under way. Dropped, it is given up (a word that still comes in is not read).
pub struct Asking {
    pub events: Receiver<Event>,
    given_up: Arc<AtomicBool>,
}

impl Drop for Asking {
    fn drop(&mut self) {
        self.given_up.store(true, Ordering::Release);
    }
}

/// Calls the interface back when there is something to read.
pub type Wake = Arc<dyn Fn() + Send + Sync>;

/// Asks for the next answer.
pub fn ask(ask: Ask, wake: Wake) -> Asking {
    let (tx, events) = channel();
    let given_up = Arc::new(AtomicBool::new(false));
    let stop = given_up.clone();
    let (tell, call) = (tx.clone(), wake.clone());
    let started = std::thread::Builder::new().name("splice-assistant".into()).spawn(move || {
        let done = tries(&ask, &tx, &wake, &stop);
        let _ = tx.send(Event::Done(done));
        wake();
    });
    if started.is_err() {
        let _ = tell.send(Event::Done(Err(Failure::new("The request could not be started."))));
        call();
    }
    Asking { events, given_up }
}

/// Asks which models there are.
pub fn list_models(
    address: Address,
    headers: Vec<(&'static str, String)>,
    key: Option<String>,
    form: Form,
    wake: Wake,
) -> Receiver<Result<Vec<String>, Failure>> {
    let (tx, rx) = channel();
    let path = if form == Form::Messages { "/v1/models?limit=100" } else { "/models" };
    let _ = std::thread::Builder::new().name("splice-assistant-models".into()).spawn(move || {
        let ask = Ask { address, path, headers, key, form, body: Value::Null };
        let got = send(&ask, Duration::from_secs(20)).map_err(|(f, _)| f).and_then(|mut r| {
            let body = r.body_mut().with_config().limit(8 << 20).read_to_string();
            let body = body.map_err(|e| Failure::new(trouble(&e, &ask.address)))?;
            serde_json::from_str(&body)
                .map(|v| models(&v))
                .map_err(|_| Failure::new("The list of models cannot be read."))
        });
        let _ = tx.send(got);
        wake();
    });
    rx
}

/// After what a failed try may be made again: at once ordinary, or when the service said.
type Later = Option<Option<u64>>;

fn tries(ask: &Ask, tx: &Sender<Event>, wake: &Wake, stop: &AtomicBool) -> Result<Reply, Failure> {
    let mut n = 0;
    loop {
        let (failure, later) = match once(ask, tx, wake, stop) {
            Ok(reply) => return Ok(reply),
            Err(e) => e,
        };
        n += 1;
        let Some(after) = later.filter(|_| n < TRIES && !stop.load(Ordering::Acquire)) else { return Err(failure) };
        let after = after.unwrap_or(PAUSES[(n as usize - 1).min(1)]);
        if after > LONGEST_PAUSE {
            return Err(failure);
        }
        let _ = tx.send(Event::Again(format!("{} Trying again…", failure.text)));
        wake();
        let until = Instant::now() + Duration::from_secs(after);
        while Instant::now() < until {
            if stop.load(Ordering::Acquire) {
                return Err(failure);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

fn once(ask: &Ask, tx: &Sender<Event>, wake: &Wake, stop: &AtomicBool) -> Result<Reply, (Failure, Later)> {
    let response = send(ask, QUIET)?;
    let mut body = response.into_body().into_reader();
    let mut reader = Reader::new(ask.form);
    let mut said = false;
    let mut buffer = [0u8; 8192];
    loop {
        if stop.load(Ordering::Acquire) {
            return Err((Failure::new("Stopped."), None));
        }
        // (Asked again only while nothing of the answer has been shown.)
        let again = |said: bool| (!said).then_some(None);
        let n = match body.read(&mut buffer) {
            Ok(n) => n,
            Err(_) => return Err((Failure::new("The connection broke off in the middle of the answer."), again(said))),
        };
        if n == 0 {
            break;
        }
        let took = reader.take(&buffer[..n], &mut |t| {
            said = true;
            let _ = tx.send(Event::Text(t.into()));
        });
        if let Err(t) = took {
            let text = format!("{} stopped with an error: {}", ask.address.host(), hide(&t.text, ask.key.as_deref()));
            return Err((Failure::new(text), again(said).filter(|_| t.busy)));
        }
        wake();
    }
    // (A last event without the empty line that ends it; half of one is no answer.)
    let _ = reader.take(b"\n\n", &mut |t| {
        said = true;
        let _ = tx.send(Event::Text(t.into()));
    });
    reader.finish().ok_or_else(|| (Failure::new("The answer broke off before its end."), (!said).then_some(None)))
}

// (Marked as deprecated for want of a key exchange that quantum computers could not break: the
// other provider has one, and needs a C compiler and an assembler on every system.)
#[allow(deprecated)]
pub(crate) fn provider() -> rustls::crypto::CryptoProvider {
    rustls::crypto::ring::default_provider()
}

fn tls() -> ureq::tls::TlsConfig {
    use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
    TlsConfig::builder()
        .provider(TlsProvider::Rustls)
        // The system's own certificates: a company's network may have one of its own.
        .root_certs(RootCerts::PlatformVerifier)
        .unversioned_rustls_crypto_provider(Arc::new(provider()))
        .build()
}

/// What fetches a file that anybody may have: it goes where the address points to. `only_safe`:
/// only through https.
pub(crate) fn fetcher(only_safe: bool) -> ureq::Agent {
    const QUIET: Option<Duration> = Some(Duration::from_secs(60));
    let c = ureq::Agent::config_builder()
        .tls_config(tls())
        .http_status_as_error(false)
        .https_only(only_safe)
        .max_redirects(5)
        .user_agent(concat!("Splice/", env!("CARGO_PKG_VERSION")))
        .timeout_connect(Some(Duration::from_secs(20)))
        .timeout_recv_response(QUIET)
        .timeout_per_read(QUIET);
    c.build().new_agent()
}

fn agent(address: &Address, quiet: Duration) -> ureq::Agent {
    let mut c = ureq::Agent::config_builder()
        .tls_config(tls())
        .http_status_as_error(false)
        // A key goes to the address it is for and nowhere that address points to.
        .max_redirects(0)
        .max_redirects_will_error(false)
        .user_agent(concat!("Splice/", env!("CARGO_PKG_VERSION")))
        .timeout_connect(Some(Duration::from_secs(20)))
        .timeout_recv_response(Some(quiet))
        .timeout_per_read(Some(quiet));
    if address.is_here() {
        c = c.proxy(None);
    }
    c.build().new_agent()
}

fn send(ask: &Ask, quiet: Duration) -> Result<ureq::http::Response<ureq::Body>, (Failure, Later)> {
    if ask.key.is_some() && !ask.address.keeps_keys() {
        let e = "A key is only sent to an address that begins with https:// (or to this computer).";
        return Err((Failure::new(e), None));
    }
    let url = format!("{}{}", ask.address.base, ask.path);
    let agent = agent(&ask.address, quiet);
    let sent = if ask.body.is_null() {
        let r = ask.headers.iter().fold(agent.get(&url), |r, (k, v)| r.header(*k, v));
        r.call()
    } else {
        let r = agent.post(&url).header("content-type", "application/json").header("accept", "text/event-stream");
        ask.headers.iter().fold(r, |r, (k, v)| r.header(*k, v)).send(ask.body.to_string())
    };
    let mut response = sent.map_err(|e| {
        let later = matches!(e, ureq::Error::Io(_) | ureq::Error::ConnectionFailed).then_some(None);
        // (A program on this computer that does not answer is not running.)
        (Failure::new(trouble(&e, &ask.address)), later.filter(|_| !ask.address.is_here()))
    })?;
    let status = response.status().as_u16();
    if (200..300).contains(&status) {
        return Ok(response);
    }
    let after = response.headers().get("retry-after").and_then(|v| v.to_str().ok()?.trim().parse().ok());
    let body = response.body_mut().with_config().limit(1 << 20).read_to_string().unwrap_or_default();
    let reason = serde_json::from_str(&body).ok().and_then(|b: Value| error_text(&b));
    let reason = reason.map(|r| format!(" It says: {}", hide(&r, ask.key.as_deref()))).unwrap_or_default();
    let host = ask.address.host();
    let text = match status {
        401 | 403 => format!("{host} did not accept the key.{reason}"),
        402 => format!("{host} asks for payment first.{reason}"),
        404 => format!("{host} has no such model or address.{reason}"),
        413 => format!("The conversation has grown too long for {host}. Start a new chat.{reason}"),
        429 => format!("{host} takes no more requests for now.{reason}"),
        500..=599 => format!("{host} has trouble at the moment ({status}).{reason}"),
        _ => format!("{host} refused the request ({status}).{reason}"),
    };
    let later = matches!(status, 408 | 429 | 500 | 502 | 503 | 504 | 529).then_some(after);
    Err((Failure { text, key: matches!(status, 401 | 403) }, later))
}

/// A connection's error in plain words.
fn trouble(e: &ureq::Error, address: &Address) -> String {
    match e {
        ureq::Error::ConnectionFailed | ureq::Error::Io(_) if address.is_here() && !broken_off(e) => {
            format!("Nothing answers at {}. Is the program that runs the model started?", address.origin)
        }
        e => trouble_at(e, address.host()),
    }
}

fn broken_off(e: &ureq::Error) -> bool {
    use ErrorKind::{BrokenPipe, ConnectionReset, UnexpectedEof};
    matches!(e, ureq::Error::Io(e) if matches!(e.kind(), UnexpectedEof | ConnectionReset | BrokenPipe))
}

pub(crate) fn trouble_at(e: &ureq::Error, host: &str) -> String {
    match e {
        ureq::Error::HostNotFound => format!("{host} was not found. Is the computer online?"),
        e if broken_off(e) => format!("{host} ended the connection without an answer."),
        ureq::Error::ConnectionFailed | ureq::Error::Io(_) => format!("{host} could not be reached."),
        ureq::Error::Timeout(_) => format!("{host} did not answer in time."),
        ureq::Error::Rustls(_) | ureq::Error::Tls(_) => {
            format!("The connection to {host} is not safe, and was not used.")
        }
        _ => format!("The request to {host} failed."),
    }
}

/// A service's reason without the key, and not too long.
fn hide(text: &str, key: Option<&str>) -> String {
    let text = key.filter(|k| !k.is_empty()).map_or_else(|| text.into(), |k| text.replace(k, "…"));
    if text.chars().count() > 300 { text.chars().take(299).chain(['…']).collect() } else { text }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_says_where_a_key_may_go() {
        let a = |t: &str| Address::parse(t).expect(t);
        assert_eq!(a(" https://API.example.com/v1/ ").origin, "https://api.example.com:443");
        assert!(a("https://example.com").keeps_keys());
        assert!(!a("http://example.com").keeps_keys());
        assert!(!a("http://192.168.1.5:11434/v1").keeps_keys());
        for here in ["http://localhost:11434/v1", "http://127.0.0.1:8080", "http://[::1]:1/v1"] {
            assert!(a(here).keeps_keys() && a(here).is_here(), "{here}");
        }
        // Not this computer, for all that they look like it.
        assert!(!a("http://localhost.example.com").keeps_keys());
        assert!(!a("http://127.0.0.1.example.com").keeps_keys());
        for bad in
            ["", "example.com", "ftp://example.com", "https://localhost@example.com", "https://e.com/?q=1", "file:///x"]
        {
            assert!(Address::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn an_error_is_shown_without_the_key() {
        assert_eq!(hide("Incorrect key sk-123 given", Some("sk-123")), "Incorrect key … given");
        assert_eq!(hide("Incorrect key", Some("")), "Incorrect key");
    }

    /// Cut to length first, the beginning of a key would be left in it.
    #[test]
    fn a_reason_is_cut_without_leaving_half_a_key() {
        let key = "sk-0123456789abcdefghijklmnopqrstuvwxyz";
        let body = serde_json::json!({ "error": { "message": format!("{} {key} is no key", "x".repeat(285)) } });
        let said = hide(&error_text(&body).unwrap(), Some(key));
        assert!(!said.contains("sk-") && said.chars().count() <= 300, "{said}");
    }
}
