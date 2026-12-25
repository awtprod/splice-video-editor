//! Blur, mosaic, sharpening and grain as the engine draws them: a hidden part is hidden in every
//! place a picture is drawn, and the rest is one picture everywhere.

mod common;

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use splice_engine::plan::{Strictness, plan_frame};
use splice_engine::{Engine, EngineOptions};
use splice_model::Project;
use splice_render::{Gpu, SignalCurve};
use splice_testmedia as tm;

const W: u32 = 320;
const H: u32 = 180;

fn project(value: &Value) -> Project {
    splice_model::migrate::open_any(&value.to_string()).expect("project opens").project
}

fn with(mut a: Value, b: Value) -> Value {
    a.as_object_mut().unwrap().extend(b.as_object().unwrap().clone());
    a
}

/// Grey, with "writing" in the middle: stripes from black to white, `scale` times 4 pixels wide.
/// Beside it a red disc.
fn plate(dir: &Path, scale: u32) -> PathBuf {
    let path = dir.join(format!("plate{scale}.mkv"));
    let (w, h, s) = (W * scale, H * scale, scale);
    let inside = format!("between(X,{0},{1})*between(Y,{2},{3})", 110 * s, 210 * s - 1, 60 * s, 120 * s - 1);
    let disc = format!("lt(hypot(X-{},Y-{}),{})", 50 * s, 90 * s, 25 * s);
    let graph = format!(
        "nullsrc=s={w}x{h}:r=24:d=2,format=yuv444p,geq=lum='if({inside},16+219*mod(floor(X/{0})+floor(Y/{0}),2),if({disc},90,120))':cb='if({disc},100,128)':cr='if({disc},200,128)',setparams=colorspace=bt709:color_primaries=bt709:color_trc=bt709:range=tv",
        4 * s
    );
    tm::ffmpeg(&["-f", "lavfi", "-i", &graph, "-c:v", "ffv1", path.to_str().unwrap()]);
    path
}

fn media(path: &Path) -> Value {
    json!({"id": "m", "name": "m", "src": path, "type": "video", "duration": 2})
}

fn clip(more: Value) -> Value {
    with(json!({"id": "c", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 2, "in": 0}), more)
}

fn sequence(media: Value, clips: Value) -> Value {
    json!({"name": "s", "width": W, "height": H, "fps": 24, "media": media, "clips": clips})
}

fn single(path: &Path, more: Value) -> Project {
    project(&sequence(json!([media(path)]), json!([clip(more)])))
}

struct Pic {
    w: u32,
    h: u32,
    px: Vec<[f32; 4]>,
}

fn sized(e: &mut Engine, gpu: &Gpu, p: &Project, frame: i64, (w, h): (u32, u32), strict: Strictness) -> Pic {
    let (tex, ..) = e.render_frame(gpu, p, frame, w, h, strict).expect("renders");
    let (w, h, px) = splice_render::read_texture(gpu, &tex).expect("reads");
    Pic { w, h, px: px.as_chunks::<4>().0.to_vec() }
}

fn monitor(e: &mut Engine, gpu: &Gpu, p: &Project, frame: i64) -> Pic {
    sized(e, gpu, p, frame, (p.width, p.height), Strictness::Monitor)
}

/// The largest difference of two pictures, in codes of 255.
fn apart(a: &Pic, b: &Pic) -> f32 {
    assert_eq!((a.w, a.h), (b.w, b.h));
    a.px.iter().zip(&b.px).flat_map(|(a, b)| (0..3).map(move |c| (a[c] - b[c]).abs())).fold(0.0, f32::max) * 255.0
}

/// How much of the writing can be read: the spread of what is where it stands (0.47 uncovered).
fn legible(p: &Pic) -> f64 {
    spread(p, [0.38, 0.62, 0.38, 0.62])
}

