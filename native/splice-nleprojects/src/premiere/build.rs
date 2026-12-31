//! Building new Premiere objects as py-premiere does: an empty project (`models/skeleton.py`),
//! a sequence (`models/sequence_builder.py`), imported movie media (`models/media_import.py`,
//! MP4 and MOV), clip placement, linked A/V pairs, transitions (`models/track.py`) and
//! Type-tool graphics (`models/graphic_builder.py`). Each fragment is laid out the way Premiere
//! writes it (tabs, the trailing whitespace of each element), then spliced into the document under
//! fresh identifiers.

use std::collections::HashMap;
use std::path::Path;

use base64::Engine;

use super::document::Document;
use super::flatbuf;
use super::model::{self, TICKS_PER_SECOND, TrackItem};
use crate::xml::Element;
use crate::{Error, Result};

/// A fresh random UUID (version 4).
pub fn uuid4() -> String {
    super::save::uuid4()
}

trait Build {
    fn sub(&mut self, tag: &str, attrs: &[(&str, &str)]) -> &mut Element;
    fn leaf(&mut self, tag: &str, text: &str) -> &mut Element;
    fn leaf_t(&mut self, tag: &str, text: &str, tail: &str);
    fn sub_t(&mut self, tag: &str, attrs: &[(&str, &str)], tail: &str);
}

impl Build for Element {
    fn sub(&mut self, tag: &str, attrs: &[(&str, &str)]) -> &mut Element {
        let mut e = Element::new(tag);
        e.attrs = attrs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        self.children.push(e);
        self.children.last_mut().expect("pushed")
    }
    fn leaf(&mut self, tag: &str, text: &str) -> &mut Element {
        let e = self.sub(tag, &[]);
        e.text = Some(text.to_string());
        e
    }
    fn leaf_t(&mut self, tag: &str, text: &str, tail: &str) {
        self.leaf(tag, text).tail = Some(tail.to_string());
    }
    fn sub_t(&mut self, tag: &str, attrs: &[(&str, &str)], tail: &str) {
        self.sub(tag, attrs).tail = Some(tail.to_string());
    }
}

fn indexed(parent: &mut Element, tag: &str, attribute: &str, values: &[String]) {
    for (i, v) in values.iter().enumerate() {
        parent.sub(tag, &[("Index", &i.to_string()), (attribute, v)]);
    }
}

/// `media_import._top`: a top-level object with an empty ObjectID or its ObjectUID.
fn top(tag: &str, class_id: &str, version: &str, uid: Option<&str>) -> Element {
    let mut e = Element::new(tag);
    e.attrs = match uid {
        Some(u) => vec![("ObjectUID".into(), u.into())],
        None => vec![("ObjectID".into(), String::new())],
    };
    e.attrs.push(("ClassID".into(), class_id.into()));
    e.attrs.push(("Version".into(), version.into()));
    e.text = Some("\n\t\t".into());
    e
}

fn indexed_refs(parent: &mut Element, tag: &str, ids: &[String]) {
    for (i, id) in ids.iter().enumerate() {
        let tail = if i + 1 < ids.len() { "\n\t\t\t" } else { "\n\t\t" };
        parent.sub_t(tag, &[("Index", &i.to_string()), ("ObjectRef", id)], tail);
    }
}

// ------------------------------------------------------------------------ the empty project

/// `build_empty_project`: the `PremiereData` root of a new project.
pub fn empty_project() -> Element {
    const ZERO: &str = "00000000-0000-0000-0000-000000000000";
    let (document_id, project_guid, view_state) = (uuid4(), uuid4(), uuid4());
    let build = "26.3.0x93 - 20/07/2026 10:07:43";
    let mut root = Element::new("PremiereData");
    root.set("Version", "3");
    root.sub("Project", &[("ObjectRef", "1")]);
    let obj =
        |root: &mut Element, tag: &str, class: &str, version: &str, id: Option<&str>, uid: Option<&str>| -> usize {
            let mut attrs: Vec<(&str, &str)> = Vec::new();
            if let Some(i) = id {
                attrs.push(("ObjectID", i));
            }
            if let Some(u) = uid {
                attrs.push(("ObjectUID", u));
            }
            attrs.push(("ClassID", class));
            attrs.push(("Version", version));
            root.sub(tag, &attrs);
            root.children.len() - 1
        };
    let p = obj(&mut root, "Project", "62ad66dd-0dcd-42da-a660-6d8fbde94876", "45", Some("1"), None);
    {
        let project = &mut root.children[p];
        let props = project.sub("Node", &[("Version", "1")]).sub("Properties", &[("Version", "1")]);
        for (k, v) in [
            ("MZ.Project.WorkspaceName", "Learning"),
            ("MZ.BuildVersion.Created", build),
            ("MZ.BuildVersion.Modified", build),
            ("MZ.Project.ApplicationID", "Pro"),
            ("MZ.Project.GUID", &project_guid),
            ("TL.PJSnappingState", "1"),
        ] {
            props.leaf(k, v);
        }
        project.sub("RootProjectItem", &[("ObjectURef", &document_id)]);
        for (tag, id) in [
            ("ProjectSettings", "3"),
            ("ScratchDiskSettings", "9"),
            ("IngestSettings", "10"),
            ("ProjectWorkspace", "11"),
        ] {
            project.sub(tag, &[("ObjectRef", id)]);
        }
        project.leaf("NextID", "1000001");
    }
    let r = obj(&mut root, "RootProjectItem", "1c307a89-9318-47d7-a583-bf2553736543", "1", None, Some(&document_id));
    {
        let item = root.children[r].sub("ProjectItem", &[("Version", "1")]);
        let node = item.sub("Node", &[("Version", "1")]);
        node.sub("Properties", &[("Version", "1")]).leaf("ProjectViewState.ID", &view_state);
        node.leaf("ID", "1000000");
        item.leaf("Name", "Root Bin");
        root.children[r].sub("ProjectItemContainer", &[("Version", "1")]);
    }
    let s = obj(&mut root, "ProjectSettings", "50c16708-a1a1-4d2f-98d5-4e283ae28353", "21", Some("3"), None);
    {
        let settings = &mut root.children[s];
        for (tag, id) in [
            ("VideoSettings", "12"),
            ("AudioSettings", "13"),
            ("VideoCompileSettings", "14"),
            ("AudioCompileSettings", "15"),
            ("CaptureSettings", "16"),
            ("DefaultSequenceSettings", "17"),
        ] {
            settings.sub(tag, &[("ObjectRef", id)]);
        }
        for (tag, v) in [
            (
                "ColorManagementSettings",
                "{\"enableLogColorManagement\":2,\"graphicsWhiteLuminance\":203,\"lutInterpolationMethod\":1}",
            ),
            ("VideoTimeDisplay", "102"),
            ("AudioTimeDisplay", "200"),
            ("ColorAwareEffectsEnabled", "0"),
            ("VideoTimeDisplayInitial", "102"),
            ("ActionSafeWidth", "10"),
            ("ActionSafeHeight", "10"),
            ("TitleSafeWidth", "20"),
            ("TitleSafeHeight", "20"),
            ("ShouldScaleMedia", "false"),
            ("EditingModeID", ZERO),
            ("PreviewFileFormatID", ZERO),
            ("UsePreviewCache", "false"),
        ] {
            settings.leaf(tag, v);
        }
    }
    let sc = obj(&mut root, "ScratchDiskSettings", "4c6ed82b-a81c-4df1-8bd0-750504c4b560", "4", Some("9"), None);
    for k in [
        "AudioPreviewLocation0",
        "VideoPreviewLocation0",
        "AutoSaveLocation0",
        "DVDEncodingLocation0",
        "TransferMediaLocation0",
        "CCLibrariesLocation0",
        "CapturedVideoLocation0",
        "CapsuleMediaLocation0",
    ] {
        root.children[sc].leaf(k, "SameAsProject");
    }
    let ing = obj(&mut root, "IngestSettings", "2db8f76b-2c37-48ee-925d-9a4f7278152d", "2", Some("10"), None);
    root.children[ing].leaf("Action", "copy");
    root.children[ing].leaf("Enabled", "false");
    obj(&mut root, "WorkspaceSettings", "c4372273-e1aa-4683-98aa-a2ceadf3066c", "1", Some("11"), None);
    obj(&mut root, "DummyCaptureSettings", "328c2aa2-47f9-4211-805b-b6a6dbd4ca29", "1", Some("16"), None);
    let d = obj(&mut root, "DefaultSequenceSettings", "567bdf53-d6d9-4d61-b2f1-f4834bebea9b", "2", Some("17"), None);
    for (k, v) in [
        ("TotalVideoTracks", "1"),
        ("DefaultAudioStandardMonoTracks", "0"),
        ("DefaultAudioStandardStereoTracks", "1"),
        ("DefaultAudioStandard51Tracks", "0"),
        ("DefaultAudioSubmixMonoTracks", "0"),
        ("DefaultAudioSubmixStereoTracks", "0"),
        ("DefaultAudioSubmix51Tracks", "0"),
    ] {
        root.children[d].leaf(k, v);
    }
    root.indent_tree(0);
    root
}

// ------------------------------------------------------------------------ a sequence

/// What a sequence preset decides (`SequenceFormat`), for the stereo presets Splice writes.
#[derive(Debug, Clone)]
pub struct SequenceFormat {
    /// Ticks per frame.
    pub frame_rate: i64,
    /// Width.
    pub width: i64,
    /// Height.
    pub height: i64,
    /// `MZ.Sequence.VideoTimeDisplayFormat`.
    pub time_display: i64,
    /// Video tracks.
    pub video_tracks: usize,
}

const AUDIO_TRACKS: usize = 4;
const STEREO: &str = "[{\"channellabel\":100},{\"channellabel\":101}]";
const AUDIO_FRAME_RATE: &str = "5292000";
const LABEL: &str = "BE.Prefs.LabelColors.5";
const VIDEO_MEDIA: &str = "228cda18-3625-4d2d-951e-348879e4ed93";
const AUDIO_MEDIA: &str = "80b8e3d5-6dca-4195-aefb-cb5f407ab009";
const DATA_MEDIA: &str = "d8143ffe-eec4-4d2a-a909-d5f7bf094dc5";

fn class(tag: &str) -> (&'static str, &'static str) {
    match tag {
        "ClipProjectItem" => ("cb4e0ed7-aca1-4171-8525-e3658dec06dd", "1"),
        "MasterClip" => ("fb11c33a-b0a9-4465-aa94-b6d5db2628cf", "12"),
        "ClipLoggingInfo" => ("77ab7fdd-dcdf-465d-9906-7a330ca1e738", "10"),
        "AudioComponentChain" => ("3cb131d1-d3c0-47ae-a19a-bdf75ea11674", "4"),
        "AudioClip" => ("b8830d03-de02-41ee-84ec-fe566dc70cd9", "8"),
        "VideoClip" => ("9308dbef-2440-4acb-9ab2-953b9a4e82ec", "11"),
        "ClipChannelGroupVectorSerializer" => ("a3127a8c-95d4-456e-a7f5-171b3f922426", "1"),
        "AudioSequenceSource" => ("e8d4cc83-38cb-491f-9d94-e5f7e3b205ee", "7"),
        "SecondaryContent" => ("f9d004b5-cb04-4e2f-af6f-64fadc2c4be9", "1"),
        "VideoSequenceSource" => ("4752dfa9-7a7e-4a3b-a25b-cafde1a8d036", "3"),
        "ClipChannelVectorSerializer" => ("333d203b-3a53-4195-8894-fc7523ff3dc7", "1"),
        "Sequence" => ("6a15d903-8739-11d5-af2d-9b7855ad8974", "12"),
        "ClipChannelSerializer" => ("5c89aa7a-89a6-4483-becd-f2b1def42316", "1"),
        "VideoTrackGroup" => ("9e9abf7a-0918-49c2-91ae-991b5dde77bb", "13"),
        "AudioTrackGroup" => ("9b9238b9-53a8-4cc3-b03f-b36246d052e6", "6"),
        "DataTrackGroup" => ("b714b71d-6838-48dd-9b77-db19088ced7e", "1"),
        "VideoClipTrack" => ("f68dcd81-8805-11d5-af2d-9bfa89d4ddd4", "1"),
        "VideoComponentChain" => ("0970e08a-f58f-4108-b29a-1a717b8e12e2", "3"),
        "AudioClipTrack" => ("097f6203-99ae-11d5-84f2-8cf14bde7040", "7"),
        "AudioMixTrack" => ("4b1d8400-e89e-11d5-abc4-a1a13b1e80a0", "4"),
        "StereoToStereoPanProcessor" => ("7bf86a01-efbe-11d5-abc4-c1ce2b1e9090", "1"),
        "DefaultPanProcessor" => ("33a94282-ee2c-11d5-abc4-c1cd7f9e3c10", "2"),
        "AudioTrackInlet" => ("be3af080-e8c6-11d5-abc4-a1c6d5dee670", "4"),
        "AudioFader" => ("1a38c583-ed5c-11d5-abc4-c1cbf61ec590", "3"),
        "AudioMeter" => ("72ea4700-f615-11d5-abc4-c186585e63e0", "2"),
        "ScalarParam" => ("a714635e-a628-4b27-9d59-77eba47dbc1a", "10"),
        "BoolParam" => ("32657501-3aa4-445f-a49b-d09ecb9fa1ae", "10"),
        _ => ("", ""),
    }
}

