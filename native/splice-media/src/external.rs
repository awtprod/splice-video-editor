//! H.264, HEVC and AV1 through the user's own `ffmpeg` program, for machines without an encoder this
//! build can use.
//!
//! x264 and x265 are GPL, so Splice neither links nor ships them. An `ffmpeg` the user installed
//! may have them: it runs as a separate process, is given raw pictures on its standard input and
//! returns the encoded stream on its standard output (a fragmented MP4 whose clock counts
//! frames). [`crate::encode::Encoder`] muxes that stream itself, so the sound, the timecode, the
//! colour tags, the temporary file and its replacement are the same code as for every other
//! encoder; the program never touches the destination.
//!
//! * [`find_on_path`] and [`ExternalFfmpeg::probe`] find the program and ask it, under a
//!   deadline and with bounded output, which encoders it has.
//! * [`Process`] is one running encode: its errors are kept (the last few lines), a cancelled
//!   export kills it (its whole process group on Unix), and dropping it leaves nothing running.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ffmpeg_next as ff;

use crate::encode::{EncodeSettings, EncoderFrame, VideoCodec};
use crate::{Error, Result};

/// How long a program may take to say which encoders it has.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(10);
/// The most output read from a program asked about its encoders.
const PROBE_BYTES: u64 = 1 << 20;
/// The most of its error output kept.
const ERROR_BYTES: usize = 8 << 10;

/// An `ffmpeg` program and the encoders it said it has.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExternalFfmpeg {
    pub program: PathBuf,
    /// libx264.
    pub h264: bool,
    /// libx265 at 8 bits.
    pub hevc: bool,
    /// libx265 at 10 bits.
    pub hevc_10bit: bool,
    /// SVT-AV1, or else libaom, at 8 and 10 bits.
    pub av1: Option<&'static str>,
}

/// `ffmpeg` in the folders of `PATH` (absolute ones only, so never one lying in the current
/// folder).
pub fn find_on_path() -> Option<PathBuf> {
    let name = if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" };
    std::env::split_paths(&std::env::var_os("PATH")?).filter(|d| d.is_absolute()).map(|d| d.join(name)).find(|p| {
        let Ok(meta) = p.metadata() else { return false };
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if meta.permissions().mode() & 0o111 == 0 {
                return false;
            }
        }
        meta.is_file()
    })
}

/// A command that shows no console window on Windows and leads its own process group on Unix
/// (so that a wrapper script and what it started stop together).
fn command(program: &Path) -> Command {
    let mut c = Command::new(program);
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut c, 0);
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        std::os::windows::process::CommandExt::creation_flags(&mut c, CREATE_NO_WINDOW);
    }
    c
}

/// Stops a child (on Unix, its process group) and reaps it.
fn stop(child: &mut Child) {
    #[cfg(unix)]
    if matches!(child.try_wait(), Ok(None)) {
        crate::ffi::kill_group(child.id());
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// The encoder a program needs for a codec.
pub fn library(codec: VideoCodec) -> &'static str {
    match codec {
        VideoCodec::H264(_) => "libx264",
        VideoCodec::Av1 { .. } => "libsvtav1 or libaom-av1",
        _ => "libx265",
    }
}

impl ExternalFfmpeg {
    /// Asks `program` which encoders it has; an answer must come within `timeout`.
    pub fn probe(program: &Path, timeout: Duration) -> std::result::Result<ExternalFfmpeg, String> {
        let deadline = Instant::now() + timeout;
        let x264 = ask(program, "libx264", deadline)?;
        let x265 = ask(program, "libx265", deadline)?;
        let svt = ask(program, "libsvtav1", deadline)?;
        let aom = ask(program, "libaom-av1", deadline)?;
        let has = |help: &str, name: &str, format: &str| {
            help.contains(&format!("Encoder {name} "))
                && help
                    .lines()
                    .filter_map(|l| l.split_once("Supported pixel formats:"))
                    .any(|(_, list)| list.split_whitespace().any(|f| f == format))
        };
        Ok(ExternalFfmpeg {
            program: program.to_path_buf(),
            h264: has(&x264, "libx264", "yuv420p"),
            hevc: has(&x265, "libx265", "yuv420p"),
            hevc_10bit: has(&x265, "libx265", "yuv420p10le"),
            av1: [("libsvtav1", &svt), ("libaom-av1", &aom)]
                .into_iter()
                .find(|(name, help)| ["yuv420p", "yuv420p10le"].iter().all(|f| has(help, name, f)))
                .map(|(name, _)| name),
        })
    }

    /// The encoder it would use for `codec` (`None`: it has none).
    pub fn encoder(&self, codec: VideoCodec) -> Option<&'static str> {
        match codec {
            VideoCodec::H264(_) if self.h264 => Some("libx264"),
            VideoCodec::Hevc { ten_bit: false, .. } if self.hevc => Some("libx265"),
            VideoCodec::Hevc { ten_bit: true, .. } if self.hevc_10bit => Some("libx265"),
            VideoCodec::Av1 { .. } => self.av1,
            _ => None,
        }
    }
}

