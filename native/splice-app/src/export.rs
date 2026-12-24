//! Export: the sequence (or a range of it) rendered by `splice-engine` and encoded, with the
//! sound mixed by `splice-audio`, on a worker thread with progress and Cancel.
//!
//! * Presets are `splice-media`'s codecs. H.264 and HEVC need a hardware encoder in this build
//!   (no software encoder is shipped); [`hardware_note`] tries to open one and says why not.
//! * Range: the whole sequence, In to Out, or the selected clips' span. Size and frame rate:
//!   the sequence's, or another (the engine fits the picture into the new frame; the timeline is
//!   sampled at the new rate). Colour: BT.709 limited (the default), BT.709 full range, BT.601.
//! * Sound: the program mix in stereo, 5.1, 5.1 folded to stereo, or mono; optionally normalized
//!   to a loudness target and/or held under a true-peak ceiling. The mix is measured first
//!   (`splice_audio::loudness::finish`), then delivered through [`MixAudio`], which implements
//!   the engine's `AudioSource` on the mix (see `splice-engine/README.md`): sample 0 is the first
//!   exported frame, positions are export-relative, short reads are looped, the end is padded
//!   with silence, planar becomes interleaved, and a mixing error fails the export.
//! * The file is written under a temporary name and moved into place only when complete
//!   (`splice_engine::export`): a cancelled or failed export leaves the destination as it was.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use splice_audio::Layout;
use splice_audio::loudness::{Normalization, Run};
use splice_audio::render::{MixSource, PcmSource};
use splice_engine::encode::{AudioSource, Container, OutputColor, VideoCodec};
use splice_engine::{Engine, EngineOptions, ExportOptions, ExportReport};
use splice_model::edit::captions::CaptionFile;
use splice_model::{FrameRate, Time, ValidProject};

/// The presets offered, with a plain name: (codec name, label).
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
    ("h264", "H.264, hardware encoder (.mp4)"),
    ("hevc", "HEVC, hardware encoder (.mp4)"),
    ("hevc_10bit", "HEVC Main 10, hardware encoder (.mp4)"),
];

/// The file extension a preset writes.
pub fn extension(preset: &str) -> &'static str {
    match preset {
        p if p.starts_with("dnxhr") => "mxf",
        p if p.starts_with("ffv1") => "mkv",
        p if p.starts_with("h264") || p.starts_with("hevc") => "mp4",
        _ => "mov",
    }
}

/// Which part of the sequence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Span {
    Whole,
    InOut,
    Selection,
}

/// The file's colour: the programme `splice-engine` draws (SDR or an HDR master) and, for SDR,
/// its encoding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
}

