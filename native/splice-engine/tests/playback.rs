//! Playing on a monitor: pictures at a fraction of their size land where the whole ones do and
//! never reach an export, a late picture is shown again rather than waited for or kept as the
//! one that was due, and what comes after a cut is decoded before the cut is reached.

mod common;

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use splice_engine::plan::Strictness;
use splice_engine::{Engine, EngineOptions, FrameReport, PlaybackSession, SequenceId};
use splice_model::Project;
use splice_render::{Compositor, Gpu};
use splice_testmedia::{self as tm, Numbered};

fn project(value: Value) -> Project {
    splice_model::migrate::open_any(&value.to_string()).expect("project opens").project
}

fn s(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

fn numbered(dir: &Path, name: &str, codec: &[&str], seconds: f64) -> PathBuf {
    tm::numbered(&dir.join(name), &Numbered { rate: "24", seconds, codec, ..Default::default() })
}

const FFV1: &[&str] = &["-c:v", "ffv1", "-pix_fmt", "yuv444p"];

fn texture(gpu: &Gpu, t: &wgpu::Texture) -> Vec<f32> {
    splice_render::read_texture(gpu, t).expect("read back").2
}

/// The frame number a monitor target (linear light) of 256×128 shows.
fn index(px: &[f32]) -> u64 {
    tm::read_index(|x, y| {
        let v = f64::from(px[((y * 256 + x) * 4) as usize]);
        (if v < 0.018 { v * 4.5 } else { 1.099 * v.powf(0.45) - 0.099 }) * 219.0 + 16.0
    })
}

/// A 1920×1080 sequence with everything that is placed or sized by a picture's pixels: a
/// cropped, feathered, turned and moved clip with a mask, a nest, and a title.
fn placed_project(file: &Path) -> Project {
    let m = |id: &str| json!({"id": id, "name": id, "src": s(file), "path": s(file), "type": "video", "duration": 1});
    let child = json!({"name": "child", "width": 1280, "height": 720, "fps": 24, "media": [m("m")],
        "clips": [{"id": "k", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 1, "in": 0}]});
    project(json!({"name": "placed", "width": 1920, "height": 1080, "fps": 24,
    "media": [m("a"), {"id": "n", "name": "n", "src": "", "type": "video", "duration": 1,
        "nestedSequence": "s-n", "nestedProject": child}],
    "clips": [
        {"id": "low", "mediaId": "a", "type": "video", "track": 1, "start": 0, "duration": 1, "in": 0,
         "transform": {"scale": 80, "rotation": 12, "x": 6, "y": -4},
         "effects": {"crop": {"left": 10, "top": 20, "feather": 6},
                     "masks": [{"shape": "ellipse", "x": 50, "y": 50, "width": 70, "height": 80, "feather": 10}]}},
        {"id": "nest", "mediaId": "n", "type": "video", "track": 2, "start": 0, "duration": 1, "in": 0,
         "transform": {"scale": 40, "x": 25, "y": 20}},
        {"id": "t", "mediaId": null, "type": "title", "track": 3, "start": 0, "duration": 1, "in": 0,
         "title": "PLAYBACK", "titleStyle": {"color": "#ffff00", "fontSize": 90, "x": 50, "y": 50}}
    ]}))
}

fn bars(dir: &Path) -> PathBuf {
    let path = dir.join("bars.mov");
    // Smooth shapes: what differs between the sizes is where things are, not fine detail.
    tm::ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "smptehdbars=s=1920x1080:r=24:d=1",
        "-c:v",
        "prores_ks",
        "-profile:v",
        "0",
        "-pix_fmt",
        "yuv422p10le",
        &s(&path),
    ]);
    path
}

