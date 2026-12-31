//! The program monitor through `splice-engine`: the same render graph as the export, on the
//! application's device, drawn on a thread of its own so the interface never waits for it.
//!
//! [`EngineRenderer`] implements [`ProgramRenderer`] (see `splice-engine/README.md`, "Plugging
//! in the application"):
//!
//! * A render thread owns the [`Engine`] (made on the shared device) and, while playing, a
//!   [`PlaybackSession`] that decodes ahead in the play direction at the play rate. The
//!   interface hands it the frame it wants (only the newest request is kept) and presents each
//!   finished frame with one display pass; until a frame is ready the monitor keeps showing the
//!   previous one. Whatever the engine does (decoding, opening sources, the GPU driver compiling
//!   pipelines the first time they are used) happens off the interface thread.
//! * Frames are drawn into a small pool of linear-light textures on the shared device and handed
//!   back to the thread once a newer one is shown: no copies.
//! * The first frame warms the engine: it is drawn once more through a playback session (decode
//!   ahead, the playback path's pipelines), so the first play does not start cold.
//!   [`ProgramRenderer::warmed`] says when that is done.
//! * The thread never waits for the GPU driver's compiler either. A frame that lacks a pipeline is
//!   not shown: the picture before it stays (while playing it counts as dropped as it passes, though
//!   not against the playback resolution: [`Count::unmade`]), at rest it is drawn as soon as it can
//!   be, and after [`A_WHILE`] the monitor says so ([`ProgramRenderer::preparing`]); at once if
//!   something was hidden meanwhile that the picture before still shows. When it has nothing to
//!   draw the thread goes through the project ([`splice_engine::Walk`]) and has made ahead what
//!   its frames take.
//! * Media files are found as the application finds them ([`crate::proxies::View`]).
//! * Each frame's notices (features not rendered yet, offline files, fallbacks) are kept for the
//!   status line; a relinked file closes every source ([`Engine::release`]).
//! * Beside the program the thread draws what the panels ask for ([`Aux`]): the scopes of the
//!   frame (measured from the monitor target, at most every [`SCOPES_EVERY`] while playing), the
//!   multicam's angles ([`Engine::render_multicam`]), or the frame without a clip's grade (the
//!   colour page's before and after).

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use splice_engine::{
    Engine, EngineError, EngineOptions, FrameReport, GridReport, MulticamPosition, Notice, NoticeKind, PlaybackSession,
    PlaybackStats, SequenceId, Shape, Walk,
};
use splice_model::{Time, ValidProject};
use splice_render::wgpu;
use splice_render::{Encoding, ScopeData, ScopeSettings};

use crate::monitor::{GpuContext, MonitorView};
use crate::program::{Drawn, ProgramRenderer, RenderRequest};
use crate::proxies::View;
use crate::resolution::{Count, Resolution, drawn_size};

/// The project's folder, shared with the engine's media resolver.
pub type SharedBase = Arc<RwLock<Option<PathBuf>>>;

/// A media resolver that finds originals as the application does, against the project folder in
/// `base`, and never a proxy: what every export reads.
pub fn resolver(base: SharedBase) -> splice_engine::MediaResolver {
    Arc::new(move |m: &splice_model::schema::Media| {
        let base = base.read().ok().and_then(|b| b.clone());
        crate::document::resolve_media(m, base.as_deref()).filter(|f| !f.proxy).map(|f| f.path)
    })
}

/// While playing, scopes are measured at most this often (measuring waits for the GPU).
pub const SCOPES_EVERY: Duration = Duration::from_millis(100);

/// A picture that is not there after this is said to be on its way.
pub const A_WHILE: Duration = Duration::from_millis(500);
/// What is said then.
pub const PREPARING: &str = "preparing the picture…";
/// What is said at once when the picture on screen still shows what was hidden just now.
pub const NOT_HIDDEN: &str = "not hidden yet: preparing the picture…";

/// A picture at rest that could not be drawn for want of one of the graphics processor's programs is
/// asked for again by itself, a few times. After that its error stays.
#[derive(Debug, Default)]
pub struct Again {
    at: Option<Instant>,
    tries: u32,
}

impl Again {
    const TRIES: u32 = 3;

    /// It failed at `now`.
    pub fn failed(&mut self, now: Instant) {
        self.at = (self.tries < Again::TRIES).then(|| now + splice_render::PAUSE);
    }

    /// How long until it is asked for again (`None`: it is not).
    pub fn due_in(&self, now: Instant) -> Option<Duration> {
        self.at.map(|at| at.saturating_duration_since(now))
    }

    /// Whether to ask for it again now.
    pub fn take(&mut self, now: Instant) -> bool {
        let due = self.at.take_if(|at| now >= *at).is_some();
        self.tries += u32::from(due);
        due
    }
}

/// A second picture drawn with the program frame.
#[derive(Clone, Debug)]
pub enum Extra {
    /// The multicam's angles in a grid of this size.
    Multicam { position: MulticamPosition, size: (u32, u32) },
    /// The frame as `project` shows it (the program's project without a grade), at the
    /// program's size.
    Before { project: ValidProject },
}

impl Extra {
    fn same(&self, other: &Extra) -> bool {
        match (self, other) {
            (Extra::Multicam { position: a, size: x }, Extra::Multicam { position: b, size: y }) => a == b && x == y,
            (Extra::Before { project: a }, Extra::Before { project: b }) => ValidProject::ptr_eq(a, b),
            _ => false,
        }
    }
}

/// What the panels ask the render thread for beside the program frame.
#[derive(Clone, Debug, Default)]
pub struct Aux {
    /// Measure scopes of each frame.
    pub scopes: bool,
    pub extra: Option<Extra>,
    /// Show this clip's alpha matte (monitor only).
    pub matte: Option<splice_model::ClipId>,
    /// Show what this secondary correction of a clip selects (monitor only).
    pub selection: Option<(splice_model::ClipId, u8)>,
    /// Show what this clip's noise reduction takes out (monitor only).
    pub noise: Option<splice_model::ClipId>,
}

impl Aux {
    fn same(&self, other: &Aux) -> bool {
        self.scopes == other.scopes
            && self.matte == other.matte
            && self.selection == other.selection
            && self.noise == other.noise
            && match (&self.extra, &other.extra) {
                (None, None) => true,
                (Some(a), Some(b)) => a.same(b),
                _ => false,
            }
    }
}

/// The second picture of a frame.
pub struct ExtraFrame {
    pub texture: wgpu::Texture,
    /// The grid's tiles (a multicam), for labels and clicks.
    pub grid: Option<GridReport>,
    pub error: Option<String>,
}

