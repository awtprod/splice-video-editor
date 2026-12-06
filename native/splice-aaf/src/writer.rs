//! An audio turnover plan as an AAF file, following the AAF Edit Protocol
//! (`interchange/aaf/writer.py`).
//!
//! The mob chain for every sound, as Pro Tools and Media Composer expect it:
//!
//! * one **CompositionMob** (usage TopLevel) with a Timecode slot (the sequence start timecode)
//!   and one mono **TimelineMobSlot** per audio track at the session rate: a Sequence of Filler,
//!   SourceClip, OperationGroup (clip gain, pan) and Transition (crossfade, fade) components;
//! * a **MasterMob** per clip name and sound (per consolidated region when consolidated), one
//!   slot per source channel;
//! * a file **SourceMob** per file (per channel of a linked multichannel file): a WAVEDescriptor
//!   (or a SoundDescriptor for a linked non-WAV file) with a NetworkLocator;
//! * a physical **SourceMob** per original source: ImportDescriptor with a NetworkLocator to the
//!   camera or recorder file, its sound slots and a Timecode slot with the source's start timecode.
//!
//! Clip gain is the Mono Audio Gain operation's Amplitude (a ConstantValue, or a VaryingValue
//! with linear control points); pan is Mono Audio Pan (0 left, ½ centre, 1 right) on the track,
//! or on the clip where it differs from clip to clip; crossfades and fades are Mono Audio
//! Dissolve transitions, a fade laid out against Filler as Media Composer and Premiere write it:
//!
//! ```text
//! Filler(n)  Transition(n, CutPoint 0)  <clip>  Transition(m, CutPoint m)  Filler(m)  Filler(gap)...
//! ```

use std::collections::{BTreeMap, BTreeSet, HashMap};

use crate::bwf::WavHeader;
use crate::consolidate::Region;
use crate::ids::{Uuid, bytes_le, uuid5};
use crate::media::{TimecodeState, base_name, file_url, quote};
use crate::model::definition;
use crate::objects::{AafError, Obj, Value, write_file};
use crate::plan::{Clip, FadeMode, Plan};
use crate::q::Q;
use crate::timecode::nominal;

pub const EDIT_PROTOCOL: &str = "0d011201-0100-0000-060e-2b3404010105";
pub const PRODUCT_ID: &str = "a63c3d1d-71b3-4d0c-9b8c-5f0e8c3b6a11";
pub const USAGE_TOP_LEVEL: &str = "0d010102-0101-0700-060e-2b3404010101";
const UMID_LABEL: [u8; 12] = [0x06, 0x0A, 0x2B, 0x34, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x0F, 0x00];
const ZERO_MOB: [u8; 32] = [0; 32];
const RATIONAL_TYPE: &str = "03010100-0000-0000-060e-2b3401040101";

fn data_def(name: &str) -> &'static str {
    definition("data", name)
}

fn sound() -> &'static str {
    data_def("DataDef_Sound")
}

fn op(name: &str) -> &'static str {
    definition("operation", name)
}

fn param(name: &str) -> &'static str {
    definition("parameter", name)
}

/// `Fraction(value).limit_denominator(100000)` as a stored Rational.
fn ratio(value: f64) -> Value {
    Value::rational(Q::from_f64_binary(value).limit_denominator(100_000))
}

fn rq(q: Q) -> Value {
    Value::rational(q)
}

/// A calendar time stored in AAF TimeStamps (UTC).
#[derive(Clone, Copy, Debug)]
pub struct Stamp {
    pub year: i16,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
    pub centi: u8,
}

impl Stamp {
    pub fn now() -> Stamp {
        let w = crate::bwf::When::now();
        let centi = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| (d.subsec_millis() / 10) as u8)
            .unwrap_or(0);
        Stamp {
            year: w.year as i16,
            month: w.month as u8,
            day: w.day as u8,
            hour: w.hour as u8,
            minute: w.minute as u8,
            second: w.second as u8,
            centi,
        }
    }

    fn value(self) -> Value {
        Value::Timestamp {
            year: self.year,
            month: self.month,
            day: self.day,
            hour: self.hour,
            minute: self.minute,
            second: self.second,
            centi: self.centi,
        }
    }
}

