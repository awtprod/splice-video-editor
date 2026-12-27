//! Timeline item rows: a picture or sound of a media clip at full speed, and sound crossfades
//! (`resolve/items.py`, ported from ai-agent-resolve, where the field map reproduced 5,054 of
//! Resolve 21.1's own items and 112 of its sound transitions field for field).
//!
//! An item copies a few facts of its media clip (name, path, start, length, rate, channels), is
//! placed (`Start`, `Duration`, `In` as text frame counts counted from frame 0, the track and its
//! place in the track's `Items` vector, the link list in `FieldsBlob`), and every other column
//! holds the one value every plain item Resolve wrote holds.

use super::blobs::{self, Kd, Pb};
use super::codec::{
    self, CodecError, KD_STRING, envelope, envelope2, kd_decode, kd_encode, kd_entry, parse_envelope, pb_decode,
    pb_encode, pb_get, pbb, pbi, unwrap_max,
};
use super::mediapool::{ClipRows, MResult, MediaPoolError, guarded, refuse, standard_rates, start_seconds};
use super::rows::{self, Frac, Row, Value};

pub const PICTURE: &str = "Sm2TiVideoClip";
pub const SOUND: &str = "Sm2TiAudioClip";
pub const TRANSITION: &str = "Sm2TiTransition";
pub const MAX_FRAMES: i64 = 24 * 3600 * 60;
const CHANNEL_BASE: u32 = 0x4000;

/// The columns of Resolve 21.1's `Sm2TiItem`.
pub const ITEM_COLUMNS: [&str; 58] = [
    "Sm2TiItem_id",
    "DbType",
    "Name",
    "Start",
    "Duration",
    "Track",
    "LinkedItemSync",
    "MarkersBA",
    "UiMemento",
    "Flags",
    "PriorityIndex",
    "In",
    "MediaRef",
    "MediaStartTime",
    "MediaFilePath",
    "MediaReelNumber",
    "MediaTimemapBA",
    "Group",
    "pLmVerTable",
    "pAuxLmVerTable",
    "Thumbnail",
    "ThumbnailDirtyFlag",
    "RenderTextEnabled",
    "RenderTextGanged",
    "RenderTextPrefixed",
    "TextRenderItemVec",
    "LastChangedTime",
    "LastRenderedTime",
    "IsMarkedForCaching",
    "IsForceConformed",
    "MatchConflictState",
    "MediaTrackIdx",
    "PrettyType",
    "Resolution",
    "EffectFiltersBA",
    "IsPreConformed",
    "PreConformMediaExtents",
    "ImportExportMetadataBA",
    "MediaFrameRate",
    "Sm2TiTrack_id",
    "VirtualAudioTrackBA",
    "MixedFrameRateAlignment",
    "UseOppositeSrcForLeftEye",
    "UseOppositeSrcForRightEye",
    "WasDisbanded",
    "CurrentSelectorIdx",
    "AlignmentType",
    "Position",
    "RenderCacheBA",
    "ClipGroup",
    "MediaMetadata",
    "FieldsBlob",
    "CompositionTable",
    "BlobLockSysId",
    "OriginalClip",
    "Sm2TiItem_Owner_id",
    "CompTableLockSysId",
    "VersionTableLockSysId",
];

/// Columns a later edit fills in; a fresh item has them NULL (the tag names what it carries).
pub const LATER_COLUMNS: [(&str, &str); 6] = [
    ("pLmVerTable", "grade"),
    ("CompositionTable", "Fusion composition"),
    ("EffectFiltersBA", "effects"),
    ("ImportExportMetadataBA", "import metadata"),
    ("MarkersBA", "markers"),
    ("MediaMetadata", "item metadata"),
];

fn n() -> Value {
    Value::Null
}

fn i(v: i64) -> Value {
    Value::Integer(v)
}

fn s(v: &str) -> Value {
    Value::Text(v.into())
}

/// The value every plain picture and sound item of the two Resolve 21.1 saves holds.
fn item_constants() -> Row {
    rows::row(vec![
        ("Track", n()),
        ("LinkedItemSync", n()),
        ("UiMemento", i(0)),
        ("Flags", i(0)),
        ("PriorityIndex", i(0)),
        ("MediaReelNumber", n()),
        ("Group", n()),
        ("pAuxLmVerTable", n()),
        ("Thumbnail", n()),
        ("ThumbnailDirtyFlag", i(1)),
        ("RenderTextEnabled", i(1)),
        ("RenderTextGanged", i(1)),
        ("RenderTextPrefixed", i(1)),
        ("TextRenderItemVec", n()),
        ("LastChangedTime", i(0)),
        ("LastRenderedTime", i(0)),
        ("IsMarkedForCaching", i(0)),
        ("IsForceConformed", i(1)),
        ("MatchConflictState", i(0)),
        ("PrettyType", n()),
        ("Resolution", n()),
        ("IsPreConformed", i(0)),
        ("MixedFrameRateAlignment", Value::Real(0.0)),
        ("UseOppositeSrcForLeftEye", i(0)),
        ("UseOppositeSrcForRightEye", i(0)),
        ("WasDisbanded", i(0)),
        ("AlignmentType", n()),
        ("Position", n()),
        ("RenderCacheBA", n()),
        ("ClipGroup", n()),
        ("BlobLockSysId", s("")),
        ("OriginalClip", n()),
        ("Sm2TiItem_Owner_id", n()),
        ("CompTableLockSysId", s("")),
        ("VersionTableLockSysId", s("")),
    ])
}

