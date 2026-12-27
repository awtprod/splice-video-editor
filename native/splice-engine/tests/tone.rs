//! Tone, vibrance and the curves over hue, brightness and saturation drawn by the engine: the
//! shader against the same chain on the CPU, ramps that must rise without an edge, what comes back
//! from over white, neutral values, and the same picture in every place one is drawn.

mod common;

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use splice_engine::colour::{ChainCache, SourceLight};
use splice_engine::plan::{Strictness, plan_frame};
use splice_engine::{Engine, EngineOptions};
use splice_model::Project;
use splice_render::{Gpu, SignalCurve};
use splice_testmedia as tm;

const CODE: f32 = 1.0 / 1023.0;
const LUMA: [f32; 3] = [0.2126, 0.7152, 0.0722];
const TONES: [&str; 4] = ["highlights", "shadows", "whites", "blacks"];
/// Strong and weak colours all round the circle, and greys from under black to over white.
const COLOURS: [[f64; 3]; 14] = [
    [0.7, 0.15, 0.15],
    [0.75, 0.45, 0.15],
    [0.6, 0.6, 0.1],
    [0.15, 0.6, 0.2],
    [0.1, 0.55, 0.6],
    [0.15, 0.25, 0.7],
    [0.6, 0.15, 0.55],
    [0.5, 0.45, 0.4],
    [0.4, 0.45, 0.5],
    [-0.04; 3],
    [0.1; 3],
    [0.5; 3],
    [0.95; 3],
    [1.08; 3],
];

fn project(value: &Value) -> Project {
    splice_model::migrate::open_any(&value.to_string()).expect("project opens").project
}

fn with(mut a: Value, b: Value) -> Value {
    a.as_object_mut().unwrap().extend(b.as_object().unwrap().clone());
    a
}

fn chart(dir: &Path) -> (PathBuf, Vec<[f32; 3]>) {
    let path = dir.join("chart.mkv");
    let stored = tm::chart(&path, &COLOURS, false, 48, "");
    (path, stored)
}

/// A grey ramp over every code of a video-range file, 4 to 1019, one code a pixel.
fn ramp(dir: &Path) -> PathBuf {
    let path = dir.join("ramp.mkv");
    let source = "nullsrc=s=1016x16:r=24:d=1,format=yuv444p10le,geq=lum='4+X':cb=512:cr=512,\
                  setparams=range=tv:colorspace=bt709:color_trc=bt709:color_primaries=bt709";
    tm::ffmpeg(&["-f", "lavfi", "-i", source, "-c:v", "ffv1", "-color_range", "tv", &path.to_string_lossy()]);
    path
}

fn media(path: &Path) -> Value {
    json!({"id": "m", "name": "m", "src": path, "type": "video", "duration": 1})
}

fn clip(more: Value) -> Value {
    with(json!({"id": "c", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 1, "in": 0}), more)
}

fn sequence(size: (u32, u32), media: Value, clips: Value) -> Value {
    json!({"name": "s", "width": size.0, "height": size.1, "fps": 24, "media": media, "clips": clips})
}

const CHART: (u32, u32) = (tm::PATCH * COLOURS.len() as u32, tm::PATCH);

fn single(path: &Path, more: Value) -> Project {
    project(&sequence(CHART, json!([media(path)]), json!([clip(more)])))
}

struct Rig {
    engine: Engine,
    gpu: common::TestGpu,
}

impl Rig {
    fn new() -> Option<Rig> {
        let gpu = common::gpu()?;
        Some(Rig { engine: Engine::new(&gpu, EngineOptions::default()), gpu })
    }

    fn pixels(&mut self, p: &Project, frame: i64, size: (u32, u32)) -> Vec<f32> {
        let gpu: &Gpu = &self.gpu;
        let (tex, _, _) = self.engine.render_frame(gpu, p, frame, size.0, size.1, Strictness::Monitor).expect("render");
        splice_render::read_texture(gpu, &tex).expect("read back").2
    }

    /// The middle of each patch of a chart.
    fn patches(&mut self, p: &Project, frame: i64, size: (u32, u32)) -> Vec<[f32; 3]> {
        let px = self.pixels(p, frame, size);
        let n = COLOURS.len() as u32;
        (0..n)
            .map(|i| {
                let at = (((size.1 / 2) * size.0 + (2 * i + 1) * size.0 / n / 2) * 4) as usize;
                [px[at], px[at + 1], px[at + 2]]
            })
            .collect()
    }

    fn chart(&mut self, path: &Path, color: Value) -> Vec<[f32; 3]> {
        self.patches(&single(path, json!({"color": color})), 0, CHART)
    }

