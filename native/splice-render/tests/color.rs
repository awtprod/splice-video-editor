//! Colour: decode + GPU conversion against independent references.
//!
//! * The R'G'B' signal is compared with FFmpeg's `zscale` (zimg) conversion of the same file
//!   to `gbrpf32le` with the matching matrix and range, and with an exact f64 computation from
//!   the coded samples, within 1 code at 10 bits. (swscale is not used as the reference: it
//!   scales limited-range high-bit-depth video by 1023/255 instead of 4, about 3 codes off.)
//! * Linear light is compared with the transfer functions computed on the CPU in f64.
//! * ProRes 4444 alpha is compared with FFmpeg's decode of the same file.
//!
//! The GPU is the software adapter (lavapipe / WARP) unless `SPLICE_TEST_GPU=hardware`.

use std::path::Path;

use splice_media::{
    ColorInfo, Matrix, PixelLayout, Plane, Range, Transfer, VideoDecoder, VideoFrame, VideoOptions, frame::layout_of,
};
use splice_render::{Converter, Gpu, GpuOptions, Linearize, Output};
use splice_testmedia as tm;

const W: u32 = 256;
const H: u32 = 128;
const PATCH: u32 = 32;
/// 1 code at 10 bits.
const CODE10: f64 = 1.0 / 1023.0;

fn gpu() -> Option<Gpu> {
    let software = std::env::var("SPLICE_TEST_GPU").map(|v| v != "hardware").unwrap_or(true);
    match Gpu::new(&GpuOptions { software, ..Default::default() }) {
        Ok(g) => {
            eprintln!("GPU: {:?}", g.summary);
            Some(g)
        }
        Err(e) if std::env::var_os("SPLICE_ALLOW_NO_GPU").is_some() => {
            eprintln!("SKIP: {e}");
            None
        }
        Err(e) => panic!("{e} (set SPLICE_ALLOW_NO_GPU=1 to skip GPU tests)"),
    }
}

struct Spec {
    pix_fmt: &'static str,
    depth: u32,
    log2_w: u32,
    log2_h: u32,
    matrix: (&'static str, &'static str, f64, f64), // ffmpeg colorspace, zimg matrix, Kr, Kb
    full: bool,
}

/// Y'CbCr code values for each patch, chosen from in-gamut R'G'B' so no reference clips.
fn patches(spec: &Spec, seed: u64) -> Vec<[u32; 3]> {
    let (_, _, kr, kb) = spec.matrix;
    let kg = 1.0 - kr - kb;
    let mut rng = tm::Rng::new(seed);
    let max = ((1u64 << spec.depth) - 1) as f64;
    let k = 2f64.powi(spec.depth as i32 - 8);
    (0..(W / PATCH) * (H / PATCH))
        .map(|_| {
            let r = 0.05 + 0.9 * rng.below(10_000) as f64 / 10_000.0;
            let g = 0.05 + 0.9 * rng.below(10_000) as f64 / 10_000.0;
            let b = 0.05 + 0.9 * rng.below(10_000) as f64 / 10_000.0;
            let y = kr * r + kg * g + kb * b;
            let cb = (b - y) / (2.0 * (1.0 - kb));
            let cr = (r - y) / (2.0 * (1.0 - kr));
            let (yc, cbc, crc) = if spec.full {
                (y * max, cb * max + 2f64.powi(spec.depth as i32 - 1), cr * max + 2f64.powi(spec.depth as i32 - 1))
            } else {
                (y * 219.0 * k + 16.0 * k, cb * 224.0 * k + 128.0 * k, cr * 224.0 * k + 128.0 * k)
            };
            [yc.round() as u32, cbc.round() as u32, crc.round() as u32]
        })
        .collect()
}

