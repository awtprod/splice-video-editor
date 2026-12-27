//! The `splice-aaf` command, as a library function so the general `splice` command can absorb it.
//!
//! ```text
//! splice-aaf export <project.json> <out.aaf> [--options JSON] [--consolidate DIR --media-folder NAME]
//!                   [--report report.json] [--report-text report.txt] [--media-root DIR] [--seed UUID]
//!                   [--picture JSON]
//! splice-aaf inspect <file.aaf>                       # the composition as JSON on stdout
//! splice-aaf import <file.aaf> <out.json> [--reference]   # a Splice project (native format by default)
//! splice-aaf internal url <path> | bwf-header <JSON> | cfb-write <spec.json> <out>   # test hooks
//! ```
//!
//! `export` writes a linked AAF, or with `--consolidate` a consolidated one whose Broadcast WAVs go
//! in `DIR/NAME/`. The report (JSON) holds the loss report (`general`, `byFormat`), the WAVs
//! written and the AAF report text. Refusals exit with status 2 and the reference's message on
//! stderr; other failures with status 1.

use std::path::{Path, PathBuf};

use serde_json::{Map, Value as Json, json};

use crate::consolidate::Hooks;
use crate::media::Resolver;
use crate::turnover::{self, Export};

/// A failure with the exit status it maps to.
#[derive(Debug)]
pub struct Failure {
    pub status: i32,
    pub message: String,
}

fn usage<T>(message: impl Into<String>) -> Result<T, Failure> {
    Err(Failure { status: 64, message: message.into() })
}

fn refused(message: impl Into<String>) -> Failure {
    Failure { status: 2, message: message.into() }
}

fn io(message: impl Into<String>) -> Failure {
    Failure { status: 1, message: message.into() }
}

struct Args {
    positional: Vec<String>,
    flags: Map<String, Json>,
}

fn parse(args: &[String], with_value: &[&str], switches: &[&str]) -> Result<Args, Failure> {
    let mut out = Args { positional: Vec::new(), flags: Map::new() };
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if let Some(name) = a.strip_prefix("--") {
            if with_value.contains(&name) {
                let Some(v) = args.get(i + 1) else { return usage(format!("--{name} needs a value")) };
                out.flags.insert(name.into(), Json::String(v.clone()));
                i += 2;
                continue;
            }
            if switches.contains(&name) {
                out.flags.insert(name.into(), Json::Bool(true));
                i += 1;
                continue;
            }
            return usage(format!("unknown option {a}"));
        }
        out.positional.push(a.clone());
        i += 1;
    }
    Ok(out)
}

fn flag<'a>(a: &'a Args, name: &str) -> Option<&'a str> {
    a.flags.get(name).and_then(Json::as_str)
}

fn read_json(path: &str) -> Result<Json, Failure> {
    let text = std::fs::read_to_string(path).map_err(|e| io(format!("{path}: {e}")))?;
    serde_json::from_str(&text).map_err(|e| refused(format!("{path} is not JSON: {e}")))
}

/// Writes `path` whole or not at all: a new file beside it, then renamed over it, with the
/// permissions of the file that was there.
fn write_replacing(path: &Path, data: &[u8]) -> Result<(), Failure> {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let beside = path.with_file_name(format!(".{name}.splice-aaf-partial"));
    let _ = std::fs::remove_file(&beside);
    let result = crate::staging::create(&beside, path)
        .and_then(|mut f| std::io::Write::write_all(&mut f, data))
        .and_then(|_| {
            crate::staging::like(&beside, path);
            std::fs::rename(&beside, path)
        });
    if let Err(e) = result {
        let _ = std::fs::remove_file(&beside);
        return Err(io(format!("{}: {e}", path.display())));
    }
    Ok(())
}

fn write(path: &Path, data: &[u8]) -> Result<(), Failure> {
    std::fs::write(path, data).map_err(|e| io(format!("{}: {e}", path.display())))
}

/// Runs the command line `args` (without the program name). Prints to stdout what a command
/// outputs; returns the failure to report otherwise.
pub fn run(args: &[String]) -> Result<(), Failure> {
    let Some(command) = args.first() else {
        return usage("usage: splice-aaf export|inspect|import|internal ... (see the crate README)");
    };
    match command.as_str() {
        "export" => export(&args[1..]),
        "inspect" => inspect(&args[1..]),
        "import" => import(&args[1..]),
        "internal" => internal(&args[1..]),
        other => usage(format!("unknown command {other}")),
    }
}