const PRECONFORM_PICTURE: [u8; 16] = [0, 0, 1, 0, 0, 0, 0x30, 0xc2, 0, 0, 1, 0, 0, 0, 0x30, 0x42];
/// `FieldsBlob` #2 of a plain picture item.
pub const PICTURE_TAIL: [u8; 16] = [0, 0, 0, 0, 0, 0, 0, 6, 0, 0, 0, 0, 0xff, 0xff, 0xff, 0xff];

/// Resolve's crossfade menu names -> their `PrettyType`.
pub fn sound_kind(name: &str) -> Option<&'static str> {
    match name {
        "Cross Fade 0 dB" => Some("Cross Fade 0DB"),
        "Cross Fade +3 dB" => Some("Cross Fade +3DB"),
        _ => None,
    }
}

/// Every `PrettyType` the writer authors.
pub const SOUND_PRETTY: [&str; 2] = ["Cross Fade 0DB", "Cross Fade +3DB"];

/// Splice's audio crossfade names -> Resolve's menu names.
pub fn splice_fade(name: &str) -> Option<&'static str> {
    match name {
        "Constant Gain" => Some("Cross Fade 0 dB"),
        "Constant Power" => Some("Cross Fade +3 dB"),
        _ => None,
    }
}

pub const MIN_TRANSITION: i64 = 2;
pub const MAX_TRANSITION: i64 = 16;
pub const SOUND_FIELD: [u8; 18] =
    [0, 0, 0, 0x2c, 0x78, 0x9c, 0x63, 0x66, 0x60, 0x64, 0x20, 0x16, 0, 0, 0, 0xda, 0, 0x05];

fn transition_constants() -> Row {
    let mut r = rows::row(vec![
        ("Name", s("Transition")),
        ("UiMemento", i(0)),
        ("Flags", i(0)),
        ("PriorityIndex", i(0)),
        ("ThumbnailDirtyFlag", i(1)),
        ("RenderTextEnabled", i(1)),
        ("RenderTextGanged", i(1)),
        ("RenderTextPrefixed", i(1)),
        ("IsForceConformed", i(1)),
        ("MatchConflictState", i(0)),
        ("IsPreConformed", i(0)),
        ("MixedFrameRateAlignment", Value::Real(0.0)),
        ("UseOppositeSrcForLeftEye", i(0)),
        ("UseOppositeSrcForRightEye", i(0)),
        ("WasDisbanded", i(0)),
        ("CurrentSelectorIdx", i(0)),
        ("BlobLockSysId", s("")),
        ("CompTableLockSysId", s("")),
        ("VersionTableLockSysId", s("")),
    ]);
    for c in [
        "Track",
        "LinkedItemSync",
        "MarkersBA",
        "In",
        "MediaRef",
        "MediaStartTime",
        "MediaFilePath",
        "MediaReelNumber",
        "MediaTimemapBA",
        "Group",
        "pLmVerTable",
        "pAuxLmVerTable",
        "Thumbnail",
        "TextRenderItemVec",
        "LastChangedTime",
        "LastRenderedTime",
        "IsMarkedForCaching",
        "MediaTrackIdx",
        "Resolution",
        "EffectFiltersBA",
        "PreConformMediaExtents",
        "ImportExportMetadataBA",
        "MediaFrameRate",
        "VirtualAudioTrackBA",
        "RenderCacheBA",
        "ClipGroup",
        "MediaMetadata",
        "CompositionTable",
        "OriginalClip",
        "Sm2TiItem_Owner_id",
    ] {
        r.insert(c.into(), Value::Null);
    }
    r
}

fn item_err(code: &str, message: impl Into<String>) -> MediaPoolError {
    refuse(code, message, "")
}

fn bad_media(why: impl Into<String>) -> MediaPoolError {
    refuse("bad_media", why, "use a media clip Resolve saved, or one authored from facts")
}

