//! Camera log: the curves and gamuts camera makers publish, and what each input colour of a
//! project (`splice_model::input_color::SPACES`) stands for.
//!
//! Every constant is copied from the document named beside it, and the tests check each curve
//! against the code values the same maker publishes. "ACES" is the Academy's collection of input
//! transforms the makers contributed (github.com/aces-aswf/aces-input-and-colorspaces), used
//! where a maker's own paper is not public.
//!
//! **Light** is scene reflectance: 0.18 is mid grey, 0.9 a white card, 1.0 a perfect diffuser.
//!
//! **Signal.** Most makers define their curve on the recorded code value (10 bits: code / 1023),
//! which in a video-range file is not the decoded signal (code 64 is 0.0 and 940 is 1.0). Others
//! define it on the signal itself. [`Levels`] says which reading a picture needs, so a curve
//! always gets what its document calls `x`.

use serde::Serialize;

use crate::color::{ColorInfo, ColorOverride, Matrix, Primaries, Range, Transfer};

/// A camera's log curve.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
pub enum CameraCurve {
    SLog2,
    SLog3,
    VLog,
    CLog2,
    CLog3,
    NLog,
    FLog,
    FLog2,
    LogC3,
    LogC4,
    AppleLog,
    DLog,
    BmdFilm5,
    /// RED's: what a RAW clip may be developed into.
    Log3G10,
    /// The one Splice itself develops CinemaDNG and ProRes RAW into (`splice_raw::color`).
    DngLog,
    /// No curve: scene light itself, 1 at white. What a RAW clip developed into linear light is
    /// where that is not the light of a display (an HDR programme).
    Scene,
}

/// How a decoded signal (0 at black, 1 at white) becomes the curve's `x`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
pub enum Levels {
    /// `x` is the signal: a curve defined on the signal, or on code values in a full-range file.
    Signal,
    /// `x` is code / 1023 in a video-range file: (876 · signal + 64) / 1023.
    VideoCode,
}

impl Levels {
    /// `x = signal · scale + offset`.
    pub fn scale_offset(self) -> (f64, f64) {
        match self {
            Levels::Signal => (1.0, 0.0),
            Levels::VideoCode => (876.0 / 1023.0, 64.0 / 1023.0),
        }
    }
}

/// log2(10): the logarithmic parts are evaluated as `2^y`.
const L: f64 = std::f64::consts::LOG2_10;

/// A curve's decoding, `x` → light, in the few shapes the makers use.
#[derive(Clone, Copy, Debug)]
enum Decode {
    /// `x ≥ cut`: `k · (2^(p·x + q) − b)`, below it the line `s·x + t`.
    Log { cut: f64, p: f64, q: f64, b: f64, k: f64, s: f64, t: f64 },
    /// Canon: a log mirrored about `m`, `k·(10^(|x − m| / c) − 1)`, with an optional line between
    /// `lo` and `hi`. The two logs are offset by their own middles.
    Mirror { lo: f64, hi: f64, m_lo: f64, m_hi: f64, c: f64, k: f64, s: f64, t: f64 },
    /// Nikon: a cube below the cut, an exponential above it.
    Cube { cut: f64, div: f64, b: f64, p: f64, q: f64 },
    /// Apple: a square root below the cut, flat at `floor` below 0.
    Root { cut: f64, c: f64, floor: f64, p: f64, q: f64, b: f64 },
}

impl CameraCurve {
    pub const ALL: [CameraCurve; 16] = [
        CameraCurve::SLog2,
        CameraCurve::SLog3,
        CameraCurve::VLog,
        CameraCurve::CLog2,
        CameraCurve::CLog3,
        CameraCurve::NLog,
        CameraCurve::FLog,
        CameraCurve::FLog2,
        CameraCurve::LogC3,
        CameraCurve::LogC4,
        CameraCurve::AppleLog,
        CameraCurve::DLog,
        CameraCurve::BmdFilm5,
        CameraCurve::Log3G10,
        CameraCurve::DngLog,
        CameraCurve::Scene,
    ];

    /// The maker defines `x` as the recorded code value (code / 1023), not the video signal.
    pub fn on_code_values(self) -> bool {
        use CameraCurve::{AppleLog, BmdFilm5, DngLog, Log3G10, LogC3, LogC4, Scene};
        !matches!(self, LogC3 | LogC4 | AppleLog | BmdFilm5 | Log3G10 | DngLog | Scene)
    }

    /// The reading a picture of this range needs.
    pub fn levels(self, full_range: bool) -> Levels {
        if self.on_code_values() && !full_range { Levels::VideoCode } else { Levels::Signal }
    }

