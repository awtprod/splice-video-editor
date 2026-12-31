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
//!   many as fit [`HELD_BYTES`], which the clips at work share, and none is held a moment after the
//!   last was asked for ([`REST`]). No more is asked for than is kept: a picture is developed once.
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
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::time::{Duration, Instant, SystemTime};

use crate::vendor::{ProcessTree, drain_tail, spawn_contained};
use crate::{Error, Result};
use wire::{Answer, Ask, ClipInfo, LibraryInfo, Look, MAX_SIDE, PROTOCOL, Spare, fits, plain, release_number, scaled};

/// The pictures being developed or ready, in bytes, that the clips at work share equally. It is no
/// limit for all of them together: a clip always gets the picture it is asked for and the next one,
/// one after the other, however large they are (170 MB each at 6K).
pub const HELD_BYTES: u64 = 384 << 20;
/// A clip asked for nothing for this long holds no pictures any more ([`Limits::rest`]).
pub const REST: Duration = Duration::from_secs(2);
/// Where the pictures are shown or exported slower than that, it holds them for longer, up to this.
const LONG_REST: Duration = Duration::from_secs(10);
/// Pictures developed at once and finished ones kept, for one clip, however small they are.
const MOST_AT_ONCE: u64 = 4;
const MOST_READY: usize = 12;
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
    /// A clip nobody asked anything of for this long lets go of its pictures ([`rest_after`]).
    pub rest: Duration,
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
            rest: REST,
            start: Duration::from_secs(30),
            silence: Duration::from_secs(15),
            export_silence: Duration::from_secs(60),
            pause: Duration::from_secs(10),
        }
    }
}

/// The memory of the pictures that have been drawn ([`Picture::done`]).
static SPARE: Spare = Spare::new(4);

impl Picture {
    /// Gives back the memory of a picture nobody needs any more, for the next ones.
    pub fn done(rgba: Vec<u8>) {
        SPARE.give(rgba);
    }

    /// The bytes kept for the next ones: none a moment after no clip is at work any more.
    pub fn spare() -> usize {
        SPARE.held()
    }
}

/// How many clips are at work, which is what the memory is divided by.
#[derive(Debug, Default)]
struct Share {
    at_work: AtomicU64,
    /// The pictures libraries were asked for, and the processes started for clips, so far.
    asked: AtomicU64,
    started: AtomicU64,
}

