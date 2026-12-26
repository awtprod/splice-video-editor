//! What an interface has to know of a camera RAW clip to change its settings: what decodes it and
//! what that cannot do, what the file did not record, how the developed picture is read, and the
//! white balance picked from the sensor's own values.

use std::path::Path;
use std::sync::atomic::AtomicBool;

use splice_media::camera::{CameraCurve, Levels};
use splice_media::{ColorInfo, ColorOverride, Primaries, Transfer};
use splice_model::camera_raw::transform_of;
use splice_model::schema::{Clip, Media};
pub use splice_raw::settings::{RawFormat, RawSettings};
use splice_raw::vendor::{Tool, unapplied};

use crate::raw::{Kind, open_source, settings_for};

/// What develops a clip.
#[derive(Clone, Debug, PartialEq)]
pub enum Decoder {
    /// Splice, from the sensor's values (CinemaDNG).
    Splice,
    /// Splice, from FFmpeg's pictures of the sensor (Apple ProRes RAW): no camera matrix.
    ProresRaw,
    /// A maker's program.
    Program(Tool),
    /// Blackmagic's library, of this version. What it does not take it says of each picture.
    Library(String),
    /// Nothing here does: the reference's words.
    Missing(String),
    /// It is there and cannot read this clip: why.
    Failing(String),
}

/// What is known of a clip's file.
#[derive(Clone, Debug, PartialEq)]
pub struct Facts {
    pub format: RawFormat,
    pub decoder: Decoder,
    /// The camera, where the file names it, and how many frames of a sequence are missing.
    pub camera: Option<String>,
    pub missing_frames: u64,
    /// What the file does not record: Splice shows a usual value for it (the reference's names).
    pub estimated: Vec<String>,
}

/// Reads what is to know of the file `path`, which `m` plays (`None`: not camera RAW). It may start a
/// decoder: not for an interface's thread. Given up with `cancel` (what it says then is not to be kept).
pub fn facts(m: &Media, path: &Path, cancel: &AtomicBool) -> Option<Facts> {
    let format = crate::raw::RawState::new(0).format(m, path)?;
    let decoder = match open_source(m, path, format, None, Some(cancel)) {
        Err(e) => Decoder::Failing(e.to_string()),
        Ok(s) => match s.kind {
            Kind::Dng { .. } => Decoder::Splice,
            Kind::Bayer => Decoder::ProresRaw,
            Kind::Vendor { exe, .. } => Decoder::Program(Tool::of(&exe)),
            Kind::Bridge(c) => {
                let info = splice_raw::bridge::pool().info(&c, cancel);
                Decoder::Library(info.map(|(_, l)| l.version).unwrap_or_default())
            }
            Kind::Missing(why) => Decoder::Missing(why),
            Kind::Unreadable(why) => Decoder::Failing(why),
        },
    };
    let p = splice_raw::probe::probe_until(path, Some(format), cancel).unwrap_or_default();
    let missing_frames = p.raw_metadata.get("missingFrames").and_then(|v| v.as_u64()).unwrap_or(0);
    Some(Facts { format, decoder, camera: p.camera, missing_frames, estimated: p.raw_estimated })
}

/// The settings' names in a sentence.
fn name(key: &str) -> &str {
    match key {
        "iso" => "ISO",
        "kelvin" => "white balance",
        "colorSpace" => "colour space",
        "highlightRecovery" => "highlight recovery",
        "debayer" => "debayer quality",
        other => other,
    }
}

impl Facts {
    /// Why the decoder does not take the setting `key` (the project's name of it), whatever its value.
    pub fn off(&self, key: &str) -> Option<String> {
        match &self.decoder {
            Decoder::Program(tool) => {
                let any = RawSettings::normalize(None, self.format, None).ok()?;
                let takes = match key {
                    "colorSpace" | "gamma" => PAIRS.iter().any(|(s, g)| self.takes_pair(s, g)),
                    _ => unapplied(*tool, &any, &[key]).is_empty(),
                };
                (!takes).then(|| format!("{} cannot take {}.", tool.name(), name(key)))
            }
            Decoder::ProresRaw => match key {
                "colorSpace" => Some(
                    "Apple ProRes RAW comes without its camera's colour matrix: its colours stay the camera's own."
                        .into(),
                ),
                "highlightRecovery" => Some("Splice's ProRes RAW developer has no highlight recovery.".into()),
                _ => None,
            },
            _ => None,
        }
    }

    /// Whether the decoder makes pictures in this colour space with this curve.
    pub fn takes_pair(&self, space: &str, gamma: &str) -> bool {
        let Ok(mut s) = RawSettings::normalize(None, self.format, None) else { return true };
        (s.color_space, s.gamma) = (space.into(), gamma.into());
        match &self.decoder {
            Decoder::Program(tool) => unapplied(*tool, &s, &["colorSpace", "gamma"]).is_empty(),
            Decoder::ProresRaw => matches!(gamma, "rec709" | "linear" | "cinemadng_log"),
            _ => true,
        }
    }

