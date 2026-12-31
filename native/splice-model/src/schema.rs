//! The typed project: every field the reference application reads or writes, with its meaning
//! and units, and exact [`Time`] in place of float seconds.
//!
//! # The versioned format
//!
//! `serde` (de)serializes these types as Splice's native project format, version
//! [`SCHEMA_VERSION`]: JSON with camelCase keys like the reference's, a `schemaVersion` field, and
//! every time written as exact rational seconds in a string (`"1001/24000"`, `"8"`). Frame rates
//! are rationals too (`"30000/1001"`).
//!
//! # Unknown fields
//!
//! Every struct has an `extra` map, flattened into the JSON. Fields this crate does not know (a
//! newer build's additions) land there and are written back unchanged, so a project saved by a
//! newer reference build is not silently damaged. Importing a reference project also leaves a
//! known field in `extra`, unchanged, when its value is not the type the field expects (a `null`
//! where the reference never writes one, a hand-edited string where a number belongs): the typed
//! field is then `None` and the original value round-trips.
//!
//! # Times
//!
//! Timeline positions (clip `start` and `duration`, marks, markers) are on the sequence's frame
//! grid; sound clips may sit between frames on the 48 kHz sample grid, as the reference allows
//! for synced sound. Source positions (`in`, subclip and multicam ranges, media durations,
//! keyframe times, transition and fade lengths) are exact ticks. See [`crate::migrate`].

use crate::ids::{ClipId, LinkGroupId, MarkerId, MediaId};
use std::collections::BTreeMap;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use serde_with::skip_serializing_none;

use crate::time::{FrameRate, Time};

/// The current version of the native format.
pub const SCHEMA_VERSION: u32 = 2;

/// Unknown fields, kept and written back unchanged.
pub type Extra = Map<String, Value>;

macro_rules! string_enum {
    ($(#[$doc:meta])* $name:ident { $($(#[$vdoc:meta])* $variant:ident = $text:literal,)* }) => {
        $(#[$doc])*
        #[derive(Debug, Clone, PartialEq, Eq, Hash)]
        pub enum $name {
            $($(#[$vdoc])* $variant,)*
            /// A value this crate does not know, kept as written.
            Other(String),
        }
        impl $name {
            /// The JSON text.
            pub fn as_str(&self) -> &str {
                match self { $($name::$variant => $text,)* $name::Other(s) => s }
            }
            /// From JSON text.
            pub fn parse(text: &str) -> $name {
                match text { $($text => $name::$variant,)* other => $name::Other(other.to_owned()) }
            }
        }
        impl Serialize for $name {
            fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> { s.serialize_str(self.as_str()) }
        }
        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<$name, D::Error> {
                Ok($name::parse(&String::deserialize(d)?))
            }
        }
    };
}

string_enum! {
    /// What a timeline item is (`type`).
    ClipKind { /// Picture from a video source (with its embedded sound, unless separated).
        Video = "video", /// Sound.
        Audio = "audio", /// A generated title, with no media.
        Title = "title", }
}
string_enum! {
    /// What a media item is (`type`).
    MediaKind { /// A source with picture (and maybe sound), a still, a nest or a multicam clip.
        Video = "video", /// A sound file.
        Audio = "audio", }
}
string_enum! {
    /// The transition a clip starts with (`transition`). It joins the clip to the one before it
    /// on the same track.
    Transition { /// A cut.
        None = "none", /// A cross dissolve.
        Dissolve = "dissolve", /// A wipe.
        Wipe = "wipe", /// A dip to and from black (a fade when nothing precedes the clip).
        Fade = "fade", /// A Premiere transition this editor plays as a dissolve but cannot edit.
        Native = "native", }
}
string_enum! {
    /// The sound transition of a clip's audio (`audioTransition`).
    AudioTransition { /// Follow the picture transition.
        Auto = "auto", /// A hard cut.
        Cut = "cut", /// A crossfade.
        Crossfade = "crossfade", /// A dip through silence.
        Dip = "dip", }
}
string_enum! {
    /// How a sound clip's channels map to the output (`channelMap`).
    ChannelMap { /// As recorded.
        Stereo = "stereo", /// The left channel on both sides.
        Left = "left", /// The right channel on both sides.
        Right = "right", /// Both channels summed.
        Mono = "mono", /// Left and right swapped.
        Swap = "swap", }
}
string_enum! {
    /// Which angle a multicam clip's sound comes from (`audioMode`).
    AudioMode { /// Angle 1 always.
        Camera1 = "camera1", /// The angle on screen.
        Follow = "follow", /// Every angle mixed.
        All = "all", /// The fixed `audioAngle`.
        Fixed = "fixed", }
}

/// A Splice project: one sequence with its media pool. Nested sequences are projects inside
/// [`Media::nested_project`].
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Project {
    /// Format version ([`SCHEMA_VERSION`]); reference projects have none and import as version 1.
    #[serde(default = "schema_version")]
    pub schema_version: u32,
    /// The sequence name.
    pub name: String,
    /// Frame width in pixels.
    pub width: u32,
    /// Frame height in pixels.
    pub height: u32,
    /// The exact sequence rate.
    pub frame_rate: FrameRate,
    /// Frames from 00:00:00:00 to the first frame (`startTimecode`), at the sequence rate.
    pub start_timecode: Option<i64>,
    /// Drop-frame labels (`dropFrame`; only meaningful at 29.97 and 59.94, where absent means true).
    pub drop_frame: Option<bool>,
    /// Tracks shown in the timeline (`trackCounts`), 1-64 of each kind.
    pub track_counts: Option<TrackCounts>,
    /// Lock, sync lock and visibility per track (`trackState`), keyed `video:N`, `audio:-N`
    /// (older projects also `title:N`, merged into `video:N` when opened).
    pub track_state: Option<BTreeMap<String, TrackState>>,
    /// Audio mixer settings per track number (`trackMix`), keyed by the signed track number.
    pub track_mix: Option<BTreeMap<String, TrackMix>>,
    /// Master bus EQ and compressor (`masterFx`).
    pub master_fx: Option<AudioFx>,
    /// Timeline In/Out marks (`marks`).
    pub marks: Option<Marks>,
    /// Sequence markers (`markers`).
    pub markers: Option<Vec<Marker>>,
    /// Captions (`captions`).
    pub captions: Option<Vec<Caption>>,
    /// Bin paths, `/`-separated (`bins`); media name theirs in [`Media::bin`].
    pub bins: Option<Vec<String>>,
    /// Names of the other sequences in the Premiere project this came from (`premiereSequences`).
    pub premiere_sequences: Option<Vec<String>>,
    /// Notes about what an import could not carry over (`compatibilityWarnings`).
    pub compatibility_warnings: Option<Vec<String>>,
    /// The media pool (`media`).
    pub media: Vec<Arc<Media>>,
    /// Every timeline item (`clips`), in the order the reference keeps them.
    pub clips: crate::clips::Clips,
    /// The timeline's end (`duration`): the latest clip end. Derived; written for the reference.
    pub duration: Option<Time>,
    /// Unknown fields.
    #[serde(flatten)]
    pub extra: Extra,
}

fn schema_version() -> u32 {
    SCHEMA_VERSION
}

/// How many tracks of each kind the timeline shows.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrackCounts {
    /// Video tracks, 1-64.
    pub video: u32,
    /// Audio tracks, 1-64.
    pub audio: u32,
    /// Unknown fields.
    #[serde(flatten)]
    pub extra: Extra,
}

/// A track's controls.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackState {
    /// No edit may change a clip on a locked track.
    pub locked: Option<bool>,
    /// Ripple and insert edits move this track's clips too (absent means on).
    pub sync_locked: Option<bool>,
    /// A hidden picture track contributes no picture (audio tracks are muted, never hidden).
    pub hidden: Option<bool>,
    /// Unknown fields.
    #[serde(flatten)]
    pub extra: Extra,
}

/// One output stage of a nested sequence's mixer.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OutputStage {
    /// Gain in percent, 0-200.
    pub gain: f64,
    /// Pan, -100 (left) to 100 (right).
    pub pan: f64,
    /// Unknown fields.
    #[serde(flatten)]
    pub extra: Extra,
}

