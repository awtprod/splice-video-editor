//! Clips whose sound is taken apart: a voice from what is around it, or music into voice, drums, bass and
//! the rest ([`splice_model::separate`]).
//!
//! A clip says into what, and how loud each part is: an edit like any other, heard at once. The parts are
//! worked out here, once for each file, on a thread of its own, and kept in the settings folder by what
//! is in the file ([`splice_audio::parts`]). Until they are there a clip is heard as it is. The work waits
//! while something plays or is exported, can be stopped, and goes on where it was.

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

use splice_audio::parts::{self, Heard, Kept, Store};
use splice_audio::source::{MediaProvider, SourceProvider as _};
use splice_model::edit::project_ops::{self as po, ClipSound};
use splice_model::schema::{Clip, Media};
use splice_model::separate::{SILENT, Separate, SeparateInto};
use splice_model::{ClipId, Time, ValidProject};
use splice_models::sound::Separate as Net;
use splice_models::{Content, packs, stems::Stems, voice::Voice};

use crate::app::SpliceApp;
use crate::commands::Command;

/// The commands.
#[derive(Clone, Debug, PartialEq)]
pub enum Do {
    /// Take clips' sound apart, and work out what is not there. A clip that is so already keeps its levels.
    Into(Vec<ClipId>, SeparateInto),
    /// Say how clips are taken apart, and how loud the parts are (`None`: not any more).
    Set(Vec<(ClipId, Option<Separate>)>),
    /// Work out what these hear and is not there.
    Work(Vec<ClipId>),
    /// The same for what a mix of this range hears at another level than 0 dB (`None`: all of it). A clip
    /// whose file is not here is left out.
    WorkHeard(Range),
    /// The same for what an export in the render queue hears of its own project (its number).
    WorkQueued(u64),
    /// Stop working. What is done is kept.
    Stop,
    /// Delete the parts of what this clip plays,
    Clear(ClipId),
    /// or all there are.
    ClearAll,
}

type Over = Result<(), String>;
/// The work's number, its file's name, and how it ended.
type Ended = (u64, String, Over);

/// Opens the net for a way to take sound apart, from the folder of models.
pub type Open = fn(SeparateInto, &Path, &AtomicBool) -> Result<Box<dyn Net>, String>;

fn open_net(into: SeparateInto, models: &Path, stop: &AtomicBool) -> Result<Box<dyn Net>, String> {
    let file = |name| {
        let pack = packs::named(pack(into)).ok_or("There is no such model.")?;
        pack.checked(models, name, stop).map_err(|e| e.to_string())
    };
    let threads = splice_models::net::threads();
    Ok(match into {
        SeparateInto::Voice => {
            let file = file(Voice::FILE)?;
            Box::new(Voice::open(&file, threads).map_err(|e| e.to_string())?)
        }
        SeparateInto::Music => {
            let file = file(Stems::FILE)?;
            Box::new(Stems::open(&file, threads).map_err(|e| e.to_string())?)
        }
    })
}

/// The pack the net is in.
pub(crate) fn pack(into: SeparateInto) -> &'static str {
    match into {
        SeparateInto::Voice => "voice",
        SeparateInto::Music => "stems",
    }
}

/// How a clip is first taken apart: a voice alone; of music everything, to be mixed.
pub(crate) fn first(into: SeparateInto) -> Separate {
    let mut s = Separate::new(into);
    if into == SeparateInto::Voice {
        s.set_level("rest", SILENT);
    }
    s
}

/// What is heard of a file, and where that is.
pub(crate) type Stretch = (Heard, PathBuf);

/// How much is worked out before and after what is heard, seconds: a clip can be trimmed a little longer
/// without working again. Nothing counts on it: whether all is there is asked of what is heard.
const TO_TRIM: f64 = 5.0;

/// The blocks a stretch is worked out in.
fn with_trim(h: &Heard) -> std::ops::Range<i64> {
    let end = Some(h.media.duration.as_secs_f64()).filter(|e| *e > 0.0).unwrap_or(f64::MAX);
    parts::blocks(parts::grid(h.into), h.from - TO_TRIM, (h.to + TO_TRIM).min(end).max(h.to))
}

/// Which parts: a file's, whether its times count from its first picture, and into what.
type Key = (PathBuf, bool, SeparateInto);

fn key((h, file): &Stretch) -> Key {
    (file.clone(), h.picture(), h.into)
}

