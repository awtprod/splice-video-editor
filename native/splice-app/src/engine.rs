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
//! * Media files are found as the application finds them ([`crate::document::resolve_media`]).
//! * Each frame's notices (features not rendered yet, offline files, fallbacks) are kept for the
//!   status line; a relinked file closes every source ([`Engine::release`]).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::time::Instant;

use splice_engine::{
    Engine, EngineOptions, FrameReport, Notice, NoticeKind, PlaybackSession, PlaybackStats, SequenceId,
};
use splice_model::{Time, ValidProject};
use splice_render::wgpu;

use crate::monitor::{GpuContext, MonitorView};
use crate::program::{Drawn, ProgramRenderer, RenderRequest};

/// The project's folder, shared with the engine's media resolver.
pub type SharedBase = Arc<RwLock<Option<PathBuf>>>;

/// A media resolver for the engines (picture, sound, export) that finds files as the
/// application does, against the project folder in `base`.
pub fn resolver(base: SharedBase) -> splice_engine::MediaResolver {
    Arc::new(move |m: &splice_model::schema::Media| {
        let base = base.read().ok().and_then(|b| b.clone());
        crate::document::resolve_media(m, base.as_deref()).map(|f| f.path)
    })
}

/// What a frame was drawn for: the time, the project state, the size, playing or not.
#[derive(Clone)]
struct Key {
    time: Time,
    project: ValidProject,
    size: (u32, u32),
    playing: Option<f64>,
    /// The document it was asked for ([`ProgramRenderer::reset`] starts a new one): a frame of
    /// an earlier document is never shown.
    epoch: u64,
}

impl Key {
    fn same(&self, other: &Key) -> bool {
        self.time == other.time
            && self.epoch == other.epoch
            && ValidProject::ptr_eq(&self.project, &other.project)
            && self.size == other.size
            && self.playing.is_some() == other.playing.is_some()
    }
}

/// A finished frame from the render thread.
struct Done {
    key: Key,
    texture: wgpu::Texture,
    report: Result<FrameReport, String>,
    ms: f64,
    stats: Option<PlaybackStats>,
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
    quit: bool,
}

struct Shared {
    asks: Mutex<Asks>,
    wake: Condvar,
    warmed: AtomicBool,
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
}

/// The program renderer on `splice-engine`, drawing on its own thread (see the module
/// documentation).
/// The render thread starts on this render call, not the first. eframe shows the window after
/// its first frame, and on Windows showing it resizes and reconfigures the surface; wgpu fails a
/// surface configure when another thread submits work during it ("Failed to wait for GPU to come
/// idle", the window's next frame configures again). The thread's first work (pipelines, the
/// first frame) is the slowest on a software GPU, so it waits until the window is up.
const START_AFTER_CALLS: u32 = 3;

pub struct EngineRenderer {
    shared: Arc<Shared>,
    base: SharedBase,
    cache_bytes: usize,
    started: bool,
    /// Render calls so far, until the render thread starts (see [`START_AFTER_CALLS`]).
    calls: u32,
    done_rx: Option<Receiver<Done>>,
    recycle_tx: Option<Sender<wgpu::Texture>>,
    /// The frame on screen (its texture is handed back when a newer one is shown).
    shown: Option<Done>,
    /// The last frame asked for.
    asked: Option<Key>,
    notices: Vec<Notice>,
    epoch: u64,
    /// Finds media files instead of the application's lookup (tests: a slow source).
    resolver: Option<splice_engine::MediaResolver>,
}

impl Drop for EngineRenderer {
    fn drop(&mut self) {
        if let Ok(mut a) = self.shared.asks.lock() {
            a.quit = true;
        }
        self.shared.wake.notify_all();
    }
}

impl EngineRenderer {
    /// A renderer whose engine keeps up to `cache_mib` MiB of decoded frames.
    pub fn new(cache_mib: usize) -> EngineRenderer {
        EngineRenderer {
            shared: Arc::new(Shared {
                asks: Mutex::new(Asks::default()),
                wake: Condvar::new(),
                warmed: AtomicBool::new(false),
                repaint: Mutex::new(None),
            }),
            base: Arc::new(RwLock::new(None)),
            cache_bytes: cache_mib.max(64) << 20,
            started: false,
            calls: 0,
            done_rx: None,
            recycle_tx: None,
            shown: None,
            asked: None,
            notices: Vec::new(),
            epoch: 0,
            resolver: None,
        }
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
        let options = EngineOptions {
            resolver: Some(self.resolver.clone().unwrap_or_else(|| resolver(self.base.clone()))),
            cache_bytes: self.cache_bytes,
            // The SDR viewing rule: the monitor shows what a display shows of the export.
            monitor: splice_engine::MonitorLight::Display,
            ..Default::default()
        };
        let spawned = std::thread::Builder::new()
            .name("splice-program".into())
            .spawn(move || render_thread(gpu, options, shared, done_tx, recycle_rx));
        if let Err(e) = spawned {
            log::error!("could not start the program monitor's render thread: {e}");
        }
    }

    fn ask(&mut self, f: impl FnOnce(&mut Asks)) {
        if let Ok(mut a) = self.shared.asks.lock() {
            f(&mut a);
        }
        self.shared.wake.notify_one();
    }

