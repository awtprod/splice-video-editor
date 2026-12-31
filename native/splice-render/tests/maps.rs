//! Masks worked out of the picture (`splice_render::maps`) on the GPU: against what they are at the
//! place in the source that each pixel shows, in every stage that reads masks.

use std::sync::Arc;

use splice_media::color::RawColor;
use splice_media::{ColorInfo, Pixel, Plane, VideoFrame, frame::layout_of};
use splice_render::composite::BlendSpace;
use splice_render::looks::Lens;
use splice_render::maps::{Coverage, Taken};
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
                // (The blur is made from what is taken only, and at the line that is not as many
                // light pixels as dark ones.)
                let near = if blur > 0.0 { 1e-2 } else { 3e-3 };
                assert!((p[0] - want[0]).abs() < near, "{x}, {y}, inverted {invert}: {} for {}", p[0], want[0]);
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

/// The middle of a pixel.
fn middle(i: u32) -> (f64, f64) {
    (f64::from(i % W) + 0.5, f64::from(i / W) + 0.5)
}

/// A grey picture by its pixels' places, blurred where `window` takes it.
fn blurred(ctx: &mut Ctx, of: &dyn Fn(f64, f64) -> u8, window: Option<Mask>, blur: f64) -> Vec<f32> {
    let luma = (0..W * H).map(|i| of(middle(i).0, middle(i).1)).collect();
    ctx.frame = Uploader::new().upload(&ctx.gpu, &grey(luma)).unwrap();
    blurred_frame(ctx, window, blur).iter().map(|p| p[0]).collect()
}

fn blurred_frame(ctx: &mut Ctx, window: Option<Mask>, blur: f64) -> Vec<[f32; 4]> {
    let one = Secondary { qualifier: None, window, invert: false, correction: Correction::NEUTRAL, mosaic: 0.0, blur };
    let secondaries = Some(Arc::new(Secondaries { list: vec![one], ..Default::default() }));
    let chain = Arc::new(ColourChain { clamp: true, ..Default::default() });
    ctx.draw(1, |l| l.colour = Some(LayerColour { chain: chain.clone(), mix: 0.0, secondaries: secondaries.clone() }))
}

/// A map that takes whole pixels.
fn taking(takes: &dyn Fn(f64, f64) -> bool) -> Option<Mask> {
    let data: Vec<f32> = (0..W * H).map(|i| f32::from(u8::from(takes(middle(i).0, middle(i).1)))).collect();
    let shape = MaskShape::Map(Some(Arc::new(Coverage::new(W, H, &data).unwrap())));
    Some(Mask { shape, opacity: 1.0, ..map(1, 1, 0.0) })
}

/// The ground behind a bright thing is blurred, and the thing does not glow into it. (The plain
/// blur is brighter by more than half of white beside it.)
#[test]
fn what_a_map_leaves_out_does_not_glow_into_what_it_blurs() {
    let Some(mut ctx) = ctx() else { return };
    let away = |x: f64, y: f64| (x - 48.0).hypot(y - 27.0);
    let thing = |x: f64, y: f64| if away(x, y) < 12.0 { 240 } else { 40 };
    let ground = |x: f64, y: f64| away(x, y) >= 12.0;
    let bare = blurred(&mut ctx, &thing, None, 0.0);
    for blur in [0.02, 0.08, 0.2] {
        let all = blurred(&mut ctx, &thing, None, blur);
        let got = blurred(&mut ctx, &thing, taking(&ground), blur);
        let (mut glow, mut plain) = (0.0f32, 0.0f32);
        for i in 0..W * H {
            let (x, y) = middle(i);
            let i = i as usize;
            if ground(x, y) {
                (glow, plain) = (glow.max((got[i] - bare[0]).abs()), plain.max(all[i] - bare[0]));
            } else {
                assert_eq!(got[i], bare[i], "{x}, {y}: the thing itself");
            }
        }
        assert!(plain > 0.4, "{blur}: {plain}");
        assert!(glow < 0.01, "{blur}: brighter by {glow} beside it");
    }
}

