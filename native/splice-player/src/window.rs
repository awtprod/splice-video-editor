//! The windowed player: winit window, wgpu surface, a decode thread, audio-clock sync.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, SyncSender};
use std::time::{Duration, Instant};

use splice_media::{VideoDecoder, VideoFrame, VideoOptions};
use splice_render::{Converter, Gpu, GpuOptions, Linearize, Presenter};
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{ElementState, MouseButton, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{Key, NamedKey};
use winit::window::{Window, WindowId};

use crate::Args;
use crate::audio_out::AudioOut;
use crate::stats::{peak_rss_mib, summarize};

enum Cmd {
    Seek {
        frame: u64,
        generation: u64,
    },
    /// +1 forward, -1 reverse, 0 hold.
    Direction(i32),
    Quit,
}

struct Msg {
    generation: u64,
    frame: VideoFrame,
    decode_ms: f64,
}

/// Decodes on its own thread: sequentially forward, by exact seeks in reverse.
fn decode_thread(mut dec: VideoDecoder, cmds: Receiver<Cmd>, out: SyncSender<Msg>) {
    let mut generation = 0;
    let mut direction = 0;
    let mut pending_seek: Option<u64> = None;
    let mut next: Option<u64> = None; // last frame sent
    let count = dec.info().frame_count as u64;
    loop {
        let idle = direction == 0 && pending_seek.is_none();
        let first = if idle {
            match cmds.recv() {
                Ok(c) => Some(c),
                Err(_) => return,
            }
        } else {
            cmds.try_recv().ok()
        };
        let mut cmd = first;
        while let Some(c) = cmd {
            match c {
                Cmd::Seek { frame, generation: g } => {
                    pending_seek = Some(frame.min(count.saturating_sub(1)));
                    generation = g;
                }
                Cmd::Direction(d) => direction = d,
                Cmd::Quit => return,
            }
            cmd = cmds.try_recv().ok();
        }
        let started = Instant::now();
        let result = if let Some(n) = pending_seek.take() {
            dec.seek_frame(n).map(Some)
        } else if direction > 0 {
            dec.next_frame()
        } else if direction < 0 {
            match next {
                Some(n) if n > 0 => dec.seek_frame(n - 1).map(Some),
                _ => {
                    direction = 0;
                    continue;
                }
            }
        } else {
            continue;
        };
        match result {
            Ok(Some(frame)) => {
                next = Some(frame.frame_number);
                let msg = Msg { generation, frame, decode_ms: started.elapsed().as_secs_f64() * 1e3 };
                if out.send(msg).is_err() {
                    return;
                }
            }
            Ok(None) => direction = 0,
            // One bad frame: log it and keep playing.
            Err(e) if !e.is_fatal() => log::warn!("decode: {e}"),
            Err(e) => {
                log::error!("decode: {e}");
                direction = 0;
            }
        }
    }
}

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
    conv: Converter,
    cmds: Sender<Cmd>,
    frames: Receiver<Msg>,
    worker: Option<std::thread::JoinHandle<()>>,
    audio: Option<AudioOut>,
    audio_status: String,
    generation: u64,
    queue: VecDeque<Msg>,
    shown: Option<(u64, f64)>,
    rate: f64,
    clock_base: (Instant, f64),
    stats: Stats,
    last_overlay: Instant,
    show_overlay: bool,
    cursor_x: f64,
    frame_count: u64,
    frame_period: f64,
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
        let mut conv = Converter::new(&gpu);
        // The monitor shows display light (BT.1886 for SDR), encoded for the surface.
        conv.settings.linearize = Linearize::Display;
        conv.settings.write_signal = false;
        let dec =
            VideoDecoder::open(&self.args.file, &VideoOptions { hw: self.args.hw.clone(), ..Default::default() })?;
        let info = dec.info().clone();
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
        let (cmd_tx, cmd_rx) = std::sync::mpsc::channel();
        let (frame_tx, frame_rx) = std::sync::mpsc::sync_channel(6);
        let worker = std::thread::spawn(move || decode_thread(dec, cmd_rx, frame_tx));
        let frame_period = info.frame_rate.and_then(|r| r.recip()).map_or(1.0 / 24.0, |p| p.to_f64());
        let mut running = Running {
            window,
            gpu,
            presenter,
            conv,
            cmds: cmd_tx,
            frames: frame_rx,
            worker: Some(worker),
            audio,
            audio_status,
            generation: 0,
            queue: VecDeque::new(),
            shown: None,
            rate: 0.0,
            clock_base: (Instant::now(), 0.0),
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
            frame_period,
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
            let _ = r.cmds.send(Cmd::Quit);
            while r.frames.try_recv().is_ok() {}
            if let Some(path) = &self.args.stats_json {
                let json = r.report();
                if let Err(e) = std::fs::write(path, serde_json::to_string_pretty(&json).unwrap_or_default()) {
                    eprintln!("stats: {e}");
                }
            }
            eprintln!("{}", serde_json::to_string(&r.report()).unwrap_or_default());
            if let Some(w) = r.worker.take() {
                while r.frames.try_recv().is_ok() {}
                drop(std::mem::replace(&mut r.frames, std::sync::mpsc::sync_channel(1).1));
                let _ = w.join();
            }
        }
        el.exit();
    }
}

