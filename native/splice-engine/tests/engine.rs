//! The engine against the reference export's rules, on a software GPU: which source frame each
//! timeline frame shows (cuts, In points, speed, reverse, ramps, freezes, rate conversion),
//! where layers land (fit, scale, position), how transitions mix (dissolve, dip, wipe, fade in),
//! track stacking, hidden tracks, disabled clips, gaps, titles, and the export writing exactly
//! what the monitor shows.

mod common;

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use splice_engine::plan::{Strictness, plan_frame};
use splice_engine::{Engine, EngineOptions, ExportOptions, NoticeKind};
use splice_media::{Time, VideoDecoder, VideoOptions};
use splice_model::Project;
use splice_render::{Encoding, Gpu};
use splice_testmedia::{self as tm, Numbered};

/// A reference-shaped project read through the model's importer.
fn project(value: Value) -> Project {
    splice_model::migrate::open_any(&value.to_string()).expect("project opens").project
}

fn s(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// A numbered 256×128 source (frame N shows N) at `rate`, intra-coded.
fn numbered(dir: &Path, name: &str, rate: &str, seconds: f64) -> PathBuf {
    tm::numbered(
        &dir.join(name),
        &Numbered { rate, seconds, codec: &["-c:v", "ffv1", "-pix_fmt", "yuv444p"], ..Default::default() },
    )
}

/// A flat picture of one colour (`0xRRGGBB`), 8-bit 4:4:4.
fn flat(dir: &Path, name: &str, color: &str, w: u32, h: u32) -> PathBuf {
    let path = dir.join(name);
    tm::ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        &format!("color=c={color}:s={w}x{h}:r=24:d=4"),
        "-c:v",
        "ffv1",
        "-pix_fmt",
        "yuv444p",
        &s(&path),
    ]);
    path
}

/// Renders frame `frame` at sequence size; returns straight-alpha R'G'B'A signal values.
fn render(engine: &mut Engine, gpu: &Gpu, p: &Project, frame: i64) -> (u32, u32, Vec<f32>) {
    let (tex, enc, _) = engine.render_frame(gpu, p, frame, p.width, p.height, Strictness::Monitor).expect("render");
    assert_eq!(enc, Encoding::Signal);
    let (w, h, mut px) = splice_render::read_texture(gpu, &tex).expect("read back");
    for q in px.as_chunks_mut::<4>().0.iter_mut() {
        let a = q[3];
        if a > 0.0 {
            for c in &mut q[..3] {
                *c /= a;
            }
        }
    }
    (w, h, px)
}

/// The frame number a numbered source shows, read from a 256×128 sequence frame.
fn index(px: &[f32], w: u32) -> u64 {
    tm::read_index(|x, y| px[((y * w + x) * 4) as usize] as f64 * 219.0 + 16.0)
}

fn pixel(px: &[f32], w: u32, x: u32, y: u32) -> [f32; 3] {
    let i = ((y * w + x) * 4) as usize;
    [px[i], px[i + 1], px[i + 2]]
}

/// The reference's rule: the last source frame (at `rate` fps from 0) starting at or before
/// `t + 1 µs`, or strictly before `t − 1 µs` in reverse.
fn on_screen(t: f64, rate: f64, reverse: bool, frames: u64) -> u64 {
    let at = if reverse { t - 1e-6 } else { t + 1e-6 };
    ((at * rate + 1e-9).floor().max(0.0) as u64).min(frames - 1)
}

fn engine(gpu: &Gpu) -> Engine {
    Engine::new(gpu, EngineOptions::default())
}

