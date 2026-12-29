//! The source monitor: plays any source natively (no proxies) with J/K/L shuttle, frame steps,
//! In and Out marks and the track targets used by insert, overwrite and append.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use splice_media::ColorInfo;
use splice_model::{FrameRate, MediaId, Time};
use splice_render::colour::{ColourChain, LayerColour};
use splice_render::{Affine, Compositor, Layer};

use crate::commands::SoundTarget;
use crate::input_colour::Reading;
use crate::monitor::{GpuContext, MonitorView, StreamState, Streams};
use crate::program::{Drawn, ProgramRenderer, RenderRequest};

/// A source the engine draws (camera RAW): a project of that one clip, rendered as the program
/// is ([`crate::engine::EngineRenderer`], on a thread of its own).
pub struct EngineSource {
    pub project: splice_model::ValidProject,
    /// (Replaced by tests: a slow source.)
    pub renderer: crate::engine::EngineRenderer,
    base: Option<PathBuf>,
    pub last: Drawn,
    /// Why there is no picture (the dark slate is shown).
    pub no_picture: Option<String>,
}

/// The source monitor's state.
pub struct SourceMonitor {
    /// The media item shown.
    pub media: Option<MediaId>,
    pub file: Option<PathBuf>,
    pub name: String,
    /// How the item is read: its input colour or LUT, as the program reads it.
    reading: Reading,
    /// The reading's LUT, ready to draw with.
    lut: Option<Arc<ColourChain>>,
    /// Show the signal as it was recorded: no input colour or LUT.
    pub raw_signal: bool,
    /// Has a picture (else sound only).
    pub video: bool,
    /// Position: source time from the first frame.
    pub pos: Time,
    /// Shuttle rate: 0 paused, ±1, ±2, ±4, ±8.
    pub rate: f64,
    anchor: Option<(Instant, Time)>,
    playing_rate: f64,
    pub mark_in: Option<Time>,
    pub mark_out: Option<Time>,
    /// Picture goes to this video track (`None`: sound only).
    pub picture_target: Option<u16>,
    pub sound_target: SoundTarget,
    /// Length of the source.
    pub duration: Time,
    /// The source's own frame rate (for its timecode and steps).
    pub frame_rate: FrameRate,
    pub view: MonitorView,
    streams: Streams,
    comp: Option<Compositor>,
    /// Shown frame number.
    pub shown: Option<u64>,
    pub status: String,
    audio: Option<splice_player::audio_out::AudioOut>,
    /// Sound through the default output device.
    pub audio_enabled: bool,
    /// The last frame uploaded (and its colour as decoded), drawn again after a resize or
    /// another reading.
    current: Option<(splice_render::GpuFrame, ColorInfo)>,
    /// The monitor was resized (or reopened): draw `current` again.
    pub redraw: bool,
    /// Since when `current` cannot be drawn because the graphics processor's programs for it are
    /// still being made (the picture before it stays).
    late: Option<Instant>,
    /// It could not be drawn, and is asked for again.
    again: crate::engine::Again,
    /// How far the item's own time is from its playable file's (a subclip's In in its parent).
    pub shift: Time,
    /// The original is missing and its proxy is playing.
    pub proxy: bool,
    /// The proxy Splice made is playing, by the monitor's switch.
    pub made: bool,
    audio_failed: bool,
    /// Drawn by the engine instead of a decoder (camera RAW originals).
    pub engine: Option<EngineSource>,
    /// What still draws for a source that was left: waited for at the end of the program only.
    leaving: crate::engine::Leaving,
}

