//! Secondary corrections drawn by the engine: by the primary grade's arithmetic, at their place in
//! the order, the same in every place a picture is drawn, with their keyframes and windows on the
//! clip's picture; what the monitor alone shows; HDR masters.

mod common;

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use splice_engine::plan::{Strictness, plan_frame};
use splice_engine::{Engine, EngineOptions};
use splice_model::{ClipId, Project};
use splice_render::{Gpu, SignalCurve};
use splice_testmedia as tm;

const CODE: f32 = 1.0 / 1023.0;
/// Red, orange, green, blue, a faint red, greys.
const COLOURS: [[f64; 3]; 10] = [
    [0.7, 0.15, 0.15],
    [0.75, 0.45, 0.15],
    [0.15, 0.6, 0.2],
    [0.15, 0.25, 0.7],
    [0.5, 0.42, 0.42],
    [0.1; 3],
    [0.3; 3],
    [0.5; 3],
    [0.7; 3],
    [0.95; 3],
];

fn project(value: &Value) -> Project {
    splice_model::migrate::open_any(&value.to_string()).expect("project opens").project
}

fn chart(dir: &Path) -> PathBuf {
    let path = dir.join("chart.mkv");
    tm::chart(&path, &COLOURS, false, 48, "");
    path
}

fn with(mut a: Value, b: Value) -> Value {
    a.as_object_mut().unwrap().extend(b.as_object().unwrap().clone());
    a
}

fn media(path: &Path) -> Value {
    json!({"id": "m", "name": "m", "src": path, "type": "video", "duration": 2})
}

fn clip(more: Value) -> Value {
    with(json!({"id": "c", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 2, "in": 0}), more)
}

fn sequence(media: Value, clips: Value) -> Value {
    json!({"name": "s", "width": tm::PATCH * COLOURS.len() as u32, "height": tm::PATCH, "fps": 24, "media": media,
           "clips": clips})
}

fn single(path: &Path, more: Value) -> Project {
    project(&sequence(json!([media(path)]), json!([clip(more)])))
}

fn draw(e: &mut Engine, gpu: &Gpu, p: &Project, frame: i64, strict: Strictness) -> Vec<[f32; 3]> {
    let (tex, ..) = e.render_frame(gpu, p, frame, p.width, p.height, strict).expect("renders");
    middles(gpu, &tex)
}

/// The middle of every patch.
fn middles(gpu: &Gpu, tex: &splice_render::wgpu::Texture) -> Vec<[f32; 3]> {
    let (w, h, px) = splice_render::read_texture(gpu, tex).expect("reads");
    let n = COLOURS.len() as u32;
    (0..n)
        .map(|i| {
            let at = (((h / 2) * w + (2 * i + 1) * w / n / 2) * 4) as usize;
            [px[at], px[at + 1], px[at + 2]]
        })
        .collect()
}

fn monitor(e: &mut Engine, gpu: &Gpu, p: &Project, frame: i64) -> Vec<[f32; 3]> {
    draw(e, gpu, p, frame, Strictness::Monitor)
}

fn apart(a: [f32; 3], b: [f32; 3]) -> f32 {
    (0..3).map(|c| (a[c] - b[c]).abs()).fold(0.0, f32::max) / CODE
}

fn close(what: &str, got: &[[f32; 3]], want: &[[f32; 3]], codes: f32) {
    for (i, (g, w)) in got.iter().zip(want).enumerate() {
        assert!(apart(*g, *w) <= codes, "{what}: patch {i}: {g:?} for {w:?}");
    }
}

/// Which patches differ from the plain picture.
fn changed(got: &[[f32; 3]], plain: &[[f32; 3]]) -> Vec<usize> {
    (0..got.len()).filter(|i| apart(got[*i], plain[*i]) > 3.0).collect()
}

fn hue(low: f64, high: f64) -> Value {
    json!({"hue": {"low": low, "high": high}})
}

