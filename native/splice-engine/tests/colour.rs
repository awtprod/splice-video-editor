//! Colour on the GPU against the CPU realisation of the same chain (whose tables
//! `colour_tables.rs` checks against the reference's own): the grade with every control, input
//! and look LUTs (3D and 1D, custom domains, partial intensity), grade keyframes, blend modes,
//! adjustment layers, the HDR tone map, and the scopes.

mod common;

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use splice_engine::colour::SourceLight;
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
    project(grade_project_json(src))
}

fn grade_project_json(src: &Path) -> Value {
    let curve: Vec<f64> = (0..17)
        .flat_map(|i| {
            let t = i as f64 / 16.0;
            [t.powf(0.8), t, t.powf(1.25)]
        })
        .collect();
    json!({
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
    })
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
        let chain = chains.chain(&p.clips[0], cp, SourceLight::Sdr).unwrap();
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
    let chain = chains.chain(&p.clips[1], adj.colour.as_ref().unwrap(), SourceLight::Sdr).unwrap();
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
fn scopes_of_a_display_monitor_target_count_the_export_signal() {
    // The editor's monitor draws for a BT.1886 display: scopes read from its target must count
    // the same signal as scopes of the frame the export writes.
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("colour-scopes-display");
    let grey = flat(&dir, "grey.mkv", "0x808080");
    let red = flat(&dir, "red.mkv", "0xc03010");
    let p = project(json!({
        "name": "scopes", "width": 64, "height": 64, "fps": 24,
        "media": [{"id": "g", "name": "g", "src": s(&grey), "type": "video", "duration": 2, "colorTransfer": "bt709", "colorPrimaries": "bt709"},
                  {"id": "r", "name": "r", "src": s(&red), "type": "video", "duration": 2, "colorTransfer": "bt709", "colorPrimaries": "bt709"}],
        "clips": [{"id": "a", "mediaId": "g", "type": "video", "track": 1, "start": 0, "duration": 1, "in": 0},
                  {"id": "b", "mediaId": "r", "type": "video", "track": 2, "start": 0, "duration": 1, "in": 0,
                   "transform": {"scale": 50, "x": 25}}]
    }));
    let settings = ScopeSettings { columns: 64, ..Default::default() };
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let (tex, enc, _) = e.render_frame(&gpu, &p, 0, 64, 64, Strictness::Monitor).unwrap();
    let want = e.scopes(&gpu, &tex, enc, settings).unwrap();
    let mut m =
        Engine::new(&gpu, EngineOptions { monitor: splice_engine::MonitorLight::Display, ..Default::default() });
    let target = splice_render::Compositor::target(&gpu, 64, 64).unwrap();
    m.render(&gpu, &p, &splice_engine::SequenceId::Main, splice_engine::Time::ZERO, &target).unwrap();
    let display = ScopeSettings { display_light: true, ..settings };
    let got = m.scopes(&gpu, &target, Encoding::Linear, display).unwrap();
    // Within one level of 256 (the monitor's 16-bit float target rounds).
    let peak = |h: &[u32]| h.iter().enumerate().max_by_key(|(_, c)| **c).map(|(i, _)| i as i64).unwrap();
    for ch in 0..4 {
        assert!((peak(&got.histogram[ch]) - peak(&want.histogram[ch])).abs() <= 1, "channel {ch}");
    }
    // Read as scene light (the old reading), the same target is off by many levels.
    let scene = m.scopes(&gpu, &target, Encoding::Linear, settings).unwrap();
    assert!((peak(&scene.histogram[3]) - peak(&want.histogram[3])).abs() > 4);
}

#[test]
fn colour_masks_and_keys_are_drawn_and_not_reported() {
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
    assert!(not.is_empty(), "{not:?}");
    let l = plan.layers().next().unwrap();
    assert_eq!(l.mode, BlendMode::Screen);
    let fx = l.fx.as_ref().expect("effects planned");
    assert_eq!((fx.masks.len(), fx.key.is_some()), (1, true));
    assert!(l.colour.as_ref().is_some_and(|c| c.input.is_some()));
}

// ---- Review round 1 regressions ----

fn pq_oetf(y: f64) -> f64 {
    let (m1, m2) = (2610.0 / 16384.0, 2523.0 / 4096.0 * 128.0);
    let (c1, c2, c3) = (3424.0 / 4096.0, 2413.0 / 4096.0 * 32.0, 2392.0 / 4096.0 * 32.0);
    let p = y.clamp(0.0, 1.0).powf(m1);
    ((c1 + c2 * p) / (1.0 + c3 * p)).powf(m2)
}

fn srgb_eotf(e: f64) -> f64 {
    if e <= 0.04045 { e / 12.92 } else { ((e + 0.055) / 1.055).powf(2.4) }
}

fn pq_program() -> Option<splice_engine::colour::Program> {
    Some(splice_engine::colour::Program { signal: splice_render::SignalCurve::Pq })
}

/// A reference (Electron) project, opened with the reference colour rule as `splice` opens it.
fn reference_project(value: Value) -> Project {
    let resolve = |m: &splice_model::schema::Media| Some(PathBuf::from(&m.src));
    splice_engine::reference::open_project(&value.to_string(), &resolve).expect("opens").imported.project
}

#[test]
fn a_tagged_rgb_pq_movie_in_a_reference_project_keeps_its_pq() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("colour-rgb-pq");
    let path = dir.join("rgb-pq.mov");
    tm::ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "nullsrc=s=64x36:r=25:d=0.2,format=gbrp10le,geq=r=768:g=768:b=768",
        "-c:v",
        "libx264rgb",
        "-qp",
        "0",
        "-pix_fmt",
        "rgb24",
        "-movflags",
        "+write_colr",
        "-x264-params",
        "colorprim=bt2020:transfer=smpte2084:colormatrix=GBR",
        "-colorspace",
        "rgb",
        "-color_primaries",
        "bt2020",
        "-color_trc",
        "smpte2084",
        "-color_range",
        "pc",
        &s(&path),
    ]);
    let p = reference_project(json!({
        "name": "rgb pq", "width": 64, "height": 36, "fps": 25,
        "media": [{"id": "m", "name": "rgb-pq.mov", "src": s(&path), "type": "video", "duration": 0.2}],
        "clips": [{"id": "c", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 0.2, "in": 0}]
    }));
    // The rule may mark an R'G'B' movie's untagged transfer as BT.709; the stream's PQ tag wins.
    assert!(
        p.media[0].extra.get("colorTransfer").is_none_or(|v| v == "bt709")
            && !p.media[0].extra.keys().any(|k| k.to_ascii_lowercase().contains("override")),
        "{:?}",
        p.media[0].extra
    );
    let mut e = Engine::new(&gpu, EngineOptions::default());
    // libx264rgb stores 8 bits: 768 of 1023 became 192 of 255.
    let code = 192.0 / 255.0;
    // Rec. 709: the reference's tone map of that PQ grey.
    let tone = splice_render::ToneMap::default();
    let lin = pq_eotf(code) / tone.ref_white as f64;
    let sdr = (splice_render::colour::mobius([lin as f32; 3], tone.param, tone.peak)[0] as f64).powf(1.0 / 2.4);
    let got = at(&render(&mut e, &gpu, &p, 0), 64, 32, 18)[1] as f64;
    assert!((got - sdr).abs() < 2.0 / 1023.0, "Rec. 709: {got} vs {sdr}");
    // A PQ master: the PQ code as it is.
    e.set_program(pq_program()).unwrap();
    let got = at(&render(&mut e, &gpu, &p, 0), 64, 32, 18)[1] as f64;
    assert!((got - code).abs() < 2.0 / 1023.0, "PQ: {got} vs {code}");
}