/// What an item takes from its clip.
#[derive(Debug, Clone)]
pub struct MediaView {
    /// Media id.
    pub media_id: String,
    /// Pool name.
    pub name: String,
    /// Path Resolve reads.
    pub path: String,
    /// Has a picture.
    pub picture: bool,
    /// Channels per sound stream.
    pub channels: Vec<i64>,
    /// `MediaFrameRate` bytes.
    pub rate_bytes: Vec<u8>,
    /// The rate.
    pub rate: Frac,
    /// Media start in seconds.
    pub start_seconds: f64,
    /// The last frame's time.
    pub last_seconds: f64,
    /// The first sound track's start (picture clips).
    pub sound_start: Option<f64>,
    /// Picture frames.
    pub frames: Option<i64>,
    /// Seconds of sound.
    pub sound_seconds: Option<f64>,
    /// Frames of sound at the rate.
    pub sound_frames: Option<i64>,
}

fn kd_map(value: &[u8], what: &str) -> MResult<Vec<(String, Kd)>> {
    let mut out: Vec<(String, Kd)> = Vec::new();
    for e in kd_decode(value, what)? {
        if out.iter().any(|(k, _)| *k == e.key) {
            return Err(bad_media(format!("{what} holds '{}' twice", e.key)));
        }
        out.push((e.key, e.value));
    }
    Ok(out)
}

fn kget<'a>(m: &'a [(String, Kd)], k: &str) -> Option<&'a Kd> {
    m.iter().find(|(key, _)| key == k).map(|(_, v)| v)
}

fn rate_of(data: Option<&Kd>, what: &str) -> MResult<(Vec<u8>, Frac)> {
    let Some(Kd::Bytes(Some(data))) = data else {
        return Err(bad_media(format!("{what} is not a frame rate (a double and 8 zero bytes)")));
    };
    if data.len() != 16 || data[8..].iter().any(|b| *b != 0) {
        return Err(bad_media(format!("{what} is not a frame rate (a double and 8 zero bytes)")));
    }
    let value = f64::from_le_bytes(data[..8].try_into().expect("8"));
    match standard_rates().into_iter().find(|r| r.f64() == value) {
        Some(r) => Ok((data.clone(), r)),
        None => Err(bad_media(format!("{what} {} is not exactly a standard rate", crate::py::repr_f64(value)))),
    }
}

fn whole(v: Option<&Kd>, what: &str) -> MResult<i64> {
    match v {
        Some(Kd::Int(i)) => Ok(*i),
        Some(Kd::UInt(u)) => Ok(*u as i64),
        _ => Err(bad_media(format!("{what} is not a int"))),
    }
}

fn first_track(info: &Row) -> MResult<Vec<(String, Kd)>> {
    let blob = rows::blob(info, "TracksBA")
        .ok_or_else(|| MediaPoolError::from(CodecError("TracksBA is not a keyed dict".into())))?;
    let tracks = kd_map(blob, "TracksBA")?;
    if tracks.len() != 1 {
        return Err(bad_media(format!("an audio info has {} tracks, not one", tracks.len())));
    }
    match &tracks[0].1 {
        Kd::Bytes(Some(b)) => kd_map(b, "TracksBA track"),
        _ => Err(MediaPoolError::from(CodecError("TracksBA track is not a keyed dict".into()))),
    }
}

/// A file's full path from its folder and name: a Windows folder joins with a backslash, any other
/// with a slash, and a folder that already ends in the separator (the root) is not given a second.
pub fn media_path(folder: &str, name: &str) -> String {
    let windows = folder.contains('\\') || (folder.len() > 1 && folder.as_bytes()[1] == b':');
    let sep = if windows { '\\' } else { '/' };
    if folder.ends_with(sep) { format!("{folder}{name}") } else { format!("{folder}{sep}{name}") }
}

