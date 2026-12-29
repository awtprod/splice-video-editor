//! Offline render: the pull API an encoder reads, and WAV deliveries (the program, stems and
//! track isolations) with the reference's loudness finishing and report.
//!
//! **Plugging into an encoder.** [`MixSource`] implements [`PcmSource`]: planar `f32` blocks
//! for a sample range at a chosen rate and layout, pulled as fast as the consumer wants. An
//! export that wants the finished program (normalized and limited) wraps it as
//! [`Finished`](crate::loudness::Finished) after [`finish`](crate::loudness::finish) has
//! measured it, which is what [`export_wav`] does. An `AudioSource` trait in another crate
//! is satisfied by forwarding its `read` to [`PcmSource::read`].

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;

use serde_json::{Value, json};
use splice_model::{Project, Time};

use crate::loudness::{self, Finish, Measurement, Normalization, Program};
use crate::mixer::{Master, Mixer, MixerOptions};
use crate::plan::{Plan, PlanOptions, TrackKey, track_label};
use crate::source::SourceProvider;
use crate::wav::{SampleFormat, WavWriter};
use crate::{Error, Layout};

/// A source of PCM blocks for an encoder.
pub trait PcmSource: Send {
    fn rate(&self) -> u32;
    fn layout(&self) -> Layout;
    /// Total frames this source delivers.
    fn frames(&self) -> u64;
    /// The frame the next `read` starts at.
    fn position(&self) -> u64;
    /// Repositions (any frame; the mix pre-rolls its effects).
    fn seek(&mut self, frame: u64) -> Result<(), Error>;
    /// Fills up to `out[c].len()` frames of each channel; returns how many (0 at the end).
    fn read(&mut self, out: &mut [Vec<f32>]) -> Result<usize, Error>;
}

/// The mix of output samples `start..end`.
pub struct MixSource {
    mixer: Mixer,
    start: i64,
    end: i64,
    pos: i64,
    /// Most frames one `read` pulls (`None`: as many as asked).
    pull: Option<usize>,
    /// The largest read made and how many (the tests check that read sizes really vary).
    largest_read: usize,
    reads: u64,
}

impl MixSource {
    pub fn new(mixer: Mixer, start: i64, end: i64) -> MixSource {
        MixSource { mixer, start, end: end.max(start), pos: start, pull: None, largest_read: 0, reads: 0 }
    }

    /// Pulls at most `frames` per read, whatever the consumer asks: the mix must not depend on
    /// how it is read (tests vary it).
    pub fn with_pull(mut self, frames: Option<usize>) -> MixSource {
        self.pull = frames.filter(|f| *f > 0);
        self
    }

    pub fn mixer(&self) -> &Mixer {
        &self.mixer
    }

    /// The largest number of frames one read has pulled so far, and the number of reads.
    pub fn reads(&self) -> (usize, u64) {
        (self.largest_read, self.reads)
    }
}

impl PcmSource for MixSource {
    fn rate(&self) -> u32 {
        self.mixer.rate()
    }
    fn layout(&self) -> Layout {
        self.mixer.output_layout()
    }
    fn frames(&self) -> u64 {
        (self.end - self.start) as u64
    }
    fn position(&self) -> u64 {
        (self.pos - self.start) as u64
    }
    fn seek(&mut self, frame: u64) -> Result<(), Error> {
        self.pos = self.start + (frame as i64).min(self.end - self.start);
        Ok(())
    }
    fn read(&mut self, out: &mut [Vec<f32>]) -> Result<usize, Error> {
        let want = out.first().map_or(0, |c| c.len()).min(self.pull.unwrap_or(usize::MAX));
        let n = (want as i64).min(self.end - self.pos).max(0) as usize;
        if n == 0 {
            return Ok(0);
        }
        self.mixer.render(self.pos, out, n)?;
        self.largest_read = self.largest_read.max(n);
        self.reads += 1;
        self.pos += n as i64;
        Ok(n)
    }
}

