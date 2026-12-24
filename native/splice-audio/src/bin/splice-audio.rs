//! `splice-audio`: render, measure and play Splice sequences' sound from the command line.
//!
//! ```text
//! splice-audio render PROJECT OUT [--options JSON] [--report FILE] [--media-root DIR]
//!     PROJECT: a reference `.splice.json` (float seconds) or a native project (schemaVersion).
//!     OUT: a WAV (codec wav), a directory (codec stems) or a JSON file (codec loudness).
//!     --options: the reference's export options: codec, limiter, limiterCeiling, normalize,
//!       normalizeMode, audioLayout, range {start, end}, isoTracks, audioCodec.
//! splice-audio measure FILE.wav           BS.1770 measurements as JSON
//! splice-audio devices                    output devices of every audio host, as JSON
//! splice-audio play PROJECT [--device NAME] [--seconds N] [--from SECONDS] [--rate R]
//!                   [--layout stereo|5.1] [--media-root DIR] [--null]
//! ```
//!
//! Media files: a media item's `path` when it exists; else `src` under the media root
//! (`/media/<relative>` → `<root>/<relative>`; root from `--media-root`, else
//! `$SPLICE_DATA_DIR/media`); else `src` itself when it is a file.

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

use serde_json::{Value, json};
use splice_audio::Error;
use splice_audio::render::{self, ExportOptions};
use splice_audio::source::{MediaProvider, SourceProvider};
use splice_model::Project;
use splice_model::schema::Media;

fn arg(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned()
}

/// Fills what a reference project leaves to the renderer's probe: a media item's `name`,
/// `type` and `duration` (from the file), recursively into nested sequences.
fn fill_media(project: &mut Value, resolve: &dyn Fn(&Media) -> Option<PathBuf>) {
    // Clips the renderer is handed may have no ids. Its renderer also takes sound clips on
    // picture track numbers (the editor never makes them); splice-model refuses those, so they
    // move to spare sound tracks (-501 and on), their mixer settings with them.
    let mut moved = Vec::new();
    if let Some(clips) = project.get_mut("clips").and_then(Value::as_array_mut) {
        for (i, c) in clips.iter_mut().enumerate() {
            if let Some(o) = c.as_object_mut() {
                o.entry("id").or_insert_with(|| json!(format!("clip-{i}")));
                o.entry("in").or_insert(json!(0));
                o.entry("track").or_insert(json!(-1));
                let track = o.get("track").and_then(Value::as_i64).unwrap_or(-1);
                if o.get("type").and_then(Value::as_str) == Some("audio") && track > 0 {
                    o.insert("track".into(), json!(-(500 + track)));
                    moved.push(track);
                }
            }
        }
    }
    if let Some(mix) = project.get_mut("trackMix").and_then(Value::as_object_mut) {
        for t in moved {
            if let Some(settings) = mix.get(&t.to_string()).cloned() {
                mix.entry(format!("{}", -(500 + t))).or_insert(settings);
            }
        }
    }
    let Some(media) = project.get_mut("media").and_then(Value::as_array_mut) else { return };
    for m in media.iter_mut() {
        let mut nested_end = None;
        if let Some(nested) = m.get_mut("nestedProject") {
            fill_media(nested, resolve);
            nested.as_object_mut().map(|o| o.entry("name").or_insert(json!("Nested")));
            nested_end = nested.get("clips").and_then(Value::as_array).map(|clips| {
                clips
                    .iter()
                    .map(|c| {
                        c.get("start").and_then(Value::as_f64).unwrap_or(0.0)
                            + c.get("duration").and_then(Value::as_f64).unwrap_or(0.0)
                    })
                    .fold(0.0, f64::max)
            });
        }
        let Some(obj) = m.as_object_mut() else { continue };
        obj.entry("src").or_insert(json!(""));
        if let Some(end) = nested_end {
            obj.entry("type").or_insert(json!("video"));
            obj.entry("duration").or_insert(json!(end));
        }
        let src = obj.get("src").and_then(Value::as_str).unwrap_or("").to_string();
        if !obj.contains_key("name") {
            let name = src.rsplit('/').next().unwrap_or("media").to_string();
            obj.insert("name".into(), json!(name));
        }
        if obj.contains_key("type") && obj.contains_key("duration") {
            continue;
        }
        let probe = Media {
            id: obj.get("id").and_then(Value::as_str).unwrap_or("").into(),
            name: String::new(),
            src: src.clone(),
            kind: splice_model::schema::MediaKind::Audio,
            duration: splice_model::Time::ZERO,
            still: None,
            offline: None,
            audio_channels: None,
            audio_streams: None,
            audio_stream: None,
            fps: None,
            raw: None,
            multicam: None,
            parent_media_id: None,
            subclip_in: None,
            subclip_out: None,
            subclip_limits: None,
            nested_project: None,
            nested_sequence: None,
            source_marks: None,
            source_audio_stream: None,
            color_matrix: None,
            adjustment: None,
            input_lut: None,
            input_color: None,
            native_generator: None,
            bin: None,
            color_label: None,
            path: obj.get("path").and_then(Value::as_str).map(str::to_string),
            thumb: None,
            original_src: None,
            extra: Default::default(),
        };
        let path = resolve(&probe);
        let video = path.as_ref().and_then(|p| {
            let options = splice_media::VideoOptions::default();
            splice_media::VideoDecoder::open(p, &options).ok()
        });
        let (kind, seconds) = match &video {
            Some(v) => {
                let info = v.info();
                let fps = info.frame_rate.map(|r| r.num as f64 / r.den as f64).unwrap_or(25.0);
                ("video", info.frame_count as f64 / fps.max(1.0))
            }
            // Sound files: the length is only used by edit checks, not by the mix.
            None => ("audio", 43200.0),
        };
        obj.entry("type").or_insert(json!(kind));
        obj.entry("duration").or_insert(json!(seconds));
    }
}

