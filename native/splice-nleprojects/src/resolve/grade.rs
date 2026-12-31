//! Color page grades: what a version's `Body` holds, and what of it Splice's own colour settings
//! show.
//!
//! A body is a message (plain or zstd) with a graph of nodes. A node has correctors (the primaries,
//! a key, windows, noise reduction, ...), each a list of numbered parameters; what is not listed is
//! at its default. The first node that does something becomes the clip's own colour settings, those
//! after it its secondary corrections, in the graph's order.
//!
//! The parameters' numbers and units were worked out by davinci-resolve-mcp, and the formula of
//! Resolve's lift, gamma, gain and offset by dctlbank (both MIT; see NOTICE). For contrast, white
//! balance, highlights, shadows and colour boost there is none: they are close, not exact
//! ([`Shown::approximate`]). Whatever Splice cannot show is named in [`Shown::left_out`]. The
//! Resolve project keeps all of it: a save never writes over a grade.

use std::collections::{BTreeMap, HashMap};

use serde_json::{Map, Value as Json, json};
use splice_model::{grade as model, secondary};

use super::blobs::{self, BResult, BlobError, Budget, Pb};

/// What a grade is in Splice.
#[derive(Debug, Default, PartialEq)]
pub struct Shown {
    /// The clip's `color`.
    pub color: Map<String, Json>,
    /// The LUT the grade ends in, as Resolve names it: below its LUT folder.
    pub lut: Option<String>,
    /// A control without a published formula is in use.
    pub approximate: bool,
    /// What is not shown, each a sentence that goes on from the clip's name.
    pub left_out: Vec<String>,
}

const PRIMARY: u64 = 1;
const NOISE_REDUCTION: u64 = 15;
const OLD_CURVES: u64 = 18;
/// Parameters that only say a node has the tool (an identity matrix): Resolve writes them into
/// nodes that never used it.
const MARKERS: [u64; 6] = [0x8830_0031, 0x8870_001e, 0x8850_0010, 0x88b0_0012, 0x88d0_0014, 0x88f0_000d];

const HUE: u64 = 0x0600_0004;
const SATURATION: u64 = 0x0600_0005;
/// The wheels' red, green and blue, then what moves the luma.
const LIFT: [u64; 4] = [0x0600_0018, 0x0600_0019, 0x0600_001a, 0x0600_001b];
const GAIN: [u64; 4] = [0x0600_001d, 0x0600_001e, 0x0600_001f, 0x0600_0020];
const GAMMA: [u64; 4] = [0x0600_0022, 0x0600_0023, 0x0600_0024, 0x0600_0025];
const OFFSET: [u64; 3] = [0x0600_007d, 0x0600_007e, 0x0600_007f];
const LUMA_MIX: u64 = 0x8600_000b;
const LUT: u64 = 0x8600_00a1;
const RGB_MIXER: std::ops::RangeInclusive<u64> = 0x8600_00a7..=0x8600_00af;
const PIVOT: u64 = 0x8600_00c0;
const CONTRAST: u64 = 0x8600_00c1;
const LOG_WHEELS: std::ops::RangeInclusive<u64> = 0x8600_00c2..=0x8600_00ca;
const HIGHLIGHTS: u64 = 0x8600_0110;
const SHADOWS: u64 = 0x8600_0111;
const BOOST: u64 = 0x8600_0112;
const MIDTONE_DETAIL: u64 = 0x8600_0113;
const TEMPERATURE: u64 = 0x8600_0115;
const TINT: u64 = 0x8600_0116;
const HDR: std::ops::RangeInclusive<u64> = 0x8600_0303..=0x8600_0309;
const HDR_ZONES: u64 = 0x8600_0305;
const HUE_HUE: u64 = 0x8600_0400;
const HUE_SAT: u64 = 0x8600_0401;
const HUE_LUMA: u64 = 0x8600_0402;
const LUMA_SAT: u64 = 0x8600_0403;
const SAT_SAT: u64 = 0x8600_0404;
const SAT_LUMA: u64 = 0x8600_0405;
/// The custom curves' red, green, blue, then luma.
const CURVES: [u64; 4] = [0x8600_0506, 0x8600_0507, 0x8600_0508, 0x8600_0509];
/// A node's effect: the parameter with its plug-in's name.
const PLUGIN: u64 = 0xc000_0049;

/// Resolve's pivot where a grade has none of its own.
const DEFAULT_PIVOT: f64 = 0.435;
/// How far one unit of the offset wheel moves the picture.
const OFFSET_SCALE: f64 = 0.183_28;
/// How much each channel counts for the luma.
const LUMA: [f64; 3] = [0.2126, 0.7152, 0.0722];
/// The most points a curve is read from.
const MAX_CURVE_POINTS: usize = 1000;
/// The largest message read: a grade is some kilobytes, with tracked windows more.
pub const MAX_MESSAGE: usize = 8 * 1024 * 1024;
/// The most nodes read.
const MAX_NODES: usize = 100;
/// What reading a node counts for in the budget, as its curves take time and no room.
const NODE_COST: usize = 2048;

#[derive(Debug, Clone, PartialEq)]
enum Param {
    Number(f64),
    Whole,
    Text(String),
    /// Points in the curve's own units.
    Curve(Vec<[f64; 2]>),
    Bytes(Vec<u8>),
}

#[derive(Debug, Default)]
struct Node {
    label: String,
    off: bool,
    animated: bool,
    /// A key, mask or window limits it to a part of the picture.
    limited: bool,
    noise_reduction: bool,
    old_curves: bool,
    plugins: Vec<String>,
    primary: BTreeMap<u64, Param>,
}

impl Node {
    fn number(&self, id: u64, default: f64) -> f64 {
        match self.primary.get(&id) {
            Some(Param::Number(v)) => *v,
            _ => default,
        }
    }

    fn differs(&self, id: u64, default: f64) -> bool {
        (self.number(id, default) - default).abs() > 1e-4
    }
}

fn messages(fields: &[blobs::Field], number: u64) -> BResult<Vec<Vec<blobs::Field>>> {
    blobs::pb_all(fields, number, Some(2)).into_iter().filter_map(Pb::bytes).map(blobs::protobuf).collect()
}

fn param(value: &[u8]) -> BResult<Param> {
    let fields = blobs::protobuf(value)?;
    if let Some(v) = blobs::pb_float(blobs::pb_first(&fields, 1, Some(5))) {
        return Ok(if v.is_finite() { Param::Number(v) } else { Param::Whole });
    }
    if let Some(Pb::Bytes(t)) = blobs::pb_first(&fields, 5, Some(2)) {
        return Ok(Param::Text(String::from_utf8_lossy(t).into_owned()));
    }
    if let Some(Pb::Bytes(c)) = blobs::pb_first(&fields, 8, Some(2)) {
        let mut points = Vec::new();
        for p in messages(&blobs::protobuf(c)?, 1)? {
            // (Nothing is written for a 0.)
            let point = [1, 2].map(|i| blobs::pb_float(blobs::pb_first(&p, i, Some(5))).unwrap_or(0.0));
            points.extend(point.iter().all(|v| v.is_finite()).then_some(point));
        }
        return Ok(Param::Curve(points));
    }
    Ok(if fields.iter().all(|f| f.1 == 0) { Param::Whole } else { Param::Bytes(value.to_vec()) })
}

