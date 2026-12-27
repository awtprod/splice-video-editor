//! Open a Premiere sequence as a Splice project (premiere.py `open_project`).

use std::collections::HashMap;

use base64::Engine;
use serde_json::{Map, Value as Json, json};

use super::document::Document;
use super::model::{self, Graph, TICKS_PER_SECOND, TrackItem, View, secs};
use crate::py;
use crate::{Error, Result};

const AUDIO_SUFFIXES: [&str; 5] = [".wav", ".mp3", ".m4a", ".aac", ".aiff"];
const STILL_SUFFIXES: [&str; 4] = [".png", ".bmp", ".jpg", ".jpeg"];
/// Marker colours in Premiere's palette order.
pub const MARKER_COLORS: [&str; 8] = ["green", "red", "purple", "orange", "yellow", "white", "blue", "cyan"];
/// Transition match names Splice maps.
pub const TRANSITIONS: [(&str, &str, &str); 3] = [
    ("dissolve", "AE.ADBE Cross Dissolve New", "Cross Dissolve"),
    ("fade", "AE.ADBE Dip To Black", "Dip To Black"),
    ("wipe", "ADBE Wipe", "Wipe"),
];
/// Sound crossfades Splice reads as a dissolve.
pub const AUDIO_CROSSFADE_NAMES: [&str; 2] = ["Constant Gain", "Constant Power"];
/// Drop-frame display formats per NTSC timebase: (drop, non-drop).
pub const DROP_FRAME_DISPLAY: [(i64, (i64, i64)); 2] = [(8475667200, (102, 103)), (4237833600, (106, 107))];

/// How media paths become playback URLs (the reference's `_playback_url`): `None` keeps `src`
/// empty, as for any file outside Splice's media and asset folders.
pub type PlaybackUrl<'a> = &'a dyn Fn(&str) -> String;

/// Options for opening.
pub struct OpenOptions<'a> {
    /// Maps a media path to Splice's playback URL ("" when not under Splice's folders).
    pub playback_url: PlaybackUrl<'a>,
}

impl Default for OpenOptions<'_> {
    fn default() -> Self {
        OpenOptions { playback_url: &|_| String::new() }
    }
}

/// `PureWindowsPath(path).name`.
pub fn windows_name(path: &str) -> String {
    let mut p = path;
    // A drive ("C:") is not part of the name.
    if p.len() >= 2 && p.as_bytes()[1] == b':' && p.as_bytes()[0].is_ascii_alphabetic() {
        p = &p[2..];
    }
    let tail = p.rsplit(['/', '\\']).find(|s| !s.is_empty() && *s != ".").unwrap_or("");
    tail.to_string()
}

/// `str(PurePosixPath(path))`: repeated slashes and `.` components collapse, a trailing slash
/// goes (two leading slashes are kept, as POSIX allows).
pub fn posix_path(path: &str) -> String {
    if path.is_empty() {
        return ".".into();
    }
    let lead = if path.starts_with("//") && !path.starts_with("///") {
        "//"
    } else if path.starts_with('/') {
        "/"
    } else {
        ""
    };
    let parts: Vec<&str> = path.split('/').filter(|s| !s.is_empty() && *s != ".").collect();
    let body = parts.join("/");
    if body.is_empty() && lead.is_empty() { ".".into() } else { format!("{lead}{body}") }
}

/// `max(0, seconds)` keeping Python's int 0.
fn nonneg(s: f64) -> Json {
    if s > 0.0 { py::num(s) } else { py::int(0) }
}

fn suffix(path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or(path);
    match name.rfind('.') {
        Some(i) if i > 0 => name[i..].to_ascii_lowercase(),
        _ => String::new(),
    }
}

struct Ctx<'a> {
    v: View<'a>,
    project_name: String,
    data: &'a [u8],
}

/// Open sequence `index` of a project (bytes as stored), as premiere.py does.
pub fn open_project(data: &[u8], index: i64, options: &OpenOptions) -> Result<Json> {
    let mut doc = Document::from_bytes(data)?;
    let graph = model::parse(&mut doc)?;
    open_parsed(&doc, &graph, data, index, &[], options)
}

/// A transition that belongs to the end of one clip alone (a fade out): neither the reference nor
/// Splice reads it, since a transition is read from the clip it leads into.
#[derive(Clone, Debug)]
pub(super) struct Tail {
    pub transition: usize,
    pub clip: TrackItem,
    /// Its track: sound or picture, and the number.
    pub track: (bool, usize),
}

