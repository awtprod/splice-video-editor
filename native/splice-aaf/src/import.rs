//! An AAF composition as a Splice project: the reverse of a turnover, for files Splice wrote and
//! for other Edit Protocol files as far as their sound tracks go.
//!
//! The reference application has no AAF import; what it writes defines what comes back. Each
//! sound clip becomes an audio clip of the file its mob chain ends in (the consolidated WAV, or the
//! original file of a linked AAF), at its sample position, with its In point, clip gain (constant,
//! or keyframes from a varying gain), fades (dissolves against Filler, or SourceClip fade
//! properties), crossfades (Splice dissolves at the AAF cut point) and pan. Mono tracks that carry
//! the channels of one stereo or multichannel clip side by side (as the writer splits them) are
//! joined into one clip again. Whatever cannot come back is listed in `compatibilityWarnings`.
//!
//! The project is built in the reference shape and read by `splice_model::migrate`, so it is
//! validated exactly as an opened project is.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value as Json, json};

use crate::inspect::{Chain, Clip, Composition, Param, composition};
use crate::media::{base_name, unquote};
use crate::objects::AafError;
use crate::q::Q;
use crate::reader::Aaf;

/// A local path from an AAF locator: `file:` URLs (percent-decoded, drive letters and UNC hosts
/// kept), or a relative reference resolved against the AAF's folder.
pub fn locator_path(url: &str, base: Option<&Path>) -> Option<PathBuf> {
    let text = url.trim();
    if text.is_empty() || text.contains('\0') {
        return None;
    }
    if text.len() > 5 && text[..5].eq_ignore_ascii_case("file:") {
        let rest = &text[5..];
        let (host, path) = match rest.strip_prefix("//") {
            Some(r) => match r.find('/') {
                Some(i) => (&r[..i], &r[i..]),
                None => (r, ""),
            },
            None => ("", rest),
        };
        let path = unquote(path);
        if !host.is_empty() && !host.eq_ignore_ascii_case("localhost") {
            return Some(PathBuf::from(format!("\\\\{}{}", unquote(host), path.replace('/', "\\"))));
        }
        let b = path.as_bytes();
        if b.len() >= 3 && b[0] == b'/' && b[1].is_ascii_alphabetic() && b[2] == b':' {
            return Some(PathBuf::from(path[1..].replace('/', "\\")));
        }
        return Some(PathBuf::from(path));
    }
    if text.contains("://") {
        return None;
    }
    let relative = unquote(text);
    match base {
        Some(b) => Some(b.join(relative)),
        None => Some(PathBuf::from(relative)),
    }
}

fn seconds(samples: i64, rate: (i32, i32)) -> f64 {
    if rate.0 <= 0 || rate.1 <= 0 {
        return 0.0;
    }
    Q::int(samples).mul(Q::new(rate.1 as i128, rate.0 as i128)).to_f64()
}

fn ratio(p: (i32, i32)) -> f64 {
    if p.1 == 0 { 0.0 } else { p.0 as f64 / p.1 as f64 }
}

/// Channels of the file a chain ends in: the WAV Summary's `fmt `, the descriptor, or the
/// physical source's sound slots.
fn file_channels(chain: &Chain) -> i64 {
    if let Some(s) = &chain.summary
        && s.len() >= 24
        && &s[12..16] == b"fmt "
    {
        return u16::from_le_bytes([s[22], s[23]]) as i64;
    }
    chain.file_channels.unwrap_or(chain.physical_channels.max(1) as i64).max(1)
}

/// The channel of that file a clip plays (0-based).
fn file_channel(chain: &Chain, channels: i64) -> i64 {
    if channels <= 1 {
        return 0;
    }
    chain.physical_slot.or(chain.file_physical_track).map(|s| s - 1).unwrap_or(0).clamp(0, channels - 1)
}

struct Item {
    track: usize,
    clip: Clip,
    path: Option<PathBuf>,
    channel: i64,
    channels: i64,
    /// Seconds of the file at the clip's first sample.
    source_in: f64,
    crossfade_in: Option<(i64, i64)>,
}

/// The composition of `data` (an AAF file at `path`) as a reference-shaped Splice project.
pub fn project_json(data: &[u8], path: Option<&Path>) -> Result<Json, AafError> {
    let aaf = Aaf::read(data)?;
    let comp = composition(&aaf)?;
    Ok(build(&comp, path.and_then(Path::parent)))
}

