//! Export: the sequence (or a range of it) rendered by `splice-engine` and encoded, with the
//! sound mixed by `splice-audio`, on a worker thread with progress and Cancel.
//!
//! * Formats are `splice-media`'s codecs; [`crate::recipe`] holds the ready-made presets and the
//!   picture and sound rates. H.264, HEVC and AV1 need an encoder Splice does not ship;
//!   [`crate::encoders`] finds one and says which, or how to get one. The picture formats write a
//!   new folder with a file for each frame ([`splice_media::pictures`]).
//! * Every export is a job of the render queue ([`crate::queue`]), which calls [`start`].
//! * Range: the whole sequence, In to Out, or the selected clips' span. Size and frame rate:
//!   the sequence's, or another (the engine fits the picture into the new frame; the timeline is
//!   sampled at the new rate). Colour: BT.709 limited (the default), BT.709 full range, BT.601.
//! * Sound: the program mix in stereo, 5.1, 5.1 folded to stereo, or mono; optionally normalized
//!   to a loudness target and/or held under a true-peak ceiling. The mix is measured first
//!   (`splice_audio::loudness::finish`), then delivered by [`splice_audio::deliver`], the same
//!   code `splice export` uses; a mixing error fails the export, and a sound that is silent or clips is reported.
//! * The file is written under a temporary name and moved into place only when complete
//!   (`splice_engine::export`): a cancelled or failed export leaves the destination as it was.
//!   Nothing is replaced that the user did not agree to replace: a finished export whose name was
//!   taken meanwhile gets a free name beside it, and says so.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use splice_audio::deliver::Finishing;
use splice_audio::render::Delivery;
use splice_engine::encode::{OutputColor, VideoCodec};
use splice_engine::{Engine, EngineOptions, ExportOptions, ExportReport};
use splice_media::encode::Replace;
use splice_media::pictures::Picture;
use splice_model::edit::captions::CaptionFile;
use splice_model::{FrameRate, Time, ValidProject};

use crate::guard::{Guard, Leave, Reads};
use crate::recipe::VideoRate;

/// The formats offered, with a plain name: (codec name, label).
pub const PRESETS: &[(&str, &str)] = &[
    ("prores_proxy", "ProRes 422 Proxy (.mov)"),
    ("prores_lt", "ProRes 422 LT (.mov)"),
    ("prores", "ProRes 422 (.mov)"),
    ("prores_hq", "ProRes 422 HQ (.mov)"),
    ("prores_4444", "ProRes 4444 (.mov)"),
    ("dnxhr_lb", "DNxHR LB (.mxf)"),
    ("dnxhr_sq", "DNxHR SQ (.mxf)"),
    ("dnxhr_hq", "DNxHR HQ (.mxf)"),
    ("dnxhr_hqx", "DNxHR HQX 10-bit (.mxf)"),
    ("ffv1", "FFV1 lossless (.mkv)"),
    ("h264", "H.264 (.mp4)"),
    ("hevc", "HEVC (.mp4)"),
    ("hevc_10bit", "HEVC 10-bit (.mp4)"),
    ("av1", "AV1 (.mp4)"),
    ("av1_10bit", "AV1 10-bit (.mp4)"),
    ("png", "PNG pictures (a folder)"),
    ("png_alpha", "PNG pictures with transparency (a folder)"),
    ("tiff", "TIFF 16-bit pictures (a folder)"),
    ("dpx", "DPX 10-bit pictures (a folder)"),
    ("exr", "OpenEXR pictures, linear light (a folder)"),
];

/// The kind of picture a format writes, when it is an image sequence.
pub fn pictures(format: &str) -> Option<Picture> {
    Picture::parse(format)
}

/// A format's label.
pub fn label(format: &str) -> &str {
    PRESETS.iter().find(|(p, _)| *p == format).map_or(format, |(_, l)| l)
}

/// The file extension a preset writes.
pub fn extension(preset: &str) -> &'static str {
    match preset {
        p if pictures(p).is_some() => pictures(p).map_or("png", Picture::extension),
        p if p.starts_with("dnxhr") => "mxf",
        p if p.starts_with("ffv1") => "mkv",
        p if ["h264", "hevc", "av1"].iter().any(|c| p.starts_with(c)) => "mp4",
        _ => "mov",
    }
}

/// Which part of the sequence.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Span {
    Whole,
    InOut,
    Selection,
}

