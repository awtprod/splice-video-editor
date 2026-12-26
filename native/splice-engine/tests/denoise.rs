//! Noise reduction as the engine draws it: one picture however it is come to, in every place a clip
//! is drawn. (What it is worth, and its own rules: `splice-render/tests/denoise*.rs`.)

mod common;
#[path = "../../splice-render/tests/films/mod.rs"]
mod films;

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use films::*;
use serde_json::{Value, json};
use splice_engine::{Engine, EngineError, EngineOptions, PlaybackSession, SequenceId, Strictness, Time, denoise};
use splice_model::{ClipId, Project};
use splice_render::Gpu;
use splice_testmedia as tm;

const W: usize = 256;
const H: usize = 144;
/// Frames of each of the film's two shots.
const SHOT: usize = 8;
const FFV1: [&str; 6] = ["-c:v", "ffv1", "-g", "1", "-colorspace", "bt709"];
const TAGS: [&str; 6] = ["-color_primaries", "bt709", "-color_trc", "bt709", "-color_range", "tv"];

fn flipped(f: &Frame) -> Frame {
    f.each_ref().map(|p| Plane::new(p.w, p.h, |x, y| p.d[(p.h - 1 - y) * p.w + (p.w - 1 - x)]))
}

fn write(path: &Path, frames: &[Frame]) {
    record(path, frames, 10, &[FFV1, TAGS].concat());
}

/// A film of two shots (a ball crosses a wall; a pan over it, upside down), and its clean frames.
fn shots(dir: &Path) -> (PathBuf, Vec<Frame>, Vec<Frame>) {
    let (mut clean, mut noisy) = film(Scene::Ball, &HIGH, W, H, SHOT, 3);
    let (c, n) = film(Scene::Pan(3.0, 1.0), &HIGH, W, H, SHOT, 4);
    clean.extend(c.iter().map(flipped));
    noisy.extend(n.iter().map(flipped));
    let path = dir.join("shots.mkv");
    write(&path, &noisy);
    (path, clean, noisy)
}

fn project(value: &Value) -> Project {
    splice_model::migrate::open_any(&value.to_string()).expect("project opens").project
}

fn with(mut a: Value, b: Value) -> Value {
    a.as_object_mut().unwrap().extend(b.as_object().unwrap().clone());
    a
}

fn media(path: &Path) -> Value {
    json!({"id": "m", "name": "m", "src": path, "type": "video", "duration": 0.64})
}

fn clip(more: Value) -> Value {
    with(json!({"id": "c", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 0.64, "in": 0}), more)
}

fn sequence(media: Value, clips: Value) -> Value {
    json!({"name": "s", "width": W, "height": H, "fps": 25, "media": media, "clips": clips})
}

fn single(path: &Path, more: Value) -> Project {
    project(&sequence(json!([media(path)]), json!([clip(more)])))
}

/// The noise of these films, as it is measured.
fn on(more: Value) -> Value {
    let noise =
        json!({"luma": 3.0, "lumaGrain": 45, "color": 2.3, "colorGrain": 40, "levels": [1.3, 1.1, 0.9, 0.9, 0.8]});
    json!({"denoise": with(json!({"noise": noise}), more)})
}

type Pic = Vec<[f32; 4]>;

fn drawn(e: &mut Engine, gpu: &Gpu, p: &Project, frame: i64, strict: Strictness) -> Pic {
    let (tex, ..) = e.render_frame(gpu, p, frame, p.width, p.height, strict).expect("renders");
    splice_render::read_texture(gpu, &tex).expect("reads").2.as_chunks::<4>().0.to_vec()
}

fn exported(e: &mut Engine, gpu: &Gpu, p: &Project, frame: i64) -> Pic {
    e.release();
    drawn(e, gpu, p, frame, Strictness::Export)
}

fn paused(e: &mut Engine, gpu: &Gpu, p: &Project, frame: i64) -> Pic {
    drawn(e, gpu, p, frame, Strictness::Monitor)
}

/// How far a picture is from another, as the noise it would be (green, in percent).
fn off(a: &Pic, b: &Pic) -> f64 {
    let sum: f64 = a.iter().zip(b).map(|(a, b)| f64::from(a[1] - b[1]).powi(2)).sum();
    (sum / a.len() as f64).sqrt() * 100.0
}

