//! Shared test helpers: synthetic media (made with the `ffmpeg` program at test time), an
//! application without a window, and waiting for background probes.

#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use splice_app::app::{SpliceApp, Startup};
use splice_app::monitor::GpuContext;

/// A scratch folder for one test.
pub fn scratch(name: &str) -> PathBuf {
    let d = splice_testmedia::scratch(&format!("app-{name}"));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("scratch folder");
    d
}

/// Synthetic media in `dir`: a 2 s 1080p ProRes clip with sound (untagged colour), a 2 s 720p
/// H.264 clip tagged BT.709, and a 2 s tone.
pub struct Media {
    pub prores: PathBuf,
    pub h264: PathBuf,
    pub tone: PathBuf,
}

pub fn media(dir: &Path) -> Media {
    let prores = dir.join("camera-a.mov");
    let h264 = dir.join("camera-b.mp4");
    let tone = dir.join("tone.wav");
    if !prores.exists() {
        splice_testmedia::ffmpeg(&[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=s=1920x1080:r=24000/1001:d=2",
            "-f",
            "lavfi",
            "-i",
            "sine=r=48000:f=440:d=2",
            "-c:v",
            "prores_ks",
            "-profile:v",
            "1",
            "-c:a",
            "pcm_s16le",
            prores.to_str().unwrap(),
        ]);
    }
    if !h264.exists() {
        splice_testmedia::ffmpeg(&[
            "-f",
            "lavfi",
            "-i",
            "smptehdbars=s=1280x720:r=24000/1001:d=2",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-colorspace",
            "bt709",
            "-color_primaries",
            "bt709",
            "-color_trc",
            "bt709",
            "-g",
            "12",
            h264.to_str().unwrap(),
        ]);
    }
    if !tone.exists() {
        splice_testmedia::ffmpeg(&["-f", "lavfi", "-i", "sine=r=48000:f=220:d=2", tone.to_str().unwrap()]);
    }
    Media { prores, h264, tone }
}

/// An application with its own settings folder, without a window or GPU.
pub fn app(dir: &Path) -> SpliceApp {
    app_with(dir, None)
}

/// An application with its own settings folder and an optional GPU.
pub fn app_with(dir: &Path, gpu: Option<GpuContext>) -> SpliceApp {
    let config = dir.join("config");
    SpliceApp::new(Startup { project: None, config_dir: Some(config), no_recovery: true }, gpu)
}

/// Waits until every queued probe has come back and been taken in.
pub fn wait_probes(app: &mut SpliceApp) {
    let deadline = Instant::now() + Duration::from_secs(60);
    app.wait_background(Duration::from_secs(60));
    assert!(Instant::now() < deadline && app.prober.pending() == 0, "probes did not finish");
}

/// The media item whose file is `path`.
pub fn media_id(app: &SpliceApp, path: &Path) -> splice_model::MediaId {
    let src = path.to_string_lossy();
    app.doc.project().media.iter().find(|m| m.src == src).map(|m| m.id.clone()).expect("imported")
}

/// Waits for every piece of background work the application started (probes, saves, folder
/// listings) and takes in the results.
pub fn settle(app: &mut SpliceApp) {
    app.wait_background(Duration::from_secs(60));
}
