//! Typed refusals: validation errors and edit refusals.
//!
//! Every refusal has a stable machine code ([`Code::as_str`], never reworded) and the human
//! message the reference application shows for the same refusal, word for word.

use std::fmt;

macro_rules! codes {
    ($($(#[$doc:meta])* $variant:ident = $text:literal,)*) => {
        /// The kind of refusal. The string form ([`Code::as_str`]) is stable.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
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
    /// A clip is malformed, duplicated or refers to missing media.
    InvalidClip = "clip.invalid",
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
}

/// A refusal: a stable code and the reference's message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelError {
    /// The stable code.
    pub code: Code,
    /// The human message, as the reference application words it.
    pub message: String,
}

impl ModelError {
    /// A refusal with a code and message.
    pub fn new(code: Code, message: impl Into<String>) -> ModelError {
        ModelError { code, message: message.into() }
    }
}

impl fmt::Display for ModelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} [{}]", self.message, self.code.as_str())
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