/// A reference movie for the picture guide track.
#[derive(Clone, Debug)]
pub struct Picture {
    pub name: String,
    pub url: String,
    pub frames: i64,
    pub width: i64,
    pub height: i64,
}

/// Where the clips' sound comes from.
pub enum Sources<'a> {
    /// Linked to the original files; `headers[media]` is the WAV header of a readable WAV original.
    Linked { headers: &'a [Option<WavHeader>] },
    /// Consolidated regions (every clip lies inside one region of its media).
    Consolidated { regions: &'a [Region] },
}

struct Builder<'a> {
    plan: &'a Plan,
    seed: Uuid,
    when: Stamp,
    mobs: Vec<Obj>,
    used: BTreeMap<&'static str, BTreeSet<&'static str>>,
    physical: HashMap<(usize, i64), [u8; 32]>,
}

fn slot(slot_id: i64, segment: Obj, rate: Q, name: Option<&str>, track: Option<i64>) -> Obj {
    let mut s = Obj::new("TimelineMobSlot")
        .with("SlotID", Value::Int(slot_id))
        .with("Segment", Value::Obj(Box::new(segment)))
        .with("EditRate", rq(rate))
        .with("Origin", Value::Int(0));
    if let Some(n) = name.filter(|n| !n.is_empty()) {
        s.set("SlotName", Value::Str(n.into()));
    }
    if let Some(t) = track {
        s.set("PhysicalTrackNumber", Value::Int(t));
    }
    s
}

fn locator(url: &str) -> Obj {
    Obj::new("NetworkLocator").with("URLString", Value::Str(url.into()))
}

fn tagged(name: &str, value: &str) -> Obj {
    Obj::new("TaggedValue")
        .with("Name", Value::Str(name.into()))
        .with("Value", Value::Indirect("aafString", Box::new(Value::Str(value.into()))))
}

/// The URL a turnover writes for `path`: a `file:` URL for an absolute path, else a relative URI
/// reference, percent-encoded (RFC 3986).
pub fn url(path: &str) -> String {
    file_url(path).unwrap_or_else(|| quote(&path.replace('\\', "/"), "/"))
}

