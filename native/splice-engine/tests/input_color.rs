//! A media item's input colour drawn by the engine: charts of known scene light, recorded with
//! the makers' own curves, against what that light is on a Rec. 709 timeline, in every place a
//! picture is drawn; what a grade can bring back; and HDR and log sources in an HDR master.

mod common;

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use splice_engine::plan::Strictness;
use splice_engine::{Engine, EngineOptions, SequenceId};
use splice_media::camera::{self, CameraCurve};
use splice_media::{ColorInfo, Primaries, VideoDecoder};
use splice_model::Project;
use splice_model::input_color::SPACES;
use splice_render::{Gpu, SignalCurve};
use splice_testmedia as tm;

/// One code value at 10 bits.
const CODE: f32 = 1.0 / 1023.0;

/// Scene light of the chart's patches, in the camera's own primaries: black, shadows, mid grey, a
/// white card, two and four stops over it, and colours.
const LIGHT: [[f64; 3]; 10] = [
    [0.0; 3],
    [0.02; 3],
    [0.18; 3],
    [0.9; 3],
    [3.6; 3],
    [7.0; 3],
    [0.5, 0.2, 0.15],
    [0.1, 0.35, 0.12],
    [0.08, 0.12, 0.5],
    [2.5, 1.2, 0.4],
];

fn project(value: Value) -> Project {
    splice_model::migrate::open_any(&value.to_string()).expect("project opens").project
}

fn s(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// The signal a camera records for light: code values in a video- or full-range file.
fn recorded(curve: CameraCurve, light: f64, full: bool) -> f64 {
    let x = curve.encode(light);
    // Written here from the documents' words, not from `Levels`.
    if curve.on_code_values() && !full { (x * 1023.0 - 64.0) / 876.0 } else { x }
}

fn log_chart(dir: &Path, space: &str, full: bool) -> (PathBuf, Vec<[f32; 3]>) {
    let (curve, _) = camera::camera(space).expect("a camera");
    let path = dir.join(format!("{space}-{full}.mkv"));
    let patches: Vec<[f64; 3]> = LIGHT.iter().map(|p| p.map(|v| recorded(curve, v, full))).collect();
    let stored = tm::chart(&path, &patches, full, 24, "");
    (path, stored)
}

/// What light is as a Rec. 709 signal: its primaries converted, the highlights rolled off (this
/// slice's rule: untouched to 0.3, everything the curve holds under 1), Rec. 709's curve.
/// Written out here so that the engine's own functions are not their own judge.
fn developed(space: &str, light: [f64; 3], gain: f64) -> [f32; 3] {
    let (curve, gamut) = camera::camera(space).unwrap();
    let m = gamut.conversion_to(Primaries::Bt709);
    let lin = [0, 1, 2].map(|r| (0..3).map(|c| m[r][c] * light[c]).sum::<f64>() * gain);
    let peak = curve.decode(1.0);
    let j = 0.3;
    let top = lin.iter().fold(1e-6f64, |a, b| a.max(*b));
    let a = -j * j * (peak - 1.0) / (j * j - 2.0 * j + peak);
    let b = (j * j - 2.0 * j * peak + peak) / (peak - 1.0);
    let k = if top <= j { 1.0 } else { (b * b + 2.0 * b * j + j * j) / (b - a) * (top + a) / (top + b) / top };
    lin.map(|v| {
        let v = v * k;
        (if v.abs() < 0.018 { 4.5 * v } else { v.signum() * (1.099 * v.abs().powf(0.45) - 0.099) }) as f32
    })
}

fn chart_project(path: &Path, input: Value, clip: Value) -> Project {
    let mut media = json!({"id": "m", "name": "m", "src": s(path), "type": "video", "duration": 1});
    media.as_object_mut().unwrap().extend(input.as_object().unwrap().clone());
    let mut c = json!({"id": "c", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 1, "in": 0});
    c.as_object_mut().unwrap().extend(clip.as_object().unwrap().clone());
    project(json!({"name": "chart", "width": tm::PATCH * LIGHT.len() as u32, "height": tm::PATCH, "fps": 24,
                   "media": [media], "clips": [c]}))
}

/// The middle of every patch of a rendered frame.
fn patches(engine: &mut Engine, gpu: &Gpu, p: &Project, frame: i64) -> Vec<[f32; 3]> {
    let (tex, _, _) = engine.render_frame(gpu, p, frame, p.width, p.height, Strictness::Monitor).expect("render");
    read(gpu, &tex)
}

fn read(gpu: &Gpu, tex: &splice_render::wgpu::Texture) -> Vec<[f32; 3]> {
    let (w, h, px) = splice_render::read_texture(gpu, tex).expect("read back");
    let half = tm::PATCH / 2;
    (0..w / tm::PATCH)
        .map(|i| {
            let at = (((h / 2) * w + i * tm::PATCH + half) * 4) as usize;
            [px[at], px[at + 1], px[at + 2]]
        })
        .collect()
}

fn close(what: &str, got: &[[f32; 3]], want: &[[f32; 3]], codes: f32) {
    assert_eq!(got.len(), want.len(), "{what}");
    for (i, (g, w)) in got.iter().zip(want).enumerate() {
        for c in 0..3 {
            assert!(
                (g[c] - w[c]).abs() <= codes * CODE,
                "{what}: patch {i} {}: {:.2} codes for {:.2}",
                ["R", "G", "B"][c],
                g[c] / CODE,
                w[c] / CODE
            );
        }
    }
}

/// The colour the decoder gives a chart, and the same read as `space`.
fn info(path: &Path, space: &str) -> ColorInfo {
    let mut d = VideoDecoder::open(path, &Default::default()).unwrap();
    let color = d.seek_frame(0).unwrap().color;
    color.with_override(&camera::input_override(space, false, &color).unwrap())
}

fn cameras() -> Vec<&'static str> {
    SPACES.iter().map(|s| s.0).filter(|s| camera::camera(s).is_some()).collect()
}

