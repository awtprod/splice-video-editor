//! What a file says is not part of its pictures (a MOV or MP4 file's clean aperture).

use splice_media::{Border, FrameIndex, VideoDecoder, VideoOptions};

/// The border is known, stays on the pictures, and comes off where it is asked for: of whole and halved
/// pictures, decoded ones and ones built by hand.
#[test]
fn a_clean_aperture_is_known_and_taken_off_on_request() {
    let dir = splice_testmedia::scratch("border");
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("wide.mp4");
    // As Blackmagic's cameras write a 17:9 clip's proxy: grey, with 33 black lines above and 34 below.
    let picture = "color=c=0x808080:s=1920x1013:r=24:d=0.25,format=yuv444p,pad=1920:1080:0:33:black";
    let mut args = vec!["-f", "lavfi", "-i", picture, "-c:v", "libx264", "-pix_fmt", "yuv420p"];
    args.push(file.to_str().unwrap());
    splice_testmedia::ffmpeg(&args);
    let border = |f: &std::path::Path| VideoDecoder::open(f, &VideoOptions::default()).unwrap().info().border;
    assert_eq!(border(&file), None);
    splice_testmedia::clean_aperture(&file, 1920, 1013, (1920, 1080));
    let b = border(&file).expect("the file says so");
    assert_eq!(b, Border { left: 0, top: 33, right: 0, bottom: 34 });
    assert_eq!(b.inside((1920, 1080)), Some((1920, 1013)));
    assert_eq!(b.inside((1920, 67)), None);
    assert_eq!(b.inside((1920, 20)), None);
    let mut d = VideoDecoder::open(&file, &VideoOptions::default()).unwrap();
    assert_eq!(d.index().pts, FrameIndex::scan(&file, d.info().stream_index, false).unwrap().pts);
    for reduce in 0..=2u8 {
        let mut d = VideoDecoder::open(&file, &VideoOptions { reduce, ..Default::default() }).unwrap();
        let f = d.seek_frame(3).unwrap();
        assert_eq!((f.full, f.sample(0, 5, 2) < 30), ((1920, 1080), true), "it is there until asked for");
        let g = f.without(&b).unwrap();
        println!("{} times halved: {} × {} of {} × {}", f.halvings, g.width, g.height, f.width, f.height);
        assert_eq!((g.full, g.width, g.halvings), ((1920, 1013), f.width, f.halvings));
        assert_eq!(g.height, f.height - 2 * 34u32.div_ceil(1 << f.halvings).next_multiple_of(2));
        for y in [0, 1, g.height / 2, g.height - 2, g.height - 1] {
            for (c, want) in [(0, 126), (1, 128), (2, 128)] {
                assert!(g.sample(c, 7, y).abs_diff(want) <= 6, "component {c} of line {y}: {}", g.sample(c, 7, y));
            }
        }
        let rows = |f: &splice_media::VideoFrame, i: usize| f.plane(i).unwrap().to_vec();
        // Built by hand it comes to the same.
        let planes = (0..f.plane_count())
            .map(|i| {
                let p = f.plane(i).unwrap();
                splice_media::Plane {
                    data: rows(&f, i),
                    width: p.width(),
                    height: p.height(),
                    row_bytes: p.row_bytes(),
                }
            })
            .collect();
        let mut by_hand = splice_media::VideoFrame::from_planes(f.width, f.height, f.layout.clone(), planes, f.color);
        (by_hand.halvings, by_hand.full) = (f.halvings, f.full);
        let by_hand = by_hand.without(&b).unwrap();
        assert!((0..f.plane_count()).all(|i| rows(&by_hand, i) == rows(&g, i)), "at 1/{}", 1 << reduce);
    }
    // Nothing would be left: it stays as it is.
    let f = d.seek_frame(0).unwrap();
    let all = f.without(&Border { top: 600, bottom: 600, ..Default::default() }).unwrap();
    assert_eq!((all.width, all.height, all.full), (1920, 1080, (1920, 1080)));
    let _ = std::fs::remove_dir_all(&dir);
}