    /// The green of a ramp's middle row.
    fn ramp(&mut self, path: &Path, more: Value) -> Vec<f32> {
        let size = (1016, 16);
        let px = self.pixels(&project(&sequence(size, json!([media(path)]), json!([clip(more)]))), 0, size);
        px[(8 * size.0 * 4) as usize..].chunks(4).take(size.0 as usize).map(|p| p[1]).collect()
    }
}

fn close(what: &str, got: &[[f32; 3]], want: &[[f32; 3]], codes: f32) {
    assert_eq!(got.len(), want.len(), "{what}");
    for (i, (g, w)) in got.iter().zip(want).enumerate() {
        let far = (0..3).map(|c| (g[c] - w[c]).abs()).fold(0.0, f32::max);
        assert!(far <= codes * CODE, "{what}: patch {i}: {g:?} for {w:?}");
    }
}

fn luma(v: [f32; 3]) -> f32 {
    (0..3).map(|c| LUMA[c] * v[c]).sum()
}

fn chroma(v: [f32; 3]) -> f32 {
    v[0].max(v[1]).max(v[2]) - v[0].min(v[1]).min(v[2])
}

fn hue(v: [f32; 3]) -> f64 {
    splice_engine::colour::hue_of(v[0].into(), v[1].into(), v[2].into()) * 360.0
}

/// Everything at once, with the grade's own controls round it.
fn all() -> Value {
    json!({"exposure": 0.3, "temperature": 15, "contrast": 110, "saturation": 120,
        "highlights": -70, "shadows": 60, "whites": 35, "blacks": -45, "vibrance": 55,
        "grade": {"gamma": [0.1, 0, -0.05, 0], "hueSat": [[0.2, 1.2], [0.7, 0.8]],
            "hueHue": [[0.0, 20], [0.4, -35], [0.8, 10]], "hueBrightness": [[0.1, 0.8], [0.6, 1.3]],
            "brightnessSat": [[0, 0.4], [0.5, 1.2], [1, 0.9]], "satSat": [[0, 1.4], [0.6, 0.9], [1, 0.7]]}})
}

#[test]
fn the_shader_draws_what_the_chain_says() {
    let Some(mut r) = Rig::new() else { return };
    let dir = tm::scratch("tone-gpu");
    let (path, stored) = chart(&dir);
    // Its keyframes: half way from one setting to the other.
    let keys = json!({"highlights": [{"time": 0, "value": -100}, {"time": 0.5, "value": 100}],
        "vibrance": [{"time": 0, "value": 80}, {"time": 0.5, "value": -80}]});
    let mut one = all();
    one["highlights"] = json!(40);
    for (what, more, frame) in [
        ("still", json!({"color": all()}), 0),
        ("tone alone", json!({"color": {"shadows": 80, "blacks": 50}}), 0),
        (
            "darker, then lifted",
            json!({"color": {"exposure": -1.5, "temperature": -60, "contrast": 115, "saturation": 120,
            "shadows": 100, "whites": 60, "vibrance": 40}}),
            0,
        ),
        ("curves alone", json!({"color": {"grade": {"hueHue": [[0.0, 60], [0.5, 0]]}}}), 0),
        ("keyframes", json!({"color": one, "keyframes": keys}), 3),
        ("keyframes alone", json!({"keyframes": keys}), 6),
    ] {
        let p = single(&path, more);
        let plan = plan_frame(&p, frame, Strictness::Monitor).unwrap();
        assert!(plan.notices.is_empty(), "{what}: {:?}", plan.notices);
        let colour = plan.layers().next().unwrap().colour.as_ref().expect("graded");
        let mix = colour.b.as_ref().map_or(0.0, |b| b.1 as f32);
        let chain = ChainCache::default().chain(&p.clips[0], colour, SourceLight::Sdr).unwrap();
        let want: Vec<[f32; 3]> = stored.iter().map(|v| chain.evaluate(*v, mix)).collect();
        close(what, &r.patches(&p, frame, CHART), &want, 1.2);
    }
}