impl Program for MixSource {
    fn speakers(&self) -> Option<u64> {
        Some(match self.layout() {
            Layout::Mono => crate::layout::SourceLayout::MONO.mask,
            Layout::Stereo => crate::layout::SourceLayout::STEREO.mask,
            Layout::Surround51 => crate::layout::SourceLayout::SURROUND_51.mask,
        })
    }
    fn channels(&self) -> usize {
        self.layout().channels()
    }
    fn rate(&self) -> u32 {
        self.mixer.rate()
    }
    fn frames(&self) -> u64 {
        PcmSource::frames(self)
    }
    fn rewind(&mut self) -> Result<(), Error> {
        self.seek(0)
    }
    fn read(&mut self, out: &mut [Vec<f32>]) -> Result<usize, Error> {
        PcmSource::read(self, out)
    }
}

/// Delivery layout (`audioLayout`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    Mono,
    Stereo,
    Surround51,
    /// Mixed in 5.1, delivered as its stereo fold-down.
    Surround51Downmix,
}

impl Delivery {
    pub fn parse(s: &str) -> Result<Delivery, Error> {
        Ok(match s {
            "stereo" => Delivery::Stereo,
            "5.1" => Delivery::Surround51,
            "5.1-downmix" => Delivery::Surround51Downmix,
            "mono" => Delivery::Mono,
            _ => return Err(Error::Invalid("Invalid audio layout: use stereo, 5.1 or 5.1-downmix".into())),
        })
    }

    pub(crate) fn mixer(self, rate: u32, master: Master, preroll: usize) -> MixerOptions {
        let (layout, fold_51) = match self {
            Delivery::Mono => (Layout::Mono, false),
            Delivery::Stereo => (Layout::Stereo, false),
            Delivery::Surround51 => (Layout::Surround51, false),
            Delivery::Surround51Downmix => (Layout::Surround51, true),
        };
        MixerOptions { rate, layout, fold_51, master, preroll, strict: true }
    }

    pub fn name(self) -> &'static str {
        match self {
            Delivery::Mono => "mono",
            Delivery::Stereo => "stereo",
            Delivery::Surround51 => "5.1",
            Delivery::Surround51Downmix => "5.1-downmix",
        }
    }
}

/// How much of a mix is run before a range that does not start at 0, seconds, at least.
pub(crate) const PREROLL: f64 = 2.0;

/// What to export.
#[derive(Debug, Clone)]
pub struct ExportOptions {
    pub rate: u32,
    pub delivery: Delivery,
    /// Timeline range `[start, end)`; snapped to frames as the reference does.
    pub range: Option<(Time, Time)>,
    /// True-peak ceiling in dBTP (`None`: limiter off). Default -1.
    pub ceiling: Option<f64>,
    pub normalization: Option<Normalization>,
    pub format: SampleFormat,
    /// Seconds of mix run before a range that does not start at 0.
    pub preroll_seconds: f64,
    /// Most frames each read of the mix pulls (`pullFrames`; `None`: the reader's block size).
    pub pull_frames: Option<usize>,
}

impl Default for ExportOptions {
    fn default() -> ExportOptions {
        ExportOptions {
            rate: crate::DEFAULT_RATE,
            delivery: Delivery::Stereo,
            range: None,
            ceiling: Some(-1.0),
            normalization: None,
            format: SampleFormat::Pcm24,
            preroll_seconds: PREROLL,
            pull_frames: None,
        }
    }
}

