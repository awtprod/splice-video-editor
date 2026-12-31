//! The rules of the noise reduction, each on small drawn films whose clean picture is known.
//! (What it is worth next to other filters: `denoise_films`.)

use splice_media::color::RawColor;
use splice_media::frame::{direct_formats, layout_of};
use splice_media::{ColorInfo, Family, Pixel, Plane as Bytes, Range, VideoFrame};
use splice_render::denoise::measure::{Measure, usual_levels};
use splice_render::denoise::{REMOVED_GAIN, Show, read_planes};
use splice_render::{Affine, Compositor, Denoise, Denoiser, GpuFrame, Layer, Noise, Uploader, read_texture};

mod common;
mod films;

use films::*;

const W: usize = 256;
const H: usize = 192;

struct Ctx {
    d: Denoiser,
    up: Uploader,
    gpu: common::TestGpu,
}

fn ctx() -> Option<Ctx> {
    let gpu = common::gpu()?;
    Some(Ctx { d: Denoiser::new(&gpu), up: Uploader::new(), gpu })
}

/// What a camera like `MID` makes, as `measure` finds it.
fn usual() -> Denoise {
    let luma = Noise { level: 0.015, grain: 0.45 };
    Denoise { luma, colour: Noise { level: 0.011, grain: 0.4 }, levels: usual_levels(), amounts: [1.0; 2] }
}

impl Ctx {
    fn frames(&mut self, f: &[Frame]) -> Vec<GpuFrame> {
        f.iter().map(|f| self.up.upload(&self.gpu, &decoded(f, 10)).unwrap()).collect()
    }

    fn codes(&mut self, frame: &GpuFrame, near: &[&GpuFrame], d: &Denoise, show: Show) -> Vec<Vec<u16>> {
        let made = self.d.run(&self.gpu, frame, near, d, show).unwrap().unwrap();
        read_planes(&self.gpu, &made).unwrap()
    }

    fn run(&mut self, frame: &GpuFrame, near: &[&GpuFrame], d: &Denoise) -> Frame {
        let p = self.codes(frame, near, d, Show::Picture);
        let (w, h) = (frame.width as usize, frame.height as usize);
        let colour = |k: usize| {
            Plane::new(w / 2, h / 2, |x, y| (f32::from(p[1][(y * (w / 2) + x) * 2 + k]) / 256.0 - 128.0) / 224.0)
        };
        [Plane::new(w, h, |x, y| (f32::from(p[0][y * w + x]) / 256.0 - 16.0) / 219.0), colour(0), colour(1)]
    }
}

fn off(a: &Frame, b: &Frame, plane: usize) -> f64 {
    db(error(&a[plane], &b[plane], 4, |_, _| true))
}

/// A frame of any layout with samples that look random.
fn any(format: Pixel, w: u32, h: u32, full: bool) -> VideoFrame {
    let layout = layout_of(format).unwrap();
    let mut r = Rng(7);
    let planes = layout.planes.iter().enumerate().map(|(i, p)| {
        let (pw, ph) = (w.div_ceil(1 << p.log2_w), h.div_ceil(1 << p.log2_h));
        let row_bytes = pw as usize * usize::from(p.channels) * usize::from(p.bytes_per_sample);
        let mut data: Vec<u8> = (0..row_bytes * ph as usize).map(|_| (r.next() >> 24) as u8).collect();
        // (A sample holds no more bits than its depth says.)
        for c in layout.components.iter().filter(|c| usize::from(c.plane) == i && p.bytes_per_sample == 2) {
            for v in data.as_chunks_mut::<2>().0.iter_mut().skip(c.channel.into()).step_by(p.channels.into()) {
                let kept = (((1u32 << c.depth) - 1) << c.shift) as u16;
                *v = (u16::from_le_bytes(*v) & kept).to_le_bytes();
            }
        }
        Bytes { data, width: pw, height: ph, row_bytes }
    });
    let planes = planes.collect();
    let rgb = layout.family == Family::Rgb || format!("{format:?}").starts_with("GBR");
    let raw = RawColor {
        space: if rgb { 0 } else { 1 },
        range: 1 + i32::from(full),
        primaries: 1,
        trc: 1,
        chroma_location: 1,
    };
    let colour = ColorInfo::from_raw(raw, rgb, false, 1080);
    VideoFrame::from_planes(w, h, layout, planes, colour)
}