/// The values an item takes from `clip`.
pub fn media_view(clip: &ClipRows) -> MResult<MediaView> {
    guarded(
        "bad_media",
        (|| {
            let row =
                clip.video.as_ref().or(clip.audio.first()).ok_or_else(|| bad_media("the clip has no info row"))?;
            let blob = rows::blob(row, "Clip")
                .ok_or_else(|| MediaPoolError::from(CodecError("Clip is not an enveloped message".into())))?;
            let fields = pb_decode(&codec::unwrap(blob, "Clip")?, "Clip")?;
            let folder = fields[pb_get(&fields, 1, "Clip")?].2.bytes().unwrap_or_default().to_vec();
            let name = fields[pb_get(&fields, 2, "Clip")?].2.bytes().unwrap_or_default().to_vec();
            let text = |b: Vec<u8>| {
                String::from_utf8(b).map_err(|e| MediaPoolError::from(CodecError(format!("UnicodeDecodeError: {e}"))))
            };
            let path = media_path(&text(folder)?, &text(name)?);
            let mut channels = Vec::new();
            for info in &clip.audio {
                channels.push(whole(kget(&first_track(info)?, "NumChannels"), "NumChannels")?);
            }
            let (mut sound_seconds, mut sound_samples) = (None, None);
            if let Some(first) = clip.audio.first() {
                let track = first_track(first)?;
                let samples = whole(kget(&track, "Duration"), "Duration")?;
                let sample_rate = whole(kget(&track, "SampleRate"), "SampleRate")?;
                if sample_rate <= 0 || samples < 0 {
                    return Err(bad_media("the first audio track has no samples or no sample rate"));
                }
                sound_seconds = Some(samples as f64 / sample_rate as f64);
                sound_samples = Some(Frac::new(samples as i128, sample_rate as i128));
            }
            let (rate_data, rate, start, last, picture_frames);
            if let Some(video) = &clip.video {
                let tblob = rows::blob(video, "Time")
                    .ok_or_else(|| MediaPoolError::from(CodecError("Time is not a keyed dict".into())))?;
                let time = kd_map(tblob, "Time")?;
                (rate_data, rate) = rate_of(kget(&time, "FrameRate"), "Time.FrameRate")?;
                let frames = whole(kget(&time, "NumFrames"), "Time.NumFrames")?;
                if frames < 1 {
                    return Err(bad_media("Time.NumFrames is below 1"));
                }
                let timecode = match kget(&time, "Timecode") {
                    None | Some(Kd::Str(None)) => None,
                    Some(Kd::Str(Some(s))) => Some(s.clone()),
                    _ => return Err(bad_media("Time.Timecode is not text")),
                };
                let double = rate.f64();
                start = start_seconds(timecode.as_deref(), rate)?;
                last = frames as f64 / double - 1.0 / double;
                picture_frames = Some(frames);
            } else {
                let mblob = rows::blob(&clip.media, "FieldsBlob").ok_or_else(|| {
                    MediaPoolError::from(CodecError("Sm2MpMedia.FieldsBlob is not an enveloped message".into()))
                })?;
                let media_fields = pb_decode(&codec::unwrap(mblob, "Sm2MpMedia.FieldsBlob")?, "Sm2MpMedia.FieldsBlob")?;
                let inner = media_fields[pb_get(&media_fields, 2, "Sm2MpMedia.FieldsBlob")?]
                    .2
                    .bytes()
                    .unwrap_or_default()
                    .to_vec();
                let inner = pb_decode(&inner, "FieldsBlob #2")?;
                let rf = &inner[pb_get(&inner, 1, "FieldsBlob #2")?];
                if rf.1 != 1 {
                    return Err(bad_media("Sm2MpMedia.FieldsBlob #2.#1 is not a double"));
                }
                let mut padded = rf.2.bytes().unwrap_or_default().to_vec();
                padded.extend([0u8; 8]);
                (rate_data, rate) = rate_of(Some(&Kd::Bytes(Some(padded))), "the sound clip's import rate")?;
                let double = rate.f64();
                let first = first_track(&clip.audio[0])?;
                start = match kget(&first, "StartTime") {
                    Some(Kd::Double(d)) => *d,
                    _ => return Err(bad_media("StartTime is not a float")),
                };
                if !start.is_finite() {
                    return Err(bad_media("the first audio track's StartTime is not finite"));
                }
                last = sound_seconds.unwrap_or(0.0) * double / double - 1.0 / double;
                picture_frames = None;
            }
            let name_value = rows::text(&clip.media, "Name").ok_or_else(|| bad_media("Sm2MpMedia.Name is not text"))?;
            let mut sound_start = None;
            if clip.video.is_some() && !clip.audio.is_empty() {
                sound_start = match kget(&first_track(&clip.audio[0])?, "StartTime") {
                    Some(Kd::Double(d)) => Some(*d),
                    Some(Kd::Int(i)) => Some(*i as f64),
                    Some(Kd::UInt(u)) => Some(*u as f64),
                    _ => None,
                };
            }
            Ok(MediaView {
                media_id: clip.media_id(),
                name: name_value.to_string(),
                path,
                picture: clip.video.is_some(),
                channels,
                rate_bytes: rate_data,
                rate,
                start_seconds: start,
                last_seconds: last,
                sound_start,
                frames: picture_frames,
                sound_seconds,
                sound_frames: sound_samples.map(|s| s.times(rate).ceil() as i64),
            })
        })(),
    )
}

/// Seconds within which a clip's picture timecode and sound start count as the same start.
pub const SAME_START: f64 = 1e-6;

/// Whether `view` is a picture clip whose sound track starts elsewhere than its picture timecode.
pub fn start_conflict(view: &MediaView) -> bool {
    if !view.picture {
        return false;
    }
    match view.sound_start {
        None => false,
        Some(s) => !s.is_finite() || (s - view.start_seconds).abs() > SAME_START,
    }
}

