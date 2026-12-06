//! Colour on the GPU against the CPU realisation of the same chain (whose tables
//! `colour_tables.rs` checks against the reference's own): the grade with every control, input
//! and look LUTs (3D and 1D, custom domains, partial intensity), grade keyframes, blend modes,
//! adjustment layers, the HDR tone map, and the scopes.

mod common;

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use splice_engine::plan::{Content, Strictness, plan_frame};
use splice_engine::{Engine, EngineOptions, NoticeKind};
use splice_model::Project;
use splice_render::{BlendMode, Encoding, Gpu, ScopeSettings};
use splice_testmedia as tm;

fn project(value: Value) -> Project {
    splice_model::migrate::open_any(&value.to_string()).expect("project opens").project
}

fn s(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// A 64×64 R'G'B' ramp (FFV1 RGB, 10 bits): R across, G down, B diagonal. Matroska does not
/// keep an R'G'B' stream's colour tags, so the media items say how to read them.
fn ramp(dir: &Path) -> PathBuf {
    let path = dir.join("ramp.mkv");
    tm::ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "nullsrc=s=64x64:r=24:d=2,format=gbrp10le,geq=r='X*16':g='Y*16':b='(X+Y)*8'",
        "-c:v",
        "ffv1",
        "-pix_fmt",
        "gbrp10le",
        "-color_primaries",
        "bt709",
        "-color_trc",
        "bt709",
        "-colorspace",
        "rgb",
        &s(&path),
    ]);
    path
}

fn ramp_value(x: u32, y: u32) -> [f32; 3] {
    [(x * 16) as f32 / 1023.0, (y * 16) as f32 / 1023.0, ((x + y) * 8) as f32 / 1023.0]
}

/// A flat R'G'B' picture (`0xRRGGBB`), tagged BT.709, 4:4:4.
fn flat(dir: &Path, name: &str, color: &str) -> PathBuf {
    let path = dir.join(name);
    tm::ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        &format!("color=c={color}:s=64x64:r=24:d=2,format=gbrp"),
        "-c:v",
        "ffv1",
        "-pix_fmt",
        "gbrp",
        "-color_primaries",
        "bt709",
        "-color_trc",
        "bt709",
        "-colorspace",
        "rgb",
        &s(&path),
    ]);
    path
}

fn render(engine: &mut Engine, gpu: &Gpu, p: &Project, frame: i64) -> Vec<f32> {
    let (tex, enc, _) = engine.render_frame(gpu, p, frame, p.width, p.height, Strictness::Monitor).expect("render");
    assert_eq!(enc, Encoding::Signal);
    let (_, _, mut px) = splice_render::read_texture(gpu, &tex).expect("read back");
    for q in px.as_chunks_mut::<4>().0.iter_mut() {
        let a = q[3];
        if a > 0.0 {
            for c in &mut q[..3] {
                *c /= a;
            }
        }
    }
    px
}

fn at(px: &[f32], w: u32, x: u32, y: u32) -> [f32; 3] {
    let i = ((y * w + x) * 4) as usize;
    [px[i], px[i + 1], px[i + 2]]
}

/// A random-ish lattice (deterministic) of `n`³ points.
fn lattice(n: usize, seed: u64) -> Vec<f64> {
    let mut rng = tm::Rng::new(seed);
    let mut out = Vec::new();
    for b in 0..n {
        for g in 0..n {
            for r in 0..n {
                let id = [r, g, b].map(|v| v as f64 / (n - 1) as f64);
                for c in id {
                    let jitter = (rng.below(2001) as f64 - 1000.0) / 8000.0;
                    out.push((c * 0.9 + 0.05 + jitter).clamp(-0.5, 1.5));
                }
            }
        }
    }
    out
}

