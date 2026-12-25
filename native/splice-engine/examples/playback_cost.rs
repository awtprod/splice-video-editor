//! Where the time of a playing frame goes: decode, upload, composite, present, each on its own
//! and waited for, and what playback as a whole manages.
//!
//!     cargo run --release -p splice-engine --example playback_cost -- clip.mp4 \
//!         [--layers 1|3] [--size 1920x1080] [--resolution 1|2|4] [--frames 72] \
//!         [--hw] [--exact] [--json out.json]
//!
//! The file is used for every layer (each reads another part of it through its own clip and its
//! own media item). `--size` is the program picture's size on screen. `shown_fps` is how many
//! different pictures a second reach the screen when it plays in real time; at the clip's own
//! rate nothing is dropped. `--resolution` is the monitor's playback resolution, `--exact` plays
//! without holding late pictures ([`PlaybackSession::hold_late`]). `SPLICE_GPU=software` and `SPLICE_GPU_ADAPTER` choose the adapter.

use std::time::Instant;

use splice_engine::{Engine, EngineOptions, PlaybackSession, SequenceId};
use splice_media::{HwPreference, VideoDecoder, VideoOptions};
use splice_render::{Affine, Compositor, Gpu, GpuOptions, Layer, Presenter, Uploader};

fn mean(v: &[f64]) -> f64 {
    v.iter().sum::<f64>() / v.len().max(1) as f64
}