#[test]
fn cuts_in_points_speed_reverse_and_ramps_show_the_reference_frames() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("engine-identity");
    let src = numbered(&dir, "n24.mov", "24", 12.0);
    let src25 = numbered(&dir, "n25.mov", "25", 8.0);
    let m = |id: &str, p: &Path, d: f64| json!({"id": id, "name": id, "src": s(p), "type": "video", "duration": d});
    let p = project(json!({
        "name": "identity", "width": 256, "height": 128, "fps": 24,
        "media": [m("a", &src, 12.0), m("b", &src25, 8.0)],
        "clips": [
            // 0-1 s: from 1.5 s.
            {"id": "cut", "mediaId": "a", "type": "video", "track": 1, "start": 0, "duration": 1, "in": 1.5},
            // 1-2 s: double speed from 0.
            {"id": "fast", "mediaId": "a", "type": "video", "track": 1, "start": 1, "duration": 1, "in": 0, "speed": 2},
            // 2-3 s: reversed, 0.5-1.5 s of source.
            {"id": "rev", "mediaId": "a", "type": "video", "track": 1, "start": 2, "duration": 1, "in": 0.5, "reverse": true},
            // 3-4 s: 37 % speed.
            {"id": "slow", "mediaId": "a", "type": "video", "track": 1, "start": 3, "duration": 1, "in": 4, "speed": 0.37},
            // 4-5 s: a 25 fps source in a 24 fps sequence.
            {"id": "pal", "mediaId": "b", "type": "video", "track": 1, "start": 4, "duration": 1, "in": 0.2},
            // 5-7 s: a ramp from 100 % to a freeze (0 %) and back to 200 %.
            {"id": "ramp", "mediaId": "a", "type": "video", "track": 1, "start": 5, "duration": 2, "in": 2,
             "keyframes": {"speed": [{"time": 0, "value": 100}, {"time": 0.5, "value": 0, "interp": "hold"},
                                     {"time": 1, "value": 0}, {"time": 1.5, "value": 200}]}}
        ]
    }));
    let mut e = engine(&gpu);
    let mut checked = 0;
    for frame in 0..168 {
        let t = frame as f64 / 24.0;
        let expected = if t < 1.0 {
            on_screen(1.5 + t, 24.0, false, 288)
        } else if t < 2.0 {
            on_screen((t - 1.0) * 2.0, 24.0, false, 288)
        } else if t < 3.0 {
            on_screen(0.5 + (1.0 - (t - 2.0)), 24.0, true, 288)
        } else if t < 4.0 {
            on_screen(4.0 + (t - 3.0) * 0.37, 24.0, false, 288)
        } else if t < 5.0 {
            on_screen(0.2 + (t - 4.0), 25.0, false, 200)
        } else {
            // The ramp's integral: a linear fall from 100 % to 0 over the first half second,
            // a held 0 (a freeze) to 1 s, a linear rise to 200 % by 1.5 s, then 200 %.
            let l = t - 5.0;
            let offset = if l <= 0.5 {
                let u = l / 0.5;
                0.5 * (u - u * u / 2.0)
            } else if l <= 1.0 {
                0.25
            } else if l <= 1.5 {
                let u = (l - 1.0) / 0.5;
                0.25 + 0.5 * u * u
            } else {
                0.75 + 2.0 * (l - 1.5)
            };
            on_screen(2.0 + offset, 24.0, false, 288)
        };
        let (w, _, px) = render(&mut e, &gpu, &p, frame);
        assert_eq!(index(&px, w), expected, "timeline frame {frame} ({t:.4} s)");
        checked += 1;
    }
    eprintln!("{checked} frames exact");
}