fn block(k: u32) -> u32 {
    if k == 31 { 255 } else { k * 8 }
}

/// A 256×8 grey ramp PNG in flat blocks: columns 8k..8k+8 are grey 8k (and the last block 255).
fn grey_ramp(dir: &Path) -> PathBuf {
    let path = dir.join("ramp.png");
    let raw = dir.join("ramp.rgb");
    let row: Vec<u8> = (0..256u32).flat_map(|x| [block(x / 8) as u8; 3]).collect();
    std::fs::write(&raw, row.repeat(8)).unwrap();
    tm::ffmpeg(&[
        "-f",
        "rawvideo",
        "-pixel_format",
        "rgb24",
        "-video_size",
        "256x8",
        "-i",
        &s(&raw),
        "-frames:v",
        "1",
        &s(&path),
    ]);
    path
}

#[test]
fn untagged_pictures_read_as_the_signal_in_sdr_and_as_srgb_light_in_pq() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("colour-grey-ramp");
    let png = grey_ramp(&dir);
    let p = project(json!({
        "name": "ramp", "width": 256, "height": 8, "fps": 25,
        "media": [{"id": "g", "name": "ramp.png", "src": s(&png), "type": "video", "duration": 1, "still": true}],
        "clips": [{"id": "c", "mediaId": "g", "type": "video", "track": 1, "start": 0, "duration": 1, "in": 0}]
    }));
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let sdr = render(&mut e, &gpu, &p, 0);
    e.set_program(pq_program()).unwrap();
    let pq = render(&mut e, &gpu, &p, 0);
    for k in 0..32u32 {
        let x = 8 * k + 4;
        let v = block(k) as f64 / 255.0;
        let got = at(&sdr, 256, x, 4)[0] as f64;
        assert!((got - v).abs() < 0.6 / 1023.0, "SDR grey {}: {got} vs {v}", block(k));
        let want = pq_oetf(srgb_eotf(v) * 203.0 / 10000.0);
        let got = at(&pq, 256, x, 4)[0] as f64;
        assert!((got - want).abs() < 1.0 / 1023.0, "PQ grey {}: {got} vs {want}", block(k));
    }
    // The review's case: grey 64 in a PQ master is about 10-bit luma 327 (the reference wrote 329).
    let y10 = 64.0 + 876.0 * at(&pq, 256, 8 * 8 + 4, 4)[0] as f64;
    assert!((y10 - 328.0).abs() < 2.5, "{y10}");
}