/// One automation point of a track's volume or pan.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AutomationPoint {
    /// Timeline time.
    pub time: Time,
    /// Volume in percent (0-200) or pan (-100 to 100).
    pub value: f64,
    /// Eased (smoothstep) into the next point rather than linear.
    pub ease: Option<bool>,
    /// Written by ducking, which replaces its own points when it is done again and no others.
    pub duck: Option<bool>,
    /// Unknown fields.
    #[serde(flatten)]
    pub extra: Extra,
}

/// A track's volume and pan automation.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct TrackAutomation {
    /// Volume points, at most 2,000, one per time.
    pub volume: Option<Vec<AutomationPoint>>,
    /// Pan points, at most 2,000, one per time.
    pub pan: Option<Vec<AutomationPoint>>,
    /// Unknown fields.
    #[serde(flatten)]
    pub extra: Extra,
}

/// An audio track's mixer settings.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackMix {
    /// Fader gain in percent, 0-200 (absent: 100).
    pub gain: Option<f64>,
    /// Pan, -100 to 100 (absent: 0).
    pub pan: Option<f64>,
    /// Muted.
    pub mute: Option<bool>,
    /// Soloed.
    pub solo: Option<bool>,
    /// A nested sequence's own mixer stages, applied after this track's (at most 64).
    pub output_stages: Option<Vec<OutputStage>>,
    /// Track insert effects.
    pub fx: Option<AudioFx>,
    /// Volume and pan automation.
    pub keyframes: Option<TrackAutomation>,
    /// Surround routing: `front`, `center`, `lfe` or `surround`.
    pub route: Option<String>,
    /// `stereo` or `mono`.
    pub channels: Option<String>,
    /// Stem name for stem exports, up to 32 characters.
    pub stem: Option<String>,
    /// Unknown fields.
    #[serde(flatten)]
    pub extra: Extra,
}

/// Timeline In/Out marks: `[in, out)`, on frame boundaries. Out is the end of the last
/// included frame.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Marks {
    /// Start of the first included frame.
    #[serde(rename = "in")]
    pub mark_in: Option<Time>,
    /// End of the last included frame.
    #[serde(rename = "out")]
    pub mark_out: Option<Time>,
    /// Unknown fields.
    #[serde(flatten)]
    pub extra: Extra,
}

/// Marker colours, as in Premiere and OTIO (`Editor.MARKER_COLORS`); another name, from an older
/// or imported project, shows as the first.
pub const MARKER_COLORS: [&str; 8] = ["green", "red", "purple", "orange", "yellow", "white", "blue", "cyan"];

/// A marker: on the sequence (`Project::markers`, at a timeline time) or on a clip
/// (`Clip::markers`, at a time in the clip's source, so it stays on its frame when the clip is
/// trimmed or moved).
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Marker {
    /// Identifier, up to 128 characters.
    pub id: Option<MarkerId>,
    /// Name, up to 500 characters.
    pub name: String,
    /// Where it is: a timeline time on the frame grid (sequence markers) or a source time (clip
    /// markers), within 24 hours.
    pub time: Time,
    /// A colour name ([`MARKER_COLORS`]), up to 32 characters.
    pub color: Option<String>,
    /// A note, up to 4,000 characters.
    pub note: Option<String>,
    /// A range marker's length (0 or absent: a point), within 24 hours.
    pub duration: Option<Time>,
    /// Unknown fields.
    #[serde(flatten)]
    pub extra: Extra,
}