/// The file's colour: the programme `splice-engine` draws (SDR or an HDR master) and, for SDR,
/// its encoding.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Colour {
    /// An HDR master when the sources are one HDR colour space and the format carries HDR
    /// (10-bit ProRes, DNxHR HQX/444, HEVC Main 10), else Rec. 709 (the reference's default).
    Source,
    /// SDR: HDR sources tone mapped.
    Rec709,
    Rec709Full,
    Rec601,
    /// HDR masters (Rec. 2100): SDR sources conformed with 203 cd/m² as reference white.
    Pq,
    /// HLG sources only.
    Hlg,
}

impl Colour {
    pub const ALL: [(Colour, &'static str); 6] = [
        (Colour::Source, "Same as the sources (HDR when they are)"),
        (Colour::Rec709, "Rec. 709 (video range)"),
        (Colour::Rec709Full, "Rec. 709 (full range)"),
        (Colour::Rec601, "Rec. 601 (video range)"),
        (Colour::Pq, "Rec. 2100 PQ (HDR)"),
        (Colour::Hlg, "Rec. 2100 HLG (HDR)"),
    ];

    /// The programme the engine draws.
    pub fn space(self) -> splice_engine::export::ColorSpace {
        use splice_engine::export::ColorSpace as S;
        match self {
            Colour::Source => S::Source,
            Colour::Rec709 | Colour::Rec709Full | Colour::Rec601 => S::Rec709,
            Colour::Pq => S::Pq,
            Colour::Hlg => S::Hlg,
        }
    }

    /// The SDR encoding asked for (`None`: the engine's for the programme).
    fn output(self) -> Option<OutputColor> {
        let mut c = OutputColor::default();
        match self {
            Colour::Rec709Full => c.range = splice_media::Range::Full,
            Colour::Rec601 => {
                c.matrix = splice_media::Matrix::Bt601;
                c.primaries = splice_media::Primaries::Smpte170m;
            }
            _ => return None,
        }
        Some(c)
    }
}

/// The sound's channels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Mixdown {
    Stereo,
    Surround51,
    /// Mixed in 5.1 and folded to stereo (BS.775).
    Downmix51,
    Mono,
    /// No sound track.
    None,
}

impl Mixdown {
    pub const ALL: [(Mixdown, &'static str); 5] = [
        (Mixdown::Stereo, "Stereo"),
        (Mixdown::Surround51, "5.1"),
        (Mixdown::Downmix51, "5.1 folded to stereo"),
        (Mixdown::Mono, "Mono"),
        (Mixdown::None, "No sound"),
    ];

    /// What the mixer delivers (`None`: no sound track).
    pub(crate) fn delivery(self) -> Option<Delivery> {
        Some(match self {
            Mixdown::Stereo => Delivery::Stereo,
            Mixdown::Surround51 => Delivery::Surround51,
            Mixdown::Downmix51 => Delivery::Surround51Downmix,
            Mixdown::Mono => Delivery::Mono,
            Mixdown::None => return None,
        })
    }
}

/// Everything the export dialog chooses.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportSettings {
    pub preset: String,
    pub path: PathBuf,
    pub span: Span,
    /// `None`: the sequence's size.
    pub size: Option<(u32, u32)>,
    /// `None`: the sequence's rate.
    pub rate: Option<FrameRate>,
    pub colour: Colour,
    pub mixdown: Mixdown,
    /// The H.264, HEVC or AV1 picture's quality or bit rate.
    pub quality: VideoRate,
    /// The AAC sound's bit rate (H.264, HEVC and AV1 files).
    pub sound_rate: u32,
    /// Normalize to this integrated loudness (LUFS), gain only.
    pub loudness: Option<f64>,
    /// Hold true peaks under this (dBTP).
    pub ceiling: Option<f64>,
    /// The existing file the user confirmed replacing (it must be the one at `path`).
    #[serde(skip)]
    pub replace: Option<Leave>,
    /// The existing file the dialog last asked about: its Replace button confirms that one.
    #[serde(skip)]
    pub asked: Option<Leave>,
    /// The dialog last asked for the queue, not for an export at once (Replace asks again).
    #[serde(skip)]
    pub queue: bool,
    /// The user agreed that something is shown that was lost or lost its place: only what they were told of. Where
    /// a magic mask hides a thing and has lost it, that is written down with the map when the export is asked for
    /// ([`SpliceApp::agree_lost`](crate::app::SpliceApp)); of the rest see [`crate::standing`].
    #[serde(skip)]
    pub lost: bool,
    /// The captions are part of the picture, as the monitor shows them.
    pub burn_captions: bool,
    /// Caption files written beside the export (`captionFiles`): SubRip and/or WebVTT.
    pub caption_files: Vec<CaptionFile>,
    /// Existing caption files the user agreed to replace (as the system resolves them).
    #[serde(skip)]
    pub caption_replace: Vec<Leave>,
    /// Existing caption files the user chose to keep ("Keep them (no caption files)"): then no
    /// caption file is written at all, new ones included.
    pub caption_keep: Vec<PathBuf>,
    /// The caption files the dialog last asked about.
    #[serde(skip)]
    pub caption_asked: Vec<Leave>,
    /// The caption files to write, checked when the export starts ([`crate::flows`]).
    #[serde(skip)]
    pub caption_targets: Vec<CaptionTarget>,
}