fn write_raw(path: &Path, spec: &Spec, values: &[[u32; 3]]) {
    let mut out = Vec::new();
    let cols = W / PATCH;
    for c in 0..3usize {
        let (sw, sh) = if c == 0 { (0, 0) } else { (spec.log2_w, spec.log2_h) };
        for y in 0..(H >> sh) {
            for x in 0..(W >> sw) {
                let patch = ((y << sh) / PATCH) * cols + (x << sw) / PATCH;
                let v = values[patch as usize].get(c).copied().unwrap_or(0);
                if spec.depth > 8 {
                    out.extend_from_slice(&(v as u16).to_le_bytes());
                } else {
                    out.push(v as u8);
                }
            }
        }
    }
    std::fs::write(path, out).unwrap();
}

/// The exact R'G'B' of a patch from its code values.
fn exact_rgb(spec: &Spec, v: [u32; 3]) -> [f64; 3] {
    let (_, _, kr, kb) = spec.matrix;
    let max = ((1u64 << spec.depth) - 1) as f64;
    let k = 2f64.powi(spec.depth as i32 - 8);
    let (y, cb, cr) = if spec.full {
        let half = 2f64.powi(spec.depth as i32 - 1);
        (v[0] as f64 / max, (v[1] as f64 - half) / max, (v[2] as f64 - half) / max)
    } else {
        (
            (v[0] as f64 - 16.0 * k) / (219.0 * k),
            (v[1] as f64 - 128.0 * k) / (224.0 * k),
            (v[2] as f64 - 128.0 * k) / (224.0 * k),
        )
    };
    let kg = 1.0 - kr - kb;
    let r = y + 2.0 * (1.0 - kr) * cr;
    let b = y + 2.0 * (1.0 - kb) * cb;
    let g = (y - kr * r - kb * b) / kg;
    [r, g, b]
}

fn zscale_reference(path: &Path, spec: &Spec, transfer: &str) -> Vec<f32> {
    let range = if spec.full { "full" } else { "limited" };
    let graph = format!(
        "zscale=matrixin={m}:rangein={range}:transferin={transfer}:transfer={transfer}:primariesin=709:primaries=709,format=gbrpf32le",
        m = spec.matrix.1
    );
    let raw =
        tm::ffmpeg_output(&["-i", &path.to_string_lossy(), "-vf", &graph, "-frames:v", "1", "-f", "rawvideo", "-"]);
    let n = (W * H) as usize;
    let plane = |i: usize| -> Vec<f32> {
        raw[i * n * 4..(i + 1) * n * 4].as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect()
    };
    // gbrp: planes are G, B, R.
    let (g, b, r) = (plane(0), plane(1), plane(2));
    (0..n).flat_map(|i| [r[i], g[i], b[i]]).collect()
}

fn decode_one(path: &Path) -> VideoFrame {
    let mut dec = VideoDecoder::open(path, &VideoOptions::default()).unwrap();
    dec.next_frame().unwrap().unwrap()
}