/// `sequence_builder._object`.
fn sobj<'a>(root: &'a mut Element, tag: &str, id: Option<&str>, uid: Option<&str>) -> &'a mut Element {
    let (c, v) = class(tag);
    let mut attrs: Vec<(&str, &str)> = Vec::new();
    if let Some(i) = id {
        attrs.push(("ObjectID", i));
    }
    if let Some(u) = uid {
        attrs.push(("ObjectUID", u));
    }
    attrs.push(("ClassID", c));
    attrs.push(("Version", v));
    root.sub(tag, &attrs)
}

fn param_object<'a>(root: &'a mut Element, id: &str, kind: &str) -> &'a mut Element {
    let (c, v) = class(kind);
    root.sub("AudioComponentParam", &[("ObjectID", id), ("ClassID", c), ("Version", v)])
}

fn clip_core(parent: &mut Element, source: &str, clip_id: &str) {
    let core = parent.sub("Clip", &[("Version", "18")]);
    let props = core.sub("Node", &[("Version", "1")]).sub("Properties", &[("Version", "1")]);
    props.leaf("asl.clip.label.color", "19005");
    props.leaf("asl.clip.label.name", LABEL);
    core.sub("Source", &[("ObjectRef", source)]);
    core.leaf("ClipID", clip_id);
    core.leaf("InUse", "false");
}

fn audio_component(
    parent: &mut Element,
    component_id: &str,
    component_type: &str,
    params: &[String],
    layout: &str,
    channel_type: &str,
) {
    let audio = parent.sub("AudioComponent", &[("Version", "3")]);
    let component = audio.sub("Component", &[("Version", "7")]);
    if !params.is_empty() {
        indexed(component.sub("Params", &[("Version", "1")]), "Param", "ObjectRef", params);
    }
    component.leaf("ID", component_id);
    audio.leaf("FrameRate", AUDIO_FRAME_RATE);
    audio.leaf("AudioChannelLayout", layout);
    audio.leaf("ChannelType", channel_type);
    audio.leaf("AudioComponentType", component_type);
}

fn sequence_source(parent: &mut Element, sequence_uid: &str) {
    let source = parent.sub("SequenceSource", &[("Version", "4")]);
    source.sub("Content", &[("Version", "10")]);
    source.sub("Sequence", &[("ObjectURef", sequence_uid)]);
    parent.leaf("OriginalDuration", "0");
}

fn strip_chain(chain: &mut Element, fader: &str, meter: &str) {
    let components = chain.sub("ComponentChain", &[("Version", "3")]).sub("Components", &[("Version", "1")]);
    indexed(components, "Component", "ObjectRef", &[fader.to_string(), meter.to_string()]);
    chain.leaf("AudioChannelLayout", STEREO);
    chain.leaf("ChannelType", "1");
}

#[allow(clippy::too_many_arguments)]
fn clip_track(
    root: &mut Element,
    tag: &str,
    media: &str,
    uid: &str,
    track_id: usize,
    index: usize,
    targeted: bool,
) -> usize {
    let audio = tag == "AudioClipTrack";
    let track = sobj(root, tag, None, Some(uid));
    let clip_track = track.sub("ClipTrack", &[("Version", "2")]);
    let inner = clip_track.sub("Track", &[("Version", "4")]);
    let props = inner.sub("Node", &[("Version", "1")]).sub("Properties", &[("Version", "1")]);
    props.leaf("TL.SQTrackExpanded", "0");
    props.leaf("TL.SQTrackExpandedHeight", "41");
    props.leaf("MZ.SourceTrackState", "0");
    props.leaf("MZ.SourceTrackNumber", &index.to_string());
    props.leaf("MZ.TrackTargeted", if targeted { "1" } else { "0" });
    if index < 2 {
        props.leaf("TL.SQTrackShy", "0");
    }
    if audio {
        if index < 2 {
            props.leaf("TL.SQTrackAudioKeyframeStyle", "0");
        }
        props.leaf("CM.KeyframeMode", "true");
    }
    inner.leaf("ID", &track_id.to_string());
    inner.leaf("MediaType", media);
    inner.leaf("Index", &index.to_string());
    for holder in ["ClipItems", "TransitionItems"] {
        let h = clip_track.sub(holder, &[("Version", "3")]);
        h.leaf("MediaType", media);
        h.leaf("Index", &index.to_string());
    }
    root.children.len() - 1
}

/// `build_sequence` for a stereo preset: the fragment to splice in.
pub fn sequence_fragment(name: &str, fmt: &SequenceFormat) -> Element {
    // ObjectIDs by role, as Premiere numbers them (`_allocate`).
    let mut roles: Vec<String> =
        ["logging", "master_chain", "audio_clip", "video_clip", "channel_groups", "audio_source"]
            .iter()
            .map(|s| s.to_string())
            .collect();
    roles.extend((0..2).map(|i| format!("secondary_{i}")));
    roles.extend(["video_source", "channel_vector"].iter().map(|s| s.to_string()));
    roles.extend((0..2).map(|i| format!("serializer_{i}")));
    roles
        .extend(["video_group", "audio_group", "data_group", "video_chain", "mix_track"].iter().map(|s| s.to_string()));
    for i in 0..AUDIO_TRACKS {
        roles.push(format!("strip_chain_{i}"));
        roles.push(format!("panner_{i}"));
    }
    roles.extend(["master_strip_chain", "default_panner", "inlet"].iter().map(|s| s.to_string()));
    for i in 0..AUDIO_TRACKS {
        roles.push(format!("fader_{i}"));
        roles.push(format!("meter_{i}"));
        roles.push(format!("balance_{i}"));
    }
    roles.push("fader_master".into());
    roles.push("meter_master".into());
    let strips: Vec<String> = (0..AUDIO_TRACKS).map(|i| i.to_string()).chain(["master".to_string()]).collect();
    for s in &strips {
        roles.push(format!("volume_{s}"));
        roles.push(format!("mute_{s}"));
    }
    let at: HashMap<String, String> =
        roles.iter().enumerate().map(|(n, r)| (r.clone(), (40 + n).to_string())).collect();
    let a = |r: &str| at[r].clone();
    let mut uids: HashMap<String, String> = HashMap::new();
    let mut uid = |r: &str| uids.entry(r.to_string()).or_insert_with(uuid4).clone();
    let mut root = Element::new("PremiereData");
    root.set("Version", "3");
    let video_uids: Vec<String> = (0..fmt.video_tracks).map(|i| uid(&format!("video_track_{i}"))).collect();
    let audio_uids: Vec<String> = (0..AUDIO_TRACKS).map(|i| uid(&format!("audio_track_{i}"))).collect();
    let (item_uid, master_uid, seq_uid) = (uid("item"), uid("master"), uid("sequence"));
    {
        let item = sobj(&mut root, "ClipProjectItem", None, Some(&item_uid));
        let pi = item.sub("ProjectItem", &[("Version", "1")]);
        let props = pi.sub("Node", &[("Version", "1")]).sub("Properties", &[("Version", "1")]);
        props.leaf("project.icon.view.grid.order", "0");
        props.leaf("Column.PropertyText.Label", LABEL);
        pi.leaf("Name", name);
        item.sub("MasterClip", &[("ObjectURef", &master_uid)]);
    }
    {
        let master = sobj(&mut root, "MasterClip", None, Some(&master_uid));
        master.sub("LoggingInfo", &[("ObjectRef", &a("logging"))]);
        indexed(
            master.sub("AudioComponentChains", &[("Version", "1")]),
            "AudioComponentChain",
            "ObjectRef",
            &[a("master_chain")],
        );
        indexed(master.sub("Clips", &[("Version", "1")]), "Clip", "ObjectRef", &[a("audio_clip"), a("video_clip")]);
        master.sub("AudioClipChannelGroups", &[("ObjectRef", &a("channel_groups"))]);
        master.leaf("Name", name);
        master.leaf("MasterClipChangeVersion", "3");
    }
    sobj(&mut root, "ClipLoggingInfo", Some(&a("logging")), None);
    {
        let chain = sobj(&mut root, "AudioComponentChain", Some(&a("master_chain")), None);
        chain.leaf("DefaultVol", "true");
        chain.leaf("DefaultVolumeComponentID", "1");
        chain.leaf("DefaultChannelVolumeComponentID", "2");
        chain.sub("ComponentChain", &[("Version", "3")]);
        chain.leaf("AudioChannelLayout", STEREO);
        chain.leaf("ChannelType", "1");
    }
    {
        let (aci, avi) = (uid("audio_clip_id"), uid("video_clip_id"));
        let audio_clip = sobj(&mut root, "AudioClip", Some(&a("audio_clip")), None);
        clip_core(audio_clip, &a("audio_source"), &aci);
        indexed(
            audio_clip.sub("SecondaryContents", &[("Version", "1")]),
            "SecondaryContentItem",
            "ObjectRef",
            &[a("secondary_0"), a("secondary_1")],
        );
        audio_clip.leaf("AudioChannelLayout", STEREO);
        let video_clip = sobj(&mut root, "VideoClip", Some(&a("video_clip")), None);
        clip_core(video_clip, &a("video_source"), &avi);
    }
    {
        let groups = sobj(&mut root, "ClipChannelGroupVectorSerializer", Some(&a("channel_groups")), None);
        indexed(
            groups.sub("ClipChannelVectors", &[("Version", "1")]),
            "ClipChannelVectorItem",
            "ObjectRef",
            &[a("channel_vector")],
        );
    }
    sequence_source(sobj(&mut root, "AudioSequenceSource", Some(&a("audio_source")), None), &seq_uid);
    for ch in 0..2 {
        let s = sobj(&mut root, "SecondaryContent", Some(&a(&format!("secondary_{ch}"))), None);
        s.sub("Content", &[("ObjectRef", &a("audio_source"))]);
        s.leaf("ChannelIndex", &ch.to_string());
    }
    sequence_source(sobj(&mut root, "VideoSequenceSource", Some(&a("video_source")), None), &seq_uid);
    {
        let v = sobj(&mut root, "ClipChannelVectorSerializer", Some(&a("channel_vector")), None);
        indexed(
            v.sub("ClipChannels", &[("Version", "1")]),
            "ClipChannelItem",
            "ObjectRef",
            &[a("serializer_0"), a("serializer_1")],
        );
        v.leaf("ChannelType", "1");
    }
    {
        let seq = sobj(&mut root, "Sequence", None, Some(&seq_uid));
        let props = seq.sub("Node", &[("Version", "1")]).sub("Properties", &[("Version", "1")]);
        let work_out = (60 * TICKS_PER_SECOND) / fmt.frame_rate * fmt.frame_rate;
        for (k, v) in [
            ("AMM.CurrentSolo", "[]".to_string()),
            ("TL.SQTimePerPixel", "0.90634441087613293".into()),
            ("Monitor.ProgramZoomIn", "0".into()),
            ("Monitor.ProgramZoomOut", "0".into()),
            ("TL.SQHeaderWidth", "180".into()),
            ("TL.SQVisibleBaseTime", "0".into()),
            ("TL.SQVideoVisibleBase", "0".into()),
            ("TL.SQAudioVisibleBase", "0".into()),
            ("TL.SQDataVisibleBase", "0".into()),
            ("TL.SQHideShyTracks", "0".into()),
            ("TL.SQAVDividerPosition", "0.5".into()),
            ("MZ.WorkInPoint", "0".into()),
            ("MZ.WorkOutPoint", work_out.to_string()),
            ("MZ.EditLine", "0".into()),
            ("MZ.Sequence.VideoTimeDisplayFormat", fmt.time_display.to_string()),
            ("MZ.Sequence.AudioTimeDisplayFormat", "200".into()),
            ("MZ.Sequence.EditingModeGUID", "9678af98-a7b7-4bdb-b477-7ac9c8df4a4e".into()),
            ("MZ.Sequence.PreviewUseMaxBitDepth", "false".into()),
            ("MZ.Sequence.PreviewUseMaxRenderQuality", "false".into()),
            (
                "MZ.Sequence.PreviewRenderingPresetPath",
                "EncoderPresets\\SequencePreview\\9678af98-a7b7-4bdb-b477-7ac9c8df4a4e\\QuickTime.epr".into(),
            ),
            ("MZ.Sequence.PreviewRenderingPresetCodec", u32::from_be_bytes(*b"apcs").to_string()),
            ("MZ.Sequence.PreviewRenderingClassID", "1061109567".into()),
            ("MZ.Sequence.PreviewFrameSizeWidth", fmt.width.to_string()),
            ("MZ.Sequence.PreviewFrameSizeHeight", fmt.height.to_string()),
        ] {
            props.leaf(k, &v);
        }
        seq.sub("PersistentGroupContainer", &[("Version", "1")]).sub("LinkContainer", &[("Version", "1")]);
        let groups = seq.sub("TrackGroups", &[("Version", "1")]);
        for (i, (media, role)) in
            [(VIDEO_MEDIA, "video_group"), (AUDIO_MEDIA, "audio_group"), (DATA_MEDIA, "data_group")].iter().enumerate()
        {
            let entry = groups.sub("TrackGroup", &[("Version", "1"), ("Index", &i.to_string())]);
            entry.leaf("First", media);
            entry.sub("Second", &[("ObjectRef", &a(role))]);
        }
        seq.leaf("Name", name);
        seq.leaf("PreviewFormatIdentifier", "fc3cd4d9-d839-8259-9276-05c5000000ea");
    }
    for ch in 0..2 {
        let s = sobj(&mut root, "ClipChannelSerializer", Some(&a(&format!("serializer_{ch}"))), None);
        s.leaf("SourceClipIndex", "0");
        s.leaf("mSourceChannelIndex", &ch.to_string());
    }
    {
        let group = sobj(&mut root, "VideoTrackGroup", Some(&a("video_group")), None);
        let inner = group.sub("TrackGroup", &[("Version", "1")]);
        indexed(inner.sub("Tracks", &[("Version", "1")]), "Track", "ObjectURef", &video_uids);
        inner.leaf("FrameRate", &fmt.frame_rate.to_string());
        inner.leaf("NextTrackID", &(video_uids.len() + 1).to_string());
        group.leaf(
            "ColorManagementSettings",
            "{\"autoToneMapEnabled\":true,\"enableLogColorManagement\":2,\"lutInterpolationMethod\":1}",
        );
        group.leaf(
            "ImmersiveVideoVRConfiguration",
            "{\"ambisonicsHRIR\":\"\",\"ambisonicsMonitoringType\":0,\"capturedHorizontalView\":360,\"capturedVerticalView\":180,\"fieldOfHorizontalView\":108,\"fieldOfVerticalView\":108,\"projectionType\":0,\"stereoscopicEye\":0,\"stereoscopicType\":0,\"version\":3}",
        );
        group.leaf(
            "OutputColorSpace",
            "{\"baseColorProfile\":{\"colorProfileName\":\"BT.709 RGB Full\"},\"baseProfileType\":1}",
        );
        group.leaf("AutoInputGamutCompressionEnabled", "true");
        group.leaf("IsGraphicsWhiteSameAsProject", "false");
        group.leaf("IsColorAwareEffectsEnabledSameAsProject", "false");
        group.leaf("FrameRect", &format!("0,0,{},{}", fmt.width, fmt.height));
        group.sub("ComponentOwner", &[("Version", "1")]).sub("Components", &[("ObjectRef", &a("video_chain"))]);
    }
    {
        let gid = uid("audio_group_id");
        let group = sobj(&mut root, "AudioTrackGroup", Some(&a("audio_group")), None);
        let inner = group.sub("TrackGroup", &[("Version", "1")]);
        indexed(inner.sub("Tracks", &[("Version", "1")]), "Track", "ObjectURef", &audio_uids);
        inner.leaf("FrameRate", AUDIO_FRAME_RATE);
        inner.leaf("NextTrackID", &(audio_uids.len() + 2).to_string());
        group.sub("MasterTrack", &[("ObjectRef", &a("mix_track"))]);
        group.leaf("ID", &gid);
        group.leaf("AutomationSafeFlags", "0");
        group.leaf("NumAdaptiveChannels", "2");
    }
    {
        let dg = sobj(&mut root, "DataTrackGroup", Some(&a("data_group")), None);
        let inner = dg.sub("TrackGroup", &[("Version", "1")]);
        inner.leaf("FrameRate", &fmt.frame_rate.to_string());
        inner.leaf("NextTrackID", "1");
    }
    for (i, u) in video_uids.iter().enumerate() {
        clip_track(&mut root, "VideoClipTrack", VIDEO_MEDIA, u, i + 1, i, i == 0);
    }
    sobj(&mut root, "VideoComponentChain", Some(&a("video_chain")), None).sub("ComponentChain", &[("Version", "3")]);
    for (i, u) in audio_uids.iter().enumerate() {
        let tid = uid(&format!("audio_track_id_{i}"));
        let t = clip_track(&mut root, "AudioClipTrack", AUDIO_MEDIA, u, i + 2, i, true);
        let audio_track = root.children[t].sub("AudioTrack", &[("Version", "12")]);
        audio_track
            .sub("ComponentOwner", &[("Version", "1")])
            .sub("Components", &[("ObjectRef", &a(&format!("strip_chain_{i}")))]);
        audio_track.sub("Panner", &[("ObjectRef", &a(&format!("panner_{i}")))]);
        audio_track.leaf("ID", &tid);
        audio_track.leaf("NextPannerID", "4294967279");
    }
    {
        let mid = uid("mix_track_id");
        let mix = sobj(&mut root, "AudioMixTrack", Some(&a("mix_track")), None);
        let at_ = mix.sub("AudioTrack", &[("Version", "12")]);
        at_.sub("ComponentOwner", &[("Version", "1")]).sub("Components", &[("ObjectRef", &a("master_strip_chain"))]);
        at_.sub("Panner", &[("ObjectRef", &a("default_panner"))]);
        at_.leaf("ID", &mid);
        at_.leaf("SubType", "3");
        at_.leaf("Assign", "0");
        at_.leaf("NextPannerID", "4294967279");
        let inner = mix.sub("Track", &[("Version", "4")]);
        let props = inner.sub("Node", &[("Version", "1")]).sub("Properties", &[("Version", "1")]);
        props.leaf("TL.SQTrackExpanded", "0");
        props.leaf("TL.SQTrackExpandedHeight", "41");
        inner.leaf("ID", "1");
        inner.leaf("MediaType", AUDIO_MEDIA);
        inner.leaf("Index", "0");
        mix.sub("Inlet", &[("ObjectRef", &a("inlet"))]);
    }
    for i in 0..AUDIO_TRACKS {
        strip_chain(
            sobj(&mut root, "AudioComponentChain", Some(&a(&format!("strip_chain_{i}"))), None),
            &a(&format!("fader_{i}")),
            &a(&format!("meter_{i}")),
        );
        let panner = sobj(&mut root, "StereoToStereoPanProcessor", Some(&a(&format!("panner_{i}"))), None);
        let processor = panner.sub("PanProcessor", &[("Version", "3")]);
        audio_component(processor, "4294967280", "0", &[a(&format!("balance_{i}"))], STEREO, "1");
    }
    strip_chain(
        sobj(&mut root, "AudioComponentChain", Some(&a("master_strip_chain")), None),
        &a("fader_master"),
        &a("meter_master"),
    );
    {
        let panner = sobj(&mut root, "DefaultPanProcessor", Some(&a("default_panner")), None);
        audio_component(panner.sub("PanProcessor", &[("Version", "3")]), "4294967280", "0", &[], STEREO, "1");
        panner.leaf("DefaultPannerInputChannelType", "1");
        panner.leaf("DefaultPannerOutputChannelType", "1");
    }
    {
        let inlet = sobj(&mut root, "AudioTrackInlet", Some(&a("inlet")), None);
        indexed(inlet.sub("Sources", &[("Version", "1")]), "Source", "ObjectURef", &audio_uids);
        inlet.leaf("AudioChannelLayout", STEREO);
    }
    for s in &strips {
        let master = s == "master";
        let fader = sobj(&mut root, "AudioFader", Some(&a(&format!("fader_{s}"))), None);
        audio_component(fader, "1", "1", &[a(&format!("volume_{s}")), a(&format!("mute_{s}"))], STEREO, "1");
        let meter = sobj(&mut root, "AudioMeter", Some(&a(&format!("meter_{s}"))), None);
        audio_component(meter, "2", "2", &[], STEREO, "1");
        if master {
            continue;
        }
        let pan = param_object(&mut root, &a(&format!("balance_{s}")), "ScalarParam");
        pan.leaf("StartKeyframe", "-91445760000000000,0.5,0,0,0,0,0,0");
        pan.leaf("CurrentValue", "0.5");
        pan.leaf("Name", "Balance");
        pan.leaf("IsInverted", "true");
    }
    for s in &strips {
        let volume = param_object(&mut root, &a(&format!("volume_{s}")), "ScalarParam");
        volume.leaf("Name", "Volume");
        volume.leaf("UpperBound", "5.6234130859375");
        volume.leaf("RangeLocked", "false");
        volume.leaf("UnitsString", "dB");
        let mute = param_object(&mut root, &a(&format!("mute_{s}")), "BoolParam");
        mute.leaf("Name", "Mute");
        mute.leaf("RangeLocked", "false");
    }
    root.indent_tree(0);
    root
}

