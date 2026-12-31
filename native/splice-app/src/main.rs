//! `splice-app`: the Splice editor.
//!
//! ```text
//! splice-app [project.splice]      open a project (or a reference .splice.json)
//!   --version                      print the version and build, then quit
//!   --size WxH                     window size
//!   --config DIR                   settings folder (default: the user's configuration folder)
//!   --no-recovery                  do not offer to recover autosaves
//!   --open-source NAME             open the media item NAME in the source monitor
//!   --bench-timeline N             frame-time measurement: N clips, scripted zoom/scroll/drag
//!   --bench-out FILE               write the measurement as JSON
//!   --screenshot FILE              save a PNG of the window after --screenshot-after frames, then quit
//!   --resize-stress N              play and resize the window N times, then quit (tests)
//!   --mcp                          no window: another program edits the project over the Model
//!                                  Context Protocol on standard input and output
//!   --mcp-window                   the same, in the window that is open (which must allow it)
//!   --mcp-pictures                 with --mcp: the other program may be shown frames
//!   --crash-test                   panic at once, as a crash would (checks crash reports)
//! ```
//! The log file and crash reports go to the logs folder (`SPLICE_LOG_DIR`; see
//! `splice_app::crashlog`).
//! `SPLICE_GPU=software` picks the software adapter (lavapipe, WARP); `SPLICE_GPU_ADAPTER=Intel`
//! picks one by name.

// No console window behind the editor on Windows (release builds; debug builds keep it).
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use std::path::PathBuf;
use std::sync::Arc;

/// [`splice_app::crashlog::tell`].
macro_rules! say {
    ($($t:tt)*) => { splice_app::crashlog::tell(format_args!($($t)*)) };
}

use splice_app::app::{SpliceApp, Startup};
use splice_app::monitor::GpuContext;
use splice_render::{Gpu, GpuOptions};

mod bench;
mod surface_guard;

struct Args {
    project: Option<PathBuf>,
    size: (f32, f32),
    config: Option<PathBuf>,
    no_recovery: bool,
    bench_clips: Option<usize>,
    bench_out: Option<PathBuf>,
    screenshot: Option<PathBuf>,
    screenshot_after: u32,
    open_source: Option<String>,
    resize_stress: Option<u32>,
    crash_test: bool,
    mcp: bool,
    mcp_window: bool,
    mcp_pictures: bool,
    /// As an AI agent in a project that somebody shares: in which.
    mcp_join: Option<splice_app::together::tools::Want>,
    /// What the others call it.
    called: Option<String>,
}

/// `--resize-stress N`: plays the program monitor (restarting at the end) and resizes the window
/// N times, a few frames apart, then reports and quits. Any wgpu validation error it provokes
/// is in the log (CI fails on one).
struct Stress {
    left: u32,
    done: u32,
    next: u32,
    size: (f32, f32),
    presented_at_start: Option<u64>,
}

impl Stress {
    const START: u32 = 30;
    const EVERY: u32 = 6;
    const SETTLE: u32 = 30;

    fn new(n: u32, size: (f32, f32)) -> Stress {
        Stress { left: n, done: 0, next: Self::START, size, presented_at_start: None }
    }

    /// Returns true when done.
    fn step(
        &mut self,
        app: &mut SpliceApp,
        ctx: &egui::Context,
        frame_no: u32,
        guard: &surface_guard::SurfaceGuard,
    ) -> bool {
        use splice_app::keymap::Action;
        ctx.request_repaint();
        if frame_no < self.next {
            return false;
        }
        if self.presented_at_start.is_none() {
            self.presented_at_start = Some(app.program.view.presented);
        }
        if self.left == 0 {
            let presented = app.program.view.presented - self.presented_at_start.unwrap_or(0);
            println!("resize stress: {} resizes, {presented} program frames presented", self.done);
            eprintln!("resize stress: {} resizes, {presented} program frames presented", self.done);
            return true;
        }
        // Keep the program monitor rendering: play, and start again from the top at the end.
        if app.transport.rate == 0.0 {
            let _ = app.action(Action::GoStart);
            let _ = app.action(Action::PlayPause);
        }
        let k = if self.done.is_multiple_of(2) { 0.75 } else { 1.0 };
        // eframe applies the size after this frame's paint and reconfigures there.
        guard.changed();
        ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(egui::vec2(self.size.0 * k, self.size.1 * k)));
        self.done += 1;
        self.left -= 1;
        self.next = frame_no + if self.left == 0 { Self::SETTLE } else { Self::EVERY };
        false
    }
}

