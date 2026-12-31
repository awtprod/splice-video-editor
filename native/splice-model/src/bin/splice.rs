//! `splice-model`: the project model's own commands (no media, no GPU). The `splice` command
//! (`splice-cli`) renders and exports; its `validate` and `convert` do what these do.
//!
//! ```text
//! splice-model validate <project>        check a project as the reference app does
//! splice-model migrate <in> <out>        open a reference .splice.json, write the native format
//! splice-model export <in> <out>         write a project in the reference JSON shape
//! ```
//!
//! Exit status: 0 valid / written, 1 refused (with the reason), 2 usage or I/O error.

use std::process::ExitCode;

use splice_model::migrate;

fn usage() -> ExitCode {
    eprintln!(
        "usage:\n  splice-model validate <project>\n  splice-model migrate <in> <out>\n  splice-model export <in> <out>"
    );
    ExitCode::from(2)
}

fn read(path: &str) -> Result<String, ExitCode> {
    std::fs::read_to_string(path).map_err(|e| {
        eprintln!("splice-model: cannot read {path}: {e}");
        ExitCode::from(2)
    })
}

fn write(path: &str, text: &str) -> Result<(), ExitCode> {
    std::fs::write(path, text).map_err(|e| {
        eprintln!("splice-model: cannot write {path}: {e}");
        ExitCode::from(2)
    })
}

fn open(path: &str) -> Result<migrate::Imported, ExitCode> {
    let text = read(path)?;
    migrate::open_any(&text).map_err(|e| {
        println!("invalid: {} [{}]", e.message, e.code.as_str());
        ExitCode::from(1)
    })
}

fn report(imported: &migrate::Imported) {
    for off in &imported.report.off_grid {
        println!(
            "off-grid: {} was {} s, {:.6} {}s off; now {} s",
            off.path, off.seconds, off.off, off.grid, off.snapped
        );
    }
    for note in &imported.report.notes {
        println!("note: {note}");
    }
}

fn run(args: &[String]) -> Result<ExitCode, ExitCode> {
    match args {
        [cmd, path] if cmd == "validate" => {
            let imported = open(path)?;
            let p = &imported.project;
            let limits = splice_model::validate::export_limits(&migrate::export_reference(p));
            println!(
                "valid: {:?}, {}x{} at {} fps, {} clips, {} media, {} s",
                p.name,
                p.width,
                p.height,
                p.frame_rate,
                p.clips.len(),
                p.media.len(),
                p.timeline_end()
            );
            report(&imported);
            if let Err(e) = limits {
                println!("export: {} [{}]", e.message, e.code.as_str());
            }
            Ok(ExitCode::SUCCESS)
        }
        [cmd, input, output] if cmd == "migrate" => {
            let imported = open(input)?;
            report(&imported);
            // Write only what Splice can open again: the native validation, as `open_native` runs it.
            if let Err(e) = migrate::validate_native(&imported.project) {
                eprintln!("not written: the migrated project would not open: {} [{}]", e.message, e.code.as_str());
                return Err(ExitCode::from(1));
            }
            write(output, &migrate::save_native(&imported.project))?;
            println!("wrote {output} (format {})", splice_model::schema::SCHEMA_VERSION);
            Ok(ExitCode::SUCCESS)
        }
        [cmd, input, output] if cmd == "export" => {
            let imported = open(input)?;
            let value = migrate::export_reference(&imported.project);
            write(output, &serde_json::to_string(&value).expect("serializable"))?;
            println!("wrote {output} (reference shape)");
            Ok(ExitCode::SUCCESS)
        }
        _ => Err(usage()),
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    run(&args).unwrap_or_else(|code| code)
}
