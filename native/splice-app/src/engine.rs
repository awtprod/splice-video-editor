//! The program monitor through `splice-engine`: the same render graph as the export, on the
//! application's device.
//!
//! [`EngineRenderer`] implements [`ProgramRenderer`] (see `splice-engine/README.md`, "Plugging
//! in the application"):
//!
//! * One [`Engine`] made on the shared device the first time it draws; it renders straight into
//!   the monitor's composite target (premultiplied linear light), which the monitor then
//!   encodes for display. No copies.
//! * Media files are found as the application finds them ([`crate::document::resolve_media`]:
//!   originals before proxies, relative paths against the project's folder).
//! * While playing, a [`PlaybackSession`] decodes ahead in the play direction at the play rate;
//!   paused frames go through [`Engine::render`]. Stopping drops the session (its decode-ahead
//!   workers stop).
//! * Each frame's notices (features not rendered yet, offline files, fallbacks) are kept for the
//!   status line and the timeline's clips.
//! * A relinked file closes every source ([`Engine::release`]: the engine has no per-file
//!   release).

use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Instant;

use splice_engine::{Engine, EngineOptions, Notice, NoticeKind, PlaybackSession, SequenceId};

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

/// The program renderer on `splice-engine` (see the module documentation).
pub struct EngineRenderer {
    engine: Option<Engine>,
    session: Option<PlaybackSession>,
    base: SharedBase,
    cache_bytes: usize,
    notices: Vec<Notice>,
}

impl EngineRenderer {
    /// A renderer whose engine keeps up to `cache_mib` MiB of decoded frames.
    pub fn new(cache_mib: usize) -> EngineRenderer {
        EngineRenderer {
            engine: None,
            session: None,
            base: Arc::new(RwLock::new(None)),
            cache_bytes: cache_mib.max(64) << 20,
            notices: Vec::new(),
        }
    }

    fn engine(&mut self, ctx: &GpuContext) -> &mut Engine {
        let base = self.base.clone();
        let cache_bytes = self.cache_bytes;
        self.engine.get_or_insert_with(|| {
            Engine::new(
                &ctx.gpu,
                EngineOptions {
                    resolver: Some(resolver(base)),
                    cache_bytes,
                    // The SDR viewing rule: the monitor shows what a display shows of the export.
                    monitor: splice_engine::MonitorLight::Display,
                    ..Default::default()
                },
            )
        })
    }
}

/// What the monitor shows for a frame the engine drew.
pub fn drawn_from(report: &splice_engine::FrameReport) -> Drawn {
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

impl ProgramRenderer for EngineRenderer {
    fn name(&self) -> &'static str {
        "render engine"
    }

    fn render(&mut self, ctx: &GpuContext, req: &RenderRequest<'_>, view: &mut MonitorView) -> Drawn {
        let Some(target) = view.target.clone() else { return Drawn::Waiting };
        if let Ok(mut b) = self.base.write() {
            *b = req.base.map(Path::to_path_buf);
        }
        let started = Instant::now();
        let playing = req.playing.filter(|r| *r != 0.0 && r.is_finite());
        if playing.is_none() {
            self.session = None;
        }
        self.engine(ctx);
        let Some(engine) = self.engine.as_mut() else { return Drawn::Waiting };
        let project: &splice_model::schema::Project = req.project;
        let result = match playing {
            Some(rate) => {
                let session = self.session.get_or_insert_with(|| PlaybackSession::new(SequenceId::Main, rate));
                session.set_rate(rate);
                session.render(engine, &ctx.gpu, project, req.time, &target)
            }
            None => engine.render(&ctx.gpu, project, &SequenceId::Main, req.time, &target),
        };
        match result {
            Ok(report) => {
                view.present(ctx, started);
                let drawn = drawn_from(&report);
                self.notices = report.notices;
                drawn
            }
            Err(e) => {
                self.notices.clear();
                view.clear(ctx);
                Drawn::Unavailable(e.to_string())
            }
        }
    }

    fn stop(&mut self) {
        self.session = None;
    }

    fn forget(&mut self, _path: &Path) {
        self.session = None;
        if let Some(e) = self.engine.as_mut() {
            e.release();
        }
    }

    fn notices(&self) -> &[Notice] {
        &self.notices
    }

    fn playback_stats(&self) -> Option<splice_engine::PlaybackStats> {
        self.session.as_ref().map(PlaybackSession::stats)
    }
}
