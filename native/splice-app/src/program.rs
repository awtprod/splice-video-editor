//! The program monitor's renderer and sound, behind traits so the real engines drop in.
//!
//! * [`ProgramRenderer`] draws the sequence at a time into the monitor's composite target.
//!   [`TopmostRenderer`] is the simple stand-in until `splice-engine`'s render graph lands: the
//!   topmost enabled clip on a visible picture track, decoded through `splice-media` and drawn
//!   with its opacity and transform by `splice-render`'s compositor.
//! * [`AudioMonitor`] plays the sequence's sound. [`PlayerAudio`] is the stand-in until
//!   `splice-audio`'s mixer lands: the topmost audible sound clip through `splice-player`'s
//!   audio output (one source at a time).

use std::path::PathBuf;

use splice_model::edit::{ops, resolve};
use splice_model::schema::{Clip, ClipKind, Project};
use splice_model::{Time, ValidProject};
use splice_render::{Affine, Compositor, Layer, wgpu};

use crate::monitor::{GpuContext, MonitorView, StreamState, Streams, color_override};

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
    /// Pictures dropped during playback.
    fn dropped(&self) -> u64 {
        0
    }
    /// A media file changed (relinked): forget anything opened from it.
    fn forget(&mut self, _path: &std::path::Path) {}
}

/// The picture clip a sequence shows at a time: the topmost enabled clip on a visible picture
/// track (`splice_model::edit::clip_at`).
pub fn picture_at(project: &Project, t: Time) -> Option<&std::sync::Arc<Clip>> {
    splice_model::edit::clip_at(project, &ClipKind::Video, t)
}

/// Where a clip reads from at sequence time `t`: the playable file (the original before a proxy,
/// relative paths against `base`) and the time in it.
pub fn source_point(
    project: &ValidProject,
    clip: &Clip,
    t: Time,
    base: Option<&std::path::Path>,
) -> Option<(PathBuf, Time, Option<String>)> {
    let r = resolve(project, clip);
    let item = r.item?;
    let file = crate::document::resolve_media(item, base)?.path;
    let local = (t - clip.start).max(Time::ZERO);
    let at = ops::source_at(project, clip, local) + r.in_shift;
    Some((file, at.max(Time::ZERO), item.color_matrix.clone()))
}

/// A clip's picture transform, in output pixels: fit the source into the sequence frame, then
/// the clip's scale and rotation about the centre and its position offset.
pub fn clip_affine(clip: &Clip, src_w: u32, src_h: u32, par: f64, out_w: u32, out_h: u32) -> Affine {
    let fit = Affine::fit(src_w, src_h, par, out_w, out_h);
    let Some(t) = &clip.transform else { return fit };
    let scale = t.scale.unwrap_or(100.0) / 100.0;
    let (cx, cy) = (out_w as f64 / 2.0, out_h as f64 / 2.0);
    let dx = t.x.unwrap_or(0.0) / 100.0 * out_w as f64;
    let dy = t.y.unwrap_or(0.0) / 100.0 * out_h as f64;
    fit.then(Affine::translate(-cx, -cy))
        .then(Affine::scale(scale, scale))
        .then(Affine::rotate(t.rotation.unwrap_or(0.0)))
        .then(Affine::translate(cx + dx, cy + dy))
}

/// The simple program renderer: one picture, the topmost (see the module documentation).
pub struct TopmostRenderer {
    streams: Streams,
    comp: Option<Compositor>,
    /// The clip, file and frame on screen.
    shown: Option<(String, PathBuf, u64)>,
    /// The file playing.
    playing: Option<PathBuf>,
    /// The last frame uploaded (file, frame number), drawn again when nothing changed but the
    /// monitor's size or the clip's look.
    current: Option<(PathBuf, u64, splice_render::GpuFrame)>,
}

impl TopmostRenderer {
    /// A renderer with a frame cache of `cache_mib` MiB.
    pub fn new(cache_mib: usize) -> TopmostRenderer {
        TopmostRenderer { streams: Streams::new(cache_mib), comp: None, shown: None, playing: None, current: None }
    }
}

