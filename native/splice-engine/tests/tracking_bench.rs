//! What tracking costs: UHD files as cameras write them, followed forwards and backwards, and what
//! a frame of three graded UHD layers takes meanwhile. Not run by default:
//!
//! ```sh
//! SPLICE_GPU=software cargo test -p splice-engine --release --test tracking_bench -- --ignored --nocapture
//! ```

mod common;

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde_json::json;
use splice_engine::plan::Strictness;
use splice_engine::track::{self, Go, Way};
use splice_engine::{Engine, EngineOptions};
use splice_media::{VideoDecoder, VideoOptions};
use splice_model::Project;
use splice_model::track::Target;
use splice_testmedia::{self as tm, Moving, moving};

const FRAMES: usize = 72;

#[test]
#[ignore = "a measurement"]
fn how_fast_uhd_is_followed() {
    let dir = std::env::var_os("SPLICE_BENCH_DIR").map_or_else(|| tm::scratch("track-bench"), Into::into);
    let path = |t: f64| [900.0 + 20.0 * t, 1000.0 + 60.0 * (t * 0.2).sin(), 1.0 + 0.002 * t, 0.002 * t];
    let h264 = "-c:v libx264 -preset veryfast -b:v 100M -maxrate 110M -bufsize 50M -pix_fmt yuv420p -g 24";
    let h265 = "-c:v libx265 -preset ultrafast -b:v 100M -pix_fmt yuv420p10le -g 24 -x265-params log-level=error";
    let prores = "-c:v prores_ks -profile:v 3 -pix_fmt yuv422p10le";
    for (name, codec) in [("h264.mp4", h264), ("h265 10 bit.mp4", h265), ("prores 422 hq.mov", prores)] {
        let file = dir.join(name);
        if !file.exists() {
            let scene = Moving {
                width: 3840,
                height: 2160,
                frames: FRAMES,
                radius: 300.0,
                noise: 0.02,
                thing: &path,
                ..Default::default()
            };
            moving(&file, &scene, &codec.split(' ').collect::<Vec<_>>());
        }
        let options = VideoOptions { threads: Some(VideoOptions::threads_for(2)), ..Default::default() };
        let mut decoder = VideoDecoder::open(&file, &options).unwrap();
        decoder.seek_frame(24).unwrap();
        let start = Instant::now();
        let read = std::iter::from_fn(|| decoder.next_frame().unwrap()).count();
        println!("{name}: decoding alone {:.0} a second", read as f64 / start.elapsed().as_secs_f64());
        for (what, size, way) in [
            ("a face's size", 1.0, Way::Forward),
            ("half the picture", 3.2, Way::Forward),
            ("a face's size", 1.0, Way::Backward),
        ] {
            let side = 540.0 * size;
            let at = path(if way == Way::Forward { 24.0 } else { 71.0 });
            let window = json!({"shape": "ellipse", "x": at[0] / 38.4, "y": at[1] / 21.6, "width": side / 38.4, "height": side / 21.6});
            let clip = json!([{"id": "c", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 3, "in": 0,
                "effects": {"masks": [window]}}]);
            let p = project(&file, clip);
            let job =
                track::prepare(&p, "c", Target::Mask(0), if way == Way::Forward { 24 } else { 71 }, way, None, None)
                    .unwrap();
            let (start, mut first) = (Instant::now(), None);
            let found = track::run(&job, &file, None, &mut |done, _| {
                first = first.or((done > 0).then(|| start.elapsed()));
                Go::On
            });
            let (all, found) = (start.elapsed().as_secs_f64(), found.unwrap());
            let first = first.unwrap_or_default().as_secs_f64();
            let frames = found.frames as f64;
            println!(
                "{name}, {what}, {way:?}: {frames} frames in {all:.2} s, {:.0} a second; {:.0} after the first, \
                 which took {first:.2} s; lost {:?}",
                (frames - 1.0) / all,
                (frames - 2.0) / (all - first),
                found.on.or(found.back),
            );
        }
    }
    playing_beside_it(&dir);
}

/// A UHD file read as playback reads it, and a UHD frame of three graded layers drawn: alone, and
/// while something is tracked.
fn playing_beside_it(dir: &Path) {
    let file = dir.join("h264.mp4");
    let gpu = common::gpu().unwrap();
    let grade = json!({"exposure": 0.2, "contrast": 110, "grade": {"gain": [1.05, 1, 0.97, 1]}});
    let layer = |i: usize| {
        json!({"id": format!("c{i}"), "mediaId": "m", "type": "video", "track": i + 1, "start": 0,
        "duration": 3, "in": 0, "opacity": 60, "color": grade})
    };
    let p = project(&file, json!([layer(0), layer(1), layer(2)]));
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let mut measure = |what: &str| {
        let options = VideoOptions { threads: Some(VideoOptions::threads_for(2)), ..Default::default() };
        let mut decoder = VideoDecoder::open(&file, &options).unwrap();
        let start = Instant::now();
        let read = std::iter::from_fn(|| decoder.next_frame().unwrap()).count();
        let decoding = read as f64 / start.elapsed().as_secs_f64();
        let mut times: Vec<f64> = (0..15)
            .map(|_| {
                let start = Instant::now();
                let tex = e.render_frame(&gpu, &p, 30, 3840, 2160, Strictness::Monitor).unwrap().0;
                splice_render::read_texture(&gpu, &tex).unwrap();
                start.elapsed().as_secs_f64() * 1000.0
            })
            .collect();
        times.sort_by(f64::total_cmp);
        println!("{what}: decoding {decoding:.0} a second; three graded layers in {:.0} ms", times[7]);
    };
    measure("alone");
    let window = json!({"shape": "ellipse", "x": 23.4, "y": 46.3, "width": 14, "height": 25});
    let clip = json!([{"id": "c", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 3, "in": 0,
        "effects": {"masks": [window]}}]);
    let job = track::prepare(&project(&file, clip), "c", Target::Mask(0), 0, Way::Forward, None, None).unwrap();
    let over = AtomicBool::new(false);
    std::thread::scope(|s| {
        s.spawn(|| {
            while !over.load(Ordering::Relaxed) {
                let t = track::Tracking::start(job.clone(), file.clone(), None).unwrap();
                while t.take().is_none() && !over.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(5));
                }
                t.cancel();
            }
        });
        measure("while tracking");
        over.store(true, Ordering::Relaxed);
    });
    measure("alone again");
}

fn project(file: &Path, clips: serde_json::Value) -> Project {
    let p = json!({"name": "s", "width": 3840, "height": 2160, "fps": 24, "clips": clips,
        "media": [{"id": "m", "name": "m", "src": file, "type": "video", "duration": 3}]});
    splice_model::migrate::open_any(&p.to_string()).unwrap().project
}