/// Everything the export dialog chooses.
#[derive(Clone, Debug, PartialEq)]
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
    /// Normalize to this integrated loudness (LUFS), gain only.
    pub loudness: Option<f64>,
    /// Hold true peaks under this (dBTP).
    pub ceiling: Option<f64>,
    /// The existing file the user confirmed replacing (it must be `path`'s file).
    pub replace: Option<PathBuf>,
    /// The existing file the dialog last asked about: its Replace button confirms that one.
    pub asked: Option<PathBuf>,
    /// Caption files written beside the export (`captionFiles`): SubRip and/or WebVTT.
    pub caption_files: Vec<CaptionFile>,
    /// Existing caption files the user agreed to replace (as the system resolves them).
    pub caption_replace: Vec<PathBuf>,
    /// Existing caption files the user chose to keep ("Keep them (no caption files)"): then no
    /// caption file is written at all, new ones included.
    pub caption_keep: Vec<PathBuf>,
    /// The caption files the dialog last asked about.
    pub caption_asked: Vec<PathBuf>,
    /// The caption files to write, checked when the export starts ([`crate::flows`]).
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
            loudness: None,
            ceiling: Some(-1.0),
            replace: None,
            asked: None,
            caption_files: Vec::new(),
            caption_replace: Vec::new(),
            caption_keep: Vec::new(),
            caption_asked: Vec::new(),
            caption_targets: Vec::new(),
        }
    }

    /// The destination with the preset's extension.
    pub fn with_extension(&mut self) {
        self.path.set_extension(extension(&self.preset));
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

/// An export running on a worker.
pub struct ExportJob {
    pub settings: ExportSettings,
    cancel: Arc<AtomicBool>,
    done: Arc<AtomicU64>,
    total: Arc<AtomicU64>,
    stage: Arc<Mutex<String>>,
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

/// Whether a codec's encoder opens on this machine: `None` when it does, else why not, in plain
/// words. Only H.264 and HEVC can be missing (they need a hardware encoder).
pub fn hardware_note(preset: &str) -> Option<String> {
    let codec = VideoCodec::parse(preset)?;
    if !matches!(codec, VideoCodec::H264(_) | VideoCodec::Hevc { .. }) {
        return None;
    }
    static CHECKED: Mutex<Vec<(String, Option<String>)>> = Mutex::new(Vec::new());
    if let Ok(c) = CHECKED.lock()
        && let Some((_, note)) = c.iter().find(|(p, _)| p == preset)
    {
        return note.clone();
    }
    let dir = std::env::temp_dir();
    let probe = dir.join(format!(".splice-encoder-check-{}-{preset}.mp4", std::process::id()));
    let mut settings = splice_media::encode::EncodeSettings::new(
        codec,
        Container::Mp4,
        256,
        144,
        FrameRate::whole(25).expect("25 fps"),
    );
    settings.audio = None;
    let note = match splice_media::encode::Encoder::create(&probe, settings, None) {
        Ok(enc) => {
            drop(enc);
            None
        }
        Err(e) => Some(format!(
            "No {} hardware encoder is available on this computer ({e}). Choose ProRes, DNxHR or FFV1, \
             or export on a machine with a VAAPI, NVENC, AMF or Media Foundation encoder.",
            if matches!(codec, VideoCodec::H264(_)) { "H.264" } else { "HEVC" }
        )),
    };
    let _ = std::fs::remove_file(&probe);
    if let Ok(mut c) = CHECKED.lock() {
        c.push((preset.to_string(), note.clone()));
    }
    note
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

/// A caption file beside an export: its kind, where, and whether it replaces a file there the
/// user agreed to replace.
#[derive(Clone, Debug, PartialEq)]
pub struct CaptionTarget {
    pub kind: CaptionFile,
    pub path: PathBuf,
    pub replaces: bool,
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

/// Writes the export's caption files (`targets`, checked before the export started), the cues
/// cut to the range and timed from its first frame; a file that appeared at a new target since
/// is never replaced. Returns the notices: SubRip written unasked, existing files kept.
pub fn write_caption_files(
    cues: &[(f64, f64, String)],
    targets: &[CaptionTarget],
    asked: &[CaptionFile],
    kept: &[PathBuf],
) -> Result<Vec<String>, String> {
    let mut notes = Vec::new();
    if cues.is_empty() {
        return Ok(notes);
    }
    if asked.is_empty() && targets.iter().any(|t| t.kind == CaptionFile::Srt) {
        notes.push(
            "This file carries no subtitle track: the captions were written to a sidecar SRT file beside it.".into(),
        );
    }
    for t in targets {
        let dest = if t.replaces {
            crate::guard::Dest::Replaces(t.path.clone())
        } else {
            crate::guard::Dest::New(t.path.clone())
        };
        let text = splice_model::edit::captions::sidecar_text(cues, t.kind);
        crate::guard::publish(&dest, text.as_bytes())?;
    }
    if !kept.is_empty() {
        let names: Vec<String> = kept.iter().map(|k| k.display().to_string()).collect();
        notes.push(format!("{} already existed and was kept: no caption files were written.", names.join(" and ")));
    }
    Ok(notes)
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
            Ok(Some((a, b.min(project.timeline_end()))))
        }
        Span::Selection => {
            let clips: Vec<_> = project.clips.iter().filter(|c| selection.contains(&c.id)).collect();
            let a = clips.iter().map(|c| c.start).min().ok_or("Select the clips to export first.")?;
            let b = clips.iter().map(|c| c.end()).max().unwrap_or(a);
            Ok(Some((a, b)))
        }
    }
}

/// The program mix delivered to the encoder (see the module documentation).
pub struct MixAudio {
    mix: MixSource,
    channels: usize,
    runs: Vec<Run>,
    gain: f64,
    planar: Vec<Vec<f32>>,
    /// The highest sample delivered (its bits as `f32`; 1.0 is full scale).
    peak: Arc<AtomicU32>,
}

impl MixAudio {
    /// Delivers `mix` with a finish's gain (dB) and limiter envelope.
    pub fn new(mix: MixSource, gain_db: f64, runs: Vec<Run>) -> MixAudio {
        let channels = mix.layout().channels();
        let gain = if gain_db != 0.0 { 10f64.powf(gain_db / 20.0) } else { 1.0 };
        MixAudio { mix, channels, runs, gain, planar: vec![Vec::new(); channels], peak: Default::default() }
    }
}

impl AudioSource for MixAudio {
    fn rate(&self) -> u32 {
        self.mix.rate()
    }

    fn channels(&self) -> u16 {
        self.channels as u16
    }

    fn read(&mut self, start: i64, out: &mut [f32]) -> splice_media::Result<()> {
        let ch = self.channels.max(1);
        let frames = out.len() / ch;
        let err = |e: splice_audio::Error| splice_media::Error::Unsupported(format!("sound: {e}"));
        let start = start.max(0) as u64;
        if self.mix.position() != start {
            self.mix.seek(start).map_err(err)?;
        }
        let unity = self.runs.is_empty() && self.gain == 1.0;
        let mut filled = 0;
        let mut peak = f32::from_bits(self.peak.load(Ordering::Relaxed));
        while filled < frames {
            for c in self.planar.iter_mut() {
                c.resize(frames - filled, 0.0);
            }
            let n = self.mix.read(&mut self.planar).map_err(err)?;
            if n == 0 {
                break;
            }
            for i in 0..n {
                let g = if unity {
                    1.0
                } else {
                    splice_audio::loudness::finished_gain(&self.runs, self.gain, start + (filled + i) as u64)
                };
                for c in 0..ch {
                    let x = self.planar[c][i] * g;
                    peak = peak.max(x.abs());
                    out[(filled + i) * ch + c] = x;
                }
            }
            filled += n;
        }
        self.peak.store(peak.to_bits(), Ordering::Relaxed);
        // Past the end of the mix: silence.
        out[filled * ch..].fill(0.0);
        Ok(())
    }
}

/// A program read for measuring that stops (with an error) once the export is cancelled.
struct Stoppable<'a> {
    mix: &'a mut MixSource,
    stop: &'a AtomicBool,
}

impl splice_audio::loudness::Program for Stoppable<'_> {
    fn channels(&self) -> usize {
        splice_audio::loudness::Program::channels(self.mix)
    }
    fn rate(&self) -> u32 {
        splice_audio::loudness::Program::rate(self.mix)
    }
    fn frames(&self) -> u64 {
        splice_audio::loudness::Program::frames(self.mix)
    }
    fn speakers(&self) -> Option<u64> {
        splice_audio::loudness::Program::speakers(self.mix)
    }
    fn rewind(&mut self) -> Result<(), splice_audio::Error> {
        splice_audio::loudness::Program::rewind(self.mix)
    }
    fn read(&mut self, out: &mut [Vec<f32>]) -> Result<usize, splice_audio::Error> {
        if self.stop.load(Ordering::Acquire) {
            return Err(splice_audio::Error::Invalid(splice_engine::EngineError::Cancelled.to_string()));
        }
        splice_audio::loudness::Program::read(self.mix, out)
    }
}