/// `(MediaStartTime, None)` for a new item playing `view` on a timeline whose items are
/// `timeline_items`, or `(None, why)` when the value cannot be known (see the reference's notes:
/// a clip whose picture timecode and sound start differ is written only where this timeline's
/// items of it all hold its picture timecode).
pub fn media_start(view: &MediaView, timeline_items: &[&Row]) -> (Option<f64>, Option<String>) {
    let mut held: Vec<Value> = Vec::new();
    for row in timeline_items {
        if rows::text(row, "MediaRef") == Some(view.media_id.as_str())
            && matches!(rows::text(row, "DbType"), Some(PICTURE) | Some(SOUND))
        {
            let v = rows::get(row, "MediaStartTime").clone();
            if !held.iter().any(|h| same_value(h, &v)) {
                held.push(v);
            }
        }
    }
    let value = if held.len() == 1 { Some(held[0].clone()) } else { None };
    let float = match &value {
        Some(Value::Real(f)) => Some(*f),
        _ => None,
    };
    if let Some(f) = float
        && f.is_finite()
        && (f - view.start_seconds).abs() <= SAME_START
    {
        return (Some(f), None);
    }
    if !start_conflict(view) {
        return (Some(view.start_seconds), None);
    }
    let why = if held.is_empty() {
        "no item of it is on this timeline to take the start from"
    } else if held.len() > 1 {
        "its other items on this timeline hold different starts"
    } else if float.is_some_and(|f| view.sound_start.is_some_and(|s| (f - s).abs() <= SAME_START)) {
        "its items on this timeline hold the sound start, and nothing shows which start Resolve gives a separately \
         placed new item"
    } else {
        "its items on this timeline hold a start that is neither its picture timecode nor its sound start"
    };
    (None, Some(why.into()))
}

/// Python set semantics for the values held (1 == 1.0).
fn same_value(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Integer(x), Value::Real(y)) | (Value::Real(y), Value::Integer(x)) => *x as f64 == *y,
        (Value::Real(x), Value::Real(y)) => x == y || (x.is_nan() && y.is_nan()),
        _ => a == b,
    }
}

/// `MediaTimemapBA` of an item at full speed.
pub fn timemap(seconds: f64) -> Vec<u8> {
    let mut out = vec![2u8];
    out.extend(seconds.to_be_bytes());
    out
}

// --------------------------------------------------------------------------- links

fn fields_of(item: &Row) -> MResult<Vec<codec::PbField>> {
    let blob = rows::blob(item, "FieldsBlob")
        .ok_or_else(|| CodecError("item FieldsBlob is not an enveloped message".into()))?;
    Ok(pb_decode(&unwrap_max(blob, "item FieldsBlob", blobs::MAX_BLOB_OUTPUT)?, "item FieldsBlob")?)
}

/// The ids an item is linked to (`FieldsBlob` #1.#1.#1, keys `0`..), in key order.
pub fn links_of(item: &Row) -> MResult<Vec<String>> {
    guarded(
        "bad_template",
        (|| {
            let top = fields_of(item)?;
            let first = &top[pb_get(&top, 1, "item FieldsBlob")?];
            let inner = pb_decode(first.2.bytes().unwrap_or_default(), "item FieldsBlob #1")?;
            let groups: Vec<&codec::PbField> = inner.iter().filter(|f| f.0 == 1).collect();
            if groups.is_empty() {
                return Ok(Vec::new());
            }
            if groups.len() > 1 {
                return Err(item_err("bad_template", "item FieldsBlob #1.#1 occurs twice"));
            }
            for (number, _w, value) in pb_decode(groups[0].2.bytes().unwrap_or_default(), "item FieldsBlob #1.#1")? {
                if number != 1 {
                    continue;
                }
                let entries = kd_decode(value.bytes().unwrap_or_default(), "item links")?;
                let mut keys: Vec<i64> = Vec::new();
                for e in &entries {
                    match e.key.trim().parse::<i64>() {
                        Ok(k) => keys.push(k),
                        Err(_) => {
                            return Err(MediaPoolError::from(CodecError(format!(
                                "ValueError: invalid literal for int() with base 10: '{}'",
                                e.key
                            ))));
                        }
                    }
                }
                let names: Vec<&str> = entries.iter().map(|e| e.key.as_str()).collect();
                let mut sorted = entries.iter().map(|e| e.key.clone()).collect::<Vec<_>>();
                sorted.sort_by_key(|k| k.trim().parse::<i64>().unwrap_or(0));
                if sorted != (0..entries.len()).map(|i| i.to_string()).collect::<Vec<_>>() {
                    return Err(item_err(
                        "bad_template",
                        format!("item links have keys {:?}", &names[..names.len().min(6)]),
                    ));
                }
                let mut out = Vec::new();
                for i in 0..entries.len() {
                    let key = i.to_string();
                    let e = entries.iter().rev().find(|e| e.key == key).expect("listed");
                    match &e.value {
                        Kd::Str(Some(s)) => out.push(s.clone()),
                        _ => return Err(item_err("bad_template", "an item link is not an id")),
                    }
                }
                return Ok(out);
            }
            Ok(Vec::new())
        })(),
    )
}

