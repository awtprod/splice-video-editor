//! Formats decoded by a vendor's *library* rather than its program: Blackmagic RAW. Splice ships a
//! small program of its own beside the editor, `splice-braw`, which loads the `BlackmagicRawAPI`
//! library the user has installed; nothing of Blackmagic's is in Splice. The library runs in that
//! other process, so whatever goes wrong in it never takes the editor down.
//!
//! * **One process per open clip**, kept running ([`Pool`]): a frame costs a message, not a start
//!   and an open. At most [`Limits::processes`] at once (the one unused longest goes first), and one
//!   nobody asks anything of ends after [`Limits::idle`]. All of them end with Splice, however it
//!   ends (`vendor::spawn_contained`).
//! * **Several frames at once**: the frames wanted next are asked for while one is waited for, as
//!   many as [`IN_FLIGHT_BYTES`] and [`READY_BYTES`] allow.
//! * **Nothing is believed**: every size, count and length an answer has is checked against what was
//!   asked ([`wire`]); a bridge that says anything else is stopped.
//! * **A crash** is answered with a new process, a few times; a frame it happened on is then asked
//!   for only when it is really wanted. **A hang** ends the process after [`Limits::silence`]. Either
//!   way the caller gets words, never another picture.

pub mod check;
pub mod wire;

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::time::{Duration, Instant};

use crate::vendor::{ProcessTree, drain_tail, spawn_contained};
use crate::{Error, Result};
use wire::{Answer, Ask, ClipInfo, LibraryInfo, Look, MAX_SIDE, PROTOCOL, fits, plain, scaled};

/// Pictures being developed at once, together at most this large (one at least, four at most).
pub const IN_FLIGHT_BYTES: u64 = 384 << 20;
/// Finished pictures kept for a clip, together at most this large (two at least, twelve at most).
pub const READY_BYTES: u64 = 384 << 20;
/// Frames asked for and not answered, whatever happens (cancelled ones count until answered).
const MOST_WAITING: usize = 16;

/// The bridge program and the vendor library it loads.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Bridge {
    pub program: PathBuf,
    pub library: PathBuf,
}

/// A clip as a process of its own: another `identity` (the file or its settings file changed) is
/// another process.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Clip {
    pub bridge: Bridge,
    pub path: PathBuf,
    pub identity: u64,
}

impl Clip {
    /// The clip as it is on disk now: its identity is the file's and its settings file's.
    pub fn of(bridge: Bridge, path: &Path) -> Clip {
        let one = |p: &Path| crate::sequence::file_identity(p).unwrap_or(0);
        let identity = one(path).rotate_left(7) ^ one(&settings_file(path));
        Clip { bridge, path: crate::vendor::resolve_path(path), identity }
    }
}

/// The `.sidecar` DaVinci Resolve and the camera keep a clip's settings in, beside it. The library
/// reads it by itself.
pub fn settings_file(clip: &Path) -> PathBuf {
    clip.with_extension("sidecar")
}

/// A rate as the library gives it (a 32-bit number) as the fraction it stands for.
pub fn fraction(rate: f32) -> (u32, u32) {
    let r = f64::from(rate);
    let whole = r.round().max(1.0);
    if (r - whole).abs() < 0.002 {
        (whole as u32, 1)
    } else if (r - whole * 1000.0 / 1001.0).abs() < 0.005 {
        (whole as u32 * 1000, 1001)
    } else {
        ((r * 1000.0).round().max(1.0) as u32, 1000)
    }
}

/// One picture of a clip.
#[derive(Clone, Debug, PartialEq)]
pub struct Shot {
    pub index: u64,
    /// 1, 2, 4 or 8: the fraction of the full size.
    pub scale: u32,
    pub look: Look,
}

/// 16-bit RGBA, little-endian, opaque, rows without gaps.
#[derive(Debug)]
pub struct Picture {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    /// Settings the library did not take, by [`crate::RawSettings`]'s names.
    pub unapplied: Vec<&'static str>,
}

/// How long and how many.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub processes: usize,
    /// A process nobody asked anything of for this long ends.
    pub idle: Duration,
    /// The longest a library may take to load and open a clip.
    pub start: Duration,
    /// The longest it may say nothing while pictures are asked of it: for the monitor, and for an
    /// export (which has no second chance).
    pub silence: Duration,
    pub export_silence: Duration,
    /// After a hang, a refusal or the fifth crash in a minute, how long the monitor gets the
    /// reason instead of another try.
    pub pause: Duration,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            processes: 16,
            idle: Duration::from_secs(60),
            start: Duration::from_secs(30),
            silence: Duration::from_secs(15),
            export_silence: Duration::from_secs(60),
            pause: Duration::from_secs(10),
        }
    }
}

