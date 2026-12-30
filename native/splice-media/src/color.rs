//! Colour metadata carried with every decoded frame (ITU-T H.273 code points).

use serde::Serialize;

/// The matrix that turns Y'CbCr into R'G'B'.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
pub enum Range {
    /// "TV" / narrow / video range: 16-235 luma, 16-240 chroma at 8 bits.
    Limited,
    /// "PC" / full range.
    Full,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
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
    /// Sony S-Gamut and S-Gamut3 (the same primaries).
    SGamut3,
    SGamut3Cine,
    /// Panasonic V-Gamut.
    VGamut,
    /// Canon Cinema Gamut.
    CinemaGamut,
    /// ARRI Wide Gamut 3 (ALEXA Wide Gamut) and 4.
    ArriWideGamut3,
    ArriWideGamut4,
    /// DJI D-Gamut.
    DGamut,
    AppleWideGamut,
    /// Blackmagic Wide Gamut Gen 5.
    BmdWideGamut5,
    /// REDWideGamutRGB.
    RedWideGamut,
    Unknown,
}

impl Primaries {
    /// CIE 1931 xy of red, green, blue and white (ITU-T H.273). `None` for XYZ and unknown.
    pub fn chromaticities(self) -> Option<[[f64; 2]; 4]> {
        const D65: [f64; 2] = [0.3127, 0.3290];
        const C: [f64; 2] = [0.310, 0.316];
        Some(match self {
            Primaries::Bt709 => [[0.640, 0.330], [0.300, 0.600], [0.150, 0.060], D65],
            Primaries::Bt470m => [[0.67, 0.33], [0.21, 0.71], [0.14, 0.08], C],
            Primaries::Bt470bg => [[0.64, 0.33], [0.29, 0.60], [0.15, 0.06], D65],
            Primaries::Smpte170m | Primaries::Smpte240m => [[0.630, 0.340], [0.310, 0.595], [0.155, 0.070], D65],
            Primaries::Film => [[0.681, 0.319], [0.243, 0.692], [0.145, 0.049], C],
            Primaries::Bt2020 => [[0.708, 0.292], [0.170, 0.797], [0.131, 0.046], D65],
            Primaries::DciP3 => [[0.680, 0.320], [0.265, 0.690], [0.150, 0.060], [0.314, 0.351]],
            Primaries::DisplayP3 => [[0.680, 0.320], [0.265, 0.690], [0.150, 0.060], D65],
            Primaries::Ebu3213 => [[0.630, 0.340], [0.295, 0.605], [0.155, 0.077], D65],
            // Sony, "Technical Summary for S-Gamut3.Cine/S-Log3 and S-Gamut3/S-Log3".
            Primaries::SGamut3 => [[0.730, 0.280], [0.140, 0.855], [0.100, -0.050], D65],
            Primaries::SGamut3Cine => [[0.766, 0.275], [0.225, 0.800], [0.089, -0.087], D65],
            // Panasonic, "V-Log/V-Gamut Reference Manual", Rev. 1.0.
            Primaries::VGamut => [[0.730, 0.280], [0.165, 0.840], [0.100, -0.030], D65],
            // Canon's input transforms in ACES (canon/CSC.Canon.CLog2_CGamut_to_ACES).
            Primaries::CinemaGamut => [[0.740, 0.270], [0.170, 1.140], [0.080, -0.100], D65],
            // ARRI, "ALEXA Log C Curve: Usage in VFX".
            Primaries::ArriWideGamut3 => [[0.6840, 0.3130], [0.2210, 0.8480], [0.0861, -0.1020], D65],
            // ARRI, "ARRI LogC4 Logarithmic Color Space Specification".
            Primaries::ArriWideGamut4 => [[0.7347, 0.2653], [0.1424, 0.8576], [0.0991, -0.0308], D65],
            // DJI, "White Paper on D-Log and D-Gamut of DJI Cinema Color System".
            Primaries::DGamut => [[0.71, 0.31], [0.21, 0.88], [0.09, -0.08], D65],
            // Apple's input transform in ACES (apple/CSC.Apple.AppleLog2_to_ACES).
            Primaries::AppleWideGamut => [[0.725, 0.301], [0.221, 0.814], [0.068, -0.076], D65],
            // Blackmagic Design's in ACES (blackmagic_design/CSC.Blackmagic.BMDFilm_WideGamut_Gen5_to_ACES).
            Primaries::BmdWideGamut5 => {
                [[0.7177215, 0.3171181], [0.2280410, 0.8615690], [0.1005841, -0.0820452], [0.3127170, 0.3290312]]
            }
            // RED, "White Paper on REDWideGamutRGB and Log3G10".
            Primaries::RedWideGamut => [[0.780308, 0.304253], [0.121595, 1.493994], [0.095612, -0.084589], D65],
            Primaries::Xyz | Primaries::Unknown => return None,
        })
    }

