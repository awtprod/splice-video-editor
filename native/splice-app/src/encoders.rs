//! Which encoder an H.264 or HEVC export will use on this computer, in plain words.
//!
//! ProRes, DNxHR and FFV1 are always there. H.264 and HEVC need an encoder Splice does not ship
//! (x264 and x265 are GPL): the graphics hardware's, the one that comes with Windows, or the
//! user's own FFmpeg ([`splice_media::external`]), named in Preferences or found on `PATH`.
//! Finding out opens encoders and starts a program, which takes from a few milliseconds to
//! seconds, so the interface asks [`state`] (never waits) and an export asks [`find`] on its
//! own thread. Answers are kept; [`forget_stale`] drops the refusals and the programs that have
//! gone or changed, so what was installed, moved or updated meanwhile is found out when the
//! export dialog next opens, an export starts or one is retried.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use splice_engine::encode::{Container, VideoCodec};
use splice_media::encode::{EncodeSettings, Encoder, describe_encoder};
use splice_media::external::{ExternalFfmpeg, PROBE_TIMEOUT, find_on_path};
use splice_model::FrameRate;

/// An encoder that opened here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    /// What it is, for a person ("this computer's graphics hardware (VAAPI)").
    pub what: String,
    /// The user's FFmpeg, which the export needs when that is what opened.
    pub external: Option<ExternalFfmpeg>,
}

/// The encoder, or why there is none and how to get one.
pub type Answer = Result<Found, String>;

struct Asked {
    format: String,
    ffmpeg: Option<PathBuf>,
    /// `None` while it is being found out.
    answer: Option<Answer>,
    /// The program's size and time of change when it answered.
    stamp: Stamp,
}

type Stamp = Option<(u64, Option<std::time::SystemTime>)>;

fn stamp(program: &Path) -> Stamp {
    program.metadata().ok().map(|m| (m.len(), m.modified().ok()))
}

impl Asked {
    /// Whether the user's FFmpeg it names is gone, has changed or is no longer the one found.
    fn stale(&self) -> bool {
        let Some(Ok(Found { external: Some(x), .. })) = &self.answer else { return false };
        self.stamp.is_none()
            || stamp(&x.program) != self.stamp
            || self.ffmpeg.is_none() && find_on_path().as_ref() != Some(&x.program)
    }
}

static ASKED: Mutex<Vec<Asked>> = Mutex::new(Vec::new());

fn asked() -> std::sync::MutexGuard<'static, Vec<Asked>> {
    ASKED.lock().unwrap_or_else(|e| e.into_inner())
}

/// Whether a format's encoder can be missing.
pub fn may_be_missing(format: &str) -> bool {
    VideoCodec::parse(format).is_some_and(VideoCodec::is_long_gop)
}

/// The encoder for `format` with the FFmpeg named in the preferences (`None`: the one on
/// `PATH`): `None` while a thread is finding out, which wakes `ctx` when it knows.
pub fn state(format: &str, ffmpeg: Option<&Path>, ctx: &egui::Context) -> Option<Answer> {
    {
        let mut all = asked();
        if let Some(a) = all.iter().find(|a| a.format == format && a.ffmpeg.as_deref() == ffmpeg) {
            return a.answer.clone();
        }
        all.push(Asked { format: format.into(), ffmpeg: ffmpeg.map(Path::to_path_buf), answer: None, stamp: None });
    }
    let (f, p, wake) = (format.to_string(), ffmpeg.map(Path::to_path_buf), ctx.clone());
    let spawned = std::thread::Builder::new().name("splice-encoder-check".into()).spawn(move || {
        let _ = find(&f, p.as_deref());
        wake.request_repaint();
    });
    if let Err(e) = spawned {
        let answer = Err(format!("The encoders could not be checked: {e}"));
        keep(format, ffmpeg, &answer);
        return Some(answer);
    }
    None
}

