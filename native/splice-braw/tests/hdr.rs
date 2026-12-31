//! `.braw` clips in an HDR sequence, through the engine and the real bridge with the stand-in library:
//! light is what the settings say it is, whatever curve the library was asked for.
#![cfg(any(windows, target_os = "linux"))]

#[path = "../../splice-engine/tests/common/mod.rs"]
mod common;
mod support;

use serde_json::{Value, json};
use splice_braw_standin::{ClipFile, Release};
use splice_engine::plan::Strictness;
use splice_engine::{Engine, EngineOptions};
use splice_model::camera_raw::TRANSFORM;
use support::inside;

/// Display light of a PQ signal, in cd/m² (SMPTE ST 2084).
fn nits(v: f32) -> f64 {
    let (m1, m2) = (2610.0 / 16384.0, 2523.0 / 32.0);
    let (c1, c2, c3) = (3424.0 / 4096.0, 2413.0 / 128.0, 2392.0 / 128.0);
    let p = f64::from(v).powf(1.0 / m2);
    10000.0 * ((p - c1).max(0.0) / (c2 - c3 * p)).powf(1.0 / m1)
}

/// 18 % grey is 23.8 cd/m² in PQ, as linear light and as Film Gen 5 alike, on the monitor and in an
/// export, in a nest too; in HLG the two are the same as well.
#[test]
fn the_library_s_linear_light_is_the_scene_s() {
    inside("the_library_s_linear_light_is_the_scene_s", Release::Six, |d| {
        let Some(gpu) = common::gpu() else { return };
        // (The stand-in's top band says the ISO as a number of 65535: 18 % as light, and in Film Gen 5.)
        let file = |name: &str, iso| {
            let f = d.join(name);
            ClipFile { iso, ..ClipFile::default() }.write(&f);
            f
        };
        let film = (0.18f64 + 0.005_494_072_4).ln() * 0.086_928_76 + 0.530_013_34;
        let (linear, log) = (file("linear.braw", 11_796), file("log.braw", (film * 65535.0).round() as u32));
        let sequence = |media: Value, clip: Value| json!({"name": "p", "width": 320, "height": 180, "fps": 24, "media": [media], "clips": [clip]});
        let clip = json!({"id": "c", "mediaId": "a", "type": "video", "track": 1, "start": 0, "duration": 1, "in": 0});
        for signal in [splice_render::SignalCurve::Pq, splice_render::SignalCurve::Hlg] {
            let mut e = Engine::new(&gpu, EngineOptions::default());
            e.set_program(Some(splice_engine::colour::Program { signal })).unwrap();
            let mut greys = Vec::new();
            for (f, space, gamma) in [
                (&log, "bmd_wide_gamut_gen5", "bmd_film_gen5"),
                (&linear, "rec709", "linear"),
                (&linear, "rec2020", "linear"),
            ] {
                let media = json!({"id": "a", "name": "a", "src": f.to_string_lossy(), "type": "video", "duration": 2,
                    "raw": true, "rawFormat": "braw", "fps": 24, "width": 640, "height": 360});
                let mut c = clip.clone();
                c["rawSettings"] = json!({"colorSpace": space, "gamma": gamma, TRANSFORM: true});
                let flat = sequence(media, c);
                let nest = json!({"id": "a", "name": "n", "src": "", "type": "video", "duration": 1,
                    "nestedSequence": "n", "nestedProject": flat});
                for p in [flat, sequence(nest, clip.clone())] {
                    let p = splice_model::migrate::open_any(&p.to_string()).unwrap().project;
                    for strict in [Strictness::Monitor, Strictness::Export] {
                        let (t, ..) = e.render_frame(&gpu, &p, 3, 320, 180, strict).unwrap();
                        let (_, _, px) = splice_render::read_texture(&gpu, &t).unwrap();
                        greys.push((gamma, px[(10 * 320 + 240) * 4 + 1]));
                    }
                }
            }
            for (gamma, v) in &greys {
                assert!((v - greys[0].1).abs() < 0.003, "{signal:?} {gamma}: {greys:?}");
                let is = nits(*v);
                assert!(signal != splice_render::SignalCurve::Pq || (is - 23.8).abs() < 0.5, "{gamma}: {is} cd/m²");
            }
        }
    });
}
