//! What a clip's sound is taken apart into, and how loud each part is heard.
//!
//! In a field of its own beside the clip's sound effects (`separate`): the reference application has none
//! and leaves the field as it finds it. The project says only what is asked for. The parts are worked
//! out from the source file and kept outside the project, so nothing here can point to a file; where
//! they are not there (another computer, a file that changed), the clip is heard as it is.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_with::skip_serializing_none;

use crate::js::{finite, get, nullish, plain_object, string};
use crate::schema::Extra;

/// A part's level at least, dB: silence.
pub const SILENT: f64 = -60.0;
/// And at most.
pub const LOUDEST: f64 = 12.0;

/// How a clip's sound is taken apart. A clip without it is heard as it is.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Separate {
    /// What into.
    pub into: SeparateInto,
    /// Levels in dB, -60 (silence) to 12 (absent: 0, as it is): of the voice,
    pub voice: Option<f64>,
    /// of the drums (only of music),
    pub drums: Option<f64>,
    /// of the bass (only of music),
    pub bass: Option<f64>,
    /// and of everything else.
    pub rest: Option<f64>,
    /// Unknown fields.
    #[serde(flatten)]
    pub extra: Extra,
}

/// What it is taken apart into.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SeparateInto {
    /// A voice, and the noise, music and room around it.
    Voice,
    /// Music: the voice, drums, bass and the other instruments.
    Music,
}

impl SeparateInto {
    /// As the project says it.
    pub fn as_str(self) -> &'static str {
        match self {
            SeparateInto::Voice => "voice",
            SeparateInto::Music => "music",
        }
    }

    /// Its parts, as the fields are named; the last is everything else.
    pub fn parts(self) -> &'static [&'static str] {
        match self {
            SeparateInto::Voice => &["voice", "rest"],
            SeparateInto::Music => &["voice", "drums", "bass", "rest"],
        }
    }
}

impl Separate {
    /// Taken apart, with every part as loud as it was.
    pub fn new(into: SeparateInto) -> Separate {
        Separate { into, voice: None, drums: None, bass: None, rest: None, extra: Extra::new() }
    }

    fn field(&mut self, part: &str) -> Option<&mut Option<f64>> {
        self.into.parts().contains(&part).then_some(match part {
            "voice" => &mut self.voice,
            "drums" => &mut self.drums,
            "bass" => &mut self.bass,
            _ => &mut self.rest,
        })
    }

    /// The level of `part` in dB.
    pub fn level(&self, part: &str) -> f64 {
        self.clone().field(part).and_then(|l| *l).unwrap_or(0.0).clamp(SILENT, LOUDEST)
    }

    /// Sets it; 0 is written as absent. A part it does not have stays unset.
    pub fn set_level(&mut self, part: &str, db: f64) {
        if let Some(l) = self.field(part) {
            *l = (db != 0.0).then_some(db);
        }
    }

    /// The gain of each part, in the order of [`SeparateInto::parts`].
    pub fn gains(&self) -> impl Iterator<Item = f32> {
        self.into.parts().iter().map(|p| match self.level(p) {
            l if l <= SILENT => 0.0,
            l => 10f64.powf(l / 20.0) as f32,
        })
    }

    /// Whether anything is heard otherwise than it is.
    pub fn is_heard(&self) -> bool {
        self.gains().any(|g| g != 1.0)
    }
}

/// Whether `separate` of a clip in the reference's form is heard: one with every part at 0 dB is not.
pub fn heard(separate: &Value) -> bool {
    plain_object(Some(separate)).is_some()
        && serde_json::from_value::<Separate>(separate.clone()).is_ok_and(|s| s.is_heard())
}

/// What an exchange report says of a clip's separated sound, after the clip's name (`None`: the clip,
/// in the reference's form, has none that is heard).
pub fn not_carried(clip: &Value) -> Option<&'static str> {
    get(clip, "separate")
        .is_some_and(heard)
        .then_some("the levels of its separated sound (voice, music, noise) are not carried: it has all of it.")
}

/// Checks a clip's `separate`.
pub fn validate(separate: &Value) -> Result<(), String> {
    if nullish(Some(separate)) {
        return Ok(());
    }
    if plain_object(Some(separate)).is_none() {
        return Err("Invalid sound separation: not an object.".into());
    }
    let into = match string(get(separate, "into")) {
        Some("voice") => SeparateInto::Voice,
        Some("music") => SeparateInto::Music,
        _ => return Err("Invalid sound separation: into: use voice or music.".into()),
    };
    for part in SeparateInto::Music.parts() {
        let Some(level) = get(separate, part) else { continue };
        if !into.parts().contains(part) {
            return Err(format!("Invalid sound separation: {part}: only when it is separated into music."));
        }
        if !finite(Some(level)).is_some_and(|l| (SILENT..=LOUDEST).contains(&l)) {
            return Err(format!("Invalid sound separation: {part}: use a number from {SILENT} to {LOUDEST} dB."));
        }
    }
    Ok(())
}
