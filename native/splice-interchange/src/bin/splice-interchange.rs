//! `splice-interchange`: timeline import, export and conversion from the command line, and the
//! JSON surface the reference application's interchange tests run against (`call`).
//!
//! ```text
//! splice-interchange import <timeline> [--out project.json] [--native] [--options JSON]
//! splice-interchange export <project.json> --out-dir DIR [--formats fcpxml,edl,otio,xmeml] [--options JSON]
//! splice-interchange convert <timeline> <out-file> [--format fcpxml|xmeml|edl|otio] [--options JSON]
//! splice-interchange call < request.json > response.json
//! ```
//!
//! Common flags: `--media-root DIR` (Splice's managed media folder), `--app-root DIR` (the folder
//! whose `assets/` holds bundled media), `--ffprobe PATH` (probes media lacking metadata; default
//! `ffprobe`), `--no-probe`.
//!
//! Exit status: 0 done, 1 refused (the message on stderr), 2 usage.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use serde_json::{Value, json};
use splice_interchange::api::{self, Content, Env};
use splice_interchange::cut::{self, Cut, CutOptions, ErrorKind, InterchangeError};
use splice_interchange::media::{self, Ffprobe, MediaRoots, NoProbe, Prober};
use splice_interchange::{budget, edl, fcpxml, model, otio, project, py, ratio, timecode, xmeml, xml};

struct Args {
    positional: Vec<String>,
    flags: Vec<(String, String)>,
    switches: Vec<String>,
}

const VALUED: [&str; 10] = [
    "--out",
    "--out-dir",
    "--options",
    "--formats",
    "--format",
    "--media-root",
    "--app-root",
    "--ffprobe",
    "--written",
    "--report",
];

fn parse_args(raw: Vec<String>) -> Result<Args, String> {
    let mut args = Args { positional: Vec::new(), flags: Vec::new(), switches: Vec::new() };
    let mut iter = raw.into_iter();
    while let Some(arg) = iter.next() {
        if VALUED.contains(&arg.as_str()) {
            let value = iter.next().ok_or_else(|| format!("{arg} needs a value"))?;
            args.flags.push((arg, value));
        } else if arg.starts_with("--") {
            args.switches.push(arg);
        } else {
            args.positional.push(arg);
        }
    }
    Ok(args)
}

impl Args {
    fn flag(&self, name: &str) -> Option<&str> {
        self.flags.iter().rev().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }
    fn switch(&self, name: &str) -> bool {
        self.switches.iter().any(|s| s == name)
    }
}

fn usage() -> ExitCode {
    eprintln!(
        "usage:\n  splice-interchange import <timeline> [--out project.json] [--native] [--options JSON]\n  \
         splice-interchange export <project.json> --out-dir DIR [--formats fcpxml,edl,otio,xmeml] [--options JSON]\n  \
         splice-interchange convert <timeline> <out-file> [--format fcpxml|xmeml|edl|otio] [--options JSON]\n  \
         splice-interchange call   (a JSON request on stdin)\n\
         common: --media-root DIR --app-root DIR --ffprobe PATH --no-probe"
    );
    ExitCode::from(2)
}

fn main() -> ExitCode {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    let Some(command) = raw.first().cloned() else { return usage() };
    let args = match parse_args(raw[1..].to_vec()) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            return usage();
        }
    };
    let roots = MediaRoots {
        media_root: args.flag("--media-root").map(PathBuf::from),
        app_root: args.flag("--app-root").map(PathBuf::from),
    };
    let ffprobe =
        Ffprobe { command: args.flag("--ffprobe").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("ffprobe")) };
    let prober: &dyn Prober = if args.switch("--no-probe") { &NoProbe } else { &ffprobe };
    let env = Env { roots: &roots, prober, written: args.flag("--written").map(str::to_string) };
    let result = match command.as_str() {
        "import" => import(&args, &env),
        "export" => export(&args, &env),
        "convert" => convert(&args, &env),
        "call" => call(&env),
        "-h" | "--help" | "help" => return usage(),
        _ => return usage(),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{message}");
            ExitCode::from(1)
        }
    }
}