fn export(args: &[String]) -> Result<(), Failure> {
    let a = parse(
        args,
        &[
            "options",
            "consolidate",
            "media-folder",
            "report",
            "report-text",
            "media-root",
            "seed",
            "picture",
            "fail-at",
        ],
        &[],
    )?;
    let [project_path, out_path] = a.positional.as_slice() else {
        return usage("usage: splice-aaf export <project.json> <out.aaf> [options]");
    };
    let project = read_json(project_path)?;
    let options = match flag(&a, "options") {
        Some(text) => match serde_json::from_str::<Json>(text) {
            Ok(Json::Object(m)) => m,
            Ok(_) => return Err(refused("Interchange options must be an object")),
            Err(e) => return Err(refused(format!("--options is not JSON: {e}"))),
        },
        None => Map::new(),
    };
    let seed = match flag(&a, "seed") {
        Some(s) => Some(crate::ids::parse(s).ok_or_else(|| refused("--seed is a UUID"))?),
        None => None,
    };
    let picture = match flag(&a, "picture") {
        Some(text) => {
            let v: Json = serde_json::from_str(text).map_err(|e| refused(format!("--picture is not JSON: {e}")))?;
            Some(crate::writer::Picture {
                name: v["name"].as_str().unwrap_or("reference").to_string(),
                url: v["url"].as_str().unwrap_or("").to_string(),
                frames: v["frames"].as_i64().unwrap_or(0),
                width: v["width"].as_i64().unwrap_or(1920),
                height: v["height"].as_i64().unwrap_or(1080),
            })
        }
        None => None,
    };
    let fail_at = flag(&a, "fail-at").and_then(|v| v.parse().ok());
    let fail_publish_at = flag(&a, "fail-publish-at").and_then(|v| v.parse().ok());
    let export = Export {
        options,
        resolver: Resolver { media_root: flag(&a, "media-root").map(PathBuf::from) },
        seed,
        when: None,
        hooks: Hooks { progress: None, cancelled: None, fail_at, fail_publish_at, crash_publish_at: None },
        picture,
    };
    let out = PathBuf::from(out_path);
    let (_data, plan, wavs) = match flag(&a, "consolidate") {
        Some(folder) => {
            let media_folder = flag(&a, "media-folder").unwrap_or("Audio Files");
            // the AAF is published with its media, all or nothing
            consolidate(&project, &export, Path::new(folder), media_folder, &out)?
        }
        None => {
            let (data, plan) = turnover::linked(&project, &export).map_err(|e| refused(e.0))?;
            write_replacing(&out, &data)?;
            (data, plan, Vec::new())
        }
    };
    let base = out.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let mut files = vec![base];
    let media_folder = flag(&a, "media-folder").unwrap_or("Audio Files");
    files.extend(
        wavs.iter()
            .map(|w| format!("{media_folder}/{}", w.file_name().map(|n| n.to_string_lossy()).unwrap_or_default())),
    );
    let text = turnover::report_text(&plan, &files);
    if let Some(path) = flag(&a, "report-text") {
        write(Path::new(path), text.as_bytes())?;
    }
    if let Some(path) = flag(&a, "report") {
        let by_format: Map<String, Json> =
            plan.cut.report.by_format.iter().map(|(f, v)| (f.clone(), json!(v))).collect();
        let report = json!({
            "general": plan.cut.report.general,
            "byFormat": by_format,
            "wavs": wavs.iter().map(|w| w.to_string_lossy()).collect::<Vec<_>>(),
            "tracks": plan.tracks.len(),
            "clips": plan.tracks.iter().map(|t| t.clips.len()).sum::<usize>(),
            "sampleRate": plan.rate,
            "reportText": text,
        });
        write(Path::new(path), serde_json::to_string_pretty(&report).unwrap_or_default().as_bytes())?;
    }
    Ok(())
}

#[cfg(feature = "media")]
fn consolidate(
    project: &Json,
    export: &Export,
    folder: &Path,
    media_folder: &str,
    aaf: &Path,
) -> Result<(Vec<u8>, crate::plan::Plan, Vec<PathBuf>), Failure> {
    turnover::consolidated(project, export, folder, media_folder, Some(aaf), &crate::consolidate::AudioSource)
        .map_err(|e| refused(e.0))
}

