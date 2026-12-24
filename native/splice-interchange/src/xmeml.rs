//! Final Cut Pro 7 XML (`xmeml` version 5) export and import: a port of the reference's
//! `interchange/xmeml.py`.
//!
//! Premiere Pro reads no FCPXML 1.x; its XML route is FCP 7 XML, which DaVinci Resolve and Avid
//! import too. The layout follows what Premiere Pro 27 itself writes for a comparable timeline:
//!
//! * every `clipitem` counts in the **sequence timebase**: `start`/`end` are record frames and
//!   `in`/`out` are frames of the clip's own (retimed) media timeline; `pproTicksIn` and
//!   `pproTicksOut` give the exact source position (254 016 000 000 ticks a second);
//! * a clip next to a transition has `start` or `end` of `-1` and its `in`/`out` run across the
//!   whole `transitionitem`, which carries `alignment` and `cutPointTicks`;
//! * each `file` is defined once with `pathurl`, its own `rate`, `duration`, `timecode` and media
//!   characteristics, and referenced by id afterwards;
//! * stereo sound is two mono tracks, one clipitem per channel; a picture clip's own sound is
//!   written on `V1 sound` tracks; `link` elements tie picture and sound;
//! * speed and reverse are Premiere's `Time Remap` filter; clip gain, fades and volume keyframes
//!   are `Audio Levels`; scale, position and rotation are `Basic Motion`; opacity is `Opacity`;
//! * titles are `generatoritem` Text generators, markers are `marker` elements, and the sequence
//!   carries its start `timecode`; a clip's markers count from its `in`, which a comment at the
//!   head says ([`COUNTED`]): earlier files counted from the start of the media.
//!
//! Untrusted input never panics: every number read is bounded (`_int` refuses beyond 10^18),
//! arithmetic on them is exact (rationals) or widened, and the tree is at most 64 levels deep.

use std::collections::{BTreeSet, HashMap, HashSet};

use num_bigint::BigInt;
use num_traits::{One, Signed, ToPrimitive, Zero};
use serde_json::{Map, Value};
use splice_model::edit::titles::{StyleOf, left_out};

use crate::budget::Budget;
use crate::cut::{Cut, Event, Marker, Report, Result, marker_length};
use crate::media::{self, MediaRoots, Source};
use crate::project::{self, StartFrames, Timeline};
use crate::py::{self, jf};
use crate::ratio::{self, Q, q, qi, qr};
use crate::timecode;
use crate::xml::{self, Element};

const FORMAT: &str = "XML";
const VERSION: &str = "5";
const TICKS: i64 = 254_016_000_000;
const HEADER: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE xmeml>\n";
/// Says how the clip markers of a file are counted: Splice before this, and the reference still,
/// counted them from the start of the media, and nothing else in their files tells the two apart.
const COUNTED: &str = "<!-- Splice: clip markers count from the in point of their clip -->\n";
/// +12 dB, the Audio Levels maximum.
const MAX_LEVEL: f64 = 3.98109;
/// The highest frame rate a timebase can name.
const MAX_TIMEBASE: i64 = 300;

// -- Python text rules ------------------------------------------------------------------------

/// `(text or default)`: ElementTree's `findtext` of a missing element is `None`, of an empty one `''`;
/// both are falsy.
fn or<'a>(text: &'a Option<String>, default: &'a str) -> &'a str {
    match text {
        Some(t) if !t.is_empty() => t,
        _ => default,
    }
}

/// `x.py::strip().upper() == word`.
fn upper_is(text: &Option<String>, word: &str) -> bool {
    py::strip(or(text, "")).to_uppercase() == word
}

/// `_float(text)`: `float(str(text).py::strip())` when finite.
fn float_text(text: Option<&str>) -> Option<f64> {
    py::parse_float(py::strip(text?)).filter(|x| x.is_finite())
}

/// `Fraction(repr(float(x)))`.
fn frac_repr(x: f64) -> Result<Q> {
    ratio::from_repr(x).ok_or_else(|| format!("Invalid literal for Fraction: {}", py::repr_str(&py::repr(x))).into())
}

/// `math.ceil(Fraction)`.
fn ceil(value: &Q) -> BigInt {
    -ratio::floor(&-value)
}

fn big_f64(value: &BigInt) -> f64 {
    ratio::to_f64(&qi(value))
}

// -- shared helpers ---------------------------------------------------------------------------

fn text_el(parent: &mut Element, tag: &str, value: impl std::fmt::Display) -> usize {
    let element = parent.sub(tag, &[]);
    element.text = value.to_string();
    parent.children.len() - 1
}

fn bool_text(value: bool) -> &'static str {
    if value { "TRUE" } else { "FALSE" }
}

fn rate_el(parent: &mut Element, rate: &Q) -> Result<()> {
    let base = timecode::nominal(rate)?;
    let element = parent.sub("rate", &[]);
    text_el(element, "timebase", base);
    text_el(element, "ntsc", bool_text(*rate.denom() == BigInt::from(1001)));
    Ok(())
}

/// `_number(value)`: six decimals, trailing zeros and point dropped, never `-0`.
fn number(value: f64) -> String {
    let text = py::fixed(value, 6);
    let text = text.trim_end_matches('0').trim_end_matches('.');
    if text == "-0" || text.is_empty() { "0".into() } else { text.to_string() }
}

fn marker_el(parent: &mut Element, marker: &Marker, at: &BigInt, out: Option<BigInt>) {
    let element = parent.sub("marker", &[]);
    text_el(element, "comment", &marker.note);
    text_el(element, "name", &marker.name);
    text_el(element, "in", at);
    let out = out.unwrap_or_else(|| if marker.duration != 0 { at + marker.duration } else { BigInt::from(-1) });
    text_el(element, "out", out);
}

/// `pathurl(path)`: a path as FCP 7 XML writes it, `file://localhost/...`; Windows drives as `C%3a`.
pub fn pathurl(path: &str) -> String {
    let b = path.as_bytes();
    if b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/') {
        let parts: Vec<String> = path[3..].split(['\\', '/']).map(|p| media::quote(p, "")).collect();
        return format!("file://localhost/{}%3a/{}", (b[0] as char).to_ascii_uppercase(), parts.join("/"));
    }
    if let Some(rest) = path.strip_prefix("\\\\")
        && let Some(end) = rest.find(['\\', '/'])
        && end > 0
    {
        let parts: Vec<String> = rest[end + 1..].split(['\\', '/']).map(|p| media::quote(p, "")).collect();
        return format!("file://{}/{}", media::quote(&rest[..end], ""), parts.join("/"));
    }
    if path.starts_with('/') {
        return format!("file://localhost{}", media::quote(path, "/"));
    }
    media::quote(path, "")
}

/// `^[A-Za-z][A-Za-z0-9+.-]+://`
fn has_scheme(text: &str) -> bool {
    let b = text.as_bytes();
    if b.is_empty() || !b[0].is_ascii_alphabetic() {
        return false;
    }
    let mut i = 1;
    while i < b.len() && (b[i].is_ascii_alphanumeric() || matches!(b[i], b'+' | b'.' | b'-')) {
        i += 1;
    }
    i >= 2 && text[i..].starts_with("://")
}

/// `urlsplit(text)`'s netloc and path for a URL whose scheme is `file` (Python 3.14 rules: tab,
/// CR and LF removed, query and fragment dropped, bracketed hosts checked).
fn urlsplit_file(text: &str) -> std::result::Result<(String, String), String> {
    let url: String =
        text.trim_start_matches(|c: char| c <= ' ').chars().filter(|c| !matches!(c, '\t' | '\r' | '\n')).collect();
    let mut rest: &str = &url;
    if let Some(i) = url.find(':')
        && i > 0
        && url.as_bytes()[0].is_ascii_alphabetic()
        && url[..i].bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
    {
        rest = &url[i + 1..];
    }
    let mut netloc = String::new();
    if let Some(after) = rest.strip_prefix("//") {
        let delim = after.find(['/', '?', '#']).unwrap_or(after.len());
        netloc = after[..delim].to_string();
        rest = &after[delim..];
        let (open, close) = (netloc.contains('['), netloc.contains(']'));
        if open != close {
            return Err("Invalid IPv6 URL".into());
        }
        if open && close {
            check_bracketed_netloc(&netloc)?;
        }
    }
    let rest = rest.split('#').next().unwrap_or("");
    let rest = rest.split('?').next().unwrap_or("");
    Ok((netloc, rest.to_string()))
}

fn check_bracketed_netloc(netloc: &str) -> std::result::Result<(), String> {
    let host_port = netloc.rsplit_once('@').map_or(netloc, |(_, h)| h);
    let hostname = match host_port.split_once('[') {
        Some((before, bracketed)) => {
            if !before.is_empty() {
                return Err("Invalid IPv6 URL".into());
            }
            let (hostname, port) = bracketed.split_once(']').unwrap_or((bracketed, ""));
            if !port.is_empty() && !port.starts_with(':') {
                return Err("Invalid IPv6 URL".into());
            }
            hostname
        }
        None => host_port.split_once(':').map_or(host_port, |(h, _)| h),
    };
    if let Some(future) = hostname.strip_prefix('v') {
        // \Av[a-fA-F0-9]+\..+\z
        let hex = future.bytes().take_while(u8::is_ascii_hexdigit).count();
        let tail = future.get(hex + 1..).unwrap_or("");
        let ok = hex > 0 && future[hex..].starts_with('.') && !tail.is_empty() && !tail.contains('\n');
        if !ok {
            return Err("IPvFuture address is invalid".into());
        }
        return Ok(());
    }
    if is_ipv4(hostname) {
        return Err("An IPv4 address cannot be in brackets".into());
    }
    let (address, scope) = hostname.split_once('%').unwrap_or((hostname, ""));
    let valid = (hostname.split_once('%').is_none() || !scope.is_empty())
        && address.is_ascii()
        && address.parse::<std::net::Ipv6Addr>().is_ok();
    if !valid {
        return Err(format!("{} does not appear to be an IPv4 or IPv6 address", py::repr_str(hostname)));
    }
    Ok(())
}

/// `ipaddress.IPv4Address(text)` succeeds.
fn is_ipv4(text: &str) -> bool {
    let parts: Vec<&str> = text.split('.').collect();
    parts.len() == 4
        && parts.iter().all(|p| {
            !p.is_empty()
                && p.len() <= 3
                && p.bytes().all(|b| b.is_ascii_digit())
                && !(p.len() > 1 && p.starts_with('0'))
                && p.parse::<u32>().is_ok_and(|v| v <= 255)
        })
}

/// `path_from_pathurl(value)`: a `pathurl` (or bare path) as a local path.
pub fn path_from_pathurl(value: &str) -> std::result::Result<String, String> {
    let text = py::strip(value);
    if text.is_empty() || text.chars().count() > 4096 {
        return Err("Media path is empty or too long".into());
    }
    if !text.to_lowercase().starts_with("file:") {
        if has_scheme(text) {
            return Err(format!("Unsupported media URL scheme in {}", py::repr_str(&py::take(text, 80))));
        }
        return Ok(media::unquote(text));
    }
    let (host, raw) = urlsplit_file(text)?;
    let mut path = media::unquote(&raw);
    if !host.is_empty() && host.to_lowercase() != "localhost" {
        path = format!("\\\\{}{}", media::unquote(&host), path.replace('/', "\\"));
    } else {
        let b = path.as_bytes();
        if b.len() >= 4 && b[0] == b'/' && b[1].is_ascii_alphabetic() && b[2] == b':' && (b[3] == b'/' || b[3] == b'\\')
        {
            path = path[1..].replace('/', "\\");
        }
    }
    if path.contains('\0') {
        return Err("Media path contains a NUL byte".into());
    }
    Ok(path)
}

/// The pixel aspect ratio an FCP 7 XML `pixelaspectratio` name stands for.
fn pixel_aspect(name: Option<&str>, anamorphic: bool) -> Q {
    let key = py::strip(match name {
        Some(n) if !n.is_empty() => n,
        _ => "square",
    });
    let mut par = match key {
        "NTSC-601" => qr(10, 11),
        "PAL-601" => qr(12, 11),
        "HD-(960x720)" | "HD-(1440x1080)" | "DVCPROHD-720p" | "DVCPROHD-1080i50" => qr(4, 3),
        "HD-(1280x1080)" | "DVCPROHD-1080i60" => qr(3, 2),
        _ => q(1),
    };
    if anamorphic && (key == "NTSC-601" || key == "PAL-601") {
        par = par * q(4) / q(3);
    }
    par
}

type Size = (Option<i64>, Option<i64>);

