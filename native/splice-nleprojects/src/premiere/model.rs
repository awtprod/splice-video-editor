//! The Premiere object graph as py-premiere parses it (`parsers/*.py`): project items, sequences,
//! tracks, track items, components, transitions, markers and captions. Every node holds the root
//! position of its top-level object, so reads go through the document and writes can find what
//! they change.

use std::collections::HashMap;

use super::document::Document;
use crate::xml::Element;
use crate::{Error, Result};

/// Premiere's ticks per second.
pub const TICKS_PER_SECOND: i64 = 254_016_000_000;
/// ExtendScript's unset time (-400000 s).
pub const UNSET_TICKS: i64 = -400_000 * TICKS_PER_SECOND;

/// Seconds of a tick count, as py-premiere's `Time.seconds`.
pub fn secs(ticks: i64) -> f64 {
    ticks as f64 / TICKS_PER_SECOND as f64
}

/// Python's `round(seconds * TICKS_PER_SECOND)` (`Time.from_seconds`).
pub fn ticks_of(seconds: f64) -> Result<i64> {
    let t = seconds * TICKS_PER_SECOND as f64;
    if !t.is_finite() || t.abs() > 9.0e18 {
        return Err(Error::invalid(format!("{seconds} seconds is too large to express in ticks")));
    }
    Ok(round_half_even(t) as i64)
}

/// Two times this close, in seconds, are one: a start and a length do not always add up to exactly
/// the next clip's start. (A twentieth of a sample at 48 kHz.)
pub const SAME: f64 = 1e-6;
/// [`SAME`] in ticks.
pub const SAME_TICKS: i64 = TICKS_PER_SECOND / 1_000_000;

/// `ticks`, or the frame it means: clips that meet must meet on one tick, also hours into a film.
pub fn on_frame(ticks: i64, timebase: i64) -> i64 {
    let frame = (ticks as f64 / timebase as f64).round() as i64 * timebase;
    if (ticks - frame).abs() <= SAME_TICKS { frame } else { ticks }
}

/// Python 3 `round(x)`: half to even.
pub fn round_half_even(x: f64) -> f64 {
    let r = x.round();
    if (x - x.trunc()).abs() == 0.5 { 2.0 * (x / 2.0).round() } else { r }
}

/// Parse an integer field (Python `int(text)`).
pub fn py_int(text: &str) -> Result<i64> {
    let t = text.trim();
    let clean: String = t.chars().filter(|&c| c != '_').collect();
    clean.parse::<i64>().map_err(|_| Error::invalid(format!("invalid literal for int(): {text:?}")))
}

/// Parse a float field (Python `float(text)`).
pub fn py_float(text: &str) -> Result<f64> {
    let t = text.trim();
    let lower = t.to_ascii_lowercase();
    let v = match lower.trim_start_matches(['+', '-']) {
        "inf" | "infinity" => Some(f64::INFINITY),
        "nan" => Some(f64::NAN),
        _ => None,
    };
    if let Some(v) = v {
        return Ok(if lower.starts_with('-') { -v } else { v });
    }
    t.parse::<f64>().map_err(|_| Error::invalid(format!("could not convert string to float: {text:?}")))
}

/// Kind of a project-panel item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemType {
    /// The panel root.
    Root,
    /// A bin.
    Bin,
    /// A clip item (media, sequence, generator).
    Clip,
}

/// A project-panel item.
#[derive(Debug, Clone)]
pub struct Item {
    /// Root position of the item object.
    pub elem: usize,
    /// Kind.
    pub kind: ItemType,
    /// Parent item (index into [`Graph::items`]).
    pub parent: Option<usize>,
    /// Child items.
    pub children: Vec<usize>,
    /// The master clip object.
    pub master: Option<usize>,
    /// The media file path, if any.
    pub media_path: Option<String>,
    /// The master clip's clips.
    pub clip_elements: Vec<usize>,
    /// Source duration in ticks (`OriginalDuration`).
    pub default_out: Option<i64>,
    /// UID of the sequence a sequence item plays.
    pub sequence_uid: Option<String>,
}

