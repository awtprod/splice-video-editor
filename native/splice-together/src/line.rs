//! The line between a hub and a member: TLS 1.3 to a key that the invitation names, so that nobody
//! on the network can read along or pretend to be the one who invites; over it messages, each
//! with its length before it.
//!
//! The key is made anew each time a project is shared, and is no certificate of anybody's. Who
//! knows the invitation's secret is let in: it is said over the line only once the key was right.

use std::io::{ErrorKind, Read as _, Write as _};
use std::net::{IpAddr, Ipv4Addr, Shutdown, SocketAddr, TcpStream, ToSocketAddrs as _, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use ring::hmac;
use ring::rand::{SecureRandom as _, SystemRandom};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{
    CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, SubjectPublicKeyInfoDer, UnixTime,
};
use rustls::server::AlwaysResolvesServerRawPublicKeys;
use rustls::sign::CertifiedKey;
use rustls::{
    ClientConfig, ClientConnection, Connection, DigitallySignedStruct, ServerConfig, ServerConnection, SignatureScheme,
};
use serde::{Serialize, de::DeserializeOwned};

use crate::words::Who;

/// The most of one message: before somebody is let in, from a member, and from the hub (which
/// sends whole projects).
pub const FIRST: usize = 4 << 10;
pub const FROM_MEMBER: usize = 64 << 20;
pub const FROM_HUB: usize = 512 << 20;

/// How long the other side may take over greeting, and over taking what is sent.
const PATIENCE: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 10 });
const SENDS: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 30 });
/// Something is said at least this often, and a line is dead when nothing came for so long.
const SIGN: Duration = Duration::from_secs(10);
const DEAD: Duration = Duration::from_secs(45);
/// The most messages that wait to be sent: a member who takes in nothing is given up.
const WAITING: usize = 4096;
const WAITING_BYTES: usize = 256 << 20;
/// How much of a message is encrypted at a time.
const PIECE: usize = 256 << 10;

/// What stands before an Ed25519 key's 32 bytes in its standard form (RFC 8410).
const ED25519: [u8; 12] = [0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00];
const SCHEME: &str = "splice://";

/// What somebody needs to join: where, whose key, and the secret.
#[derive(Clone, PartialEq, Eq)]
pub struct Invitation {
    /// Addresses to try, the likeliest first.
    pub hosts: Vec<String>,
    pub port: u16,
    key: [u8; 32],
    secret: [u8; 16],
}

impl std::fmt::Debug for Invitation {
    /// (Without what lets somebody in: this may be logged.)
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Invitation({} addresses, port {})", self.hosts.len(), self.port)
    }
}

impl std::fmt::Display for Invitation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let hosts: Vec<String> =
            self.hosts.iter().map(|h| if h.contains(':') { format!("[{h}]") } else { h.clone() }).collect();
        write!(f, "{SCHEME}{}:{}/{}{}", hosts.join(","), self.port, hex(&self.key), hex(&self.secret))
    }
}

impl std::str::FromStr for Invitation {
    type Err = String;

    fn from_str(text: &str) -> Result<Invitation, String> {
        let read = || {
            let rest = text.trim().strip_prefix(SCHEME)?;
            let (place, code) = rest.trim_end_matches('/').split_once('/')?;
            let (hosts, port) = place.rsplit_once(':')?;
            let port = port.parse().ok().filter(|p| *p != 0)?;
            let host = |h: &str| {
                let h = h.trim().trim_start_matches('[').trim_end_matches(']');
                let fine = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':' | '%' | '_');
                (!h.is_empty() && h.len() <= 253 && h.chars().all(fine)).then(|| h.to_string())
            };
            let hosts: Vec<String> = hosts.split(',').take(16).map(host).collect::<Option<_>>()?;
            let code = unhex(code)?;
            let (key, secret) = code.split_at_checked(32)?;
            Some(Invitation { hosts, port, key: key.try_into().ok()?, secret: secret.try_into().ok()? })
        };
        read().ok_or_else(|| {
            "This is not an invitation: it begins with splice:// and has to be copied from its first letter to its last."
                .into()
        })
    }
}