#[test]
fn a_reduced_monitor_shows_everything_where_the_full_one_does() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("play-reduced");
    let p = placed_project(&bars(&dir));
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let target = Compositor::target(&gpu, 480, 270).unwrap();
    let mut draw = |reduce: u8| -> (FrameReport, Vec<f32>) {
        e.set_reduce(reduce);
        let r = e.render(&gpu, &p, &SequenceId::Main, p.frame_rate.frames(3), &target).unwrap();
        (r, texture(&gpu, &target))
    };
    let (full, whole) = draw(0);
    assert!(whole.iter().any(|v| *v > 0.5), "something is drawn");
    // (The placement the project asks for: the corners are out of the turned, scaled clip.)
    assert!(whole[..3].iter().all(|v| *v == 0.0), "{:?}", &whole[..3]);
    let nest = full.placed.iter().find(|p| p.clip.as_str() == "nest").expect("the nest");
    let ((l, t), (r, b)) = (nest.to_output.apply(0.0, 0.0), nest.to_output.apply(1280.0, 720.0));
    let within = |a: f64, b: f64| (a - b).abs() < 1e-6;
    assert!(within(r - l, 480.0 * 0.4) && within(b - t, 270.0 * 0.4), "{l},{t} to {r},{b}");
    for reduce in [1, 2] {
        let (r, px) = draw(reduce);
        assert_eq!(r.placed.len(), full.placed.len());
        for (a, b) in r.placed.iter().zip(&full.placed) {
            assert_eq!((&a.clip, a.picture, a.output), (&b.clip, b.picture, b.output));
            // To within a thousandth of a pixel at the far corner.
            let corner =
                |p: &splice_engine::Placement| p.to_output.apply(f64::from(p.picture.0), f64::from(p.picture.1));
            let ((ax, ay), (bx, by)) = (corner(a), corner(b));
            assert!((ax - bx).abs() < 1e-3 && (ay - by).abs() < 1e-3, "{}: {ax},{ay} for {bx},{by}", a.clip);
        }
        let far = whole.iter().zip(&px).filter(|(a, b)| (*a - *b).abs() > 0.1).count();
        let mean = whole.iter().zip(&px).map(|(a, b)| f64::from((a - b).abs())).sum::<f64>() / px.len() as f64;
        // Only edges may differ, by how sharp they are.
        assert!(far * 100 < px.len(), "at 1/{}: {far} of {} values differ", 1 << reduce, px.len());
        assert!(mean < 0.004, "at 1/{}: {mean} on average", 1 << reduce);
        assert!(whole != px, "at 1/{} the pictures are reduced", 1 << reduce);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Exports and stills come from the same engine right after the monitor drew the same frame
/// small: they are what an engine that never drew a small one makes.
#[test]
fn a_reduced_monitor_never_reaches_an_export_or_the_full_monitor() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("play-export");
    let p = placed_project(&bars(&dir));
    let target = Compositor::target(&gpu, 480, 270).unwrap();
    let export = |e: &mut Engine| {
        let (t, _, r) = e.render_frame(&gpu, &p, 3, 1920, 1080, Strictness::Export).unwrap();
        assert!(!r.repeated);
        texture(&gpu, &t)
    };
    let paused = |e: &mut Engine| {
        e.render(&gpu, &p, &SequenceId::Main, p.frame_rate.frames(3), &target).unwrap();
        texture(&gpu, &target)
    };
    let mut clean = Engine::new(&gpu, EngineOptions::default());
    let (wanted, wanted_paused) = (export(&mut clean), paused(&mut clean));
    drop(clean);
    let mut e = Engine::new(&gpu, EngineOptions::default());
    e.set_reduce(2);
    let mut session = PlaybackSession::new(SequenceId::Main, 1.0);
    for f in 0..5 {
        session.render(&mut e, &gpu, &p, p.frame_rate.frames(f), &target).unwrap();
    }
    assert!(paused(&mut e) != wanted_paused, "the monitor is reduced");
    assert!(export(&mut e) == wanted, "the export is not");
    e.set_reduce(0);
    assert!(paused(&mut e) == wanted_paused, "nor is the monitor once it is set back");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A picture that does not come in time keeps an earlier one on screen, and nothing remembers the
/// stand-in as the frame that was due; one that cannot be decoded is told in its place, and playing
/// goes on. Flat and in a nest.
#[test]
fn a_late_picture_keeps_the_one_before_and_is_not_remembered_as_the_one_due() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("play-late");
    let good = numbered(&dir, "good.mov", &["-c:v", "prores_ks", "-pix_fmt", "yuv422p10le"], 2.0);
    // Frame 6's picture is no ProRes any more.
    let mut bytes = std::fs::read(&good).unwrap();
    let at: Vec<usize> = (0..bytes.len() - 4).filter(|&i| bytes[i..].starts_with(b"icpf")).collect();
    assert_eq!(at.len(), 48);
    let end = at[7];
    bytes[at[6]..end].fill(0);
    let file = dir.join("late.mov");
    std::fs::write(&file, &bytes).unwrap();
    let media = json!({"id": "m", "name": "m", "src": s(&file), "type": "video", "duration": 2});
    let clip = json!({"id": "k", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 2, "in": 0});
    let flat =
        project(json!({"name": "flat", "width": 256, "height": 128, "fps": 24, "media": [media], "clips": [clip]}));
    let child = json!({"name": "child", "width": 256, "height": 128, "fps": 24, "media": [media], "clips": [clip]});
    let nested = project(json!({"name": "top", "width": 256, "height": 128, "fps": 24,
        "media": [{"id": "n", "name": "n", "src": "", "type": "video", "duration": 2,
                   "nestedSequence": "s-n", "nestedProject": child}],
        "clips": [{"id": "c", "mediaId": "n", "type": "video", "track": 1, "start": 0, "duration": 2, "in": 0}]}));
    let target = Compositor::target(&gpu, 256, 128).unwrap();
    for (p, name) in [(&flat, "flat"), (&nested, "nested")] {
        let mut e = Engine::new(&gpu, EngineOptions::default());
        let mut session = PlaybackSession::new(SequenceId::Main, 1.0);
        session.hold_late = true;
        session.wait = std::time::Duration::from_secs(20);
        // The rate a slot is measured at: slow enough that a good picture is always in time.
        session.set_rate(0.01);
        let handed_out = |e: &Engine| e.decoding_stats().1.opens + e.decoding_stats().1.reuses;
        for f in 0..12 {
            let before = handed_out(&e);
            let r = session.render(&mut e, &gpu, p, p.frame_rate.frames(f), &target);
            if f == 6 {
                assert_eq!(handed_out(&e), before, "{name}: the drawing took a decoder to try it once more");
                assert!(r.is_err_and(|e| e.to_string().contains("late.mov")), "{name}: 6 cannot be read");
                continue;
            }
            let r = r.expect("plays on");
            assert_eq!(index(&texture(&gpu, &target)), f as u64, "{name} frame {f}");
            assert_eq!((r.sources[0].2, r.repeated), (f as u64, false), "{name} frame {f}");
        }
        assert_eq!((session.stats().held, session.stats().lost), (0, 1), "{:?}", session.stats());
        // More frames on than are decoded ahead: it cannot be there yet.
        session.wait = std::time::Duration::ZERO;
        let r = session.render(&mut e, &gpu, p, p.frame_rate.frames(40), &target).expect("plays on");
        let shown = r.sources[0].2;
        assert!((11..40).contains(&shown), "{name}: {shown}");
        assert_eq!(index(&texture(&gpu, &target)), shown, "{name}: the report says what is shown");
        assert_eq!(session.stats().held, 1, "{:?}", session.stats());
        // Asked for again at rest, each is what it is.
        e.render(&gpu, p, &SequenceId::Main, p.frame_rate.frames(40), &target).unwrap();
        assert_eq!(index(&texture(&gpu, &target)), 40, "{name}: the stand-in was kept as frame 40");
        assert!(e.render(&gpu, p, &SequenceId::Main, p.frame_rate.frames(6), &target).is_err(), "{name}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A cut within one file, forwards and back: both sides have a decoder of their own before the
/// cut is reached, and every frame is the right one.
#[test]
fn a_cut_inside_one_file_is_ready_before_it_is_reached() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("play-cut");
    let file = numbered(&dir, "n.mov", FFV1, 4.0);
    let clip = |id: &str, start: f64, at: f64| json!({"id": id, "mediaId": "m", "type": "video", "track": 1, "start": start, "duration": 0.5, "in": at});
    let p = project(json!({"name": "cuts", "width": 256, "height": 128, "fps": 24,
        "media": [{"id": "m", "name": "m", "src": s(&file), "type": "video", "duration": 4}],
        "clips": [clip("a", 0.0, 2.0), clip("b", 0.5, 0.0), clip("c", 1.0, 1.5)]}));
    let target = Compositor::target(&gpu, 256, 128).unwrap();
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let mut session = PlaybackSession::new(SequenceId::Main, 1.0);
    session.wait = std::time::Duration::from_secs(20);
    let expected = |f: i64| match f {
        0..12 => 48 + f as u64,
        12..24 => (f - 12) as u64,
        _ => 36 + (f - 24) as u64,
    };
    let started = |session: &PlaybackSession| session.stats().restarts;
    session.render(&mut e, &gpu, &p, p.frame_rate.frames(0), &target).unwrap();
    assert_eq!(started(&session), 3, "the second played and what is cut to within it are being decoded");
    for f in 1..36 {
        session.render(&mut e, &gpu, &p, p.frame_rate.frames(f), &target).unwrap();
        assert_eq!(index(&texture(&gpu, &target)), expected(f), "frame {f}");
    }
    assert_eq!(started(&session), 3, "no decoder started again: {:?}", session.stats());
    let _ = std::fs::remove_dir_all(&dir);
}

/// The resolution can change while playing: the next pictures are of the new size, and frames
/// stay in step.
#[test]
fn the_resolution_changes_while_playing() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("play-switch");
    let p = placed_project(&bars(&dir));
    let target = Compositor::target(&gpu, 480, 270).unwrap();
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let mut session = PlaybackSession::new(SequenceId::Main, 1.0);
    for f in 0..12 {
        let reduce = [0, 2, 1][f as usize / 4];
        e.set_reduce(reduce);
        let r = session.render(&mut e, &gpu, &p, p.frame_rate.frames(f), &target).unwrap();
        assert!(r.sources.iter().all(|x| x.2 == f as u64), "frame {f}: {:?}", r.sources);
        if f % 4 == 3 {
            let played = texture(&gpu, &target);
            let mut alone = Engine::new(&gpu, EngineOptions::default());
            alone.set_reduce(reduce);
            alone.render(&gpu, &p, &SequenceId::Main, p.frame_rate.frames(f), &target).unwrap();
            assert!(played == texture(&gpu, &target), "frame {f} is drawn at the resolution chosen for it");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Two layers of one file a few frames apart, with room for a handful of pictures: each is shown
/// its own frame, never one whose time has not come, also when the clock steps back a little.
#[test]
fn near_layers_of_one_file_are_never_early() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("play-near");
    let file = numbered(&dir, "n.mov", FFV1, 4.0);
    let clip = |id: &str, track: i32, start: f64, at: f64, opacity: u32| {
        json!({"id": id, "mediaId": "m", "type": "video", "track": track, "start": start, "duration": 2.0 - start,
            "in": at, "opacity": opacity})
    };
    let target = Compositor::target(&gpu, 256, 128).unwrap();
    for gap in [-4i64, -1, 1, 3, 4] {
        let p = project(json!({"name": "near", "width": 256, "height": 128, "fps": 24,
            "media": [{"id": "m", "name": "m", "src": s(&file), "type": "video", "duration": 4}],
            "clips": [clip("a", 1, 0.0, 1.0, 100), clip("b", 2, 0.5, 1.5 + gap as f64 / 24.0, 50)]}));
        for wait in [0, 5000] {
            let mut e = Engine::new(&gpu, EngineOptions { cache_bytes: 200_000, ..Default::default() });
            let mut session = PlaybackSession::new(SequenceId::Main, 0.01);
            session.hold_late = true;
            session.wait = std::time::Duration::from_millis(wait);
            for f in (0..24).chain(20..44) {
                let r = session.render(&mut e, &gpu, &p, p.frame_rate.frames(f), &target).unwrap();
                let shown: Vec<i64> = r.sources.iter().map(|x| x.2 as i64).collect();
                let due = [24 + f, 24 + f + gap];
                assert_eq!(shown.len(), if f < 12 { 1 } else { 2 });
                for (shown, due) in shown.iter().zip(due) {
                    assert!(*shown <= due, "{gap} apart, frame {f}: {shown} is not due before {due}");
                    assert!(wait == 0 || *shown == due, "{gap} apart, frame {f}: {shown} for {due}");
                }
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Four layers of one file, its keyframes far apart, cut again and again to two frames before
/// where they were: nothing is decoded while the picture is drawn (it would take a group of
/// pictures for each), and no picture from before a cut is shown after it.
#[test]
fn a_cut_that_goes_back_a_little_is_neither_decoded_while_drawing_nor_shows_what_was_before() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("play-back-cuts");
    let file = numbered(&dir, "n.mov", &["-c:v", "ffv1", "-g", "48", "-pix_fmt", "yuv444p"], 6.0);
    let target = Compositor::target(&gpu, 256, 128).unwrap();
    for back in [1i64, 2, 3] {
        // Clips of eight frames, each starting `back` before the last one ended.
        let starts = |layer: i64, i: i64| 12 * layer + 24 + i * (8 - back);
        let clips: Vec<Value> = (0..4)
            .flat_map(|l| (0..9).map(move |i| (l, i)))
            .map(|(l, i)| {
                json!({"id": format!("c{l}-{i}"), "mediaId": "m", "type": "video", "track": l + 1, "opacity": 50,
                    "start": i as f64 / 3.0, "duration": 1.0 / 3.0, "in": starts(l, i) as f64 / 24.0})
            })
            .collect();
        let p = project(json!({"name": "back", "width": 256, "height": 128, "fps": 24, "clips": clips,
            "media": [{"id": "m", "name": "m", "src": s(&file), "type": "video", "duration": 6}]}));
        // Room for six pictures, and for all.
        for cache in [600_000, 64 << 20] {
            let mut e = Engine::new(&gpu, EngineOptions { cache_bytes: cache, ..Default::default() });
            let mut session = PlaybackSession::new(SequenceId::Main, 1.0);
            session.hold_late = true;
            for f in 0..72 {
                let r = session.render(&mut e, &gpu, &p, p.frame_rate.frames(f), &target).unwrap();
                assert_eq!(r.sources.len(), 4);
                for (l, shown) in r.sources.iter().map(|x| x.2 as i64).enumerate() {
                    let first = starts(l as i64, f / 8);
                    let due = first + f % 8;
                    assert!((first..=due).contains(&shown), "{back} back, frame {f}, layer {l}: {shown} for {due}");
                }
            }
            assert_eq!(session.stats().missed, 0, "{back} back, {cache} bytes: {:?}", session.stats());
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The clock steps back a frame or two within a clip: the picture that is up stays, unless the
/// one due is still there. Nothing is decoded for it, and the decoder stays where it is.
#[test]
fn a_clock_that_steps_back_a_little_keeps_the_picture() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("play-step-back");
    let file = numbered(&dir, "n.mov", &["-c:v", "ffv1", "-g", "48", "-pix_fmt", "yuv444p"], 4.0);
    let p = project(json!({"name": "step", "width": 256, "height": 128, "fps": 24,
        "media": [{"id": "m", "name": "m", "src": s(&file), "type": "video", "duration": 4}],
        "clips": [{"id": "k", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 4, "in": 0}]}));
    let target = Compositor::target(&gpu, 256, 128).unwrap();
    // Room for one picture, and for all.
    for cache in [100_000, 64 << 20] {
        let mut e = Engine::new(&gpu, EngineOptions { cache_bytes: cache, ..Default::default() });
        let mut session = PlaybackSession::new(SequenceId::Main, 0.01);
        session.hold_late = true;
        session.wait = std::time::Duration::from_secs(20);
        let mut show = |f: i64| {
            let r = session.render(&mut e, &gpu, &p, p.frame_rate.frames(f), &target).unwrap();
            (r.sources[0].2 as i64, session.stats())
        };
        let mut before = (0..30).map(&mut show).last().unwrap();
        assert_eq!(before.0, 29);
        for by in [1, 2] {
            let (shown, stats) = show(29 - by);
            assert!(shown == 29 - by || shown == 29, "{by} back: {shown}");
            assert!(cache < 1 << 20 || shown == 29 - by, "it was there still: {shown}");
            assert_eq!((stats.missed, stats.restarts), (0, before.1.restarts), "{by} back");
            before = (28..30).map(&mut show).last().unwrap();
            assert_eq!(before.0, 29);
        }
        // It does not follow a clock that keeps going back; nor one that goes back further.
        let shown: Vec<i64> = (20..29).rev().map(|f| show(f).0 - f).collect();
        assert!(shown.iter().all(|late| (0..=3).contains(late)), "{shown:?}");
        assert_eq!((show(16).0, show(17).0), (16, 17));
        assert_eq!(show(18).1.missed, 0);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Pictures queued and cached keep to the engine's limit together, whatever plays, and clips
/// prepared ahead are not given a decoder each when decoders are what costs.
#[test]
fn playback_keeps_to_the_limit_of_the_engine() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("play-limit");
    let files: Vec<PathBuf> = (0..13).map(|i| numbered(&dir, &format!("{i}.mov"), FFV1, 2.0)).collect();
    let media: Vec<Value> = (0..13)
        .map(|i| json!({"id": i.to_string(), "name": "m", "src": s(&files[i]), "type": "video", "duration": 2}))
        .collect();
    // A layer all along, and above it a cut to another file every four frames.
    let mut clips =
        vec![json!({"id": "low", "mediaId": "0", "type": "video", "track": 1, "start": 0, "duration": 2, "in": 0})];
    clips.extend((0..12).map(|i| {
        json!({"id": format!("c{i}"), "mediaId": (1 + i).to_string(), "type": "video", "track": 2,
            "start": f64::from(i) / 6.0, "duration": 1.0 / 6.0, "in": f64::from(i) / 12.0})
    }));
    let p = project(json!({"name": "limit", "width": 256, "height": 128, "fps": 24, "media": media, "clips": clips}));
    let target = Compositor::target(&gpu, 256, 128).unwrap();
    let limit = 12 * 256 * 128 * 3;
    let mut e = Engine::new(&gpu, EngineOptions { cache_bytes: limit, ..Default::default() });
    // Slow enough that no picture has to be decoded beside the playing, by one more decoder.
    let mut session = PlaybackSession::new(SequenceId::Main, 0.01);
    session.lookahead = splice_model::Time::from_secs(100);
    session.wait = std::time::Duration::from_secs(20);
    let mut most = 0;
    for f in 0..48 {
        let r = session.render(&mut e, &gpu, &p, p.frame_rate.frames(f), &target).unwrap();
        let due = [f as u64, (f / 4 * 2 + f % 4) as u64];
        assert_eq!(r.sources.iter().map(|x| x.2).collect::<Vec<_>>(), due, "frame {f}");
        let (pictures, decoders) = e.decoding_stats();
        assert!(pictures.bytes + pictures.held <= limit, "frame {f}: {pictures:?}");
        most = most.max(pictures.held);
        // Of thirteen files: two that play, one that has just ended, one that waits, two kept for
        // a clip that comes back, and one of the engine's own.
        assert!(decoders.checked_out <= 7, "frame {f}: {decoders:?}");
    }
    assert!(most > 0, "pictures do queue");
    // Four layers that all cut at once, their queues full.
    let clips: Vec<Value> = (0..12)
        .map(|i| {
            json!({"id": format!("c{i}"), "mediaId": (1 + i).to_string(), "type": "video", "track": i % 4 + 1,
                "opacity": 50, "start": f64::from(i / 4) / 3.0, "duration": 1.0 / 3.0, "in": 0})
        })
        .collect();
    let p = project(json!({"name": "cuts", "width": 256, "height": 128, "fps": 24, "media": media, "clips": clips}));
    let limit = 32 * 256 * 128 * 3;
    let mut e = Engine::new(&gpu, EngineOptions { cache_bytes: limit, ..Default::default() });
    let mut session = PlaybackSession::new(SequenceId::Main, 0.01);
    session.lookahead = splice_model::Time::from_secs(100);
    session.wait = std::time::Duration::from_secs(20);
    for f in 0..24 {
        session.render(&mut e, &gpu, &p, p.frame_rate.frames(f), &target).unwrap();
        // Time for the queues to fill.
        std::thread::sleep(std::time::Duration::from_millis(20));
        let pictures = e.decoding_stats().0;
        assert!(pictures.bytes + pictures.held <= limit, "frame {f}: {pictures:?}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A file written over while it plays: the new pictures, from the next frame on.
#[test]
fn a_file_written_over_while_it_plays_shows_what_it_is_now() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("play-over");
    let file = numbered(&dir, "n.mov", FFV1, 2.0);
    // Frame n of the other shows 47 - n.
    let other = dir.join("other.mov");
    tm::ffmpeg(&[&["-i", &s(&file), "-vf", "reverse"], FFV1, &[&s(&other)]].concat());
    let p = project(json!({"name": "over", "width": 256, "height": 128, "fps": 24,
        "media": [{"id": "m", "name": "m", "src": s(&file), "type": "video", "duration": 2}],
        "clips": [{"id": "k", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 2, "in": 0}]}));
    let target = Compositor::target(&gpu, 256, 128).unwrap();
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let mut session = PlaybackSession::new(SequenceId::Main, 1.0);
    session.hold_late = true;
    session.wait = std::time::Duration::from_secs(20);
    session.set_rate(0.01);
    for f in 0..16 {
        if f == 8 {
            std::fs::copy(&other, &file).unwrap();
        }
        session.render(&mut e, &gpu, &p, p.frame_rate.frames(f), &target).unwrap();
        let shows = if f < 8 { f as u64 } else { 47 - f as u64 };
        assert_eq!(index(&texture(&gpu, &target)), shows, "frame {f}");
    }
    let st = session.stats();
    assert_eq!((st.missed, st.restarts), (0, 2), "read ahead from the new file too: {st:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The playhead goes elsewhere in the clip and what is there cannot be read: the picture of
/// where it was does not stand in for it.
#[test]
fn what_was_shown_before_a_jump_does_not_stand_in_after_it() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("play-jump");
    let good = numbered(&dir, "good.mov", &["-c:v", "prores_ks", "-pix_fmt", "yuv422p10le"], 5.0);
    let mut bytes = std::fs::read(&good).unwrap();
    let at: Vec<usize> = (0..bytes.len() - 4).filter(|&i| bytes[i..].starts_with(b"icpf")).collect();
    assert_eq!(at.len(), 120);
    let end = at[111];
    bytes[at[110]..end].fill(0);
    let file = dir.join("jump.mov");
    std::fs::write(&file, &bytes).unwrap();
    let p = project(json!({"name": "jump", "width": 256, "height": 128, "fps": 24,
        "media": [{"id": "m", "name": "m", "src": s(&file), "type": "video", "duration": 5}],
        "clips": [{"id": "k", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 5, "in": 0}]}));
    let target = Compositor::target(&gpu, 256, 128).unwrap();
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let mut session = PlaybackSession::new(SequenceId::Main, 0.01);
    session.hold_late = true;
    session.wait = std::time::Duration::from_secs(20);
    for f in 0..4 {
        session.render(&mut e, &gpu, &p, p.frame_rate.frames(f), &target).unwrap();
    }
    let jumped = session.render(&mut e, &gpu, &p, p.frame_rate.frames(110), &target);
    assert!(jumped.is_err(), "nothing to show there: {:?}", jumped.map(|r| r.sources));
    session.render(&mut e, &gpu, &p, p.frame_rate.frames(111), &target).unwrap();
    assert_eq!(index(&texture(&gpu, &target)), 111);
    // Nor after a cut that leaves out two frames, which the same decoder may play on to.
    let clip = |id: &str, start: i64, at: i64| {
        json!({"id": id, "mediaId": "m", "type": "video", "track": 1, "start": start as f64 / 24.0, "duration": 0.25,
            "in": at as f64 / 24.0})
    };
    let mut cut = p.clone();
    cut.clips = project(json!({"name": "cut", "width": 256, "height": 128, "fps": 24,
        "media": [{"id": "m", "name": "m", "src": s(&file), "type": "video", "duration": 5}],
        "clips": [clip("a", 0, 102), clip("b", 6, 110)]}))
    .clips;
    let mut session = PlaybackSession::new(SequenceId::Main, 0.01);
    session.hold_late = true;
    session.wait = std::time::Duration::from_secs(20);
    // (From within the first, so that none is prepared for the second.)
    let r = session.render(&mut e, &gpu, &cut, p.frame_rate.frames(5), &target).unwrap();
    assert_eq!(r.sources[0].2, 107);
    let after = session.render(&mut e, &gpu, &cut, p.frame_rate.frames(6), &target);
    assert!(after.is_err(), "nothing to show there: {:?}", after.map(|r| r.sources));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A title is drawn once for all its frames at whichever resolution, and stays where it is.
#[test]
fn a_title_stays_in_place_at_a_reduced_resolution_and_is_drawn_once() {
    let Some(gpu) = common::gpu() else { return };
    let keys = |a: f64, b: f64| json!([{"time": 0, "value": a}, {"time": 1, "value": b}]);
    let p = project(json!({"name": "t", "width": 1920, "height": 1080, "fps": 24, "media": [], "clips": [
        {"id": "t", "mediaId": null, "type": "title", "track": 1, "start": 0, "duration": 1, "in": 0,
         "title": "PLAYBACK", "titleStyle": {"color": "#ffffff", "fontSize": 12, "x": 40, "y": 30},
         "transform": {"rotation": 20}, "keyframes": {"x": keys(-10.0, 10.0), "scale": keys(60.0, 140.0)}}]}));
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let mut session = PlaybackSession::new(SequenceId::Main, 1.0);
    let corners = |r: &FrameReport| {
        let t = r.placed.iter().find(|x| x.clip.as_str() == "t").expect("placed");
        let [x0, y0, x1, y1] = t.ink;
        let of = |(x, y): (f64, f64)| (x / f64::from(t.output.0), y / f64::from(t.output.1));
        [(x0, y0), (x1, y0), (x1, y1), (x0, y1)].map(|(x, y)| of(t.to_output.apply(x, y)))
    };
    // Where the letters' light is, as parts of the frame.
    let middle = |px: &[f32], w: usize| {
        let h = px.len() / 4 / w;
        let (mut sum, mut x, mut y) = (0.0, 0.0, 0.0);
        for (i, p) in px.chunks(4).enumerate() {
            let v = f64::from(p[0]);
            (sum, x, y) = (sum + v, x + v * ((i % w) as f64 + 0.5), y + v * ((i / w) as f64 + 0.5));
        }
        (x / sum / w as f64, y / sum / h as f64)
    };
    let mut draw = |reduce: u8, w: u32, f: i64| {
        e.set_reduce(reduce);
        let target = Compositor::target(&gpu, w, w * 9 / 16).unwrap();
        let r = session.render(&mut e, &gpu, &p, p.frame_rate.frames(f * 3), &target).unwrap();
        (corners(&r), texture(&gpu, &target))
    };
    for f in 0..8 {
        let whole = draw(0, 960, f);
        // On a monitor as large, and on the smaller one it is composed on.
        for (reduce, w) in [(1, 960), (1, 480), (2, 480)] {
            let small = draw(reduce, w, f);
            for (a, b) in small.0.iter().zip(whole.0) {
                assert!((a.0 - b.0).abs() < 1e-6 && (a.1 - b.1).abs() < 1e-6, "1/{}, {f}: {a:?} {b:?}", 1 << reduce);
            }
            let (a, b) = (middle(&small.1, w as usize), middle(&whole.1, 960));
            let off = ((a.0 - b.0).abs() * f64::from(w), (a.1 - b.1).abs() * f64::from(w * 9 / 16));
            // (Within a pixel of the smaller one, which is as near as thin strokes tell.)
            assert!(off.0 < 1.0 && off.1 < 1.0, "1/{}, picture {f}: the letters are {off:?} off", 1 << reduce);
            assert!(draw(0, w, f).1 == small.1, "the halving is for decoded pictures only");
        }
    }
    assert_eq!(e.titles_drawn(), 1, "once for all of them");
}

/// A clip prepared at its start is reached two seconds into it: its decoder goes there rather than
/// playing up to it.
#[test]
fn a_prepared_clip_reached_late_is_not_played_up_to_there() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("play-late-reach");
    let codec: &[&str] = &["-c:v", "ffv1", "-g", "24", "-pix_fmt", "yuv444p"];
    let (one, two) = (numbered(&dir, "1.mov", codec, 4.0), numbered(&dir, "2.mov", codec, 4.0));
    let media = |id: &str, f: &Path| json!({"id": id, "name": id, "src": s(f), "type": "video", "duration": 4});
    let p = project(json!({"name": "late", "width": 256, "height": 128, "fps": 24,
        "media": [media("m", &one), media("n", &two)],
        "clips": [{"id": "a", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 0.5, "in": 0},
            {"id": "b", "mediaId": "n", "type": "video", "track": 1, "start": 0.5, "duration": 3.5, "in": 0,
             "reverse": true}]}));
    let target = Compositor::target(&gpu, 256, 128).unwrap();
    let mut e = Engine::new(&gpu, EngineOptions { cache_bytes: 200_000, ..Default::default() });
    let mut session = PlaybackSession::new(SequenceId::Main, 1.0);
    session.hold_late = true;
    let mut show = |f: i64| {
        let r = session.render(&mut e, &gpu, &p, p.frame_rate.frames(f), &target).unwrap();
        (r.sources[0].2, session.stats())
    };
    // Both clips have a decoder, the second at its last picture.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while show(0).1.restarts < 2 {
        assert!(std::time::Instant::now() < deadline, "the second is prepared");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let (shown, stats) = show(12 + 48);
    assert_eq!(shown, 83 - 48);
    assert_eq!((stats.missed, stats.restarts), (0, 3), "sent there, by itself");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Fast play goes on into another clip of the same file with the decoder it has, whose steps miss
/// where that begins: no picture from between the two is shown for its first.
#[test]
fn fast_play_over_a_cut_shows_nothing_from_between_the_clips() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("play-fast-cut");
    // (Each a keyframe: those between its steps are not decoded.)
    let file = numbered(&dir, "n.mov", &["-c:v", "prores_ks", "-pix_fmt", "yuv422p10le"], 4.0);
    let clip = |id: &str, start: f64, at: f64| json!({"id": id, "mediaId": "m", "type": "video", "track": 1, "start": start, "duration": 1, "in": at});
    let p = project(json!({"name": "fast", "width": 256, "height": 128, "fps": 24,
        "media": [{"id": "m", "name": "m", "src": s(&file), "type": "video", "duration": 4}],
        "clips": [clip("a", 0.0, 0.0), clip("b", 1.0, 28.0 / 24.0)]}));
    let target = Compositor::target(&gpu, 256, 128).unwrap();
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let mut session = PlaybackSession::new(SequenceId::Main, 3.0);
    session.hold_late = true;
    for f in (0..48).step_by(3) {
        session.render(&mut e, &gpu, &p, p.frame_rate.frames(f), &target).unwrap();
        let (shown, clip) = (index(&texture(&gpu, &target)), if f < 24 { 0..24 } else { 28..52 });
        assert!(clip.contains(&shown), "{f}: {shown}");
        // (The decoder is ahead by the next.)
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert_eq!(session.stats().restarts, 1, "{:?}", session.stats());
    let _ = std::fs::remove_dir_all(&dir);
}

/// Twenty seconds of H.264 with the index at the front and `from..to` hundredths of it zeroed.
fn damaged(dir: &Path, name: &str, from: usize, to: usize) -> PathBuf {
    let codec: &[&str] =
        &["-c:v", "libx264", "-preset", "ultrafast", "-g", "24", "-bf", "2", "-movflags", "+faststart"];
    let good = numbered(dir, &format!("good-{name}"), codec, 20.0);
    let mut bytes = std::fs::read(&good).unwrap();
    let n = bytes.len();
    bytes[n * from / 100..n * to / 100].fill(0);
    let file = dir.join(name);
    std::fs::write(&file, bytes).unwrap();
    file
}

/// A clip whose file is damaged for a long stretch, alone, over another, backwards, fast, in a nest
/// and as an angle: each of its pictures is told as at rest, at its frame; nothing is decoded while
/// drawing and none is held in its place; and what comes after the clip is there at once.
#[test]
fn a_damaged_clip_is_told_as_at_rest_and_holds_nothing_up() {
    let Some(gpu) = common::gpu() else { return };
    if !tm::has_encoder("libx264") {
        return;
    }
    let dir = tm::scratch("play-damaged");
    let bad = damaged(&dir, "bad.mp4", 30, 90);
    let good = dir.join("good-bad.mp4");
    let m = |id: &str, f: &Path| json!({"id": id, "name": id, "src": s(f), "type": "video", "duration": 20});
    let clip = |id: &str, media: &str, track: i32, (start, long, at): (f64, f64, f64)| json!({"id": id, "mediaId": media, "type": "video", "track": track, "start": start, "duration": long, "in": at});
    let nest = json!({"id": "n", "name": "n", "src": "", "type": "video", "duration": 20, "nestedProject":
        {"name": "n", "width": 256, "height": 128, "fps": 24, "media": [m("b", &bad)],
         "clips": [clip("i", "b", 1, (0.0, 20.0, 0.0))]}});
    let angles = json!({"id": "c", "name": "c", "src": "", "type": "video", "duration": 20,
        "multicam": {"angles": [{"mediaId": "g"}, {"mediaId": "b"}], "audioMode": "follow"}});
    let target = Compositor::target(&gpu, 256, 128).unwrap();
    // Half a second of the good one; two seconds that begin in the damage or run into it; the good
    // one again.
    for (what, media, at, rate) in [
        ("in it", "b", 9.0, 1.0),
        ("into it", "b", 4.0, 1.0),
        ("out of it", "b", 17.0, 1.0),
        ("backwards", "b", 9.0, -1.0),
        ("backwards into it", "b", 17.0, -1.0),
        ("fast", "b", 9.0, 2.0),
        ("in a nest", "n", 9.0, 1.0),
        ("an angle", "c", 9.0, 1.0),
    ] {
        for over in [false, true] {
            let mut middle = clip("m", media, 1, (0.5, 2.0, at));
            if media == "c" {
                middle["multicamAngle"] = json!(1);
            }
            let mut clips = vec![clip("a", "g", 1, (0.0, 0.5, 1.0)), middle, clip("z", "g", 1, (2.5, 0.5, 8.0))];
            if over {
                let mut o = clip("o", "g", 2, (0.0, 3.0, 12.0));
                o["opacity"] = json!(50);
                clips.push(o);
            }
            let p = project(json!({"name": "d", "width": 256, "height": 128, "fps": 24, "clips": clips,
                "media": [m("g", &good), m("b", &bad), nest.clone(), angles.clone()]}));
            let mut rest = Engine::new(&gpu, EngineOptions::default());
            let mut e = Engine::new(&gpu, EngineOptions::default());
            let mut session = PlaybackSession::new(SequenceId::Main, rate);
            session.hold_late = true;
            session.wait = std::time::Duration::from_secs(20);
            let frames: Vec<i64> =
                if rate < 0.0 { (0..72).rev().collect() } else { (0..72).step_by(rate as usize).collect() };
            let mut told = 0;
            for f in frames {
                let at = p.frame_rate.frames(f);
                // (One that is only late, on a busy machine, is asked for again.)
                let played = loop {
                    let held = session.stats().held;
                    let played = session.render(&mut e, &gpu, &p, at, &target);
                    if session.stats().held == held {
                        break played.map(|r| r.sources).map_err(|e| e.to_string());
                    }
                    std::thread::sleep(std::time::Duration::from_millis(2));
                };
                let still =
                    rest.render(&gpu, &p, &SequenceId::Main, at, &target).map(|r| r.sources).map_err(|e| e.to_string());
                match (&played, &still) {
                    (Ok(a), Ok(b)) => assert_eq!(a, b, "{what}, {f}"),
                    (Err(a), Err(b)) => {
                        assert!(a.contains("bad.mp4") && b.contains("bad.mp4"), "{what}, {f}: {a}; {b}");
                        told += 1;
                    }
                    _ => panic!("{what}, frame {f}: {played:?}, at rest {still:?}"),
                }
            }
            let stats = session.stats();
            assert!(told > 0, "{what}: the damage is reached");
            assert_eq!((stats.missed, stats.lost), (0, told), "{what}, over another {over}: {stats:?}");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The resolution goes down exactly at a cut to two frames before: the clip before does not show
/// until the first smaller picture of the one after is there.
#[test]
fn a_smaller_resolution_at_a_cut_does_not_show_what_was_before_it() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("play-smaller-cut");
    let file = numbered(&dir, "n.mov", &["-c:v", "ffv1", "-g", "48", "-pix_fmt", "yuv444p"], 4.0);
    let clip = |id: &str, start: i64, at: i64| {
        json!({"id": id, "mediaId": "m", "type": "video", "track": 1, "start": start as f64 / 24.0, "duration": 1,
            "in": at as f64 / 24.0})
    };
    let target = Compositor::target(&gpu, 256, 128).unwrap();
    // Two frames back, and on where the last one ended, where its last picture may stay.
    for first in [46u64, 48] {
        let p = project(json!({"name": "cut", "width": 256, "height": 128, "fps": 24,
            "media": [{"id": "m", "name": "m", "src": s(&file), "type": "video", "duration": 4}],
            "clips": [clip("a", 0, 24), clip("b", 24, first as i64)]}));
        let mut e = Engine::new(&gpu, EngineOptions::default());
        let mut session = PlaybackSession::new(SequenceId::Main, 1.0);
        session.hold_late = true;
        for f in 0..24 {
            session.render(&mut e, &gpu, &p, p.frame_rate.frames(f), &target).unwrap();
        }
        e.set_reduce(1);
        session.wait = std::time::Duration::ZERO;
        for f in 24..30 {
            let r = session.render(&mut e, &gpu, &p, p.frame_rate.frames(f), &target).unwrap();
            let (shown, due) = (r.sources[0].2, first + f as u64 - 24);
            assert!((first.min(47)..=due).contains(&shown), "a clip from {first}, frame {f}: {shown} for {due}");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A cut to the very frame that was due in the clip before, whose decoder is late: its last
/// picture, of before the cut, does not stand in on this side.
#[test]
fn a_cut_to_the_same_frame_does_not_keep_a_late_picture() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("play-same-cut");
    let file = numbered(&dir, "n.mov", &["-c:v", "ffv1", "-g", "12", "-pix_fmt", "yuv444p"], 4.0);
    let clip = |id: &str, start: i64, long: f64, at: i64| {
        json!({"id": id, "mediaId": "m", "type": "video", "track": 1, "start": start as f64 / 24.0, "duration": long,
            "in": at as f64 / 24.0})
    };
    // The second begins at 8, which is due two frames before the cut.
    let p = project(json!({"name": "cut", "width": 256, "height": 128, "fps": 24,
        "media": [{"id": "m", "name": "m", "src": s(&file), "type": "video", "duration": 4}],
        "clips": [clip("a", 0, 10.0 / 24.0, 0), clip("b", 10, 1.0, 8)]}));
    let target = Compositor::target(&gpu, 256, 128).unwrap();
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let mut session = PlaybackSession::new(SequenceId::Main, 1.0);
    session.hold_late = true;
    // (None is prepared for the second.)
    session.lookahead = splice_model::Time::from_ratio(1, 24).unwrap();
    session.wait = std::time::Duration::ZERO;
    session.depth = 2;
    session.render(&mut e, &gpu, &p, p.frame_rate.frames(0), &target).unwrap();
    // Further on than is decoded ahead: 8 is due and late.
    let r = session.render(&mut e, &gpu, &p, p.frame_rate.frames(8), &target).unwrap();
    assert!(r.sources[0].2 < 8, "{:?}", r.sources);
    let r = session.render(&mut e, &gpu, &p, p.frame_rate.frames(10), &target).unwrap();
    assert_eq!(r.sources[0].2, 8);
    // A second later on the clock and in the file, in another clip: what is decoded on the way
    // there is of neither.
    let p = project(json!({"name": "cut", "width": 256, "height": 128, "fps": 24,
        "media": [{"id": "m", "name": "m", "src": s(&file), "type": "video", "duration": 4}],
        "clips": [clip("a", 0, 1.5, 0), clip("b", 40, 1.0, 40)]}));
    let mut session = PlaybackSession::new(SequenceId::Main, 1.0);
    (session.hold_late, session.wait) = (true, std::time::Duration::ZERO);
    session.lookahead = splice_model::Time::from_ratio(1, 24).unwrap();
    session.render(&mut e, &gpu, &p, p.frame_rate.frames(10), &target).unwrap();
    let r = session.render(&mut e, &gpu, &p, p.frame_rate.frames(44), &target).unwrap();
    assert_eq!(r.sources[0].2, 44);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The resolution goes down while a clip plays and its last whole picture stays up until the first
/// smaller one is there: it is not kept as the smaller one, which is what that frame shows at rest.
#[test]
fn a_whole_picture_that_stands_in_is_not_kept_as_a_reduced_one() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("play-stands-in");
    let file = bars(&dir);
    let p = project(json!({"name": "one", "width": 1920, "height": 1080, "fps": 24,
        "media": [{"id": "m", "name": "m", "src": s(&file), "type": "video", "duration": 1}],
        "clips": [{"id": "a", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 1, "in": 0}]}));
    let target = Compositor::target(&gpu, 960, 540).unwrap();
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let mut session = PlaybackSession::new(SequenceId::Main, 1.0);
    session.hold_late = true;
    for f in 0..6 {
        session.render(&mut e, &gpu, &p, p.frame_rate.frames(f), &target).unwrap();
    }
    e.set_reduce(1);
    session.wait = std::time::Duration::ZERO;
    let r = session.render(&mut e, &gpu, &p, p.frame_rate.frames(6), &target).unwrap();
    let up = r.sources[0].2;
    assert!(up < 6, "the picture before stands in: {up}");
    drop(session);
    let at_rest = |e: &mut Engine| {
        e.render(&gpu, &p, &SequenceId::Main, p.frame_rate.frames(up as i64), &target).unwrap();
        texture(&gpu, &target)
    };
    let after = at_rest(&mut e);
    let mut alone = Engine::new(&gpu, EngineOptions::default());
    let whole = at_rest(&mut alone);
    alone.set_reduce(1);
    let reduced = at_rest(&mut alone);
    assert!(whole != reduced, "the two sizes look different");
    assert!(after == reduced, "frame {up} at rest is the reduced one");
    let _ = std::fs::remove_dir_all(&dir);
}