/// The same, and said what it takes.
fn said(taken: Taken, takes: &dyn Fn(f64, f64) -> bool) -> Option<Mask> {
    let data: Vec<f32> = (0..W * H).map(|i| f32::from(u8::from(takes(middle(i).0, middle(i).1)))).collect();
    let shape = MaskShape::Map(Some(Arc::new(Coverage::new(W, H, &data).unwrap().taking(taken))));
    Some(Mask { shape, opacity: 1.0, ..map(1, 1, 0.0) })
}

/// A depth of what is behind something: not to hide it, for the look.
fn behind(takes: &dyn Fn(f64, f64) -> bool) -> Option<Mask> {
    said(Taken::Depth { near_open: false, far_open: true }, takes)
}

/// A blurred ground is for the look: everywhere, up to the thing, it is the mean of the ground's own pixels
/// with the plain blur's weights. Nothing of the thing is in it, and it is no wider beside it.
#[test]
fn a_blurred_ground_is_the_plain_blur_without_the_thing() {
    let Some(mut ctx) = ctx() else { return };
    let away = |x: f64, y: f64| (x - 48.0).hypot(y - 27.0);
    let ground = |x: f64, y: f64| away(x, y) >= 12.0;
    // Stripes, which a wider mean would wash out.
    let picture = |x: f64, y: f64| match ground(x, y) {
        false => 235,
        true if (x / 7.0).floor().rem_euclid(2.0) == 0.0 => 150,
        true => 40,
    };
    let bare = blurred(&mut ctx, &picture, None, 0.0);
    for blur in [0.04, 0.08, 0.15] {
        let s = blur * f64::from(H);
        let r = (4.0 * s).ceil() as i64;
        let light = |v: f32| f64::from(v).powf(2.4);
        let want = |i: u32| {
            let (cx, cy) = (i64::from(i % W), i64::from(i / W));
            let (mut sum, mut all) = (0.0, 0.0);
            for (dx, dy) in (-r..=r).flat_map(|y| (-r..=r).map(move |x| (x, y))) {
                let (x, y) = ((cx + dx).clamp(0, i64::from(W) - 1) as u32, (cy + dy).clamp(0, i64::from(H) - 1) as u32);
                if ground(middle(y * W + x).0, middle(y * W + x).1) {
                    let k = (-((dx * dx + dy * dy) as f64) / (2.0 * s * s)).exp();
                    (sum, all) = (sum + k * light(bare[(y * W + x) as usize]), all + k);
                }
            }
            (sum / all).powf(1.0 / 2.4)
        };
        let got = blurred(&mut ctx, &picture, behind(&ground), blur);
        let mut off = 0.0f64;
        for i in (0..W * H).filter(|i| i % 3 == 0) {
            let (x, y) = middle(i);
            if ground(x, y) && away(x, y) < 27.0 {
                off = off.max((f64::from(got[i as usize]) - want(i)).abs());
            } else if !ground(x, y) {
                assert_eq!(got[i as usize], bare[i as usize], "{x}, {y}: the thing itself");
            }
        }
        assert!(off < 0.01, "{blur}: {off} from the mean of the ground");
    }
}