#[test]
fn the_export_writes_exactly_what_the_monitor_shows() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("engine-export");
    let src = numbered(&dir, "n.mov", "24000/1001", 6.0);
    let p = project(json!({
        "name": "export", "width": 256, "height": 128, "fps": 23.976, "startTimecode": 86400,
        "media": [{"id": "a", "name": "a", "src": s(&src), "type": "video", "duration": 6}],
        "clips": [
            {"id": "c1", "mediaId": "a", "type": "video", "track": 1, "start": 0, "duration": 1.001, "in": 2.002},
            {"id": "c2", "mediaId": "a", "type": "video", "track": 1, "start": 1.001, "duration": 1.001, "in": 0.5005, "speed": 1.5},
            {"id": "c3", "mediaId": "a", "type": "video", "track": 1, "start": 2.002, "duration": 1.001, "in": 3.003, "reverse": true}
        ]
    }));
    let mut e = engine(&gpu);
    let monitor: Vec<u64> = (0..72).map(|f| index(&render(&mut e, &gpu, &p, f).2, 256)).collect();
    for (codec, ext) in [("ffv1_444", "mkv"), ("prores_hq", "mov"), ("dnxhr_hqx", "mxf")] {
        let out = dir.join(format!("out.{ext}"));
        let mut o = ExportOptions::picture(splice_media::encode::VideoCodec::parse(codec).unwrap());
        // Frames 6 to 65.
        o.range = Some((Time::from_ratio(6006, 24000).unwrap(), Time::from_ratio(66066, 24000).unwrap()));
        let report = splice_engine::export(&mut e, &gpu, &p, &out, o).expect("export");
        assert_eq!((report.first, report.frames), (6, 60), "{codec}");
        assert_eq!(
            report.timecode.as_deref(),
            Some("01:00:00:06"),
            "{codec}: start timecode is the sequence's plus the first frame"
        );
        let mut d = VideoDecoder::open(&out, &VideoOptions::default()).expect("open export");
        assert_eq!(d.info().frame_count, 60, "{codec}");
        assert_eq!(d.info().model_frame_rate(), Some(splice_model::FrameRate::FPS_23_976));
        for i in 0..60u64 {
            let f = d.next_frame().expect("decode").expect("frame");
            let shown =
                tm::read_index(|x, y| (f.sample(0, x, y) as f64) / (1u32 << (f.layout.components[0].depth - 8)) as f64);
            assert_eq!(shown, monitor[6 + i as usize], "{codec}: output frame {i}");
        }
        // Tagged BT.709 limited range.
        let probe = tm::ffprobe_json(&["-show_streams", "-select_streams", "v:0", &s(&out)]);
        assert!(
            probe.contains("\"color_space\": \"bt709\"") && probe.contains("\"color_primaries\": \"bt709\""),
            "{codec}: {probe}"
        );
    }
}

#[test]
fn fit_scale_and_position_land_on_the_reference_pixels() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("engine-placement");
    let white = flat(&dir, "w.mkv", "0xffffff", 320, 180);
    let tall = flat(&dir, "t.mkv", "0xffffff", 240, 180);
    let p = project(json!({
        "name": "placement", "width": 320, "height": 180, "fps": 24,
        "media": [{"id": "w", "name": "w", "src": s(&white), "type": "video", "duration": 4},
                  {"id": "t", "name": "t", "src": s(&tall), "type": "video", "duration": 4}],
        "clips": [
            {"id": "a", "mediaId": "w", "type": "video", "track": 1, "start": 0, "duration": 1, "in": 0,
             "transform": {"scale": 50, "x": 10, "y": -10}},
            {"id": "b", "mediaId": "t", "type": "video", "track": 1, "start": 1, "duration": 1, "in": 0},
            {"id": "c", "mediaId": "w", "type": "video", "track": 1, "start": 2, "duration": 1, "in": 0,
             "effects": {"crop": {"left": 25, "top": 10}}}
        ]
    }));
    let mut e = engine(&gpu);
    let lum = |px: &[f32], x: u32, y: u32| pixel(px, 320, x, y)[1];
    // 50 %: a 160×90 picture at x = trunc((320 − 160)/2 + 32) = 112, y = trunc((180 − 90)/2 − 18) = 27.
    let (_, _, px) = render(&mut e, &gpu, &p, 0);
    for (x, y, inside) in
        [(112, 27, true), (271, 116, true), (111, 60, false), (272, 60, false), (150, 26, false), (150, 117, false)]
    {
        assert_eq!(lum(&px, x, y) > 0.5, inside, "scaled: ({x}, {y})");
    }
    // 4:3 in 16:9: 240×180 pillarboxed at x 40..280.
    let (_, _, px) = render(&mut e, &gpu, &p, 24);
    for (x, inside) in [(39, false), (40, true), (279, true), (280, false)] {
        assert_eq!(lum(&px, x, 90) > 0.5, inside, "pillarbox: x {x}");
    }
    // A crop is a matte on the picture: the left quarter and the top tenth are black.
    let (_, _, px) = render(&mut e, &gpu, &p, 48);
    for (x, y, inside) in [(79, 100, false), (80, 100, true), (200, 17, false), (200, 18, true)] {
        assert_eq!(lum(&px, x, y) > 0.5, inside, "crop: ({x}, {y})");
    }
}