/// At 0, with curves on their middle line and with nothing at all the picture is the same, bit for
/// bit, and no colour stage is made.
#[test]
fn neutral_values_change_nothing() {
    let Some(mut r) = Rig::new() else { return };
    let dir = tm::scratch("tone-neutral");
    let (path, _) = chart(&dir);
    let zero = json!({"highlights": 0, "shadows": 0, "whites": 0, "blacks": 0, "vibrance": 0});
    let flat = json!({"hueHue": [[0.0, 0], [0.5, 0]], "hueBrightness": [[0.2, 1]], "brightnessSat": [[0, 1], [1, 1]],
        "satSat": [[0.1, 1], [0.7, 1]]});
    let plan = |p: &Project| plan_frame(p, 0, Strictness::Monitor).unwrap().layers().next().unwrap().colour.is_some();
    for base in [json!({}), json!({"exposure": 0.4, "saturation": 130, "grade": {"gamma": [0, 0.1, 0, 0]}})] {
        let mut with_zero = with(base.clone(), zero.clone());
        with_zero["grade"] = with(flat.clone(), base.get("grade").cloned().unwrap_or(json!({})));
        let (plain, zeroed) = (single(&path, json!({"color": base})), single(&path, json!({"color": with_zero})));
        assert!(r.pixels(&plain, 0, CHART) == r.pixels(&zeroed, 0, CHART), "{base}");
        assert_eq!(plan(&plain), plan(&zeroed), "{base}");
    }
}

/// Whatever the setting, a ramp over every code of the file comes out rising, with no step or edge
/// that was not in it.
#[test]
fn a_ramp_stays_a_ramp() {
    let Some(mut r) = Rig::new() else { return };
    let dir = tm::scratch("tone-ramp");
    let path = ramp(&dir);
    let plain = r.ramp(&path, json!({}));
    assert!(plain[0] < -0.05 && plain[1015] > 1.08, "{} {}", plain[0], plain[1015]);
    for bits in 0..16 {
        let mut color = json!({"exposure": if bits % 3 == 0 { 0.7 } else { 0.0 }});
        for (i, name) in TONES.iter().enumerate() {
            color[*name] = json!(if bits >> i & 1 == 1 { 100 } else { -100 });
        }
        let v = r.ramp(&path, json!({"color": color}));
        for (i, w) in v.windows(2).enumerate() {
            // (At its end every Rec. 709 grade is cut at black and white, as without the tone.)
            let cut = !(0.004..0.996).contains(&w[1]);
            assert!(w[1] >= w[0], "{color}: code {} is {} after {}", i + 5, w[1], w[0]);
            // (The target holds 11 bits: two codes may be one value there, four are not.)
            assert!(cut || i < 3 || w[1] > v[i - 3], "{color}: code {} is lost", i + 5);
            assert!(w[1] - w[0] < 6.0 * CODE, "{color}: a step of {} at {}", (w[1] - w[0]) / CODE, i + 5);
        }
        // The slope changes slowly: over 16 codes by less than a quarter.
        let inside: Vec<f32> = v.iter().copied().filter(|v| (0.004..0.996).contains(v)).collect();
        let slope: Vec<f32> = inside.windows(17).map(|w| (w[16] - w[0]) / (16.0 * CODE)).collect();
        if bits % 3 != 0 {
            let edge = slope.windows(17).map(|w| (w[16] - w[0]).abs()).fold(0.0, f32::max);
            assert!(edge < 0.35, "{color}: an edge of {edge}");
        }
    }
}

/// A picture made darker or warmer and then lifted keeps its light parts apart: only what comes
/// over white is cut there.
#[test]
fn what_is_darker_and_lifted_is_not_cut_below_white() {
    let bases = [
        json!({"exposure": -0.7}),
        json!({"exposure": -2.0}),
        json!({"exposure": -4.0, "contrast": 120}),
        json!({"temperature": 100}),
        json!({"exposure": -1.0, "temperature": -80, "tint": 60, "brightness": 90}),
    ];
    let evaluate = |color: &Value| {
        let clip = single(Path::new("none.mkv"), json!({"color": color})).clips[0].clone();
        let plan = splice_engine::colour::plan(&clip, &[], 0.0).expect("graded");
        let chain = ChainCache::default().chain(&clip, &plan, SourceLight::Sdr).unwrap();
        move |x: f32| chain.evaluate([x; 3], 0.0)
    };
    for (base, bits) in bases.iter().flat_map(|b| (0..16).map(move |bits| (b, bits))) {
        let mut color = base.clone();
        for (i, name) in TONES.iter().enumerate() {
            color[*name] = json!(if bits >> i & 1 == 1 { 100 } else { -100 });
        }
        let (of, plain) = (evaluate(&color), evaluate(base));
        // To the brightest code of the file; where it is cut without them, it may be with them.
        let v: Vec<[f32; 3]> = (0..=273).map(|i| of(i as f32 / 250.0)).collect();
        for (i, w) in v.windows(2).enumerate() {
            let [low, high] = [i, i + 1].map(|i| plain(i as f32 / 250.0));
            for c in 0..3 {
                let cut = w[1][c] < 0.002 || w[1][c] > 0.998 || high[c] <= low[c];
                assert!(
                    cut || w[1][c] > w[0][c],
                    "{color}: channel {c} stays at {} from {}",
                    w[1][c],
                    i as f32 / 250.0
                );
            }
        }
    }
    // Next to neutral the tone changes next to nothing.
    for base in bases {
        let mut touched = base.clone();
        touched["shadows"] = json!(1);
        let (a, b) = (evaluate(&base), evaluate(&touched));
        for i in 0..=200 {
            let x = i as f32 / 250.0;
            let far = (0..3).map(|c| (a(x)[c] - b(x)[c]).abs()).fold(0.0, f32::max);
            assert!(far < 0.006, "{base}: {far} at {x}");
        }
    }
}

