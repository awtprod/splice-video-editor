//! `--bench <file> [--second <file>]`: playback scenarios through the whole engine (decoder
//! pool, read-ahead, frame cache, upload ring, compositor, off-screen present), printed as a
//! table and written as JSON with `--stats-json`.
//!
//! Scenarios (`--scenarios single,dissolve,scrub,reverse,multicam`, default all):
//!
//! * **single**: one stream at the source rate (or `--fps`) into a 1080p output.
//! * **dissolve**: two streams (`--second`, else the same file from another point) cross-fading.
//! * **scrub**: random seeks, `--seeks-per-second` (default 8) for the run.
//! * **reverse**: one stream played backwards at the source rate.
//! * **multicam**: four streams (the file, and `--second`, from four points) in a 2×2 grid.
//!
//! Each runs in real time for `--seconds` (default 10) of output: per output slot the due
//! frames are taken from the read-ahead queues, uploaded (the next slot's frames are uploaded
//! while the GPU composites this one), composited and encoded for the surface off-screen, and
//! the slot counts as dropped if any stream's frame was not ready, or the CPU (this slot and
//! the next slot's uploads) or the GPU (composite and present) had not finished before the slot
//! ended; each cause is counted separately. Stage costs are then measured on their own, waited: upload,
//! composite (of the scenario's layers) and present.
//!
//! Reported per scenario: decode / upload / composite / present ms per frame, frames shown
//! and dropped, peak and final RSS, allocations per frame (Rust allocator: all sizes, and
//! picture-sized ones of 1 MiB or more; plus new pooled picture buffers, staging buffers and
//! textures), distinct decoder picture buffers seen, frame-cache hit rate, and the load average.
//!
//! `--bench-open <file>`: opening time without and with the index cache. `--soak SECONDS`:
//! loops single-stream playback for that long, sampling RSS every 10 s.

use std::collections::{HashSet, VecDeque};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::Serialize;
use splice_media::{DecoderPool, Direction, FrameCache, IndexCache, PoolConfig, ReadAhead, VideoFrame, VideoOptions};
use splice_render::{Affine, Compositor, Gpu, GpuFrame, GpuOptions, GpuTimer, Layer, Linearize, Presenter, Uploader};

use crate::Args;
use crate::alloc_count::{self, Allocs};
use crate::stats::{Summary, load_average, peak_rss_mib, rss_mib, summarize};

const OUT_W: u32 = 1920;
const OUT_H: u32 = 1080;

/// One stream of a scenario.
struct Stream {
    ra: ReadAhead,
    frames: u64,
    rate: f64,
    width: u32,
    height: u32,
    start: u64,
    direction: Direction,
    generation: u64,
    /// The frame on screen (repeated when the next one is late).
    current: Option<GpuFrame>,
    /// Uploaded ahead for the next slot.
    prepared: Option<GpuFrame>,
}

impl Stream {
    fn due(&self, slot: u64) -> u64 {
        match self.direction {
            Direction::Forward => (self.start + slot) % self.frames,
            Direction::Reverse => self.start - (slot % (self.start + 1)),
        }
    }
}

struct Engine {
    gpu: Gpu,
    pool: Arc<DecoderPool>,
    cache: Arc<FrameCache>,
    up: Uploader,
    comp: Compositor,
    present: Presenter,
    target: splice_render::wgpu::Texture,
    buffers: HashSet<usize>,
    /// Uploads that failed (each also logged), and the last error.
    upload_failures: u64,
    upload_error: Option<String>,
}

impl Engine {
    fn new(args: &Args, streams: usize) -> Result<Engine, Box<dyn std::error::Error>> {
        let gpu = Gpu::new(&GpuOptions { software: args.software_gpu, timestamps: true, ..Default::default() })?;
        let index_cache = IndexCache::default_location().map(|d| Arc::new(IndexCache::new(d)));
        let options =
            VideoOptions { hw: args.hw.clone(), index_cache, thread_kind: args.thread_kind, ..Default::default() };
        let cores = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
        let pool = DecoderPool::new(PoolConfig { max_open: 16, thread_budget: cores, streams, options });
        let cache = FrameCache::new(args.cache_mib.unwrap_or(1024) << 20);
        let mut comp = Compositor::new(&gpu);
        comp.settings.linearize = Linearize::Display;
        let target = Compositor::target(&gpu, OUT_W, OUT_H)?;
        let present = Presenter::offscreen(&gpu, OUT_W, OUT_H)?;
        Ok(Engine {
            gpu,
            pool,
            cache,
            up: Uploader::new(),
            comp,
            present,
            target,
            buffers: HashSet::new(),
            upload_failures: 0,
            upload_error: None,
        })
    }