#[test]
fn dissolves_dips_wipes_and_fade_ins_follow_the_reference_progress() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("engine-transitions");
    // Y' 64 and 192 (8-bit codes): R'G'B' (64 − 16)/219 and (192 − 16)/219.
    let dark = flat(&dir, "d.mkv", "0x404040", 64, 32);
    let light = flat(&dir, "l.mkv", "0xc0c0c0", 64, 32);
    let m = |id: &str, p: &Path| json!({"id": id, "name": id, "src": s(p), "type": "video", "duration": 4});
    let p = project(json!({
        "name": "transitions", "width": 64, "height": 32, "fps": 10,
        "media": [m("d", &dark), m("l", &light)],
        "clips": [
            {"id": "a", "mediaId": "d", "type": "video", "track": 1, "start": 0, "duration": 1, "in": 0},
            // A dissolve of 1 s centred on the cut at 1 s.
            {"id": "b", "mediaId": "l", "type": "video", "track": 1, "start": 1, "duration": 1, "in": 1,
             "transition": "dissolve", "transitionDuration": 1, "transitionBefore": 0.5},
            // A dip to black: 0.4 s out of b, 0.6 s into c.
            {"id": "c", "mediaId": "d", "type": "video", "track": 1, "start": 2, "duration": 1, "in": 0,
             "transition": "fade", "transitionDuration": 1, "transitionBefore": 0.4},
            // A wipe from c to b over 1 s.
            {"id": "e", "mediaId": "l", "type": "video", "track": 1, "start": 3, "duration": 0.5, "in": 1,
             "transition": "wipe", "transitionDuration": 0.5}
        ]
    }));
    let mut e = engine(&gpu);
    // FFmpeg's colour source is R'G'B' 64/255 and 192/255.
    let (d, l) = (64.0 / 255.0, 192.0 / 255.0);
    let at = |e: &mut Engine, f: i64, x: u32| pixel(&render(e, &gpu, &p, f).2, 64, x, 16)[0] as f64;
    // Dissolve: from 0.5 s (frame 5) over 10 frames, p = k/10 at each frame's start.
    for k in 0..10 {
        let p_ = k as f64 / 10.0;
        let v = at(&mut e, 5 + k, 32);
        assert!((v - (d * (1.0 - p_) + l * p_)).abs() < 1.5 / 1023.0, "dissolve frame {k}: {v}");
    }
    // Dip: b darkens over 0.4 s before 2 s, c brightens over 0.6 s after.
    for (f, gain) in [(16, 1.0), (17, 0.75), (19, 0.25), (20, 0.0), (21, 1.0 / 6.0), (23, 0.5), (26, 1.0)] {
        let base = if f < 20 { l } else { d };
        let v = at(&mut e, f, 32);
        assert!((v - base * gain).abs() < 1.5 / 1023.0, "dip frame {f}: {v} vs {}", base * gain);
    }
    // Wipe: at frame 30 + k the left 64·k/5 columns show e (light), the rest c (dark).
    for k in 1..5 {
        let (_, _, px) = render(&mut e, &gpu, &p, 30 + k);
        // Column X shows e when X < 64·k/5.
        let edge = (64 * k as u32).div_ceil(5);
        assert!((pixel(&px, 64, edge - 1, 16)[0] as f64 - l).abs() < 0.01, "wipe {k}: left of the edge");
        assert!((pixel(&px, 64, edge, 16)[0] as f64 - d).abs() < 0.01, "wipe {k}: at the edge");
    }
}

#[test]
fn a_dissolve_with_nothing_before_it_fades_in_over_the_track_below() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("engine-fadein");
    let dark = flat(&dir, "d.mkv", "0x404040", 64, 32);
    let light = flat(&dir, "l.mkv", "0xc0c0c0", 64, 32);
    let p = project(json!({
        "name": "fade in", "width": 64, "height": 32, "fps": 10,
        "media": [{"id": "d", "name": "d", "src": s(&dark), "type": "video", "duration": 4},
                  {"id": "l", "name": "l", "src": s(&light), "type": "video", "duration": 4}],
        "clips": [
            {"id": "under", "mediaId": "d", "type": "video", "track": 1, "start": 0, "duration": 2, "in": 0},
            {"id": "over", "mediaId": "l", "type": "video", "track": 2, "start": 0.5, "duration": 1, "in": 0,
             "transition": "dissolve", "transitionDuration": 0.5}
        ]
    }));
    let mut e = engine(&gpu);
    let (d, l) = (64.0 / 255.0, 192.0 / 255.0);
    for k in 0..6 {
        let a = (k as f64 / 5.0).min(1.0);
        let v = pixel(&render(&mut e, &gpu, &p, 5 + k).2, 64, 32, 16)[0] as f64;
        assert!((v - (d * (1.0 - a) + l * a)).abs() < 1.5 / 1023.0, "frame {k}: {v}");
    }
}