/// A caption cue.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Caption {
    /// Identifier.
    pub id: Option<String>,
    /// Text.
    pub text: String,
    /// Timeline start (SRT cues are on a millisecond grid, not the frame grid).
    pub start: Time,
    /// Length.
    pub duration: Time,
    /// Unknown fields.
    #[serde(flatten)]
    pub extra: Extra,
}

/// A retiming clock (`transitionClock`, `pictureDip`, `fadeClock`): a transition or fade that
/// keeps its own timing when the clip around it is cut or trimmed.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Clock {
    /// Seconds into the effect at the clip's first frame (in effect time).
    pub origin: Time,
    /// Effect seconds per timeline second (non-zero, at most 16 either way; 1 for transitions).
    pub rate: f64,
    /// The effect's whole length, in effect time.
    pub duration: Time,
    /// Unknown fields.
    #[serde(flatten)]
    pub extra: Extra,
}

/// One keyframe of an animated property.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Keyframe {
    /// Clip-local time (0 is the clip's first frame; grade keys may lie outside the clip).
    pub time: Time,
    /// The value, in the property's units (percent, degrees, stops).
    pub value: f64,
    /// Interpolation to the next key: `linear`, `hold`, `easeIn`, `easeOut`, `easeInOut`, `bezier`.
    pub interp: Option<String>,
    /// Bezier handle into this key: `[x 0-1, y -2-3]`.
    pub in_handle: Option<[f64; 2]>,
    /// Bezier handle out of this key.
    pub out_handle: Option<[f64; 2]>,
    /// Older smoothstep easing to the next key.
    pub ease: Option<bool>,
    /// Unknown fields.
    #[serde(flatten)]
    pub extra: Extra,
}

/// A clip's keyframes, by property: `opacity`, `x`, `y`, `scale`, `rotation`, `volume`, `pan`,
/// `speed` (a speed ramp, percent), grade controls (`exposure`, `brightness`, ...), `crop.*`,
/// `mask.N.*`, `secondary.N.*` ([`crate::secondary`]), `finish.*` ([`crate::finish`]). In the file's order: the reference keeps an object's key order, and so does this.
pub type Keyframes = indexmap::IndexMap<String, Vec<Keyframe>>;

/// Picture position and size (percent of the frame; degrees).
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Transform {
    /// Scale, 10-400 percent of the fitted size.
    pub scale: Option<f64>,
    /// Horizontal offset, -100 to 100 percent of the width.
    pub x: Option<f64>,
    /// Vertical offset, -100 to 100 percent of the height.
    pub y: Option<f64>,
    /// Rotation, -180 to 180 degrees.
    pub rotation: Option<f64>,
    /// Unknown fields.
    #[serde(flatten)]
    pub extra: Extra,
}

/// A clip's colour: the legacy controls, the primary grade and a creative LUT.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClipColor {
    /// Brightness, percent (100 neutral).
    pub brightness: Option<f64>,
    /// Contrast, percent (100 neutral).
    pub contrast: Option<f64>,
    /// Saturation, percent (100 neutral).
    pub saturation: Option<f64>,
    /// Exposure in stops, -4 to 4.
    pub exposure: Option<f64>,
    /// White balance temperature, -100 to 100.
    pub temperature: Option<f64>,
    /// White balance tint, -100 to 100.
    pub tint: Option<f64>,
    /// The bright part of the picture darker or lighter, -100 to 100 ([`crate::grade`]).
    pub highlights: Option<f64>,
    /// The dark part darker or lighter, -100 to 100.
    pub shadows: Option<f64>,
    /// The end next to white, -100 to 100.
    pub whites: Option<f64>,
    /// The end next to black, -100 to 100.
    pub blacks: Option<f64>,
    /// Saturation that goes to weak colours first and spares skin, -100 to 100.
    pub vibrance: Option<f64>,
    /// The primary grade (wheels, curves, hue vs saturation).
    pub grade: Option<Grade>,
    /// A creative LUT.
    pub lut: Option<Arc<Lut>>,
    /// The LUT's mix, 0-100 percent (absent: 100).
    pub lut_intensity: Option<f64>,
    /// Corrections of a selected part of the picture, in order, between the grade and the LUT.
    pub secondaries: Option<Vec<crate::secondary::Secondary>>,
    /// Unknown fields (HDR controls, LUT names).
    #[serde(flatten)]
    pub extra: Extra,
}

/// The primary grade (`color-grade.js`).
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Grade {
    /// Lift wheel `[r, g, b, master]`, -1 to 1.
    pub lift: Option<[f64; 4]>,
    /// Gamma wheel, -1 to 1.
    pub gamma: Option<[f64; 4]>,
    /// Gain wheel, 0 to 4.
    pub gain: Option<[f64; 4]>,
    /// Offset wheel, -1 to 1.
    pub offset: Option<[f64; 4]>,
    /// Contrast pivot, 0.05-0.95.
    pub pivot: Option<f64>,
    /// Grade bypassed.
    pub bypass: Option<bool>,
    /// Curves (`master`, `red`, `green`, `blue`): up to 16 `[x, y]` points in 0-1, increasing x.
    pub curves: Option<indexmap::IndexMap<String, Vec<[f64; 2]>>>,
    /// Hue vs saturation: up to 16 `[hue 0-1, saturation 0-2]` points.
    pub hue_sat: Option<Vec<[f64; 2]>>,
    /// Hue vs hue: up to 16 `[hue 0-1, degrees -180 to 180]` points ([`crate::grade::CURVES`]).
    pub hue_hue: Option<Vec<[f64; 2]>>,
    /// Hue vs brightness: `[hue 0-1, factor 0-2]`.
    pub hue_brightness: Option<Vec<[f64; 2]>>,
    /// Brightness vs saturation: `[brightness 0-1, factor 0-2]`.
    pub brightness_sat: Option<Vec<[f64; 2]>>,
    /// Saturation vs saturation: `[saturation 0-1, factor 0-2]`.
    pub sat_sat: Option<Vec<[f64; 2]>>,
    /// Unknown fields.
    #[serde(flatten)]
    pub extra: Extra,
}

