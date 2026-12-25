//! Pipelines made before the playhead needs them: a project that was gone through draws every
//! frame without waiting for one, and a frame that would have to wait is not a frame.

mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use splice_engine::{Engine, EngineError, EngineOptions, SequenceId, Shape, Walk};
use splice_media::{HwPreference, VideoDecoder, VideoOptions};
use splice_model::{Time, ValidProject};
use splice_render::{Compositor, Gpu, wgpu};
use splice_testmedia as tm;

const SIZE: (u32, u32) = (160, 90);

fn project(value: Value) -> ValidProject {
    ValidProject::check(splice_model::migrate::open_any(&value.to_string()).expect("project opens").project)
        .expect("valid")
}

fn bars(dir: &Path, name: &str, format: &str, tags: &str) -> PathBuf {
    let path = dir.join(name);
    let graph = format!("testsrc2=s=960x540:r=24:d=2,format={format}{tags}");
    tm::ffmpeg(&["-f", "lavfi", "-i", &graph, "-c:v", "ffv1", path.to_str().unwrap()]);
    path
}

fn clip(id: &str, media: &str, track: u32, start: f64, more: Value) -> Value {
    let mut c =
        json!({"id": id, "mediaId": media, "type": "video", "track": track, "start": start, "duration": 1, "in": 0});
    c.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
    c
}

fn corrected(by: Value) -> Value {
    json!({"id": 1, "window": {"shape": "ellipse", "x": 50, "y": 50, "width": 40, "height": 50, "feather": 4}, "correction": by})
}

/// One of everything: files of two kinds, a grade, one that moves, corrections, a hidden part, a
/// key, masks, a blend mode, a finish, transitions, titles, adjustments and a nested sequence.
fn everything(dir: &Path) -> (ValidProject, Vec<PathBuf>) {
    let sdr = bars(dir, "sdr.mkv", "yuv422p10le", ",setparams=colorspace=bt709:color_primaries=bt709:color_trc=bt709");
    let hdr = bars(
        dir,
        "hdr.mkv",
        "yuv420p10le",
        ",setparams=colorspace=bt2020nc:color_primaries=bt2020:color_trc=arib-std-b67",
    );
    let file = |id: &str, p: &Path| json!({"id": id, "name": id, "src": p, "type": "video", "duration": 2});
    let still =
        |id: &str| json!({"id": id, "name": id, "src": "", "type": "video", "duration": 10, "adjustment": true});
    let grade = json!({"brightness": 120, "saturation": 80});
    let secondaries = json!({"brightness": 120, "secondaries": [corrected(json!({"exposure": 0.5}))]});
    let mask = json!([{"shape": "ellipse", "x": 50, "y": 50, "width": 50, "height": 50}]);
    let inside = json!({"name": "n", "width": 960, "height": 540, "fps": 24, "media": [file("s", &sdr)],
        "clips": [clip("i", "s", 1, 0.0, json!({"color": secondaries, "effects": {"blend": "screen"}}))]});
    let title = |id: &str, start: f64, more: Value| {
        let mut t = clip(id, "", 3, start, more);
        t["type"] = json!("title");
        t["mediaId"] = Value::Null;
        t["title"] = json!("Words");
        t
    };
    let p = project(json!({
        "name": "all", "width": 320, "height": 180, "fps": 24,
        "media": [file("s", &sdr), file("h", &hdr), still("adj"),
                  {"id": "n", "name": "n", "src": "", "type": "video", "duration": 1, "nestedProject": inside}],
        "clips": [
            clip("a", "s", 1, 0.0, json!({})),
            clip("b", "s", 1, 1.0, json!({"color": grade, "transition": "dissolve", "transitionDuration": 0.5})),
            clip("c", "s", 1, 2.0, json!({"color": {"brightness": 110},
                "keyframes": {"exposure": [{"time": 0.2, "value": -1}, {"time": 0.8, "value": 1}]}})),
            clip("d", "h", 1, 3.0, json!({"color": secondaries})),
            clip("e", "h", 1, 4.0, json!({"color": {"secondaries": [corrected(json!({"mosaic": 10, "blur": 4}))]}})),
            clip("f", "s", 1, 5.0, json!({"effects": {"masks": mask}, "finish": {"blur": {"amount": 5},
                "sharpen": {"amount": 100, "radius": 1, "threshold": 0}, "grain": {"amount": 30, "size": 1, "color": true}}})),
            clip("g", "n", 1, 6.0, json!({})),
            clip("m", "h", 2, 6.0, json!({"effects": {"blend": "screen"}, "scale": 40})),
            clip("j", "adj", 2, 1.0, json!({"color": grade})),
            clip("k", "adj", 2, 2.0, json!({"color": secondaries, "effects": {"masks": mask}})),
            clip("l", "adj", 2, 3.0, json!({"color": {"secondaries": [corrected(json!({"blur": 5}))]}})),
            title("t", 0.0, json!({})),
            title("u", 5.0, json!({"finish": {"blur": {"amount": 2}}})),
        ]
    }));
    (p, vec![sdr, hdr])
}

