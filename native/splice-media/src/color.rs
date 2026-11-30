//! Colour metadata carried with every decoded frame (ITU-T H.273 code points).

use serde::Serialize;

/// The matrix that turns Y'CbCr into R'G'B'.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum Matrix {
    /// The samples are already R'G'B' (identity).
    Rgb,
    Bt601,
    Bt709,
    Bt2020Ncl,
    /// BT.2020 constant luminance: decoded as non-constant (logged).
    Bt2020Cl,
    Smpte240m,
    Fcc,
    YCgCo,
    /// A tagged matrix this engine cannot convert (H.273 code: SMPTE ST 2085, chromaticity-
    /// derived, ICtCp, IPT-C2, YCgCo-R). The renderer refuses such frames rather than guess.
    Unsupported(u8),
}

impl Matrix {
    /// (Kr, Kb) luma coefficients. `Rgb` and `YCgCo` have none.
    pub fn coefficients(self) -> Option<(f64, f64)> {
        match self {
            Matrix::Bt601 => Some((0.299, 0.114)),
            Matrix::Bt709 => Some((0.2126, 0.0722)),
            Matrix::Bt2020Ncl | Matrix::Bt2020Cl => Some((0.2627, 0.0593)),
            Matrix::Smpte240m => Some((0.212, 0.087)),
            Matrix::Fcc => Some((0.30, 0.11)),
            Matrix::Rgb | Matrix::YCgCo | Matrix::Unsupported(_) => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum Range {
    /// "TV" / narrow / video range: 16-235 luma, 16-240 chroma at 8 bits.
    Limited,
    /// "PC" / full range.
    Full,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum Primaries {
    Bt709,
    Bt470m,
    Bt470bg,
    Smpte170m,
    Smpte240m,
    Film,
    Bt2020,
    Xyz,
    DciP3,
    DisplayP3,
    Ebu3213,
    Unknown,
}

/// The transfer characteristic (the curve the signal was encoded with).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
pub enum Transfer {
    /// BT.709 / BT.601 / BT.2020 SDR camera curve (H.273 1, 6, 14, 15).
    Bt709,
    Gamma22,
    Gamma28,
    Smpte240m,
    Linear,
    Srgb,
    /// SMPTE ST 2084 (PQ).
    Pq,
    /// ARIB STD-B67 (HLG).
    Hlg,
    /// Logarithmic, 100:1 range (H.273 9).
    Log100,
    /// Logarithmic, 100·√10:1 range (H.273 10).
    Log316,
    /// SMPTE ST 428-1 (DCDM, γ 2.6 with the 52.37/48 scale; H.273 17).
    Smpte428,
}

impl Transfer {
    pub fn is_hdr(self) -> bool {
        matches!(self, Transfer::Pq | Transfer::Hlg)
    }
}

/// Colour metadata of a frame, after defaults for unspecified values are applied.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct ColorInfo {
    pub matrix: Matrix,
    pub range: Range,
    pub primaries: Primaries,
    pub transfer: Transfer,
    /// Chroma siting (H.273 / AVChromaLocation).
    pub chroma_location: ChromaLocation,
    /// Which of the values above were not in the stream and were guessed.
    pub guessed: Guessed,
    /// Which of the values above were set by a [`ColorOverride`] instead of the stream.
    pub overridden: Guessed,
}

/// Per-source colour override (the reference app's `media.colorMatrix`, extended to range,
/// primaries and transfer). Each `Some` replaces what the stream says or what would be guessed.
///
/// Importing a reference-app project: the reference reads every untagged source as BT.601
/// unless `media.colorMatrix` says otherwise, while this engine guesses BT.709 for untagged
/// sources of 720 lines or more (see `docs/native/architecture.md`, "Decisions and deliberate
/// divergences from the reference"). To keep an existing project's look, the importer sets
/// `matrix: Some(Matrix::Bt601)` for every source without a matrix tag and without a
/// `media.colorMatrix`, and the matching `matrix` for sources that have one. Sources tagged
/// SMPTE 240M or FCC also need `Some(Matrix::Bt601)` for parity: the reference maps those tags
/// to BT.601, this engine uses their own coefficients.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct ColorOverride {
    pub matrix: Option<Matrix>,
    pub range: Option<Range>,
    pub primaries: Option<Primaries>,
    pub transfer: Option<Transfer>,
}

impl ColorOverride {
    pub fn is_empty(&self) -> bool {
        *self == ColorOverride::default()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Guessed {
    pub matrix: bool,
    pub range: bool,
    pub primaries: bool,
    pub transfer: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum ChromaLocation {
    /// MPEG-2/H.264 4:2:0 default: horizontally co-sited, vertically centred.
    Left,
    Center,
    TopLeft,
    Top,
    BottomLeft,
    Bottom,
}

impl ChromaLocation {
    /// Offsets of the chroma sample from the top-left luma sample of its block, in luma
    /// samples, divided by the subsampling factor: (0, 0) is co-sited, (0.5, ...) centred.
    pub fn offsets(self) -> (f32, f32) {
        match self {
            ChromaLocation::Left => (0.0, 0.5),
            ChromaLocation::Center => (0.5, 0.5),
            ChromaLocation::TopLeft => (0.0, 0.0),
            ChromaLocation::Top => (0.5, 0.0),
            ChromaLocation::BottomLeft => (0.0, 1.0),
            ChromaLocation::Bottom => (0.5, 1.0),
        }
    }
}

/// Raw AVColor* integers as stored in an AVFrame.
#[derive(Clone, Copy, Debug)]
pub struct RawColor {
    pub space: i32,
    pub range: i32,
    pub primaries: i32,
    pub trc: i32,
    pub chroma_location: i32,
}

impl ColorInfo {
    /// Applies a per-source override.
    pub fn with_override(mut self, o: &ColorOverride) -> ColorInfo {
        if let Some(m) = o.matrix {
            self.matrix = m;
            self.guessed.matrix = false;
            self.overridden.matrix = true;
        }
        if let Some(r) = o.range {
            self.range = r;
            self.guessed.range = false;
            self.overridden.range = true;
        }
        if let Some(p) = o.primaries {
            self.primaries = p;
            self.guessed.primaries = false;
            self.overridden.primaries = true;
        }
        if let Some(t) = o.transfer {
            self.transfer = t;
            self.guessed.transfer = false;
            self.overridden.transfer = true;
        }
        self
    }

    /// Interprets FFmpeg's colour fields. Unspecified values get the industry defaults:
    /// BT.709 at 720 lines and above, BT.601 below (a deliberate divergence from the reference
    /// app, which reads every untagged source as BT.601; see [`ColorOverride`]); limited range
    /// for Y'CbCr and full for RGB (and for the JPEG "yuvj" formats); the BT.709 curve.
    ///
    /// Tagged SMPTE 240M and FCC matrices use their own H.273 coefficients.
    pub fn from_raw(raw: RawColor, is_rgb: bool, jpeg_range: bool, height: u32) -> ColorInfo {
        let mut guessed = Guessed::default();
        let hd = height >= 720;
        let matrix = if is_rgb {
            Matrix::Rgb
        } else {
            match raw.space {
                0 => Matrix::Rgb,
                1 => Matrix::Bt709,
                4 => Matrix::Fcc,
                5 | 6 => Matrix::Bt601,
                7 => Matrix::Smpte240m,
                8 => Matrix::YCgCo,
                9 => Matrix::Bt2020Ncl,
                10 => Matrix::Bt2020Cl,
                c @ 11..=17 => Matrix::Unsupported(c as u8),
                _ => {
                    guessed.matrix = true;
                    if hd { Matrix::Bt709 } else { Matrix::Bt601 }
                }
            }
        };
        let range = match raw.range {
            1 => Range::Limited,
            2 => Range::Full,
            _ => {
                guessed.range = true;
                if is_rgb || jpeg_range { Range::Full } else { Range::Limited }
            }
        };
        let primaries = match raw.primaries {
            1 => Primaries::Bt709,
            4 => Primaries::Bt470m,
            5 => Primaries::Bt470bg,
            6 => Primaries::Smpte170m,
            7 => Primaries::Smpte240m,
            8 => Primaries::Film,
            9 => Primaries::Bt2020,
            10 => Primaries::Xyz,
            11 => Primaries::DciP3,
            12 => Primaries::DisplayP3,
            22 => Primaries::Ebu3213,
            _ => {
                guessed.primaries = true;
                match matrix {
                    Matrix::Bt2020Ncl | Matrix::Bt2020Cl => Primaries::Bt2020,
                    Matrix::Bt601 if !hd => Primaries::Smpte170m,
                    _ => Primaries::Bt709,
                }
            }
        };
        let transfer = match raw.trc {
            // 11 (IEC 61966-2-4, xvYCC) and 12 (BT.1361 extended gamut) are the BT.709 curve
            // inside [0, 1]; their extensions below 0 and above 1 differ slightly (the shader
            // mirrors the curve about 0).
            1 | 6 | 11 | 12 | 14 | 15 => Transfer::Bt709,
            4 => Transfer::Gamma22,
            5 => Transfer::Gamma28,
            7 => Transfer::Smpte240m,
            8 => Transfer::Linear,
            9 => Transfer::Log100,
            10 => Transfer::Log316,
            13 => Transfer::Srgb,
            16 => Transfer::Pq,
            17 => Transfer::Smpte428,
            18 => Transfer::Hlg,
            _ => {
                guessed.transfer = true;
                if is_rgb && !hd { Transfer::Srgb } else { Transfer::Bt709 }
            }
        };
        if matrix == Matrix::Bt2020Cl {
            log::warn!("BT.2020 constant-luminance matrix is decoded as non-constant luminance");
        }
        let chroma_location = match raw.chroma_location {
            2 => ChromaLocation::Center,
            3 => ChromaLocation::TopLeft,
            4 => ChromaLocation::Top,
            5 => ChromaLocation::BottomLeft,
            6 => ChromaLocation::Bottom,
            _ => ChromaLocation::Left,
        };
        ColorInfo { matrix, range, primaries, transfer, chroma_location, guessed, overridden: Guessed::default() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn untagged() -> RawColor {
        RawColor { space: 2, range: 0, primaries: 2, trc: 2, chroma_location: 0 }
    }

    #[test]
    fn untagged_hd_is_709_and_sd_is_601() {
        for (h, m) in [
            (480, Matrix::Bt601),
            (576, Matrix::Bt601),
            (719, Matrix::Bt601),
            (720, Matrix::Bt709),
            (1080, Matrix::Bt709),
            (2160, Matrix::Bt709),
        ] {
            let c = ColorInfo::from_raw(untagged(), false, false, h);
            assert_eq!(c.matrix, m, "{h} lines");
            assert!(c.guessed.matrix);
            assert_eq!(c.range, Range::Limited);
        }
        // A tag always wins over the guess.
        let tagged = RawColor { space: 1, ..untagged() };
        assert_eq!(ColorInfo::from_raw(tagged, false, false, 576).matrix, Matrix::Bt709);
        let tagged = RawColor { space: 6, ..untagged() };
        assert_eq!(ColorInfo::from_raw(tagged, false, false, 1080).matrix, Matrix::Bt601);
    }

    #[test]
    fn override_replaces_tag_and_guess() {
        let o = ColorOverride { matrix: Some(Matrix::Bt601), range: Some(Range::Full), ..Default::default() };
        let c = ColorInfo::from_raw(untagged(), false, false, 1080).with_override(&o);
        assert_eq!((c.matrix, c.range), (Matrix::Bt601, Range::Full));
        assert!(!c.guessed.matrix && c.overridden.matrix && c.overridden.range && !c.overridden.transfer);
        let tagged = RawColor { space: 9, trc: 16, ..untagged() };
        let o = ColorOverride { matrix: Some(Matrix::Bt709), transfer: Some(Transfer::Hlg), ..Default::default() };
        let c = ColorInfo::from_raw(tagged, false, false, 2160).with_override(&o);
        assert_eq!((c.matrix, c.transfer), (Matrix::Bt709, Transfer::Hlg));
        assert_eq!(
            ColorInfo::from_raw(tagged, false, false, 2160).with_override(&ColorOverride::default()).matrix,
            Matrix::Bt2020Ncl
        );
    }

    #[test]
    fn smpte240m_and_fcc_use_their_own_coefficients() {
        let c = ColorInfo::from_raw(RawColor { space: 7, ..untagged() }, false, false, 1080);
        assert_eq!(c.matrix, Matrix::Smpte240m);
        assert_eq!(c.matrix.coefficients(), Some((0.212, 0.087)));
        let c = ColorInfo::from_raw(RawColor { space: 4, ..untagged() }, false, false, 480);
        assert_eq!(c.matrix, Matrix::Fcc);
        assert_eq!(c.matrix.coefficients(), Some((0.30, 0.11)));
        assert!(!c.guessed.matrix);
        assert_ne!(Matrix::Smpte240m.coefficients(), Matrix::Bt601.coefficients());
    }

    #[test]
    fn tagged_transfers_are_not_guesses() {
        for (code, t) in [
            (9, Transfer::Log100),
            (10, Transfer::Log316),
            (11, Transfer::Bt709),
            (12, Transfer::Bt709),
            (17, Transfer::Smpte428),
        ] {
            let c = ColorInfo::from_raw(RawColor { trc: code, ..untagged() }, false, false, 1080);
            assert_eq!(c.transfer, t, "trc {code}");
            assert!(!c.guessed.transfer, "trc {code}");
        }
        assert!(ColorInfo::from_raw(untagged(), false, false, 1080).guessed.transfer);
        let c = ColorInfo::from_raw(RawColor { space: 14, ..untagged() }, false, false, 1080);
        assert_eq!(c.matrix, Matrix::Unsupported(14));
    }
}
