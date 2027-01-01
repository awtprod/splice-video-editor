//! Splice without a window, for another program to work with (`splice-app --mcp [project]`): the
//! same application, its frames run and not drawn, with the protocol on standard input and
//! output. It leaves the user's settings as they are; only a look that is saved joins them.

use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;
use splice_render::Gpu;

use super::stdio;
use crate::agent::schema::object;
use crate::agent::tools::{Did, Kind, Tool};
use crate::app::{SpliceApp, Startup};
use crate::commands::Command;
use crate::interchange::OpenAs;
use crate::monitor::GpuContext;
use crate::together::tools::AsAgent;

/// The fewest milliseconds from one frame to the next.
const FRAME: Duration = Duration::from_millis(8);
/// A frame comes this often even when nothing asks for one so soon.
const IDLE: Duration = Duration::from_secs(5);
/// How often it is looked how far what a call waits for is (what measures says nothing when it is done).
const LOOK: Duration = Duration::from_millis(50);

/// The longest one call waits for the exports: a client may give up a call it hears nothing of.
const AT_MOST: Duration = Duration::from_secs(45);

/// The tools only a Splice without a window has.
pub fn tools() -> [Tool; 2] {
    let wait = Tool {
        name: "wait_for_exports",
        kind: Kind::Look,
        about: "Waits until every export is done, 45 seconds at most, and says how far each is. After export_video, call it until none is waiting or running: they stop when you leave.",
        schema: object(&[], &[]),
        run: |_, _| Ok(Did::Exporting(Instant::now() + AT_MOST)),
        says: |_, _| "Wait for the exports".into(),
    };
    // (In place of the window's tool of that name.)
    [crate::agent::projects::open_project(true), wait]
}

fn open(app: &mut SpliceApp, path: &Path) -> Result<(), String> {
    if !path.is_absolute() {
        return Err(format!("\"{}\" is not a whole path.", path.display()));
    }
    if OpenAs::for_path(path) != OpenAs::Splice {
        return Err(
            "Only Splice projects open without a window: open this one in the editor and save it as one.".into()
        );
    }
    app.run(Command::Open(path.to_path_buf()))
}

/// When the next frame is wanted.
#[derive(Default)]
struct Next {
    at: Mutex<Option<Instant>>,
    sooner: Condvar,
}

impl Next {
    fn by(&self, when: Instant) {
        let mut at = self.at.lock().unwrap_or_else(|e| e.into_inner());
        if at.is_none_or(|a| when < a) {
            *at = Some(when);
            self.sooner.notify_all();
        }
    }

    /// Waits for it.
    fn come(&self) {
        let mut at = self.at.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            let now = Instant::now();
            let until = at.unwrap_or(now + IDLE).min(now + IDLE);
            if until <= now {
                break;
            }
            let (next, waited) = self.sooner.wait_timeout(at, until - now).unwrap_or_else(|e| e.into_inner());
            at = next;
            if waited.timed_out() {
                break;
            }
        }
        *at = None;
    }
}

/// egui's setup on `gpu`, without a window.
fn setup(gpu: Arc<Gpu>) -> Result<GpuContext, String> {
    let config = egui_wgpu::WgpuConfiguration { wgpu_setup: GpuContext::wgpu_setup(&gpu), ..Default::default() };
    let state = egui_wgpu::RenderState::create(&config, &gpu.instance, None, egui_wgpu::RendererOptions::default());
    let state = pollster::block_on(state).map_err(|e| e.to_string())?;
    Ok(GpuContext::new(gpu, state))
}

/// Works until the client is done. Fails when `project` cannot be opened.
pub fn run(
    startup: Startup,
    gpu: Option<Arc<Gpu>>,
    pictures: bool,
    input: impl BufRead + Send + 'static,
    output: impl Write + Send + 'static,
) -> Result<(), String> {
    work(startup, gpu, pictures, None, input, output)
}

/// The same in a project that somebody shares, instead of one of its own.
pub fn join(
    startup: Startup,
    gpu: Option<Arc<Gpu>>,
    pictures: bool,
    who: AsAgent,
    input: impl BufRead + Send + 'static,
    output: impl Write + Send + 'static,
) -> Result<(), String> {
    work(startup, gpu, pictures, Some(who), input, output)
}

