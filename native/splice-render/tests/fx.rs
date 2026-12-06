//! Masks, the chroma key, the stabilised picture and the matte view on the GPU, checked per pixel
//! against the CPU formulas (`splice_render::fx`, the reference's `effects_engine.py`).

use splice_media::color::RawColor;
use splice_media::{ColorInfo, Pixel, Plane, VideoFrame, frame::layout_of};
use splice_render::{Affine, Compositor, Key, Layer, LayerFx, Mask, MaskShape, Stabilised, Uploader, read_texture};

mod common;
use common::gpu;

fn bt709() -> ColorInfo {
    ColorInfo::from_raw(RawColor { space: 1, range: 1, primaries: 1, trc: 1, chroma_location: 1 }, false, false, 1080)
}

fn bt709_inverse_oetf(e: f64) -> f64 {
    let a = e.abs();
    let l = if a < 0.081 { a / 4.5 } else { ((a + 0.099) / 1.099).powf(1.0 / 0.45) };
    l.copysign(e)
}

/// A 10-bit 4:4:4 Y'CbCr frame from a per-pixel function.
fn yuv444(w: u32, h: u32, f: impl Fn(u32, u32) -> [u16; 3]) -> VideoFrame {
    let mut planes = vec![Vec::new(), Vec::new(), Vec::new()];
    for y in 0..h {
        for x in 0..w {
            let v = f(x, y);
            for k in 0..3 {
                planes[k].extend_from_slice(&v[k].to_le_bytes());
            }
        }
    }
    let planes =
        planes.into_iter().map(|data| Plane { data, width: w, height: h, row_bytes: w as usize * 2 }).collect();
    VideoFrame::from_planes(w, h, layout_of(Pixel::YUV444P10LE).unwrap(), planes, bt709())
}

/// Linear R'G'B' of normalised Y'CbCr (BT.709).
fn linear(y: f64, cb: f64, cr: f64) -> [f64; 3] {
    let (kr, kb) = (0.2126, 0.0722);
    let kg = 1.0 - kr - kb;
    let r = y + 2.0 * (1.0 - kr) * cr;
    let b = y + 2.0 * (1.0 - kb) * cb;
    let g = (y - kr * r - kb * b) / kg;
    [bt709_inverse_oetf(r), bt709_inverse_oetf(g), bt709_inverse_oetf(b)]
}

struct Ctx {
    up: Uploader,
    comp: Compositor,
    gpu: common::TestGpu,
}

