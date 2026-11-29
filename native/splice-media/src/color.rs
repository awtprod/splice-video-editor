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
            Matrix::Rgb | Matrix::YCgCo => None,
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
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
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
    /// Interprets FFmpeg's colour fields. Unspecified values get the defaults players use:
    /// BT.709 at 720 lines and above, BT.601 below; limited range for Y'CbCr and full for RGB
    /// (and for the JPEG "yuvj" formats); the BT.709 curve.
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
            1 | 6 | 14 | 15 => Transfer::Bt709,
            4 => Transfer::Gamma22,
            5 => Transfer::Gamma28,
            7 => Transfer::Smpte240m,
            8 => Transfer::Linear,
            13 => Transfer::Srgb,
            16 => Transfer::Pq,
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
        ColorInfo { matrix, range, primaries, transfer, chroma_location, guessed }
    }
}