/// However it is asked for, a background is a background: a depth of what is behind something, or a thing
/// turned round, in the window or in the correction. Turned round twice it is the thing again.
#[test]
fn whatever_way_it_is_turned_a_background_is_one() {
    let Some(mut ctx) = ctx() else { return };
    let thing = |x: f64, y: f64| (x - 48.0).hypot(y - 27.0) < 12.0;
    let not = |x: f64, y: f64| !thing(x, y);
    let picture = |x: f64, y: f64| if (x / 7.0).floor().rem_euclid(2.0) == 0.0 && !thing(x, y) { 150 } else { 40 };
    ctx.frame = Uploader::new()
        .upload(&ctx.gpu, &grey((0..W * H).map(|i| picture(middle(i).0, middle(i).1)).collect()))
        .unwrap();
    let mut of = |window: Option<Mask>, turned: bool, invert: bool| {
        let window = window.map(|w| Mask { invert: turned, ..w });
        let one =
            Secondary { qualifier: None, window, invert, correction: Correction::NEUTRAL, mosaic: 0.0, blur: 0.08 };
        let secondaries = Some(Arc::new(Secondaries { list: vec![one], ..Default::default() }));
        let chain = Arc::new(ColourChain { clamp: true, ..Default::default() });
        ctx.draw(1, |l| {
            l.colour = Some(LayerColour { chain: chain.clone(), mix: 0.0, secondaries: secondaries.clone() })
        })
    };
    let (is, isnt) = (said(Taken::Subject, &thing), said(Taken::Subject, &not));
    let ground = of(behind(&not), false, false);
    let hidden = of(isnt.clone(), false, false);
    let far = |a: &[[f32; 4]], b: &[[f32; 4]]| a.iter().zip(b).map(|(a, b)| (a[0] - b[0]).abs()).fold(0.0, f32::max);
    assert!(far(&ground, &hidden) > 0.05, "a ground is not blurred like what is hidden");
    for (name, got, want) in [
        ("a thing's window turned round", of(is.clone(), true, false), &ground),
        ("a thing's correction turned round", of(is.clone(), false, true), &ground),
        ("both", of(isnt, true, true), &hidden),
        ("a ground's, both", of(behind(&not), true, true), &ground),
    ] {
        assert!(far(&got, want) < 0.002, "{name}: {}", far(&got, want));
    }
}

/// The same with a map a quarter of the picture's size, as one of a 4K picture is: its soft edge takes
/// a part of the thing's own pixels. (The plain blur is brighter by 0.1 at 2 pixels, by 0.4 above.)
#[test]
fn a_coarse_map_does_not_let_the_thing_glow_either() {
    let Some(mut ctx) = ctx() else { return };
    let away = |x: f64, y: f64| (x - 48.0).hypot(y - 27.0);
    let thing = |x: f64, y: f64| if away(x, y) < 12.0 { 240 } else { 40 };
    let (w, h) = (W / 4, H / 4);
    let at = |v: u32| (f64::from(v) + 0.5) * 4.0;
    let data: Vec<f32> = (0..w * h).map(|i| f32::from(u8::from(away(at(i % w), at(i / w)) >= 12.0))).collect();
    let coarse = Coverage::new(w, h, &data).unwrap();
    let ground = Mask { shape: MaskShape::Map(Some(Arc::new(coarse))), opacity: 1.0, ..map(1, 1, 0.0) };
    let bare = blurred(&mut ctx, &thing, None, 0.0);
    for (blur, most) in [(0.04, 0.03), (0.08, 0.02), (0.2, 0.02)] {
        let got = blurred(&mut ctx, &thing, Some(ground.clone()), blur);
        // (Past the map's own soft edge.)
        let beside = (0..W * H).filter(|i| away(middle(*i).0, middle(*i).1) > 16.0);
        let glow = beside.map(|i| (got[i as usize] - bare[0]).abs()).fold(0.0, f32::max);
        assert!(glow < most, "{blur}: brighter by {glow} beside it");
    }
}

/// Of two corrections, the second blurs what its own map takes, not what the first one's does.
#[test]
fn a_blur_leaves_out_by_its_own_corrections_map() {
    let Some(mut ctx) = ctx() else { return };
    let away = |x: f64, y: f64| (x - 48.0).hypot(y - 27.0);
    let thing = |i| if away(middle(i).0, middle(i).1) < 12.0 { 240 } else { 40 };
    ctx.frame = Uploader::new().upload(&ctx.gpu, &grey((0..W * H).map(thing).collect())).unwrap();
    let one = |window, blur| Secondary {
        qualifier: None,
        window,
        invert: false,
        correction: Correction::NEUTRAL,
        mosaic: 0.0,
        blur,
    };
    let list = vec![one(taking(&|x, y| x < 6.0 && y < 6.0), 0.03), one(taking(&|x, y| away(x, y) >= 12.0), 0.08)];
    let secondaries = Some(Arc::new(Secondaries { list, ..Default::default() }));
    let chain = Arc::new(ColourChain { clamp: true, ..Default::default() });
    let got = ctx
        .draw(1, |l| l.colour = Some(LayerColour { chain: chain.clone(), mix: 0.0, secondaries: secondaries.clone() }));
    let ground = (0..W * H).filter(|i| away(middle(*i).0, middle(*i).1) >= 12.0);
    let glow = ground.map(|i| (got[i as usize][0] - got[0][0]).abs()).fold(0.0, f32::max);
    assert!(glow < 0.01, "brighter by {glow} beside it");
}