/// Whatever was shown before, and in whatever order: the paused frame, the exported one and the one
/// played are the same.
#[test]
fn a_paused_frame_is_the_exported_one_whatever_was_shown_before() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("denoise-order");
    let (path, ..) = shots(&dir);
    let half = json!({"duration": 0.32, "in": 0.16});
    let clips = [
        json!({}),
        json!({"reverse": true}),
        with(half.clone(), json!({"speed": 2.0, "duration": 0.32})),
        with(half, json!({"speed": 0.5, "duration": 0.64})),
        frozen(6),
    ];
    for (i, more) in clips.into_iter().enumerate() {
        let p = single(&path, with(on(json!({"frames": 2})), more));
        let last = splice_engine::plan::timeline_frames(&p) - 1;
        // Each frame by an engine that remembers nothing else.
        let mut fresh = Engine::new(&gpu, EngineOptions::default());
        let alone: Vec<Pic> = (0..=last).map(|f| exported(&mut fresh, &gpu, &p, f)).collect();
        // (Little room, so that what was shown goes.)
        let small = EngineOptions { cache_bytes: 5 << 20, gpu_frames: 3, ..Default::default() };
        let rooms = [(EngineOptions::default(), "with room"), (small, "with little room")];
        // (The reversed one with both.)
        for (options, name) in rooms.into_iter().skip(usize::from(i != 1)) {
            let mut e = Engine::new(&gpu, options);
            let forwards = 0..=last;
            let jumps = [last / 2, 1, last, last / 2 + 1, 0];
            for f in forwards.chain((0..=last).rev()).chain(jumps) {
                assert!(paused(&mut e, &gpu, &p, f) == alone[f as usize], "clip {i}, frame {f} {name}");
            }
            let mut session = PlaybackSession::new(SequenceId::Main, 1.0);
            let target = splice_render::Compositor::target(&gpu, p.width, p.height).unwrap();
            for f in 0..=last {
                session.render(&mut e, &gpu, &p, p.frame_rate.frames(f), &target).unwrap();
            }
            for f in [last, 2, last - 1] {
                assert!(paused(&mut e, &gpu, &p, f) == alone[f as usize], "clip {i}, frame {f} {name}, after playing");
                assert!(drawn(&mut e, &gpu, &p, f, Strictness::Export) == alone[f as usize], "exported after playing");
            }
        }
    }
}

/// A clip that stands still at a frame of its file.
fn frozen(frame: u32) -> Value {
    let stop = json!([{"time": 0, "value": 0, "interp": "hold"}, {"time": 0.2, "value": 0}]);
    json!({"duration": 0.2, "in": (f64::from(frame) + 0.5) / 25.0, "keyframes": {"speed": stop}})
}

/// A frozen clip is the running one's frame, cleaned with the file's frames before and after it (not
/// with copies of itself, which have the same noise).
#[test]
fn a_frozen_frame_is_as_clean_as_the_running_one() {
    let Some(gpu) = common::gpu() else { return };
    let (path, ..) = shots(&tm::scratch("denoise-frozen"));
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let running = exported(&mut e, &gpu, &single(&path, on(json!({"frames": 2}))), 6);
    let still = single(&path, with(on(json!({"frames": 2})), frozen(6)));
    for f in 0..5 {
        assert!(paused(&mut e, &gpu, &still, f) == running, "frame {f}");
    }
    let alone = exported(&mut e, &gpu, &single(&path, with(on(json!({"frames": 0})), frozen(6))), 0);
    assert!(off(&alone, &running) > 0.1, "the frames before and after took part");
}