impl ExportOptions {
    /// Reads the reference's export options (`limiter`, `limiterCeiling`, `normalize`,
    /// `normalizeMode`, `audioLayout`, `range`, `audioCodec`).
    pub fn from_reference(options: &Value) -> Result<ExportOptions, Error> {
        let mut o = ExportOptions::default();
        let limiter = match options.get("limiter") {
            None | Some(Value::Null) => true,
            Some(Value::Bool(b)) => *b,
            Some(_) => return Err(Error::Invalid("Invalid limiter setting: use true or false".into())),
        };
        let ceiling = match options.get("limiterCeiling") {
            None | Some(Value::Null) => -1.0,
            Some(v) => v
                .as_f64()
                .filter(|c| c.is_finite() && (-24.0..=0.0).contains(c))
                .ok_or_else(|| Error::Invalid("Invalid limiter ceiling (dBFS): use a number from -24 to 0".into()))?,
        };
        o.ceiling = limiter.then_some(ceiling);
        o.normalization = Normalization::parse(
            options.get("normalize").unwrap_or(&Value::Null),
            options.get("normalizeMode").and_then(Value::as_str),
        )?;
        if o.normalization.is_some_and(|n| n.limit) && !limiter {
            return Err(Error::Invalid("Loudness normalization with limiting needs the limiter".into()));
        }
        if let Some(layout) = options.get("audioLayout").and_then(Value::as_str) {
            o.delivery = Delivery::parse(layout)?;
        }
        if let Some(v) = options.get("pullFrames").filter(|v| !v.is_null()) {
            let f = v.as_u64().filter(|f| (1..=1 << 24).contains(f)).ok_or_else(|| {
                Error::Invalid("Invalid pullFrames: use a whole number of frames from 1 to 16777216".into())
            })?;
            o.pull_frames = Some(f as usize);
        }
        if let Some(codec) = options.get("audioCodec").and_then(Value::as_str) {
            o.format = SampleFormat::parse(codec)
                .ok_or_else(|| Error::Invalid("Invalid audio codec: use pcm16, pcm24 or pcm32f".into()))?;
        }
        if let Some(range) = options.get("range").filter(|r| !r.is_null()) {
            let t = |k: &str| {
                range
                    .get(k)
                    .and_then(Value::as_f64)
                    .and_then(Time::from_secs_f64)
                    .ok_or_else(|| Error::Invalid("Invalid export range".into()))
            };
            o.range = Some((t("start")?, t("end")?));
        }
        Ok(o)
    }
}

/// The output samples an export covers: the range snapped to frames (`round(t·fps)`), or the
/// whole timeline rounded up to a frame.
pub fn export_span(plan: &Plan, rate: u32, range: Option<(Time, Time)>) -> Result<(i64, i64), Error> {
    let fps = plan.frame_rate;
    let sample_of_frame =
        |f: i64| crate::round_half_even(f as i128 * rate as i128 * fps.den() as i128, fps.num() as i128) as i64;
    let frame_round = |t: Time| {
        crate::round_half_even(
            t.ticks() as i128 * fps.num() as i128,
            splice_model::time::TICKS_PER_SECOND as i128 * fps.den() as i128,
        ) as i64
    };
    let total = fps.frame_ceil(plan.end);
    match range {
        None => Ok((0, sample_of_frame(total))),
        Some((a, b)) => {
            let (first, stop) = (frame_round(a), frame_round(b));
            if !(0 <= first && first < stop && stop <= total) {
                return Err(Error::Invalid("Invalid export range: use a span inside the timeline".into()));
            }
            Ok((sample_of_frame(first), sample_of_frame(stop)))
        }
    }
}

fn finite2(v: f64) -> Value {
    if v.is_finite() { json!((v * 100.0).round() / 100.0) } else { Value::Null }
}

/// A measurement as the reference reports it (`audio_loudness.public`); `full` adds the loudest
/// momentary and short-term values (Analyze program).
fn public(m: &Measurement, full: bool) -> Value {
    let mut v = json!({
        "integratedLufs": finite2(m.integrated),
        "loudnessRangeLu": finite2(m.range),
        "truePeakDbtp": finite2(m.true_peak),
    });
    if full {
        v["maxMomentaryLufs"] = finite2(m.max_momentary);
        v["maxShortTermLufs"] = finite2(m.max_short_term);
    }
    v
}

