//! Every pixel layout the shader generator can be handed, against one generic oracle.
//!
//! For each FFmpeg format [`direct_formats`] lists (everything [`layout_of`] describes, so a new
//! layout cannot ship untested), random component values are written into an FFmpeg frame
//! with FFmpeg's own generic writer (`av_write_image_line2`, which works from FFmpeg's
//! descriptor table, not from Splice's layout code). The oracle turns those values into
//! R'G'B'A with the H.273 normalisation and the BT.709 matrix in f64. The compositor's signal
//! output must match it at 1:1 (the direct texel reads) and at exactly half size (the gather
//! path: each output pixel is the alpha-weighted mean of a 2×2 block).
//!
//! Subsampled chroma is constant over the frame, so chroma siting does not enter; 4:4:4
//! chroma, luma, RGB and alpha are random per pixel.

use ffmpeg_next as ff;
use splice_media::color::RawColor;
use splice_media::frame::{Family, direct_formats, layout_of};
use splice_media::{ColorInfo, Plane, VideoFrame};
use splice_render::{
    Affine, Blend, ComposeSettings, Compositor, Gpu, GpuOptions, Layer, OutputMode, Uploader, read_texture,
};
use splice_testmedia as tm;

fn gpu() -> Option<Gpu> {
    let software = std::env::var("SPLICE_TEST_GPU").map(|v| v != "hardware").unwrap_or(true);
    match Gpu::new(&GpuOptions { software, ..Default::default() }) {
        Ok(g) => Some(g),
        Err(e) if std::env::var_os("SPLICE_ALLOW_NO_GPU").is_some() => {
            eprintln!("SKIP: {e}");
            None
        }
        Err(e) => panic!("{e} (set SPLICE_ALLOW_NO_GPU=1 to skip GPU tests)"),
    }
}

const W: u32 = 20;
const H: u32 = 12;

/// A frame of `format` with random component values, and the oracle's R'G'B'A per pixel.
struct Case {
    frame: VideoFrame,
    expected: Vec<[f64; 4]>,
}

fn case(format: ff::format::Pixel, seed: u64) -> Case {
    let layout = layout_of(format).unwrap();
    // SAFETY: av_pix_fmt_desc_get returns null or a static descriptor; layout_of succeeded, so
    // it is non-null.
    let desc = unsafe { &*ff::ffi::av_pix_fmt_desc_get(format.into()) };
    let n = desc.nb_components as usize;
    let (cw_log, ch_log) = (desc.log2_chroma_w as u32, desc.log2_chroma_h as u32);
    let yuv = layout.family == Family::Yuv;
    let subsampled = yuv && (cw_log > 0 || ch_log > 0);
    let mut rng = tm::Rng::new(seed);
    // Component values per pixel (chroma: per chroma sample) as FFmpeg's descriptor orders
    // them: Y, Cb, Cr, A / R, G, B, A / Y, A.
    let mut values: Vec<Vec<u32>> = Vec::new();
    let mut sizes = Vec::new();
    for (c, comp) in desc.comp[..n].iter().enumerate() {
        let d = comp.depth as u32;
        let max = ((1u64 << d) - 1) as u32;
        let chroma = yuv && (c == 1 || c == 2);
        let (w, h) = if chroma { (W.div_ceil(1 << cw_log), H.div_ceil(1 << ch_log)) } else { (W, H) };
        let alpha = c == n - 1 && layout.has_alpha;
        let k = 1u32 << d.saturating_sub(8);
        let pick = |rng: &mut tm::Rng| -> u32 {
            if alpha {
                // Kept clear of 0 so straight colour stays well conditioned after filtering.
                max / 4 + rng.below((max - max / 4) as u64 + 1) as u32
            } else if yuv && c == 0 {
                16 * k + rng.below((219 * k + 1) as u64) as u32
            } else if chroma {
                16 * k + rng.below((224 * k + 1) as u64) as u32
            } else {
                rng.below(max as u64 + 1) as u32
            }
        };
        let v: Vec<u32> = if chroma && subsampled {
            let one = pick(&mut rng);
            vec![one; (w * h) as usize]
        } else {
            (0..w * h).map(|_| pick(&mut rng)).collect()
        };
        values.push(v);
        sizes.push((w, h));
    }
    // FFmpeg's generic writer into a zeroed frame.
    let mut av = ff::frame::Video::new(format, W, H);
    for p in 0..layout.planes.len() {
        av.data_mut(p).fill(0);
    }
    for (c, v) in values.iter().enumerate() {
        let (w, h) = sizes[c];
        for y in 0..h {
            let row = &v[(y * w) as usize..((y + 1) * w) as usize];
            // SAFETY: the frame was allocated for this format at W×H, so its data/linesize
            // arrays hold every plane the descriptor names; the row holds `w` u32 values and
            // (x 0, y, w) lie inside component `c`'s plane.
            unsafe {
                let f = av.as_mut_ptr();
                ff::ffi::av_write_image_line2(
                    row.as_ptr().cast(),
                    (*f).data.as_mut_ptr(),
                    (*f).linesize.as_ptr(),
                    desc,
                    0,
                    y as i32,
                    c as i32,
                    w as i32,
                    4,
                );
            }
        }
    }
    // Tightly packed planes for the frame under test.
    let planes = layout
        .planes
        .iter()
        .enumerate()
        .map(|(p, pl)| {
            let (w, h) = (W.div_ceil(1 << pl.log2_w), H.div_ceil(1 << pl.log2_h));
            let row_bytes = w as usize * pl.channels as usize * pl.bytes_per_sample as usize;
            let stride = av.stride(p);
            let data = av.data(p);
            let mut out = Vec::with_capacity(row_bytes * h as usize);
            for y in 0..h as usize {
                out.extend_from_slice(&data[y * stride..y * stride + row_bytes]);
            }
            Plane { data: out, width: w, height: h, row_bytes }
        })
        .collect();
    let (space, range) = match layout.family {
        Family::Yuv => (1, 1),
        Family::Rgb => (0, 2),
        Family::Gray => (1, 2),
    };
    let color = ColorInfo::from_raw(
        RawColor { space, range, primaries: 1, trc: 1, chroma_location: 1 },
        layout.family == Family::Rgb,
        false,
        H,
    );
    let frame = VideoFrame::from_planes(W, H, layout.clone(), planes, color);
    // The oracle.
    let norm = |c: usize, v: u32| -> f64 {
        let d = desc.comp[c].depth as i32;
        let max = ((1u64 << d) - 1) as f64;
        let k = 2f64.powi(d - 8);
        let alpha = c == n - 1 && layout.has_alpha;
        match () {
            _ if alpha => v as f64 / max,
            _ if yuv && c == 0 => (v as f64 - 16.0 * k) / (219.0 * k),
            _ if yuv => (v as f64 - 128.0 * k) / (224.0 * k),
            _ => v as f64 / max,
        }
    };
    let mut expected = Vec::with_capacity((W * H) as usize);
    for y in 0..H {
        for x in 0..W {
            let at = |c: usize| -> f64 {
                let (w, _) = sizes[c];
                let chroma = yuv && (c == 1 || c == 2);
                let (cx, cy) = if chroma { (x >> cw_log, y >> ch_log) } else { (x, y) };
                norm(c, values[c][(cy * w + cx) as usize])
            };
            let a = if layout.has_alpha { at(n - 1) } else { 1.0 };
            let rgb = match layout.family {
                Family::Rgb => [at(0), at(1), at(2)],
                Family::Gray => [at(0); 3],
                Family::Yuv => {
                    let (kr, kb) = (0.2126, 0.0722);
                    let kg = 1.0 - kr - kb;
                    let (yv, cb, cr) = (at(0), at(1), at(2));
                    let r = yv + 2.0 * (1.0 - kr) * cr;
                    let b = yv + 2.0 * (1.0 - kb) * cb;
                    [r, (yv - kr * r - kb * b) / kg, b]
                }
            };
            expected.push([rgb[0], rgb[1], rgb[2], a]);
        }
    }
    Case { frame, expected }
}