/// The frames before and after are used up to a cut in the file, and not beyond it: a shot looks as
/// it does in a file of its own.
#[test]
fn a_cut_in_the_file_is_the_end() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("denoise-cut");
    let (path, clean, noisy) = shots(&dir);
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let parts = [("a.mkv", &noisy[..SHOT]), ("b.mkv", &noisy[SHOT..])];
    let [a, b] = parts.map(|(name, frames)| {
        write(&dir.join(name), frames);
        single(&dir.join(name), with(on(json!({"frames": 2})), json!({"duration": 0.32})))
    });
    let whole = single(&path, on(json!({"frames": 2})));
    let n = SHOT as i64;
    for (at, part, f) in [(n - 2, &a, n - 2), (n - 1, &a, n - 1), (n, &b, 0), (n + 1, &b, 1)] {
        assert!(exported(&mut e, &gpu, &whole, at) == exported(&mut e, &gpu, part, f), "frame {at}");
    }
    // Within a shot they are used, and are worth it.
    write(&dir.join("clean.mkv"), &clean);
    let clean = single(&dir.join("clean.mkv"), json!({}));
    let mut at =
        |more: Value, f: i64| off(&exported(&mut e, &gpu, &single(&path, more), f), &exported(&mut e, &gpu, &clean, f));
    for f in [3, n + 3] {
        let [none, alone, one, two] =
            [json!({}), on(json!({"frames": 0})), on(json!({"frames": 1})), on(json!({"frames": 2}))]
                .map(|more| at(more, f));
        assert!(alone < 0.62 * none && one < 0.93 * alone && two < alone, "{f}: {none} {alone} {one} {two}");
    }
}

/// One frame on each side is the next one and the one before, and two are the next two: what another frame
/// holds changes nothing.
#[test]
fn only_the_frames_beside_it_take_part() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("denoise-beside");
    let (_, noisy) = film(Scene::Still, &HIGH, W, H, 9, 5);
    let (_, other) = film(Scene::Still, &HIGH, W, H, 9, 77);
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let mut at = |changed: Option<usize>, each_side: u8| {
        let mut f = noisy.clone();
        changed.into_iter().for_each(|k| f[k] = other[k].clone());
        let path = dir.join(format!("{changed:?}.mkv"));
        if !path.exists() {
            write(&path, &f);
        }
        exported(&mut e, &gpu, &single(&path, with(on(json!({"frames": each_side})), json!({"duration": 0.36}))), 4)
    };
    for each_side in [0u8, 1, 2] {
        let as_it_is = at(None, each_side);
        for k in (0usize..9).filter(|k| *k != 4) {
            let takes_part = k.abs_diff(4) <= usize::from(each_side);
            assert_eq!(at(Some(k), each_side) != as_it_is, takes_part, "{each_side} on each side, frame {k}");
        }
    }
}

/// A file whose colour tags change on the way, read by a matrix chosen by hand: the frames beyond the change
/// are left out, whether they were shown before (and are on the GPU) or not.
#[test]
fn frames_of_other_colour_tags_are_left_out_whatever_was_shown() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("denoise-tags");
    let (_, noisy) = film(Scene::Still, &HIGH, W, H, 12, 5);
    let part = |name: &str, frames: &[Frame], matrix: &str| {
        let path = dir.join(name);
        let codec = ["-c:v", "libx264", "-qp", "4", "-bf", "0", "-x264-params", matrix];
        record(&path, frames, 8, &codec);
        std::fs::read(&path).unwrap()
    };
    let tags = |m: &str| format!("keyint=1:colormatrix={m}:colorprim=bt709:transfer=bt709");
    let mut both = part("a.h264", &noisy[..6], &tags("bt709"));
    both.extend(part("b.h264", &noisy[6..], &tags("smpte170m")));
    std::fs::write(dir.join("both.h264"), both).unwrap();
    let path = dir.join("tags.mkv");
    let args = ["-r", "25", "-i", dir.join("both.h264").to_str().unwrap(), "-c", "copy", path.to_str().unwrap()]
        .map(String::from);
    tm::ffmpeg(&args.each_ref().map(|a| a.as_str()));
    // The first six frames in a file of their own.
    let first = dir.join("first.mkv");
    tm::ffmpeg(&["-r", "25", "-i", dir.join("a.h264").to_str().unwrap(), "-c", "copy", first.to_str().unwrap()]);
    let of = |path: &Path, sides: u8| {
        let mut m = media(path);
        (m["colorMatrix"], m["colorMatrixOverride"], m["duration"]) = (json!("bt709"), json!("bt709"), json!(0.48));
        let c = clip(with(on(json!({"frames": sides})), json!({"duration": 0.48})));
        project(&sequence(json!([m]), json!([c])))
    };
    let p = of(&path, 2);
    let new = || Engine::new(&gpu, EngineOptions::default());
    for f in [5, 6, 4, 7] {
        let alone = exported(&mut new(), &gpu, &p, f);
        let mut e = new();
        for g in [7, 6, 5, 4, 8, 3] {
            paused(&mut e, &gpu, &p, g);
        }
        assert!(paused(&mut e, &gpu, &p, f) == alone, "frame {f}");
        if f < 6 {
            assert!(
                alone == exported(&mut new(), &gpu, &of(&first, 2), f),
                "frame {f}: nothing from beyond the change"
            );
        }
    }
    // (And they do take part up to there.)
    assert!(exported(&mut new(), &gpu, &p, 5) != exported(&mut new(), &gpu, &of(&path, 0), 5));
}

