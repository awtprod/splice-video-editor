//! The log file, crash reports and bug reports.
//!
//! Everything the editor logs goes to standard error as before (`RUST_LOG`, default `warn`) and
//! to a rotating log file in the logs folder ([`logs_dir_for`]): Splice's own messages from
//! `info` up, other libraries' from `warn` up, `splice.log` plus four older files of at most
//! 2 MiB each. The start of every session logs the version, the system, the GPU, the sound
//! device and the FFmpeg libraries.
//!
//! A panic writes a crash report beside the log (`crash-<time>-<pid>.txt`): the message and where,
//! the backtrace, the version and system, the last command run and the last log lines. It holds no
//! project contents (no media, edits or titles; the log lines name files and commands). A panic on
//! the main thread, which ends the editor, also marks the report for the next launch, which
//! offers to open the folder or copy the report; on Windows, where the editor has no console, a
//! message box says where it is. Nothing is ever sent anywhere: Help → Report a bug… opens the
//! folder and a pre-filled GitHub issue for the person to complete and submit.

use std::collections::VecDeque;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

/// The current log file; older ones are `splice.log.1` (newest) to `splice.log.4`.
pub const LOG_NAME: &str = "splice.log";
/// Names the crash report the next launch offers (one line: its file name).
pub const PENDING: &str = "crash-pending.txt";
const KEEP: usize = 4;
const MAX_BYTES: u64 = 2 << 20;
const RECENT: usize = 200;
/// Where bug reports go.
pub const ISSUES_URL: &str = "https://github.com/awtprod/splice-video-editor/issues/new";

/// The logs folder: `SPLICE_LOG_DIR`; else `logs` in the settings folder when one was chosen
/// (`--config DIR`, `SPLICE_CONFIG_DIR`); else `%LOCALAPPDATA%\Splice\logs` on Windows,
/// `$XDG_STATE_HOME/splice/logs` (default `~/.local/state/splice/logs`) elsewhere.
pub fn logs_dir_for(config: Option<&Path>) -> PathBuf {
    let env = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    if let Some(d) = env("SPLICE_LOG_DIR") {
        return d;
    }
    if let Some(c) = config.map(Path::to_path_buf).or_else(|| env("SPLICE_CONFIG_DIR")) {
        return c.join("logs");
    }
    #[cfg(windows)]
    let base = env("LOCALAPPDATA").map(|d| d.join("Splice"));
    #[cfg(not(windows))]
    let base =
        env("XDG_STATE_HOME").or_else(|| env("HOME").map(|h| h.join(".local").join("state"))).map(|d| d.join("splice"));
    base.unwrap_or_else(|| std::env::temp_dir().join("splice")).join("logs")
}

struct LogFile {
    dir: PathBuf,
    file: Option<std::fs::File>,
    written: u64,
}

static FILE: Mutex<Option<LogFile>> = Mutex::new(None);
static RECENT_LINES: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());
static LAST_COMMAND: Mutex<Option<String>> = Mutex::new(None);

