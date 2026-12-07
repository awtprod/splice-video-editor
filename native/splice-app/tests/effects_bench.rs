//! Program monitor frame times while a mask corner is dragged on the monitor over a UHD layer
//! with a feathered polygon mask and a chroma key (the model has no bezier masks or blur): each
//! interface frame moves the pointer, the drag's new mask is drawn live (not an edit until it
//! is let go). Not run by default:
//!
//! ```sh
//! SPLICE_GPU=software cargo test -p splice-app --release --test effects_bench -- --ignored --nocapture
//! SPLICE_GPU_ADAPTER=Intel cargo test -p splice-app --release --test effects_bench -- --ignored --nocapture
//! ```
//!
//! `SPLICE_BENCH_OUT` names a JSON file for the numbers.

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use egui::{Event, Modifiers, PointerButton};
use egui_kittest::Harness;
use splice_app::app::{SpliceApp, Tab};
use splice_app::commands::{Command, SelectMode};
use splice_app::effects::Handle;
use splice_app::monitor::GpuContext;
use splice_app::program::Drawn;
use splice_render::{Gpu, GpuOptions};

fn percentile(v: &mut [f64], p: f64) -> f64 {
    v.sort_by(f64::total_cmp);
    v.get(((v.len() as f64 - 1.0) * p).round() as usize).copied().unwrap_or(0.0)
}

#[test]
#[ignore = "a measurement: run with --ignored"]
fn dragging_a_mask_corner_over_a_uhd_layer_with_a_feathered_mask_and_a_key() {
    let software = std::env::var("SPLICE_GPU").is_ok_and(|v| v == "software");
    let gpu = Arc::new(Gpu::new(&GpuOptions { software, ..Default::default() }).expect("a GPU"));
    let adapter = gpu.summary.name.clone();
    let dir = common::scratch("bench-fx-uhd");
    let f = dir.join("uhd.mov");
    if !f.exists() {
        splice_testmedia::ffmpeg(&[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=s=3840x2160:r=24000/1001:d=3",
            "-c:v",
            "prores_ks",
            "-profile:v",
            "1",
            f.to_str().unwrap(),
        ]);
    }
    let p = f.to_string_lossy();
    let value = serde_json::json!({"name": "UHD effects", "width": 3840, "height": 2160, "fps": 23.976,
    "media": [{"id": "m0", "name": "uhd", "type": "video", "src": p, "path": p, "duration": 3, "fps": 23.976,
               "width": 3840, "height": 2160}],
    "clips": [{"id": "v0", "mediaId": "m0", "type": "video", "track": 1, "start": 0, "duration": 2.5, "in": 0,
        "effects": {
            "masks": [{"shape": "polygon", "x": 50, "y": 50, "width": 100, "height": 100, "feather": 12,
                       "points": [[-30, -30], [0, -40], [30, -30], [35, 20], [0, 35], [-30, 25]]}],
            "key": {"color": "#00ff00", "similarity": 25, "smoothness": 12, "spill": 50, "feather": 20}
        }}]});
    let project = splice_model::migrate::import_reference(&value, Default::default()).unwrap().valid().unwrap();
    let rs =
        egui_kittest::wgpu::create_render_state(GpuContext::wgpu_setup(&gpu), egui_wgpu::RendererOptions::PREDICTABLE);
    let ctx = GpuContext::new(gpu.clone(), rs.clone());
    let mut app = common::app_with(&dir, Some(ctx));
    app.replace_document(splice_app::document::Document::from_valid(project));
    app.run(Command::Select(vec!["v0".into()], SelectMode::Replace)).unwrap();
    app.show_tab(Tab::Effects);
    app.effects.mask = Some(0);
    let mut h = Harness::builder()
        .with_size([1600.0, 1000.0])
        .with_accessibility_check(false)
        .renderer(egui_kittest::wgpu::WgpuTestRenderer::from_render_state(rs))
        .build_ui_state(|ui, app: &mut SpliceApp| app.frame(ui), app);
    splice_app::theme::apply(&h.ctx);
    let deadline = Instant::now() + Duration::from_secs(60);
    while h.state().program.last != Drawn::Picture {
        assert!(Instant::now() < deadline, "no first picture");
        h.step();
    }
    for _ in 0..20 {
        h.step();
        std::thread::sleep(Duration::from_millis(20));
    }
    let wait = |gpu: &Gpu| {
        let _ = gpu.device.poll(splice_render::wgpu::PollType::Wait { submission_index: None, timeout: None });
    };
    let corner = h
        .state_mut()
        .mask_handles()
        .expect("the mask's handles")
        .into_iter()
        .find(|(k, _)| *k == Handle::Point(2))
        .expect("a corner")
        .1;
    let m = Modifiers::NONE;
    h.event(Event::PointerMoved(corner));
    h.step();
    h.event(Event::PointerButton { pos: corner, button: PointerButton::Primary, pressed: true, modifiers: m });
    h.step();
    let (mut frame_ms, mut render_ms) = (Vec::new(), Vec::new());
    let started = Instant::now();
    let steps = 120;
    let presented0 = h.state().program.view.presented;
    let mut presented = presented0;
    let mut p = corner;
    for i in 0..steps {
        // Three quarters of a loop: the corner ends away from where it started.
        let a = (i + 1) as f32 / steps as f32 * std::f32::consts::TAU * 0.75;
        p = corner + egui::vec2(60.0 * a.sin(), 40.0 * (1.0 - a.cos()));
        let t = Instant::now();
        h.event(Event::PointerMoved(p));
        h.step();
        wait(&gpu);
        frame_ms.push(t.elapsed().as_secs_f64() * 1e3);
        // Only pictures drawn for the drag count (the monitor shows the newest one finished).
        let now = h.state().program.view.presented;
        if now != presented {
            presented = now;
            render_ms.push(h.state().program.view.last_ms);
        }
    }
    let elapsed = started.elapsed().as_secs_f64();
    h.event(Event::PointerButton { pos: p, button: PointerButton::Primary, pressed: false, modifiers: m });
    h.step();
    let report = serde_json::json!({
        "adapter": adapter,
        "scene": "UHD (3840x2160) ProRes LT layer in a UHD sequence, polygon mask (6 corners, feather 12 %), chroma key (smoothness 12, matte feather 20); a corner dragged on the program monitor",
        "monitor_size": h.state().program.view.size(),
        "interface_frames": frame_ms.len(),
        "monitor_pictures_during_drag": presented - presented0,
        "seconds": elapsed,
        "interface_frame_ms": {"p50": percentile(&mut frame_ms.clone(), 0.5), "p95": percentile(&mut frame_ms.clone(), 0.95),
                               "max": percentile(&mut frame_ms, 1.0)},
        "program_render_ms": {"p50": percentile(&mut render_ms.clone(), 0.5), "p95": percentile(&mut render_ms.clone(), 0.95),
                              "max": percentile(&mut render_ms, 1.0)},
        "host_load": std::fs::read_to_string("/proc/loadavg").ok(),
    });
    println!("{}", serde_json::to_string_pretty(&report).unwrap());
    if let Some(out) = std::env::var_os("SPLICE_BENCH_OUT") {
        std::fs::write(out, serde_json::to_vec_pretty(&report).unwrap()).unwrap();
    }
    let k = h.state().doc.project().clip("v0").and_then(|c| c.effects.clone()).and_then(|e| e.masks).unwrap();
    assert_ne!(k[0].points.as_ref().unwrap()[2], [30.0, -30.0], "the drag moved the corner");
}
