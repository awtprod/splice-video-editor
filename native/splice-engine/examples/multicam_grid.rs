//! Times the multi-angle viewer and the program monitor on a multicam clip of the given files.
//!
//!     cargo run --release -p splice-engine --example multicam_grid -- a.mov b.mov c.mov d.mov \
//!         [--frames 120] [--size 1920x1080] [--json out.json] [--still] [--paced]
//!
//! `--paced` starts each frame one frame slot after the last (real-time playback; the times are
//! then the work per displayed frame and `late` counts frames over the slot).
//!
//! Plays the multicam forward from its start at the sequence rate (the sequence takes the first
//! file's size and rate), drawing for each frame the program (the active angle, switching angle
//! every second) and the grid of every angle into monitor-sized targets, waiting for the GPU
//! each frame. Prints milliseconds per frame (wall, and the engine's decode/upload/composite).

use std::time::Instant;

use splice_engine::{Engine, EngineOptions, PlaybackSession, SequenceId};
use splice_render::{Compositor, Gpu, GpuOptions};

/// One timed frame: wall ms, program and grid (decode, upload, composite) ms.
type Sample = (f64, [f64; 3], [f64; 3]);

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let flag = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    let files: Vec<&String> = {
        let mut skip = false;
        args.iter()
            .filter(|a| {
                if skip {
                    skip = false;
                    return false;
                }
                if a.starts_with("--") {
                    skip = !matches!(a.as_str(), "--still" | "--paced");
                    return false;
                }
                true
            })
            .collect()
    };
    assert!(!files.is_empty() && files.len() <= 9, "give 1-9 files");
    let frames: i64 = flag("--frames").map_or(120, |f| f.parse().expect("--frames N"));
    if frames < 1 {
        eprintln!("multicam_grid: --frames must be at least 1");
        std::process::exit(2);
    }
    let (mw, mh) = flag("--size")
        .map(|s| {
            let (w, h) = s.split_once('x').expect("--size WxH");
            (w.parse().unwrap(), h.parse().unwrap())
        })
        .unwrap_or((1920u32, 1080u32));
    splice_media::init();
    let info = splice_media::VideoDecoder::open(std::path::Path::new(files[0]), &Default::default())
        .expect("open")
        .info()
        .clone();
    let rate = info.model_frame_rate().expect("rate");
    let fps = rate.as_f64();
    let duration = info.frame_count as f64 / fps;
    let media: Vec<serde_json::Value> = files
        .iter()
        .enumerate()
        .map(|(i, f)| serde_json::json!({"id": format!("cam{i}"), "name": format!("cam{i}"), "src": f, "path": f, "type": "video", "duration": duration}))
        .collect();
    let angles: Vec<serde_json::Value> =
        (0..files.len()).map(|i| serde_json::json!({"mediaId": format!("cam{i}")})).collect();
    let mut pool = media;
    pool.push(serde_json::json!({"id": "mc", "name": "MC", "src": "", "type": "video", "duration": duration,
        "multicam": {"angles": angles, "audioMode": "camera1"}}));
    // One cut per second, cycling through the angles.
    let seconds = (frames as f64 / fps).ceil() as usize;
    let clips: Vec<serde_json::Value> = (0..seconds)
        .map(|s| serde_json::json!({"id": format!("c{s}"), "type": "video", "mediaId": "mc", "track": 1, "start": s, "duration": 1,
            "in": s, "multicamAngle": s % files.len(), "embeddedAudio": false}))
        .collect();
    let project = serde_json::json!({"name": "bench", "width": info.width, "height": info.height, "fps": fps,
        "media": pool, "clips": clips});
    let project = splice_model::migrate::open_any(&project.to_string()).expect("project").project;
    let gpu = Gpu::new(&GpuOptions::default()).expect("gpu");
    eprintln!("GPU: {:?}", gpu.summary);
    let mut engine = Engine::new(&gpu, EngineOptions::default());
    let program = Compositor::target(&gpu, mw, mh).unwrap();
    let grid = Compositor::target(&gpu, mw, mh).unwrap();
    // `--still`: no playback session (no decode-ahead), as when stepping frame by frame.
    let mut session = (!args.iter().any(|a| a == "--still")).then(|| PlaybackSession::new(SequenceId::Main, 1.0));
    let paced = args.iter().any(|a| a == "--paced");
    let mut samples = Vec::new();
    for f in 0..frames {
        let t = rate.frames(f);
        let started = Instant::now();
        let pos = splice_engine::multicam_at(&project, None, t).expect("on the multicam");
        let (a, g) = match session.as_mut() {
            Some(s) => (
                s.render(&mut engine, &gpu, &project, t, &program).expect("program"),
                s.render_multicam(&mut engine, &gpu, &project, &pos, &grid).expect("grid"),
            ),
            None => (
                engine.render(&gpu, &project, &SequenceId::Main, t, &program).expect("program"),
                engine.render_multicam(&gpu, &project, &SequenceId::Main, &pos, true, &grid).expect("grid"),
            ),
        };
        gpu.wait();
        let wall = started.elapsed().as_secs_f64() * 1e3;
        if paced {
            // Play at the sequence rate, as a monitor does: the next frame starts one slot later.
            let slot = std::time::Duration::from_secs_f64(1.0 / fps);
            if let Some(rest) = slot.checked_sub(started.elapsed()) {
                std::thread::sleep(rest);
            }
        }
        let tm = |x: &splice_engine::FrameTimings| [x.decode_ms, x.upload_ms, x.composite_ms];
        samples.push((wall, tm(&a.timings), tm(&g.timings)));
    }
    // Skip the first second (decoder start, shader compilation) when at least as many frames
    // follow it; a shorter run times every frame, warm-up included (`warm_up_skipped` says so).
    let (skip, steady) = timed(&samples, fps);
    if steady.is_empty() {
        eprintln!("multicam_grid: too few frames to time (--frames {frames})");
        std::process::exit(2);
    }
    let mean = |v: &dyn Fn(&Sample) -> f64| steady.iter().map(|s| v(s)).sum::<f64>() / steady.len() as f64;
    let mut walls: Vec<f64> = steady.iter().map(|s| s.0).collect();
    walls.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let pct = |p: f64| walls[((walls.len() - 1) as f64 * p) as usize];
    let out = serde_json::json!({
        "adapter": format!("{:?}", gpu.summary),
        "angles": files.len(), "source": format!("{}x{} @ {fps:.3}", info.width, info.height),
        "monitor": format!("{mw}x{mh}"), "frames_timed": steady.len(), "decode_ahead": session.is_some(), "warm_up_skipped": skip,
        "wall_ms_per_frame": {"mean": mean(&|s| s.0), "p50": pct(0.5), "p95": pct(0.95), "max": pct(1.0)},
        "program_ms": {"decode": mean(&|s| s.1[0]), "upload": mean(&|s| s.1[1]), "composite": mean(&|s| s.1[2])},
        "grid_ms": {"decode": mean(&|s| s.2[0]), "upload": mean(&|s| s.2[1]), "composite": mean(&|s| s.2[2])},
        "realtime_budget_ms": 1000.0 / fps, "paced": paced,
        "late": walls.iter().filter(|w| **w > 1000.0 / fps).count(),
    });
    println!("{}", serde_json::to_string_pretty(&out).unwrap());
    if let Some(path) = flag("--json") {
        std::fs::write(path, serde_json::to_string_pretty(&out).unwrap()).unwrap();
    }
}

/// The samples to time and how many were skipped: the first second is warm-up (decoder start,
/// shader compilation) and is left out when at least as many frames follow it.
fn timed(samples: &[Sample], fps: f64) -> (usize, Vec<&Sample>) {
    let warm_up = (fps.round() as usize).max(1);
    let skip = if samples.len() >= 2 * warm_up { warm_up } else { 0 };
    (skip, samples.iter().skip(skip).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_runs_time_every_frame_and_long_runs_skip_the_first_second() {
        let s = |n: usize| vec![(1.0, [0.0; 3], [0.0; 3]); n];
        assert_eq!(timed(&s(1), 23.976).0, 0);
        assert_eq!(timed(&s(1), 23.976).1.len(), 1);
        assert_eq!(timed(&s(30), 23.976).1.len(), 30);
        assert_eq!(timed(&s(120), 23.976), (24, s(120)[24..].iter().collect()));
        assert!(timed(&[], 25.0).1.is_empty());
    }
}