const CRASHES: usize = 5;
const CRASH_WINDOW: Duration = Duration::from_secs(60);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

// ---------------------------------------------------------------------------------------------
// One process
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
enum End {
    /// Splice ended it: unused, or another took its place.
    Unused,
    /// It went, or said something it must not.
    Crash(String),
    Hung(String),
    /// It answered that it cannot: the library is not one Splice knows, or cannot open the clip.
    Refused(String),
}

struct Waiting {
    id: u64,
    shot: Shot,
}

type Finished = Result<Picture>;

struct State {
    /// Set once the clip is open.
    open: Option<(ClipInfo, LibraryInfo)>,
    library: Option<LibraryInfo>,
    /// Pictures asked for and not answered.
    waiting: Vec<Waiting>,
    /// Finished ones, oldest first.
    ready: VecDeque<(Shot, Finished)>,
    /// Pictures to ask for when there is room.
    wishes: VecDeque<Shot>,
    /// Frames a process of this clip went down with: only asked for when really wanted.
    suspects: HashSet<u64>,
    next: u64,
    /// The last answer, or the first question after a quiet time.
    heard: Instant,
    used: Instant,
    users: usize,
    end: Option<End>,
    to: Option<Sender<(Ask, Vec<u8>)>>,
    tree: Option<Arc<Mutex<ProcessTree>>>,
    pid: Option<u32>,
}

impl State {
    fn ask(&mut self, shot: Shot) {
        let id = self.next;
        self.next += 1;
        if self.waiting.is_empty() {
            self.heard = Instant::now();
        }
        let Shot { index, scale, look } = shot.clone();
        if let Some(to) = &self.to {
            let _ = to.send((Ask::Frame { id, index, scale, look }, Vec::new()));
        }
        self.waiting.push(Waiting { id, shot });
    }

    fn known(&self, shot: &Shot) -> bool {
        self.ready.iter().any(|(s, _)| s == shot) || self.waiting.iter().any(|w| w.shot == *shot)
    }

    /// Asks for what is wished for, as far as there is room.
    fn pump(&mut self) {
        while let Some(shot) = self.wishes.front() {
            let Some((clip, _)) = &self.open else { return };
            if self.waiting.len() >= at_once(clip, shot.scale) {
                return;
            }
            let skip = shot.index >= clip.frames || self.suspects.contains(&shot.index) || self.known(shot);
            if let Some(shot) = self.wishes.pop_front()
                && !skip
            {
                self.ask(shot);
            }
        }
    }

    fn finish(&mut self, shot: Shot, done: Finished) {
        let keep = self.open.as_ref().map_or(2, |(c, _)| kept(c, shot.scale));
        self.ready.push_back((shot, done));
        while self.ready.len() > keep {
            self.ready.pop_front();
        }
    }
}

fn frame_bytes(clip: &ClipInfo, scale: u32) -> u64 {
    (u64::from(scaled(clip.width, scale)) * u64::from(scaled(clip.height, scale)) * 8).max(1)
}

/// How many pictures of this size are developed at once.
pub fn at_once(clip: &ClipInfo, scale: u32) -> usize {
    (IN_FLIGHT_BYTES / frame_bytes(clip, scale)).clamp(1, 4) as usize
}

fn kept(clip: &ClipInfo, scale: u32) -> usize {
    (READY_BYTES / frame_bytes(clip, scale)).clamp(2, 12) as usize
}

struct Session {
    clip: Clip,
    state: Mutex<State>,
    changed: Condvar,
}

const LABEL: &str = "the Blackmagic RAW bridge";

/// Starts a bridge program with its library, contained, its three streams ours.
fn start(bridge: &Bridge) -> Result<(std::process::Child, ProcessTree)> {
    let mut cmd = Command::new(&bridge.program);
    cmd.arg("--library").arg(&bridge.library);
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    if let Some(dir) = bridge.program.parent() {
        cmd.current_dir(dir);
    }
    if cfg!(target_os = "linux") {
        // The library loads its own parts by name: from its folder, and from nowhere else that a
        // variable names (Splice's own libraries included).
        let folder = bridge.library.parent().unwrap_or(Path::new("/"));
        if folder.as_os_str().as_encoded_bytes().iter().any(|b| matches!(b, b':' | b';')) {
            return Err(Error::Decoder(
                "The Blackmagic RAW library is in a folder whose name has a colon or semicolon in it, which Linux cannot search."
                    .into(),
            ));
        }
        cmd.env("LD_LIBRARY_PATH", folder);
    }
    spawn_contained(&mut cmd, LABEL)
}

