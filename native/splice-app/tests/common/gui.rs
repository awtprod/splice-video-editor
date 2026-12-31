//! Off-screen interface helpers: the software GPU, a harness running the whole application, and
//! screenshots (to `SPLICE_SCREENS` when it is set, else under the target folder).

#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use egui::accesskit::Role;
use egui::{Event, Key, Modifiers};
use egui_kittest::kittest::Queryable as _;
use egui_kittest::{Harness, Node};
use splice_app::app::SpliceApp;
use splice_app::monitor::GpuContext;
use splice_render::{Gpu, GpuOptions};

pub fn screens() -> PathBuf {
    let d = std::env::var_os("SPLICE_SCREENS")
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_TARGET_TMPDIR")).join("screens"));
    std::fs::create_dir_all(&d).expect("screens folder");
    d
}

/// The process's one GPU (instance, adapter and device), made by the first test that asks: as
/// the application makes one at start and shares it (monitors, export). Tests run in parallel on
/// it, each with its own interface renderer. A GPU per test is not only wasteful: the system
/// Vulkan loader crashes when one thread creates an instance (its `vkEnumeratePhysicalDevices`
/// unloads driver libraries) while another creates a device on its own instance (seen as a
/// SIGSEGV in `libvulkan.so.1` under `vkSetDebugUtilsObjectNameEXT`).
fn shared_gpu() -> Result<Arc<Gpu>, String> {
    static GPU: std::sync::OnceLock<Result<Arc<Gpu>, String>> = std::sync::OnceLock::new();
    GPU.get_or_init(|| {
        Gpu::new(&GpuOptions { software: true, ..Default::default() }).map(Arc::new).map_err(|e| e.to_string())
    })
    .clone()
}

/// The software GPU and an application using it, or `None` (with a note) when there is none.
pub fn gpu_app(dir: &Path) -> Option<(SpliceApp, egui_wgpu::RenderState)> {
    gpu_app_started(dir, true)
}

/// [`gpu_app`], which looks for what earlier runs left behind unless `no_recovery`.
pub fn gpu_app_started(dir: &Path, no_recovery: bool) -> Option<(SpliceApp, egui_wgpu::RenderState)> {
    let gpu = match shared_gpu() {
        Ok(g) => g,
        Err(e) => {
            // CI sets SPLICE_TEST_REQUIRE_GPU: there the software adapter must be present and a
            // test that cannot render fails instead of passing silently.
            if std::env::var_os("SPLICE_TEST_REQUIRE_GPU").is_some_and(|v| v == "1") {
                panic!("no software GPU, and SPLICE_TEST_REQUIRE_GPU=1: {e}");
            }
            eprintln!("no software GPU, skipped: {e}");
            return None;
        }
    };
    let rs =
        egui_kittest::wgpu::create_render_state(GpuContext::wgpu_setup(&gpu), egui_wgpu::RendererOptions::PREDICTABLE);
    let ctx = GpuContext::new(gpu, rs.clone());
    let mut app = super::app_started(dir, Some(ctx), no_recovery);
    // (A row is drawn with what it looks up, however busy the machine is.)
    app.maps.patience = std::time::Duration::from_secs(20);
    Some((app, rs))
}

/// A harness running `app`. Screenshots render on `rs`, or else on the process's one GPU (never
/// on one of the harness's own: kittest's default renderer makes a Vulkan instance per harness,
/// which crashes the system loader when tests run in parallel; see [`shared_gpu`]).
pub fn harness(app: SpliceApp, rs: Option<egui_wgpu::RenderState>, size: [f32; 2]) -> Harness<'static, SpliceApp> {
    let mut b = Harness::builder().with_size(size).with_accessibility_check(false).with_max_steps(400);
    let rs = rs.or_else(|| {
        shared_gpu().ok().map(|gpu| {
            egui_kittest::wgpu::create_render_state(
                GpuContext::wgpu_setup(&gpu),
                egui_wgpu::RendererOptions::PREDICTABLE,
            )
        })
    });
    if let Some(rs) = rs {
        b = b.renderer(egui_kittest::wgpu::WgpuTestRenderer::from_render_state(rs));
    }
    // (As the program does each frame.)
    let frame = |ui: &mut egui::Ui, app: &mut SpliceApp| {
        app.logic(&ui.ctx().clone());
        app.frame(ui);
    };
    let mut h = b.build_ui_state(frame, app);
    splice_app::theme::apply(&h.ctx);
    h.step();
    h
}