impl SourceMonitor {
    /// An empty monitor whose frame cache is `cache_mib` MiB.
    pub fn new(cache_mib: usize) -> SourceMonitor {
        SourceMonitor {
            media: None,
            file: None,
            name: String::new(),
            reading: Reading::default(),
            lut: None,
            raw_signal: false,
            video: true,
            pos: Time::ZERO,
            rate: 0.0,
            anchor: None,
            playing_rate: 0.0,
            mark_in: None,
            mark_out: None,
            picture_target: Some(1),
            sound_target: SoundTarget::WithPicture,
            duration: Time::ZERO,
            frame_rate: FrameRate::whole(25).expect("25 fps"),
            view: MonitorView::default(),
            streams: Streams::new(cache_mib / 2),
            comp: None,
            shown: None,
            status: String::new(),
            audio: None,
            audio_enabled: true,
            current: None,
            redraw: false,
            late: None,
            again: Default::default(),
            shift: Time::ZERO,
            proxy: false,
            made: false,
            audio_failed: false,
            engine: None,
            leaving: Default::default(),
        }
    }

    /// The clip the engine draws, when it does.
    pub fn engine_clip(&self) -> Option<Arc<splice_model::schema::Clip>> {
        self.engine.as_ref()?.project.clips.get(0).cloned()
    }

    /// Proxies on or off, where the engine draws the source.
    pub fn set_proxies(&mut self, view: &Arc<crate::proxies::View>, on: bool) {
        if let Some(e) = &mut self.engine {
            e.renderer.set_proxies(view, on);
        }
    }

    /// Draws the open source through the engine with `project` (a project of that one clip),
    /// or (`None`) through its decoder.
    pub fn use_engine(&mut self, project: Option<splice_model::ValidProject>, base: Option<PathBuf>) {
        if project.is_none() {
            self.leave_engine();
        }
        self.engine = project.map(|project| match self.engine.take() {
            // The engine (and what it has open) is kept from one source to the next.
            Some(mut e) => {
                e.project = project;
                e.base = base.clone();
                e.last = Drawn::Waiting;
                e.no_picture = None;
                e.renderer.reset();
                e
            }
            None => EngineSource {
                project,
                renderer: crate::engine::EngineRenderer::beside(128),
                base: base.clone(),
                last: Drawn::Waiting,
                no_picture: None,
            },
        });
        self.redraw = true;
    }

    /// The engine draws no source any more. (Its renderer is never dropped here: that waits.)
    fn leave_engine(&mut self) {
        if let Some(e) = self.engine.take() {
            self.leaving.take(e.renderer);
        }
    }

    /// Draws the engine's picture again: what it is made from may have changed.
    pub fn redraw_engine(&mut self) {
        if let Some(e) = &mut self.engine {
            e.renderer.redraw();
            self.redraw = true;
        }
    }

    /// Closes a film the engine drew the source from.
    pub(crate) fn forget_film(&mut self, film: &std::path::Path) {
        if let Some(e) = &mut self.engine {
            e.renderer.forget(film);
            self.redraw = true;
        }
    }

    /// How the item is read now (the same picture is drawn again when that changed).
    pub fn set_reading(&mut self, reading: Reading) {
        if reading != self.reading {
            self.lut = reading.chain();
            self.reading = reading;
            self.redraw = true;
        }
    }

    /// Shows a source.
    #[allow(clippy::too_many_arguments)]
    pub fn open(
        &mut self,
        media: MediaId,
        file: Option<PathBuf>,
        name: String,
        video: bool,
        duration: Time,
        frame_rate: Option<FrameRate>,
        at: Time,
    ) {
        if self.media.as_ref() != Some(&media) {
            self.mark_in = None;
            self.mark_out = None;
        }
        self.set_rate(0.0);
        self.media = Some(media);
        self.status = if file.is_none() { format!("{name} is offline") } else { String::new() };
        self.file = file;
        self.name = name;
        self.video = video;
        self.duration = duration;
        if let Some(r) = frame_rate {
            self.frame_rate = r;
        }
        self.shown = None;
        self.current = None;
        self.late = None;
        self.again = Default::default();
        self.audio_failed = false;
        self.pos = at.clamp_to(Time::ZERO, duration.max(Time::ZERO));
    }