fn grade_project(src: &Path) -> Project {
    let curve: Vec<f64> = (0..17)
        .flat_map(|i| {
            let t = i as f64 / 16.0;
            [t.powf(0.8), t, t.powf(1.25)]
        })
        .collect();
    project(json!({
        "name": "grade", "width": 64, "height": 64, "fps": 24,
        "media": [{"id": "r", "name": "r", "src": s(src), "type": "video", "duration": 2, "colorTransfer": "bt709", "colorPrimaries": "bt709",
                   "inputLut": {"size": 2, "data": lattice(2, 1),
                                "curve": {"size": 17, "data": curve}}}],
        "clips": [{"id": "c", "mediaId": "r", "type": "video", "track": 1, "start": 0, "duration": 2, "in": 0,
            "color": {
                "brightness": 110, "contrast": 120, "saturation": 130, "exposure": 0.25, "temperature": 20, "tint": -10,
                "grade": {"lift": [0.05, 0, -0.03, 0.02], "gamma": [0.1, -0.05, 0, 0.05], "gain": [1.1, 0.95, 1, 1.05],
                          "offset": [0, 0.01, -0.01, 0], "pivot": 0.45,
                          "curves": {"master": [[0, 0], [0.4, 0.45], [1, 1]], "blue": [[0, 0.05], [1, 0.95]]},
                          "hueSat": [[0.0, 1.4], [0.33, 0.7], [0.66, 1.2]]},
                "lut": {"size": 5, "data": lattice(5, 7), "domainMin": [-0.1, 0, 0.05], "domainMax": [1.1, 1.2, 0.95]},
                "lutIntensity": 60
            },
            "keyframes": {"exposure": [{"time": 0, "value": -0.5, "interp": "easeIn"}, {"time": 1, "value": 0.75}]}
        }]
    }))
}

#[test]
fn the_grade_and_luts_on_the_gpu_match_the_cpu_chain() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("colour-grade");
    let src = ramp(&dir);
    let p = grade_project(&src);
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let mut chains = splice_engine::colour::ChainCache::default();
    // Before the first key, half way into the eased segment, and after the last key.
    for frame in [0i64, 12, 30] {
        let plan = plan_frame(&p, frame, Strictness::Monitor).unwrap();
        assert!(!plan.notices.iter().any(|n| matches!(n.kind, NoticeKind::NotRenderedYet(_))), "{:?}", plan.notices);
        let layer = plan.layers().next().unwrap();
        let cp = layer.colour.as_ref().expect("graded");
        let mix = cp.b.as_ref().map_or(0.0, |b| b.1 as f32);
        if frame == 12 {
            // easeIn at u = 0.5 is well below the linear 0.5.
            assert!(mix > 0.05 && mix < 0.45, "eased mix {mix}");
        }
        let chain = chains.chain(&p.clips[0], cp, false).unwrap();
        let px = render(&mut e, &gpu, &p, frame);
        let mut worst = 0f32;
        for y in (0..64).step_by(3) {
            for x in (0..64).step_by(3) {
                let want = chain.evaluate(ramp_value(x, y), mix);
                let got = at(&px, 64, x, y);
                for c in 0..3 {
                    worst = worst.max((want[c] - got[c]).abs());
                }
            }
        }
        // Rgba16Float storage (11 significant bits) is the limit: about half a 10-bit code.
        assert!(worst < 1.2 / 1023.0, "frame {frame}: worst {worst}");
        eprintln!("frame {frame}: mix {mix:.3}, worst |GPU - CPU| {:.2} 10-bit codes", worst * 1023.0);
    }
}

#[test]
fn blend_modes_follow_the_reference_formulas() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("colour-blend");
    let below = flat(&dir, "below.mkv", "0x3060c0");
    let above = flat(&dir, "above.mkv", "0xc87828");
    let mut e = Engine::new(&gpu, EngineOptions::default());
    for mode in
        ["normal", "multiply", "screen", "overlay", "add", "darken", "lighten", "softLight", "hardLight", "difference"]
    {
        let p = project(json!({
            "name": "blend", "width": 64, "height": 64, "fps": 24,
            "media": [{"id": "b", "name": "b", "src": s(&below), "type": "video", "duration": 2, "colorTransfer": "bt709", "colorPrimaries": "bt709"},
                      {"id": "a", "name": "a", "src": s(&above), "type": "video", "duration": 2, "colorTransfer": "bt709", "colorPrimaries": "bt709"}],
            "clips": [{"id": "lo", "mediaId": "b", "type": "video", "track": 1, "start": 0, "duration": 1, "in": 0},
                      {"id": "hi", "mediaId": "a", "type": "video", "track": 2, "start": 0, "duration": 1, "in": 0,
                       "opacity": 80, "effects": {"blend": mode}}]
        }));
        let plan = plan_frame(&p, 0, Strictness::Monitor).unwrap();
        assert!(plan.notices.is_empty(), "{mode}: {:?}", plan.notices);
        let px = render(&mut e, &gpu, &p, 0);
        let got = at(&px, 64, 32, 32);
        let b = [0x30, 0x60, 0xc0].map(|v| v as f32 / 255.0);
        let s_ = [0xc8, 0x78, 0x28].map(|v| v as f32 / 255.0);
        let m = BlendMode::parse(mode).unwrap();
        for c in 0..3 {
            let want = b[c] + (m.channel(b[c], s_[c]) - b[c]) * 0.8;
            assert!((got[c] - want).abs() < 1.0 / 1023.0, "{mode} channel {c}: {} vs {want}", got[c]);
        }
    }
}

