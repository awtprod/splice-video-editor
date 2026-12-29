//! Layers seen in perspective, on the GPU against what each pixel of the result covers, worked out
//! on the CPU.

use splice_media::color::RawColor;
use splice_media::{ColorInfo, Pixel, Plane, VideoFrame, frame::layout_of};
use splice_render::composite::{BlendSpace, EdgeMask, OutputMode};
use splice_render::{
    Affine, BlendMode, Compositor, GpuFrame, Layer, LayerFx, Linearize, Mask, MaskShape, Rect, Through, Uploader,
    read_texture,
};

mod common;

const OUT: (u32, u32) = (320, 180);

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

/// A picture of straight R'G'B'A.
fn frame(w: u32, h: u32, f: impl Fn(u32, u32) -> [f64; 4]) -> VideoFrame {
    let mut data = Vec::new();
    for i in 0..w * h {
        for v in f(i % w, i / w) {
            data.extend_from_slice(&((v.clamp(0.0, 1.0) * 65535.0).round() as u16).to_le_bytes());
        }
    }
    let raw = RawColor { space: 0, range: 2, primaries: 1, trc: 1, chroma_location: 0 };
    let plane = Plane { data, width: w, height: h, row_bytes: w as usize * 8 };
    let colour = ColorInfo::from_raw(raw, true, false, 1080);
    VideoFrame::from_planes(w, h, layout_of(Pixel::RGBA64LE).unwrap(), vec![plane], colour)
}

impl Ctx {
    fn up(&mut self, f: &VideoFrame) -> GpuFrame {
        self.up.upload(&self.gpu, f).unwrap()
    }