/// The blocks of a file to be worked out.
#[derive(Clone)]
struct Work {
    id: u64,
    media: Arc<Media>,
    of: Key,
    blocks: BTreeSet<i64>,
}

struct Now {
    work: Work,
    stop: Arc<AtomicBool>,
    done: usize,
    of: usize,
}

#[derive(Default)]
struct Queue {
    works: VecDeque<Work>,
    now: Option<Now>,
    /// Something plays or is exported.
    held: bool,
    /// The thread is there.
    runs: bool,
}

#[derive(Default)]
struct Shared {
    queue: Mutex<Queue>,
    wake: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Returns once nothing plays any more, or the work is to stop.
    fn wait(&self, stop: &AtomicBool) {
        let mut q = self.lock();
        while q.held && !stop.load(Ordering::Relaxed) {
            q = self.wake.wait(q).unwrap_or_else(|e| e.into_inner());
        }
    }
}

/// What is there of a file.
#[derive(Debug, Default, PartialEq)]
pub struct Look {
    pub there: BTreeSet<i64>,
    /// How large its parts are, and all there are.
    pub bytes: u64,
    pub all: u64,
}

impl Look {
    /// How many of a stretch's blocks are missing, of how many.
    pub fn missing(&self, h: &Heard) -> (usize, usize) {
        (h.blocks().filter(|n| !self.there.contains(n)).count(), h.blocks().count())
    }
}

/// What was seen (`None`: its file cannot be read), and when that look began.
type Seen = HashMap<Key, (Option<Arc<Look>>, Instant)>;

/// Looks at the disk beside the interface, once for each file however many clips play it.
struct Looks {
    ask: Option<Sender<Key>>,
    /// What is known stays until it is seen again. What is asked for is not asked for twice.
    seen: Arc<Mutex<(Seen, HashSet<Key>)>>,
    /// What was seen before this may be otherwise now.
    since: Instant,
}

impl Looks {
    /// `gate`: who holds it holds the looks back.
    fn new(store: Store, gate: Arc<Mutex<()>>) -> Looks {
        let (ask, asks) = channel::<Key>();
        let seen: Arc<Mutex<(Seen, HashSet<Key>)>> = Arc::default();
        let found = seen.clone();
        let run = move || {
            let mut all: Option<(u64, Instant)> = None;
            while let Ok(key) = asks.recv() {
                drop(gate.lock());
                let began = Instant::now();
                let look = store.of_file(&key.0, key.1, key.2).ok().map(|kept| {
                    let (there, bytes) = (kept.there(), kept.bytes());
                    let all = *all.take_if(|a| a.1.elapsed() < AGAIN).get_or_insert_with(|| (store.bytes(), began));
                    Arc::new(Look { there, bytes, all: all.0.max(bytes) })
                });
                let mut seen = found.lock().unwrap_or_else(|e| e.into_inner());
                seen.1.remove(&key);
                seen.0.insert(key, (look, began));
            }
        };
        let spawned = std::thread::Builder::new().name("splice-parts-look".into()).spawn(run);
        Looks { ask: spawned.is_ok().then_some(ask), seen, since: Instant::now() }
    }

    /// What is seen from now on counts.
    fn again(&mut self) {
        self.since = Instant::now();
    }

    /// What was last seen of it (`Some(None)`: its file cannot be read); it is looked at again after a while.
    fn at(&mut self, key: Key, ctx: &egui::Context) -> Option<Option<Arc<Look>>> {
        let Some(ask) = &self.ask else { return Some(None) };
        let mut seen = self.seen.lock().unwrap_or_else(|e| e.into_inner());
        let known = seen.0.get(&key).cloned();
        let old = known.as_ref().is_none_or(|(_, began)| began.elapsed() > AGAIN || *began < self.since);
        if old && seen.1.insert(key.clone()) {
            let _ = ask.send(key);
        }
        ctx.request_repaint_after(if known.is_none() { Duration::from_millis(50) } else { AGAIN });
        known.map(|(look, _)| look)
    }
}

/// How long what was seen on the disk is taken for true.
const AGAIN: Duration = Duration::from_secs(1);

/// A tool that waits for its works.
struct Waiter {
    tell: Sender<Over>,
    waits: Weak<()>,
    works: Vec<u64>,
}

