//! Save a Splice project back into the Premiere project it came from (premiere.py
//! `save_project`, the path with `premiereOriginal`): the original object graph is edited in
//! place, so everything Splice does not represent stays exactly as Premiere wrote it.
//!
//! Ported: sequence name, start timecode and drop-frame display, track lock/sync lock/hidden,
//! audio track gain/pan/mute and camera-track gain, sequence markers (add, edit, remove),
//! caption timing and removal, clip timing (start, end, in, out), track moves, speed and
//! reverse, enable, deletion, links (kept, removed or made), media relinks, and the effects
//! `premiere_effects` maps (Lumetri, Splice brightness, volume, motion, opacity, their
//! keyframes and clip fades), components attached from the same templates.
//!
//! Refused with a message, never dropped: new projects (no original), new media, new clips and
//! titles, new or changed transitions, new captions and caption text/style edits, title style
//! edits that rewrite the styled-text payload, moving media between bins, retimed fades.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::Read;

use base64::Engine;
use serde_json::{Map, Value as Json};

use super::document::Document;
use super::model::{self, Graph, TICKS_PER_SECOND, TrackItem, View, secs, ticks_of};
use super::params::{Param, Value};
use super::read::{DROP_FRAME_DISPLAY, MARKER_COLORS, MARKER_PACKED, TRANSITIONS, static_audio_value};
use crate::cli::Roots;
use crate::py;
use crate::xml::Element;
use crate::{Error, Result};

const NOT_PORTED: &str = "is not ported to the native Premiere writer yet; save from the reference application";

fn refuse<T>(what: &str) -> Result<T> {
    Err(Error::invalid(format!("{what} {NOT_PORTED}.")))
}

fn num(v: Option<&Json>, default: f64) -> Result<f64> {
    py::float_of(v, default).ok_or_else(|| Error::invalid("could not convert value to float"))
}

fn s<'a>(m: &'a Map<String, Json>, k: &str) -> Option<&'a str> {
    m.get(k).and_then(Json::as_str)
}

struct Ed {
    doc: Document,
    g: Graph,
    seq: usize,
}