#[test]
fn every_camera_colour_gives_the_scene_its_rec709_picture() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("input-every");
    let mut e = Engine::new(&gpu, EngineOptions::default());
    assert_eq!(cameras().len(), 17);
    for space in cameras() {
        for full in [false, true] {
            let what = format!("{space}, {} range", if full { "full" } else { "video" });
            let (path, stored) = log_chart(&dir, space, full);
            let p = chart_project(&path, json!({"inputColor": {"space": space}}), json!({}));
            let got = patches(&mut e, &gpu, &p, 0);
            // The CPU path (thumbnails) on the very codes in the file: within a code.
            let color = info(&path, space);
            let cpu: Vec<[f32; 3]> = stored.iter().map(|v| splice_render::input::to_signal(&color, *v)).collect();
            close(&format!("{what}, GPU against CPU"), &got, &cpu, 1.0);
            // The light itself: a file holds it to the nearest code of log. In dark colours a
            // code of chroma is several of the picture, so those get more.
            let want: Vec<[f32; 3]> = LIGHT.iter().map(|l| developed(space, *l, 1.0)).collect();
            close(&what, &got[..6], &want[..6], 3.0);
            close(&what, &got[6..], &want[6..], 12.0);
            // Mid grey is Rec. 709's, and nothing the scene holds is lost at the top.
            assert!((got[2][1] - 0.409).abs() < 3.0 * CODE, "{what}: mid grey {}", got[2][1]);
            assert!(got[3][1] + 0.05 < got[4][1] && got[4][1] + 0.01 < got[5][1] && got[5][1] < 1.0, "{what}: {got:?}");
        }
    }
}

/// Turning the picture down after the transform brings back what is over white: exactly the
/// light the file holds, not a clipped white made grey.
#[test]
fn a_grade_brings_back_the_highlights_the_log_file_holds() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("input-recovery");
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let space = "sony-slog3-cine";
    let (path, _) = log_chart(&dir, space, false);
    let input = json!({"inputColor": {"space": space}});
    let grade =
        |e: &mut Engine, clip: Value, frame| patches(e, &gpu, &chart_project(&path, input.clone(), clip), frame);
    // Exposure: four stops down, seven times white is under mid tones and as it was filmed.
    let want: Vec<[f32; 3]> = LIGHT.iter().map(|l| developed(space, *l, 1.0 / 16.0)).collect();
    let down = grade(&mut e, json!({"color": {"exposure": -4}}), 0);
    close("exposure -4", &down[..6], &want[..6], 3.0);
    // The same from keyframes, at a key and between two.
    let keys = json!({"keyframes": {"exposure": [{"time": 0, "value": -4}, {"time": 0.5, "value": 0}]}});
    close("a keyframed exposure", &grade(&mut e, keys.clone(), 0), &down, 0.6);
    let open = grade(&mut e, json!({}), 0);
    let shown: Vec<_> = open.iter().map(|p| p.map(|v| v.clamp(0.0, 1.0))).collect();
    close("its other key", &grade(&mut e, keys.clone(), 23), &shown, 0.6);
    let half = grade(&mut e, keys, 6);
    assert!(down[4][1] + 0.05 < half[4][1] && half[4][1] + 0.01 < open[4][1], "{:?}", half[4]);
    // The wheels, on the rolled-off picture: the steps over white are still steps.
    let wheel = grade(&mut e, json!({"color": {"grade": {"gain": [1, 1, 1, 0.6]}}}), 0);
    assert!(wheel[4][1] - wheel[3][1] > 0.05 && wheel[5][1] - wheel[4][1] > 0.005, "{wheel:?}");
    // Read as Rec. 709 (no input colour) the same file is a flat picture: nothing like it.
    let raw = patches(&mut e, &gpu, &chart_project(&path, json!({}), json!({})), 0);
    assert!((raw[2][1] - open[2][1]).abs() < 0.02 && raw[1][1] > open[1][1] + 0.05, "{raw:?} {open:?}");
}

