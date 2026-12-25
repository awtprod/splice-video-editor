//! Blur, mosaic, sharpen and grain on the GPU against the same worked out on the CPU, in numbers:
//! known edges, known spreads, and a covered part compared with what is under it.

use std::sync::Arc;

use splice_media::color::RawColor;
use splice_media::{ColorInfo, Pixel, Plane, VideoFrame, frame::layout_of};
use splice_render::composite::{BlendSpace, SignalCurve};
use splice_render::secondary::{Correction, Qualifier, Range, Secondaries, Secondary};
use splice_render::{
    AdjustWindow, Affine, Blur, Compositor, Finish, GpuFrame, Grain, Layer, LayerColour, Linearize, Mask, MaskShape,
    Rect, Sharpen, ToneMap, Uploader, read_texture,
};

mod common;

/// A picture of straight R'G'B'A values.
#[derive(Clone)]
struct Pic {
    w: u32,
    h: u32,
    px: Vec<[f64; 4]>,
}

impl Pic {
    fn new(w: u32, h: u32, f: impl Fn(u32, u32) -> [f64; 4]) -> Pic {
        Pic { w, h, px: (0..w * h).map(|i| f(i % w, i / w)).collect() }
    }

    fn at(&self, x: i64, y: i64) -> [f64; 4] {
        let (x, y) = (x.clamp(0, i64::from(self.w) - 1), y.clamp(0, i64::from(self.h) - 1));
        self.px[(y * i64::from(self.w) + x) as usize]
    }

    fn map(&self, f: impl Fn([f64; 4]) -> [f64; 4]) -> Pic {
        Pic { px: self.px.iter().map(|p| f(*p)).collect(), ..*self }
    }

    /// 16-bit R'G'B'A with a BT.709 (or `trc`) signal.
    fn frame(&self, trc: i32) -> VideoFrame {
        let mut data = Vec::new();
        for p in &self.px {
            for v in p {
                data.extend_from_slice(&((v.clamp(0.0, 1.0) * 65535.0).round() as u16).to_le_bytes());
            }
        }
        let primaries = if trc == 16 { 9 } else { 1 };
        let raw = RawColor { space: 0, range: 2, primaries, trc, chroma_location: 0 };
        let colour = ColorInfo::from_raw(raw, true, false, 1080);
        let plane = Plane { data, width: self.w, height: self.h, row_bytes: self.w as usize * 8 };
        VideoFrame::from_planes(self.w, self.h, layout_of(Pixel::RGBA64LE).unwrap(), vec![plane], colour)
    }
}

struct Ctx {
    up: Uploader,
    comp: Compositor,
    gpu: common::TestGpu,
}

fn ctx() -> Option<Ctx> {
    let gpu = common::gpu()?;
    let mut comp = Compositor::new(&gpu);
    comp.settings.background = [0.0; 4];
    comp.settings.blend_space = BlendSpace::Signal;
    comp.settings.linearize = Linearize::Display;
    Some(Ctx { up: Uploader::new(), comp, gpu })
}

impl Ctx {
    fn up(&mut self, p: &Pic) -> GpuFrame {
        self.up.upload(&self.gpu, &p.frame(1)).unwrap()
    }