impl Session {
    fn new(clip: Clip, suspects: HashSet<u64>) -> (Arc<Session>, Receiver<(Ask, Vec<u8>)>) {
        let (to, asks) = channel();
        let now = Instant::now();
        let _ = to.send((Ask::Open { id: 1 }, wire::path_bytes(&clip.path)));
        let state = State {
            open: None,
            library: None,
            waiting: Vec::new(),
            ready: VecDeque::new(),
            wishes: VecDeque::new(),
            suspects,
            next: 2,
            heard: now,
            used: now,
            users: 0,
            end: None,
            to: Some(to),
            tree: None,
            pid: None,
        };
        (Arc::new(Session { clip, state: Mutex::new(state), changed: Condvar::new() }), asks)
    }

    /// Starts the process and listens to it, on a thread of its own.
    fn run(self: &Arc<Session>, asks: Receiver<(Ask, Vec<u8>)>) {
        let s = self.clone();
        let started = std::thread::Builder::new().name("splice-bridge".into()).spawn(move || s.listen(asks));
        if let Err(e) = started {
            self.end(End::Crash(format!("No thread for {LABEL}: {e}")));
        }
    }

    /// Ends the process (nothing if it has ended): the first reason stays.
    fn end(&self, why: End) {
        let tree = {
            let mut st = lock(&self.state);
            if st.end.is_none() {
                st.end = Some(why);
            }
            st.to = None;
            st.ready.clear();
            st.wishes.clear();
            st.tree.take()
        };
        self.changed.notify_all();
        if let Some(t) = tree {
            lock(&t).kill();
        }
    }

    fn listen(&self, asks: Receiver<(Ask, Vec<u8>)>) {
        if lock(&self.state).end.is_some() {
            return;
        }
        let (mut child, tree) = match start(&self.clip.bridge) {
            Ok(c) => c,
            Err(e) => return self.end(End::Refused(e.to_string())),
        };
        let tree = Arc::new(Mutex::new(tree));
        {
            let mut st = lock(&self.state);
            st.pid = Some(child.id());
            if st.end.is_none() {
                st.tree = Some(tree.clone());
            }
        }
        // (Ended while it started: its tree is killed below, by being dropped.)
        if let Some(mut to) = child.stdin.take() {
            let _ = std::thread::Builder::new().name("splice-bridge-asks".into()).spawn(move || {
                for (ask, body) in asks {
                    if wire::write(&mut to, &ask, &body).is_err() {
                        break;
                    }
                }
            });
        }
        if let Some(e) = child.stderr.take() {
            let _ = std::thread::Builder::new().name("splice-bridge-err".into()).spawn(move || drain_tail(e));
        }
        let why = match child.stdout.take() {
            Some(out) if lock(&self.state).end.is_none() => {
                self.answers(&mut std::io::BufReader::with_capacity(1 << 16, out))
            }
            _ => End::Unused,
        };
        self.end(why);
        lock(&tree).kill();
        let _ = child.wait();
    }

