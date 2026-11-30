//! The compositor: cross-dissolves, opacity, transforms, crops and mixed layouts in one
//! composite, checked per pixel against f64 reference maths.
//!
//! Frames are built by hand (random 10-bit Y'CbCr, BT.709, limited range) so every sample is
//! known. The reference follows the compositor's definition: samples are normalised, chroma and
//! (for scaled layers) luma are interpolated bilinearly in the signal domain, the matrix gives
//! R'G'B', the BT.709 inverse OETF gives scene light, and layers blend premultiplied "over" in
//! linear light. The target is `Rgba16Float`, so the tolerance is a few f16 steps.

use splice_media::color::RawColor;
use splice_media::{ColorInfo, Pixel, Plane, VideoFrame, frame::layout_of};
use splice_render::{Affine, Blend, Compositor, Gpu, GpuFrame, GpuOptions, Layer, Rect, Uploader, read_texture};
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

fn color() -> ColorInfo {
    // BT.709 matrix, limited range, BT.709 primaries and transfer, chroma "left".
    ColorInfo::from_raw(RawColor { space: 1, range: 1, primaries: 1, trc: 1, chroma_location: 1 }, false, false, 1080)
}

/// A random 10-bit Y'CbCr frame at `log2_c` chroma subsampling, with its samples.
struct Source {
    frame: VideoFrame,
    w: u32,
    h: u32,
    sub: (u32, u32),
    y: Vec<u16>,
    cb: Vec<u16>,
    cr: Vec<u16>,
}

fn source(w: u32, h: u32, sub: (u32, u32), seed: u64) -> Source {
    let pix = match sub {
        (0, 0) => Pixel::YUV444P10LE,
        (1, 0) => Pixel::YUV422P10LE,
        _ => Pixel::YUV420P10LE,
    };
    let layout = layout_of(pix).unwrap();
    let (cw, ch) = (w.div_ceil(1 << sub.0), h.div_ceil(1 << sub.1));
    let mut rng = tm::Rng::new(seed);
    // Legal codes only, so the reference never needs clamping.
    let y: Vec<u16> = (0..w * h).map(|_| 64 + rng.below(877) as u16).collect();
    let cb: Vec<u16> = (0..cw * ch).map(|_| 64 + rng.below(897) as u16).collect();
    let cr: Vec<u16> = (0..cw * ch).map(|_| 64 + rng.below(897) as u16).collect();
    let bytes = |v: &[u16]| v.iter().flat_map(|s| s.to_le_bytes()).collect::<Vec<u8>>();
    let planes = vec![
        Plane { data: bytes(&y), width: w, height: h, row_bytes: w as usize * 2 },
        Plane { data: bytes(&cb), width: cw, height: ch, row_bytes: cw as usize * 2 },
        Plane { data: bytes(&cr), width: cw, height: ch, row_bytes: cw as usize * 2 },
    ];
    let frame = VideoFrame::from_planes(w, h, layout, planes, color());
    Source { frame, w, h, sub, y, cb, cr }
}

fn bt709_inverse_oetf(e: f64) -> f64 {
    let a = e.abs();
    let l = if a < 0.081 { a / 4.5 } else { ((a + 0.099) / 1.099).powf(1.0 / 0.45) };
    l.copysign(e)
}

/// Bilinear in a `w`×`h` grid of values at sample-index position (u, v), clamped at the edges.
fn bilinear(grid: &[f64], w: u32, h: u32, u: f64, v: f64) -> f64 {
    let at = |i: f64, j: f64| {
        let i = (i.max(0.0) as u32).min(w - 1);
        let j = (j.max(0.0) as u32).min(h - 1);
        grid[(j * w + i) as usize]
    };
    let (i0, j0) = (u.floor(), v.floor());
    let (tx, ty) = (u - i0, v - j0);
    let top = at(i0, j0) * (1.0 - tx) + at(i0 + 1.0, j0) * tx;
    let bottom = at(i0, j0 + 1.0) * (1.0 - tx) + at(i0 + 1.0, j0 + 1.0) * tx;
    top * (1.0 - ty) + bottom * ty
}