impl ExportSettings {
    /// ProRes 422 HQ of the whole sequence beside `folder`.
    pub fn new(name: &str, folder: &Path) -> ExportSettings {
        let stem: String =
            name.chars().map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
        let stem = if stem.is_empty() { "export".to_string() } else { stem };
        ExportSettings {
            preset: "prores_hq".into(),
            path: folder.join(format!("{stem}.mov")),
            span: Span::Whole,
            size: None,
            rate: None,
            colour: Colour::Source,
            mixdown: Mixdown::Stereo,
            quality: VideoRate::Standard,
            sound_rate: 256_000,
            loudness: None,
            ceiling: Some(-1.0),
            replace: None,
            asked: None,
            queue: false,
            lost: false,
            burn_captions: false,
            caption_files: Vec::new(),
            caption_replace: Vec::new(),
            caption_keep: Vec::new(),
            caption_asked: Vec::new(),
            caption_targets: Vec::new(),
        }
    }

    /// How its sound is made, if it has any (pictures have none).
    pub(crate) fn delivery(&self) -> Option<Delivery> {
        self.mixdown.delivery().filter(|_| pictures(&self.preset).is_none())
    }

    /// The file it makes, or an image sequence's folder.
    pub fn makes(&self) -> PathBuf {
        match pictures(&self.preset) {
            Some(_) => splice_media::pictures::folder_of(&self.path),
            None => self.path.clone(),
        }
    }

    /// Whether these are choices the dialog can make (they were read from a file).
    pub(crate) fn allowed(&mut self) -> Result<(), String> {
        if !PRESETS.iter().any(|(p, _)| *p == self.preset) {
            return Err(format!("there is no format {}", self.preset));
        }
        if !self.path.is_absolute() || self.path.file_name().is_none() {
            return Err("it has no destination".into());
        }
        if !crate::recipe::SOUND_RATES.contains(&self.sound_rate) {
            self.sound_rate = 256_000;
        }
        self.loudness = self.loudness.filter(|v| (-36.0..=-8.0).contains(v));
        self.ceiling = self.ceiling.filter(|v| (-24.0..=0.0).contains(v));
        Ok(())
    }

    /// The destination with the preset's extension (in place of another preset's; anything else
    /// after a dot is part of the name: `cut v1.2`).
    pub fn with_extension(&mut self) {
        let wanted = extension(&self.preset);
        let own = |e: &std::ffi::OsStr| {
            ["mov", "mxf", "mkv", "mp4"].iter().any(|x| e.eq_ignore_ascii_case(x))
                || e.to_str().is_some_and(Picture::is_extension)
        };
        if self.path.extension().is_some_and(own) {
            self.path.set_extension(wanted);
        } else if self.path.file_name().is_some() {
            self.path.as_mut_os_string().push(format!(".{wanted}"));
        }
    }
}

/// A finished export: what the engine wrote and what the sound finish did.
#[derive(Clone, Debug)]
pub struct ExportOutcome {
    pub path: PathBuf,
    pub report: ExportReport,
    /// The loudness finish (`report['audio']` in the reference's terms), when there was sound.
    pub audio: Option<serde_json::Value>,
    /// Notices and fallbacks, one line each.
    pub warnings: Vec<String>,
    /// The caption files that could not be written, one line each (in the warnings too).
    pub unwritten: Vec<String>,
    /// How many caption files there are beside it.
    pub captions: usize,
    pub seconds: f64,
}

impl ExportOutcome {
    /// The report shown at the end, in plain words.
    pub fn summary(&self) -> String {
        let r = &self.report;
        let mut out = format!(
            "Wrote {} ({} frames, {}×{} at {} fps, {} encoder, {:.1} MB) in {:.1} s.",
            self.path.display(),
            r.frames,
            r.width,
            r.height,
            r.rate,
            r.encode.encoder,
            r.encode.bytes as f64 / 1e6,
            self.seconds
        );
        if let Some(tc) = &r.timecode {
            out.push_str(&format!(" Starts at {tc}."));
        }
        if let Some(a) = &self.audio {
            let f = |k: &str| a.pointer(k).and_then(serde_json::Value::as_f64);
            if let (Some(i), Some(tp)) = (f("/output/integrated"), f("/output/truePeak")) {
                out.push_str(&format!(" Sound: {i:.1} LUFS, true peak {tp:.1} dBTP."));
            }
            if a.pointer("/limiterActed").and_then(serde_json::Value::as_bool) == Some(true) {
                let by = f("/maxReductionDb").unwrap_or(0.0).abs();
                let by = if by < 0.05 { "less than 0.1".into() } else { format!("up to {by:.1}") };
                out.push_str(&format!(" The true-peak limiter took off {by} dB."));
            }
        }
        out
    }
}

