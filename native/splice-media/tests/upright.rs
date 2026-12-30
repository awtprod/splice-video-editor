//! A file that asks to be turned (a phone's film) comes out of the decoder upright: against what
//! FFmpeg's own program shows of it.

use std::path::{Path, PathBuf};

use splice_media::{
    ChromaLocation, FieldOrder, HwPreference, Orientation, Rational, ScanType, VideoDecoder, VideoFrame, VideoOptions,
    proxy,
};
use splice_testmedia as tm;

/// Every way a file can ask for: degrees against the clock, and mirrored.
const TURNS: [(&str, bool); 7] =
    [("90", false), ("-90", false), ("180", false), ("0", true), ("90", true), ("-90", true), ("180", true)];

fn text(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// `from`, asking for that.
fn asking(from: &Path, (turn, flip): (&str, bool)) -> PathBuf {
    let to = from.with_file_name(format!("{}{turn}{flip}.mov", from.file_stem().unwrap().to_string_lossy()));
    let (a, b) = (text(from), text(&to));
    let mut args = vec!["-display_rotation", turn];
    args.extend(flip.then_some("-display_hflip"));
    args.extend(["-i", &a, "-c", "copy", &b]);
    tm::ffmpeg(&args);
    to
}

/// A film in which no two places are alike, `size` large, in the pixel format `format`.
fn film(dir: &Path, format: &str, size: &str, codec: &[&str]) -> PathBuf {
    let to = dir.join(format!("{format}-{size}.mov"));
    let (src, name) = (format!("testsrc2=s={size}:r=24:d=0.25"), text(&to));
    let first = ["-f", "lavfi", "-i", &src, "-pix_fmt", format];
    tm::ffmpeg(&[&first[..], codec, &["-color_range", "tv", &name]].concat());
    to
}

/// The samples as FFmpeg writes them raw: plane after plane.
fn raw(f: &VideoFrame) -> Vec<u8> {
    let f = f.to_cpu().unwrap();
    (0..f.plane_count()).flat_map(|i| f.plane(i).unwrap().to_vec()).collect()
}

fn open(path: &Path, reduce: u8) -> VideoDecoder {
    let options = VideoOptions { hw: HwPreference::Software, threads: Some(2), reduce, ..Default::default() };
    VideoDecoder::open(path, &options).unwrap()
}

/// Frame `n` as FFmpeg shows it.
fn shown(path: &Path, n: u32, format: &str) -> Vec<u8> {
    let (name, pick) = (text(path), format!("select=eq(n\\,{n})"));
    tm::ffmpeg_output(&["-i", &name, "-vf", &pick, "-frames:v", "1", "-f", "rawvideo", "-pix_fmt", format, "-"])
}

/// The same of 4:2:2, whose chroma FFmpeg would change on the way: each plane of `straight` for itself,
/// turned as brings its luma (`luma` bytes) to what FFmpeg shows of `path`.
fn by_planes(straight: &Path, path: &Path, luma: usize) -> Vec<u8> {
    let name = text(straight);
    let plane = |which: &str, turn: &str| {
        let filter = format!("select=eq(n\\,3),extractplanes={which}{turn}");
        let args = ["-i", &name, "-vf", &filter, "-frames:v", "1", "-f", "rawvideo", "-pix_fmt", "gray10le", "-"];
        tm::ffmpeg_output(&args)
    };
    let want = shown(path, 3, "yuv444p10le");
    let ways = [",transpose=0", ",transpose=1", ",transpose=2", ",transpose=3"];
    let way = ways.into_iter().find(|w| plane("y", w) == want[..luma]).expect("one of them");
    ["y", "u", "v"].map(|p| plane(p, way)).concat()
}

/// Sample for sample, whatever the format: 4:2:0, 4:2:2 (4:4:0 once it stands), 4:4:4 with alpha, in 8
/// and more bits, and large enough that several threads turn it.
#[test]
fn a_turned_file_is_what_ffmpeg_shows_of_it() {
    let dir = tm::scratch("upright");
    let x264: &[&str] = &["-c:v", "libx264", "-preset", "ultrafast", "-crf", "10"];
    let prores: &[&str] = &["-c:v", "prores_ks"];
    let films = [
        ("yuv420p", "320x180", x264, "yuv420p", "yuv420p"),
        ("yuv420p10le", "326x182", x264, "yuv420p10le", "yuv420p10le"),
        ("yuv422p10le", "2048x1152", prores, "yuv440p10le", "yuv422p10le"),
        ("yuva444p10le", "320x180", prores, "yuva444p12le", "yuva444p12le"),
    ];
    std::thread::scope(|s| {
        for (format, size, codec, side, flat) in films {
            let dir = &dir;
            s.spawn(move || {
                let straight = film(dir, format, size, codec);
                let (w, h) = size.split_once('x').map(|(w, h)| (w.parse().unwrap(), h.parse().unwrap())).unwrap();
                for turn in TURNS {
                    let path = asking(&straight, turn);
                    let mut d = open(&path, 0);
                    let on_side = turn.0.contains("90");
                    let upright: (u32, u32) = if on_side { (h, w) } else { (w, h) };
                    assert_eq!((d.info().width, d.info().height), upright, "before a picture is read");
                    assert_ne!(d.info().stored, Orientation::default());
                    let f = d.seek_frame(3).unwrap();
                    assert_eq!(((f.width, f.height), f.full, f.orientation), (upright, upright, Default::default()));
                    assert_eq!((d.info().width, d.info().height, d.info().format_changes), (upright.0, upright.1, 0));
                    let format = if on_side { side } else { flat };
                    assert_eq!(f.layout.ffmpeg_name, format, "{size} {turn:?}");
                    let got = raw(&f);
                    let want = if format == "yuv440p10le" {
                        by_planes(&straight, &path, got.len() / 2)
                    } else {
                        shown(&path, 3, format)
                    };
                    assert_eq!(got.len(), want.len(), "{format} {size} {turn:?}");
                    let off = got.iter().zip(&want).position(|(a, b)| a != b);
                    assert_eq!(off, None, "{format} {size} {turn:?}: the first byte that differs");
                }
            });
        }
    });
    let _ = std::fs::remove_dir_all(&dir);
}

/// Halved for a monitor, it stands for the same picture; a proxy is upright itself and says nothing of a
/// turn, and one that was made while they were kept as they lay is turned like its original.
#[test]
fn halved_or_from_a_proxy_it_stands_too() {
    let dir = tm::scratch("upright-small");
    let path = asking(&film(&dir, "yuv420p", "1280x720", &["-c:v", "libx264", "-preset", "ultrafast"]), ("-90", false));
    let whole = open(&path, 0).seek_frame(2).unwrap();
    let small = open(&path, 1).seek_frame(2).unwrap();
    assert_eq!(((small.width, small.height), small.halvings, small.full), ((360, 640), 1, (720, 1280)));
    let mean = |f: &VideoFrame, x: u32, y: u32, n: u32| {
        let all = (0..n * n).map(|i| f64::from(f.sample(0, x * n + i % n, y * n + i / n)));
        all.sum::<f64>() / f64::from(n * n) / f64::from(1u32 << (f.layout.bit_depth - 8))
    };
    let alike = |f: &VideoFrame, within: f64| {
        for (x, y) in [(3, 5), (100, 20), (350, 60), (20, 600), (200, 333), (355, 635)] {
            let (a, b) = (mean(&whole, x, y, 2), mean(f, x, y, 1));
            assert!((a - b).abs() <= within, "at {x}, {y}: {a} and {b}");
        }
    };
    alike(&small, 1.0);
    let made = dir.join("proxy.mov");
    assert!(proxy::make(&path, &made, 1, 2, &mut |_, _| true).unwrap());
    let mut d = open(&made, 0);
    let info = d.info().clone();
    assert_eq!((info.width, info.height, info.stored), (720, 1280, Orientation::default()));
    let f = d.seek_frame(2).unwrap();
    assert_eq!(((f.width, f.height), f.full), ((360, 640), (720, 1280)));
    alike(&f, 6.0);
    // (One made of the film as it lay, that says the same of itself.)
    let (straight, old) = (dir.join("yuv420p-1280x720.mov"), dir.join("old.mov"));
    assert!(proxy::make(&straight, &old, 1, 2, &mut |_, _| true).unwrap());
    let mut d = open(&asking(&old, ("-90", false)), 0);
    assert_eq!((d.info().width, d.info().height), (720, 1280));
    let f = d.seek_frame(2).unwrap();
    assert_eq!(((f.width, f.height), f.full), ((360, 640), (720, 1280)));
    alike(&f, 6.0);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A photo says it in its own way (Exif), and only once it is read.
#[test]
fn a_photo_stands_too() {
    let dir = tm::scratch("upright-photo");
    let plain = dir.join("plain.jpg");
    tm::ffmpeg(&["-f", "lavfi", "-i", "testsrc2=s=320x180:d=1", "-frames:v", "1", "-q:v", "2", &text(&plain)]);
    let jpeg = std::fs::read(&plain).unwrap();
    for (says, size) in [(6u8, (180, 320)), (3, (320, 180)), (8, (180, 320))] {
        // An APP1 segment with one TIFF entry: the orientation, 0x0112.
        let mut exif = b"Exif\0\0II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0".to_vec();
        exif.extend([says, 0, 0, 0, 0, 0, 0, 0]);
        let mut file = jpeg[..2].to_vec();
        file.extend([0xff, 0xe1]);
        file.extend((exif.len() as u16 + 2).to_be_bytes());
        file.extend(&exif);
        file.extend(&jpeg[2..]);
        let path = dir.join(format!("photo{says}.jpg"));
        std::fs::write(&path, file).unwrap();
        let mut d = open(&path, 0);
        let f = d.seek_frame(0).unwrap();
        assert_eq!((f.width, f.height), size, "orientation {says}");
        assert_eq!((d.info().width, d.info().height), size);
        let want = shown(&path, 0, &f.layout.ffmpeg_name);
        assert_eq!(raw(&f).iter().zip(&want).position(|(a, b)| a != b), None, "orientation {says}");
        assert_eq!(raw(&f).len(), want.len());
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Where the chroma samples lie, the shape of the pixels and the order of the fields go along.
#[test]
fn what_is_said_of_the_picture_is_turned_with_it() {
    let dir = tm::scratch("upright-said");
    let to = dir.join("fields.mov");
    tm::ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=s=320x180:r=24:d=0.25,setsar=4/3",
        "-pix_fmt",
        "yuv420p",
        "-c:v",
        "libx264",
        "-x264-params",
        "bff=1",
        "-chroma_sample_location",
        "left",
        &text(&to),
    ]);
    use ChromaLocation as C;
    let first = ScanType::Interlaced(FieldOrder::BottomFirst);
    let other = ScanType::Interlaced(FieldOrder::TopFirst);
    for (turn, chroma, scan, par) in [
        (("0", false), C::Left, first, (4, 3)),
        (("90", false), C::Bottom, ScanType::Progressive, (3, 4)),
        (("-90", false), C::Top, ScanType::Progressive, (3, 4)),
        (("180", false), C::Right, other, (4, 3)),
        (("0", true), C::Right, first, (4, 3)),
    ] {
        let path = if turn == ("0", false) { to.clone() } else { asking(&to, turn) };
        let f = open(&path, 0).seek_frame(1).unwrap();
        let said = (f.color.chroma_location, f.scan, f.sample_aspect_ratio);
        assert_eq!(said, (chroma, scan, Rational::new(par.0, par.1)), "{turn:?}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// An angle no quarter comes near is left to whoever shows the picture.
#[test]
fn an_odd_angle_is_only_said() {
    let dir = tm::scratch("upright-odd");
    let path = asking(&film(&dir, "yuv420p", "320x180", &["-c:v", "libx264"]), ("30", false));
    let f = open(&path, 0).seek_frame(0).unwrap();
    assert_eq!((f.width, f.height), (320, 180));
    assert!((f.orientation.rotation_ccw - 30.0).abs() < 0.01, "{:?}", f.orientation);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A stream can say it as well, with its key frames only: the file's word counts, and without one all its
/// pictures lie alike.
#[test]
fn a_stream_that_says_it_now_and_then_is_steady() {
    let dir = tm::scratch("upright-stream");
    let (plain, says) = (dir.join("plain.mp4"), dir.join("says.mp4"));
    let x264 = ["-c:v", "libx264", "-preset", "ultrafast", "-g", "4", "-pix_fmt", "yuv420p"];
    let of = ["-f", "lavfi", "-i", "testsrc2=s=64x36:r=24:d=0.5"];
    tm::ffmpeg(&[&of[..], &x264, &[&text(&plain)]].concat());
    let filter = "h264_metadata=display_orientation=insert:rotate=90";
    tm::ffmpeg(&["-i", &text(&plain), "-c", "copy", "-bsf:v", filter, &text(&says)]);
    let mut d = open(&says, 0);
    let mut sizes = Vec::new();
    while let Some(f) = d.next_frame().unwrap() {
        sizes.push(f.full);
    }
    assert_eq!(sizes, [(64, 36); 12]);
    assert_eq!((d.info().is_turned(), splice_media::video::is_turned(&says)), (false, false));
    let mut d = open(&asking(&says, ("-90", false)), 0);
    assert!((0..12).all(|n| d.seek_frame(n).unwrap().full == (36, 64)));
    let _ = std::fs::remove_dir_all(&dir);
}
