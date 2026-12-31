//! `splice-aaf`: AAF turnover to sound post, inspect and import (see `splice_aaf::cli`).

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Err(f) = splice_aaf::cli::run(&args) {
        eprintln!("{}", f.message);
        std::process::exit(f.status);
    }
}
