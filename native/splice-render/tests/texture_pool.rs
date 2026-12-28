//! The pool of spare plane textures stays bounded across many frame sizes, and steady playback of
//! a few formats still reuses its textures (review: a texture of every size ever seen was kept
//! until the program closed).

use splice_media::color::RawColor;
use splice_media::{ColorInfo, Pixel, Plane, VideoFrame, frame::layout_of};
use splice_render::Uploader;

mod common;
use common::gpu;

fn frame(pix: Pixel, w: u32, h: u32) -> VideoFrame {
    let (cw, ch) = match pix {
        Pixel::YUV420P => (w.div_ceil(2), h.div_ceil(2)),
        _ => (w.div_ceil(2), h),
    };
    let plane =
        |w: u32, h: u32| Plane { row_bytes: w as usize, data: vec![128; (w * h) as usize], width: w, height: h };
    let color =
        ColorInfo::from_raw(RawColor { space: 1, range: 2, primaries: 1, trc: 1, chroma_location: 1 }, false, false, h);
    VideoFrame::from_planes(w, h, layout_of(pix).unwrap(), vec![plane(w, h), plane(cw, ch), plane(cw, ch)], color)
}

#[test]
fn spare_textures_stay_under_the_cap_across_many_sizes() {
    let Some(gpu) = gpu() else { return };
    // Room for about one frame of the sizes below; the newest sizes are kept regardless.
    let mut up = Uploader::new().with_spare_limit(4 << 20);
    for i in 0..40 {
        let f = up.upload(&gpu, &frame(Pixel::YUV420P, 1000 + 2 * i, 700)).unwrap();
        drop(f);
        gpu.wait();
    }
    let c = up.counters();
    // 40 sizes of about 1 MB (4:2:0, 8-bit) were made; without a bound all 40 stay spare.
    assert!(c.textures_created >= 40, "{c:?}");
    assert!(c.spare_texture_bytes <= 8 << 20, "spare texture bytes not bounded: {c:?}");
}

/// Two formats alternating at UHD (and at 8K) keep reusing their textures, even with a cap far
/// below one frame.
#[test]
fn alternating_formats_do_not_create_new_textures() {
    let Some(gpu) = gpu() else { return };
    for (w, h) in [(3840, 2160), (8192, 4352)] {
        let mut up = Uploader::new().with_spare_limit(1 << 20);
        let mut after_warmup = 0;
        for i in 0..12 {
            let pix = if i % 2 == 0 { Pixel::YUV420P } else { Pixel::YUV422P };
            drop(up.upload(&gpu, &frame(pix, w, h)).unwrap());
            gpu.wait();
            if i == 1 {
                after_warmup = up.counters().textures_created;
            }
        }
        assert_eq!(up.counters().textures_created, after_warmup, "{w}x{h}: textures were made again");
    }
}

/// Of a large picture few spares stay, however recent its size and however many were in use at once.
#[test]
fn many_large_frames_let_go_of_at_once_leave_few_spares() {
    let Some(gpu) = gpu() else { return };
    let layout = layout_of(Pixel::RGBA64LE).unwrap();
    let color = ColorInfo::from_raw(
        RawColor { space: 1, range: 2, primaries: 1, trc: 1, chroma_location: 1 },
        false,
        false,
        540,
    );
    let row = 960 * 8;
    let plane = Plane { row_bytes: row, data: vec![128; row * 540], width: 960, height: 540 };
    let whole = VideoFrame::from_planes(960, 540, layout, vec![plane], color);
    for (f, of_one, stay) in [(whole, 1, 2), (frame(Pixel::YUV420P, 1920, 1080), 3, 0)] {
        let mut up = Uploader::new().with_spare_limit(1 << 20);
        let held: Vec<_> = (0..12).map(|_| up.upload(&gpu, &f).unwrap()).collect();
        let one = held[0].texture_bytes();
        drop(held);
        gpu.wait();
        let c = up.counters();
        assert_eq!(c.textures_created, 12 * of_one);
        // (One luma plane's four, and four of the chroma's: under three frames.)
        let most = if stay > 0 { stay * one } else { 4 * one };
        assert!(c.spare_texture_bytes <= most, "{c:?}, one frame has {one}");
        // The next one needs none made.
        drop(up.upload(&gpu, &f).unwrap());
        assert_eq!(up.counters().textures_created, 12 * of_one);
    }
}