/// A 1D curve inside a LUT file.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LutCurve {
    /// Entries per channel, 2-65,536.
    pub size: u32,
    /// `size × 3` samples, -4 to 4.
    pub data: Vec<f64>,
    /// Unknown fields.
    #[serde(flatten)]
    pub extra: Extra,
}

/// A 3D LUT (`lut.js`): a `size³` lattice of RGB samples.
#[skip_serializing_none]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Lut {
    /// Points per axis, 2-65.
    pub size: u32,
    /// `size³ × 3` samples, -4 to 4, red fastest.
    pub data: Vec<f64>,
    /// Input domain minimum per channel (absent: 0).
    pub domain_min: Option<[f64; 3]>,
    /// Input domain maximum per channel (absent: 1).
    pub domain_max: Option<[f64; 3]>,
    /// The file's full 1D curve, when it was a 1D LUT.
    pub curve: Option<LutCurve>,
    /// Unknown fields (title, file name).
    #[serde(flatten)]
    pub extra: Extra,
}

impl PartialEq for Lut {
    /// A LUT held by many clips or media items (one allocation) is not compared with itself.
    fn eq(&self, o: &Lut) -> bool {
        std::ptr::eq(self, o)
            || (self.size, &self.domain_min, &self.domain_max, &self.extra)
                == (o.size, &o.domain_min, &o.domain_max, &o.extra)
                && self.data == o.data
                && self.curve == o.curve
    }
}

/// Crop, percent of each edge.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Crop {
    /// Left edge, 0-100.
    pub left: Option<f64>,
    /// Right edge, 0-100.
    pub right: Option<f64>,
    /// Top edge, 0-100.
    pub top: Option<f64>,
    /// Bottom edge, 0-100.
    pub bottom: Option<f64>,
    /// Edge softness, 0-100.
    pub feather: Option<f64>,
    /// Switched on (absent: on).
    pub enabled: Option<bool>,
    /// Unknown fields.
    #[serde(flatten)]
    pub extra: Extra,
}

/// A mask in percent of the frame (rectangle, ellipse or polygon), or one made from the picture
/// ([`crate::maps`]: depth, subject).
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Mask {
    /// `rectangle`, `ellipse`, `polygon`, `depth` or `subject`.
    pub shape: String,
    /// Centre x, -100 to 200.
    pub x: Option<f64>,
    /// Centre y, -100 to 200.
    pub y: Option<f64>,
    /// Width, 0-400.
    pub width: Option<f64>,
    /// Height, 0-400.
    pub height: Option<f64>,
    /// Rotation, degrees, -360 to 360.
    pub rotation: Option<f64>,
    /// Feather, 0-100.
    pub feather: Option<f64>,
    /// Expansion, -100 to 100.
    pub expansion: Option<f64>,
    /// Opacity, 0-100.
    pub opacity: Option<f64>,
    /// Inverted.
    pub invert: Option<bool>,
    /// Switched on.
    pub enabled: Option<bool>,
    /// Polygon corners, 3-16 `[x, y]` in -200 to 200 (percent of the mask's box).
    pub points: Option<Vec<[f64; 2]>>,
    /// What it follows in the picture ([`crate::track`]).
    pub track: Option<crate::track::Track>,
    /// What a `depth` or `subject` mask was worked out as ([`crate::maps`]).
    pub map: Option<crate::maps::MapRef>,
    /// `depth`: where it begins, 0-100 (percent of the depth, 0: the nearest).
    pub near: Option<f64>,
    /// `depth`: where it ends, 0-100.
    pub far: Option<f64>,
    /// `depth`: how far beyond either end it fades out, 0-100.
    pub softness: Option<f64>,
    /// `subject`: where the user clicked on it, at most [`crate::maps::MAX_CLICKS`].
    pub clicks: Option<Vec<crate::maps::Click>>,
    /// Another clip's track it goes along with ([`crate::follow`]); then it has none itself.
    pub follow: Option<crate::follow::Follow>,
    /// Unknown fields.
    #[serde(flatten)]
    pub extra: Extra,
}

/// A chroma key.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct ChromaKey {
    /// Key colour, `#rrggbb`.
    pub color: Option<String>,
    /// Similarity, 0-100.
    pub similarity: Option<f64>,
    /// Smoothness, 0-100.
    pub smoothness: Option<f64>,
    /// Spill suppression, 0-100.
    pub spill: Option<f64>,
    /// Choke, 0-100.
    pub choke: Option<f64>,
    /// Feather, 0-100.
    pub feather: Option<f64>,
    /// Inverted.
    pub invert: Option<bool>,
    /// Switched on.
    pub enabled: Option<bool>,
    /// Unknown fields.
    #[serde(flatten)]
    pub extra: Extra,
}