type Readings = Arc<Mutex<Vec<Arc<Reads>>>>;

/// `leave` to replace the file at `path`, unless the open project came to read that file while the
/// export ran (then it goes beside it). Files are looked up here, on the export's own thread, as a
/// folder may be slow to answer.
fn leave_now(leave: Option<Leave>, path: &Path, readings: &Readings) -> Option<Leave> {
    let leave = leave?;
    let mut looked = 1;
    loop {
        let all = readings.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if all.len() <= looked {
            return Some(leave);
        }
        let mut guard = Guard::default();
        for pair in all[looked - 1..].windows(2) {
            guard.add(&pair[1].guard(Some(&pair[0])));
        }
        guard.check(path, None).ok()?;
        looked = all.len();
    }
}

/// An export running on a worker.
pub struct ExportJob {
    pub settings: ExportSettings,
    cancel: Arc<AtomicBool>,
    done: Arc<AtomicU64>,
    total: Arc<AtomicU64>,
    stage: Arc<Mutex<String>>,
    /// When the last frame was rendered (`None` before rendering starts).
    moved: Arc<Mutex<Option<Instant>>>,
    /// What the open project read when it started, and each time it read more since.
    readings: Readings,
    rx: Receiver<Result<ExportOutcome, String>>,
    pub started: Instant,
}

impl ExportJob {
    /// (frames done, frames in all).
    pub fn progress(&self) -> (u64, u64) {
        (self.done.load(Ordering::Relaxed), self.total.load(Ordering::Relaxed))
    }

    /// What it is doing (measuring the sound, rendering).
    pub fn stage(&self) -> String {
        self.stage.lock().map(|s| s.clone()).unwrap_or_default()
    }

    /// How long it has rendered without a new frame, once that is at least `after`: the encoder
    /// may have stopped answering.
    pub fn stalled(&self, after: Duration) -> Option<Duration> {
        let since = self.moved.lock().ok().and_then(|m| *m)?.elapsed();
        (since >= after && !self.cancelled()).then_some(since)
    }

    /// Tells an export that replaces a file what the open project reads now: once it reads that
    /// very file, the file stays ([`leave_now`]). No file is looked at here.
    pub fn reads_now(&self, reads: Reads) {
        let mut all = self.readings.lock().unwrap_or_else(|e| e.into_inner());
        if self.settings.replace.is_some() && all.last().is_none_or(|before| reads.more_than(before)) {
            all.push(Arc::new(reads));
        }
    }

    /// Asks it to stop before its next frame (the destination is left as it was).
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Release);
    }

    /// Whether Cancel was pressed.
    pub fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Acquire)
    }

    /// The result, once it has finished (a worker that stopped without one is a failure).
    pub fn result(&self) -> Option<Result<ExportOutcome, String>> {
        match self.rx.try_recv() {
            Ok(r) => Some(r),
            Err(std::sync::mpsc::TryRecvError::Empty) => None,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                Some(Err("The export stopped without finishing (see the log).".into()))
            }
        }
    }

    /// Waits for the result.
    pub fn wait(&self, timeout: std::time::Duration) -> Option<Result<ExportOutcome, String>> {
        match self.rx.recv_timeout(timeout) {
            Ok(r) => Some(r),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => None,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                Some(Err("The export stopped without finishing (see the log).".into()))
            }
        }
    }
}

/// The sequence as exported: another size or rate when asked.
fn export_project(project: &ValidProject, s: &ExportSettings) -> Result<ValidProject, String> {
    if s.size.is_none() && s.rate.is_none() {
        return Ok(project.clone());
    }
    let mut p = project.to_project();
    if let Some((w, h)) = s.size {
        if w < 16 || h < 16 || w % 2 == 1 || h % 2 == 1 || w > 8192 || h > 8192 {
            return Err(format!("{w}×{h}: the size must be even, from 16 to 8192."));
        }
        p.width = w;
        p.height = h;
    }
    if let Some(r) = s.rate {
        p.frame_rate = r;
    }
    ValidProject::check(p).map_err(|e| format!("The sequence cannot be exported at that size or rate: {}", e.message))
}