/// `_splice_fragment`: attach a fragment's objects under fresh identifiers; returns the root
/// positions of the spliced objects by tag (the last of each tag).
pub fn splice_fragment(doc: &mut Document, mut fragment: Element) -> Result<HashMap<String, usize>> {
    let mut id_map: HashMap<String, String> = HashMap::new();
    let mut uid_map: HashMap<String, String> = HashMap::new();
    let mut next: u64 = doc.next_object_id().parse().unwrap_or(1);
    for e in &fragment.children {
        if let Some(id) = e.get("ObjectID") {
            id_map.insert(id.to_string(), next.to_string());
            next += 1;
        }
        if let Some(uid) = e.get("ObjectUID") {
            uid_map.insert(uid.to_string(), uuid4());
        }
    }
    fn rewrite(node: &mut Element, scoped: bool, ids: &HashMap<String, String>, uids: &HashMap<String, String>) {
        for child in node.children.iter_mut() {
            let child_scoped = scoped || child.get("ObjectID").is_some() || child.get("ObjectUID").is_some();
            if !child_scoped {
                if let Some(new) = child.get("ObjectRef").and_then(|r| ids.get(r)).cloned() {
                    child.set("ObjectRef", &new);
                }
                if let Some(new) = child.get("ObjectURef").and_then(|r| uids.get(r)).cloned() {
                    child.set("ObjectURef", &new);
                }
            }
            rewrite(child, child_scoped, ids, uids);
        }
    }
    let mut out = HashMap::new();
    for mut e in std::mem::take(&mut fragment.children) {
        if let Some(id) = e.get("ObjectID").map(str::to_string) {
            e.set("ObjectID", &id_map[&id]);
        }
        if let Some(uid) = e.get("ObjectUID").map(str::to_string) {
            e.set("ObjectUID", &uid_map[&uid]);
        }
        rewrite(&mut e, false, &id_map, &uid_map);
        let tag = e.tag.clone();
        let at = doc.attach_object(e)?;
        out.insert(tag, at);
    }
    Ok(out)
}

/// `_child_items` + `_add_item_ref`: list a panel item (by UID) in a container.
pub fn add_item_ref(container: &mut Element, uid: &str) {
    if container.find("Items").is_none() {
        let base = container.text.clone().unwrap_or_else(|| "\n\t\t".into());
        let mut items = Element::new("Items");
        items.set("Version", "1");
        items.text = Some(format!("{base}\t"));
        items.tail = Some(base.clone());
        container.text = Some(format!("{base}\t"));
        container.children.push(items);
    }
    let items = container.find_mut("Items").expect("made");
    let mut r = Element::new("Item");
    r.attrs = vec![("Index".into(), items.children.len().to_string()), ("ObjectURef".into(), uid.into())];
    items.append_child(r, Some("\n\t\t\t"));
}

/// Add a sequence to the project (`Project.add_sequence`); returns the Sequence's root position.
pub fn add_sequence(doc: &mut Document, name: &str, fmt: &SequenceFormat) -> Result<usize> {
    let spliced = splice_fragment(doc, sequence_fragment(name, fmt))?;
    let (Some(&seq), Some(&item)) = (spliced.get("Sequence"), spliced.get("ClipProjectItem")) else {
        return Err(Error::invalid("sequence template is missing its core objects"));
    };
    let uid = doc.root.children[item].get("ObjectUID").unwrap_or("").to_string();
    let root_ref = doc.root.find("Project").cloned().ok_or_else(|| Error::invalid("project has no root item"))?;
    let project = doc.resolve_index(&root_ref)?;
    let root_item_ref = doc.root.children[project]
        .find("RootProjectItem")
        .cloned()
        .ok_or_else(|| Error::invalid("project has no root item"))?;
    let root_item = doc.resolve_index(&root_item_ref)?;
    let container = doc.root.children[root_item]
        .find_mut("ProjectItemContainer")
        .ok_or_else(|| Error::invalid("root item has no ProjectItemContainer"))?;
    add_item_ref(container, &uid);
    Ok(seq)
}

// ------------------------------------------------------------------------ media import

/// What an import needs from a movie (`MovieInfo`).
#[derive(Debug, Clone)]
pub struct Movie {
    /// Frame size.
    pub width: i64,
    /// Frame size.
    pub height: i64,
    /// Ticks per frame.
    pub frame_rate: i64,
    /// Duration in ticks.
    pub duration: i64,
    /// `mov`.
    pub container: &'static str,
    /// Sample entry fourcc.
    pub codec: String,
    /// Sound: (sample rate, channels).
    pub audio: Option<(i64, i64)>,
    /// `VideoFieldType`.
    pub field_order: i64,
    /// Start timecode in ticks.
    pub start_ticks: i64,
    /// `TimecodeFormat`.
    pub timecode_format: i64,
}

fn damaged() -> Error {
    Error::invalid("malformed box in movie container")
}

/// `a + b` for offsets read from a movie file: a hostile one is an error, never a wrap.
fn plus(a: usize, b: usize) -> Result<usize> {
    a.checked_add(b).ok_or_else(damaged)
}

fn bytes_at(d: &[u8], at: usize, n: usize) -> Result<&[u8]> {
    d.get(at..plus(at, n)?).ok_or_else(damaged)
}

fn be32(d: &[u8], at: usize) -> Result<u32> {
    Ok(u32::from_be_bytes(bytes_at(d, at, 4)?.try_into().expect("4")))
}