/// A component (effect) of a track item.
#[derive(Debug, Clone)]
pub struct Component {
    /// Root position of the component object.
    pub elem: usize,
    /// Parameter objects.
    pub params: Vec<usize>,
    /// Sub-components (masks).
    pub subs: Vec<Component>,
}

/// A clip on a track.
#[derive(Debug, Clone)]
pub struct TrackItem {
    /// Root position of the `VideoClipTrackItem`/`AudioClipTrackItem`.
    pub elem: usize,
    /// The `SubClip`.
    pub subclip: usize,
    /// The timeline clip (`VideoClip`/`AudioClip`).
    pub clip: usize,
    /// Materialized components.
    pub components: Vec<Component>,
}

/// A video or audio track.
#[derive(Debug, Clone)]
pub struct Track {
    /// Root position of the track object.
    pub elem: usize,
    /// Position in its group.
    pub index: i64,
    /// `"Video"` or `"Audio"`.
    pub media_type: &'static str,
    /// Clips in file order.
    pub clips: Vec<TrackItem>,
    /// Transition objects.
    pub transitions: Vec<usize>,
}

/// A caption.
#[derive(Debug, Clone)]
pub struct Caption {
    /// Root position of the caption track item.
    pub elem: usize,
    /// Text.
    pub text: String,
}

/// A caption track.
#[derive(Debug, Clone)]
pub struct CaptionTrack {
    /// Root position of the track.
    pub elem: usize,
    /// Captions.
    pub captions: Vec<Caption>,
}

/// A sequence.
#[derive(Debug, Clone)]
pub struct Sequence {
    /// Root position.
    pub elem: usize,
    /// Ticks per frame.
    pub timebase: Option<i64>,
    /// Width, height.
    pub frame_size: Option<(i64, i64)>,
    /// Video tracks.
    pub video: Vec<Track>,
    /// Audio tracks.
    pub audio: Vec<Track>,
    /// Caption tracks.
    pub captions: Vec<CaptionTrack>,
    /// Marker objects.
    pub markers: Vec<usize>,
}

/// The parsed graph.
#[derive(Debug, Clone, Default)]
pub struct Graph {
    /// Panel items; index 0 is the root when present.
    pub items: Vec<Item>,
    /// The root item, if the project has one.
    pub root_item: Option<usize>,
    /// Sequences in file order.
    pub sequences: Vec<Sequence>,
    /// Master-clip UID to item.
    pub by_master_uid: HashMap<String, usize>,
}

/// `clip_core`: the `Clip` core of a clip object (direct or one class down).
pub fn clip_core(e: &Element) -> Option<&Element> {
    e.find("Clip").or_else(|| e.find("*/Clip"))
}

/// `item_container`.
pub fn item_container(e: &Element) -> Option<&Element> {
    e.find("ProjectItemContainer").or_else(|| e.find("*/ProjectItemContainer"))
}

/// `project_item_core`.
pub fn project_item_core(e: &Element) -> Option<&Element> {
    e.find("ProjectItem").or_else(|| e.find("*/ProjectItem"))
}

fn is_digits(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_digit())
}

struct Builder<'a> {
    doc: &'a Document,
    depth: usize,
    /// What is left of the budget of effect components (and their parameters) that may be
    /// materialised for the whole project ([`MAX_COMPONENTS`]).
    components_left: std::cell::Cell<usize>,
}

/// The components and parameters all the effects of a project may expand to, together: far above
/// any real project (a long film with every clip carrying effects holds some hundreds of
/// thousands), and what keeps a small file that names the same child twice at every level from
/// expanding to billions.
const MAX_COMPONENTS: usize = 2_000_000;

const MAX_ITEM_DEPTH: usize = 200;
const MAX_ITEMS: usize = 200_000;