/// A window over patches `from` to `to`.
fn over(from: usize, to: usize) -> Value {
    let n = COLOURS.len() as f64;
    json!({"shape": "rectangle", "x": (from + to + 1) as f64 / 2.0 / n * 100.0, "y": 50,
           "width": (to + 1 - from) as f64 / n * 100.0, "height": 100})
}

fn secondaries(list: Value) -> Value {
    json!({"color": {"secondaries": list}})
}

#[test]
fn a_correction_of_everything_is_the_primary_grade_of_the_same_numbers() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("secondaries-primary");
    let path = chart(&dir);
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let wheels = json!({"lift": [0.05, 0, -0.03, 0.02], "gamma": [0, 0.2, 0, -0.1], "gain": [1.1, 1, 0.9, 1.05],
                        "offset": [0, -0.02, 0.03, 0]});
    let plain = monitor(&mut e, &gpu, &single(&path, json!({})), 0);
    for (what, numbers, pivot) in [
        ("exposure", json!({"exposure": 0.6}), None),
        ("temperature and tint", json!({"temperature": 40, "tint": -30}), None),
        ("contrast", json!({"contrast": 140}), Some(0.35)),
        ("saturation", json!({"saturation": 40}), None),
        ("wheels", json!({}), None),
        (
            "all",
            json!({"exposure": -0.3, "temperature": -20, "tint": 10, "contrast": 80, "saturation": 150}),
            Some(0.6),
        ),
    ] {
        let wheels = if ["wheels", "all"].contains(&what) { wheels.clone() } else { json!({}) };
        let pivot = pivot.map_or(json!({}), |p| json!({"pivot": p}));
        let primary = with(numbers.clone(), json!({"grade": with(wheels.clone(), pivot.clone())}));
        let correction = with(with(numbers, wheels), pivot);
        let want = monitor(&mut e, &gpu, &single(&path, json!({"color": primary})), 0);
        let one = secondaries(json!([{"id": 1, "correction": correction}]));
        let got = monitor(&mut e, &gpu, &single(&path, one), 0);
        // (The primary reads its curves from tables of 4,096.)
        close(what, &got, &want, 0.6);
        assert!(changed(&got, &plain).len() > 3, "{what} does something");
    }
}

#[test]
fn it_selects_by_the_graded_picture_and_comes_before_the_look() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("secondaries-order");
    let path = chart(&dir);
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let plain = monitor(&mut e, &gpu, &single(&path, json!({})), 0);
    let correction = json!({"exposure": -0.5});
    let warm = json!({"id": 1, "qualifier": hue(345.0, 45.0), "correction": correction});
    let got = monitor(&mut e, &gpu, &single(&path, secondaries(json!([warm.clone()]))), 0);
    assert_eq!(changed(&got, &plain), [0, 1, 4], "the reds and oranges, round 0 degrees");

    // Hue vs saturation, the last of the grade, leaves no colour: nothing is red any more.
    let grey = json!({"hueSat": [[0.0, 0.0]]});
    let graded = monitor(&mut e, &gpu, &single(&path, json!({"color": {"grade": grey}})), 0);
    let both = json!({"color": {"grade": grey, "secondaries": [warm]}});
    assert_eq!(monitor(&mut e, &gpu, &single(&path, both), 0), graded);

    // Each reads what the one before it leaves; the order of the list is the order.
    let darken = json!({"id": 1, "correction": {"exposure": -2}});
    let whites = json!({"id": 2, "qualifier": {"luma": {"low": 80, "high": 100}}, "correction": {"exposure": -1}});
    let one = monitor(&mut e, &gpu, &single(&path, secondaries(json!([darken]))), 0);
    let first = monitor(&mut e, &gpu, &single(&path, secondaries(json!([darken, whites]))), 0);
    let last = monitor(&mut e, &gpu, &single(&path, secondaries(json!([whites, darken]))), 0);
    assert_eq!(changed(&first, &one), [0usize; 0], "nothing is that bright any more");
    assert_eq!(changed(&last, &one), [9]);

    // The look LUT (here: the inverse) is of the corrected picture.
    let invert: Vec<f64> =
        (0..8).flat_map(|i| [1 - (i & 1), 1 - ((i >> 1) & 1), 1 - (i >> 2)]).map(f64::from).collect();
    let look = json!({"color": {"secondaries": [warm], "lut": {"size": 2, "data": invert}}});
    let got = monitor(&mut e, &gpu, &single(&path, look), 0);
    let corrected = monitor(&mut e, &gpu, &single(&path, secondaries(json!([warm]))), 0);
    let want: Vec<[f32; 3]> = corrected.iter().map(|p| p.map(|v| 1.0 - v)).collect();
    close("inverted after", &got, &want, 0.6);
}