/// Logs to standard error (as `env_logger` with `RUST_LOG`, default `warn`) and to the log file
/// in `dir` (made if missing). A log file that cannot be opened leaves standard error only.
pub fn init(dir: &Path) {
    let stderr = env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn")).build();
    let max = stderr.filter().max(log::LevelFilter::Info);
    match open_log(dir) {
        Ok(f) => *lock(&FILE) = Some(f),
        Err(e) => eprintln!("splice-app: no log file in {}: {e}", dir.display()),
    }
    if log::set_boxed_logger(Box::new(Logger { stderr })).is_ok() {
        log::set_max_level(max);
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn open_log(dir: &Path) -> std::io::Result<LogFile> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join(LOG_NAME);
    let file = std::fs::OpenOptions::new().create(true).append(true).open(&path)?;
    let written = file.metadata().map(|m| m.len()).unwrap_or(0);
    Ok(LogFile { dir: dir.to_path_buf(), file: Some(file), written })
}

impl LogFile {
    fn write(&mut self, line: &str) {
        if self.written + line.len() as u64 + 1 > MAX_BYTES {
            self.rotate();
        }
        if let Some(f) = &mut self.file
            && writeln!(f, "{line}").is_ok()
        {
            self.written += line.len() as u64 + 1;
        }
    }

    /// `splice.log` becomes `splice.log.1`, `.1` becomes `.2` and so on; the oldest goes.
    fn rotate(&mut self) {
        self.file = None;
        let name = |i: usize| self.dir.join(if i == 0 { LOG_NAME.to_string() } else { format!("{LOG_NAME}.{i}") });
        let _ = std::fs::remove_file(name(KEEP));
        for i in (0..KEEP).rev() {
            let _ = std::fs::rename(name(i), name(i + 1));
        }
        self.file = std::fs::OpenOptions::new().create(true).append(true).open(name(0)).ok();
        self.written = 0;
    }
}

struct Logger {
    stderr: env_logger::Logger,
}

/// What goes to the file: Splice's own messages from `info`, everyone else's from `warn`.
fn to_file(m: &log::Metadata) -> bool {
    let own = m.target().starts_with("splice");
    m.level() <= if own { log::Level::Info } else { log::Level::Warn }
}

impl log::Log for Logger {
    fn enabled(&self, m: &log::Metadata) -> bool {
        self.stderr.enabled(m) || to_file(m)
    }

    fn log(&self, r: &log::Record) {
        if self.stderr.matches(r) {
            self.stderr.log(r);
        }
        if to_file(r.metadata()) {
            record(&format!("{} {:<5} {}: {}", utc_now(), r.level(), r.target(), r.args()));
        }
    }

    fn flush(&self) {
        if let Some(f) = lock(&FILE).as_mut().and_then(|f| f.file.as_mut()) {
            let _ = f.flush();
        }
    }
}

/// Keeps `line` among the recent lines and writes it to the log file (if there is one).
fn record(line: &str) {
    {
        let mut recent = lock(&RECENT_LINES);
        if recent.len() == RECENT {
            recent.pop_front();
        }
        recent.push_back(line.to_string());
    }
    if let Some(f) = lock(&FILE).as_mut() {
        f.write(line);
    }
}

/// Notes the command about to run (its kind only, nothing of the project), for crash reports.
pub fn note_command(kind: &str) {
    *lock(&LAST_COMMAND) = Some(kind.to_string());
}

/// The kind of a command from its debug form: `Open(\"/x\")` → `Open`.
pub fn command_kind(debug: &str) -> &str {
    let end = debug.find(['(', ' ', '{']).unwrap_or(debug.len());
    &debug[..end]
}

/// The system, as precisely as it is cheap to say: `Debian GNU/Linux 12 (bookworm), kernel
/// 6.1.0 (linux-x86_64)`, `Windows 11 Pro 24H2, build 26100 (windows-x86_64)`.
pub fn os_description() -> &'static str {
    static OS: OnceLock<String> = OnceLock::new();
    OS.get_or_init(|| {
        let plain = format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH);
        #[cfg(target_os = "linux")]
        {
            let pretty = std::fs::read_to_string("/etc/os-release").ok().and_then(|t| {
                t.lines().find_map(|l| l.strip_prefix("PRETTY_NAME=").map(|v| v.trim_matches('"').to_string()))
            });
            let kernel = std::fs::read_to_string("/proc/sys/kernel/osrelease").ok().map(|k| k.trim().to_string());
            match (pretty, kernel) {
                (Some(p), Some(k)) => format!("{p}, kernel {k} ({plain})"),
                (Some(p), None) => format!("{p} ({plain})"),
                (None, Some(k)) => format!("kernel {k} ({plain})"),
                (None, None) => plain,
            }
        }
        #[cfg(windows)]
        {
            let key = "SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion";
            let parts: Vec<String> = ["ProductName", "DisplayVersion", "CurrentBuild"]
                .iter()
                .filter_map(|v| windows::registry_text(key, v))
                .collect();
            match parts.as_slice() {
                [name, release, build] => format!("{name} {release}, build {build} ({plain})"),
                [] => plain,
                other => format!("{} ({plain})", other.join(" ")),
            }
        }
        #[cfg(not(any(target_os = "linux", windows)))]
        plain
    })
}