/// What a tool is told whose work ended before all was there. Its levels stay.
fn not_all(why: &str) -> String {
    format!(
        "The levels are set, but the sound is not all separated: {why} Where it is not, the clips are heard as they were recorded. The same call goes on with it."
    )
}

/// From when to when, on the timeline (`None`: all of it).
pub type Range = Option<(Time, Time)>;

/// What a mix of a range hears, and what a clip hears, of the project it was asked of.
#[derive(Default)]
struct Known {
    range: Option<(ValidProject, Range, Arc<Vec<Heard>>)>,
    clip: Option<(ValidProject, Clip, Arc<Vec<Heard>>)>,
}

pub struct State {
    pub(crate) store: Store,
    shared: Arc<Shared>,
    over: (Sender<Ended>, Receiver<Ended>),
    looks: Looks,
    known: Known,
    tools: Vec<Waiter>,
    last: u64,
    /// (Tests.)
    #[doc(hidden)]
    pub net: Open,
    #[doc(hidden)]
    pub gate: Arc<Mutex<()>>,
}

impl Drop for State {
    fn drop(&mut self) {
        self.stop(|_| true);
    }
}

impl State {
    pub fn new(folder: PathBuf) -> State {
        let (store, gate) = (Store::new(folder), Arc::default());
        State {
            looks: Looks::new(store.clone(), Arc::clone(&gate)),
            gate,
            store,
            known: Known::default(),
            shared: Arc::default(),
            over: channel(),
            tools: Vec::new(),
            last: 0,
            net: open_net,
        }
    }

    /// The folder of the parts, below the settings.
    pub fn folder(config: &Path) -> PathBuf {
        config.join("separated")
    }

    pub fn busy(&self) -> bool {
        self.shared.lock().runs
    }

    /// What is being worked on, and how much of it is done, from 0 to 1.
    pub fn progress(&self) -> Option<(String, f64)> {
        let q = self.shared.lock();
        let now = q.now.as_ref()?;
        let more = if q.works.is_empty() { String::new() } else { format!(", {} more waiting", q.works.len()) };
        let waits = if q.held { " (waits while something plays)" } else { "" };
        let done = now.done as f64 / now.of.max(1) as f64;
        // (The net ends what it is at first: seconds, for music.)
        if now.stop.load(Ordering::Relaxed) {
            return Some((format!("Stopping: “{}”", now.work.media.name), done));
        }
        Some((format!("Separating the sound of “{}”{more}{waits}", now.work.media.name), done))
    }

    /// Another project opens: what is worked out was asked for in the one before.
    pub(crate) fn leave(&mut self) {
        self.stop(|_| true);
        self.known = Known::default();
        self.looks.again();
    }

    /// Stops those works of which `which` says so.
    fn stop(&mut self, which: impl Fn(u64) -> bool) {
        let mut q = self.shared.lock();
        q.works.retain(|w| !which(w.id));
        if let Some(now) = q.now.as_ref().filter(|n| which(n.work.id)) {
            now.stop.store(true, Ordering::Relaxed);
        }
        drop(q);
        self.shared.wake.notify_all();
        for t in &mut self.tools {
            let before = t.works.len();
            t.works.retain(|w| !which(*w));
            if t.works.len() < before {
                t.works.clear();
                let _ = t.tell.send(Err(not_all("It was stopped. What is separated so far is kept.")));
            }
        }
        self.tools.retain(|t| !t.works.is_empty());
    }

    /// Puts what is heard of files in the queue, one work for each; their numbers.
    fn work(&mut self, stretches: &[Stretch], models: PathBuf) -> Result<Vec<u64>, String> {
        let mut wanted: Vec<Work> = Vec::new();
        for s in stretches {
            let (of, blocks) = (key(s), with_trim(&s.0));
            match wanted.iter_mut().find(|w| w.of == of) {
                Some(w) => w.blocks.extend(blocks),
                None => wanted.push(Work { id: 0, media: s.0.media.clone(), of, blocks: blocks.collect() }),
            }
        }
        let mut q = self.shared.lock();
        let mut ids = Vec::new();
        for work in wanted {
            let holds = |w: &&Work| w.of == work.of && w.blocks.is_superset(&work.blocks);
            // (One that is told to stop does not get there.)
            let now = q.now.as_ref().filter(|n| !n.stop.load(Ordering::Relaxed)).map(|n| &n.work);
            if let Some(there) = now.into_iter().chain(&q.works).find(holds) {
                ids.push(there.id);
                continue;
            }
            self.last += 1;
            ids.push(self.last);
            q.works.push_back(Work { id: self.last, ..work });
        }
        if q.runs || q.works.is_empty() {
            return Ok(ids);
        }
        let (shared, store, tell, open) = (self.shared.clone(), self.store.clone(), self.over.0.clone(), self.net);
        let run = move || run(&shared, &store, &models, open, &tell);
        std::thread::Builder::new().name("splice-separate".into()).spawn(run).map_err(|e| {
            q.works.clear();
            e.to_string()
        })?;
        q.runs = true;
        Ok(ids)
    }
}