/// A PQ (BT.2020, 10-bit 4:2:2 ProRes) grey.
fn pq_clip(dir: &Path) -> PathBuf {
    let path = dir.join("pq.mov");
    tm::ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "color=c=gray:s=64x36:r=25:d=1,setparams=color_primaries=bt2020:color_trc=smpte2084:colorspace=bt2020nc:range=tv",
        "-c:v",
        "prores_ks",
        "-profile:v",
        "3",
        "-pix_fmt",
        "yuv422p10le",
        "-movflags",
        "+write_colr",
        &s(&path),
    ]);
    path
}

#[test]
fn only_clips_drawn_inside_the_range_decide_the_program() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("colour-range-program");
    let pq = pq_clip(&dir);
    let sdr = dir.join("sdr.mov");
    tm::ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "color=c=gray:s=64x36:r=25:d=1",
        "-c:v",
        "prores_ks",
        "-profile:v",
        "3",
        "-color_primaries",
        "bt709",
        "-color_trc",
        "bt709",
        "-colorspace",
        "bt709",
        "-movflags",
        "+write_colr",
        &s(&sdr),
    ]);
    let clips = |transition: &str| {
        json!([
            {"id": "a", "mediaId": "p", "type": "video", "track": 1, "start": 0, "duration": 0.12, "in": 0},
            {"id": "b", "mediaId": "s", "type": "video", "track": 1, "start": 0.12, "duration": 0.4, "in": 0.08,
             "transition": transition, "transitionBefore": 0.08, "transitionDuration": 0.12}
        ])
    };
    let make = |transition: &str| {
        project(json!({
            "name": "range", "width": 64, "height": 36, "fps": 25,
            "media": [{"id": "p", "name": "p", "src": s(&pq), "type": "video", "duration": 1},
                      {"id": "s", "name": "s", "src": s(&sdr), "type": "video", "duration": 1}],
            "clips": clips(transition)
        }))
    };
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let codec = splice_media::encode::VideoCodec::parse("prores_hq").unwrap();
    let program = |e: &mut Engine, p: &Project, first, stop| {
        let space = splice_engine::ColorSpace::Source;
        splice_engine::export::range_profiles(e, p, first, stop, space, codec)
            .and_then(|profiles| splice_engine::export::choose_program(space, codec, &profiles))
    };
    // A dip to black: the SDR clip draws nothing before its start, so [0, 3) is a PQ master.
    let dip = make("fade");
    assert_eq!(program(&mut e, &dip, 0, 3).unwrap(), pq_program());
    // Past the cut it is mixed HDR and SDR: refused, as the reference refuses.
    assert!(program(&mut e, &dip, 0, 6).is_err());
    // A dissolve draws the SDR clip in its lead (frames 1 and 2): mixed, refused.
    let dissolve = make("dissolve");
    assert!(program(&mut e, &dissolve, 0, 3).is_err());
}

#[test]
fn a_bypassed_adjustment_layer_does_not_stop_an_hdr_master() {
    let p = |color: Value| {
        project(json!({
            "name": "adjust", "width": 64, "height": 36, "fps": 25,
            "media": [{"id": "m", "name": "m", "src": "/nowhere/pq.mov", "type": "video", "duration": 1},
                      {"id": "adj", "name": "Adjustment", "src": "", "type": "video", "duration": 3600,
                       "nativeGenerator": 1414680150, "adjustment": true}],
            "clips": [{"id": "c", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 1, "in": 0},
                      {"id": "a", "mediaId": "adj", "type": "video", "track": 2, "start": 0, "duration": 1, "in": 0,
                       "color": color}]
        }))
    };
    let check = |p: &Project| {
        let plan = plan_frame(p, 0, Strictness::Export).unwrap();
        let adj = plan.layers().find(|l| l.content == Content::Adjustment).unwrap().clone();
        splice_engine::colour::hdr_master_check(p, &adj, SourceLight::Sdr, false)
    };
    assert!(check(&p(json!({"exposure": 2, "grade": {"bypass": true}}))).is_ok());
    assert!(check(&p(json!({"exposure": 2}))).unwrap_err().contains("Adjustment clips"));
}

