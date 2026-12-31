//! Auto balance and shot match against charts of known colours: a cast and an exposure put on
//! them are found and undone, what cannot be judged is refused in words.

mod common;

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use splice_engine::balance::{Control, Found, Refusal, auto, near};
use splice_engine::plan::Strictness;
use splice_engine::{Engine, EngineOptions};
use splice_model::Project;
use splice_testmedia as tm;

/// A scene: greys from black to white, skin, a strong red, a green and a sky.
const SCENE: [[f64; 3]; 16] = [
    [0.02; 3],
    [0.06; 3],
    [0.12; 3],
    [0.2; 3],
    [0.3; 3],
    [0.4; 3],
    [0.5; 3],
    [0.62; 3],
    [0.75; 3],
    [0.93; 3],
    [0.72, 0.52, 0.42],
    [0.55, 0.36, 0.28],
    [0.6, 0.12, 0.1],
    [0.2, 0.42, 0.15],
    [0.45, 0.6, 0.8],
    [0.25, 0.2, 0.16],
];
const GREYS: usize = 10;

fn with(mut a: Value, b: Value) -> Value {
    a.as_object_mut().unwrap().extend(b.as_object().unwrap().clone());
    a
}

fn file(dir: &Path, name: &str, patches: &[[f64; 3]]) -> PathBuf {
    let path = dir.join(name);
    tm::chart(&path, patches, false, 48, "");
    path
}

/// The scene through a filter and another exposure.
fn cast(gains: [f64; 3], lift: f64) -> Vec<[f64; 3]> {
    SCENE.iter().map(|p| [0, 1, 2].map(|c| p[c] * gains[c] + lift * (1.0 - p[c]))).collect()
}

/// A project with these files one after the other on V1, as clips "0", "1"…, with these settings.
fn project(files: &[(&Path, Value)]) -> Project {
    let media: Vec<Value> = (files.iter().enumerate())
        .map(|(i, (f, _))| json!({"id": format!("m{i}"), "name": format!("file {i}"), "src": f, "type": "video", "duration": 2}))
        .collect();
    let clips: Vec<Value> = (files.iter().enumerate())
        .map(|(i, (_, more))| {
            let c = json!({"id": i.to_string(), "mediaId": format!("m{i}"), "type": "video", "track": 1,
                "start": 2 * i, "duration": 2, "in": 0});
            with(c, more.clone())
        })
        .collect();
    let p = json!({"name": "s", "width": tm::PATCH * SCENE.len() as u32, "height": tm::PATCH, "fps": 24,
        "media": media, "clips": clips});
    splice_model::migrate::open_any(&p.to_string()).expect("project opens").project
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

    fn auto(&mut self, p: &Project, id: &str) -> Result<Found, Refusal> {
        auto(&mut self.engine, &self.gpu, p, id, &Control::default())
    }

    fn near(&mut self, p: &Project, id: &str, to: &str) -> Result<Found, Refusal> {
        near(&mut self.engine, &self.gpu, p, (id, to), &Control::default())
    }

    /// The colours of a clip's patches as the timeline shows them.
    fn shown(&mut self, p: &Project, id: &str) -> Vec<[f32; 3]> {
        let frame = p.frame_rate.frame_floor(p.clip(id).unwrap().start) + 5;
        let (tex, _, _) =
            self.engine.render_frame(&self.gpu, p, frame, p.width, p.height, Strictness::Monitor).expect("render");
        let (w, h, px) = splice_render::read_texture(&self.gpu, &tex).expect("read back");
        let at = |i: usize| ((h / 2 * w + i as u32 * tm::PATCH + tm::PATCH / 2) * 4) as usize;
        (0..SCENE.len()).map(|i| [px[at(i)], px[at(i) + 1], px[at(i) + 2]]).collect()
    }
}

fn put(p: &Project, id: &str, found: &Found) -> Project {
    let mut p = p.clone();
    let i = p.clips.position(id).unwrap();
    found.put(p.clips.make_mut(i).color.get_or_insert_with(Default::default));
    p
}

fn value(f: &Found, name: &str) -> f64 {
    f.values.iter().find(|v| v.0 == name).unwrap().1
}

