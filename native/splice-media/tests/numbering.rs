//! One table over codecs, containers and timings: a picture has the same number and the same time
//! however it is come to. Played, sought at random and played on from, stepped back, reversed, and
//! against what FFmpeg's `fps` filter shows at each instant. The pictures carry their numbers.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use splice_media::{Direction, FrameCache, IndexCache, ReadAhead, Time, VideoDecoder, VideoFrame, VideoOptions};
use splice_testmedia as tm;

const FRAMES: u64 = 60;

fn shown(frame: &VideoFrame) -> u64 {
    let scale = (1u32 << (frame.layout.components[0].depth as u32 - 8)) as f64;
    tm::read_index(|x, y| frame.sample(0, x, y) as f64 / scale)
}

/// What FFmpeg shows at each 25th of a second.
fn filtered(file: &Path) -> Vec<u64> {
    let (w, h) = (tm::W as usize, tm::H as usize);
    let file = file.to_str().unwrap();
    let raw = tm::ffmpeg_output(&["-i", file, "-an", "-vf", "fps=25,format=gray", "-f", "rawvideo", "-"]);
    let number = |p: &[u8]| tm::read_index(|x, y| p[y as usize * w + x as usize] as f64);
    raw.chunks_exact(w * h).map(number).collect()
}

/// Every way to a picture of `file` that does not come to the one there is. `seen`: what FFmpeg
/// shows at each 25th of a second from the first picture.
fn wrong(file: &Path, expected: &[u64], seen: &[u64], cache: &Arc<IndexCache>) -> Vec<String> {
    let mut found = Vec::new();
    let options = VideoOptions { index_cache: Some(cache.clone()), threads: Some(2), ..Default::default() };
    let mut dec = match VideoDecoder::open(file, &options) {
        Ok(d) => d,
        Err(e) => return vec![format!("open: {e}")],
    };
    let count = expected.len() as u64;
    if dec.info().frame_count as u64 != count {
        found.push(format!("{} of {count} counted", dec.info().frame_count));
    }
    let mut played = Vec::new();
    loop {
        match dec.next_frame() {
            Ok(Some(f)) if f.frame_number == played.len() as u64 => played.push(shown(&f)),
            Ok(Some(f)) => break found.push(format!("played: {} came as {}", played.len(), f.frame_number)),
            Ok(None) => break,
            Err(e) => break found.push(format!("played: {e}")),
        }
    }
    if played != expected {
        let at = played.iter().zip(expected).position(|(a, b)| a != b);
        found.push(format!("played: {} of {count}, first wrong {at:?}", played.len()));
    }
    // From here on with the index out of the cache.
    dec = VideoDecoder::open(file, &options).unwrap();
    assert!(dec.index().cached);
    let count = dec.info().frame_count as u64;
    let mut rng = tm::Rng::new(count);
    let mut bad = |how: &str, n: u64, got: splice_media::Result<Option<VideoFrame>>| {
        let got = got.map(|f| f.map(|f| (f.frame_number, shown(&f)))).map_err(|e| e.to_string());
        let right = expected.get(n as usize).map(|&e| (n, e));
        if got != Ok(right) {
            found.push(format!("{how} {n}: {got:?}, not {right:?}"));
        }
    };
    for _ in 0..40 {
        let n = rng.below(count);
        bad("sought", n, dec.seek_frame(n).map(Some));
        for k in 1..=rng.below(3) {
            bad("after a seek", n + k, dec.next_frame());
        }
    }
    for n in (0..count).rev() {
        bad("stepped back to", n, dec.seek_frame(n).map(Some));
    }
    for (k, &want) in seen.iter().enumerate() {
        let got = dec.seek_model_time(Time::from_secs_f64(k as f64 / 25.0 + 0.0005).unwrap()).map(|f| shown(&f));
        if got.as_ref().ok() != Some(&want) {
            found.push(format!("at {k}/25 s: {got:?}, FFmpeg {want}"));
        }
    }
    let ahead = ReadAhead::for_decoder(splice_media::readahead::Owned(dec), FrameCache::new(1 << 20), 4).unwrap();
    let run = ahead.play(count - 1, Direction::Reverse, 1);
    for n in (0..count).rev() {
        let got = ahead.wait(run, n, Duration::from_secs(20)).map(|f| shown(&f));
        if got != expected.get(n as usize).copied() {
            found.push(format!("reversed {n}: {got:?}"));
        }
    }
    found
}