impl Ctx {
    fn compose(&mut self, w: u32, h: u32, layers: &[Layer<'_>]) -> Vec<f32> {
        let target = Compositor::target(&self.gpu, w, h).unwrap();
        self.comp.compose(&self.gpu, &target, layers).unwrap();
        read_texture(&self.gpu, &target).unwrap().2
    }
}

fn ctx() -> Option<Ctx> {
    let gpu = gpu()?;
    let mut comp = Compositor::new(&gpu);
    comp.settings.background = [0.0; 4];
    Some(Ctx { gpu, up: Uploader::new(), comp })
}

fn mask(shape: MaskShape) -> Mask {
    Mask {
        shape,
        x: 0.5,
        y: 0.5,
        w: 0.5,
        h: 0.5,
        angle: 0.0,
        feather: 0.0,
        expansion: 0.0,
        opacity: 1.0,
        invert: false,
    }
}

/// Every pixel's alpha against `masks_alpha` at its centre: feathered edges to f16 precision,
/// hard edges exactly except where the signed distance is within float noise of zero.
#[test]
fn masks_match_the_cpu_formulas() {
    let Some(mut c) = ctx() else { return };
    let (w, h) = (96u32, 64u32);
    let frame = yuv444(w, h, |_, _| [500, 512, 512]);
    let g = c.up.upload(&c.gpu, &frame).unwrap();
    let aspect = w as f64 / h as f64;
    let cases: Vec<Vec<Mask>> = vec![
        vec![Mask { feather: 0.08, angle: 0.4, ..mask(MaskShape::Rectangle) }],
        vec![Mask { feather: 0.05, expansion: 0.03, x: 0.4, w: 0.6, h: 0.3, ..mask(MaskShape::Ellipse) }],
        vec![Mask {
            feather: 0.1,
            opacity: 0.7,
            invert: true,
            angle: -0.3,
            ..mask(MaskShape::Polygon(vec![[-0.5, -0.4], [0.6, -0.2], [0.1, 0.5], [-0.2, 0.1]]))
        }],
        vec![
            Mask { feather: 0.0, ..mask(MaskShape::Ellipse) },
            Mask { feather: 0.02, x: 0.15, y: 0.2, w: 0.2, h: 0.3, ..mask(MaskShape::Rectangle) },
            Mask {
                x: 0.8,
                y: 0.8,
                w: 0.3,
                h: 0.3,
                ..mask(MaskShape::Polygon(vec![[-0.5, -0.5], [0.5, -0.5], [0.0, 0.5]]))
            },
        ],
    ];
    for (n, masks) in cases.into_iter().enumerate() {
        let layer = Layer {
            fx: Some(LayerFx { masks: masks.clone(), ..Default::default() }),
            ..Layer::new(&g, Affine::IDENTITY)
        };
        let out = c.compose(w, h, &[layer]);
        let mut hard_misses = 0;
        for y in 0..h {
            for x in 0..w {
                let (u, v) = ((x as f64 + 0.5) / w as f64, (y as f64 + 0.5) / h as f64);
                let want = splice_render::fx::masks_alpha(&masks, u, v, aspect);
                let got = out[((y * w + x) * 4 + 3) as usize] as f64;
                if (got - want).abs() > 2e-3 {
                    // A hard edge decided the other way by float rounding (one pixel width at most).
                    let nudged = [-1e-4, 1e-4].iter().any(|d| {
                        (splice_render::fx::masks_alpha(&masks, u + d, v, aspect) - got).abs() < 2e-3
                            || (splice_render::fx::masks_alpha(&masks, u, v + d, aspect) - got).abs() < 2e-3
                    });
                    assert!(nudged, "case {n}: pixel ({x}, {y}) alpha {got} vs {want}");
                    hard_misses += 1;
                }
            }
        }
        assert!(hard_misses <= 4, "case {n}: {hard_misses} hard-edge pixels differ");
    }
}

/// The key's matte and despilled chroma, on Y'CbCr and on R'G'B' sources.
#[test]
fn chroma_key_matches_the_cpu_formulas() {
    let Some(mut c) = ctx() else { return };
    // A ramp of chroma across x, two rows of luma.
    let (w, h) = (64u32, 2u32);
    let code = |x: u32| -> (u16, u16) { ((180 + x * 9) as u16, (300 + x * 5) as u16) };
    let frame = yuv444(w, h, |x, y| {
        let (cb, cr) = code(x);
        [if y == 0 { 400 } else { 700 }, cb, cr]
    });
    let g = c.up.upload(&c.gpu, &frame).unwrap();
    let key = Key::new([0x20, 0xc0, 0x40], splice_render::fx::key_matrix("bt709"), 10.0, 40.0, 80.0, 20.0, 30.0, false);
    let layer =
        Layer { fx: Some(LayerFx { key: Some(key), ..Default::default() }), ..Layer::new(&g, Affine::IDENTITY) };
    let out = c.compose(w, h, &[layer]);
    for y in 0..h {
        for x in 0..w {
            let (cb, cr) = code(x);
            let (nb, nr) = ((cb as f64 - 512.0) / 896.0, (cr as f64 - 512.0) / 896.0);
            let (rb, rr) = (128.0 / 255.0 + nb * 224.0 / 255.0, 128.0 / 255.0 + nr * 224.0 / 255.0);
            let a = key.alpha(rb, rr);
            let (db, dr) = key.despill(rb, rr);
            let (db, dr) = ((db - 128.0 / 255.0) * 255.0 / 224.0, (dr - 128.0 / 255.0) * 255.0 / 224.0);
            let ny = ((if y == 0 { 400.0 } else { 700.0 }) - 64.0) / 876.0;
            let lin = linear(ny, db, dr);
            let px = &out[((y * w + x) * 4) as usize..][..4];
            assert!((px[3] as f64 - a).abs() < 2e-3, "({x}, {y}) alpha {} vs {a}", px[3]);
            for k in 0..3 {
                let want = lin[k] * a;
                assert!(
                    (px[k] as f64 - want).abs() < 3e-3 + 3e-3 * want.abs(),
                    "({x}, {y}) channel {k}: {} vs {want}",
                    px[k]
                );
            }
        }
    }
    // R'G'B' (8-bit RGBA, BT.709 transfer): converted to Cb/Cr with the key's matrix and back.
    let colours: [[u8; 3]; 4] = [[0x20, 0xc0, 0x40], [0x40, 0xb0, 0x50], [200, 150, 120], [128, 128, 128]];
    let data: Vec<u8> = colours.iter().flat_map(|c| [c[0], c[1], c[2], 255]).collect();
    let rgb_color =
        ColorInfo::from_raw(RawColor { space: 0, range: 2, primaries: 1, trc: 1, chroma_location: 1 }, true, false, 1);
    let f = VideoFrame::from_planes(
        4,
        1,
        layout_of(Pixel::RGBA).unwrap(),
        vec![Plane { data, width: 4, height: 1, row_bytes: 16 }],
        rgb_color,
    );
    let g = c.up.upload(&c.gpu, &f).unwrap();
    let layer =
        Layer { fx: Some(LayerFx { key: Some(key), ..Default::default() }), ..Layer::new(&g, Affine::IDENTITY) };
    let out = c.compose(4, 1, &[layer]);
    let (kr, kb) = (key.kr, key.kb);
    for (x, col) in colours.iter().enumerate() {
        let [r, gg, b] = col.map(|v| v as f64 / 255.0);
        let y = kr * r + (1.0 - kr - kb) * gg + kb * b;
        let (cb, cr) = ((b - y) / (2.0 * (1.0 - kb)), (r - y) / (2.0 * (1.0 - kr)));
        let (rb, rr) = (128.0 / 255.0 + cb * 224.0 / 255.0, 128.0 / 255.0 + cr * 224.0 / 255.0);
        let a = key.alpha(rb, rr);
        let (db, dr) = key.despill(rb, rr);
        let lin = linear(y, (db - 128.0 / 255.0) * 255.0 / 224.0, (dr - 128.0 / 255.0) * 255.0 / 224.0);
        let px = &out[x * 4..][..4];
        assert!((px[3] as f64 - a).abs() < 2e-3, "RGB {col:?} alpha {} vs {a}", px[3]);
        for k in 0..3 {
            let want = lin[k] * a;
            assert!(
                (px[k] as f64 - want).abs() < 3e-3 + 3e-3 * want.abs(),
                "RGB {col:?} channel {k}: {} vs {want}",
                px[k]
            );
        }
    }
}

/// A stabilised picture reads its source through the frame's transform; outside the source it
/// is opaque black. Masks stay on the stabilised picture's coordinates.
#[test]
fn a_stabilised_picture_reads_through_its_transform() {
    let Some(mut c) = ctx() else { return };
    let (w, h) = (32u32, 24u32);
    let frame = yuv444(w, h, |x, y| [(100 + x * 20) as u16, (300 + y * 20) as u16, 512]);
    let g = c.up.upload(&c.gpu, &frame).unwrap();
    // The stabilised picture at (x, y) shows the source at (x + 3, y - 2).
    let inner = Affine::translate(3.0, -2.0);
    let fx = LayerFx { stabilised: Some(Stabilised { inner }), ..Default::default() };
    let layer = Layer { fx: Some(fx), ..Layer::new(&g, Affine::IDENTITY) };
    let out = c.compose(w, h, &[layer]);
    for y in 0..h {
        for x in 0..w {
            let px = &out[((y * w + x) * 4) as usize..][..4];
            let (sx, sy) = (x as i32 + 3, y as i32 - 2);
            if sx >= w as i32 || sy < 0 {
                assert!(px[3] > 0.999 && px[..3].iter().all(|v| v.abs() < 1e-3), "({x}, {y}) outside: {px:?}");
                continue;
            }
            let lin = linear(((100 + sx * 20) as f64 - 64.0) / 876.0, ((300 + sy * 20) as f64 - 512.0) / 896.0, 0.0);
            for k in 0..3 {
                assert!(
                    (px[k] as f64 - lin[k]).abs() < 3e-3 + 3e-3 * lin[k].abs(),
                    "({x}, {y}) channel {k}: {px:?} vs {lin:?}"
                );
            }
        }
    }
    // The matte view: the alpha of a half-opacity layer with a mask, as opaque grey (linear light).
    let m = Mask { feather: 0.2, ..mask(MaskShape::Ellipse) };
    let fx = LayerFx { masks: vec![m.clone()], matte_view: true, ..Default::default() };
    let layer = Layer { opacity: 0.5, fx: Some(fx), ..Layer::new(&g, Affine::IDENTITY) };
    let out = c.compose(w, h, &[layer]);
    for y in 0..h {
        for x in 0..w {
            let a = m.coverage((x as f64 + 0.5) / w as f64, (y as f64 + 0.5) / h as f64, w as f64 / h as f64) * 0.5;
            let px = &out[((y * w + x) * 4) as usize..][..4];
            let want = bt709_inverse_oetf(a);
            assert!(px[3] > 0.999 && (px[0] as f64 - want).abs() < 2e-3, "matte ({x}, {y}): {px:?} vs {want}");
        }
    }
}