fn be16(d: &[u8], at: usize) -> Result<u16> {
    Ok(u16::from_be_bytes(bytes_at(d, at, 2)?.try_into().expect("2")))
}

fn be64(d: &[u8], at: usize) -> Result<u64> {
    Ok(u64::from_be_bytes(bytes_at(d, at, 8)?.try_into().expect("8")))
}

/// The boxes in `d[start..end]`: kind, where the body starts and where the box ends.
fn boxes(d: &[u8], start: usize, end: usize) -> Result<Vec<([u8; 4], usize, usize)>> {
    let mut out = Vec::new();
    let mut off = start;
    while plus(off, 8)? <= end {
        let size = be32(d, off)? as u64;
        let kind: [u8; 4] = bytes_at(d, off + 4, 4)?.try_into().expect("4");
        // The header is 8 bytes, 16 when the size is a 64-bit number after the kind.
        let (size, header) = match size {
            1 => (be64(d, off + 8)?, 16u64),
            0 => ((end - off) as u64, 8),
            n => (n, 8),
        };
        if size < header {
            return Err(damaged());
        }
        let box_end = (off as u64).checked_add(size).filter(|e| *e <= end as u64).ok_or_else(damaged)? as usize;
        out.push((kind, off + header as usize, box_end));
        off = box_end;
        if out.len() > 100_000 {
            return Err(Error::invalid("too many boxes in movie container"));
        }
    }
    Ok(out)
}

fn find_box(d: &[u8], start: usize, end: usize, path: &[&[u8; 4]]) -> Result<Option<(usize, usize)>> {
    let mut span = (start, end);
    for kind in path {
        match boxes(d, span.0, span.1)?.into_iter().find(|(k, _, _)| k == *kind) {
            Some((_, b, e)) => span = (b, e),
            None => return Ok(None),
        }
    }
    Ok(Some(span))
}

/// The most of a movie file that is read: its `moov` box (the sample tables), which is a few
/// megabytes for hours of picture. The pictures and sound are never read.
const MAX_MOOV: u64 = 256 << 20;

/// The body of the first top-level `moov` box of `file`, walking the top-level boxes by seeking
/// past each one.
fn read_moov(file: &mut std::fs::File, len: u64) -> Result<Vec<u8>> {
    use std::io::{Read, Seek, SeekFrom};
    let unreadable = |e: std::io::Error| Error::invalid(format!("Media file is unavailable ({e})"));
    let mut pos = 0u64;
    for _ in 0..100_000 {
        let left = len.saturating_sub(pos);
        if left < 8 {
            break;
        }
        let mut head = [0u8; 16];
        file.seek(SeekFrom::Start(pos)).map_err(unreadable)?;
        file.read_exact(&mut head[..8]).map_err(unreadable)?;
        let mut size = u32::from_be_bytes(head[..4].try_into().expect("4")) as u64;
        let mut header = 8u64;
        if size == 1 {
            if left < 16 {
                return Err(damaged());
            }
            file.read_exact(&mut head[8..]).map_err(unreadable)?;
            size = u64::from_be_bytes(head[8..].try_into().expect("8"));
            header = 16;
        } else if size == 0 {
            size = left;
        }
        if size < header || size > left {
            return Err(damaged());
        }
        if &head[4..8] == b"moov" {
            let body = size - header;
            if body > MAX_MOOV {
                return Err(Error::invalid(format!(
                    "the movie's index is {} MiB, more than the {} MiB Splice reads",
                    body >> 20,
                    MAX_MOOV >> 20
                )));
            }
            let mut out = vec![0u8; body as usize];
            file.seek(SeekFrom::Start(pos + header)).map_err(unreadable)?;
            file.read_exact(&mut out).map_err(unreadable)?;
            return Ok(out);
        }
        pos += size;
    }
    Err(Error::invalid("not an MP4/MOV file"))
}

struct Trak {
    handler: [u8; 4],
    timescale: u32,
    format: [u8; 4],
    samples: u32,
    delta: u32,
    width: u16,
    height: u16,
    channels: u16,
    rate: u16,
    first_chunk: u64,
    field_order: i64,
    drop: bool,
    runs: u32,
}

fn read_trak(d: &[u8], start: usize, end: usize) -> Result<Trak> {
    let mut t = Trak {
        handler: [0; 4],
        timescale: 0,
        format: [0; 4],
        samples: 0,
        delta: 0,
        width: 0,
        height: 0,
        channels: 0,
        rate: 0,
        first_chunk: 0,
        field_order: 0,
        drop: false,
        runs: 0,
    };
    let media = find_box(d, start, end, &[b"mdia"])?.ok_or_else(|| Error::invalid("movie track has no mdia box"))?;
    if let Some(h) = find_box(d, media.0, media.1, &[b"hdlr"])? {
        t.handler = bytes_at(d, plus(h.0, 8)?, 4)?.try_into().expect("4");
    }
    if let Some(m) = find_box(d, media.0, media.1, &[b"mdhd"])? {
        let v = *d.get(m.0).ok_or_else(|| Error::invalid("malformed mdhd"))?;
        t.timescale = be32(d, plus(m.0, if v != 0 { 20 } else { 12 })?)?;
    }
    let table = find_box(d, media.0, media.1, &[b"minf", b"stbl"])?
        .ok_or_else(|| Error::invalid("movie track has no sample table"))?;
    if let Some(stsd) = find_box(d, table.0, table.1, &[b"stsd"])? {
        let entry = plus(stsd.0, 8)?;
        let entry_end = plus(entry, be32(d, entry)? as usize)?;
        t.format = bytes_at(d, plus(entry, 4)?, 4)?.try_into().expect("4");
        match &t.handler {
            b"vide" => {
                t.width = be16(d, plus(entry, 32)?)?;
                t.height = be16(d, plus(entry, 34)?)?;
                for (k, body, _) in boxes(d, plus(entry, 86)?, entry_end.min(d.len()))? {
                    if &k != b"fiel" {
                        continue;
                    }
                    let (fields, detail) = (*d.get(body).unwrap_or(&0), *d.get(plus(body, 1)?).unwrap_or(&0));
                    t.field_order = if fields != 2 {
                        0
                    } else if [1, 9].contains(&detail) {
                        1
                    } else if [6, 14].contains(&detail) {
                        2
                    } else {
                        return Err(Error::invalid(format!("unknown fiel field detail {detail}")));
                    };
                    break;
                }
            }
            b"soun" => {
                if be16(d, plus(entry, 16)?)? == 2 {
                    return Err(Error::invalid("version 2 audio sample descriptions are not supported"));
                }
                t.channels = be16(d, plus(entry, 24)?)?;
                t.rate = be16(d, plus(entry, 32)?)?;
            }
            b"tmcd" => t.drop = be32(d, plus(entry, 20)?)? & 1 != 0,
            _ => {}
        }
    }
    if let Some(s) = find_box(d, table.0, table.1, &[b"stts"])? {
        t.runs = be32(d, plus(s.0, 4)?)?;
        t.delta = be32(d, plus(s.0, 12)?)?;
    }
    if let Some(s) = find_box(d, table.0, table.1, &[b"stsz"])? {
        t.samples = be32(d, plus(s.0, 8)?)?;
    }
    if let Some(c) = find_box(d, table.0, table.1, &[b"stco"])? {
        t.first_chunk = be32(d, plus(c.0, 8)?)? as u64;
    } else if let Some(c) = find_box(d, table.0, table.1, &[b"co64"])? {
        t.first_chunk = be64(d, plus(c.0, 8)?).unwrap_or(0);
    }
    Ok(t)
}

fn timecode_format(frame_rate: i64, drop: bool) -> Option<i64> {
    Some(match (frame_rate, drop) {
        (10584000000, false) => 100,
        (10594584000, false) => 110,
        (8467200000, false) => 104,
        (5292000000, false) => 113,
        (5080320000, false) => 105,
        (4237833600, true) => 106,
        (4237833600, false) => 107,
        (4233600000, false) => 108,
        (10160640000, false) => 101,
        (8475667200, false) => 103,
        (8475667200, true) => 102,
        (8467200000, true) => 104,
        _ => return None,
    })
}

/// `_probe_movie` for MP4/MOV (`read_mp4_info`).
pub fn probe_movie(path: &Path) -> Result<Movie> {
    let suffix = path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    if suffix != "mp4" && suffix != "mov" {
        return Err(super::not_saved(&format!(
            "New .{suffix} media ({})",
            path.file_name().map(|n| n.to_string_lossy()).unwrap_or_default()
        )));
    }
    let unavailable = |e: std::io::Error| Error::invalid(format!("Media file is unavailable ({e})"));
    let mut file = std::fs::File::open(path).map_err(unavailable)?;
    let len = file.metadata().map_err(unavailable)?.len();
    let d = read_moov(&mut file, len)?;
    let (mut video, mut audio, mut start_tc, mut drop) = (None, None, 0u32, false);
    for (k, body, end) in boxes(&d, 0, d.len())? {
        if &k != b"trak" {
            continue;
        }
        let t = read_trak(&d, body, end)?;
        if &t.handler == b"vide" && video.is_none() {
            video = Some(t);
        } else if &t.handler == b"soun" {
            // Only one can be written, and which of them is the programme's is not known here.
            if audio.is_some() {
                return Err(super::not_saved("New media with several sound streams"));
            }
            audio = Some(t);
        } else if &t.handler == b"tmcd" && t.first_chunk != 0 {
            // The timecode is the 4 bytes of the track's first sample, far from the index.
            use std::io::{Read, Seek, SeekFrom};
            if t.first_chunk.checked_add(4).is_none_or(|e| e > len) {
                return Err(damaged());
            }
            let mut sample = [0u8; 4];
            file.seek(SeekFrom::Start(t.first_chunk))
                .and_then(|_| file.read_exact(&mut sample))
                .map_err(unavailable)?;
            start_tc = u32::from_be_bytes(sample);
            drop = t.drop;
        }
    }
    let v = video.ok_or_else(|| Error::invalid("movie container has no video track"))?;
    if v.delta == 0 || v.timescale == 0 {
        return Err(Error::invalid("movie video track has no frame duration"));
    }
    if v.runs > 1 {
        return Err(Error::invalid(format!("variable frame rate movies are not supported ({} stts runs)", v.runs)));
    }
    let tps = TICKS_PER_SECOND as i128;
    if (tps * v.delta as i128) % v.timescale as i128 != 0 {
        return Err(Error::invalid(format!("frame rate {}/{} is not a whole number of ticks", v.timescale, v.delta)));
    }
    let frame_rate = i64::try_from(tps * v.delta as i128 / v.timescale as i128)
        .map_err(|_| Error::invalid("movie video track has an impossible frame duration"))?;
    let tc = timecode_format(frame_rate, drop)
        .ok_or_else(|| Error::invalid(format!("no verified timecode format for a {frame_rate}-tick frame")))?;
    let codec = String::from_utf8_lossy(&v.format).into_owned();
    let too_long = || Error::invalid("movie is longer than Premiere can hold");
    let duration = (v.samples as i64).checked_mul(frame_rate).ok_or_else(too_long)?;
    let start_ticks = (start_tc as i64).checked_mul(frame_rate).ok_or_else(too_long)?;
    start_ticks.checked_add(duration).ok_or_else(too_long)?;
    Ok(Movie {
        width: v.width as i64,
        height: v.height as i64,
        frame_rate,
        duration,
        container: "mov",
        codec,
        audio: audio.map(|a| (a.rate as i64, a.channels as i64)),
        field_order: v.field_order,
        start_ticks,
        timecode_format: tc,
    })
}

fn channel_layout(channels: i64) -> String {
    if channels == 1 {
        return "[{\"channellabel\":0}]".into();
    }
    format!("[{}]", (0..channels).map(|i| format!("{{\"channellabel\":{}}}", 100 + i)).collect::<Vec<_>>().join(","))
}

fn relative_path(file: &str, dir: &str) -> String {
    let b = file.as_bytes();
    let windows = file.starts_with(r"\\") || b.len() > 1 && b[0].is_ascii_alphabetic() && b[1] == b':';
    let split = |p: &str| -> Vec<String> {
        p.split(|c| c == '/' || windows && c == '\\').filter(|s| !s.is_empty()).map(str::to_string).collect()
    };
    let same = |(a, b): &(&String, &String)| if windows { a.to_lowercase() == b.to_lowercase() } else { a == b };
    let (f, d) = (split(file), split(dir));
    let common = f.iter().zip(&d).take_while(same).count();
    if windows && common < if file.starts_with(r"\\") { 2 } else { 1 } {
        // Another drive, or another share of a server: no way there from here.
        return file.to_string();
    }
    let mut parts = vec!["..".to_string(); d.len() - common];
    parts.extend(f[common..].iter().cloned());
    if parts.is_empty() { ".".into() } else { parts.join(if windows { "\\" } else { "/" }) }
}

/// An imported item: its panel item (root position), master and clip objects.
#[derive(Debug, Clone)]
pub struct Imported {
    /// The `ClipProjectItem`.
    pub item: usize,
    /// The `MasterClip`.
    pub master: usize,
    /// The master's clips (VideoClip, then AudioClip when it has sound).
    pub clips: Vec<usize>,
    /// The media file.
    pub path: String,
}

/// `Project._import_video` for MP4/MOV: synthesize Premiere's object graph for a movie file.
pub fn import_movie(doc: &mut Document, path: &Path) -> Result<Imported> {
    import_movie_in(doc, path, None)
}