fn options(args: &Args) -> Result<Value, String> {
    match args.flag("--options") {
        Some(text) => py::loads(text).map_err(|e| format!("--options is not JSON: {e}")),
        None => Ok(json!({})),
    }
}

/// A timeline file's bytes, refused before reading when it is larger than an import takes
/// (`api::MAX_IMPORT_BYTES`), and read through a bounded reader in case it grows meanwhile.
fn read_timeline(path: &Path) -> Result<Vec<u8>, String> {
    let limit = api::MAX_IMPORT_BYTES as u64;
    let too_large = || "The timeline file is larger than 30 MB".to_string();
    let file = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let size = file.metadata().map_err(|e| format!("{}: {e}", path.display()))?.len();
    if size > limit {
        return Err(too_large());
    }
    let mut data = Vec::with_capacity(size as usize);
    std::io::Read::read_to_end(&mut std::io::Read::take(file, limit + 1), &mut data)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    if data.len() as u64 > limit {
        return Err(too_large());
    }
    Ok(data)
}

fn read_text(path: &Path) -> Result<String, String> {
    let data = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    decode_upload(&data).ok_or_else(|| format!("{}: not UTF-8 or UTF-16 text", path.display()))
}

/// A timeline file's text: UTF-8 (a byte-order mark dropped) or UTF-16 with a byte-order mark.
fn decode_upload(data: &[u8]) -> Option<String> {
    if let Some(rest) = data.strip_prefix(b"\xff\xfe") {
        let units: Vec<u16> = rest.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
        return String::from_utf16(&units).ok();
    }
    if let Some(rest) = data.strip_prefix(b"\xfe\xff") {
        let units: Vec<u16> = rest.as_chunks::<2>().0.iter().map(|c| u16::from_be_bytes(*c)).collect();
        return String::from_utf16(&units).ok();
    }
    String::from_utf8(data.strip_prefix(b"\xef\xbb\xbf").unwrap_or(data).to_vec()).ok()
}

fn import(args: &Args, env: &Env<'_>) -> Result<(), String> {
    let path = PathBuf::from(args.positional.first().ok_or("import needs a timeline file")?);
    let data = read_timeline(&path)?;
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let opts = options(args)?;
    let output = if args.switch("--native") {
        let imported = model::import_project(&name, &data, &opts, env).map_err(|e| e.message)?;
        for warning in &imported.warnings {
            eprintln!("warning: {warning}");
        }
        splice_model::migrate::save_native(&imported.project)
    } else {
        let project = api::import_bytes(&name, &data, &opts, env).map_err(|e| e.message)?;
        for warning in project["compatibilityWarnings"].as_array().into_iter().flatten() {
            eprintln!("warning: {}", warning.as_str().unwrap_or_default());
        }
        serde_json::to_string_pretty(&project).map_err(|e| e.to_string())? + "\n"
    };
    match args.flag("--out") {
        Some(out) => std::fs::write(out, output).map_err(|e| format!("{out}: {e}")),
        None => {
            print!("{output}");
            Ok(())
        }
    }
}

/// Reads a project file: the reference's `.splice.json` or the native format.
fn read_project(path: &Path) -> Result<Value, String> {
    let text = read_text(path)?;
    let value = py::loads(&text).map_err(|e| format!("{}: not JSON: {e}", path.display()))?;
    if value.get("schemaVersion").is_some() {
        let project = splice_model::migrate::open_native(&text).map_err(|e| e.to_string())?;
        return Ok(splice_model::migrate::export_reference(&project));
    }
    Ok(value)
}

fn write_files(exported: &api::Exported, dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    for (name, content) in &exported.files {
        let data = match content {
            Content::Text(t) => t.as_bytes().to_vec(),
            Content::Binary(b) => b.clone(),
        };
        std::fs::write(dir.join(name), data).map_err(|e| format!("{name}: {e}"))?;
        println!("{}", dir.join(name).display());
    }
    if let Some((name, data)) = &exported.package {
        std::fs::write(dir.join(name), data).map_err(|e| format!("{name}: {e}"))?;
        println!("{}", dir.join(name).display());
    }
    Ok(())
}

