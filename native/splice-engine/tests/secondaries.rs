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

/// On an adjustment clip too everything but the selection is grey.
#[test]
fn an_adjustment_clips_selection_is_shown() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("secondaries-view-adjustment");
    let path = chart(&dir);
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let adjustment = json!({"id": "a", "name": "a", "src": "", "type": "video", "duration": 2, "adjustment": true});
    let one = secondaries(json!([{"id": 1, "qualifier": hue(80.0, 160.0), "correction": {"exposure": 0.1}}]));
    let over = json!({"id": "d", "mediaId": "a", "type": "video", "track": 2, "start": 0, "duration": 2, "in": 0});
    let p = project(&sequence(json!([media(&path), adjustment]), json!([clip(json!({})), with(over, one)])));
    e.set_selection_view(Some((ClipId::from("d"), 1)));
    let shown = monitor(&mut e, &gpu, &p, 0);
    let coloured: Vec<usize> = (0..shown.len()).filter(|i| apart([shown[*i][0]; 3], shown[*i]) > 3.0).collect();
    assert_eq!(coloured, [2], "{shown:?}");
}

/// "Show selection" of the second in the list, whatever the first is: neutral, off, or at work.
#[test]
fn the_shown_selection_is_the_one_asked_for() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("secondaries-view-second");
    let path = chart(&dir);
    let mut e = Engine::new(&gpu, EngineOptions::default());
    for first in [
        json!({"id": 1, "qualifier": hue(340.0, 20.0)}),
        json!({"id": 1, "enabled": false, "qualifier": hue(340.0, 20.0), "correction": {"exposure": 1}}),
        json!({"id": 1, "window": over(0, 0), "correction": {"exposure": 0.2}}),
    ] {
        for green in [json!({}), json!({"exposure": 0.1})] {
            let second = json!({"id": 2, "qualifier": hue(80.0, 160.0), "correction": green});
            let p = single(&path, secondaries(json!([first, second])));
            e.set_selection_view(Some((ClipId::from("c"), 2)));
            let shown = monitor(&mut e, &gpu, &p, 0);
            let coloured: Vec<usize> = (0..shown.len()).filter(|i| apart([shown[*i][0]; 3], shown[*i]) > 3.0).collect();
            assert_eq!(coloured, [2], "after {first}: {shown:?}");
        }
    }
}

/// A nest is drawn again after an edit of a correction in it, and of nothing else.
#[test]
fn a_nest_follows_an_edit_of_its_corrections() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("secondaries-nest-edit");
    let path = chart(&dir);
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let red = json!({"id": 1, "qualifier": hue(340.0, 20.0), "correction": {"exposure": 0.5}});
    for change in [
        json!({"correction": {"exposure": -0.5}}),
        json!({"qualifier": hue(200.0, 260.0)}),
        json!({"window": over(5, 9)}),
        json!({"enabled": false}),
        json!({"invert": true}),
    ] {
        let mut drawn = [red.clone(), with(red.clone(), change.clone())].map(|one| {
            let flat = sequence(json!([media(&path)]), json!([clip(secondaries(json!([one])))]));
            let nest =
                json!({"id": "n", "name": "n", "src": "", "type": "video", "duration": 2, "nestedProject": flat});
            let p = project(&sequence(json!([nest]), json!([with(clip(json!({})), json!({"mediaId": "n"}))])));
            (monitor(&mut e, &gpu, &p, 0), monitor(&mut e, &gpu, &project(&flat), 0))
        });
        let (nest, flat) = std::mem::take(&mut drawn[1]);
        close(&format!("{change}"), &nest, &flat, 1.0);
        assert!(!changed(&nest, &drawn[0].0).is_empty(), "{change} changes the picture");
    }
}