/// What a map hides is not more readable than with the plain blur, at the map's edge as in its middle: how
/// much of a chequered writing is left, by its own pattern.
#[test]
fn what_a_map_hides_is_as_unreadable_as_with_the_plain_blur() {
    let Some(mut ctx) = ctx() else { return };
    let away = |x: f64, y: f64| (x - 48.0).hypot(y - 27.0);
    type Of<'a> = &'a dyn Fn(f64, f64) -> bool;
    // What is hidden, and the part of it that is its edge.
    let parts: [(&str, Of<'_>, Of<'_>); 7] = [
        ("half", &|x, _| x < 48.0, &|x, _| x > 45.0),
        ("strip", &|x, _| (x - 48.0).abs() < 4.0, &|_, _| true),
        ("wide strip", &|x, _| (x - 48.0).abs() < 10.0, &|x, _| (x - 48.0).abs() > 7.0),
        ("disc", &|x, y| away(x, y) < 12.0, &|x, y| away(x, y) > 9.0),
        ("small disc", &|x, y| away(x, y) < 6.0, &|x, y| away(x, y) > 3.0),
        ("at the border", &|x, y| x < 8.0 && y < 30.0, &|x, _| x < 3.0),
        ("corner", &|x, y| x < 20.0 && y < 20.0, &|x, y| x < 3.0 || y < 3.0),
    ];
    // 1, 2, 4 and 13 pixels.
    for blur in [0.02, 0.04, 0.08, 0.25] {
        for wave in [4.0, 8.0, 16.0] {
            let on = move |v: f64| (v / wave * std::f64::consts::TAU).sin() > 0.0;
            let lit = move |x: f64, y: f64| on(x) != on(y);
            let writing = |other: bool| move |x: f64, y: f64| if lit(x, y) != other { 220 } else { 60 };
            let mut both = |takes: Option<Of<'_>>| {
                [false, true].map(|other| blurred(&mut ctx, &writing(other), takes.and_then(taking), blur))
            };
            // (Inside a window the plain blur is that of the whole picture.)
            let plain = both(None);
            for (name, takes, edge) in parts {
                let now = both(Some(takes));
                for part in ["all", "edge"] {
                    let hidden = (0..W * H).filter(|i| {
                        let (x, y) = middle(*i);
                        takes(x, y) && (part == "all" || edge(x, y))
                    });
                    let hidden: Vec<u32> = hidden.collect();
                    let left = |[a, b]: &[Vec<f32>; 2]| {
                        let of = |i: &u32| {
                            let d = a[*i as usize] - b[*i as usize];
                            if lit(middle(*i).0, middle(*i).1) { d } else { -d }
                        };
                        hidden.iter().map(of).sum::<f32>() / hidden.len() as f32 / 0.73
                    };
                    let (now, plain) = (left(&now), left(&plain));
                    assert!(
                        now < plain.max(0.0) + 0.005,
                        "{name} ({part}), {blur}, {wave} pixels: {now} of it is left, not {plain}"
                    );
                }
            }
        }
    }
}