fn load_project(path: &Path, resolve: &dyn Fn(&Media) -> Option<PathBuf>) -> Result<Project, Error> {
    let text = std::fs::read_to_string(path)?;
    let mut value: Value =
        serde_json::from_str(&text).map_err(|e| Error::Invalid(format!("{}: {e}", path.display())))?;
    if value.get("schemaVersion").is_none() {
        fill_media(&mut value, resolve);
    }
    if value.get("schemaVersion").is_some() {
        splice_model::migrate::open_native(&text).map_err(|e| Error::Invalid(e.to_string()))
    } else {
        let options = splice_model::migrate::ImportOptions { validate: false, rate: None };
        splice_model::migrate::import_reference(&value, options)
            .map(|i| i.project)
            .map_err(|e| Error::Invalid(e.to_string()))
    }
}

fn resolver(media_root: Option<PathBuf>) -> impl Fn(&Media) -> Option<PathBuf> + Send + Sync + Clone + 'static {
    let root = media_root.or_else(|| std::env::var_os("SPLICE_DATA_DIR").map(|d| PathBuf::from(d).join("media")));
    move |m: &Media| {
        if let Some(p) = m.path.as_deref().map(PathBuf::from).filter(|p| p.is_file()) {
            return Some(p);
        }
        if let (Some(rest), Some(root)) = (m.src.strip_prefix("/media/"), root.as_ref()) {
            let p = root.join(rest);
            if p.is_file() {
                return Some(p);
            }
        }
        let p = PathBuf::from(&m.src);
        p.is_file().then_some(p)
    }
}

fn provider(media_root: Option<PathBuf>) -> Arc<dyn SourceProvider> {
    Arc::new(MediaProvider::new(resolver(media_root)))
}

fn write_json(path: &Path, v: &Value) -> Result<(), Error> {
    std::fs::write(path, serde_json::to_vec_pretty(v).map_err(|e| Error::Invalid(e.to_string()))?)?;
    Ok(())
}

fn render_cmd(args: &[String]) -> Result<(), Error> {
    let (Some(project), Some(out)) = (args.first(), args.get(1)) else {
        return Err(Error::Invalid("usage: splice-audio render PROJECT OUT [--options JSON] [--report FILE]".into()));
    };
    let root = arg(args, "--media-root").map(PathBuf::from);
    let project = load_project(Path::new(project), &resolver(root.clone()))?;
    let options: Value = match arg(args, "--options") {
        Some(s) => serde_json::from_str(&s).map_err(|e| Error::Invalid(format!("--options: {e}")))?,
        None => json!({}),
    };
    let opts = ExportOptions::from_reference(&options)?;
    let provider = provider(root);
    let codec = options.get("codec").and_then(Value::as_str).unwrap_or("wav");
    let isos = options.get("isoTracks").and_then(Value::as_bool).unwrap_or(false);
    if isos && codec != "stems" {
        return Err(Error::Invalid("Track isos are part of the stems export".into()));
    }
    let report = match codec {
        "wav" => render::export_wav(&project, provider, &opts, Path::new(out))?.report,
        "stems" => render::export_stems(&project, provider, &opts, Path::new(out), isos)?,
        "loudness" => {
            let r = render::analyze(&project, provider, &opts)?;
            write_json(Path::new(out), &r)?;
            r
        }
        other => {
            return Err(Error::Invalid(format!("Invalid codec for splice-audio: {other} (use wav, stems, loudness)")));
        }
    };
    if let Some(path) = arg(args, "--report") {
        write_json(Path::new(&path), &report)?;
    }
    Ok(())
}