    fn stream(
        &self,
        path: &Path,
        start_fraction: f64,
        direction: Direction,
        depth: usize,
    ) -> Result<Stream, Box<dyn std::error::Error>> {
        let dec = self.pool.checkout(path)?;
        let info = dec.info().clone();
        let frames = info.frame_count as u64;
        let start = ((frames as f64 * start_fraction) as u64).min(frames.saturating_sub(1));
        let ra = ReadAhead::for_decoder(dec, self.cache.clone(), depth)?;
        Ok(Stream {
            ra,
            frames,
            rate: info.frame_rate.map_or(24.0, |r| r.to_f64()),
            width: info.width,
            height: info.height,
            start,
            direction,
            generation: 0,
            current: None,
            prepared: None,
        })
    }

    fn upload(&mut self, f: &VideoFrame, upload_ms: &mut Vec<f64>) -> Option<GpuFrame> {
        if let Some(id) = f.cpu().and_then(|p| p.buffer_id()) {
            self.buffers.insert(id);
        }
        let t = Instant::now();
        match self.up.upload(&self.gpu, f) {
            Ok(g) => {
                upload_ms.push(t.elapsed().as_secs_f64() * 1e3);
                Some(g)
            }
            Err(e) => {
                log::warn!("upload: {e}");
                self.upload_failures += 1;
                self.upload_error = Some(format!("upload of frame {}: {e}", f.frame_number));
                None
            }
        }
    }
}

type LayoutFn<'a> = dyn Fn(u64, &[Stream]) -> Vec<(usize, Affine, f32)> + 'a;

#[derive(Serialize, Default)]
struct Report {
    scenario: String,
    files: Vec<String>,
    sources: Vec<String>,
    target_fps: f64,
    slots: u64,
    shown: u64,
    dropped: u64,
    /// Why slots were dropped: a stream's frame was not decoded in time; the CPU was still
    /// uploading the next slot's frames when the slot ended; the GPU finished the composite and
    /// present after the slot ended; or the slot was skipped after a stall. Then the first few
    /// dropped slots.
    dropped_not_ready: u64,
    dropped_late_cpu: u64,
    dropped_late_gpu: u64,
    dropped_skipped: u64,
    dropped_slots: Vec<u64>,
    /// Frames that could not be uploaded (their slots are dropped, counted as not ready).
    upload_failures: u64,
    /// The untimed preparation before playback: the queue pre-roll (400 ms), the first
    /// upload and composite (pipelines, textures, staging buffers).
    warm_up_ms: f64,
    late_frames: u64,
    slot_ms: Summary,
    decode_ms: f64,
    upload_cpu_ms: Summary,
    upload_waited_ms: Summary,
    composite_ms: Summary,
    present_ms: Summary,
    /// Composite and present times are GPU timestamps (else waited wall time).
    gpu_timestamps: bool,
    peak_rss_mib: Option<f64>,
    rss_mib: Option<f64>,
    allocs: Allocs,
    allocs_per_frame: f64,
    large_allocs_per_frame: f64,
    pooled_picture_allocations: u64,
    staging_buffers_created: u64,
    textures_created: u64,
    decoder_picture_buffers: usize,
    cache_hit_rate: f64,
    cache_mib: f64,
    seeks: Option<serde_json::Value>,
    load_average: Option<String>,
    gpu: String,
    errors: Vec<String>,
}

fn file_name(p: &Path) -> String {
    p.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default()
}