/// Stabilization settings.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Stabilize {
    /// Smoothing, 1-120 frames.
    pub smoothing: Option<f64>,
    /// Largest correction in pixels, -1 (no limit) to 500.
    pub max_shift: Option<f64>,
    /// Zoom, percent, -50 to 100.
    pub zoom: Option<f64>,
    /// Automatic zoom mode, 0-2.
    pub auto_zoom: Option<i64>,
    /// Lock the camera completely.
    pub tripod: Option<bool>,
    /// Switched on.
    pub enabled: Option<bool>,
    /// Analysis cache key (32 hex digits).
    pub analysis: Option<String>,
    /// The source range `[start, end)` the analysis covers, in source seconds.
    pub source: Option<[f64; 2]>,
    /// Unknown fields.
    #[serde(flatten)]
    pub extra: Extra,
}

/// A clip's effects (`effects.js`).
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Effects {
    /// Crop.
    pub crop: Option<Crop>,
    /// Up to 8 masks.
    pub masks: Option<Vec<Mask>>,
    /// Chroma key.
    pub key: Option<ChromaKey>,
    /// Blend mode (`normal`, `multiply`, `screen`, ...).
    pub blend: Option<String>,
    /// Stabilization.
    pub stabilize: Option<Stabilize>,
    /// Sound of a speed ramp: `pitch`, `varispeed` or `mute`.
    pub speed_audio: Option<String>,
    /// Every effect bypassed.
    pub bypass: Option<bool>,
    /// Unknown fields (the reference refuses unknown effects; kept for newer builds).
    #[serde(flatten)]
    pub extra: Extra,
}

/// Camera RAW decode settings.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RawSettings {
    /// `camera` (the file's metadata) or `clip` (these settings).
    pub decode_using: Option<String>,
    /// ISO, 50-102,400.
    pub iso: Option<f64>,
    /// Exposure, stops, -4 to 4.
    pub exposure: Option<f64>,
    /// White balance, kelvin, 2,000-15,000.
    pub kelvin: Option<f64>,
    /// Tint, -100 to 100.
    pub tint: Option<f64>,
    /// Output colour space.
    pub color_space: Option<String>,
    /// Output gamma.
    pub gamma: Option<String>,
    /// Highlight recovery.
    pub highlight_recovery: Option<bool>,
    /// Debayer quality: `full`, `half`, `quarter`, `eighth`.
    pub debayer: Option<String>,
    /// Older name for `debayer`.
    pub debayer_quality: Option<String>,
    /// Unknown fields.
    #[serde(flatten)]
    pub extra: Extra,
}

/// One EQ band.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EqBand {
    /// `highpass`, `lowpass`, `lowshelf`, `highshelf` or `peak`.
    #[serde(rename = "type")]
    pub kind: String,
    /// Frequency, Hz, 20-20,000.
    pub freq: f64,
    /// Q, 0.1-18.
    pub q: Option<f64>,
    /// Gain, dB, -24 to 24.
    pub gain: Option<f64>,
    /// Switched on.
    pub enabled: Option<bool>,
    /// Unknown fields.
    #[serde(flatten)]
    pub extra: Extra,
}

/// A parametric EQ.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Equalizer {
    /// Up to 8 bands.
    pub bands: Vec<EqBand>,
    /// Switched on.
    pub enabled: Option<bool>,
    /// Unknown fields.
    #[serde(flatten)]
    pub extra: Extra,
}

/// A dynamics stage (compressor, gate or de-noise): its settings by name, in the units of
/// `audio-dsp.js` BOUNDS (dB, ratio, milliseconds).
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Dynamics {
    /// Switched on.
    pub enabled: Option<bool>,
    /// Settings: compressor `threshold ratio attack release knee makeup`; gate `threshold ratio
    /// attack release range`; de-noise `amount floor`; the native stages' are named at [`AudioFx`].
    #[serde(flatten)]
    pub settings: Map<String, Value>,
}

/// Audio effects on a clip, a track or the master bus.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct AudioFx {
    /// Boost in dB, 0 to 36, before the other effects (not on the master bus). The volume stops
    /// at 200 % (+6 dB) in every format Splice exchanges; a quiet recording is lifted here.
    pub boost: Option<f64>,
    /// EQ.
    pub eq: Option<Equalizer>,
    /// Compressor.
    pub comp: Option<Dynamics>,
    /// Gate (not on the master bus).
    pub gate: Option<Dynamics>,
    /// De-noise (not on the master bus).
    pub denoise: Option<Dynamics>,
    /// Hum removal (native, not on the master bus): `frequency` 50 or 60 Hz, `strength` 0 to 60 dB,
    /// `harmonics` 1 to 20.
    pub hum: Option<Dynamics>,
    /// Pitch (native, not on the master bus): `semitones` -12 to 12, the length kept.
    pub pitch: Option<Dynamics>,
    /// De-esser (native, not on the master bus): `frequency` 2000 to 12000 Hz, `threshold` -60 to
    /// 0 dBFS, `amount` 0 to 24 dB.
    pub deess: Option<Dynamics>,
    /// Echo (native, not on the master bus): `time` 20 to 2000 ms, `feedback` 0 to 90 %, `amount`
    /// 0 to 100 %.
    pub echo: Option<Dynamics>,
    /// Reverb (native, not on the master bus): `amount`, `size`, `damping` 0 to 100 %, `predelay`
    /// 0 to 200 ms.
    pub reverb: Option<Dynamics>,
    /// Limiter (native, also on the master bus): `ceiling` -24 to 0 dBTP, `release` 1 to 2000 ms.
    pub limiter: Option<Dynamics>,
    /// Unknown fields.
    #[serde(flatten)]
    pub extra: Extra,
}