impl Ed {
    fn view(&self) -> View<'_> {
        View { doc: &self.doc, g: &self.g }
    }

    fn obj(&mut self, i: usize) -> &mut Element {
        &mut self.doc.root.children[i]
    }

    fn sequence(&self) -> &model::Sequence {
        &self.g.sequences[self.seq]
    }

    fn bag_write(&mut self, key: &str, value: &str) -> Result<()> {
        const ORDER: [&str; 9] = [
            "MZ.InPoint",
            "MZ.OutPoint",
            "MZ.ZeroPoint",
            "AMM.CurrentSolo",
            "TL.SQAVDividerPosition",
            "MZ.WorkInPoint",
            "MZ.WorkOutPoint",
            "MZ.EditLine",
            "MZ.Sequence.VideoTimeDisplayFormat",
        ];
        const CREATABLE: [&str; 6] =
            ["MZ.InPoint", "MZ.OutPoint", "MZ.ZeroPoint", "MZ.WorkInPoint", "MZ.WorkOutPoint", "MZ.EditLine"];
        let elem = self.sequence().elem;
        let seq = self.obj(elem);
        let Some(props) = seq.find_mut("Node/Properties") else {
            return Err(Error::invalid("sequence has no property bag"));
        };
        if let Some(e) = props.find_mut(key) {
            e.text = Some(value.to_string());
            return Ok(());
        }
        if !CREATABLE.contains(&key) {
            return Err(Error::invalid(format!("sequence has no {key} property")));
        }
        let at = ORDER.iter().position(|k| *k == key).unwrap_or(0);
        let anchor = ORDER[at + 1..].iter().find(|t| props.find(t).is_some()).map(|t| t.to_string());
        match anchor {
            Some(a) => props.insert_leaf_before(&a, key, value)?,
            None => props.append_child(Element::leaf(key, value), None),
        }
        Ok(())
    }

    /// The `OriginalDuration` caches of sequence sources that play this sequence only grow.
    fn grow_source_duration(&mut self) -> Result<()> {
        let v = self.view();
        let s = self.sequence();
        let content = v.sequence_end(s)?;
        if content == 0 {
            return Ok(());
        }
        let uid = v.obj(s.elem).get("ObjectUID").map(str::to_string);
        let targets: Vec<usize> = (0..self.doc.root.children.len())
            .filter(|&i| !self.doc.is_removed(i))
            .filter(|&i| {
                let e = &self.doc.root.children[i];
                e.tag.ends_with("SequenceSource")
                    && e.find("SequenceSource/Sequence").and_then(|r| r.get("ObjectURef")).map(str::to_string) == uid
            })
            .collect();
        for i in targets {
            if let Some(d) = self.obj(i).find_mut("OriginalDuration") {
                let current: i64 = d.text_str().trim().parse().unwrap_or(0);
                if current < content {
                    d.text = Some(content.to_string());
                }
            }
        }
        Ok(())
    }

    fn set_clip_time(&mut self, item: usize, tag: &str, ticks: i64) -> Result<()> {
        let ti = self
            .obj(item)
            .find_mut("ClipTrackItem/TrackItem")
            .ok_or_else(|| Error::invalid("missing <ClipTrackItem/TrackItem>"))?;
        match ti.find_mut(tag) {
            Some(e) => e.text = Some(ticks.to_string()),
            None if tag == "Start" => ti.insert_leaf_before("End", "Start", &ticks.to_string())?,
            None => return Err(Error::invalid(format!("missing <{tag}> element"))),
        }
        self.grow_source_duration()
    }

    fn write_source_ticks(&mut self, clip: usize, tag: &str, ticks: i64, anchors: &[&str]) -> Result<()> {
        let core = self.obj(clip).find_mut("Clip").ok_or_else(|| Error::invalid("missing <Clip> element"))?;
        let speed = match core.find_text("PlaybackSpeed") {
            Some(t) if !t.is_empty() => model::py_float(t)?,
            _ => 1.0,
        };
        let mut raw = model::round_half_even(ticks as f64 * speed) as i64;
        let read = |r: i64| (r as f64 / speed).trunc() as i64;
        let mut guard = 0;
        while read(raw) < ticks && guard < 1_000_000 {
            raw += 1;
            guard += 1;
        }
        while raw > 0 && read(raw - 1) >= ticks && guard < 2_000_000 {
            raw -= 1;
            guard += 1;
        }
        if let Some(e) = core.find_mut(tag) {
            e.text = Some(raw.to_string());
            return Ok(());
        }
        for a in anchors {
            if core.find(a).is_some() {
                return Ok(core.insert_leaf_before(a, tag, &raw.to_string())?);
            }
        }
        Err(Error::invalid(format!("cannot create <{tag}>: no known anchor present")))
    }

    fn remove_object(&mut self, i: usize) -> Result<()> {
        self.doc.remove_object_at(i)
    }

    /// Objects reachable from `seeds` that nothing else references (`owned_objects`).
    fn owned(&self, seeds: &[usize]) -> Vec<usize> {
        let doc = &self.doc;
        let n = doc.root.children.len();
        let mut targets: Vec<Vec<usize>> = vec![vec![]; n];
        let mut referrers: Vec<HashSet<usize>> = vec![HashSet::new(); n];
        for (i, top) in doc.root.children.iter().enumerate() {
            if doc.is_removed(i) {
                continue;
            }
            for node in top.iter() {
                let t = node
                    .get("ObjectRef")
                    .and_then(|r| doc.index_of_id(r))
                    .or_else(|| node.get("ObjectURef").and_then(|r| doc.index_of_uid(r)));
                if let Some(t) = t.filter(|&t| t != i) {
                    referrers[t].insert(i);
                    targets[i].push(t);
                }
            }
        }
        let mut deleted: BTreeSet<usize> = seeds.iter().copied().collect();
        loop {
            let mut changed = false;
            for d in deleted.clone() {
                for &t in &targets[d] {
                    if deleted.contains(&t) {
                        continue;
                    }
                    if referrers[t].iter().all(|r| deleted.contains(r)) {
                        deleted.insert(t);
                        changed = true;
                    }
                }
            }
            if !changed {
                break;
            }
        }
        deleted.into_iter().collect()
    }

    fn detach_track_item_ref(&mut self, track: usize, object_id: &str, container: &str) {
        let t = self.obj(track);
        let Some(items) = t.find_mut(&format!("ClipTrack/{container}/TrackItems")) else { return };
        if let Some(i) =
            items.children.iter().position(|r| r.tag == "TrackItem" && r.get("ObjectRef") == Some(object_id))
        {
            items.remove_child_at(i);
        }
        if items.children.is_empty() {
            if let Some(c) = t.find_mut(&format!("ClipTrack/{container}")) {
                c.remove_named("TrackItems");
            }
        } else {
            for (n, r) in items.children.iter_mut().filter(|r| r.tag == "TrackItem").enumerate() {
                r.set("Index", &n.to_string());
            }
        }
    }

    fn add_track_item_ref(&mut self, track: usize, object_id: &str) -> Result<()> {
        let t = self.obj(track);
        let ci = t.find_mut("ClipTrack/ClipItems").ok_or_else(|| Error::invalid("track has no ClipItems container"))?;
        let mut entry = Element::new("TrackItem");
        entry.attrs = vec![("Index".into(), "0".into()), ("ObjectRef".into(), object_id.into())];
        match ci.find_mut("TrackItems") {
            None => {
                let base = ci.text.clone().unwrap_or_else(|| "\n\t\t\t\t".into());
                let mut items = Element::new("TrackItems");
                items.set("Version", "1");
                items.text = Some(format!("{base}\t"));
                entry.tail = Some(base);
                items.children.push(entry);
                ci.insert_before("MediaType", items)?;
            }
            Some(items) => {
                entry.set("Index", &items.children.len().to_string());
                items.append_child(entry, Some("\n\t\t\t\t\t"));
            }
        }
        Ok(())
    }

    fn remove_transition(&mut self, track_pos: (bool, usize), transition: usize) -> Result<()> {
        let track = self.track(track_pos).elem;
        let Some(id) = self.doc.root.children[transition].get("ObjectID").map(str::to_string) else { return Ok(()) };
        self.detach_track_item_ref(track, &id, "TransitionItems");
        let clips: Vec<usize> = self.track(track_pos).clips.iter().map(|c| c.elem).collect();
        for c in clips {
            if let Some(core) = self.obj(c).find_mut("ClipTrackItem") {
                for tag in ["HeadTransition", "TailTransition"] {
                    if let Some(i) =
                        core.children.iter().position(|e| e.tag == tag && e.get("ObjectRef") == Some(id.as_str()))
                    {
                        core.remove_child_at(i);
                    }
                }
            }
        }
        for o in self.owned(&[transition]) {
            self.remove_object(o)?;
        }
        self.track_mut(track_pos).transitions.retain(|&t| t != transition);
        Ok(())
    }

    fn track(&self, (audio, i): (bool, usize)) -> &model::Track {
        let s = self.sequence();
        if audio { &s.audio[i] } else { &s.video[i] }
    }

    fn track_mut(&mut self, (audio, i): (bool, usize)) -> &mut model::Track {
        let seq = self.seq;
        let s = &mut self.g.sequences[seq];
        if audio { &mut s.audio[i] } else { &mut s.video[i] }
    }

    fn transitions_near(&self, track: (bool, usize), at: f64, tolerance: f64) -> Result<Vec<usize>> {
        let mut out = Vec::new();
        for &t in &self.track(track).transitions {
            let e = &self.doc.root.children[t];
            let tick = |p: &str| -> Result<i64> {
                match e.find_text(p) {
                    Some(v) if !v.is_empty() => model::py_int(v),
                    _ => Ok(0),
                }
            };
            let cut = secs(tick("TransitionTrackItem/TrackItem/Start")? + tick("TransitionTrackItem/Alignment")?);
            if (cut - at).abs() < tolerance {
                out.push(t);
            }
        }
        Ok(out)
    }

    fn remove_clip(&mut self, track_pos: (bool, usize), clip_index: usize) -> Result<()> {
        let clip = self.track(track_pos).clips[clip_index].clone();
        let track = self.track(track_pos).elem;
        let id = self.doc.root.children[clip.elem].get("ObjectID").unwrap_or("").to_string();
        self.detach_track_item_ref(track, &id, "ClipItems");
        // Drop it from every link; a link left with fewer than two members goes.
        let links: Vec<usize> = (0..self.doc.root.children.len())
            .filter(|&i| !self.doc.is_removed(i) && self.doc.root.children[i].tag == "Link")
            .collect();
        for l in links {
            let le = self.obj(l);
            let Some(items) = le.find_mut("TrackItemGroup/TrackItems") else { continue };
            while let Some(i) = items.children.iter().position(|r| r.get("ObjectRef") == Some(id.as_str())) {
                items.remove_child_at(i);
            }
            if items.children.len() < 2 {
                self.remove_object(l)?;
                continue;
            }
            for (n, r) in items.children.iter_mut().enumerate() {
                r.set("Index", &n.to_string());
            }
        }
        let mut objects = vec![clip.elem, clip.subclip, clip.clip];
        if let Some(r) = self.doc.root.children[clip.elem].find("ClipTrackItem/ComponentOwner/Components") {
            objects.push(self.doc.resolve_index(r)?);
        }
        let secondaries: Vec<usize> = self.doc.root.children[clip.clip]
            .find_all("SecondaryContents/SecondaryContentItem")
            .into_iter()
            .filter_map(|r| self.doc.resolve_index(r).ok())
            .collect();
        if !secondaries.is_empty() {
            let owned = self.owned(&objects);
            for s in secondaries {
                if owned.contains(&s) && self.doc.root.children[s].get("ObjectID").is_some() {
                    objects.push(s);
                }
            }
        }
        for o in objects {
            self.remove_object(o)?;
        }
        Ok(())
    }

    fn link(&mut self, items: &[usize]) -> Result<()> {
        let ids: Vec<String> =
            items.iter().map(|&i| self.doc.root.children[i].get("ObjectID").unwrap_or("").to_string()).collect();
        let mut link = Element::new("Link");
        link.attrs = vec![
            ("ObjectID".into(), String::new()),
            ("ClassID".into(), "149d4ea5-a7d4-4b34-9bb7-16d783904bf2".into()),
            ("Version".into(), "1".into()),
        ];
        link.text = Some("\n\t\t".into());
        let mut group = Element::new("TrackItemGroup");
        group.set("Version", "1");
        group.text = Some("\n\t\t\t".into());
        group.tail = Some("\n\t".into());
        let mut list = Element::new("TrackItems");
        list.set("Version", "1");
        list.text = Some("\n\t\t\t\t".into());
        list.tail = Some("\n\t\t".into());
        for (n, id) in ids.iter().enumerate() {
            let mut e = Element::new("TrackItem");
            e.attrs = vec![("Index".into(), n.to_string()), ("ObjectRef".into(), id.clone())];
            e.tail = Some(if n + 1 < ids.len() { "\n\t\t\t\t".into() } else { "\n\t\t\t".into() });
            list.children.push(e);
        }
        group.children.push(list);
        link.children.push(group);
        let link_id = self.doc.add_object(link)?;
        let elem = self.sequence().elem;
        let container = self
            .obj(elem)
            .find_mut("PersistentGroupContainer/LinkContainer")
            .ok_or_else(|| Error::invalid("sequence has no LinkContainer"))?;
        if container.find("Links").is_none() {
            let mut links = Element::new("Links");
            links.set("Version", "1");
            container.append_child(links, None);
        }
        let links = container.find_mut("Links").expect("just made");
        let mut entry = Element::new("Link");
        entry.attrs =
            vec![("Index".into(), links.children_named("Link").count().to_string()), ("ObjectRef".into(), link_id)];
        links.append_child(entry, Some("\n\t\t\t\t"));
        Ok(())
    }
}