/// What an HDR master refuses is called what it is: a graded title is no "SDR clip".
#[test]
fn a_graded_title_in_an_hdr_master_is_called_a_title() {
    let refused = |clip: Value| {
        let mut c = json!({"id": "c", "track": 1, "start": 0, "duration": 1, "in": 0, "color": {"exposure": 1}});
        c.as_object_mut().unwrap().extend(clip.as_object().unwrap().clone());
        let p = project(json!({"name": "t", "width": 64, "height": 36, "fps": 25,
            "media": [{"id": "m", "name": "m", "src": "/nowhere/a.mov", "type": "video", "duration": 1}],
            "clips": [c]}));
        let plan = plan_frame(&p, 0, Strictness::Export).unwrap();
        let layer = plan.layers().next().unwrap().clone();
        splice_engine::colour::hdr_master_check(&p, &layer, SourceLight::Sdr, false).unwrap_err()
    };
    let title = refused(json!({"mediaId": null, "type": "title", "title": "Hello"}));
    assert!(title.starts_with("Color grading of titles in an HDR master is not supported."), "{title}");
    let clip = refused(json!({"type": "video", "mediaId": "m"}));
    assert_eq!(clip, title.replace("titles", "SDR clips"), "the reference's words");
}

#[test]
fn scopes_count_signal_and_display_referred_signal_as_they_are() {
    let Some(gpu) = common::gpu() else { return };
    let tex = splice_render::Compositor::target(&gpu, 32, 32).unwrap();
    let half = |v: f32| half::f16::from_f32(v).to_le_bytes();
    let px: Vec<u8> = (0..32 * 32).flat_map(|_| [half(0.5), half(0.5), half(0.5), half(1.0)].concat()).collect();
    gpu.queue.write_texture(
        tex.as_image_copy(),
        &px,
        splice_render::wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(32 * 8), rows_per_image: Some(32) },
        splice_render::wgpu::Extent3d { width: 32, height: 32, depth_or_array_layers: 1 },
    );
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let peak = |d: &splice_render::ScopeData| (0..256).max_by_key(|&i| d.histogram[3][i]).unwrap();
    for enc in [Encoding::Signal, Encoding::SignalDisplay] {
        let d = e.scopes(&gpu, &tex, enc, ScopeSettings::default()).unwrap();
        assert_eq!(peak(&d), 128, "{enc:?}");
        assert_eq!(d.parade[0][..256].iter().position(|&n| n > 0), Some(128), "{enc:?}");
    }
    // Linear light 0.5 is the BT.709 signal 0.7055: level 180.
    let d = e.scopes(&gpu, &tex, Encoding::Linear, ScopeSettings::default()).unwrap();
    assert_eq!(peak(&d), 180);
}

#[test]
fn colour_tags_in_the_container_only_are_read() {
    // ProRes whose own header is untagged, tagged afterwards in the MOV `colr` atom: FFmpeg 8.1's
    // decoder leaves such frames untagged; the stream's tags fill in (an HLG master needs them).
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("colour-container-tags");
    let plain = dir.join("plain.mov");
    let tagged = dir.join("tagged.mov");
    tm::ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "nullsrc=s=64x36:r=25,format=yuv422p10le,geq=lum=100+3*X:cb=512:cr=512",
        "-t",
        "0.2",
        "-c:v",
        "prores_ks",
        "-profile:v",
        "3",
        &s(&plain),
    ]);
    tm::ffmpeg(&[
        "-i",
        &s(&plain),
        "-c:v",
        "copy",
        "-color_primaries",
        "bt2020",
        "-color_trc",
        "arib-std-b67",
        "-colorspace",
        "bt2020nc",
        "-movflags",
        "+write_colr",
        &s(&tagged),
    ]);
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let c = e.source_colour(&tagged).unwrap();
    assert_eq!(c.transfer, splice_media::Transfer::Hlg, "{c:?}");
    assert_eq!(c.primaries, splice_media::Primaries::Bt2020, "{c:?}");
    assert!(!c.guessed.transfer && !c.guessed.primaries && !c.guessed.matrix, "{c:?}");
}

#[test]
fn untagged_sd_rgb_video_in_a_reference_project_reads_as_the_rec709_signal() {
    // QuickTime Animation lower thirds, SD screen recordings: untagged R'G'B' movies under 720
    // lines. The reference reads their code values as the Rec. 709 signal (grey 128 is 10-bit luma
    // 504 in Rec. 709, 429 in a PQ master); the engine's own guess for them is sRGB.
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("colour-sd-rgb-video");
    for (w, h) in [(640u32, 480u32), (1280, 300)] {
        let path = dir.join(format!("anim-{w}x{h}.mov"));
        tm::ffmpeg(&[
            "-f",
            "lavfi",
            "-i",
            &format!("color=c=0x808080:s={w}x{h}:r=25:d=0.2"),
            "-c:v",
            "qtrle",
            "-pix_fmt",
            "rgb24",
            &s(&path),
        ]);
        let p = reference_project(json!({
            "name": "sd rgb", "width": w, "height": h, "fps": 25,
            "media": [{"id": "m", "name": "anim.mov", "src": s(&path), "type": "video", "duration": 0.2}],
            "clips": [{"id": "c", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 0.2, "in": 0}]
        }));
        let v = 128.0 / 255.0;
        let mut e = Engine::new(&gpu, EngineOptions::default());
        let sdr = at(&render(&mut e, &gpu, &p, 0), w, w / 2, h / 2)[1] as f64;
        assert!((sdr - v).abs() < 0.6 / 1023.0, "{w}x{h} Rec. 709: {sdr} vs {v}");
        let y10 = 64.0 + 876.0 * sdr;
        assert!((y10 - 504.0).abs() <= 2.0, "{w}x{h} Rec. 709 luma {y10}");
        e.set_program(pq_program()).unwrap();
        let pq = at(&render(&mut e, &gpu, &p, 0), w, w / 2, h / 2)[1] as f64;
        let want = pq_oetf(v.powf(2.4) * 203.0 / 10000.0);
        assert!((pq - want).abs() < 1.0 / 1023.0, "{w}x{h} PQ: {pq} vs {want}");
        let y10 = 64.0 + 876.0 * pq;
        assert!((y10 - 429.0).abs() <= 2.0, "{w}x{h} PQ luma {y10}");
    }
}

