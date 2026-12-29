//! Every shader that hiding, blurs, sharpening and grain can need, made at once: what a driver's
//! compiler refuses is found here, with its reason, and not by whichever picture comes first.
//!
//! Lavapipe takes nearly everything; Direct3D's compiler does not, and it needs far longer. How long
//! each one took is written to the log. The keys are the real ones: layers go through
//! [`ShaderKey::of`], as when they are drawn.

use std::collections::HashSet;
use std::io::Write as _;
use std::sync::Arc;
use std::time::{Duration, Instant};

use splice_media::camera::{CameraCurve, Levels};
use splice_media::color::RawColor;
use splice_media::{ColorInfo, Pixel, Plane, VideoFrame, frame::layout_of};

use super::*;
use crate::finish::{Blur, Grain};
use crate::fx::{LayerFx, Mask, MaskShape};
use crate::secondary::{Correction, Secondaries, Secondary};
use crate::{ToneMap, Uploader};

type Variant = Want;

fn mattes(v: &Variant) -> bool {
    match v {
        Want::Layer(k) => k.mattes,
        Want::Adjust(k) => k.mattes,
        _ => false,
    }
}

/// A mask made from the picture.
pub(super) fn map() -> Mask {
    let half = crate::maps::Coverage::new(2, 1, &[0.0, 1.0]).unwrap();
    Mask { shape: MaskShape::Map(Some(Arc::new(half))), ..window() }
}

/// `colour` with a map for every window.
pub(super) fn mapped(mut colour: LayerColour) -> LayerColour {
    if let Some(s) = &mut colour.secondaries {
        let mut own = (**s).clone();
        own.list.iter_mut().filter(|s| s.window.is_some()).for_each(|s| s.window = Some(map()));
        *s = own.into();
    }
    colour
}

/// A stabilised picture.
pub(super) fn held() -> LayerFx {
    LayerFx { stabilised: Some(crate::fx::Stabilised { inner: Affine::scale(0.9, 0.9) }), ..Default::default() }
}

/// The settings a composite can have: SDR both ways of blending and of reading, PQ and HLG.
pub(super) fn settings() -> Vec<ComposeSettings> {
    let mut all = Vec::new();
    for target_primaries in [Primaries::Bt709, Primaries::Bt2020] {
        let tone_map = Some(ToneMap::default());
        let base = ComposeSettings { target_primaries, tone_map, ..Default::default() };
        for blend_space in [BlendSpace::Signal, BlendSpace::Linear] {
            for linearize in [Linearize::Scene, Linearize::Display] {
                all.push(ComposeSettings { blend_space, linearize, ..base });
            }
        }
        for signal in [SignalCurve::Pq, SignalCurve::Hlg] {
            all.push(ComposeSettings { signal, blend_space: BlendSpace::Signal, ..base });
        }
    }
    all
}

/// Small pictures of the kinds a layer is read as: Y'CbCr, R'G'B' with alpha, grey.
pub(super) fn frames(gpu: &Gpu) -> Vec<GpuFrame> {
    let kinds = [(Pixel::YUV420P, 1), (Pixel::RGBA64LE, 8), (Pixel::GRAY8, 1)];
    let mut frames = Vec::new();
    for (i, (format, bytes)) in kinds.into_iter().enumerate() {
        let layout = layout_of(format).unwrap();
        let raw = RawColor { space: if i == 1 { 0 } else { 1 }, range: 2, primaries: 1, trc: 1, chroma_location: 1 };
        let planes = layout.planes.iter().map(|p| {
            let (w, h) = (16u32 >> p.log2_w, 16u32 >> p.log2_h);
            let row_bytes = w as usize * bytes;
            Plane { data: vec![99; row_bytes * h as usize], width: w, height: h, row_bytes }
        });
        let planes = planes.collect();
        let colour = ColorInfo::from_raw(raw, i == 1, false, 1080);
        let frame = VideoFrame::from_planes(16, 16, layout, planes, colour);
        frames.push(Uploader::new().upload(gpu, &frame).unwrap());
    }
    frames
}

