//! Pipelines made before they are needed: the right ones, and none of them another picture.

use std::time::{Duration, Instant};

use super::variants::{colours, frames, held, map, mapped, settings, window};
use super::*;
use crate::finish::{Blur, Grain, Sharpen};
use crate::fx::{AdjustWindow, LayerFx};
use crate::looks::{Glow, Lens, LumaKey, Vignette};

const W: u32 = 64;
const H: u32 = 36;

struct Alone(Gpu, #[allow(dead_code)] std::sync::MutexGuard<'static, ()>);

impl std::ops::Deref for Alone {
    type Target = Gpu;
    fn deref(&self) -> &Gpu {
        &self.0
    }
}

fn gpu() -> Option<Alone> {
    let one = crate::gpu::one_device();
    let software = std::env::var("SPLICE_TEST_GPU").map(|v| v != "hardware").unwrap_or(true);
    match Gpu::new(&crate::GpuOptions { software, ..Default::default() }) {
        Ok(gpu) => Some(Alone(gpu, one)),
        Err(_) if std::env::var_os("SPLICE_ALLOW_NO_GPU").is_some() => None,
        Err(e) => panic!("{e} (set SPLICE_ALLOW_NO_GPU=1 to skip GPU tests)"),
    }
}

fn compositor(gpu: &Gpu, settings: ComposeSettings) -> Compositor {
    let mut c = Compositor::new(gpu);
    c.settings = settings;
    c
}

fn pixels(gpu: &Gpu, t: &wgpu::Texture) -> Vec<u32> {
    crate::read_texture(gpu, t).unwrap().2.iter().map(|v| v.to_bits()).collect()
}

fn finishes() -> Vec<Option<Finish>> {
    let blur = Some(Blur { across: 0.1, up: 0.05 });
    let grain = Some(Grain { amount: 0.1, size: 0.05, colour: true, seed: [1, 2] });
    let sharpen = Some(Sharpen { amount: 1.0, radius: 0.05, threshold: 0.0 });
    let glow = Some(Glow { amount: 0.5, size: 0.1, threshold: 0.5 });
    let vignette = Some(Vignette { amount: -0.5, size: 0.7, softness: 0.4, roundness: 0.2 });
    vec![
        None,
        Some(Finish { blur, ..Default::default() }),
        Some(Finish { grain, ..Default::default() }),
        Some(Finish { sharpen, grain, ..Default::default() }),
        Some(Finish { sharpen, blur, ..Default::default() }),
        Some(Finish { mosaic: 0.2, vignette, ..Default::default() }),
        Some(Finish { blur, glow, grain, vignette, ..Default::default() }),
        Some(Finish { sharpen, glow, ..Default::default() }),
    ]
}

fn whole() -> AdjustWindow {
    AdjustWindow { crop: None, masks: vec![window()], to_frame: Affine::IDENTITY, frame: (W, H) }
}

fn wait(gpu: &Gpu) {
    let started = Instant::now();
    while gpu.pipelines().1 > 0 {
        assert!(started.elapsed() < Duration::from_secs(120), "pipelines are not made");
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// What a layer and an adjustment ask for ahead is what drawing them needs, whatever they have.
/// (Nothing is made here: a picture that does not wait lists what it lacks.)
#[test]
fn what_is_made_ahead_is_what_is_drawn_with() {
    let Some(gpu) = gpu() else { return };
    gpu.pipelines.hold(true);
    let frames = frames(&gpu);
    let target = Compositor::target(&gpu, W, H).unwrap();
    let mut more = 0;
    for s in settings() {
        for (frame, scale) in [(&frames[0], 2.0), (&frames[1], 1.0), (&frames[0], 0.3), (&frames[2], 0.05)] {
            for (what, colour) in colours() {
                for (n, finish) in finishes().into_iter().enumerate() {
                    let mut l = Layer::new(frame, Affine::scale(scale, scale));
                    l.colour = colour.clone();
                    l.finish = finish.clone();
                    l.fx = Some(LayerFx { masks: vec![window()], ..Default::default() });
                    // Every other one with a shadow, at full opacity or less, and shaped.
                    if n % 2 == 1 {
                        let blur = if n % 4 == 1 { 0.5 } else { 8.0 };
                        l.shadow = Some(Shadow { offset: [3.0, 2.0], blur, opacity: 0.5, colour: [0.1, 0.2, 0.3] });
                        l.opacity = if n % 4 == 1 { 0.5 } else { 1.0 };
                        l.dip = Some(([1.0; 3], 0.4));
                        let fx = l.fx.as_mut().unwrap();
                        fx.lens = Some(Lens { amount: 0.4 });
                        fx.luma = Some(LumaKey { low: 0.1, high: 1.0, softness: 0.1, invert: false });
                    }
                    if n % 3 == 0 {
                        l.colour = l.colour.map(mapped);
                        l.fx = Some(LayerFx { masks: vec![map()], stabilised: held().stabilised, ..l.fx.unwrap() });
                    }
                    let mut c = compositor(&gpu, s);
                    c.set_waits(false);
                    let mut ahead = Ahead::default();
                    c.ahead(&gpu, &l, &mut ahead).unwrap();
                    let own = finish.clone().unwrap_or_default();
                    c.ahead_adjust(colour.as_ref(), true, Some(&own), H, &mut ahead);
                    c.compose(&gpu, &target, &[l]).unwrap();
                    c.adjust_finished(&gpu, &target, colour.as_ref(), 1.0, &whole(), &own).unwrap();
                    let mut needed = Ahead::default();
                    std::mem::take(&mut c.finisher.held.missing).into_iter().for_each(|w| needed.add(w));
                    assert!(needed.len() > 1);
                    for w in &needed.list {
                        assert!(ahead.seen.contains(w), "{what}, {finish:?}, at {scale}: {w:?}");
                    }
                    more += ahead.len() - needed.len();
                }
            }
        }
    }
    // (A blur of less than a pixel leaves out a pass or two.)
    assert!(more < 400, "{more} pipelines that nothing needed");
    gpu.pipelines.hold(false);
}

/// A shader without the parts its layer has no use for draws the same bits as the whole one.
#[test]
fn a_shorter_shader_draws_the_same() {
    let Some(gpu) = gpu() else { return };
    let frames = frames(&gpu);
    // (Colours of its own at every pixel.)
    let picture = Compositor::target(&gpu, W, H).unwrap();
    let mut c = compositor(&gpu, settings()[0]);
    let grain = Some(Grain { amount: 0.3, size: 0.05, colour: true, seed: [3, 4] });
    let base = Layer {
        finish: Some(Finish { grain, ..Default::default() }),
        ..Layer::new(&frames[0], Affine::scale(W as f64 / 16.0, H as f64 / 16.0))
    };
    c.compose(&gpu, &picture, &[base]).unwrap();
    let mut compared = 0;
    for (what, colour) in colours() {
        let Some(colour) = colour else { continue };
        let drawn = |longer: bool| {
            let mut c = compositor(&gpu, settings()[0]);
            let key = c.adjust_key(&colour, true);
            if longer {
                let long = AdjustKey { graded: true, next: true, more: true, ..key };
                assert!(long == key || long.source().len() > key.source().len());
                let made = gpu.pipelines.make(&Want::Adjust(long)).unwrap();
                c.finisher.held.map.insert(Want::Adjust(key), made);
            }
            let target = Compositor::target(&gpu, W, H).unwrap();
            let mut e = gpu.device.create_command_encoder(&Default::default());
            e.copy_texture_to_texture(picture.as_image_copy(), target.as_image_copy(), target.size());
            gpu.submit([e.finish()]);
            c.adjust_in(&gpu, &target, &colour, 1.0, Some(&whole())).unwrap();
            pixels(&gpu, &target)
        };
        let short = drawn(false);
        assert!(short != pixels(&gpu, &picture), "{what} does nothing");
        assert!(short == drawn(true), "{what}: another picture");
        compared += 1;
    }
    assert_eq!(compared, 5);
}

/// A picture whose pipelines are not there is unfinished, says when it can go on, and is whole
/// then; one that waits is whole at once. Both are the same picture.
#[test]
fn a_picture_that_does_not_wait_is_unfinished_until_it_can_be_drawn() {
    let Some(gpu) = gpu() else { return };
    let frames = frames(&gpu);
    let colour = colours().remove(3).1;
    let finish = Some(Finish { blur: Some(Blur { across: 0.1, up: 0.1 }), ..Default::default() });
    let layer = || Layer { colour: colour.clone(), finish: finish.clone(), ..Layer::new(&frames[0], Affine::IDENTITY) };
    let one = Compositor::target(&gpu, W, H).unwrap();
    let mut c = compositor(&gpu, settings()[0]);
    c.set_waits(false);
    gpu.slow_pipelines(Duration::from_millis(300));
    let started = Instant::now();
    c.compose(&gpu, &one, &[layer()]).unwrap();
    assert!(c.unfinished() && !c.can_go_on(&gpu));
    assert!(started.elapsed() < Duration::from_millis(250), "it waited: {:?}", started.elapsed());
    // Asked for all at once, not one after the other.
    assert!(gpu.pipelines().1 > 4, "{:?}", gpu.pipelines());
    wait(&gpu);
    assert!(c.can_go_on(&gpu));
    c.start_over();
    c.compose(&gpu, &one, &[layer()]).unwrap();
    assert!(!c.unfinished());

    let mut c = compositor(&gpu, settings()[0]);
    let waited = Compositor::target(&gpu, W, H).unwrap();
    c.compose(&gpu, &waited, &[layer()]).unwrap();
    assert!(!c.unfinished());
    assert!(pixels(&gpu, &one) == pixels(&gpu, &waited));
}

/// What a picture waits for is made before what is only made ahead, and what was to be made ahead
/// is forgotten when it is no longer wanted.
#[test]
fn what_is_needed_now_goes_first() {
    let Some(gpu) = gpu() else { return };
    let frames = frames(&gpu);
    let mut c = compositor(&gpu, settings()[0]);
    c.set_waits(false);
    let mut ahead = Ahead::default();
    for mode in BlendMode::ALL {
        c.ahead(&gpu, &Layer { mode, ..Layer::new(&frames[1], Affine::IDENTITY) }, &mut ahead).unwrap();
    }
    let many = ahead.len();
    assert!(many > 8, "{many}");
    gpu.slow_pipelines(Duration::from_millis(150));
    gpu.prepare(ahead, false);
    let target = Compositor::target(&gpu, W, H).unwrap();
    let started = Instant::now();
    while {
        c.start_over();
        c.compose(&gpu, &target, &[Layer::new(&frames[0], Affine::IDENTITY)]).unwrap();
        c.unfinished()
    } {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(started.elapsed() < Duration::from_millis(150 * many as u64 / 2), "{:?}", started.elapsed());
    assert!(gpu.pipelines().1 > 0, "all of it was made first");
    gpu.prepare_none();
    assert!(gpu.pipelines().1 <= 1, "{:?}", gpu.pipelines());
    wait(&gpu);
    assert!(gpu.pipelines().0 < many);
}

/// A device goes when nothing is made with it any more, and what was only asked for is not made first.
#[test]
fn a_gpu_waits_for_its_threads_when_it_goes() {
    let Some(gpu) = gpu() else { return };
    let frames = frames(&gpu);
    let c = compositor(&gpu, settings()[0]);
    let mut ahead = Ahead::default();
    for mode in BlendMode::ALL {
        c.ahead(&gpu, &Layer { mode, ..Layer::new(&frames[0], Affine::IDENTITY) }, &mut ahead).unwrap();
    }
    assert!(ahead.len() > 8, "{}", ahead.len());
    gpu.slow_pipelines(Duration::from_millis(400));
    gpu.prepare(ahead, false);
    while !gpu.pipelines.is_making() {
        std::thread::sleep(Duration::from_millis(1));
    }
    // (It does not wait for ever.)
    assert!(!gpu.pipelines.leave(Duration::from_millis(20)), "nothing was being made");
    let (threads, one) = (gpu.pipelines.threads(), gpu.1);
    let started = Instant::now();
    drop(gpu.0);
    assert_eq!(threads.strong_count(), 0, "a thread goes on");
    assert!(started.elapsed() < Duration::from_millis(2400), "it made all of them: {:?}", started.elapsed());
    drop(one);
}

/// What could not be made is an error for a while, not at once tried again at every frame, and is
/// tried again after it. Whoever waits tries again itself, and what was only made ahead is tried
/// by the first who needs it.
#[test]
fn what_could_not_be_made_is_tried_again() {
    let Some(gpu) = gpu() else { return };
    let frames = frames(&gpu);
    let layer = || Layer::new(&frames[0], Affine::IDENTITY);
    let target = Compositor::target(&gpu, W, H).unwrap();
    let mut monitor = compositor(&gpu, settings()[0]);
    monitor.set_waits(false);
    // Draws until it is whole or an error: whether it is whole.
    let mut draws = || loop {
        monitor.start_over();
        if let Err(e) = monitor.compose(&gpu, &target, &[layer()]) {
            assert!(e.to_string().contains("refused"), "{e}");
            return false;
        }
        if !monitor.unfinished() {
            return true;
        }
        let started = Instant::now();
        while !monitor.can_go_on(&gpu) {
            assert!(started.elapsed() < Duration::from_secs(60), "it waits for ever");
            std::thread::sleep(Duration::from_millis(2));
        }
    };
    gpu.refuse_pipelines(2);
    assert!(!draws());
    for _ in 0..20 {
        assert!(!draws(), "tried again at once");
    }
    // (It would have been the second refusal.)
    let mut export = compositor(&gpu, settings()[0]);
    let whole = Compositor::target(&gpu, W, H).unwrap();
    assert!(export.compose(&gpu, &whole, &[layer()]).is_err());
    export.compose(&gpu, &whole, &[layer()]).expect("an export tries again");
    assert!(draws(), "and the monitor has it");

    gpu.slow_pipelines(Duration::ZERO);
    monitor = compositor(&gpu, settings()[0]);
    monitor.set_waits(false);
    let mut draws = || {
        monitor.start_over();
        let drawn = monitor.compose(&gpu, &target, &[layer()]);
        wait(&gpu);
        drawn.map(|_| !monitor.unfinished())
    };
    gpu.refuse_pipelines(1);
    assert!(!draws().unwrap());
    assert!(draws().is_err());
    std::thread::sleep(crate::pipelines::PAUSE);
    assert!(!draws().expect("asked for again"));
    assert!(draws().unwrap());

    // Made ahead, and refused: whoever needs it does not hear of that.
    gpu.slow_pipelines(Duration::ZERO);
    let mut c = compositor(&gpu, settings()[0]);
    c.set_waits(false);
    let mut ahead = Ahead::default();
    c.ahead(&gpu, &layer(), &mut ahead).unwrap();
    gpu.refuse_pipelines(1);
    gpu.prepare(ahead.clone(), false);
    wait(&gpu);
    assert_eq!(gpu.pipelines().0, 0);
    gpu.prepare(ahead, false);
    assert_eq!(gpu.pipelines().1, 0, "made ahead again and again");
    c.compose(&gpu, &target, &[layer()]).expect("tried again");
    assert!(c.unfinished());
    wait(&gpu);
    c.start_over();
    c.compose(&gpu, &target, &[layer()]).unwrap();
    assert!(!c.unfinished());
}

/// A monitor does not wait for a pipeline that an export is making where it stands.
#[test]
fn a_monitor_does_not_wait_for_what_an_export_is_making() {
    let Some(gpu) = gpu() else { return };
    let gpu: &Gpu = &gpu;
    let frames = frames(gpu);
    let layer = || Layer::new(&frames[0], Affine::IDENTITY);
    let mut c = compositor(gpu, settings()[0]);
    c.set_waits(false);
    gpu.slow_pipelines(Duration::from_millis(1500));
    std::thread::scope(|s| {
        s.spawn(|| {
            let target = Compositor::target(gpu, W, H).unwrap();
            compositor(gpu, settings()[0]).compose(gpu, &target, &[layer()]).unwrap();
        });
        while gpu.pipelines().1 == 0 {
            std::thread::sleep(Duration::from_millis(2));
        }
        let target = Compositor::target(gpu, W, H).unwrap();
        let started = Instant::now();
        c.compose(gpu, &target, &[layer()]).unwrap();
        assert!(c.unfinished());
        assert!(started.elapsed() < Duration::from_millis(700), "it waited: {:?}", started.elapsed());
        wait(gpu);
        c.start_over();
        c.compose(gpu, &target, &[layer()]).unwrap();
        assert!(!c.unfinished());
        assert_eq!(gpu.pipelines().0, 1, "made once for both");
    });
}

/// A pass that is not one of the compositor's is described where it is used.
#[test]
fn a_pass_with_its_own_target_and_bindings_is_made_like_the_others() {
    let Some(gpu) = gpu() else { return };
    let _ = compositor(&gpu, settings()[0]);
    let entry = wgpu::BindGroupLayoutEntry {
        binding: 3,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::StorageTexture {
            access: wgpu::StorageTextureAccess::ReadOnly,
            format: wgpu::TextureFormat::R32Float,
            view_dimension: wgpu::TextureViewDimension::D2,
        },
        count: None,
    };
    let source = "@group(0) @binding(3) var t: texture_storage_2d<r32float, read>;
        @vertex fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
            return vec4<f32>(f32(i % 2u) * 4.0 - 1.0, f32(i / 2u) * 4.0 - 1.0, 0.0, 1.0);
        }
        @fragment fn fs(@builtin(position) p: vec4<f32>) -> @location(0) vec4<f32> { return textureLoad(t, vec2<i32>(p.xy)); }";
    let own = crate::pipelines::Own {
        label: "own",
        source: source.to_string().into(),
        targets: vec![(wgpu::TextureFormat::Rg8Unorm, wgpu::ColorWrites::ALL)],
        groups: vec![vec![entry]],
    };
    let mut held = crate::pipelines::Held::new();
    held.waits = false;
    let mut ahead = Ahead::default();
    ahead.add(Want::Own(Box::new(own.clone())));
    gpu.prepare(ahead, true);
    wait(&gpu);
    assert!(held.get(&gpu, Want::Own(Box::new(own))).unwrap().is_some());
}

/// A frame of any size and kind, with samples that are not all alike.
fn sized(gpu: &Gpu, format: splice_media::Pixel, w: u32, h: u32) -> GpuFrame {
    let layout = splice_media::frame::layout_of(format).unwrap();
    let planes = layout.planes.iter().map(|p| {
        let (w, h) = (w.div_ceil(1 << p.log2_w), h.div_ceil(1 << p.log2_h));
        let row_bytes = w as usize * usize::from(p.channels) * usize::from(p.bytes_per_sample);
        let wide = usize::from(p.bytes_per_sample);
        // (No sample of ten bits is past its most.)
        let at = |i: usize| if wide == 2 && i % 2 == 1 { 1 } else { (i * 7919 % 251) as u8 };
        let data = (0..row_bytes * h as usize).map(at).collect();
        splice_media::Plane { data, width: w, height: h, row_bytes }
    });
    let planes = planes.collect();
    let rgb = layout.family == splice_media::Family::Rgb;
    let raw = splice_media::color::RawColor {
        space: if rgb { 0 } else { 1 },
        range: 2,
        primaries: 1,
        trc: 1,
        chroma_location: 1,
    };
    let colour = splice_media::ColorInfo::from_raw(raw, rgb, false, 1080);
    let frame = splice_media::VideoFrame::from_planes(w, h, layout, planes, colour);
    crate::Uploader::new().upload(gpu, &frame).unwrap()
}

const KINDS: [splice_media::Pixel; 4] = [
    splice_media::Pixel::YUV420P,
    splice_media::Pixel::YUVA444P10LE,
    splice_media::Pixel::RGBA64LE,
    splice_media::Pixel::GRAY8,
];

fn noise(luma: f64, colour: f64) -> crate::Denoise {
    let of = |level| crate::Noise { level, grain: 0.45 };
    crate::Denoise { luma: of(luma), colour: of(colour), levels: [1.0; 5], amounts: [1.0; 2] }
}

/// What the noise reduction says it draws is what it draws, with any number of neighbours,
/// whatever is taken out and whatever the size; and all of it is made ahead.
#[test]
fn noise_is_reduced_with_what_was_made_ahead() {
    use crate::denoise::{self, Read, Show};
    let Some(gpu) = gpu() else { return };
    // (Pyramids of one step and of four, and of odd sizes.)
    for (w, h) in [(16, 16), (301, 203)] {
        for kind in KINDS {
            let f = sized(&gpu, kind, w, h);
            let near = [&f; denoise::MAX_NEAR];
            for (n, show) in (0..=near.len()).flat_map(|n| [(n, Show::Picture), (n, Show::Removed)]) {
                // (There may be fewer neighbours than are asked for.)
                let mut ahead = [Ahead::default(), Ahead::default()];
                denoise::ahead(&f, n, show, &mut ahead[0]).unwrap();
                denoise::ahead(&f, near.len(), show, &mut ahead[1]).unwrap();
                for (luma, colour) in [(0.02, 0.01), (0.02, 0.0), (0.0, 0.01), (0.0, 0.0)] {
                    let what = format!("{kind:?} {w}x{h}, {n} beside it, {luma} {colour}, {show:?}");
                    let mut d = crate::Denoiser::new(&gpu);
                    d.run(&gpu, &f, &near[..n], &noise(luma, colour), show).unwrap().expect("it waits");
                    let drawn = std::mem::take(&mut d.drawn);
                    let named = denoise::passes(&Read::of(&f).unwrap(), n, luma > 0.0, colour > 0.0, show);
                    assert_eq!(named.len(), named.iter().collect::<std::collections::HashSet<_>>().len());
                    for p in &named {
                        assert!(drawn.contains(p), "{what}: {p:?} is made for nothing");
                    }
                    for p in &drawn {
                        assert!(named.contains(p), "{what}: {p:?} is not named");
                        let there = ahead.iter().all(|a| a.seen.contains(&denoise::want(p.0, p.1)));
                        assert!(there, "{what}: {p:?} is not made ahead");
                    }
                }
            }
        }
    }
}

/// One that does not wait makes no picture and keeps none while a shader is missing, asks for all
/// of them at once, and makes the same picture then as one that waits.
#[test]
fn noise_is_not_reduced_by_halves() {
    use crate::denoise::Show;
    let Some(gpu) = gpu() else { return };
    let f = sized(&gpu, KINDS[0], 96, 64);
    let near = [&f, &f];
    let d = noise(0.02, 0.01);
    let codes = |f: &GpuFrame| crate::denoise::read_planes(&gpu, f).unwrap();
    gpu.slow_pipelines(Duration::from_millis(100));
    let mut monitor = crate::Denoiser::new(&gpu);
    monitor.set_waits(false);
    let started = Instant::now();
    assert!(monitor.run(&gpu, &f, &near, &d, Show::Picture).unwrap().is_none());
    assert!(started.elapsed() < Duration::from_millis(90), "it waited: {:?}", started.elapsed());
    assert!(monitor.unfinished() && !monitor.can_go_on(&gpu) && monitor.held() == 0);
    let asked = gpu.pipelines().1;
    assert!(asked > 25, "{asked} asked for");
    // One that waits: a picture at once, and nothing twice.
    let mut export = crate::Denoiser::new(&gpu);
    let whole = codes(&export.run(&gpu, &f, &near, &d, Show::Picture).unwrap().expect("it waits"));
    assert!(!export.unfinished());
    wait(&gpu);
    assert_eq!(gpu.pipelines().0, asked);
    assert!(monitor.can_go_on(&gpu));
    monitor.start_over();
    let made = monitor.run(&gpu, &f, &near, &d, Show::Picture).unwrap().expect("all is there");
    assert!(!monitor.unfinished() && codes(&made) == whole);
    // Without neighbours nothing else is needed.
    assert!(monitor.run(&gpu, &f, &[], &d, Show::Picture).unwrap().is_some());
}

/// The tiny picture that stands for a cleaned one is drawn with the same shaders as that.
#[test]
fn what_stands_for_a_cleaned_picture_is_drawn_like_it() {
    use crate::denoise::{Show, stand_in};
    let Some(gpu) = gpu() else { return };
    for kind in KINDS {
        let mut was = sized(&gpu, kind, 90, 50);
        (was.full, was.alpha) = ((180, 100), if was.layout.has_alpha { AlphaMode::Premultiplied } else { was.alpha });
        was.color.transfer = splice_media::Transfer::Hlg;
        for show in [Show::Picture, Show::Removed] {
            let made = crate::Denoiser::new(&gpu).run(&gpu, &was, &[], &noise(0.02, 0.01), show).unwrap().unwrap();
            let like = stand_in(&gpu, &was, show).unwrap();
            let said = |f: &GpuFrame| (f.width, f.height, f.full, f.alpha, f.color, f.layout.clone(), f.pack.clone());
            assert_eq!(said(&made), said(&like), "{kind:?}, {show:?}");
            assert_eq!(like.textures()[0].width(), 16);
            for (what, colour) in colours() {
                for finish in finishes() {
                    let asks = |f: &GpuFrame| {
                        let mut l = Layer::new(f, Affine::scale(0.4, 0.4));
                        (l.colour, l.finish) = (colour.clone(), finish.clone());
                        let mut ahead = Ahead::default();
                        compositor(&gpu, settings()[0]).ahead(&gpu, &l, &mut ahead).unwrap();
                        ahead.list
                    };
                    assert_eq!(asks(&made), asks(&like), "{kind:?}, {show:?}, {what}, {finish:?}");
                }
            }
        }
    }
}