fn params(container: &[blobs::Field]) -> BResult<Vec<(u64, Param)>> {
    let mut out = Vec::new();
    for p in container {
        let Pb::Bytes(p) = &p.2 else { continue };
        let p = blobs::protobuf(p)?;
        let (Some(id), Some(value)) = (blobs::pb_first(&p, 1, Some(0)).and_then(Pb::int), blobs::pb_first(&p, 2, None))
        else {
            continue;
        };
        out.push((id, if let Pb::Bytes(b) = value { param(b)? } else { Param::Whole }));
    }
    Ok(out)
}

fn node(fields: &[blobs::Field]) -> BResult<(u64, Node)> {
    let id = blobs::pb_first(fields, 1, Some(0)).and_then(Pb::int).unwrap_or(0);
    let mut out = Node {
        label: blobs::pb_text(blobs::pb_first(fields, 6, Some(2))).unwrap_or_default(),
        off: blobs::pb_first(fields, 7, Some(0)).and_then(Pb::int) == Some(0),
        ..Node::default()
    };
    for corrector in messages(fields, 9)?.iter().map(|c| messages(c, 1)).collect::<BResult<Vec<_>>>()?.iter().flatten()
    {
        let kind = blobs::pb_first(corrector, 1, Some(0)).and_then(Pb::int).unwrap_or(0);
        if blobs::pb_first(corrector, 3, Some(0)).and_then(Pb::int) == Some(0) {
            continue;
        }
        let states = messages(corrector, 6)?;
        out.animated |= states.len() > 1;
        // (An animated corrector: as it is at its first keyframe.)
        let Some(state) = states.first() else { continue };
        let mut found = Vec::new();
        for container in messages(state, 2)? {
            let list: Vec<blobs::Field> = container.into_iter().filter(|f| f.0 == 3 && f.1 == 2).collect();
            found.extend(params(&list)?);
        }
        let used = found.iter().any(|(id, _)| !MARKERS.contains(id));
        match kind {
            PRIMARY => out.primary.extend(found),
            NOISE_REDUCTION => out.noise_reduction |= used,
            OLD_CURVES => out.old_curves |= used,
            _ => out.limited |= used,
        }
    }
    for effect in messages(fields, 10)? {
        let list: Vec<blobs::Field> = effect.into_iter().filter(|f| f.0 == 1 && f.1 == 2).collect();
        for (id, value) in params(&list)? {
            if let (PLUGIN, Param::Text(name)) = (id, value) {
                let name = name.rsplit('.').next().unwrap_or_default();
                out.plugins.push(name.chars().filter(|c| c.is_ascii_alphanumeric()).take(40).collect());
            }
        }
    }
    Ok((id, out))
}

/// The nodes in the order the picture goes through them (`None`: the graph branches, or leaves a
/// node out).
fn chain(ids: &[u64], links: &[(u64, u64)]) -> Option<Vec<usize>> {
    let at: HashMap<u64, usize> = ids.iter().enumerate().map(|(i, id)| (*id, i)).collect();
    let next: HashMap<u64, u64> = links.iter().copied().collect();
    let entered: HashMap<u64, u64> = links.iter().map(|(a, b)| (*b, *a)).collect();
    if at.len() != ids.len()
        || links.len() + 1 != ids.len()
        || next.len() != links.len()
        || entered.len() != links.len()
    {
        return None;
    }
    let mut id = *ids.iter().find(|id| !entered.contains_key(id))?;
    let mut out = vec![*at.get(&id)?];
    while let Some(n) = next.get(&id) {
        id = *n;
        out.push(*at.get(&id)?);
        if out.len() > ids.len() {
            return None;
        }
    }
    (out.len() == ids.len()).then_some(out)
}

/// What is said of nodes, each thing once with the nodes it is true of.
#[derive(Default)]
struct Notes(Vec<(String, String, Vec<usize>)>);

impl Notes {
    /// `one` and `several` go on from "node 1 of its Color page grade" and "nodes 1 and 2 of …".
    fn add(&mut self, node: usize, one: impl Into<String>, several: impl Into<String>) {
        let one = one.into();
        match self.0.iter_mut().find(|n| n.0 == one) {
            // (Two effects of a node may have one name.)
            Some(n) if n.2.last() == Some(&node) => {}
            Some(n) => n.2.push(node),
            None => self.0.push((one, several.into(), vec![node])),
        }
    }

    /// A node has `what`.
    fn has(&mut self, node: usize, what: &str) {
        self.add(node, format!("has {what} (not imported)."), format!("have {what} (not imported)."));
    }

    fn lines(self) -> impl Iterator<Item = String> {
        self.0.into_iter().map(|(one, several, nodes)| match &nodes[..] {
            [n] => format!("node {n} of its Color page grade {one}"),
            [before @ .., last] => {
                let before = before.iter().map(usize::to_string).collect::<Vec<_>>().join(", ");
                format!("nodes {before} and {last} of its Color page grade {several}")
            }
            [] => unreachable!("a note is of a node"),
        })
    }
}