/// Vibrance leaves a grey alone, also where brightness and contrast cut it off under a lowered
/// exposure; and there too the first tick of a tone control changes next to nothing.
#[test]
fn the_first_tick_brings_back_nothing_that_was_cut() {
    let at = |color: Value, x: f32| {
        let clip = single(Path::new("none.mkv"), json!({"color": color})).clips[0].clone();
        let plan = splice_engine::colour::plan(&clip, &[], 0.0).expect("graded");
        ChainCache::default().chain(&clip, &plan, SourceLight::Sdr).unwrap().evaluate([x; 3], 0.0)[1]
    };
    for base in
        [json!({"exposure": -1, "brightness": 200}), json!({"exposure": -2, "contrast": 180}), json!({"exposure": -1})]
    {
        for x in [0.3, 0.8, 0.95, 1.08] {
            let was = at(base.clone(), x);
            for v in [1, 100, -100] {
                let now = at(with(base.clone(), json!({"vibrance": v})), x);
                assert!((was - now).abs() < 1e-3, "{base} at {x}, vibrance {v}: {was} {now}");
            }
            for name in TONES {
                let now = at(with(base.clone(), json!({name: 0.1})), x);
                assert!((was - now).abs() < 4e-3, "{base} at {x}, {name}: {was} {now}");
                // Nor does the whole of it: down is darker, or as it was.
                for v in [-10, -50, -100] {
                    let now = at(with(base.clone(), json!({name: v})), x);
                    assert!(now < was + 1e-3, "{base} at {x}, {name} {v}: {was} {now}");
                }
            }
        }
    }
}

/// What vibrance strengthens in a picture made darker is under white: nothing of it is cut.
#[test]
fn vibrance_under_white_cuts_no_colour() {
    let at = |color: &Value, v: [f32; 3]| {
        let clip = single(Path::new("none.mkv"), json!({"color": color})).clips[0].clone();
        let plan = splice_engine::colour::plan(&clip, &[], 0.0).expect("graded");
        let chain = ChainCache::default().chain(&clip, &plan, SourceLight::Sdr).unwrap();
        (0..=250).map(|i| chain.evaluate(v.map(|c| c * i as f32 / 250.0), 0.0)).collect::<Vec<_>>()
    };
    let bases = [
        json!({"exposure": -2}),
        json!({"temperature": 100}),
        json!({"exposure": -2, "contrast": 150}),
        json!({"exposure": -1, "brightness": 140, "shadows": 60}),
    ];
    for (base, ramp) in
        bases.iter().flat_map(|b| [[1.0, 0.5, 0.5], [0.3, 0.3, 1.0], [0.6, 1.0, 0.7], [1.0, 0.8, 0.3]].map(|r| (b, r)))
    {
        let (plain, vivid) = (at(base, ramp), at(&with(base.clone(), json!({"vibrance": 100})), ramp));
        let strong = (0..3).max_by(|a, b| ramp[*a].total_cmp(&ramp[*b])).unwrap();
        let of = |v: &[[f32; 3]], i: usize| (v[i][strong], v[i + 1][strong]);
        for i in 0..250 {
            let ((a, b), (c, d)) = (of(&plain, i), of(&vivid, i));
            assert!(b <= a || d > c || d > 0.998 || d < 0.002, "{base} {ramp:?}: stays at {d} from {i}");
        }
    }
}