/// `ffmpeg -h encoder=<name>`: what it says about one encoder.
fn ask(program: &Path, encoder: &str, deadline: Instant) -> std::result::Result<String, String> {
    let shown = program.display();
    let mut child = command(program)
        .args(["-hide_banner", "-h", &format!("encoder={encoder}")])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("{shown} could not be started: {e}"))?;
    let (tx, rx) = channel();
    if let Some(out) = child.stdout.take() {
        // Not joined: something the program left behind may hold the pipe open.
        std::thread::spawn(move || {
            let mut text = Vec::new();
            let _ = out.take(PROBE_BYTES).read_to_end(&mut text);
            let _ = tx.send(String::from_utf8_lossy(&text).into_owned());
        });
    }
    let answer = rx.recv_timeout(deadline.saturating_duration_since(Instant::now()));
    stop(&mut child);
    answer.map_err(|_| format!("{shown} did not answer in time"))
}

/// What the encoding program sent back.
enum Message {
    /// The stream's parameters and time base (before its first packet).
    Open(ff::codec::Parameters, ff::Rational),
    Packet(ff::Packet),
    /// The stream ended.
    End,
    /// What came back was not a stream.
    Failed(String),
}

/// What [`Process::next`] hands to the muxer.
pub(crate) enum Encoded {
    Open(ff::codec::Parameters),
    /// A packet timed in frames (1 / frame rate), from the export's first frame.
    Packet(ff::Packet),
    End,
}

/// One running encode.
pub(crate) struct Process {
    name: &'static str,
    program: PathBuf,
    child: Arc<Mutex<Child>>,
    stdin: Option<ChildStdin>,
    messages: Receiver<Message>,
    errors: Arc<Mutex<Vec<u8>>>,
    cancel: Option<Arc<AtomicBool>>,
    /// Set when this is dropped: the cancel watch ends.
    done: Arc<AtomicBool>,
    frame_base: ff::Rational,
    stream_base: ff::Rational,
    /// The first packet's presentation time in frames: an encoder that reorders frames starts
    /// late by the frames it holds back.
    origin: Option<i64>,
    /// A picture's bytes, rows packed (reused).
    picture: Vec<u8>,
}

/// The program's arguments: raw pictures in, a fragmented MP4 out. The pictures are only
/// labelled with the colour they are in, never converted.
fn arguments(s: &EncodeSettings, encoder: &str) -> Vec<String> {
    use crate::{Matrix, Primaries, Range, Transfer};
    let deep = s.codec.planar().depth > 8;
    let format = if deep { "yuv420p10le" } else { "yuv420p" };
    let matrix = match s.color.matrix {
        Matrix::Bt601 => "bt470bg",
        Matrix::Bt2020Ncl => "bt2020nc",
        _ => "bt709",
    };
    let range = if s.color.range == Range::Full { "pc" } else { "tv" };
    let primaries = match s.color.primaries {
        Primaries::Bt470bg => "bt470bg",
        Primaries::Smpte170m => "smpte170m",
        Primaries::Bt2020 => "bt2020",
        Primaries::DciP3 => "smpte431",
        Primaries::DisplayP3 => "smpte432",
        _ => "bt709",
    };
    let transfer = match s.color.transfer {
        Transfer::Pq => "smpte2084",
        Transfer::Hlg => "arib-std-b67",
        Transfer::Srgb => "iec61966-2-1",
        Transfer::Linear => "linear",
        Transfer::Gamma22 => "gamma22",
        Transfer::Gamma28 => "gamma28",
        _ => "bt709",
    };
    let mut a: Vec<String> = ["-hide_banner", "-nostdin", "-v", "error", "-f", "rawvideo", "-pix_fmt", format, "-s"]
        .map(String::from)
        .to_vec();
    let mut add = |items: &[&str]| a.extend(items.iter().map(|i| i.to_string()));
    add(&[&format!("{}x{}", s.width, s.height)]);
    add(&["-r", &format!("{}/{}", s.rate.num(), s.rate.den()), "-i", "pipe:0", "-map", "0:v:0"]);
    add(&[
        "-vf",
        &format!("setparams=range={range}:colorspace={matrix}:color_primaries={primaries}:color_trc={transfer}"),
    ]);
    add(&["-c:v", encoder, "-pix_fmt", format]);
    add(&["-color_range", range, "-colorspace", matrix, "-color_primaries", primaries, "-color_trc", transfer]);
    let rate = s.rate_control();
    match rate.quality {
        // (libaom takes the quality alone only with no bit rate.)
        Some(q) if encoder == "libaom-av1" => add(&["-crf", &q.to_string(), "-b:v", "0"]),
        Some(q) => add(&["-crf", &q.to_string()]),
        // (SVT-AV1 takes no most beside a mean.)
        None if encoder.ends_with("av1") => add(&["-b:v", &rate.bitrate.to_string()]),
        None => add(&[
            "-b:v",
            &rate.bitrate.to_string(),
            "-maxrate",
            &rate.max_bitrate.to_string(),
            "-bufsize",
            &rate.bitrate.saturating_mul(2).min(i32::MAX as u64).to_string(),
        ]),
    }
    add(&["-g", &s.rate.nominal().max(1).to_string()]);
    match encoder {
        "libsvtav1" => add(&["-preset", "7"]),
        "libaom-av1" => add(&["-cpu-used", "6", "-row-mt", "1"]),
        _ => add(&["-bf", "2"]),
    }
    if encoder == "libx265" {
        add(&["-x265-params", "log-level=error", "-tag:v", "hvc1"]);
    }
    if let Some(n) = s.threads {
        add(&["-threads", &n.to_string()]);
    }
    add(&["-video_track_timescale", &s.rate.num().to_string()]);
    add(&["-movflags", "+empty_moov+default_base_moof+frag_keyframe", "-f", "mp4", "pipe:1"]);
    a
}