/// [`import_movie`] with the folder the Premiere project is in, which the media's relative
/// path is given from (else the folder this program runs in).
pub fn import_movie_in(doc: &mut Document, path: &Path, project_dir: Option<&Path>) -> Result<Imported> {
    const STREAM: &str = "a36e4719-3ec6-4a0c-ab11-8b4aab377aa5";
    let m = probe_movie(path)?;
    let (label_index, label_color) = if m.audio.is_none() { (0, 11405886) } else { (1, 6769408) };
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let resolved =
        std::fs::canonicalize(path).map_err(|e| Error::invalid(format!("Media file is unavailable ({e})")))?;
    // As Premiere writes it (`C:\x`), not as Windows resolves it (`\\?\C:\x`).
    let file_path = splice_model::paths::plain(&resolved).to_string_lossy().into_owned();
    let project_dir = match project_dir {
        Some(d) => splice_model::paths::plain_text(&d.to_string_lossy()),
        None => std::env::current_dir().map(|d| d.to_string_lossy().into_owned()).unwrap_or_else(|_| "/".into()),
    };
    let content_state = uuid4();
    // VideoStream (MOVIE_STREAM_PROFILES).
    let movie_cs = "{\"baseColorProfile\":{\"colorProfileData\":\"AQAAAP////8=\",\"colorProfileName\":\"BT.709,32f,Display-Referred\"},\"baseProfileType\":1}";
    let still_cs = "{\"baseColorProfile\":{\"colorProfileName\":\"BT.709 RGB Full\"},\"baseProfileType\":1}";
    let (cs, ignore_alpha, alpha_type, field_uncertain, codec_type) = match m.codec.as_str() {
        "avc1" => (movie_cs, true, Some("3"), true, None),
        "hvc1" => (movie_cs, true, Some("3"), true, Some("HEVC")),
        "apco" | "apcs" | "apcn" | "apch" | "AVdh" => (still_cs, false, None, false, None),
        other => return Err(Error::invalid(format!("no verified VideoStream profile for ('mov', '{other}')"))),
    };
    let mut vs = top("VideoStream", STREAM, "22", None);
    vs.leaf_t("FrameRate", &m.frame_rate.to_string(), "\n\t\t");
    vs.leaf_t("Duration", &m.duration.to_string(), "\n\t\t");
    if ignore_alpha {
        vs.leaf_t("IgnoreAlpha", "true", "\n\t\t");
    }
    vs.leaf_t("FrameRect", &format!("0,0,{},{}", m.width, m.height), "\n\t\t");
    let stamped = codec_type.unwrap_or(&m.codec);
    if stamped != "DIB " {
        let b = stamped.as_bytes();
        let fourcc = b.iter().fold(0u64, |acc, &x| (acc << 8) | x as u64);
        vs.leaf_t("CodecType", &fourcc.to_string(), "\n\t\t");
    }
    vs.leaf_t("OriginalColorSpace", cs, "\n\t\t");
    if let Some(a) = alpha_type {
        vs.leaf_t("AlphaType", a, "\n\t\t");
    }
    if m.field_order != 0 {
        vs.leaf_t("OriginalFieldType", &m.field_order.to_string(), "\n\t\t");
    }
    if field_uncertain {
        vs.leaf_t("FieldTypeIsUncertain", "true", "\n\t\t");
    }
    vs.leaf_t("OriginalImageOrientationType", "1", "\n\t\t");
    if let Some(l) = vs.children.last_mut() {
        l.tail = Some("\n\t".into());
    }
    let stream_id = doc.add_object(vs)?;
    let mut audio_stream_id = None;
    let mut audio_rate = None;
    if let Some((rate, channels)) = m.audio {
        if rate <= 0 {
            return Err(Error::invalid("movie sound has no sample rate"));
        }
        let r = TICKS_PER_SECOND / rate;
        audio_rate = Some(r);
        let mut s = top("AudioStream", "0b5cf52f-2b85-4863-890b-8844b64ecfe9", "8", None);
        s.leaf_t("FrameRate", &r.to_string(), "\n\t\t");
        s.leaf_t("AudioChannelLayout", &channel_layout(channels), "\n\t\t");
        s.leaf_t("Duration", &m.duration.to_string(), "\n\t\t");
        s.leaf_t("SampleType", "7", "\n\t");
        audio_stream_id = Some(doc.add_object(s)?);
    }
    let media_uid = uuid4();
    let mut media = top("Media", "7a5c103e-f3ac-4391-b6b4-7cc3d2f9a7ff", "30", Some(&media_uid));
    if let Some(a) = &audio_stream_id {
        media.sub_t("AudioStream", &[("ObjectRef", a)], "\n\t\t");
    }
    media.sub_t("VideoStream", &[("ObjectRef", &stream_id)], "\n\t\t");
    let units: Vec<u8> = content_state.encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
    let blob = base64::engine::general_purpose::STANDARD.encode(units);
    let hash = uuid4();
    {
        let state = media.sub("ModificationState", &[("Encoding", "base64"), ("BinaryHash", &hash)]);
        state.text = Some(format!("{blob}\n\t\t"));
        state.tail = Some("\n\t\t".into());
    }
    media.leaf_t("RelativePath", &relative_path(&file_path, &project_dir), "\n\t\t");
    media.leaf_t("FilePath", &file_path, "\n\t\t");
    media.leaf_t("ImplementationID", "1fa18bfa-255c-44b1-ad73-56bcd99fceaf", "\n\t\t");
    media.leaf_t("Title", &name, "\n\t\t");
    media.leaf_t("FileKey", &uuid4(), "\n\t\t");
    if let Some(r) = audio_rate {
        media.leaf_t("ConformedAudioRate", &r.to_string(), "\n\t\t");
    }
    if m.start_ticks != 0 {
        media.leaf_t("AlternateStart", &m.start_ticks.to_string(), "\n\t\t");
        media.leaf_t("UseAlternateStart", "true", "\n\t\t");
    }
    media.leaf_t("ContentAndMetadataState", &content_state, "\n\t\t");
    media.leaf_t("ActualMediaFilePath", &file_path, "\n\t");
    media.set("ObjectUID", &media_uid);
    doc.attach_object(media)?;
    let source = |tag: &str, class: &str| {
        let mut e = top(tag, class, "2", None);
        let src = e.sub("MediaSource", &[("Version", "4")]);
        src.text = Some("\n\t\t\t".into());
        src.tail = Some("\n\t\t".into());
        let c = src.sub("Content", &[("Version", "10")]);
        c.text = Some("\n\t\t\t".into());
        c.tail = Some("\n\t\t\t".into());
        src.sub_t("Media", &[("ObjectURef", &media_uid)], "\n\t\t");
        e.leaf_t("OriginalDuration", &m.duration.to_string(), "\n\t");
        e
    };
    let source_id = doc.add_object(source("VideoMediaSource", "e64ddf74-8fac-4682-8aa8-0e0ca2248949"))?;
    let mut markers = top("Markers", "bee50706-b524-416c-9f03-b596ce5f6866", "4", None);
    markers.leaf_t("ByGUID", "byGUID", "\n\t\t");
    markers.leaf_t("LastMetadataState", "00000000-0000-0000-0000-000000000000", "\n\t\t");
    markers.leaf_t("LastContentState", &content_state, "\n\t");
    let markers_id = doc.add_object(markers)?;
    let mut logging = top("ClipLoggingInfo", "77ab7fdd-dcdf-465d-9906-7a330ca1e738", "10", None);
    if m.audio.is_none() {
        logging.leaf_t("CaptureMode", "2", "\n\t\t");
    }
    logging.leaf_t("ClipName", &name, "\n\t\t");
    logging.leaf_t("TimecodeFormat", &m.timecode_format.to_string(), "\n\t\t");
    logging.leaf_t("MediaInPoint", &m.start_ticks.to_string(), "\n\t\t");
    logging.leaf_t("MediaOutPoint", &(m.start_ticks + m.duration).to_string(), "\n\t\t");
    logging.leaf_t("MediaFrameRate", &m.frame_rate.to_string(), "\n\t");
    let logging_id = doc.add_object(logging)?;
    let template_clip = |tag: &str, class: &str, version: &str, core_tail: &str, src: &str| {
        let mut e = top(tag, class, version, None);
        let core = e.sub("Clip", &[("Version", "18")]);
        core.text = Some("\n\t\t\t".into());
        core.tail = Some(core_tail.into());
        let node = core.sub("Node", &[("Version", "1")]);
        node.text = Some("\n\t\t\t\t".into());
        node.tail = Some("\n\t\t\t".into());
        let props = node.sub("Properties", &[("Version", "1")]);
        props.text = Some("\n\t\t\t\t\t".into());
        props.tail = Some("\n\t\t\t".into());
        props.leaf_t("asl.clip.label.color", &label_color.to_string(), "\n\t\t\t\t\t");
        props.leaf_t("asl.clip.label.name", &format!("BE.Prefs.LabelColors.{label_index}"), "\n\t\t\t\t");
        let owner = core.sub("MarkerOwner", &[("Version", "1")]);
        owner.text = Some("\n\t\t\t\t".into());
        owner.tail = Some("\n\t\t\t".into());
        owner.sub_t("Markers", &[("ObjectRef", &markers_id)], "\n\t\t\t");
        core.sub_t("Source", &[("ObjectRef", src)], "\n\t\t\t");
        core.leaf_t("ClipID", &uuid4(), "\n\t\t\t");
        core.leaf_t("InUse", "false", "\n\t\t");
        e
    };
    let mut clip_ids = vec![doc.add_object(template_clip(
        "VideoClip",
        "9308dbef-2440-4acb-9ab2-953b9a4e82ec",
        "11",
        "\n\t",
        &source_id,
    ))?];
    let master_uid = uuid4();
    let master = match m.audio {
        None => {
            let mut g = top("ClipChannelGroupVectorSerializer", "a3127a8c-95d4-456e-a7f5-171b3f922426", "1", None);
            g.text = Some("\n\t".into());
            let groups_id = doc.add_object(g)?;
            let mut e = top("MasterClip", "fb11c33a-b0a9-4465-aa94-b6d5db2628cf", "12", Some(&master_uid));
            e.sub_t("LoggingInfo", &[("ObjectRef", &logging_id)], "\n\t\t");
            let clips = e.sub("Clips", &[("Version", "1")]);
            clips.text = Some("\n\t\t\t".into());
            clips.tail = Some("\n\t\t".into());
            clips.sub_t("Clip", &[("Index", "0"), ("ObjectRef", &clip_ids[0])], "\n\t\t");
            e.sub_t("AudioClipChannelGroups", &[("ObjectRef", &groups_id)], "\n\t\t");
            e.leaf_t("Name", &name, "\n\t\t");
            e.leaf_t("MasterClipChangeVersion", "0", "\n\t");
            e
        }
        Some((_, channels)) => {
            let channel_type = match channels {
                1 => 0,
                2 => 1,
                6 => 2,
                n => return Err(Error::invalid(format!("{n}-channel movie audio is not supported"))),
            };
            let audio_source_id = doc.add_object(source("AudioMediaSource", "f588da05-fc2a-4fbc-9383-74d653b379e3"))?;
            let mut secondary_ids = Vec::new();
            for ch in 0..channels {
                let mut s = top("SecondaryContent", "f9d004b5-cb04-4e2f-af6f-64fadc2c4be9", "1", None);
                s.sub_t("Content", &[("ObjectRef", &audio_source_id)], "\n\t\t");
                s.leaf_t("ChannelIndex", &ch.to_string(), "\n\t");
                secondary_ids.push(doc.add_object(s)?);
            }
            let layout = channel_layout(channels);
            let mut ac =
                template_clip("AudioClip", "b8830d03-de02-41ee-84ec-fe566dc70cd9", "8", "\n\t\t", &audio_source_id);
            {
                let sec = ac.sub("SecondaryContents", &[("Version", "1")]);
                sec.text = Some("\n\t\t\t".into());
                sec.tail = Some("\n\t\t".into());
                indexed_refs(sec, "SecondaryContentItem", &secondary_ids);
            }
            ac.leaf_t("AudioChannelLayout", &layout, "\n\t");
            clip_ids.push(doc.add_object(ac)?);
            let mut channel_ids = Vec::new();
            for ch in 0..channels {
                let mut s = top("ClipChannelSerializer", "5c89aa7a-89a6-4483-becd-f2b1def42316", "1", None);
                s.leaf_t("SourceClipIndex", "0", "\n\t\t");
                s.leaf_t("mSourceChannelIndex", &ch.to_string(), "\n\t");
                channel_ids.push(doc.add_object(s)?);
            }
            let mut v = top("ClipChannelVectorSerializer", "333d203b-3a53-4195-8894-fc7523ff3dc7", "1", None);
            {
                let c = v.sub("ClipChannels", &[("Version", "1")]);
                c.text = Some("\n\t\t\t".into());
                c.tail = Some("\n\t\t".into());
                indexed_refs(c, "ClipChannelItem", &channel_ids);
            }
            v.leaf_t("ChannelType", &channel_type.to_string(), "\n\t");
            let vector_id = doc.add_object(v)?;
            let mut g = top("ClipChannelGroupVectorSerializer", "a3127a8c-95d4-456e-a7f5-171b3f922426", "1", None);
            {
                let vectors = g.sub("ClipChannelVectors", &[("Version", "1")]);
                vectors.text = Some("\n\t\t\t".into());
                vectors.tail = Some("\n\t".into());
                indexed_refs(vectors, "ClipChannelVectorItem", &[vector_id]);
            }
            let groups_id = doc.add_object(g)?;
            let mut chain = top("AudioComponentChain", "3cb131d1-d3c0-47ae-a19a-bdf75ea11674", "4", None);
            chain.leaf_t("DefaultVol", "true", "\n\t\t");
            chain.leaf_t("DefaultVolumeComponentID", "1", "\n\t\t");
            if channels > 1 {
                chain.leaf_t("DefaultChannelVolumeComponentID", "2", "\n\t\t");
            }
            {
                let c = chain.sub("ComponentChain", &[("Version", "3")]);
                c.text = Some("\n\t\t".into());
                c.tail = Some(if channels > 1 { "\n\t\t".into() } else { "\n\t".into() });
            }
            if channels > 1 {
                chain.leaf_t("AudioChannelLayout", &layout, "\n\t\t");
                chain.leaf_t("ChannelType", &channel_type.to_string(), "\n\t");
            }
            let chain_id = doc.add_object(chain)?;
            let mut e = top("MasterClip", "fb11c33a-b0a9-4465-aa94-b6d5db2628cf", "12", Some(&master_uid));
            e.sub_t("LoggingInfo", &[("ObjectRef", &logging_id)], "\n\t\t");
            {
                let chains = e.sub("AudioComponentChains", &[("Version", "1")]);
                chains.text = Some("\n\t\t\t".into());
                chains.tail = Some("\n\t\t".into());
                indexed_refs(chains, "AudioComponentChain", &[chain_id]);
            }
            {
                let clips = e.sub("Clips", &[("Version", "1")]);
                clips.text = Some("\n\t\t\t".into());
                clips.tail = Some("\n\t\t".into());
                indexed_refs(clips, "Clip", &clip_ids);
            }
            e.sub_t("AudioClipChannelGroups", &[("ObjectRef", &groups_id)], "\n\t\t");
            e.leaf_t("Name", &name, "\n\t\t");
            e.leaf_t("DefMappingID", &uuid4(), "\n\t\t");
            e.leaf_t("MasterClipChangeVersion", "1", "\n\t");
            e
        }
    };
    let master_at = doc.attach_object(master)?;
    let item_uid = uuid4();
    let mut item = top("ClipProjectItem", "cb4e0ed7-aca1-4171-8525-e3658dec06dd", "1", Some(&item_uid));
    {
        let pi = item.sub("ProjectItem", &[("Version", "1")]);
        pi.text = Some("\n\t\t\t".into());
        pi.tail = Some("\n\t\t".into());
        let node = pi.sub("Node", &[("Version", "1")]);
        node.text = Some("\n\t\t\t\t".into());
        node.tail = Some("\n\t\t\t".into());
        let props = node.sub("Properties", &[("Version", "1")]);
        props.text = Some("\n\t\t\t\t\t".into());
        props.tail = Some("\n\t\t\t".into());
        props.leaf_t("Column.PropertyText.Label", &format!("BE.Prefs.LabelColors.{label_index}"), "\n\t\t\t\t");
        pi.leaf_t("Name", &name, "\n\t\t");
    }
    item.sub_t("MasterClip", &[("ObjectURef", &master_uid)], "\n\t");
    let item_at = doc.attach_object(item)?;
    // Listed in the root bin.
    let root_ref = doc.root.find("Project").cloned().ok_or_else(|| Error::invalid("project has no root item"))?;
    let project = doc.resolve_index(&root_ref)?;
    let rr = doc.root.children[project]
        .find("RootProjectItem")
        .cloned()
        .ok_or_else(|| Error::invalid("project has no root item"))?;
    let root_item = doc.resolve_index(&rr)?;
    let container = doc.root.children[root_item]
        .find_mut("ProjectItemContainer")
        .ok_or_else(|| Error::invalid("target item has no ProjectItemContainer"))?;
    add_item_ref(container, &item_uid);
    let clips = clip_ids.iter().map(|id| doc.index_of_id(id).expect("added")).collect();
    Ok(Imported { item: item_at, master: master_at, clips, path: file_path })
}