/// A clip that asks for nothing is drawn as one that says nothing, and costs nothing.
#[test]
fn without_it_nothing_changes_and_nothing_is_kept() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("denoise-none");
    let (path, ..) = shots(&dir);
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let plain = paused(&mut e, &gpu, &single(&path, json!({})), 3);
    let bypassed = with(on(json!({})), json!({"effects": {"bypass": true}}));
    for none in [on(json!({"enabled": false})), on(json!({"luma": 0, "color": 0})), bypassed] {
        assert!(paused(&mut e, &gpu, &single(&path, none.clone()), 3) == plain, "{none}");
        assert_eq!(e.denoise_held(), (0, 0));
    }
    let p = single(&path, on(json!({"frames": 2})));
    let first = paused(&mut e, &gpu, &p, 0);
    assert!(first != plain);
    let held = e.denoise_held();
    assert!((1..80).contains(&held.0), "{held:?}");
    for f in 1..16 {
        paused(&mut e, &gpu, &p, f);
        let now = e.denoise_held();
        assert!(now.0 <= held.0 + 12 && now.1 <= 4, "{now:?}");
    }
    // A few frames without it, and all of it is given back.
    for _ in 0..4 {
        paused(&mut e, &gpu, &single(&path, json!({})), 3);
    }
    assert_eq!(e.denoise_held(), (0, 0));
}

/// While it plays: within the frame, or not at all where that is too much; in a compound clip too.
#[test]
fn playing_leaves_out_what_takes_long_and_stopping_brings_it_back() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("denoise-live");
    let (path, ..) = shots(&dir);
    let nest = |more: Value| {
        let inner = sequence(json!([media(&path)]), json!([clip(more)]));
        let m = json!({"id": "n", "name": "n", "src": "", "type": "video", "duration": 0.64, "nestedProject": inner});
        project(&sequence(json!([m]), json!([with(clip(json!({})), json!({"mediaId": "n"}))])))
    };
    let onto = |e: &mut Engine, p: &Project, playing: bool| -> Pic {
        let (mut s, main) = (PlaybackSession::new(SequenceId::Main, 1.0), SequenceId::Main);
        let target = splice_render::Compositor::target(&gpu, p.width, p.height).unwrap();
        let time = p.frame_rate.frames(3);
        match playing {
            true => s.render(e, &gpu, p, time, &target).unwrap(),
            false => e.render(&gpu, p, &main, time, &target).unwrap(),
        };
        let (.., px) = splice_render::read_texture(&gpu, &target).unwrap();
        px.as_chunks::<4>().0.to_vec()
    };
    let alone_in = |p: &Project| onto(&mut Engine::new(&gpu, EngineOptions::default()), p, false);
    for (name, of) in [("a clip", &(|more: Value| single(&path, more)) as &dyn Fn(Value) -> Project), ("a nest", &nest)]
    {
        let full = of(on(json!({"frames": 2})));
        let still = alone_in(&full);
        let alone = alone_in(&of(on(json!({"frames": 0}))));
        let none = alone_in(&of(json!({})));
        assert!(still != alone && alone != none);
        let mut e = Engine::new(&gpu, EngineOptions::default());
        // (These tests' GPU is none, so nothing is done while playing.)
        assert!(onto(&mut e, &full, true) == none, "{name}: without a graphics card");
        assert!(onto(&mut e, &full, false) == still, "{name}");
        e.set_live_denoise((W * H) as u64);
        assert!(onto(&mut e, &full, true) == alone, "{name}: within the frame");
        assert!(onto(&mut e, &full, false) == still, "{name}: stopped");
        e.set_live_denoise((W * H) as u64 - 1);
        assert!(onto(&mut e, &full, true) == none, "{name}: too large");
        assert!(onto(&mut e, &full, false) == still, "{name}: stopped again");
    }
}

