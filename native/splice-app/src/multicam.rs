//! Multicam: making a multicam clip from 2 to 9 sources, synced by In points, source timecode,
//! markers or sound (the reference's `multicam.js` `computeAngles`, plus a sound sync), the
//! multi-angle viewer (`splice-engine`'s `render_multicam` on the program's render thread),
//! switching angles at the playhead with a click or the number keys (a cut; Shift switches the
//! clip without one, as the reference), and the sound's mode (camera 1, follow the picture,
//! every angle, one angle).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};

use egui::{Color32, Rect, RichText, Sense, Stroke, Ui, pos2, vec2};
use splice_engine::MulticamPosition;
use splice_model::schema::{Angle, AudioMode, Media, MediaKind, Multicam, Project};
use splice_model::{FrameRate, MediaId, Time, ValidProject};

use crate::app::{SpliceApp, Tab};
use crate::commands::Command;
use crate::theme;

/// How the angles are lined up.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum SyncBy {
    /// Every angle starts at its In point (or its start).
    #[default]
    InPoints,
    /// By each source's start timecode.
    Timecode,
    /// By each source's first marker.
    Marker,
    /// By the sound the sources share.
    Sound,
}

impl SyncBy {
    pub const ALL: [SyncBy; 4] = [SyncBy::InPoints, SyncBy::Timecode, SyncBy::Marker, SyncBy::Sound];
    pub fn label(self) -> &'static str {
        match self {
            SyncBy::InPoints => "In points / Start",
            SyncBy::Timecode => "Source timecode",
            SyncBy::Marker => "Marker",
            SyncBy::Sound => "Sound",
        }
    }
    fn key(self) -> &'static str {
        match self {
            SyncBy::InPoints => "start",
            SyncBy::Timecode => "timecode",
            SyncBy::Marker => "marker",
            SyncBy::Sound => "sound",
        }
    }
}

/// The sound's modes, as the reference names them.
pub const AUDIO_MODES: [(AudioMode, &str); 4] = [
    (AudioMode::Camera1, "Camera 1"),
    (AudioMode::Follow, "Follow active angle"),
    (AudioMode::All, "All angles"),
    (AudioMode::Fixed, "Specific angle"),
];

/// One angle as it will be stored.
#[derive(Clone, Debug, PartialEq)]
pub struct AngleSpec {
    pub media: MediaId,
    pub name: String,
    pub offset: Time,
    pub source_in: Time,
    pub duration: Time,
}

/// Seconds of `HH:MM:SS:FF` (`;` before frames: drop frame at 29.97 and 59.94) at `fps`.
pub fn timecode_seconds(tc: &str, fps: f64) -> Option<f64> {
    let t = tc.trim();
    let parts: Vec<&str> = t.split([':', ';']).collect();
    if parts.len() != 4
        || parts[1..].iter().any(|p| p.len() != 2)
        || parts[0].is_empty()
        || parts[0].len() > 2
        || !parts.iter().all(|p| p.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }
    let n: Vec<i64> = parts.iter().map(|p| p.parse().ok()).collect::<Option<_>>()?;
    let rate = if fps > 0.0 { fps } else { 25.0 };
    let nominal = rate.round() as i64;
    if n[1] >= 60 || n[2] >= 60 || n[3] >= nominal {
        return None;
    }
    let drop = t.contains(';') && ((rate - 29.97).abs() < 0.05 || (rate - 59.94).abs() < 0.05);
    let per_min = if (rate - 59.94).abs() < 0.05 { 4 } else { 2 };
    let minutes = n[0] * 60 + n[1];
    let mut frames = (n[0] * 3600 + n[1] * 60 + n[2]) * nominal + n[3];
    if drop {
        frames -= per_min * (minutes - minutes / 10);
    }
    Some(frames.max(0) as f64 / rate)
}

/// A value as JavaScript's `Number()` reads it (the reference reads marker times and
/// timecodes so): numbers, numeric text (trimmed; empty is 0; decimal with an exponent, or
/// `0x`/`0o`/`0b` integers), `true`/`false`, `null` (0). Anything else is NaN.
pub fn js_number(v: Option<&serde_json::Value>) -> f64 {
    use serde_json::Value;
    match v {
        None => f64::NAN,
        Some(Value::Null) => 0.0,
        Some(Value::Bool(b)) => f64::from(u8::from(*b)),
        Some(Value::Number(n)) => n.as_f64().unwrap_or(f64::NAN),
        Some(Value::String(s)) => js_string_number(s),
        Some(_) => f64::NAN,
    }
}

fn js_string_number(s: &str) -> f64 {
    let t = s.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
    if t.is_empty() {
        return 0.0;
    }
    for (prefix, radix) in [("0x", 16), ("0X", 16), ("0o", 8), ("0O", 8), ("0b", 2), ("0B", 2)] {
        if let Some(d) = t.strip_prefix(prefix) {
            return if !d.is_empty() && d.chars().all(|c| c.is_digit(radix)) {
                d.chars().fold(0.0, |a, c| a * f64::from(radix) + f64::from(c.to_digit(radix).unwrap_or(0)))
            } else {
                f64::NAN
            };
        }
    }
    let body = t.strip_prefix(['+', '-']).unwrap_or(t);
    if body == "Infinity" {
        return if t.starts_with('-') { f64::NEG_INFINITY } else { f64::INFINITY };
    }
    let (mantissa, exponent) = match body.find(['e', 'E']) {
        Some(i) => (&body[..i], Some(&body[i + 1..])),
        None => (body, None),
    };
    let digits = mantissa.bytes().filter(u8::is_ascii_digit).count();
    let dots = mantissa.bytes().filter(|b| *b == b'.').count();
    let mantissa_ok = digits > 0 && dots <= 1 && mantissa.bytes().all(|b| b.is_ascii_digit() || b == b'.');
    let exponent_ok = exponent.is_none_or(|e| {
        let e = e.strip_prefix(['+', '-']).unwrap_or(e);
        !e.is_empty() && e.bytes().all(|b| b.is_ascii_digit())
    });
    if mantissa_ok && exponent_ok { t.parse().unwrap_or(f64::NAN) } else { f64::NAN }
}