/// Whatever the controls say, a ramp of any colour stands still only where it does without the tone
/// (cut by brightness, contrast or the file's end), at white, or in the crushed blacks.
#[test]
fn no_tone_makes_a_flat_patch_under_white() {
    const STEPS: usize = 125;
    let ramp = |color: &Value, of: [f32; 3]| {
        let clip = single(Path::new("none.mkv"), json!({"color": color})).clips[0].clone();
        let plan = splice_engine::colour::plan(&clip, &[], 0.0);
        let chain = plan.map(|p| ChainCache::default().chain(&clip, &p, SourceLight::Sdr).unwrap());
        let at = |i: usize| of.map(|c| c * i as f32 / STEPS as f32);
        (0..=STEPS).map(|i| chain.as_ref().map_or(at(i), |c| c.evaluate(at(i), 0.0))).collect::<Vec<_>>()
    };
    let check = |base: &Value, tone: &Value, of: [f32; 3]| {
        let (plain, toned) = (ramp(base, of), ramp(&with(base.clone(), tone.clone()), of));
        for c in 0..3 {
            let still = |i: usize| toned[i][c] == toned[i + 1][c] && toned[i + 1][c] == toned[i + 2][c];
            // (With room for a cut that the two reach at the same place, but for rounding.)
            let cut = |i: usize| plain[i + 2][c] - plain[i][c] < 1e-4;
            let dark = (0..=STEPS).take_while(|i| toned[*i][c] == toned[0][c]).count();
            for (i, v) in toned.iter().enumerate().take(STEPS - 1).skip(dark) {
                assert!(
                    !still(i) || cut(i) || v[c] > 0.998,
                    "{base} {tone} {of:?}: channel {c} stays at {} from {}",
                    v[c],
                    i as f32 / STEPS as f32
                );
            }
        }
    };
    // Darkened by brightness or contrast after the tone; a weak channel drawn up to the luma.
    for (base, tone, of) in [
        (json!({"brightness": 50}), json!({"highlights": 100, "whites": 100}), [1.0; 3]),
        (json!({"contrast": 40}), json!({"highlights": 100, "whites": 100}), [1.0; 3]),
        (json!({"brightness": 50}), json!({"vibrance": 100}), [1.0, 0.5, 0.5]),
        (json!({"exposure": -2, "temperature": 100, "tint": 100}), json!({"vibrance": -100}), [1.0; 3]),
        (json!({"temperature": 100}), json!({"vibrance": -100}), [0.6, 1.0, 0.95]),
    ] {
        check(&base, &tone, of);
    }
    // And a few hundred settings drawn by lot, the same ones each time.
    let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
    let mut lot = |low: f64, high: f64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (low + (high - low) * (seed >> 11) as f64 / (1u64 << 53) as f64).round()
    };
    for _ in 0..600 {
        let (mut base, mut tone) = (json!({}), json!({}));
        for (name, low, high) in [
            ("exposure", -4.0, 2.0),
            ("temperature", -100.0, 100.0),
            ("tint", -100.0, 100.0),
            ("brightness", 20.0, 200.0),
            ("contrast", 20.0, 200.0),
        ] {
            if lot(0.0, 1.0) == 1.0 {
                base[name] = json!(lot(low, high));
            }
        }
        for name in TONES.into_iter().chain(["vibrance"]) {
            if lot(0.0, 1.0) == 1.0 {
                tone[name] = json!(lot(-100.0, 100.0));
            }
        }
        let of = [0; 3].map(|_| lot(2.0, 10.0) as f32 / 10.0);
        check(&base, &tone, if lot(0.0, 2.0) == 0.0 { [1.0; 3] } else { of });
    }
}

/// A curve all but level beside a steep one: a slope over it is more than a number holds.
#[test]
fn a_curve_as_good_as_level_is_drawn() {
    let bits = [
        json!({"grade": {"brightnessSat": [[0, 0], [0.5, 1e-310], [1, 2]]}}),
        json!({"grade": {"curves": {"master": [[0, 0], [0.5, 1e-310], [1, 1]]}}}),
        json!({"grade": {"curves": {"red": [[0, 0], [0.5, 1e-200], [1, 1]]}}}),
    ];
    for color in bits {
        let clip = single(Path::new("none.mkv"), json!({"color": color})).clips[0].clone();
        let plan = splice_engine::colour::plan(&clip, &[], 0.0).expect("graded");
        let chain = ChainCache::default().chain(&clip, &plan, SourceLight::Sdr).unwrap();
        for x in [0.1, 0.4, 0.6, 0.9] {
            let v = chain.evaluate([x, x / 2.0, x / 2.0], 0.0);
            assert!(v.iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v)), "{color} at {x}: {v:?}");
        }
    }
}