/// The link list: keys `0`.. naming the partners, written highest key first.
pub fn link_list(partners: &[String]) -> Result<Vec<u8>, CodecError> {
    let entries: Vec<_> = partners
        .iter()
        .enumerate()
        .rev()
        .map(|(i, p)| kd_entry(&i.to_string(), KD_STRING, Kd::Str(Some(p.clone()))))
        .collect();
    kd_encode(&entries)
}

fn version_of(blob: &[u8]) -> MResult<u32> {
    match parse_envelope(blob) {
        Some((Some(v), _, _)) => Ok(v),
        _ => Err(item_err("bad_template", "item FieldsBlob is not a versioned envelope")),
    }
}

/// `item`'s `FieldsBlob` with its link list set to `partners` (none removes it), every other
/// field kept, framed the way Resolve frames a message of its length.
pub fn relink(item: &Row, partners: &[String]) -> MResult<Vec<u8>> {
    guarded(
        "bad_template",
        (|| {
            let blob = rows::blob(item, "FieldsBlob").unwrap_or_default();
            let mut top = fields_of(item)?;
            let fi = pb_get(&top, 1, "item FieldsBlob")?;
            let mut inner = pb_decode(top[fi].2.bytes().unwrap_or_default(), "item FieldsBlob #1")?;
            let groups: Vec<usize> = inner.iter().enumerate().filter(|(_, f)| f.0 == 1).map(|(i, _)| i).collect();
            if groups.len() > 1 {
                return Err(item_err("bad_template", "item FieldsBlob #1.#1 occurs twice"));
            }
            let group = groups.first().copied();
            let mut members = match group {
                Some(g) => pb_decode(inner[g].2.bytes().unwrap_or_default(), "item FieldsBlob #1.#1")?,
                None => Vec::new(),
            };
            members.retain(|f| f.0 != 1);
            if !partners.is_empty() {
                members.insert(0, pbb(1, link_list(partners)?));
            }
            match (group, members.is_empty()) {
                (None, false) => inner.insert(0, pbb(1, pb_encode(&members)?)),
                (Some(g), false) => inner[g].2 = Pb::Bytes(pb_encode(&members)?),
                (Some(g), true) => {
                    inner.remove(g);
                }
                (None, true) => {}
            }
            top[fi].2 = Pb::Bytes(pb_encode(&inner)?);
            let out = envelope(&pb_encode(&top)?, Some(version_of(blob)?), None, "item FieldsBlob")?;
            let mut check = Row::new();
            check.insert("FieldsBlob".into(), Value::Blob(out.clone()));
            if links_of(&check)? != partners {
                return Err(item_err("bad_template", "the rewritten link list does not read back"));
            }
            Ok(out)
        })(),
    )
}

/// The `FieldsBlob` #2 the picture items of a project hold (the most common one), or
/// [`PICTURE_TAIL`] when the project has no picture item.
pub fn picture_tail(items: &[Row]) -> Vec<u8> {
    let mut found: Vec<(Vec<u8>, usize)> = Vec::new();
    for row in items {
        if rows::text(row, "DbType") != Some(PICTURE) {
            continue;
        }
        let Some(blob) = rows::blob(row, "FieldsBlob") else { continue };
        let Ok(payload) = unwrap_max(blob, "item FieldsBlob", blobs::MAX_BLOB_OUTPUT) else { continue };
        let Ok(fields) = blobs::protobuf(&payload) else { continue };
        for (number, wire, value) in fields {
            if let (2, 2, Pb::Bytes(v)) = (number, wire, value)
                && v.len() == 16
            {
                match found.iter_mut().find(|(k, _)| *k == v) {
                    Some(slot) => slot.1 += 1,
                    None => found.push((v, 1)),
                }
            }
        }
    }
    let mut best: Option<&(Vec<u8>, usize)> = None;
    for entry in &found {
        if best.is_none_or(|b| entry.1 > b.1) {
            best = Some(entry);
        }
    }
    best.map_or(PICTURE_TAIL.to_vec(), |b| b.0.clone())
}

/// A new item's `FieldsBlob`.
pub fn fresh_fields(picture: bool, partners: &[String], tail: Option<&[u8]>) -> Result<Vec<u8>, CodecError> {
    let mut inner = Vec::new();
    if !partners.is_empty() {
        inner.push(pbb(1, pb_encode(&[pbb(1, link_list(partners)?)])?));
    }
    inner.push(pbi(4, 1));
    let second = if picture { pbb(2, tail.unwrap_or(&PICTURE_TAIL).to_vec()) } else { pbi(15, 4) };
    envelope2(&pb_encode(&[pbb(1, pb_encode(&inner)?), second])?, "item FieldsBlob")
}