/// A picture file, a compound clip as a whole, a log and an HDR source, and an HDR master: less noise
/// in each.
#[test]
fn every_kind_of_picture_is_cleaned() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("denoise-kinds");
    let (clean, noisy) = film(Scene::Still, &HIGH, W, H, 5, 9);
    let [c, n] = [("clean", &clean), ("noisy", &noisy)].map(|(name, f)| {
        let path = dir.join(format!("{name}.mkv"));
        write(&path, f);
        let png = dir.join(format!("{name}.png"));
        tm::ffmpeg(&["-i", path.to_str().unwrap(), "-frames:v", "1", "-pix_fmt", "rgb48be", png.to_str().unwrap()]);
        let hlg = dir.join(format!("{name}-hlg.mkv"));
        let tags = "setparams=colorspace=bt2020nc:color_primaries=bt2020:color_trc=arib-std-b67:range=tv";
        tm::ffmpeg(&["-i", path.to_str().unwrap(), "-vf", tags, "-c:v", "ffv1", hlg.to_str().unwrap()]);
        [path, png, hlg]
    });
    let still = |p: &Path| json!({"id": "m", "name": "m", "src": p, "type": "video", "duration": 5, "still": true});
    let log = |p: &Path| with(media(p), json!({"inputColor": {"space": "sony-slog3-cine"}}));
    let nest = |p: &Path, more: Value| {
        let inner = sequence(json!([media(p)]), json!([clip(json!({}))]));
        let m = json!({"id": "n", "name": "n", "src": "", "type": "video", "duration": 0.2, "nestedProject": inner});
        project(&sequence(json!([m]), json!([with(clip(more), json!({"mediaId": "n"}))])))
    };
    type Make<'a> = &'a dyn Fn(&[PathBuf; 3], Value) -> Project;
    let of = |m: Value, more| project(&sequence(json!([m]), json!([clip(more)])));
    let kinds: [(&str, Make<'_>); 5] = [
        ("a clip", &|p, more| single(&p[0], more)),
        ("a still", &|p, more| of(still(&p[1]), more)),
        ("a nest", &|p, more| nest(&p[0], more)),
        ("a log clip", &|p, more| of(log(&p[0]), more)),
        ("an HLG clip", &|p, more| single(&p[2], more)),
    ];
    let mut e = Engine::new(&gpu, EngineOptions::default());
    for hdr in [false, true] {
        let master = splice_engine::colour::Program { signal: splice_render::SignalCurve::Pq };
        e.set_program(hdr.then_some(master)).unwrap();
        for (name, make) in kinds {
            let mut at = |p: &Project| drawn(&mut e, &gpu, p, 2, Strictness::Export);
            let truth = at(&make(&c, json!({})));
            let before = off(&at(&make(&n, json!({}))), &truth);
            let after = off(&at(&make(&n, on(json!({})))), &truth);
            assert!(before > 0.3 && after < 0.62 * before, "{name}, HDR {hdr}: {before:.2} then {after:.2}");
        }
    }
}

/// The key, the grade and the sharpening get the clean picture.
#[test]
fn what_comes_after_works_on_the_clean_picture() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("denoise-first");
    // A green wall with noise, over nothing.
    let green = |x: usize, y: usize, k: usize| [0.08, 0.35 + 0.05 * ((x + y) as f32 / 400.0), 0.1][k];
    let light = [0, 1, 2].map(|k| Plane::new(W, H, |x, y| green(x, y, k)));
    let frames: Vec<Frame> = (0..5).map(|i| developed(&shot(&light, &HIGH, 70 + i), Curve::Rec709)).collect();
    let path = dir.join("green.mkv");
    write(&path, &frames);
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let mut at = |more: Value| drawn(&mut e, &gpu, &single(&path, more), 2, Strictness::Export);
    // Noise: how far a pixel is from the mean of the picture.
    let noise = |p: Pic| {
        let mean = p.iter().map(|v| f64::from(v[1])).sum::<f64>() / p.len() as f64;
        (p.iter().map(|v| (f64::from(v[1]) - mean).powi(2)).sum::<f64>() / p.len() as f64).sqrt()
    };
    let key = json!({"effects": {"key": {"color": "#4fa656", "similarity": 9, "smoothness": 6, "spill": 0}}});
    let sharpen = json!({"finish": {"sharpen": {"amount": 150, "radius": 1, "threshold": 0}}});
    let grade = json!({"color": {"contrast": 60, "saturation": 40}});
    for (name, fx) in [("the key", key), ("the sharpening", sharpen), ("the grade", grade)] {
        let [before, after] = [noise(at(fx.clone())), noise(at(with(fx, on(json!({})))))];
        assert!(before > 0.02 && after < 0.5 * before, "{name}: {before:.4} then {after:.4}");
    }
}