#[test]
fn off_neutral_and_bypassed_ones_leave_the_picture_exactly() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("secondaries-off");
    let path = chart(&dir);
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let strong = json!({"exposure": 2});
    let plain = monitor(&mut e, &gpu, &single(&path, json!({})), 0);
    for color in [
        json!({"secondaries": [{"id": 1, "enabled": false, "correction": strong}]}),
        json!({"secondaries": [{"id": 1, "qualifier": hue(0.0, 90.0), "window": over(0, 3)}]}),
        json!({"grade": {"bypass": true}, "secondaries": [{"id": 1, "correction": strong}]}),
        json!({"secondaries": [{"id": 1, "invert": true, "correction": strong}]}),
        json!({"secondaries": [{"id": 1, "window": over(15, 16), "correction": strong}]}),
    ] {
        assert_eq!(monitor(&mut e, &gpu, &single(&path, json!({"color": color})), 0), plain, "{color}");
    }
    // A window switched off is no window: the correction is of everything.
    let mut off = over(0, 0);
    off["enabled"] = json!(false);
    let p = single(&path, secondaries(json!([{"id": 1, "window": off, "correction": strong}])));
    assert_eq!(changed(&monitor(&mut e, &gpu, &p, 0), &plain).len(), 10);
}

/// A selection by colour in a moving window, with a keyframed correction.
fn moving() -> Value {
    json!({"color": {"exposure": 0.1, "secondaries": [
               {"id": 3, "qualifier": {"saturation": {"low": 30, "high": 100, "soft": 20}}, "window": over(0, 0),
                "correction": {"saturation": 60, "hue": 25}}]},
           "keyframes": {"secondary.3.window.x": [{"time": 0, "value": 5}, {"time": 2, "value": 45}],
                         "secondary.3.exposure": [{"time": 0, "value": 0}, {"time": 2, "value": 1}]}})
}

