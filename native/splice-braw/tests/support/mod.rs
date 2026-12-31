//! Shared by the bridge's tests: a folder of its own for each, the built bridge, the stand-in.
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{Duration, Instant};

use splice_braw_standin::{ClipFile, Release, install};
use splice_raw::RawSettings;
use splice_raw::bridge::wire::Look;
use splice_raw::bridge::{Bridge, Clip, Picture, Shot};

/// A new folder, removed afterwards.
pub struct Folder(pub PathBuf, Turn);

/// Tests run beside one another, but one that counts on when things happen, or moves gigabytes, has
/// the computer to itself: on a small one the others would make it late.
enum Turn {
    Beside(RwLockReadGuard<'static, ()>),
    Alone(RwLockWriteGuard<'static, ()>),
    /// In a process of its own ([`inside`]), which waited before it was started.
    Had,
}

static TURNS: RwLock<()> = RwLock::new(());

impl Folder {
    pub fn new(name: &str) -> Folder {
        Folder::with(name, Turn::Beside(TURNS.read().unwrap_or_else(|e| e.into_inner())))
    }

    /// For a test that runs alone.
    pub fn alone(name: &str) -> Folder {
        Folder::with(name, Turn::Alone(TURNS.write().unwrap_or_else(|e| e.into_inner())))
    }

    /// `d`, which the process that started this one made.
    pub fn given(d: PathBuf) -> Folder {
        std::fs::create_dir_all(&d).unwrap();
        Folder(d, Turn::Had)
    }

    fn with(name: &str, turn: Turn) -> Folder {
        static N: AtomicU32 = AtomicU32::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        // A space, and letters outside ASCII: paths travel to the library as they are.
        let p = std::env::temp_dir().join(format!("splice braw größe {name} {} {n}", std::process::id()));
        std::fs::create_dir_all(&p).unwrap();
        Folder(p, turn)
    }

    pub fn bridge(&self, release: Release) -> Bridge {
        let library = install(&self.0.join(format!("library {release:?}")), release);
        Bridge { program: env!("CARGO_BIN_EXE_splice-braw").into(), library }
    }

    pub fn file(&self, name: &str, c: &ClipFile) -> PathBuf {
        let p = self.0.join(name);
        c.write(&p);
        p
    }

    pub fn clip(&self, bridge: &Bridge, name: &str, c: &ClipFile) -> Clip {
        Clip { bridge: bridge.clone(), path: self.file(name, c), identity: 1 }
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        // (Windows: the library is in use until its processes are quite gone.)
        for _ in 0..50 {
            if std::fs::remove_dir_all(&self.0).is_ok() || !self.0.exists() {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

pub fn never() -> AtomicBool {
    AtomicBool::new(false)
}

/// The settings a clip gets when nothing is chosen.
pub fn camera() -> Look {
    let s = RawSettings::normalize(None, splice_raw::RawFormat::Braw, None).unwrap();
    Look::from(&s)
}

pub fn shot(index: u64, scale: u32) -> Shot {
    Shot { index, scale, look: camera() }
}

pub fn value(p: &Picture, x: u32, y: u32) -> u16 {
    let at = (y as usize * p.width as usize + x as usize) * 8;
    let v = |c: usize| u16::from_le_bytes([p.rgba[at + c], p.rgba[at + c + 1]]);
    assert!(v(0) == v(2) && v(2) == v(4) && v(6) == u16::MAX, "a grey, opaque pixel");
    v(0)
}

pub fn number(p: &Picture) -> Option<u64> {
    splice_braw_standin::read_number(p.width, p.height, |x, y| f64::from(value(p, x, y)) / 65535.0)
}

pub fn bands(p: &Picture) -> [u16; 9] {
    splice_braw_standin::read_bands(p.width, p.height, |x, y| value(p, x, y))
}

/// Whether a bridge's process is there and running (a finished one nobody has collected is not).
pub fn alive(pid: u32) -> bool {
    #[cfg(target_os = "linux")]
    return std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .is_ok_and(|s| !s.rsplit(") ").next().unwrap_or("Z").starts_with(['Z', 'X']));
    #[cfg(windows)]
    {
        let out =
            std::process::Command::new("tasklist").args(["/NH", "/FI", &format!("PID eq {pid}")]).output().unwrap();
        // (By its name, too: Windows soon gives the number of a finished process to another one.)
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .any(|l| l.starts_with("splice-braw") && l.split_whitespace().nth(1) == Some(pid.to_string().as_str()))
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = pid;
        false
    }
}

/// Waits for something that must come true soon (generously: a loaded machine is no failure).
pub fn soon(what: &str, mut is: impl FnMut() -> bool) {
    let until = Instant::now() + Duration::from_secs(20);
    while !is() {
        assert!(Instant::now() < until, "{what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// The bridge processes that have this folder's library loaded: found from outside, not by asking
/// Splice.
#[cfg(target_os = "linux")]
pub fn bridges(folder: &Path) -> Vec<u32> {
    let mut out = Vec::new();
    for e in std::fs::read_dir("/proc").unwrap().flatten() {
        let Some(pid) = e.file_name().to_str().and_then(|n| n.parse().ok()) else { continue };
        let args = std::fs::read(e.path().join("cmdline")).unwrap_or_default();
        let ours = String::from_utf8_lossy(&args).into_owned();
        if ours.contains("splice-braw\0--library") && ours.contains(&*folder.to_string_lossy()) && alive(pid) {
            out.push(pid);
        }
    }
    out
}

/// Runs a test's body in a process of its own, with the decoder's place in its environment from the
/// start: nothing writes the environment of a running process.
pub fn inside(test: &str, release: Release, body: impl FnOnce(&Path)) {
    run_inside(test, release, false, body)
}

/// [`inside`], alone.
pub fn alone_inside(test: &str, release: Release, body: impl FnOnce(&Path)) {
    run_inside(test, release, true, body)
}

fn run_inside(test: &str, release: Release, alone: bool, body: impl FnOnce(&Path)) {
    if let Some(d) = std::env::var_os("SPLICE_BRAW_TEST_FOLDER") {
        return body(Path::new(&d));
    }
    let f = if alone { Folder::alone(test) } else { Folder::new(test) };
    let bridge = f.bridge(release);
    let data = f.0.join("data");
    std::fs::create_dir_all(&data).unwrap();
    let mut c = std::process::Command::new(std::env::current_exe().unwrap());
    c.args([test, "--exact", "--nocapture", "--test-threads=1"])
        .env("SPLICE_BRAW_TEST_FOLDER", &f.0)
        .env("SPLICE_DATA_DIR", &data)
        .env("SPLICE_BRAW_BRIDGE", &bridge.program)
        .env("SPLICE_BRAW_SDK", &bridge.library)
        .env_remove("SPLICE_RAW_DECODERS");
    let status = c.status().unwrap();
    assert!(status.success(), "{test}: {status}");
    #[cfg(target_os = "linux")]
    soon("no process is left behind", || bridges(&f.0).is_empty());
}