fn spread(p: &Pic, [x0, x1, y0, y1]: [f64; 4]) -> f64 {
    let inside: Vec<f64> = (0..p.px.len())
        .filter(|i| {
            let (x, y) = ((*i as u32 % p.w) as f64 / f64::from(p.w), (*i as u32 / p.w) as f64 / f64::from(p.h));
            (x0..x1).contains(&x) && (y0..y1).contains(&y)
        })
        .map(|i| f64::from(p.px[i][1]))
        .collect();
    let n = inside.len() as f64;
    let mean = inside.iter().sum::<f64>() / n;
    (inside.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / n).sqrt()
}

/// A window over the writing, with a soft edge outside it.
fn window() -> Value {
    json!({"shape": "rectangle", "x": 50, "y": 50, "width": 42, "height": 45, "feather": 4})
}

fn hiding(by: Value) -> Value {
    json!({"color": {"secondaries": [{"id": 1, "window": window(), "correction": by}]}})
}

fn adjustment() -> Value {
    json!({"id": "adj", "name": "adj", "src": "", "type": "video", "duration": 10, "adjustment": true})
}

fn nested(flat: Value) -> Value {
    let nest = json!({"id": "n", "name": "n", "src": "", "type": "video", "duration": 2, "nestedProject": flat});
    sequence(json!([nest]), json!([with(clip(json!({})), json!({"mediaId": "n"}))]))
}

#[test]
fn a_hidden_part_is_hidden_in_every_place_a_picture_is_drawn() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("finish-hidden");
    let path = plate(&dir, 1);
    let mut e = Engine::new(&gpu, EngineOptions::default());
    assert!(legible(&monitor(&mut e, &gpu, &single(&path, json!({})), 0)) > 0.4);
    let export = Strictness::Export;
    for by in [json!({"blur": 8}), json!({"mosaic": 20}), json!({"mosaic": 10, "blur": 4, "exposure": 0.2})] {
        let one = hiding(by.clone());
        let flat = sequence(json!([media(&path)]), json!([clip(one.clone())]));
        let p = project(&flat);
        let full = monitor(&mut e, &gpu, &p, 12);
        let most = legible(&full) + 0.01;
        assert!(most < 0.08, "{by}: {most}");
        let mut check = |what: &str, p: &Project, frame, size, strict| {
            let left = legible(&sized(&mut e, &gpu, p, frame, size, strict));
            assert!(left < most, "{by}: {what}: {left} over {most}");
        };
        check("the export", &p, 12, (W, H), export);
        check("the first picture", &p, 0, (W, H), export);
        check("the last picture", &p, 47, (W, H), export);
        for (what, size) in [("half", (W / 2, H / 2)), ("a quarter", (W / 4, H / 4)), ("a thumbnail", (40, 22))] {
            check(what, &p, 12, size, Strictness::Monitor);
        }
        check("twice the size", &p, 12, (W * 2, H * 2), export);
        let nest = project(&nested(flat.clone()));
        check("a nest", &nest, 12, (W, H), export);
        check("a nest at a quarter", &nest, 12, (W / 4, H / 4), Strictness::Monitor);
        let mc = json!({"id": "mc", "name": "mc", "src": "", "type": "video", "duration": 2,
                        "multicam": {"angles": [{"mediaId": "m"}, {"mediaId": "m"}], "audioMode": "camera1"}});
        let angle = with(clip(one.clone()), json!({"mediaId": "mc", "multicamAngle": 1}));
        check("a multicam clip", &project(&sequence(json!([media(&path), mc]), json!([angle]))), 12, (W, H), export);
        // The proxy is another file of half the size: the same project over it.
        let half = dir.join("half.mkv");
        let (from, to) = (path.to_str().unwrap(), half.to_str().unwrap());
        tm::ffmpeg(&["-i", from, "-vf", "scale=160:90:flags=neighbor", "-c:v", "ffv1", to]);
        check("a proxy", &single(&half, one.clone()), 12, (W, H), Strictness::Monitor);
        for more in [
            json!({"reverse": true}),
            json!({"speed": 0.5}),
            json!({"transform": {"x": 0, "y": 0, "scale": 101, "rotation": 0}}),
            json!({"transform": {"x": 0, "y": 0, "scale": 90, "rotation": 5}}),
            json!({"transform": {"x": 0.1, "y": 0.1, "scale": 100, "rotation": 0}}),
            json!({"effects": {"crop": {"left": 20, "top": 20}}}),
            json!({"effects": {"bypass": true}}),
            json!({"finish": {"sharpen": {"amount": 500, "radius": 1, "threshold": 0}}}),
        ] {
            check(&format!("with {more}"), &single(&path, with(one.clone(), more)), 12, (W, H), export);
        }
        // Half way through a dissolve into itself, and in each of its pictures.
        let a = with(clip(one.clone()), json!({"duration": 1}));
        let b = with(
            clip(one.clone()),
            json!({"id": "d", "start": 1, "duration": 1, "in": 0.5, "transition": "dissolve", "transitionDuration": 1}),
        );
        let dissolve = project(&sequence(json!([media(&path)]), json!([a, b])));
        for frame in [23, 24, 25, 36, 47] {
            check("a dissolve", &dissolve, frame, (W, H), export);
        }
        // Hidden by an adjustment clip over it; on a monitor of another shape too.
        let top = with(clip(one.clone()), json!({"id": "top", "mediaId": "adj", "track": 2}));
        let adjusted = project(&sequence(json!([media(&path), adjustment()]), json!([clip(json!({})), top])));
        check("an adjustment clip", &adjusted, 12, (W, H), export);
        check("an adjustment clip at a quarter", &adjusted, 12, (W / 4, H / 4), Strictness::Monitor);
        // (The same picture between bars: the writing is in the middle fifth.)
        let wide = sized(&mut e, &gpu, &adjusted, 12, (W * 2, H), Strictness::Monitor);
        assert!(spread(&wide, [0.44, 0.56, 0.38, 0.62]) < most, "bars");
        // The exported file.
        let out = dir.join("out.mkv");
        let codec = splice_media::encode::VideoCodec::parse("ffv1_444").unwrap();
        splice_engine::export::export(&mut e, &gpu, &p, &out, splice_engine::ExportOptions::picture(codec)).unwrap();
        for frame in [0, 47] {
            assert!(legible(&monitor(&mut e, &gpu, &single(&out, json!({})), frame)) < most, "the exported file");
        }
    }
}

