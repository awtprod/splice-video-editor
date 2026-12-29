//! What an export is made of beyond its format: how good the picture is, how many bits the sound
//! gets, the ready-made presets, and how large the file will be.
//!
//! * H.264, HEVC and AV1 take a constant quality in plain words ([`VideoRate::High`], `Standard`,
//!   `Small`: the same look whatever the picture, the size unknown until it is made) or a bit
//!   rate (the size known, the look not).
//! * [`PRESETS`] fill in the format, the size, the picture's rate and the sound's; everything
//!   stays editable, and the dialog shows "Custom" once something differs.
//! * The last choice is kept in the preferences ([`Last`]).

use serde::{Deserialize, Serialize};
use splice_engine::encode::VideoCodec;
use splice_model::ValidProject;

use crate::export::ExportSettings;

/// How an H.264, HEVC or AV1 picture is encoded.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum VideoRate {
    High,
    #[default]
    Standard,
    Small,
    /// Bits per second.
    Bits(u64),
}

/// The bit rates offered, in bits per second.
pub const BITS: std::ops::RangeInclusive<u64> = 500_000..=400_000_000;

impl VideoRate {
    /// The quantizer for constant quality (as x264's CRF; `None`: a bit rate). Standard is what
    /// Splice has always written.
    pub fn quality(self, codec: VideoCodec) -> Option<u32> {
        if let VideoCodec::Av1 { .. } = codec {
            // (Its scale is another: 30 looks as 20 does in H.264.)
            return Some(match self {
                VideoRate::High => 24,
                VideoRate::Standard => 30,
                VideoRate::Small => 40,
                VideoRate::Bits(_) => return None,
            });
        }
        let h264 = matches!(codec, VideoCodec::H264(_));
        Some(match self {
            VideoRate::High => 18 + if h264 { 0 } else { 2 },
            VideoRate::Standard => 20 + if h264 { 0 } else { 2 },
            VideoRate::Small => 26 + if h264 { 0 } else { 2 },
            VideoRate::Bits(_) => return None,
        })
    }

    /// The bit rate asked for.
    pub fn bits(self) -> Option<u64> {
        match self {
            VideoRate::Bits(b) => Some(b.clamp(*BITS.start(), *BITS.end())),
            _ => None,
        }
    }
}

/// The AAC bit rates offered.
pub const SOUND_RATES: [u32; 4] = [128_000, 192_000, 256_000, 320_000];

/// A ready-made export.
pub struct Preset {
    pub name: &'static str,
    pub format: &'static str,
    /// The box the picture is fitted in, keeping its shape (`None`: the sequence's size).
    pub fit: Option<(u32, u32)>,
    /// Whether a smaller sequence is enlarged to fill the box.
    pub enlarge: bool,
    /// At up to 30 frames a second; half as much again above that.
    pub rate: VideoRate,
    pub sound_rate: u32,
}

/// The presets offered.
pub const PRESETS: [Preset; 4] = [
    Preset {
        name: "YouTube and Vimeo, 1080p",
        format: "h264",
        fit: Some((1920, 1080)),
        enlarge: true,
        rate: VideoRate::Bits(16_000_000),
        sound_rate: 320_000,
    },
    Preset {
        name: "YouTube and Vimeo, 4K",
        format: "h264",
        fit: Some((3840, 2160)),
        enlarge: true,
        rate: VideoRate::Bits(45_000_000),
        sound_rate: 320_000,
    },
    Preset {
        name: "Review copy (small, up to 720p)",
        format: "h264",
        fit: Some((1280, 720)),
        enlarge: false,
        rate: VideoRate::Small,
        sound_rate: 128_000,
    },
    Preset {
        name: "ProRes master",
        format: "prores_hq",
        fit: None,
        enlarge: false,
        rate: VideoRate::Standard,
        sound_rate: 256_000,
    },
];

/// `w`×`h` fitted in a box (turned upright for an upright picture), even, keeping its shape.
fn fitted((w, h): (u32, u32), (bw, bh): (u32, u32), enlarge: bool) -> (u32, u32) {
    let (bw, bh) = if h > w { (bh, bw) } else { (bw, bh) };
    let scale = (f64::from(bw) / f64::from(w)).min(f64::from(bh) / f64::from(h));
    if scale >= 1.0 && !enlarge {
        return (w, h);
    }
    let even = |v: u32, max: u32| (((f64::from(v) * scale / 2.0).round() as u32) * 2).clamp(16, max);
    (even(w, bw), even(h, bh))
}

impl Preset {
    fn rate_for(&self, fps: f64) -> VideoRate {
        match self.rate {
            VideoRate::Bits(b) if fps > 30.5 => VideoRate::Bits(b * 3 / 2),
            r => r,
        }
    }

    fn size_for(&self, p: &ValidProject) -> Option<(u32, u32)> {
        let own = (p.width, p.height);
        self.fit.map(|b| fitted(own, b, self.enlarge)).filter(|s| *s != own)
    }