impl<'a> Builder<'a> {
    fn use_def(&mut self, kind: &'static str, auid: &'static str) -> &'static str {
        self.used.entry(kind).or_default().insert(auid);
        auid
    }

    fn data(&mut self, auid: &'static str) -> Value {
        Value::Auid(self.use_def("data", auid).into())
    }

    fn mob_id(&self, parts: &[String]) -> [u8; 32] {
        let material = uuid5(&self.seed, &parts.join("/"));
        let mut out = [0u8; 32];
        out[..12].copy_from_slice(&UMID_LABEL);
        out[12..16].copy_from_slice(&[0x13, 0, 0, 0]);
        out[16..].copy_from_slice(&bytes_le(&material));
        out
    }

    fn mob(
        &mut self,
        class: &'static str,
        name: &str,
        slots: Vec<Obj>,
        id: [u8; 32],
        props: Vec<(&'static str, Value)>,
    ) -> [u8; 32] {
        let mut o = Obj::new(class)
            .with("MobID", Value::MobId(id))
            .with("Name", Value::Str(name.into()))
            .with("Slots", Value::Objs(slots))
            .with("LastModified", self.when.value())
            .with("CreationTime", self.when.value());
        for (k, v) in props {
            o.set(k, v);
        }
        self.mobs.push(o);
        id
    }

    fn source_clip(&mut self, kind: &'static str, length: i64, mob: [u8; 32], slot_id: i64, start: i64) -> Obj {
        let data = self.data(kind);
        Obj::new("SourceClip")
            .with("DataDefinition", data)
            .with("Length", Value::Int(length))
            .with("SourceID", Value::MobId(mob))
            .with("SourceMobSlotID", Value::Int(slot_id))
            .with("StartTime", Value::Int(start))
    }

    fn timecode(&mut self, length: i64, start: i64, rate: Q, drop: bool) -> Obj {
        let data = self.data(data_def("DataDef_Timecode"));
        Obj::new("Timecode")
            .with("DataDefinition", data)
            .with("Length", Value::Int(length))
            .with("Start", Value::Int(start))
            .with("FPS", Value::Int(nominal(rate)))
            .with("Drop", Value::Bool(drop))
    }

    fn comments(pairs: &[(&str, String)]) -> Vec<Obj> {
        pairs.iter().filter(|(_, v)| !v.is_empty()).map(|(n, v)| tagged(n, v)).collect()
    }

    /// The original camera or recorder file: ImportDescriptor, sound slots and source timecode.
    fn physical_mob(&mut self, media: usize, rate: i64) -> [u8; 32] {
        if let Some(id) = self.physical.get(&(media, rate)) {
            return *id;
        }
        let plan = self.plan;
        let m = &plan.media[media];
        let source = &plan.cut.sources[m.source];
        let mut name = base_name(source.original_path.as_deref().or(source.path.as_deref()).unwrap_or(""));
        if name.is_empty() {
            name = source.name.clone();
        }
        let length = m.samples(&plan.cut, rate).unwrap_or(0);
        let mut slots = Vec::new();
        for n in 0..m.channels() {
            let clip = self.source_clip(sound(), length, ZERO_MOB, 0, 0);
            slots.push(slot(n + 1, clip, Q::int(rate), None, Some(n + 1)));
        }
        let tc_rate = source.tc_rate.unwrap_or(plan.cut.rate);
        let start = match (&source.timecode_state, source.tc_frames) {
            (TimecodeState::Embedded, Some(f)) => f,
            _ => 0,
        };
        let frames = if source.duration > Q::ZERO { source.duration.mul(tc_rate).floor() as i64 } else { 0 };
        let tc = self.timecode(frames, start, tc_rate, source.drop);
        slots.push(slot(m.channels() + 1, tc, tc_rate, None, Some(1)));
        let mut descriptor = Obj::new("ImportDescriptor");
        if let Some(p) = &source.path {
            descriptor.set("Locator", Value::Objs(vec![locator(&url(p))]));
        }
        let id = self.mob_id(&media_key_parts("physical", plan, media, &[rate.to_string()]));
        self.mob("SourceMob", &name, slots, id, vec![("EssenceDescription", Value::Obj(Box::new(descriptor)))]);
        self.physical.insert((media, rate), id);
        id
    }

    fn wave_descriptor(&mut self, rate: i64, samples: i64, summary: &[u8], url: &str) -> Obj {
        let external = self.use_def("container", definition("container", "ContainerDef_External"));
        Obj::new("WAVEDescriptor")
            .with("SampleRate", rq(Q::int(rate)))
            .with("Length", Value::Int(samples))
            .with("Summary", Value::Bytes(summary.to_vec()))
            .with("ContainerFormat", Value::Auid(external.into()))
            .with("Locator", Value::Objs(vec![locator(url)]))
    }

    fn envelope_value(&mut self, definition_auid: &'static str, points: &[(i64, f64)], length: i64) -> Obj {
        let mut values: Vec<i64> = points.iter().map(|p| (p.1 * 1e9).round() as i64).collect();
        values.sort();
        values.dedup();
        if values.len() == 1 {
            Obj::new("ConstantValue")
                .with("Definition", Value::Auid(definition_auid.into()))
                .with("Value", Value::Indirect("Rational", Box::new(ratio(points[0].1))))
        } else {
            let linear = self.use_def("interpolation", definition("interpolation", "InterpolationDef_Linear"));
            Obj::new("VaryingValue")
                .with("Definition", Value::Auid(definition_auid.into()))
                .with("Interpolation", Value::Auid(linear.into()))
                .with(
                    "PointList",
                    Value::Objs(
                        points
                            .iter()
                            .map(|&(at, v)| {
                                Obj::new("ControlPoint")
                                    .with("Time", rq(Q::new(at as i128, length as i128)))
                                    .with("Value", Value::Indirect("Rational", Box::new(ratio(v))))
                                    .with("EditHint", Value::Enum("Proportional"))
                            })
                            .collect(),
                    ),
                )
        }
    }

    fn operation(&mut self, operation: &'static str, length: i64, input: Obj, parameter: Obj) -> Obj {
        let data = self.data(sound());
        Obj::new("OperationGroup")
            .with("DataDefinition", data)
            .with("Length", Value::Int(length))
            .with("Operation", Value::Auid(operation.into()))
            .with("InputSegments", Value::Objs(vec![input]))
            .with("Parameters", Value::Objs(vec![parameter]))
    }

    fn gain(&mut self, clip: &Clip, segment: Obj) -> Obj {
        if clip.envelope.is_empty() || clip.envelope.iter().all(|(_, l)| (l - 1.0).abs() < 1e-9) {
            return segment;
        }
        let gain = self.use_def("operation", op("OperationDef_MonoAudioGain"));
        let amplitude = self.use_def("parameter", param("ParameterDef_Amplitude"));
        let p = self.envelope_value(amplitude, &clip.envelope, clip.length);
        self.operation(gain, clip.length, segment, p)
    }

    fn pan(&mut self, clip: &Clip, segment: Obj) -> Obj {
        if clip.pan.is_empty() {
            return segment;
        }
        let pan = self.use_def("operation", op("OperationDef_MonoAudioPan"));
        let value = self.use_def("parameter", param("ParameterDef_Pan"));
        let p = self.envelope_value(value, &clip.pan, clip.length);
        self.operation(pan, clip.length, segment, p)
    }

    fn transition(&mut self, length: i64, cut_point: i64) -> Obj {
        let dissolve = self.use_def("operation", op("OperationDef_MonoAudioDissolve"));
        let data = self.data(sound());
        let group = Obj::new("OperationGroup")
            .with("DataDefinition", data.clone())
            .with("Length", Value::Int(length))
            .with("Operation", Value::Auid(dissolve.into()));
        Obj::new("Transition")
            .with("DataDefinition", data)
            .with("Length", Value::Int(length))
            .with("CutPoint", Value::Int(cut_point))
            .with("OperationGroup", Value::Obj(Box::new(group)))
    }

    fn filler(&mut self, length: i64) -> Obj {
        let data = self.data(sound());
        Obj::new("Filler").with("DataDefinition", data).with("Length", Value::Int(length))
    }

    fn track_pan(&mut self, value: f64, segment: Obj, length: i64) -> Obj {
        let pan = self.use_def("operation", op("OperationDef_MonoAudioPan"));
        let pv = self.use_def("parameter", param("ParameterDef_Pan"));
        let p = Obj::new("ConstantValue")
            .with("Definition", Value::Auid(pv.into()))
            .with("Value", Value::Indirect("Rational", Box::new(ratio(value))));
        self.operation(pan, length, segment, p)
    }

    fn dictionary(&mut self) -> Obj {
        let define = |class: &'static str, auid: &str| -> Obj {
            let full = crate::model::definition_name(auid).map(|(_, n)| n).unwrap_or("");
            let name = full.split_once('_').map(|(_, n)| n).unwrap_or(full);
            Obj::new(class).with("Identification", Value::Auid(auid.into())).with("Name", Value::Str(name.into()))
        };
        let mut data: BTreeSet<&str> = self.used.get("data").cloned().unwrap_or_default();
        data.insert(sound());
        let operations: BTreeSet<&str> = self.used.get("operation").cloned().unwrap_or_default();
        let dissolve = op("OperationDef_MonoAudioDissolve");
        let mut parameters: BTreeSet<&str> = self.used.get("parameter").cloned().unwrap_or_default();
        if operations.contains(dissolve) {
            parameters.insert(param("ParameterDef_Level"));
        }
        let data_defs: Vec<Obj> = data.iter().map(|a| define("DataDefinition", a)).collect();
        let param_defs: Vec<Obj> = parameters
            .iter()
            .map(|a| define("ParameterDefinition", a).with("Type", Value::Auid(RATIONAL_TYPE.into())))
            .collect();
        let mut op_defs = Vec::new();
        for a in &operations {
            let (inputs, defined): (i64, &str) = if *a == op("OperationDef_MonoAudioGain") {
                (1, param("ParameterDef_Amplitude"))
            } else if *a == op("OperationDef_MonoAudioPan") {
                (1, param("ParameterDef_Pan"))
            } else {
                (2, param("ParameterDef_Level"))
            };
            let mut o = define("OperationDefinition", a)
                .with("DataDefinition", Value::Auid(sound().into()))
                .with("NumberInputs", Value::Int(inputs))
                .with("IsTimeWarp", Value::Bool(false))
                .with("Bypass", Value::Int(1));
            if parameters.contains(defined) {
                o.set("ParametersDefined", Value::List(vec![Value::Auid(defined.into())]));
            }
            op_defs.push(o);
        }
        let mut dictionary = Obj::new("Dictionary").with("DataDefinitions", Value::Objs(data_defs));
        if !op_defs.is_empty() {
            dictionary.set("OperationDefinitions", Value::Objs(op_defs));
        }
        if !param_defs.is_empty() {
            dictionary.set("ParameterDefinitions", Value::Objs(param_defs));
        }
        if let Some(i) = self.used.get("interpolation").filter(|s| !s.is_empty()) {
            dictionary.set(
                "InterpolationDefinitions",
                Value::Objs(i.iter().map(|a| define("InterpolationDefinition", a)).collect()),
            );
        }
        if let Some(c) = self.used.get("container").filter(|s| !s.is_empty()) {
            dictionary
                .set("ContainerDefinitions", Value::Objs(c.iter().map(|a| define("ContainerDefinition", a)).collect()));
        }
        dictionary
    }
}

