//! Typed refusals: validation errors and edit refusals.
//!
//! Every refusal has a stable machine code ([`Code::as_str`], never reworded) and the human
//! message the reference application shows for the same refusal, word for word.

use std::fmt;

macro_rules! codes {
    ($($(#[$doc:meta])* $variant:ident = $text:literal,)*) => {
        /// The kind of refusal. The string form ([`Code::as_str`]) is stable; new codes may be
        /// added, so matches need a fallback arm.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        #[non_exhaustive]
        pub enum Code { $($(#[$doc])* $variant,)* }
        impl Code {
            /// The stable code, such as `"clip.invalid"`.
            pub const fn as_str(self) -> &'static str { match self { $(Code::$variant => $text,)* } }
            /// Every code.
            pub const ALL: &'static [Code] = &[$(Code::$variant,)*];
        }
    };
}

codes! {
    /// Name, frame size, rate, media or clips missing or malformed.
    InvalidSettings = "project.settings",
    /// Nested sequences more than four levels deep.
    NestingTooDeep = "project.nesting-depth",
    /// A nested sequence contains itself.
    CircularNesting = "project.nesting-cycle",
    /// `trackState` malformed.
    InvalidTrackControls = "track.controls",
    /// `trackCounts` outside 1-64.
    InvalidTrackCounts = "track.counts",
    /// Audio mixer track key or settings malformed, or out of range.
    InvalidMixer = "mixer.invalid",
    /// Audio effect settings malformed or out of range.
    InvalidAudioFx = "audio.fx",
    /// Track automation malformed.
    InvalidAutomation = "mixer.automation",
    /// Timeline In/Out range malformed.
    InvalidMarks = "timeline.marks",
    /// Start timecode malformed or past 24 hours.
    InvalidStartTimecode = "timecode.start",
    /// Drop-frame setting malformed.
    InvalidTimecodeSetting = "timecode.setting",
    /// Markers malformed.
    InvalidMarkers = "markers.invalid",
    /// Captions malformed.
    InvalidCaptions = "captions.invalid",
    /// Bins malformed.
    InvalidBins = "bins.invalid",
    /// Premiere metadata malformed.
    InvalidPremiereMetadata = "premiere.metadata",
    /// A media item is malformed or has a duplicate id.
    InvalidMedia = "media.invalid",
    /// A multicam clip is malformed.
    InvalidMulticam = "multicam.invalid",
    /// A multicam angle refers to missing media.
    MulticamMissingMedia = "multicam.missing-media",
    /// A multicam angle is itself multicam.
    NestedMulticam = "multicam.nested",
    /// A subclip's parent or range is malformed.
    InvalidSubclip = "subclip.invalid",
    /// Subclips refer to each other in a loop.
    CircularSubclip = "subclip.cycle",
    /// A subclip's parent is missing.
    SubclipMissingParent = "subclip.missing-parent",
    /// A source colour setting is malformed.
    InvalidSourceColour = "media.colour",
    /// A LUT is malformed.
    InvalidLut = "lut.invalid",
    /// A clip is malformed (not an object).
    InvalidClip = "clip.invalid",
    /// A clip has no id, or it is not text.
    InvalidClipId = "clip.id",
    /// Two clips have the same id.
    DuplicateClipId = "clip.duplicate-id",
    /// A clip's type is not video, audio or title.
    InvalidClipType = "clip.type",
    /// A clip's media item is missing.
    ClipMediaMissing = "clip.media-missing",
    /// A clip's start is not a number at or after 0.
    InvalidClipStart = "clip.start",
    /// A clip's length is not a positive number.
    InvalidClipDuration = "clip.duration",
    /// A clip's source In is not a number at or after 0.
    InvalidClipIn = "clip.in",
    /// A clip's track is not a number.
    InvalidClipTrack = "clip.track",
    /// A clip's link group is not text of at most 128 characters.
    InvalidLinkGroup = "clip.link-group",
    /// A clip's multicam angle is not 0-8.
    InvalidClipAngle = "clip.multicam-angle",
    /// A clip's colour label is not text.
    InvalidColorLabel = "clip.color-label",
    /// A clip's markers are malformed or more than 1,000.
    InvalidClipMarkers = "clip.markers",
    /// A clip ends past 24 hours.
    ClipPast24Hours = "clip.past-24h",
    /// A title's text is not text.
    InvalidTitle = "clip.title",
    /// A transition clock or retimed fade is malformed.
    InvalidClock = "clip.clock",
    /// A channel mapping or sound transition is malformed.
    InvalidAudioSetting = "clip.audio-setting",
    /// Keyframes are malformed.
    InvalidKeyframes = "clip.keyframes",
    /// A clip grade is malformed.
    InvalidGrade = "clip.grade",
    /// Camera RAW settings are malformed.
    InvalidRawSettings = "clip.raw",
    /// Clip effects are malformed.
    InvalidEffects = "clip.effects",
    /// An effect the clip's media cannot take (a ramp on multicam, stabilizing a nest or RAW).
    UnsupportedEffect = "clip.effect-source",
    /// A track is locked.
    TrackLocked = "edit.track-locked",
    /// Linked clips must be edited together.
    LinkedTogether = "edit.link-together",
    /// Linked clips must stay aligned.
    LinkedAligned = "edit.link-aligned",
    /// The edit would overlap another clip on a track.
    Overlap = "edit.overlap",
    /// A transition would lack the source handles it needs.
    TransitionHandles = "edit.transition-handles",
    /// The source cannot supply the requested range.
    BeyondSource = "edit.beyond-source",
    /// An edit would make a clip shorter than one timeline frame, or lengthen a clip that is
    /// already shorter against the drag (the reference lengthens it).
    MinimumLength = "edit.minimum-length",
    /// The arguments of an edit are invalid (a track, a mode, a time).
    InvalidArgument = "edit.argument",
    /// The edit cannot be made as asked (and the reference says why).
    Refused = "edit.refused",
    /// A cut falls inside a transition or fade it cannot split.
    CutInsideTransition = "edit.cut-in-transition",
    /// A speed change cannot be made.
    InvalidSpeed = "edit.speed",
    /// A timecode was refused.
    InvalidTimecode = "timecode.invalid",
    /// An export limit is exceeded (clips, media, frame size, duration, tracks).
    ExportLimit = "export.limit",
    /// A value off its time grid by more than the migration tolerance.
    OffGrid = "migrate.off-grid",
    /// The file is not a project this crate can read.
    Unreadable = "file.unreadable",
    /// The project was made with a newer Splice and cannot be read by this one.
    NewerProject = "project.newer",
    /// A frame rate Splice does not read (above 1,000 fps).
    UnsupportedRate = "project.rate",
    /// A frame size Splice does not read.
    UnsupportedFrameSize = "project.frame-size",
    /// A track number outside 1-64 (video) or -1 to -64 (audio), or not a whole number.
    UnsupportedTrack = "clip.track-range",
    /// A clip's volume is not a number.
    InvalidVolume = "clip.volume",
    /// A step cannot be undone or redone: somebody else has changed the same thing since.
    Overtaken = "edit.overtaken",
}

/// Where a refusal is: the clip or media item, and the field, when one is known.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Context {
    /// The clip.
    pub clip: Option<String>,
    /// The media item.
    pub media: Option<String>,
    /// The field, as a path in the reference shape (`clips[w3].start`, `markers[2].name`).
    pub path: Option<String>,
}

/// A refusal: a stable code, the reference's message, and where it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelError {
    /// The stable code.
    pub code: Code,
    /// The human message, as the reference application words it.
    pub message: String,
    /// Where the problem is, when known.
    pub context: Context,
    /// What to tell the user instead where the reference's message names the wrong reason.
    pub clearer: Option<Box<str>>,
}

impl ModelError {
    /// A refusal with a code and message.
    pub fn new(code: Code, message: impl Into<String>) -> ModelError {
        ModelError { code, message: message.into(), context: Context::default(), clearer: None }
    }
    /// The message to show the user.
    pub fn shown(self) -> String {
        self.clearer.map_or(self.message, String::from)
    }
    pub(crate) fn invalid_clip_volume(id: &str) -> ModelError {
        ModelError::new(Code::InvalidVolume, "This project file has an invalid clip volume.").at_clip(id)
    }
    /// The same refusal, located at a clip.
    pub fn at_clip(mut self, id: &str) -> ModelError {
        self.context.clip = Some(id.to_owned());
        self
    }
    /// The same refusal, located at a media item.
    pub fn at_media(mut self, id: &str) -> ModelError {
        self.context.media = Some(id.to_owned());
        self
    }
    /// The same refusal, located at a field.
    pub fn at_path(mut self, path: impl Into<String>) -> ModelError {
        self.context.path = Some(path.into());
        self
    }
}

impl fmt::Display for ModelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} [{}", self.message, self.code.as_str())?;
        for (label, value) in [("clip", &self.context.clip), ("media", &self.context.media), ("at", &self.context.path)]
        {
            if let Some(v) = value {
                write!(f, " {label} {v}")?;
            }
        }
        f.write_str("]")
    }
}

impl From<crate::time::TimeError> for ModelError {
    fn from(_: crate::time::TimeError) -> ModelError {
        ModelError::new(Code::InvalidArgument, "A time is out of range or not a number.")
    }
}
impl std::error::Error for ModelError {}

/// Result with a [`ModelError`].
pub type Result<T> = std::result::Result<T, ModelError>;

/// Shorthand for `Err(ModelError::new(code, message))`.
pub fn fail<T>(code: Code, message: impl Into<String>) -> Result<T> {
    Err(ModelError::new(code, message))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn codes_are_unique() {
        let mut seen = std::collections::HashSet::new();
        for code in Code::ALL {
            assert!(seen.insert(code.as_str()), "{}", code.as_str());
        }
    }
}
