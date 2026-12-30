//! Proxies ([`splice_media::proxy`]): the pictures, times, sound and tags of a proxy against its
//! original's, and what a run that ends early leaves.

use std::path::{Path, PathBuf};

use splice_media::{
    AudioDecoder, ColorInfo, Error, Orientation, Rational, VideoDecoder, VideoFrame, VideoOptions, proxy,
};
use splice_testmedia as tm;

const H264: &[&str] =
    &["-c:v", "libx264", "-preset", "veryfast", "-crf", "14", "-bf", "2", "-g", "12", "-pix_fmt", "yuv420p"];

fn text(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

fn open(path: &Path) -> VideoDecoder {
    VideoDecoder::open(path, &VideoOptions { threads: Some(2), ..Default::default() }).expect("opens")
}

/// A copy of somebody's footage, unfinished or not, is for them alone to read.
fn only_ours(file: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(std::fs::metadata(file).expect("there").permissions().mode() & 0o777, 0o600);
    }
    assert!(file.is_file());
}

fn make(original: &Path, halvings: u8) -> PathBuf {
    // (With a stricter one every file would be theirs alone.)
    tm::usual_umask();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let other = original.with_extension("txt");
        std::fs::write(&other, "for all").expect("written");
        assert_ne!(std::fs::metadata(&other).expect("there").permissions().mode() & 0o077, 0);
    }
    let dest = original.with_file_name(proxy::name(original, halvings).expect("the original is there"));
    let whole = proxy::make(original, &dest, halvings, 2, &mut |_, _| {
        only_ours(&proxy::part(&dest));
        true
    });
    let whole = whole.expect("a proxy is made");
    only_ours(&dest);
    assert!(whole && dest.is_file());
    dest
}

/// The frame number a picture of `1/div` of 256×128 shows (one that stands up was turned a quarter
/// against the clock).
fn number(f: &VideoFrame, div: u32) -> u64 {
    let y = f.cpu().and_then(|p| p.plane(0)).expect("luma");
    let deep = f.layout.planes[0].bytes_per_sample == 2;
    tm::read_index(|px, py| {
        let (x, row) = if f.height > f.width { (py, 255 - px) } else { (px, py) };
        let (x, row) = ((x / div) as usize, y.row(row / div));
        if deep { f64::from(u16::from_le_bytes([row[2 * x], row[2 * x + 1]])) / 4.0 } else { f64::from(row[x]) }
    })
}

/// Variable frame rate, B-frames, a start after zero, a turned picture of oblong pixels, a
/// timecode, and two sound streams that start at other times than the picture.
fn hard(dir: &Path) -> PathBuf {
    let picture = tm::numbered(
        &dir.join("picture.mov"),
        &tm::Numbered {
            rate: "25",
            seconds: 2.0,
            codec: H264,
            pts: Some("(N+floor(N/3)+7*gte(N\\,20))/25+0.01"),
            extra: &["-color_primaries", "bt709", "-color_trc", "bt709", "-colorspace", "bt709"],
            ..Default::default()
        },
    );
    let out = dir.join("hard clip.mov");
    tm::ffmpeg(&[
        "-display_rotation",
        "90",
        "-i",
        &text(&picture),
        "-itsoffset",
        "0.21",
        "-f",
        "lavfi",
        "-i",
        "sine=f=440:r=44100:d=1.5",
        "-f",
        "lavfi",
        "-i",
        "aevalsrc=0.3*sin(2*PI*300*t)|0.2*sin(2*PI*500*t)|0.1|0.05|0|0.02:s=48000:c=5.1:d=2.5",
        "-map",
        "0:v",
        "-map",
        "1:a",
        "-map",
        "2:a",
        "-c:v",
        "copy",
        "-c:a",
        "pcm_s16le",
        "-bsf:v",
        "h264_metadata=sample_aspect_ratio=3/2",
        "-timecode",
        "10:20:30:05",
        &text(&out),
    ]);
    out
}