#[test]
fn every_place_draws_the_same_picture() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("secondaries-places");
    let path = chart(&dir);
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let flat = sequence(json!([media(&path)]), json!([clip(moving())]));
    let p = project(&flat);
    let plain = monitor(&mut e, &gpu, &single(&path, json!({"color": {"exposure": 0.1}})), 0);
    // It moves over the patches (one is a tenth of the width; 40 % in 2 seconds).
    for (frame, patch) in [(0, 0), (12, 1), (24, 2), (36, 3)] {
        assert_eq!(changed(&monitor(&mut e, &gpu, &p, frame), &plain), [patch], "frame {frame}");
    }
    let want = monitor(&mut e, &gpu, &p, 24);

    let nest = json!({"id": "n", "name": "n", "src": "", "type": "video", "duration": 2, "nestedProject": flat});
    let nest = project(&sequence(json!([nest]), json!([with(clip(json!({})), json!({"mediaId": "n"}))])));
    close("a nest", &monitor(&mut e, &gpu, &nest, 24), &want, 1.0);
    let mc = json!({"id": "mc", "name": "mc", "src": "", "type": "video", "duration": 2,
                    "multicam": {"angles": [{"mediaId": "m"}, {"mediaId": "m"}], "audioMode": "camera1"}});
    let angle = with(clip(moving()), json!({"mediaId": "mc", "multicamAngle": 1}));
    let mc = project(&sequence(json!([media(&path), mc]), json!([angle])));
    close("a multicam clip", &monitor(&mut e, &gpu, &mc, 24), &want, 1.0);
    close("the export's picture", &draw(&mut e, &gpu, &p, 24, Strictness::Export), &want, 0.0);
    let small = {
        let (tex, ..) = e.render_frame(&gpu, &p, 24, p.width / 2, p.height / 2, Strictness::Monitor).unwrap();
        middles(&gpu, &tex)
    };
    close("half size", &small, &want, 1.0);
    assert!(plan_frame(&p, 24, Strictness::Monitor).unwrap().notices.is_empty());
    // An adjustment clip with the same colour, over the picture.
    let adj = json!({"id": "adj", "name": "adj", "src": "", "type": "video", "duration": 10, "adjustment": true,
                     "nativeGenerator": 1414680150});
    let top = with(clip(moving()), json!({"id": "top", "mediaId": "adj", "track": 2}));
    let adjusted = project(&sequence(json!([media(&path), adj]), json!([clip(json!({})), top])));
    close("an adjustment clip", &monitor(&mut e, &gpu, &adjusted, 24), &want, 1.0);
    // In a frame of another shape (bars left and right) the window is where the picture is.
    let mut wide = |p: &Project| {
        let (tex, ..) = e.render_frame(&gpu, p, 24, 4 * p.width, p.height, Strictness::Monitor).unwrap();
        let (w, h, px) = splice_render::read_texture(&gpu, &tex).unwrap();
        (0..w).map(|x| ((h / 2 * w + x) * 4) as usize).map(|i| [px[i], px[i + 1], px[i + 2]]).collect::<Vec<_>>()
    };
    close("bars at the sides", &wide(&adjusted), &wide(&p), 1.0);
    // The export's file (lossless).
    let out = dir.join("out.mkv");
    let codec = splice_media::encode::VideoCodec::parse("ffv1_444").unwrap();
    splice_engine::export::export(&mut e, &gpu, &p, &out, splice_engine::ExportOptions::picture(codec)).unwrap();
    let exported = single(&out, json!({}));
    close("the exported file", &monitor(&mut e, &gpu, &exported, 24), &want, 2.0);
}

#[test]
fn a_dissolve_a_still_and_a_retimed_clip_keep_theirs() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("secondaries-more-places");
    let path = chart(&dir);
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let p = single(&path, moving());
    let at = |e: &mut Engine, more: Value, frame| monitor(e, &gpu, &single(&path, with(moving(), more)), frame);
    // Keyframes are on the clip's own time, whatever its picture does.
    let want = monitor(&mut e, &gpu, &p, 12);
    close("backwards", &at(&mut e, json!({"reverse": true}), 12), &want, 1.0);
    close("half speed", &at(&mut e, json!({"speed": 50}), 12), &want, 1.0);
    // A still of the chart.
    let png = dir.join("chart.png");
    tm::ffmpeg(&["-i", path.to_str().unwrap(), "-frames:v", "1", "-pix_fmt", "rgb48be", png.to_str().unwrap()]);
    let still = json!([{"id": "m", "name": "m", "src": png, "type": "video", "duration": 5, "still": true}]);
    let plain = project(&sequence(still.clone(), json!([clip(json!({"color": {"exposure": 0.1}}))])));
    let still = project(&sequence(still, json!([clip(moving())])));
    let plain = monitor(&mut e, &gpu, &plain, 12);
    assert_eq!(changed(&monitor(&mut e, &gpu, &still, 12), &plain), [1], "a still");
    // Half way through a dissolve: half of each side's picture.
    let flat = json!({"id": 1, "correction": {"exposure": -1}});
    let a = clip(json!({"duration": 1, "color": {"secondaries": [with(flat.clone(), json!({"window": over(0, 0)}))]}}));
    let b = with(
        clip(json!({"color": {"secondaries": [with(flat, json!({"window": over(3, 3)}))]}})),
        json!({"id": "d", "start": 1, "duration": 1, "in": 0.5, "transition": "dissolve", "transitionDuration": 1}),
    );
    let dissolve = project(&sequence(json!([media(&path)]), json!([a, b])));
    let plain = monitor(&mut e, &gpu, &single(&path, json!({})), 0);
    let middle = monitor(&mut e, &gpu, &dissolve, 36);
    assert_eq!(changed(&middle, &plain), [0, 3], "{middle:?}");
}