impl Invitation {
    pub(crate) fn secret(&self) -> String {
        hex(&self.secret)
    }

    /// Whether it leads only to this computer from itself.
    pub fn is_here(&self) -> bool {
        self.hosts == [Ipv4Addr::LOCALHOST.to_string()]
    }

    /// The same for somebody on this computer.
    pub fn here(&self) -> Invitation {
        Invitation { hosts: vec![Ipv4Addr::LOCALHOST.to_string()], ..self.clone() }
    }
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    let digit = |b: u8| char::from(b).to_digit(16).map(|d| d as u8);
    let pair = |p: &[u8]| Some(digit(p[0])? << 4 | digit(*p.get(1)?)?);
    text.as_bytes().chunks(2).map(pair).collect()
}

/// Bytes nobody can guess.
pub(crate) fn random<const N: usize>() -> Result<[u8; N], String> {
    let mut bytes = [0u8; N];
    let none = |_| "This computer gives no random numbers for an invitation.".to_string();
    SystemRandom::new().fill(&mut bytes).map_err(none)?;
    Ok(bytes)
}

/// Compares all of it, so that how long it takes tells nothing.
pub(crate) fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0, |d, (a, b)| d | (a ^ b)) == 0
}

// (As the assistant's requests have it, which says why this is not the other library.)
#[allow(deprecated)]
fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// The key of a project that is shared, and the secret of its invitation.
pub struct Key {
    config: Arc<ServerConfig>,
    public: [u8; 32],
    secret: Mutex<[u8; 16]>,
    /// What members' passes are made with.
    seals: hmac::Key,
}

/// Who is let in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Entry {
    /// Somebody with the invitation.
    New,
    /// Who came as this member, and lost the line.
    Back(Who),
}

impl Key {
    pub fn new() -> Result<Key, String> {
        let trouble = |e: &dyn std::fmt::Display| format!("No key could be made for the invitation: {e}.");
        let pair = ring::signature::Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).map_err(|e| trouble(&e))?;
        let private = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(pair.as_ref().to_vec()));
        let p = provider();
        let signs = p.key_provider.load_private_key(private).map_err(|e| trouble(&e))?;
        let spki = signs.public_key().ok_or_else(|| trouble(&"it has no public half"))?;
        let public = spki.as_ref().strip_prefix(&ED25519[..]).and_then(|k| k.try_into().ok());
        let public = public.ok_or_else(|| trouble(&"it is of another kind"))?;
        let both = CertifiedKey::new(vec![CertificateDer::from(spki.as_ref().to_vec())], signs);
        let config = ServerConfig::builder_with_provider(p)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .map_err(|e| trouble(&e))?
            .with_no_client_auth()
            .with_cert_resolver(Arc::new(AlwaysResolvesServerRawPublicKeys::new(Arc::new(both))));
        let seals = hmac::Key::new(hmac::HMAC_SHA256, &random::<32>()?);
        Ok(Key { config: Arc::new(config), public, secret: Mutex::new(random()?), seals })
    }

    fn secret(&self) -> MutexGuard<'_, [u8; 16]> {
        self.secret.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whom `said` lets in: it is the invitation's secret, or a member's pass.
    pub(crate) fn lets_in(&self, said: &str) -> Option<Entry> {
        if same(said, &hex(&*self.secret())) {
            return Some(Entry::New);
        }
        let (who, seal) = said.split_once('-')?;
        let who = who.parse().ok()?;
        let mine = hmac::verify(&self.seals, &Who::to_be_bytes(who), &unhex(seal)?);
        mine.is_ok().then_some(Entry::Back(who))
    }

    /// What who came as member `who` comes back with after the line was lost, whatever the invitation is by
    /// then. (Whether they still may is the hub's to say.)
    pub(crate) fn pass(&self, who: Who) -> String {
        format!("{who}-{}", hex(hmac::sign(&self.seals, &who.to_be_bytes()).as_ref()))
    }

    /// Another secret: who has only the old invitation is not let in any more.
    pub(crate) fn renew(&self) -> Result<(), String> {
        *self.secret() = random()?;
        Ok(())
    }

    pub fn invitation(&self, hosts: Vec<String>, port: u16) -> Invitation {
        Invitation { hosts, port, key: self.public, secret: *self.secret() }
    }
}