/// A source's start timecode in seconds as the reference reads it (`parseTimecodeSeconds`): a
/// number is frames at `fps`, text is `HH:MM:SS:FF` (`;` before frames: drop frame).
pub fn timecode_value(v: &serde_json::Value, fps: f64) -> Option<f64> {
    let rate = if fps > 0.0 { fps } else { 25.0 };
    match v {
        serde_json::Value::Number(n) => n.as_f64().filter(|f| f.is_finite() && *f >= 0.0).map(|f| f / rate),
        serde_json::Value::String(s) => timecode_seconds(s, rate),
        _ => None,
    }
}

/// The first marker of a source: its own (`markers` stored with the item, times read as the
/// reference reads them), else a sequence marker over a clip of it, in source time.
fn first_marker(p: &Project, m: &Media) -> Option<f64> {
    let own = m.extra.get("markers").and_then(|v| v.as_array()).and_then(|list| {
        list.iter()
            .filter(|k| k.is_object())
            .map(|k| js_number(k.get("time")))
            .filter(|t| t.is_finite() && *t >= 0.0)
            .reduce(f64::min)
    });
    if own.is_some() {
        return own;
    }
    let mut markers: Vec<f64> = p.markers.iter().flatten().map(|k| k.time.as_secs_f64()).collect();
    markers.sort_by(f64::total_cmp);
    for c in p.clips.iter().filter(|c| c.media_id.as_ref() == Some(&m.id)) {
        let (s, e) = (c.start.as_secs_f64(), (c.start + c.duration).as_secs_f64());
        if let Some(t) = markers.iter().find(|t| **t >= s - 1e-6 && **t <= e + 1e-6) {
            return Some((c.source_in.as_secs_f64() + (t - s) * c.speed()).max(0.0));
        }
    }
    None
}

fn secs(t: f64, rate: FrameRate) -> Time {
    rate.frames((t * rate.as_f64()).round() as i64)
}

/// Lines up `items` (see [`SyncBy`]). `timecodes`: each source's start timecode as probed;
/// `sound`: each source's sound offset in seconds (for [`SyncBy::Sound`]).
pub fn compute_angles(
    p: &Project,
    items: &[Arc<Media>],
    by: SyncBy,
    timecodes: &HashMap<MediaId, String>,
    sound: Option<&[f64]>,
) -> Result<Vec<AngleSpec>, String> {
    if items.len() < 2 || items.len() > 9 {
        return Err("Select between 2 and 9 media items to create a multicam clip.".into());
    }
    for m in items {
        if m.multicam.is_some() {
            return Err(format!("\"{}\" is already a multicam clip.", m.name));
        }
    }
    let rate = p.frame_rate;
    let fps = rate.as_f64();
    let spec = |m: &Arc<Media>, offset: f64, source_in: Time, duration: Time| AngleSpec {
        media: m.id.clone(),
        name: m.name.clone(),
        offset: secs(offset.max(0.0), rate),
        source_in,
        duration,
    };
    match by {
        SyncBy::Timecode => {
            let mut at = Vec::new();
            for m in items {
                // `item.timecode ?? item.sourceStartTimecode`, as the reference reads them (the
                // timecode probed at import stands for the `timecode` the reference stores then).
                let present = |k: &str| m.extra.get(k).filter(|v| !v.is_null()).cloned();
                let tc = present("timecode")
                    .or_else(|| timecodes.get(&m.id).map(|t| serde_json::Value::from(t.as_str())))
                    .or_else(|| present("sourceStartTimecode"));
                let item_fps = m.fps.filter(|f| *f > 0.0).unwrap_or(fps);
                let s = tc.and_then(|t| timecode_value(&t, item_fps)).ok_or(format!(
                    "\"{}\" has no valid source timecode. Set Start TC or choose Start / Marker sync.",
                    m.name
                ))?;
                at.push(s);
            }
            let min = at.iter().copied().fold(f64::INFINITY, f64::min);
            Ok(items.iter().zip(at).map(|(m, s)| spec(m, s - min, Time::ZERO, m.duration)).collect())
        }
        SyncBy::Marker => {
            let mut at = Vec::new();
            for m in items {
                at.push(first_marker(p, m).ok_or(format!(
                    "\"{}\" has no marker to sync on. Add a marker or choose Start / Timecode sync.",
                    m.name
                ))?);
            }
            let max = at.iter().copied().fold(0.0, f64::max);
            Ok(items.iter().zip(at).map(|(m, s)| spec(m, max - s, Time::ZERO, m.duration)).collect())
        }
        SyncBy::Sound => {
            let offsets = sound.ok_or("Sync by sound needs the sources' sound.")?;
            Ok(items.iter().zip(offsets).map(|(m, s)| spec(m, *s, Time::ZERO, m.duration)).collect())
        }
        SyncBy::InPoints => Ok(items
            .iter()
            .map(|m| {
                let frame = rate.frame();
                let marks = m.source_marks.as_ref();
                let end = m.duration;
                let source_in = marks
                    .and_then(|k| k.mark_in)
                    .map(|t| t.min(if end > frame { end - frame } else { Time::ZERO }))
                    .unwrap_or(Time::ZERO);
                let out = marks.and_then(|k| k.mark_out).map(|t| t.min(end).max(source_in + frame)).unwrap_or(end);
                let duration = if out > source_in { out - source_in } else { frame };
                spec(m, 0.0, source_in, duration)
            })
            .collect()),
    }
}

