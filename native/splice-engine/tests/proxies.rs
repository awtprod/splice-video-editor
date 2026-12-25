//! A proxy in place of its original: the same picture for every frame of a timeline, whatever the
//! original's file is like and whatever is done to the clip, and the same colour whatever the
//! project says of it.

mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{Value, json};
use splice_engine::{Engine, EngineOptions, SequenceId};
use splice_media::proxy;
use splice_model::Project;
use splice_render::{Compositor, Gpu};
use splice_testmedia::{self as tm, Numbered};

const H264: &[&str] =
    &["-c:v", "libx264", "-preset", "veryfast", "-crf", "10", "-bf", "3", "-g", "24", "-pix_fmt", "yuv420p"];

fn s(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

fn project(value: Value) -> Project {
    splice_model::migrate::open_any(&value.to_string()).expect("project opens").project
}

fn proxy_of(original: &Path, halvings: u8) -> PathBuf {
    let dest = original.with_file_name(proxy::name(original, halvings).unwrap());
    assert!(proxy::make(original, &dest, halvings, 2, &mut |_, _| true).expect("a proxy is made"));
    dest
}

/// An engine for which every media item is this file.
fn engine(gpu: &Gpu, file: &Path) -> Engine {
    let file = file.to_path_buf();
    let resolver: splice_engine::MediaResolver = Arc::new(move |_: &splice_model::schema::Media| Some(file.clone()));
    Engine::new(gpu, EngineOptions { resolver: Some(resolver), ..Default::default() })
}

/// Files that start, count and store their frames in every way the brief of a proxy names.
fn files(dir: &Path) -> Vec<(&'static str, PathBuf)> {
    let n = |name: &str, rate: &str, codec: &[&str], pts: Option<&str>| {
        tm::numbered(&dir.join(name), &Numbered { rate, seconds: 5.0, codec, pts, ..Default::default() })
    };
    let plain = n("b.mp4", "24", H264, None);
    let ts = n("ts.ts", "25", H264, None);
    let mxf = ["-c:v", "mpeg2video", "-q:v", "2", "-g", "12", "-bf", "2", "-pix_fmt", "yuv422p"];
    let mut all = vec![
        ("23.976 fps", n("23.mov", "24000/1001", H264, None)),
        ("29.97 fps", n("29.mov", "30000/1001", H264, None)),
        ("59.94 fps", n("59.mov", "60000/1001", H264, None)),
        ("variable frame rate", n("vfr.mkv", "24", H264, Some("(N+floor(N/3)+7*gte(N\\,20))/24"))),
        ("MXF", n("m.mxf", "30000/1001", &mxf, None)),
    ];
    let sine = |d: &'static str| ["-f", "lavfi", "-i", d];
    let maps = ["-map", "0:v", "-map", "1:a", "-c:v", "copy", "-c:a", "aac"];
    // The sound starts before the picture, by whole frames and by parts of one.
    for (what, from, by, name) in [
        ("sound 0.5 s first, MOV", &plain, "0.5", "first.mov"),
        ("sound 0.21 s first, MKV", &plain, "0.21", "first.mkv"),
        ("sound 80 ms first, MPEG-TS", &ts, "0.08", "first.ts"),
        ("sound 0.5 s first, MPEG-TS", &ts, "0.5", "later.ts"),
    ] {
        let (input, out) = (s(from), dir.join(name));
        let args = [&["-itsoffset", by, "-i", &input], &sine("sine=f=440:d=5.5")[..], &maps[..], &[&s(&out)]];
        tm::ffmpeg(&args.concat());
        all.push((what, out));
    }
    let out = dir.join("last.mov");
    let (input, late) = (s(&plain), ["-itsoffset", "0.4"]);
    tm::ffmpeg(&[&["-i", &input], &late[..], &sine("sine=f=440:d=4"), &maps[..], &[&s(&out)]].concat());
    all.push(("picture first, MOV", out));
    // An edit list that leaves out what precedes the cut in its group of pictures.
    let cut = dir.join("edit.mp4");
    tm::ffmpeg(&["-ss", "0.9", "-i", &input, "-c", "copy", &s(&cut)]);
    all.push(("edit list", cut));
    all.push(("MPEG-TS, no sound", ts));
    all
}

/// Clips of the whole file's ways of being used, one after another.
fn timeline(file: &Path, fps: Value) -> Project {
    let mut at = 0.0;
    let mut clips = Vec::new();
    for (i, (from, dur, more)) in [
        // From the very start, trimmed at both ends off the frames' own times, and the file's end.
        (0.0, 0.7, json!({})),
        (1.217, 0.4, json!({})),
        (3.7, 0.7, json!({})),
        (1.0, 0.5, json!({"reverse": true})),
        (0.31, 0.4, json!({"reverse": true, "speed": 2.0})),
        (0.5, 0.4, json!({"speed": 0.37})),
        (0.3, 0.8, json!({"keyframes": {"speed": [{"time": 0, "value": 0.5}, {"time": 0.6, "value": 3.0}]}})),
    ]
    .into_iter()
    .enumerate()
    {
        let mut c = json!({"id": format!("c{i}"), "mediaId": "m", "type": "video", "track": 1, "start": at,
            "duration": dur, "in": from});
        c.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        clips.push(c);
        at += dur;
    }
    project(json!({"name": "t", "width": 256, "height": 128, "fps": fps,
        "media": [{"id": "m", "name": "m", "src": s(file), "type": "video", "duration": 5}], "clips": clips}))
}

/// The picture number a 256×128 monitor target (linear light) shows.
fn index(gpu: &Gpu, t: &wgpu::Texture) -> u64 {
    let px = splice_render::read_texture(gpu, t).expect("read back").2;
    tm::read_index(|x, y| {
        let v = f64::from(px[((y * 256 + x) * 4) as usize]);
        (if v < 0.018 { v * 4.5 } else { 1.099 * v.powf(0.45) - 0.099 }) * 219.0 + 16.0
    })
}

#[test]
fn a_proxy_shows_the_same_picture_at_every_frame_of_a_timeline() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("proxy-pictures");
    let target = Compositor::target(&gpu, 256, 128).unwrap();
    let mut wrong = Vec::new();
    for (i, (what, file)) in files(&dir).into_iter().enumerate() {
        let made = proxy_of(&file, 1);
        let (mut a, mut b) = (engine(&gpu, &file), engine(&gpu, &made));
        for fps in [json!(24), json!(29.97)] {
            let p = timeline(&file, fps.clone());
            let total = splice_engine::plan::timeline_frames(&p) as i64;
            assert!(total > 80, "{total}");
            let mut seen = std::collections::HashSet::new();
            for f in 0..total {
                let show = |e: &mut Engine| {
                    let r = e.render(&gpu, &p, &SequenceId::Main, p.frame_rate.frames(f), &target).unwrap();
                    // (Two where a cut is between two frames: the later one is on top.)
                    let n: Vec<u64> = r.sources.iter().map(|s| s.2).collect();
                    // (The number on the picture itself now and then: reading it back takes long.)
                    let seen = ((f + i as i64) % 7 == 0).then(|| index(&gpu, &target));
                    (n, seen)
                };
                let (x, y) = (show(&mut a), show(&mut b));
                seen.extend(x.0.clone());
                if x != y {
                    wrong.push(format!("{what} at {fps} fps, frame {f}: {y:?} for {x:?}"));
                }
            }
            assert!(seen.len() > 30 && seen.contains(&0), "{what}: {} pictures", seen.len());
        }
        let _ = (std::fs::remove_file(&made), std::fs::remove_file(&file));
    }
    assert!(wrong.is_empty(), "{} of them: {:#?}", wrong.len(), &wrong[..wrong.len().min(12)]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// What was only guessed of the original is only guessed of the proxy: whatever a project says of
/// an untagged clip means the same for both, and so does what it says over a tag.
#[test]
fn a_proxy_has_the_originals_colour_whatever_the_project_says() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("proxy-said");
    let target = Compositor::target(&gpu, 256, 128).unwrap();
    // The items' colour fields, as projects of the reference application have them.
    // The items' input colour, too (read by versions of the engine that know it).
    let input = |space: &str, full: bool| json!({"inputColor": {"space": space, "fullRange": full}});
    let said = [
        json!({}),
        json!({"colorMatrix": "bt601"}),
        json!({"colorMatrixOverride": "bt601"}),
        input("sony-slog3-cine", false),
        input("sony-slog3-cine", true),
        input("hlg", false),
        input("rec709", true),
    ];
    let limited = ["-c:v", "libx264", "-qp", "0", "-pix_fmt", "yuv420p"];
    let full = ["-c:v", "libx264", "-qp", "0", "-pix_fmt", "yuvj420p"];
    for (name, codec, tags) in [
        ("untagged HD", &limited, &[][..]),
        ("untagged HD, full range", &full, &[]),
        ("tagged", &limited, &["-colorspace", "bt709", "-color_primaries", "bt709", "-color_trc", "bt709"]),
        ("240M", &limited, &["-colorspace", "smpte240m"]),
        ("untagged R'G'B'", &["-c:v", "png", "-pix_fmt", "rgb24", "-an", "-y"], &[]),
    ] {
        let file = dir.join(format!("{}.mov", name.replace([' ', ',', '\''], "")));
        let source = "color=c=0xC04020:s=1280x720:r=24:d=0.5,format=rgb24";
        tm::ffmpeg(&[&["-f", "lavfi", "-i", source], &codec[..], tags, &[&s(&file)]].concat());
        let made = proxy_of(&file, 1);
        for extra in &said {
            // (That one is written for tagged Y'CbCr alone.)
            if name.contains("R'") && extra.get("colorMatrixOverride").is_some() {
                continue;
            }
            let mut media = json!({"id": "m", "name": "m", "src": s(&file), "type": "video", "duration": 0.5});
            media.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            // (Graded: what a project says over a tag is for the grade.)
            let p = project(json!({"name": "t", "width": 1280, "height": 720, "fps": 24, "media": [media],
                "clips": [{"id": "c", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 0.5,
                    "in": 0, "color": {"exposure": 0.2}}]}));
            let colour = |file: &Path| {
                let mut e = engine(&gpu, file);
                e.render(&gpu, &p, &SequenceId::Main, p.frame_rate.frames(2), &target).unwrap();
                let px = splice_render::read_texture(&gpu, &target).unwrap().2;
                [0, 1, 2].map(|c| px[(64 * 256 + 128) * 4 + c])
            };
            let (a, b) = (colour(&file), colour(&made));
            assert!(a.iter().zip(&b).all(|(x, y)| (x - y).abs() < 0.006), "{name}, {extra}: {a:?} became {b:?}");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}
