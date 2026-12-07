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
//! ```
//! `SPLICE_GPU=software` picks the software adapter (lavapipe, WARP); `SPLICE_GPU_ADAPTER=Intel`
//! picks one by name.

// No console window behind the editor on Windows (release builds; debug builds keep it).
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use std::path::PathBuf;
use std::sync::Arc;

use splice_app::app::{SpliceApp, Startup};
use splice_app::monitor::GpuContext;
use splice_render::{Gpu, GpuOptions};

mod bench;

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
    };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        let mut value = |name: &str| it.next().ok_or_else(|| format!("{name} needs a value"));
        match arg.as_str() {
            "--size" => {
                let v = value("--size")?;
                let (w, h) = v.split_once('x').ok_or("--size is WxH")?;
                a.size = (w.parse().map_err(|_| "bad width")?, h.parse().map_err(|_| "bad height")?);
            }
            "--config" => a.config = Some(PathBuf::from(value("--config")?)),
            "--no-recovery" => a.no_recovery = true,
            "--open-source" => a.open_source = Some(value("--open-source")?),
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
                    "splice-app [project] [--version] [--size WxH] [--config DIR] [--no-recovery] [--bench-timeline N --bench-out FILE] [--screenshot FILE [--screenshot-after N]]"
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
    /// Windows: the GPU context whose background work waits for the window (see `ui`), and the
    /// window size of the frame before.
    held: Option<(GpuContext, Option<egui::Vec2>)>,
    bench: Option<bench::Driver>,
    frames: u32,
    screenshot: Option<(PathBuf, u32)>,
    shot: Arc<std::sync::Mutex<Option<Arc<egui::ColorImage>>>>,
}

impl eframe::App for App {
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        if let Some(b) = self.bench.as_mut() {
            b.inject(&mut self.app, ctx, raw);
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        if let (Some(b), Some(cpu)) = (self.bench.as_mut(), frame.info().cpu_usage) {
            b.record_cpu(cpu as f64 * 1000.0);
        }
        // Release the program monitor's render thread once the window has been shown (eframe
        // shows it after the first frame) and its size has held for a frame: the resize that
        // showing it causes on Windows has then reconfigured the surface.
        if let Some((gpu, last)) = &mut self.held {
            let size = ui.ctx().content_rect().size();
            if self.frames >= 1 && *last == Some(size) {
                gpu.set_window_ready();
                log::info!(target: "splice_app::startup", "window ready after {} frames, {} ms", self.frames, splice_app::about::uptime_ms());
                self.held = None;
            } else {
                *last = Some(size);
                ui.ctx().request_repaint();
            }
        }
        self.app.frame(ui);
        self.frames += 1;
        let ctx = ui.ctx().clone();
        if let Some(b) = self.bench.as_mut() {
            if b.done() {
                b.finish(&self.app);
                self.bench = None;
                // A measurement's edits are not work to keep: close without asking.
                self.app.allow_close = true;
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
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn")).init();
    let args = match parse() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("splice-app: {e}");
            std::process::exit(2);
        }
    };
    splice_media::init();
    let instance = Gpu::instance(None);
    let gpu = match Gpu::with_instance(instance, &GpuOptions::default(), None) {
        Ok(g) => Arc::new(g),
        Err(e) => {
            eprintln!("splice-app: no usable GPU: {e}");
            std::process::exit(1);
        }
    };
    eprintln!("gpu: {} ({}, {})", gpu.summary.name, gpu.summary.backend, gpu.summary.device_type);
    let mut options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Splice")
            .with_app_id(splice_app::about::APP_ID)
            .with_icon(Arc::new(splice_app::about::window_icon()))
            .with_inner_size([args.size.0, args.size.1]),
        ..Default::default()
    };
    options.wgpu_options.wgpu_setup = GpuContext::wgpu_setup(&gpu);
    if args.bench_clips.is_some() {
        options.wgpu_options.surface.present_mode = egui_wgpu::wgpu::PresentMode::AutoNoVsync;
    }
    let result = eframe::run_native(
        "Splice",
        options,
        Box::new(move |cc| {
            splice_app::theme::apply(&cc.egui_ctx);
            let rs = cc.wgpu_render_state.clone().ok_or("eframe made no wgpu render state")?;
            let ctx = GpuContext::new(gpu, rs);
            let held = cfg!(windows).then(|| {
                ctx.hold_until_window_ready();
                (ctx.clone(), None)
            });
            let startup = Startup {
                project: args.project.clone(),
                config_dir: args.config.clone(),
                no_recovery: args.no_recovery || args.bench_clips.is_some(),
                audio: None,
            };
            let mut app = SpliceApp::new(startup, Some(ctx));
            if let Some(name) = &args.open_source {
                let id = app.doc.project().media.iter().find(|m| &m.name == name).map(|m| m.id.clone());
                match id {
                    Some(id) => {
                        let _ = app.run(splice_app::Command::OpenSource(id));
                    }
                    None => eprintln!("splice-app: no media named {name:?}"),
                }
            }
            let bench = args.bench_clips.map(|n| bench::Driver::new(&mut app, n, args.bench_out.clone()));
            let screenshot = args.screenshot.clone().map(|p| (p, args.screenshot_after));
            Ok(Box::new(App { app, held, bench, frames: 0, screenshot, shot: Default::default() }))
        }),
    );
    if let Err(e) = result {
        eprintln!("splice-app: {e}");
        std::process::exit(1);
    }
    // A save on the way out failed: say so in the exit status (the recovery file is kept).
    let code = splice_app::app::exit_code();
    if code != 0 {
        eprintln!("splice-app: the project could not be saved before quitting; its recovery file was kept");
        std::process::exit(code);
    }
}
