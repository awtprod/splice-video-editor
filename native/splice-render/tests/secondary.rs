//! Secondary corrections on the GPU, per pixel against the CPU formulas
//! (`splice_render::secondary`), in a layer and in an adjustment pass, and what they select.

use std::sync::Arc;

use splice_media::color::RawColor;
use splice_media::{ColorInfo, Pixel, Plane, VideoFrame, frame::layout_of};
use splice_render::composite::BlendSpace;
use splice_render::secondary::{Correction, Qualifier, Range, Secondaries, Secondary};
use splice_render::{
    AdjustWindow, Affine, ColourChain, Compositor, HdrWheels, Layer, LayerColour, LayerFx, Linearize, Mask, MaskShape,
    Stabilised, Uploader, read_texture,
};

mod common;

const W: u32 = 96;
const H: u32 = 54;
const ASPECT: f64 = W as f64 / H as f64;

fn range(low: f32, high: f32, soft: f32) -> Option<Range> {
    Some(Range { low, high, soft })
}

fn qualifier(hue: Option<Range>, saturation: Option<Range>, luma: Option<Range>) -> Qualifier {
    Qualifier { hue, saturation, luma, black: 0.0, white: 1.0 }
}

fn window(shape: MaskShape) -> Mask {
    Mask {
        shape,
        x: 0.45,
        y: 0.55,
        w: 0.6,
        h: 0.7,
        angle: 0.4,
        feather: 0.2,
        expansion: 0.03,
        opacity: 0.9,
        invert: false,
    }
}

/// A correction that uses every stage.
fn strong() -> Correction {
    Correction {
        contrast: Some([1.3, -0.12]),
        matrix: Some([[0.9, 0.2, -0.1], [0.05, 0.9, 0.05], [-0.2, 0.1, 1.1]]),
        gains: [1.2, 1.0, 0.8],
        wheels: Some(HdrWheels {
            lift: [0.05, 0.0, -0.05],
            power: [0.8, 1.0, 1.2],
            gain: [1.1, 0.95, 1.0],
            offset: [0.02, -0.02, 0.0],
        }),
    }
}

fn gain(g: f32) -> Correction {
    Correction { gains: [g; 3], ..Correction::NEUTRAL }
}

fn one(qualifier: Option<Qualifier>, window: Option<Mask>, correction: Correction) -> Secondary {
    Secondary { qualifier, window, invert: false, correction, mosaic: 0.0, blur: 0.0 }
}

/// Eight, of every kind.
fn many() -> Vec<Secondary> {
    let star = vec![[-0.5, -0.5], [0.5, -0.3], [0.1, 0.1], [0.4, 0.5], [-0.5, 0.4]];
    let clean = Qualifier { black: 0.2, white: 0.7, ..qualifier(range(0.5, 0.75, 0.1), None, range(0.2, 0.8, 0.2)) };
    vec![
        one(Some(qualifier(range(0.95, 0.12, 0.05), None, None)), None, strong()),
        one(None, Some(window(MaskShape::Ellipse)), Correction { contrast: Some([0.7, 0.15]), ..Correction::NEUTRAL }),
        one(Some(clean), Some(window(MaskShape::Polygon(star))), gain(1.5)),
        Secondary { invert: true, ..one(None, Some(window(MaskShape::Rectangle)), gain(0.6)) },
        one(Some(qualifier(None, range(0.31, 1.0, 0.0), None)), None, Correction { gains: [1.0; 3], ..strong() }),
        one(Some(qualifier(range(0.0, 1.0, 0.0), None, range(0.0, 0.4, 0.1))), None, gain(1.1)),
        Secondary { invert: true, ..one(Some(qualifier(range(0.25, 0.45, 0.1), None, None)), None, gain(1.1)) },
        one(None, None, Correction { contrast: Some([1.05, 0.0]), ..Correction::NEUTRAL }),
    ]
}

