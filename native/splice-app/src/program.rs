//! The program monitor's renderer and sound, behind traits.
//!
//! * [`ProgramRenderer`] draws the sequence at a time into the monitor's composite target:
//!   [`crate::engine::EngineRenderer`] (`splice-engine`'s render graph, the same as the
//!   export) on a GPU, [`NullRenderer`] without one.
//! * [`AudioMonitor`] plays the sequence's sound: [`crate::sound::MixAudio`] (`splice-audio`'s
//!   realtime mixer, the playback master clock).

use splice_model::{Time, ValidProject};
use splice_render::wgpu;

use crate::monitor::{GpuContext, MonitorView};

/// What the program monitor asks for.
pub struct RenderRequest<'a> {
    pub project: &'a ValidProject,
    /// The sequence time to show.
    pub time: Time,
    /// Playback rate (sequence seconds per second), `None` when paused.
    pub playing: Option<f64>,
    /// The project's folder, for media stored with relative paths.
    pub base: Option<&'a std::path::Path>,
}

/// What a render did.
#[derive(Clone, Debug, PartialEq)]
pub enum Drawn {
    /// A new picture is in the target.
    Picture,
    /// Nothing to draw here: the target is black.
    Black,
    /// The picture is not decoded yet: the target keeps the previous picture.
    Waiting,
    /// The source cannot be shown (offline, unreadable), with why.
    Unavailable(String),
}