fn parse() -> Result<Args, String> {
    let mut a = Args {
        project: None,
        size: (1600.0, 960.0),
        config: None,
        no_recovery: false,
        bench_clips: None,
        bench_out: None,
        screenshot: None,
        screenshot_after: 30,
        open_source: None,
        resize_stress: None,
        crash_test: false,
        mcp: false,
        mcp_window: false,
        mcp_pictures: false,
        mcp_join: None,
        called: None,
    };
    let mut it = std::env::args().skip(1).peekable();
    while let Some(arg) = it.next() {
        if arg == "--mcp-join" {
            // (Which project is said only where there are several. An invitation lets whoever has it in, and
            // command lines can be seen by others: it may also be given in the environment.)
            let which = it.next_if(|v| !v.starts_with('-')).or_else(|| std::env::var("SPLICE_INVITATION").ok());
            (a.mcp, a.mcp_join) = (true, Some(which.unwrap_or_default().parse()?));
            continue;
        }
        let mut value = |name: &str| it.next().ok_or_else(|| format!("{name} needs a value"));
        match arg.as_str() {
            "--as" => a.called = Some(value("--as")?),
            "--size" => {
                let v = value("--size")?;
                let (w, h) = v.split_once('x').ok_or("--size is WxH")?;
                a.size = (w.parse().map_err(|_| "bad width")?, h.parse().map_err(|_| "bad height")?);
            }
            "--config" => a.config = Some(PathBuf::from(value("--config")?)),
            "--no-recovery" => a.no_recovery = true,
            "--crash-test" => a.crash_test = true,
            "--mcp" => a.mcp = true,
            "--mcp-window" => a.mcp_window = true,
            "--mcp-pictures" => a.mcp_pictures = true,
            "--open-source" => a.open_source = Some(value("--open-source")?),
            "--resize-stress" => {
                a.resize_stress = Some(value("--resize-stress")?.parse().map_err(|_| "bad resize count")?)
            }
            "--bench-timeline" => {
                a.bench_clips = Some(value("--bench-timeline")?.parse().map_err(|_| "bad clip count")?)
            }
            "--bench-out" => a.bench_out = Some(PathBuf::from(value("--bench-out")?)),
            "--screenshot" => a.screenshot = Some(PathBuf::from(value("--screenshot")?)),
            "--screenshot-after" => {
                a.screenshot_after = value("--screenshot-after")?.parse().map_err(|_| "bad frame count")?
            }
            "-V" | "--version" => {
                println!("splice-app {}", splice_app::about::build_info().line());
                std::process::exit(0);
            }
            "-h" | "--help" => {
                println!(
                    "splice-app [project] [--version] [--resize-stress N] [--size WxH] [--config DIR] [--no-recovery] [--bench-timeline N --bench-out FILE] [--screenshot FILE [--screenshot-after N]] [--crash-test]\nsplice-app --mcp [project] [--mcp-pictures] [--config DIR]\nsplice-app --mcp-window [--config DIR]\nsplice-app --mcp-join [INVITATION or name of a shared project] [--as NAME] [--mcp-pictures] [--config DIR]"
                );
                std::process::exit(0);
            }
            s if s.starts_with('-') => return Err(format!("unknown option {s}")),
            s => a.project = Some(PathBuf::from(s)),
        }
    }
    Ok(a)
}

struct App {
    app: SpliceApp,
    /// Holds background GPU submissions while the surface may be reconfigured.
    guard: Arc<surface_guard::SurfaceGuard>,
    /// `--resize-stress`: resizes the window while the program monitor plays.
    stress: Option<Stress>,
    bench: Option<bench::Driver>,
    /// Where the pointer is while files are dragged over the window.
    pointer: Option<splice_app::drops::Pointer>,
    frames: u32,
    screenshot: Option<(PathBuf, u32)>,
    shot: Arc<std::sync::Mutex<Option<Arc<egui::ColorImage>>>>,
}

impl eframe::App for App {
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        if let Some(b) = self.bench.as_mut() {
            b.inject(&mut self.app, ctx, raw);
        }
        splice_app::drops::aim(&mut self.app.drops, self.pointer.as_ref(), ctx, raw);
    }

    fn logic(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        // (Of a hidden window the pointer is as it was when it was last shown.)
        let hands_off = ctx.input(|i| i.viewport().visible() != Some(false) && i.pointer.any_down());
        self.app.unseen_frame(ctx, hands_off);
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        if let (Some(b), Some(cpu)) = (self.bench.as_mut(), frame.info().cpu_usage) {
            b.record_cpu(cpu as f64 * 1000.0);
        }
        self.guard.begin_frame(ui.ctx());
        self.app.frame(ui);
        if let Some(st) = &mut self.stress
            && st.step(&mut self.app, ui.ctx(), self.frames, &self.guard)
        {
            self.stress = None;
            (self.app.allow_close, self.app.discard_on_exit) = (true, true);
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
        }
        self.frames += 1;
        let ctx = ui.ctx().clone();
        if let Some(b) = self.bench.as_mut() {
            if b.done() {
                b.finish(&self.app);
                self.bench = None;
                // A measurement's edits are not work to keep: close without asking.
                (self.app.allow_close, self.app.discard_on_exit) = (true, true);
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            } else {
                ctx.request_repaint();
            }
        }
        if let Some((_, after)) = &self.screenshot {
            if self.frames == *after {
                let slot = self.shot.clone();
                let waker = ctx.clone();
                ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::ScreenshotCallback::new(move |img| {
                    if let Ok(mut s) = slot.lock() {
                        *s = Some(img);
                    }
                    waker.request_repaint();
                })));
            }
            ctx.request_repaint();
            let shot = self.shot.lock().ok().and_then(|mut s| s.take());
            if let Some(img) = shot {
                let (path, _) = self.screenshot.take().expect("set");
                if let Err(e) = bench::save_png(&path, &img) {
                    eprintln!("screenshot: {e}");
                } else {
                    eprintln!("wrote {}", path.display());
                }
                self.app.allow_close = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
    }

    fn on_exit(&mut self) {
        self.app.on_exit();
    }
}

