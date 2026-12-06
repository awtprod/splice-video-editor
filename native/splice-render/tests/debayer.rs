//! The GPU debayer against the CPU developer (itself held to the reference's `raw_bayer.py`
//! in `splice-raw`'s tests): every CFA layout, scale and settings family, and the composite
//! drawing a developed frame like any other RGB source.

use splice_raw::develop::{Develop, Plane, Sensor};
use splice_raw::dng;
use splice_raw::fixtures::{DngSpec, dng_bytes};
use splice_raw::settings::{RawFormat, RawSettings, RawSettingsInput};
use splice_render::debayer::read_developed;
use splice_render::{Converter, Debayer, Linearize, Output};

mod common;

const CASES: [&str; 6] = [
    r#"{}"#,
    r#"{"decodeUsing":"clip","exposure":1.0}"#,
    r#"{"decodeUsing":"clip","kelvin":8500,"tint":60,"highlightRecovery":true}"#,
    r#"{"decodeUsing":"clip","iso":1600,"exposure":-0.5,"gamma":"cinemadng_log"}"#,
    r#"{"gamma":"log3g10","colorSpace":"red_wide_gamut"}"#,
    r#"{"decodeUsing":"clip","kelvin":7200,"tint":10,"gamma":"linear","colorSpace":"rec2020","highlightRecovery":true}"#,
];

/// Largest difference between the GPU's and the CPU's 16-bit output, in 16-bit codes. The GPU
/// computes in 32-bit float, the CPU in 64-bit: a value on a table step's edge can land one
/// step apart (measured on lavapipe: 2).
const TOLERANCE: i32 = 4;

#[test]
fn gpu_debayer_matches_the_cpu_developer() {
    let Some(gpu) = common::gpu() else { return };
    let mut debayer = Debayer::new(&gpu).unwrap();
    let specs = [
        DngSpec { width: 98, height: 66, ..Default::default() },
        DngSpec {
            width: 64,
            height: 48,
            bit_depth: 16,
            cfa: [2, 1, 1, 0],
            black: 300,
            as_shot_neutral: [0.6, 1.0, 0.7],
            ..Default::default()
        },
        DngSpec { width: 64, height: 48, cfa: [1, 0, 2, 1], ..Default::default() },
        DngSpec { width: 66, height: 50, cfa: [1, 2, 0, 1], baseline_exposure: 0.7, ..Default::default() },
    ];
    let mut worst_all = 0;
    for (i, spec) in specs.iter().enumerate() {
        let bytes = dng_bytes(spec);
        let meta = dng::parse(&bytes, "t.dng").unwrap();
        let plane = Plane { width: meta.width, height: meta.height, data: dng::bayer_plane(&bytes, &meta).unwrap() };
        for case in CASES {
            let input: RawSettingsInput = serde_json::from_str(case).unwrap();
            let s = RawSettings::normalize(Some(&input), RawFormat::Cinemadng, None).unwrap();
            for step in [1u32, 2, 4, 8] {
                let d = Develop::new(&Sensor::from(&meta), &s, step, "t.dng").unwrap();
                let cpu = d.develop_cpu(&plane).unwrap();
                let frame = debayer.develop(&gpu, &plane, &d, 0).unwrap();
                assert_eq!((frame.width, frame.height), (d.out_width, d.out_height));
                let out = read_developed(&gpu, &frame).unwrap();
                assert_eq!(out.len(), cpu.len());
                let (mut worst, mut at) = (0, 0);
                for (k, (a, b)) in out.iter().zip(&cpu).enumerate() {
                    let diff = (*a as i32 - *b as i32).abs();
                    if diff > worst {
                        (worst, at) = (diff, k);
                    }
                }
                let over = out.iter().zip(&cpu).filter(|(a, b)| (**a as i32 - **b as i32).abs() > 1).count();
                assert!(
                    worst <= TOLERANCE,
                    "spec {i} {case} step {step}: off by {worst} at sample {at} ({} vs {}); {over} samples over 1",
                    out[at],
                    cpu[at]
                );
                worst_all = worst_all.max(worst);
            }
        }
    }
    eprintln!("GPU vs CPU develop: worst {worst_all} 16-bit codes");
}

/// A developed frame composites as full-range BT.709 R'G'B': the converter's signal output is
/// the developed code / 65535.
#[test]
fn developed_frames_composite_as_rgb_signal() {
    let Some(gpu) = common::gpu() else { return };
    let mut debayer = Debayer::new(&gpu).unwrap();
    let spec = DngSpec { width: 96, height: 64, ..Default::default() };
    let bytes = dng_bytes(&spec);
    let meta = dng::parse(&bytes, "t.dng").unwrap();
    let plane = Plane { width: meta.width, height: meta.height, data: dng::bayer_plane(&bytes, &meta).unwrap() };
    let s = RawSettings::normalize(None, RawFormat::Cinemadng, None).unwrap();
    let d = Develop::new(&Sensor::from(&meta), &s, 2, "t.dng").unwrap();
    let frame = debayer.develop(&gpu, &plane, &d, 0).unwrap();
    let codes = read_developed(&gpu, &frame).unwrap();
    let mut conv = Converter::new(&gpu);
    conv.settings.linearize = Linearize::Scene;
    conv.settings.write_signal = true;
    conv.convert_gpu_frame(&gpu, &frame).unwrap();
    let (w, _h, signal) = conv.read_back(&gpu, Output::Signal).unwrap();
    let (x, y) = (8usize, 24usize);
    for c in 0..3 {
        let want = codes[(y * d.out_width as usize + x) * 3 + c] as f32 / 65535.0;
        let got = signal[(y * w as usize + x) * 4 + c];
        assert!((got - want).abs() < 1.0 / 1024.0, "channel {c}: {got} vs {want}");
    }
}