impl Builder<'_> {
    fn media_path(&self, master: &Element) -> Result<Option<String>> {
        for clip_ref in master.find_all("Clips/Clip") {
            let clip = self.doc.resolve(clip_ref)?;
            let Some(core) = clip_core(clip) else { continue };
            let Some(source_ref) = core.find("Source") else { continue };
            let source = self.doc.resolve(source_ref)?;
            let Some(media_ref) = source.find("MediaSource/Media") else { continue };
            let media = self.doc.resolve(media_ref)?;
            if let Some(path) = media.find_text("FilePath")
                && !path.is_empty()
                && !is_digits(path)
            {
                return Ok(Some(super::read::posix_path(path)));
            }
        }
        Ok(None)
    }

    fn item(&mut self, g: &mut Graph, elem: usize, parent: Option<usize>) -> Result<usize> {
        if self.depth > MAX_ITEM_DEPTH {
            return Err(Error::invalid("Premiere bins nest too deeply"));
        }
        if g.items.len() > MAX_ITEMS {
            return Err(Error::invalid("Premiere project has too many items"));
        }
        let element = &self.doc.root.children[elem];
        let kind = match element.tag.as_str() {
            "RootProjectItem" => ItemType::Root,
            "BinProjectItem" | "SmartBinProjectItem" => ItemType::Bin,
            _ => ItemType::Clip,
        };
        let me = g.items.len();
        g.items.push(Item {
            elem,
            kind,
            parent,
            children: vec![],
            master: None,
            media_path: None,
            clip_elements: vec![],
            default_out: None,
            sequence_uid: None,
        });
        let child_refs: Vec<usize> = match item_container(element) {
            Some(c) => {
                c.find_all("Items/Item").into_iter().map(|r| self.doc.resolve_index(r)).collect::<Result<_>>()?
            }
            None => vec![],
        };
        for child in child_refs {
            if g.items.iter().any(|i| i.elem == child) {
                return Err(Error::invalid("Premiere bins form a cycle"));
            }
            self.depth += 1;
            let c = self.item(g, child, Some(me))?;
            self.depth -= 1;
            g.items[me].children.push(c);
        }
        if let Some(master_ref) = element.find("MasterClip") {
            let master_i = self.doc.resolve_index(master_ref)?;
            let master = &self.doc.root.children[master_i];
            let media_path = self.media_path(master)?;
            let clips: Vec<usize> =
                master.find_all("Clips/Clip").into_iter().map(|r| self.doc.resolve_index(r)).collect::<Result<_>>()?;
            let mut default_out = None;
            let mut sequence_uid = None;
            if let Some(&first) = clips.first()
                && let Some(core) = clip_core(&self.doc.root.children[first])
                && let Some(source_ref) = core.find("Source")
            {
                let source = self.doc.resolve(source_ref)?;
                if let Some(d) = source.find_text("OriginalDuration")
                    && !d.is_empty()
                {
                    default_out = Some(py_int(d)?);
                }
                if let Some(sref) = source.find("SequenceSource/Sequence") {
                    sequence_uid = sref.get("ObjectURef").map(str::to_string);
                }
            }
            if let Some(uid) = master.get("ObjectUID") {
                g.by_master_uid.entry(uid.to_string()).or_insert(me);
            }
            let it = &mut g.items[me];
            it.master = Some(master_i);
            it.media_path = media_path;
            it.clip_elements = clips;
            it.default_out = default_out;
            it.sequence_uid = sequence_uid;
        }
        Ok(me)
    }

    fn components(&self, chain_ref: Option<&Element>, depth: usize) -> Result<Vec<Component>> {
        let Some(chain_ref) = chain_ref else { return Ok(vec![]) };
        let chain = self.doc.resolve(chain_ref)?;
        chain
            .find_all("ComponentChain/Components/Component")
            .into_iter()
            .map(|r| self.component(self.doc.resolve_index(r)?, depth))
            .collect()
    }

    fn component(&self, elem: usize, depth: usize) -> Result<Component> {
        if depth > 32 {
            return Err(Error::invalid("Premiere effect masks nest too deeply"));
        }
        let e = &self.doc.root.children[elem];
        // Each visit is paid for before it is expanded.
        let spend = |n: usize| -> Result<()> {
            let left = self.components_left.get();
            if n > left {
                return Err(Error::invalid(
                    "This Premiere project's effects expand to far more than a real project holds (an effect that \
                     contains the same effects again and again); Splice does not open it.",
                ));
            }
            self.components_left.set(left - n);
            Ok(())
        };
        spend(1)?;
        let mut subs = Vec::new();
        for r in e.find_all("SubComponents/SubComponent") {
            subs.push(self.component(self.doc.resolve_index(r)?, depth + 1)?);
        }
        let inner = e.find("Component").or_else(|| e.find("AudioComponent/Component"));
        let params: Vec<usize> = match inner {
            Some(inner) => {
                inner.find_all("Params/Param").into_iter().map(|r| self.doc.resolve_index(r)).collect::<Result<_>>()?
            }
            None => vec![],
        };
        spend(params.len())?;
        Ok(Component { elem, params, subs })
    }

    fn track_item(&self, elem: usize) -> Result<Option<TrackItem>> {
        let e = &self.doc.root.children[elem];
        let Some(cti) = e.find("ClipTrackItem") else { return Ok(None) };
        let Some(subclip_ref) = cti.find("SubClip") else { return Ok(None) };
        let subclip = self.doc.resolve_index(subclip_ref)?;
        let Some(clip_ref) = self.doc.root.children[subclip].find("Clip") else { return Ok(None) };
        let clip = self.doc.resolve_index(clip_ref)?;
        let components = self.components(cti.find("ComponentOwner/Components"), 0)?;
        Ok(Some(TrackItem { elem, subclip, clip, components }))
    }

    fn track(&self, elem: usize, media_type: &'static str) -> Result<Track> {
        let e = &self.doc.root.children[elem];
        let index = match e.find("ClipTrack/Track") {
            Some(inner) => match inner.find_text("Index") {
                Some(t) if !t.is_empty() => py_int(t)?,
                _ => 0,
            },
            None => 0,
        };
        let mut clips = Vec::new();
        for r in e.find_all("ClipTrack/ClipItems/TrackItems/TrackItem") {
            if let Some(item) = self.track_item(self.doc.resolve_index(r)?)? {
                clips.push(item);
            }
        }
        let transitions = e
            .find_all("ClipTrack/TransitionItems/TrackItems/TrackItem")
            .into_iter()
            .map(|r| self.doc.resolve_index(r))
            .collect::<Result<_>>()?;
        Ok(Track { elem, index, media_type, clips, transitions })
    }

    fn markers(&self, owner: &Element) -> Result<Vec<usize>> {
        let Some(r) = owner.find("MarkerOwner/Markers") else { return Ok(vec![]) };
        let container = self.doc.resolve(r)?;
        let mut out = Vec::new();
        for pair in container.find_all("Markers/Marker") {
            if let Some(second) = pair.find("Second") {
                out.push(self.doc.resolve_index(second)?);
            }
        }
        Ok(out)
    }

    fn sequence(&self, elem: usize) -> Result<Sequence> {
        let e = &self.doc.root.children[elem];
        let mut s = Sequence {
            elem,
            timebase: None,
            frame_size: None,
            video: vec![],
            audio: vec![],
            captions: vec![],
            markers: self.markers(e)?,
        };
        for pair in e.find_all("TrackGroups/TrackGroup") {
            let Some(second) = pair.find("Second") else { continue };
            let group = self.doc.resolve(second)?;
            let media_type = match group.tag.as_str() {
                "VideoTrackGroup" => {
                    if let Some(tb) = group.find_text("TrackGroup/FrameRate")
                        && !tb.is_empty()
                    {
                        s.timebase = Some(py_int(tb)?);
                    }
                    s.frame_size = parse_frame_rect(group.find_text("FrameRect"))?;
                    "Video"
                }
                "AudioTrackGroup" => "Audio",
                "DataTrackGroup" => {
                    s.captions = self.caption_tracks(group)?;
                    continue;
                }
                _ => continue,
            };
            for r in group.find_all("TrackGroup/Tracks/Track") {
                let t = self.track(self.doc.resolve_index(r)?, media_type)?;
                if media_type == "Video" { s.video.push(t) } else { s.audio.push(t) }
            }
        }
        Ok(s)
    }

    fn caption_tracks(&self, group: &Element) -> Result<Vec<CaptionTrack>> {
        let refs = group.find_all("TrackGroup/Tracks/Track");
        let mut out = Vec::new();
        for r in refs {
            let elem = self.doc.resolve_index(r)?;
            let e = &self.doc.root.children[elem];
            let mut captions = Vec::new();
            for ir in e.find_all("DataClipTrack/ClipTrack/ClipItems/TrackItems/TrackItem") {
                let item = self.doc.resolve_index(ir)?;
                let text = match text_data(self.doc, &self.doc.root.children[item])? {
                    Some(data) => match self.doc.payload_ref(data) {
                        Some(p) => super::flatbuf::decode_caption_text(&p),
                        None => String::new(),
                    },
                    None => String::new(),
                };
                captions.push(Caption { elem: item, text });
            }
            out.push(CaptionTrack { elem, captions });
        }
        Ok(out)
    }
}