/// Works the queue off.
fn run(shared: &Shared, store: &Store, models: &Path, open: Open, tell: &Sender<Ended>) {
    // (Before the net is opened: its threads take after this one.)
    splice_media::proxy::give_way();
    let mut working = store.working().ok();
    let mut net = None;
    loop {
        let (work, stop) = {
            let mut q = shared.lock();
            q.now = None;
            let Some(work) = q.works.pop_front() else {
                // (Who sees that nothing runs any more may delete.)
                drop(working.take());
                q.runs = false;
                return;
            };
            let stop = Arc::new(AtomicBool::new(false));
            q.now = Some(Now { work: work.clone(), stop: stop.clone(), done: 0, of: 1 });
            (work, stop)
        };
        let one = || one(&work, shared, store, &mut net, &|into| open(into, models, &stop), &stop);
        let over = std::panic::catch_unwind(std::panic::AssertUnwindSafe(one))
            .unwrap_or_else(|_| Err("Separating it failed unexpectedly.".into()));
        let over = if stop.load(Ordering::Relaxed) { Ok(()) } else { over };
        let _ = tell.send((work.id, work.media.name.clone(), over));
    }
}

fn one(
    w: &Work,
    shared: &Shared,
    store: &Store,
    net: &mut Option<(SeparateInto, Box<dyn Net>)>,
    open: &dyn Fn(SeparateInto) -> Result<Box<dyn Net>, String>,
    stop: &AtomicBool,
) -> Over {
    let unread = |e: &dyn std::fmt::Display| format!("“{}” cannot be read: {e}", w.media.name);
    let (file, picture, into) = &w.of;
    let content = Content::of(file).map_err(|e| unread(&e))?;
    let kept = store.of_content(&content, *picture, *into);
    let blocks = w.blocks.iter().copied();
    if kept.missing(blocks.clone()).is_empty() {
        return Ok(());
    }
    shared.wait(stop);
    let from = file.clone();
    let provider = MediaProvider::new(move |_| Some(from.clone()));
    let mut sound = provider
        .open(&w.media, None, kept.grid().rate)
        .map_err(|e| unread(&e))?
        .ok_or_else(|| format!("“{}” has no sound.", w.media.name))?;
    if net.as_ref().is_none_or(|(open, _)| open != into) {
        // (The one before goes first: both would be in memory.)
        *net = None;
        *net = Some((*into, open(*into)?));
    }
    let Some((_, net)) = net else { return Err("There is no such model.".into()) };
    let same = || Content::of(file).is_ok_and(|c| c.is(&content));
    let mut tell = |done, of| {
        if let Some(now) = shared.lock().now.as_mut() {
            (now.done, now.of) = (done, of);
        }
        shared.wait(stop);
    };
    parts::work_out(&kept, blocks, &mut *sound, &mut **net, stop, &same, &mut tell).map_err(|e| match e {
        splice_audio::Error::Source(e) => e,
        e => e.to_string(),
    })
}

