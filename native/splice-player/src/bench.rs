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
    if args.zero_copy {
        return zero_copy(args);
    }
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
    let mut decode_errors = 0u64;
    while decoded < n && !args.playback_only {
        let f = match dec.next_frame() {
            Ok(Some(f)) => f,
            Ok(None) => break,
            Err(e) if !e.is_fatal() => {
                decode_errors += 1;
                decoded += 1;
                continue;
            }
            Err(e) => return Err(e.into()),
        };
        decoder_kind = f.decoder.to_string();
        bytes = f.byte_size();
        decoded += 1;
    }
    let decode_s = started.elapsed().as_secs_f64();
    let decode_fps = decoded as f64 / decode_s;

    // Upload + convert.
    let gpu = Gpu::new(&GpuOptions { software: args.software_gpu, ..Default::default() })?;
    let mut conv = Converter::new(&gpu);
    // Playback only needs the linear image.
    conv.settings.write_signal = false;
    let mut upload = Vec::new();
    let mut gpu_ms = Vec::new();
    let first = dec.seek_frame(0)?;
    conv.convert(&gpu, &first, true)?; // warm-up: pipeline and texture creation
    for _ in 0..if args.playback_only { 0 } else { n.min(120) } {
        let f = match dec.next_frame() {
            Ok(Some(f)) => f,
            Ok(None) => break,
            Err(e) if !e.is_fatal() => continue,
            Err(e) => return Err(e.into()),
        };
        let t = conv.convert(&gpu, &f, true)?;
        upload.push(t.upload_ms);
        gpu_ms.push(t.gpu_ms);
    }
    let both: Vec<f64> = upload.iter().zip(&gpu_ms).map(|(a, b)| a + b).collect();

    // Real-time playback, off-screen.
    let fps = args.fps.unwrap_or(info.frame_rate.map_or(24.0, |r| r.to_f64()));
    let play_frames = n.min((fps * 10.0).ceil() as u64).max(1);
    let playback = playback(&dec, &options, &gpu, &mut conv, fps, play_frames)?;

    // Random exact seeks.
    let mut rng = 0x9E37_79B9_7F4A_7C15u64;
    let mut seek_ms = Vec::new();
    let mut seek_wrong = 0;
    for _ in 0..if args.playback_only { 0 } else { args.seeks } {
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
        "index_seconds": dec.index().build_time.as_secs_f64(),
        "decoder": decoder_kind,
        "decode_errors": decode_errors,
        "threads": info.threads,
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
                Err(e) if !e.is_fatal() => continue,
                _ => break,
            }
        }
        decode_ms
    });
    // Let the queue fill as a player would before starting.
    std::thread::sleep(Duration::from_millis(300));
    // The wall clock decides which frame is due (slot = elapsed × fps). A frame that is not
    // ready, uploaded and converted within its slot is dropped; the clock never waits.
    let start = Instant::now();
    let slot_time = |slot: u64| start + Duration::from_secs_f64(slot as f64 / fps);
    let mut shown = 0u64;
    let mut late_arrivals = 0u64;
    let mut late_ms = Vec::new();
    let mut pending: Option<splice_media::VideoFrame> = None;
    let mut next_slot = 0u64;
    loop {
        let slot = ((start.elapsed().as_secs_f64() * fps) as u64).max(next_slot);
        if slot >= frames {
            break;
        }
        let due = slot_time(slot);
        if Instant::now() < due {
            std::thread::sleep(due - Instant::now());
        }
        // Wait for the frame of this slot until the next slot begins.
        let deadline = slot_time(slot + 1);
        let mut got = None;
        loop {
            let f = match pending.take() {
                Some(f) => f,
                None => {
                    let now = Instant::now();
                    if now >= deadline {
                        break;
                    }
                    match rx.recv_timeout(deadline - now) {
                        Ok(f) => f,
                        Err(_) => break,
                    }
                }
            };
            if f.frame_number < slot {
                late_arrivals += 1;
                continue;
            }
            if f.frame_number > slot {
                pending = Some(f);
                break;
            }
            got = Some(f);
            break;
        }
        if let Some(f) = got {
            conv.convert(gpu, &f, true)?;
            let done = Instant::now();
            if done <= deadline {
                shown += 1;
            }
            late_ms.push((done - due).as_secs_f64() * 1e3);
        }
        next_slot = slot + 1;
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
        "late_arrivals": late_arrivals,
        "achieved_fps": shown as f64 / elapsed,
        "slot_to_ready_ms": summarize(&late_ms),
        "decode_thread_ms": summarize(&decode_ms),
    }))
}

