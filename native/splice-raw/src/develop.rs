//! One frame's develop: the clip's settings applied to the frame's metadata (the reference's
//! `decode_plane`, parameter for parameter), and a CPU developer that is the reference
//! algorithm itself, kept as the oracle the GPU debayer is tested against.
//!
//! The pipeline, per sample: subtract the black level of its CFA position and divide by the
//! white − black span; multiply by its colour's white balance gain × exposure gain (2^(EV +
//! BaselineExposure) × ISO / 800); clamp at 0; demosaic (Malvar-He-Cutler 2004 5×5 at full
//! resolution with bilinear borders; one 2×2 superpixel per output pixel at half, quarter and
//! eighth); optional highlight recovery; the camera → working-gamut matrix; then the output
//! curve through its 16-bit table (the value quantised to 1/65535 first, as the reference).

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use crate::color::{WhiteBalance, oetf_lut16, wb_and_matrix};
use crate::dng::{DngMeta, MAX_BASELINE_EXPOSURE, Mat3, cfa_name};
use crate::settings::RawSettings;
use crate::{Error, Result};

/// A Bayer plane: one 16-bit sample per photosite, row-major.
#[derive(Clone, Debug, PartialEq)]
pub struct Plane {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u16>,
}

/// What a sensor plane needs to be developed (a DNG's metadata, or a linear plane from
/// another decoder).
#[derive(Clone, Debug, PartialEq)]
pub struct Sensor {
    pub width: u32,
    pub height: u32,
    pub cfa: [u8; 4],
    pub black: [f64; 4],
    pub white: f64,
    pub cm1: Option<Mat3>,
    pub cm2: Option<Mat3>,
    pub illum1: i64,
    pub illum2: i64,
    pub as_shot_neutral: Option<[f64; 3]>,
    pub baseline_exposure: f64,
    pub kelvin: f64,
    pub tint: f64,
}

impl From<&DngMeta> for Sensor {
    fn from(m: &DngMeta) -> Sensor {
        Sensor {
            width: m.width,
            height: m.height,
            cfa: m.cfa_pattern,
            black: m.black_level,
            white: m.white_level,
            cm1: m.color_matrix_1,
            cm2: m.color_matrix_2,
            illum1: m.calibration_illuminant_1,
            illum2: m.calibration_illuminant_2,
            as_shot_neutral: m.as_shot_neutral,
            baseline_exposure: m.baseline_exposure,
            kelvin: m.kelvin,
            tint: m.tint,
        }
    }
}

/// The 16-bit table of a curve, made once per process.
pub fn lut(gamma: &str) -> Arc<Vec<u16>> {
    static LUTS: OnceLock<Mutex<HashMap<String, Arc<Vec<u16>>>>> = OnceLock::new();
    let map = LUTS.get_or_init(Default::default);
    let mut m = map.lock().unwrap_or_else(|e| e.into_inner());
    m.entry(gamma.to_owned()).or_insert_with(|| Arc::new(oetf_lut16(gamma))).clone()
}

/// A frame's develop parameters.
#[derive(Clone, Debug)]
pub struct Develop {
    pub width: u32,
    pub height: u32,
    /// 1 (full resolution, Malvar-He-Cutler) or 2, 4, 8 (superpixels).
    pub step: u32,
    pub out_width: u32,
    pub out_height: u32,
    /// Colour at each 2×2 position: 0 R, 1 G, 2 B.
    pub cfa: [u8; 4],
    pub black: [f64; 4],
    pub inv_span: [f64; 4],
    /// White balance × exposure gains, R G B.
    pub gains: [f64; 3],
    /// Highlight recovery thresholds, R G B (`None`: off).
    pub highlight: Option<[f64; 3]>,
    pub matrix: Mat3,
    pub gamma: String,
    pub lut: Arc<Vec<u16>>,
}