#[test]
fn tracks_stack_upwards_and_hidden_disabled_and_gaps_show_what_is_below() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("engine-stack");
    let red = flat(&dir, "r.mkv", "0xff0000", 64, 32);
    let green = flat(&dir, "g.mkv", "0x00ff00", 64, 32);
    let m = |id: &str, p: &Path| json!({"id": id, "name": id, "src": s(p), "type": "video", "duration": 4});
    let base = json!({
        "name": "stack", "width": 64, "height": 32, "fps": 10,
        "media": [m("r", &red), m("g", &green)],
        "clips": [
            {"id": "v1", "mediaId": "r", "type": "video", "track": 1, "start": 0, "duration": 2, "in": 0},
            {"id": "v2", "mediaId": "g", "type": "video", "track": 2, "start": 0, "duration": 1, "in": 0},
            {"id": "v2b", "mediaId": "g", "type": "video", "track": 2, "start": 1, "duration": 1, "in": 0, "enabled": false}
        ]
    });
    let mut e = engine(&gpu);
    let color = |e: &mut Engine, p: &Project, f: i64| pixel(&render(e, &gpu, p, f).2, 64, 32, 16);
    let p = project(base.clone());
    assert!(color(&mut e, &p, 0)[1] > 0.9, "V2 is on top of V1");
    assert!(color(&mut e, &p, 15)[0] > 0.9, "a disabled clip shows what is below");
    assert!(color(&mut e, &p, 25).iter().all(|c| *c < 0.01), "a gap is black");
    let mut hidden = base;
    hidden["trackState"] = json!({"video:2": {"hidden": true}});
    let p = project(hidden);
    assert!(color(&mut e, &p, 0)[0] > 0.9, "a hidden track shows nothing");
}

#[test]
fn titles_draw_their_text_and_later_phase_features_are_reported() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("engine-titles");
    let src = flat(&dir, "b.mkv", "0x000080", 320, 180);
    let p = project(json!({
        "name": "titles", "width": 320, "height": 180, "fps": 24,
        "media": [{"id": "b", "name": "b", "src": s(&src), "type": "video", "duration": 4}],
        "clips": [
            {"id": "pic", "mediaId": "b", "type": "video", "track": 1, "start": 0, "duration": 2, "in": 0,
             "color": {"brightness": 120, "grade": {"lift": [0, 0, 0, 0.1]}},
             "effects": {"masks": [{"shape": "ellipse", "x": 50, "y": 50, "width": 50, "height": 50}], "blend": "screen"}},
            {"id": "t", "mediaId": null, "type": "title", "track": 2, "start": 0, "duration": 2, "in": 0,
             "title": "HELLO", "titleStyle": {"color": "#ffff00", "fontSize": 20, "x": 50, "y": 50}}
        ]
    }));
    let plan = plan_frame(&p, 0, Strictness::Monitor).unwrap();
    let not_yet: Vec<String> = plan
        .notices
        .iter()
        .filter_map(|n| match &n.kind {
            NoticeKind::NotRenderedYet(f) => Some(f.clone()),
            _ => None,
        })
        .collect();
    // Colour and blend modes are drawn (phase 3a), and masks (phase 3c): nothing is reported.
    assert!(not_yet.is_empty(), "{not_yet:?}");
    // The grade and masks are kept in the project, untouched; the picture is drawn inside the mask.
    assert!(p.clip("pic").unwrap().color.as_ref().unwrap().grade.is_some());
    let mut e = engine(&gpu);
    let (_, _, px) = render(&mut e, &gpu, &p, 0);
    let yellow = (60..120)
        .flat_map(|y| (100..220).map(move |x| (x, y)))
        .filter(|&(x, y)| {
            let c = pixel(&px, 320, x, y);
            c[0] > 0.9 && c[1] > 0.9 && c[2] < 0.1
        })
        .count();
    assert!(yellow > 150, "the title's yellow text is drawn around the centre: {yellow} pixels");
    assert!(pixel(&px, 320, 85, 90)[2] > 0.3, "the picture inside the mask is drawn");
    assert!(pixel(&px, 320, 5, 5).iter().all(|v| *v < 0.01), "outside the ellipse mask: black");
}

