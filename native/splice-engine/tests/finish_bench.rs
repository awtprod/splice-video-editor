//! What blur, sharpening, grain and a hidden selection cost: a UHD frame of one graded layer, drawn
//! again and again (the source frame is decoded and uploaded once). Not run by default:
//!
//! ```sh
//! SPLICE_GPU=software cargo test -p splice-engine --release --test finish_bench -- --ignored --nocapture
//! ```

mod common;

use std::time::Instant;

use serde_json::{Value, json};
use splice_engine::plan::Strictness;
use splice_engine::{Engine, EngineOptions};
use splice_testmedia as tm;

fn hiding(field: &str, amount: f64) -> Value {
    json!({"color": {"exposure": 0.2, "secondaries": [{"id": 1, "correction": {field: amount},
        "window": {"shape": "ellipse", "x": 40, "y": 40, "width": 15, "height": 25, "feather": 5}}]}})
}

#[test]
#[ignore = "a measurement: run with --ignored"]
fn one_uhd_layer() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("finish-bench");
    let f = dir.join("uhd.mkv");
    let picture = "testsrc2=s=3840x2160:r=24:d=1";
    let args = ["-f", "lavfi", "-i", picture, "-frames:v", "2", "-pix_fmt", "yuv422p10le", "-c:v", "ffv1"];
    tm::ffmpeg(&[&args[..], &[f.to_str().unwrap()]].concat());
    let blur = |amount: f64| json!({"finish": {"blur": {"amount": amount}}});
    let cases = [
        ("none", json!({})),
        (
            "amounts of zero",
            json!({"finish": {"blur": {"amount": 0}, "sharpen": {"amount": 0}, "grain": {"amount": 0}}}),
        ),
        ("blur 0.1 %", blur(0.1)),
        ("blur 1 %", blur(1.0)),
        ("blur 5 %", blur(5.0)),
        ("blur 25 %", blur(25.0)),
        ("sharpen", json!({"finish": {"sharpen": {"amount": 100}}})),
        ("grain", json!({"finish": {"grain": {"amount": 30}}})),
        ("all three", json!({"finish": {"blur": {"amount": 1}, "sharpen": {"amount": 100}, "grain": {"amount": 30}}})),
        ("flip", json!({"finish": {"flip": {"horizontal": true}}})),
        ("lens correction", json!({"finish": {"lens": {"amount": 40}}})),
        ("luma key", json!({"finish": {"lumaKey": {"low": 20}}})),
        ("mosaic", json!({"finish": {"mosaic": {"amount": 4}}})),
        ("glow 3 %", json!({"finish": {"glow": {"amount": 80, "size": 3}}})),
        ("glow 25 %", json!({"finish": {"glow": {"amount": 80, "size": 25}}})),
        ("vignette", json!({"finish": {"vignette": {"amount": -50}}})),
        ("shadow", json!({"transform": {"scale": 80}, "finish": {"shadow": {"opacity": 60, "blur": 2}}})),
        ("mosaic in a window", hiding("mosaic", 4.0)),
        ("blur in a window", hiding("blur", 4.0)),
    ];
    for (w, h) in [(3840, 2160), (960, 540)] {
        for (name, more) in &cases {
            let mut clip = json!({"id": "c", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 1,
                "in": 0, "color": {"exposure": 0.2}});
            clip.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            let p = json!({"name": "b", "width": 3840, "height": 2160, "fps": 24, "clips": [clip],
                "media": [{"id": "m", "name": "m", "src": f, "type": "video", "duration": 1}]});
            let p = splice_model::migrate::open_any(&p.to_string()).expect("opens").project;
            let mut e = Engine::new(&gpu, EngineOptions::default());
            let mut ms = Vec::new();
            for i in 0..11 {
                let t = Instant::now();
                let _frame = e.render_frame(&gpu, &p, 0, w, h, Strictness::Monitor).expect("renders");
                let _ = gpu.device.poll(splice_render::wgpu::PollType::Wait { submission_index: None, timeout: None });
                if i >= 3 {
                    ms.push(t.elapsed().as_secs_f64() * 1e3);
                }
            }
            ms.sort_by(f64::total_cmp);
            println!("{w}x{h} | {name:20} | min {:6.1} ms | median {:6.1} ms", ms[0], ms[ms.len() / 2]);
        }
    }
}
