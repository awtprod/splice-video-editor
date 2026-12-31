//! `splice raw`: camera RAW without a project.
//!
//! ```text
//! splice raw probe <file>                                  what the file records, and its decoder (JSON)
//! splice raw develop <dng> <out.rgb48> [--settings JSON] [--format ID] [--defaults JSON] [--scale 1|2|4|8] [--cpu]
//!                                                          one frame developed (GPU unless --cpu) as 16-bit RGB, little-endian
//! splice raw meta <dng>                                    one frame's metadata, as the reference's parse_dng (JSON)
//! splice raw decoders                                      where each vendor decoder is (JSON)
//! splice raw check <braw> [--report FILE]                  a Blackmagic RAW clip with the installed library, tried in one go
//! splice raw bench <dng> [--frames N] [--scale 1|2|4|8]   a sequence's decode and debayer time per frame (GPU waited for)
//! ```

use std::path::Path;
use std::process::ExitCode;
use std::time::Instant;

use splice_engine::guard::Guard;
use splice_raw::develop::{Develop, Plane, Sensor};
use splice_raw::settings::{RawFormat, RawSettings, RawSettingsInput};
use splice_raw::{dng, vendor};

use crate::{Args, Fail, usage};

fn raw_err(e: splice_raw::Error) -> Fail {
    Fail(1, e.to_string())
}

fn json<T: serde::de::DeserializeOwned>(text: Option<&str>, what: &str) -> Result<Option<T>, Fail> {
    text.map(|t| serde_json::from_str(t).map_err(|e| usage(&format!("{what}: {e}")))).transpose()
}

fn settings(args: &Args) -> Result<RawSettings, Fail> {
    let format = match args.get("format") {
        Some(f) => RawFormat::from_id(f).ok_or_else(|| usage(&format!("unknown RAW format {f:?}")))?,
        None => RawFormat::Cinemadng,
    };
    let input: Option<RawSettingsInput> = json(args.get("settings"), "--settings")?;
    let defaults: Option<RawSettingsInput> = json(args.get("defaults"), "--defaults")?;
    RawSettings::normalize(input.as_ref(), format, defaults.as_ref()).map_err(raw_err)
}

fn scale(args: &Args) -> Result<u32, Fail> {
    match args.get("scale") {
        None => Ok(1),
        Some(s) => s.parse().ok().filter(|v| [1, 2, 4, 8].contains(v)).ok_or_else(|| usage("--scale is 1, 2, 4 or 8")),
    }
}

pub fn run(args: &Args) -> Result<ExitCode, Fail> {
    match args.positional.get(1).map(String::as_str) {
        Some("probe") => {
            let file = args.positional.get(2).ok_or_else(|| usage("raw probe needs a file"))?;
            let p = splice_raw::probe::probe(Path::new(file), None).map_err(raw_err)?;
            println!("{}", serde_json::to_string_pretty(&p).unwrap_or_default());
            Ok(ExitCode::SUCCESS)
        }
        Some("meta") => {
            // One frame's metadata in the shape of the reference's `parse_dng`.
            let file = args.positional.get(2).ok_or_else(|| usage("raw meta needs a DNG"))?;
            let (_, meta) = dng::read(Path::new(file)).map_err(raw_err)?;
            let mut v = serde_json::to_value(&meta).unwrap_or_default();
            let l = &meta.layout;
            if let Some(o) = v.as_object_mut() {
                o.insert(
                    "endian".into(),
                    if meta.endian == splice_raw::tiff::Endian::Little { "<" } else { ">" }.into(),
                );
                o.insert("stripOffsets".into(), serde_json::json!(l.strip_offsets));
                o.insert("stripByteCounts".into(), serde_json::json!(l.strip_byte_counts));
                o.insert("rowsPerStrip".into(), l.rows_per_strip.into());
                o.insert("tileWidth".into(), l.tile_width.into());
                o.insert("tileLength".into(), l.tile_length.into());
                o.insert("tileOffsets".into(), serde_json::json!(l.tile_offsets));
                o.insert("tileByteCounts".into(), serde_json::json!(l.tile_byte_counts));
            }
            println!("{v}");
            Ok(ExitCode::SUCCESS)
        }
        Some("decoders") => {
            let all: Vec<_> = vendor::BACKENDS.iter().map(|b| vendor::resolve(b.id)).collect();
            println!("{}", serde_json::to_string_pretty(&all).unwrap_or_default());
            Ok(ExitCode::SUCCESS)
        }
        Some("check") => check(args),
        Some("develop") => develop(args),
        Some("bench") => bench(args),
        _ => Err(usage("raw: probe, develop, decoders, check or bench")),
    }
}

/// Tries a clip with the library and says each result; the report names no path or file.
fn check(args: &Args) -> Result<ExitCode, Fail> {
    let file = args.positional.get(2).ok_or_else(|| usage("raw check needs a .braw file"))?;
    let to = match args.get("report") {
        Some(out) => {
            let mut guard = Guard::default();
            guard.protect(file.into(), "the RAW file it is about", true);
            Some(crate::writable(&guard, out)?)
        }
        None => None,
    };
    let mut lines = String::new();
    let good = splice_raw::bridge::check::run(Path::new(file), &mut |l| {
        println!("{l}");
        lines.push_str(l);
        lines.push('\n');
    });
    if let Some(to) = to {
        to.write(lines.as_bytes())?;
    }
    Ok(if good { ExitCode::SUCCESS } else { ExitCode::from(1) })
}