/// The parts the reference joins into a mob's name-based id: a tag, the media key (source id and
/// its streams) and more.
fn media_key_parts(tag: &str, plan: &Plan, media: usize, more: &[String]) -> Vec<String> {
    let m = &plan.media[media];
    let streams: Vec<String> = m.streams.iter().map(|(i, c)| format!("({i}, {c})")).collect();
    let tuple = if streams.len() == 1 { format!("({},)", streams[0]) } else { format!("({})", streams.join(", ")) };
    let mut parts = vec![tag.to_string(), plan.cut.sources[m.source].id.clone(), tuple];
    parts.extend(more.iter().cloned());
    parts
}

fn tc_label(plan: &Plan, media: usize) -> String {
    let s = &plan.cut.sources[plan.media[media].source];
    match (&s.timecode_state, &s.timecode) {
        (TimecodeState::Embedded, Some(t)) => t.clone(),
        _ => String::new(),
    }
}

/// `(master MobID, master slot, StartTime offset)` of a clip's sound, registering the master,
/// file and physical mobs the first time a sound is asked for.
struct Resolver<'s> {
    sources: Sources<'s>,
    masters: HashMap<(usize, String), [u8; 32]>,
    files: HashMap<(usize, i64), ([u8; 32], i64, i64)>,
    region_masters: HashMap<usize, [u8; 32]>,
}