#[cfg(not(feature = "media"))]
fn consolidate(
    _project: &Json,
    _export: &Export,
    _folder: &Path,
    _media_folder: &str,
    _aaf: &Path,
) -> Result<(Vec<u8>, crate::plan::Plan, Vec<PathBuf>), Failure> {
    Err(refused("This build of splice-aaf has no media support, so it cannot consolidate; export a linked AAF"))
}

fn inspect(args: &[String]) -> Result<(), Failure> {
    let a = parse(args, &[], &[])?;
    let [path] = a.positional.as_slice() else { return usage("usage: splice-aaf inspect <file.aaf>") };
    let data = std::fs::read(path).map_err(|e| io(format!("{path}: {e}")))?;
    let aaf = crate::reader::Aaf::read(&data).map_err(|e| refused(format!("{path}: {e}")))?;
    let comp = crate::inspect::composition(&aaf).map_err(|e| refused(format!("{path}: {e}")))?;
    println!("{}", serde_json::to_string_pretty(&crate::inspect::to_json(&comp)).unwrap_or_default());
    Ok(())
}

fn import(args: &[String]) -> Result<(), Failure> {
    let a = parse(args, &[], &["reference"])?;
    let [path, out] = a.positional.as_slice() else {
        return usage("usage: splice-aaf import <file.aaf> <out.json> [--reference]");
    };
    let data = std::fs::read(path).map_err(|e| io(format!("{path}: {e}")))?;
    let (imported, warnings) =
        crate::import::project(&data, Some(Path::new(path))).map_err(|e| refused(format!("{path}: {e}")))?;
    let text = if a.flags.contains_key("reference") {
        serde_json::to_string_pretty(&splice_model::migrate::export_reference(&imported.project)).unwrap_or_default()
    } else {
        splice_model::migrate::save_native(&imported.project)
    };
    write(Path::new(out), text.as_bytes())?;
    for w in warnings {
        eprintln!("{w}");
    }
    Ok(())
}