struct Codec {
    name: &'static str,
    /// The encoder, then its arguments.
    args: &'static [&'static str],
    containers: &'static [&'static str],
}

const CODECS: &[Codec] = &[
    Codec {
        name: "ProRes",
        args: &["prores_ks", "-pix_fmt", "yuv422p10le"],
        containers: &["mkv", "mov", "frag.mov", "mxf", "avi", "cut.avi"],
    },
    Codec {
        name: "DNxHR",
        args: &["dnxhd", "-profile:v", "dnxhr_sq", "-pix_fmt", "yuv422p"],
        containers: &["mkv", "mov", "frag.mov", "mxf", "avi"],
    },
    Codec {
        name: "MJPEG",
        args: &["mjpeg", "-q:v", "2", "-pix_fmt", "yuvj420p"],
        containers: &["mkv", "mov", "frag.mov", "avi", "cut.avi"],
    },
    Codec { name: "FFV1", args: &["ffv1", "-g", "10"], containers: &["mkv", "avi", "mov"] },
    Codec { name: "PNG", args: &["png"], containers: &["mkv", "mov", "avi"] },
    Codec { name: "raw", args: &["rawvideo", "-pix_fmt", "uyvy422"], containers: &["mkv", "mov", "avi"] },
    Codec {
        name: "H.264 all key",
        args: &["libx264", "-g", "1", "-pix_fmt", "yuv420p"],
        containers: &["mkv", "mov", "frag.mov", "avi", "ts", "mxf"],
    },
    Codec {
        name: "HEVC all key",
        args: &["libx265", "-pix_fmt", "yuv420p", "-x265-params", "log-level=none:keyint=1"],
        containers: &["mkv", "mov", "ts"],
    },
    Codec {
        name: "H.264 no B",
        args: &["libx264", "-g", "12", "-bf", "0", "-sc_threshold", "0", "-pix_fmt", "yuv420p"],
        containers: &["mkv", "mov", "frag.mov", "avi", "ts", "mxf"],
    },
    Codec {
        name: "H.264 closed",
        args: &["libx264", "-g", "12", "-bf", "2", "-sc_threshold", "0", "-pix_fmt", "yuv420p"],
        containers: &["mkv", "mov", "frag.mov", "avi", "ts", "mxf"],
    },
    Codec {
        name: "H.264 open",
        args: &[
            "libx264",
            "-g",
            "12",
            "-bf",
            "2",
            "-sc_threshold",
            "0",
            "-pix_fmt",
            "yuv420p",
            "-x264-params",
            "open-gop=1",
        ],
        containers: &["mkv", "mov", "frag.mov", "avi", "ts", "mxf"],
    },
    Codec {
        name: "HEVC open",
        args: &[
            "libx265",
            "-pix_fmt",
            "yuv420p",
            "-x265-params",
            "log-level=none:keyint=12:min-keyint=12:bframes=3:open-gop=1",
        ],
        containers: &["mkv", "mov", "frag.mov", "ts"],
    },
    Codec {
        name: "MPEG-2 open",
        args: &["mpeg2video", "-q:v", "2", "-bf", "2", "-g", "12", "-pix_fmt", "yuv420p"],
        containers: &["mkv", "mov", "avi", "ts", "mxf"],
    },
    Codec {
        name: "MPEG-4 B",
        args: &["mpeg4", "-q:v", "2", "-bf", "2", "-g", "12", "-pix_fmt", "yuv420p"],
        containers: &["mkv", "mov", "avi"],
    },
    Codec {
        name: "VP8",
        args: &["libvpx", "-g", "20", "-b:v", "2M", "-pix_fmt", "yuv420p"],
        containers: &["mkv", "webm", "avi"],
    },
    Codec {
        name: "VP8 hidden",
        args: &[
            "libvpx",
            "-auto-alt-ref",
            "1",
            "-lag-in-frames",
            "16",
            "-arnr-maxframes",
            "5",
            "-g",
            "30",
            "-b:v",
            "300k",
            "-pix_fmt",
            "yuv420p",
            "-pass",
            "2",
        ],
        containers: &["mkv", "webm"],
    },
    Codec {
        name: "VP9",
        args: &["libvpx-vp9", "-g", "20", "-deadline", "realtime", "-pix_fmt", "yuv420p"],
        containers: &["mkv", "webm", "mp4"],
    },
    Codec {
        name: "VP9 hidden",
        args: &[
            "libvpx-vp9",
            "-auto-alt-ref",
            "1",
            "-lag-in-frames",
            "16",
            "-g",
            "30",
            "-b:v",
            "300k",
            "-pix_fmt",
            "yuv420p",
            "-pass",
            "2",
        ],
        containers: &["mkv", "webm"],
    },
    Codec {
        name: "AV1",
        args: &["libsvtav1", "-preset", "10", "-g", "20", "-pix_fmt", "yuv420p"],
        containers: &["mkv", "webm", "mp4"],
    },
];

