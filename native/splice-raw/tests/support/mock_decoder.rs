//! A mock RAW decoder built into a test binary (`harness = false`): the test copies its own
//! executable under a decoder's name and the copy behaves by the name of its folder and file,
//! so nothing needs the environment and it runs on Windows as on Unix. Shared by `splice-raw`'s
//! and `splice-engine`'s vendor tests (`#[path]`).
//!
//! Roles (folder / file stem):
//! * `*/<anything>-bridge`: the Splice RAW decoder contract. Frame `i`'s red is
//!   `(start + i) × 2048 + first byte of the input × 16`, green `0x4000 × ISO/800 × 2^EV`,
//!   blue `0x2000`. Logs its arguments to `argv.log` beside itself.
//! * `slow/*`: starts a copy of itself that holds the output pipe, writes both process ids to
//!   `pids`, then sleeps without writing (cancel tests).
//! * `chatty/*`: writes 20 MB to standard error, then `licence expired`, and fails.
//! * `*/REDline`: writes the whole clip (24 frames of 64×48 16-bit TIFF, red `i × 2048`) to
//!   `--outDir`, ignoring the range, as some REDline versions do.
//! * `flood/REDline`: writes 1 MiB junk files into `--outDir` until it is stopped.

#![allow(dead_code)]

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// If this process is a mock decoder, behaves as one and exits; otherwise returns.
pub fn run_if_mock() {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("--hold") {
        std::thread::sleep(Duration::from_secs(60));
        std::process::exit(0);
    }
    let exe = std::env::current_exe().unwrap();
    let stem = exe.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let dir = exe.parent().unwrap().to_path_buf();
    let folder = dir.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let is_mock = stem.ends_with("-bridge") || stem == "REDline";
    if !is_mock {
        return;
    }
    let a = &args[1..];
    let mut log = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("argv.log")).unwrap();
    writeln!(log, "{}", serde_json::to_string(a).unwrap()).unwrap();
    drop(log);
    let opt = |name: &str| a.iter().position(|x| x == name).map(|i| a[i + 1].clone());
    match (folder.as_str(), stem.as_str()) {
        ("slow", _) => {
            let child = std::process::Command::new(&exe).arg("--hold").spawn().unwrap();
            std::fs::write(dir.join("pids"), format!("{} {}", std::process::id(), child.id())).unwrap();
            std::thread::sleep(Duration::from_secs(60));
            std::process::exit(0);
        }
        ("chatty", _) => {
            let mut e = std::io::stderr().lock();
            let line = [b'x'; 1023];
            for _ in 0..20 * 1024 {
                let _ = e.write_all(&line);
                let _ = e.write_all(b"\n");
            }
            let _ = e.write_all(b"licence expired\n");
            std::process::exit(3);
        }
        ("flood", "REDline") => {
            let out = PathBuf::from(opt("--outDir").unwrap());
            let junk = vec![0u8; 1 << 20];
            let mut i = 0u64;
            loop {
                let _ = std::fs::write(out.join(format!("junk_{i:06}.tif")), &junk);
                i += 1;
            }
        }
        (_, "REDline") => {
            let out = PathBuf::from(opt("--outDir").unwrap());
            for i in 0..24u16 {
                let rgb: Vec<u16> = (0..64 * 48).flat_map(|_| [i * 2048, 0x4000, 0x2000]).collect();
                std::fs::write(out.join(format!("frame_{i:06}.tif")), splice_raw::fixtures::rgb_tiff(64, 48, &rgb, 16))
                    .unwrap();
            }
        }
        _ => {
            let n = |k: &str| opt(k).unwrap().parse::<f64>().unwrap();
            let (w, h, start, frames) =
                (n("--width") as usize, n("--height") as usize, n("--start-frame"), n("--frames"));
            let first = std::fs::read(opt("--input").unwrap()).ok().and_then(|b| b.first().copied()).unwrap_or(0);
            let gain = n("--iso") / 800.0 * 2f64.powf(n("--exposure"));
            let mut out = std::io::stdout().lock();
            for i in 0..frames as u64 {
                let r = (((start as u64 + i) * 2048 + first as u64 * 16) & 0xFFFF) as u16;
                let g = (0x4000 as f64 * gain).min(65535.0) as u16;
                let px: Vec<u8> = [r, g, 0x2000].iter().flat_map(|v| v.to_le_bytes()).collect();
                for _ in 0..w * h {
                    out.write_all(&px).unwrap();
                }
            }
        }
    }
    std::process::exit(0);
}

/// Copies this test binary to `dir/folder/name` (with `.exe` on Windows) as a mock decoder.
pub fn install(dir: &Path, folder: &str, name: &str) -> PathBuf {
    let d = dir.join(folder);
    std::fs::create_dir_all(&d).unwrap();
    let p = d.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
    std::fs::copy(std::env::current_exe().unwrap(), &p).unwrap();
    p
}

/// The arguments each run of the mock in `exe`'s folder got (and clears the log).
pub fn calls(exe: &Path) -> Vec<Vec<String>> {
    let log = exe.parent().unwrap().join("argv.log");
    let text = std::fs::read_to_string(&log).unwrap_or_default();
    let _ = std::fs::remove_file(&log);
    text.lines().map(|l| serde_json::from_str(l).unwrap()).collect()
}

/// Whether a process is still running.
pub fn alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        // SAFETY: signal 0 only checks that the process exists.
        let r = unsafe { libc::kill(pid as i32, 0) };
        if r != 0 {
            return false;
        }
        // A zombie (exited, not yet reaped by its parent) is not running.
        std::fs::read_to_string(format!("/proc/{pid}/stat"))
            .map(|s| s.rsplit(')').next().is_some_and(|rest| !rest.trim_start().starts_with('Z')))
            .unwrap_or(true)
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{CloseHandle, WAIT_TIMEOUT};
        use windows_sys::Win32::System::Threading::{
            OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, WaitForSingleObject,
        };
        // SAFETY: plain Win32 queries on a process id; the handle is closed.
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE, 0, pid);
            if h.is_null() {
                return false;
            }
            let running = WaitForSingleObject(h, 0) == WAIT_TIMEOUT;
            CloseHandle(h);
            running
        }
    }
}

/// A scratch folder for one test run.
pub fn scratch(name: &str) -> PathBuf {
    let base = std::env::var_os("SPLICE_TEST_TMP").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    let d = base.join(format!("{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}