/// Runs `streams` in real time at `fps` for `slots` output slots; `layout` places them.
fn realtime(
    e: &mut Engine,
    name: &str,
    streams: &mut [Stream],
    fps: f64,
    slots: u64,
    layout: &LayoutFn<'_>,
) -> Result<Report, Box<dyn std::error::Error>> {
    for s in streams.iter_mut() {
        s.generation = s.ra.play(s.start, s.direction, 1);
    }
    // Let the queues fill as a player would before starting, and prepare as a player does when
    // a clip is loaded: the first frames go up and are composited once, untimed, which
    // compiles the pipelines for their pixel layouts and allocates the textures and staging
    // buffers. (Without this the first two or three slots miss their deadline.)
    let warm = Instant::now();
    std::thread::sleep(Duration::from_millis(400));
    let mut warm_upload = Vec::new();
    for st in streams.iter_mut() {
        let n = st.due(0);
        if let Some(f) = st.ra.wait(st.generation, n, Duration::from_secs(10)) {
            st.prepared = e.upload(&f, &mut warm_upload);
        }
    }
    {
        let placed = layout(0, streams);
        let layers: Vec<Layer<'_>> = placed
            .iter()
            .filter_map(|&(i, t, opacity)| streams[i].prepared.as_ref().map(|g| Layer { opacity, ..Layer::new(g, t) }))
            .collect();
        e.comp.compose(&e.gpu, &e.target, &layers)?;
        e.present.present_offscreen(&e.gpu, &e.target)?;
        e.gpu.wait();
    }
    let warm_up_ms = warm.elapsed().as_secs_f64() * 1e3;
    let cache0 = e.cache.stats();
    let up0 = e.up.counters();
    let pic0 = splice_media::picture_allocations();
    let alloc0 = alloc_count::snapshot();
    let failures0 = e.upload_failures;
    let start = Instant::now();
    let slot_time = |slot: u64| start + Duration::from_secs_f64(slot as f64 / fps);
    let (mut shown, mut dropped, mut late) = (0u64, 0u64, 0u64);
    let (mut not_ready, mut late_cpu, mut late_gpu, mut dropped_slots) = (0u64, 0u64, 0u64, Vec::new());
    let mut slot_ms = Vec::new();
    let mut upload_ms = Vec::new();
    let mut next_slot = 0u64;
    let mut skipped_slots = 0u64;
    while next_slot < slots {
        // The slot due now: when behind (a stall), skip to it as a player does; the slots
        // skipped are dropped frames.
        let slot = ((start.elapsed().as_secs_f64() * fps) as u64).max(next_slot);
        if slot >= slots {
            skipped_slots += slots - next_slot;
            break;
        }
        skipped_slots += slot - next_slot;
        next_slot = slot + 1;
        let due = slot_time(slot);
        let now = Instant::now();
        if now < due {
            std::thread::sleep(due - now);
        }
        let deadline = slot_time(slot + 1);
        let mut all_ready = true;
        for st in streams.iter_mut() {
            let n = st.due(slot);
            let frame = match st.prepared.take() {
                Some(g) if g.frame_number == n => Some(g),
                _ => {
                    let (f, skipped) = st.ra.take_due(st.generation, n, st.direction);
                    late += skipped;
                    match f {
                        Some(f) if f.frame_number == n => e.upload(&f, &mut upload_ms),
                        Some(f) => {
                            // An older due frame: show it, but this slot missed its frame.
                            all_ready = false;
                            e.upload(&f, &mut upload_ms)
                        }
                        None => None,
                    }
                }
            };
            match frame {
                Some(g) => st.current = Some(g),
                None => all_ready = false,
            }
        }
        let placed = layout(slot, streams);
        let layers: Vec<Layer<'_>> = placed
            .iter()
            .filter_map(|&(i, t, opacity)| streams[i].current.as_ref().map(|g| Layer { opacity, ..Layer::new(g, t) }))
            .collect();
        e.comp.compose(&e.gpu, &e.target, &layers)?;
        let submission = e.present.present_offscreen(&e.gpu, &e.target)?;
        drop(layers);
        // Upload the next slot's frames while the GPU works on this one.
        for st in streams.iter_mut() {
            let n = st.due(slot + 1);
            if let Some(f) = st.ra.take(st.generation, n) {
                st.prepared = e.upload(&f, &mut upload_ms);
            }
        }
        let cpu_done = Instant::now();
        e.gpu
            .device
            .poll(splice_render::wgpu::PollType::Wait { submission_index: Some(submission), timeout: None })
            .map_err(|err| format!("waiting for slot {slot}: {err}"))?;
        // `done` is when both the CPU (this slot and the next slot's uploads) and the GPU have
        // finished; a late slot is the CPU's if its work alone overran the deadline.
        let done = Instant::now();
        slot_ms.push((done - due).as_secs_f64() * 1e3);
        if all_ready && done <= deadline {
            shown += 1;
        } else {
            dropped += 1;
            if !all_ready {
                not_ready += 1;
            } else if cpu_done > deadline {
                late_cpu += 1;
            } else {
                late_gpu += 1;
            }
            if dropped_slots.len() < 16 {
                dropped_slots.push(slot);
            }
        }
    }
    dropped += skipped_slots;
    let frames = slots.max(1) as f64 * streams.len() as f64;
    let allocs = alloc_count::snapshot() - alloc0;
    let cache = e.cache.stats();
    let up = e.up.counters();
    let (hits, misses) = (cache.hits - cache0.hits, cache.misses - cache0.misses);
    let decode: Vec<_> = streams.iter().map(|s| s.ra.stats()).collect();
    let decoded: u64 = decode.iter().map(|d| d.decoded).sum();
    let decode_ms: f64 = decode.iter().map(|d| d.decode_ms).sum::<f64>() / decoded.max(1) as f64;
    let mut errors: Vec<String> = streams.iter().filter_map(|s| s.ra.last_error()).collect();
    let upload_failures = e.upload_failures - failures0;
    if upload_failures > 0 {
        errors.extend(e.upload_error.clone());
    }
    for s in streams.iter_mut() {
        s.ra.pause();
        s.prepared = None;
    }
    Ok(Report {
        scenario: name.into(),
        target_fps: fps,
        slots,
        shown,
        dropped,
        dropped_not_ready: not_ready,
        dropped_late_cpu: late_cpu,
        dropped_late_gpu: late_gpu,
        dropped_skipped: skipped_slots,
        dropped_slots,
        upload_failures,
        warm_up_ms,
        late_frames: late,
        slot_ms: summarize(&slot_ms),
        decode_ms,
        upload_cpu_ms: summarize(&upload_ms),
        peak_rss_mib: peak_rss_mib(),
        rss_mib: rss_mib(),
        allocs,
        allocs_per_frame: allocs.count as f64 / frames,
        large_allocs_per_frame: allocs.large as f64 / frames,
        pooled_picture_allocations: splice_media::picture_allocations() - pic0,
        staging_buffers_created: up.staging_buffers_created - up0.staging_buffers_created,
        textures_created: up.textures_created - up0.textures_created,
        decoder_picture_buffers: e.buffers.len(),
        cache_hit_rate: if hits + misses == 0 { 0.0 } else { hits as f64 / (hits + misses) as f64 },
        cache_mib: cache.bytes as f64 / (1 << 20) as f64,
        load_average: load_average(),
        gpu: e.gpu.summary.name.clone(),
        errors,
        ..Default::default()
    })
}

