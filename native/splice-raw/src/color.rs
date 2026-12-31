//! Camera colour science, ported number for number from the reference (`raw_bayer.py`):
//! Kelvin and tint to CIE XYZ, DNG ColorMatrix interpolation by inverse temperature,
//! AsShotNeutral to Kelvin and tint, white balance gains with the camera → working-gamut
//! matrix (Bradford adaptation, rows normalised so neutral stays neutral), and the output
//! transfer curves.

use crate::dng::Mat3;

/// Standard EXIF/DNG CalibrationIlluminant temperatures.
pub fn illuminant_kelvin(code: i64) -> Option<f64> {
    Some(match code {
        1 | 4 | 9 => 5500.0,
        2 => 4200.0,
        3 | 17 => 2856.0,
        10 => 6500.0,
        11 => 7500.0,
        18 => 4874.0,
        19 => 6774.0,
        20 => 5503.0,
        21 => 6504.0,
        22 => 7504.0,
        23 => 5003.0,
        24 => 3200.0,
        _ => return None,
    })
}

pub const XYZ_D50: [f64; 3] = [0.96422, 1.0, 0.82521];
pub const XYZ_D65: [f64; 3] = [0.95047, 1.0, 1.08883];

const BRADFORD: Mat3 = [[0.8951, 0.2664, -0.1614], [-0.7502, 1.7135, 0.0367], [0.0389, -0.0685, 1.0296]];
const BRADFORD_INV: Mat3 =
    [[0.9869929, -0.1470543, 0.1599627], [0.4323053, 0.5183603, 0.0492912], [-0.0085287, 0.0400428, 0.9684867]];

/// The sRGB/Rec.709 D50 → camera matrix used when a DNG has no ColorMatrix1.
pub const DEFAULT_COLOR_MATRIX_D50: Mat3 =
    [[3.1338561, -1.6168667, -0.4906146], [-0.9787684, 1.9161415, 0.0334540], [0.0719453, -0.2289914, 1.4052427]];

/// CIE XYZ (D65) → working gamut, by the settings' colour space name.
pub fn xyz_d65_to_gamut(name: &str) -> Mat3 {
    match name {
        "rec2020" => [
            [1.7166512, -0.3556708, -0.2533663],
            [-0.6666844, 1.6164812, 0.0157685],
            [0.0176399, -0.0427706, 0.9421031],
        ],
        "bmd_wide_gamut_gen5" => [
            [1.8663820, -0.5183970, -0.2346100],
            [-0.6003420, 1.3781490, 0.1767320],
            [-0.0024520, 0.0864000, 0.8369430],
        ],
        "red_wide_gamut" => [
            [1.3728210, -0.2140170, -0.1588040],
            [-0.5621350, 1.4418190, 0.1203160],
            [0.0680800, -0.1304300, 1.0623500],
        ],
        "arri_wide_gamut_3" => [
            [1.7890660, -0.4825340, -0.2000760],
            [-0.6398490, 1.3964000, 0.1944320],
            [-0.0415320, 0.0823350, 0.8788680],
        ],
        "arri_wide_gamut_4" => [
            [1.6175230, -0.5372870, -0.0802370],
            [-0.0705730, 1.3346130, -0.2640400],
            [-0.0211020, -0.2269540, 1.2480560],
        ],
        // rec709, linear and anything else.
        _ => [
            [3.2404542, -1.5371385, -0.4985314],
            [-0.9692660, 1.8760108, 0.0415560],
            [0.0556434, -0.2040259, 1.0572252],
        ],
    }
}

pub fn mat_vec(m: &Mat3, v: [f64; 3]) -> [f64; 3] {
    [
        m[0][0] * v[0] + m[0][1] * v[1] + m[0][2] * v[2],
        m[1][0] * v[0] + m[1][1] * v[1] + m[1][2] * v[2],
        m[2][0] * v[0] + m[2][1] * v[1] + m[2][2] * v[2],
    ]
}

pub fn mat_mul(a: &Mat3, b: &Mat3) -> Mat3 {
    let mut out = [[0.0; 3]; 3];
    for (r, row) in out.iter_mut().enumerate() {
        for (c, v) in row.iter_mut().enumerate() {
            *v = a[r][0] * b[0][c] + a[r][1] * b[1][c] + a[r][2] * b[2][c];
        }
    }
    out
}

/// The inverse, or `None` for a singular matrix (the reference's "Singular color matrix").
pub fn mat_inv(m: &Mat3) -> Option<Mat3> {
    let [[a, b, c], [d, e, f], [g, h, i]] = *m;
    let det = a * (e * i - f * h) - b * (d * i - f * g) + c * (d * h - e * g);
    if det.abs() < 1e-12 || !det.is_finite() {
        return None;
    }
    let inv = 1.0 / det;
    Some([
        [(e * i - f * h) * inv, (c * h - b * i) * inv, (b * f - c * e) * inv],
        [(f * g - d * i) * inv, (a * i - c * g) * inv, (c * d - a * f) * inv],
        [(d * h - e * g) * inv, (b * g - a * h) * inv, (a * e - b * d) * inv],
    ])
}

