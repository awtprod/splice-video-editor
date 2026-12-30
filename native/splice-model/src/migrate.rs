//! Open reference projects, migrate them to exact time, save the versioned format, and export
//! the reference shape again.
//!
//! # The reference format
//!
//! The Electron app saves a *working project* as `<name>.splice.json` (`engine.js`
//! `saveProject`, `recovery.js` `save`): `JSON.stringify` of the root project, float seconds, no
//! version field. Opening runs `normalizeTimecodeSettings`, then `validateProject`, then
//! `mergeTitleTrackStates`; [`import_reference`] does the same, in that order.
//!
//! # Migration to exact time
//!
//! Each float time becomes a [`Time`]. "On the frame grid" means within [`TOLERANCE_FRAMES`]
//! of a frame boundary, absolutely: the window is the same at one second and at 23 hours.
//!
//! - **Picture and title positions** (clip start and length) and **timeline marks** snap to the
//!   sequence frame grid. The frame number is the reference's own, `round(seconds × fps)` with
//!   the stored float `fps`, so frame `k` of a 23.976 project (stored as `k / 23.976`) becomes
//!   exactly `k × 1001/24000` s. A value further off its grid is still snapped, and reported in
//!   [`MigrationReport::off_grid`]; nothing moves silently.
//! - **Sound clips** may sit between frames (synced sound). Their start and end are kept exact
//!   (the frame grid when on it, otherwise the nearest tick, 1.8 ns at most, below the reference's
//!   float error), and the length is end minus start: the sound neither moves against its
//!   source (`start − in / speed`) nor changes where it ends.
//! - **Source and effect times** (`in`, media and subclip ranges, multicam angles, keyframe
//!   times, transition and fade lengths, clocks, captions) and **markers** (labels, not edit
//!   points; Premiere puts some at whole seconds at 29.97) are kept exact the same way.
//!
//! **One rate.** The model has only the exact [`FrameRate`]. A stored float that is not exactly
//! that rational (a literal `23.976`, `29.97`, `59.94`) is read as the standard rate it means,
//! with a note in the report and [`MigrationReport::reference_fps`]; frame `k` keeps its number.
//! [`export_reference`] writes frame positions as `k / rate`, which for every rate the editor
//! creates is the float the reference's own `snap` produces.

use std::collections::BTreeMap;
use std::sync::Arc;

use serde::de::DeserializeOwned;
use serde_json::{Map, Number, Value};

use crate::error::{Code, ModelError, Result, fail};
use crate::schema::*;
use crate::time::{FrameRate, Time, round_half_up};
use crate::timecode;

/// How far from a frame boundary (in frames) a float may be and still count as on it.
pub const TOLERANCE_FRAMES: f64 = 1e-6;
/// The largest frame side Splice reads, in pixels.
pub const MAX_FRAME_SIDE: u32 = 100_000;

/// A value that was more than the tolerance off its grid, and where it went.
#[derive(Debug, Clone, PartialEq)]
pub struct OffGrid {
    /// Where the value was: `clips[w3].start`, `media[nest].nestedProject.markers[2].time`.
    pub path: String,
    /// The float seconds the reference stored.
    pub seconds: f64,
    /// The exact time it became.
    pub snapped: Time,
    /// `frame` or `sample`.
    pub grid: &'static str,
    /// How far off the grid it was, in frames or samples.
    pub off: f64,
}

/// What a migration changed beyond float noise, and what it noted.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MigrationReport {
    /// Values snapped by more than the tolerance.
    pub off_grid: Vec<OffGrid>,
    /// Other notes (a rate that is not a whole number of ticks, a rounded frame size, a float
    /// rate read as its exact rational).
    pub notes: Vec<String>,
    /// The float rate the reference stored, when it was not exactly the rational it was read as
    /// (a literal `23.976` read as 24000/1001). Import metadata only: the model has one rate.
    pub reference_fps: Option<f64>,
    /// When [`MigrationReport::reference_fps`] is set: how the timeline was rescaled.
    pub rescale: Option<Rescale>,
}

/// The timeline rescale of a project stored at a literal float rate (`23.976`, `29.97`,
/// `59.94`): every timeline coordinate (clip starts and lengths, sequence markers, marks,
/// captions, transitions and fades, keyframe and automation times) keeps its position in frames,
/// frame `x` (a float, between frames for synced sound) of the stored rate becoming exactly frame
/// `x` of the rational, so every distance measured in frames, a linked pair's offset included,
/// is kept to within a tick. Source coordinates (clip In points, media and source lengths,
/// clip markers) are real seconds of the files and are not rescaled.
#[derive(Debug, Clone, PartialEq)]
pub struct Rescale {
    /// Timeline seconds after per timeline second before (`23.976 × 1001 / 24000`, 0.999999).
    pub scale: f64,
    /// The largest distance any timeline coordinate moved.
    pub largest_shift: Time,
    /// Where that was.
    pub at: String,
}

impl MigrationReport {
    /// Nothing was changed beyond float noise.
    pub fn is_clean(&self) -> bool {
        self.off_grid.is_empty() && self.notes.is_empty()
    }
}

/// A migrated project and its report.
#[derive(Debug, Clone)]
pub struct Imported {
    /// The project.
    pub project: Project,
    /// What migration changed.
    pub report: MigrationReport,
}

impl Imported {
    /// The project, validated in full, to edit ([`ValidProject::check`]).
    pub fn valid(self) -> Result<crate::valid::ValidProject> {
        crate::valid::ValidProject::check(self.project)
    }
}

/// A float time from a reference project as migration reads it: the reference's own frame
/// (`round(seconds × reference_fps)` with its stored float rate) when within
/// [`TOLERANCE_FRAMES`] of one, else the nearest tick. For times a reference session produces
/// (a playhead, a drop position) that belong with a migrated project.
pub fn exact_from_reference(seconds: f64, reference_fps: f64, rate: FrameRate) -> Time {
    let frames = seconds * reference_fps;
    let k = round_half_up(frames);
    if (frames - k).abs() <= TOLERANCE_FRAMES {
        rate.frames(k as i64)
    } else if is_literal(reference_fps, rate) {
        rescaled(seconds, reference_fps, rate)
    } else {
        float_side_ticks(seconds, reference_fps, rate)
    }
}

/// Whether a stored float rate is not exactly the rational it is read as (a literal `23.976`).
fn is_literal(reference_fps: f64, rate: FrameRate) -> bool {
    reference_fps != rate.as_f64()
}

/// Timeline seconds at the stored float rate as the same position in frames at the rational
/// rate: frame `seconds × reference_fps` (a float) of `rate`, to the nearest tick, kept on the
/// float's side of a half-frame (see [`float_side_ticks`]).
fn rescaled(seconds: f64, reference_fps: f64, rate: FrameRate) -> Time {
    let frames = seconds * reference_fps;
    let ticks = (frames * rate.frame_ticks_f64()).round();
    let t = Time::checked_from_ticks(ticks as i64).filter(|_| ticks.is_finite()).unwrap_or(Time::ZERO);
    let wanted = round_half_up(frames) as i64;
    match rate.frame_round(t).cmp(&wanted) {
        std::cmp::Ordering::Greater => t - Time::TICK,
        std::cmp::Ordering::Less => t + Time::TICK,
        std::cmp::Ordering::Equal => t,
    }
}

/// Float seconds as the nearest tick, kept on the float's side of a half-frame: a float just
/// under a half-frame (9.53 s at 50 fps is 476.49999999999994 frames) would otherwise round to
/// exactly the half-frame, and later snap to the other frame than the reference's float does.
pub fn float_side_ticks(seconds: f64, reference_fps: f64, rate: FrameRate) -> Time {
    let t = Time::from_secs_f64(seconds).unwrap_or(Time::ZERO);
    let wanted = round_half_up(seconds * reference_fps) as i64;
    match rate.frame_round(t).cmp(&wanted) {
        std::cmp::Ordering::Greater => t - Time::TICK,
        std::cmp::Ordering::Less => t + Time::TICK,
        std::cmp::Ordering::Equal => t,
    }
}

/// The float the reference holds for an exact time: `k / fps` on the frame grid (what its `snap`
/// produces, and what [`export_reference`] writes), else the nearest float.
pub fn reference_float(t: Time, rate: FrameRate) -> f64 {
    let k = rate.frame_round(t);
    if rate.frames(k) == t { k as f64 / rate.as_f64() } else { t.as_secs_f64() }
}

/// Options for [`import_reference`].
#[derive(Debug, Clone, Copy)]
pub struct ImportOptions {
    /// Run `validateProject` first (the reference always does).
    pub validate: bool,
    /// Read the project at this rate instead of the standard rate its float means (the
    /// conformance test reads a literal `23.976` as exactly 23.976 to compare with the reference's
    /// own arithmetic).
    pub rate: Option<FrameRate>,
}
impl Default for ImportOptions {
    fn default() -> ImportOptions {
        ImportOptions { validate: true, rate: None }
    }
}