fn sound(path: &Path, stream: usize) -> (i64, u16, u32, Vec<f32>) {
    let single = path.with_file_name(format!("{}-{stream}.wav", path.file_stem().unwrap().to_string_lossy()));
    tm::ffmpeg(&[
        "-i",
        &text(path),
        "-map",
        &format!("0:a:{stream}"),
        "-af",
        "aresample=first_pts=0",
        "-c:a",
        "pcm_f32le",
        &text(&single),
    ]);
    let mut d = AudioDecoder::open(&single, None).unwrap();
    let (channels, rate) = (d.info().channels, d.info().rate);
    let mut all = Vec::new();
    while let Some(b) = d.next_block().unwrap() {
        all.extend(b.samples);
    }
    let lead = all.iter().position(|s| s.abs() > 1e-4).unwrap_or(all.len()) as i64;
    (lead, channels, rate, all)
}

#[test]
fn a_proxy_is_its_original_picture_for_picture_and_sample_for_sample() {
    let dir = tm::scratch("proxy-hard");
    let original = hard(&dir);
    for halvings in [1u8, 2] {
        let div = 1u32 << halvings;
        let made = make(&original, halvings);
        let (mut a, mut b) = (open(&original), open(&made));
        assert_eq!(a.index().len(), b.index().len());
        let what = |d: &VideoDecoder| {
            let i = d.info();
            (i.width, i.height, i.orientation, i.timecode.as_ref().map(|t| t.text.clone()))
        };
        assert_eq!(what(&a), what(&b), "size, orientation, timecode");
        assert_ne!(a.info().stored, Orientation::default(), "(the original is turned)");
        assert_eq!(b.info().stored, Orientation::default(), "and the proxy stands as it is");
        assert!(b.info().timecode.is_some());
        while let Some(x) = a.next_frame().unwrap() {
            let y = b.next_frame().unwrap().expect("as many pictures");
            assert_eq!((x.frame_number, x.time), (y.frame_number, y.time), "each at its own time");
            assert_eq!((y.width, y.height), (128 / div, 256 / div));
            assert_eq!(x.sample_aspect_ratio, Rational::new(2, 3));
            assert_eq!(x.sample_aspect_ratio, y.sample_aspect_ratio);
            assert_eq!(y.full, (128, 256), "it stands for the original's size");
            assert_eq!((number(&x, 1), number(&y, div)), (x.frame_number, x.frame_number));
            let tags = |c: &ColorInfo| (c.matrix, c.primaries, c.transfer);
            assert_eq!(tags(&x.color), tags(&y.color));
        }
        assert!(b.next_frame().unwrap().is_none());
        // Both sound streams, in time with the picture; the one played is the same one.
        for stream in 0..2 {
            let ((lead, channels, rate, x), (l2, c2, r2, y)) = (sound(&original, stream), sound(&made, stream));
            assert_eq!((channels, rate, lead), (c2, r2, l2), "stream {stream}");
            assert!(x.len().abs_diff(y.len()) <= channels as usize * 2, "stream {stream}: {} {}", x.len(), y.len());
            assert!(x.iter().zip(&y).all(|(p, q)| (p - q).abs() < 1e-4), "stream {stream}");
        }
        let played = |p: &Path, origin| {
            let mut d = AudioDecoder::open(p, Some(origin)).unwrap();
            let heard = loop {
                let b = d.next_block().unwrap().expect("it is heard");
                if let Some(i) = b.samples.iter().position(|s| s.abs() > 1e-3) {
                    break b.first_sample + (i / usize::from(b.channels)) as i64;
                }
            };
            (d.info().channels, d.info().rate, heard)
        };
        assert_eq!(played(&original, a.info().start), played(&made, b.info().start));
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// What full range, an untagged small picture and R'G'B' mean is the same in the proxy.
#[test]
fn colours_mean_the_same_in_a_proxy() {
    let dir = tm::scratch("proxy-colour");
    let cases: [(&str, &[&str]); 4] = [
        ("full.mov", &["-c:v", "libx264", "-qp", "0", "-pix_fmt", "yuvj420p", "-colorspace", "bt709"]),
        ("untagged.mov", &["-c:v", "libx264", "-qp", "0", "-pix_fmt", "yuv420p"]),
        ("rgb.mov", &["-c:v", "png", "-pix_fmt", "rgb24"]),
        (
            "wide.mov",
            &[
                "-c:v",
                "libx264",
                "-qp",
                "0",
                "-pix_fmt",
                "yuv420p10le",
                "-color_primaries",
                "bt2020",
                "-color_trc",
                "arib-std-b67",
                "-colorspace",
                "bt2020nc",
            ],
        ),
    ];
    for (name, codec) in cases {
        let file = dir.join(name);
        let mut args = vec!["-f", "lavfi", "-i", "color=c=0xC04020:s=320x256:r=24:d=0.5,format=rgb24"];
        args.extend(codec);
        let to = text(&file);
        args.push(&to);
        tm::ffmpeg(&args);
        let made = make(&file, 2);
        let (x, y) = (open(&file).next_frame().unwrap().unwrap(), open(&made).next_frame().unwrap().unwrap());
        // The very same reading, what of it was a guess included; R'G'B' alone becomes Y'CbCr.
        let mut was = ColorInfo { chroma_location: y.color.chroma_location, ..x.color };
        if name == "rgb.mov" {
            was.matrix = splice_media::Matrix::Bt709;
        }
        assert_eq!(was, y.color, "{name}");
        let (p, q) = (rgb(&x), rgb(&y));
        assert!(p.iter().zip(&q).all(|(a, b)| (a - b).abs() < 0.012), "{name}: {p:?} became {q:?}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The R'G'B' in the middle of a picture of one colour, by its own tags.
fn rgb(f: &VideoFrame) -> [f64; 3] {
    let p = f.cpu().unwrap();
    let at = |c: usize| {
        let k = &f.layout.components[c];
        let plane = p.plane(k.plane as usize).unwrap();
        let bytes = f.layout.planes[k.plane as usize].bytes_per_sample as usize;
        let i = (plane.width() as usize / 2 * f.layout.planes[k.plane as usize].channels as usize + k.channel as usize)
            * bytes;
        let row = plane.row(plane.height() / 2);
        let v = if bytes == 2 { f64::from(u16::from_le_bytes([row[i], row[i + 1]])) } else { f64::from(row[i]) };
        f64::from(v as u32 >> k.shift) / f64::from(1u32 << (k.depth - 8))
    };
    if f.layout.family == splice_media::Family::Rgb {
        return [at(0) / 255.0, at(1) / 255.0, at(2) / 255.0];
    }
    let full = f.color.range == splice_media::Range::Full;
    let (y, c) = if full { (at(0) / 255.0, 255.0) } else { ((at(0) - 16.0) / 219.0, 224.0) };
    let (cb, cr) = ((at(1) - 128.0) / c, (at(2) - 128.0) / c);
    let (kr, kb) = f.color.matrix.coefficients().unwrap();
    let (r, b) = (y + 2.0 * (1.0 - kr) * cr, y + 2.0 * (1.0 - kb) * cb);
    [r, (y - kr * r - kb * b) / (1.0 - kr - kb), b]
}

#[test]
fn a_run_that_ends_early_leaves_no_proxy() {
    let dir = tm::scratch("proxy-part");
    let original = tm::numbered(
        &dir.join("clip.mov"),
        &tm::Numbered { rate: "25", seconds: 2.0, codec: H264, ..Default::default() },
    );
    let dest = dir.join(proxy::name(&original, 1).unwrap());
    let list = || -> Vec<String> {
        let mut v: Vec<_> =
            std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        v.sort();
        v
    };
    let mut seen = Vec::new();
    let whole = proxy::make(&original, &dest, 1, 2, &mut |done, total| {
        assert_eq!(total, 50);
        seen.push(list().iter().any(|n| n.ends_with(".mov") && *n != "clip.mov"));
        done < 20
    });
    assert!(matches!(whole, Ok(false)), "given up");
    assert!(seen.len() == 21 && seen.iter().all(|s| !s), "no proxy under its name while it is made");
    assert_eq!(list(), ["clip.mov"], "and nothing of it afterwards");

    // The name is of this version of the original: another version has another.
    let made = make(&original, 1);
    assert_eq!(made, dest);
    let at = std::fs::metadata(&original).unwrap().modified().unwrap() + std::time::Duration::from_secs(5);
    std::fs::File::options().write(true).open(&original).unwrap().set_modified(at).unwrap();
    let now = proxy::name(&original, 1).unwrap();
    assert_ne!(dir.join(&now), dest);
    assert!(now.starts_with(&proxy::prefix(&original)) && proxy::is_ours(&now));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn what_a_proxy_would_spoil_has_none() {
    let dir = tm::scratch("proxy-refused");
    let still = dir.join("still.png");
    tm::ffmpeg(&["-f", "lavfi", "-i", "testsrc2=s=640x360", "-frames:v", "1", &text(&still)]);
    let clear = dir.join("clear.mov");
    tm::ffmpeg(&["-f", "lavfi", "-i", "testsrc2=s=640x360:d=0.5,format=rgba", "-c:v", "qtrle", &text(&clear)]);
    let sound = dir.join("sound.wav");
    tm::ffmpeg(&["-f", "lavfi", "-i", "sine=d=1", &text(&sound)]);
    // Fields: of H.264, ProRes and MPEG-2, the last with whole pictures before them.
    let fields = |name: &str, codec: &[&str]| {
        let file = dir.join(name);
        let input = ["-f", "lavfi", "-i", "testsrc2=s=640x480:r=50:d=1", "-vf", "interlace,setfield=tff"];
        tm::ffmpeg(&[&input[..], codec, &[&text(&file)]].concat());
        file
    };
    let avc = fields("avc.mp4", &["-c:v", "libx264", "-x264-params", "tff=1", "-pix_fmt", "yuv420p"]);
    let prores = fields("prores.mov", &["-c:v", "prores_ks", "-flags", "+ildct", "-pix_fmt", "yuv422p10le"]);
    let mpeg2 = fields("dvd.ts", &["-c:v", "mpeg2video", "-flags", "+ildct+ilme", "-b:v", "5M"]);
    for file in [&avc, &prores, &mpeg2] {
        let dest = dir.join(proxy::name(file, 1).unwrap());
        let e = proxy::make(file, &dest, 1, 1, &mut |_, _| true).expect_err("refused");
        assert!(e.to_string().contains("interlaced"), "{e}");
        assert!(!dest.exists());
    }
    for file in [&still, &clear, &sound] {
        let dest = dir.join(proxy::name(file, 1).unwrap());
        let e = proxy::make(file, &dest, 1, 1, &mut |_, _| true).expect_err("refused");
        assert!(matches!(e, Error::Unsupported(_) | Error::NoVideo), "{e}");
        assert!(!dest.exists());
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Two pictures at one time: the proxy has the one the original shows (the second), and all after
/// it at their own times.
#[test]
fn of_two_pictures_at_one_time_a_proxy_has_the_original_s() {
    let dir = tm::scratch("proxy-one-time");
    let pts = Some("(N-gte(N,11)+0.1)/25");
    let spec = tm::Numbered { rate: "25", seconds: 1.0, codec: H264, pts, ..Default::default() };
    let original = tm::numbered(&dir.join("twice.mkv"), &spec);
    let (mut a, mut b) = (open(&original), open(&make(&original, 1)));
    let mut shown = Vec::new();
    while let Some(x) = a.next_frame().unwrap() {
        let y = b.next_frame().unwrap().expect("as many pictures");
        assert_eq!((number(&x, 1), x.time), (number(&y, 2), y.time));
        shown.push(number(&x, 1));
    }
    assert!(b.next_frame().unwrap().is_none());
    assert_eq!(shown, (0..25).filter(|&n| n != 10).collect::<Vec<_>>());
    let _ = std::fs::remove_dir_all(&dir);
}