    /// Linear RGB in these primaries → CIE XYZ (Y of white = 1).
    pub fn to_xyz(self) -> Option<[[f64; 3]; 3]> {
        let [r, g, b, w] = self.chromaticities()?;
        let xyz = |c: [f64; 2]| [c[0] / c[1], 1.0, (1.0 - c[0] - c[1]) / c[1]];
        let (r, g, b, w) = (xyz(r), xyz(g), xyz(b), xyz(w));
        let m = [[r[0], g[0], b[0]], [r[1], g[1], b[1]], [r[2], g[2], b[2]]];
        let s = mul_vec(invert(m)?, w);
        Some([
            [m[0][0] * s[0], m[0][1] * s[1], m[0][2] * s[2]],
            [m[1][0] * s[0], m[1][1] * s[1], m[1][2] * s[2]],
            [m[2][0] * s[0], m[2][1] * s[1], m[2][2] * s[2]],
        ])
    }

    /// The 3×3 matrix taking linear light in `self` to linear light in `to`, with a Bradford
    /// adaptation when their white points differ. The identity when either side has no
    /// chromaticities (XYZ, unknown) or they are the same.
    pub fn conversion_to(self, to: Primaries) -> [[f64; 3]; 3] {
        const IDENTITY: [[f64; 3]; 3] = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
        if self == to {
            return IDENTITY;
        }
        let (Some(a), Some(b), Some(ca), Some(cb)) =
            (self.to_xyz(), to.to_xyz(), self.chromaticities(), to.chromaticities())
        else {
            return IDENTITY;
        };
        let Some(b_inv) = invert(b) else { return IDENTITY };
        let adapt = bradford(ca[3], cb[3]).unwrap_or(IDENTITY);
        mul(b_inv, mul(adapt, a))
    }
}

fn mul(a: [[f64; 3]; 3], b: [[f64; 3]; 3]) -> [[f64; 3]; 3] {
    let mut m = [[0.0; 3]; 3];
    for (i, row) in m.iter_mut().enumerate() {
        for (j, v) in row.iter_mut().enumerate() {
            *v = (0..3).map(|k| a[i][k] * b[k][j]).sum();
        }
    }
    m
}

fn mul_vec(a: [[f64; 3]; 3], v: [f64; 3]) -> [f64; 3] {
    [0, 1, 2].map(|i| a[i][0] * v[0] + a[i][1] * v[1] + a[i][2] * v[2])
}

fn invert(m: [[f64; 3]; 3]) -> Option<[[f64; 3]; 3]> {
    let det = m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1]) - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
        + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0]);
    if det.abs() < 1e-12 {
        return None;
    }
    let c = |a: usize, b: usize, c: usize, d: usize| m[a][b] * m[c][d] - m[a][d] * m[c][b];
    Some([
        [c(1, 1, 2, 2) / det, -c(0, 1, 2, 2) / det, c(0, 1, 1, 2) / det],
        [-c(1, 0, 2, 2) / det, c(0, 0, 2, 2) / det, -c(0, 0, 1, 2) / det],
        [c(1, 0, 2, 1) / det, -c(0, 0, 2, 1) / det, c(0, 0, 1, 1) / det],
    ])
}

/// Bradford chromatic adaptation from white `from` to white `to` (xy), in XYZ.
fn bradford(from: [f64; 2], to: [f64; 2]) -> Option<[[f64; 3]; 3]> {
    const B: [[f64; 3]; 3] = [[0.8951, 0.2664, -0.1614], [-0.7502, 1.7135, 0.0367], [0.0389, -0.0685, 1.0296]];
    let xyz = |c: [f64; 2]| [c[0] / c[1], 1.0, (1.0 - c[0] - c[1]) / c[1]];
    let (s, d) = (mul_vec(B, xyz(from)), mul_vec(B, xyz(to)));
    let scale = [[d[0] / s[0], 0.0, 0.0], [0.0, d[1] / s[1], 0.0], [0.0, 0.0, d[2] / s[2]]];
    Some(mul(invert(B)?, mul(scale, B)))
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
    /// A camera's log curve ([`crate::camera`]): no stream tag means it, a project chooses it.
    Camera(crate::camera::CameraCurve, crate::camera::Levels),
}

