//! `splice-nleprojects`: import, export and inspect Premiere and Resolve projects (see
//! `splice_nleprojects::cli`). Exit status: 0 done, 1 refused (the reason on stderr), 2 usage.

use std::io::{Read, Write};
use std::process::ExitCode;

use splice_nleprojects::cli;

const USAGE: &str = "usage: splice-nleprojects <command> [options]\n  inspect <file>\n  import <file> <out.splice.json> [--index N | --timeline-id ID]\n  premiere-open [--index N] [--media-root DIR] [--assets-root DIR]   (stdin .prproj)\n  premiere-save [--media-root DIR] [--assets-root DIR]               (stdin project JSON)\n  drp-open [--index N | --timeline-id ID]                             (stdin .drp)\n  library-open <Project.db> [--index N | --timeline-id ID]\n  library-list <folder>\n  zstd-decompress --index MAX_BYTES                                   (stdin frame)";

fn stdin_bytes(limit: u64) -> Result<Vec<u8>, splice_nleprojects::Error> {
    let mut out = Vec::new();
    std::io::stdin()
        .take(limit + 1)
        .read_to_end(&mut out)
        .map_err(|e| splice_nleprojects::Error::invalid(format!("cannot read input: {e}")))?;
    if out.len() as u64 > limit {
        return Err(splice_nleprojects::Error::invalid("The input is larger than Splice opens."));
    }
    Ok(out)
}

fn emit_json(value: &serde_json::Value) -> ExitCode {
    let mut out = std::io::stdout().lock();
    let text = serde_json::to_string(value).unwrap_or_else(|_| "null".into());
    if out.write_all(text.as_bytes()).and_then(|_| out.write_all(b"\n")).is_err() {
        return ExitCode::from(2);
    }
    ExitCode::SUCCESS
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some((command, rest)) = args.split_first() else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    let mut options = match cli::parse_options(rest) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("{e}\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let link = match cli::linking(&mut options) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(2);
        }
    };
    let first = options.positional.first().cloned();
    let need = |what: &str| -> Result<std::path::PathBuf, ExitCode> {
        first.clone().map(std::path::PathBuf::from).ok_or_else(|| {
            eprintln!("{what} needs a path\n{USAGE}");
            ExitCode::from(2)
        })
    };
    let result = match command.as_str() {
        "premiere-open" => stdin_bytes(256 << 20).and_then(|data| cli::premiere_open(&data, &options)).map(Some),
        "premiere-save" => match stdin_bytes(400 << 20).and_then(|data| cli::premiere_save(&data, &options)) {
            Ok(bytes) => {
                let mut out = std::io::stdout().lock();
                return if out.write_all(&bytes).is_ok() { ExitCode::SUCCESS } else { ExitCode::from(2) };
            }
            Err(e) => Err(e),
        },
        "drp-open" => stdin_bytes(300 << 20).and_then(|data| cli::drp_open(&data, &options, &link)).map(Some),
        "library-open" => {
            let path = match need("library-open") {
                Ok(p) => p,
                Err(c) => return c,
            };
            let scratch = options.positional.get(1).map(std::path::PathBuf::from);
            cli::library_open(&path, &options, &link, scratch.as_deref()).map(Some)
        }
        "library-list" => match need("library-list") {
            Ok(p) => cli::library_list(&p).map(Some),
            Err(c) => return c,
        },
        "zstd-decompress" => {
            let max = options.index.max(0) as usize;
            match stdin_bytes(300 << 20).and_then(|frame| {
                splice_nleprojects::resolve::zstd::decompress(&frame, max)
                    .map_err(|e| splice_nleprojects::Error::invalid(e.0))
            }) {
                Ok(bytes) => {
                    let mut out = std::io::stdout().lock();
                    return if out.write_all(&bytes).is_ok() { ExitCode::SUCCESS } else { ExitCode::from(2) };
                }
                Err(e) => Err(e),
            }
        }
        "inspect" => match need("inspect") {
            Ok(p) => cli::inspect(&p, &options).map(Some),
            Err(c) => return c,
        },
        "import" => {
            let (Some(input), Some(output)) = (options.positional.first().cloned(), options.positional.get(1).cloned())
            else {
                eprintln!("{USAGE}");
                return ExitCode::from(2);
            };
            match cli::import(std::path::Path::new(&input), &options) {
                Ok((text, notes)) => {
                    for n in notes {
                        println!("{n}");
                    }
                    if let Err(e) = std::fs::write(&output, text) {
                        eprintln!("cannot write {output}: {e}");
                        return ExitCode::from(2);
                    }
                    Ok(None)
                }
                Err(e) => Err(e),
            }
        }
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(Some(v)) => emit_json(&v),
        Ok(None) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::from(1)
        }
    }
}