    /// Premultiplied, as the target holds it.
    fn raw(&mut self, w: u32, h: u32, layers: &[Layer<'_>]) -> Vec<[f32; 4]> {
        let target = Compositor::target(&self.gpu, w, h).unwrap();
        self.comp.compose(&self.gpu, &target, layers).unwrap();
        read_texture(&self.gpu, &target).unwrap().2.as_chunks::<4>().0.to_vec()
    }

    fn draw(&mut self, w: u32, h: u32, layer: Layer<'_>) -> Pic {
        let px = self.raw(w, h, &[layer]);
        let px = px.iter().map(|p| p.map(f64::from)).map(straight).collect();
        Pic { w, h, px }
    }
}

fn straight(p: [f64; 4]) -> [f64; 4] {
    if p[3] > 0.0 { [p[0] / p[3], p[1] / p[3], p[2] / p[3], p[3]] } else { p }
}

fn light(p: &Pic) -> Pic {
    p.map(|v| [0, 1, 2, 3].map(|c| if c == 3 { v[3] } else { v[c].signum() * v[c].abs().powf(2.4) * v[3] }))
}

fn signal(p: &Pic) -> Pic {
    p.map(|v| {
        let s = straight(v);
        [0, 1, 2, 3].map(|c| if c == 3 { s[3] } else { s[c].signum() * s[c].abs().powf(1.0 / 2.4) })
    })
}

/// A Gaussian by its formula, the picture continued with its edges.
fn gaussian(p: &Pic, sx: f64, sy: f64) -> Pic {
    let pass = |p: &Pic, s: f64, dx: i64, dy: i64| {
        if s == 0.0 {
            return p.clone();
        }
        let r = (4.5 * s).ceil() as i64;
        let w: Vec<f64> = (-r..=r).map(|i| (-(i * i) as f64 / (2.0 * s * s)).exp()).collect();
        let all: f64 = w.iter().sum();
        Pic::new(p.w, p.h, |x, y| {
            let mut sum = [0.0; 4];
            for (i, w) in (-r..=r).zip(&w) {
                let v = p.at(i64::from(x) + i * dx, i64::from(y) + i * dy);
                (0..4).for_each(|c| sum[c] += v[c] * w / all);
            }
            sum
        })
    };
    pass(&pass(p, sx, 1, 0), sy, 0, 1)
}

fn worst(a: &Pic, b: &Pic) -> f64 {
    assert_eq!((a.w, a.h), (b.w, b.h));
    a.px.iter().zip(&b.px).flat_map(|(a, b)| (0..4).map(move |c| (a[c] - b[c]).abs())).fold(0.0, f64::max)
}

/// Shapes and colours with hard edges, and a fine pattern.
fn scene(w: u32, h: u32) -> Pic {
    Pic::new(w, h, |x, y| {
        let (u, v) = (f64::from(x) / f64::from(h), f64::from(y) / f64::from(h));
        let round = (u - 0.9).hypot(v - 0.5) < 0.22;
        let c = if round {
            [0.9, 0.55, 0.4]
        } else if u < 0.3 {
            [0.1, 0.2 + 0.6 * v, 0.7]
        } else if v > 0.75 {
            [f64::from((x / 2 + y / 2) % 2); 3]
        } else {
            [0.25, 0.3, 0.2]
        };
        [c[0], c[1], c[2], 1.0]
    })
}

fn blur(across: f64, up: f64) -> Finish {
    Finish { blur: Some(Blur { across, up }), ..Default::default() }
}

fn finish(l: Layer<'_>, f: Finish) -> Layer<'_> {
    Layer { finish: Some(f), ..l }
}

const W: u32 = 192;
const H: u32 = 108;

fn window(x: f64, y: f64, w: f64, h: f64, feather: f64) -> Mask {
    Mask { shape: MaskShape::Rectangle, x, y, w, h, angle: 0.0, feather, expansion: 0.0, opacity: 1.0, invert: false }
}

fn hiding(window: Option<Mask>, mosaic: f64, blur: f64) -> Secondary {
    Secondary { qualifier: None, window, invert: false, correction: Correction::NEUTRAL, mosaic, blur }
}

fn colour(list: Vec<Secondary>) -> LayerColour {
    let secondaries = Some(Arc::new(Secondaries { list, ..Default::default() }));
    LayerColour { chain: Default::default(), mix: 0.0, secondaries }
}

#[test]
fn a_blur_is_the_gaussian_of_the_light_at_every_size() {
    let Some(mut c) = ctx() else { return };
    let p = scene(W, H);
    let f = c.up(&p);
    let l = light(&p);
    // From a third of a pixel to a quarter of the height (reduced two, four, eight and 16 times).
    for (sx, sy) in [(0.35, 0.35), (1.3, 1.3), (3.0, 3.0), (3.4, 3.4), (7.0, 7.0), (14.0, 14.0), (26.9, 26.9)] {
        let made = c.draw(W, H, finish(Layer::new(&f, Affine::IDENTITY), blur(sx / f64::from(H), sy / f64::from(H))));
        // (A Gaussian taken at whole pixels is narrower than its number below a pixel.)
        let want = if sx < 0.5 { None } else { Some(signal(&gaussian(&l, sx, sy))) };
        match want {
            Some(want) => {
                // (In light: just beside white, black's own signal is a very steep measure.)
                let d = worst(&light(&made), &light(&want));
                eprintln!("sigma {sx}: {d:.5} of white's light, {:.2} codes of 255", worst(&made, &want) * 255.0);
                assert!(d < 3e-3, "sigma {sx}: {d}");
                assert!(made.px.iter().all(|v| v[3] == 1.0));
            }
            None => assert!(worst(&made, &p) > 0.02 && worst(&made, &p) < 0.5),
        }
    }
    // Only across, only up: the other way is as it was.
    let across = c.draw(W, H, finish(Layer::new(&f, Affine::IDENTITY), blur(6.0 / f64::from(H), 0.0)));
    assert!(worst(&across, &signal(&gaussian(&l, 6.0, 0.0))) < 0.7 / 255.0);
    let up = c.draw(W, H, finish(Layer::new(&f, Affine::IDENTITY), blur(0.0, 6.0 / f64::from(H))));
    assert!(worst(&up, &signal(&gaussian(&l, 0.0, 6.0))) < 0.7 / 255.0);
}

#[test]
fn a_blur_grows_from_nothing_without_a_jump() {
    let Some(mut c) = ctx() else { return };
    let f = c.up(&scene(W, H));
    let mut last = c.draw(W, H, Layer::new(&f, Affine::IDENTITY));
    let mut s = 0.1;
    while s < 30.0 {
        let now = c.draw(W, H, finish(Layer::new(&f, Affine::IDENTITY), blur(s / f64::from(H), s / f64::from(H))));
        // (A step of 6 % of the size, over the sizes at which the picture is reduced further.)
        let d = worst(&light(&now), &light(&last));
        assert!(d < 0.05, "at {s}: {d}");
        last = now;
        s *= 1.06;
    }
}

#[test]
fn nothing_asked_for_is_the_same_picture_to_the_bit() {
    let Some(mut c) = ctx() else { return };
    let f = c.up(&scene(W, H));
    for space in [BlendSpace::Signal, BlendSpace::Linear] {
        c.comp.settings.blend_space = space;
        let t = Affine::scale(0.7, 0.7).then(Affine::rotate(7.0)).then(Affine::translate(11.3, 20.1));
        let plain = c.raw(W, H, &[Layer::new(&f, t)]);
        let none = Finish {
            blur: Some(Blur::default()),
            sharpen: Some(Sharpen { amount: 0.0, radius: 0.01, threshold: 0.0 }),
            grain: Some(Grain { amount: 0.0, size: 0.01, colour: true, seed: [1, 2] }),
            ..Default::default()
        };
        assert_eq!(plain, c.raw(W, H, &[finish(Layer::new(&f, t), none)]));
    }
}

#[test]
fn a_mosaic_is_the_mean_light_of_each_cell() {
    let Some(mut c) = ctx() else { return };
    let p = scene(W, H);
    let f = c.up(&p);
    let l = light(&p);
    for cell in [9.0, 13.5] {
        let hide = colour(vec![hiding(None, cell / f64::from(H), 0.0)]);
        let made = c.draw(W, H, Layer { colour: Some(hide), ..Layer::new(&f, Affine::IDENTITY) });
        let part = |i: u32, a: f64, b: f64| (b.min(f64::from(i) + 1.0) - a.max(f64::from(i))).max(0.0);
        let bounds = |i: u32, n: u32| {
            let middle = f64::from(n) / 2.0;
            let a = middle + ((f64::from(i) + 0.5 - middle) / cell).floor() * cell;
            (a, a + cell)
        };
        let want = Pic::new(W, H, |x, y| {
            let ((ax, bx), (ay, by)) = (bounds(x, W), bounds(y, H));
            let (mut sum, mut all) = ([0.0; 4], 0.0);
            for v in 0..H {
                let wy = part(v, ay, by);
                if wy == 0.0 {
                    continue;
                }
                for u in 0..W {
                    let w = wy * part(u, ax, bx);
                    (0..4).for_each(|c| sum[c] += w * l.at(i64::from(u), i64::from(v))[c]);
                    all += w;
                }
            }
            sum.map(|s| s / all)
        });
        let d = worst(&made, &signal(&want));
        assert!(d < 0.6 / 255.0, "cells of {cell}: {d}");
    }
}

/// How far a picture's neighbours differ inside a part of it: what can still be read.
fn detail(p: &Pic, x: std::ops::Range<u32>, y: std::ops::Range<u32>) -> f64 {
    let mut most = 0.0f64;
    for v in y {
        for u in x.clone() {
            let (a, b, d) = (p.at(u.into(), v.into()), p.at(u as i64 + 1, v.into()), p.at(u.into(), v as i64 + 1));
            most = most.max((a[1] - b[1]).abs()).max((a[1] - d[1]).abs());
        }
    }
    most
}

/// A "face": fine black and white writing in the middle of a calm picture.
fn plate(w: u32, h: u32) -> Pic {
    Pic::new(w, h, |x, y| {
        let (u, v) = ((f64::from(x) + 0.5) / f64::from(w), (f64::from(y) + 0.5) / f64::from(h));
        let on = (u - 0.5).abs() < 0.2 && (v - 0.5).abs() < 0.2;
        let stripe = ((u * 40.0) as i64 + (v * 24.0) as i64) % 2 == 0;
        let v = if on { f64::from(u8::from(stripe)) } else { 0.4 };
        [v, v, v, 1.0]
    })
}

#[test]
fn what_is_hidden_is_hidden_and_the_rest_is_as_it_was_to_the_bit() {
    let Some(mut c) = ctx() else { return };
    let f = c.up(&plate(W, H));
    let plain = c.raw(W, H, &[Layer::new(&f, Affine::IDENTITY)]);
    let part = window(0.5, 0.5, 0.5, 0.5, 0.0);
    for hide in [hiding(Some(part.clone()), 0.15, 0.0), hiding(Some(part.clone()), 0.0, 0.08)] {
        let raw = c.raw(W, H, &[Layer { colour: Some(colour(vec![hide])), ..Layer::new(&f, Affine::IDENTITY) }]);
        let inside = |i: usize| {
            let (x, y) = ((i as f64 % f64::from(W)).floor() + 0.5, (i as f64 / f64::from(W)).floor() + 0.5);
            (x / f64::from(W) - 0.5).abs() < 0.25 && (y / f64::from(H) - 0.5).abs() < 0.25
        };
        for (i, (a, b)) in raw.iter().zip(&plain).enumerate().filter(|(i, _)| !inside(*i)) {
            assert_eq!(a, b, "outside, at {i}");
        }
        // The writing went from black to white between neighbours; a cell's or a blur's step is
        // all there is now.
        let made = Pic { w: W, h: H, px: raw.iter().map(|p| p.map(f64::from)).collect() };
        let left = detail(&made, 60..130, 34..73);
        assert!(left < 0.25, "{left}");
    }
}

/// The hidden writing at a quarter of the size, enlarged, turned, mirrored and cropped: never
/// clearer than in the full picture.
#[test]
fn a_smaller_a_turned_and_a_cropped_picture_hide_as_much() {
    let Some(mut c) = ctx() else { return };
    // Writing that is there at a quarter of the size, and one too fine for it, which makes coarse
    // patterns of its own there.
    let fine = Pic::new(W * 4, H * 4, |x, _| {
        let v = f64::from((x * 10 / 23) % 2);
        [v, v, v, 1.0]
    });
    for f in [plate(W * 4, H * 4), fine] {
        hidden_as_much(&mut c, &f, |mosaic, blur| vec![hiding(Some(window(0.5, 0.5, 0.5, 0.5, 0.05)), mosaic, blur)]);
        // As the second of two that hide.
        hidden_as_much(&mut c, &f, |mosaic, blur| {
            let first = hiding(Some(window(0.1, 0.1, 0.1, 0.1, 0.0)), 0.1, 0.05);
            vec![first, hiding(Some(window(0.5, 0.5, 0.5, 0.5, 0.05)), mosaic, blur)]
        });
    }
}

fn hidden_as_much(c: &mut Ctx, picture: &Pic, list: impl Fn(f64, f64) -> Vec<Secondary>) {
    let f = c.up(picture);
    let hide = |mosaic, blur| Some(colour(list(mosaic, blur)));
    // The writing's own spread, light and dark: what a blur leaves of it.
    let spread = |p: &Pic| {
        let inside: Vec<f64> = (0..p.px.len())
            .filter(|i| {
                let (x, y) = (*i as u32 % p.w, *i as u32 / p.w);
                let (u, v) = (f64::from(x) / f64::from(p.w) - 0.5, f64::from(y) / f64::from(p.h) - 0.5);
                u.abs() < 0.08 && v.abs() < 0.08
            })
            .map(|i| p.px[i][1])
            .collect();
        let mean = inside.iter().sum::<f64>() / inside.len() as f64;
        (inside.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / inside.len() as f64).sqrt()
    };
    for (mosaic, blur) in [(0.1, 0.0), (0.0, 0.05)] {
        let full = c.draw(W * 4, H * 4, Layer { colour: hide(mosaic, blur), ..Layer::new(&f, Affine::IDENTITY) });
        let bare = c.draw(W * 4, H * 4, Layer::new(&f, Affine::IDENTITY));
        assert!(spread(&bare) > 0.45 && spread(&full) < 0.06, "{} {}", spread(&bare), spread(&full));
        let (cx, cy) = (f64::from(W) / 2.0, f64::from(H) / 2.0);
        let about = |t: Affine| {
            Affine::translate(-f64::from(W) * 2.0, -f64::from(H) * 2.0).then(t).then(Affine::translate(cx, cy))
        };
        let crop = Some(Rect { x0: 200.0, y0: 100.0, x1: 600.0, y1: 400.0 });
        for (name, t, crop) in [
            ("a quarter", Affine::scale(0.25, 0.25), None),
            ("a quarter, between pixels", Affine::scale(0.25, 0.25).then(Affine::translate(0.4, 0.3)), None),
            ("mirrored", Affine::scale(-0.25, 0.25), None),
            ("turned", Affine::scale(0.25, 0.25).then(Affine::rotate(30.0)), None),
            ("a tenth", Affine::scale(0.1, 0.1), None),
            ("cropped", Affine::scale(0.25, 0.25), crop),
        ] {
            let l = Layer { colour: hide(mosaic, blur), crop, ..Layer::new(&f, about(t)) };
            let small = c.draw(W, H, l);
            // (What is left of a tenth-size picture's writing is looked at where it is.)
            let small = if name == "a tenth" {
                Pic::new(76, 43, |x, y| small.at(i64::from(x) + 58, i64::from(y) + 32))
            } else {
                small
            };
            assert!(spread(&small) <= spread(&full) + 0.012, "{name}: {} over {}", spread(&small), spread(&full));
        }
    }
}

/// The monitor's quarter against the export: the same picture, only smaller. (Without fine stripes:
/// a layer is drawn smaller from four of its pixels each, with or without a blur.)
#[test]
fn a_quarter_of_the_size_is_the_same_picture_smaller() {
    let Some(mut c) = ctx() else { return };
    let mut p = scene(W * 4, H * 4);
    let calm = p.clone();
    p.px.iter_mut().enumerate().for_each(|(i, v)| *v = calm.at(i as i64 % 768, (i as i64 / 768).min(320)));
    let f = c.up(&p);
    let part = window(0.6, 0.5, 0.5, 0.7, 0.05);
    let sharpen = Some(Sharpen { amount: 1.0, radius: 0.02, threshold: 0.0 });
    for (name, hide, fin, most) in [
        ("blur", None, blur(0.03, 0.05), 0.004),
        ("blurred part", Some(hiding(Some(part.clone()), 0.0, 0.05)), Finish::default(), 0.02),
        ("mosaic", Some(hiding(Some(part), 1.0 / 9.0, 0.0)), Finish::default(), 0.02),
        ("sharpen", None, Finish { sharpen, ..Default::default() }, 0.02),
    ] {
        let look =
            |t| Layer { colour: hide.clone().map(|h| colour(vec![h])), ..finish(Layer::new(&f, t), fin.clone()) };
        let (big, small) = (look(Affine::IDENTITY), look(Affine::scale(0.25, 0.25)));
        let (full, quarter) = (c.draw(W * 4, H * 4, big), c.draw(W, H, small));
        let mean = Pic::new(W, H, |x, y| {
            let mut s = [0.0; 4];
            for i in 0..16i64 {
                let v = full.at(i64::from(x) * 4 + i % 4, i64::from(y) * 4 + i / 4);
                (0..4).for_each(|c| s[c] += v[c] / 16.0);
            }
            s
        });
        // (At a hard edge one pixel is one of two sides at a quarter, a mixture in the mean.)
        let mut far: Vec<f64> = mean.px.iter().zip(&quarter.px).map(|(a, b)| (a[0] - b[0]).abs()).collect();
        far.sort_by(f64::total_cmp);
        let (most_of, all) = (far[far.len() * 97 / 100], far[far.len() - 1]);
        eprintln!("{name}: 97 % within {most_of:.4}, all within {all:.4}");
        assert!(most_of < most, "{name}: {most_of}");
        assert!(name != "blur" || all < 0.01, "{name}: {all}");
    }
}

#[test]
fn sharpening_does_not_bring_back_what_is_hidden() {
    let Some(mut c) = ctx() else { return };
    let f = c.up(&plate(W, H));
    let hide = || Some(colour(vec![hiding(Some(window(0.5, 0.5, 0.5, 0.5, 0.0)), 0.0, 0.03)]));
    let strong = Finish { sharpen: Some(Sharpen { amount: 5.0, radius: 0.03, threshold: 0.0 }), ..Default::default() };
    let soft = c.draw(W, H, Layer { colour: hide(), ..Layer::new(&f, Affine::IDENTITY) });
    let sharp = c.draw(W, H, Layer { colour: hide(), ..finish(Layer::new(&f, Affine::IDENTITY), strong) });
    assert!(detail(&soft, 70..120, 40..68) < 0.05);
    // What is hidden is made from the picture before it: the same, to the bit.
    for y in 34..73 {
        for x in 60..130 {
            assert_eq!(sharp.at(x, y), soft.at(x, y), "{x} {y}");
        }
    }
    // (Beside it, it is sharpened.)
    assert_ne!(sharp.at(40, 54), soft.at(40, 54));
}

#[test]
fn sharpen_adds_the_difference_from_the_surroundings_and_leaves_noise_alone() {
    let Some(mut c) = ctx() else { return };
    // A red step from 0.3 to 0.6 and, on the left, noise of a hundredth.
    let p = Pic::new(W, H, |x, y| {
        let v = if x < W / 2 { 0.3 + 0.01 * f64::from((x * 7 + y * 13) % 3) / 2.0 } else { 0.6 };
        [v, v * 0.5, v * 0.25, 1.0]
    });
    let f = c.up(&p);
    let plain = c.draw(W, H, Layer::new(&f, Affine::IDENTITY));
    let s = 2.0;
    let want = Sharpen { amount: 1.5, radius: s / f64::from(H), threshold: 0.0 };
    let with = |sharpen| Finish { sharpen: Some(sharpen), ..Default::default() };
    let made = c.draw(W, H, finish(Layer::new(&f, Affine::IDENTITY), with(want)));
    let luma = p.map(|v| [0.2126 * v[0] + 0.7152 * v[1] + 0.0722 * v[2], 0.0, 0.0, 1.0]);
    let round = gaussian(&luma, s, s);
    let expected = Pic::new(W, H, |x, y| {
        let (x, y) = (i64::from(x), i64::from(y));
        let d = 1.5 * (luma.at(x, y)[0] - round.at(x, y)[0]);
        let v = p.at(x, y);
        [v[0] + d, v[1] + d, v[2] + d, 1.0]
    });
    let d = worst(&made, &expected);
    assert!(d < 1.5 / 255.0, "{d}");
    // The edge is steeper: under and over what was there.
    assert!(made.at(95, 50)[0] < 0.27 && made.at(96, 50)[0] > 0.63);
    // A threshold over the noise's differences: far from the edge nothing changes, to the bit.
    let calm = c.draw(W, H, finish(Layer::new(&f, Affine::IDENTITY), with(Sharpen { threshold: 0.02, ..want })));
    for y in 0..i64::from(H) {
        for x in 0..80 {
            assert_eq!(calm.at(x, y), plain.at(x, y));
        }
    }
    assert!(calm.at(96, 50)[0] > 0.61);
}

fn spread(p: &Pic, c: usize) -> (f64, f64) {
    let n = p.px.len() as f64;
    let mean = p.px.iter().map(|v| v[c]).sum::<f64>() / n;
    (mean, (p.px.iter().map(|v| (v[c] - mean).powi(2)).sum::<f64>() / n).sqrt())
}

fn grain(size: f64, colour: bool, frame: i64) -> Finish {
    let grain = Grain { amount: 0.05, size, colour, seed: Grain::seed(3, "a", frame) };
    Finish { grain: Some(grain), ..Default::default() }
}

fn flat(v: f64) -> Pic {
    Pic::new(480, 270, |_, _| [v, v, v, 1.0])
}

#[test]
fn grain_is_as_strong_at_every_size_and_new_on_every_frame() {
    let Some(mut c) = ctx() else { return };
    let f = c.up(&flat(0.5));
    for size in [0.001, 0.004, 0.02] {
        for scale in [0.25, 0.5, 1.0, 2.0] {
            let (w, h) = ((480.0 * scale) as u32, (270.0 * scale) as u32);
            let l = Layer::new(&f, Affine::scale(scale, scale));
            let p = c.draw(w, h, finish(l, grain(size, false, 1)));
            let (mean, s) = spread(&p, 1);
            // (Large grains: few of them on the picture.)
            let slack = 0.05 * (0.1 + size * 14.0);
            assert!((mean - 0.5).abs() < slack * 0.3, "size {size} at {scale}: mean {mean}");
            assert!((s - 0.05).abs() < slack, "size {size} at {scale}: {s}");
            assert_eq!(p.px[77][0], p.px[77][2], "grey");
        }
    }
    let make = |c: &mut Ctx, size, colour, frame| {
        c.draw(480, 270, finish(Layer::new(&f, Affine::IDENTITY), grain(size, colour, frame)))
    };
    let (a, again, b) = (make(&mut c, 0.01, false, 1), make(&mut c, 0.01, false, 1), make(&mut c, 0.01, false, 2));
    assert_eq!(worst(&a, &again), 0.0);
    let together = |a: &Pic, ca: usize, b: &Pic, cb: usize, dx: i64| {
        let ((ma, sa), (mb, sb)) = (spread(a, ca), spread(b, cb));
        let mut sum = 0.0;
        for y in 0..270 {
            for x in 0..470 {
                sum += (a.at(x, y)[ca] - ma) * (b.at(x + dx, y)[cb] - mb);
            }
        }
        sum / (470.0 * 270.0) / sa / sb
    };
    assert!(together(&a, 1, &b, 1, 0).abs() < 0.05, "the next frame's has nothing to do with it");
    // A grain is as large as it says (2.7 pixels): neighbours alike, five pixels on not.
    assert!(together(&a, 1, &a, 1, 1) > 0.6 && together(&a, 1, &a, 1, 6).abs() < 0.05);
    let col = make(&mut c, 0.01, true, 1);
    assert!((spread(&col, 0).1 - 0.05).abs() < 0.006 && together(&col, 0, &col, 2, 0).abs() < 0.05);
}

#[test]
fn grain_leaves_black_black_and_does_not_shift_the_middle() {
    let Some(mut c) = ctx() else { return };
    let black = c.up(&flat(0.0));
    let p = c.draw(480, 270, finish(Layer::new(&black, Affine::IDENTITY), grain(0.004, true, 1)));
    assert!(p.px.iter().all(|v| v[..3] == [0.0; 3]));
    let clear = c.up(&Pic::new(480, 270, |x, _| [0.5, 0.5, 0.5, f64::from(u8::from(x < 240))]));
    let p = c.draw(480, 270, finish(Layer::new(&clear, Affine::IDENTITY), grain(0.004, true, 1)));
    assert!(p.px.iter().enumerate().all(|(i, v)| i % 480 < 241 || *v == [0.0; 4]), "none where nothing is");
}

/// Red with a round hole, whose hidden colour is blue: a blur makes the edge soft, and it stays red.
#[test]
fn a_blur_takes_no_colour_from_what_is_transparent() {
    let Some(mut c) = ctx() else { return };
    let p = Pic::new(W, H, |x, y| {
        let on = (f64::from(x) - 96.0).hypot(f64::from(y) - 54.0) > 25.0;
        if on { [0.8, 0.1, 0.1, 1.0] } else { [0.0, 0.0, 1.0, 0.0] }
    });
    let f = c.up(&p);
    for t in [Affine::IDENTITY, Affine::scale(1.7, 1.7).then(Affine::rotate(20.0)).then(Affine::translate(-40.0, 30.0))]
    {
        let made = c.draw(W, H, finish(Layer::new(&f, t), blur(0.05, 0.05)));
        let mut half = 0;
        for v in made.px.iter().filter(|v| v[3] > 0.01) {
            assert!((v[0] - 0.8).abs() < 0.01 && v[2] < 0.12, "{v:?}");
            half += usize::from(v[3] > 0.2 && v[3] < 0.8);
        }
        assert!(half > 500, "{half}");
    }
    // To the picture's own edge it is as opaque as before.
    let made = c.draw(W, H, finish(Layer::new(&f, Affine::IDENTITY), blur(0.05, 0.05)));
    assert!(made.at(0, 0)[3] == 1.0 && made.at(191, 107)[3] == 1.0 && made.at(0, 54)[3] == 1.0);
}

#[test]
fn black_bars_that_are_cropped_away_do_not_come_back_as_a_dark_edge() {
    let Some(mut c) = ctx() else { return };
    let p = Pic::new(W, H, |_, y| if (14..94).contains(&y) { [0.6, 0.6, 0.6, 1.0] } else { [0.0, 0.0, 0.0, 1.0] });
    let f = c.up(&p);
    let crop = Some(Rect { x0: 0.0, y0: 14.0, x1: 192.0, y1: 94.0 });
    let made = c.draw(W, H, Layer { crop, ..finish(Layer::new(&f, Affine::IDENTITY), blur(0.06, 0.06)) });
    for y in 14..94 {
        assert!((made.at(50, y)[0] - 0.6).abs() < 2e-3, "row {y}: {:?}", made.at(50, y));
    }
    assert_eq!(made.at(50, 13)[3], 0.0);
}

/// Text: nothing round it, so that its blur goes on past the picture it is in.
#[test]
fn the_blur_of_text_goes_past_its_picture() {
    let Some(mut c) = ctx() else { return };
    let f = c.up(&Pic::new(40, 30, |_, _| [1.0, 1.0, 1.0, 1.0]));
    let text = Finish { height: f64::from(H), alone: true, ..blur(0.04, 0.04) };
    let made = c.draw(W, H, finish(Layer::new(&f, Affine::translate(70.0, 40.0)), text));
    let s = 0.04 * f64::from(H);
    let edge = |d: f64| 0.5 * (1.0 + erf(d / (s * std::f64::consts::SQRT_2)));
    for x in 55..90 {
        let want = edge(f64::from(x) + 0.5 - 70.0) - edge(f64::from(x) + 0.5 - 110.0);
        let got = made.at(x.into(), 55)[3];
        let up = edge(15.5) - edge(-14.5);
        assert!((got - want * up).abs() < 5e-3, "{x}: {got} {want}");
    }
    // And its colour is white all the way out.
    assert!(made.px.iter().filter(|v| v[3] > 0.01).all(|v| (v[0] - 1.0).abs() < 0.01));
}

fn erf(x: f64) -> f64 {
    // (The integral, by steps.)
    let n = 2000;
    let h = x / f64::from(n);
    let sum: f64 = (0..n).map(|i| (-((f64::from(i) + 0.5) * h).powi(2)).exp() * h).sum();
    sum * 2.0 / std::f64::consts::PI.sqrt()
}

/// A lamp of 4000 cd/m² beside BT.2020 green in a PQ program: mixed as light, nothing cut.
#[test]
fn an_hdr_picture_is_blurred_as_light_and_nothing_is_cut() {
    let Some(mut c) = ctx() else { return };
    let pq = |nits: f64| {
        let (m1, m2) = (2610.0 / 16384.0, 2523.0 / 32.0);
        let (c1, c2, c3) = (3424.0 / 4096.0, 2413.0 / 128.0, 2392.0 / 128.0);
        let p = (nits / 10000.0f64).powf(m1);
        ((c1 + c2 * p) / (1.0 + c3 * p)).powf(m2)
    };
    let nits = |e: f64| {
        let (m1, m2) = (2610.0 / 16384.0, 2523.0 / 32.0);
        let (c1, c2, c3) = (3424.0 / 4096.0, 2413.0 / 128.0, 2392.0 / 128.0);
        let p = e.max(0.0).powf(1.0 / m2);
        10000.0 * ((p - c1).max(0.0) / (c2 - c3 * p)).powf(1.0 / m1)
    };
    c.comp.settings.target_primaries = splice_media::Primaries::Bt2020;
    c.comp.settings.signal = SignalCurve::Pq;
    c.comp.settings.tone_map = Some(ToneMap::default());
    let lit = Pic::new(W, H, |x, _| if x < 96 { [4000.0; 4] } else { [0.0, 300.0, 0.0, 1.0] });
    let f = c.up.upload(&c.gpu, &lit.map(|v| [pq(v[0]), pq(v[1]), pq(v[2]), 1.0]).frame(16)).unwrap();
    let made = c.draw(W, H, finish(Layer::new(&f, Affine::IDENTITY), blur(0.05, 0.05)));
    let want = gaussian(&lit.map(|v| [v[0], v[1], v[2], 1.0]), 5.4, 5.4);
    for x in [0, 60, 90, 95, 96, 100, 120, 191] {
        let (g, w) = (made.at(x, 50), want.at(x, 50));
        for k in 0..3 {
            let g = nits(g[k]);
            assert!((g - w[k]).abs() < 0.02 * w[k] + 1.0, "{x} channel {k}: {g} for {}", w[k]);
        }
    }
    // Sharpened, the lamp's edge goes above it, in the colour of light.
    let sharp = Sharpen { amount: 1.0, radius: 0.02, threshold: 0.0 };
    let made =
        c.draw(W, H, finish(Layer::new(&f, Affine::IDENTITY), Finish { sharpen: Some(sharp), ..Default::default() }));
    let v = made.at(94, 50).map(nits);
    assert!(v[0] > 4800.0 && (v[0] - v[2]).abs() < 0.02 * v[0], "{v:?}");
    // Grain in an HLG program: the same spread of the 2.4 root of light round white's half.
    c.comp.settings.signal = SignalCurve::Hlg;
    let grey = c.up.upload(&c.gpu, &flat(pq(203.0 * 0.5f64.powf(2.4))).frame(16)).unwrap();
    let made = c.draw(480, 270, finish(Layer::new(&grey, Affine::IDENTITY), grain(0.004, false, 1)));
    let hlg = |e: f64| {
        let (a, b) = (0.17883277, 1.0 - 4.0 * 0.17883277);
        let k = 0.5 - a * (4.0f64 * a).ln();
        let l = if e <= 0.5 { e * e / 3.0 } else { (((e - k) / a).exp() + b) / 12.0 };
        (l.powf(1.2) * 1000.0 / 203.0).powf(1.0 / 2.4)
    };
    let (mean, s) = spread(&made.map(|v| [hlg(v[0]), hlg(v[1]), hlg(v[2]), 1.0]), 1);
    assert!((mean - 0.5).abs() < 5e-3 && (s - 0.05).abs() < 4e-3, "{mean} {s}");
}

/// Light below zero (a colour wider than the program's) keeps its sign through every step.
#[test]
fn light_below_zero_stays_below_zero() {
    let Some(mut c) = ctx() else { return };
    // BT.2020 green on a Rec. 709 program: red and blue are below zero.
    let p = Pic::new(W, H, |_, _| [0.1, 0.8, 0.1, 1.0]);
    let mut frame = p.frame(1);
    frame.color.primaries = splice_media::Primaries::Bt2020;
    let f = c.up.upload(&c.gpu, &frame).unwrap();
    let plain = c.draw(W, H, Layer::new(&f, Affine::IDENTITY));
    assert!(plain.at(9, 9)[0] < -0.2, "{:?}", plain.at(9, 9));
    let all = Finish { sharpen: Some(Sharpen { amount: 2.0, radius: 0.02, threshold: 0.0 }), ..blur(0.05, 0.05) };
    let hide = Some(colour(vec![hiding(None, 0.1, 0.0)]));
    let made = c.draw(W, H, Layer { colour: hide, ..finish(Layer::new(&f, Affine::IDENTITY), all) });
    assert!(worst(&made, &plain) < 2e-3, "{:?} {:?}", made.at(9, 9), plain.at(9, 9));
}

#[test]
fn an_adjustment_finishes_what_is_below_it_as_a_clip_does_itself() {
    let Some(mut c) = ctx() else { return };
    let p = scene(W, H);
    let f = c.up(&p);
    let half = window(0.5, 0.5, 0.4, 0.6, 0.0);
    let look = colour(vec![
        hiding(Some(half.clone()), 0.08, 0.0),
        Secondary {
            correction: Correction { gains: [0.8, 1.0, 0.9], ..Correction::NEUTRAL },
            ..hiding(None, 0.0, 0.0)
        },
    ]);
    let all = Finish {
        sharpen: Some(Sharpen { amount: 1.0, radius: 0.01, threshold: 0.0 }),
        grain: grain(0.01, true, 4).grain,
        ..blur(0.02, 0.01)
    };
    let own = Layer { colour: Some(look.clone()), ..finish(Layer::new(&f, Affine::IDENTITY), all.clone()) };
    let want = c.draw(W, H, own);
    let whole = AdjustWindow { crop: None, masks: Vec::new(), to_frame: Affine::IDENTITY, frame: (W, H) };
    let adjusted = |c: &mut Ctx, (w, h), at: Affine, opacity, win: &AdjustWindow, fin: &Finish| {
        let target = Compositor::target(&c.gpu, w, h).unwrap();
        c.comp.compose(&c.gpu, &target, &[Layer::new(&f, at)]).unwrap();
        c.comp.adjust_finished(&c.gpu, &target, Some(&look), opacity, win, fin).unwrap();
        let px = read_texture(&c.gpu, &target).unwrap().2;
        Pic { w, h, px: px.as_chunks::<4>().0.iter().map(|p| straight(p.map(f64::from))).collect() }
    };
    let made = adjusted(&mut c, (W, H), Affine::IDENTITY, 1.0, &whole, &all);
    assert!(worst(&made, &want) < 4e-3, "{}", worst(&made, &want));
    // On a monitor with bars: the same in the frame, and the bars are not mixed in.
    let at = Affine::translate(20.0, 7.0);
    let bars = AdjustWindow { to_frame: at.inverse().unwrap(), ..whole.clone() };
    let made = adjusted(&mut c, (W + 40, H + 14), at, 1.0, &bars, &all);
    let inner = Pic::new(W, H, |x, y| made.at(i64::from(x) + 20, i64::from(y) + 7));
    assert!(worst(&inner, &want) < 4e-3, "{}", worst(&inner, &want));
    assert_eq!(made.at(5, 50), [0.0; 4]);
    // Half of it, and only in its mask.
    let masked = AdjustWindow { masks: vec![half], ..whole };
    let plain = c.draw(W, H, Layer::new(&f, Affine::IDENTITY));
    let made = adjusted(&mut c, (W, H), Affine::IDENTITY, 0.5, &masked, &all);
    for (x, y, m) in [(96, 54, 0.5), (70, 40, 0.5), (10, 54, 0.0), (96, 5, 0.0)] {
        let (a, b, g) = (plain.at(x, y), want.at(x, y), made.at(x, y));
        assert!((0..3).all(|k| (g[k] - (a[k] + (b[k] - a[k]) * m)).abs() < 4e-3), "{x} {y}: {g:?}");
    }
}

/// Eight corrections that hide, more than one drawing of selections holds, each in its own place;
/// and one that selects by colour what the one before it made.
#[test]
fn every_correction_hides_its_own_selection() {
    let Some(mut c) = ctx() else { return };
    let p = Pic::new(W, H, |x, y| {
        let v = f64::from((x / 2 + y / 2) % 2);
        [v, v, v, 1.0]
    });
    let f = c.up(&p);
    let at = |i: usize| (0.1 + 0.1 * i as f64, 0.5);
    let list: Vec<_> = (0..8).map(|i| hiding(Some(window(at(i).0, 0.5, 0.05, 0.5, 0.0)), 0.0, 0.05)).collect();
    let draw =
        |c: &mut Ctx, list| c.draw(W, H, Layer { colour: Some(colour(list)), ..Layer::new(&f, Affine::IDENTITY) });
    for skip in 0..8 {
        let mut some = list.clone();
        some.remove(skip);
        let made = draw(&mut c, some);
        for i in 0..8 {
            let x = (at(i).0 * f64::from(W)) as u32;
            let left = detail(&made, x - 2..x + 2, 40..60);
            assert_eq!(left > 0.5, i == skip, "without {skip}, at {i}: {left}");
        }
    }
    // Darkened on the left, then what is dark is hidden: all of the left, half of the right.
    let dark = Qualifier {
        hue: None,
        saturation: None,
        luma: Some(Range { low: 0.0, high: 0.4, soft: 0.0 }),
        black: 0.0,
        white: 1.0,
    };
    let dim = Correction { gains: [0.3; 3], ..Correction::NEUTRAL };
    let made = draw(
        &mut c,
        vec![
            Secondary { correction: dim, ..hiding(Some(window(0.25, 0.5, 0.5, 1.0, 0.0)), 0.0, 0.0) },
            Secondary { qualifier: Some(dark), ..hiding(None, 0.0, 0.05) },
        ],
    );
    assert!(detail(&made, 20..60, 30..80) < 0.05, "{}", detail(&made, 20..60, 30..80));
    assert!(detail(&made, 130..170, 30..80) > 0.2);
}

/// A correction that only hides leaves the light it mixes as it is: over white too.
#[test]
fn hiding_cuts_no_light() {
    let Some(mut c) = ctx() else { return };
    let f = c.up(&Pic::new(W, H, |x, _| {
        let v = 0.9 + f64::from((x / 3) % 2) * 0.6;
        [v, v * 0.5, 0.1, 1.0]
    }));
    let hidden = Layer { colour: Some(colour(vec![hiding(None, 0.0, 0.05)])), ..Layer::new(&f, Affine::IDENTITY) };
    let hidden = c.draw(W, H, hidden);
    let blurred = c.draw(W, H, finish(Layer::new(&f, Affine::IDENTITY), blur(0.05, 0.05)));
    assert!(worst(&hidden, &blurred) < 1e-4 && blurred.at(96, 54)[0] > 1.05, "{:?}", blurred.at(96, 54));
}
