//! Clips whose sound is taken apart: a voice from what is around it, or music into voice, drums, bass and
//! the rest ([`splice_model::separate`]).
//!
//! A clip says into what, and how loud each part is: an edit like any other, heard at once. The parts are
//! worked out here, once for each file, on a thread of its own, and kept in the settings folder by what
//! is in the file ([`splice_audio::parts`]). Until they are there a clip is heard as it is. The work waits
//! while something plays or is exported, can be stopped, and goes on where it was.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

use splice_audio::parts::{self, Heard, Kept, Store};
use splice_audio::source::{MediaProvider, SourceProvider as _};
use splice_model::ClipId;
use splice_model::edit::project_ops::{self as po, ClipSound};
use splice_model::schema::{Clip, Media, MediaKind};
use splice_model::separate::{SILENT, Separate, SeparateInto};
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
    /// The same for all clips.
    WorkAll,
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

/// A stretch of a file to be worked out.
#[derive(Clone)]
struct Work {
    id: u64,
    media: Arc<Media>,
    file: PathBuf,
    into: SeparateInto,
    from: f64,
    to: f64,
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

/// What of a stretch is there.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Look {
    /// Blocks that are missing, of how many.
    pub missing: usize,
    pub of: usize,
    /// How large the parts of the file are, and all there are.
    pub bytes: u64,
    pub all: u64,
}

/// The file, whether it is of pictures, into what, and milliseconds from and to.
type Key = (PathBuf, bool, SeparateInto, i64, i64);

/// Looks at the disk beside the interface.
struct Looks {
    ask: Option<Sender<Key>>,
    known: Arc<Mutex<HashMap<Key, Option<Look>>>>,
    asked: HashMap<Key, Instant>,
}

impl Looks {
    fn new(store: Store) -> Looks {
        let (ask, asks) = channel::<Key>();
        let known: Arc<Mutex<HashMap<Key, Option<Look>>>> = Arc::default();
        let found = known.clone();
        let run = move || {
            while let Ok(key) = asks.recv() {
                let look = store.of_file(&key.0, key.1, key.2).ok().map(|kept| {
                    let blocks = kept.blocks(key.3 as f64 / 1000.0, key.4 as f64 / 1000.0);
                    let of = blocks.clone().count();
                    Look { missing: kept.missing(blocks).len(), of, bytes: kept.bytes(), all: store.bytes() }
                });
                found.lock().unwrap_or_else(|e| e.into_inner()).insert(key, look);
            }
        };
        let spawned = std::thread::Builder::new().name("splice-parts-look".into()).spawn(run);
        Looks { ask: spawned.is_ok().then_some(ask), known, asked: HashMap::new() }
    }

    /// What was last seen of it (`Some(None)`: its file cannot be read); it is looked at again after a while.
    fn at(&mut self, key: Key, ctx: &egui::Context) -> Option<Option<Look>> {
        const AGAIN: Duration = Duration::from_secs(1);
        let mut known = self.known.lock().unwrap_or_else(|e| e.into_inner());
        if self.asked.len() > 500 {
            self.asked.clear();
            known.clear();
        }
        let seen = known.get(&key).copied();
        drop(known);
        if self.asked.get(&key).is_none_or(|t| t.elapsed() > AGAIN) {
            self.asked.insert(key.clone(), Instant::now());
            if let Some(a) = &self.ask {
                let _ = a.send(key);
            }
        }
        ctx.request_repaint_after(if seen.is_none() { Duration::from_millis(50) } else { AGAIN });
        seen
    }
}

/// A tool that waits for its works.
struct Waiter {
    tell: Sender<Over>,
    waits: Weak<()>,
    works: Vec<u64>,
}

pub struct State {
    store: Store,
    shared: Arc<Shared>,
    over: (Sender<Ended>, Receiver<Ended>),
    looks: Looks,
    tools: Vec<Waiter>,
    last: u64,
    #[doc(hidden)]
    pub net: Open,
}

impl Drop for State {
    fn drop(&mut self) {
        self.stop(|_| true);
    }
}