/// Steps frames until `done` holds (the application works in the background between frames): for a
/// minute, or while an export goes on (Windows' software GPU renders two or three frames a second,
/// fewer beside other tests) for a minute without a new frame.
pub fn step_until(h: &mut Harness<'_, SpliceApp>, what: &str, mut done: impl FnMut(&SpliceApp) -> bool) {
    let export = |a: &SpliceApp| a.export.as_ref().map(|j| (j.progress(), j.stage()));
    let (mut at, mut moved) = (export(h.state()), Instant::now());
    while !done(h.state()) {
        let now = export(h.state());
        if now != at {
            (at, moved) = (now, Instant::now());
        }
        assert!(moved.elapsed() < Duration::from_secs(60), "timed out waiting for {what} (export: {at:?})");
        h.step();
        std::thread::sleep(Duration::from_millis(5));
    }
}

pub fn shoot(h: &mut Harness<'_, SpliceApp>, name: &str) {
    match h.render() {
        Ok(img) => {
            let out = screens().join(format!("{name}.png"));
            img.save(&out).expect("write screenshot");
            for (tab, r) in h.state().panel_rects.clone() {
                let ppp = h.ctx.pixels_per_point();
                let (x, y) = ((r.min.x * ppp) as u32, (r.min.y * ppp) as u32);
                let (w, hh) = ((r.width() * ppp) as u32, (r.height() * ppp) as u32);
                if w > 4 && hh > 4 && x + w <= img.width() && y + hh <= img.height() {
                    let crop = image::imageops::crop_imm(&img, x, y, w, hh).to_image();
                    crop.save(screens().join(format!("{name}-{}.png", tab.title().to_lowercase())))
                        .expect("write crop");
                }
            }
            eprintln!("wrote {}", out.display());
        }
        Err(e) => {
            assert!(
                !std::env::var_os("SPLICE_TEST_REQUIRE_GPU").is_some_and(|v| v == "1"),
                "render failed with SPLICE_TEST_REQUIRE_GPU=1: {e}"
            );
            eprintln!("render failed ({e}); no screenshot");
        }
    }
}

/// The field for several lines labelled `label`. (The title's "Text" shares its name with a panel.)
pub fn field<'h>(h: &'h Harness<'_, SpliceApp>, label: &'h str) -> Option<Node<'h>> {
    h.query_by_role_and_label(Role::MultilineTextInput, label)
}

/// The control labelled `label`: a [`field`], or else the only one of that name.
#[track_caller]
pub fn control<'h>(h: &'h Harness<'_, SpliceApp>, label: &'h str) -> Node<'h> {
    field(h, label).unwrap_or_else(|| h.get_by_label(label))
}

pub fn press(h: &mut Harness<'_, SpliceApp>, mods: Modifiers, key: Key) {
    h.key_press_modifiers(mods, key);
    h.step();
    h.step();
}

pub fn type_text(h: &mut Harness<'_, SpliceApp>, text: &str) {
    h.event(Event::Text(text.into()));
    h.step();
}

/// Types a path into the file browser's Folder field and presses Enter.
pub fn browse_to(h: &mut Harness<'_, SpliceApp>, path: &Path) {
    // A new modal sizes itself invisibly on its first frame.
    h.step();
    h.step();
    h.get_by_label("Folder").click();
    h.step();
    press(h, Modifiers::COMMAND, Key::A);
    type_text(h, &path.to_string_lossy());
    press(h, Modifiers::NONE, Key::Enter);
    browser_listed(h);
}

/// Steps until the open file browser has read its folder and places (read in the background).
pub fn browser_listed(h: &mut Harness<'_, SpliceApp>) {
    step_until(h, "the file browser's listing", |a| match &a.dialog {
        Some(splice_app::dialogs::Dialog::File(b)) => b.loading().is_none() && b.places_loading().is_none(),
        _ => true,
    });
    h.step();
    h.step();
}