/// A stopwatch on a control that stays at 0 changes no pixel of a fade between other keyframes.
#[test]
fn neutral_keyframes_do_not_touch_the_others() {
    let fade = json!({"exposure": [{"time": 0, "value": -1}, {"time": 2, "value": 1}]});
    let at = |keys: &Value, color: Value, t: f64, x: f32| {
        let clip = single(Path::new("none.mkv"), json!({"color": color, "keyframes": keys})).clips[0].clone();
        let plan = splice_engine::colour::plan(&clip, &[], t).expect("graded");
        let mix = plan.b.as_ref().map_or(0.0, |b| b.1 as f32);
        ChainCache::default().chain(&clip, &plan, SourceLight::Sdr).unwrap().evaluate([x; 3], mix)
    };
    for name in ["vibrance", "shadows"] {
        let keyed = with(fade.clone(), json!({name: [{"time": 1, "value": 0}]}));
        for t in [0.0, 0.5, 1.0, 1.4, 2.0] {
            assert_eq!(at(&keyed, json!({}), t, 0.4), at(&fade, json!({}), t, 0.4), "{name} at {t}");
        }
        // They still stand over the control's own value.
        let over = at(&keyed, json!({name: 80}), 0.5, 0.4);
        assert_eq!(over, at(&fade, json!({}), 0.5, 0.4), "{name}");
        // And with one that is not neutral all count.
        let moving = with(fade.clone(), json!({name: [{"time": 1, "value": 0}, {"time": 2, "value": 60}]}));
        assert_ne!(at(&moving, json!({}), 1.0, 0.4), at(&fade, json!({}), 1.0, 0.4), "{name}");
    }
    // Alone they are no colour work at all.
    let clip = single(Path::new("none.mkv"), json!({"keyframes": {"vibrance": [{"time": 1, "value": 0}]}}));
    assert!(splice_engine::colour::plan(&clip.clips[0], &[], 0.5).is_none());
}

/// Each control moves its own part of the ramp in its own direction, and what is over white in the
/// file comes under it.
#[test]
fn each_tone_moves_its_own_part() {
    let Some(mut r) = Rig::new() else { return };
    let dir = tm::scratch("tone-parts");
    let path = ramp(&dir);
    let plain = r.ramp(&path, json!({}));
    // At 3, 15, 50, 85 and 100 per cent of white, and the brightest code.
    let at = [86, 191, 498, 805, 936, 1015];
    let mut moved = |color: Value| {
        let v = r.ramp(&path, json!({"color": color}));
        at.map(|i| v[i] - plain[i])
    };
    let still = |d: &[f32]| d.iter().all(|v| v.abs() < 0.001);
    for sign in [1.0f32, -1.0] {
        let v = 100.0 * sign;
        let d = moved(json!({"blacks": v})).map(|x| x * sign);
        assert!(d[0] > 0.02 && (sign < 0.0 || d[0] > d[1]) && still(&d[2..5]), "blacks {v}: {d:?}");
        let d = moved(json!({"shadows": v})).map(|x| x * sign);
        assert!(d[1] > 0.05 && d[1] > d[2] && still(&d[3..5]), "shadows {v}: {d:?}");
        let d = moved(json!({"highlights": v})).map(|x| x * sign);
        assert!(d[3] > 0.05 && d[3] > d[2] && still(&d[..2]), "highlights {v}: {d:?}");
        let d = moved(json!({"whites": v})).map(|x| x * sign);
        // (White turned up is cut at white.)
        let own = if sign > 0.0 { d[3] > 0.08 } else { d[4] > 0.12 && d[4] > 1.5 * d[3] };
        assert!(own && still(&d[..3]), "whites {v}: {d:?}");
    }
    let v = r.ramp(&path, json!({"color": {"highlights": -100}}));
    assert!(v[1015] < 0.95 && v[1015] - v[936] > 0.02, "over white: {} beside {}", v[1015], v[936]);
    // An exposure does not cut before the highlights are brought down.
    let v = r.ramp(&path, json!({"color": {"exposure": 0.5, "highlights": -100, "whites": -100}}));
    assert!(v[936] < 0.98 && v[936] - v[805] > 0.02, "exposed: {} beside {}", v[936], v[805]);
}

#[test]
fn vibrance_strengthens_weak_colours_and_spares_skin() {
    let Some(mut r) = Rig::new() else { return };
    let dir = tm::scratch("tone-vibrance");
    let (path, _) = chart(&dir);
    let plain = r.chart(&path, json!({}));
    let much = |v: &[[f32; 3]], i: usize| chroma(v[i]) / chroma(plain[i]);
    let up = r.chart(&path, json!({"vibrance": 100}));
    // The weak blue, the as weak colour of skin, and the strong blue.
    assert!(much(&up, 8) > 1.55, "{}", much(&up, 8));
    assert!(much(&up, 7) - 1.0 < 0.6 * (much(&up, 8) - 1.0), "{}", much(&up, 7));
    assert!((1.0..1.12).contains(&much(&up, 5)), "{}", much(&up, 5));
    let down = r.chart(&path, json!({"vibrance": -100}));
    assert!(much(&down, 8) < 0.5 && much(&down, 5) > 0.9, "{} {}", much(&down, 8), much(&down, 5));
    for v in [&up, &down] {
        for i in (0..COLOURS.len()).filter(|i| ![9, 13].contains(i)) {
            assert!((luma(v[i]) - luma(plain[i])).abs() < 1.5 * CODE, "luma of {i}");
            assert!(i < 9 || chroma(v[i]) < 1.5 * CODE, "grey {i}: {:?}", v[i]);
        }
    }
}