/// Stage costs on their own, waited: upload, composite of the scenario's layers, present.
fn stage_costs(
    e: &mut Engine,
    streams: &mut [Stream],
    layout: &LayoutFn<'_>,
    report: &mut Report,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut frames = Vec::new();
    for s in streams.iter_mut() {
        let n = s.due(0);
        let g = s.ra.seek(n);
        frames.push(s.ra.wait(g, n, Duration::from_secs(30)).ok_or("stage costs: no frame")?);
    }
    let (mut up, mut comp, mut pres) = (Vec::new(), Vec::new(), Vec::new());
    let mut timer = GpuTimer::new(&e.gpu);
    for round in 0..12 {
        let t = Instant::now();
        let gpu_frames: Vec<GpuFrame> = frames.iter().map(|f| e.up.upload(&e.gpu, f)).collect::<Result<_, _>>()?;
        e.gpu.wait();
        if round > 2 {
            up.push(t.elapsed().as_secs_f64() * 1e3 / frames.len() as f64);
        }
        for (s, g) in streams.iter_mut().zip(gpu_frames) {
            s.current = Some(g);
        }
        let placed = layout(round, streams);
        let layers: Vec<Layer<'_>> = placed
            .iter()
            .filter_map(|&(i, t, o)| streams[i].current.as_ref().map(|g| Layer { opacity: o, ..Layer::new(g, t) }))
            .collect();
        // GPU time of the composite and the present from timestamps when the adapter has
        // them (waiting per stage on an iGPU adds submit latency and lets the clock drop);
        // otherwise wall time, waited.
        match timer.as_mut() {
            Some(tm) => {
                // Eight of each back to back between two timestamps: the sustained cost with
                // the GPU busy (a lone pass after an idle wait runs at a lowered clock).
                const RUN: usize = 8;
                tm.mark(&e.gpu)?;
                for _ in 0..RUN {
                    e.comp.compose(&e.gpu, &e.target, &layers)?;
                }
                tm.mark(&e.gpu)?;
                for _ in 0..RUN {
                    e.present.present_offscreen(&e.gpu, &e.target)?;
                }
                tm.mark(&e.gpu)?;
                let t = tm.read(&e.gpu)?;
                if round > 2 && t.len() == 3 {
                    comp.push((t[1] - t[0]) / RUN as f64);
                    pres.push((t[2] - t[1]) / RUN as f64);
                }
                drop(layers);
            }
            None => {
                let t = Instant::now();
                e.comp.compose(&e.gpu, &e.target, &layers)?;
                e.gpu.wait();
                if round > 2 {
                    comp.push(t.elapsed().as_secs_f64() * 1e3);
                }
                drop(layers);
                let t = Instant::now();
                e.present.present_offscreen(&e.gpu, &e.target)?;
                e.gpu.wait();
                if round > 2 {
                    pres.push(t.elapsed().as_secs_f64() * 1e3);
                }
            }
        }
    }
    report.gpu_timestamps = timer.is_some();
    report.upload_waited_ms = summarize(&up);
    report.composite_ms = summarize(&comp);
    report.present_ms = summarize(&pres);
    Ok(())
}

fn fit(s: &Stream) -> Affine {
    match &s.current {
        Some(g) => Affine::fit_frame(g, OUT_W, OUT_H),
        None => Affine::fit(s.width, s.height, 1.0, OUT_W, OUT_H),
    }
}