/// A caption's `FormattedTextData` (through `BlockVector/BlockVectorItem`).
pub fn text_data<'a>(doc: &'a Document, owner: &Element) -> Result<Option<&'a Element>> {
    let Some(item) = owner.find("BlockVector/BlockVectorItem") else { return Ok(None) };
    Ok(doc.resolve(item)?.find("FormattedTextData"))
}

fn parse_frame_rect(value: Option<&str>) -> Result<Option<(i64, i64)>> {
    let Some(v) = value.filter(|v| !v.is_empty()) else { return Ok(None) };
    let parts: Vec<&str> = v.split(',').collect();
    if parts.len() != 4 {
        return Ok(None);
    }
    Ok(Some((py_int(parts[2])?, py_int(parts[3])?)))
}

/// Parse the graph of a document.
pub fn parse(doc: &mut Document) -> Result<Graph> {
    doc.warm_payloads();
    let doc: &Document = doc;
    let mut g = Graph::default();
    let mut b = Builder { doc, depth: 0, components_left: std::cell::Cell::new(MAX_COMPONENTS) };
    if let Some(stub) = doc.root.find("Project") {
        let project = doc.resolve(stub)?;
        if let Some(root_ref) = project.find("RootProjectItem") {
            let root = doc.resolve_index(root_ref)?;
            let r = b.item(&mut g, root, None)?;
            g.root_item = Some(r);
        }
    }
    for (i, e) in doc.root.children.iter().enumerate() {
        if e.tag == "Sequence" {
            g.sequences.push(b.sequence(i)?);
        }
    }
    Ok(g)
}