fn bradford_adapt(src: [f64; 3], dst: [f64; 3]) -> Mat3 {
    let s = mat_vec(&BRADFORD, src);
    let d = mat_vec(&BRADFORD, dst);
    let scale =
        [[d[0] / s[0].max(1e-9), 0.0, 0.0], [0.0, d[1] / s[1].max(1e-9), 0.0], [0.0, 0.0, d[2] / s[2].max(1e-9)]];
    mat_mul(&BRADFORD_INV, &mat_mul(&scale, &BRADFORD))
}

/// Planckian locus chromaticity (Kim et al. cubic spline), 2000-15000 K.
pub fn locus_xy(t: f64) -> (f64, f64) {
    if t <= 4000.0 {
        let x = -0.2661239e9 / t.powi(3) - 0.2343589e6 / t.powi(2) + 0.8776956e3 / t + 0.179910;
        let y = -1.1063814 * x.powi(3) - 1.34811020 * x.powi(2) + 2.18555832 * x - 0.20219683;
        (x, y)
    } else {
        let x = if t <= 7000.0 {
            -4.6070e9 / t.powi(3) + 2.9678e6 / t.powi(2) + 0.09911e3 / t + 0.244063
        } else {
            -2.0064e9 / t.powi(3) + 1.9018e6 / t.powi(2) + 0.24748e3 / t + 0.237040
        };
        (x, -3.000 * x * x + 2.870 * x - 0.275)
    }
}

/// Correlated colour temperature (2000-15000 K) and tint (−100 to +100) → CIE XYZ, Y = 1.
pub fn kelvin_tint_to_xyz(kelvin: f64, tint: f64) -> [f64; 3] {
    let t = kelvin.clamp(2000.0, 15000.0);
    let (mut x, mut y) = locus_xy(t);
    if tint != 0.0 {
        // Perpendicular to the locus in CIE 1960 UCS: + magenta, − green.
        let denom = -2.0 * x + 12.0 * y + 3.0;
        let mut u = 4.0 * x / denom;
        let mut v = 6.0 * y / denom;
        let t2 = if t < 14950.0 { (t + 50.0).min(15000.0) } else { t - 50.0 };
        let (x2, y2) = locus_xy(t2);
        let d2 = -2.0 * x2 + 12.0 * y2 + 3.0;
        let du = 4.0 * x2 / d2 - u;
        let dv = 6.0 * y2 / d2 - v;
        let mut norm = du.hypot(dv);
        if norm == 0.0 {
            norm = 1.0;
        }
        let sign = if t2 > t { 1.0 } else { -1.0 };
        let (mut nx, mut ny) = (-sign * dv / norm, sign * du / norm);
        if ny < 0.0 {
            (nx, ny) = (-nx, -ny);
        }
        let duv = tint.clamp(-100.0, 100.0) * 0.0003;
        u = (u + nx * duv).clamp(0.05, 0.65);
        v = (v + ny * duv).clamp(0.05, 0.55);
        let uv_denom = 2.0 * u - 8.0 * v + 4.0;
        if uv_denom > 1e-6 {
            x = 3.0 * u / uv_denom;
            y = 2.0 * v / uv_denom;
        }
    }
    let y = y.max(0.05);
    [x / y, 1.0, ((1.0 - x - y) / y).max(0.01)]
}

/// XYZ → camera matrix for a white balance, interpolated by inverse temperature (DNG spec).
pub fn interpolate_color_matrix(cm1: Option<Mat3>, cm2: Option<Mat3>, illum1: i64, illum2: i64, kelvin: f64) -> Mat3 {
    let Some(cm1) = cm1 else { return DEFAULT_COLOR_MATRIX_D50 };
    let Some(cm2) = cm2 else { return cm1 };
    let t1 = illuminant_kelvin(illum1).unwrap_or(2856.0);
    let t2 = illuminant_kelvin(illum2).unwrap_or(6504.0);
    if (t1 - t2).abs() < 1.0 {
        return cm1;
    }
    let inv_t = 1.0 / kelvin.clamp(2000.0, 15000.0);
    let (inv1, inv2) = (1.0 / t1, 1.0 / t2);
    let alpha = ((inv_t - inv1) / (inv2 - inv1)).clamp(0.0, 1.0);
    let mut out = [[0.0; 3]; 3];
    for r in 0..3 {
        for c in 0..3 {
            out[r][c] = cm1[r][c] * (1.0 - alpha) + cm2[r][c] * alpha;
        }
    }
    out
}