// ---- Colour inside nested sequences and multicam clips ----

fn nest_item(id: &str, child: Value, d: f64) -> Value {
    json!({"id": id, "name": id, "src": "", "type": "video", "duration": d, "nestedSequence": format!("s-{id}"), "nestedProject": child})
}

/// The grade test's sequence (every grade control, an input LUT, a 3D look at 60 % with a custom
/// domain, eased grade keyframes) with a screen-blended layer and an adjustment layer above.
fn graded_sequence(ramp_path: &Path, flat_path: &Path) -> Value {
    let mut v = serde_json::to_value(grade_project_json(ramp_path)).unwrap();
    v["media"].as_array_mut().unwrap().extend([
        json!({"id": "f", "name": "f", "src": s(flat_path), "type": "video", "duration": 2,
               "colorTransfer": "bt709", "colorPrimaries": "bt709"}),
        json!({"id": "adj", "name": "Adjustment", "src": "", "type": "video", "duration": 3600,
               "nativeGenerator": 1414680150, "adjustment": true}),
    ]);
    v["clips"].as_array_mut().unwrap().extend([
        json!({"id": "screen", "mediaId": "f", "type": "video", "track": 2, "start": 0, "duration": 2, "in": 0,
               "opacity": 70, "effects": {"blend": "screen"}, "transform": {"scale": 50}}),
        json!({"id": "adjust", "mediaId": "adj", "type": "video", "track": 3, "start": 0, "duration": 2, "in": 0,
               "opacity": 60, "color": {"saturation": 40, "temperature": 30}}),
    ]);
    v
}

#[test]
fn grades_luts_blend_modes_and_adjustments_draw_the_same_inside_a_nest() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("colour-nest");
    let src = ramp(&dir);
    let fl = flat(&dir, "flat.mkv", "0x406080");
    let child = graded_sequence(&src, &fl);
    let flat_project = project(child.clone());
    let nested = project(json!({
        "name": "parent", "width": 64, "height": 64, "fps": 24,
        "media": [nest_item("n", child, 2.0)],
        "clips": [{"id": "nest", "mediaId": "n", "type": "video", "track": 1, "start": 0, "duration": 2, "in": 0}]
    }));
    let plan = plan_frame(&nested, 0, Strictness::Monitor).unwrap();
    assert!(!plan.notices.iter().any(|n| matches!(n.kind, NoticeKind::NotRenderedYet(_))), "{:?}", plan.notices);
    let mut e = Engine::new(&gpu, EngineOptions::default());
    for frame in [0i64, 12, 30] {
        let a = render(&mut e, &gpu, &flat_project, frame);
        let b = render(&mut e, &gpu, &nested, frame);
        let worst = a.iter().zip(&b).map(|(x, y)| (x - y).abs()).fold(0f32, f32::max);
        // The nest's 16-bit frame (limited scale, rounded up) and back: within a 16-bit step.
        assert!(worst < 0.25 / 1023.0, "frame {frame}: nest vs flat {worst}");
    }
}

#[test]
fn a_graded_multicam_clip_grades_its_angle_as_a_plain_clip() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("colour-multicam");
    let src = ramp(&dir);
    let colour =
        json!({"exposure": 0.5, "saturation": 60, "grade": {"lift": [0.05, 0, 0, 0], "gain": [1, 1.1, 0.9, 1]}});
    let m = json!({"id": "r", "name": "r", "src": s(&src), "type": "video", "duration": 2,
                   "colorTransfer": "bt709", "colorPrimaries": "bt709"});
    let plain = project(json!({
        "name": "plain", "width": 64, "height": 64, "fps": 24, "media": [m.clone()],
        "clips": [{"id": "c", "mediaId": "r", "type": "video", "track": 1, "start": 0, "duration": 1, "in": 0, "color": colour}]
    }));
    let multicam = project(json!({
        "name": "multicam", "width": 64, "height": 64, "fps": 24,
        "media": [m, {"id": "mc", "name": "mc", "src": "", "type": "video", "duration": 2,
                      "multicam": {"angles": [{"mediaId": "r"}]}}],
        "clips": [{"id": "c", "mediaId": "mc", "type": "video", "track": 1, "start": 0, "duration": 1, "in": 0,
                   "multicamAngle": 0, "color": colour}]
    }));
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let a = render(&mut e, &gpu, &plain, 6);
    let b = render(&mut e, &gpu, &multicam, 6);
    let graded = render(
        &mut e,
        &gpu,
        &project(json!({
            "name": "ungraded", "width": 64, "height": 64, "fps": 24,
            "media": [{"id": "r", "name": "r", "src": s(&src), "type": "video", "duration": 2, "colorTransfer": "bt709", "colorPrimaries": "bt709"}],
            "clips": [{"id": "c", "mediaId": "r", "type": "video", "track": 1, "start": 0, "duration": 1, "in": 0}]
        })),
        6,
    );
    assert_eq!(a, b, "the multicam angle is graded as the plain clip");
    assert!(a.iter().zip(&graded).any(|(x, y)| (x - y).abs() > 0.05), "the grade changed the picture");
}

