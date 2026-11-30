//! Tells the crate which optional FFmpeg fields the headers it is built against have.
//!
//! `ffmpeg-sys-next` (the `links = "ffmpeg"` crate) reports the detected FFmpeg version as
//! `DEP_FFMPEG_FFMPEG_<major>_<minor>=true`.

fn main() {
    println!("cargo::rustc-check-cfg=cfg(splice_ffmpeg_alpha_mode)");
    // AVFrame.alpha_mode appeared in FFmpeg 8.1.
    if std::env::var("DEP_FFMPEG_FFMPEG_8_1").is_ok_and(|v| v == "true") {
        println!("cargo::rustc-cfg=splice_ffmpeg_alpha_mode");
    }
}