/// With nothing to take out, every layout there is comes out as it went in, in sixteen bits.
#[test]
fn a_strength_of_nothing_changes_no_sample() {
    let Some(mut c) = ctx() else { return };
    let none = Denoise { amounts: [0.0; 2], ..usual() };
    let mut seen = 0;
    for format in direct_formats() {
        for full in [false, true] {
            let f = any(format, 38, 26, full);
            let up = c.up.upload(&c.gpu, &f).unwrap();
            let made = c.d.run(&c.gpu, &up, &[], &none, Show::Picture).unwrap().unwrap();
            assert_eq!((made.width, made.height, made.color, made.alpha), (up.width, up.height, up.color, up.alpha));
            let l = made.layout.clone();
            let planes = read_planes(&c.gpu, &made).unwrap();
            // Red, green and blue are in that order in what is made.
            let gbr = l.family == Family::Rgb && f.layout.family == Family::Yuv;
            assert_eq!(l.components.len(), f.layout.components.len(), "{format:?}");
            for (i, comp) in l.components.iter().enumerate() {
                let was = if gbr && i < 3 { [2, 0, 1][i] } else { i };
                let depth = f.layout.components[was].depth;
                let p = l.planes[usize::from(comp.plane)];
                let alpha = l.has_alpha && i + 1 == l.components.len();
                let wide = made.width.div_ceil(1 << p.log2_w) as usize;
                for (x, y) in (0..made.width).flat_map(|x| (0..made.height).map(move |y| (x, y))) {
                    let at = (y >> p.log2_h) as usize * wide + (x >> p.log2_w) as usize;
                    let now = planes[usize::from(comp.plane)][at * usize::from(p.channels) + usize::from(comp.channel)];
                    let code = f.sample(was, x, y);
                    let up16 = |max: f64| (f64::from(code) / max * 65535.0).round();
                    let colour = i > 0 && !alpha && l.family == Family::Yuv;
                    let expected = match made.color.range {
                        _ if alpha => up16(f64::from((1u32 << depth) - 1)),
                        Range::Limited => f64::from(code) * f64::from(1u32 << (16 - depth)),
                        Range::Full if colour => {
                            let middle = f64::from(1u32 << (depth - 1));
                            let v = (f64::from(code) - middle) / f64::from((1u32 << depth) - 1) * 65535.0 + 32768.0;
                            v.round().clamp(0.0, 65535.0)
                        }
                        Range::Full => up16(f64::from((1u32 << depth) - 1)),
                    };
                    let apart = (f64::from(now) - expected).abs();
                    // (Full range is not a whole multiple: the last of sixteen bits may round.)
                    let may = if made.color.range == Range::Limited && !alpha { 0.0 } else { 1.0 };
                    assert!(apart <= may, "{format:?} full {full} component {i} at {x},{y}: {now}, not {expected}");
                }
            }
            seen += 1;
        }
    }
    assert!(seen > 100, "{seen} layouts");
}

/// What is made of every layout is drawn as the picture it was made of, pixel for pixel.
#[test]
fn every_layout_is_drawn_as_before() {
    let Some(mut c) = ctx() else { return };
    let none = Denoise { amounts: [0.0; 2], ..usual() };
    let mut comp = Compositor::new(&c.gpu);
    let mut worst = 0f32;
    for format in direct_formats() {
        let was = c.up.upload(&c.gpu, &any(format, 38, 26, false)).unwrap();
        let made = c.d.run(&c.gpu, &was, &[], &none, Show::Picture).unwrap().unwrap();
        let [was, made] = [&was, &made].map(|f| {
            let target = Compositor::target(&c.gpu, 38, 26).unwrap();
            let drawn = comp.compose(&c.gpu, &target, &[Layer::new(f, Affine::IDENTITY)]);
            drawn.unwrap_or_else(|e| panic!("{format:?}, {:?}: {e}", f.layout));
            read_texture(&c.gpu, &target).unwrap().2
        });
        // (Light of more than two is held in steps of 0.002.)
        let apart = was.iter().zip(&made).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
        assert!(apart < 5e-3, "{format:?}: {apart} apart");
        worst = worst.max(apart);
    }
    println!("at most {worst} apart");
}