/// Logs what a bug report needs to know about this session.
pub fn log_session(gpu: &str, sound: &str) {
    log::info!("Splice {} on {}", crate::about::build_info().line(), os_description());
    log::info!("GPU: {gpu}");
    log::info!("sound: {sound}");
    for l in crate::about::ffmpeg_lines() {
        log::info!("FFmpeg: {l}");
    }
}

/// The text of a crash report.
pub fn report_text(
    message: &str,
    location: &str,
    thread: &str,
    backtrace: &str,
    last: Option<&str>,
    recent: &[String],
) -> String {
    let mut t = String::new();
    t.push_str("Splice crash report\n\n");
    t.push_str(&format!("Version: {}\n", crate::about::build_info().line()));
    t.push_str(&format!("System: {}\n", os_description()));
    t.push_str(&format!("Time: {}\n", utc_now()));
    t.push_str(&format!("Thread: {thread}\n"));
    t.push_str(&format!("Panic: {message}\n"));
    t.push_str(&format!("At: {location}\n"));
    t.push_str(&format!("Last command: {}\n\n", last.unwrap_or("none")));
    t.push_str("Backtrace:\n");
    t.push_str(backtrace.trim_end());
    t.push_str("\n\nRecent log lines (oldest first):\n");
    for l in recent {
        t.push_str(l);
        t.push('\n');
    }
    t.push_str(
        "\nThis report holds no project contents (no media, edits or titles). Please attach it to a bug report: \
         Help > Report a bug... in Splice.\n",
    );
    t
}

/// Writes a crash report into `dir` (made if missing) and, when `fatal`, marks it for the next
/// launch ([`PENDING`]). Returns the report's path.
pub fn write_report(dir: &Path, text: &str, fatal: bool) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let stamp: String = utc_now().chars().filter(|c| c.is_ascii_digit()).collect();
    let mut n = 0;
    let (path, mut f) = loop {
        let suffix = if n == 0 { String::new() } else { format!("-{n}") };
        let path = dir.join(format!("crash-{stamp}-{}{suffix}.txt", std::process::id()));
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(f) => break (path, f),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && n < 100 => n += 1,
            Err(e) => return Err(e),
        }
    };
    f.write_all(text.as_bytes())?;
    f.sync_all()?;
    if fatal {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let tmp = dir.join(format!("{PENDING}.tmp"));
        std::fs::write(&tmp, format!("{name}\n"))?;
        std::fs::rename(&tmp, dir.join(PENDING))?;
    }
    Ok(path)
}

/// The crash report the last session left for this launch to offer, if it is still there.
pub fn pending_report(dir: &Path) -> Option<PathBuf> {
    let name = std::fs::read_to_string(dir.join(PENDING)).ok()?;
    let name = name.trim();
    // A plain file name in the folder, nothing else.
    if name.is_empty() || name.contains(['/', '\\']) || name.starts_with('.') {
        return None;
    }
    Some(dir.join(name)).filter(|p| p.is_file())
}

/// The next launch has offered the report: it is not offered again (the report stays).
pub fn clear_pending(dir: &Path) {
    let _ = std::fs::remove_file(dir.join(PENDING));
}