/// The reference's `report['audio']` for a finished program.
pub fn report_json(f: &Finish, opts: &ExportOptions) -> Value {
    let r = &f.report;
    let fin = |v: f64| if v.is_finite() { json!((v * 1000.0).round() / 1000.0) } else { Value::Null };
    let mut out = json!({
        "input": public(&r.input, false),
        "output": public(&r.output, false),
        "gainDb": fin(f.gain_db),
        "layout": opts.delivery.name(),
        "channels": match opts.delivery { Delivery::Surround51 => 6, Delivery::Mono => 1, _ => 2 },
        "container": "wav",
        "limiter": opts.ceiling.map(|c| json!({
            "ceilingDbtp": c,
            "acted": r.limiter_acted,
            "regions": r.limiter_regions,
            "maxReductionDb": (r.max_reduction_db * 100.0).round() / 100.0,
        })),
    });
    // The keys the reference's export dialog has always shown.
    out["ceilingDb"] = json!(opts.ceiling);
    out["decodedTruePeakDb"] = finite2(r.output.true_peak);
    out["loudnessLufs"] = finite2(r.output.integrated);
    if let Some(n) = opts.normalization {
        out["normalization"] = json!({
            "targetLufs": n.target,
            "mode": if n.limit { "limit" } else { "linear" },
            "reached": r.reached,
            "shortfallLu": r.shortfall_lu.map(|s| (s * 100.0).round() / 100.0),
        });
        if let Some(note) = &r.note {
            out["normalization"]["note"] = json!(note);
        }
    }
    out
}

/// Writes `source` (from its start) to a WAV. The file is written beside `path` and renamed
/// over it when complete, so a source being read is never truncated by its own output. A file it
/// replaces keeps its permissions, while this is written too (with the `media` feature).
pub fn write_wav(source: &mut dyn Program, path: &Path, format: SampleFormat) -> Result<u64, Error> {
    write_wav_checked(source, path, format, &mut |_| Ok(()))
}

/// As `write_wav`, but `check` looks at the finished partial file first. When it refuses, the
/// partial file is removed and the file at `path` (a previous export) is left as it was.
pub fn write_wav_checked(
    source: &mut dyn Program,
    path: &Path,
    format: SampleFormat,
    check: &mut dyn FnMut(&Path) -> Result<(), Error>,
) -> Result<u64, Error> {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    // (Two exports to one name at a time each write a file of their own.)
    static WRITES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nth = WRITES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let partial = path.with_file_name(format!(".{name}.{}.{nth}.partial", std::process::id()));
    #[cfg(feature = "media")]
    {
        let _ = std::fs::remove_file(&partial);
        splice_media::place::create(&partial, path)?;
    }
    #[cfg(feature = "media")]
    use splice_media::place::replace;
    #[cfg(not(feature = "media"))]
    use std::fs::rename as replace;
    let result = write_wav_to(source, &partial, format).and_then(|frames| check(&partial).map(|()| frames));
    match result {
        Ok(frames) => match replace(&partial, path) {
            Ok(()) => Ok(frames),
            Err(e) => {
                let _ = std::fs::remove_file(&partial);
                Err(e.into())
            }
        },
        Err(e) => {
            let _ = std::fs::remove_file(&partial);
            Err(e)
        }
    }
}

/// The ceiling the limiter aims at for a sample format: a hair under the promised one for the
/// whole-number formats, so rounding the samples cannot carry a peak that just fitted over it.
fn aimed_ceiling(ceiling: Option<f64>, format: SampleFormat) -> Option<f64> {
    let hair = match format {
        SampleFormat::Float32 => 0.0,
        SampleFormat::Pcm24 => 0.001,
        SampleFormat::Pcm16 => 0.01,
    };
    ceiling.map(|c| c - hair)
}

fn write_wav_to(source: &mut dyn Program, path: &Path, format: SampleFormat) -> Result<u64, Error> {
    source.rewind()?;
    let ch = source.channels();
    let mut w = WavWriter::create(path, source.rate(), ch, format)?;
    let mut buf = vec![vec![0f32; 8192]; ch];
    loop {
        let n = source.read(&mut buf)?;
        if n == 0 {
            break;
        }
        w.write_planar(&buf, n)?;
    }
    w.finish()
}