/// CPU time this process has used so far (Linux; 0 elsewhere): unlike the clock, it does not
/// depend on what else the machine is doing.
fn cpu_seconds() -> f64 {
    let stat = std::fs::read_to_string("/proc/self/stat").unwrap_or_default();
    let after = stat.rsplit(')').next().unwrap_or_default();
    let ticks = |i: usize| after.split_whitespace().nth(i).and_then(|v| v.parse::<f64>().ok()).unwrap_or(0.0);
    (ticks(11) + ticks(12)) / 100.0
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let flag = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    let file = args.first().filter(|a| !a.starts_with("--")).expect("give a file").clone();
    let layers: usize = flag("--layers").map_or(1, |v| v.parse().expect("--layers N"));
    let (w, h): (u32, u32) = flag("--size")
        .map(|s| s.split_once('x').map(|(a, b)| (a.parse().unwrap(), b.parse().unwrap())).expect("--size WxH"))
        .unwrap_or((1920, 1080));
    let part: u32 = flag("--resolution").map_or(1, |v| v.parse().expect("--resolution 1, 2 or 4"));
    let reduce = part.trailing_zeros() as u8;
    let exact = args.iter().any(|a| a == "--exact");
    let limit: i64 = flag("--frames").map_or(72, |v| v.parse().expect("--frames N"));
    let hw = if args.iter().any(|a| a == "--hw") { HwPreference::Auto } else { HwPreference::Software };
    splice_media::init();

    // One decoder on its own, with the threads a playing one of the engine's gets.
    let mut options = EngineOptions::default();
    options.pool.options.hw = hw.clone();
    let threads = (options.pool.thread_budget / layers).clamp(2, 8);
    let mut dec = VideoDecoder::open(&file, &VideoOptions { hw, threads: Some(threads), reduce, ..Default::default() })
        .expect("open");
    let info = dec.info().clone();
    // The monitor draws a part of the sequence's size, never more than it shows.
    let (w, h) = if part > 1 { (w.min(info.width / part), h.min(info.height / part)) } else { (w, h) };
    let decoder = format!("{:?}", dec.hw_status());
    let mut kept = Vec::new();
    let (cpu0, started) = (cpu_seconds(), Instant::now());
    let mut decoded = 0u32;
    while i64::from(decoded) < limit
        && let Ok(Some(f)) = dec.next_frame()
    {
        decoded += 1;
        if kept.len() < 24 {
            kept.push(f);
        }
    }
    let decode_ms = started.elapsed().as_secs_f64() * 1e3 / f64::from(decoded.max(1));
    let decode_cpu = (cpu_seconds() - cpu0) * 1e3 / f64::from(decoded.max(1));
    drop(dec);

    let gpu = Gpu::new(&GpuOptions::default()).expect("gpu");
    let mut up = Uploader::new();
    let mut comp = Compositor::new(&gpu);
    let target = Compositor::target(&gpu, w, h).unwrap();
    let mut present = Presenter::offscreen(&gpu, w, h).unwrap();
    let (mut upload, mut composite, mut show) = (Vec::new(), Vec::new(), Vec::new());
    for (i, f) in kept.iter().enumerate() {
        let t = Instant::now();
        let g = up.upload(&gpu, f).expect("upload");
        gpu.wait();
        let a = t.elapsed();
        let t = Instant::now();
        let fit = Affine::fit_frame(&g, w, h);
        let ls: Vec<Layer<'_>> = (0..layers).map(|_| Layer { opacity: 0.6, ..Layer::new(&g, fit) }).collect();
        comp.compose(&gpu, &target, &ls).expect("compose");
        gpu.wait();
        let b = t.elapsed();
        let t = Instant::now();
        present.present_offscreen(&gpu, &target).expect("present");
        gpu.wait();
        let c = t.elapsed();
        // The first frames make the pipelines, textures and staging buffers.
        if i >= 6 {
            upload.push(a.as_secs_f64() * 1e3);
            composite.push(b.as_secs_f64() * 1e3);
            show.push(c.as_secs_f64() * 1e3);
        }
    }
    drop(kept);

    // The whole of it, as the program monitor plays it, with nothing pacing it.
    let rate = info.model_frame_rate().expect("rate");
    let fps = rate.as_f64();
    let duration = info.frame_count as f64 / fps;
    let media: Vec<serde_json::Value> = (0..layers)
        .map(|i| {
            serde_json::json!({"id": format!("m{i}"), "name": format!("m{i}"), "src": file, "path": file,
            "type": "video", "duration": duration})
        })
        .collect();
    // Layers over the same file at the same time share decoded frames, which three cameras do
    // not: give each its own copy of the file's name.
    let links: Vec<std::path::PathBuf> = (1..layers)
        .map(|i| {
            let p = std::env::temp_dir().join(format!(
                "playback-cost-{}-{i}.{}",
                std::process::id(),
                std::path::Path::new(&file).extension().unwrap_or_default().to_string_lossy()
            ));
            std::fs::copy(&file, &p).expect("copy");
            p
        })
        .collect();
    let mut media = media;
    for (m, l) in media.iter_mut().skip(1).zip(&links) {
        m["src"] = l.to_string_lossy().into();
        m["path"] = l.to_string_lossy().into();
    }
    let clips: Vec<serde_json::Value> = (0..layers)
        .map(|i| {
            serde_json::json!({"id": format!("c{i}"), "type": "video", "mediaId": format!("m{i}"), "track": i + 1,
            "start": 0, "duration": duration, "in": 0, "opacity": if i == 0 { 100 } else { 60 },
            "embeddedAudio": false})
        })
        .collect();
    let project = serde_json::json!({"name": "bench", "width": info.width, "height": info.height, "fps": fps,
        "media": media, "clips": clips});
    let project = splice_model::migrate::open_any(&project.to_string()).expect("project").project;
    let mut engine = Engine::new(&gpu, options);
    engine.set_reduce(reduce);
    let mut session = PlaybackSession::new(SequenceId::Main, 1.0);
    session.hold_late = !exact;
    // In real time: like the monitor, each turn draws the frame due now. A picture counts as
    // shown once, whatever is drawn again meanwhile.
    let frames = info.frame_count as i64 - 1;
    session.render(&mut engine, &gpu, &project, rate.frames(0), &target).expect("render");
    gpu.wait();
    std::thread::sleep(std::time::Duration::from_millis(300));
    let (cpu0, started) = (cpu_seconds(), Instant::now());
    let (mut wait, mut put, mut draw, mut late) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let mut shown = std::collections::BTreeSet::new();
    let mut last = -1;
    loop {
        let f = (started.elapsed().as_secs_f64() * fps) as i64;
        if f >= frames.min((3.0 * fps) as i64) {
            break;
        }
        if f == last {
            std::thread::sleep(std::time::Duration::from_micros(500));
            continue;
        }
        last = f;
        let t = Instant::now();
        let r = session.render(&mut engine, &gpu, &project, rate.frames(f), &target).expect("render");
        let all = t.elapsed().as_secs_f64() * 1e3;
        let t = Instant::now();
        gpu.wait();
        put.push(r.timings.upload_ms);
        draw.push(r.timings.composite_ms + t.elapsed().as_secs_f64() * 1e3);
        wait.push(all - r.timings.upload_ms - r.timings.composite_ms);
        // The bottom layer's picture says which frame is really on screen.
        if let Some((_, _, n)) = r.sources.first() {
            shown.insert(*n);
            late.push((started.elapsed().as_secs_f64() * fps - *n as f64) / fps * 1e3);
        }
    }
    let played = started.elapsed().as_secs_f64();
    let cpu_playing = (cpu_seconds() - cpu0) / played;
    let shown_fps = shown.len() as f64 / played;
    for l in links {
        let _ = std::fs::remove_file(l);
    }
    let out = serde_json::json!({
        "file": std::path::Path::new(&file).file_name().map(|n| n.to_string_lossy().into_owned()),
        "codec": info.codec, "pix_fmt": info.pix_fmt, "picture": [info.width, info.height], "fps": fps,
        "resolution": part, "held_late": !exact, "stats": session.stats(),
        "layers": layers, "monitor": [w, h], "decoder": decoder, "threads": info.threads,
        "adapter": gpu.summary.name,
        "alone_ms": {"decode": decode_ms, "upload": mean(&upload), "composite": mean(&composite), "present": mean(&show)},
        "playing_ms": {"waiting_for_decode": mean(&wait), "upload": mean(&put), "composite": mean(&draw)},
        "shown_fps": shown_fps, "picture_behind_ms": mean(&late), "cpu_cores_playing": cpu_playing,
        "decode_cpu_ms": decode_cpu,
        "load": std::fs::read_to_string("/proc/loadavg").ok().map(|s| s.trim().to_owned()),
    });
    println!("{out}");
    if let Some(p) = flag("--json") {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(p).expect("json file");
        writeln!(f, "{out}").unwrap();
    }
}