#[test]
fn playback_decodes_ahead_and_shows_the_same_frames() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("engine-playback");
    let src = numbered(&dir, "n.mov", "24", 6.0);
    let p = project(json!({
        "name": "play", "width": 256, "height": 128, "fps": 24,
        "media": [{"id": "a", "name": "a", "src": s(&src), "type": "video", "duration": 6}],
        "clips": [
            {"id": "c1", "mediaId": "a", "type": "video", "track": 1, "start": 0, "duration": 1, "in": 2},
            {"id": "c2", "mediaId": "a", "type": "video", "track": 1, "start": 1, "duration": 1, "in": 0.5}
        ]
    }));
    let mut e = engine(&gpu);
    let target = splice_render::Compositor::target(&gpu, 256, 128).unwrap();
    let mut session = splice_engine::PlaybackSession::new(splice_engine::SequenceId::Main, 1.0);
    for frame in 0..48 {
        session.render(&mut e, &gpu, &p, p.frame_rate.frames(frame), &target).expect("render");
        let (_, _, px) = splice_render::read_texture(&gpu, &target).unwrap();
        // Linear light: back to the signal for the reader.
        let signal: Vec<f32> = px
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|q| {
                let v = q[0];
                let e = if v < 0.018 { v * 4.5 } else { 1.099 * v.powf(0.45) - 0.099 };
                [e, e, e, 1.0]
            })
            .collect();
        let expected = if frame < 24 { 48 + frame as u64 } else { 12 + (frame - 24) as u64 };
        assert_eq!(index(&signal, 256), expected, "frame {frame}");
    }
    let stats = session.stats();
    eprintln!("{stats:?}");
    assert!(stats.ready > 0, "frames were decoded ahead: {stats:?}");
}

#[test]
fn transitions_to_and_from_disabled_clips_mix_with_what_is_below() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("engine-disabled-transitions");
    let red = flat(&dir, "r.mkv", "0xff0000", 64, 32);
    let green = flat(&dir, "g.mkv", "0x00ff00", 64, 32);
    let m = |id: &str, p: &Path| json!({"id": id, "name": id, "src": s(p), "type": "video", "duration": 4});
    let case = |transition: &str, disabled: &str| {
        project(json!({
            "name": "disabled", "width": 64, "height": 32, "fps": 10,
            "media": [m("r", &red), m("g", &green)],
            "clips": [
                {"id": "out", "mediaId": "r", "type": "video", "track": 1, "start": 0, "duration": 1, "in": 0, "enabled": disabled != "out"},
                {"id": "in", "mediaId": "g", "type": "video", "track": 1, "start": 1, "duration": 1, "in": 1, "enabled": disabled != "in",
                 "transition": transition, "transitionDuration": 0.8, "transitionBefore": 0.4}
            ]
        }))
    };
    let mut e = engine(&gpu);
    // Every clip is drawn once, by the transition, in the middle of it.
    let p = case("dissolve", "none");
    let plan = plan_frame(&p, 10, Strictness::Monitor).unwrap();
    let ids: Vec<&str> = plan.layers().map(|l| &*l.clip).collect();
    assert_eq!(ids, ["out", "in"], "{:?}", plan.ops);
    // Halfway (frame 10 of 6..14): red fades to black; green rises from black.
    let px = render(&mut e, &gpu, &case("dissolve", "in"), 10).2;
    let c = pixel(&px, 64, 32, 16);
    assert!((c[0] - 0.5).abs() < 0.01 && c[1] < 0.01, "dissolve to a disabled clip: {c:?}");
    let px = render(&mut e, &gpu, &case("dissolve", "out"), 10).2;
    let c = pixel(&px, 64, 32, 16);
    assert!((c[1] - 0.5).abs() < 0.01 && c[0] < 0.01, "dissolve from a disabled clip: {c:?}");
    // A wipe to a disabled clip uncovers black from the left; from one, the incoming clip
    // comes in from the left over black.
    let px = render(&mut e, &gpu, &case("wipe", "in"), 10).2;
    assert!(pixel(&px, 64, 10, 16).iter().all(|c| *c < 0.01) && pixel(&px, 64, 50, 16)[0] > 0.99, "wipe to disabled");
    let px = render(&mut e, &gpu, &case("wipe", "out"), 10).2;
    assert!(pixel(&px, 64, 10, 16)[1] > 0.99 && pixel(&px, 64, 50, 16).iter().all(|c| *c < 0.01), "wipe from disabled");
}