/// A nest with a correction in it is kept for each playback resolution and view of a selection
/// apart, and drawn from smaller pictures it is corrected as from whole ones.
#[test]
fn a_nest_with_a_correction_follows_the_playback_resolution_and_the_view() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("secondaries-nest-reduced");
    let one = json!({"id": 1, "qualifier": hue(80.0, 160.0), "window": over(0, 5), "correction": {"exposure": -0.5}});
    let flat = sequence(json!([media(&chart(&dir))]), json!([clip(secondaries(json!([one])))]));
    let nest = json!({"id": "n", "name": "n", "src": "", "type": "video", "duration": 2, "nestedProject": flat});
    let out = json!({"id": "out", "mediaId": "n", "type": "video", "track": 1, "start": 0, "duration": 2, "in": 0});
    let p = project(&sequence(json!([nest]), json!([out])));
    let view = |e: &mut Engine, reduce: u8, on: bool| {
        e.set_reduce(reduce);
        e.set_selection_view(on.then(|| (ClipId::from("c"), 1)));
        let (tex, ..) = e.render_frame(&gpu, &p, 0, p.width, p.height, Strictness::Monitor).unwrap();
        (middles(&gpu, &tex), splice_render::read_texture(&gpu, &tex).unwrap().2)
    };
    let mut one = Engine::new(&gpu, EngineOptions::default());
    let whole = [false, true].map(|on| view(&mut one, 0, on));
    let mut seen: Vec<Vec<f32>> = Vec::new();
    for (reduce, on) in [(0, false), (1, false), (1, true), (2, true), (2, false), (0, true)] {
        let kept = view(&mut one, reduce, on);
        let fresh = view(&mut Engine::new(&gpu, EngineOptions::default()), reduce, on);
        assert!(kept == fresh, "halved {reduce} times, selection {on}: another picture of the nest was used");
        close(&format!("halved {reduce} times, selection {on}"), &kept.0, &whole[usize::from(on)].0, 2.0);
        assert!(!seen.contains(&kept.1), "halved {reduce} times, selection {on}: looks as another one");
        seen.push(kept.1);
    }
}

/// A window turned a quarter on a picture whose pixels are twice as wide as high: it is turned as
/// the picture is seen, not as its pixels are counted.
#[test]
fn a_window_is_of_the_picture_as_seen() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("secondaries-wide-pixels");
    let path = dir.join("wide.mkv");
    let grey = "color=c=0x808080:s=160x160:r=24:d=1,setsar=2,format=yuv444p";
    tm::ffmpeg(&["-f", "lavfi", "-i", grey, "-c:v", "ffv1", path.to_str().unwrap()]);
    let window = json!({"shape": "rectangle", "x": 50, "y": 50, "width": 50, "height": 50, "rotation": 90});
    let one = secondaries(json!([{"id": 1, "window": window, "correction": {"exposure": -1}}]));
    let p = with(sequence(json!([media(&path)]), json!([clip(one)])), json!({"width": 320, "height": 160}));
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let (tex, ..) = e.render_frame(&gpu, &project(&p), 0, 320, 160, Strictness::Export).unwrap();
    let (w, h, px) = splice_render::read_texture(&gpu, &tex).unwrap();
    let dark = |x: u32, y: u32| px[((y * w + x) * 4) as usize] < 0.4;
    // As wide as it was high (80) and as high as it was wide (160).
    let across = (0..w).filter(|x| dark(*x, h / 2)).count();
    let down = (0..h).filter(|y| dark(w / 2, *y)).count();
    assert!(across.abs_diff(80) <= 2 && down.abs_diff(160) <= 2, "{across} by {down}");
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

/// The picture with and without a correction of `patch`: what is not selected is the same value to
/// the bit, and the selected is not.
fn only(e: &mut Engine, gpu: &Gpu, p: impl Fn(Value) -> Project, base: &Value, correction: &Value, patch: usize) {
    let what = format!("{base}, {correction}");
    let plain = draw(e, gpu, &p(json!({"color": base})), 0, Strictness::Export);
    let one = json!([{"id": 1, "window": over(patch, patch), "correction": correction}]);
    let got =
        draw(e, gpu, &p(json!({"color": with(base.clone(), json!({"secondaries": one}))})), 0, Strictness::Export);
    for (i, (g, w)) in got.iter().zip(&plain).enumerate().filter(|(i, _)| *i != patch) {
        assert_eq!(g.map(f32::to_bits), w.map(f32::to_bits), "{what}: patch {i}: {g:?} for {w:?}");
    }
    assert!(apart(got[patch], plain[patch]) > 3.0, "{what}: {:?}", got[patch]);
}

fn corrections() -> [Value; 3] {
    [
        json!({"exposure": 0.3}),
        json!({"contrast": 130, "saturation": 60, "hue": 20}),
        json!({"gamma": [0.1, 0, 0, 0.2], "gain": [1, 1.2, 1, 1]}),
    ]
}