// ------------------------------------------------------------------------ placement

fn new_clip_track_item(chain_id: &str, subclip_id: &str, end: i64) -> Element {
    let mut inner = Element::new("ClipTrackItem");
    inner.set("Version", "8");
    inner.text = Some("\n\t\t\t".into());
    inner.tail = Some("\n\t\t".into());
    {
        let owner = inner.sub("ComponentOwner", &[("Version", "1")]);
        owner.text = Some("\n\t\t\t\t".into());
        owner.tail = Some("\n\t\t\t".into());
        owner.sub_t("Components", &[("ObjectRef", chain_id)], "\n\t\t\t");
    }
    {
        let ti = inner.sub("TrackItem", &[("Version", "4")]);
        ti.text = Some("\n\t\t\t\t".into());
        ti.tail = Some("\n\t\t\t".into());
        ti.leaf_t("End", &end.to_string(), "\n\t\t\t");
    }
    inner.sub_t("SubClip", &[("ObjectRef", subclip_id)], "\n\t\t");
    inner
}

fn bare(tag: &str, class: &str, version: &str) -> Element {
    let mut e = Element::new(tag);
    e.attrs =
        vec![("ObjectID".into(), String::new()), ("ClassID".into(), class.into()), ("Version".into(), version.into())];
    e.text = Some("\n\t\t".into());
    e
}

fn video_track_item(chain: &str, subclip: &str, end: i64, stream: Option<&Element>) -> Element {
    let mut e = bare("VideoClipTrackItem", "368b0406-29e3-4923-9fcd-094fbf9a1089", "8");
    e.children.push(new_clip_track_item(chain, subclip, end));
    let aspect =
        stream.and_then(|s| s.find_text("PixelAspectRatio")).filter(|s| !s.is_empty()).unwrap_or("1,1").to_string();
    let rect = stream.and_then(|s| s.find_text("FrameRect")).map(str::to_string);
    e.leaf_t("PixelAspectRatio", &aspect, "\n\t\t");
    e.leaf_t("ToneMapSettings", "{\"peak\":-1,\"version\":3}", if rect.is_some() { "\n\t\t" } else { "\n\t" });
    if let Some(r) = rect {
        e.leaf_t("FrameRect", &r, "\n\t");
    }
    e
}

fn subclip_element(clip_id: &str, master_uid: &str, name: &str) -> Element {
    let mut e = bare("SubClip", "e0c58dc9-dbdd-4166-aef7-5db7e3f22e84", "6");
    e.sub_t("Clip", &[("ObjectRef", clip_id)], "\n\t\t");
    e.sub_t("MasterClip", &[("ObjectURef", master_uid)], "\n\t\t");
    e.leaf_t("Name", name, "\n\t\t");
    e.leaf_t("OrigChGrp", "0", "\n\t");
    e
}

/// Where a track lives in the graph: (audio, track index).
pub type TrackPos = (bool, usize);

/// `Track._place_on_timeline`.
pub fn place_on_timeline(item: &mut Element, start: i64) {
    let Some(ti) = item.find_mut("ClipTrackItem/TrackItem") else { return };
    let end: i64 = ti.find_text("End").and_then(|t| t.parse().ok()).unwrap_or(0);
    let source_start: i64 = ti.find_text("Start").and_then(|t| t.parse().ok()).unwrap_or(0);
    let duration = end - source_start;
    if let Some(e) = ti.find_mut("End") {
        e.text = Some((start + duration).to_string());
    }
    match (start != 0, ti.find("Start").is_some()) {
        (true, false) => {
            let _ = ti.insert_leaf_before("End", "Start", &start.to_string());
        }
        (true, true) => ti.find_mut("Start").expect("present").text = Some(start.to_string()),
        (false, true) => {
            ti.remove_named("Start");
        }
        _ => {}
    }
}

/// `Track.add_clip`: place an imported item's video or audio half on a track.
pub fn add_clip(
    doc: &mut Document,
    graph: &mut model::Graph,
    seq: usize,
    pos: TrackPos,
    imported: &Imported,
    start: i64,
    timebase: i64,
) -> Result<TrackItem> {
    let wanted = if pos.0 { "AudioClip" } else { "VideoClip" };
    let own = *imported.clips.iter().find(|&&c| doc.root.children[c].tag == wanted).ok_or_else(|| {
        Error::invalid(format!("item has no {} stream to place", if pos.0 { "audio" } else { "video" }))
    })?;
    let core =
        doc.root.children[own].find("Clip").cloned().ok_or_else(|| Error::invalid("master clip has no Clip core"))?;
    let (in_ticks, out_ticks) = match core.find_text("OutPoint") {
        Some(out) => (core.find_text("InPoint").and_then(|t| t.parse().ok()).unwrap_or(0), model::py_int(out)?),
        None => {
            let source =
                doc.resolve(core.find("Source").ok_or_else(|| Error::invalid("master clip has no Source"))?)?;
            let mut d = model::py_int(
                source
                    .find_text("OriginalDuration")
                    .ok_or_else(|| Error::invalid("media source has no OriginalDuration"))?,
            )?;
            if timebase != 0 {
                d -= d.rem_euclid(timebase);
            }
            (0, d)
        }
    };
    let mut clip = doc.root.children[own].clone();
    {
        let cc = clip.find_mut("Clip").expect("checked");
        cc.remove_named("InUse");
        if cc.find("OutPoint").is_none() {
            cc.insert_leaf_before("ClipID", "OutPoint", &out_ticks.to_string())?;
        }
        if cc.find("InPoint").is_none() {
            cc.insert_leaf_before("ClipID", "InPoint", &in_ticks.to_string())?;
        }
        cc.find_mut("ClipID").ok_or_else(|| Error::invalid("master clip has no ClipID"))?.text = Some(uuid4());
    }
    if pos.0 {
        let refs: Vec<usize> = clip.find_all("SecondaryContents/SecondaryContentItem").iter().map(|_| 0).collect();
        for (n, _) in refs.iter().enumerate() {
            let item_ref = clip.find_all("SecondaryContents/SecondaryContentItem")[n].clone();
            let template = doc.resolve(&item_ref)?.clone();
            let content_ref = template
                .find("Content")
                .and_then(|c| c.get("ObjectRef"))
                .ok_or_else(|| Error::invalid("secondary content has no Content reference"))?
                .to_string();
            let mut content = bare("SecondaryContent", "f9d004b5-cb04-4e2f-af6f-64fadc2c4be9", "1");
            content.sub_t("Content", &[("ObjectRef", &content_ref)], "\n\t\t");
            content.leaf_t(
                "ChannelIndex",
                template.find_text("ChannelIndex").filter(|s| !s.is_empty()).unwrap_or("0"),
                "\n\t",
            );
            let id = doc.add_object(content)?;
            let sc = clip.find_mut("SecondaryContents").expect("listed");
            if let Some(r) = sc.children.iter_mut().filter(|c| c.tag == "SecondaryContentItem").nth(n) {
                r.set("ObjectRef", &id);
            }
        }
    }
    let clip_id = doc.add_object(clip)?;
    let master = &doc.root.children[imported.master];
    let name = master.find_text("Name").unwrap_or("").to_string();
    let master_uid = master.get("ObjectUID").unwrap_or("").to_string();
    let subclip_id = doc.add_object(subclip_element(&clip_id, &master_uid, &name))?;
    let chain = if pos.0 {
        let mut e = bare("AudioComponentChain", "3cb131d1-d3c0-47ae-a19a-bdf75ea11674", "4");
        e.leaf_t("DefaultVol", "true", "\n\t\t");
        e.leaf_t("DefaultVolumeComponentID", "1", "\n\t\t");
        let c = e.sub("ComponentChain", &[("Version", "3")]);
        c.text = Some("\n\t\t\t".into());
        c.tail = Some("\n\t".into());
        let node = c.sub("Node", &[("Version", "1")]);
        node.text = Some("\n\t\t\t\t".into());
        node.tail = Some("\n\t\t".into());
        let props = node.sub("Properties", &[("Version", "1")]);
        props.text = Some("\n\t\t\t\t\t".into());
        props.tail = Some("\n\t\t\t".into());
        props.leaf_t("MZ.ComponentChain.ActiveComponentID", "1", "\n\t\t\t\t\t");
        props.leaf_t("MZ.ComponentChain.ActiveComponentParamIndex", "4294967295", "\n\t\t\t\t");
        e
    } else {
        let mut e = bare("VideoComponentChain", "0970e08a-f58f-4108-b29a-1a717b8e12e2", "3");
        for (k, v) in [("DefaultMotion", "true"), ("DefaultOpacity", "true"), ("DefaultMotionComponentID", "1")] {
            e.leaf_t(k, v, "\n\t\t");
        }
        e.leaf_t("DefaultOpacityComponentID", "2", "\n\t\t");
        let c = e.sub("ComponentChain", &[("Version", "3")]);
        c.text = Some("\n\t\t".into());
        c.tail = Some("\n\t".into());
        e
    };
    let chain_id = doc.add_object(chain)?;
    let mut item = if pos.0 {
        let mut e = bare("AudioClipTrackItem", "064ec682-9ba6-11d5-af2d-9ca32c7d6164", "11");
        e.children.push(new_clip_track_item(&chain_id, &subclip_id, out_ticks - in_ticks));
        e.leaf_t("ID", &uuid4(), "\n\t\t");
        e.leaf_t("PreRenderComponentChainHashVersion", "1", "\n\t");
        e
    } else {
        let stream = (|| -> Option<Element> {
            let s = doc.resolve(core.find("Source")?).ok()?;
            let m = doc.resolve(s.find("MediaSource/Media")?).ok()?;
            Some(doc.resolve(m.find("VideoStream")?).ok()?.clone())
        })();
        video_track_item(&chain_id, &subclip_id, out_ticks - in_ticks, stream.as_ref())
    };
    place_on_timeline(&mut item, start);
    let item_id = doc.add_object(item)?;
    let track = graph_track(graph, seq, pos).elem;
    add_track_item_ref(doc, track, &item_id, "ClipItems")?;
    let placed = TrackItem {
        elem: doc.index_of_id(&item_id).expect("added"),
        subclip: doc.index_of_id(&subclip_id).expect("added"),
        clip: doc.index_of_id(&clip_id).expect("added"),
        components: vec![],
    };
    graph_track(graph, seq, pos).clips.push(placed.clone());
    // The panel item becomes known to the graph so the clip's media resolves.
    if !graph.by_master_uid.contains_key(&master_uid) {
        graph.items.push(model::Item {
            elem: imported.item,
            kind: model::ItemType::Clip,
            parent: graph.root_item,
            children: vec![],
            master: Some(imported.master),
            media_path: Some(super::read::posix_path(&imported.path)),
            clip_elements: imported.clips.clone(),
            default_out: None,
            sequence_uid: None,
        });
        let at = graph.items.len() - 1;
        if let Some(r) = graph.root_item {
            graph.items[r].children.push(at);
        }
        graph.by_master_uid.insert(master_uid, at);
    }
    Ok(placed)
}