pub fn run(args: &Args) -> Result<(), Box<dyn std::error::Error>> {
    if args.zero_copy {
        return zero_copy(args);
    }
    if args.bench_open {
        return bench_open(args);
    }
    if let Some(seconds) = args.soak {
        return soak(args, seconds);
    }
    let second = args.second.clone().unwrap_or_else(|| args.file.clone());
    let scenarios: Vec<String> = args
        .scenarios
        .as_deref()
        .unwrap_or("single,dissolve,scrub,reverse,multicam")
        .split(',')
        .map(|s| s.trim().to_string())
        .collect();
    let seconds = args.seconds.unwrap_or(10.0);
    let mut reports = Vec::new();
    for name in &scenarios {
        let streams_n = if name == "multicam" {
            4
        } else if name == "dissolve" {
            2
        } else {
            1
        };
        let mut e = Engine::new(args, streams_n)?;
        let report = match name.as_str() {
            "single" | "reverse" => {
                let dir = if name == "reverse" { Direction::Reverse } else { Direction::Forward };
                let mut s = vec![e.stream(&args.file, if dir == Direction::Reverse { 0.95 } else { 0.0 }, dir, 8)?];
                let fps = args.fps.unwrap_or(s[0].rate);
                let slots = ((fps * seconds) as u64).min(s[0].frames.saturating_sub(1).max(1));
                let layout = |_: u64, st: &[Stream]| vec![(0usize, fit(&st[0]), 1.0f32)];
                let mut r = realtime(&mut e, name, &mut s, fps, slots, &layout)?;
                stage_costs(&mut e, &mut s, &layout, &mut r)?;
                r.files = vec![file_name(&args.file)];
                r
            }
            "dissolve" => {
                let mut s = vec![
                    e.stream(&args.file, 0.0, Direction::Forward, 8)?,
                    e.stream(&second, if second == args.file { 0.5 } else { 0.0 }, Direction::Forward, 8)?,
                ];
                let fps = args.fps.unwrap_or(s[0].rate);
                let slots = ((fps * seconds) as u64).min(s[0].frames.min(s[1].frames).saturating_sub(1).max(1) / 2 * 2);
                let layout = move |slot: u64, st: &[Stream]| {
                    let t = (slot as f32 / slots.max(1) as f32).clamp(0.0, 1.0);
                    vec![(0usize, fit(&st[0]), 1.0f32), (1usize, fit(&st[1]), t)]
                };
                let mut r = realtime(&mut e, name, &mut s, fps, slots, &layout)?;
                stage_costs(&mut e, &mut s, &layout, &mut r)?;
                r.files = vec![file_name(&args.file), file_name(&second)];
                r
            }
            "multicam" => {
                let paths = [&args.file, &second, &args.file, &second];
                let starts = [0.0, 0.1, 0.4, 0.5];
                let mut s = Vec::new();
                for (p, st) in paths.iter().zip(starts) {
                    s.push(e.stream(p, st, Direction::Forward, 8)?);
                }
                let fps = args.fps.unwrap_or(s[0].rate);
                let shortest = s.iter().map(|x| x.frames - x.start).min().unwrap_or(1);
                let slots = ((fps * seconds) as u64).min(shortest.saturating_sub(1).max(1));
                let layout = |_: u64, st: &[Stream]| {
                    (0..4)
                        .map(|i| {
                            let (x, y) = ((i % 2) as f64 * OUT_W as f64 / 2.0, (i / 2) as f64 * OUT_H as f64 / 2.0);
                            let t = Affine::fit_into(
                                st[i].width,
                                st[i].height,
                                1.0,
                                x,
                                y,
                                OUT_W as f64 / 2.0,
                                OUT_H as f64 / 2.0,
                            );
                            (i, t, 1.0f32)
                        })
                        .collect()
                };
                let mut r = realtime(&mut e, name, &mut s, fps, slots, &layout)?;
                stage_costs(&mut e, &mut s, &layout, &mut r)?;
                r.files = paths.iter().map(|p| file_name(p)).collect();
                r
            }
            "scrub" => scrub(&mut e, args, seconds)?,
            other => return Err(format!("unknown scenario {other}").into()),
        };
        print_row(&report, reports.is_empty());
        reports.push(report);
    }
    let json = serde_json::json!({ "scenarios": reports, "peak_rss_mib": peak_rss_mib() });
    if let Some(path) = &args.stats_json {
        std::fs::write(path, serde_json::to_string_pretty(&json)?)?;
    }
    Ok(())
}

fn print_row(r: &Report, header: bool) {
    if header {
        println!(
            "| scenario | fps | shown / slots | dropped (not ready / late CPU / late GPU / skipped) | decode ms | upload ms (cpu / waited) | composite ms | present ms | slot p95 ms | peak RSS MiB | allocs/frame (≥1 MiB) | new picture bufs | cache hit | load |"
        );
        println!("|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---|");
    }
    println!(
        "| {} | {:.3} | {} / {} | {} ({} / {} / {} / {}) | {:.2} | {:.2} / {:.2} | {:.2} | {:.2} | {:.1} | {:.0} | {:.1} ({:.2}) | {} pooled, {} staging, {} textures | {:.0}% | {} |",
        r.scenario,
        r.target_fps,
        r.shown,
        r.slots,
        r.dropped,
        r.dropped_not_ready,
        r.dropped_late_cpu,
        r.dropped_late_gpu,
        r.dropped_skipped,
        r.decode_ms,
        r.upload_cpu_ms.mean,
        r.upload_waited_ms.mean,
        r.composite_ms.mean,
        r.present_ms.mean,
        r.slot_ms.p95,
        r.peak_rss_mib.unwrap_or(0.0),
        r.allocs_per_frame,
        r.large_allocs_per_frame,
        r.pooled_picture_allocations,
        r.staging_buffers_created,
        r.textures_created,
        r.cache_hit_rate * 100.0,
        r.load_average.clone().unwrap_or_default()
    );
}