/// Knows one key, and nobody else.
#[derive(Debug)]
struct Only {
    key: Vec<u8>,
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for Only {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        if end_entity.as_ref() == self.key.as_slice() {
            return Ok(ServerCertVerified::assertion());
        }
        Err(rustls::Error::InvalidCertificate(rustls::CertificateError::ApplicationVerificationFailure))
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Err(rustls::Error::General("only TLS 1.3 is spoken here".into()))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        let key = SubjectPublicKeyInfoDer::from(cert.as_ref());
        let all = &self.provider.signature_verification_algorithms;
        rustls::crypto::verify_tls13_signature_with_raw_key(message, &key, dss, all)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![SignatureScheme::ED25519]
    }

    fn requires_raw_public_keys(&self) -> bool {
        true
    }
}

/// A line on which the two are still greeting each other: a message at a time, by turns.
pub struct Greeting {
    tls: Connection,
    socket: TcpStream,
    until: Instant,
    heard: Vec<u8>,
}

fn broken(e: &std::io::Error) -> String {
    match e.kind() {
        ErrorKind::WouldBlock | ErrorKind::TimedOut => "The other side did not answer in time.".into(),
        ErrorKind::UnexpectedEof
        | ErrorKind::ConnectionReset
        | ErrorKind::BrokenPipe
        | ErrorKind::ConnectionAborted => "The other side ended the connection.".into(),
        ErrorKind::InvalidData => "Somebody else answers there than the one who made the invitation.".into(),
        _ => format!("The connection was lost: {e}."),
    }
}

impl Greeting {
    fn over(mut tls: Connection, socket: TcpStream) -> std::io::Result<Greeting> {
        let _ = socket.set_nodelay(true);
        // (What is sent is cut into pieces here.)
        tls.set_buffer_limit(None);
        let mut g = Greeting { tls, socket, until: Instant::now() + PATIENCE, heard: Vec::new() };
        while g.tls.is_handshaking() {
            g.turn()?;
        }
        g.send_all()?;
        Ok(g)
    }

    /// The host's end of a connection that somebody has made.
    pub(crate) fn answer(socket: TcpStream, key: &Key) -> std::io::Result<Greeting> {
        let tls = ServerConnection::new(key.config.clone()).map_err(std::io::Error::other)?;
        Greeting::over(tls.into(), socket)
    }

