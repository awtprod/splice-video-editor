//! Program loudness (`audio_loudness.py`): ITU-R BS.1770-4 / EBU R128 measurement, two-pass
//! normalization to a target and the true-peak limiter.
//!
//! Loudness is the `ebur128` crate (a port of libebur128): K-weighting, gated integrated
//! loudness, loudness range (EBU Tech 3342), momentary and short-term loudness (the loudest
//! value at every 100 ms step, as FFmpeg's `ebur128` frame log gives them). The true peak is
//! [`crate::dsp::truepeak`] (4× oversampled), the same detector the limiter uses. Mono programs
//! are measured as dual mono, which equals the reference's upmix of a mono program to stereo
//! before measuring.
//!
//! The limiter is the reference's algorithm: peaks on the 4× oversampled program, one value per
//! 0.25 ms window over a threshold just under the ceiling, turned into a gain envelope (held one
//! window either side, lookahead minimum and 1.5 ms attack average, 60 ms exponential release)
//! that multiplies the program at its own rate. Where the envelope is 1 the samples are
//! multiplied by exactly 1.0, so material the limiter does not touch passes bit for bit. The
//! finished program is measured again and the envelope rebuilt with more margin while its true
//! peak is still over the ceiling.
//!
//! The program is pulled several times (measure, find peaks, apply and measure). Anything that
//! can restart from its beginning is a [`Program`]: a rendered mix restarts by seeking.

use ebur128::{Channel, EbuR128, Mode};

use crate::Error;

/// Envelope resolution: one gain per `WINDOW` program samples (0.25 ms at 48 kHz).
pub const WINDOW: usize = 12;
/// The ramp before a peak, in windows (1.5 ms).
pub const ATTACK_WINDOWS: usize = 6;
/// Exponential recovery time constant.
pub const RELEASE_SECONDS: f64 = 0.06;
pub const LIMITER_ATTEMPTS: usize = 4;
/// The limiter starts this far under the ceiling.
pub const LIMITER_MARGIN_DB: f64 = 0.05;
pub const NORMALIZE_ATTEMPTS: usize = 3;
pub const NORMALIZE_TOLERANCE_LU: f64 = 0.1;
/// Targets the export dialog offers (LUFS).
pub const TARGETS: [(&str, f64); 5] =
    [("streaming", -14.0), ("podcast", -16.0), ("ebu-r128", -23.0), ("atsc-a85", -24.0), ("cinema-dialogue", -27.0)];
pub const TARGET_RANGE: (f64, f64) = (-36.0, -8.0);

/// Frames pulled per read while measuring.
const BLOCK: usize = 4800;

/// A program that can be read from its start more than once: planar `f32`.
pub trait Program {
    fn channels(&self) -> usize;
    fn rate(&self) -> u32;
    /// Total frames.
    fn frames(&self) -> u64;
    /// Back to frame 0.
    fn rewind(&mut self) -> Result<(), Error>;
    /// Fills up to `out[c].len()` frames per channel; returns frames written (0 at the end).
    fn read(&mut self, out: &mut [Vec<f32>]) -> Result<usize, Error>;
    /// Which speaker each channel is (an FFmpeg channel mask), when known. Loudness weights
    /// channels by it (LFE excluded); `None` uses FFmpeg's default layout for the count.
    fn speakers(&self) -> Option<u64> {
        None
    }
}

/// An in-memory program (tests, short ranges).
pub struct Buffer {
    pub rate: u32,
    /// Planar samples, all the same length.
    pub data: Vec<Vec<f32>>,
    at: usize,
}

impl Buffer {
    pub fn new(rate: u32, data: Vec<Vec<f32>>) -> Buffer {
        Buffer { rate, data, at: 0 }
    }
}

impl Program for Buffer {
    fn channels(&self) -> usize {
        self.data.len()
    }
    fn rate(&self) -> u32 {
        self.rate
    }
    fn frames(&self) -> u64 {
        self.data.first().map_or(0, |c| c.len() as u64)
    }
    fn rewind(&mut self) -> Result<(), Error> {
        self.at = 0;
        Ok(())
    }
    fn read(&mut self, out: &mut [Vec<f32>]) -> Result<usize, Error> {
        let len = self.frames() as usize;
        let n = out.first().map_or(0, |o| o.len()).min(len - self.at);
        for (o, d) in out.iter_mut().zip(&self.data) {
            o[..n].copy_from_slice(&d[self.at..self.at + n]);
        }
        self.at += n;
        Ok(n)
    }
}