/// Every [`Tail`] of a sequence. (Where another clip starts at that cut, the transition is read as
/// the one into it.)
pub(super) fn tails(v: &View, sequence: &model::Sequence) -> Result<Vec<Tail>> {
    let mut found = Vec::new();
    for (audio, tracks) in [(false, &sequence.video), (true, &sequence.audio)] {
        for (n, track) in tracks.iter().enumerate() {
            for &transition in &track.transitions {
                let e = v.obj(transition);
                let tick = |p: &str| e.find_text(p).filter(|t| !t.is_empty()).map_or(Ok(0), model::py_int);
                let cut = secs(tick("TransitionTrackItem/TrackItem/Start")? + tick("TransitionTrackItem/Alignment")?);
                let mut clip = None;
                let mut read = false;
                for c in &track.clips {
                    read |= (secs(v.start(c)?) - cut).abs() < 0.05;
                    if (secs(v.end(c)?) - cut).abs() < 0.05 {
                        clip = Some(c.clone());
                    }
                }
                if let Some(clip) = clip.filter(|_| !read) {
                    found.push(Tail { transition, clip, track: (audio, n) });
                }
            }
        }
    }
    Ok(found)
}

/// The transitions in Premiere, of the sequence a project was opened on, that Splice does not show
/// (those of titles, and those at the end of a clip), as lines for the reader of the project. They
/// stay on a save back.
pub fn unseen_transitions(project: &Json) -> Vec<String> {
    let Some(raw) = project
        .get("premiereOriginal")
        .and_then(Json::as_str)
        .and_then(|o| base64::engine::general_purpose::STANDARD.decode(o.as_bytes()).ok())
    else {
        return vec![];
    };
    // (The project is read a second time for it: only one that can have any.)
    let mut clips = project.get("clips").and_then(Json::as_array).into_iter().flatten();
    let titles = clips.any(|c| c.get("type").and_then(Json::as_str) == Some("title"));
    let ends = |xml: &[u8]| std::str::from_utf8(xml).is_ok_and(|x| x.contains("<HasIncomingClip>false<"));
    if !titles && !super::document::decompress(&raw).is_ok_and(|(xml, _)| ends(&xml)) {
        return vec![];
    }
    let Ok(mut doc) = Document::from_bytes(&raw) else { return vec![] };
    let Ok(graph) = model::parse(&mut doc) else { return vec![] };
    let index = project.get("premiereSequence").and_then(Json::as_i64).unwrap_or(0);
    let Some(sequence) = usize::try_from(index).ok().and_then(|i| graph.sequences.get(i)) else { return vec![] };
    let ctx = Ctx { v: View { doc: &doc, g: &graph }, project_name: "source.prproj".into(), data: &raw };
    let mut found = Vec::new();
    for track in &sequence.video {
        for item in &track.clips {
            let source = graph.project_item(&doc, item);
            if source.and_then(|s| graph.items[s].media_path.clone()).is_some() {
                continue;
            }
            let Some(text) = ctx.v.component(item, "AE.ADBE Text") else { continue };
            let mut probe = Map::new();
            probe.insert("type".into(), Json::from("title"));
            probe.insert("transition".into(), Json::from("none"));
            if ctx.transition(track, item, &mut probe).is_err() || probe["transition"] == "none" {
                continue;
            }
            let name = text
                .params
                .iter()
                .find(|&&p| ctx.v.param_name(p) == "Source Text")
                .and_then(|&p| ctx.v.param(p).text())
                .unwrap_or_default();
            let at = secs(ctx.v.start(item).unwrap_or(0));
            found.push(format!(
                "The title \"{name}\" (at {at:.2} s) has a transition in Premiere that Splice does not show. It \
                 stays as it is when you save back; to change it, do it in Premiere."
            ));
        }
    }
    let ends: Vec<String> = (tails(&ctx.v, sequence).unwrap_or_default().iter())
        .map(|t| {
            let at = secs(ctx.v.end(&t.clip).unwrap_or(0));
            format!("{}{} at {at:.2} s", if t.track.0 { 'A' } else { 'V' }, t.track.1 + 1)
        })
        .collect();
    if !ends.is_empty() {
        let more = if ends.len() > 5 { format!(" and {} more", ends.len() - 5) } else { String::new() };
        found.push(format!(
            "Transitions at the end of a clip (a fade out) are in Premiere, and Splice does not show them: {}{more}. \
             Each stays at the end of its clip when you save back; to change one, do it in Premiere.",
            ends[..ends.len().min(5)].join(", ")
        ));
    }
    found
}