impl ProgramRenderer for TopmostRenderer {
    fn name(&self) -> &'static str {
        "topmost clip"
    }

    fn render(&mut self, ctx: &GpuContext, req: &RenderRequest<'_>, view: &mut MonitorView) -> Drawn {
        let comp = self.comp.get_or_insert_with(|| ctx.compositor());
        let Some(clip) = picture_at(req.project, req.time) else {
            if self.shown.take().is_some() || view.presented == 0 {
                let _ = view.show(ctx, comp, &[]);
            }
            self.streams.pause_others(None);
            self.playing = None;
            return Drawn::Black;
        };
        let Some((file, at, matrix)) = source_point(req.project, clip, req.time, req.base) else {
            let name = req.project.media_of(clip).map(|m| m.name.clone()).unwrap_or_default();
            if self.shown.take().is_some() {
                let _ = view.show(ctx, comp, &[]);
            }
            return Drawn::Unavailable(format!("{name} is offline"));
        };
        let color = color_override(matrix.as_deref());
        self.streams.pause_others(Some(&file));
        let stream = match self.streams.get(&file, color) {
            StreamState::Opening => return Drawn::Waiting,
            StreamState::Failed(e) => return Drawn::Unavailable(e.to_string()),
            StreamState::Ready(s) => s,
        };
        let n = stream.frame_at(at);
        let playing = matches!(req.playing, Some(rate) if rate != 0.0 && !clip.is_reverse() && clip.ramp().is_none());
        let reuse = !playing && self.current.as_ref().is_some_and(|(f, m, _)| *f == file && *m == n);
        if !reuse {
            if playing {
                let speed = req.playing.unwrap_or(1.0) * clip.speed();
                if self.playing.as_ref() != Some(&file)
                    || !stream.is_playing()
                    || stream.due().is_some_and(|d| d.abs_diff(n) > 3)
                {
                    stream.play(n, speed);
                    self.playing = Some(file.clone());
                }
            } else {
                self.playing = None;
                stream.seek(n);
            }
            let Some(frame) = stream.take() else {
                return Drawn::Waiting;
            };
            match ctx.upload(&frame) {
                Ok(g) => self.current = Some((file.clone(), frame.frame_number, g)),
                Err(e) => return Drawn::Unavailable(e),
            }
        }
        let Some((w, h)) = view.size() else { return Drawn::Waiting };
        let Some((_, number, g)) = &self.current else { return Drawn::Waiting };
        let par = g.sample_aspect_ratio.map(|r| r.to_f64()).filter(|r| *r > 0.0).unwrap_or(1.0);
        let mut layer = Layer::new(g, clip_affine(clip, g.width, g.height, par, w, h));
        layer.opacity = (clip.opacity.unwrap_or(100.0) / 100.0).clamp(0.0, 1.0) as f32;
        match view.show(ctx, comp, &[layer]) {
            Ok(()) => {
                self.shown = Some((clip.id.to_string(), file, *number));
                Drawn::Picture
            }
            Err(e) => Drawn::Unavailable(e),
        }
    }

    fn stop(&mut self) {
        self.playing = None;
        self.streams.pause_others(None);
    }

    fn forget(&mut self, path: &std::path::Path) {
        self.streams.forget(path);
        if self.current.as_ref().is_some_and(|(f, _, _)| f == path) {
            self.current = None;
        }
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
}

/// The sound clip heard at a time: the topmost enabled sound clip on an audible track (muted
/// tracks are silent; when any track is soloed only soloed tracks are heard).
pub fn sound_at(project: &Project, t: Time) -> Option<&std::sync::Arc<Clip>> {
    let mix =
        |track: u16| project.track_mix.as_ref().and_then(|m| m.get(&format!("-{track}"))).cloned().unwrap_or_default();
    let any_solo = project.track_mix.as_ref().is_some_and(|m| m.values().any(|x| x.solo == Some(true)));
    project
        .clips
        .iter()
        .filter(|c| c.kind == ClipKind::Audio && c.is_enabled() && c.start <= t && t < c.end())
        .filter(|c| {
            let m = mix(c.track.index());
            m.mute != Some(true) && (!any_solo || m.solo == Some(true))
        })
        .min_by_key(|c| c.track.index())
}

/// Sound through `splice-player`'s audio output, one source at a time.
pub struct PlayerAudio {
    out: Option<(String, splice_player::audio_out::AudioOut)>,
    status: String,
    /// The device could not be opened: do not retry every frame.
    failed: Option<String>,
    enabled: bool,
}

impl Default for PlayerAudio {
    fn default() -> PlayerAudio {
        PlayerAudio { out: None, status: "sound: stopped".into(), failed: None, enabled: true }
    }
}

impl AudioMonitor for PlayerAudio {
    fn status(&self) -> String {
        self.status.clone()
    }

    fn set_enabled(&mut self, on: bool) {
        self.enabled = on;
        if !on {
            self.out = None;
            self.status = "sound: off (Preferences)".into();
        } else if self.status.contains("off") {
            self.status = "sound: stopped".into();
        }
    }

    // One source at a time through a device queue is not a dependable master clock: the
    // program keeps the wall clock (`clock` stays `None`) until the mixer lands.
    fn play(&mut self, req: &RenderRequest<'_>) {
        let (project, at, rate) = (req.project, req.time, req.playing.unwrap_or(0.0));
        if !self.enabled {
            return;
        }
        if rate != 1.0 {
            // Shuttling is silent until the mixer can time-stretch.
            self.stop();
            return;
        }
        let Some(clip) = sound_at(project, at) else {
            if let Some((_, o)) = &self.out {
                o.set_playing(false);
            }
            self.status = "sound: silence here".into();
            return;
        };
        let Some((file, source, _)) = source_point(project, clip, at, req.base) else { return };
        if self.out.as_ref().is_some_and(|(id, _)| id == clip.id.as_str()) {
            return;
        }
        if let Some(e) = &self.failed {
            self.status = format!("sound: {e}");
            return;
        }
        self.out = None;
        let origin = splice_media::Timestamp::new(0, splice_media::Rational::ONE);
        match splice_player::audio_out::AudioOut::open(file, origin) {
            Ok(o) => {
                o.seek(source.as_secs_f64());
                o.set_playing(true);
                self.status = format!("sound: {} Hz on {}", o.rate, o.device);
                self.out = Some((clip.id.to_string(), o));
            }
            Err(e) => {
                self.status = format!("sound: {e}");
                if e.contains("device") {
                    self.failed = Some(e);
                }
            }
        }
    }

    fn stop(&mut self) {
        self.out = None;
        if self.enabled {
            self.status = "sound: stopped".into();
        }
    }
}

/// Unused import guard for `wgpu` (kept public for engine implementations).
pub type Texture = wgpu::Texture;