/// BS.1770 measurements. `-inf` means silence (below the gate, or no signal).
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Measurement {
    /// Integrated loudness, LUFS (`-inf` at or below -70).
    pub integrated: f64,
    /// Loudness range, LU (≥ 0).
    pub range: f64,
    /// True peak, dBTP (4× oversampled).
    pub true_peak: f64,
    /// Sample peak, dBFS.
    pub sample_peak: f64,
    /// Loudest momentary (400 ms) value at a 100 ms step, LUFS.
    pub max_momentary: f64,
    /// Loudest short-term (3 s) value at a 100 ms step, LUFS.
    pub max_short_term: f64,
}

fn db(v: f64) -> f64 {
    if v > 0.0 { 20.0 * v.log10() } else { f64::NEG_INFINITY }
}

fn finite_or_ninf(v: f64) -> f64 {
    if v.is_finite() { v } else { f64::NEG_INFINITY }
}

/// How a one-channel program is weighted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MonoWeighting {
    /// One channel, weight 1 (BS.1770; what FFmpeg's `ebur128` and the reference measure).
    #[default]
    Mono,
    /// The channel counted twice, as when the mono signal plays on both sides of a stereo
    /// system (+3.01 LU). Only when asked for.
    DualMono,
}

/// BS.1770 channel roles for a program's speakers: front and centre speakers weight 1,
/// surrounds (back, side, back centre) 1.41, LFE is not measured. `speakers`: an FFmpeg mask,
/// or `None` for FFmpeg's default layout of the count. Speakers BS.1770 gives no weight for
/// here (top, wide, ...) are refused rather than guessed.
pub fn channel_roles(channels: usize, speakers: Option<u64>) -> Result<Vec<Channel>, Error> {
    use crate::layout::{SourceLayout, speaker::*};
    let mask = match speakers.filter(|m| m.count_ones() as usize == channels) {
        Some(m) => m,
        None => SourceLayout::ffmpeg_default(channels).map(|l| l.mask).ok_or_else(|| {
            Error::Invalid(format!("Cannot measure loudness: {channels} channels whose speakers are not known"))
        })?,
    };
    let mut roles = Vec::with_capacity(channels);
    for bit in (0..64).map(|b| 1u64 << b).filter(|b| mask & b != 0) {
        roles.push(match bit {
            FL => Channel::Left,
            FR => Channel::Right,
            FC | FLC | FRC => Channel::Center,
            LFE => Channel::Unused,
            BL | SL => Channel::LeftSurround,
            BR | SR | BC => Channel::RightSurround,
            _ => {
                return Err(Error::Invalid(format!(
                    "Cannot measure loudness: speaker 0x{bit:x} has no BS.1770 weight here"
                )));
            }
        });
    }
    Ok(roles)
}

fn ebur(channels: usize, rate: u32, mode: Mode, mono: MonoWeighting, speakers: Option<u64>) -> Result<EbuR128, Error> {
    let err = |e| Error::Invalid(format!("loudness meter: {e:?}"));
    let mut m = EbuR128::new(channels as u32, rate, mode).map_err(err)?;
    if channels == 1 {
        let channel = match mono {
            MonoWeighting::Mono => Channel::Center,
            MonoWeighting::DualMono => Channel::DualMono,
        };
        m.set_channel(0, channel).map_err(err)?;
    } else {
        m.set_channel_map(&channel_roles(channels, speakers)?).map_err(err)?;
    }
    Ok(m)
}

/// A streaming BS.1770 meter: feed blocks, read a [`Measurement`] at any point.
pub struct Meter {
    m: EbuR128,
    tp: crate::dsp::truepeak::TruePeak,
    rate: u32,
    /// Frames into the current 100 ms step.
    step_at: usize,
    step: usize,
    elapsed: u64,
    max_momentary: f64,
    max_short: f64,
}

impl Meter {
    /// A meter for `channels` in FFmpeg's default layout for the count.
    pub fn new(channels: usize, rate: u32) -> Result<Meter, Error> {
        Meter::with_layout(channels, rate, None, MonoWeighting::Mono)
    }

    /// A meter that weights a one-channel program as `mono` says.
    pub fn with_weighting(channels: usize, rate: u32, mono: MonoWeighting) -> Result<Meter, Error> {
        Meter::with_layout(channels, rate, None, mono)
    }

    /// A meter for channels that are the speakers of `speakers` (an FFmpeg mask; LFE is not
    /// measured, though it counts toward the true peak).
    pub fn with_layout(channels: usize, rate: u32, speakers: Option<u64>, mono: MonoWeighting) -> Result<Meter, Error> {
        let m = ebur(channels, rate, Mode::I | Mode::LRA | Mode::M | Mode::S | Mode::SAMPLE_PEAK, mono, speakers)?;
        Ok(Meter {
            m,
            tp: crate::dsp::truepeak::TruePeak::new(channels),
            rate,
            step_at: 0,
            step: (rate as usize).div_ceil(10).max(1),
            elapsed: 0,
            max_momentary: f64::NEG_INFINITY,
            max_short: f64::NEG_INFINITY,
        })
    }

