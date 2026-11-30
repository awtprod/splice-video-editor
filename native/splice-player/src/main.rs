//! `splice-player`: plays a media file through `splice-media` and `splice-render`, no proxies.
//!
//! ```text
//! splice-player <file> [--hw auto|vaapi|d3d11va|d3d12va|none] [--gpu software|hardware]
//!               [--exit-after FRAMES] [--stats-json PATH] [--no-audio] [--start FRAME]
//! splice-player --headless --frames 0,10,20-25 --out DIR <file> [--hw ...] [--gpu ...]
//! splice-player --bench <file> [--frames N] [--seeks N] [--fps 23.976] [--hw ...] [--gpu ...]
//! splice-player --info <file>
//! ```

mod audio_out;
mod bench;
mod breakdown;
mod headless;
mod stats;
mod window;

use std::path::PathBuf;

use splice_media::{HwApi, HwPreference};

#[derive(Clone, Debug)]
pub struct Args {
    pub file: PathBuf,
    pub hw: HwPreference,
    pub software_gpu: bool,
    pub headless: bool,
    pub bench: bool,
    pub breakdown: bool,
    pub info: bool,
    pub frames: Option<String>,
    pub out: Option<PathBuf>,
    pub exit_after: Option<u64>,
    pub stats_json: Option<PathBuf>,
    pub no_audio: bool,
    pub start: u64,
    pub fps: Option<f64>,
    pub seeks: usize,
    pub display_referred: bool,
    pub zero_copy: bool,
    pub playback_only: bool,
}

const USAGE: &str = "usage: splice-player <file> [--hw auto|vaapi|d3d11va|d3d12va|none] [--gpu software|hardware]
                     [--exit-after FRAMES] [--stats-json PATH] [--no-audio] [--start FRAME]
       splice-player --headless --frames 0,10,20-25 --out DIR <file>
       splice-player --bench <file> [--frames N] [--seeks N] [--fps 23.976] [--zero-copy]
       splice-player --info <file>
keys: space play/pause, left/right step a frame, J/K/L shuttle, home/end, click to seek, S stats";

fn parse() -> Result<Args, String> {
    let mut args = Args {
        file: PathBuf::new(),
        hw: HwPreference::Auto,
        software_gpu: false,
        headless: false,
        bench: false,
        breakdown: false,
        info: false,
        frames: None,
        out: None,
        exit_after: None,
        stats_json: None,
        no_audio: false,
        start: 0,
        fps: None,
        seeks: 50,
        display_referred: false,
        zero_copy: false,
        playback_only: false,
    };
    let mut it = std::env::args_os().skip(1);
    let mut file = None;
    while let Some(a) = it.next() {
        let s = a.to_string_lossy().into_owned();
        let mut value = |name: &str| -> Result<String, String> {
            it.next().map(|v| v.to_string_lossy().into_owned()).ok_or(format!("{name} needs a value"))
        };
        match s.as_str() {
            "--hw" => {
                args.hw = match value("--hw")?.as_str() {
                    "auto" => HwPreference::Auto,
                    "none" | "software" => HwPreference::Software,
                    "vaapi" => HwPreference::Api(HwApi::Vaapi, std::env::var("SPLICE_VAAPI_DEVICE").ok()),
                    "d3d11va" => HwPreference::Api(HwApi::D3d11va, None),
                    "d3d12va" => HwPreference::Api(HwApi::D3d12va, None),
                    other => return Err(format!("unknown --hw {other}")),
                }
            }
            "--gpu" => args.software_gpu = value("--gpu")? == "software",
            "--headless" => args.headless = true,
            "--bench" => args.bench = true,
            "--bench-breakdown" => args.breakdown = true,
            "--info" => args.info = true,
            "--frames" => args.frames = Some(value("--frames")?),
            "--out" => args.out = Some(PathBuf::from(value("--out")?)),
            "--exit-after" => args.exit_after = Some(value("--exit-after")?.parse().map_err(|e| format!("{e}"))?),
            "--stats-json" => args.stats_json = Some(PathBuf::from(value("--stats-json")?)),
            "--no-audio" => args.no_audio = true,
            "--start" => args.start = value("--start")?.parse().map_err(|e| format!("{e}"))?,
            "--fps" => args.fps = Some(value("--fps")?.parse().map_err(|e| format!("{e}"))?),
            "--seeks" => args.seeks = value("--seeks")?.parse().map_err(|e| format!("{e}"))?,
            "--display-referred" => args.display_referred = true,
            "--zero-copy" => args.zero_copy = true,
            "--playback-only" => args.playback_only = true,
            "-h" | "--help" => return Err(USAGE.into()),
            _ if s.starts_with("--") => return Err(format!("unknown option {s}\n{USAGE}")),
            _ => file = Some(PathBuf::from(a)),
        }
    }
    args.file = file.ok_or_else(|| USAGE.to_string())?;
    Ok(args)
}

/// Parses "0,10,20-25" into frame numbers.
pub fn parse_frame_list(s: &str) -> Result<Vec<u64>, String> {
    let mut out = Vec::new();
    for part in s.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        if let Some((a, b)) = part.split_once('-') {
            let (a, b): (u64, u64) =
                (a.parse().map_err(|_| part.to_string())?, b.parse().map_err(|_| part.to_string())?);
            if b < a {
                return Err(format!("empty range {part}"));
            }
            out.extend(a..=b);
        } else {
            out.push(part.parse().map_err(|_| format!("bad frame number {part}"))?);
        }
    }
    Ok(out)
}

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn")).init();
    splice_media::init();
    let args = match parse() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(2);
        }
    };
    let result = if args.info {
        info(&args)
    } else if args.headless {
        headless::run(&args)
    } else if args.breakdown {
        breakdown::run(&args)
    } else if args.bench {
        bench::run(&args)
    } else {
        window::run(args)
    };
    if let Err(e) = result {
        eprintln!("splice-player: {e}");
        std::process::exit(1);
    }
}

fn info(args: &Args) -> Result<(), Box<dyn std::error::Error>> {
    let dec = splice_media::VideoDecoder::open(
        &args.file,
        &splice_media::VideoOptions { hw: args.hw.clone(), ..Default::default() },
    )?;
    let audio = splice_media::AudioDecoder::open(&args.file, Some(dec.info().start)).ok();
    let ffmpeg = splice_media::library_info();
    let json = serde_json::json!({
        "video": dec.info(),
        "hardware": dec.hw_status(),
        "audio": audio.as_ref().map(|a| a.info()),
        "index_seconds": dec.index().build_time.as_secs_f64(),
        "numbering": dec.index().numbering,
        "ffmpeg": ffmpeg,
        "ffmpeg_lgpl_violations": ffmpeg.lgpl_violations(),
    });
    println!("{}", serde_json::to_string_pretty(&json)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn frame_lists() {
        assert_eq!(super::parse_frame_list("0, 3,5-7").unwrap(), vec![0, 3, 5, 6, 7]);
        assert!(super::parse_frame_list("4-2").is_err());
        assert!(super::parse_frame_list("x").is_err());
    }
}