fn measure_cmd(args: &[String]) -> Result<(), Error> {
    let Some(path) = args.first() else { return Err(Error::Invalid("usage: splice-audio measure FILE.wav".into())) };
    // Streamed a block at a time: a feature-length file is never in memory whole.
    let mut wav = splice_audio::wav::WavReader::open(Path::new(path))?;
    let m = splice_audio::loudness::measure(&mut wav, 0.0)?;
    let f = |v: f64| if v.is_finite() { json!(v) } else { Value::Null };
    println!(
        "{}",
        json!({"integratedLufs": f(m.integrated), "loudnessRangeLu": f(m.range), "truePeakDbtp": f(m.true_peak),
               "samplePeakDbfs": f(m.sample_peak), "maxMomentaryLufs": f(m.max_momentary), "maxShortTermLufs": f(m.max_short_term)})
    );
    Ok(())
}

fn play_cmd(args: &[String]) -> Result<(), Error> {
    use splice_audio::realtime::{CpalDevice, Device, Engine, EngineOptions, NullDevice};
    let Some(project) = args.first() else { return Err(Error::Invalid("usage: splice-audio play PROJECT".into())) };
    let root = arg(args, "--media-root").map(PathBuf::from);
    let project = load_project(Path::new(project), &resolver(root.clone()))?;
    let plan = Arc::new(splice_audio::Plan::new(&project, &Default::default())?);
    let layout = match arg(args, "--layout").as_deref() {
        Some("5.1") => splice_audio::Layout::Surround51,
        _ => splice_audio::Layout::Stereo,
    };
    let device: Box<dyn Device> = if args.iter().any(|a| a == "--null") {
        Box::new(NullDevice::new(48000, layout.channels().max(2), 512))
    } else {
        Box::new(CpalDevice::open(arg(args, "--device").as_deref(), None, None)?)
    };
    let number = |name: &str, default: f64, low: f64, high: f64| -> Result<f64, Error> {
        match arg(args, name) {
            None => Ok(default),
            Some(s) => s
                .parse::<f64>()
                .ok()
                .filter(|v| v.is_finite() && (low..=high).contains(v))
                .ok_or_else(|| Error::Invalid(format!("{name}: use a number from {low} to {high}"))),
        }
    };
    let seconds = number("--seconds", 5.0, 0.0, 86_400.0)?;
    // Within 24 hours either way of the timeline's start, as the model's timeline is.
    let from = number("--from", 0.0, -86_400.0, 86_400.0)?;
    let rate = number("--rate", 1.0, -16.0, 16.0)?;
    let engine = Engine::start(plan, provider(root), device, EngineOptions { layout, ..Default::default() })?;
    engine.seek((from * engine.rate() as f64) as i64);
    if rate == 1.0 {
        engine.play()
    } else {
        engine.set_rate(rate)
    }
    let t0 = std::time::Instant::now();
    while t0.elapsed().as_secs_f64() < seconds {
        std::thread::sleep(std::time::Duration::from_millis(250));
        let meters: Vec<String> = engine.meters().iter().map(|(p, r)| format!("{p:.3}/{r:.3}")).collect();
        eprintln!("clock {:8.3}s  meters {}  {:?}", engine.clock_seconds(), meters.join(" "), engine.stats());
        if engine.error().is_some() || engine.health() != splice_audio::realtime::Health::Ok {
            break;
        }
    }
    println!(
        "{}",
        json!({"device": engine.device_name(), "rate": engine.rate(), "stats": engine.stats(),
               "health": format!("{:?}", engine.health()), "error": engine.error()})
    );
    if let Some(e) = engine.error() {
        return Err(Error::Device(format!("playback stopped: {e}")));
    }
    match engine.health() {
        splice_audio::realtime::Health::DeviceLost => Err(Error::Device("the audio device went away".into())),
        splice_audio::realtime::Health::StreamError => Err(Error::Device("the audio device reported an error".into())),
        splice_audio::realtime::Health::Stalled => {
            Err(Error::Device("the audio device stopped asking for audio".into()))
        }
        splice_audio::realtime::Health::Ok => Ok(()),
    }
}