impl Graph {
    /// The item a track item instances (through its SubClip's master-clip UID).
    pub fn project_item(&self, doc: &Document, item: &TrackItem) -> Option<usize> {
        let uid = doc.root.children[item.subclip].find("MasterClip")?.get("ObjectURef")?;
        self.by_master_uid.get(uid).copied()
    }
}

/// Accessors over a document.
pub struct View<'a> {
    /// The document.
    pub doc: &'a Document,
    /// The graph.
    pub g: &'a Graph,
}

impl View<'_> {
    /// Object at a root position.
    pub fn obj(&self, i: usize) -> &Element {
        &self.doc.root.children[i]
    }

    /// An item's name: the master clip's `Name`, else the item core's.
    pub fn item_name(&self, item: usize, project_name: &str) -> String {
        let it = &self.g.items[item];
        if it.kind == ItemType::Root {
            return project_name.to_string();
        }
        if let Some(m) = it.master
            && let Some(n) = self.obj(m).find("Name")
        {
            return n.text_str().to_string();
        }
        project_item_core(self.obj(it.elem))
            .and_then(|c| c.find("Name"))
            .map(|n| n.text_str().to_string())
            .unwrap_or_default()
    }

    /// `ProjectItem.out_point` in ticks (`None` without media).
    pub fn item_out(&self, item: usize) -> Result<Option<i64>> {
        let it = &self.g.items[item];
        let Some(&first) = it.clip_elements.first() else { return Ok(None) };
        let stored = clip_core(self.obj(first)).and_then(|c| c.find_text("OutPoint")).unwrap_or("");
        let ticks = if !stored.is_empty() {
            py_int(stored)?
        } else if let Some(uid) = &it.sequence_uid {
            match self.g.sequences.iter().find(|s| self.obj(s.elem).get("ObjectUID") == Some(uid.as_str())) {
                Some(s) => self.sequence_end(s)?,
                None => it.default_out.unwrap_or(0),
            }
        } else {
            it.default_out.unwrap_or(0)
        };
        Ok(if ticks == UNSET_TICKS { None } else { Some(ticks) })
    }

    /// The media object behind an item (`_media_element`).
    pub fn media_element(&self, item: usize) -> Result<Option<&Element>> {
        let it = &self.g.items[item];
        let Some(m) = it.master else { return Ok(None) };
        let Some(r) = self.obj(m).find("Clips/Clip") else { return Ok(None) };
        let clip = self.doc.resolve(r)?;
        let Some(core) = clip_core(clip) else { return Ok(None) };
        let Some(source_ref) = core.find("Source") else { return Ok(None) };
        let source = self.doc.resolve(source_ref)?;
        let Some(media_ref) = source.find("MediaSource/Media") else { return Ok(None) };
        Ok(Some(self.doc.resolve(media_ref)?))
    }

    /// `generator_type`: the generator fourcc when it is a known one.
    pub fn generator_type(&self, item: usize) -> Result<Option<i64>> {
        let Some(media) = self.media_element(item)? else { return Ok(None) };
        let stored = media.find_text("FilePath").unwrap_or("");
        if !is_digits(stored) {
            return Ok(None);
        }
        let v: i64 = stored.parse().unwrap_or(-1);
        const KNOWN: [i64; 5] = [1112293707, 1129270354, 1111577171, 1414680150, 1279607108];
        Ok(if KNOWN.contains(&v) { Some(v) } else { None })
    }

    /// `_bin_path`: the bins above an item, root excluded.
    pub fn bin_path(&self, item: usize, project_name: &str) -> String {
        let mut names = Vec::new();
        let mut parent = self.g.items[item].parent;
        while let Some(p) = parent {
            if self.g.items[p].parent.is_none() {
                break;
            }
            names.push(self.item_name(p, project_name));
            parent = self.g.items[p].parent;
        }
        names.reverse();
        names.join("/")
    }

    /// Sequence end: the last clip end.
    pub fn sequence_end(&self, s: &Sequence) -> Result<i64> {
        let mut end = 0;
        for t in s.video.iter().chain(&s.audio) {
            for c in &t.clips {
                end = end.max(self.end(c)?);
            }
        }
        Ok(end)
    }

    fn tick_field(&self, e: &Element, path: &str) -> Result<i64> {
        match e.find_text(path) {
            Some(t) if !t.is_empty() => py_int(t),
            _ => Ok(0),
        }
    }

    /// Track item start in ticks.
    pub fn start(&self, c: &TrackItem) -> Result<i64> {
        self.tick_field(self.obj(c.elem), "ClipTrackItem/TrackItem/Start")
    }

    /// Track item end in ticks.
    pub fn end(&self, c: &TrackItem) -> Result<i64> {
        self.tick_field(self.obj(c.elem), "ClipTrackItem/TrackItem/End")
    }

    /// Playback speed.
    pub fn speed(&self, c: &TrackItem) -> Result<f64> {
        match self.obj(c.clip).find_text("Clip/PlaybackSpeed") {
            Some(t) if !t.is_empty() => py_float(t),
            _ => Ok(1.0),
        }
    }

    /// Source ticks of `InPoint`/`OutPoint`, truncated by speed.
    pub fn source_ticks(&self, c: &TrackItem, tag: &str) -> Result<i64> {
        let raw = self.tick_field(self.obj(c.clip), &format!("Clip/{tag}"))?;
        let speed = self.speed(c)?;
        let v = raw as f64 / speed;
        if !v.is_finite() {
            return Err(Error::invalid("Premiere clip speed is invalid"));
        }
        Ok(v.trunc() as i64)
    }

    /// Reversed playback.
    pub fn reversed(&self, c: &TrackItem) -> bool {
        self.obj(c.clip).find_text("Clip/PlayBackwards") == Some("true")
    }

    /// Clip > Enable off.
    pub fn disabled(&self, c: &TrackItem) -> bool {
        self.obj(c.elem).find_text("ClipTrackItem/IsMuted") == Some("true")
    }

    /// A component's match name.
    pub fn match_name(&self, comp: &Component) -> String {
        let e = self.obj(comp.elem);
        match e.find_text("MatchName") {
            Some(m) if !m.is_empty() => m.to_string(),
            _ => e.find_text("FilterMatchName").unwrap_or("").to_string(),
        }
    }

    /// A parameter's display name.
    pub fn param_name(&self, p: usize) -> &str {
        self.obj(p).find_text("Name").unwrap_or("")
    }

    /// Track muted flag (video: `IsMuted`; audio: the fader's Mute parameter).
    pub fn track_muted(&self, t: &Track) -> Result<bool> {
        if t.media_type == "Audio" {
            let Some(p) = self.audio_param(t, "Mute", false)? else { return Ok(false) };
            let param = self.obj(p);
            if let Some(start) = param.find_text("StartKeyframe")
                && !start.is_empty()
            {
                return Ok(start.split(',').nth(1) == Some("true"));
            }
            return Ok(param.find_text("CurrentValue") == Some("true"));
        }
        Ok(self.obj(t.elem).find_text("ClipTrack/Track/IsMuted") == Some("true"))
    }

    /// Track lock.
    pub fn track_locked(&self, t: &Track) -> bool {
        self.obj(t.elem).find_text("ClipTrack/Track/IsLocked") == Some("true")
    }

    /// Track sync lock.
    pub fn track_sync_locked(&self, t: &Track) -> bool {
        self.obj(t.elem).find_text("ClipTrack/Track/IsSyncLocked") != Some("false")
    }

    /// An audio track's mixer parameter by name (premiere.py `_audio_track_param`; `Balance`
    /// falls back to the panner when `panner` is set).
    pub fn audio_param(&self, t: &Track, name: &str, panner: bool) -> Result<Option<usize>> {
        let e = self.obj(t.elem);
        let Some(r) = e.find("AudioTrack/ComponentOwner/Components") else { return Ok(None) };
        let chain = self.doc.resolve(r)?;
        for cr in chain.find_all("ComponentChain/Components/Component") {
            let comp = self.doc.resolve(cr)?;
            for pr in comp.find_all("AudioComponent/Component/Params/Param") {
                let pi = self.doc.resolve_index(pr)?;
                if self.obj(pi).find_text("Name") == Some(name) {
                    return Ok(Some(pi));
                }
            }
        }
        if panner && let Some(pr) = e.find("AudioTrack/Panner") {
            let p = self.doc.resolve(pr)?;
            for r in p.find_all("PanProcessor/AudioComponent/Component/Params/Param") {
                let pi = self.doc.resolve_index(r)?;
                if self.obj(pi).find_text("Name") == Some(name) {
                    return Ok(Some(pi));
                }
            }
        }
        Ok(None)
    }

    /// A sequence property-bag integer.
    pub fn bag_int(&self, s: &Sequence, key: &str) -> Result<Option<i64>> {
        match self.obj(s.elem).find(&format!("Node/Properties/{key}")) {
            Some(e) if !e.text_str().is_empty() => Ok(Some(py_int(e.text_str())?)),
            _ => Ok(None),
        }
    }

    /// A sequence's name.
    pub fn sequence_name(&self, s: &Sequence) -> String {
        self.obj(s.elem).find_text("Name").unwrap_or("").to_string()
    }
}
