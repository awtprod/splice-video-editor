//! The build script of the crates that use the sound device: the `FFMPEG_DIR` build is searched
//! before the system's libraries, in them and in everything that depends on them.
//!
//! Cargo hands the linker a crate's own search paths, then its dependencies', these in order of
//! name. The sound device's (`alsa-sys`: the system's library folder) would otherwise come before
//! `ffmpeg-sys-next`'s, and `-lavcodec` find the system's FFmpeg where its development package is
//! installed. `ci/check_ffmpeg_licence.py --built` checks what was linked.

fn main() {
    println!("cargo::rerun-if-env-changed=FFMPEG_DIR");
    if let Some(dir) = std::env::var_os("FFMPEG_DIR") {
        println!("cargo::rustc-link-search=native={}", std::path::Path::new(&dir).join("lib").display());
    }
}