    /// Fills in the settings (the file's extension with them).
    pub fn apply(&self, s: &mut ExportSettings, project: &ValidProject) {
        s.preset = self.format.into();
        s.size = self.size_for(project);
        s.quality = self.rate_for(s.rate.unwrap_or(project.frame_rate).as_f64());
        s.sound_rate = self.sound_rate;
        s.with_extension();
    }

    /// Whether the settings are still this preset's (what a format does not use is ignored).
    pub fn matches(&self, s: &ExportSettings, project: &ValidProject) -> bool {
        let own = (project.width, project.height);
        s.preset == self.format
            && s.size.unwrap_or(own) == self.size_for(project).unwrap_or(own)
            && (!uses_rate(&s.preset)
                || (s.quality == self.rate_for(s.rate.unwrap_or(project.frame_rate).as_f64())
                    && s.sound_rate == self.sound_rate))
    }
}

/// Whether a format takes a quality or bit rate (and its sound an AAC bit rate).
pub fn uses_rate(format: &str) -> bool {
    VideoCodec::parse(format).is_some_and(VideoCodec::is_long_gop)
}

/// The size a file will have, when its bit rate is set: bytes for `seconds` of it.
pub fn estimated_bytes(s: &ExportSettings, seconds: f64) -> Option<u64> {
    let picture = s.quality.bits().filter(|_| uses_rate(&s.preset))?;
    let sound = if s.mixdown == crate::export::Mixdown::None { 0 } else { u64::from(s.sound_rate) };
    Some(((picture + sound) as f64 * seconds.max(0.0) / 8.0) as u64)
}

/// The last export's choice, kept in the preferences.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Last {
    /// A ready-made preset, by name.
    pub preset: Option<String>,
    /// Else the format and its rates.
    pub format: Option<String>,
    pub quality: VideoRate,
    pub sound_rate: u32,
    pub burn_captions: bool,
}

impl Last {
    pub fn of(s: &ExportSettings, project: &ValidProject) -> Last {
        Last {
            preset: PRESETS.iter().find(|p| p.matches(s, project)).map(|p| p.name.into()),
            format: Some(s.preset.clone()),
            quality: s.quality,
            sound_rate: s.sound_rate,
            burn_captions: s.burn_captions,
        }
    }

    /// Puts the last choice in new settings (what is no longer offered is left as it was).
    pub fn apply(&self, s: &mut ExportSettings, project: &ValidProject) {
        s.burn_captions = self.burn_captions;
        if let Some(p) = PRESETS.iter().find(|p| Some(p.name) == self.preset.as_deref()) {
            return p.apply(s, project);
        }
        if let Some(f) = self.format.as_ref().filter(|f| crate::export::PRESETS.iter().any(|(n, _)| n == f)) {
            s.preset = f.clone();
            s.quality = self.quality.bits().map_or(self.quality, VideoRate::Bits);
            if SOUND_RATES.contains(&self.sound_rate) {
                s.sound_rate = self.sound_rate;
            }
            s.with_extension();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_is_fitted_in_its_own_shape() {
        assert_eq!(fitted((1920, 1080), (3840, 2160), true), (3840, 2160));
        assert_eq!(fitted((1080, 1920), (1920, 1080), true), (1080, 1920), "an upright picture stays upright");
        assert_eq!(fitted((2160, 3840), (1280, 720), false), (720, 1280));
        assert_eq!(fitted((4096, 1716), (1920, 1080), true), (1920, 804), "a wide picture keeps its shape");
        assert_eq!(fitted((640, 360), (1280, 720), false), (640, 360), "a review copy is never enlarged");
        assert_eq!(fitted((1080, 1080), (1920, 1080), true), (1080, 1080));
    }

    #[test]
    fn a_preset_gives_a_high_frame_rate_half_as_much_again() {
        for (fps, want) in [(24, 16_000_000), (30, 16_000_000), (50, 24_000_000), (60, 24_000_000)] {
            let rate = splice_model::FrameRate::whole(fps).unwrap();
            let p = crate::document::Document::new("x", 1920, 1080, rate).project().clone();
            let mut s = ExportSettings::new("x", std::path::Path::new("/tmp"));
            PRESETS[0].apply(&mut s, &p);
            assert_eq!(s.quality, VideoRate::Bits(want), "{fps} fps");
            assert!(PRESETS[0].matches(&s, &p), "{fps} fps: it is still that preset");
        }
    }

    #[test]
    fn the_size_is_estimated_only_when_a_bit_rate_is_set() {
        let mut s = ExportSettings::new("x", std::path::Path::new("/tmp"));
        s.preset = "h264".into();
        s.sound_rate = 320_000;
        assert_eq!(estimated_bytes(&s, 60.0), None, "constant quality: unknown until it is made");
        s.quality = VideoRate::Bits(16_000_000);
        assert_eq!(estimated_bytes(&s, 60.0), Some(122_400_000));
        s.mixdown = crate::export::Mixdown::None;
        assert_eq!(estimated_bytes(&s, 60.0), Some(120_000_000));
        s.preset = "prores".into();
        assert_eq!(estimated_bytes(&s, 60.0), None, "ProRes ignores the bit rate");
    }
}