/// The colour settings of the message in a version's body.
pub fn read(message: &[u8], budget: &mut Budget) -> BResult<Shown> {
    let top = blobs::protobuf(message)?;
    let Some(graph) = messages(&top, 1)?.into_iter().next() else { return Ok(Shown::default()) };
    let count = blobs::pb_all(&graph, 7, Some(2)).len();
    if count > MAX_NODES {
        return Err(BlobError(format!("it has {count} nodes, more than Splice reads")));
    }
    budget.charge(count * NODE_COST)?;
    let (ids, nodes): (Vec<u64>, Vec<Node>) =
        messages(&graph, 7)?.iter().map(|n| node(n)).collect::<BResult<Vec<_>>>()?.into_iter().unzip();
    let mut links = Vec::new();
    for l in messages(&graph, 8)? {
        let end = |i| blobs::pb_first(&l, i, Some(0)).and_then(Pb::int);
        if let (Some(from), Some(to)) = (end(1), end(3)) {
            links.push((from, to));
        }
    }
    let mut out = Shown::default();
    if nodes.is_empty() {
        return Ok(out);
    }
    let Some(order) = chain(&ids, &links) else {
        out.left_out.push(format!(
            "its Color page grade has {} nodes that branch or join, which Splice does not show.",
            nodes.len()
        ));
        return Ok(out);
    };
    let mut notes = Notes::default();
    let mut secondaries: Vec<Json> = Vec::new();
    let mut luts: Vec<(usize, String)> = Vec::new();
    let mut last = 0;
    for (n, &i) in order.iter().enumerate() {
        let (number, node) = (n + 1, &nodes[i]);
        if node.limited && !node.off {
            notes.add(
                number,
                "corrects a part of the picture (a key, mask or window). Splice leaves it out, as it would change the \
                 whole picture.",
                "correct a part of the picture (a key, mask or window). Splice leaves them out, as they would change \
                 the whole picture.",
            );
            continue;
        }
        let Read { settings: set, missing, beyond } = settings(node);
        if node.off {
            if !set.is_empty() || !missing.is_empty() {
                notes.add(number, "is switched off and left out.", "are switched off and left out.");
            }
            continue;
        }
        missing.iter().for_each(|m| notes.has(number, m));
        if node.animated && !set.is_empty() {
            notes.add(
                number,
                "is animated. It opens with its first values.",
                "are animated. They open with their first values.",
            );
        }
        if let Some(Param::Text(path)) = node.primary.get(&LUT).filter(|p| **p != Param::Text(String::new())) {
            luts.push((number, path.clone()));
            last = number;
        }
        if set.is_empty() {
            continue;
        }
        last = number;
        if out.color.is_empty() {
            out.approximate |= set.approximate() || set.near_curves || !set.tone.is_empty();
            out.color = set.primary();
        } else {
            let approximate = set.approximate();
            let (correction, missing) = set.secondary();
            missing.iter().for_each(|m| notes.has(number, m));
            if correction.is_empty() {
                continue;
            }
            if secondaries.len() == secondary::MAX {
                let why = format!("left out: Splice has {} corrections after the first.", secondary::MAX);
                notes.add(number, format!("is {why}"), format!("are {why}"));
                continue;
            }
            out.approximate |= approximate;
            let label = node.label.trim();
            let name = if label.is_empty() { format!("Node {number}") } else { label.to_string() };
            secondaries.push(json!({
                "id": secondaries.len() + 1,
                "name": super::start_of(&name, secondary::MAX_NAME),
                "correction": correction,
            }));
        }
        if beyond {
            notes.add(
                number,
                "is set further than Splice goes. It opens as far as Splice goes.",
                "are set further than Splice goes. They open as far as Splice goes.",
            );
        }
    }
    if !secondaries.is_empty() {
        out.color.insert("secondaries".into(), Json::Array(secondaries));
    }
    // Splice's look comes after the whole grade.
    for (number, path) in luts {
        if number == last && out.lut.is_none() {
            out.lut = Some(path);
        } else {
            let what = format!(
                "a LUT ({}) with corrections after it. Splice has a LUT only at the end of a grade, so it is not shown.",
                file_name(&path)
            );
            notes.add(number, format!("has {what}"), format!("have {what}"));
        }
    }
    out.left_out = notes.lines().collect();
    Ok(out)
}

/// The file's own name, of a path of any system.
pub fn file_name(path: &str) -> String {
    let name = path.rsplit(['/', '\\']).next().unwrap_or_default();
    name.chars().filter(|c| blobs::py_printable(*c)).take(120).collect()
}

/// What a LUT is called in Splice: its file's name without its ending.
pub fn lut_name(path: &str) -> &str {
    let name = path.rsplit(['/', '\\']).next().unwrap_or_default();
    name.rsplit_once('.').map_or(name, |(stem, _)| stem)
}