fn export(args: &Args, env: &Env<'_>) -> Result<(), String> {
    let path = PathBuf::from(args.positional.first().ok_or("export needs a project file")?);
    let project = read_project(&path)?;
    let mut opts = options(args)?;
    if let Some(formats) = args.flag("--formats") {
        opts["formats"] = json!(formats.split(',').map(str::trim).collect::<Vec<_>>());
    }
    let exported = api::export_timeline(&project, &opts, env).map_err(|e| e.message)?;
    let dir = PathBuf::from(args.flag("--out-dir").ok_or("export needs --out-dir")?);
    write_files(&exported, &dir)?;
    let report_name = args.flag("--report").map(PathBuf::from).unwrap_or_else(|| dir.join("REPORT.txt"));
    std::fs::write(&report_name, &exported.report).map_err(|e| format!("{}: {e}", report_name.display()))?;
    eprint!("{}", exported.report);
    Ok(())
}

fn convert(args: &Args, env: &Env<'_>) -> Result<(), String> {
    let (Some(input), Some(output)) = (args.positional.first(), args.positional.get(1)) else {
        return Err("convert needs an input timeline and an output file".into());
    };
    let input = PathBuf::from(input);
    let output = PathBuf::from(output);
    let format = match args.flag("--format") {
        Some(f) => f.to_string(),
        None => match output.extension().and_then(|e| e.to_str()).map(str::to_lowercase).as_deref() {
            Some("fcpxml") => "fcpxml".into(),
            Some("xml") => "xmeml".into(),
            Some("edl") => "edl".into(),
            Some("otio") => "otio".into(),
            _ => return Err("choose the output format (--format)".into()),
        },
    };
    let data = read_timeline(&input)?;
    let name = input.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let opts = options(args)?;
    let (project, exported) = api::convert(&name, &data, &format, &opts, &opts, env).map_err(|e| e.message)?;
    for warning in project["compatibilityWarnings"].as_array().into_iter().flatten() {
        eprintln!("import: {}", warning.as_str().unwrap_or_default());
    }
    let files: Vec<&(String, Content)> = exported.files.iter().collect();
    match files.as_slice() {
        [(_, content)] => {
            let data = match content {
                Content::Text(t) => t.as_bytes().to_vec(),
                Content::Binary(b) => b.clone(),
            };
            std::fs::write(&output, data).map_err(|e| format!("{}: {e}", output.display()))?;
        }
        _ => {
            // several EDLs: one per track, next to the output name
            let dir = output.parent().unwrap_or(Path::new("."));
            write_files(&exported, dir)?;
        }
    }
    eprint!("{}", exported.report);
    Ok(())
}

// ------------------------------------------------------------------------- the JSON surface

fn error_json(e: &InterchangeError) -> Value {
    let kind = match e.kind {
        ErrorKind::Interchange => "InterchangeError",
        ErrorKind::UnsafeXml => "UnsafeXML",
        ErrorKind::Budget => "BudgetExceeded",
    };
    json!({"error": e.message, "type": kind})
}

fn q_text(q: &ratio::Q) -> String {
    ratio::text(q)
}