    /// Takes answers until the process ends or says something it must not.
    fn answers(&self, out: &mut impl std::io::Read) -> End {
        loop {
            let room = |a: &Answer| match a {
                Answer::Frame { id, index, width, height, .. } => {
                    let st = lock(&self.state);
                    let asked = st.waiting.iter().find(|w| w.id == *id).filter(|w| w.shot.index == *index);
                    let ok = match (&st.open, asked) {
                        (Some((clip, _)), Some(w)) => fits(clip, w.shot.scale, *width, *height),
                        _ => false,
                    };
                    if ok { u64::from(*width) * u64::from(*height) * 8 } else { 0 }
                }
                _ => 0,
            };
            let (answer, body) = match wire::read::<Answer>(out, room) {
                Ok(Some(a)) => a,
                Ok(None) => return End::Crash("Blackmagic's library stopped working while it read this clip.".into()),
                Err(e) if e.kind() == std::io::ErrorKind::InvalidData => {
                    return End::Crash(format!("{LABEL} gave an answer Splice cannot use ({e})."));
                }
                Err(_) => return End::Crash("Blackmagic's library stopped working in the middle of an answer.".into()),
            };
            let mut st = lock(&self.state);
            st.heard = Instant::now();
            match answer {
                Answer::Ready { protocol, .. } if protocol != PROTOCOL => {
                    return End::Refused(other_protocol(protocol));
                }
                Answer::Ready { library, .. } => st.library = Some(tidy(library)),
                Answer::Clip { id: 1, clip } if st.open.is_none() => {
                    let Some(library) = st.library.clone() else {
                        return End::Crash(format!("{LABEL} opened a clip before it was ready."));
                    };
                    match checked(clip) {
                        Some(clip) => st.open = Some((clip, library)),
                        None => {
                            return End::Refused("The clip says nothing usable about its size, rate or length.".into());
                        }
                    }
                    st.pump();
                }
                Answer::Frame { id, index, width, height, unapplied } => {
                    let at = st.waiting.iter().position(|w| w.id == id);
                    let whole = u64::from(width) * u64::from(height) * 8 == body.len() as u64;
                    // (An empty body also fails here: `room` had none for a wrong size or number.)
                    let Some(at) = at.filter(|&a| st.waiting[a].shot.index == index && whole && !body.is_empty())
                    else {
                        return End::Crash(format!("{LABEL} gave a picture that was not asked for."));
                    };
                    let shot = st.waiting.swap_remove(at).shot;
                    let unapplied = KEYS.iter().copied().filter(|k| unapplied.iter().any(|u| u == k)).collect();
                    st.finish(shot, Ok(Picture { width, height, rgba: body, unapplied }));
                    st.pump();
                }
                Answer::Error { id, why } => {
                    let why = plain(&why);
                    match st.waiting.iter().position(|w| w.id == id) {
                        Some(at) => {
                            let shot = st.waiting.swap_remove(at).shot;
                            st.finish(shot, Err(Error::Decoder(why)));
                            st.pump();
                        }
                        // The library is refused (0), or the clip (1).
                        None if id < 2 => return End::Refused(why),
                        None => return End::Crash(format!("{LABEL} answered what was not asked.")),
                    }
                }
                Answer::Clip { .. } => return End::Crash(format!("{LABEL} opened a clip that was not asked for.")),
            }
            drop(st);
            self.changed.notify_all();
        }
    }

    /// Waits until `done` gives something, the process ends (`Err(Ok(..))`), says nothing for
    /// `silence`, or the caller cancels.
    fn wait<T>(
        &self,
        silence: Duration,
        start: Duration,
        cancel: &AtomicBool,
        mut done: impl FnMut(&mut State) -> Option<T>,
    ) -> std::result::Result<T, Option<End>> {
        let mut st = lock(&self.state);
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Err(None);
            }
            if let Some(e) = &st.end {
                return Err(Some(e.clone()));
            }
            if let Some(t) = done(&mut st) {
                return Ok(t);
            }
            let limit = if st.open.is_some() { silence } else { start };
            if st.heard.elapsed() > limit {
                let words =
                    format!("Blackmagic's library did not answer for {} s and was stopped.", limit.as_secs_f32());
                let e = End::Hung(words);
                drop(st);
                self.end(e.clone());
                return Err(Some(e));
            }
            st = self.changed.wait_timeout(st, Duration::from_millis(20)).unwrap_or_else(PoisonError::into_inner).0;
        }
    }
}

const KEYS: [&str; 7] = ["iso", "exposure", "kelvin", "tint", "colorSpace", "gamma", "highlightRecovery"];

fn other_protocol(theirs: u32) -> String {
    format!(
        "The splice-braw program beside Splice is of another version (it speaks {theirs}, Splice {PROTOCOL}): install Splice again."
    )
}

fn tidy(l: LibraryInfo) -> LibraryInfo {
    LibraryInfo { version: plain(&l.version), interface: plain(&l.interface) }
}

/// What a clip says about itself, if it can be so.
fn checked(c: ClipInfo) -> Option<ClipInfo> {
    let sides = (16..=MAX_SIDE).contains(&c.width) && (16..=MAX_SIDE).contains(&c.height);
    let rest = (1..=1 << 32).contains(&c.frames) && (0.5..=2000.0).contains(&c.rate);
    let words = |t: Option<String>| t.map(|t| plain(&t)).filter(|t| !t.is_empty());
    (sides && rest).then(|| ClipInfo {
        timecode: words(c.timecode),
        camera: words(c.camera),
        iso: c.iso.filter(|v| (1..=1_000_000).contains(v)),
        kelvin: c.kelvin.filter(|v| (1000..=50_000).contains(v)),
        tint: c.tint.filter(|v| (-1000..=1000).contains(v)),
        exposure: c.exposure.filter(|v| (-20.0..=20.0).contains(v)),
        ..c
    })
}

// ---------------------------------------------------------------------------------------------
// The pool
// ---------------------------------------------------------------------------------------------

/// What went wrong with a clip lately.
#[derive(Default)]
struct Trouble {
    crashes: Vec<Instant>,
    suspects: HashSet<u64>,
    until: Option<(Instant, String)>,
}