fn shape(path: &Path) -> Shape {
    splice_media::init();
    let options = VideoOptions { hw: HwPreference::Software, ..Default::default() };
    Shape::of(&VideoDecoder::open(path, &options).unwrap().seek_frame(0).unwrap())
}

fn wait(gpu: &Gpu) {
    let started = Instant::now();
    while gpu.pipelines().1 > 0 {
        assert!(started.elapsed() < Duration::from_secs(240), "pipelines are not made");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn target(gpu: &Gpu) -> wgpu::Texture {
    Compositor::target(gpu, SIZE.0, SIZE.1).unwrap()
}

fn pixels(gpu: &Gpu, t: &wgpu::Texture) -> Vec<u32> {
    splice_render::read_texture(gpu, t).unwrap().2.iter().map(|v| v.to_bits()).collect()
}

#[test]
fn a_project_that_was_gone_through_draws_every_frame_at_once() {
    let Some(gpu) = common::gpu() else { return };
    let (p, files) = everything(&tm::scratch("ahead-all"));
    let mut e = Engine::new(&gpu, EngineOptions::default());
    e.set_waits(false);
    let mut walk = Walk::default();
    walk.follow(&p, Time::ZERO, (SIZE, 0));
    // Nothing is known of the files yet: what it can do without them it does.
    while walk.step(&mut e, &gpu) {}
    files.iter().for_each(|f| e.know(f, shape(f)));
    while walk.step(&mut e, &gpu) {}
    wait(&gpu);
    let made = gpu.pipelines().0;
    let into = target(&gpu);
    for frame in 0..7 * 24 {
        let at = p.frame_rate.frames(frame);
        let drawn = e.render(&gpu, &p, &SequenceId::Main, at, &into);
        assert!(!matches!(drawn, Err(EngineError::Preparing)), "frame {frame} waits");
        let notices = drawn.expect("draws").notices;
        assert!(notices.is_empty(), "frame {frame}: {notices:?}");
    }
    assert_eq!(gpu.pipelines().0, made, "drawing made more");

    // A monitor that plays at half of that is another matter, once; back at rest nothing is.
    const HALF: ((u32, u32), u8) = ((480, 270), 1);
    let small = Compositor::target(&gpu, HALF.0.0, HALF.0.1).unwrap();
    let mut at = 0;
    for view in [HALF, (SIZE, 0), HALF] {
        walk.follow(&p, Time::ZERO, view);
        let mut steps = 0;
        while walk.step(&mut e, &gpu) {
            steps += 1;
        }
        assert_eq!(steps > 1, at == 0, "{steps} frames looked at for {view:?}");
        at += 1;
    }
    wait(&gpu);
    let made = gpu.pipelines().0;
    e.set_reduce(1);
    for frame in 0..7 * 24 {
        let drawn = e.render(&gpu, &p, &SequenceId::Main, p.frame_rate.frames(frame), &small);
        assert!(!matches!(drawn, Err(EngineError::Preparing)), "frame {frame} waits at half");
        drawn.expect("draws");
    }
    e.set_reduce(0);
    assert_eq!(gpu.pipelines().0, made, "drawing at half made more");

    // An edit has its own clip looked at again, and no other.
    let mut next = (*p).clone();
    let i = next.clips.iter().position(|c| c.id.as_str() == "a").unwrap();
    next.clips.make_mut(i).color = p.clips.iter().find(|c| c.id.as_str() == "d").unwrap().color.clone();
    walk.follow(&ValidProject::check(next).unwrap(), Time::ZERO, (SIZE, 0));
    let mut steps = 0;
    while walk.step(&mut e, &gpu) {
        steps += 1;
    }
    assert!((2..=4).contains(&steps), "{steps} frames");
}

/// A frame that lacks a pipeline is an error, a nested sequence drawn without one is not kept, and
/// the frame is exact once it can be drawn. An engine that waits is exact at once.
#[test]
fn a_frame_without_a_pipeline_is_not_shown_or_kept() {
    let Some(gpu) = common::gpu() else { return };
    let (p, _) = everything(&tm::scratch("ahead-late"));
    gpu.slow_pipelines(Duration::from_millis(400));
    let mut e = Engine::new(&gpu, EngineOptions::default());
    e.set_waits(false);
    // (The nested sequence, and a face that is hidden.)
    for seconds in [6.5, 4.5] {
        let at = Time::from_secs_f64(seconds).unwrap();
        let into = target(&gpu);
        let mut refused = 0;
        let started = Instant::now();
        loop {
            match e.render(&gpu, &p, &SequenceId::Main, at, &into) {
                Ok(_) => break,
                Err(EngineError::Preparing) => refused += 1,
                Err(e) => panic!("{e}"),
            }
            assert!(started.elapsed() < Duration::from_secs(60));
            while !e.can_go_on(&gpu) {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        assert!(refused > 0, "at {seconds} s nothing was missing");
        let mut exact = Engine::new(&gpu, EngineOptions::default());
        let whole = target(&gpu);
        exact.render(&gpu, &p, &SequenceId::Main, at, &whole).expect("draws at once");
        assert!(pixels(&gpu, &into) == pixels(&gpu, &whole), "at {seconds} s another picture");
    }
}

/// A proxy plays from the first picture on although only its original was read.
#[test]
fn a_proxy_nobody_has_read_is_drawn_at_once() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("ahead-proxy");
    let (p, files) = everything(&dir);
    let proxies: Vec<PathBuf> = (0..files.len()).map(|i| dir.join(format!("proxy-{i}.mov"))).collect();
    for (file, proxy) in files.iter().zip(&proxies) {
        assert!(splice_media::proxy::make(file, proxy, 1, 2, &mut |_, _| true).expect("a proxy is made"));
    }
    let original: splice_engine::MediaResolver = Arc::new(|m| (!m.src.is_empty()).then(|| PathBuf::from(&m.src)));
    let seen: splice_engine::MediaResolver = {
        let (files, original) = (files.clone(), original.clone());
        Arc::new(move |m| {
            let path = original(m)?;
            files.iter().position(|f| *f == path).map(|i| proxies[i].clone())
        })
    };
    let options = EngineOptions { resolver: Some(seen), originals: Some(original), ..Default::default() };
    let mut e = Engine::new(&gpu, options);
    e.set_waits(false);
    files.iter().for_each(|f| e.know(f, shape(f)));
    let mut walk = Walk::default();
    walk.follow(&p, Time::ZERO, (SIZE, 0));
    while walk.step(&mut e, &gpu) {}
    wait(&gpu);
    let into = target(&gpu);
    for frame in (0..7 * 24).step_by(4) {
        let drawn = e.render(&gpu, &p, &SequenceId::Main, p.frame_rate.frames(frame), &into);
        assert!(!matches!(drawn, Err(EngineError::Preparing)), "frame {frame} waits");
        drawn.expect("draws");
    }
}