/// A node's settings in Splice's units; what is not there changes nothing.
#[derive(Debug, Default)]
struct Settings {
    temperature: Option<f64>,
    tint: Option<f64>,
    contrast: Option<(f64, f64)>,
    saturation: Option<f64>,
    /// Lift, gamma, gain, offset: red, green, blue, master.
    wheels: Option<[[f64; 4]; 4]>,
    /// The wheels are only close to Resolve's.
    near: bool,
    /// So are the curves.
    near_curves: bool,
    /// Highlights, shadows and vibrance, by their field.
    tone: Vec<(&'static str, f64)>,
    curves: Map<String, Json>,
    /// Hue against saturation and the like, by their field.
    by_colour: Vec<(&'static str, Json)>,
}

impl Settings {
    fn is_empty(&self) -> bool {
        self.temperature.is_none()
            && self.tint.is_none()
            && self.contrast.is_none()
            && self.saturation.is_none()
            && self.wheels.is_none()
            && self.tone.is_empty()
            && self.curves.is_empty()
            && self.by_colour.is_empty()
    }

    /// Whether some of what a secondary correction has too is close to Resolve's, not exact.
    fn approximate(&self) -> bool {
        self.near || self.temperature.is_some() || self.tint.is_some() || self.contrast.is_some()
    }

    fn common(&self, out: &mut Map<String, Json>) {
        for (field, v) in [("temperature", self.temperature), ("tint", self.tint), ("saturation", self.saturation)] {
            if let Some(v) = v {
                out.insert(field.into(), Json::from(v));
            }
        }
        if let Some((contrast, _)) = self.contrast {
            out.insert("contrast".into(), Json::from(contrast));
        }
    }

    fn wheels(&self, out: &mut Map<String, Json>) {
        for (i, field) in ["lift", "gamma", "gain", "offset"].into_iter().enumerate() {
            let neutral = if field == "gain" { 1.0 } else { 0.0 };
            if let Some(w) = self.wheels.map(|w| w[i]).filter(|w| w.iter().any(|v| *v != neutral)) {
                out.insert(field.into(), json!(w));
            }
        }
        if let Some((_, pivot)) = self.contrast {
            out.insert("pivot".into(), Json::from(pivot));
        }
    }

    /// As a clip's own colour.
    fn primary(self) -> Map<String, Json> {
        let mut out = Map::new();
        self.common(&mut out);
        for (field, v) in &self.tone {
            out.insert((*field).into(), Json::from(*v));
        }
        let mut grade = Map::new();
        self.wheels(&mut grade);
        if !self.curves.is_empty() {
            grade.insert("curves".into(), Json::Object(self.curves));
        }
        for (field, points) in self.by_colour {
            grade.insert(field.into(), points);
        }
        if !grade.is_empty() {
            out.insert("grade".into(), Json::Object(grade));
        }
        out
    }

    /// As a secondary correction, with what one does not have.
    fn secondary(self) -> (Map<String, Json>, Vec<&'static str>) {
        let mut out = Map::new();
        self.common(&mut out);
        self.wheels(&mut out);
        let mut missing = Vec::new();
        if self.tone.iter().any(|t| t.0 != "vibrance") {
            missing.push("highlights or shadows after the first node");
        }
        if self.tone.iter().any(|t| t.0 == "vibrance") {
            missing.push("color boost after the first node");
        }
        if !self.curves.is_empty() || !self.by_colour.is_empty() {
            missing.push("curves after the first node");
        }
        (out, missing)
    }
}

fn round(v: f64) -> f64 {
    // (No -0, which JSON keeps.)
    (v * 1e4).round() / 1e4 + 0.0
}

/// A number within Splice's limits; `beyond` where it was not.
fn within(v: f64, low: f64, high: f64, beyond: &mut bool) -> f64 {
    let held = v.clamp(low, high);
    *beyond |= (held - v).abs() > 1e-3;
    held
}

/// What a node is in Splice.
struct Read {
    settings: Settings,
    /// What of it Splice has no control for.
    missing: Vec<String>,
    /// Some are at Splice's limit, short of where they are in Resolve.
    beyond: bool,
}

fn settings(node: &Node) -> Read {
    let mut out = Settings::default();
    let mut missing: Vec<String> = Vec::new();
    let mut beyond = false;
    if node.differs(SATURATION, 1.0) {
        out.saturation = Some(round(within(node.number(SATURATION, 1.0) * 100.0, 0.0, 200.0, &mut beyond)));
    }
    if node.differs(CONTRAST, 1.0) {
        let contrast = round(within(node.number(CONTRAST, 1.0) * 100.0, 0.0, 200.0, &mut beyond));
        out.contrast = Some((contrast, round(within(node.number(PIVOT, DEFAULT_PIVOT), 0.05, 0.95, &mut beyond))));
    }
    if node.differs(TEMPERATURE, 0.0) {
        out.temperature = Some(temperature(node.number(TEMPERATURE, 0.0)));
    }
    if node.differs(TINT, 0.0) {
        // (Up is towards magenta in Resolve and towards green in Splice.)
        out.tint = Some(round(within(-node.number(TINT, 0.0), -100.0, 100.0, &mut beyond)));
    }
    for (id, field) in [(HIGHLIGHTS, "highlights"), (SHADOWS, "shadows"), (BOOST, "vibrance")] {
        if node.differs(id, 0.0) {
            let v = within(node.number(id, 0.0), model::TONE_MIN, model::TONE_MAX, &mut beyond);
            out.tone.push((field, round(v)));
        }
    }
    let mix = node.number(LUMA_MIX, 1.0).clamp(0.0, 1.0);
    out.wheels = wheels(node, mix, &mut out.near, &mut beyond);
    out.curves = curves(node, mix, &mut out.near_curves);
    if node.primary.values().any(|p| matches!(p, Param::Curve(c) if c.len() > MAX_CURVE_POINTS)) {
        missing.push(format!("a curve of more than {MAX_CURVE_POINTS} points"));
    }
    for (id, field) in [(HUE_SAT, "hueSat"), (LUMA_SAT, "brightnessSat"), (SAT_SAT, "satSat")] {
        if let Some(points) = colour_curve(node.primary.get(&id), id == HUE_SAT, &mut out.near_curves) {
            out.by_colour.push((field, points));
        }
    }

    let used = |ids: std::ops::RangeInclusive<u64>, default: f64| ids.into_iter().any(|id| node.differs(id, default));
    // (The mixer's own channels are at 1, the others at 0.)
    if RGB_MIXER.into_iter().enumerate().any(|(i, id)| node.differs(id, if i % 4 == 0 { 1.0 } else { 0.0 })) {
        missing.push("the RGB mixer".into());
    }
    if used(LOG_WHEELS, 0.0) {
        missing.push("the log wheels".into());
    }
    if node.primary.get(&HDR_ZONES).is_some_and(zones_work) {
        missing.push("the HDR wheels".into());
    }
    if node.differs(HUE, 0.0) {
        missing.push("a hue rotation".into());
    }
    if node.differs(MIDTONE_DETAIL, 0.0) {
        missing.push("midtone detail".into());
    }
    if [HUE_HUE, HUE_LUMA, SAT_LUMA]
        .iter()
        .any(|id| colour_curve(node.primary.get(id), *id != SAT_LUMA, &mut false).is_some())
    {
        missing.push("a curve of hue against hue or luma".into());
    }
    if node.old_curves {
        missing.push("curves of an older Resolve".into());
    }
    if node.noise_reduction {
        missing.push("noise reduction".into());
    }
    missing.extend(node.plugins.iter().map(|name| format!("an effect ({name})")));
    let unknown = node.primary.iter().any(|(id, v)| match v {
        _ if KNOWN.contains(id) || LIFT.contains(id) || GAIN.contains(id) || GAMMA.contains(id) => false,
        _ if OFFSET.contains(id) || CURVES.contains(id) || RGB_MIXER.contains(id) || LOG_WHEELS.contains(id) => false,
        _ if HDR.contains(id) || MARKERS.contains(id) => false,
        Param::Number(v) => v.abs() > 1e-4,
        Param::Whole => false,
        _ => true,
    });
    if unknown {
        missing.push("a control Splice does not know".into());
    }
    Read { settings: out, missing, beyond }
}

const KNOWN: [u64; 18] = [
    HUE,
    SATURATION,
    LUMA_MIX,
    LUT,
    PIVOT,
    CONTRAST,
    HIGHLIGHTS,
    SHADOWS,
    BOOST,
    MIDTONE_DETAIL,
    TEMPERATURE,
    TINT,
    HUE_HUE,
    HUE_SAT,
    HUE_LUMA,
    LUMA_SAT,
    SAT_SAT,
    SAT_LUMA,
];

/// Resolve's white balance (degrees above or below 6500 K) as Splice's, which makes red and blue
/// stronger and weaker by the same part: what light of that colour does to them.
fn temperature(degrees: f64) -> f64 {
    let kelvin = 6500.0 + degrees.clamp(-4000.0, 4000.0);
    // (Planck's hc/k, nm·K, over the wavelengths of blue and red, on the encoded picture.)
    let light = 1.438_8e7 * (1.0 / 465.0 - 1.0 / 610.0) * (1.0 / 6500.0 - 1.0 / kelvin);
    let ratio = (light / 2.4).exp();
    round(((ratio - 1.0) / (ratio + 1.0) / 0.35 * 100.0).clamp(-100.0, 100.0))
}

/// Resolve's wheels as Splice's. A channel goes `(slope·x + lifted + offset)^power`; with the luma
/// mix, what red, green and blue do to the luma is taken back and what the luma's own part does is
/// put in its place. `near`: only close to it. `beyond`: at Splice's limits.
fn wheels(node: &Node, mix: f64, near: &mut bool, beyond: &mut bool) -> Option<[[f64; 4]; 4]> {
    let four = |ids: [u64; 4], neutral: f64| ids.map(|id| node.number(id, neutral));
    let (lift, gain, gamma) = (four(LIFT, 0.0), four(GAIN, 1.0), four(GAMMA, 0.0));
    let offset = OFFSET.map(|id| node.number(id, 0.0) * OFFSET_SCALE);
    let moved = |v: &[f64], neutral: f64| v.iter().any(|v| (v - neutral).abs() > 1e-4);
    if !moved(&lift, 0.0) && !moved(&gain, 1.0) && !moved(&gamma, 0.0) && !moved(&offset, 0.0) {
        return None;
    }
    let line = [0, 1, 2, 3].map(|c| {
        let (l, g) = (lift[c].clamp(-1.0, 0.99), gain[c].max(0.001));
        let under = (1.0 - l + g * l).max(0.001);
        [g * (1.0 - l) / under, g * l / under]
    });
    let power = gamma.map(|g| if g <= 0.0 { 1.0 - g } else { 1.0 / (1.0 + g) });
    let luma = |v: &dyn Fn(usize) -> f64| (0..3).map(|c| LUMA[c] * v(c)).sum::<f64>();
    let kept = |v: &dyn Fn(usize) -> f64, c: usize| v(c) + mix * (v(3) - luma(v));
    *near |= mix > 0.0 && power.iter().any(|p| (p - power[0]).abs() > 1e-4);
    let mut out = [[0.0; 4], [0.0; 4], [1.0; 4], [0.0; 4]];
    for c in 0..3 {
        let slope = kept(&|c| line[c][0], c).max(0.001);
        let lifted = kept(&|c| line[c][1], c);
        // (A power has no line: as it is for a middle grey.)
        let grey = kept(&|c| 0.5f64.powf(power[c]), c).clamp(0.001, 0.999);
        let k = within(slope + lifted, 0.001, 4.0, beyond);
        *beyond |= (lift[c] - lift[c].clamp(-1.0, 0.99)).abs() > 1e-3;
        out[0][c] = within(lifted / k, -1.0, 1.0, beyond);
        out[1][c] = within(-grey.log(0.5).log2(), -1.0, 1.0, beyond);
        out[2][c] = k;
        out[3][c] = within(offset[c] / slope, -1.0, 1.0, beyond);
    }
    // What all three have alike is the master's.
    for (i, w) in out.iter_mut().enumerate() {
        if (w[0] - w[1]).abs() < 1e-9 && (w[1] - w[2]).abs() < 1e-9 {
            let neutral = if i == 2 { 1.0 } else { 0.0 };
            *w = [neutral, neutral, neutral, w[0]];
        }
        *w = w.map(round);
    }
    Some(out)
}

/// A curve through a list of points: knots with two handles between them, or straight lines where
/// the list is not one of those.
struct Path<'a>(&'a [[f64; 2]]);

impl Path<'_> {
    fn at(&self, x: f64) -> f64 {
        let p = self.0;
        let (Some(first), Some(last)) = (p.first(), p.last()) else { return x };
        if x <= first[0] {
            return first[1];
        }
        if x >= last[0] {
            return last[1];
        }
        if p.len() % 3 != 1 {
            let i = p.windows(2).position(|w| x <= w[1][0]).unwrap_or(0);
            let (a, b) = (p[i], p[i + 1]);
            return if b[0] > a[0] { a[1] + (b[1] - a[1]) * (x - a[0]) / (b[0] - a[0]) } else { b[1] };
        }
        let i = (0..p.len() - 1).step_by(3).find(|i| x <= p[i + 3][0]).unwrap_or(0);
        let on = |t: f64, axis: usize| {
            let u = 1.0 - t;
            let [a, b, c, d] = [p[i][axis], p[i + 1][axis], p[i + 2][axis], p[i + 3][axis]];
            u * u * u * a + 3.0 * u * u * t * b + 3.0 * u * t * t * c + t * t * t * d
        };
        let (mut low, mut high) = (0.0, 1.0);
        for _ in 0..40 {
            let middle = (low + high) / 2.0;
            if on(middle, 0) < x { low = middle } else { high = middle }
        }
        on((low + high) / 2.0, 1)
    }
}

