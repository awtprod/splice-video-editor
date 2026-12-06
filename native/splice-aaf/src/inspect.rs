//! An AAF's top-level composition read back as plain data: the timecode, every sound (and
//! picture) track with its clips at their record positions, gain, pan, fades and transitions, and
//! each clip's mob chain resolved (master, file and physical source mobs, descriptors, locators,
//! source timecode). Mirrors what the reference's tests read with pyaaf2 (`tests/aaf_reader.py`),
//! and is what [`crate::import`] builds a project from.

use std::collections::HashMap;

use serde_json::{Value as Json, json};

use crate::model::definition_name;
use crate::objects::AafError;
use crate::reader::Aaf;

#[derive(Clone, Debug, PartialEq)]
pub enum Param {
    Constant((i32, i32)),
    /// `[(time, value)]` and the interpolation definition.
    Varying(Vec<((i32, i32), (i32, i32))>, String),
}

#[derive(Clone, Debug, Default)]
pub struct Chain {
    pub master: String,
    pub master_id: [u8; 32],
    pub master_comments: Vec<(String, String)>,
    /// The master slot's SourceClip start in the file mob, and the master slot's rate.
    pub master_start: i64,
    pub master_rate: (i32, i32),
    pub file: String,
    pub file_id: [u8; 32],
    pub descriptor: String,
    pub locators: Vec<String>,
    pub file_rate: (i32, i32),
    pub file_length: i64,
    pub summary: Option<Vec<u8>>,
    pub container: Option<String>,
    pub file_physical_track: Option<i64>,
    pub file_slots: usize,
    /// Channels the file descriptor says (SoundDescriptor `Channels`), if any.
    pub file_channels: Option<i64>,
    pub physical: Option<String>,
    pub physical_descriptor: Option<String>,
    pub physical_locators: Vec<String>,
    pub physical_slot: Option<i64>,
    pub physical_start: Option<i64>,
    pub physical_rate: Option<(i32, i32)>,
    /// Sound slots of the physical source (its channel count).
    pub physical_channels: usize,
    pub source_timecode: Option<(i64, i64, bool, (i32, i32))>,
}

#[derive(Clone, Debug)]
pub struct Clip {
    pub record: i64,
    pub length: i64,
    pub start: i64,
    pub slot: i64,
    pub gain: Option<Param>,
    pub pan: Option<Param>,
    pub fade_in: i64,
    pub fade_out: i64,
    pub fade_in_property: Option<i64>,
    pub fade_out_property: Option<i64>,
    pub chain: Option<Chain>,
}

#[derive(Clone, Debug)]
pub struct Transition {
    pub at: i64,
    pub length: i64,
    pub kind: &'static str,
    pub cut: i64,
    pub operation: String,
}

#[derive(Clone, Debug)]
pub struct Track {
    pub name: String,
    pub number: Option<i64>,
    pub rate: (i32, i32),
    pub slot: i64,
    pub length: i64,
    pub kind: String,
    pub clips: Vec<Clip>,
    pub transitions: Vec<Transition>,
    pub pan: Option<Param>,
    /// Components this reader skipped (effects it does not model), by class.
    pub skipped: Vec<String>,
}

pub type CompositionTimecode = (i64, i64, bool, (i32, i32), i64);

#[derive(Clone, Debug)]
pub struct Composition {
    pub name: String,
    /// `(start, fps, drop, edit rate, length)` of the composition's Timecode.
    pub timecode: Option<CompositionTimecode>,
    pub tracks: Vec<Track>,
    pub picture: Vec<Track>,
    pub warnings: Vec<String>,
}

fn kind_of(aaf: &Aaf, o: usize) -> String {
    let Some(a) = aaf.auid(o, "DataDefinition") else { return "Unknown".into() };
    match definition_name(&a).map(|(_, n)| n) {
        Some(n) if n.contains("Sound") => "Sound".into(),
        Some(n) if n.contains("Picture") => "Picture".into(),
        Some(n) if n.contains("Timecode") => "Timecode".into(),
        Some(n) => n.trim_start_matches("DataDef_").to_string(),
        None => "Unknown".into(),
    }
}

fn param(aaf: &Aaf, p: usize) -> Option<Param> {
    if aaf.is_a(p, "ConstantValue") {
        return aaf.indirect_rational(p, "Value").map(Param::Constant);
    }
    if aaf.is_a(p, "VaryingValue") {
        let interpolation = aaf.auid(p, "Interpolation").unwrap_or_default();
        let points = aaf
            .objs(p, "PointList")
            .into_iter()
            .filter_map(|c| Some((aaf.rational(c, "Time")?, aaf.indirect_rational(c, "Value")?)))
            .collect();
        return Some(Param::Varying(points, interpolation));
    }
    None
}

