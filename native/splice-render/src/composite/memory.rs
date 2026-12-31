//! What finished layers keep on the graphics processor from one frame to the next.

use std::sync::Arc;

use splice_media::color::RawColor;
use splice_media::{ColorInfo, Pixel, Plane, VideoFrame, frame::layout_of};

use super::*;
use crate::Uploader;
use crate::finish::{Blur, Sharpen};
use crate::fx::{Mask, MaskShape};
use crate::secondary::{Correction, Secondaries, Secondary};

const W: u32 = 640;
const H: u32 = 360;

/// A layer in the middle of the frame that is blurred, sharpened and hides a part of itself.
fn layer(picture: &GpuFrame, scale: f64) -> Layer<'_> {
    let at = |full: u32| f64::from(full) * (1.0 - scale) / 2.0;
    let mut l = Layer::new(picture, Affine::scale(scale, scale).then(Affine::translate(at(W), at(H))));
    let window = Mask {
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
    };
    let one = Secondary {
        qualifier: None,
        window: Some(window),
        invert: false,
        correction: Correction::NEUTRAL,
        mosaic: 0.1,
        blur: 0.05,
    };
    let secondaries = Some(Arc::new(Secondaries { list: vec![one], ..Default::default() }));
    l.colour = Some(LayerColour { chain: Arc::default(), mix: 0.0, secondaries });
    let sharpen = Some(Sharpen { amount: 1.0, radius: 0.004, threshold: 0.0 });
    l.finish = Some(Finish { sharpen, blur: Some(Blur { across: 0.02, up: 0.02 }), ..Default::default() });
    l
}

struct Kept<'a> {
    gpu: &'a Gpu,
    c: Compositor,
    picture: GpuFrame,
    target: wgpu::Texture,
}

impl Kept<'_> {
    /// One frame of layers at these scales, each composited by itself, as nested sequences and
    /// adjustment layers are: the textures kept after it, and their bytes.
    fn frame(&mut self, told: bool, scales: &[f64]) -> (Vec<wgpu::Texture>, u64) {
        if told {
            self.c.begin_frame();
        }
        for s in scales {
            self.c.compose(self.gpu, &self.target, &[layer(&self.picture, *s)]).unwrap();
        }
        let all: Vec<_> = self.c.finisher.idle().cloned().collect();
        let bytes = all.iter().map(|t| u64::from(t.width()) * u64::from(t.height()) * 8).sum();
        (all, bytes)
    }
}

fn same(a: &[wgpu::Texture], b: &[wgpu::Texture]) -> bool {
    a.len() == b.len() && a.iter().all(|t| b.contains(t))
}

#[test]
fn a_layer_that_changes_size_keeps_the_textures_of_a_few_frames() {
    let _one = crate::gpu::one_device();
    let software = std::env::var("SPLICE_TEST_GPU").map(|v| v != "hardware").unwrap_or(true);
    let options = crate::GpuOptions { software, ..Default::default() };
    let gpu = match Gpu::new(&options) {
        Ok(gpu) => gpu,
        Err(_) if std::env::var_os("SPLICE_ALLOW_NO_GPU").is_some() => return,
        Err(e) => panic!("{e} (set SPLICE_ALLOW_NO_GPU=1 to skip GPU tests)"),
    };
    let layout = layout_of(Pixel::GRAY8).unwrap();
    let raw = RawColor { space: 1, range: 2, primaries: 1, trc: 1, chroma_location: 1 };
    let plane = Plane { data: vec![99; (W * H) as usize], width: W, height: H, row_bytes: W as usize };
    let frame = VideoFrame::from_planes(W, H, layout, vec![plane], ColorInfo::from_raw(raw, false, false, 1080));
    let new = || Kept {
        gpu: &gpu,
        c: Compositor::new(&gpu),
        picture: Uploader::new().upload(&gpu, &frame).unwrap(),
        target: Compositor::target(&gpu, W, H).unwrap(),
    };
    for (told, layers) in [(false, 1), (true, 1), (true, 3)] {
        let scales = |i: u32| -> Vec<f64> {
            (0..layers).map(|n| 1.0 - f64::from(i) * 0.2 / 48.0 - f64::from(n) * 0.1).collect()
        };
        // Standing still: the first frame's textures do for all the others.
        let mut still = new();
        let (first, one) = still.frame(told, &scales(0));
        assert!(!first.is_empty());
        for _ in 0..5 {
            assert!(same(&still.frame(told, &scales(0)).0, &first), "standing still makes nothing new");
        }
        // Two pictures by turns, as two monitors ask for them, find theirs again too.
        let mut turns = new();
        turns.frame(told, &scales(0));
        let (both, _) = turns.frame(told, &scales(48));
        for i in 0..6 {
            assert!(same(&turns.frame(told, &scales(48 * (i % 2))).0, &both), "by turns");
        }
        // From 100 to 80 % over two seconds: never more than three frames' worth.
        let mut moving = new();
        for i in 0..=48 {
            let (all, bytes) = moving.frame(told, &scales(i));
            assert!(bytes <= 3 * one, "{layers} layers, frame {i}: {} textures, {bytes} bytes for {one}", all.len());
        }
    }
}
