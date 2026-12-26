//! The white balance picker: what temperature and tint make a place of the picture grey, reckoned
//! from the sensor's own values there. It needs the camera's colour matrix, so it is for CinemaDNG.

use crate::color::{interpolate_color_matrix, kelvin_tint_to_xyz, mat_vec};
use crate::develop::{Plane, Sensor};

/// Why a place gives no white balance.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unfit {
    /// Outside the picture.
    Outside,
    /// The sensor is full there: what colour it was is lost.
    Clipped,
    Dark,
    /// No temperature and tint in range makes it grey.
    Coloured,
    /// The file has no colour matrix.
    NoMatrix,
}

impl std::fmt::Display for Unfit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Unfit::Outside => "Click inside the clip's picture.",
            Unfit::Clipped => {
                "It is too bright there: the sensor holds no colour any more. Click a grey that is not white."
            }
            Unfit::Dark => "It is too dark there to read a colour. Click a brighter grey.",
            Unfit::Coloured => "That is no grey: no white balance makes it one. Click something neutral.",
            Unfit::NoMatrix => {
                "The file has no colour matrix of its camera, so a white balance cannot be reckoned from the picture."
            }
        })
    }
}

/// The sensor's mean red, green and blue about a place (`u`, `v`: fractions of the picture), black
/// taken off, 1 being white.
pub fn sample(plane: &Plane, sensor: &Sensor, u: f64, v: f64) -> Result<[f64; 3], Unfit> {
    let (w, h) = (plane.width as usize, plane.height as usize);
    if !(0.0..=1.0).contains(&u) || !(0.0..=1.0).contains(&v) || w < 2 || h < 2 || plane.data.len() < w * h {
        return Err(Unfit::Outside);
    }
    // Squares of 2×2 photosites, a hundredth of the picture's height across.
    let (nx, ny) = (w / 2, h / 2);
    let r = (h / 400).clamp(1, 16);
    let at = |f: f64, n: usize| ((f * n as f64) as usize).min(n - 1);
    let (cx, cy) = (at(u, nx), at(v, ny));
    let (mut sum, mut count, mut full, mut all) = ([0.0f64; 3], [0u32; 3], 0u32, 0u32);
    for y in cy.saturating_sub(r)..=(cy + r).min(ny - 1) {
        for x in cx.saturating_sub(r)..=(cx + r).min(nx - 1) {
            for pos in 0..4 {
                let raw = f64::from(plane.data[(2 * y + (pos >> 1)) * w + 2 * x + (pos & 1)]);
                let black = sensor.black[pos];
                let value = (raw - black) / (sensor.white - black).max(1.0);
                let c = usize::from(sensor.cfa[pos]).min(2);
                sum[c] += value;
                count[c] += 1;
                all += 1;
                full += u32::from(value >= 0.98);
            }
        }
    }
    if full * 20 > all {
        return Err(Unfit::Clipped);
    }
    let mean = [0, 1, 2].map(|c| sum[c] / f64::from(count[c].max(1)));
    if mean.iter().any(|m| *m < 0.0015) { Err(Unfit::Dark) } else { Ok(mean) }
}