/// Random seeks at `--seeks-per-second` for the run: each seek's latency is from the request
/// to its frame composited and presented.
fn scrub(e: &mut Engine, args: &Args, seconds: f64) -> Result<Report, Box<dyn std::error::Error>> {
    let mut s = e.stream(&args.file, 0.0, Direction::Forward, 2)?;
    let rate = args.seeks_per_second.unwrap_or(8.0);
    let total = ((rate * seconds) as u64).max(1);
    let cache0 = e.cache.stats();
    let alloc0 = alloc_count::snapshot();
    let failures0 = e.upload_failures;
    let mut rng = 0x9E37_79B9_7F4A_7C15u64;
    let mut latency = Vec::new();
    let mut upload_ms = Vec::new();
    let (mut shown, mut late) = (0u64, 0u64);
    let start = Instant::now();
    let interval = Duration::from_secs_f64(1.0 / rate);
    for k in 0..total {
        let at = start + interval * k as u32;
        if Instant::now() < at {
            std::thread::sleep(at - Instant::now());
        }
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        let n = rng % s.frames;
        // Latency counts from when the seek was due, so falling behind schedule shows.
        let requested = at.min(Instant::now());
        let g = s.ra.seek(n);
        // A scrub position is useful until the next one arrives.
        let Some(f) = s.ra.wait(g, n, interval * 4) else {
            late += 1;
            continue;
        };
        if f.frame_number != n {
            return Err(format!("scrub: asked for {n}, got {}", f.frame_number).into());
        }
        // A frame that could not be uploaded was not shown: it counts as dropped.
        let Some(gf) = e.upload(&f, &mut upload_ms) else {
            late += 1;
            continue;
        };
        e.comp.compose(&e.gpu, &e.target, &[Layer::new(&gf, fit(&s))])?;
        let sub = e.present.present_offscreen(&e.gpu, &e.target)?;
        e.gpu
            .device
            .poll(splice_render::wgpu::PollType::Wait { submission_index: Some(sub), timeout: None })
            .map_err(|err| format!("waiting for scrub {k}: {err}"))?;
        let ms = requested.elapsed().as_secs_f64() * 1e3;
        latency.push(ms);
        if requested.elapsed() <= interval {
            shown += 1;
        } else {
            late += 1;
        }
        s.current = Some(gf);
    }
    let elapsed = start.elapsed().as_secs_f64();
    let allocs = alloc_count::snapshot() - alloc0;
    let cache = e.cache.stats();
    let (hits, misses) = (cache.hits - cache0.hits, cache.misses - cache0.misses);
    let decode = s.ra.stats();
    Ok(Report {
        scenario: "scrub".into(),
        files: vec![file_name(&args.file)],
        target_fps: rate,
        slots: total,
        shown,
        dropped: late,
        upload_failures: e.upload_failures - failures0,
        errors: e.upload_error.clone().filter(|_| e.upload_failures > failures0).into_iter().collect(),
        slot_ms: summarize(&latency),
        decode_ms: decode.decode_ms / decode.decoded.max(1) as f64,
        upload_cpu_ms: summarize(&upload_ms),
        peak_rss_mib: peak_rss_mib(),
        rss_mib: rss_mib(),
        allocs,
        allocs_per_frame: allocs.count as f64 / total as f64,
        large_allocs_per_frame: allocs.large as f64 / total as f64,
        cache_hit_rate: if hits + misses == 0 { 0.0 } else { hits as f64 / (hits + misses) as f64 },
        cache_mib: cache.bytes as f64 / (1 << 20) as f64,
        seeks: Some(serde_json::json!({
            "requested": total,
            "within_interval": shown,
            "achieved_per_second": latency.len() as f64 / elapsed,
            "latency_ms": summarize(&latency),
            "frames_decoded_per_seek": decode.decoded as f64 / total as f64,
        })),
        decoder_picture_buffers: e.buffers.len(),
        load_average: load_average(),
        gpu: e.gpu.summary.name.clone(),
        ..Default::default()
    })
}