struct Inner {
    limits: Limits,
    sessions: HashMap<Clip, Arc<Session>>,
    trouble: HashMap<Clip, Trouble>,
    tending: bool,
}

/// The bridge processes of this Splice.
pub struct Pool {
    inner: Arc<Mutex<Inner>>,
}

/// Keeps a process from being ended as unused.
struct Busy(Arc<Session>);

impl Drop for Busy {
    fn drop(&mut self) {
        let mut st = lock(&self.0.state);
        st.users -= 1;
        st.used = Instant::now();
    }
}

/// The pool everything in this process shares.
pub fn pool() -> &'static Pool {
    static POOL: OnceLock<Pool> = OnceLock::new();
    POOL.get_or_init(|| Pool::new(Limits::default()))
}

impl Pool {
    pub fn new(limits: Limits) -> Pool {
        let inner = Inner { limits, sessions: HashMap::new(), trouble: HashMap::new(), tending: false };
        Pool { inner: Arc::new(Mutex::new(inner)) }
    }

    /// Changes the limits from now on (tests, which do not wait for a minute).
    pub fn set_limits(&self, limits: Limits) {
        lock(&self.inner).limits = limits;
    }

    /// The running processes: their numbers, and the clips they have open.
    pub fn running(&self) -> Vec<(u32, PathBuf)> {
        let inner = lock(&self.inner);
        inner
            .sessions
            .values()
            .filter_map(|s| {
                let st = lock(&s.state);
                st.pid.filter(|_| st.end.is_none()).map(|p| (p, s.clip.path.clone()))
            })
            .collect()
    }

    /// Ends every process now.
    pub fn end_all(&self) {
        let all: Vec<_> = lock(&self.inner).sessions.drain().map(|(_, s)| s).collect();
        for s in all {
            s.end(End::Unused);
        }
    }

    /// What a clip says about itself, and the library that read it.
    pub fn info(&self, clip: &Clip, cancel: &AtomicBool) -> Result<(ClipInfo, LibraryInfo)> {
        self.with(clip, false, cancel, None, |_, st| st.open.clone().map(Ok))
    }

    /// A picture. `ahead` are the frames wanted next, nearest first: they are asked for meanwhile.
    /// `export`: waits longer, and tries again where the monitor would pause.
    pub fn frame(&self, clip: &Clip, shot: &Shot, ahead: &[u64], export: bool, cancel: &AtomicBool) -> Result<Picture> {
        let mut told = false;
        self.with(clip, export, cancel, Some(shot.index), |fresh, st| {
            if fresh {
                told = false;
            }
            let (info, _) = st.open.as_ref()?;
            if shot.index >= info.frames {
                return Some(Err(Error::Decoder(format!("The clip has no frame {}.", shot.index))));
            }
            if !st.known(shot) && st.waiting.len() < MOST_WAITING {
                st.ask(shot.clone());
            }
            if !std::mem::replace(&mut told, true) {
                wish(st, shot, ahead);
                st.pump();
            }
            let at = st.ready.iter().position(|(s, _)| s == shot)?;
            // A picture is the caller's now (it is large); why there is none stays known here.
            match &st.ready[at].1 {
                Err(e) => Some(Err(e.clone())),
                Ok(_) => st.ready.remove(at).map(|(_, p)| p),
            }
        })
    }

    /// Opens a clip and asks for frames of it without waiting for either.
    pub fn prefetch(&self, clip: &Clip, shot: &Shot, ahead: &[u64]) {
        if let Ok(Some(s)) = self.session(clip, false) {
            let mut st = lock(&s.0.state);
            wish(&mut st, shot, ahead);
            st.wishes.push_front(shot.clone());
            st.pump();
        }
    }