/// The alpha-weighted mean of the 2×2 block under half-size output pixel (x, y).
fn half(expected: &[[f64; 4]], x: u32, y: u32) -> [f64; 4] {
    let mut sum = [0.0; 4];
    for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
        let p = expected[((2 * y + dy) * W + 2 * x + dx) as usize];
        for i in 0..3 {
            sum[i] += p[i] * p[3];
        }
        sum[3] += p[3];
    }
    [sum[0] / sum[3], sum[1] / sum[3], sum[2] / sum[3], sum[3] / 4.0]
}

/// A few f16 steps (the target is `Rgba16Float`).
fn close(a: f64, b: f64) -> bool {
    (a - b).abs() <= 2e-3 + 2e-3 * b.abs()
}

#[test]
fn every_direct_layout_matches_the_generic_oracle() {
    let Some(gpu) = gpu() else { return };
    let mut up = Uploader::new();
    let mut comp = Compositor::new(&gpu);
    let formats = direct_formats();
    let mut failures = Vec::new();
    let mut checked = Vec::new();
    for (i, &format) in formats.iter().enumerate() {
        let name = layout_of(format).unwrap().ffmpeg_name;
        let c = case(format, 1000 + i as u64);
        comp.settings = ComposeSettings {
            output: OutputMode::Signal,
            background: [0.0; 4],
            target_primaries: c.frame.color.primaries,
            ..ComposeSettings::default()
        };
        let g = match up.upload(&gpu, &c.frame) {
            Ok(g) => g,
            Err(e) => {
                failures.push(format!("{name}: upload: {e}"));
                continue;
            }
        };
        for (label, scale) in [("1:1", 1u32), ("half size", 2)] {
            let (tw, th) = (W / scale, H / scale);
            let transform = if scale == 1 { Affine::IDENTITY } else { Affine::fit(W, H, 1.0, tw, th) };
            let target = Compositor::target(&gpu, tw, th).unwrap();
            let layer = Layer { blend: Blend::Replace, ..Layer::new(&g, transform) };
            if let Err(e) = comp.compose(&gpu, &target, &[layer]) {
                failures.push(format!("{name} {label}: {e}"));
                continue;
            }
            let (_, _, out) = read_texture(&gpu, &target).unwrap();
            let mut worst = (0.0f64, 0u32, 0u32, [0.0; 4], [0.0; 4]);
            for y in 0..th {
                for x in 0..tw {
                    let want = if scale == 1 { c.expected[(y * W + x) as usize] } else { half(&c.expected, x, y) };
                    let at = ((y * tw + x) * 4) as usize;
                    let got = [out[at] as f64, out[at + 1] as f64, out[at + 2] as f64, out[at + 3] as f64];
                    for k in 0..4 {
                        let err = (got[k] - want[k]).abs();
                        if !close(got[k], want[k]) && err > worst.0 {
                            worst = (err, x, y, got, want);
                        }
                    }
                }
            }
            if worst.0 > 0.0 {
                let (e, x, y, got, want) = worst;
                failures.push(format!("{name} {label}: off by {e:.4} at ({x}, {y}): got {got:.4?}, oracle {want:.4?}"));
            }
        }
        checked.push(name);
    }
    eprintln!("{} layouts checked: {}", checked.len(), checked.join(" "));
    assert!(checked.len() >= 40, "only {} direct layouts", checked.len());
    assert!(failures.is_empty(), "{} failures:\n{}", failures.len(), failures.join("\n"));
}