    /// Adds `frames` frames of planar `channels`.
    pub fn add(&mut self, channels: &[&[f32]], frames: usize) -> Result<(), Error> {
        self.tp.add(channels, frames, |_, _| {});
        let mut at = 0;
        while at < frames {
            let n = (frames - at).min(self.step - self.step_at);
            let slices: Vec<&[f32]> = channels.iter().map(|c| &c[at..at + n]).collect();
            self.m.add_frames_planar_f32(&slices).map_err(|e| Error::Invalid(format!("loudness meter: {e:?}")))?;
            at += n;
            self.step_at += n;
            self.elapsed += n as u64;
            if self.step_at == self.step {
                self.step_at = 0;
                // The 400 ms and 3 s windows count only once they are full, as FFmpeg's log.
                if self.elapsed >= (self.rate as u64 * 4).div_ceil(10)
                    && let Ok(v) = self.m.loudness_momentary()
                {
                    self.max_momentary = self.max_momentary.max(finite_or_ninf(v));
                }
                if self.elapsed >= self.rate as u64 * 3
                    && let Ok(v) = self.m.loudness_shortterm()
                {
                    self.max_short = self.max_short.max(finite_or_ninf(v));
                }
            }
        }
        Ok(())
    }

    /// The loudness of the last 400 ms and of the last 3 s, LUFS (`-inf` until the window has
    /// filled, and for silence).
    pub fn now(&self) -> (f64, f64) {
        let after = |seconds: f64, v: Result<f64, ebur128::Error>| {
            if self.elapsed as f64 >= self.rate as f64 * seconds {
                v.map_or(f64::NEG_INFINITY, finite_or_ninf)
            } else {
                f64::NEG_INFINITY
            }
        };
        (after(0.4, self.m.loudness_momentary()), after(3.0, self.m.loudness_shortterm()))
    }

    /// What is added next does not follow what was added last: `silence` lies before it (a
    /// programme's start), or sound that was not heard ([`crate::dsp::truepeak::TruePeak::resume`]).
    pub fn resume(&mut self, silence: bool) {
        self.tp.resume(silence);
    }

    /// Seconds measured.
    pub fn seconds(&self) -> f64 {
        self.elapsed as f64 / self.rate as f64
    }

    /// The measurements of a whole programme. The true peak includes the oversampled points after
    /// the last sample (as if silence followed): a peak on the final sample counts.
    pub fn measurement(&self) -> Measurement {
        let mut tp = self.tp.clone();
        tp.flush(|_, _| {});
        self.measured(&tp)
    }

    /// The measurements of a programme that goes on past what was added (it is playing, or was
    /// stopped): the oversampled points beside its last samples are not known yet and wait.
    pub fn so_far(&self) -> Measurement {
        self.measured(&self.tp)
    }

    fn measured(&self, tp: &crate::dsp::truepeak::TruePeak) -> Measurement {
        let channels = self.m.channels();
        let peak = |f: &dyn Fn(u32) -> f64| (0..channels).map(f).fold(0.0f64, f64::max);
        let sample_peak = peak(&|c| self.m.sample_peak(c).unwrap_or(0.0));
        let integrated = self.m.loudness_global().map(finite_or_ninf).unwrap_or(f64::NEG_INFINITY);
        Measurement {
            integrated: if integrated > -70.0 { integrated } else { f64::NEG_INFINITY },
            range: self.m.loudness_range().ok().filter(|v| v.is_finite()).unwrap_or(0.0).max(0.0),
            true_peak: db((tp.max_peak() as f64).max(sample_peak)),
            sample_peak: db(sample_peak),
            max_momentary: self.max_momentary,
            max_short_term: self.max_short,
        }
    }
}

/// Measures a whole program from its start, with `gain_db` applied first.
pub fn measure(program: &mut dyn Program, gain_db: f64) -> Result<Measurement, Error> {
    program.rewind()?;
    let ch = program.channels();
    let mut meter = Meter::with_layout(ch, program.rate(), program.speakers(), MonoWeighting::Mono)?;
    let mut buf = vec![vec![0f32; BLOCK]; ch];
    let gain = if gain_db != 0.0 { 10f64.powf(gain_db / 20.0) } else { 1.0 };
    loop {
        let n = program.read(&mut buf)?;
        if n == 0 {
            break;
        }
        if gain != 1.0 {
            for c in buf.iter_mut() {
                for x in &mut c[..n] {
                    *x = (*x as f64 * gain) as f32;
                }
            }
        }
        let slices: Vec<&[f32]> = buf.iter().map(|c| &c[..n]).collect();
        meter.add(&slices, n)?;
    }
    Ok(meter.measurement())
}