/// A bypassed grade shows the picture before the grade; what the corrections hide stays hidden,
/// and by the same selection.
#[test]
fn a_bypassed_grade_goes_on_hiding() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("finish-bypass");
    let path = plate(&dir, 1);
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let color = |bypass: bool| {
        json!({"color": {"exposure": -1, "grade": {"bypass": bypass}, "secondaries": [
            {"id": 1, "window": window(), "correction": {"blur": 8}},
            // White by itself, a dark grey as graded: selected as graded, by both.
            {"id": 2, "window": {"shape": "rectangle", "x": 15, "y": 50, "width": 30, "height": 100},
             "qualifier": {"luma": {"low": 0, "high": 45}}, "correction": {"mosaic": 25, "exposure": 1}},
            // (It hides nothing: with a bypass it does nothing.)
            {"id": 3, "window": {"shape": "rectangle", "x": 85, "y": 50, "width": 30, "height": 100},
             "correction": {"exposure": -1}},
        ]}})
    };
    let bare = monitor(&mut e, &gpu, &single(&path, json!({})), 0);
    let on = monitor(&mut e, &gpu, &single(&path, color(false)), 0);
    let off = monitor(&mut e, &gpu, &single(&path, color(true)), 0);
    assert!(legible(&on) < 0.05 && legible(&off) < 0.05, "{} {}", legible(&on), legible(&off));
    // Off, the rest is the ungraded picture to the bit...
    let at = |p: &Pic, x: u32, y: u32| p.px[(y * W + x) as usize];
    assert_eq!(at(&off, 250, 20), at(&bare, 250, 20));
    assert!((at(&on, 250, 20)[1] - at(&bare, 250, 20)[1]).abs() > 0.05);
    // ... and the disc's edge is under the mosaic in both.
    let edge = |p: &Pic| (0..100).map(|x| (at(p, x, 90)[0] - at(p, x + 1, 90)[0]).abs()).fold(0.0, f32::max);
    assert!(edge(&bare) > 0.2);
    assert!((30..70).all(|x| at(&off, x, 90) != at(&bare, x, 90)), "the mosaic is there");
    // The same with an adjustment clip.
    let top = with(clip(color(true)), json!({"id": "top", "mediaId": "adj", "track": 2}));
    let adjusted = project(&sequence(json!([media(&path), adjustment()]), json!([clip(json!({})), top])));
    let adjusted = monitor(&mut e, &gpu, &adjusted, 0);
    assert!(apart(&adjusted, &off) < 1.5, "{}", apart(&adjusted, &off));
}