/// A GUI-subsystem program has no console: when started from one (and its output is not already
/// redirected), print there, so `--help`, `--version` and errors are seen.
#[cfg(windows)]
fn attach_console() {
    use windows_sys::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_ERROR_HANDLE};
    // SAFETY: plain Win32 calls with constant arguments; a null handle means none was inherited.
    unsafe {
        if GetStdHandle(STD_ERROR_HANDLE).is_null() {
            AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
}

fn main() {
    splice_app::about::started();
    #[cfg(windows)]
    attach_console();
    let args = match parse() {
        Ok(a) => a,
        Err(e) => {
            say!("{e}");
            std::process::exit(2);
        }
    };
    // The log file and crash reports, before anything that could fail.
    let log_dir = splice_app::crashlog::logs_dir_for(args.config.as_deref());
    splice_app::crashlog::init(&log_dir);
    splice_app::crashlog::install_panic_hook(log_dir.clone());
    // (Without a window nobody is there to read a message box.)
    let quietly = args.crash_test || args.mcp;
    if args.mcp_window {
        let folder = args.config.unwrap_or_else(splice_app::prefs::config_dir);
        let server = splice_app::mcp::stdio::window(folder);
        splice_app::mcp::stdio::talk(&server, std::io::stdin().lock(), std::io::stdout());
        return;
    }
    // A panic that unwinds out of the editor ends it: then, on Windows (no console), a message
    // box names the crash report the hook wrote.
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(args, log_dir))).is_err() {
        if !quietly {
            splice_app::crashlog::fatal_alert();
        }
        splice_app::speech::end(101);
    }
    splice_app::speech::end(0)
}

/// `--mcp`. (Without a usable GPU all but the pictures works.)
fn alone(args: Args, log_dir: PathBuf) {
    let gpu = Gpu::with_instance(Gpu::instance(None), &GpuOptions::default(), None);
    let gpu = gpu.map(Arc::new).inspect_err(|e| say!("no usable GPU: {e}")).ok();
    splice_engine::fonts::fonts().start();
    let startup = Startup {
        project: args.project,
        config_dir: args.config,
        no_recovery: true,
        audio: None,
        log_dir: Some(log_dir),
        alone: None,
    };
    let input = std::io::BufReader::new(std::io::stdin());
    let (pictures, output) = (args.mcp_pictures, std::io::stdout());
    let done = match args.mcp_join {
        Some(want) => {
            let who = splice_app::together::tools::AsAgent::new(want, args.called);
            splice_app::mcp::alone::join(startup, gpu, pictures, who, input, output)
        }
        None => splice_app::mcp::alone::run(startup, gpu, pictures, input, output),
    };
    if let Err(e) = done {
        say!("{e}");
        splice_app::speech::end(1);
    }
    splice_app::speech::end(splice_app::app::exit_code())
}