    /// Runs `done` on the clip's process until it gives an answer. A process that goes down on the
    /// way is replaced once. `done` is told when it sees a process for the first time.
    fn with<T>(
        &self,
        clip: &Clip,
        export: bool,
        cancel: &AtomicBool,
        wanted: Option<u64>,
        mut done: impl FnMut(bool, &mut State) -> Option<Result<T>>,
    ) -> Result<T> {
        let limits = lock(&self.inner).limits;
        let silence = if export { limits.export_silence } else { limits.silence };
        let since = Instant::now();
        let mut again = false;
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Err(Error::Cancelled);
            }
            // The pause is for the next picture: a process that went down under this one is
            // replaced at once, once.
            let Some(s) = self.session(clip, export || again)? else {
                if since.elapsed() > silence {
                    return Err(Error::Decoder("Too many Blackmagic RAW clips are being read at once.".into()));
                }
                std::thread::sleep(Duration::from_millis(20));
                continue;
            };
            let mut fresh = true;
            match s.0.wait(silence, limits.start, cancel, |st| done(std::mem::take(&mut fresh), st)) {
                Ok(r) => return r,
                Err(None) => return Err(Error::Cancelled),
                Err(Some(End::Unused)) => {}
                Err(Some(End::Crash(why))) => {
                    if std::mem::replace(&mut again, true) {
                        let at = wanted.map(|n| format!(" (frame {n})")).unwrap_or_default();
                        return Err(Error::Decoder(format!("{}{at}", why.trim_end_matches('.'))));
                    }
                }
                Err(Some(End::Hung(why) | End::Refused(why))) => return Err(Error::Decoder(why)),
            }
        }
    }

    /// The clip's process, started if there is none; `None`: every process allowed is at work.
    fn session(&self, clip: &Clip, insist: bool) -> Result<Option<Busy>> {
        let mut gone: Vec<Arc<Session>> = Vec::new();
        let (busy, asks) = {
            let mut inner = lock(&self.inner);
            let inner = &mut *inner;
            if let Some(s) = inner.sessions.get(clip) {
                let mut st = lock(&s.state);
                if st.end.is_none() {
                    st.users += 1;
                    st.used = Instant::now();
                    return Ok(Some(Busy(s.clone())));
                }
                drop(st);
                if let Some(s) = inner.sessions.remove(clip) {
                    inner.note(&s);
                }
            }
            if let Some(t) = inner.trouble.get(clip)
                && let Some((until, why)) = &t.until
                && !insist
                && Instant::now() < *until
            {
                return Err(Error::Decoder(why.clone()));
            }
            // The clip as it was before it changed, then those unused longest, make room.
            let mut idle: Vec<(bool, Instant, Clip)> = inner
                .sessions
                .iter()
                .filter_map(|(c, s)| {
                    let st = lock(&s.state);
                    (st.users == 0).then(|| (c.path != clip.path || c.bridge != clip.bridge, st.used, c.clone()))
                })
                .collect();
            idle.sort_by_key(|(other, used, _)| (*other, *used));
            for (other, _, c) in idle {
                if other && inner.sessions.len() < inner.limits.processes.max(1) {
                    break;
                }
                gone.extend(inner.sessions.remove(&c));
            }
            if inner.sessions.len() >= inner.limits.processes.max(1) {
                (None, None)
            } else {
                let suspects = inner.trouble.get(clip).map(|t| t.suspects.clone()).unwrap_or_default();
                let (s, asks) = Session::new(clip.clone(), suspects);
                lock(&s.state).users = 1;
                inner.sessions.insert(clip.clone(), s.clone());
                if !std::mem::replace(&mut inner.tending, true) {
                    tend(Arc::downgrade(&self.inner));
                }
                (Some(Busy(s)), Some(asks))
            }
        };
        for s in gone {
            s.end(End::Unused);
        }
        if let (Some(b), Some(asks)) = (&busy, asks) {
            b.0.run(asks);
        }
        Ok(busy)
    }
}

/// What to ask for next: `ahead`, as many as are kept beside the one shown.
fn wish(st: &mut State, shot: &Shot, ahead: &[u64]) {
    let most = st.open.as_ref().map_or(2, |(c, _)| kept(c, shot.scale)) - 1;
    st.wishes =
        ahead.iter().filter(|&&n| n != shot.index).take(most).map(|&index| Shot { index, ..shot.clone() }).collect();
}

impl Inner {
    /// Remembers why a process of a clip ended.
    fn note(&mut self, s: &Session) {
        let st = lock(&s.state);
        let now = Instant::now();
        let end = st.end.clone();
        if matches!(end, None | Some(End::Unused)) {
            return;
        }
        self.trouble.retain(|_, t| {
            t.crashes.iter().any(|c| c.elapsed() < CRASH_WINDOW) || t.until.as_ref().is_some_and(|(u, _)| *u > now)
        });
        let t = self.trouble.entry(s.clip.clone()).or_default();
        t.crashes.retain(|c| now.duration_since(*c) < CRASH_WINDOW);
        t.suspects.extend(st.waiting.iter().map(|w| w.shot.index));
        match end {
            Some(End::Crash(why)) => {
                t.crashes.push(now);
                if t.crashes.len() >= CRASHES {
                    t.until = Some((now + self.limits.pause, why));
                }
            }
            Some(End::Hung(why) | End::Refused(why)) => t.until = Some((now + self.limits.pause, why)),
            _ => {}
        }
    }
}