/// A source's sound as a level envelope: `RATE` values a second of the level in dB above a
/// floor 40 dB under its loud passages, with its 1-second running mean removed (onsets stand
/// out, steady noise does not).
const ENV_RATE: f64 = 100.0;
/// At most this much of each source is listened to.
const LISTEN_SECONDS: f64 = 180.0;
/// A source whose loud passages are under this level (dB of the mean square) is silent.
const SILENT_DB: f64 = -80.0;

fn envelope(path: &Path, cancel: &AtomicBool) -> Result<Vec<f32>, String> {
    // Sample 0 is the picture's first frame (as the mixer reads a picture source's sound).
    let options = splice_media::VideoOptions { hw: splice_media::HwPreference::Software, ..Default::default() };
    let origin = splice_media::VideoDecoder::open(path, &options).ok().map(|d| d.info().start);
    const RATE: u32 = 8000;
    let mut reader =
        splice_media::AudioReader::open(path, origin, RATE).map_err(|e| format!("{}: {e}", path.display()))?;
    reader.seek(0).map_err(|e| e.to_string())?;
    let ch = reader.channels().max(1) as usize;
    let window = (f64::from(RATE) / ENV_RATE) as usize;
    let limit = (LISTEN_SECONDS * ENV_RATE) as usize;
    let mut buf = vec![0.0f32; window * ch * 50];
    let mut energy: Vec<f64> = Vec::new();
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err("Cancelled.".into());
        }
        let ended = reader.read(&mut buf).map_err(|e| e.to_string())?;
        for w in buf.chunks(window * ch) {
            let e: f64 =
                w.chunks(ch).map(|f| f64::from(f.iter().sum::<f32>() / ch as f32).powi(2)).sum::<f64>() / window as f64;
            energy.push(e);
        }
        if ended || energy.len() >= limit {
            break;
        }
    }
    // (The silence a read is filled up with after the end is no sound of the source: it would match
    // the end of any other.)
    let heard = reader.sound_end().map_or(limit, |end| usize::try_from(end).unwrap_or(0) / window);
    energy.truncate(limit.min(heard));
    if energy.len() < (ENV_RATE * 2.0) as usize {
        return Err(format!("{} has too little sound to sync on.", path.display()));
    }
    shape(&energy).ok_or_else(|| format!("{} is silent: there is nothing to sync on.", path.display()))
}

/// The envelope of a source's energy per window (`None` when it is silent).
fn shape(energy: &[f64]) -> Option<Vec<f32>> {
    let db: Vec<f64> = energy.iter().map(|e| 10.0 * (e + 1e-12).log10()).collect();
    let mut sorted = db.clone();
    sorted.sort_by(f64::total_cmp);
    let loud = sorted[(sorted.len() * 95 / 100).min(sorted.len() - 1)];
    if loud < SILENT_DB {
        return None;
    }
    let floored: Vec<f64> = db.iter().map(|d| d.max(loud - 40.0)).collect();
    let half = (ENV_RATE / 2.0) as usize;
    let mut prefix = vec![0.0; floored.len() + 1];
    for (i, v) in floored.iter().enumerate() {
        prefix[i + 1] = prefix[i] + v;
    }
    Some(
        floored
            .iter()
            .enumerate()
            .map(|(i, v)| {
                let (a, b) = (i.saturating_sub(half), (i + half + 1).min(floored.len()));
                (v - (prefix[b] - prefix[a]) / (b - a) as f64) as f32
            })
            .collect(),
    )
}

/// Pearson correlation of `a[t]` with `b[t - lag]` over their overlap.
fn correlation(a: &[f32], b: &[f32], lag: i64, step: usize) -> f64 {
    let (mut sa, mut sb, mut saa, mut sbb, mut sab, mut n) = (0.0, 0.0, 0.0, 0.0, 0.0, 0.0f64);
    let start = lag.max(0) as usize;
    let end = (a.len() as i64).min(b.len() as i64 + lag).max(0) as usize;
    let mut t = start;
    while t < end {
        let x = f64::from(a[t]);
        let y = f64::from(b[(t as i64 - lag) as usize]);
        sa += x;
        sb += y;
        saa += x * x;
        sbb += y * y;
        sab += x * y;
        n += 1.0;
        t += step;
    }
    if n < 50.0 {
        return 0.0;
    }
    let cov = sab / n - sa / n * sb / n;
    let va = saa / n - (sa / n).powi(2);
    let vb = sbb / n - (sb / n).powi(2);
    if va <= 1e-12 || vb <= 1e-12 { 0.0 } else { cov / (va * vb).sqrt() }
}

/// How many samples `a` and `b` share at `lag`.
fn overlap(a: &[f32], b: &[f32], lag: i64) -> i64 {
    (a.len() as i64).min(b.len() as i64 + lag) - lag.max(0)
}

/// What a lag's match is worth: the correlation times the root of the samples it rests on, so
/// that a tiny overlap cannot win by chance.
fn significance(r: f64, overlap: i64) -> f64 {
    r * (overlap.max(0) as f64).sqrt()
}

/// The best match of two envelopes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Lag {
    /// `b`'s time plus this is `a`'s, seconds.
    pub seconds: f64,
    /// The correlation there.
    pub correlation: f64,
    /// How far its significance stands above that of the lags more than a second from it
    /// (their RMS).
    pub clearly: f64,
    /// How much of the two they share at this lag, seconds.
    pub shared: f64,
}

/// The least a match must correlate.
const MIN_CORRELATION: f64 = 0.35;
/// The least `clearly` a match needs to be taken for the one. A short overlap has to stand out
/// further: unrelated speech of a few seconds still reaches 8 times the rest by chance.
const MIN_CLEARLY: f64 = 6.0;
/// Overlaps under this many seconds need more than [`MIN_CLEARLY`], up to twice as much at none.
const SURE_SHARED: f64 = 10.0;
/// ... unless they correlate this well, which unrelated sound does not (the best of thousands of
/// unrelated pairs of speech reached 0.76).
const SURE_CORRELATION: f64 = 0.9;

