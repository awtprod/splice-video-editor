//! Chroma siting with real chroma edges, matrices the zscale test does not cover, and frames the
//! GPU cannot hold. Frames are built by hand so every sample is known.
//!
//! The reference is computed here in f64 from the H.273 definitions: chroma sample (i, j) of a
//! subsampled plane sits at luma position (f·i + ox, f·j + oy), where (ox, oy) is (0, ½) for
//! "left" (MPEG-2/H.264 4:2:0), (½, ½) for "centre" (MPEG-1/JPEG) and (0, 0) for "top-left"
//! (4:2:2 and DV/BT.2020 4:2:0), and luma pixels between chroma samples are interpolated
//! linearly from the two (or four) nearest, clamped at the picture edge.

use splice_media::color::RawColor;
use splice_media::{ColorInfo, Pixel, Plane, VideoFrame, frame::layout_of};
use splice_render::{Converter, Error, Gpu, GpuOptions, Output};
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

fn plane(data: Vec<u8>, w: u32, h: u32) -> Plane {
    Plane { row_bytes: w as usize, data, width: w, height: h }
}

/// The two chroma samples (of `n`, sitting at f·i + o) around luma position x and the weight
/// of the second.
fn sited(n: usize, f: f64, o: f64, x: f64) -> (usize, usize, f64) {
    let u = (x - o) / f;
    let i0 = u.floor();
    let t = u - i0;
    let clamp = |i: f64| (i.max(0.0) as usize).min(n - 1);
    (clamp(i0), clamp(i0 + 1.0), t)
}

#[test]
fn chroma_siting_is_honoured_at_chroma_edges() {
    let Some(gpu) = gpu() else { return };
    let mut conv = Converter::new(&gpu);
    let (kr, kb) = (0.2126f64, 0.0722f64);
    let mut worst = 0f64;
    // (H.273 chroma_location code, name, horizontal offset, vertical offset) for f = 2.
    let sitings = [(1, "left", 0.0, 0.5), (2, "centre", 0.5, 0.5), (3, "top-left", 0.0, 0.0)];
    for (pix, name, log2_h) in [(Pixel::YUV420P, "4:2:0", 1u32), (Pixel::YUV422P, "4:2:2", 0)] {
        for (w, h) in [(64u32, 48u32), (65, 47)] {
            let (cw, ch) = (w.div_ceil(2), h.div_ceil(1 << log2_h));
            let mut rng = tm::Rng::new((w * 31 + h) as u64 + log2_h as u64);
            // Luma flat at mid grey; chroma a random field, so every chroma sample is an edge.
            let y = vec![128u8; (w * h) as usize];
            let cb: Vec<u8> = (0..cw * ch).map(|_| 16 + rng.below(224) as u8).collect();
            let cr: Vec<u8> = (0..cw * ch).map(|_| 16 + rng.below(224) as u8).collect();
            for (code, siting, ox, oy) in sitings {
                let color = ColorInfo::from_raw(
                    RawColor { space: 1, range: 2, primaries: 1, trc: 1, chroma_location: code },
                    false,
                    false,
                    h,
                );
                let frame = VideoFrame::from_planes(
                    w,
                    h,
                    layout_of(pix).unwrap(),
                    vec![plane(y.clone(), w, h), plane(cb.clone(), cw, ch), plane(cr.clone(), cw, ch)],
                    color,
                );
                conv.convert(&gpu, &frame, true).unwrap();
                let (_, _, signal) = conv.read_back(&gpu, Output::Signal).unwrap();
                let norm = |v: u8| (v as f64 - 128.0) / 255.0;
                let fy = if log2_h == 1 { 2.0 } else { 1.0 };
                let oy = if log2_h == 1 { oy } else { 0.0 };
                let mut case_worst = 0f64;
                for py in 0..h {
                    for px in 0..w {
                        let (x0, x1, tx) = sited(cw as usize, 2.0, ox, px as f64);
                        let (y0, y1, ty) = sited(ch as usize, fy, oy, py as f64);
                        let at = |p: &[u8], i: usize, j: usize| norm(p[j * cw as usize + i]);
                        let interp = |p: &[u8]| {
                            let top = at(p, x0, y0) * (1.0 - tx) + at(p, x1, y0) * tx;
                            let bottom = at(p, x0, y1) * (1.0 - tx) + at(p, x1, y1) * tx;
                            top * (1.0 - ty) + bottom * ty
                        };
                        let (u, v) = (interp(&cb), interp(&cr));
                        let luma = 128.0 / 255.0;
                        let r = luma + 2.0 * (1.0 - kr) * v;
                        let b = luma + 2.0 * (1.0 - kb) * u;
                        let i = ((py * w + px) * 4) as usize;
                        let err = (signal[i] as f64 - r).abs().max((signal[i + 2] as f64 - b).abs());
                        case_worst = case_worst.max(err);
                    }
                }
                eprintln!("{name} {siting} {w}x{h}: worst {case_worst:.5}");
                assert!(case_worst < 2.5e-3, "{name} {siting} {w}x{h}: worst error {case_worst}");
                worst = worst.max(case_worst);
            }
        }
    }
    eprintln!("worst over all sitings {worst:.5} (f16 storage step at 1..2 is 0.00098)");
}