/// How to normalize: a target in LUFS and whether the limiter may reach it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Normalization {
    pub target: f64,
    /// `false`: gain only, stopping at the ceiling (`linear`). `true`: gain then limiting (`limit`).
    pub limit: bool,
}

impl Normalization {
    /// `normalization_options`: a preset name or a number of LUFS, and `linear` or `limit`.
    pub fn parse(target: &serde_json::Value, mode: Option<&str>) -> Result<Option<Normalization>, Error> {
        let target = match target {
            serde_json::Value::Null | serde_json::Value::Bool(false) => return Ok(None),
            serde_json::Value::String(s) if s == "off" => return Ok(None),
            serde_json::Value::String(s) => match TARGETS.iter().find(|(n, _)| n == s) {
                Some((_, v)) => *v,
                None => {
                    let names: Vec<&str> = TARGETS.iter().map(|(n, _)| *n).collect();
                    return Err(Error::Invalid(format!(
                        "Invalid loudness target: use {} or a number of LUFS",
                        names.join(", ")
                    )));
                }
            },
            serde_json::Value::Number(n) => n.as_f64().unwrap_or(f64::NAN),
            _ => f64::NAN,
        };
        if !(target.is_finite() && TARGET_RANGE.0 <= target && target <= TARGET_RANGE.1) {
            return Err(Error::Invalid("Invalid loudness target (LUFS): use a number from -36 to -8".into()));
        }
        let limit = match mode.unwrap_or("linear") {
            "linear" => false,
            "limit" => true,
            _ => {
                return Err(Error::Invalid(
                    "Invalid normalization mode: use linear (gain only) or limit (gain, then true-peak limiting)"
                        .into(),
                ));
            }
        };
        Ok(Some(Normalization { target, limit }))
    }
}

/// One run of limiter gains: window `first` onwards; windows outside every run have gain 1.
#[derive(Debug, Clone, PartialEq)]
pub struct Run {
    pub first: usize,
    pub gains: Vec<f64>,
}

/// `{window: oversampled peak}` for every window whose 4× peak exceeds `threshold` (the same
/// detector as the measurement's true peak).
pub fn over_windows(
    program: &mut dyn Program,
    gain_db: f64,
    threshold: f64,
) -> Result<std::collections::BTreeMap<usize, f64>, Error> {
    program.rewind()?;
    let ch = program.channels();
    let mut tp = crate::dsp::truepeak::TruePeak::new(ch);
    let gain = if gain_db != 0.0 { 10f64.powf(gain_db / 20.0) } else { 1.0 };
    let mut buf = vec![vec![0f32; BLOCK]; ch];
    let mut over = std::collections::BTreeMap::new();
    let total = program.frames() as i64;
    let mut note = |position: i64, peak: f32| {
        if position >= 0 && position < total && peak as f64 > threshold {
            let w = position as usize / WINDOW;
            let e = over.entry(w).or_insert(0.0f64);
            *e = e.max(peak as f64);
        }
    };
    loop {
        let n = program.read(&mut buf)?;
        if n == 0 {
            break;
        }
        if gain != 1.0 {
            for c in buf.iter_mut() {
                for x in &mut c[..n] {
                    *x = (*x as f64 * gain) as f32;
                }
            }
        }
        let slices: Vec<&[f32]> = buf.iter().map(|c| &c[..n]).collect();
        tp.add(&slices, n, &mut note);
    }
    tp.flush(&mut note);
    Ok(over)
}