/// Noise goes, more of it with neighbours, and the clean picture comes nearer.
#[test]
fn the_picture_comes_nearer_to_the_clean_one() {
    let Some(mut c) = ctx() else { return };
    for (scene, one, two) in [(Scene::Still, 3.0, 5.0), (Scene::Pan(3.4, 0.6), 3.0, 4.5)] {
        let (clean, noisy) = film(scene, &MID, W, H, 5, 3);
        let f = c.frames(&noisy);
        let still = c.run(&f[2], &[], &usual());
        let timed = c.run(&f[2], &[&f[0], &f[1], &f[3], &f[4]], &usual());
        for (plane, name) in [(0, "brightness"), (1, "blue"), (2, "red")] {
            let was = off(&clean[2], &noisy[2], plane);
            let (a, b) = (off(&clean[2], &still, plane), off(&clean[2], &timed, plane));
            println!("{scene:?} {name}: {was:.2} dB, in the frame {a:.2}, over time {b:.2}");
            assert!(a > was + one, "{scene:?} {name}: {was:.2} to {a:.2} dB");
            assert!(b > was + two && b > a + 1.0, "{scene:?} {name}: {was:.2}, {a:.2}, over time {b:.2} dB");
        }
    }
}

/// Brightness and colour each have their own strength, and leave the other alone to the bit.
#[test]
fn each_plane_has_its_own_strength() {
    let Some(mut c) = ctx() else { return };
    let (_, noisy) = film(Scene::Still, &MID, W, H, 2, 4);
    let f = c.frames(&noisy);
    let none = Denoise { amounts: [0.0; 2], ..usual() };
    let was = c.codes(&f[0], &[], &none, Show::Picture);
    for near in [&[][..], &[&f[1]]] {
        let luma = c.codes(&f[0], near, &Denoise { amounts: [1.0, 0.0], ..usual() }, Show::Picture);
        let colour = c.codes(&f[0], near, &Denoise { amounts: [0.0, 1.0], ..usual() }, Show::Picture);
        assert!(luma[0] != was[0] && luma[1] == was[1], "only the brightness was asked for");
        assert!(colour[0] == was[0] && colour[1] != was[1], "only the colour was asked for");
    }
}

/// No ghost: beside the edge of something that moves, time makes nothing worse, in brightness or in
/// colour (which only a test of them all together sees: the ball is as bright as the wall).
#[test]
fn nothing_that_moves_leaves_a_ghost() {
    let Some(mut c) = ctx() else { return };
    for camera in [LOW, MID, HIGH] {
        let k = if camera == LOW {
            0.47
        } else if camera == MID {
            1.0
        } else {
            2.0
        };
        let (clean, noisy) = film(Scene::Ball, &camera, 360, 300, 5, 5);
        let f = c.frames(&noisy);
        let mut with = usual();
        with.luma.level *= k;
        with.colour.level *= k;
        let still = c.run(&f[2], &[], &with);
        let timed = c.run(&f[2], &[&f[0], &f[1], &f[3], &f[4]], &with);
        for (plane, name) in [(0, "brightness"), (1, "blue"), (2, "red")] {
            let s = clean[2][0].w / clean[2][plane].w;
            let edge = |x: usize, y: usize| {
                let (cx, cy, r) = ball(2);
                (((x * s) as f32 - cx).hypot((y * s) as f32 - cy) - r).abs() < 12.0
            };
            let [a, b] = [&still, &timed].map(|p| db(error(&clean[2][plane], &p[plane], 4, edge)));
            println!("{} {name}: beside the edge {a:.2} dB in the frame, {b:.2} over time", camera.name);
            assert!(b > a - 0.05, "{} {name}: {a:.2} dB without time, {b:.2} with", camera.name);
        }
    }
}

