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
    for (at, view) in [HALF, (SIZE, 0), HALF].into_iter().enumerate() {
        walk.follow(&p, Time::ZERO, view);
        let mut steps = 0;
        while walk.step(&mut e, &gpu) {
            steps += 1;
        }
        assert_eq!(steps > 1, at == 0, "{steps} frames looked at for {view:?}");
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
    for read_later in [false, true] {
        gpu.slow_pipelines(Duration::ZERO);
        let (seen, original) = (Some(seen.clone()), Some(original.clone()));
        let options = EngineOptions { resolver: seen, originals: original, ..Default::default() };
        let mut e = Engine::new(&gpu, options);
        e.set_waits(false);
        let mut walk = Walk::default();
        if read_later {
            // (The walk is over when the originals are read.)
            walk.follow(&p, Time::ZERO, (SIZE, 0));
            while walk.step(&mut e, &gpu) {}
        }
        files.iter().for_each(|f| e.know(f, shape(f)));
        walk.follow(&p, Time::ZERO, (SIZE, 0));
        while walk.step(&mut e, &gpu) {}
        wait(&gpu);
        let into = target(&gpu);
        for frame in (0..7 * 24).step_by(4) {
            let drawn = e.render(&gpu, &p, &SequenceId::Main, p.frame_rate.frames(frame), &into);
            let waits = matches!(drawn, Err(EngineError::Preparing));
            assert!(!waits, "frame {frame} waits (originals read later: {read_later})");
            drawn.expect("draws");
        }
    }
}