fn nest_of(p: &Value, d: f64) -> Value {
    json!({"id": "n", "name": "n", "src": "", "type": "video", "duration": d, "nestedProject": p})
}

/// A timeline, a nest, a multicam clip and its viewer, a subclip, an adjustment layer above and
/// an export all show the same pixels.
#[test]
fn every_place_draws_the_same_picture() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("input-places");
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let space = "panasonic-vlog";
    let (path, stored) = log_chart(&dir, space, false);
    let color = info(&path, space);
    // As shown, 0 to 1: a nest's own frame keeps no more than video range under black.
    let shown = |p: Vec<[f32; 3]>| -> Vec<[f32; 3]> { p.iter().map(|v| v.map(|c| c.clamp(0.0, 1.0))).collect() };
    let want = shown(stored.iter().map(|v| splice_render::input::to_signal(&color, *v)).collect());
    // A technical LUT in the same slot is drawn in the same places.
    let invert: Vec<f64> =
        (0..8).flat_map(|i| [1 - (i & 1), 1 - ((i >> 1) & 1), 1 - (i >> 2)]).map(f64::from).collect();
    let lut_want: Vec<[f32; 3]> = stored.iter().map(|v| v.map(|c| 1.0 - c.clamp(0.0, 1.0))).collect();
    for (name, input, want, codes) in [
        ("colour", json!({"inputColor": {"space": space}}), &want, 1.0),
        ("LUT", json!({"inputLut": {"size": 2, "data": invert}}), &lut_want, 1.0),
        // An item with both (another program's doing) uses its LUT.
        ("both", json!({"inputLut": {"size": 2, "data": invert}, "inputColor": {"space": space}}), &lut_want, 1.0),
    ] {
        let p = chart_project(&path, input.clone(), json!({}));
        let flat: Value = serde_json::from_str(&splice_model::migrate::export_reference(&p).to_string()).unwrap();
        let (w, h) = (p.width, p.height);
        let clip = |media: &str, more: Value| {
            let mut c =
                json!({"id": "c", "mediaId": media, "type": "video", "track": 1, "start": 0, "duration": 1, "in": 0});
            c.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            c
        };
        let sequence = |media: Value, clips: Value| {
            project(json!({"name": "s", "width": w, "height": h, "fps": 24, "media": media, "clips": clips}))
        };
        let source = flat["media"][0].clone();
        close(&format!("{name}: timeline"), &shown(patches(&mut e, &gpu, &p, 0)), want, codes);
        let nest = sequence(json!([nest_of(&flat, 1.0)]), json!([clip("n", json!({}))]));
        close(&format!("{name}: nest"), &shown(patches(&mut e, &gpu, &nest, 0)), want, codes);
        let sub = json!({"id": "s", "name": "s", "src": s(&path), "type": "video", "duration": 0.5,
                         "parentMediaId": "m", "subclipIn": 0.25, "subclipOut": 0.75});
        let sub = sequence(json!([source, sub]), json!([clip("s", json!({"duration": 0.5}))]));
        close(&format!("{name}: subclip"), &shown(patches(&mut e, &gpu, &sub, 0)), want, codes);
        let mc = json!({"id": "mc", "name": "mc", "src": "", "type": "video", "duration": 1,
                        "multicam": {"angles": [{"mediaId": "m"}, {"mediaId": "m"}], "audioMode": "camera1"}});
        let mc = sequence(json!([source, mc]), json!([clip("mc", json!({"multicamAngle": 1}))]));
        close(&format!("{name}: multicam"), &shown(patches(&mut e, &gpu, &mc, 0)), want, codes);
        // The multicam viewer (linear light, small tiles): the tile's patches at its middle row.
        let time = mc.frame_rate.frames(0);
        let pos = splice_engine::multicam_at(&mc, None, time).expect("on the multicam");
        let target = splice_render::Compositor::target(&gpu, 1360, 360).unwrap();
        let grid = e.render_multicam(&gpu, &mc, &SequenceId::Main, &pos, false, &target).unwrap();
        let [x, y, tw, th] = grid.tiles[0].rect;
        let (gw, _, px) = splice_render::read_texture(&gpu, &target).unwrap();
        // The tile's picture: the chart fitted inside its border.
        let wide = tw - 4.0;
        for (i, want) in want.iter().enumerate().take(6).skip(2) {
            let cx = (x + 2.0 + wide * (i as f64 + 0.5) / LIGHT.len() as f64) as u32;
            let at = (((y + th / 2.0) as u32 * gw + cx) * 4 + 1) as usize;
            // The viewer's light is the signal through Rec. 709's curve.
            let v = px[at];
            let signal = if v < 0.018 { 4.5 * v } else { 1.099 * v.powf(0.45) - 0.099 };
            assert!((signal - want[1]).abs() < 2.0 * CODE, "{name}: viewer patch {i}: {signal}");
        }
        // An adjustment layer that does nothing but be there grades the finished picture.
        let adj = json!({"id": "adj", "name": "adj", "src": "", "type": "video", "duration": 10, "adjustment": true,
                         "nativeGenerator": 1414680150});
        let mut top = clip("adj", json!({"color": {"exposure": 0.0, "saturation": 100}}));
        top["id"] = json!("top");
        top["track"] = json!(2);
        let over = sequence(json!([source, adj]), json!([clip("m", json!({})), top]));
        close(&format!("{name}: under an adjustment layer"), &shown(patches(&mut e, &gpu, &over, 0)), want, codes);
        // The export, as its file holds it (lossless, 10-bit 4:4:4).
        let out = dir.join(format!("{name}.mkv"));
        let codec = splice_media::encode::VideoCodec::parse("ffv1_444").unwrap();
        splice_engine::export::export(&mut e, &gpu, &p, &out, splice_engine::ExportOptions::picture(codec))
            .expect("export");
        let raw =
            tm::ffmpeg_output(&["-i", &s(&out), "-frames:v", "1", "-pix_fmt", "yuv444p10le", "-f", "rawvideo", "-"]);
        let px: Vec<f32> = raw.as_chunks::<2>().0.iter().map(|b| f32::from(u16::from_le_bytes(*b))).collect();
        let n = (w * h) as usize;
        let exported: Vec<[f32; 3]> = (0..LIGHT.len())
            .map(|i| {
                let at = ((h / 2) * w + i as u32 * tm::PATCH + tm::PATCH / 2) as usize;
                let (y, cb, cr) =
                    ((px[at] - 64.0) / 876.0, (px[n + at] - 512.0) / 896.0, (px[2 * n + at] - 512.0) / 896.0);
                let (r, b) = (y + 1.5748 * cr, y + 1.8556 * cb);
                [r, (y - 0.2126 * r - 0.0722 * b) / 0.7152, b]
            })
            .collect();
        close(&format!("{name}: export"), &shown(exported), want, 2.0);
    }
}