/// All but what lies between two distances (65 and 98 %) under a blur of 1 %, with writing on plates in front of
/// them: what is left of it is no more than under the plain blur, at the plates' edges as on all of them.
/// Blurred for its look, as with one open end, it would be more.
#[test]
fn outside_two_distances_writing_in_front_is_hidden() {
    let Some(mut ctx) = ctx() else { return };
    // One blur is 3 pixels; the plates are so high and the strokes so wide.
    const BIG: (u32, u32) = (400, 300);
    let place = |i: u32| (f64::from(i % BIG.0) + 0.5, f64::from(i / BIG.0) + 0.5);
    for (high, stroke) in [(8.0, 6.0), (12.0, 6.0), (24.0, 9.0)] {
        let plate = |x: f64, y: f64| (y.rem_euclid(50.0) - 25.0).abs() < high / 2.0 && (x - 200.0).abs() < 180.0;
        let lit = |x: f64, y: f64| {
            let row = high > 2.0 * stroke && y.rem_euclid(50.0) > 25.0;
            ((x / stroke).floor().rem_euclid(2.0) != 0.0) != row
        };
        let mut draw = |other: bool, window: Option<Mask>| {
            let of = |i| match place(i) {
                (x, y) if !plate(x, y) => 120,
                (x, y) if lit(x, y) != other => 220,
                _ => 60,
            };
            let plane = |data: Vec<u8>| Plane { data, width: BIG.0, height: BIG.1, row_bytes: BIG.0 as usize };
            let all = 0..BIG.0 * BIG.1;
            let grey = || plane(all.clone().map(|_| 128).collect());
            let raw = RawColor { space: 1, range: 1, primaries: 1, trc: 1, chroma_location: 1 };
            let info = ColorInfo::from_raw(raw, false, false, 1080);
            let planes = vec![plane(all.clone().map(of).collect()), grey(), grey()];
            let frame = VideoFrame::from_planes(BIG.0, BIG.1, layout_of(Pixel::YUV444P).unwrap(), planes, info);
            let frame = Uploader::new().upload(&ctx.gpu, &frame).unwrap();
            let target = Compositor::target(&ctx.gpu, BIG.0, BIG.1).unwrap();
            let one = Secondary {
                qualifier: None,
                window,
                invert: false,
                correction: Correction::NEUTRAL,
                mosaic: 0.0,
                blur: 0.01,
            };
            let secondaries = Some(Arc::new(Secondaries { list: vec![one], ..Default::default() }));
            let mut layer = Layer::new(&frame, Affine::IDENTITY);
            layer.colour = Some(LayerColour { chain: Default::default(), mix: 0.0, secondaries });
            ctx.comp.compose(&ctx.gpu, &target, &[layer]).unwrap();
            let px = read_texture(&ctx.gpu, &target).unwrap().2;
            px.as_chunks::<4>().0.iter().map(|p| p[0]).collect::<Vec<f32>>()
        };
        let mut left = |window: &dyn Fn() -> Option<Mask>| {
            let [a, b] = [draw(false, window()), draw(true, window())];
            let on = (0..BIG.0 * BIG.1).filter(|i| plate(place(*i).0, place(*i).1));
            let rest: Vec<f32> = on.map(|i| (a[i as usize] - b[i as usize]).abs() / 0.73).collect();
            [rest.iter().sum::<f32>() / rest.len() as f32, rest.iter().copied().fold(0.0, f32::max)]
        };
        let outside = |near_open, far_open| {
            let data: Vec<f32> =
                (0..BIG.0 * BIG.1).map(|i| f32::from(u8::from(!plate(place(i).0, place(i).1)))).collect();
            let taken = Taken::Depth { near_open, far_open };
            let shape = MaskShape::Map(Some(Arc::new(Coverage::new(BIG.0, BIG.1, &data).unwrap().taking(taken))));
            Some(Mask { shape, opacity: 1.0, invert: true, ..map(1, 1, 0.0) })
        };
        let plain = left(&|| None);
        let look = left(&|| outside(true, false));
        assert!(look[0] > plain[0] + 0.02, "{high}, {stroke}: this tells them apart: {look:?} and {plain:?}");
        for (what, far_open) in [("98", false), ("100", true)] {
            let now = left(&|| outside(false, far_open));
            for i in [0, 1] {
                assert!(now[i] < plain[i] + 0.005, "65 to {what}, {high}, {stroke}: {now:?} is left, not {plain:?}");
            }
        }
    }
}