/// A caption file beside an export: its kind, where, and the file there the user agreed to
/// replace.
#[derive(Clone, Debug, PartialEq)]
pub struct CaptionTarget {
    pub kind: CaptionFile,
    pub path: PathBuf,
    pub replaces: Option<Leave>,
}

/// `<path without its extension>.<srt|vtt>` (a dotted name keeps its dots: `cut.rev.srt`).
pub fn sidecar_path(path: &Path, kind: CaptionFile) -> PathBuf {
    let mut name = path.with_extension("").into_os_string();
    name.push(".");
    name.push(kind.extension());
    PathBuf::from(name)
}

/// The caption files an export to `path` writes (`render_movie.py`): each kind asked for; when
/// none is but there are captions in the range, SubRip anyway (the file carries no subtitle
/// track: the reference's rule for a container without one). Nothing without captions.
pub fn caption_kinds(asked: &[CaptionFile], has_cues: bool) -> Vec<CaptionFile> {
    if !has_cues {
        return Vec::new();
    }
    let mut wanted: Vec<CaptionFile> = Vec::new();
    for k in asked {
        if !wanted.contains(k) {
            wanted.push(*k);
        }
    }
    if wanted.is_empty() {
        wanted.push(CaptionFile::Srt);
    }
    wanted
}

/// The caption files an export of `project` with `s` writes, checked by the write rule, and the
/// existing ones the user has not yet decided about (replace or keep).
pub fn caption_plan(
    guard: &crate::guard::Guard,
    project: &ValidProject,
    selection: &[splice_model::ClipId],
    s: &ExportSettings,
) -> Result<(Vec<CaptionTarget>, Vec<Leave>), String> {
    let range = span_range(project, s.span, selection)?;
    let (from, to) = range.unwrap_or((Time::ZERO, project.timeline_end()));
    let has_cues = !splice_model::edit::captions::cues_in(project, from, to).is_empty();
    // "Keep them (no caption files)": none at all, new ones included.
    if !s.caption_keep.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }
    let mut targets = Vec::new();
    let mut asked = Vec::new();
    // (Burned in, they are in the file: only what was asked for goes beside it.)
    let any = has_cues && !(s.burn_captions && s.caption_files.is_empty());
    for kind in caption_kinds(&s.caption_files, any) {
        let path = sidecar_path(&s.path, kind);
        match guard.check(&path, None)? {
            crate::guard::Dest::New(p) => targets.push(CaptionTarget { kind, path: p, replaces: None }),
            crate::guard::Dest::Replaces(p) => match s.caption_replace.iter().find(|l| l.covers(&p)) {
                Some(l) => targets.push(CaptionTarget { kind, path: p, replaces: Some(l.clone()) }),
                None => asked.push(Leave::of(&p)),
            },
        }
    }
    Ok((targets, asked))
}

/// Writes the export's caption files (`targets`, checked before the export started), the cues
/// cut to the range and timed from its first frame. Only the file the user agreed to replace is
/// replaced: with another at the target now, the captions go beside it, as they do beside an export that was given another
/// name (`beside`). Returns the notices (SubRip written unasked, existing files kept, other names)
/// and what could not be written, and why.
pub fn write_caption_files(
    cues: &[(f64, f64, String)],
    targets: &[CaptionTarget],
    asked: &[CaptionFile],
    kept: &[PathBuf],
    beside: Option<&Path>,
) -> (Vec<String>, Vec<String>) {
    let (mut notes, mut unwritten) = (Vec::new(), Vec::new());
    if cues.is_empty() {
        return (notes, unwritten);
    }
    for t in targets {
        let text = splice_model::edit::captions::sidecar_text(cues, t.kind);
        let to = beside.map_or_else(|| t.path.clone(), |movie| sidecar_path(movie, t.kind));
        let leave = t.replaces.as_ref().filter(|_| beside.is_none());
        match crate::guard::publish_with(&to, text.as_bytes(), leave) {
            Ok(path) => {
                if asked.is_empty() && t.kind == CaptionFile::Srt {
                    notes.push(
                        "This file carries no subtitle track: the captions were written to a sidecar SRT file beside it."
                            .into(),
                    );
                }
                if path != to {
                    notes.push(left_alone(&to, &path));
                }
            }
            Err(e) => unwritten.push(format!("The caption file could not be written: {e}.")),
        }
    }
    if !kept.is_empty() {
        let names: Vec<String> = kept.iter().map(|k| k.display().to_string()).collect();
        notes.push(format!("{} already existed and was kept: no caption files were written.", names.join(" and ")));
    }
    (notes, unwritten)
}