/// `VirtualAudioTrackBA`.
pub fn virtual_audio(count: i64) -> MResult<Vec<u8>> {
    if count != 1 && count != 2 {
        return Err(refuse(
            "unsupported_item",
            format!("a sound of {count} channels; only mono and stereo items were seen"),
            "use a mono or stereo file",
        ));
    }
    let mut data = Vec::new();
    data.extend(2u32.to_be_bytes());
    data.extend((count as u32).to_be_bytes());
    for i in 0..count as u32 {
        data.extend((CHANNEL_BASE + i + 1).to_be_bytes());
    }
    Ok(kd_encode(&[
        kd_entry("ChannelsBA", codec::KD_BYTES, Kd::Bytes(Some(data))),
        kd_entry("AudioType", codec::KD_INT32, Kd::Int(if count == 1 { 1 } else { 0 })),
    ])?)
}

/// One new item.
pub struct NewItem<'a> {
    /// What it plays.
    pub view: &'a MediaView,
    /// Picture.
    pub picture: bool,
    /// Its track.
    pub track_id: &'a str,
    /// Place in the track's vector.
    pub index: i64,
    /// Start (frames from frame 0).
    pub start: i64,
    /// Duration.
    pub duration: i64,
    /// Source in.
    pub src_in: i64,
    /// Its id.
    pub item_id: String,
}

/// The `Sm2TiItem` row and `Items` join row of one item playing at full speed.
pub fn author_item(it: &NewItem, columns: &[String], tail: Option<&[u8]>) -> MResult<(Row, Row)> {
    guarded(
        "bad_placement",
        (|| {
            for (label, value) in
                [("index", it.index), ("start", it.start), ("duration", it.duration), ("source in", it.src_in)]
            {
                if !(0..=MAX_FRAMES).contains(&value) {
                    return Err(item_err(
                        "bad_placement",
                        format!("the {label} {value} is not a whole number from 0 to {MAX_FRAMES}"),
                    ));
                }
            }
            if it.duration < 1 {
                return Err(item_err("bad_placement", "the duration is below one frame"));
            }
            let v = it.view;
            if it.picture {
                if !v.picture || it.src_in + it.duration > v.frames.unwrap_or(0) {
                    return Err(item_err(
                        "bad_placement",
                        format!(
                            "the picture reads frames {}..{}, past the media's {} frames",
                            it.src_in,
                            it.src_in + it.duration,
                            v.frames.unwrap_or(0)
                        ),
                    ));
                }
            } else if v.channels.is_empty() || v.sound_frames.is_none_or(|f| it.src_in + it.duration > f) {
                return Err(item_err(
                    "bad_placement",
                    format!(
                        "the sound reads frames {}..{}, past the media's {} frames of sound",
                        it.src_in,
                        it.src_in + it.duration,
                        v.sound_frames.unwrap_or(0)
                    ),
                ));
            }
            let unknown: Vec<&str> =
                ITEM_COLUMNS.iter().filter(|c| !columns.iter().any(|x| x == *c)).copied().collect();
            if !unknown.is_empty() || columns.len() != ITEM_COLUMNS.len() {
                let shown: Vec<String> = if unknown.is_empty() {
                    columns.iter().filter(|c| !ITEM_COLUMNS.contains(&c.as_str())).cloned().collect()
                } else {
                    unknown.iter().map(|s| s.to_string()).collect()
                };
                return Err(item_err(
                    "bad_template",
                    format!(
                        "the seed's Sm2TiItem table does not have the columns of Resolve 21.1 ({:?})",
                        &shown[..shown.len().min(3)]
                    ),
                ));
            }
            let mut row = item_constants();
            for (c, _) in LATER_COLUMNS {
                row.insert(c.into(), Value::Null);
            }
            let set = |row: &mut Row, k: &str, v: Value| {
                row.insert(k.into(), v);
            };
            set(&mut row, "Sm2TiItem_id", s(&it.item_id));
            set(&mut row, "DbType", s(if it.picture { PICTURE } else { SOUND }));
            set(&mut row, "Name", s(&v.name));
            set(&mut row, "Start", s(&it.start.to_string()));
            set(&mut row, "Duration", s(&it.duration.to_string()));
            set(&mut row, "In", if it.src_in != 0 { s(&it.src_in.to_string()) } else { Value::Null });
            set(&mut row, "MediaRef", s(&v.media_id));
            set(&mut row, "MediaStartTime", Value::Real(v.start_seconds));
            set(&mut row, "MediaFilePath", s(&v.path));
            set(&mut row, "MediaTimemapBA", Value::Blob(timemap(v.last_seconds)));
            set(&mut row, "MediaFrameRate", Value::Blob(v.rate_bytes.clone()));
            set(&mut row, "Sm2TiTrack_id", s(it.track_id));
            set(&mut row, "FieldsBlob", Value::Blob(fresh_fields(it.picture, &[], tail)?));
            set(&mut row, "CurrentSelectorIdx", i(0));
            set(
                &mut row,
                "PreConformMediaExtents",
                if it.picture { Value::Blob(PRECONFORM_PICTURE.to_vec()) } else { Value::Null },
            );
            set(&mut row, "MediaTrackIdx", if it.picture { Value::Null } else { i(0) });
            set(
                &mut row,
                "VirtualAudioTrackBA",
                if it.picture { Value::Null } else { Value::Blob(virtual_audio(v.channels[0])?) },
            );
            let join = rows::row(vec![
                ("DbOwner", s(it.track_id)),
                ("DbAssociate", s(&it.item_id)),
                ("DbPropertyName", s("Items")),
                ("DbIndex", i(it.index)),
            ]);
            Ok((row, join))
        })(),
    )
}