/// HLG and PQ chosen for a file that does not say so draw as a tagged file does.
#[test]
fn hlg_pq_and_rec709_can_be_chosen_over_what_a_file_says() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("input-chosen");
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let values: Vec<[f64; 3]> = (0..10).map(|i| [i as f64 / 10.0; 3]).collect();
    let untagged = dir.join("untagged.mkv");
    let stored = tm::chart(&untagged, &values, false, 24, "");
    for (space, trc) in [("hlg", "arib-std-b67"), ("pq", "smpte2084")] {
        let tagged = dir.join(format!("{space}.mkv"));
        tm::chart(&tagged, &values, false, 24, &format!("color_primaries=bt2020:color_trc={trc}"));
        let want = patches(&mut e, &gpu, &chart_project(&tagged, json!({}), json!({})), 0);
        let chosen = chart_project(&untagged, json!({"inputColor": {"space": space}}), json!({}));
        close(space, &patches(&mut e, &gpu, &chosen, 0), &want, 0.1);
        // The CPU path (thumbnails) maps the tone the same way.
        let mut d = VideoDecoder::open(&tagged, &Default::default()).unwrap();
        let color = d.seek_frame(0).unwrap().color;
        let cpu: Vec<_> = stored.iter().map(|v| splice_render::input::to_signal(&color, *v)).collect();
        close(&format!("{space} on the CPU"), &want, &cpu, 1.0);
        // Rec. 709 over the tag: the code values as they are.
        let plain = chart_project(&tagged, json!({"inputColor": {"space": "rec709"}}), json!({}));
        close(&format!("{space} read as Rec. 709"), &patches(&mut e, &gpu, &plain, 0), &stored, 0.5);
    }
}