fn spread(p: [f32; 3]) -> f32 {
    p[0].max(p[1]).max(p[2]) - p[0].min(p[1]).min(p[2])
}

fn why(r: Result<Found, Refusal>) -> String {
    match r {
        Err(Refusal::Cannot(why)) => why,
        other => panic!("not refused: {other:?}"),
    }
}

#[test]
fn a_cast_and_a_wrong_exposure_are_found() {
    let Some(mut r) = Rig::new() else { return };
    let dir = tm::scratch("balance-auto");
    for (name, gains, lift) in [
        ("warm-dark", [0.62, 0.52, 0.4], 0.0),
        ("cold", [0.8, 0.92, 1.08], 0.0),
        ("green-flat", [0.6, 0.7, 0.58], 0.12),
        ("bright", [1.16; 3], 0.0),
    ] {
        let f = file(&dir, &format!("{name}.mkv"), &cast(gains, lift));
        let p = project(&[(&f, json!({}))]);
        let before = r.shown(&p, "0");
        let found = r.auto(&p, "0").unwrap();
        assert!(!found.no_grey, "{name}");
        let p2 = put(&p, "0", &found);
        let after = r.shown(&p2, "0");
        // (Gains do not undo haze to the last bit.)
        let most = if lift > 0.0 { 0.045 } else { 0.025 };
        for (i, v) in after.iter().enumerate().take(GREYS).skip(2) {
            assert!(spread(*v) < most, "{name}: grey {i} is {v:?} ({found:?})");
        }
        assert!((0.86..0.99).contains(&after[9][1]), "{name}: white {:?}, {before:?}, {found:?}", after[9]);
        assert!(
            (-0.01..if lift > 0.0 { 0.1 } else { 0.05 }).contains(&after[0][1]),
            "{name}: black {:?} {found:?}",
            after[0]
        );
        assert!((0.38..0.62).contains(&after[6][1]), "{name}: the middle {:?} {found:?}", after[6]);
        // Asked again it says the same.
        assert_eq!(r.auto(&p2, "0").unwrap(), found, "{name}");
    }
    // A picture that has it all stays about what it is.
    let f = file(&dir, "good.mkv", &SCENE);
    let found = r.auto(&project(&[(&f, json!({}))]), "0").unwrap();
    assert!(
        found
            .values
            .iter()
            .all(|(n, v)| (v - if *n == "contrast" { 100.0 } else { 0.0 }).abs()
                < if *n == "exposure" { 0.1 } else { 12.0 }),
        "{found:?}"
    );
}

/// What is nearest to grey need not be the grey: under a lamp's light a blue sky is, and a face is
/// not far from it. The lit wall is meant, and by day the little grey behind a face.
#[test]
fn neither_a_sky_nor_a_face_is_taken_for_the_grey() {
    let Some(mut r) = Rig::new() else { return };
    let dir = tm::scratch("balance-sky-face");
    let of = |n: usize, a: [f64; 3], b: [f64; 3]| -> Vec<[f64; 3]> {
        let at = |i: usize| i as f64 / (n - 1) as f64;
        (0..n).map(|i| [0, 1, 2].map(|c| a[c] + (b[c] - a[c]) * at(i))).collect()
    };
    let (sky, wall) = (of(8, [0.47, 0.63, 0.84], [0.7, 0.8, 0.88]), of(5, [0.12; 3], [0.65; 3]));
    let skin = [0.88, 0.67, 0.56];
    let face = |n: usize| of(n, skin.map(|v| v * 0.3), skin);
    let things = vec![[0.67, 0.16, 0.17], [0.27, 0.45, 0.19], skin];
    // A filter in the light, on the signal.
    let warm = |p: [f64; 3]| [0, 1, 2].map(|c| p[c] * [0.525, 0.4, 0.23f64][c].powf(1.0 / 2.2));
    let street: Vec<_> = [wall, sky, things].concat().into_iter().map(warm).collect();
    let f = file(&dir, "street.mkv", &street);
    let p = project(&[(&f, json!({}))]);
    let found = r.auto(&p, "0").unwrap();
    let after = r.shown(&put(&p, "0", &found), "0");
    for (i, v) in after.iter().enumerate().take(5) {
        assert!(!found.no_grey && spread(*v) < 0.03, "wall {i} is {v:?} ({found:?})");
    }
    let near = [of(4, [0.15; 3], [0.7; 3]), face(10), vec![[0.1, 0.12, 0.3]; 2]].concat();
    let f = file(&dir, "near.mkv", &near);
    let found = r.auto(&project(&[(&f, json!({}))]), "0").unwrap();
    assert!(value(&found, "temperature").abs() < 8.0 && value(&found, "tint").abs() < 8.0, "{found:?}");
    let f = file(&dir, "face.mkv", &face(16));
    let found = r.auto(&project(&[(&f, json!({}))]), "0").unwrap();
    assert!(found.no_grey, "a face alone is no grey: {found:?}");
}