    /// Shows nothing.
    pub fn close(&mut self) {
        self.set_rate(0.0);
        self.leave_engine();
        self.media = None;
        self.file = None;
        self.name.clear();
        self.shown = None;
        self.current = None;
        self.late = None;
        self.again = Default::default();
    }

    /// Whether the decoder is open (it opens in the background).
    pub fn stream_ready(&mut self) -> bool {
        self.stream().is_some()
    }

    fn stream(&mut self) -> Option<&mut crate::monitor::Stream> {
        if self.engine.is_some() {
            return None;
        }
        let f = self.file.clone().filter(|_| self.video)?;
        match self.streams.get(&f) {
            StreamState::Ready(s) => Some(s),
            _ => None,
        }
    }

    /// One frame of the source at its nominal rate.
    pub fn frame(&self) -> Time {
        self.frame_rate.frame()
    }

    /// The current position.
    pub fn position(&self) -> Time {
        self.pos
    }

    /// Where an Out mark at the current picture goes: the start of the next picture (the Out
    /// includes the picture under the playhead), from the file's own timestamps when it is open.
    pub fn out_point(&mut self) -> Time {
        let pos = self.pos;
        let fallback = pos + self.frame();
        let duration = self.duration;
        match self.stream() {
            Some(s) => {
                let n = s.frame_at(pos);
                if n + 1 < s.frame_count() {
                    s.time_of(n + 1)
                } else if duration > pos {
                    duration
                } else {
                    fallback
                }
            }
            None => fallback,
        }
    }

    /// Moves to a source time (pauses): the start of the picture shown then.
    pub fn seek(&mut self, t: Time) {
        self.set_rate(0.0);
        let t = t.max(Time::ZERO);
        if let Some(s) = self.stream() {
            let n = s.frame_at(t);
            self.pos = s.time_of(n);
            return;
        }
        let last = if self.duration > Time::ZERO { self.duration - self.frame() } else { t };
        self.pos = self.frame_rate.snap(t).clamp_to(Time::ZERO, last.max(Time::ZERO));
    }

    /// Steps whole pictures: to the next or previous presentation time in the file's index (on
    /// variable frame rate media pictures are not evenly spaced), else by the nominal rate.
    pub fn step(&mut self, frames: i64) {
        self.set_rate(0.0);
        let pos = self.pos;
        if let Some(s) = self.stream() {
            let last = s.frame_count().saturating_sub(1) as i64;
            let n = (s.frame_at(pos) as i64 + frames).clamp(0, last.max(0));
            self.pos = s.time_of(n as u64);
            return;
        }
        let t = self.pos + self.frame_rate.frames(frames);
        self.seek(t.max(Time::ZERO));
    }

    /// J/K/L: -1 reverse, 0 stop, 1 forward; repeating doubles the speed up to 4× (as the
    /// reference's source monitor).
    pub fn shuttle(&mut self, dir: i32) {
        let rate = self.rate;
        let next = match dir {
            0 => 0.0,
            d if (d > 0) == (rate > 0.0) && rate != 0.0 => (rate * 2.0).clamp(-4.0, 4.0),
            d => d as f64,
        };
        self.set_rate(next);
    }

    /// Sets the playback rate.
    pub fn set_rate(&mut self, rate: f64) {
        self.rate = rate;
        self.anchor = (rate != 0.0).then(|| (Instant::now(), self.pos));
        if rate == 0.0 {
            self.audio = None;
        }
    }

    /// The source timecode of a time (from the source's own start).
    pub fn timecode(&self, t: Time) -> String {
        let frames = self.frame_rate.frame_floor(t);
        splice_model::timecode::format(frames, self.frame_rate, self.frame_rate.is_drop_frame_rate())
    }