fn pq_nits(e: f32) -> f64 {
    let (m1, m2) = (2610.0 / 16384.0, 2523.0 / 4096.0 * 128.0);
    let (c1, c2, c3) = (3424.0 / 4096.0, 2413.0 / 4096.0 * 32.0, 2392.0 / 4096.0 * 32.0);
    let p = f64::from(e).max(0.0).powf(1.0 / m2);
    10000.0 * ((p - c1).max(0.0) / (c2 - c3 * p)).powf(1.0 / m1)
}

/// An HDR source in an HDR master: exposure, white balance and wheels, keyframed too, work on
/// light over white, without cutting it at white.
#[test]
fn an_hdr_source_is_graded_in_an_hdr_master_without_clipping() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("input-hdr-master");
    // PQ greys at 50, 203, 400, 600, 800 cd/m² (and more, to fill the chart).
    let m1 = 2610.0 / 16384.0;
    let oetf = |nits: f64| {
        let p = (nits / 10000.0f64).powf(m1);
        ((3424.0 / 4096.0 + 2413.0 / 128.0 * p) / (1.0 + 2392.0 / 128.0 * p)).powf(2523.0 / 32.0)
    };
    let nits = [50.0, 203.0, 400.0, 600.0, 800.0, 50.0, 203.0, 400.0, 600.0, 800.0];
    let path = dir.join("pq.mkv");
    let values: Vec<[f64; 3]> = nits.iter().map(|n| [oetf(*n); 3]).collect();
    tm::chart(&path, &values, false, 24, "color_primaries=bt2020:color_trc=smpte2084");
    let mut e = Engine::new(&gpu, EngineOptions::default());
    e.set_program(Some(splice_engine::colour::Program { signal: SignalCurve::Pq })).unwrap();
    let light = |e: &mut Engine, clip: Value, frame| -> Vec<[f64; 3]> {
        patches(e, &gpu, &chart_project(&path, json!({}), clip), frame).iter().map(|p| p.map(pq_nits)).collect()
    };
    let near = |what: &str, got: f64, want: f64| {
        assert!((got / want - 1.0).abs() < 0.015, "{what}: {got:.1} cd/m² for {want:.1}");
    };
    let plain = light(&mut e, json!({}), 0);
    let up = light(&mut e, json!({"color": {"exposure": 1}}), 0);
    // A lift of nothing with a gain and a gamma: (gain · v)^(2^-gamma) on the 2.4-encoded light.
    let wheels = json!({"grade": {"gain": [1.1, 1, 1, 1], "gamma": [0, 0, 0, 0.1], "lift": [0, 0, 0, 0.02]}});
    let turned = light(&mut e, json!({"color": wheels}), 0);
    let keyed = json!({"keyframes": {"exposure": [{"time": 0, "value": 1}, {"time": 0.5, "value": 0}]}});
    let first = light(&mut e, keyed.clone(), 0);
    let last = light(&mut e, keyed, 23);
    for (i, n) in nits.iter().enumerate() {
        near("plain", plain[i][1], *n);
        near("exposure +1", up[i][1], 2.0 * n);
        near("keyframe 1", first[i][1], 2.0 * n);
        near("keyframe 2", last[i][1], *n);
        let v = (n / 203.0).powf(1.0 / 2.4);
        let want = |gain: f64| 203.0 * (gain * (v + 0.02 * (1.0 - v))).powf(2f64.powf(-0.1) * 2.4);
        // Red gained in Rec. 709 light, then written in BT.2020 (BT.2087's matrix).
        near("wheels, red", turned[i][0], 0.6274 * want(1.1) + 0.3726 * want(1.0));
        near("wheels, green", turned[i][1], 0.0691 * want(1.1) + 0.9309 * want(1.0));
    }
    // What is still graded in SDR only is refused, by name.
    let refuse = |clip: Value| {
        let mut e = Engine::new(&gpu, EngineOptions::default());
        e.set_program(Some(splice_engine::colour::Program { signal: SignalCurve::Pq })).unwrap();
        let p = chart_project(&path, json!({}), clip);
        e.render_frame(&gpu, &p, 0, p.width, p.height, Strictness::Export).err().map(|e| e.to_string())
    };
    for grade in [json!({"curves": {"master": [[0, 0], [0.5, 0.6], [1, 1]]}}), json!({"hueSat": [[0.1, 1.4]]})] {
        let message = refuse(json!({"color": {"grade": grade}})).expect("refused");
        assert!(message.contains("Curves, hue vs saturation and input LUTs"), "{message}");
    }
}