impl Running {
    fn clock(&self) -> f64 {
        if let (Some(a), true) = (&self.audio, self.rate == 1.0) {
            return a.clock();
        }
        self.clock_base.1 + self.clock_base.0.elapsed().as_secs_f64() * self.rate
    }

    fn current_time(&self) -> f64 {
        self.shown.map(|s| s.1).unwrap_or(0.0)
    }

    fn seek(&mut self, frame: u64) {
        self.generation += 1;
        self.queue.clear();
        let _ = self.cmds.send(Cmd::Seek { frame, generation: self.generation });
        if self.rate != 0.0 {
            let t = frame as f64 * self.frame_period;
            self.clock_base = (Instant::now(), t);
            if let Some(a) = &self.audio {
                a.seek(t);
            }
        }
    }

    fn set_rate(&mut self, rate: f64) {
        let t = self.current_time();
        self.rate = rate;
        self.clock_base = (Instant::now(), t);
        let direction = if rate > 0.0 {
            1
        } else if rate < 0.0 {
            -1
        } else {
            0
        };
        let _ = self.cmds.send(Cmd::Direction(direction));
        if let Some(a) = &self.audio {
            a.set_playing(rate == 1.0);
            if rate == 1.0 {
                a.seek(t);
            }
        }
        if rate != 0.0 && self.stats.play_started.is_none() {
            self.stats.play_started = Some((Instant::now(), self.stats.presented));
        }
    }

    /// Takes decoded frames and picks the one due now. Returns the frame to show, if new.
    fn pick(&mut self) -> Option<Msg> {
        while let Ok(m) = self.frames.try_recv() {
            if m.generation == self.generation {
                self.queue.push_back(m);
            }
        }
        if self.rate == 0.0 {
            // Paused: show what the last seek produced.
            return self.queue.pop_front();
        }
        let now = self.clock();
        let mut pick = None;
        while let Some(front) = self.queue.front() {
            let t = front.frame.time.to_f64();
            let due = if self.rate > 0.0 { t <= now + 1e-4 } else { t >= now - 1e-4 };
            if !due {
                break;
            }
            if pick.is_some() {
                self.stats.dropped += 1;
            }
            pick = self.queue.pop_front();
        }
        pick
    }

    fn show(&mut self, msg: Msg) -> Result<(), splice_render::Error> {
        let t = splice_render::catch_panic(|| self.conv.convert(&self.gpu, &msg.frame, true))?;
        self.shown = Some((msg.frame.frame_number, msg.frame.time.to_f64()));
        self.stats.decode_ms.push(msg.decode_ms);
        self.stats.upload_ms.push(t.upload_ms);
        self.stats.gpu_ms.push(t.gpu_ms);
        self.needs_present = true;
        if msg.frame.frame_number + 1 >= self.frame_count && self.rate > 0.0 {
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
        let Some(picture) = self.conv.linear() else { return Ok(()) };
        let picture = picture.clone();
        let (presenter, gpu, overlay) = (&mut self.presenter, &self.gpu, self.show_overlay);
        let p = splice_render::catch_panic(|| presenter.present(gpu, &picture, overlay, 2))?;
        self.stats.present_ms.push(p.present_ms);
        self.stats.presented += 1;
        self.needs_present = false;
        Ok(())
    }

    fn overlay_lines(&self) -> Vec<String> {
        let last = |v: &Vec<f64>| v.iter().rev().take(24).sum::<f64>() / v.len().clamp(1, 24) as f64;
        let (n, t) = self.shown.unwrap_or((0, 0.0));
        vec![
            format!("decoder  {}", self.decoder_name),
            format!("gpu      {} ({})", self.gpu.summary.name, self.gpu.summary.backend),
            format!(
                "decode {:6.2} ms  upload {:5.2} ms  gpu {:5.2} ms  present {:5.2} ms",
                last(&self.stats.decode_ms),
                last(&self.stats.upload_ms),
                last(&self.stats.gpu_ms),
                last(&self.stats.present_ms)
            ),
            format!(
                "frame {n}/{}  {:8.3}s  {:+.0}x  dropped {}  presented {}",
                self.frame_count, t, self.rate, self.stats.dropped, self.stats.presented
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
            "gpu_ms": summarize(&self.stats.gpu_ms),
            "present_ms": summarize(&self.stats.present_ms),
            "decoder": self.decoder_name,
            "gpu": self.gpu.summary,
            "surface_format": format!("{:?}", self.presenter.format()),
            "audio": self.audio_status,
            "audio_underruns": self.audio.as_ref().map(|a| a.underruns()),
            "window": [self.presenter.config.width, self.presenter.config.height],
            "seconds": self.stats.started.elapsed().as_secs_f64(),
            "peak_rss_mib": peak_rss_mib(),
        })
    }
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
                let current = r.shown.map(|s| s.0).unwrap_or(0);
                match event.logical_key.as_ref() {
                    Key::Named(NamedKey::Space) => {
                        let rate = if r.rate == 0.0 { 1.0 } else { 0.0 };
                        r.set_rate(rate);
                    }
                    Key::Named(NamedKey::ArrowRight) => {
                        r.set_rate(0.0);
                        r.seek((current + 1).min(r.frame_count - 1));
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
        if let Some(msg) = r.pick()
            && let Err(e) = r.show(msg)
        {
            log::warn!("convert: {e}");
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
