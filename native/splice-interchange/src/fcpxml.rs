//! FCPXML 1.10 export and FCPXML 1.9-1.11 import (the reference's `interchange/fcpxml.py`).
//!
//! Layout follows what DaVinci Resolve writes and imports: the picture on V1 is the primary
//! storyline (`spine`) with `gap` elements for holes, so the storyline runs from the first to the
//! last frame; every other track is anchored to it at a fixed lane (V2 is lane 1, A1 is lane -1).
//! A track that carries transitions becomes a secondary storyline (`spine lane="N"`), the only
//! place FCPXML allows a transition off V1. Clips abut at the cut; a `transition` overlaps the
//! media beyond each clip, and its `offset` is the cut minus the frames before it (Splice's
//! `transitionBefore`).
//!
//! Time: spine offsets count from the sequence's `tcStart`. Every clip's local time starts at its
//! `start`, its asset's start (the file's embedded start timecode) plus the source in point.
//! Retimed clips keep the same linear local time and add a two-point `timeMap`. A secondary
//! storyline has no `start`, so its children count from 0. All times are exact rationals.

use num_bigint::BigInt;
use num_traits::{Signed, ToPrimitive, Zero};
use serde_json::{Map, Value};
use splice_model::edit::titles::{StyleOf, left_out};

use crate::budget::Budget;
use crate::cut::{Cut, Event, InterchangeError, Marker, Result, Transform, clip_marker_span};
use crate::media::{self, MediaRoots};
use crate::project::{self, StartFrames, Timeline};
use crate::py::{self, get, jf};
use crate::ratio::{self, Q, q, qr};
use crate::timecode::{self, fcpxml_time, parse_fcpxml_time};
use crate::xml::{self, Element};

/// The version written.
pub const VERSION: &str = "1.10";
/// The versions read without a warning.
pub const READ_VERSIONS: [&str; 3] = ["1.9", "1.10", "1.11"];
const HEADER: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE fcpxml>\n";
const CROSS_DISSOLVE: (&str, &str) = ("Cross Dissolve", "FxPlug:4731E73A-8DAC-4113-9A30-AE85B1761265");
const AUDIO_CROSSFADE: (&str, &str) = ("Audio Crossfade", "FFAudioTransition");
const BASIC_TITLE: (&str, &str) =
    ("Basic Title", ".../Titles.localized/Bumper:Opener.localized/Basic Title.localized/Basic Title.moti");
const SILENT_DB: f64 = -96.0;
const REEL_KEY: &str = "com.apple.proapps.studio.reel";
const SPLICE_KEY: &str = "com.splice.";
const FORMAT: &str = "FCPXML";

fn size_name(width: i64, height: i64) -> Option<&'static str> {
    match (width, height) {
        (1280, 720) => Some("720p"),
        (1920, 1080) => Some("1080p"),
        (3840, 2160) => Some("2160p"),
        _ => None,
    }
}

fn rate_suffix(rate: &Q) -> Option<&'static str> {
    [
        (qr(24000, 1001), "2398"),
        (q(24), "24"),
        (q(25), "25"),
        (qr(30000, 1001), "2997"),
        (q(30), "30"),
        (q(50), "50"),
        (qr(60000, 1001), "5994"),
        (q(60), "60"),
    ]
    .into_iter()
    .find(|(r, _)| r == rate)
    .map(|(_, s)| s)
}

/// Shortest exact decimal text, never exponent form (`format(Decimal(repr(x)), 'f')`, trailing
/// zeros dropped).
pub fn number(value: f64) -> String {
    if value.is_nan() {
        return "NaN".into();
    }
    if value.is_infinite() {
        return if value > 0.0 { "Infinity".into() } else { "-Infinity".into() };
    }
    let text = py::repr(value);
    let negative = text.starts_with('-');
    let digits_part = text.trim_start_matches('-');
    let decimal = ratio::parse_decimal(digits_part).unwrap_or_default();
    let mut out = decimal_text(&decimal);
    if out.contains('.') {
        out = out.trim_end_matches('0').trim_end_matches('.').to_string();
    }
    if negative && out != "0" && !out.is_empty() {
        out = format!("-{out}");
    }
    if out.is_empty() || out == "-0" { "0".into() } else { out }
}

/// A terminating decimal rational as positional text.
fn decimal_text(value: &Q) -> String {
    let mut den = value.denom().clone();
    let mut places = 0usize;
    let two = BigInt::from(2);
    let five = BigInt::from(5);
    let mut scale = BigInt::from(1);
    while (&den % &two).is_zero() || (&den % &five).is_zero() {
        if (&den % &two).is_zero() {
            den /= &two;
        } else {
            den /= &five;
        }
        places += 1;
        scale *= 10;
        if places > 2000 {
            break;
        }
    }
    let scaled = (value * ratio::qi(&scale)).to_integer().abs();
    let mut digits = scaled.to_string();
    if places == 0 {
        return digits;
    }
    if digits.len() <= places {
        digits = format!("{}{}", "0".repeat(places + 1 - digits.len()), digits);
    }
    let (whole, fraction) = digits.split_at(digits.len() - places);
    format!("{whole}.{fraction}")
}

fn db(percent: f64) -> String {
    if percent <= 0.0 {
        return format!("{}dB", number(SILENT_DB));
    }
    format!("{}dB", number(SILENT_DB.max(py::round_to(20.0 * (percent / 100.0).log10(), 6))))
}

/// The percent volume of an FCPXML gain (`-6dB`): 0 at -96 dB or below, at most 200.
pub fn percent(db_text: &str) -> std::result::Result<f64, String> {
    let stripped = py::strip(db_text);
    let stripped = stripped.strip_suffix("dB").unwrap_or(stripped);
    let value = py::float_text(py::strip(stripped))?;
    if !value.is_finite() {
        return Err("volume is not finite".into());
    }
    Ok(if value <= SILENT_DB { 0.0 } else { 200.0f64.min(py::round_to(100.0 * 10f64.powf(value.min(12.0) / 20.0), 3)) })
}

fn number_of(value: &Value, default: f64) -> f64 {
    py::finite(value).unwrap_or(default)
}

fn at(points: Option<&Vec<(i64, f64)>>, frame: i64, default: f64) -> f64 {
    let Some(points) = points.filter(|p| !p.is_empty()) else { return default };
    if frame <= points[0].0 {
        return points[0].1;
    }
    for pair in points.windows(2) {
        let ((t0, v0), (t1, v1)) = (pair[0], pair[1]);
        if frame <= t1 {
            return if t1 != t0 { v0 + (v1 - v0) * (frame - t0) as f64 / (t1 - t0) as f64 } else { v1 };
        }
    }
    points[points.len() - 1].1
}

fn first_line(text: &str) -> String {
    splitlines(text).into_iter().next().unwrap_or_else(|| "Title".to_string())
}

/// Python's `str.splitlines()`.
pub fn splitlines(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push(std::mem::take(&mut current));
            }
            '\n' | '\u{b}' | '\u{c}' | '\u{1c}' | '\u{1d}' | '\u{1e}' | '\u{85}' | '\u{2028}' | '\u{2029}' => {
                out.push(std::mem::take(&mut current));
            }
            c => current.push(c),
        }
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

// -- export ---------------------------------------------------------------------------------

struct Item {
    first: i64,
    start: Q,
    /// Index of the element among the main spine's children.
    index: usize,
}

/// A `format` resource: rate, width, height, still.
type FormatKey = (Option<Q>, Option<i64>, Option<i64>, bool);

struct Writer<'a> {
    cut: &'a Cut,
    rate: Q,
    ids: Vec<(&'static str, String)>,
    assets: Vec<(usize, String)>,
    formats: Vec<(FormatKey, String)>,
    styles: usize,
    added: Vec<String>,
    merged: Vec<(String, usize)>,
    absorbed: Vec<String>,
}

fn t(seconds: &Q, rate: &Q) -> Result<String> {
    Ok(fcpxml_time(seconds, Some(rate))?)
}

impl<'a> Writer<'a> {
    fn id(&self, key: &str) -> String {
        self.ids.iter().find(|(k, _)| *k == key).map(|(_, v)| v.clone()).unwrap_or_default()
    }

    fn t(&self, seconds: &Q) -> Result<String> {
        t(seconds, &self.rate)
    }

    fn frames(&self, count: i64) -> Q {
        q(count) / &self.rate
    }

    fn seq(&self, frame: i64) -> Result<String> {
        self.t(&self.frames(self.cut.tc_start + frame))
    }

    fn t_any(&self, seconds: &Q) -> Result<String> {
        self.t(&ratio::max(&Q::zero(), seconds))
    }

    fn note(&mut self, event: &Event, message: &str) {
        let label = self.cut.label(event);
        self.added.push(format!("{label}: {message}"));
    }

    fn partner(&self, event: &Event) -> Option<usize> {
        self.merged.iter().rev().find(|(id, _)| *id == event.id).map(|(_, i)| *i)
    }

    fn format(
        &mut self,
        resources: &mut Element,
        rate: Option<Q>,
        width: Option<i64>,
        height: Option<i64>,
        still: bool,
    ) -> Result<String> {
        let key = (rate.clone(), width, height, still);
        if let Some((_, rid)) = self.formats.iter().find(|(k, _)| *k == key) {
            return Ok(rid.clone());
        }
        let rid = format!("r{}", resources.children.len() + 1);
        let mut element = Element::new("format").with("id", rid.clone());
        if still {
            element.set("name", "FFVideoFormatRateUndefined");
        } else if let (Some(size), Some(suffix)) =
            (width.zip(height).and_then(|(w, h)| size_name(w, h)), rate.as_ref().and_then(rate_suffix))
        {
            element.set("name", format!("FFVideoFormat{size}{suffix}"));
        }
        if let Some(rate) = rate.as_ref().filter(|_| !still) {
            element.set("frameDuration", fcpxml_time(&(Q::from_integer(1.into()) / rate), Some(rate))?);
        }
        if let (Some(w), Some(h)) = (width.filter(|w| *w != 0), height.filter(|h| *h != 0)) {
            element.set("width", w.to_string());
            element.set("height", h.to_string());
        }
        element.set("colorSpace", "1-1-1 (Rec. 709)");
        resources.push(element);
        self.formats.push((key, rid.clone()));
        Ok(rid)
    }

