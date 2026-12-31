//! What secondary corrections cost: a UHD frame of three graded layers, drawn again and again
//! (the source frame is decoded and uploaded once). Not run by default:
//!
//! ```sh
//! SPLICE_GPU=software cargo test -p splice-engine --release --test secondaries_bench -- --ignored --nocapture
//! ```

mod common;

use std::time::Instant;

use serde_json::{Value, json};
use splice_engine::plan::Strictness;
use splice_engine::{Engine, EngineOptions};
use splice_testmedia as tm;

fn layer(n: usize, more: &Value) -> Value {
    let mut color = json!({"exposure": 0.2, "contrast": 110, "saturation": 115,
        "grade": {"lift": [0.02, 0, -0.02, 0.01], "gain": [1.05, 1, 0.97, 1],
                  "curves": {"master": [[0, 0], [0.4, 0.45], [1, 1]]}, "hueSat": [[0.0, 1.2], [0.33, 0.8], [0.66, 1.1]]}});
    if !more.is_null() {
        color["secondaries"] = more.clone();
    }
    json!({"id": format!("c{n}"), "mediaId": "m", "type": "video", "track": n + 1, "start": 0, "duration": 1, "in": 0,
           "opacity": 60, "color": color})
}

/// One secondary: a colour range in a soft window, with a correction that uses every stage.
fn secondary(i: usize) -> Value {
    json!({"id": i + 1,
        "qualifier": {"hue": {"low": 40.0 * i as f64, "high": 40.0 * i as f64 + 80.0, "soft": 15},
                      "saturation": {"low": 20, "high": 100, "soft": 10}, "luma": {"low": 10, "high": 90, "soft": 10}},
        "window": {"shape": "ellipse", "x": 50, "y": 50, "width": 70, "height": 70, "feather": 10},
        "correction": {"exposure": 0.3, "temperature": 10, "contrast": 110, "saturation": 120, "hue": 8,
                       "lift": [0.01, 0, 0, 0], "gamma": [0, 0.05, 0, 0], "gain": [1.05, 1, 1, 1]}})
}

#[test]
#[ignore = "a measurement: run with --ignored"]
fn three_graded_uhd_layers() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("secondaries-bench");
    let f = dir.join("uhd.mkv");
    tm::ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=s=3840x2160:r=24:d=1",
        "-frames:v",
        "2",
        "-pix_fmt",
        "yuv422p10le",
        "-c:v",
        "ffv1",
        f.to_str().unwrap(),
    ]);
    let counts: Vec<usize> = std::env::var("SPLICE_BENCH_COUNTS")
        .unwrap_or_else(|_| "0,1,2,4,8".into())
        .split(',')
        .filter_map(|n| n.parse().ok())
        .collect();
    for count in counts {
        let more = if count == 0 { Value::Null } else { json!((0..count).map(secondary).collect::<Vec<_>>()) };
        let p = json!({"name": "b", "width": 3840, "height": 2160, "fps": 24,
            "media": [{"id": "m", "name": "m", "src": f, "type": "video", "duration": 1}],
            "clips": (0..3).map(|n| layer(n, &more)).collect::<Vec<_>>()});
        let p = splice_model::migrate::open_any(&p.to_string()).expect("opens").project;
        let mut e = Engine::new(&gpu, EngineOptions::default());
        let mut ms = Vec::new();
        let mut print = 0u64;
        for i in 0..14 {
            let t = Instant::now();
            let (tex, ..) = e.render_frame(&gpu, &p, 0, 3840, 2160, Strictness::Monitor).expect("renders");
            let _ = gpu.device.poll(splice_render::wgpu::PollType::Wait { submission_index: None, timeout: None });
            if i == 0 {
                // The picture's bits (to compare a build with another one).
                let (_, _, px) = splice_render::read_texture(&gpu, &tex).expect("reads");
                print =
                    px.iter().fold(0xcbf29ce484222325, |h, v| (h ^ u64::from(v.to_bits())).wrapping_mul(0x100000001b3));
            }
            if i >= 3 {
                ms.push(t.elapsed().as_secs_f64() * 1e3);
            }
        }
        ms.sort_by(f64::total_cmp);
        println!(
            "{} | {count} secondaries per layer | min {:.1} ms | median {:.1} ms | picture {print:016x} | load {}",
            gpu.summary.name,
            ms[0],
            ms[ms.len() / 2],
            std::fs::read_to_string("/proc/loadavg").unwrap_or_default().trim()
        );
    }
}