    /// Advances playback and draws the current frame. Returns whether it needs another frame
    /// soon (playing, or a frame still decoding).
    pub fn update(&mut self, gpu: Option<&GpuContext>) -> bool {
        let Some(file) = self.file.clone() else { return false };
        if self.engine.is_some() {
            return self.update_engine(gpu);
        }
        if !self.video {
            if let Some((at, from)) = self.anchor {
                let t = Time::from_secs_f64(from.as_secs_f64() + at.elapsed().as_secs_f64() * self.rate)
                    .unwrap_or(Time::ZERO);
                self.pos = t.clamp_to(Time::ZERO, self.duration);
                if (self.rate > 0.0 && self.pos >= self.duration) || (self.rate < 0.0 && self.pos == Time::ZERO) {
                    self.set_rate(0.0);
                }
            }
            self.play_sound(&file);
            return self.rate != 0.0;
        }
        let stream = match self.streams.get(&file) {
            StreamState::Opening => return true,
            StreamState::Failed(e) => {
                self.status = e.to_string();
                return false;
            }
            StreamState::Ready(s) => s,
        };
        let n = stream.frame_at(self.pos);
        if self.rate != 0.0 {
            if !stream.is_playing() || self.playing_rate != self.rate {
                stream.play(n, self.rate);
                self.playing_rate = self.rate;
            }
        } else {
            if stream.is_playing() {
                stream.pause();
            }
            self.playing_rate = 0.0;
            // Opened again: the picture its decoder handed out before is no longer here.
            if self.shown.is_none() {
                stream.show_again();
            }
            stream.seek(n);
        }
        let frame = stream.take();
        let count = stream.frame_count();
        // Waiting only while a picture is actually being decoded (an idle monitor already
        // showing its picture asks for no more frames).
        let waiting = frame.is_none() && stream.is_waiting();
        if let Some(f) = &frame {
            self.shown = Some(f.frame_number);
            if self.rate != 0.0 {
                self.pos = stream.time_of(f.frame_number);
                let at_end = if self.rate > 0.0 { f.frame_number + 1 >= count } else { f.frame_number == 0 };
                if at_end {
                    self.rate = 0.0;
                    self.anchor = None;
                    self.audio = None;
                    stream.pause();
                }
            }
        }
        let origin = stream.info.start;
        if self.rate == 1.0 {
            self.play_sound_from(&file, origin);
        } else {
            self.audio = None;
        }
        if let (Some(f), Some(ctx)) = (frame, gpu) {
            match ctx.upload(&f) {
                Ok(g) => {
                    let tagged = g.color;
                    self.current = Some((g, tagged));
                    self.redraw = true;
                    self.again = Default::default();
                }
                Err(e) => self.status = e,
            }
        }
        if let (true, Some(ctx), Some((g, tagged))) = (self.redraw, gpu, self.current.as_mut()) {
            let comp = self.comp.get_or_insert_with(|| {
                let mut c = ctx.compositor();
                // HLG and PQ as the program shows them on a Rec. 709 timeline.
                c.settings.tone_map = Some(splice_render::ToneMap::default());
                // This is the interface's thread.
                c.set_waits(false);
                c
            });
            g.color = self.reading.color(*tagged);
            if self.raw_signal {
                g.color = crate::input_colour::raw_signal(g.color);
            }
            if let Some((w, h)) = self.view.size() {
                let par = g.sample_aspect_ratio.map(|r| r.to_f64()).filter(|r| *r > 0.0).unwrap_or(1.0);
                let mut layer = Layer::new(g, Affine::fit(g.width, g.height, par, w, h));
                layer.colour = self.lut.clone().filter(|_| !self.raw_signal).map(|chain| LayerColour {
                    chain,
                    mix: 0.0,
                    secondaries: None,
                });
                let now = Instant::now();
                self.again.take(now);
                match self.view.show(ctx, comp, &[layer]) {
                    Ok(true) => {
                        if comp.take_refused() {
                            self.status.clear();
                        }
                        (self.redraw, self.late) = (false, None);
                        self.again = Default::default();
                    }
                    Ok(false) => drop(self.late.get_or_insert_with(Instant::now)),
                    Err(e) => {
                        (self.status, self.late) = (e, None);
                        if self.again.due_in(now).is_none() {
                            self.again.failed(now);
                        }
                    }
                }
            }
        }
        self.rate != 0.0 || waiting || self.late.is_some()
    }