impl<'s> Resolver<'s> {
    fn linked_file(
        &mut self,
        b: &mut Builder,
        media: usize,
        channel: i64,
        headers: &[Option<WavHeader>],
    ) -> ([u8; 32], i64, i64) {
        if let Some(f) = self.files.get(&(media, channel)) {
            return *f;
        }
        let plan = b.plan;
        let m = &plan.media[media];
        let source = &plan.cut.sources[m.source];
        let header = headers.get(media).and_then(|h| h.as_ref());
        let file_rate = header.map(|h| h.rate as i64).unwrap_or(m.rate);
        let physical = b.physical_mob(media, file_rate);
        let length = header.map(|h| h.samples as i64).unwrap_or_else(|| m.samples(&plan.cut, file_rate).unwrap_or(0));
        let u = source.path.as_deref().map(url).unwrap_or_default();
        let descriptor = match header {
            Some(h) if h.channels as i64 == m.channels() => b.wave_descriptor(file_rate, length, &h.summary, &u),
            _ => {
                let external = b.use_def("container", definition("container", "ContainerDef_External"));
                let mut d = Obj::new("SoundDescriptor")
                    .with("SampleRate", rq(Q::int(file_rate)))
                    .with("Length", Value::Int(length))
                    .with("AudioSamplingRate", rq(Q::int(file_rate)))
                    .with("Channels", Value::Int(m.channels()))
                    .with(
                        "QuantizationBits",
                        Value::Int(header.map(|h| h.bits as i64).filter(|b| *b > 0).unwrap_or(24)),
                    )
                    .with("ContainerFormat", Value::Auid(external.into()));
                if !u.is_empty() {
                    d.set("Locator", Value::Objs(vec![locator(&u)]));
                }
                d
            }
        };
        let clip = b.source_clip(sound(), length, physical, channel + 1, 0);
        let slots = vec![slot(1, clip, Q::int(file_rate), None, Some(channel + 1))];
        let mut name = base_name(source.path.as_deref().unwrap_or(""));
        if name.is_empty() {
            name = m.name.clone();
        }
        let id = b.mob_id(&media_key_parts("file", plan, media, &[channel.to_string()]));
        b.mob("SourceMob", &name, slots, id, vec![("EssenceDescription", Value::Obj(Box::new(descriptor)))]);
        self.files.insert((media, channel), (id, file_rate, length));
        (id, file_rate, length)
    }