// ------------------------------------------------------------------ reading

struct Ctx<'r> {
    fps: f64,
    rate: FrameRate,
    report: &'r mut MigrationReport,
    /// The stored rate is a literal float: timeline coordinates are rescaled ([`Rescale`]).
    literal: bool,
}

impl Ctx<'_> {
    /// The reference's frame number for float seconds (with the stored float rate), when the
    /// value is within [`TOLERANCE_FRAMES`] of it, absolutely: the same window at 1 s and at 23 h.
    fn frame_of(&self, seconds: f64) -> Option<i64> {
        let frames = seconds * self.fps;
        let k = round_half_up(frames);
        ((frames - k).abs() <= TOLERANCE_FRAMES).then_some(k as i64)
    }
    /// A timeline position: the frame grid, reported when more than the tolerance off it.
    fn timeline(&mut self, seconds: f64, path: &str) -> Time {
        if let Some(k) = self.frame_of(seconds) {
            let t = self.rate.frames(k);
            self.shifted(seconds, t, path);
            return t;
        }
        let frames = seconds * self.fps;
        let k = round_half_up(frames);
        let snapped = self.rate.frames(k as i64);
        self.report.off_grid.push(OffGrid { path: path.to_owned(), seconds, snapped, grid: "frame", off: frames - k });
        snapped
    }
    /// An exact timeline coordinate (synced sound positions, sequence markers, marks, fades,
    /// keyframe times): the frame grid when within float noise of it, else the nearest tick (half
    /// a tick, 1.8 ns, is the representation's resolution, below the reference's float error at
    /// a day's length); at a literal rate, the same position in frames ([`Rescale`]).
    fn timeline_exact(&mut self, seconds: f64, path: &str) -> Time {
        let t = match self.frame_of(seconds) {
            Some(k) => self.rate.frames(k),
            None if self.literal => rescaled(seconds, self.fps, self.rate),
            None => float_side_ticks(seconds, self.fps, self.rate),
        };
        self.shifted(seconds, t, path);
        t
    }
    /// A source coordinate (an In point, a media or source length, a clip marker): real seconds
    /// of the file, never rescaled. On the frame grid when within float noise of it, except at a
    /// literal rate, whose frames are not the file's.
    fn source(&self, seconds: f64) -> Time {
        match self.frame_of(seconds) {
            Some(k) if !self.literal => self.rate.frames(k),
            _ => float_side_ticks(seconds, self.fps, self.rate),
        }
    }
    /// A caption cue time (SRT cues are on a millisecond grid, not the frame grid); rescaled at a
    /// literal rate like every timeline coordinate.
    fn caption(&self, seconds: f64) -> Option<Time> {
        if self.literal { Some(rescaled(seconds, self.fps, self.rate)) } else { Time::from_secs_f64(seconds) }
    }
    /// Keep the largest timeline shift of a rescale.
    fn shifted(&mut self, seconds: f64, t: Time, path: &str) {
        if !self.literal {
            return;
        }
        let shift = (t.as_secs_f64() - seconds).abs();
        let rescale = self.report.rescale.get_or_insert_with(|| Rescale {
            scale: self.fps * self.rate.frame().as_secs_f64(),
            largest_shift: Time::ZERO,
            at: String::new(),
        });
        let shift = Time::from_secs_f64(shift).unwrap_or(Time::MAX);
        if shift > rescale.largest_shift {
            rescale.largest_shift = shift;
            rescale.at = path.to_owned();
        }
    }
}

/// The fields of one JSON object, taken one by one; what is left is the struct's `extra`.
struct Fields {
    map: Map<String, Value>,
    path: String,
    tried: Vec<String>,
}

/// Prefix under which a known field whose value was not the expected type is kept in `extra`,
/// so the native format can hold it beside the typed field of the same name.
pub const KEPT_PREFIX: &str = "$reference.";

impl Fields {
    fn new(value: Value, path: impl Into<String>) -> Fields {
        let map = match value {
            Value::Object(map) => map,
            _ => Map::new(),
        };
        Fields { map, path: path.into(), tried: Vec::new() }
    }
    fn at(&self, key: &str) -> String {
        format!("{}.{key}", self.path)
    }
    fn take_if(&mut self, key: &str, ok: impl Fn(&Value) -> bool) -> Option<Value> {
        self.tried.push(key.to_owned());
        if self.map.get(key).is_some_and(ok) { self.map.shift_remove(key) } else { None }
    }
    fn string(&mut self, key: &str) -> Option<String> {
        self.take_if(key, Value::is_string).and_then(|v| v.as_str().map(str::to_owned))
    }
    fn f64(&mut self, key: &str) -> Option<f64> {
        self.take_if(key, Value::is_number).and_then(|v| v.as_f64())
    }
    fn bool(&mut self, key: &str) -> Option<bool> {
        self.take_if(key, Value::is_boolean).and_then(|v| v.as_bool())
    }
    fn int<T: TryFrom<i64>>(&mut self, key: &str) -> Option<T> {
        let fits =
            |v: &Value| v.as_f64().is_some_and(|n| n.fract() == 0.0 && n.abs() < 9e15 && T::try_from(n as i64).is_ok());
        self.take_if(key, fits).and_then(|v| v.as_f64()).and_then(|n| T::try_from(n as i64).ok())
    }
    /// Any value but `null` (kept in `extra` so it round-trips).
    fn raw(&mut self, key: &str) -> Option<Value> {
        self.take_if(key, |v| !v.is_null())
    }
    fn typed<T: DeserializeOwned>(&mut self, key: &str) -> Option<T> {
        self.tried.push(key.to_owned());
        let parsed = self.map.get(key).filter(|v| !v.is_null()).and_then(|v| serde_json::from_value(v.clone()).ok());
        if parsed.is_some() {
            self.map.shift_remove(key);
        }
        parsed
    }
    fn source_time(&mut self, key: &str, ctx: &Ctx) -> Option<Time> {
        self.f64(key).map(|s| ctx.source(s))
    }
    fn timeline_time(&mut self, key: &str, ctx: &mut Ctx) -> Option<Time> {
        let path = self.at(key);
        self.f64(key).map(|s| ctx.timeline(s, &path))
    }
    /// An exact timeline coordinate ([`Ctx::timeline_exact`]).
    fn timeline_exact(&mut self, key: &str, ctx: &mut Ctx) -> Option<Time> {
        let path = self.at(key);
        self.f64(key).map(|s| ctx.timeline_exact(s, &path))
    }
    fn object(&mut self, key: &str) -> Option<Fields> {
        let path = self.at(key);
        self.take_if(key, Value::is_object).map(|v| Fields::new(v, path))
    }
    fn array(&mut self, key: &str) -> Option<Vec<Value>> {
        self.take_if(key, Value::is_array).and_then(|v| match v {
            Value::Array(a) => Some(a),
            _ => None,
        })
    }
    fn strings(&mut self, key: &str) -> Option<Vec<String>> {
        self.typed(key)
    }
    /// What is left: unknown fields as they are, known fields that were not the expected type
    /// under [`KEPT_PREFIX`].
    fn extra(self) -> Extra {
        self.map
            .into_iter()
            .map(|(k, v)| if self.tried.contains(&k) { (format!("{KEPT_PREFIX}{k}"), v) } else { (k, v) })
            .collect()
    }
}

/// A retiming clock, taken only when it has its three numbers (otherwise it stays as it was).
fn clock(fields: &mut Fields, key: &str, ctx: &mut Ctx) -> Option<Clock> {
    let value = fields.map.get(key)?;
    let number = |name: &str| value.get(name).and_then(Value::as_f64);
    let (origin, rate, duration) = (number("origin")?, number("rate")?, number("duration")?);
    let mut f = fields.object(key)?;
    for name in ["origin", "rate", "duration"] {
        f.map.shift_remove(name);
    }
    let path = f.path.clone();
    let (origin, duration) = (
        ctx.timeline_exact(origin, &format!("{path}.origin")),
        ctx.timeline_exact(duration, &format!("{path}.duration")),
    );
    Some(Clock { origin, rate, duration, extra: f.extra() })
}

fn keyframe(value: Value, ctx: &mut Ctx, path: String) -> std::result::Result<Keyframe, Value> {
    let mut f = Fields::new(value.clone(), path);
    let (Some(time), Some(v)) = (f.f64("time"), f.f64("value")) else { return Err(value) };
    let interp = f.string("interp");
    let in_handle = f.typed("inHandle");
    let out_handle = f.typed("outHandle");
    let ease = f.bool("ease");
    let time = ctx.timeline_exact(time, &f.at("time"));
    Ok(Keyframe { time, value: v, interp, in_handle, out_handle, ease, extra: f.extra() })
}