/// `_envelope`: the gain per window (sparse runs) that keeps every window's peak at `target`.
pub fn envelope(over: &std::collections::BTreeMap<usize, f64>, target: f64, rate: u32) -> Vec<Run> {
    if over.is_empty() {
        return Vec::new();
    }
    let rate = rate as f64;
    let release = 1.0 - (-(WINDOW as f64) / (RELEASE_SECONDS * rate)).exp();
    let tail = (17.0 * RELEASE_SECONDS * rate / WINDOW as f64).ceil() as usize;
    let keys: Vec<usize> = over.keys().copied().collect();
    let mut runs = Vec::new();
    let (mut begin, mut end) = (keys[0], keys[0]);
    for &key in &keys[1..] {
        if key <= end + tail + ATTACK_WINDOWS + 2 {
            end = key;
        } else {
            runs.push((begin, end));
            begin = key;
            end = key;
        }
    }
    runs.push((begin, end));
    let mut result = Vec::new();
    let span = ATTACK_WINDOWS + 1;
    for (begin, end) in runs {
        let first = begin.saturating_sub(ATTACK_WINDOWS + 1);
        let last = end + tail + 1;
        let size = last - first + 1;
        let mut required = vec![1.0f64; size];
        for key in begin..=end {
            if let Some(&peak) = over.get(&key)
                && peak != 0.0
            {
                let need = target / peak;
                for neighbour in [key as i64 - 1, key as i64, key as i64 + 1] {
                    let index = neighbour - first as i64;
                    if index >= 0 && (index as usize) < size && need < required[index as usize] {
                        required[index as usize] = need;
                    }
                }
            }
        }
        let ahead: Vec<f64> = (0..size)
            .map(|i| required[i..(i + span).min(size)].iter().copied().fold(f64::INFINITY, f64::min))
            .collect();
        let mut gains = Vec::with_capacity(size);
        let mut total = 0.0;
        let mut history = std::collections::VecDeque::with_capacity(span + 1);
        for &value in &ahead {
            history.push_back(value);
            total += value;
            if history.len() > span {
                total -= history.pop_front().unwrap_or(0.0);
            }
            gains.push(if history.len() == span { value.min(total / span as f64) } else { value });
        }
        let mut current = 1.0f64;
        for g in gains.iter_mut() {
            current = g.min(current + (1.0 - current) * release);
            *g = current;
        }
        while gains.last().is_some_and(|g| *g >= 1.0 - 1e-7) {
            gains.pop();
        }
        if !gains.is_empty() {
            result.push(Run { first, gains });
        }
    }
    result
}

/// The program with a gain and a limiter envelope applied (`_envelope_bytes` × `amultiply`):
/// each sample times the `f32` gain, as the reference multiplies two float streams.
pub struct Finished<'a> {
    inner: &'a mut dyn Program,
    runs: Vec<Run>,
    gain: f64,
    pos: u64,
}

impl<'a> Finished<'a> {
    pub fn new(inner: &'a mut dyn Program, runs: Vec<Run>, gain_db: f64) -> Finished<'a> {
        let gain = if gain_db != 0.0 { 10f64.powf(gain_db / 20.0) } else { 1.0 };
        Finished { inner, runs, gain, pos: 0 }
    }

    /// The gain for program sample `n` (as `f32`, as the reference's gain stream).
    fn gain_at(&self, n: u64) -> f32 {
        finished_gain(&self.runs, self.gain, n)
    }
}

/// The gain [`Finished`] applies to program sample `n`: the linear `gain` (from `gain_db`)
/// times the limiter envelope `runs`, as `f32`. For a caller that owns its program (an
/// encoder's sound source) and applies the finish itself.
pub fn finished_gain(runs: &[Run], gain: f64, n: u64) -> f32 {
    let w = (n / WINDOW as u64) as usize;
    let k = (n % WINDOW as u64) as f64;
    // Runs are few and sorted; a linear scan is fine.
    for run in runs {
        if w >= run.first && w < run.first + run.gains.len() {
            let i = w - run.first;
            let value = run.gains[i];
            let following = run.gains.get(i + 1).copied().unwrap_or(1.0);
            let step = (following - value) / WINDOW as f64;
            return (gain * (value + step * k)) as f32;
        }
    }
    gain as f32
}

impl Program for Finished<'_> {
    fn channels(&self) -> usize {
        self.inner.channels()
    }
    fn rate(&self) -> u32 {
        self.inner.rate()
    }
    fn frames(&self) -> u64 {
        self.inner.frames()
    }
    fn speakers(&self) -> Option<u64> {
        self.inner.speakers()
    }
    fn rewind(&mut self) -> Result<(), Error> {
        self.pos = 0;
        self.inner.rewind()
    }
    fn read(&mut self, out: &mut [Vec<f32>]) -> Result<usize, Error> {
        let n = self.inner.read(out)?;
        let unity = self.runs.is_empty() && self.gain == 1.0;
        if !unity {
            for i in 0..n {
                let g = self.gain_at(self.pos + i as u64);
                for c in out.iter_mut() {
                    c[i] *= g;
                }
            }
        }
        self.pos += n as u64;
        Ok(n)
    }
}

/// What `finish` did, in the reference report's terms.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FinishReport {
    pub input: Measurement,
    pub output: Measurement,
    /// Gain applied before the limiter, dB.
    pub gain_db: f64,
    pub limiter_acted: bool,
    pub limiter_regions: usize,
    pub max_reduction_db: f64,
    /// Normalization asked for and whether it landed within 0.2 LU.
    pub target_lufs: Option<f64>,
    pub reached: Option<bool>,
    pub shortfall_lu: Option<f64>,
    pub note: Option<String>,
}