/// Ends what is unused, on a thread that lives as long as there are processes.
fn tend(pool: Weak<Mutex<Inner>>) {
    let tending = pool.clone();
    let started = std::thread::Builder::new().name("splice-bridge-pool".into()).spawn(move || {
        loop {
            let Some(p) = pool.upgrade() else { return };
            let mut gone = Vec::new();
            let nap = {
                let mut inner = lock(&p);
                let idle = inner.limits.idle;
                gone.extend(inner.sessions.extract_if(|_, s| {
                    let st = lock(&s.state);
                    st.users == 0 && st.used.elapsed() > idle
                }));
                if inner.sessions.is_empty() {
                    inner.tending = false;
                }
                (idle / 4).clamp(Duration::from_millis(20), Duration::from_secs(1))
            };
            let last = !lock(&p).tending;
            for (_, s) in gone {
                s.end(End::Unused);
            }
            drop(p);
            if last {
                return;
            }
            std::thread::sleep(nap);
        }
    });
    if started.is_err()
        && let Some(p) = tending.upgrade()
    {
        lock(&p).tending = false;
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        self.end_all();
    }
}

// ---------------------------------------------------------------------------------------------
// Finding the program and the library
// ---------------------------------------------------------------------------------------------

/// Names the bridge program to use (an absolute path) instead of the one beside Splice: for tests
/// and for working on it.
pub const PROGRAM_ENV: &str = "SPLICE_BRAW_BRIDGE";

/// The bridge program: beside this one.
pub fn program() -> Option<PathBuf> {
    let named = std::env::var_os(PROGRAM_ENV).map(PathBuf::from).filter(|p| p.is_absolute());
    let own =
        || Some(std::env::current_exe().ok()?.parent()?.join(format!("splice-braw{}", std::env::consts::EXE_SUFFIX)));
    named.or_else(own).filter(|p| p.is_file())
}

/// Where Blackmagic's installers put the library: their own folders, which take an administrator to
/// write to. Never the current folder, a clip's, or `PATH`.
pub fn known_libraries() -> Vec<PathBuf> {
    if cfg!(windows) {
        let mut roots: Vec<PathBuf> = ["ProgramW6432", "ProgramFiles", "ProgramFiles(x86)"]
            .iter()
            .filter_map(std::env::var_os)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .collect();
        roots.extend([PathBuf::from(r"C:\Program Files"), PathBuf::from(r"C:\Program Files (x86)")]);
        let mut out: Vec<PathBuf> = Vec::new();
        for root in roots {
            let vendor = root.join("Blackmagic Design");
            for folder in [
                r"Blackmagic RAW\Blackmagic RAW Player\BlackmagicRawAPI",
                r"Blackmagic RAW\Blackmagic RAW Speed Test\BlackmagicRawAPI",
                r"Blackmagic RAW\Blackmagic RAW SDK\Win\Libraries",
                r"Blackmagic RAW",
                r"DaVinci Resolve",
            ] {
                let p = vendor.join(folder).join("BlackmagicRawAPI.dll");
                if !out.contains(&p) {
                    out.push(p);
                }
            }
        }
        return out;
    }
    if !cfg!(target_os = "linux") {
        return Vec::new();
    }
    let mut out = Vec::new();
    for root in ["/usr/lib64/blackmagic", "/usr/lib/blackmagic"] {
        for folder in [
            "BlackmagicRAWPlayer/BlackmagicRawAPI",
            "BlackmagicRAWSpeedTest/BlackmagicRawAPI",
            "BlackmagicRAWSDK/Linux/Libraries",
        ] {
            out.push(Path::new(root).join(folder));
        }
    }
    out.extend(
        ["/opt/resolve/libs", "/opt/resolve/BlackmagicRAWPlayer/BlackmagicRawAPI", "/usr/local/lib"].map(PathBuf::from),
    );
    out.iter().map(|d| d.join("libBlackmagicRawAPI.so")).collect()
}

/// Whether Splice can use a library: starts the bridge with it, once per version of either file.
pub fn hello(bridge: &Bridge) -> std::result::Result<LibraryInfo, String> {
    type Key = (Bridge, Option<crate::sequence::Stamp>, Option<crate::sequence::Stamp>);
    type Known = HashMap<Key, (Instant, std::result::Result<LibraryInfo, String>)>;
    static KNOWN: Mutex<Option<Known>> = Mutex::new(None);
    let key = (bridge.clone(), crate::sequence::stamp(&bridge.program), crate::sequence::stamp(&bridge.library));
    // (Held while it is asked: a second caller waits for the same answer.)
    let mut known = lock(&KNOWN);
    let known = known.get_or_insert_default();
    if let Some((at, r)) = known.get(&key)
        && (r.is_ok() || at.elapsed() < Duration::from_secs(60))
    {
        return r.clone();
    }
    let r = ask_hello(bridge);
    if known.len() >= 64 {
        known.clear();
    }
    known.insert(key, (Instant::now(), r.clone()));
    r
}

