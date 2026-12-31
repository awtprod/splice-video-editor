//! Interpret a Resolve project and build Splice's project (`resolve/importer.py`). Anything Splice
//! does not represent is listed in `compatibilityWarnings` with the timeline, track and clip it
//! belongs to.

use std::cell::Cell;
use std::collections::{BTreeMap, HashMap, HashSet};

use serde_json::{Map, Value as Json, json};

use super::blobs::{self, BlobError, Budget, Kd};
use super::fusion::Composition;
use super::source::Source;
use super::{fairlight, fusion, grade};
use crate::py;
use crate::xml::Element;
use crate::{Error, Result};

thread_local! {
    static NATIVE: Cell<bool> = const { Cell::new(false) };
}

/// Runs `open`, reading Resolve projects as the native editor shows them: it has a switch for a
/// disabled clip, so a clip disabled in Resolve opens disabled with its own opacity (the reference
/// has no such switch and makes it transparent); and Color page grades, the Fairlight mixer and
/// Fusion titles open as its own settings (the reference names them as not imported).
pub fn for_native<T>(open: impl FnOnce() -> T) -> T {
    struct Back(bool);
    impl Drop for Back {
        fn drop(&mut self) {
            NATIVE.set(self.0);
        }
    }
    let _back = Back(NATIVE.replace(true));
    open()
}

/// Most tracks of each kind.
pub const MAX_TRACKS: usize = 64;
/// Most warning lines.
pub const MAX_WARNINGS: usize = 400;
/// Most markers.
pub const MAX_MARKERS: usize = 100_000;
/// Most timelines.
pub const MAX_TIMELINES: usize = 2_000;
const MAX_VOLUME: f64 = 200.0;
const TRACK_LOCKED: i64 = 0x1;
const TRACK_OFF: i64 = 0x2;
/// The mark in `resolveSource` of a project whose grades, mixer and Fusion titles were opened as
/// Splice's settings.
pub const WORK: &str = "work";
/// An audio track that is on solo.
const TRACK_SOLO: i64 = 0x20;
const CLIP_OFF: i64 = 0x2;
const MAX_SUMMARY_FOLDERS: usize = 4;
const MAX_EXAMPLES: usize = 5;
const MAX_DETAILS: usize = 2_000;
/// Inspector effect types and parameters.
pub const TRANSFORM: u64 = 4;
/// Composite.
pub const COMPOSITE: u64 = 2;
/// Sound clip volume.
pub const AUDIO_VOLUME: u64 = 124;
const POSITION_X: u64 = 40;
const POSITION_Y: u64 = 41;
const ZOOM_X: u64 = 42;
const ZOOM_Y: u64 = 43;
const OPACITY: u64 = 1;
const VOLUME_DB: u64 = 95;

fn media_type(tag: &str) -> &'static str {
    match tag {
        "Sm2MpVideoClip" => "video",
        "Sm2MpAudioClip" => "audio",
        "Sm2MpStillClip" => "still",
        "Sm2MpTimelineClip" => "timeline",
        "Sm2MpCompoundClip" => "compound",
        "Sm2MpMulticamClip" => "multicam",
        _ => "other",
    }
}

fn nested_label(kind: &str) -> Option<&'static str> {
    match kind {
        "timeline" => Some("nested timeline"),
        "compound" => Some("compound clip"),
        "multicam" => Some("multicam clip"),
        _ => None,
    }
}

pub fn audio_fade(name: &str) -> Option<&'static str> {
    match name {
        "Cross Fade 0DB" | "Cross Fade 0 dB" => Some("Constant Gain"),
        "Cross Fade +3DB" | "Cross Fade +3 dB" => Some("Constant Power"),
        _ => None,
    }
}

// ----------------------------------------------------------------------- element helpers

fn child<'a>(el: &'a Element, tag: &str) -> Option<&'a Element> {
    if tag == "." { Some(el) } else { el.find(tag) }
}

/// `_text`.
pub fn text(el: Option<&Element>, tag: &str) -> Option<String> {
    let c = child(el?, tag)?;
    let v = match (&c.raw, &c.text) {
        (Some(b), _) => String::from_utf8_lossy(b).into_owned(),
        (None, Some(t)) => t.clone(),
        (None, None) => return None,
    };
    let v = v.trim();
    if v.is_empty() { None } else { Some(v.to_string()) }
}

/// `_raw`.
pub fn raw(el: Option<&Element>, tag: &str) -> std::result::Result<Option<Vec<u8>>, BlobError> {
    let Some(el) = el else { return Ok(None) };
    let Some(c) = child(el, tag) else { return Ok(None) };
    if let Some(b) = &c.raw {
        return Ok(Some(b.clone()));
    }
    match &c.text {
        None => Ok(None),
        Some(t) if t.trim().is_empty() => Ok(None),
        Some(t) => blobs::parse_hex(t).map(Some),
    }
}

fn filled(el: &Element, tag: &str) -> bool {
    let Some(c) = el.find(tag) else { return false };
    if !c.children.is_empty() {
        return true;
    }
    if let Some(b) = &c.raw {
        return !b.is_empty();
    }
    let v = c.text.as_deref().unwrap_or("").trim();
    !v.is_empty() && v != "0"
}

fn walk<'a>(el: &'a Element, skip: &[&str]) -> Vec<&'a Element> {
    let mut out = Vec::new();
    let mut stack: Vec<&Element> = el.children.iter().rev().collect();
    while let Some(node) = stack.pop() {
        out.push(node);
        if !skip.contains(&node.tag.as_str()) {
            stack.extend(node.children.iter().rev());
        }
    }
    out
}

fn path<'a>(el: &'a Element, tags: &[&str]) -> Option<&'a Element> {
    let mut e = el;
    for t in tags {
        e = e.find(t)?;
    }
    Some(e)
}

fn join(directory: Option<String>, filename: Option<String>) -> Option<String> {
    let filename = filename.filter(|f| !f.is_empty());
    let directory = directory.filter(|d| !d.is_empty());
    let Some(filename) = filename else { return directory };
    let Some(directory) = directory else { return Some(filename) };
    if directory.ends_with('\\') || directory.ends_with('/') {
        return Some(directory + &filename);
    }
    let sep = if directory.contains('\\') && !directory.contains('/') { '\\' } else { '/' };
    Some(format!("{directory}{sep}{filename}"))
}

fn limit_denominator(x: f64, max_den: i128) -> (i128, i128) {
    // Fraction(x).limit_denominator(max_den) for 0 < x: x as an exact binary fraction.
    let bits = x.to_bits();
    let exponent = ((bits >> 52) & 0x7ff) as i64;
    let mantissa =
        if exponent == 0 { (bits & ((1 << 52) - 1)) << 1 } else { (bits & ((1 << 52) - 1)) | (1 << 52) } as i128;
    let e = exponent - 1075;
    let (mut n, mut d) = if e >= 0 {
        (mantissa << e.min(60), 1i128)
    } else if -e <= 74 {
        (mantissa, 1i128 << (-e))
    } else {
        return (0, 1);
    };
    let g = gcd(n, d);
    n /= g;
    d /= g;
    if d <= max_den {
        return (n, d);
    }
    let (num0, den0) = (n, d);
    let (mut p0, mut q0, mut p1, mut q1) = (0i128, 1i128, 1i128, 0i128);
    loop {
        let a = n / d;
        let q2 = q0 + a * q1;
        if q2 > max_den {
            break;
        }
        (p0, q0, p1, q1) = (p1, q1, p0 + a * p1, q2);
        (n, d) = (d, n - a * d);
    }
    let k = (max_den - q0) / q1;
    let (b1n, b1d) = (p0 + k * p1, q0 + k * q1);
    let (b2n, b2d) = (p1, q1);
    let dist = |pn: i128, pd: i128| ((pn * den0 - num0 * pd).abs(), pd * den0);
    let (a2, d2) = dist(b2n, b2d);
    let (a1, d1) = dist(b1n, b1d);
    if a2 * d1 <= a1 * d2 { (b2n, b2d) } else { (b1n, b1d) }
}

fn gcd(mut a: i128, mut b: i128) -> i128 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a.abs().max(1)
}

/// `rational`: an exact rate for a Resolve rate.
pub fn rational(fps: f64) -> (i64, i64) {
    for base in [24i64, 30, 48, 60, 96, 120, 240] {
        if (fps - base as f64 * 1000.0 / 1001.0).abs() < 5e-4 {
            return (base * 1000, 1001);
        }
    }
    if (fps - fps.round()).abs() < 1e-6 {
        return (py::round(fps, 0) as i64, 1);
    }
    let (n, d) = limit_denominator(fps, 1001);
    (n as i64, d as i64)
}

/// `fps_label`.
pub fn fps_label(num: i64, den: i64) -> String {
    let s = format!("{:.3}", num as f64 / den as f64);
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// `timecode`.
pub fn timecode(frame: i64, num: i64, den: i64) -> String {
    let nominal = (py::round(num as f64 / den as f64, 0) as u64).max(1);
    let sign = if frame < 0 { "-" } else { "" };
    let frame = frame.unsigned_abs();
    let (seconds, frames) = (frame / nominal, frame % nominal);
    format!("{sign}{:02}:{:02}:{:02}:{:02}", seconds / 3600, seconds / 60 % 60, seconds % 60, frames)
}

// ----------------------------------------------------------------------- the model

/// A media pool entry.
#[derive(Debug, Clone)]
pub struct MediaInfo<'a> {
    /// Resolve id.
    pub id: String,
    /// Kind.
    pub kind: &'static str,
    /// Name.
    pub name: Option<String>,
    /// Bin id.
    pub bin: Option<String>,
    /// File path.
    pub path: Option<String>,
    /// Frames.
    pub frames: Option<i128>,
    /// Rate.
    pub rate: Option<f64>,
    /// Width, height.
    pub resolution: Option<(u32, u32)>,
    /// Sound length.
    pub audio_seconds: Option<f64>,
    /// Sound tracks.
    pub tracks: i64,
    /// Its sequence.
    pub sequence: Option<&'a Element>,
    /// Its timeline.
    pub timeline: Option<&'a Element>,
}

/// A timeline.
#[derive(Debug, Clone)]
pub struct Timeline<'a> {
    /// Resolve id.
    pub id: String,
    /// `timeline`, `compound` or `multicam`.
    pub kind: &'static str,
    /// Name.
    pub name: String,
    /// The media pool entry naming it.
    pub media: Option<String>,
    /// Its sequence.
    pub sequence: Option<&'a Element>,
    /// Its container.
    pub container: &'a Element,
}

/// What was read from a project.
pub struct Model<'a> {
    /// The source.
    pub source: &'a Source,
    /// Decompression budget.
    pub budget: Budget,
    /// Problems found.
    pub problems: Vec<String>,
    /// Media in pool order.
    pub media: Vec<MediaInfo<'a>>,
    media_index: HashMap<String, usize>,
    /// Bin names in order.
    pub bin_names: Vec<(String, String)>,
    /// Bin paths.
    pub bin_paths: HashMap<String, String>,
    /// Timelines.
    pub timelines: Vec<Timeline<'a>>,
    /// Markers by owner.
    pub markers: HashMap<String, Vec<blobs::Marker>>,
    /// Project name.
    pub name: String,
    handle_order: Vec<String>,
    /// Media some timeline uses.
    pub used_media: HashSet<String>,
    /// Read for the native editor ([`for_native`]).
    pub native: bool,
    /// Grades, the mixer and Fusion titles open as Splice's own settings: for the native editor, but
    /// for the timeline of a project it opened before it did so ([`WORK`]).
    pub work: bool,
}