#[test]
fn each_curve_changes_what_it_reads_and_nothing_else() {
    let Some(mut r) = Rig::new() else { return };
    let dir = tm::scratch("tone-curves");
    let (path, _) = chart(&dir);
    let plain = r.chart(&path, json!({}));
    let mut curve = |name: &str, points: Value| r.chart(&path, json!({"grade": {name: points}}));
    // Every hue 40 degrees on: the luma stays, greys stay.
    let v = curve("hueHue", json!([[0.3, 40]]));
    for i in 0..7 {
        let turned = (hue(v[i]) - hue(plain[i])).rem_euclid(360.0);
        assert!((20.0..60.0).contains(&turned), "colour {i}: {turned}");
        // (Out of the primaries the end of the grade cuts it.)
        let cut = v[i].iter().any(|c| !(0.001..0.999).contains(c));
        assert!(cut || (luma(v[i]) - luma(plain[i])).abs() < 1.5 * CODE, "colour {i}: {:?}", v[i]);
    }
    let plain: Vec<_> = plain.iter().map(|p| p.map(|c| c.clamp(0.0, 1.0))).collect();
    close("greys", &v[9..], &plain[9..], 0.6);
    // Blue alone made darker: a peak at 236 degrees with its feet a sixth away.
    let blue = hue(plain[5]) / 360.0;
    let v = curve("hueBrightness", json!([[blue - 0.15, 1], [blue, 0.5], [blue + 0.15, 1]]));
    assert!((luma(v[5]) / luma(plain[5]) - 0.5).abs() < 0.02, "{}", luma(v[5]) / luma(plain[5]));
    for i in [0, 1, 2, 3, 9, 10, 11, 12, 13] {
        close("the rest", &v[i..=i], &plain[i..=i], 1.0);
    }
    // A curve over the hues goes round: a point either side of red works on red.
    let v = curve("hueBrightness", json!([[0.05, 0.5], [0.2, 1], [0.8, 1], [0.95, 0.5]]));
    assert!((luma(v[0]) / luma(plain[0]) - 0.5).abs() < 0.03, "{}", luma(v[0]) / luma(plain[0]));
    // Colour out of the dark parts: the blue (luma .26) loses its own, the orange (.49) keeps it.
    let v = curve("brightnessSat", json!([[0, 0], [0.27, 0], [0.45, 1], [1, 1]]));
    assert!(chroma(v[5]) < 2.0 * CODE && (luma(v[5]) - luma(plain[5])).abs() < 1.5 * CODE, "{:?}", v[5]);
    close("bright colours", &v[1..=1], &plain[1..=1], 1.0);
    // The weak colours stronger, the strong as they were.
    let v = curve("satSat", json!([[0, 1.8], [0.3, 1.8], [0.6, 1], [1, 1]]));
    for i in [7, 8] {
        assert!((chroma(v[i]) / chroma(plain[i]) - 1.8).abs() < 0.05, "{i}: {:?}", v[i]);
    }
    close("strong colours", &v[..7], &plain[..7], 1.0);
}

