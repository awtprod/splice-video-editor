//! Pipelines made before they are needed: the right ones, and none of them another picture.

use std::time::{Duration, Instant};

use super::variants::{colours, frames, settings, window};
use super::*;
use crate::finish::{Blur, Grain, Sharpen};
use crate::fx::{AdjustWindow, LayerFx};

const W: u32 = 64;
const H: u32 = 36;

/// One device at a time, as in the crate's other tests (lavapipe crashes now and then with more).
static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());

struct Alone(Gpu, #[allow(dead_code)] std::sync::MutexGuard<'static, ()>);

impl std::ops::Deref for Alone {
    type Target = Gpu;
    fn deref(&self) -> &Gpu {
        &self.0
    }
}

impl Drop for Alone {
    fn drop(&mut self) {
        // (No thread goes on with the device.)
        self.0.pipelines.stop();
        while self.0.pipelines().1 > 0 {
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

fn gpu() -> Option<Alone> {
    let one = ONE.lock().unwrap_or_else(|e| e.into_inner());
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
    vec![
        None,
        Some(Finish { blur, ..Default::default() }),
        Some(Finish { grain, ..Default::default() }),
        Some(Finish { sharpen, grain, ..Default::default() }),
        Some(Finish { sharpen, blur, ..Default::default() }),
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
                for finish in finishes() {
                    let mut l = Layer::new(frame, Affine::scale(scale, scale));
                    l.colour = colour.clone();
                    l.finish = finish.clone();
                    l.fx = Some(LayerFx { masks: vec![window()], ..Default::default() });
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
                let long = AdjustKey { graded: true, next: true, ..key };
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
    assert_eq!(compared, 4);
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
