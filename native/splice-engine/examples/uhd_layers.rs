//! Times a UHD sequence of three UHD layers with transforms (scaled, moved, turned):
//!
//!     cargo run --release -p splice-engine --example uhd_layers -- a.mov b.mov c.mov \
//!         [--frames 60] [--input-color sony-slog3-sgamut3cine]
//!
//! Two figures, each waiting for the GPU: `compose` draws one timeline frame again and again
//! (its pictures are already on the GPU), `play` draws frames in order (decoding included).

use std::time::Instant;

use splice_engine::{Engine, EngineOptions, SequenceId};
use splice_render::{Compositor, Gpu, GpuOptions};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let flag = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    let files: Vec<&String> = args.iter().take_while(|a| !a.starts_with("--")).collect();
    assert_eq!(files.len(), 3, "give 3 files");
    let frames: usize = flag("--frames").map_or(60, |f| f.parse().expect("--frames N"));
    splice_media::init();
    let space = flag("--input-color");
    let mut media = Vec::new();
    let mut clips = Vec::new();
    for (i, f) in files.iter().enumerate() {
        let mut m = serde_json::json!({"id": format!("m{i}"), "name": format!("m{i}"), "src": f, "path": f,
            "type": "video", "duration": 4});
        if let Some(s) = &space {
            m["inputColor"] = serde_json::json!({"space": s});
        }
        media.push(m);
        clips.push(serde_json::json!({"id": format!("c{i}"), "type": "video", "mediaId": format!("m{i}"),
            "track": i + 1, "start": 0, "duration": 4, "in": 0, "embeddedAudio": false,
            "transform": {"x": i as f64 * 6.0, "y": i as f64 * -4.0, "scale": 100.0 - i as f64 * 17.0,
                          "rotation": i as f64 * 3.0, "opacity": 100.0 - i as f64 * 10.0}}));
    }
    let project = serde_json::json!({"name": "bench", "width": 3840, "height": 2160, "fps": 24,
        "media": media, "clips": clips});
    let project = splice_model::migrate::open_any(&project.to_string()).expect("project").project;
    let gpu = Gpu::new(&GpuOptions::default()).expect("gpu");
    eprintln!("GPU: {:?}", gpu.summary);
    let mut engine = Engine::new(&gpu, EngineOptions::default());
    let target = Compositor::target(&gpu, 3840, 2160).expect("a UHD target");
    let mut time = |still: bool| -> Vec<f64> {
        let mut v: Vec<f64> = (0..frames + 4)
            .map(|f| {
                let t = project.frame_rate.frames(if still { 10 } else { f as i64 });
                let at = Instant::now();
                engine.render(&gpu, &project, &SequenceId::Main, t, &target).expect("a frame");
                gpu.wait();
                at.elapsed().as_secs_f64() * 1e3
            })
            .skip(4)
            .collect();
        v.sort_by(f64::total_cmp);
        v
    };
    for (name, still) in [("compose", true), ("play", false)] {
        let v = time(still);
        let at = |p: f64| v[((v.len() - 1) as f64 * p) as usize];
        println!("{name}: p10 {:.2} ms, p50 {:.2} ms, p95 {:.2} ms ({} frames)", at(0.1), at(0.5), at(0.95), v.len());
    }
    println!("load {}", std::fs::read_to_string("/proc/loadavg").unwrap_or_default().trim());
}
