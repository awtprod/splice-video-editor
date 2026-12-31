//! `--bench-breakdown <file>`: what each GPU stage costs per frame, on frames already decoded
//! into memory (so decode does not interfere), the measurement the PoC review used.
//!
//! * upload only: copy into the staging ring, record and submit the plane copies, wait.
//! * composite only: one layer converted and drawn into a 1080p target (scaled to fit) and a
//!   target at the source size (1:1), waited, from planes already on the GPU.
//! * upload + composite, waited per frame, at both output sizes.
//! * pipelined: upload frame N+1 and composite frame N back to back without waiting, as
//!   playback does; the wall time per frame over the run is the sustained cost.

use std::time::Instant;

use splice_media::{VideoDecoder, VideoOptions};
use splice_render::{Affine, Compositor, Gpu, GpuOptions, GpuTimer, Layer, Linearize, Uploader};

use crate::Args;
use crate::stats::{load_average, summarize};

pub fn run(args: &Args) -> Result<(), Box<dyn std::error::Error>> {
    let mut dec = VideoDecoder::open(
        &args.file,
        &VideoOptions {
            hw: args.hw.clone(),
            threads: args.threads,
            thread_kind: args.thread_kind,
            ..Default::default()
        },
    )?;
    let n = args.frames.as_deref().map(|s| s.parse::<usize>()).transpose()?.unwrap_or(48);
    let mut frames = Vec::new();
    let decode_started = Instant::now();
    while frames.len() < n {
        match dec.next_frame() {
            Ok(Some(f)) => frames.push(f),
            Ok(None) => break,
            Err(e) if !e.is_fatal() => continue,
            Err(e) => return Err(e.into()),
        }
    }
    let decode_ms = decode_started.elapsed().as_secs_f64() * 1e3 / frames.len().max(1) as f64;
    let first = frames.first().ok_or("no frames")?;
    let (sw, sh) = (first.width, first.height);
    let gpu = Gpu::new(&GpuOptions { software: args.software_gpu, timestamps: true, ..Default::default() })?;
    let mut up = Uploader::new();
    let mut comp = Compositor::new(&gpu);
    comp.settings.linearize = Linearize::Display;
    let out_1080 = Compositor::target(&gpu, 1920, 1080)?;
    let out_src = Compositor::target(&gpu, sw, sh)?;
    let fit = Affine::fit(sw, sh, 1.0, 1920, 1080);
    // Warm-up: pipelines, textures, staging buffers.
    for f in frames.iter().take(4) {
        let g = up.upload(&gpu, f)?;
        comp.compose(&gpu, &out_1080, &[Layer::new(&g, fit)])?;
        comp.compose(&gpu, &out_src, &[Layer::new(&g, Affine::IDENTITY)])?;
    }
    gpu.wait();

    let mut upload = Vec::new();
    let mut copy = Vec::new();
    let mut cpu = Vec::new();
    let mut gpu_part = Vec::new();
    let mut uploaded = Vec::new();
    for f in &frames {
        let t = Instant::now();
        let g = up.upload(&gpu, f)?;
        let submitted = Instant::now();
        gpu.wait();
        gpu_part.push(submitted.elapsed().as_secs_f64() * 1e3);
        upload.push(t.elapsed().as_secs_f64() * 1e3);
        copy.push(up.last.copy_ms);
        cpu.push(up.last.cpu_ms);
        uploaded.push(g);
        if uploaded.len() > 8 {
            uploaded.remove(0);
        }
    }
    let mut comp_1080 = Vec::new();
    let mut comp_src = Vec::new();
    for _ in 0..frames.len() {
        for (i, g) in uploaded.iter().enumerate() {
            let t = Instant::now();
            comp.compose(&gpu, &out_1080, &[Layer::new(g, fit)])?;
            gpu.wait();
            comp_1080.push(t.elapsed().as_secs_f64() * 1e3);
            let t = Instant::now();
            comp.compose(&gpu, &out_src, &[Layer::new(g, Affine::IDENTITY)])?;
            gpu.wait();
            comp_src.push(t.elapsed().as_secs_f64() * 1e3);
            if comp_1080.len() >= frames.len() || i > 64 {
                break;
            }
        }
        if comp_1080.len() >= frames.len() {
            break;
        }
    }
    let mut both_1080 = Vec::new();
    let mut both_src = Vec::new();
    for f in &frames {
        let t = Instant::now();
        let g = up.upload(&gpu, f)?;
        comp.compose(&gpu, &out_1080, &[Layer::new(&g, fit)])?;
        gpu.wait();
        both_1080.push(t.elapsed().as_secs_f64() * 1e3);
        let t = Instant::now();
        let g = up.upload(&gpu, f)?;
        comp.compose(&gpu, &out_src, &[Layer::new(&g, Affine::IDENTITY)])?;
        gpu.wait();
        both_src.push(t.elapsed().as_secs_f64() * 1e3);
    }
    let pipelined = |target: &wgpu_target::Target<'_>, up: &mut Uploader, comp: &mut Compositor| {
        let t = Instant::now();
        let mut held = std::collections::VecDeque::new();
        for f in &frames {
            let g = up.upload(&gpu, f)?;
            comp.compose(&gpu, target.texture, &[Layer::new(&g, target.transform)])?;
            held.push_back(g);
            if held.len() > 3 {
                held.pop_front();
            }
        }
        gpu.wait();
        Ok::<f64, splice_render::Error>(t.elapsed().as_secs_f64() * 1e3 / frames.len() as f64)
    };
    let p_1080 = pipelined(&wgpu_target::Target { texture: &out_1080, transform: fit }, &mut up, &mut comp)?;
    let p_src = pipelined(&wgpu_target::Target { texture: &out_src, transform: Affine::IDENTITY }, &mut up, &mut comp)?;
    // Composite GPU time from timestamps, eight back to back (the sustained cost).
    let mut ts_1080 = Vec::new();
    let mut ts_src = Vec::new();
    if let Some(mut timer) = GpuTimer::new(&gpu) {
        for g in uploaded.iter().cycle().take(16) {
            timer.mark(&gpu)?;
            for _ in 0..8 {
                comp.compose(&gpu, &out_1080, &[Layer::new(g, fit)])?;
            }
            timer.mark(&gpu)?;
            for _ in 0..8 {
                comp.compose(&gpu, &out_src, &[Layer::new(g, Affine::IDENTITY)])?;
            }
            timer.mark(&gpu)?;
            let t = timer.read(&gpu)?;
            ts_1080.push((t[1] - t[0]) / 8.0);
            ts_src.push((t[2] - t[1]) / 8.0);
        }
    }
    let mean = |v: &[f64]| summarize(v).mean;
    let json = serde_json::json!({
        "file": args.file.file_name().map(|f| f.to_string_lossy().into_owned()),
        "size": [sw, sh],
        "pix_fmt": first.decoded_format,
        "frames": frames.len(),
        "gpu": gpu.summary,
        "load_average": load_average(),
        "decode_ms": decode_ms,
        "upload_ms": summarize(&upload),
        "upload_cpu_copy_ms": summarize(&copy),
        "upload_cpu_total_ms": summarize(&cpu),
        "upload_gpu_wait_ms": summarize(&gpu_part),
        "composite_1080_ms": summarize(&comp_1080),
        "composite_source_size_ms": summarize(&comp_src),
        "composite_1080_gpu_ms": summarize(&ts_1080),
        "composite_source_size_gpu_ms": summarize(&ts_src),
        "upload_composite_1080_ms": summarize(&both_1080),
        "upload_composite_source_size_ms": summarize(&both_src),
        "pipelined_1080_ms_per_frame": p_1080,
        "pipelined_source_size_ms_per_frame": p_src,
        "shader_variants": comp.compiled(),
        "upload_counters": up.counters(),
    });
    println!(
        "{} {}x{} {} | decode {:.2} | upload {:.2} (copy {:.2} cpu {:.2} gpu {:.2}) | composite 1080p {:.2} src {:.2} (GPU timestamps, sustained: 1080p {:.2} src {:.2}) | upload+composite 1080p {:.2} src {:.2} | pipelined 1080p {:.2} src {:.2} ms/frame | load {}",
        args.file.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default(),
        sw,
        sh,
        first.decoded_format,
        decode_ms,
        mean(&upload),
        mean(&copy),
        mean(&cpu),
        mean(&gpu_part),
        mean(&comp_1080),
        mean(&comp_src),
        mean(&ts_1080),
        mean(&ts_src),
        mean(&both_1080),
        mean(&both_src),
        p_1080,
        p_src,
        load_average().unwrap_or_default()
    );
    let text = serde_json::to_string_pretty(&json)?;
    if let Some(path) = &args.stats_json {
        std::fs::write(path, &text)?;
    }
    Ok(())
}

mod wgpu_target {
    pub struct Target<'a> {
        pub texture: &'a splice_render::wgpu::Texture,
        pub transform: splice_render::Affine,
    }
}