fn op_name(aaf: &Aaf, group: usize) -> String {
    aaf.auid(group, "Operation")
        .and_then(|a| definition_name(&a).map(|(_, n)| n.trim_start_matches("OperationDef_").to_string()))
        .unwrap_or_default()
}

/// The mob chain under a composition SourceClip (master → file → physical).
fn chain(aaf: &Aaf, mobs: &HashMap<[u8; 32], usize>, clip: usize) -> Option<Chain> {
    let master = *mobs.get(&aaf.mob_id(clip, "SourceID")?)?;
    let slot_id = aaf.uint(clip, "SourceMobSlotID")?;
    let master_slot = aaf.objs(master, "Slots").into_iter().find(|&s| aaf.uint(s, "SlotID") == Some(slot_id))?;
    let mut reference = aaf.obj(master_slot, "Segment")?;
    if !aaf.is_a(reference, "SourceClip") {
        reference = *aaf.objs(reference, "Components").first()?;
    }
    let mut c = Chain {
        master: aaf.string(master, "Name").unwrap_or_default(),
        master_id: aaf.mob_id(master, "MobID").unwrap_or([0; 32]),
        master_comments: aaf
            .objs(master, "UserComments")
            .into_iter()
            .filter_map(|t| Some((aaf.string(t, "Name")?, aaf.indirect_string(t, "Value").unwrap_or_default())))
            .collect(),
        master_start: aaf.int(reference, "StartTime").unwrap_or(0),
        master_rate: aaf.rational(master_slot, "EditRate").unwrap_or((0, 1)),
        ..Chain::default()
    };
    let file = *mobs.get(&aaf.mob_id(reference, "SourceID")?)?;
    let file_slot_id = aaf.uint(reference, "SourceMobSlotID")?;
    let file_slots = aaf.objs(file, "Slots");
    let file_slot = file_slots.iter().copied().find(|&s| aaf.uint(s, "SlotID") == Some(file_slot_id))?;
    let descriptor = aaf.obj(file, "EssenceDescription")?;
    c.file = aaf.string(file, "Name").unwrap_or_default();
    c.file_id = aaf.mob_id(file, "MobID").unwrap_or([0; 32]);
    c.file_slots = file_slots.len();
    c.descriptor = aaf.class(descriptor).to_string();
    c.locators = aaf.objs(descriptor, "Locator").into_iter().filter_map(|l| aaf.string(l, "URLString")).collect();
    c.file_rate = aaf.rational(file_slot, "EditRate").unwrap_or((0, 1));
    c.file_length = aaf.int(descriptor, "Length").unwrap_or(0);
    c.summary = aaf.data(descriptor, "Summary").map(<[u8]>::to_vec);
    c.container = aaf
        .auid(descriptor, "ContainerFormat")
        .map(|a| definition_name(&a).map(|(_, n)| n.trim_start_matches("ContainerDef_").to_string()).unwrap_or(a));
    c.file_physical_track = aaf.uint(file_slot, "PhysicalTrackNumber");
    c.file_channels = aaf.uint(descriptor, "Channels");
    let file_clip = aaf.obj(file_slot, "Segment").filter(|&s| aaf.is_a(s, "SourceClip"));
    if let Some(fc) = file_clip
        && let Some(physical) = aaf.mob_id(fc, "SourceID").and_then(|id| mobs.get(&id).copied())
    {
        let pslot_id = aaf.uint(fc, "SourceMobSlotID");
        c.physical = aaf.string(physical, "Name");
        c.physical_slot = pslot_id;
        c.physical_start = aaf.int(fc, "StartTime");
        if let Some(pd) = aaf.obj(physical, "EssenceDescription") {
            c.physical_descriptor = Some(aaf.class(pd).to_string());
            c.physical_locators =
                aaf.objs(pd, "Locator").into_iter().filter_map(|l| aaf.string(l, "URLString")).collect();
        }
        for s in aaf.objs(physical, "Slots") {
            let Some(seg) = aaf.obj(s, "Segment") else { continue };
            if aaf.is_a(seg, "Timecode") && c.source_timecode.is_none() {
                c.source_timecode = Some((
                    aaf.int(seg, "Start").unwrap_or(0),
                    aaf.int(seg, "FPS").unwrap_or(0),
                    aaf.int(seg, "Drop").unwrap_or(0) != 0,
                    aaf.rational(s, "EditRate").unwrap_or((0, 1)),
                ));
            } else if kind_of(aaf, seg) == "Sound" {
                c.physical_channels += 1;
            }
            if Some(aaf.uint(s, "SlotID").unwrap_or(-1)) == pslot_id {
                c.physical_rate = aaf.rational(s, "EditRate");
            }
        }
    }
    Some(c)
}