    /// Reaches who made `to`.
    pub(crate) fn reach(to: &Invitation) -> Result<Greeting, String> {
        let p = provider();
        let key = [&ED25519[..], &to.key].concat();
        let trouble = |e: rustls::Error| format!("The connection could not be made: {e}.");
        let mut config = ClientConfig::builder_with_provider(p.clone())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .map_err(trouble)?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(Only { key, provider: p }))
            .with_no_client_auth();
        config.enable_sni = false;
        let config = Arc::new(config);
        let name = ServerName::from(IpAddr::from(Ipv4Addr::LOCALHOST));
        let mut why = String::new();
        for host in &to.hosts {
            let all = (host.as_str(), to.port).to_socket_addrs().map(Iterator::collect::<Vec<_>>).unwrap_or_default();
            for at in all.iter().take(4) {
                let socket = match TcpStream::connect_timeout(at, Duration::from_secs(4)) {
                    Ok(s) => s,
                    Err(_) if !why.is_empty() => continue,
                    Err(e) => {
                        why = match e.kind() {
                            ErrorKind::ConnectionRefused => "Nobody shares a project there any more.".into(),
                            _ => "The computer that shares the project cannot be reached. Both have to be in the \
                                  same network, or in one VPN."
                                .into(),
                        };
                        continue;
                    }
                };
                let tls = ClientConnection::new(config.clone(), name.clone()).map_err(trouble)?;
                match Greeting::over(tls.into(), socket) {
                    Ok(g) => return Ok(g),
                    Err(e) => why = broken(&e),
                }
            }
        }
        Err(if why.is_empty() { "The computer that shares the project cannot be found.".into() } else { why })
    }

    fn send_all(&mut self) -> std::io::Result<()> {
        self.socket.set_write_timeout(Some(PATIENCE))?;
        while self.tls.wants_write() {
            self.tls.write_tls(&mut self.socket)?;
        }
        Ok(())
    }

    /// Sends what is to be sent, and takes in what comes.
    fn turn(&mut self) -> std::io::Result<()> {
        self.send_all()?;
        let left = self.until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(ErrorKind::TimedOut.into());
        }
        self.socket.set_read_timeout(Some(left))?;
        if self.tls.read_tls(&mut self.socket)? == 0 {
            return Err(ErrorKind::UnexpectedEof.into());
        }
        if let Err(e) = self.tls.process_new_packets() {
            // (The other side is told why.)
            let _ = self.send_all();
            return Err(std::io::Error::new(ErrorKind::InvalidData, e));
        }
        take_plain(&mut self.tls, &mut self.heard)
    }

    pub(crate) fn say(&mut self, message: &impl Serialize) -> Result<(), String> {
        let m = framed(message);
        for piece in m.chunks(PIECE) {
            let sent = self.tls.writer().write_all(piece).and_then(|()| self.send_all());
            sent.map_err(|e| broken(&e))?;
        }
        Ok(())
    }

    /// Ends it once what was said has been read.
    pub(crate) fn end(mut self) {
        self.tls.send_close_notify();
        let _ = self.send_all();
        let _ = self.socket.shutdown(Shutdown::Write);
        self.until = Instant::now() + Duration::from_secs(1);
        while self.turn().is_ok() {}
    }

    /// The first message of somebody who is not let in yet, in what is left of the time for greeting.
    pub(crate) fn hear_first<T: DeserializeOwned>(&mut self) -> Result<T, String> {
        loop {
            if let Some(m) = next(&mut self.heard, FIRST)? {
                return read(&m);
            }
            self.turn().map_err(|e| broken(&e))?;
        }
    }

    /// The next message, of at most `most` bytes.
    pub(crate) fn hear<T: DeserializeOwned>(&mut self, most: usize) -> Result<T, String> {
        self.until = Instant::now() + PATIENCE;
        let mut at = self.heard.len();
        loop {
            if let Some(m) = next(&mut self.heard, most)? {
                return read(&m);
            }
            self.turn().map_err(|e| broken(&e))?;
            // (A whole project may take longer, as long as more of it comes.)
            if self.heard.len() > at {
                (at, self.until) = (self.heard.len(), Instant::now() + PATIENCE);
            }
        }
    }

    /// From now on both sides say what they like, when they like. `hears` gets each message on a
    /// thread of its own, and `None` once the line has ended; it says whether it goes on.
    pub(crate) fn talk<T: DeserializeOwned>(
        self,
        most: usize,
        mut hears: impl FnMut(Option<T>) -> bool + Send + 'static,
    ) -> std::io::Result<Line> {
        let Greeting { tls, mut socket, mut heard, .. } = self;
        socket.set_read_timeout(Some(DEAD))?;
        socket.set_write_timeout(Some(SENDS))?;
        let (tx, rx) = sync_channel(WAITING);
        let (tls, writes) = (Arc::new(Mutex::new(tls)), socket.try_clone()?);
        let (own, waiting, over) = (tls.clone(), Arc::new(AtomicUsize::new(0)), Arc::new(AtomicBool::new(false)));
        let (left, ended) = (waiting.clone(), over.clone());
        // When a line is given up on which nothing can be said any more.
        let given_up = Arc::new(OnceLock::new());
        let gives_up = given_up.clone();
        std::thread::Builder::new().name("splice-together-out".into()).spawn(move || {
            if send_on(&own, &writes, &rx, &left).is_err() {
                let _ = gives_up.set(Instant::now() + PATIENCE);
            }
            // (Which ends the other thread as well, once it has read what is still coming.)
            let _ = writes.shutdown(Shutdown::Write);
            let _ = writes.set_read_timeout(Some(PATIENCE));
        })?;
        std::thread::Builder::new().name("splice-together-in".into()).spawn(move || {
            // (While somebody hears it, who may leave before the other end of the line is let go of.)
            let (mut buffer, mut goes_on) = (vec![0u8; 64 << 10], true);
            loop {
                if given_up.get().is_some_and(|at| Instant::now() > *at) {
                    break;
                }
                if !goes_on || ended.load(Ordering::Acquire) {
                    // (Nobody hears it. Read it is all the same for a moment: what was said last
                    // would be lost with it.)
                    let until = Instant::now() + PATIENCE;
                    while Instant::now() < until && socket.read(&mut buffer).is_ok_and(|n| n > 0) {}
                    break;
                }
                match next(&mut heard, most).and_then(|m| m.map(|m| read::<T>(&m)).transpose()) {
                    Ok(Some(m)) => {
                        goes_on = hears(Some(m));
                        continue;
                    }
                    Ok(None) => {}
                    Err(_) => break,
                }
                let n = match socket.read(&mut buffer) {
                    Ok(n) if n > 0 => n,
                    Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                    _ => break,
                };
                let mut tls = tls.lock().unwrap_or_else(|e| e.into_inner());
                let mut new = &buffer[..n];
                let took = (|| {
                    while !new.is_empty() {
                        tls.read_tls(&mut new)?;
                        tls.process_new_packets().map_err(std::io::Error::other)?;
                        take_plain(&mut tls, &mut heard)?;
                    }
                    Ok::<_, std::io::Error>(())
                })();
                if took.is_err() {
                    break;
                }
            }
            let _ = socket.shutdown(Shutdown::Both);
            hears(None);
        })?;
        Ok(Line { out: tx, waiting, over })
    }
}