fn keyframes(fields: &mut Fields, name: &str, ctx: &mut Ctx) -> Option<Keyframes> {
    let path = fields.at(name);
    fields.tried.push(name.into());
    let raw = fields.map.get(name)?.as_object()?.clone();
    let mut out = Keyframes::new();
    for (key, points) in raw {
        let list = points.as_array()?;
        let mut keys = Vec::with_capacity(list.len());
        for (i, point) in list.iter().enumerate() {
            keys.push(keyframe(point.clone(), ctx, format!("{path}.{key}[{i}]")).ok()?);
        }
        out.insert(key, keys);
    }
    fields.map.shift_remove(name);
    Some(out)
}

fn automation(list: Option<Vec<Value>>, ctx: &mut Ctx) -> Option<Vec<AutomationPoint>> {
    list?
        .into_iter()
        .map(|point| {
            let mut f = Fields::new(point, "");
            Some(AutomationPoint {
                time: ctx.timeline_exact(f.f64("time")?, "trackMix"),
                value: f.f64("value")?,
                ease: f.bool("ease"),
                duck: f.bool("duck"),
                extra: f.extra(),
            })
        })
        .collect()
}

fn track_mix(value: Value, ctx: &mut Ctx) -> TrackMix {
    let mut f = Fields::new(value, "trackMix");
    let keyframes = f.object("keyframes").map(|mut k| {
        let volume = k.array("volume");
        let pan = k.array("pan");
        let (v, p) = (automation(volume.clone(), ctx), automation(pan.clone(), ctx));
        let mut extra = k.extra();
        if v.is_none()
            && let Some(raw) = volume
        {
            extra.insert("volume".into(), Value::Array(raw));
        }
        if p.is_none()
            && let Some(raw) = pan
        {
            extra.insert("pan".into(), Value::Array(raw));
        }
        TrackAutomation { volume: v, pan: p, extra }
    });
    TrackMix {
        gain: f.f64("gain"),
        pan: f.f64("pan"),
        mute: f.bool("mute"),
        solo: f.bool("solo"),
        output_stages: f.typed("outputStages"),
        fx: f.typed("fx"),
        keyframes,
        route: f.string("route"),
        channels: f.string("channels"),
        stem: f.string("stem"),
        extra: f.extra(),
    }
}

/// Markers: sequence markers' times are timeline positions (reported when off the frame grid),
/// clip markers' are source times.
fn markers(list: Vec<Value>, ctx: &mut Ctx, path: &str, timeline: bool) -> Vec<Marker> {
    list.into_iter()
        .enumerate()
        .map(|(i, m)| {
            let mut m = Fields::new(m, format!("{path}[{i}]"));
            // Sequence markers are labels, not edit points: on the frame grid when the reference put
            // them there, otherwise kept exact (Premiere markers at whole seconds at 29.97).
            let time = if timeline { m.timeline_exact("time", ctx) } else { m.source_time("time", ctx) };
            Marker {
                id: m.string("id").map(Into::into),
                name: m.string("name").unwrap_or_default(),
                time: time.unwrap_or(Time::ZERO),
                color: m.string("color"),
                note: m.string("note"),
                duration: if timeline { m.timeline_exact("duration", ctx) } else { m.source_time("duration", ctx) },
                extra: m.extra(),
            }
        })
        .collect()
}

fn markers_value(markers: &[Marker], out: &Out, timeline: bool) -> Value {
    Value::Array(
        markers
            .iter()
            .map(|m| {
                let mut mo = Out::with(out.fps, out.rate, &m.extra);
                mo.opt("id", &m.id);
                mo.put("name", Value::String(m.name.clone()));
                if timeline {
                    mo.timeline("time", Some(m.time));
                } else {
                    mo.source("time", Some(m.time));
                }
                mo.opt("color", &m.color);
                mo.opt("note", &m.note);
                mo.source("duration", m.duration);
                mo.finish()
            })
            .collect(),
    )
}

/// Tracks are whole numbers: 1 to 64 for picture and titles, -1 to -64 for sound. The reference
/// only checks that a track is a finite number (a listed divergence: Splice refuses the rest).
fn check_track(id: &str, kind: &ClipKind, track: f64) -> Result<()> {
    const MAX: u16 = crate::schema::MAX_TRACKS_PER_KIND;
    let audio = *kind == ClipKind::Audio;
    let ok = track.fract() == 0.0 && (1.0..=MAX as f64).contains(&if audio { -track } else { track });
    if ok {
        return Ok(());
    }
    let shown = if track.abs() >= 1e15 { format!("{track:e}") } else { crate::js::number_text(track) };
    Err(ModelError::new(
        Code::UnsupportedTrack,
        format!(
            "Clip {id} is on track {shown}; {} tracks are whole numbers from {}.",
            if audio { "sound" } else { "picture and title" },
            if audio { format!("-1 to -{MAX}") } else { format!("1 to {MAX}") }
        ),
    )
    .at_clip(id)
    .at_path(format!("clips[{id}].track")))
}

fn clip(value: Value, ctx: &mut Ctx, index: usize, prefix: &str) -> Result<Clip> {
    let id_hint = value.get("id").and_then(Value::as_str).map(str::to_owned).unwrap_or_else(|| index.to_string());
    let mut f = Fields::new(value, format!("{prefix}clips[{id_hint}]"));
    let bad = || ModelError::new(Code::InvalidClip, "This project file has an invalid clip.");
    let id = f.string("id").ok_or_else(bad)?;
    let kind = ClipKind::parse(&f.string("type").ok_or_else(bad)?);
    let audio = kind == ClipKind::Audio;
    let track_value = f.map.get("track").and_then(Value::as_f64).ok_or_else(bad)?;
    check_track(&id, &kind, track_value)?;
    f.map.shift_remove("track");
    // Picture and titles sit on the frame grid. Sound may sit between frames (synced sound): its
    // start and end are kept exact, and the length is end minus start, so the sound neither
    // moves against its source nor changes where it ends.
    let (start, duration) = if audio {
        let start_s = f.f64("start").ok_or_else(bad)?;
        let length_s = f.f64("duration").ok_or_else(bad)?;
        let start = ctx.timeline_exact(start_s, &f.at("start"));
        let end = ctx.timeline_exact(start_s + length_s, &f.at("duration"));
        // A sound too short for the time grid to tell its ends apart still has a length.
        (start, if length_s > 0.0 { (end - start).max(Time::TICK) } else { end - start })
    } else {
        let (start_s, length_s) =
            (f.map.get("start").and_then(Value::as_f64), f.map.get("duration").and_then(Value::as_f64));
        let path = f.at("start");
        let start = f.timeline_time("start", ctx).ok_or_else(bad)?;
        let mut duration = f.timeline_time("duration", ctx).ok_or_else(bad)?;
        // A length under half a frame rounds to none; a clip is at least one frame long.
        if duration <= Time::ZERO && length_s.is_some_and(|l| l > 0.0) {
            duration = ctx.rate.frame();
        }
        // The reference checks the 24-hour limit on its unsnapped floats: a clip within it must
        // stay within it, so a start that rounding would carry past it is snapped down instead.
        let day = Time::from_secs(86_400);
        match (start_s, length_s) {
            (Some(s), Some(l)) if start + duration > day && s + l <= crate::validate::MAX_TIMELINE_SECONDS => {
                // (A length that alone rounds past the day is cut to the day's last whole frame.)
                duration = duration.min(ctx.rate.frames(ctx.rate.frame_floor(day)));
                let down = ctx.rate.frames(ctx.rate.frame_floor(day - duration).max(0));
                ctx.report.notes.push(format!(
                    "{path}: snapped down to frame {} (to {down} s) to stay within 24 hours, where rounding put it past.",
                    ctx.rate.frame_round(down)
                ));
                if let Some(o) = ctx.report.off_grid.iter_mut().rev().find(|o| o.path == path) {
                    o.snapped = down;
                }
                (down.min(start), duration)
            }
            _ => (start, duration),
        }
    };
    let source_in = f.source_time("in", ctx).ok_or_else(bad)?;
    let mut keyframes = keyframes(&mut f, "keyframes", ctx);
    let marker_path = f.at("markers");
    let clip_markers = f.array("markers").map(|list| markers(list, ctx, &marker_path, false));
    let mut color = f.object("color");
    if let Some(secondary) = color.as_mut().and_then(|c| self::keyframes(c, crate::secondary::REFERENCE_KEYS, ctx)) {
        keyframes.get_or_insert_with(Default::default).extend(secondary);
    }
    if let Some(tone) = color.as_mut().and_then(|c| self::keyframes(c, crate::grade::REFERENCE_KEYS, ctx)) {
        keyframes.get_or_insert_with(Default::default).extend(tone);
    }
    let mut finish = f.object("finish");
    if let Some(keys) = finish.as_mut().and_then(|c| self::keyframes(c, crate::finish::REFERENCE_KEYS, ctx)) {
        keyframes.get_or_insert_with(Default::default).extend(keys);
    }
    let finish = finish.map(|mut f| crate::finish::Finish {
        blur: f.typed("blur"),
        sharpen: f.typed("sharpen"),
        grain: f.typed("grain"),
        flip: f.typed("flip"),
        lens: f.typed("lens"),
        luma_key: f.typed("lumaKey"),
        mosaic: f.typed("mosaic"),
        glow: f.typed("glow"),
        vignette: f.typed("vignette"),
        shadow: f.typed("shadow"),
        extra: f.extra(),
    });
    // (Only for its keyframes: they are the clip's now.)
    let finish = finish.filter(|f| *f != crate::finish::Finish::default());
    let color = color.map(|mut c| ClipColor {
        brightness: c.f64("brightness"),
        contrast: c.f64("contrast"),
        saturation: c.f64("saturation"),
        exposure: c.f64("exposure"),
        temperature: c.f64("temperature"),
        tint: c.f64("tint"),
        highlights: c.f64("highlights"),
        shadows: c.f64("shadows"),
        whites: c.f64("whites"),
        blacks: c.f64("blacks"),
        vibrance: c.f64("vibrance"),
        grade: c.typed("grade"),
        lut: c.typed::<Lut>("lut").map(Arc::new),
        lut_intensity: c.f64("lutIntensity"),
        secondaries: c.typed("secondaries"),
        extra: c.extra(),
    });
    let transition_clock = clock(&mut f, "transitionClock", ctx);
    let picture_dip = clock(&mut f, "pictureDip", ctx);
    let fade_clock = clock(&mut f, "fadeClock", ctx);
    Ok(Clip {
        media_id: f.string("mediaId").map(Into::into),
        title: f.string("title"),
        title_style: f.raw("titleStyle"),
        color,
        volume: f.f64("volume"),
        pan: f.f64("pan"),
        opacity: f.f64("opacity"),
        transform: f.typed("transform"),
        transition: f.string("transition").map(|t| Transition::parse(&t)),
        transition_duration: f.timeline_exact("transitionDuration", ctx),
        transition_before: f.timeline_exact("transitionBefore", ctx),
        transition_match_name: f.string("transitionMatchName"),
        transition_style: f.typed("transitionStyle"),
        transition_clock,
        picture_dip,
        fade_clock,
        fade_in: f.timeline_exact("fadeIn", ctx),
        fade_out: f.timeline_exact("fadeOut", ctx),
        audio_transition: f.string("audioTransition").map(|t| AudioTransition::parse(&t)),
        link_group: f.string("linkGroup").map(Into::into),
        enabled: f.bool("enabled"),
        embedded_audio: f.bool("embeddedAudio"),
        speed: f.f64("speed"),
        reverse: f.bool("reverse"),
        multicam_angle: f.int("multicamAngle"),
        multicam_audio_angle: f.int("multicamAudioAngle"),
        color_label: f.string("colorLabel"),
        markers: clip_markers,
        keyframes,
        effects: f.typed("effects"),
        finish,
        denoise: f.typed("denoise"),
        camera: f.typed("camera"),
        placed: f.typed("placed"),
        corner_pin: f.typed("cornerPin"),
        follow: f.typed("follow"),
        raw_settings: f.typed("rawSettings"),
        audio_fx: f.typed("audioFx"),
        separate: f.typed("separate"),
        channel_map: f.string("channelMap").map(|c| ChannelMap::parse(&c)),
        audio_stream: f.raw("audioStream"),
        nested_sequence: f.raw("nestedSequence"),
        premiere_track: f.raw("premiereTrack"),
        premiere_index: f.raw("premiereIndex"),
        native_time_remap: f.raw("nativeTimeRemap"),
        id: id.into(),
        kind,
        // `check_track` above refused anything outside 1..64 (picture) or -1..-64 (sound).
        track: TrackRef::from_signed(track_value as i64).expect("a track that exists: checked above"),
        start,
        duration,
        source_in,
        extra: f.extra(),
    })
}