impl Develop {
    /// Parameters for `sensor` with `settings` at debayer `step` (1, 2, 4 or 8). `name` names
    /// the frame in errors.
    pub fn new(sensor: &Sensor, settings: &RawSettings, step: u32, name: &str) -> Result<Develop> {
        let clip = settings.decode_using_clip;
        let base_iso = 800.0;
        let iso = if clip { settings.iso as f64 } else { base_iso };
        let exposure = if clip { settings.exposure } else { 0.0 };
        let kelvin = if clip { settings.kelvin as f64 } else { sensor.kelvin };
        let tint = if clip { settings.tint } else { sensor.tint };
        let (wb, matrix) = wb_and_matrix(&WhiteBalance {
            cm1: sensor.cm1,
            cm2: sensor.cm2,
            illum1: sensor.illum1,
            illum2: sensor.illum2,
            as_shot_neutral: sensor.as_shot_neutral,
            kelvin,
            tint,
            color_space: &settings.color_space,
            use_as_shot: !clip,
        })
        .ok_or_else(|| Error::Malformed("Singular color matrix in DNG metadata".into()))?;
        let stops =
            (exposure + sensor.baseline_exposure).clamp(-2.0 * MAX_BASELINE_EXPOSURE, 2.0 * MAX_BASELINE_EXPOSURE);
        let exp_gain = 2f64.powf(stops) * (iso.clamp(1.0, 1_000_000.0) / base_iso);
        let usable =
            exp_gain.is_finite() && wb.iter().chain(matrix.iter().flatten()).all(|v| v.is_finite() && v.abs() < 1e6);
        if !usable {
            return Err(Error::Malformed(format!("{name} has a colour matrix or white balance Splice cannot use")));
        }
        if cfa_name(sensor.cfa).is_none() {
            let c = sensor.cfa;
            return Err(Error::Unsupported(format!(
                "{name} has unsupported Bayer CFA pattern: ({}, {}, {}, {})",
                c[0], c[1], c[2], c[3]
            )));
        }
        let (w, h) = (sensor.width, sensor.height);
        let step = match step {
            0 | 1 => 1,
            2 => 2,
            3 | 4 => 4,
            _ => 8,
        };
        let (out_width, out_height) = if step == 1 {
            (w, h)
        } else {
            let side = |n: u32| {
                let mut o = if step > 2 { ((n / step) & !1).max(2) } else { (n / 2).max(2) };
                if o * step > n {
                    o = (n / step).max(1);
                }
                o
            };
            (side(w), side(h))
        };
        let gains = [wb[0] * exp_gain, wb[1] * exp_gain, wb[2] * exp_gain];
        Ok(Develop {
            width: w,
            height: h,
            step,
            out_width,
            out_height,
            cfa: sensor.cfa,
            black: sensor.black,
            inv_span: sensor.black.map(|b| 1.0 / (sensor.white - b).max(1.0)),
            gains,
            highlight: (clip && settings.highlight_recovery).then(|| gains.map(|g| g * 0.995)),
            matrix,
            lut: lut(&settings.gamma),
            gamma: settings.gamma.clone(),
        })
    }

    /// Apple ProRes RAW as the reference develops it (`raw_decode._decode_prores_raw`): FFmpeg
    /// gives no camera colour matrix, so the picture stays camera-native; exposure × ISO and a
    /// white balance relative to 5600 K (clip settings only) are gains in linear light, then
    /// the curve (`linear`, `cinemadng_log`, else Rec.709). No highlight recovery.
    pub fn prores_raw(width: u32, height: u32, cfa: [u8; 4], settings: &RawSettings, step: u32) -> Result<Develop> {
        let gains = prores_raw_gains(settings);
        let gamma = match settings.gamma.as_str() {
            g @ ("linear" | "cinemadng_log") => g,
            _ => "rec709",
        };
        let sensor = Sensor {
            width,
            height,
            cfa,
            black: [0.0; 4],
            white: 65535.0,
            cm1: None,
            cm2: None,
            illum1: 21,
            illum2: 21,
            as_shot_neutral: None,
            baseline_exposure: 0.0,
            kelvin: 5600.0,
            tint: 0.0,
        };
        let neutral = RawSettings { decode_using_clip: false, gamma: gamma.into(), ..settings.clone() };
        let mut d = Develop::new(&sensor, &neutral, step, "ProRes RAW")?;
        d.gains = gains;
        d.highlight = None;
        d.matrix = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
        Ok(d)
    }

    /// Positions (0-3, row-major in the 2×2 repeat) of R, the two Gs and B.
    pub fn positions(&self) -> (usize, usize, usize, usize) {
        let r = self.cfa.iter().position(|&c| c == 0).unwrap_or(0);
        let b = self.cfa.iter().position(|&c| c == 2).unwrap_or(3);
        let mut g = self.cfa.iter().enumerate().filter(|(_, c)| **c == 1).map(|(i, _)| i);
        let g1 = g.next().unwrap_or(1);
        let g2 = g.next().unwrap_or(2);
        (r, g1, g2, b)
    }

