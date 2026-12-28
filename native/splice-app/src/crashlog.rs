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
/// The longest log record kept (longer ones are cut, so the file stays within its size).
const MAX_RECORD: usize = 8 << 10;
/// Recent lines and their length in a crash report.
const REPORT_LINES: usize = 60;
const REPORT_LINE: usize = 1000;
/// Crash reports kept in the folder (the oldest go when Splice starts).
const KEEP_REPORTS: usize = 20;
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

/// Says something on standard error, if anybody still reads it. (`eprintln!` panics when the program
/// that started this one has closed it.)
pub fn tell(what: impl std::fmt::Display) {
    let _ = writeln!(std::io::stderr(), "splice-app: {what}");
}

/// Logs to standard error (as `env_logger` with `RUST_LOG`, default `warn`) and to the log file
/// in `dir` (made if missing). A log file that cannot be opened leaves standard error only.
pub fn init(dir: &Path) {
    let stderr = env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn")).build();
    let max = stderr.filter().max(log::LevelFilter::Info);
    match open_log(dir) {
        Ok(f) => *lock(&FILE) = Some(f),
        Err(e) => {
            let _ = writeln!(std::io::stderr(), "splice-app: no log file in {}: {e}", dir.display());
        }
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
        let line = &cut(line, MAX_RECORD);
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
            // Known paths, the home folder and the user name out before it is kept anywhere:
            // messages that are not Splice's own (FFmpeg's, the system's) can name files.
            let msg = splice_media::redact::scrub(&r.args().to_string());
            record(&format!("{} {:<5} {}: {msg}", utc_now(), r.level(), r.target()));
        }
    }

    fn flush(&self) {
        if let Some(f) = lock(&FILE).as_mut().and_then(|f| f.file.as_mut()) {
            let _ = f.flush();
        }
    }
}

/// `s` cut to at most `max` bytes (at a character boundary), marked when cut.
fn cut(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{} [{} more bytes]", &s[..end], s.len() - end)
}

/// Keeps `line` among the recent lines and writes it to the log file (if there is one).
fn record(line: &str) {
    let line = &cut(line, MAX_RECORD);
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
                [name, release, build] => {
                    format!("{} {release}, build {build} ({plain})", windows_name(name, build))
                }
                [] => plain,
                other => format!("{} ({plain})", other.join(" ")),
            }
        }
        #[cfg(not(any(target_os = "linux", windows)))]
        plain
    })
}