impl Lag {
    /// Whether this is a match to trust.
    pub fn is_sure(&self) -> bool {
        let short = if self.correlation >= SURE_CORRELATION { 1.0 } else { 2.0 - (self.shared / SURE_SHARED).min(1.0) };
        let needed = MIN_CLEARLY * short;
        self.correlation >= MIN_CORRELATION && self.clearly >= needed
    }
}

/// Where `b`'s sound sits in `a`'s, searched within `search` seconds, coarse then to 10 ms. Only
/// lags where they overlap by half the shorter one or 5 seconds (and never under a second) count,
/// and they are ranked by [`significance`]. `None` when no lag has that overlap.
pub fn find_lag(a: &[f32], b: &[f32], search: f64) -> Option<Lag> {
    let max = (search * ENV_RATE) as i64;
    let shorter = a.len().min(b.len()) as i64;
    let least = (shorter / 2).min((5.0 * ENV_RATE) as i64).max(ENV_RATE as i64);
    // Coarse: every other lag on every other sample, then every lag near the best.
    let mut seen: Vec<(i64, f64)> = Vec::new();
    let mut lag = -max;
    while lag <= max {
        let n = overlap(a, b, lag);
        if n >= least {
            seen.push((lag, significance(correlation(a, b, lag, 2), n)));
        }
        lag += 2;
    }
    let coarse = seen.iter().copied().max_by(|x, y| x.1.total_cmp(&y.1))?;
    let mut fine = (coarse.0, f64::MIN, 0.0);
    for lag in coarse.0 - 3..=coarse.0 + 3 {
        let n = overlap(a, b, lag);
        if n < least {
            continue;
        }
        let r = correlation(a, b, lag, 1);
        let s = significance(r, n);
        if s > fine.1 {
            fine = (lag, s, r);
        }
    }
    if fine.1 == f64::MIN {
        return None;
    }
    let far: Vec<f64> = seen.iter().filter(|(l, _)| (l - fine.0).abs() > ENV_RATE as i64).map(|(_, s)| s * s).collect();
    let rms = if far.is_empty() { 0.0 } else { (far.iter().sum::<f64>() / far.len() as f64).sqrt() };
    let clearly = if rms > 1e-9 {
        fine.1 / rms
    } else if fine.1 > 0.0 {
        f64::INFINITY
    } else {
        0.0
    };
    Some(Lag {
        seconds: fine.0 as f64 / ENV_RATE,
        correlation: fine.2,
        clearly,
        shared: overlap(a, b, fine.0) as f64 / ENV_RATE,
    })
}

/// Where `b`'s sound sits in `a`'s: `b`'s time plus the returned seconds is `a`'s, with the
/// match's correlation (0 when the two share too little to compare).
pub fn sound_lag(a: &[f32], b: &[f32], search: f64) -> (f64, f64) {
    find_lag(a, b, search).map_or((0.0, 0.0), |l| (l.seconds, l.correlation))
}

/// Each source's sound as an envelope, listened to on this thread (`cancel` stops it).
pub fn envelopes(
    paths: &[(String, PathBuf)],
    cancel: &AtomicBool,
    done: &dyn Fn(f64),
) -> Result<Vec<Vec<f32>>, String> {
    let mut out = Vec::new();
    for (i, (_, p)) in paths.iter().enumerate() {
        done(i as f64 / (paths.len() + 1) as f64);
        out.push(envelope(p, cancel)?);
    }
    Ok(out)
}

/// The sound sync: each source's offset (seconds after the earliest), refused when a source's
/// sound does not match the first's well enough.
pub fn sound_offsets(paths: &[(String, PathBuf)]) -> Result<Vec<f64>, String> {
    let envs = envelopes(paths, &AtomicBool::new(false), &|_| {})?;
    offsets_of(paths, &envs, &AtomicBool::new(false))
}

/// The offsets of envelopes (as [`sound_offsets`]).
pub fn offsets_of(paths: &[(String, PathBuf)], envs: &[Vec<f32>], cancel: &AtomicBool) -> Result<Vec<f64>, String> {
    let mut rel = vec![0.0];
    for (i, e) in envs.iter().enumerate().skip(1) {
        if cancel.load(Ordering::Relaxed) {
            return Err("Cancelled.".into());
        }
        let found = find_lag(&envs[0], e, 60.0);
        let Some(sure) = found.filter(Lag::is_sure) else {
            return Err(format!(
                "Could not find the sound of \"{}\" in \"{}\" (match {:.2}): choose another sync.",
                paths[i].0,
                paths[0].0,
                found.map_or(0.0, |l| l.correlation)
            ));
        };
        rel.push(sure.seconds);
    }
    let min = rel.iter().copied().fold(f64::INFINITY, f64::min);
    Ok(rel.into_iter().map(|r| r - min).collect())
}

/// The multicam media item for these angles.
pub fn multicam_item(
    id: MediaId,
    name: &str,
    items: &[Arc<Media>],
    angles: &[AngleSpec],
    by: SyncBy,
    audio: AudioMode,
    bin: Option<String>,
) -> Media {
    let first = items.iter().find(|m| m.kind == MediaKind::Video).unwrap_or(&items[0]);
    let total = angles.iter().map(|a| a.offset + a.duration).max().unwrap_or(Time::ZERO);
    let mut m: Media = (**first).clone();
    m.id = id;
    m.name = name.to_string();
    m.src = String::new();
    m.path = None;
    m.original_src = None;
    m.thumb = None;
    m.offline = None;
    m.source_marks = None;
    m.color_label = None;
    m.input_lut = None;
    m.input_color = None;
    m.raw = None;
    // (The first may be a nested sequence: that is an angle of it, not what it is.)
    (m.nested_project, m.nested_sequence) = (None, None);
    m.duration = total;
    m.bin = bin;
    m.kind = if first.kind == MediaKind::Audio { MediaKind::Audio } else { MediaKind::Video };
    let mut extra = splice_model::schema::Extra::new();
    extra.insert("syncMethod".into(), by.key().into());
    m.multicam = Some(Multicam {
        angles: angles
            .iter()
            .map(|a| {
                let mut e = splice_model::schema::Extra::new();
                e.insert("name".into(), a.name.clone().into());
                Angle {
                    media_id: a.media.clone(),
                    offset: (a.offset > Time::ZERO).then_some(a.offset),
                    source_in: (a.source_in > Time::ZERO).then_some(a.source_in),
                    duration: Some(a.duration),
                    extra: e,
                }
            })
            .collect(),
        audio_angle: (audio == AudioMode::Fixed).then_some(0),
        audio_mode: Some(audio),
        extra,
    });
    m
}