#[test]
fn editing_a_grade_or_a_lut_inside_a_nest_redraws_it() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("colour-nest-edit");
    let src = ramp(&dir);
    let child = |colour: Value| {
        json!({"name": "child", "width": 64, "height": 64, "fps": 24,
            "media": [{"id": "r", "name": "r", "src": s(&src), "type": "video", "duration": 2,
                       "colorTransfer": "bt709", "colorPrimaries": "bt709"}],
            "clips": [{"id": "c", "mediaId": "r", "type": "video", "track": 1, "start": 0, "duration": 2, "in": 0, "color": colour}]})
    };
    let parent = |c: Value| {
        project(json!({"name": "parent", "width": 64, "height": 64, "fps": 24, "media": [nest_item("n", c, 2.0)],
            "clips": [{"id": "nest", "mediaId": "n", "type": "video", "track": 1, "start": 0, "duration": 2, "in": 0}]}))
    };
    let flat = |c: Value| project(c);
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let check = |e: &mut Engine, colour: Value, what: &str| {
        let got = render(e, &gpu, &parent(child(colour.clone())), 3);
        let want = render(e, &gpu, &flat(child(colour)), 3);
        let worst = got.iter().zip(&want).map(|(x, y)| (x - y).abs()).fold(0f32, f32::max);
        assert!(worst < 0.25 / 1023.0, "{what}: nest shows {worst} off the flat picture");
        got
    };
    let first = check(&mut e, json!({"exposure": 0.5}), "first grade");
    // The same nest again: drawn from the cache.
    let (hits, _) = e.nest_cache_stats();
    check(&mut e, json!({"exposure": 0.5}), "same grade");
    assert_eq!(e.nest_cache_stats().0, hits + 1, "an unchanged nest is reused");
    // A grade edit inside the nest.
    let edited = check(&mut e, json!({"exposure": -0.5}), "edited grade");
    assert_ne!(first, edited);
    // A wheel, a curve, a pivot: each redraws.
    check(&mut e, json!({"exposure": -0.5, "grade": {"gamma": [0, 0, 0.2, 0]}}), "a wheel");
    check(&mut e, json!({"exposure": -0.5, "grade": {"curves": {"master": [[0, 0], [0.5, 0.7], [1, 1]]}}}), "a curve");
    // A LUT whose content changed (the same size and domain, as a re-imported .cube file is):
    // the nest is drawn again with the new samples.
    let lut = |gain: f64| json!({"size": 2, "data": [0,0,0, gain,0,0, 0,gain,0, gain,gain,0, 0,0,gain, gain,0,gain, 0,gain,gain, gain,gain,gain]});
    let a = check(&mut e, json!({"lut": lut(1.0), "lutIntensity": 80}), "a LUT");
    let b = check(&mut e, json!({"lut": lut(0.5), "lutIntensity": 80}), "the LUT's samples changed");
    assert_ne!(a, b);
    check(&mut e, json!({"lut": lut(0.5), "lutIntensity": 30}), "its intensity");
}