/// At most [`model::MAX_POINTS`] points that follow `f` from 0 to `end`, more where it bends.
/// `straight`: Splice draws lines between them, else [`model::smooth`]. `near`: set where that is
/// not within two code values of eight bits.
fn sampled(f: &dyn Fn(f64) -> f64, end: f64, straight: bool, near: &mut bool) -> Json {
    const STEPS: usize = 256;
    let all: Vec<[f64; 2]> = (0..=STEPS).map(|i| end * i as f64 / STEPS as f64).map(|x| [x, f(x)]).collect();
    let mut kept = vec![0, STEPS];
    let mut best = (f64::INFINITY, Vec::new());
    loop {
        let points: Vec<[f64; 2]> = kept.iter().map(|i| all[*i]).collect();
        let smooth = if straight { None } else { model::smooth(&points) };
        let drawn = |x: f64| match &smooth {
            Some(curve) => curve(x),
            None => {
                let i = points.partition_point(|p| p[0] < x).clamp(1, points.len() - 1);
                let (a, b) = (points[i - 1], points[i]);
                a[1] + (b[1] - a[1]) * (x - a[0]) / (b[0] - a[0])
            }
        };
        let between = all.iter().enumerate().filter(|(i, _)| kept.binary_search(i).is_err());
        let worst = between.map(|(i, p)| (i, (p[1] - drawn(p[0])).abs())).max_by(|a, b| a.1.total_cmp(&b.1));
        let Some((i, off)) = worst else { break };
        if off < best.0 {
            best = (off, points);
        }
        if off <= 1e-3 || kept.len() == model::MAX_POINTS {
            break;
        }
        kept.insert(kept.partition_point(|k| *k < i), i);
    }
    *near |= best.0 > 0.008;
    Json::Array(best.1.into_iter().map(|p| json!(p.map(round))).collect())
}

/// The custom curves as Splice's, with the luma mix as the wheels have it.
fn curves(node: &Node, mix: f64, near: &mut bool) -> Map<String, Json> {
    let paths = CURVES.map(|id| match node.primary.get(&id) {
        // (In code values of ten bits, after a point that is none of the curve's.)
        Some(Param::Curve(p)) if p.len() <= MAX_CURVE_POINTS => {
            p.iter().filter(|p| p[0] > -1000.0).map(|p| p.map(|v| v / 1023.0)).collect()
        }
        _ => Vec::new(),
    });
    let own = |c: usize, x: f64| if paths[c].len() < 2 { x } else { Path(&paths[c]).at(x) };
    let curve = |c: usize, x: f64| {
        let luma: f64 = (0..3).map(|i| LUMA[i] * own(i, x)).sum();
        (own(c, x) + mix * (own(3, x) - luma)).clamp(0.0, 1.0)
    };
    let most = |f: &dyn Fn(f64) -> f64| (0..=64).map(|i| f(f64::from(i) / 64.0).abs()).fold(0.0, f64::max);
    let mut out = Map::new();
    if (0..3).all(|c| most(&|x| curve(c, x) - x) < 2e-3) {
        return out;
    }
    if (1..3).all(|c| most(&|x| curve(c, x) - curve(0, x)) < 2e-3) {
        out.insert("master".into(), sampled(&|x| curve(0, x), 1.0, false, near));
        return out;
    }
    for (c, name) in ["red", "green", "blue"].into_iter().enumerate() {
        out.insert(name.into(), sampled(&|x| curve(c, x), 1.0, false, near));
    }
    out
}

