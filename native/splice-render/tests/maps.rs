//! Masks worked out of the picture (`splice_render::maps`) on the GPU: against what they are at the
//! place in the source that each pixel shows, in every stage that reads masks.

use std::sync::Arc;

use splice_media::color::RawColor;
use splice_media::{ColorInfo, Pixel, Plane, VideoFrame, frame::layout_of};
use splice_render::composite::BlendSpace;
use splice_render::looks::Lens;
use splice_render::maps::Coverage;
use splice_render::secondary::{Correction, Secondaries, Secondary};
use splice_render::{
    Affine, Blur, ColourChain, Compositor, Finish, Layer, LayerColour, LayerFx, Linearize, Mask, MaskShape, Stabilised,
    Uploader, read_texture,
};

mod common;

const W: u32 = 96;
const H: u32 = 54;

/// A flat grey picture.
fn picture() -> VideoFrame {
    grey(vec![180; (W * H) as usize])
}

fn grey(luma: Vec<u8>) -> VideoFrame {
    let plane = |data: Vec<u8>| Plane { data, width: W, height: H, row_bytes: W as usize };
    let colour = || plane(vec![128; (W * H) as usize]);
    let raw = RawColor { space: 1, range: 1, primaries: 1, trc: 1, chroma_location: 1 };
    let info = ColorInfo::from_raw(raw, false, false, 1080);
    VideoFrame::from_planes(W, H, layout_of(Pixel::YUV444P).unwrap(), vec![plane(luma), colour(), colour()], info)
}

/// Nothing in it is the same to the left, to the right, above or below.
fn map(w: u32, h: u32, turn: f64) -> Mask {
    let of = |x: u32, y: u32| {
        let (u, v) = ((f64::from(x) + 0.5) / f64::from(w), (f64::from(y) + 0.5) / f64::from(h));
        (0.5 + 0.5 * (7.0 * u + 3.0 * v * v + turn).sin()) as f32
    };
    let data: Vec<f32> = (0..w * h).map(|i| of(i % w, i / w)).collect();
    let map = Coverage::new(w, h, &data).unwrap();
    Mask {
        shape: MaskShape::Map(Some(Arc::new(map))),
        x: 0.0,
        y: 0.0,
        w: 0.0,
        h: 0.0,
        angle: 0.0,
        feather: 0.0,
        expansion: 0.0,
        opacity: 0.8,
        invert: false,
    }
}

struct Ctx {
    comp: Compositor,
    frame: splice_render::GpuFrame,
    gpu: common::TestGpu,
}

fn ctx() -> Option<Ctx> {
    let gpu = common::gpu()?;
    let mut comp = Compositor::new(&gpu);
    comp.settings.background = [0.0; 4];
    comp.settings.blend_space = BlendSpace::Signal;
    comp.settings.linearize = Linearize::Display;
    let frame = Uploader::new().upload(&gpu, &picture()).unwrap();
    Some(Ctx { gpu, comp, frame })
}