/// A clip in the middle of which something changes at 4 s, by name.
fn changes(dir: &Path) -> (Vec<(&'static str, ValidProject)>, Vec<PathBuf>) {
    let tags = ",setparams=colorspace=bt709:color_primaries=bt709:color_trc=bt709";
    let still = |name: &str, size: &str, format: &str| {
        let path = dir.join(name);
        let graph = format!("testsrc2=s={size}:r=24:d=6,format={format}{tags}");
        tm::ffmpeg(&["-f", "lavfi", "-i", &graph, "-c:v", "ffv1", path.to_str().unwrap()]);
        path
    };
    let files = vec![still("a.mkv", "160x90", "yuv420p"), still("b.mkv", "161x91", "yuv444p10le")];
    let media = || -> Vec<Value> {
        let file = |id: &str, p: &Path| json!({"id": id, "name": id, "src": p, "type": "video", "duration": 6});
        let adjustment =
            json!({"id": "adj", "name": "adj", "src": "", "type": "video", "duration": 6, "adjustment": true});
        vec![file("a", &files[0]), file("b", &files[1]), adjustment]
    };
    let make = |media: Vec<Value>, clips: Vec<Value>, more: Value| {
        let mut p = json!({"name": "p", "width": 160, "height": 90, "fps": 24, "media": media, "clips": clips});
        p.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        p
    };
    let long = |id: &str, media: &str, start: f64, duration: f64, more: Value| {
        let mut c = clip(id, media, 1, start, more);
        c["duration"] = json!(duration);
        c
    };
    let one = |more: Value| make(media(), vec![long("c", "a", 0.0, 6.0, more)], json!({}));
    let keys = |values: [f64; 3]| {
        let at = |(i, v): (usize, &f64)| json!({"time": 4.0 + i as f64 * 0.5, "value": v});
        values.iter().enumerate().map(at).collect::<Vec<_>>()
    };
    let corrected = |c: Value| json!({"brightness": 110, "secondaries": [corrected(c)]});
    // Six looks, one after the other from 2.9 s on, in a nested sequence.
    let looks = |first: f64| {
        let look = |i: usize, media: &str, more: Value| {
            let start = if i == 0 { 0.0 } else { first + i as f64 * 0.5 };
            let end = if i == 5 { 6.0 } else { first + (i + 1) as f64 * 0.5 };
            long(&format!("i{i}"), media, start, end - start, more)
        };
        vec![
            look(0, "a", json!({})),
            look(1, "b", json!({})),
            look(2, "a", json!({"color": {"brightness": 120}})),
            look(3, "a", json!({"color": corrected(json!({"mosaic": 20}))})),
            look(4, "b", json!({"color": corrected(json!({"exposure": 1}))})),
            look(5, "a", json!({"effects": {"blend": "screen"}, "scale": 50})),
        ]
    };
    let nest = |id: &str, inside: Value| {
        let mut all = media();
        all.push(json!({"id": id, "name": id, "src": "", "type": "video", "duration": 6, "nestedProject": inside}));
        all
    };
    let nested = nest("n", make(media(), looks(2.9), json!({})));
    let twice = nest("m", make(nested.clone(), vec![long("k", "n", 0.0, 6.0, json!({}))], json!({})));
    let clips = |more: Value| vec![long("c", "n", 0.0, 6.0, more)];
    let fast = json!({"speed": 1.5, "in": 0.3, "duration": 3.7});
    let captions = json!([{"id": "x", "text": "Words", "start": 4, "duration": 1}]);
    let wipe = json!({"transition": "wipe", "transitionDuration": 1, "transitionBefore": 0.5, "in": 1});
    let grade = json!({"exposure": keys([0.0, 1.0, 0.0])});
    let all = vec![
        ("a grade", one(json!({"color": {"brightness": 110}, "keyframes": grade}))),
        ("a grade from nothing", one(json!({"keyframes": grade}))),
        ("a grade and a correction", one(json!({"color": corrected(json!({"exposure": 1})), "keyframes": grade}))),
        ("a zoom", one(json!({"keyframes": {"scale": keys([100.0, 120.0, 100.0])}}))),
        ("a move", one(json!({"keyframes": {"x": keys([0.0, 7.0, 0.0])}}))),
        (
            "a blur",
            one(
                json!({"finish": {"blur": {"amount": 0}}, "keyframes": {"finish.blur.amount": keys([0.0, 10.0, 0.0])}}),
            ),
        ),
        (
            "a sharpening",
            one(json!({"finish": {"sharpen": {"amount": 0, "radius": 2}},
            "keyframes": {"finish.sharpen.amount": keys([0.0, 100.0, 0.0])}})),
        ),
        (
            "a mosaic",
            one(
                json!({"color": corrected(json!({"mosaic": 0})), "keyframes": {"secondary.1.mosaic": keys([0.0, 20.0, 0.0])}}),
            ),
        ),
        ("a caption", make(media(), vec![long("c", "a", 0.0, 6.0, json!({}))], json!({"captions": captions}))),
        ("a wipe", make(media(), vec![long("c", "a", 0.0, 4.0, json!({})), long("d", "b", 4.0, 2.0, wipe)], json!({}))),
        (
            "an adjustment",
            make(
                media(),
                vec![
                    long("c", "a", 0.0, 6.0, json!({})),
                    json!({"id": "j", "mediaId": "adj", "type": "video", "track": 2, "start": 4, "duration": 1, "in": 0, "color": {"brightness": 120}}),
                ],
                json!({}),
            ),
        ),
        ("cuts in a nested sequence", make(nested.clone(), clips(json!({})), json!({}))),
        ("cuts in one that plays faster", make(nested.clone(), clips(fast), json!({}))),
        ("a cut in one before it begins", {
            // (Its second look is over when the transition to it is.)
            let begins = json!({"in": 4.2, "transition": "dissolve", "transitionDuration": 1, "transitionBefore": 0.5});
            let clips = vec![long("c", "a", 0.0, 4.0, json!({})), long("d", "n", 4.0, 1.5, begins)];
            make(nested.clone(), clips, json!({}))
        }),
        ("cuts in one that plays backwards", make(nested, clips(json!({"reverse": true})), json!({}))),
        ("cuts in one in another", make(twice, vec![long("c", "m", 0.0, 6.0, json!({}))], json!({}))),
    ];
    (all.into_iter().map(|(name, p)| (name, project(p))).collect(), files)
}

/// Draws the frames from `from` on, looking for one that has to wait.
fn draws_at_once(e: &mut Engine, gpu: &Gpu, p: &ValidProject, from: i64, what: &str) {
    let made = gpu.pipelines().0;
    let into = target(gpu);
    let mut late = Vec::new();
    for frame in from..p.frame_rate.frame_floor(p.timeline_end()) {
        match e.render(gpu, p, &SequenceId::Main, p.frame_rate.frames(frame), &into) {
            Ok(r) => assert!(r.notices.is_empty(), "{what}, frame {frame}: {:?}", r.notices),
            Err(EngineError::Preparing) => {
                late.push(frame);
                wait(gpu);
            }
            Err(e) => panic!("{what}, frame {frame}: {e}"),
        }
    }
    assert!(late.is_empty(), "{what}: {late:?} wait");
    assert_eq!(gpu.pipelines().0, made, "{what}: drawing made more");
}

fn monitor(gpu: &Gpu, files: &[PathBuf]) -> Engine {
    gpu.slow_pipelines(Duration::ZERO);
    let mut e = Engine::new(gpu, EngineOptions::default());
    e.set_captions(true);
    e.set_waits(false);
    files.iter().for_each(|f| e.know(f, shape(f)));
    e
}

#[test]
fn what_changes_in_the_middle_of_a_clip_is_found_by_the_walk() {
    let Some(gpu) = common::gpu() else { return };
    let (cases, files) = changes(&tm::scratch("ahead-changes"));
    for (what, p) in &cases {
        let mut e = monitor(&gpu, &files);
        let mut walk = Walk::default();
        walk.follow(p, Time::ZERO, (SIZE, 0));
        let mut steps = 0;
        while walk.step(&mut e, &gpu) {
            steps += 1;
        }
        assert!(steps < 45, "{what}: {steps} frames looked at");
        wait(&gpu);
        draws_at_once(&mut e, &gpu, p, 0, what);
    }
}

/// While playing it is found again, at the latest 3 s before: here nobody has gone through the
/// project, and no picture leaves time to.
#[test]
fn what_changes_in_the_middle_of_a_clip_is_found_while_playing() {
    let Some(gpu) = common::gpu() else { return };
    let (cases, files) = changes(&tm::scratch("ahead-playing"));
    for (what, p) in &cases {
        let mut e = monitor(&gpu, &files);
        let mut walk = Walk::default();
        for frame in 0..p.frame_rate.frame_floor(p.timeline_end()) {
            walk.follow(p, p.frame_rate.frames(frame), (SIZE, 0));
            walk.play(&mut e, &gpu, p.frame_rate.frames(frame), 1.0);
        }
        wait(&gpu);
        draws_at_once(&mut e, &gpu, p, 72, what);
        // Once more from the start: there is nothing to look at.
        let started = Instant::now();
        for frame in 0..72 {
            walk.follow(p, p.frame_rate.frames(frame), (SIZE, 0));
            walk.play(&mut e, &gpu, p.frame_rate.frames(frame), 1.0);
        }
        assert!(started.elapsed() < Duration::from_millis(500), "{what}: {:?}", started.elapsed());
    }
}

/// Everything was gone through, and nothing is left to make: playing still looks 3 s ahead. Here
/// for the one frame at which a picture that turns stands upright.
#[test]
fn playing_looks_ahead_after_the_walk_is_over() {
    let Some(gpu) = common::gpu() else { return };
    let (cases, files) = changes(&tm::scratch("ahead-over"));
    let mut p = (*cases[0].1).clone();
    let keys =
        json!({"rotation": [{"time": Time::from_secs(4), "value": -4}, {"time": Time::from_secs(5), "value": 12}]});
    p.clips.make_mut(0).color = None;
    p.clips.make_mut(0).effects = Some(serde_json::from_value(json!({"blend": "screen"})).unwrap());
    p.clips.make_mut(0).keyframes = Some(serde_json::from_value(keys).unwrap());
    let p = ValidProject::check(p).unwrap();
    // From the start, with no time between two pictures; and from 1.75 s before, with time.
    for (from, frames, between) in [(0, 72, false), (60, 1, true)] {
        let mut e = monitor(&gpu, &files);
        let mut walk = Walk::default();
        walk.follow(&p, Time::ZERO, (SIZE, 0));
        while walk.step(&mut e, &gpu) {}
        wait(&gpu);
        let made = gpu.pipelines().0;
        for frame in from..from + frames {
            walk.follow(&p, p.frame_rate.frames(frame), (SIZE, 0));
            walk.play(&mut e, &gpu, p.frame_rate.frames(frame), 1.0);
        }
        while between && walk.step(&mut e, &gpu) {}
        wait(&gpu);
        assert_eq!(gpu.pipelines().0, made + 1, "the walk had found it, or playing from {from} did not");
        draws_at_once(&mut e, &gpu, &p, 0, "a turn");
    }
}

/// A clip whose grade moves has one shader from its start to its end, and one whose grade does not
/// the shorter one.
#[test]
fn a_grade_that_moves_does_not_change_its_shader_on_the_way() {
    let Some(gpu) = common::gpu() else { return };
    let (cases, files) = changes(&tm::scratch("ahead-moves"));
    for what in ["a grade", "a grade and a correction"] {
        let p = &cases.iter().find(|c| c.0 == what).unwrap().1;
        let mut e = monitor(&gpu, &files);
        e.set_waits(true);
        let into = target(&gpu);
        let mut made = Vec::new();
        for seconds in [0.0, 4.0, 4.25, 4.75, 5.5] {
            e.render(&gpu, p, &SequenceId::Main, Time::from_secs_f64(seconds).unwrap(), &into).unwrap();
            made.push(gpu.pipelines().0);
        }
        assert!(made.iter().all(|n| *n == made[0]), "{what}: {made:?}");
        let mut still = (**p).clone();
        // (At the first keyframe's values: the tables are the same, not the shader.)
        still.clips.make_mut(0).keyframes = None;
        still.clips.make_mut(0).color.as_mut().unwrap().exposure = Some(0.0);
        let still = ValidProject::check(still).unwrap();
        e.render(&gpu, &still, &SequenceId::Main, Time::ZERO, &into).unwrap();
        assert_eq!(gpu.pipelines().0, made[0] + 1, "{what}: the same shader without keyframes");
    }
}

/// Files that are read one after the other: only the frames that lacked one are looked at again.
#[test]
fn a_file_that_is_read_has_its_own_frames_looked_at_again_and_no_others() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("ahead-files");
    let first = bars(&dir, "f0.mkv", "yuv420p", "");
    let files: Vec<PathBuf> = (0..40).map(|i| dir.join(format!("f{i}.mkv"))).collect();
    files[1..].iter().for_each(|f| std::fs::hard_link(&first, f).unwrap());
    let media = files.iter().enumerate();
    let media: Vec<Value> = media
        .map(|(i, f)| json!({"id": format!("m{i}"), "name": "m", "src": f, "type": "video", "duration": 2}))
        .collect();
    let clips: Vec<Value> = (0..40).map(|i| clip(&format!("c{i}"), &format!("m{i}"), 1, i as f64, json!({}))).collect();
    let p = project(json!({"name": "p", "width": 160, "height": 90, "fps": 24, "media": media, "clips": clips}));
    let mut e = monitor(&gpu, &[]);
    let mut walk = Walk::default();
    walk.follow(&p, Time::ZERO, (SIZE, 0));
    let mut steps = 0;
    let mut go = |walk: &mut Walk, e: &mut Engine| {
        while walk.step(e, &gpu) {
            steps += 1;
        }
        steps
    };
    let before = go(&mut walk, &mut e);
    let like = shape(&first);
    for f in &files {
        e.know(f, like.clone());
        go(&mut walk, &mut e);
    }
    let all = go(&mut walk, &mut e);
    assert_eq!(all, 2 * before - 1, "{before} frames, one of them twice for what may come next");
    wait(&gpu);
    draws_at_once(&mut e, &gpu, &p, 40 * 24 - 30, "the last clip");
}