impl State {
    pub fn new(folder: PathBuf) -> State {
        let store = Store::new(folder);
        State {
            looks: Looks::new(store.clone()),
            store,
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
        self.looks.asked.clear();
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
                let _ = t.tell.send(Err("It was stopped. What is separated so far is kept.".into()));
            }
        }
        self.tools.retain(|t| !t.works.is_empty());
    }

    /// Puts stretches of files in the queue; their numbers.
    fn work(&mut self, stretches: Vec<Stretch>, models: PathBuf) -> Result<Vec<u64>, String> {
        let mut q = self.shared.lock();
        let mut ids = Vec::new();
        for (h, file) in stretches {
            let into = h.separate.into;
            let holds = |w: &&Work| w.file == file && w.into == into && w.from <= h.from && w.to >= h.to;
            // (One that is told to stop does not get there.)
            let now = q.now.as_ref().filter(|n| !n.stop.load(Ordering::Relaxed)).map(|n| &n.work);
            if let Some(there) = now.into_iter().chain(&q.works).find(holds) {
                ids.push(there.id);
                continue;
            }
            self.last += 1;
            ids.push(self.last);
            q.works.push_back(Work { id: self.last, media: h.media, file, into, from: h.from, to: h.to });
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
    let mut net = None;
    loop {
        let (work, stop) = {
            let mut q = shared.lock();
            q.now = None;
            let Some(work) = q.works.pop_front() else {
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
    let content = Content::of(&w.file).map_err(|e| unread(&e))?;
    let kept = store.of_content(&content, w.media.kind == MediaKind::Video, w.into);
    let blocks = kept.blocks(w.from, w.to);
    if kept.missing(blocks.clone()).is_empty() {
        return Ok(());
    }
    shared.wait(stop);
    let file = w.file.clone();
    let provider = MediaProvider::new(move |_| Some(file.clone()));
    let mut sound = provider
        .open(&w.media, None, kept.grid().rate)
        .map_err(|e| unread(&e))?
        .ok_or_else(|| format!("“{}” has no sound.", w.media.name))?;
    if net.as_ref().is_none_or(|(into, _)| *into != w.into) {
        // (The one before goes first: both would be in memory.)
        *net = None;
        *net = Some((w.into, open(w.into)?));
    }
    let Some((_, net)) = net else { return Err("There is no such model.".into()) };
    let same = || Content::of(&w.file).is_ok_and(|c| c.is(&content));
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
                if !self.has_pack(pack(into), Command::Separate(Do::Into(ids, into))) {
                    return Ok(());
                }
                let p = self.doc.project();
                let of = |(id, s): &(ClipId, Option<Separate>)| {
                    Some(Clip { separate: s.clone(), ..(**p.clip(id)?).clone() })
                };
                let stretches = self.heard_files(&set.iter().filter_map(of).collect::<Vec<_>>())?;
                self.set_separate(set)?;
                self.work_out(stretches).map(drop)
            }
            Do::Set(set) => self.set_separate(set),
            Do::Work(ids) => {
                let p = self.doc.project();
                let clips: Vec<Clip> = ids.iter().filter_map(|id| p.clip(id)).map(|c| (**c).clone()).collect();
                let stretches = self.heard_files(&clips)?;
                self.work_with_packs(stretches, Do::Work(ids))
            }
            Do::WorkAll => {
                let stretches = self.files_of(parts::heard(self.doc.project(), None, parts::AROUND))?;
                self.work_with_packs(stretches, Do::WorkAll)
            }
            Do::Stop => {
                if self.separate.busy() {
                    self.separate.stop(|_| true);
                    self.notify("What is separated so far is kept. “Work it out” goes on from there.");
                }
                Ok(())
            }
            Do::Clear(id) => {
                let clip = self.doc.project().clip(&id).map(|c| (**c).clone());
                for s in self.heard_files(clip.as_slice())? {
                    if self.separate.shared.lock().now.as_ref().is_some_and(|n| n.work.file == s.1) {
                        return Err(format!("“{}” is being separated. Stop that first.", s.0.media.name));
                    }
                    self.kept(&s).map_or(Ok(()), |k| k.clear()).map_err(|e| e.to_string())?;
                }
                self.separate.looks.asked.clear();
                Ok(())
            }
            Do::ClearAll => {
                if self.separate.busy() {
                    return Err("Sound is being separated. Stop that first.".into());
                }
                self.separate.store.clear().map_err(|e| e.to_string())?;
                self.separate.looks.asked.clear();
                Ok(())
            }
        }
    }

    /// Why a clip's sound cannot be taken apart, if so.
    pub(crate) fn why_not_separate(&self, c: &Clip) -> Option<&'static str> {
        let m = self.doc.project().media_of(c);
        if m.is_some_and(|m| m.nested_project.is_some()) {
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

    /// What clips hear with some seconds around it, and the files that is in.
    pub(crate) fn heard_files(&self, clips: &[Clip]) -> Result<Vec<Stretch>, String> {
        let p = self.doc.project();
        self.files_of(clips.iter().flat_map(|c| parts::heard_by(p, c, parts::AROUND)).collect())
    }

    fn files_of(&self, heard: Vec<Heard>) -> Result<Vec<Stretch>, String> {
        let find = |h: Heard| {
            let file =
                self.proxies.view().find(&h.media, self.doc.base_dir()).ok_or_else(|| {
                    format!("The file of “{}” is not here: its sound cannot be separated.", h.media.name)
                })?;
            Ok((h, file.path))
        };
        heard.into_iter().map(find).collect()
    }

    /// Works stretches out once the packs that takes are there; `again`: what is run then.
    fn work_with_packs(&mut self, stretches: Vec<Stretch>, again: Do) -> Result<(), String> {
        for into in [SeparateInto::Voice, SeparateInto::Music] {
            let some = stretches.iter().any(|(h, _)| h.separate.into == into);
            if some && !self.has_pack(pack(into), Command::Separate(again.clone())) {
                return Ok(());
            }
        }
        self.work_out(stretches).map(drop)
    }

    /// Works out what is not there; the numbers of the works.
    fn work_out(&mut self, stretches: Vec<Stretch>) -> Result<Vec<u64>, String> {
        self.separate.work(stretches, self.models.folder().to_path_buf())
    }

    /// The same for a tool: how it ended comes for as long as what it is given with is kept.
    pub(crate) fn work_out_for_tool(&mut self, stretches: Vec<Stretch>) -> Result<(Receiver<Over>, Arc<()>), String> {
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
        self.separate.store.of_file(file, h.media.kind == MediaKind::Video, h.separate.into).ok()
    }

    /// Whether all of these is worked out,
    pub(crate) fn are_there(&self, stretches: &[Stretch]) -> bool {
        let there = |s: &Stretch| self.kept(s).is_some_and(|k| k.missing(k.blocks(s.0.from, s.0.to)).is_empty());
        stretches.iter().all(there)
    }

    /// and how large the parts of their files are.
    pub(crate) fn parts_size(&self, stretches: &[Stretch]) -> u64 {
        let of = |s: &Stretch| Some(((s.1.clone(), s.0.separate.into), self.kept(s)?.bytes()));
        stretches.iter().filter_map(of).collect::<HashMap<_, _>>().values().sum()
    }

    /// What of a stretch is there, as it was last seen (`None`: not known yet; `Some(None)`: no file).
    pub(crate) fn look_at(&mut self, h: &Heard, ctx: &egui::Context) -> Option<Option<Look>> {
        let Some(file) = self.media_files.file(&h.media, self.doc.base_dir())? else { return Some(None) };
        let ms = |s: f64| (s * 1000.0).round() as i64;
        let key = (file.path, h.media.kind == MediaKind::Video, h.separate.into, ms(h.from), ms(h.to));
        self.separate.looks.at(key, ctx)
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
            s.looks.asked.clear();
            ctx.request_repaint();
            let mut tools = false;
            for t in s.tools.iter_mut().filter(|t| t.works.contains(&id)) {
                tools = true;
                t.works.retain(|w| *w != id);
                if over.is_err() || t.works.is_empty() {
                    t.works.clear();
                    let _ = t.tell.send(over.clone());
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