/// A free name: "Multicam Clip N".
pub fn next_name(p: &Project) -> String {
    (1..999)
        .map(|i| format!("Multicam Clip {i}"))
        .find(|n| !p.media.iter().any(|m| &m.name == n))
        .unwrap_or_else(|| "Multicam Clip".into())
}

/// The create dialog's choices.
#[derive(Clone, Debug, Default)]
pub struct CreateMulticam {
    pub media: Vec<MediaId>,
    pub name: String,
    pub sync: SyncBy,
    pub audio: usize,
}

/// A sound sync listening on a thread of its own, for the multicam clip it will make.
pub struct Listening {
    cancel: Arc<AtomicBool>,
    /// How much is listened to, from 0 to 1 (an `f64`'s bits).
    done: Arc<AtomicU64>,
    found: Receiver<Result<Vec<f64>, String>>,
    /// The document it was started for.
    generation: u64,
    media: Vec<MediaId>,
    /// The files listened to (a source that is another file by then is not the one).
    paths: Vec<(String, PathBuf)>,
    audio: AudioMode,
    name: Option<String>,
}

impl Drop for Listening {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl Listening {
    /// How much has been listened to, 0 to 1.
    pub fn progress(&self) -> f64 {
        f64::from_bits(self.done.load(Ordering::Relaxed))
    }
}

impl SpliceApp {
    /// The files whose sound a sound sync listens to, by the name of their media item.
    fn sound_sources(&self, items: &[Arc<Media>]) -> Result<Vec<(String, PathBuf)>, String> {
        let base = self.doc.base_dir().map(Path::to_path_buf);
        items
            .iter()
            .map(|m| {
                let f = crate::document::resolve_media(m, base.as_deref())
                    .filter(|f| !f.proxy)
                    .ok_or(format!("\"{}\" is offline.", m.name))?;
                Ok((m.name.clone(), f.path))
            })
            .collect()
    }

    fn multicam_items(&self, media: &[MediaId]) -> Result<Vec<Arc<Media>>, String> {
        let p = self.doc.project();
        let items: Vec<Arc<Media>> =
            media.iter().filter_map(|id| p.media.iter().find(|m| &m.id == id).cloned()).collect();
        if items.len() != media.len() {
            return Err("One of the selected media items is missing.".into());
        }
        Ok(items)
    }

    /// Makes a multicam media item from sources (one undo step). A sound sync listens to the
    /// sources on this thread, and waits for it: the window uses [`SpliceApp::listen_for_multicam`].
    pub fn create_multicam(
        &mut self,
        media: &[MediaId],
        sync: SyncBy,
        audio: AudioMode,
        name: Option<String>,
    ) -> Result<MediaId, String> {
        let items = self.multicam_items(media)?;
        let sound = if sync == SyncBy::Sound && items.len() >= 2 && items.len() <= 9 {
            Some(sound_offsets(&self.sound_sources(&items)?)?)
        } else {
            None
        };
        self.build_multicam(items, sync, audio, name, sound)
    }

    /// The multicam item for `items`, once any sound sync is listened to.
    fn build_multicam(
        &mut self,
        items: Vec<Arc<Media>>,
        sync: SyncBy,
        audio: AudioMode,
        name: Option<String>,
        sound: Option<Vec<f64>>,
    ) -> Result<MediaId, String> {
        let p = self.doc.project().clone();
        let timecodes: HashMap<MediaId, String> =
            self.probed.iter().filter_map(|(id, i)| i.timecode.clone().map(|t| (id.clone(), t))).collect();
        let angles = compute_angles(&p, &items, sync, &timecodes, sound.as_deref())?;
        let id: MediaId = self.doc.editor.ids.fresh();
        let name = name.filter(|n| !n.trim().is_empty()).unwrap_or_else(|| next_name(&p));
        let item = multicam_item(id.clone(), name.trim(), &items, &angles, sync, audio, self.bins.current.clone());
        self.edit(|p, c, _| splice_model::edit::project_ops::add_media(p, vec![item], c))?;
        self.notify(format!(
            "Created {} ({} angles, synced by {}).",
            name.trim(),
            angles.len(),
            sync.label().to_lowercase()
        ));
        Ok(id)
    }

    /// Makes a multicam item synced by sound, listening on a thread of its own: the window keeps
    /// drawing, and the item is made when it is done (see [`SpliceApp::multicam_frame`]).
    pub fn listen_for_multicam(
        &mut self,
        media: &[MediaId],
        audio: AudioMode,
        name: Option<String>,
    ) -> Result<(), String> {
        if self.multicam_listening.is_some() {
            return Err("The sound is being listened to already: wait for it, or cancel it.".into());
        }
        let items = self.multicam_items(media)?;
        if items.len() < 2 || items.len() > 9 {
            self.create_multicam(media, SyncBy::Sound, audio, name)?;
            return Ok(());
        }
        let paths = self.sound_sources(&items)?;
        let cancel = Arc::new(AtomicBool::new(false));
        let done = Arc::new(AtomicU64::new(0));
        let (tx, found) = channel();
        let (listen, stop, told, files) = (cancel.clone(), cancel.clone(), done.clone(), paths.clone());
        std::thread::Builder::new()
            .name("splice-multicam".into())
            .spawn(move || {
                let tell = move |f: f64| told.store(f.to_bits(), Ordering::Relaxed);
                let found = envelopes(&files, &listen, &tell).and_then(|e| offsets_of(&files, &e, &listen));
                let _ = tx.send(found);
            })
            .map_err(|e| e.to_string())?;
        self.multicam_listening = Some(Listening {
            cancel: stop,
            done,
            found,
            generation: self.generation,
            media: media.to_vec(),
            paths,
            audio,
            name,
        });
        Ok(())
    }