/// The timeline frame a clip marker at a given source time (in seconds) shows on
/// ([`crate::edit::ops::marker_frame`]), for a clip object in the reference's shape in a sequence
/// at `fps`: what the exporters put its markers on. Only the clip's place, source In, speed,
/// direction and ramp are read; a clip whose times cannot be held shows none.
pub fn marker_frames(value: &Map<String, Value>, fps: f64) -> impl Fn(f64) -> Option<i64> + use<> {
    let timing = FrameRate::from_fps(fps).and_then(|rate| Some((rate, clip_timing(value, rate)?)));
    move |seconds| {
        let (rate, clip) = timing.as_ref().filter(|_| (0.0..LONGEST).contains(&seconds))?;
        crate::edit::ops::marker_frame(clip, *rate, exact_from_reference(seconds, rate.as_f64(), *rate))
    }
}

/// Past this many seconds (three years) no clip of [`marker_frames`] is read.
const LONGEST: f64 = 1e8;

fn clip_timing(value: &Map<String, Value>, rate: FrameRate) -> Option<Clip> {
    let seconds = |key: &str| {
        let n = value.get(key).and_then(Value::as_f64).unwrap_or(0.0);
        (n < LONGEST).then_some(n.max(0.0))
    };
    let sound = value.get("type").and_then(Value::as_str) == Some("audio");
    let mut slim = serde_json::json!({
        "id": "clip", "type": if sound { "audio" } else { "video" }, "track": if sound { -1 } else { 1 },
        "start": seconds("start")?, "duration": seconds("duration")?, "in": seconds("in")?,
        "speed": value.get("speed"), "reverse": value.get("reverse"),
    });
    if let Some(ramp) = value.get("keyframes").and_then(|k| k.get("speed")) {
        slim["keyframes"] = serde_json::json!({ "speed": ramp });
    }
    let mut report = MigrationReport::default();
    clip(slim, &mut Ctx { fps: rate.as_f64(), rate, report: &mut report, literal: false }, 0, "").ok()
}

fn media(value: Value, ctx: &mut Ctx, report_depth: usize, prefix: &str) -> Result<Media> {
    let id_hint = value.get("id").and_then(Value::as_str).unwrap_or("?").to_owned();
    let mut f = Fields::new(value, format!("{prefix}media[{id_hint}]"));
    let bad = || ModelError::new(Code::InvalidMedia, "This project file has invalid media.");
    let id = f.string("id").ok_or_else(bad)?;
    let name = f.string("name").ok_or_else(bad)?;
    let src = f.string("src").ok_or_else(bad)?;
    let kind = MediaKind::parse(&f.string("type").ok_or_else(bad)?);
    let duration = f.source_time("duration", ctx).ok_or_else(bad)?;
    let nested_project = match f.object("nestedProject") {
        Some(inner) => {
            let path = inner.path.clone();
            let value = Value::Object(inner.extra());
            Some(Box::new(project_value(value, ctx.report, &path, report_depth + 1, None)?))
        }
        None => None,
    };
    let multicam = f.object("multicam").and_then(|mut m| {
        let angles = m.array("angles")?;
        let mut list = Vec::with_capacity(angles.len());
        for angle in angles {
            let mut a = Fields::new(angle, "");
            list.push(Angle {
                media_id: a.string("mediaId")?.into(),
                offset: a.source_time("offset", ctx),
                source_in: a.source_time("in", ctx),
                duration: a.source_time("duration", ctx),
                extra: a.extra(),
            });
        }
        Some(Multicam {
            angles: list,
            audio_mode: m.string("audioMode").map(|a| AudioMode::parse(&a)),
            audio_angle: m.int("audioAngle"),
            extra: m.extra(),
        })
    });
    let source_marks = f.object("sourceMarks").map(|mut s| SourceMarks {
        mark_in: s.source_time("in", ctx),
        mark_out: s.source_time("out", ctx),
        extra: s.extra(),
    });
    Ok(Media {
        id: id.into(),
        name,
        src,
        kind,
        duration,
        still: f.bool("still"),
        offline: f.bool("offline"),
        audio_channels: f.int("audioChannels"),
        audio_streams: f.int("audioStreams"),
        audio_stream: f.raw("audioStream"),
        fps: f.f64("fps"),
        raw: f.bool("raw"),
        multicam,
        parent_media_id: f.string("parentMediaId").map(Into::into),
        subclip_in: f.source_time("subclipIn", ctx),
        subclip_out: f.source_time("subclipOut", ctx),
        subclip_limits: f.bool("subclipLimits"),
        nested_project,
        nested_sequence: f.raw("nestedSequence"),
        source_marks,
        source_audio_stream: f.raw("sourceAudioStream"),
        color_matrix: f.string("colorMatrix"),
        adjustment: f.bool("adjustment"),
        input_lut: f.typed::<Lut>("inputLut").map(Arc::new),
        input_color: f.typed("inputColor"),
        native_generator: f.int("nativeGenerator"),
        bin: f.string("bin"),
        color_label: f.string("colorLabel"),
        path: f.string("path"),
        thumb: f.string("thumb"),
        original_src: f.string("originalSrc"),
        extra: f.extra(),
    })
}