/// A timeline item: a picture clip, a sound clip or a title.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Clip {
    /// Unique id in the sequence.
    pub id: ClipId,
    /// The media item it plays (`None` for titles, which the reference writes as `null`).
    pub media_id: Option<MediaId>,
    /// Picture, sound or title (`type`).
    #[serde(rename = "type")]
    pub kind: ClipKind,
    /// Track: video and title tracks V1-V64 (titles share video track N's lane), audio A1-A64.
    pub track: TrackRef,
    /// Timeline position of the first frame.
    pub start: Time,
    /// Timeline length.
    pub duration: Time,
    /// Source time of the first frame (`in`): of the media, the subclip's parent or the angle.
    #[serde(rename = "in")]
    pub source_in: Time,
    /// Title text (titles), or a label.
    pub title: Option<String>,
    /// Title styling (font, size, colour, position), passed through.
    pub title_style: Option<Value>,
    /// Colour controls, grade and LUT.
    pub color: Option<ClipColor>,
    /// Volume in percent, 0-200 (absent: 100).
    pub volume: Option<f64>,
    /// Pan, -100 to 100.
    pub pan: Option<f64>,
    /// Opacity in percent, 0-100.
    pub opacity: Option<f64>,
    /// Position, scale and rotation.
    pub transform: Option<Transform>,
    /// The transition from the clip before (`transition`).
    pub transition: Option<Transition>,
    /// Transition length (absent: 0.5 s), at least one frame.
    pub transition_duration: Option<Time>,
    /// How much of the transition lies before this clip's start (absent: none, the
    /// transition starts at the cut).
    pub transition_before: Option<Time>,
    /// Premiere's transition identifier.
    pub transition_match_name: Option<String>,
    /// Which way it goes, how soft and in what colour ([`crate::transition`]).
    pub transition_style: Option<crate::transition::TransitionStyle>,
    /// A retimed transition's clock.
    pub transition_clock: Option<Clock>,
    /// A picture dip's clock.
    pub picture_dip: Option<Clock>,
    /// A retimed fade's clock.
    pub fade_clock: Option<Clock>,
    /// Sound fade-in length.
    pub fade_in: Option<Time>,
    /// Sound fade-out length.
    pub fade_out: Option<Time>,
    /// Sound transition override.
    pub audio_transition: Option<AudioTransition>,
    /// Clips with the same group move and trim together (picture and its sound).
    pub link_group: Option<LinkGroupId>,
    /// `false` keeps the clip but plays nothing (absent or true: enabled).
    pub enabled: Option<bool>,
    /// `false` mutes a picture clip's own camera sound (absent: plays it when the source has sound).
    pub embedded_audio: Option<bool>,
    /// Constant speed, 0.1-16 (absent: 1). For a ramp, its average.
    pub speed: Option<f64>,
    /// Plays backwards.
    pub reverse: Option<bool>,
    /// The multicam angle on screen, 0-8.
    pub multicam_angle: Option<u8>,
    /// The multicam angle heard, 0-8 (overrides the multicam's audio mode).
    pub multicam_audio_angle: Option<u8>,
    /// A colour label name (`blue`, `green`, ...).
    pub color_label: Option<String>,
    /// Clip markers, at source times (at most 1,000).
    pub markers: Option<Vec<Marker>>,
    /// Animated properties.
    pub keyframes: Option<Keyframes>,
    /// Crop, masks, key, blend, stabilization.
    pub effects: Option<Effects>,
    /// Blur, sharpening and film grain ([`crate::finish`]).
    pub finish: Option<crate::finish::Finish>,
    /// Noise reduction ([`crate::denoise`]).
    pub denoise: Option<crate::denoise::Denoise>,
    /// How its camera moved ([`crate::camera`]).
    pub camera: Option<std::sync::Arc<crate::camera::Camera>>,
    /// Where it is in the scene of another clip's camera.
    pub placed: Option<crate::camera::Placed>,
    /// Its corners, each moved on its own ([`crate::pin`]).
    pub corner_pin: Option<crate::pin::Pin>,
    /// Another clip's track it goes along with ([`crate::follow`]).
    pub follow: Option<crate::follow::Follow>,
    /// Camera RAW decode settings.
    pub raw_settings: Option<RawSettings>,
    /// Clip audio effects.
    pub audio_fx: Option<AudioFx>,
    /// Its sound taken apart, and the parts' levels ([`crate::separate`]).
    pub separate: Option<crate::separate::Separate>,
    /// Channel mapping.
    pub channel_map: Option<ChannelMap>,
    /// Which audio stream of the source plays (an index, or `null` for the default).
    pub audio_stream: Option<Value>,
    /// The nested sequence id this clip was made from.
    pub nested_sequence: Option<Value>,
    /// Premiere track index this came from (interchange bookkeeping).
    pub premiere_track: Option<Value>,
    /// Premiere clip index this came from (interchange bookkeeping).
    pub premiere_index: Option<Value>,
    /// A Premiere time-remap curve this editor cannot edit.
    pub native_time_remap: Option<Value>,
    /// Unknown fields.
    #[serde(flatten)]
    pub extra: Extra,
}

/// One camera of a multicam clip.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Angle {
    /// The angle's media.
    pub media_id: MediaId,
    /// Where the angle starts in the multicam clip's time.
    pub offset: Option<Time>,
    /// The angle's first source time (`in`).
    #[serde(rename = "in")]
    pub source_in: Option<Time>,
    /// The angle's length (absent: its media's).
    pub duration: Option<Time>,
    /// Unknown fields (the angle's name).
    #[serde(flatten)]
    pub extra: Extra,
}

/// A multicam clip: synchronized angles cut by switching.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Multicam {
    /// 1-9 angles.
    pub angles: Vec<Angle>,
    /// Where the sound comes from.
    pub audio_mode: Option<AudioMode>,
    /// The angle heard when `audio_mode` is `fixed`.
    pub audio_angle: Option<u8>,
    /// Unknown fields (sync method).
    #[serde(flatten)]
    pub extra: Extra,
}