    /// Each frame: makes the multicam item a finished listening was for, and shows how far it is
    /// with a Cancel.
    pub(crate) fn multicam_frame(&mut self, ctx: &egui::Context) {
        // (What the assistant asked for, it takes: it is part of its undo step.)
        if !self.agent.measuring(crate::agent::tools::Measure::Multicam)
            && let Some(Err(why)) = self.take_multicam()
        {
            self.notify_failure(why);
        }
        if self.multicam_listening.is_none() {
            return;
        }
        ctx.request_repaint_after(std::time::Duration::from_millis(100));
        let mut cancel = false;
        let progress = self.multicam_listening.as_ref().map_or(0.0, Listening::progress);
        egui::Window::new("Listening to the sound")
            .collapsible(false)
            .resizable(false)
            .pivot(egui::Align2::CENTER_CENTER)
            .default_pos(ctx.content_rect().center())
            .show(ctx, |ui| {
                ui.label("Lining the angles up by their sound.");
                ui.add(egui::ProgressBar::new(progress as f32).desired_width(280.0).show_percentage());
                cancel = ui.button("Cancel").clicked();
            });
        if cancel {
            self.multicam_listening = None;
            self.notify("Cancelled: no multicam clip was made.");
        }
    }

    /// What listening came to, once it is done: the item made, or why there is none.
    pub(crate) fn take_multicam(&mut self) -> Option<Result<MediaId, String>> {
        let answer = match self.multicam_listening.as_ref()?.found.try_recv() {
            Err(TryRecvError::Empty) => return None,
            answer => answer,
        };
        let job = self.multicam_listening.take()?;
        // (A project opened meanwhile has none of these sources.)
        if job.generation != self.generation {
            return None;
        }
        let made = match answer {
            Ok(Ok(offsets)) => self.finish_multicam(job, offsets),
            Ok(Err(e)) => Err(e),
            Err(_) => Err("it stopped without an answer".into()),
        };
        Some(made.map_err(|e| format!("No multicam clip was made: {e}")))
    }

    /// The item for a finished listening, when the sources are still the ones listened to.
    fn finish_multicam(&mut self, job: Listening, offsets: Vec<f64>) -> Result<MediaId, String> {
        let items = self.multicam_items(&job.media).map_err(|_| "a source was removed while it was listened to.")?;
        if self.sound_sources(&items).ok().as_ref() != Some(&job.paths) {
            return Err("a source was changed while it was listened to.".into());
        }
        self.build_multicam(items, SyncBy::Sound, job.audio.clone(), job.name.clone(), Some(offsets))
    }

    /// Switches the multicam clip at the playhead to `angle`: a cut there (`cut`), or the whole
    /// clip. The clip after the cut is selected.
    pub fn switch_angle(&mut self, angle: usize, cut: bool) -> Result<(), String> {
        let mut chosen = None;
        let before = self.doc.project().clone();
        let changed = self.edit(|p, c, ids| {
            let r = splice_model::edit::multicam::switch_angle(p, angle, cut, c, ids)?;
            Ok(r.map(|s| {
                chosen = Some(s.clip.clone());
                s.project
            }))
        })?;
        if changed && let Some(id) = chosen {
            self.select(vec![id], crate::commands::SelectMode::Replace);
        }
        self.note_unclicked(&before);
        Ok(())
    }

    /// The sound of a multicam item: its mode, and the angle heard in [`AudioMode::Fixed`].
    pub fn set_multicam_audio(&mut self, media: &MediaId, mode: AudioMode, angle: Option<u8>) -> Result<(), String> {
        self.edit(|p, c, _| {
            let mut next = p.to_project();
            let Some(m) = next.media.iter_mut().find(|m| &m.id == media) else { return Ok(None) };
            let m = Arc::make_mut(m);
            let Some(mc) = m.multicam.as_mut() else { return Ok(None) };
            mc.audio_angle = if mode == AudioMode::Fixed { Some(angle.unwrap_or(0)) } else { None };
            mc.audio_mode = Some(mode);
            splice_model::edit::commit(p, next, c)
        })?;
        Ok(())
    }

    /// The multicam position and grid size to draw: when the panel shows and a multicam clip is
    /// at the playhead.
    pub fn multicam_ask(&mut self, p: &ValidProject) -> Option<(MulticamPosition, (u32, u32))> {
        if !self.visible.contains(&Tab::Multicam) {
            return None;
        }
        let pos = splice_engine::multicam_at(p, self.doc.editor.selected.as_deref(), self.doc.editor.time)?;
        let size = self.program.extra_view.size()?;
        Some((pos, size))
    }

    /// The number keys while a multicam clip is at the playhead and the panel shows: 1-9 cut to
    /// that angle, Shift+1-9 switch the clip's angle without a cut.
    pub fn multicam_key(&self, key: egui::Key, mods: egui::Modifiers) -> Option<Command> {
        if !self.visible.contains(&Tab::Multicam) || mods.command || mods.ctrl || mods.alt {
            return None;
        }
        let n = [
            egui::Key::Num1,
            egui::Key::Num2,
            egui::Key::Num3,
            egui::Key::Num4,
            egui::Key::Num5,
            egui::Key::Num6,
            egui::Key::Num7,
            egui::Key::Num8,
            egui::Key::Num9,
        ]
        .iter()
        .position(|k| *k == key)?;
        let p = self.doc.project();
        splice_engine::multicam_at(p, self.doc.editor.selected.as_deref(), self.doc.editor.time)?;
        Some(Command::SwitchAngle { angle: n, cut: !mods.shift })
    }