/// `--bench --zero-copy`: VAAPI frames imported into wgpu as DMA-BUF textures (no download, no
/// upload), timed per frame, and checked against the copying path on the first frame. Needs
/// the off-by-default `zero-copy` feature.
#[cfg(all(target_os = "linux", feature = "zero-copy"))]
fn zero_copy(args: &Args) -> Result<(), Box<dyn std::error::Error>> {
    use splice_media::{HwApi, HwPreference, Pixel, frame::layout_of};
    use splice_render::Output;
    let device = std::env::var("SPLICE_VAAPI_DEVICE").ok();
    let options = VideoOptions { hw: HwPreference::Api(HwApi::Vaapi, device), ..Default::default() };
    let mut dec = VideoDecoder::open(&args.file, &options)?;
    if dec.hw_status().active.is_none() {
        return Err(format!("VAAPI not available: {:?}", dec.hw_status()).into());
    }
    let gpu = Gpu::new(&GpuOptions { software: args.software_gpu, want_dmabuf: true })?;
    let mut conv = Converter::new(&gpu);
    let n = args.frames.as_deref().map(|s| s.parse::<u64>()).transpose()?.unwrap_or(120);
    let mut import_ms = Vec::new();
    let mut convert_ms = Vec::new();
    let mut decode_ms = Vec::new();
    let mut first_signal = None;
    let mut error = None;
    for i in 0..n {
        let t = Instant::now();
        let Some((frame, number, color)) = dec.next_dmabuf()? else { break };
        decode_ms.push(t.elapsed().as_secs_f64() * 1e3);
        let layout = match frame.sw_format {
            Pixel::NV12 => layout_of(Pixel::NV12),
            Pixel::P010LE => layout_of(Pixel::P010LE),
            other => return Err(format!("surface format {other:?}").into()),
        }
        .ok_or("layout")?;
        let t = Instant::now();
        let described = format!("{:?}", frame.planes);
        let (width, height) = (frame.width, frame.height);
        let mut imported = match splice_render::dmabuf::import(&gpu, frame) {
            Ok(p) => p,
            Err(e) => {
                error = Some(format!("{e} (planes {described})"));
                break;
            }
        };
        import_ms.push(t.elapsed().as_secs_f64() * 1e3);
        let t = Instant::now();
        let submission = conv.convert_textures(&gpu, &imported.textures(), &layout, &color, width, height)?;
        imported.used_by(submission);
        gpu.wait();
        convert_ms.push(t.elapsed().as_secs_f64() * 1e3);
        if i == 0 {
            first_signal = Some((number, conv.read_back(&gpu, Output::Signal)?.2));
        }
        // Dropping waits for the conversion, then releases the textures and the mapping.
        drop(imported);
    }
    // The copying path on the same frame, for comparison.
    let mut diff = None;
    if let Some((number, zero)) = &first_signal {
        let mut copy_dec = VideoDecoder::open(&args.file, &options)?;
        let f = copy_dec.seek_frame(*number)?;
        conv.convert(&gpu, &f, true)?;
        let copied = conv.read_back(&gpu, Output::Signal)?.2;
        diff = Some(zero.iter().zip(&copied).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max));
    }
    let json = serde_json::json!({
        "file": args.file.file_name().map(|f| f.to_string_lossy().into_owned()),
        "gpu": gpu.summary,
        "frames": import_ms.len(),
        "error": error,
        "decode_map_ms": summarize(&decode_ms),
        "import_ms": summarize(&import_ms),
        "convert_ms": summarize(&convert_ms),
        "max_difference_vs_copy_path": diff,
    });
    let text = serde_json::to_string_pretty(&json)?;
    if let Some(path) = &args.stats_json {
        std::fs::write(path, &text)?;
    }
    println!("{text}");
    Ok(())
}

#[cfg(not(all(target_os = "linux", feature = "zero-copy")))]
fn zero_copy(_args: &Args) -> Result<(), Box<dyn std::error::Error>> {
    Err("--zero-copy imports VAAPI DMA-BUFs: Linux only, built with --features zero-copy".into())
}