/// A clip in another colour (`base`): none, its primaries, its wheels, a look.
fn bases() -> [Value; 5] {
    let lut: Vec<f64> =
        (0..8).flat_map(|i| [i & 1, i >> 1 & 1, i >> 2 & 1]).map(|v| 0.1 + 0.8 * f64::from(v)).collect();
    [
        json!({}),
        json!({"exposure": 0.2}),
        json!({"exposure": 0.2, "saturation": 120}),
        json!({"grade": {"gain": [1.1, 1, 1, 1]}}),
        json!({"lut": {"id": "l", "name": "l", "size": 2, "data": lut}, "lutIntensity": 60}),
    ]
}

#[test]
fn an_hdr_master_keeps_what_no_correction_selects() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("secondaries-hdr-rest");
    // Rec. 2020's own colours are below zero in Rec. 709 light; the last two are under black and
    // over the nominal white.
    let patches = [
        [0.45, 0.45, 0.45],
        [0.1, 0.55, 0.1],
        [0.55, 0.1, 0.1],
        [0.1, 0.1, 0.55],
        [0.1, 0.55, 0.55],
        [0.5, 0.45, 0.4],
        [0.7, 0.7, 0.7],
        [0.4, 0.5, 0.35],
        [-0.03, -0.03, -0.03],
        [1.04, 1.04, 1.04],
    ];
    for (signal, trc) in [(SignalCurve::Pq, "smpte2084"), (SignalCurve::Hlg, "arib-std-b67")] {
        for source in ["smpte2084", "arib-std-b67"] {
            let path = dir.join(format!("{trc}-{source}.mkv"));
            tm::chart(&path, &patches, false, 2, &format!("color_primaries=bt2020:color_trc={source}"));
            let mut e = Engine::new(&gpu, EngineOptions::default());
            e.set_program(Some(splice_engine::colour::Program { signal })).unwrap();
            for base in bases() {
                for c in corrections() {
                    only(&mut e, &gpu, |more| single(&path, more), &base, &c, 5);
                }
            }
            // The exported file, as its reader gets it (ProRes: a code or two either way).
            let one = json!([{"id": 1, "window": over(5, 5), "correction": {"exposure": 0.3}}]);
            let mut file = |name: &str, more: Value| {
                use splice_engine::{ColorSpace, ExportOptions};
                let out = dir.join(format!("{trc}-{source}-{name}.mov"));
                let mut o = ExportOptions::picture(splice_media::encode::VideoCodec::parse("prores_4444").unwrap());
                o.color_space = if signal == SignalCurve::Pq { ColorSpace::Pq } else { ColorSpace::Hlg };
                let p = single(&path, with(more, json!({"duration": 2.0 / 24.0})));
                splice_engine::export::export(&mut e, &gpu, &p, &out, o).unwrap();
                let out = out.to_str().unwrap();
                let args = ["-i", out, "-frames:v", "1", "-pix_fmt", "yuv444p10le", "-f", "rawvideo", "-"];
                let bytes = tm::ffmpeg_output(&args);
                let codes: Vec<i32> = bytes.chunks(2).map(|b| i32::from(u16::from_le_bytes([b[0], b[1]]))).collect();
                let plane = codes.len() / 3;
                let middle = |i: usize| p.width as usize * 16 + tm::PATCH as usize * i + 16;
                (0..patches.len()).map(|i| [0, 1, 2].map(|c| codes[c * plane + middle(i)])).collect::<Vec<_>>()
            };
            if signal == SignalCurve::Pq || source == trc {
                let (plain, got) = (file("plain", json!({})), file("one", secondaries(one)));
                for (i, (a, b)) in plain.iter().zip(&got).enumerate() {
                    let most = (0..3).map(|c| (a[c] - b[c]).abs()).max().unwrap();
                    assert!(if i == 5 { most > 8 } else { most <= 2 }, "{source} as {trc}, patch {i}: {a:?}, {b:?}");
                }
            }
        }
    }
}