pub(super) fn window() -> Mask {
    Mask {
        shape: MaskShape::Ellipse,
        x: 0.5,
        y: 0.5,
        w: 0.4,
        h: 0.5,
        angle: 0.3,
        feather: 0.1,
        expansion: 0.0,
        opacity: 1.0,
        invert: false,
    }
}

/// A grade, corrections, both or none, as `(name, colour)`; all the corrections hide something.
pub(super) fn colours() -> Vec<(&'static str, Option<LayerColour>)> {
    let grade = Arc::new(crate::ColourChain {
        hdr: Some(crate::HdrPrimaries { gains: [1.1, 1.0, 0.9], ..crate::HdrPrimaries::NEUTRAL }),
        clamp: true,
        ..Default::default()
    });
    let dark =
        crate::GradeTables { matrix: Some([[0.5, 0.0, 0.0], [0.0, 0.5, 0.0], [0.0, 0.0, 0.5]]), ..Default::default() };
    let moving = Arc::new(crate::ColourChain { next: Some(dark), ..(*grade).clone() });
    let one = Secondary {
        qualifier: None,
        window: Some(window()),
        invert: false,
        correction: Correction { gains: [1.2; 3], ..Correction::NEUTRAL },
        mosaic: 0.1,
        blur: 0.05,
    };
    let secondaries = Some(Arc::new(Secondaries { list: vec![one], ..Default::default() }));
    let of = |chain: &Arc<crate::ColourChain>, secondaries: &Option<_>| {
        Some(LayerColour { chain: chain.clone(), mix: 0.0, secondaries: Option::clone(secondaries) })
    };
    let plain = Arc::default();
    let tone = Some(crate::Tone { shadows: 0.5, highlights: -0.3, vibrance: 0.7, ..crate::Tone::NEUTRAL });
    let flat = |v: f32| vec![v; crate::colour::TABLE];
    let curves = crate::HueCurves {
        turn: flat(30.0),
        brightness: flat(0.8),
        by_brightness: flat(1.5),
        by_saturation: flat(0.9),
    };
    let full = Arc::new(crate::ColourChain {
        hdr: Some(crate::HdrPrimaries { tone, ..crate::HdrPrimaries::NEUTRAL }),
        grade: crate::GradeTables { tone, hue_curves: Some(curves), ..Default::default() },
        ..(*moving).clone()
    });
    vec![
        ("plain", None),
        ("graded", of(&grade, &None)),
        ("corrected", of(&plain, &secondaries)),
        ("graded, corrected", of(&grade, &secondaries)),
        ("moving, corrected", of(&moving, &secondaries).map(|c| LayerColour { mix: 0.5, ..c })),
        ("full, corrected", of(&full, &secondaries).map(|c| LayerColour { mix: 0.5, ..c })),
    ]
}