/// The export's sound: its source, the finish's report, and the highest sample delivered.
type Sound = (Box<dyn AudioSource>, Option<serde_json::Value>, Arc<AtomicU32>);

/// The mix of `seq` for exported frames `[first, stop)`, measured and finished as asked.
fn sound(
    seq: &ValidProject,
    first: i64,
    stop: i64,
    s: &ExportSettings,
    provider: Arc<dyn splice_audio::source::SourceProvider>,
    stage: &Mutex<String>,
    cancel: &AtomicBool,
) -> Result<Sound, String> {
    use splice_audio::mixer::{Mixer, MixerOptions};
    let rate = 48_000u32;
    let plan = Arc::new(splice_audio::Plan::new(seq, &Default::default()).map_err(|e| e.to_string())?);
    let (layout, fold_51) = match s.mixdown {
        Mixdown::Surround51 => (Layout::Surround51, false),
        Mixdown::Downmix51 => (Layout::Stereo, true),
        Mixdown::Mono => (Layout::Mono, false),
        _ => (Layout::Stereo, false),
    };
    let opts = MixerOptions { rate, layout, fold_51, preroll: rate as usize, strict: true, ..Default::default() };
    let fps = seq.frame_rate;
    let sample = |f: i64| -> i64 {
        let n = f as i128 * rate as i128 * fps.den() as i128;
        let d = fps.num() as i128;
        let (q, r) = (n.div_euclid(d), n.rem_euclid(d));
        (q + i128::from(2 * r > d || (2 * r == d && q % 2 != 0))) as i64
    };
    let (a, b) = (sample(first), sample(stop));
    let mut mix = MixSource::new(Mixer::new(plan.clone(), provider.clone(), opts.clone()), a, b);
    if s.loudness.is_none() && s.ceiling.is_none() {
        let audio = MixAudio::new(mix, 0.0, Vec::new());
        let peak = audio.peak.clone();
        return Ok((Box::new(audio), None, peak));
    }
    if let Ok(mut st) = stage.lock() {
        *st = "Measuring the sound…".into();
    }
    let normalization = s.loudness.map(|target| Normalization { target, limit: false });
    let mut stoppable = Stoppable { mix: &mut mix, stop: cancel };
    let finish = splice_audio::loudness::finish(&mut stoppable, s.ceiling, normalization).map_err(|e| {
        if cancel.load(Ordering::Acquire) { splice_engine::EngineError::Cancelled.to_string() } else { e.to_string() }
    })?;
    let report = serde_json::to_value(&finish.report).ok();
    let mix = MixSource::new(Mixer::new(plan, provider, opts), a, b);
    let audio = MixAudio::new(mix, finish.gain_db, finish.runs);
    let peak = audio.peak.clone();
    Ok((Box::new(audio), report, peak))
}

