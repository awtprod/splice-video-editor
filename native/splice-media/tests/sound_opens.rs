//! Opening a film for its sound decodes none of its pictures (half a second for each clip of 4K
//! H.264, before), and says and gives the same as opening it with FFmpeg's whole probe.

use std::path::Path;

use splice_media::{AudioDecoder, Error, InputOptions, Timestamp};
use splice_testmedia as tm;

/// What an opening says, and all it gives.
fn heard(file: &Path, origin: Option<Timestamp>, whole_probe: bool) -> (String, Vec<(i64, Vec<f32>)>) {
    let options = InputOptions { whole_probe, ..Default::default() };
    let mut d = AudioDecoder::open_with(file, origin, &options).unwrap_or_else(|e| panic!("{}: {e}", file.display()));
    let info = serde_json::to_string(d.info()).unwrap();
    let mut blocks = Vec::new();
    while let Some(b) = d.next_block().unwrap() {
        blocks.push((b.first_sample, b.samples));
    }
    (info, blocks)
}

#[test]
fn a_films_sound_is_opened_alike_without_its_pictures() {
    let dir = tm::scratch("sound-opens");
    let s = |n: &str| dir.join(n).to_string_lossy().into_owned();
    let film = s("film.mov");
    // Pictures that are much larger than their sound, with B-frames.
    let noise = "testsrc2=s=1280x720:r=30:d=3,noise=alls=60:allf=t";
    let sound = "sine=f=300:r=48000:d=3";
    let h264 = ["-c:v", "libx264", "-preset", "ultrafast", "-bf", "2", "-crf", "4", "-pix_fmt", "yuv420p"];
    let make = |sounds: usize, rest: &[&str], out: &str| {
        let mut args = vec!["-f", "lavfi", "-i", noise];
        for _ in 0..sounds {
            args.extend(["-f", "lavfi", "-i", sound]);
        }
        let maps: Vec<String> = (0..=sounds).map(|i| i.to_string()).collect();
        for m in &maps {
            args.extend(["-map", m]);
        }
        args.extend(h264);
        args.extend(rest);
        args.push(out);
        tm::ffmpeg(&args);
    };
    make(1, &["-c:a", "aac"], &film);
    let mut files = vec![film.clone()];
    for (name, sounds, rest) in [
        ("pcm.mov", 1, &["-c:a", "pcm_s24le"][..]),
        ("late.mp4", 1, &["-c:a", "aac", "-af", "asetpts=PTS+0.4/TB"]),
        ("faststart.mp4", 1, &["-c:a", "aac", "-ac", "2", "-movflags", "+faststart"]),
        ("fragments.mp4", 1, &["-c:a", "aac", "-movflags", "+frag_keyframe+empty_moov"]),
        ("surround.mov", 1, &["-c:a", "pcm_s16le", "-ac", "6"]),
        ("four.mov", 4, &["-c:a", "pcm_s16le"]),
        ("other.mkv", 1, &["-c:a", "flac"]),
        ("transport.ts", 1, &["-c:a", "mp2"]),
    ] {
        make(sounds, rest, &s(name));
        files.push(s(name));
    }
    // Sound that begins before the film does, by an edit list; a cut without encoding.
    tm::ffmpeg(&["-ss", "1.3", "-i", &film, "-c", "copy", &s("cut.mov")]);
    files.push(s("cut.mov"));
    for f in &files {
        let f = Path::new(f);
        for origin in [None, Some(Timestamp::new(1, splice_media::Rational { num: 1, den: 30 }))] {
            let (quick, whole) = (heard(f, origin, false), heard(f, origin, true));
            assert_eq!(quick.0, whole.0, "{}", f.display());
            assert!(!quick.1.is_empty() && quick.1 == whole.1, "{}: other samples", f.display());
        }
    }
    let mute = s("mute.mov");
    make(0, &[], &mute);
    assert!(matches!(AudioDecoder::open(&mute, None), Err(Error::NoAudio)));

    // Decoding shows in the processor time of this thread (which other work on the computer does not change).
    #[cfg(target_os = "linux")]
    for f in [&film, &s("pcm.mov"), &s("four.mov")] {
        let cost = |whole_probe| {
            let so_far = || -> u64 {
                let spent = std::fs::read_to_string("/proc/thread-self/schedstat").unwrap();
                spent.split_whitespace().next().unwrap().parse().unwrap()
            };
            let before = so_far();
            AudioDecoder::open_with(f, None, &InputOptions { whole_probe, ..Default::default() }).unwrap();
            (so_far() - before) / 1000
        };
        let (quick, whole) = (cost(false), cost(true));
        println!("{f}: {quick} us, {whole} us with the whole probe");
        assert!(quick * 3 < whole, "{f}: {quick} us of work, {whole} us with the whole probe");
    }
}

#[test]
fn where_a_films_pictures_begin_is_remembered_for_that_version_of_it() {
    let dir = tm::scratch("sound-start");
    let file = dir.join("a.mov");
    let make = |start: &str| {
        let src = format!("testsrc2=s=64x36:r=25:d=1,setpts=PTS+{start}/TB");
        tm::ffmpeg(&["-f", "lavfi", "-i", &src, "-c:v", "libx264", "-bf", "0", file.to_str().unwrap()]);
        splice_media::known_start(&file)
    };
    assert_eq!(make("0"), None, "not opened yet");
    let at = splice_media::VideoDecoder::open(&file, &Default::default()).unwrap().info().start;
    assert_eq!(splice_media::known_start(&file), Some(at));
    assert_eq!(make("0.2"), None, "another film of the same name");
    assert_eq!(splice_media::known_start(&dir.join("gone.mov")), None);
}