/// Opening a file without and with the index cache (a scratch cache directory, cleared first).
fn bench_open(args: &Args) -> Result<(), Box<dyn std::error::Error>> {
    let dir = std::env::temp_dir().join(format!("splice-bench-index-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let cache = Arc::new(IndexCache::new(&dir));
    let options = VideoOptions { hw: args.hw.clone(), index_cache: Some(cache.clone()), ..Default::default() };
    let t = Instant::now();
    let first = splice_media::VideoDecoder::open(&args.file, &options)?;
    let cold = t.elapsed().as_secs_f64() * 1e3;
    let frames = first.info().frame_count;
    let source = first.index().source;
    drop(first);
    let mut warm = Vec::new();
    for _ in 0..5 {
        let t = Instant::now();
        let d = splice_media::VideoDecoder::open(&args.file, &options)?;
        warm.push(t.elapsed().as_secs_f64() * 1e3);
        assert!(d.index().cached);
    }
    let entry = std::fs::read_dir(&dir)?
        .filter_map(|e| e.ok())
        .map(|e| e.metadata().map(|m| m.len()).unwrap_or(0))
        .sum::<u64>();
    let json = serde_json::json!({
        "file": file_name(&args.file),
        "frames": frames,
        "index_source": source,
        "open_without_cache_ms": cold,
        "open_with_cache_ms": summarize(&warm),
        "cache_entry_bytes": entry,
        "load_average": load_average(),
    });
    println!("{}", serde_json::to_string_pretty(&json)?);
    if let Some(path) = &args.stats_json {
        std::fs::write(path, serde_json::to_string_pretty(&json)?)?;
    }
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

/// Loops single-stream playback for `seconds`, sampling RSS every 10 s.
fn soak(args: &Args, seconds: f64) -> Result<(), Box<dyn std::error::Error>> {
    let mut e = Engine::new(args, 1)?;
    let mut s = vec![e.stream(&args.file, 0.0, Direction::Forward, 8)?];
    let fps = args.fps.unwrap_or(s[0].rate);
    let started = Instant::now();
    let mut samples = Vec::new();
    let mut totals = (0u64, 0u64);
    let alloc0 = alloc_count::snapshot();
    let pic0 = splice_media::picture_allocations();
    let mut rounds = VecDeque::new();
    while started.elapsed().as_secs_f64() < seconds {
        let slots = ((fps * 10.0) as u64).min(s[0].frames.saturating_sub(1).max(1));
        let layout = |_: u64, st: &[Stream]| vec![(0usize, fit(&st[0]), 1.0f32)];
        // Each round plays the clip (up to 10 s of it) from the start again: a loop.
        s[0].start = 0;
        let r = realtime(&mut e, "soak", &mut s, fps, slots, &layout)?;
        totals.0 += r.shown;
        totals.1 += r.dropped;
        samples.push(serde_json::json!({
            "t": started.elapsed().as_secs_f64(),
            "rss_mib": rss_mib(),
            "dropped": r.dropped,
            "allocs_per_frame": r.allocs_per_frame,
        }));
        rounds.push_back(rss_mib().unwrap_or(0.0));
        eprintln!(
            "soak t={:.0}s rss {:.1} MiB dropped {}",
            started.elapsed().as_secs_f64(),
            rss_mib().unwrap_or(0.0),
            r.dropped
        );
    }
    let allocs = alloc_count::snapshot() - alloc0;
    let json = serde_json::json!({
        "file": file_name(&args.file),
        "seconds": started.elapsed().as_secs_f64(),
        "shown": totals.0,
        "dropped": totals.1,
        "samples": samples,
        "rss_first_mib": rounds.front(),
        "rss_last_mib": rounds.back(),
        "rss_max_mib": rounds.iter().cloned().fold(0.0, f64::max),
        "allocs_per_frame": allocs.count as f64 / (totals.0 + totals.1).max(1) as f64,
        "large_allocs": allocs.large,
        "pooled_picture_allocations": splice_media::picture_allocations() - pic0,
        "decoder_picture_buffers": e.buffers.len(),
        "upload_counters": e.up.counters(),
        "load_average": load_average(),
    });
    println!("{}", serde_json::to_string_pretty(&json)?);
    if let Some(path) = &args.stats_json {
        std::fs::write(path, serde_json::to_string_pretty(&json)?)?;
    }
    Ok(())
}

/// `--bench --zero-copy`: VAAPI frames kept as surfaces and imported as DMA-BUF plane textures
/// (no download, no upload), composited into 1080p, timed per frame, and the composite compared
/// with the copying path's on the same frames. Needs the off-by-default `zero-copy` feature.
#[cfg(all(target_os = "linux", feature = "zero-copy"))]
fn zero_copy(args: &Args) -> Result<(), Box<dyn std::error::Error>> {
    use splice_media::{HwApi, HwPreference, VideoDecoder};
    let device = std::env::var("SPLICE_VAAPI_DEVICE").ok();
    let options =
        VideoOptions { hw: HwPreference::Api(HwApi::Vaapi, device), hardware_frames: true, ..Default::default() };
    let mut dec = VideoDecoder::open(&args.file, &options)?;
    if dec.hw_status().active.is_none() {
        return Err(format!("VAAPI not available: {:?}", dec.hw_status()).into());
    }
    let gpu = Gpu::new(&GpuOptions { software: args.software_gpu, want_dmabuf: true, timestamps: true })?;
    let mut comp = Compositor::new(&gpu);
    comp.settings.linearize = Linearize::Display;
    let mut up = Uploader::new();
    let target = Compositor::target(&gpu, OUT_W, OUT_H)?;
    let copy_target = Compositor::target(&gpu, OUT_W, OUT_H)?;
    let n = args.frames.as_deref().map(|s| s.parse::<u64>()).transpose()?.unwrap_or(120);
    let (mut decode_ms, mut import_ms, mut composite_ms) = (Vec::new(), Vec::new(), Vec::new());
    let mut worst = 0f32;
    let mut compared = 0;
    let mut error = None;
    let mut held = VecDeque::new();
    for i in 0..n {
        let t = Instant::now();
        let Some(frame) = dec.next_frame()? else { break };
        decode_ms.push(t.elapsed().as_secs_f64() * 1e3);
        let t = Instant::now();
        // SAFETY: this benchmark is single-threaded: nothing else submits to the queue while a
        // frame is imported, composited or dropped (see `import_frame`'s contract).
        let g = match unsafe { splice_render::dmabuf::import_frame(&gpu, &frame) } {
            Ok(g) => g,
            Err(e) => {
                error = Some(e.to_string());
                break;
            }
        };
        import_ms.push(t.elapsed().as_secs_f64() * 1e3);
        let fit = Affine::fit(g.width, g.height, 1.0, OUT_W, OUT_H);
        let t = Instant::now();
        comp.compose(&gpu, &target, &[Layer::new(&g, fit)])?;
        gpu.wait();
        composite_ms.push(t.elapsed().as_secs_f64() * 1e3);
        // Every 16th frame: the copying path on the same frame must give the same picture.
        if i % 16 == 0 {
            let copied = up.upload(&gpu, &frame.to_cpu()?)?;
            comp.compose(&gpu, &copy_target, &[Layer::new(&copied, fit)])?;
            let a = splice_render::read_texture(&gpu, &target)?.2;
            let b = splice_render::read_texture(&gpu, &copy_target)?.2;
            worst = a.iter().zip(&b).map(|(x, y)| (x - y).abs()).fold(worst, f32::max);
            compared += 1;
        }
        // Hold a few, as a GPU frame cache would: their surfaces stay out of the decoder.
        held.push_back(g);
        if held.len() > 4 {
            held.pop_front();
        }
    }
    drop(held);
    let json = serde_json::json!({
        "file": file_name(&args.file),
        "gpu": gpu.summary,
        "frames": import_ms.len(),
        "error": error,
        "decode_ms": summarize(&decode_ms),
        "import_ms": summarize(&import_ms),
        "composite_1080_ms": summarize(&composite_ms),
        "frames_compared_with_copy_path": compared,
        "max_difference_vs_copy_path": worst,
        "load_average": load_average(),
    });
    println!(
        "zero-copy (VAAPI → DMA-BUF): {} frames, import {:.2} ms, composite 1080p {:.2} ms, max difference vs copy path {worst} over {compared} frames{}",
        import_ms.len(),
        summarize(&import_ms).mean,
        summarize(&composite_ms).mean,
        error.as_ref().map(|e| format!(" (stopped: {e})")).unwrap_or_default()
    );
    if let Some(path) = &args.stats_json {
        std::fs::write(path, serde_json::to_string_pretty(&json)?)?;
    }
    // A run that imported nothing, stopped on an error or never checked a frame against the
    // copying path has not measured zero-copy: fail, so scripts cannot read it as a pass.
    if let Some(e) = error {
        return Err(format!("zero-copy import failed: {e}").into());
    }
    if import_ms.is_empty() || compared == 0 {
        return Err(format!("zero-copy measured {} frames and compared {compared}", import_ms.len()).into());
    }
    Ok(())
}

/// Windows: D3D11VA surfaces are not imported into wgpu yet (see the README, "Zero-copy").
#[cfg(windows)]
fn zero_copy(_args: &Args) -> Result<(), Box<dyn std::error::Error>> {
    Err("zero-copy (D3D11VA → shared texture → DX12) is not implemented in this build; frames are downloaded \
         and uploaded (see native/README.md, \"Zero-copy\")"
        .into())
}

#[cfg(not(any(windows, all(target_os = "linux", feature = "zero-copy"))))]
fn zero_copy(_args: &Args) -> Result<(), Box<dyn std::error::Error>> {
    Err("--zero-copy imports VAAPI DMA-BUFs: Linux only, built with --features zero-copy".into())
}
