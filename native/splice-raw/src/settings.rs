//! A clip's RAW settings, validated and filled in as the reference's `normalize_raw_settings`:
//! the format's defaults, overlaid by what the file recorded (`rawDefaults`), overlaid by the
//! clip's own values.

use crate::{Error, Result};

/// The RAW formats Splice recognises.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RawFormat {
    Cinemadng,
    ProresRaw,
    StillRaw,
    CanonCrm,
    Braw,
    R3d,
    Arriraw,
    Nraw,
    Xocn,
}

impl RawFormat {
    pub fn id(self) -> &'static str {
        match self {
            RawFormat::Cinemadng => "cinemadng",
            RawFormat::ProresRaw => "prores_raw",
            RawFormat::StillRaw => "still_raw",
            RawFormat::CanonCrm => "canon_crm",
            RawFormat::Braw => "braw",
            RawFormat::R3d => "r3d",
            RawFormat::Arriraw => "arriraw",
            RawFormat::Nraw => "nraw",
            RawFormat::Xocn => "xocn",
        }
    }

    pub fn from_id(id: &str) -> Option<RawFormat> {
        Some(match id {
            "cinemadng" => RawFormat::Cinemadng,
            "prores_raw" => RawFormat::ProresRaw,
            "still_raw" => RawFormat::StillRaw,
            "canon_crm" => RawFormat::CanonCrm,
            "braw" => RawFormat::Braw,
            "r3d" => RawFormat::R3d,
            "arriraw" => RawFormat::Arriraw,
            "nraw" => RawFormat::Nraw,
            "xocn" => RawFormat::Xocn,
            _ => return None,
        })
    }

    /// The reference's `FORMAT_LABELS`.
    pub fn label(self) -> &'static str {
        match self {
            RawFormat::Cinemadng => "CinemaDNG",
            RawFormat::ProresRaw => "Apple ProRes RAW",
            RawFormat::StillRaw => "a still camera RAW photo",
            RawFormat::CanonCrm => "Canon Cinema RAW Light",
            RawFormat::Braw => "Blackmagic RAW",
            RawFormat::R3d => "RED RAW (R3D)",
            RawFormat::Arriraw => "ARRIRAW",
            RawFormat::Nraw => "Nikon N-RAW",
            RawFormat::Xocn => "Sony X-OCN",
        }
    }

    /// Default colour space and gamma (`FORMAT_DEFAULTS`).
    pub fn defaults(self) -> (&'static str, &'static str) {
        match self {
            RawFormat::Braw => ("bmd_wide_gamut_gen5", "bmd_film_gen5"),
            RawFormat::R3d => ("red_wide_gamut", "log3g10"),
            RawFormat::Arriraw => ("arri_wide_gamut_4", "arri_logc4"),
            _ => ("rec709", "rec709"),
        }
    }
}

/// Debayer quality: the scale of the developed picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Debayer {
    Full,
    Half,
    Quarter,
    Eighth,
}

impl Debayer {
    pub fn scale(self) -> u32 {
        match self {
            Debayer::Full => 1,
            Debayer::Half => 2,
            Debayer::Quarter => 4,
            Debayer::Eighth => 8,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Debayer::Full => "full",
            Debayer::Half => "half",
            Debayer::Quarter => "quarter",
            Debayer::Eighth => "eighth",
        }
    }
    fn parse(s: &str) -> Option<Debayer> {
        Some(match s {
            "full" => Debayer::Full,
            "half" => Debayer::Half,
            "quarter" => Debayer::Quarter,
            "eighth" => Debayer::Eighth,
            _ => return None,
        })
    }
}

/// Settings as a project stores them (every field optional; `splice_model::schema::RawSettings`
/// and the media item's `rawDefaults` map onto this).
#[derive(Clone, Debug, Default, PartialEq, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RawSettingsInput {
    pub decode_using: Option<String>,
    pub iso: Option<f64>,
    pub exposure: Option<f64>,
    pub kelvin: Option<f64>,
    pub tint: Option<f64>,
    pub color_space: Option<String>,
    pub gamma: Option<String>,
    pub highlight_recovery: Option<bool>,
    pub debayer: Option<String>,
    pub debayer_quality: Option<String>,
}

/// Complete, valid settings.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RawSettings {
    /// `camera`: the file's own look (only the colour space, gamma and debayer apply); `clip`:
    /// these values.
    pub decode_using_clip: bool,
    pub iso: i64,
    pub exposure: f64,
    pub kelvin: i64,
    pub tint: f64,
    pub color_space: String,
    pub gamma: String,
    pub highlight_recovery: bool,
    pub debayer: Debayer,
}

fn finite_in(v: f64, lo: f64, hi: f64) -> bool {
    v.is_finite() && (lo..=hi).contains(&v)
}

/// Python's `round(x, n)` closely enough for settings values.
fn round_to(x: f64, digits: i32) -> f64 {
    let m = 10f64.powi(digits);
    (x * m).round_ties_even() / m
}