impl Source {
    /// Scene-linear RGB at source luma position `q` (sample-index coordinates; pixel i at i).
    fn linear_at(&self, qx: f64, qy: f64) -> [f64; 3] {
        let ny: Vec<f64> = self.y.iter().map(|&v| (v as f64 - 64.0) / 876.0).collect();
        let nb: Vec<f64> = self.cb.iter().map(|&v| (v as f64 - 512.0) / 896.0).collect();
        let nr: Vec<f64> = self.cr.iter().map(|&v| (v as f64 - 512.0) / 896.0).collect();
        let (cw, ch) = (self.w.div_ceil(1 << self.sub.0), self.h.div_ceil(1 << self.sub.1));
        let yv = bilinear(&ny, self.w, self.h, qx, qy);
        // Chroma "left": horizontally co-sited (offset 0), vertically centred (0.5).
        let (fx, fy) = ((1u32 << self.sub.0) as f64, (1u32 << self.sub.1) as f64);
        let ox = 0.0;
        let oy = if self.sub.1 > 0 { 0.5 } else { 0.0 };
        let (u, v) = ((qx - ox * (fx - 1.0)) / fx, (qy - oy * (fy - 1.0)) / fy);
        let b = bilinear(&nb, cw, ch, u, v);
        let r = bilinear(&nr, cw, ch, u, v);
        let (kr, kb) = (0.2126, 0.0722);
        let kg = 1.0 - kr - kb;
        let rr = yv + 2.0 * (1.0 - kr) * r;
        let bb = yv + 2.0 * (1.0 - kb) * b;
        let gg = (yv - kr * rr - kb * bb) / kg;
        [bt709_inverse_oetf(rr), bt709_inverse_oetf(gg), bt709_inverse_oetf(bb)]
    }

    /// Linear RGB of luma pixel (x, y) at 1:1.
    fn pixel(&self, x: u32, y: u32) -> [f64; 3] {
        self.linear_at(x as f64, y as f64)
    }
}

/// The tolerance: a few f16 steps around 0..1, relative above 1.
fn close(a: f64, b: f64) -> bool {
    (a - b).abs() <= 2e-3 + 2e-3 * b.abs()
}

struct Ctx {
    gpu: Gpu,
    up: Uploader,
    comp: Compositor,
}

impl Ctx {
    fn upload(&mut self, s: &Source) -> GpuFrame {
        self.up.upload(&self.gpu, &s.frame).unwrap()
    }

    fn upload_frame(&mut self, f: &VideoFrame) -> GpuFrame {
        self.up.upload(&self.gpu, f).unwrap()
    }