#[test]
fn an_adjustment_layer_grades_what_is_below_by_its_opacity() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("colour-adjust");
    let src = ramp(&dir);
    let p = project(json!({
        "name": "adjust", "width": 64, "height": 64, "fps": 24,
        "media": [{"id": "r", "name": "r", "src": s(&src), "type": "video", "duration": 2, "colorTransfer": "bt709", "colorPrimaries": "bt709"},
                  {"id": "adj", "name": "Adjustment", "src": "", "type": "video", "duration": 3600,
                   "nativeGenerator": 1414680150, "adjustment": true}],
        "clips": [{"id": "c", "mediaId": "r", "type": "video", "track": 1, "start": 0, "duration": 1, "in": 0},
                  {"id": "a", "mediaId": "adj", "type": "video", "track": 2, "start": 0, "duration": 1, "in": 0,
                   "opacity": 50, "color": {"saturation": 0, "exposure": 0.5}}]
    }));
    let plan = plan_frame(&p, 0, Strictness::Monitor).unwrap();
    assert!(plan.notices.is_empty(), "{:?}", plan.notices);
    let adj = plan.layers().find(|l| l.content == Content::Adjustment).expect("adjustment layer");
    let mut chains = splice_engine::colour::ChainCache::default();
    let chain = chains.chain(&p.clips[1], adj.colour.as_ref().unwrap(), false).unwrap();
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let px = render(&mut e, &gpu, &p, 0);
    for (x, y) in [(5, 9), (30, 40), (60, 2)] {
        let b = ramp_value(x, y);
        let g = chain.evaluate(b, 0.0);
        let got = at(&px, 64, x, y);
        for c in 0..3 {
            let want = b[c] + (g[c] - b[c]) * 0.5;
            assert!((got[c] - want).abs() < 1.2 / 1023.0, "({x},{y}) {c}: {} vs {want}", got[c]);
        }
    }
}

fn pq_eotf(e: f64) -> f64 {
    let (m1, m2) = (2610.0 / 16384.0, 2523.0 / 4096.0 * 128.0);
    let (c1, c2, c3) = (3424.0 / 4096.0, 2413.0 / 4096.0 * 32.0, 2392.0 / 4096.0 * 32.0);
    let p = e.max(0.0).powf(1.0 / m2);
    10000.0 * ((p - c1).max(0.0) / (c2 - c3 * p)).powf(1.0 / m1)
}

#[test]
fn pq_sources_are_tone_mapped_to_sdr_as_the_reference_does() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("colour-pq");
    // Neutral PQ codes from shadows to 1000 cd/m² and beyond (BT.2020, 4:4:4 12-bit, full range).
    let path = dir.join("pq.mkv");
    tm::ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "nullsrc=s=64x64:r=24:d=1,format=gbrp12le,geq=r='X*60':g='X*60':b='X*60'",
        "-c:v",
        "ffv1",
        "-pix_fmt",
        "gbrp12le",
        "-color_primaries",
        "bt2020",
        "-color_trc",
        "smpte2084",
        "-colorspace",
        "rgb",
        &s(&path),
    ]);
    let p = project(json!({
        "name": "pq", "width": 64, "height": 64, "fps": 24,
        "media": [{"id": "q", "name": "q", "src": s(&path), "type": "video", "duration": 1,
                   "colorTransfer": "smpte2084", "colorPrimaries": "bt2020"}],
        "clips": [{"id": "c", "mediaId": "q", "type": "video", "track": 1, "start": 0, "duration": 1, "in": 0}]
    }));
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let px = render(&mut e, &gpu, &p, 0);
    let tone = splice_render::ToneMap::default();
    for x in [4u32, 20, 40, 55, 63] {
        let code = (x * 60) as f64 / 4095.0;
        // Neutral: the BT.2020 → BT.709 matrix keeps grey grey.
        let lin = pq_eotf(code) / tone.ref_white as f64;
        let m = splice_render::colour::mobius([lin as f32; 3], tone.param, tone.peak)[0] as f64;
        let want = m.max(0.0).powf(1.0 / 2.4) as f32;
        let got = at(&px, 64, x, 32)[0];
        assert!((got - want).abs() < 1.5 / 1023.0, "PQ code {code:.3}: {got} vs {want}");
    }
}

