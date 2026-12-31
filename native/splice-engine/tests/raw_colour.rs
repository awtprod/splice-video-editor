//! What a camera RAW clip is developed into, and how that is read: turned into the sequence's
//! colours every pair of colour space and curve gives the same picture, once, on the monitor and in
//! the export; switched off it is the decoder's own; what the reference shows stays as it is.

mod common;

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use splice_engine::plan::Strictness;
use splice_engine::{Engine, EngineOptions};
use splice_model::Project;
use splice_model::camera_raw::TRANSFORM;
use splice_raw::fixtures::{DngSpec, write_sequence};
use splice_render::Gpu;

fn dir(name: &str) -> PathBuf {
    let base = std::env::var_os("SPLICE_TEST_TMP").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    let d = base.join(format!("engine-raw-colour-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn project(first: &Path, media: Value, settings: Value) -> Project {
    let mut m = json!({"id": "r", "name": "A001_000001.dng", "src": first.to_string_lossy(), "type": "video",
        "duration": 0.5, "raw": true, "rawFormat": "cinemadng", "fps": 24});
    m.as_object_mut().unwrap().extend(media.as_object().unwrap().clone());
    let v = json!({"name": "raw", "width": 96, "height": 64, "fps": 24, "media": [m],
        "clips": [{"id": "c", "mediaId": "r", "type": "video", "track": 1, "start": 0, "duration": 0.5, "in": 0,
                   "rawSettings": settings}]});
    splice_model::migrate::open_any(&v.to_string()).expect("project opens").project
}

/// The six patches' R'G'B'.
fn patches(e: &mut Engine, gpu: &Gpu, p: &Project, strict: Strictness) -> Vec<[f32; 3]> {
    let (tex, _, _) = e.render_frame(gpu, p, 0, 96, 64, strict).expect("render");
    let (w, _, px) = splice_render::read_texture(gpu, &tex).expect("read back");
    [(16, 16), (48, 16), (80, 16), (16, 48), (48, 48), (80, 48)]
        .map(|(x, y): (u32, u32)| {
            let i = ((y * w + x) * 4) as usize;
            [px[i], px[i + 1], px[i + 2]]
        })
        .to_vec()
}

/// The largest difference, in 8-bit codes.
fn apart(a: &[[f32; 3]], b: &[[f32; 3]]) -> f32 {
    a.iter().flatten().zip(b.iter().flatten()).map(|(a, b)| (a - b).abs() * 255.0).fold(0.0, f32::max)
}

const SPACES: [&str; 4] = ["rec709", "rec2020", "bmd_wide_gamut_gen5", "arri_wide_gamut_3"];
const GAMMAS: [&str; 7] = ["rec709", "linear", "cinemadng_log", "bmd_film_gen5", "log3g10", "arri_logc3", "arri_logc4"];

fn look(space: &str, gamma: &str, turned: Value) -> Value {
    let mut s = json!({"colorSpace": space, "gamma": gamma});
    if !turned.is_null() {
        s[TRANSFORM] = turned;
    }
    s
}

/// What the reference's developer makes of the frame, as numbers.
fn developed(file: &Path, settings: &Value) -> Vec<[f32; 3]> {
    use splice_raw::develop::{Develop, Plane, Sensor};
    let (bytes, meta) = splice_raw::dng::read(file).unwrap();
    let data = splice_raw::dng::bayer_plane(&bytes, &meta).unwrap();
    let plane = Plane { width: meta.width, height: meta.height, data };
    let input = serde_json::from_value(settings.clone()).unwrap();
    let s = splice_raw::RawSettings::normalize(Some(&input), splice_raw::RawFormat::Cinemadng, None).unwrap();
    let d = Develop::new(&Sensor::from(&meta), &s, 1, "f").unwrap();
    let px = d.develop_cpu(&plane).unwrap();
    [(16, 16), (48, 16), (80, 16), (16, 48), (48, 48), (80, 48)]
        .map(|(x, y): (u32, u32)| [0, 1, 2].map(|c| f32::from(px[((y * d.out_width + x) * 3) as usize + c]) / 65535.0))
        .to_vec()
}

#[test]
fn turned_every_pair_is_the_same_picture_and_as_it_is_the_references() {
    let Some(gpu) = common::gpu() else { return };
    let d = dir("pairs");
    let file = write_sequence(&d, "A001_", 1, &DngSpec::default()).unwrap().remove(0);
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let plain = patches(&mut e, &gpu, &project(&file, json!({}), json!({})), Strictness::Export);
    let mut logs = None;
    for (space, gamma) in SPACES.iter().flat_map(|s| GAMMAS.map(|g| (*s, g))) {
        let turned = project(&file, json!({}), look(space, gamma, true.into()));
        let export = patches(&mut e, &gpu, &turned, Strictness::Export);
        let monitor = patches(&mut e, &gpu, &turned, Strictness::Monitor);
        assert!(apart(&export, &monitor) < 0.5, "{space} {gamma}: {export:?} {monitor:?}");
        // (A camera's log has its highlights rolled off, as with an input colour: below them it is the
        // finished picture, and in them every log gives the same.)
        if matches!(gamma, "rec709" | "linear" | "cinemadng_log") {
            assert!(apart(&export, &plain) < 1.0, "{space} {gamma}: {export:?} {plain:?}");
        } else {
            let greys = |p: &[[f32; 3]]| vec![p[0], p[5]];
            assert!(apart(&greys(&export), &greys(&plain)) < 1.0, "{space} {gamma}: {export:?} {plain:?}");
            assert!(apart(&export[..4], &plain[..4]) < 9.0, "{space} {gamma}: {export:?} {plain:?}");
            let log = logs.get_or_insert_with(|| export.clone());
            assert!(apart(&export, log) < 1.5, "{space} {gamma}: {export:?} {log:?}");
        }
        // Nobody chose it (a project of the reference), or switched off: the developer's own numbers.
        for off in [Value::Null, false.into()] {
            let s = look(space, gamma, off);
            let as_is = patches(&mut e, &gpu, &project(&file, json!({}), s.clone()), Strictness::Export);
            assert!(apart(&as_is, &developed(&file, &s)) < 0.4, "{s}: {as_is:?}");
        }
    }
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn what_the_file_says_a_lut_and_an_hdr_programme() {
    let Some(gpu) = common::gpu() else { return };
    let d = dir("where");
    let file = write_sequence(&d, "A001_", 1, &DngSpec::default()).unwrap().remove(0);
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let film = |on: Value| look("bmd_wide_gamut_gen5", "bmd_film_gen5", on);
    let mut draw = |media: Value, s: Value| patches(&mut e, &gpu, &project(&file, media, s), Strictness::Export);
    let turned = draw(json!({}), film(true.into()));
    let as_is = draw(json!({}), film(Value::Null));
    assert!(apart(&turned, &as_is) > 20.0);
    // The file's word counts for a clip that says nothing, the clip's before the file's.
    let says = json!({"rawDefaults": {TRANSFORM: true}});
    assert_eq!(draw(says.clone(), film(Value::Null)), turned);
    assert_eq!(draw(says, film(false.into())), as_is);
    // A technical LUT gets the log picture and does the turning: never both.
    let lut = json!({"inputLut": {"size": 2, "data": [0,0,0, 1,0,0, 0,1,0, 1,1,0, 0,0,1, 1,0,1, 0,1,1, 1,1,1]}});
    assert!(apart(&draw(lut.clone(), film(true.into())), &as_is) < 0.5);
    assert!(apart(&draw(lut, film(Value::Null)), &as_is) < 0.5);

    // In an HDR master it is the same light as the finished picture, but for the highlights.
    e.set_program(Some(splice_engine::colour::Program { signal: splice_render::SignalCurve::Pq })).unwrap();
    let mut draw = |s: Value| patches(&mut e, &gpu, &project(&file, json!({}), s), Strictness::Export);
    let (plain, turned, as_is) = (draw(json!({})), draw(film(true.into())), draw(film(Value::Null)));
    println!("{plain:?} {turned:?}");
    let dark = |p: &[[f32; 3]]| vec![p[0], p[5]];
    assert!(apart(&dark(&plain), &dark(&turned)) < 4.0, "{plain:?} {turned:?}");
    assert!(apart(&dark(&plain), &dark(&as_is)) > 10.0, "{as_is:?}");
    let _ = std::fs::remove_dir_all(&d);
}

/// The nest kept from before is not shown when only the reading changed.
#[test]
fn a_nest_follows_the_switch() {
    let Some(gpu) = common::gpu() else { return };
    let d = dir("nest");
    let file = write_sequence(&d, "A001_", 1, &DngSpec::default()).unwrap().remove(0);
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let nested = |on: Value| {
        let child = serde_json::to_value(splice_model::migrate::export_reference(&project(
            &file,
            json!({}),
            look("bmd_wide_gamut_gen5", "bmd_film_gen5", on),
        )))
        .unwrap();
        let v = json!({"name": "parent", "width": 96, "height": 64, "fps": 24,
            "media": [{"id": "n", "name": "child", "src": "", "type": "video", "duration": 0.5, "nestedSequence": "child",
                       "nestedProject": child}],
            "clips": [{"id": "outer", "mediaId": "n", "type": "video", "track": 1, "start": 0, "duration": 0.5, "in": 0}]});
        splice_model::migrate::open_any(&v.to_string()).unwrap().project
    };
    // On, off and not said (which here is off), each after each.
    for strict in [Strictness::Monitor, Strictness::Export] {
        let mut draw = |on: Value| patches(&mut e, &gpu, &nested(on), strict);
        let (none, on, off) = (draw(Value::Null), draw(true.into()), draw(false.into()));
        assert!(apart(&on, &off) > 20.0, "{strict:?}: {on:?} {off:?}");
        assert!(apart(&none, &off) < 0.1, "{strict:?}: {none:?} {off:?}");
        assert_eq!(draw(true.into()), on, "{strict:?}");
        assert_eq!(draw(Value::Null), none, "{strict:?}");
    }
    let _ = std::fs::remove_dir_all(&d);
}

/// In an HDR programme every curve is the light of the scene, linear too, from the deepest grey to
/// white: 2 % grey is 0.6 cd/m², 18 % is 23.8.
#[test]
fn every_curve_is_the_same_light_in_an_hdr_programme() {
    let Some(gpu) = common::gpu() else { return };
    let d = dir("hdr");
    let patches_of = [0.02, 0.09, 0.18, 0.36, 0.72, 0.95].map(|v| [v; 3]).to_vec();
    let file =
        write_sequence(&d, "A001_", 1, &DngSpec { patches: patches_of, ..Default::default() }).unwrap().remove(0);
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let nits = |v: f32| {
        let (m1, m2) = (2610.0 / 16384.0, 2523.0 / 32.0);
        let (c1, c2, c3) = (3424.0 / 4096.0, 2413.0 / 128.0, 2392.0 / 128.0);
        let p = f64::from(v).powf(1.0 / m2);
        10000.0 * ((p - c1).max(0.0) / (c2 - c3 * p)).powf(1.0 / m1)
    };
    for signal in [splice_render::SignalCurve::Pq, splice_render::SignalCurve::Hlg] {
        e.set_program(Some(splice_engine::colour::Program { signal })).unwrap();
        let mut draw = |s: Value, strict| patches(&mut e, &gpu, &project(&file, json!({}), s), strict);
        let plain = draw(json!({}), Strictness::Export);
        if signal == splice_render::SignalCurve::Pq {
            for (patch, is) in [(0, 0.6), (1, 9.0), (2, 23.8), (3, 58.3)] {
                assert!((nits(plain[patch][1]) - is).abs() < 0.1 + is * 0.02, "{patch}: {}", nits(plain[patch][1]));
            }
        }
        for (space, gamma) in SPACES.iter().flat_map(|s| GAMMAS.map(|g| (*s, g))) {
            for strict in [Strictness::Export, Strictness::Monitor] {
                let turned = draw(look(space, gamma, true.into()), strict);
                assert!(apart(&turned, &plain) < 0.6, "{signal:?} {space} {gamma}: {turned:?} {plain:?}");
            }
        }
    }
    let _ = std::fs::remove_dir_all(&d);
}

/// The picker's white balance, put into the settings, makes the place grey.
#[test]
fn a_picked_neutral_is_grey() {
    let Some(gpu) = common::gpu() else { return };
    let d = dir("neutral");
    let file = write_sequence(&d, "A001_", 1, &DngSpec::default()).unwrap().remove(0);
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let p = project(&file, json!({}), json!({}));
    let m = p.media.first().unwrap();
    // (The grey patch as the camera's own look has it is grey; seen in a warmer light it is not.)
    let (k, t) = splice_engine::camera_raw::neutral(m, &file, 0, (16.0 / 96.0, 16.0 / 64.0)).unwrap();
    let grey = |p: [f32; 3]| (p[0] - p[1]).abs().max((p[2] - p[1]).abs()) * 255.0;
    let mut draw = |k: f64, t: f64| {
        let s = json!({"decodeUsing": "clip", "kelvin": k, "tint": t});
        patches(&mut e, &gpu, &project(&file, json!({}), s), Strictness::Export)[0]
    };
    assert!(grey(draw(k, t)) < 1.5, "{k} {t}");
    assert!(grey(draw(k + 2500.0, t)) > 8.0);
    let why = splice_engine::camera_raw::neutral(m, &file, 0, (48.0 / 96.0, 16.0 / 64.0));
    println!("red patch: {why:?}");
    let _ = std::fs::remove_dir_all(&d);
}

/// A setting dragged at rest: the frame is read once, and developed again for every value. (At 6K,
/// for a look at the time: `SPLICE_RAW_DRAG=6144x3456`.)
#[test]
fn a_dragged_setting_reads_the_file_once() {
    let Some(gpu) = common::gpu() else { return };
    let size = std::env::var("SPLICE_RAW_DRAG").ok();
    let (w, h) = size
        .as_deref()
        .and_then(|s| s.split_once('x'))
        .map_or((960, 540), |(w, h)| (w.parse().unwrap(), h.parse().unwrap()));
    let d = dir("drag");
    let files = write_sequence(&d, "A001_", 3, &DngSpec { width: w, height: h, ..Default::default() }).unwrap();
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let (mut times, mut read) = (Vec::new(), Vec::new());
    for i in 0..30 {
        let s = json!({"decodeUsing": "clip", "exposure": f64::from(i) * 0.1 - 1.5, "debayer": "half"});
        let mut p = project(&files[0], json!({"width": w, "height": h}), s);
        (p.width, p.height) = (960, 540);
        let t = std::time::Instant::now();
        let (tex, _, r) = e.render_frame(&gpu, &p, 0, 960, 540, Strictness::Monitor).unwrap();
        gpu.device.poll(splice_render::wgpu::PollType::Wait { submission_index: None, timeout: None }).unwrap();
        times.push(t.elapsed().as_secs_f64() * 1e3);
        read.push(r.timings.decode_ms);
        drop(tex);
    }
    let (mut rest, mut again) = (times.split_off(1), read.split_off(1));
    rest.sort_by(f64::total_cmp);
    again.sort_by(f64::total_cmp);
    assert!(again[14] < read[0] / 4.0, "read again: {:.2} ms, {:.2} ms at first", again[14], read[0]);
    println!("{w}x{h} at half: first {:.0} ms, then {:.0} ms ({:.0} at most)", times[0], rest[14], rest[28]);
}
