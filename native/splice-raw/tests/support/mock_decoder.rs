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
//! * `late/*`: as the contract, 1.6 s later.
//! * `escape/*`: the same, but the copy leaves the decoder's process group (Unix: its own
//!   group), as a vendor tool's helper might.
//! * `daemon/*`: double-forks a helper the way a daemon does (a middle process starts it in a
//!   new session and exits at once, so it is re-parented away from the decoder), writes the
//!   decoder's and the helper's process ids to `pids`, then sleeps.
//! * `cleandaemon/*`: the same, but the helper starts with an empty environment (nothing the
//!   decoder was given reaches it).
//! * `brief/*`: the same, but the helper exits after 100 ms while the decoder keeps running.
//! * `copied/*`: writes its own environment to `env` (one `name=value` per line) and its
//!   process id to `pids`, then sleeps (a test starts an unrelated process with that copy).
//! * `stream*/*`: starts a helper outside its group, writes `ready`, then streams frames
//!   until its output is closed (a cancel while frames flow).
//! * `churn*/*`: starts a helper outside its group that keeps starting short-lived workers
//!   (two at a time), writing `ready` after ten (a cancel while a fork is under way).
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
    if args.get(1).map(String::as_str) == Some("--brief") {
        std::thread::sleep(Duration::from_millis(100));
        std::process::exit(0);
    }
    if args.get(1).map(String::as_str) == Some("--middle") {
        // The middle of a double fork: start the helper detached (Unix: its own session;
        // Windows: a new process group, no console), note its id, exit.
        let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
        cmd.arg(if args.get(3).map(String::as_str) == Some("brief") { "--brief" } else { "--hold" });
        if args.get(3).map(String::as_str) == Some("clean") {
            cmd.env_clear();
        }
        cmd.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            // SAFETY: setsid(2) in the child before exec; async-signal-safe.
            unsafe {
                cmd.pre_exec(|| {
                    libc::setsid();
                    Ok(())
                });
            }
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            // CREATE_NEW_PROCESS_GROUP | DETACHED_PROCESS
            cmd.creation_flags(0x0000_0200 | 0x0000_0008);
        }
        let helper = cmd.spawn().unwrap();
        std::fs::write(&args[2], helper.id().to_string()).unwrap();
        std::process::exit(0);
    }
    #[cfg(unix)]
    if args.get(1).map(String::as_str) == Some("--churn") {
        // A job runner forking short-lived workers as fast as it can, two alive at a time (a
        // cancel lands while a fork is under way). Single-threaded here, so a bare fork is safe.
        let ready = PathBuf::from(&args[2]);
        let mut live = std::collections::VecDeque::new();
        for i in 0..20_000u32 {
            // SAFETY: fork(2) in a single-threaded process; the child only sleeps and exits.
            let pid = unsafe { libc::fork() };
            if pid == 0 {
                // SAFETY: async-signal-safe calls only, then _exit.
                unsafe {
                    libc::sleep(60);
                    libc::_exit(0);
                }
            }
            if pid > 0 {
                live.push_back(pid);
            }
            if live.len() > 2 {
                let old = live.pop_front().unwrap();
                // SAFETY: our own child: kill it and reap it.
                unsafe {
                    libc::kill(old, libc::SIGKILL);
                    libc::waitpid(old, std::ptr::null_mut(), 0);
                }
            }
            if i == 10 {
                std::fs::write(&ready, b"").unwrap();
            }
        }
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
    // (One write: others may run at the same time.)
    log.write_all(format!("{}\n", serde_json::to_string(a).unwrap()).as_bytes()).unwrap();
    drop(log);
    let opt = |name: &str| a.iter().position(|x| x == name).map(|i| a[i + 1].clone());
    // A helper outside the decoder's process group (Unix), with no part in its pipes.
    let escaped = |args: &[&str]| {
        let mut cmd = std::process::Command::new(&exe);
        cmd.args(args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        cmd.spawn().unwrap()
    };
    if folder.starts_with("stream") {
        escaped(&["--hold"]);
        std::fs::write(dir.join("ready"), b"").unwrap();
        let block = vec![0u8; 1 << 16];
        let mut out = std::io::stdout().lock();
        while out.write_all(&block).is_ok() {}
        std::process::exit(0);
    }
    if folder.starts_with("churn") {
        escaped(&["--churn", &dir.join("ready").to_string_lossy()]);
        std::thread::sleep(Duration::from_secs(60));
        std::process::exit(0);
    }
    if folder == "copied" {
        let env: String = std::env::vars_os()
            .filter_map(|(k, v)| Some(format!("{}={}\n", k.into_string().ok()?, v.into_string().ok()?)))
            .collect();
        std::fs::write(dir.join("env"), env).unwrap();
        std::fs::write(dir.join("pids.tmp"), std::process::id().to_string()).unwrap();
        std::fs::rename(dir.join("pids.tmp"), dir.join("pids")).unwrap();
        std::thread::sleep(Duration::from_secs(60));
        std::process::exit(0);
    }
    if folder == "daemon" || folder == "cleandaemon" || folder == "brief" {
        let note = dir.join("helper");
        let clean = match folder.as_str() {
            "cleandaemon" => "clean",
            "brief" => "brief",
            _ => "env",
        };
        let mut middle = std::process::Command::new(&exe)
            .args(["--middle", &note.to_string_lossy(), clean])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        middle.wait().unwrap();
        let helper = std::fs::read_to_string(&note).unwrap();
        std::fs::write(dir.join("pids.tmp"), format!("{} {helper}", std::process::id())).unwrap();
        std::fs::rename(dir.join("pids.tmp"), dir.join("pids")).unwrap();
        std::thread::sleep(Duration::from_secs(60));
        std::process::exit(0);
    }
    match (folder.as_str(), stem.as_str()) {
        ("slow" | "escape", _) => {
            let mut cmd = std::process::Command::new(&exe);
            cmd.arg("--hold");
            #[cfg(unix)]
            if folder == "escape" {
                use std::os::unix::process::CommandExt;
                cmd.process_group(0);
            }
            let child = cmd.spawn().unwrap();
            // Written whole, then renamed: a reader never sees half of it.
            std::fs::write(dir.join("pids.tmp"), format!("{} {}", std::process::id(), child.id())).unwrap();
            std::fs::rename(dir.join("pids.tmp"), dir.join("pids")).unwrap();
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
            if folder == "late" {
                std::thread::sleep(Duration::from_millis(1600));
            }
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

/// A process pinned while it runs (Linux: a pidfd; Windows: a process handle), so its exit can
/// be awaited and a later process with the same id is never mistaken for it.
pub struct Watch {
    pid: u32,
    #[cfg(target_os = "linux")]
    fd: i32,
    #[cfg(windows)]
    handle: windows_sys::Win32::Foundation::HANDLE,
}

// SAFETY: a pidfd or process handle may be used and closed from any thread.
unsafe impl Send for Watch {}

/// Pins `pid` (call while it runs).
pub fn watch(pid: u32) -> Watch {
    #[cfg(target_os = "linux")]
    {
        // SAFETY: pidfd_open(2) with a pid and no flags.
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as i32, 0) } as i32;
        assert!(fd >= 0, "pidfd_open({pid}) failed: is it running?");
        Watch { pid, fd }
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Threading::{
            OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
        };
        // SAFETY: OpenProcess on a process id; the handle is closed on drop.
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE, 0, pid) };
        assert!(!handle.is_null(), "OpenProcess({pid}) failed: is it running?");
        Watch { pid, handle }
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    Watch { pid }
}

impl Watch {
    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// Whether it has exited within `limit` (a zombie counts as exited).
    pub fn exits_within(&self, limit: Duration) -> bool {
        #[cfg(target_os = "linux")]
        {
            let mut p = libc::pollfd { fd: self.fd, events: libc::POLLIN, revents: 0 };
            // SAFETY: poll(2) on our own descriptor.
            unsafe { libc::poll(&mut p, 1, limit.as_millis() as i32) > 0 }
        }
        #[cfg(windows)]
        {
            use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
            use windows_sys::Win32::System::Threading::WaitForSingleObject;
            // SAFETY: waiting on our own process handle.
            unsafe { WaitForSingleObject(self.handle, limit.as_millis() as u32) == WAIT_OBJECT_0 }
        }
        #[cfg(not(any(target_os = "linux", windows)))]
        {
            let until = std::time::Instant::now() + limit;
            loop {
                // SAFETY: signal 0 only checks that the process exists.
                if unsafe { libc::kill(self.pid as i32, 0) } != 0 {
                    return true;
                }
                if std::time::Instant::now() >= until {
                    return false;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }

    pub fn running(&self) -> bool {
        !self.exits_within(Duration::ZERO)
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        #[cfg(target_os = "linux")]
        // SAFETY: closing our own descriptor once.
        unsafe {
            libc::close(self.fd);
        }
        #[cfg(windows)]
        // SAFETY: closing our own handle once.
        unsafe {
            windows_sys::Win32::Foundation::CloseHandle(self.handle);
        }
    }
}

/// Waits for the mock's `pids` file (both process ids), at most `limit`.
pub fn wait_for_pids(dir: &Path, limit: Duration) -> Vec<u32> {
    let pids = dir.join("pids");
    let until = std::time::Instant::now() + limit;
    while !pids.is_file() {
        assert!(std::time::Instant::now() < until, "the mock never wrote its process ids");
        std::thread::sleep(Duration::from_millis(10));
    }
    std::fs::read_to_string(&pids).unwrap().split_whitespace().map(|p| p.parse().unwrap()).collect()
}

/// Processes still running (not zombies) whose command line names `dir` (Linux: every copy
/// of the mock runs from a folder under it).
#[cfg(target_os = "linux")]
pub fn running_under(dir: &Path) -> Vec<i32> {
    let needle = dir.to_string_lossy().into_owned();
    let mut out = Vec::new();
    let Ok(procs) = std::fs::read_dir("/proc") else { return out };
    for e in procs.flatten() {
        let Ok(pid) = e.file_name().to_string_lossy().parse::<i32>() else { continue };
        let Ok(cmd) = std::fs::read(e.path().join("cmdline")) else { continue };
        if !String::from_utf8_lossy(&cmd).contains(&needle) {
            continue;
        }
        let Ok(stat) = std::fs::read_to_string(e.path().join("stat")) else { continue };
        let state = stat.rsplit_once(')').and_then(|(_, r)| r.trim_start().chars().next());
        if !matches!(state, Some('Z' | 'X')) {
            out.push(pid);
        }
    }
    out
}

/// A scratch folder for one test run.
pub fn scratch(name: &str) -> PathBuf {
    let base = std::env::var_os("SPLICE_TEST_TMP").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    let d = base.join(format!("{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}