fn uuid4() -> String {
    use sha2::{Digest, Sha256};
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let mut h = Sha256::new();
    h.update(nanos.to_le_bytes());
    h.update(std::process::id().to_le_bytes());
    h.update(COUNTER.fetch_add(1, Ordering::Relaxed).to_le_bytes());
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        let mut b = [0u8; 16];
        if f.read_exact(&mut b).is_ok() {
            h.update(b);
        }
    }
    let mut b: [u8; 16] = h.finalize()[..16].try_into().expect("16");
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let x: String = b.iter().map(|v| format!("{v:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &x[..8], &x[8..12], &x[12..16], &x[16..20], &x[20..])
}

/// Save `data` (a reference-shaped project) to `.prproj` bytes.
pub fn save_project(data: &Json, roots: &Roots) -> Result<Vec<u8>> {
    let Some(p) = data.as_object() else { return Err(Error::invalid("Invalid project")) };
    super::audit::validate_shape(p)?;
    let empty = vec![];
    let media: &Vec<Json> = p.get("media").and_then(Json::as_array).unwrap_or(&empty);
    let clips: Vec<Map<String, Json>> = p
        .get("clips")
        .and_then(Json::as_array)
        .unwrap_or(&empty)
        .iter()
        .filter_map(|c| c.as_object().cloned())
        .collect();
    let media_by_id: HashMap<String, &Map<String, Json>> = media
        .iter()
        .filter_map(Json::as_object)
        .map(|m| {
            (
                m.get("id")
                    .map(|v| v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string()))
                    .unwrap_or_default(),
                m,
            )
        })
        .collect();
    if media_by_id.values().any(|m| py::truthy(m.get("parentMediaId"))) {
        return refuse("Saving subclips to Premiere");
    }
    let media_of =
        |c: &Map<String, Json>| c.get("mediaId").and_then(Json::as_str).and_then(|id| media_by_id.get(id)).copied();
    if clips.iter().any(|c| media_of(c).is_some_and(|m| py::truthy(m.get("multicam")))) {
        return Err(Error::invalid(
            "Flatten multicam clips on the timeline before saving to Premiere. Save a Splice project to keep the editable angles.",
        ));
    }
    let lane_of = |c: &Map<String, Json>| -> Result<(bool, i64)> {
        Ok((s(c, "type") == Some("audio"), num(c.get("track"), 1.0)? as i64))
    };
    let mut lanes: HashMap<(bool, i64), Vec<(f64, f64)>> = HashMap::new();
    for c in &clips {
        lanes.entry(lane_of(c)?).or_default().push((num(c.get("start"), f64::NAN)?, num(c.get("duration"), f64::NAN)?));
    }
    for ((_, track), mut list) in lanes {
        list.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
        if list.windows(2).any(|w| w[1].0 < w[0].0 + w[0].1 - 0.001) {
            return Err(Error::invalid(format!("Premiere track {track} contains overlapping clips")));
        }
    }
    for c in &clips {
        if py::truthy(c.get("transitionClock")) {
            return Err(Error::invalid(
                "Premiere cannot write a partially cropped transition. Save a Splice project or replace the transition.",
            ));
        }
        if c.get("color").and_then(|v| v.get("lut")).is_some_and(|l| py::truthy(Some(l))) {
            return Err(Error::invalid(
                "Premiere export cannot write imported LUTs; save a Splice project or remove the LUT",
            ));
        }
    }
    let mix = p.get("trackMix").and_then(Json::as_object).cloned().unwrap_or_default();
    if mix.values().any(|m| py::truthy(m.get("solo"))) {
        return Err(Error::invalid("Premiere export cannot write track solo; save a Splice project or disable solo"));
    }
    let used_audio: HashSet<String> = clips
        .iter()
        .filter(|c| {
            s(c, "type") == Some("audio")
                || (s(c, "type") == Some("video")
                    && c.get("embeddedAudio").map(|v| py::truthy(Some(v))).unwrap_or(true))
        })
        .map(|c| c.get("track").map(json_str).unwrap_or_default())
        .collect();
    if mix.iter().any(|(k, m)| used_audio.contains(k) && py::truthy(m.get("outputStages"))) {
        return Err(Error::invalid(
            "Premiere cannot write the cascaded nested track mix. Export the audio mix or save a Splice project.",
        ));
    }
    let original = s(p, "premiereOriginal").filter(|o| !o.is_empty());
    let Some(original) = original else {
        return refuse("Saving a new Premiere project (one not opened from a .prproj)");
    };
    if original.len() > 70 * 1024 * 1024 {
        return Err(Error::invalid("Original Premiere project is too large"));
    }
    let raw = base64::engine::general_purpose::STANDARD
        .decode(original.as_bytes())
        .map_err(|_| Error::invalid("Invalid base64-encoded original Premiere project"))?;
    let mut doc = Document::from_bytes(&raw)?;
    let g = model::parse(&mut doc)?;
    if g.sequences.is_empty() {
        return refuse("Adding a sequence to a Premiere project");
    }
    let requested_fps = num(p.get("fps"), 25.0)?;
    let width = num(p.get("width"), 1920.0)? as i64;
    let height = num(p.get("height"), 1080.0)? as i64;
    if !((16..=3840).contains(&width) && (16..=2160).contains(&height) && requested_fps.is_finite()) {
        return Err(Error::invalid("Unsupported sequence dimensions or frame rate"));
    }
    let index = num(p.get("premiereSequence"), 0.0)? as i64;
    if index < 0 || index as usize >= g.sequences.len() {
        return Err(Error::invalid("Premiere sequence is unavailable"));
    }
    // Every field the writer does not write must still read as the original does.
    let original_project = super::read::open_parsed(&doc, &g, &raw, index, &[], &super::read::OpenOptions::default())?;
    super::audit::check_unwritten(p, &original_project)?;
    let mut ed = Ed { doc, g, seq: index as usize };
    let timebase = ed.sequence().timebase.ok_or_else(|| Error::invalid("Premiere sequence has no frame rate"))?;
    {
        let v = ed.view();
        let current = v.sequence_name(ed.sequence());
        let name: String = match p.get("name") {
            Some(n) if py::truthy(Some(n)) => json_str(n),
            _ => current,
        }
        .chars()
        .take(120)
        .collect();
        let elem = ed.sequence().elem;
        match ed.obj(elem).find_mut("Name") {
            Some(e) => e.text = Some(name),
            None => return Err(Error::invalid("missing <Name> element")),
        }
        let (w, h) = ed.sequence().frame_size.unwrap_or((1920, 1080));
        if (width, height) != (w, h) || (requested_fps - TICKS_PER_SECOND as f64 / timebase as f64).abs() > 0.001 {
            return Err(Error::invalid("Changing an existing Premiere sequence format is unsupported"));
        }
    }
    write_sequence_timecode(&mut ed, p, timebase)?;
    write_track_states(&mut ed, p)?;
    let camera_mix = write_track_mix(&mut ed, &mix)?;
    write_captions(&mut ed, p, timebase)?;
    write_markers(&mut ed, p)?;
    write_clips(&mut ed, p, &clips, &media_by_id, &camera_mix, roots, requested_fps)?;
    ed.doc.finish()?;
    let bytes = ed.doc.to_bytes()?;
    // Never hand out a project that does not read back: parse it again, graph included.
    let mut check = Document::from_bytes(&bytes)
        .map_err(|e| Error::invalid(format!("The saved project does not read back ({e}); nothing was written.")))?;
    model::parse(&mut check)
        .map_err(|e| Error::invalid(format!("The saved project does not read back ({e}); nothing was written.")))?;
    Ok(bytes)
}