/// A curve over hue, luma or saturation as Splice's points, whose y is a factor (`None`: it changes
/// nothing). `round`: over the hues, which go round.
fn colour_curve(p: Option<&Param>, round: bool, near: &mut bool) -> Option<Json> {
    let Some(Param::Curve(points)) = p else { return None };
    if points.len() < 2 || points.len() > MAX_CURVE_POINTS || points.iter().all(|p| (p[1] - 0.5).abs() < 1e-3) {
        return None;
    }
    // (0.5 changes nothing, 0 doubles.)
    let f = |x: f64| (2.0 * (1.0 - Path(points).at(x))).clamp(0.0, 2.0);
    Some(sampled(&f, if round { 63.0 / 64.0 } else { 1.0 }, round, near))
}

/// Whether an HDR zone is moved: each is its name, then exposure, balance, temperature and tint,
/// at 0 unless moved, and saturation, at 1.
fn zones_work(p: &Param) -> bool {
    let Param::Bytes(value) = p else { return false };
    let zones = || -> BResult<bool> {
        for zones in messages(&blobs::protobuf(value)?, 16)? {
            for zone in messages(&zones, 1)? {
                let number = |i| blobs::pb_float(blobs::pb_first(&zone, i, Some(5)));
                if (2..=6).any(|i| number(i).is_some_and(|v| v.abs() > 1e-4))
                    || number(7).is_some_and(|v| (v - 1.0).abs() > 1e-4)
                {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    };
    zones().unwrap_or(true)
}

#[cfg(test)]
mod tests {
    use super::super::codec::{PbField, pb_encode, pbb, pbi};
    use super::*;

    fn message(fields: &[PbField]) -> Vec<u8> {
        pb_encode(fields).unwrap()
    }

    fn float(number: u64, v: f64) -> PbField {
        (number, 5, Pb::Bytes((v as f32).to_le_bytes().to_vec()))
    }

    fn number(id: u64, v: f64) -> PbField {
        pbb(3, message(&[pbi(1, id), pbb(2, message(&[float(1, v)]))]))
    }

    fn text(id: u64, v: &str) -> PbField {
        pbb(3, message(&[pbi(1, id), pbb(2, message(&[pbb(5, v.as_bytes().to_vec())]))]))
    }

    fn curve(id: u64, points: &[[f64; 2]]) -> PbField {
        let points: Vec<PbField> = points.iter().map(|p| pbb(1, message(&[float(1, p[0]), float(2, p[1])]))).collect();
        pbb(3, message(&[pbi(1, id), pbb(2, message(&[pbb(8, message(&points))]))]))
    }

    /// A corrector with a state for each list of parameters.
    fn corrector(kind: u64, states: &[&[PbField]]) -> PbField {
        let mut out = vec![pbi(1, kind), pbi(3, 1)];
        out.extend(states.iter().map(|s| pbb(6, message(&[pbb(2, message(s))]))));
        pbb(1, message(&out))
    }

    fn primary(params: &[PbField]) -> PbField {
        corrector(PRIMARY, &[params])
    }

    struct Made {
        label: String,
        on: u64,
        correctors: Vec<PbField>,
        effects: Vec<PbField>,
    }

    fn node(label: &str, correctors: Vec<PbField>) -> Made {
        Made { label: label.into(), on: 1, correctors, effects: vec![] }
    }

    fn body(nodes: &[Made], links: &[(u64, u64)]) -> Vec<u8> {
        let mut graph = Vec::new();
        for (i, n) in nodes.iter().enumerate() {
            let mut out = vec![pbi(1, i as u64 + 1), pbb(6, n.label.clone().into_bytes()), pbi(7, n.on)];
            out.push(pbb(9, message(&n.correctors)));
            out.extend(n.effects.iter().cloned());
            graph.push(pbb(7, message(&out)));
        }
        graph.extend(links.iter().map(|(a, b)| pbb(8, message(&[pbi(1, *a), pbi(3, *b)]))));
        message(&[pbb(1, message(&graph))])
    }

    fn opened(body: &[u8]) -> BResult<Shown> {
        read(body, &mut Budget::default())
    }

    /// The nodes one after the other, read; what is shown is what Splice takes.
    fn chained(nodes: &[Made]) -> Shown {
        let links: Vec<(u64, u64)> = (1..nodes.len() as u64).map(|i| (i, i + 1)).collect();
        let shown = opened(&body(nodes, &links)).unwrap();
        let color = Json::Object(shown.color.clone());
        model::validate(&color, None).unwrap();
        secondary::validate(&color).unwrap();
        shown
    }

    #[test]
    fn nodes_open_as_the_grade_and_its_corrections() {
        let shown = chained(&[
            node("", vec![primary(&[number(0x8830_0031, 1.0)])]),
            node(
                "",
                vec![primary(&[
                    number(LIFT[0], 0.1),
                    number(LIFT[1], 0.1),
                    number(LIFT[2], 0.1),
                    number(LIFT[3], 0.1),
                    number(TINT, 20.0),
                    number(SATURATION, 1.2),
                ])],
            ),
            node("Look", vec![primary(&[number(CONTRAST, 1.5), number(PIVOT, 0.4)])]),
        ]);
        assert_eq!(
            Json::Object(shown.color),
            json!({"tint": -20.0, "saturation": 120.0, "grade": {"lift": [0.0, 0.0, 0.0, 0.1]},
                "secondaries": [{"id": 1, "name": "Look", "correction": {"contrast": 150.0, "pivot": 0.4}}]})
        );
        assert!(shown.approximate);
        assert_eq!(shown.left_out, Vec::<String>::new());
    }

    /// The master dials alone are the plain formula: `((gain·(1 - lift)·x + gain·lift) / (…))^gamma`.
    #[test]
    fn the_wheels_are_resolves_formula() {
        let all = |ids: [u64; 4], v: f64| ids.map(|id| number(id, v));
        let params: Vec<PbField> = [all(GAIN, 1.5), all(GAMMA, 0.25)].concat();
        let shown = chained(&[node("", vec![primary(&params)])]);
        // Splice: gain · x, then to the power 2^-gamma.
        assert_eq!(
            Json::Object(shown.color),
            json!({"grade": {"gain": [1.0, 1.0, 1.0, 1.5], "gamma": [0.0, 0.0, 0.0, 0.3219]}})
        );
        assert!(!shown.approximate);
        // One channel's dial, with the luma kept as it was: red goes up and the others down.
        let shown = chained(&[node("", vec![primary(&[number(GAIN[0], 1.5)])])]);
        let gain = &shown.color["grade"]["gain"];
        let gain = [0, 1, 2].map(|i| gain[i].as_f64().unwrap());
        assert!(gain[0] > 1.3 && gain[1] < 1.0 && gain[1] == gain[2], "{gain:?}");
        let luma: f64 = (0..3).map(|c| LUMA[c] * gain[c]).sum();
        assert!((luma - 1.0).abs() < 1e-3, "{luma}");
    }

    #[test]
    fn curves_open_as_points() {
        let raised = [[-1024.0, 0.0], [0.0, 0.0], [300.0, 400.0], [700.0, 900.0], [1023.0, 1023.0]];
        let flat = [[-1024.0, 0.0], [0.0, 0.0], [341.0, 341.0], [682.0, 682.0], [1023.0, 1023.0]];
        let shown = chained(&[node(
            "",
            vec![primary(&[
                curve(CURVES[0], &raised),
                curve(CURVES[1], &raised),
                curve(CURVES[2], &raised),
                curve(CURVES[3], &raised),
                curve(HUE_SAT, &[[0.0, 0.5], [0.3, 0.25], [0.6, 0.5], [1.0, 0.5]]),
            ])],
        )]);
        let grade = &shown.color["grade"];
        let points = grade["curves"]["master"].as_array().unwrap();
        assert!(points.len() > 2 && points.len() <= model::MAX_POINTS);
        assert!(points.iter().any(|p| p[1].as_f64().unwrap() > p[0].as_f64().unwrap() + 0.05), "{points:?}");
        // (0.25 of Resolve's curve is half as much again.)
        assert!(grade["hueSat"].as_array().unwrap().iter().any(|p| p[1].as_f64().unwrap() > 1.2), "{grade}");
        let shown = chained(&[node("", vec![primary(&CURVES.map(|id| curve(id, &flat)))])]);
        assert!(shown.color.is_empty() && shown.left_out.is_empty());
    }

    #[test]
    fn what_splice_does_not_show_is_named() {
        let sat = || primary(&[number(SATURATION, 0.5)]);
        let mut off = node("", vec![sat()]);
        off.on = 0;
        let mut plugin = node("", vec![]);
        let name = "com.blackmagicdesign.resolvefx.filmgrain";
        plugin.effects =
            vec![pbb(10, message(&[pbb(1, message(&[pbi(1, PLUGIN), pbb(2, message(&[pbb(5, name.into())]))]))]))];
        let shown = chained(&[
            off,
            // A window beside a primary: only a part of the picture.
            node("", vec![sat(), corrector(9, &[&[number(0x8830_0037, 1.0)]])]),
            node("", vec![primary(&[number(0x8600_00c2, 0.2), number(0x8600_7777, 1.0)])]),
            plugin,
            node("", vec![corrector(NOISE_REDUCTION, &[&[number(0x8600_1234, 1.0)]])]),
            node("", vec![corrector(PRIMARY, &[&[number(SATURATION, 0.5)], &[number(SATURATION, 0.7)]])]),
        ]);
        assert_eq!(Json::Object(shown.color), json!({"saturation": 50.0}));
        for (said, about) in shown.left_out.iter().zip([
            "node 1 of its Color page grade is switched off",
            "node 2 of its Color page grade corrects a part of the picture",
            "node 3 of its Color page grade has the log wheels",
            "node 3 of its Color page grade has a control Splice does not know",
            "node 4 of its Color page grade has an effect (filmgrain)",
            "node 5 of its Color page grade has noise reduction",
            "node 6 of its Color page grade is animated",
        ]) {
            assert!(said.starts_with(about), "{said} / {about}");
        }
        assert_eq!(shown.left_out.len(), 7, "{:?}", shown.left_out);
    }

    #[test]
    fn a_lut_is_shown_only_at_the_end_of_a_grade() {
        let lut = |path: &str| node("", vec![primary(&[text(LUT, path)])]);
        let sat = || node("", vec![primary(&[number(SATURATION, 0.5)])]);
        let shown = chained(&[sat(), lut("Film Looks\\A.cube")]);
        assert_eq!((shown.lut.as_deref(), shown.left_out.len()), (Some("Film Looks\\A.cube"), 0));
        assert_eq!(lut_name("Film Looks\\A.cube"), "A");
        let shown = chained(&[lut("A.cube"), sat()]);
        assert_eq!(shown.lut, None);
        assert!(shown.left_out[0].contains("has a LUT (A.cube) with corrections after it"), "{:?}", shown.left_out);
    }

    #[test]
    fn more_nodes_than_splice_has_corrections_are_named() {
        let label = "🎨".repeat(secondary::MAX_NAME);
        let nodes: Vec<Made> =
            (0..secondary::MAX + 3).map(|_| node(&label, vec![primary(&[number(SATURATION, 0.9)])])).collect();
        let shown = chained(&nodes);
        assert_eq!(shown.color["secondaries"].as_array().unwrap().len(), secondary::MAX);
        assert_eq!(
            shown.left_out,
            ["nodes 10 and 11 of its Color page grade are left out: Splice has 8 corrections after the first."]
        );
    }

    /// A note is one line for a clip, however many of its nodes it is about.
    #[test]
    fn nodes_with_the_same_note_share_it() {
        let window = || node("", vec![corrector(9, &[&[number(0x8830_0037, 1.0)]])]);
        let shown = chained(&[window(), node("", vec![primary(&[number(HUE, 0.2)])]), window(), window()]);
        assert_eq!(shown.left_out.len(), 2, "{:?}", shown.left_out);
        assert!(shown.left_out[0].starts_with("nodes 1, 3 and 4 of its Color page grade correct a part"));
        assert_eq!(shown.left_out[1], "node 2 of its Color page grade has a hue rotation (not imported).");
        let mut notes = Notes::default();
        notes.has(1, "an effect (Glow)");
        notes.has(1, "an effect (Glow)");
        assert_eq!(
            notes.lines().collect::<Vec<_>>(),
            ["node 1 of its Color page grade has an effect (Glow) (not imported)."]
        );
    }

    #[test]
    fn settings_past_splices_limits_are_named() {
        for (id, v) in [(GAIN[3], 8.0), (LIFT[3], -1.8), (SATURATION, 3.0), (TINT, 150.0)] {
            let mut params = vec![number(id, v), number(LUMA_MIX, 1.0)];
            if let Some(all) = [LIFT, GAIN].into_iter().find(|w| w.contains(&id)) {
                params.extend(all[..3].iter().map(|id| number(*id, v)));
            }
            let shown = chained(&[node("", vec![primary(&params)])]);
            assert!(shown.left_out[0].contains("is set further than Splice goes"), "{id:x}: {:?}", shown.left_out);
        }
        // One channel's gamma is right for a middle grey, and close elsewhere.
        assert!(chained(&[node("", vec![primary(&[number(GAMMA[0], 0.3)])])]).approximate);
        assert!(!chained(&[node("", vec![primary(&[number(GAMMA[0], 0.3), number(LUMA_MIX, 0.0)])])]).approximate);
        let long: Vec<[f64; 2]> = (0..=MAX_CURVE_POINTS).map(|i| [i as f64, 5.0]).collect();
        let shown = chained(&[node("", vec![primary(&[curve(CURVES[0], &long)])])]);
        assert!(shown.left_out[0].contains("a curve of more than 1000 points"), "{:?}", shown.left_out);
    }

    /// What Splice draws through the points is the curve: also one of straight pieces, whose
    /// corners a smooth line cuts.
    #[test]
    fn curves_are_followed_as_splice_draws_them() {
        for i in 0..60 {
            let at = |n: u32| f64::from((i * 37 + n * 53) % 100) / 100.0;
            let (x1, x2) = (0.15 + 0.3 * at(1), 0.55 + 0.3 * at(2));
            let (y1, y2) = (0.05 + 0.4 * at(3), 0.5 + 0.45 * at(4));
            let knots = [[0.0, 0.0], [x1, y1], [x2, y2], [1.0, 1.0]];
            let mut list = vec![knots[0]];
            for w in knots.windows(2) {
                let along = |t: f64| [0, 1].map(|a| w[0][a] + (w[1][a] - w[0][a]) * t);
                list.extend([along(1.0 / 3.0), along(2.0 / 3.0), w[1]]);
            }
            let raw: Vec<[f64; 2]> = list.iter().map(|p| p.map(|v| v * 1023.0)).collect();
            let shown = chained(&[node("", vec![primary(&CURVES.map(|id| curve(id, &raw)))])]);
            let points: Vec<[f64; 2]> =
                serde_json::from_value(shown.color["grade"]["curves"]["master"].clone()).unwrap();
            let drawn = model::smooth(&points).unwrap();
            let off = (0..=1000)
                .map(|i| f64::from(i) / 1000.0)
                .map(|x| (drawn(x) - Path(&list).at(x)).abs())
                .fold(0.0, f64::max);
            assert!(off < 0.012, "{i}: {off} {points:?}");
        }
    }

    /// A narrow change is there, wherever it is.
    #[test]
    fn a_narrow_bump_in_a_curve_is_kept() {
        for i in 6..90 {
            let x = f64::from(i) / 100.0;
            let bump = [[0.0, 0.5], [x - 0.05, 0.5], [x, 0.0], [x + 0.05, 0.5], [1.0, 0.5]];
            let shown = chained(&[node("", vec![primary(&[curve(HUE_SAT, &bump)])])]);
            let points = shown.color["grade"]["hueSat"].as_array().unwrap();
            let top = points.iter().max_by(|a, b| a[1].as_f64().unwrap().total_cmp(&b[1].as_f64().unwrap())).unwrap();
            assert!((top[0].as_f64().unwrap() - x).abs() < 0.01 && top[1].as_f64().unwrap() > 1.9, "{x}: {points:?}");
        }
    }

    /// A step in a curve gives points one after the other, wherever it is.
    #[test]
    fn a_curve_with_a_step_opens() {
        for i in 1..200 {
            let x = f64::from(i) / 200.0;
            let step = [[0.0, 0.5], [x, 0.5], [x, 0.1], [0.999, 0.1], [1.0, 0.1]];
            let params: Vec<PbField> = [HUE_SAT, LUMA_SAT, SAT_SAT].map(|id| curve(id, &step)).into();
            let shown = chained(&[node("", vec![primary(&params)])]);
            assert!(shown.color["grade"]["satSat"].as_array().unwrap().len() > 2, "{x}");
        }
    }

    #[test]
    fn a_grade_of_very_many_nodes_is_refused_quickly() {
        let nodes: Vec<Made> = (0..=MAX_NODES).map(|_| node("", vec![])).collect();
        assert!(opened(&body(&nodes, &[])).unwrap_err().0.contains("101 nodes"));
    }

    #[test]
    fn a_graph_that_branches_is_not_guessed_at() {
        let nodes = || [0; 3].map(|_| node("", vec![primary(&[number(SATURATION, 0.5)])]));
        for links in [&[(1, 2), (1, 3)][..], &[(1, 2)], &[(1, 2), (2, 1)], &[(1, 1), (2, 2)], &[(9, 1), (2, 3)]] {
            let shown = opened(&body(&nodes(), links)).unwrap();
            assert!(shown.color.is_empty(), "{links:?}");
            assert!(shown.left_out[0].contains("3 nodes that branch or join"), "{:?}", shown.left_out);
        }
        // In the order of the connections, not of the list.
        let mut nodes = nodes();
        nodes[2].correctors = vec![primary(&[number(SATURATION, 0.25)])];
        let shown = opened(&body(&nodes, &[(3, 1), (1, 2)])).unwrap();
        assert_eq!(shown.color["saturation"], 25.0);
    }

    /// Any part of a body, and values no control has, are read or refused.
    #[test]
    fn damaged_grades_do_no_harm() {
        let whole = body(
            &[
                node(
                    "a",
                    vec![primary(&[
                        number(CONTRAST, 1.5),
                        text(LUT, "a.cube"),
                        curve(CURVES[0], &[[0.0, 0.0], [9.0, 9.0]]),
                    ])],
                ),
                node("b", vec![primary(&[number(SATURATION, 0.5)])]),
            ],
            &[(1, 2)],
        );
        for end in 0..whole.len() {
            let _ = opened(&whole[..end]);
            let mut bent = whole.clone();
            bent[end] ^= 0xff;
            let _ = opened(&bent);
        }
        for odd in [f64::NAN, f64::INFINITY, -1e30, 1e30] {
            let ids = [LIFT, GAIN, GAMMA].concat();
            let mut params: Vec<PbField> = ids.into_iter().chain(OFFSET).map(|id| number(id, odd)).collect();
            params.extend(
                [SATURATION, CONTRAST, PIVOT, TEMPERATURE, TINT, HIGHLIGHTS, LUMA_MIX].map(|id| number(id, odd)),
            );
            params.push(curve(CURVES[0], &[[odd, 0.0], [0.0, odd], [1.0, odd]]));
            params.push(curve(HUE_SAT, &[[odd, 0.0], [0.0, odd], [1.0, odd]]));
            params.push(number(LIFT[1], 0.2));
            chained(&[node("", vec![primary(&params)]), node("", vec![primary(&params)])]);
        }
    }
}