    fn resolve(&mut self, b: &mut Builder, clip: &Clip) -> Result<([u8; 32], i64, i64), AafError> {
        match self.sources {
            Sources::Linked { headers } => {
                let key = (clip.media, clip.name.clone());
                if let Some(id) = self.masters.get(&key) {
                    return Ok((*id, clip.channel + 1, 0));
                }
                let plan = b.plan;
                let rate = plan.rate;
                let mut slots = Vec::new();
                for n in 0..plan.media[clip.media].channels() {
                    let (mob, file_rate, length) = self.linked_file(b, clip.media, n, headers);
                    let session_length = Q::int(length).mul(Q::int(rate)).div(Q::int(file_rate.max(1))).floor() as i64;
                    let c = b.source_clip(sound(), session_length, mob, 1, 0);
                    slots.push(slot(n + 1, c, Q::int(rate), None, Some(n + 1)));
                }
                let source = &plan.cut.sources[plan.media[clip.media].source];
                let comments = Builder::comments(&[
                    ("Original file", base_name(source.path.as_deref().unwrap_or(""))),
                    ("Source timecode", tc_label(plan, clip.media)),
                ]);
                let id = b.mob_id(&media_key_parts("master", plan, clip.media, std::slice::from_ref(&clip.name)));
                let props = if comments.is_empty() { vec![] } else { vec![("UserComments", Value::Objs(comments))] };
                b.mob("MasterMob", &clip.name, slots, id, props);
                self.masters.insert(key, id);
                Ok((id, clip.channel + 1, 0))
            }
            Sources::Consolidated { regions } => {
                let found = regions.iter().position(|r| {
                    r.media == clip.media
                        && r.first <= clip.source
                        && clip.source + clip.length <= r.first + r.length
                        && r.files.contains_key(&clip.channel)
                });
                let Some(ri) = found else {
                    return Err(AafError(format!(
                        "No consolidated region holds {} at sample {}",
                        clip.name, clip.source
                    )));
                };
                let region = &regions[ri];
                if let Some(id) = self.region_masters.get(&ri) {
                    return Ok((*id, clip.channel + 1, region.first));
                }
                let plan = b.plan;
                let rate = plan.rate;
                let physical = b.physical_mob(region.media, rate);
                let mut slots = Vec::new();
                for (&channel, file) in &region.files {
                    let descriptor = b.wave_descriptor(rate, region.length, &file.summary, &file.url);
                    let c = b.source_clip(sound(), region.length, physical, channel + 1, region.first);
                    let file_slots = vec![slot(1, c, Q::int(rate), None, Some(1))];
                    let id = b.mob_id(&media_key_parts(
                        "file",
                        plan,
                        region.media,
                        &[region.first.to_string(), channel.to_string()],
                    ));
                    b.mob(
                        "SourceMob",
                        &file.name,
                        file_slots,
                        id,
                        vec![("EssenceDescription", Value::Obj(Box::new(descriptor)))],
                    );
                    let c = b.source_clip(sound(), region.length, id, 1, 0);
                    slots.push(slot(channel + 1, c, Q::int(rate), None, Some(channel + 1)));
                }
                let source = &plan.cut.sources[plan.media[region.media].source];
                let original = base_name(source.original_path.as_deref().or(source.path.as_deref()).unwrap_or(""));
                let mut comments = Builder::comments(&[
                    ("Original file", original),
                    ("Source timecode", tc_label(plan, region.media)),
                ]);
                if comments.is_empty() {
                    comments.push(tagged("Original file", &plan.media[region.media].name));
                }
                let id = b.mob_id(&media_key_parts("master", plan, region.media, &[region.first.to_string()]));
                b.mob("MasterMob", &region.name, slots, id, vec![("UserComments", Value::Objs(comments))]);
                self.region_masters.insert(ri, id);
                Ok((id, clip.channel + 1, region.first))
            }
        }
    }
}