/// Writes a crash report for every panic (see the module). `dialog`: tell the person on Windows
/// (a message box) when the main thread panics.
pub fn install_panic_hook(dir: PathBuf, dialog: bool) {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let thread = std::thread::current();
        let name = thread.name().unwrap_or("unnamed").to_string();
        let fatal = name == "main";
        let message = info
            .payload()
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "(no message)".to_string());
        let location = info.location().map(|l| l.to_string()).unwrap_or_else(|| "unknown".to_string());
        let backtrace = std::backtrace::Backtrace::force_capture().to_string();
        // try_lock: a panic while one of these is held must not hang here.
        let last = LAST_COMMAND.try_lock().ok().and_then(|l| l.clone());
        let recent: Vec<String> = RECENT_LINES.try_lock().map(|r| r.iter().cloned().collect()).unwrap_or_default();
        let text = report_text(&message, &location, &name, &backtrace, last.as_deref(), &recent);
        match write_report(&dir, &text, fatal) {
            Ok(path) => {
                if let Ok(mut f) = FILE.try_lock()
                    && let Some(f) = f.as_mut()
                {
                    f.write(&format!(
                        "{} ERROR splice_app::crash: panic on {name}: crash report {}",
                        utc_now(),
                        path.display()
                    ));
                }
                eprintln!("splice-app: crash report written to {}", path.display());
                #[cfg(windows)]
                if dialog && fatal {
                    windows::message_box(&format!(
                        "Splice closed unexpectedly.\n\nA crash report was written to\n{}\n\nSplice offers it the next time it starts; please attach it to a bug report.",
                        path.display()
                    ));
                }
            }
            Err(e) => eprintln!("splice-app: no crash report in {}: {e}", dir.display()),
        }
        #[cfg(not(windows))]
        let _ = dialog;
        previous(info);
    }));
}

/// A pre-filled GitHub issue: the version, system, GPU and FFmpeg filled in, the rest for the
/// person to write. Nothing is sent until they submit it in their browser.
pub fn issue_url(gpu: Option<&str>) -> String {
    let mut body = String::new();
    body.push_str("**What I did**\n\n\n**What I expected**\n\n\n**What happened**\n\n\n");
    body.push_str("**After a crash**: attach the newest `crash-*.txt` from the folder Splice just opened, and say whether Recover brought your work back.\n\n");
    body.push_str("**Details** (from Splice)\n\n```\n");
    body.push_str(&format!("Version: {}\nSystem: {}\n", crate::about::build_info().line(), os_description()));
    if let Some(g) = gpu {
        body.push_str(&format!("GPU: {g}\n"));
    }
    for l in crate::about::ffmpeg_lines().iter().take(1) {
        body.push_str(&format!("FFmpeg: {l}\n"));
    }
    body.push_str("```\n");
    format!("{ISSUES_URL}?body={}", percent_encode(&body))
}

/// Percent-encodes everything but unreserved characters (RFC 3986).
pub fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Opens a folder or a web address with the system's handler (the file manager, the browser).
pub fn open_external(target: &str) -> Result<(), String> {
    #[cfg(windows)]
    {
        windows::shell_open(target)
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open").arg(target).spawn().map(|_| ()).map_err(|e| format!("open {target}: {e}"))
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        std::process::Command::new("xdg-open")
            .arg(target)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("xdg-open {target}: {e}"))
    }
}

/// `2026-12-07 16:40:01Z`.
pub fn utc_now() -> String {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let (days, rem) = ((secs / 86_400) as i64, secs % 86_400);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}Z", rem / 3600, rem % 3600 / 60, rem % 60)
}