/// Test hooks for the reference's container tests.
fn internal(args: &[String]) -> Result<(), Failure> {
    match args.first().map(String::as_str) {
        Some("url") => {
            let Some(p) = args.get(1) else { return usage("internal url <path>") };
            println!("{}", crate::writer::url(p));
            Ok(())
        }
        Some("bwf-header") => {
            // {"channels", "rate", "bits", "samples", "description", "originator", "reference",
            //  "timeReference", "when": [y, m, d, h, mi, s], "history"} -> hex of header and summary
            let Some(spec) = args.get(1) else { return usage("internal bwf-header <JSON>") };
            let v: Json = serde_json::from_str(spec).map_err(|e| refused(e.to_string()))?;
            let reference = v["timeReference"].as_i64().unwrap_or(0);
            if reference < 0 {
                return Err(refused("The Broadcast WAV time reference must be 0 or more samples after midnight"));
            }
            let w = v["when"].as_array().cloned().unwrap_or_default();
            let n = |i: usize| w.get(i).and_then(Json::as_i64).unwrap_or(0);
            let when = crate::bwf::When {
                year: n(0) as i32,
                month: n(1) as u32,
                day: n(2) as u32,
                hour: n(3) as u32,
                minute: n(4) as u32,
                second: n(5) as u32,
            };
            let s = |k: &str| v[k].as_str().unwrap_or("").to_string();
            let bext = crate::bwf::bext_chunk(
                &s("description"),
                &s("originator"),
                &s("reference"),
                reference as u64,
                when,
                &s("history"),
            );
            let head = crate::bwf::header(
                v["channels"].as_u64().unwrap_or(1) as u16,
                v["rate"].as_u64().unwrap_or(48000) as u32,
                v["bits"].as_u64().unwrap_or(24) as u16,
                v["samples"].as_u64().unwrap_or(0),
                &bext,
            )
            .map_err(refused)?;
            let summary = crate::bwf::summary(&head).map_err(refused)?;
            let hex = |b: &[u8]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
            println!("{}", json!({"header": hex(&head), "summary": hex(&summary)}));
            Ok(())
        }
        Some("cfb-write") => {
            // {"clsid": hex, "headerClsid": hex, "children": [{"name", "stream": hex} | {"name", "clsid": hex, "children": [...]}]}
            let (Some(spec), Some(out)) = (args.get(1), args.get(2)) else {
                return usage("internal cfb-write <spec.json> <out>");
            };
            let v = read_json(spec)?;
            let bytes16 = |v: &Json| -> [u8; 16] {
                let hex = v.as_str().unwrap_or("");
                let mut o = [0u8; 16];
                for (i, b) in o.iter_mut().enumerate() {
                    *b = hex.get(i * 2..i * 2 + 2).and_then(|h| u8::from_str_radix(h, 16).ok()).unwrap_or(0);
                }
                o
            };
            fn fill(
                storage: &mut crate::cfb::Storage,
                children: &Json,
                bytes16: &dyn Fn(&Json) -> [u8; 16],
            ) -> Result<(), Failure> {
                for c in children.as_array().into_iter().flatten() {
                    let name = c["name"].as_str().unwrap_or("");
                    if let Some(file) = c.get("file").and_then(Json::as_str) {
                        let data = std::fs::read(file).map_err(|e| io(format!("{file}: {e}")))?;
                        storage.stream(name, data).map_err(|e| refused(e.0))?;
                    } else if let Some(hex) = c.get("stream").and_then(Json::as_str) {
                        let data: Vec<u8> = (0..hex.len() / 2)
                            .filter_map(|i| u8::from_str_radix(hex.get(i * 2..i * 2 + 2)?, 16).ok())
                            .collect();
                        storage.stream(name, data).map_err(|e| refused(e.0))?;
                    } else {
                        let sub = storage.storage(name, bytes16(&c["clsid"])).map_err(|e| refused(e.0))?;
                        fill(sub, &c["children"], bytes16)?;
                    }
                }
                Ok(())
            }
            let mut root = crate::cfb::Storage::root(bytes16(&v["clsid"]));
            fill(&mut root, &v["children"], &bytes16)?;
            write(Path::new(out), &crate::cfb::write(root, bytes16(&v["headerClsid"])))
        }
        Some("check-names") => {
            // a storage's child names in the order they are added: the first refused one fails
            let Some(spec) = args.get(1) else { return usage("internal check-names <JSON list>") };
            let names: Vec<String> = serde_json::from_str(spec).map_err(|e| refused(e.to_string()))?;
            let mut storage = crate::cfb::Storage::root([0; 16]);
            for n in &names {
                storage.stream(n, Vec::new()).map_err(|e| refused(e.0))?;
            }
            Ok(())
        }
        Some("bwf-summary") => {
            let Some(hex) = args.get(1) else { return usage("internal bwf-summary <hex>") };
            let data: Vec<u8> =
                (0..hex.len() / 2).filter_map(|i| u8::from_str_radix(hex.get(i * 2..i * 2 + 2)?, 16).ok()).collect();
            let summary = crate::bwf::summary(&data).map_err(refused)?;
            println!("{}", summary.iter().map(|x| format!("{x:02x}")).collect::<String>());
            Ok(())
        }
        Some("bwf-read") => {
            let Some(path) = args.get(1) else { return usage("internal bwf-read <path>") };
            let h = crate::bwf::read_header(Path::new(path)).map_err(refused)?;
            let hex = h.summary.iter().map(|x| format!("{x:02x}")).collect::<String>();
            println!(
                "{}",
                json!({"channels": h.channels, "rate": h.rate, "bits": h.bits, "samples": h.samples, "summary": hex, "time_reference": h.time_reference})
            );
            Ok(())
        }
        Some("options") => {
            let Some(spec) = args.get(1) else { return usage("internal options <JSON>") };
            let v: Json = serde_json::from_str(spec).map_err(|e| refused(e.to_string()))?;
            turnover::options_from(Some(&v)).map_err(|e| refused(e.0))?;
            Ok(())
        }
        _ => usage("internal url|bwf-header|bwf-summary|bwf-read|cfb-write|check-names|options"),
    }
}

#[cfg(all(test, unix, feature = "media"))]
mod tests {
    #[test]
    fn a_private_file_stays_private() {
        use std::os::unix::fs::PermissionsExt;
        splice_testmedia::usual_umask();
        let dir = splice_testmedia::scratch("aaf-private");
        let out = dir.join("mix.aaf");
        for asked in [0o644, 0o640] {
            super::write_replacing(&out, b"new").map_err(|e| e.message).unwrap();
            assert_eq!(out.metadata().unwrap().permissions().mode() & 0o777, asked);
            std::fs::set_permissions(&out, std::fs::Permissions::from_mode(0o640)).unwrap();
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[cfg(test)]
mod hex_tests {
    #[test]
    fn hex_with_wide_letters_is_refused_not_a_crash() {
        // Four bytes is two pairs; the second pair would cut the euro sign in half.
        let args = ["internal".to_string(), "bwf-summary".to_string(), "00€0".to_string()];
        assert!(super::run(&args).is_err());
    }
}