    /// Takes in finished frames: the newest is shown, older ones go back to the pool.
    fn take(&mut self, ctx: &GpuContext, view: &mut MonitorView) {
        let Some(rx) = &self.done_rx else { return };
        let mut newest: Option<Done> = None;
        while let Ok(d) = rx.try_recv() {
            // A frame of an earlier document (asked before New or Open) is never shown.
            let current = d.key.epoch == self.epoch;
            let replaced = if current { newest.replace(d) } else { Some(d) };
            if let Some(old) = replaced
                && let Some(tx) = &self.recycle_tx
            {
                let _ = tx.send(old.texture);
            }
        }
        let Some(done) = newest else { return };
        match &done.report {
            Ok(_) => view.present_from(ctx, &done.texture, done.ms),
            // A failed render leaves an older frame in the reused texture: show black (its
            // reason is in the status line), never stale pixels.
            Err(_) => view.clear(ctx),
        }
        self.notices = done.report.as_ref().map(|r| r.notices.clone()).unwrap_or_default();
        // The display pass that reads the old frame is submitted: its texture can be reused.
        if let Some(old) = self.shown.replace(done)
            && let Some(tx) = &self.recycle_tx
        {
            let _ = tx.send(old.texture);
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
            NoticeKind::Warning(w) if n.clip.is_some() => Some(w.clone()),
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
    done: Sender<Done>,
    recycle: Receiver<wgpu::Texture>,
) {
    let mut engine = Engine::new(&gpu, options);
    let mut session: Option<PlaybackSession> = None;
    let mut pool: Vec<wgpu::Texture> = Vec::new();
    let mut made = 0usize;
    let mut size = (0, 0);
    loop {
        let key = {
            let Ok(mut a) = shared.asks.lock() else { return };
            loop {
                if a.quit {
                    return;
                }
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
                    break k;
                }
                a = match shared.wake.wait(a) {
                    Ok(a) => a,
                    Err(_) => return,
                };
            }
        };
        if key.size != size {
            // Textures of the old size are dropped as they come back.
            size = key.size;
            pool.clear();
            made = 0;
        }
        pool.extend(recycle.try_iter().filter(|t| (t.width(), t.height()) == size));
        let texture = match pool.pop() {
            Some(t) => t,
            None if made < 3 => match frame_texture(&gpu, size.0, size.1) {
                Some(t) => {
                    made += 1;
                    t
                }
                None => continue,
            },
            // Every texture is on screen or on its way: wait for one to come back.
            None => match recycle.recv() {
                Ok(t) if (t.width(), t.height()) == size => t,
                Ok(_) => continue,
                Err(_) => return,
            },
        };
        let started = Instant::now();
        let project: &splice_model::schema::Project = &key.project;
        let result = match key.playing {
            Some(rate) => {
                let s = session.get_or_insert_with(|| PlaybackSession::new(SequenceId::Main, rate));
                s.set_rate(rate);
                s.render(&mut engine, &gpu, project, key.time, &texture)
            }
            None => {
                session = None;
                engine.render(&gpu, project, &SequenceId::Main, key.time, &texture)
            }
        };
        let ms = started.elapsed().as_secs_f64() * 1e3;
        let stats = session.as_ref().map(PlaybackSession::stats);
        let ok = result.is_ok();
        let frame = Done { key: key.clone(), texture, report: result.map_err(|e| e.to_string()), ms, stats };
        if done.send(frame).is_err() {
            return;
        }
        shared.repaint();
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

impl ProgramRenderer for EngineRenderer {
    fn name(&self) -> &'static str {
        "render engine"
    }

    fn render(&mut self, ctx: &GpuContext, req: &RenderRequest<'_>, view: &mut MonitorView) -> Drawn {
        let Some(size) = view.size() else { return Drawn::Waiting };
        if let Ok(mut b) = self.base.write()
            && b.as_deref() != req.base
        {
            *b = req.base.map(Path::to_path_buf);
        }
        if !self.started {
            self.calls += 1;
            if self.calls < START_AFTER_CALLS {
                return Drawn::Waiting;
            }
        }
        self.start(ctx);
        self.take(ctx, view);
        let playing = req.playing.filter(|r| *r != 0.0 && r.is_finite());
        let key = Key { time: req.time, project: req.project.clone(), size, playing, epoch: self.epoch };
        if !self.asked.as_ref().is_some_and(|k| k.same(&key)) {
            self.asked = Some(key.clone());
            self.ask(|a| a.frame = Some(key.clone()));
        }
        match &self.shown {
            // The frame asked for is on screen.
            Some(d) if d.key.same(&key) => drawn(d),
            // While playing the newest finished frame is the picture (the next is on its way).
            Some(d) if playing.is_some() && d.key.size == size => drawn(d),
            // Still drawing: the previous picture stays.
            _ => Drawn::Waiting,
        }
    }

    fn stop(&mut self) {
        self.ask(|a| a.stop = true);
    }

    fn reset(&mut self) {
        self.epoch += 1;
        self.asked = None;
        self.notices.clear();
        if let Some(old) = self.shown.take()
            && let Some(tx) = &self.recycle_tx
        {
            let _ = tx.send(old.texture);
        }
        self.ask(|a| {
            a.frame = None;
            a.stop = true;
        });
    }

    fn shown(&self) -> Option<(Time, bool)> {
        self.shown.as_ref().map(|d| (d.key.time, d.key.playing.is_some()))
    }

    fn forget(&mut self, _path: &Path) {
        self.asked = None;
        self.ask(|a| a.release = true);
    }

    fn notices(&self) -> &[Notice] {
        &self.notices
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