fn mix_source(
    project: &Project,
    provider: &Arc<dyn SourceProvider>,
    opts: &ExportOptions,
    tracks: Option<BTreeSet<TrackKey>>,
    master: Master,
) -> Result<MixSource, Error> {
    let full = Plan::new(project, &PlanOptions::default())?;
    let (start, end) = export_span(&full, opts.rate, opts.range)?;
    let plan = if tracks.is_some() { Plan::new(project, &PlanOptions { tracks })? } else { full };
    let preroll = (plan.preroll(opts.preroll_seconds) * opts.rate as f64) as usize;
    let mixer = Mixer::new(Arc::new(plan), provider.clone(), opts.delivery.mixer(opts.rate, master, preroll));
    Ok(MixSource::new(mixer, start, end).with_pull(opts.pull_frames))
}

/// The stereo mix of `range` (`None`: the whole timeline), the master bus included, before any
/// normalization and limiting: to be measured.
pub fn mixed(
    project: &Project,
    provider: &Arc<dyn SourceProvider>,
    range: Option<(Time, Time)>,
) -> Result<MixSource, Error> {
    mix_source(project, provider, &ExportOptions { range, ..Default::default() }, None, Master::Full)
}

/// What an export did.
pub struct Exported {
    pub frames: u64,
    pub finish: Finish,
    /// `report['audio']`.
    pub report: Value,
    pub warnings: Vec<String>,
}

/// Renders the finished program (normalized and limited as asked) to a WAV.
pub fn export_wav(
    project: &Project,
    provider: Arc<dyn SourceProvider>,
    opts: &ExportOptions,
    path: &Path,
) -> Result<Exported, Error> {
    let mut mix = mix_source(project, &provider, opts, None, Master::Full)?;
    let finish = loudness::finish(&mut mix, aimed_ceiling(opts.ceiling, opts.format), opts.normalization)?;
    let mut finish = finish;
    let mut warnings = mix.mixer().warnings.clone();
    // The report describes the file as delivered: measured from the samples written, after
    // every gain stage and the sample format's rounding. A file over its ceiling is not
    // delivered, and it is judged before it replaces anything: a previous file stays.
    let mut delivered = None;
    let frames = write_wav_checked(
        &mut loudness::Finished::new(&mut mix, finish.runs.clone(), finish.gain_db),
        path,
        opts.format,
        &mut |written| {
            let measured = loudness::measure(&mut crate::wav::WavReader::open(written)?, 0.0)?;
            if let Some(c) = opts.ceiling
                && measured.true_peak.is_finite()
                && measured.true_peak > c
            {
                return Err(Error::Invalid(format!(
                    "The delivered file measured {:.2} dBTP, over its {c} dBTP ceiling; it was not saved",
                    measured.true_peak
                )));
            }
            delivered = Some(measured);
            Ok(())
        },
    )?;
    let delivered = delivered.expect("the check ran before the file was placed");
    finish.report.delivered(opts.normalization, &delivered);
    let mut report = report_json(&finish, opts);
    let (largest, reads) = mix.reads();
    report["reads"] = json!({"pullFrames": opts.pull_frames, "largestRead": largest, "count": reads});
    warnings.extend(mix.mixer().plan().notes.iter().cloned());
    report["warnings"] = json!(&warnings);
    Ok(Exported { frames, finish, report, warnings })
}

/// Analyze program (the reference's `loudness` delivery): the mix, master bus included, before
/// normalization and limiting, measured to BS.1770 / EBU R128.
pub fn analyze(project: &Project, provider: Arc<dyn SourceProvider>, opts: &ExportOptions) -> Result<Value, Error> {
    let mut mix = mix_source(project, &provider, opts, None, Master::Full)?;
    let measured = loudness::measure(&mut mix, 0.0)?;
    let (start, end) = (mix.start, mix.end);
    let round6 = |v: f64| (v * 1e6).round() / 1e6;
    Ok(json!({
        "container": "analysis",
        "layout": opts.delivery.name(),
        "seconds": round6((end - start) as f64 / opts.rate as f64),
        "startSeconds": round6(start as f64 / opts.rate as f64),
        "program": public(&measured, true),
    }))
}