fn work(
    startup: Startup,
    gpu: Option<Arc<Gpu>>,
    pictures: bool,
    joins: Option<AsAgent>,
    input: impl BufRead + Send + 'static,
    output: impl Write + Send + 'static,
) -> Result<(), String> {
    let gpu = gpu.map(setup).transpose()?;
    let project = startup.project.clone();
    let quiet = Some(crate::sound::null_opener(48_000, 2));
    let mut app = SpliceApp::new(
        Startup { project: None, no_recovery: true, audio: quiet, alone: Some(pictures), ..startup },
        gpu,
    );
    if let Some(p) = project {
        open(&mut app, &std::path::absolute(&p).unwrap_or(p.clone())).map_err(|e| format!("{}: {e}", p.display()))?;
    }

    let ctx = egui::Context::default();
    crate::theme::apply(&ctx);
    let next = Arc::new(Next::default());
    let asked = next.clone();
    ctx.set_request_repaint_callback(move |info| asked.by(Instant::now() + info.delay));

    let mut server = app.agent.outside.server(app.agent.wake());
    if let Some(who) = joins {
        let (client, wake) = (who.client.clone(), app.agent.wake());
        server.joined = Some(Box::new(move |name| {
            *client.lock().unwrap_or_else(|e| e.into_inner()) = Some(name.to_string());
            wake();
        }));
        app.work_as_agent(who);
    }
    let (over, wake) = (Arc::new(std::sync::atomic::AtomicBool::new(false)), next.clone());
    let ended = over.clone();
    std::thread::Builder::new()
        .name("splice-mcp-input".into())
        .spawn(move || {
            stdio::talk(&server, input, output);
            ended.store(true, std::sync::atomic::Ordering::Release);
            wake.by(Instant::now());
        })
        .map_err(|e| e.to_string())?;

    let began = Instant::now();
    let turn = |app: &mut SpliceApp| {
        frame(app, &ctx, began, &next);
        std::thread::sleep(FRAME);
        next.come();
    };
    while !over.load(std::sync::atomic::Ordering::Acquire) {
        turn(&mut app);
    }
    if app.doc.dirty() {
        // (The editor offers it the next time it starts. The client may have closed standard error
        // with the rest.)
        app.start_autosave();
        crate::crashlog::tell("the project was not saved; its changes are kept for recovery");
    }
    // What it was to export is still made, unless the client also ends this program.
    while app.queue.unfinished() > 0 {
        turn(&mut app);
    }
    app.on_exit();
    Ok(())
}

fn frame(app: &mut SpliceApp, ctx: &egui::Context, began: Instant, next: &Next) {
    let size = egui::vec2(1280.0, 800.0);
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
        time: Some(began.elapsed().as_secs_f64()),
        ..Default::default()
    };
    let mut out = ctx.run_ui(input, |ui| app.frame(ui));
    out.textures_delta.clear();
    if let Some(v) = out.viewport_output.get(&egui::ViewportId::ROOT)
        && let Some(when) = Instant::now().checked_add(v.repaint_delay)
    {
        next.by(when);
    }
    if app.agent.outside.busy() {
        next.by(Instant::now() + LOOK);
    }
    // (Nobody is there to close one, and what it says is in the log and in the tool's answer.)
    if !matches!(app.dialog, None | Some(crate::dialogs::Dialog::Saving(_))) {
        app.dialog = None;
        app.errors.clear();
        app.changed_file = None;
    }
}

/// How another program starts Splice with `mode` (`--mcp-window`: to reach the open window).
pub fn command(mode: &str, config: Option<&Path>) -> (PathBuf, Vec<String>) {
    // (Inside an AppImage the program itself is at a place that is gone when it closes.)
    let image = std::env::var_os("APPIMAGE").map(PathBuf::from).filter(|p| p.is_file());
    let exe = image.or_else(|| std::env::current_exe().ok()).unwrap_or_else(|| "splice-app".into());
    let mut args = vec![mode.to_string()];
    if let Some(c) = config {
        args.extend(["--config".into(), c.display().to_string()]);
    }
    (exe, args)
}

/// The same as the settings most programs keep their servers in.
pub fn as_settings(exe: &Path, args: &[String]) -> Value {
    serde_json::json!({ "mcpServers": { "splice": { "command": exe.display().to_string(), "args": args } } })
}