    /// What to say of a picture that has been waiting for a while as [`Self::late`] says.
    pub fn preparing(&self) -> Option<&'static str> {
        let late = self.late.is_some_and(|t| t.elapsed() > crate::engine::A_WHILE);
        late.then_some(crate::engine::PREPARING).or_else(|| self.engine.as_ref()?.renderer.preparing())
    }

    /// [`crate::program::ProgramRenderer::tries_again`], for a file's own picture too.
    pub fn tries_again(&self) -> Option<std::time::Duration> {
        let own = self.again.due_in(Instant::now());
        own.or_else(|| self.engine.as_ref()?.renderer.tries_again())
    }

    /// The engine-drawn source: the position follows the wall clock while playing, and the
    /// frame there is asked of the engine (the previous one stays until it is drawn).
    fn update_engine(&mut self, gpu: Option<&GpuContext>) -> bool {
        if let Some((at, from)) = self.anchor {
            let t =
                Time::from_secs_f64(from.as_secs_f64() + at.elapsed().as_secs_f64() * self.rate).unwrap_or(Time::ZERO);
            let last = if self.duration > self.frame() { self.duration - self.frame() } else { Time::ZERO };
            self.pos = t.clamp_to(Time::ZERO, last);
            if (self.rate > 0.0 && t >= last) || (self.rate < 0.0 && self.pos == Time::ZERO) {
                self.set_rate(0.0);
            }
        }
        let (Some(ctx), Some(e)) = (gpu, self.engine.as_mut()) else { return false };
        let t = self.frame_rate.frames(self.frame_rate.frame_floor(self.pos));
        let playing = (self.rate != 0.0).then_some(self.rate);
        let req = RenderRequest { project: &e.project, time: t, playing, base: e.base.as_deref() };
        let drawn = e.renderer.render(ctx, &req, &mut self.view);
        match &drawn {
            Drawn::Unavailable(w) => self.status = w.clone(),
            // (Black: its length is not known yet, or it ends before this.)
            Drawn::Picture | Drawn::Black => {
                let notices = e.renderer.notices();
                e.no_picture = crate::notices::no_picture(notices).map(str::to_owned);
                self.status =
                    notices.iter().map(|n| crate::notices::said(&e.project, n)).collect::<Vec<_>>().join(" · ");
                self.shown = Some(self.frame_rate.frame_floor(t).max(0) as u64);
                self.redraw = false;
            }
            _ => {}
        }
        let waiting = drawn == Drawn::Waiting;
        e.last = drawn;
        self.rate != 0.0 || waiting
    }

    fn play_sound(&mut self, file: &std::path::Path) {
        if self.rate == 1.0 {
            self.play_sound_from(file, splice_media::Timestamp::new(0, splice_media::Rational::ONE));
        } else {
            self.audio = None;
        }
    }

    fn play_sound_from(&mut self, file: &std::path::Path, origin: splice_media::Timestamp) {
        if !self.audio_enabled || self.audio_failed || self.audio.is_some() {
            return;
        }
        match splice_player::audio_out::AudioOut::open(file.to_path_buf(), origin) {
            Ok(a) => {
                a.seek(self.pos.as_secs_f64());
                a.set_playing(true);
                self.audio = Some(a);
            }
            Err(e) => {
                // No device (or no sound in the file): play silently and stop retrying for this
                // source (the preference itself is left alone).
                self.audio_failed = true;
                log::debug!("source sound: {e}");
            }
        }
    }

    /// The marked range as text.
    pub fn marks_text(&self) -> String {
        match (self.mark_in, self.mark_out) {
            (None, None) => "No marks: the whole source".into(),
            (i, o) => {
                let i = i.unwrap_or(Time::ZERO);
                let o = o.unwrap_or(self.duration);
                format!("In {} · Out {} · {}", self.timecode(i), self.timecode(o - self.frame()), self.timecode(o - i))
            }
        }
    }
}