#[cfg(windows)]
mod windows {
    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub fn message_box(text: &str) {
        use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MB_SETFOREGROUND, MessageBoxW};
        let (text, caption) = (wide(text), wide("Splice"));
        // SAFETY: two NUL-terminated UTF-16 strings that outlive the call; no owner window.
        unsafe {
            MessageBoxW(std::ptr::null_mut(), text.as_ptr(), caption.as_ptr(), MB_OK | MB_ICONERROR | MB_SETFOREGROUND);
        }
    }

    pub fn shell_open(target: &str) -> Result<(), String> {
        use windows_sys::Win32::UI::Shell::ShellExecuteW;
        use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        let (verb, file) = (wide("open"), wide(target));
        // SAFETY: NUL-terminated UTF-16 strings that outlive the call; null for the rest.
        let r = unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                verb.as_ptr(),
                file.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                SW_SHOWNORMAL,
            )
        };
        // Success is a value above 32.
        if r as usize > 32 { Ok(()) } else { Err(format!("could not open {target} (error {})", r as usize)) }
    }

    /// A text value from the registry (HKEY_LOCAL_MACHINE).
    pub fn registry_text(key: &str, value: &str) -> Option<String> {
        use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
        let (key, value) = (wide(key), wide(value));
        let mut buf = [0u16; 256];
        let mut bytes = (buf.len() * 2) as u32;
        // SAFETY: NUL-terminated strings and a buffer whose size in bytes is passed with it.
        let r = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                key.as_ptr(),
                value.as_ptr(),
                RRF_RT_REG_SZ,
                std::ptr::null_mut(),
                buf.as_mut_ptr().cast(),
                &mut bytes,
            )
        };
        if r != 0 {
            return None;
        }
        let n = (bytes as usize / 2).min(buf.len());
        let s = String::from_utf16_lossy(&buf[..n]).trim_end_matches('\0').trim().to_string();
        (!s.is_empty()).then_some(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("splice-crashlog-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn a_fatal_report_is_offered_once_and_kept() {
        let dir = scratch("report");
        let text = report_text("boom", "src/x.rs:1:2", "main", "0: frame", Some("Save"), &["a line".to_string()]);
        for needle in ["Panic: boom", "At: src/x.rs:1:2", "Last command: Save", "0: frame", "a line", "Version: "] {
            assert!(text.contains(needle), "{needle} in {text}");
        }
        let path = write_report(&dir, &text, true).unwrap();
        assert_eq!(pending_report(&dir).as_deref(), Some(path.as_path()));
        clear_pending(&dir);
        assert_eq!(pending_report(&dir), None);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text, "the report itself stays");
        // A worker thread's panic is written, not offered.
        let other = write_report(&dir, &text, false).unwrap();
        assert_ne!(other, path);
        assert_eq!(pending_report(&dir), None);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_pending_name_outside_the_folder_is_ignored() {
        let dir = scratch("pending");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(PENDING), "../elsewhere.txt\n").unwrap();
        assert_eq!(pending_report(&dir), None);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_log_rotates_and_keeps_four_older_files() {
        let dir = scratch("rotate");
        let mut f = open_log(&dir).unwrap();
        let line = "x".repeat(1000);
        for _ in 0..(MAX_BYTES as usize / 1000 + 1) * 6 {
            f.write(&line);
        }
        let mut names: Vec<String> =
            std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        assert_eq!(names, ["splice.log", "splice.log.1", "splice.log.2", "splice.log.3", "splice.log.4"]);
        for n in &names {
            assert!(std::fs::metadata(dir.join(n)).unwrap().len() <= MAX_BYTES);
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_issue_link_is_prefilled_and_sends_nothing() {
        let url = issue_url(Some("lavapipe (Vulkan)"));
        assert!(url.starts_with(ISSUES_URL));
        assert!(url.contains("Version%3A%20") && url.contains("lavapipe%20%28Vulkan%29"), "{url}");
        assert!(!url.contains(' ') && !url.contains('\n'));
        assert_eq!(command_kind("Open(\"/x/y.splice\")"), "Open");
        assert_eq!(command_kind("Save"), "Save");
        assert_eq!(command_kind("Trim { clip: 1 }"), "Trim");
    }

    #[test]
    fn dates_are_civil_utc() {
        let s = utc_now();
        assert_eq!(s.len(), 20, "{s}");
        assert!(s.ends_with('Z') && s.as_bytes()[4] == b'-' && s.as_bytes()[10] == b' ');
    }

    #[test]
    fn logs_follow_a_chosen_settings_folder() {
        // (SPLICE_LOG_DIR is not set in the test environment.)
        if std::env::var_os("SPLICE_LOG_DIR").is_none() {
            assert_eq!(logs_dir_for(Some(Path::new("/x/config"))), Path::new("/x/config").join("logs"));
        }
    }
}