/// What was said to the end of what has come in.
fn take_plain(tls: &mut Connection, heard: &mut Vec<u8>) -> std::io::Result<()> {
    match tls.reader().read_to_end(heard) {
        Ok(_) => Ok(()),
        Err(e) if e.kind() == ErrorKind::WouldBlock => Ok(()),
        Err(e) => Err(e),
    }
}

/// A message with its length before it.
pub(crate) fn framed(message: &impl Serialize) -> Arc<[u8]> {
    let mut m = vec![0; 4];
    serde_json::to_writer(&mut m, message).expect("messages are written as JSON");
    let long = u32::try_from(m.len() - 4).expect("no message is longer than four gigabytes");
    m[..4].copy_from_slice(&long.to_be_bytes());
    m.into()
}

/// Takes the first message out of what was heard, once all of it is there. (An empty one is a
/// sign of life.)
fn next(heard: &mut Vec<u8>, most: usize) -> Result<Option<Vec<u8>>, String> {
    let mut at = 0;
    let got = loop {
        let Some(long) = heard.get(at..at + 4) else { break None };
        let long = u32::from_be_bytes(long.try_into().expect("four bytes")) as usize;
        if long > most {
            return Err("The other side says more at once than there can be.".into());
        }
        at += 4;
        if long > 0 {
            break heard.get(at..at + long).map(<[u8]>::to_vec).or_else(|| {
                at -= 4;
                None
            });
        }
    };
    heard.drain(..at + got.as_ref().map_or(0, Vec::len));
    Ok(got)
}

fn read<T: DeserializeOwned>(m: &[u8]) -> Result<T, String> {
    serde_json::from_slice(m).map_err(|e| format!("The other side says something else than was expected: {e}."))
}

