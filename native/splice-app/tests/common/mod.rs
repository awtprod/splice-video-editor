//! Shared test helpers: synthetic media (made with the `ffmpeg` program at test time), an
//! application without a window, and waiting for background probes.

#![allow(dead_code)]

pub mod gui;
pub mod pipe;
pub mod room;
pub mod speech;
pub mod stand;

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

/// The FFmpeg a test's preferences name: the one the tests make their media with, which CI does
/// not have on PATH (`None`: look there).
pub fn users_ffmpeg() -> Option<PathBuf> {
    std::env::var_os("SPLICE_TEST_FFMPEG").map(PathBuf::from)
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
    app_started(dir, gpu, true)
}

pub fn app_started(dir: &Path, gpu: Option<GpuContext>, no_recovery: bool) -> SpliceApp {
    let config = dir.join("config");
    let first = !config.join("layout.ron").exists();
    let mut app = SpliceApp::new(
        Startup {
            project: None,
            config_dir: Some(config),
            no_recovery,
            audio: Some(splice_app::sound::null_opener(48_000, 2)),
            log_dir: None,
            alone: None,
        },
        gpu,
    );
    if first {
        // (The panels are where these tests know them; tests/assistant_panel.rs has the first
        // start's own layout.)
        app.dock = splice_app::app::default_layout();
    }
    app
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

/// Holds the first project write that reaches `stage` for a destination `matches` accepts,
/// until released (a controlled filesystem delay for ordering tests).
/// (triggered, held, released), and the condition variable that signals changes.
type GateState = std::sync::Arc<(std::sync::Mutex<(bool, bool, bool)>, std::sync::Condvar)>;

#[derive(Clone)]
pub struct Gate {
    state: GateState,
}

impl Gate {
    /// A gate and the hook to install (`app.write_hook = Some(hook)`).
    pub fn new(
        stage: splice_app::prefs::WriteStage,
        matches: impl Fn(&Path) -> bool + Send + Sync + 'static,
    ) -> (Gate, splice_app::prefs::WriteHook) {
        let g = Gate { state: Default::default() };
        let inner = g.state.clone();
        let hook: splice_app::prefs::WriteHook = std::sync::Arc::new(move |s, path: &Path| {
            if s != stage || !matches(path) {
                return;
            }
            let (lock, cv) = &*inner;
            let mut st = lock.lock().unwrap();
            // (triggered, held, released)
            if st.0 {
                return;
            }
            st.0 = true;
            st.1 = true;
            cv.notify_all();
            while !st.2 {
                st = cv.wait(st).unwrap();
            }
            st.1 = false;
        });
        (g, hook)
    }

    /// Waits until a write is held at the gate.
    pub fn wait_held(&self) {
        let (lock, cv) = &*self.state;
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut st = lock.lock().unwrap();
        while !st.1 {
            assert!(Instant::now() < deadline, "no write reached the gate");
            st = cv.wait_timeout(st, Duration::from_millis(50)).unwrap().0;
        }
    }

    /// Lets the held write go on.
    pub fn release(&self) {
        let (lock, cv) = &*self.state;
        lock.lock().unwrap().2 = true;
        cv.notify_all();
    }
}

/// Two clips of the same bursts of noise, the second starting half a second later in the sound.
pub fn same_sound_twice(dir: &std::path::Path) -> (std::path::PathBuf, std::path::PathBuf) {
    let rate = 48_000usize;
    let mut x = 4_242_424u32;
    let mut rnd = || {
        x = x.wrapping_mul(1_103_515_245).wrapping_add(12_345);
        (x >> 8) as f32 / 16_777_216.0
    };
    let total = rate * 12;
    let mut sound = vec![0.0f32; total];
    let mut t = 0usize;
    while t < total {
        let len = (rate as f32 * (0.05 + 0.25 * rnd())) as usize;
        let gap = (rate as f32 * (0.05 + 0.4 * rnd())) as usize;
        for s in sound.iter_mut().skip(t).take(len) {
            *s = (rnd() - 0.5) * 0.8;
        }
        t += len + gap;
    }
    let skip = rate / 2;
    let mut files = Vec::new();
    for (name, from) in [("a", skip), ("b", 0)] {
        let raw = dir.join(format!("{name}.f32"));
        let bytes: Vec<u8> = sound[from..from + rate * 10].iter().flat_map(|v| v.to_le_bytes()).collect();
        std::fs::write(&raw, bytes).unwrap();
        let out = dir.join(format!("angle-{name}.mov"));
        splice_testmedia::ffmpeg(&[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=s=320x180:r=24:d=10",
            "-f",
            "f32le",
            "-ar",
            "48000",
            "-ac",
            "1",
            "-i",
            raw.to_str().unwrap(),
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "pcm_s16le",
            "-shortest",
            out.to_str().unwrap(),
        ]);
        files.push(out);
    }
    (files.remove(0), files.remove(0))
}

/// Puts a mask with a track (of no film there is) on the first picture clip, and on the second a mask
/// that follows it: the second's name. With one clip only, that is copied first.
#[allow(dead_code)]
pub fn follow_a_track(app: &mut SpliceApp) -> String {
    use splice_app::commands::{Command, SelectMode};
    use splice_app::effects::{ClipFx, new_mask};
    use splice_app::keymap::Action;
    use splice_model::follow::{Follow, Thing};
    use splice_model::schema::{ClipKind, Effects, Mask};
    use splice_model::track::{Run, Sample, Samples, Track};
    let pictures = |app: &SpliceApp| {
        let all = app.doc.project().clips.iter().filter(|c| c.kind == ClipKind::Video && c.media_id.is_some());
        all.cloned().collect::<Vec<_>>()
    };
    if pictures(app).len() < 2 {
        let first = pictures(app)[0].id.clone();
        app.run(Command::Select(vec![first], SelectMode::Replace)).unwrap();
        app.run(Command::Action(Action::Copy)).unwrap();
        app.run(Command::Seek(app.doc.project().timeline_end())).unwrap();
        app.run(Command::Action(Action::Paste)).unwrap();
    }
    let two = pictures(app);
    let path = Samples::new(&[Sample { time: 0, at: [0.5; 2], scale: 1.0, rotation: 0.0 }]).unwrap();
    let runs = vec![Run { anchor: [0.5; 2], path }];
    let track = Track {
        file: "0-0".into(),
        scale: None,
        rotation: None,
        runs,
        moved: None,
        id: None,
        extra: Default::default(),
    };
    let tracked = Mask { track: Some(track), ..new_mask("ellipse") };
    let home = Thing { at: [0.5; 2], size: 1.0, turn: 0.0 };
    let follow = Follow::of(two[0].id.clone(), splice_model::track::Target::Mask(0), home, true, false);
    let following = Mask { follow: Some(follow), ..new_mask("ellipse") };
    for (clip, mask) in two.iter().zip([tracked, following]) {
        let fx =
            ClipFx { effects: Some(Effects { masks: Some(vec![mask]), ..Default::default() }), ..ClipFx::of(clip) };
        app.run(Command::SetFx(clip.id.clone(), Box::new(fx))).unwrap();
    }
    app.doc.project().media_of(&two[1]).unwrap().name.clone()
}

/// The reference's synthetic Resolve library (Python 3 and FFmpeg), or `None` (skipped unless
/// the fixtures are required).
pub fn resolve_library(dir: &Path) -> Option<serde_json::Value> {
    let out = std::process::Command::new(if cfg!(windows) { "python" } else { "python3" })
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/resolve_fixtures.py"))
        .arg("show")
        .arg(dir.join("library"))
        .arg(dir.join("media"))
        .output();
    match out {
        Ok(o) if o.status.success() => Some(serde_json::from_slice(&o.stdout).unwrap()),
        other => {
            assert!(
                std::env::var_os("SPLICE_REQUIRE_FIXTURES").is_none(),
                "the Resolve fixture could not be made: {other:?}"
            );
            eprintln!("skipped: the Resolve fixture needs Python 3 and FFmpeg");
            None
        }
    }
}