fn json_str(v: &Json) -> String {
    match v {
        Json::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn write_sequence_timecode(ed: &mut Ed, p: &Map<String, Json>, timebase: i64) -> Result<()> {
    let start = match p.get("startTimecode") {
        None | Some(Json::Null) => 0,
        Some(Json::Number(n)) if n.is_i64() && n.as_i64().unwrap_or(-1) >= 0 => n.as_i64().unwrap_or(0),
        Some(Json::Number(n)) if n.as_f64() == Some(0.0) => 0,
        Some(Json::Bool(false)) => 0,
        Some(Json::String(t)) if t.is_empty() => 0,
        Some(Json::String(_)) => return refuse("A start timecode written as text by an earlier build"),
        _ => return Err(Error::invalid("Invalid sequence start timecode")),
    };
    let zero = ed.view().bag_int(ed.sequence(), "MZ.ZeroPoint")?.unwrap_or(0);
    if zero != start * timebase {
        ed.bag_write("MZ.ZeroPoint", &(start * timebase).to_string())?;
    }
    if let Some((_, (drop, non_drop))) = DROP_FRAME_DISPLAY.iter().find(|(t, _)| *t == timebase) {
        let wanted = if p.get("dropFrame") != Some(&Json::Bool(false)) { *drop } else { *non_drop };
        if ed.view().bag_int(ed.sequence(), "MZ.Sequence.VideoTimeDisplayFormat")? != Some(wanted) {
            ed.bag_write("MZ.Sequence.VideoTimeDisplayFormat", &wanted.to_string())?;
        }
    }
    Ok(())
}

fn write_track_states(ed: &mut Ed, p: &Map<String, Json>) -> Result<()> {
    let states = p.get("trackState").and_then(Json::as_object).cloned().unwrap_or_default();
    let mut merged: Vec<(String, Map<String, Json>)> = Vec::new();
    for (key, state) in states {
        let Some(state) = state.as_object() else { return Err(Error::invalid("Invalid Premiere track state target")) };
        let target = match key.strip_prefix("title:") {
            Some(n) => format!("video:{n}"),
            None => key.clone(),
        };
        match merged.iter_mut().find(|(k, _)| *k == target) {
            None => merged.push((target, state.clone())),
            Some((_, cur)) => {
                let locked = py::truthy(cur.get("locked")) || py::truthy(state.get("locked"));
                let sync = cur.get("syncLocked") != Some(&Json::Bool(false))
                    && state.get("syncLocked") != Some(&Json::Bool(false));
                let hidden = py::truthy(cur.get("hidden")) || py::truthy(state.get("hidden"));
                *cur = Map::from_iter([
                    ("locked".into(), Json::Bool(locked)),
                    ("syncLocked".into(), Json::Bool(sync)),
                    ("hidden".into(), Json::Bool(hidden)),
                ]);
            }
        }
    }
    for (key, state) in merged {
        let (kind, number) =
            key.split_once(':').ok_or_else(|| Error::invalid("Invalid Premiere track state target"))?;
        let number: i64 = number.trim().parse().map_err(|_| Error::invalid("Invalid Premiere track state target"))?;
        let audio = match kind {
            "audio" => true,
            "video" => false,
            _ => return Err(Error::invalid("Invalid Premiere track state target")),
        };
        let index = if audio { -number - 1 } else { number - 1 };
        let count = if audio { ed.sequence().audio.len() } else { ed.sequence().video.len() } as i64;
        if !(0..count).contains(&index) {
            return Err(Error::invalid("Premiere track state target is unavailable"));
        }
        let pos = (audio, index as usize);
        let track = ed.track(pos).clone();
        let v = ed.view();
        let (locked, sync, muted) = (v.track_locked(&track), v.track_sync_locked(&track), v.track_muted(&track)?);
        let te = ed
            .obj(track.elem)
            .find_mut("ClipTrack/Track")
            .ok_or_else(|| Error::invalid("track has no ClipTrack/Track element"))?;
        let want_locked = py::truthy(state.get("locked"));
        if want_locked != locked {
            te.set_elided_flag("IsLocked", want_locked, "true");
        }
        let want_sync = state.get("syncLocked").map(|v| py::truthy(Some(v))).unwrap_or(true);
        if want_sync != sync {
            te.set_elided_flag("IsSyncLocked", !want_sync, "false");
        }
        let hidden = py::truthy(state.get("hidden"));
        if !audio && hidden != muted {
            te.set_elided_flag("IsMuted", hidden, "true");
        }
    }
    Ok(())
}

fn set_static_audio(ed: &mut Ed, param: Option<usize>, value: f64) -> Result<()> {
    let Some(p) = param else { return Err(Error::invalid("Premiere audio track has no editable mixer parameter")) };
    let e = ed.obj(p);
    if e.find("Keyframes").is_some() {
        return Err(Error::invalid("Keyframed Premiere track mixer automation is unsupported"));
    }
    let rendered = fmt9(value);
    let keyframe = format!("-91445760000000000,{rendered},0,0,0,0,0,0");
    match e.find_mut("StartKeyframe") {
        Some(s) => s.text = Some(keyframe),
        None => e.insert_leaf_before("Name", "StartKeyframe", &keyframe)?,
    }
    match e.find_mut("CurrentValue") {
        Some(c) => c.text = Some(rendered),
        None => e.insert_leaf_before("Name", "CurrentValue", &rendered)?,
    }
    Ok(())
}

/// Python `format(value, '.9g')`.
fn fmt9(v: f64) -> String {
    super::params_write::fmt_g(v, 9)
}

fn write_track_mix(ed: &mut Ed, mix: &Map<String, Json>) -> Result<HashMap<i64, f64>> {
    let mut camera = HashMap::new();
    for (key, m) in mix {
        let number: i64 = key.trim().parse().map_err(|_| Error::invalid("invalid literal for int()"))?;
        let (nv, na) = (ed.sequence().video.len() as i64, ed.sequence().audio.len() as i64);
        if number == 0 || number > nv || -number > na {
            return Err(Error::invalid("Premiere audio track mixer target is unavailable"));
        }
        let gain = num(m.get("gain"), 100.0)?;
        let pan = num(m.get("pan"), 0.0)?;
        if !gain.is_finite() || !(0.0..=200.0).contains(&gain) || !pan.is_finite() || !(-100.0..=100.0).contains(&pan) {
            return Err(Error::invalid("Premiere audio mixer value is out of range"));
        }
        if number > 0 {
            if pan != 0.0 {
                return Err(Error::invalid(
                    "Premiere export cannot preserve embedded camera track pan. Save a Splice working copy to keep it.",
                ));
            }
            camera.insert(number, if py::truthy(m.get("mute")) { 0.0 } else { gain / 100.0 });
            continue;
        }
        let pos = (true, (-number - 1) as usize);
        let track = ed.track(pos).clone();
        let v = ed.view();
        let volume = v.audio_param(&track, "Volume", true)?;
        let balance = v.audio_param(&track, "Balance", true)?;
        let current_gain = static_audio_value(&v, volume, 1.0)? * 100.0;
        let current_pan = (static_audio_value(&v, balance, 0.5)? - 0.5) * 200.0;
        let muted = v.track_muted(&track)?;
        let mute_param = v.audio_param(&track, "Mute", false)?;
        if (gain - current_gain).abs() > 0.0001 {
            set_static_audio(ed, volume, gain / 100.0)?;
        }
        if (pan - current_pan).abs() > 0.0001 {
            set_static_audio(ed, balance, (pan + 100.0) / 200.0)?;
        }
        let want = py::truthy(m.get("mute"));
        if want != muted {
            let Some(mp) = mute_param else { return Err(Error::invalid("audio track has no Mute parameter to set")) };
            let e = ed.obj(mp);
            if !want {
                e.remove_named("StartKeyframe");
                e.remove_named("CurrentValue");
            } else {
                const MUTE: &str = "-91445760000000000,true,0,0,0,0,0,0";
                match e.find_mut("StartKeyframe") {
                    Some(s) => s.text = Some(MUTE.into()),
                    None => e.insert_leaf_before("Name", "StartKeyframe", MUTE)?,
                }
                match e.find_mut("CurrentValue") {
                    Some(c) => c.text = Some("true".into()),
                    None => e.insert_leaf_before("Name", "CurrentValue", "true")?,
                }
            }
        }
    }
    Ok(camera)
}

fn write_captions(ed: &mut Ed, p: &Map<String, Json>, timebase: i64) -> Result<()> {
    let incoming = p.get("captions").and_then(Json::as_array).cloned().unwrap_or_default();
    let mut native: Vec<((i64, i64), usize, usize)> = Vec::new();
    for (ti, track) in ed.sequence().captions.iter().enumerate() {
        for (ci, c) in track.captions.iter().enumerate() {
            native.push(((ti as i64, ci as i64), c.elem, track.elem));
        }
    }
    let mut retained = HashSet::new();
    for item in &incoming {
        let Some(item) = item.as_object() else { continue };
        if item.get("premiereCaptionIndex").is_none_or(Json::is_null) {
            return refuse("Adding captions to a Premiere sequence");
        }
        let key = (
            item.get("premiereCaptionTrack").and_then(Json::as_i64).unwrap_or(-1),
            item.get("premiereCaptionIndex").and_then(Json::as_i64).unwrap_or(-1),
        );
        let Some(&(_, elem, _)) = native.iter().find(|(k, _, _)| *k == key) else {
            return Err(Error::invalid("Native Premiere caption reference is unavailable"));
        };
        if !retained.insert(key) {
            return Err(Error::invalid("Native Premiere caption reference is unavailable"));
        }
        let start = num(item.get("start"), 0.0)?;
        let duration = num(item.get("duration"), 0.0)?;
        if !start.is_finite() || !duration.is_finite() || start < 0.0 || duration <= 0.0 {
            return Err(Error::invalid("Caption timing is invalid"));
        }
        let e = &ed.doc.root.children[elem];
        let tick = |t: &str| {
            e.find_text(&format!("DataClipTrackItem/ClipTrackItem/TrackItem/{t}"))
                .filter(|s| !s.is_empty())
                .map(model::py_int)
                .transpose()
                .map(|v| v.unwrap_or(0))
        };
        let (cs, ce) = (tick("Start")?, tick("End")?);
        if (start - secs(cs)).abs() > 0.0001 || (duration - secs(ce - cs)).abs() > 0.0001 {
            retime_caption(ed, elem, start, duration, timebase)?;
        }
        let payload = model::text_data(&ed.doc, &ed.doc.root.children[elem])?
            .and_then(|d| ed.doc.payload_ref(d))
            .ok_or_else(|| Error::invalid("caption has no styled-text payload"))?;
        let text = super::flatbuf::decode_caption_text(&payload);
        if item.get("text").map(json_str).unwrap_or_default() != text
            && item.get("text") != Some(&Json::String(text.clone()))
        {
            return refuse("Editing Premiere caption text");
        }
        if let Some(f) = item.get("fontFamily").filter(|f| py::truthy(Some(f)))
            && json_str(f) != super::flatbuf::read_font_family(&payload)?
        {
            return refuse("Changing a Premiere caption's font");
        }
        if let Some(sz) = item.get("fontSize").filter(|v| !v.is_null())
            && (num(Some(sz), 0.0)? - super::flatbuf::read_font_size(&payload)?).abs() > 0.0001
        {
            return refuse("Changing a Premiere caption's size");
        }
        if let Some(fill) = item.get("fillColor").filter(|f| py::truthy(Some(f))) {
            let current = super::flatbuf::read_style_color(&payload, 2)?.map(py::hex_color);
            if current.as_deref() != Some(json_str(fill).to_lowercase().as_str()) {
                return refuse("Changing a Premiere caption's colour");
            }
        }
    }
    for (key, elem, track) in native {
        if retained.contains(&key) {
            continue;
        }
        let id = ed.doc.root.children[elem].get("ObjectID").unwrap_or("").to_string();
        let t = ed.obj(track);
        let items = t
            .find_mut("DataClipTrack/ClipTrack/ClipItems/TrackItems")
            .ok_or_else(|| Error::invalid("Native Premiere caption track item is unavailable"))?;
        let Some(i) = items.children.iter().position(|n| n.get("ObjectRef") == Some(id.as_str())) else {
            return Err(Error::invalid("Native Premiere caption track item is unavailable"));
        };
        items.remove_child_at(i);
        for (n, node) in items.children.iter_mut().enumerate() {
            node.set("Index", &n.to_string());
        }
    }
    Ok(())
}

fn retime_caption(ed: &mut Ed, elem: usize, start: f64, duration: f64, timebase: i64) -> Result<()> {
    let tps = TICKS_PER_SECOND as f64;
    let first = model::round_half_even(start * tps / timebase as f64) as i64 * timebase;
    let last = model::round_half_even((start + duration) * tps / timebase as f64) as i64 * timebase;
    if first < 0 || last <= first {
        return Err(Error::invalid("Caption timing must span at least one frame"));
    }
    let e = ed.obj(elem);
    let placement = e
        .find_mut("DataClipTrackItem/ClipTrackItem/TrackItem")
        .ok_or_else(|| Error::invalid("caption has no placement"))?;
    match (first, placement.find("Start").is_some()) {
        (0, true) => {
            placement.remove_named("Start");
        }
        (f, false) if f != 0 => placement.insert_leaf_before("End", "Start", &f.to_string())?,
        (f, true) => placement.find_mut("Start").expect("present").text = Some(f.to_string()),
        _ => {}
    }
    placement.find_mut("End").ok_or_else(|| Error::invalid("caption has no end"))?.text = Some(last.to_string());
    let sub_ref = ed.doc.root.children[elem]
        .find("DataClipTrackItem/ClipTrackItem/SubClip")
        .cloned()
        .ok_or_else(|| Error::invalid("caption has no subclip"))?;
    let sub = ed.doc.resolve_index(&sub_ref)?;
    let clip_ref =
        ed.doc.root.children[sub].find("Clip").cloned().ok_or_else(|| Error::invalid("caption subclip has no clip"))?;
    let clip = ed.doc.resolve_index(&clip_ref)?;
    let base = (3600 * TICKS_PER_SECOND / timebase) * timebase;
    let core = ed.obj(clip).find_mut("DataClip/Clip").ok_or_else(|| Error::invalid("caption clip has no core"))?;
    core.find_mut("InPoint").ok_or_else(|| Error::invalid("caption clip has no in point"))?.text =
        Some((base + first).to_string());
    core.find_mut("OutPoint").ok_or_else(|| Error::invalid("caption clip has no out point"))?.text =
        Some((base + last).to_string());
    Ok(())
}

fn marker_blob(e: &Element) -> Result<Map<String, Json>> {
    let text = e.find_text("DVAMarker").ok_or_else(|| Error::invalid("marker has no DVAMarker payload"))?;
    let v: Json = serde_json::from_str(if text.is_empty() { "{}" } else { text })
        .map_err(|e| Error::invalid(format!("Premiere marker is not valid JSON: {e}")))?;
    Ok(v.get("DVAMarker").and_then(Json::as_object).cloned().unwrap_or_default())
}

fn write_marker_blob(e: &mut Element, data: &Map<String, Json>) -> Result<()> {
    // Premiere writes the blob compact with alphabetical keys (json.dumps sort_keys).
    fn sorted(v: &Json) -> Json {
        match v {
            Json::Object(m) => {
                let mut keys: Vec<&String> = m.keys().collect();
                keys.sort();
                Json::Object(keys.into_iter().map(|k| (k.clone(), sorted(&m[k]))).collect())
            }
            Json::Array(a) => Json::Array(a.iter().map(sorted).collect()),
            other => other.clone(),
        }
    }
    let wrapped = sorted(&Json::Object(Map::from_iter([("DVAMarker".to_string(), Json::Object(data.clone()))])));
    let text = py_json_dumps(&wrapped);
    e.find_mut("DVAMarker").ok_or_else(|| Error::invalid("marker has no DVAMarker payload"))?.text = Some(text);
    Ok(())
}

/// `json.dumps(v, separators=(',', ':'))` with Python's default `ensure_ascii`.
fn py_json_dumps(v: &Json) -> String {
    let compact = serde_json::to_string(v).unwrap_or_default();
    let mut out = String::with_capacity(compact.len());
    for c in compact.chars() {
        if (c as u32) < 0x80 {
            out.push(c);
        } else {
            let mut buf = [0u16; 2];
            for u in c.encode_utf16(&mut buf) {
                out.push_str(&format!("\\u{u:04x}"));
            }
        }
    }
    out
}

fn write_markers(ed: &mut Ed, p: &Map<String, Json>) -> Result<()> {
    let Some(list) = p.get("markers") else { return Ok(()) };
    let list = list.as_array().cloned().unwrap_or_default();
    let existing: Vec<(String, usize)> = ed
        .sequence()
        .markers
        .iter()
        .map(|&m| {
            (
                marker_blob(&ed.doc.root.children[m])
                    .ok()
                    .and_then(|b| b.get("mMarkerID").and_then(Json::as_str).map(str::to_string))
                    .unwrap_or_default(),
                m,
            )
        })
        .collect();
    let mut retained: HashSet<String> = HashSet::new();
    for md in list {
        let Some(md) = md.as_object() else { continue };
        let identity = md.get("id").and_then(Json::as_str).unwrap_or("");
        let name = md.get("name").map(json_str).unwrap_or_else(|| "Marker".into());
        let time = num(md.get("time"), 0.0)?;
        let when = ticks_of(time)?;
        let note: String = md
            .get("note")
            .filter(|n| py::truthy(Some(n)))
            .map(json_str)
            .unwrap_or_default()
            .chars()
            .take(4000)
            .collect();
        let length = match md.get("duration") {
            Some(d) if py::truthy(Some(d)) => num(Some(d), 0.0)?,
            _ => 0.0,
        };
        let end = if length > 0.0 { ticks_of(time + length)? } else { when };
        let elem = match existing.iter().find(|(g, _)| g == identity && !identity.is_empty()) {
            Some(&(_, m)) => {
                let mut b = marker_blob(&ed.doc.root.children[m])?;
                let mut changed = false;
                if b.get("mName").and_then(Json::as_str).unwrap_or("") != name {
                    b.insert("mName".into(), Json::from(name.clone()));
                    changed = true;
                }
                let start_now = b.get("mStartTime").and_then(|t| t.get("ticks")).and_then(Json::as_i64).unwrap_or(0);
                if start_now != when {
                    b.insert("mStartTime".into(), serde_json::json!({"ticks": when}));
                    changed = true;
                }
                if b.get("mComment").and_then(Json::as_str).unwrap_or("") != note {
                    b.insert("mComment".into(), Json::from(note.clone()));
                    changed = true;
                }
                if changed {
                    write_marker_blob(ed.obj(m), &b)?;
                }
                m
            }
            None => add_marker(ed, &name, when, &note)?,
        };
        let mut b = marker_blob(&ed.doc.root.children[elem])?;
        let start = b.get("mStartTime").and_then(|t| t.get("ticks")).and_then(Json::as_i64).unwrap_or(0);
        let current_end = match b.get("mDuration").and_then(|d| d.get("ticks")).and_then(Json::as_i64) {
            Some(d) => start + d,
            None => start,
        };
        if current_end != end {
            if end < start {
                return Err(Error::invalid("end must not precede start"));
            }
            b.insert("mDuration".into(), serde_json::json!({"ticks": end - start}));
            write_marker_blob(ed.obj(elem), &b)?;
        }
        if let Some(color) = md.get("color").and_then(Json::as_str)
            && let Some(index) = MARKER_COLORS.iter().position(|c| *c == color)
        {
            let current = super::read::marker_data(&ed.doc.root.children[elem])?;
            if current.get("color").and_then(Json::as_str) != Some(color)
                || marker_color_stored(&ed.doc.root.children[elem]).is_none() && index != default_index(&b)
            {
                let mut b = marker_blob(&ed.doc.root.children[elem])?;
                let value = format!("{{\"color\":{}}}", MARKER_PACKED[index]);
                let mut cues = b.get("mCuePointList").and_then(Json::as_array).cloned().unwrap_or_default();
                match cues.iter_mut().find(|c| cue_color(c).is_some()) {
                    Some(c) => {
                        if let Some(o) = c.as_object_mut() {
                            o.insert("mValue".into(), Json::from(value));
                        }
                    }
                    None => {
                        cues.push(serde_json::json!({"mKey": format!("keywordExtDVAv1_{}", uuid4()), "mValue": value}))
                    }
                }
                b.insert("mCuePointList".into(), Json::Array(cues));
                write_marker_blob(ed.obj(elem), &b)?;
            }
        }
        let guid =
            marker_blob(&ed.doc.root.children[elem])?.get("mMarkerID").and_then(Json::as_str).unwrap_or("").to_string();
        retained.insert(guid);
    }
    for (guid, m) in existing {
        if retained.contains(&guid) {
            continue;
        }
        remove_marker(ed, m)?;
    }
    Ok(())
}

fn cue_color(cue: &Json) -> Option<i64> {
    let raw = cue.get("mValue")?.as_str()?;
    let v: Json = serde_json::from_str(raw).ok()?;
    v.get("color")?.as_i64()
}

fn marker_color_stored(e: &Element) -> Option<i64> {
    marker_blob(e).ok()?.get("mCuePointList")?.as_array()?.iter().find_map(cue_color)
}

fn default_index(b: &Map<String, Json>) -> usize {
    match b.get("mType").and_then(Json::as_str) {
        Some("Chapter") => 1,
        Some("Segmentation") => 2,
        Some("WebLink") => 3,
        _ => 0,
    }
}

fn add_marker(ed: &mut Ed, name: &str, start: i64, comments: &str) -> Result<usize> {
    let mut blob = Map::new();
    blob.insert("mMarkerID".into(), Json::from(uuid4()));
    blob.insert("mName".into(), Json::from(name));
    blob.insert("mStartTime".into(), serde_json::json!({"ticks": start}));
    blob.insert("mType".into(), Json::from("Comment"));
    if !comments.is_empty() {
        blob.insert("mComment".into(), Json::from(comments));
    }
    let guid = blob["mMarkerID"].as_str().unwrap_or("").to_string();
    let mut marker = Element::new("Marker");
    marker.attrs = vec![
        ("ObjectID".into(), String::new()),
        ("ClassID".into(), "a45508e0-3ff7-4d04-90a7-2e0dfff4c910".into()),
        ("Version".into(), "3".into()),
    ];
    marker.text = Some("\n\t\t".into());
    let mut payload = Element::new("DVAMarker");
    payload.tail = Some("\n\t".into());
    marker.children.push(payload);
    write_marker_blob(&mut marker, &blob)?;
    // The sequence's marker collection, made if absent.
    let seq = ed.sequence().elem;
    let collection = match ed.doc.root.children[seq].find("MarkerOwner/Markers").cloned() {
        Some(r) => ed.doc.resolve_index(&r)?,
        None => {
            let mut c = Element::new("Markers");
            c.attrs =
                vec![("ClassID".into(), "bee50706-b524-416c-9f03-b596ce5f6866".into()), ("Version".into(), "4".into())];
            c.text = Some("\n\t\t".into());
            let mut inner = Element::new("Markers");
            inner.set("Version", "1");
            inner.tail = Some("\n\t\t".into());
            c.children.push(inner);
            for (tag, value, tail) in [
                ("ByGUID", "byGUID", "\n\t\t"),
                ("LastMetadataState", "00000000-0000-0000-0000-000000000000", "\n\t\t"),
                ("LastContentState", "00000000-0000-0000-0000-000000000000", "\n\t"),
            ] {
                let mut e = Element::leaf(tag, value);
                e.tail = Some(tail.into());
                c.children.push(e);
            }
            let id = ed.doc.add_object(c)?;
            let mut owner = Element::new("MarkerOwner");
            owner.set("Version", "1");
            owner.text = Some("\n\t\t\t".into());
            let mut r = Element::new("Markers");
            r.set("ObjectRef", &id);
            r.tail = Some("\n\t\t".into());
            owner.children.push(r);
            ed.obj(seq).insert_before("PersistentGroupContainer", owner)?;
            ed.doc.index_of_id(&id).expect("added")
        }
    };
    let id = ed.doc.add_object(marker)?;
    let at = ed.doc.index_of_id(&id).expect("added");
    let list =
        ed.obj(collection).find_mut("Markers").ok_or_else(|| Error::invalid("marker collection has no inner list"))?;
    let indent = "\n\t\t\t";
    let mut pair = Element::new("Marker");
    pair.attrs = vec![("Version".into(), "1".into()), ("Index".into(), list.children.len().to_string())];
    pair.text = Some(format!("{indent}\t"));
    let mut first = Element::leaf("First", &guid);
    first.tail = Some(format!("{indent}\t"));
    let mut second = Element::new("Second");
    second.set("ObjectRef", &id);
    second.tail = Some(indent.into());
    pair.children.push(first);
    pair.children.push(second);
    pair.tail = Some(indent[..indent.len() - 1].into());
    if let Some(last) = list.children.last_mut() {
        last.tail = Some(indent.into());
    } else {
        list.text = Some(indent.into());
    }
    list.children.push(pair);
    let s = ed.seq;
    ed.g.sequences[s].markers.push(at);
    Ok(at)
}

fn remove_marker(ed: &mut Ed, marker: usize) -> Result<()> {
    let seq = ed.sequence().elem;
    let r = ed.doc.root.children[seq]
        .find("MarkerOwner/Markers")
        .cloned()
        .ok_or_else(|| Error::invalid("sequence has no marker list"))?;
    let collection = ed.doc.resolve_index(&r)?;
    let id = ed.doc.root.children[marker].get("ObjectID").unwrap_or("").to_string();
    let list =
        ed.obj(collection).find_mut("Markers").ok_or_else(|| Error::invalid("marker collection has no inner list"))?;
    if let Some(i) = list
        .children
        .iter()
        .position(|p| p.tag == "Marker" && p.find("Second").and_then(|s| s.get("ObjectRef")) == Some(id.as_str()))
    {
        list.remove_child_at(i);
    }
    for (n, p) in list.children.iter_mut().filter(|p| p.tag == "Marker").enumerate() {
        p.set("Index", &n.to_string());
    }
    ed.remove_object(marker)?;
    let s = ed.seq;
    ed.g.sequences[s].markers.retain(|&m| m != marker);
    if ed.g.sequences[s].markers.is_empty() {
        ed.obj(seq).remove_named("MarkerOwner");
        ed.remove_object(collection)?;
    }
    Ok(())
}

fn find_clip(ed: &Ed, audio: bool, track: usize, index: usize) -> Option<TrackItem> {
    let s = ed.sequence();
    let tracks = if audio { &s.audio } else { &s.video };
    tracks.get(track)?.clips.get(index).cloned()
}

/// Which track a clip object sits on now, and its position there.
fn locate(ed: &Ed, elem: usize) -> Option<(bool, usize, usize)> {
    let s = ed.sequence();
    for (audio, tracks) in [(false, &s.video), (true, &s.audio)] {
        for (t, track) in tracks.iter().enumerate() {
            if let Some(i) = track.clips.iter().position(|c| c.elem == elem) {
                return Some((audio, t, i));
            }
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn write_clips(
    ed: &mut Ed,
    p: &Map<String, Json>,
    clips: &[Map<String, Json>],
    media_by_id: &HashMap<String, &Map<String, Json>>,
    camera_mix: &HashMap<i64, f64>,
    roots: &Roots,
    fps: f64,
) -> Result<()> {
    let managed: HashSet<(String, i64, i64)> = p
        .get("premiereManaged")
        .and_then(Json::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|k| Some((k.get(0)?.as_str()?.to_string(), k.get(1)?.as_i64()?, k.get(2)?.as_i64()?)))
                .collect()
        })
        .unwrap_or_default();
    // The original clips by (kind, track, index), as they were opened.
    let mut original: HashMap<(bool, i64, i64), TrackItem> = HashMap::new();
    let mut by_object: HashMap<String, (bool, i64, i64)> = HashMap::new();
    for (audio, tracks) in [(false, ed.sequence().video.clone()), (true, ed.sequence().audio.clone())] {
        for (t, track) in tracks.iter().enumerate() {
            for (i, c) in track.clips.iter().enumerate() {
                original.insert((audio, t as i64, i as i64), c.clone());
                if let Some(id) = ed.doc.root.children[c.elem].get("ObjectID") {
                    by_object.insert(id.to_string(), (audio, t as i64, i as i64));
                }
            }
        }
    }
    let key_of = |c: &Map<String, Json>| -> Option<(bool, i64, i64)> {
        let index = c.get("premiereIndex").filter(|v| !v.is_null())?.as_i64()?;
        Some((s(c, "type") == Some("audio"), c.get("premiereTrack").and_then(Json::as_i64)?, index))
    };
    let incoming: HashMap<(bool, i64, i64), &Map<String, Json>> =
        clips.iter().filter_map(|c| key_of(c).map(|k| (k, c))).collect();
    let mut groups: Vec<(String, Vec<&Map<String, Json>>)> = Vec::new();
    for c in clips {
        if let Some(g) = s(c, "linkGroup").filter(|g| !g.is_empty()) {
            match groups.iter_mut().find(|(k, _)| k == g) {
                Some(e) => e.1.push(c),
                None => groups.push((g.to_string(), vec![c])),
            }
        }
    }
    // Native links: kept while Splice links exactly these clips; otherwise removed.
    let mut intact: HashSet<String> = HashSet::new();
    let seq_elem = ed.sequence().elem;
    let link_refs: Vec<(usize, Element)> =
        match ed.doc.root.children[seq_elem].find("PersistentGroupContainer/LinkContainer/Links") {
            Some(l) => l.children.iter().cloned().enumerate().collect(),
            None => vec![],
        };
    let mut drop_refs: Vec<String> = Vec::new();
    for (_, link_ref) in &link_refs {
        let link_i = ed.doc.resolve_index(link_ref)?;
        let keys: Vec<Option<(bool, i64, i64)>> = ed.doc.root.children[link_i]
            .find_all("TrackItemGroup/TrackItems/TrackItem")
            .iter()
            .map(|r| r.get("ObjectRef").and_then(|id| by_object.get(id).copied()))
            .collect();
        if keys.iter().any(Option::is_none) {
            continue;
        }
        let present: Vec<Option<&&Map<String, Json>>> =
            keys.iter().map(|k| incoming.get(&k.expect("checked"))).collect();
        let group = if present.iter().all(Option::is_some) {
            present[0].and_then(|c| s(c, "linkGroup")).map(str::to_string)
        } else {
            None
        };
        if let Some(g) = group.filter(|g| !g.is_empty()) {
            let members = groups.iter().find(|(k, _)| *k == g).map(|(_, m)| m.len()).unwrap_or(0);
            if members == present.len() && present.iter().all(|c| c.and_then(|c| s(c, "linkGroup")) == Some(g.as_str()))
            {
                intact.insert(g);
                continue;
            }
        }
        drop_refs.push(link_ref.get("ObjectRef").unwrap_or("").to_string());
        ed.remove_object(link_i)?;
    }
    if !drop_refs.is_empty()
        && let Some(links) = ed.obj(seq_elem).find_mut("PersistentGroupContainer/LinkContainer/Links")
    {
        for r in drop_refs {
            if let Some(i) = links.children.iter().position(|e| e.get("ObjectRef") == Some(r.as_str())) {
                links.remove_child_at(i);
            }
        }
    }
    // Media: every item must already be in the project.
    let mut existing_path: HashMap<String, usize> = HashMap::new();
    let mut existing_uid: HashMap<String, usize> = HashMap::new();
    for (i, it) in ed.g.items.iter().enumerate() {
        if let Some(path) = &it.media_path {
            existing_path.insert(path.clone(), i);
        }
        if let Some(uid) = ed.doc.root.children[it.elem].get("ObjectUID") {
            existing_uid.insert(uid.to_string(), i);
        }
    }
    let mut available: HashMap<String, usize> = HashMap::new();
    let media_list = p.get("media").and_then(Json::as_array).cloned().unwrap_or_default();
    for m in media_list.iter().filter_map(Json::as_object) {
        if py::truthy(m.get("multicam")) {
            continue;
        }
        let id = m.get("id").map(json_str).unwrap_or_default();
        if let Some(&item) = s(m, "premiereItemUID").and_then(|u| existing_uid.get(u)) {
            // Found by its Premiere id: a bin move is still a bin move (refused, not dropped).
            if let Some(bin) = m.get("bin") {
                if json_str(bin) != ed.view().bin_path(item, "source.prproj") {
                    return refuse("Moving Premiere media to another bin");
                }
            }
            available.insert(id, item);
            continue;
        }
        if let Some(&item) = s(m, "path").and_then(|p| existing_path.get(p)) {
            let src = s(m, "src").unwrap_or("");
            if src.starts_with("/media/") {
                let updated = roots.media_path(src)?.to_string_lossy().into_owned();
                if Some(updated.as_str()) != s(m, "path") {
                    return refuse("Relinking Premiere media to a new file");
                }
            }
            if let Some(bin) = m.get("bin") {
                let current = ed.view().bin_path(item, "source.prproj");
                if json_str(bin) != current {
                    return refuse("Moving Premiere media to another bin");
                }
            }
            available.insert(id, item);
            continue;
        }
        if !s(m, "src").unwrap_or("").is_empty() {
            return refuse("Adding new media to a Premiere project");
        }
    }
    let _ = media_by_id;
    // Clips, originals first, by start.
    let mut order: Vec<&Map<String, Json>> = clips.iter().collect();
    order.sort_by(|a, b| {
        let ka = (key_of(a).is_none(), num(a.get("start"), 0.0).unwrap_or(0.0));
        let kb = (key_of(b).is_none(), num(b.get("start"), 0.0).unwrap_or(0.0));
        ka.0.cmp(&kb.0).then(ka.1.partial_cmp(&kb.1).unwrap_or(std::cmp::Ordering::Equal))
    });
    let mut placed: HashMap<String, usize> = HashMap::new();
    for item in order {
        let audio = s(item, "type") == Some("audio");
        let ui_track = num(item.get("track"), if audio { -1.0 } else { 1.0 })? as i64;
        let index = if audio { -ui_track - 1 } else { ui_track - 1 };
        let count = if audio { ed.sequence().audio.len() } else { ed.sequence().video.len() } as i64;
        if index < 0 || index >= count {
            return Err(Error::invalid("Unsupported track number"));
        }
        let Some(key) = key_of(item) else {
            return refuse(if s(item, "type") == Some("title") {
                "Adding a title to a Premiere sequence"
            } else {
                "Adding a clip to a Premiere sequence"
            });
        };
        if key.1 >= count {
            return Err(Error::invalid("Premiere track is unavailable"));
        }
        let clip =
            original.get(&key).cloned().ok_or_else(|| Error::invalid("Original Premiere clip is unavailable"))?;
        let (_, cur_track, _) =
            locate(ed, clip.elem).ok_or_else(|| Error::invalid("Original Premiere clip is unavailable"))?;
        let start_now = secs(ed.view().start(&clip)?);
        if index as usize != cur_track {
            let end_now = secs(ed.view().end(&clip)?);
            for t in ed.transitions_near((audio, cur_track), start_now, 0.05)?.into_iter().chain(ed.transitions_near(
                (audio, cur_track),
                end_now,
                0.05,
            )?) {
                if ed.track((audio, cur_track)).transitions.contains(&t) {
                    ed.remove_transition((audio, cur_track), t)?;
                }
            }
            let id = ed.doc.root.children[clip.elem].get("ObjectID").unwrap_or("").to_string();
            let from = ed.track((audio, cur_track)).elem;
            let to = ed.track((audio, index as usize)).elem;
            ed.detach_track_item_ref(from, &id, "ClipItems");
            ed.add_track_item_ref(to, &id)?;
            ed.track_mut((audio, cur_track)).clips.retain(|c| c.elem != clip.elem);
            ed.track_mut((audio, index as usize)).clips.push(clip.clone());
            ed.grow_source_duration()?;
        }
        let pos = (audio, index as usize);
        let want_start = num(item.get("start"), 0.0)?;
        if s(item, "transition") == Some("none") || (want_start - start_now).abs() > 0.001 {
            for t in ed.transitions_near(pos, start_now, 0.05)? {
                ed.remove_transition(pos, t)?;
            }
        }
        if start_now != want_start {
            ed.set_clip_time(clip.elem, "Start", ticks_of(want_start)?)?;
        }
        if s(item, "type") == Some("title") {
            let v = ed.view();
            if let Some(text) = v.component(&clip, "AE.ADBE Text")
                && let Some(param) = v.parameter(Some(text), "Source Text")
            {
                let current = v.param(param).text();
                if current.as_deref() != Some(item.get("title").map(json_str).unwrap_or_default().as_str())
                    && current.is_some()
                {
                    return refuse("Editing a Premiere title's text");
                }
            }
        }
        let v = ed.view();
        let clip_speed = v.speed(&clip)?;
        let reversed = v.reversed(&clip);
        let speed = num(item.get("speed"), clip_speed)?;
        if s(item, "type") != Some("title") && (speed - clip_speed).abs() > 0.000001 {
            if ed.doc.root.children[clip.clip].find("Clip/TimeRemapping").is_some() {
                return Err(Error::invalid("Changing speed on a keyframed Premiere time remap is unsupported"));
            }
            set_clip_speed(ed, clip.clip, speed)?;
        }
        let reverse = item.get("reverse").map(|r| py::truthy(Some(r))).unwrap_or(reversed);
        if s(item, "type") != Some("title") && reverse != reversed {
            let core = ed.obj(clip.clip).find_mut("Clip").ok_or_else(|| Error::invalid("missing <Clip> element"))?;
            if reverse {
                match core.find_mut("PlayBackwards") {
                    Some(b) => b.text = Some("true".into()),
                    None => core.insert_leaf_before("OutPoint", "PlayBackwards", "true")?,
                }
            } else {
                core.remove_named("PlayBackwards");
            }
        }
        let start = num(item.get("in"), 0.0)?.max(0.0);
        let duration = num(item.get("duration"), 1.0)?.max(0.001);
        let v = ed.view();
        let in_now = secs(v.source_ticks(&clip, "InPoint")?);
        let dur_now = secs(v.end(&clip)? - v.start(&clip)?);
        let source_changed = (in_now - start).abs() > 1e-9;
        let length_changed = (dur_now - duration).abs() > 1e-9;
        if source_changed {
            ed.write_source_ticks(clip.clip, "InPoint", ticks_of(start)?, &["ClipID"])?;
        }
        if source_changed || length_changed {
            ed.write_source_ticks(clip.clip, "OutPoint", ticks_of(start + duration * speed)?, &["InPoint", "ClipID"])?;
            ed.set_clip_time(clip.elem, "End", ticks_of(num(item.get("start"), 0.0)? + duration)?)?;
        }
        if py::truthy(item.get("pictureDip")) || py::truthy(item.get("fadeClock")) {
            return refuse("A retimed fade or dip");
        }
        let disabled = item.get("enabled") == Some(&Json::Bool(false));
        if ed.view().disabled(&clip) != disabled {
            let cti = ed
                .obj(clip.elem)
                .find_mut("ClipTrackItem")
                .ok_or_else(|| Error::invalid("track item has no ClipTrackItem"))?;
            cti.set_elided_flag("IsMuted", disabled, "true");
        }
        let empty = Map::new();
        let color = item.get("color").and_then(Json::as_object).unwrap_or(&empty);
        let _ = camera_mix;
        super::effects_write::apply(ed_parts(ed), &clip, color, num(item.get("volume"), 100.0)?)?;
        let clip_now = locate(ed, clip.elem).and_then(|(a, t, i)| find_clip(ed, a, t, i)).unwrap_or(clip.clone());
        super::effects_write::apply_extended(ed_parts(ed), &clip_now, item)?;
        placed.insert(item.get("id").map(json_str).unwrap_or_default(), clip.elem);
        // Transitions: an existing one that matches is kept; anything else is not ported.
        let style = s(item, "transition").unwrap_or("none");
        let wants = (!audio && TRANSITIONS.iter().any(|(t, _, _)| *t == style)) || (audio && style == "dissolve");
        if wants {
            let match_name = if audio {
                match s(item, "transitionMatchName") {
                    Some(m @ ("Constant Gain" | "Constant Power")) => m.to_string(),
                    _ => "Constant Gain".to_string(),
                }
            } else {
                TRANSITIONS.iter().find(|(t, _, _)| *t == style).map(|(_, m, _)| m.to_string()).unwrap_or_default()
            };
            let length = num(item.get("transitionDuration"), 0.5)?;
            let before = num(item.get("transitionBefore"), 0.0)?;
            let start_secs = secs(ed.view().start(&clip_now)?);
            let half = 0.5 / fps;
            let near = ed.transitions_near(pos, start_secs, half)?;
            let same = near.first().is_some_and(|&t| {
                let e = &ed.doc.root.children[t];
                let tick =
                    |p: &str| e.find_text(p).filter(|x| !x.is_empty()).and_then(|x| x.parse::<i64>().ok()).unwrap_or(0);
                let dur = secs(tick("TransitionTrackItem/TrackItem/End") - tick("TransitionTrackItem/TrackItem/Start"));
                e.find_text("TransitionTrackItem/MatchName") == Some(match_name.as_str())
                    && (dur - secs(ticks_of(length).unwrap_or(0))).abs() < half
                    && (secs(tick("TransitionTrackItem/Alignment")) - secs(ticks_of(before).unwrap_or(0))).abs() < half
            });
            if !same {
                return refuse("Adding or changing a Premiere transition");
            }
        }
    }
    // New link groups.
    for (group, members) in &groups {
        if intact.contains(group) {
            continue;
        }
        let elems: Vec<usize> = members
            .iter()
            .filter_map(|c| placed.get(&c.get("id").map(json_str).unwrap_or_default()).copied())
            .collect();
        if elems.len() >= 2 {
            ed.link(&elems)?;
        }
    }
    // Managed originals Splice deleted.
    let retained: HashSet<(String, i64, i64)> = clips
        .iter()
        .filter_map(|c| {
            let kind = match s(c, "type") {
                Some("title") => "video".to_string(),
                Some(t) => t.to_string(),
                None => "None".to_string(),
            };
            Some((kind, c.get("premiereTrack")?.as_i64()?, c.get("premiereIndex").filter(|v| !v.is_null())?.as_i64()?))
        })
        .collect();
    let mut gone: Vec<TrackItem> = Vec::new();
    for ((audio, t, i), clip) in &original {
        let key = (if *audio { "audio" } else { "video" }.to_string(), *t, *i);
        if managed.contains(&key) && !retained.contains(&key) {
            gone.push(clip.clone());
        }
    }
    gone.sort_by_key(|c| c.elem);
    for clip in gone {
        let Some((audio, t, i)) = locate(ed, clip.elem) else { continue };
        let v = ed.view();
        let (cs, ce) = (secs(v.start(&clip)?), secs(v.end(&clip)?));
        for tr in
            ed.transitions_near((audio, t), cs, 0.05)?.into_iter().chain(ed.transitions_near((audio, t), ce, 0.05)?)
        {
            if ed.track((audio, t)).transitions.contains(&tr) {
                ed.remove_transition((audio, t), tr)?;
            }
        }
        ed.remove_clip((audio, t), i)?;
        ed.track_mut((audio, t)).clips.remove(i);
    }
    Ok(())
}

fn set_clip_speed(ed: &mut Ed, clip: usize, speed: f64) -> Result<()> {
    if !speed.is_finite() || !(0.1..=8.0).contains(&speed) {
        return Err(Error::invalid("Premiere clip speed must be 0.1x to 8x"));
    }
    let core = ed.obj(clip).find_mut("Clip").ok_or_else(|| Error::invalid("missing <Clip> element"))?;
    if (speed - 1.0).abs() < 0.000001 {
        core.remove_named("PlaybackSpeed");
    } else {
        match core.find_mut("PlaybackSpeed") {
            Some(e) => e.text = Some(fmt9(speed)),
            None => core.insert_leaf_before("OutPoint", "PlaybackSpeed", &fmt9(speed))?,
        }
    }
    Ok(())
}

/// The document and graph the effects writer edits.
pub struct Parts<'a> {
    /// The document.
    pub doc: &'a mut Document,
    /// The graph (components are added to clips).
    pub g: &'a mut Graph,
    /// The sequence index.
    pub seq: usize,
}

fn ed_parts(ed: &mut Ed) -> Parts<'_> {
    Parts { doc: &mut ed.doc, g: &mut ed.g, seq: ed.seq }
}

#[allow(dead_code)]
fn unused(_: Param, _: Value) {}