    /// Why a white balance cannot be picked from the picture.
    pub fn no_picker(&self) -> Option<&'static str> {
        match self.decoder {
            Decoder::Splice => None,
            Decoder::ProresRaw => Some(
                "No picker: Apple ProRes RAW does not say how its camera sees colour. The white balance is relative to \
                 how it was filmed (5600 K changes nothing).",
            ),
            _ => Some("No picker: only its decoder knows how this camera sees colour."),
        }
    }
}

/// Every pair of colour space and curve.
const PAIRS: [(&str, &str); 56] = {
    let mut all = [("", ""); 56];
    let mut i = 0;
    while i < 56 {
        all[i] = (splice_raw::color::COLOR_SPACES[i / 8], splice_raw::color::GAMMAS[i % 8]);
        i += 1;
    }
    all
};

/// What RAW settings of an item's clip come to, as they are developed.
pub fn settings_of(own: Option<&splice_model::schema::RawSettings>, m: &Media) -> RawSettings {
    let format = format_of(m);
    let of = |own| crate::raw::settings_from(own, m, format);
    of(own)
        .or_else(|_| of(None))
        .unwrap_or_else(|_| RawSettings::normalize(None, format, None).expect("a format's own settings are in range"))
}

/// The clip's settings over what its file recorded, as they are developed. Settings no decoder could
/// read are the file's.
pub fn effective(clip: Option<&Clip>, m: &Media, format: RawFormat) -> RawSettings {
    let of = |c| settings_for(c, m, format);
    of(clip)
        .or_else(|_| of(None))
        .unwrap_or_else(|_| RawSettings::normalize(None, format, None).expect("a format's own settings are in range"))
}

/// The format's id of an item, as its record or its file's name has it.
pub fn format_of(m: &Media) -> RawFormat {
    let recorded = m.extra.get("rawFormat").and_then(|v| v.as_str()).and_then(RawFormat::from_id);
    recorded.unwrap_or(RawFormat::Cinemadng)
}

/// What a developed picture's numbers are, by the colour space and curve it was asked for in
/// (`None`: Rec. 709, which is how a developed picture is read anyway). Linear is the light of the
/// scene, as what the curves encode; in an `hdr` programme a picture tagged linear is the light of a
/// display.
fn meaning(space: &str, gamma: &str, hdr: bool) -> Option<ColorOverride> {
    let primaries = match space {
        "rec2020" => Primaries::Bt2020,
        "bmd_wide_gamut_gen5" => Primaries::BmdWideGamut5,
        "red_wide_gamut" => Primaries::RedWideGamut,
        "arri_wide_gamut_3" => Primaries::ArriWideGamut3,
        "arri_wide_gamut_4" => Primaries::ArriWideGamut4,
        _ => Primaries::Bt709,
    };
    let log = |c| Transfer::Camera(c, Levels::Signal);
    let transfer = match gamma {
        "linear" if hdr => log(CameraCurve::Scene),
        "linear" => Transfer::Linear,
        "cinemadng_log" => log(CameraCurve::DngLog),
        "bmd_film_gen5" => log(CameraCurve::BmdFilm5),
        "log3g10" => log(CameraCurve::Log3G10),
        "arri_logc3" => log(CameraCurve::LogC3),
        "arri_logc4" => log(CameraCurve::LogC4),
        // (Extended video is a finished look: it is left as it is.)
        _ => Transfer::Bt709,
    };
    ((primaries, transfer) != (Primaries::Bt709, Transfer::Bt709)).then_some(ColorOverride {
        primaries: Some(primaries),
        transfer: Some(transfer),
        ..Default::default()
    })
}

/// Whether the pair is anything else than the finished picture of Rec. 709.
pub fn to_turn(s: &RawSettings) -> bool {
    meaning(&s.color_space, &s.gamma, false).is_some()
}

/// Whether Splice turns the clip's developed picture into the sequence's colours: as clip or file say;
/// where neither does, only Film Gen 5 in its own colour space of Blackmagic's `library`.
pub fn turned(clip: Option<&Clip>, m: &Media, library: bool, s: &RawSettings) -> bool {
    transform_of(clip, m).unwrap_or(library && film(s))
}

fn film(s: &RawSettings) -> bool {
    s.gamma == "bmd_film_gen5" && s.color_space == "bmd_wide_gamut_gen5"
}

/// What [`turned`] goes by, whatever develops the clip: on, off, or not said where that is one of
/// the two only with a certain decoder.
pub(crate) fn turned_key(clip: Option<&Clip>, m: &Media, s: &RawSettings) -> u64 {
    match transform_of(clip, m) {
        Some(true) => 1,
        Some(false) => 0,
        None if film(s) => 2,
        None => 0,
    }
}