/// A title's window lies on the frame, not on the text's own small picture, with a bypass too.
#[test]
fn a_bypassed_grade_hides_the_same_part_of_a_title() {
    let Some(gpu) = common::gpu() else { return };
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let title = |style: Value, color: Value| {
        let style = with(json!({"fontSize": 20, "color": "#ffffff", "x": 50, "y": 50, "shadow": false}), style);
        let t = json!({"id": "t", "mediaId": null, "type": "title", "track": 1, "start": 0, "duration": 2, "in": 0,
                       "title": "HHHH", "titleStyle": style, "color": color});
        project(&json!({"name": "t", "width": W, "height": H, "fps": 24, "media": [], "clips": [t]}))
    };
    let color = |bypass: bool| {
        json!({"grade": {"bypass": bypass}, "secondaries": [{"id": 1, "correction": {"mosaic": 25},
            "window": {"shape": "rectangle", "x": 25, "y": 50, "width": 50, "height": 100}}]})
    };
    for (what, style, frame) in [("a title", json!({}), 0), ("a roll", json!({"motion": "roll"}), 24)] {
        let bare = monitor(&mut e, &gpu, &title(style.clone(), json!({})), frame);
        let on = monitor(&mut e, &gpu, &title(style.clone(), color(false)), frame);
        let off = monitor(&mut e, &gpu, &title(style.clone(), color(true)), frame);
        assert!(apart(&on, &bare) > 60.0, "{what}");
        assert!(apart(&on, &off) < 0.5, "{what}: {}", apart(&on, &off));
    }
}

/// Hidden by keyframes alone, as when a cover is switched on in the middle of a clip.
#[test]
fn a_clip_that_hides_by_keyframes_alone_counts_as_one_that_hides() {
    let clip = |keys: Value, on: bool| {
        let color = json!({"secondaries": [{"id": 2, "enabled": on, "window": window()}], "secondaryKeyframes": keys});
        let p = project(&sequence(json!([media(Path::new("m.mov"))]), json!([clip(json!({"color": color}))])));
        splice_engine::secondary::hides(&p.clips[0])
    };
    let from = |v: f64, to: f64| json!([{"time": 0, "value": v}, {"time": 1, "value": to}]);
    assert!(clip(json!({"secondary.2.mosaic": from(0.0, 20.0)}), true));
    assert!(clip(json!({"secondary.2.blur": from(8.0, 0.0)}), true));
    assert!(!clip(json!({"secondary.2.blur": from(0.0, 0.0)}), true));
    assert!(!clip(json!({"secondary.2.window.x": from(8.0, 20.0)}), true));
    assert!(!clip(json!({"secondary.2.mosaic": from(0.0, 20.0)}), false));
}