/// Windows's name. (Windows 11 calls itself Windows 10 where it is asked; its builds begin at 22000.)
#[cfg(any(windows, test))]
fn windows_name(name: &str, build: &str) -> String {
    let eleven = build.parse::<u32>().is_ok_and(|b| b >= 22_000);
    if eleven { name.replace("Windows 10", "Windows 11") } else { name.into() }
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

/// A panic, captured on the panicking thread; written by [`write_crash`] on the writer thread.
struct Crash {
    message: String,
    location: String,
    thread: String,
    /// Captured, not yet resolved: symbols are looked up when it is written.
    backtrace: std::backtrace::Backtrace,
    last: Option<String>,
    recent: Vec<String>,
    fatal: bool,
    /// The fatal panic waits (a bounded time) for its report to be on disk.
    written: Option<std::sync::mpsc::SyncSender<PathBuf>>,
}

static WRITER: OnceLock<std::sync::mpsc::Sender<Crash>> = OnceLock::new();
static LAST_REPORT: Mutex<Option<PathBuf>> = Mutex::new(None);
static WRITTEN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// The thread that installed the hook: the editor's own (its uncaught panic ends the editor).
static MAIN: OnceLock<std::thread::ThreadId> = OnceLock::new();
/// How long the fatal panic waits for its report before the editor ends anyway. Naming the
/// functions of the backtrace alone can take several seconds on a busy computer.
const FATAL_WAIT: std::time::Duration = std::time::Duration::from_secs(20);

/// Writes a crash report, shareable (see [`redact`]), and notes it in the log (writer thread).
fn write_crash(dir: &Path, c: Crash) -> std::io::Result<PathBuf> {
    let text = redact(&report_text(
        &c.message,
        &c.location,
        &c.thread,
        &c.backtrace.to_string(),
        c.last.as_deref(),
        &c.recent,
    ));
    let path = write_report(dir, &text, c.fatal)?;
    WRITTEN.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    if c.fatal {
        *lock(&LAST_REPORT) = Some(path.clone());
    }
    if let Some(f) = lock(&FILE).as_mut() {
        f.write(&format!(
            "{} ERROR splice_app::crash: panic on {}: crash report {}",
            utc_now(),
            c.thread,
            path.display()
        ));
    }
    // Never a panic here: standard error may be closed or full.
    let _ = writeln!(std::io::stderr(), "splice-app: crash report written to {}", path.display());
    if let Some(done) = c.written {
        let _ = done.try_send(path.clone());
    }
    Ok(path)
}

/// Crash reports written since the hook was installed (tests).
pub fn reports_written() -> usize {
    WRITTEN.load(std::sync::atomic::Ordering::Acquire)
}

/// The crash report the editor's last fatal panic wrote, if any.
pub fn last_report() -> Option<PathBuf> {
    LAST_REPORT.try_lock().ok().and_then(|l| l.clone())
}

/// Writes a crash report for every panic (see the module), keeping the newest reports only.
///
/// On the panicking thread, whichever it is, the hook only captures: the message, where, the
/// backtrace (resolved later), the last command and recent log lines, taking no lock another
/// thread may hold (`try_lock`), and hands them to the writer thread, a thread of its own that
/// does all the file work. A panic the program survives (any worker's; a caught one on the
/// editor's thread, [`splice_render::panic_is_caught`]) goes on at once, whatever the disk
/// does. Only the editor thread's uncaught panic, which ends the editor, waits for its report to
/// be written (at most [`FATAL_WAIT`]) and has it marked for the next launch. Call from the
/// editor's own thread.
pub fn install_panic_hook(dir: PathBuf) {
    prune_reports(&dir, KEEP_REPORTS);
    let _ = MAIN.set(std::thread::current().id());
    let (tx, rx) = std::sync::mpsc::channel::<Crash>();
    let spawned = std::thread::Builder::new().name("splice-crash-writer".into()).spawn(move || {
        for c in rx {
            let _ = write_crash(&dir, c);
        }
    });
    if spawned.is_ok() {
        let _ = WRITER.set(tx);
    }
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let current = std::thread::current();
        let name = current.name().unwrap_or("unnamed").to_string();
        let fatal = MAIN.get() == Some(&current.id()) && !splice_render::panic_is_caught();
        let message = info
            .payload()
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "(no message)".to_string());
        let (done, wait) = if fatal {
            let (tx, rx) = std::sync::mpsc::sync_channel(1);
            (Some(tx), Some(rx))
        } else {
            (None, None)
        };
        let crash = Crash {
            message: cut(&message, 4096),
            location: info.location().map(|l| l.to_string()).unwrap_or_else(|| "unknown".to_string()),
            fatal,
            thread: name,
            backtrace: std::backtrace::Backtrace::force_capture(),
            // try_lock: a panic while one of these is held must not wait here.
            last: LAST_COMMAND.try_lock().ok().and_then(|l| l.clone()),
            recent: RECENT_LINES
                .try_lock()
                .map(|r| {
                    let skip = r.len().saturating_sub(REPORT_LINES);
                    r.iter().skip(skip).map(|l| cut(l, REPORT_LINE)).collect()
                })
                .unwrap_or_default(),
            written: done,
        };
        if let Some(tx) = WRITER.get()
            && tx.send(crash).is_ok()
            && let Some(rx) = wait
        {
            // The editor is ending: its report should be on disk first (bounded).
            let _ = rx.recv_timeout(FATAL_WAIT);
        }
        previous(info);
    }));
}

/// Deletes the oldest crash reports beyond `keep` (never the one offered next).
fn prune_reports(dir: &Path, keep: usize) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let offered = pending_report(dir);
    let mut reports: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name().is_some_and(|n| {
                let n = n.to_string_lossy();
                n.starts_with("crash-") && n.ends_with(".txt") && n != PENDING
            })
        })
        .filter(|p| Some(p) != offered.as_ref())
        .collect();
    reports.sort();
    let extra = reports.len().saturating_sub(keep);
    for p in reports.into_iter().take(extra) {
        let _ = std::fs::remove_file(p);
    }
}