/// Camera log in a PQ master: mid grey sits beside an SDR clip's, light over white is brighter
/// than white and stays under the top, and an exposure works on it.
#[test]
fn a_log_source_keeps_its_highlights_in_an_hdr_master() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("input-log-hdr");
    let space = "arri-logc4";
    let (path, _) = log_chart(&dir, space, false);
    let mut e = Engine::new(&gpu, EngineOptions::default());
    e.set_program(Some(splice_engine::colour::Program { signal: SignalCurve::Pq })).unwrap();
    let light = |e: &mut Engine, clip: Value| -> Vec<f64> {
        let p = chart_project(&path, json!({"inputColor": {"space": space}}), clip);
        patches(e, &gpu, &p, 0).iter().map(|p| pq_nits(p[1])).collect()
    };
    let plain = light(&mut e, json!({}));
    // Rec. 709's curve on a 2.4 display with white at 203 cd/m².
    let sdr = |l: f64| 203.0 * (1.099 * l.powf(0.45) - 0.099).powf(2.4);
    for (i, l) in [(2usize, 0.18), (3, 0.9)] {
        assert!((plain[i] / sdr(l) - 1.0).abs() < 0.02, "{l}: {} for {}", plain[i], sdr(l));
    }
    assert!(plain[4] > 2.5 * plain[3] && plain[5] > plain[4] + 50.0 && plain[5] < 1000.0, "{plain:?}");
    let down = light(&mut e, json!({"color": {"exposure": -2}}));
    assert!((down[4] / sdr(0.9) - 1.0).abs() < 0.02, "two stops down: {} for {}", down[4], sdr(0.9));
    // The programme of an export counts it as SDR material: on its own it is a Rec. 709 master.
    let codec = splice_media::encode::VideoCodec::parse("prores_hq").unwrap();
    let p = chart_project(&path, json!({"inputColor": {"space": space}}), json!({}));
    let source = splice_engine::ColorSpace::Source;
    let profiles = splice_engine::export::range_profiles(&mut e, &p, 0, 24, source, codec).unwrap();
    assert_eq!(splice_engine::export::choose_program(source, codec, &profiles).unwrap(), None);
    // And a file read as HLG by choice is an HLG one.
    let hlg = chart_project(&path, json!({"inputColor": {"space": "hlg"}}), json!({}));
    let profiles = splice_engine::export::range_profiles(&mut e, &hlg, 0, 24, source, codec).unwrap();
    assert_eq!(profiles[0].0, splice_media::Transfer::Hlg);
}

/// A nest draws again when only a source's input colour changed.
#[test]
fn changing_an_input_colour_inside_a_nest_redraws_it() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("input-nest-cache");
    let (path, _) = log_chart(&dir, "sony-slog3", false);
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let nested = |space: &str| {
        let p = chart_project(&path, json!({"inputColor": {"space": space}}), json!({}));
        let flat = splice_model::migrate::export_reference(&p);
        project(json!({"name": "s", "width": p.width, "height": p.height, "fps": 24, "media": [nest_of(&flat, 1.0)],
            "clips": [{"id": "c", "mediaId": "n", "type": "video", "track": 1, "start": 0, "duration": 1, "in": 0}]}))
    };
    let a = patches(&mut e, &gpu, &nested("sony-slog3"), 0);
    let b = patches(&mut e, &gpu, &nested("sony-slog3-cine"), 0);
    assert!((a[6][0] - b[6][0]).abs() > 5.0 * CODE, "{:?} {:?}", a[6], b[6]);
}