/// `(pixelaspectratio, anamorphic, exact)` for a sample aspect ratio.
fn pixel_aspect_name(sar: Option<&Q>, width: Option<i64>, height: Option<i64>) -> (&'static str, bool, bool) {
    let Some(sar) = sar.filter(|s| !s.is_zero()) else {
        return ("square", false, true);
    };
    if (sar - q(1)).abs() < qr(1, 100) {
        return ("square", false, true);
    }
    let size = (width, height);
    let ntsc = [(Some(720), Some(480)), (Some(720), Some(486))];
    let table: [(&'static str, Q, bool, &[Size]); 7] = [
        ("HD-(1440x1080)", qr(4, 3), false, &[(Some(1440), Some(1080))]),
        ("HD-(1280x1080)", qr(3, 2), false, &[(Some(1280), Some(1080))]),
        ("HD-(960x720)", qr(4, 3), false, &[(Some(960), Some(720))]),
        ("NTSC-601", qr(10, 11), false, &ntsc),
        ("NTSC-601", qr(40, 33), true, &ntsc),
        ("PAL-601", qr(12, 11), false, &[(Some(720), Some(576))]),
        ("PAL-601", qr(16, 11), true, &[(Some(720), Some(576))]),
    ];
    for (name, value, anamorphic, sizes) in table {
        if sizes.contains(&size) && (sar - value).abs() < qr(1, 50) {
            return (name, anamorphic, true);
        }
    }
    ("square", false, false)
}

/// `_at(points, frame, default)`: linear interpolation of `(frame, value)` keyframes.
fn at(points: &[(i64, f64)], frame: i64, default: f64) -> f64 {
    let Some(first) = points.first() else {
        return default;
    };
    if frame <= first.0 {
        return first.1;
    }
    for pair in points.windows(2) {
        let ((t0, v0), (t1, v1)) = (pair[0], pair[1]);
        if frame <= t1 {
            return if t1 != t0 {
                v0 + (v1 - v0) * ((frame as i128 - t0 as i128) as f64) / ((t1 as i128 - t0 as i128) as f64)
            } else {
                v1
            };
        }
    }
    points.last().map_or(default, |p| p.1)
}

// -- export -----------------------------------------------------------------------------------

#[derive(Clone)]
enum Pv {
    Num(f64),
    Bool(bool),
    Pair(f64, f64),
}

struct Param {
    id: &'static str,
    label: &'static str,
    range: Option<(f64, f64)>,
    value: Pv,
    keys: Vec<(BigInt, Pv)>,
}

fn value_el(parent: &mut Element, value: &Pv) {
    let element = parent.sub("value", &[]);
    match value {
        Pv::Pair(h, v) => {
            text_el(element, "horiz", number(*h));
            text_el(element, "vert", number(*v));
        }
        Pv::Bool(b) => element.text = bool_text(*b).into(),
        Pv::Num(x) => element.text = number(*x),
    }
}

#[allow(clippy::too_many_arguments)]
fn filter_el(
    parent: &mut Element,
    name: &str,
    effect_id: &str,
    category: &str,
    kind: &str,
    mediatype: &str,
    params: Vec<Param>,
) {
    let filter = parent.sub("filter", &[]);
    let effect = filter.sub("effect", &[]);
    text_el(effect, "name", name);
    text_el(effect, "effectid", effect_id);
    text_el(effect, "effectcategory", category);
    text_el(effect, "effecttype", kind);
    text_el(effect, "mediatype", mediatype);
    for p in params {
        let param = effect.sub("parameter", &[("authoringApp", "PremierePro".to_string())]);
        text_el(param, "parameterid", p.id);
        text_el(param, "name", p.label);
        if let Some((low, high)) = p.range {
            text_el(param, "valuemin", number(low));
            text_el(param, "valuemax", number(high));
        }
        value_el(param, &p.value);
        for (when, value) in &p.keys {
            let keyframe = param.sub("keyframe", &[]);
            text_el(keyframe, "when", when);
            value_el(keyframe, value);
        }
    }
}

/// Where a written clipitem is: section (0 video, 1 audio), track, child index, its position
/// among the track's items (Premiere's clip index) and its id.
#[derive(Clone)]
struct Item {
    section: usize,
    track: usize,
    child: usize,
    position: usize,
    id: String,
}

type ItemKey = (String, &'static str, i64);

#[derive(Default)]
struct ItemOf {
    entries: Vec<(ItemKey, Item)>,
    index: HashMap<ItemKey, usize>,
}

impl ItemOf {
    fn insert(&mut self, key: ItemKey, item: Item) {
        match self.index.get(&key) {
            Some(&at) => self.entries[at].1 = item,
            None => {
                self.index.insert(key.clone(), self.entries.len());
                self.entries.push((key, item));
            }
        }
    }
}

type Edges = HashMap<(bool, String), i64>;

struct Writer<'a> {
    cut: &'a Cut,
    report: Report,
    rate: Q,
    uses: Option<HashMap<Option<usize>, Vec<Q>>>,
    file_frames: HashMap<usize, BigInt>,
    files: HashMap<String, String>,
    file_count: usize,
    masters: HashMap<String, String>,
    items: usize,
    marked: HashSet<String>,
    rounded: Q,
    from_black: HashSet<String>,
    by_id: HashMap<String, usize>,
}

impl<'a> Writer<'a> {
    fn label(&self, event: &Event) -> Result<String> {
        let track = format!("{}{}", if event.track < 0 { 'A' } else { 'V' }, event.track.unsigned_abs());
        let name = if event.name.is_empty() { "Clip" } else { &event.name };
        let tc = timecode::frames_timecode_big(
            &(BigInt::from(self.cut.tc_start) + event.record_in),
            &self.rate,
            self.cut.drop,
        )?;
        Ok(format!("{name} ({track} at {tc})"))
    }

    fn note(&mut self, event: &Event, message: &str) -> Result<()> {
        let label = self.label(event)?;
        self.report.add(FORMAT, format!("{label}: {message}"));
        Ok(())
    }

    fn source(&self, event: &Event) -> Result<(usize, &'a Source)> {
        let cut: &'a Cut = self.cut;
        event
            .source
            .and_then(|i| cut.sources.get(i).map(|s| (i, s)))
            .ok_or_else(|| "'NoneType' object has no attribute 'channels'".into())
    }

    fn uses(&mut self, index: usize) -> Vec<Q> {
        if self.uses.is_none() {
            let mut uses: HashMap<Option<usize>, Vec<Q>> = HashMap::new();
            for e in &self.cut.events {
                uses.entry(e.source).or_default().push(&e.source_in + e.source_span());
            }
            self.uses = Some(uses);
        }
        self.uses.as_ref().and_then(|u| u.get(&Some(index))).cloned().unwrap_or_default()
    }

    fn file_rate(&self, source: &Source) -> Q {
        match &source.rate {
            Some(rate) if !rate.is_zero() && !source.still => rate.clone(),
            _ => self.rate.clone(),
        }
    }

    fn file_frames(&mut self, index: usize, source: &Source) -> BigInt {
        if let Some(frames) = self.file_frames.get(&index) {
            return frames.clone();
        }
        let rate = self.file_rate(source);
        let mut best = BigInt::one();
        let whole = ratio::floor(&(&source.duration * &rate));
        if whole > best {
            best = whole;
        }
        for used in self.uses(index) {
            let frames = ceil(&(used * &rate));
            if frames > best {
                best = frames;
            }
        }
        self.file_frames.insert(index, best.clone());
        best
    }

    fn file_seconds(&mut self, index: usize, source: &Source) -> Q {
        qi(&self.file_frames(index, source)) / self.file_rate(source)
    }

    fn pixel_shape(source: Option<&Source>) -> (&'static str, bool, bool) {
        match source {
            Some(s) => pixel_aspect_name(s.sar.as_ref(), s.width, s.height),
            None => ("square", false, true),
        }
    }

    fn frame(source: Option<&Source>) -> Option<(Q, Q)> {
        let s = source?;
        let width = s.width.filter(|w| *w != 0)?;
        let height = s.height.filter(|h| *h != 0)?;
        let (name, anamorphic, _) = Self::pixel_shape(Some(s));
        Some((q(width) * pixel_aspect(Some(name), anamorphic), q(height)))
    }

    fn fit(&self, source: Option<&Source>) -> Q {
        match Self::frame(source) {
            Some((w, h)) => ratio::min(&(q(self.cut.width) / w), &(q(self.cut.height) / h)),
            None => q(1),
        }
    }

    // files ------------------------------------------------------------------------------------
    fn file(&mut self, parent: &mut Element, index: usize, source: &Source) -> Result<()> {
        if let Some(fid) = self.files.get(&source.id) {
            parent.sub("file", &[("id", fid.clone())]);
            return Ok(());
        }
        self.file_count += 1;
        let fid = format!("file-{}", self.file_count);
        self.files.insert(source.id.clone(), fid.clone());
        let mut element = Element::new("file");
        element.set("id", fid);
        let path = source.path.as_deref().filter(|p| !p.is_empty());
        text_el(&mut element, "name", path.map_or_else(|| source.name.clone(), media::base_name));
        match path {
            Some(p) => {
                text_el(&mut element, "pathurl", pathurl(p));
            }
            None => {
                text_el(&mut element, "pathurl", media::quote(&media::base_name(&source.name), ""));
                self.report.add(
                    FORMAT,
                    format!(
                        "Source {}: its original path is unknown; the file references \"{}\" next to the XML. Relink in the receiving app.",
                        source.name, source.name
                    ),
                );
            }
        }
        let rate = self.file_rate(source);
        rate_el(&mut element, &rate)?;
        text_el(&mut element, "duration", self.file_frames(index, source));
        let tc_rate = source.tc_rate.clone().filter(|r| !r.is_zero()).unwrap_or_else(|| rate.clone());
        let drop = source.drop && timecode::is_drop_rate(&tc_rate);
        let start = match source.tc_frames {
            Some(f) => BigInt::from(f),
            None => ratio::round_half_even(&(&source.start * &tc_rate)),
        };
        {
            let tc = element.sub("timecode", &[]);
            rate_el(tc, &tc_rate)?;
            let label = timecode::frames_timecode_big(&start, &tc_rate, drop)?;
            text_el(tc, "string", if drop { label.replace(':', ";") } else { label });
            text_el(tc, "frame", &start);
            text_el(tc, "displayformat", if drop { "DF" } else { "NDF" });
            if let Some(reel) = source.reel.as_deref().filter(|r| !r.is_empty()) {
                let reel_el = tc.sub("reel", &[]);
                text_el(reel_el, "name", reel);
            }
        }
        let media_el = element.sub("media", &[]);
        if source.has_video && source.kind == "video" {
            let video = media_el.sub("video", &[]);
            let chars = video.sub("samplecharacteristics", &[]);
            rate_el(chars, &rate)?;
            let sized = source.width.is_some_and(|w| w != 0) && source.height.is_some_and(|h| h != 0);
            if sized {
                text_el(chars, "width", source.width.unwrap_or(0));
                text_el(chars, "height", source.height.unwrap_or(0));
            }
            let (name, anamorphic, exact) = Self::pixel_shape(Some(source));
            text_el(chars, "anamorphic", bool_text(anamorphic));
            text_el(chars, "pixelaspectratio", name);
            if !exact {
                let (n, d) = source
                    .sar
                    .as_ref()
                    .map_or((BigInt::zero(), BigInt::one()), |s| (s.numer().clone(), s.denom().clone()));
                self.report.add(
                    FORMAT,
                    format!(
                        "Source {}: its pixel aspect ratio {n}:{d} has no FCP 7 XML name and is written as square, so the receiving app \
                         shows it stretched horizontally; set its pixel aspect ratio there (Premiere: Modify > Interpret Footage).",
                        source.name
                    ),
                );
            }
            if !sized {
                self.report.add(
                    FORMAT,
                    format!(
                        "Source {}: its frame size is unknown, so scale and position are written as if it were the sequence size; \
                         check its framing in the receiving app.",
                        source.name
                    ),
                );
            }
            text_el(chars, "fielddominance", "none");
        }
        if source.has_audio {
            let audio = media_el.sub("audio", &[]);
            let chars = audio.sub("samplecharacteristics", &[]);
            text_el(chars, "depth", 16);
            text_el(chars, "samplerate", source.audio_rate.filter(|r| *r != 0).unwrap_or(48000));
            text_el(audio, "channelcount", source.channels().max(1));
        }
        parent.push(element);
        Ok(())
    }

    // timing -----------------------------------------------------------------------------------
    /// (in, out, duration, ticks in, ticks out) of a clip widened by `before`/`after` frames.
    fn timing(&mut self, event: &Event, before: i64, after: i64) -> Result<[BigInt; 5]> {
        let (index, source) = self.source(event)?;
        let speed = &event.speed;
        let rate = self.rate.clone();
        let frames = BigInt::from(event.frames) + before + after;
        let back = q(before) / &rate * speed;
        let span = qi(&frames) / &rate * speed;
        let media = self.file_seconds(index, source);
        let first = if event.reverse {
            &media - (&event.source_in + event.source_span()) - &back
        } else {
            &event.source_in - &back
        };
        let first = if first > Q::zero() { first } else { Q::zero() };
        let exact = &first * &rate / speed;
        let clip_in = ratio::round_half_even(&exact);
        let whole = ratio::round_half_even(&(&media * &rate / speed));
        let duration = std::cmp::max(&clip_in + &frames, whole);
        self.rounded = exact - qi(&clip_in);
        let ticks = q(TICKS);
        let ticks_in = ratio::round_half_even(&(&first * &ticks));
        let ticks_out = ratio::round_half_even(&((&first + span) * &ticks));
        Ok([clip_in.clone(), clip_in + frames, duration, ticks_in, ticks_out])
    }

    // filters ----------------------------------------------------------------------------------
    fn time_remap(&mut self, parent: &mut Element, event: &Event, clip_in: &BigInt, duration: &BigInt) -> Result<()> {
        let (index, source) = self.source(event)?;
        let rate = self.rate.clone();
        let media_frames = ratio::round_half_even(&(self.file_seconds(index, source) * &rate));
        let source_in = ratio::round_half_even(&(&event.source_in * &rate));
        let source_out = ratio::round_half_even(&((&event.source_in + event.source_span()) * &rate));
        let end = clip_in + event.frames;
        let points: Vec<(BigInt, BigInt)> = if event.reverse {
            vec![
                (BigInt::zero(), media_frames.clone()),
                (clip_in.clone(), source_out),
                (end, source_in),
                (duration.clone(), BigInt::one()),
            ]
        } else {
            vec![
                (BigInt::zero(), BigInt::zero()),
                (clip_in.clone(), source_in),
                (end, source_out),
                (duration.clone(), media_frames.clone()),
            ]
        };
        let points = points.into_iter().map(|(w, v)| (w, Pv::Num(big_f64(&v)))).collect();
        let param = |id, range, value, keys| Param { id, label: id, range, value, keys };
        filter_el(
            parent,
            "Time Remap",
            "timeremap",
            "motion",
            "motion",
            "video",
            vec![
                param("variablespeed", Some((0.0, 1.0)), Pv::Num(0.0), vec![]),
                param("speed", Some((-100000.0, 100000.0)), Pv::Num(ratio::to_f64(&(&event.speed * q(100)))), vec![]),
                param("reverse", None, Pv::Bool(event.reverse), vec![]),
                param("frameblending", None, Pv::Bool(false), vec![]),
                param("graphdict", Some((0.0, big_f64(&media_frames))), Pv::Num(0.0), points),
            ],
        );
        Ok(())
    }

    fn picture_filters(&mut self, parent: &mut Element, event: &Event, clip_in: &BigInt) -> Result<()> {
        let cut = self.cut;
        let tf = event.transform;
        let source = if event.kind != "title" { event.source.and_then(|i| cut.sources.get(i)) } else { None };
        let fit = self.fit(source);
        let (width, height) = Self::frame(source).unwrap_or_else(|| (q(cut.width), q(cut.height)));
        if width.is_zero() || height.is_zero() {
            return Err("division by zero".into());
        }
        let (cut_w, cut_h) = (q(cut.width), q(cut.height));
        let horiz = |x: f64| -> Result<f64> { Ok(ratio::to_f64(&(frac_repr(x)? / q(100) * &cut_w / &width))) };
        let vert = |y: f64| -> Result<f64> { Ok(ratio::to_f64(&(frac_repr(y)? / q(100) * &cut_h / &height))) };
        let scale = |v: f64| -> Result<f64> { Ok(ratio::to_f64(&(frac_repr(v)? * &fit))) };
        let keys = |k: &str| -> &[(i64, f64)] {
            event.keyframes.iter().find(|(key, _)| key == k).map_or(&[], |(_, v)| v.as_slice())
        };
        let moved = [("x", 0.0), ("y", 0.0), ("scale", 100.0), ("rotation", 0.0)]
            .iter()
            .any(|(k, d)| (tf.get(k) - d).abs() > 1e-9);
        let animated = ["x", "y", "scale", "rotation"].iter().any(|k| !keys(k).is_empty());
        if moved || animated || fit != q(1) {
            let times: BTreeSet<i64> = keys("x").iter().chain(keys("y")).map(|(f, _)| *f).collect();
            let mut center = Vec::new();
            for f in times {
                center.push((clip_in + f, Pv::Pair(horiz(at(keys("x"), f, tf.x))?, vert(at(keys("y"), f, tf.y))?)));
            }
            let mut scale_keys = Vec::new();
            for (f, v) in keys("scale") {
                scale_keys.push((clip_in + f, Pv::Num(scale(*v)?)));
            }
            let rotation_keys = keys("rotation").iter().map(|(f, v)| (clip_in + f, Pv::Num(*v))).collect();
            let params = vec![
                Param {
                    id: "scale",
                    label: "Scale",
                    range: Some((0.0, 10000.0)),
                    value: Pv::Num(scale(tf.scale)?),
                    keys: scale_keys,
                },
                Param {
                    id: "rotation",
                    label: "Rotation",
                    range: Some((-8640.0, 8640.0)),
                    value: Pv::Num(tf.rotation),
                    keys: rotation_keys,
                },
                Param {
                    id: "center",
                    label: "Center",
                    range: None,
                    value: Pv::Pair(horiz(tf.x)?, vert(tf.y)?),
                    keys: center,
                },
            ];
            filter_el(parent, "Basic Motion", "basic", "motion", "motion", "video", params);
            if moved || animated {
                let message = format!(
                    "scale, position and rotation are a Basic Motion filter: Scale {} (Splice {} % of the fitted frame) and centre offset \
                     {} px, {} px (right and down positive) written as fractions of the media's own frame.",
                    number(scale(tf.scale)?),
                    number(tf.scale),
                    number(ratio::to_f64(&(frac_repr(tf.x)? / q(100) * &cut_w))),
                    number(ratio::to_f64(&(frac_repr(tf.y)? / q(100) * &cut_h))),
                );
                self.note(event, &message)?;
            }
        }
        if event.opacity != 100.0 || !keys("opacity").is_empty() {
            let clamp = |v: f64| {
                let low = if v < 100.0 { v } else { 100.0 };
                if low > 0.0 { low } else { 0.0 }
            };
            let opacity_keys = keys("opacity").iter().map(|(f, v)| (clip_in + f, Pv::Num(clamp(*v)))).collect();
            filter_el(
                parent,
                "Opacity",
                "opacity",
                "motion",
                "motion",
                "video",
                vec![Param {
                    id: "opacity",
                    label: "Opacity",
                    range: Some((0.0, 100.0)),
                    value: Pv::Num(event.opacity),
                    keys: opacity_keys,
                }],
            );
        }
        Ok(())
    }

    fn levels(&mut self, parent: &mut Element, event: &Event, clip_in: &BigInt) -> Result<()> {
        let keys: &[(i64, f64)] =
            event.keyframes.iter().find(|(k, _)| k == "volume").map_or(&[], |(_, v)| v.as_slice());
        if event.volume == 100.0 && keys.is_empty() && event.fade_in == 0 && event.fade_out == 0 {
            return Ok(());
        }
        let base: Vec<(i64, f64)> = keys.iter().map(|(f, v)| (*f, v / 100.0)).collect();
        let mut points = Vec::new();
        if !keys.is_empty() || event.fade_in != 0 || event.fade_out != 0 {
            let frames = event.frames;
            let mut marks: BTreeSet<i64> = [0, frames].into_iter().collect();
            marks.extend(keys.iter().map(|(f, _)| *f));
            if event.fade_in != 0 {
                marks.insert(event.fade_in);
            }
            if event.fade_out != 0 {
                marks.insert(frames - event.fade_out);
            }
            for frame in marks {
                let mut level = at(&base, frame, event.volume / 100.0);
                if event.fade_in != 0 && frame < event.fade_in {
                    level *= frame as f64 / event.fade_in as f64;
                }
                if event.fade_out != 0 && frame > frames - event.fade_out {
                    level *= (frames - frame) as f64 / event.fade_out as f64;
                }
                let low = if level > 0.0 { level } else { 0.0 };
                points.push((clip_in + frame, Pv::Num(if low < MAX_LEVEL { low } else { MAX_LEVEL })));
            }
        }
        let value = event.volume / 100.0;
        filter_el(
            parent,
            "Audio Levels",
            "audiolevels",
            "audiolevels",
            "audiolevels",
            "audio",
            vec![Param {
                id: "level",
                label: "Level",
                range: Some((0.0, MAX_LEVEL)),
                value: Pv::Num(if value < MAX_LEVEL { value } else { MAX_LEVEL }),
                keys: points,
            }],
        );
        if event.fade_in != 0 || event.fade_out != 0 {
            self.note(event, "audio fades are written as Audio Levels keyframes.")?;
        }
        Ok(())
    }

    // items ------------------------------------------------------------------------------------
    /// Writes a clipitem into `track`; returns its id.
    fn clipitem(
        &mut self,
        track: &mut Element,
        event: &'a Event,
        mediatype: &str,
        channel: i64,
        edges: &Edges,
    ) -> Result<String> {
        let (index, source) = self.source(event)?;
        self.items += 1;
        let identity = format!("clipitem-{}", self.items);
        let mut attrs = vec![("id", identity.clone())];
        if mediatype == "audio" {
            attrs.push((
                "premiereChannelType",
                if source.channels().min(2) == 2 { "stereo" } else { "mono" }.to_string(),
            ));
        }
        let mut item = Element::new("clipitem");
        for (k, v) in attrs {
            item.set(k, v);
        }
        let next = format!("masterclip-{}", self.masters.len() + 1);
        let master = self.masters.entry(source.id.clone()).or_insert(next).clone();
        text_el(&mut item, "masterclipid", master);
        text_el(&mut item, "name", &event.name);
        text_el(&mut item, "enabled", bool_text(event.enabled));
        let in_key = (true, event.id.clone());
        let out_key = (false, event.id.clone());
        let before = edges.get(&in_key).copied().unwrap_or(0);
        let after = edges.get(&out_key).copied().unwrap_or(0);
        let [clip_in, clip_out, duration, ticks_in, ticks_out] = self.timing(event, before, after)?;
        text_el(&mut item, "duration", &duration);
        rate_el(&mut item, &self.rate.clone())?;
        text_el(&mut item, "start", if edges.contains_key(&in_key) { -1 } else { event.record_in });
        text_el(&mut item, "end", if edges.contains_key(&out_key) { -1 } else { event.record_out() });
        text_el(&mut item, "in", &clip_in);
        text_el(&mut item, "out", &clip_out);
        text_el(&mut item, "pproTicksIn", &ticks_in);
        text_el(&mut item, "pproTicksOut", &ticks_out);
        if mediatype == "video" {
            let (shape, anamorphic, _) = Self::pixel_shape(Some(source));
            text_el(&mut item, "alphatype", "none");
            text_el(&mut item, "pixelaspectratio", shape);
            text_el(&mut item, "anamorphic", bool_text(anamorphic));
        }
        if !self.rounded.is_zero() {
            let source_rate = source.rate.clone().filter(|r| !r.is_zero()).unwrap_or_else(|| self.rate.clone());
            let error = self.rounded.abs() * &event.speed / &self.rate * source_rate;
            let message = format!(
                "its in point lies between two sequence frames, and Premiere Pro reads the whole-frame <in>: it starts {} source frames \
                 {} there (pproTicksIn keeps the exact position for applications that read it).",
                py::fixed(ratio::to_f64(&error), 2),
                if self.rounded.is_negative() { "later" } else { "earlier" }
            );
            self.note(event, &message)?;
        }
        self.file(&mut item, index, source)?;
        if mediatype == "audio" {
            let sourcetrack = item.sub("sourcetrack", &[]);
            text_el(sourcetrack, "mediatype", "audio");
            text_el(sourcetrack, "trackindex", channel);
        }
        let head = &clip_in + before;
        if event.speed != q(1) || event.reverse {
            self.time_remap(&mut item, event, &head, &duration)?;
        }
        if mediatype == "video" {
            self.picture_filters(&mut item, event, &head)?;
        } else {
            self.levels(&mut item, event, &head)?;
        }
        if !self.marked.contains(&event.id) {
            self.marked.insert(event.id.clone());
            for marker in &event.markers {
                // Counted from the clip's In like its keyframes, so that it is on the frame meant
                // on a reversed clip and where the In is between two frames.
                let at = &head + (marker.frame - event.record_in);
                let length = marker_length(event, marker);
                let out = if length != 0 { &at + length } else { BigInt::from(-1) };
                marker_el(&mut item, marker, &at, Some(out));
            }
        }
        track.push(item);
        Ok(identity)
    }

    fn generator(&mut self, track: &mut Element, event: &'a Event) -> Result<()> {
        self.items += 1;
        let mut item = Element::new("generatoritem");
        item.set("id", format!("generatoritem-{}", self.items));
        let line = if event.text.is_empty() {
            "Title"
        } else {
            let end = event
                .text
                .find(['\n', '\r', '\u{0b}', '\u{0c}', '\u{1c}', '\u{1d}', '\u{1e}', '\u{85}', '\u{2028}', '\u{2029}'])
                .unwrap_or(event.text.len());
            &event.text[..end]
        };
        let first = py::take(py::strip(line), 120);
        let first = if first.is_empty() { "Title".to_string() } else { first };
        text_el(&mut item, "name", &first);
        text_el(&mut item, "enabled", bool_text(event.enabled));
        text_el(&mut item, "duration", event.frames);
        rate_el(&mut item, &self.rate.clone())?;
        text_el(&mut item, "start", event.record_in);
        text_el(&mut item, "end", event.record_out());
        text_el(&mut item, "in", 0);
        text_el(&mut item, "out", event.frames);
        text_el(&mut item, "anamorphic", "FALSE");
        text_el(&mut item, "alphatype", "black");
        let style = &event.title_style;
        let look = style.as_object().cloned().unwrap_or_default();
        let of = StyleOf::map(&look);
        let font_style =
            1 + i32::from(of.number("fontWeight") >= 600.0) + 2 * i32::from(of.choice("fontStyle") == "italic");
        {
            let effect = item.sub("effect", &[]);
            for (tag, value) in [
                ("name", "Text"),
                ("effectid", "Text"),
                ("effectcategory", "Text"),
                ("effecttype", "generator"),
                ("mediatype", "video"),
            ] {
                text_el(effect, tag, value);
            }
            let color_value = py::get(style, "color");
            let color = if py::truthy(color_value) { py::str_of(color_value) } else { "#ffffff".into() };
            let hex = color.len() == 7 && color.starts_with('#') && color[1..].bytes().all(|b| b.is_ascii_hexdigit());
            let rgb = if hex { color[1..].to_string() } else { "ffffff".to_string() };
            let family = py::get(style, "fontFamily");
            let font = py::take(&if py::truthy(family) { py::str_of(family) } else { "Helvetica".into() }, 80);
            let size = number(py::finite(py::get(style, "fontSize")).unwrap_or(8.0) * 10.8);
            let align = match py::get(style, "align") {
                Value::String(s) if s == "left" => 1,
                Value::String(s) if s == "right" => 3,
                Value::Array(_) => return Err("cannot use 'list' as a dict key (unhashable type: 'list')".into()),
                Value::Object(_) => return Err("cannot use 'dict' as a dict key (unhashable type: 'dict')".into()),
                _ => 2,
            };
            for (id, label, value) in [
                ("str", "Text", event.text.clone()),
                ("fontname", "Font", font),
                ("fontsize", "Size", size),
                ("fontalign", "Alignment", align.to_string()),
            ] {
                let param = effect.sub("parameter", &[]);
                text_el(param, "parameterid", id);
                text_el(param, "name", label);
                text_el(param, "value", value);
            }
            if font_style != 1 {
                // Plain, bold, italic, bold and italic.
                let param = effect.sub("parameter", &[]);
                text_el(param, "parameterid", "fontstyle");
                text_el(param, "name", "Style");
                text_el(param, "value", font_style);
            }
            let param = effect.sub("parameter", &[]);
            text_el(param, "parameterid", "fontcolor");
            text_el(param, "name", "Font Color");
            let value = param.sub("value", &[]);
            for (tag, part) in [("alpha", "ff"), ("red", &rgb[0..2]), ("green", &rgb[2..4]), ("blue", &rgb[4..6])] {
                text_el(value, tag, u8::from_str_radix(part, 16).unwrap_or(0));
            }
        }
        let has_opacity_keys = event.keyframes.iter().any(|(k, v)| k == "opacity" && !v.is_empty());
        // (A title is moved, scaled and turned as a picture the size of the frame is.)
        let tf = event.transform;
        let moved = (tf.x, tf.y, tf.scale, tf.rotation) != (0.0, 0.0, 100.0, 0.0)
            || event
                .keyframes
                .iter()
                .any(|(k, v)| ["x", "y", "scale", "rotation"].contains(&k.as_str()) && !v.is_empty());
        if event.opacity != 100.0 || has_opacity_keys || moved {
            self.picture_filters(&mut item, event, &BigInt::zero())?;
        }
        track.push(item);
        // (The anchor is not written either; the reference's own note says its position may differ.)
        let carried = ["fontFamily", "fontSize", "color", "x", "y", "align", "fontStyle"];
        let mut lost = left_out(&look, &carried);
        if [400.0, 700.0].contains(&of.number("fontWeight")) {
            lost.retain(|w| *w != "a weight");
        }
        if !lost.is_empty() {
            self.note(event, &format!("the title's look is not all carried: {} left out.", lost.join(", ")))?;
        }
        self.note(
            event,
            &format!(
                "title \"{first}\" is a Text generator; Premiere Pro 27 imports it as a graphic named after its text, Resolve as its \
                 Text generator; font, size and position may differ. Restyle it there."
            ),
        )
    }

    fn transition(&mut self, track: &mut Element, event: &Event, mediatype: &str) -> Result<()> {
        let Some(tr) = &event.transition else {
            return Ok(());
        };
        let mut item = Element::new("transitionitem");
        let start = event.record_in - tr.before;
        text_el(&mut item, "start", start);
        text_el(&mut item, "end", start + tr.frames);
        let mut alignment = if tr.before == 0 {
            "start"
        } else if tr.before == tr.frames {
            "end"
        } else {
            "center"
        };
        if self.from_black.contains(&event.id) {
            alignment = "start-black";
        }
        text_el(&mut item, "alignment", alignment);
        text_el(&mut item, "cutPointTicks", ratio::round_half_even(&(q(tr.before) / &self.rate * q(TICKS))));
        rate_el(&mut item, &self.rate.clone())?;
        let mut values: Vec<(&str, String)> = if mediatype == "video" {
            if tr.kind != "dissolve" {
                let what = if tr.kind == "fade" { "dip to black" } else { "wipe" };
                self.note(event, &format!("{what} written as a cross dissolve."))?;
            }
            vec![
                ("name", "Cross Dissolve".into()),
                ("effectid", "Cross Dissolve".into()),
                ("effectcategory", "Dissolve".into()),
                ("effecttype", "transition".into()),
                ("mediatype", "video".into()),
            ]
        } else {
            let (name, id) = if tr.power {
                ("Cross Fade (+3dB)", "KGAudioTransCrossFade3dB")
            } else {
                ("Cross Fade (0dB)", "KGAudioTransCrossFade0dB")
            };
            vec![
                ("name", name.into()),
                ("effectid", id.into()),
                ("effecttype", "transition".into()),
                ("mediatype", "audio".into()),
            ]
        };
        values.extend([
            ("wipecode", "0".to_string()),
            ("wipeaccuracy", "100".into()),
            ("startratio", "0".into()),
            ("endratio", "1".into()),
            ("reverse", "FALSE".into()),
        ]);
        let effect = item.sub("effect", &[]);
        for (tag, value) in values {
            text_el(effect, tag, value);
        }
        track.push(item);
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn track_items(
        &mut self,
        track: &mut Element,
        events: &[usize],
        mediatype: &'static str,
        channel: i64,
        item_of: &mut ItemOf,
        section: usize,
        track_number: usize,
    ) -> Result<()> {
        let cut: &'a Cut = self.cut;
        let mut ordered: Vec<&'a Event> = events.iter().map(|i| &cut.events[*i]).collect();
        ordered.sort_by_key(|e| e.record_in);
        let mut by_end: HashMap<i64, &Event> = HashMap::new();
        for e in &ordered {
            by_end.insert(e.record_out(), *e);
        }
        let mut edges: Edges = HashMap::new();
        for e in &ordered {
            let Some(tr) = &e.transition else { continue };
            edges.insert((true, e.id.clone()), tr.before);
            match by_end.get(&e.record_in) {
                Some(outgoing) => {
                    edges.insert((false, outgoing.id.clone()), tr.frames - tr.before);
                }
                None => {
                    self.from_black.insert(e.id.clone());
                }
            }
        }
        for e in ordered {
            if e.transition.is_some() {
                self.transition(track, e, mediatype)?;
            }
            if e.kind == "title" {
                self.generator(track, e)?;
                continue;
            }
            let child = track.children.len();
            let id = self.clipitem(track, e, mediatype, channel, &edges)?;
            item_of.insert(
                (e.id.clone(), mediatype, channel),
                Item { section, track: track_number, child, position: child + 1, id },
            );
        }
        Ok(())
    }

    fn document(&mut self) -> Result<Element> {
        let cut: &'a Cut = self.cut;
        let rate = self.rate.clone();
        let mut root = Element::new("xmeml");
        root.set("version", VERSION);
        let mut sequence = Element::new("sequence");
        sequence.set("id", "sequence-1");
        text_el(&mut sequence, "duration", cut.frames);
        rate_el(&mut sequence, &rate)?;
        text_el(&mut sequence, "name", &cut.name);
        let mut video = Element::new("video");
        {
            let format = video.sub("format", &[]);
            let fmt = format.sub("samplecharacteristics", &[]);
            rate_el(fmt, &rate)?;
            text_el(fmt, "width", cut.width);
            text_el(fmt, "height", cut.height);
            text_el(fmt, "anamorphic", "FALSE");
            text_el(fmt, "pixelaspectratio", "square");
            text_el(fmt, "fielddominance", "none");
        }
        let mut item_of = ItemOf::default();
        let mut video_tracks: Vec<Element> = Vec::new();
        let mut audio_tracks: Vec<Element> = Vec::new();
        let pictures: BTreeSet<i64> = cut.events.iter().filter(|e| e.kind != "audio").map(|e| e.track).collect();
        let top = pictures.iter().next_back().copied().unwrap_or(0);
        for number in 1..=top {
            let mut track = Element::new("track");
            track.set("MZ.TrackName", format!("V{number}"));
            let events: Vec<usize> = (0..cut.events.len())
                .filter(|i| cut.events[*i].kind != "audio" && cut.events[*i].track == number)
                .collect();
            let at = video_tracks.len();
            self.track_items(&mut track, &events, "video", 1, &mut item_of, 0, at)?;
            text_el(&mut track, "enabled", if cut.hidden_tracks.contains(&number) { "FALSE" } else { "TRUE" });
            text_el(&mut track, "locked", "FALSE");
            video_tracks.push(track);
        }
        let mut audio = Element::new("audio");
        text_el(&mut audio, "numOutputChannels", 2);
        {
            let format = audio.sub("format", &[]);
            let chars = format.sub("samplecharacteristics", &[]);
            text_el(chars, "depth", 16);
            text_el(chars, "samplerate", 48000);
        }
        let mut groups: Vec<(String, Vec<usize>)> = Vec::new();
        let sound: BTreeSet<i128> =
            cut.events.iter().filter(|e| e.kind == "audio").map(|e| -(e.track as i128)).collect();
        for number in sound {
            let events = (0..cut.events.len())
                .filter(|i| cut.events[*i].kind == "audio" && -(cut.events[*i].track as i128) == number)
                .collect();
            groups.push((format!("A{number}"), events));
        }
        for number in &pictures {
            let embedded: Vec<usize> = (0..cut.events.len())
                .filter(|i| {
                    let e = &cut.events[*i];
                    e.kind == "video" && e.track == *number && e.embedded_audio
                })
                .collect();
            if !embedded.is_empty() {
                groups.push((format!("V{number} sound"), embedded));
            }
        }
        let mut audio_index: HashMap<(String, i64), i64> = HashMap::new();
        let mut index = 0i64;
        for (name, events) in &groups {
            let mut width = 0i64;
            for i in events {
                width = width.max(self.source(&cut.events[*i])?.1.channels().clamp(1, 2));
            }
            for channel in 1..=width {
                index += 1;
                let mut track = Element::new("track");
                track.set("MZ.TrackName", name.clone());
                track.set("currentExplodedTrackIndex", (channel - 1).to_string());
                track.set("totalExplodedTrackCount", width.to_string());
                track.set("premiereTrackType", if width == 2 { "Stereo" } else { "Mono" });
                let mut chosen = Vec::new();
                for i in events {
                    if channel <= self.source(&cut.events[*i])?.1.channels().clamp(1, 2) {
                        chosen.push(*i);
                    }
                }
                let at = audio_tracks.len();
                self.track_items(&mut track, &chosen, "audio", channel, &mut item_of, 1, at)?;
                for i in &chosen {
                    audio_index.insert((cut.events[*i].id.clone(), channel), index);
                }
                let hidden = chosen.first().is_some_and(|i| cut.hidden_tracks.contains(&cut.events[*i].track));
                text_el(&mut track, "enabled", if hidden { "FALSE" } else { "TRUE" });
                text_el(&mut track, "locked", "FALSE");
                text_el(&mut track, "outputchannelindex", channel);
                audio_tracks.push(track);
            }
        }
        self.links(&item_of, top, &audio_index, &mut video_tracks, &mut audio_tracks)?;
        video.children.extend(video_tracks);
        audio.children.extend(audio_tracks);
        for event in &cut.events {
            if event.reverse
                && event.kind == "video"
                && (event.embedded_audio || event.link_group.as_deref().is_some_and(|g| !g.is_empty()))
            {
                self.note(
                    event,
                    "reversed and linked to its sound; Premiere Pro imports a reversed picture clip unlinked from its sound (its own XML \
                     export writes that pair unlinked too). Relink them there (select both, Clip > Link).",
                )?;
            }
        }
        {
            let media_el = sequence.sub("media", &[]);
            media_el.push(video);
            media_el.push(audio);
        }
        {
            let tc = sequence.sub("timecode", &[]);
            rate_el(tc, &rate)?;
            let label = timecode::frames_timecode_big(&BigInt::from(cut.tc_start), &rate, cut.drop)?;
            text_el(tc, "string", if cut.drop { label.replace(':', ";") } else { label });
            text_el(tc, "frame", cut.tc_start);
            text_el(tc, "displayformat", if cut.drop { "DF" } else { "NDF" });
        }
        for marker in &cut.markers {
            marker_el(&mut sequence, marker, &BigInt::from(marker.frame), None);
        }
        if !cut.markers.is_empty() || cut.events.iter().any(|e| !e.markers.is_empty()) {
            self.report.add(
                FORMAT,
                "Markers keep their name, note (as the comment) and duration; clip markers stay on their clips. FCP 7 XML has no marker \
                 colours, so colours are not carried.",
            );
        }
        self.report
            .add(FORMAT, "FCP 7 XML is the XML Premiere Pro imports (File > Import); Resolve and Avid read it too.");
        root.push(sequence);
        Ok(root)
    }

    /// Tie a picture clip to its own sound, and a Splice link group's clips together.
    fn links(
        &self,
        item_of: &ItemOf,
        top: i64,
        audio_index: &HashMap<(String, i64), i64>,
        video_tracks: &mut [Element],
        audio_tracks: &mut [Element],
    ) -> Result<()> {
        let cut = self.cut;
        let mut groups: Vec<Vec<(&Event, &'static str, i64, &Item)>> = Vec::new();
        let mut group_index: HashMap<String, usize> = HashMap::new();
        for ((event_id, mediatype, channel), item) in &item_of.entries {
            let event = &cut.events[*self.by_id.get(event_id).ok_or_else(|| py::repr_str(event_id))?];
            let key = match event.link_group.as_deref() {
                Some(g) if !g.is_empty() => g.to_string(),
                _ => format!("clip:{event_id}"),
            };
            let at = *group_index.entry(key).or_insert_with(|| {
                groups.push(Vec::new());
                groups.len() - 1
            });
            groups[at].push((event, *mediatype, *channel, item));
        }
        let mut additions: Vec<(usize, usize, usize, Element)> = Vec::new();
        for mut members in groups {
            if members.len() < 2 {
                continue;
            }
            members.sort_by_key(|m| (m.1 != "video", m.2));
            for (_, _, _, element) in &members {
                for (event, mediatype, channel, other) in &members {
                    let mut link = Element::new("link");
                    text_el(&mut link, "linkclipref", &other.id);
                    text_el(&mut link, "mediatype", mediatype);
                    let track = if *mediatype == "video" {
                        if (1..=top).contains(&event.track) {
                            event.track
                        } else {
                            return Err(format!("('video', {})", event.track).into());
                        }
                    } else {
                        *audio_index
                            .get(&(event.id.clone(), *channel))
                            .ok_or_else(|| format!("('audio', {}, {channel})", py::repr_str(&event.id)))?
                    };
                    text_el(&mut link, "trackindex", track);
                    text_el(&mut link, "clipindex", other.position);
                    if *mediatype == "audio" {
                        text_el(&mut link, "groupindex", 1);
                    }
                    additions.push((element.section, element.track, element.child, link));
                }
            }
        }
        for (section, track, child, link) in additions {
            let tracks = if section == 0 { &mut *video_tracks } else { &mut *audio_tracks };
            if let Some(element) = tracks.get_mut(track).and_then(|t| t.children.get_mut(child)) {
                element.children.push(link);
            }
        }
        Ok(())
    }
}

/// ElementTree indentation as the reference applies it: tabs, one level per nesting.
fn indent(element: &mut Element, level: usize) {
    if element.children.is_empty() {
        return;
    }
    let pad = format!("\n{}", "\t".repeat(level + 1));
    element.text = pad.clone();
    for child in &mut element.children {
        indent(child, level + 1);
        child.tail = pad.clone();
    }
    if let Some(last) = element.children.last_mut() {
        last.tail = format!("\n{}", "\t".repeat(level));
    }
}

/// `xmeml.write(cut)`.
pub fn write(cut: &mut Cut) -> Result<String> {
    if cut.frames <= 0 {
        return Err("The timeline is empty".into());
    }
    let report = std::mem::take(&mut cut.report);
    let shared: &Cut = cut;
    let mut writer = Writer {
        cut: shared,
        report,
        rate: shared.rate.clone(),
        uses: None,
        file_frames: HashMap::new(),
        files: HashMap::new(),
        file_count: 0,
        masters: HashMap::new(),
        items: 0,
        marked: HashSet::new(),
        rounded: Q::zero(),
        from_black: HashSet::new(),
        by_id: shared.events.iter().enumerate().map(|(i, e)| (e.id.clone(), i)).collect(),
    };
    let result = writer.document().map(|mut root| {
        indent(&mut root, 0);
        let counted = if shared.events.iter().any(|e| !e.markers.is_empty()) { COUNTED } else { "" };
        format!("{HEADER}{counted}{}\n", root.tostring())
    });
    let Writer { report, .. } = writer;
    cut.report = report;
    result
}

// -- import -----------------------------------------------------------------------------------

/// `_int(element, tag)`: `None` for a missing or blank value, else `int(float(text))` within ±10^18.
fn int_in(element: &Element, tag: &str) -> Result<Option<i64>> {
    let Some(value) = element.findtext(tag) else {
        return Ok(None);
    };
    let text = py::strip(&value);
    if text.is_empty() {
        return Ok(None);
    }
    let number = match py::parse_float(text) {
        Some(x) if x.is_finite() => x.trunc(),
        _ => return Err(format!("<{tag}> {} is not a number", py::repr_str(&py::take(text, 20))).into()),
    };
    if number.abs() > 1e18 {
        return Err(format!("<{tag}> is out of range").into());
    }
    Ok(Some(number as i64))
}

fn int_or(element: &Element, tag: &str, default: i64) -> Result<i64> {
    Ok(int_in(element, tag)?.unwrap_or(default))
}

/// `_rate_of(element, default)`.
fn rate_of(element: Option<&Element>, default: &Q) -> Result<Q> {
    let Some(rate) = element.and_then(|e| e.find("rate")) else {
        return Ok(default.clone());
    };
    let base = int_or(rate, "timebase", 0)?;
    if !(1..=MAX_TIMEBASE).contains(&base) {
        return Ok(default.clone());
    }
    let value = if upper_is(&rate.findtext("ntsc"), "TRUE") { qr(base * 1000, 1001) } else { q(base) };
    Ok(timecode::snap_rate(Some(value.clone())).unwrap_or(value))
}

/// The `parameter` of an effect whose `parameterid` is `id`.
fn param<'e>(effect: &'e Element, id: &str) -> Option<&'e Element> {
    effect.findall("parameter").into_iter().find(|p| py::strip(or(&p.findtext("parameterid"), "")) == id)
}

/// The text of a Premiere "Source Text" value: base64 of a binary record of little-endian 32-bit
/// lengths and UTF-8 strings; the last readable string in it.
fn graphic_text(value: &str) -> String {
    let compact: String = value.chars().filter(|c| !py::is_space(*c)).take(400_000).collect();
    let Some(data) = b64decode_strict(&compact) else {
        return String::new();
    };
    let mut found: Option<String> = None;
    for offset in 0..data.len().saturating_sub(4) {
        let length = u32::from_le_bytes([data[offset], data[offset + 1], data[offset + 2], data[offset + 3]]) as usize;
        let end = offset + 4 + length;
        if !(1..=4000).contains(&length) || end > data.len() || (end < data.len() && data[end] != 0) {
            continue;
        }
        let Ok(text) = std::str::from_utf8(&data[offset + 4..end]) else {
            continue;
        };
        if !py::strip(text).is_empty() && text.chars().all(|c| py::is_printable(c) || matches!(c, '\r' | '\n' | '\t')) {
            found = Some(text.to_string());
        }
    }
    match found {
        Some(text) => py::strip(&py::clean_text(&text.replace("\r\n", "\n").replace('\r', "\n"), 2000)).to_string(),
        None => String::new(),
    }
}

/// `base64.b64decode(text, validate=True)` (Python 3.14 strict mode), `None` where it raises.
fn b64decode_strict(text: &str) -> Option<Vec<u8>> {
    let bytes = text.as_bytes();
    let data_len = bytes.iter().take_while(|b| b.is_ascii_alphanumeric() || **b == b'+' || **b == b'/').count();
    let pad = &bytes[data_len..];
    let ok = match data_len % 4 {
        0 => pad.is_empty(),
        2 => pad == b"==",
        3 => pad == b"=",
        _ => false,
    };
    if !ok {
        return None;
    }
    let value = |b: u8| -> u32 {
        match b {
            b'A'..=b'Z' => (b - b'A') as u32,
            b'a'..=b'z' => (b - b'a') as u32 + 26,
            b'0'..=b'9' => (b - b'0') as u32 + 52,
            b'+' => 62,
            _ => 63,
        }
    };
    let mut out = Vec::with_capacity(data_len / 4 * 3 + 2);
    for chunk in bytes[..data_len].chunks(4) {
        let mut acc = 0u32;
        for (i, b) in chunk.iter().enumerate() {
            acc |= value(*b) << (18 - 6 * i);
        }
        let produced = match chunk.len() {
            4 => 3,
            3 => 2,
            _ => 1,
        };
        for i in 0..produced {
            out.push((acc >> (16 - 8 * i)) as u8);
        }
    }
    Some(out)
}

/// `_read_marker(marker, rate, speed)`, `time` being that of its `in` frame `at`.
fn read_marker(marker: &Element, rate: &Q, speed: &Q, at: i64, time: &Q) -> Result<Value> {
    let mut found = Map::new();
    found.insert("time".into(), jf(ratio::to_f64(time)));
    found.insert("name".into(), Value::from(marker_name(marker)));
    let comment = marker.findtext("comment");
    let note = py::strip(or(&comment, ""));
    if !note.is_empty() {
        found.insert("note".into(), Value::from(note));
    }
    let out = int_or(marker, "out", -1)?;
    if out > at {
        found.insert("duration".into(), jf(ratio::to_f64(&((q(out) - q(at)) / rate * speed))));
    }
    Ok(Value::Object(found))
}

fn marker_name(marker: &Element) -> String {
    let text = marker.findtext("name");
    let name = py::strip(or(&text, "Marker"));
    if name.is_empty() { "Marker".into() } else { name.to_string() }
}

/// How a file counts the frames of its clip markers.
#[derive(Clone, Copy, PartialEq)]
enum Counted {
    /// From the clip's `<in>`, as its keyframes: Splice's own word ([`COUNTED`]).
    FromIn,
    /// From the start of the media, forwards on a reversed clip too: a file of an older Splice or
    /// of the reference.
    FromMedia,
    /// Another application's: from the clip's `<in>`, and from the start of the media where that
    /// is outside the clip.
    Unknown,
}

impl Counted {
    fn of(data: &[u8], sequence: &Element) -> Counted {
        let (head, word) = (&data[..data.len().min(500)], COUNTED.trim_end().as_bytes());
        // Splice names its sequence and tracks thus, and says no more of the sequence there;
        // Premiere Pro adds attributes of its own and a `<uuid>`.
        let tracks = sequence.findall("media/video/track");
        if head.windows(word.len()).any(|w| w == word) {
            Counted::FromIn
        } else if sequence.attrs.len() == 1
            && sequence.get("id") == Some("sequence-1")
            && sequence.find("uuid").is_none()
            && tracks.iter().enumerate().all(|(i, t)| t.get("MZ.TrackName") == Some(&format!("V{}", i + 1)))
        {
            Counted::FromMedia
        } else {
            Counted::Unknown
        }
    }
}

/// One imported clip: the reference's dict (`d`, public keys in insertion order, exact times as
/// placeholders) and the private fields its merge step reads.
struct Clip {
    d: Map<String, Value>,
    kind: &'static str,
    media: String,
    start: Q,
    duration: Q,
    inn: Q,
    speed: Q,
    reverse: bool,
    enabled: bool,
    track: i64,
    id: Option<String>,
    links: Vec<String>,
    trackname: String,
    sound: Option<(f64, String)>,
    kept: bool,
    /// The `keyframes` dict (its place in `d` is a placeholder).
    kf: Map<String, Value>,
}

impl Clip {
    fn title(name: String, text: String, start: Q, duration: Q, track: i64, enabled: bool) -> Clip {
        let mut d = Map::new();
        d.insert("kind".into(), Value::from("title"));
        d.insert("name".into(), Value::from(name));
        d.insert("text".into(), Value::from(text));
        d.insert("start".into(), Value::Null);
        d.insert("duration".into(), Value::Null);
        d.insert("track".into(), Value::from(track));
        d.insert("enabled".into(), Value::from(enabled));
        Clip {
            d,
            kind: "title",
            media: String::new(),
            start,
            duration,
            inn: Q::zero(),
            speed: q(1),
            reverse: false,
            enabled,
            track,
            id: None,
            links: Vec::new(),
            trackname: String::new(),
            sound: None,
            kept: false,
            kf: Map::new(),
        }
    }

    /// `(volume, repr(keyframes.volume))`.
    fn levels(&self) -> (f64, String) {
        let volume = self.d.get("volume").and_then(Value::as_f64).unwrap_or(100.0);
        (volume, py::repr_value(self.kf.get("volume").unwrap_or(&Value::Null)))
    }

    /// `clip.setdefault('keyframes', {})`: the dict keeps its place among the keys.
    fn keyframes(&mut self) -> &mut Map<String, Value> {
        if !self.d.contains_key("keyframes") {
            self.d.insert("keyframes".into(), Value::Null);
        }
        &mut self.kf
    }
}

struct Reader<'a, 'b> {
    budget: &'b mut Budget,
    warnings: Vec<String>,
    sequence: &'a Element,
    files: HashMap<String, &'a Element>,
    media: Vec<Map<String, Value>>,
    media_index: HashMap<String, usize>,
    clips: Vec<Clip>,
    markers: Vec<Value>,
    named: HashSet<String>,
    counted: Counted,
    name: String,
    rate: Q,
    start_frames: Option<i64>,
    drop: bool,
    width: i64,
    height: i64,
}

impl<'a, 'b> Reader<'a, 'b> {
    fn new(root: &'a Element, data: &[u8], budget: &'b mut Budget) -> Result<Reader<'a, 'b>> {
        if root.tag == "fcpxml" {
            return Err("This is FCPXML, not Final Cut Pro 7 XML".into());
        }
        if root.tag != "xmeml" {
            return Err("This is not a Final Cut Pro 7 XML (xmeml) document".into());
        }
        let mut warnings = Vec::new();
        let version = root.get("version");
        if !matches!(version, Some("4") | Some("5")) {
            let shown = version.filter(|v| !v.is_empty()).unwrap_or("unknown");
            warnings.push(format!("FCP 7 XML version {shown} was read with the version 5 rules."));
        }
        let sequences = root.iter_tag("sequence");
        let Some(sequence) = sequences.first().copied() else {
            return Err("The XML file contains no sequence".into());
        };
        if sequences.len() > 1 {
            warnings.push(format!("The file holds {} sequences; imported the first only.", sequences.len()));
        }
        let mut files = HashMap::new();
        for element in root.iter_tag("file") {
            if let Some(id) = element.get("id").filter(|i| !i.is_empty())
                && !element.children.is_empty()
            {
                files.entry(id.to_string()).or_insert(element);
            }
        }
        Ok(Reader {
            budget,
            warnings,
            sequence,
            files,
            media: Vec::new(),
            media_index: HashMap::new(),
            clips: Vec::new(),
            markers: Vec::new(),
            named: HashSet::new(),
            counted: Counted::of(data, sequence),
            name: String::new(),
            rate: q(25),
            start_frames: None,
            drop: false,
            width: 1920,
            height: 1080,
        })
    }

    fn run(&mut self) -> Result<()> {
        let sequence = self.sequence;
        self.name = py::strip(or(&sequence.findtext("name"), "Imported XML")).to_string();
        self.rate = rate_of(Some(sequence), &q(25))?;
        match sequence.find("rate") {
            None => self.warnings.push("The sequence frame rate is missing; 25 fps was used.".into()),
            Some(rate) => {
                let base = int_or(rate, "timebase", 0)?;
                if !(1..=MAX_TIMEBASE).contains(&base) {
                    let shown = py::take(py::strip(or(&sequence.findtext("rate/timebase"), "")), 12);
                    self.warnings.push(format!(
                        "The sequence timebase {} is not a frame rate; 25 fps was used.",
                        py::repr_str(&shown)
                    ));
                }
            }
        }
        self.start_frames = match sequence.find("timecode") {
            Some(tc) => int_in(tc, "frame")?,
            None => None,
        };
        self.drop = upper_is(&sequence.findtext("timecode/displayformat"), "DF");
        if let Some(chars) = sequence.find("media/video/format/samplecharacteristics") {
            self.width = int_or(chars, "width", 1920)?;
            self.height = int_or(chars, "height", 1080)?;
        }
        if !((16..=16384).contains(&self.width) && (16..=16384).contains(&self.height)) {
            return Err("The sequence frame size is invalid".into());
        }
        for (number, track) in sequence.findall("media/video/track").into_iter().take(64).enumerate() {
            self.track(track, "video", number as i64 + 1)?;
        }
        let mut audio_number = 0;
        for track in sequence.findall("media/audio/track").into_iter().take(256) {
            if matches!(track.get("currentExplodedTrackIndex"), None | Some("0")) {
                audio_number += 1;
            }
            self.track(track, "audio", audio_number)?;
        }
        self.merge_sound();
        for marker in sequence.findall("marker") {
            if let Some(at) = int_in(marker, "in")?.filter(|at| *at >= 0) {
                self.markers.push(read_marker(marker, &self.rate, &q(1), at, &(q(at) / &self.rate))?);
            }
        }
        Ok(())
    }

    fn track(&mut self, track: &'a Element, kind: &'static str, number: i64) -> Result<()> {
        let items = &track.children;
        if items.len() > 20_000 {
            return Err("An XML track has more than 20000 items".into());
        }
        for (index, item) in items.iter().enumerate() {
            self.budget.tick(1)?;
            if item.tag != "clipitem" && item.tag != "generatoritem" {
                continue;
            }
            let mut start = int_or(item, "start", -1)? as i128;
            let mut end = int_or(item, "end", -1)? as i128;
            let mut lead =
                if index > 0 && items[index - 1].tag == "transitionitem" { Some(&items[index - 1]) } else { None };
            let mut trail = items.get(index + 1).filter(|t| t.tag == "transitionitem");
            if let Some(l) = lead {
                if start == -1 {
                    start = int_or(l, "start", 0)? as i128;
                } else if start != int_or(l, "start", 0)? as i128 && start >= int_or(l, "end", 0)? as i128 {
                    lead = None;
                }
            }
            if let Some(t) = trail {
                if end == -1 {
                    end = int_or(t, "end", 0)? as i128;
                } else if end <= int_or(t, "start", 0)? as i128 {
                    trail = None;
                }
            }
            if start < 0 || end <= start {
                let name = item.findtext("name");
                self.warnings
                    .push(format!("{} has no readable record range and was not imported.", or(&name, "A clip")));
                continue;
            }
            let (start, end) = (start as i64, end as i64);
            if item.tag == "generatoritem" {
                self.generator(item, start, end, number);
                continue;
            }
            let Some(at) = self.clipitem(item, kind, number, start, end)? else {
                continue;
            };
            self.clips[at].trackname = py::strip(track.get("MZ.TrackName").unwrap_or("")).to_string();
            if let Some(lead) = lead {
                let cut_ticks = int_in(lead, "cutPointTicks")?;
                let lead_start = int_or(lead, "start", 0)? as i128;
                let lead_end = int_or(lead, "end", 0)? as i128;
                let alignment = py::strip(or(&lead.findtext("alignment"), "center")).to_string();
                let length = std::cmp::max(1, lead_end - lead_start);
                let length_q = Q::from_integer(BigInt::from(length));
                let before = match cut_ticks {
                    Some(ticks) => qi(&ratio::round_half_even(&(qr(ticks, TICKS) * &self.rate))),
                    None => match alignment.as_str() {
                        "start" | "start-black" => Q::zero(),
                        "end" | "end-black" => length_q.clone(),
                        _ => &length_q / q(2),
                    },
                };
                let before = ratio::min(&length_q, &ratio::max(&Q::zero(), &before));
                let cut = Q::from_integer(BigInt::from(lead_start)) + &before;
                let frames = cut - q(start);
                self.trim_head(at, &frames);
                let effect =
                    format!("{} {}", or(&lead.findtext("effect/name"), ""), or(&lead.findtext("effect/effectid"), ""));
                let transition = if effect.contains("Dip") {
                    "fade"
                } else if effect.contains("Wipe") {
                    "wipe"
                } else {
                    "dissolve"
                };
                if !["Dissolve", "Cross Fade", "CrossFade", "Dip"].iter().any(|n| effect.contains(n)) {
                    self.warnings
                        .push(format!("Transition \"{}\" was imported as a cross dissolve.", py::strip(&effect)));
                }
                let mut value = Map::new();
                value.insert("transition".into(), Value::from(transition));
                value.insert("transitionDuration".into(), jf(ratio::to_f64(&(&length_q / &self.rate))));
                value.insert("transitionBefore".into(), jf(ratio::to_f64(&(&before / &self.rate))));
                self.clips[at].d.insert("transition".into(), Value::Object(value));
            }
            if let Some(trail) = trail {
                let trail_start = int_or(trail, "start", 0)? as i128;
                let trail_end = int_or(trail, "end", 0)? as i128;
                let cut_ticks = int_in(trail, "cutPointTicks")?;
                let length = std::cmp::max(1, trail_end - trail_start);
                let alignment = py::strip(or(&trail.findtext("alignment"), "center")).to_string();
                let before: BigInt = match cut_ticks {
                    Some(ticks) => ratio::round_half_even(&(qr(ticks, TICKS) * &self.rate)),
                    None => BigInt::from(match alignment.as_str() {
                        "start" => 0,
                        "end" | "end-black" => length,
                        _ => length.div_euclid(2),
                    }),
                };
                let length_big = BigInt::from(length);
                let bounded = std::cmp::min(length_big, std::cmp::max(BigInt::zero(), before));
                let cut = BigInt::from(trail_start) + bounded;
                let frames = BigInt::from(end) - cut;
                self.trim_tail(at, &qi(&frames));
            }
        }
        Ok(())
    }

    fn trim_head(&mut self, at: usize, frames: &Q) {
        if *frames <= Q::zero() {
            return;
        }
        let seconds = frames / &self.rate;
        let clip = &mut self.clips[at];
        clip.start += &seconds;
        clip.duration -= &seconds;
        if !clip.reverse {
            clip.inn += &seconds * &clip.speed;
        }
    }

    fn trim_tail(&mut self, at: usize, frames: &Q) {
        if *frames <= Q::zero() {
            return;
        }
        let seconds = frames / &self.rate;
        let clip = &mut self.clips[at];
        clip.duration -= &seconds;
        if clip.reverse {
            clip.inn += &seconds * &clip.speed;
        }
    }

    fn media_key(&mut self, file_element: &'a Element, kind: &str) -> Result<String> {
        let fid = match file_element.get("id") {
            Some(id) if !id.is_empty() => id.to_string(),
            _ => format!("anonymous-{}", self.media.len() + 1),
        };
        let definition = self.files.get(&fid).copied().unwrap_or(file_element);
        if let Some(&at) = self.media_index.get(&fid) {
            if kind == "video" {
                self.media[at].insert("kind".into(), Value::from("video"));
            }
            return Ok(fid);
        }
        let mut path = String::new();
        let pathurl_text = definition.findtext("pathurl");
        if let Some(url) = pathurl_text.as_deref().filter(|u| !u.is_empty()) {
            match path_from_pathurl(url) {
                Ok(p) => path = p,
                Err(error) => {
                    let name = definition.findtext("name");
                    self.warnings.push(format!("{}: {error}; it imports offline.", or(&name, &fid)));
                }
            }
        }
        let rate = rate_of(Some(definition), &self.rate)?;
        let has_video = definition.find("media/video").is_some();
        let mut record = Map::new();
        record.insert("key".into(), Value::from(fid.clone()));
        let base = media::base_name(&path);
        let file_name = definition.findtext("name");
        let name = py::clean_text(or(&file_name, if base.is_empty() { &fid } else { &base }), 240);
        record.insert("name".into(), Value::from(name.clone()));
        record.insert("path".into(), Value::from(path));
        record.insert("kind".into(), Value::from(if has_video || kind == "video" { "video" } else { "audio" }));
        record.insert("rate".into(), Value::from(ratio::text(&rate)));
        if let Some(duration) = int_in(definition, "duration")?
            && duration > 0
        {
            record.insert("duration".into(), jf(ratio::to_f64(&(q(duration) / &rate))));
        }
        if let Some(tc) = definition.find("timecode") {
            let tc_rate = rate_of(Some(tc), &rate)?;
            let drop = upper_is(&tc.findtext("displayformat"), "DF") && timecode::is_drop_rate(&tc_rate);
            let frame = int_in(tc, "frame")?;
            let label: std::result::Result<Option<String>, String> = (|| {
                if let Some(frame) = frame.filter(|f| *f >= 0) {
                    return Ok(Some(timecode::frames_timecode(frame, &tc_rate, drop)?));
                }
                if let Some(text) = tc.findtext("string").filter(|s| !s.is_empty()) {
                    let label = py::strip(&text).replace(';', ":");
                    let frames = timecode::timecode_frames(&label, &tc_rate, Some(drop))?;
                    return Ok(Some(timecode::frames_timecode(frames, &tc_rate, drop)?));
                }
                Ok(None)
            })();
            match label {
                Ok(label) => {
                    if let Some(label) = label {
                        record.insert("timecode".into(), Value::from(label));
                    }
                    record.insert("dropFrame".into(), Value::from(drop));
                }
                Err(_) => self.warnings.push(format!("{name}: its timecode could not be read.")),
            }
            if let Some(reel) = tc.findtext("reel/name") {
                let reel = py::strip(&reel);
                if !reel.is_empty() {
                    record.insert("reel".into(), Value::from(py::clean_text(reel, 64)));
                }
            }
        }
        self.media_index.insert(fid.clone(), self.media.len());
        self.media.push(record);
        Ok(fid)
    }

    fn clipitem(
        &mut self,
        item: &'a Element,
        kind: &'static str,
        number: i64,
        start: i64,
        end: i64,
    ) -> Result<Option<usize>> {
        let name = py::clean_text(or(&item.findtext("name"), "Clip"), 240);
        let file_element = item.find("file");
        let definition = file_element.map(|f| match f.get("id") {
            Some(id) => self.files.get(id).copied().unwrap_or(f),
            None => f,
        });
        let graphic = item.find("filter/effect[effectid='GraphicAndType']");
        if kind == "video"
            && (graphic.is_some()
                || definition.is_some_and(|d| py::strip(or(&d.findtext("mediaSource"), "")) == "GraphicAndType"))
        {
            self.graphic(item, graphic, name, start, end, number);
            return Ok(None);
        }
        let Some(file_element) = file_element else {
            self.warnings.push(format!("{name} has no file and was not imported."));
            return Ok(None);
        };
        let definition = definition.unwrap_or(file_element);
        let key = self.media_key(file_element, kind)?;
        if !self.named.contains(&key) {
            self.named.insert(key.clone());
            if let Some(&at) = self.media_index.get(&key) {
                self.media[at].insert("name".into(), Value::from(name.clone()));
            }
        }
        let mut speed = q(1);
        let mut reverse = false;
        for effect in item.findall("filter/effect") {
            if py::strip(or(&effect.findtext("effectid"), "")) != "timeremap" {
                continue;
            }
            let speed_param = param(effect, "speed");
            let mut value = float_text(speed_param.and_then(|p| p.findtext("value")).as_deref()).unwrap_or(100.0);
            let reverse_param = param(effect, "reverse");
            reverse = reverse_param.is_some_and(|p| upper_is(&p.findtext("value"), "TRUE"));
            if value < 0.0 {
                reverse = true;
                value = -value;
            }
            speed = frac_repr(if value == 0.0 { 100.0 } else { value })? / q(100);
            if let Some(variable) = param(effect, "variablespeed")
                && float_text(variable.findtext("value").as_deref()).is_some_and(|v| v != 0.0)
            {
                self.warnings.push(format!("{name} has a variable speed ramp; Splice imported its constant speed."));
            }
        }
        // (One that rounds to nothing is taken for 100 %, as 0 is.)
        let speed = Some(ratio::limit_denominator(&speed, 100_000)).filter(|s| !s.is_zero()).unwrap_or_else(|| q(1));
        let clip_in = int_or(item, "in", 0)?;
        let clip_out = int_or(item, "out", 0)?;
        let ticks_in = int_in(item, "pproTicksIn")?;
        let ticks_out = int_in(item, "pproTicksOut")?;
        let mut first = match (ticks_in, ticks_out) {
            (Some(a), Some(b)) if b > a => qr(a, TICKS),
            _ => q(clip_in) / &self.rate * &speed,
        };
        if reverse {
            let file_frames = int_in(definition, "duration")?;
            let media = match file_frames.filter(|f| *f > 0) {
                Some(frames) => q(frames) / rate_of(Some(definition), &self.rate)?,
                None => {
                    let frames = match int_in(item, "duration")? {
                        Some(f) if f != 0 => f,
                        _ => clip_out,
                    };
                    q(frames) / &self.rate * &speed
                }
            };
            let span = (q(end) - q(start)) / &self.rate * &speed;
            let mirrored = media - &first - span;
            first = if mirrored > Q::zero() { mirrored } else { Q::zero() };
        }
        if kind == "audio" {
            int_or(item, "sourcetrack/trackindex", 1)?;
        }
        let enabled = py::strip(or(&item.findtext("enabled"), "TRUE")).to_uppercase() != "FALSE";
        let track = if kind == "video" { number } else { -number };
        let mut d = Map::new();
        d.insert("kind".into(), Value::from(kind));
        d.insert("media".into(), Value::from(key.clone()));
        d.insert("name".into(), Value::from(name));
        d.insert("start".into(), Value::Null);
        d.insert("duration".into(), Value::Null);
        d.insert("in".into(), Value::Null);
        d.insert("speed".into(), Value::Null);
        d.insert("reverse".into(), Value::from(reverse));
        d.insert("enabled".into(), Value::from(enabled));
        d.insert("track".into(), Value::from(track));
        let links = item
            .findall("link")
            .into_iter()
            .map(|l| py::strip(or(&l.findtext("linkclipref"), "")).to_string())
            .collect();
        let mut clip = Clip {
            d,
            kind,
            media: key,
            start: q(start) / &self.rate,
            duration: (q(end) - q(start)) / &self.rate,
            inn: first,
            speed: speed.clone(),
            reverse,
            enabled,
            track,
            id: item.get("id").map(str::to_string),
            links,
            trackname: String::new(),
            sound: None,
            kept: false,
            kf: Map::new(),
        };
        if kind == "video" {
            clip.d.insert("embeddedAudio".into(), Value::from(false));
            let frame = self.frame_of(Some(definition))?;
            self.picture(item, &mut clip, clip_in, frame)?;
        } else {
            self.levels(item, &mut clip, clip_in)?;
        }
        let grid = rate_of(definition.into(), &self.rate)?;
        let markers = self.clip_markers(item, &clip, clip_in, end - start, &grid)?;
        if !markers.is_empty() {
            clip.d.insert("markers".into(), Value::Array(markers));
        }
        self.clips.push(clip);
        Ok(Some(self.clips.len() - 1))
    }

    /// The markers of `item`, which starts at `<in>` `clip_in` and plays `frames` frames of a file
    /// of rate `grid`. Those the clip does not show stay on it, and are named.
    fn clip_markers(&mut self, item: &Element, clip: &Clip, clip_in: i64, frames: i64, grid: &Q) -> Result<Vec<Value>> {
        let step = &clip.speed / &self.rate;
        let end = &clip.inn + q(frames) * &step;
        let inside = |time: &Q| *time >= clip.inn && *time < end;
        // Backwards from its Out on a reversed clip, where a frame's source time is the start of
        // what it plays.
        let from_in = |at: i64| match clip.reverse {
            true => &clip.inn + (q(frames) - q(1) - q(at) + q(clip_in)) * &step,
            false => &clip.inn + (q(at) - q(clip_in)) * &step,
        };
        // The writer put the marker on a frame of its media and rounded that down to a frame of the
        // sequence, so several times give `at`: the clip's frame is the one that starts nearest
        // the media's frame among them.
        let from_media = |at: i64| {
            let (first, next) = (q(at) * &step, q(at + 1) * &step);
            let near = &clip.inn + (q(at) - qi(&ratio::floor(&(&clip.inn / &step)))) * &step;
            let on_grid = [ratio::round_half_up(&(&near * grid)), ratio::ceil(&(&first * grid))]
                .into_iter()
                .map(|frame| qi(&frame) / grid)
                .find(|time| *time >= first && *time < next)
                .unwrap_or(near);
            let frame = ratio::round_half_up(&((on_grid - &clip.inn) / &step));
            let frame = match next > clip.inn && first < end {
                true => frame.clamp(BigInt::zero(), BigInt::from(frames - 1)),
                false => frame,
            };
            &clip.inn + qi(&frame) * &step
        };
        let mut markers = Vec::new();
        let mut lost = Vec::new();
        for marker in item.findall("marker").into_iter().take(1000) {
            let Some(at) = int_in(marker, "in")? else {
                continue;
            };
            let time = match self.counted {
                Counted::FromIn => from_in(at),
                Counted::FromMedia => from_media(at),
                Counted::Unknown => Some(from_in(at)).filter(|t| inside(t)).unwrap_or_else(|| from_media(at)),
            };
            if at < 0 || !inside(&time) {
                lost.push(format!("\"{}\"", py::take(&marker_name(marker), 60)));
            }
            if at >= 0 && !time.is_negative() {
                markers.push(read_marker(marker, &self.rate, &clip.speed, at, &time)?);
            }
        }
        if !lost.is_empty() {
            let name = clip.d.get("name").and_then(Value::as_str).unwrap_or("");
            let more = if lost.len() > 20 { format!(" and {} more", lost.len() - 20) } else { String::new() };
            lost.truncate(20);
            let s = if lost.len() > 1 { "s" } else { "" };
            self.warnings.push(format!("{name}: the clip does not show its marker{s} {}{more}.", lost.join(", ")));
        }
        Ok(markers)
    }

    /// (display width, height) of a file's picture in square pixels, or `None` when unknown.
    fn frame_of(&self, definition: Option<&Element>) -> Result<Option<(f64, f64)>> {
        let Some(chars) = definition.and_then(|d| d.find("media/video/samplecharacteristics")) else {
            return Ok(None);
        };
        let width = int_or(chars, "width", 0)?;
        let height = int_or(chars, "height", 0)?;
        if !((1..=16384).contains(&width) && (1..=16384).contains(&height)) {
            return Ok(None);
        }
        let par = pixel_aspect(
            chars.findtext("pixelaspectratio").as_deref(),
            upper_is(&chars.findtext("anamorphic"), "TRUE"),
        );
        Ok(Some((ratio::to_f64(&(q(width) * par)), height as f64)))
    }

    fn keyframe_points(&self, param: &Element, origin: i64) -> Result<Vec<(f64, Option<f64>)>> {
        let mut points = Vec::new();
        for key in param.findall("keyframe") {
            let when = int_or(key, "when", 0)?;
            let time = ratio::to_f64(&(Q::from_integer(BigInt::from(when as i128 - origin as i128)) / &self.rate));
            points.push((time, float_text(key.findtext("value").as_deref())));
        }
        Ok(points)
    }

    fn not_imported(&mut self, clip: &Clip, effect: &Element, effect_id: &str) {
        let name = clip.d.get("name").and_then(Value::as_str).unwrap_or("");
        let label = effect.findtext("name");
        self.warnings.push(format!("{name}: filter {} was not imported.", py::take(or(&label, effect_id), 60)));
    }

    fn picture(&mut self, item: &Element, clip: &mut Clip, origin: i64, frame: Option<(f64, f64)>) -> Result<()> {
        let (sw, sh) = (self.width as f64, self.height as f64);
        let (width, height) = frame.unwrap_or((sw, sh));
        let (a, b) = (sw / width, sh / height);
        let fit = if b < a { b } else { a };
        let mut aspect = None;
        let effects = item.findall("filter/effect");
        for effect in &effects {
            if py::strip(or(&effect.findtext("effectid"), "")) == "deformation" {
                aspect = param(effect, "aspect").and_then(|p| float_text(p.findtext("value").as_deref()));
            }
        }
        let compensation = match aspect {
            Some(a) if -99.0 < a && a < 0.0 => (100.0 - a) / 100.0,
            _ => 1.0,
        };
        if (fit - 1.0).abs() > 1e-9 && item.find("filter/effect[effectid='basic']").is_none() {
            let mut transform = Map::new();
            transform.insert("x".into(), jf(0.0));
            transform.insert("y".into(), jf(0.0));
            transform.insert("scale".into(), jf(py::round_to(100.0 / fit, 4)));
            transform.insert("rotation".into(), jf(0.0));
            clip.d.insert("transform".into(), Value::Object(transform));
        }
        let to_scale = |v: f64| py::round_to(v / compensation / fit, 4);
        for effect in effects {
            let effect_id = py::strip(or(&effect.findtext("effectid"), "")).to_string();
            if effect_id == "basic" {
                let mut transform: [(&str, f64); 4] = [("x", 0.0), ("y", 0.0), ("scale", 100.0), ("rotation", 0.0)];
                let mut keys: Vec<(&str, Vec<Value>)> = Vec::new();
                for (parameter_id, slot) in [("scale", 2usize), ("rotation", 3usize)] {
                    let convert = |v: f64| if parameter_id == "scale" { to_scale(v) } else { v };
                    if let Some(p) = param(effect, parameter_id) {
                        if let Some(value) = float_text(p.findtext("value").as_deref()) {
                            transform[slot].1 = convert(value);
                        }
                        let points: Vec<Value> = self
                            .keyframe_points(p, origin)?
                            .into_iter()
                            .filter_map(|(time, v)| v.map(|v| point(time, convert(v))))
                            .collect();
                        if !points.is_empty() {
                            set_key(&mut keys, parameter_id, points);
                        }
                    }
                }
                let to_x = |h: f64| py::round_to(h * width / sw * 100.0, 4);
                let to_y = |v: f64| py::round_to(v * height / sh * 100.0, 4);
                if let Some(center) = param(effect, "center") {
                    let h = float_text(center.findtext("value/horiz").as_deref()).unwrap_or(0.0);
                    let v = float_text(center.findtext("value/vert").as_deref()).unwrap_or(0.0);
                    transform[0].1 = to_x(if h == 0.0 { 0.0 } else { h });
                    transform[1].1 = to_y(if v == 0.0 { 0.0 } else { v });
                    let (mut xs, mut ys) = (Vec::new(), Vec::new());
                    for key in center.findall("keyframe") {
                        let when = int_or(key, "when", 0)?;
                        let time =
                            ratio::to_f64(&(Q::from_integer(BigInt::from(when as i128 - origin as i128)) / &self.rate));
                        let horiz = float_text(key.findtext("value/horiz").as_deref());
                        let vert = float_text(key.findtext("value/vert").as_deref());
                        if let (Some(h), Some(v)) = (horiz, vert) {
                            xs.push(point(time, to_x(h)));
                            ys.push(point(time, to_y(v)));
                        }
                    }
                    if !xs.is_empty() {
                        // every key goes on; the project builder keeps 2,000 a property and reports the rest
                        set_key(&mut keys, "x", xs);
                        set_key(&mut keys, "y", ys);
                    }
                }
                let mut map = Map::new();
                for (k, v) in transform {
                    map.insert(k.into(), jf(v));
                }
                clip.d.insert("transform".into(), Value::Object(map));
                if !keys.is_empty() {
                    let target = clip.keyframes();
                    for (k, v) in keys {
                        target.insert(k.into(), Value::Array(v));
                    }
                }
            } else if effect_id == "deformation" && aspect.is_some() && compensation != 1.0 {
                continue;
            } else if effect_id == "opacity" {
                if let Some(p) = param(effect, "opacity") {
                    if let Some(value) = float_text(p.findtext("value").as_deref()) {
                        clip.d.insert("opacity".into(), jf(value));
                    }
                    let points: Vec<Value> = self
                        .keyframe_points(p, origin)?
                        .into_iter()
                        .filter_map(|(t, v)| v.map(|v| point(t, v)))
                        .collect();
                    if !points.is_empty() {
                        clip.keyframes().insert("opacity".into(), Value::Array(points));
                    }
                }
            } else if effect_id != "timeremap" && !effect_id.is_empty() {
                self.not_imported(clip, effect, &effect_id);
            }
        }
        Ok(())
    }

    fn levels(&mut self, item: &Element, clip: &mut Clip, origin: i64) -> Result<()> {
        for effect in item.findall("filter/effect") {
            let effect_id = py::strip(or(&effect.findtext("effectid"), "")).to_string();
            if effect_id == "audiolevels" {
                let Some(p) = param(effect, "level") else { continue };
                if let Some(value) = float_text(p.findtext("value").as_deref()) {
                    clip.d.insert("volume".into(), jf(py::round_to(value * 100.0, 6)));
                }
                let points: Vec<Value> = self
                    .keyframe_points(p, origin)?
                    .into_iter()
                    .filter_map(|(t, v)| v.map(|v| point(t, py::round_to(v * 100.0, 6))))
                    .collect();
                if !points.is_empty() {
                    clip.keyframes().insert("volume".into(), Value::Array(points));
                }
            } else if effect_id != "timeremap" && !effect_id.is_empty() {
                self.not_imported(clip, effect, &effect_id);
            }
        }
        Ok(())
    }

    fn generator(&mut self, item: &Element, start: i64, end: i64, number: i64) {
        let mut text = String::new();
        for p in item.findall("effect/parameter") {
            if py::strip(or(&p.findtext("parameterid"), "")) == "str" {
                text = p.findtext("value").unwrap_or_default();
            }
        }
        let name = py::clean_text(or(&item.findtext("name"), "Title"), 240);
        let enabled = py::strip(or(&item.findtext("enabled"), "TRUE")).to_uppercase() != "FALSE";
        let shown = if text.is_empty() { name.clone() } else { text };
        let mut clip =
            Clip::title(name, shown, q(start) / &self.rate, (q(end) - q(start)) / &self.rate, number, enabled);
        // Moved, scaled, turned and faded as any picture (of the frame's size). A number there that
        // cannot be read costs the movement, not the file.
        let plain = clip.d.clone();
        if let Err(e) = int_or(item, "in", 0).and_then(|origin| self.picture(item, &mut clip, origin, None)) {
            clip.d = plain;
            let name = clip.d.get("name").and_then(Value::as_str).unwrap_or("Title");
            self.warnings.push(format!("Title \"{name}\": its movement and opacity could not be read ({e})."));
        }
        self.clips.push(clip);
    }

    /// A Premiere graphic (Essential Graphics text) as a Splice title.
    fn graphic(&mut self, item: &Element, effect: Option<&Element>, name: String, start: i64, end: i64, number: i64) {
        let mut text = String::new();
        let mut name = name;
        if let Some(effect) = effect {
            for p in effect.findall("parameter") {
                if py::strip(or(&p.findtext("name"), "")) == "Source Text" {
                    text = graphic_text(&p.findtext("value").unwrap_or_default());
                }
            }
            let cleaned = py::clean_text(or(&effect.findtext("name"), &name), 240);
            if !cleaned.is_empty() {
                name = cleaned;
            }
        }
        if text.is_empty() {
            self.warnings.push(format!(
                "Premiere graphic \"{name}\": its text could not be read from the file, so it was imported as a title showing the \
                 graphic's name. Retype the text."
            ));
        } else {
            self.warnings.push(format!(
                "Premiere graphic \"{name}\" was imported as a Splice title with its text; its font, style and position were not imported."
            ));
        }
        let enabled = py::strip(or(&item.findtext("enabled"), "TRUE")).to_uppercase() != "FALSE";
        let shown = if text.is_empty() { name.clone() } else { text };
        let clip = Clip::title(name, shown, q(start) / &self.rate, (q(end) - q(start)) / &self.rate, number, enabled);
        self.clips.push(clip);
    }

    /// Stereo arrives as one clipitem per channel, and a picture clip's embedded sound sits on
    /// its "V<n> sound" tracks: those collapse back into Splice's single clips.
    fn merge_sound(&mut self) {
        let clips = &mut self.clips;
        let mut by_id: HashMap<String, usize> = HashMap::new();
        for (i, c) in clips.iter().enumerate() {
            if let Some(id) = c.id.as_deref().filter(|id| !id.is_empty()) {
                by_id.insert(id.to_string(), i);
            }
        }
        type PictureKey = (i64, String, Q, Q, Q);
        let mut pictures: HashMap<PictureKey, usize> = HashMap::new();
        for (i, c) in clips.iter().enumerate() {
            if c.kind == "video" {
                pictures
                    .entry((c.track, c.media.clone(), c.start.clone(), c.duration.clone(), c.inn.clone()))
                    .or_insert(i);
            }
        }
        let partners_of = |clips: &[Clip], i: usize| -> Vec<usize> {
            clips[i].links.iter().filter_map(|r| by_id.get(r).copied()).filter(|p| *p != i).collect()
        };
        let same =
            |a: &Clip, b: &Clip| a.media == b.media && a.start == b.start && a.duration == b.duration && a.inn == b.inn;
        let mut keep: Vec<usize> = Vec::new();
        for i in 0..clips.len() {
            if clips[i].kind != "audio" {
                keep.push(i);
                continue;
            }
            let partners = partners_of(clips, i);
            let mut picture: Option<usize> = None;
            if let Some(own) = own_track(&clips[i].trackname) {
                let linked =
                    partners.iter().copied().find(|p| clips[*p].kind == "video" && same(&clips[*p], &clips[i]));
                picture = match linked {
                    Some(p) => Some(p),
                    None if !partners.iter().any(|p| clips[*p].kind == "video") => own.and_then(|track| {
                        let c = &clips[i];
                        pictures
                            .get(&(track, c.media.clone(), c.start.clone(), c.duration.clone(), c.inn.clone()))
                            .copied()
                    }),
                    None => None,
                };
                if let Some(p) = picture
                    && own != Some(clips[p].track)
                {
                    picture = None;
                }
            }
            let levels = clips[i].levels();
            if let Some(p) = picture
                && clips[p].sound.as_ref().is_none_or(|s| s.0 == levels.0 && s.1 == levels.1)
                && clips[p].enabled == clips[i].enabled
            {
                if clips[p].sound.is_none() {
                    let volume = clips[i].d.get("volume").cloned();
                    let keys = clips[i].kf.get("volume").cloned().filter(py::truthy);
                    let target = &mut clips[p];
                    target.sound = Some(levels);
                    target.d.insert("embeddedAudio".into(), Value::from(true));
                    if let Some(volume) = volume.filter(|v| v.as_f64() != Some(100.0)) {
                        target.d.insert("volume".into(), volume);
                    }
                    if let Some(keys) = keys {
                        target.keyframes().insert("volume".into(), keys);
                    }
                }
                continue;
            }
            let twin = partners.iter().any(|p| {
                let other = &clips[*p];
                other.kind == "audio" && same(other, &clips[i]) && other.kept && other.levels() == levels
            });
            if twin {
                continue;
            }
            clips[i].kept = true;
            keep.push(i);
        }
        let kept: HashSet<usize> = keep.iter().copied().collect();
        let mut groups = 0;
        for &i in &keep {
            let linked: Vec<usize> = partners_of(clips, i)
                .into_iter()
                .filter(|p| kept.contains(p) && clips[*p].kind != clips[i].kind)
                .collect();
            if !linked.is_empty() && !clips[i].d.contains_key("linkGroup") {
                groups += 1;
                let group = format!("xml-link-{groups}");
                for member in std::iter::once(i).chain(linked) {
                    if !clips[member].d.contains_key("linkGroup") {
                        clips[member].d.insert("linkGroup".into(), Value::from(group.clone()));
                    }
                }
            }
        }
        let mut slots: Vec<Option<Clip>> = std::mem::take(clips).into_iter().map(Some).collect();
        *clips = keep.into_iter().filter_map(|i| slots.get_mut(i).and_then(Option::take)).collect();
    }
}

/// `re.fullmatch(r'V(\d+) sound', name)`: `None` when it does not match, `Some(None)` when the
/// number is beyond any track.
fn own_track(name: &str) -> Option<Option<i64>> {
    let digits = name.strip_prefix('V')?.strip_suffix(" sound")?;
    if !py::is_digits(digits) {
        return None;
    }
    Some(py::int_text(digits).ok().and_then(|n| n.to_i64()))
}

fn point(time: f64, value: f64) -> Value {
    let mut map = Map::new();
    map.insert("time".into(), jf(time));
    map.insert("value".into(), jf(value));
    Value::Object(map)
}

fn set_key<'k>(keys: &mut Vec<(&'k str, Vec<Value>)>, key: &'k str, points: Vec<Value>) {
    match keys.iter_mut().find(|(k, _)| *k == key) {
        Some(slot) => slot.1 = points,
        None => keys.push((key, points)),
    }
}

/// `xmeml.read(data, budget)`.
pub fn read(data: &[u8], budget: &mut Budget, roots: &MediaRoots) -> Result<Value> {
    let root = xml::parse(data)?;
    let mut reader = Reader::new(&root, data, budget)?;
    reader.run()?;
    let clips: Vec<Value> = reader
        .clips
        .iter()
        .map(|c| {
            let mut map = c.d.clone();
            let exact = [("start", &c.start), ("duration", &c.duration), ("in", &c.inn), ("speed", &c.speed)];
            for (key, value) in exact {
                if map.contains_key(key) {
                    map.insert(key.into(), jf(ratio::to_f64(value)));
                }
            }
            if map.contains_key("keyframes") {
                map.insert("keyframes".into(), Value::Object(c.kf.clone()));
            }
            Value::Object(map)
        })
        .collect();
    let Reader { name, rate, width, height, media, markers, warnings, start_frames, drop, .. } = reader;
    project::build_project(
        Timeline {
            name,
            rate,
            width,
            height,
            media: media.into_iter().map(Value::Object).collect(),
            clips,
            markers,
            warnings,
            start_frames: start_frames.map(StartFrames::Frames),
            drop: Some(drop),
        },
        roots,
    )
}