fn build(comp: &Composition, base: Option<&Path>) -> Json {
    let mut warnings: Vec<String> = comp.warnings.clone();
    let (fps, tc_start, drop) = match comp.timecode {
        Some((start, _fps, drop, rate, _)) if rate.0 > 0 && rate.1 > 0 => {
            (Q::new(rate.0 as i128, rate.1 as i128), start, drop)
        }
        _ => match comp.picture.first() {
            Some(t) if t.rate.0 > 0 && t.rate.1 > 0 => (Q::new(t.rate.0 as i128, t.rate.1 as i128), 0, false),
            _ => {
                warnings.push("The AAF has no timecode track; the project is 25 fps from 00:00:00:00.".into());
                (Q::int(25), 0, false)
            }
        },
    };
    if !comp.picture.is_empty() {
        warnings.push(format!(
            "{} picture track{} (a picture guide) not imported; sound only.",
            comp.picture.len(),
            if comp.picture.len() == 1 { "" } else { "s" }
        ));
    }
    let mut items: Vec<Item> = Vec::new();
    for (ti, track) in comp.tracks.iter().enumerate() {
        if !track.skipped.is_empty() {
            let mut kinds = track.skipped.clone();
            kinds.sort();
            kinds.dedup();
            warnings.push(format!("Track {}: {} not imported.", track.name, kinds.join(", ")));
        }
        for clip in &track.clips {
            let Some(chain) = &clip.chain else {
                warnings.push(format!(
                    "Track {}: a clip at sample {} does not lead to a master clip and file (nested composition or missing mob); not imported.",
                    track.name, clip.record
                ));
                continue;
            };
            let channels = file_channels(chain);
            let file_url = chain.locators.first().or(chain.physical_locators.first());
            let path = file_url.and_then(|u| locator_path(u, base));
            let source_in = seconds(clip.start, chain.master_rate) + seconds(chain.master_start, chain.file_rate);
            items.push(Item {
                track: ti,
                clip: clip.clone(),
                path,
                channel: file_channel(chain, channels),
                channels,
                source_in,
                crossfade_in: None,
            });
        }
        // crossfades: the incoming clip starts at the transition, the outgoing one ends after it
        for t in track.transitions.iter().filter(|t| t.kind == "crossfade") {
            let end = t.at + t.length;
            if let Some(incoming) = items.iter_mut().find(|i| i.track == ti && i.clip.record == t.at) {
                incoming.crossfade_in = Some((t.length, t.cut));
                incoming.clip.record += t.cut;
                incoming.clip.length -= t.cut;
                incoming.source_in += seconds(t.cut, track.rate);
            }
            if let Some(outgoing) =
                items.iter_mut().find(|i| i.track == ti && i.clip.record + i.clip.length == end && i.clip.record < t.at)
            {
                outgoing.clip.length -= t.length - t.cut;
            }
        }
    }
    // join mono tracks that carry the channels of one multichannel clip
    let mut joined: Vec<(Vec<usize>, usize)> = Vec::new(); // (item indices, track)
    let mut used = vec![false; items.len()];
    for i in 0..items.len() {
        if used[i] {
            continue;
        }
        used[i] = true;
        let mut group = vec![i];
        if items[i].channels > 1 && items[i].channel == 0 {
            let mut want = 1;
            for j in i + 1..items.len() {
                if used[j] || want >= items[i].channels {
                    continue;
                }
                let (a, b) = (&items[i], &items[j]);
                let same = b.channel == want
                    && b.track > items[*group.last().expect("group")].track
                    && a.path == b.path
                    && a.clip.record == b.clip.record
                    && a.clip.length == b.clip.length
                    && a.source_in == b.source_in
                    && a.clip.gain == b.clip.gain
                    && a.clip.pan == b.clip.pan
                    && a.clip.fade_in == b.clip.fade_in
                    && a.clip.fade_out == b.clip.fade_out
                    && a.crossfade_in == b.crossfade_in;
                if same {
                    used[j] = true;
                    group.push(j);
                    want += 1;
                }
            }
            if (group.len() as i64) < items[i].channels {
                for &j in &group[1..] {
                    used[j] = false;
                }
                group.truncate(1);
            }
        }
        joined.push((group.clone(), items[i].track));
    }
    // tracks in AAF order, joined tracks taking their first track's place
    let mut track_numbers: BTreeMap<usize, i64> = BTreeMap::new();
    let mut ordered: Vec<usize> = joined.iter().map(|(_, t)| *t).collect();
    ordered.sort();
    ordered.dedup();
    for (n, t) in ordered.iter().enumerate() {
        track_numbers.insert(*t, -(n as i64 + 1));
    }
    let mut media: Vec<Json> = Vec::new();
    let mut media_ids: BTreeMap<String, String> = BTreeMap::new();
    let mut clips: Vec<Json> = Vec::new();
    let mut track_mix = Map::new();
    for (ti, track) in comp.tracks.iter().enumerate() {
        if let (Some(Param::Constant(p)), Some(&n)) = (&track.pan, track_numbers.get(&ti)) {
            track_mix.insert(n.to_string(), json!({ "pan": ratio(*p) * 200.0 - 100.0 }));
        }
    }
    for (n, (group, track)) in joined.iter().enumerate() {
        let item = &items[group[0]];
        let rate = comp.tracks[item.track].rate;
        let chain = item.clip.chain.as_ref().expect("items have chains");
        let key = item
            .path
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| format!("offline:{}", chain.file));
        let media_id = match media_ids.get(&key) {
            Some(id) => id.clone(),
            None => {
                let id = format!("aaf-media-{}", media.len() + 1);
                let name = item
                    .path
                    .as_ref()
                    .map(|p| base_name(&p.to_string_lossy()))
                    .filter(|n| !n.is_empty())
                    .unwrap_or_else(|| chain.file.clone());
                let file_rate = if chain.file_rate.1 > 0 {
                    chain.file_rate.0 as i64 / chain.file_rate.1.max(1) as i64
                } else {
                    48000
                };
                let mut m = json!({
                    "id": id, "name": name, "src": "", "type": "audio",
                    "duration": seconds(chain.file_length, chain.file_rate),
                    "audioStreamDetails": [{"index": 0, "channels": item.channels}],
                    "audioSampleRate": file_rate,
                });
                if let Some(p) = &item.path {
                    m["path"] = json!(p.to_string_lossy());
                    m["sourcePath"] = json!(p.to_string_lossy());
                    if !p.is_file() {
                        warnings.push(format!(
                            "{name}: the file is not on this machine ({}); the clip is offline.",
                            p.display()
                        ));
                    }
                } else {
                    warnings.push(format!("{name}: the AAF names no file for this sound; the clip is offline."));
                }
                media.push(m);
                media_ids.insert(key, id.clone());
                id
            }
        };
        let clip = &item.clip;
        let start = seconds(clip.record, rate);
        let mut c = json!({
            "id": format!("aaf-clip-{}", n + 1), "mediaId": media_id, "type": "audio",
            "track": track_numbers[track], "start": start,
            "duration": seconds(clip.record + clip.length, rate) - start,
            "in": item.source_in, "title": "", "volume": 100, "transition": "none",
        });
        if group.len() == 1 && item.channels == 2 {
            c["channelMap"] = json!(if item.channel == 0 { "left" } else { "right" });
        } else if group.len() == 1 && item.channels > 2 {
            warnings.push(format!(
                "{}: channel {} of a {}-channel file is on its own track; Splice plays all its channels there.",
                chain.master,
                item.channel + 1,
                item.channels
            ));
        }
        match &clip.gain {
            Some(Param::Constant(g)) => {
                let v = ratio(*g) * 100.0;
                if v > 200.0 {
                    warnings.push(format!(
                        "{}: clip gain {:.1} dB is above Splice's +6 dB; set to +6 dB.",
                        chain.master,
                        20.0 * (v / 100.0).log10()
                    ));
                }
                c["volume"] = json!(v.clamp(0.0, 200.0));
            }
            Some(Param::Varying(points, _)) => {
                let length_s = seconds(clip.length, rate);
                let keys: Vec<Json> = points
                    .iter()
                    .map(|(t, v)| json!({"time": ratio(*t) * length_s, "value": (ratio(*v) * 100.0).clamp(0.0, 200.0)}))
                    .collect();
                c["keyframes"] = json!({ "volume": keys });
            }
            None => {}
        }
        match &clip.pan {
            Some(Param::Constant(p)) => c["pan"] = json!(ratio(*p) * 200.0 - 100.0),
            Some(Param::Varying(points, _)) => {
                if let Some((_, v)) = points.first() {
                    c["pan"] = json!(ratio(*v) * 200.0 - 100.0);
                }
                warnings.push(format!("{}: moving clip pan imported as its first value.", chain.master));
            }
            None => {}
        }
        let fade_in = if clip.fade_in != 0 { clip.fade_in } else { clip.fade_in_property.unwrap_or(0) };
        let fade_out = if clip.fade_out != 0 { clip.fade_out } else { clip.fade_out_property.unwrap_or(0) };
        if fade_in > 0 {
            c["fadeIn"] = json!(seconds(fade_in, rate));
        }
        if fade_out > 0 {
            c["fadeOut"] = json!(seconds(fade_out, rate));
        }
        if let Some((length, cut)) = item.crossfade_in {
            c["transition"] = json!("dissolve");
            c["transitionDuration"] = json!(seconds(length, rate));
            c["transitionBefore"] = json!(seconds(cut, rate));
        }
        clips.push(c);
    }
    let rate_value = if fps.denom() == 1 { json!(fps.numer() as i64) } else { json!(fps.to_f64()) };
    json!({
        "name": if comp.name.is_empty() { "Imported AAF".to_string() } else { comp.name.clone() },
        "width": 1920, "height": 1080, "fps": rate_value,
        "startTimecode": tc_start, "dropFrame": drop,
        "media": media, "clips": clips, "trackMix": track_mix,
        "compatibilityWarnings": warnings,
    })
}

/// The composition of an AAF as a validated `splice-model` project.
pub fn project(data: &[u8], path: Option<&Path>) -> Result<(splice_model::migrate::Imported, Vec<String>), String> {
    let value = project_json(data, path).map_err(|e| e.0)?;
    let warnings: Vec<String> = value["compatibilityWarnings"]
        .as_array()
        .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect())
        .unwrap_or_default();
    let imported = splice_model::migrate::import_reference(&value, splice_model::migrate::ImportOptions::default())
        .map_err(|e| e.to_string())?;
    Ok((imported, warnings))
}