/// Y'CbCr layouts tagged with the identity matrix hold G, B, R in the Y, Cb, Cr planes.
#[test]
fn identity_matrix_on_yuv444_reads_planes_as_gbr() {
    let Some(gpu) = gpu() else { return };
    let mut conv = Converter::new(&gpu);
    let (w, h) = (16u32, 8u32);
    let g = vec![200u8; (w * h) as usize];
    let b = vec![40u8; (w * h) as usize];
    let r = vec![90u8; (w * h) as usize];
    let color = ColorInfo::from_raw(
        RawColor { space: 0, range: 2, primaries: 1, trc: 13, chroma_location: 0 },
        false,
        false,
        h,
    );
    let frame = VideoFrame::from_planes(
        w,
        h,
        layout_of(Pixel::YUV444P).unwrap(),
        vec![plane(g, w, h), plane(b, w, h), plane(r, w, h)],
        color,
    );
    conv.convert(&gpu, &frame, true).unwrap();
    let (_, _, s) = conv.read_back(&gpu, Output::Signal).unwrap();
    for (got, want) in s[..3].iter().zip([90.0 / 255.0, 200.0 / 255.0, 40.0 / 255.0]) {
        assert!((*got as f64 - want).abs() < 1e-3, "{:?} vs R 90 G 200 B 40", &s[..3]);
    }
    // Limited range RGB scales every component like luma.
    let color = ColorInfo::from_raw(
        RawColor { space: 0, range: 1, primaries: 1, trc: 13, chroma_location: 0 },
        false,
        false,
        h,
    );
    let frame = VideoFrame::from_planes(
        w,
        h,
        layout_of(Pixel::YUV444P).unwrap(),
        vec![plane(vec![235; 128], w, h), plane(vec![16; 128], w, h), plane(vec![126; 128], w, h)],
        color,
    );
    conv.convert(&gpu, &frame, true).unwrap();
    let (_, _, s) = conv.read_back(&gpu, Output::Signal).unwrap();
    for (got, want) in s[..3].iter().zip([110.0 / 219.0, 1.0, 0.0]) {
        assert!((*got as f64 - want).abs() < 1e-3, "{:?}", &s[..3]);
    }
}

/// SMPTE 240M and FCC tags use their own coefficients (not BT.601).
#[test]
fn smpte240m_and_fcc_matrices_use_their_coefficients() {
    let Some(gpu) = gpu() else { return };
    let mut conv = Converter::new(&gpu);
    let (w, h) = (16u32, 8u32);
    let (yv, cbv, crv) = (120u8, 170u8, 80u8);
    for (space, kr, kb) in [(7, 0.212, 0.087), (4, 0.30, 0.11), (6, 0.299, 0.114)] {
        let color = ColorInfo::from_raw(
            RawColor { space, range: 2, primaries: 1, trc: 1, chroma_location: 0 },
            false,
            false,
            h,
        );
        let frame = VideoFrame::from_planes(
            w,
            h,
            layout_of(Pixel::YUV444P).unwrap(),
            vec![plane(vec![yv; 128], w, h), plane(vec![cbv; 128], w, h), plane(vec![crv; 128], w, h)],
            color,
        );
        conv.convert(&gpu, &frame, true).unwrap();
        let (_, _, s) = conv.read_back(&gpu, Output::Signal).unwrap();
        let (y, u, v) = (yv as f64 / 255.0, (cbv as f64 - 128.0) / 255.0, (crv as f64 - 128.0) / 255.0);
        let r = y + 2.0 * (1.0 - kr) * v;
        let b = y + 2.0 * (1.0 - kb) * u;
        let g = (y - kr * r - kb * b) / (1.0 - kr - kb);
        for (got, want) in s[..3].iter().zip([r, g, b]) {
            assert!((*got as f64 - want).abs() < 1e-3, "space {space}: {:?} vs {:?}", &s[..3], [r, g, b]);
        }
    }
}

/// F-RENDER-1: a frame wider than the GPU allows, or with more pixels than [`MAX_PIXELS`],
/// is refused with an error, never a panic, and the converter keeps working afterwards.
#[test]
fn oversize_frames_are_refused_without_panicking() {
    let Some(gpu) = gpu() else { return };
    let mut conv = Converter::new(&gpu);
    let max_side = gpu.device.limits().max_texture_dimension_2d;
    let layout = layout_of(Pixel::YUV420P).unwrap();
    let color = ColorInfo::from_raw(
        RawColor { space: 1, range: 1, primaries: 1, trc: 1, chroma_location: 1 },
        false,
        false,
        64,
    );
    // The reviewer's 17000×64 file (a decoded frame of that size; planes are never touched).
    for (w, h) in [(17000u32, 64u32), (max_side + 1, 16), (16384, 16384), (8192, 8192)] {
        let frame = VideoFrame::from_planes(w, h, layout.clone(), vec![], color);
        match splice_render::catch_panic(|| conv.convert(&gpu, &frame, true)) {
            Err(Error::TooLarge(m)) => eprintln!("{w}x{h}: refused: {m}"),
            other => panic!("{w}x{h}: expected TooLarge, got {other:?}"),
        }
    }
    // Planes that do not match the layout are an error too.
    let frame = VideoFrame::from_planes(64, 48, layout.clone(), vec![plane(vec![0; 10], 64, 48)], color);
    assert!(conv.convert(&gpu, &frame, true).is_err());
    // A normal frame still converts.
    let frame = VideoFrame::from_planes(
        64,
        48,
        layout,
        vec![plane(vec![128; 64 * 48], 64, 48), plane(vec![128; 32 * 24], 32, 24), plane(vec![128; 32 * 24], 32, 24)],
        color,
    );
    conv.convert(&gpu, &frame, true).unwrap();
    let (w, h, s) = conv.read_back(&gpu, Output::Signal).unwrap();
    assert_eq!((w, h), (64, 48));
    assert!((s[0] - (128.0 - 16.0) / 219.0).abs() < 1e-3);
    const { assert!(splice_render::MAX_PIXELS < 16384 * 16384) };
}