impl<'a> Model<'a> {
    fn note(&mut self, m: String) {
        if self.problems.len() < MAX_WARNINGS {
            self.problems.push(m);
        }
    }

    fn message(&mut self, data: &[u8], what: &str) -> Option<Vec<u8>> {
        match blobs::unwrap(data, &mut self.budget, blobs::MAX_BLOB_OUTPUT) {
            Ok(p) => Some(p),
            Err(e) => {
                self.note(format!("{what} could not be decoded ({}).", e.0));
                None
            }
        }
    }

    /// A media entry by id.
    pub fn media_by_id(&self, id: &str) -> Option<&MediaInfo<'a>> {
        self.media_index.get(id).map(|&i| &self.media[i])
    }

    fn read_markers(&mut self) {
        let mut other = 0;
        let project = &self.source.project;
        for el in project.iter() {
            if !el.tag.ends_with("LockableBlob") || el.find("BlobOwner").is_none() {
                continue;
            }
            let kind = matches!(el.tag.as_str(), "Sm2SequenceLockableBlob" | "Sm2TiItemLockableBlob");
            let owner = text(Some(el), "BlobOwner");
            if !kind {
                other += 1;
                continue;
            }
            let fields = match raw(Some(el), "FieldsBlob").and_then(|r| blobs::keyed_dict(&r.unwrap_or_default())) {
                Ok(f) => f,
                Err(_) => {
                    self.note("A marker list could not be decoded.".into());
                    continue;
                }
            };
            let Some(data) = fields.get("BlobData").and_then(Kd::as_bytes).map(<[u8]>::to_vec) else { continue };
            let Some(owner) = owner else { continue };
            let Some(payload) = self.message(&data, "A marker list") else { continue };
            match blobs::markers(&payload, MAX_MARKERS) {
                Ok(found) => self.markers.entry(owner).or_default().extend(found),
                Err(e) => self.note(format!("A marker list could not be decoded ({}).", e.0)),
            }
        }
        if other > 0 {
            self.note(format!(
                "{other} other Resolve annotation record(s) (media pool markers and clip metadata) are not imported."
            ));
        }
    }

    fn read_media(&mut self, el: &'a Element, bin_id: Option<String>) -> Result<()> {
        let Some(mid) = el.get("DbId").filter(|m| !m.is_empty()) else { return Ok(()) };
        if self.media_index.contains_key(mid) || !el.tag.starts_with("Sm2Mp") {
            return Ok(());
        }
        let name = text(Some(el), "Name");
        let label = name.clone().unwrap_or_else(|| mid.to_string());
        let mut m = MediaInfo {
            id: mid.to_string(),
            kind: media_type(&el.tag),
            name: name.clone(),
            bin: bin_id,
            path: None,
            frames: None,
            rate: None,
            resolution: None,
            audio_seconds: None,
            tracks: 0,
            sequence: None,
            timeline: None,
        };
        let main = if el.tag == "Sm2MpAudioClip" { "BtAudioInfo" } else { "BtVideoInfo" };
        for node in walk(el, &["Sequence", "TimelineSharedHandle"]) {
            if node.tag != "BtVideoInfo" && node.tag != "BtAudioInfo" {
                continue;
            }
            let clip = raw(Some(node), "Clip").map_err(|e| Error::invalid(e.0))?;
            if let Some(clip) = clip
                && m.path.is_none()
                && node.tag == main
                && let Some(payload) = self.message(&clip, &format!("The media pool entry {label}"))
            {
                match blobs::protobuf(&payload) {
                    Ok(fields) => {
                        m.path = join(
                            blobs::pb_text(blobs::pb_first(&fields, 1, Some(2))),
                            blobs::pb_text(blobs::pb_first(&fields, 2, Some(2))),
                        )
                    }
                    Err(_) => self.note(format!("The file path of {label} could not be decoded.")),
                }
            }
            let details = (|| -> std::result::Result<(), BlobError> {
                if node.tag == "BtVideoInfo" {
                    if let Some(timing) = raw(Some(node), "Time")?.filter(|t| !t.is_empty()) {
                        let kd = blobs::keyed_dict(&timing)?;
                        if let Some(n) = kd.get("NumFrames").and_then(Kd::as_int) {
                            m.frames = Some(n);
                        }
                        if let Some(b) = kd.get("FrameRate").and_then(Kd::as_bytes) {
                            m.rate = Some(blobs::frame_rate(b)?);
                        }
                    }
                    if let Some(geometry) = raw(Some(node), "Geometry")?.filter(|t| !t.is_empty()) {
                        let kd = blobs::keyed_dict(&geometry)?;
                        if let Some(b) = kd.get("Resolution").and_then(Kd::as_bytes) {
                            m.resolution = Some(blobs::resolution(b)?);
                        }
                    }
                } else if let Some(tracks) = raw(Some(node), "TracksBA")?.filter(|t| !t.is_empty()) {
                    for value in blobs::keyed_dict(&tracks)?.values() {
                        let Some(b) = value.as_bytes() else { continue };
                        let inner = blobs::keyed_dict(b)?;
                        if inner.get("DbType").and_then(Kd::as_str) != Some("BtAudioTrack") {
                            continue;
                        }
                        m.tracks += 1;
                        if let (Some(rate), Some(samples)) =
                            (inner.get("SampleRate").and_then(Kd::as_int), inner.get("Duration").and_then(Kd::as_int))
                            && rate > 0
                            && samples >= 0
                        {
                            m.audio_seconds = Some(m.audio_seconds.unwrap_or(0.0).max(samples as f64 / rate as f64));
                        }
                    }
                }
                Ok(())
            })();
            if let Err(e) = details {
                self.note(format!("Stream details of {label} could not be decoded ({}).", e.0));
            }
        }
        let mut seq = path(el, &["TimelineSharedHandle", "Sm2Timeline", "Sequence", "Sm2Sequence"]);
        let mut timeline = path(el, &["TimelineSharedHandle", "Sm2Timeline"]);
        if seq.is_none() {
            seq = path(el, &["Sequence", "Sm2Sequence"]);
            timeline = None;
        }
        if let Some(s) = seq
            && s.get("DbId").is_some_and(|d| !d.is_empty())
        {
            m.sequence = Some(s);
            m.timeline = timeline;
        }
        self.media_index.insert(mid.to_string(), self.media.len());
        self.media.push(m);
        Ok(())
    }

    fn read_timelines(&mut self) -> Result<()> {
        let mut containers: Vec<(String, &'a Element)> = Vec::new();
        for root in &self.source.containers {
            if let Some(id) = root.get("DbId").filter(|d| !d.is_empty()) {
                match containers.iter_mut().find(|(k, _)| k == id) {
                    Some(slot) => slot.1 = root,
                    None => containers.push((id.to_string(), root)),
                }
            }
        }
        let has_container = |id: &str| containers.iter().any(|(k, _)| k == id);
        let mut container_for: Vec<(String, String)> = Vec::new();
        for m in &self.media {
            let Some(seq) = m.sequence else { continue };
            let mut reference = None;
            if let Some(data) = raw(Some(seq), "FieldsBlob").map_err(|e| Error::invalid(e.0))?
                && !data.is_empty()
                && blobs::is_keyed_dict(&data)
                && let Ok(kd) = blobs::keyed_dict(&data)
            {
                reference = kd.get("SeqRef").and_then(Kd::as_str).map(str::to_string);
            }
            if let Some(r) = reference.filter(|r| has_container(r)) {
                container_for.push((m.id.clone(), r));
            }
        }
        let mut claimed: HashSet<String> = container_for.iter().map(|(_, c)| c.clone()).collect();
        let mut by_sequence: HashMap<String, String> = HashMap::new();
        for m in &self.media {
            if let Some(s) = m.sequence {
                by_sequence.insert(s.get("DbId").unwrap_or("").to_string(), m.id.clone());
            }
        }
        for (cid, root) in &containers {
            if claimed.contains(cid) {
                continue;
            }
            let mut refs = std::collections::BTreeSet::new();
            for vec in root.children.iter().filter(|v| v.tag.ends_with("TrackVec")) {
                for holder in &vec.children {
                    for track in &holder.children {
                        if let Some(r) = text(Some(track), "Sequence") {
                            refs.insert(r);
                        }
                    }
                }
            }
            for r in refs {
                if let Some(mid) = by_sequence.get(&r)
                    && !container_for.iter().any(|(m, _)| m == mid)
                {
                    container_for.push((mid.clone(), cid.clone()));
                    claimed.insert(cid.clone());
                    break;
                }
            }
        }
        let order: HashMap<String, usize> = self.handle_order.iter().enumerate().map(|(i, t)| (t.clone(), i)).collect();
        let mut found: Vec<Timeline<'a>> = Vec::new();
        for (mid, cid) in &container_for {
            let m = &self.media[self.media_index[mid]];
            let kind = if m.kind == "compound" || m.kind == "multicam" { m.kind } else { "timeline" };
            let name = text(m.timeline, "Name").or(m.name.clone()).unwrap_or_else(|| "Timeline".into());
            let tid = m.timeline.and_then(|t| t.get("DbId")).filter(|t| !t.is_empty()).map(str::to_string);
            let container =
                containers.iter().find(|(k, _)| k == cid).map(|(_, r)| *r).expect("claimed containers exist");
            found.push(Timeline {
                id: tid.unwrap_or_else(|| cid.clone()),
                kind,
                name,
                media: Some(mid.clone()),
                sequence: m.sequence,
                container,
            });
        }
        let mut unreferenced = 0;
        for (cid, root) in &containers {
            if !claimed.contains(cid) {
                found.push(Timeline {
                    id: cid.clone(),
                    kind: "timeline",
                    name: "Unreferenced timeline".into(),
                    media: None,
                    sequence: None,
                    container: root,
                });
                unreferenced += 1;
            }
        }
        for _ in 0..unreferenced {
            self.note(
                "A timeline is not referenced by any media pool entry; it is listed as “Unreferenced timeline”.".into(),
            );
        }
        let rank = |k: &str| match k {
            "timeline" => 0,
            "compound" => 1,
            "multicam" => 2,
            _ => 3,
        };
        let n = order.len();
        found.sort_by(|a, b| {
            (rank(a.kind), order.get(&a.id).copied().unwrap_or(n), &a.name).cmp(&(
                rank(b.kind),
                order.get(&b.id).copied().unwrap_or(n),
                &b.name,
            ))
        });
        if found.len() > MAX_TIMELINES {
            return Err(Error::invalid("The project has more timelines than Splice lists."));
        }
        let mut used = HashSet::new();
        for t in &found {
            for vec in t.container.children.iter().filter(|v| v.tag.ends_with("TrackVec")) {
                for holder in &vec.children {
                    for track in &holder.children {
                        for items in track.children_named("Items") {
                            for item_holder in &items.children {
                                for item in &item_holder.children {
                                    if let Some(r) = text(Some(item), "MediaRef") {
                                        used.insert(r);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        self.used_media = used;
        self.timelines = found;
        Ok(())
    }

    /// Timeline labels.
    pub fn labels(&self) -> Vec<String> {
        self.timelines
            .iter()
            .map(|t| {
                let suffix = match t.kind {
                    "compound" => " · compound clip",
                    "multicam" => " · multicam clip",
                    _ => "",
                };
                format!("{}{suffix}", t.name)
            })
            .collect()
    }
}

/// `read`: interpret a source.
pub fn read(source: &Source) -> Result<Model<'_>> {
    let mut m = Model {
        source,
        budget: Budget::default(),
        problems: vec![],
        media: vec![],
        media_index: HashMap::new(),
        bin_names: vec![],
        bin_paths: HashMap::new(),
        timelines: vec![],
        markers: HashMap::new(),
        name: String::new(),
        handle_order: vec![],
        used_media: HashSet::new(),
        native: NATIVE.get(),
        work: NATIVE.get(),
    };
    let project = &source.project;
    m.name = text(Some(project), "ProjectName").unwrap_or_else(|| "Resolve project".into());
    if let Some(h) = project.find("TimelineHandleVec") {
        m.handle_order = h.children.iter().map(|e| text(Some(e), ".").unwrap_or_default()).collect();
    }
    m.read_markers();
    let mut parents: HashMap<String, Option<String>> = HashMap::new();
    for folder in &source.bins {
        let fid = folder.get("DbId").unwrap_or("").to_string();
        let name = text(Some(folder), "Name").unwrap_or_else(|| "Bin".into());
        match m.bin_names.iter_mut().find(|(k, _)| *k == fid) {
            Some(slot) => slot.1 = name,
            None => m.bin_names.push((fid.clone(), name)),
        }
        parents.insert(fid.clone(), text(Some(folder), "MpFolder"));
        if let Some(vec) = folder.find("MediaVec") {
            for holder in &vec.children {
                for el in &holder.children {
                    m.read_media(el, Some(fid.clone()))?;
                }
            }
        }
    }
    let names: HashMap<String, String> = m.bin_names.iter().cloned().collect();
    for (fid, _) in m.bin_names.clone() {
        let mut list = Vec::new();
        let mut seen = HashSet::new();
        let mut node = Some(fid.clone());
        while let Some(n) = node.clone() {
            if !names.contains_key(&n) || seen.contains(&n) || seen.len() >= 64 {
                break;
            }
            seen.insert(n.clone());
            list.push(names[&n].clone());
            node = parents.get(&n).cloned().flatten();
        }
        let p = if list.len() > 1 {
            list[..list.len() - 1].iter().rev().cloned().collect::<Vec<_>>().join("/")
        } else {
            String::new()
        };
        m.bin_paths.insert(fid, p);
    }
    m.read_timelines()?;
    Ok(m)
}

// ----------------------------------------------------------------------- warnings

fn place_split(text: &str) -> Option<(&str, &str)> {
    // (?P<where>.+? · .+? at -?DD:DD:DD:DD): (?P<what>.+)\Z, earliest end of `where`.
    let b = text.as_bytes();
    let mut i = 0;
    while let Some(p) = text[i..].find(": ") {
        let at = i + p;
        let what = &text[at + 2..];
        if !what.is_empty() && where_ok(&text[..at]) {
            return Some((&text[..at], what));
        }
        i = at + 1;
        if i >= b.len() {
            break;
        }
    }
    None
}

fn where_ok(w: &str) -> bool {
    let b = w.as_bytes();
    if b.len() < 15 {
        return false;
    }
    let tc = &b[b.len() - 11..];
    let digits = |s: &[u8]| s.iter().all(u8::is_ascii_digit);
    if !(digits(&tc[0..2])
        && tc[2] == b':'
        && digits(&tc[3..5])
        && tc[5] == b':'
        && digits(&tc[6..8])
        && tc[8] == b':'
        && digits(&tc[9..11]))
    {
        return false;
    }
    let mut head = &w[..w.len() - 11];
    head = head.strip_suffix('-').unwrap_or(head);
    let Some(q) = head.strip_suffix(" at ") else { return false };
    // q = part1 " · " part2, both non-empty.
    let sep = " · ";
    let mut from = 0;
    while let Some(p) = q[from..].find(sep) {
        let j = from + p;
        if j >= 1 && j + sep.len() < q.len() {
            return true;
        }
        from = j + 1;
        while !q.is_char_boundary(from) {
            from += 1;
        }
        if from >= q.len() {
            break;
        }
    }
    false
}

fn number_shape(what: &str) -> String {
    // [-+]?[0-9]+(?:\.[0-9]+)?  ->  #
    let b = what.as_bytes();
    let mut out = String::new();
    let mut i = 0;
    while i < b.len() {
        let start = i;
        let mut j = i;
        if b[j] == b'-' || b[j] == b'+' {
            j += 1;
        }
        let d0 = j;
        while j < b.len() && b[j].is_ascii_digit() {
            j += 1;
        }
        if j > d0 {
            if j + 1 < b.len() && b[j] == b'.' && b[j + 1].is_ascii_digit() {
                j += 1;
                while j < b.len() && b[j].is_ascii_digit() {
                    j += 1;
                }
            }
            out.push('#');
            i = j;
            continue;
        }
        let ch = what[start..].chars().next().unwrap_or(' ');
        out.push(ch);
        i = start + ch.len_utf8();
    }
    out
}

struct Group {
    what: String,
    texts: Vec<(Option<String>, String)>,
    seen: HashSet<String>,
    variants: HashSet<String>,
    count: usize,
}

/// Compatibility lines, grouped per kind of clip line.
#[derive(Default)]
pub struct Warnings {
    groups: Vec<((bool, String), Group)>,
    index: HashMap<(bool, String), usize>,
    extra: usize,
    kept: usize,
}

impl Warnings {
    /// Add a line.
    pub fn add(&mut self, text: String) {
        let (place, what) = match place_split(&text) {
            Some((w, what)) => (Some(w.to_string()), what.to_string()),
            None => (None, text.clone()),
        };
        let key = (place.is_some(), if place.is_some() { number_shape(&what) } else { text.clone() });
        let i = match self.index.get(&key) {
            Some(&i) => i,
            None => {
                if self.groups.len() >= MAX_WARNINGS {
                    self.extra += 1;
                    return;
                }
                self.groups.push((
                    key.clone(),
                    Group {
                        what: what.clone(),
                        texts: vec![],
                        seen: HashSet::new(),
                        variants: HashSet::new(),
                        count: 0,
                    },
                ));
                self.index.insert(key, self.groups.len() - 1);
                self.groups.len() - 1
            }
        };
        let g = &mut self.groups[i].1;
        if g.seen.contains(&text) {
            return;
        }
        g.count += 1;
        g.variants.insert(what);
        // (Past the budget, a group still keeps its first example: its line is built from it.)
        if self.kept < MAX_DETAILS * 4 || g.texts.is_empty() {
            self.kept += 1;
            g.seen.insert(text.clone());
            g.texts.push((place, text));
        }
    }

    fn line(g: &Group) -> String {
        if g.count == 1 {
            return g.texts[0].1.clone();
        }
        let places: Vec<String> =
            g.texts.iter().take(MAX_EXAMPLES).map(|(w, _)| w.clone().unwrap_or_else(|| "None".into())).collect();
        let more = g.count as i64 - places.len() as i64;
        let differ = if g.variants.len() > 1 { " (the values differ from clip to clip)" } else { "" };
        format!(
            "{} clips: {}{differ}. For example: {}{}.",
            g.count,
            g.what.trim_end_matches('.'),
            places.join("; "),
            if more > 0 { format!("; and {more} more") } else { String::new() }
        )
    }

    /// The lines.
    pub fn result(&self) -> Vec<String> {
        let mut out: Vec<String> = self.groups.iter().map(|(_, g)| Self::line(g)).collect();
        if self.extra > 0 {
            out.push(format!("{} more items are not imported; they are kept in the Resolve project.", self.extra));
        }
        out
    }

    /// Each grouped line's clip lines.
    pub fn details(&self) -> Map<String, Json> {
        let mut out = Map::new();
        for (_, g) in &self.groups {
            if g.count > 1 {
                out.insert(
                    Self::line(g),
                    Json::Array(g.texts.iter().take(MAX_DETAILS).map(|(_, t)| Json::from(t.clone())).collect()),
                );
            }
        }
        out
    }
}

/// `volume_percent`.
pub fn volume_percent(db: f64) -> (f64, bool) {
    if !db.is_finite() {
        return if db < 0.0 { (0.0, false) } else { (MAX_VOLUME, true) };
    }
    let gain = 100.0 * 10f64.powf(db.min(60.0) / 20.0);
    if gain > MAX_VOLUME + 1e-9 { (MAX_VOLUME, true) } else { (py::round(gain, 3), false) }
}

/// One decoded effect.
pub struct Effect {
    /// Effect type.
    pub kind: Option<u64>,
    /// Parameters with their first value.
    pub params: Vec<(u64, Option<f64>)>,
    /// A plugin name.
    pub plugin: Option<String>,
    /// Keyframed.
    pub keyed: bool,
}

/// `effects.decode`.
pub fn decode_effects(payload: &[u8]) -> std::result::Result<Vec<Effect>, BlobError> {
    let mut out = Vec::new();
    for value in blobs::pb_all(&blobs::protobuf(payload)?, 1, Some(2)) {
        let Some(value) = value.bytes() else { continue };
        let effect = blobs::protobuf(value)?;
        let kind = blobs::pb_first(&effect, 1, Some(0)).and_then(blobs::Pb::int);
        let mut params: Vec<(u64, Option<f64>)> = Vec::new();
        let mut plugin: Option<String> = None;
        let mut keyed = false;
        for raw_param in blobs::pb_all(&effect, 9, Some(2)) {
            let param = blobs::protobuf(raw_param.bytes().unwrap_or(&[]))?;
            let pid = blobs::pb_first(&param, 1, Some(0)).and_then(blobs::Pb::int);
            let mut number = None;
            for holder in blobs::pb_all(&param, 3, Some(2)) {
                let h = blobs::protobuf(holder.bytes().unwrap_or(&[]))?;
                for inner in blobs::pb_all(&h, 1, Some(2)) {
                    if number.is_none() {
                        number = blobs::pb_double(blobs::pb_first(
                            &blobs::protobuf(inner.bytes().unwrap_or(&[]))?,
                            2,
                            Some(1),
                        ));
                    }
                }
                for inner in blobs::pb_all(&h, 2, Some(2)) {
                    if plugin.is_none() {
                        plugin = blobs::pb_text(blobs::pb_first(
                            &blobs::protobuf(inner.bytes().unwrap_or(&[]))?,
                            2,
                            Some(2),
                        ));
                    }
                }
            }
            if !blobs::pb_all(&param, 4, None).is_empty() {
                keyed = true;
            }
            if let Some(pid) = pid {
                match params.iter_mut().find(|(k, _)| *k == pid) {
                    Some(slot) => slot.1 = number,
                    None => params.push((pid, number)),
                }
            }
        }
        out.push(Effect { kind, params, plugin, keyed });
    }
    Ok(out)
}

fn param(params: &[(u64, Option<f64>)], id: u64) -> Option<f64> {
    params.iter().find(|(k, _)| *k == id).and_then(|(_, v)| *v)
}

fn apply_effects(
    model: &mut Model,
    data: &[u8],
    place: &str,
    w: &mut Warnings,
    clip: &mut Map<String, Json>,
    is_video: bool,
) {
    let Some(payload) = model.message(data, &format!("{place} effects")) else {
        w.add(format!("{place}: its effects could not be decoded and are not imported."));
        return;
    };
    let decoded = match decode_effects(&payload) {
        Ok(d) => d,
        Err(e) => {
            w.add(format!("{place}: its effects could not be decoded ({}) and are not imported.", e.0));
            return;
        }
    };
    for e in decoded {
        if e.params.is_empty() && e.plugin.is_none() {
            continue;
        }
        let keys: HashSet<u64> = e.params.iter().map(|(k, _)| *k).collect();
        if e.keyed {
            w.add(format!(
                "{place}: keyframed effect parameters are not imported (the first value is used where known)."
            ));
        }
        if is_video && e.kind == Some(TRANSFORM) {
            let zoom = [param(&e.params, ZOOM_X), param(&e.params, ZOOM_Y)];
            let (mut x, mut y, mut scale) = (Json::from(0), Json::from(0), Json::from(100));
            let mut approximate = Vec::new();
            if zoom.iter().any(Option::is_some) {
                let (zx, zy) = (zoom[0].unwrap_or(1.0), zoom[1].unwrap_or(1.0));
                let s = py::round(100.0 * (zx + zy) / 2.0, 4);
                scale = py::num(s);
                approximate.push(format!("zoom ({} %)", py::fmt_g(s)));
                if (zx - zy).abs() > 1e-6 {
                    w.add(format!("{place}: uneven zoom is imported as an even zoom."));
                }
            }
            if let Some(px) = param(&e.params, POSITION_X) {
                x = py::num(py::round(px * 100.0, 6));
            }
            if let Some(py_) = param(&e.params, POSITION_Y) {
                let v = py::round(-py_ * 100.0, 6);
                y = py::num(v);
                approximate.push(format!("vertical position ({} %)", py::fmt_g(v)));
            }
            let f = |v: &Json| v.as_f64().unwrap_or(0.0);
            if !(10.0..=400.0).contains(&f(&scale)) || f(&x).abs() > 100.0 || f(&y).abs() > 100.0 {
                w.add(format!("{place}: its transform is outside the range Splice edits and is clamped."));
                let clamp = |v: &Json, lo: f64, hi: f64| -> Json {
                    let n = f(v);
                    if n > hi {
                        if hi.fract() == 0.0 && v.is_i64() { Json::from(hi as i64) } else { int_or_float(hi) }
                    } else if n < lo {
                        int_or_float(lo)
                    } else {
                        v.clone()
                    }
                };
                scale = clamp(&scale, 10.0, 400.0);
                x = clamp(&x, -100.0, 100.0);
                y = clamp(&y, -100.0, 100.0);
            }
            clip.insert("transform".into(), json!({"x": x, "y": y, "scale": scale, "rotation": 0}));
            if !approximate.is_empty() {
                let one = approximate.len() == 1;
                w.add(format!(
                    "{place}: its {} {} approximate: Resolve’s {} inferred, not measured. Check the picture.",
                    approximate.join(" and "),
                    if one { "is" } else { "are" },
                    if one { "unit for it is" } else { "units for them are" }
                ));
            }
            if keys.iter().any(|k| ![POSITION_X, POSITION_Y, ZOOM_X, ZOOM_Y].contains(k)) {
                w.add(format!("{place}: rotation, anchor, pitch, yaw or flip settings are not imported."));
            }
        } else if is_video && e.kind == Some(COMPOSITE) {
            if let Some(o) = param(&e.params, OPACITY).filter(|o| (0.0..=100.0).contains(o)) {
                let v = py::round(o, 4);
                clip.insert("opacity".into(), py::num(v));
                w.add(format!(
                    "{place}: its opacity ({} %) is approximate: Resolve’s unit for it is inferred, not measured.",
                    py::fmt_g(v)
                ));
            }
            if keys.iter().any(|k| *k != OPACITY) {
                w.add(format!("{place}: its composite mode is not imported."));
            }
        } else if let Some(plugin) = &e.plugin {
            w.add(format!("{place}: the effect {plugin} is not imported."));
        } else if !is_video && e.kind == Some(AUDIO_VOLUME) {
            if let Some(db) = param(&e.params, VOLUME_DB).filter(|d| !d.is_nan()) {
                let (v, clamped) = volume_percent(db);
                clip.insert("volume".into(), py::num(v));
                if clamped {
                    w.add(format!("{place}: its clip volume ({}{:.2} dB) is above the +6.02 dB Splice plays and is clamped to +6.02 dB.", if db >= 0.0 { "+" } else { "" }, db));
                }
            }
            if keys.iter().any(|k| *k != VOLUME_DB) {
                w.add(format!("{place}: clip audio settings other than volume (such as pan) are not imported."));
            }
        } else if !is_video {
            w.add(format!(
                "{place}: clip audio adjustments other than volume (pan or Fairlight clip settings, Resolve effect type {}) are not imported.",
                e.kind.map(|k| k.to_string()).unwrap_or_else(|| "None".into())
            ));
        } else if e.kind == Some(6) {
            w.add(format!("{place}: its cropping is not imported."));
        } else {
            w.add(format!(
                "{place}: an Inspector effect (type {}) is not imported.",
                e.kind.map(|k| k.to_string()).unwrap_or_else(|| "None".into())
            ));
        }
    }
}

fn int_or_float(v: f64) -> Json {
    if v.fract() == 0.0 { Json::from(v as i64) } else { py::num(v) }
}

fn item_links(model: &mut Model, item: &Element) -> Result<Vec<String>> {
    let Some(data) = raw(Some(item), "FieldsBlob").map_err(|e| Error::invalid(e.0))? else { return Ok(vec![]) };
    if data.is_empty() {
        return Ok(vec![]);
    }
    let Some(payload) = model.message(&data, "A clip link") else { return Ok(vec![]) };
    let r = (|| -> std::result::Result<Vec<String>, BlobError> {
        let Some(first) = blobs::pb_first(&blobs::protobuf(&payload)?, 1, Some(2))
            .and_then(blobs::Pb::bytes)
            .map(<[u8]>::to_vec)
            .filter(|b| !b.is_empty())
        else {
            return Ok(vec![]);
        };
        let Some(group) = blobs::pb_first(&blobs::protobuf(&first)?, 1, Some(2))
            .and_then(blobs::Pb::bytes)
            .map(<[u8]>::to_vec)
            .filter(|b| !b.is_empty())
        else {
            return Ok(vec![]);
        };
        let Some(listed) = blobs::pb_first(&blobs::protobuf(&group)?, 1, Some(2))
            .and_then(blobs::Pb::bytes)
            .map(<[u8]>::to_vec)
            .filter(|b| !b.is_empty())
        else {
            return Ok(vec![]);
        };
        Ok(blobs::keyed_dict(&listed)?.values().filter_map(|v| v.as_str().map(str::to_string)).collect())
    })();
    Ok(r.unwrap_or_default())
}

fn clip_fx(model: &mut Model, item: &Element) -> Result<bool> {
    let Some(data) = raw(Some(item), "FieldsBlob").map_err(|e| Error::invalid(e.0))? else { return Ok(false) };
    if data.is_empty() {
        return Ok(false);
    }
    let Some(payload) = model.message(&data, "A clip description") else { return Ok(false) };
    let r = (|| -> std::result::Result<bool, BlobError> {
        let first = blobs::pb_first(&blobs::protobuf(&payload)?, 1, Some(2))
            .and_then(blobs::Pb::bytes)
            .map(<[u8]>::to_vec)
            .filter(|b| !b.is_empty());
        let group = match first {
            Some(f) => blobs::pb_first(&blobs::protobuf(&f)?, 1, Some(2))
                .and_then(blobs::Pb::bytes)
                .map(<[u8]>::to_vec)
                .filter(|b| !b.is_empty()),
            None => None,
        };
        Ok(match group {
            Some(g) => !blobs::pb_all(&blobs::protobuf(&g)?, 2, Some(2)).is_empty(),
            None => false,
        })
    })();
    Ok(r.unwrap_or(false))
}

/// The colour settings of the grade a clip or a timeline has (`None`: it corrects nothing).
fn graded(el: &Element, budget: &mut Budget) -> std::result::Result<Option<grade::Shown>, BlobError> {
    if !filled(el, "pLmVerTable") {
        return Ok(None);
    }
    let missing = || BlobError("it is not in the project, or larger than Splice reads".into());
    let table = path(el, &["pLmVerTable", "ListMgt__LmVersionTable"]).ok_or_else(missing)?;
    let active = text(Some(table), "pActive");
    let mut versions = table
        .find("Locals")
        .into_iter()
        .flat_map(|l| &l.children)
        .flat_map(|e| &e.children)
        .filter(|v| v.tag == "ListMgt__LmVersion");
    // (Where it names one that is not here, none of the others is it.)
    let version = match active.as_deref() {
        Some(id) => versions.find(|v| v.get("DbId") == Some(id)),
        None => versions.next(),
    }
    .ok_or_else(missing)?;
    if !matches!(text(Some(version), "HasCorrection").as_deref(), Some("true" | "1")) {
        return Ok(None);
    }
    let body = raw(Some(version), "Body")?.filter(|b| !b.is_empty()).ok_or_else(missing)?;
    let body = blobs::unwrap(&body, budget, grade::MAX_MESSAGE)?;
    grade::read(&body, budget).map(Some)
}

/// The Fusion composition a clip has.
fn composed(item: &Element, budget: &mut Budget) -> std::result::Result<Option<Composition>, BlobError> {
    if !filled(item, "CompositionTable") {
        return Ok(None);
    }
    let table = path(item, &["CompositionTable", "Sm2TiCompositionTable"]);
    let Some(data) = table.and_then(|t| t.find("CompositionBA")) else {
        return Err(BlobError("it is not in the project, or larger than Splice reads".into()));
    };
    // (-1: none of them.)
    let active = blobs::parse_int(text(table, "ActiveCompositionIdx").as_deref()).unwrap_or(0);
    match (raw(Some(data), ".")?.filter(|b| !b.is_empty()), usize::try_from(active)) {
        (Some(data), Ok(active)) => fusion::read(&data, active, budget).map(Some),
        _ => Ok(None),
    }
}

fn frames(item: &Element, tag: &str, default: Option<i64>) -> std::result::Result<(Option<i64>, f64), BlobError> {
    match text(Some(item), tag) {
        None => Ok((default, 0.0)),
        Some(v) => {
            let (f, frac) = blobs::parse_frames(Some(&v))?;
            Ok((Some(f), frac.unwrap_or(0.0)))
        }
    }
}

/// `timeline_index`.
pub fn timeline_index(model: &Model, timeline_id: &str) -> Result<usize> {
    model.timelines.iter().position(|t| t.id == timeline_id).ok_or_else(|| {
        Error::invalid("That timeline is no longer in this Resolve project; it may have been deleted since the project was opened.")
    })
}

fn drop_frame(tl_name: &str, start: i64, num: i64, den: i64, w: &mut Warnings) -> bool {
    let rate = fps_label(num, den);
    let (drop_hour, plain_hour) = if num == 30000 { (107892, 108000) } else { (215784, 216000) };
    if start > 0 && start % drop_hour == 0 && start % plain_hour != 0 {
        w.add(format!(
            "{tl_name}: Splice cannot read Resolve’s drop-frame setting. This {rate} fps timeline starts at {:02}:00:00;00 in drop-frame timecode, a whole hour only in drop-frame, so drop-frame is assumed. Change it in File → Sequence settings if that is wrong.",
            start / drop_hour
        ));
        return true;
    }
    let reason = if start > 0 && start % plain_hour == 0 {
        format!(" (it starts at {:02}:00:00:00 in non-drop timecode)", start / plain_hour)
    } else {
        String::new()
    };
    w.add(format!(
        "{tl_name}: Splice cannot read Resolve’s drop-frame setting; this {rate} fps timeline opens with non-drop timecode, Resolve’s default{reason}. Change it in File → Sequence settings if Resolve shows drop-frame timecode (semicolons)."
    ));
    false
}

/// What media linking found for one path (the reference's `link_media` result).
pub type LinkMedia<'f> = &'f dyn Fn(&[String]) -> Vec<Json>;

struct Transition {
    place: String,
    kind: String,
    track: i64,
    start: i64,
    duration: f64,
    style: Option<String>,
    id: Option<String>,
}

fn posix_parts(p: &str) -> Vec<String> {
    let mut parts = Vec::new();
    if p.starts_with('/') {
        parts.push("/".to_string());
    }
    parts.extend(p.split('/').filter(|s| !s.is_empty() && *s != ".").map(str::to_string));
    parts
}

fn posix_join(parts: &[String]) -> String {
    if parts.is_empty() {
        return ".".into();
    }
    if parts[0] == "/" { format!("/{}", parts[1..].join("/")) } else { parts.join("/") }
}

/// `to_splice`: Splice's project for timeline `index`.
pub fn to_splice(
    model: &mut Model,
    index: i64,
    link_media: Option<LinkMedia>,
    source_ref: Map<String, Json>,
) -> Result<Json> {
    if model.timelines.is_empty() {
        return Err(Error::invalid("This Resolve project has no timelines."));
    }
    if index < 0 || index as usize >= model.timelines.len() {
        return Err(Error::invalid("That timeline does not exist in this project."));
    }
    let timeline = model.timelines[index as usize].clone();
    let tl_name = timeline.name.clone();
    let mut w = Warnings::default();
    for p in model.problems.clone() {
        w.add(p);
    }
    let seq = timeline.sequence;
    let (mut fps_value, mut size, mut start_seconds): (Option<f64>, Option<(u32, u32)>, Option<f64>) =
        (None, None, None);
    if let Some(seq) = seq {
        for tag in ["FrameRate", "Resolution", "MediaExtents"] {
            let r = (|| -> std::result::Result<(), BlobError> {
                let Some(data) = raw(Some(seq), tag)?.filter(|d| !d.is_empty()) else { return Ok(()) };
                match tag {
                    "FrameRate" => fps_value = Some(blobs::frame_rate(&data)?),
                    "Resolution" => {
                        if data == [0u8; 16] {
                            size = Some((1920, 1080));
                            w.add(format!("{tl_name}: the timeline uses the project resolution, read as Resolve’s default 1920 × 1080."));
                        } else {
                            size = Some(blobs::resolution(&data)?);
                        }
                    }
                    _ => start_seconds = Some(blobs::extents(&data)?.0),
                }
                Ok(())
            })();
            if let Err(e) = r {
                w.add(format!("{tl_name}: a timeline setting could not be decoded ({}).", e.0));
            }
        }
    }
    let fps_value = fps_value.unwrap_or_else(|| {
        w.add(format!("{tl_name}: the frame rate is unknown; 24 fps is assumed."));
        24.0
    });
    let size = size.unwrap_or_else(|| {
        w.add(format!("{tl_name}: the resolution is unknown; 1920 × 1080 is assumed."));
        (1920, 1080)
    });
    let (num, den) = rational(fps_value);
    if num == 0 {
        return Err(Error::invalid(format!("{tl_name}: the frame rate is implausible.")));
    }
    let fps = num as f64 / den as f64;
    let mut start_frame = match start_seconds {
        Some(s) if s.is_finite() => {
            let v = model_round(s * num as f64 / den as f64);
            if v.abs() > 1e9 { None } else { Some(v as i64) }
        }
        _ => None,
    };
    if start_frame.is_none() {
        w.add(format!("{tl_name}: the start timecode is unknown; 00:00:00:00 is assumed."));
        start_frame = Some(0);
    } else if let Some(s) = start_frame.filter(|&s| s < 0) {
        w.add(format!(
            "{tl_name}: the timeline starts before 00:00:00:00 (at {}). Splice’s timecode cannot go below zero, so the timeline opens at 00:00:00:00 and every timecode reads {} later than in Resolve.",
            timecode(s, num, den),
            timecode(-s, num, den)
        ));
    }
    let start_frame = start_frame.unwrap_or(0);
    if let Some(label) = nested_label(timeline.kind).filter(|_| timeline.kind != "timeline") {
        w.add(format!("{tl_name} is a Resolve {label}; its angles or layers are opened as ordinary tracks."));
    }
    // What grades, compositions and the mixer hold is counted apart from what the project needs, so
    // that they cannot keep it from opening.
    let mut work = Budget::default();
    let mut mixer = None;
    if let Some(seq) = seq {
        let fields = match raw(Some(seq), "FieldsBlob").map_err(|e| Error::invalid(e.0))? {
            Some(d) if !d.is_empty() && blobs::is_keyed_dict(&d) => blobs::keyed_dict(&d).unwrap_or_default(),
            _ => blobs::KeyedDict::default(),
        };
        if model.work {
            mixer = fields.get("FLStudioModelBA").and_then(Kd::as_bytes).filter(|b| !b.is_empty()).map(<[u8]>::to_vec);
            if !matches!(graded(seq, &mut work), Ok(None)) {
                w.add(format!("{tl_name}: the timeline’s own Color page grade is not imported."));
            }
            if !composed(seq, &mut work).is_ok_and(|c| c.is_none_or(|c| c.nothing())) {
                w.add(format!("{tl_name}: the timeline’s own Fusion composition is not imported."));
            }
        } else if fields.get("FLStudioModelBA").is_some_and(kd_truthy) {
            w.add(format!("{tl_name}: Fairlight mixer settings, buses and track automation are not imported."));
        }
    }
    let drop = if den == 1001 && (num == 30000 || num == 60000) {
        Some(drop_frame(&tl_name, start_frame, num, den, &mut w))
    } else {
        None
    };
    let seconds = |frames: f64| frames * den as f64 / num as f64;

    let mut media_out: Vec<Map<String, Json>> = Vec::new();
    let mut media_ids: HashMap<String, String> = HashMap::new();
    let mut clips: Vec<Map<String, Json>> = Vec::new();
    let mut by_item: Vec<(String, usize)> = Vec::new();
    let mut links: Vec<(String, Vec<String>)> = Vec::new();
    let mut track_names = Map::new();
    let mut track_flags = Map::new();
    let mut track_state = Map::new();
    let mut track_mix = Map::new();
    let mut audio_labels: Vec<String> = Vec::new();
    let mut states: Vec<(&str, i64)> =
        vec![("disabled clips", 0), ("hidden tracks", 0), ("muted tracks", 0), ("locked tracks", 0)];
    let mut counts: BTreeMap<&str, usize> = [("video", 0), ("audio", 0)].into_iter().collect();
    let mut transitions: Vec<Transition> = Vec::new();

    fn media_for(
        model: &Model,
        media_out: &mut Vec<Map<String, Json>>,
        media_ids: &mut HashMap<String, String>,
        mid: Option<&str>,
        fallback: Option<String>,
        kind: &str,
        name: &str,
    ) -> String {
        let key = match mid {
            Some(m) if !m.is_empty() => m.to_string(),
            _ => format!("path:{}", fallback.clone().filter(|f| !f.is_empty()).unwrap_or_else(|| name.to_string())),
        };
        if let Some(i) = media_ids.get(&key) {
            return i.clone();
        }
        let info = mid.filter(|m| !m.is_empty()).and_then(|m| model.media_by_id(m));
        let identity = format!("m{}", media_out.len() + 1);
        media_ids.insert(key, identity.clone());
        let path = info.and_then(|i| i.path.clone()).filter(|p| !p.is_empty()).or(fallback.filter(|f| !f.is_empty()));
        let nested = info.and_then(|i| nested_label(i.kind));
        let base_name = path
            .as_deref()
            .map(super::super::premiere::read::windows_name)
            .filter(|n| !n.is_empty())
            .or_else(|| info.and_then(|i| i.name.clone()).filter(|n| !n.is_empty()))
            .or_else(|| Some(name.to_string()).filter(|n| !n.is_empty()))
            .unwrap_or_else(|| "Media".into());
        let typ = if info.map(|i| i.kind) == Some("audio") || (info.is_none() && kind == "audio") {
            "audio"
        } else {
            "video"
        };
        let mut entry = Map::new();
        entry.insert("id".into(), Json::from(identity.clone()));
        entry.insert("name".into(), Json::from(base_name));
        entry.insert("src".into(), Json::from(""));
        entry.insert("duration".into(), Json::from(0));
        entry.insert("thumb".into(), Json::from(""));
        entry.insert("type".into(), Json::from(typ));
        if let Some(i) = info {
            entry.insert("resolveMediaId".into(), Json::from(i.id.clone()));
            entry.insert(
                "bin".into(),
                Json::from(i.bin.as_ref().and_then(|b| model.bin_paths.get(b)).cloned().unwrap_or_default()),
            );
            if let (Some(f), Some(r)) = (i.frames, i.rate.filter(|r| *r != 0.0)) {
                entry.insert("duration".into(), py::num(f as f64 / r));
            } else if let Some(a) = i.audio_seconds.filter(|a| *a != 0.0) {
                entry.insert("duration".into(), py::num(a));
            }
            if i.tracks != 0 {
                entry.insert("resolveAudioTracks".into(), Json::from(i.tracks));
            }
        }
        if let (Some(label), Some(i)) = (nested, info) {
            entry.insert("nativeUnsupported".into(), Json::from(format!("Resolve {label}")));
            if let Some(n) = i.name.clone().filter(|n| !n.is_empty()) {
                entry.insert("name".into(), Json::from(n));
            }
        } else if let Some(p) = path {
            entry.insert("path".into(), Json::from(p));
            entry.insert("offline".into(), Json::Bool(true));
        } else {
            entry.insert("nativeUnsupported".into(), Json::from("Resolve media without a file path"));
        }
        media_out.push(entry);
        identity
    }

    let container = timeline.container;
    for vec in &container.children {
        if !vec.tag.ends_with("TrackVec") {
            continue;
        }
        let kind = vec.tag[..vec.tag.len() - "TrackVec".len()].to_lowercase();
        for holder in &vec.children {
            for track in &holder.children {
                if track.tag != "Sm2TiTrack" {
                    continue;
                }
                let Some(count) = counts.get_mut(kind.as_str()) else {
                    if let Some(items) = track.find("Items")
                        && !items.children.is_empty()
                    {
                        w.add(format!(
                            "{tl_name}: a {kind} track with {} items is not imported.",
                            items.children.len()
                        ));
                    }
                    continue;
                };
                *count += 1;
                let number = *count;
                let label = text(Some(track), "UserDefinedName")
                    .unwrap_or_else(|| format!("{}{number}", if kind == "video" { "Video " } else { "Audio " }));
                if kind == "audio" {
                    audio_labels.push(label.clone());
                }
                if number > MAX_TRACKS {
                    let n = track.find("Items").map(|i| i.children.len()).unwrap_or(0);
                    w.add(format!("{tl_name} · {label}: Splice edits up to {MAX_TRACKS} tracks of each kind; this track ({n} items) is not imported."));
                    continue;
                }
                let splice_track = if kind == "video" { number as i64 } else { -(number as i64) };
                let key = format!("{kind}:{splice_track}");
                track_names.insert(key.clone(), Json::from(label.clone()));
                let mut flags = blobs::parse_int(text(Some(track), "Flags").as_deref());
                if let Some(f) = flags {
                    track_flags.insert(key.clone(), Json::from(f));
                }
                if let Some(f) = flags.filter(|f| *f > 0) {
                    if f & TRACK_LOCKED != 0 {
                        state_set(&mut track_state, &key, "locked");
                        bump(&mut states, "locked tracks");
                    }
                    if f & TRACK_OFF != 0 && kind == "video" {
                        state_set(&mut track_state, &key, "hidden");
                        bump(&mut states, "hidden tracks");
                    } else if f & TRACK_OFF != 0 {
                        mix_set(&mut track_mix, splice_track, "mute", Json::Bool(true));
                        bump(&mut states, "muted tracks");
                    }
                    flags = Some(f & !(TRACK_LOCKED | TRACK_OFF));
                    if model.work && kind == "audio" && f & TRACK_SOLO != 0 {
                        mix_set(&mut track_mix, splice_track, "solo", Json::Bool(true));
                        flags = flags.map(|f| f & !TRACK_SOLO);
                    }
                }
                if let Some(f) = flags.filter(|f| *f != 0) {
                    w.add(format!("{tl_name} · {label}: the track carries other Resolve track flags ({f}) that Splice does not interpret."));
                }
                let Some(items) = track.find("Items") else { continue };
                for item_holder in &items.children {
                    for item in &item_holder.children {
                        // _item
                        let tag = item.tag.as_str();
                        let name = text(Some(item), "Name").unwrap_or_default();
                        let pos =
                            frames(item, "Start", None).and_then(|s| frames(item, "Duration", None).map(|d| (s, d)));
                        let ((start, start_fraction), (duration, duration_fraction)) = match pos {
                            Ok(v) => v,
                            Err(e) => {
                                w.add(format!(
                                    "{tl_name} · {label}: an item with an unreadable position is not imported ({}).",
                                    e.0
                                ));
                                continue;
                            }
                        };
                        let (Some(start), Some(duration)) = (start, duration) else {
                            w.add(format!("{tl_name} · {label}: an item without a position is not imported."));
                            continue;
                        };
                        let place = format!(
                            "{tl_name} · {label} · {} at {}",
                            if name.is_empty() { "Clip" } else { &name },
                            timecode(start, num, den)
                        );
                        if tag == "Sm2TiTransition" {
                            transitions.push(Transition {
                                place,
                                kind: kind.clone(),
                                track: splice_track,
                                start: start.saturating_sub(start_frame),
                                duration: duration as f64 + duration_fraction,
                                style: text(Some(item), "PrettyType").or(Some(name.clone()).filter(|n| !n.is_empty())),
                                id: item.get("DbId").map(str::to_string),
                            });
                            continue;
                        }
                        let relative = start.saturating_sub(start_frame);
                        if relative < 0 {
                            w.add(format!("{place}: the clip starts before the timeline start and is not imported."));
                            continue;
                        }
                        if duration <= 0 && duration_fraction <= 0.0 {
                            w.add(format!("{place}: a clip without duration is not imported."));
                            continue;
                        }
                        let (source_in, in_fraction) = match frames(item, "In", Some(0)) {
                            Ok((v, f)) => (v.unwrap_or(0), f),
                            Err(_) => {
                                w.add(format!("{place}: the source in point could not be read; the clip starts at its first frame."));
                                (0, 0.0)
                            }
                        };
                        let media_ref = text(Some(item), "MediaRef");
                        let info_kind = media_ref.as_deref().and_then(|m| model.media_by_id(m)).map(|i| i.kind);
                        let has_info = info_kind.is_some();
                        let mut clip = Map::new();
                        clip.insert("id".into(), Json::from(format!("c{}", clips.len() + 1)));
                        clip.insert("type".into(), Json::from(kind.clone()));
                        clip.insert("track".into(), Json::from(splice_track));
                        clip.insert("start".into(), py::num(seconds(relative as f64 + start_fraction)));
                        clip.insert("duration".into(), py::num(seconds(duration as f64 + duration_fraction)));
                        clip.insert("in".into(), py::num(seconds(source_in as f64 + in_fraction).max(0.0)));
                        clip.insert("speed".into(), Json::from(1));
                        clip.insert("reverse".into(), Json::Bool(false));
                        clip.insert("title".into(), Json::from(name.clone()));
                        clip.insert("color".into(), json!({}));
                        clip.insert("volume".into(), Json::from(100));
                        clip.insert("transition".into(), Json::from("none"));
                        clip.insert("resolveItemId".into(), item.get("DbId").map(Json::from).unwrap_or(Json::Null));
                        clip.insert("resolveFrames".into(), json!([relative, duration, source_in]));
                        clip.insert("_where".into(), Json::from(place.clone()));
                        if kind == "video" {
                            clip.insert("embeddedAudio".into(), Json::Bool(false));
                        }
                        let mut cflags = blobs::parse_int(text(Some(item), "Flags").as_deref());
                        if let Some(f) = cflags {
                            clip.insert("resolveFlags".into(), Json::from(f));
                        }
                        let mut disabled = false;
                        if let Some(f) = cflags.filter(|f| *f > 0 && tag == "Sm2TiVideoClip") {
                            disabled = f & CLIP_OFF != 0;
                            cflags = Some(f & !CLIP_OFF);
                        }
                        if let Some(f) = cflags.filter(|f| *f != 0) {
                            let what =
                                if tag == "Sm2TiVideoClip" { "other Resolve clip flags" } else { "Resolve clip flags" };
                            w.add(format!(
                                "{place}: the clip carries {what} ({f}) that Splice does not interpret{}.",
                                if tag == "Sm2TiVideoClip" {
                                    ""
                                } else {
                                    " (it may be disabled in Resolve; it opens enabled)"
                                }
                            ));
                        }
                        let pretty = text(Some(item), "PrettyType");
                        let composition = if model.work { composed(item, &mut work) } else { Ok(None) };
                        let title = match &composition {
                            Ok(Some(c)) if tag == "Sm2TiVideoClip" && pretty.as_deref() == Some("Fusion Title") => {
                                c.title(size)
                            }
                            _ => None,
                        };
                        let is_title = title.is_some();
                        if let Some((words, style)) = title {
                            clip.insert("type".into(), Json::from("title"));
                            clip.insert("mediaId".into(), Json::Null);
                            clip.insert("title".into(), Json::from(words));
                            clip.insert("titleStyle".into(), Json::Object(style));
                            w.add(format!(
                                "{place}: the Fusion title opens as a Splice title: its text, with a font, size, place and color close to its own. Its animation and other Fusion tools are not shown."
                            ));
                        } else if tag == "Sm2TiGenerator"
                            || (tag == "Sm2TiVideoClip" && pretty.as_deref() == Some("Fusion Title"))
                        {
                            let what = if pretty.as_deref() == Some("Fusion Title") {
                                "Fusion title".to_string()
                            } else {
                                format!("generator ({})", pretty.clone().unwrap_or_else(|| "unknown".into()))
                            };
                            let identity = media_for(
                                model,
                                &mut media_out,
                                &mut media_ids,
                                None,
                                None,
                                &kind,
                                &format!("Resolve {what}"),
                            );
                            clip.insert("mediaId".into(), Json::from(identity));
                            clip.insert("nativeUnsupported".into(), Json::from(format!("Resolve {what}")));
                            w.add(format!(
                                "{place}: the Resolve {what} is not imported (a placeholder keeps its place)."
                            ));
                        } else if tag == "Sm2TiVideoClip" || tag == "Sm2TiAudioClip" {
                            let file = text(Some(item), "MediaFilePath");
                            let mid = if has_info { media_ref.as_deref() } else { None };
                            let identity =
                                media_for(model, &mut media_out, &mut media_ids, mid, file.clone(), &kind, &name);
                            clip.insert("mediaId".into(), Json::from(identity));
                            if let Some(label) = info_kind.and_then(nested_label) {
                                clip.insert("nativeUnsupported".into(), Json::from(format!("Resolve {label}")));
                                w.add(format!("{place}: the {label} is not imported (a placeholder keeps its place)."));
                            } else if media_ref.is_some() && !has_info && file.is_none() {
                                clip.insert(
                                    "nativeUnsupported".into(),
                                    Json::from("Resolve media not in this project"),
                                );
                                w.add(format!("{place}: its media is not in this project."));
                            }
                            let ti = blobs::parse_int(text(Some(item), "MediaTrackIdx").as_deref());
                            if let Some(ti) = ti.filter(|t| kind == "audio" && *t > 0) {
                                clip.insert("audioStream".into(), Json::from(ti));
                            }
                        } else {
                            w.add(format!("{place}: a Resolve {tag} item is not imported."));
                            continue;
                        }
                        // Speed and reverse.
                        match raw(Some(item), "MediaTimemapBA") {
                            Ok(Some(tm)) if !tm.is_empty() => match blobs::timemap(&tm) {
                                Ok(blobs::Timemap::Retimed(speed, kd)) => {
                                    let mut points: Option<Vec<blobs::KeyedDict>> = None;
                                    if let Some(keys) = kd.get("KeyframesBA").and_then(Kd::as_bytes) {
                                        let parsed = blobs::keyed_dict(keys).and_then(|d| {
                                            d.values()
                                                .filter_map(Kd::as_bytes)
                                                .map(blobs::keyed_dict)
                                                .collect::<std::result::Result<Vec<_>, _>>()
                                        });
                                        points = parsed.ok();
                                    }
                                    let mut ratio = None;
                                    if let Some(p) = points.filter(|p| p.len() == 2) {
                                        let xkey = |d: &blobs::KeyedDict| kd_num(d.get("X")).unwrap_or(0.0);
                                        let mut ordered = p.clone();
                                        ordered.sort_by(|a, b| {
                                            xkey(a).partial_cmp(&xkey(b)).unwrap_or(std::cmp::Ordering::Equal)
                                        });
                                        let dx = kd_sub(ordered[1].get("X"), ordered[0].get("X"));
                                        let dy = kd_sub(ordered[1].get("Y"), ordered[0].get("Y"));
                                        if let (Some((dx, true)), Some((dy, true))) = (dx, dy)
                                            && dx > 0.0
                                            && (dy / dx).is_finite()
                                        {
                                            ratio = Some(dy / dx);
                                        }
                                    }
                                    if ratio.is_none() {
                                        ratio = speed;
                                        w.add(format!(
                                            "{place}: its speed curve is imported as a constant average speed."
                                        ));
                                    }
                                    match ratio {
                                        Some(r) if r.abs() >= 1e-6 => {
                                            let s = py::round(r.abs().clamp(0.1, 16.0), 6);
                                            clip.insert("speed".into(), py::num(s));
                                            clip.insert("reverse".into(), Json::Bool(r < 0.0));
                                            if !(0.1..=16.0).contains(&r.abs()) {
                                                w.add(format!("{place}: its speed is outside the 10–1600% Splice plays and is clamped."));
                                            }
                                            w.add(format!(
                                                "{place}: its speed ({} %{}) is approximate: it is read from Resolve’s retime curve, which has not been measured against Resolve’s own speed setting.",
                                                py::fmt_g(s * 100.0),
                                                if r < 0.0 { ", reversed" } else { "" }
                                            ));
                                        }
                                        _ => w.add(format!("{place}: its freeze frame is not imported.")),
                                    }
                                }
                                Ok(blobs::Timemap::Identity) => {}
                                Err(e) => w.add(format!(
                                    "{place}: its speed could not be decoded ({}); it plays at 100%.",
                                    e.0
                                )),
                            },
                            Ok(_) => {}
                            Err(e) => return Err(Error::invalid(e.0)),
                        }
                        match raw(Some(item), "EffectFiltersBA") {
                            Ok(Some(fx)) if !fx.is_empty() && !py::truthy(clip.get("nativeUnsupported")) => {
                                apply_effects(model, &fx, &place, &mut w, &mut clip, kind == "video");
                            }
                            Err(e) => return Err(Error::invalid(e.0)),
                            _ => {}
                        }
                        if !model.work {
                            if filled(item, "pLmVerTable") {
                                w.add(format!("{place}: its Color page grade (nodes and versions) is not imported."));
                            }
                            if filled(item, "CompositionTable") {
                                w.add(format!("{place}: its Fusion composition is not imported."));
                            }
                        }
                        match if model.work { graded(item, &mut work) } else { Ok(None) } {
                            Ok(Some(shown)) => {
                                clip.insert("color".into(), Json::Object(shown.color));
                                if let Some(lut) = shown.lut {
                                    clip.insert("resolveLut".into(), Json::from(lut));
                                }
                                if shown.approximate {
                                    w.add(format!("{place}: its Color page grade opens as Splice’s own color settings, which are close to it, not exact."));
                                }
                                for what in shown.left_out {
                                    w.add(format!("{place}: {what}"));
                                }
                            }
                            Ok(None) => {}
                            Err(e) => w.add(format!("{place}: its Color page grade could not be read ({}).", e.0)),
                        }
                        match composition {
                            // (Said above, or changes nothing.)
                            Ok(_) if is_title || pretty.as_deref() == Some("Fusion Title") => {}
                            Ok(Some(c)) if !c.nothing() => {
                                w.add(format!("{place}: its Fusion composition is not shown ({}).", c.describe()));
                            }
                            Ok(_) => {}
                            Err(e) => {
                                w.add(format!(
                                    "{place}: its Fusion composition is not shown and could not be read ({}).",
                                    e.0
                                ));
                            }
                        }
                        if clip_fx(model, item)? {
                            w.add(format!("{place}: its Fairlight clip effects are not imported."));
                        }
                        if disabled {
                            clip.insert("enabled".into(), Json::Bool(false));
                            bump(&mut states, "disabled clips");
                            if !model.native {
                                let before = clip.get("opacity").and_then(Json::as_f64).unwrap_or(100.0);
                                clip.insert("opacity".into(), Json::from(0));
                                w.add(format!(
                                "{place}: the clip is disabled in Resolve. It opens marked disabled (exports leave it out or mark it off) and transparent, as Splice has no disabled switch yet; set its opacity back to {} % to show it.",
                                py::fmt_g(before)
                            ));
                            }
                        }
                        let partners = item_links(model, item)?;
                        let rid = item.get("DbId").filter(|r| !r.is_empty()).map(str::to_string);
                        if let Some(rid) = &rid
                            && !partners.is_empty()
                        {
                            match links.iter_mut().find(|(k, _)| k == rid) {
                                Some(slot) => slot.1 = partners,
                                None => links.push((rid.clone(), partners)),
                            }
                        }
                        clips.push(clip);
                        if let Some(rid) = rid {
                            let at = clips.len() - 1;
                            match by_item.iter_mut().find(|(k, _)| *k == rid) {
                                Some(slot) => slot.1 = at,
                                None => by_item.push((rid, at)),
                            }
                        }
                    }
                }
            }
        }
    }

    let mut master_fx = Map::new();
    if let Some(data) = mixer {
        let read = blobs::qcompressed(&data, &mut work, fairlight::MAX_MODEL)
            .and_then(|m| fairlight::read(&m, audio_labels.len()));
        match read {
            Ok(mixer) => {
                for (i, mix) in mixer.tracks.into_iter().enumerate().take(MAX_TRACKS) {
                    for (key, value) in mix {
                        mix_set(&mut track_mix, -(i as i64 + 1), &key, value);
                    }
                }
                master_fx = mixer.master;
                for (track, what) in mixer.notes {
                    match track.and_then(|t| audio_labels.get(t)) {
                        Some(label) => w.add(format!("{tl_name} · {label}: {what}")),
                        None => w.add(format!("{tl_name}: {what}")),
                    }
                }
                w.add(format!("{tl_name}: Splice cannot tell whether the Fairlight mixer has automation. If it has, it is not imported."));
            }
            Err(e) => w.add(format!(
                "{tl_name}: the Fairlight mixer could not be read ({}). Its settings, buses and automation are not imported.",
                e.0
            )),
        }
    }

    // Link groups.
    let mut parent: HashMap<String, String> = HashMap::new();
    fn root(parent: &mut HashMap<String, String>, x: &str) -> String {
        let mut x = x.to_string();
        let mut guard = 0;
        while let Some(p) = parent.get(&x).cloned() {
            if p == x || guard > 100_000 {
                break;
            }
            x = p;
            guard += 1;
        }
        x
    }
    let has_item = |id: &str, by_item: &Vec<(String, usize)>| by_item.iter().any(|(k, _)| k == id);
    for (item_id, partners) in &links {
        for partner in partners {
            if has_item(partner, &by_item) && has_item(item_id, &by_item) {
                let rp = root(&mut parent, partner);
                let ri = root(&mut parent, item_id);
                if ri != rp {
                    parent.insert(ri, rp);
                }
            }
        }
    }
    let mut groups: Vec<(String, Vec<usize>)> = Vec::new();
    for (item_id, at) in &by_item {
        let r = root(&mut parent, item_id);
        match groups.iter_mut().find(|(k, _)| *k == r) {
            Some(g) => g.1.push(*at),
            None => groups.push((r, vec![*at])),
        }
    }
    let mut members: Vec<Vec<usize>> = groups.into_iter().map(|(_, m)| m).collect();
    members.sort_by(|a, b| clips[a[0]]["id"].as_str().cmp(&clips[b[0]]["id"].as_str()));
    for (n, m) in members.iter().enumerate() {
        if m.len() > 1 {
            for &c in m {
                clips[c].insert("linkGroup".into(), Json::from(format!("resolve-link-{}", n + 1)));
            }
        }
    }

    for t in &transitions {
        transition(t, &mut clips, &seconds, &mut w);
    }

    let mut markers = Vec::new();
    let seq_id = seq.and_then(|s| s.get("DbId")).unwrap_or("").to_string();
    for marker in model.markers.get(&seq_id).cloned().unwrap_or_default() {
        let time = seconds(marker.frame as f64);
        if time < 0.0 {
            w.add(format!(
                "{tl_name}: the marker “{}” lies before the timeline start and is not imported.",
                marker.name
            ));
            continue;
        }
        let name = if !marker.name.is_empty() {
            marker.name.clone()
        } else if !marker.note.is_empty() {
            marker.note.clone()
        } else {
            "Marker".into()
        };
        markers.push(json!({"id": format!("marker-{}", markers.len() + 1), "name": name, "time": time, "color": marker.color, "note": marker.note,
            "duration": match marker.duration { Some(d) if d != 0 => py::num(seconds(d as f64)), _ => Json::from(0) }}));
    }
    if !markers.is_empty() {
        w.add(format!(
            "{tl_name}: timeline markers are placed as frames from the timeline start, as Resolve 19 stores them; this is not yet confirmed for projects saved by later versions of Resolve."
        ));
    }
    for clip in &clips {
        let Some(rid) = clip.get("resolveItemId").and_then(Json::as_str) else { continue };
        let n = model.markers.get(rid).map(Vec::len).unwrap_or(0);
        if n > 0 {
            w.add(format!(
                "{}: {n} clip marker(s) are not imported. Where Resolve places a clip marker is not settled: Resolve 19 stores it as a frame of the source media, and the one Resolve 21 sample stores a value that fits two readings (twice the frame the scripting API reports, or that frame plus the marker's duration), so it is unresolved.",
                clip["_where"].as_str().unwrap_or("")
            ));
        }
    }
    for clip in clips.iter_mut() {
        clip.remove("_where");
    }

    // Media pool entries some timeline uses.
    let mut unused = 0;
    let pool: Vec<(String, &'static str, Option<String>, bool)> = model
        .media
        .iter()
        .map(|e| (e.id.clone(), e.kind, e.name.clone(), e.path.as_ref().is_some_and(|p| !p.is_empty())))
        .collect();
    for (id, kind, name, has_path) in pool {
        if ["video", "audio", "still"].contains(&kind) && !media_ids.contains_key(&id) && has_path {
            if model.used_media.contains(&id) {
                media_for(model, &mut media_out, &mut media_ids, Some(&id), None, kind, name.as_deref().unwrap_or(""));
            } else {
                unused += 1;
            }
        }
    }
    if unused > 0 {
        w.add(format!("{unused} media pool file(s) that no timeline of this project uses are not imported."));
    }

    let pending: Vec<usize> = media_out
        .iter()
        .enumerate()
        .filter(|(_, m)| m.get("path").and_then(Json::as_str).is_some_and(|p| !p.is_empty()))
        .map(|(i, _)| i)
        .collect();
    let paths: Vec<String> = pending.iter().map(|&i| media_out[i]["path"].as_str().unwrap_or("").to_string()).collect();
    let found: Vec<Json> = match link_media {
        Some(f) if !pending.is_empty() => f(&paths),
        _ => vec![],
    };
    let expected = if link_media.is_some() { pending.len() } else { 0 };
    if found.len() != expected {
        return Err(Error::invalid("Linking the project’s media gave an unexpected result."));
    }
    let mut offline: Vec<(&str, usize)> = vec![("missing", 0), ("not-media", 0), ("unchecked", 0), ("refused", 0)];
    let mut reasons: HashMap<String, String> = HashMap::new();
    for (&i, result) in pending.iter().zip(found.iter()) {
        if let Some(src) = result.get("src").filter(|s| py::truthy(Some(s))) {
            let entry = &mut media_out[i];
            entry.insert("src".into(), src.clone());
            entry.insert("offline".into(), Json::Bool(false));
            entry.insert("linked".into(), Json::Bool(true));
            entry.insert("sourcePath".into(), result.get("sourcePath").cloned().unwrap_or(Json::Null));
            entry.insert("sourceFingerprint".into(), result.get("fingerprint").cloned().unwrap_or(Json::Null));
            continue;
        }
        let reason = result
            .get("offline")
            .and_then(Json::as_str)
            .filter(|r| offline.iter().any(|(k, _)| k == r))
            .unwrap_or("missing")
            .to_string();
        if let Some(slot) = offline.iter_mut().find(|(k, _)| *k == reason) {
            slot.1 += 1;
        }
        if let Some(m) = result.get("message").and_then(Json::as_str) {
            reasons.entry(reason).or_insert_with(|| m.chars().take(300).collect());
        }
    }
    let get = |k: &str| offline.iter().find(|(x, _)| *x == k).map(|(_, v)| *v).unwrap_or(0);
    let relink = "Relink them without copying with File → Link media in place → Relink offline from folder; Windows and Mac paths are matched by folder and file name.";
    if !pending.is_empty() && link_media.is_none() {
        w.add(format!(
            "{} media file(s) are offline: Splice did not look for them on this computer. {relink}",
            pending.len()
        ));
    }
    if get("missing") > 0 {
        w.add(format!("{} media file(s) are offline on this computer: nothing is at the path the project names (it may be on another computer or have moved). {relink}", get("missing")));
    }
    if get("not-media") > 0 {
        w.add(format!(
            "{} file(s) the project names were found on this computer but are not media Splice can play (not a media file, or FFmpeg cannot decode it); they stay offline.",
            get("not-media")
        ));
    }
    if get("unchecked") > 0 {
        w.add(format!(
            "{} media file(s) were not looked for ({}); they stay offline. {relink}",
            get("unchecked"),
            reasons.get("unchecked").cloned().unwrap_or_else(|| "time ran out".into())
        ));
    }
    if get("refused") > 0 {
        w.add(format!(
            "{} media file(s) could not be linked ({}); they stay offline.",
            get("refused"),
            reasons.get("refused").cloned().unwrap_or_else(|| "refused".into())
        ));
    }
    let linked: Vec<&Map<String, Json>> = media_out.iter().filter(|m| py::truthy(m.get("linked"))).collect();
    let mut summary: Vec<Json> = Vec::new();
    if states.iter().any(|(_, n)| *n != 0) {
        let parts: Vec<String> = states
            .iter()
            .filter(|(_, n)| *n != 0)
            .map(|(what, n)| if *n != 1 { format!("{n} {what}") } else { format!("1 {}", &what[..what.len() - 1]) })
            .collect();
        summary.push(Json::from(format!("From Resolve: {}.", parts.join(", "))));
    }
    if !linked.is_empty() {
        let mut folders: Vec<String> = Vec::new();
        for m in &linked {
            let p = m
                .get("sourcePath")
                .and_then(Json::as_str)
                .filter(|s| !s.is_empty())
                .or_else(|| m.get("path").and_then(Json::as_str))
                .unwrap_or("");
            let mut parts = posix_parts(p);
            parts.pop();
            let top = if parts.is_empty() { ".".to_string() } else { posix_join(&parts[..parts.len().min(3)]) };
            if !folders.contains(&top) {
                folders.push(top);
            }
        }
        let shown: Vec<String> = folders.iter().take(MAX_SUMMARY_FOLDERS).cloned().collect();
        let more = if folders.len() > shown.len() {
            format!(" and {} more folder(s)", folders.len() - shown.len())
        } else {
            String::new()
        };
        summary.push(Json::from(format!(
            "{} local file(s) linked in place from {}{more}.",
            linked.len(),
            shown.join(", ")
        )));
    }
    let linked_count = linked.len();
    let duration = clips
        .iter()
        .map(|c| c["start"].as_f64().unwrap_or(0.0) + c["duration"].as_f64().unwrap_or(0.0))
        .fold(None, |a: Option<f64>, b| Some(a.map_or(b, |a| a.max(b))));
    let nominal = (py::round(num as f64 / den as f64, 0) as i64).max(1);
    let mut source = source_ref;
    source.insert("kind".into(), Json::from(model.source.kind));
    source.insert("sha256".into(), Json::from(model.source.sha256.clone()));
    source.insert("project".into(), Json::from(model.name.clone()));
    source.insert("timelineId".into(), Json::from(timeline.id.clone()));
    let mut project = Map::new();
    project.insert("name".into(), Json::from(tl_name.clone()));
    project.insert("width".into(), Json::from(size.0));
    project.insert("height".into(), Json::from(size.1));
    project.insert("fps".into(), py::num(fps));
    project.insert("frameRate".into(), Json::from(format!("{num}/{den}")));
    project.insert("startFrame".into(), Json::from(start_frame));
    project.insert("startTimecode".into(), Json::from(start_frame.max(0) % (24 * 3600 * nominal)));
    project.insert("media".into(), Json::Array(media_out.into_iter().map(Json::Object).collect()));
    project.insert("clips".into(), Json::Array(clips.into_iter().map(Json::Object).collect()));
    project.insert("captions".into(), json!([]));
    project.insert("markers".into(), Json::Array(markers));
    project.insert("trackState".into(), Json::Object(track_state));
    project.insert(
        "trackCounts".into(),
        json!({"video": counts["video"].clamp(1, MAX_TRACKS), "audio": counts["audio"].clamp(1, MAX_TRACKS)}),
    );
    project.insert("trackNames".into(), Json::Object(track_names));
    project.insert("compatibilityWarnings".into(), Json::Array(w.result().into_iter().map(Json::from).collect()));
    project.insert("compatibilityDetails".into(), Json::Object(w.details()));
    project.insert("duration".into(), duration.map(py::num).unwrap_or(Json::from(0)));
    project.insert("resolveTimelines".into(), Json::Array(model.labels().into_iter().map(Json::from).collect()));
    project.insert(
        "resolveTimelineIds".into(),
        Json::Array(model.timelines.iter().map(|t| Json::from(t.id.clone())).collect()),
    );
    project.insert("resolveTimeline".into(), Json::from(index));
    project.insert("resolveTrackFlags".into(), Json::Object(track_flags));
    project.insert("resolveSource".into(), Json::Object(source));
    if !track_mix.is_empty() {
        project.insert("trackMix".into(), Json::Object(track_mix));
    }
    if !master_fx.is_empty() {
        project.insert("masterFx".into(), Json::Object(master_fx));
    }
    if let Some(d) = drop {
        project.insert("dropFrame".into(), Json::Bool(d));
    }
    if let Some(Json::Object(s)) = project.get_mut("resolveSource") {
        if model.work {
            s.insert(WORK.into(), Json::from(1));
        }
        s.insert("linkedMedia".into(), Json::from(linked_count));
        s.insert("summary".into(), Json::Array(summary));
    }
    Ok(Json::Object(project))
}

fn model_round(x: f64) -> f64 {
    super::super::premiere::model::round_half_even(x)
}

fn kd_truthy(v: &Kd) -> bool {
    match v {
        Kd::Str(s) => s.as_ref().is_some_and(|s| !s.is_empty()),
        Kd::Bytes(b) => b.as_ref().is_some_and(|b| !b.is_empty()),
        Kd::Bool(b) => *b,
        Kd::Int(i) => *i != 0,
        Kd::UInt(u) => *u != 0,
        Kd::Double(d) => *d != 0.0,
        Kd::Char(_) | Kd::Date(_) => true,
        Kd::Map(m) => !m.is_empty(),
        Kd::List(l) => !l.is_empty(),
        Kd::StrList(l) => !l.is_empty(),
    }
}

fn kd_num(v: Option<&Kd>) -> Option<f64> {
    match v {
        Some(Kd::Double(d)) => Some(*d),
        Some(k) => k.as_int().map(|i| i as f64),
        None => Some(0.0),
    }
}

/// `b - a` with Python types: `(value, is_float)`.
fn kd_sub(b: Option<&Kd>, a: Option<&Kd>) -> Option<(f64, bool)> {
    let fa = matches!(a, Some(Kd::Double(_)));
    let fb = matches!(b, Some(Kd::Double(_)));
    Some((kd_num(b)? - kd_num(a)?, fa || fb))
}

fn state_set(state: &mut Map<String, Json>, key: &str, what: &str) {
    let e = state.entry(key.to_string()).or_insert_with(|| json!({}));
    if let Json::Object(m) = e {
        m.insert(what.into(), Json::Bool(true));
    }
}

fn mix_set(mix: &mut Map<String, Json>, track: i64, key: &str, value: Json) {
    if let Some(m) = mix.entry(track.to_string()).or_insert_with(|| json!({})).as_object_mut() {
        m.insert(key.into(), value);
    }
}

fn bump(states: &mut [(&str, i64)], what: &str) {
    if let Some(s) = states.iter_mut().find(|(k, _)| *k == what) {
        s.1 += 1;
    }
}

fn transition(t: &Transition, clips: &mut [Map<String, Json>], seconds: &dyn Fn(f64) -> f64, w: &mut Warnings) {
    let style = t.style.clone().unwrap_or_else(|| "transition".into());
    let frames_of = |c: &Map<String, Json>, i: usize| c["resolveFrames"][i].as_i64().unwrap_or(0);
    let same: Vec<usize> = (0..clips.len())
        .filter(|&i| {
            let kind = clips[i]["type"].as_str();
            // (A title is on a video track.)
            clips[i]["track"].as_i64() == Some(t.track)
                && if t.kind == "audio" { kind == Some("audio") } else { kind != Some("audio") }
        })
        .collect();
    let mut sorted = same.clone();
    sorted.sort_by_key(|&i| frames_of(&clips[i], 0));
    let (start, length) = (t.start, t.duration);
    let incoming = sorted.into_iter().find(|&i| {
        let f = frames_of(&clips[i], 0) as f64;
        start as f64 <= f && f <= start as f64 + length
    });
    let (mapped, matched) = if t.kind == "video" && style == "Cross Dissolve" {
        ("dissolve", None)
    } else if t.kind == "audio" && audio_fade(&style).is_some() {
        ("dissolve", audio_fade(&style))
    } else {
        w.add(format!("{}: the {style} transition is not imported; the edit is a cut.", t.place));
        return;
    };
    let Some(incoming) = incoming else {
        w.add(format!("{}: a {style} at the end of a clip (fade out) is not imported.", t.place));
        return;
    };
    let cut = frames_of(&clips[incoming], 0);
    let outgoing =
        same.iter().any(|&i| i != incoming && frames_of(&clips[i], 0).saturating_add(frames_of(&clips[i], 1)) == cut);
    let c = &mut clips[incoming];
    c.insert("transitionDuration".into(), py::num(seconds(length)));
    c.insert("transitionBefore".into(), py::num(seconds(cut.saturating_sub(start) as f64)));
    if !outgoing {
        if t.kind == "video" && cut == start {
            c.insert("transition".into(), Json::from("fade"));
            c.insert("transitionBefore".into(), Json::from(0));
            c.insert("resolveTransitionId".into(), t.id.clone().map(Json::from).unwrap_or(Json::Null));
            return;
        }
        w.add(format!("{}: a {style} without a clip on one side is not imported.", t.place));
        c.remove("transitionDuration");
        c.remove("transitionBefore");
        return;
    }
    c.insert("transition".into(), Json::from(mapped));
    if let Some(m) = matched {
        c.insert("transitionMatchName".into(), Json::from(m));
    }
    c.insert("resolveTransitionId".into(), t.id.clone().map(Json::from).unwrap_or(Json::Null));
}