/// What is taken out is looked at on grey, without the clip's looks, and only on the monitor.
#[test]
fn what_is_taken_out_is_shown_on_the_monitor_alone() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("denoise-view");
    let (path, ..) = shots(&dir);
    let grade = json!({"color": {"exposure": 1.5, "tint": 80}, "finish": {"sharpen": {"amount": 200, "radius": 1, "threshold": 0}}});
    let p = single(&path, with(on(json!({})), grade));
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let usual = paused(&mut e, &gpu, &p, 3);
    e.set_noise_view(Some(ClipId::from("c")));
    let seen = paused(&mut e, &gpu, &p, 3);
    let mean = |k: usize| seen.iter().map(|v| f64::from(v[k])).sum::<f64>() / seen.len() as f64;
    let spread = off(&seen, &vec![[0.5; 4]; seen.len()]);
    assert!((0..3).all(|k| (mean(k) - 0.5).abs() < 0.02) && (4.0..30.0).contains(&spread), "{spread}");
    assert!(drawn(&mut e, &gpu, &p, 3, Strictness::Export) == usual, "an export has the picture");
    // A key, a mask and a grade cut nothing out of it.
    let holes = json!({"effects": {"key": {"color": "#4fa656", "similarity": 30, "smoothness": 6, "spill": 0},
        "masks": [{"shape": "rectangle", "x": 50, "y": 50, "width": 20, "height": 20}]}});
    let cut = single(&path, with(on(json!({})), holes));
    assert!(paused(&mut e, &gpu, &cut, 3) == seen, "the same view, whatever the clip's looks are");
    e.set_noise_view(None);
    assert!(paused(&mut e, &gpu, &p, 3) == usual);
}

/// A proxy has less noise than the file that was measured, and loses less.
#[test]
fn a_smaller_picture_is_cleaned_less() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("denoise-proxy");
    let (path, ..) = shots(&dir);
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let mut of = on(json!({"frames": 0}));
    let mut taken = |width: usize| {
        of["denoise"]["noise"]["width"] = json!(width);
        off(
            &exported(&mut e, &gpu, &single(&path, of.clone()), 3),
            &exported(&mut e, &gpu, &single(&path, json!({})), 3),
        )
    };
    let [own, half] = [taken(W), taken(2 * W)];
    assert!(half < 0.8 * own && half > 0.0, "{own} {half}");
}

/// A monitor that asks for halved pictures gets them cleaned, frames before and after too.
#[test]
fn a_monitor_at_a_reduced_resolution_shows_it_too() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("denoise-reduced");
    let (w, h) = (960, 544);
    let (clean, noisy) = film(Scene::Still, &HIGH, w, h, 5, 13);
    let [c, n] = [("clean.mkv", &clean), ("noisy.mkv", &noisy)].map(|(name, f)| {
        write(&dir.join(name), f);
        dir.join(name)
    });
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let mut at = |path: &Path, more: Value, halvings: u8| {
        let mut s = sequence(json!([media(path)]), json!([clip(more)]));
        (s["width"], s["height"]) = (json!(w / 2), json!(h / 2));
        e.set_reduce(halvings);
        paused(&mut e, &gpu, &project(&s), 2)
    };
    let truth = at(&c, json!({}), 1);
    let mut left = |more: Value| off(&at(&n, more, 1), &truth);
    let [before, alone, both] = [json!({}), on(json!({"frames": 0})), on(json!({"frames": 1}))].map(&mut left);
    assert!(alone < 0.75 * before && both < 0.95 * alone, "{before} {alone} {both}");
}