/// On Windows, where the editor has no console: a message box naming the crash report, shown
/// once the editor's main thread has unwound out of the window (the program then ends).
pub fn fatal_alert() {
    #[cfg(windows)]
    if let Some(path) = last_report() {
        windows::message_box(&format!(
            "Splice closed unexpectedly.\n\nA crash report was written to\n{}\n\nSplice offers it the next time it starts; please attach it to a bug report.",
            path.display()
        ));
    }
}

/// A crash report made as shareable as Splice can make it. Three layers: the log lines it
/// carries were written with [`splice_media::redact::Redacted`] file names and scrubbed of every
/// path Splice knows ([`splice_media::redact::scrub`]) when they were logged; here the known
/// paths go again (a report written by an older version), then every path-like token is cut to
/// its file name ([`shorten_paths`]), then the home folder becomes `~` and the user name
/// `<user>`. Reports are redacted when written and whenever one is read to be shown or copied.
/// It cannot be perfect (a folder name in free text is just words): the offer asks the person to
/// read the report before sharing it. The log file itself stays on this machine.
pub fn redact(text: &str) -> String {
    let home = std::env::var("HOME").ok().or_else(|| std::env::var("USERPROFILE").ok());
    let user = std::env::var("USER").ok().or_else(|| std::env::var("USERNAME").ok());
    redact_with(text, home.as_deref(), user.as_deref())
}

/// [`redact`] with the home folder and user name given.
pub fn redact_with(text: &str, home: Option<&str>, user: Option<&str>) -> String {
    redact_in(text, None, home, user)
}

/// [`redact_with`] against `registry` (`None`: the editor's own known paths). Tests give their
/// own, so they cannot see each other's paths.
pub fn redact_in(
    text: &str,
    registry: Option<&splice_media::redact::Registry>,
    home: Option<&str>,
    user: Option<&str>,
) -> String {
    let known = match registry {
        Some(r) => r.scrub_known(text),
        None => splice_media::redact::scrub_known(text),
    };
    let mut t = String::with_capacity(known.len());
    for line in known.split_inclusive('\n') {
        t.push_str(&shorten_paths(line));
    }
    splice_media::redact::scrub_person_with(&t, home, user)
}

fn is_sep(c: char) -> bool {
    c == '/' || c == '\\'
}

/// Characters that may open a path inside a word (`Open("/a`, `path=/a`, `input:/a`).
fn delimiter(c: char) -> bool {
    matches!(c, '"' | '\'' | '(' | '=' | ':' | '[' | '<' | '`' | '{')
}

/// `file://` (any case) then a separator: a local file as a web address.
fn file_url(s: &str) -> bool {
    // (Bytes, not a slice: byte 5 may be inside a character.)
    let b = s.as_bytes();
    b.len() > 6 && b[..5].eq_ignore_ascii_case(b"file:") && b[5] == b'/'
}

/// A rooted path starts here: `/a`, `~/`, `C:\\`, `\\\\x`, `%VAR%\\`, `$VAR/`, `${VAR}/`, `file:///a`.
fn rooted(s: &str) -> bool {
    // (Also `<folder>/`: a folder the known paths took out already.)
    if file_url(s) || s.strip_prefix("<folder>").is_some_and(|r| r.starts_with(is_sep)) {
        return true;
    }
    let b = s.as_bytes();
    let sep = |c: u8| c == b'/' || c == b'\\';
    match b {
        // (Not `//`: the rest of a web address after its scheme.)
        [b'/', c, ..] => !c.is_ascii_whitespace() && *c != b'/',
        [b'~', c, ..] => sep(*c),
        [d, b':', c, ..] if d.is_ascii_alphabetic() => sep(*c),
        [b'\\', b'\\', c, ..] => !c.is_ascii_whitespace(),
        [b'%', rest @ ..] => {
            let end = rest.iter().position(|c| *c == b'%');
            end.is_some_and(|e| {
                e > 0
                    && rest[..e].iter().all(|c| c.is_ascii_alphanumeric() || *c == b'_')
                    && rest.get(e + 1).is_some_and(|c| sep(*c))
            })
        }
        [b'$', b'{', rest @ ..] => {
            rest.iter().position(|c| *c == b'}').is_some_and(|e| rest.get(e + 1).is_some_and(|c| sep(*c)))
        }
        [b'$', rest @ ..] => {
            let n = rest.iter().take_while(|c| c.is_ascii_alphanumeric() || **c == b'_').count();
            n > 0 && rest.get(n).is_some_and(|c| sep(*c))
        }
        _ => false,
    }
}

