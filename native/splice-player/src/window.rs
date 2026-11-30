//! The windowed player: winit window, wgpu surface, and the engine (a decode-ahead worker
//! filling a queue through the frame cache, the upload ring, the compositor), with the audio
//! clock.

use std::sync::Arc;
use std::time::{Duration, Instant};

use splice_media::{Direction, FrameCache, FrameIndex, IndexCache, ReadAhead, VideoDecoder, VideoOptions};
use splice_render::{Affine, Compositor, Gpu, GpuFrame, GpuOptions, Layer, Linearize, Presenter, Uploader};
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{ElementState, MouseButton, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{Key, NamedKey};
use winit::window::{Window, WindowId};

use crate::Args;
use crate::audio_out::AudioOut;
use crate::stats::{peak_rss_mib, summarize};

struct Stats {
    presented: u64,
    dropped: u64,
    decode_ms: Vec<f64>,
    upload_ms: Vec<f64>,
    gpu_ms: Vec<f64>,
    present_ms: Vec<f64>,
    started: Instant,
    play_started: Option<(Instant, u64)>,
}

struct Running {
    window: Arc<Window>,
    gpu: Gpu,
    presenter: Presenter,
    up: Uploader,
    comp: Compositor,
    target: Option<splice_render::wgpu::Texture>,
    ra: ReadAhead,
    cache: Arc<FrameCache>,
    index: Arc<FrameIndex>,
    generation: u64,
    direction: Direction,
    /// Frames advanced per display slot (shuttle speed).
    step: u64,
    /// Where the current play request started, and when.
    play_from: (u64, Instant),
    /// A seek waiting for its frame.
    wanted: Option<u64>,
    audio: Option<AudioOut>,
    audio_status: String,
    current: Option<GpuFrame>,
    shown: Option<(u64, f64)>,
    rate: f64,
    stats: Stats,
    last_overlay: Instant,
    show_overlay: bool,
    cursor_x: f64,
    frame_count: u64,
    decoder_name: String,
    needs_present: bool,
}

pub fn run(args: Args) -> Result<(), Box<dyn std::error::Error>> {
    let event_loop = EventLoop::new()?;
    let mut app = App { args, running: None, error: None };
    event_loop.run_app(&mut app)?;
    match app.error {
        Some(e) => Err(e.into()),
        None => Ok(()),
    }
}

struct App {
    args: Args,
    running: Option<Running>,
    error: Option<String>,
}

impl App {
    fn start(&mut self, el: &ActiveEventLoop) -> Result<(), Box<dyn std::error::Error>> {
        let name = self.args.file.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
        let window = Arc::new(
            el.create_window(
                Window::default_attributes()
                    .with_title(format!("splice-player — {name}"))
                    .with_inner_size(LogicalSize::new(1280.0, 720.0)),
            )?,
        );
        let instance = Gpu::instance(None);
        let surface = instance.create_surface(window.clone())?;
        let gpu = Gpu::with_instance(
            instance,
            &GpuOptions { software: self.args.software_gpu, ..Default::default() },
            Some(&surface),
        )?;
        let size = window.inner_size();
        let presenter = Presenter::new(&gpu, surface, size.width, size.height)?;
        let mut comp = Compositor::new(&gpu);
        // The monitor shows display light (BT.1886 for SDR), encoded for the surface.
        comp.settings.linearize = Linearize::Display;
        let index_cache = IndexCache::default_location().map(|d| Arc::new(IndexCache::new(d)));
        let options = VideoOptions { hw: self.args.hw.clone(), index_cache, ..Default::default() };
        let dec = VideoDecoder::open(&self.args.file, &options)?;
        let info = dec.info().clone();
        let index = dec.index().clone();
        let decoder_name = format!(
            "{} {}x{} {} | {}",
            info.codec,
            info.width,
            info.height,
            info.pix_fmt.to_lowercase(),
            match dec.hw_status().active {
                Some(api) => format!("{api:?}"),
                None => "software".into(),
            }
        );
        let (audio, audio_status) = if self.args.no_audio {
            (None, "off (--no-audio): wall clock".to_string())
        } else {
            match AudioOut::open(self.args.file.clone(), info.start) {
                Ok(a) => {
                    let s = format!("{} Hz {} ch on {}", a.rate, a.channels, a.device);
                    (Some(a), s)
                }
                Err(e) => (None, format!("{e}: wall clock")),
            }
        };
        eprintln!("audio: {audio_status}");
        eprintln!("gpu: {} ({}, {})", gpu.summary.name, gpu.summary.backend, gpu.summary.device_type);
        let cache = FrameCache::new(self.args.cache_mib.unwrap_or(1024) << 20);
        let ra = ReadAhead::for_decoder(splice_media::readahead::Owned(dec), cache.clone(), 8)?;
        let mut running = Running {
            window,
            gpu,
            presenter,
            up: Uploader::new(),
            comp,
            target: None,
            ra,
            cache,
            index,
            generation: 0,
            direction: Direction::Forward,
            step: 1,
            play_from: (0, Instant::now()),
            wanted: None,
            audio,
            audio_status,
            current: None,
            shown: None,
            rate: 0.0,
            stats: Stats {
                presented: 0,
                dropped: 0,
                decode_ms: vec![],
                upload_ms: vec![],
                gpu_ms: vec![],
                present_ms: vec![],
                started: Instant::now(),
                play_started: None,
            },
            last_overlay: Instant::now() - Duration::from_secs(1),
            show_overlay: true,
            cursor_x: 0.0,
            frame_count: info.frame_count as u64,
            decoder_name,
            needs_present: false,
        };
        running.seek(self.args.start);
        if self.args.exit_after.is_some() {
            running.set_rate(1.0);
        }
        self.running = Some(running);
        Ok(())
    }

    fn finish(&mut self, el: &ActiveEventLoop) {
        if let Some(r) = self.running.as_mut() {
            r.ra.pause();
            if let Some(path) = &self.args.stats_json {
                let json = r.report();
                if let Err(e) = std::fs::write(path, serde_json::to_string_pretty(&json).unwrap_or_default()) {
                    eprintln!("stats: {e}");
                }
            }
            eprintln!("{}", serde_json::to_string(&r.report()).unwrap_or_default());
        }
        self.running = None;
        el.exit();
    }
}

impl Running {
    fn current_frame(&self) -> u64 {
        frame_for_controls(self.wanted, self.shown.map(|s| s.0))
    }

    /// Shows frame `n` (paused).
    fn seek(&mut self, frame: u64) {
        let n = frame.min(self.frame_count.saturating_sub(1));
        if self.rate != 0.0 {
            self.play(n);
            return;
        }
        self.generation = self.ra.seek(n);
        self.wanted = Some(n);
    }

    fn play(&mut self, from: u64) {
        self.direction = if self.rate < 0.0 { Direction::Reverse } else { Direction::Forward };
        self.step = self.rate.abs().max(1.0) as u64;
        self.generation = self.ra.play(from, self.direction, self.step);
        self.play_from = (from, Instant::now());
        self.wanted = None;
        if let Some(a) = &self.audio {
            let t = self.index.time_of(self.index.pts.get(from as usize).copied().unwrap_or(0)).to_f64();
            a.seek(t);
            a.set_playing(self.rate == 1.0);
        }
    }

    fn set_rate(&mut self, rate: f64) {
        if rate == 0.0 && self.rate == 0.0 {
            return;
        }
        let from = self.current_frame();
        self.rate = rate;
        if rate == 0.0 {
            if let Some(a) = &self.audio {
                a.set_playing(false);
            }
            self.generation = self.ra.pause();
            return;
        }
        if self.stats.play_started.is_none() {
            self.stats.play_started = Some((Instant::now(), self.stats.presented));
        }
        self.play(from);
    }

    /// The frame due now in the current play request.
    fn due(&self) -> u64 {
        let (from, at) = self.play_from;
        if let (Some(a), Direction::Forward, 1) = (&self.audio, self.direction, self.step) {
            // The audio clock: the frame shown at the sample the device is about to play.
            let t = splice_media::Rational::from_f64_with_den(a.clock().max(0.0), 1_000_000);
            return self.index.frame_at(t) as u64;
        }
        // The wall clock, mapped to a frame through the presentation timestamps (not a nominal
        // frame rate: variable frame rate plays at its own pace).
        self.index.frame_due(from, at.elapsed().as_secs_f64(), self.rate)
    }

    /// Takes the frame to show now, if there is a new one, and uploads it.
    fn pick(&mut self) -> Result<(), splice_render::Error> {
        let frame = if let Some(n) = self.wanted {
            let f = self.ra.take(self.generation, n);
            if f.is_some() {
                self.wanted = None;
            }
            f
        } else if self.rate != 0.0 {
            let (f, skipped) = self.ra.take_due(self.generation, self.due(), self.direction);
            self.stats.dropped += skipped;
            f
        } else {
            None
        };
        let Some(f) = frame else { return Ok(()) };
        let t = Instant::now();
        let g = splice_render::catch_panic(|| self.up.upload(&self.gpu, &f))?;
        self.stats.upload_ms.push(t.elapsed().as_secs_f64() * 1e3);
        let ra = self.ra.stats();
        self.stats.decode_ms.push(ra.decode_ms / ra.decoded.max(1) as f64);
        self.shown = Some((f.frame_number, f.time.to_f64()));
        self.current = Some(g);
        self.needs_present = true;
        let at_end = match self.direction {
            Direction::Forward => f.frame_number + self.step >= self.frame_count,
            Direction::Reverse => f.frame_number < self.step,
        };
        if at_end && self.rate != 0.0 {
            self.set_rate(0.0);
        }
        Ok(())
    }

    fn present(&mut self) -> Result<(), splice_render::Error> {
        if self.last_overlay.elapsed() > Duration::from_millis(250) {
            self.last_overlay = Instant::now();
            let bitmap = splice_render::text::render(&self.overlay_lines());
            self.presenter.set_overlay(&self.gpu, &bitmap);
        }
        let Some(frame) = &self.current else { return Ok(()) };
        let (w, h) = (self.presenter.config.width, self.presenter.config.height);
        if self.target.as_ref().is_none_or(|t| (t.width(), t.height()) != (w, h)) {
            self.target = Some(Compositor::target(&self.gpu, w, h)?);
        }
        let Some(target) = &self.target else { return Ok(()) };
        // The picture fitted to the window with its pixel aspect ratio.
        let fit = Affine::fit_frame(frame, w, h);
        let t = Instant::now();
        let (gpu, comp, presenter, overlay) = (&self.gpu, &mut self.comp, &mut self.presenter, self.show_overlay);
        splice_render::catch_panic(|| comp.compose(gpu, target, &[Layer::new(frame, fit)]).map(|_| ()))?;
        self.stats.gpu_ms.push(t.elapsed().as_secs_f64() * 1e3);
        let p = splice_render::catch_panic(|| presenter.present_composite(gpu, target, overlay, 2))?;
        self.stats.present_ms.push(p.present_ms);
        self.stats.presented += 1;
        self.needs_present = false;
        Ok(())
    }

    fn overlay_lines(&self) -> Vec<String> {
        let last = |v: &Vec<f64>| v.iter().rev().take(24).sum::<f64>() / v.len().clamp(1, 24) as f64;
        let (n, t) = self.shown.unwrap_or((0, 0.0));
        let cache = self.cache.stats();
        vec![
            format!("decoder  {}", self.decoder_name),
            format!("gpu      {} ({})", self.gpu.summary.name, self.gpu.summary.backend),
            format!(
                "decode {:6.2} ms  upload {:5.2} ms  composite {:5.2} ms  present {:5.2} ms",
                last(&self.stats.decode_ms),
                last(&self.stats.upload_ms),
                last(&self.stats.gpu_ms),
                last(&self.stats.present_ms)
            ),
            format!(
                "frame {n}/{}  {:8.3}s  {:+.0}x  dropped {}  presented {}  cache {:.0} MiB {:.0}% hits",
                self.frame_count,
                t,
                self.rate,
                self.stats.dropped,
                self.stats.presented,
                cache.bytes as f64 / (1 << 20) as f64,
                cache.hit_rate() * 100.0
            ),
            format!("audio    {}", self.audio_status),
        ]
    }

    fn report(&self) -> serde_json::Value {
        let play = self.stats.play_started.map(|(at, n)| {
            let secs = at.elapsed().as_secs_f64();
            serde_json::json!({ "seconds": secs, "fps": (self.stats.presented - n) as f64 / secs })
        });
        serde_json::json!({
            "presented": self.stats.presented,
            "dropped": self.stats.dropped,
            "playback": play,
            "decode_ms": summarize(&self.stats.decode_ms),
            "upload_ms": summarize(&self.stats.upload_ms),
            "composite_ms": summarize(&self.stats.gpu_ms),
            "present_ms": summarize(&self.stats.present_ms),
            "decoder": self.decoder_name,
            "gpu": self.gpu.summary,
            "surface_format": format!("{:?}", self.presenter.format()),
            "audio": self.audio_status,
            "audio_underruns": self.audio.as_ref().map(|a| a.underruns()),
            "window": [self.presenter.config.width, self.presenter.config.height],
            "cache": self.cache.stats(),
            "read_ahead": self.ra.stats(),
            "seconds": self.stats.started.elapsed().as_secs_f64(),
            "peak_rss_mib": peak_rss_mib(),
        })
    }
}

fn frame_for_controls(wanted: Option<u64>, shown: Option<u64>) -> u64 {
    wanted.or(shown).unwrap_or(0)
}

impl ApplicationHandler for App {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.running.is_none()
            && let Err(e) = self.start(el)
        {
            self.error = Some(e.to_string());
            el.exit();
        }
    }

    fn window_event(&mut self, el: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        let Some(r) = self.running.as_mut() else { return };
        match event {
            WindowEvent::CloseRequested => self.finish(el),
            WindowEvent::Resized(size) => {
                r.presenter.resize(&r.gpu, size.width, size.height);
                r.needs_present = true;
            }
            WindowEvent::RedrawRequested => {
                if let Err(e) = r.present() {
                    log::warn!("present: {e}");
                }
            }
            WindowEvent::CursorMoved { position, .. } => r.cursor_x = position.x,
            WindowEvent::MouseInput { state: ElementState::Pressed, button: MouseButton::Left, .. } => {
                let w = r.presenter.config.width.max(1) as f64;
                let frame = ((r.cursor_x / w).clamp(0.0, 1.0) * r.frame_count.saturating_sub(1) as f64) as u64;
                r.seek(frame);
            }
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => {
                let current = r.current_frame();
                match event.logical_key.as_ref() {
                    Key::Named(NamedKey::Space) => {
                        let rate = if r.rate == 0.0 { 1.0 } else { 0.0 };
                        r.set_rate(rate);
                    }
                    Key::Named(NamedKey::ArrowRight) => {
                        r.set_rate(0.0);
                        r.seek((current + 1).min(r.frame_count.saturating_sub(1)));
                    }
                    Key::Named(NamedKey::ArrowLeft) => {
                        r.set_rate(0.0);
                        r.seek(current.saturating_sub(1));
                    }
                    Key::Named(NamedKey::Home) => r.seek(0),
                    Key::Named(NamedKey::End) => r.seek(r.frame_count.saturating_sub(1)),
                    Key::Named(NamedKey::Escape) => self.finish(el),
                    Key::Character(c) => match c.to_lowercase().as_str() {
                        "k" => r.set_rate(0.0),
                        "l" => {
                            let rate = if r.rate <= 0.0 { 1.0 } else { (r.rate * 2.0).min(8.0) };
                            r.set_rate(rate);
                        }
                        "j" => {
                            let rate = if r.rate >= 0.0 { -1.0 } else { (r.rate * 2.0).max(-8.0) };
                            r.set_rate(rate);
                        }
                        "s" => {
                            r.show_overlay = !r.show_overlay;
                            r.needs_present = true;
                        }
                        "q" => self.finish(el),
                        _ => {}
                    },
                    _ => {}
                }
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        let Some(r) = self.running.as_mut() else { return };
        if let Err(e) = r.pick() {
            log::warn!("upload: {e}");
        }
        if r.needs_present || r.last_overlay.elapsed() > Duration::from_millis(500) {
            r.window.request_redraw();
        }
        if let Some(limit) = self.args.exit_after
            && r.stats.presented >= limit
        {
            self.finish(el);
            return;
        }
        let wait = if r.rate != 0.0 { Duration::from_millis(2) } else { Duration::from_millis(20) };
        el.set_control_flow(ControlFlow::WaitUntil(Instant::now() + wait));
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_pending_seek_is_the_position_for_play_and_shuttle() {
        assert_eq!(super::frame_for_controls(Some(624), Some(0)), 624);
        assert_eq!(super::frame_for_controls(None, Some(12)), 12);
        assert_eq!(super::frame_for_controls(None, None), 0);
    }
}