/// The clips an export draws whose noise is still to be measured: with what a transition shows of one, and
/// those of a nested sequence.
#[test]
fn what_is_not_measured_is_known_of_what_is_drawn() {
    let own = json!({"noise": {"luma": 1.0, "lumaGrain": 45.0, "color": 1.0, "colorGrain": 40.0, "levels": [1.0, 1.0, 1.0, 1.0, 1.0]}});
    let of = |id: &str, media: &str, track: u32, start: u32, more: Value| {
        let mut c = json!({"id": id, "mediaId": media, "type": "video", "track": track, "start": start, "duration": 1, "in": 1, "denoise": {}});
        c.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        c
    };
    let file = |id: &str| json!({"id": id, "name": id, "src": "f.mov", "type": "video", "duration": 9});
    let mut nest = file("nest");
    nest["nestedProject"] = json!({"name": "n", "width": 64, "height": 36, "fps": 24, "media": [file("m")], "clips": [of("inner", "m", 1, 0, json!({})), of("done", "m", 1, 1, json!({"denoise": own}))]});
    let clips = json!([
        of("before", "m", 1, 0, json!({})),
        of("mixed", "m", 1, 1, json!({"transition": "dissolve", "transitionDuration": 0.5})),
        of("off", "m", 1, 2, json!({"enabled": false})),
        of("none", "m", 1, 3, json!({"denoise": {"enabled": false}})),
        of("holds", "nest", 1, 4, json!({"denoise": {"luma": 0, "color": 0}})),
        of("again", "nest", 1, 5, json!({"denoise": null})),
        of("bypassed", "m", 1, 6, json!({"effects": {"bypass": true}})),
        of("hidden", "m", 2, 0, json!({})),
    ]);
    let mut s = sequence(json!([file("m"), nest]), clips);
    s["trackState"] = json!({"video:2": {"hidden": true}});
    let p = project(&s);
    let rate = p.frame_rate;
    let at = |from: f64, to: f64| {
        let [a, b] = [from, to].map(|t| rate.frame_round(Time::from_secs_f64(t).unwrap()));
        let mut out: Vec<String> = denoise::unmeasured(&p, a, b).iter().map(|(_, c)| c.id.to_string()).collect();
        out.sort();
        out.join(" ")
    };
    assert_eq!(at(0.0, 9.0), "before inner mixed");
    assert_eq!(at(1.0, 1.25), "before mixed", "the dissolve shows the one before");
    assert_eq!([at(1.75, 2.0), at(2.0, 4.0), at(5.0, 6.0)], ["mixed", "", "inner"]);
}

/// Each clip's noise is measured from its own part of the file.
#[test]
fn the_noise_of_a_file_is_measured() {
    let dir = tm::scratch("denoise-measure");
    let go = AtomicBool::new(false);
    let mut frames = film(Scene::Ball, &LOW, W, H, 12, 5).1;
    frames.extend(film(Scene::Ball, &HIGH, W, H, 12, 6).1);
    let path = dir.join("two.mkv");
    write(&path, &frames);
    let t = |s: f64| Time::from_secs_f64(s).unwrap();
    let at = |from: f64, to: f64| denoise::measure(&path, (t(from), t(to)), &go).unwrap().unwrap();
    let [low, high] = [at(0.0, 0.4), at(0.52, 0.94)];
    assert!((0.3..1.4).contains(&low.luma) && (2.0..4.5).contains(&high.luma), "{low:?} {high:?}");
    assert_eq!(low.width, Some(W as f64));
    // What it says is a value of the project.
    let p = single(&path, json!({"denoise": {"noise": serde_json::to_value(&high).unwrap()}}));
    splice_model::ValidProject::check(p).unwrap();
    assert!(at(5.0, 9.0).luma > 2.0, "past its end: its last frame");
    go.store(true, std::sync::atomic::Ordering::Relaxed);
    assert!(matches!(denoise::measure(&path, (t(0.0), t(1.0)), &go), Err(EngineError::Cancelled)));
    let none = denoise::measure(&dir.join("none.mkv"), (t(0.0), t(1.0)), &AtomicBool::new(false));
    assert!(matches!(none, Err(EngineError::Media(..))));
}