fn ask_hello(bridge: &Bridge) -> std::result::Result<LibraryInfo, String> {
    let (mut child, tree) = start(bridge).map_err(|e| e.to_string())?;
    let (tx, rx) = channel();
    let out = child.stdout.take();
    // (Its input stays open, held by `child`, until it has answered.)
    let _ = std::thread::Builder::new().name("splice-bridge-hello".into()).spawn(move || {
        if let Some(mut out) = out {
            let _ = tx.send(wire::read::<Answer>(&mut out, |_| 0));
        }
    });
    if let Some(e) = child.stderr.take() {
        let _ = std::thread::Builder::new().name("splice-bridge-err".into()).spawn(move || drain_tail(e));
    }
    let answer = rx.recv_timeout(Limits::default().start);
    tree.kill();
    let _ = child.wait();
    match answer {
        Ok(Ok(Some((Answer::Ready { protocol: PROTOCOL, library }, _)))) => Ok(tidy(library)),
        Ok(Ok(Some((Answer::Ready { protocol, .. }, _)))) => Err(other_protocol(protocol)),
        Ok(Ok(Some((Answer::Error { why, .. }, _)))) => Err(plain(&why)),
        Ok(_) => Err("Blackmagic's library stopped working as soon as it was loaded.".into()),
        Err(_) => Err("Blackmagic's library did not finish loading and was stopped.".into()),
    }
}

/// What was found for Blackmagic RAW without anybody setting anything.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Found {
    /// Program and library, when they work together.
    pub bridge: Option<Bridge>,
    pub info: Option<LibraryInfo>,
    /// A library that is there, used or not.
    pub library: Option<PathBuf>,
    /// Why there is none to use, though there is a library.
    pub why: Option<String>,
}

/// Looks for a library Splice can use: `named` alone (one the user chose), else the first of the
/// known places' that works.
pub fn find(named: Option<&Path>) -> Found {
    let places = named.map_or_else(known_libraries, |n| vec![n.to_path_buf()]);
    let there: Vec<PathBuf> = places.into_iter().filter(|p| p.is_file()).collect();
    let mut found = Found { library: there.first().cloned(), ..Found::default() };
    if there.is_empty() {
        return found;
    }
    let Some(program) = program() else {
        found.why =
            Some("The splice-braw program, which belongs beside Splice, is missing: install Splice again.".into());
        return found;
    };
    for library in there {
        let bridge = Bridge { program: program.clone(), library: library.clone() };
        match hello(&bridge) {
            Ok(info) => return Found { bridge: Some(bridge), info: Some(info), library: Some(library), why: None },
            Err(why) => found.why = found.why.or(Some(why)),
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rates_become_the_fractions_they_stand_for() {
        for (r, want) in [
            (24.0, (24, 1)),
            (23.976, (24000, 1001)),
            (23.98, (24000, 1001)),
            (29.97, (30000, 1001)),
            (59.940_06, (60000, 1001)),
            (119.88, (120_000, 1001)),
            (60.0, (60, 1)),
            (12.5, (12500, 1000)),
        ] {
            assert_eq!(fraction(r), want, "{r}");
        }
    }

    #[test]
    fn a_library_is_looked_for_only_where_an_installer_puts_it() {
        let all = known_libraries();
        if cfg!(any(windows, target_os = "linux")) {
            assert!(all.len() >= 8);
        }
        for p in all {
            assert!(p.is_absolute(), "{p:?}");
            assert!(
                p.components().all(|c| !matches!(c, std::path::Component::ParentDir | std::path::Component::CurDir))
            );
        }
    }

    #[test]
    fn as_many_pictures_at_once_as_there_is_room_for() {
        let c = |width, height| ClipInfo { width, height, ..ClipInfo::default() };
        assert_eq!((at_once(&c(1920, 1080), 1), kept(&c(1920, 1080), 1)), (4, 12));
        assert_eq!((at_once(&c(3840, 2160), 1), kept(&c(3840, 2160), 1)), (4, 6));
        assert_eq!((at_once(&c(6144, 3456), 1), kept(&c(6144, 3456), 1)), (2, 2));
        assert_eq!((at_once(&c(6144, 3456), 2), kept(&c(6144, 3456), 2)), (4, 9));
        assert_eq!((at_once(&c(16384, 16384), 1), kept(&c(16384, 16384), 1)), (1, 2));
    }
}