/// What is said when a finished file could not take its name.
fn left_alone(asked: &Path, got: &Path) -> String {
    let name = |p: &Path| p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    format!(
        "{} was already there when this export finished, and was not replaced: this one is {}.",
        name(asked),
        name(got)
    )
}

/// The range to export.
pub fn span_range(
    project: &ValidProject,
    span: Span,
    selection: &[splice_model::ClipId],
) -> Result<Option<(Time, Time)>, String> {
    match span {
        Span::Whole => Ok(None),
        Span::InOut => {
            let m = project.marks.clone().unwrap_or_default();
            // The Out mark is stored as the end of the frame it marks (exclusive).
            let (a, b) = (m.mark_in.unwrap_or(Time::ZERO), m.mark_out);
            let b = b.unwrap_or_else(|| project.timeline_end());
            if m.mark_in.is_none() && m.mark_out.is_none() {
                return Err("Set an In or Out point first (I and O).".into());
            }
            if b <= a {
                return Err("The Out point is before the In point.".into());
            }
            // Marks past the end of the sequence leave nothing to export (not a negative length).
            let b = b.min(project.timeline_end());
            if b <= a {
                return Err(
                    "There is nothing between the In and Out points: they are past the end of the sequence.".into()
                );
            }
            Ok(Some((a, b)))
        }
        Span::Selection => {
            let clips: Vec<_> = project.clips.iter().filter(|c| selection.contains(&c.id)).collect();
            let a = clips.iter().map(|c| c.start).min().ok_or("Select the clips to export first.")?;
            let b = clips.iter().map(|c| c.end()).max().unwrap_or(a);
            Ok(Some((a, b)))
        }
    }
}

/// What an export of `project` with `settings` is made of: the codec, the range, the sequence at
/// its size and rate, and the frames; or why it cannot be made.
#[allow(clippy::type_complexity)]
fn plan(
    project: &ValidProject,
    selection: &[splice_model::ClipId],
    settings: &ExportSettings,
) -> Result<(VideoCodec, Option<(Time, Time)>, ValidProject, (i64, i64)), String> {
    let codec = VideoCodec::parse(&settings.preset).ok_or_else(|| format!("Unknown preset {}", settings.preset))?;
    if settings.path.as_os_str().is_empty() {
        return Err("Choose where to write the file.".into());
    }
    let range = span_range(project, settings.span, selection)?;
    let seq = export_project(project, settings)?;
    let frames = splice_engine::export::export_range(&seq, range).map_err(|e| e.to_string())?;
    Ok((codec, range, seq, frames))
}

/// Whether an export can be made as asked (all that is known without starting it).
pub fn check(
    project: &ValidProject,
    selection: &[splice_model::ClipId],
    settings: &ExportSettings,
) -> Result<(), String> {
    plan(project, selection, settings).map(|_| ())
}

/// The sequence an export draws, at its size and rate, and its frames.
pub fn drawn(
    project: &ValidProject,
    selection: &[splice_model::ClipId],
    settings: &ExportSettings,
) -> Option<(ValidProject, (i64, i64))> {
    plan(project, selection, settings).ok().map(|(_, _, seq, frames)| (seq, frames))
}

/// How long the export will be, in seconds (`None` when the range cannot be exported).
pub fn seconds(project: &ValidProject, selection: &[splice_model::ClipId], settings: &ExportSettings) -> Option<f64> {
    let (a, b) = span_range(project, settings.span, selection).ok()?.unwrap_or((Time::ZERO, project.timeline_end()));
    Some((b - a).as_secs_f64())
}

/// What the monitor and an export share of what was worked out of the media files.
pub type WorkedOut = (Option<Arc<splice_engine::stabilize::Stabilizer>>, Option<Arc<splice_engine::maps::Maps>>);

/// What an export needs beside the project: its folder, the analyses, FFmpeg, the parts of separated sound.
type Beside = (Option<PathBuf>, WorkedOut, Option<PathBuf>, Option<splice_audio::parts::Store>);

