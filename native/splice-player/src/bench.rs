//! `--bench <file>`: the measurements in the README, as JSON.
//!
//! * decode: frames per second decoding in order (into system-memory planes; hardware frames
//!   include the download), single stream, decoder threads as FFmpeg picks.
//! * upload + convert: per frame, CPU upload call plus GPU completion of upload and conversion.
//! * playback: real-time playback at the source rate (or `--fps`) off-screen: a decode thread
//!   feeds a queue, the clock asks for the frame due now, it is uploaded and converted; a frame
//!   not ready by its slot is dropped. No window, so no present cost (the windowed player
//!   reports that separately).
//! * seek: random seeks to exact frames, milliseconds until the frame is decoded.
//! * memory: peak resident set.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use splice_media::{VideoDecoder, VideoOptions};
use splice_render::{Converter, Gpu, GpuOptions};

use crate::Args;
use crate::stats::{peak_rss_mib, summarize};

pub fn run(args: &Args) -> Result<(), Box<dyn std::error::Error>> {
    let options = VideoOptions { hw: args.hw.clone(), ..Default::default() };
    let opened = Instant::now();
    let mut dec = VideoDecoder::open(&args.file, &options)?;
    let open_ms = opened.elapsed().as_secs_f64() * 1e3;
    let info = dec.info().clone();
    let total = info.frame_count as u64;
    let n = args.frames.as_deref().map(|s| s.parse::<u64>()).transpose()?.unwrap_or(total).min(total);

    // Decode only.
    let started = Instant::now();
    let mut decoded = 0u64;
    let mut decoder_kind = String::new();
    let mut bytes = 0usize;
    while decoded < n {
        let Some(f) = dec.next_frame()? else { break };
        decoder_kind = f.decoder.to_string();
        bytes = f.byte_size();
        decoded += 1;
    }
    let decode_s = started.elapsed().as_secs_f64();
    let decode_fps = decoded as f64 / decode_s;

    // Upload + convert.
    let gpu = Gpu::new(&GpuOptions { software: args.software_gpu, ..Default::default() })?;
    let mut conv = Converter::new(&gpu);
    let mut upload = Vec::new();
    let mut gpu_ms = Vec::new();
    let first = dec.seek_frame(0)?;
    conv.convert(&gpu, &first, true)?; // warm-up: pipeline and texture creation
    for _ in 0..n.min(120) {
        let Some(f) = dec.next_frame()? else { break };
        let t = conv.convert(&gpu, &f, true)?;
        upload.push(t.upload_ms);
        gpu_ms.push(t.gpu_ms);
    }
    let both: Vec<f64> = upload.iter().zip(&gpu_ms).map(|(a, b)| a + b).collect();

    // Real-time playback, off-screen.
    let (num, den) = info.frame_rate;
    let fps = args.fps.unwrap_or(if num > 0 && den > 0 { num as f64 / den as f64 } else { 24.0 });
    let play_frames = n.min((fps * 10.0).ceil() as u64).max(1);
    let playback = playback(&dec, &options, &gpu, &mut conv, fps, play_frames)?;

    // Random exact seeks.
    let mut rng = 0x9E37_79B9_7F4A_7C15u64;
    let mut seek_ms = Vec::new();
    let mut seek_wrong = 0;
    for _ in 0..args.seeks {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        let target = rng % total;
        let t = Instant::now();
        let f = dec.seek_frame(target)?;
        seek_ms.push(t.elapsed().as_secs_f64() * 1e3);
        if f.frame_number != target {
            seek_wrong += 1;
        }
    }

    let json = serde_json::json!({
        "file": args.file.file_name().map(|f| f.to_string_lossy().into_owned()),
        "codec": info.codec,
        "profile": info.profile,
        "size": [info.width, info.height],
        "pix_fmt": info.pix_fmt,
        "frame_rate": fps,
        "frames": total,
        "open_ms": open_ms,
        "index_seconds": dec.index().build_seconds,
        "decoder": decoder_kind,
        "hardware": dec.hw_status(),
        "gpu": gpu.summary,
        "decode": { "frames": decoded, "seconds": decode_s, "fps": decode_fps, "frame_bytes": bytes },
        "upload_ms": summarize(&upload),
        "gpu_ms": summarize(&gpu_ms),
        "upload_convert_ms": summarize(&both),
        "playback": playback,
        "seek_ms": summarize(&seek_ms),
        "seeks_wrong": seek_wrong,
        "peak_rss_mib": peak_rss_mib(),
    });
    let text = serde_json::to_string_pretty(&json)?;
    if let Some(path) = &args.stats_json {
        std::fs::write(path, &text)?;
    }
    println!("{text}");
    Ok(())
}

fn playback(
    dec: &VideoDecoder,
    options: &VideoOptions,
    gpu: &Gpu,
    conv: &mut Converter,
    fps: f64,
    frames: u64,
) -> Result<serde_json::Value, Box<dyn std::error::Error>> {
    let mut worker = dec.reopen(options)?;
    let (tx, rx) = std::sync::mpsc::sync_channel(6);
    let stop = Arc::new(AtomicBool::new(false));
    let stop2 = stop.clone();
    let handle = std::thread::spawn(move || {
        let mut decode_ms = Vec::new();
        loop {
            if stop2.load(Ordering::Relaxed) {
                break;
            }
            let t = Instant::now();
            match worker.next_frame() {
                Ok(Some(f)) => {
                    decode_ms.push(t.elapsed().as_secs_f64() * 1e3);
                    if tx.send(f).is_err() {
                        break;
                    }
                }
                _ => break,
            }
        }
        decode_ms
    });
    // Let the queue fill as a player would before starting.
    std::thread::sleep(Duration::from_millis(300));
    let period = Duration::from_secs_f64(1.0 / fps);
    let start = Instant::now();
    let mut shown = 0u64;
    let mut dropped = 0u64;
    let mut late_ms = Vec::new();
    let mut pending: Option<splice_media::VideoFrame> = None;
    for slot in 0..frames {
        let deadline = start + period * slot as u32;
        let now = Instant::now();
        if now < deadline {
            std::thread::sleep(deadline - now);
        }
        // The frame for this slot, if it is ready; anything older is late and dropped.
        let mut got = None;
        loop {
            let f = match pending.take() {
                Some(f) => f,
                None => match rx.try_recv() {
                    Ok(f) => f,
                    Err(_) => break,
                },
            };
            if f.frame_number < slot {
                dropped += 1;
                continue;
            }
            if f.frame_number > slot {
                pending = Some(f);
                break;
            }
            got = Some(f);
            break;
        }
        match got {
            Some(f) => {
                conv.convert(gpu, &f, true)?;
                late_ms.push((Instant::now() - deadline).as_secs_f64() * 1e3);
                shown += 1;
            }
            None => {
                if pending.is_none() {
                    dropped += 1;
                }
            }
        }
    }
    let elapsed = start.elapsed().as_secs_f64();
    stop.store(true, Ordering::Relaxed);
    drop(rx);
    let decode_ms = handle.join().unwrap_or_default();
    Ok(serde_json::json!({
        "target_fps": fps,
        "slots": frames,
        "shown": shown,
        "dropped": frames - shown,
        "late_arrivals": dropped,
        "achieved_fps": shown as f64 / elapsed,
        "slot_to_ready_ms": summarize(&late_ms),
        "decode_thread_ms": summarize(&decode_ms),
    }))
}