    fn formula(self) -> Decode {
        match self {
            // Sony, "Technical Summary for S-Gamut3.Cine/S-Log3 and S-Gamut3/S-Log3".
            CameraCurve::SLog3 => {
                const CUT: f64 = 171.2102946929;
                Decode::Log {
                    cut: CUT / 1023.0,
                    p: 1023.0 / 261.5 * L,
                    q: -420.0 / 261.5 * L,
                    b: 0.01 / (0.18 + 0.01),
                    k: 0.18 + 0.01,
                    s: 1023.0 * 0.01125 / (CUT - 95.0),
                    t: -95.0 * 0.01125 / (CUT - 95.0),
                }
            }
            // Sony's S-Log2 input transform in ACES (sony/CSC.Sony.SLog2_SGamut_Daylight): on the
            // video signal of a 10-bit code (black 64, white 940), light as a multiple of a 90 % white.
            CameraCurve::SLog2 => {
                const S: f64 = 1023.0 / 876.0;
                const O: f64 = -64.0 / 876.0;
                Decode::Log {
                    cut: 90.0 / 1023.0,
                    p: S / 0.432699 * L,
                    q: (O - 0.616596 - 0.03) / 0.432699 * L,
                    b: 0.037584,
                    k: 219.0 / 155.0 * 0.9,
                    s: S / 3.53881278538813 * 0.9,
                    t: (O - 0.030001222851889303) / 3.53881278538813 * 0.9,
                }
            }
            // Panasonic, "V-Log/V-Gamut Reference Manual", Rev. 1.0.
            CameraCurve::VLog => Decode::Log {
                cut: 0.181,
                p: L / 0.241514,
                q: -0.598206 / 0.241514 * L,
                b: 0.00873,
                k: 1.0,
                s: 1.0 / 5.6,
                t: -0.125 / 5.6,
            },
            // Canon's C-Log2 input transform in ACES (canon/CSC.Canon.CLog2); light × 0.9.
            CameraCurve::CLog2 => Decode::Mirror {
                lo: 0.092864125,
                hi: 0.092864125,
                m_lo: 0.092864125,
                m_hi: 0.092864125,
                c: 0.24136077,
                k: 0.9 / 87.099375,
                s: 0.0,
                t: 0.0,
            },
            // Canon's C-Log3 input transform in ACES (canon/CSC.Canon.CLog3); light × 0.9.
            CameraCurve::CLog3 => Decode::Mirror {
                lo: 0.097465473,
                hi: 0.15277891,
                m_lo: 0.12783901,
                m_hi: 0.12240537,
                c: 0.36726845,
                k: 0.9 / 14.98325,
                s: 0.9 / 1.9754798,
                t: -0.12512219 / 1.9754798 * 0.9,
            },
            // Nikon, "N-Log Specification Document", 1.0.0 (code values out of 1023).
            CameraCurve::NLog => Decode::Cube {
                cut: 452.0 / 1023.0,
                div: 650.0 / 1023.0,
                b: 0.0075,
                p: 1023.0 / 150.0 * std::f64::consts::LOG2_E,
                q: -619.0 / 150.0 * std::f64::consts::LOG2_E,
            },
            // Fujifilm, "F-Log Data Sheet", Ver. 1.1.
            CameraCurve::FLog => log_c(0.100537775223865, 0.555556, 0.009468, 0.344676, 0.790453, 8.735631, 0.092864),
            // Fujifilm, "F-Log2 Data Sheet", Ver. 1.0.
            CameraCurve::FLog2 => log_c(0.100686685370811, 5.555556, 0.064829, 0.245281, 0.384316, 8.799461, 0.092864),
            // ARRI, "ALEXA Log C Curve: Usage in VFX", exposure values at EI 800.
            CameraCurve::LogC3 => {
                log_c(5.367655 * 0.010591 + 0.092809, 5.555556, 0.052272, 0.247190, 0.385537, 5.367655, 0.092809)
            }
            // ARRI, "ARRI LogC4 Logarithmic Color Space Specification".
            CameraCurve::LogC4 => {
                let (a, b, c, s, t) = log_c4();
                Decode::Log { cut: 0.0, p: 14.0 / b, q: -14.0 * c / b + 6.0, b: 64.0, k: 1.0 / a, s, t }
            }
            // Apple's Apple Log input transform in ACES (apple/CSC.Apple.AppleLog_to_ACES).
            CameraCurve::AppleLog => Decode::Root {
                cut: 47.28711236 * (0.01 + 0.05641088) * (0.01 + 0.05641088),
                c: 47.28711236,
                floor: -0.05641088,
                p: 1.0 / 0.08550479,
                q: -0.69336945 / 0.08550479,
                b: 0.00964052,
            },
            // DJI, "White Paper on D-Log and D-Gamut of DJI Cinema Color System".
            CameraCurve::DLog => Decode::Log {
                cut: 0.14,
                p: 3.89616 * L,
                q: -2.27752 * L,
                b: 0.0108,
                k: 1.0 / 0.9892,
                s: 1.0 / 6.025,
                t: -0.0929 / 6.025,
            },
            // Blackmagic Design's Film Gen 5 input transform in ACES
            // (blackmagic_design/CSC.Blackmagic.BMDFilm_WideGamut_Gen5_to_ACES).
            CameraCurve::BmdFilm5 => {
                const A: f64 = 0.08692876065491224;
                const B: f64 = 0.005494072432257808;
                const C: f64 = 0.5300133392291939;
                const D: f64 = 8.283605932402494;
                const E: f64 = 0.09246575342465753;
                const E2: f64 = std::f64::consts::LOG2_E;
                Decode::Log { cut: D * 0.005 + E, p: E2 / A, q: -C / A * E2, b: B, k: 1.0, s: 1.0 / D, t: -E / D }
            }
            // RED, "White Paper on REDWideGamutRGB and Log3G10".
            CameraCurve::Log3G10 => Decode::Log {
                cut: 0.0,
                p: L / 0.224282,
                q: 0.0,
                b: 1.0 + 0.01 * 155.975327,
                k: 1.0 / 155.975327,
                s: 1.0 / 15.1927,
                t: -0.01,
            },
            CameraCurve::DngLog => Decode::Log {
                cut: 0.0,
                p: 4.0,
                q: 0.0,
                b: 1.0,
                k: 1.0 / 15.0,
                s: 4.0 * std::f64::consts::LN_2 / 15.0,
                t: 0.0,
            },
            // (The line only: no signal reaches the cut.)
            CameraCurve::Scene => Decode::Log { cut: 1e9, p: 0.0, q: 0.0, b: 0.0, k: 0.0, s: 1.0, t: 0.0 },
        }
    }