/// What a frame was drawn for: the time, the project state, the size, playing or not.
#[derive(Clone)]
struct Key {
    time: Time,
    project: ValidProject,
    /// The size it is composed at, the monitor's it was made for, and how many times the
    /// pictures are halved ([`crate::resolution`]).
    size: (u32, u32),
    view: (u32, u32),
    halvings: u8,
    /// Proxies are shown where there are some.
    proxies: bool,
    playing: Option<f64>,
    /// Counts playbacks: what a frame drawn while playing belongs to.
    run: u64,
    /// The document it was asked for ([`ProgramRenderer::reset`] starts a new one): a frame of
    /// an earlier document is never shown.
    epoch: u64,
    /// Asked again for the same project and time ([`ProgramRenderer::redraw`]: what it reads
    /// outside the project changed, such as a finished stabilisation analysis).
    redraws: u64,
    aux: Aux,
}

impl Key {
    fn same(&self, other: &Key) -> bool {
        self.time == other.time
            && self.epoch == other.epoch
            && self.redraws == other.redraws
            && ValidProject::ptr_eq(&self.project, &other.project)
            && (self.size, self.view, self.halvings) == (other.size, other.view, other.halvings)
            && self.proxies == other.proxies
            && self.playing.is_some() == other.playing.is_some()
            && self.aux.same(&other.aux)
    }
}

/// What comes from the render thread.
enum Told {
    Done(Box<Done>),
    /// Playing: this timeline frame of a document's playback was not drawn, for want of a pipeline.
    Unmade {
        epoch: u64,
        run: u64,
        frame: i64,
    },
}

/// A finished frame from the render thread.
struct Done {
    key: Key,
    texture: wgpu::Texture,
    report: Result<FrameReport, String>,
    /// At rest: it, or the second picture, lacks a program that could not be made.
    refused: bool,
    ms: f64,
    /// Playing: its sources were ahead, and drawing it took little of its time on screen.
    room: bool,
    stats: Option<PlaybackStats>,
    scopes: Option<Arc<ScopeData>>,
    extra: Option<ExtraFrame>,
}

/// What the interface asks the render thread for.
#[derive(Default)]
struct Asks {
    /// The newest frame wanted (older ones are dropped unseen).
    frame: Option<Key>,
    /// Playback stopped: drop the playback session.
    stop: bool,
    /// A file changed: close every source.
    release: bool,
    /// The document closed: nothing is made ahead for it.
    close: bool,
    /// What files' pictures are like.
    known: Vec<(PathBuf, Shape)>,
    quit: bool,
    /// The project being drawn, and since when a frame with other camera RAW settings waits (and
    /// which).
    drawing: Option<ValidProject>,
    outdated: Option<(Instant, ValidProject)>,
    /// The drawing before this one was ended for that: this one may go on for as long as the
    /// settings go on changing. A decoder slower than they are still shows a picture now and then.
    patient: bool,
}

/// How long a maker's program goes on with RAW settings nobody wants any more: the monitor follows a
/// dragged one, unless a picture takes longer.
const OUTDATED: Duration = Duration::from_secs(1);

impl Asks {
    fn is_empty(&self) -> bool {
        self.frame.is_none() && !self.stop && !self.release && !self.close && self.known.is_empty() && !self.quit
    }
}

struct Shared {
    asks: Mutex<Asks>,
    wake: Condvar,
    warmed: AtomicBool,
    /// The RAW settings of the frame being drawn are not those wanted any more: a maker's program at
    /// work on it is ended.
    outdated: Arc<AtomicBool>,
    /// Nothing is left to draw or to look ahead at.
    idle: AtomicBool,
    /// Since when the frames asked for lack a pipeline.
    preparing: Mutex<Option<Instant>>,
    /// Whether the frame being drawn shows proxies (set by the render thread, for its resolver).
    proxies: AtomicBool,
    repaint: Mutex<Option<egui::Context>>,
}

impl Shared {
    fn repaint(&self) {
        if let Ok(r) = self.repaint.lock()
            && let Some(ctx) = r.as_ref()
        {
            ctx.request_repaint();
        }
    }

    fn prepares(&self, since: Option<Instant>) {
        if let Ok(mut p) = self.preparing.lock() {
            *p = since.map(|s| p.unwrap_or(s));
        }
    }
}

/// The program renderer on `splice-engine`, drawing on its own thread (see the module
/// documentation).
pub struct EngineRenderer {
    shared: Arc<Shared>,
    base: SharedBase,
    cache_bytes: usize,
    /// The render thread, once a monitor was drawn.
    thread: Option<Drawing>,
    started: bool,
    /// Pipelines are made before they are needed.
    ahead: bool,
    /// Whether a frame has been shown yet (the start-up time is logged once).
    first_shown: bool,
    done_rx: Option<Receiver<Told>>,
    recycle_tx: Option<Sender<wgpu::Texture>>,
    /// The frame on screen (its texture is handed back when a newer one is shown).
    shown: Option<Done>,
    /// The last frame asked for.
    asked: Option<Key>,
    notices: Vec<Notice>,
    epoch: u64,
    redraws: u64,
    /// Finds media files instead of the application's lookup (tests: a slow source).
    resolver: Option<splice_engine::MediaResolver>,
    /// The stabilisation analyses (shared with the panel).
    stabilizer: Option<Arc<splice_engine::stabilize::Stabilizer>>,
    /// What masks made from the picture read (shared with the panel).
    maps: Option<Arc<splice_engine::maps::Maps>>,
    aux: Aux,
    /// The newest scopes measured (kept while frames without them are shown).
    scopes: Option<Arc<ScopeData>>,
    /// Counts scope measurements taken in (the scopes panel redraws on a change).
    pub scopes_seen: u64,
    /// The newest second picture's grid (a multicam).
    grid: Option<GridReport>,
    extra_error: Option<String>,
    /// The second picture on screen (its texture goes back to the pool when replaced).
    extra_shown: Option<wgpu::Texture>,
    /// How much of the picture is drawn, playing and paused.
    resolution: (Resolution, Resolution),
    /// Where proxies are, and whether to show them.
    proxies: (Arc<View>, bool),
    run: u64,
    count: Count,
    again: Again,
    /// Whether the picture on screen shows what was hidden since: for its project and time, and
    /// the project asked for.
    open: RefCell<Option<(ValidProject, Time, ValidProject, bool)>>,
}

/// A renderer's thread. Whoever drops it waits until the frame it draws is over, [`LEAVES`] at most:
/// for the end of the program, never while the interface goes on.
pub struct Drawing(Option<JoinHandle<()>>);

impl Drawing {
    pub fn is_over(&self) -> bool {
        self.0.as_ref().is_none_or(JoinHandle::is_finished)
    }