/// The stems of a project: tracks grouped by `trackMix[n].stem` (default `Other`), in order of
/// their first track.
pub fn stem_groups(plan: &Plan) -> Vec<(String, Vec<TrackKey>)> {
    let mut groups: Vec<(String, Vec<TrackKey>)> = Vec::new();
    let mut keys: Vec<TrackKey> = plan.events.iter().map(|e| e.track).collect::<BTreeSet<_>>().into_iter().collect();
    keys.sort_by_key(|k| (k.unsigned_abs(), *k));
    for key in keys {
        let name = plan.tracks.get(&key).map(|t| t.stem.clone()).filter(|s| !s.is_empty()).unwrap_or("Other".into());
        match groups.iter_mut().find(|(n, _)| *n == name) {
            Some((_, v)) => v.push(key),
            None => groups.push((name, vec![key])),
        }
    }
    groups
}

/// A file name from a stem name: anything but `[A-Za-z0-9_-]` becomes `_`.
pub fn safe_name(name: &str) -> String {
    name.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' }).collect()
}

/// Stems (pre-master-dynamics, with master EQ and the program's gain), optional track
/// isolations (no master processing), the finished mix and `report.json`, into `dir`:
/// `mix.wav`, `stem-NN-<name>.wav`, `iso-<A1|V1>.wav`.
pub fn export_stems(
    project: &Project,
    provider: Arc<dyn SourceProvider>,
    opts: &ExportOptions,
    dir: &Path,
    isos: bool,
) -> Result<Value, Error> {
    std::fs::create_dir_all(dir)?;
    let mixed = export_wav(project, provider.clone(), opts, &dir.join("mix.wav"))?;
    let plan = Plan::new(project, &PlanOptions::default())?;
    let groups = stem_groups(&plan);
    let gain = mixed.finish.gain_db;
    let mut stems = Vec::new();
    for (i, (name, keys)) in groups.iter().enumerate() {
        let file = format!("stem-{:02}-{}.wav", i + 1, safe_name(name));
        let mut src = mix_source(project, &provider, opts, Some(keys.iter().copied().collect()), Master::EqOnly)?;
        write_wav(&mut loudness::Finished::new(&mut src, Vec::new(), gain), &dir.join(&file), SampleFormat::Float32)?;
        stems.push(
            json!({"name": name, "file": file, "tracks": keys.iter().map(|k| track_label(*k)).collect::<Vec<_>>()}),
        );
    }
    let mut iso_files = Vec::new();
    if isos {
        let mut keys: Vec<TrackKey> = groups.iter().flat_map(|(_, k)| k.iter().copied()).collect();
        keys.sort_by_key(|k| (k.unsigned_abs(), *k));
        for key in keys {
            let file = format!("iso-{}.wav", track_label(key));
            let mut src = mix_source(project, &provider, opts, Some([key].into_iter().collect()), Master::Off)?;
            write_wav(&mut src, &dir.join(&file), SampleFormat::Float32)?;
            iso_files.push(json!({"track": track_label(key), "file": file}));
        }
    }
    let master = match (&plan.master_fx.comp, &plan.master_fx.limiter) {
        (Some(_), _) => Some("the master compressor"),
        (None, Some(_)) => Some("the master limiter"),
        _ => None,
    };
    let sums = master.is_none() && !mixed.finish.report.limiter_acted;
    let mut report = mixed.report.clone();
    report["stems"] = json!(stems);
    report["isos"] = json!(iso_files);
    report["stemsSumToMix"] = json!(sums);
    if !sums {
        let why = master.unwrap_or("the true-peak limiter");
        report["stemsNote"] =
            json!(format!("The stems are taken before {why}, so they do not sum exactly to the finished mix."));
    }
    std::fs::write(
        dir.join("report.json"),
        serde_json::to_vec_pretty(&report).map_err(|e| Error::Invalid(e.to_string()))?,
    )?;
    Ok(report)
}