/// Reads the top-level composition of `aaf` (the CompositionMob with usage TopLevel, else the
/// only CompositionMob).
pub fn composition(aaf: &Aaf) -> Result<Composition, AafError> {
    let mobs_list = aaf.content_mobs();
    let mut mobs = HashMap::new();
    for &m in &mobs_list {
        if let Some(id) = aaf.mob_id(m, "MobID") {
            mobs.insert(id, m);
        }
    }
    let compositions: Vec<usize> = mobs_list.iter().copied().filter(|&m| aaf.is_a(m, "CompositionMob")).collect();
    let top: Vec<usize> = compositions
        .iter()
        .copied()
        .filter(|&m| aaf.auid(m, "UsageCode").as_deref() == Some(crate::writer::USAGE_TOP_LEVEL))
        .collect();
    let comp = match (top.as_slice(), compositions.as_slice()) {
        ([one], _) => *one,
        ([], [one]) => *one,
        ([], []) => return Err(AafError("the AAF holds no composition".into())),
        _ => *top.first().or(compositions.first()).ok_or_else(|| AafError("no composition".into()))?,
    };
    let mut out = Composition {
        name: aaf.string(comp, "Name").unwrap_or_default(),
        timecode: None,
        tracks: Vec::new(),
        picture: Vec::new(),
        warnings: Vec::new(),
    };
    if top.len() + usize::from(top.is_empty()) * compositions.len() > 1 {
        out.warnings.push("The AAF holds several top-level compositions; the first was read.".into());
    }
    for slot in aaf.objs(comp, "Slots") {
        let Some(mut segment) = aaf.obj(slot, "Segment") else { continue };
        let rate = aaf.rational(slot, "EditRate").unwrap_or((0, 1));
        if aaf.is_a(segment, "Timecode") {
            out.timecode = Some((
                aaf.int(segment, "Start").unwrap_or(0),
                aaf.int(segment, "FPS").unwrap_or(0),
                aaf.int(segment, "Drop").unwrap_or(0) != 0,
                rate,
                aaf.int(segment, "Length").unwrap_or(0),
            ));
            continue;
        }
        let mut track_pan = None;
        // a track-based pan (or other single-input effect) wraps the whole sequence
        while aaf.is_a(segment, "OperationGroup") && aaf.objs(segment, "InputSegments").len() == 1 {
            if op_name(aaf, segment) == "MonoAudioPan" {
                track_pan = aaf.objs(segment, "Parameters").first().and_then(|&p| param(aaf, p));
            }
            segment = aaf.objs(segment, "InputSegments")[0];
        }
        let components = if aaf.is_a(segment, "Sequence") { aaf.objs(segment, "Components") } else { vec![segment] };
        let mut track = Track {
            name: aaf.string(slot, "SlotName").unwrap_or_default(),
            number: aaf.uint(slot, "PhysicalTrackNumber"),
            rate,
            slot: aaf.uint(slot, "SlotID").unwrap_or(0),
            length: aaf.int(segment, "Length").unwrap_or(0),
            kind: kind_of(aaf, segment),
            clips: Vec::new(),
            transitions: Vec::new(),
            pan: track_pan,
            skipped: Vec::new(),
        };
        let mut position = 0i64;
        let mut pending_fade_in: Option<i64> = None;
        for (index, &component) in components.iter().enumerate() {
            let length = aaf.int(component, "Length").unwrap_or(0).max(0);
            if aaf.is_a(component, "Transition") {
                let before = index.checked_sub(1).map(|i| components[i]);
                let after = components.get(index + 1).copied();
                let filler_before = before.is_some_and(|b| aaf.is_a(b, "Filler"));
                let filler_after = after.is_some_and(|a| aaf.is_a(a, "Filler"));
                let kind = if filler_before {
                    "fade_in"
                } else if filler_after {
                    "fade_out"
                } else {
                    "crossfade"
                };
                position -= length;
                let operation = aaf.obj(component, "OperationGroup").map(|g| op_name(aaf, g)).unwrap_or_default();
                track.transitions.push(Transition {
                    at: position,
                    length,
                    kind,
                    cut: aaf.int(component, "CutPoint").unwrap_or(0),
                    operation,
                });
                match kind {
                    "fade_in" => pending_fade_in = Some(length),
                    "fade_out" => {
                        if let Some(last) = track.clips.last_mut() {
                            last.fade_out = length;
                        }
                    }
                    _ => {}
                }
                continue;
            }
            if aaf.is_a(component, "Filler") {
                position += length;
                continue;
            }
            let (mut gain, mut pan) = (None, None);
            let mut inner = component;
            let mut depth = 0;
            while aaf.is_a(inner, "OperationGroup") && depth < 16 {
                depth += 1;
                let name = op_name(aaf, inner);
                let first_param = aaf.objs(inner, "Parameters").first().and_then(|&p| param(aaf, p));
                match name.as_str() {
                    "MonoAudioGain" => gain = first_param,
                    "MonoAudioPan" => pan = first_param,
                    other => track.skipped.push(format!("operation {other}")),
                }
                match aaf.objs(inner, "InputSegments").first() {
                    Some(&next) => inner = next,
                    None => break,
                }
            }
            if !aaf.is_a(inner, "SourceClip") {
                track.skipped.push(aaf.class(inner).to_string());
                position += length;
                continue;
            }
            track.clips.push(Clip {
                record: position,
                length,
                start: aaf.int(inner, "StartTime").unwrap_or(0),
                slot: aaf.uint(inner, "SourceMobSlotID").unwrap_or(0),
                gain,
                pan,
                fade_in: pending_fade_in.take().unwrap_or(0),
                fade_out: 0,
                fade_in_property: aaf.int(inner, "FadeInLength"),
                fade_out_property: aaf.int(inner, "FadeOutLength"),
                chain: chain(aaf, &mobs, inner),
            });
            position += length;
        }
        if track.kind == "Sound" {
            out.tracks.push(track);
        } else {
            out.picture.push(track);
        }
    }
    Ok(out)
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn param_json(p: &Option<Param>) -> Json {
    match p {
        None => Json::Null,
        Some(Param::Constant((n, d))) => json!(["constant", [n, d]]),
        Some(Param::Varying(points, interp)) => {
            json!([
                "varying",
                points.iter().map(|((tn, td), (vn, vd))| json!([[tn, td], [vn, vd]])).collect::<Vec<_>>(),
                interp
            ])
        }
    }
}

/// The composition as JSON (the `inspect` command's output).
pub fn to_json(c: &Composition) -> Json {
    let track = |t: &Track| {
        json!({
            "name": t.name, "number": t.number, "rate": [t.rate.0, t.rate.1], "slot": t.slot, "length": t.length,
            "kind": t.kind, "pan": param_json(&t.pan), "skipped": t.skipped,
            "transitions": t.transitions.iter().map(|x| json!({"at": x.at, "length": x.length, "kind": x.kind, "cut": x.cut, "operation": x.operation})).collect::<Vec<_>>(),
            "clips": t.clips.iter().map(|k| {
                let ch = k.chain.as_ref();
                json!({
                    "record": k.record, "length": k.length, "start": k.start, "slot": k.slot,
                    "gain": param_json(&k.gain), "pan": param_json(&k.pan), "fade_in": k.fade_in, "fade_out": k.fade_out,
                    "fade_in_property": k.fade_in_property, "fade_out_property": k.fade_out_property,
                    "chain": ch.map(|c| json!({
                        "master": c.master, "master_id": hex(&c.master_id), "master_start": c.master_start,
                        "master_rate": [c.master_rate.0, c.master_rate.1],
                        "master_comments": c.master_comments.iter().map(|(n, v)| json!([n, v])).collect::<Vec<_>>(),
                        "file": c.file, "file_id": hex(&c.file_id), "descriptor": c.descriptor, "locators": c.locators,
                        "file_rate": [c.file_rate.0, c.file_rate.1], "file_length": c.file_length,
                        "summary": c.summary.as_ref().map(|s| hex(s)), "container": c.container,
                        "file_physical_track": c.file_physical_track, "file_slots": c.file_slots,
                        "physical": c.physical, "physical_descriptor": c.physical_descriptor,
                        "physical_locators": c.physical_locators, "physical_slot": c.physical_slot,
                        "physical_start": c.physical_start,
                        "source_timecode": c.source_timecode.map(|(s, f, d, r)| json!([s, f, d, [r.0, r.1]])),
                    })),
                })
            }).collect::<Vec<_>>(),
        })
    };
    json!({
        "name": c.name,
        "timecode": c.timecode.map(|(s, f, d, r, l)| json!([s, f, d, [r.0, r.1], l])),
        "tracks": c.tracks.iter().map(track).collect::<Vec<_>>(),
        "picture": c.picture.iter().map(track).collect::<Vec<_>>(),
        "warnings": c.warnings,
    })
}