/// Clips that change size need other textures at every frame. What a frame has done with is soon
/// let go of, also when a frame is made of several pictures (a nest, an adjustment clip).
#[test]
fn clips_that_change_size_do_not_fill_the_graphics_memory() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("finish-memory");
    let path = plate(&dir, 2);
    let layers = |to: f64| {
        let more = |n: usize| {
            let from = 100.0 - 10.0 * n as f64;
            let id = ["c", "d", "e"][n];
            let keys = json!({"scale": [{"time": 0, "value": from}, {"time": 2, "value": from * to}]});
            let hide = with(all(), hiding(json!({"mosaic": 12, "blur": 5})));
            with(hide, json!({"id": id, "track": n + 1, "keyframes": keys}))
        };
        let clips: Vec<Value> = (0..3).map(|n| clip(more(n))).collect();
        let top = with(clip(all()), json!({"id": "top", "mediaId": "adj", "track": 4}));
        let flat = sequence(json!([media(&path), adjustment()]), json!([clips[0], clips[1], clips[2], top]));
        project(&nested(flat))
    };
    let size = (2 * W, 2 * H);
    // The most a run holds, over what its first frame does.
    let most = |to: f64| {
        let mut e = Engine::new(&gpu, EngineOptions::default());
        let p = layers(to);
        let held = |_: &Pic| gpu.device.generate_allocator_report().map(|r| r.total_allocated_bytes);
        let first = held(&sized(&mut e, &gpu, &p, 0, size, Strictness::Monitor))?;
        (1..48)
            .step_by(2)
            .map(|f| held(&sized(&mut e, &gpu, &p, f, size, Strictness::Monitor)))
            .collect::<Option<Vec<_>>>()
            .map(|all| all.into_iter().max().unwrap_or(0).saturating_sub(first))
    };
    let (Some(still), Some(moving)) = (most(1.0), most(0.8)) else { return };
    // (One new set a frame would be more than thirty times as much.)
    assert!(still > 0 && moving <= 4 * still, "over the first frame: {still} bytes standing still, {moving} moving");
}

fn all() -> Value {
    json!({"finish": {"blur": {"amount": 1, "direction": "across"},
        "sharpen": {"amount": 150, "radius": 0.5, "threshold": 0}, "grain": {"amount": 30, "size": 0.8, "color": true}}})
}

#[test]
fn every_place_draws_the_same_blur_sharpening_and_grain() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("finish-places");
    let path = plate(&dir, 1);
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let more = with(all(), hiding(json!({"mosaic": 12})));
    let flat = sequence(json!([media(&path)]), json!([clip(more.clone())]));
    let p = project(&flat);
    assert!(plan_frame(&p, 24, Strictness::Monitor).unwrap().notices.is_empty());
    let want = monitor(&mut e, &gpu, &p, 24);
    let plain = monitor(&mut e, &gpu, &single(&path, json!({})), 24);
    assert!(apart(&want, &plain) > 60.0);
    let mut close = |what: &str, p: &Project, frame, strict, codes: f32| {
        let d = apart(&sized(&mut e, &gpu, p, frame, (W, H), strict), &want);
        assert!(d <= codes, "{what}: {d} codes");
    };
    close("the export's picture", &p, 24, Strictness::Export, 0.0);
    close("a nest", &project(&nested(flat)), 24, Strictness::Monitor, 1.0);
    let mc = json!({"id": "mc", "name": "mc", "src": "", "type": "video", "duration": 2,
                    "multicam": {"angles": [{"mediaId": "m"}, {"mediaId": "m"}], "audioMode": "camera1"}});
    let angle = with(clip(more.clone()), json!({"mediaId": "mc", "multicamAngle": 1}));
    let mc = project(&sequence(json!([media(&path), mc]), json!([angle])));
    close("a multicam clip", &mc, 24, Strictness::Monitor, 1.0);
    // (An adjustment clip under the clip's name has the clip's grain.)
    let under = clip(json!({"id": "under"}));
    let top = with(clip(more.clone()), json!({"mediaId": "adj", "track": 2}));
    let adjusted = project(&sequence(json!([media(&path), adjustment()]), json!([under, top])));
    close("an adjustment clip", &adjusted, 24, Strictness::Monitor, 1.5);
    // Later on the timeline: the same picture, its grain with it.
    let later = project(&sequence(json!([media(&path)]), json!([with(clip(more.clone()), json!({"start": 5}))])));
    close("moved", &later, 24 + 120, Strictness::Monitor, 0.0);
    // Another engine, as another machine's export.
    let mut other = Engine::new(&gpu, EngineOptions::default());
    assert_eq!(apart(&sized(&mut other, &gpu, &p, 24, (W, H), Strictness::Export), &want), 0.0);
    // The export's file.
    let out = dir.join("out.mkv");
    let codec = splice_media::encode::VideoCodec::parse("ffv1_444").unwrap();
    splice_engine::export::export(&mut e, &gpu, &p, &out, splice_engine::ExportOptions::picture(codec)).unwrap();
    let file = monitor(&mut e, &gpu, &single(&out, json!({})), 24);
    // (8-bit Y'CbCr 4:4:4.)
    assert!(apart(&file, &want) < 4.0, "the exported file: {}", apart(&file, &want));
    // The same clip in twice as many pixels (UHD for HD), seen as large: the same look.
    let four = monitor(&mut e, &gpu, &single(&plate(&dir, 2), more.clone()), 24);
    let no_grain = |v: &Value| {
        let mut v = v.clone();
        v["finish"].as_object_mut().unwrap().remove("grain");
        v
    };
    let calm = |p: &Pic| {
        let right = |i: &usize| *i as u32 % W > 240;
        Pic { w: W - 241, h: H, px: (0..p.px.len()).filter(right).map(|i| p.px[i]).collect() }
    };
    assert!(apart(&calm(&four), &calm(&want)) < 1.5, "its grain");
    let (a, b) = (single(&path, no_grain(&more)), single(&plate(&dir, 2), no_grain(&more)));
    let (a, b) = (monitor(&mut e, &gpu, &a, 24), monitor(&mut e, &gpu, &b, 24));
    let mean = a.px.iter().zip(&b.px).map(|(a, b)| (a[1] - b[1]).abs()).sum::<f32>() / a.px.len() as f32 * 255.0;
    assert!(mean < 1.0, "{mean} codes on average");
}