/// Makes the file for a line of the table, and says which numbers it has and which FFmpeg shows at
/// each 25th of a second. `None`: the container cannot have it.
fn make(dir: &Path, codec: &Codec, container: &str, timing: &str) -> Option<(Vec<u64>, Vec<u64>, PathBuf)> {
    let name = format!("{}-{timing}", codec.name).replace([' ', '.'], "-");
    // (FFmpeg's MPEG encoders take no two pictures at one time. MJPEG's is one of them: it takes them
    // only when two of its threads happen to have one each.)
    if timing == "one time" && (codec.name.contains("MPEG-") || codec.name == "MJPEG") {
        return None;
    }
    let file = dir.join(format!("{name}.{container}"));
    let mut args = vec!["-c:v"];
    args.extend(codec.args);
    let log = dir.join(format!("{name}-{container}-log")).to_string_lossy().into_owned();
    let two = args.contains(&"2") && args.contains(&"-pass");
    if two {
        args.extend(["-passlogfile", &log]);
    }
    let extra: Vec<&str> = match container {
        "frag.mov" => vec!["-movflags", "frag_keyframe+dash+global_sidx", "-frag_duration", "400000"],
        "mkv" | "webm" | "avi" | "mxf" => vec![],
        // (Two pictures in one 25th of a second take a finer clock.)
        _ if timing == "one time" => vec!["-enc_time_base", "1:90000"],
        _ => vec![],
    };
    // Pictures 10 and 11 at one time, and 23, 24 and 25.
    let pts = (timing == "one time").then_some("(N-gte(N,11)-gte(N,24)-gte(N,25)+0.1)/25");
    let encode = |to: &Path, args: &[&str]| {
        let spec =
            tm::Numbered { rate: "25", seconds: FRAMES as f64 / 25.0, codec: args, pts, extra: &extra, alpha: None };
        tm::numbered(to, &spec);
    };
    if two {
        let first: Vec<&str> =
            args.iter().enumerate().map(|(i, a)| if i > 0 && args[i - 1] == "-pass" { "1" } else { a }).collect();
        encode(&file, &first);
    }
    encode(&file, &args);
    let all = 0..FRAMES;
    match (timing, container) {
        // The end of it, with the index, was never written.
        ("ordinary", "cut.avi") => {
            // (From the 36th picture on.)
            let read = tm::ffprobe_json(&["-show_entries", "packet=pos", file.to_str().unwrap()]);
            let place = read.split("\"pos\": \"").nth(36 + 1).and_then(|t| t.split('"').next()).unwrap();
            let short = std::fs::File::options().write(true).open(&file).unwrap();
            short.set_len(place.parse().unwrap()).unwrap();
            Some(((0..36).collect(), filtered(&file), file))
        }
        // As other writers have it: a picture that is not shown has a time of its own.
        ("ordinary", "webm") if codec.name == "VP8 hidden" => {
            let apart = dir.join(format!("{name}-apart.webm"));
            let (from, to) = (file.to_str().unwrap(), apart.to_str().unwrap());
            tm::ffmpeg(&["-i", from, "-c", "copy", "-bsf:v", "setts=ts=if(eq(PTS\\,NEXT_PTS)\\,PTS-9\\,PTS)", to]);
            let read = tm::ffprobe_json(&["-show_entries", "packet=pts", to]);
            let mut times: Vec<&str> = read.split("\"pts\": ").skip(1).collect();
            times.dedup();
            assert!(times.len() as u64 > FRAMES, "none is hidden");
            Some((all.collect(), filtered(&apart), apart))
        }
        // (FFmpeg's MXF writer leaves out that H.264's pictures are reordered, and its filter shows
        // them where they are decoded.)
        ("ordinary", "mxf") if codec.name.starts_with("H.264") => Some((all.clone().collect(), all.collect(), file)),
        ("ordinary", _) => Some((all.collect(), filtered(&file), file)),
        // (Where the clock is finer the muxer can keep them a tick apart: then they are three more.)
        ("one time", "mkv" | "webm" | "mov" | "mp4" | "ts") => {
            let read = tm::ffprobe_json(&["-show_entries", "frame=pts_time", file.to_str().unwrap()]);
            let times: Vec<&str> =
                read.split("\"pts_time\": \"").skip(1).map(|t| t.split('"').next().unwrap()).collect();
            assert_eq!(times.len() as u64, FRAMES);
            let expected = all.filter(|&n| times.get(n as usize + 1) != Some(&times[n as usize])).collect();
            // (The `ffmpeg` program goes over to the packets' decoding times once two pictures had
            // one time, and can be a picture off from there on: by the pictures' own, then.)
            let times: Vec<f64> = times.iter().map(|t| t.parse().unwrap()).collect();
            let at = |k: u64| (0..FRAMES).rfind(|&n| times[n as usize] - times[0] < k as f64 / 25.0 + 0.0005);
            let last = ((times[FRAMES as usize - 1] - times[0]) * 25.0).round() as u64;
            Some((expected, (0..=last).filter_map(at).collect(), file))
        }
        ("before zero", "mkv" | "webm") => {
            let cut = dir.join(format!("{name}-cut.{container}"));
            let (from, to) = (file.to_str().unwrap(), cut.to_str().unwrap());
            tm::ffmpeg(&["-itsoffset", "-1", "-i", from, "-c", "copy", "-avoid_negative_ts", "disabled", to]);
            // (FFmpeg gives pictures without a time no place, or a wrong one: before the cut, then.)
            Some((all.collect(), filtered(&file), cut))
        }
        // An edit that begins between two keyframes: the pictures before it are only decoded.
        ("before zero", "mov" | "mp4") => {
            let cut = dir.join(format!("{name}-cut.{container}"));
            let (from, to) = (file.to_str().unwrap(), cut.to_str().unwrap());
            tm::ffmpeg(&["-ss", "1", "-i", from, "-c", "copy", to]);
            Some((all.skip(25).collect(), filtered(&cut), cut))
        }
        _ => None,
    }
}