/// Frames far apart in a file of key frames are sought: those between them are not decoded.
#[test]
fn a_jump_ahead_does_not_run_through_a_file_of_key_frames() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("engine-jumps");
    let src = numbered(&dir, "n.mov", "24", 4.0);
    let p = project(json!({"name": "s", "width": 256, "height": 128, "fps": 24,
        "media": [{"id": "m", "name": "n", "src": s(&src), "type": "video", "duration": 4}],
        "clips": [{"id": "c", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 4, "in": 0}]}));
    let mut e = engine(&gpu);
    for frame in [0, 20, 60, 62] {
        let (w, _, px) = render(&mut e, &gpu, &p, frame);
        assert_eq!(index(&px, w), frame as u64);
    }
    // (Two on it is quicker to go on.)
    assert_eq!(e.decoding_stats().0.frames, 5);

    // Where a seek begins a group earlier (the pictures of an old program stream carry no times), it
    // saves nothing to seek past one key frame.
    let codec = ["-c:v", "mpeg2video", "-q:v", "1", "-g", "12", "-bf", "2", "-pix_fmt", "yuv420p"];
    let old =
        tm::numbered(&dir.join("old.mpg"), &Numbered { rate: "24", seconds: 4.0, codec: &codec, ..Default::default() });
    let index = VideoDecoder::open(&old, &VideoOptions::default()).expect("opened").index().clone();
    assert_ne!(index.numbering, splice_media::Numbering::Timestamps);
    let key = index.gop_start(40);
    assert!(key > 12 && index.seek_start(40) < key, "{key}");
    let p = project(json!({"name": "s", "width": 256, "height": 128, "fps": 24,
        "media": [{"id": "m", "name": "n", "src": s(&old), "type": "video", "duration": 4}],
        "clips": [{"id": "c", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 4, "in": 0}]}));
    let mut e = engine(&gpu);
    let from = key as i64 - 10;
    render(&mut e, &gpu, &p, from);
    render(&mut e, &gpu, &p, key as i64 + 2);
    assert_eq!(e.decoding_stats().0.frames, 13, "it went on from {from}");
}

/// Of large pictures fewer stay on the graphics processor than of small ones.
#[test]
fn uploaded_frames_are_kept_by_the_memory_they_take() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("engine-kept");
    let src = numbered(&dir, "n.mov", "24", 2.0);
    let p = project(json!({"name": "s", "width": 256, "height": 128, "fps": 24,
        "media": [{"id": "m", "name": "n", "src": s(&src), "type": "video", "duration": 2}],
        "clips": [{"id": "c", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 2, "in": 0}]}));
    let kept = |gpu_bytes: u64| {
        let mut e = Engine::new(&gpu, EngineOptions { gpu_bytes, ..Default::default() });
        for frame in 0..30 {
            render(&mut e, &gpu, &p, frame);
        }
        e.gpu_frames_kept()
    };
    let (n, bytes) = kept(1 << 30);
    assert_eq!(n, 24);
    let one = bytes / 24;
    assert_eq!(kept(10 * one), (10, 10 * one));
    // (Enough for a frame whose noise is reduced.)
    assert_eq!(kept(0), (5, 5 * one));
}