#[test]
fn an_sdr_picture_keeps_what_no_correction_selects() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("secondaries-sdr-rest");
    // Codes 30 and 1000 are under black and over white; and colours of which a part is.
    let of = |code: f64| [(code - 64.0) / 876.0; 3];
    let odd = [[1.06, 0.4, -0.03], [-0.05, 0.9, 0.2], [0.3, 0.2, 1.05]];
    let patches =
        [&[[0.6, 0.4, 0.3], of(30.0), of(1000.0), of(4.0), of(1019.0)][..], &odd, &[of(64.0), of(940.0)]].concat();
    let path = dir.join("codes.mkv");
    tm::chart(&path, &patches, false, 2, "");
    let linear = Engine::new(&gpu, EngineOptions { blend: splice_engine::BlendSpace::Linear, ..Default::default() });
    let mut engines = [Engine::new(&gpu, EngineOptions::default()), linear];
    let all = bases().into_iter().flat_map(|b| corrections().map(|c| (b.clone(), c)));
    for (e, (base, c)) in (0..2).flat_map(|e| all.clone().map(move |x| (e, x))) {
        let e = &mut engines[e];
        only(e, &gpu, |more| single(&path, more), &base, &c, 0);
        only(e, &gpu, |more| single(&path, with(more, json!({"opacity": 70}))), &base, &c, 0);
        // The same on an adjustment clip.
        let adjusted = |more: Value| {
            let adjustment =
                json!({"id": "a", "name": "a", "src": "", "type": "video", "duration": 2, "adjustment": true});
            let over =
                json!({"id": "d", "mediaId": "a", "type": "video", "track": 2, "start": 0, "duration": 2, "in": 0});
            project(&sequence(json!([media(&path), adjustment]), json!([clip(json!({})), with(over, more)])))
        };
        only(e, &gpu, adjusted, &base, &c, 0);
    }
    // Sources that come into the working signal another way: HDR ones tone mapped, sRGB.
    for tags in ["color_primaries=bt2020:color_trc=smpte2084", "color_trc=iec61966-2-1"] {
        let path = dir.join("tagged.mkv");
        tm::chart(&path, &patches, false, 2, tags);
        for e in &mut engines {
            e.release();
            only(e, &gpu, |more| single(&path, more), &json!({}), &corrections()[1], 0);
        }
    }
}

/// Light in cd/m² of a PQ value.
fn nits(e: f32) -> f64 {
    let p = f64::from(e).max(0.0).powf(32.0 / 2523.0);
    10000.0 * ((p - 3424.0 / 4096.0).max(0.0) / (2413.0 / 128.0 - 2392.0 / 128.0 * p)).powf(16384.0 / 2610.0)
}

/// In an HDR master the colours outside Rec. 709 keep their brightness when a correction takes
/// their colour, turns it or changes the contrast: as the primary with the same numbers does it.
/// And none of these begins with a jump.
#[test]
fn an_hdr_master_corrects_wide_colours_as_the_primary() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("secondaries-hdr-wide");
    // Rec. 2020's and P3's red, green and blue at 203 cd/m² or so, less of them, a skin.
    let patches = [
        [0.58, 0.05, 0.05],
        [0.05, 0.58, 0.05],
        [0.05, 0.05, 0.58],
        [0.55, 0.3, 0.12],
        [0.41, 0.57, 0.2],
        [0.35, 0.2, 0.57],
        [0.58, 0.45, 0.1],
        [0.5, 0.45, 0.42],
        [0.5, 0.5, 0.5],
        [0.1, 0.58, 0.58],
    ];
    let path = dir.join("wide.mkv");
    tm::chart(&path, &patches, false, 2, "color_primaries=bt2020:color_trc=smpte2084");
    let mut e = Engine::new(&gpu, EngineOptions::default());
    e.set_program(Some(splice_engine::colour::Program { signal: SignalCurve::Pq })).unwrap();
    let light = |v: [f32; 3]| 0.2627 * nits(v[0]) + 0.678 * nits(v[1]) + 0.0593 * nits(v[2]);
    let mut draw = |more: Value| draw(&mut e, &gpu, &single(&path, more), 0, Strictness::Export);
    let one = |c: &Value| secondaries(json!([{"id": 1, "correction": c}]));
    for c in [json!({"saturation": 0}), json!({"saturation": 50}), json!({"contrast": 70}), json!({"contrast": 130})] {
        let (got, want) = (draw(one(&c)), draw(json!({"color": c})));
        for (i, (g, w)) in got.iter().zip(&want).enumerate() {
            let (a, b) = (light(*g), light(*w));
            // (More contrast takes a pure colour past Rec. 709, where the primary cuts it.)
            assert!((a - b).abs() < 0.03 * b + 2.5, "{c}, patch {i}: {a} cd/m² for {b} ({g:?}, {w:?})");
        }
    }
    let plain = draw(json!({}));
    let turned = draw(one(&json!({"hue": 90})));
    for (i, (g, w)) in turned.iter().zip(&plain).enumerate() {
        assert!(light(*g) > 0.25 * light(*w), "patch {i} turned: {} cd/m² of {}", light(*g), light(*w));
    }
    for c in [json!({"saturation": 99.9}), json!({"contrast": 100.1}), json!({"hue": 0.1})] {
        for (i, (g, w)) in draw(one(&c)).iter().zip(&plain).enumerate() {
            let most = (0..3).map(|k| (nits(g[k]) - nits(w[k])).abs()).fold(0.0, f64::max);
            assert!(most < 2.0, "{c}, patch {i}: {most} cd/m² at once");
        }
    }
}