fn check_project_rate(fps: f64) -> Result<()> {
    if fps > FrameRate::MAX_PROJECT_FPS {
        return fail(
            Code::UnsupportedRate,
            format!("{fps} fps is not supported: Splice reads frame rates up to 1,000 fps."),
        );
    }
    Ok(())
}

fn project_value(
    value: Value,
    report: &mut MigrationReport,
    path: &str,
    depth: usize,
    rate_override: Option<FrameRate>,
) -> Result<Project> {
    let mut f = Fields::new(value, path);
    let bad = || ModelError::new(Code::InvalidSettings, "This project file has invalid settings or timeline data.");
    let fps = f.f64("fps").filter(|n| *n > 0.0).ok_or_else(bad)?;
    check_project_rate(fps)?;
    let rate = match rate_override {
        Some(r) => {
            check_project_rate(r.as_f64())?;
            r
        }
        None => FrameRate::from_fps(fps).ok_or_else(bad)?,
    };
    if !rate.is_tick_exact() && rate_override.is_none() {
        report.notes.push(format!("{path}: {fps} fps is not a whole number of ticks; frame times round to 3.5 ns."));
    }
    if rate.as_f64() != fps && rate_override.is_none() {
        report.notes.push(format!(
            "{path}fps {fps} was read as exactly {rate} ({} fps); frame k keeps its number.",
            crate::js::number_text(rate.as_f64())
        ));
        report.reference_fps = Some(fps);
    }
    let mut dims = |key: &str, f: &mut Fields| -> Result<u32> {
        let n = f.f64(key).filter(|n| *n > 0.0).ok_or_else(bad)?;
        if n > MAX_FRAME_SIDE as f64 {
            return fail(
                Code::UnsupportedFrameSize,
                format!(
                    "A {key} of {} pixels is not supported: Splice reads frames up to {MAX_FRAME_SIDE} pixels a side.",
                    crate::js::number_text(n)
                ),
            );
        }
        if n.fract() != 0.0 {
            report.notes.push(format!("{path}: {key} {n} was rounded to {}.", n.round()));
        }
        Ok(n.round() as u32)
    };
    let width = dims("width", &mut f)?;
    let height = dims("height", &mut f)?;
    let literal = rate_override.is_none() && is_literal(fps, rate);
    let mut ctx = Ctx { fps, rate, report, literal };
    let prefix = if path.is_empty() { String::new() } else { format!("{path}.") };
    let name = f.string("name").ok_or_else(bad)?;
    let media_values = f.array("media").ok_or_else(bad)?;
    let clip_values = f.array("clips").ok_or_else(bad)?;
    let mut media_list = Vec::with_capacity(media_values.len());
    for item in media_values {
        media_list.push(Arc::new(media(item, &mut ctx, depth, &prefix)?));
    }
    let mut clips = Vec::with_capacity(clip_values.len());
    for (i, item) in clip_values.into_iter().enumerate() {
        clips.push(Arc::new(clip(item, &mut ctx, i, &prefix)?));
    }
    let track_state: Option<BTreeMap<String, TrackState>> = f.typed("trackState");
    let track_mix = f
        .object("trackMix")
        .map(|m| m.extra().into_iter().map(|(k, v)| (k, track_mix(v, &mut ctx))).collect::<BTreeMap<_, _>>());
    let marks = f.object("marks").map(|mut m| Marks {
        // Marks are on the frame grid except a mark set from a sound clip between frames
        // (`markClip` takes the clip's start as it is): kept exact.
        mark_in: m.timeline_exact("in", &mut ctx),
        mark_out: m.timeline_exact("out", &mut ctx),
        extra: m.extra(),
    });
    let markers = f.array("markers").map(|list| markers(list, &mut ctx, &format!("{prefix}markers"), true));
    let captions = f.array("captions").map(|list| {
        list.into_iter()
            .map(|c| {
                let mut c = Fields::new(c, "");
                Caption {
                    id: c.string("id"),
                    text: c.string("text").unwrap_or_default(),
                    start: c.f64("start").and_then(|t| ctx.caption(t)).unwrap_or(Time::ZERO),
                    duration: c.f64("duration").and_then(|t| ctx.caption(t)).unwrap_or(Time::ZERO),
                    extra: c.extra(),
                }
            })
            .collect()
    });
    let mut project = Project {
        schema_version: SCHEMA_VERSION,
        name,
        width,
        height,
        frame_rate: rate,
        start_timecode: f.int("startTimecode"),
        drop_frame: f.bool("dropFrame"),
        track_counts: f.typed("trackCounts"),
        track_state,
        track_mix,
        master_fx: f.typed("masterFx"),
        marks,
        markers,
        captions,
        bins: f.strings("bins"),
        premiere_sequences: f.strings("premiereSequences"),
        compatibility_warnings: f.strings("compatibilityWarnings"),
        media: media_list,
        clips: crate::clips::Clips::from_vec(clips),
        duration: None,
        extra: Map::new(),
    };
    project.duration = f.f64("duration").map(|d| ctx.timeline_exact(d, "duration"));
    if let Some(version) = f.map.shift_remove("schemaVersion") {
        ctx.report.notes.push(format!(
            "{path}schemaVersion {version} was ignored: this file has the reference shape, so it was read as a reference project."
        ));
    }
    project.extra = f.extra();
    merge_title_track_states(&mut project);
    Ok(project)
}

/// `normalizeTimecodeSettings`: a start timecode stored as text (older builds) becomes a frame
/// count; a fractional count rounds; a count past 24 hours wraps. The reference converts
/// rather than refuses, adding a compatibility warning when the text was not a timecode.
pub fn normalize_timecode_settings(value: &mut Value, depth: usize) {
    let Some(object) = value.as_object_mut() else { return };
    if depth > 8 {
        return;
    }
    let fps = object.get("fps").and_then(Value::as_f64).unwrap_or(f64::NAN);
    let rate = FrameRate::from_fps(fps);
    let drop_rate = rate.is_some_and(|r| r.is_drop_frame_rate())
        && (fps - 30000.0 / 1001.0).abs().min((fps - 60000.0 / 1001.0).abs()) < 0.001;
    if let Some(label) = object.get("startTimecode").and_then(Value::as_str).map(|s| s.trim().to_owned()) {
        let drop = if drop_rate {
            Some(object.get("dropFrame").and_then(Value::as_bool).unwrap_or_else(|| label.contains(';')))
        } else {
            None
        };
        let frames = match (label.is_empty(), rate) {
            (true, _) => Ok(0),
            (false, Some(r)) => timecode::parse(&label, r, drop == Some(true)),
            (false, None) => Err(timecode::TimecodeError("That timecode is out of range.".into())),
        };
        let frames = match frames {
            Ok(n) => n,
            Err(error) => {
                let start_frame =
                    object.get("startFrame").and_then(Value::as_f64).filter(|n| n.fract() == 0.0 && *n >= 0.0);
                let n = start_frame.unwrap_or(0.0) as i64;
                let shown = if fps.is_finite() && fps > 0.0 { fps } else { 30.0 };
                let shown_rate = FrameRate::from_fps(shown).unwrap_or(FrameRate::whole(30).expect("30"));
                let now = timecode::format(n, shown_rate, drop == Some(true));
                let label40: String = label.chars().take(40).collect();
                let fixed = format!("{shown:.3}");
                let rate_text = fixed.trim_end_matches('0').trim_end_matches('.');
                let note = format!(
                    "The stored start timecode \"{label40}\" is not a valid timecode at {rate_text} fps ({}). The sequence starts at {now}; change it in Sequence settings.",
                    error.0.trim_end_matches('.')
                );
                let warnings = object.entry("compatibilityWarnings").or_insert_with(|| Value::Array(Vec::new()));
                if !warnings.is_array() {
                    *warnings = Value::Array(Vec::new());
                }
                warnings.as_array_mut().expect("array").push(Value::String(note));
                n
            }
        };
        object.insert("startTimecode".into(), Value::from(frames));
        if let Some(drop) = drop {
            object.entry("dropFrame").or_insert(Value::Bool(drop));
        }
    } else if let Some(n) = object.get("startTimecode").and_then(Value::as_f64)
        && n.fract() != 0.0
    {
        object.insert("startTimecode".into(), Value::from(round_half_up(n).max(0.0) as i64));
    }
    if fps.is_finite() && fps > 0.0 {
        // (A rate too large for a day's frames to count is left for the rate checks to refuse.)
        let day = (24 * 3600_i64).saturating_mul(fps.ceil() as i64);
        if let Some(n) = object.get("startTimecode").and_then(Value::as_i64).filter(|n| *n >= day) {
            object.insert("startTimecode".into(), Value::from(n % day));
        }
    }
    if object.get("startTimecode").is_some_and(Value::is_null) {
        object.shift_remove("startTimecode");
    }
    if let Some(Value::Array(media)) = object.get_mut("media") {
        for item in media {
            if let Some(nested) = item.get_mut("nestedProject") {
                normalize_timecode_settings(nested, depth + 1);
            }
        }
    }
}