#[test]
fn a_window_stays_on_the_picture_when_the_clip_is_moved() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("secondaries-moved");
    let path = chart(&dir);
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let one = secondaries(json!([{"id": 1, "window": over(2, 2), "correction": {"exposure": -1}}]));
    // Moved by three patches: the green one lands on the sixth place, corrected.
    let moved = json!({"transform": {"x": 30, "y": 0, "scale": 100, "rotation": 0}});
    let plain = monitor(&mut e, &gpu, &single(&path, moved.clone()), 0);
    let got = monitor(&mut e, &gpu, &single(&path, with(one, moved)), 0);
    assert_eq!(changed(&got, &plain), [5]);
}

#[test]
fn a_titles_window_is_of_the_frame() {
    let Some(gpu) = common::gpu() else { return };
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let title = |more: Value| {
        let t = json!({"id": "t", "mediaId": null, "type": "title", "track": 1, "start": 0, "duration": 1, "in": 0,
                       "title": "HHHHHHHH", "titleStyle": {"fontSize": 12, "color": "#808080", "x": 57, "y": 50}});
        project(&json!({"name": "t", "width": 320, "height": 180, "fps": 24, "media": [], "clips": [with(t, more)]}))
    };
    let half = json!({"shape": "rectangle", "x": 25, "y": 50, "width": 50, "height": 100});
    let one = secondaries(json!([{"id": 1, "window": half, "correction": {"temperature": 100}}]));
    let p = title(one);
    let (tex, ..) = e.render_frame(&gpu, &p, 0, 320, 180, Strictness::Export).unwrap();
    let (w, _, px) = splice_render::read_texture(&gpu, &tex).unwrap();
    let mut warm = [(0, 0); 2];
    for (i, p) in px.chunks(4).enumerate().filter(|(_, p)| p[1] > 0.3) {
        let side = &mut warm[usize::from(i as u32 % w >= w / 2)];
        side.0 += 1;
        side.1 += i32::from(p[0] > p[2] + 0.1);
    }
    assert!(warm[0].0 > 50 && warm[1].0 > 50, "letters on both sides: {warm:?}");
    assert_eq!((warm[0].1, warm[1].1), (warm[0].0, 0), "warm on the left only: {warm:?}");
}

#[test]
fn the_selection_is_shown_on_the_monitor_alone() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("secondaries-view");
    let path = chart(&dir);
    let mut e = Engine::new(&gpu, EngineOptions::default());
    // Switched off, and it corrects nothing: its selection can still be shown.
    let flat = sequence(
        json!([media(&path)]),
        json!([clip(secondaries(json!([{"id": 5, "enabled": false, "qualifier": hue(80.0, 160.0)}])))]),
    );
    let nest = json!({"id": "n", "name": "n", "src": "", "type": "video", "duration": 2, "nestedProject": flat});
    let nest = project(&sequence(
        json!([nest]),
        json!([json!({"id": "out", "mediaId": "n", "type": "video",
        "track": 1, "start": 0, "duration": 2, "in": 0})]),
    ));
    for (what, p) in [("a timeline", project(&flat)), ("a nest", nest)] {
        let plain = monitor(&mut e, &gpu, &p, 0);
        e.set_selection_view(Some((ClipId::from("c"), 5)));
        let shown = monitor(&mut e, &gpu, &p, 0);
        for (i, v) in shown.iter().enumerate() {
            if i == 2 {
                close(what, &[*v], &[plain[2]], 1.0);
            } else {
                assert!(apart([v[0]; 3], *v) < 2.0 && (0.39..0.61).contains(&v[0]), "{what}: patch {i} is grey: {v:?}");
            }
        }
        assert_eq!(draw(&mut e, &gpu, &p, 0, Strictness::Export), plain, "{what}: never in an export");
        e.set_selection_view(Some((ClipId::from("c"), 4)));
        assert_eq!(monitor(&mut e, &gpu, &p, 0), plain, "{what}: another one's");
        e.set_selection_view(None);
        assert_eq!(monitor(&mut e, &gpu, &p, 0), plain, "{what}: off again");
    }
}