/// A file that does not tag its matrix is read with the chosen input colour's, not with a guess,
/// also in a project whose rule wrote the guess down (`colorMatrix`, as the reference
/// application does on every untagged file).
#[test]
fn a_chosen_input_colour_states_the_matrix_of_an_untagged_file() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("input-matrix");
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let values = LIGHT.map(|p| p.map(|v| 0.1 + v.min(1.0) * 0.6));
    let file = |name: &str, tags: &str| {
        let path = dir.join(name);
        tm::chart(&path, &values, false, 24, tags);
        path
    };
    let untagged = file("untagged.mkv", "colorspace=unknown");
    let hdr = |trc: &str| format!("colorspace=bt2020nc:color_primaries=bt2020:color_trc={trc}");
    let hlg = (file("hlg.mkv", &hdr("arib-std-b67")), json!({}));
    let pq = (file("pq.mkv", &hdr("smpte2084")), json!({}));
    let bt709 = file("bt709.mkv", "");
    let log = json!({"inputColor": {"space": "sony-slog3"}});
    for (space, (tagged, input)) in [("hlg", hlg), ("pq", pq), ("sony-slog3", (bt709, log))] {
        let want = patches(&mut e, &gpu, &chart_project(&tagged, input, json!({})), 0);
        for rule in [json!({}), json!({"colorMatrix": "bt601"})] {
            let mut item = rule.clone();
            item["inputColor"] = json!({"space": space});
            let got = patches(&mut e, &gpu, &chart_project(&untagged, item, json!({})), 0);
            close(&format!("{space}, {rule}"), &got, &want, 0.1);
        }
    }
    // A matrix the file does tag is the file's to say, whatever colour is chosen.
    let sd = file("sd.mkv", "colorspace=smpte170m");
    let log = |path: &Path, rule: Value| {
        let mut item = rule;
        item["inputColor"] = json!({"space": "sony-slog3"});
        chart_project(path, item, json!({}))
    };
    let tagged = patches(&mut e, &gpu, &log(&sd, json!({})), 0);
    let stated = patches(&mut e, &gpu, &log(&untagged, json!({})), 0);
    assert!((tagged[7][1] - stated[7][1]).abs() > 5.0 * CODE, "{tagged:?} {stated:?}");
    // Nothing chosen: the project's word still counts.
    let plain = |e: &mut Engine, item: Value| patches(e, &gpu, &chart_project(&untagged, item, json!({})), 0);
    let (a, b) = (plain(&mut e, json!({"colorMatrix": "bt601"})), plain(&mut e, json!({"colorMatrix": "bt709"})));
    assert!((a[7][1] - b[7][1]).abs() > 5.0 * CODE, "{a:?} {b:?}");
}

/// The roll-off's top follows the exposure: no camera's log passes 1,000 cd/m² in an HDR master
/// however far it is turned up, and the highlights are still apart.
#[test]
fn a_log_source_turned_up_stays_under_the_top_of_an_hdr_master() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("input-log-top");
    let mut e = Engine::new(&gpu, EngineOptions::default());
    e.set_program(Some(splice_engine::colour::Program { signal: SignalCurve::Pq })).unwrap();
    for space in ["fujifilm-flog", "sony-slog3-cine", "arri-logc4"] {
        // The curve's whole range: up to the highest code a file can hold.
        let path = dir.join(format!("{space}.mkv"));
        let values: Vec<[f64; 3]> = (0..10).map(|i| [0.4 + i as f64 * (1.09 - 0.4) / 9.0; 3]).collect();
        tm::chart(&path, &values, false, 24, "");
        let color = |v: Value| json!({"color": v});
        for (clip, frame) in [
            (json!({}), 0),
            (color(json!({"exposure": 1})), 0),
            (color(json!({"exposure": 3})), 0),
            (color(json!({"exposure": 1, "temperature": 60})), 0),
            // Between two keyframes the top is that of the mixed exposure.
            (json!({"keyframes": {"exposure": [{"time": 0, "value": 0}, {"time": 1, "value": 3}]}}), 20),
        ] {
            let p = chart_project(&path, json!({"inputColor": {"space": space}}), clip.clone());
            let light: Vec<[f64; 3]> = patches(&mut e, &gpu, &p, frame).iter().map(|p| p.map(pq_nits)).collect();
            let top = light.iter().flatten().fold(0.0f64, |a, b| a.max(*b));
            assert!(top <= 1005.0, "{space} with {clip}: {top:.0} cd/m²");
            assert!(light.windows(2).all(|w| w[1][1] >= w[0][1] - 0.5), "{space} with {clip}: {light:?}");
            assert!(light[6][1] > light[4][1] + 1.0, "{space} with {clip}: {light:?}");
            // (LogC4 holds so much that its last steps are one 10-bit code.)
            assert!(space == "arri-logc4" || light[8][1] > light[6][1] + 4.0, "{space} with {clip}: {light:?}");
        }
    }
}