fn develop(args: &Args) -> Result<ExitCode, Fail> {
    let (Some(file), Some(out)) = (args.positional.get(2), args.positional.get(3)) else {
        return Err(usage("raw develop needs a DNG and an output file"));
    };
    let mut guard = Guard::default();
    guard.protect(file.into(), "the RAW file it is made from", true);
    let to = crate::writable(&guard, out)?;
    let s = settings(args)?;
    let (bytes, meta) = dng::read(Path::new(file)).map_err(raw_err)?;
    let name = Path::new(file).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let data = dng::bayer_plane(&bytes, &meta).map_err(raw_err)?;
    let plane = Plane { width: meta.width, height: meta.height, data };
    let d = Develop::new(&Sensor::from(&meta), &s, scale(args)?, &name).map_err(raw_err)?;
    let rgb = if args.flag("cpu") {
        d.develop_cpu(&plane).map_err(raw_err)?
    } else {
        let gpu = crate::gpu()?;
        let mut debayer = splice_render::Debayer::new(&gpu).map_err(|e| Fail(2, e.to_string()))?;
        let frame = debayer.develop(&gpu, &plane, &d, 0).map_err(|e| Fail(1, e.to_string()))?;
        splice_render::debayer::read_developed(&gpu, &frame).map_err(|e| Fail(1, e.to_string()))?
    };
    let bytes: Vec<u8> = rgb.iter().flat_map(|v| v.to_le_bytes()).collect();
    to.write(&bytes)?;
    if args.flag("json") {
        println!("{}", serde_json::json!({ "width": d.out_width, "height": d.out_height }));
    }
    Ok(ExitCode::SUCCESS)
}

/// Sequence playback cost, split: read + unpack (CPU, one thread, as each decode-ahead worker
/// does) and debayer (GPU, waited for).
fn bench(args: &Args) -> Result<ExitCode, Fail> {
    let file = args.positional.get(2).ok_or_else(|| usage("raw bench needs a DNG"))?;
    let frames = args.get("frames").map_or(Ok(48), |f| f.parse().map_err(|_| usage("--frames N")))?;
    if frames == 0usize {
        return Err(usage("--frames is at least 1"));
    }
    let step = scale(args)?;
    let seq = splice_raw::Sequence::detect(Path::new(file)).map_err(raw_err)?;
    let s = settings(args)?;
    let gpu = crate::gpu()?;
    let mut debayer = splice_render::Debayer::new(&gpu).map_err(|e| Fail(2, e.to_string()))?;
    let (mut read_ms, mut unpack_ms, mut debayer_ms) = (Vec::new(), Vec::new(), Vec::new());
    let started = Instant::now();
    let mut size = (0, 0);
    for i in 0..frames {
        let path = &seq.frames[i % seq.frames.len()];
        let t0 = Instant::now();
        // The same bounded read as playback (`dng::read` parses too; timed apart below).
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let bytes = dng::read_bounded(path, dng::MAX_DNG_BYTES)
            .map_err(raw_err)?
            .map_err(|n| Fail(1, format!("{name} is not a valid CinemaDNG file (size {n} bytes)")))?;
        let t1 = Instant::now();
        let meta = dng::parse(&bytes, &name).map_err(raw_err)?;
        let data = dng::bayer_plane(&bytes, &meta).map_err(raw_err)?;
        let t2 = Instant::now();
        let plane = Plane { width: meta.width, height: meta.height, data };
        let d = Develop::new(&Sensor::from(&meta), &s, step, &name).map_err(raw_err)?;
        let frame = debayer.develop(&gpu, &plane, &d, i as u64).map_err(|e| Fail(1, e.to_string()))?;
        if let Some(sub) = &frame.written_by {
            gpu.wait_for(sub).map_err(|e| Fail(1, e.to_string()))?;
        }
        let t3 = Instant::now();
        size = (meta.width, meta.height);
        read_ms.push((t1 - t0).as_secs_f64() * 1e3);
        unpack_ms.push((t2 - t1).as_secs_f64() * 1e3);
        debayer_ms.push((t3 - t2).as_secs_f64() * 1e3);
    }
    let total = started.elapsed().as_secs_f64();
    let med = |v: &mut Vec<f64>| {
        v.sort_by(f64::total_cmp);
        v[v.len() / 2]
    };
    let report = serde_json::json!({
        "adapter": gpu.summary.name,
        "size": [size.0, size.1],
        "frames": frames,
        "scale": step,
        "readMsMedian": med(&mut read_ms),
        "unpackMsMedian": med(&mut unpack_ms),
        "debayerMsMedian": med(&mut debayer_ms),
        "serialFps": frames as f64 / total,
    });
    println!("{}", serde_json::to_string_pretty(&report).unwrap_or_default());
    Ok(ExitCode::SUCCESS)
}