impl Process {
    pub(crate) fn start(external: &ExternalFfmpeg, s: &EncodeSettings) -> std::result::Result<Process, String> {
        let shown = external.program.display();
        let what = library(s.codec);
        let name = external.encoder(s.codec).ok_or_else(|| {
            let bits = if s.codec.planar().depth > 8 { " at 10 bits" } else { "" };
            format!("{shown} has no {what}{bits}")
        })?;
        let mut child = command(&external.program)
            .args(arguments(s, name))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("{shown} could not be started: {e}"))?;
        let (stdin, stdout, stderr) = (child.stdin.take(), child.stdout.take(), child.stderr.take());
        let errors = Arc::new(Mutex::new(Vec::new()));
        if let Some(mut pipe) = stderr {
            let kept = errors.clone();
            std::thread::spawn(move || {
                let mut buf = [0u8; 1024];
                while let Ok(n) = pipe.read(&mut buf)
                    && n > 0
                {
                    if let Ok(mut k) = kept.lock() {
                        k.extend_from_slice(&buf[..n]);
                        let over = k.len().saturating_sub(ERROR_BYTES);
                        k.drain(..over);
                    }
                }
            });
        }
        let (tx, messages) = channel();
        if let Some(pipe) = stdout {
            std::thread::spawn(move || read_stream(pipe, &tx));
        }
        let child = Arc::new(Mutex::new(child));
        let done = Arc::new(AtomicBool::new(false));
        if let Some(cancel) = s.cancel.clone() {
            // A write to a program that has stopped reading would wait for ever: a cancelled
            // export kills it, which ends the write.
            let (child, done) = (child.clone(), done.clone());
            std::thread::spawn(move || {
                while !done.load(Ordering::Acquire) {
                    if cancel.load(Ordering::Acquire) {
                        if let Ok(mut c) = child.lock() {
                            stop(&mut c);
                        }
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
            });
        }
        Ok(Process {
            name,
            program: external.program.clone(),
            child,
            stdin,
            messages,
            errors,
            cancel: s.cancel.clone(),
            done,
            frame_base: ff::Rational::new(s.rate.den() as i32, s.rate.num() as i32),
            stream_base: ff::Rational::new(1, 1),
            origin: None,
            picture: Vec::new(),
        })
    }

    /// `libx264 (/usr/bin/ffmpeg)`.
    pub(crate) fn describe(&self) -> String {
        format!("{} ({})", self.name, self.program.display())
    }

    /// Hands over one picture.
    pub(crate) fn send(&mut self, frame: &mut EncoderFrame) -> Result<()> {
        self.picture.clear();
        for plane in 0..3 {
            let (w, h) = frame.plane_size(plane);
            let row = w as usize * frame.planar().bytes();
            let (data, stride) = frame.plane_mut(plane);
            for line in data.chunks(stride).take(h as usize) {
                self.picture.extend_from_slice(&line[..row]);
            }
        }
        let sent = match &mut self.stdin {
            Some(pipe) => pipe.write_all(&self.picture),
            None => Err(std::io::ErrorKind::BrokenPipe.into()),
        };
        sent.map_err(|e| self.failure(&format!("it stopped taking pictures: {e}")))
    }

    /// No more pictures: the program writes what it still holds and ends.
    pub(crate) fn close(&mut self) {
        self.stdin = None;
    }

    /// The next thing it sent; `wait`: until there is one, else `None` when nothing has come.
    pub(crate) fn next(&mut self, wait: bool) -> Result<Option<Encoded>> {
        let message = loop {
            match self.messages.recv_timeout(if wait { Duration::from_millis(100) } else { Duration::ZERO }) {
                Ok(m) => break m,
                Err(RecvTimeoutError::Timeout) if wait => {
                    if self.cancel.as_ref().is_some_and(|c| c.load(Ordering::Acquire)) {
                        return Err(self.failure("cancelled"));
                    }
                }
                Err(RecvTimeoutError::Timeout) => return Ok(None),
                Err(RecvTimeoutError::Disconnected) => return Err(self.failure("its output ended early")),
            }
        };
        match message {
            Message::Open(p, base) => {
                self.stream_base = base;
                Ok(Some(Encoded::Open(p)))
            }
            Message::Packet(mut p) => {
                p.rescale_ts(self.stream_base, self.frame_base);
                let origin = *self.origin.get_or_insert(p.pts().unwrap_or(0));
                p.set_pts(p.pts().map(|t| t - origin));
                p.set_dts(p.dts().map(|t| t - origin));
                p.set_duration(1);
                Ok(Some(Encoded::Packet(p)))
            }
            Message::End => {
                let status = self.child.lock().ok().and_then(|mut c| exited(&mut c, Duration::from_secs(10)));
                match status {
                    Some(s) if s.success() => Ok(Some(Encoded::End)),
                    _ => Err(self.failure("it ended with an error")),
                }
            }
            Message::Failed(e) => Err(self.failure(&e)),
        }
    }

    /// The program failed: stopped, and why in its own words when it said.
    pub(crate) fn failure(&mut self, what: &str) -> Error {
        self.stdin = None;
        if let Ok(mut c) = self.child.lock() {
            let _ = exited(&mut c, Duration::from_secs(2));
            stop(&mut c);
        }
        // Its last words may still be in the pipe.
        std::thread::sleep(Duration::from_millis(50));
        let said = self.errors.lock().map(|e| String::from_utf8_lossy(&e).trim().to_string()).unwrap_or_default();
        let lines: Vec<&str> = said.lines().collect();
        let said = lines[lines.len().saturating_sub(4)..].join("; ");
        let why = if said.is_empty() { what.to_string() } else { said };
        Error::Unsupported(format!("{} failed: {why}", self.describe()))
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        self.done.store(true, Ordering::Release);
        self.stdin = None;
        if let Ok(mut c) = self.child.lock() {
            stop(&mut c);
        }
    }
}

/// Waits for a child to end, at most `limit`.
fn exited(child: &mut Child, limit: Duration) -> Option<std::process::ExitStatus> {
    let deadline = Instant::now() + limit;
    loop {
        match child.try_wait() {
            Ok(Some(s)) => return Some(s),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(5)),
            _ => return None,
        }
    }
}