/// In an HDR master a log or HDR item with an input LUT is refused, a bypassed grade does
/// nothing at all, and the offset wheel works.
#[test]
fn hdr_masters_refuse_input_luts_and_honour_bypass_and_offset() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("input-hdr-rest");
    let grey: Vec<[f64; 3]> = (0..10).map(|i| [0.2 + i as f64 * 0.05; 3]).collect();
    let pq = dir.join("pq.mkv");
    tm::chart(&pq, &grey, false, 24, "color_primaries=bt2020:color_trc=smpte2084");
    let (log, _) = log_chart(&dir, "sony-slog3", false);
    let slog = json!({"inputColor": {"space": "sony-slog3"}});
    let hdr = || {
        let mut e = Engine::new(&gpu, EngineOptions::default());
        e.set_program(Some(splice_engine::colour::Program { signal: SignalCurve::Pq })).unwrap();
        e
    };
    let identity: Vec<f64> = (0..8).flat_map(|i| [i & 1, (i >> 1) & 1, i >> 2]).map(f64::from).collect();
    let lut = json!({"inputLut": {"size": 2, "data": identity}});
    for clip in [json!({}), json!({"color": {"grade": {"bypass": true}}})] {
        let p = chart_project(&pq, lut.clone(), clip.clone());
        let got = hdr().render_frame(&gpu, &p, 0, p.width, p.height, Strictness::Export).err().map(|e| e.to_string());
        assert!(got.as_deref().unwrap_or("drawn").contains("input LUTs are graded in Rec. 709 SDR"), "{clip}: {got:?}");
    }
    let grade = json!({"exposure": 1.5, "temperature": 40, "saturation": 50, "contrast": 130,
                       "grade": {"offset": [0, 0, 0, 0.1]}});
    let mut off = grade.clone();
    off["grade"]["bypass"] = json!(true);
    for (name, path, input) in [("PQ", &pq, json!({})), ("log", &log, slog.clone())] {
        for (master, mut e) in [("HDR", hdr()), ("SDR", Engine::new(&gpu, EngineOptions::default()))] {
            let mut of = |clip: Value| patches(&mut e, &gpu, &chart_project(path, input.clone(), clip), 0);
            let plain = of(json!({}));
            close(&format!("{name}, bypassed, {master}"), &of(json!({"color": off})), &plain, 0.0);
            let on = of(json!({"color": grade}));
            assert!((on[2][1] - plain[2][1]).abs() > 5.0 * CODE, "{name}, {master}: the grade does something");
        }
    }
    // The offset is added to the light as a 2.4 display's signal.
    let mut e = hdr();
    let mut light = |clip: Value| -> Vec<f64> {
        patches(&mut e, &gpu, &chart_project(&pq, json!({}), clip), 0).iter().map(|p| pq_nits(p[1])).collect()
    };
    let (plain, up) = (light(json!({})), light(json!({"color": {"grade": {"offset": [0, 0, 0, 0.05]}}})));
    for (a, b) in plain.iter().zip(&up) {
        let want = 203.0 * ((a / 203.0).powf(1.0 / 2.4) + 0.05).powf(2.4);
        assert!((b / want - 1.0).abs() < 0.015, "offset: {b:.2} cd/m² for {want:.2}");
    }
}

/// One grade on a log item and on an ordinary one is two chains, whichever is drawn first; and
/// "Source" looks at a file once for each way it is read.
#[test]
fn a_file_read_two_ways_is_graded_and_exported_as_both() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("input-two-ways");
    let (path, _) = log_chart(&dir, "sony-slog3", false);
    let grade = json!({"color": {"exposure": -1, "grade": {"gain": [1.1, 1, 1, 1]}}});
    let ways = [json!({"inputColor": {"space": "sony-slog3"}}), json!({}), json!({"inputColor": {"space": "hlg"}})]
        .map(|input| chart_project(&path, input, grade.clone()));
    let alone: Vec<_> =
        ways.iter().map(|p| patches(&mut Engine::new(&gpu, EngineOptions::default()), &gpu, p, 0)).collect();
    let mut e = Engine::new(&gpu, EngineOptions::default());
    for i in [0, 1, 2, 1, 0] {
        close(&format!("way {i} beside the others"), &patches(&mut e, &gpu, &ways[i], 0), &alone[i], 0.0);
    }
    let item = |id: &str, more: Value| {
        let mut m = json!({"id": id, "name": id, "src": s(&path), "type": "video", "duration": 1});
        m.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        m
    };
    let at = |id: &str, start: i64| json!({"id": format!("c{id}"), "mediaId": id, "type": "video", "track": 1, "start": start, "duration": 1, "in": 0});
    let p = project(json!({"name": "two", "width": 320, "height": 32, "fps": 24,
        "media": [item("a", json!({})), item("b", json!({"inputColor": {"space": "hlg"}}))],
        "clips": [at("a", 0), at("b", 1)]}));
    let codec = splice_media::encode::VideoCodec::parse("prores_hq").unwrap();
    let source = splice_engine::ColorSpace::Source;
    let seen: Vec<_> = splice_engine::export::range_profiles(&mut e, &p, 0, 48, source, codec).unwrap();
    let hlg: Vec<bool> = seen.iter().map(|c| c.0 == splice_media::Transfer::Hlg).collect();
    assert_eq!(hlg, [false, true], "{seen:?}");
}