    /// The light a value of the curve stands for.
    pub fn decode(self, x: f64) -> f64 {
        match self.formula() {
            Decode::Log { cut, p, q, b, k, s, t } => {
                if x >= cut {
                    k * ((p * x + q).exp2() - b)
                } else {
                    s * x + t
                }
            }
            Decode::Mirror { lo, hi, m_lo, m_hi, c, k, s, t } => {
                if x < lo {
                    -k * (10f64.powf((m_lo - x) / c) - 1.0)
                } else if x <= hi && s > 0.0 {
                    s * x + t
                } else {
                    k * (10f64.powf((x - m_hi) / c) - 1.0)
                }
            }
            Decode::Cube { cut, div, b, p, q } => {
                if x < cut {
                    (x / div).powi(3) - b
                } else {
                    (p * x + q).exp2()
                }
            }
            Decode::Root { cut, c, floor, p, q, b } => {
                if x >= cut {
                    (p * x + q).exp2() - b
                } else if x >= 0.0 {
                    (x / c).sqrt() + floor
                } else {
                    floor
                }
            }
        }
    }

    /// WGSL of `camera_light(e) -> light` for one channel of a decoded signal.
    pub fn wgsl(self, levels: Levels) -> String {
        let (scale, offset) = levels.scale_offset();
        // Enough digits for f32 to be the nearest value to the f64.
        let n = |v: f64| format!("f32({v:.12e})");
        let body = match self.formula() {
            Decode::Log { cut, p, q, b, k, s, t } => format!(
                "if (x >= {}) {{ return {} * (exp2({} * x + {}) - {}); }}\n    return {} * x + {};",
                n(cut),
                n(k),
                n(p),
                n(q),
                n(b),
                n(s),
                n(t)
            ),
            Decode::Mirror { lo, hi, m_lo, m_hi, c, k, s, t } => {
                let line = if s > 0.0 {
                    format!("if (x <= {}) {{ return {} * x + {}; }}\n    ", n(hi), n(s), n(t))
                } else {
                    String::new()
                };
                format!(
                    "if (x < {}) {{ return -{} * (exp2(({} - x) * {}) - 1.0); }}\n    {line}return {} * (exp2((x - {}) * {}) - 1.0);",
                    n(lo),
                    n(k),
                    n(m_lo),
                    n(L / c),
                    n(k),
                    n(m_hi),
                    n(L / c)
                )
            }
            Decode::Cube { cut, div, b, p, q } => format!(
                "let c = x / {};\n    if (x < {}) {{ return c * c * c - {}; }}\n    return exp2({} * x + {});",
                n(div),
                n(cut),
                n(b),
                n(p),
                n(q)
            ),
            Decode::Root { cut, c, floor, p, q, b } => format!(
                "if (x >= {}) {{ return exp2({} * x + {}) - {}; }}\n    return sqrt(max(x, 0.0) / {}) + {};",
                n(cut),
                n(p),
                n(q),
                n(b),
                n(c),
                n(floor)
            ),
        };
        format!("fn camera_light(e: f32) -> f32 {{\n    let x = e * {} + {};\n    {body}\n}}\n", n(scale), n(offset))
    }

    /// The brightest light the curve holds (`x` = 1).
    pub fn peak(self) -> f64 {
        self.decode(1.0)
    }