    fn resources(&mut self, root: &mut Element) -> Result<()> {
        let mut resources = Element::new("resources");
        let cut = self.cut;
        let rid = self.format(&mut resources, Some(self.rate.clone()), Some(cut.width), Some(cut.height), false)?;
        self.ids.push(("format", rid));
        let events = &cut.events;
        let uses = [
            ("dissolve", events.iter().any(|e| e.transition.is_some() && e.kind != "audio"), CROSS_DISSOLVE),
            (
                "crossfade",
                events.iter().any(|e| e.transition.is_some() && (e.kind == "audio" || e.embedded_audio)),
                AUDIO_CROSSFADE,
            ),
            ("title", events.iter().any(|e| e.kind == "title"), BASIC_TITLE),
        ];
        for (key, used, (name, uid)) in uses {
            if used {
                let rid = format!("r{}", resources.children.len() + 1);
                resources.push(Element::new("effect").with("id", rid.clone()).with("name", name).with("uid", uid));
                self.ids.push((key, rid));
            }
        }
        for index in cut.used_sources() {
            let source = &cut.sources[index];
            let video = source.has_video && source.kind == "video";
            let format = if video {
                Some(self.format(
                    &mut resources,
                    source.rate.clone().or_else(|| Some(self.rate.clone())),
                    source.width,
                    source.height,
                    source.still,
                )?)
            } else {
                None
            };
            let rid = format!("r{}", resources.children.len() + 1);
            let grid = source.rate.clone().unwrap_or_else(|| self.rate.clone());
            let duration =
                if source.still { Q::zero() } else { ratio::qi(&ratio::floor(&(&source.duration * &grid))) / &grid };
            let start_rate = source.tc_rate.clone().unwrap_or_else(|| grid.clone());
            let mut element = Element::new("asset")
                .with("id", rid.clone())
                .with("name", source.name.clone())
                .with("start", fcpxml_time(&source.start, Some(&start_rate))?)
                .with("duration", fcpxml_time(&duration, Some(&grid))?);
            if let Some(format) = format {
                element.set("hasVideo", "1");
                element.set("format", format);
            }
            if source.has_audio {
                element.set("hasAudio", "1");
                element.set("audioSources", source.audio_streams.len().max(1).to_string());
                element.set("audioChannels", source.channels().max(1).to_string());
                element.set("audioRate", source.audio_rate.unwrap_or(48000).to_string());
            }
            let src = match source.path.as_ref().filter(|p| !p.is_empty()) {
                Some(path) => media::file_url(path)?,
                None => {
                    self.added.push(format!(
                        "Source {}: its original path is unknown; the file references \"{}\" next to the timeline file. Relink in the receiving app.",
                        source.name, source.name
                    ));
                    media::quote(&media::base_name(&source.name), "")
                }
            };
            element.sub("media-rep", &[("kind", "original-media".into()), ("src", src)]);
            if let Some(reel) = source.reel.as_ref().filter(|r| !r.is_empty()) {
                element.sub("metadata", &[]).sub("md", &[("key", REEL_KEY.into()), ("value", reel.clone())]);
            }
            resources.push(element);
            self.assets.push((index, rid));
        }
        root.push(resources);
        Ok(())
    }

    fn asset(&self, source: usize) -> String {
        self.assets.iter().find(|(i, _)| *i == source).map(|(_, r)| r.clone()).unwrap_or_default()
    }

    /// One `asset-clip` (or `title`) under `parent`; returns its local start.
    fn clip(&mut self, parent: &mut Element, event: &Event, offset: String, lane: Option<i64>) -> Result<Q> {
        if event.kind == "title" {
            return self.title(parent, event, offset, lane);
        }
        let cut = self.cut;
        let source_index = event.source.unwrap_or(0);
        let source = &cut.sources[source_index];
        let start = &source.start + &event.source_in;
        let mut element = Element::new("asset-clip").with("ref", self.asset(source_index));
        if let Some(lane) = lane.filter(|l| *l != 0) {
            element.set("lane", lane.to_string());
        }
        element.set("offset", offset);
        element.set("name", event.name.clone());
        element.set("start", fcpxml_time(&start, Some(source.rate.as_ref().unwrap_or(&self.rate)))?);
        element.set("duration", self.t(&self.frames(event.frames))?);
        if !event.enabled {
            element.set("enabled", "0");
        }
        if source.has_video && source.kind == "video" && source.timecode.is_some() && !source.still {
            element.set("tcFormat", if source.drop { "DF" } else { "NDF" });
        }
        let partner = self.partner(event).map(|i| &cut.events[i]);
        let mut sound = event;
        if event.kind == "audio" && source.has_video {
            element.set("srcEnable", "audio");
            self.note(
                event,
                "written as an audio-only use of an A/V file (srcEnable=\"audio\"); Resolve ignores srcEnable and may also place the picture.",
            );
        } else if let (true, Some(partner)) = (event.kind == "video", partner) {
            sound = partner;
            let audio_start = &start + self.frames(partner.record_in - event.record_in);
            if (partner.record_in, partner.frames) != (event.record_in, event.frames) {
                element.set(
                    "audioStart",
                    if audio_start >= Q::zero() { fcpxml_time(&audio_start, Some(&self.rate))? } else { "0s".into() },
                );
                element.set("audioDuration", self.t(&self.frames(partner.frames))?);
            }
        } else if event.kind == "video" && source.has_audio && !event.embedded_audio {
            element.set("srcEnable", "video");
            self.note(
                event,
                "picture only (srcEnable=\"video\"); Resolve ignores srcEnable and may import its sound too.",
            );
        }
        let mut owned: Vec<(&Event, &Marker)> = event.markers.iter().map(|m| (event, m)).collect();
        if let (true, Some(partner)) = (event.kind == "video", partner) {
            owned.extend(partner.markers.iter().map(|m| (partner, m)));
        }
        for (owner, marker) in owned {
            let (first, length) = clip_marker_span(owner, marker);
            let at = self.t_any(&(&start + self.frames(first - event.record_in)))?;
            let duration = self.t(&self.frames(length.max(1)))?;
            write_marker(&mut element, at, duration, marker);
        }
        if event.speed != q(1) || event.reverse {
            let span = event.source_span();
            let end = &start + self.frames(event.frames);
            let (first, last) =
                if event.reverse { (&start + &span, start.clone()) } else { (start.clone(), &start + &span) };
            let time_map = element.sub("timeMap", &[]);
            time_map.sub(
                "timept",
                &[("time", self.t_any(&start)?), ("value", self.t_any(&first)?), ("interp", "linear".into())],
            );
            time_map.sub(
                "timept",
                &[("time", self.t_any(&end)?), ("value", self.t_any(&last)?), ("interp", "linear".into())],
            );
            if event.reverse {
                self.note(event, "reverse playback is written as a descending timeMap; Resolve imports it as a reversed speed change.");
            }
        }
        if event.kind != "audio" {
            self.picture(&mut element, event, &start)?;
        }
        if event.kind == "audio" || event.embedded_audio || partner.is_some() {
            let origin = &start + self.frames(sound.record_in - event.record_in);
            self.volume(&mut element, sound, &origin)?;
        }
        let mut md: Vec<(&str, String)> = Vec::new();
        if let (Some(group), None) = (&event.link_group, partner) {
            md.push(("linkGroup", group.clone()));
        }
        if let Some(partner) = partner {
            md.push(("linkGroup", event.link_group.clone().unwrap_or_default()));
            md.push(("audioTrack", partner.track.to_string()));
        }
        if !md.is_empty() {
            let metadata = element.sub("metadata", &[]);
            for (key, value) in md {
                metadata.sub("md", &[("key", format!("{SPLICE_KEY}{key}")), ("value", value)]);
            }
        }
        parent.push(element);
        Ok(start)
    }

    fn keyed(&self, adjust: &mut Element, name: &str, points: &[(i64, String)], origin: &Q) -> Result<()> {
        let param = adjust.sub("param", &[("name", name.to_string())]);
        let animation = param.sub("keyframeAnimation", &[]);
        for (frame, value) in points {
            animation
                .sub("keyframe", &[("time", self.t_any(&(origin + self.frames(*frame)))?), ("value", value.clone())]);
        }
        Ok(())
    }

    fn picture(&mut self, element: &mut Element, event: &Event, start: &Q) -> Result<()> {
        let tf = event.transform;
        let moved = [("x", 0.0), ("y", 0.0), ("scale", 100.0), ("rotation", 0.0)]
            .iter()
            .any(|(k, d)| (tf.get(k) - d).abs() > 1e-9);
        let animated = ["x", "y", "scale", "rotation"].iter().any(|k| event.keys(k).is_some());
        let aspect = self.cut.width as f64 / self.cut.height as f64;
        let position =
            |x: f64, y: f64| format!("{} {}", number(py::round_to(x * aspect, 6)), number(py::round_to(-y, 6)));
        if moved || animated {
            let mut adjust = Element::new("adjust-transform")
                .with("position", position(tf.x, tf.y))
                .with("scale", format!("{} {}", number(tf.scale / 100.0), number(tf.scale / 100.0)))
                .with("rotation", number(-tf.rotation));
            let (kx, ky) = (event.keys("x"), event.keys("y"));
            if kx.is_some() || ky.is_some() {
                let mut times: Vec<i64> = kx.into_iter().chain(ky).flatten().map(|(f, _)| *f).collect();
                times.sort();
                times.dedup();
                let points: Vec<(i64, String)> =
                    times.iter().map(|f| (*f, position(at(kx, *f, tf.x), at(ky, *f, tf.y)))).collect();
                self.keyed(&mut adjust, "position", &points, start)?;
            }
            if let Some(keys) = event.keys("scale") {
                let points: Vec<(i64, String)> =
                    keys.iter().map(|(f, v)| (*f, format!("{} {}", number(v / 100.0), number(v / 100.0)))).collect();
                self.keyed(&mut adjust, "scale", &points, start)?;
            }
            if let Some(keys) = event.keys("rotation") {
                let points: Vec<(i64, String)> = keys.iter().map(|(f, v)| (*f, number(-v))).collect();
                self.keyed(&mut adjust, "rotation", &points, start)?;
            }
            element.push(adjust);
        }
        let opacity_keys = event.keys("opacity");
        if event.opacity != 100.0 || opacity_keys.is_some() {
            let mut blend = Element::new("adjust-blend").with("amount", number(event.opacity / 100.0));
            if let Some(keys) = opacity_keys {
                let points: Vec<(i64, String)> = keys
                    .iter()
                    .map(|(f, v)| {
                        let clamped = v.clamp(0.0, 100.0);
                        (*f, number(clamped / 100.0))
                    })
                    .collect();
                self.keyed(&mut blend, "amount", &points, start)?;
            }
            element.push(blend);
        }
        Ok(())
    }

    fn volume(&mut self, element: &mut Element, event: &Event, origin: &Q) -> Result<()> {
        let keys = event.keys("volume");
        if event.volume == 100.0 && keys.is_none() && event.fade_in == 0 && event.fade_out == 0 {
            return Ok(());
        }
        let mut adjust = Element::new("adjust-volume");
        if event.volume != 100.0 {
            adjust.set("amount", db(event.volume));
        }
        if keys.is_some() || event.fade_in != 0 || event.fade_out != 0 {
            let mut param = Element::new("param").with("name", "amount");
            if event.fade_in != 0 {
                param.sub("fadeIn", &[("type", "linear".into()), ("duration", self.t(&self.frames(event.fade_in))?)]);
            }
            if event.fade_out != 0 {
                param.sub("fadeOut", &[("type", "linear".into()), ("duration", self.t(&self.frames(event.fade_out))?)]);
            }
            if let Some(keys) = keys {
                let animation = param.sub("keyframeAnimation", &[]);
                for (frame, value) in keys {
                    animation.sub(
                        "keyframe",
                        &[("time", self.t_any(&(origin + self.frames(*frame)))?), ("value", db(*value))],
                    );
                }
            }
            adjust.push(param);
            if event.fade_in != 0 || event.fade_out != 0 {
                self.note(
                    event,
                    "audio fades are fadeIn/fadeOut on the clip volume; Resolve imports them as volume keyframes.",
                );
            }
        }
        element.push(adjust);
        Ok(())
    }