    /// Develops `plane` on the CPU into 16-bit RGB (`out_width × out_height × 3`): the
    /// reference algorithm, value for value (in double precision).
    pub fn develop_cpu(&self, plane: &Plane) -> Result<Vec<u16>> {
        let (w, h) = (self.width as usize, self.height as usize);
        if plane.width != self.width || plane.height != self.height || plane.data.len() < w * h {
            return Err(Error::Malformed(format!(
                "a Bayer plane of {}x{} does not match its {}x{} frame",
                plane.width, plane.height, w, h
            )));
        }
        let p = &plane.data;
        let lut = &self.lut;
        let m = self.matrix;
        let encode = |v: [f64; 3], out: &mut Vec<u16>| {
            let [mut r, mut g, mut b] = v.map(|x| x.max(0.0));
            if let Some(clip) = self.highlight {
                [r, g, b] = highlight_recover([r, g, b], clip);
            }
            for row in m {
                let x = row[0] * r + row[1] * g + row[2] * b;
                let i = if x <= 0.0 {
                    0
                } else if x >= 1.0 {
                    65535
                } else {
                    (x * 65535.0 + 0.5) as usize
                };
                out.push(lut[i]);
            }
        };
        let mut out = Vec::with_capacity(self.out_width as usize * self.out_height as usize * 3);
        if self.step > 1 {
            let step = self.step as usize;
            let (rp, g1p, g2p, bp) = self.positions();
            let s = |pos: usize, gain: f64| (self.black[pos], self.inv_span[pos] * gain);
            let (blr, spr) = s(rp, self.gains[0]);
            let (blg1, spg1) = s(g1p, self.gains[1] * 0.5);
            let (blg2, spg2) = s(g2p, self.gains[1] * 0.5);
            let (blb, spb) = s(bp, self.gains[2]);
            let at = |pos: usize, x0: usize, y0: usize| (y0 + (pos >> 1)) * w + x0 + (pos & 1);
            for oy in 0..self.out_height as usize {
                for ox in 0..self.out_width as usize {
                    let (x0, y0) = (ox * step, oy * step);
                    let rv = (p[at(rp, x0, y0)] as f64 - blr) * spr;
                    let gv = (p[at(g1p, x0, y0)] as f64 - blg1) * spg1 + (p[at(g2p, x0, y0)] as f64 - blg2) * spg2;
                    let bv = (p[at(bp, x0, y0)] as f64 - blb) * spb;
                    encode([rv, gv, bv], &mut out);
                }
            }
            return Ok(out);
        }
        // Linearise, then Malvar-He-Cutler.
        let ch = |pos: usize| self.gains[self.cfa[pos] as usize] * self.inv_span[pos];
        let mut lin = vec![0f64; w * h];
        for y in 0..h {
            for x in 0..w {
                let pos = ((y & 1) << 1) | (x & 1);
                lin[y * w + x] = ((p[y * w + x] as f64 - self.black[pos]) * ch(pos)).max(0.0);
            }
        }
        let kinds = self.kinds();
        for y in 0..h {
            for x in 0..w {
                let kind = kinds[((y & 1) << 1) | (x & 1)];
                out_pixel(&lin, w, h, x, y, kind, &mut |v| encode(v, &mut out));
            }
        }
        Ok(out)
    }

    /// The kind of each 2×2 position: 0 R, 1 G on the red row, 2 G on the blue row, 3 B.
    pub fn kinds(&self) -> [u8; 4] {
        let (rp, ..) = self.positions();
        let r_row = rp >> 1;
        let mut k = [0u8; 4];
        for (pos, kind) in k.iter_mut().enumerate() {
            *kind = match self.cfa[pos] {
                0 => 0,
                2 => 3,
                _ if (pos >> 1) == r_row => 1,
                _ => 2,
            };
        }
        k
    }
}