/// The wheels, the look and the secondaries are the user's own: they are not judged and stay.
#[test]
fn auto_looks_under_what_is_the_users_own() {
    let Some(mut r) = Rig::new() else { return };
    let dir = tm::scratch("balance-own");
    let f = file(&dir, "a.mkv", &cast([0.62, 0.52, 0.4], 0.0));
    let plain = r.auto(&project(&[(&f, json!({}))]), "0").unwrap();
    let grade = json!({"gain": [1.3, 1, 0.8, 1], "hueHue": [[0.0, 40]]});
    let lut = json!({"size": 2, "data": (0..8).flat_map(|_| [0.5, 0.4, 0.3]).collect::<Vec<f64>>()});
    let own = json!({"color": {"temperature": -70, "grade": grade, "lut": lut,
        "secondaries": [{"id": 1, "correction": {"exposure": 2}}]}});
    let p = project(&[(&f, own)]);
    let found = r.auto(&p, "0").unwrap();
    assert_eq!(found, plain, "nor does what the controls stood at before count");
    let c = put(&p, "0", &found);
    let (a, b) = (c.clip("0").unwrap().color.clone().unwrap(), p.clip("0").unwrap().color.clone().unwrap());
    assert!(a.grade == b.grade && a.lut == b.lut && a.secondaries == b.secondaries && a.temperature != b.temperature);
}

/// A wood, a painted wall and a red room have nothing grey: their colours are left alone, their
/// brightness is not.
#[test]
fn a_picture_without_grey_keeps_its_colours() {
    let Some(mut r) = Rig::new() else { return };
    let dir = tm::scratch("balance-no-grey");
    let of = |c: [f64; 3]| -> Vec<[f64; 3]> { (0..16).map(|i| c.map(|v| v * (0.1 + 0.05 * f64::from(i)))).collect() };
    let mut wall = vec![[0.36, 0.42, 0.5]; 15];
    wall.push([0.3, 0.05, 0.05]);
    // (Sand is a colour, though it is not as far from grey as the others.)
    let sand = of([0.6, 0.42, 0.27]);
    let (wood, red) = (of([0.35, 0.75, 0.2]), of([0.8, 0.2, 0.15]));
    for (name, patches) in [("wood", wood), ("red", red), ("sand", sand), ("wall", wall)] {
        let f = file(&dir, &format!("{name}.mkv"), &patches);
        let found = r.auto(&project(&[(&f, json!({}))]), "0").unwrap();
        let white_balance = found.values.iter().any(|v| ["temperature", "tint"].contains(&v.0));
        assert!(found.no_grey && !white_balance, "{name} {found:?}");
        assert!(value(&found, "exposure") > 0.1, "{name} {found:?}");
        // The user's own white balance stays, and the brightness is right with it.
        let own = project(&[(&f, json!({"color": {"temperature": 50, "tint": -20, "exposure": -1}}))]);
        let plain = found.values;
        let found = r.auto(&own, "0").unwrap();
        assert!(found.no_grey && found.values != plain, "{name} {found:?} and {plain:?}");
        let after = put(&own, "0", &found);
        let color = after.clip("0").unwrap().color.clone().unwrap();
        assert_eq!((color.temperature, color.tint), (Some(50.0), Some(-20.0)), "{name}");
        let light = r.shown(&after, "0").into_iter().map(|p| 0.2126 * p[0] + 0.7152 * p[1] + 0.0722 * p[2]);
        let light = light.fold(0.0, f32::max);
        assert!((0.5..1.0).contains(&light), "{name}: {light} {found:?}");
    }
}

