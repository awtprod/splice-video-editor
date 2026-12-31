//! The line between a hub and a member: TLS 1.3 to a key that the invitation names, so that nobody
//! on the network can read along or pretend to be the one who invites; over it messages, each
//! with its length before it.
//!
//! The key is made anew each time a project is shared, and is no certificate of anybody's. Who
//! knows the invitation's secret is let in: it is said over the line only once the key was right.

use std::io::{ErrorKind, Read as _, Write as _};
use std::net::{IpAddr, Ipv4Addr, Shutdown, SocketAddr, TcpStream, ToSocketAddrs as _, UdpSocket};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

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

/// The most of one message: before somebody is let in, from a member, and from the hub (which
/// sends whole projects).
pub const FIRST: usize = 4 << 10;
pub const FROM_MEMBER: usize = 64 << 20;
pub const FROM_HUB: usize = 512 << 20;

/// How long the other side may take over greeting, and over taking what is sent.
const PATIENCE: Duration = Duration::from_secs(10);
const SENDS: Duration = Duration::from_secs(30);
/// Something is said at least this often, and a line is dead when nothing came for so long.
const SIGN: Duration = Duration::from_secs(10);
const DEAD: Duration = Duration::from_secs(45);
/// The most messages that wait to be sent: a member who takes in nothing is given up.
const WAITING: usize = 4096;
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
        Ok(Key { config: Arc::new(config), public, secret: Mutex::new(random()?) })
    }

    fn secret(&self) -> MutexGuard<'_, [u8; 16]> {
        self.secret.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether `said` is the invitation's secret.
    pub(crate) fn lets_in(&self, said: &str) -> bool {
        same(said, &hex(&*self.secret()))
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

    /// Whether the other side is on this computer.
    pub fn is_here(&self) -> bool {
        self.socket.peer_addr().is_ok_and(|a| a.ip().to_canonical().is_loopback())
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
        let own = tls.clone();
        std::thread::Builder::new().name("splice-together-out".into()).spawn(move || {
            let _ = send_on(&own, &writes, &rx);
            // (Which ends the other thread as well, once it has read what is still coming.)
            let _ = writes.shutdown(Shutdown::Write);
            let _ = writes.set_read_timeout(Some(PATIENCE));
        })?;
        std::thread::Builder::new().name("splice-together-in".into()).spawn(move || {
            let mut buffer = vec![0u8; 64 << 10];
            loop {
                match next(&mut heard, most).and_then(|m| m.map(|m| read::<T>(&m)).transpose()) {
                    Ok(Some(m)) => {
                        if hears(Some(m)) {
                            continue;
                        }
                        break;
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
        Ok(Line { out: tx })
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
fn send_on(tls: &Mutex<Connection>, mut socket: &TcpStream, rx: &Receiver<Arc<[u8]>>) -> std::io::Result<()> {
    let tls = || tls.lock().unwrap_or_else(|e| e.into_inner());
    let mut out = Vec::new();
    loop {
        let (m, last) = match rx.recv_timeout(SIGN) {
            Ok(m) => (m, false),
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

/// A line's end to speak into. Dropped, the line ends once everything is sent.
pub struct Line {
    out: SyncSender<Arc<[u8]>>,
}

impl Line {
    /// Sends it. False when the line has ended, or the other side takes in nothing any more.
    pub(crate) fn send(&self, m: Arc<[u8]>) -> bool {
        match self.out.try_send(m) {
            Ok(()) => true,
            Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => false,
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