    fn title(&mut self, parent: &mut Element, event: &Event, offset: String, lane: Option<i64>) -> Result<Q> {
        self.styles += 1;
        let style_id = format!("ts{}", self.styles);
        let start = self.frames(self.cut.tc_start + event.record_in);
        let mut element = Element::new("title").with("ref", self.id("title"));
        if let Some(lane) = lane.filter(|l| *l != 0) {
            element.set("lane", lane.to_string());
        }
        let name = py::take(&first_line(event.titled()), 120);
        element.set("offset", offset);
        element.set("name", if name.is_empty() { "Title".to_string() } else { name });
        element.set("start", self.t(&start)?);
        element.set("duration", self.t(&self.frames(event.frames))?);
        if !event.enabled {
            element.set("enabled", "0");
        }
        let style = &event.title_style;
        let (x, y) = (number_of(get(style, "x"), 50.0), number_of(get(style, "y"), 78.0));
        let aspect = self.cut.width as f64 / self.cut.height as f64;
        // The anchor, then the clip's own transform of the frame it is in.
        let tf = event.transform;
        let (ax, ay) = ((x - 50.0) * aspect, 50.0 - y);
        let (sin, cos) = (-tf.rotation).to_radians().sin_cos();
        let k = tf.scale / 100.0;
        let px = k * (ax * cos - ay * sin) + tf.x * aspect;
        let py_ = k * (ax * sin + ay * cos) - tf.y;
        let adjust = element.sub(
            "adjust-transform",
            &[("position", format!("{} {}", number(py::round_to(px, 6)), number(py::round_to(py_, 6))))],
        );
        if tf.scale != 100.0 {
            adjust.set("scale", format!("{} {}", number(k), number(k)));
        }
        if tf.rotation != 0.0 {
            adjust.set("rotation", number(-tf.rotation));
        }
        if ["x", "y", "scale", "rotation"].iter().any(|k| event.keys(k).is_some()) {
            self.note(event, "a title's animated position, scale and rotation are not carried; it is written still.");
        }
        if event.opacity != 100.0 || event.keys("opacity").is_some() {
            let mut faded = event.clone();
            faded.transform = Transform { x: 0.0, y: 0.0, scale: 100.0, rotation: 0.0 };
            faded.keyframes.retain(|(k, _)| k == "opacity");
            self.picture(&mut element, &faded, &start)?;
        }
        element.sub("text", &[]).sub("text-style", &[("ref", style_id.clone())]).text = event.text.clone();
        let color = if py::truthy(get(style, "color")) { py::str_of(get(style, "color")) } else { "#ffffff".into() };
        let rgb: String = if color.chars().count() == 7 && color.starts_with('#') {
            color.chars().skip(1).collect()
        } else {
            "ffffff".into()
        };
        let channel = |i: usize| -> Option<f64> {
            let part: String = rgb.chars().skip(i).take(2).collect();
            hex_int(&part).map(|v| v as f64 / 255.0)
        };
        let (red, green, blue) = match (channel(0), channel(2), channel(4)) {
            (Some(r), Some(g), Some(b)) => (r, g, b),
            _ => (1.0, 1.0, 1.0),
        };
        let font = if py::truthy(get(style, "fontFamily")) {
            py::str_of(get(style, "fontFamily"))
        } else {
            "Helvetica".into()
        };
        let align =
            get(style, "align").as_str().filter(|a| ["left", "center", "right"].contains(a)).unwrap_or("center");
        let written = element.sub("text-style-def", &[("id", style_id)]).sub(
            "text-style",
            &[
                ("font", py::take(&font, 80)),
                ("fontSize", number(py::round_to(number_of(get(style, "fontSize"), 8.0) * 10.8, 2))),
                (
                    "fontColor",
                    format!(
                        "{} {} {} 1",
                        number(py::round_to(red, 4)),
                        number(py::round_to(green, 4)),
                        number(py::round_to(blue, 4))
                    ),
                ),
                ("alignment", align.to_string()),
            ],
        );
        let look = style.as_object().cloned().unwrap_or_default();
        let of = StyleOf::map(&look);
        let (weight, italic) = (of.number("fontWeight"), of.choice("fontStyle") == "italic");
        if weight != 400.0 || italic {
            written.set("fontFace", face_name(weight, italic));
        }
        if weight >= 600.0 {
            written.set("bold", "1");
        }
        if italic {
            written.set("italic", "1");
        }
        self.note(
            event,
            "written as a Basic Title; font, size and position are approximate and the drop shadow is not carried.",
        );
        let carried = ["fontFamily", "fontSize", "color", "x", "y", "align", "fontWeight", "fontStyle"];
        let lost: Vec<&str> = left_out(&look, &carried).into_iter().filter(|w| !w.contains("shadow")).collect();
        if !lost.is_empty() {
            self.note(event, &format!("the title's look is not all carried: {} left out.", lost.join(", ")));
        }
        parent.push(element);
        Ok(start)
    }

    fn transition(&mut self, parent: &mut Element, event: &Event, offset: String) -> Result<()> {
        let Some(tr) = &event.transition else { return Ok(()) };
        if tr.kind != "dissolve" {
            let what = if tr.kind == "fade" { "dip to black" } else { "wipe" };
            self.note(event, &format!("{what} written as a cross dissolve."));
        }
        let video = event.kind != "audio";
        let mut element = Element::new("transition")
            .with("name", if video { CROSS_DISSOLVE.0 } else { AUDIO_CROSSFADE.0 })
            .with("offset", offset)
            .with("duration", self.t(&self.frames(tr.frames))?);
        if video {
            element.sub("filter-video", &[("ref", self.id("dissolve")), ("name", CROSS_DISSOLVE.0.into())]);
        }
        if !video || event.embedded_audio {
            element.sub("filter-audio", &[("ref", self.id("crossfade")), ("name", AUDIO_CROSSFADE.0.into())]);
        }
        parent.push(element);
        Ok(())
    }

    fn merge_links(&mut self) {
        let cut = self.cut;
        let mut groups: Vec<(&str, Vec<usize>)> = Vec::new();
        for (index, event) in cut.events.iter().enumerate() {
            if let Some(group) = &event.link_group {
                match groups.iter_mut().find(|(g, _)| *g == group) {
                    Some((_, members)) => members.push(index),
                    None => groups.push((group, vec![index])),
                }
            }
        }
        // Two sounds that crossfade are both written on their own lane, one after the other; so are
        // two that cut while their pictures do not, or the picture's transition would be theirs.
        let crossed = |e: &Event| {
            e.transition.is_some()
                || cut.events.iter().any(|next| {
                    next.transition.is_some()
                        && ((next.kind == "audio") == (e.kind == "audio"))
                        && (next.track, next.record_in) == (e.track, e.record_out())
                })
        };
        for (_, members) in groups {
            if members.len() != 2 {
                continue;
            }
            let video = members.iter().copied().find(|i| cut.events[*i].kind == "video");
            let audio = members.iter().copied().find(|i| cut.events[*i].kind == "audio");
            let (Some(vi), Some(ai)) = (video, audio) else { continue };
            let (video, audio) = (&cut.events[vi], &cut.events[ai]);
            if video.source != audio.source || video.source.is_none() || video.embedded_audio {
                continue;
            }
            if (video.speed != audio.speed || video.reverse != audio.reverse)
                || crossed(audio)
                || crossed(video)
                || !video.enabled
                || !audio.enabled
            {
                continue;
            }
            let drift =
                (&audio.source_in - &video.source_in) - self.frames(audio.record_in - video.record_in) * &video.speed;
            if video.reverse || drift.abs() > self.frames(1) / q(2) {
                continue;
            }
            self.merged.push((video.id.clone(), ai));
            self.absorbed.push(audio.id.clone());
        }
    }

    fn document(&mut self) -> Result<Element> {
        let cut = self.cut;
        if cut.frames <= 0 {
            return Err("The timeline is empty".into());
        }
        self.merge_links();
        let mut root = Element::new("fcpxml").with("version", VERSION);
        self.resources(&mut root)?;
        let mut spine = Element::new("spine");
        let items = self.spine(&mut spine)?;
        self.anchor(&mut spine, &items)?;
        self.markers(&mut spine, &items)?;
        let sequence = Element::new("sequence")
            .with("format", self.id("format"))
            .with("duration", self.t(&self.frames(cut.frames))?)
            .with("tcStart", self.seq(0)?)
            .with("tcFormat", if cut.drop { "DF" } else { "NDF" })
            .with("audioLayout", "stereo")
            .with("audioRate", "48k");
        let mut sequence = sequence;
        sequence.push(spine);
        let mut project = Element::new("project").with("name", cut.name.clone());
        project.push(sequence);
        let mut event_node = Element::new("event").with("name", cut.name.clone());
        event_node.push(project);
        root.sub("library", &[]).push(event_node);
        if cut.height > cut.width {
            self.added.push(
                "Vertical timeline: Resolve may switch the project resolution to match on import; check it.".into(),
            );
        }
        self.added.push(
            "Premiere Pro does not import FCPXML 1.x; give Premiere the FCP 7 XML (.xml), the OTIO file or the EDLs."
                .into(),
        );
        let mut used: Vec<i64> = cut.events.iter().filter(|e| e.kind != "audio").map(|e| e.track).collect();
        used.sort();
        used.dedup();
        if !used.is_empty() && used != (1..=used.len() as i64).collect::<Vec<_>>() {
            let moves: Vec<String> = used
                .iter()
                .enumerate()
                .filter(|(i, track)| (*i as i64 + 1) != **track)
                .map(|(i, track)| format!("V{track} -> V{}", i + 1))
                .collect();
            self.added.push(format!(
                "DaVinci Resolve drops empty video tracks when it imports FCPXML, so tracks move down: {}.",
                moves.join(", ")
            ));
        }
        let titles: Vec<&Event> = cut.events.iter().filter(|e| e.kind == "title").collect();
        if !titles.is_empty() {
            let shown: Vec<String> =
                titles.iter().take(20).map(|e| format!("\"{}\"", py::take(&first_line(e.titled()), 40))).collect();
            self.added.push(format!(
                "DaVinci Resolve imports each title as a Text generator named \"Text\"; its text is carried, the clip name is not: {}.",
                shown.join(", ")
            ));
        }
        // the merged pairs in the order the reference's dict holds them (first insertion of an id)
        let mut seen: Vec<&str> = Vec::new();
        let mut ordered: Vec<usize> = Vec::new();
        for (id, _) in &self.merged {
            if !seen.contains(&id.as_str()) {
                seen.push(id);
                ordered.push(self.partner_by_id(id));
            }
        }
        for audio in ordered {
            let label = cut.label(&cut.events[audio]);
            self.added.push(format!(
                "{label}: linked to its picture, so it is written inside that A/V clip (a J/L cut via audioStart); the receiving app shows it with the picture, not on its own track."
            ));
        }
        if !cut.markers.is_empty() || cut.events.iter().any(|e| !e.markers.is_empty()) {
            self.added.push(
                "Markers keep their name, note and duration. FCPXML has no marker colours, so colours are not carried, and no \
                 sequence markers: sequence markers are written on the clips and gaps under them, clip markers on their own clip \
                 (Splice reopens both as sequence markers). Final Cut Pro shows them; Resolve imports few or none of them from \
                 FCPXML (the EDL carries them as locators, the OTIO file keeps them all)."
                    .into(),
            );
        }
        Ok(root)
    }