/// Python's `round(x, ndigits)` for the values used here (half to even at the last digit is
/// not reproduced; the inputs are never exact halves in practice).
fn round_to(x: f64, digits: i32) -> f64 {
    let m = 10f64.powi(digits);
    (x * m).round() / m
}

/// Kelvin and tint estimated from AsShotNeutral (McCamy CCT, six iterations), or 5600 K, 0.
pub fn as_shot_to_kelvin_tint(
    neutral: Option<[f64; 3]>,
    cm1: Option<Mat3>,
    cm2: Option<Mat3>,
    illum1: i64,
    illum2: i64,
) -> (f64, f64) {
    let Some(n) = neutral else { return (5600.0, 0.0) };
    let n = n.map(|v| v.max(1e-5));
    let mut kelvin = 5600.0;
    let mut xyz = XYZ_D65;
    for _ in 0..6 {
        let cm = interpolate_color_matrix(cm1, cm2, illum1, illum2, kelvin);
        let Some(inv) = mat_inv(&cm) else { return (5600.0, 0.0) };
        xyz = mat_vec(&inv, n);
        let total = xyz[0] + xyz[1] + xyz[2];
        if total <= 1e-6 || !total.is_finite() {
            return (5600.0, 0.0);
        }
        let (x, y) = (xyz[0] / total, xyz[1] / total);
        let nn = if (0.1858 - y).abs() > 1e-6 { (x - 0.3320) / (0.1858 - y) } else { 0.0 };
        let est = 449.0 * nn.powi(3) + 3525.0 * nn.powi(2) + 6823.3 * nn + 5520.33;
        // Python's max(2000, min(15000, nan)) is 15000.
        kelvin = if est.is_nan() { 15000.0 } else { est.clamp(2000.0, 15000.0) };
    }
    let total = xyz[0] + xyz[1] + xyz[2];
    let (x, y) = (xyz[0] / total, xyz[1] / total);
    let (lx, ly) = locus_xy(kelvin);
    let (d1, d2) = (-2.0 * x + 12.0 * y + 3.0, -2.0 * lx + 12.0 * ly + 3.0);
    let (v1, v2) = (6.0 * y / d1.max(1e-6), 6.0 * ly / d2.max(1e-6));
    let tint = ((v1 - v2) / 0.0003).clamp(-100.0, 100.0);
    let tint = if tint.is_nan() { 0.0 } else { tint };
    (kelvin.round_ties_even(), round_to(tint, 1))
}

/// What white balance and gamut a frame develops with.
pub struct WhiteBalance<'a> {
    pub cm1: Option<Mat3>,
    pub cm2: Option<Mat3>,
    pub illum1: i64,
    pub illum2: i64,
    pub as_shot_neutral: Option<[f64; 3]>,
    pub kelvin: f64,
    pub tint: f64,
    pub color_space: &'a str,
    /// Use AsShotNeutral (decode using camera metadata) when the file has it.
    pub use_as_shot: bool,
}

/// `(white balance gains, camera → working matrix)` (`compute_wb_and_matrix`); `None` when a
/// colour matrix is singular.
pub fn wb_and_matrix(w: &WhiteBalance<'_>) -> Option<([f64; 3], Mat3)> {
    let (xyz_wb, cam_to_xyz, neutral) = match w.as_shot_neutral.filter(|_| w.use_as_shot) {
        Some(n) => {
            let n = n.map(|v| v.max(1e-5));
            let (est_k, _) = as_shot_to_kelvin_tint(Some(n), w.cm1, w.cm2, w.illum1, w.illum2);
            let xyz_to_cam = interpolate_color_matrix(w.cm1, w.cm2, w.illum1, w.illum2, est_k);
            let cam_to_xyz = mat_inv(&xyz_to_cam)?;
            let wb = mat_vec(&cam_to_xyz, n);
            let xyz_wb = if wb[1] > 1e-6 { [wb[0] / wb[1], 1.0, wb[2] / wb[1]] } else { XYZ_D65 };
            (xyz_wb, cam_to_xyz, n)
        }
        None => {
            let xyz_wb = kelvin_tint_to_xyz(w.kelvin, w.tint);
            let xyz_to_cam = interpolate_color_matrix(w.cm1, w.cm2, w.illum1, w.illum2, w.kelvin);
            let cam_to_xyz = mat_inv(&xyz_to_cam)?;
            let neutral = mat_vec(&xyz_to_cam, xyz_wb).map(|v| v.max(1e-4));
            (xyz_wb, cam_to_xyz, neutral)
        }
    };
    let wb = [neutral[1] / neutral[0], 1.0, neutral[1] / neutral[2]];
    let diag = [[neutral[0] / neutral[1], 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, neutral[2] / neutral[1]]];
    let balanced_to_xyz = mat_mul(&cam_to_xyz, &diag);
    let adapt = bradford_adapt(xyz_wb, XYZ_D65);
    let full = mat_mul(&xyz_d65_to_gamut(w.color_space), &mat_mul(&adapt, &balanced_to_xyz));
    let mut rows = full;
    for row in &mut rows {
        let s = row[0] + row[1] + row[2];
        if s.abs() > 1e-6 {
            *row = [row[0] / s, row[1] / s, row[2] / s];
        }
    }
    Some((wb, rows))
}