/// `mergeTitleTrackStates`: older projects gave a title lane its own lock or visibility; fold
/// `title:N` into `video:N` (locked or hidden if either was, sync-locked only if both were).
pub fn merge_title_track_states(project: &mut Project) {
    let Some(states) = project.track_state.as_mut() else { return };
    let titles: Vec<String> = states.keys().filter(|k| k.starts_with("title:")).cloned().collect();
    for key in titles {
        let video_key = format!("video:{}", &key[6..]);
        let title = states.remove(&key).expect("present");
        let existing = states.get(&video_key).cloned();
        let video = existing.clone().unwrap_or_default();
        let locked = title.locked == Some(true) || video.locked == Some(true);
        let sync = title.sync_locked != Some(false) && video.sync_locked != Some(false);
        let hidden = title.hidden == Some(true) || video.hidden == Some(true);
        let merged = TrackState {
            locked: Some(locked),
            sync_locked: Some(sync),
            hidden: hidden.then_some(true),
            extra: Map::new(),
        };
        if locked || !sync || hidden || existing.is_some() {
            states.insert(video_key, merged);
        }
    }
}

/// Open a reference project (the parsed `.splice.json`): normalize its timecode settings,
/// validate it as the reference does, and migrate it to exact time.
pub fn import_reference(value: &Value, options: ImportOptions) -> Result<Imported> {
    let mut value = value.clone();
    normalize_timecode_settings(&mut value, 0);
    if options.validate {
        crate::validate::project(&value)?;
    }
    let mut report = MigrationReport::default();
    let mut project = project_value(value, &mut report, "", 0, options.rate)?;
    crate::luts::share(&mut project);
    Ok(Imported { project, report })
}

// ------------------------------------------------------------------ writing

fn num(n: f64) -> Value {
    if n.fract() == 0.0 && n.abs() < 9e15 {
        Value::from(n as i64)
    } else {
        Number::from_f64(n).map(Value::Number).unwrap_or(Value::Null)
    }
}

struct Out<'a> {
    map: Map<String, Value>,
    fps: f64,
    rate: FrameRate,
    extra: &'a Extra,
}