    fn partner_by_id(&self, id: &str) -> usize {
        self.merged.iter().rev().find(|(v, _)| v == id).map(|(_, a)| *a).unwrap_or(0)
    }

    fn spine(&mut self, spine: &mut Element) -> Result<Vec<Item>> {
        let cut = self.cut;
        let mut items = Vec::new();
        let mut cursor = 0;
        for event in cut.events.iter().filter(|e| e.kind != "audio" && e.track == 1) {
            if event.record_in > cursor {
                items.push(self.gap(spine, cursor, event.record_in)?);
            }
            if event.transition.is_some() {
                let offset = self.seq(event.record_in - event.transition.as_ref().map(|t| t.before).unwrap_or(0))?;
                self.transition(spine, event, offset)?;
            }
            let offset = self.seq(event.record_in)?;
            let start = self.clip(spine, event, offset, None)?;
            items.push(Item { first: event.record_in, start, index: spine.children.len() - 1 });
            cursor = event.record_out();
        }
        if cursor < cut.frames {
            items.push(self.gap(spine, cursor, cut.frames)?);
        }
        Ok(items)
    }

    fn gap(&self, parent: &mut Element, first: i64, last: i64) -> Result<Item> {
        let start = self.frames(self.cut.tc_start + first);
        parent.push(
            Element::new("gap")
                .with("name", "Gap")
                .with("offset", self.seq(first)?)
                .with("start", self.t(&start)?)
                .with("duration", self.t(&self.frames(last - first))?),
        );
        Ok(Item { first, start, index: parent.children.len() - 1 })
    }

    fn parent(items: &[Item], frame: i64) -> &Item {
        let mut chosen = &items[0];
        for item in items {
            if item.first <= frame {
                chosen = item;
            }
        }
        chosen
    }

    fn local(&self, parent: &Item, frame: i64) -> Result<String> {
        self.t_any(&(&parent.start + self.frames(frame - parent.first)))
    }

    fn anchor(&mut self, spine: &mut Element, items: &[Item]) -> Result<()> {
        let cut = self.cut;
        let mut tracks: Vec<((bool, i64), Vec<usize>)> = Vec::new();
        for (index, event) in cut.events.iter().enumerate() {
            if self.absorbed.contains(&event.id) || (event.kind != "audio" && event.track == 1) {
                continue;
            }
            let key = (event.kind == "audio", event.track);
            match tracks.iter_mut().find(|(k, _)| *k == key) {
                Some((_, list)) => list.push(index),
                None => tracks.push((key, vec![index])),
            }
        }
        tracks.sort_by_key(|((audio, track), _)| (*audio, track.abs()));
        for ((_, track), events) in tracks {
            let lane = if track > 0 { track - 1 } else { track };
            if events.iter().any(|i| cut.events[*i].transition.is_some()) {
                self.storyline(spine, items, &events, lane)?;
                continue;
            }
            for index in events {
                let event = &cut.events[index];
                let parent = Self::parent(items, event.record_in);
                let offset = self.local(parent, event.record_in)?;
                let element = &mut spine.children[parent.index];
                self.clip(element, event, offset, Some(lane))?;
            }
        }
        Ok(())
    }

    fn storyline(&mut self, spine: &mut Element, items: &[Item], events: &[usize], lane: i64) -> Result<()> {
        let cut = self.cut;
        let head = &cut.events[events[0]];
        let first = head.record_in - head.transition.as_ref().map(|t| t.before).unwrap_or(0);
        let base = first.max(0);
        let parent = Self::parent(items, base);
        let mut story = Element::new("spine").with("lane", lane.to_string()).with("offset", self.local(parent, base)?);
        let local = |w: &Self, frame: i64| w.t_any(&w.frames(frame - base));
        let mut cursor = base;
        for index in events {
            let event = &cut.events[*index];
            if event.record_in > cursor {
                story.push(
                    Element::new("gap")
                        .with("name", "Gap")
                        .with("offset", local(self, cursor)?)
                        .with("start", "0s")
                        .with("duration", self.t(&self.frames(event.record_in - cursor))?),
                );
            }
            if let Some(tr) = &event.transition {
                let offset = local(self, event.record_in - tr.before)?;
                self.transition(&mut story, event, offset)?;
            }
            let offset = local(self, event.record_in)?;
            self.clip(&mut story, event, offset, None)?;
            cursor = event.record_out();
        }
        spine.children[parent.index].push(story);
        Ok(())
    }

    fn markers(&mut self, spine: &mut Element, items: &[Item]) -> Result<()> {
        for marker in &self.cut.markers {
            let parent = Self::parent(items, marker.frame);
            let start = self.local(parent, marker.frame)?;
            let duration = self.t(&self.frames(marker.duration.max(1)))?;
            write_marker(&mut spine.children[parent.index], start, duration, marker);
        }
        Ok(())
    }
}

fn hex_int(text: &str) -> Option<i64> {
    // int(text, 16): whitespace around, a sign, hex digits
    let text = py::strip(text);
    let (negative, body) = match text.as_bytes().first()? {
        b'-' => (true, &text[1..]),
        b'+' => (false, &text[1..]),
        _ => (false, text),
    };
    if body.is_empty() || !body.chars().all(|c| c.is_ascii_hexdigit() || py::decimal_digit(c).is_some()) {
        return None;
    }
    let digits = py::ascii_digits(body);
    let value = i64::from_str_radix(&digits, 16).ok()?;
    Some(if negative { -value } else { value })
}

fn write_marker(parent: &mut Element, start: String, duration: String, marker: &Marker) {
    let mut attrs = vec![("start", start), ("duration", duration), ("value", marker.name.clone())];
    if !marker.note.is_empty() {
        attrs.push(("note", marker.note.clone()));
    }
    parent.sub("marker", &attrs);
}

const STORY_TAGS: [&str; 11] = [
    "audio",
    "video",
    "clip",
    "title",
    "caption",
    "mc-clip",
    "ref-clip",
    "sync-clip",
    "asset-clip",
    "audition",
    "spine",
];
const ADJUST: [&str; 8] = [
    "adjust-crop",
    "adjust-corners",
    "adjust-conform",
    "adjust-transform",
    "adjust-blend",
    "adjust-stabilization",
    "adjust-volume",
    "adjust-panner",
];

fn rank(parent: &str, tag: &str) -> Option<usize> {
    let story = STORY_TAGS.contains(&tag);
    let adjust = ADJUST.iter().position(|a| *a == tag);
    match parent {
        "asset-clip" => match tag {
            "note" => Some(0),
            "conform-rate" => Some(1),
            "timeMap" => Some(2),
            _ if adjust.is_some() => adjust.map(|a| 3 + a),
            _ if story => Some(11),
            "marker" => Some(12),
            "audio-channel-source" => Some(13),
            "filter-video" => Some(14),
            "filter-audio" => Some(15),
            "metadata" => Some(16),
            _ => Some(1000),
        },
        "gap" => match tag {
            "note" => Some(0),
            _ if story => Some(1),
            "marker" => Some(2),
            "metadata" => Some(3),
            _ => Some(1000),
        },
        "title" => match tag {
            "param" => Some(0),
            "text" => Some(1),
            "text-style-def" => Some(2),
            "note" => Some(3),
            _ if adjust.is_some_and(|a| a < 6) => adjust.map(|a| 4 + a),
            _ if story => Some(10),
            "marker" => Some(11),
            "filter-video" => Some(12),
            "metadata" => Some(13),
            _ => Some(1000),
        },
        _ => None,
    }
}

/// Children in the DTD order of their parent (stable).
fn reorder(element: &mut Element) {
    if rank(&element.tag, "").is_some() {
        let tag = element.tag.clone();
        element.children.sort_by_key(|c| rank(&tag, &c.tag).unwrap_or(1000));
    }
    for child in element.children.iter_mut() {
        reorder(child);
    }
}

fn indent(element: &mut Element, level: usize) {
    if ["text", "text-style", "note"].contains(&element.tag.as_str()) || element.children.is_empty() {
        return;
    }
    let pad = format!("\n{}", "  ".repeat(level + 1));
    element.text = pad.clone();
    for child in element.children.iter_mut() {
        indent(child, level + 1);
        child.tail = pad.clone();
    }
    if let Some(last) = element.children.last_mut() {
        last.tail = format!("\n{}", "  ".repeat(level));
    }
}

/// `fcpxml.write(cut)`: the document text; losses go into `cut.report` under `FCPXML`.
pub fn write(cut: &mut Cut) -> Result<String> {
    let (mut root, added) = {
        let mut writer = Writer {
            cut,
            rate: cut.rate.clone(),
            ids: Vec::new(),
            assets: Vec::new(),
            formats: Vec::new(),
            styles: 0,
            added: Vec::new(),
            merged: Vec::new(),
            absorbed: Vec::new(),
        };
        let root = writer.document();
        (root, writer.added)
    };
    for message in added {
        cut.report.add(FORMAT, message);
    }
    let root = root.as_mut().map_err(|e| e.clone())?;
    reorder(root);
    indent(root, 0);
    Ok(format!("{HEADER}{}\n", root.tostring()))
}

// -- import -----------------------------------------------------------------------------------

const STORY: [&str; 12] = [
    "asset-clip",
    "clip",
    "video",
    "audio",
    "title",
    "gap",
    "ref-clip",
    "sync-clip",
    "mc-clip",
    "spine",
    "live-drawing",
    "caption",
];
const CONTAINERS: [&str; 3] = ["clip", "sync-clip", "ref-clip"];
const MAX_NESTING: usize = 8;

fn infinite() -> Q {
    ratio::qi(&num_traits::pow(BigInt::from(10), 9))
}

#[derive(Clone)]
enum Mapping {
    Identity,
    Constant(Q),
    Linear(Q, Q, Q, Q),
}

impl Mapping {
    fn apply(&self, local: &Q) -> Q {
        match self {
            Mapping::Identity => local.clone(),
            Mapping::Constant(v) => v.clone(),
            Mapping::Linear(t0, v0, t1, v1) => v0 + (v1 - v0) * (local - t0) / (t1 - t0),
        }
    }
}