#[test]
fn camera_log_is_balanced_in_its_light() {
    let Some(mut r) = Rig::new() else { return };
    let dir = tm::scratch("balance-log");
    let (curve, _) = splice_media::camera::camera("sony-slog3").expect("a camera");
    // The scene's light, a stop and a half too dark and through a warm filter.
    let light = |v: f64, c: usize| v.powf(2.2) * 2f64.powf(-1.5) * [1.2, 1.0, 0.8][c];
    let patches: Vec<[f64; 3]> =
        SCENE.iter().map(|p| [0, 1, 2].map(|c| (curve.encode(light(p[c], c)) * 1023.0 - 64.0) / 876.0)).collect();
    let f = file(&dir, "log.mkv", &patches);
    let mut p = project(&[(&f, json!({}))]);
    let m = std::sync::Arc::make_mut(&mut p.media[0]);
    m.input_color = serde_json::from_value(json!({"space": "sony-slog3"})).unwrap();
    let found = r.auto(&p, "0").unwrap();
    let after = r.shown(&put(&p, "0", &found), "0");
    for (i, v) in after.iter().enumerate().take(GREYS).skip(3) {
        assert!(spread(*v) < 0.03, "grey {i} is {v:?} ({found:?})");
    }
    assert!(value(&found, "exposure") > 0.8 && (0.83..0.98).contains(&after[9][1]), "{:?} {found:?}", after[9]);
}

#[test]
fn a_shot_is_brought_near_to_another() {
    let Some(mut r) = Rig::new() else { return };
    let dir = tm::scratch("balance-match");
    let good = file(&dir, "good.mkv", &SCENE);
    for (name, gains, lift, more) in [
        ("cold-dark", [0.55, 0.62, 0.74], 0.0, json!({})),
        ("warm-flat", [0.85, 0.75, 0.6], 0.1, json!({})),
        // Its own wheels count, and stay.
        ("wheels", [0.8; 3], 0.0, json!({"color": {"exposure": 1, "grade": {"gain": [1.15, 1, 0.9, 1]}}})),
    ] {
        let f = file(&dir, &format!("{name}.mkv"), &cast(gains, lift));
        let p = project(&[(&good, json!({})), (&f, more)]);
        let found = r.near(&p, "1", "0").unwrap();
        let p2 = put(&p, "1", &found);
        let (want, was, now) = (r.shown(&p, "0"), r.shown(&p, "1"), r.shown(&p2, "1"));
        let far = |v: &[[f32; 3]]| {
            let each =
                v.iter().zip(&want).take(12).flat_map(|(a, b)| (0..3).map(|c| (a[c] - b[c]).abs()).collect::<Vec<_>>());
            each.fold(0.0, f32::max)
        };
        assert!(far(&now) < 0.06 && far(&was) > 0.08, "{name}: {} from {}, {found:?}", far(&now), far(&was));
        assert!(found.left < 0.035 && found.before > 0.08, "{name}: {found:?}");
        assert_eq!(
            p2.clip("1").unwrap().color.as_ref().unwrap().grade,
            p.clip("1").unwrap().color.as_ref().and_then(|c| c.grade.clone())
        );
        let again = r.near(&p2, "1", "0").unwrap();
        assert_eq!(again.values, found.values, "{name}: asked again");
    }
    // As the other one is shown: with its grade and its look.
    let invert = json!({"size": 2, "data": [0.1,0.1,0.1, 0.7,0.1,0.1, 0.1,0.8,0.1, 0.7,0.8,0.1, 0.1,0.1,0.9, 0.7,0.1,0.9, 0.1,0.8,0.9, 0.7,0.8,0.9]});
    let p = project(&[(&good, json!({"color": {"lut": invert}})), (&good, json!({}))]);
    let found = r.near(&p, "1", "0").unwrap();
    let (want, now) = (r.shown(&p, "0"), r.shown(&put(&p, "1", &found), "1"));
    for i in 0..GREYS {
        assert!((0..3).all(|c| (want[i][c] - now[i][c]).abs() < 0.05), "{i}: {:?} {:?} {found:?}", want[i], now[i]);
    }
}