/// Draws the sequence into a monitor.
pub trait ProgramRenderer {
    /// For the monitor's status line.
    fn name(&self) -> &'static str;
    /// Renders `req.time` into `view` (whose target has the sequence's aspect ratio).
    fn render(&mut self, ctx: &GpuContext, req: &RenderRequest<'_>, view: &mut MonitorView) -> Drawn;
    /// Stops any playback-specific work (decode-ahead) when playback stops.
    fn stop(&mut self) {}
    /// Pictures shown and dropped in the playback in progress, or the last one: a frame whose
    /// turn passed with an older picture still on the monitor is dropped.
    fn counted(&self) -> (u64, u64) {
        (0, 0)
    }
    /// How much of the picture to draw while playing and while paused.
    fn set_resolution(&mut self, _playing: crate::resolution::Resolution, _paused: crate::resolution::Resolution) {}
    /// Where proxies are, and whether to show them (before the first frame is drawn: where).
    fn set_proxies(&mut self, _view: &std::sync::Arc<crate::proxies::View>, _on: bool) {}
    /// How many times the picture on the monitor is halved.
    fn halvings(&self) -> u8 {
        0
    }
    /// What to say while the picture asked for waits for the graphics processor's programs, once it
    /// has for a while, or shows what was hidden meanwhile.
    fn preparing(&self) -> Option<&'static str> {
        None
    }
    /// How long until the picture at rest, which could not be drawn, is drawn again: whoever calls
    /// [`ProgramRenderer::render`] does so then.
    fn tries_again(&self) -> Option<std::time::Duration> {
        None
    }
    /// What the pictures of a media file are like, from whoever has read it: what it takes to draw
    /// them is made ahead.
    fn know(&mut self, _path: &std::path::Path, _shape: &splice_engine::Shape) {}
    /// A media file changed (relinked): forget anything opened from it.
    fn forget(&mut self, _path: &std::path::Path) {}
    /// What the last frame could not draw as the project asks (features not rendered yet,
    /// offline files), for the status line and the timeline's clips.
    fn notices(&self) -> &[splice_engine::Notice] {
        &[]
    }
    /// Decode-ahead statistics of the playback in progress (frames ready in time, and decoded
    /// when asked), if the renderer keeps them.
    fn playback_stats(&self) -> Option<splice_engine::PlaybackStats> {
        None
    }
    /// Whether the first frame and the playback path have been drawn once (a renderer that
    /// draws elsewhere warms up off the interface thread).
    fn warmed(&self) -> bool {
        true
    }
    /// Whether nothing is left to draw or to look ahead at (tests).
    fn idle(&self) -> bool {
        true
    }
    /// The interface to wake when a frame drawn elsewhere is ready.
    fn set_waker(&mut self, _ctx: &egui::Context) {}
    /// Another document replaces the open one: nothing drawn or asked for it is shown.
    fn reset(&mut self) {}
    /// Draw the frame again though the project and time are the same (something it reads from
    /// outside the project changed); the picture on screen stays until the new one is ready.
    fn redraw(&mut self) {}
    /// The frame on the monitor: the sequence time it was drawn for, and whether it was drawn
    /// while playing (tests check a paused monitor shows the playhead's own frame).
    fn shown(&self) -> Option<(Time, bool)> {
        None
    }
    /// Renders as [`ProgramRenderer::render`], presenting the second picture the panels asked
    /// for ([`ProgramRenderer::set_aux`]) in `extra`.
    fn render_with(
        &mut self,
        ctx: &GpuContext,
        req: &RenderRequest<'_>,
        view: &mut MonitorView,
        _extra: Option<&mut MonitorView>,
    ) -> Drawn {
        self.render(ctx, req, view)
    }
    /// What to draw beside the program frame: scopes, a multicam grid, the frame before a grade.
    fn set_aux(&mut self, _aux: crate::engine::Aux) {}
    /// The stabilisation analyses to draw with (shared with the panel that starts them; before
    /// the first frame is drawn).
    fn set_stabilizer(&mut self, _s: &std::sync::Arc<splice_engine::stabilize::Stabilizer>) {}
    /// The same for what masks made from the picture read.
    fn set_maps(&mut self, _m: &std::sync::Arc<splice_engine::maps::Maps>) {}
    /// Where clip `clip`'s picture is in the frame on screen (as the compositor placed it).
    fn placement(&self, _clip: &splice_model::ClipId) -> Option<splice_engine::Placement> {
        None
    }
    /// The RAW settings the library that develops clip `clip` did not take, on the frame on screen.
    fn raw_refused(&self, _clip: &splice_model::ClipId) -> Vec<&'static str> {
        Vec::new()
    }
    /// The file and the frame of it clip `clip` shows on screen.
    fn source_frame(&self, _clip: &splice_model::ClipId) -> Option<(std::path::PathBuf, u64)> {
        None
    }
    /// The newest scopes, with a count that changes when new ones arrive.
    fn scopes(&self) -> Option<(std::sync::Arc<splice_render::ScopeData>, u64)> {
        None
    }
    /// Whether the second picture ([`ProgramRenderer::set_aux`]) on screen was drawn for the open
    /// document (never one asked for the document before it).
    fn extra_ready(&self) -> bool {
        false
    }
    /// The multicam grid on screen (tiles for labels and clicks), and why it failed if it did.
    fn grid(&self) -> (Option<&splice_engine::GridReport>, Option<&str>) {
        (None, None)
    }
}

/// A renderer that draws nothing (no GPU).
pub struct NullRenderer;

impl ProgramRenderer for NullRenderer {
    fn name(&self) -> &'static str {
        "none"
    }
    fn render(&mut self, _ctx: &GpuContext, _req: &RenderRequest<'_>, _view: &mut MonitorView) -> Drawn {
        Drawn::Black
    }
}