/// The AAF for `plan`. `picture` adds a picture guide track referencing a reference movie.
pub fn write(
    plan: &Plan,
    sources: Sources,
    picture: Option<&Picture>,
    seed: Uuid,
    when: Stamp,
    product_version: &str,
) -> Result<Vec<u8>, AafError> {
    let cut = &plan.cut;
    let mut b = Builder { plan, seed, when, mobs: Vec::new(), used: BTreeMap::new(), physical: HashMap::new() };
    let mut resolver =
        Resolver { sources, masters: HashMap::new(), files: HashMap::new(), region_masters: HashMap::new() };
    let tc = b.timecode(cut.frames, cut.tc_start, cut.rate, cut.drop);
    let mut slots = vec![slot(1, tc, cut.rate, Some("TC1"), Some(1))];
    if let Some(p) = picture {
        let clip = picture_clip(&mut b, p);
        let data = b.data(data_def("DataDef_Picture"));
        let seq = Obj::new("Sequence")
            .with("DataDefinition", data)
            .with("Length", Value::Int(p.frames))
            .with("Components", Value::Objs(vec![clip]));
        slots.push(slot(slots.len() as i64 + 1, seq, cut.rate, Some("V1"), Some(1)));
    }
    let transitions = plan.fade_mode != FadeMode::Clip;
    for track in &plan.tracks {
        let mut components: Vec<Obj> = Vec::new();
        let mut cursor = 0i64;
        for clip in &track.clips {
            let (master, master_slot, offset) = resolver.resolve(&mut b, clip)?;
            let fade_in = if transitions && clip.crossfade.is_none() { clip.fade_in } else { 0 };
            match clip.crossfade {
                Some((length, cut_point)) if !components.is_empty() && cursor - length == clip.record => {
                    components.push(b.transition(length, cut_point));
                    cursor -= length;
                }
                _ if clip.record < cursor => {
                    return Err(AafError(format!("AAF track {}: clips overlap at sample {}", track.name, clip.record)));
                }
                _ => {
                    if clip.record > cursor {
                        components.push(b.filler(clip.record - cursor));
                        cursor = clip.record;
                    }
                    if fade_in != 0 {
                        // a fade-in: a dissolve from silence, over a Filler of its own length
                        components.push(b.filler(fade_in));
                        components.push(b.transition(fade_in, 0));
                    }
                }
            }
            let mut segment = b.source_clip(sound(), clip.length, master, master_slot, clip.source - offset);
            if !transitions && clip.fade_in != 0 {
                segment.set("FadeInLength", Value::Int(clip.fade_in));
                segment.set("FadeInType", Value::Enum("FadeLinearAmp"));
            }
            if !transitions && clip.fade_out != 0 {
                segment.set("FadeOutLength", Value::Int(clip.fade_out));
                segment.set("FadeOutType", Value::Enum("FadeLinearAmp"));
            }
            let gained = b.gain(clip, segment);
            components.push(b.pan(clip, gained));
            cursor += clip.length;
            if transitions && clip.fade_out != 0 {
                // a fade-out: a dissolve to silence
                components.push(b.transition(clip.fade_out, clip.fade_out));
                components.push(b.filler(clip.fade_out));
            }
        }
        if cursor < plan.length {
            components.push(b.filler(plan.length - cursor));
            cursor = plan.length;
        }
        let data = b.data(sound());
        let sequence = Obj::new("Sequence")
            .with("DataDefinition", data)
            .with("Length", Value::Int(cursor))
            .with("Components", Value::Objs(components));
        let segment = match track.pan {
            Some(p) => b.track_pan(p, sequence, cursor),
            None => sequence,
        };
        slots.push(slot(slots.len() as i64 + 1, segment, Q::int(plan.rate), Some(&track.name), Some(track.number)));
    }
    let composition = Obj::new("CompositionMob")
        .with("MobID", Value::MobId(b.mob_id(&["composition".into(), cut.name.clone()])))
        .with("Name", Value::Str(cut.name.clone()))
        .with("Slots", Value::Objs(slots))
        .with("LastModified", when.value())
        .with("CreationTime", when.value())
        .with("UsageCode", Value::Auid(USAGE_TOP_LEVEL.into()));
    let dictionary = b.dictionary();
    let mut mobs = vec![composition];
    mobs.append(&mut b.mobs);
    let mut version = product_version.split('.').map(|p| p.parse::<i64>().unwrap_or(0));
    let (major, minor) = (version.next().unwrap_or(0), version.next().unwrap_or(0));
    let identification = Obj::new("Identification")
        .with("CompanyName", Value::Str("Splice".into()))
        .with("ProductName", Value::Str("Splice".into()))
        .with("ProductVersionString", Value::Str(product_version.into()))
        .with(
            "ProductVersion",
            Value::Record(vec![
                Value::Int(major),
                Value::Int(minor),
                Value::Int(0),
                Value::Int(0),
                Value::Enum("VersionReleased"),
            ]),
        )
        .with("ProductID", Value::Auid(PRODUCT_ID.into()))
        .with("Date", when.value())
        .with("Platform", Value::Str("Splice".into()))
        .with("GenerationAUID", Value::Auid(crate::ids::text(&uuid5(&seed, "generation"))));
    let header = Obj::new("Header")
        .with("ByteOrder", Value::Int(0x4949))
        .with("LastModified", when.value())
        .with("Version", Value::Record(vec![Value::Int(1), Value::Int(1)]))
        .with("ObjectModelVersion", Value::Int(1))
        .with("OperationalPattern", Value::Auid(EDIT_PROTOCOL.into()))
        .with("IdentificationList", Value::Objs(vec![identification]))
        .with("Content", Value::Obj(Box::new(Obj::new("ContentStorage").with("Mobs", Value::Objs(mobs)))))
        .with("Dictionary", Value::Obj(Box::new(dictionary)));
    write_file(&header)
}