/// Where the path-like token in `w` starts (past opening quotes and brackets, and past a
/// delimiter that comes before its first separator: `Open("/a/b`, `path=a/b`, `input:a/b`), and
/// whether that start is known (rooted, or right after a delimiter).
fn token_start(w: &str) -> (usize, bool) {
    if rooted(w) {
        return (0, true);
    }
    let mut i = w.find(|c: char| !matches!(c, '"' | '\'' | '(' | '[' | '<' | '`' | '{')).unwrap_or(w.len());
    let mut known = i > 0;
    loop {
        if rooted(&w[i..]) {
            return (i, true);
        }
        let Some(first) = w[i..].find(is_sep).map(|p| i + p) else { return (i, known) };
        // A rooted path right after a delimiter before the first separator (`lut="D:\\a`: the
        // drive's colon is not where it starts).
        if let Some(j) =
            (i + 1..first).filter(|&j| w.is_char_boundary(j)).find(|&j| w[..j].ends_with(delimiter) && rooted(&w[j..]))
        {
            return (j, true);
        }
        match w[i..first].rfind(delimiter) {
            Some(p) => {
                i += p + 1;
                known = true;
            }
            None => return (i, known),
        }
    }
}

/// A word that is a web address (not `file://`) or numbers (`25/1`, `16/9`), not a path.
fn not_a_path(token: &str) -> bool {
    (token.contains("://") && !file_url(token))
        || token.chars().all(|c| c.is_ascii_digit() || matches!(c, '/' | '\\' | '.' | ':' | ',' | ';' | ')' | ']'))
}

/// Every path in `line` cut to its last part (a file name, with any `:line:col`): from where
/// the path starts to its last separator is removed. A rooted path (`/a`, `C:\\`, `file://`,
/// `%VAR%`...) starts at its root; a relative one, whose start cannot be told from its words
/// (`Acme North America/clip.mov`), is cut back to the delimiter before it (a quote, `:`, `=`, `(`),
/// to the start of a rooted word, or to the start of the line: more is cut than may be needed,
/// never less.
fn shorten_paths(line: &str) -> String {
    // The words: (start, end) of each run of non-whitespace.
    let mut words = Vec::new();
    let mut start = None;
    for (i, c) in line.char_indices() {
        match (c.is_whitespace(), start) {
            (false, None) => start = Some(i),
            (true, Some(s)) => {
                words.push((s, i));
                start = None;
            }
            _ => {}
        }
    }
    if let Some(s) = start {
        words.push((s, line.len()));
    }
    let mut cuts: Vec<(usize, usize)> = Vec::new();
    for (k, &(ws, we)) in words.iter().enumerate() {
        let w = &line[ws..we];
        // A web address is not a path (a file:// one is).
        if w.contains("://") && !w.to_ascii_lowercase().contains("file://") {
            continue;
        }
        let (ts, known) = token_start(w);
        let token = &w[ts..];
        let Some(last) = token.rfind(is_sep) else { continue };
        if not_a_path(token) {
            continue;
        }
        let cut_end = ws + ts + last + 1;
        let cut_start = if known || rooted(token) {
            ws + ts
        } else {
            // Back over the words before it, to a delimiter, a rooted word or the line's start.
            let mut from = words.first().map(|w| w.0).unwrap_or(0);
            for &(ps, pe) in words[..k].iter().rev() {
                let pw = &line[ps..pe];
                if pw.contains("://") && !file_url(pw) {
                    from = pe;
                    break;
                }
                let (pts, _) = token_start(pw);
                if rooted(&pw[pts..]) {
                    from = ps + pts;
                    break;
                }
                if let Some(d) = pw.rfind(delimiter) {
                    from = ps + d + 1;
                    break;
                }
                // A word that ends a clause ("ed;", "done.") is not part of a folder name.
                if pw.ends_with([';', ',', '.', '!', '?']) {
                    from = pe;
                    break;
                }
            }
            // From the first word after the delimiter (keep the space after it).
            let rest = &line[from..cut_end];
            from + (rest.len() - rest.trim_start().len())
        };
        if cut_start < cut_end {
            cuts.push((cut_start, cut_end));
        }
    }
    cuts.sort();
    let mut out = String::with_capacity(line.len());
    let mut at = 0;
    for (s, e) in cuts {
        if e <= at {
            continue;
        }
        let s = s.max(at);
        out.push_str(&line[at..s]);
        at = e;
    }
    out.push_str(&line[at..]);
    out
}

