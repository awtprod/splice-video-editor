//! Opening media safely: local regular files only, the `file` protocol only, and a deadline on
//! every blocking FFmpeg call.
//!
//! * **Regular files only.** A FIFO, a device node or a directory is refused before FFmpeg sees
//!   it: opening a FIFO blocks inside `open(2)` until a writer appears, which no FFmpeg
//!   callback can interrupt.
//! * **`file` protocol only.** The format context is opened with `protocol_whitelist=file`, and
//!   every nested open a demuxer makes (HLS/DASH playlists, `concat` scripts, MOV external data
//!   references) inherits the whitelist, so a media file cannot make Splice fetch `http:` URLs or
//!   splice other protocols in. Other protocols must be asked for explicitly
//!   ([`InputOptions::extra_protocols`]).
//! * **Deadline.** An `AVIOInterruptCB` aborts open, probe, read and seek once the current
//!   operation has run longer than [`InputOptions::io_timeout`]; the call then fails with
//!   [`crate::Error::TimedOut`]. The callback runs between FFmpeg's I/O steps, so it bounds
//!   retry loops and slow-but-progressing reads (a stalled network share that returns short
//!   reads or `EAGAIN`). A read the kernel itself blocks in (a hard-mounted share that has gone
//!   away) cannot be interrupted from user space; callers that must stay responsive decode on
//!   their own thread (the player does).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use ffmpeg_next as ff;

use crate::{Error, Result};

/// How media inputs are opened.
#[derive(Clone, Debug)]
pub struct InputOptions {
    /// The longest one FFmpeg open, probe, packet read or seek may take before it is abandoned.
    pub io_timeout: Duration,
    /// Protocols allowed besides `file` (e.g. `["http", "tcp"]`). Empty by default. When this
    /// is not empty, non-regular inputs and URLs (`scheme://...`) are passed to FFmpeg as given.
    pub extra_protocols: Vec<String>,
}

impl Default for InputOptions {
    fn default() -> Self {
        InputOptions { io_timeout: Duration::from_secs(20), extra_protocols: Vec::new() }
    }
}

/// The deadline shared with the interrupt callback.
#[derive(Debug)]
struct Deadline {
    base: Instant,
    /// Nanoseconds since `base` after which FFmpeg is told to give up.
    at_ns: AtomicU64,
    /// Set by an [`Interrupter`]: every blocking call gives up, and re-arming does not clear it.
    abort: Arc<AtomicBool>,
}

impl Deadline {
    fn expired(&self) -> bool {
        self.abort.load(Ordering::Relaxed) || self.base.elapsed().as_nanos() as u64 > self.at_ns.load(Ordering::Relaxed)
    }
}

/// Aborts the blocking FFmpeg calls of one decoder from another thread (through the same
/// `AVIOInterruptCB` as the I/O deadline): the call in progress and every later one fail with
/// [`crate::Error::TimedOut`]. For shutting a worker down while it is inside a read.
#[derive(Clone, Debug, Default)]
pub struct Interrupter(pub(crate) Arc<AtomicBool>);

impl Interrupter {
    pub fn abort(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    pub fn is_aborted(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

/// An open format context plus its deadline.
pub(crate) struct MediaInput {
    pub input: ff::format::context::Input,
    deadline: Arc<Deadline>,
    timeout: Duration,
}

impl MediaInput {
    /// Starts the deadline for the next blocking operation.
    pub fn interrupter(&self) -> Interrupter {
        Interrupter(self.deadline.abort.clone())
    }

    pub fn arm(&self) {
        let at = self.deadline.base.elapsed() + self.timeout;
        self.deadline.at_ns.store(at.as_nanos().min(u64::MAX as u128) as u64, Ordering::Relaxed);
    }
}

impl std::ops::Deref for MediaInput {
    type Target = ff::format::context::Input;
    fn deref(&self) -> &Self::Target {
        &self.input
    }
}

impl std::ops::DerefMut for MediaInput {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.input
    }
}

/// Maps FFmpeg's "interrupted" error to [`Error::TimedOut`].
pub(crate) fn map_err(e: ff::Error) -> Error {
    match e {
        ff::Error::Exit => Error::TimedOut,
        e => Error::Ffmpeg(e),
    }
}

/// Opens `path` for demuxing under `options`.
pub(crate) fn open(path: &Path, options: &InputOptions) -> Result<MediaInput> {
    open_with(path, options, &Interrupter::default())
}

/// As [`open`], abortable through `interrupt`.
pub(crate) fn open_with(path: &Path, options: &InputOptions, interrupt: &Interrupter) -> Result<MediaInput> {
    open_with_options(path, options, interrupt, &[])
}

/// As [`open_with`], with extra demuxer options (e.g. `ignore_editlist`).
pub(crate) fn open_with_options(
    path: &Path,
    options: &InputOptions,
    interrupt: &Interrupter,
    extra: &[(&str, &str)],
) -> Result<MediaInput> {
    crate::init();
    let text = path.to_str().ok_or_else(|| Error::Unsupported(format!("non-UTF-8 path {}", path.display())))?;
    let url = if options.extra_protocols.is_empty() || !text.contains("://") {
        let meta = std::fs::metadata(path).map_err(|e| Error::Io(path.to_path_buf(), e.kind()))?;
        if !meta.is_file() && options.extra_protocols.is_empty() {
            return Err(Error::NotAFile(path.to_path_buf()));
        }
        // Always name the protocol, so a file called "x:y.mov" is not read as protocol "x".
        format!("file:{text}")
    } else {
        text.to_string()
    };
    let mut whitelist = String::from("file");
    for p in &options.extra_protocols {
        whitelist.push(',');
        whitelist.push_str(p);
    }
    let mut dict = ff::Dictionary::new();
    dict.set("protocol_whitelist", &whitelist);
    for (k, v) in extra {
        dict.set(k, v);
    }
    let deadline = Arc::new(Deadline { base: Instant::now(), at_ns: AtomicU64::new(0), abort: interrupt.0.clone() });
    let at = options.io_timeout.as_nanos().min(u64::MAX as u128) as u64;
    deadline.at_ns.store(at, Ordering::Relaxed);
    let cb = deadline.clone();
    // The open (and the stream-info probe inside it) runs under the first deadline.
    let input = ff::format::input_with_interrupt_and_dictionary(&PathBuf::from(&url), move || cb.expired(), dict)
        .map_err(map_err)?;
    Ok(MediaInput { input, deadline, timeout: options.io_timeout })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deadline_expires() {
        let d = Deadline { base: Instant::now(), at_ns: AtomicU64::new(0), abort: Arc::default() };
        std::thread::sleep(Duration::from_millis(2));
        assert!(d.expired());
        d.at_ns.store(u64::MAX, Ordering::Relaxed);
        assert!(!d.expired());
    }
}
