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
use crate::cli::{LocalFiles, Roots};
use crate::py;
use crate::xml::Element;
use crate::{Error, Result};

fn refuse<T>(what: &str) -> Result<T> {
    Err(super::not_saved(what))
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
    /// Transitions at the end of one clip alone, while they wait for that clip's new end:
    /// [`Ed::transitions_near`] does not find them.
    tails: HashSet<usize>,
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
        for &t in self.track(track).transitions.iter().filter(|t| !self.tails.contains(t)) {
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

    /// Puts a transition at the end of one clip to where the end is now: `to` is the clip that
    /// carries it on.
    fn move_tail(&mut self, tail: &super::read::Tail, old_end: i64, to: (bool, usize), clip: &TrackItem) -> Result<()> {
        let (start, end) = (self.view().start(clip)?, self.view().end(clip)?);
        let id = self.doc.root.children[tail.transition].get("ObjectID").unwrap_or("").to_string();
        let tick = |ed: &Ed, p: &str| -> Result<i64> {
            ed.doc.root.children[tail.transition].find_text(p).filter(|t| !t.is_empty()).map_or(Ok(0), model::py_int)
        };
        let from = tick(self, "TransitionTrackItem/TrackItem/Start")? + end - old_end;
        let until = tick(self, "TransitionTrackItem/TrackItem/End")? + end - old_end;
        // A clip that is shorter now than its fade is faded all of it.
        let cut = (start - from).max(0);
        let alignment = (tick(self, "TransitionTrackItem/Alignment")? - cut).max(0);
        if end != old_end || cut > 0 {
            let inner = self
                .obj(tail.transition)
                .find_mut("TransitionTrackItem")
                .ok_or_else(|| Error::invalid("missing <TransitionTrackItem>"))?;
            if let Some(a) = inner.find_mut("Alignment") {
                a.text = Some(alignment.to_string());
            }
            let item = inner.find_mut("TrackItem").ok_or_else(|| Error::invalid("missing <TrackItem> element"))?;
            item.remove_named("Start");
            if from + cut != 0 {
                item.insert_leaf_before("End", "Start", &(from + cut).to_string())?;
            }
            item.find_mut("End").ok_or_else(|| Error::invalid("missing <End> element"))?.text = Some(until.to_string());
        }
        if clip.elem != tail.clip.elem {
            let core = self.obj(tail.clip.elem).find_mut("ClipTrackItem");
            if let Some(core) = core
                && let Some(i) = core
                    .children
                    .iter()
                    .position(|e| e.tag == "TailTransition" && e.get("ObjectRef") == Some(id.as_str()))
            {
                core.remove_child_at(i);
            }
            super::build::attach_transition_ref(self.obj(clip.elem), "TailTransition", &id)?;
        }
        if to != tail.track {
            let (old, new) = (self.track(tail.track).elem, self.track(to).elem);
            self.detach_track_item_ref(old, &id, "TransitionItems");
            super::build::add_track_item_ref(&mut self.doc, new, &id, "TransitionItems")?;
            self.track_mut(tail.track).transitions.retain(|&t| t != tail.transition);
            self.track_mut(to).transitions.push(tail.transition);
        }
        Ok(())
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

pub fn uuid4() -> String {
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

/// The SHA-256 of the `.prproj` file a project was opened from (the original it carries), when it
/// carries one.
pub fn original_sha256(project: &Json) -> Option<String> {
    let text = project.get("premiereOriginal")?.as_str().filter(|o| !o.is_empty())?;
    let raw = base64::engine::general_purpose::STANDARD.decode(text.as_bytes()).ok()?;
    Some(crate::cli::sha256_hex(&raw))
}

/// Save `data` (a reference-shaped project) to `.prproj` bytes.
pub fn save_project(data: &Json, roots: &Roots) -> Result<Vec<u8>> {
    save_project_in(data, roots, None)
}

/// [`save_project`], for the desktop editor when `local` is given: a media item's own file path
/// is its file ([`LocalFiles`]), where `roots` takes only `/media/` and `/assets/` URLs.
pub fn save_project_in(data: &Json, roots: &Roots, local: Option<&LocalFiles>) -> Result<Vec<u8>> {
    // A new caption needs an SRT import into the project; refused until it is ported.
    let Some(p) = data.as_object() else { return Err(Error::invalid("Invalid project")) };
    super::audit::validate_shape(p)?;
    let empty = vec![];
    let media: &Vec<Json> = p.get("media").and_then(Json::as_array).unwrap_or(&empty);
    let mut clips: Vec<Map<String, Json>> = p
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
        return refuse("Subclips");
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
    let requested_fps = num(p.get("fps"), 25.0)?;
    let width = num(p.get("width"), 1920.0)? as i64;
    let height = num(p.get("height"), 1080.0)? as i64;
    if !((16..=3840).contains(&width) && (16..=2160).contains(&height) && requested_fps.is_finite()) {
        return Err(Error::invalid("Unsupported sequence dimensions or frame rate"));
    }
    const RATES: [(f64, i64, i64); 8] = [
        (24000.0 / 1001.0, 10594584000, 110),
        (24.0, 10584000000, 100),
        (25.0, 10160640000, 101),
        (30000.0 / 1001.0, 8475667200, 103),
        (30.0, 8467200000, 104),
        (50.0, 5080320000, 105),
        (60000.0 / 1001.0, 4237833600, 107),
        (60.0, 4233600000, 108),
    ];
    let chosen = RATES.iter().find(|r| (requested_fps - r.0).abs() < 0.001).map(|r| (r.1, r.2));
    let unsupported_rate =
        || Error::invalid("Premiere export supports 23.976, 24, 25, 29.97, 30, 50, 59.94, or 60 fps");
    let (mut doc, g, raw) = match original {
        Some(original) => {
            if original.len() > 70 * 1024 * 1024 {
                return Err(Error::invalid("Original Premiere project is too large"));
            }
            let raw = base64::engine::general_purpose::STANDARD
                .decode(original.as_bytes())
                .map_err(|_| Error::invalid("Invalid base64-encoded original Premiere project"))?;
            let mut doc = Document::from_bytes(&raw)?;
            let g = model::parse(&mut doc)?;
            (doc, g, raw)
        }
        None => {
            if chosen.is_none() {
                return Err(unsupported_rate());
            }
            let mut doc =
                Document::new(super::build::empty_project(), Some(super::document::Framing::default_header()))?;
            let g = model::parse(&mut doc)?;
            (doc, g, Vec::new())
        }
    };
    let is_original = original.is_some();
    // Where each media item of the original pointed (by its id), to see a relink.
    let mut original_paths: HashMap<String, String> = HashMap::new();
    // The original's clips as Splice read them, to see what was changed or taken off.
    let mut original_clips: Vec<Map<String, Json>> = Vec::new();
    let mut sounds;
    let mut ed = if is_original && !g.sequences.is_empty() {
        let index = num(p.get("premiereSequence"), 0.0)? as i64;
        if index < 0 || index as usize >= g.sequences.len() {
            return Err(Error::invalid("Premiere sequence is unavailable"));
        }
        // Every field the writer does not write must still read as the original does.
        let original_project =
            super::read::open_parsed(&doc, &g, &raw, index, &[], &super::read::OpenOptions::default())?;
        for m in original_project.get("media").and_then(Json::as_array).into_iter().flatten() {
            if let (Some(id), Some(path)) =
                (s(m.as_object().unwrap_or(&Map::new()), "id"), m.get("path").and_then(Json::as_str))
            {
                original_paths.insert(id.to_string(), path.to_string());
            }
        }
        sounds = super::sounds::settle(p, &mut clips, original_project.as_object());
        super::audit::check_unwritten(p, &clips, &original_project, &mut sounds.refused)?;
        super::audit::check_nests(p, &original_project)?;
        original_clips
            .extend(original_project["clips"].as_array().into_iter().flatten().filter_map(|c| c.as_object().cloned()));
        let mut ed = Ed { doc, g, seq: index as usize, tails: HashSet::new() };
        let timebase = ed.sequence().timebase.ok_or_else(|| Error::invalid("Premiere sequence has no frame rate"))?;
        let current = ed.view().sequence_name(ed.sequence());
        // A name over 120 characters is cut when it is given, never one that is still what it was.
        let name: String = match p.get("name") {
            Some(n) if py::truthy(Some(n)) && json_str(n) != current => json_str(n).chars().take(120).collect(),
            _ => current,
        };
        let elem = ed.sequence().elem;
        match ed.obj(elem).find_mut("Name") {
            Some(e) => e.text = Some(name),
            None => return Err(Error::invalid("missing <Name> element")),
        }
        let (w, h) = ed.sequence().frame_size.unwrap_or((1920, 1080));
        if (width, height) != (w, h) || (requested_fps - TICKS_PER_SECOND as f64 / timebase as f64).abs() > 0.001 {
            return Err(Error::invalid("Changing an existing Premiere sequence format is unsupported"));
        }
        ed
    } else {
        // A new sequence, from the 1080p25 preset with Splice's rate, size and video tracks.
        let (frame_rate, display) = chosen.ok_or_else(unsupported_rate)?;
        let highest = clips
            .iter()
            .filter(|c| matches!(s(c, "type"), Some("video") | Some("title")))
            .map(|c| num(c.get("track"), 1.0).map(|t| t as i64))
            .collect::<Result<Vec<_>>>()?
            .into_iter()
            .fold(4, i64::max);
        if highest > 64 {
            return Err(Error::invalid("Unsupported video track number"));
        }
        let name: String = match p.get("name") {
            Some(n) if py::truthy(Some(n)) => json_str(n),
            _ => "Untitled".into(),
        }
        .chars()
        .take(120)
        .collect();
        let fmt = super::build::SequenceFormat {
            frame_rate,
            width,
            height,
            time_display: display,
            video_tracks: highest as usize,
        };
        sounds = super::sounds::settle(p, &mut clips, None);
        super::audit::check_clips(p, &clips, None, &mut sounds.refused);
        super::build::add_sequence(&mut doc, &name, &fmt)?;
        let g = model::parse(&mut doc)?;
        let seq = g.sequences.len() - 1;
        Ed { doc, g, seq, tails: HashSet::new() }
    };
    let timebase = ed.sequence().timebase.ok_or_else(|| Error::invalid("Premiere sequence has no frame rate"))?;
    write_sequence_timecode(&mut ed, p, timebase)?;
    write_track_states(&mut ed, p)?;
    let camera_mix = write_track_mix(&mut ed, &mix)?;
    write_captions(&mut ed, p, timebase)?;
    write_markers(&mut ed, p)?;
    let mut refused = std::mem::take(&mut sounds.refused);
    let written = write_clips(
        &mut ed,
        p,
        &clips,
        &sounds,
        &media_by_id,
        &camera_mix,
        roots,
        local,
        &original_paths,
        &original_clips,
        requested_fps,
        is_original,
        &mut refused,
    );
    if !refused.is_empty() {
        return Err(super::sounds::refuse(&refused));
    }
    written?;
    ed.doc.finish()?;
    let bytes = ed.doc.to_bytes()?;
    // Never hand out a project that does not read back: parse it again, graph included.
    let mut check = Document::from_bytes(&bytes)
        .map_err(|e| Error::invalid(format!("The saved project does not read back ({e}); nothing was written.")))?;
    model::parse(&mut check)
        .map_err(|e| Error::invalid(format!("The saved project does not read back ({e}); nothing was written.")))?;
    Ok(bytes)
}

/// Whether two file names are one file's, spelt alike: as Windows or as Linux writes the folder
/// marks, a verbatim `\\?\` prefix or not, and a drive's letter in either case.
fn same_name(a: &str, b: &str) -> bool {
    let key = |s: &str| {
        let s = splice_model::paths::plain_text(s.strip_prefix("file://").unwrap_or(s)).replace('\\', "/");
        if s.as_bytes().get(1) == Some(&b':') { s.to_lowercase() } else { s }
    };
    key(a) == key(b)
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
        Some(Json::String(_)) => return refuse("A start timecode kept as text by an earlier version"),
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
            return refuse("New captions");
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
            return refuse("Changed caption text");
        }
        if let Some(f) = item.get("fontFamily").filter(|f| py::truthy(Some(f)))
            && json_str(f) != super::flatbuf::read_font_family(&payload)?
        {
            return refuse("A changed caption font");
        }
        if let Some(sz) = item.get("fontSize").filter(|v| !v.is_null())
            && (num(Some(sz), 0.0)? - super::flatbuf::read_font_size(&payload)?).abs() > 0.0001
        {
            return refuse("A changed caption size");
        }
        if let Some(fill) = item.get("fillColor").filter(|f| py::truthy(Some(f))) {
            let current = super::flatbuf::read_style_color(&payload, 2)?.map(py::hex_color);
            if current.as_deref() != Some(json_str(fill).to_lowercase().as_str()) {
                return refuse("A changed caption colour");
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
                // The note Splice shows is cut at 4000 characters: one that is still what it was
                // leaves the whole comment as it is.
                let kept = b.get("mComment").and_then(Json::as_str).unwrap_or("");
                if kept != note && kept.chars().take(4000).collect::<String>() != note {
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

/// The media a clip plays: a panel item already in the project, or one imported now.
fn imported_of(ed: &Ed, item: usize) -> Option<super::build::Imported> {
    let it = &ed.g.items[item];
    Some(super::build::Imported {
        item: it.elem,
        master: it.master?,
        clips: it.clip_elements.clone(),
        path: it.media_path.clone().unwrap_or_default(),
    })
}

fn round_frames(seconds: f64, fps: f64) -> i64 {
    model::round_half_even(seconds * fps) as i64
}

/// A track, and how long a sound goes on there with how long a fade out.
type WayOut = std::result::Result<(usize, Option<(f64, f64)>), super::sounds::Refusal>;

/// Which of the free sound tracks `tracks` (when `paired`, only that of the shot before it) the
/// camera sound of `item` (clip `n`) goes on, so that it ends as it does in the mix: beside the
/// sound it crossfades with, or apart from others and, when the next picture's transition takes it
/// out, longer by the first number (seconds) and with a fade out of the second. Premiere crossfades
/// whatever meets at a cut with a transition.
#[allow(clippy::too_many_arguments)]
fn way_out(
    p: &Map<String, Json>,
    item: &Map<String, Json>,
    n: usize,
    clips: &[Map<String, Json>],
    sounds: &super::sounds::Sounds,
    (tracks, paired): (&[usize], bool),
    fps: f64,
    camera: impl Fn(usize) -> bool,
    free_until: impl Fn(usize, f64) -> bool,
) -> Result<WayOut> {
    use super::sounds::{After, InTheWay, after, label, no_dip, no_track_apart, no_way_out, starting};
    let value = |c: &Map<String, Json>, k: &str| num(c.get(k), 0.0);
    let end = value(item, "start")? + value(item, "duration")?;
    let starts_there = |c: &Map<String, Json>| (value(c, "start").unwrap_or(f64::NAN) - end).abs() * fps < 0.5;
    if let Some(&j) = sounds.lone_dips.iter().filter(|&&j| starts_there(&clips[j])).min() {
        return Ok(Err(no_dip(&label(p, &clips[j]))));
    }
    let faded = value(item, "fadeOut")? > 0.0;
    // (The next camera sound is put beside this one with their crossfade. Under a transition from the
    // cut on, a sound that has faded out by then has nothing left to do.)
    let out = sounds.out.get(&n).filter(|(j, h)| !(h.crossfade && (camera(*j) || faded && h.before * fps < 0.5)));
    let out = out.map(|(j, h)| (*j, h));
    let meets = |i: usize| after(clips, i, end, fps, out.map(|(_, h)| h));
    if let Some(&i) = tracks.iter().find(|&&i| meets(i) == if out.is_some() { After::Partner } else { After::Cut }) {
        return Ok(Ok((i, None)));
    }
    let comes_in = |i: usize| starting(clips, i, end, fps).map(|c| label(p, c)).unwrap_or_default();
    let Some((j, out)) = out else { return Ok(Err(no_track_apart(&label(p, item), &comes_in(tracks[0]), paired))) };
    // (Up to the cut itself, which this clip may end a fraction of a frame before.)
    let (on, fade) = if out.crossfade { (out.duration - out.before, out.duration) } else { (0.0, out.before) };
    let on = (on + value(&clips[j], "start")? - end).max(0.0);
    let points = item.get("keyframes").and_then(|k| k.get("volume"));
    let apart = tracks.iter().find(|&&i| meets(i) == After::Cut && free_until(i, end + on));
    // A sound that starts where this one has faded out is only in the way by its own transition.
    let told = tracks.iter().find(|&&i| meets(i) == After::Other && free_until(i, end + on)).map(|&i| comes_in(i));
    let track = match (&told, paired) {
        (Some(next), _) => InTheWay {
            what: ["", ""].map(|_| "a sound right after it that comes in with a transition of its own".into()),
            way: ["", ""].map(|_| format!("set the Sound transition of {next} to Cut")),
        },
        (None, true) => InTheWay::new(
            [
                "another sound on the audio track of the shot before it",
                "other sounds on the audio tracks of the shots before them",
            ],
            ["move or delete that sound", "move or delete those sounds"],
        ),
        (None, false) => InTheWay::new(
            ["another sound on every audio track", "other sounds on every audio track"],
            ["move or delete a sound clip there", "move or delete sound clips there"],
        ),
    };
    let same = |what: &'static str, way: &'static str| InTheWay::new([what; 2], [way; 2]);
    // (The footage it runs on into is what the picture's transition needs too, and is checked there.)
    let in_the_way: Vec<_> = [
        (
            faded,
            InTheWay::new(
                ["its own fade out", "their own fade outs"],
                ["take its own fade out away", "take their own fade outs away"],
            ),
        ),
        (
            value(item, "fadeIn")? + fade > value(item, "duration")? + on + model::SAME,
            InTheWay::new(["its fade in", "their fade ins"], ["shorten its fade in", "shorten their fade ins"]),
        ),
        (
            py::truthy(points),
            InTheWay::new(
                ["its volume keyframes", "their volume keyframes"],
                ["take its volume keyframes away", "take their volume keyframes away"],
            ),
        ),
        (py::truthy(item.get("reverse")), same("Reverse", "turn Reverse off")),
        (out.power, same("the curve of that transition", "")),
        (apart.is_none(), track),
    ]
    .into_iter()
    .filter_map(|(so, what)| so.then_some(what))
    .collect();
    Ok(match apart {
        Some(&track) if in_the_way.is_empty() => Ok((track, Some((on, fade)))),
        _ => Err(no_way_out(&label(p, item), &in_the_way)),
    })
}

#[allow(clippy::too_many_arguments)]
fn write_clips(
    ed: &mut Ed,
    p: &Map<String, Json>,
    clips: &[Map<String, Json>],
    sounds: &super::sounds::Sounds,
    media_by_id: &HashMap<String, &Map<String, Json>>,
    camera_mix: &HashMap<i64, f64>,
    roots: &Roots,
    local: Option<&LocalFiles>,
    original_paths: &HashMap<String, String>,
    original_clips: &[Map<String, Json>],
    fps: f64,
    is_original: bool,
    refused: &mut Vec<super::sounds::Refusal>,
) -> Result<()> {
    use super::build::{self, Imported, TransitionSpec};
    let seq = ed.seq;
    let timebase = ed.sequence().timebase.ok_or_else(|| Error::invalid("Premiere sequence has no frame rate"))?;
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
    if is_original {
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
    }
    // What is at the end of a clip alone goes where that end goes, below; until then nothing else
    // that is done at a cut touches it.
    let tails = if is_original { super::read::tails(&ed.view(), ed.sequence())? } else { Vec::new() };
    let tails: Vec<(super::read::Tail, i64)> =
        tails.into_iter().map(|t| ed.view().end(&t.clip).map(|end| (t, end))).collect::<Result<_>>()?;
    ed.tails = tails.iter().map(|(t, _)| t.transition).collect();
    let has_index = |c: &Map<String, Json>| c.contains_key("premiereIndex");
    let key_of = |c: &Map<String, Json>| -> Option<(bool, i64, i64)> {
        let index = c.get("premiereIndex").filter(|v| !v.is_null())?.as_i64()?;
        Some((s(c, "type") == Some("audio"), c.get("premiereTrack").and_then(Json::as_i64)?, index))
    };
    let id_of = |c: &Map<String, Json>| c.get("id").map(json_str).unwrap_or_default();
    let incoming: HashMap<(bool, i64, i64), &Map<String, Json>> =
        clips.iter().filter_map(|c| key_of(c).map(|k| (k, c))).collect();
    let as_read: HashMap<(bool, i64, i64), &Map<String, Json>> =
        original_clips.iter().filter_map(|c| key_of(c).map(|k| (k, c))).collect();
    let mut groups: Vec<(String, Vec<usize>)> = Vec::new();
    for (n, c) in clips.iter().enumerate() {
        if let Some(g) = s(c, "linkGroup").filter(|g| !g.is_empty()) {
            match groups.iter_mut().find(|(k, _)| k == g) {
                Some(e) => e.1.push(n),
                None => groups.push((g.to_string(), vec![n])),
            }
        }
    }
    // Native links: kept while Splice links exactly these clips; otherwise removed.
    let mut intact: HashSet<String> = HashSet::new();
    if is_original {
        let seq_elem = ed.sequence().elem;
        let link_refs: Vec<Element> =
            match ed.doc.root.children[seq_elem].find("PersistentGroupContainer/LinkContainer/Links") {
                Some(l) => l.children.to_vec(),
                None => vec![],
            };
        let mut drop_refs: Vec<String> = Vec::new();
        for link_ref in &link_refs {
            let link_i = ed.doc.resolve_index(link_ref)?;
            let keys: Vec<Option<(bool, i64, i64)>> = ed.doc.root.children[link_i]
                .find_all("TrackItemGroup/TrackItems/TrackItem")
                .iter()
                .map(|r| r.get("ObjectRef").and_then(|id| by_object.get(id).copied()))
                .collect();
            // A link of clips Splice does not hold, or of none at all, is not Splice's to change.
            if keys.is_empty() || keys.iter().any(Option::is_none) {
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
                if members == present.len()
                    && present.iter().all(|c| c.and_then(|c| s(c, "linkGroup")) == Some(g.as_str()))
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
    }
    // Media: items already in the project, or imported now.
    let mut existing_path: HashMap<String, usize> = HashMap::new();
    let mut existing_uid: HashMap<String, usize> = HashMap::new();
    if is_original {
        for (i, it) in ed.g.items.iter().enumerate() {
            if let Some(path) = &it.media_path {
                existing_path.insert(path.clone(), i);
            }
            if let Some(uid) = ed.doc.root.children[it.elem].get("ObjectUID") {
                existing_uid.insert(uid.to_string(), i);
            }
        }
    }
    let mut available: HashMap<String, Imported> = HashMap::new();
    let media_list = p.get("media").and_then(Json::as_array).cloned().unwrap_or_default();
    for m in media_list.iter().filter_map(Json::as_object) {
        if py::truthy(m.get("multicam")) {
            continue;
        }
        let id = m.get("id").map(json_str).unwrap_or_default();
        let src = s(m, "src").unwrap_or("");
        let shown = s(m, "name").filter(|n| !n.is_empty()).unwrap_or(src).to_string();
        // What the item names as its own file (the original's, never an attached proxy).
        let own = match local {
            Some(_) => LocalFiles::own_name(m),
            None => Some(src.to_string()).filter(|s| !s.is_empty()),
        };
        let relinked = || super::not_saved(&format!("Media relinked to another file ({shown})"));
        if let Some(&item) = s(m, "premiereItemUID").and_then(|u| existing_uid.get(u)) {
            // Found by its Premiere id, which has no file of its own (a nest, a generator): a
            // file named now is a relink, which Premiere would not get.
            if let Some(own) = &own
                && !ed.g.items[item].media_path.as_deref().is_some_and(|old| same_name(old, own))
            {
                return Err(relinked());
            }
            // Found by its Premiere id: a bin move is still a bin move (refused, not dropped).
            if let Some(bin) = m.get("bin")
                && json_str(bin) != ed.view().bin_path(item, "source.prproj")
            {
                return refuse("Media moved to another bin");
            }
            if let Some(i) = imported_of(ed, item) {
                available.insert(id, i);
            }
            continue;
        }
        let mut found = s(m, "path").and_then(|p| existing_path.get(p)).copied();
        if found.is_none()
            && local.is_some()
            && let Some(old) = original_paths.get(&id)
        {
            // The same item as the original had, by its id: another spelling of its file is
            // still it, another file is a relink.
            if let Some(own) = &own
                && !same_name(old, own)
            {
                return Err(relinked());
            }
            found = existing_path.get(old.as_str()).copied();
        }
        if let Some(item) = found {
            if local.is_none() && src.starts_with("/media/") {
                let updated = roots.media_path(src)?.to_string_lossy().into_owned();
                if Some(updated) != s(m, "path").map(splice_model::paths::plain_text) {
                    return Err(relinked());
                }
            }
            if let Some(bin) = m.get("bin")
                && json_str(bin) != ed.view().bin_path(item, "source.prproj")
            {
                return refuse("Media moved to another bin");
            }
            if let Some(i) = imported_of(ed, item) {
                available.insert(id, i);
            }
            continue;
        }
        if own.is_none() {
            continue;
        }
        let path = match local {
            Some(l) => l.file(m)?,
            None => roots.media_path(src)?,
        };
        let imported = build::import_movie_in(&mut ed.doc, &path, local.and_then(|l| l.project_dir.as_deref()))
            .map_err(|mut e| {
                e.message = format!("{shown}: {}", e.message);
                e
            })?;
        if py::truthy(m.get("bin")) {
            return refuse("New media filed in a bin");
        }
        available.insert(id, imported);
    }
    let source_audio = |clip: &Map<String, Json>| -> Result<Option<Imported>> {
        let identity = clip.get("mediaId").map(json_str).unwrap_or_default();
        let item = media_by_id.get(&identity).copied();
        let stream =
            clip.get("audioStream").or_else(|| item.and_then(|m| m.get("audioStream"))).filter(|v| !v.is_null());
        if let Some(st) = stream
            && !st.is_i64()
        {
            return Err(Error::invalid("The selected source audio stream is unavailable"));
        }
        let streams = item.and_then(|m| m.get("audioStreams")).and_then(Json::as_i64);
        if stream.is_none() && streams.is_none_or(|n| n <= 1) {
            return Ok(available.get(&identity).cloned());
        }
        refuse("One sound stream of a file that has several")
    };
    let link = |ed: &mut Ed, elems: &[usize]| ed.link(elems);
    // Places a picture and its sound (linked), the way Premiere places a linked clip.
    let place_linked = |ed: &mut Ed,
                        picture: &Map<String, Json>,
                        sound: Option<&Map<String, Json>>,
                        start: i64,
                        vt: usize,
                        at: usize|
     -> Result<(TrackItem, TrackItem)> {
        let video_source = available
            .get(&picture.get("mediaId").map(json_str).unwrap_or_default())
            .cloned()
            .ok_or_else(|| Error::invalid("A clip has media that must be relinked before saving to Premiere"))?;
        let audio_source = source_audio(sound.unwrap_or(picture))?
            .ok_or_else(|| Error::invalid("Relink both sources before saving linked audio and video to Premiere"))?;
        let v = build::add_clip(&mut ed.doc, &mut ed.g, seq, (false, vt), &video_source, start, timebase)?;
        let a = build::add_clip(&mut ed.doc, &mut ed.g, seq, (true, at), &audio_source, start, timebase)?;
        ed.grow_source_duration()?;
        link(ed, &[v.elem, a.elem])?;
        Ok((v, a))
    };
    // New in-sync picture/sound pairs are placed as one linked clip.
    let mut linked_pairs: HashMap<String, (usize, usize)> = HashMap::new();
    for (group, members) in &groups {
        let video = members.iter().copied().find(|&n| s(&clips[n], "type") == Some("video"));
        let audio = members.iter().copied().find(|&n| s(&clips[n], "type") == Some("audio"));
        let (Some(v), Some(a)) = (video, audio) else { continue };
        let same = ["start", "duration", "in"].iter().all(|k| {
            (num(clips[v].get(*k), 0.0).unwrap_or(f64::NAN) - num(clips[a].get(*k), 0.0).unwrap_or(f64::NAN)).abs()
                <= 0.001
        });
        if members.len() == 2 && !members.iter().any(|&n| has_index(&clips[n])) && same {
            let vt = num(clips[v].get("track"), 1.0)? as i64 - 1;
            let at = -(num(clips[a].get("track"), -1.0)? as i64) - 1;
            if !(0..ed.sequence().video.len() as i64).contains(&vt)
                || !(0..ed.sequence().audio.len() as i64).contains(&at)
            {
                return Err(Error::invalid("Native linked placement track is unavailable"));
            }
            if !available.contains_key(&clips[v].get("mediaId").map(json_str).unwrap_or_default())
                || !available.contains_key(&clips[a].get("mediaId").map(json_str).unwrap_or_default())
            {
                return Err(Error::invalid("Relink both sources before saving linked audio and video to Premiere"));
            }
            linked_pairs.insert(group.clone(), (v, a));
        }
    }
    let mut linked_placements: HashMap<usize, TrackItem> = HashMap::new();
    let place = |seconds: f64| Ok::<_, Error>(model::on_frame(ticks_of(seconds)?, timebase));
    // Camera sound goes on a free audio track beside the explicit sound clips.
    let mut audio_regions: Vec<Vec<(f64, f64)>> = vec![Vec::new(); ed.sequence().audio.len()];
    for c in clips {
        if s(c, "type") == Some("audio") {
            let t = -(num(c.get("track"), -1.0)? as i64) - 1;
            if !(0..audio_regions.len() as i64).contains(&t) {
                return Err(Error::invalid("Unsupported audio track"));
            }
            let start = num(c.get("start"), 0.0)?;
            audio_regions[t as usize].push((start, start + num(c.get("duration"), 0.0)?));
        }
    }
    let free = |regions: &[(f64, f64)], begin: f64, end: f64| {
        regions.iter().all(|&(a, b)| a + model::SAME >= end || b - model::SAME <= begin)
    };
    // Camera clips refused: what follows them is not judged by the sound that is missing before it.
    let mut left_out: HashSet<usize> = HashSet::new();
    let mut video_ends: HashMap<(String, i64), usize> = HashMap::new();
    for (n, c) in clips.iter().enumerate() {
        if s(c, "type") == Some("video") {
            let end = num(c.get("start"), 0.0)? + num(c.get("duration"), 0.0)?;
            video_ends.insert((c.get("track").map(|t| t.to_string()).unwrap_or_default(), round_frames(end, fps)), n);
        }
    }
    let mut camera_audio: HashMap<usize, (usize, usize)> = HashMap::new();
    struct Pending {
        clip: usize,
        item: Map<String, Json>,
        match_name: String,
        label: String,
        /// The sound clip that was given this crossfade (it follows its picture, or was told to).
        given: Option<String>,
    }
    let mut pending: Vec<Pending> = Vec::new();
    let mut lone_dips: HashSet<usize> = HashSet::new();
    let mut order: Vec<usize> = (0..clips.len()).collect();
    order.sort_by(|&x, &y| {
        let kx = (!has_index(&clips[x]), num(clips[x].get("start"), 0.0).unwrap_or(0.0));
        let ky = (!has_index(&clips[y]), num(clips[y].get("start"), 0.0).unwrap_or(0.0));
        kx.0.cmp(&ky.0).then(kx.1.partial_cmp(&ky.1).unwrap_or(std::cmp::Ordering::Equal))
    });
    let mut placed: HashMap<String, usize> = HashMap::new();
    for n in order {
        let mut item = clips[n].clone();
        let mut companion: Option<TrackItem> = None;
        // How long a camera sound goes on under the next picture (seconds), and its fade out there.
        let mut going_out: Option<(f64, f64)> = None;
        let source = available.get(&item.get("mediaId").map(json_str).unwrap_or_default()).cloned();
        let audio = s(&item, "type") == Some("audio");
        let ui_track = num(item.get("track"), if audio { -1.0 } else { 1.0 })? as i64;
        let index = if audio { -ui_track - 1 } else { ui_track - 1 };
        let count = if audio { ed.sequence().audio.len() } else { ed.sequence().video.len() } as i64;
        if index < 0 || index >= count {
            return Err(Error::invalid("Unsupported track number"));
        }
        let pos = (audio, index as usize);
        let pair = s(&item, "linkGroup").and_then(|g| linked_pairs.get(g)).copied();
        if let Some((v, a)) = pair
            && !linked_placements.contains_key(&n)
        {
            let vt = num(clips[v].get("track"), 1.0)? as usize - 1;
            let at = (-(num(clips[a].get("track"), -1.0)? as i64) - 1) as usize;
            let (pv, pa) =
                place_linked(ed, &clips[v], Some(&clips[a]), place(num(clips[v].get("start"), 0.0)?)?, vt, at)?;
            linked_placements.insert(v, pv);
            linked_placements.insert(a, pa);
        }
        // What Splice read from the clip when it opened: only what differs from that is the user's.
        // (Of a nested sequence or a generator that is little: its levels, colour and animation in
        // Premiere are not read, and stay.)
        let mut opened: Option<&Map<String, Json>> = None;
        let clip = if let Some(c) = linked_placements.get(&n) {
            c.clone()
        } else if is_original && has_index(&item) {
            let key = key_of(&item).ok_or_else(|| Error::invalid("Original Premiere clip is unavailable"))?;
            if key.1 >= count {
                return Err(Error::invalid("Premiere track is unavailable"));
            }
            let clip =
                original.get(&key).cloned().ok_or_else(|| Error::invalid("Original Premiere clip is unavailable"))?;
            opened = as_read.get(&key).copied();
            let (_, cur_track, _) =
                locate(ed, clip.elem).ok_or_else(|| Error::invalid("Original Premiere clip is unavailable"))?;
            // A title's transition is not read (it opens as "none"), so a title that says "none"
            // may be one that never had a say: its transition stays, and a title that is moved or
            // sent to another track, which would take it away unseen, is refused.
            let is_title = s(&item, "type") == Some("title");
            let unseen = is_title
                && s(&item, "transition").unwrap_or("none") == "none"
                && !ed.transitions_near((audio, cur_track), secs(ed.view().start(&clip)?), 0.05)?.is_empty();
            let was_at = secs(ed.view().start(&clip)?);
            let shift = (num(item.get("start"), 0.0)? - was_at).abs();
            // (Splice puts a title that lies between two frames on one of them when it opens the
            // project: nobody moved it, and it stays where it is.)
            if unseen && shift < 0.5001 / fps {
                item.insert("start".into(), Json::from(was_at));
            }
            if unseen && (index as usize != cur_track || shift >= 0.5001 / fps) {
                return Err(super::not_saved(&format!(
                    "Moving the title \"{}\", which has a transition in Premiere that Splice does not show,",
                    s(&item, "title").unwrap_or("")
                )));
            }
            if index as usize != cur_track {
                let (s0, e0) = (secs(ed.view().start(&clip)?), secs(ed.view().end(&clip)?));
                for t in ed.transitions_near((audio, cur_track), s0, 0.05)?.into_iter().chain(ed.transitions_near(
                    (audio, cur_track),
                    e0,
                    0.05,
                )?) {
                    if ed.track((audio, cur_track)).transitions.contains(&t) {
                        ed.remove_transition((audio, cur_track), t)?;
                    }
                }
                let id = ed.doc.root.children[clip.elem].get("ObjectID").unwrap_or("").to_string();
                let from = ed.track((audio, cur_track)).elem;
                let to = ed.track(pos).elem;
                ed.detach_track_item_ref(from, &id, "ClipItems");
                ed.add_track_item_ref(to, &id)?;
                ed.track_mut((audio, cur_track)).clips.retain(|c| c.elem != clip.elem);
                ed.track_mut(pos).clips.push(clip.clone());
                ed.grow_source_duration()?;
            }
            let start_now = secs(ed.view().start(&clip)?);
            let want_start = num(item.get("start"), 0.0)?;
            if (s(&item, "transition") == Some("none") && !is_title) || (want_start - start_now).abs() > 0.001 {
                for t in ed.transitions_near(pos, start_now, 0.05)? {
                    ed.remove_transition(pos, t)?;
                }
            }
            if start_now != want_start {
                ed.set_clip_time(clip.elem, "Start", place(want_start)?)?;
            }
            if s(&item, "type") == Some("title") {
                let v = ed.view();
                let source_text = v.component(&clip, "AE.ADBE Text").and_then(|t| v.parameter(Some(t), "Source Text"));
                if let Some(param) = source_text {
                    let current = v.param(param).text();
                    let wanted = item.get("title").map(json_str).unwrap_or_default();
                    if current.is_some() && current.as_deref() != Some(wanted.as_str()) {
                        if wanted.is_empty() {
                            return Err(Error::invalid("caption text cannot be empty"));
                        }
                        let raw = v
                            .param(param)
                            .payload()
                            .ok_or_else(|| Error::invalid("parameter holds no text payload"))?;
                        if raw.get(8..12) != Some(&super::flatbuf::TEXT_MAGIC[..]) {
                            return Err(Error::invalid(
                                "only FormattedTextData payloads are writable; this one is a Motion Graphics template control",
                            ));
                        }
                        let rewritten = super::flatbuf::replace_payload_text(&raw, &wanted)?;
                        super::effects_write::write_payload(&mut ed.doc, param, &rewritten)?;
                    }
                }
            }
            clip
        } else {
            if item.get("nestedSequence").is_some_and(|v| !v.is_null()) {
                return Err(Error::invalid("Adding a nested Premiere sequence clip is unsupported"));
            }
            let start = place(num(item.get("start"), 0.0)?)?;
            if s(&item, "type") == Some("title") {
                let text = match item.get("title") {
                    Some(t) if py::truthy(Some(t)) => json_str(t),
                    _ => "Title".into(),
                };
                let duration = ticks_of(num(item.get("duration"), 1.0)?.max(0.001))?;
                let frame = ed.sequence().frame_size.unwrap_or((0, 0));
                let c = build::add_graphic(&mut ed.doc, &mut ed.g, seq, pos, &text, start, duration, timebase, frame)?;
                ed.grow_source_duration()?;
                // The Adobe graphic defaults to a font Linux lacks; new Splice titles use the
                // bundled face, keeping any style Splice set.
                let mut style = Map::new();
                for (k, v) in [
                    ("fontFamily", Json::from("DM Sans")),
                    ("x", Json::from(50)),
                    ("y", Json::from(78)),
                    ("fontSize", Json::from(8)),
                    ("strokeWidth", Json::from(0)),
                    ("align", Json::from("center")),
                ] {
                    style.insert(k.into(), v);
                }
                if let Some(Json::Object(own)) = item.get("titleStyle") {
                    for (k, v) in own {
                        style.insert(k.clone(), v.clone());
                    }
                }
                item.insert("titleStyle".into(), Json::Object(style));
                c
            } else {
                let source = source.ok_or_else(|| {
                    Error::invalid("A clip has media that must be relinked before saving to Premiere")
                })?;
                let has_audio = build::movie_has_audio(&ed.doc, &source);
                let embedded = item.get("embeddedAudio").map(|v| py::truthy(Some(v))).unwrap_or(true);
                if !audio && has_audio && embedded {
                    let begin = num(item.get("start"), 0.0)?;
                    let end = begin + num(item.get("duration"), 0.0)?;
                    let heard = sounds.camera.get(&n);
                    let early = heard.is_some_and(|h| h.before * fps >= 0.5);
                    let who = || super::sounds::label(p, &item);
                    let previous = video_ends
                        .get(&(item.get("track").map(|t| t.to_string()).unwrap_or_default(), round_frames(begin, fps)))
                        .copied();
                    let paired = if heard.is_some_and(|h| h.crossfade) {
                        previous.and_then(|p| camera_audio.get(&p).copied())
                    } else {
                        None
                    };
                    let unknown = previous.is_some_and(|p| left_out.contains(&p));
                    // A dip with nothing before it is a fade in.
                    let refusal = match heard {
                        Some(h) if !h.crossfade && (previous.is_some() || early) => Some(super::sounds::no_dip(&who())),
                        Some(_) if paired.is_none() && early && !unknown => Some(super::sounds::nothing_before(&who())),
                        _ => None,
                    };
                    if let Some(refusal) = refusal {
                        refused.push(refusal);
                        left_out.insert(n);
                        continue;
                    }
                    // (Coming in by itself, it must not land against another sound: Premiere would
                    // crossfade the two.)
                    let alone = heard.is_some() && paired.is_none();
                    let against = |i: usize| audio_regions[i].iter().any(|r| (r.1 - begin).abs() < 0.5 / fps);
                    let mut candidates: Vec<usize> = match paired {
                        Some((_, f)) => vec![f],
                        None => (0..audio_regions.len()).filter(|&i| !(alone && against(i))).collect(),
                    };
                    candidates.retain(|&i| free(&audio_regions[i], begin, end));
                    if !candidates.is_empty() && item.get("enabled") != Some(&Json::Bool(false)) {
                        let found = way_out(
                            p,
                            &item,
                            n,
                            clips,
                            sounds,
                            (&candidates, paired.is_some()),
                            fps,
                            |j| {
                                let c = &clips[j];
                                let id = c.get("mediaId").map(json_str).unwrap_or_default();
                                s(c, "type") == Some("video")
                                    && !has_index(c)
                                    && c.get("embeddedAudio").map(|v| py::truthy(Some(v))).unwrap_or(true)
                                    && available.get(&id).is_some_and(|m| build::movie_has_audio(&ed.doc, m))
                            },
                            |i, until| free(&audio_regions[i], begin, until),
                        )?;
                        match found {
                            Ok((track, out)) => {
                                candidates = vec![track];
                                going_out = out;
                            }
                            Err(refusal) => {
                                refused.push(refusal);
                                left_out.insert(n);
                                continue;
                            }
                        }
                    }
                    let Some(track) = candidates.into_iter().next() else {
                        refused.push(super::sounds::no_track(&who(), paired.is_some()));
                        left_out.insert(n);
                        continue;
                    };
                    let (c, a) = place_linked(ed, &item, None, start, index as usize, track)?;
                    audio_regions[track].push((begin, end + going_out.map_or(0.0, |(after, _)| after)));
                    camera_audio.insert(n, (a.elem, track));
                    if let Some(h) = heard {
                        let who = who();
                        let mut item = item.clone();
                        item.insert("transitionDuration".into(), Json::from(h.duration));
                        item.insert("transitionBefore".into(), Json::from(h.before));
                        pending.push(Pending {
                            clip: a.elem,
                            item,
                            match_name: "Constant Gain".into(),
                            label: "Constant Gain".into(),
                            given: Some(who),
                        });
                    }
                    companion = Some(a);
                    c
                } else {
                    let half = if audio {
                        source_audio(&item)?.ok_or_else(|| {
                            Error::invalid("A clip has media that must be relinked before saving to Premiere")
                        })?
                    } else {
                        source
                    };
                    let c = build::add_clip(&mut ed.doc, &mut ed.g, seq, pos, &half, start, timebase)?;
                    ed.grow_source_duration()?;
                    c
                }
            }
        };
        let v = ed.view();
        let clip_speed = v.speed(&clip)?;
        let reversed = v.reversed(&clip);
        let speed = num(item.get("speed"), clip_speed)?;
        let title = s(&item, "type") == Some("title");
        if !title && (speed - clip_speed).abs() > 0.000001 {
            if ed.doc.root.children[clip.clip].find("Clip/TimeRemapping").is_some() {
                return Err(Error::invalid("Changing speed on a keyframed Premiere time remap is unsupported"));
            }
            set_clip_speed(ed, clip.clip, speed)?;
        }
        let reverse = item.get("reverse").map(|r| py::truthy(Some(r))).unwrap_or(reversed);
        if !title {
            set_reverse(ed, &clip, reverse)?;
        }
        let in_secs = num(item.get("in"), 0.0)?.max(0.0);
        let duration = num(item.get("duration"), 1.0)?.max(0.001);
        let v = ed.view();
        let source_changed = (secs(v.source_ticks(&clip, "InPoint")?) - in_secs).abs() > 1e-9;
        let length_changed = (secs(v.end(&clip)? - v.start(&clip)?) - duration).abs() > 1e-9;
        if source_changed {
            ed.write_source_ticks(clip.clip, "InPoint", ticks_of(in_secs)?, &["ClipID"])?;
        }
        if source_changed || length_changed || !has_index(&item) {
            ed.write_source_ticks(
                clip.clip,
                "OutPoint",
                ticks_of(in_secs + duration * speed)?,
                &["InPoint", "ClipID"],
            )?;
            ed.set_clip_time(clip.elem, "End", place(num(item.get("start"), 0.0)? + duration)?)?;
        }
        if py::truthy(item.get("pictureDip")) || py::truthy(item.get("fadeClock")) {
            return refuse("A fade or dip that runs across a cut");
        }
        if let Some(comp) = companion.clone() {
            let cv = ed.view();
            if (speed - cv.speed(&comp)?).abs() > 0.000001 {
                set_clip_speed(ed, comp.clip, speed)?;
            }
            set_reverse(ed, &comp, reverse)?;
            let v = ed.view();
            let (cin, cout, cend) =
                (v.source_ticks(&clip, "InPoint")?, v.source_ticks(&clip, "OutPoint")?, v.end(&clip)?);
            ed.write_source_ticks(comp.clip, "InPoint", cin, &["ClipID"])?;
            let (after, fade) = going_out.unwrap_or_default();
            ed.write_source_ticks(comp.clip, "OutPoint", cout + ticks_of(after * speed)?, &["InPoint", "ClipID"])?;
            ed.set_clip_time(comp.elem, "End", model::on_frame(cend + ticks_of(after)?, timebase))?;
            let mut audio_item = Map::new();
            for k in ["volume", "fadeIn", "fadeOut", "pan"] {
                if let Some(v) = item.get(k) {
                    audio_item.insert(k.into(), v.clone());
                }
            }
            if fade > 0.0 {
                audio_item.insert("fadeOut".into(), Json::from(fade));
            }
            let mix_gain = camera_mix.get(&ui_track).copied().unwrap_or(1.0);
            let vol = num(item.get("volume"), 100.0)? * mix_gain;
            audio_item.insert("volume".into(), py::num(vol));
            if let Some(points) =
                item.get("keyframes").and_then(|k| k.get("volume")).and_then(Json::as_array).filter(|a| !a.is_empty())
            {
                let scaled: Vec<Json> = points
                    .iter()
                    .map(|pt| {
                        let mut o = pt.as_object().cloned().unwrap_or_default();
                        let value = num(o.get("value"), f64::NAN).unwrap_or(f64::NAN) * mix_gain;
                        o.insert("value".into(), py::num(value));
                        Json::Object(o)
                    })
                    .collect();
                audio_item.insert("keyframes".into(), serde_json::json!({"volume": scaled}));
            }
            if vol > 200.0 {
                return Err(Error::invalid(
                    "Premiere export cannot combine this camera clip and track gain above 200%.",
                ));
            }
            super::effects_write::apply(ed_parts(ed), &comp, &Map::new(), vol, None)?;
            let comp_now = locate(ed, comp.elem).and_then(|(a, t, i)| find_clip(ed, a, t, i)).unwrap_or(comp.clone());
            super::effects_write::apply_extended(ed_parts(ed), &comp_now, &audio_item)?;
            item.insert("fadeIn".into(), Json::from(0));
            item.insert("fadeOut".into(), Json::from(0));
            item.insert("pan".into(), Json::from(0));
            if let Some(Json::Object(k)) = item.get("keyframes").cloned() {
                let rest: Map<String, Json> = k.into_iter().filter(|(key, _)| key != "volume").collect();
                item.insert("keyframes".into(), Json::Object(rest));
            }
        }
        placed.insert(id_of(&clips[n]), clip.elem);
        let disabled = item.get("enabled") == Some(&Json::Bool(false));
        for native in [Some(clip.clone()), companion.clone()].into_iter().flatten() {
            if ed.view().disabled(&native) != disabled {
                let cti = ed
                    .obj(native.elem)
                    .find_mut("ClipTrackItem")
                    .ok_or_else(|| Error::invalid("track item has no ClipTrackItem"))?;
                cti.set_elided_flag("IsMuted", disabled, "true");
            }
        }
        let empty = Map::new();
        let color = item.get("color").and_then(Json::as_object).unwrap_or(&empty);
        if let Some(opened) = opened {
            super::effects_write::take_off(ed_parts(ed), &clip, opened, &item)?;
        }
        super::effects_write::apply(ed_parts(ed), &clip, color, num(item.get("volume"), 100.0)?, opened)?;
        let clip_now = locate(ed, clip.elem).and_then(|(a, t, i)| find_clip(ed, a, t, i)).unwrap_or(clip.clone());
        super::effects_write::apply_extended(ed_parts(ed), &clip_now, &item)?;
        let style = s(&item, "transition").unwrap_or("none");
        if !audio && let Some((_, m, label)) = TRANSITIONS.iter().find(|(t, _, _)| *t == style) {
            pending.push(Pending {
                clip: clip.elem,
                item: item.clone(),
                match_name: m.to_string(),
                label: label.to_string(),
                given: None,
            });
        } else if audio && style == "dissolve" {
            let m = match s(&item, "transitionMatchName") {
                Some(m @ ("Constant Gain" | "Constant Power")) => m.to_string(),
                _ => "Constant Gain".to_string(),
            };
            let given = sounds.given.get(&n).cloned();
            if sounds.lone_dips.contains(&n) {
                lone_dips.insert(clip.elem);
            }
            pending.push(Pending { clip: clip.elem, item: item.clone(), match_name: m.clone(), label: m, given });
        }
    }
    // Every Splice link group that is not an untouched native link is linked again.
    for (group, members) in &groups {
        if intact.contains(group) || linked_pairs.contains_key(group) {
            continue;
        }
        let elems: Vec<usize> = members.iter().filter_map(|&m| placed.get(&id_of(&clips[m])).copied()).collect();
        if elems.len() >= 2 {
            ed.link(&elems)?;
        }
    }
    // Managed originals Splice deleted.
    if is_original {
        let retained: HashSet<(String, i64, i64)> = clips
            .iter()
            .filter_map(|c| {
                let kind = match s(c, "type") {
                    Some("title") => "video".to_string(),
                    Some(t) => t.to_string(),
                    None => "None".to_string(),
                };
                Some((
                    kind,
                    c.get("premiereTrack")?.as_i64()?,
                    c.get("premiereIndex").filter(|v| !v.is_null())?.as_i64()?,
                ))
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
            for tr in ed.transitions_near((audio, t), cs, 0.05)?.into_iter().chain(ed.transitions_near(
                (audio, t),
                ce,
                0.05,
            )?) {
                if ed.track((audio, t)).transitions.contains(&tr) {
                    ed.remove_transition((audio, t), tr)?;
                }
            }
            ed.remove_clip((audio, t), i)?;
            ed.track_mut((audio, t)).clips.remove(i);
        }
    }
    // Transitions: kept where one of the same kind, length and alignment is there; else written.
    let half = 0.5 / fps;
    for (tail, old_end) in &tails {
        let Some((key, _)) = original.iter().find(|(_, c)| c.elem == tail.clip.elem) else { continue };
        // (A clip Splice does not hold is as it was.)
        let Some(was) = as_read.get(key) else { continue };
        // Where the sound or picture the clip ended with is now: a clip that was cut in two ends
        // with its last piece.
        let last = |c: &Map<String, Json>| -> Result<f64> {
            let length = if py::truthy(c.get("reverse")) { 0.0 } else { num(c.get("duration"), 0.0)? };
            Ok(num(c.get("in"), 0.0)? + length * num(c.get("speed"), 1.0)?)
        };
        let ends_as_it_did = |c: &Map<String, Json>| -> Result<bool> {
            let text = |c: &Map<String, Json>| s(c, "title").unwrap_or("").to_owned();
            let same = ["mediaId", "type"].iter().all(|k| c.get(*k) == was.get(*k)) && text(c) == text(was);
            Ok(same && (last(c)? - last(was)?).abs() < half * num(c.get("speed"), 1.0)?.max(1.0))
        };
        let kept = clips.iter().position(|c| key_of(c).as_ref() == Some(key));
        let mut to = kept;
        if !kept.map_or(Ok(false), |n| ends_as_it_did(&clips[n]))? {
            for (n, c) in clips.iter().enumerate().filter(|(_, c)| !has_index(c)) {
                if ends_as_it_did(c)? {
                    to = Some(n);
                    break;
                }
            }
        }
        let Some(to) = to else {
            // Deleted with its clip.
            ed.remove_transition(tail.track, tail.transition)?;
            continue;
        };
        let Some((audio, t, i)) = placed.get(&id_of(&clips[to])).and_then(|&e| locate(ed, e)) else { continue };
        let clip = find_clip(ed, audio, t, i).expect("located");
        ed.move_tail(tail, *old_end, (audio, t), &clip)?;
        // One that was put into the cut there takes its place.
        let end = secs(ed.view().end(&clip)?);
        for pt in &pending {
            let there = locate(ed, pt.clip).filter(|(a, u, _)| (*a, *u) == (audio, t));
            let next = there.and_then(|(a, u, i)| find_clip(ed, a, u, i));
            if next.map_or(Ok(false), |c| Ok::<_, Error>((secs(ed.view().start(&c)?) - end).abs() < half))? {
                ed.remove_transition((audio, t), tail.transition)?;
                break;
            }
        }
    }
    ed.tails.clear();
    let missing: Vec<(usize, f64)> = (left_out.iter())
        .map(|&n| Ok((n, num(clips[n].get("start"), 0.0)? + num(clips[n].get("duration"), 0.0)?)))
        .collect::<Result<_>>()?;
    // Whether what leads up to a transition may be a refused clip: the picture before it on its
    // track, or a camera sound it could be crossfaded with.
    let led_by_missing = |item: &Map<String, Json>, cut: f64| -> Result<bool> {
        let track = num(item.get("track"), 0.0)?;
        Ok(missing.iter().filter(|(_, end)| (end - cut).abs() < half).any(|&(n, end)| {
            if track < 0.0 {
                let out = sounds.out.get(&n).map(|(_, h)| h);
                super::sounds::after(clips, -track as usize - 1, end, fps, out) == super::sounds::After::Partner
            } else {
                num(clips[n].get("track"), 0.0).is_ok_and(|t| t == track)
            }
        }))
    };
    for pt in pending {
        let cut = num(pt.item.get("start"), 0.0)?;
        if led_by_missing(&pt.item, cut)? {
            continue;
        }
        let length = ticks_of(num(pt.item.get("transitionDuration"), 0.5)?)?;
        let before = ticks_of(num(pt.item.get("transitionBefore"), 0.0)?)?;
        let Some((a, t, i)) = locate(ed, pt.clip) else { continue };
        let clip = find_clip(ed, a, t, i).expect("located");
        let start = secs(ed.view().start(&clip)?);
        if let Some(&existing) = ed.transitions_near((a, t), start, half)?.first() {
            let e = &ed.doc.root.children[existing];
            let tick =
                |p: &str| e.find_text(p).filter(|x| !x.is_empty()).and_then(|x| x.parse::<i64>().ok()).unwrap_or(0);
            let dur = tick("TransitionTrackItem/TrackItem/End") - tick("TransitionTrackItem/TrackItem/Start");
            let same = e.find_text("TransitionTrackItem/MatchName") == Some(pt.match_name.as_str())
                && (secs(dur) - secs(length)).abs() < half
                && (secs(tick("TransitionTrackItem/Alignment")) - secs(before)).abs() < half;
            if same {
                continue;
            }
            ed.remove_transition((a, t), existing)?;
        }
        if let Some(who) = &pt.given {
            let v = ed.view();
            let at = v.start(&clip)?;
            // (Within half a frame is the same cut to Splice; Premiere crosses only what meets.)
            let gap = |c: &TrackItem| v.end(c).map_or(f64::MAX, |e| (secs(e) - secs(at)).abs());
            let others = ed.track((a, t)).clips.iter().filter(|c| c.elem != clip.elem);
            let near = others.map(gap).fold(f64::MAX, f64::min);
            // A dip written as a fade in would be a crossfade with a sound that ends there.
            if near < half && lone_dips.contains(&pt.clip) {
                refused.push(super::sounds::no_dip(who));
                continue;
            }
            if near > model::SAME && (near < half || secs(before) >= half) {
                refused.push(super::sounds::nothing_before(who));
                continue;
            }
        }
        let mut add = |duration, cut_offset| {
            let spec = TransitionSpec { match_name: &pt.match_name, name: &pt.label, duration, cut_offset };
            build::add_transition(&mut ed.doc, &mut ed.g, seq, (a, t), &clip, &spec, timebase)
        };
        // Half a second is no whole number of frames at 23.976 and 29.97: the nearest, where the
        // shots have it; else the one below. That one too of two equally near (12.5 frames at 25).
        let nearest = |ticks: i64| (ticks + (timebase - 1) / 2).div_euclid(timebase.max(1)) * timebase;
        if let Err(e) = add(nearest(length), nearest(before)).or_else(|_| add(length, before)) {
            let who = super::sounds::label(p, &pt.item);
            refused.push(super::sounds::Refusal::new(
                &who,
                |n| match a {
                    true => n("The crossfade of the sound of ", "The crossfades of the sounds of "),
                    false => n("The transition into ", "The transitions into "),
                },
                |_| format!(" cannot be written: {e}."),
            ));
        }
    }
    Ok(())
}

fn set_reverse(ed: &mut Ed, clip: &TrackItem, reverse: bool) -> Result<()> {
    if reverse == ed.view().reversed(clip) {
        return Ok(());
    }
    let core = ed.obj(clip.clip).find_mut("Clip").ok_or_else(|| Error::invalid("missing <Clip> element"))?;
    if reverse {
        match core.find_mut("PlayBackwards") {
            Some(b) => b.text = Some("true".into()),
            None => core.insert_leaf_before("OutPoint", "PlayBackwards", "true")?,
        }
    } else {
        core.remove_named("PlayBackwards");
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