/// A dip to black in an HDR master takes a corrected picture down as any other, along a soft edge
/// too.
#[test]
fn a_dip_takes_a_soft_edge_down_with_the_rest() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("secondaries-hdr-dip");
    let path = dir.join("dip.mkv");
    let pq = "color_primaries=bt2020:color_trc=smpte2084";
    tm::chart(&path, &[[0.1, 0.55, 0.1]; 10], false, 48, pq);
    let mut e = Engine::new(&gpu, EngineOptions::default());
    e.set_program(Some(splice_engine::colour::Program { signal: SignalCurve::Pq })).unwrap();
    let window = json!({"shape": "ellipse", "x": 50, "y": 50, "width": 40, "height": 200, "feather": 50});
    let one = secondaries(json!([{"id": 1, "window": window, "correction": {"exposure": -0.4}}]));
    let mut row = |more: Value, dip: bool| {
        let first = clip(json!({"id": "a", "duration": 1}));
        let how = if dip { json!({"transition": "fade", "transitionDuration": 1}) } else { json!({}) };
        let second = clip(with(json!({"start": 1, "duration": 1}), with(how, more)));
        let p = project(&sequence(json!([media(&path)]), json!([first, second])));
        let (tex, ..) = e.render_frame(&gpu, &p, 30, p.width, p.height, Strictness::Export).unwrap();
        let (w, h, px) = splice_render::read_texture(&gpu, &tex).unwrap();
        (0..w).map(|x| px[((h / 2 * w + x) * 4 + 1) as usize]).collect::<Vec<_>>()
    };
    let gain = row(json!({}), true)[3] / row(json!({}), false)[3];
    assert!((0.2..0.8).contains(&gain), "{gain}");
    let (whole, dipped) = (row(one.clone(), false), row(one, true));
    assert!(whole.iter().any(|v| (v - whole[0]).abs() > 0.02));
    for (x, (d, w)) in dipped.iter().zip(&whole).enumerate() {
        assert!((d - w * gain).abs() < 1.5 * CODE, "{x}: {d} for {w} × {gain}");
    }
}

/// A soft edge on colours that a correction cuts, or that are outside Rec. 709: from what was there
/// to the corrected without a step.
#[test]
fn a_soft_edge_has_no_step() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("secondaries-soft");
    let pq = "color_primaries=bt2020:color_trc=smpte2084";
    let (mut file, mut n) = (0, 0);
    for (program, tags, colours) in [
        (None, "", vec![[1.06; 3], [-0.03; 3], [1.05, 0.4, -0.03]]),
        (Some(SignalCurve::Pq), pq, vec![[0.1, 0.55, 0.1], [-0.03; 3], [0.7; 3]]),
        (Some(SignalCurve::Hlg), pq, vec![[0.1, 0.55, 0.1], [0.5; 3]]),
    ] {
        for colour in colours {
            file += 1;
            let path = dir.join(format!("{file}.mkv"));
            tm::chart(&path, &[colour; 10], false, 2, tags);
            let mut e = Engine::new(&gpu, EngineOptions::default());
            e.set_program(program.map(|signal| splice_engine::colour::Program { signal })).unwrap();
            let window = json!({"shape": "ellipse", "x": 50, "y": 50, "width": 40, "height": 200, "feather": 50});
            for c in corrections() {
                let one = secondaries(json!([{"id": 1, "window": window, "correction": c}]));
                let p = single(&path, one);
                // The first and the last step of the edge, and what lies between them. In a picture
                // eight times as wide a true step stays, a steep place (PQ next to black) does not.
                let mut steps = |scale: u32| {
                    let (w, h) = (p.width * scale, p.height * scale);
                    let (tex, ..) = e.render_frame(&gpu, &p, 0, w, h, Strictness::Export).unwrap();
                    let (w, h, px) = splice_render::read_texture(&gpu, &tex).unwrap();
                    let at = |x: u32| ((h / 2 * w + x) * 4) as usize;
                    let row: Vec<_> = (0..w / 2).map(at).map(|i| [px[i], px[i + 1], px[i + 2]]).collect();
                    let (out, inside) = (row[0], row[row.len() - 1]);
                    let first = |mut d: Box<dyn Iterator<Item = f32>>| d.find(|d| *d > 0.0).unwrap_or(0.0);
                    let begins = first(Box::new(row.iter().map(|p| apart(*p, out))));
                    let ends = first(Box::new(row.iter().rev().map(|p| apart(*p, inside))));
                    (begins, ends, apart(out, inside))
                };
                let ((a, b, whole), (a8, b8, _)) = (steps(1), steps(8));
                assert!(
                    a8 < 0.5 * a + 0.5 && b8 < 0.5 * b + 0.5,
                    "{program:?} {colour:?} {c}: {a} and {b} of {whole}, then {a8} and {b8}"
                );
                n += usize::from(whole > 3.0);
            }
        }
    }
    assert!(n > 15, "{n} of them do something");
}