#[test]
fn nothing_is_nothing_to_the_bit_and_keyframes_grow_from_it() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("finish-zero");
    let path = plate(&dir, 1);
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let bits = |p: &Pic| p.px.iter().map(|p| p.map(f32::to_bits)).collect::<Vec<_>>();
    for base in [json!({}), json!({"color": {"exposure": 0.4, "contrast": 120}})] {
        let plain = bits(&monitor(&mut e, &gpu, &single(&path, base.clone()), 0));
        for nothing in [
            json!({"finish": {"blur": {"amount": 0}, "sharpen": {"amount": 0, "radius": 1}, "grain": {"amount": 0}}}),
            json!({"finish": {"blur": {"direction": "up"}, "sharpen": {}, "grain": {"seed": 3}}}),
            with(all(), json!({"effects": {"bypass": true}})),
            json!({"finish": {"keyframes": {"finish.blur.amount": [{"time": 0, "value": 0}, {"time": 1, "value": 5}]}}}),
        ] {
            let got = bits(&monitor(&mut e, &gpu, &single(&path, with(base.clone(), nothing.clone())), 0));
            assert!(got == plain, "{base} {nothing}");
        }
    }
    // What hides nothing yet, or nothing here.
    let plain = bits(&monitor(&mut e, &gpu, &single(&path, json!({})), 0));
    let list = |v: Value| json!({"color": {"secondaries": [v]}});
    for nothing in [
        list(json!({"id": 1, "correction": {"blur": 0, "mosaic": 0}})),
        list(json!({"id": 1, "enabled": false, "correction": {"blur": 5, "mosaic": 5}})),
    ] {
        assert!(bits(&monitor(&mut e, &gpu, &single(&path, nothing.clone()), 0)) == plain, "{nothing}");
    }
    // Growing: the writing is less and less legible.
    let keys = json!({"finish.blur.amount": [{"time": 0, "value": 0}, {"time": 2, "value": 1.5}]});
    let p = single(&path, json!({"keyframes": keys}));
    let left = [0, 8, 16, 47].map(|f| legible(&monitor(&mut e, &gpu, &p, f)));
    assert!(left.is_sorted_by(|a, b| a > b) && left[3] < 0.05, "{left:?}");
    let keys = json!({"color": {"secondaries": [{"id": 2, "window": window()}], "secondaryKeyframes":
        {"secondary.2.mosaic": [{"time": 0, "value": 0}, {"time": 2, "value": 20}]}}});
    let p = single(&path, keys);
    let left = [0, 47].map(|f| legible(&monitor(&mut e, &gpu, &p, f)));
    assert!(left[0] > 0.4 && left[1] < 0.08, "{left:?}");
}