/// The cut list as JSON, for tests that inspect it (`build_cut`).
fn cut_json(cut: &Cut) -> Value {
    let sources: Vec<Value> = cut
        .sources
        .iter()
        .map(|s| {
            json!({
                "id": s.id, "name": s.name, "path": s.path, "kind": s.kind, "still": s.still,
                "rate": s.rate.as_ref().map(q_text), "timecode": s.timecode, "drop": s.drop, "tc_frames": s.tc_frames,
                "tc_rate": s.tc_rate.as_ref().map(q_text), "start": q_text(&s.start), "timecode_state": s.timecode_state,
                "duration": q_text(&s.duration), "width": s.width, "height": s.height, "sar": s.sar.as_ref().map(q_text),
                "has_video": s.has_video, "has_audio": s.has_audio,
                "audio_streams": s.audio_streams.iter().map(|a| json!({"index": a.index, "channels": a.channels, "layout": a.layout, "codec": a.codec})).collect::<Vec<_>>(),
                "audio_rate": s.audio_rate, "reel": s.reel, "vfr": s.vfr, "notes": s.notes, "nested": s.nested,
                "multicam": s.multicam, "generator": s.generator, "adjustment": s.adjustment, "input_lut": s.input_lut,
                "color_matrix": s.color_matrix, "location": s.location, "original_path": s.original_path, "path_rule": s.path_rule,
            })
        })
        .collect();
    let marker = |m: &cut::Marker| {
        json!({"frame": m.frame, "name": m.name, "id": m.id, "duration": m.duration, "color": m.color, "note": m.note,
               "source": m.source.as_ref().map(q_text)})
    };
    let events: Vec<Value> = cut
        .events
        .iter()
        .map(|e| {
            json!({
                "id": e.id, "kind": e.kind, "track": e.track, "record_in": e.record_in, "frames": e.frames,
                "source": e.source, "source_in": q_text(&e.source_in), "speed": q_text(&e.speed), "reverse": e.reverse,
                "name": e.name, "enabled": e.enabled, "embedded_audio": e.embedded_audio,
                "transition": e.transition.as_ref().map(|t| json!({"kind": t.kind, "frames": t.frames, "before": t.before, "power": t.power})),
                "volume": py::jf(e.volume), "fade_in": e.fade_in, "fade_out": e.fade_out,
                "keyframes": e.keyframes.iter().map(|(k, v)| json!([k, v.iter().map(|(f, x)| json!([f, py::jf(*x)])).collect::<Vec<_>>()])).collect::<Vec<_>>(),
                "transform": {"x": py::jf(e.transform.x), "y": py::jf(e.transform.y), "scale": py::jf(e.transform.scale), "rotation": py::jf(e.transform.rotation)},
                "opacity": py::jf(e.opacity), "link_group": e.link_group, "text": e.text, "title_style": e.title_style,
                "markers": e.markers.iter().map(marker).collect::<Vec<_>>(), "audio_stream": e.audio_stream,
                "channel_map": e.channel_map, "pan": py::jf(e.pan), "sound_in": e.sound_in.as_ref().map(q_text),
                "rate": q_text(&e.rate),
            })
        })
        .collect();
    json!({
        "name": cut.name, "rate": q_text(&cut.rate), "width": cut.width, "height": cut.height, "tc_start": cut.tc_start,
        "drop": cut.drop, "frames": cut.frames, "events": events, "sources": sources,
        "markers": cut.markers.iter().map(marker).collect::<Vec<_>>(),
        "report": {"general": cut.report.general, "by_format": cut.report.by_format.iter().map(|(k, v)| json!([k, v])).collect::<Vec<_>>()},
        "range_start": cut.range_start, "track_mix": cut.track_mix,
        "path_rules": cut.path_rules.iter().map(|(a, b)| json!([a, b])).collect::<Vec<_>>(),
    })
}

fn build(request: &Value, env: &Env<'_>) -> Result<Cut, InterchangeError> {
    let options = if request["options"].is_null() { json!({}) } else { request["options"].clone() };
    cut::build_cut(&request["project"], &CutOptions { options: &options, roots: env.roots, prober: env.prober })
}

fn data_of(request: &Value) -> Vec<u8> {
    match &request["data"] {
        Value::String(s) => s.as_bytes().to_vec(),
        Value::Array(bytes) => bytes.iter().map(|b| b.as_u64().unwrap_or(0) as u8).collect(),
        _ => Vec::new(),
    }
}