struct ClipRec {
    map: Map<String, Value>,
    start: Q,
    duration: Q,
}

struct Reader<'a> {
    budget: &'a mut Budget,
    root: &'a Element,
    warnings: Vec<String>,
    resources: Vec<(String, &'a Element)>,
    tc_formats: Vec<(String, String)>,
    media: Vec<(String, Map<String, Value>, Q)>,
    clips: Vec<ClipRec>,
    markers: Vec<Value>,
    links: usize,
    skipped: Vec<(String, usize)>,
    name: String,
    rate: Q,
    width: i64,
    height: i64,
    start_frames: Option<BigInt>,
    drop: bool,
}

fn time(element: &Element, name: &str, default: Option<Q>) -> Result<Q> {
    match element.get(name) {
        None => default.ok_or_else(|| InterchangeError(format!("<{}> is missing its {name}", element.tag))),
        Some(value) => Ok(parse_fcpxml_time(value)?),
    }
}

fn float_q(value: &Q) -> f64 {
    ratio::to_f64(value)
}

impl<'a> Reader<'a> {
    fn new(root: &'a Element, budget: &'a mut Budget) -> Result<Reader<'a>> {
        if root.tag == "xmeml" {
            return Err(
                "This is Final Cut Pro 7 XML (xmeml); open it as an .xml timeline so the FCP 7 XML reader reads it"
                    .into(),
            );
        }
        if root.tag != "fcpxml" {
            return Err("This is not an FCPXML document".into());
        }
        let mut warnings = Vec::new();
        let version = root.get_or("version", "");
        if !READ_VERSIONS.contains(&version) {
            warnings.push(format!(
                "FCPXML version {} was read with the 1.10 rules; check the result.",
                if version.is_empty() { "unknown" } else { version }
            ));
        }
        let mut resources: Vec<(String, &Element)> = Vec::new();
        for element in root.findall("resources/*") {
            let Some(rid) = element.get("id").filter(|r| !r.is_empty()) else { continue };
            if resources.iter().any(|(r, _)| r == rid) {
                return Err(format!("FCPXML resource id {} is defined twice", py::repr_str(rid)).into());
            }
            resources.push((rid.to_string(), element));
        }
        let mut tc_formats: Vec<(String, String)> = Vec::new();
        for clip in root.iter_tag("asset-clip") {
            if let Some(format) = clip.get("tcFormat").filter(|f| *f == "DF" || *f == "NDF") {
                let reference = clip.get_or("ref", "").to_string();
                if !tc_formats.iter().any(|(r, _)| *r == reference) {
                    tc_formats.push((reference, format.to_string()));
                }
            }
        }
        Ok(Reader {
            budget,
            root,
            warnings,
            resources,
            tc_formats,
            media: Vec::new(),
            clips: Vec::new(),
            markers: Vec::new(),
            links: 0,
            skipped: Vec::new(),
            name: String::new(),
            rate: q(25),
            width: 1920,
            height: 1080,
            start_frames: None,
            drop: false,
        })
    }

    fn resource(&self, id: &str) -> Option<&'a Element> {
        self.resources.iter().find(|(r, _)| r == id).map(|(_, e)| *e)
    }

    fn rate_of(&self, format_id: Option<&str>) -> Result<Option<Q>> {
        let Some(element) = self.resource(format_id.unwrap_or("")) else { return Ok(None) };
        let Some(frame) = element.get("frameDuration").filter(|f| !f.is_empty() && element.tag == "format") else {
            return Ok(None);
        };
        let duration = parse_fcpxml_time(frame)?;
        if duration > Q::zero() {
            Ok(timecode::snap_rate(Some(Q::from_integer(1.into()) / duration)))
        } else {
            Ok(None)
        }
    }

    fn skip(&mut self, what: &str) -> usize {
        match self.skipped.iter_mut().find(|(w, _)| w == what) {
            Some(slot) => {
                slot.1 += 1;
                slot.1
            }
            None => {
                self.skipped.push((what.to_string(), 1));
                1
            }
        }
    }

    fn run(&mut self) -> Result<()> {
        let mut sequences: Vec<(String, &'a Element)> = Vec::new();
        for project in self.root.iter_tag("project") {
            if let Some(sequence) = project.find("sequence") {
                let name = project.get("name").filter(|n| !n.is_empty()).unwrap_or("Imported timeline");
                sequences.push((name.to_string(), sequence));
            }
        }
        let Some((name, sequence)) = sequences.first().cloned() else {
            return Err("The FCPXML file contains no project with a sequence".into());
        };
        if sequences.len() > 1 {
            self.warnings.push(format!("The file holds {} projects; imported \"{name}\" only.", sequences.len()));
        }
        self.name = name;
        let format_element = self.resource(sequence.get_or("format", ""));
        let rate = self.rate_of(sequence.get("format"))?;
        self.rate = rate.clone().unwrap_or_else(|| q(25));
        if format_element.is_none() || self.rate_of(sequence.get("format"))?.is_none() {
            self.warnings.push("The sequence frame rate is missing or non-standard; 25 fps was used.".into());
        }
        let dimension = |name: &str, default: i64| -> Result<BigInt> {
            match format_element {
                Some(element) => match element.get(name) {
                    Some(text) => Ok(py::int_text(text)?),
                    None => Ok(BigInt::from(default)),
                },
                None => Ok(BigInt::from(default)),
            }
        };
        let width = dimension("width", 1920)?;
        let height = dimension("height", 1080)?;
        let valid = |v: &BigInt| *v >= BigInt::from(16) && *v <= BigInt::from(16384);
        if !(valid(&width) && valid(&height)) {
            return Err("The sequence frame size is invalid".into());
        }
        self.width = width.to_i64().unwrap_or(1920);
        self.height = height.to_i64().unwrap_or(1080);
        let tc_start = time(sequence, "tcStart", Some(Q::zero()))?;
        self.start_frames =
            if tc_start >= Q::zero() { Some(ratio::round_half_even(&(&tc_start * &self.rate))) } else { None };
        self.drop = sequence.get("tcFormat") == Some("DF");
        let Some(spine) = sequence.find("spine") else { return Err("The sequence has no spine".into()) };
        let children: Vec<&Element> = spine.children.iter().collect();
        self.walk(&children, -tc_start, 0, (Q::zero(), infinite()), 0, &[])?;
        for (what, count) in self.skipped.clone() {
            self.warnings.push(format!("{count} {what} not imported."));
        }
        Ok(())
    }

    fn lane_of(element: &Element) -> Result<i64> {
        let text = element.get_or("lane", "0");
        let value = py::int_text(text)?;
        Ok(value
            .to_i64()
            .unwrap_or(if value.is_negative() { i64::MIN / 4 } else { i64::MAX / 4 })
            .clamp(i64::MIN / 4, i64::MAX / 4))
    }

    /// `walk(children, to_record, lane, window, depth, stack)`; `to_record(offset)` is
    /// `offset + shift`.
    fn walk(
        &mut self,
        children: &[&'a Element],
        shift: Q,
        lane: i64,
        window: (Q, Q),
        depth: usize,
        stack: &[String],
    ) -> Result<()> {
        if depth > MAX_NESTING {
            self.warnings.push("Storylines or compound clips nest too deeply; the innermost were not imported.".into());
            return Ok(());
        }
        let mut pending: Option<(Q, Q, &'a Element)> = None;
        for child in children {
            self.budget.tick(1)?;
            let tag = child.tag.as_str();
            if tag == "transition" {
                pending = Some((time(child, "offset", None)? + &shift, time(child, "duration", None)?, child));
                continue;
            }
            if !STORY.contains(&tag) {
                continue;
            }
            if self.clips.len() > 20_000 {
                return Err("The timeline has more than 20000 clips".into());
            }
            let child_lane = lane + Self::lane_of(child)?;
            let record = time(child, "offset", Some(Q::zero()))? + &shift;
            if tag == "spine" {
                let inner: Vec<&Element> = child.children.iter().collect();
                self.walk(&inner, record.clone(), child_lane, window.clone(), depth + 1, stack)?;
                continue;
            }
            if tag != "gap" && child.get("duration").is_some() {
                let length = time(child, "duration", None)?;
                if record >= window.1 || &record + &length <= window.0 {
                    pending = None;
                    continue;
                }
            }
            let produced = self.element(child, &record, child_lane, &window, depth, stack)?;
            if let Some((start, length, element)) = pending.take() {
                if !produced.is_empty() && start <= record && record <= &start + &length {
                    self.attach_transition(&produced, &record - &start, &length, element);
                } else {
                    let name = element.get("name").filter(|n| !n.is_empty()).unwrap_or("transition");
                    self.warnings.push(format!(
                        "Transition \"{name}\" at {} s does not lead into a clip and was imported as a cut.",
                        py::fixed(float_q(&start), 2)
                    ));
                }
            }
            let local_start = self.local_start(child)?;
            for sub in &child.children {
                if STORY.contains(&sub.tag.as_str()) && (sub.get("lane").is_some() || !CONTAINERS.contains(&tag)) {
                    self.walk(&[sub], &record - &local_start, child_lane, (Q::zero(), infinite()), depth + 1, stack)?;
                } else if sub.tag == "marker" || sub.tag == "chapter-marker" {
                    let at = &record + time(sub, "start", Some(local_start.clone()))? - &local_start;
                    if window.0 <= at && at < window.1 {
                        let mut found = Map::new();
                        found.insert("time".into(), jf(float_q(&at)));
                        found.insert(
                            "name".into(),
                            Value::from(sub.get("value").filter(|v| !v.is_empty()).unwrap_or("Marker")),
                        );
                        if let Some(note) = sub.get("note").filter(|n| !n.is_empty()) {
                            found.insert("note".into(), Value::from(note));
                        }
                        let length = time(sub, "duration", Some(Q::zero()))?;
                        if length > Q::from_integer(1.into()) / &self.rate + qr(1, 100000) {
                            found.insert("duration".into(), jf(float_q(&length)));
                        }
                        self.markers.push(Value::Object(found));
                    }
                }
            }
        }
        Ok(())
    }

    fn local_start(&self, element: &Element) -> Result<Q> {
        if ["asset-clip", "video", "audio"].contains(&element.tag.as_str()) && element.get("start").is_none() {
            let asset = self.resource(element.get_or("ref", ""));
            return match asset {
                Some(a) if a.tag == "asset" => time(a, "start", Some(Q::zero())),
                _ => Ok(Q::zero()),
            };
        }
        time(element, "start", Some(Q::zero()))
    }

    fn element(
        &mut self,
        element: &'a Element,
        record: &Q,
        lane: i64,
        window: &(Q, Q),
        depth: usize,
        stack: &[String],
    ) -> Result<Vec<usize>> {
        let tag = element.tag.as_str();
        let duration = time(element, "duration", Some(Q::zero()))?;
        match tag {
            "gap" => Ok(Vec::new()),
            "asset-clip" | "video" | "audio" => self.asset_clip(element, record, &duration, lane, window),
            "title" => self.title(element, record, &duration, lane, window),
            "clip" | "sync-clip" => {
                let content: Vec<&Element> = element
                    .children
                    .iter()
                    .filter(|c| STORY.contains(&c.tag.as_str()) && c.get("lane").is_none())
                    .collect();
                let before = self.clips.len();
                let shift = record - self.local_start(element)?;
                let inner = (ratio::max(&window.0, record), ratio::min(&window.1, &(record + &duration)));
                self.walk(&content, shift, lane, inner, depth + 1, stack)?;
                let produced: Vec<usize> = (before..self.clips.len()).collect();
                if let Some(name) = element.get("name").filter(|n| !n.is_empty()) {
                    for i in &produced {
                        self.clips[*i].map.insert("name".into(), Value::from(name));
                    }
                }
                Ok(produced)
            }
            "ref-clip" => {
                let reference = element.get_or("ref", "").to_string();
                let media = self.resource(&reference);
                if stack.contains(&reference) {
                    let name = element.get("name").filter(|n| !n.is_empty()).unwrap_or(&reference).to_string();
                    self.warnings.push(format!("Compound clip {name} refers to itself and was not imported."));
                    return Ok(Vec::new());
                }
                let sequence = media.filter(|m| m.tag == "media").and_then(|m| m.find("sequence"));
                let Some(spine) = sequence.and_then(|s| s.find("spine")) else {
                    self.skip("compound clips without a readable sequence were");
                    return Ok(Vec::new());
                };
                let sequence = sequence.unwrap_or(spine);
                let inner_start = time(sequence, "tcStart", Some(Q::zero()))?;
                let before = self.clips.len();
                let local = self.local_start(element)?;
                let mut inner_stack = stack.to_vec();
                inner_stack.push(reference.clone());
                let children: Vec<&Element> = spine.children.iter().collect();
                let inner = (ratio::max(&window.0, record), ratio::min(&window.1, &(record + &duration)));
                self.walk(&children, record - &inner_start - &local, lane, inner, depth + 1, &inner_stack)?;
                if self.clips.len() > before {
                    let name = element.get("name").filter(|n| !n.is_empty()).unwrap_or(&reference).to_string();
                    self.warnings.push(format!("Compound clip {name} was flattened onto the timeline."));
                }
                Ok((before..self.clips.len()).collect())
            }
            _ => {
                let what = match tag {
                    "mc-clip" => "multicam clip".to_string(),
                    "live-drawing" => "drawing".to_string(),
                    "caption" => "caption".to_string(),
                    other => format!("{other} item"),
                };
                let key = format!("{what}s were");
                if self.skip(&key) <= 50 {
                    let name = element
                        .get("name")
                        .filter(|n| !n.is_empty())
                        .or(element.get("ref").filter(|r| !r.is_empty()))
                        .unwrap_or(tag);
                    let advice = if tag == "mc-clip" {
                        "switch it to its active angle and export again."
                    } else {
                        "Splice has no equivalent."
                    };
                    self.warnings.push(format!(
                        "{} \"{name}\" at {} s on lane {lane} was not imported; {advice}",
                        capitalize(&what),
                        py::fixed(float_q(record), 2)
                    ));
                }
                Ok(Vec::new())
            }
        }
    }

    fn media_key(&mut self, asset: &Element) -> Result<String> {
        let rid = asset.get_or("id", "").to_string();
        if self.media.iter().any(|(k, _, _)| *k == rid) {
            return Ok(rid);
        }
        let rep = asset.find("media-rep");
        let src = match rep {
            Some(r) => r.get("src"),
            None => asset.get("src"),
        };
        let path = match src.filter(|s| !s.is_empty()) {
            Some(src) => match media::path_from_url(src) {
                Ok(p) => p,
                Err(error) => {
                    let name = asset.get("name").filter(|n| !n.is_empty()).unwrap_or(&rid);
                    self.warnings.push(format!("{name}: {error}; it imports offline."));
                    String::new()
                }
            },
            None => String::new(),
        };
        let rate = self.rate_of(asset.get("format"))?;
        let start = time(asset, "start", Some(Q::zero()))?;
        let name = asset
            .get("name")
            .filter(|n| !n.is_empty())
            .map(str::to_string)
            .or_else(|| Some(media::base_name(&path)).filter(|n| !n.is_empty()))
            .unwrap_or_else(|| rid.clone());
        let duration = float_q(&time(asset, "duration", Some(Q::zero()))?);
        let mut record = Map::new();
        record.insert("key".into(), Value::from(rid.clone()));
        record.insert("name".into(), Value::from(name));
        record.insert("path".into(), Value::from(path));
        record.insert("kind".into(), Value::from(if asset.get("hasVideo") == Some("1") { "video" } else { "audio" }));
        record.insert("duration".into(), if duration != 0.0 { jf(duration) } else { Value::Null });
        record.insert("rate".into(), rate.as_ref().map(|r| Value::from(timecode::rate_text(r))).unwrap_or(Value::Null));
        if let Some(rate) = rate.as_ref().filter(|_| asset.get("hasVideo") == Some("1")) {
            let drop = self.tc_formats.iter().find(|(r, _)| *r == rid).is_some_and(|(_, f)| f == "DF");
            let frames = ratio::round_half_even(&(&start * rate));
            if let Ok(label) = timecode::frames_timecode_big(&frames, rate, drop && timecode::is_drop_rate(rate)) {
                record.insert("timecode".into(), Value::from(label));
                record.insert("dropFrame".into(), Value::from(drop));
            }
        }
        let reel = asset.findall("metadata/md").into_iter().find(|md| md.get("key") == Some(REEL_KEY));
        if let Some(value) = reel.and_then(|r| r.get("value")).filter(|v| !v.is_empty()) {
            record.insert("reel".into(), Value::from(py::take(value, 64)));
        }
        self.media.push((rid.clone(), record, start));
        Ok(rid)
    }

    fn metadata(element: &Element) -> Vec<(String, String)> {
        let mut values: Vec<(String, String)> = Vec::new();
        for md in element.findall("metadata/md") {
            let key = md.get_or("key", "");
            if let Some(name) = key.strip_prefix(SPLICE_KEY) {
                let value = md.get_or("value", "").to_string();
                match values.iter_mut().find(|(k, _)| k == name) {
                    Some(slot) => slot.1 = value,
                    None => values.push((name.to_string(), value)),
                }
            }
        }
        values
    }

    fn asset_clip(
        &mut self,
        element: &'a Element,
        record: &Q,
        duration: &Q,
        lane: i64,
        window: &(Q, Q),
    ) -> Result<Vec<usize>> {
        let asset = self.resource(element.get_or("ref", ""));
        let name = element
            .get("name")
            .filter(|n| !n.is_empty())
            .or_else(|| asset.and_then(|a| a.get("name")).filter(|n| !n.is_empty()))
            .unwrap_or("Clip")
            .to_string();
        let Some(asset) = asset.filter(|a| a.tag == "asset") else {
            self.warnings.push(format!("{name} refers to a missing asset and was not imported."));
            return Ok(Vec::new());
        };
        let key = self.media_key(asset)?;
        let asset_start = self.media.iter().find(|(k, _, _)| *k == key).map(|(_, _, s)| s.clone()).unwrap_or_default();
        let start = self.local_start(element)?;
        let mapping = self.time_map(element, &name)?;
        let source = |local: &Q| mapping.apply(local) - &asset_start;
        let has_video = asset.get("hasVideo") == Some("1");
        let mut has_audio = asset.get("hasAudio") == Some("1");
        let enable = element.get_or("srcEnable", "all");
        let kind =
            if element.tag == "audio" || lane < 0 || !has_video || enable == "audio" { "audio" } else { "video" };
        let meta = Self::metadata(element);
        let meta_get = |k: &str| meta.iter().find(|(m, _)| m == k).map(|(_, v)| v.clone());
        let mut base = Map::new();
        base.insert("media".into(), Value::from(key.clone()));
        base.insert("name".into(), Value::from(name.clone()));
        base.insert("enabled".into(), Value::from(element.get_or("enabled", "1") != "0"));
        if element.tag == "video" || enable == "video" {
            has_audio = false;
        }
        let mut first = base.clone();
        first.insert("kind".into(), Value::from(kind));
        let Some(clip) = self.placed(first, record, duration, &start, &source, window) else { return Ok(Vec::new()) };
        let track = if kind == "video" {
            Value::from(lane + 1)
        } else if lane < 0 {
            Value::from(lane)
        } else {
            Value::from("audio-auto")
        };
        self.clips[clip].map.insert("track".into(), track);
        let mut produced = vec![clip];
        let audio_start = element.get("audioStart");
        if kind == "video" {
            self.clips[clip].map.insert("embeddedAudio".into(), Value::from(has_audio));
            self.picture(element, clip, &start)?;
        }
        let audio_track = meta_get("audioTrack");
        if kind == "video"
            && has_audio
            && (audio_start.is_some() || audio_track.as_ref().is_some_and(|t| !t.is_empty()))
        {
            let a_start = match audio_start {
                Some(text) => parse_fcpxml_time(text)?,
                None => start.clone(),
            };
            let a_duration = time(element, "audioDuration", Some(duration.clone()))?;
            let mut second = base.clone();
            second.insert("kind".into(), Value::from("audio"));
            if let Some(sound) =
                self.placed(second, &(record + &a_start - &start), &a_duration, &a_start, &source, window)
            {
                self.clips[clip].map.insert("embeddedAudio".into(), Value::from(false));
                let group = meta_get("linkGroup")
                    .filter(|g| !g.is_empty())
                    .unwrap_or_else(|| format!("fcpxml-link-{}", self.links + 1));
                self.links += 1;
                self.clips[clip].map.insert("linkGroup".into(), Value::from(group.clone()));
                self.clips[sound].map.insert("linkGroup".into(), Value::from(group));
                let track_text = audio_track.clone().unwrap_or_default();
                let stripped = track_text.trim_start_matches('-');
                let sound_track = if py::is_digits(stripped) {
                    let number = py::int_text(&track_text)?;
                    if number < BigInt::zero() {
                        Value::from(number.to_i64().unwrap_or(i64::MIN))
                    } else {
                        Value::from("audio-auto")
                    }
                } else {
                    Value::from("audio-auto")
                };
                self.clips[sound].map.insert("track".into(), sound_track);
                self.volume(element, sound, &a_start)?;
                produced.push(sound);
            }
        } else if kind == "audio" || py::truthy(self.clips[clip].map.get("embeddedAudio").unwrap_or(&Value::Null)) {
            self.volume(element, clip, &start)?;
        }
        if let Some(group) = meta_get("linkGroup").filter(|g| !g.is_empty())
            && !self.clips[clip].map.contains_key("linkGroup")
        {
            self.clips[clip].map.insert("linkGroup".into(), Value::from(group));
        }
        Ok(produced)
    }

    fn placed(
        &mut self,
        mut clip: Map<String, Value>,
        record: &Q,
        duration: &Q,
        start: &Q,
        source: &dyn Fn(&Q) -> Q,
        window: &(Q, Q),
    ) -> Option<usize> {
        let head = ratio::max(&Q::zero(), &(&window.0 - record));
        let tail = ratio::max(&Q::zero(), &(record + duration - &window.1));
        if duration - &head - &tail <= Q::zero() {
            return None;
        }
        let first = source(&(start + &head));
        let last = source(&(start + duration - &tail));
        let span = duration - &head - &tail;
        let source_in = ratio::min(&first, &last);
        let speed = (&last - &first).abs() / &span;
        clip.insert("speed".into(), jf(if speed > Q::zero() { float_q(&speed) } else { 1.0 }));
        clip.insert("reverse".into(), Value::from(last < first));
        let source_in = if source_in < Q::zero() {
            let name = py::str_of(clip.get("name").unwrap_or(&Value::Null));
            self.warnings.push(format!("{name} starts before its media; its source in was set to the first frame."));
            Q::zero()
        } else {
            source_in
        };
        clip.insert("in".into(), jf(float_q(&source_in)));
        self.clips.push(ClipRec { map: clip, start: record + &head, duration: span });
        Some(self.clips.len() - 1)
    }

    fn time_map(&mut self, element: &Element, name: &str) -> Result<Mapping> {
        let mut points: Vec<(Q, Q)> = Vec::new();
        for p in element.findall("timeMap/timept") {
            points.push((time(p, "time", None)?, time(p, "value", None)?));
        }
        if points.len() < 2 {
            return Ok(Mapping::Identity);
        }
        points.sort();
        if points.len() > 2 {
            let (t0, v0) = points[0].clone();
            let (t1, v1) = points[points.len() - 1].clone();
            let linear =
                points.iter().all(|(t, v)| ((v - &v0) * (&t1 - &t0) - (&v1 - &v0) * (t - &t0)).abs() < qr(1, 1000));
            if !linear {
                self.warnings
                    .push(format!("{name} has a variable speed ramp; Splice imported its average constant speed."));
            }
            let last = points[points.len() - 1].clone();
            points = vec![points[0].clone(), last];
        }
        let (t0, v0) = points[0].clone();
        let (t1, v1) = points[1].clone();
        if t1 == t0 {
            return Ok(Mapping::Constant(v0));
        }
        Ok(Mapping::Linear(t0, v0, t1, v1))
    }

    fn keyframes(
        param: &Element,
        origin: &Q,
        convert: &dyn Fn(&str) -> std::result::Result<f64, String>,
    ) -> Vec<(f64, f64)> {
        let mut points = Vec::new();
        for key in param.findall("keyframeAnimation/keyframe") {
            let Ok(at) = time(key, "time", None) else { continue };
            let Ok(value) = convert(key.get_or("value", "")) else { continue };
            points.push((float_q(&(at - origin)), value));
        }
        // every key goes on; the project builder keeps 2,000 a property and reports the rest
        points.into_iter().filter(|(_, v)| v.is_finite()).collect()
    }

    fn picture(&mut self, element: &Element, clip: usize, start: &Q) -> Result<()> {
        let aspect = self.width as f64 / self.height as f64;
        let name = py::str_of(self.clips[clip].map.get("name").unwrap_or(&Value::Null));
        let first_word = |v: &str| -> std::result::Result<f64, String> {
            let word = v.split_whitespace().next().ok_or("list index out of range")?;
            py::float_text(word)
        };
        if let Some(transform) = element.find("adjust-transform") {
            let pair = |text: &str| -> std::result::Result<(f64, f64), String> {
                let parts: Vec<&str> = text.split_whitespace().take(2).collect();
                if parts.len() < 2 {
                    // float() runs on what there is before the unpacking fails
                    for p in &parts {
                        py::float_text(p)?;
                    }
                    return Err("not enough values to unpack".into());
                }
                Ok((py::float_text(parts[0])?, py::float_text(parts[1])?))
            };
            let parsed = (|| -> std::result::Result<(f64, f64, f64, f64, f64), String> {
                let (x, y) = pair(transform.get_or("position", "0 0"))?;
                let (sx, sy) = pair(transform.get_or("scale", "1 1"))?;
                let rotation = py::float_text(transform.get_or("rotation", "0"))?;
                Ok((x, y, sx, sy, rotation))
            })();
            let (x, y, sx, sy, rotation) = match parsed {
                Ok(values) => values,
                Err(_) => {
                    self.warnings.push(format!("{name}: its transform could not be read."));
                    (0.0, 0.0, 1.0, 1.0, 0.0)
                }
            };
            if (sx - sy).abs() > 1e-6 {
                self.warnings.push(format!(
                    "{name}: non-uniform scale {} x {} imported as {}.",
                    py::g(sx),
                    py::g(sy),
                    py::g(sx)
                ));
            }
            let mut tf = Map::new();
            tf.insert("x".into(), jf(py::round_to(x / aspect, 6)));
            tf.insert("y".into(), jf(py::round_to(-y, 6)));
            tf.insert("scale".into(), jf(py::round_to(sx * 100.0, 6)));
            tf.insert("rotation".into(), jf(py::round_to(-rotation, 6)));
            self.clips[clip].map.insert("transform".into(), Value::Object(tf));
            let mut keys: Vec<(&str, Vec<(f64, f64)>)> = Vec::new();
            for param in transform.findall("param") {
                match param.get("name") {
                    Some("position") => {
                        // X and Y are read from the same key, so that a key that cannot be read is
                        // skipped for both.
                        let (mut xs, mut ys, mut skipped) = (Vec::new(), Vec::new(), 0);
                        for key in param.findall("keyframeAnimation/keyframe") {
                            let at = time(key, "time", None).ok();
                            let mut words = key.get_or("value", "").split_whitespace();
                            let both = words.next().zip(words.next());
                            match (at, both.map(|(x, y)| (py::float_text(x), py::float_text(y)))) {
                                (Some(at), Some((Ok(x), Ok(y)))) if x.is_finite() && y.is_finite() => {
                                    let t = float_q(&(at - start));
                                    xs.push((t, py::round_to(x / aspect, 6)));
                                    ys.push((t, -y));
                                }
                                _ => skipped += 1,
                            }
                        }
                        if skipped > 0 {
                            self.warnings.push(format!(
                                "{name}: {skipped} position keyframe{} could not be read and {} skipped.",
                                if skipped == 1 { "" } else { "s" },
                                if skipped == 1 { "was" } else { "were" }
                            ));
                        }
                        set_key(&mut keys, "x", xs);
                        set_key(&mut keys, "y", ys);
                    }
                    Some("scale") => {
                        let points = Self::keyframes(param, start, &first_word)
                            .into_iter()
                            .map(|(t, v)| (t, v * 100.0))
                            .collect();
                        set_key(&mut keys, "scale", points);
                    }
                    Some("rotation") => {
                        let points =
                            Self::keyframes(param, start, &py::float_text).into_iter().map(|(t, v)| (t, -v)).collect();
                        set_key(&mut keys, "rotation", points);
                    }
                    _ => {}
                }
            }
            if keys.iter().any(|(_, v)| !v.is_empty()) {
                let target = keyframes_map(&mut self.clips[clip].map);
                for (key, points) in keys.into_iter().filter(|(_, v)| !v.is_empty()) {
                    target.insert(key.into(), points_json(&points));
                }
            }
        }
        if let Some(blend) = element.find("adjust-blend") {
            match py::float_text(blend.get_or("amount", "1")) {
                Ok(amount) => {
                    let low = if amount > 0.0 { amount } else { 0.0 };
                    let clamped = if low < 1.0 { low } else { 1.0 };
                    self.clips[clip].map.insert("opacity".into(), jf(py::round_to(clamped * 100.0, 6)));
                }
                Err(_) => self.warnings.push(format!("{name}: its opacity could not be read.")),
            }
            if let Some(param) = blend.find("param[@name='amount']") {
                let points = Self::keyframes(param, start, &py::float_text);
                if !points.is_empty() {
                    let scaled: Vec<(f64, f64)> = points.into_iter().map(|(t, v)| (t, v * 100.0)).collect();
                    keyframes_map(&mut self.clips[clip].map).insert("opacity".into(), points_json(&scaled));
                }
            }
        }
        for tag in ["adjust-crop", "adjust-corners", "filter-video", "adjust-stabilization"] {
            if element.find(tag).is_some() {
                self.warnings.push(format!("{name}: {tag} is not supported in Splice and was not imported."));
            }
        }
        Ok(())
    }

    fn volume(&mut self, element: &Element, clip: usize, origin: &Q) -> Result<()> {
        let Some(adjust) = element.find("adjust-volume") else { return Ok(()) };
        let name = py::str_of(self.clips[clip].map.get("name").unwrap_or(&Value::Null));
        if let Some(amount) = adjust.get("amount").filter(|a| !a.is_empty()) {
            match percent(amount) {
                Ok(v) => {
                    self.clips[clip].map.insert("volume".into(), jf(v));
                }
                Err(_) => self.warnings.push(format!("{name}: its volume could not be read.")),
            }
        }
        let Some(param) = adjust.find("param[@name='amount']") else { return Ok(()) };
        if let Some(fade) = param.find("fadeIn") {
            let length = float_q(&time(fade, "duration", None)?);
            self.clips[clip].map.insert("fadeIn".into(), jf(length));
        }
        if let Some(fade) = param.find("fadeOut") {
            let length = float_q(&time(fade, "duration", None)?);
            self.clips[clip].map.insert("fadeOut".into(), jf(length));
        }
        let points = Self::keyframes(param, origin, &percent);
        if !points.is_empty() {
            keyframes_map(&mut self.clips[clip].map).insert("volume".into(), points_json(&points));
        }
        for tag in ["adjust-panner", "filter-audio", "adjust-EQ", "adjust-loudness"] {
            if element.find(tag).is_some() {
                self.warnings.push(format!("{name}: {tag} is not supported in Splice and was not imported."));
            }
        }
        Ok(())
    }

    fn title(&mut self, element: &Element, record: &Q, duration: &Q, lane: i64, window: &(Q, Q)) -> Result<Vec<usize>> {
        let text = element.findall("text").iter().map(|n| n.itertext()).collect::<Vec<_>>().join("\n");
        let head = ratio::max(&Q::zero(), &(&window.0 - record));
        let tail = ratio::max(&Q::zero(), &(record + duration - &window.1));
        if duration - &head - &tail <= Q::zero() {
            return Ok(Vec::new());
        }
        let name = element.get("name").filter(|n| !n.is_empty()).unwrap_or("Title").to_string();
        let shown = if !text.is_empty() {
            text.clone()
        } else {
            element.get("name").filter(|n| !n.is_empty()).unwrap_or("Title").to_string()
        };
        let mut clip = Map::new();
        clip.insert("kind".into(), Value::from("title"));
        clip.insert("name".into(), Value::from(name.clone()));
        clip.insert("text".into(), Value::from(shown));
        clip.insert("track".into(), Value::from((lane + 1).max(1)));
        clip.insert("enabled".into(), Value::from(element.get_or("enabled", "1") != "0"));
        let mut title_style = Map::new();
        if let Some(style) = element.find("text-style-def/text-style") {
            if let Some(font) = style.get("font").filter(|f| !f.is_empty()) {
                title_style.insert("fontFamily".into(), Value::from(py::take(font, 80)));
            }
            let parsed = (|| -> std::result::Result<(), String> {
                if let Some(size) = style.get("fontSize").filter(|s| !s.is_empty()) {
                    title_style.insert("fontSize".into(), jf(py::round_to(py::float_text(size)? / 10.8, 4)));
                }
                if let Some(color) = style.get("fontColor").filter(|c| !c.is_empty()) {
                    let parts: Vec<&str> = color.split_whitespace().take(3).collect();
                    let mut channels = Vec::new();
                    for part in &parts {
                        let value = py::float_text(part)? * 255.0;
                        if !value.is_finite() {
                            return Err("cannot convert float to integer".into());
                        }
                        // round() gives an integer of any size; only the clamp to 0-255 matters
                        channels.push(value.round_ties_even().clamp(0.0, 255.0) as i64);
                    }
                    if channels.len() < 3 {
                        return Err("not enough values to unpack".into());
                    }
                    title_style.insert(
                        "color".into(),
                        Value::from(format!("#{:02x}{:02x}{:02x}", channels[0], channels[1], channels[2])),
                    );
                }
                Ok(())
            })();
            if parsed.is_err() {
                self.warnings.push(format!("Title \"{name}\": its text style could not be read."));
            }
            if let Some(align) = style.get("alignment").filter(|a| ["left", "center", "right"].contains(a)) {
                title_style.insert("align".into(), Value::from(align));
            }
            let (weight, italic) = face_style(style);
            if weight != 400.0 {
                title_style.insert("fontWeight".into(), jf(weight));
            }
            if italic {
                title_style.insert("fontStyle".into(), Value::from("italic"));
            }
        }
        if let Some(transform) = element.find("adjust-transform") {
            let parts: Vec<&str> = transform.get_or("position", "0 0").split_whitespace().take(2).collect();
            if parts.len() == 2
                && let (Ok(x), Ok(y)) = (py::float_text(parts[0]), py::float_text(parts[1]))
            {
                // Its scale and turn are the clip's, about the middle of the frame: the anchor is
                // where the text would be without them.
                let one = |name: &str, d: &str| -> f64 {
                    let first = transform.get_or(name, d).split_whitespace().next().map(py::float_text);
                    first.and_then(|v| v.ok()).filter(|v| v.is_finite()).unwrap_or(0.0)
                };
                let (asked, turn) = (one("scale", "1"), one("rotation", "0"));
                let scale = asked.clamp(0.1, 4.0);
                let sides: Vec<&str> = transform.get_or("scale", "1").split_whitespace().take(2).collect();
                if scale != asked || (sides.len() == 2 && sides[0] != sides[1]) {
                    self.warnings.push(format!(
                        "Title \"{name}\": its scale {} was imported as {} %.",
                        sides.join(" by "),
                        number(py::round_to(scale * 100.0, 4))
                    ));
                }
                let aspect = self.width as f64 / self.height as f64;
                let (sin, cos) = (-turn).to_radians().sin_cos();
                // (A place that is no number cannot be turned or moved: it is left out later on.)
                let near = x.is_finite() && y.is_finite();
                let (ax, ay) = if near { ((x * cos - y * sin) / scale, (x * sin + y * cos) / scale) } else { (x, y) };
                let anchor = (py::round_to(50.0 + ax / aspect, 4), py::round_to(50.0 - ay, 4));
                // An anchor is in the frame: what is left of the way there is the clip's position.
                let held = if near { (anchor.0.clamp(0.0, 100.0), anchor.1.clamp(0.0, 100.0)) } else { anchor };
                let moved = if held == anchor || !near {
                    (0.0, 0.0)
                } else {
                    let (ax, ay) = ((held.0 - 50.0) * aspect, 50.0 - held.1);
                    let (px, py_) = (scale * (ax * cos + ay * sin), scale * (ay * cos - ax * sin));
                    (py::round_to((x - px) / aspect, 4), py::round_to(py_ - y, 4))
                };
                if scale != 1.0 || turn != 0.0 || moved != (0.0, 0.0) {
                    let mut tf = Map::new();
                    tf.insert("x".into(), jf(moved.0));
                    tf.insert("y".into(), jf(moved.1));
                    tf.insert("scale".into(), jf(py::round_to(scale * 100.0, 6)));
                    tf.insert("rotation".into(), jf(py::round_to((-turn + 180.0).rem_euclid(360.0) - 180.0, 6)));
                    clip.insert("transform".into(), Value::Object(tf));
                }
                title_style.insert("x".into(), jf(held.0));
                title_style.insert("y".into(), jf(held.1));
            }
        }
        if !title_style.is_empty() {
            clip.insert("titleStyle".into(), Value::Object(title_style));
        }
        self.clips.push(ClipRec { map: clip, start: record + &head, duration: duration - &head - &tail });
        Ok(vec![self.clips.len() - 1])
    }

    fn attach_transition(&mut self, produced: &[usize], before: Q, length: &Q, element: &Element) {
        let mut names: Vec<&str> = Vec::new();
        for f in &element.children {
            if f.tag == "filter-video" || f.tag == "filter-audio" {
                let name = f.get_or("name", "");
                if !names.contains(&name) {
                    names.push(name);
                }
            }
        }
        let name = format!("{} {}", element.get_or("name", ""), names.join(" "));
        let kind = if name.contains("Fade To Color") || name.contains("Dip") {
            "fade"
        } else if name.contains("Wipe") {
            "wipe"
        } else {
            "dissolve"
        };
        if kind == "dissolve" && !["Cross Dissolve", "Audio Crossfade", "Dissolve"].iter().any(|n| name.contains(n)) {
            self.warnings.push(format!(
                "Transition \"{}\" was imported as a cross dissolve.",
                element.get("name").map(str::to_string).unwrap_or_else(|| "None".into())
            ));
        }
        for index in produced {
            let clip = &mut self.clips[*index];
            if clip.map.get("kind").and_then(Value::as_str) == Some("title") {
                continue;
            }
            let mut transition = Map::new();
            transition.insert("transition".into(), Value::from(kind));
            transition.insert("transitionDuration".into(), jf(float_q(length)));
            transition.insert("transitionBefore".into(), jf(float_q(&ratio::max(&Q::zero(), &before))));
            clip.map.insert("transition".into(), Value::Object(transition));
        }
    }
}

fn capitalize(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + &chars.as_str().to_lowercase(),
        None => String::new(),
    }
}

fn set_key(keys: &mut Vec<(&'static str, Vec<(f64, f64)>)>, key: &'static str, points: Vec<(f64, f64)>) {
    match keys.iter_mut().find(|(k, _)| *k == key) {
        Some(slot) => slot.1 = points,
        None => keys.push((key, points)),
    }
}

fn keyframes_map(map: &mut Map<String, Value>) -> &mut Map<String, Value> {
    if !map.get("keyframes").is_some_and(Value::is_object) {
        map.insert("keyframes".into(), Value::Object(Map::new()));
    }
    match map.get_mut("keyframes") {
        Some(Value::Object(m)) => m,
        _ => unreachable!("just inserted an object"),
    }
}

fn points_json(points: &[(f64, f64)]) -> Value {
    Value::Array(
        points
            .iter()
            .map(|(t, v)| {
                let mut point = Map::new();
                point.insert("time".into(), jf(*t));
                point.insert("value".into(), jf(*v));
                Value::Object(point)
            })
            .collect(),
    )
}

/// `fcpxml.read(data, budget)`: the reference-shaped project.
pub fn read(data: &[u8], budget: &mut Budget, roots: &MediaRoots) -> Result<Value> {
    let root = xml::parse(data)?;
    let mut reader = Reader::new(&root, budget)?;
    reader.run()?;
    let clips: Vec<Value> = reader
        .clips
        .iter()
        .map(|c| {
            let mut map = c.map.clone();
            map.insert("start".into(), jf(float_q(&c.start)));
            map.insert("duration".into(), jf(float_q(&c.duration)));
            Value::Object(map)
        })
        .collect();
    let media: Vec<Value> = reader.media.iter().map(|(_, record, _)| Value::Object(record.clone())).collect();
    project::build_project(
        Timeline {
            name: reader.name.clone(),
            rate: reader.rate.clone(),
            width: reader.width,
            height: reader.height,
            media,
            clips,
            markers: reader.markers.clone(),
            warnings: reader.warnings.clone(),
            start_frames: reader.start_frames.clone().map(|f| StartFrames::Exact(ratio::qi(&f))),
            drop: Some(reader.drop),
        },
        roots,
    )
}

/// The names of the weights, by hundreds, as fonts call them.
const WEIGHTS: [&str; 9] =
    ["Thin", "ExtraLight", "Light", "Regular", "Medium", "SemiBold", "Bold", "ExtraBold", "Black"];

/// A `fontFace`: the weight's name (the nearest) and slant.
fn face_name(weight: f64, italic: bool) -> String {
    let name = WEIGHTS[((weight / 100.0).round() as usize).clamp(1, 9) - 1];
    match (name, italic) {
        ("Regular", true) => "Italic".into(),
        (n, true) => format!("{n} Italic"),
        (n, false) => n.into(),
    }
}

/// The weight and slant of a `text-style`: its `fontFace` in words, or its `bold` and `italic`.
fn face_style(style: &Element) -> (f64, bool) {
    let face: String = style.get_or("fontFace", "").to_lowercase().chars().filter(|c| c.is_alphabetic()).collect();
    let on = |k: &str| style.get_or(k, "0") == "1";
    let upright = face.replace("italic", "").replace("oblique", "");
    let named = WEIGHTS.iter().position(|w| w.to_lowercase() == upright).map(|i| (i as f64 + 1.0) * 100.0);
    let weight = named.unwrap_or(if on("bold") { 700.0 } else { 400.0 });
    (weight, on("italic") || upright.len() < face.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_and_gains() {
        assert_eq!(number(1.0), "1");
        assert_eq!(number(0.5), "0.5");
        assert_eq!(number(1e-7), "0.0000001");
        assert_eq!(number(1e16), "10000000000000000");
        assert_eq!(number(-0.0), "0");
        assert_eq!(number(-1.25), "-1.25");
        assert_eq!(db(50.0), "-6.0206dB");
        assert_eq!(db(0.0), "-96dB");
        assert_eq!(percent("-6.0206dB").unwrap(), 50.0);
        assert!(percent("xdB").is_err());
    }

    #[test]
    fn splitlines_like_python() {
        assert_eq!(splitlines("a\r\nb\rc\nd\u{2028}e"), vec!["a", "b", "c", "d", "e"]);
        assert_eq!(splitlines("a\n"), vec!["a"]);
        assert!(splitlines("").is_empty());
    }
}