/// A neighbour from another shot does little (the engine leaves out what is behind a cut; this is what
/// the test of each pixel makes of a flash, or of a cut that was not seen).
#[test]
fn a_neighbour_from_another_shot_does_little() {
    let Some(mut c) = ctx() else { return };
    let (clean, noisy) = film(Scene::Still, &MID, W, H, 1, 6);
    let (_, other) = film(Scene::Pan(640.0, 170.0), &MID, W, H, 2, 9);
    let (f, o) = (c.frames(&noisy), c.frames(&other));
    let alone = off(&clean[0], &c.run(&f[0], &[], &usual()), 0);
    let beside = off(&clean[0], &c.run(&f[0], &[&o[1]], &usual()), 0);
    println!("alone {alone:.2} dB, with another shot's frame {beside:.2}");
    assert!(alone - beside < 0.8, "alone {alone:.2} dB, with another shot's frame {beside:.2}");
}

/// A still scene flickers less, by half and more.
#[test]
fn what_stands_still_stays_still() {
    let Some(mut c) = ctx() else { return };
    let (_, noisy) = film(Scene::Still, &MID, W, H, 6, 7);
    let f = c.frames(&noisy);
    let [a, b] = [2usize, 3].map(|k| {
        let near: Vec<&GpuFrame> = (0..6).filter(|i| *i != k && i.abs_diff(k) <= 2).map(|i| &f[i]).collect();
        c.run(&f[k], &near, &usual())
    });
    let differ = |a: &Frame, b: &Frame| error(&a[0], &b[0], 4, |_, _| true).sqrt() * 219.0;
    let (was, now) = (differ(&noisy[2], &noisy[3]), differ(&a, &b));
    println!("from one frame to the next: {was:.2}, then {now:.2} (codes of eight bits)");
    assert!(now < 0.3 * was, "{was:.2} to {now:.2}");
}

/// The same frames give the same bits, whatever was made between; neighbours of another size or
/// layout are left out; and working memory is that of one frame.
#[test]
fn the_same_frames_give_the_same_bits_and_no_memory_piles_up() {
    let Some(mut c) = ctx() else { return };
    let (_, noisy) = film(Scene::Ball, &MID, W, H, 3, 8);
    let (_, small) = film(Scene::Ball, &MID, 128, 96, 3, 8);
    let (f, s) = (c.frames(&noisy), c.frames(&small));
    let near = [&f[0], &f[2]];
    let first = c.codes(&f[1], &near, &usual(), Show::Picture);
    let held = c.d.held();
    for i in 0..6 {
        c.codes(&s[i % 3], &[&s[(i + 1) % 3]], &usual(), Show::Picture);
        c.codes(&f[i % 3], &[], &usual(), Show::Picture);
    }
    assert!(c.codes(&f[1], &near, &usual(), Show::Picture) == first, "other frames came between");
    assert_eq!(c.d.held(), held, "textures kept after the same frame");
    let wide = decoded(&noisy[0], 8);
    let other = c.up.upload(&c.gpu, &wide).unwrap();
    let with = c.codes(&f[1], &[&s[0], &f[0], &other, &f[2]], &usual(), Show::Picture);
    assert!(with == first, "a neighbour of another size or depth was used");
    c.d.rest();
    assert_eq!(c.d.held(), 0);
}