/// Nor is it in small parts of a large writing, where the blur has little to go by: the largest rest of the
/// writing in them, against the plain blur.
#[test]
fn small_parts_that_a_map_hides_keep_nothing_of_a_large_writing() {
    let Some(mut ctx) = ctx() else { return };
    for (blur, pixels) in [(0.04, 2.0), (0.08, 4.0)] {
        for (across, wave) in [2.5, 3.0, 3.5, 4.0].into_iter().flat_map(|a| [2.0, 3.0, 4.0, 5.0].map(|w| (a, w))) {
            // One in each square, nowhere at the same place of the writing.
            let square = 16.0 * f64::max(1.0, pixels / 3.0);
            let takes = move |x: f64, y: f64| {
                let to = |v: f64| v.rem_euclid(square) - square / 2.0;
                to(x).hypot(to(y)) < across * pixels / 2.0
            };
            let half = wave * pixels / 2.0;
            let lit =
                move |x: f64, y: f64| ((x + 0.3) / half).floor().rem_euclid(2.0) != (y / half).floor().rem_euclid(2.0);
            let writing = |other: bool| move |x: f64, y: f64| if lit(x, y) != other { 220 } else { 60 };
            let mut largest = |window: &dyn Fn() -> Option<Mask>| {
                let [a, b] = [false, true].map(|other| blurred(&mut ctx, &writing(other), window(), blur));
                let hidden = (0..W * H).filter(|i| takes(middle(*i).0, middle(*i).1));
                hidden.map(|i| (a[i as usize] - b[i as usize]).abs()).fold(0.0, f32::max) / 0.73
            };
            let (now, plain) = (largest(&|| taking(&takes)), largest(&|| None));
            assert!(now < plain + 0.05, "{across} blurs of {blur}, waves of {wave}: {now} of it is left, not {plain}");
        }
    }
}

/// A blur round a thing, by a selection turned round and only in part opaque: what is taken least counts as left out.
#[test]
fn a_thin_selection_that_is_turned_round_does_not_glow() {
    let Some(mut ctx) = ctx() else { return };
    let away = |i: u32| (middle(i).0 - 48.0).hypot(middle(i).1 - 27.0);
    ctx.frame = Uploader::new()
        .upload(&ctx.gpu, &grey((0..W * H).map(|i| if away(i) < 12.0 { 240 } else { 40 }).collect()))
        .unwrap();
    let disc = said(Taken::Subject, &|x, y| (x - 48.0).hypot(y - 27.0) < 12.0).map(|m| Mask { opacity: 0.4, ..m });
    let one = Secondary {
        qualifier: None,
        window: disc,
        invert: true,
        correction: Correction::NEUTRAL,
        mosaic: 0.0,
        blur: 0.08,
    };
    let secondaries = Some(Arc::new(Secondaries { list: vec![one], ..Default::default() }));
    let chain = Arc::new(ColourChain { clamp: true, ..Default::default() });
    let got = ctx
        .draw(1, |l| l.colour = Some(LayerColour { chain: chain.clone(), mix: 0.0, secondaries: secondaries.clone() }));
    let ground = (0..W * H).filter(|i| away(*i) >= 12.0);
    let glow = ground.map(|i| (got[i as usize][0] - got[0][0]).abs()).fold(0.0, f32::max);
    assert!(glow < 0.01, "brighter by {glow} beside it");
}

/// A drawn window's blur is the plain one, to the bit.
#[test]
fn a_drawn_window_blurs_as_if_everything_were_blurred() {
    let Some(mut ctx) = ctx() else { return };
    let side = |x: f64, _: f64| if x < 40.0 { 240 } else { 40 };
    let all = blurred(&mut ctx, &side, None, 0.08);
    let w = f64::from(W);
    let window =
        Mask { shape: MaskShape::Rectangle, x: 44.0 / w, y: 0.5, w: 40.0 / w, h: 1.0, opacity: 1.0, ..map(1, 1, 0.0) };
    let got = blurred(&mut ctx, &side, Some(window), 0.08);
    let bare = blurred(&mut ctx, &side, None, 0.0);
    let mut seen = 0;
    for i in 0..W * H {
        let (x, _) = middle(i);
        if (x - 44.0).abs() < 19.0 {
            assert_eq!(got[i as usize], all[i as usize], "{:?}", middle(i));
            seen += 1;
        } else if (x - 44.0).abs() > 21.0 {
            assert_eq!(got[i as usize], bare[i as usize], "{:?}", middle(i));
        }
    }
    assert!(seen > 1500, "{seen}");
}