    /// The curve the other way, light → `x`, as the makers publish it for recording. For test
    /// charts; nothing in a picture's path uses it.
    pub fn encode(self, light: f64) -> f64 {
        let y = light;
        let r = y / 0.9;
        match self {
            CameraCurve::SLog3 => {
                if y >= 0.01125 {
                    (420.0 + ((y + 0.01) / (0.18 + 0.01)).log10() * 261.5) / 1023.0
                } else {
                    (y * (171.2102946929 - 95.0) / 0.01125 + 95.0) / 1023.0
                }
            }
            CameraCurve::SLog2 => {
                let v = if r >= 0.0 {
                    0.432699 * (155.0 * r / 219.0 + 0.037584).log10() + 0.616596 + 0.03
                } else {
                    r * 3.53881278538813 + 0.030001222851889303
                };
                (v * 876.0 + 64.0) / 1023.0
            }
            CameraCurve::VLog => {
                if y < 0.01 {
                    5.6 * y + 0.125
                } else {
                    0.241514 * (y + 0.00873).log10() + 0.598206
                }
            }
            CameraCurve::CLog2 => {
                let k = 87.099375;
                if r < 0.0 {
                    -0.24136077 * (1.0 - r * k).log10() + 0.092864125
                } else {
                    0.24136077 * (r * k + 1.0).log10() + 0.092864125
                }
            }
            CameraCurve::CLog3 => {
                let k = 14.98325;
                if r < -0.014 {
                    -0.36726845 * (1.0 - r * k).log10() + 0.12783901
                } else if r <= 0.014 {
                    1.9754798 * r + 0.12512219
                } else {
                    0.36726845 * (r * k + 1.0).log10() + 0.12240537
                }
            }
            CameraCurve::NLog => {
                if y < 0.328 {
                    650.0 * (y + 0.0075).cbrt() / 1023.0
                } else {
                    (150.0 * y.ln() + 619.0) / 1023.0
                }
            }
            CameraCurve::FLog => encode_c(y, 0.00089, 0.555556, 0.009468, 0.344676, 0.790453, 8.735631, 0.092864),
            CameraCurve::FLog2 => encode_c(y, 0.000889, 5.555556, 0.064829, 0.245281, 0.384316, 8.799461, 0.092864),
            CameraCurve::LogC3 => encode_c(y, 0.010591, 5.555556, 0.052272, 0.247190, 0.385537, 5.367655, 0.092809),
            CameraCurve::LogC4 => {
                let (a, b, c, s, t) = log_c4();
                if y >= t { ((a * y + 64.0).log2() - 6.0) / 14.0 * b + c } else { (y - t) / s }
            }
            CameraCurve::AppleLog => {
                if y >= 0.01 {
                    0.08550479 * (y + 0.00964052).log2() + 0.69336945
                } else if y >= -0.05641088 {
                    47.28711236 * (y + 0.05641088) * (y + 0.05641088)
                } else {
                    0.0
                }
            }
            CameraCurve::DLog => {
                if y <= 0.0078 {
                    6.025 * y + 0.0929
                } else {
                    (y * 0.9892 + 0.0108).log10() * 0.256663 + 0.584555
                }
            }
            CameraCurve::BmdFilm5 => {
                if y < 0.005 {
                    8.283605932402494 * y + 0.09246575342465753
                } else {
                    0.08692876065491224 * (y + 0.005494072432257808).ln() + 0.5300133392291939
                }
            }
            CameraCurve::Log3G10 => {
                let v = y + 0.01;
                if v < 0.0 { v * 15.1927 } else { 0.224282 * (v * 155.975327 + 1.0).log10() }
            }
            CameraCurve::DngLog => (y.max(0.0) * 15.0 + 1.0).log2() / 4.0,
            CameraCurve::Scene => y,
        }
    }
}

/// ARRI's and Fujifilm's form: `x > cut`: `(10^((x − d) / c) − b) / a`, else `(x − f) / e`.
fn log_c(cut: f64, a: f64, b: f64, c: f64, d: f64, e: f64, f: f64) -> Decode {
    Decode::Log { cut, p: L / c, q: -d / c * L, b, k: 1.0 / a, s: 1.0 / e, t: -f / e }
}

#[allow(clippy::too_many_arguments)]
fn encode_c(y: f64, cut: f64, a: f64, b: f64, c: f64, d: f64, e: f64, f: f64) -> f64 {
    if y >= cut { c * (a * y + b).log10() + d } else { e * y + f }
}

/// ARRI LogC4's (a, b, c, s, t), as its specification derives them.
fn log_c4() -> (f64, f64, f64, f64, f64) {
    let a = (262144.0 - 16.0) / 117.45;
    let b = (1023.0 - 95.0) / 1023.0;
    let c = 95.0 / 1023.0;
    let slope: f64 = 7.0 - 14.0 * c / b;
    let s = 7.0 * std::f64::consts::LN_2 * slope.exp2() / (a * b);
    let foot: f64 = 14.0 * (-c / b) + 6.0;
    let t = (foot.exp2() - 64.0) / a;
    (a, b, c, s, t)
}