impl SpliceApp {
    pub(crate) fn separate_do(&mut self, what: Do) -> Result<(), String> {
        match what {
            Do::Into(ids, into) => {
                let set = self.to_separate(&ids, into)?;
                let p = self.doc.project();
                let of = |(id, s): &(ClipId, Option<Separate>)| {
                    Some(Clip { separate: s.clone(), ..(**p.clip(id)?).clone() })
                };
                let (here, gone) = self.heard_files(&set.iter().filter_map(of).collect::<Vec<_>>())?;
                let lacking = self.lacking(here);
                if !lacking.is_empty() && !self.has_pack(pack(into), Command::Separate(Do::Into(ids, into))) {
                    return Ok(());
                }
                self.set_separate(set)?;
                self.begin(lacking, gone)
            }
            Do::Set(set) => self.set_separate(set),
            Do::Work(ids) => {
                let p = self.doc.project();
                let clips: Vec<Clip> = ids.iter().filter_map(|id| p.clip(id)).map(|c| (**c).clone()).collect();
                let heard = self.heard_files(&clips)?;
                self.begin_with_packs(heard, Do::Work(ids))
            }
            Do::WorkHeard(range) => {
                let mut heard = parts::heard(self.doc.project(), range).map_err(|e| e.to_string())?;
                heard.retain(|h| h.levels);
                let heard = self.files_of(heard, self.doc.base_dir())?;
                self.begin_with_packs(heard, Do::WorkHeard(range))
            }
            Do::WorkQueued(id) => {
                let job =
                    self.queue.jobs.iter().find(|j| j.id == id).ok_or("That export is not in the queue any more.")?;
                let heard = job.heard().iter().filter(|h| h.levels).cloned().collect();
                self.begin_with_packs(self.files_of(heard, job.base())?, Do::WorkQueued(id))
            }
            Do::Stop => {
                if self.separate.busy() {
                    self.separate.stop(|_| true);
                    self.notify("What is separated so far is kept. “Work it out” goes on from there.");
                }
                Ok(())
            }
            Do::Clear(id) => {
                if self.separate.busy() {
                    return Err("Sound is being separated. Stop that first.".into());
                }
                let _alone = self.separate.store.alone().map_err(|e| e.to_string())?;
                let clip = self.doc.project().clip(&id).map(|c| (**c).clone());
                for s in self.heard_files(clip.as_slice())?.0 {
                    self.kept(&s).map_or(Ok(()), |k| k.clear()).map_err(|e| e.to_string())?;
                }
                self.separate.looks.again();
                Ok(())
            }
            Do::ClearAll => {
                if self.separate.busy() {
                    return Err("Sound is being separated. Stop that first.".into());
                }
                self.separate.store.clear().map_err(|e| e.to_string())?;
                self.separate.looks.again();
                Ok(())
            }
        }
    }