/// Starts exporting `project` on a worker thread, on the application's device; stabilised clips
/// use `stabilizer`'s analyses (the monitor's).
pub fn start(
    gpu: Arc<splice_render::Gpu>,
    project: &ValidProject,
    (base, stabilizer): (Option<PathBuf>, Option<Arc<splice_engine::stabilize::Stabilizer>>),
    selection: &[splice_model::ClipId],
    settings: ExportSettings,
) -> Result<ExportJob, String> {
    let codec = VideoCodec::parse(&settings.preset).ok_or_else(|| format!("Unknown preset {}", settings.preset))?;
    if let Some(note) = hardware_note(&settings.preset) {
        return Err(note);
    }
    if settings.path.as_os_str().is_empty() {
        return Err("Choose where to write the file.".into());
    }
    let range = span_range(project, settings.span, selection)?;
    let (from, to) = range.unwrap_or((Time::ZERO, project.timeline_end()));
    let cues = splice_model::edit::captions::cues_in(project, from, to);
    let seq = export_project(project, &settings)?;
    let (first, stop) = splice_engine::export::export_range(&seq, range).map_err(|e| e.to_string())?;
    let cancel = Arc::new(AtomicBool::new(false));
    let done = Arc::new(AtomicU64::new(0));
    let total = Arc::new(AtomicU64::new((stop - first) as u64));
    let stage = Arc::new(Mutex::new("Starting…".to_string()));
    let (tx, rx) = channel();
    let job = ExportJob {
        settings: settings.clone(),
        cancel: cancel.clone(),
        done: done.clone(),
        total: total.clone(),
        stage: stage.clone(),
        rx,
        started: Instant::now(),
    };
    let base_lock: crate::engine::SharedBase = Arc::new(std::sync::RwLock::new(base));
    std::thread::Builder::new()
        .name("splice-export".into())
        .spawn(move || {
            let started = Instant::now();
            let result = (|| -> Result<ExportOutcome, String> {
                let resolver = crate::engine::resolver(base_lock);
                let provider: Arc<dyn splice_audio::source::SourceProvider> = {
                    let r = resolver.clone();
                    Arc::new(splice_audio::source::MediaProvider::new(move |m| r(m)))
                };
                let mut options = ExportOptions::new(codec);
                options.range = range;
                options.color = settings.colour.output();
                options.color_space = settings.colour.space();
                options.cancel = Some(cancel.clone());
                let mut audio_report = None;
                let mut peak = None;
                if settings.mixdown == Mixdown::None {
                    options.picture_only = true;
                } else {
                    let (a, r, p) = sound(&seq, first, stop, &settings, provider, &stage, &cancel)?;
                    options.audio = Some(a);
                    audio_report = r;
                    peak = Some(p);
                }
                if cancel.load(Ordering::Acquire) {
                    return Err(splice_engine::EngineError::Cancelled.to_string());
                }
                if let Ok(mut st) = stage.lock() {
                    *st = "Rendering…".into();
                }
                let d = done.clone();
                let t = total.clone();
                options.progress = Some(Box::new(move |n, all| {
                    d.store(n, Ordering::Relaxed);
                    t.store(all, Ordering::Relaxed);
                    splice_engine::ExportControl::Continue
                }));
                let mut engine = Engine::new(
                    &gpu,
                    EngineOptions {
                        resolver: Some(resolver),
                        stabilize_store: stabilizer.as_ref().map(|s| s.store().root().to_path_buf()),
                        stabilizer,
                        ..Default::default()
                    },
                );
                let report = splice_engine::export(&mut engine, &gpu, &seq, &settings.path, options)
                    .map_err(|e| e.to_string())?;
                let mut warnings: Vec<String> = report.notices.iter().map(ToString::to_string).collect();
                let peak = peak.map_or(0.0, |p| f32::from_bits(p.load(Ordering::Relaxed)));
                if settings.ceiling.is_none() && peak > 1.0 {
                    let over = (20.0 * f64::from(peak).log10()).max(0.1);
                    warnings.push(format!(
                        "The sound clips in the file: it goes up to {over:.1} dB over full scale. Lower it, or export \
                         with the true-peak ceiling."
                    ));
                }
                warnings.extend(write_caption_files(
                    &cues,
                    &settings.caption_targets,
                    &settings.caption_files,
                    &settings.caption_keep,
                )?);
                Ok(ExportOutcome {
                    path: settings.path.clone(),
                    report,
                    audio: audio_report,
                    warnings,
                    seconds: started.elapsed().as_secs_f64(),
                })
            })();
            let _ = tx.send(result);
        })
        .map_err(|e| format!("Could not start the export: {e}"))?;
    Ok(job)
}
