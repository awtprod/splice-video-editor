//! The build script of the programs, splice-app and splice-cli: on Windows their main thread, and
//! that of their tests, gets the 8 MB of stack it has on Linux and macOS.
//!
//! Microsoft's linker gives it 1 MB. The window is drawn on that thread, by calls that lie deep in
//! one another, and a stack that is full ends the program at once, without a crash report.
//!
//! It is said here and not in `.cargo/config.toml`: a `RUSTFLAGS` in the environment, which the
//! release build has, would put that out of force. (An argument for the linker holds for the
//! package only whose build script gives it.)

fn main() {
    println!("cargo::rerun-if-changed=../windows_stack.rs");
    if std::env::var("CARGO_CFG_TARGET_ENV").is_ok_and(|e| e == "msvc") {
        println!("cargo::rustc-link-arg=/STACK:8388608");
    }
}