    fn compose(&mut self, w: u32, h: u32, layers: &[Layer<'_>]) -> Vec<f32> {
        let target = Compositor::target(&self.gpu, w, h).unwrap();
        self.comp.compose(&self.gpu, &target, layers).unwrap();
        read_texture(&self.gpu, &target).unwrap().2
    }
}

fn ctx() -> Option<Ctx> {
    let gpu = gpu()?;
    let comp = Compositor::new(&gpu);
    Some(Ctx { gpu, up: Uploader::new(), comp })
}

#[test]
fn cross_dissolve_of_two_layers_blends_in_linear_light() {
    let Some(mut c) = ctx() else { return };
    // Two different layouts in one composite: 4:4:4 below, 4:2:0 above.
    let a = source(64, 48, (0, 0), 1);
    let b = source(64, 48, (1, 1), 2);
    let (ga, gb) = (c.upload(&a), c.upload(&b));
    let mut worst = 0f64;
    for t in [0.0f32, 0.25, 0.5, 0.75, 1.0] {
        let layers = [
            Layer { frame: &ga, transform: Affine::IDENTITY, opacity: 1.0, crop: None, blend: Blend::Over },
            Layer { frame: &gb, transform: Affine::IDENTITY, opacity: t, crop: None, blend: Blend::Over },
        ];
        let out = c.compose(64, 48, &layers);
        for y in 0..48 {
            for x in 0..64 {
                let (la, lb) = (a.pixel(x, y), b.pixel(x, y));
                let i = ((y * 64 + x) * 4) as usize;
                for k in 0..3 {
                    let want = la[k] * (1.0 - t as f64) + lb[k] * t as f64;
                    let got = out[i + k] as f64;
                    worst = worst.max((got - want).abs());
                    assert!(close(got, want), "t={t} ({x},{y}) channel {k}: {got} vs {want}");
                }
                assert!((out[i + 3] - 1.0).abs() < 1e-3, "alpha {}", out[i + 3]);
            }
        }
    }
    eprintln!("dissolve: worst linear difference {worst:.5}");
    assert_eq!(c.comp.compiled, 2, "one pipeline per layout");
}

#[test]
fn opacity_scale_and_translation_over_a_background() {
    let Some(mut c) = ctx() else { return };
    let a = source(32, 16, (1, 0), 3);
    let ga = c.upload(&a);
    let bg = [0.2f64, 0.1, 0.05, 1.0];
    c.comp.settings.background = bg;
    // Twice the size, 10 px right and 6 px down, at half opacity, into 96×48.
    let t = Affine::scale(2.0, 2.0).then(Affine::translate(10.0, 6.0));
    let layers = [Layer { frame: &ga, transform: t, opacity: 0.5, crop: None, blend: Blend::Over }];
    let out = c.compose(96, 48, &layers);
    let mut inside = 0;
    for y in 0..48u32 {
        for x in 0..96u32 {
            let i = ((y * 96 + x) * 4) as usize;
            let (sx, sy) = ((x as f64 + 0.5 - 10.0) / 2.0, (y as f64 + 0.5 - 6.0) / 2.0);
            let covered = (0.0..32.0).contains(&sx) && (0.0..16.0).contains(&sy);
            for k in 0..3 {
                let want = if covered {
                    inside += 1;
                    0.5 * a.linear_at(sx - 0.5, sy - 0.5)[k] + 0.5 * bg[k]
                } else {
                    bg[k]
                };
                let got = out[i + k] as f64;
                assert!(close(got, want), "({x},{y}) channel {k}: {got} vs {want} (covered {covered})");
            }
        }
    }
    assert_eq!(inside, 64 * 32 * 3);
}

#[test]
fn pixel_exact_offset_crop_and_rotation() {
    let Some(mut c) = ctx() else { return };
    let a = source(40, 24, (1, 1), 4);
    let ga = c.upload(&a);
    c.comp.settings.background = [0.0; 4];
    // A whole-pixel offset takes the 1:1 path: every pixel is exact.
    let crop = Rect { x0: 4.0, y0: 2.0, x1: 20.0, y1: 24.0 };
    let t = Affine::translate(7.0, -2.0);
    let out =
        c.compose(48, 32, &[Layer { frame: &ga, transform: t, opacity: 1.0, crop: Some(crop), blend: Blend::Over }]);
    for y in 0..32u32 {
        for x in 0..48u32 {
            let i = ((y * 48 + x) * 4) as usize;
            let (sx, sy) = (x as i64 - 7, y as i64 + 2);
            let shown = (4..20).contains(&sx) && (2..24).contains(&sy);
            let want = if shown { a.pixel(sx as u32, sy as u32) } else { [0.0; 3] };
            for k in 0..3 {
                assert!(close(out[i + k] as f64, want[k]), "({x},{y}) {k}: {} vs {}", out[i + k], want[k]);
            }
            assert_eq!(out[i + 3], if shown { 1.0 } else { 0.0 }, "alpha at ({x},{y})");
        }
    }
    // A quarter turn: output pixel (x, y) shows source pixel (W − 1 − y, x) for a W-wide source
    // rotated into an H×W output.
    let rot = Affine::rotate(90.0).then(Affine::translate(0.0, 40.0));
    let out = c.compose(24, 40, &[Layer::new(&ga, rot)]);
    for y in 0..40u32 {
        for x in 0..24u32 {
            let i = ((y * 24 + x) * 4) as usize;
            let want = a.pixel(39 - y, x);
            for k in 0..3 {
                assert!(close(out[i + k] as f64, want[k]), "rotated ({x},{y}) {k}: {} vs {}", out[i + k], want[k]);
            }
        }
    }
}

#[test]
fn a_uhd_layer_converts_only_the_output_pixels_it_covers() {
    // A 4:2:2 UHD-shaped (16:9) source downscaled 4× into a quarter of the output: the composite
    // samples the source at output resolution, bilinearly, and matches the reference there.
    let Some(mut c) = ctx() else { return };
    let a = source(256, 144, (1, 0), 5);
    let ga = c.upload(&a);
    let t = Affine::fit_into(256, 144, 1.0, 0.0, 0.0, 64.0, 36.0);
    let out = c.compose(128, 72, &[Layer::new(&ga, t)]);
    for y in 0..36u32 {
        for x in 0..64u32 {
            let i = ((y * 128 + x) * 4) as usize;
            let (sx, sy) = ((x as f64 + 0.5) * 4.0, (y as f64 + 0.5) * 4.0);
            let want = a.linear_at(sx - 0.5, sy - 0.5);
            for k in 0..3 {
                assert!(close(out[i + k] as f64, want[k]), "({x},{y}) {k}: {} vs {}", out[i + k], want[k]);
            }
        }
    }
    // Outside the layer: the default opaque black background.
    let i = ((50 * 128 + 100) * 4) as usize;
    assert_eq!(&out[i..i + 4], &[0.0, 0.0, 0.0, 1.0]);
}

#[test]
fn uploads_reuse_staging_buffers_and_textures() {
    let Some(mut c) = ctx() else { return };
    let a = source(64, 48, (1, 1), 6);
    let mut frames = Vec::new();
    for _ in 0..40 {
        let g = c.upload(&a);
        // Hold a few frames (a GPU frame cache), release the rest.
        frames.push(g);
        if frames.len() > 3 {
            frames.remove(0);
        }
    }
    c.gpu.wait();
    let counters = c.up.counters();
    assert_eq!(counters.uploads, 40);
    assert!(counters.staging_buffers_created <= splice_render::upload::RING as u64, "{counters:?}");
    // Three planes per frame; at most the held frames plus the ring in flight are distinct.
    assert!(counters.textures_created <= 3 * (4 + splice_render::upload::RING as u64), "{counters:?}");
}

fn linear_rgb_color() -> ColorInfo {
    // RGB, full range, BT.709 primaries, linear transfer: what is sampled is light.
    ColorInfo::from_raw(RawColor { space: 0, range: 2, primaries: 1, trc: 8, chroma_location: 1 }, true, false, 1)
}

/// Scaling filters premultiplied values: opaque red beside a transparent pixel of any colour,
/// half way between them, is red at half alpha (review: transparent black gave
/// (0.25, 0, 0, 0.5) and transparent blue (0.25, 0, 0.25, 0.5)).
#[test]
fn transparent_colour_does_not_bleed_into_scaled_output() {
    let Some(mut c) = ctx() else { return };
    c.comp.settings.background = [0.0; 4];
    for hidden in [[0u8, 0, 0], [0, 0, 255], [255, 255, 255]] {
        let f = VideoFrame::from_planes(
            2,
            1,
            layout_of(Pixel::RGBA).unwrap(),
            vec![Plane {
                width: 2,
                height: 1,
                row_bytes: 8,
                data: vec![255, 0, 0, 255, hidden[0], hidden[1], hidden[2], 0],
            }],
            linear_rgb_color(),
        );
        let g = c.upload_frame(&f);
        let out = c.compose(1, 1, &[Layer::new(&g, Affine::scale(0.5, 1.0))]);
        for (got, want) in out.iter().zip([0.5f32, 0.0, 0.0, 0.5]) {
            assert!((got - want).abs() < 2e-3, "RGBA, transparent {hidden:?}: {out:?}");
        }
    }
    // The same through Y'CbCr 4:4:4 with alpha (ProRes 4444's layout): an opaque grey beside a
    // transparent saturated pixel stays grey.
    let layout = layout_of(Pixel::YUVA444P10LE).unwrap();
    let px = |y: u16, cb: u16, cr: u16, a: u16| [y, cb, cr, a];
    let (opaque, hidden) = (px(502, 512, 512, 1023), px(250, 960, 100, 0));
    let plane = |i: usize| Plane {
        width: 2,
        height: 1,
        row_bytes: 4,
        data: [opaque[i], hidden[i]].iter().flat_map(|v| v.to_le_bytes()).collect(),
    };
    let f = VideoFrame::from_planes(2, 1, layout, (0..4).map(plane).collect(), color());
    let g = c.upload_frame(&f);
    let out = c.compose(1, 1, &[Layer::new(&g, Affine::scale(0.5, 1.0))]);
    let grey = bt709_inverse_oetf((502.0 - 64.0) / 876.0);
    for (k, want) in [grey * 0.5, grey * 0.5, grey * 0.5, 0.5].into_iter().enumerate() {
        assert!(close(out[k] as f64, want), "Y'CbCrA channel {k}: {out:?}, want grey {grey} at half alpha");
    }
}

/// A source whose colour is already multiplied by alpha is divided by it before the transfer
/// function (a mutation that multiplied instead survived the review).
#[test]
fn premultiplied_sources_are_unpremultiplied() {
    let Some(mut c) = ctx() else { return };
    c.comp.settings.background = [0.0; 4];
    // Red at half alpha, premultiplied: stored (0.5, 0, 0, 0.5); with a gamma-2.2 transfer the
    // straight signal 1.0 must be linearised, not 0.5 (or 0.25).
    let color =
        ColorInfo::from_raw(RawColor { space: 0, range: 2, primaries: 1, trc: 4, chroma_location: 1 }, true, false, 1);
    let mut f = VideoFrame::from_planes(
        1,
        1,
        layout_of(Pixel::RGBA64LE).unwrap(),
        vec![Plane {
            width: 1,
            height: 1,
            row_bytes: 8,
            data: [32768u16, 0, 0, 32768].iter().flat_map(|v| v.to_le_bytes()).collect(),
        }],
        color,
    );
    f.alpha = splice_media::AlphaMode::Premultiplied;
    let g = c.upload_frame(&f);
    let out = c.compose(1, 1, &[Layer::new(&g, Affine::IDENTITY)]);
    let a = 32768.0 / 65535.0;
    let want = [1.0f64 * a, 0.0, 0.0, a]; // straight 1.0 → linear 1.0, then premultiplied by a
    for k in 0..4 {
        assert!((out[k] as f64 - want[k]).abs() < 2e-3, "channel {k}: {out:?} vs {want:?}");
    }
}

/// A frame that is still referenced keeps its textures: uploading more frames never changes
/// it (review: a texture taken out of a dropped frame was reused and turned from red to blue).
/// Only when the last reference drops do its textures go back to the pool.
#[test]
fn a_retained_frame_never_changes_under_its_consumer() {
    let Some(mut c) = ctx() else { return };
    c.comp.settings.background = [0.0; 4];
    let one = |rgba: [u8; 4]| {
        VideoFrame::from_planes(
            1,
            1,
            layout_of(Pixel::RGBA).unwrap(),
            vec![Plane { width: 1, height: 1, row_bytes: 4, data: rgba.to_vec() }],
            linear_rgb_color(),
        )
    };
    let red = std::sync::Arc::new(c.upload_frame(&one([255, 0, 0, 255])));
    let held = red.clone(); // a cache entry, say
    drop(red);
    for _ in 0..8 {
        let blue = c.upload_frame(&one([0, 0, 255, 255]));
        drop(blue);
    }
    let out = c.compose(1, 1, &[Layer::new(&held, Affine::IDENTITY)]);
    assert!((out[0] - 1.0).abs() < 1e-3 && out[2].abs() < 1e-3, "the retained frame changed: {out:?}");
    let before = c.up.counters().textures_created;
    drop(held);
    let _again = c.upload_frame(&one([0, 255, 0, 255]));
    assert_eq!(c.up.counters().textures_created, before, "the released texture is reused");
}

/// The monitor applies the frame's pixel aspect ratio: 720×576 with 16:15 pixels is 4:3, so in
/// a 1024×576 window it is 768 wide, centred (review: the monitor assumed square pixels and
/// showed it 5:4).
#[test]
fn the_monitor_applies_the_pixel_aspect_ratio() {
    let Some(mut c) = ctx() else { return };
    let mut f = source(720, 576, (1, 1), 7).frame;
    f.sample_aspect_ratio = splice_media::Rational::new(16, 15);
    let g = c.upload_frame(&f);
    assert_eq!(g.sample_aspect_ratio, splice_media::Rational::new(16, 15));
    let t = Affine::fit_frame(&g, 1024, 576);
    let (x0, _) = t.apply(0.0, 0.0);
    let (x1, y1) = t.apply(720.0, 576.0);
    assert!(((x1 - x0) - 768.0).abs() < 1e-9 && (y1 - 576.0).abs() < 1e-9, "{t:?}");
    assert!((x0 - 128.0).abs() < 1e-9, "centred: {x0}");
    assert!(((x1 - x0) / y1 - 4.0 / 3.0).abs() < 1e-12);
}

/// Independently computed RGB → XYZ for xy chromaticities with a D65 white (the standard
/// normalised primary matrix), for checking the compositor's primaries conversion.
fn npm(p: [[f64; 2]; 3]) -> [[f64; 3]; 3] {
    let w = [0.3127 / 0.3290, 1.0, (1.0 - 0.3127 - 0.3290) / 0.3290];
    let col = |c: [f64; 2]| [c[0] / c[1], 1.0, (1.0 - c[0] - c[1]) / c[1]];
    let (r, g, b) = (col(p[0]), col(p[1]), col(p[2]));
    let m = [[r[0], g[0], b[0]], [r[1], g[1], b[1]], [r[2], g[2], b[2]]];
    let inv = inverse3(m);
    let s: Vec<f64> = (0..3).map(|i| (0..3).map(|k| inv[i][k] * w[k]).sum()).collect();
    [
        [m[0][0] * s[0], m[0][1] * s[1], m[0][2] * s[2]],
        [m[1][0] * s[0], m[1][1] * s[1], m[1][2] * s[2]],
        [m[2][0] * s[0], m[2][1] * s[1], m[2][2] * s[2]],
    ]
}

fn inverse3(m: [[f64; 3]; 3]) -> [[f64; 3]; 3] {
    // Gauss-Jordan, independent of the library's cofactor inverse.
    let mut a = [[0.0; 6]; 3];
    for i in 0..3 {
        a[i][..3].copy_from_slice(&m[i]);
        a[i][3 + i] = 1.0;
    }
    for c in 0..3 {
        let p = (c..3).max_by(|&x, &y| a[x][c].abs().total_cmp(&a[y][c].abs())).unwrap();
        a.swap(c, p);
        let d = a[c][c];
        for v in a[c].iter_mut() {
            *v /= d;
        }
        for r in 0..3 {
            if r != c {
                let f = a[r][c];
                for k in 0..6 {
                    a[r][k] -= f * a[c][k];
                }
            }
        }
    }
    [0, 1, 2].map(|i| [a[i][3], a[i][4], a[i][5]])
}

/// Layers with different primaries do not composite as if they were the same: linear BT.709
/// red and linear BT.2020 red into a BT.709 target are different colours, and BT.2020 red is
/// what the standard matrices say (review: both came out (1, 0, 0)).
#[test]
fn layers_are_converted_into_the_target_primaries() {
    let Some(mut c) = ctx() else { return };
    c.comp.settings.background = [0.0; 4];
    let red = |code: i32| {
        let color = ColorInfo::from_raw(
            RawColor { space: 0, range: 2, primaries: code, trc: 8, chroma_location: 1 },
            true,
            false,
            1,
        );
        VideoFrame::from_planes(
            1,
            1,
            layout_of(Pixel::RGBA).unwrap(),
            vec![Plane { width: 1, height: 1, row_bytes: 4, data: vec![255, 0, 0, 255] }],
            color,
        )
    };
    let p709 = [[0.640, 0.330], [0.300, 0.600], [0.150, 0.060]];
    let p2020 = [[0.708, 0.292], [0.170, 0.797], [0.131, 0.046]];
    let to709 = {
        let (a, b) = (npm(p2020), inverse3(npm(p709)));
        (0..3)
            .map(|i| (0..3).map(|j| (0..3).map(|k| b[i][k] * a[k][j]).sum::<f64>()).collect::<Vec<_>>())
            .collect::<Vec<_>>()
    };
    for (code, want) in [(1, [1.0, 0.0, 0.0]), (9, [to709[0][0], to709[1][0], to709[2][0]])] {
        let g = c.upload_frame(&red(code));
        let out = c.compose(1, 1, &[Layer::new(&g, Affine::IDENTITY)]);
        for k in 0..3 {
            assert!(
                (out[k] as f64 - want[k]).abs() < 2e-3 * want[k].abs().max(1.0),
                "primaries {code}: {out:?} vs {want:?}"
            );
        }
    }
    // 2020 red is outside 709: more than 1 in red, negative green and blue.
    assert!(to709[0][0] > 1.6 && to709[1][0] < -0.1 && to709[2][0] < 0.0);
    // Into a BT.2020 target, BT.709 red is inside: the inverse direction.
    c.comp.settings.target_primaries = splice_media::Primaries::Bt2020;
    let g = c.upload_frame(&red(1));
    let out = c.compose(1, 1, &[Layer::new(&g, Affine::IDENTITY)]);
    let to2020 = {
        let (a, b) = (npm(p709), inverse3(npm(p2020)));
        [0, 1, 2].map(|i| (0..3).map(|k| b[i][k] * a[k][0]).sum::<f64>())
    };
    for k in 0..3 {
        assert!((out[k] as f64 - to2020[k]).abs() < 2e-3, "709 red in a 2020 target: {out:?} vs {to2020:?}");
    }
}