/// A source's In/Out marks for new edits (source seconds).
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct SourceMarks {
    /// Source In.
    #[serde(rename = "in")]
    pub mark_in: Option<Time>,
    /// Source Out (end of the last included frame).
    #[serde(rename = "out")]
    pub mark_out: Option<Time>,
    /// Unknown fields.
    #[serde(flatten)]
    pub extra: Extra,
}

/// A media pool item: a file, a still, a subclip, a nested sequence or a multicam clip.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Media {
    /// Unique id in the project.
    pub id: MediaId,
    /// Display name.
    pub name: String,
    /// Playable URL (empty when offline or generated).
    pub src: String,
    /// Picture or sound (`type`).
    #[serde(rename = "type")]
    pub kind: MediaKind,
    /// Source length.
    pub duration: Time,
    /// A still image: any length can be cut from it.
    pub still: Option<bool>,
    /// The file is missing.
    pub offline: Option<bool>,
    /// Channels of sound (0 or absent: none).
    pub audio_channels: Option<u32>,
    /// Number of audio streams.
    pub audio_streams: Option<u32>,
    /// The default audio stream (an index or `null`).
    pub audio_stream: Option<Value>,
    /// The source's own frame rate, as probed (float).
    pub fps: Option<f64>,
    /// Camera RAW.
    pub raw: Option<bool>,
    /// A multicam clip's angles.
    pub multicam: Option<Multicam>,
    /// A subclip's parent media.
    pub parent_media_id: Option<MediaId>,
    /// A subclip's first parent time.
    pub subclip_in: Option<Time>,
    /// A subclip's end in parent time.
    pub subclip_out: Option<Time>,
    /// `false`: edits may extend past the subclip into the parent.
    pub subclip_limits: Option<bool>,
    /// A nested sequence.
    pub nested_project: Option<Box<Project>>,
    /// The nested sequence's id (a number or text).
    pub nested_sequence: Option<Value>,
    /// Source marks for new edits.
    pub source_marks: Option<SourceMarks>,
    /// The audio stream new edits take (an index or `null`).
    pub source_audio_stream: Option<Value>,
    /// Untagged source matrix: `bt709` or `bt601`.
    pub color_matrix: Option<String>,
    /// An adjustment layer.
    pub adjustment: Option<bool>,
    /// A technical input LUT applied before the grade.
    pub input_lut: Option<Arc<Lut>>,
    /// What the picture is recorded in, when it is not what the file says (`inputColor`).
    pub input_color: Option<crate::input_color::InputColor>,
    /// A Premiere generator id (black video, bars, ...).
    pub native_generator: Option<i64>,
    /// The bin path this item is in.
    pub bin: Option<String>,
    /// A colour label name.
    pub color_label: Option<String>,
    /// The original file path.
    pub path: Option<String>,
    /// Thumbnail URL.
    pub thumb: Option<String>,
    /// The original before a seek proxy replaced `src`.
    pub original_src: Option<String>,
    /// Unknown fields (probe details, proxy state, editorial metadata).
    #[serde(flatten)]
    pub extra: Extra,
}

impl Clip {
    /// `enabled !== false`.
    pub fn is_enabled(&self) -> bool {
        self.enabled != Some(false)
    }
    /// The speed (`Number(clip.speed) || 1`).
    pub fn speed(&self) -> f64 {
        self.speed.filter(|s| *s != 0.0 && s.is_finite()).unwrap_or(1.0)
    }
    /// Plays backwards.
    pub fn is_reverse(&self) -> bool {
        self.reverse == Some(true)
    }
    /// The timeline end.
    pub fn end(&self) -> Time {
        self.start + self.duration
    }
    /// The lane: titles share the video lane of their track number.
    pub fn lane(&self) -> Lane {
        self.track
    }
    /// The speed-ramp keys, when the clip has a ramp.
    pub fn ramp(&self) -> Option<&Vec<Keyframe>> {
        self.keyframes.as_ref().and_then(|k| k.get("speed")).filter(|p| !p.is_empty())
    }
    /// The transition kind (`none` when absent).
    pub fn transition_kind(&self) -> Transition {
        self.transition.clone().unwrap_or(Transition::None)
    }
}

/// The highest track number of each kind, for clips (the reference opens a clip on any finite
/// track number; its mixer and track counts stop at 64, which the validator keeps).
pub const MAX_TRACKS_PER_KIND: u16 = 1000;

/// Which kind of track: picture (shared by titles) or sound.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TrackKind {
    /// A picture track, V1-V64 (titles share it).
    Video,
    /// A sound track, A1-A64.
    Audio,
}

impl TrackKind {
    /// The track kind a clip of this kind sits on.
    pub fn of(kind: &ClipKind) -> TrackKind {
        if *kind == ClipKind::Audio { TrackKind::Audio } else { TrackKind::Video }
    }
}

/// A track: its kind and its number, 1 to [`MAX_TRACKS_PER_KIND`]. The reference writes it as one
/// signed number (video and title tracks positive, audio negative), and so do the file formats
/// here; in memory a track
/// can only be one of the 128 that exist.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct TrackRef {
    kind: TrackKind,
    index: u16,
}