#[test]
fn signal_matches_zscale_and_exact_math_for_every_matrix_range_and_depth() {
    let Some(gpu) = gpu() else { return };
    let mut conv = Converter::new(&gpu);
    let dir = tm::scratch("color");
    let matrices = [
        ("smpte170m", "470bg", 0.299, 0.114),
        ("bt709", "709", 0.2126, 0.0722),
        ("bt2020nc", "2020_ncl", 0.2627, 0.0593),
    ];
    let formats = [
        ("yuv420p", 8, 1, 1),
        ("yuv422p", 8, 1, 0),
        ("yuv420p10le", 10, 1, 1),
        ("yuv422p10le", 10, 1, 0),
        ("yuv444p10le", 10, 0, 0),
        ("yuv420p12le", 12, 1, 1),
        ("yuv422p12le", 12, 1, 0),
        ("yuv444p12le", 12, 0, 0),
    ];
    let mut worst_ref = 0f64;
    let mut worst_exact = 0f64;
    let mut cases = 0;
    for (fi, &(pix_fmt, depth, log2_w, log2_h)) in formats.iter().enumerate() {
        for (mi, &matrix) in matrices.iter().enumerate() {
            for full in [false, true] {
                let spec = Spec { pix_fmt, depth, log2_w, log2_h, matrix, full };
                let values = patches(&spec, (fi * 31 + mi * 7 + full as usize) as u64);
                let raw = dir.join("p.yuv");
                write_raw(&raw, &spec, &values);
                let mkv = dir.join(format!("{pix_fmt}-{}-{}.mkv", matrix.0, if full { "pc" } else { "tv" }));
                let range = if full { "pc" } else { "tv" };
                // Tag the frames (setparams) so nothing converts them on the way into the file.
                let params =
                    format!("setparams=colorspace={}:range={range}:color_primaries=bt709:color_trc=bt709", matrix.0);
                // FFmpeg 8 converts frames whose tags differ from what the output asks for, so
                // tag both the frames and the output.
                tm::ffmpeg(&[
                    "-f",
                    "rawvideo",
                    "-pix_fmt",
                    pix_fmt,
                    "-s",
                    &format!("{W}x{H}"),
                    "-i",
                    &raw.to_string_lossy(),
                    "-vf",
                    &params,
                    "-color_range",
                    range,
                    "-colorspace",
                    matrix.0,
                    "-c:v",
                    "ffv1",
                    &mkv.to_string_lossy(),
                ]);
                let frame = decode_one(&mkv);
                assert_eq!(frame.color.range, if full { Range::Full } else { Range::Limited }, "{}", mkv.display());
                let want_matrix = match matrix.0 {
                    "smpte170m" => Matrix::Bt601,
                    "bt709" => Matrix::Bt709,
                    _ => Matrix::Bt2020Ncl,
                };
                assert_eq!(frame.color.matrix, want_matrix);
                assert_eq!(frame.layout.bit_depth as u32, depth);
                conv.convert(&gpu, &frame, true).unwrap();
                let (_, _, ours) = conv.read_back(&gpu, Output::Signal).unwrap();
                let reference = zscale_reference(&mkv, &spec, "709");
                for (p, v) in values.iter().enumerate() {
                    let exact = exact_rgb(&spec, *v);
                    let (px, py) = ((p as u32 % (W / PATCH)) * PATCH, (p as u32 / (W / PATCH)) * PATCH);
                    // The centre 16×16 of each patch, away from chroma interpolation at edges.
                    for y in py + 8..py + 24 {
                        for x in px + 8..px + 24 {
                            let i = (y * W + x) as usize;
                            for c in 0..3 {
                                let o = ours[i * 4 + c] as f64;
                                worst_ref = worst_ref.max((o - reference[i * 3 + c] as f64).abs());
                                worst_exact = worst_exact.max((o - exact[c]).abs());
                            }
                            assert_eq!(ours[i * 4 + 3], 1.0);
                        }
                    }
                }
                assert!(
                    worst_ref <= CODE10 && worst_exact <= CODE10,
                    "{}: worst vs zscale {:.3} codes, vs exact {:.3} codes (10-bit)",
                    mkv.display(),
                    worst_ref / CODE10,
                    worst_exact / CODE10
                );
                cases += 1;
            }
        }
    }
    eprintln!(
        "{cases} cases: worst difference vs zscale {:.3} codes, vs exact f64 {:.3} codes (at 10 bits)",
        worst_ref / CODE10,
        worst_exact / CODE10
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Semi-planar NV12 and P010 (what hardware decoders hand back) convert exactly like the
/// planar formats with the same samples.
#[test]
fn semi_planar_matches_planar() {
    let Some(gpu) = gpu() else { return };
    let mut conv = Converter::new(&gpu);
    use splice_media::Pixel as px;
    for (planar, semi, depth) in [(px::YUV420P, px::NV12, 8u32), (px::YUV420P10LE, px::P010LE, 10)] {
        let pl = layout_of(planar).unwrap();
        let sl = layout_of(semi).unwrap();
        assert_eq!(sl.planes.len(), 2);
        let mut rng = tm::Rng::new(depth as u64);
        let (cw, ch) = (W / 2, H / 2);
        let y: Vec<u32> = (0..W * H).map(|_| 64 + rng.below(800 >> (10 - depth)) as u32).collect();
        let u: Vec<u32> = (0..cw * ch).map(|_| 64 + rng.below(800 >> (10 - depth)) as u32).collect();
        let v: Vec<u32> = (0..cw * ch).map(|_| 64 + rng.below(800 >> (10 - depth)) as u32).collect();
        let bytes = |vals: &[u32], shift: u32| -> Vec<u8> {
            if depth > 8 {
                vals.iter().flat_map(|s| ((s << shift) as u16).to_le_bytes()).collect()
            } else {
                vals.iter().map(|s| *s as u8).collect()
            }
        };
        let bps = if depth > 8 { 2 } else { 1 };
        let color = ColorInfo::from_raw(
            splice_media::color::RawColor { space: 1, range: 1, primaries: 1, trc: 1, chroma_location: 1 },
            false,
            false,
            H,
        );
        let mk = |layout: PixelLayout, planes: Vec<Plane>| VideoFrame {
            width: W,
            height: H,
            layout,
            planes,
            color,
            pts: 0,
            time: 0.0,
            frame_number: 0,
            decoder: splice_media::DecoderKind::Software,
            decoded_format: String::new(),
        };
        let plane = |data: Vec<u8>, w: u32, h: u32, ch: u32| Plane {
            row_bytes: (w * ch * bps) as usize,
            data,
            width: w,
            height: h,
        };
        let planar_frame =
            mk(pl, vec![plane(bytes(&y, 0), W, H, 1), plane(bytes(&u, 0), cw, ch, 1), plane(bytes(&v, 0), cw, ch, 1)]);
        let shift = if depth > 8 { 16 - depth } else { 0 };
        let uv: Vec<u32> = u.iter().zip(&v).flat_map(|(a, b)| [*a, *b]).collect();
        let semi_frame = mk(sl, vec![plane(bytes(&y, shift), W, H, 1), plane(bytes(&uv, shift), cw, ch, 2)]);
        conv.convert(&gpu, &planar_frame, true).unwrap();
        let (_, _, a) = conv.read_back(&gpu, Output::Signal).unwrap();
        conv.convert(&gpu, &semi_frame, true).unwrap();
        let (_, _, b) = conv.read_back(&gpu, Output::Signal).unwrap();
        assert_eq!(a, b, "{semi:?} differs from {planar:?}");
    }
}

fn bt709_inverse_oetf(e: f64) -> f64 {
    if e < 0.081 { e / 4.5 } else { ((e + 0.099) / 1.099).powf(1.0 / 0.45) }
}

fn bt709_oetf(l: f64) -> f64 {
    if l < 0.018 { 4.5 * l } else { 1.099 * l.powf(0.45) - 0.099 }
}

fn srgb_inverse_eotf(l: f64) -> f64 {
    if l <= 0.0031308 { 12.92 * l } else { 1.055 * l.powf(1.0 / 2.4) - 0.055 }
}

fn pq_inverse_eotf(nits: f64) -> f64 {
    let (m1, m2) = (2610.0 / 16384.0, 2523.0 / 4096.0 * 128.0);
    let (c1, c2, c3) = (3424.0 / 4096.0, 2413.0 / 4096.0 * 32.0, 2392.0 / 4096.0 * 32.0);
    let y = (nits / 10000.0).max(0.0).powf(m1);
    ((c1 + c2 * y) / (1.0 + c3 * y)).powf(m2)
}

fn hlg_oetf(l: f64) -> f64 {
    let a: f64 = 0.17883277;
    let b = 1.0 - 4.0 * a;
    let c = 0.5 - a * (4.0 * a).ln();
    if l <= 1.0 / 12.0 { (3.0 * l.max(0.0)).sqrt() } else { a * (12.0 * l - b).ln() + c }
}

fn pq_eotf(e: f64) -> f64 {
    let (m1, m2) = (2610.0 / 16384.0, 2523.0 / 4096.0 * 128.0);
    let (c1, c2, c3) = (3424.0 / 4096.0, 2413.0 / 4096.0 * 32.0, 2392.0 / 4096.0 * 32.0);
    let p = e.max(0.0).powf(1.0 / m2);
    10000.0 * ((p - c1).max(0.0) / (c2 - c3 * p)).powf(1.0 / m1)
}

fn hlg_inverse_oetf(e: f64) -> f64 {
    let a: f64 = 0.17883277;
    let b = 1.0 - 4.0 * a;
    let c = 0.5 - a * (4.0 * a).ln();
    if e <= 0.5 { e * e / 3.0 } else { (((e - c) / a).exp() + b) / 12.0 }
}

fn srgb_eotf(e: f64) -> f64 {
    if e <= 0.04045 { e / 12.92 } else { ((e + 0.055) / 1.055).powf(2.4) }
}

/// Linear output against CPU transfer functions, for SDR, sRGB, PQ and HLG, in both
/// scene- and display-referred modes.
#[test]
fn linear_light_matches_the_transfer_functions() {
    let Some(gpu) = gpu() else { return };
    let mut conv = Converter::new(&gpu);
    let dir = tm::scratch("transfer");
    let spec = Spec {
        pix_fmt: "yuv444p12le",
        depth: 12,
        log2_w: 0,
        log2_h: 0,
        matrix: ("bt2020nc", "2020_ncl", 0.2627, 0.0593),
        full: false,
    };
    let values = patches(&spec, 99);
    let raw = dir.join("t.yuv");
    write_raw(&raw, &spec, &values);
    // (ffmpeg name, transfer, signal -> linear, linear -> signal)
    type Curve = fn(f64, Linearize) -> f64;
    let curves: [(&str, Transfer, Curve, Curve); 5] = [
        (
            "bt709",
            Transfer::Bt709,
            |e, m| if m == Linearize::Display { e.max(0.0).powf(2.4) } else { bt709_inverse_oetf(e) },
            |l, m| if m == Linearize::Display { l.max(0.0).powf(1.0 / 2.4) } else { bt709_oetf(l) },
        ),
        ("iec61966-2-1", Transfer::Srgb, |e, _| srgb_eotf(e), |l, _| srgb_inverse_eotf(l)),
        ("linear", Transfer::Linear, |e, _| e, |l, _| l),
        ("smpte2084", Transfer::Pq, |e, _| pq_eotf(e) / 100.0, |l, _| pq_inverse_eotf(l * 100.0)),
        ("arib-std-b67", Transfer::Hlg, |e, _| hlg_inverse_oetf(e), |l, _| hlg_oetf(l)),
    ];
    for (name, transfer, _curve, inverse) in curves {
        let mkv = dir.join(format!("{name}.mkv"));
        let params = format!("setparams=colorspace=bt2020nc:range=tv:color_primaries=bt2020:color_trc={name}");
        tm::ffmpeg(&[
            "-f",
            "rawvideo",
            "-pix_fmt",
            spec.pix_fmt,
            "-s",
            &format!("{W}x{H}"),
            "-i",
            &raw.to_string_lossy(),
            "-vf",
            &params,
            "-color_range",
            "tv",
            "-colorspace",
            "bt2020nc",
            "-color_trc",
            name,
            "-c:v",
            "ffv1",
            &mkv.to_string_lossy(),
        ]);
        let frame = decode_one(&mkv);
        assert_eq!(frame.color.transfer, transfer, "{name}");
        for mode in [Linearize::Scene, Linearize::Display] {
            conv.settings.linearize = mode;
            conv.convert(&gpu, &frame, true).unwrap();
            let (_, _, signal) = conv.read_back(&gpu, Output::Signal).unwrap();
            let (_, _, linear) = conv.read_back(&gpu, Output::Linear).unwrap();
            let mut worst = 0f64;
            for i in 0..(W * H) as usize {
                let rgb: Vec<f64> = (0..3).map(|c| signal[i * 4 + c] as f64).collect();
                if transfer == Transfer::Hlg && mode == Linearize::Display {
                    // Undo the BT.2100 OOTF (1000 cd/m², gamma 1.2, 1.0 = 100 cd/m²) in f64,
                    // then the OETF, and compare with the signal in 10-bit codes.
                    let d: Vec<f64> = (0..3).map(|c| linear[i * 4 + c] as f64 * 100.0 / 1000.0).collect();
                    let yd = 0.2627 * d[0] + 0.6780 * d[1] + 0.0593 * d[2];
                    let ys = yd.max(1e-12).powf(1.0 / 1.2);
                    for c in 0..3 {
                        let scene = d[c] / ys.powf(0.2);
                        worst = worst.max((hlg_oetf(scene) - rgb[c]).abs() * 1023.0);
                    }
                    continue;
                }
                // Re-encode our linear output with the forward curve (f64) and measure the
                // difference from the signal in 10-bit codes.
                for c in 0..3 {
                    let back = inverse(linear[i * 4 + c] as f64, mode);
                    worst = worst.max((back - rgb[c]).abs() * 1023.0);
                }
            }
            assert!(worst <= 0.5, "{name} {mode:?}: round trip off by {worst:.3} codes (10-bit)");
            eprintln!("{name} {mode:?}: round trip within {worst:.3} codes (10-bit)");
        }
    }
    conv.settings.linearize = Linearize::Scene;
    let _ = std::fs::remove_dir_all(&dir);
}

/// ProRes 4444 alpha survives decode and conversion.
#[test]
fn prores_4444_alpha_is_preserved() {
    let Some(gpu) = gpu() else { return };
    if !tm::has_encoder("prores_ks") {
        return;
    }
    let mut conv = Converter::new(&gpu);
    let dir = tm::scratch("alpha");
    let mov = dir.join("alpha.mov");
    // Alpha ramps across the frame and steps down it; colour is a plain gradient.
    tm::ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        &format!("color=black:s={W}x{H}:d=0.2"),
        "-vf",
        "format=yuva444p,geq=lum='16+X*0.8':cb=128:cr=128:a='X+Y/16'",
        "-c:v",
        "prores_ks",
        "-profile:v",
        "4444",
        "-pix_fmt",
        "yuva444p10le",
        "-alpha_bits",
        "16",
        &mov.to_string_lossy(),
    ]);
    let frame = decode_one(&mov);
    assert!(frame.layout.has_alpha, "decoded layout {:?}", frame.layout);
    conv.convert(&gpu, &frame, true).unwrap();
    let (_, _, ours) = conv.read_back(&gpu, Output::Signal).unwrap();
    let reference = tm::ffmpeg_output(&[
        "-i",
        &mov.to_string_lossy(),
        "-frames:v",
        "1",
        "-pix_fmt",
        "yuva444p16le",
        "-f",
        "rawvideo",
        "-",
    ]);
    let n = (W * H) as usize;
    let mut worst = 0f64;
    let mut distinct = std::collections::BTreeSet::new();
    for i in 0..n {
        let at = 3 * n * 2 + i * 2;
        let a = u16::from_le_bytes([reference[at], reference[at + 1]]) as f64 / 65535.0;
        worst = worst.max((ours[i * 4 + 3] as f64 - a).abs());
        distinct.insert((ours[i * 4 + 3] * 1000.0) as i32);
    }
    assert!(distinct.len() > 200, "alpha has {} levels", distinct.len());
    assert!(worst <= CODE10, "alpha differs by {:.3} codes at 10 bits", worst / CODE10);
    eprintln!("ProRes 4444 alpha: {} levels, worst difference {:.3} codes (10-bit)", distinct.len(), worst / CODE10);
    let _ = std::fs::remove_dir_all(&dir);
}
