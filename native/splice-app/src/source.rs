//! The source monitor: plays any source natively (no proxies) with J/K/L shuttle, frame steps,
//! In and Out marks and the track targets used by insert, overwrite and append.

use std::path::PathBuf;
use std::time::Instant;

use splice_media::ColorOverride;
use splice_model::{FrameRate, MediaId, Time};
use splice_render::{Affine, Compositor, Layer};

use crate::commands::SoundTarget;
use crate::monitor::{GpuContext, MonitorView, StreamState, Streams};

/// The source monitor's state.
pub struct SourceMonitor {
    /// The media item shown.
    pub media: Option<MediaId>,
    pub file: Option<PathBuf>,
    pub name: String,
    pub color: ColorOverride,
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
    /// The last frame uploaded, drawn again after a resize.
    current: Option<splice_render::GpuFrame>,
    /// The monitor was resized (or reopened): draw `current` again.
    pub redraw: bool,
    /// How far the item's own time is from its playable file's (a subclip's In in its parent).
    pub shift: Time,
    /// The original is missing and its proxy is playing.
    pub proxy: bool,
    audio_failed: bool,
}

impl SourceMonitor {
    /// An empty monitor whose frame cache is `cache_mib` MiB.
    pub fn new(cache_mib: usize) -> SourceMonitor {
        SourceMonitor {
            media: None,
            file: None,
            name: String::new(),
            color: ColorOverride::default(),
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
            shift: Time::ZERO,
            proxy: false,
            audio_failed: false,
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
        color: ColorOverride,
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
        self.color = color;
        self.shown = None;
        self.current = None;
        self.audio_failed = false;
        self.pos = at.clamp_to(Time::ZERO, duration.max(Time::ZERO));
    }

    /// Shows nothing.
    pub fn close(&mut self) {
        self.set_rate(0.0);
        self.media = None;
        self.file = None;
        self.name.clear();
        self.shown = None;
        self.current = None;
    }

    /// Whether the decoder is open (it opens in the background).
    pub fn stream_ready(&mut self) -> bool {
        self.stream().is_some()
    }

    fn stream(&mut self) -> Option<&mut crate::monitor::Stream> {
        let f = self.file.clone().filter(|_| self.video)?;
        match self.streams.get(&f, self.color) {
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
        let stream = match self.streams.get(&file, self.color) {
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
                    self.current = Some(g);
                    self.redraw = true;
                }
                Err(e) => self.status = e,
            }
        }
        if let (true, Some(ctx), Some(g)) = (self.redraw, gpu, self.current.as_ref()) {
            let comp = self.comp.get_or_insert_with(|| ctx.compositor());
            if let Some((w, h)) = self.view.size() {
                let par = g.sample_aspect_ratio.map(|r| r.to_f64()).filter(|r| *r > 0.0).unwrap_or(1.0);
                let fit = Affine::fit(g.width, g.height, par, w, h);
                match self.view.show(ctx, comp, &[Layer::new(g, fit)]) {
                    Ok(()) => self.redraw = false,
                    Err(e) => self.status = e,
                }
            }
        }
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