/// Starts exporting `project` on a worker thread, on the application's device; stabilised clips
/// use `stabilizer`'s analyses (the monitor's), masks made from the picture `maps`; `ffmpeg` is the program named in the preferences
/// ([`crate::encoders`]).
pub fn start(
    gpu: Arc<splice_render::Gpu>,
    project: &ValidProject,
    (base, (stabilizer, maps), ffmpeg, parts): Beside,
    selection: &[splice_model::ClipId],
    settings: ExportSettings,
) -> Result<ExportJob, String> {
    let (codec, range, seq, (first, stop)) = plan(project, selection, &settings)?;
    let (from, to) = range.unwrap_or((Time::ZERO, project.timeline_end()));
    let cues = splice_model::edit::captions::cues_in(project, from, to);
    let cancel = Arc::new(AtomicBool::new(false));
    let done = Arc::new(AtomicU64::new(0));
    let total = Arc::new(AtomicU64::new((stop - first) as u64));
    let stage = Arc::new(Mutex::new("Starting…".to_string()));
    let moved = Arc::new(Mutex::new(None));
    let readings = Readings::default();
    let (tx, rx) = channel();
    let job = ExportJob {
        settings: settings.clone(),
        cancel: cancel.clone(),
        done: done.clone(),
        total: total.clone(),
        stage: stage.clone(),
        moved: moved.clone(),
        readings: readings.clone(),
        rx,
        started: Instant::now(),
    };
    let base_lock: crate::engine::SharedBase = Arc::new(std::sync::RwLock::new(base.clone()));
    std::thread::Builder::new()
        .name("splice-export".into())
        .spawn(move || {
            let started = Instant::now();
            let result = (|| -> Result<ExportOutcome, String> {
                let resolver = crate::engine::resolver(base_lock);
                // (It may have waited since the user was told.)
                let its = resolver.clone();
                let (store, find) = (parts.clone().filter(|_| settings.delivery().is_some()), resolver.clone());
                let lacks = || {
                    store.as_ref().map(|s| splice_audio::parts::not_ready(s, &seq, range, &*find)).unwrap_or_default()
                };
                let mut as_is = lacks();
                let provider = {
                    let r = resolver.clone();
                    crate::proxies::provider(parts, move |m| r(m))
                };
                let mut options = ExportOptions::new(codec);
                if codec.is_long_gop() {
                    options.external = crate::encoders::find(&settings.preset, ffmpeg.as_deref())?.external;
                    options.quality = settings.quality.quality(codec);
                    options.bitrate = settings.quality.bits();
                    options.audio_bitrate = Some(settings.sound_rate);
                }
                options.range = range;
                // (Pictures are Rec. 709: the choice for a video stays with the settings, for the next.)
                let colour = if pictures(&settings.preset).is_some() { Colour::Rec709 } else { settings.colour };
                options.color = colour.output();
                options.color_space = colour.space();
                options.burn_captions = settings.burn_captions;
                options.cancel = Some(cancel.clone());
                let (leave, at) = (settings.replace.clone(), settings.path.clone());
                options.replace = Some(Replace(Arc::new(move || leave_now(leave.clone(), &at, &readings))));
                let mut engine = Engine::new(
                    &gpu,
                    EngineOptions {
                        resolver: Some(resolver),
                        stabilize_store: stabilizer.as_ref().map(|s| s.store().root().to_path_buf()),
                        stabilizer,
                        // (From the check on: the sound takes a while.)
                        maps: maps.as_ref().map(splice_engine::maps::Maps::as_now),
                        ..Default::default()
                    },
                );
                // (Before the sound, which takes a while: what the pictures lack.)
                if let Ok(mut st) = stage.lock() {
                    *st = "Checking the footage and the masks…".into();
                }
                let ready = splice_engine::export::check_footage(&mut engine, &seq, (first, stop), Some(&cancel))
                    .map_err(|e| e.to_string());
                // (Here and not before it began: a drive may be slow, or a file there again only now.)
                let file = |m: &splice_model::schema::Media| its(m).filter(|_| !cancel.load(Ordering::Acquire));
                let stands = splice_engine::upright::told_now(&seq, base.as_deref(), (first, stop), &file);
                if cancel.load(Ordering::Acquire) {
                    return Err(splice_engine::EngineError::Cancelled.to_string());
                }
                match stands {
                    Ok(stands) => crate::standing::asks_too(ready, stands)?,
                    Err(unread) => ready.and(Err(unread))?,
                }
                let (mut audio_report, mut handed) = (None, None);
                let pictures = pictures(&settings.preset);
                options.alpha = pictures == Some(Picture::Png { alpha: true });
                match settings.delivery() {
                    None => options.picture_only = true,
                    Some(delivery) => {
                        let finishing = Finishing { delivery, loudness: settings.loudness, ceiling: settings.ceiling };
                        let sound =
                            splice_audio::deliver::program(&seq, (first, stop), finishing, provider, &cancel, || {
                                if let Ok(mut st) = stage.lock() {
                                    *st = "Measuring the sound…".into();
                                }
                            })
                            .map_err(|e| {
                                if cancel.load(Ordering::Acquire) {
                                    splice_engine::EngineError::Cancelled.to_string()
                                } else {
                                    e.to_string()
                                }
                            })?;
                        options.audio = Some(sound.source);
                        audio_report = sound.report;
                        handed = Some(sound.handed);
                    }
                }
                if cancel.load(Ordering::Acquire) {
                    return Err(splice_engine::EngineError::Cancelled.to_string());
                }
                if let Ok(mut st) = stage.lock() {
                    *st = "Rendering…".into();
                }
                let d = done.clone();
                let t = total.clone();
                let tick = move || {
                    if let Ok(mut m) = moved.lock() {
                        *m = Some(Instant::now());
                    }
                };
                tick();
                options.progress = Some(Box::new(move |n, all| {
                    tick();
                    d.store(n, Ordering::Relaxed);
                    t.store(all, Ordering::Relaxed);
                    splice_engine::ExportControl::Continue
                }));
                let report = splice_engine::export(&mut engine, &gpu, &seq, &settings.path, options)
                    .map_err(|e| e.to_string())?;
                let path = report.encode.path.clone();
                // (An image sequence is the folder of the name asked for.)
                let asked = settings.makes();
                let beside = (path != asked).then_some(path.as_path());
                let mut warnings: Vec<String> = beside.map(|p| left_alone(&asked, p)).into_iter().collect();
                // The captions' names take the place of an extension, which a folder has not.
                let file = beside.map(|p| match pictures {
                    Some(k) => PathBuf::from(format!("{}.{}", p.display(), k.extension())),
                    None => p.to_path_buf(),
                });
                warnings.extend(report.notices.iter().map(|n| crate::notices::said(&seq, n)));
                // (And what turned out to be damaged when it was read.)
                as_is.extend(lacks());
                warnings.extend(handed.iter().flat_map(|h| h.warnings()));
                warnings.extend(splice_audio::parts::said_not_ready(&as_is));
                // The movie is finished: nothing about its captions makes it a failed export.
                let (notes, unwritten) = write_caption_files(
                    &cues,
                    &settings.caption_targets,
                    &settings.caption_files,
                    &settings.caption_keep,
                    file.as_deref(),
                );
                if !unwritten.is_empty() {
                    let again = "The captions can be exported on their own: Export SRT… in the Captions panel.";
                    warnings.splice(0..0, unwritten.iter().cloned().chain([again.into()]));
                }
                warnings.extend(notes);
                Ok(ExportOutcome {
                    path: path.clone(),
                    report,
                    audio: audio_report,
                    warnings,
                    captions: if cues.is_empty() { 0 } else { settings.caption_targets.len() - unwritten.len() },
                    unwritten,
                    seconds: started.elapsed().as_secs_f64(),
                })
            })();
            let _ = tx.send(result);
        })
        .map_err(|e| format!("Could not start the export: {e}"))?;
    Ok(job)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// In and Out points past the end of the sequence leave nothing to export: said so, not a
    /// negative length.
    #[test]
    fn marks_past_the_end_leave_nothing_to_export() {
        let v = serde_json::json!({
            "name": "Short", "width": 320, "height": 240, "fps": 24,
            "media": [{"id": "m1", "name": "c", "src": "/none.mov", "type": "video", "duration": 3.0}],
            "clips": [{"id": "c1", "mediaId": "m1", "type": "video", "track": 1, "start": 0.0, "duration": 3.0, "in": 0.0}]
        });
        let mut p = splice_model::migrate::open_any(&v.to_string()).unwrap().project;
        let marks = |a: f64, b: f64| splice_model::schema::Marks {
            mark_in: Time::from_secs_f64(a),
            mark_out: Time::from_secs_f64(b),
            extra: Default::default(),
        };
        let mut s = ExportSettings::new("x", Path::new("/tmp"));
        s.span = Span::InOut;
        p.marks = Some(marks(5.0, 10.0));
        let past = ValidProject::check(p.clone()).unwrap();
        let why = span_range(&past, Span::InOut, &[]).unwrap_err();
        assert!(why.contains("nothing") && why.contains("past the end"), "{why}");
        assert_eq!(seconds(&past, &[], &s), None);
        // Starting at the very end is just as empty; a range that is in the sequence is not.
        p.marks = Some(marks(3.0, 10.0));
        assert!(span_range(&ValidProject::check(p.clone()).unwrap(), Span::InOut, &[]).is_err());
        p.marks = Some(marks(1.0, 10.0));
        let inside = ValidProject::check(p).unwrap();
        assert_eq!(seconds(&inside, &[], &s), Some(2.0));
    }
}