/// A camera's curve and gamut, by input colour id.
pub fn camera(space: &str) -> Option<(CameraCurve, Primaries)> {
    Some(match space {
        "sony-slog2" => (CameraCurve::SLog2, Primaries::SGamut3),
        "sony-slog3" => (CameraCurve::SLog3, Primaries::SGamut3),
        "sony-slog3-cine" => (CameraCurve::SLog3, Primaries::SGamut3Cine),
        "panasonic-vlog" => (CameraCurve::VLog, Primaries::VGamut),
        "canon-clog2" => (CameraCurve::CLog2, Primaries::CinemaGamut),
        "canon-clog2-bt2020" => (CameraCurve::CLog2, Primaries::Bt2020),
        "canon-clog3" => (CameraCurve::CLog3, Primaries::CinemaGamut),
        "canon-clog3-bt2020" => (CameraCurve::CLog3, Primaries::Bt2020),
        // N-Log, F-Log and F-Log2 are recorded in BT.2020 (each maker's document).
        "nikon-nlog" => (CameraCurve::NLog, Primaries::Bt2020),
        "fujifilm-flog" => (CameraCurve::FLog, Primaries::Bt2020),
        "fujifilm-flog2" => (CameraCurve::FLog2, Primaries::Bt2020),
        "arri-logc3" => (CameraCurve::LogC3, Primaries::ArriWideGamut3),
        "arri-logc4" => (CameraCurve::LogC4, Primaries::ArriWideGamut4),
        "apple-log" => (CameraCurve::AppleLog, Primaries::Bt2020),
        "apple-log2" => (CameraCurve::AppleLog, Primaries::AppleWideGamut),
        "dji-dlog" => (CameraCurve::DLog, Primaries::DGamut),
        "blackmagic-film5" => (CameraCurve::BmdFilm5, Primaries::BmdWideGamut5),
        _ => return None,
    })
}

/// A frame's colour read as an input colour: what it replaces of `color` (`None`: an id this
/// version does not know). `full_range`: the original is full range though this file may not be.
///
/// Where the file does not tag its matrix (`color.guessed.matrix`), the input colour states it
/// too: Rec. 2100's for HLG and PQ, BT.709's for the others (what cameras write in Y'CbCr
/// unless they tag another).
pub fn input_override(space: &str, full_range: bool, color: &ColorInfo) -> Option<ColorOverride> {
    let matrix = |m| (color.guessed.matrix && color.matrix != Matrix::Rgb).then_some(m);
    if let Some((curve, gamut)) = camera(space) {
        let levels = curve.levels(full_range || color.range == Range::Full);
        return Some(ColorOverride {
            matrix: matrix(Matrix::Bt709),
            primaries: Some(gamut),
            transfer: Some(Transfer::Camera(curve, levels)),
            ..Default::default()
        });
    }
    let hdr = |t| ColorOverride {
        matrix: matrix(Matrix::Bt2020Ncl),
        primaries: Some(Primaries::Bt2020),
        transfer: Some(t),
        ..Default::default()
    };
    Some(match space {
        "rec709" => ColorOverride {
            matrix: matrix(Matrix::Bt709),
            primaries: Some(Primaries::Bt709),
            transfer: Some(Transfer::Bt709),
            ..Default::default()
        },
        "hlg" => hdr(Transfer::Hlg),
        "pq" => hdr(Transfer::Pq),
        _ => return None,
    })
}

/// The input colour a container's tags name for certain. `tag` looks a metadata key up;
/// `codes` are the stream's FFmpeg primaries and transfer.
///
/// * FFmpeg's own V-Log and V-Gamut codes (both).
/// * ARRI's `com.arri.camera.ColorGammaSxS` = `LOG-C` (ARRI, "Metadata in ARRI camera files",
///   ICI16) at exposure index 800: LogC3 has another curve at every other index.
/// * Blackmagic Design's cameras, in ProRes and in the proxies of their RAW clips: the gamma `filmlog`
///   and the fifth generation of their colour science (each had a curve of its own). They tag the
///   stream Rec. 709 all the same.
pub(crate) fn from_tags(tag: &dyn Fn(&str) -> Option<String>, codes: (i32, i32)) -> Option<&'static str> {
    // AVCOL_PRI_V_GAMUT and AVCOL_TRC_V_LOG (libavutil/pixfmt.h, the extended codes).
    const V_GAMUT: i32 = 256;
    const V_LOG: i32 = 256;
    if codes == (V_GAMUT, V_LOG) {
        return Some("panasonic-vlog");
    }
    let is = |k: &str, v: &str| tag(k).is_some_and(|t| t.trim() == v);
    if is("com.apple.proapps.customgamma", "com.blackmagic-design.camera.filmlog") {
        let fifth =
            tag("com.blackmagic-design.camera.colorScience").is_some_and(|t| t.trim().ends_with("Color Science Gen 5"));
        return fifth.then_some("blackmagic-film5");
    }
    // The ALEXA 35 records LogC4.
    let later = tag("com.arri.camera.CameraModel").is_some_and(|m| m.trim_end().ends_with("35"));
    (is("com.arri.camera.ColorGammaSxS", "LOG-C") && is("com.arri.camera.ExposureIndexAsa", "800") && !later)
        .then_some("arri-logc3")
}

/// The value of an `<Item name="…" value="…"/>` of Sony's clip metadata.
fn sony_item<'a>(xml: &'a str, name: &str) -> Option<&'a str> {
    let at = xml.find(&format!("\"{name}\""))?;
    let start = xml[..at].rfind('<')?;
    let tag = &xml[start..start + xml[start..].find('>')?];
    let value = tag.split_once("value=\"")?.1;
    value.split_once('"').map(|v| v.0)
}