/// Demuxes what the program writes (on its own thread, so the program never waits to write
/// while it is being given pictures).
fn read_stream(pipe: std::process::ChildStdout, tx: &std::sync::mpsc::Sender<Message>) {
    let opened = ff::format::context::StreamIo::from_read(pipe)
        .and_then(|io| ff::format::input_from_stream(io, Some("encoded.mp4"), None));
    let mut input = match opened {
        Ok(i) => i,
        Err(e) => {
            let _ = tx.send(Message::Failed(format!("no encoded picture came back ({e})")));
            return;
        }
    };
    let Some((index, parameters, base)) =
        input.streams().best(ff::media::Type::Video).map(|s| (s.index(), s.parameters().clone(), s.time_base()))
    else {
        let _ = tx.send(Message::Failed("no encoded picture came back".into()));
        return;
    };
    if tx.send(Message::Open(parameters, base)).is_err() {
        return;
    }
    let mut packet = ff::Packet::empty();
    loop {
        match packet.read(&mut input) {
            Ok(()) if packet.stream() == index => {
                if tx.send(Message::Packet(std::mem::replace(&mut packet, ff::Packet::empty()))).is_err() {
                    return;
                }
            }
            Ok(()) => {}
            Err(ff::Error::Eof) => break,
            Err(e) => {
                let _ = tx.send(Message::Failed(format!("the encoded stream could not be read: {e}")));
                return;
            }
        }
    }
    let _ = tx.send(Message::End);
}