/// Every variant with a name, each source text once.
fn variants(gpu: &Gpu) -> Vec<(String, Variant)> {
    let mut all: Vec<(String, Variant)> = Vec::new();
    let mut comp = Compositor::new(gpu);
    let frames = frames(gpu);
    let grain = Grain { amount: 0.1, size: 0.01, colour: true, seed: [1, 2] };
    let finish = |grain| Finish { blur: Some(Blur { across: 0.1, up: 0.1 }), grain, ..Default::default() };
    for s in settings() {
        let code = Code::of(&s);
        let of = format!("{:?} {:?} {:?} {:?}", s.signal, s.blend_space, s.linearize, s.target_primaries);
        for take in [Take::Plain, Take::Light, Take::Taken, Take::Luma, Take::Bright] {
            all.push((format!("sum {take:?}, {of}"), Variant::Pass(Pass::Sum(take), code)));
        }
        for take in [Take::Plain, Take::Light] {
            all.push((format!("cells {take:?}, {of}"), Variant::Pass(Pass::Cells(take), code)));
        }
        for (cells, matte) in [(false, false), (false, true), (true, false), (true, true)] {
            all.push((format!("mix {cells} {matte}, {of}"), Variant::Pass(Pass::Mix { cells, matte }, code)));
        }
        let shades = [false, true].map(|own| Pass::Shade { own });
        for pass in [Pass::Weigh, Pass::Join, Pass::Sharpen, Pass::Glow].into_iter().chain(shades) {
            all.push((format!("{pass:?}, {of}"), Variant::Pass(pass, code)));
        }
        all.push((format!("adjust finished, {of}"), Variant::AdjustFinished(code)));

        // What is drawn from the passes.
        let texture = comp.finisher.take(gpu, 16, 16).unwrap();
        let bind = comp.finisher.bind_drawn(gpu, &texture);
        let mut finished = Finished { texture, bind, grid: Grid { w: 16, h: 16, to: Affine::IDENTITY, exact: true } };
        for (exact, grained) in [(true, false), (true, true), (false, false), (false, true)] {
            finished.grid.exact = exact;
            for (what, masks, matte_view, mode, blend) in [
                ("over", 0, false, BlendMode::Normal, Blend::Over),
                ("replacing", 0, false, BlendMode::Normal, Blend::Replace),
                ("masked", 1, false, BlendMode::Normal, Blend::Over),
                ("multiplied", 1, false, BlendMode::Multiply, Blend::Over),
                ("as its matte", 1, true, BlendMode::Normal, Blend::Over),
            ] {
                let mut l = Layer { mode, blend, ..Layer::new(&frames[0], Affine::IDENTITY) };
                l.finish = Some(finish(grained.then_some(grain)));
                l.fx = Some(LayerFx { masks: vec![window(); masks], matte_view, ..Default::default() });
                let key = ShaderKey::of(&l, Stage::Finished(&finished), &s).unwrap();
                all.push((format!("finished {what} {exact} {grained}, {of}"), Variant::Layer(Box::new(key))));
                // Its masks through a lens correction, a vignette, a dip to a colour.
                if let Some(fx) = &mut l.fx {
                    fx.lens = Some(crate::looks::Lens { amount: 0.5 });
                }
                l.dip = Some(([0.2, 0.4, 0.6], 0.5));
                let vignette = crate::looks::Vignette { amount: -0.5, size: 0.7, softness: 0.4, roundness: 0.2 };
                l.finish = l.finish.take().map(|f| Finish { vignette: Some(vignette), ..f });
                let key = ShaderKey::of(&l, Stage::Finished(&finished), &s).unwrap();
                all.push((format!("shaped {what} {exact} {grained}, {of}"), Variant::Layer(Box::new(key))));
            }
        }

        // (The target's primaries are numbers to all the rest.)
        if s.target_primaries != Primaries::Bt709 {
            continue;
        }
        // Layers with grain, or whose selections are drawn, from every kind of source.
        for (frame, transfer) in [
            (0, Transfer::Bt709),
            (1, Transfer::Bt709),
            (2, Transfer::Srgb),
            (0, Transfer::Pq),
            (0, Transfer::Hlg),
            (0, Transfer::Camera(CameraCurve::SLog3, Levels::VideoCode)),
        ] {
            let mut frame = &frames[frame];
            let mut other;
            if frame.color.transfer != transfer {
                other = self::frames(gpu).swap_remove(usize::from(transfer == Transfer::Srgb) * 2);
                other.color.transfer = transfer;
                other.color.primaries = Primaries::Bt2020;
                frame = &other;
            }
            let mut l = Layer::new(frame, Affine::IDENTITY);
            l.fx = Some(LayerFx { masks: vec![window()], matte_view: true, ..Default::default() });
            let key = ShaderKey::of(&l, Stage::Layer, &s).unwrap();
            all.push((format!("layer as its matte {transfer:?}, {of}"), Variant::Layer(Box::new(key))));
            for (what, colour) in colours() {
                let mut l = Layer::new(frame, Affine::scale(0.4, 0.4));
                l.colour = colour.clone();
                let mut stages = vec![("grained", Stage::Layer, Some(grain))];
                if colour.as_ref().is_some_and(|c| c.secondaries.is_some()) {
                    stages.push(("", Stage::Develop { whole: true }, None));
                    stages.push(("selections", Stage::Mattes, None));
                }
                for (how, stage, grain) in stages {
                    l.finish = Some(Finish { grain, ..Default::default() });
                    // (Masks go before the colour, whatever the source's curve.)
                    for masks in 0..=usize::from(
                        transfer == Transfer::Bt709 && !what.starts_with("moving") && !what.starts_with("full"),
                    ) {
                        l.fx = Some(LayerFx { masks: vec![window(); masks], ..Default::default() });
                        let key = ShaderKey::of(&l, stage, &s).unwrap();
                        let name = format!("layer {what} {how} {masks} {transfer:?}, {of}");
                        all.push((name, Variant::Layer(Box::new(key))));
                    }
                }
                // Read through a lens correction and keyed on its brightness, dipping to a colour.
                l.finish = None;
                l.dip = Some(([0.2, 0.4, 0.6], 0.5));
                let (lens, luma) = (
                    Some(crate::looks::Lens { amount: 0.5 }),
                    Some(crate::looks::LumaKey { low: 0.1, high: 0.9, softness: 0.1, invert: false }),
                );
                l.fx = Some(LayerFx { masks: vec![window()], lens, luma, ..Default::default() });
                let key = ShaderKey::of(&l, Stage::Layer, &s).unwrap();
                all.push((format!("shaped layer {what} {transfer:?}, {of}"), Variant::Layer(Box::new(key))));
                // With masks and windows from the picture, held steady.
                l.colour = l.colour.map(mapped);
                l.fx = Some(LayerFx { masks: vec![map(), window()], ..held() });
                let mut stages = vec![Stage::Layer];
                if colour.as_ref().is_some_and(|c| c.secondaries.is_some()) {
                    stages.push(Stage::Mattes);
                }
                for stage in stages {
                    let key = ShaderKey::of(&l, stage, &s).unwrap();
                    all.push((
                        format!("mapped layer {what} {transfer:?}, {of}"),
                        Variant::Layer(Box::new(key.clone())),
                    ));
                    // (What the hidden selections are read from is never drawn itself.)
                    if matches!(stage, Stage::Layer) {
                        let key = key.finished(false, &s);
                        all.push((format!("mapped layer {what} finished, {of}"), Variant::Layer(Box::new(key))));
                    }
                }
            }
        }
        for n in 0..24 {
            let (windowed, graded, kind) = (n % 2 == 0, n / 2 % 4 > 0, n / 8);
            let (next, more) = (n / 2 % 4 > 1, n / 2 % 4 == 3);
            let (space, display) = (s.blend_space, s.linearize == Linearize::Display);
            let key =
                AdjustKey { space, display, windowed, secondaries: kind > 0, graded, next, more, mattes: kind == 2 };
            all.push((format!("adjust {windowed} {graded} {next} {kind}, {of}"), Variant::Adjust(key)));
        }
    }
    for f in &frames {
        all.extend(crate::denoise::wants(f).into_iter().map(|(name, w)| (format!("denoise {name}"), w)));
    }
    let mut seen = HashSet::new();
    all.retain(|(_, v)| seen.insert(v.source()));
    all
}