// --------------------------------------------------------------------------- sound crossfades

/// Centred on the cut, Resolve puts `(length + 1) // 2` frames before it.
pub fn frames_before(frames: i64) -> i64 {
    (frames + 1).div_euclid(2)
}

/// Why a sound crossfade cannot be written (None when it can).
pub fn transition_problem(name: &str, frames: i64, rate: Frac) -> Option<String> {
    if sound_kind(name).is_none() {
        return Some(format!("the {name} crossfade is not a kind the evidence covers (Cross Fade 0 dB and +3 dB)"));
    }
    if rate != Frac::new(30000, 1001) {
        return Some(format!(
            "sound crossfades were only measured on 29.97 fps timelines, not {} fps",
            crate::py::fmt_g(rate.f64())
        ));
    }
    if !(MIN_TRANSITION..=MAX_TRANSITION).contains(&frames) {
        return Some(format!("{frames} frames is outside the lengths measured ({MIN_TRANSITION} to {MAX_TRANSITION})"));
    }
    None
}

/// A centred sound crossfade's `Sm2TiItem` row and `Items` join row.
pub fn author_transition(
    name: &str,
    track_id: &str,
    index: i64,
    cut: i64,
    frames: i64,
    rate: Frac,
    item_id: &str,
) -> MResult<(Row, Row)> {
    if let Some(problem) = transition_problem(name, frames, rate) {
        return Err(item_err("unsupported_item", problem));
    }
    let mut row = transition_constants();
    row.insert("Sm2TiItem_id".into(), s(item_id));
    row.insert("DbType".into(), s(TRANSITION));
    row.insert("Start".into(), s(&(cut - frames_before(frames)).to_string()));
    row.insert("Duration".into(), s(&frames.to_string()));
    row.insert("PrettyType".into(), s(sound_kind(name).expect("checked")));
    row.insert("AlignmentType".into(), i(2));
    row.insert("Position".into(), i(2));
    row.insert("Sm2TiTrack_id".into(), s(track_id));
    row.insert(
        "FieldsBlob".into(),
        Value::Blob(envelope(
            &pb_encode(&[pbb(2, SOUND_FIELD.to_vec())])?,
            Some(2),
            Some(codec::Codec::Protobuf),
            "x",
        )?),
    );
    let join = rows::row(vec![
        ("DbOwner", s(track_id)),
        ("DbAssociate", s(item_id)),
        ("DbPropertyName", s("Items")),
        ("DbIndex", i(index)),
    ]);
    Ok((row, join))
}

/// Whether [`SOUND_FIELD`] inflates to its payload (Qt's qCompress).
pub fn transition_payload_ok() -> bool {
    use std::io::Read;
    let size = u32::from_be_bytes(SOUND_FIELD[..4].try_into().expect("4")) as usize;
    let mut out = Vec::new();
    let ok = flate2::read::ZlibDecoder::new(&SOUND_FIELD[4..]).read_to_end(&mut out).is_ok();
    let mut want = vec![3u8, 0, 1];
    want.extend([0u8; 41]);
    ok && out == want && size == want.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_is_joined_with_the_separator_of_its_folder() {
        assert_eq!(media_path("/mnt/media", "clip.mov"), "/mnt/media/clip.mov");
        assert_eq!(media_path("/", "clip.mov"), "/clip.mov");
        assert_eq!(media_path("E:\\Show", "clip.mov"), "E:\\Show\\clip.mov");
        assert_eq!(media_path("E:\\", "clip.mov"), "E:\\clip.mov");
        assert_eq!(media_path("E:", "clip.mov"), "E:\\clip.mov");
        assert_eq!(media_path("\\\\server\\share", "clip.mov"), "\\\\server\\share\\clip.mov");
    }

    #[test]
    fn links_round_trip_and_the_transition_constant_inflates() {
        assert!(transition_payload_ok());
        let mut row = Row::new();
        row.insert("FieldsBlob".into(), Value::Blob(fresh_fields(true, &["a".into(), "b".into()], None).unwrap()));
        assert_eq!(links_of(&row).unwrap(), vec!["a".to_string(), "b".to_string()]);
        let none = relink(&row, &[]).unwrap();
        row.insert("FieldsBlob".into(), Value::Blob(none));
        assert!(links_of(&row).unwrap().is_empty());
        assert_eq!(frames_before(5), 3);
        assert_eq!(frames_before(4), 2);
    }
}