impl Transfer {
    pub fn is_hdr(self) -> bool {
        matches!(self, Transfer::Pq | Transfer::Hlg)
    }
    pub fn is_camera(self) -> bool {
        matches!(self, Transfer::Camera(..))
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
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize)]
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
    /// Of a picture that was turned ([`crate::upright`]); no file says so.
    Right,
    TopRight,
    BottomRight,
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
            ChromaLocation::Right => (1.0, 0.5),
            ChromaLocation::TopRight => (1.0, 0.0),
            ChromaLocation::BottomRight => (1.0, 1.0),
        }
    }

    /// The one of these offsets (each 0, 0.5 or 1).
    pub(crate) fn at((x, y): (f32, f32)) -> ChromaLocation {
        let third = |v: f32| (v * 2.0) as u8;
        match (third(x), third(y)) {
            (0, 0) => ChromaLocation::TopLeft,
            (0, 1) => ChromaLocation::Left,
            (0, _) => ChromaLocation::BottomLeft,
            (1, 0) => ChromaLocation::Top,
            (1, 1) => ChromaLocation::Center,
            (1, _) => ChromaLocation::Bottom,
            (_, 0) => ChromaLocation::TopRight,
            (_, 1) => ChromaLocation::Right,
            _ => ChromaLocation::BottomRight,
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

    /// The codes [`ColorInfo::from_raw`] reads as this colour (2, unspecified, for a value no
    /// stream can carry).
    pub(crate) fn codes(&self) -> RawColor {
        RawColor {
            space: match self.matrix {
                Matrix::Rgb => 0,
                Matrix::Bt709 => 1,
                Matrix::Fcc => 4,
                Matrix::Bt601 => 6,
                Matrix::Smpte240m => 7,
                Matrix::YCgCo => 8,
                Matrix::Bt2020Ncl => 9,
                Matrix::Bt2020Cl => 10,
                Matrix::Unsupported(c) => i32::from(c),
            },
            range: if self.range == Range::Full { 2 } else { 1 },
            primaries: match self.primaries {
                Primaries::Bt709 => 1,
                Primaries::Bt470m => 4,
                Primaries::Bt470bg => 5,
                Primaries::Smpte170m => 6,
                Primaries::Smpte240m => 7,
                Primaries::Film => 8,
                Primaries::Bt2020 => 9,
                Primaries::Xyz => 10,
                Primaries::DciP3 => 11,
                Primaries::DisplayP3 => 12,
                Primaries::Ebu3213 => 22,
                _ => 2,
            },
            trc: match self.transfer {
                Transfer::Bt709 => 1,
                Transfer::Gamma22 => 4,
                Transfer::Gamma28 => 5,
                Transfer::Smpte240m => 7,
                Transfer::Linear => 8,
                Transfer::Log100 => 9,
                Transfer::Log316 => 10,
                Transfer::Srgb => 13,
                Transfer::Pq => 16,
                Transfer::Smpte428 => 17,
                Transfer::Hlg => 18,
                #[allow(unreachable_patterns)]
                _ => 2,
            },
            chroma_location: 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_colour_reads_back_from_its_codes() {
        for code in 0..24 {
            let raw = RawColor { space: code, range: 1 + code % 2, primaries: code, trc: code, chroma_location: 0 };
            let c = ColorInfo::from_raw(raw, false, false, 1080);
            let back = ColorInfo { guessed: c.guessed, ..ColorInfo::from_raw(c.codes(), false, false, 100) };
            assert_eq!(back, c, "code {code}");
        }
    }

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

    /// BT.709 → BT.2020 against ITU-R BT.2087's published matrix, and the round trip.
    #[test]
    fn primaries_conversion_matches_bt2087() {
        let m = Primaries::Bt709.conversion_to(Primaries::Bt2020);
        let want = [[0.6274, 0.3293, 0.0433], [0.0691, 0.9195, 0.0114], [0.0164, 0.0880, 0.8956]];
        for i in 0..3 {
            for j in 0..3 {
                assert!((m[i][j] - want[i][j]).abs() < 1e-4, "{m:?}");
            }
        }
        let back = mul(Primaries::Bt2020.conversion_to(Primaries::Bt709), m);
        for (i, row) in back.iter().enumerate() {
            for (j, v) in row.iter().enumerate() {
                assert!((v - if i == j { 1.0 } else { 0.0 }).abs() < 1e-9);
            }
        }
        assert_eq!(Primaries::Unknown.conversion_to(Primaries::Bt709)[0], [1.0, 0.0, 0.0]);
        // Rows sum to 1: white stays white (D65 to D65, and DCI white adapted to D65).
        for p in [Primaries::Smpte170m, Primaries::Bt470bg, Primaries::DisplayP3, Primaries::DciP3, Primaries::Bt2020] {
            for row in p.conversion_to(Primaries::Bt709) {
                assert!((row.iter().sum::<f64>() - 1.0).abs() < 1e-6, "{p:?}");
            }
        }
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