    /// Premultiplied, as the target holds it.
    fn drawn(&mut self, layers: &[Layer<'_>]) -> Vec<[f32; 4]> {
        let target = Compositor::target(&self.gpu, OUT.0, OUT.1).unwrap();
        self.comp.compose(&self.gpu, &target, layers).unwrap();
        read_texture(&self.gpu, &target).unwrap().2.as_chunks::<4>().0.to_vec()
    }
}

/// A sheet that leans back and to the side, all of it in view.
const LEANS: [[f64; 3]; 3] = [[0.8, -0.1, 45.0], [0.12, 0.55, 20.0], [0.0009, -0.0012, 1.0]];

fn through(rows: [[f64; 3]; 3]) -> Through {
    Through { rows, ..Through::none(OUT.0, OUT.1) }
}

/// Output pixel to flat pixel.
fn back(rows: &[[f64; 3]; 3], x: f64, y: f64) -> Option<(f64, f64)> {
    // (Two equations in two unknowns.)
    let [a, b, c] = rows;
    let (p, q) =
        ([a[0] - x * c[0], a[1] - x * c[1], x * c[2] - a[2]], [b[0] - y * c[0], b[1] - y * c[1], y * c[2] - b[2]]);
    let det = p[0] * q[1] - p[1] * q[0];
    let (u, v) = ((p[2] * q[1] - p[1] * q[2]) / det, (p[0] * q[2] - p[2] * q[0]) / det);
    (c[0] * u + c[1] * v + c[2] > 0.0).then_some((u, v))
}

/// What each pixel covers of `f` (premultiplied, flat pixels), 20 × 20 places of it.
fn truth(rows: &[[f64; 3]; 3], f: impl Fn(f64, f64) -> [f64; 4]) -> Vec<[f64; 4]> {
    let one = |i: u32| {
        let (x, y) = (f64::from(i % OUT.0), f64::from(i / OUT.0));
        let mut sum = [0.0; 4];
        for n in 0..400 {
            let (dx, dy) = (f64::from(n % 20) / 20.0 + 0.025, f64::from(n / 20) / 20.0 + 0.025);
            if let Some((u, v)) = back(rows, x + dx, y + dy)
                && (0.0..f64::from(OUT.0)).contains(&u)
                && (0.0..f64::from(OUT.1)).contains(&v)
            {
                let c = f(u, v);
                (0..4).for_each(|k| sum[k] += c[k] / 400.0);
            }
        }
        sum
    };
    (0..OUT.0 * OUT.1).map(one).collect()
}

/// The mean and the largest difference.
fn off(a: &[[f32; 4]], b: &[[f64; 4]]) -> (f64, f64) {
    let each = a.iter().zip(b).map(|(a, b)| (0..4).map(|k| (f64::from(a[k]) - b[k]).abs()).fold(0.0, f64::max));
    let list: Vec<f64> = each.collect();
    (list.iter().sum::<f64>() / list.len() as f64, list.iter().copied().fold(0.0, f64::max))
}

fn smooth(u: f64, v: f64) -> [f64; 4] {
    let s = |a: f64| 0.5 + 0.4 * a.sin();
    [s(u / 14.0), s(v / 11.0), s((u + v) / 23.0), 1.0]
}

#[test]
fn a_picture_is_seen_where_its_plane_is_and_its_edges_are_smooth() {
    let Some(mut c) = ctx() else { return };
    let pic = c.up(&frame(OUT.0, OUT.1, |x, y| smooth(f64::from(x) + 0.5, f64::from(y) + 0.5)));
    // Leaning; far away; past the camera.
    let far = [[0.05, 0.0, 150.0], [0.0, 0.04, 80.0], [0.0, 0.0, 1.0]];
    let floor = [[1.0, -0.8, 60.0], [0.0, -0.1, 80.0], [0.0, -0.005, 1.0]];
    for (name, rows, most) in [("leans", LEANS, 0.12), ("far", far, 0.12), ("floor", floor, 0.12)] {
        let got = c.drawn(&[Layer { through: Some(through(rows)), ..Layer::new(&pic, Affine::IDENTITY) }]);
        let want = truth(&rows, smooth);
        let (mean, worst) = off(&got, &want);
        println!("{name}: mean {mean:.5}, worst {worst:.4}");
        assert!(mean < 0.004 && worst < most, "{name}: {mean} {worst}");
        let covered: f64 = want.iter().map(|p| p[3]).sum();
        let mine: f64 = got.iter().map(|p| f64::from(p[3])).sum();
        assert!((covered - mine).abs() < 0.003 * covered + 0.5, "{name}: {covered} {mine}");
    }
    // Fine stripes far away are grey, and do not flicker as it moves by parts of a pixel.
    let stripes = c.up(&frame(OUT.0, OUT.1, |x, _| if x % 2 == 0 { [1.0; 4] } else { [0.0, 0.0, 0.0, 1.0] }));
    for by in [0.0, 0.3, 0.7] {
        let rows = [[0.11, 0.0, 100.0 + by], [0.0, 0.11, 60.0], [0.0, 0.0, 1.0]];
        let got = c.drawn(&[Layer { through: Some(through(rows)), ..Layer::new(&stripes, Affine::IDENTITY) }]);
        for x in 105..130 {
            let v = got[(70 * OUT.0 + x) as usize];
            assert!((v[0] - 0.5).abs() < 0.03 && v[3] == 1.0, "{by} {x}: {v:?}");
        }
    }
}

#[test]
fn what_is_done_to_a_layer_is_done_on_its_plane() {
    let Some(mut c) = ctx() else { return };
    // A smaller picture, turned and moved on the sheet, cropped and masked, half there, over another.
    let pic = c.up(&frame(100, 80, |x, y| smooth(f64::from(x) + 0.5, f64::from(y) + 0.5)));
    let below = c.up(&frame(OUT.0, OUT.1, |x, _| [f64::from(x) / 320.0, 0.25, 0.6, 1.0]));
    let transform = Affine::scale(1.5, 1.5).then(Affine::rotate(12.0)).then(Affine::translate(70.0, 40.0));
    let turned = transform.inverse().unwrap();
    let crop = Rect { x0: 5.0, y0: 0.0, x1: 100.0, y1: 70.0 };
    let mask = Mask {
        shape: MaskShape::Ellipse,
        x: 0.5,
        y: 0.5,
        w: 0.8,
        h: 0.8,
        angle: 0.0,
        feather: 0.0,
        expansion: 0.0,
        opacity: 1.0,
        invert: false,
    };
    let inside = |u: f64, v: f64| {
        let (x, y) = turned.apply(u, v);
        let round = ((x / 100.0 - 0.5) / 0.4).powi(2) + ((y / 80.0 - 0.5) / 0.4).powi(2) < 1.0;
        (round && x >= 5.0 && y < 70.0).then_some((x, y))
    };
    let fx = LayerFx { masks: vec![mask.clone()], ..Default::default() };
    let placed = Layer {
        crop: Some(crop),
        fx: Some(fx),
        opacity: 0.5,
        through: Some(through(LEANS)),
        ..Layer::new(&pic, transform)
    };
    let own = truth(&LEANS, |u, v| inside(u, v).map_or([0.0; 4], |(x, y)| smooth(x, y)));
    let under = |i: usize| [((i as u32 % OUT.0) as f64) / 320.0, 0.25, 0.6, 1.0];
    let want = |mode: fn(f64, f64) -> f64| -> Vec<[f64; 4]> {
        let of = |(i, p): (usize, &[f64; 4])| {
            let (b, a) = (under(i), 0.5 * p[3]);
            std::array::from_fn(|k| {
                if k == 3 {
                    return 1.0;
                }
                let s = if p[3] > 0.0 { p[k] / p[3] } else { 0.0 };
                a * mode(b[k], s) + (1.0 - a) * b[k]
            })
        };
        own.iter().enumerate().map(of).collect()
    };
    let base = || Layer::new(&below, Affine::IDENTITY);
    let (mean, worst) = off(&c.drawn(&[base(), placed]), &want(|_, s| s));
    println!("over: mean {mean:.5}, worst {worst:.4}");
    assert!(mean < 0.003 && worst < 0.12, "{mean} {worst}");
    let fx = LayerFx { masks: vec![mask], ..Default::default() };
    let again = Layer {
        crop: Some(crop),
        fx: Some(fx),
        opacity: 0.5,
        mode: BlendMode::Multiply,
        through: Some(through(LEANS)),
        ..Layer::new(&pic, transform)
    };
    let (mean, worst) = off(&c.drawn(&[base(), again]), &want(|b, s| b * s));
    println!("multiplied: mean {mean:.5}, worst {worst:.4}");
    assert!(mean < 0.003 && worst < 0.12, "{mean} {worst}");
}

#[test]
fn the_others_are_drawn_as_without_it() {
    let Some(mut c) = ctx() else { return };
    let pic = c.up(&frame(OUT.0, OUT.1, |x, y| smooth(f64::from(x), f64::from(y))));
    let half = || Layer { opacity: 0.5, ..Layer::new(&pic, Affine::rotate(3.0)) };
    let plain = c.drawn(&[half(), half()]);
    // One that is behind the camera leaves nothing, wherever it stands in the list.
    let gone = || {
        let behind = through([[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, -1.0]]);
        Layer { through: Some(behind), ..Layer::new(&pic, Affine::IDENTITY) }
    };
    assert_eq!(c.drawn(&[gone(), half(), gone(), half(), gone()]), plain);
    assert!(c.drawn(&[gone()]).iter().all(|p| *p == [0.0; 4]));
    // A wipe cuts the picture upright, not the plane.
    let edge = Some(EdgeMask { normal: [1.0, 0.0], offset: 160.0, softness: 0.0 });
    let cut = c.drawn(&[Layer { edge, through: Some(through(LEANS)), ..Layer::new(&pic, Affine::IDENTITY) }]);
    let whole = c.drawn(&[Layer { through: Some(through(LEANS)), ..Layer::new(&pic, Affine::IDENTITY) }]);
    for (i, (a, b)) in cut.iter().zip(&whole).enumerate() {
        assert_eq!(*a, if i as u32 % OUT.0 < 160 { *b } else { [0.0; 4] }, "{i}");
    }
    c.comp.settings.output = OutputMode::Signal;
    let target = Compositor::target(&c.gpu, OUT.0, OUT.1).unwrap();
    let refused = [Layer { through: Some(through(LEANS)), ..Layer::new(&pic, Affine::IDENTITY) }];
    assert!(c.comp.compose(&c.gpu, &target, &refused).is_err());
}