/// The finishing decision: the gain and limiter runs to apply to the program (`finish`).
#[derive(Debug, Clone, PartialEq)]
pub struct Finish {
    pub gain_db: f64,
    pub runs: Vec<Run>,
    pub report: FinishReport,
}

impl Finish {
    /// Nothing to do: the program passes bit for bit.
    pub fn is_identity(&self) -> bool {
        self.runs.is_empty() && self.gain_db.abs() < 1e-9
    }
}

/// Measures `program`, then works out the normalization gain and limiter envelope that put it at
/// `normalization`'s target under `ceiling` (dBTP), verifying each attempt by measuring the
/// finished program. Wrap the program in [`Finished`] with the result to deliver it.
pub fn finish(
    program: &mut dyn Program,
    ceiling: Option<f64>,
    normalization: Option<Normalization>,
) -> Result<Finish, Error> {
    let input = measure(program, 0.0)?;
    let mut report = FinishReport {
        input,
        output: input,
        gain_db: 0.0,
        limiter_acted: false,
        limiter_regions: 0,
        max_reduction_db: 0.0,
        target_lufs: normalization.map(|n| n.target),
        reached: None,
        shortfall_lu: None,
        note: None,
    };
    let mut normalization = normalization;
    let mut gain = 0.0;
    if let Some(n) = normalization {
        if !input.integrated.is_finite() {
            report.reached = Some(false);
            report.note = Some("The program is silent (below the -70 LUFS gate); no gain applied.".into());
            normalization = None;
        } else {
            gain = n.target - input.integrated;
            if !n.limit
                && let Some(c) = ceiling
                && input.true_peak.is_finite()
                && input.true_peak + gain > c - LIMITER_MARGIN_DB
            {
                // Linear mode never changes dynamics: stop where the peak meets the ceiling.
                gain = c - LIMITER_MARGIN_DB - input.true_peak;
            }
        }
    }
    let peak_after_gain = input.true_peak + gain;
    let needs_limit = ceiling.is_some_and(|c| peak_after_gain.is_finite() && peak_after_gain > c);
    if !needs_limit && gain.abs() < 1e-9 {
        close_normalization(&mut report, normalization, &input);
        return Ok(Finish { gain_db: 0.0, runs: Vec::new(), report });
    }
    // Each attempt fixes a gain, builds the limiter envelope for it and measures the result.
    // Only an attempt whose measured output is under the ceiling is kept, and the gain,
    // envelope and measurement returned are always that one attempt's: a gain is never
    // returned that was not measured with its own envelope.
    let mut margin = LIMITER_MARGIN_DB;
    let mut verified: Option<(f64, Vec<Run>, Measurement)> = None;
    let attempts = if normalization.is_some_and(|n| n.limit) { NORMALIZE_ATTEMPTS } else { 1 };
    for attempt in 0..attempts {
        let mut held = None;
        for retry in 0..LIMITER_ATTEMPTS {
            let mut runs = Vec::new();
            let peak = input.true_peak + gain;
            if let Some(c) = ceiling
                && (retry > 0 || (peak.is_finite() && peak > c - margin))
            {
                let threshold = 10f64.powf((c - margin) / 20.0);
                let over = over_windows(program, gain, threshold)?;
                runs = envelope(&over, threshold, program.rate());
            }
            let output = measure(&mut Finished::new(program, runs.clone(), gain), 0.0)?;
            match ceiling {
                Some(c) if output.true_peak.is_finite() && output.true_peak > c => {
                    margin += output.true_peak - c + 0.05;
                }
                _ => {
                    held = Some((gain, runs, output));
                    break;
                }
            }
        }
        // The limiter could not hold this gain: keep the last attempt that it did hold.
        let Some(this) = held else { break };
        let integrated = this.2.integrated;
        verified = Some(this);
        let Some(n) = normalization.filter(|n| n.limit) else { break };
        if !integrated.is_finite() {
            break;
        }
        let miss = n.target - integrated;
        if miss.abs() <= NORMALIZE_TOLERANCE_LU || attempt + 1 == attempts {
            break;
        }
        gain += miss;
    }
    let Some((gain, runs, output)) = verified else {
        return Err(Error::Invalid(format!(
            "The true-peak limiter could not hold the program under the {} dBTP ceiling; nothing was delivered",
            ceiling.unwrap_or(0.0)
        )));
    };
    report.limiter_acted = !runs.is_empty();
    report.limiter_regions = runs.len();
    report.max_reduction_db =
        runs.iter().map(|r| 20.0 * r.gains.iter().copied().fold(f64::INFINITY, f64::min).log10()).fold(0.0, f64::min);
    report.gain_db = gain;
    report.output = output;
    close_normalization(&mut report, normalization, &output);
    Ok(Finish { gain_db: gain, runs, report })
}