fn dispatch(request: &Value, env: &Env<'_>) -> Result<Value, InterchangeError> {
    let op = request["op"].as_str().unwrap_or("");
    let str_arg = |key: &str| request[key].as_str().unwrap_or("").to_string();
    Ok(match op {
        "export" => {
            let exported = api::export_timeline(&request["project"], &request["options"], env)?;
            let mut out = exported.to_json();
            out["cut"] = cut_json(&exported.cut);
            out
        }
        "import" => api::import_timeline(&str_arg("filename"), &str_arg("text"), &request["options"], env)?,
        "import_native" => {
            let imported =
                model::import_project(&str_arg("filename"), str_arg("text").as_bytes(), &request["options"], env)?;
            json!({"project": splice_model::migrate::export_reference(&imported.project), "warnings": imported.warnings,
                   "native": splice_model::migrate::save_native(&imported.project)})
        }
        "cut" => cut_json(&build(request, env)?),
        "write" => {
            let mut cut = match request.get("cut_project") {
                Some(p) => cut::build_cut(
                    p,
                    &CutOptions { options: &request["options"], roots: env.roots, prober: env.prober },
                )?,
                None => build(request, env)?,
            };
            let text = match request["format"].as_str().unwrap_or("") {
                "fcpxml" => json!(fcpxml::write(&mut cut)?),
                "otio" => json!(otio::write(&mut cut)?),
                "xmeml" => json!(xmeml::write(&mut cut)?),
                "edl" => json!(edl::write(&mut cut, request["audio"].as_bool().unwrap_or(false))?),
                other => return Err(format!("unknown format {other}").into()),
            };
            json!({"text": text, "cut": cut_json(&cut)})
        }
        "read" => {
            let data = data_of(request);
            let mut budget = match request["budget"].as_object() {
                Some(b) => budget::Budget::new(
                    b.get("seconds").and_then(Value::as_f64).unwrap_or(budget::IMPORT_SECONDS),
                    b.get("visits").and_then(Value::as_i64).unwrap_or(budget::IMPORT_VISITS),
                    b.get("what").and_then(Value::as_str).unwrap_or("The import"),
                ),
                None => budget::Budget::default(),
            };
            match request["format"].as_str().unwrap_or("") {
                "fcpxml" => fcpxml::read(&data, &mut budget, env.roots)?,
                "xmeml" => xmeml::read(&data, &mut budget, env.roots)?,
                "otio" => otio::read(&data, &mut budget, env.roots)?,
                "edl" => edl::read(&data, &request["options"], &mut budget, env.roots, env.prober)?,
                other => return Err(format!("unknown format {other}").into()),
            }
        }
        "detect" => json!(api::detect(&str_arg("filename"), &data_of(request))?),
        "xml_parse" => {
            let max = request["maxElements"].as_u64().map(|m| m as usize).unwrap_or(xml::MAX_ELEMENTS);
            let root = xml::parse_with(&data_of(request), max)?;
            json!({"tag": root.tag, "xml": root.tostring()})
        }
        "map_path" => {
            let rules: Vec<(String, String)> = serde_json::from_value(request["rules"].clone()).unwrap_or_default();
            let (path, rule) = media::map_path(&str_arg("path"), &rules);
            json!([path, rule])
        }
        "invalid_on_target" => {
            let rule: Option<(String, String)> = serde_json::from_value(request["rule"].clone()).unwrap_or(None);
            json!(media::invalid_on_target(&str_arg("path"), rule.as_ref()))
        }
        "path_rules" => json!(media::path_rules(&request["value"])?),
        "file_url" => json!(media::file_url(&str_arg("path"))?),
        "path_from_url" => json!(media::path_from_url(&str_arg("value"))?),
        "frames_timecode" => {
            let rate = ratio_arg(&request["rate"])?;
            json!(timecode::frames_timecode(
                request["frames"].as_i64().unwrap_or(0),
                &rate,
                request["drop"].as_bool().unwrap_or(false)
            )?)
        }
        "timecode_frames" => {
            let rate = ratio_arg(&request["rate"])?;
            json!(timecode::timecode_frames(&str_arg("text"), &rate, request["drop"].as_bool())?)
        }
        "snap_rate" => json!(timecode::snap_value(&request["value"]).map(|r| ratio::text(&r))),
        "fcpxml_time" => {
            let seconds = ratio_arg(&request["seconds"])?;
            let rate = if request["rate"].is_null() { None } else { Some(ratio_arg(&request["rate"])?) };
            json!(timecode::fcpxml_time(&seconds, rate.as_ref())?)
        }
        "parse_fcpxml_time" => json!(ratio::text(&timecode::parse_fcpxml_time(&str_arg("value"))?)),
        "cancel" => json!({"cancelled": api::cancel(&str_arg("jobId"))}),
        "build_project" => {
            let list = |key: &str| request[key].as_array().cloned().unwrap_or_default();
            let start_frames = match &request["start_frames"] {
                Value::Null => None,
                other => Some(project::StartFrames::Exact(ratio_arg(other)?)),
            };
            project::build_project(
                project::Timeline {
                    name: str_arg("name"),
                    rate: ratio_arg(&request["rate"])?,
                    width: request["width"].as_i64().unwrap_or(1920),
                    height: request["height"].as_i64().unwrap_or(1080),
                    media: list("media"),
                    clips: list("clips"),
                    markers: list("markers"),
                    warnings: list("warnings").iter().map(|w| w.as_str().unwrap_or_default().to_string()).collect(),
                    start_frames,
                    drop: request["drop"].as_bool(),
                },
                env.roots,
            )?
        }
        "clean_effects" => {
            let mut warnings = Vec::new();
            let out = project::clean_effects(&request["clip"], &mut warnings);
            json!({"out": out, "warnings": warnings})
        }
        "counted" => {
            let warnings: Vec<String> = request["warnings"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|w| w.as_str().unwrap_or_default().to_string())
                .collect();
            json!(project::counted(&warnings, 500))
        }
        "otio_rt" => {
            let (amount, rate) = otio::rt(&request["value"], &str_arg("what"))?;
            json!([ratio::text(&amount), ratio::text(&rate)])
        }
        "fcpxml_percent" => json!(fcpxml::percent(&str_arg("value"))?),
        "xmeml_pathurl" => json!(xmeml::pathurl(&str_arg("path"))),
        "xmeml_path_from_pathurl" => json!(xmeml::path_from_pathurl(&str_arg("value"))?),
        "batch" => {
            let results: Vec<Value> = request["requests"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|r| match dispatch(r, env) {
                    Ok(v) => json!({"ok": v}),
                    Err(e) => error_json(&e),
                })
                .collect();
            Value::Array(results)
        }
        other => return Err(format!("unknown op {other:?}").into()),
    })
}

fn ratio_arg(value: &Value) -> Result<ratio::Q, InterchangeError> {
    let text = match value {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => return Err("a rational is needed".into()),
    };
    let (num, den) = text.split_once('/').unwrap_or((&text, "1"));
    let num = ratio::parse_decimal(num).ok_or("bad rational")?;
    let den = ratio::parse_decimal(den).ok_or("bad rational")?;
    if den == ratio::q(0) {
        return Err("bad rational".into());
    }
    Ok(num / den)
}

fn call(env: &Env<'_>) -> Result<(), String> {
    let mut text = String::new();
    std::io::Read::read_to_string(&mut std::io::stdin(), &mut text).map_err(|e| e.to_string())?;
    let request = py::loads(&text).map_err(|e| format!("request is not JSON: {e}"))?;
    let written = request["written"].as_str().map(str::to_string);
    let env = Env { roots: env.roots, prober: env.prober, written: written.or_else(|| env.written.clone()) };
    let response = match dispatch(&request, &env) {
        Ok(value) => json!({"ok": value}),
        Err(e) => error_json(&e),
    };
    println!("{}", serde_json::to_string(&response).map_err(|e| e.to_string())?);
    Ok(())
}