impl Ctx {
    fn draw(&mut self, scale: u32, more: impl Fn(&mut Layer<'_>)) -> Vec<[f32; 4]> {
        let target = Compositor::target(&self.gpu, W * scale, H * scale).unwrap();
        let s = f64::from(scale);
        let mut layer = Layer::new(&self.frame, Affine::scale(s, s));
        more(&mut layer);
        self.comp.compose(&self.gpu, &target, &[layer]).unwrap();
        read_texture(&self.gpu, &target).unwrap().2.as_chunks().0.to_vec()
    }
}

const HELD: Affine = Affine { a: 0.9, b: 0.1, c: 4.0, d: -0.1, e: 0.9, f: 6.0 };

/// The largest difference from `want(u, v)` at the picture places `u, v` of an output pixel.
fn off(got: &[[f32; 4]], scale: u32, of: impl Fn(&[f32; 4]) -> f32, want: impl Fn(f64, f64) -> f64) -> f64 {
    let (w, h) = (W * scale, H * scale);
    let one = |i: usize| {
        let (x, y) = (i as u32 % w, i as u32 / w);
        let (u, v) = ((f64::from(x) + 0.5) / f64::from(w), (f64::from(y) + 0.5) / f64::from(h));
        (f64::from(of(&got[i])) - want(u, v)).abs()
    };
    (0..got.len()).map(one).fold(0.0, f64::max)
}

fn source(u: f64, v: f64, inner: Option<Affine>) -> (f64, f64) {
    let (x, y) = inner.map_or((u * f64::from(W), v * f64::from(H)), |i| i.apply(u * f64::from(W), v * f64::from(H)));
    (x / f64::from(W), y / f64::from(H))
}

#[test]
fn a_mask_lies_on_the_source_however_the_layer_is_drawn() {
    let Some(mut ctx) = ctx() else { return };
    let masks = [map(48, 27, 0.0), Mask { invert: true, ..map(31, 40, 2.0) }];
    for scale in [1, 2] {
        for inner in [None, Some(HELD)] {
            let stabilised = inner.map(|inner| Stabilised { inner });
            for blurred in [false, true] {
                // (Of a finished layer the passes' picture is read, and the masks are placed after.)
                let got = ctx.draw(scale, |l| {
                    l.fx = Some(LayerFx { masks: masks.to_vec(), stabilised, ..Default::default() });
                    l.finish =
                        blurred.then(|| Finish { blur: Some(Blur { across: 0.05, up: 0.05 }), ..Default::default() });
                });
                let want = |u, v| {
                    let (u, v) = source(u, v, inner);
                    1.0 - masks.iter().fold(1.0, |keep, m| keep * (1.0 - m.coverage(u, v, 1.0)))
                };
                let off = off(&got, scale, |p| p[3], want);
                assert!(off < 2e-3, "scale {scale}, {inner:?}, blurred {blurred}: {off}");
            }
        }
    }
}

#[test]
fn a_lens_correction_takes_the_map_along() {
    let Some(mut ctx) = ctx() else { return };
    let lens = Some(Lens { amount: 0.6 });
    let mut draw = |masks: Vec<Mask>, blurred: bool| {
        ctx.draw(1, |l| {
            l.fx = Some(LayerFx {
                masks: masks.clone(),
                stabilised: Some(Stabilised { inner: HELD }),
                lens,
                ..Default::default()
            });
            l.finish = blurred.then(|| Finish { blur: Some(Blur { across: 0.05, up: 0.05 }), ..Default::default() });
        })
    };
    let aspect = f64::from(W) / f64::from(H);
    let want = |u, v| {
        let (u, v) = Lens { amount: 0.6 }.source(u, v, aspect);
        let (u, v) = source(u, v, Some(HELD));
        map(48, 27, 0.0).coverage(u, v, 1.0)
    };
    for blurred in [false, true] {
        let off = off(&draw(vec![map(48, 27, 0.0)], blurred), 1, |p| p[3], want);
        assert!(off < 2e-3, "blurred {blurred}: {off}");
    }
}

#[test]
fn a_window_corrects_what_the_map_takes() {
    let Some(mut ctx) = ctx() else { return };
    let correction = Correction { gains: [0.0; 3], ..Correction::NEUTRAL };
    let one = |invert: bool| {
        let window = Some(map(48, 27, 1.0));
        Secondary { qualifier: None, window, invert, correction, mosaic: 0.0, blur: 0.0 }
    };
    let full = ctx.draw(1, |_| {})[0][0] as f64;
    for invert in [false, true] {
        let got = ctx.draw(1, |l| {
            let list = vec![one(invert)];
            let secondaries = Some(Arc::new(Secondaries { list, ..Default::default() }));
            let chain = Arc::new(ColourChain { clamp: true, ..Default::default() });
            l.colour = Some(LayerColour { chain, mix: 0.0, secondaries });
            l.fx = Some(LayerFx { stabilised: Some(Stabilised { inner: HELD }), ..Default::default() });
        });
        let want = |u, v| {
            let (u, v) = source(u, v, Some(HELD));
            let m = map(48, 27, 1.0).coverage(u, v, 1.0);
            full * if invert { m } else { 1.0 - m }
        };
        // (Outside the source it is black.)
        let mut worst = 0.0f64;
        for (i, p) in got.iter().enumerate() {
            let (x, y) = (f64::from(i as u32 % W) + 0.5, f64::from(i as u32 / W) + 0.5);
            let (u, v) = (x / f64::from(W), y / f64::from(H));
            let (su, sv) = source(u, v, Some(HELD));
            if (0.02..0.98).contains(&su) && (0.02..0.98).contains(&sv) {
                worst = worst.max((f64::from(p[0]) - want(u, v)).abs());
            }
        }
        assert!(worst < 3e-3, "inverted {invert}: {worst}");
    }
}

/// What is hidden is what the map takes: there it is as if everything were hidden, elsewhere as if
/// nothing were.
#[test]
fn a_mosaic_hides_what_the_map_takes_and_nothing_else() {
    let Some(mut ctx) = ctx() else { return };
    let of = |i: u32| if (i % W + i / W).is_multiple_of(2) { 60 } else { 200 };
    ctx.frame = Uploader::new().upload(&ctx.gpu, &grey((0..W * H).map(of).collect())).unwrap();
    // A half of it: to the left of a slanted line.
    let side = |u: f64, v: f64| 0.3 + 0.4 * v - u;
    let half = |i: u32| {
        let (u, v) = ((f64::from(i % W) + 0.5) / f64::from(W), (f64::from(i / W) + 0.5) / f64::from(H));
        if side(u, v) > 0.0 { 1.0 } else { 0.0 }
    };
    let half = Coverage::new(W, H, &(0..W * H).map(half).collect::<Vec<f32>>()).unwrap();
    let half = Mask { shape: MaskShape::Map(Some(Arc::new(half))), opacity: 1.0, ..map(1, 1, 0.0) };
    let mut hidden = |window: Option<Mask>, invert: bool, mosaic: f64, blur: f64| {
        let correction = Correction::NEUTRAL;
        let list = vec![Secondary { qualifier: None, window, invert, correction, mosaic, blur }];
        let secondaries = Some(Arc::new(Secondaries { list, ..Default::default() }));
        let chain = Arc::new(ColourChain { clamp: true, ..Default::default() });
        ctx.draw(1, |l| {
            l.colour = Some(LayerColour { chain: chain.clone(), mix: 0.0, secondaries: secondaries.clone() })
        })
    };
    for (mosaic, blur) in [(0.12, 0.0), (0.0, 0.08)] {
        let all = hidden(None, false, mosaic, blur);
        let none = hidden(Some(Mask { shape: MaskShape::Map(None), ..half.clone() }), false, mosaic, blur);
        for invert in [false, true] {
            let got = hidden(Some(half.clone()), invert, mosaic, blur);
            let mut seen = [0; 2];
            for (i, p) in got.iter().enumerate() {
                let (x, y) = (i as u32 % W, i as u32 / W);
                let by = side((f64::from(x) + 0.5) / f64::from(W), (f64::from(y) + 0.5) / f64::from(H));
                if by.abs() < 0.03 {
                    continue;
                }
                let inside = (by > 0.0) != invert;
                let want = if inside { all[i] } else { none[i] };
                assert!((p[0] - want[0]).abs() < 3e-3, "{x}, {y}, inverted {invert}: {} for {}", p[0], want[0]);
                assert!((all[i][0] - none[i][0]).abs() > 0.05, "{x}, {y}: hiding changes the picture");
                seen[usize::from(inside)] += 1;
            }
            assert!(seen.iter().all(|n| *n > 1000), "{seen:?}");
        }
    }
}

#[test]
fn a_map_that_is_not_there_selects_nothing() {
    let Some(mut ctx) = ctx() else { return };
    for invert in [false, true] {
        let mask = Mask { shape: MaskShape::Map(None), invert, ..map(1, 1, 0.0) };
        let got = ctx.draw(1, |l| l.fx = Some(LayerFx { masks: vec![mask.clone()], ..Default::default() }));
        assert!(got.iter().all(|p| p[3] == 0.0), "{invert}");
    }
}