#[test]
fn a_keyframed_grade_on_a_still_inside_a_nest_follows_its_keys() {
    // A still shows the same source frame on every frame: only the grade's keyframe mix differs,
    // so the nest's cache must tell the frames apart by it.
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("colour-nest-keys");
    let png = grey_ramp(&dir);
    let child = json!({"name": "child", "width": 256, "height": 8, "fps": 25,
        "media": [{"id": "g", "name": "ramp.png", "src": s(&png), "type": "video", "duration": 1, "still": true}],
        "clips": [{"id": "c", "mediaId": "g", "type": "video", "track": 1, "start": 0, "duration": 1, "in": 0,
                   "keyframes": {"exposure": [{"time": 0, "value": -1, "interp": "easeIn"}, {"time": 0.96, "value": 1}]}}]});
    let flat = project(child.clone());
    let nested =
        project(json!({"name": "parent", "width": 256, "height": 8, "fps": 25, "media": [nest_item("n", child, 1.0)],
        "clips": [{"id": "nest", "mediaId": "n", "type": "video", "track": 1, "start": 0, "duration": 1, "in": 0}]}));
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let mut chains = splice_engine::colour::ChainCache::default();
    let mut previous = None;
    for frame in [0i64, 6, 12, 18, 24] {
        let a = render(&mut e, &gpu, &flat, frame);
        let b = render(&mut e, &gpu, &nested, frame);
        // The nest shows the grade the eased keyframe mix gives at this frame: easeIn holds back
        // half way (u = 0.5 at frame 12), and the picture is the CPU chain's at that mix.
        let plan = plan_frame(&flat, frame, Strictness::Monitor).unwrap();
        let cp = plan.layers().next().unwrap().colour.as_ref().expect("graded").clone();
        let mix = cp.b.as_ref().map_or(0.0, |b| b.1);
        if frame == 12 {
            assert!(mix > 0.05 && mix < 0.45, "eased mix {mix}");
        }
        let chain = chains.chain(&cp.clip, &cp, SourceLight::Sdr).unwrap();
        let grey = block(16) as f32 / 255.0;
        let want = chain.evaluate([grey; 3], mix as f32)[0];
        let got_nest = at(&b, 256, 8 * 16 + 4, 4)[0];
        assert!((got_nest - want).abs() < 1.0 / 1023.0, "frame {frame}: nest {got_nest} vs chain at mix {mix}: {want}");
        let worst = a.iter().zip(&b).map(|(x, y)| (x - y).abs()).fold(0f32, f32::max);
        assert!(worst < 0.25 / 1023.0, "frame {frame}: {worst}");
        let v = at(&b, 256, 8 * 16 + 4, 4)[0];
        if let Some(p) = previous {
            assert!(v > p, "frame {frame}: the exposure ramp brightens ({p} then {v})");
        }
        previous = Some(v);
    }
}

#[test]
fn a_nest_in_an_hdr_master_carries_the_programmes_signal() {
    // In a PQ master a nest's frame holds PQ in BT.2020 and passes into the parent as it is; a
    // graded HDR source inside it keeps its primaries grade, as drawn flat.
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("colour-nest-hdr");
    let pq = pq_clip(&dir);
    let sdr = flat(&dir, "sdr.mkv", "0x806040");
    let child = json!({"name": "child", "width": 64, "height": 36, "fps": 25,
        "media": [{"id": "p", "name": "p", "src": s(&pq), "type": "video", "duration": 1},
                  {"id": "s", "name": "s", "src": s(&sdr), "type": "video", "duration": 2, "colorTransfer": "bt709", "colorPrimaries": "bt709"}],
        "clips": [{"id": "a", "mediaId": "p", "type": "video", "track": 1, "start": 0, "duration": 1, "in": 0, "color": {"exposure": 0.5}},
                  {"id": "b", "mediaId": "s", "type": "video", "track": 2, "start": 0, "duration": 1, "in": 0,
                   "transform": {"scale": 50}}]});
    let flat_p = project(child.clone());
    let nested =
        project(json!({"name": "parent", "width": 64, "height": 36, "fps": 25, "media": [nest_item("n", child, 1.0)],
        "clips": [{"id": "nest", "mediaId": "n", "type": "video", "track": 1, "start": 0, "duration": 1, "in": 0}]}));
    let mut e = Engine::new(&gpu, EngineOptions::default());
    e.set_program(pq_program()).unwrap();
    let a = render(&mut e, &gpu, &flat_p, 3);
    let b = render(&mut e, &gpu, &nested, 3);
    let worst = a.iter().zip(&b).map(|(x, y)| (x - y).abs()).fold(0f32, f32::max);
    assert!(worst < 0.25 / 1023.0, "PQ nest vs flat: {worst}");
}

// ---- The export's programme with nests and multicam clips (review round 3) ----

/// An HLG or PQ (BT.2020, 10-bit 4:2:2 ProRes) grey.
fn hdr_clip(dir: &Path, transfer: &str) -> PathBuf {
    let path = dir.join(format!("{transfer}.mov"));
    tm::ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        &format!(
            "color=c=gray:s=64x36:r=25:d=1,setparams=color_primaries=bt2020:color_trc={transfer}:colorspace=bt2020nc:range=tv"
        ),
        "-c:v",
        "prores_ks",
        "-profile:v",
        "3",
        "-pix_fmt",
        "yuv422p10le",
        "-movflags",
        "+write_colr",
        &s(&path),
    ]);
    path
}