/// How a developed picture is read. Turned ([`turned`]), it is what its settings make of it; otherwise
/// the decoder's picture as it is, taken for Rec. 709 as the reference does. An input LUT (`lut`)
/// wants the log picture itself, and does the turning; a pair the decoder `refused` is not there.
/// `hdr`: for an HDR programme.
pub(crate) fn reading(
    format: RawFormat,
    s: &RawSettings,
    turned: bool,
    refused: &[&str],
    lut: bool,
    hdr: bool,
) -> Option<ColorOverride> {
    let there = !refused.iter().any(|k| matches!(*k, "gamma" | "colorSpace"));
    // (ProRes RAW is developed into the curves its developer has, in no other colour space.)
    let (space, gamma) = match (format, s.gamma.as_str()) {
        (RawFormat::ProresRaw, g @ ("linear" | "cinemadng_log")) => ("rec709", g),
        (RawFormat::ProresRaw, _) => ("rec709", "rec709"),
        (_, g) => (s.color_space.as_str(), g),
    };
    (turned && there && !lut).then(|| meaning(space, gamma, hdr)).flatten()
}

/// [`reading`] of a developed picture's colour.
pub(crate) fn read_as(
    format: RawFormat,
    s: &RawSettings,
    turned: bool,
    refused: &[&str],
    lut: bool,
    hdr: bool,
) -> ColorInfo {
    let color = splice_render::debayer::developed_color();
    reading(format, s, turned, refused, lut, hdr).map_or(color, |r| color.with_override(&r))
}

/// The white balance that makes the place (`u`, `v`: fractions of the picture) of frame `n` grey.
/// CinemaDNG only; it reads the frame's file.
pub fn neutral(m: &Media, path: &Path, n: u64, (u, v): (f64, f64)) -> Result<(f64, f64), String> {
    let src = open_source(m, path, RawFormat::Cinemadng, None, None).map_err(|e| e.to_string())?;
    let Kind::Dng { seq, .. } = &src.kind else {
        return Err("Only CinemaDNG that Splice develops itself gives a white balance from the picture.".into());
    };
    let file = seq.frames.get(n as usize).or(seq.frames.last()).ok_or("The clip has no frames.")?;
    let d = crate::raw::decode_file(file)?;
    let sensor = splice_raw::develop::Sensor::from(&d.meta);
    let rgb = splice_raw::neutral::sample(&d.plane, &sensor, u, v).map_err(|e| e.to_string())?;
    splice_raw::neutral::white_balance(&sensor, rgb).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What is encoded into each curve is what the picture is read with.
    #[test]
    fn every_curve_is_read_back() {
        for gamma in splice_raw::color::GAMMAS {
            for light in [0.0, 0.002, 0.01, 0.09, 0.18, 0.5, 0.9] {
                let code = splice_raw::color::transfer_encode(light, gamma);
                for hdr in [false, true] {
                    let back = match meaning("rec709", gamma, hdr).and_then(|m| m.transfer) {
                        Some(Transfer::Camera(c, _)) => c.decode(code),
                        Some(Transfer::Linear) => code,
                        // (Rec. 709 is, and extended video is a look.)
                        _ => continue,
                    };
                    assert!((back - light).abs() < 1e-6, "{gamma} {light}: {back}");
                }
            }
        }
        assert_eq!(meaning("rec709", "rec709", true), None);
        assert_eq!(meaning("linear", "bmd_extended_video", false), None);
    }

    #[test]
    fn a_decoders_own_list_says_what_is_off() {
        let of = |format, decoder| Facts { format, decoder, camera: None, missing_frames: 0, estimated: Vec::new() };
        let all = ["iso", "exposure", "kelvin", "tint", "colorSpace", "gamma", "highlightRecovery", "debayer"];
        let off = |f: &Facts| all.into_iter().filter(|k| f.off(k).is_some()).collect::<Vec<_>>();
        let red = of(RawFormat::R3d, Decoder::Program(Tool::RedLine));
        assert_eq!(off(&red), ["highlightRecovery"]);
        assert!(red.takes_pair("red_wide_gamut", "log3g10") && !red.takes_pair("arri_wide_gamut_4", "log3g10"));
        let arri = of(RawFormat::Arriraw, Decoder::Program(Tool::ArtCmd));
        assert_eq!(off(&arri), ["exposure", "highlightRecovery"]);
        assert!(arri.takes_pair("arri_wide_gamut_3", "arri_logc3") && !arri.takes_pair("arri_wide_gamut_3", "rec709"));
        assert_eq!(off(&of(RawFormat::StillRaw, Decoder::Program(Tool::DcrawEmu))), ["kelvin", "tint"]);
        let apple = of(RawFormat::ProresRaw, Decoder::ProresRaw);
        assert_eq!(off(&apple), ["colorSpace", "highlightRecovery"]);
        assert!(!apple.takes_pair("rec709", "arri_logc4") && apple.no_picker().is_some());
        for d in [Decoder::Splice, Decoder::Program(Tool::Contract), Decoder::Library("3.0".into())] {
            assert_eq!(off(&of(RawFormat::Braw, d)), [""; 0]);
        }
    }
}