/// What is on screen shows a part that was hidden since: only that is "not hidden yet".
#[test]
fn a_picture_shows_what_was_hidden_since_only_if_that_part_was_not_hidden_in_it() {
    use splice_engine::secondary::hides_more;
    let part = |id: u8, x: f64, by: Value| {
        json!({"id": id, "correction": by,
               "window": {"shape": "rectangle", "x": x, "y": 50, "width": 40, "height": 100, "feather": 0}})
    };
    let all = |by: Value| json!({"id": 1, "correction": by});
    let mosaic = |m: f64| json!({"mosaic": m});
    let with = |list: &[Value]| json!({"color": {"secondaries": list}});
    let clip = |id: &str, media: &str, track: u8, start: f64, more: Value| {
        let mut c = json!({"id": id, "mediaId": media, "type": "video", "track": track, "start": start,
                           "duration": 4, "in": 0});
        c.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        c
    };
    let of = |clips: Vec<Value>, inside: Option<Vec<Value>>| {
        let mut media = vec![
            json!({"id": "f", "name": "f", "src": "f.mov", "type": "video", "duration": 8}),
            json!({"id": "adj", "name": "adj", "src": "", "type": "video", "duration": 8, "adjustment": true}),
        ];
        let whole = |media: &Vec<Value>, clips: Vec<Value>| json!({"name": "p", "width": 160, "height": 90, "fps": 24, "media": media, "clips": clips});
        if let Some(clips) = inside {
            let nested = whole(&media, clips);
            media.push(
                json!({"id": "n", "name": "n", "src": "", "type": "video", "duration": 8, "nestedProject": nested}),
            );
        }
        project(&whole(&media, clips))
    };
    // Clip a, then b, which is on screen.
    let b = |more: Value| of(vec![clip("a", "f", 1, 0.0, json!({})), clip("b", "f", 1, 4.0, more)], None);
    let over = |adjustment: Option<Value>| {
        let adjustment = adjustment.map(|more| clip("j", "adj", 2, 4.0, more));
        of([Some(clip("b", "f", 1, 4.0, json!({}))), adjustment].into_iter().flatten().collect(), None)
    };
    let nest = |a: Value, b: Value| {
        let mut n = clip("k", "n", 1, 0.0, json!({}));
        n["duration"] = json!(8);
        of(vec![n], Some(vec![clip("a", "f", 1, 0.0, a), clip("b", "f", 1, 4.0, b)]))
    };
    let none = || json!({});
    let one = || with(&[part(1, 25.0, mosaic(15.0))]);
    let two = |by: Value| with(&[part(1, 25.0, mosaic(15.0)), part(2, 75.0, by)]);
    let follows = |right: f64| {
        let path = splice_model::track::Samples::new(
            &[(0, 0.5), (4_000_000, right)].map(|(time, x)| splice_model::track::Sample {
                time,
                at: [x, 0.5],
                scale: 1.0,
                rotation: 0.0,
            }),
        );
        let run = splice_model::track::Run { anchor: [0.5; 2], path: path.unwrap() };
        let mut j = one();
        j["color"]["secondaries"][0]["window"]["track"] = json!({"file": "f", "runs": [run]});
        j
    };
    let masked = |x: f64| {
        let mut j = with(&[all(mosaic(15.0))]);
        j["effects"]["masks"] = json!([{"shape": "ellipse", "x": x, "y": 50, "width": 40, "height": 40, "feather": 0}]);
        j
    };
    let off = |mut j: Value| {
        j["enabled"] = json!(false);
        j
    };
    let faint = |mut j: Value| {
        j["opacity"] = json!(30);
        j
    };
    let hidden = [
        ("a mosaic", b(none()), b(with(&[all(mosaic(15.0))]))),
        ("a blur", b(none()), b(with(&[all(json!({"blur": 10}))]))),
        ("a stronger one", b(one()), b(with(&[part(1, 25.0, mosaic(25.0))]))),
        ("a blur beside the mosaic", b(one()), b(with(&[part(1, 25.0, json!({"mosaic": 15, "blur": 5}))]))),
        ("another place", b(one()), b(with(&[part(1, 60.0, mosaic(15.0))]))),
        ("a second part", b(one()), b(two(mosaic(10.0)))),
        ("a part that follows something now", b(one()), b(follows(0.8))),
        ("on an adjustment that is there", over(Some(none())), over(Some(one()))),
        ("on a new adjustment", over(None), over(Some(one()))),
        ("on an adjustment switched on", over(Some(off(one()))), over(Some(one()))),
        ("on an adjustment that was faint", over(Some(faint(one()))), over(Some(one()))),
        ("inside another mask of an adjustment", over(Some(masked(20.0))), over(Some(masked(70.0)))),
        (
            "on a new clip over it",
            over(None),
            of(vec![clip("b", "f", 1, 4.0, none()), clip("c", "f", 2, 4.0, one())], None),
        ),
        ("in a nested sequence", nest(none(), none()), nest(none(), one())),
        ("in a new nested sequence", b(none()), nest(none(), one())),
        (
            "under an adjustment that was below it",
            of(vec![clip("b", "f", 3, 4.0, none()), clip("j", "adj", 2, 4.0, one())], None),
            of(vec![clip("b", "f", 1, 4.0, none()), clip("j", "adj", 2, 4.0, one())], None),
        ),
    ];
    let mut bright = one();
    bright["color"]["exposure"] = json!(0.5);
    let open = [
        ("a correction beside it", b(one()), b(two(json!({"exposure": 1})))),
        ("a grade", b(one()), b(bright)),
        (
            "a grade on one that follows",
            b(follows(0.8)),
            b({
                let mut j = follows(0.8);
                j["color"]["exposure"] = json!(1);
                j
            }),
        ),
        ("a weaker one", b(one()), b(with(&[part(1, 25.0, mosaic(5.0))]))),
        ("a part of what was hidden whole", b(with(&[all(mosaic(15.0))])), b(one())),
        ("one of two taken away", b(two(json!({"blur": 10}))), b(one())),
        ("both taken away", b(two(json!({"blur": 10}))), b(none())),
        (
            "on a clip that is not on screen",
            b(none()),
            of(vec![clip("a", "f", 1, 0.0, one()), clip("b", "f", 1, 4.0, none())], None),
        ),
        ("in a nested sequence, not on screen", nest(none(), none()), nest(one(), none())),
        ("in a nested sequence, a correction", nest(none(), one()), nest(none(), two(json!({"exposure": 1})))),
        ("on an adjustment switched off", over(Some(none())), over(Some(off(one())))),
        ("over nothing", of(vec![clip("a", "f", 1, 0.0, none())], None), over(Some(one()))),
        (
            "an adjustment that grades",
            over(Some(one())),
            over(Some({
                let mut j = one();
                j["color"]["exposure"] = json!(1);
                j
            })),
        ),
    ];
    let at = splice_model::Time::from_secs(5);
    for (what, before, now) in &hidden {
        assert!(hides_more(before, now, at), "{what}: was open");
        assert!(!hides_more(now, now, at), "{what}: the same");
    }
    for (what, before, now) in &open {
        assert!(!hides_more(before, now, at), "{what}: nothing was hidden");
    }
}