/// The lines of a shader that write to an element chosen while it runs. Direct3D's compiler refuses
/// them in a loop it cannot unroll (X3500, X3511), and nothing on Linux says so.
fn chosen_stores(source: &str) -> Vec<&str> {
    let chosen = |line: &&str| {
        let Some((to, _)) = line.split_once("] = ").or_else(|| line.split_once("] += ")) else { return false };
        // (`let x = a[i] = …` is not WGSL: what stands before is what is written to.)
        let last = to.rsplit_once('[').map_or("", |(_, i)| i);
        !last.is_empty() && last.parse::<u32>().is_err()
    };
    source.lines().filter(|l| !l.trim_start().starts_with("//")).filter(chosen).collect()
}

#[test]
fn a_store_to_a_chosen_element_is_seen() {
    let bad = ["at[up] = i;", "    if (a) { v[i - 1] = max(v[i - 1], m); }", "w[2][i] += 1.0;"];
    let good = ["// at[up] = i;", "at[1] = i;", "let x = v[i];", "if (v[i] == 0.0) { y = 2; }", "x = w[i / 4][i % 4];"];
    assert_eq!(chosen_stores(&bad.join("\n")), bad);
    assert!(chosen_stores(&good.join("\n")).is_empty());
}

#[test]
fn every_shader_of_the_finish_compiles() {
    let _one = crate::gpu::one_device();
    // As in a release: with wgpu's debug flag Direct3D's compiler does not optimise, and takes (and
    // refuses) other things than it does for a user.
    let mut desc = wgpu::InstanceDescriptor::new_without_display_handle().with_env();
    if std::env::var_os("WGPU_BACKEND").is_none() {
        desc.backends = wgpu::Backends::VULKAN | wgpu::Backends::DX12;
    }
    desc.flags.remove(wgpu::InstanceFlags::DEBUG);
    let software = std::env::var("SPLICE_TEST_GPU").map(|v| v != "hardware").unwrap_or(true);
    let options = crate::GpuOptions { software, ..Default::default() };
    let gpu = match Gpu::with_instance(wgpu::Instance::new(desc), &options, None) {
        Ok(gpu) => gpu,
        Err(_) if std::env::var_os("SPLICE_ALLOW_NO_GPU").is_some() => return,
        Err(e) => panic!("{e} (set SPLICE_ALLOW_NO_GPU=1 to skip GPU tests)"),
    };
    let all = variants(&gpu);
    let mut refused: Vec<String> = Vec::new();
    for (name, v) in &all {
        let source = v.source();
        refused.extend(chosen_stores(&source).iter().map(|l| format!("{name}: writes to a chosen element: {l}")));
    }

    // An ordinary correction has none of what hiding needs in its shader.
    for (name, v) in &all {
        assert_eq!(v.source().contains("sec_hidden"), mattes(v), "{name}");
    }

    let threads = std::thread::available_parallelism().map_or(1, |n| n.get().min(4));
    let started = Instant::now();
    let one = |n: usize| {
        let mut made = Vec::new();
        for (name, v) in all.iter().skip(n).step_by(threads) {
            let started = Instant::now();
            let done = gpu.pipelines.make(v).map(|_| ());
            made.push((started.elapsed(), name.as_str(), done));
        }
        made
    };
    let mut made: Vec<(Duration, &str, Result<()>)> = std::thread::scope(|s| {
        let each: Vec<_> = (0..threads).map(|n| s.spawn(move || one(n))).collect();
        each.into_iter().flat_map(|t| t.join().expect("no panic")).collect()
    });
    made.sort_by_key(|m| std::cmp::Reverse(m.0));
    let mut log = std::io::stderr().lock();
    let _ = writeln!(
        log,
        "{} shaders on {} ({}), {threads} at a time, in {:.1} s",
        made.len(),
        gpu.summary.name,
        gpu.summary.backend,
        started.elapsed().as_secs_f64()
    );
    // The slowest, and the slowest of each kind.
    let mut kinds = HashSet::new();
    for (i, (took, name, _)) in made.iter().enumerate() {
        if kinds.insert(name.split([',', ' ']).next()) || i < 12 {
            let _ = writeln!(log, "  {:6.0} ms  {name}", took.as_secs_f64() * 1e3);
        }
    }
    drop(log);
    refused.extend(made.iter().filter_map(|(_, name, done)| Some(format!("{name}: {}", done.as_ref().err()?))));
    let some = refused[..refused.len().min(12)].join("\n");
    assert!(refused.is_empty(), "{} of {} refused, among them:\n{some}", refused.len(), all.len());
}