/// Sends what comes in until nobody sends any more.
fn send_on(
    tls: &Mutex<Connection>,
    mut socket: &TcpStream,
    rx: &Receiver<Arc<[u8]>>,
    waiting: &AtomicUsize,
) -> std::io::Result<()> {
    let tls = || tls.lock().unwrap_or_else(|e| e.into_inner());
    let mut out = Vec::new();
    loop {
        let (m, last) = match rx.recv_timeout(SIGN) {
            Ok(m) => {
                waiting.fetch_sub(m.len(), Ordering::AcqRel);
                (m, false)
            }
            Err(RecvTimeoutError::Timeout) => ([0; 4].into(), false),
            Err(RecvTimeoutError::Disconnected) => (Arc::from([]), true),
        };
        let pieces = m.chunks(PIECE).chain(last.then_some(&[][..]));
        for piece in pieces {
            let mut tls = tls();
            tls.writer().write_all(piece)?;
            if last {
                tls.send_close_notify();
            }
            while tls.wants_write() {
                tls.write_tls(&mut out)?;
            }
            // (The other thread must be able to read while this one waits to be rid of it.)
            drop(tls);
            socket.write_all(&out)?;
            out.clear();
        }
        if last {
            return Ok(());
        }
    }
}

/// A line's end to speak into. Dropped, the line ends once everything is sent, and nothing is heard
/// of the other side any more.
pub struct Line {
    out: SyncSender<Arc<[u8]>>,
    /// The bytes that wait to be sent.
    waiting: Arc<AtomicUsize>,
    over: Arc<AtomicBool>,
}

impl Drop for Line {
    fn drop(&mut self) {
        self.over.store(true, Ordering::Release);
    }
}

impl Line {
    /// Sends it. False when the other side takes in nothing any more. (That the line has ended is heard: after
    /// what was said on it until then.)
    pub(crate) fn send(&self, m: Arc<[u8]>) -> bool {
        // (One message is always taken, however long.)
        if self.waiting.fetch_add(m.len(), Ordering::AcqRel) > WAITING_BYTES {
            return false;
        }
        match self.out.try_send(m) {
            Ok(()) | Err(TrySendError::Disconnected(_)) => true,
            Err(TrySendError::Full(_)) => false,
        }
    }

    pub fn say(&self, message: &impl Serialize) -> bool {
        self.send(framed(message))
    }
}