#[test]
fn nests_and_multicam_angles_decide_the_programme_as_the_reference_does() {
    // The reference renders a nest to an intermediate tagged with the programme its own contents
    // get, and cuts multicam clips into their angles' media; its choice for these timelines
    // (ProRes HQ): PQ inside a nest and as an angle stay PQ under `source`; a PQ clip then an SDR
    // nest is refused under `source`; HLG inside a nest is an HLG master under `hlg`.
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("colour-programme-nests");
    let pq = hdr_clip(&dir, "smpte2084");
    let hlg = hdr_clip(&dir, "arib-std-b67");
    let sdr = dir.join("sdr.mov");
    tm::ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "color=c=gray:s=64x36:r=25:d=1",
        "-c:v",
        "prores_ks",
        "-profile:v",
        "3",
        "-color_primaries",
        "bt709",
        "-color_trc",
        "bt709",
        "-colorspace",
        "bt709",
        "-movflags",
        "+write_colr",
        &s(&sdr),
    ]);
    let file = |id: &str, p: &Path| json!({"id": id, "name": id, "src": s(p), "type": "video", "duration": 1});
    let child = |id: &str, p: &Path| {
        json!({"name": format!("child-{id}"), "width": 64, "height": 36, "fps": 25, "media": [file(id, p)],
            "clips": [{"id": "inner", "mediaId": id, "type": "video", "track": 1, "start": 0, "duration": 1, "in": 0}]})
    };
    let codec = splice_media::encode::VideoCodec::parse("prores_hq").unwrap();
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let mut program = |p: &Project, space, stop| {
        splice_engine::export::range_profiles(&mut e, p, 0, stop, space, codec)
            .and_then(|profiles| splice_engine::export::choose_program(space, codec, &profiles))
    };
    let source = splice_engine::ColorSpace::Source;
    let hlg_space = splice_engine::ColorSpace::Hlg;
    let pq_program = Some(splice_engine::colour::Program { signal: splice_render::SignalCurve::Pq });
    let hlg_program = Some(splice_engine::colour::Program { signal: splice_render::SignalCurve::Hlg });

    // PQ inside a nest.
    let nested_pq = project(json!({"name": "a", "width": 64, "height": 36, "fps": 25,
        "media": [nest_item("n", child("p", &pq), 1.0)],
        "clips": [{"id": "c", "mediaId": "n", "type": "video", "track": 1, "start": 0, "duration": 1, "in": 0}]}));
    assert_eq!(program(&nested_pq, source, 25).unwrap(), pq_program, "PQ inside a nest");

    // PQ as a multicam angle.
    let angle_pq = project(json!({"name": "b", "width": 64, "height": 36, "fps": 25,
        "media": [file("p", &pq), {"id": "mc", "name": "mc", "src": "", "type": "video", "duration": 1,
                                    "multicam": {"angles": [{"mediaId": "p"}]}}],
        "clips": [{"id": "c", "mediaId": "mc", "type": "video", "track": 1, "start": 0, "duration": 1, "in": 0,
                   "multicamAngle": 0}]}));
    assert_eq!(program(&angle_pq, source, 25).unwrap(), pq_program, "PQ as a multicam angle");

    // A PQ clip, then an SDR nest: mixed, refused under `source`.
    let mixed = project(json!({"name": "c", "width": 64, "height": 36, "fps": 25,
        "media": [file("p", &pq), nest_item("n", child("s", &sdr), 1.0)],
        "clips": [{"id": "a", "mediaId": "p", "type": "video", "track": 1, "start": 0, "duration": 0.4, "in": 0},
                  {"id": "b", "mediaId": "n", "type": "video", "track": 1, "start": 0.4, "duration": 0.6, "in": 0}]}));
    let err = program(&mixed, source, 25).unwrap_err().to_string();
    assert!(err.contains("one HDR color space"), "{err}");
    // Its PQ part alone is a PQ master (the SDR nest draws nothing there).
    assert_eq!(program(&mixed, source, 10).unwrap(), pq_program);

    // HLG inside a nest, exported as HLG.
    let nested_hlg = project(json!({"name": "d", "width": 64, "height": 36, "fps": 25,
        "media": [nest_item("n", child("h", &hlg), 1.0)],
        "clips": [{"id": "c", "mediaId": "n", "type": "video", "track": 1, "start": 0, "duration": 1, "in": 0}]}));
    assert_eq!(program(&nested_hlg, hlg_space, 25).unwrap(), hlg_program, "HLG inside a nest");
    assert_eq!(program(&nested_hlg, source, 25).unwrap(), hlg_program);

    // A nest of titles only has no colour of its own, as a title outside one: the HLG or PQ picture
    // under it decides.
    let titles = json!({"name": "titles", "width": 64, "height": 36, "fps": 25, "media": [],
        "clips": [{"id": "t", "mediaId": null, "type": "title", "track": 1, "start": 0, "duration": 1, "in": 0,
                   "title": "NAME"}]});
    for (file_of, space, want) in
        [(&hlg, hlg_space, hlg_program), (&hlg, source, hlg_program), (&pq, source, pq_program)]
    {
        let p = project(json!({"name": "e", "width": 64, "height": 36, "fps": 25,
            "media": [file("m", file_of), nest_item("n", titles.clone(), 1.0)],
            "clips": [{"id": "a", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 1, "in": 0},
                      {"id": "b", "mediaId": "n", "type": "video", "track": 2, "start": 0, "duration": 1, "in": 0}]}));
        assert_eq!(program(&p, space, 25).unwrap(), want, "titles in a nest over HDR");
    }
}