impl<'a> Out<'a> {
    fn new(project: &Project, extra: &'a Extra) -> Out<'a> {
        Out { map: Map::new(), fps: project.frame_rate.as_f64(), rate: project.frame_rate, extra }
    }
    fn with(fps: f64, rate: FrameRate, extra: &'a Extra) -> Out<'a> {
        Out { map: Map::new(), fps, rate, extra }
    }
    fn put(&mut self, key: &str, value: Value) {
        self.map.insert(key.to_owned(), value);
    }
    fn opt<T: serde::Serialize>(&mut self, key: &str, value: &Option<T>) {
        if let Some(v) = value {
            self.put(key, serde_json::to_value(v).expect("serializable"));
        }
    }
    fn f64(&mut self, key: &str, value: Option<f64>) {
        if let Some(v) = value {
            self.put(key, num(v));
        }
    }
    /// A frame position as the reference stores it, `k / fps`.
    fn frame_value(&self, t: Time) -> Value {
        let k = self.rate.frame_round(t);
        if self.rate.frames(k) == t { num(k as f64 / self.fps) } else { num(t.as_secs_f64()) }
    }
    fn timeline(&mut self, key: &str, value: Option<Time>) {
        if let Some(t) = value {
            let v = self.frame_value(t);
            self.put(key, v);
        }
    }
    fn source(&mut self, key: &str, value: Option<Time>) {
        if let Some(t) = value {
            let v = self.frame_value(t);
            self.put(key, v);
        }
    }
    fn finish(mut self) -> Value {
        for (key, value) in self.extra {
            let key = key.strip_prefix(KEPT_PREFIX).unwrap_or(key);
            if !self.map.contains_key(key) {
                self.map.insert(key.to_owned(), value.clone());
            }
        }
        Value::Object(self.map)
    }
}

fn clock_value(c: &Clock, fps: f64, rate: FrameRate) -> Value {
    let mut o = Out::with(fps, rate, &c.extra);
    o.source("origin", Some(c.origin));
    o.put("rate", num(c.rate));
    o.source("duration", Some(c.duration));
    o.finish()
}

fn keyframes_value(k: &Keyframes, fps: f64, rate: FrameRate) -> Value {
    let mut map = Map::new();
    for (key, points) in k {
        let list = points
            .iter()
            .map(|p| {
                let mut o = Out::with(fps, rate, &p.extra);
                o.source("time", Some(p.time));
                o.put("value", num(p.value));
                o.opt("interp", &p.interp);
                o.opt("inHandle", &p.in_handle);
                o.opt("outHandle", &p.out_handle);
                o.opt("ease", &p.ease);
                o.finish()
            })
            .collect();
        map.insert(key.clone(), Value::Array(list));
    }
    Value::Object(map)
}

/// One clip in the reference shape.
pub fn clip_json(c: &Clip, project: &Project) -> Value {
    clip_value(c, project)
}

fn clip_value(c: &Clip, project: &Project) -> Value {
    let mut o = Out::new(project, &c.extra);
    o.put("id", Value::String(c.id.to_string()));
    o.opt("mediaId", &c.media_id);
    o.put("type", Value::String(c.kind.as_str().to_owned()));
    o.put("track", Value::from(c.track.signed()));
    o.timeline("start", Some(c.start));
    o.timeline("duration", Some(c.duration));
    o.source("in", Some(c.source_in));
    o.opt("title", &c.title);
    o.opt("titleStyle", &c.title_style);
    // The reference refuses keyframes it does not know: the secondaries' and the tone's go with
    // their colour, the blur's, sharpening's and grain's with those.
    let keys = |k: &Keyframes| keyframes_value(k, project.frame_rate.as_f64(), project.frame_rate);
    let of = |own: &dyn Fn(&str) -> bool| {
        let k = c.keyframes.as_ref()?.iter().filter(|(n, _)| own(n));
        let k: Keyframes = k.map(|(n, l)| (n.clone(), l.clone())).collect();
        (!k.is_empty()).then_some(k)
    };
    let (secondary, finishing) =
        (of(&|n| n.starts_with(crate::secondary::PREFIX)), of(&|n| n.starts_with(crate::finish::PREFIX)));
    let tone = of(&crate::grade::is_key);
    let known = (secondary.is_some() || finishing.is_some() || tone.is_some()).then(|| {
        let own = |n: &str| {
            n.starts_with(crate::secondary::PREFIX) || n.starts_with(crate::finish::PREFIX) || crate::grade::is_key(n)
        };
        let k = c.keyframes.iter().flatten().filter(|(n, _)| !own(n));
        k.map(|(n, l)| (n.clone(), l.clone())).collect::<Keyframes>()
    });
    let keyed = secondary.is_some() || tone.is_some();
    let bare = (keyed && c.color.is_none()).then(ClipColor::default);
    if let Some(color) = c.color.as_ref().or(bare.as_ref()) {
        let mut co = Out::new(project, &color.extra);
        co.f64("brightness", color.brightness);
        co.f64("contrast", color.contrast);
        co.f64("saturation", color.saturation);
        co.f64("exposure", color.exposure);
        co.f64("temperature", color.temperature);
        co.f64("tint", color.tint);
        co.f64("highlights", color.highlights);
        co.f64("shadows", color.shadows);
        co.f64("whites", color.whites);
        co.f64("blacks", color.blacks);
        co.f64("vibrance", color.vibrance);
        co.opt("grade", &color.grade);
        co.opt("lut", &color.lut);
        co.f64("lutIntensity", color.lut_intensity);
        co.opt("secondaries", &color.secondaries);
        if let Some(secondary) = &secondary {
            co.put(crate::secondary::REFERENCE_KEYS, keys(secondary));
        }
        if let Some(tone) = &tone {
            co.put(crate::grade::REFERENCE_KEYS, keys(tone));
        }
        o.put("color", co.finish());
    }
    o.f64("volume", c.volume);
    o.f64("pan", c.pan);
    o.f64("opacity", c.opacity);
    o.opt("transform", &c.transform);
    o.opt("transition", &c.transition);
    o.source("transitionDuration", c.transition_duration);
    o.source("transitionBefore", c.transition_before);
    o.opt("transitionMatchName", &c.transition_match_name);
    o.opt("transitionStyle", &c.transition_style);
    for (key, clock) in
        [("transitionClock", &c.transition_clock), ("pictureDip", &c.picture_dip), ("fadeClock", &c.fade_clock)]
    {
        if let Some(clock) = clock {
            o.put(key, clock_value(clock, project.frame_rate.as_f64(), project.frame_rate));
        }
    }
    o.source("fadeIn", c.fade_in);
    o.source("fadeOut", c.fade_out);
    o.opt("audioTransition", &c.audio_transition);
    o.opt("linkGroup", &c.link_group);
    o.opt("enabled", &c.enabled);
    o.opt("embeddedAudio", &c.embedded_audio);
    o.f64("speed", c.speed);
    o.opt("reverse", &c.reverse);
    o.opt("multicamAngle", &c.multicam_angle);
    o.opt("multicamAudioAngle", &c.multicam_audio_angle);
    o.opt("colorLabel", &c.color_label);
    if let Some(list) = &c.markers {
        let v = markers_value(list, &o, false);
        o.put("markers", v);
    }
    match (&c.keyframes, &known) {
        (_, Some(known)) if known.is_empty() => {}
        (_, Some(known)) => o.put("keyframes", keys(known)),
        (Some(k), None) => o.put("keyframes", keys(k)),
        (None, None) => {}
    }
    o.opt("effects", &c.effects);
    let bare = finishing.as_ref().filter(|_| c.finish.is_none()).map(|_| crate::finish::Finish::default());
    if let Some(finish) = c.finish.as_ref().or(bare.as_ref()) {
        let mut fo = Out::new(project, &finish.extra);
        fo.opt("blur", &finish.blur);
        fo.opt("sharpen", &finish.sharpen);
        fo.opt("grain", &finish.grain);
        fo.opt("flip", &finish.flip);
        fo.opt("lens", &finish.lens);
        fo.opt("lumaKey", &finish.luma_key);
        fo.opt("mosaic", &finish.mosaic);
        fo.opt("glow", &finish.glow);
        fo.opt("vignette", &finish.vignette);
        fo.opt("shadow", &finish.shadow);
        if let Some(k) = &finishing {
            fo.put(crate::finish::REFERENCE_KEYS, keys(k));
        }
        o.put("finish", fo.finish());
    }
    o.opt("denoise", &c.denoise);
    o.opt("camera", &c.camera);
    o.opt("placed", &c.placed);
    o.opt("cornerPin", &c.corner_pin);
    o.opt("follow", &c.follow);
    o.opt("rawSettings", &c.raw_settings);
    o.opt("audioFx", &c.audio_fx);
    o.opt("separate", &c.separate);
    o.opt("channelMap", &c.channel_map);
    o.opt("audioStream", &c.audio_stream);
    o.opt("nestedSequence", &c.nested_sequence);
    o.opt("premiereTrack", &c.premiere_track);
    o.opt("premiereIndex", &c.premiere_index);
    o.opt("nativeTimeRemap", &c.native_time_remap);
    o.finish()
}

/// One media item in the reference shape.
pub fn media_json(m: &Media, project: &Project) -> Value {
    media_value(m, project)
}

fn media_value(m: &Media, project: &Project) -> Value {
    let mut o = Out::new(project, &m.extra);
    o.put("id", Value::String(m.id.to_string()));
    o.put("name", Value::String(m.name.clone()));
    o.put("src", Value::String(m.src.clone()));
    o.put("type", Value::String(m.kind.as_str().to_owned()));
    o.source("duration", Some(m.duration));
    o.opt("still", &m.still);
    o.opt("offline", &m.offline);
    o.opt("audioChannels", &m.audio_channels);
    o.opt("audioStreams", &m.audio_streams);
    o.opt("audioStream", &m.audio_stream);
    o.f64("fps", m.fps);
    o.opt("raw", &m.raw);
    if let Some(mc) = &m.multicam {
        let mut mo = Out::new(project, &mc.extra);
        let angles = mc
            .angles
            .iter()
            .map(|a| {
                let mut ao = Out::new(project, &a.extra);
                ao.put("mediaId", Value::String(a.media_id.to_string()));
                ao.source("offset", a.offset);
                ao.source("in", a.source_in);
                ao.source("duration", a.duration);
                ao.finish()
            })
            .collect();
        mo.put("angles", Value::Array(angles));
        mo.opt("audioMode", &mc.audio_mode);
        mo.opt("audioAngle", &mc.audio_angle);
        o.put("multicam", mo.finish());
    }
    o.opt("parentMediaId", &m.parent_media_id);
    o.source("subclipIn", m.subclip_in);
    o.source("subclipOut", m.subclip_out);
    o.opt("subclipLimits", &m.subclip_limits);
    if let Some(nested) = &m.nested_project {
        o.put("nestedProject", export_reference(nested));
    }
    o.opt("nestedSequence", &m.nested_sequence);
    if let Some(marks) = &m.source_marks {
        let mut so = Out::new(project, &marks.extra);
        so.source("in", marks.mark_in);
        so.source("out", marks.mark_out);
        o.put("sourceMarks", so.finish());
    }
    o.opt("sourceAudioStream", &m.source_audio_stream);
    o.opt("colorMatrix", &m.color_matrix);
    o.opt("adjustment", &m.adjustment);
    o.opt("inputLut", &m.input_lut);
    o.opt("inputColor", &m.input_color);
    o.opt("nativeGenerator", &m.native_generator);
    o.opt("bin", &m.bin);
    o.opt("colorLabel", &m.color_label);
    o.opt("path", &m.path);
    o.opt("thumb", &m.thumb);
    o.opt("originalSrc", &m.original_src);
    o.finish()
}

fn automation_value(points: &[AutomationPoint]) -> Value {
    Value::Array(
        points
            .iter()
            .map(|p| {
                let mut map = Map::new();
                map.insert("time".into(), num(p.time.as_secs_f64()));
                map.insert("value".into(), num(p.value));
                if let Some(e) = p.ease {
                    map.insert("ease".into(), Value::Bool(e));
                }
                for (k, v) in &p.extra {
                    map.entry(k.strip_prefix(KEPT_PREFIX).unwrap_or(k).to_owned()).or_insert_with(|| v.clone());
                }
                Value::Object(map)
            })
            .collect(),
    )
}

/// The project in the reference's JSON shape (float seconds, no version), for the reference
/// application to open.
pub fn export_reference(project: &Project) -> Value {
    let mut o = Out::new(project, &project.extra);
    o.put("name", Value::String(project.name.clone()));
    o.put("width", Value::from(project.width));
    o.put("height", Value::from(project.height));
    o.put("fps", num(project.frame_rate.as_f64()));
    o.opt("startTimecode", &project.start_timecode);
    o.opt("dropFrame", &project.drop_frame);
    o.opt("trackCounts", &project.track_counts);
    o.opt("trackState", &project.track_state);
    if let Some(mixes) = &project.track_mix {
        let mut map = Map::new();
        for (key, mix) in mixes {
            let mut mo = Out::new(project, &mix.extra);
            mo.f64("gain", mix.gain);
            mo.f64("pan", mix.pan);
            mo.opt("mute", &mix.mute);
            mo.opt("solo", &mix.solo);
            mo.opt("outputStages", &mix.output_stages);
            mo.opt("fx", &mix.fx);
            if let Some(k) = &mix.keyframes {
                let mut ko = Out::new(project, &k.extra);
                if let Some(v) = &k.volume {
                    ko.put("volume", automation_value(v));
                }
                if let Some(p) = &k.pan {
                    ko.put("pan", automation_value(p));
                }
                mo.put("keyframes", ko.finish());
            }
            mo.opt("route", &mix.route);
            mo.opt("channels", &mix.channels);
            mo.opt("stem", &mix.stem);
            map.insert(key.clone(), mo.finish());
        }
        o.put("trackMix", Value::Object(map));
    }
    o.opt("masterFx", &project.master_fx);
    if let Some(marks) = &project.marks {
        let mut mo = Out::new(project, &marks.extra);
        mo.timeline("in", marks.mark_in);
        mo.timeline("out", marks.mark_out);
        o.put("marks", mo.finish());
    }
    if let Some(markers) = &project.markers {
        let v = markers_value(markers, &o, true);
        o.put("markers", v);
    }
    if let Some(captions) = &project.captions {
        let list = captions
            .iter()
            .map(|c| {
                let mut co = Out::new(project, &c.extra);
                co.opt("id", &c.id);
                co.put("text", Value::String(c.text.clone()));
                co.put("start", num(c.start.as_secs_f64()));
                co.put("duration", num(c.duration.as_secs_f64()));
                co.finish()
            })
            .collect();
        o.put("captions", Value::Array(list));
    }
    o.opt("bins", &project.bins);
    o.opt("premiereSequences", &project.premiere_sequences);
    o.opt("compatibilityWarnings", &project.compatibility_warnings);
    o.put("media", Value::Array(project.media.iter().map(|m| media_value(m, project)).collect()));
    o.put("clips", Value::Array(project.clips.iter().map(|c| clip_value(c, project)).collect()));
    if let Some(d) = project.duration {
        let v = o.frame_value(d);
        o.put("duration", v);
    }
    o.finish()
}

/// What a saved project says it was written by: the version of Splice.
const WRITTEN_BY: &str = "writtenBy";

/// Whether `version` (as [`save_native`] writes it) is that of a newer Splice than this one. What is
/// not a version is not.
pub fn is_newer(version: &str) -> bool {
    /// The numbers, then what a pre-release adds; the release comes after its pre-releases.
    fn parts(v: &str) -> Option<([u64; 3], bool, Vec<u64>)> {
        let v = v.split('+').next()?;
        let (numbers, pre) = v.split_once('-').map_or((v, None), |(n, p)| (n, Some(p)));
        let mut n = numbers.split('.').map(|n| n.parse().ok());
        let three = [n.next()??, n.next()??, n.next()??];
        // (alpha, beta and rc are in the order of their first letters.)
        let word = |w: &str| w.parse().unwrap_or_else(|_| u64::from(w.bytes().next().unwrap_or(0)));
        Some((three, pre.is_none(), pre.into_iter().flat_map(|p| p.split('.')).map(word).collect()))
    }
    parts(version).zip(parts(env!("CARGO_PKG_VERSION"))).is_some_and(|(that, this)| that > this)
}

/// The project in the native versioned format, pretty-printed.
pub fn save_native(project: &Project) -> String {
    let mut p = project.clone();
    p.schema_version = SCHEMA_VERSION;
    let version = [env!("CARGO_PKG_VERSION"), crate::upright::SINCE].concat();
    p.extra.insert(WRITTEN_BY.into(), version.into());
    serde_json::to_string_pretty(&p).expect("serializable")
}

/// One step of the native format's migration chain: upgrade `value` (at version `from`) to
/// `from + 1`. Each step is a pure JSON transformation, so old files open under every newer
/// version.
fn upgrade_step(value: &mut Value, from: u32) -> Result<()> {
    match from {
        // v1 → v2: the tick grew from 1/70,560,000 s to 1/282,240,000 s (times are stored as
        // exact rationals, so none changes), and the model keeps one rate: the float `fps` beside
        // `frameRate` goes.
        1 => {
            // This level only: each nested sequence is upgraded from its own version.
            if let Some(o) = value.as_object_mut() {
                o.shift_remove("fps");
            }
            Ok(())
        }
        other => fail(Code::Unreadable, format!("There is no upgrade from project format {other}.")),
    }
}

/// The checks every native open runs: the reference's `validateProject` (on the project in the
/// reference shape) and the timeline invariants every edit keeps, which a hand-edited or damaged
/// file might not: no two clips overlapping on a lane, picture and title positions on the frame
/// grid.
pub fn validate_native(project: &Project) -> Result<()> {
    let rate = project.frame_rate;
    check_project_rate(rate.as_f64())?;
    let project = &*crate::luts::checked(project);
    crate::validate::project(&export_reference(project))?;
    for clip in &project.clips {
        check_native_clip(rate, clip)?;
    }
    let mut lanes: std::collections::HashMap<Lane, Vec<&Clip>> = std::collections::HashMap::new();
    for clip in &project.clips {
        lanes.entry(clip.lane()).or_default().push(clip);
    }
    for (lane, mut list) in lanes {
        list.sort_by_key(|c| c.start);
        let mut clips = list.into_iter();
        let Some(mut furthest) = clips.next() else { continue };
        for clip in clips {
            // Only one prior clip can reach past this start by more than the tolerance:
            // two such clips would already have overlapped each other.
            if crate::edit::checks::same_lane_overlap(furthest, clip) {
                return Err(ModelError::new(
                    Code::Overlap,
                    format!(
                        "Clips {} and {} overlap on {} track {}.",
                        furthest.id,
                        clip.id,
                        if lane.is_audio() { "audio" } else { "video" },
                        lane.index()
                    ),
                )
                .at_clip(&clip.id));
            }
            if clip.end() > furthest.end() {
                furthest = clip;
            }
        }
    }
    for item in &project.media {
        if let Some(nested) = &item.nested_project {
            validate_native(nested)?;
        }
    }
    Ok(())
}

/// The rules a native project adds to `validateProject` for one clip: its track exists and
/// suits its kind, its volume is finite when set, and pictures and titles sit on the frame grid.
/// Both the edit gate and [`validate_native`] use these rules.
pub(crate) fn check_native_clip(rate: FrameRate, clip: &Clip) -> Result<()> {
    // JSON represents a non-finite float as null, which is also a valid default volume.
    if clip.volume.is_some_and(|gain| !gain.is_finite()) {
        return Err(ModelError::invalid_clip_volume(&clip.id));
    }
    check_track(&clip.id, &clip.kind, f64::from(clip.track.signed()))?;
    if clip.kind != ClipKind::Audio && !(rate.is_on_grid(clip.start) && rate.is_on_grid(clip.duration)) {
        return Err(ModelError::new(
            Code::OffGrid,
            format!("Clip {} is not on the {rate} fps frame grid ({} + {} s).", clip.id, clip.start, clip.duration),
        )
        .at_clip(&clip.id));
    }
    Ok(())
}

/// Open a project in the native format: check its version, upgrade it through the migration
/// chain, read it, and validate it ([`validate_native`]). One that cannot be read and was written by
/// a newer Splice is said to be that.
pub fn open_native(text: &str) -> Result<Project> {
    let mut value: Value = serde_json::from_str(text).map_err(|e| ModelError::new(Code::Unreadable, e.to_string()))?;
    if value.get("schemaVersion").is_none() {
        return fail(Code::Unreadable, "Not a native Splice project (no schemaVersion).");
    }
    let written = value.as_object_mut().and_then(|o| {
        let written = o.shift_remove(WRITTEN_BY);
        crate::upright::mark(o, written.as_ref());
        written
    });
    read_native(value).map_err(|e| match written.as_ref().and_then(Value::as_str).filter(|v| is_newer(v)) {
        Some(v) if e.code != Code::NewerProject => ModelError::new(
            Code::NewerProject,
            format!(
                "This project was made with a newer Splice ({}) and uses something this one ({}) does not have. \
                 Update Splice to open it. ({})",
                v.split('+').next().unwrap_or(v),
                env!("CARGO_PKG_VERSION"),
                e.message
            ),
        ),
        _ => e,
    })
}

fn read_native(mut value: Value) -> Result<Project> {
    upgrade_project(&mut value, "", None)?;
    let mut project: Project =
        serde_json::from_value(value).map_err(|e| ModelError::new(Code::Unreadable, e.to_string()))?;
    crate::luts::share(&mut project);
    validate_native(&project)?;
    Ok(project)
}

/// Check one project's format version (the root's, or a nested sequence's: each carries its
/// own; a nested one without inherits its parent's), upgrade it through the chain, then its
/// nested sequences, and name a clip whose track does not exist.
fn upgrade_project(value: &mut Value, path: &str, inherited: Option<u32>) -> Result<()> {
    let version = match (value.get("schemaVersion"), inherited) {
        (None, Some(v)) => v,
        (None, None) => return fail(Code::Unreadable, "Not a native Splice project (no schemaVersion)."),
        (Some(v), _) => v.as_u64().and_then(|n| u32::try_from(n).ok()).ok_or_else(|| {
            ModelError::new(Code::Unreadable, format!("{path}schemaVersion {v} is not a project format number."))
        })?,
    };
    if version == 0 {
        return fail(Code::Unreadable, format!("{path}schemaVersion 0 is not a project format (formats start at 1)."));
    }
    if version > SCHEMA_VERSION {
        let what =
            format!("{path}This project was saved by a newer Splice (format {version}). Update Splice to open it.");
        return fail(Code::NewerProject, what);
    }
    for from in version..SCHEMA_VERSION {
        upgrade_step(value, from)?;
    }
    value["schemaVersion"] = Value::from(SCHEMA_VERSION);
    // A track that does not exist cannot be read into a `TrackRef`; say which clip has it.
    for (i, c) in value.get("clips").and_then(Value::as_array).into_iter().flatten().enumerate() {
        let (Some(track), Ok(kind)) = (
            c.get("track").and_then(Value::as_f64),
            serde_json::from_value::<ClipKind>(c.get("type").cloned().unwrap_or_default()),
        ) else {
            continue;
        };
        let id = c.get("id").and_then(Value::as_str).map_or_else(|| i.to_string(), str::to_owned);
        check_track(&id, &kind, track)?;
    }
    if let Some(Value::Array(media)) = value.get_mut("media") {
        for (i, item) in media.iter_mut().enumerate() {
            let id = item.get("id").and_then(Value::as_str).map_or_else(|| i.to_string(), str::to_owned);
            if let Some(nested) = item.get_mut("nestedProject").filter(|n| n.is_object()) {
                upgrade_project(nested, &format!("{path}media[{id}].nestedProject: "), Some(version))?;
            }
        }
    }
    Ok(())
}

/// Open either format: a native project (with `schemaVersion`) as is, a reference project by
/// migrating it.
pub fn open_any(text: &str) -> Result<Imported> {
    let value: Value = serde_json::from_str(text).map_err(|e| ModelError::new(Code::Unreadable, e.to_string()))?;
    if value.get("schemaVersion").is_some() {
        return Ok(Imported { project: open_native(text)?, report: MigrationReport::default() });
    }
    import_reference(&value, ImportOptions::default())
}