/// The DSP alone, for the reference's algorithm tests:
///
/// ```text
/// splice-audio dsp validate FX_JSON                  validates effect settings (error: exit 1)
/// splice-audio dsp eq-sections RATE FX_JSON          EQ sections [[b0, b1, b2, a1, a2], ...]
/// splice-audio dsp impulse RATE FRAMES FX_JSON       the effects' impulse response, f32 LE on stdout
/// splice-audio dsp stretch pitch|varispeed C0 C1 C2 COUNT IN.f32 OUT.f32
///     plays mono f32 LE IN along place(n) = C0 + C1·n + C2·n² (48 kHz) into COUNT frames
/// ```
fn dsp_cmd(args: &[String]) -> Result<(), Error> {
    use splice_audio::dsp::fx::{FxChain, FxSettings};
    let fx = |text: &str| -> Result<FxSettings, Error> {
        let value: Value =
            serde_json::from_str(text).map_err(|e| Error::Invalid(format!("Invalid audio effects: {e}")))?;
        let fx: splice_model::schema::AudioFx =
            serde_json::from_value(value).map_err(|e| Error::Invalid(format!("Invalid audio effects: {e}")))?;
        FxSettings::from_model(Some(&fx), false)
    };
    let usage = || Error::Invalid("usage: splice-audio dsp validate|eq-sections|impulse|stretch ...".into());
    let num = |s: Option<&String>| -> Result<f64, Error> {
        s.and_then(|v| v.parse::<f64>().ok()).filter(|v| v.is_finite()).ok_or_else(usage)
    };
    match args.first().map(String::as_str) {
        Some("validate") => {
            fx(args.get(1).ok_or_else(usage)?)?;
            Ok(())
        }
        Some("eq-sections") => {
            let rate = num(args.get(1))?;
            let sections: Vec<[f64; 5]> = fx(args.get(2).ok_or_else(usage)?)?
                .eq_sections(rate)
                .iter()
                .map(|c| [c.b0, c.b1, c.b2, c.a1, c.a2])
                .collect();
            println!("{}", json!(sections));
            Ok(())
        }
        Some("impulse") => {
            let rate = num(args.get(1))? as u32;
            let frames = num(args.get(2))? as usize;
            if rate == 0 || frames == 0 || frames > 1 << 24 {
                return Err(usage());
            }
            let mut chain = FxChain::new(fx(args.get(3).ok_or_else(usage)?)?, rate, 1, frames);
            let mut x = vec![0f32; frames];
            x[0] = 1.0;
            chain.process(&mut [&mut x[..]], frames);
            use std::io::Write;
            let bytes: Vec<u8> = x.iter().flat_map(|v| v.to_le_bytes()).collect();
            std::io::stdout().write_all(&bytes)?;
            Ok(())
        }
        Some("stretch") => {
            let varispeed = match args.get(1).map(String::as_str) {
                Some("pitch") => false,
                Some("varispeed") => true,
                _ => return Err(usage()),
            };
            let c = [num(args.get(2))?, num(args.get(3))?, num(args.get(4))?];
            let count = num(args.get(5))? as i64;
            let (input, output) = (args.get(6).ok_or_else(usage)?, args.get(7).ok_or_else(usage)?);
            let bytes = std::fs::read(input)?;
            let samples: Vec<f32> = bytes.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect();
            let mut src = Mono(samples);
            let mut st = splice_audio::dsp::stretch::Stretcher::polynomial(c, varispeed, count, 48000, 1);
            let mut out = Vec::with_capacity(count.max(0) as usize * 4);
            let (mut l, mut r) = (vec![0f32; 4800], vec![0f32; 4800]);
            let mut k = 0i64;
            while k < count {
                let m = ((count - k) as usize).min(4800);
                st.produce(&mut src, k, m, &mut l[..m], &mut r[..m])?;
                out.extend(l[..m].iter().flat_map(|v| v.to_le_bytes()));
                k += m as i64;
            }
            std::fs::write(output, out)?;
            Ok(())
        }
        _ => Err(usage()),
    }
}

/// A mono signal in memory as a stretch's input (silence outside it).
struct Mono(Vec<f32>);

impl splice_audio::dsp::stretch::StretchSource for Mono {
    fn channels(&self) -> usize {
        1
    }
    fn ensure(&mut self, _lo: i64, _hi: i64) -> Result<(), Error> {
        Ok(())
    }
    fn frame(&self, i: i64, _c: usize) -> f32 {
        usize::try_from(i).ok().and_then(|i| self.0.get(i)).copied().unwrap_or(0.0)
    }
}

fn main() -> ExitCode {
    env_logger_init();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("render") => render_cmd(&args[1..]),
        Some("measure") => measure_cmd(&args[1..]),
        Some("devices") => {
            println!("{}", serde_json::to_string_pretty(&splice_audio::realtime::devices()).unwrap_or_default());
            Ok(())
        }
        Some("play") => play_cmd(&args[1..]),
        Some("dsp") => dsp_cmd(&args[1..]),
        _ => Err(Error::Invalid("usage: splice-audio render|measure|devices|play ... (see the crate docs)".into())),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

fn env_logger_init() {
    // Warnings by default (a device or source problem), more with RUST_LOG.
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn")).init();
}
