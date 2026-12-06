//! `splice-nleprojects`: import, export and inspect Premiere and Resolve projects (see
//! `splice_nleprojects::cli`). Exit status: 0 done, 1 refused (the reason on stderr), 2 usage.

use std::io::{Read, Write};
use std::process::ExitCode;

use splice_nleprojects::cli;

const USAGE: &str = "usage: splice-nleprojects <command> [options]\n  inspect <file>\n  import <file> <out.splice.json> [--index N | --timeline-id ID]\n  premiere-open [--index N] [--media-root DIR] [--assets-root DIR]   (stdin .prproj)\n  premiere-save [--media-root DIR] [--assets-root DIR]               (stdin project JSON)\n  drp-open [--index N | --timeline-id ID]                             (stdin .drp)\n  library-open <Project.db> [--index N | --timeline-id ID]\n  library-list <folder>";

fn stdin_bytes(limit: u64) -> Result<Vec<u8>, splice_nleprojects::Error> {
    let mut out = Vec::new();
    std::io::stdin().take(limit + 1).read_to_end(&mut out).map_err(|e| splice_nleprojects::Error::invalid(format!("cannot read input: {e}")))?;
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
    let options = match cli::parse_options(rest) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("{e}\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let result = match command.as_str() {
        "premiere-open" => stdin_bytes(256 << 20).and_then(|data| cli::premiere_open(&data, &options)).map(Some),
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
