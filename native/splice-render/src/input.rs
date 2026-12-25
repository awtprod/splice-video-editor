//! Reading a picture that is not Rec. 709 into the working signal: camera log
//! ([`splice_media::camera`]) here, PQ and HLG in [`crate::colour::ToneMap`].
//!
//! ```text
//! curve → scene light → Rec. 709 primaries → exposure, white balance, brightness, contrast,
//! saturation → highlight roll-off → Rec. 709 curve → the rest of the grade
//! ```
//!
//! Nothing is clamped on the way: light over white and colours outside Rec. 709 reach the grade,
//! so an exposure turned down brings back everything the log file holds, and the roll-off puts
//! all of it under white when nothing is turned. Mid grey keeps its Rec. 709 level (0.41).
//!
//! In an HDR master the same light goes through the Rec. 709 curve and a 2.4 display instead of
//! into the working signal (so mid grey sits where an SDR clip beside it does), on the brightest
//! component so hues hold, and rolls off to 1,000 cd/m². The roll-off's top is the brightest the
//! curve holds as the exposure, white balance, contrast and saturation leave it, so a log source
//! turned up still ends there; the wheels and what follows can take it higher.
//!
//! [`to_signal`] is the whole of it on the CPU, for thumbnails and as the tests' reference.

use splice_media::{ColorInfo, Primaries, Transfer};

use crate::colour::{ToneMap, mobius};

/// Scene light up to here is untouched by the roll-off: skin and mid tones keep their contrast,
/// a white card (0.9) lands near 0.63 and two stops over it near 0.89.
pub const KNEE: f32 = 0.3;
/// The brightest an HDR master shows of a log source, reference white (203 cd/m²) at 1.
pub(crate) const HDR_TOP: f32 = 1000.0 / 203.0;
/// Display light up to here is untouched by the HDR roll-off, as a part of [`HDR_TOP`].
const HDR_KNEE: f32 = 0.5;

/// The roll-off of a camera's curve on an SDR timeline: (knee, peak).
pub(crate) fn roll_off(t: Transfer) -> Option<(f32, f32)> {
    match t {
        Transfer::Camera(c, _) => Some((KNEE, c.peak() as f32)),
        _ => None,
    }
}

/// Rec. 709's curve, light → signal, mirrored about 0 and carried on over 1.
fn oetf(l: f32) -> f32 {
    let a = l.abs();
    if a < 0.018 { l * 4.5 } else { l.signum() * (1.099 * a.powf(0.45) - 0.099) }
}

/// The WGSL of a camera layer: `camera_light` (its curve), `oetf709`, and for an HDR program
/// `camera_display` (scene light → display light, reference white at 1).
pub(crate) fn wgsl(t: Transfer, hdr_program: bool) -> String {
    let Transfer::Camera(curve, levels) = t else { return String::new() };
    let mut s = curve.wgsl(levels);
    s.push_str(
        "fn oetf709(l: f32) -> f32 { let a = abs(l); if (a < 0.018) { return l * 4.5; } return sign(l) * (1.099 * pow(a, 0.45) - 0.099); }\n",
    );
    if hdr_program {
        let light = curve.peak() as f32;
        let peak = oetf(light).powf(2.4) / HDR_TOP;
        s.push_str(&format!(
            r#"const CAMERA_PEAK: f32 = {light:.8e};
fn camera_display(lin: vec3<f32>, top: vec3<f32>) -> vec3<f32> {{
    let sig = max(max(max(lin.r, lin.g), lin.b), 1e-6);
    let v = pow(oetf709(sig), 2.4) / f32({HDR_TOP:.8});
    let j = f32({HDR_KNEE:.8});
    let peak = max(f32({peak:.8e}), pow(oetf709(max(max(max(top.r, top.g), top.b), 1e-6)), 2.4) / f32({HDR_TOP:.8}));
    let a = -j * j * (peak - 1.0) / (j * j - 2.0 * j + peak);
    let b = (j * j - 2.0 * j * peak + peak) / (peak - 1.0);
    let rolled = (b * b + 2.0 * b * j + j * j) / (b - a) * (v + a) / (v + b);
    return lin * (min(select(rolled, v, v <= j), 1.0) * f32({HDR_TOP:.8}) / sig);
}}
"#
        ));
    }
    s
}

/// A decoded R'G'B' pixel as an SDR timeline shows it before any grade: what the compositor's
/// shader computes for a camera, PQ or HLG source. Others are the signal already.
pub fn to_signal(color: &ColorInfo, rgb: [f32; 3]) -> [f32; 3] {
    let source = if color.guessed.primaries { Primaries::Bt709 } else { color.primaries };
    let m = source.conversion_to(Primaries::Bt709);
    let light = |lin: [f32; 3]| [0, 1, 2].map(|r| (0..3).map(|c| m[r][c] as f32 * lin[c]).sum::<f32>());
    match color.transfer {
        Transfer::Camera(curve, levels) => {
            let (scale, offset) = levels.scale_offset();
            let lin = light(rgb.map(|e| curve.decode(f64::from(e) * scale + offset) as f32));
            mobius(lin, KNEE, curve.peak() as f32).map(oetf)
        }
        Transfer::Pq | Transfer::Hlg => {
            let t = ToneMap::default();
            let lin = light(rgb.map(|e| hdr_light(color.transfer == Transfer::Pq, e, t.ref_white)));
            mobius(lin, t.param, t.peak).map(|v| v.max(0.0).powf(1.0 / 2.4))
        }
        _ => rgb,
    }
}

/// PQ (SMPTE ST 2084) or HLG (BT.2100, displayed at 1,000 cd/m²) signal → light with
/// `ref_white` at 1, as the shader's `hdr_linear`.
fn hdr_light(pq: bool, e: f32, ref_white: f32) -> f32 {
    if pq {
        let (m1, m2) = (2610.0 / 16384.0, 2523.0 / 4096.0 * 128.0);
        let (c1, c2, c3) = (3424.0 / 4096.0, 2413.0 / 4096.0 * 32.0, 2392.0 / 4096.0 * 32.0);
        let p = e.max(0.0).powf(1.0 / m2);
        return 10000.0 * ((p - c1).max(0.0) / (c2 - c3 * p)).powf(1.0 / m1) / ref_white;
    }
    let a = 0.178_832_77_f32;
    let (b, c) = (1.0 - 4.0 * a, 0.5 - a * (4.0 * a).ln());
    let e = e.max(0.0);
    let scene = if e <= 0.5 { e * e / 3.0 } else { (((e - c) / a).exp() + b) / 12.0 };
    scene.powf(1.2) * (1000.0 / ref_white)
}