/// The temperature and tint the developer's own white balance turns `rgb` (as [`sample`] gives it)
/// grey with: the way back from [`crate::color::wb_and_matrix`], found by trying.
pub fn white_balance(sensor: &Sensor, rgb: [f64; 3]) -> Result<(f64, f64), Unfit> {
    if sensor.cm1.is_none() {
        return Err(Unfit::NoMatrix);
    }
    let want = [(rgb[0] / rgb[1]).ln(), (rgb[2] / rgb[1]).ln()];
    // (By the inverse of the temperature: a step of it looks the same everywhere.)
    let off = |mired: f64, tint: f64| {
        let kelvin = 1e6 / mired;
        let m = interpolate_color_matrix(sensor.cm1, sensor.cm2, sensor.illum1, sensor.illum2, kelvin);
        let n = mat_vec(&m, kelvin_tint_to_xyz(kelvin, tint)).map(|v| v.max(1e-4));
        ((n[0] / n[1]).ln() - want[0]).hypot((n[2] / n[1]).ln() - want[1])
    };
    let (low, high) = (1e6 / 15_000.0, 1e6 / 2000.0);
    let at = |m: f64, t: f64| {
        let (m, t) = (m.clamp(low, high), t.clamp(-100.0, 100.0));
        (off(m, t), m, t)
    };
    let nearer = |a: (f64, f64, f64), b: (f64, f64, f64)| if b.0 < a.0 { b } else { a };
    let grid = (0..=60).flat_map(|i| (-10..=10).map(move |j| (f64::from(i) / 60.0, f64::from(j) * 10.0)));
    let mut best = grid.map(|(m, t)| at(low + (high - low) * m, t)).fold((f64::MAX, low, 0.0), nearer);
    let (mut dm, mut dt) = ((high - low) / 60.0, 10.0);
    while dm > 0.005 {
        let around =
            [(1.0, 0.0), (-1.0, 0.0), (0.0, 1.0), (0.0, -1.0), (1.0, 1.0), (-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0)];
        let next = around.into_iter().map(|(a, b)| at(best.1 + a * dm, best.2 + b * dt)).fold(best, nearer);
        if next.0 < best.0 {
            best = next;
        } else {
            (dm, dt) = (dm / 2.0, dt / 2.0);
        }
    }
    // (Two parts in a hundred between the colours are not seen.)
    if best.0 > 0.02 { Err(Unfit::Coloured) } else { Ok(((1e6 / best.1).round(), (best.2 * 10.0).round() / 10.0)) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::color::{WhiteBalance, wb_and_matrix};

    fn sensor() -> Sensor {
        Sensor {
            width: 64,
            height: 48,
            cfa: [0, 1, 1, 2],
            black: [256.0; 4],
            white: 4095.0,
            cm1: Some([[1.0, -0.36, -0.1], [-0.42, 1.25, 0.18], [-0.06, 0.2, 0.55]]),
            cm2: Some([[0.8, -0.2, -0.08], [-0.45, 1.3, 0.16], [-0.1, 0.22, 0.65]]),
            illum1: 17,
            illum2: 21,
            as_shot_neutral: None,
            baseline_exposure: 0.0,
            kelvin: 5600.0,
            tint: 0.0,
        }
    }

    /// The sensor's values of a grey of level `y` in the light of `kelvin` and `tint`.
    fn grey(s: &Sensor, kelvin: f64, tint: f64, y: f64) -> [f64; 3] {
        let w = WhiteBalance {
            cm1: s.cm1,
            cm2: s.cm2,
            illum1: s.illum1,
            illum2: s.illum2,
            as_shot_neutral: None,
            kelvin,
            tint,
            color_space: "rec709",
            use_as_shot: false,
        };
        wb_and_matrix(&w).unwrap().0.map(|gain| y / gain)
    }

    fn plane(s: &Sensor, rgb: [f64; 3]) -> Plane {
        let at = |i: usize| {
            let (x, y) = (i % 64, i / 64);
            let c = usize::from(s.cfa[(y & 1) * 2 + (x & 1)]);
            (256.0 + rgb[c] * (4095.0 - 256.0)).round() as u16
        };
        Plane { width: 64, height: 48, data: (0..64 * 48).map(at).collect() }
    }

    #[test]
    fn a_grey_gives_the_light_it_stood_in() {
        let s = sensor();
        for (k, t) in [(2400.0, 0.0), (3200.0, 12.0), (4300.0, -20.0), (5600.0, 0.0), (7500.0, 30.0), (12_000.0, -8.0)]
        {
            let rgb = sample(&plane(&s, grey(&s, k, t, 0.3)), &s, 0.5, 0.5).unwrap();
            let (kelvin, tint) = white_balance(&s, rgb).unwrap();
            // (12 bits: a little rounding.)
            assert!((1e6 / kelvin - 1e6 / k).abs() < 2.0 && (tint - t).abs() < 2.0, "{k} {t}: {kelvin} {tint}");
        }
    }

    #[test]
    fn a_place_that_gives_none_says_why() {
        let s = sensor();
        let g = |y| sample(&plane(&s, grey(&s, 5600.0, 0.0, y)), &s, 0.5, 0.5);
        assert_eq!(g(1.4), Err(Unfit::Clipped));
        assert_eq!(g(0.0005), Err(Unfit::Dark));
        assert_eq!(sample(&plane(&s, [0.2; 3]), &s, 1.2, 0.5), Err(Unfit::Outside));
        assert_eq!(white_balance(&s, [0.6, 0.1, 0.05]), Err(Unfit::Coloured));
        assert_eq!(white_balance(&Sensor { cm1: None, ..s }, [0.2, 0.4, 0.2]), Err(Unfit::NoMatrix));
    }
}