/// The output transfer curves (OETFs) by the settings' gamma name; linear light in, signal
/// 0-1 out (clipped).
pub fn transfer_encode(value: f64, gamma: &str) -> f64 {
    let v = if value < 0.0 || value.is_nan() { 0.0 } else { value };
    let clip = |o: f64| o.clamp(0.0, 1.0);
    let rec709 = |v: f64| {
        if v >= 1.0 {
            1.0
        } else if v < 0.018 {
            4.5 * v
        } else {
            1.099 * v.powf(0.45) - 0.099
        }
    };
    match gamma {
        "linear" => v.min(1.0),
        "cinemadng_log" => ((v * 15.0 + 1.0).log2() / 4.0).min(1.0),
        "bmd_film_gen5" => {
            let (a, b, c, d, e, cut) = (
                0.08692876065491224,
                0.005494072432257808,
                0.5300133392291939,
                8.283605932402494,
                0.09246575342465753,
                0.005,
            );
            clip(if v < cut { d * v + e } else { a * (v + b).ln() + c })
        }
        "bmd_extended_video" => {
            if v >= 1.0 {
                1.0
            } else if v > 0.0 {
                (1.15 * v) / (v + 0.15)
            } else {
                0.0
            }
        }
        "log3g10" => {
            let (a, b, c, g) = (0.224282, 155.975327, 0.01, 15.1927);
            let x = v + c;
            clip(if x < 0.0 { x * g } else { a * (x * b + 1.0).log10() })
        }
        "arri_logc3" => {
            let (cut, a, b, c, d, e, f) = (0.010591, 5.555556, 0.052272, 0.247190, 0.385537, 5.367655, 0.092809);
            clip(if v > cut { c * (a * v + b).log10() + d } else { e * v + f })
        }
        "arri_logc4" => {
            let a = (2f64.powi(18) - 16.0) / 117.45;
            let b = (1023.0 - 95.0) / 1023.0;
            let c = 95.0 / 1023.0;
            let s = (7.0 * 2f64.ln() * 2f64.powf(7.0 - 14.0 * c / b)) / (a * b);
            let t = (2f64.powf(14.0 * (-c / b) + 6.0) - 64.0) / a;
            clip(if v < t { (v - t) / s } else { ((a * v + 64.0).log2() - 6.0) / 14.0 * b + c })
        }
        _ => rec709(v),
    }
}

/// The 65,536-entry 16-bit table of a curve (`_oetf_lut16`): linear code → signal code.
pub fn oetf_lut16(gamma: &str) -> Vec<u16> {
    (0..65536u32)
        .map(|i| {
            let o = transfer_encode(i as f64 / 65535.0, gamma) * 65535.0;
            // Python's round(): half to even.
            let r = o.round_ties_even();
            r.clamp(0.0, 65535.0) as u16
        })
        .collect()
}

pub const COLOR_SPACES: [&str; 7] =
    ["rec709", "linear", "rec2020", "bmd_wide_gamut_gen5", "red_wide_gamut", "arri_wide_gamut_3", "arri_wide_gamut_4"];
pub const GAMMAS: [&str; 8] =
    ["rec709", "linear", "cinemadng_log", "bmd_film_gen5", "bmd_extended_video", "log3g10", "arri_logc3", "arri_logc4"];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn neutral_stays_neutral_and_warmer_kelvin_raises_red() {
        let base = WhiteBalance {
            cm1: None,
            cm2: None,
            illum1: 21,
            illum2: 21,
            as_shot_neutral: None,
            kelvin: 5600.0,
            tint: 0.0,
            color_space: "rec709",
            use_as_shot: false,
        };
        let (wb, m) = wb_and_matrix(&base).unwrap();
        for row in m {
            assert!((row.iter().sum::<f64>() - 1.0).abs() < 1e-9);
        }
        let (wb_hot, _) = wb_and_matrix(&WhiteBalance { kelvin: 8500.0, ..base }).unwrap();
        assert!(wb_hot[0] / wb_hot[2] > wb[0] / wb[2]);
        assert_eq!(oetf_lut16("rec709")[65535], 65535);
        assert_eq!(oetf_lut16("linear")[1234], 1234);
    }
}