#[test]
fn grain_is_new_on_every_frame_and_as_strong_at_a_quarter() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("finish-grain");
    let path = plate(&dir, 1);
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let grain =
        |more: Value| single(&path, json!({"finish": {"grain": with(json!({"amount": 80, "size": 0.3}), more)}}));
    let p = grain(json!({}));
    // A calm grey part of the picture (of a spread of 0.12 at most).
    let calm = |p: &Pic| spread(p, [0.72, 0.98, 0.05, 0.95]);
    let one = monitor(&mut e, &gpu, &p, 3);
    let full = calm(&one);
    assert!((0.08..0.105).contains(&full), "{full}");
    let two = monitor(&mut e, &gpu, &p, 4);
    assert!(apart(&one, &two) > 40.0, "the next frame");
    assert!(apart(&one, &monitor(&mut e, &gpu, &grain(json!({"seed": 1})), 3)) > 40.0, "another grain");
    for size in [(W / 2, H / 2), (W / 4, H / 4), (W * 2, H * 2)] {
        let s = calm(&sized(&mut e, &gpu, &p, 3, size, Strictness::Monitor));
        assert!((s / full - 1.0).abs() < 0.07, "{size:?}: {s} for {full}");
    }
}

#[test]
fn a_titles_blur_is_soft_all_round() {
    let Some(gpu) = common::gpu() else { return };
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let title = |text: &str, style: Value, more: Value| {
        let style = with(json!({"fontSize": 20, "color": "#ffffff", "x": 50, "y": 50, "shadow": false}), style);
        let t = json!({"id": "t", "mediaId": null, "type": "title", "track": 1, "start": 0, "duration": 2, "in": 0,
                       "title": text, "titleStyle": style});
        project(&json!({"name": "t", "width": W, "height": H, "fps": 24, "media": [], "clips": [with(t, more)]}))
    };
    let blur = json!({"finish": {"blur": {"amount": 3}}});
    for (what, style, frame) in [("a title", json!({}), 0), ("a roll", json!({"motion": "roll"}), 24)] {
        let sharp = monitor(&mut e, &gpu, &title("HHH", style.clone(), json!({})), frame);
        let soft = monitor(&mut e, &gpu, &title("HHH", style.clone(), blur.clone()), frame);
        let sum = |p: &Pic| p.px.iter().map(|v| f64::from(v[1])).sum::<f64>();
        let ink = |p: &Pic, least: f32| p.px.iter().filter(|v| v[1] > least).count();
        assert!(ink(&sharp, 0.02) > 100, "{what}");
        assert!(ink(&soft, 0.02) > 2 * ink(&sharp, 0.02), "{what}: it goes past the letters");
        // Nothing of its light is cut off at the edge of the text's own picture.
        assert!((sum(&soft) / sum(&sharp) - 1.0).abs() < 0.12, "{what}: {} for {}", sum(&soft), sum(&sharp));
        // Cropped, it ends where the crop is.
        let crop = with(blur.clone(), json!({"effects": {"crop": {"left": 50}}}));
        let cut = monitor(&mut e, &gpu, &title("HHH", style, crop), frame);
        let left = cut.px.iter().enumerate().filter(|(i, v)| *i as u32 % W < W / 2 && v[1] > 0.0).count();
        assert_eq!(left, 0, "{what}");
        // (After the blur: what is left is as it is without the crop.)
        for (i, (a, b)) in cut.px.iter().zip(&soft.px).enumerate().filter(|(i, _)| *i as u32 % W > W / 2) {
            assert!((a[1] - b[1]).abs() < 1e-3, "{what}: at {i}: {a:?} {b:?}");
        }
    }
    // A name hidden in a title.
    let hide = json!({"color": {"secondaries": [{"id": 1, "correction": {"mosaic": 25}}]}});
    let flat = monitor(&mut e, &gpu, &title("HHH", json!({}), hide), 0);
    let bare = monitor(&mut e, &gpu, &title("HHH", json!({}), json!({})), 0);
    assert!(legible(&flat) < legible(&bare) * 0.6, "{} {}", legible(&flat), legible(&bare));
}