/// A new GitHub issue with the headings to fill in, and nothing about this machine: opening the
/// address sends only it. The details ([`details_text`]) are put on the clipboard for the
/// person to paste, so they see what they share.
pub fn issue_url() -> String {
    let mut body = String::new();
    body.push_str("**What I did**\n\n\n**What I expected**\n\n\n**What happened**\n\n\n");
    body.push_str("**Details**: paste them here (Splice copied them when it opened this page; Help > About > Copy details copies them again).\n\n");
    body.push_str("**After a crash**: paste the report Splice offered at its next start (Copy report), and say whether Recover brought your work back.\n");
    format!("{ISSUES_URL}?body={}", percent_encode(&body))
}

/// What a bug report needs to know about this machine: the version, system, GPU and FFmpeg.
pub fn details_text(gpu: Option<&str>) -> String {
    let mut t = format!("Version: {}\nSystem: {}\n", crate::about::build_info().line(), os_description());
    if let Some(g) = gpu {
        t.push_str(&format!("GPU: {g}\n"));
    }
    for l in crate::about::ffmpeg_lines().iter().take(1) {
        t.push_str(&format!("FFmpeg: {l}\n"));
    }
    t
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

    /// [`redact_with`] against a registry of its own (the editor's is shared by every test here).
    fn redact_fresh(text: &str, home: Option<&str>, user: Option<&str>) -> String {
        redact_in(text, Some(&splice_media::redact::Registry::new()), home, user)
    }

    /// The final pass alone, with nothing known: a Windows path with a space in a folder name.
    #[test]
    fn the_final_pass_alone_cuts_a_windows_path_with_spaces() {
        for (line, want) in [
            ("C:\\srv\\looks\\Restricted Client LUTs\\a.cube", "a.cube"),
            ("open C:\\srv\\looks\\Restricted Client LUTs\\a.cube failed", "open a.cube failed"),
            ("\\\\nas\\Client Share\\Restricted Client LUTs\\a.cube: denied", "a.cube: denied"),
            ("lut=\"D:\\Grading\\Restricted Client LUTs\\look.cube\"", "lut=\"look.cube\""),
        ] {
            assert_eq!(shorten_paths(line), want, "from {line:?}");
        }
    }

    /// Words that are not ASCII must never stop a report being redacted (it runs at start).
    #[test]
    fn non_ascii_words_do_not_panic_the_redaction() {
        for line in [
            "error: 日本語/clip.mov",
            "日本語日本語/clip.mov",
            "é:é/é é",
            "file:é/a",
            "ファイル://x",
            "Öffnen(\"/Müller/Ärger/ü.mov\")",
            "C:\\Ünï\\ö.mov",
            "%é%/a $é/a ${é}/a",
        ] {
            let _ = redact_fresh(line, Some("/home/é"), Some("é"));
        }
        assert_eq!(redact_fresh("error: 日本語/clip.mov", None, None), "error: clip.mov");
        assert!(!file_url("file:é/a") && file_url("file:///a") && file_url("FILE:/a"));
    }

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
    fn the_issue_link_sends_nothing_about_this_machine() {
        let url = issue_url();
        assert!(url.starts_with(ISSUES_URL));
        assert!(url.contains("What%20I%20did"), "{url}");
        let details = details_text(Some("lavapipe (Vulkan)"));
        assert!(details.contains("lavapipe (Vulkan)") && details.contains("Version: "));
        for piece in ["Version", "lavapipe", "System", "FFmpeg%3A", env!("CARGO_PKG_VERSION")] {
            assert!(!url.contains(piece), "{piece} is not in the address: {url}");
        }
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

    /// The review's reproduction: a failed Open logged the whole project path, then a panic
    /// copied it into the report offered for a public issue.
    #[test]
    fn a_report_names_no_home_folder_user_or_folders() {
        let home = "/home/ReviewUser";
        let line = format!(
            "2026-12-07 17:12:50Z INFO  splice_app::commands: refused Open(\"{home}/Films/Client X/ConfidentialCut.splice\"): \
             Could not read {home}/Films/ConfidentialCut.splice: No such file or directory"
        );
        let bt =
            "   4: splice_app::main\n             at /home/ReviewUser/src/splice/native/splice-app/src/main.rs:268:9";
        let text =
            report_text("index out of range in ReviewUser's cut", "src/x.rs:1:2", "main", bt, Some("Open"), &[line]);
        let out = redact_fresh(&text, Some(home), Some("ReviewUser"));
        for leak in ["/home", "ReviewUser", "Films", "Client X", "/src/splice"] {
            assert!(!out.contains(leak), "{leak:?} left in:\n{out}");
        }
        assert!(out.contains("refused Open(\"ConfidentialCut.splice\")"), "{out}");
        assert!(out.contains("Could not read ConfidentialCut.splice: No such file"), "{out}");
        assert!(out.contains("at main.rs:268:9"), "{out}");
        assert!(out.contains("<user>'s cut"), "{out}");
        // Windows paths, a home folder mentioned on its own, and things that are not paths.
        let w = redact_fresh(
            "open C:\\Users\\ed\\Desktop\\a.mov; home C:\\Users\\ed; rate 1/8; at src/app.rs:3",
            Some("C:\\Users\\ed"),
            Some("ed"),
        );
        // (A relative path is cut back to the clause before it: "at" goes too.)
        assert_eq!(w, "open a.mov; home <user>; rate 1/8; app.rs:3");
    }

    /// The review's case: one huge record (a batch import's error) pushed the log over its size.
    #[test]
    fn a_huge_record_keeps_the_log_within_its_size() {
        let dir = scratch("huge");
        let mut f = open_log(&dir).unwrap();
        for _ in 0..300 {
            f.write(&"y".repeat(7000));
        }
        f.write(&"z".repeat(3 << 20));
        for e in std::fs::read_dir(&dir).unwrap().flatten() {
            let len = e.metadata().unwrap().len();
            assert!(len <= MAX_BYTES, "{:?} is {len} bytes", e.file_name());
        }
        assert!(std::fs::read_to_string(dir.join(LOG_NAME)).unwrap().contains("more bytes]"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn windows_11_is_named_so() {
        assert_eq!(windows_name("Windows 10 Pro", "26300"), "Windows 11 Pro");
        assert_eq!(windows_name("Windows 10 Pro", "19045"), "Windows 10 Pro");
        assert_eq!(windows_name("Windows Server 2025 Standard", "26100"), "Windows Server 2025 Standard");
    }

    #[test]
    fn old_crash_reports_are_pruned_but_never_the_one_offered() {
        let dir = scratch("prune");
        std::fs::create_dir_all(&dir).unwrap();
        for i in 0..25 {
            std::fs::write(dir.join(format!("crash-2026120{}-{i:02}.txt", i % 2)), "r").unwrap();
        }
        let offered = "crash-20261200-00.txt";
        std::fs::write(dir.join(PENDING), format!("{offered}\n")).unwrap();
        std::fs::write(dir.join("splice.log"), "log").unwrap();
        prune_reports(&dir, 5);
        let mut left: Vec<String> =
            std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        left.sort();
        assert!(left.contains(&offered.to_string()), "{left:?}");
        assert!(left.contains(&"splice.log".to_string()) && left.contains(&PENDING.to_string()));
        assert_eq!(
            left.iter().filter(|n| n.starts_with("crash-2")).count(),
            6,
            "five newest and the offered one: {left:?}"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The re-check's strings: a failed Open and a real FFmpeg error under a folder with a
    /// space in its name, a literal %USERPROFILE% path, and a report an older version wrote.
    #[test]
    fn every_path_is_cut_to_its_file_name() {
        let home = "/vault/ReviewUser";
        let lines = [
            "2026-12-07 17:49:14Z INFO  splice_app::commands: refused Open(\"/vault/ReviewUser/Private Films/SecretClient/ReviewUserCut.splice\"): Could not read /vault/ReviewUser/Private Films/SecretClient/ReviewUserCut.splice: No such file or directory (os error 2)",
            "2026-12-07 17:49:14Z WARN  splice_app::app: Could not open the project: Could not read /vault/ReviewUser/Private Films/SecretClient/ReviewUserCut.splice: No such file or directory (os error 2)",
            "Error opening input file /vault/ReviewUser/Private Films/SecretClient/ReviewUserCut.mov.",
            "2026-12-07 17:49:14Z WARN  splice_app::app: profile: ReviewUserCut.splice \"ReviewUserCut.mov\" %USERPROFILE%\\Films\\SecretClient\\ReviewUserCut.mov",
            "old report: /vault/ReviewUser/SecretClient/Cut.splice",
            "unc \\\\studio-nas\\Clients\\SecretClient\\a.mov and $HOME/Films/SecretClient/b.mov, ${HOME}/c/d.mov",
            "relative Films/SecretClient/c.mov and C:/Users/ReviewUser/OneDrive/Secret Client/d.mov done",
            // The re-check's: FFmpeg on a file:// URI (bare and quoted), a relative path whose
            // folders have spaces, an absolute one with six words in a folder name.
            "[in#0 @ 0x55d0] Error opening input: No such file or directory file:///vault/SecretClient/ReviewCut.mov",
            "Error opening input file file:///vault/SecretClient/ReviewCut.mov.",
            "open \"file:///vault/Secret Client/ReviewCut.mov\" failed",
            "2026-12-07 19:05:13Z WARN  splice_app::app: Could not import: Acme North America Projects/SecretClient/Cut.mov: not a media file",
            "Could not read /vault/Alpha Bravo Charlie Delta Echo Foxtrot/Cut.mov: No such file",
            "Acme North America/clip.mov",
        ];
        for line in lines {
            let out = redact_fresh(line, Some(home), Some("ReviewUser"));
            for leak in [
                "vault",
                "ReviewUser",
                "Private",
                "Films",
                "SecretClient",
                "Secret Client",
                "studio-nas",
                "Clients",
                "USERPROFILE",
                "OneDrive",
                "HOME",
                "Acme",
                "North",
                "America",
                "Projects",
                "Alpha",
                "Bravo",
                "Charlie",
                "Delta",
                "Echo",
                "Foxtrot",
                "file:/",
            ] {
                assert!(!out.contains(leak), "{leak:?} left in {out:?} (from {line:?})");
            }
        }
        let out = redact_fresh(lines[0], Some(home), Some("ReviewUser"));
        assert!(
            out.contains("refused Open(\"<user>Cut.splice\"): Could not read <user>Cut.splice: No such file"),
            "{out}"
        );
        let out = redact_fresh(lines[2], Some(home), Some("ReviewUser"));
        assert_eq!(out, "Error opening input file <user>Cut.mov.");
        // Not paths: fractions, web addresses, plain words.
        let out = redact_fresh(lines[8], Some(home), Some("ReviewUser"));
        assert_eq!(out, "Error opening input file ReviewCut.mov.");
        let out = redact_fresh(lines[10], Some(home), Some("ReviewUser"));
        assert!(out.ends_with("Could not import: Cut.mov: not a media file"), "{out}");
        assert_eq!(redact_fresh(lines[12], None, None), "clip.mov");
        // A folder the known paths took out already (`<folder>/`) goes with the rest.
        assert_eq!(redact_fresh("file <folder>/Cut.mov.", None, None), "file Cut.mov.");
        let keep = "rate 25/1, aspect 16/9, see https://example.com/x and the end";
        assert_eq!(redact_fresh(keep, None, None), keep);
    }
}