/// Plays the sequence's sound: the transport contract between the program monitor and an
/// audio engine.
///
/// * The application calls [`AudioMonitor::play`] every frame while the program plays, with the
///   sequence time it shows and the rate; [`AudioMonitor::seek`] when the playhead is moved
///   while paused (a scrub); [`AudioMonitor::stop`] when playback stops.
/// * An engine with a device clock returns the sequence time it is sounding from
///   [`AudioMonitor::clock`]; while it does, the program's playhead follows that clock instead of
///   the wall clock (the sound is the playback master, as in an editor). `None` (the default)
///   leaves the wall clock in charge.
/// * [`AudioMonitor::set_enabled`] carries the Sound preference.
pub trait AudioMonitor {
    /// Device and state, for the status line.
    fn status(&self) -> String;
    /// Playback is running: start or follow `req.time` at `req.playing`'s rate.
    fn play(&mut self, req: &RenderRequest<'_>);
    /// The playhead was moved while paused (scrubbing).
    fn seek(&mut self, _req: &RenderRequest<'_>) {}
    /// Playback stopped.
    fn stop(&mut self);
    /// The sequence time the device is sounding now, if this engine is the playback master.
    fn clock(&self) -> Option<Time> {
        None
    }
    /// Sound on or off (the Sound preference).
    fn set_enabled(&mut self, _on: bool) {}
    /// Levels heard since the last call (peaks are reset by reading).
    fn meters(&self) -> Option<Meters> {
        None
    }
    /// The loudness of what was played at normal speed since the last reset, as last worked out
    /// (never waits for the measuring).
    fn loudness(&mut self) -> Option<Loudness> {
        None
    }
    /// Sound was played that [`Self::loudness`] does not show yet.
    fn measuring(&self) -> bool {
        false
    }
    /// Starts the loudness measurement again.
    fn reset_loudness(&mut self) {}
    /// The output device (the preference; `None`: the default).
    fn set_device(&mut self, _name: Option<String>) {}
    /// Where the sound engine is (seconds on the timeline), playing or not: what was heard last.
    fn position(&self) -> Option<f64> {
        None
    }
    /// The device's state for logs (callbacks, underruns, latency, health), one line.
    fn diagnostics(&self) -> String {
        String::new()
    }
    /// Mix changes handed to the sound engine, and the change the sound being heard comes from
    /// (equal once a change is heard).
    fn mix_generations(&self) -> Option<(u64, u64)> {
        None
    }
    /// A track's fader or pan is being dragged (`gain` percent, `pan` -100 to 100): hear it now,
    /// without building a new mix (the change becomes an edit, and a new mix, when the drag
    /// ends).
    fn preview_track(&mut self, _track: u16, _gain: f64, _pan: f64) {}
    /// Times the device asked for sound and none was ready, since the engine started.
    fn underruns(&self) -> Option<u64> {
        None
    }
    /// The sound engine's statistics (mix changes, the underruns they caused, build timings).
    fn engine_stats(&self) -> Option<splice_audio::realtime::Stats> {
        None
    }
    /// The last mix change once heard: from asking to its first block, and the underruns in
    /// between.
    fn last_switch(&self) -> Option<splice_audio::realtime::SwitchReport> {
        None
    }
    /// Tests: the sound engine's feeder stalls for `d` once, at its next mix change.
    #[doc(hidden)]
    fn stall_feeder_once(&self, _d: std::time::Duration) {}
    /// Tests: the feeder stalls for `d` once, when it next picks up a built mix.
    #[doc(hidden)]
    fn stall_pickup_once(&self, _d: std::time::Duration) {}
}

/// The loudness of what was played (`splice_audio::loudness`), LUFS.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Loudness {
    /// The last 400 ms and the last 3 s.
    pub momentary: f64,
    pub short_term: f64,
    /// The whole of it: integrated loudness, range, true peak.
    pub whole: splice_audio::loudness::Measurement,
    /// How much was measured, and how much of what was played was missed, in seconds.
    pub seconds: f64,
    pub missed: f64,
}

/// Levels heard since the last read.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Meters {
    /// (peak, 300 ms RMS) per device channel.
    pub master: Vec<(f32, f32)>,
    /// Peak per track, by the mixer's track key (`-1` is A1; a positive key is a picture
    /// track's own sound).
    pub tracks: Vec<(i32, f32)>,
}

/// Sound that plays nothing (no sound engine: tests of the picture alone).
pub struct NullAudio;

impl AudioMonitor for NullAudio {
    fn status(&self) -> String {
        "sound: none".into()
    }
    fn play(&mut self, _req: &RenderRequest<'_>) {}
    fn stop(&mut self) {}
}

/// Unused import guard for `wgpu` (kept public for engine implementations).
pub type Texture = wgpu::Texture;