    fn wait(&mut self, until: Instant) {
        let Some(thread) = self.0.take() else { return };
        while !thread.is_finished() {
            if Instant::now() > until {
                log::warn!("a monitor's frame was still being drawn after {} s", LEAVES.as_secs());
                return;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        let _ = thread.join();
    }
}

impl Drop for Drawing {
    fn drop(&mut self) {
        self.wait(Instant::now() + LEAVES);
    }
}

/// What still draws for renderers that are gone, while the interface goes on. Its end waits for them,
/// all together no longer than for one.
#[derive(Default)]
pub(crate) struct Leaving(Vec<Drawing>);

impl Leaving {
    pub fn take(&mut self, mut renderer: EngineRenderer) {
        self.0.retain(|d| !d.is_over());
        self.0.extend(renderer.leave());
    }
}

impl Drop for Leaving {
    fn drop(&mut self) {
        let until = Instant::now() + LEAVES;
        self.0.iter_mut().for_each(|d| d.wait(until));
    }
}

/// How long the end of a renderer waits for the frame being drawn. The process ends after it, and
/// takes the graphics driver's libraries down: a thread that still draws can crash in them (seen
/// once in a test program: a SIGSEGV in LLVM under lavapipe). A file on a drive that does not
/// answer holds the program no longer than this.
const LEAVES: Duration = Duration::from_secs(5);

impl Drop for EngineRenderer {
    fn drop(&mut self) {
        drop(self.leave());
    }
}

impl EngineRenderer {
    /// Nothing more is drawn. What is still at it, for whoever does not want to wait for that now.
    pub(crate) fn leave(&mut self) -> Option<Drawing> {
        if let Ok(mut a) = self.shared.asks.lock() {
            a.quit = true;
        }
        self.shared.outdated.store(true, Ordering::Relaxed);
        self.shared.wake.notify_all();
        self.thread.take()
    }

    /// A renderer whose engine keeps up to `cache_mib` MiB of decoded frames.
    pub fn new(cache_mib: usize) -> EngineRenderer {
        EngineRenderer {
            shared: Arc::new(Shared {
                asks: Mutex::new(Asks::default()),
                wake: Condvar::new(),
                warmed: AtomicBool::new(false),
                outdated: Default::default(),
                idle: AtomicBool::new(false),
                preparing: Mutex::new(None),
                proxies: AtomicBool::new(false),
                repaint: Mutex::new(None),
            }),
            base: Arc::new(RwLock::new(None)),
            cache_bytes: cache_mib.max(64) << 20,
            thread: None,
            started: false,
            ahead: true,
            first_shown: false,
            done_rx: None,
            recycle_tx: None,
            shown: None,
            asked: None,
            stabilizer: None,
            maps: None,
            notices: Vec::new(),
            epoch: 0,
            redraws: 0,
            resolver: None,
            aux: Aux::default(),
            scopes: None,
            scopes_seen: 0,
            grid: None,
            extra_error: None,
            extra_shown: None,
            resolution: Default::default(),
            proxies: Default::default(),
            run: 0,
            count: Count::default(),
            again: Again::default(),
            open: RefCell::new(None),
        }
    }

    /// One beside the program's (the source monitor's): pipelines are made ahead for the program
    /// only.
    pub fn beside(cache_mib: usize) -> EngineRenderer {
        let mut r = EngineRenderer::new(cache_mib);
        r.ahead = false;
        r
    }

    /// A renderer whose engine finds media files through `resolver` (tests).
    pub fn with_resolver(cache_mib: usize, resolver: splice_engine::MediaResolver) -> EngineRenderer {
        let mut r = EngineRenderer::new(cache_mib);
        r.resolver = Some(resolver);
        r
    }

    fn start(&mut self, ctx: &GpuContext) {
        if self.started {
            return;
        }
        self.started = true;
        let (done_tx, done_rx) = channel();
        let (recycle_tx, recycle_rx) = channel();
        self.done_rx = Some(done_rx);
        self.recycle_tx = Some(recycle_tx);
        let gpu = ctx.gpu.clone();
        let shared = self.shared.clone();
        let ahead = self.ahead;
        let seen = {
            let shared = self.shared.clone();
            self.proxies.0.resolver(self.base.clone(), move || shared.proxies.load(Ordering::Relaxed))
        };
        let stand_ins = {
            let shared = self.shared.clone();
            self.proxies.0.stand_ins(self.base.clone(), move || shared.proxies.load(Ordering::Relaxed))
        };
        let options = EngineOptions {
            raw_stand_ins: self.resolver.is_none().then_some(stand_ins),
            resolver: Some(self.resolver.clone().unwrap_or(seen)),
            originals: self.resolver.is_none().then(|| resolver(self.base.clone())),
            cache_bytes: self.cache_bytes,
            // The SDR viewing rule: the monitor shows what a display shows of the export.
            monitor: splice_engine::MonitorLight::Display,
            stabilize_store: self.stabilizer.as_ref().map(|s| s.store().root().to_path_buf()),
            stabilizer: self.stabilizer.clone(),
            maps: self.maps.clone(),
            ..Default::default()
        };
        let spawned = std::thread::Builder::new()
            .name("splice-program".into())
            .spawn(move || render_thread(gpu, options, shared, done_tx, recycle_rx, ahead));
        match spawned {
            Ok(t) => self.thread = Some(Drawing(Some(t))),
            Err(e) => log::error!("could not start the program monitor's render thread: {e}"),
        }
    }

    fn ask(&mut self, f: impl FnOnce(&mut Asks)) {
        if let Ok(mut a) = self.shared.asks.lock() {
            f(&mut a);
            self.shared.idle.store(false, Ordering::Release);
        }
        self.shared.wake.notify_one();
    }

    /// Ends the drawing of a frame whose RAW settings have been others for a while.
    fn end_outdated(&self) {
        let Ok(mut a) = self.shared.asks.lock() else { return };
        let (Some(drawing), Some(wanted)) = (&a.drawing, &a.frame) else { return };
        if a.outdated.is_none() && !raw_differs(drawing, &wanted.project) {
            return;
        }
        let wanted = wanted.project.clone();
        let again = a.patient && a.outdated.as_ref().is_some_and(|(_, p)| raw_differs(p, &wanted));
        if again || a.outdated.is_none() {
            a.outdated = Some((Instant::now(), wanted));
        }
        let since = a.outdated.as_ref().map_or_else(Instant::now, |(at, _)| *at);
        let left = OUTDATED.saturating_sub(since.elapsed());
        if left.is_zero() {
            self.shared.outdated.store(true, Ordering::Relaxed);
        } else if let Ok(r) = self.shared.repaint.lock()
            && let Some(ctx) = r.as_ref()
        {
            ctx.request_repaint_after(left);
        }
    }

    fn recycle(&self, t: wgpu::Texture) {
        if let Some(tx) = &self.recycle_tx {
            let _ = tx.send(t);
        }
    }

    /// Takes in finished frames: the newest is shown, older ones go back to the pool.
    fn take(&mut self, ctx: &GpuContext, view: &mut MonitorView, extra_view: Option<&mut MonitorView>) {
        let Some(rx) = &self.done_rx else { return };
        let mut newest: Option<Box<Done>> = None;
        let mut olds = Vec::new();
        // The last frame that was not drawn, before the newest one that was, and after it.
        let (mut before, mut after) = (None, None);
        while let Ok(told) = rx.try_recv() {
            let mut d = match told {
                Told::Done(d) => d,
                Told::Unmade { epoch, run, frame } => {
                    after = ((epoch, run) == (self.epoch, self.run)).then_some((run, frame));
                    continue;
                }
            };
            before = after.take().or(before);
            // A frame of an earlier document (asked before New or Open) is never shown.
            let current = d.key.epoch == self.epoch;
            if current && let Some(s) = d.scopes.take() {
                self.scopes = Some(s);
                self.scopes_seen += 1;
            }
            let replaced = if current { newest.replace(d) } else { Some(d) };
            if let Some(old) = replaced {
                olds.push(old);
            }
        }
        for old in olds {
            self.recycle(old.texture);
            if let Some(x) = old.extra {
                self.recycle(x.texture);
            }
        }
        let now = Instant::now();
        if let Some((run, frame)) = before.or(after.filter(|_| newest.is_none())) {
            self.count.unmade(now, run, frame);
        }
        let Some(mut done) = newest else { return };
        if let Some(rate) = done.key.playing.filter(|_| done.key.run == self.run) {
            match &done.report {
                Ok(r) => self.count.picture(now, self.run, rate, r.frame, r.repeated, done.room),
                // Not shown, so dropped; no smaller one would have been drawn.
                Err(_) => {
                    let frame = done.key.project.frame_rate.frame_floor(done.key.time);
                    self.count.unmade(now, self.run, frame);
                }
            }
        }
        if let Some((run, frame)) = after {
            self.count.unmade(now, run, frame);
        }
        if let Some(x) = done.extra.take() {
            match extra_view {
                Some(v) if x.error.is_none() => v.present_from(ctx, &x.texture, 0.0),
                Some(v) => v.clear(ctx),
                None => {}
            }
            self.grid = x.grid;
            self.extra_error = x.error;
            if let Some(old) = self.extra_shown.replace(x.texture) {
                self.recycle(old);
            }
        } else if done.key.aux.extra.is_none() {
            self.grid = None;
            self.extra_error = None;
        }
        match &done.report {
            Ok(_) => view.present_from(ctx, &done.texture, done.ms),
            // A failed render leaves an older frame in the reused texture: show black (its
            // reason is in the status line), never stale pixels.
            Err(_) => view.clear(ctx),
        }
        if !self.first_shown {
            self.first_shown = true;
            log::info!(target: "splice_app::startup", "first program picture {} ms after start", crate::about::uptime_ms());
        }
        self.notices = done.report.as_ref().map(|r| r.notices.clone()).unwrap_or_default();
        if done.refused && self.asked.as_ref().is_some_and(|k| k.same(&done.key)) {
            self.again.failed(now);
        }
        // The display pass that reads the old frame is submitted: its texture can be reused.
        if let Some(old) = self.shown.replace(*done) {
            self.recycle(old.texture);
        }
    }

    /// What the panels want drawn beside the program from now on.
    fn aux_set(&mut self, aux: Aux) {
        if !aux.scopes {
            self.scopes = None;
        }
        self.aux = aux;
    }

    /// The newest scopes measured, if the scopes are on.
    fn scopes_now(&self) -> Option<Arc<ScopeData>> {
        self.scopes.clone()
    }

    /// The multicam grid on screen and why the second picture failed, if it did.
    fn grid_now(&self) -> (Option<&GridReport>, Option<&str>) {
        (self.grid.as_ref(), self.extra_error.as_deref())
    }

    /// Whether the frame on screen has a title from before the computer's fonts were read, and
    /// they are now.
    fn late(&self) -> bool {
        splice_engine::title::waiting(&self.notices) && splice_engine::fonts::fonts().ready().is_some()
    }

    /// Whether the picture on screen shows a part that is hidden in the project asked for.
    fn shows_hidden(&self) -> bool {
        let (Some(d), Some(asked)) = (self.shown.as_ref().filter(|d| d.report.is_ok()), &self.asked) else {
            return false;
        };
        let (was, now) = (&d.key.project, &asked.project);
        if ValidProject::ptr_eq(was, now) {
            return false;
        }
        let mut open = self.open.borrow_mut();
        let known = open
            .as_ref()
            .filter(|(a, t, b, _)| ValidProject::ptr_eq(a, was) && *t == d.key.time && ValidProject::ptr_eq(b, now));
        if let Some((.., shows)) = known {
            return *shows;
        }
        let shows = splice_engine::secondary::hides_more(was, now, d.key.time);
        *open = Some((was.clone(), d.key.time, now.clone(), shows));
        shows
    }

    /// Like [`ProgramRenderer::render`], presenting the second picture (if asked) in `extra`.
    fn render_both(
        &mut self,
        ctx: &GpuContext,
        req: &RenderRequest<'_>,
        view: &mut MonitorView,
        extra: Option<&mut MonitorView>,
    ) -> Drawn {
        let Some(shown) = view.size() else { return Drawn::Waiting };
        if let Ok(mut b) = self.base.write()
            && b.as_deref() != req.base
        {
            *b = req.base.map(Path::to_path_buf);
        }
        self.start(ctx);
        self.take(ctx, view, extra);
        // (Once: the frame on screen is from before the last time.)
        if self.late() && self.shown.as_ref().is_some_and(|d| d.key.redraws == self.redraws) {
            self.redraws += 1;
        }
        let again = self.again.take(Instant::now());
        self.redraws += u64::from(again);
        let playing = req.playing.filter(|r| *r != 0.0 && r.is_finite());
        if playing.is_some() {
            self.count.play(Instant::now(), self.run);
        }
        let halvings = match (playing.is_some(), self.resolution) {
            (true, (Resolution::Automatic, _)) => self.count.automatic,
            (true, (r, _)) | (false, (_, r)) => r.halvings(),
        };
        let key = Key {
            time: req.time,
            project: req.project.clone(),
            size: drawn_size(shown, (req.project.width, req.project.height), halvings),
            view: shown,
            halvings,
            proxies: self.proxies.1,
            playing,
            run: self.run,
            epoch: self.epoch,
            redraws: self.redraws,
            aux: self.aux.clone(),
        };
        if !self.asked.as_ref().is_some_and(|k| k.same(&key)) {
            if !again {
                self.again = Again::default();
            }
            self.asked = Some(key.clone());
            self.ask(|a| a.frame = Some(key.clone()));
        }
        self.end_outdated();
        match &self.shown {
            // The frame asked for is on screen.
            Some(d) if d.key.same(&key) => drawn(d),
            // While playing the newest finished frame is the picture (the next is on its way).
            Some(d) if playing.is_some() && d.key.view == shown => drawn(d),
            // Still drawing: the previous picture stays.
            _ => Drawn::Waiting,
        }
    }
}

/// Whether a clip has other camera RAW settings in `b` than in `a`.
fn raw_differs(a: &ValidProject, b: &ValidProject) -> bool {
    !ValidProject::ptr_eq(a, b)
        && b.clips.iter().any(|c| a.clip(&c.id).is_some_and(|o| !Arc::ptr_eq(o, c) && o.raw_settings != c.raw_settings))
}

/// Textures by size, handed out and taken back (a frame and its second picture each take one).
struct Pool {
    sizes: std::collections::HashMap<(u32, u32), (Vec<wgpu::Texture>, usize)>,
}

impl Pool {
    /// At most this many textures of one size (on screen, on their way, being drawn).
    const PER_SIZE: usize = 6;

    fn put(&mut self, t: wgpu::Texture) {
        // A size no longer drawn is dropped.
        if let Some(e) = self.sizes.get_mut(&(t.width(), t.height())) {
            e.0.push(t);
        }
    }

    /// Keeps only these sizes.
    fn keep(&mut self, sizes: &[(u32, u32)]) {
        self.sizes.retain(|s, _| sizes.contains(s));
        for s in sizes {
            self.sizes.entry(*s).or_insert_with(|| (Vec::new(), 0));
        }
    }

    fn get(
        &mut self,
        gpu: &splice_render::Gpu,
        size: (u32, u32),
        recycle: &Receiver<wgpu::Texture>,
    ) -> Option<wgpu::Texture> {
        for t in recycle.try_iter() {
            self.put(t);
        }
        loop {
            let e = self.sizes.entry(size).or_insert_with(|| (Vec::new(), 0));
            if let Some(t) = e.0.pop() {
                return Some(t);
            }
            if e.1 < Self::PER_SIZE {
                e.1 += 1;
                return frame_texture(gpu, size.0, size.1);
            }
            // Every texture is on screen or on its way: wait for one to come back.
            match recycle.recv() {
                Ok(t) => self.put(t),
                Err(_) => return None,
            }
        }
    }
}

/// What the monitor shows for a frame the engine drew.
pub fn drawn_from(report: &FrameReport) -> Drawn {
    if report.layers > 0 {
        return Drawn::Picture;
    }
    // Nothing drawn: a gap, unless clips were there but offline (the engine draws nothing for
    // an offline file and says so).
    let offline: Vec<String> = report
        .notices
        .iter()
        .filter_map(|n| match &n.kind {
            NoticeKind::Warning(w) | NoticeKind::Adrift(w) if n.clip.is_some() => Some(w.clone()),
            _ => None,
        })
        .collect();
    match offline.first() {
        Some(w) => Drawn::Unavailable(w.clone()),
        None => Drawn::Black,
    }
}

fn drawn(done: &Done) -> Drawn {
    match &done.report {
        Ok(r) => drawn_from(r),
        Err(e) => Drawn::Unavailable(e.clone()),
    }
}

/// A linear-light texture the engine can draw into and the monitor can read.
fn frame_texture(gpu: &splice_render::Gpu, w: u32, h: u32) -> Option<wgpu::Texture> {
    splice_render::Compositor::target(gpu, w, h).ok()
}

fn render_thread(
    gpu: Arc<splice_render::Gpu>,
    options: EngineOptions,
    shared: Arc<Shared>,
    done: Sender<Told>,
    recycle: Receiver<wgpu::Texture>,
    ahead: bool,
) {
    let mut engine = Engine::new(&gpu, options);
    engine.set_waits(false);
    engine.set_outdated(shared.outdated.clone());
    let mut walk = Walk::default();
    let mut proxies = false;
    // The frame asked for last, if it lacked a pipeline and is at rest.
    let mut again: Option<Key> = None;
    let mut session: Option<PlaybackSession> = None;
    let mut pool = Pool { sizes: Default::default() };
    let mut last_scopes: Option<Instant> = None;
    loop {
        let key = {
            let Ok(mut a) = shared.asks.lock() else { return };
            loop {
                if a.quit {
                    drop(a);
                    if ahead {
                        walk.stop(&gpu);
                    }
                    return;
                }
                if a.close {
                    a.close = false;
                    again = None;
                    if ahead {
                        walk.stop(&gpu);
                    }
                }
                a.known.drain(..).for_each(|(path, shape)| engine.know(&path, shape));
                if a.release {
                    a.release = false;
                    session = None;
                    engine.release();
                }
                if a.stop {
                    a.stop = false;
                    session = None;
                }
                if let Some(k) = a.frame.take() {
                    again = None;
                    (a.drawing, a.outdated) = (Some(k.project.clone()), None);
                    a.patient = shared.outdated.swap(false, Ordering::Relaxed);
                    break k;
                }
                if again.is_some() {
                    if engine.can_go_on(&gpu) {
                        break again.take().expect("checked");
                    }
                    a = match shared.wake.wait_timeout(a, Duration::from_millis(5)) {
                        Ok((a, _)) => a,
                        Err(_) => return,
                    };
                    continue;
                }
                // Nothing to draw: one more look ahead, and back to what is asked.
                drop(a);
                let more = ahead && walk.step(&mut engine, &gpu);
                a = match shared.asks.lock() {
                    Ok(a) => a,
                    Err(_) => return,
                };
                if more || !a.is_empty() {
                    continue;
                }
                shared.idle.store(true, Ordering::Release);
                a = match shared.wake.wait(a) {
                    Ok(a) => a,
                    Err(_) => return,
                };
            }
        };
        let size = key.size;
        let extra_size = match &key.aux.extra {
            Some(Extra::Multicam { size, .. }) => *size,
            _ => size,
        };
        // Textures of other sizes are dropped as they come back.
        pool.keep(&[size, extra_size]);
        let Some(texture) = pool.get(&gpu, size, &recycle) else { return };
        let started = Instant::now();
        let project: &splice_model::schema::Project = &key.project;
        engine.set_matte_view(key.aux.matte.clone());
        engine.set_reduce(key.halvings);
        engine.stop_raw_on(splice_raw::bridge::pool().until_ended());
        shared.proxies.store(key.proxies, Ordering::Relaxed);
        engine.set_selection_view(key.aux.selection.clone());
        engine.set_noise_view(key.aux.noise.clone());
        // (What is drawn beside a playing picture too.)
        engine.set_quick_denoise(key.playing.is_some());
        engine.set_captions(true);
        let result = match key.playing {
            Some(rate) => {
                let s = session.get_or_insert_with(|| {
                    let mut s = PlaybackSession::new(SequenceId::Main, rate);
                    s.hold_late = true;
                    s
                });
                s.set_rate(rate);
                s.render(&mut engine, &gpu, project, key.time, &texture)
            }
            None => {
                session = None;
                engine.render(&gpu, project, &SequenceId::Main, key.time, &texture)
            }
        };
        let ms = started.elapsed().as_secs_f64() * 1e3;
        let ok = result.is_ok();
        // Whatever lacks a pipeline is not shown: the picture before it stays.
        let mut late = matches!(result, Err(EngineError::Preparing));
        let mut ended = matches!(result, Err(EngineError::Cancelled));
        let extra = match &key.aux.extra {
            None => None,
            Some(_) if late || ended => None,
            Some(x) => {
                let Some(t) = pool.get(&gpu, extra_size, &recycle) else { return };
                let (grid, error) = match x {
                    Extra::Multicam { position, .. } => {
                        let r = match (key.playing, session.as_mut()) {
                            (Some(_), Some(s)) => s.render_multicam(&mut engine, &gpu, project, position, &t),
                            _ => engine.render_multicam(
                                &gpu,
                                project,
                                &SequenceId::Main,
                                position,
                                key.playing.is_some(),
                                &t,
                            ),
                        };
                        late |= matches!(r, Err(EngineError::Preparing));
                        ended |= matches!(r, Err(EngineError::Cancelled));
                        match r {
                            Ok(g) => (Some(g), None),
                            Err(e) => (None, Some(e.to_string())),
                        }
                    }
                    Extra::Before { project: before } => {
                        // Always in normal view (the eyedropper samples the picture, not a matte),
                        // on a transparent background: the eyedropper refuses a spot the clip
                        // does not cover (`effects-ui.js` reads its probe canvas's alpha). Shown
                        // as the "before" picture it is drawn over black as before.
                        engine.set_matte_view(None);
                        engine.set_selection_view(None);
                        engine.set_noise_view(None);
                        engine.set_captions(false);
                        let opaque = !engine.transparent_background();
                        engine.set_transparent_background(true);
                        // Playing, from the same decoders and the same (perhaps late) pictures.
                        let drawn = match (key.playing, session.as_mut()) {
                            (Some(_), Some(s)) => s.render(&mut engine, &gpu, before, key.time, &t),
                            _ => engine.render(&gpu, before, &SequenceId::Main, key.time, &t),
                        };
                        engine.set_transparent_background(!opaque);
                        late |= matches!(drawn, Err(EngineError::Preparing));
                        ended |= matches!(drawn, Err(EngineError::Cancelled));
                        match drawn {
                            Ok(_) => (None, None),
                            Err(e) => (None, Some(e.to_string())),
                        }
                    }
                };
                Some(ExtraFrame { texture: t, grid, error })
            }
        };
        if ended {
            // (A newer one is waiting: that is what ended it.)
            pool.put(texture);
            extra.into_iter().for_each(|x| pool.put(x.texture));
            continue;
        }
        if late {
            pool.put(texture);
            extra.into_iter().for_each(|x| pool.put(x.texture));
            shared.prepares(Some(started));
            if key.playing.is_some() {
                let frame = project.frame_rate.frame_floor(key.time);
                if done.send(Told::Unmade { epoch: key.epoch, run: key.run, frame }).is_err() {
                    return;
                }
                if ahead {
                    look_ahead(&mut walk, &mut engine, &gpu, &key);
                }
            } else {
                again = Some(key);
            }
            shared.repaint();
            continue;
        }
        shared.prepares(None);
        let refused = engine.take_refused() && key.playing.is_none();
        let due = key.playing.is_none() || last_scopes.is_none_or(|t| t.elapsed() >= SCOPES_EVERY);
        let scopes = if key.aux.scopes && ok && due {
            last_scopes = Some(Instant::now());
            let settings = ScopeSettings {
                columns: 256,
                levels: 256,
                vector_cells: 128,
                max_samples: (480, 270),
                // The monitor target holds what a BT.1886 display shows.
                display_light: true,
            };
            // They measure the picture without the captions over it.
            let at = project.frame_rate.frames(project.frame_rate.frame_floor(key.time));
            let over = splice_model::edit::caption_style::on_screen(project, at).next().is_some();
            let clean = if over && key.aux.matte.is_none() && key.aux.noise.is_none() {
                let Some(t) = pool.get(&gpu, size, &recycle) else { return };
                engine.set_captions(false);
                match engine.render(&gpu, project, &SequenceId::Main, key.time, &t) {
                    Ok(_) => Some(t),
                    Err(_) => {
                        pool.put(t);
                        None
                    }
                }
            } else {
                None
            };
            let measured = engine.scopes(&gpu, clean.as_ref().unwrap_or(&texture), Encoding::Linear, settings);
            clean.into_iter().for_each(|t| pool.put(t));
            match measured {
                Ok(d) => Some(Arc::new(d)),
                Err(e) => {
                    log::warn!("scopes: {e}");
                    None
                }
            }
        } else {
            None
        };
        let stats = session.as_ref().map(PlaybackSession::stats);
        // (With the second picture and the scopes, which its time on screen must do for too.)
        let slot = 1.0 / (project.frame_rate.as_f64() * key.playing.unwrap_or(1.0).abs().clamp(0.01, 1.0));
        let room = session.as_ref().is_some_and(|s| has_room(s, started.elapsed(), slot));
        let frame = Done {
            key: key.clone(),
            texture,
            report: result.map_err(|e| e.to_string()),
            refused,
            ms,
            room,
            stats,
            scopes,
            extra,
        };
        if done.send(Told::Done(Box::new(frame))).is_err() {
            return;
        }
        shared.repaint();
        if ok && ahead {
            if std::mem::replace(&mut proxies, key.proxies) != key.proxies {
                // (Other files.)
                walk = Walk::default();
            }
            look_ahead(&mut walk, &mut engine, &gpu, &key);
        }
        if ok && !shared.warmed.load(Ordering::Acquire) {
            // Warm the playback path once, on a texture of its own (dropped after).
            if let Some(scratch) = frame_texture(&gpu, size.0, size.1) {
                let mut warm = PlaybackSession::new(SequenceId::Main, 1.0);
                let _ = warm.render(&mut engine, &gpu, project, key.time, &scratch);
                let _ = gpu.device.poll(wgpu::PollType::Wait { submission_index: None, timeout: None });
            }
            shared.warmed.store(true, Ordering::Release);
            shared.repaint();
        }
    }
}

fn look_ahead(walk: &mut Walk, engine: &mut Engine, gpu: &splice_render::Gpu, key: &Key) {
    walk.follow(&key.project, key.time, (key.size, key.halvings));
    if let Some(rate) = key.playing {
        walk.play(engine, gpu, key.time, rate);
    }
}

/// Whether a picture that is on screen for `slot` seconds and took `took` to make left room for a
/// larger one: in the drawing, and in the decoding, whose decoders are ahead of it.
pub fn has_room(session: &PlaybackSession, took: Duration, slot: f64) -> bool {
    session.is_ahead() && took.as_secs_f64() < slot * crate::resolution::ROOM
}

impl ProgramRenderer for EngineRenderer {
    fn name(&self) -> &'static str {
        "render engine"
    }

    fn render(&mut self, ctx: &GpuContext, req: &RenderRequest<'_>, view: &mut MonitorView) -> Drawn {
        self.render_both(ctx, req, view, None)
    }

    fn render_with(
        &mut self,
        ctx: &GpuContext,
        req: &RenderRequest<'_>,
        view: &mut MonitorView,
        extra: Option<&mut MonitorView>,
    ) -> Drawn {
        self.render_both(ctx, req, view, extra)
    }

    fn set_aux(&mut self, aux: Aux) {
        self.aux_set(aux);
    }

    fn redraw(&mut self) {
        self.redraws += 1;
    }

    fn set_stabilizer(&mut self, s: &Arc<splice_engine::stabilize::Stabilizer>) {
        if !self.started {
            self.stabilizer = Some(s.clone());
        }
    }

    fn set_maps(&mut self, m: &Arc<splice_engine::maps::Maps>) {
        if !self.started {
            self.maps = Some(m.clone());
        }
    }

    fn placement(&self, clip: &splice_model::ClipId) -> Option<splice_engine::Placement> {
        let report = self.shown.as_ref()?.report.as_ref().ok()?;
        report.placed.iter().find(|p| &p.clip == clip).cloned()
    }

    fn raw_refused(&self, clip: &splice_model::ClipId) -> Vec<&'static str> {
        let report = self.shown.as_ref().and_then(|d| d.report.as_ref().ok());
        let of = report.and_then(|r| r.raw_refused.iter().find(|(c, _)| c == clip));
        of.map(|(_, keys)| keys.clone()).unwrap_or_default()
    }

