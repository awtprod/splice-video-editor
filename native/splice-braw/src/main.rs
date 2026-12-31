//! `splice-braw --library PATH [--silent]`: loads that `BlackmagicRawAPI` library, then opens one clip and
//! develops its frames for Splice, which speaks to it over standard input and output
//! (`splice_raw::bridge::wire`). It ends when its input closes. Nobody runs it by hand.

use std::path::PathBuf;
use std::process::ExitCode;

fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1);
    match (args.next(), args.next(), args.next()) {
        (Some(a), Some(library), last) if a == "--library" && last.as_ref().is_none_or(|s| s == "--silent") => {
            splice_braw::serve::serve(&PathBuf::from(library), last.is_some())
        }
        (Some(a), None, None) if a == "--version" => {
            println!("splice-braw {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        _ => {
            eprintln!(
                "splice-braw is part of Splice, which starts it by itself to read Blackmagic RAW with the library you have installed.\nUsage: splice-braw --library PATH"
            );
            ExitCode::from(2)
        }
    }
}