    /// Why a clip's sound cannot be taken apart, if so.
    pub(crate) fn why_not_separate(&self, c: &Clip) -> Option<&'static str> {
        if splice_model::editorial::plays_sequence(self.doc.project(), c) {
            Some("It is a nested sequence: open it, and separate the clips in it.")
        } else if !self.sounds(c) {
            Some("It has no sound of its own.")
        } else {
            None
        }
    }

    /// The clips of `ids` whose sound can be taken apart, and how.
    fn to_separate(&self, ids: &[ClipId], into: SeparateInto) -> Result<Vec<(ClipId, Option<Separate>)>, String> {
        let p = self.doc.project();
        let clips = || ids.iter().filter_map(|id| p.clip(id));
        let set: Vec<_> = clips()
            .filter(|c| self.why_not_separate(c).is_none())
            .map(|c| (c.id.clone(), c.separate.clone().filter(|s| s.into == into).or_else(|| Some(first(into)))))
            .collect();
        if set.is_empty() {
            let why = clips().find_map(|c| self.why_not_separate(c)).unwrap_or("Select a clip with sound first.");
            return Err(why.into());
        }
        Ok(set)
    }

    /// One edit for all of them.
    pub(crate) fn set_separate(&mut self, set: Vec<(ClipId, Option<Separate>)>) -> Result<(), String> {
        self.edit_sound(|p, c, _| {
            let mut next = None;
            for (id, separate) in set {
                let sound = ClipSound { separate: Some(separate), ..Default::default() };
                next = po::set_clip_sound(next.as_ref().unwrap_or(p), &id, &sound, c)?.or(next);
            }
            Ok(next)
        })
        .map(drop)
    }

    /// What clips hear as they are given here, and the files that is in; and the names of files that are not
    /// here, unless it is all of them.
    pub(crate) fn heard_files(&self, clips: &[Clip]) -> Result<(Vec<Stretch>, Vec<String>), String> {
        self.files_of(parts::heard_by(self.doc.project(), clips).map_err(|e| e.to_string())?, self.doc.base_dir())
    }

    /// `base`: the folder relative names are against.
    fn files_of(&self, heard: Vec<Heard>, base: Option<&Path>) -> Result<(Vec<Stretch>, Vec<String>), String> {
        let mut files: HashMap<String, Option<PathBuf>> = HashMap::new();
        let (mut here, mut gone) = (Vec::new(), Vec::new());
        for h in heard {
            let find = |m: &Media| self.proxies.view().find(m, base).map(|f| f.path);
            match files.entry(h.media.id.to_string()).or_insert_with(|| find(&h.media)) {
                Some(f) => here.push((h, f.clone())),
                None if gone.contains(&h.media.name) => {}
                None => gone.push(h.media.name.clone()),
            }
        }
        match gone.first() {
            Some(name) if here.is_empty() => {
                Err(format!("The file of “{name}” is not here: its sound cannot be separated."))
            }
            _ => Ok((here, gone)),
        }
    }

    /// Those of which something that is heard is not worked out (looks at the disk, once for each file).
    pub(crate) fn lacking(&self, stretches: Vec<Stretch>) -> Vec<Stretch> {
        let mut there: HashMap<Key, BTreeSet<i64>> = HashMap::new();
        let mut lacks = |s: &Stretch| {
            let of = there.entry(key(s)).or_insert_with(|| self.kept(s).map(|k| k.there()).unwrap_or_default());
            s.0.blocks().any(|n| !of.contains(&n))
        };
        stretches.into_iter().filter(|s| lacks(s)).collect()
    }

    /// How many seconds of sound the net works through for `lacking`, and how much that takes on the disk at
    /// most.
    pub(crate) fn cost(&self, lacking: &[Stretch]) -> (f64, u64) {
        let mut blocks: HashMap<Key, (BTreeSet<i64>, usize)> = HashMap::new();
        for s in lacking {
            let channels = s.0.media.audio_channels.map_or(2, |n| n as usize);
            blocks.entry(key(s)).or_insert_with(|| (BTreeSet::new(), channels)).0.extend(with_trim(&s.0));
        }
        blocks.iter().fold((0.0, 0), |(seconds, bytes), ((.., into), (blocks, channels))| {
            let grid = parts::grid(*into);
            let long = (blocks.len() * grid.step) as f64 / f64::from(grid.rate);
            (seconds + long, bytes + parts::size(grid, blocks.len(), *channels))
        })
    }

    /// Works out what is lacking once the packs that takes are there; `again`: what is run then.
    fn begin_with_packs(&mut self, (here, gone): (Vec<Stretch>, Vec<String>), again: Do) -> Result<(), String> {
        let lacking = self.lacking(here);
        for into in [SeparateInto::Voice, SeparateInto::Music] {
            let some = lacking.iter().any(|(h, _)| h.into == into);
            if some && !self.has_pack(pack(into), Command::Separate(again.clone())) {
                return Ok(());
            }
        }
        self.begin(lacking, gone)
    }

    /// Works out what is lacking, and says what that takes and which files are left out.
    fn begin(&mut self, lacking: Vec<Stretch>, gone: Vec<String>) -> Result<(), String> {
        let mut said = Vec::new();
        if !lacking.is_empty() {
            self.work_out(&lacking)?;
            let size = crate::separate_ui::megabytes(self.cost(&lacking).1);
            said.push(format!("The separated parts take up to {size} on the disk."));
        }
        if !gone.is_empty() {
            let names: Vec<String> = gone.iter().map(|n| format!("“{n}”")).collect();
            said.push(format!("Not here, and so left out: {}.", names.join(", ")));
        }
        if !said.is_empty() {
            self.notify(said.join(" "));
        }
        Ok(())
    }

    /// Works out what is not there; the numbers of the works.
    fn work_out(&mut self, stretches: &[Stretch]) -> Result<Vec<u64>, String> {
        self.separate.work(stretches, self.models.folder().to_path_buf())
    }

    /// The same for a tool: how it ended comes for as long as what it is given with is kept.
    pub(crate) fn work_out_for_tool(&mut self, stretches: &[Stretch]) -> Result<(Receiver<Over>, Arc<()>), String> {
        let works = self.work_out(stretches)?;
        let ((tell, rx), waits) = (channel(), Arc::new(()));
        if works.is_empty() {
            let _ = tell.send(Ok(()));
        } else {
            self.separate.tools.push(Waiter { tell, waits: Arc::downgrade(&waits), works });
        }
        Ok((rx, waits))
    }

    /// Where the parts of a stretch are kept (looks at the disk).
    fn kept(&self, (h, file): &Stretch) -> Option<Kept> {
        self.separate.store.of_file(file, h.picture(), h.into).ok()
    }

    /// How large the parts of these files are.
    pub(crate) fn parts_size(&self, stretches: &[Stretch]) -> u64 {
        let files: HashMap<Key, &Stretch> = stretches.iter().map(|s| (key(s), s)).collect();
        files.values().filter_map(|s| Some(self.kept(s)?.bytes())).sum()
    }

    /// What is there of a stretch's file, as it was last seen (`None`: not known yet; `Some(None)`: no file).
    /// `base`: the folder relative names are against.
    pub(crate) fn look_at(&mut self, h: &Heard, base: Option<&Path>, ctx: &egui::Context) -> Option<Option<Arc<Look>>> {
        let Some(file) = self.media_files.file(&h.media, base)? else { return Some(None) };
        self.separate.looks.at((file.path, h.picture(), h.into), ctx)
    }

    /// What a mix of `range` hears of separated clips. (Of one that cannot be mixed nothing: the mix says why.)
    pub(crate) fn heard_in(&mut self, range: Range) -> Arc<Vec<Heard>> {
        let p = self.doc.project();
        if let Some((of, r, heard)) = &self.separate.known.range
            && ValidProject::ptr_eq(of, p)
            && *r == range
        {
            return heard.clone();
        }
        let heard = Arc::new(parts::heard(p, range).unwrap_or_default());
        self.separate.known.range = Some((p.clone(), range, heard.clone()));
        heard
    }

    /// What `clip` hears, as it is given here.
    pub(crate) fn heard_of(&mut self, clip: &Clip) -> Arc<Vec<Heard>> {
        let p = self.doc.project();
        if let Some((of, c, heard)) = &self.separate.known.clip
            && ValidProject::ptr_eq(of, p)
            && c == clip
        {
            return heard.clone();
        }
        let heard = Arc::new(parts::heard_by(p, std::slice::from_ref(clip)).unwrap_or_default());
        self.separate.known.clip = Some((p.clone(), clip.clone(), heard.clone()));
        heard
    }

    /// Each frame: what is worked on waits or goes on, and what is done is told.
    pub(crate) fn separate_frame(&mut self, ctx: &egui::Context) {
        let held = self.transport.rate != 0.0 || self.source.rate != 0.0 || self.export.is_some();
        let s = &mut self.separate;
        let mut q = s.shared.lock();
        let (was, busy) = (std::mem::replace(&mut q.held, held), q.runs);
        drop(q);
        if was != held {
            s.shared.wake.notify_all();
        }
        if busy {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        let gone: Vec<u64> =
            s.tools.iter().filter(|t| t.waits.strong_count() == 0).flat_map(|t| t.works.clone()).collect();
        if !gone.is_empty() {
            s.stop(|w| gone.contains(&w));
        }
        let mut said = None;
        while let Ok((id, name, over)) = s.over.1.try_recv() {
            s.looks.again();
            ctx.request_repaint();
            let mut tools = false;
            for t in s.tools.iter_mut().filter(|t| t.works.contains(&id)) {
                tools = true;
                t.works.retain(|w| *w != id);
                if over.is_err() || t.works.is_empty() {
                    t.works.clear();
                    let _ = t.tell.send(over.clone().map_err(|e| not_all(&e)));
                }
            }
            s.tools.retain(|t| !t.works.is_empty());
            if let (false, Err(e)) = (tools, over) {
                said = Some(format!("The sound of “{name}” was not separated: {e}"));
            }
        }
        if let Some(why) = said {
            self.notify_failure(why);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// However many files are looked for, each is asked for once at a time, and what is known stays.
    #[test]
    fn hundreds_of_files_are_looked_for_once_each_and_stay_known() {
        let mut looks = Looks::new(Store::new("not/there"), Arc::default());
        let ctx = egui::Context::default();
        let key = |i: usize| (PathBuf::from(format!("not/there/{i}.wav")), false, SeparateInto::Voice);
        let end = Instant::now() + Duration::from_secs(20);
        let all = |looks: &mut Looks| (0..700).filter(|i| looks.at(key(*i), &ctx).is_some()).count();
        while all(&mut looks) < 700 {
            assert!(Instant::now() < end, "they are never all known");
            assert!(looks.seen.lock().unwrap().1.len() <= 700);
            std::thread::sleep(Duration::from_millis(5));
        }
        looks.again();
        assert!((0..50).all(|_| all(&mut looks) == 700));
    }
}