/// On a timeline, in a nest, in an adjustment clip over the picture, at half size: one picture.
#[test]
fn every_place_draws_the_same_picture() {
    let Some(mut r) = Rig::new() else { return };
    let dir = tm::scratch("tone-places");
    let (path, _) = chart(&dir);
    let color = json!({"color": all()});
    let want = r.chart(&path, all());
    let plain = r.chart(&path, json!({}));
    let far = (0..5).map(|i| (want[i][1] - plain[i][1]).abs()).fold(0.0, f32::max);
    assert!(far > 0.05, "the grade does something");
    let shown = |v: &[[f32; 3]]| -> Vec<[f32; 3]> { v.iter().map(|p| p.map(|c| c.clamp(0.0, 1.0))).collect() };
    let half = r.patches(&single(&path, color.clone()), 0, (CHART.0 / 2, CHART.1 / 2));
    close("half size", &half, &want, 1.0);
    let inner = sequence(CHART, json!([media(&path)]), json!([clip(color.clone())]));
    let nest = json!({"id": "n", "name": "n", "src": "", "type": "video", "duration": 1, "nestedProject": inner});
    let nested =
        |more: Value| project(&sequence(CHART, json!([nest]), json!([with(clip(more), json!({"mediaId": "n"}))])));
    let got = r.patches(&nested(json!({})), 0, CHART);
    close("a nest", &shown(&got), &shown(&want), 1.0);
    let adjustment = json!({"id": "adj", "name": "Adjustment", "src": "", "type": "video", "duration": 3600,
        "nativeGenerator": 1_414_680_150, "adjustment": true});
    let over = with(clip(color), json!({"id": "a", "mediaId": "adj", "track": 2}));
    let p = project(&sequence(CHART, json!([media(&path), adjustment]), json!([clip(json!({})), over])));
    let got = r.patches(&p, 0, CHART);
    close("an adjustment clip", &shown(&got), &shown(&want), 1.0);
}

/// A camera's log: the tone works on the light before it is rolled off, in a Rec. 709 programme
/// and in an HDR one alike, where nothing it brightens goes over the top.
#[test]
fn light_is_toned_before_the_roll_off() {
    let Some(mut r) = Rig::new() else { return };
    let dir = tm::scratch("tone-log");
    let (curve, _) = splice_media::camera::camera("sony-slog3").expect("a camera");
    // Greys at 0.02, 0.18, 0.9 (white), 1.8, 3.6, 7 times reference light.
    let light = [0.02, 0.18, 0.9, 1.8, 3.6, 7.0];
    let mut patches = vec![[0.0; 3]; COLOURS.len()];
    for (p, l) in patches.iter_mut().zip(light) {
        *p = [(curve.encode(l) * 1023.0 - 64.0) / 876.0; 3];
    }
    let path = dir.join("log.mkv");
    tm::chart(&path, &patches, false, 24, "");
    let source = with(media(&path), json!({"inputColor": {"space": "sony-slog3"}}));
    let of = |color: Value| project(&sequence(CHART, json!([source]), json!([clip(json!({"color": color}))])));
    for hdr in [false, true] {
        let program = hdr.then_some(splice_engine::colour::Program { signal: SignalCurve::Pq });
        r.engine.set_program(program).unwrap();
        let mut green = |color: Value| -> Vec<f32> {
            r.patches(&of(color), 0, CHART)[..light.len()].iter().map(|p| p[1]).collect()
        };
        let plain = green(json!({}));
        let down = green(json!({"highlights": -100}));
        let up = green(json!({"highlights": 100, "whites": 100, "shadows": 100, "blacks": 100}));
        let steps = |v: &[f32]| v.windows(2).map(|w| w[1] - w[0]).fold(f32::MAX, f32::min);
        for v in [&plain, &down, &up] {
            assert!(steps(v) > 0.004 && v[5] < 1.0, "hdr {hdr}: {v:?}");
        }
        assert!((down[0] - plain[0]).abs() < 0.002, "hdr {hdr}: the shadows stay");
        assert!(plain[3] - down[3] > 0.03 && plain[5] - down[5] > 0.01, "hdr {hdr}: {plain:?} {down:?}");
        // The dark parts come up in both.
        assert!(up[0] - plain[0] > 0.05 && up[1] > plain[1], "hdr {hdr}: {plain:?} {up:?}");
    }
    r.engine.set_program(None).unwrap();
}

/// What needs the whole Rec. 709 chain is refused in an HDR master, by name, as hue against
/// saturation is; tone and vibrance are not.
#[test]
fn an_hdr_master_refuses_the_curves_only() {
    let Some(mut r) = Rig::new() else { return };
    let dir = tm::scratch("tone-master");
    let path = dir.join("pq.mkv");
    tm::chart(&path, &COLOURS, false, 24, "color_primaries=bt2020:color_trc=smpte2084");
    r.engine.set_program(Some(splice_engine::colour::Program { signal: SignalCurve::Pq })).unwrap();
    let mut said = |color: Value| {
        let p = single(&path, json!({"color": color}));
        r.engine.render_frame(&r.gpu, &p, 0, p.width, p.height, Strictness::Export).err().map(|e| e.to_string())
    };
    assert_eq!(said(json!({"highlights": -50, "shadows": 20, "vibrance": 40})), None);
    let no = said(json!({"grade": {"hueHue": [[0.1, 20]]}})).expect("refused");
    assert!(no.contains("Curves"), "{no}");
    assert_eq!(said(json!({"grade": {"hueHue": [[0.1, 0]]}})), None, "a flat one is none");
}