impl Share {
    fn bytes(&self) -> u64 {
        HELD_BYTES / self.at_work.load(Ordering::Relaxed).max(1)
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
    /// The frames wanted next, nearest first, and the pictures somebody is waiting for: what has to
    /// go for want of room is something else, if there is anything else.
    next_wanted: Vec<u64>,
    calls: Vec<Shot>,
    /// Counted in `share`.
    at_work: bool,
    share: Arc<Share>,
    /// Frames a process of this clip went down with: only asked for when really wanted.
    suspects: HashSet<u64>,
    next: u64,
    /// The last answer, or the first question after a quiet time.
    heard: Instant,
    used: Instant,
    /// How long nobody asked anything between two questions, lately.
    gap: Duration,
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
        self.share.asked.fetch_add(1, Ordering::Relaxed);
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
            let (share, one) = (self.share.bytes(), frame_bytes(clip, shot.scale));
            let on_its_way: u64 = self.waiting.iter().map(|w| frame_bytes(clip, w.shot.scale)).sum();
            if self.waiting.len() >= at_once(clip, shot.scale, share) {
                return;
            }
            let (ready, held) = self.held();
            let full = ready >= MOST_READY || held + on_its_way + one > share;
            if full && ready + self.waiting.len() > 0 {
                // Room is made of what nobody wants any more, never of what is wanted sooner.
                if self.let_go(false) {
                    continue;
                }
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
        self.ready.push_back((shot, done));
        self.trim();
    }

    /// The finished pictures: how many, and how many bytes.
    fn held(&self) -> (usize, u64) {
        self.held_but(|_| false)
    }

    fn held_but(&self, not: impl Fn(&Shot) -> bool) -> (usize, u64) {
        self.ready
            .iter()
            .filter(|(s, _)| !not(s))
            .filter_map(|(_, p)| p.as_ref().ok())
            .fold((0, 0), |(n, b), p| (n + 1, b + p.rgba.len() as u64))
    }

    /// Lets go of finished pictures until they fit: first those nobody asked for lately, the oldest
    /// first, then the one wanted last. What a caller is waiting for stays, and does not count: it is
    /// about to go.
    fn trim(&mut self) {
        let room = self.share.bytes();
        loop {
            let (n, bytes) = self.held_but(|s| self.calls.contains(s));
            if n <= 1 || (bytes <= room && n <= MOST_READY) {
                break;
            }
            if !self.let_go(true) {
                break;
            }
        }
        // (Reasons are small, but not for ever.)
        while self.ready.len() > 64 {
            self.ready.pop_front();
        }
    }

    /// Lets go of one finished picture: the oldest nobody asked for lately, or (`even_wanted`) the
    /// one wanted last. False: there is none.
    fn let_go(&mut self, even_wanted: bool) -> bool {
        let free = |(s, p): &(Shot, Finished)| p.is_ok() && !self.calls.contains(s);
        let after = |s: &Shot| self.next_wanted.iter().position(|k| *k == s.index);
        let unwanted = self.ready.iter().position(|r| free(r) && after(&r.0).is_none());
        let last = || {
            let all = self.ready.iter().enumerate().filter(|(_, r)| free(r));
            all.max_by_key(|(_, r)| after(&r.0)).map(|(i, _)| i).filter(|_| even_wanted)
        };
        let Some((_, Ok(p))) = unwanted.or_else(last).and_then(|i| self.ready.remove(i)) else { return false };
        Picture::done(p.rgba);
        true
    }

    fn work(&mut self) {
        if self.end.is_none() && !std::mem::replace(&mut self.at_work, true) {
            self.share.at_work.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Lets go of every picture: nobody is asking.
    fn rest(&mut self) {
        if std::mem::take(&mut self.at_work) {
            self.share.at_work.fetch_sub(1, Ordering::Relaxed);
        }
        self.wishes.clear();
        self.next_wanted.clear();
        self.ready.retain(|(_, p)| p.is_err());
    }
}

fn frame_bytes(clip: &ClipInfo, scale: u32) -> u64 {
    (u64::from(scaled(clip.width, scale)) * u64::from(scaled(clip.height, scale)) * 8).max(1)
}

/// How many pictures of this size are developed at once in a share of the memory.
fn at_once(clip: &ClipInfo, scale: u32, share: u64) -> usize {
    (share / frame_bytes(clip, scale)).clamp(1, MOST_AT_ONCE) as usize
}

struct Session {
    clip: Clip,
    state: Mutex<State>,
    changed: Condvar,
}

const LABEL: &str = "the Blackmagic RAW bridge";

/// A library as its file is now.
type LibraryNow = (PathBuf, Option<crate::sequence::Stamp>);

/// The libraries that said nothing to the bridge's question ([`LibraryInfo::silent`]): it does not
/// wait for their answer again.
static SILENT: Mutex<Vec<LibraryNow>> = Mutex::new(Vec::new());

fn library_now(b: &Bridge) -> LibraryNow {
    (b.library.clone(), crate::sequence::stamp(&b.library))
}

fn note_silent(b: &Bridge, l: &LibraryInfo) {
    let (mut known, now) = (lock(&SILENT), library_now(b));
    if l.silent && !known.contains(&now) {
        known.truncate(63);
        known.insert(0, now);
    }
}

/// Starts a bridge program with its library, contained, its three streams ours.
fn start(bridge: &Bridge) -> Result<(std::process::Child, ProcessTree)> {
    let mut cmd = Command::new(&bridge.program);
    cmd.arg("--library").arg(&bridge.library);
    if lock(&SILENT).contains(&library_now(bridge)) {
        cmd.arg("--silent");
    }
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
    fn new(clip: Clip, suspects: HashSet<u64>, share: Arc<Share>) -> (Arc<Session>, Receiver<(Ask, Vec<u8>)>) {
        let (to, asks) = channel();
        let now = Instant::now();
        let _ = to.send((Ask::Open { id: 1 }, wire::path_bytes(&clip.path)));
        let state = State {
            open: None,
            library: None,
            waiting: Vec::new(),
            ready: VecDeque::new(),
            wishes: VecDeque::new(),
            next_wanted: Vec::new(),
            calls: Vec::new(),
            at_work: false,
            share,
            suspects,
            next: 2,
            heard: now,
            used: now,
            gap: Duration::ZERO,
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
            st.rest();
            st.ready.clear();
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
            let (answer, body) = match wire::read_with::<Answer>(out, room, |n| SPARE.take(n)) {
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
                Answer::Ready { library, .. } => {
                    note_silent(&self.clip.bridge, &library);
                    st.library = Some(tidy(library));
                }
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
                Answer::Dropped { id } => {
                    let Some(at) = st.waiting.iter().position(|w| w.id == id) else {
                        return End::Crash(format!("{LABEL} answered what was not asked."));
                    };
                    let shot = st.waiting.swap_remove(at).shot;
                    let index = shot.index;
                    st.finish(shot, Err(Error::Dropped(index)));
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

/// What a library may answer that it did not take: [`crate::RawSettings`]'s names, and the switching
/// off of what else would change the picture's colours.
const KEYS: [&str; 9] =
    ["iso", "exposure", "kelvin", "tint", "colorSpace", "gamma", "highlightRecovery", "clipLut", "gamutCompression"];

fn other_protocol(theirs: u32) -> String {
    format!(
        "The splice-braw program beside Splice is of another version (it speaks {theirs}, Splice {PROTOCOL}): install Splice again."
    )
}

fn tidy(l: LibraryInfo) -> LibraryInfo {
    LibraryInfo { version: plain(&l.version), interface: plain(&l.interface), ..l }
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
    share: Arc<Share>,
    tending: bool,
    /// Set by the next [`Pool::end_all`], and then another takes its place.
    over: Arc<AtomicBool>,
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
        let (sessions, trouble) = (HashMap::new(), HashMap::new());
        let inner = Inner { limits, sessions, trouble, share: Arc::default(), tending: false, over: Arc::default() };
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

    /// The bytes of pictures all clips hold now.
    pub fn held(&self) -> u64 {
        lock(&self.inner).sessions.values().map(|s| lock(&s.state).held().1).sum()
    }

    /// How many pictures libraries were asked for so far.
    pub fn asked(&self) -> u64 {
        lock(&self.inner).share.asked.load(Ordering::Relaxed)
    }

    /// How many processes were started for clips so far.
    pub fn started(&self) -> u64 {
        lock(&self.inner).share.started.load(Ordering::Relaxed)
    }

    /// Ends every process now (the project was closed): no clip is open any more. A picture a monitor
    /// waits for, and what was asked with [`Pool::until_ended`], is given up ([`Error::Cancelled`]);
    /// an export goes on with a new process, also one that is only opening its clips.
    pub fn end_all(&self) {
        let all: Vec<_> = {
            let mut inner = lock(&self.inner);
            // (With the lock held: `session` starts nothing afterwards for what was asked before.)
            std::mem::take(&mut inner.over).store(true, Ordering::Relaxed);
            inner.sessions.drain().map(|(_, s)| s).collect()
        };
        for s in all {
            s.end(End::Unused);
        }
        SPARE.clear();
    }

    /// Becomes true when [`Pool::end_all`] is called next: what is done for the project that is open
    /// now takes it at its start and passes it on as `cancel`, and so opens nothing after the project
    /// was closed, however long it took to get there.
    pub fn until_ended(&self) -> Arc<AtomicBool> {
        lock(&self.inner).over.clone()
    }

    /// Ends the process of a clip nobody else is using now: who reads many clips one after another
    /// (thumbnails, proxies) leaves none behind.
    pub fn end(&self, clip: &Clip) {
        let gone = {
            let mut inner = lock(&self.inner);
            let unused = inner.sessions.get(clip).is_some_and(|s| lock(&s.state).users == 0);
            unused.then(|| inner.sessions.remove(clip)).flatten()
        };
        if let Some(s) = gone {
            s.end(End::Unused);
        }
    }

    /// What a clip says about itself, and the library that read it. For the project that is open,
    /// `cancel` is [`Pool::until_ended`]; an export's goes on when that is closed.
    pub fn info(&self, clip: &Clip, cancel: &AtomicBool) -> Result<(ClipInfo, LibraryInfo)> {
        self.with(clip, false, cancel, None, |_, st| st.open.clone().map(Ok))
    }

    /// A picture. `ahead` are the frames wanted next, nearest first: they are asked for meanwhile.
    /// `export`: waits longer, and tries again where the monitor would pause.
    pub fn frame(&self, clip: &Clip, shot: &Shot, ahead: &[u64], export: bool, cancel: &AtomicBool) -> Result<Picture> {
        let mut told = false;
        self.with(clip, export, cancel, Some(shot), |fresh, st| {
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
                st.work();
                st.calls.push(shot.clone());
                wish(st, shot, ahead);
                st.trim();
                st.pump();
            }
            let at = st.ready.iter().position(|(s, _)| s == shot)?;
            // A picture is the caller's now (it is large); why there is none stays known here.
            let taken = match &st.ready[at].1 {
                Err(e) => Some(Err(e.clone())),
                Ok(_) => st.ready.remove(at).map(|(_, p)| p),
            };
            st.pump();
            taken
        })
    }

    /// Opens a clip and asks for frames of it without waiting for either.
    pub fn prefetch(&self, clip: &Clip, shot: &Shot, ahead: &[u64], cancel: &AtomicBool) {
        if let Ok(Some(s)) = self.session(clip, false, &[cancel]) {
            let mut st = lock(&s.0.state);
            st.work();
            wish(&mut st, shot, ahead);
            st.next_wanted.insert(0, shot.index);
            st.wishes.push_front(shot.clone());
            st.trim();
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
        wanted: Option<&Shot>,
        mut done: impl FnMut(bool, &mut State) -> Option<Result<T>>,
    ) -> Result<T> {
        let (limits, over) = {
            let inner = lock(&self.inner);
            (inner.limits, inner.over.clone())
        };
        // (A clip's own answers are asked for by exports too: who asks for a project gives `cancel`.)
        let stops: &[&AtomicBool] = if export || wanted.is_none() { &[cancel] } else { &[cancel, &over] };
        let silence = if export { limits.export_silence } else { limits.silence };
        let since = Instant::now();
        let mut again = false;
        loop {
            // The pause is for the next picture: a process that went down under this one is
            // replaced at once, once.
            let Some(s) = self.session(clip, export || again, stops)? else {
                if since.elapsed() > silence {
                    return Err(Error::Decoder("Too many Blackmagic RAW clips are being read at once.".into()));
                }
                std::thread::sleep(Duration::from_millis(20));
                continue;
            };
            let mut fresh = true;
            let got = s.0.wait(silence, limits.start, cancel, |st| done(std::mem::take(&mut fresh), st));
            if let Some(shot) = wanted {
                let mut st = lock(&s.0.state);
                if let Some(at) = st.calls.iter().position(|c| c == shot) {
                    st.calls.swap_remove(at);
                }
            }
            match got {
                Ok(r) => return r,
                Err(None) => return Err(Error::Cancelled),
                // (Ended with every other one: `session` says so. As the one unused longest: again.)
                Err(Some(End::Unused)) => {}
                Err(Some(End::Crash(why))) => {
                    if std::mem::replace(&mut again, true) {
                        let at = wanted.map(|s| format!(" (frame {})", s.index)).unwrap_or_default();
                        return Err(Error::Decoder(format!("{}{at}", why.trim_end_matches('.'))));
                    }
                }
                Err(Some(End::Hung(why) | End::Refused(why))) => return Err(Error::Decoder(why)),
            }
        }
    }

    /// The clip's process, started if there is none; `None`: every process allowed is at work.
    /// Not when one of `stops` is set.
    fn session(&self, clip: &Clip, insist: bool, stops: &[&AtomicBool]) -> Result<Option<Busy>> {
        let mut gone: Vec<Arc<Session>> = Vec::new();
        let (busy, asks) = {
            let mut inner = lock(&self.inner);
            let inner = &mut *inner;
            if stops.iter().any(|s| s.load(Ordering::Relaxed)) {
                return Err(Error::Cancelled);
            }
            if let Some(s) = inner.sessions.get(clip) {
                let mut st = lock(&s.state);
                if st.end.is_none() {
                    if st.users == 0 {
                        // (Several questions may belong to one picture: it is forgotten slowly.)
                        st.gap = st.used.elapsed().max(st.gap * 3 / 4);
                    }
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
                let (s, asks) = Session::new(clip.clone(), suspects, inner.share.clone());
                lock(&s.state).users = 1;
                inner.share.started.fetch_add(1, Ordering::Relaxed);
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

/// What to ask for next: `ahead`, as many as may be kept beside the one shown.
fn wish(st: &mut State, shot: &Shot, ahead: &[u64]) {
    st.next_wanted = ahead.iter().copied().filter(|n| *n != shot.index).take(MOST_READY - 1).collect();
    st.wishes = st.next_wanted.iter().map(|&index| Shot { index, ..shot.clone() }).collect();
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

/// When a clip lets go of its pictures: after `rest`, but not while it is only asked slowly (`gap`
/// between two questions), or what is ready for the next picture would be developed again each time.
fn rest_after(rest: Duration, gap: Duration) -> Duration {
    rest.max((gap * 2).min(LONG_REST))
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
                let (idle, rest) = (inner.limits.idle, inner.limits.rest);
                gone.extend(inner.sessions.extract_if(|_, s| {
                    let mut st = lock(&s.state);
                    let unused = st.used.elapsed();
                    if st.users == 0 && unused > rest_after(rest, st.gap).min(idle) {
                        st.rest();
                    }
                    st.users == 0 && unused > idle
                }));
                if inner.share.at_work.load(Ordering::Relaxed) == 0 {
                    SPARE.clear();
                }
                if inner.sessions.is_empty() {
                    inner.tending = false;
                }
                (idle / 4).min(rest / 2).clamp(Duration::from_millis(20), Duration::from_secs(1))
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

/// What Blackmagic's library is called here.
pub fn library_name() -> &'static str {
    if cfg!(windows) { "BlackmagicRawAPI.dll" } else { "libBlackmagicRawAPI.so" }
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
                let p = vendor.join(folder).join(library_name());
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
    out.iter().map(|d| d.join(library_name())).collect()
}

/// What a library answers when it is loaded, for as long as neither its file nor the bridge's changes.
#[derive(Default)]
struct Told {
    state: Mutex<Hello>,
    changed: Condvar,
}

#[derive(Default)]
struct Hello {
    /// Being asked, since then.
    since: Option<Instant>,
    /// The last answer, and until when it is good (`None`: for ever).
    answer: Option<(Answered, Option<Instant>)>,
}

type Answered = std::result::Result<LibraryInfo, String>;

/// A refusal is asked again after this: what was wrong may be put right.
const REFUSED_FOR: Duration = Duration::from_secs(60);
/// A library that hangs is asked again after this: it costs [`Limits::start`] each time.
const HUNG_FOR: Duration = Duration::from_secs(600);
/// How long a library that says nothing holds up one that works.
const GRACE: Duration = Duration::from_secs(2);

/// How long an answer counts (`None`: for ever).
fn good_for(answer: &Answered, hung: bool) -> Option<Duration> {
    answer.is_err().then_some(if hung { HUNG_FOR } else { REFUSED_FOR })
}

/// Asks a library on a thread, unless its answer is known or on its way.
fn ask(bridge: &Bridge) -> Arc<Told> {
    type Key = (Bridge, Option<crate::sequence::Stamp>, Option<crate::sequence::Stamp>);
    static KNOWN: Mutex<Option<HashMap<Key, Arc<Told>>>> = Mutex::new(None);
    let key = (bridge.clone(), crate::sequence::stamp(&bridge.program), crate::sequence::stamp(&bridge.library));
    let told = {
        let mut known = lock(&KNOWN);
        let known = known.get_or_insert_default();
        if known.len() >= 64 && !known.contains_key(&key) {
            known.clear();
        }
        known.entry(key).or_default().clone()
    };
    let mut h = lock(&told.state);
    let now = Instant::now();
    if h.since.is_some() || h.answer.as_ref().is_some_and(|(_, until)| until.is_none_or(|u| now < u)) {
        drop(h);
        return told;
    }
    h.since = Some(now);
    drop(h);
    let (to, bridge) = (told.clone(), bridge.clone());
    let work = move || {
        let (answer, hung) = ask_hello(&bridge);
        let mut h = lock(&to.state);
        let until = good_for(&answer, hung).map(|t| Instant::now() + t);
        *h = Hello { since: None, answer: Some((answer, until)) };
        drop(h);
        to.changed.notify_all();
    };
    if let Err(e) = std::thread::Builder::new().name("splice-bridge-ask".into()).spawn(work) {
        let why = format!("No thread for {LABEL}: {e}");
        *lock(&told.state) = Hello { since: None, answer: Some((Err(why), Some(now + REFUSED_FOR))) };
    }
    told
}

impl Told {
    /// The answer, when it is there; what it said before while it is asked again only if `before`.
    fn answer(&self, before: bool) -> Option<Answered> {
        let h = lock(&self.state);
        h.answer.as_ref().filter(|_| before || h.since.is_none()).map(|(a, _)| a.clone())
    }

    /// It has not answered, and there is no waiting for it beside one that works.
    fn late(&self) -> bool {
        lock(&self.state).since.is_some_and(|t| t.elapsed() > GRACE)
    }
}

/// Whether Splice can use a library: starts the bridge with it, once per version of either file. (A
/// second caller waits for the same answer; another library's is not held up.)
pub fn hello(bridge: &Bridge) -> std::result::Result<LibraryInfo, String> {
    let told = ask(bridge);
    let mut h = lock(&told.state);
    loop {
        match &h.answer {
            Some((a, _)) if h.since.is_none() => return a.clone(),
            _ => h = told.changed.wait(h).unwrap_or_else(PoisonError::into_inner),
        }
    }
}

/// What a library answers, and whether it hung.
fn ask_hello(bridge: &Bridge) -> (Answered, bool) {
    let (mut child, tree) = match start(bridge) {
        Ok(c) => c,
        Err(e) => return (Err(e.to_string()), false),
    };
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
    let hung = answer.is_err();
    let answer = match answer {
        Ok(Ok(Some((Answer::Ready { protocol: PROTOCOL, library }, _)))) => {
            note_silent(bridge, &library);
            Ok(tidy(library))
        }
        Ok(Ok(Some((Answer::Ready { protocol, .. }, _)))) => Err(other_protocol(protocol)),
        Ok(Ok(Some((Answer::Error { why, .. }, _)))) => Err(plain(&why)),
        Ok(_) => Err("Blackmagic's library stopped working as soon as it was loaded.".into()),
        Err(_) => Err("Blackmagic's library did not finish loading and was stopped.".into()),
    };
    (answer, hung)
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

/// The newest of several libraries that work: those with the latest interface, of these the highest
/// release. If one of these names no release, the numbers do not tell them apart, and the latest
/// file date does (installers keep the publisher's). Of equals the first.
fn newest(all: &[(LibraryInfo, Option<SystemTime>)]) -> usize {
    let generation = all.iter().map(|a| a.0.generation).max().unwrap_or(0);
    let numbers: Vec<_> = all.iter().map(|a| release_number(&a.0.version)).collect();
    let of_it = || (0..all.len()).filter(|&i| all[i].0.generation == generation);
    let told = of_it().all(|i| numbers[i].is_some());
    let rank = |i: usize| (numbers[i].as_ref().filter(|_| told), all[i].1);
    of_it().reduce(|best, i| if rank(i) > rank(best) { i } else { best }).unwrap_or(0)
}

/// Looks for a library Splice can use: `named` alone (one the user chose), else the newest of the
/// known places' that work.
pub fn find(named: Option<&Path>) -> Found {
    find_in(named.map_or_else(known_libraries, |n| vec![n.to_path_buf()]))
}

/// [`find`], in these places.
pub fn find_in(places: Vec<PathBuf>) -> Found {
    let mut there: Vec<PathBuf> = Vec::new();
    for p in places.into_iter().filter(|p| p.is_file()) {
        // (One file under two names, as a linked folder gives, is one library.)
        if !there.iter().any(|t| crate::vendor::resolve_path(t) == crate::vendor::resolve_path(&p)) {
            there.push(p);
        }
    }
    let mut found = Found { library: there.first().cloned(), ..Found::default() };
    if there.is_empty() {
        return found;
    }
    let Some(program) = program() else {
        found.why =
            Some("The splice-braw program, which belongs beside Splice, is missing: install Splice again.".into());
        return found;
    };
    let bridges: Vec<Bridge> = there.into_iter().map(|library| Bridge { program: program.clone(), library }).collect();
    // Side by side: one that takes long holds up none that works, and is taken when it has answered.
    let asked: Vec<Arc<Told>> = bridges.iter().map(ask).collect();
    let answers = loop {
        let works = asked.iter().any(|t| matches!(t.answer(true), Some(Ok(_))));
        let ready = |t: &Arc<Told>| t.answer(works).is_some() || works && t.late();
        if asked.iter().all(ready) {
            break asked
                .iter()
                .map(|t| t.answer(works).unwrap_or(Err("It has not answered yet.".into())))
                .collect::<Vec<_>>();
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    let (mut works, mut info) = (Vec::new(), Vec::new());
    for (bridge, answer) in bridges.into_iter().zip(answers) {
        match answer {
            Ok(i) => {
                let date = std::fs::metadata(&bridge.library).and_then(|m| m.modified()).ok();
                works.push(bridge);
                info.push((i, date));
            }
            Err(why) => found.why = found.why.or(Some(why)),
        }
    }
    if works.is_empty() {
        return found;
    }
    let best = newest(&info);
    let bridge = works.swap_remove(best);
    Found {
        library: Some(bridge.library.clone()),
        bridge: Some(bridge),
        info: Some(info.swap_remove(best).0),
        why: None,
    }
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
        let (one, nine) = (HELD_BYTES, HELD_BYTES / 9);
        assert_eq!(at_once(&c(1920, 1080), 1, one), 4);
        assert_eq!((at_once(&c(3840, 2160), 1, one), at_once(&c(3840, 2160), 1, nine)), (4, 1));
        assert_eq!((at_once(&c(6144, 3456), 1, one), at_once(&c(6144, 3456), 2, nine)), (2, 1));
        assert_eq!(at_once(&c(16384, 16384), 1, one), 1);
    }

    #[test]
    fn a_clip_that_is_shown_slowly_keeps_its_pictures_for_longer() {
        let s = Duration::from_secs;
        for (gap, after) in [(0, 2), (1, 2), (3, 6), (5, 10), (3600, 10)] {
            assert_eq!(rest_after(REST, s(gap)), s(after), "{gap}");
        }
    }

    /// One that hangs costs half a minute: not again every minute.
    #[test]
    fn a_library_that_hung_is_left_alone_for_longer_than_one_that_refused() {
        let no = || Err::<LibraryInfo, _>(String::new());
        assert_eq!(good_for(&Ok(LibraryInfo::default()), false), None);
        let (hung, refused) = (good_for(&no(), true).unwrap(), good_for(&no(), false).unwrap());
        assert!(refused <= Duration::from_secs(60) && hung >= 10 * Limits::default().start.max(refused));
    }

    #[test]
    fn the_newest_library_is_taken() {
        let l = |version: &str, generation, date: u64| {
            let info = LibraryInfo { version: version.into(), interface: String::new(), generation, silent: false };
            (info, Some(SystemTime::UNIX_EPOCH + Duration::from_secs(date)))
        };
        for (all, want, why) in [
            (vec![l("3.4", 3, 9), l("6.0.1", 6, 1), l("5.1", 3, 5)], 1, "the highest number"),
            (vec![l("4.10", 3, 1), l("4.9", 3, 9)], 0, "numbers, not letters"),
            (vec![l("5.1", 3, 9), l("", 6, 1)], 1, "the later interface, though it names no release"),
            (vec![l("6.0", 6, 5), l("", 6, 9), l("6.0.1", 6, 1)], 1, "the file's date, when a number is missing"),
            (vec![l("6.0", 6, 1), l("6.0", 6, 9)], 1, "the same number: the date"),
            (vec![l("6.0", 6, 1), l("6.0", 6, 1)], 0, "equals: the first"),
        ] {
            assert_eq!(newest(&all), want, "{why}");
        }
    }

    /// Hears `wire` as a bridge's whole output, with pictures 0 to 3 of a 640 × 360 clip asked for.
    fn hear(wire: &[u8]) -> (End, usize) {
        let clip = Clip { bridge: Bridge { program: "p".into(), library: "l".into() }, path: "c".into(), identity: 1 };
        let (s, _asks) = Session::new(clip, HashSet::new(), Arc::default());
        for index in 0..4 {
            lock(&s.state).ask(Shot { index, scale: 1, look: Look::default() });
        }
        let end = s.answers(&mut &*wire);
        let n = lock(&s.state).held().0;
        (end, n)
    }

    fn told(heads: &[(Answer, usize)]) -> Vec<u8> {
        let mut out = Vec::new();
        for (a, len) in heads {
            wire::write(&mut out, a, &vec![7; *len]).unwrap();
        }
        out
    }

    /// A bridge that lies about anything is stopped, in words, and no picture of the lie is kept.
    #[test]
    fn a_bridge_that_lies_is_not_believed() {
        let ready = || (Answer::Ready { protocol: PROTOCOL, library: LibraryInfo::default() }, 0);
        let info = ClipInfo { width: 640, height: 360, rate: 24.0, frames: 48, ..ClipInfo::default() };
        let clip = |c: ClipInfo| (Answer::Clip { id: 1, clip: c }, 0);
        let whole = 640 * 360 * 8;
        let frame =
            |id, index, width, height, len| (Answer::Frame { id, index, width, height, unapplied: vec![] }, len);
        // The truth first. (Questions are numbered from 2.)
        let good = [ready(), clip(info.clone()), frame(2, 0, 640, 360, whole), frame(4, 2, 640, 360, whole)];
        let (end, n) = hear(&told(&good));
        assert!(matches!(&end, End::Crash(w) if w.contains("stopped working")) && n == 2, "{end:?} {n}");

        for wrong in [
            ClipInfo { width: 0, ..info.clone() },
            ClipInfo { height: MAX_SIDE + 1, ..info.clone() },
            ClipInfo { frames: 0, ..info.clone() },
            ClipInfo { frames: 1 << 63, ..info.clone() },
            ClipInfo { rate: -24.0, ..info.clone() },
            ClipInfo { rate: 0.0, ..info.clone() },
            ClipInfo { rate: 1e9, ..info.clone() },
        ] {
            let (end, _) = hear(&told(&[ready(), clip(wrong.clone())]));
            assert!(matches!(&end, End::Refused(w) if w.contains("nothing usable")), "{wrong:?}: {end:?}");
        }
        let c = || clip(info.clone());
        for (what, lie) in [
            ("a clip before the library", vec![c()]),
            ("a second clip", vec![ready(), c(), c()]),
            ("another number", vec![ready(), c(), frame(2, 1, 640, 360, whole)]),
            ("a question nobody asked", vec![ready(), c(), frame(9, 0, 640, 360, whole)]),
            ("another size", vec![ready(), c(), frame(2, 0, 656, 360, 656 * 360 * 8)]),
            ("too short", vec![ready(), c(), frame(2, 0, 640, 360, whole - 8)]),
            ("none at all", vec![ready(), c(), frame(2, 0, 640, 360, 0)]),
            ("too long", vec![ready(), c(), frame(2, 0, 640, 360, whole + 8)]),
            ("dropped, unasked", vec![ready(), c(), (Answer::Dropped { id: 9 }, 0)]),
            ("an error, unasked", vec![ready(), c(), (Answer::Error { id: 9, why: "x".into() }, 0)]),
        ] {
            let (end, n) = hear(&told(&lie));
            assert!(matches!(&end, End::Crash(w) if !w.contains("stopped working")), "{what}: {end:?}");
            assert_eq!(n, 0, "{what}");
        }
        // Twice the same.
        let twice = [ready(), c(), frame(2, 0, 640, 360, whole), frame(2, 0, 640, 360, whole)];
        assert!(
            matches!(hear(&told(&twice)), (End::Crash(w), 1) if w.contains("cannot use") || w.contains("not asked"))
        );
        // Another protocol.
        let other = (Answer::Ready { protocol: PROTOCOL + 1, library: LibraryInfo::default() }, 0);
        assert!(matches!(hear(&told(&[other])).0, End::Refused(w) if w.contains("another version")));
    }
}
