//! The shaders of the noise reduction, made before a frame needs them: neither playing nor stopping
//! waits, and a frame that would have to is not a frame and is kept nowhere.

mod common;
#[path = "../../splice-render/tests/films/mod.rs"]
mod films;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use films::*;
use serde_json::{Value, json};
use splice_engine::{Engine, EngineError, EngineOptions, PlaybackSession, SequenceId, Shape, Time, Walk};
use splice_media::{HwPreference, VideoDecoder, VideoOptions};
use splice_model::{ClipId, ValidProject};
use splice_render::{Compositor, Gpu, wgpu};
use splice_testmedia as tm;

const W: usize = 256;
const H: usize = 144;
const SIZE: (u32, u32) = (W as u32, H as u32);
/// Frames of a film, and of a clip.
const LONG: i64 = 8;

/// A noisy film of a kind, tagged.
fn noisy(dir: &Path, name: &str, format: &str) -> PathBuf {
    let path = dir.join(name);
    let frames = film(Scene::Ball, &HIGH, W, H, LONG as usize, 3).1;
    let tags = ["-colorspace", "bt709", "-color_primaries", "bt709", "-color_trc", "bt709", "-color_range", "tv"];
    record(&path, &frames, 10, &[&["-c:v", "ffv1", "-g", "1", "-pix_fmt", format][..], &tags].concat());
    path
}

fn with(mut a: Value, b: Value) -> Value {
    a.as_object_mut().unwrap().extend(b.as_object().unwrap().clone());
    a
}

fn project(value: &Value) -> ValidProject {
    ValidProject::check(splice_model::migrate::open_any(&value.to_string()).expect("project opens").project)
        .expect("valid")
}

/// A clip in the `n`-th place.
fn clip(id: &str, media: &str, n: i64, more: Value) -> Value {
    let long = LONG as f64 / 25.0;
    let start = n as f64 * long;
    with(
        json!({"id": id, "mediaId": media, "type": "video", "track": 1, "start": start, "duration": long, "in": 0}),
        more,
    )
}

fn sequence(media: Vec<Value>, clips: Vec<Value>) -> Value {
    json!({"name": "s", "width": W, "height": H, "fps": 25, "media": media, "clips": clips})
}

fn file(id: &str, path: &Path) -> Value {
    json!({"id": id, "name": id, "src": path, "type": "video", "duration": LONG as f64 / 25.0})
}

fn on(frames: u32) -> Value {
    let noise =
        json!({"luma": 3.0, "lumaGrain": 45, "color": 2.3, "colorGrain": 40, "levels": [1.3, 1.1, 0.9, 0.9, 0.8]});
    json!({"denoise": {"noise": noise, "frames": frames}})
}

fn graded() -> Value {
    json!({"color": {"brightness": 110, "saturation": 80}})
}

fn corrected() -> Value {
    let window = json!({"shape": "ellipse", "x": 50, "y": 50, "width": 40, "height": 50, "feather": 4});
    json!({"color": {"secondaries": [{"id": 1, "window": window, "correction": {"exposure": 0.5, "mosaic": 10}}]}})
}

/// Clips with and without a grade, corrections and a finish, a still, and nested ones, of which some
/// are cleaned over time, some within the frame and some not at all.
fn everything(dir: &Path) -> (ValidProject, Vec<PathBuf>) {
    let files = vec![noisy(dir, "ten.mkv", "yuv420p10le"), noisy(dir, "full.mkv", "gbrp"), dir.join("still.png")];
    tm::ffmpeg(&["-i", files[1].to_str().unwrap(), "-frames:v", "1", files[2].to_str().unwrap()]);
    let media = || {
        let mut all = vec![file("a", &files[0]), file("b", &files[1]), file("c", &files[2])];
        all[2]["still"] = json!(true);
        all
    };
    let nest = |id: &str, clips: Vec<Value>| {
        json!({"id": id, "name": id, "src": "", "type": "video", "duration": LONG as f64 / 25.0,
            "nestedProject": sequence(media(), clips)})
    };
    let mut all = media();
    all.push(nest("in", vec![clip("i", "b", 0, with(on(1), graded()))]));
    all.push(nest("out", vec![clip("i", "a", 0, json!({}))]));
    let blurred = json!({"finish": {"blur": {"amount": 5}}, "effects": {"blend": "screen"}});
    let mixed = json!({"transition": "dissolve", "transitionDuration": 0.08});
    let clips = vec![
        clip("k0", "a", 0, on(2)),
        clip("k1", "a", 1, with(with(on(1), graded()), mixed)),
        clip("k2", "b", 2, with(on(0), corrected())),
        clip("k3", "a", 3, with(on(2), blurred)),
        clip("k4", "c", 4, on(2)),
        clip("k5", "in", 5, json!({})),
        clip("k6", "out", 6, with(on(1), json!({"opacity": 50}))),
        clip("k7", "b", 7, json!({})),
    ];
    (project(&sequence(all, clips)), files)
}