/// The graph's track at a position.
pub fn graph_track(graph: &mut model::Graph, seq: usize, (audio, i): TrackPos) -> &mut model::Track {
    let s = &mut graph.sequences[seq];
    if audio { &mut s.audio[i] } else { &mut s.video[i] }
}

/// `Track._add_track_item_ref`.
pub fn add_track_item_ref(doc: &mut Document, track: usize, object_id: &str, container: &str) -> Result<()> {
    let t = &mut doc.root.children[track];
    let ci = t
        .find_mut(&format!("ClipTrack/{container}"))
        .ok_or_else(|| Error::invalid(format!("track has no {container} container")))?;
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

// ------------------------------------------------------------------------ transitions

/// What a transition is placed with.
pub struct TransitionSpec<'a> {
    /// Effect match name.
    pub match_name: &'a str,
    /// Display name.
    pub name: &'a str,
    /// Total length in ticks.
    pub duration: i64,
    /// Ticks before the cut.
    pub cut_offset: i64,
}

fn frames(ticks: i64, timebase: i64) -> i64 {
    ticks.div_euclid(timebase) * timebase
}

/// `Track.add_transition` at a clip's head, with an explicit duration and cut offset (how
/// `save_project` calls it).
pub fn add_transition(
    doc: &mut Document,
    graph: &mut model::Graph,
    seq: usize,
    pos: TrackPos,
    clip: &TrackItem,
    spec: &TransitionSpec,
    timebase: i64,
) -> Result<()> {
    if timebase == 0 {
        return Err(Error::invalid("sequence has no timebase to align a transition to"));
    }
    let v = model::View { doc, g: graph };
    let clips = graph.sequences[seq].clone();
    let track = if pos.0 { &clips.audio[pos.1] } else { &clips.video[pos.1] };
    let start = v.start(clip)?;
    let mut neighbour = None;
    for c in &track.clips {
        if c.elem != clip.elem && (v.end(c)? - start).abs() <= model::SAME_TICKS {
            neighbour = Some(c.clone());
            break;
        }
    }
    let speed = |c: &TrackItem| v.speed(c);
    let handle_before =
        |c: &TrackItem| -> Result<i64> { Ok((v.source_ticks(c, "InPoint")? as f64 / speed(c)?).trunc() as i64) };
    let source_duration = |c: &TrackItem| -> Result<i64> {
        let item = graph
            .project_item(doc, c)
            .ok_or_else(|| Error::invalid("cannot size a transition: the clip's source duration is unknown"))?;
        let it = &graph.items[item];
        let core = it
            .clip_elements
            .first()
            .and_then(|&e| model::clip_core(&doc.root.children[e]))
            .ok_or_else(|| Error::invalid("cannot size a transition: the clip's source duration is unknown"))?;
        let src = doc.resolve(core.find("Source").ok_or_else(|| Error::invalid("cannot size a transition"))?)?;
        model::py_int(src.find_text("OriginalDuration").unwrap_or("0"))
    };
    let handle_after = |c: &TrackItem| -> Result<i64> {
        Ok(((source_duration(c)? - v.source_ticks(c, "OutPoint")?) as f64 / speed(c)?).trunc().max(0.0) as i64)
    };
    let (s, e, offset) = match &neighbour {
        None => {
            let wanted = frames(spec.duration, timebase);
            if wanted <= 0 {
                return Err(Error::invalid("a transition needs at least one whole frame"));
            }
            if wanted > v.end(clip)? - start {
                return Err(Error::invalid("transition is longer than the clip it sits on"));
            }
            (start, start + wanted, 0)
        }
        Some(out) => {
            if !(0..=spec.duration).contains(&spec.cut_offset) {
                return Err(Error::invalid("transition cut offset must fall within its duration"));
            }
            let before = frames(spec.cut_offset, timebase);
            let after = frames(spec.duration, timebase) - before;
            if before - model::SAME_TICKS > handle_before(clip)?.min(v.end(out)? - v.start(out)?)
                || after - model::SAME_TICKS > handle_after(out)?.min(v.end(clip)? - v.start(clip)?)
            {
                return Err(Error::invalid("trim the shots to leave more source footage for this transition"));
            }
            let cut = v.end(out)?;
            (cut - before, cut + after, before)
        }
    };
    if doc.root.children[clip.elem].find("ClipTrackItem/HeadTransition").is_some() {
        return Err(Error::invalid("clip already has a HeadTransition"));
    }
    if let Some(n) = &neighbour
        && doc.root.children[n.elem].find("ClipTrackItem/TailTransition").is_some()
    {
        return Err(Error::invalid("the adjacent clip already has a TailTransition"));
    }
    let video = !pos.0;
    let layout = doc.root.children[clip.clip].find_text("AudioChannelLayout").map(str::to_string);
    let mut element = Element::new(if video { "VideoTransitionTrackItem" } else { "AudioTransitionTrackItem" });
    element.attrs = vec![
        (
            "ClassID".into(),
            if video { "3eeaed31-f78e-4144-b8e8-077656517181" } else { "23f687b6-9c5a-42f4-bea1-e7b3e28e7082" }.into(),
        ),
        ("Version".into(), if video { "6" } else { "4" }.into()),
    ];
    element.text = Some("\n\t\t".into());
    {
        let inner = element.sub("TransitionTrackItem", &[("Version", "3")]);
        inner.text = Some("\n\t\t\t".into());
        inner.tail = Some("\n\t".into());
        let ti = inner.sub("TrackItem", &[("Version", "4")]);
        ti.text = Some("\n\t\t\t\t".into());
        ti.tail = Some("\n\t\t\t".into());
        if s != 0 {
            ti.leaf_t("Start", &s.to_string(), "\n\t\t\t\t");
        }
        ti.leaf_t("End", &e.to_string(), "\n\t\t\t");
        inner.leaf_t("Alignment", &offset.to_string(), "\n\t\t\t");
        inner.leaf_t("DisplayName", spec.name, "\n\t\t\t");
        inner.leaf_t("MatchName", spec.match_name, "\n\t\t\t");
        let on_cut = neighbour.is_some();
        inner.leaf_t("HasOutgoingClip", if on_cut { "true" } else { "false" }, "\n\t\t\t");
        inner.leaf_t("HasIncomingClip", "true", "\n\t\t");
        if layout.is_some() {
            inner.tail = Some("\n\t\t".into());
        }
    }
    if let Some(l) = &layout {
        element.leaf_t("AudioChannelLayout", l, "\n\t");
    }
    let id = doc.add_object(element)?;
    let track_elem = graph_track(graph, seq, pos).elem;
    add_track_item_ref(doc, track_elem, &id, "TransitionItems")?;
    attach_transition_ref(&mut doc.root.children[clip.elem], "HeadTransition", &id)?;
    if let Some(n) = &neighbour {
        attach_transition_ref(&mut doc.root.children[n.elem], "TailTransition", &id)?;
    }
    let at = doc.index_of_id(&id).expect("added");
    graph_track(graph, seq, pos).transitions.push(at);
    Ok(())
}

pub(super) fn attach_transition_ref(item: &mut Element, tag: &str, id: &str) -> Result<()> {
    let core = item.find_mut("ClipTrackItem").ok_or_else(|| Error::invalid("clip has no ClipTrackItem"))?;
    let mut r = Element::new(tag);
    r.set("ObjectRef", id);
    core.append_child(r, None);
    Ok(())
}

// ------------------------------------------------------------------------ graphics

const SOURCE_TEXT_PAYLOAD: &str = include_str!("text_template.b64");

fn kf(v: &str) -> String {
    format!("-91445760000000000,{v},0,0,0,0,0,0")
}

fn point_kf(v: &str) -> String {
    format!("-91445760000000000,{v},0,0,0,0,0,0,5,4,0,0,0,0")
}