impl TrackRef {
    /// A track of a kind, when `index` is 1 to [`MAX_TRACKS_PER_KIND`].
    pub fn new(kind: TrackKind, index: i64) -> Option<TrackRef> {
        (1..=MAX_TRACKS_PER_KIND as i64).contains(&index).then_some(TrackRef { kind, index: index as u16 })
    }
    /// Video track `index`.
    pub fn video(index: i64) -> Option<TrackRef> {
        TrackRef::new(TrackKind::Video, index)
    }
    /// Audio track `index`.
    pub fn audio(index: i64) -> Option<TrackRef> {
        TrackRef::new(TrackKind::Audio, index)
    }
    /// The track the reference numbers `n` (positive: video, negative: audio).
    pub fn from_signed(n: i64) -> Option<TrackRef> {
        if n < 0 {
            // `unsigned_abs` cannot overflow for `i64::MIN`; anything above 64 is refused.
            i64::try_from(n.unsigned_abs()).ok().and_then(TrackRef::audio)
        } else {
            TrackRef::video(n)
        }
    }
    /// The reference's number for it (audio tracks negative).
    pub fn signed(self) -> i32 {
        match self.kind {
            TrackKind::Video => self.index as i32,
            TrackKind::Audio => -(self.index as i32),
        }
    }
    /// The kind.
    pub fn kind(self) -> TrackKind {
        self.kind
    }
    /// The number, 1 to [`MAX_TRACKS_PER_KIND`].
    pub fn index(self) -> u16 {
        self.index
    }
    /// A sound track.
    pub fn is_audio(self) -> bool {
        self.kind == TrackKind::Audio
    }
}

impl std::fmt::Debug for TrackRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}{}", if self.is_audio() { "A" } else { "V" }, self.index)
    }
}

impl std::fmt::Display for TrackRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(self, f)
    }
}

/// Video tracks first, then audio tracks, each by the reference's signed number (so audio
/// tracks run A64 to A1), the order the reference's lane keys sort in.
impl Ord for TrackRef {
    fn cmp(&self, other: &TrackRef) -> std::cmp::Ordering {
        (self.is_audio(), self.signed()).cmp(&(other.is_audio(), other.signed()))
    }
}
impl PartialOrd for TrackRef {
    fn partial_cmp(&self, other: &TrackRef) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Serialize for TrackRef {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_i32(self.signed())
    }
}
impl<'de> Deserialize<'de> for TrackRef {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<TrackRef, D::Error> {
        let n = i64::deserialize(deserializer)?;
        TrackRef::from_signed(n).ok_or_else(|| {
            serde::de::Error::custom(format!(
                "track {n} does not exist: tracks are 1 to {MAX_TRACKS_PER_KIND} (video) or -1 to -{MAX_TRACKS_PER_KIND} (audio)"
            ))
        })
    }
}

/// A timeline lane: audio track N, or video track N (shared by titles on N). A clip's lane is its
/// track.
pub type Lane = TrackRef;

impl Project {
    /// A new empty sequence, as `Editor.newProject` makes one (start 01:00:00:00, 4 video and
    /// 3 audio tracks).
    pub fn new(name: &str, width: u32, height: u32, frame_rate: FrameRate) -> Project {
        let drop = frame_rate.is_drop_frame_rate();
        Project {
            schema_version: SCHEMA_VERSION,
            name: name.to_owned(),
            width,
            height,
            frame_rate,
            start_timecode: Some(crate::timecode::default_start(frame_rate, drop)),
            drop_frame: None,
            track_counts: Some(TrackCounts { video: 4, audio: 3, extra: Extra::new() }),
            track_state: None,
            track_mix: None,
            master_fx: None,
            marks: None,
            markers: None,
            captions: None,
            bins: None,
            premiere_sequences: None,
            compatibility_warnings: None,
            media: Vec::new(),
            clips: crate::clips::Clips::new(),
            duration: Some(Time::ZERO),
            extra: Extra::new(),
        }
    }
    /// The media item with an id.
    pub fn media_by_id(&self, id: &str) -> Option<&Arc<Media>> {
        self.media.iter().find(|m| m.id == id)
    }
    /// The clip with an id.
    pub fn clip(&self, id: &str) -> Option<&Arc<Clip>> {
        self.clips.find(id)
    }
    /// The index of the clip with an id.
    pub fn clip_index(&self, id: &str) -> Option<usize> {
        self.clips.position(id)
    }
    /// A clip's media.
    pub fn media_of(&self, clip: &Clip) -> Option<&Arc<Media>> {
        clip.media_id.as_deref().and_then(|id| self.media_by_id(id))
    }
    /// The latest clip end (the reference's `duration()`).
    pub fn timeline_end(&self) -> Time {
        self.clips.end()
    }
    /// Whether sequence labels are drop-frame (`usesDropFrame`).
    pub fn uses_drop_frame(&self) -> bool {
        self.frame_rate.is_drop_frame_rate() && self.drop_frame != Some(false)
    }
    /// The sequence timecode settings.
    pub fn timecode(&self) -> crate::timecode::SequenceTimecode {
        crate::timecode::SequenceTimecode {
            rate: self.frame_rate,
            start: self.start_timecode.unwrap_or(0),
            drop_frame: self.uses_drop_frame(),
        }
    }
    /// A track's state (`trackState`), with a title lane falling back to its video track.
    pub fn track_state_of(&self, kind: &ClipKind, track: TrackRef) -> TrackState {
        let states = match &self.track_state {
            Some(s) => s,
            None => return TrackState::default(),
        };
        let key = |k: &str| format!("{k}:{}", track.signed());
        let own = states.get(&key(kind.as_str()));
        let fallback = if *kind == ClipKind::Title { states.get(&key("video")) } else { None };
        own.or(fallback).cloned().unwrap_or_default()
    }
    /// Whether a track is locked.
    pub fn track_locked(&self, kind: &ClipKind, track: TrackRef) -> bool {
        self.track_state_of(kind, track).locked == Some(true)
    }
    /// Whether a track is sync-locked (absent means on).
    pub fn sync_locked(&self, kind: &ClipKind, track: TrackRef) -> bool {
        self.track_state_of(kind, track).sync_locked != Some(false)
    }
    /// Whether a picture track is hidden.
    pub fn track_hidden(&self, kind: &ClipKind, track: TrackRef) -> bool {
        self.track_state_of(kind, track).hidden == Some(true)
    }
}