/// Whether it is already known that nothing here encodes `format` (never waits, asks nothing).
pub fn known_missing(format: &str, ffmpeg: Option<&Path>) -> bool {
    asked().iter().any(|a| a.format == format && a.ffmpeg.as_deref() == ffmpeg && matches!(a.answer, Some(Err(_))))
}

/// The encoder for `format`, found out now if it is not known (waits: not for the interface
/// thread).
pub fn find(format: &str, ffmpeg: Option<&Path>) -> Answer {
    // One check at a time: a second asker takes the first one's answer.
    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    asked().retain(|a| !a.stale());
    let known =
        asked().iter().find(|a| a.format == format && a.ffmpeg.as_deref() == ffmpeg).and_then(|a| a.answer.clone());
    if let Some(a) = known {
        return a;
    }
    let answer = check(format, ffmpeg);
    keep(format, ffmpeg, &answer);
    answer
}

/// Drops the refusals kept, and the programs that have gone or changed, so they are asked again.
pub fn forget_stale() {
    asked().retain(|a| !matches!(a.answer, Some(Err(_))) && !a.stale());
}

fn keep(format: &str, ffmpeg: Option<&Path>, answer: &Answer) {
    let stamp = answer.as_ref().ok().and_then(|f| stamp(&f.external.as_ref()?.program));
    let mut all = asked();
    match all.iter_mut().find(|a| a.format == format && a.ffmpeg.as_deref() == ffmpeg) {
        Some(a) => (a.answer, a.stamp) = (Some(answer.clone()), stamp),
        None => all.push(Asked {
            format: format.into(),
            ffmpeg: ffmpeg.map(Path::to_path_buf),
            answer: Some(answer.clone()),
            stamp,
        }),
    }
}

fn check(format: &str, ffmpeg: Option<&Path>) -> Answer {
    let codec = VideoCodec::parse(format).ok_or_else(|| format!("Unknown format {format}"))?;
    // The encoders of this process first, as the export tries them.
    let error = match open(codec, None) {
        Ok(name) => return Ok(Found { what: describe_encoder(&name), external: None }),
        Err(e) => e,
    };
    let name = if matches!(codec, VideoCodec::H264(_)) { "H.264" } else { "HEVC" };
    let library = if matches!(codec, VideoCodec::H264(_)) { "libx264" } else { "libx265" };
    let own = match ffmpeg.map(Path::to_path_buf).or_else(find_on_path) {
        None => "No FFmpeg program was found on this computer's PATH.".to_string(),
        Some(program) => match ExternalFfmpeg::probe(&program, PROBE_TIMEOUT) {
            Err(e) => format!("The FFmpeg program could not be used: {e}."),
            Ok(x) if x.encoder(codec).is_none() => {
                format!("{} has no {library} for this format.", program.display())
            }
            Ok(x) => match open(codec, Some(x.clone())) {
                Ok(name) => return Ok(Found { what: describe_encoder(&name), external: Some(x) }),
                Err(e) => format!("The FFmpeg program could not be used: {e}."),
            },
        },
    };
    log::info!("no {name} encoder: {error}");
    Err(format!(
        "No {name} encoder was found: no hardware encoder opens on this computer. {own} To get one, install FFmpeg \
         with {library} and name it in File > Preferences (or have it on PATH). ProRes, DNxHR and FFV1 always work."
    ))
}

/// Opens an encoder on a small picture and throws the file away: its name.
fn open(codec: VideoCodec, external: Option<ExternalFfmpeg>) -> Result<String, String> {
    static COUNT: AtomicU64 = AtomicU64::new(0);
    let n = COUNT.fetch_add(1, Ordering::Relaxed);
    let probe = std::env::temp_dir().join(format!(".splice-encoder-check-{}-{n}.mp4", std::process::id()));
    let mut settings = EncodeSettings::new(codec, Container::Mp4, 256, 144, FrameRate::whole(25).expect("25 fps"));
    settings.audio = None;
    settings.external = external;
    // Dropped unfinished: the encoder removes its own temporary file and never makes `probe`.
    Encoder::create(&probe, settings, None).map(|e| e.encoder_name().to_string()).map_err(|e| e.to_string())
}
