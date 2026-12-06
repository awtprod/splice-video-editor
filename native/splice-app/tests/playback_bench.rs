//! Frame times of a 3-layer 1080p sequence playing through the render engine in the application
//! (its whole frame: transport, sound clock, program render through `splice-engine`, the
//! interface), the GPU waited for at the end of each frame. Not run by default:
//!
//! ```sh
//! SPLICE_GPU=software cargo test -p splice-app --release --test playback_bench -- --ignored --nocapture
//! SPLICE_GPU_ADAPTER=Intel cargo test -p splice-app --release --test playback_bench -- --ignored --nocapture
//! ```
//!
//! `SPLICE_BENCH_OUT` names a JSON file for the numbers.

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use egui_kittest::Harness;
use splice_app::app::SpliceApp;
use splice_app::monitor::GpuContext;
use splice_app::program::Drawn;
use splice_render::{Gpu, GpuOptions};

fn percentile(v: &mut [f64], p: f64) -> f64 {
    v.sort_by(f64::total_cmp);
    v.get(((v.len() as f64 - 1.0) * p).round() as usize).copied().unwrap_or(0.0)
}

#[test]
#[ignore = "a measurement: run with --ignored"]
fn three_layer_1080p_sequence_playing_in_the_application() {
    let software = std::env::var("SPLICE_GPU").is_ok_and(|v| v == "software");
    let gpu = Arc::new(Gpu::new(&GpuOptions { software, ..Default::default() }).expect("a GPU"));
    let adapter = gpu.summary.name.clone();
    let dir = common::scratch("bench-3layer");
    // Three different 10 s 1080p ProRes LT sources with sound on the first.
    let mut files = Vec::new();
    for (i, pattern) in ["testsrc2", "smptehdbars", "rgbtestsrc"].iter().enumerate() {
        let f = dir.join(format!("layer-{i}.mov"));
        if !f.exists() {
            let src = format!("{pattern}=s=1920x1080:r=24000/1001:d=10");
            splice_testmedia::ffmpeg(&[
                "-f",
                "lavfi",
                "-i",
                &src,
                "-f",
                "lavfi",
                "-i",
                "sine=r=48000:f=330:d=10",
                "-c:v",
                "prores_ks",
                "-profile:v",
                "1",
                "-c:a",
                "pcm_s16le",
                "-shortest",
                f.to_str().unwrap(),
            ]);
        }
        files.push(f);
    }
    let media: Vec<serde_json::Value> = files
        .iter()
        .enumerate()
        .map(|(i, f)| {
            let p = f.to_string_lossy();
            serde_json::json!({"id": format!("m{i}"), "name": format!("layer {i}"), "type": "video", "src": p, "path": p,
                "duration": 10, "fps": 23.976, "width": 1920, "height": 1080, "audioChannels": 1})
        })
        .collect();
    let clips: Vec<serde_json::Value> = (0..3)
        .map(|i| {
            serde_json::json!({"id": format!("v{i}"), "mediaId": format!("m{i}"), "type": "video", "track": i + 1,
                "start": 0, "duration": 9.5, "in": 0,
                "opacity": if i == 0 { 100 } else { 60 },
                "transform": {"scale": 100 - 25 * i, "x": 10 * i, "y": -5 * i}})
        })
        .chain(std::iter::once(serde_json::json!({"id": "a0", "mediaId": "m0", "type": "audio", "track": -1,
            "start": 0, "duration": 9.5, "in": 0})))
        .collect();
    let value = serde_json::json!({"name": "Three layers", "width": 1920, "height": 1080, "fps": 23.976,
        "media": media, "clips": clips});
    let project = splice_model::migrate::import_reference(&value, Default::default()).unwrap().valid().unwrap();
    let rs =
        egui_kittest::wgpu::create_render_state(GpuContext::wgpu_setup(&gpu), egui_wgpu::RendererOptions::PREDICTABLE);
    let ctx = GpuContext::new(gpu.clone(), rs.clone());
    let mut app = common::app_with(&dir, Some(ctx));
    app.replace_document(splice_app::document::Document::from_valid(project));
    let mut h = Harness::builder()
        .with_size([1600.0, 960.0])
        .with_accessibility_check(false)
        .renderer(egui_kittest::wgpu::WgpuTestRenderer::from_render_state(rs))
        .build_ui_state(|ui, app: &mut SpliceApp| app.frame(ui), app);
    splice_app::theme::apply(&h.ctx);
    let deadline = Instant::now() + Duration::from_secs(60);
    while h.state().program.last != Drawn::Picture {
        assert!(Instant::now() < deadline, "no first picture");
        h.step();
    }
    let wait = |gpu: &Gpu| {
        let _ = gpu.device.poll(splice_render::wgpu::PollType::Wait { submission_index: None, timeout: None });
    };
    // Thumbnails and waveforms are made first, as when a project has been open a moment.
    while h.state().strips.pending() > 0 && Instant::now() < deadline {
        h.step();
        std::thread::sleep(Duration::from_millis(20));
    }
    h.state_mut().play_program(1.0);
    let started = Instant::now();
    let (mut frame_ms, mut render_ms) = (Vec::new(), Vec::new());
    while started.elapsed() < Duration::from_secs(8) {
        let t = Instant::now();
        h.step();
        wait(&gpu);
        frame_ms.push(t.elapsed().as_secs_f64() * 1e3);
        render_ms.push(h.state().program.view.last_ms);
    }
    let played = h.state().doc.editor.time.as_secs_f64();
    let (shown, dropped) = (h.state().transport.shown, h.state().transport.dropped);
    let sound = h.state().program.audio.status();
    let decode = h.state().program.renderer.playback_stats();
    h.state_mut().stop_program();
    // Idle: no frames are asked for once nothing moves.
    let mut idle_ms = Vec::new();
    for _ in 0..30 {
        let t = Instant::now();
        h.step();
        wait(&gpu);
        idle_ms.push(t.elapsed().as_secs_f64() * 1e3);
    }
    let frames = frame_ms.len();
    let report = serde_json::json!({
        "adapter": adapter,
        "sequence": "3 layers of 1080p ProRes LT (opacity 100/60/60, scaled), 23.976 fps, sound on A1",
        "seconds_played": played,
        "interface_frames": frames,
        "timeline_frames_shown": shown,
        "timeline_frames_dropped": dropped,
        "frame_ms": {"p50": percentile(&mut frame_ms.clone(), 0.5), "p95": percentile(&mut frame_ms.clone(), 0.95),
                     "max": percentile(&mut frame_ms, 1.0)},
        "program_render_ms": {"p50": percentile(&mut render_ms.clone(), 0.5), "p95": percentile(&mut render_ms, 0.95)},
        "idle_frame_ms_p50": percentile(&mut idle_ms, 0.5),
        "sound": sound,
        "decode_ahead": decode,
        "host_load": std::fs::read_to_string("/proc/loadavg").ok(),
    });
    println!("{}", serde_json::to_string_pretty(&report).unwrap());
    if let Some(out) = std::env::var_os("SPLICE_BENCH_OUT") {
        std::fs::write(out, serde_json::to_vec_pretty(&report).unwrap()).unwrap();
    }
    assert!(played > 2.0, "playback advanced: {played}");
}