/// Fine writing in what a map hides is gone, however little it takes; and where it takes next to
/// nothing, what is there is mixed with what is round it, as ever.
#[test]
fn what_a_map_hides_is_hidden_however_small_it_is() {
    let Some(mut ctx) = ctx() else { return };
    let away = |x: f64, y: f64| (x - 48.0).hypot(y - 27.0);
    let parts: [&dyn Fn(f64, f64) -> bool; 6] = [
        &|x, _| x < 48.0,
        &|x, _| (x - 48.0).abs() < 4.0,
        &|x, _| (x - 48.0).abs() < 2.0,
        &|_, y| (y - 27.0).abs() < 1.0,
        &|x, y| away(x, y) < 6.0,
        &|x, y| away(x, y) < 3.0,
    ];
    // (The picture goes on past its border with its last pixels: writing there is not mixed.)
    let inner = |i: &u32| (14..W - 14).contains(&(i % W)) && (14..H - 14).contains(&(i / W));
    for (n, takes) in parts.into_iter().enumerate() {
        for wave in [2.0, 4.0, 8.0] {
            let writing = |other: bool| {
                let on = move |v: f64| (v / wave * std::f64::consts::TAU).sin() > 0.0;
                move |x: f64, y: f64| if (on(x) != on(y)) != other { 220 } else { 60 }
            };
            let a = blurred(&mut ctx, &writing(false), taking(takes), 0.08);
            let b = blurred(&mut ctx, &writing(true), taking(takes), 0.08);
            let hidden = (0..W * H).filter(inner).filter(|i| takes(middle(*i).0, middle(*i).1));
            let left = hidden.map(|i| (a[i as usize] - b[i as usize]).abs()).fold(0.0, f32::max);
            assert!(left < 0.06, "part {n}, {wave} pixels: {left} of 0.73 are left");
        }
    }
    let dot = |x: f64, y: f64| if away(x, y) < 1.6 { 240 } else { 40 };
    let all = blurred(&mut ctx, &dot, None, 0.08);
    let got = blurred(&mut ctx, &dot, taking(&|x, y| away(x, y) < 1.6), 0.08);
    let at = (27 * W + 48) as usize;
    assert!((got[at] - all[at]).abs() < 1e-3, "a dot does not keep its colour: {} for {}", got[at], all[at]);
}

/// A picture that is transparent in part keeps the blurred shape it had.
#[test]
fn a_maps_blur_leaves_the_pictures_own_transparency() {
    let Some(mut ctx) = ctx() else { return };
    let plane = |data: Vec<u8>| Plane { data, width: W, height: H, row_bytes: W as usize };
    let flat = |v| plane(vec![v; (W * H) as usize]);
    let alpha = plane((0..W * H).map(|i| if i / W < 27 { 255 } else { 0 }).collect());
    let raw = RawColor { space: 1, range: 1, primaries: 1, trc: 1, chroma_location: 1 };
    let info = ColorInfo::from_raw(raw, false, false, 1080);
    let planes = vec![flat(180), flat(128), flat(128), alpha];
    let frame = VideoFrame::from_planes(W, H, layout_of(Pixel::YUVA444P).unwrap(), planes, info);
    ctx.frame = Uploader::new().upload(&ctx.gpu, &frame).unwrap();
    let all = blurred_frame(&mut ctx, None, 0.08);
    let got = blurred_frame(&mut ctx, taking(&|x, _| x < 48.0), 0.08);
    let mut soft = 0;
    for i in (0..W * H).filter(|i| i % W < 48) {
        let (a, b) = (all[i as usize], got[i as usize]);
        assert!((0..4).all(|c| (a[c] - b[c]).abs() < 3e-3), "{:?}: {b:?} for {a:?}", middle(i));
        soft += u32::from(b[3] > 0.1 && b[3] < 0.9);
    }
    assert!(soft > 200, "{soft}");
}