/// The view of what is taken out: grey, less the difference, so many times as strong.
#[test]
fn what_is_taken_out_can_be_seen() {
    let Some(mut c) = ctx() else { return };
    let (_, noisy) = film(Scene::Still, &MID, W, H, 2, 10);
    let f = c.frames(&noisy);
    let none = Denoise { amounts: [0.0; 2], ..usual() };
    let was = c.codes(&f[0], &[&f[1]], &none, Show::Picture);
    let now = c.codes(&f[0], &[&f[1]], &usual(), Show::Picture);
    let seen = c.codes(&f[0], &[&f[1]], &usual(), Show::Removed);
    let grey = [(16.0 + 219.0 / 2.0) * 256.0, 128.0 * 256.0];
    let mut most = 0.0f64;
    for plane in 0..2 {
        for i in 0..was[plane].len() {
            let taken = f64::from(was[plane][i]) - f64::from(now[plane][i]);
            let expected = (grey[plane] + REMOVED_GAIN * taken).clamp(0.0, 65535.0);
            most = most.max((f64::from(seen[plane][i]) - expected).abs());
        }
    }
    assert!(most <= REMOVED_GAIN + 1.0, "{most} codes of sixteen bits from what was taken out");
    assert!(
        c.codes(&f[0], &[], &none, Show::Removed)[0].iter().all(|v| f64::from(*v) == grey[0]),
        "nothing taken: grey"
    );
}

/// R'G'B' with alpha: cleaned as brightness and colours, its alpha as it was.
#[test]
fn rgb_is_cleaned_too_and_keeps_its_alpha() {
    let Some(mut c) = ctx() else { return };
    let light = draw(Scene::Still, 0, W, H);
    let noisy = shot(&light, &MID, 11);
    let [clean, seen] = [&light, &noisy].map(|p| {
        let sample = |i: usize| {
            let v = |k: usize| (Curve::Rec709.code(p[k].d[i]).clamp(0.0, 1.0) * 65535.0).round() as u16;
            [v(0), v(1), v(2), (i * 37 % 65536) as u16]
        };
        (0..W * H).flat_map(sample).flat_map(u16::to_le_bytes).collect::<Vec<u8>>()
    });
    let raw = RawColor { space: 0, range: 2, primaries: 1, trc: 1, chroma_location: 0 };
    let plane = Bytes { data: seen.clone(), width: W as u32, height: H as u32, row_bytes: W * 8 };
    let colour = ColorInfo::from_raw(raw, true, false, 1080);
    let f = VideoFrame::from_planes(W as u32, H as u32, layout_of(Pixel::RGBA64LE).unwrap(), vec![plane], colour);
    let mut up = c.up.upload(&c.gpu, &f).unwrap();
    let now = c.codes(&up, &[], &usual(), Show::Picture).swap_remove(0);
    let at = |d: &[u8], i: usize| f64::from(u16::from_le_bytes([d[2 * i], d[2 * i + 1]]));
    let (mut before, mut after) = ([0.0; 3], [0.0; 3]);
    for i in 0..now.len() {
        if i % 4 == 3 {
            assert_eq!(f64::from(now[i]), at(&seen, i), "alpha");
        } else {
            before[i % 4] += (at(&seen, i) - at(&clean, i)).powi(2);
            after[i % 4] += (f64::from(now[i]) - at(&clean, i)).powi(2);
        }
    }
    for k in 0..3 {
        assert!(
            after[k] < 0.45 * before[k],
            "colour {k}: the noise's energy went to {:.2} of it",
            after[k] / before[k]
        );
    }
    // Colours multiplied by their alpha hold no more than it: nothing shines where nothing is.
    up.alpha = splice_media::AlphaMode::Premultiplied;
    let within = c.codes(&up, &[], &usual(), Show::Picture).swap_remove(0);
    assert!(within.as_chunks::<4>().0.iter().all(|p| p[3] == 65535 || p[..3].iter().all(|v| *v <= p[3])));
    let removed = c.codes(&up, &[], &usual(), Show::Removed).swap_remove(0);
    assert!(removed.as_chunks::<4>().0.iter().all(|p| p[3] == 65535), "what is taken out is seen everywhere");
}

/// A proxy's larger pixels hold less noise.
#[test]
fn a_smaller_picture_has_less_noise() {
    let of = |times| usual().on_smaller(times).luma.level;
    assert_eq!([of(1.0), of(0.5), of(1.2), of(f64::NAN)], [usual().luma.level; 4]);
    assert!(of(2.0) < 0.6 * of(1.0) && of(4.0) < 0.7 * of(2.0) && of(4.0) > 0.0);
    assert_eq!(of(1e9), of(16.0));
}