#[test]
fn an_hdr_master_corrects_hdr_sources_over_white_and_refuses_sdr_clips() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("secondaries-hdr");
    let m1 = 2610.0 / 16384.0;
    let oetf = |nits: f64| {
        let p = (nits / 10000.0f64).powf(m1);
        ((3424.0 / 4096.0 + 2413.0 / 128.0 * p) / (1.0 + 2392.0 / 128.0 * p)).powf(2523.0 / 32.0)
    };
    let nits = |e: f32| {
        let p = f64::from(e).powf(32.0 / 2523.0);
        10000.0 * ((p - 3424.0 / 4096.0).max(0.0) / (2413.0 / 128.0 - 2392.0 / 128.0 * p)).powf(1.0 / m1)
    };
    let light = [20.0, 50.0, 100.0, 203.0, 400.0, 20.0, 50.0, 100.0, 203.0, 400.0];
    let path = dir.join("pq.mkv");
    let values: Vec<[f64; 3]> = light.iter().map(|n| [oetf(*n); 3]).collect();
    tm::chart(&path, &values, false, 24, "color_primaries=bt2020:color_trc=smpte2084");
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let master = Some(splice_engine::colour::Program { signal: SignalCurve::Pq });
    e.set_program(master).unwrap();
    let list = json!([{"id": 1, "window": over(5, 9), "correction": {"exposure": 0.25}},
                      {"id": 2, "qualifier": {"luma": {"low": 95, "high": 100}}, "window": over(5, 9),
                       "correction": {"exposure": -0.5}}]);
    let p = single(&path, secondaries(list.clone()));
    let got = draw(&mut e, &gpu, &p, 0, Strictness::Export);
    for (i, n) in light.iter().enumerate() {
        // On the 2.4-encoded light with white at 203 cd/m²: 1.19 times the value; and what is
        // then white or over it, halved in stops (all of it: the light over white is luma 100 %).
        let v = (n / 203.0f64).powf(1.0 / 2.4) * if i >= 5 { 2f64.powf(0.25) } else { 1.0 };
        let v = if i >= 5 && v > 0.95 { v * 2f64.powf(-0.5) } else { v };
        let want = 203.0 * v.powf(2.4);
        assert!((nits(got[i][1]) / want - 1.0).abs() < 0.02, "{i}: {} cd/m² for {want}", nits(got[i][1]));
    }
    let sdr = chart(&dir);
    let refused = |more: Value| {
        let mut e = Engine::new(&gpu, EngineOptions::default());
        e.set_program(master).unwrap();
        let p = single(&sdr, more);
        e.render_frame(&gpu, &p, 0, p.width, p.height, Strictness::Export).err().map(|e| e.to_string())
    };
    let message = refused(secondaries(list)).expect("refused");
    assert!(message.contains("Color grading of SDR clips in an HDR master is not supported"), "{message}");
    assert_eq!(refused(secondaries(json!([{"id": 1, "enabled": false, "correction": {"exposure": 1}}]))), None);
    // Its keyframes alone are a correction too.
    let keyed = json!({"secondary.1.exposure": [{"time": 0, "value": 1}, {"time": 1, "value": 1}]});
    let keyed = with(secondaries(json!([{"id": 1}])), json!({"keyframes": keyed}));
    assert!(refused(keyed).is_some());
}