/// A phone's film, which lies on its side in the file, is drawn, masked, cropped, exported and steadied as
/// the same film that is stored upright.
#[test]
fn a_phone_s_film_stands_upright_everywhere() {
    let Some(gpu) = common::gpu() else { return };
    let dir = tm::scratch("engine-upright");
    let exact = ["-c:v", "libx264", "-preset", "ultrafast", "-qp", "0", "-pix_fmt", "yuv444p"];
    let make = |name: &str, before: &[&str], input: &str, after: &[&str]| {
        let to = dir.join(name);
        let own = s(&to);
        tm::ffmpeg(&[before, &["-i", input], after, &[own.as_str()]].concat());
        to
    };
    let lies = make("lies.mov", &["-f", "lavfi"], "testsrc2=s=320x180:r=24:d=1", &exact);
    let phone = make("phone.mov", &["-display_rotation", "-90"], &s(&lies), &["-c", "copy"]);
    let stands = make("stands.mov", &[], &s(&phone), &exact);
    let film = |path: &Path| {
        project(json!({"name": "p", "width": 180, "height": 320, "fps": 24,
            "media": [{"id": "m", "name": "film", "src": s(path), "type": "video", "duration": 1}],
            "clips": [{"id": "c", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 1, "in": 0,
                "transform": {"scale": 80, "x": 6, "y": -4, "rotation": 10},
                "crop": {"left": 5, "top": 10, "right": 0, "bottom": 20},
                "effects": {"masks": [{"shape": "ellipse", "x": 40, "y": 35, "width": 70, "height": 40,
                    "rotation": 20, "feather": 5}]}}]}))
    };
    let mut e = Engine::new(&gpu, EngineOptions::default());
    let same = |a: &(u32, u32, Vec<f32>), b: &(u32, u32, Vec<f32>), within: f32| {
        assert_eq!((a.0, a.1), (180, 320));
        let worst = a.2.iter().zip(&b.2).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
        assert!(worst <= within, "{worst}");
    };
    for n in [0, 13] {
        let (a, b) = (render(&mut e, &gpu, &film(&phone), n), render(&mut e, &gpu, &film(&stands), n));
        same(&a, &b, 0.002);
        assert!(a.2.as_chunks::<4>().0.iter().any(|p| p[3] > 0.9), "there is a picture");
    }
    // What is written is what is shown.
    let out = dir.join("out.mov");
    let exported = ExportOptions::picture(splice_engine::encode::VideoCodec::parse("prores").unwrap());
    splice_engine::export(&mut e, &gpu, &film(&phone), &out, exported).unwrap();
    let mut d = VideoDecoder::open(&out, &VideoOptions::default()).unwrap();
    assert_eq!((d.seek_frame(5).unwrap().width, d.info().height, d.info().is_turned()), (180, 320, false));
    // A camera that shakes across the picture shakes up and down in the file.
    let shaky = "testsrc2=s=640x360:r=24,loop=-1:1,trim=end_frame=24,crop=320:180:'160+12*sin(n)':90";
    let lies = make("shaky.mov", &["-f", "lavfi"], shaky, &exact);
    let phone = make("shaky-phone.mov", &["-display_rotation", "-90"], &s(&lies), &["-c", "copy"]);
    let motion = splice_engine::stabilize::analyze(&phone, 0.0, 1.0, &mut |_, _| true).unwrap();
    assert_eq!((motion.width, motion.height, motion.turned), (180, 320, true));
    let along = |i: usize| motion.steps.iter().map(|s| s[i].abs()).sum::<f64>();
    assert!(along(1) > 100.0 && along(0) < 0.1 * along(1), "{} across, {} down", along(0), along(1));
    // One that was worked out while the film was kept as it lies is not taken for it.
    let store = splice_engine::stabilize::Store::new(dir.join("store"));
    let id = "0123456789abcdef0123456789abcdef";
    store.save(id, &motion).unwrap();
    assert_eq!(store.load(id).unwrap().as_ref(), Some(&motion));
    store.save(id, &splice_engine::stabilize::Motion { turned: false, ..motion }).unwrap();
    assert_eq!(store.load(id).unwrap(), None);
    let _ = std::fs::remove_dir_all(&dir);
}