    /// The multicam panel: the angles of the multicam clip at the playhead, the sound's mode, and
    /// making a multicam from the bin's selected sources.
    pub fn multicam_ui(&mut self, ui: &mut Ui) {
        let p = self.doc.project().clone();
        let pos = splice_engine::multicam_at(&p, self.doc.editor.selected.as_deref(), self.doc.editor.time);
        ui.horizontal_wrapped(|ui| {
            let chosen = self.bins.selected_media(&p);
            let r = ui.add_enabled((2..=9).contains(&chosen.len()), egui::Button::new("Create multicam…"));
            let r = r.on_hover_text("Make a multicam clip from the 2 to 9 sources selected in the bin");
            if r.clicked() {
                self.dialog = Some(crate::dialogs::Dialog::Multicam(Box::new(CreateMulticam {
                    media: chosen,
                    name: next_name(&p),
                    ..Default::default()
                })));
            }
            if let Some(pos) = &pos
                && let Some(m) = p.media.iter().find(|m| m.id == pos.media).cloned()
                && let Some(mc) = &m.multicam
            {
                ui.separator();
                ui.label(RichText::new(&m.name).strong());
                let mode = mc.audio_mode.clone().unwrap_or(AudioMode::Camera1);
                let label = AUDIO_MODES.iter().find(|(a, _)| *a == mode).map_or("Camera 1", |(_, l)| l);
                egui::ComboBox::from_label("Sound").selected_text(label).show_ui(ui, |ui| {
                    for (a, l) in AUDIO_MODES {
                        if ui.selectable_label(a == mode, l).clicked() {
                            self.pending.push(Command::MulticamAudio {
                                media: m.id.clone(),
                                mode: a,
                                angle: mc.audio_angle,
                            });
                        }
                    }
                });
                if mode == AudioMode::Fixed {
                    let heard = mc.audio_angle.unwrap_or(0) as usize;
                    egui::ComboBox::from_label("Angle heard").selected_text(format!("{}", heard + 1)).show_ui(
                        ui,
                        |ui| {
                            for i in 0..mc.angles.len() {
                                if ui.selectable_label(i == heard, format!("{}", i + 1)).clicked() {
                                    self.pending.push(Command::MulticamAudio {
                                        media: m.id.clone(),
                                        mode: mode.clone(),
                                        angle: Some(i as u8),
                                    });
                                }
                            }
                        },
                    );
                }
            }
        });
        let Some(pos) = pos else {
            ui.label(
                RichText::new("Park the playhead on a multicam clip to see its angles. Select 2 to 9 sources in the bin to make one.")
                    .color(theme::MUTED),
            );
            return;
        };
        if p.clip(&pos.clip).is_some_and(|c| splice_engine::secondary::hides(c)) {
            let text = "The angles are shown as they were recorded: what this clip hides is covered in the program.";
            ui.add(egui::Label::new(RichText::new(text).color(theme::MUTED)).wrap());
        }
        // The grid fills the panel at the sequence's shape.
        let aspect = p.width as f32 / p.height.max(1) as f32;
        let avail = ui.available_size() - vec2(0.0, 18.0);
        let size = if avail.x / avail.y.max(1.0) > aspect {
            vec2(avail.y * aspect, avail.y)
        } else {
            vec2(avail.x, avail.x / aspect)
        };
        let size = vec2(size.x.max(64.0), size.y.max(36.0));
        let ppp = ui.ctx().pixels_per_point();
        if let Some(gpu) = self.gpu.clone() {
            match self.program.extra_view.ensure(&gpu, (size.x * ppp).round() as u32, (size.y * ppp).round() as u32) {
                Ok(true) => self.program_rerender(),
                Ok(false) => {}
                Err(e) => self.notify_error(e),
            }
        }
        let (outer, r) = ui.allocate_exact_size(vec2(ui.available_width(), size.y), Sense::click());
        let rect = Rect::from_center_size(outer.center(), size);
        ui.painter().rect_filled(outer, 0.0, Color32::BLACK);
        // Only a picture drawn for this document (never the previous one's angles).
        if let Some(tex) = self.program.extra_view.texture_id.filter(|_| self.program.renderer.extra_ready()) {
            ui.painter().image(tex, rect, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
        }
        let (grid, error) = self.program.renderer.grid();
        let tiles: Vec<splice_engine::GridTile> = grid.map(|g| g.tiles.clone()).unwrap_or_default();
        let tex_size = self.program.extra_view.size().map_or(vec2(1.0, 1.0), |(w, h)| vec2(w as f32, h as f32));
        let to_screen = |t: &[f64; 4]| {
            let k = rect.size() / tex_size;
            Rect::from_min_size(rect.min + vec2(t[0] as f32, t[1] as f32) * k, vec2(t[2] as f32, t[3] as f32) * k)
        };
        for t in &tiles {
            let tr = to_screen(&t.rect);
            let label = format!("{} {}", t.angle + 1, t.name);
            ui.painter().text(
                tr.left_bottom() + vec2(6.0, -6.0),
                egui::Align2::LEFT_BOTTOM,
                label,
                egui::FontId::proportional(12.0),
                if t.active { theme::ACCENT } else { Color32::from_gray(220) },
            );
            let id = egui::Id::unique(("multicam-tile", t.angle));
            let resp = ui
                .interact(tr, id, Sense::click())
                .on_hover_text("Click: cut to this angle at the playhead. Shift+click: switch without a cut.");
            resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, format!("Angle {}", t.angle + 1)));
            if resp.clicked() {
                let shift = ui.input(|i| i.modifiers.shift);
                self.pending.push(Command::SwitchAngle { angle: t.angle, cut: !shift });
            }
        }
        let _ = r;
        if let Some(e) = error {
            ui.label(RichText::new(e).small().color(theme::WARN));
        } else {
            ui.label(
                RichText::new(format!(
                    "Angle {} of {} · 1-9 cut to an angle, Shift+1-9 switch without a cut",
                    pos.active + 1,
                    pos.angles
                ))
                .small()
                .color(theme::MUTED),
            );
        }
        let _ = Stroke::NONE;
    }
}