/// `Track.add_graphic`: a Type-tool text graphic on a video track; returns the placed clip.
#[allow(clippy::too_many_arguments)]
pub fn add_graphic(
    doc: &mut Document,
    graph: &mut model::Graph,
    seq: usize,
    pos: TrackPos,
    text: &str,
    start: i64,
    duration: i64,
    timebase: i64,
    frame_size: (i64, i64),
) -> Result<TrackItem> {
    const BOOL: &str = "cc12343e-f113-4d3b-ae05-b287db77d461";
    const POINT: &str = "ca81d347-309b-44d2-acc7-1c572efb973c";
    const SCALAR: &str = "fe47129e-6c94-4fc0-95d5-c056a517aaf3";
    const ANGLE: &str = "a4ff2d6e-7ac2-44f8-9d52-17d9ca50e542";
    const DURATION: &str = "10973491200000000";
    const BASE: i64 = 914456685542400;
    if text.is_empty() {
        return Err(Error::invalid("graphic text cannot be empty"));
    }
    if pos.0 {
        return Err(Error::invalid("graphics go on video tracks"));
    }
    if timebase == 0 {
        return Err(Error::invalid("sequence has no timebase to align a graphic to"));
    }
    let name = "Graphic";
    let span = duration - duration.rem_euclid(timebase);
    if span <= 0 {
        return Err(Error::invalid("a graphic needs at least one whole frame"));
    }
    let mut stream = top("VideoStream", "a36e4719-3ec6-4a0c-ab11-8b4aab377aa5", "22", None);
    for (k, v) in [
        ("FrameRate", timebase.to_string()),
        ("Duration", DURATION.into()),
        ("FrameRect", format!("0,0,{},{}", frame_size.0, frame_size.1)),
        ("CodecType", "1431194446".into()),
        ("IsStill", "true".into()),
        ("IsContinuousTime", "true".into()),
        (
            "OriginalColorSpace",
            "{\"baseColorProfile\":{\"colorProfileName\":\"BT.709 RGB Full\"},\"baseProfileType\":1}".into(),
        ),
        ("AlphaType", "1".into()),
        ("AlphaInfoIsUncertain", "true".into()),
    ] {
        stream.leaf_t(k, &v, "\n\t\t");
    }
    stream.leaf_t("FieldTypeIsUncertain", "true", "\n\t");
    let stream_copy = stream.clone();
    let stream_id = doc.add_object(stream)?;
    let media_uid = uuid4();
    let mut media = top("Media", "7a5c103e-f3ac-4391-b6b4-7cc3d2f9a7ff", "30", Some(&media_uid));
    media.sub_t("VideoStream", &[("ObjectRef", &stream_id)], "\n\t\t");
    {
        let hash = uuid4();
        let st = media.sub("ModificationState", &[("Encoding", "base64"), ("BinaryHash", &hash)]);
        st.text = Some("vYBfenJFCVc6EBkkAAAAQA==\n\t\t".into());
        st.tail = Some("\n\t\t".into());
    }
    media.leaf_t("FilePath", "1196574294", "\n\t\t");
    media.leaf_t("ImplementationID", "42008e7a-de6f-4270-96de-7e287abb9b4b", "\n\t\t");
    media.leaf_t("Title", name, "\n\t\t");
    media.leaf_t("Infinite", "true", "\n\t\t");
    media.leaf_t("ActualMediaFilePath", "1196574294", "\n\t");
    media.set("ObjectUID", &media_uid);
    doc.attach_object(media)?;
    let mut source = top("VideoMediaSource", "e64ddf74-8fac-4682-8aa8-0e0ca2248949", "2", None);
    {
        let src = source.sub("MediaSource", &[("Version", "4")]);
        src.text = Some("\n\t\t\t".into());
        src.tail = Some("\n\t\t".into());
        let c = src.sub("Content", &[("Version", "10")]);
        c.text = Some("\n\t\t\t".into());
        c.tail = Some("\n\t\t\t".into());
        src.sub_t("Media", &[("ObjectURef", &media_uid)], "\n\t\t");
    }
    source.leaf_t("OriginalDuration", DURATION, "\n\t");
    let source_id = doc.add_object(source)?;
    let graphic_clip = |inp: i64, out: i64, in_use: bool| {
        let mut e = top("VideoClip", "9308dbef-2440-4acb-9ab2-953b9a4e82ec", "11", None);
        let core = e.sub("Clip", &[("Version", "18")]);
        core.text = Some("\n\t\t\t".into());
        core.tail = Some("\n\t".into());
        let node = core.sub("Node", &[("Version", "1")]);
        node.text = Some("\n\t\t\t\t".into());
        node.tail = Some("\n\t\t\t".into());
        let props = node.sub("Properties", &[("Version", "1")]);
        props.text = Some("\n\t\t\t\t\t".into());
        props.tail = Some("\n\t\t\t".into());
        props.leaf_t("BE.Prefs.SyntheticMedia.DefaultIsDropFrame", "true", "\n\t\t\t\t");
        core.sub_t("Source", &[("ObjectRef", &source_id)], "\n\t\t\t");
        core.leaf_t("OutPoint", &out.to_string(), "\n\t\t\t");
        core.leaf_t("InPoint", &inp.to_string(), "\n\t\t\t");
        core.leaf_t("ClipID", &uuid4(), if in_use { "\n\t\t\t" } else { "\n\t\t" });
        if in_use {
            core.leaf_t("InUse", "false", "\n\t\t");
        }
        e
    };
    let template_id = doc.add_object(graphic_clip(0, span, true))?;
    let display = {
        let s = &graph.sequences[seq];
        model::View { doc, g: graph }.bag_int(s, "MZ.Sequence.VideoTimeDisplayFormat")?.unwrap_or(0)
    };
    let mut logging = top("ClipLoggingInfo", "77ab7fdd-dcdf-465d-9906-7a330ca1e738", "10", None);
    logging.leaf_t("CaptureMode", "2", "\n\t\t");
    logging.leaf_t("ClipName", name, "\n\t\t");
    logging.leaf_t("TimecodeFormat", &display.to_string(), "\n\t\t");
    logging.leaf_t("MediaFrameRate", &timebase.to_string(), "\n\t");
    let logging_id = doc.add_object(logging)?;
    let mut groups = top("ClipChannelGroupVectorSerializer", "a3127a8c-95d4-456e-a7f5-171b3f922426", "1", None);
    groups.text = Some("\n\t".into());
    let groups_id = doc.add_object(groups)?;
    let master_uid = uuid4();
    let mut master = top("MasterClip", "fb11c33a-b0a9-4465-aa94-b6d5db2628cf", "12", Some(&master_uid));
    master.sub_t("LoggingInfo", &[("ObjectRef", &logging_id)], "\n\t\t");
    {
        let clips = master.sub("Clips", &[("Version", "1")]);
        clips.text = Some("\n\t\t\t".into());
        clips.tail = Some("\n\t\t".into());
        clips.sub_t("Clip", &[("Index", "0"), ("ObjectRef", &template_id)], "\n\t\t");
    }
    master.sub_t("AudioClipChannelGroups", &[("ObjectRef", &groups_id)], "\n\t\t");
    master.leaf_t("Name", name, "\n\t\t");
    master.leaf_t("MasterClipChangeVersion", "0", "\n\t");
    master.set("ObjectUID", &master_uid);
    doc.attach_object(master)?;
    let clip_id = doc.add_object(graphic_clip(BASE, BASE + span, false))?;
    let subclip_id = doc.add_object(subclip_element(&clip_id, &master_uid, name))?;
    // Source Text.
    let template = base64::engine::general_purpose::STANDARD
        .decode(SOURCE_TEXT_PAYLOAD.split_whitespace().collect::<String>())
        .map_err(|_| Error::invalid("text template is damaged"))?;
    let payload = flatbuf::replace_payload_text(&template, text)?;
    let mut st = top("ArbVideoComponentParam", "313e54d4-6903-49ad-b0bf-8262cdd10f4e", "3", None);
    {
        let node = st.sub("Node", &[("Version", "1")]);
        node.text = Some("\n\t\t\t".into());
        node.tail = Some("\n\t\t".into());
        let props = node.sub("Properties", &[("Version", "1")]);
        props.text = Some("\n\t\t\t\t".into());
        props.tail = Some("\n\t\t".into());
        props.leaf_t("ECP.Graphics.Expanded", "true", "\n\t\t\t");
    }
    st.leaf_t("Name", "Source Text", "\n\t\t");
    st.leaf_t("ParameterControlType", "9", "\n\t\t");
    st.leaf_t("ParameterID", "1", "\n\t\t");
    st.leaf_t("StartKeyframePosition", "-91445760000000000", "\n\t\t");
    {
        let hash = uuid4();
        let v = st.sub("StartKeyframeValue", &[("Encoding", "base64"), ("BinaryHash", &hash)]);
        v.text = Some(format!("{}\n\t\t", base64::engine::general_purpose::STANDARD.encode(&payload)));
        v.tail = Some("\n\t".into());
    }
    let mut param_ids = vec![doc.add_object(st)?];
    let position = format!("{}:{}", super::params_write::fmt_g(0.5, 17), super::params_write::fmt_g(0.5, 17));
    type TextParam<'a> = (&'a str, Option<&'a str>, Option<&'a str>, String, Option<&'a str>, Option<&'a str>);
    let params: [TextParam; 21] = [
        (BOOL, Some("Transform"), Some("11"), kf("false"), None, Some("false")),
        (POINT, Some("Position"), None, point_kf(&position), None, None),
        (SCALAR, Some("Scale"), None, kf("100."), Some("0"), Some("4000")),
        (SCALAR, Some("Horizontal Scale"), None, kf("100."), Some("0"), Some("4000")),
        (BOOL, Some(" "), None, kf("true"), None, None),
        (SCALAR, Some("Rotation"), Some("3"), kf("0."), Some("-32768"), Some("32767")),
        (SCALAR, Some("Opacity"), None, kf("100."), Some("0"), Some("100")),
        (POINT, Some("Anchor Point"), None, point_kf("0:0"), None, None),
        (BOOL, None, Some("12"), kf("false"), None, Some("false")),
        (ANGLE, Some(" "), None, kf("0."), Some("0"), Some("32768")),
        (ANGLE, Some(" "), None, kf("0."), Some("0"), Some("32768")),
        (ANGLE, Some("start"), None, kf("-1."), Some("-100"), Some("1000000000")),
        (ANGLE, Some("end"), None, kf("-1."), Some("-100"), Some("1000000000")),
        (BOOL, Some(" "), None, kf("false"), None, None),
        (BOOL, Some(" "), None, kf("false"), None, None),
        (BOOL, Some(" "), None, kf("false"), None, None),
        (BOOL, Some(" "), None, kf("false"), None, None),
        (SCALAR, Some("Parent Width"), None, kf("0."), Some("0"), Some("20000")),
        (SCALAR, Some("Parent Height"), None, kf("0."), Some("0"), Some("20000")),
        (SCALAR, Some("Parent Rotation"), Some("3"), kf("0."), Some("-32768"), Some("32767")),
        (BOOL, Some(" "), None, kf("false"), None, None),
    ];
    for (i, (class_id, name, control, keyframe, lower, upper)) in params.iter().enumerate() {
        let (tag, version) =
            if *class_id == POINT { ("PointComponentParam", "4") } else { ("VideoComponentParam", "10") };
        let mut e = top(tag, class_id, version, None);
        if let Some(n) = name {
            e.leaf_t("Name", n, "\n\t\t");
        }
        if let Some(c) = control {
            e.leaf_t("ParameterControlType", c, "\n\t\t");
        }
        e.leaf_t("ParameterID", &(i + 2).to_string(), "\n\t\t");
        e.leaf_t("StartKeyframe", keyframe, "\n\t\t");
        if let Some(l) = lower {
            e.leaf_t("LowerBound", l, "\n\t\t");
        }
        if let Some(u) = upper {
            e.leaf_t("UpperBound", u, "\n\t\t");
        }
        if let Some(last) = e.children.last_mut() {
            last.tail = Some("\n\t".into());
        }
        param_ids.push(doc.add_object(e)?);
    }
    let mut component = top("VideoFilterComponent", "d10da199-beea-4dd1-b941-ed3a78766d50", "9", None);
    {
        let core = component.sub("Component", &[("Version", "7")]);
        core.text = Some("\n\t\t\t".into());
        core.tail = Some("\n\t\t".into());
        let ps = core.sub("Params", &[("Version", "1")]);
        ps.text = Some("\n\t\t\t\t".into());
        ps.tail = Some("\n\t\t\t".into());
        for (i, id) in param_ids.iter().enumerate() {
            ps.sub_t(
                "Param",
                &[("Index", &i.to_string()), ("ObjectRef", id)],
                if i + 1 < param_ids.len() { "\n\t\t\t\t" } else { "\n\t\t\t" },
            );
        }
        core.leaf_t("ID", "4", "\n\t\t\t");
        core.leaf_t("DisplayName", "Text", "\n\t\t\t");
        core.leaf_t("InstanceName", text, "\n\t\t");
    }
    {
        let hash = uuid4();
        let pd = component.sub("PremiereFilterPrivateData", &[("Encoding", "base64"), ("BinaryHash", &hash)]);
        pd.text = Some("AA==\n\t\t".into());
        pd.tail = Some("\n\t\t".into());
    }
    component.leaf_t("MatchName", "AE.ADBE Text", "\n\t\t");
    component.leaf_t("VideoFilterType", "2", "\n\t");
    let component_id = doc.add_object(component)?;
    let mut chain = top("VideoComponentChain", "0970e08a-f58f-4108-b29a-1a717b8e12e2", "3", None);
    for (k, v) in [
        ("DefaultMotion", "true"),
        ("DefaultOpacity", "true"),
        ("DefaultMotionComponentID", "1"),
        ("DefaultOpacityComponentID", "2"),
    ] {
        chain.leaf_t(k, v, "\n\t\t");
    }
    {
        let c = chain.sub("ComponentChain", &[("Version", "3")]);
        c.text = Some("\n\t\t\t".into());
        c.tail = Some("\n\t".into());
        let node = c.sub("Node", &[("Version", "1")]);
        node.text = Some("\n\t\t\t\t".into());
        node.tail = Some("\n\t\t\t".into());
        let props = node.sub("Properties", &[("Version", "1")]);
        props.text = Some("\n\t\t\t\t\t".into());
        props.tail = Some("\n\t\t\t".into());
        props.leaf_t("MZ.ComponentChain.ActiveComponentID", "2", "\n\t\t\t\t\t");
        props.leaf_t("MZ.ComponentChain.ActiveComponentParamIndex", "4294967295", "\n\t\t\t\t");
        let comps = c.sub("Components", &[("Version", "1")]);
        comps.text = Some("\n\t\t\t\t".into());
        comps.tail = Some("\n\t\t".into());
        comps.sub_t("Component", &[("Index", "0"), ("ObjectRef", &component_id)], "\n\t\t\t");
    }
    let chain_id = doc.add_object(chain)?;
    let mut item = video_track_item(&chain_id, &subclip_id, span, Some(&stream_copy));
    place_on_timeline(&mut item, start);
    let item_id = doc.add_object(item)?;
    let track = graph_track(graph, seq, pos).elem;
    add_track_item_ref(doc, track, &item_id, "ClipItems")?;
    let component_at = doc.index_of_id(&component_id).expect("added");
    let placed = TrackItem {
        elem: doc.index_of_id(&item_id).expect("added"),
        subclip: doc.index_of_id(&subclip_id).expect("added"),
        clip: doc.index_of_id(&clip_id).expect("added"),
        components: vec![model::Component {
            elem: component_at,
            params: param_ids.iter().map(|id| doc.index_of_id(id).expect("added")).collect(),
            subs: vec![],
        }],
    };
    graph_track(graph, seq, pos).clips.push(placed.clone());
    Ok(placed)
}

/// `Sequence._link` is in `save`; `add_linked_clip` places both halves and links them there.
pub fn movie_has_audio(doc: &Document, imported: &Imported) -> bool {
    imported.clips.iter().any(|&c| doc.root.children[c].tag == "AudioClip")
}

#[cfg(test)]
mod tests {
    use super::relative_path;

    #[test]
    fn a_media_file_is_named_from_the_folder_as_the_system_writes_it() {
        for (file, dir, want) in [
            (r"C:\Show\Media\a.mov", r"C:\Show\Edit", r"..\Media\a.mov"),
            (r"c:\show\media\a.mov", r"C:\Show\Edit\Old", r"..\..\media\a.mov"),
            (r"E:\Card\a.mov", r"C:\Show", r"E:\Card\a.mov"),
            (r"\\nas\film\a.mov", r"C:\Show", r"\\nas\film\a.mov"),
            (r"\\nas\film\a.mov", r"\\nas\film\edit", r"..\a.mov"),
            (r"\\nas\film\a.mov", r"\\nas\edit\one", r"\\nas\film\a.mov"),
            ("/show/media/a.mov", "/show/edit", "../media/a.mov"),
            ("/show/a\\b.mov", "/show", "a\\b.mov"),
            ("/a.mov", "/", "a.mov"),
        ] {
            assert_eq!(relative_path(file, dir), want, "{file} from {dir}");
        }
    }
}