/// A clip says itself how noisy it is; a drawing without noise has none.
#[test]
fn the_noise_is_measured_from_the_clip() {
    // (In log the colours' noise is far from even: it is not the least of it that is asked for.)
    for camera in [LOW, MID, HIGH, Camera { name: "log", curve: Curve::Log, ..MID }] {
        for scene in [Scene::Still, Scene::Ball, Scene::Pan(3.4, 0.6)] {
            if camera.curve == Curve::Log && scene != Scene::Ball {
                continue;
            }
            let (clean, noisy) = film(scene, &camera, 640, 360, 4, 12);
            let mut m = Measure::default();
            for i in [0, 2] {
                m.add(&decoded(&noisy[i], 10), Some(&decoded(&noisy[i + 1], 10)));
            }
            let found = m.done().expect("there is noise");
            // The noise as it is: of its finest octave, where the usual curve is 1.
            let truth = |k: usize| {
                let e = noisy[0][k].with(&clean[0][k], |a, b| a - b);
                let soft = Plane::new(e.w, e.h, |x, y| {
                    let k = [0.0625, 0.25, 0.375, 0.25, 0.0625];
                    let row = |y: isize| (0..5).map(|i| k[i] * e.at(x as isize + i as isize - 2, y)).sum::<f32>();
                    (0..5).map(|i| k[i] * row(y as isize + i as isize - 2)).sum()
                });
                let s = e.w / clean[0][0].w * 2 + if k == 0 { 0 } else { 2 };
                let s = if k == 0 { 1 } else { s.max(2) };
                let mut sum = 0.0;
                for i in 0..e.d.len() {
                    let y = clean[0][0].d[(i / e.w * s) * clean[0][0].w + i % e.w * s];
                    let usual = 0.78 + 0.6 * (-f64::from(y.max(0.0)) / 0.3).exp();
                    sum += (f64::from(e.d[i] - soft.d[i]) / usual).powi(2);
                }
                (sum / e.d.len() as f64).sqrt()
            };
            let (luma, colour) = (found.noise.luma.level / truth(0), found.noise.colour.level / truth(1));
            println!("{} {scene:?}: {luma:.2} and {colour:.2} of the truth, sure: {}", camera.name, found.sure);
            assert!((0.8..1.3).contains(&luma) && (0.75..1.35).contains(&colour), "{luma:.2}, {colour:.2}");
            assert!((0.35..0.6).contains(&found.noise.luma.grain), "{:?}", found.noise.luma);
        }
    }
    let flat = [Plane::new(640, 360, |_, _| 0.5), Plane::new(320, 180, |_, _| 0.1), Plane::new(320, 180, |_, _| 0.1)];
    let mut m = Measure::default();
    m.add(&decoded(&flat, 8), Some(&decoded(&flat, 8)));
    assert_eq!(m.done(), None);
}

/// A frame the file holds twice brings nothing new: beside copies of itself a frame is cleaned as much as
/// alone, not left with more of its noise because it is taken for averaged.
#[test]
fn a_repeated_frame_is_no_new_noise() {
    let Some(mut c) = ctx() else { return };
    let (clean, noisy) = film(Scene::Still, &MID, W, H, 1, 14);
    let f = c.frames(&noisy);
    let alone = c.run(&f[0], &[], &usual());
    let beside = c.run(&f[0], &[&f[0], &f[0], &f[0], &f[0]], &usual());
    for (plane, name) in [(0, "brightness"), (1, "blue"), (2, "red")] {
        let [a, b] = [&alone, &beside].map(|p| off(&clean[0], p, plane));
        println!("{name}: {a:.2} dB alone, {b:.2} beside copies");
        assert!(b > a - 0.3, "{name}: {a:.2} dB alone, {b:.2} beside copies of itself");
    }
}