    fn source_frame(&self, clip: &splice_model::ClipId) -> Option<(PathBuf, u64)> {
        let report = self.shown.as_ref()?.report.as_ref().ok()?;
        report.sources.iter().find(|(c, ..)| *c == **clip).map(|(_, f, n)| (f.into(), *n))
    }

    fn scopes(&self) -> Option<(Arc<ScopeData>, u64)> {
        self.scopes_now().map(|s| (s, self.scopes_seen))
    }

    fn grid(&self) -> (Option<&GridReport>, Option<&str>) {
        self.grid_now()
    }

    fn extra_ready(&self) -> bool {
        self.extra_shown.is_some()
    }

    fn counted(&self) -> (u64, u64) {
        (self.count.shown, self.count.dropped)
    }

    fn set_resolution(&mut self, playing: Resolution, paused: Resolution) {
        // Chosen anew, Automatic starts from the whole picture.
        if playing != self.resolution.0 {
            self.count.choose();
        }
        self.resolution = (playing, paused);
    }

    fn set_proxies(&mut self, view: &Arc<View>, on: bool) {
        self.proxies = (view.clone(), on);
    }

    fn halvings(&self) -> u8 {
        self.shown.as_ref().map_or(0, |d| d.key.halvings)
    }

    fn stop(&mut self) {
        self.run += 1;
        self.ask(|a| a.stop = true);
    }