#[test]
fn scopes_count_the_composite_signal() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("colour-scopes");
    let grey = flat(&dir, "grey.mkv", "0x808080");
    let red = flat(&dir, "red.mkv", "0xff0000");
    let p = project(json!({
        "name": "scopes", "width": 64, "height": 64, "fps": 24,
        "media": [{"id": "g", "name": "g", "src": s(&grey), "type": "video", "duration": 2, "colorTransfer": "bt709", "colorPrimaries": "bt709"},
                  {"id": "r", "name": "r", "src": s(&red), "type": "video", "duration": 2, "colorTransfer": "bt709", "colorPrimaries": "bt709"}],
        "clips": [{"id": "a", "mediaId": "g", "type": "video", "track": 1, "start": 0, "duration": 1, "in": 0},
                  {"id": "b", "mediaId": "r", "type": "video", "track": 2, "start": 0, "duration": 1, "in": 0,
                   "transform": {"scale": 50, "x": 25}}]
    }));
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let (tex, enc, _) = e.render_frame(&gpu, &p, 0, 64, 64, Strictness::Monitor).unwrap();
    let d = e.scopes(&gpu, &tex, enc, ScopeSettings { columns: 64, ..Default::default() }).unwrap();
    assert_eq!(d.samples, 64 * 64);
    assert_eq!(d.histogram[3].iter().sum::<u32>(), 64 * 64);
    // Grey everywhere the red quarter-size layer is not: luma level 128, R = G = B.
    let red_px = 32 * 32;
    assert_eq!(d.histogram[1][128], 64 * 64 - red_px);
    assert_eq!(d.histogram[0][255], red_px);
    // Red's luma: 0.2126 → level 54, on the columns it covers (32..64, rows 16..48).
    let luma_red = (0.2126f64 * 255.0).round() as usize;
    assert_eq!(d.histogram[3][luma_red], red_px);
    let col = |x: usize| &d.waveform[x * 256..(x + 1) * 256];
    assert_eq!(col(2)[128], 64);
    assert_eq!(col(40)[luma_red], 32);
    assert_eq!(col(40)[128], 32);
    // The parade's red channel at that column: 32 samples at 255.
    assert_eq!(d.parade[0][40 * 256 + 255], 32);
    // Vectorscope: grey in the centre cell, red up and to the left of it.
    let cells = d.vector_cells as usize;
    let centre = (cells - 1 - cells / 2) * cells + cells / 2;
    assert_eq!(d.vector[centre], 64 * 64 - red_px);
    let total: u32 = d.vector.iter().sum();
    assert_eq!(total, 64 * 64);
    assert_eq!(d.over, [0; 3]);
}

#[test]
fn colour_is_no_longer_reported_but_masks_and_keys_still_are() {
    let p = project(json!({
        "name": "notices", "width": 64, "height": 64, "fps": 24,
        "media": [{"id": "m", "name": "m", "src": "/nowhere/m.mov", "type": "video", "duration": 2, "colorTransfer": "bt709", "colorPrimaries": "bt709",
                   "inputLut": {"size": 2, "data": [0,0,0, 1,0,0, 0,1,0, 1,1,0, 0,0,1, 1,0,1, 0,1,1, 1,1,1]}}],
        "clips": [{"id": "c", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 1, "in": 0,
                   "color": {"brightness": 120, "grade": {"lift": [0.1, 0, 0, 0]}},
                   "keyframes": {"saturation": [{"time": 0, "value": 50}, {"time": 1, "value": 150}]},
                   "effects": {"blend": "screen", "masks": [{"shape": "ellipse", "x": 50, "y": 50, "width": 40, "height": 40}],
                               "key": {"color": "#00ff00"}}}]
    }));
    let plan = plan_frame(&p, 0, Strictness::Monitor).unwrap();
    let not: Vec<String> = plan
        .notices
        .iter()
        .filter_map(|n| match &n.kind {
            NoticeKind::NotRenderedYet(w) => Some(w.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(not, ["chroma key", "masks"]);
    let l = plan.layers().next().unwrap();
    assert_eq!(l.mode, BlendMode::Screen);
    assert!(l.colour.as_ref().is_some_and(|c| c.input.is_some()));
}