fn run(args: Args, log_dir: PathBuf) {
    if args.crash_test {
        splice_app::crashlog::note_command("CrashTest");
        log::info!("--crash-test: panicking now");
        panic!("crash test (--crash-test)");
    }
    splice_media::init();
    if args.mcp {
        return alone(args, log_dir);
    }
    let instance = Gpu::instance(None);
    let gpu = match Gpu::with_instance(instance, &GpuOptions::default(), None) {
        Ok(g) => Arc::new(g),
        Err(e) => {
            say!("no usable GPU: {e}");
            std::process::exit(1);
        }
    };
    let gpu_line = format!("{} ({}, {})", gpu.summary.name, gpu.summary.backend, gpu.summary.device_type);
    say!("gpu: {gpu_line}");
    let mut options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Splice")
            .with_app_id(splice_app::about::APP_ID)
            .with_icon(Arc::new(splice_app::about::window_icon()))
            .with_inner_size([args.size.0, args.size.1]),
        // Splice reads the system clipboard itself (src/system_clipboard.rs).
        clipboard_shortcuts: false,
        ..Default::default()
    };
    options.wgpu_options.wgpu_setup = GpuContext::wgpu_setup(&gpu);
    if args.bench_clips.is_some() {
        options.wgpu_options.surface.present_mode = egui_wgpu::wgpu::PresentMode::AutoNoVsync;
    }
    // Every background GPU submission waits while the window's surface may be reconfigured
    // (src/surface_guard.rs): eframe runs on this event loop inside `Guarded`.
    let gate = Arc::new(splice_render::SubmitGate::new());
    gpu.set_submit_gate(gate.clone());
    let guard = surface_guard::SurfaceGuard::new(gate);
    let event_loop = match winit::event_loop::EventLoop::<eframe::UserEvent>::with_user_event().build() {
        Ok(l) => l,
        Err(e) => {
            say!("no event loop: {e}");
            std::process::exit(1);
        }
    };
    let frame_guard = guard.clone();
    let screens = Arc::new(splice_app::full_screen::Screens::default());
    let app_screens = screens.clone();
    let inner = eframe::create_native(
        "Splice",
        options,
        Box::new(move |cc| {
            splice_app::theme::apply(&cc.egui_ctx);
            use raw_window_handle::HasWindowHandle as _;
            let pointer = cc.window_handle().ok().and_then(|h| splice_app::drops::pointer(h.as_raw()));
            // The session ending, or an installer closing the editor, quits as the editor does.
            #[cfg(windows)]
            {
                if let Ok(h) = cc.window_handle()
                    && let raw_window_handle::RawWindowHandle::Win32(w) = h.as_raw()
                {
                    splice_app::session_end::install(w.hwnd.get());
                }
            }
            let rs = cc.wgpu_render_state.clone().ok_or("eframe made no wgpu render state")?;
            let ctx = GpuContext::new(gpu, rs);
            let startup = Startup {
                project: args.project.clone(),
                config_dir: args.config.clone(),
                no_recovery: args.no_recovery || args.bench_clips.is_some(),
                audio: None,
                log_dir: Some(log_dir.clone()),
                alone: None,
            };
            let mut app = SpliceApp::new(startup, Some(ctx));
            app.full_screen.screens = app_screens;
            app.drops.blind = pointer.is_none();
            let surfaces = frame_guard.clone();
            app.full_screen.surface_changes = Some(Arc::new(move || surfaces.changed()));
            splice_engine::fonts::fonts().start();
            use raw_window_handle::HasDisplayHandle as _;
            let wayland = match cc.display_handle().map(|h| h.as_raw()) {
                Ok(raw_window_handle::RawDisplayHandle::Wayland(w)) => Some(w.display),
                _ => None,
            };
            // SAFETY: the display is the event loop's, which `run` keeps open.
            let threads = unsafe { splice_app::system_clipboard::Threads::start(wayland) };
            app.system = Some(splice_app::system_clipboard::SystemClipboard::install(&cc.egui_ctx, threads));
            let sound = format!(
                "{} (output: {}; opened on first play)",
                if app.prefs.audio { "on" } else { "off" },
                app.prefs.audio_device.as_deref().unwrap_or("the system default")
            );
            splice_app::crashlog::log_session(&gpu_line, &sound);
            if let Some(name) = &args.open_source {
                let id = app.doc.project().media.iter().find(|m| &m.name == name).map(|m| m.id.clone());
                match id {
                    Some(id) => {
                        let _ = app.run(splice_app::Command::OpenSource(id));
                    }
                    None => say!("no media named {name:?}"),
                }
            }
            let bench = args.bench_clips.map(|n| bench::Driver::new(&mut app, n, args.bench_out.clone()));
            let screenshot = args.screenshot.clone().map(|p| (p, args.screenshot_after));
            let stress = args.resize_stress.map(|n| Stress::new(n, args.size));
            Ok(Box::new(App {
                app,
                guard: frame_guard,
                stress,
                bench,
                pointer,
                frames: 0,
                screenshot,
                shot: Default::default(),
            }))
        }),
        &event_loop,
    );
    // The Wayland display stays open to the end of the process for the clipboard's threads, one of
    // which may still be waiting for a program that hangs.
    #[cfg(target_os = "linux")]
    std::mem::forget(event_loop.owned_display_handle());
    let result = event_loop.run_app(&mut surface_guard::Guarded { inner, guard, screens });
    if let Err(e) = result {
        say!("{e}");
        splice_app::speech::end(1);
    }
    // A save on the way out failed: say so in the exit status (the recovery file is kept).
    let code = splice_app::app::exit_code();
    if code != 0 {
        say!("the project could not be saved before quitting; its recovery file was kept");
        splice_app::speech::end(code);
    }
}