/// Bars round the picture, black frames in it, its place, its fades and its effects do not count.
#[test]
fn only_the_picture_counts() {
    let Some(mut r) = Rig::new() else { return };
    let dir = tm::scratch("balance-only");
    let f = file(&dir, "a.mkv", &cast([0.62, 0.52, 0.4], 0.1));
    let mut p = project(&[(&f, json!({}))]);
    let found = r.auto(&p, "0").unwrap();
    p.height *= 8;
    let barred = r.auto(&p, "0").unwrap();
    p.height /= 8;
    let good = r.shown(&put(&p, "0", &found), "0");
    let mut alike = |other: &Found| {
        let other = r.shown(&put(&p, "0", other), "0");
        assert!((0..16).all(|i| (0..3).all(|c| (good[i][c] - other[i][c]).abs() < 0.025)), "{good:?} {other:?}");
    };
    alike(&barred);
    let more = json!({"opacity": 20, "transform": {"scale": 30, "x": 40}, "fadeIn": 1.5, "enabled": false,
        "effects": {"crop": {"left": 60}, "blend": "multiply"}, "finish": {"grain": {"amount": 100}},
        "keyframes": {"opacity": [{"time": 0, "value": 0}]}});
    assert_eq!(r.auto(&project(&[(&f, more)]), "0").unwrap(), found);
    // Black at both ends of the shot.
    let raw = dir.join("ends.mkv");
    let blink = "drawbox=color=black:t=fill:enable='lt(t,0.7)+gt(t,1.4)'";
    tm::ffmpeg(&["-i", &f.to_string_lossy(), "-vf", blink, "-c:v", "ffv1", &raw.to_string_lossy()]);
    let ends = r.auto(&project(&[(&raw, json!({}))]), "0").unwrap();
    let other = r.shown(&put(&p, "0", &ends), "0");
    assert!((0..16).all(|i| (0..3).all(|c| (good[i][c] - other[i][c]).abs() < 0.025)), "{good:?} {other:?}");
}

#[test]
fn what_cannot_be_judged_is_refused_in_words() {
    let Some(mut r) = Rig::new() else { return };
    let dir = tm::scratch("balance-refused");
    let good = file(&dir, "good.mkv", &SCENE);
    let black = file(&dir, "black.mkv", &[[0.01; 3]; 16]);
    let even = file(&dir, "even.mkv", &[[0.3, 0.5, 0.4]; 16]);
    let p = project(&[(&good, json!({})), (&black, json!({})), (&even, json!({})), (&dir.join("gone.mkv"), json!({}))]);
    assert!(why(r.auto(&p, "1")).contains("is black"), "black");
    assert!(why(r.auto(&p, "2")).contains("one even colour"), "even");
    assert!(why(r.auto(&p, "3")).contains("cannot be measured"), "{}", why(r.auto(&p, "3")));
    assert!(why(r.auto(&p, "9")).contains("gone"));
    let told = why(r.near(&p, "0", "1"));
    assert!(told.starts_with("file 1: ") && told.contains("is black"), "{told}");
    assert!(why(r.near(&p, "0", "3")).contains("cannot be measured"));
    assert!(why(r.near(&p, "0", "0")).contains("another clip"));
    let keys =
        |name: &str| json!({"keyframes": {name: [{"time": 0, "value": if name == "saturation" { 105 } else { 1 }}]}});
    let p = project(&[
        (&good, keys("exposure")),
        (&good, keys("shadows")),
        (&good, keys("saturation")),
        (&good, json!({"color": {"grade": {"bypass": true}}})),
    ]);
    assert!(why(r.auto(&p, "0")).contains("keyframes of its exposure"));
    assert!(why(r.near(&p, "1", "2")).contains("keyframes of its shadows"));
    assert!(r.auto(&p, "1").is_ok() && r.auto(&p, "2").is_ok(), "what it does not set may have them");
    assert!(why(r.auto(&p, "3")).contains("Switch Bypass off"));
    // Stopped, it says nothing.
    let control = Control::default();
    control.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
    assert_eq!(auto(&mut r.engine, &r.gpu, &p, "2", &control), Err(Refusal::Cancelled));
}