impl SpliceApp {
    /// The dialogs of the editing features (multicam; see also `interchange_menus`).
    pub fn pro_dialog(
        &mut self,
        ctx: &egui::Context,
        dialog: crate::dialogs::Dialog,
        keep: &mut bool,
    ) -> crate::dialogs::Dialog {
        use crate::dialogs::Dialog;
        match dialog {
            Dialog::Multicam(mut d) => {
                egui::Modal::new(egui::Id::unique("multicam")).show(ctx, |ui| {
                    ui.set_min_width(380.0);
                    ui.heading("Create multicam clip");
                    let p = self.doc.project().clone();
                    ui.label(format!("{} angles, in this order:", d.media.len()));
                    for (i, id) in d.media.iter().enumerate() {
                        let name = p.media.iter().find(|m| &m.id == id).map_or("?".to_string(), |m| m.name.clone());
                        ui.label(RichText::new(format!("{}  {name}", i + 1)).small());
                    }
                    egui::Grid::new("multicam-create").num_columns(2).show(ui, |ui| {
                        let l = ui.label("Name");
                        ui.text_edit_singleline(&mut d.name).labelled_by(l.id);
                        ui.end_row();
                        let l = ui.label("Sync by");
                        egui::ComboBox::from_id_salt("multicam-sync")
                            .selected_text(d.sync.label())
                            .show_ui(ui, |ui| {
                                for s in SyncBy::ALL {
                                    ui.selectable_value(&mut d.sync, s, s.label());
                                }
                            })
                            .response
                            .labelled_by(l.id);
                        ui.end_row();
                        let l = ui.label("Audio");
                        egui::ComboBox::from_id_salt("multicam-audio")
                            .selected_text(AUDIO_MODES[d.audio].1)
                            .show_ui(ui, |ui| {
                                for (i, (_, label)) in AUDIO_MODES.iter().enumerate() {
                                    ui.selectable_value(&mut d.audio, i, *label);
                                }
                            })
                            .response
                            .labelled_by(l.id);
                        ui.end_row();
                    });
                    if d.sync == SyncBy::Sound {
                        ui.label(
                            RichText::new("Sound sync listens to up to 3 minutes of each source.")
                                .small()
                                .color(theme::MUTED),
                        );
                    }
                    ui.horizontal(|ui| {
                        if ui.button("Create").clicked() {
                            let audio = AUDIO_MODES[d.audio].0.clone();
                            let name = Some(d.name.clone());
                            // (Listening to the sound takes a while: it is done on its own thread.)
                            let command = if d.sync == SyncBy::Sound {
                                Command::ListenForMulticam { media: d.media.clone(), audio, name }
                            } else {
                                Command::CreateMulticam { media: d.media.clone(), sync: d.sync, audio, name }
                            };
                            match self.run(command) {
                                Ok(()) => *keep = false,
                                Err(e) => self.notify_error(e),
                            }
                        }
                        if ui.button("Cancel").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                            *keep = false;
                        }
                    });
                });
                Dialog::Multicam(d)
            }
            other => other,
        }
    }
}

#[cfg(test)]
mod sync_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timecodes() {
        assert_eq!(timecode_seconds("01:00:00:00", 25.0), Some(3600.0));
        assert_eq!(timecode_seconds("00:00:01:12", 24.0), Some(1.5));
        assert_eq!(timecode_seconds("00:00:01:30", 24.0), None);
        // Drop frame: 00:01:00;02 is frame 1800 at 29.97.
        let s = timecode_seconds("00:01:00;02", 29.97).unwrap();
        assert!((s - 1800.0 / 29.97).abs() < 1e-9);
        assert_eq!(timecode_seconds("bad", 25.0), None);
    }

    /// Only what a file holds is measured, however its length falls on the reads: a steady tone has
    /// no onset, and none is made of the silence after its end.
    #[test]
    fn the_silence_after_a_file_is_not_its_sound() {
        let dir = std::env::temp_dir().join(format!("splice-envelope-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for (length, windows) in [("2", 200), ("2.2", 220), ("2.999", 299)] {
            let file = dir.join(format!("{length}.wav"));
            let tone = format!("sine=r=48000:f=220:d={length}");
            splice_testmedia::ffmpeg(&["-f", "lavfi", "-i", &tone, file.to_str().unwrap()]);
            let e = envelope(&file, &AtomicBool::new(false)).unwrap();
            assert_eq!(e.len(), windows, "{length} s");
            let most = e.iter().fold(0.0f32, |a, v| a.max(v.abs()));
            assert!(most < 3.0, "a steady tone, {length} s: {most} dB");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sound_lag_finds_a_shift() {
        // A pseudo-random envelope (smoothed over 50 ms, as levels are) and the same 2.37 s
        // later.
        let mut x = 12345u32;
        let noise: Vec<f32> = (0..3010)
            .map(|_| {
                x = x.wrapping_mul(1103515245).wrapping_add(12345);
                (x >> 16) as f32 / 65536.0
            })
            .collect();
        let a: Vec<f32> = noise.windows(5).map(|w| w.iter().sum::<f32>() / 5.0).take(3000).collect();
        let shift = 237;
        let b: Vec<f32> = a[shift..].to_vec();
        let (lag, c) = sound_lag(&a, &b, 10.0);
        assert!((lag - 2.37).abs() < 1e-9, "{lag}");
        assert!(c > 0.99);
    }
}