impl FinishReport {
    /// Replaces the output measurement with one of the delivered file (the exact samples
    /// written) and recomputes whether the target was reached from it.
    pub fn delivered(&mut self, normalization: Option<Normalization>, measured: &Measurement) {
        if self.input.integrated.is_finite() {
            self.reached = None;
            self.shortfall_lu = None;
            self.note = None;
        }
        close_normalization(self, normalization, measured);
        if normalization.is_some_and(|n| n.limit) && self.reached == Some(false) {
            self.note = Some(format!(
                "The program cannot reach the target under the true-peak ceiling: it is {:.1} LU short after limiting.",
                self.shortfall_lu.unwrap_or(0.0).abs()
            ));
        }
    }
}

fn close_normalization(report: &mut FinishReport, normalization: Option<Normalization>, output: &Measurement) {
    report.output = *output;
    let Some(n) = normalization else { return };
    if report.reached.is_some() {
        return;
    }
    let shortfall = output.integrated.is_finite().then_some(n.target - output.integrated);
    let reached = shortfall.is_some_and(|s| s.abs() <= 0.2);
    report.reached = Some(reached);
    report.shortfall_lu = shortfall;
    if !reached && !n.limit {
        report.note = Some(format!(
            "Linear gain stopped at the true-peak ceiling, so the program is {:.1} LU short of the target. Choose the limiting mode to reach it.",
            shortfall.unwrap_or(0.0).abs()
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(rate: u32, seconds: f64, freq: f64, amp: f32, channels: usize) -> Buffer {
        let n = (rate as f64 * seconds) as usize;
        let c: Vec<f32> =
            (0..n).map(|i| amp * (2.0 * std::f64::consts::PI * freq * i as f64 / rate as f64).sin() as f32).collect();
        Buffer::new(rate, vec![c; channels])
    }

    #[test]
    fn full_scale_1k_sine_reads_minus_3_lufs_per_channel_pair() {
        // EBU Tech 3341: a 1 kHz sine at -18 dBFS in both channels of stereo reads -18 LUFS... a
        // 0 dBFS sine in one channel reads -3.01 LUFS.
        let mut b = sine(48000, 10.0, 1000.0, 10f32.powf(-18.0 / 20.0), 2);
        let m = measure(&mut b, 0.0).unwrap();
        assert!((m.integrated + 18.0).abs() < 0.05, "{m:?}");
        assert!((m.true_peak + 18.0).abs() < 0.05, "{m:?}");
    }

    #[test]
    fn normalizes_to_target_and_limits_under_the_ceiling() {
        let mut b = sine(48000, 6.0, 997.0, 0.1, 2);
        for c in b.data.iter_mut() {
            for i in (0..c.len()).step_by(24000) {
                c[i] = 0.9; // clicks the gain pushes far over the ceiling
            }
        }
        let n = Normalization { target: -10.0, limit: true };
        let f = finish(&mut b, Some(-1.0), Some(n)).unwrap();
        assert!(f.report.limiter_acted);
        assert!(f.report.output.true_peak <= -1.0, "{:?}", f.report);
        assert!((f.report.output.integrated + 10.0).abs() <= 0.2, "{:?}", f.report);
    }

    #[test]
    fn mono_is_weighted_as_one_channel_unless_asked() {
        // A 1 kHz sine at -20 dBFS peak in one channel: -23.0 LUFS (BS.1770, as FFmpeg reads it).
        let mut b = sine(48000, 10.0, 1000.0, 0.1, 1);
        let m = measure(&mut b, 0.0).unwrap();
        assert!((m.integrated + 23.0).abs() < 0.05, "{m:?}");
        let mut meter = Meter::with_weighting(1, 48000, MonoWeighting::DualMono).unwrap();
        meter.add(&[&b.data[0]], b.data[0].len()).unwrap();
        assert!((meter.measurement().integrated + 20.0).abs() < 0.05);
    }

    #[test]
    fn limits_a_full_scale_last_sample() {
        // Silent but for a full-scale final frame; -6 dBTP ceiling.
        let mut data = vec![vec![0f32; 48000]; 2];
        data[0][47999] = 1.0;
        data[1][47999] = 1.0;
        let mut b = Buffer::new(48000, data);
        assert!(measure(&mut b, 0.0).unwrap().true_peak > -0.5);
        let f = finish(&mut b, Some(-6.0), None).unwrap();
        assert!(f.report.limiter_acted, "{:?}", f.report);
        assert!(f.report.output.true_peak <= -6.0, "{:?}", f.report);
        let mut out = Finished::new(&mut b, f.runs.clone(), f.gain_db);
        out.rewind().unwrap();
        let mut buf = vec![vec![0f32; 48000]; 2];
        let n = out.read(&mut buf).unwrap();
        assert_eq!(n, 48000);
        let ceiling = 10f32.powf(-6.0 / 20.0);
        for c in 0..2 {
            assert!(buf[c][47999].abs() <= ceiling, "last frame {}", buf[c][47999]);
        }
    }

    #[test]
    fn the_returned_gain_envelope_and_measurement_belong_together() {
        // A dynamic program: a tone with a louder second half and a click.
        let make = || {
            let n = 4 * 48000;
            let c: Vec<f32> = (0..n)
                .map(|i| {
                    let level = if i < n / 2 { 0.05 } else { 0.3 };
                    let click = if i == n / 3 { 0.9 } else { 0.0 };
                    level * (2.0 * std::f64::consts::PI * 440.0 * i as f64 / 48000.0).sin() as f32 + click
                })
                .collect();
            Buffer::new(48000, vec![c.clone(), c])
        };
        // Reachable and unreachable targets, ordinary and extreme ceilings, both modes.
        for (target, ceiling) in
            [(-8.0, -24.0), (-8.0, -1.0), (-14.0, -6.0), (-23.0, -1.0), (-36.0, -24.0), (-8.0, 0.0)]
        {
            for limit in [true, false] {
                let mut b = make();
                let n = Normalization { target, limit };
                let f = finish(&mut b, Some(ceiling), Some(n)).unwrap();
                // Measured again, independently, from the gain and envelope returned.
                let again = measure(&mut Finished::new(&mut b, f.runs.clone(), f.gain_db), 0.0).unwrap();
                let what = format!("target {target} ceiling {ceiling} limit {limit}: {:?}", f.report);
                assert!((again.true_peak - f.report.output.true_peak).abs() < 1e-9, "{what}");
                assert!((again.integrated - f.report.output.integrated).abs() < 1e-9, "{what}");
                assert!(again.true_peak <= ceiling, "{what}");
            }
        }
    }

    #[test]
    fn surround_and_lfe_are_weighted_by_speaker() {
        use crate::layout::speaker::*;
        assert_eq!(
            channel_roles(3, Some(FL | FR | LFE)).unwrap(),
            vec![Channel::Left, Channel::Right, Channel::Unused]
        );
        assert_eq!(channel_roles(3, None).unwrap()[2], Channel::Unused, "FFmpeg reads 3 channels as 2.1");
        assert_eq!(channel_roles(3, Some(FL | FR | FC)).unwrap()[2], Channel::Center);
        assert!(channel_roles(3, Some(FL | FR | 0x800)).is_err(), "top centre has no weight here");
        assert!(channel_roles(9, None).is_err());
        // A tone in the third channel only: LFE is not measured, a centre is.
        let tone: Vec<f32> = (0..4 * 48000)
            .map(|i| 0.25 * (2.0 * std::f64::consts::PI * 1000.0 * i as f64 / 48000.0).sin() as f32)
            .collect();
        let quiet: Vec<f32> = tone.iter().map(|x| x * 0.1).collect();
        for (mask, want) in [(FL | FR | LFE, -35.0), (FL | FR | FC, -15.0)] {
            let mut m = Meter::with_layout(3, 48000, Some(mask), MonoWeighting::Mono).unwrap();
            m.add(&[&quiet, &vec![0.0; tone.len()], &tone], tone.len()).unwrap();
            let got = m.measurement().integrated;
            assert!((got - want).abs() < 0.1, "mask {mask:x}: {got}");
        }
    }

    #[test]
    fn a_window_reads_nothing_until_it_has_filled() {
        let tone: Vec<f32> = (0..4 * 48000)
            .map(|i| 0.25 * (2.0 * std::f64::consts::PI * 1000.0 * i as f64 / 48000.0).sin() as f32)
            .collect();
        let mut m = Meter::new(2, 48000).unwrap();
        for (i, step) in tone.chunks(4800).enumerate() {
            m.add(&[step, step], step.len()).unwrap();
            let seconds = (i + 1) as f64 / 10.0;
            let (momentary, short_term) = m.now();
            for (name, window, v) in [("momentary", 0.4, momentary), ("short-term", 3.0, short_term)] {
                if seconds < window - 1e-9 {
                    assert_eq!(v, f64::NEG_INFINITY, "{name} after {seconds} s");
                } else {
                    assert!((v + 12.0).abs() < 0.1, "{name} after {seconds} s: {v}");
                }
            }
        }
    }

    #[test]
    fn nothing_to_do_is_identity() {
        let mut b = sine(48000, 2.0, 440.0, 0.1, 2);
        let f = finish(&mut b, Some(-1.0), None).unwrap();
        assert!(f.is_identity());
    }
}