/// Behind a LUT with steps the search sees no slope: what matched before is not made worse.
#[test]
fn a_match_never_leaves_a_clip_worse_than_it_was() {
    let Some(mut r) = Rig::new() else { return };
    let dir = tm::scratch("balance-steps");
    let halves: Vec<[f64; 3]> = (0..SCENE.len()).map(|i| [if i < SCENE.len() / 2 { 0.4 } else { 0.8 }; 3]).collect();
    let shot = file(&dir, "halves.mkv", &halves);
    let steps: Vec<f64> = (0..17)
        .flat_map(|i| {
            [if i < 5 {
                0.125
            } else if i < 9 {
                0.375
            } else {
                0.75
            }; 3]
        })
        .collect();
    let color = json!({"color": {"exposure": -1, "shadows": 3.3,
        "lut": {"size": 2, "data": vec![0.0; 24], "curve": {"size": 17, "data": steps}}}});
    let p = project(&[(&shot, color.clone()), (&shot, color)]);
    let found = r.near(&p, "1", "0").unwrap();
    assert!(put(&p, "1", &found) == p, "{found:?}");
    assert!(found.left < 1e-6, "{found:?}");
}

/// The few frames that are measured are decoded once each, not again for every value tried, though all
/// the frames between them would not fit in memory (minutes of 4K took minutes).
#[test]
fn frames_are_not_decoded_again_for_each_value_tried() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("balance-once");
    let master = file(&dir, "master.mov", &cast([0.62, 0.52, 0.4], 0.0));
    let bytes = tm::PATCH as usize * SCENE.len() * tm::PATCH as usize * 3;
    for (name, gop) in [("long.mov", "250"), ("intra.mov", "1")] {
        let f = dir.join(name);
        let (from, to) = (master.to_string_lossy(), f.to_string_lossy());
        tm::ffmpeg(&["-i", &from, "-c:v", "libx264", "-crf", "8", "-pix_fmt", "yuv420p10le", "-g", gop, &to]);
        let options = EngineOptions { cache_bytes: 8 * bytes, ..Default::default() };
        let mut engine = Engine::new(&gpu, options);
        let p = project(&[(&f, json!({}))]);
        auto(&mut engine, &gpu, &p, "0", &Control::default()).expect("balanced");
        let cache = engine.decoding_stats().0;
        assert_eq!((cache.misses, cache.evictions), (7, 0), "{name}: {cache:?}");
    }
}

/// Where a clip is on the frame says nothing of its colours: pinned, following something or in a scene it is
/// balanced as it is without.
#[test]
fn where_a_clip_is_put_does_not_matter() {
    let Some(mut r) = Rig::new() else { return };
    let dir = tm::scratch("balance-put");
    let f = file(&dir, "put.mkv", &cast([0.62, 0.52, 0.4], 0.0));
    let p = project(&[(&f, json!({}))]);
    let want = r.auto(&p, "0").unwrap();
    let list = |v: f64| json!([{"time": 0, "value": 0}, {"time": 1, "value": v}]);
    for (what, own) in [
        ("pinned", json!({"cornerPin": {"x1": 30, "y1": 20}})),
        ("its corners cross", json!({"keyframes": {"pin.x1": list(150.0), "pin.y1": list(150.0)}})),
        ("following", json!({"follow": {"clip": "other", "mask": 0, "home": [0.5, 0.5, 1, 0]}})),
        (
            "in a scene",
            json!({"placed": {"camera": "beef", "position": [0, 0, 5], "rotation": [0, 0, 0], "size": 2.0,
                "anchor": [0.5, 0.5]}}),
        ),
    ] {
        let q = project(&[(&f, own)]);
        assert_ne!(q.clips[0], p.clips[0], "{what}");
        let found = r.auto(&q, "0").unwrap_or_else(|e| panic!("{what}: {e:?}"));
        assert_eq!(format!("{found:?}"), format!("{want:?}"), "{what}");
    }
}