/// Exposure × ISO × white balance gains relative to a 5600 K neutral, for decoders that give
/// camera-native RGB without a colour matrix (the reference's `_gains`).
pub fn prores_raw_gains(s: &RawSettings) -> [f64; 3] {
    use crate::color::{kelvin_tint_to_xyz, mat_vec, xyz_d65_to_gamut};
    let clip = s.decode_using_clip;
    let exposure = if clip { s.exposure } else { 0.0 };
    let iso = if clip { s.iso as f64 } else { 800.0 };
    let (kelvin, tint) = if clip { (s.kelvin as f64, s.tint) } else { (5600.0, 0.0) };
    let gain = 2f64.powf(exposure) * (iso.max(50.0) / 800.0);
    let to709 = xyz_d65_to_gamut("rec709");
    let reference = mat_vec(&to709, kelvin_tint_to_xyz(5600.0, 0.0));
    let current = mat_vec(&to709, kelvin_tint_to_xyz(kelvin, tint));
    let ratio = |c: usize| (reference[c] / current[c].max(1e-4)) / (reference[1] / current[1].max(1e-4));
    [ratio(0) * gain, gain, ratio(2) * gain]
}

/// Highlight recovery (`_highlight_recover_pixel`).
pub fn highlight_recover(v: [f64; 3], clip: [f64; 3]) -> [f64; 3] {
    let [r, g, b] = v;
    let (cr, cg, cb) = (r >= clip[0], g >= clip[1], b >= clip[2]);
    let n = cr as u32 + cg as u32 + cb as u32;
    if n == 0 {
        return v;
    }
    if n == 3 {
        let m = r.max(g).max(b);
        return [m, m, m];
    }
    let unclipped = (if cr { 0.0 } else { r }) + (if cg { 0.0 } else { g }) + (if cb { 0.0 } else { b });
    let avg = unclipped / (3 - n) as f64;
    let target = r.max(g).max(b).max(avg);
    let mix = if n == 1 { 0.65 } else { 0.85 };
    [r + (target - r) * mix, g + (target - g) * mix, b + (target - b) * mix]
}

fn out_pixel(lin: &[f64], w: usize, h: usize, x: usize, y: usize, kind: u8, emit: &mut dyn FnMut([f64; 3])) {
    let idx = y * w + x;
    let c = lin[idx];
    let interior = y >= 2 && y + 3 <= h && x >= 2 && x + 3 <= w;
    let (rv, gv, bv);
    if interior {
        let (l1, r1, u1, d1) = (lin[idx - 1], lin[idx + 1], lin[idx - w], lin[idx + w]);
        let (l2, r2, u2, d2) = (lin[idx - 2], lin[idx + 2], lin[idx - 2 * w], lin[idx + 2 * w]);
        let (ul, ur, dl, dr) = (lin[idx - w - 1], lin[idx - w + 1], lin[idx + w - 1], lin[idx + w + 1]);
        let cross = (4.0 * c + 2.0 * (u1 + d1 + l1 + r1) - (u2 + d2 + l2 + r2)) * 0.125;
        let diag = (6.0 * c + 2.0 * (ul + ur + dl + dr) - 1.5 * (u2 + d2 + l2 + r2)) * 0.125;
        let horiz = (5.0 * c + 4.0 * (l1 + r1) - (ul + ur + dl + dr + l2 + r2) + 0.5 * (u2 + d2)) * 0.125;
        let vert = (5.0 * c + 4.0 * (u1 + d1) - (ul + ur + dl + dr + u2 + d2) + 0.5 * (l2 + r2)) * 0.125;
        (rv, gv, bv) = match kind {
            0 => (c, cross, diag),
            3 => (diag, cross, c),
            1 => (horiz, c, vert),
            _ => (vert, c, horiz),
        };
    } else {
        let xm = if x > 0 { x - 1 } else { x + 1 };
        let xp = if x + 1 < w { x + 1 } else { x - 1 };
        let ym = (if y > 0 { y - 1 } else { y + 1 }) * w;
        let yp = (if y + 1 < h { y + 1 } else { y - 1 }) * w;
        let row = y * w;
        let plus = 0.25 * (lin[row + xm] + lin[row + xp] + lin[ym + x] + lin[yp + x]);
        let cross = 0.25 * (lin[ym + xm] + lin[ym + xp] + lin[yp + xm] + lin[yp + xp]);
        let horiz = 0.5 * (lin[row + xm] + lin[row + xp]);
        let vert = 0.5 * (lin[ym + x] + lin[yp + x]);
        (rv, gv, bv) = match kind {
            0 => (c, plus, cross),
            3 => (cross, plus, c),
            1 => (horiz, c, vert),
            _ => (vert, c, horiz),
        };
    }
    emit([rv, gv, bv]);
}