fn picture_clip(b: &mut Builder, picture: &Picture) -> Obj {
    let cut = &b.plan.cut;
    let (rate, tc_start, drop) = (cut.rate, cut.tc_start, cut.drop);
    let frames = picture.frames;
    let picture_def = data_def("DataDef_Picture");
    let c1 = b.source_clip(picture_def, frames, ZERO_MOB, 0, 0);
    let tc = b.timecode(frames, tc_start, rate, drop);
    let physical_id = b.mob_id(&["picture-physical".into(), picture.name.clone()]);
    b.mob(
        "SourceMob",
        &picture.name,
        vec![slot(1, c1, rate, None, Some(1)), slot(2, tc, rate, None, Some(1))],
        physical_id,
        vec![(
            "EssenceDescription",
            Value::Obj(Box::new(
                Obj::new("ImportDescriptor").with("Locator", Value::Objs(vec![locator(&picture.url)])),
            )),
        )],
    );
    // AS-01 6.9: a file SourceMob names its container
    let external = b.use_def("container", definition("container", "ContainerDef_External"));
    let descriptor = Obj::new("CDCIDescriptor")
        .with("SampleRate", rq(rate))
        .with("Length", Value::Int(frames))
        .with("StoredWidth", Value::Int(picture.width))
        .with("StoredHeight", Value::Int(picture.height))
        .with("FrameLayout", Value::Enum("FullFrame"))
        .with("VideoLineMap", Value::List(vec![Value::Int(0), Value::Int(0)]))
        .with("ImageAspectRatio", rq(Q::new(picture.width as i128, picture.height.max(1) as i128)))
        .with("ComponentWidth", Value::Int(8))
        .with("HorizontalSubsampling", Value::Int(2))
        .with("ContainerFormat", Value::Auid(external.into()))
        .with("Locator", Value::Objs(vec![locator(&picture.url)]));
    let c2 = b.source_clip(picture_def, frames, physical_id, 1, 0);
    let file_id = b.mob_id(&["picture-file".into(), picture.name.clone()]);
    b.mob(
        "SourceMob",
        &picture.name,
        vec![slot(1, c2, rate, None, Some(1))],
        file_id,
        vec![("EssenceDescription", Value::Obj(Box::new(descriptor)))],
    );
    let c3 = b.source_clip(picture_def, frames, file_id, 1, 0);
    let master_id = b.mob_id(&["picture-master".into(), picture.name.clone()]);
    b.mob("MasterMob", &picture.name, vec![slot(1, c3, rate, None, Some(1))], master_id, vec![]);
    b.source_clip(picture_def, frames, master_id, 1, 0)
}