/// The addresses by which this computer can be reached from others, the likeliest first.
pub fn addresses() -> Vec<String> {
    // (A datagram socket "connected" to a place sends nothing: it only says which of this
    // computer's addresses would be used. The second is where Tailscale's own are.)
    let towards = ["192.0.2.1:9", "100.100.100.100:9", "192.168.0.1:9", "10.0.0.1:9", "172.16.0.1:9"];
    let mut found: Vec<String> = Vec::new();
    for to in towards {
        let from = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).and_then(|s| {
            s.connect(to)?;
            s.local_addr()
        });
        if let Ok(SocketAddr::V4(a)) = from
            && !a.ip().is_loopback()
            && !a.ip().is_unspecified()
            && !found.contains(&a.ip().to_string())
        {
            found.push(a.ip().to_string());
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;

    use super::*;

    /// The two ends of a line, still greeting each other.
    fn two(key: &Key) -> (Greeting, Greeting) {
        let door = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("a door");
        let to = key.invitation(Vec::new(), door.local_addr().expect("a port").port()).here();
        let guest = std::thread::spawn(move || Greeting::reach(&to).expect("reached"));
        let host = Greeting::answer(door.accept().expect("somebody").0, key).expect("a line");
        (host, guest.join().expect("no panic"))
    }

    #[test]
    fn an_invitation_says_whether_it_leads_anywhere_else() {
        let from =
            |hosts: &[&str]| Key::new().expect("a key").invitation(hosts.iter().map(|h| h.to_string()).collect(), 9);
        assert!(from(&[]).here().is_here() && !from(&["192.0.2.7"]).is_here());
        assert!(!from(&["127.0.0.1", "192.0.2.7"]).is_here());
    }

    #[test]
    fn who_is_not_let_in_yet_has_so_long_however_they_go_on() {
        let (mut host, mut guest) = two(&Key::new().expect("a key"));
        let began = Instant::now();
        std::thread::spawn(move || {
            // (A message of a hundred bytes that comes a byte at a time.)
            for b in [0, 0, 0, 100].into_iter().chain([b' '; 60]) {
                let _ = guest.tls.writer().write_all(&[b]);
                let _ = guest.send_all();
                std::thread::sleep(Duration::from_millis(100));
            }
        });
        assert!(host.hear_first::<String>().is_err());
        assert!(began.elapsed() < PATIENCE * 3, "it took {:?}", began.elapsed());
    }

    #[test]
    fn nothing_is_heard_of_who_goes_on_talking_after_the_line_has_ended() {
        let (host, mut guest) = two(&Key::new().expect("a key"));
        let heard = Arc::new(AtomicUsize::new(0));
        let hears = heard.clone();
        let line = host.talk::<String>(FROM_MEMBER, move |m| {
            hears.fetch_add(usize::from(m.is_some()), Ordering::AcqRel);
            true
        });
        let line = line.expect("a line");
        let long = "x".repeat(1 << 20);
        guest.say(&long).expect("said");
        let until = Instant::now() + PATIENCE * 10;
        while heard.load(Ordering::Acquire) == 0 {
            assert!(Instant::now() < until, "it was not heard");
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(line.say(&"That was all."));
        drop(line);
        // What was said last arrives, and then nobody takes in anything any more.
        assert_eq!(guest.hear::<String>(FIRST).as_deref(), Ok("That was all."));
        let before = heard.load(Ordering::Acquire);
        let began = Instant::now();
        while guest.say(&long).is_ok() {
            assert!(began.elapsed() < PATIENCE * 10, "the line is still there");
        }
        assert!(heard.load(Ordering::Acquire) <= before + 1, "it was listened to");
    }

    /// Who hears nothing more has not said everything yet.
    #[test]
    fn what_is_said_last_goes_out_when_nobody_hears_the_other_side_any_more() {
        let (host, mut guest) = two(&Key::new().expect("a key"));
        let (tx, hears) = std::sync::mpsc::channel();
        let line = host
            .talk::<String>(FROM_MEMBER, move |m| {
                let _ = tx.send(m);
                false
            })
            .expect("a line");
        guest.say(&"One more thing.").expect("said");
        assert_eq!(hears.recv_timeout(PATIENCE * 10).expect("it is heard").as_deref(), Some("One more thing."));
        std::thread::sleep(Duration::from_millis(50));
        assert!(line.say(&"That was all."));
        drop(line);
        assert_eq!(guest.hear::<String>(FIRST).as_deref(), Ok("That was all."));
    }

    #[test]
    fn who_takes_in_nothing_is_given_up_before_much_waits_for_them() {
        let (host, _guest) = two(&Key::new().expect("a key"));
        let line = host.talk::<String>(FROM_MEMBER, |_| true).expect("a line");
        let much: Arc<[u8]> = vec![0; 64 << 20].into();
        let sent = (0..WAITING).take_while(|_| line.send(much.clone())).count();
        assert!((3..=6).contains(&sent), "{sent} were taken");
    }

    /// Nor does it help them to go on talking.
    #[test]
    fn who_takes_in_nothing_and_goes_on_talking_is_given_up_too() {
        let (host, mut guest) = two(&Key::new().expect("a key"));
        let (tx, hears) = std::sync::mpsc::channel();
        let line = host.talk::<String>(FROM_MEMBER, move |m| tx.send(m).is_ok()).expect("a line");
        // (More than the system keeps for who does not read.)
        assert!(line.send(vec![0; 32 << 20].into()));
        let began = Instant::now();
        while hears.try_iter().all(|m| m.is_some()) {
            assert!(began.elapsed() < (SENDS + PATIENCE) * 10, "the line is still there");
            let _ = guest.say(&"And another thing.");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn a_pass_is_for_one_member_of_one_project() {
        let (key, other) = (Key::new().expect("a key"), Key::new().expect("a key"));
        assert_eq!(key.lets_in(&key.pass(7)), Some(Entry::Back(7)));
        assert_eq!(key.lets_in(&key.invitation(Vec::new(), 1).secret()), Some(Entry::New));
        for bad in
            [other.pass(7), key.pass(7).replacen('7', "8", 1), "7-".into(), "7".into(), "-é".into(), String::new()]
        {
            assert_eq!(key.lets_in(&bad), None, "{bad}");
        }
    }
}
