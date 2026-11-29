//! `--headless --frames <list> --out <dir>`: render listed frames off-screen.
//!
//! For each frame N it writes
//! * `frame_N.png`: 16-bit RGBA PNG of the R'G'B'A signal (what the source encodes, viewable),
//! * `frame_N.rgba16f`: the linear-light frame as raw little-endian half floats, RGBA,
//!   row-major, no padding (width × height × 8 bytes),
//!
//! and `timings.json` with per-frame seek, upload and conversion times plus what decoded it.

use std::io::Write;
use std::time::Instant;

use serde::Serialize;
use splice_media::{VideoDecoder, VideoOptions};
use splice_render::{Converter, Gpu, GpuOptions, Linearize, Output};

use crate::Args;

#[derive(Serialize)]
struct FrameRecord {
    frame: u64,
    shown_frame: u64,
    pts: i64,
    time: f64,
    seek_ms: f64,
    seek_attempts: u32,
    frames_decoded_for_seek: u32,
    upload_ms: f64,
    gpu_ms: f64,
    readback_ms: f64,
    decoder: String,
    decoded_format: String,
    color: splice_media::ColorInfo,
    png: String,
    raw: String,
}

pub fn run(args: &Args) -> Result<(), Box<dyn std::error::Error>> {
    let out = args.out.clone().ok_or("--headless needs --out DIR")?;
    let list = crate::parse_frame_list(args.frames.as_deref().ok_or("--headless needs --frames LIST")?)?;
    std::fs::create_dir_all(&out)?;
    let opened = Instant::now();
    let mut dec = VideoDecoder::open(&args.file, &VideoOptions { hw: args.hw.clone(), ..Default::default() })?;
    let open_ms = opened.elapsed().as_secs_f64() * 1e3;
    let gpu = Gpu::new(&GpuOptions { software: args.software_gpu, ..Default::default() })?;
    let mut conv = Converter::new(&gpu);
    if args.display_referred {
        conv.settings.linearize = Linearize::Display;
    }
    let mut records = Vec::new();
    for &n in &list {
        let frame = dec.seek_frame(n)?;
        let seek = dec.last_seek;
        let t = conv.convert(&gpu, &frame, true)?;
        let read = Instant::now();
        let (w, h, signal) = conv.read_back(&gpu, Output::Signal)?;
        let (_, _, linear) = conv.read_back(&gpu, Output::Linear)?;
        let readback_ms = read.elapsed().as_secs_f64() * 1e3;
        let png_name = format!("frame_{n}.png");
        let raw_name = format!("frame_{n}.rgba16f");
        write_png16(&out.join(&png_name), w, h, &signal)?;
        let mut raw = std::io::BufWriter::new(std::fs::File::create(out.join(&raw_name))?);
        for v in &linear {
            raw.write_all(&half::f16::from_f32(*v).to_le_bytes())?;
        }
        raw.flush()?;
        records.push(FrameRecord {
            frame: n,
            shown_frame: frame.frame_number,
            pts: frame.pts,
            time: frame.time,
            seek_ms: seek.seconds * 1e3,
            seek_attempts: seek.attempts,
            frames_decoded_for_seek: seek.frames_decoded,
            upload_ms: t.upload_ms,
            gpu_ms: t.gpu_ms,
            readback_ms,
            decoder: frame.decoder.to_string(),
            decoded_format: frame.decoded_format.clone(),
            color: frame.color,
            png: png_name,
            raw: raw_name,
        });
    }
    let json = serde_json::json!({
        "file": args.file.file_name().map(|f| f.to_string_lossy().into_owned()),
        "video": dec.info(),
        "hardware": dec.hw_status(),
        "gpu": gpu.summary,
        "open_ms": open_ms,
        "index_seconds": dec.index().build_seconds,
        "linearize": conv.settings.linearize,
        "frames": records,
        "peak_rss_mib": crate::stats::peak_rss_mib(),
    });
    std::fs::write(out.join("timings.json"), serde_json::to_string_pretty(&json)?)?;
    eprintln!("wrote {} frames to {}", list.len(), out.display());
    Ok(())
}

/// 16-bit RGBA PNG from RGBA f32 in [0, 1] (clamped).
pub fn write_png16(path: &std::path::Path, w: u32, h: u32, rgba: &[f32]) -> Result<(), Box<dyn std::error::Error>> {
    let file = std::io::BufWriter::new(std::fs::File::create(path)?);
    let mut enc = png::Encoder::new(file, w, h);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Sixteen);
    let mut writer = enc.write_header()?;
    let data: Vec<u8> =
        rgba.iter().flat_map(|v| ((v.clamp(0.0, 1.0) * 65535.0).round() as u16).to_be_bytes()).collect();
    writer.write_image_data(&data)?;
    Ok(())
}