    fn reset(&mut self) {
        self.epoch += 1;
        self.run += 1;
        self.count.reset();
        self.again = Again::default();
        *self.open.borrow_mut() = None;
        self.asked = None;
        self.notices.clear();
        self.scopes = None;
        self.grid = None;
        self.extra_error = None;
        if let Some(old) = self.shown.take() {
            self.recycle(old.texture);
        }
        if let Some(old) = self.extra_shown.take() {
            self.recycle(old);
        }
        self.ask(|a| {
            a.frame = None;
            a.stop = true;
            a.close = true;
        });
        self.shared.prepares(None);
    }

    fn shown(&self) -> Option<(Time, bool)> {
        self.shown.as_ref().map(|d| (d.key.time, d.key.playing.is_some()))
    }

    fn forget(&mut self, _path: &Path) {
        self.asked = None;
        // (The frame on screen was drawn from what the file was.)
        self.redraws += 1;
        self.ask(|a| a.release = true);
    }

    fn notices(&self) -> &[Notice] {
        &self.notices
    }

    fn preparing(&self) -> Option<&'static str> {
        let since = (*self.shared.preparing.lock().ok()?)?;
        if self.shows_hidden() {
            return Some(NOT_HIDDEN);
        }
        (since.elapsed() > A_WHILE).then_some(PREPARING)
    }

    fn tries_again(&self) -> Option<Duration> {
        self.again.due_in(Instant::now())
    }

    fn idle(&self) -> bool {
        self.shared.idle.load(Ordering::Acquire)
    }

    fn know(&mut self, path: &Path, shape: &Shape) {
        self.ask(|a| a.known.push((path.to_path_buf(), shape.clone())));
    }

    fn playback_stats(&self) -> Option<PlaybackStats> {
        self.shown.as_ref().and_then(|d| d.stats)
    }

    fn warmed(&self) -> bool {
        self.shared.warmed.load(Ordering::Acquire)
    }

    fn set_waker(&mut self, ctx: &egui::Context) {
        if let Ok(mut r) = self.shared.repaint.lock()
            && r.is_none()
        {
            *r = Some(ctx.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_end_waits_for_all_that_still_draws_no_longer_than_for_one() {
        let (go, gone) = channel::<()>();
        let gone = Arc::new(Mutex::new(gone));
        let hangs = || {
            let gone = gone.clone();
            Drawing(Some(std::thread::spawn(move || gone.lock().unwrap().recv().unwrap_or_default())))
        };
        let since = Instant::now();
        drop(Leaving(vec![hangs(), hangs(), hangs()]));
        let took = since.elapsed();
        assert!(took >= LEAVES && took < 2 * LEAVES, "{took:?}");
        drop(go);
    }

    #[test]
    fn a_picture_at_rest_is_asked_for_again_a_few_times() {
        let mut now = Instant::now();
        let mut again = Again::default();
        assert!(!again.take(now) && again.due_in(now).is_none(), "nothing failed");
        let mut tries = 0;
        for _ in 0..20 {
            again.failed(now);
            let Some(after) = again.due_in(now) else { break };
            assert!(after >= splice_render::PAUSE, "refused without a look otherwise");
            assert!(!again.take(now));
            now += after;
            assert!(again.take(now) && !again.take(now), "once for each");
            tries += 1;
        }
        assert_eq!(tries, 3);
    }

    /// A frame of which nothing is drawn says why, also when that is that the clip lost its place.
    #[test]
    fn a_picture_that_lost_its_place_is_not_a_gap() {
        let of = |clip: Option<&str>, kind: NoticeKind| {
            let notices = vec![splice_engine::Notice { clip: clip.map(Into::into), kind }];
            drawn_from(&FrameReport { notices, ..Default::default() })
        };
        let why = || "its corners give no picture".to_string();
        for kind in [NoticeKind::Adrift(why()), NoticeKind::Warning(why())] {
            assert!(matches!(of(Some("c"), kind.clone()), Drawn::Unavailable(w) if w == why()), "{kind:?}");
            assert!(matches!(of(None, kind), Drawn::Black));
        }
    }

    /// A software GPU, and the lock that lets one test at a time have one (see splice-render's
    /// `tests/common`): it is dropped after the GPU.
    fn alone_with_a_gpu() -> Option<(std::sync::MutexGuard<'static, ()>, Arc<splice_render::Gpu>)> {
        static ONE: Mutex<()> = Mutex::new(());
        let alone = ONE.lock().unwrap_or_else(|e| e.into_inner());
        match splice_render::Gpu::new(&splice_render::GpuOptions { software: true, ..Default::default() }) {
            Ok(gpu) => Some((alone, Arc::new(gpu))),
            Err(e) => {
                assert!(std::env::var_os("SPLICE_TEST_REQUIRE_GPU").is_none_or(|v| v != "1"), "no software GPU: {e}");
                None
            }
        }
    }

    /// A frame that cannot be drawn while playing is counted as dropped, and one that is a
    /// playback's first starts its count: the numbers of the playback before do not stay.
    #[test]
    fn a_frame_that_fails_while_playing_is_counted_as_dropped() {
        let Some((_alone, gpu)) = alone_with_a_gpu() else { return };
        let options = egui_wgpu::RendererOptions::PREDICTABLE;
        let state = egui_kittest::wgpu::create_render_state(GpuContext::wgpu_setup(&gpu), options);
        let ctx = GpuContext::new(gpu.clone(), state);
        let project: splice_model::Project = splice_model::migrate::open_any(
            r#"{"name": "p", "width": 64, "height": 36, "fps": 25, "media": [], "clips": []}"#,
        )
        .expect("a project")
        .project;
        let project = ValidProject::check(project).expect("valid");
        let mut r = EngineRenderer::new(64);
        let mut view = MonitorView::default();
        view.ensure(&ctx, 64, 36).unwrap();
        let (tx, rx) = channel();
        r.done_rx = Some(rx);
        let told = |run: u64, frame: i64, fails: bool| {
            let key = Key {
                time: project.frame_rate.frames(frame),
                project: project.clone(),
                size: (64, 36),
                view: (64, 36),
                halvings: 0,
                proxies: false,
                playing: Some(1.0),
                run,
                epoch: 0,
                redraws: 0,
                aux: Aux::default(),
            };
            let report = if fails { Err("lost".into()) } else { Ok(FrameReport { frame, ..Default::default() }) };
            Told::Done(Box::new(Done {
                key,
                texture: frame_texture(&gpu, 64, 36).unwrap(),
                report,
                refused: false,
                ms: 1.0,
                room: false,
                stats: None,
                scopes: None,
                extra: None,
            }))
        };
        let mut count = |r: &mut EngineRenderer, run: u64, frame: i64, fails: bool| {
            tx.send(told(run, frame, fails)).unwrap();
            r.take(&ctx, &mut view, None);
            r.counted()
        };
        assert_eq!(count(&mut r, 0, 0, false), (1, 0));
        assert_eq!(count(&mut r, 0, 1, true), (1, 1));
        assert_eq!(count(&mut r, 0, 4, false), (2, 3));
        r.stop();
        r.count.play(Instant::now(), r.run);
        assert_eq!(count(&mut r, 1, 0, true), (0, 1), "the count of the playback before is over");
        assert_eq!(count(&mut r, 1, 1, false), (1, 1));
    }

    /// Frames that lacked a program and a picture, taken in together: the frames are counted, and
    /// Automatic does not judge by them, whichever came first.
    #[test]
    fn unmade_frames_that_come_with_a_picture_do_not_count_against_the_resolution() {
        let Some((_alone, gpu)) = alone_with_a_gpu() else { return };
        let options = egui_wgpu::RendererOptions::PREDICTABLE;
        let state = egui_kittest::wgpu::create_render_state(GpuContext::wgpu_setup(&gpu), options);
        let ctx = GpuContext::new(gpu.clone(), state);
        let project: splice_model::Project = splice_model::migrate::open_any(
            r#"{"name": "p", "width": 64, "height": 36, "fps": 25, "media": [], "clips": []}"#,
        )
        .expect("a project")
        .project;
        let project = ValidProject::check(project).expect("valid");
        for picture_first in [false, true] {
            let mut r = EngineRenderer::new(64);
            let mut view = MonitorView::default();
            view.ensure(&ctx, 64, 36).unwrap();
            let (tx, rx) = channel();
            r.done_rx = Some(rx);
            let picture = |frame: i64| {
                let key = Key {
                    time: project.frame_rate.frames(frame),
                    project: project.clone(),
                    size: (64, 36),
                    view: (64, 36),
                    halvings: 0,
                    proxies: false,
                    playing: Some(1.0),
                    run: 0,
                    epoch: 0,
                    redraws: 0,
                    aux: Aux::default(),
                };
                Told::Done(Box::new(Done {
                    key,
                    texture: frame_texture(&gpu, 64, 36).unwrap(),
                    report: Ok(FrameReport { frame, ..Default::default() }),
                    refused: false,
                    ms: 1.0,
                    room: false,
                    stats: None,
                    scopes: None,
                    extra: None,
                }))
            };
            let started = Instant::now();
            let mut at = 0;
            tx.send(picture(at)).unwrap();
            r.take(&ctx, &mut view, None);
            // Four of five are missing, for longer than Automatic looks at.
            while started.elapsed() < Duration::from_millis(2300) {
                let drawn = at + if picture_first { 1 } else { 5 };
                for frame in at + 1..=at + 5 {
                    let told = if frame == drawn { picture(frame) } else { Told::Unmade { epoch: 0, run: 0, frame } };
                    tx.send(told).unwrap();
                }
                at += 5;
                r.take(&ctx, &mut view, None);
                std::thread::sleep(Duration::from_millis(100));
            }
            let (shown, dropped) = (r.count.shown as i64, r.count.dropped as i64);
            assert_eq!((shown + dropped, dropped), (at + 1, at / 5 * 4), "picture first: {picture_first}");
            assert_eq!(r.count.automatic, 0, "picture first: {picture_first}");
        }
    }
}