/// The angles of a multicam clip are not shown before all of them are there.
#[test]
fn a_grid_of_angles_without_a_pipeline_is_not_shown() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("ahead-grid");
    let (a, b) = (bars(&dir, "a.mkv", "yuv420p", ""), bars(&dir, "b.mkv", "yuv444p10le", ""));
    let file = |id: &str, p: &Path| json!({"id": id, "name": id, "src": p, "type": "video", "duration": 2});
    let angles = json!({"angles": [{"mediaId": "a"}, {"mediaId": "b"}]});
    let mc = json!({"id": "mc", "name": "mc", "src": "", "type": "video", "duration": 2, "multicam": angles});
    let p = project(
        json!({"name": "p", "width": 160, "height": 90, "fps": 24, "media": [file("a", &a), file("b", &b), mc],
        "clips": [clip("c", "mc", 1, 0.0, json!({"multicamAngle": 0}))]}),
    );
    let at = splice_engine::nest::multicam_at(&p, None, Time::ZERO).expect("a multicam clip");
    gpu.slow_pipelines(Duration::from_millis(400));
    let mut e = Engine::new(&gpu, EngineOptions::default());
    e.set_waits(false);
    let into = target(&gpu);
    let (mut refused, started) = (0, Instant::now());
    while let Err(why) = e.render_multicam(&gpu, &p, &SequenceId::Main, &at, false, &into) {
        assert!(matches!(why, EngineError::Preparing), "{why}");
        assert!(started.elapsed() < Duration::from_secs(60));
        refused += 1;
        while !e.can_go_on(&gpu) {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    assert!(refused > 0, "nothing was missing");
    let whole = target(&gpu);
    let mut exact = Engine::new(&gpu, EngineOptions::default());
    exact.render_multicam(&gpu, &p, &SequenceId::Main, &at, false, &whole).expect("draws at once");
    assert!(pixels(&gpu, &into) == pixels(&gpu, &whole), "another picture");
}