#[test]
fn a_picture_has_one_number_however_it_is_come_to() {
    let dir = tm::scratch("numbering");
    let cache = Arc::new(IndexCache::new(dir.join("index")));
    let mut lines: Vec<(&Codec, &str, &str)> = Vec::new();
    for codec in CODECS {
        if !tm::has_encoder(codec.args[0]) {
            assert!(std::env::var_os("SPLICE_TEST_REQUIRE_ALL").is_none(), "test ffmpeg lacks {}", codec.args[0]);
            continue;
        }
        for container in codec.containers {
            lines.extend(["ordinary", "before zero", "one time"].map(|t| (codec, *container, t)));
        }
    }
    let (next, results) = (AtomicUsize::new(0), Mutex::new(Vec::new()));
    let work = || {
        while let Some(&(codec, container, timing)) = lines.get(next.fetch_add(1, Ordering::Relaxed)) {
            let what = format!("{} in {container}, {timing}", codec.name);
            let line = std::panic::catch_unwind(|| {
                let (expected, seen, file) = make(&dir, codec, container, timing)?;
                let found = wrong(&file, &expected, &seen, &cache);
                let _ = std::fs::remove_file(&file);
                Some(found)
            });
            // (What was wrong with one that did not get that far is in the log.)
            if let Some(found) = line.unwrap_or(Some(vec!["not made or read".into()])) {
                results.lock().unwrap().push((what, found));
            }
        }
    };
    std::thread::scope(|s| (0..6).for_each(|_| drop(s.spawn(work))));
    let mut results = results.into_inner().unwrap();
    results.sort();
    let mut bad = Vec::new();
    for (what, found) in &results {
        eprintln!("{} {what}", if found.is_empty() { "right" } else { "WRONG" });
        if let Some(first) = found.first() {
            bad.push(format!("{what}: {} wrong, first {first}", found.len()));
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
    assert!(bad.is_empty(), "of {} lines:\n{}", results.len(), bad.join("\n"));
}