fn shape(path: &Path) -> Shape {
    splice_media::init();
    let options = VideoOptions { hw: HwPreference::Software, ..Default::default() };
    Shape::of(&VideoDecoder::open(path, &options).unwrap().seek_frame(0).unwrap())
}

fn wait(gpu: &Gpu) {
    let started = Instant::now();
    while gpu.pipelines().1 > 0 {
        assert!(started.elapsed() < Duration::from_secs(120), "pipelines are not made");
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn monitor(gpu: &Gpu, files: &[PathBuf], live: u64) -> Engine {
    let mut e = Engine::new(gpu, EngineOptions::default());
    e.set_waits(false);
    e.set_live_denoise(live);
    files.iter().for_each(|f| e.know(f, shape(f)));
    e
}

fn target(gpu: &Gpu) -> wgpu::Texture {
    Compositor::target(gpu, SIZE.0, SIZE.1).unwrap()
}

fn pixels(gpu: &Gpu, t: &wgpu::Texture) -> Vec<u32> {
    splice_render::read_texture(gpu, t).unwrap().2.iter().map(|v| v.to_bits()).collect()
}

/// How a frame is asked for.
#[derive(Clone, Copy, Debug, PartialEq)]
enum How {
    Paused,
    Playing,
}

fn ask(
    e: &mut Engine,
    gpu: &Gpu,
    p: &ValidProject,
    frame: i64,
    how: How,
    into: &wgpu::Texture,
) -> Result<(), EngineError> {
    let (main, at) = (SequenceId::Main, p.frame_rate.frames(frame));
    let report = match how {
        How::Paused => e.render(gpu, p, &main, at, into),
        How::Playing => PlaybackSession::new(main, 1.0).render(e, gpu, p, at, into),
    }?;
    assert!(report.notices.is_empty(), "frame {frame}, {how:?}: {:?}", report.notices);
    Ok(())
}

/// Goes through all of a project, with the playhead at a frame, and has made what it takes.
fn go_through(e: &mut Engine, gpu: &Gpu, p: &ValidProject, here: i64, views: &[((u32, u32), u8)]) -> usize {
    let mut walk = Walk::default();
    for view in views {
        walk.follow(p, p.frame_rate.frames(here), *view);
        while walk.step(e, gpu) {}
    }
    wait(gpu);
    gpu.pipelines().0
}

/// One GPU for these tests, whose compiler is made slow and quick: one after the other.
fn alone() -> std::sync::MutexGuard<'static, ()> {
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    ONE.lock().unwrap_or_else(|e| e.into_inner())
}

#[test]
fn neither_playing_nor_stopping_waits_after_the_project_was_gone_through() {
    let _one = alone();
    let Some(gpu) = common::gpu() else { return };
    let (p, files) = everything(&tm::scratch("denoise-ahead"));
    const HALF: ((u32, u32), u8) = ((W as u32 / 2, H as u32 / 2), 1);
    let small = Compositor::target(&gpu, HALF.0.0, HALF.0.1).unwrap();
    let whole = target(&gpu);
    // While it plays: nothing is cleaned; what is not larger than half; and all of it.
    for live in [0, (W * H) as u64 - 1, (W * H) as u64] {
        gpu.slow_pipelines(Duration::ZERO);
        let mut e = monitor(&gpu, &files, live);
        // (From a clip without any: what is made in case it is switched on is less.)
        let made = go_through(&mut e, &gpu, &p, 7 * LONG + 4, &[(SIZE, 0), HALF]);
        for (reduce, into) in [(0, &whole), (1, &small)] {
            e.set_reduce(reduce);
            // (Its first frames and those at a cut have fewer neighbours.)
            for frame in (0..8 * LONG).filter(|f| [0, 1, 4, 7].contains(&(f % LONG))) {
                let clip = ClipId::from(format!("k{}", frame / LONG));
                for (how, view) in [How::Playing, How::Paused].into_iter().flat_map(|h| [(h, None), (h, Some(&clip))]) {
                    e.set_noise_view(view.cloned());
                    let drawn = ask(&mut e, &gpu, &p, frame, how, into);
                    let what = format!("frame {frame}, {how:?}, up to {live}, halved {reduce}, the noise of {view:?}");
                    assert!(!matches!(drawn, Err(EngineError::Preparing)), "{what} waits");
                    drawn.unwrap_or_else(|e| panic!("{what}: {e}"));
                }
            }
        }
        assert_eq!(gpu.pipelines(), (made, 0), "drawing made more, up to {live}");
    }
}

/// Switched on for the clip at the playhead, it is there at once, and then with more neighbours.
#[test]
fn switching_it_on_at_the_playhead_waits_for_nothing() {
    let _one = alone();
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("denoise-likely");
    let files = vec![noisy(&dir, "ten.mkv", "yuv422p10le")];
    let into = target(&gpu);
    for (look, more) in [("plain", json!({})), ("graded", graded()), ("corrected", corrected())] {
        let of = |more: Value| project(&sequence(vec![file("a", &files[0])], vec![clip("k", "a", 0, more)]));
        gpu.slow_pipelines(Duration::ZERO);
        let mut e = monitor(&gpu, &files, (W * H) as u64);
        for (now, then) in [(more.clone(), vec![0, 1]), (with(more.clone(), on(0)), vec![1, 2])] {
            let made = go_through(&mut e, &gpu, &of(now), 0, &[(SIZE, 0)]);
            for frames in then {
                let p = of(with(more.clone(), on(frames)));
                for (how, frame) in [(How::Paused, 0), (How::Paused, 4), (How::Playing, 4)] {
                    for view in [None, Some(ClipId::from("k"))] {
                        e.set_noise_view(view);
                        ask(&mut e, &gpu, &p, frame, how, &into)
                            .unwrap_or_else(|e| panic!("{look}, {frames} each side, {how:?} at {frame}: {e}"));
                    }
                }
            }
            assert_eq!(gpu.pipelines(), (made, 0), "{look}: drawing made more");
        }
    }
}

/// While it plays nobody switches it on: only what is drawn is made.
#[test]
fn nothing_is_made_for_what_nobody_does_while_playing() {
    let _one = alone();
    let Some(gpu) = common::gpu() else { return };
    let files = vec![noisy(&tm::scratch("denoise-unlikely"), "ten.mkv", "yuv420p10le")];
    let p = project(&sequence(vec![file("a", &files[0])], vec![clip("k", "a", 0, json!({}))]));
    let mut made = [0, 0];
    for playing in [false, true] {
        gpu.slow_pipelines(Duration::ZERO);
        let mut e = monitor(&gpu, &files, (W * H) as u64);
        let mut walk = Walk::default();
        walk.follow(&p, Time::ZERO, (SIZE, 0));
        if playing {
            walk.play(&mut e, &gpu, Time::ZERO, 1.0);
        }
        while walk.step(&mut e, &gpu) {}
        wait(&gpu);
        made[usize::from(playing)] = gpu.pipelines().0;
    }
    assert!(made[0] > made[1] + 30, "{made:?}");
    println!("a clip at rest and playing: {made:?}");
}

/// With a slow compiler and nothing made ahead: whatever is asked for is refused at once until it
/// can be drawn, is the exact picture then, and nothing unfinished is found again: not in what is
/// cleaned, not in a nested sequence, not beside another frame.
#[test]
fn a_frame_that_is_not_cleaned_yet_is_not_shown_or_kept() {
    let _one = alone();
    let Some(gpu) = common::gpu() else { return };
    let (p, _) = everything(&tm::scratch("denoise-late"));
    let slow = Duration::from_millis(50);
    let into = target(&gpu);
    // The clip over time, the nested one that is cleaned inside, and the one that is as a whole.
    for (frame, what) in [(3, "a clip"), (5 * LONG + 3, "inside"), (6 * LONG + 3, "a nest")] {
        // Playing, then stopped, then the view: each needs more than the one before it.
        for first in [How::Playing, How::Paused] {
            gpu.slow_pipelines(slow);
            let mut e = monitor(&gpu, &[], (W * H) as u64);
            let mut all = 0;
            let clip = ClipId::from(format!("k{}", frame / LONG));
            for (how, view) in [(first, None), (How::Paused, None), (How::Paused, Some(clip))] {
                let mut refused = 0;
                e.set_noise_view(view.clone());
                let started = Instant::now();
                loop {
                    let asked = Instant::now();
                    let drawn = ask(&mut e, &gpu, &p, frame, how, &into);
                    match drawn {
                        Ok(()) => break,
                        Err(EngineError::Preparing) => refused += 1,
                        Err(e) => panic!("{what}: {e}"),
                    }
                    assert!(gpu.pipelines().1 > 0 || e.can_go_on(&gpu), "{what}: it waits for nothing");
                    assert!(asked.elapsed() < Duration::from_secs(2), "{what}: it waited {:?}", asked.elapsed());
                    assert!(started.elapsed() < Duration::from_secs(60), "{what}: it never comes");
                    while !e.can_go_on(&gpu) {
                        std::thread::sleep(Duration::from_millis(2));
                    }
                }
                // (Whatever it lacks is asked for at once: the drawing of what is cleaned as well.)
                assert!(refused < 2, "{what}, {how:?}, {view:?}: refused {refused} times");
                all += refused;
                let mut exact = Engine::new(&gpu, EngineOptions::default());
                exact.set_live_denoise((W * H) as u64);
                exact.set_noise_view(view.clone());
                let whole = target(&gpu);
                ask(&mut exact, &gpu, &p, frame, how, &whole).expect("one that waits draws at once");
                assert!(pixels(&gpu, &into) == pixels(&gpu, &whole), "{what}, {how:?}, {view:?}: another picture");
                // The frames after it, whose neighbour this one is, are what they are.
                if view.is_none() {
                    ask(&mut e, &gpu, &p, frame + 1, how, &into).expect("nothing is missing any more");
                    ask(&mut exact, &gpu, &p, frame + 1, how, &whole).unwrap();
                    assert!(pixels(&gpu, &into) == pixels(&gpu, &whole), "{what}, {how:?}: another next picture");
                }
            }
            assert!(all > 0, "{what}: nothing was missing");
        }
    }
    gpu.slow_pipelines(Duration::ZERO);
}

/// A shader that the compiler refuses: the monitor says so and shows the picture as it is, keeps no
/// nested sequence with it, and cleans it as soon as it can; an export is an error, not that picture.
#[test]
fn what_could_not_be_cleaned_is_tried_again() {
    let _one = alone();
    let Some(gpu) = common::gpu() else { return };
    let (p, files) = everything(&tm::scratch("denoise-refused"));
    let (into, whole) = (target(&gpu), target(&gpu));
    for (frame, clip) in [(3, "k0"), (5 * LONG + 3, "k5")] {
        let at = p.frame_rate.frames(frame);
        let mut exact = Engine::new(&gpu, EngineOptions::default());
        gpu.slow_pipelines(Duration::ZERO);
        gpu.refuse_pipelines(1);
        let export = splice_engine::Strictness::Export;
        let refused = exact.render_frame(&gpu, &p, frame, SIZE.0, SIZE.1, export);
        assert!(refused.is_err_and(|e| e.to_string().contains("refused")), "{clip}: an export says nothing");
        exact.render(&gpu, &p, &SequenceId::Main, at, &whole).unwrap();
        assert!(exact.take_refused() && !exact.take_refused(), "{clip}: it is not told, or told twice");
        // (Refused in the cleaning and in the drawing: told once all the same.)
        gpu.slow_pipelines(Duration::ZERO);
        gpu.refuse_pipelines(u64::MAX);
        let mut none = Engine::new(&gpu, EngineOptions::default());
        assert!(none.render(&gpu, &p, &SequenceId::Main, at, &into).is_err(), "{clip}: drawn with nothing");
        gpu.refuse_pipelines(0);
        assert!(none.take_refused() && !none.take_refused(), "{clip}: it is not told, or told twice");
        // (The first that is asked for is one of the noise reduction's.)
        gpu.slow_pipelines(Duration::ZERO);
        gpu.refuse_pipelines(1);
        let mut e = monitor(&gpu, &files, 0);
        let mut draws = || loop {
            match e.render(&gpu, &p, &SequenceId::Main, at, &into) {
                Ok(r) => return r.notices,
                Err(EngineError::Preparing) => wait(&gpu),
                Err(why) => panic!("{why}"),
            }
        };
        let since = Instant::now();
        for _ in 0..2 {
            let said = draws();
            assert!(said.iter().any(|n| n.to_string().contains("noise could not be reduced")), "{clip}: {said:?}");
            assert!(pixels(&gpu, &into) != pixels(&gpu, &whole));
        }
        assert!(since.elapsed() < Duration::from_secs(3), "too late to tell");
        std::thread::sleep(Duration::from_millis(3100));
        assert_eq!(draws(), [], "{clip}: it is not tried again");
        assert!(pixels(&gpu, &into) == pixels(&gpu, &whole), "{clip}: another picture");
        // And a nested sequence is kept again.
        let before = e.nest_cache_stats();
        e.render(&gpu, &p, &SequenceId::Main, at, &into).unwrap();
        let (hits, misses) = e.nest_cache_stats();
        assert_eq!((hits - before.0, misses - before.1), (u64::from(clip == "k5"), 0), "{clip}");
    }
}