/// The input colour Sony's clip metadata names for certain (the pairs its cameras write).
fn from_sony_xml(xml: &str) -> Option<&'static str> {
    match (sony_item(xml, "CaptureGammaEquation")?, sony_item(xml, "CaptureColorPrimaries")?) {
        ("s-log3-cine" | "s-log3", "s-gamut3-cine") => Some("sony-slog3-cine"),
        ("s-log3", "s-gamut3") => Some("sony-slog3"),
        _ => None,
    }
}

/// What an opened file says it was recorded in, where that is certain; never a guess from the
/// picture.
pub fn recorded_as(path: &std::path::Path, info: &crate::VideoInfo) -> Option<&'static str> {
    info.camera.or_else(|| from_sony_xml(&crate::mov::camera_xml(path)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_certain_tag_names_a_camera() {
        let tags = |gamma: &str, ei: &str, model: &str| {
            let (gamma, ei, model) = (gamma.to_owned(), ei.to_owned(), model.to_owned());
            move |k: &str| match k {
                "com.arri.camera.ColorGammaSxS" => Some(gamma.clone()),
                "com.arri.camera.ExposureIndexAsa" => Some(ei.clone()),
                "com.arri.camera.CameraModel" => Some(model.clone()),
                _ => None,
            }
        };
        assert_eq!(from_tags(&tags("LOG-C", "800", "ARRI ALEXA Mini"), (1, 1)), Some("arri-logc3"));
        assert_eq!(from_tags(&tags("LOG-C", "1600", "ARRI ALEXA Mini"), (1, 1)), None);
        assert_eq!(from_tags(&tags("REC-709", "800", "ARRI ALEXA Mini"), (1, 1)), None);
        assert_eq!(from_tags(&tags("LOG-C", "800", "ARRI ALEXA 35"), (1, 1)), None);
        let film = |gamma: &str, science: &str| {
            let (gamma, science) = (format!("com.blackmagic-design.camera.{gamma}"), science.to_owned());
            from_tags(
                &move |k: &str| match k {
                    "com.apple.proapps.customgamma" => Some(gamma.clone()),
                    "com.blackmagic-design.camera.colorScience" => Some(science.clone()),
                    _ => None,
                },
                (1, 1),
            )
        };
        assert_eq!(film("filmlog", "Blackmagic Cinema Camera 6K, Color Science Gen 5"), Some("blackmagic-film5"));
        assert_eq!(film("filmlog", "Blackmagic Pocket Cinema Camera 4K, Color Science Gen 4"), None);
        assert_eq!(film("filmlog", ""), None);
        assert_eq!(film("video", "Blackmagic Cinema Camera 6K, Color Science Gen 5"), None);
        let none = |_: &str| None;
        assert_eq!(from_tags(&none, (256, 256)), Some("panasonic-vlog"));
        assert_eq!(from_tags(&none, (9, 256)), None);
        assert_eq!(from_tags(&none, (2, 2)), None);
    }

    #[test]
    fn sony_clip_metadata_names_its_log() {
        let xml = |g: &str, p: &str| {
            format!(
                r#"<NonRealTimeMeta><AcquisitionRecord><Group name="CameraUnitMetadataSet"><Item name="CaptureGammaEquation" value="{g}"/><Item value="{p}" name="CaptureColorPrimaries"/></Group></AcquisitionRecord></NonRealTimeMeta>"#
            )
        };
        assert_eq!(from_sony_xml(&xml("s-log3-cine", "s-gamut3-cine")), Some("sony-slog3-cine"));
        assert_eq!(from_sony_xml(&xml("s-log3", "s-gamut3")), Some("sony-slog3"));
        assert_eq!(from_sony_xml(&xml("rec709", "rec709")), None);
        assert_eq!(from_sony_xml(&xml("ex-cine2", "s-gamut3-cine")), None);
        for broken in [
            "",
            "\"CaptureGammaEquation\"",
            "<Item name=\"CaptureGammaEquation\" value=\"",
            "<é\"CaptureGammaEquation\">",
        ] {
            assert_eq!(from_sony_xml(broken), None);
        }
    }

    /// The document is found in the file's own `meta` box, after the media, in both forms, and a
    /// file that lies about its boxes gives nothing.
    #[test]
    fn camera_xml_is_read_from_the_files_meta_box() {
        let boxed = |kind: &[u8; 4], body: &[u8]| {
            let mut v = (body.len() as u32 + 8).to_be_bytes().to_vec();
            v.extend_from_slice(kind);
            v.extend_from_slice(body);
            v
        };
        let xml = boxed(b"xml ", b"\0\0\0\0<NonRealTimeMeta/>\0");
        let hdlr = boxed(b"hdlr", &[0; 24]);
        let dir = std::env::temp_dir().join(format!("splice-camera-xml-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("clip.mp4");
        for full in [true, false] {
            let mut meta = if full { vec![0u8; 4] } else { Vec::new() };
            meta.extend_from_slice(&hdlr);
            meta.extend_from_slice(&xml);
            let mut d = boxed(b"ftyp", b"XAVC");
            d.extend(boxed(b"mdat", &[7; 100]));
            d.extend(boxed(b"meta", &meta));
            std::fs::write(&file, &d).unwrap();
            assert_eq!(crate::mov::camera_xml(&file).as_deref(), Some("<NonRealTimeMeta/>"), "full {full}");
            // Cut short: the last box claims more than is there.
            std::fs::write(&file, &d[..d.len() - 3]).unwrap();
            assert_eq!(crate::mov::camera_xml(&file), None);
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The 10-bit code values each maker publishes for (light, code), and how close (some
    /// documents round to a whole code, some give a percentage).
    #[test]
    fn curves_give_the_code_values_the_makers_publish() {
        // On code / 1023, whole codes.
        let codes: [(CameraCurve, &[(f64, f64)]); 7] = [
            // Sony's Technical Summary, table "S-Log3 / S-Log2 code values".
            (CameraCurve::SLog3, &[(0.0, 95.0), (0.18, 420.0), (0.9, 598.0)]),
            (CameraCurve::SLog2, &[(0.0, 90.0), (0.18, 347.0), (0.9, 582.0)]),
            // Panasonic's manual: 0 %, 18 %, 90 % reflectance.
            (CameraCurve::VLog, &[(0.0, 128.0), (0.18, 433.0), (0.9, 602.0)]),
            // Fujifilm's data sheets.
            (CameraCurve::FLog, &[(0.0, 95.0), (0.18, 470.0), (0.9, 705.0)]),
            (CameraCurve::FLog2, &[(0.0, 95.0), (0.18, 400.0), (0.9, 570.0)]),
            // DJI's white paper.
            (CameraCurve::DLog, &[(0.0, 95.0), (0.18, 408.0), (0.9, 586.0)]),
            // Nikon's Log/RAW Technical Guide: 18 % grey is "around 372".
            (CameraCurve::NLog, &[(0.18, 372.0)]),
        ];
        for (curve, values) in codes {
            for &(light, code) in values {
                let got = curve.encode(light) * 1023.0;
                assert!((got - code).abs() <= 0.75, "{curve:?} {light}: {got}, published {code}");
                // A code is a step of light: the published code reads as that light within one.
                let (a, b) = (curve.decode((code - 1.0) / 1023.0), curve.decode((code + 1.0) / 1023.0));
                assert!(a <= light && light <= b, "{curve:?} code {code}: {a}..{b}, published {light}");
            }
        }
        // Canon's HDR white paper gives 18 % grey as a level: C-Log2 39.8 %, C-Log3 34.3 %.
        for (curve, x) in [(CameraCurve::CLog2, 0.398), (CameraCurve::CLog3, 0.343)] {
            assert!((curve.encode(0.18) - x).abs() < 0.0006, "{curve:?}: {}", curve.encode(0.18));
            assert!((curve.decode(x) - 0.18).abs() < 0.0015, "{curve:?}: {}", curve.decode(x));
        }
        // ARRI: LogC3 at EI 800 puts 18 % at 0.391 and black at 0.0928; LogC4's table has 0 at
        // 0.0929, 18 % at 0.2784 and 469.80 at 1.
        for (curve, light, x, tol) in [
            (CameraCurve::LogC3, 0.18, 0.391, 0.0005),
            (CameraCurve::LogC3, 0.0, 0.0928, 0.0001),
            (CameraCurve::LogC4, 0.0, 0.0929, 0.0001),
            (CameraCurve::LogC4, 0.18, 0.2784, 0.0001),
            (CameraCurve::LogC4, 469.80, 1.0, 0.0001),
        ] {
            assert!((curve.encode(light) - x).abs() < tol, "{curve:?} {light}: {}", curve.encode(light));
            assert!((curve.decode(curve.encode(light)) - light).abs() < 1e-3 * light.max(1.0));
        }
    }

    /// The published recording formula and the published reading formula are each other's
    /// inverse, over all of the light the curve holds (each is written from its own constants).
    #[test]
    fn every_curve_round_trips() {
        for curve in CameraCurve::ALL {
            for i in 0..=2000 {
                let light = (i as f64 / 2000.0).powi(4) * curve.peak();
                let back = curve.decode(curve.encode(light));
                // The makers round their constants: a thousandth, and at the join of the two
                // parts of a curve a little more in absolute terms.
                assert!((back - light).abs() <= light * 2e-3 + 1.5e-4, "{curve:?} {light}: {back}");
            }
            // Always rising, and black is near zero light.
            let mut last = f64::NEG_INFINITY;
            for i in 0..=4096 {
                let v = curve.decode(i as f64 / 4096.0);
                assert!(v >= last - 1e-5, "{curve:?} falls at {i}: {last} to {v}");
                last = last.max(v);
            }
            // (Splice's own log for developed RAW ends at white, and so does light with no curve.)
            let least = if matches!(curve, CameraCurve::DngLog | CameraCurve::Scene) { 0.999 } else { 7.0 };
            assert!(curve.peak() > least, "{curve:?}: {}", curve.peak());
        }
    }

    /// The matrices to Rec. 709 makers print in their documents.
    #[test]
    fn gamuts_give_the_matrices_the_makers_publish() {
        let published = [
            // Panasonic's manual, V-Gamut to BT.709.
            (
                Primaries::VGamut,
                1e-3,
                [[1.806576, -0.695697, -0.110879], [-0.170090, 1.305955, -0.135865], [-0.025206, -0.154468, 1.179674]],
            ),
            // ARRI's Log C paper, ALEXA Wide Gamut to BT.709.
            (
                Primaries::ArriWideGamut3,
                1e-3,
                [[1.617523, -0.537287, -0.080237], [-0.070573, 1.334613, -0.264040], [-0.021102, -0.226954, 1.248056]],
            ),
            // DJI's white paper, D-Gamut to BT.709.
            (
                Primaries::DGamut,
                2e-3,
                [[1.6746, -0.5797, -0.0949], [-0.0981, 1.3340, -0.2359], [-0.0410, -0.2430, 1.2840]],
            ),
        ];
        for (gamut, tol, want) in published {
            let m = gamut.conversion_to(Primaries::Bt709);
            for r in 0..3 {
                for c in 0..3 {
                    assert!((m[r][c] - want[r][c]).abs() < tol, "{gamut:?} [{r}][{c}]: {} for {}", m[r][c], want[r][c]);
                }
            }
        }
        // ARRI's LogC4 specification prints ARRI Wide Gamut 4 to XYZ (as it prints it).
        let m = Primaries::ArriWideGamut4.to_xyz().unwrap();
        #[allow(clippy::excessive_precision)]
        let want = [
            [0.704858320407232064, 0.129760295170463003, 0.115837311473976537],
            [0.254524176404027025, 0.781477732712002049, -0.036001909116029039],
            [0.0, 0.0, 1.089057750759878429],
        ];
        for r in 0..3 {
            for c in 0..3 {
                assert!((m[r][c] - want[r][c]).abs() < 1e-6, "[{r}][{c}]: {} for {}", m[r][c], want[r][c]);
            }
        }
    }

    /// The chromaticities, as the documents print them (a gamut without a published matrix has
    /// nothing else to be checked against).
    #[test]
    fn every_input_colour_of_a_project_is_one_the_engine_reads() {
        let info = ColorInfo::from_raw(
            crate::color::RawColor { space: 2, range: 0, primaries: 2, trc: 2, chroma_location: 0 },
            false,
            false,
            1080,
        );
        for (id, name) in splice_model::input_color::SPACES {
            let o = input_override(id, false, &info).unwrap_or_else(|| panic!("{id} ({name}) is not read"));
            assert!(o.transfer.is_some() && o.primaries.is_some(), "{id}");
            let c = info.with_override(&o);
            // Neutral stays neutral.
            for row in c.primaries.conversion_to(Primaries::Bt709) {
                assert!((row.iter().sum::<f64>() - 1.0).abs() < 1e-6, "{id}: {row:?}");
            }
        }
        assert!(input_override("dji-dlogm", false, &info).is_none());
        // An untagged file gets the matrix that goes with the input colour (Rec. 2100's, or
        // BT.709's for a camera's); a file that tags its own keeps it.
        let tagged = ColorInfo { guessed: Default::default(), ..info };
        for (id, matrix) in [("hlg", Matrix::Bt2020Ncl), ("sony-slog3", Matrix::Bt709), ("rec709", Matrix::Bt709)] {
            assert_eq!(input_override(id, false, &info).unwrap().matrix, Some(matrix), "{id}");
            assert_eq!(input_override(id, false, &tagged).unwrap().matrix, None, "{id}");
        }
    }

    /// Code values are read the same from a video-range and a full-range file, and from a
    /// video-range proxy of a full-range original; ARRI's curve is on the signal in both.
    #[test]
    fn levels_follow_the_makers_definition_of_a_code_value() {
        use CameraCurve::*;
        let x = |curve: CameraCurve, full: bool, signal: f64| {
            let (s, o) = curve.levels(full).scale_offset();
            signal * s + o
        };
        // Code 420 (S-Log3 mid grey).
        assert!((SLog3.decode(x(SLog3, false, (420.0 - 64.0) / 876.0)) - 0.18).abs() < 1e-4);
        assert!((SLog3.decode(x(SLog3, true, 420.0 / 1023.0)) - 0.18).abs() < 1e-4);
        // ARRI: 18 % is 400 of 1023 full range, and 39.1 % of the video signal.
        assert!((LogC3.decode(x(LogC3, false, 0.391)) - 0.18).abs() < 1e-3);
        assert!((LogC3.decode(x(LogC3, true, 400.0 / 1023.0)) - 0.18).abs() < 1e-3);
        let mut info = ColorInfo::from_raw(
            crate::color::RawColor { space: 1, range: 1, primaries: 2, trc: 2, chroma_location: 0 },
            false,
            false,
            1080,
        );
        let read = |c: &ColorInfo, full| input_override("sony-slog3-cine", full, c).unwrap().transfer.unwrap();
        assert_eq!(read(&info, false), Transfer::Camera(SLog3, Levels::VideoCode));
        assert_eq!(read(&info, true), Transfer::Camera(SLog3, Levels::Signal));
        info.range = Range::Full;
        assert_eq!(read(&info, false), Transfer::Camera(SLog3, Levels::Signal));
    }
}