impl RawSettings {
    /// Normalises `settings` for `format`, over `defaults` (what the file recorded). Errors use
    /// the reference's messages.
    pub fn normalize(
        settings: Option<&RawSettingsInput>,
        format: RawFormat,
        defaults: Option<&RawSettingsInput>,
    ) -> Result<RawSettings> {
        let (cs, g) = format.defaults();
        let mut out = RawSettings {
            decode_using_clip: false,
            iso: 800,
            exposure: 0.0,
            kelvin: 5600,
            tint: 0.0,
            color_space: cs.into(),
            gamma: g.into(),
            highlight_recovery: false,
            debayer: Debayer::Half,
        };
        // Defaults are taken as recorded (not validated), as the reference's.
        if let Some(d) = defaults {
            if let Some(v) = &d.decode_using {
                out.decode_using_clip = v == "clip";
            }
            if let Some(v) = d.iso.filter(|v| v.is_finite()) {
                out.iso = v.round() as i64;
            }
            if let Some(v) = d.exposure.filter(|v| v.is_finite()) {
                out.exposure = v;
            }
            if let Some(v) = d.kelvin.filter(|v| v.is_finite()) {
                out.kelvin = v.round() as i64;
            }
            if let Some(v) = d.tint.filter(|v| v.is_finite()) {
                out.tint = v;
            }
            if let Some(v) = &d.color_space {
                out.color_space = v.clone();
            }
            if let Some(v) = &d.gamma {
                out.gamma = v.clone();
            }
            if let Some(v) = d.highlight_recovery {
                out.highlight_recovery = v;
            }
            if let Some(v) = d.debayer_quality.as_deref().or(d.debayer.as_deref()).and_then(Debayer::parse) {
                out.debayer = v;
            }
        }
        let Some(s) = settings else { return Ok(out) };
        let bad = |m: &str| Error::Unsupported(m.to_owned());
        if let Some(v) = &s.decode_using {
            match v.as_str() {
                "camera" => out.decode_using_clip = false,
                "clip" => out.decode_using_clip = true,
                _ => return Err(bad(&format!("Invalid RAW decodeUsing: '{v}'"))),
            }
        }
        if let Some(v) = s.iso {
            if !finite_in(v, 50.0, 102400.0) {
                return Err(bad("RAW ISO must be between 50 and 102400"));
            }
            out.iso = v.round_ties_even() as i64;
        }
        if let Some(v) = s.exposure {
            if !finite_in(v, -4.0, 4.0) {
                return Err(bad("RAW exposure must be between -4.0 and +4.0 EV"));
            }
            out.exposure = round_to(v, 4);
        }
        if let Some(v) = s.kelvin {
            if !finite_in(v, 2000.0, 15000.0) {
                return Err(bad("RAW white balance Kelvin must be between 2000 and 15000"));
            }
            out.kelvin = v.round_ties_even() as i64;
        }
        if let Some(v) = s.tint {
            if !finite_in(v, -100.0, 100.0) {
                return Err(bad("RAW tint must be between -100 and +100"));
            }
            out.tint = round_to(v, 2);
        }
        if let Some(v) = &s.color_space {
            if !crate::color::COLOR_SPACES.contains(&v.as_str()) {
                return Err(bad(&format!("Unsupported RAW color space: '{v}'")));
            }
            out.color_space = v.clone();
        }
        if let Some(v) = &s.gamma {
            if !crate::color::GAMMAS.contains(&v.as_str()) {
                return Err(bad(&format!("Unsupported RAW gamma: '{v}'")));
            }
            out.gamma = v.clone();
        }
        if let Some(v) = s.highlight_recovery {
            out.highlight_recovery = v;
        }
        if let Some(v) = s.debayer_quality.as_deref().or(s.debayer.as_deref()) {
            out.debayer = Debayer::parse(v).ok_or_else(|| bad(&format!("Unsupported RAW debayer quality: '{v}'")))?;
        }
        Ok(out)
    }

    /// A stable key of everything that changes the developed picture (cache keys).
    pub fn key(&self) -> u64 {
        let text = format!(
            "{}|{}|{}|{}|{}|{}|{}|{}|{}",
            self.decode_using_clip,
            self.iso,
            self.exposure,
            self.kelvin,
            self.tint,
            self.color_space,
            self.gamma,
            self.highlight_recovery,
            self.debayer.name()
        );
        crate::fnv1a(0, text.as_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_overlay_and_validation_match_the_reference() {
        let s = RawSettings::normalize(None, RawFormat::R3d, None).unwrap();
        assert_eq!(
            (s.color_space.as_str(), s.gamma.as_str(), s.iso, s.debayer),
            ("red_wide_gamut", "log3g10", 800, Debayer::Half)
        );
        let d = RawSettingsInput { iso: Some(1600.0), kelvin: Some(4300.0), ..Default::default() };
        let c = RawSettingsInput {
            decode_using: Some("clip".into()),
            exposure: Some(1.23456),
            debayer: Some("full".into()),
            ..Default::default()
        };
        let s = RawSettings::normalize(Some(&c), RawFormat::Cinemadng, Some(&d)).unwrap();
        assert!(s.decode_using_clip);
        assert_eq!((s.iso, s.kelvin, s.exposure, s.debayer), (1600, 4300, 1.2346, Debayer::Full));
        let bad = RawSettingsInput { iso: Some(10.0), ..Default::default() };
        assert_eq!(
            RawSettings::normalize(Some(&bad), RawFormat::Cinemadng, None).unwrap_err().to_string(),
            "RAW ISO must be between 50 and 102400"
        );
        let bad = RawSettingsInput { gamma: Some("srgb".into()), ..Default::default() };
        assert!(RawSettings::normalize(Some(&bad), RawFormat::Cinemadng, None).is_err());
    }
}