/// The R'G'B' of a pixel of [`picture`]: every hue, at many saturations and levels.
fn rgb(x: u32, y: u32) -> [f64; 3] {
    let v = code(x, y).map(f64::from);
    let (y, cb, cr) = ((v[0] - 64.0) / 876.0, (v[1] - 512.0) / 896.0, (v[2] - 512.0) / 896.0);
    let (kr, kb) = (0.2126, 0.0722);
    let (r, b) = (y + 2.0 * (1.0 - kr) * cr, y + 2.0 * (1.0 - kb) * cb);
    [r, (y - kr * r - kb * b) / (1.0 - kr - kb), b]
}

fn code(x: u32, y: u32) -> [u16; 3] {
    let turn = f64::from(x) / f64::from(W) * std::f64::consts::TAU;
    let level = f64::from(y % 9) / 8.0;
    let strength = f64::from(y / 9) / 5.0 * 300.0 * (1.0 - (2.0 * level - 1.0).abs());
    [
        (64.0 + 876.0 * level).round() as u16,
        (512.0 + strength * turn.cos()).round() as u16,
        (512.0 + strength * turn.sin()).round() as u16,
    ]
}

fn picture() -> VideoFrame {
    let mut planes = vec![Vec::new(), Vec::new(), Vec::new()];
    for y in 0..H {
        for x in 0..W {
            for (p, v) in planes.iter_mut().zip(code(x, y)) {
                p.extend_from_slice(&v.to_le_bytes());
            }
        }
    }
    let raw = RawColor { space: 1, range: 1, primaries: 1, trc: 1, chroma_location: 1 };
    let colour = ColorInfo::from_raw(raw, false, false, 1080);
    let planes =
        planes.into_iter().map(|data| Plane { data, width: W, height: H, row_bytes: W as usize * 2 }).collect();
    VideoFrame::from_planes(W, H, layout_of(Pixel::YUV444P10LE).unwrap(), planes, colour)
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

fn colour(list: Vec<Secondary>, view: Option<usize>) -> LayerColour {
    let secondaries = Some(Arc::new(Secondaries { list, view, ..Default::default() }));
    LayerColour { chain: Arc::new(ColourChain { clamp: true, ..Default::default() }), mix: 0.0, secondaries }
}

impl Ctx {
    /// The picture at `scale`, with a colour and effects.
    fn layer(&mut self, scale: u32, colour: Option<LayerColour>, fx: Option<LayerFx>) -> Vec<f32> {
        let target = Compositor::target(&self.gpu, W * scale, H * scale).unwrap();
        let s = f64::from(scale);
        let layer = Layer { colour, fx, ..Layer::new(&self.frame, Affine::scale(s, s)) };
        self.comp.compose(&self.gpu, &target, &[layer]).unwrap();
        read_texture(&self.gpu, &target).unwrap().2
    }

    fn adjusted(&mut self, colour: &LayerColour, window: Option<&AdjustWindow>) -> Vec<f32> {
        let target = Compositor::target(&self.gpu, W, H).unwrap();
        self.comp.compose(&self.gpu, &target, &[Layer::new(&self.frame, Affine::IDENTITY)]).unwrap();
        self.comp.adjust_in(&self.gpu, &target, colour, 1.0, window).unwrap();
        read_texture(&self.gpu, &target).unwrap().2
    }
}

fn same(got: &[f32], want: impl Fn(u32, u32) -> [f32; 3], within: f32, what: &str) {
    let mut worst = (0.0f32, String::new());
    for y in 0..H {
        for x in 0..W {
            let i = ((y * W + x) * 4) as usize;
            let w = want(x, y);
            for c in 0..3 {
                let d = (got[i + c] - w[c]).abs();
                if d > worst.0 {
                    worst = (d, format!("({x}, {y}) {:?} wanted {w:?}, from {:?}", &got[i..i + 3], rgb(x, y)));
                }
            }
        }
    }
    assert!(worst.0 < within, "{what}: {} at {}", worst.0, worst.1);
}

fn at(x: u32, y: u32) -> (f64, f64) {
    ((f64::from(x) + 0.5) / f64::from(W), (f64::from(y) + 0.5) / f64::from(H))
}

fn expected(list: &[Secondary]) -> impl Fn(u32, u32) -> [f32; 3] {
    let s = Secondaries { list: list.to_vec(), ..Default::default() };
    move |x, y| {
        let (u, v) = at(x, y);
        s.evaluate(rgb(x, y).map(|v| v as f32), u, v, ASPECT).map(|v| v.clamp(0.0, 1.0))
    }
}

#[test]
fn a_layer_and_an_adjustment_match_the_cpu_formulas() {
    let Some(mut ctx) = ctx() else { return };
    let all = many();
    for (i, s) in all.iter().enumerate() {
        // (Hard edges: the rounding of the two sides of a comparison may differ on a border.)
        let got = ctx.layer(1, Some(colour(vec![s.clone()], None)), None);
        same(&got, expected(std::slice::from_ref(s)), 1e-3, &format!("number {i}"));
    }
    let got = ctx.layer(1, Some(colour(all.clone(), None)), None);
    same(&got, expected(&all), 2e-3, "all eight, one after the other");
    let plain = ctx.layer(1, None, None);
    assert!(got.iter().zip(&plain).filter(|(a, b)| (*a - *b).abs() > 0.05).count() > 2000, "they do something");

    // (What it grades was rounded to 16-bit float, and eight in a row make more of that.)
    same(&ctx.adjusted(&colour(all.clone(), None), None), expected(&all), 8e-3, "an adjustment");
    let frame = AdjustWindow { crop: None, masks: Vec::new(), to_frame: Affine::IDENTITY, frame: (W, H) };
    same(&ctx.adjusted(&colour(all.clone(), None), Some(&frame)), expected(&all), 8e-3, "with its own window");
    // The adjustment's own mask limits the whole grade, over the secondaries' windows.
    let mask = window(MaskShape::Rectangle);
    let masked = AdjustWindow { masks: vec![mask.clone()], ..frame.clone() };
    let whole = expected(&all);
    let want = |x: u32, y: u32| {
        let (u, v) = at(x, y);
        let (m, a, b) = (mask.coverage(u, v, ASPECT) as f32, rgb(x, y).map(|v| v as f32), whole(x, y));
        [0, 1, 2].map(|c| a[c] + (b[c] - a[c]) * m)
    };
    same(&ctx.adjusted(&colour(all.clone(), None), Some(&masked)), want, 8e-3, "masked");
}

#[test]
fn a_window_is_the_mask_of_the_same_numbers() {
    // Black where the window is, and the same picture through the mask: the one's coverage is what
    // the other lacks.
    let Some(mut ctx) = ctx() else { return };
    for shape in
        [MaskShape::Rectangle, MaskShape::Ellipse, MaskShape::Polygon(vec![[-0.5, -0.5], [0.5, 0.0], [-0.2, 0.5]])]
    {
        let mask = window(shape);
        for scale in [1, 2] {
            // A stabilised picture's window and mask are both of the picture it shows.
            let inner = Affine { a: 0.9, b: 0.1, c: 4.0, d: -0.1, e: 0.9, f: 6.0 };
            let stabilised = (scale == 2).then_some(Stabilised { inner });
            let steady = || LayerFx { stabilised, ..Default::default() };
            let covered = colour(vec![one(None, Some(mask.clone()), gain(0.0))], None);
            let dark = ctx.layer(scale, Some(covered), Some(steady()));
            let through = ctx.layer(scale, None, Some(LayerFx { masks: vec![mask.clone()], ..steady() }));
            let plain = ctx.layer(scale, None, Some(steady()));
            for ((d, t), p) in dark.chunks(4).zip(through.chunks(4)).zip(plain.chunks(4)) {
                // (Graded pictures are cut to 0..1.)
                for c in (0..3).filter(|c| (0.0..=1.0).contains(&p[*c])) {
                    assert!((d[c] + t[c] - p[c]).abs() < 2e-3, "{d:?} + {t:?} != {p:?} ({mask:?})");
                }
            }
        }
    }
}

#[test]
fn the_view_shows_the_selection_and_leaves_the_rest_grey() {
    let Some(mut ctx) = ctx() else { return };
    let list = vec![one(None, Some(window(MaskShape::Ellipse)), gain(0.5)), many()[0].clone()];
    let first = Secondaries { list: list[..1].to_vec(), ..Default::default() };
    let done = expected(&list);
    let got = ctx.layer(1, Some(colour(list.clone(), Some(1))), None);
    let want = |x: u32, y: u32| {
        let (u, v) = at(x, y);
        // It selects by the picture the first one leaves.
        let m = list[1].matte(first.evaluate(rgb(x, y).map(|v| v as f32), u, v, ASPECT), u, v, ASPECT);
        let p = done(x, y);
        let grey = 0.4 + 0.2 * (0.2126 * p[0] + 0.7152 * p[1] + 0.0722 * p[2]);
        p.map(|v| grey + (v - grey) * m)
    };
    same(&got, want, 2e-3, "the view");
}

#[test]
fn a_qualifier_selects_what_it_says() {
    let hue = |low, high, soft| qualifier(range(low, high, soft), None, None);
    let (red, orange, green, blue) = ([0.8, 0.1, 0.1], [0.8, 0.45, 0.1], [0.1, 0.8, 0.1], [0.1, 0.1, 0.8]);
    // Round through red, from both sides.
    let warm = hue(0.95, 0.1, 0.0);
    assert_eq!([red, orange, green, blue].map(|p| warm.matte(p)), [1.0, 1.0, 0.0, 0.0]);
    let pink = [0.8, 0.1, 0.12];
    assert_eq!(warm.matte(pink), 1.0, "just short of red");
    // Half way out in a soft edge.
    let soft = hue(0.2, 0.3333333, 0.2);
    let away = 0.1 / 0.2;
    let teal = [0.1, 0.8, 0.1 + 0.7 * 0.6];
    let m = soft.matte(teal);
    assert!((m - (1.0 - away * away * (3.0 - 2.0 * away))).abs() < 1e-3, "{m}");
    // A grey has no hue; a hue that goes all the way round asks for none.
    assert_eq!(warm.matte([0.5; 3]), 0.0);
    assert_eq!(hue(0.0, 1.0, 0.0).matte([0.5; 3]), 1.0);
    // The faint colour of noise counts little, black is no colour at all.
    let faint = warm.matte([0.5 + 1.0 / 255.0, 0.5, 0.5]);
    assert!((faint - 0.25).abs() < 1e-3, "{faint}");
    let coloured = qualifier(None, range(0.2, 1.0, 0.0), None);
    assert_eq!([red, [0.5; 3], [0.0; 3]].map(|p| coloured.matte(p)), [1.0, 0.0, 0.0]);
    let bright = qualifier(None, None, range(0.6, 1.0, 0.0));
    assert_eq!([[0.7; 3], [0.5; 3], [3.0; 3]].map(|p| bright.matte(p)), [1.0, 0.0, 1.0], "whites over 1 too");
    // Every range must agree, and the clean-up cuts the weak and fills the strong.
    let both = qualifier(range(0.95, 0.1, 0.0), None, range(0.6, 1.0, 0.0));
    assert_eq!([red, [0.7; 3], [1.0, 0.6, 0.5]].map(|p| both.matte(p)), [0.0, 0.0, 1.0]);
    let clean = Qualifier { black: 0.3, white: 0.6, ..soft };
    assert_eq!(clean.matte(teal), ((m - 0.3) / 0.3).clamp(0.0, 1.0));
}