pub(crate) fn open_parsed(
    doc: &Document,
    graph: &Graph,
    data: &[u8],
    index: i64,
    seen: &[i64],
    options: &OpenOptions,
) -> Result<Json> {
    if seen.contains(&index) {
        return Err(Error::invalid("Premiere sequence nesting cycle is unsupported"));
    }
    if seen.len() >= 4 {
        return Err(Error::invalid("Premiere sequence nesting exceeds four levels"));
    }
    let ctx = Ctx { v: View { doc, g: graph }, project_name: "source.prproj".into(), data };
    if index < 0 || (!graph.sequences.is_empty() && index as usize >= graph.sequences.len()) {
        return Err(Error::invalid("Choose a sequence in this Premiere project"));
    }
    if graph.sequences.is_empty() {
        return ctx.media_only(options);
    }
    ctx.sequence(index as usize, seen, options)
}

impl Ctx<'_> {
    fn original(&self) -> String {
        base64::engine::general_purpose::STANDARD.encode(self.data)
    }

    fn out_seconds(&self, item: usize) -> Result<Option<f64>> {
        Ok(self.v.item_out(item)?.map(secs))
    }

    fn media_only(&self, options: &OpenOptions) -> Result<Json> {
        let mut media = Vec::new();
        if let Some(root) = self.v.g.root_item {
            let mut stack = vec![root];
            let mut order = Vec::new();
            fn visit(g: &Graph, at: usize, out: &mut Vec<usize>) {
                for &c in &g.items[at].children {
                    out.push(c);
                    visit(g, c, out);
                }
            }
            visit(self.v.g, root, &mut order);
            stack.clear();
            for item in order {
                let Some(path) = self.v.g.items[item].media_path.clone() else { continue };
                let duration = self.out_seconds(item)?.map(py::num).unwrap_or(py::int(0));
                let kind = if AUDIO_SUFFIXES.contains(&suffix(&path).as_str()) { "audio" } else { "video" };
                media.push(json!({"id": format!("m{}", media.len() + 1), "name": windows_name(&path), "src": (options.playback_url)(&path),
                    "duration": duration, "thumb": "", "type": kind, "path": path, "bin": self.v.bin_path(item, &self.project_name)}));
            }
        }
        Ok(
            json!({"name": "New sequence", "width": 1920, "height": 1080, "fps": 25, "media": media, "clips": [], "captions": [], "markers": [],
            "duration": 0, "trackState": {}, "trackCounts": {"video": 3, "audio": 3}, "premiereOriginal": self.original(),
            "premiereManaged": [], "premiereSequences": [], "premiereSequence": 0}),
        )
    }

    fn nested_index(&self, clip: &TrackItem) -> Result<Option<usize>> {
        let Some(source_ref) = self.v.obj(clip.clip).find("Clip/Source") else { return Ok(None) };
        let source = self.v.doc.resolve(source_ref)?;
        let Some(reference) = source.find("SequenceSource/Sequence") else { return Ok(None) };
        let uid = reference.get("ObjectURef");
        Ok(self.v.g.sequences.iter().position(|s| self.v.obj(s.elem).get("ObjectUID") == uid))
    }

    fn transition(&self, track: &model::Track, item: &TrackItem, clip: &mut Map<String, Json>) -> Result<()> {
        let start = secs(self.v.start(item)?);
        for &t in &track.transitions {
            let e = self.v.obj(t);
            let text = |tag: &str| e.find_text(&format!("TransitionTrackItem/{tag}")).unwrap_or("").to_string();
            let ticks = |s: &str| if s.is_empty() { Ok(0) } else { model::py_int(s) };
            let tstart = ticks(e.find_text("TransitionTrackItem/TrackItem/Start").unwrap_or(""))?;
            let tend = ticks(e.find_text("TransitionTrackItem/TrackItem/End").unwrap_or(""))?;
            let align = ticks(&text("Alignment"))?;
            let cut = secs(tstart + align);
            if (cut - start).abs() >= 0.05 {
                continue;
            }
            let match_name = text("MatchName");
            let style = if clip.get("type").and_then(Json::as_str) == Some("audio") {
                if AUDIO_CROSSFADE_NAMES.contains(&match_name.as_str()) { "dissolve" } else { "native" }
            } else {
                TRANSITIONS.iter().find(|(_, m, _)| *m == match_name).map(|(s, _, _)| *s).unwrap_or("native")
            };
            clip.insert("transition".into(), Json::from(style));
            clip.insert("transitionBefore".into(), py::num(secs(align)));
            clip.insert("transitionDuration".into(), py::num(secs(tend - tstart)));
            clip.insert("transitionMatchName".into(), Json::from(match_name));
            return Ok(());
        }
        Ok(())
    }

    fn sequence(&self, index: usize, seen: &[i64], options: &OpenOptions) -> Result<Json> {
        let v = &self.v;
        let g = v.g;
        let sequence = &g.sequences[index];
        let mut media: Vec<Map<String, Json>> = Vec::new();
        let mut clips: Vec<Map<String, Json>> = Vec::new();
        let mut managed: Vec<Json> = Vec::new();
        let mut identities: HashMap<String, String> = HashMap::new();
        let mut nested_ids: HashMap<(usize, &str), String> = HashMap::new();
        let mut native_ids: HashMap<(String, String), String> = HashMap::new();
        // Clip records with where they came from, for links and the enable flag.
        let mut origin: Vec<(&str, usize, usize)> = Vec::new();
        let find_media = |media: &mut Vec<Map<String, Json>>, id: &str| {
            media.iter().position(|m| m.get("id").and_then(Json::as_str) == Some(id))
        };
        for (track_type, tracks) in [("video", &sequence.video), ("audio", &sequence.audio)] {
            for (track_number, track) in tracks.iter().enumerate() {
                let ui_track = if track_type == "audio" { -(track_number as i64 + 1) } else { track_number as i64 + 1 };
                for (clip_index, item) in track.clips.iter().enumerate() {
                    let source_item = g.project_item(v.doc, item);
                    let start = secs(v.start(item)?);
                    let duration = secs(v.end(item)? - v.start(item)?);
                    let in_point = secs(v.source_ticks(item, "InPoint")?);
                    let time_remap = v.obj(item.clip).find("Clip/TimeRemapping").is_some();
                    let media_path = source_item.and_then(|s| g.items[s].media_path.clone());
                    if media_path.is_none() {
                        if let Some(text) = v.component(item, "AE.ADBE Text") {
                            let source_text = text
                                .params
                                .iter()
                                .find(|&&p| v.param_name(p) == "Source Text")
                                .map(|&p| v.param(p).text())
                                .unwrap_or(Some(String::new()))
                                .unwrap_or_default();
                            managed.push(json!([track_type, track_number, clip_index]));
                            origin.push((track_type, track_number, clip_index));
                            // (A title nothing has graded has no colour adjustments at all.)
                            let color = match v.lumetri_layers(item) {
                                (None, None) => Map::new(),
                                _ => v.read_effects(item)?.0,
                            };
                            let mut c = obj(
                                json!({"id": format!("c{}", clips.len() + 1), "mediaId": null, "start": start, "duration": duration,
                                "in": 0, "track": track_number + 1, "type": "title", "premiereTrack": track_number, "premiereIndex": clip_index,
                                "title": source_text, "color": color, "volume": 100, "transition": "none"}),
                            );
                            c.extend(v.read_extended(item)?);
                            clips.push(c);
                            continue;
                        }
                        let uid = source_item.and_then(|s| v.obj(g.items[s].elem).get("ObjectUID")).map(str::to_string);
                        if let Some(nested) = self.nested_index(item)? {
                            let key = (nested, track_type);
                            let identity = match nested_ids.get(&key) {
                                Some(i) => i.clone(),
                                None => {
                                    let identity = format!("m{}", media.len() + 1);
                                    nested_ids.insert(key, identity.clone());
                                    media.push(obj(json!({"id": identity, "name": v.sequence_name(&g.sequences[nested]), "src": "", "duration": 0,
                                        "thumb": "", "type": track_type, "nestedSequence": nested, "premiereItemUID": uid})));
                                    identity
                                }
                            };
                            let at = find_media(&mut media, &identity).expect("just inserted");
                            bump_duration(&mut media[at], in_point + duration);
                            managed.push(json!([track_type, track_number, clip_index]));
                            origin.push((track_type, track_number, clip_index));
                            let mut c = obj(
                                json!({"id": format!("c{}", clips.len() + 1), "mediaId": identity, "start": start, "duration": duration,
                                "in": in_point, "track": ui_track, "type": track_type, "nestedSequence": nested, "speed": v.speed(item)?,
                                "reverse": v.reversed(item), "nativeTimeRemap": time_remap, "premiereTrack": track_number, "premiereIndex": clip_index,
                                "title": "", "color": {}, "volume": 100, "transition": "none"}),
                            );
                            self.transition(track, item, &mut c)?;
                            clips.push(c);
                            continue;
                        }
                        let key = (
                            uid.clone().unwrap_or_else(|| format!("{track_type}-{track_number}-{clip_index}")),
                            track_type.to_string(),
                        );
                        let generator = match source_item {
                            Some(s) => v.generator_type(s)?,
                            None => None,
                        };
                        let identity = match native_ids.get(&key) {
                            Some(i) => i.clone(),
                            None => {
                                let identity = format!("m{}", media.len() + 1);
                                native_ids.insert(key, identity.clone());
                                let name = match source_item {
                                    Some(s) => v.item_name(s, &self.project_name),
                                    None => v.obj(item.subclip).find_text("Name").unwrap_or("").to_string(),
                                };
                                media.push(obj(json!({"id": identity, "name": name, "src": "", "duration": 0, "thumb": "", "type": track_type,
                                    "premiereItemUID": uid, "nativeGenerator": generator, "nativeUnsupported": source_item.is_none() || generator.is_none()})));
                                identity
                            }
                        };
                        let at = find_media(&mut media, &identity).expect("just inserted");
                        bump_duration(&mut media[at], in_point + duration);
                        managed.push(json!([track_type, track_number, clip_index]));
                        origin.push((track_type, track_number, clip_index));
                        let unsupported = if source_item.is_some() && generator.is_some() {
                            Json::Null
                        } else {
                            Json::from("Premiere source type is unavailable for preview and export")
                        };
                        let mut c = obj(
                            json!({"id": format!("c{}", clips.len() + 1), "mediaId": identity, "start": start, "duration": duration,
                            "in": in_point, "track": ui_track, "type": track_type, "speed": v.speed(item)?, "reverse": v.reversed(item),
                            "nativeTimeRemap": time_remap, "nativeUnsupported": unsupported, "premiereTrack": track_number, "premiereIndex": clip_index,
                            "title": "", "color": {}, "volume": 100, "transition": "none"}),
                        );
                        self.transition(track, item, &mut c)?;
                        clips.push(c);
                        continue;
                    }
                    let path = media_path.expect("checked above");
                    let source_item = source_item.expect("a media path comes from an item");
                    if !identities.contains_key(&path) {
                        let identity = format!("m{}", media.len() + 1);
                        identities.insert(path.clone(), identity.clone());
                        let duration = self.out_seconds(source_item)?.map(nonneg).unwrap_or(py::int(0));
                        media.push(obj(json!({"id": identity, "name": windows_name(&path), "src": (options.playback_url)(&path), "duration": duration,
                            "thumb": "", "type": track_type, "path": path, "bin": v.bin_path(source_item, &self.project_name)})));
                    }
                    managed.push(json!([track_type, track_number, clip_index]));
                    origin.push((track_type, track_number, clip_index));
                    let (color, volume) = v.read_effects(item)?;
                    let mut c = obj(
                        json!({"id": format!("c{}", clips.len() + 1), "mediaId": identities[&path], "start": start, "duration": duration,
                        "in": in_point, "track": ui_track, "type": track_type, "embeddedAudio": false, "speed": v.speed(item)?,
                        "reverse": v.reversed(item), "nativeTimeRemap": time_remap, "premiereTrack": track_number, "premiereIndex": clip_index,
                        "title": "", "color": color, "volume": volume, "transition": "none"}),
                    );
                    c.extend(v.read_extended(item)?);
                    self.transition(track, item, &mut c)?;
                    clips.push(c);
                }
            }
        }
        // Clip > Enable off, and links.
        let mut by_object: HashMap<String, usize> = HashMap::new();
        for (n, (kind, track, position)) in origin.iter().enumerate() {
            let tracks = if *kind == "audio" { &sequence.audio } else { &sequence.video };
            let item = &tracks[*track].clips[*position];
            if let Some(id) = v.obj(item.elem).get("ObjectID") {
                by_object.insert(id.to_string(), n);
            }
            if v.disabled(item) {
                clips[n].insert("enabled".into(), Json::Bool(false));
            }
        }
        for link_ref in v.obj(sequence.elem).find_all("PersistentGroupContainer/LinkContainer/Links/Link") {
            let link = v.doc.resolve(link_ref)?;
            let members: Vec<Option<usize>> = link
                .find_all("TrackItemGroup/TrackItems/TrackItem")
                .iter()
                .map(|r| r.get("ObjectRef").and_then(|id| by_object.get(id).copied()))
                .collect();
            if members.iter().flatten().count() >= 2 {
                let group = format!("premiere-link-{}", link.get("ObjectID").unwrap_or("None"));
                for m in members.into_iter().flatten() {
                    clips[m].insert("linkGroup".into(), Json::from(group.clone()));
                }
            }
        }
        // Unused media in the bins.
        if let Some(root) = g.root_item {
            let mut order = Vec::new();
            fn visit(g: &Graph, at: usize, out: &mut Vec<usize>) {
                for &c in &g.items[at].children {
                    out.push(c);
                    visit(g, c, out);
                }
            }
            visit(g, root, &mut order);
            for item in order {
                let path = g.items[item].media_path.clone();
                match path {
                    Some(path) if !identities.contains_key(&path) => {
                        let identity = format!("m{}", media.len() + 1);
                        identities.insert(path.clone(), identity.clone());
                        let kind = if AUDIO_SUFFIXES.contains(&suffix(&path).as_str()) { "audio" } else { "video" };
                        let duration = self.out_seconds(item)?.map(nonneg).unwrap_or(py::int(0));
                        media.push(obj(json!({"id": identity, "name": windows_name(&path), "src": (options.playback_url)(&path), "duration": duration,
                            "thumb": "", "type": kind, "path": path, "bin": v.bin_path(item, &self.project_name)})));
                    }
                    None => {
                        if let Some(generator) = v.generator_type(item)? {
                            let uid = v.obj(g.items[item].elem).get("ObjectUID").map(str::to_string);
                            let key = (uid.clone().unwrap_or_else(|| "None".into()), "video".to_string());
                            if let std::collections::hash_map::Entry::Vacant(e) = native_ids.entry(key) {
                                let identity = format!("m{}", media.len() + 1);
                                e.insert(identity.clone());
                                let duration = self.out_seconds(item)?.map(nonneg).unwrap_or(py::int(5));
                                media.push(obj(json!({"id": identity, "name": v.item_name(item, &self.project_name), "src": "", "duration": duration,
                                    "thumb": "", "type": "video", "bin": v.bin_path(item, &self.project_name), "premiereItemUID": uid, "nativeGenerator": generator})));
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        for m in media.iter_mut() {
            if m.get("path").and_then(Json::as_str).is_some_and(|p| STILL_SUFFIXES.contains(&suffix(p).as_str())) {
                m.insert("still".into(), Json::Bool(true));
            }
            if !py::truthy(m.get("duration")) {
                let id = m.get("id").cloned();
                let used = clips
                    .iter()
                    .filter(|c| c.get("mediaId") == id.as_ref())
                    .map(|c| c["in"].as_f64().unwrap_or(0.0) + c["duration"].as_f64().unwrap_or(0.0))
                    .fold(None, |a: Option<f64>, b| Some(a.map_or(b, |a| a.max(b))));
                m.insert("duration".into(), used.map(py::num).unwrap_or(py::int(0)));
            }
            if let Some(nested) = m.get("nestedSequence").and_then(Json::as_i64) {
                let mut chain = seen.to_vec();
                chain.push(index as i64);
                let mut child = open_parsed(v.doc, g, self.data, nested, &chain, options)?;
                if let Some(o) = child.as_object_mut() {
                    o.remove("premiereOriginal");
                    o.remove("premiereManaged");
                }
                m.insert("nestedProject".into(), child);
            }
        }
        let (width, height) = sequence.frame_size.unwrap_or((1920, 1080));
        let fps = match sequence.timebase {
            Some(tb) if tb != 0 => py::num(TICKS_PER_SECOND as f64 / tb as f64),
            _ => py::int(30),
        };
        let mut result = Map::new();
        result.insert("name".into(), Json::from(v.sequence_name(sequence)));
        result.insert("width".into(), Json::from(width));
        result.insert("height".into(), Json::from(height));
        result.insert("fps".into(), fps);
        // Start timecode and drop-frame.
        if let Some(tb) = sequence.timebase.filter(|&t| t != 0) {
            let zero = v.bag_int(sequence, "MZ.ZeroPoint")?.unwrap_or(0);
            let frames = model::round_half_even(zero as f64 / tb as f64) as i64;
            if frames > 0 {
                result.insert("startTimecode".into(), Json::from(frames));
            }
            if let Some((_, (drop, non_drop))) = DROP_FRAME_DISPLAY.iter().find(|(t, _)| *t == tb)
                && let Some(display) = v.bag_int(sequence, "MZ.Sequence.VideoTimeDisplayFormat")?
                && (display == *drop || display == *non_drop)
            {
                result.insert("dropFrame".into(), Json::Bool(display == *drop));
            }
        }
        let names: Vec<Json> = g.sequences.iter().map(|s| Json::from(v.sequence_name(s))).collect();
        result.insert("premiereSequences".into(), Json::Array(names));
        result.insert("premiereSequence".into(), Json::from(index));
        let duration = clips
            .iter()
            .map(|c| c["start"].as_f64().unwrap_or(0.0) + c["duration"].as_f64().unwrap_or(0.0))
            .fold(None, |a: Option<f64>, b| Some(a.map_or(b, |a| a.max(b))));
        // Track states.
        let mut track_state = Map::new();
        for (kind, tracks) in [("video", &sequence.video), ("audio", &sequence.audio)] {
            for (number, track) in tracks.iter().enumerate() {
                let key = format!("{kind}:{}", if kind == "video" { number as i64 + 1 } else { -(number as i64) - 1 });
                let hidden = kind == "video" && v.track_muted(track)?;
                let locked = v.track_locked(track);
                let sync = v.track_sync_locked(track);
                if locked || !sync || hidden {
                    let mut s = Map::new();
                    s.insert("locked".into(), Json::Bool(locked));
                    s.insert("syncLocked".into(), Json::Bool(sync));
                    if hidden {
                        s.insert("hidden".into(), Json::Bool(true));
                    }
                    track_state.insert(key.clone(), Json::Object(s));
                }
                if kind == "video"
                    && number == 3
                    && let Some(s) = track_state.get(&key).cloned()
                {
                    track_state.insert("title:4".into(), s);
                }
            }
        }
        let mut track_mix = Map::new();
        for (number, track) in sequence.audio.iter().enumerate() {
            let volume_param = v.audio_param(track, "Volume", true)?;
            let stored_volume = stored_audio_value(v, volume_param)?;
            let volume = stored_volume.unwrap_or(1.0);
            let balance = static_audio_value(v, v.audio_param(track, "Balance", true)?, 0.5)?;
            let gain = py::round(volume * 100.0, 4);
            // Without a stored level the reference's default is the int 1, so the gain is int 100.
            let gain_json = if stored_volume.is_none() { py::int(100) } else { py::num(gain) };
            let pan = py::round((balance - 0.5) * 200.0, 4);
            let mute = v.track_muted(track)?;
            if gain != 100.0 || pan != 0.0 || mute {
                track_mix.insert(
                    (-(number as i64) - 1).to_string(),
                    json!({"gain": gain_json, "pan": pan, "mute": mute, "solo": false}),
                );
            }
        }
        let mut captions = Vec::new();
        for (ti, track) in sequence.captions.iter().enumerate() {
            for (ci, caption) in track.captions.iter().enumerate() {
                let e = v.obj(caption.elem);
                let tick = |tag: &str| -> Result<i64> {
                    match e.find_text(&format!("DataClipTrackItem/ClipTrackItem/TrackItem/{tag}")) {
                        Some(t) if !t.is_empty() => model::py_int(t),
                        _ => Ok(0),
                    }
                };
                let payload = model::text_data(v.doc, e)?
                    .and_then(|d| v.doc.payload_ref(d))
                    .ok_or_else(|| Error::invalid("caption has no styled-text payload"))?;
                let fill = super::flatbuf::read_style_color(&payload, 2)?;
                captions.push(json!({"id": format!("caption-{ti}-{ci}"), "start": secs(tick("Start")?), "duration": secs(tick("End")? - tick("Start")?),
                    "text": caption.text, "track": ti, "fontFamily": super::flatbuf::read_font_family(&payload)?,
                    "fontSize": super::flatbuf::read_font_size(&payload)?, "fillColor": fill.map(py::hex_color),
                    "premiereCaptionTrack": ti, "premiereCaptionIndex": ci}));
            }
        }
        let mut warnings: Vec<Json> = Vec::new();
        if let Some(solo) = v.obj(sequence.elem).find_text("Node/Properties/AMM.CurrentSolo")
            && !solo.is_empty()
            && solo != "[]"
        {
            warnings.push(Json::from("Native Premiere track solo is preserved but cannot be edited in Splice."));
        }
        for clip in &clips {
            let source = media.iter().find(|m| m.get("id") == clip.get("mediaId"));
            if py::truthy(clip.get("nativeVolumeOutsideTrim")) {
                let label = source.and_then(|m| m.get("name")).and_then(Json::as_str).unwrap_or("Audio clip");
                warnings.push(Json::from(format!(
                    "{label} at {:.2}s: Premiere volume keys outside the source trim are preserved; preview and export use the clip's static volume.",
                    clip["start"].as_f64().unwrap_or(0.0)
                )));
            }
            if let Some(m) = source
                && m.get("nativeGenerator").is_some_and(|g| !g.is_null())
            {
                warnings.push(Json::from(format!(
                    "{} is a native Premiere generator; preview and export are unavailable.",
                    m["name"].as_str().unwrap_or("")
                )));
            }
        }
        let markers: Vec<Json> = sequence.markers.iter().map(|&m| marker_data(v.obj(m))).collect::<Result<_>>()?;
        result.insert("media".into(), Json::Array(media.into_iter().map(Json::Object).collect()));
        result.insert("clips".into(), Json::Array(clips.into_iter().map(Json::Object).collect()));
        result.insert("captions".into(), Json::Array(captions));
        result.insert("trackState".into(), Json::Object(track_state));
        result.insert("trackCounts".into(), json!({"video": sequence.video.len(), "audio": sequence.audio.len()}));
        result.insert("compatibilityWarnings".into(), Json::Array(warnings));
        result.insert("duration".into(), duration.map(py::num).unwrap_or(py::int(0)));
        result.insert("premiereOriginal".into(), Json::from(self.original()));
        result.insert("premiereManaged".into(), Json::Array(managed));
        result.insert("trackMix".into(), Json::Object(track_mix));
        result.insert("markers".into(), Json::Array(markers));
        Ok(Json::Object(result))
    }
}

fn obj(v: Json) -> Map<String, Json> {
    match v {
        Json::Object(m) => m,
        _ => Map::new(),
    }
}

fn bump_duration(m: &mut Map<String, Json>, value: f64) {
    let current = m.get("duration").and_then(Json::as_f64).unwrap_or(0.0);
    if value > current {
        m.insert("duration".into(), py::num(value));
    }
}

/// `_static_audio_value`.
pub fn static_audio_value(v: &View, param: Option<usize>, default: f64) -> Result<f64> {
    Ok(stored_audio_value(v, param)?.unwrap_or(default))
}

/// The stored static value of a mixer parameter, `None` when the reference would use its default.
pub fn stored_audio_value(v: &View, param: Option<usize>) -> Result<Option<f64>> {
    let Some(p) = param else { return Ok(None) };
    let e = v.obj(p);
    let raw = match e.find_text("CurrentValue") {
        Some(t) => Some(t.to_string()),
        None => e.find_text("StartKeyframe").and_then(|s| {
            let parts: Vec<&str> = s.split(',').collect();
            if !s.is_empty() && parts.len() > 1 { Some(parts[1].to_string()) } else { None }
        }),
    };
    raw.map(|r| model::py_float(&r)).transpose()
}

/// A sequence marker as Splice keeps it (`_marker_data`).
pub fn marker_data(e: &crate::xml::Element) -> Result<Json> {
    let blob = e.find("DVAMarker").ok_or_else(|| Error::invalid("marker has no DVAMarker payload"))?;
    let text = if blob.text_str().is_empty() { "{}" } else { blob.text_str() };
    let data: Json =
        serde_json::from_str(text).map_err(|e| Error::invalid(format!("Premiere marker is not valid JSON: {e}")))?;
    let inner = data.get("DVAMarker").filter(|v| v.is_object()).cloned().unwrap_or(json!({}));
    let s = |k: &str| inner.get(k).and_then(Json::as_str).unwrap_or("").to_string();
    let ticks = |v: Option<&Json>| -> Result<i64> {
        match v.and_then(|v| v.get("ticks")) {
            None => Ok(0),
            Some(Json::Number(n)) => n.as_i64().ok_or_else(|| Error::invalid("Premiere marker time is not an integer")),
            Some(Json::String(s)) => model::py_int(s),
            Some(_) => Err(Error::invalid("Premiere marker time is not an integer")),
        }
    };
    let start = ticks(inner.get("mStartTime"))?;
    let end = match inner.get("mDuration") {
        Some(d @ Json::Object(o)) if o.contains_key("ticks") => start + ticks(Some(d))?,
        _ => start,
    };
    let mut out = Map::new();
    out.insert("id".into(), Json::from(s("mMarkerID")));
    out.insert("name".into(), Json::from(s("mName")));
    out.insert("time".into(), py::num(secs(start)));
    let comments = s("mComment");
    if !comments.is_empty() {
        out.insert("note".into(), Json::from(comments.chars().take(4000).collect::<String>()));
    }
    let length = secs(end) - secs(start);
    if length > 1e-6 {
        out.insert("duration".into(), py::num(length));
    }
    let packed = inner.get("mCuePointList").and_then(Json::as_array).and_then(|cues| {
        cues.iter().find_map(|cue| {
            let raw = cue.get("mValue")?.as_str()?;
            let value: Json = serde_json::from_str(raw).ok()?;
            match value.get("color") {
                Some(Json::Number(n)) if n.is_i64() || n.is_u64() => n.as_i64(),
                _ => None,
            }
        })
    });
    let index = match packed {
        None => Some(match s("mType").as_str() {
            "Chapter" => 1,
            "Segmentation" => 2,
            "WebLink" => 3,
            _ => 0,
        }),
        Some(p) => MARKER_PACKED.iter().position(|&x| x == p),
    };
    if let Some(i) = index {
        out.insert("color".into(), Json::from(MARKER_COLORS[i]));
    }
    Ok(Json::Object(out))
}

/// Packed marker colours by palette index.
pub const MARKER_PACKED: [i64; 8] =
    [4281828977, 4281740498, 4289825711, 4280578025, 4281049552, 4294967295, 4294741314, 4292277273];