#[test]
fn an_hdr_master_hides_on_every_clip_and_says_where_it_does_not() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("finish-hdr");
    let path = plate(&dir, 1);
    let mut e = Engine::new(&gpu, EngineOptions::default());
    e.set_program(Some(splice_engine::colour::Program { signal: SignalCurve::Pq })).unwrap();
    let plain = monitor(&mut e, &gpu, &single(&path, json!({})), 0);
    let bare = legible(&plain);
    let red = json!({"hue": {"low": 330, "high": 30, "soft": 10}, "saturation": {"low": 20, "high": 100}});
    for (what, color) in [
        ("a window", hiding(json!({"blur": 8}))),
        ("a mosaic", hiding(json!({"mosaic": 20}))),
        ("a bypassed grade", {
            let mut c = hiding(json!({"blur": 8}));
            c["color"]["grade"] = json!({"bypass": true, "lift": [0.1, 0, 0, 0]});
            c["color"]["exposure"] = json!(1);
            c
        }),
        ("keyframes", {
            let mut c = hiding(json!({}));
            let keys = json!([{"time": 0, "value": 20}, {"time": 1, "value": 25}]);
            c["color"]["secondaryKeyframes"] = json!({"secondary.1.mosaic": keys});
            c
        }),
    ] {
        let got = monitor(&mut e, &gpu, &single(&path, color), 0);
        assert!(legible(&got) < 0.12 * bare, "{what}: {} of {bare}", legible(&got));
        assert_eq!(got.px[5], plain.px[5], "{what}: the rest is as it was");
    }
    // By its colour: the disc, and nothing else.
    let disc = json!({"color": {"secondaries": [{"id": 1, "qualifier": red, "correction": {"mosaic": 25}}]}});
    let got = monitor(&mut e, &gpu, &single(&path, disc), 0);
    let changed = |x: u32, y: u32| got.px[(y * W + x) as usize] != plain.px[(y * W + x) as usize];
    assert!((30..70).filter(|x| changed(*x, 90)).count() > 35 && !changed(160, 90) && !changed(300, 20));
    // Blur, sharpening and grain, on a clip and on an adjustment clip.
    let own = monitor(&mut e, &gpu, &single(&path, all()), 0);
    assert!(apart(&own, &plain) > 20.0);
    let top = |more: Value| {
        let under = clip(json!({"id": "under"}));
        let top = with(clip(more), json!({"mediaId": "adj", "track": 2}));
        project(&sequence(json!([media(&path), adjustment()]), json!([under, top])))
    };
    let adjusted = monitor(&mut e, &gpu, &top(all()), 0);
    assert!(apart(&adjusted, &own) < 2.0, "{}", apart(&adjusted, &own));
    // Hidden by an adjustment clip: refused in words, never drawn uncovered.
    for color in [hiding(json!({"blur": 8})), {
        let mut c = hiding(json!({"mosaic": 8}));
        c["color"]["grade"] = json!({"bypass": true});
        c
    }] {
        let err = e
            .render_frame(&gpu, &top(color), 0, W, H, Strictness::Export)
            .map(|_| ())
            .expect_err("refused")
            .to_string();
        assert!(err.contains("hides a part of the picture") && err.contains("on the clips themselves"), "{err}");
    }
    // A correction of the colour of an SDR clip is refused as before.
    let both = hiding(json!({"blur": 8, "exposure": 1}));
    assert!(e.render_frame(&gpu, &single(&path, both), 0, W, H, Strictness::Export).is_err());
}
